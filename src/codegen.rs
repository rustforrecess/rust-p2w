//! WAT code generation — boxed WASM-GC value model.
//!
//! Every runtime value is a `(ref null any)` (the universal type), following
//! the reference p2w compiler's boxed design:
//!
//! - small ints are `i31ref`; ints outside the 31-bit range spill to an
//!   `$INT` struct (the `$box`/`$unbox` helpers pick at runtime)
//! - `True`/`False` are the `$TRUE`/`$FALSE` singleton structs, so they
//!   print as `True`/`False` while still counting as 1/0 in arithmetic
//! - `print` dispatches on the runtime type via `$print_value`
//!
//! Compiler-internal loop counters and bound snapshots stay raw `i32`
//! locals — the dynamic model applies to *Python* values, not bookkeeping.
//! Conditions compile through `$truthy` (or a direct i32 comparison when the
//! expression is statically boolean-shaped).
//!
//! Output conventions mirror p2w's runnable module shape so the same browser
//! harness can execute it: the body is an exported `_start` returning an i32
//! exit code (0), and output goes through host imports `env.write_char(i32)`
//! / `env.write_i32(i32)`.
//!
//! Structure: `Gen` holds module-wide state (which runtime helpers are used);
//! `FuncCx` holds per-function state (locals, labels, loop stack) — `_start`
//! is the only function today, but `def` lands as one `FuncCx` per function.

use crate::ast::{BinOp, CompClause, Expr, ExprKind, Handler, Stmt, StmtKind, UnOp};
use crate::emit::{Body, Func, Module};
use crate::error::{CompileError, Fact};
use crate::lint::{each_child_expr, for_each_child_block, stmt_exprs};
use crate::repr::{Repr, infer_expr_repr, infer_slot_reprs};
use std::collections::HashMap;

type Result<T> = std::result::Result<T, CompileError>;

/// The universal boxed value type.
const VAL: &str = "(ref null any)";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ty {
    /// Definitely a number/bool (literals and arithmetic results).
    Num,
    /// Definitely a string (literals and concatenations of them).
    Str,
    /// Unknown until runtime (variables, `==`, `and`/`or`).
    Value,
}

type Vars = HashMap<String, Ty>;

/// Largest/smallest ints that fit an i31ref.
const I31_MAX: i64 = (1 << 30) - 1;
const I31_MIN: i64 = -(1 << 30);

/// Whether `open(...)` is called anywhere in the program — decided ONCE, in
/// pass 1, before any codegen. This can't be decided per call site the way
/// string methods are (a non-string receiver just falls back, no import
/// needed either way): WASM resolves every declared import at
/// module-instantiation time regardless of whether it's ever actually
/// called, so a program using `with` on a plain class (no file anywhere)
/// must not end up requiring `file_open` etc. just because it also happens
/// to call `.close()`/`__enter__`/`__exit__` by name.
fn program_calls_open(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_calls_open)
}

fn stmt_calls_open(s: &Stmt) -> bool {
    let mut found = false;
    stmt_exprs(s, &mut |e| {
        if expr_calls_open(e) {
            found = true;
        }
    });
    if found {
        return found;
    }
    for_each_child_block(s, |b, _| {
        if !found && program_calls_open(b) {
            found = true;
        }
    });
    found
}

fn expr_calls_open(e: &Expr) -> bool {
    if let ExprKind::Call(name, _) = &e.kind
        && name == "open"
    {
        return true;
    }
    let mut found = false;
    each_child_expr(e, &mut |child| {
        if expr_calls_open(child) {
            found = true;
        }
    });
    found
}

pub fn generate(stmts: &[Stmt]) -> Result<String> {
    STR_LITS.with(|t| t.borrow_mut().clear());
    let mut g = Gen {
        uses_files: program_calls_open(stmts),
        ..Gen::default()
    };
    crate::roles::for_each_stmt(stmts, &mut |s| g.uses_try |= !s.try_blocks().is_empty());
    g.slot_layouts = crate::attrs::slot_layouts(stmts);
    let all_attrs: std::collections::BTreeSet<&String> =
        g.slot_layouts.values().flatten().collect();
    g.attr_ids = all_attrs
        .into_iter()
        .enumerate()
        .map(|(i, a)| (a.clone(), i as i32))
        .collect();

    // Pass 1: collect function and class signatures so calls/construction
    // (including mutual recursion) resolve regardless of definition order.
    for s in stmts {
        if let StmtKind::Def {
            name,
            params,
            param_types,
            defaults,
            return_type,
            body,
        } = &s.kind
        {
            if name == "print" {
                return Err(CompileError::at(s.line, "can't redefine print")
                    .with_kind(crate::error::ErrorKind::NotSupported));
            }
            if g.funcs.insert(name.clone(), params.len()).is_some() {
                return Err(CompileError::at(
                    s.line,
                    format!("function '{name}' is defined twice"),
                )
                .with_kind(crate::error::ErrorKind::NotSupported));
            }
            g.func_defaults.insert(name.clone(), defaults.clone());
            g.func_params.insert(name.clone(), params.clone());
            // Typed call convention. A rebound param keeps Python's freedom
            // to change type, so it stays boxed; scalar annotations on the
            // rest become raw i32/f64 params.
            let rebound = function_assigned(body);
            let preprs: Vec<Repr> = params
                .iter()
                .zip(param_types)
                .map(|(p, t)| {
                    if rebound.contains(p) {
                        Repr::Boxed
                    } else {
                        match crate::repr::repr_of_ann(t) {
                            r @ (Repr::Int | Repr::Float) => r,
                            _ => Repr::Boxed,
                        }
                    }
                })
                .collect();
            g.func_param_reprs.insert(name.clone(), preprs);
            let ret = match crate::repr::repr_of_ann(return_type) {
                r @ (Repr::Int | Repr::Float) if all_paths_return(body) => r,
                _ => Repr::Boxed,
            };
            g.func_ret_reprs.insert(name.clone(), ret);
        }
    }
    for s in stmts {
        if let StmtKind::ClassDef {
            name,
            base,
            methods,
            class_vars,
            ..
        } = &s.kind
        {
            if g.funcs.contains_key(name) || g.classes.contains_key(name) {
                return Err(
                    CompileError::at(s.line, format!("'{name}' is defined twice"))
                        .with_kind(crate::error::ErrorKind::NotSupported),
                );
            }
            if let Some(b) = base
                && !g.classes.contains_key(b)
            {
                return Err(CompileError::at(
                    s.line,
                    format!("unknown base class '{b}' (define it before '{name}')"),
                )
                .with_kind(crate::error::ErrorKind::Name));
            }
            g.classes.insert(name.clone(), base.clone());
            g.class_var_names.insert(
                name.clone(),
                class_vars.iter().map(|(v, _)| v.clone()).collect(),
            );
            g.class_method_names.insert(
                name.clone(),
                methods.iter().map(|m| m.name.clone()).collect(),
            );
            g.method_arity.insert(
                name.clone(),
                methods
                    .iter()
                    .map(|m| (m.name.clone(), m.params.len().saturating_sub(1)))
                    .collect(),
            );
            g.method_defaults.insert(
                name.clone(),
                methods
                    .iter()
                    .map(|m| (m.name.clone(), m.defaults.clone()))
                    .collect(),
            );
        }
    }
    for s in stmts {
        if let StmtKind::Import(names) = &s.kind {
            for m in names {
                // "module:name" is the parser's encoding of `from module
                // import name`; a bare entry is a plain `import module`.
                if let Some((module, func)) = m.split_once(':') {
                    match module {
                        // Constants (`pi`) were lowered to assignments by hoist.
                        "math" => {
                            if !MATH_FNS.contains(&func) {
                                return Err(CompileError::at(
                                    s.line,
                                    format!("math has no function '{func}'"),
                                )
                                .with_kind(crate::error::ErrorKind::Attribute)
                                .with_fact(Fact::missing_part("math", func, MATH_FNS)));
                            }
                            g.from_math.insert(func.to_string());
                        }
                        "random" => {
                            if !RANDOM_FNS.contains(&func) {
                                return Err(CompileError::at(
                                    s.line,
                                    format!("random has no function '{func}'"),
                                )
                                .with_kind(crate::error::ErrorKind::Attribute)
                                .with_fact(Fact::missing_part("random", func, RANDOM_FNS)));
                            }
                            g.from_random.insert(func.to_string());
                        }
                        // A host module's names always stay qualified, so a
                        // reader can see which calls reach the hardware.
                        hm if crate::hostmod::module(hm).is_some() => {
                            return Err(CompileError::at(
                                s.line,
                                format!(
                                    "write `import {hm}`, then call {hm}.{func}(): \
                                     {hm}'s names stay with the module"
                                ),
                            )
                            .with_kind(crate::error::ErrorKind::Import));
                        }
                        _ => {
                            return Err(CompileError::at(
                                s.line,
                                format!(
                                    "module '{module}' isn't available (only {} for now)",
                                    crate::hostmod::available_modules()
                                ),
                            )
                            .with_kind(crate::error::ErrorKind::Import)
                            .with_fact(Fact::unknown_module(module)));
                        }
                    }
                } else {
                    if m != "math" && m != "random" && crate::hostmod::module(m).is_none() {
                        return Err(CompileError::at(
                            s.line,
                            format!(
                                "module '{m}' isn't available (only {} for now)",
                                crate::hostmod::available_modules()
                            ),
                        )
                        .with_kind(crate::error::ErrorKind::Import)
                        .with_fact(Fact::unknown_module(m)));
                    }
                    g.imported.insert(m.clone());
                }
            }
        }
    }

    // The PRNG is guest-side and seeded from the host's per-attempt seed, so
    // programs are deterministic per attempt and identical across backends.
    if g.imported.contains("random") || !g.from_random.is_empty() {
        g.uses_random = true;
        g.uses_seed = true;
    }

    let mut fn_written = std::collections::HashSet::new();
    for st in stmts {
        match &st.kind {
            StmtKind::Def { body, .. } => fn_written.extend(crate::hoist::declared_globals(body)),
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    fn_written.extend(crate::hoist::declared_globals(&m.body));
                }
            }
            _ => {}
        }
    }
    let mut fn_written: Vec<String> = fn_written.into_iter().collect();
    fn_written.sort();
    for n in &fn_written {
        g.ensure_global(n);
    }

    // A module-wide id for every method name any class defines.
    let all_methods: std::collections::BTreeSet<&String> =
        g.method_arity.values().flat_map(|ms| ms.keys()).collect();
    g.method_ids = all_methods
        .into_iter()
        .enumerate()
        .map(|(i, m)| (m.clone(), i as i32))
        .collect();

    // Float fields, now that every function's return repr is known. They are
    // recorded where `infer_expr_repr` looks, so a read of one is a proven
    // float for the slot inference and every emitter path.
    g.float_attrs = crate::attrs::float_fields(stmts, &g.func_ret_reprs);
    for a in &g.float_attrs {
        g.func_ret_reprs
            .insert(crate::repr::float_attr_key(a), Repr::Float);
    }
    for (class, layout) in std::mem::take(&mut g.slot_layouts) {
        let (values, floats) = crate::attrs::split_layout(&layout, &g.float_attrs);
        g.slot_layouts.insert(class.clone(), values);
        g.fslot_layouts.insert(class, floats);
    }

    // Pass 1.5: top-level slot inference. Only globals no code path can read
    // before they are set may be typed: a raw i32 or f64 can't say "not set".
    {
        let mut greprs = infer_slot_reprs(stmts, &HashMap::new(), &g.func_ret_reprs);
        let mut demoted = std::collections::HashSet::new();
        collect_loop_and_comp_vars(stmts, &mut demoted);
        // Straight-line top-level reads before the first assignment demote
        // (same rule as function bodies: never let a typed slot read 0 where
        // the boxed null would have trapped).
        let mut demoted_reads = std::collections::HashSet::new();
        crate::unset::maybe_unset_reads(
            stmts,
            &mut std::collections::HashSet::new(),
            &mut demoted_reads,
        );
        demoted.extend(demoted_reads.iter().cloned());
        // A global READ inside a function can be observed before any
        // top-level assignment runs (an early call, or a handler).
        let early = crate::unset::globals_read_early(stmts);
        greprs.retain(|n, r| {
            matches!(r, Repr::Int | Repr::Float)
                && !demoted.contains(n)
                && !fn_written.contains(n)
                && !early.contains(n)
        });
        g.global_reprs = greprs;
        g.early_globals = early;
        g.top_maybe_unset = demoted_reads;
    }

    // Pass 2a: top-level statements become _start. Classes are built first
    // (their method tables must exist before any user code constructs an
    // instance), then top-level variables (which become module globals).
    let mut cx = FuncCx {
        is_top: true,
        maybe_unset: g.top_maybe_unset.clone(),
        greprs: g.global_reprs.clone(),
        rets: g.func_ret_reprs.clone(),
        ..Default::default()
    };
    let mut body = Body::new();
    if g.uses_random {
        body.push("(call $rnd_init (call $seed))");
    }
    if !g.classes.is_empty() {
        cx.locals
            .push((".cd".to_string(), "(ref null $DICT)".to_string()));
        for s in stmts {
            if let StmtKind::ClassDef {
                name,
                base,
                methods,
                class_vars,
                ..
            } = &s.kind
            {
                g.gen_class_init(&mut cx, name, base, methods, class_vars, &mut body)?;
            }
        }
    }
    for s in stmts {
        if !matches!(s.kind, StmtKind::Def { .. } | StmtKind::ClassDef { .. }) {
            g.stmt(&mut cx, s, &mut body)?;
        }
    }
    body.push("(i32.const 0)");

    // Pass 2b: each def and each method becomes its own function (after 2a,
    // so every module global is known).
    let mut user_funcs = Vec::new();
    let mut method_names = Vec::new();
    for s in stmts {
        match &s.kind {
            StmtKind::Def {
                name, params, body, ..
            } => {
                user_funcs.push(g.gen_def(name, params, body)?);
            }
            StmtKind::ClassDef { name, methods, .. } => {
                for m in methods {
                    let (typed, wrapper) = g.gen_method(name, m, s.line)?;
                    user_funcs.push(typed);
                    user_funcs.push(wrapper);
                    method_names.push(format!("$m_{name}_{}", m.name));
                    method_names.push(format!("$mt_{name}_{}", m.name));
                }
            }
            _ => {}
        }
    }

    let mut module = Module::default();
    // Strings are JS strings (externref, internalized into the universal
    // value). The builtins arrive as imports — native in the browser
    // (compile option { builtins: ['js-string'], importedStringConstants:
    // \"'\" }), polyfilled by the wasmtime hosts (tests/common).
    for imp in [
        r#"(import "wasm:js-string" "test" (func $js_test (param externref) (result i32)))"#,
        r#"(import "wasm:js-string" "length" (func $js_length (param externref) (result i32)))"#,
        r#"(import "wasm:js-string" "charCodeAt" (func $js_charCodeAt (param externref) (param i32) (result i32)))"#,
        r#"(import "wasm:js-string" "concat" (func $js_concat (param externref) (param externref) (result (ref extern))))"#,
        r#"(import "wasm:js-string" "equals" (func $js_equals (param externref) (param externref) (result i32)))"#,
        r#"(import "wasm:js-string" "compare" (func $js_compare (param externref) (param externref) (result i32)))"#,
        r#"(import "wasm:js-string" "substring" (func $js_substring (param externref) (param i32) (param i32) (result (ref extern))))"#,
        r#"(import "wasm:js-string" "fromCharCode" (func $js_fromCharCode (param i32) (result (ref extern))))"#,
        r#"(import "wasm:js-string" "fromCharCodeArray" (func $js_fromCharCodeArray (param (ref null $U16S)) (param i32) (param i32) (result (ref extern))))"#,
        r#"(import "wasm:js-string" "intoCharCodeArray" (func $js_intoCharCodeArray (param externref) (param (ref null $U16S)) (param i32) (result i32)))"#,
    ] {
        module.imports.push(imp.into());
    }
    module.types.push("(type $U16S (array (mut i16)))".into());
    // A string is a JS string WRAPPED in a one-field struct: ordinary GC
    // value, so ref.test dispatch works natively (and wasmtime 44 never
    // sees an internalized extern, whose subtype check it panics on).
    module
        .types
        .push("(type $JSSTR (struct (field (ref extern))))".into());
    module.types.push("(type $INT (struct (field i32)))".into());
    module.types.push("(type $BOOL (struct (field i8)))".into());
    module
        .types
        .push("(type $FLOAT (struct (field f64)))".into());
    module.types.push("(type $NONE_T (struct))".into());
    // NOTE: WASM-GC type canonicalization is structural — keep these
    // shapes distinct or ref.test misfires (see $BOOL's i8 field; $NONE_T
    // must stay the only fieldless struct).
    module
        .types
        .push("(type $ITEMS (array (mut (ref null any))))".into());
    // A list is a Vec: logical length + a capacity-sized item array.
    module
        .types
        .push("(type $LIST (struct (field (mut i32)) (field (mut (ref null $ITEMS)))))".into());
    // A tuple is immutable: non-mut fields make it a structurally distinct type
    // from $LIST, so ref.test never confuses the two.
    module
        .types
        .push("(type $TUPLE (struct (field i32) (field (ref null $ITEMS))))".into());
    // An iterator: (sequence, position, kind) — see $py_iter.
    module
        .types
        .push("(type $ITER (struct (field (ref null any)) (field (mut i32)) (field i32)))".into());
    // An open file: just the host-side handle. `(mut i32)` specifically —
    // type canonicalization here is STRUCTURAL (see the $BOOL/$NONE_T note
    // above), and `$INT` already claims plain non-mut `(field i32)`; reusing
    // that shape would make `ref.test (ref $FILE)` also match a boxed int.
    module
        .types
        .push("(type $FILE (struct (field (mut i32))))".into());
    // A set: count + element array. The trailing i8 marker makes it
    // structurally distinct from $LIST (count + items). Insertion-ordered (a
    // documented divergence from CPython's hash order).
    module.types.push(
        "(type $SET (struct (field (mut i32)) (field (mut (ref null $ITEMS))) (field (mut i8))))"
            .into(),
    );
    // A dict is an insertion-ordered association: parallel key/value arrays
    // with linear-scan lookup (classroom-sized; order matches Python).
    module.types.push(
        "(type $DICT (struct (field (mut i32)) (field (mut (ref null $ITEMS))) (field (mut (ref null $ITEMS)))))".into(),
    );
    // Classes (boxed object model, ported from reference p2w — see
    // CLASSES_DESIGN.md). Methods dispatch via $MFUNC function references;
    // instance attrs and class method tables reuse $DICT.
    module.types.push(
        "(type $MFUNC (func (param (ref null any)) (param (ref null any)) (result (ref null any))))"
            .into(),
    );
    module
        .types
        .push("(type $METHOD (struct (field (ref $MFUNC))))".into());
    // $SLOTMAP: a class's attribute-id -> slot table (-1 = no such slot).
    module.types.push("(type $SLOTMAP (array i32))".into());
    // Method tables: `$VT` is a class's table, indexed by method id, of typed
    // method entries; `$MTn` is the type of a method with n parameters
    // besides self.
    module
        .types
        .push("(type $VT (array (ref null func)))".into());
    for n in 0..=g.max_method_arity() {
        module.types.push(format!(
            "(type $MT{n} (func (param (ref null any)){} (result (ref null any))))",
            " (param (ref null any))".repeat(n)
        ));
    }
    // $CLASS self-references via $base, so it lives in a singleton rec group.
    // Fields: name, methods + class variables, base, slot map, slot count,
    // float-field count, method table.
    module.types.push(
        "(rec (type $CLASS (struct (field (ref null any)) (field (ref null $DICT)) (field (ref null $CLASS)) (field (ref null $SLOTMAP)) (field i32) (field i32) (field (ref null $VT)))))".into(),
    );
    // An instance: its class, its value slots (null = not set yet) and its
    // float fields.
    // A class's attributes are fixed at compile time (docs/CLASS_LAYOUT.md);
    // a base's slots come first, so an inherited attribute has the same
    // index in every subclass.
    module.types.push("(type $FITEMS (array (mut f64)))".into());
    // Float fields (docs/CLASS_LAYOUT.md, step 3) live raw in a second array;
    // an unset one holds a NaN bit pattern no arithmetic produces.
    module.types.push(
        "(type $OBJECT (struct (field (ref $CLASS)) (field (ref $ITEMS)) (field (ref $FITEMS))))"
            .into(),
    );
    module
        .imports
        .push(r#"(import "env" "write_char" (func $write_char (param i32)))"#.into());
    module
        .imports
        .push(r#"(import "env" "write_str" (func $write_str (param externref)))"#.into());
    module
        .imports
        .push(r#"(import "env" "write_i32" (func $write_i32 (param i32)))"#.into());
    module
        .imports
        .push(r#"(import "env" "write_f64" (func $write_f64 (param f64)))"#.into());
    // The three float-text functions import from `p2w:float`, not `env`:
    // they are pure (they reach nothing outside the program), so they are
    // not capabilities, and `capabilities()` reads the `env` imports. The
    // `wasm:js-string` builtins sit outside `env` for the same reason.
    //
    // `str(1.5)`, `f"{x}"`: the float's text as a VALUE. The host formats it
    // (CPython's shortest round-trip repr, the same routine behind
    // write_f64), since the guest has no float formatter of its own.
    module.imports.push(
        r#"(import "p2w:float" "fmt_f64" (func $fmt_f64 (param f64) (result externref)))"#.into(),
    );
    // `float("0.3")`: the host parses the text. A digit-by-digit reader in
    // the guest is not correctly rounded (it made 0.30000000000000004 of
    // "0.3"); the host's is, and agrees with CPython and the native backend.
    // Whether the text is a number at all is a separate yes/no question
    // (`is_f64`), not a special value of the result: every f64 is a possible
    // parse (`float("nan")`), and a NaN bit pattern used as a signal would
    // not survive a JavaScript host, which may canonicalize NaNs.
    module.imports.push(
        r#"(import "p2w:float" "is_f64" (func $is_f64 (param externref) (result i32)))"#.into(),
    );
    module.imports.push(
        r#"(import "p2w:float" "parse_f64" (func $parse_f64 (param externref) (result f64)))"#
            .into(),
    );
    module
        .globals
        .push("(global $TRUE (ref $BOOL) (struct.new $BOOL (i32.const 1)))".into());
    module
        .globals
        .push("(global $FALSE (ref $BOOL) (struct.new $BOOL (i32.const 0)))".into());
    module
        .globals
        .push("(global $NONE (ref $NONE_T) (struct.new $NONE_T))".into());
    for name in &g.globals {
        module.globals.push(match g.global_reprs.get(name) {
            Some(Repr::Int) => format!("(global $g_{name} (mut i32) (i32.const 0))"),
            Some(Repr::Float) => format!("(global $g_{name} (mut f64) (f64.const 0))"),
            _ => format!("(global $g_{name} (mut (ref null any)) (ref.null eq))"),
        });
    }
    for name in g.classes.keys() {
        module.globals.push(format!(
            "(global $g_class_{name} (mut (ref null $CLASS)) (ref.null $CLASS))"
        ));
    }
    module.elem_declares = method_names;

    module.funcs.push(Func {
        signature: r#"(func $_start (export "_start") (result i32)"#.into(),
        locals: cx
            .locals
            .iter()
            .map(|(name, ty)| format!("(local ${name} {ty})"))
            .collect(),
        body,
    });
    for f in user_funcs {
        module.funcs.push(f);
    }
    for f in runtime_helpers(g.uses_math) {
        module.funcs.push(f);
    }
    for f in class_helpers() {
        module.funcs.push(f);
    }
    for f in method_table_helpers(&g) {
        module.funcs.push(f);
    }
    module
        .globals
        .push("(global $mnames (mut (ref null $ITEMS)) (ref.null $ITEMS))".into());
    for f in raise_helpers(g.uses_try) {
        module.funcs.push(f);
    }
    // Scratch page for batched string marshalling: $marshal_str/$get_value/
    // $get_field move bytes as (ptr, len) through this memory instead of one
    // host call per byte. When libm is spliced the module already has a
    // memory (its layout ends at 16704); scratch starts at 32768 either way,
    // so the two regions never meet. Exported so hosts can read and write it.
    let needs_scratch =
        g.uses_dom_str || g.uses_report || g.uses_fields || g.uses_evidence || g.uses_emit_html;
    if g.uses_random {
        module
            .globals
            .push("(global $rnd (mut i64) (i64.const 1))".into());
        for f in random_helpers() {
            module.funcs.push(f);
        }
    }
    if g.uses_math {
        module.raw.push(crate::math_wat::MATH_MEMORY.to_string());
        module.raw.push(crate::math_wat::MATH_GLOBALS.to_string());
        module.raw.push(crate::math_wat::MATH_FUNCS.to_string());
        module.raw.push(crate::math_wat::MATH_DATA.to_string());
    }
    if g.uses_decimal {
        module.imports.push(
            r#"(import "p2w:float" "fmt_float" (func $fmt_float (param f64) (param i32) (param i32) (result externref)))"#
                .into(),
        );
        module.imports.push(
            r#"(import "p2w:float" "round_f64" (func $round_f64 (param f64) (param i32) (result f64)))"#
                .into(),
        );
        module.funcs.extend(decimal_helpers());
    }
    if g.uses_floordiv {
        module.funcs.push(py_floordiv_helper());
        module.funcs.push(floordiv_helper());
    }
    if g.uses_floormod {
        module.funcs.push(py_mod_helper());
        module.funcs.push(floormod_helper());
    }
    if g.uses_input {
        module
            .imports
            .push(r#"(import "env" "read_char" (func $read_char (result i32)))"#.into());
        module.funcs.push(read_line_helper());
    }
    if g.uses_seed {
        module
            .imports
            .push(r#"(import "env" "seed" (func $seed (result i32)))"#.into());
    }
    if g.uses_temperature {
        module.imports.push(
            r#"(import "env" "read_temperature" (func $read_temperature (result f64)))"#.into(),
        );
    }
    for (m, func) in &g.host_used {
        if let Some(hf) = crate::hostmod::module(m).and_then(|hm| hm.func(func)) {
            module.imports.push(hf.wasm_import(m));
        }
    }
    if g.uses_dom {
        // Host capabilities (the runner provides these): register a click
        // handler by dispatch id, and the demo effects. See INTERACTIVE_WEB.md.
        module
            .imports
            .push(r#"(import "env" "on_click" (func $on_click (param i32)))"#.into());
        module
            .imports
            .push(r#"(import "env" "flash" (func $flash))"#.into());
        module
            .imports
            .push(r#"(import "env" "beep" (func $beep))"#.into());
    }
    // `__dispatch(id)`: the JS side calls this on an event to run the registered
    // zero-arg handler. Ids match `handler_id` (sorted defs). Emitted whenever
    // there ARE zero-arg handlers — NOT only when this source wires them with
    // on(): a converted component's handlers are wired by the HOST from its
    // manifest (browser host-side wiring, LESSON_PLAYER.md), so the extracted
    // source has no on() calls yet the host still needs to drive the exports.
    if !g.handler_defs().is_empty() {
        let mut b = Body::new();
        for (id, name) in g.handler_defs().iter().enumerate() {
            b.push(format!(
                "(if (i32.eq (local.get $id) (i32.const {id})) (then (drop (call $f_{name}))))"
            ));
        }
        module.funcs.push(Func {
            signature: r#"(func $__dispatch (export "__dispatch") (param $id i32)"#.into(),
            locals: vec![],
            body: b,
        });
    }
    // Forward string marshalling (s_begin/s_bytes/s_push + $marshal_str):
    // GC arrays are opaque to the host, so $marshal_str copies the bytes into
    // the scratch page (an in-module loop — no boundary crossings) and hands
    // the host one (ptr, len) per 32K chunk. Before this it was one host call
    // per byte — and in the IDE each of those was wasm -> JS glue -> wasm.
    // Shared by the DOM string ops and report() — emitted once if either is used.
    if needs_scratch {
        // ZERO-COPY: a p2w string IS a JS string, so pushing an argument to
        // the host is one call carrying the externref — no copy, no chunks.
        module
            .imports
            .push(r#"(import "env" "s_str" (func $s_str (param externref)))"#.into());
        let mut b = Body::new();
        b.push("(call $s_str (call $unwrap (call $to_str (local.get $v))))");
        module.funcs.push(Func {
            signature: "(func $marshal_str (param $v (ref null any))".into(),
            locals: vec![],
            body: b,
        });
    }
    if g.uses_dom_str {
        // DOM string ops + reverse marshalling (read an element's value back).
        for imp in [
            r#"(import "env" "dom_set_attr" (func $dom_set_attr))"#,
            r#"(import "env" "dom_set_text" (func $dom_set_text))"#,
            // set_position(sel, x, y): selector via the arg stack, x/y as i32.
            r#"(import "env" "set_position" (func $set_position (param i32) (param i32)))"#,
            // add_element(parent, tag, id): three strings via the arg stack.
            r#"(import "env" "add_element" (func $add_element))"#,
            // The current event's target-relative pointer position.
            r#"(import "env" "pointer_x" (func $pointer_x (result i32)))"#,
            r#"(import "env" "pointer_y" (func $pointer_y (result i32)))"#,
            r#"(import "env" "play_sound" (func $play_sound))"#,
            r#"(import "env" "dom_on" (func $dom_on (param i32)))"#,
            // Reverse marshalling: the element's value comes back as the JS
            // string itself — zero-copy, one call.
            r#"(import "env" "gv_fetch" (func $gv_fetch (result (ref extern))))"#,
            // on_key: pops a key name string + takes the handler id.
            r#"(import "env" "key_on" (func $key_on (param i32)))"#,
        ] {
            module.imports.push(imp.into());
        }
        // $get_value(): with the selector already on the arg stack, fetch the
        // element's value/text and build a string from the returned units.
        let mut b = Body::new();
        b.push("(struct.new $JSSTR (call $gv_fetch))");
        module.funcs.push(Func {
            signature: "(func $get_value (result (ref null any))".into(),
            locals: vec![],
            body: b,
        });
    }
    if g.uses_report {
        // report(score, trace): score passed as an f64 param, trace pushed via
        // $marshal_str; the host reads both as the authoritative outcome.
        module
            .imports
            .push(r#"(import "env" "report" (func $report (param f64)))"#.into());
    }
    if g.uses_evidence {
        // evidence(key, value): structured observables (the ECD evidence model) —
        // both strings, drained by the host into an accumulating list, distinct
        // from the single summary `report`.
        module
            .imports
            .push(r#"(import "env" "evidence" (func $evidence))"#.into());
    }
    if g.uses_emit_html {
        // emit_html(html): a marshalled HTML string the host renders inline (the
        // rich-output / _repr_html_ channel; see docs/RICH_OUTPUT.md).
        module
            .imports
            .push(r#"(import "env" "emit_html" (func $emit_html))"#.into());
    }
    if g.uses_show {
        // $show(x): the _repr_html_ protocol's display. If x is an instance whose
        // class defines `_repr_html_`, call it (mirrors $object_to_str's __str__
        // dispatch) and emit the returned string as HTML; otherwise fall back to
        // printing x as text. uses_show implies uses_emit_html, so $marshal_str
        // and $emit_html are in scope.
        let mut b = Body::new();
        b.push("(if (ref.test (ref $OBJECT) (local.get $x)) (then");
        b.push("  (local.set $cls (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $x))))");
        b.push(format!(
            "  (local.set $m (call $class_lookup_method (local.get $cls) {}))",
            str_lit("_repr_html_")
        ));
        b.push("  (if (ref.test (ref $METHOD) (local.get $m)) (then");
        b.push("    (call $marshal_str (call_ref $MFUNC (local.get $x) (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)) (struct.get $METHOD 0 (ref.cast (ref $METHOD) (local.get $m)))))");
        b.push("    (call $emit_html)");
        b.push("    (return)");
        b.push("  ))");
        b.push("))");
        // Fallback: print x as text, then a newline (matches print()).
        b.push("(call $print_value (local.get $x))");
        b.push("(call $write_char (i32.const 10))");
        module.funcs.push(Func {
            signature: "(func $show (param $x (ref null any))".into(),
            locals: vec![
                "(local $cls (ref null $CLASS))".into(),
                "(local $m (ref null any))".into(),
            ],
            body: b,
        });
    }
    if g.uses_fields {
        // Field storage (per-learner persistence): set_field stores the last two
        // pushed strings (key, value); get_field reads a value back via reverse
        // marshalling (gf_fetch -> length, gf_read -> chunks), like $get_value.
        for imp in [
            r#"(import "env" "set_field" (func $set_field))"#,
            r#"(import "env" "gf_fetch" (func $gf_fetch (result (ref extern))))"#,
        ] {
            module.imports.push(imp.into());
        }
        let mut b = Body::new();
        b.push("(struct.new $JSSTR (call $gf_fetch))");
        module.funcs.push(Func {
            signature: "(func $get_field (result (ref null any))".into(),
            locals: vec![],
            body: b,
        });
    }
    if g.uses_files {
        // File capability: `file_open` takes the (name, mode) strings and
        // answers a handle, or -1 when the host refuses the name (the
        // per-filename capability check lives host-side — HOST_INTERFACE.md,
        // same width as get_field). Strings cross the same two ways
        // `write_str`/`get_field` already do (`$unwrap` out, `$JSSTR`-wrapped
        // externref back).
        for imp in [
            r#"(import "env" "file_open" (func $host_file_open (param externref externref) (result i32)))"#,
            // Nullable `externref` (not `(ref extern)`): wasmtime's typed
            // `func_wrap` always returns an externref through `Option<Rooted
            // <ExternRef>>`, never a provably-non-null one — the mismatch
            // this caught was `(ref extern)` here against that at the host
            // (`incompatible import type`). `ref.as_non_null` at the call
            // site narrows it back (these two never actually return null).
            r#"(import "env" "file_readline" (func $host_file_readline (param i32) (result externref)))"#,
            r#"(import "env" "file_read" (func $host_file_read (param i32) (result externref)))"#,
            r#"(import "env" "file_write" (func $host_file_write (param i32 externref)))"#,
            r#"(import "env" "file_close" (func $host_file_close (param i32)))"#,
        ] {
            module.imports.push(imp.into());
        }
        let mut b = Body::new();
        for (v, what) in [("$name", "a file's name"), ("$mode", "a file's mode")] {
            b.push(format!(
                "(if (i32.eqz (call $is_str (local.get {v}))) (then (call $raise_file_text (local.get {v}) {})))",
                str_lit(what)
            ));
        }
        b.push(
            "(local.set $h (call $host_file_open (call $unwrap (local.get $name)) (call $unwrap (local.get $mode))))",
        );
        b.push("(if (i32.lt_s (local.get $h) (i32.const 0)) (then (call $raise_file_not_found (local.get $name))))");
        b.push("(struct.new $FILE (local.get $h))");
        module.funcs.push(Func {
            signature: "(func $file_open (param $name (ref null any)) (param $mode (ref null any)) (result (ref null any))"
                .into(),
            locals: vec!["(local $h i32)".into()],
            body: b,
        });

        // The five dispatched methods, each: a non-`$FILE` receiver falls
        // back to ordinary method dispatch (`$call_method`, the same
        // mechanism string methods use) — so a user class may still define
        // its own `__enter__`/`__exit__` (needed for `with` to keep working
        // on plain classes, already verified) or even reuse these names.
        let handle = "(struct.get $FILE 0 (ref.cast (ref $FILE) (local.get $self)))";
        // (name, the file-specific op, whether `op` is void and needs a
        // trailing `None` appended, whether it reads `write`'s one argument
        // out of the fallback path's packed `$args`).
        for (name, op, void) in [
            (
                "$file_readline",
                format!(
                    "(struct.new $JSSTR (ref.as_non_null (call $host_file_readline {handle})))"
                ),
                false,
            ),
            (
                "$file_read",
                format!("(struct.new $JSSTR (ref.as_non_null (call $host_file_read {handle})))"),
                false,
            ),
            (
                "$file_close",
                format!("(call $host_file_close {handle})"),
                true,
            ),
            ("$file_enter", "(local.get $self)".to_string(), false),
            (
                "$file_exit",
                format!("(call $host_file_close {handle})"),
                true,
            ),
        ] {
            let mut b = Body::new();
            b.push("(if (i32.eqz (ref.test (ref $FILE) (local.get $self)))");
            b.push_in(
                1,
                "(then (return (call $call_method (local.get $self) (local.get $name) (local.get $args)))))",
            );
            b.push(op);
            if void {
                b.push("(global.get $NONE)");
            }
            module.funcs.push(Func {
                signature: format!(
                    "(func {name} (param $self (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                ),
                locals: vec![],
                body: b,
            });
        }

        // `write(text)` is its own function (not part of the loop above): it
        // needs its one argument unpacked from the fallback path's packed
        // `$args`, and returns the character count written (matching real
        // Python's `write()`, and `debug.rs`'s file support — not `None`).
        let mut b = Body::new();
        b.push("(if (i32.eqz (ref.test (ref $FILE) (local.get $self)))");
        b.push_in(
            1,
            "(then (return (call $call_method (local.get $self) (local.get $name) (local.get $args)))))",
        );
        b.push("(local.set $text (array.get $ITEMS (struct.get $LIST 1 (ref.cast (ref $LIST) (local.get $args))) (i32.const 0)))");
        b.push(format!(
            "(if (i32.eqz (call $is_str (local.get $text))) (then (call $raise_file_text (local.get $text) {})))",
            str_lit("what write() is given")
        ));
        b.push(format!(
            "(call $host_file_write {handle} (call $unwrap (local.get $text)))"
        ));
        b.push("(call $box (call $slen (local.get $text)))");
        module.funcs.push(Func {
            signature: "(func $file_write (param $self (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))".into(),
            locals: vec!["(local $text (ref null any))".into()],
            body: b,
        });
    }
    if g.uses_timer {
        module
            .imports
            .push(r#"(import "env" "every" (func $every (param i32) (param i32)))"#.into());
        module
            .imports
            .push(r#"(import "env" "on_frame" (func $on_frame (param i32)))"#.into());
    }
    if g.uses_try {
        crate::throws::throw_errors(&mut module, g.uses_error_text, &str_lit(""));
    }
    // Drain the literal intern table LAST — helpers emitted above (including
    // the conditional blocks: random, floordiv, input …) register literals
    // through push_text/str_lit too, so draining any earlier loses theirs.
    STR_LITS.with(|t| {
        for (i, text) in t.borrow().iter().enumerate() {
            module.imports.push(format!(
                r#"(import "'" "{}" (global $lit{i} (ref extern)))"#,
                wat_escape(text)
            ));
        }
    });
    Ok(module.render())
}

/// Emit `write_char` calls spelling out `text` (for runtime messages).
fn push_text(b: &mut Body, depth: usize, text: &str) {
    // Message text is an interned literal written in ONE host call. The old
    // form emitted a write_char instruction per character — ~5 bytes of code
    // section per byte of message, across ~100 raise sites; literal-heavy
    // code paid it worst.
    b.push_in(
        depth,
        format!("(call $write_str (call $unwrap {}))", str_lit(text)),
    );
}

/// Emit a table message (`crate::messages`): static runs go out through
/// `push_text` as interned literals; each `{slot}` calls `fill`, which emits
/// the wasm that prints that runtime value. Keeping the split here means the
/// template in the table is the ONLY copy of the text.
fn push_msg(
    b: &mut Body,
    depth: usize,
    m: &crate::messages::Msg,
    mut fill: impl FnMut(&mut Body, usize, &str),
) {
    let mut rest = m.text;
    while let Some(i) = rest.find('{') {
        if i > 0 {
            push_text(b, depth, &rest[..i]);
        }
        let end = i + rest[i..].find('}').expect("unclosed {slot} in message");
        fill(b, depth, &rest[i + 1..end]);
        rest = &rest[end + 1..];
    }
    if !rest.is_empty() {
        push_text(b, depth, rest);
    }
}

/// An error: print `m` on a line of its own, then stop. In a program with
/// `try`, `throws.rs` turns this into throwing it.
fn push_raise(
    b: &mut Body,
    depth: usize,
    m: &'static crate::messages::Msg,
    fill: impl FnMut(&mut Body, usize, &str),
) {
    let from = b.len();
    b.push_in(depth, "(call $write_char (i32.const 10))");
    push_msg(b, depth, m, fill);
    b.push_in(depth, "(call $write_char (i32.const 10))");
    b.push_in(depth, "unreachable");
    b.mark_raise(from, m);
}

/// `push_msg` filler for messages that have no slots.
fn no_slots(_: &mut Body, _: usize, slot: &str) {
    unreachable!("message has unexpected slot {{{slot}}}");
}

/// `push_msg` filler for the common single `{type}` slot: the runtime type
/// name of `$r`.
fn type_of_r(b: &mut Body, depth: usize, _slot: &str) {
    b.push_in(depth, "(call $type_name (local.get $r))");
}

/// The error-raising runtime: each $raise_* prints a Python-style message
/// (on its own line) through write_char, then traps (`push_raise`). Bodies end
/// in `unreachable`, so call sites in value position add their own trailing
/// `unreachable` to satisfy the validator.
fn raise_helpers(uses_try: bool) -> Vec<Func> {
    let mut fs = Vec::new();

    // $type_name: print the Python type name of a value.
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r)) (then (call $write_char (i32.const 115)) (call $write_char (i32.const 116)) (call $write_char (i32.const 114)) (return)))");
    b.push("(if (ref.is_null (local.get $r))");
    b.push_in(1, "(then");
    push_text(&mut b, 2, "unassigned");
    b.push_in(1, "(return))");
    b.push(")");
    for (test, name) in [
        ("(ref.test (ref i31) (local.get $r))", "int"),
        ("(ref.test (ref $INT) (local.get $r))", "int"),
        ("(ref.test (ref $BOOL) (local.get $r))", "bool"),
        ("(ref.test (ref $FLOAT) (local.get $r))", "float"),
        ("(call $is_str (local.get $r))", "str"),
        ("(ref.test (ref $LIST) (local.get $r))", "list"),
        ("(ref.test (ref $TUPLE) (local.get $r))", "tuple"),
        ("(call $is_frozen (local.get $r))", "frozenset"),
        ("(ref.test (ref $SET) (local.get $r))", "set"),
        ("(ref.test (ref $DICT) (local.get $r))", "dict"),
        ("(ref.test (ref $NONE_T) (local.get $r))", "NoneType"),
        (
            "(call $iter_kind_is (local.get $r) (i32.const 0))",
            "list_iterator",
        ),
        (
            "(call $iter_kind_is (local.get $r) (i32.const 1))",
            "tuple_iterator",
        ),
        (
            "(call $iter_kind_is (local.get $r) (i32.const 2))",
            "str_ascii_iterator",
        ),
        (
            "(call $iter_kind_is (local.get $r) (i32.const 3))",
            "dict_keyiterator",
        ),
        (
            "(call $iter_kind_is (local.get $r) (i32.const 4))",
            "set_iterator",
        ),
    ] {
        b.push(format!("(if {test}"));
        b.push_in(1, "(then");
        push_text(&mut b, 2, name);
        b.push_in(1, "(return))");
        b.push(")");
    }
    // Instances report their class name (e.g. AttributeError messages).
    b.push("(if (ref.test (ref $OBJECT) (local.get $r))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(call $print_str (struct.get $CLASS 0 (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $r)))))",
    );
    b.push_in(1, "(return))");
    b.push(")");
    push_text(&mut b, 0, "object");
    fs.push(Func {
        signature: "(func $type_name (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $ITER) (local.get $r))) (then (return (i32.const 0))))");
    b.push("(i32.eq (struct.get $ITER 2 (ref.cast (ref $ITER) (local.get $r))) (local.get $k))");
    fs.push(Func {
        signature: "(func $iter_kind_is (param $r (ref null any)) (param $k i32) (result i32)"
            .into(),
        locals: vec![],
        body: b,
    });

    // $raise_type_num: numeric operation on a non-number. A null here means
    // a function local read before assignment — that's a NameError.
    let mut b = Body::new();
    b.push("(if (ref.is_null (local.get $r))");
    b.push_in(1, "(then");
    push_raise(
        &mut b,
        2,
        &crate::messages::NAME_USE_BEFORE_ASSIGN,
        no_slots,
    );
    b.push_in(1, ")");
    b.push(")");
    push_raise(&mut b, 0, &crate::messages::TYPE_EXPECTED_NUMBER, type_of_r);
    fs.push(Func {
        signature: "(func $raise_type_num (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $need_set: a variable's value, or NameError when it has none yet. Only
    // reads that might come too early call it (`unset.rs`).
    let mut b = Body::new();
    b.push("(if (ref.is_null (local.get $r)) (then (call $raise_type_num (local.get $r))))");
    b.push("(local.get $r)");
    fs.push(Func {
        signature: "(func $need_set (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_join_item / $raise_file_text: an item of join()'s list, or a
    // file's name, mode or text, that isn't a string.
    let mut b = Body::new();
    push_raise(
        &mut b,
        0,
        &crate::messages::TYPE_JOIN_ITEM,
        |b, d, slot| match slot {
            "index" => b.push_in(d, "(call $write_i32 (local.get $i))"),
            _ => b.push_in(d, "(call $type_name (local.get $r))"),
        },
    );
    fs.push(Func {
        signature: "(func $raise_join_item (param $r (ref null any)) (param $i i32)".into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    push_raise(
        &mut b,
        0,
        &crate::messages::TYPE_FILE_TEXT,
        |b, d, slot| match slot {
            "what" => b.push_in(d, "(call $write_str (call $unwrap (local.get $what)))"),
            _ => b.push_in(d, "(call $type_name (local.get $r))"),
        },
    );
    fs.push(Func {
        signature: "(func $raise_file_text (param $r (ref null any)) (param $what (ref null any))"
            .into(),
        locals: vec![],
        body: b,
    });

    // $raise_float_dunder: a __float__ method returned something not a float.
    let mut b = Body::new();
    push_raise(
        &mut b,
        0,
        &crate::messages::TYPE_FLOAT_RETURNED_NON_FLOAT,
        type_of_r,
    );
    fs.push(Func {
        signature: "(func $raise_float_dunder (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_matmul: `@` that neither operand's class defines.
    let mut b = Body::new();
    push_raise(
        &mut b,
        0,
        &crate::messages::TYPE_UNSUPPORTED_OPERAND,
        |b, d, slot| match slot {
            "op" => push_text(b, d, "@"),
            "left" => b.push_in(d, "(call $type_name (local.get $a))"),
            _ => b.push_in(d, "(call $type_name (local.get $b))"),
        },
    );
    fs.push(Func {
        signature: "(func $raise_matmul (param $a (ref null any)) (param $b (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_index: subscript position out of range.
    let mut b = Body::new();
    push_raise(
        &mut b,
        0,
        &crate::messages::INDEX_OUT_OF_RANGE,
        |b, d, _| {
            b.push_in(d, "(if (call $is_str (local.get $r))");
            b.push_in(d + 1, "(then");
            push_text(b, d + 2, "string");
            b.push_in(d + 1, ")");
            b.push_in(d + 1, "(else");
            push_text(b, d + 2, "list");
            b.push_in(d + 1, ")");
            b.push_in(d, ")");
        },
    );
    fs.push(Func {
        signature: "(func $raise_index (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_pop_empty / $raise_pop_range / $raise_pop_empty_set /
    // $raise_list_remove: the wording CPython uses for `pop` and `remove`,
    // which it keeps apart from subscript errors. The rest are messages with
    // nothing to fill in.
    for (fname, msg) in [
        ("$raise_input_end", &crate::messages::INPUT_END),
        ("$raise_math_domain", &crate::messages::MATH_DOMAIN),
        ("$raise_math_range", &crate::messages::MATH_RANGE),
        ("$raise_int_inf", &crate::messages::INT_FROM_INFINITY),
        ("$raise_int_nan", &crate::messages::INT_FROM_NAN),
        ("$raise_shift_neg", &crate::messages::SHIFT_NEGATIVE),
        ("$raise_pow_complex", &crate::messages::POW_COMPLEX),
        ("$raise_empty_sep", &crate::messages::VALUE_EMPTY_SEPARATOR),
        ("$raise_update_pairs", &crate::messages::TYPE_UPDATE_PAIRS),
        (
            "$raise_set_one_arg",
            &crate::messages::TYPE_SET_ONE_ARGUMENT,
        ),
        ("$raise_list_remove", &crate::messages::VALUE_LIST_REMOVE),
        ("$raise_pop_empty", &crate::messages::INDEX_POP_EMPTY),
        ("$raise_pop_range", &crate::messages::INDEX_POP_RANGE),
        ("$raise_pop_empty_set", &crate::messages::KEY_POP_EMPTY_SET),
    ] {
        let mut b = Body::new();
        push_raise(&mut b, 0, msg, no_slots);
        fs.push(Func {
            signature: format!("(func {fname}"),
            locals: vec![],
            body: b,
        });
    }

    // $raise_key: dict lookup miss; the key prints in repr form.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::KEY_MISSING, |b, d, _| {
        b.push_in(d, "(call $print_repr (local.get $k))");
    });
    fs.push(Func {
        signature: "(func $raise_key (param $k (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_zero_div
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::ZERO_DIVISION, no_slots);
    fs.push(Func {
        signature: "(func $raise_zero_div".into(),
        locals: vec![],
        body: b,
    });

    // $raise_file_not_found: `open()` asked for a name the host never staged
    // (the capability check — see HOST_INTERFACE.md, "not for student code"
    // on `wasi:filesystem` — lives host-side, same width as `get_field`; this
    // is just reporting what the host already said no to). `$name` prints
    // raw (`$print_str`, not `$print_repr`): the message text already quotes
    // the slot itself.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::FILE_NOT_FOUND, |b, d, _| {
        b.push_in(d, "(call $print_str (local.get $name))");
    });
    fs.push(Func {
        signature: "(func $raise_file_not_found (param $name (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_user: `raise Name(message)`. Prints `Name: message` on its own
    // line (only `Name` when the message is empty), the last line of
    // CPython's traceback for an uncaught raise, then traps. `$name` and
    // `$msg` are strings: the parser already turned the argument into
    // str(argument), or repr() for KeyError.
    // With `try`, its class number comes first, for a clause to match.
    let mut b = Body::new();
    b.push("(call $write_char (i32.const 10))");
    b.push("(call $print_str (local.get $name))");
    b.push("(if (i32.ne (call $py_len (local.get $msg)) (i32.const 0))");
    b.push_in(
        1,
        "(then (call $write_char (i32.const 58)) (call $write_char (i32.const 32)) (call $print_str (local.get $msg))))",
    );
    b.push("(call $write_char (i32.const 10))");
    b.push("unreachable");
    b.mark_raise(0, &crate::messages::RAISED);
    let class = if uses_try { " (param $class i32)" } else { "" };
    fs.push(Func {
        signature: format!(
            "(func $raise_user{class} (param $name (ref null any)) (param $msg (ref null any))"
        ),
        locals: vec![],
        body: b,
    });

    // $raise_overflow: whole-number arithmetic left the 32-bit range.
    //
    // CPython's ints are arbitrary precision, so this is a real divergence —
    // but the alternative was WRAPPING SILENTLY, which gave a wrong answer with
    // no indication. Failing loudly is strictly better; widening to 64 bits (or
    // further) is a separate piece of work tied to the value model.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::INT_OVERFLOW, no_slots);
    fs.push(Func {
        signature: "(func $raise_overflow".into(),
        locals: vec![],
        body: b,
    });

    // $raise_pow_float: `**` with a fractional exponent.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::TYPE_POW_FRACTIONAL, no_slots);
    fs.push(Func {
        signature: "(func $raise_pow_float".into(),
        locals: vec![],
        body: b,
    });

    // $ck32: narrow a 64-bit intermediate back to i32, trapping if it does not
    // fit. Every whole-number `+`, `-`, `*` and `**` routes through here, so
    // overflow is caught in one place rather than at each operator.
    let mut b = Body::new();
    b.push("(if (i64.ne (i64.extend_i32_s (i32.wrap_i64 (local.get $r))) (local.get $r))");
    b.push_in(1, "(then (call $raise_overflow))");
    b.push(")");
    b.push("(i32.wrap_i64 (local.get $r))");
    fs.push(Func {
        signature: "(func $ck32 (param $r i64) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $f_to_i: a float toward zero as a whole number, as int() gives it.
    // Infinity and nan have none, and one past 32 bits is an overflow like
    // any other whole number that is.
    let mut b = Body::new();
    b.push("(if (f64.ne (local.get $x) (local.get $x)) (then (call $raise_int_nan)))");
    b.push("(if (f64.eq (f64.abs (local.get $x)) (f64.const inf)) (then (call $raise_int_inf)))");
    b.push("(local.set $x (f64.trunc (local.get $x)))");
    b.push("(if (i32.or (f64.lt (local.get $x) (f64.const -2147483648)) (f64.gt (local.get $x) (f64.const 2147483647))) (then (call $raise_overflow)))");
    b.push("(i32.trunc_f64_s (local.get $x))");
    fs.push(Func {
        signature: "(func $f_to_i (param $x f64) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $math_ck: `r`, a math function's answer for `x`, or the error CPython
    // raises: nan from a number is a domain error, and infinity from a finite
    // one is past the range, or at a pole (log(0)) a domain error.
    let mut b = Body::new();
    b.push("(if (i32.and (f64.ne (local.get $r) (local.get $r)) (f64.eq (local.get $x) (local.get $x))) (then (call $raise_math_domain)))");
    b.push("(if (i32.and (f64.eq (f64.abs (local.get $r)) (f64.const inf)) (f64.lt (f64.abs (local.get $x)) (f64.const inf)))");
    b.push_in(
        1,
        "(then (if (local.get $pole) (then (call $raise_math_domain))) (call $raise_math_range)))",
    );
    b.push("(local.get $r)");
    fs.push(Func {
        signature: "(func $math_ck (param $x f64) (param $r f64) (param $pole i32) (result f64)"
            .into(),
        locals: vec![],
        body: b,
    });

    // $pow_ck: the same for `r`, x to the power y. `x ** y` ($op 1) and
    // math.pow (0) call the same trouble by different names.
    let mut b = Body::new();
    b.push("(if (i32.and (f64.ne (local.get $r) (local.get $r)) (i32.and (f64.eq (local.get $x) (local.get $x)) (f64.eq (local.get $y) (local.get $y))))");
    b.push_in(
        1,
        "(then (if (local.get $op) (then (call $raise_pow_complex))) (call $raise_math_domain)))",
    );
    b.push("(if (i32.and (f64.eq (f64.abs (local.get $r)) (f64.const inf)) (i32.and (f64.lt (f64.abs (local.get $x)) (f64.const inf)) (f64.lt (f64.abs (local.get $y)) (f64.const inf))))");
    b.push_in(1, "(then");
    b.push_in(2, "(if (f64.eq (local.get $x) (f64.const 0)) (then (if (local.get $op) (then (call $raise_zero_div))) (call $raise_math_domain)))");
    b.push_in(2, "(call $raise_math_range)))");
    b.push("(local.get $r)");
    fs.push(Func {
        signature: "(func $pow_ck (param $x f64) (param $y f64) (param $r f64) (param $op i32) (result f64)".into(),
        locals: vec![],
        body: b,
    });

    // Is this universal value a string? Strings are $JSSTR wrappers, so
    // this is one native ref.test — no host call, no is_subtype landmines.
    let mut b = Body::new();
    b.push("(ref.test (ref $JSSTR) (local.get $v))");
    fs.push(Func {
        signature: "(func $is_str (param $v (ref null any)) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $unwrap: the JS string inside a $JSSTR value.
    let mut b = Body::new();
    b.push("(struct.get $JSSTR 0 (ref.cast (ref $JSSTR) (local.get $v)))");
    fs.push(Func {
        signature: "(func $unwrap (param $v (ref null any)) (result (ref extern))".into(),
        locals: vec![],
        body: b,
    });

    // String primitive wrappers over the builtins: $slen = length, $sat =
    // charCodeAt — both take the INTERNALIZED value straight from the
    // universal representation, so old array-walk bodies keep their shape.
    let mut b = Body::new();
    b.push("(call $js_length (call $unwrap (local.get $s)))");
    fs.push(Func {
        signature: "(func $slen (param $s (ref null any)) (result i32)".into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    b.push("(call $js_charCodeAt (call $unwrap (local.get $s)) (local.get $i))");
    fs.push(Func {
        signature: "(func $sat (param $s (ref null any)) (param $i i32) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $finish: a built $U16S code-unit buffer becomes the string VALUE —
    // fromCharCodeArray then internalize. Every string-builder helper ends
    // its body with this instead of returning the raw buffer.
    let mut b = Body::new();
    b.push("(struct.new $JSSTR (call $js_fromCharCodeArray (ref.cast (ref $U16S) (local.get $buf)) (i32.const 0) (array.len (ref.cast (ref $U16S) (local.get $buf)))))");
    fs.push(Func {
        signature: "(func $finish (param $buf (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $scopy: copy N code units into a $U16S buffer from EITHER a string
    // (charCodeAt) or another buffer (array.get) — the old array.copy sites,
    // source-polymorphic because builders sometimes stage through buffers.
    let mut b = Body::new();
    b.push("(local.set $isstr (call $is_str (local.get $src)))");
    b.push("(block $done (loop $next");
    b.push_in(1, "(br_if $done (i32.ge_u (local.get $i) (local.get $n)))");
    b.push_in(1, "(array.set $U16S (ref.cast (ref $U16S) (local.get $dst)) (i32.add (local.get $dpos) (local.get $i))");
    b.push_in(2, "(if (result i32) (local.get $isstr)");
    b.push_in(
        3,
        "(then (call $sat (local.get $src) (i32.add (local.get $spos) (local.get $i))))",
    );
    b.push_in(3, "(else (array.get_u $U16S (ref.cast (ref $U16S) (local.get $src)) (i32.add (local.get $spos) (local.get $i))))))");
    b.push_in(1, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(1, "(br $next)))");
    fs.push(Func {
        signature: "(func $scopy (param $dst (ref null any)) (param $dpos i32) (param $src (ref null any)) (param $spos i32) (param $n i32)".into(),
        locals: vec!["(local $i i32)".into(), "(local $isstr i32)".into()],
        body: b,
    });

    // Typed-slot arithmetic inlines the i64 widen at each site; only the
    // unary negation keeps a helper (and $ck32 stays the shared trap gate).
    let mut b = Body::new();
    b.push("(call $ck32 (i64.sub (i64.const 0) (i64.extend_i32_s (local.get $a))))");
    fs.push(Func {
        signature: "(func $i_neg (param $a i32) (result i32)".into(),
        locals: vec![],
        body: b,
    });
    // $f_div: float division with Python's zero check (silent inf would be a
    // wrong answer — same reasoning as $py_div).
    let mut b = Body::new();
    b.push("(if (f64.eq (local.get $b) (f64.const 0)) (then (call $raise_zero_div)))");
    b.push("(f64.div (local.get $a) (local.get $b))");
    fs.push(Func {
        signature: "(func $f_div (param $a f64) (param $b f64) (result f64)".into(),
        locals: vec![],
        body: b,
    });

    // $raise_index_type: a list/tuple index that isn't a whole number.
    let mut b = Body::new();
    push_raise(
        &mut b,
        0,
        &crate::messages::TYPE_INDEX_NOT_INT,
        |b, d, slot| match slot {
            "seq" => b.push_in(d, "(call $type_name (local.get $r))"),
            _ => b.push_in(d, "(call $type_name (local.get $k))"),
        },
    );
    fs.push(Func {
        signature: "(func $raise_index_type (param $r (ref null any)) (param $k (ref null any))"
            .into(),
        locals: vec![],
        body: b,
    });

    // Type-name-bearing raisers that differ only in their message.
    for (fname, m) in [
        ("$raise_no_len", &crate::messages::TYPE_NO_LEN),
        ("$raise_not_sub", &crate::messages::TYPE_NOT_SUBSCRIPTABLE),
        (
            "$raise_no_item_assign",
            &crate::messages::TYPE_NO_ITEM_ASSIGN,
        ),
        ("$raise_no_append", &crate::messages::ATTR_NO_APPEND),
        ("$raise_not_iter", &crate::messages::TYPE_ARG_NOT_ITERABLE),
        ("$raise_in_str", &crate::messages::TYPE_IN_STRING_LEFT),
        ("$raise_no_str", &crate::messages::TYPE_STR_UNSUPPORTED),
        ("$raise_unhashable", &crate::messages::TYPE_UNHASHABLE),
    ] {
        let mut b = Body::new();
        push_raise(&mut b, 0, m, type_of_r);
        fs.push(Func {
            signature: format!("(func {fname} (param $r (ref null any))"),
            locals: vec![],
            body: b,
        });
    }

    // $raise_not_iterable: `for x in <something you cannot go through>`.
    //
    // Says what a for loop CAN go through, and offers range() — which is what
    // the student almost always wanted when the value is a number.
    let mut b = Body::new();
    push_raise(
        &mut b,
        0,
        &crate::messages::TYPE_FOR_NOT_ITERABLE,
        type_of_r,
    );
    fs.push(Func {
        signature: "(func $raise_not_iterable (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });
    // --- Iterators -------------------------------------------------------
    //
    // `iter(x)` of a list, tuple, str, dict or set is an $ITER: the sequence
    // (a dict's keys and a set's items as a list), a position, and the kind,
    // which only names it (`list_iterator`, ...). A loop consumes one lazily,
    // so after a `break`, `next(it)` goes on where the loop stopped, as in
    // CPython. An instance is gone through via its __iter__. What would end
    // only by an exception p2w can't catch yet (an object with __next__,
    // which raises StopIteration, or __getitem__ alone, ended by IndexError)
    // is refused with that reason ($raise_iter_needs_exc).
    for (fname, msg, slot) in [
        (
            "$raise_stop_iteration",
            &crate::messages::STOP_ITERATION,
            false,
        ),
        (
            "$raise_not_iterator",
            &crate::messages::TYPE_NOT_AN_ITERATOR,
            true,
        ),
        (
            "$raise_obj_not_iterable",
            &crate::messages::TYPE_OBJ_NOT_ITERABLE,
            true,
        ),
        (
            "$raise_iter_needs_exc",
            &crate::messages::ITER_NEEDS_EXCEPTIONS,
            true,
        ),
        (
            "$raise_iter_non_iterator",
            &crate::messages::TYPE_ITER_NON_ITERATOR,
            true,
        ),
    ] {
        let mut b = Body::new();
        push_raise(&mut b, 0, msg, type_of_r);
        let param = if slot {
            " (param $r (ref null any))"
        } else {
            ""
        };
        fs.push(Func {
            signature: format!("(func {fname}{param}"),
            locals: vec![],
            body: b,
        });
    }
    let empty = "(struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0))";
    let iter_name = str_lit("__iter__");
    let next_name = str_lit("__next__");
    let getitem_name = str_lit("__getitem__");

    // $loop_src: what a loop actually walks. An instance is replaced by
    // what its __iter__ returns, which must be an iterator, as CPython
    // requires: an $ITER (iter(...) of something). An instance with
    // __next__ could only be ended by StopIteration; anything else is
    // CPython's "iter() returned non-iterator".
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $OBJECT) (local.get $x))) (then (return (local.get $x))))");
    b.push(format!(
        "(if (call $obj_has (local.get $x) {iter_name}) (then"
    ));
    b.push_in(
        1,
        format!("(local.set $y (call $call_method (local.get $x) {iter_name} {empty}))"),
    );
    b.push_in(
        1,
        "(if (ref.test (ref $ITER) (local.get $y)) (then (return (local.get $y))))",
    );
    b.push_in(1, format!("(if (i32.and (ref.test (ref $OBJECT) (local.get $y)) (call $obj_has (local.get $y) {next_name})) (then (call $raise_iter_needs_exc (local.get $x)) (unreachable)))"));
    b.push_in(
        1,
        "(call $raise_iter_non_iterator (local.get $y)) (unreachable)))",
    );
    b.push(format!("(if (i32.or (call $obj_has (local.get $x) {next_name}) (call $obj_has (local.get $x) {getitem_name})) (then (call $raise_iter_needs_exc (local.get $x)) (unreachable)))"));
    b.push("(call $raise_obj_not_iterable (local.get $x))");
    b.push("unreachable");
    fs.push(Func {
        signature: "(func $loop_src (param $x (ref null any)) (result (ref null any))".into(),
        locals: vec!["(local $y (ref null any))".into()],
        body: b,
    });

    // $as_seq: what a builtin that takes an iterable (list, sum, sorted, ...)
    // walks: $loop_src, then an iterator's remaining items as a list (the
    // iterator is used up, as consuming it in CPython leaves it).
    let mut b = Body::new();
    b.push("(local.set $x (call $loop_src (local.get $x)))");
    b.push("(if (i32.eqz (ref.test (ref $ITER) (local.get $x))) (then (return (local.get $x))))");
    b.push("(local.set $it (ref.cast (ref $ITER) (local.get $x)))");
    b.push(format!("(local.set $l (ref.cast (ref $LIST) {empty}))"));
    b.push("(block $done (loop $next");
    b.push_in(1, "(br_if $done (i32.ge_s (struct.get $ITER 1 (local.get $it)) (call $py_iter_len (struct.get $ITER 0 (local.get $it)))))");
    b.push_in(1, "(drop (call $list_append (local.get $l) (call $py_index (struct.get $ITER 0 (local.get $it)) (struct.get $ITER 1 (local.get $it)))))");
    b.push_in(1, "(struct.set $ITER 1 (local.get $it) (i32.add (struct.get $ITER 1 (local.get $it)) (i32.const 1)))");
    b.push_in(1, "(br $next)))");
    b.push("(local.get $l)");
    fs.push(Func {
        signature: "(func $as_seq (param $x (ref null any)) (result (ref null any))".into(),
        locals: vec![
            "(local $it (ref null $ITER))".into(),
            "(local $l (ref null $LIST))".into(),
        ],
        body: b,
    });

    // $iter_has / $iter_item: a loop's test and its next item. An $ITER
    // advances its own position; anything else is walked by index.
    let mut b = Body::new();
    b.push("(if (ref.test (ref $ITER) (local.get $x)) (then (return (i32.lt_s (struct.get $ITER 1 (ref.cast (ref $ITER) (local.get $x))) (call $py_iter_len (struct.get $ITER 0 (ref.cast (ref $ITER) (local.get $x))))))))");
    b.push("(i32.lt_s (local.get $i) (call $py_iter_len (local.get $x)))");
    fs.push(Func {
        signature: "(func $iter_has (param $x (ref null any)) (param $i i32) (result i32)".into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    b.push("(if (ref.test (ref $ITER) (local.get $x)) (then");
    b.push_in(1, "(local.set $it (ref.cast (ref $ITER) (local.get $x)))");
    b.push_in(1, "(local.set $v (call $py_index (struct.get $ITER 0 (local.get $it)) (struct.get $ITER 1 (local.get $it))))");
    b.push_in(1, "(struct.set $ITER 1 (local.get $it) (i32.add (struct.get $ITER 1 (local.get $it)) (i32.const 1)))");
    b.push_in(1, "(return (local.get $v))))");
    b.push("(call $py_index (local.get $x) (local.get $i))");
    fs.push(Func {
        signature:
            "(func $iter_item (param $x (ref null any)) (param $i i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $it (ref null $ITER))".into(),
            "(local $v (ref null any))".into(),
        ],
        body: b,
    });

    // $py_iter: `iter(x)`.
    let mut b = Body::new();
    b.push("(if (ref.test (ref $ITER) (local.get $x)) (then (return (local.get $x))))");
    b.push("(local.set $x (call $loop_src (local.get $x)))");
    b.push("(if (ref.test (ref $ITER) (local.get $x)) (then (return (local.get $x))))");
    b.push("(if (ref.test (ref $LIST) (local.get $x)) (then (return (struct.new $ITER (local.get $x) (i32.const 0) (i32.const 0)))))");
    b.push("(if (ref.test (ref $TUPLE) (local.get $x)) (then (return (struct.new $ITER (local.get $x) (i32.const 0) (i32.const 1)))))");
    b.push("(if (call $is_str (local.get $x)) (then (return (struct.new $ITER (local.get $x) (i32.const 0) (i32.const 2)))))");
    b.push("(if (ref.test (ref $DICT) (local.get $x)) (then (return (struct.new $ITER (call $py_list (local.get $x)) (i32.const 0) (i32.const 3)))))");
    b.push("(if (ref.test (ref $SET) (local.get $x)) (then (return (struct.new $ITER (call $py_list (local.get $x)) (i32.const 0) (i32.const 4)))))");
    b.push("(call $raise_not_iterable (local.get $x))");
    b.push("unreachable");
    fs.push(Func {
        signature: "(func $py_iter (param $x (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $py_next: `next(it)` / `next(it, default)`. An instance's __next__
    // runs (one call needs no exception); an exhausted iterator gives the
    // default, or StopIteration.
    let mut b = Body::new();
    b.push("(if (ref.test (ref $ITER) (local.get $x)) (then");
    b.push_in(1, "(if (call $iter_has (local.get $x) (i32.const 0)) (then (return (call $iter_item (local.get $x) (i32.const 0)))))");
    b.push_in(1, "(if (local.get $has) (then (return (local.get $dflt))))");
    b.push_in(1, "(call $raise_stop_iteration) (unreachable)))");
    b.push(format!("(if (call $obj_has (local.get $x) {next_name}) (then (return (call $call_method (local.get $x) {next_name} {empty}))))"));
    b.push("(call $raise_not_iterator (local.get $x))");
    b.push("unreachable");
    fs.push(Func {
        signature: "(func $py_next (param $x (ref null any)) (param $dflt (ref null any)) (param $has i32) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_no_attr: attribute miss (read or method) — names the attribute.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::ATTR_MISSING, |b, d, slot| {
        b.push_in(
            d,
            match slot {
                "type" => "(call $type_name (local.get $obj))",
                _ => "(call $print_str (local.get $name))",
            },
        );
    });
    fs.push(Func {
        signature: "(func $raise_no_attr (param $obj (ref null any)) (param $name (ref null any))"
            .into(),
        locals: vec![],
        body: b,
    });

    // $raise_method_value: a method was read as a value (e.g. `f = d.speak`).
    // Bound methods aren't first-class in this subset.
    let mut b = Body::new();
    push_raise(
        &mut b,
        0,
        &crate::messages::TYPE_METHOD_AS_VALUE,
        |b, d, _| {
            b.push_in(d, "(call $print_str (local.get $name))");
        },
    );
    fs.push(Func {
        signature:
            "(func $raise_method_value (param $obj (ref null any)) (param $name (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $raise_int_parse: int() of a string that isn't a valid integer.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::VALUE_INT_PARSE, |b, d, _| {
        b.push_in(d, "(call $print_str (local.get $s))");
    });
    fs.push(Func {
        signature: "(func $raise_int_parse (param $s (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_not_found: .index() of a value that isn't present.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::VALUE_NOT_IN_SEQUENCE, no_slots);
    fs.push(Func {
        signature: "(func $raise_not_found".into(),
        locals: vec![],
        body: b,
    });

    // $raise_setop: a set operator (|, &, ^, set - set) on a non-set.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::TYPE_SET_OP, no_slots);
    fs.push(Func {
        signature: "(func $raise_setop".into(),
        locals: vec![],
        body: b,
    });

    // $raise_empty: min()/max() of an empty sequence.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::VALUE_EMPTY_SEQUENCE, no_slots);
    fs.push(Func {
        signature: "(func $raise_empty".into(),
        locals: vec![],
        body: b,
    });

    // $raise_float_parse: float() of a string that isn't a valid number.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::VALUE_FLOAT_PARSE, |b, d, _| {
        b.push_in(d, "(call $print_str (local.get $s))");
    });
    fs.push(Func {
        signature: "(func $raise_float_parse (param $s (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $raise_unpack: tuple-unpacking length mismatch.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::VALUE_UNPACK_COUNT, no_slots);
    fs.push(Func {
        signature: "(func $raise_unpack".into(),
        locals: vec![],
        body: b,
    });

    // $raise_slice_step: slice step of zero.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::VALUE_SLICE_STEP_ZERO, no_slots);
    fs.push(Func {
        signature: "(func $raise_slice_step".into(),
        locals: vec![],
        body: b,
    });

    // $raise_arity: a method got the wrong number of arguments.
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::TYPE_METHOD_ARITY, no_slots);
    fs.push(Func {
        signature: "(func $raise_arity".into(),
        locals: vec![],
        body: b,
    });

    fs
}

/// In `$py_subscript`/`$py_set_subscript`: a list or tuple indexed by
/// something that isn't a whole number (`a[0, 1]` on a list of lists) raises
/// CPython's "list indices must be integers or slices, not tuple".
const INDEX_TYPE_CHECK: &str = "(if (i32.and (i32.or (ref.test (ref $LIST) (local.get $r)) (ref.test (ref $TUPLE) (local.get $r))) (i32.eqz (i32.or (ref.test (ref i31) (local.get $k)) (i32.or (ref.test (ref $BOOL) (local.get $k)) (ref.test (ref $INT) (local.get $k)))))) (then (call $raise_index_type (local.get $r) (local.get $k))))";

/// The always-present boxed-value runtime: box/unbox/bool/truthy/print.
/// Every name `from math import ...` may bind — exactly the set
/// `gen_math_call` lowers, so importing and calling cannot disagree.
/// Every name `from random import ...` may bind — exactly the set
/// `gen_random_call` lowers, so importing and calling cannot disagree.
const RANDOM_FNS: &[&str] = &["random", "randint", "choice", "shuffle", "seed"];

/// The guest-side PRNG: xorshift64* (shifts 12/25/27, Vigna's multiplier).
/// Chosen for being tiny enough to implement IDENTICALLY three times — this
/// WAT, the native runtime, and the debug interpreter — because random's
/// whole contract here is "same seed, same sequence, every backend".
/// Deliberately NOT CPython's Mersenne Twister: sequences are pinned to OUR
/// digits, like the libm decision.
fn random_helpers() -> Vec<Func> {
    let mut fs = Vec::new();

    // $rnd_init(seed): force an odd nonzero state, then churn three times so
    // small seeds don't produce visibly-correlated first draws.
    let mut b = Body::new();
    b.push("(global.set $rnd (i64.or (i64.shl (i64.extend_i32_u (local.get $s)) (i64.const 1)) (i64.const 1)))");
    for _ in 0..3 {
        b.push("(drop (call $rnd_next))");
    }
    fs.push(Func {
        signature: "(func $rnd_init (param $s i32)".into(),
        locals: vec![],
        body: b,
    });

    // $rnd_next: xorshift64* — state advances, output is state * multiplier.
    let mut b = Body::new();
    b.push("(local.set $x (global.get $rnd))");
    b.push("(local.set $x (i64.xor (local.get $x) (i64.shr_u (local.get $x) (i64.const 12))))");
    b.push("(local.set $x (i64.xor (local.get $x) (i64.shl (local.get $x) (i64.const 25))))");
    b.push("(local.set $x (i64.xor (local.get $x) (i64.shr_u (local.get $x) (i64.const 27))))");
    b.push("(global.set $rnd (local.get $x))");
    b.push("(i64.mul (local.get $x) (i64.const 2685821657736338717))");
    fs.push(Func {
        signature: "(func $rnd_next (result i64)".into(),
        locals: vec!["(local $x i64)".into()],
        body: b,
    });

    // $rnd_float: 53 uniform bits -> [0, 1), CPython's random() range.
    let mut b = Body::new();
    b.push(
        "(struct.new $FLOAT (f64.mul (f64.convert_i64_u (i64.shr_u (call $rnd_next) (i64.const 11))) (f64.const 1.1102230246251565e-16)))",
    );
    fs.push(Func {
        signature: "(func $rnd_float (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $rnd_int(a, b): inclusive randint. Span fits u32 even at full i32
    // range, so the i64 modulo is exact; modulo bias is negligible against a
    // 64-bit draw.
    let mut b = Body::new();
    b.push("(if (i32.gt_s (local.get $a) (local.get $b)) (then");
    push_raise(&mut b, 1, &crate::messages::VALUE_RANDINT_ORDER, no_slots);
    b.push("))");
    b.push("(local.set $span (i64.add (i64.sub (i64.extend_i32_s (local.get $b)) (i64.extend_i32_s (local.get $a))) (i64.const 1)))");
    b.push("(call $box (i32.add (local.get $a) (i32.wrap_i64 (i64.rem_u (call $rnd_next) (local.get $span)))))");
    fs.push(Func {
        signature: "(func $rnd_int (param $a i32) (param $b i32) (result (ref null any))".into(),
        locals: vec!["(local $span i64)".into()],
        body: b,
    });

    // $rnd_choice(xs): a uniform index into any sequence py_len accepts.
    let mut b = Body::new();
    b.push("(local.set $n (call $py_len (local.get $xs)))");
    b.push("(if (i32.eqz (local.get $n)) (then");
    push_raise(&mut b, 1, &crate::messages::INDEX_CHOICE_EMPTY, no_slots);
    b.push("))");
    b.push("(call $py_index (local.get $xs) (i32.wrap_i64 (i64.rem_u (call $rnd_next) (i64.extend_i32_s (local.get $n)))))");
    fs.push(Func {
        signature: "(func $rnd_choice (param $xs (ref null any)) (result (ref null any))".into(),
        locals: vec!["(local $n i32)".into()],
        body: b,
    });

    // $rnd_shuffle(xs): Fisher–Yates, in place, high index down to 1.
    let mut b = Body::new();
    b.push("(local.set $i (i32.sub (call $py_len (local.get $xs)) (i32.const 1)))");
    b.push("(block $done (loop $next");
    b.push_in(1, "(br_if $done (i32.le_s (local.get $i) (i32.const 0)))");
    b.push_in(
        1,
        "(local.set $j (i32.wrap_i64 (i64.rem_u (call $rnd_next) (i64.extend_i32_s (i32.add (local.get $i) (i32.const 1))))))",
    );
    b.push_in(
        1,
        "(local.set $tmp (call $py_index (local.get $xs) (local.get $i)))",
    );
    b.push_in(
        1,
        "(call $py_set_subscript (local.get $xs) (call $box (local.get $i)) (call $py_index (local.get $xs) (local.get $j)))",
    );
    b.push_in(
        1,
        "(call $py_set_subscript (local.get $xs) (call $box (local.get $j)) (local.get $tmp))",
    );
    b.push_in(1, "(local.set $i (i32.sub (local.get $i) (i32.const 1)))");
    b.push_in(1, "(br $next)))");
    fs.push(Func {
        signature: "(func $rnd_shuffle (param $xs (ref null any))".into(),
        locals: vec![
            "(local $i i32)".into(),
            "(local $j i32)".into(),
            "(local $tmp (ref null any))".into(),
        ],
        body: b,
    });

    fs
}

pub(crate) const MATH_FNS: &[&str] = &[
    "sqrt", "fabs", "floor", "ceil", "trunc", "exp", "log", "log2", "log10", "pow", "sin", "cos",
    "tan", "asin", "acos", "atan", "atan2", "hypot", "tanh", "radians", "degrees", "isfinite",
    "isinf", "isnan",
];

/// `math.radians` / `math.degrees` multiply by these — CPython's `degToRad`
/// (`Py_MATH_PI / 180.0`) and `radToDeg` (`180.0 / Py_MATH_PI`), so the
/// result is bit-identical to CPython's on every input.
pub(crate) const RAD_PER_DEG: f64 = std::f64::consts::PI / 180.0;
pub(crate) const DEG_PER_RAD: f64 = 180.0 / std::f64::consts::PI;

fn runtime_helpers(uses_math: bool) -> Vec<Func> {
    let mut fs = Vec::new();

    // $box: i32 -> value (i31 when it fits, $INT struct otherwise).
    let mut b = Body::new();
    b.push("(if (result (ref null any))");
    b.push_in(
        2,
        "(i32.eq (i32.shr_s (i32.shl (local.get $v) (i32.const 1)) (i32.const 1)) (local.get $v))",
    );
    b.push_in(1, "(then (ref.i31 (local.get $v)))");
    b.push_in(1, "(else (struct.new $INT (local.get $v))))");
    fs.push(Func {
        signature: "(func $box (param $v i32) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $unbox: value -> i32 (i31, $BOOL as 0/1, or $INT). Anything else
    // raises a friendly TypeError (or NameError for an unassigned local).
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r)) (then (call $raise_type_num (local.get $r)) (unreachable)))");
    b.push("(if (ref.test (ref i31) (local.get $r))");
    b.push_in(
        1,
        "(then (return (i31.get_s (ref.cast (ref i31) (local.get $r)))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $BOOL) (local.get $r))");
    b.push_in(
        1,
        "(then (return (struct.get_u $BOOL 0 (ref.cast (ref $BOOL) (local.get $r)))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $INT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (struct.get $INT 0 (ref.cast (ref $INT) (local.get $r)))))",
    );
    b.push(")");
    b.push("(call $raise_type_num (local.get $r))");
    b.push("unreachable");
    fs.push(Func {
        signature: "(func $unbox (param $r (ref null any)) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $bool: i32 (0/1) -> the singleton $TRUE/$FALSE.
    let mut b = Body::new();
    b.push("(if (result (ref null any)) (local.get $v)");
    b.push_in(1, "(then (global.get $TRUE))");
    b.push_in(1, "(else (global.get $FALSE)))");
    fs.push(Func {
        signature: "(func $bool (param $v i32) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $isinstance_class: is $x an instance of $want or one of its subclasses?
    // Walks the instance's class chain through each $CLASS's base (field 2).
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $OBJECT) (local.get $x))) (then (return (i32.const 0))))");
    b.push("(local.set $c (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $x))))");
    b.push("(block $done (loop $up");
    b.push_in(1, "(br_if $done (ref.is_null (local.get $c)))");
    b.push_in(
        1,
        "(if (ref.eq (local.get $c) (local.get $want)) (then (return (i32.const 1))))",
    );
    b.push_in(1, "(local.set $c (struct.get $CLASS 2 (local.get $c)))");
    b.push_in(1, "(br $up)))");
    b.push("(i32.const 0)");
    fs.push(Func {
        signature:
            "(func $isinstance_class (param $x (ref null any)) (param $want (ref null $CLASS)) (result i32)"
                .into(),
        locals: vec!["(local $c (ref null $CLASS))".into()],
        body: b,
    });

    // $unbox_f64: any numeric value as f64 (ints/bools convert exactly).
    let mut b = Body::new();
    b.push("(if (result f64) (ref.test (ref $FLOAT) (local.get $r))");
    b.push_in(
        1,
        "(then (struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get $r))))",
    );
    b.push_in(
        1,
        "(else (f64.convert_i32_s (call $unbox (local.get $r)))))",
    );
    fs.push(Func {
        signature: "(func $unbox_f64 (param $r (ref null any)) (result f64)".into(),
        locals: vec![],
        body: b,
    });

    // $either_float: arithmetic promotes to float when either side is one.
    let mut b = Body::new();
    b.push("(if (i32.or (call $is_str (local.get $a)) (call $is_str (local.get $b))) (then (return (i32.const 0))))");
    b.push(
        "(i32.or (ref.test (ref $FLOAT) (local.get $a)) (ref.test (ref $FLOAT) (local.get $b)))",
    );
    fs.push(Func {
        signature:
            "(func $either_float (param $a (ref null any)) (param $b (ref null any)) (result i32)"
                .into(),
        locals: vec![],
        body: b,
    });

    // $truthy: value -> i32 0/1 (non-empty string / nonzero number is true).
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(
        1,
        "(then (return (i32.ne (call $slen (local.get $r)) (i32.const 0))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $FLOAT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (f64.ne (struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get $r))) (f64.const 0))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $NONE_T) (local.get $r))");
    b.push_in(1, "(then (return (i32.const 0)))"); // None is falsy
    b.push(")");
    b.push("(if (ref.test (ref $LIST) (local.get $r))");
    b.push_in(
        1,
        "(then (return (i32.ne (struct.get $LIST 0 (ref.cast (ref $LIST) (local.get $r))) (i32.const 0))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $DICT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (i32.ne (struct.get $DICT 0 (ref.cast (ref $DICT) (local.get $r))) (i32.const 0))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $TUPLE) (local.get $r))");
    b.push_in(
        1,
        "(then (return (i32.ne (struct.get $TUPLE 0 (ref.cast (ref $TUPLE) (local.get $r))) (i32.const 0))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $SET) (local.get $r))");
    b.push_in(
        1,
        "(then (return (i32.ne (struct.get $SET 0 (ref.cast (ref $SET) (local.get $r))) (i32.const 0))))",
    );
    b.push(")");
    b.push("(i32.ne (call $unbox (local.get $r)) (i32.const 0))");
    fs.push(Func {
        signature: "(func $truthy (param $r (ref null any)) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $str_cp_len: CODE POINTS in a string — what Python's len(str) means.
    // The representation counts UTF-16 units, so an astral character (a
    // surrogate pair) is two units but ONE code point. $slen stays the
    // internal unit length for string algorithms.
    let mut b = Body::new();
    b.push("(local.set $n (call $slen (local.get $s)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(local.set $c (call $sat (local.get $s) (local.get $i)))",
    );
    b.push_in(
        2,
        "(if (i32.and (i32.ge_s (local.get $c) (i32.const 55296)) (i32.le_s (local.get $c) (i32.const 56319)))",
    );
    b.push_in(
        3,
        "(then (local.set $i (i32.add (local.get $i) (i32.const 2))))",
    );
    b.push_in(
        3,
        "(else (local.set $i (i32.add (local.get $i) (i32.const 1))))",
    );
    b.push_in(2, ")");
    b.push_in(2, "(local.set $k (i32.add (local.get $k) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.get $k)");
    fs.push(Func {
        signature: "(func $str_cp_len (param $s (ref null any)) (result i32)".into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $k i32)".into(),
            "(local $c i32)".into(),
        ],
        body: b,
    });

    // $str_cp_at: the $k-th CODE POINT of a string, as a one-character
    // string (both units of a surrogate pair). Bounds are the caller's
    // job ($py_index checks against $str_cp_len).
    let mut b = Body::new();
    b.push("(block $found");
    b.push_in(1, "(loop $walk");
    b.push_in(2, "(br_if $found (i32.le_s (local.get $k) (i32.const 0)))");
    b.push_in(
        2,
        "(local.set $c (call $sat (local.get $s) (local.get $i)))",
    );
    b.push_in(
        2,
        "(if (i32.and (i32.ge_s (local.get $c) (i32.const 55296)) (i32.le_s (local.get $c) (i32.const 56319)))",
    );
    b.push_in(
        3,
        "(then (local.set $i (i32.add (local.get $i) (i32.const 2))))",
    );
    b.push_in(
        3,
        "(else (local.set $i (i32.add (local.get $i) (i32.const 1))))",
    );
    b.push_in(2, ")");
    b.push_in(2, "(local.set $k (i32.sub (local.get $k) (i32.const 1)))");
    b.push_in(2, "(br $walk)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.set $c (call $sat (local.get $s) (local.get $i)))");
    b.push(
        "(if (i32.and (i32.ge_s (local.get $c) (i32.const 55296)) (i32.le_s (local.get $c) (i32.const 56319)))",
    );
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $buf (array.new_default $U16S (i32.const 2)))",
    );
    b.push_in(
        2,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $buf)) (i32.const 0) (local.get $c))",
    );
    b.push_in(
        2,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $buf)) (i32.const 1) (call $sat (local.get $s) (i32.add (local.get $i) (i32.const 1))))",
    );
    b.push_in(2, "(return (call $finish (local.get $buf)))");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.set $buf (array.new_default $U16S (i32.const 1)))");
    b.push(
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $buf)) (i32.const 0) (local.get $c))",
    );
    b.push("(call $finish (local.get $buf))");
    fs.push(Func {
        signature:
            "(func $str_cp_at (param $s (ref null any)) (param $k i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $i i32)".into(),
            "(local $c i32)".into(),
            "(local $buf (ref null any))".into(),
        ],
        body: b,
    });

    // $py_len: a custom __len__ first, then sequence length (lists, dicts,
    // strings). __len__ returns a Python int, unboxed back to i32. For
    // strings the length is CODE POINTS (CPython's meaning), not units.
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r)) (then (return (call $str_cp_len (local.get $r)))))");
    b.push(format!(
        "(if (call $obj_has (local.get $r) {n}) (then (return (call $unbox (call $obj_call0 (local.get $r) {n})))))",
        n = str_lit("__len__")
    ));
    b.push("(if (ref.test (ref $LIST) (local.get $r))");
    b.push_in(
        1,
        "(then (return (struct.get $LIST 0 (ref.cast (ref $LIST) (local.get $r)))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $DICT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (struct.get $DICT 0 (ref.cast (ref $DICT) (local.get $r)))))",
    );
    b.push(")");
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(1, "(then (return (call $str_cp_len (local.get $r))))");
    b.push(")");
    b.push("(if (ref.test (ref $TUPLE) (local.get $r))");
    b.push_in(
        1,
        "(then (return (struct.get $TUPLE 0 (ref.cast (ref $TUPLE) (local.get $r)))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $SET) (local.get $r))");
    b.push_in(
        1,
        "(then (return (struct.get $SET 0 (ref.cast (ref $SET) (local.get $r)))))",
    );
    b.push(")");
    b.push("(call $raise_no_len (local.get $r))");
    b.push("unreachable");
    fs.push(Func {
        signature: "(func $py_len (param $r (ref null any)) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $py_iter_len: the loop bound for `for x in ...`.
    //
    // Identical to $py_len for everything iterable — it exists only so the
    // FAILURE reads correctly. Going through $py_len directly meant a student
    // who wrote `for x in 5` was told "object of type 'int' has no len()",
    // which mentions a function they never used and describes our
    // implementation rather than their mistake.
    let mut b = Body::new();
    b.push(format!(
        "(if (call $obj_has (local.get $r) {n}) (then (return (call $py_len (local.get $r)))))",
        n = str_lit("__len__")
    ));
    for ty in ["$LIST", "$DICT", "$TUPLE", "$SET"] {
        b.push(format!(
            "(if (ref.test (ref {ty}) (local.get $r)) (then (return (call $py_len (local.get $r)))))"
        ));
    }
    b.push("(if (call $is_str (local.get $r)) (then (return (call $str_cp_len (local.get $r)))))");
    b.push("(call $raise_not_iterable (local.get $r))");
    b.push("unreachable");
    fs.push(Func {
        signature: "(func $py_iter_len (param $r (ref null any)) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $py_index: subscript read with Python negative-index normalization;
    // out of range raises IndexError. Strings yield a one-character string.
    let mut b = Body::new();
    b.push("(if (i32.eqz (i32.or (i32.or (i32.or (i32.or (ref.test (ref $LIST) (local.get $r)) (call $is_str (local.get $r))) (ref.test (ref $DICT) (local.get $r))) (ref.test (ref $TUPLE) (local.get $r))) (ref.test (ref $SET) (local.get $r))))");
    b.push_in(1, "(then (call $raise_not_sub (local.get $r)))");
    b.push(")");
    b.push("(local.set $n (call $py_len (local.get $r)))");
    b.push("(if (i32.lt_s (local.get $i) (i32.const 0))");
    b.push_in(
        1,
        "(then (local.set $i (i32.add (local.get $i) (local.get $n))))",
    );
    b.push(")");
    b.push("(if (i32.or (i32.lt_s (local.get $i) (i32.const 0)) (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(1, "(then (call $raise_index (local.get $r)))");
    b.push(")");
    b.push("(if (ref.test (ref $LIST) (local.get $r))");
    b.push_in(
        1,
        "(then (return (array.get $ITEMS (struct.get $LIST 1 (ref.cast (ref $LIST) (local.get $r))) (local.get $i))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $TUPLE) (local.get $r))");
    b.push_in(
        1,
        "(then (return (array.get $ITEMS (struct.get $TUPLE 1 (ref.cast (ref $TUPLE) (local.get $r))) (local.get $i))))",
    );
    b.push(")");
    // Positional access on a set yields its i-th element (insertion order) —
    // used by `for x in s` iteration. Direct `s[i]` is blocked in py_subscript.
    b.push("(if (ref.test (ref $SET) (local.get $r))");
    b.push_in(
        1,
        "(then (return (array.get $ITEMS (struct.get $SET 1 (ref.cast (ref $SET) (local.get $r))) (local.get $i))))",
    );
    b.push(")");
    // Positional access on a dict yields its i-th KEY — this is what makes
    // `for k in d:` iterate keys in insertion order.
    b.push("(if (ref.test (ref $DICT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (array.get $ITEMS (struct.get $DICT 1 (ref.cast (ref $DICT) (local.get $r))) (local.get $i))))",
    );
    b.push(")");
    // Strings: the i-th CODE POINT (bounds were checked against $str_cp_len
    // via $py_len above), so indexing and iteration agree with CPython even
    // for astral characters.
    b.push("(call $str_cp_at (local.get $r) (local.get $i))");
    fs.push(Func {
        signature:
            "(func $py_index (param $r (ref null any)) (param $i i32) (result (ref null any))"
                .into(),
        locals: vec!["(local $n i32)".into()],
        body: b,
    });

    // $py_set_index: `xs[i] = v` (lists only; same index rules as reads).
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $LIST) (local.get $r)))");
    b.push_in(1, "(then (call $raise_no_item_assign (local.get $r)))");
    b.push(")");
    b.push("(local.set $n (call $py_len (local.get $r)))");
    b.push("(if (i32.lt_s (local.get $i) (i32.const 0))");
    b.push_in(
        1,
        "(then (local.set $i (i32.add (local.get $i) (local.get $n))))",
    );
    b.push(")");
    b.push("(if (i32.or (i32.lt_s (local.get $i) (i32.const 0)) (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(1, "(then (call $raise_index (local.get $r)))");
    b.push(")");
    b.push("(array.set $ITEMS (struct.get $LIST 1 (ref.cast (ref $LIST) (local.get $r))) (local.get $i) (local.get $v))");
    fs.push(Func {
        signature:
            "(func $py_set_index (param $r (ref null any)) (param $i i32) (param $v (ref null any))"
                .into(),
        locals: vec!["(local $n i32)".into()],
        body: b,
    });

    // $list_append: amortized growth (double-ish, min 8); returns None like
    // Python's append.
    let mut b = Body::new();
    // A class may define its own `append`: an object receiver dispatches to
    // it, as every other builtin-named method helper does. (It used to raise
    // "no attribute 'append'" for any non-list, while native dispatched.)
    b.push("(if (ref.test (ref $OBJECT) (local.get $l))");
    b.push_in(
        1,
        format!(
            "(then (return (call $call_method (local.get $l) {} (struct.new $LIST (i32.const 1) (array.new_fixed $ITEMS 1 (local.get $v)))))))",
            str_lit("append")
        ),
    );
    b.push("(if (i32.eqz (ref.test (ref $LIST) (local.get $l)))");
    b.push_in(1, "(then (call $raise_no_append (local.get $l)))");
    b.push(")");
    b.push("(local.set $lst (ref.cast (ref $LIST) (local.get $l)))");
    b.push("(local.set $items (struct.get $LIST 1 (local.get $lst)))");
    b.push("(local.set $len (struct.get $LIST 0 (local.get $lst)))");
    b.push("(if (i32.ge_s (local.get $len) (array.len (local.get $items)))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $new (array.new_default $ITEMS (i32.shl (i32.add (array.len (local.get $items)) (i32.const 4)) (i32.const 1))))",
    );
    b.push_in(
        2,
        "(array.copy $ITEMS $ITEMS (local.get $new) (i32.const 0) (local.get $items) (i32.const 0) (local.get $len))",
    );
    b.push_in(2, "(struct.set $LIST 1 (local.get $lst) (local.get $new))");
    b.push_in(2, "(local.set $items (local.get $new))");
    b.push_in(1, ")");
    b.push(")");
    b.push("(array.set $ITEMS (local.get $items) (local.get $len) (local.get $v))");
    b.push("(struct.set $LIST 0 (local.get $lst) (i32.add (local.get $len) (i32.const 1)))");
    b.push("(global.get $NONE)");
    fs.push(Func {
        signature:
            "(func $list_append (param $l (ref null any)) (param $v (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $lst (ref null $LIST))".into(),
            "(local $items (ref null $ITEMS))".into(),
            "(local $new (ref null $ITEMS))".into(),
            "(local $len i32)".into(),
        ],
        body: b,
    });

    // $must_hash: a dict key or set member can't be something that changes: a
    // list, dict or set, or a tuple holding one. Looking for one is the same
    // TypeError, except a set in a set ($finding 1), which CPython allows.
    // An instance is asked for its __hash__ when its class has one: a class
    // with __eq__ and no __hash__ of its own was given one that raises
    // (hashing.rs).
    let mut b = Body::new();
    b.push("(if (i32.or (ref.test (ref i31) (local.get $v)) (call $is_str (local.get $v))) (then (return)))");
    b.push(format!(
        "(if (call $obj_has (local.get $v) {n}) (then (drop (call $obj_call0 (local.get $v) {n})) (return)))",
        n = str_lit(crate::hashing::HASH)
    ));
    b.push("(if (ref.test (ref $TUPLE) (local.get $v))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $t (ref.cast (ref $TUPLE) (local.get $v)))");
    b.push_in(2, "(block $d (loop $l");
    b.push_in(
        3,
        "(br_if $d (i32.ge_s (local.get $i) (struct.get $TUPLE 0 (local.get $t))))",
    );
    b.push_in(3, "(call $must_hash (array.get $ITEMS (struct.get $TUPLE 1 (local.get $t)) (local.get $i)) (i32.const 0))");
    b.push_in(
        3,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push_in(2, "(return)))");
    b.push("(if (call $is_frozen (local.get $v)) (then (return)))");
    b.push(
        "(if (i32.and (local.get $finding) (ref.test (ref $SET) (local.get $v))) (then (return)))",
    );
    b.push("(if (i32.or (i32.or (ref.test (ref $LIST) (local.get $v)) (ref.test (ref $DICT) (local.get $v))) (ref.test (ref $SET) (local.get $v))) (then (call $raise_unhashable (local.get $v))))");
    fs.push(Func {
        signature: "(func $must_hash (param $v (ref null any)) (param $finding i32)".into(),
        locals: vec![
            "(local $i i32)".into(),
            "(local $t (ref null $TUPLE))".into(),
        ],
        body: b,
    });

    // $set_find: index of an element (by py_eq), or -1.
    let mut b = Body::new();
    b.push("(call $must_hash (local.get $v) (i32.const 1))");
    b.push("(local.set $n (struct.get $SET 0 (local.get $s)))");
    b.push("(block $done (loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(if (call $item_eq (array.get $ITEMS (struct.get $SET 1 (local.get $s)) (local.get $i)) (local.get $v)) (then (return (local.get $i))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)))");
    b.push("(i32.const -1)");
    fs.push(Func {
        signature:
            "(func $set_find (param $s (ref null $SET)) (param $v (ref null any)) (result i32)"
                .into(),
        locals: vec!["(local $n i32)".into(), "(local $i i32)".into()],
        body: b,
    });

    // $set_insert: add an element if absent (amortized growth, like list).
    let mut b = Body::new();
    b.push("(call $must_hash (local.get $v) (i32.const 0))");
    b.push("(if (i32.ge_s (call $set_find (local.get $s) (local.get $v)) (i32.const 0)) (then (return)))");
    b.push("(local.set $items (struct.get $SET 1 (local.get $s)))");
    b.push("(local.set $len (struct.get $SET 0 (local.get $s)))");
    b.push("(if (i32.ge_s (local.get $len) (array.len (local.get $items)))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $new (array.new_default $ITEMS (i32.shl (i32.add (array.len (local.get $items)) (i32.const 4)) (i32.const 1))))",
    );
    b.push_in(
        2,
        "(array.copy $ITEMS $ITEMS (local.get $new) (i32.const 0) (local.get $items) (i32.const 0) (local.get $len))",
    );
    b.push_in(2, "(struct.set $SET 1 (local.get $s) (local.get $new))");
    b.push_in(2, "(local.set $items (local.get $new))");
    b.push_in(1, "))");
    b.push("(array.set $ITEMS (local.get $items) (local.get $len) (local.get $v))");
    b.push("(struct.set $SET 0 (local.get $s) (i32.add (local.get $len) (i32.const 1)))");
    fs.push(Func {
        signature: "(func $set_insert (param $s (ref null $SET)) (param $v (ref null any))".into(),
        locals: vec![
            "(local $items (ref null $ITEMS))".into(),
            "(local $new (ref null $ITEMS))".into(),
            "(local $len i32)".into(),
        ],
        body: b,
    });

    // $set_remove_at: drop element at idx (shift tail down, count--).
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $SET 0 (local.get $s)))");
    b.push(
        "(array.copy $ITEMS $ITEMS (struct.get $SET 1 (local.get $s)) (local.get $idx) (struct.get $SET 1 (local.get $s)) (i32.add (local.get $idx) (i32.const 1)) (i32.sub (i32.sub (local.get $n) (local.get $idx)) (i32.const 1)))",
    );
    b.push("(struct.set $SET 0 (local.get $s) (i32.sub (local.get $n) (i32.const 1)))");
    fs.push(Func {
        signature: "(func $set_remove_at (param $s (ref null $SET)) (param $idx i32)".into(),
        locals: vec!["(local $n i32)".into()],
        body: b,
    });

    // A frozenset is a $SET whose third field is 1: everything that reads a
    // set reads it, and what would change one asks $is_frozen first.
    let mut b = Body::new();
    b.push("(if (result i32) (ref.test (ref $SET) (local.get $x)) (then (struct.get_u $SET 2 (ref.cast (ref $SET) (local.get $x)))) (else (i32.const 0)))");
    fs.push(Func {
        signature: "(func $is_frozen (param $x (ref null any)) (result i32)".into(),
        locals: vec![],
        body: b,
    });
    // $freeze: `frozenset(it)`, from the fresh set $py_set made of it.
    let mut b = Body::new();
    b.push("(struct.set $SET 2 (ref.cast (ref $SET) (local.get $s)) (i32.const 1))");
    b.push("(local.get $s)");
    fs.push(Func {
        signature: "(func $freeze (param $s (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $py_set: build a set from an iterable (set() / set literal / set comp).
    let mut b = Body::new();
    b.push(
        "(local.set $s (struct.new $SET (i32.const 0) (array.new_fixed $ITEMS 0) (i32.const 0)))",
    );
    b.push("(if (ref.is_null (local.get $it)) (then (return (local.get $s))))");
    b.push("(local.set $n (call $py_len (local.get $it)))");
    b.push("(block $done (loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(call $set_insert (local.get $s) (call $py_index (local.get $it) (local.get $i)))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)))");
    b.push("(local.get $s)");
    fs.push(Func {
        signature: "(func $py_set (param $it (ref null any)) (result (ref null any))".into(),
        locals: vec![
            "(local $s (ref null $SET))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });

    // $py_list: build a list from an iterable (list() / list(iterable)). Walks
    // the generic len+index protocol, so any sequence/set/dict/range works.
    let mut b = Body::new();
    b.push("(local.set $l (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)))");
    b.push("(if (ref.is_null (local.get $it)) (then (return (local.get $l))))");
    b.push("(local.set $n (call $py_len (local.get $it)))");
    b.push("(block $done (loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(drop (call $list_append (local.get $l) (call $py_index (local.get $it) (local.get $i))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)))");
    b.push("(local.get $l)");
    fs.push(Func {
        signature: "(func $py_list (param $it (ref null any)) (result (ref null any))".into(),
        locals: vec![
            "(local $l (ref null $LIST))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });

    // $py_tuple: `tuple(iterable)` — materialize like a list, then re-tag the
    // same backing store as a $TUPLE (identical shape; only display differs).
    let mut b = Body::new();
    b.push("(local.set $l (ref.cast (ref $LIST) (call $py_list (local.get $it))))");
    b.push("(struct.new $TUPLE (struct.get $LIST 0 (local.get $l)) (struct.get $LIST 1 (local.get $l)))");
    fs.push(Func {
        signature: "(func $py_tuple (param $it (ref null any)) (result (ref null any))".into(),
        locals: vec!["(local $l (ref null $LIST))".into()],
        body: b,
    });

    // $set_eq: same size and every element of `a` is in `b`.
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $SET 0 (local.get $a)))");
    b.push("(if (i32.ne (local.get $n) (struct.get $SET 0 (local.get $b))) (then (return (i32.const 0))))");
    b.push("(block $done (loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(if (i32.lt_s (call $set_find (local.get $b) (array.get $ITEMS (struct.get $SET 1 (local.get $a)) (local.get $i))) (i32.const 0)) (then (return (i32.const 0))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)))");
    b.push("(i32.const 1)");
    fs.push(Func {
        signature:
            "(func $set_eq (param $a (ref null $SET)) (param $b (ref null $SET)) (result i32)"
                .into(),
        locals: vec!["(local $n i32)".into(), "(local $i i32)".into()],
        body: b,
    });

    // $py_setop: union (0) / intersection (1) / symmetric difference (2) /
    // difference (3). Both-sets → the set operation below; otherwise `|`/`&`/`^`
    // are integer bitwise (dispatched by type, like CPython/viper and the native
    // runtime's p2w_band/bor/bxor). Non-int, non-set operands trap in $unbox.
    let mut b = Body::new();
    // `a | b` for two dicts: a merged copy (Python 3.9's dict union).
    b.push("(if (i32.and (i32.eqz (local.get $mode)) (i32.and (ref.test (ref $DICT) (local.get $a)) (ref.test (ref $DICT) (local.get $b)))) (then (return (call $dict_merge (local.get $a) (local.get $b)))))");
    b.push("(if (i32.eqz (i32.and (ref.test (ref $SET) (local.get $a)) (ref.test (ref $SET) (local.get $b)))) (then");
    b.push_in(1, "(if (i32.eq (local.get $mode) (i32.const 0)) (then (return (call $box (i32.or (call $unbox (local.get $a)) (call $unbox (local.get $b)))))))");
    b.push_in(1, "(if (i32.eq (local.get $mode) (i32.const 1)) (then (return (call $box (i32.and (call $unbox (local.get $a)) (call $unbox (local.get $b)))))))");
    b.push_in(
        1,
        "(return (call $box (i32.xor (call $unbox (local.get $a)) (call $unbox (local.get $b)))))",
    );
    b.push("))");
    b.push("(local.set $sa (ref.cast (ref $SET) (local.get $a)))");
    b.push("(local.set $sb (ref.cast (ref $SET) (local.get $b)))");
    b.push(
        "(local.set $out (struct.new $SET (i32.const 0) (array.new_fixed $ITEMS 0) (i32.const 0)))",
    );
    // Union: every element of a, then of b.
    b.push("(if (i32.eq (local.get $mode) (i32.const 0)) (then");
    b.push_in(1, "(local.set $i (i32.const 0))");
    b.push_in(1, "(block $ud (loop $ul");
    b.push_in(
        2,
        "(br_if $ud (i32.ge_s (local.get $i) (struct.get $SET 0 (local.get $sa))))",
    );
    b.push_in(2, "(call $set_insert (local.get $out) (array.get $ITEMS (struct.get $SET 1 (local.get $sa)) (local.get $i)))");
    b.push_in(
        2,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $ul)))",
    );
    b.push_in(1, "(local.set $i (i32.const 0))");
    b.push_in(1, "(block $ud2 (loop $ul2");
    b.push_in(
        2,
        "(br_if $ud2 (i32.ge_s (local.get $i) (struct.get $SET 0 (local.get $sb))))",
    );
    b.push_in(2, "(call $set_insert (local.get $out) (array.get $ITEMS (struct.get $SET 1 (local.get $sb)) (local.get $i)))");
    b.push_in(
        2,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $ul2)))",
    );
    b.push("))");
    // Intersection (1) / difference (3): elements of a that are / aren't in b.
    b.push("(if (i32.or (i32.eq (local.get $mode) (i32.const 1)) (i32.eq (local.get $mode) (i32.const 3))) (then");
    b.push_in(1, "(local.set $i (i32.const 0))");
    b.push_in(1, "(block $id (loop $il");
    b.push_in(
        2,
        "(br_if $id (i32.ge_s (local.get $i) (struct.get $SET 0 (local.get $sa))))",
    );
    b.push_in(
        2,
        "(local.set $e (array.get $ITEMS (struct.get $SET 1 (local.get $sa)) (local.get $i)))",
    );
    b.push_in(2, "(local.set $found (i32.ge_s (call $set_find (local.get $sb) (local.get $e)) (i32.const 0)))");
    // keep when (intersection & found) or (difference & !found)
    b.push_in(2, "(if (i32.or (i32.and (i32.eq (local.get $mode) (i32.const 1)) (local.get $found)) (i32.and (i32.eq (local.get $mode) (i32.const 3)) (i32.eqz (local.get $found)))) (then (call $set_insert (local.get $out) (local.get $e))))");
    b.push_in(
        2,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $il)))",
    );
    b.push("))");
    // Symmetric difference (2): (a - b) then (b - a).
    b.push("(if (i32.eq (local.get $mode) (i32.const 2)) (then");
    b.push_in(1, "(local.set $i (i32.const 0))");
    b.push_in(1, "(block $xd (loop $xl");
    b.push_in(
        2,
        "(br_if $xd (i32.ge_s (local.get $i) (struct.get $SET 0 (local.get $sa))))",
    );
    b.push_in(
        2,
        "(local.set $e (array.get $ITEMS (struct.get $SET 1 (local.get $sa)) (local.get $i)))",
    );
    b.push_in(2, "(if (i32.lt_s (call $set_find (local.get $sb) (local.get $e)) (i32.const 0)) (then (call $set_insert (local.get $out) (local.get $e))))");
    b.push_in(
        2,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $xl)))",
    );
    b.push_in(1, "(local.set $i (i32.const 0))");
    b.push_in(1, "(block $xd2 (loop $xl2");
    b.push_in(
        2,
        "(br_if $xd2 (i32.ge_s (local.get $i) (struct.get $SET 0 (local.get $sb))))",
    );
    b.push_in(
        2,
        "(local.set $e (array.get $ITEMS (struct.get $SET 1 (local.get $sb)) (local.get $i)))",
    );
    b.push_in(2, "(if (i32.lt_s (call $set_find (local.get $sa) (local.get $e)) (i32.const 0)) (then (call $set_insert (local.get $out) (local.get $e))))");
    b.push_in(
        2,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $xl2)))",
    );
    b.push("))");
    // The result is the kind on the left: a frozenset gives a frozenset.
    b.push("(struct.set $SET 2 (local.get $out) (struct.get_u $SET 2 (local.get $sa)))");
    b.push("(local.get $out)");
    fs.push(Func {
        signature:
            "(func $py_setop (param $a (ref null any)) (param $b (ref null any)) (param $mode i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $sa (ref null $SET))".into(),
            "(local $sb (ref null $SET))".into(),
            "(local $out (ref null $SET))".into(),
            "(local $i i32)".into(),
            "(local $e (ref null any))".into(),
            "(local $found i32)".into(),
        ],
        body: b,
    });

    // $set_method: set.union/intersection/symmetric_difference/difference
    // (modes 0/1/2/3 — like the operators but accepting any iterable),
    // issubset/issuperset/isdisjoint (modes 4/5/6 -> bool), and the in-place
    // update/intersection_update/symmetric_difference_update/
    // difference_update (modes 7..10: modes 0..3, with the set taking the
    // result as `|=` does). The argument is anything a loop takes ($as_seq).
    // Non-set falls back to dispatch.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $SET) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(if (i32.lt_s (local.get $mode) (i32.const 4)) (then (return (call $py_setop (local.get $r) (call $py_set (call $as_seq (local.get $o))) (local.get $mode)))))");
    b.push("(if (i32.and (i32.ge_s (local.get $mode) (i32.const 7)) (call $is_frozen (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(if (i32.ge_s (local.get $mode) (i32.const 7)) (then (drop (call $py_inplace (local.get $r) (call $py_setop (local.get $r) (call $py_set (call $as_seq (local.get $o))) (i32.sub (local.get $mode) (i32.const 7))))) (return (global.get $NONE))))");
    b.push("(local.set $rs (ref.cast (ref $SET) (local.get $r)))");
    b.push("(local.set $os (ref.cast (ref $SET) (call $py_set (call $as_seq (local.get $o)))))");
    // mode 5 = issuperset (swap roles); else issubset. Either way every element
    // of $rs must then be in $os; for isdisjoint, none may be.
    b.push("(if (i32.eq (local.get $mode) (i32.const 5)) (then (local.set $tmp (local.get $rs)) (local.set $rs (local.get $os)) (local.set $os (local.get $tmp))))");
    b.push("(local.set $n (struct.get $SET 0 (local.get $rs)))");
    b.push("(block $d (loop $l");
    b.push_in(1, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(1, "(if (i32.eq (i32.lt_s (call $set_find (local.get $os) (array.get $ITEMS (struct.get $SET 1 (local.get $rs)) (local.get $i))) (i32.const 0)) (i32.ne (local.get $mode) (i32.const 6))) (then (return (global.get $FALSE))))");
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push("(global.get $TRUE)");
    fs.push(Func {
        signature:
            "(func $set_method (param $r (ref null any)) (param $o (ref null any)) (param $mode i32) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $rs (ref null $SET))".into(),
            "(local $os (ref null $SET))".into(),
            "(local $tmp (ref null $SET))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });

    // $set_one_arg: a set method that CPython lets take several arguments,
    // given several. A set takes one at a time here; an instance with a
    // method of that name is called as usual.
    let mut b = Body::new();
    b.push("(if (ref.test (ref $SET) (local.get $r)) (then (call $raise_set_one_arg)))");
    b.push("(call $call_method (local.get $r) (local.get $name) (local.get $args))");
    fs.push(Func {
        signature:
            "(func $set_one_arg (param $r (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $dict_update: merge another dict's entries (overwriting). `update` on
    // a set is $set_method's.
    let mut b = Body::new();
    b.push("(if (ref.test (ref $SET) (local.get $r)) (then (return (call $set_method (local.get $r) (local.get $o) (i32.const 7) (local.get $name) (local.get $args)))))");
    b.push("(if (i32.eqz (ref.test (ref $DICT) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(if (i32.eqz (ref.test (ref $DICT) (local.get $o)))");
    b.push_in(1, "(then (if (i32.or (i32.or (call $is_str (local.get $o)) (ref.test (ref $SET) (local.get $o))) (i32.or (ref.test (ref $LIST) (local.get $o)) (ref.test (ref $TUPLE) (local.get $o)))) (then (call $raise_update_pairs))) (call $raise_obj_not_iterable (local.get $o))))");
    b.push("(local.set $od (ref.cast (ref $DICT) (local.get $o)))");
    b.push("(local.set $n (struct.get $DICT 0 (local.get $od)))");
    b.push("(block $d (loop $l");
    b.push_in(1, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(1, "(call $dict_set (local.get $r) (array.get $ITEMS (struct.get $DICT 1 (local.get $od)) (local.get $i)) (array.get $ITEMS (struct.get $DICT 2 (local.get $od)) (local.get $i)))");
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push("(global.get $NONE)");
    fs.push(Func {
        signature:
            "(func $dict_update (param $r (ref null any)) (param $o (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $od (ref null $DICT))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });

    // $dict_merge: `a | b` for dicts. A new dict with a's pairs, then b's;
    // b wins on a shared key, which keeps its place from a.
    let mut b = Body::new();
    b.push("(local.set $out (struct.new $DICT (i32.const 0) (array.new_fixed $ITEMS 0) (array.new_fixed $ITEMS 0)))");
    for (i, src) in ["$a", "$b"].iter().enumerate() {
        b.push(format!(
            "(local.set $d (ref.cast (ref $DICT) (local.get {src})))"
        ));
        b.push("(local.set $i (i32.const 0))");
        b.push(format!("(block $done{i} (loop $next{i}"));
        b.push_in(
            1,
            format!(
                "(br_if $done{i} (i32.ge_s (local.get $i) (struct.get $DICT 0 (local.get $d))))"
            ),
        );
        b.push_in(
            1,
            "(call $dict_set (local.get $out) (array.get $ITEMS (struct.get $DICT 1 (local.get $d)) (local.get $i)) (array.get $ITEMS (struct.get $DICT 2 (local.get $d)) (local.get $i)))",
        );
        b.push_in(1, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
        b.push_in(1, format!("(br $next{i})))"));
    }
    b.push("(local.get $out)");
    fs.push(Func {
        signature:
            "(func $dict_merge (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $out (ref null $DICT))".into(),
            "(local $d (ref null $DICT))".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });

    // $dict_clear: `clear()` on a dict, a list or a set: empty it in place.
    let mut b = Body::new();
    b.push(FROZEN_HAS_NO_SUCH_METHOD);
    b.push("(if (ref.test (ref $LIST) (local.get $r)) (then (struct.set $LIST 0 (ref.cast (ref $LIST) (local.get $r)) (i32.const 0)) (return (global.get $NONE))))");
    b.push("(if (ref.test (ref $SET) (local.get $r)) (then (struct.set $SET 0 (ref.cast (ref $SET) (local.get $r)) (i32.const 0)) (return (global.get $NONE))))");
    b.push("(if (i32.eqz (ref.test (ref $DICT) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(struct.set $DICT 0 (ref.cast (ref $DICT) (local.get $r)) (i32.const 0))");
    b.push("(global.get $NONE)");
    fs.push(Func {
        signature:
            "(func $dict_clear (param $r (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $dict_setdefault: return d[key] if present, else insert key=default and
    // return default.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $DICT) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(local.set $dd (ref.cast (ref $DICT) (local.get $r)))");
    b.push("(local.set $idx (call $dict_find (local.get $dd) (local.get $key)))");
    b.push("(if (i32.ge_s (local.get $idx) (i32.const 0)) (then (return (array.get $ITEMS (struct.get $DICT 2 (local.get $dd)) (local.get $idx)))))");
    b.push("(call $dict_set (local.get $r) (local.get $key) (local.get $default))");
    b.push("(local.get $default)");
    fs.push(Func {
        signature:
            "(func $dict_setdefault (param $r (ref null any)) (param $key (ref null any)) (param $default (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $dd (ref null $DICT))".into(),
            "(local $idx i32)".into(),
        ],
        body: b,
    });

    // $set_display_seq: the elements to *display*, in canonical sorted order when
    // homogeneously orderable (all numbers, or all strings), else the set itself
    // (insertion order). Mixed-type sets must NOT be sorted — `$sort_lt` would
    // unbox a string as f64 and trap. Returns a value readable by `$py_index`
    // (a sorted `$LIST`, or the original `$SET`). Display only — storage and
    // iteration keep insertion order. Shared by `$print_set` and `$set_to_str`.
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $SET 0 (local.get $s)))");
    b.push("(local.set $all_str (i32.const 1))");
    b.push("(local.set $all_num (i32.const 1))");
    b.push("(local.set $i (i32.const 0))");
    b.push("(block $sd (loop $sl");
    b.push_in(1, "(br_if $sd (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(local.set $e (array.get $ITEMS (struct.get $SET 1 (local.get $s)) (local.get $i)))",
    );
    b.push_in(
        1,
        "(if (i32.eqz (call $is_str (local.get $e))) (then (local.set $all_str (i32.const 0))))",
    );
    b.push_in(
        1,
        "(if (i32.eqz (i32.or (i32.or (ref.test (ref i31) (local.get $e)) (ref.test (ref $INT) (local.get $e))) (i32.or (ref.test (ref $FLOAT) (local.get $e)) (ref.test (ref $BOOL) (local.get $e))))) (then (local.set $all_num (i32.const 0))))",
    );
    b.push_in(1, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(1, "(br $sl)))");
    b.push("(if (result (ref null any)) (i32.or (local.get $all_str) (local.get $all_num))");
    b.push_in(1, "(then (call $py_sorted (local.get $s) (i32.const 0)))");
    b.push_in(1, "(else (local.get $s)))");
    fs.push(Func {
        signature: "(func $set_display_seq (param $s (ref null $SET)) (result (ref null any))"
            .into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $all_str i32)".into(),
            "(local $all_num i32)".into(),
            "(local $e (ref null any))".into(),
        ],
        body: b,
    });

    // $print_set: `{e1, e2}` (sorted display via $set_display_seq); empty -> `set()`.
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $SET 0 (local.get $s)))");
    // A frozenset shows as `frozenset({...})`, an empty one as `frozenset()`.
    b.push("(local.set $fz (struct.get_u $SET 2 (local.get $s)))");
    b.push("(if (local.get $fz) (then");
    for c in "frozenset(".bytes() {
        b.push_in(1, format!("(call $write_char (i32.const {c}))"));
    }
    b.push("))");
    b.push("(if (i32.and (local.get $fz) (i32.eqz (local.get $n))) (then (call $write_char (i32.const 41)) (return)))");
    b.push("(if (i32.eqz (local.get $n))");
    b.push_in(1, "(then");
    for c in "set()".bytes() {
        b.push_in(2, format!("(call $write_char (i32.const {c}))"));
    }
    b.push_in(2, "(return)))");
    b.push("(local.set $seq (call $set_display_seq (local.get $s)))");
    b.push("(call $write_char (i32.const 123))"); // {
    b.push("(block $done (loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(if (i32.gt_s (local.get $i) (i32.const 0)) (then (call $write_char (i32.const 44)) (call $write_char (i32.const 32))))",
    );
    b.push_in(
        2,
        "(call $print_repr (call $py_index (local.get $seq) (local.get $i)))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)))");
    b.push("(call $write_char (i32.const 125))"); // }
    b.push("(if (local.get $fz) (then (call $write_char (i32.const 41))))");
    fs.push(Func {
        signature: "(func $print_set (param $s (ref null $SET))".into(),
        locals: vec![
            "(local $fz i32)".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $seq (ref null any))".into(),
        ],
        body: b,
    });

    // $set_add / $set_discard / $set_remove: the methods (fall back to dispatch
    // for non-set receivers). add returns None; remove raises KeyError if
    // absent; discard is a no-op if absent.
    for (fname, mode) in [("$set_add", 0), ("$set_discard", 1), ("$set_remove", 2)] {
        let mut b = Body::new();
        b.push(FROZEN_HAS_NO_SUCH_METHOD);
        if mode == 2 {
            // `xs.remove(x)` on a list: the first element equal to x (by
            // ==, so 2.0 finds a 2), else CPython's ValueError.
            b.push("(if (ref.test (ref $LIST) (local.get $r)) (then");
            b.push_in(1, "(local.set $ll (ref.cast (ref $LIST) (local.get $r)))");
            b.push_in(1, "(local.set $idx (i32.const 0))");
            b.push_in(1, "(block $found (loop $scan");
            b.push_in(
                2,
                "(if (i32.ge_s (local.get $idx) (struct.get $LIST 0 (local.get $ll))) (then (call $raise_list_remove) (unreachable)))",
            );
            b.push_in(
                2,
                "(br_if $found (call $item_eq (array.get $ITEMS (struct.get $LIST 1 (local.get $ll)) (local.get $idx)) (local.get $v)))",
            );
            b.push_in(
                2,
                "(local.set $idx (i32.add (local.get $idx) (i32.const 1)))",
            );
            b.push_in(2, "(br $scan)))");
            b.push_in(1, "(call $list_remove_at (local.get $ll) (local.get $idx))");
            b.push_in(1, "(return (global.get $NONE))))");
        }
        b.push("(if (i32.eqz (ref.test (ref $SET) (local.get $r)))");
        b.push_in(
            1,
            "(then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))",
        );
        b.push("(local.set $ss (ref.cast (ref $SET) (local.get $r)))");
        if mode == 0 {
            b.push("(call $set_insert (local.get $ss) (local.get $v))");
            b.push("(global.get $NONE)");
        } else {
            b.push("(local.set $idx (call $set_find (local.get $ss) (local.get $v)))");
            b.push("(if (i32.ge_s (local.get $idx) (i32.const 0))");
            b.push_in(
                1,
                "(then (call $set_remove_at (local.get $ss) (local.get $idx)))",
            );
            if mode == 2 {
                b.push_in(1, "(else (call $raise_key (local.get $v)) (unreachable))");
            }
            b.push(")");
            b.push("(global.get $NONE)");
        }
        fs.push(Func {
            signature: format!(
                "(func {fname} (param $r (ref null any)) (param $v (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
            ),
            locals: vec![
                "(local $ss (ref null $SET))".into(),
                "(local $ll (ref null $LIST))".into(),
                "(local $idx i32)".into(),
            ],
            body: b,
        });
    }

    // $dict_find: index of a key (by py_eq), or -1.
    let mut b = Body::new();
    b.push("(call $must_hash (local.get $k) (i32.const 0))");
    b.push("(local.set $n (struct.get $DICT 0 (local.get $d)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(if (call $item_eq (array.get $ITEMS (struct.get $DICT 1 (local.get $d)) (local.get $i)) (local.get $k))",
    );
    b.push_in(3, "(then (return (local.get $i)))");
    b.push_in(2, ")");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.const -1)");
    fs.push(Func {
        signature:
            "(func $dict_find (param $d (ref null $DICT)) (param $k (ref null any)) (result i32)"
                .into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $dict_get: value for a key; missing key traps (Python's KeyError).
    let mut b = Body::new();
    b.push("(local.set $dict (ref.cast (ref $DICT) (local.get $d)))");
    b.push("(local.set $i (call $dict_find (local.get $dict) (local.get $k)))");
    b.push("(if (i32.lt_s (local.get $i) (i32.const 0))");
    b.push_in(1, "(then (call $raise_key (local.get $k)))");
    b.push(")");
    b.push("(array.get $ITEMS (struct.get $DICT 2 (local.get $dict)) (local.get $i))");
    fs.push(Func {
        signature:
            "(func $dict_get (param $d (ref null any)) (param $k (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $dict (ref null $DICT))".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });

    // $dict_set: update an existing key or append a new entry (growing both
    // parallel arrays together).
    let mut b = Body::new();
    b.push("(local.set $dict (ref.cast (ref $DICT) (local.get $d)))");
    b.push("(local.set $i (call $dict_find (local.get $dict) (local.get $k)))");
    b.push("(if (i32.ge_s (local.get $i) (i32.const 0))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(array.set $ITEMS (struct.get $DICT 2 (local.get $dict)) (local.get $i) (local.get $v))",
    );
    b.push_in(2, "(return)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.set $len (struct.get $DICT 0 (local.get $dict)))");
    b.push("(local.set $keys (struct.get $DICT 1 (local.get $dict)))");
    b.push("(local.set $vals (struct.get $DICT 2 (local.get $dict)))");
    b.push("(if (i32.ge_s (local.get $len) (array.len (local.get $keys)))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $cap (i32.shl (i32.add (array.len (local.get $keys)) (i32.const 4)) (i32.const 1)))",
    );
    b.push_in(
        2,
        "(local.set $nk (array.new_default $ITEMS (local.get $cap)))",
    );
    b.push_in(
        2,
        "(local.set $nv (array.new_default $ITEMS (local.get $cap)))",
    );
    b.push_in(
        2,
        "(array.copy $ITEMS $ITEMS (local.get $nk) (i32.const 0) (local.get $keys) (i32.const 0) (local.get $len))",
    );
    b.push_in(
        2,
        "(array.copy $ITEMS $ITEMS (local.get $nv) (i32.const 0) (local.get $vals) (i32.const 0) (local.get $len))",
    );
    b.push_in(2, "(struct.set $DICT 1 (local.get $dict) (local.get $nk))");
    b.push_in(2, "(struct.set $DICT 2 (local.get $dict) (local.get $nv))");
    b.push_in(2, "(local.set $keys (local.get $nk))");
    b.push_in(2, "(local.set $vals (local.get $nv))");
    b.push_in(1, ")");
    b.push(")");
    b.push("(array.set $ITEMS (local.get $keys) (local.get $len) (local.get $k))");
    b.push("(array.set $ITEMS (local.get $vals) (local.get $len) (local.get $v))");
    b.push("(struct.set $DICT 0 (local.get $dict) (i32.add (local.get $len) (i32.const 1)))");
    fs.push(Func {
        signature:
            "(func $dict_set (param $d (ref null any)) (param $k (ref null any)) (param $v (ref null any))"
                .into(),
        locals: vec![
            "(local $dict (ref null $DICT))".into(),
            "(local $i i32)".into(),
            "(local $len i32)".into(),
            "(local $cap i32)".into(),
            "(local $keys (ref null $ITEMS))".into(),
            "(local $vals (ref null $ITEMS))".into(),
            "(local $nk (ref null $ITEMS))".into(),
            "(local $nv (ref null $ITEMS))".into(),
        ],
        body: b,
    });

    // $py_subscript / $py_set_subscript: general `obj[key]` — a custom
    // __getitem__ first, then dicts take the key as a value; lists/strings
    // unbox it as a position.
    let mut b = Body::new();
    b.push(format!(
        "(if (call $obj_has (local.get $r) {n}) (then (return (call $obj_call1 (local.get $r) (local.get $k) {n}))))",
        n = str_lit("__getitem__")
    ));
    b.push("(if (ref.test (ref $DICT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (call $dict_get (local.get $r) (local.get $k))))",
    );
    b.push(")");
    // Sets aren't subscriptable (even though iteration uses $py_index).
    b.push("(if (ref.test (ref $SET) (local.get $r)) (then (call $raise_not_sub (local.get $r)) (unreachable)))");
    b.push(INDEX_TYPE_CHECK);
    b.push("(call $py_index (local.get $r) (call $unbox (local.get $k)))");
    fs.push(Func {
        signature:
            "(func $py_subscript (param $r (ref null any)) (param $k (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    // A custom __setitem__ first: `g[i, j] = v` is g.__setitem__((i, j), v).
    b.push(format!(
        "(if (call $obj_has (local.get $r) {n}) (then (drop (call $dispatch_from (local.get $r) (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $r))) {n} (struct.new $LIST (i32.const 2) (array.new_fixed $ITEMS 2 (local.get $k) (local.get $v))))) (return)))",
        n = str_lit("__setitem__")
    ));
    b.push("(if (ref.test (ref $DICT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (call $dict_set (local.get $r) (local.get $k) (local.get $v))))",
    );
    b.push(")");
    // An instance without __setitem__ (checked above) can't take one.
    b.push("(if (ref.test (ref $OBJECT) (local.get $r)) (then (call $raise_no_item_assign (local.get $r))))");
    b.push(INDEX_TYPE_CHECK);
    b.push("(call $py_set_index (local.get $r) (call $unbox (local.get $k)) (local.get $v))");
    fs.push(Func {
        signature:
            "(func $py_set_subscript (param $r (ref null any)) (param $k (ref null any)) (param $v (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $slice_adjust: clamp one explicit slice bound into range, Python-style
    // (negative indices count from the end; out-of-range clamps, never errors).
    let mut b = Body::new();
    b.push("(if (i32.lt_s (local.get $i) (i32.const 0))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(if (i32.lt_s (local.get $i) (local.get $lower)) (then (local.set $i (local.get $lower)))))",
    );
    b.push_in(1, "(else");
    b.push_in(
        2,
        "(if (i32.gt_s (local.get $i) (local.get $upper)) (then (local.set $i (local.get $upper))))))",
    );
    b.push("(local.get $i)");
    fs.push(Func {
        signature:
            "(func $slice_adjust (param $i i32) (param $n i32) (param $lower i32) (param $upper i32) (result i32)"
                .into(),
        locals: vec![],
        body: b,
    });

    // $py_slice: `seq[start:stop:step]` for lists and strings. Bounds arrive
    // boxed, with $NONE for an omitted one; this mirrors CPython's
    // PySlice_AdjustIndices (clamping defaults that depend on the step's sign).
    let mut b = Body::new();
    b.push("(if (i32.eqz (i32.or (ref.test (ref $LIST) (local.get $r)) (call $is_str (local.get $r))))");
    b.push_in(1, "(then (call $raise_not_sub (local.get $r))))");
    b.push("(local.set $n (call $py_len (local.get $r)))");
    // step: default 1, zero is a ValueError.
    b.push("(if (ref.test (ref $NONE_T) (local.get $tv))");
    b.push_in(1, "(then (local.set $step (i32.const 1)))");
    b.push_in(1, "(else (local.set $step (call $unbox (local.get $tv)))))");
    b.push("(if (i32.eqz (local.get $step)) (then (call $raise_slice_step)))");
    // clamp bounds depend on the step's sign.
    b.push("(if (i32.lt_s (local.get $step) (i32.const 0))");
    b.push_in(
        1,
        "(then (local.set $lower (i32.const -1)) (local.set $upper (i32.sub (local.get $n) (i32.const 1))))",
    );
    b.push_in(
        1,
        "(else (local.set $lower (i32.const 0)) (local.set $upper (local.get $n))))",
    );
    // start: omitted -> step-dependent default; explicit -> clamp.
    b.push("(if (ref.test (ref $NONE_T) (local.get $sv))");
    b.push_in(
        1,
        "(then (if (i32.lt_s (local.get $step) (i32.const 0)) (then (local.set $start (local.get $upper))) (else (local.set $start (local.get $lower)))))",
    );
    b.push_in(
        1,
        "(else (local.set $start (call $slice_adjust (call $unbox (local.get $sv)) (local.get $n) (local.get $lower) (local.get $upper)))))",
    );
    // stop: omitted -> step-dependent default; explicit -> clamp.
    b.push("(if (ref.test (ref $NONE_T) (local.get $ev))");
    b.push_in(
        1,
        "(then (if (i32.lt_s (local.get $step) (i32.const 0)) (then (local.set $stop (local.get $lower))) (else (local.set $stop (local.get $upper)))))",
    );
    b.push_in(
        1,
        "(else (local.set $stop (call $slice_adjust (call $unbox (local.get $ev)) (local.get $n) (local.get $lower) (local.get $upper)))))",
    );
    // count = number of produced elements.
    b.push("(if (i32.gt_s (local.get $step) (i32.const 0))");
    b.push_in(
        1,
        "(then (if (i32.gt_s (local.get $stop) (local.get $start)) (then (local.set $count (i32.add (i32.div_s (i32.sub (i32.sub (local.get $stop) (local.get $start)) (i32.const 1)) (local.get $step)) (i32.const 1)))) (else (local.set $count (i32.const 0)))))",
    );
    b.push_in(
        1,
        "(else (if (i32.gt_s (local.get $start) (local.get $stop)) (then (local.set $count (i32.add (i32.div_s (i32.sub (i32.sub (local.get $start) (local.get $stop)) (i32.const 1)) (i32.sub (i32.const 0) (local.get $step))) (i32.const 1)))) (else (local.set $count (i32.const 0))))))",
    );
    // materialize: lists copy elements, strings copy bytes.
    b.push("(if (ref.test (ref $LIST) (local.get $r))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $src (struct.get $LIST 1 (ref.cast (ref $LIST) (local.get $r))))",
    );
    b.push_in(
        2,
        "(local.set $items (array.new_default $ITEMS (local.get $count)))",
    );
    b.push_in(2, "(local.set $i (local.get $start))");
    b.push_in(2, "(local.set $j (i32.const 0))");
    b.push_in(2, "(block $ld (loop $ln");
    b.push_in(
        3,
        "(br_if $ld (i32.ge_s (local.get $j) (local.get $count)))",
    );
    b.push_in(
        3,
        "(array.set $ITEMS (local.get $items) (local.get $j) (array.get $ITEMS (local.get $src) (local.get $i)))",
    );
    b.push_in(
        3,
        "(local.set $i (i32.add (local.get $i) (local.get $step)))",
    );
    b.push_in(3, "(local.set $j (i32.add (local.get $j) (i32.const 1)))");
    b.push_in(3, "(br $ln)))");
    b.push_in(
        2,
        "(return (struct.new $LIST (local.get $count) (local.get $items)))))",
    );
    // string path
    b.push("(local.set $ssrc (local.get $r))");
    b.push("(local.set $str (array.new_default $U16S (local.get $count)))");
    b.push("(local.set $i (local.get $start))");
    b.push("(local.set $j (i32.const 0))");
    b.push("(block $sd (loop $sn");
    b.push_in(
        1,
        "(br_if $sd (i32.ge_s (local.get $j) (local.get $count)))",
    );
    b.push_in(
        1,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $str)) (local.get $j) (call $sat (local.get $ssrc) (local.get $i)))",
    );
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (local.get $step)))",
    );
    b.push_in(1, "(local.set $j (i32.add (local.get $j) (i32.const 1)))");
    b.push_in(1, "(br $sn)))");
    b.push("(call $finish (local.get $str))");
    fs.push(Func {
        signature:
            "(func $py_slice (param $r (ref null any)) (param $sv (ref null any)) (param $ev (ref null any)) (param $tv (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $step i32)".into(),
            "(local $start i32)".into(),
            "(local $stop i32)".into(),
            "(local $lower i32)".into(),
            "(local $upper i32)".into(),
            "(local $count i32)".into(),
            "(local $i i32)".into(),
            "(local $j i32)".into(),
            "(local $src (ref null $ITEMS))".into(),
            "(local $items (ref null $ITEMS))".into(),
            "(local $ssrc (ref null any))".into(),
            "(local $str (ref null any))".into(),
        ],
        body: b,
    });

    // $dict_eq: same keys and values, order-insensitive (Python).
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $DICT 0 (local.get $a)))");
    b.push("(if (i32.ne (local.get $n) (struct.get $DICT 0 (local.get $b)))");
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(local.set $j (call $dict_find (local.get $b) (array.get $ITEMS (struct.get $DICT 1 (local.get $a)) (local.get $i))))",
    );
    b.push_in(2, "(if (i32.lt_s (local.get $j) (i32.const 0))");
    b.push_in(3, "(then (return (i32.const 0)))");
    b.push_in(2, ")");
    b.push_in(2, "(if (i32.eqz (call $item_eq");
    b.push_in(
        4,
        "(array.get $ITEMS (struct.get $DICT 2 (local.get $a)) (local.get $i))",
    );
    b.push_in(
        4,
        "(array.get $ITEMS (struct.get $DICT 2 (local.get $b)) (local.get $j))))",
    );
    b.push_in(3, "(then (return (i32.const 0)))");
    b.push_in(2, ")");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.const 1)");
    fs.push(Func {
        signature:
            "(func $dict_eq (param $a (ref null $DICT)) (param $b (ref null $DICT)) (result i32)"
                .into(),
        locals: vec![
            "(local $i i32)".into(),
            "(local $j i32)".into(),
            "(local $n i32)".into(),
        ],
        body: b,
    });

    // $print_dict: `{'k': v, ...}` with repr for both keys and values.
    let mut b = Body::new();
    b.push("(call $write_char (i32.const 123))"); // {
    b.push("(local.set $n (struct.get $DICT 0 (local.get $d)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(2, "(if (i32.gt_s (local.get $i) (i32.const 0))");
    b.push_in(
        3,
        "(then (call $write_char (i32.const 44)) (call $write_char (i32.const 32)))",
    );
    b.push_in(2, ")");
    b.push_in(
        2,
        "(call $print_repr (array.get $ITEMS (struct.get $DICT 1 (local.get $d)) (local.get $i)))",
    );
    b.push_in(2, "(call $write_char (i32.const 58))"); // :
    b.push_in(2, "(call $write_char (i32.const 32))");
    b.push_in(
        2,
        "(call $print_repr (array.get $ITEMS (struct.get $DICT 2 (local.get $d)) (local.get $i)))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(call $write_char (i32.const 125))"); // }
    fs.push(Func {
        signature: "(func $print_dict (param $d (ref null $DICT))".into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $list_contains: element-wise membership via py_eq.
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $LIST 0 (local.get $l)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(if (call $item_eq (array.get $ITEMS (struct.get $LIST 1 (local.get $l)) (local.get $i)) (local.get $item))",
    );
    b.push_in(3, "(then (return (i32.const 1)))");
    b.push_in(2, ")");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.const 0)");
    fs.push(Func {
        signature:
            "(func $list_contains (param $l (ref null $LIST)) (param $item (ref null any)) (result i32)"
                .into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $tuple_contains: element-wise membership via py_eq (like list_contains).
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $TUPLE 0 (local.get $l)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(if (call $item_eq (array.get $ITEMS (struct.get $TUPLE 1 (local.get $l)) (local.get $i)) (local.get $item))",
    );
    b.push_in(3, "(then (return (i32.const 1)))");
    b.push_in(2, ")");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.const 0)");
    fs.push(Func {
        signature:
            "(func $tuple_contains (param $l (ref null $TUPLE)) (param $item (ref null any)) (result i32)"
                .into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $str_contains: naive substring search (empty needle matches).
    let mut b = Body::new();
    b.push("(local.set $hl (call $slen (local.get $h)))");
    b.push("(local.set $nl (call $slen (local.get $needle)))");
    b.push("(if (i32.eqz (local.get $nl)) (then (return (i32.const 1))))");
    b.push("(block $no");
    b.push_in(1, "(loop $outer");
    b.push_in(
        2,
        "(br_if $no (i32.gt_s (i32.add (local.get $i) (local.get $nl)) (local.get $hl)))",
    );
    b.push_in(2, "(local.set $j (i32.const 0))");
    b.push_in(2, "(block $fail");
    b.push_in(3, "(loop $inner");
    b.push_in(
        4,
        "(if (i32.ge_s (local.get $j) (local.get $nl)) (then (return (i32.const 1))))",
    );
    b.push_in(4, "(br_if $fail (i32.ne");
    b.push_in(
        5,
        "(call $sat (local.get $h) (i32.add (local.get $i) (local.get $j)))",
    );
    b.push_in(5, "(call $sat (local.get $needle) (local.get $j))))");
    b.push_in(4, "(local.set $j (i32.add (local.get $j) (i32.const 1)))");
    b.push_in(4, "(br $inner)");
    b.push_in(3, ")");
    b.push_in(2, ")");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $outer)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.const 0)");
    fs.push(Func {
        signature:
            "(func $str_contains (param $h (ref null any)) (param $needle (ref null any)) (result i32)"
                .into(),
        locals: vec![
            "(local $hl i32)".into(),
            "(local $nl i32)".into(),
            "(local $i i32)".into(),
            "(local $j i32)".into(),
        ],
        body: b,
    });

    // $py_in: membership — list elements, dict keys, substrings.
    let mut b = Body::new();
    b.push("(if (ref.test (ref $LIST) (local.get $c))");
    b.push_in(
        1,
        "(then (return (call $list_contains (ref.cast (ref $LIST) (local.get $c)) (local.get $item))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $TUPLE) (local.get $c))");
    b.push_in(
        1,
        "(then (return (call $tuple_contains (ref.cast (ref $TUPLE) (local.get $c)) (local.get $item))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $SET) (local.get $c))");
    b.push_in(
        1,
        "(then (return (i32.ge_s (call $set_find (ref.cast (ref $SET) (local.get $c)) (local.get $item)) (i32.const 0)))))",
    );
    b.push("(if (ref.test (ref $DICT) (local.get $c))");
    b.push_in(
        1,
        "(then (return (i32.ge_s (call $dict_find (ref.cast (ref $DICT) (local.get $c)) (local.get $item)) (i32.const 0))))",
    );
    b.push(")");
    b.push("(if (call $is_str (local.get $c))");
    b.push_in(1, "(then");
    b.push_in(2, "(if (i32.eqz (call $is_str (local.get $item)))");
    b.push_in(3, "(then (call $raise_in_str (local.get $item)))");
    b.push_in(2, ")");
    b.push_in(
        2,
        "(return (call $str_contains (local.get $c) (local.get $item)))",
    );
    b.push_in(1, ")");
    b.push(")");
    b.push("(call $raise_not_iter (local.get $c))");
    b.push("unreachable");
    fs.push(Func {
        signature:
            "(func $py_in (param $item (ref null any)) (param $c (ref null any)) (result i32)"
                .into(),
        locals: vec![],
        body: b,
    });

    // $i32_to_str: decimal digits as a string. Works on the unsigned
    // magnitude so INT_MIN (whose negation overflows i32) is correct.
    let mut b = Body::new();
    b.push("(if (i32.eqz (local.get $v))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $s (array.new_default $U16S (i32.const 1)))");
    b.push_in(
        2,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $s)) (i32.const 0) (i32.const 48))",
    );
    b.push_in(2, "(return (call $finish (local.get $s)))");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.set $neg (i32.lt_s (local.get $v) (i32.const 0)))");
    b.push("(local.set $mag (select (i32.sub (i32.const 0) (local.get $v)) (local.get $v) (local.get $neg)))");
    b.push("(local.set $tmp (local.get $mag))");
    b.push("(block $counted");
    b.push_in(1, "(loop $count");
    b.push_in(2, "(br_if $counted (i32.eqz (local.get $tmp)))");
    b.push_in(
        2,
        "(local.set $len (i32.add (local.get $len) (i32.const 1)))",
    );
    b.push_in(
        2,
        "(local.set $tmp (i32.div_u (local.get $tmp) (i32.const 10)))",
    );
    b.push_in(2, "(br $count)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.set $s (array.new_default $U16S (i32.add (local.get $len) (local.get $neg))))");
    b.push("(local.set $i (i32.sub (i32.add (local.get $len) (local.get $neg)) (i32.const 1)))");
    b.push("(block $done");
    b.push_in(1, "(loop $fill");
    b.push_in(
        2,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $s)) (local.get $i) (i32.add (i32.const 48) (i32.rem_u (local.get $mag) (i32.const 10))))",
    );
    b.push_in(
        2,
        "(local.set $mag (i32.div_u (local.get $mag) (i32.const 10)))",
    );
    b.push_in(2, "(local.set $i (i32.sub (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br_if $done (i32.eqz (local.get $mag)))");
    b.push_in(2, "(br $fill)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(if (local.get $neg)");
    b.push_in(
        1,
        "(then (array.set $U16S (ref.cast (ref $U16S) (local.get $s)) (i32.const 0) (i32.const 45)))",
    );
    b.push(")");
    b.push("(call $finish (local.get $s))");
    fs.push(Func {
        signature: "(func $i32_to_str (param $v i32) (result (ref null any))".into(),
        locals: vec![
            "(local $neg i32)".into(),
            "(local $mag i32)".into(),
            "(local $tmp i32)".into(),
            "(local $len i32)".into(),
            "(local $i i32)".into(),
            "(local $s (ref null any))".into(),
        ],
        body: b,
    });

    // $to_str: str(x) — strings pass through; ints/bools/None convert.
    // Floats and containers raise a friendly not-yet error.
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(1, "(then (return (local.get $r)))");
    b.push(")");
    b.push("(if (ref.test (ref $BOOL) (local.get $r))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(return (if (result (ref null any)) (struct.get_u $BOOL 0 (ref.cast (ref $BOOL) (local.get $r)))",
    );
    b.push_in(3, format!("(then {})", str_lit("True")));
    b.push_in(3, format!("(else {})))", str_lit("False")));
    b.push_in(1, ")");
    b.push(")");
    b.push("(if (ref.test (ref $NONE_T) (local.get $r))");
    b.push_in(1, format!("(then (return {}))", str_lit("None")));
    b.push(")");
    b.push("(if (i32.or (ref.test (ref i31) (local.get $r)) (ref.test (ref $INT) (local.get $r)))");
    b.push_in(
        1,
        "(then (return (call $i32_to_str (call $unbox (local.get $r)))))",
    );
    b.push(")");
    // A float: the host's CPython-exact text (see the `fmt_f64` import).
    b.push("(if (ref.test (ref $FLOAT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (struct.new $JSSTR (ref.as_non_null (call $fmt_f64 (struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get $r))))))))",
    );
    b.push(")");
    // Collections render to their repr (elements in repr form).
    b.push("(if (ref.test (ref $LIST) (local.get $r)) (then (return (call $list_to_str (ref.cast (ref $LIST) (local.get $r))))))");
    b.push("(if (ref.test (ref $TUPLE) (local.get $r)) (then (return (call $tuple_to_str (ref.cast (ref $TUPLE) (local.get $r))))))");
    b.push("(if (ref.test (ref $DICT) (local.get $r)) (then (return (call $dict_to_str (ref.cast (ref $DICT) (local.get $r))))))");
    b.push("(if (ref.test (ref $SET) (local.get $r)) (then (return (call $set_to_str (ref.cast (ref $SET) (local.get $r))))))");
    b.push("(if (ref.test (ref $OBJECT) (local.get $r)) (then (return (call $object_to_str (local.get $r) (i32.const 1)))))");
    // An iterator shows as `<list_iterator object>` (CPython adds an
    // address, which no program can rely on).
    for (k, name) in [
        "list_iterator",
        "tuple_iterator",
        "str_ascii_iterator",
        "dict_keyiterator",
        "set_iterator",
    ]
    .iter()
    .enumerate()
    {
        b.push(format!(
            "(if (call $iter_kind_is (local.get $r) (i32.const {k})) (then (return {})))",
            str_lit(&format!("<{name} object>"))
        ));
    }
    b.push("(call $raise_no_str (local.get $r))");
    b.push("unreachable");
    fs.push(Func {
        signature: "(func $to_str (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $repr_str: the form used for collection elements — strings get quotes,
    // everything else uses $to_str.
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(
        1,
        format!(
            "(then (return (call $py_add (call $py_add {q} (local.get $r)) {q})))",
            q = str_lit("'")
        ),
    );
    b.push(")");
    b.push("(if (ref.test (ref $OBJECT) (local.get $r)) (then (return (call $object_to_str (local.get $r) (i32.const 0)))))");
    b.push("(call $to_str (local.get $r))");
    fs.push(Func {
        signature: "(func $repr_str (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $list_to_str / $tuple_to_str / $set_to_str: `[..]` / `(..)` / `{..}` with
    // repr-form elements joined by ", ". Built with $py_add (quadratic, fine at
    // classroom sizes).
    for (fname, ty, open, close) in [
        ("$list_to_str", "$LIST", "[", "]"),
        ("$tuple_to_str", "$TUPLE", "(", ")"),
        ("$set_to_str", "$SET", "{", "}"),
    ] {
        let mut b = Body::new();
        b.push(format!("(local.set $n (struct.get {ty} 0 (local.get $s)))"));
        if ty == "$SET" {
            b.push(format!(
                "(if (i32.and (i32.eqz (local.get $n)) (struct.get_u $SET 2 (local.get $s))) (then (return {})))",
                str_lit("frozenset()")
            ));
            b.push(format!(
                "(if (i32.eqz (local.get $n)) (then (return {})))",
                str_lit("set()")
            ));
            // Canonical sorted display when orderable (see $set_display_seq).
            b.push("(local.set $seq (call $set_display_seq (local.get $s)))");
        }
        b.push(format!("(local.set $res {})", str_lit(open)));
        b.push("(block $done (loop $next");
        b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
        b.push_in(
            2,
            format!(
                "(if (i32.gt_s (local.get $i) (i32.const 0)) (then (local.set $res (call $py_add (local.get $res) {}))))",
                str_lit(", ")
            ),
        );
        // Sets read through $seq (sorted); lists/tuples read their array directly.
        let elem = if ty == "$SET" {
            "(call $py_index (local.get $seq) (local.get $i))".to_string()
        } else {
            format!("(array.get $ITEMS (struct.get {ty} 1 (local.get $s)) (local.get $i))")
        };
        b.push_in(
            2,
            format!("(local.set $res (call $py_add (local.get $res) (call $repr_str {elem})))"),
        );
        b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
        b.push_in(2, "(br $next)))");
        // A 1-tuple keeps its trailing comma.
        if ty == "$TUPLE" {
            b.push(format!(
                "(if (i32.eq (local.get $n) (i32.const 1)) (then (local.set $res (call $py_add (local.get $res) {}))))",
                str_lit(",")
            ));
        }
        if ty == "$SET" {
            b.push(format!(
                "(if (struct.get_u $SET 2 (local.get $s)) (then (return (call $py_add (call $py_add (call $py_add {} (local.get $res)) {}) {}))))",
                str_lit("frozenset("),
                str_lit(close),
                str_lit(")")
            ));
        }
        b.push(format!(
            "(call $py_add (local.get $res) {})",
            str_lit(close)
        ));
        let mut locals = vec![
            "(local $n i32)".to_string(),
            "(local $i i32)".to_string(),
            "(local $res (ref null any))".to_string(),
        ];
        if ty == "$SET" {
            locals.push("(local $seq (ref null any))".to_string());
        }
        fs.push(Func {
            signature: format!("(func {fname} (param $s (ref null {ty})) (result (ref null any))"),
            locals,
            body: b,
        });
    }

    // $dict_to_str: `{k: v, ...}` (both repr).
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $DICT 0 (local.get $d)))");
    b.push(format!("(local.set $res {})", str_lit("{")));
    b.push("(block $done (loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        format!(
            "(if (i32.gt_s (local.get $i) (i32.const 0)) (then (local.set $res (call $py_add (local.get $res) {}))))",
            str_lit(", ")
        ),
    );
    b.push_in(
        2,
        "(local.set $res (call $py_add (local.get $res) (call $repr_str (array.get $ITEMS (struct.get $DICT 1 (local.get $d)) (local.get $i)))))",
    );
    b.push_in(
        2,
        format!(
            "(local.set $res (call $py_add (local.get $res) {}))",
            str_lit(": ")
        ),
    );
    b.push_in(
        2,
        "(local.set $res (call $py_add (local.get $res) (call $repr_str (array.get $ITEMS (struct.get $DICT 2 (local.get $d)) (local.get $i)))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)))");
    b.push(format!("(call $py_add (local.get $res) {})", str_lit("}")));
    fs.push(Func {
        signature: "(func $dict_to_str (param $d (ref null $DICT)) (result (ref null any))".into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $res (ref null any))".into(),
        ],
        body: b,
    });

    // $object_to_str: an instance as a string — __str__ (or __repr__) result if
    // defined, else `<Name object>`. `prefer_str` mirrors $object_display.
    let mut b = Body::new();
    b.push("(local.set $cls (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $obj))))");
    b.push("(if (local.get $prefer_str)");
    b.push_in(
        1,
        format!(
            "(then (local.set $m (call $class_lookup_method (local.get $cls) {}))))",
            str_lit("__str__")
        ),
    );
    b.push("(if (i32.eqz (ref.test (ref $METHOD) (local.get $m)))");
    b.push_in(
        1,
        format!(
            "(then (local.set $m (call $class_lookup_method (local.get $cls) {}))))",
            str_lit("__repr__")
        ),
    );
    b.push("(if (ref.test (ref $METHOD) (local.get $m))");
    b.push_in(
        1,
        "(then (return (call_ref $MFUNC (local.get $obj) (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)) (struct.get $METHOD 0 (ref.cast (ref $METHOD) (local.get $m)))))))",
    );
    b.push(format!(
        "(call $py_add (call $py_add {lt} (struct.get $CLASS 0 (local.get $cls))) {obj})",
        lt = str_lit("<"),
        obj = str_lit(" object>")
    ));
    fs.push(Func {
        signature:
            "(func $object_to_str (param $obj (ref null any)) (param $prefer_str i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $cls (ref null $CLASS))".into(),
            "(local $m (ref null any))".into(),
        ],
        body: b,
    });

    // $str_pad: pad a string to `width` with `fill`, aligned (0=left/1=right/
    // 2=center). Returns the string unchanged if already wide enough.
    let mut b = Body::new();
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(if (i32.ge_s (local.get $n) (local.get $width)) (then (return (local.get $ss))))");
    b.push("(local.set $pad (i32.sub (local.get $width) (local.get $n)))");
    b.push("(local.set $lp (if (result i32) (i32.eq (local.get $align) (i32.const 1)) (then (local.get $pad)) (else (if (result i32) (i32.eq (local.get $align) (i32.const 2)) (then (i32.div_s (local.get $pad) (i32.const 2))) (else (i32.const 0))))))");
    b.push("(local.set $out (array.new_default $U16S (local.get $width)))");
    b.push("(array.fill $U16S (ref.cast (ref $U16S) (local.get $out)) (i32.const 0) (local.get $fill) (local.get $width))");
    b.push("(call $scopy (local.get $out) (local.get $lp) (local.get $ss) (i32.const 0) (local.get $n))");
    b.push("(call $finish (local.get $out))");
    fs.push(Func {
        signature:
            "(func $str_pad (param $s (ref null any)) (param $width i32) (param $fill i32) (param $align i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $pad i32)".into(),
            "(local $lp i32)".into(),
            "(local $out (ref null any))".into(),
        ],
        body: b,
    });

    // $py_abs: float-aware absolute value.
    let mut b = Body::new();
    b.push("(if (result (ref null any)) (ref.test (ref $FLOAT) (local.get $r))");
    b.push_in(
        1,
        "(then (struct.new $FLOAT (f64.abs (struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get $r))))))",
    );
    b.push_in(1, "(else");
    b.push_in(2, "(local.set $v (call $unbox (local.get $r)))");
    b.push_in(
        2,
        "(call $box (select (i32.sub (i32.const 0) (local.get $v)) (local.get $v) (i32.lt_s (local.get $v) (i32.const 0))))",
    );
    b.push_in(1, "))");
    fs.push(Func {
        signature: "(func $py_abs (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec!["(local $v i32)".into()],
        body: b,
    });

    // min/max return the winning ORIGINAL value (min(1, 2.0) is 1, an int).
    // min/max reduce over an iterable (callers wrap multiple positional args in
    // a list). Comparison via $sort_lt (lexicographic for strings, else
    // numeric). Empty input is a ValueError. The winner keeps its original
    // value/type (so min(1, 2.0) is the int 1).
    for (name, take_when) in [
        // min: take element when element < acc.
        (
            "$py_min",
            "(call $sort_lt (local.get $el) (local.get $acc))",
        ),
        // max: take element when acc < element.
        (
            "$py_max",
            "(call $sort_lt (local.get $acc) (local.get $el))",
        ),
    ] {
        let mut b = Body::new();
        b.push("(local.set $n (call $py_len (local.get $seq)))");
        b.push("(if (i32.eqz (local.get $n)) (then (call $raise_empty) (unreachable)))");
        b.push("(local.set $acc (call $py_index (local.get $seq) (i32.const 0)))");
        b.push("(local.set $i (i32.const 1))");
        b.push("(block $d (loop $l");
        b.push_in(2, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
        b.push_in(
            2,
            "(local.set $el (call $py_index (local.get $seq) (local.get $i)))",
        );
        b.push_in(
            2,
            format!("(if {take_when} (then (local.set $acc (local.get $el))))"),
        );
        b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
        b.push_in(2, "(br $l)))");
        b.push("(local.get $acc)");
        fs.push(Func {
            signature: format!("(func {name} (param $seq (ref null any)) (result (ref null any))"),
            locals: vec![
                "(local $n i32)".into(),
                "(local $i i32)".into(),
                "(local $acc (ref null any))".into(),
                "(local $el (ref null any))".into(),
            ],
            body: b,
        });
    }

    // $py_bool: truthiness as a bool value.
    let mut b = Body::new();
    b.push("(call $bool (call $truthy (local.get $r)))");
    fs.push(Func {
        signature: "(func $py_bool (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $py_round1: round to the nearest integer, ties to even (f64.nearest is
    // exactly Python's round()). round(x, n) is $py_round2, in
    // decimal_helpers(): it needs the float's exact value, so the host does it.
    let mut b = Body::new();
    b.push("(call $box (call $f_to_i (f64.nearest (call $unbox_f64 (local.get $r)))))");
    fs.push(Func {
        signature: "(func $py_round1 (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // int(x): floats truncate toward zero; a string is parsed (so
    // int(input()) works); ints/bools pass through unbox.
    let mut b = Body::new();
    b.push("(if (ref.test (ref $FLOAT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (call $box (call $f_to_i (struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get $r)))))))",
    );
    b.push(")");
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(1, "(then (return (call $str_to_int (local.get $r))))");
    b.push(")");
    b.push("(call $box (call $unbox (local.get $r)))");
    fs.push(Func {
        signature: "(func $py_int (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $str_to_int: parse a decimal int from a string (surrounding spaces and an
    // optional sign allowed); anything else is a ValueError. Used by int() and
    // int(input()). A value outside i32 — the value model's int range — is an
    // OverflowError: this used to WRAP SILENTLY, printing a wrong number for
    // int('99999999999') while the native backend trapped.
    let mut b = Body::new();
    b.push("(local.set $n (call $slen (local.get $s)))");
    // skip leading spaces/tabs
    b.push("(block $sl (loop $sln");
    b.push_in(2, "(br_if $sl (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(local.set $c (call $sat (local.get $s) (local.get $i)))",
    );
    b.push_in(
        2,
        "(br_if $sl (i32.and (i32.ne (local.get $c) (i32.const 32)) (i32.ne (local.get $c) (i32.const 9))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $sln)))");
    // optional sign
    b.push("(local.set $sign (i32.const 1))");
    b.push("(if (i32.lt_s (local.get $i) (local.get $n))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $c (call $sat (local.get $s) (local.get $i)))",
    );
    b.push_in(2, "(if (i32.eq (local.get $c) (i32.const 45))");
    b.push_in(
        3,
        "(then (local.set $sign (i32.const -1)) (local.set $i (i32.add (local.get $i) (i32.const 1)))))",
    );
    b.push_in(2, "(if (i32.eq (local.get $c) (i32.const 43))");
    b.push_in(
        3,
        "(then (local.set $i (i32.add (local.get $i) (i32.const 1)))))",
    );
    b.push_in(1, "))");
    // digits
    b.push("(local.set $start (local.get $i))");
    b.push("(block $dl (loop $dln");
    b.push_in(2, "(br_if $dl (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(local.set $c (call $sat (local.get $s) (local.get $i)))",
    );
    b.push_in(
        2,
        "(br_if $dl (i32.or (i32.lt_u (local.get $c) (i32.const 48)) (i32.gt_u (local.get $c) (i32.const 57))))",
    );
    b.push_in(
        2,
        "(local.set $acc (i64.add (i64.mul (local.get $acc) (i64.const 10)) (i64.extend_i32_s (i32.sub (local.get $c) (i32.const 48)))))",
    );
    b.push_in(
        2,
        "(if (i64.gt_s (local.get $acc) (i64.const 2147483648)) (then (call $raise_overflow)))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $dln)))");
    // at least one digit required
    b.push("(if (i32.eq (local.get $i) (local.get $start)) (then (call $raise_int_parse (local.get $s))))");
    // skip trailing spaces/tabs
    b.push("(block $tl (loop $tln");
    b.push_in(2, "(br_if $tl (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(local.set $c (call $sat (local.get $s) (local.get $i)))",
    );
    b.push_in(
        2,
        "(br_if $tl (i32.and (i32.ne (local.get $c) (i32.const 32)) (i32.ne (local.get $c) (i32.const 9))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $tln)))");
    // any leftover char is junk
    b.push("(if (i32.lt_s (local.get $i) (local.get $n)) (then (call $raise_int_parse (local.get $s))))");
    b.push("(local.set $acc (i64.mul (i64.extend_i32_s (local.get $sign)) (local.get $acc)))");
    b.push(
        "(if (i32.or (i64.gt_s (local.get $acc) (i64.const 2147483647)) (i64.lt_s (local.get $acc) (i64.const -2147483648))) (then (call $raise_overflow)))",
    );
    b.push("(call $box (i32.wrap_i64 (local.get $acc)))");
    fs.push(Func {
        signature: "(func $str_to_int (param $s (ref null any)) (result (ref null any))".into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $c i32)".into(),
            "(local $sign i32)".into(),
            "(local $start i32)".into(),
            "(local $acc i64)".into(),
        ],
        body: b,
    });

    // $print_repr: element form used inside list printing — strings get
    // quotes (Python repr), everything else prints as itself.
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(1, "(then");
    b.push_in(2, "(call $write_char (i32.const 39))"); // '
    b.push_in(2, "(call $print_str (local.get $r))");
    b.push_in(2, "(call $write_char (i32.const 39))");
    b.push_in(2, "(return)");
    b.push_in(1, ")");
    b.push(")");
    // Instances inside containers use repr() — __repr__ only, never __str__.
    b.push("(if (ref.test (ref $OBJECT) (local.get $r))");
    b.push_in(
        1,
        "(then (call $object_display (local.get $r) (i32.const 0)) (return))",
    );
    b.push(")");
    b.push("(call $print_value (local.get $r))");
    fs.push(Func {
        signature: "(func $print_repr (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $print_list: `[e1, e2, ...]` with repr elements (nested lists recurse
    // through $print_value -> $print_list).
    let mut b = Body::new();
    b.push("(call $write_char (i32.const 91))"); // [
    b.push("(local.set $n (struct.get $LIST 0 (local.get $l)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(2, "(if (i32.gt_s (local.get $i) (i32.const 0))");
    b.push_in(
        3,
        "(then (call $write_char (i32.const 44)) (call $write_char (i32.const 32)))",
    );
    b.push_in(2, ")");
    b.push_in(
        2,
        "(call $print_repr (array.get $ITEMS (struct.get $LIST 1 (local.get $l)) (local.get $i)))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(call $write_char (i32.const 93))"); // ]
    fs.push(Func {
        signature: "(func $print_list (param $l (ref null $LIST))".into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $print_tuple: `(e1, e2)` with repr elements; a 1-tuple keeps the trailing
    // comma (`(x,)`) like Python.
    let mut b = Body::new();
    b.push("(call $write_char (i32.const 40))"); // (
    b.push("(local.set $n (struct.get $TUPLE 0 (local.get $l)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(2, "(if (i32.gt_s (local.get $i) (i32.const 0))");
    b.push_in(
        3,
        "(then (call $write_char (i32.const 44)) (call $write_char (i32.const 32)))",
    );
    b.push_in(2, ")");
    b.push_in(
        2,
        "(call $print_repr (array.get $ITEMS (struct.get $TUPLE 1 (local.get $l)) (local.get $i)))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    // Singleton tuple: trailing comma.
    b.push("(if (i32.eq (local.get $n) (i32.const 1)) (then (call $write_char (i32.const 44))))");
    b.push("(call $write_char (i32.const 41))"); // )
    fs.push(Func {
        signature: "(func $print_tuple (param $l (ref null $TUPLE))".into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $list_eq: element-wise equality (recurses through $item_eq).
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $LIST 0 (local.get $a)))");
    b.push("(if (i32.ne (local.get $n) (struct.get $LIST 0 (local.get $b)))");
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(2, "(if (i32.eqz (call $item_eq");
    b.push_in(
        4,
        "(array.get $ITEMS (struct.get $LIST 1 (local.get $a)) (local.get $i))",
    );
    b.push_in(
        4,
        "(array.get $ITEMS (struct.get $LIST 1 (local.get $b)) (local.get $i))))",
    );
    b.push_in(3, "(then (return (i32.const 0)))");
    b.push_in(2, ")");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.const 1)");
    fs.push(Func {
        signature:
            "(func $list_eq (param $a (ref null $LIST)) (param $b (ref null $LIST)) (result i32)"
                .into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $tuple_eq: element-wise equality (recurses through $item_eq), like list_eq.
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $TUPLE 0 (local.get $a)))");
    b.push("(if (i32.ne (local.get $n) (struct.get $TUPLE 0 (local.get $b)))");
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(2, "(if (i32.eqz (call $item_eq");
    b.push_in(
        4,
        "(array.get $ITEMS (struct.get $TUPLE 1 (local.get $a)) (local.get $i))",
    );
    b.push_in(
        4,
        "(array.get $ITEMS (struct.get $TUPLE 1 (local.get $b)) (local.get $i))))",
    );
    b.push_in(3, "(then (return (i32.const 0)))");
    b.push_in(2, ")");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.const 1)");
    fs.push(Func {
        signature:
            "(func $tuple_eq (param $a (ref null $TUPLE)) (param $b (ref null $TUPLE)) (result i32)"
                .into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $py_pow: `a ** b` with an integer exponent (a float/fractional exponent
    // isn't supported — unbox traps). Non-negative exponent on an int base
    // stays int (wrapping i32); a float base or negative exponent goes through
    // f64. `0 ** negative` is a ZeroDivisionError.
    let mut b = Body::new();
    // An instance's __pow__, else the exponent's __rpow__ (`2 ** v`), as for
    // the other operators.
    b.push(format!(
        "(if (call $obj_has (local.get $a) {n}) (then (return (call $obj_call1 (local.get $a) (local.get $b) {n}))))",
        n = str_lit("__pow__")
    ));
    b.push(format!(
        "(if (call $obj_has (local.get $b) {n}) (then (return (call $obj_call1 (local.get $b) (local.get $a) {n}))))",
        n = str_lit("__rpow__")
    ));
    // A float exponent. `x ** 0.5` is one f64.sqrt instruction, the same bits
    // as the correctly rounded pow for a positive x (a computed 0.5 counts
    // too). Anything else is src/crmath_core.rs's pow. A module whose every
    // `**` is sure not to need it never splices it, and the trap stands in so
    // the symbol always resolves.
    let cr_pow = |y: &str| {
        if uses_math {
            format!("(call $mw_m_pow (local.get $base) {y})")
        } else {
            "(block (result f64) (call $raise_pow_float) (unreachable))".to_string()
        }
    };
    b.push("(if (ref.test (ref $FLOAT) (local.get $b))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $base (call $unbox_f64 (local.get $a)))");
    b.push_in(2, "(local.set $y (call $unbox_f64 (local.get $b)))");
    b.push_in(2, "(if (i32.and (f64.eq (local.get $y) (f64.const 0.5)) (f64.gt (local.get $base) (f64.const 0))) (then (return (struct.new $FLOAT (f64.sqrt (local.get $base))))))");
    b.push_in(
        2,
        format!(
            "(return (struct.new $FLOAT (call $pow_ck (local.get $base) (local.get $y) {} (i32.const 1))))",
            cr_pow("(local.get $y)")
        ),
    );
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.set $e (call $unbox (local.get $b)))");
    // A float base, or a negative exponent: a float. Powers 0, 1, 2 and -1
    // are one exact-or-correctly-rounded step; multiplying any further would
    // round at each step and drift from CPython's answer.
    b.push("(if (i32.or (i32.lt_s (local.get $e) (i32.const 0)) (ref.test (ref $FLOAT) (local.get $a)))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $base (call $unbox_f64 (local.get $a)))");
    b.push_in(2, "(local.set $y (f64.convert_i32_s (local.get $e)))");
    b.push_in(2, "(local.set $facc");
    b.push_in(
        3,
        "(if (result f64) (i32.eqz (local.get $e)) (then (f64.const 1))",
    );
    b.push_in(
        3,
        "(else (if (result f64) (i32.eq (local.get $e) (i32.const 1)) (then (local.get $base))",
    );
    b.push_in(3, "(else (if (result f64) (i32.eq (local.get $e) (i32.const 2)) (then (f64.mul (local.get $base) (local.get $base)))");
    b.push_in(3, "(else (if (result f64) (i32.eq (local.get $e) (i32.const -1)) (then (f64.div (f64.const 1) (local.get $base)))");
    b.push_in(3, format!("(else {}))))))))", cr_pow("(local.get $y)")));
    b.push_in(2, ")");
    b.push_in(2, "(return (struct.new $FLOAT (call $pow_ck (local.get $base) (local.get $y) (local.get $facc) (i32.const 1))))))");
    // 0, 1 and -1 never grow, so they need no loop; any other base overflows
    // within 31 steps.
    b.push("(local.set $n (call $unbox (local.get $a)))");
    b.push("(if (i32.le_u (i32.add (local.get $n) (i32.const 1)) (i32.const 2))");
    b.push_in(1, "(then (if (i32.gt_s (local.get $e) (i32.const 2)) (then (local.set $e (i32.sub (i32.const 2) (i32.and (local.get $e) (i32.const 1))))))))");
    // non-negative exponent, integer base
    b.push("(local.set $acc (i32.const 1))");
    b.push("(local.set $i (i32.const 0))");
    b.push("(block $d3 (loop $l3");
    b.push_in(1, "(br_if $d3 (i32.ge_s (local.get $i) (local.get $e)))");
    b.push_in(
        1,
        "(local.set $acc (call $ck32 (i64.mul (i64.extend_i32_s (local.get $acc)) (i64.extend_i32_s (local.get $n)))))",
    );
    b.push_in(1, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(1, "(br $l3)))");
    b.push("(call $box (local.get $acc))");
    fs.push(Func {
        signature:
            "(func $py_pow (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $e i32)".into(),
            "(local $i i32)".into(),
            "(local $acc i32)".into(),
            "(local $n i32)".into(),
            "(local $facc f64)".into(),
            "(local $base f64)".into(),
            "(local $y f64)".into(),
        ],
        body: b,
    });

    // $print_str: the string goes to the host as ITSELF — one call.
    let mut b = Body::new();
    b.push("(call $write_str (call $unwrap (local.get $s)))");
    fs.push(Func {
        signature: "(func $print_str (param $s (ref null any))".into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $print_value: runtime type dispatch — strings as bytes, floats via the
    // host (which formats Python-style), bools as True/False, ints as digits.
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(1, "(then (return (call $print_str (local.get $r))))");
    b.push(")");
    b.push("(if (ref.test (ref $FLOAT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (call $write_f64 (struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get $r))))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $NONE_T) (local.get $r))");
    b.push_in(1, "(then");
    for c in "None".bytes() {
        b.push_in(2, format!("(call $write_char (i32.const {c}))"));
    }
    b.push_in(1, "(return))");
    b.push(")");
    b.push("(if (ref.test (ref $LIST) (local.get $r))");
    b.push_in(
        1,
        "(then (return (call $print_list (ref.cast (ref $LIST) (local.get $r)))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $TUPLE) (local.get $r))");
    b.push_in(
        1,
        "(then (return (call $print_tuple (ref.cast (ref $TUPLE) (local.get $r)))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $SET) (local.get $r))");
    b.push_in(
        1,
        "(then (return (call $print_set (ref.cast (ref $SET) (local.get $r)))))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $DICT) (local.get $r))");
    b.push_in(
        1,
        "(then (return (call $print_dict (ref.cast (ref $DICT) (local.get $r)))))",
    );
    b.push(")");
    // An iterator: its `<list_iterator object>` text.
    b.push("(if (ref.test (ref $ITER) (local.get $r)) (then (call $write_str (call $unwrap (call $to_str (local.get $r)))) (return)))");
    // $OBJECT: print via str()/__repr__ (slice 3), default `<Name object>`.
    b.push("(if (ref.test (ref $OBJECT) (local.get $r))");
    b.push_in(
        1,
        "(then (call $object_display (local.get $r) (i32.const 1)) (return))",
    );
    b.push(")");
    b.push("(if (ref.test (ref $BOOL) (local.get $r))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(if (struct.get_u $BOOL 0 (ref.cast (ref $BOOL) (local.get $r)))",
    );
    b.push_in(3, "(then");
    for c in "True".bytes() {
        b.push_in(4, format!("(call $write_char (i32.const {c}))"));
    }
    b.push_in(3, ")");
    b.push_in(3, "(else");
    for c in "False".bytes() {
        b.push_in(4, format!("(call $write_char (i32.const {c}))"));
    }
    b.push_in(3, ")))");
    b.push_in(1, "(else (call $write_i32 (call $unbox (local.get $r)))))");
    fs.push(Func {
        signature: "(func $print_value (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $list_concat: `[1] + [2]` makes a new list.
    let mut b = Body::new();
    b.push("(local.set $na (struct.get $LIST 0 (local.get $a)))");
    b.push("(local.set $nb (struct.get $LIST 0 (local.get $b)))");
    b.push(
        "(local.set $items (array.new_default $ITEMS (i32.add (local.get $na) (local.get $nb))))",
    );
    b.push("(array.copy $ITEMS $ITEMS (local.get $items) (i32.const 0) (struct.get $LIST 1 (local.get $a)) (i32.const 0) (local.get $na))");
    b.push("(array.copy $ITEMS $ITEMS (local.get $items) (local.get $na) (struct.get $LIST 1 (local.get $b)) (i32.const 0) (local.get $nb))");
    b.push("(struct.new $LIST (i32.add (local.get $na) (local.get $nb)) (local.get $items))");
    fs.push(Func {
        signature:
            "(func $list_concat (param $a (ref null $LIST)) (param $b (ref null $LIST)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $na i32)".into(),
            "(local $nb i32)".into(),
            "(local $items (ref null $ITEMS))".into(),
        ],
        body: b,
    });

    // $seq_repeat: `seq * n` for a string or list (Python's sequence repetition).
    // n <= 0 yields an empty copy. Elements are shared references (GC keeps them
    // alive), exactly like `xs + xs`.
    let mut b = Body::new();
    b.push("(if (i32.lt_s (local.get $n) (i32.const 0)) (then (local.set $n (i32.const 0))))");
    // String: copy the bytes n times into one fresh array.
    b.push("(if (call $is_str (local.get $s))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $sstr (local.get $s))");
    b.push_in(2, "(local.set $len (call $slen (local.get $sstr)))");
    b.push_in(
        2,
        "(local.set $ostr (array.new_default $U16S (i32.mul (local.get $len) (local.get $n))))",
    );
    b.push_in(2, "(local.set $i (i32.const 0))");
    b.push_in(2, "(block $ds (loop $Ls");
    b.push_in(3, "(br_if $ds (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        3,
        "(call $scopy (local.get $ostr) (i32.mul (local.get $i) (local.get $len)) (local.get $sstr) (i32.const 0) (local.get $len))",
    );
    b.push_in(3, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(3, "(br $Ls)))");
    b.push_in(2, "(return (call $finish (local.get $ostr)))");
    b.push_in(1, ")");
    b.push(")");
    // List: copy the backing items n times into one fresh array.
    b.push("(if (ref.test (ref $LIST) (local.get $s))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $src (struct.get $LIST 1 (ref.cast (ref $LIST) (local.get $s))))",
    );
    b.push_in(
        2,
        "(local.set $len (struct.get $LIST 0 (ref.cast (ref $LIST) (local.get $s))))",
    );
    b.push_in(
        2,
        "(local.set $items (array.new_default $ITEMS (i32.mul (local.get $len) (local.get $n))))",
    );
    b.push_in(2, "(local.set $i (i32.const 0))");
    b.push_in(2, "(block $dl (loop $Ll");
    b.push_in(3, "(br_if $dl (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        3,
        "(array.copy $ITEMS $ITEMS (local.get $items) (i32.mul (local.get $i) (local.get $len)) (local.get $src) (i32.const 0) (local.get $len))",
    );
    b.push_in(3, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(3, "(br $Ll)))");
    b.push_in(
        2,
        "(return (struct.new $LIST (i32.mul (local.get $len) (local.get $n)) (local.get $items)))",
    );
    b.push_in(1, ")");
    b.push(")");
    // Not a repeatable sequence: hand it back unchanged (callers guard this).
    b.push("(local.get $s)");
    fs.push(Func {
        signature:
            "(func $seq_repeat (param $s (ref null any)) (param $n i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $len i32)".into(),
            "(local $i i32)".into(),
            "(local $sstr (ref null any))".into(),
            "(local $ostr (ref null any))".into(),
            "(local $src (ref null $ITEMS))".into(),
            "(local $items (ref null $ITEMS))".into(),
        ],
        body: b,
    });

    // $py_add: Python `+` — a left operand's __add__ first, then list/string
    // concatenation when both sides match, numeric addition otherwise.
    let mut b = Body::new();
    b.push(format!(
        "(if (call $obj_has (local.get $a) {n}) (then (return (call $obj_call1 (local.get $a) (local.get $b) {n}))))",
        n = str_lit("__add__")
    ));
    // Reflected: `2 + v` runs v.__radd__(2) when the left side has no __add__.
    b.push(format!(
        "(if (call $obj_has (local.get $b) {n}) (then (return (call $obj_call1 (local.get $b) (local.get $a) {n}))))",
        n = str_lit("__radd__")
    ));
    // Strings first — an internalized string must never reach a concrete
    // ref.test (wasmtime's is_subtype panics on host externs), and concat is
    // one builtin call anyway.
    b.push("(if (i32.and (call $is_str (local.get $a)) (call $is_str (local.get $b))) (then (return (struct.new $JSSTR (call $js_concat (call $unwrap (local.get $a)) (call $unwrap (local.get $b)))))))");
    b.push("(if (call $is_str (local.get $a)) (then (call $raise_type_num (local.get $a)) (unreachable)))");
    b.push("(if (call $is_str (local.get $b)) (then (call $raise_type_num (local.get $b)) (unreachable)))");
    b.push(
        "(if (i32.and (ref.test (ref $LIST) (local.get $a)) (ref.test (ref $LIST) (local.get $b)))",
    );
    b.push_in(
        1,
        "(then (return (call $list_concat (ref.cast (ref $LIST) (local.get $a)) (ref.cast (ref $LIST) (local.get $b)))))",
    );
    b.push(")");
    b.push("(if (result (ref null any))");
    b.push_in(
        2,
        "(i32.and (call $is_str (local.get $a)) (call $is_str (local.get $b)))",
    );
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $sa (local.get $a))");
    b.push_in(2, "(local.set $sb (local.get $b))");
    b.push_in(
        2,
        "(local.set $out (array.new_default $U16S (i32.add (call $slen (local.get $sa)) (call $slen (local.get $sb)))))",
    );
    b.push_in(
        2,
        "(call $scopy (local.get $out) (i32.const 0) (local.get $sa) (i32.const 0) (call $slen (local.get $sa)))",
    );
    b.push_in(
        2,
        "(call $scopy (local.get $out) (call $slen (local.get $sa)) (local.get $sb) (i32.const 0) (call $slen (local.get $sb)))",
    );
    b.push_in(2, "(local.get $out)");
    b.push_in(1, ")");
    b.push_in(1, "(else");
    b.push_in(
        2,
        "(if (result (ref null any)) (call $either_float (local.get $a) (local.get $b))",
    );
    b.push_in(
        3,
        "(then (struct.new $FLOAT (f64.add (call $unbox_f64 (local.get $a)) (call $unbox_f64 (local.get $b)))))",
    );
    b.push_in(
        3,
        "(else (call $box (call $ck32 (i64.add (i64.extend_i32_s (call $unbox (local.get $a))) (i64.extend_i32_s (call $unbox (local.get $b))))))))))",
    );
    fs.push(Func {
        signature:
            "(func $py_add (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $sa (ref null any))".into(),
            "(local $sb (ref null any))".into(),
            "(local $out (ref null any))".into(),
        ],
        body: b,
    });

    // $py_iadd: the `+` of `+=`. A list on the left is extended in place and
    // returned, so every other name for it sees the change (CPython's
    // list.__iadd__); anything else is $py_add. $list_extend reads the
    // length once, so `xs += xs` doubles the list once.
    let mut b = Body::new();
    b.push(
        "(if (i32.and (ref.test (ref $LIST) (local.get $a)) (ref.test (ref $LIST) (local.get $b)))",
    );
    b.push_in(1, "(then (drop (call $list_extend (local.get $a) (local.get $b) (global.get $NONE) (global.get $NONE))) (return (local.get $a))))");
    b.push("(call $py_add (local.get $a) (local.get $b))");
    fs.push(Func {
        signature:
            "(func $py_iadd (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $py_inplace: `a OP= b` after the base operator gave `r`. A list, set or
    // dict on the left takes r's contents and is the result, so every other
    // name for it sees the change; anything else is r.
    let mut b = Body::new();
    b.push("(if (i32.and (ref.test (ref $LIST) (local.get $a)) (ref.test (ref $LIST) (local.get $r))) (then");
    b.push_in(1, "(struct.set $LIST 0 (ref.cast (ref $LIST) (local.get $a)) (struct.get $LIST 0 (ref.cast (ref $LIST) (local.get $r))))");
    b.push_in(1, "(struct.set $LIST 1 (ref.cast (ref $LIST) (local.get $a)) (struct.get $LIST 1 (ref.cast (ref $LIST) (local.get $r))))");
    b.push_in(1, "(return (local.get $a))))");
    b.push("(if (call $is_frozen (local.get $a)) (then (return (local.get $r))))");
    b.push("(if (i32.and (ref.test (ref $SET) (local.get $a)) (ref.test (ref $SET) (local.get $r))) (then");
    b.push_in(1, "(struct.set $SET 0 (ref.cast (ref $SET) (local.get $a)) (struct.get $SET 0 (ref.cast (ref $SET) (local.get $r))))");
    b.push_in(1, "(struct.set $SET 1 (ref.cast (ref $SET) (local.get $a)) (struct.get $SET 1 (ref.cast (ref $SET) (local.get $r))))");
    b.push_in(1, "(struct.set $SET 2 (ref.cast (ref $SET) (local.get $a)) (struct.get_u $SET 2 (ref.cast (ref $SET) (local.get $r))))");
    b.push_in(1, "(return (local.get $a))))");
    b.push("(if (i32.and (ref.test (ref $DICT) (local.get $a)) (ref.test (ref $DICT) (local.get $r))) (then");
    for field in 0..3 {
        b.push_in(
            1,
            format!("(struct.set $DICT {field} (ref.cast (ref $DICT) (local.get $a)) (struct.get $DICT {field} (ref.cast (ref $DICT) (local.get $r))))"),
        );
    }
    b.push_in(1, "(return (local.get $a))))");
    b.push("(local.get $r)");
    fs.push(Func {
        signature:
            "(func $py_inplace (param $a (ref null any)) (param $r (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $py_sub / $py_mul: a left operand's dunder first, then float promotion,
    // else i32.
    for (name, f_instr, i_instr, dunder, reflected) in [
        ("$py_sub", "f64.sub", "i64.sub", "__sub__", "__rsub__"),
        ("$py_mul", "f64.mul", "i64.mul", "__mul__", "__rmul__"),
    ] {
        let mut b = Body::new();
        // Leftover strings raise before ANY concrete ref.test can see them
        // (mul's seq arms below claim the valid str * int case first).
        if name == "$py_sub" {
            b.push("(if (call $is_str (local.get $a)) (then (call $raise_type_num (local.get $a)) (unreachable)))");
            b.push("(if (call $is_str (local.get $b)) (then (call $raise_type_num (local.get $b)) (unreachable)))");
        }
        // `set - set` is set difference (mode 3); other `-` is numeric.
        if name == "$py_sub" {
            b.push("(if (i32.and (ref.test (ref $SET) (local.get $a)) (ref.test (ref $SET) (local.get $b))) (then (return (call $py_setop (local.get $a) (local.get $b) (i32.const 3)))))");
        }
        // `seq * int` / `int * seq` — sequence repetition (str or list). The
        // int side may be inline (i31) or a boxed $INT; guard so a str/list on
        // the other side never reaches the numeric unbox path.
        if name == "$py_mul" {
            // str * int / int * str first, the string side cleared before any
            // ref.test runs on the OTHER side.
            b.push("(if (call $is_str (local.get $a)) (then (if (i32.and (i32.eqz (call $is_str (local.get $b))) (i32.or (ref.test (ref i31) (local.get $b)) (ref.test (ref $INT) (local.get $b)))) (then (return (call $seq_repeat (local.get $a) (call $unbox (local.get $b))))) (else (call $raise_type_num (local.get $b)) (unreachable)))))");
            b.push("(if (call $is_str (local.get $b)) (then (if (i32.or (ref.test (ref i31) (local.get $a)) (ref.test (ref $INT) (local.get $a))) (then (return (call $seq_repeat (local.get $b) (call $unbox (local.get $a))))) (else (call $raise_type_num (local.get $a)) (unreachable)))))");
            b.push("(if (i32.and (ref.test (ref $LIST) (local.get $a)) (i32.or (ref.test (ref i31) (local.get $b)) (ref.test (ref $INT) (local.get $b)))) (then (return (call $seq_repeat (local.get $a) (call $unbox (local.get $b))))))");
            b.push("(if (i32.and (ref.test (ref $LIST) (local.get $b)) (i32.or (ref.test (ref i31) (local.get $a)) (ref.test (ref $INT) (local.get $a)))) (then (return (call $seq_repeat (local.get $b) (call $unbox (local.get $a))))))");
        }
        b.push(format!(
            "(if (call $obj_has (local.get $a) {n}) (then (return (call $obj_call1 (local.get $a) (local.get $b) {n}))))",
            n = str_lit(dunder)
        ));
        b.push(format!(
            "(if (call $obj_has (local.get $b) {n}) (then (return (call $obj_call1 (local.get $b) (local.get $a) {n}))))",
            n = str_lit(reflected)
        ));
        b.push("(if (result (ref null any)) (call $either_float (local.get $a) (local.get $b))");
        b.push_in(
            1,
            format!("(then (struct.new $FLOAT ({f_instr} (call $unbox_f64 (local.get $a)) (call $unbox_f64 (local.get $b)))))"),
        );
        b.push_in(
            1,
            format!("(else (call $box (call $ck32 ({i_instr} (i64.extend_i32_s (call $unbox (local.get $a))) (i64.extend_i32_s (call $unbox (local.get $b))))))))"),
        );
        fs.push(Func {
            signature: format!(
                "(func {name} (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
            ),
            locals: vec![],
            body: b,
        });
    }

    // $py_lt / $py_le / $py_gt / $py_ge: ordered comparison (raw i32 0/1). A
    // left operand's dunder first (Vector/Fraction etc.); then TEXT, compared
    // lexicographically like CPython; otherwise as f64 (exact for every i32).
    //
    // The string branch derives all four from `$str_lt`, which sorted()/min()/
    // max() have always used via `$sort_lt`. Without it a student could write
    // max("apple", "pear") but not "apple" < "pear" — the same idea working in
    // one spelling and not the other, which is how a language turns into
    // folklore.
    for (name, f_instr, dunder, str_expr) in [
        (
            "$py_lt",
            "f64.lt",
            "__lt__",
            "(call $str_lt (local.get $sa) (local.get $sb))",
        ),
        // a <= b  is  !(b < a)
        (
            "$py_le",
            "f64.le",
            "__le__",
            "(i32.eqz (call $str_lt (local.get $sb) (local.get $sa)))",
        ),
        // a > b  is  b < a
        (
            "$py_gt",
            "f64.gt",
            "__gt__",
            "(call $str_lt (local.get $sb) (local.get $sa))",
        ),
        // a >= b  is  !(a < b)
        (
            "$py_ge",
            "f64.ge",
            "__ge__",
            "(i32.eqz (call $str_lt (local.get $sa) (local.get $sb)))",
        ),
    ] {
        let mut b = Body::new();
        b.push(format!(
            "(if (call $obj_has (local.get $a) {n}) (then (return (call $truthy (call $obj_call1 (local.get $a) (local.get $b) {n})))))",
            n = str_lit(dunder)
        ));
        b.push("(if (i32.and (call $is_str (local.get $a)) (call $is_str (local.get $b)))");
        b.push_in(1, "(then");
        b.push_in(2, "(local.set $sa (local.get $a))");
        b.push_in(2, "(local.set $sb (local.get $b))");
        b.push_in(2, format!("(return {str_expr})"));
        b.push_in(1, ")");
        b.push(")");
        b.push(format!(
            "({f_instr} (call $unbox_f64 (local.get $a)) (call $unbox_f64 (local.get $b)))"
        ));
        fs.push(Func {
            signature: format!(
                "(func {name} (param $a (ref null any)) (param $b (ref null any)) (result i32)"
            ),
            locals: vec![
                "(local $sa (ref null any))".into(),
                "(local $sb (ref null any))".into(),
            ],
            body: b,
        });
    }

    // $py_div: Python `/` — always float; division by zero traps loudly
    // (Python raises ZeroDivisionError; silent inf would be a wrong answer).
    let mut b = Body::new();
    b.push(format!(
        "(if (call $obj_has (local.get $a) {n}) (then (return (call $obj_call1 (local.get $a) (local.get $b) {n}))))",
        n = str_lit("__truediv__")
    ));
    b.push(format!(
        "(if (call $obj_has (local.get $b) {n}) (then (return (call $obj_call1 (local.get $b) (local.get $a) {n}))))",
        n = str_lit("__rtruediv__")
    ));
    b.push("(local.set $fb (call $unbox_f64 (local.get $b)))");
    b.push("(if (f64.eq (local.get $fb) (f64.const 0))");
    b.push_in(1, "(then (call $raise_zero_div))");
    b.push(")");
    b.push("(struct.new $FLOAT (f64.div (call $unbox_f64 (local.get $a)) (local.get $fb)))");
    fs.push(Func {
        signature:
            "(func $py_div (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec!["(local $fb f64)".into()],
        body: b,
    });

    // $py_matmul: `@` -- the left operand's __matmul__, else the right's
    // __rmatmul__; no built-in type defines it.
    let mut b = Body::new();
    b.push(format!(
        "(if (call $obj_has (local.get $a) {n}) (then (return (call $obj_call1 (local.get $a) (local.get $b) {n}))))",
        n = str_lit("__matmul__")
    ));
    b.push(format!(
        "(if (call $obj_has (local.get $b) {n}) (then (return (call $obj_call1 (local.get $b) (local.get $a) {n}))))",
        n = str_lit("__rmatmul__")
    ));
    b.push("(call $raise_matmul (local.get $a) (local.get $b))");
    b.push("unreachable");
    fs.push(Func {
        signature:
            "(func $py_matmul (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $py_neg: unary minus: an instance's __neg__, else int/float.
    let mut b = Body::new();
    b.push(format!(
        "(if (call $obj_has (local.get $r) {n}) (then (return (call $obj_call0 (local.get $r) {n}))))",
        n = str_lit("__neg__")
    ));
    b.push("(if (result (ref null any)) (ref.test (ref $FLOAT) (local.get $r))");
    b.push_in(
        1,
        "(then (struct.new $FLOAT (f64.neg (struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get $r))))))",
    );
    b.push_in(
        1,
        "(else (call $box (i32.sub (i32.const 0) (call $unbox (local.get $r))))))",
    );
    fs.push(Func {
        signature: "(func $py_neg (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $py_invert: bitwise NOT (`~x`). Integers only; `~x == x ^ -1 == -x - 1`.
    let mut b = Body::new();
    b.push("(call $box (i32.xor (call $unbox (local.get $r)) (i32.const -1)))");
    fs.push(Func {
        signature: "(func $py_invert (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $py_shl / $py_shr: integer bit shifts. Past 32 bits `<<` is an overflow,
    // as in any other whole-number arithmetic, and `>>` has shifted every bit
    // out, leaving the sign.
    let mut b = Body::new();
    b.push("(local.set $n (call $unbox (local.get $b)))");
    b.push("(local.set $x (call $unbox (local.get $a)))");
    b.push("(if (i32.lt_s (local.get $n) (i32.const 0)) (then (call $raise_shift_neg)))");
    b.push("(if (i32.eqz (local.get $x)) (then (return (call $box (i32.const 0)))))");
    b.push("(if (i32.gt_s (local.get $n) (i32.const 31)) (then (call $raise_overflow)))");
    b.push("(call $box (call $ck32 (i64.shl (i64.extend_i32_s (local.get $x)) (i64.extend_i32_s (local.get $n)))))");
    fs.push(Func {
        signature:
            "(func $py_shl (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec!["(local $n i32)".into(), "(local $x i32)".into()],
        body: b,
    });
    let mut b = Body::new();
    b.push("(local.set $n (call $unbox (local.get $b)))");
    b.push("(local.set $x (call $unbox (local.get $a)))");
    b.push("(if (i32.lt_s (local.get $n) (i32.const 0)) (then (call $raise_shift_neg)))");
    b.push("(if (i32.gt_s (local.get $n) (i32.const 31)) (then (local.set $n (i32.const 31))))");
    b.push("(call $box (i32.shr_s (local.get $x) (local.get $n)))");
    fs.push(Func {
        signature:
            "(func $py_shr (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec!["(local $n i32)".into(), "(local $x i32)".into()],
        body: b,
    });

    // $str_eq: byte-wise string equality.
    let mut b = Body::new();
    b.push("(local.set $n (call $slen (local.get $a)))");
    b.push("(if (i32.ne (local.get $n) (call $slen (local.get $b)))");
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_u (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(if (i32.ne (call $sat (local.get $a) (local.get $i)) (call $sat (local.get $b) (local.get $i)))",
    );
    b.push_in(3, "(then (return (i32.const 0)))");
    b.push_in(2, ")");
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.const 1)");
    fs.push(Func {
        signature: "(func $str_eq (param $a (ref null any)) (param $b (ref null any)) (result i32)"
            .into(),
        locals: vec!["(local $i i32)".into(), "(local $n i32)".into()],
        body: b,
    });

    // $cmp_value / $cmp_cond: a comparison with an instance on either side,
    // as CPython runs it. op: 0 ==, 1 !=, 2 <, 3 <=, 4 >, 5 >=. The left
    // operand's dunder answers first, then the right operand's reflected
    // one (`2 < v` is `v.__gt__(2)`), and its result is the VALUE of the
    // comparison, whatever it is (NumPy's `==` returns an array). With
    // neither, `==`/`!=` fall to $py_eq (identity for instances; `!=` is
    // `not ==`, CPython's default) and the ordering ones to their helpers.
    // $cmp_cond is the same in a condition: the result's truth, and no
    // boxing at all when neither side is an instance.
    let cmp_ops: [(&str, &str, &str); 6] = [
        (
            "__eq__",
            "__eq__",
            "(call $py_eq (local.get $a) (local.get $b))",
        ),
        (
            "__ne__",
            "__ne__",
            "(i32.eqz (call $py_eq (local.get $a) (local.get $b)))",
        ),
        (
            "__lt__",
            "__gt__",
            "(call $py_lt (local.get $a) (local.get $b))",
        ),
        (
            "__le__",
            "__ge__",
            "(call $py_le (local.get $a) (local.get $b))",
        ),
        (
            "__gt__",
            "__lt__",
            "(call $py_gt (local.get $a) (local.get $b))",
        ),
        (
            "__ge__",
            "__le__",
            "(call $py_ge (local.get $a) (local.get $b))",
        ),
    ];
    let mut b = Body::new();
    b.push("(if (i32.or (ref.test (ref $OBJECT) (local.get $a)) (ref.test (ref $OBJECT) (local.get $b)))");
    b.push_in(1, "(then");
    for (k, (fwd, rev, _)) in cmp_ops.iter().enumerate() {
        let (f, r) = (str_lit(fwd), str_lit(rev));
        b.push_in(
            2,
            format!(
                "(if (i32.eq (local.get $op) (i32.const {k})) (then \
                 (if (call $obj_has (local.get $a) {f}) (then (return (call $obj_call1 (local.get $a) (local.get $b) {f})))) \
                 (if (call $obj_has (local.get $b) {r}) (then (return (call $obj_call1 (local.get $b) (local.get $a) {r}))))))"
            ),
        );
    }
    b.push_in(1, "))");
    b.push("(call $bool (call $cmp_plain (local.get $a) (local.get $b) (local.get $op)))");
    fs.push(Func {
        signature: "(func $cmp_value (param $a (ref null any)) (param $b (ref null any)) (param $op i32) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });
    // $set_cmp: `<` `<=` `>` `>=` (ops 2..5) on two sets: (proper) subset
    // and superset. The superset forms are the subset ones with the sides
    // swapped; the proper ones (even ops) also need the smaller set to be
    // smaller.
    let mut b = Body::new();
    b.push("(if (i32.ge_s (local.get $op) (i32.const 4)) (then (local.set $t (local.get $a)) (local.set $a (local.get $b)) (local.set $b (local.get $t))))");
    b.push("(local.set $n (struct.get $SET 0 (local.get $a)))");
    b.push("(if (i32.eqz (i32.and (local.get $op) (i32.const 1))) (then (if (i32.ge_s (local.get $n) (struct.get $SET 0 (local.get $b))) (then (return (i32.const 0))))))");
    b.push("(block $d (loop $l");
    b.push_in(1, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(1, "(if (i32.lt_s (call $set_find (local.get $b) (array.get $ITEMS (struct.get $SET 1 (local.get $a)) (local.get $i))) (i32.const 0)) (then (return (i32.const 0))))");
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push("(i32.const 1)");
    fs.push(Func {
        signature: "(func $set_cmp (param $a (ref null $SET)) (param $b (ref null $SET)) (param $op i32) (result i32)".into(),
        locals: vec![
            "(local $t (ref null $SET))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });
    // $seq_cmp: `<` `<=` `>` `>=` (ops 2..5) on two lists or two tuples,
    // item by item as CPython does: the first pair that isn't equal decides,
    // by the same operator ($cmp_cond, so it may be an instance's own); if
    // one runs out first, the lengths decide.
    let mut b = Body::new();
    b.push("(local.set $na (call $py_len (local.get $a)))");
    b.push("(local.set $nb (call $py_len (local.get $b)))");
    b.push("(block $d (loop $l");
    b.push_in(1, "(br_if $d (i32.or (i32.ge_s (local.get $i) (local.get $na)) (i32.ge_s (local.get $i) (local.get $nb))))");
    b.push_in(
        1,
        "(local.set $x (call $py_index (local.get $a) (local.get $i)))",
    );
    b.push_in(
        1,
        "(local.set $y (call $py_index (local.get $b) (local.get $i)))",
    );
    b.push_in(1, "(if (i32.eqz (call $item_eq (local.get $x) (local.get $y))) (then (return (call $cmp_cond (local.get $x) (local.get $y) (local.get $op)))))");
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push("(if (i32.eq (local.get $op) (i32.const 2)) (then (return (i32.lt_s (local.get $na) (local.get $nb)))))");
    b.push("(if (i32.eq (local.get $op) (i32.const 3)) (then (return (i32.le_s (local.get $na) (local.get $nb)))))");
    b.push("(if (i32.eq (local.get $op) (i32.const 4)) (then (return (i32.gt_s (local.get $na) (local.get $nb)))))");
    b.push("(i32.ge_s (local.get $na) (local.get $nb))");
    fs.push(Func {
        signature: "(func $seq_cmp (param $a (ref null any)) (param $b (ref null any)) (param $op i32) (result i32)".into(),
        locals: vec![
            "(local $na i32)".into(),
            "(local $nb i32)".into(),
            "(local $i i32)".into(),
            "(local $x (ref null any))".into(),
            "(local $y (ref null any))".into(),
        ],
        body: b,
    });
    let mut b = Body::new();
    b.push(format!(
        "(if (i32.and (i32.ge_s (local.get $op) (i32.const 2)) {SAME_SEQ}) (then (return (call $seq_cmp (local.get $a) (local.get $b) (local.get $op)))))"
    ));
    b.push("(if (i32.and (i32.ge_s (local.get $op) (i32.const 2)) (i32.and (ref.test (ref $SET) (local.get $a)) (ref.test (ref $SET) (local.get $b))))");
    b.push_in(1, "(then (return (call $set_cmp (ref.cast (ref $SET) (local.get $a)) (ref.cast (ref $SET) (local.get $b)) (local.get $op)))))");
    for (k, (_, _, plain)) in cmp_ops.iter().enumerate() {
        b.push(format!(
            "(if (i32.eq (local.get $op) (i32.const {k})) (then (return {plain})))"
        ));
    }
    b.push("(unreachable)");
    fs.push(Func {
        signature: "(func $cmp_plain (param $a (ref null any)) (param $b (ref null any)) (param $op i32) (result i32)".into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    b.push("(if (i32.or (ref.test (ref $OBJECT) (local.get $a)) (ref.test (ref $OBJECT) (local.get $b)))");
    b.push_in(1, "(then (return (call $truthy (call $cmp_value (local.get $a) (local.get $b) (local.get $op))))))");
    b.push("(call $cmp_plain (local.get $a) (local.get $b) (local.get $op))");
    fs.push(Func {
        signature: "(func $cmp_cond (param $a (ref null any)) (param $b (ref null any)) (param $op i32) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $py_eq: Python `==` — a custom __eq__ (left, then reflected right);
    // otherwise objects compare by identity. None only equals None; strings
    // by value, string-vs-number is False; numbers (ints, bools as 1/0,
    // floats) compared as f64 (exact for i32).
    let mut b = Body::new();
    b.push("(if (i32.or (call $is_str (local.get $a)) (call $is_str (local.get $b))) (then (return (if (result i32) (i32.and (call $is_str (local.get $a)) (call $is_str (local.get $b))) (then (call $js_equals (call $unwrap (local.get $a)) (call $unwrap (local.get $b)))) (else (i32.const 0))))))");
    b.push(format!(
        "(if (call $obj_has (local.get $a) {n}) (then (return (call $truthy (call $obj_call1 (local.get $a) (local.get $b) {n})))))",
        n = str_lit("__eq__")
    ));
    b.push(format!(
        "(if (call $obj_has (local.get $b) {n}) (then (return (call $truthy (call $obj_call1 (local.get $b) (local.get $a) {n})))))",
        n = str_lit("__eq__")
    ));
    b.push("(if (i32.or (ref.test (ref $OBJECT) (local.get $a)) (ref.test (ref $OBJECT) (local.get $b)))");
    // Identity needs eq refs; a future non-eq value (an internalized JS
    // string) must compare UNEQUAL here, not trap the cast.
    b.push_in(
        1,
        "(then (return (if (result i32) (i32.and (ref.test (ref eq) (local.get $a)) (ref.test (ref eq) (local.get $b))) (then (ref.eq (ref.cast (ref eq) (local.get $a)) (ref.cast (ref eq) (local.get $b)))) (else (i32.const 0)))))",
    );
    b.push(")");
    b.push("(if (i32.or (ref.test (ref $NONE_T) (local.get $a)) (ref.test (ref $NONE_T) (local.get $b)))");
    b.push_in(
        1,
        "(then (return (i32.and (ref.test (ref $NONE_T) (local.get $a)) (ref.test (ref $NONE_T) (local.get $b)))))",
    );
    b.push(")");
    b.push(
        "(if (i32.and (ref.test (ref $LIST) (local.get $a)) (ref.test (ref $LIST) (local.get $b)))",
    );
    b.push_in(
        1,
        "(then (return (call $list_eq (ref.cast (ref $LIST) (local.get $a)) (ref.cast (ref $LIST) (local.get $b)))))",
    );
    b.push(")");
    b.push(
        "(if (i32.or (ref.test (ref $LIST) (local.get $a)) (ref.test (ref $LIST) (local.get $b)))",
    );
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push(
        "(if (i32.and (ref.test (ref $TUPLE) (local.get $a)) (ref.test (ref $TUPLE) (local.get $b)))",
    );
    b.push_in(
        1,
        "(then (return (call $tuple_eq (ref.cast (ref $TUPLE) (local.get $a)) (ref.cast (ref $TUPLE) (local.get $b)))))",
    );
    b.push(")");
    b.push(
        "(if (i32.or (ref.test (ref $TUPLE) (local.get $a)) (ref.test (ref $TUPLE) (local.get $b)))",
    );
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push(
        "(if (i32.and (ref.test (ref $SET) (local.get $a)) (ref.test (ref $SET) (local.get $b)))",
    );
    b.push_in(
        1,
        "(then (return (call $set_eq (ref.cast (ref $SET) (local.get $a)) (ref.cast (ref $SET) (local.get $b)))))",
    );
    b.push(")");
    b.push(
        "(if (i32.or (ref.test (ref $SET) (local.get $a)) (ref.test (ref $SET) (local.get $b)))",
    );
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push(
        "(if (i32.and (ref.test (ref $DICT) (local.get $a)) (ref.test (ref $DICT) (local.get $b)))",
    );
    b.push_in(
        1,
        "(then (return (call $dict_eq (ref.cast (ref $DICT) (local.get $a)) (ref.cast (ref $DICT) (local.get $b)))))",
    );
    b.push(")");
    b.push(
        "(if (i32.or (ref.test (ref $DICT) (local.get $a)) (ref.test (ref $DICT) (local.get $b)))",
    );
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push("(if (i32.and (call $is_str (local.get $a)) (call $is_str (local.get $b)))");
    b.push_in(
        1,
        "(then (return (call $str_eq (local.get $a) (local.get $b))))",
    );
    b.push(")");
    b.push("(if (i32.or (call $is_str (local.get $a)) (call $is_str (local.get $b)))");
    b.push_in(1, "(then (return (i32.const 0)))");
    b.push(")");
    b.push("(f64.eq (call $unbox_f64 (local.get $a)) (call $unbox_f64 (local.get $b)))");
    fs.push(Func {
        signature: "(func $py_eq (param $a (ref null any)) (param $b (ref null any)) (result i32)"
            .into(),
        locals: vec![],
        body: b,
    });

    // $item_eq: how a container compares one of its items with a value. The
    // very same object counts as equal without asking its __eq__, as in
    // CPython; anything else is `==`.
    let mut b = Body::new();
    b.push("(if (i32.and (ref.test (ref $OBJECT) (local.get $a)) (ref.test (ref $OBJECT) (local.get $b)))");
    b.push_in(
        1,
        "(then (if (ref.eq (ref.cast (ref $OBJECT) (local.get $a)) (ref.cast (ref $OBJECT) (local.get $b))) (then (return (i32.const 1)))))",
    );
    b.push(")");
    b.push("(call $py_eq (local.get $a) (local.get $b))");
    fs.push(Func {
        signature:
            "(func $item_eq (param $a (ref null any)) (param $b (ref null any)) (result i32)"
                .into(),
        locals: vec![],
        body: b,
    });

    // $range_list: materialize `range(start, end, step)` as a list (the value
    // form; the for-statement and comprehensions use a counted loop instead).
    let mut b = Body::new();
    b.push("(local.set $lst (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)))");
    // A zero step would loop forever; yield an empty range instead of hanging.
    b.push("(if (i32.eqz (local.get $step)) (then (return (local.get $lst))))");
    b.push("(local.set $i (local.get $start))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(
        2,
        "(br_if $done (if (result i32) (i32.gt_s (local.get $step) (i32.const 0)) (then (i32.ge_s (local.get $i) (local.get $end))) (else (i32.le_s (local.get $i) (local.get $end)))))",
    );
    b.push_in(
        2,
        "(drop (call $list_append (local.get $lst) (call $box (local.get $i))))",
    );
    b.push_in(
        2,
        "(local.set $i (i32.add (local.get $i) (local.get $step)))",
    );
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.get $lst)");
    fs.push(Func {
        signature:
            "(func $range_list (param $start i32) (param $end i32) (param $step i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $lst (ref null any))".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });

    // $enumerate: list of (index, element) tuples, index counting from $start.
    let mut b = Body::new();
    b.push("(local.set $lst (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)))");
    b.push("(local.set $n (call $py_len (local.get $seq)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(local.set $tup (array.new_default $ITEMS (i32.const 2)))",
    );
    b.push_in(
        2,
        "(array.set $ITEMS (local.get $tup) (i32.const 0) (call $box (i32.add (local.get $start) (local.get $i))))",
    );
    b.push_in(
        2,
        "(array.set $ITEMS (local.get $tup) (i32.const 1) (call $py_index (local.get $seq) (local.get $i)))",
    );
    b.push_in(
        2,
        "(drop (call $list_append (local.get $lst) (struct.new $TUPLE (i32.const 2) (local.get $tup))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.get $lst)");
    fs.push(Func {
        signature:
            "(func $enumerate (param $seq (ref null any)) (param $start i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $lst (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $tup (ref null $ITEMS))".into(),
        ],
        body: b,
    });

    // $zip2: list of (a[i], b[i]) tuples up to the shorter length.
    let mut b = Body::new();
    b.push("(local.set $lst (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)))");
    b.push("(local.set $na (call $py_len (local.get $a)))");
    b.push("(local.set $nb (call $py_len (local.get $b)))");
    b.push("(local.set $n (select (local.get $na) (local.get $nb) (i32.lt_s (local.get $na) (local.get $nb))))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(local.set $tup (array.new_default $ITEMS (i32.const 2)))",
    );
    b.push_in(
        2,
        "(array.set $ITEMS (local.get $tup) (i32.const 0) (call $py_index (local.get $a) (local.get $i)))",
    );
    b.push_in(
        2,
        "(array.set $ITEMS (local.get $tup) (i32.const 1) (call $py_index (local.get $b) (local.get $i)))",
    );
    b.push_in(
        2,
        "(drop (call $list_append (local.get $lst) (struct.new $TUPLE (i32.const 2) (local.get $tup))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.get $lst)");
    fs.push(Func {
        signature:
            "(func $zip2 (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $lst (ref null any))".into(),
            "(local $na i32)".into(),
            "(local $nb i32)".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $tup (ref null $ITEMS))".into(),
        ],
        body: b,
    });

    // $dict_view: dict.keys()/.values()/.items() (which = 0/1/2) as a list. A
    // non-dict receiver falls back to ordinary method dispatch, so a user class
    // may define methods with these names.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $DICT) (local.get $d)))");
    b.push_in(
        1,
        "(then (return (call $call_method (local.get $d) (local.get $name) (local.get $args)))))",
    );
    b.push("(local.set $dd (ref.cast (ref $DICT) (local.get $d)))");
    b.push("(local.set $n (struct.get $DICT 0 (local.get $dd)))");
    b.push("(local.set $items (array.new_default $ITEMS (local.get $n)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(2, "(if (i32.eq (local.get $which) (i32.const 0))");
    b.push_in(
        3,
        "(then (array.set $ITEMS (local.get $items) (local.get $i) (array.get $ITEMS (struct.get $DICT 1 (local.get $dd)) (local.get $i)))))",
    );
    b.push_in(2, "(if (i32.eq (local.get $which) (i32.const 1))");
    b.push_in(
        3,
        "(then (array.set $ITEMS (local.get $items) (local.get $i) (array.get $ITEMS (struct.get $DICT 2 (local.get $dd)) (local.get $i)))))",
    );
    b.push_in(2, "(if (i32.eq (local.get $which) (i32.const 2))");
    b.push_in(3, "(then");
    b.push_in(
        4,
        "(local.set $tup (array.new_default $ITEMS (i32.const 2)))",
    );
    b.push_in(
        4,
        "(array.set $ITEMS (local.get $tup) (i32.const 0) (array.get $ITEMS (struct.get $DICT 1 (local.get $dd)) (local.get $i)))",
    );
    b.push_in(
        4,
        "(array.set $ITEMS (local.get $tup) (i32.const 1) (array.get $ITEMS (struct.get $DICT 2 (local.get $dd)) (local.get $i)))",
    );
    b.push_in(
        4,
        "(array.set $ITEMS (local.get $items) (local.get $i) (struct.new $TUPLE (i32.const 2) (local.get $tup)))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(struct.new $LIST (local.get $n) (local.get $items))");
    fs.push(Func {
        signature:
            "(func $dict_view (param $d (ref null any)) (param $which i32) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $dd (ref null $DICT))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $items (ref null $ITEMS))".into(),
            "(local $tup (ref null $ITEMS))".into(),
        ],
        body: b,
    });

    // $py_sum: the items of an iterable added to `start`. Floats are added
    // the way CPython adds them (3.12 on): what each step loses to rounding
    // is kept in $lost and put back at the end, so the last digit agrees.
    // runtime/src/lib.rs (try_sum) says more, and does the same steps.
    let is_float = |v: &str| format!("(ref.test (ref $FLOAT) (local.get {v}))");
    let float_of =
        |v: &str| format!("(struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get {v})))");
    let is_whole = "(i32.or (i32.or (ref.test (ref i31) (local.get $el)) (ref.test (ref $INT) (local.get $el))) (ref.test (ref $BOOL) (local.get $el)))";
    // The total with what was lost put back; not once the total is infinite,
    // when the loss is no longer a number (x - x is 0 only for a finite x).
    let put_back = "(if (i32.and (f64.ne (local.get $lost) (f64.const 0)) (f64.eq (f64.sub (local.get $lost) (local.get $lost)) (f64.const 0))) (then (local.set $acc (struct.new $FLOAT (f64.add (local.get $total) (local.get $lost))))))";
    let mut b = Body::new();
    b.push("(call $need_number (local.get $start))");
    b.push("(local.set $acc (local.get $start))");
    b.push("(local.set $n (call $py_len (local.get $seq)))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        2,
        "(local.set $el (call $py_index (local.get $seq) (local.get $i)))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, format!("(if {}", is_float("$acc")));
    b.push_in(3, "(then");
    b.push_in(4, format!("(local.set $total {})", float_of("$acc")));
    b.push_in(4, format!("(if {}", is_float("$el")));
    b.push_in(5, "(then");
    b.push_in(6, format!("(local.set $x {})", float_of("$el")));
    b.push_in(
        6,
        "(local.set $sum (f64.add (local.get $total) (local.get $x)))",
    );
    b.push_in(6, "(local.set $lost (f64.add (local.get $lost)");
    b.push_in(
        7,
        "(if (result f64) (f64.ge (f64.abs (local.get $total)) (f64.abs (local.get $x)))",
    );
    b.push_in(
        8,
        "(then (f64.add (f64.sub (local.get $total) (local.get $sum)) (local.get $x)))",
    );
    b.push_in(
        8,
        "(else (f64.add (f64.sub (local.get $x) (local.get $sum)) (local.get $total))))))",
    );
    b.push_in(6, "(local.set $acc (struct.new $FLOAT (local.get $sum)))");
    b.push_in(6, "(br $next))");
    b.push_in(5, format!("(else (if (i32.eqz {is_whole})"));
    b.push_in(
        6,
        format!("(then {put_back} (local.set $lost (f64.const 0))))))"),
    );
    b.push_in(3, ")");
    b.push_in(2, ")");
    b.push_in(
        2,
        "(local.set $acc (call $py_add (local.get $acc) (local.get $el)))",
    );
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push(format!("(if {}", is_float("$acc")));
    b.push_in(
        1,
        format!("(then (local.set $total {}) {put_back})", float_of("$acc")),
    );
    b.push(")");
    b.push("(local.get $acc)");
    fs.push(Func {
        signature: "(func $py_sum (param $seq (ref null any)) (param $start (ref null any)) (result (ref null any))".into(),
        locals: vec![
            "(local $acc (ref null any))".into(),
            "(local $el (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $total f64)".into(),
            "(local $x f64)".into(),
            "(local $sum f64)".into(),
            "(local $lost f64)".into(),
        ],
        body: b,
    });

    // $need_number: a TypeError unless this is an int, a bool or a float.
    let mut b = Body::new();
    b.push("(if (i32.eqz (i32.or (i32.or (ref.test (ref i31) (local.get $r)) (ref.test (ref $INT) (local.get $r))) (i32.or (ref.test (ref $BOOL) (local.get $r)) (ref.test (ref $FLOAT) (local.get $r)))))");
    b.push_in(
        1,
        "(then (call $raise_type_num (local.get $r)) (unreachable))",
    );
    b.push(")");
    fs.push(Func {
        signature: "(func $need_number (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $py_any / $py_all: truthiness reductions over an iterable. `any` returns
    // TRUE on the first truthy element (else FALSE); `all` returns FALSE on the
    // first falsy element (else TRUE).
    for (fname, any, hit, miss) in [
        ("$py_any", true, "$TRUE", "$FALSE"),
        ("$py_all", false, "$FALSE", "$TRUE"),
    ] {
        let truthy = "(call $truthy (call $py_index (local.get $seq) (local.get $i)))";
        let cond = if any {
            truthy.to_string()
        } else {
            format!("(i32.eqz {truthy})")
        };
        let mut b = Body::new();
        b.push("(local.set $n (call $py_len (local.get $seq)))");
        b.push("(block $done (loop $next");
        b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
        b.push_in(2, format!("(if {cond} (then (return (global.get {hit}))))"));
        b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
        b.push_in(2, "(br $next)))");
        b.push(format!("(global.get {miss})"));
        fs.push(Func {
            signature: format!("(func {fname} (param $seq (ref null any)) (result (ref null any))"),
            locals: vec!["(local $n i32)".into(), "(local $i i32)".into()],
            body: b,
        });
    }

    // $str_lt: lexicographic byte comparison, `a < b` (shorter is smaller when
    // it's a prefix). Supports sorting strings.
    let mut b = Body::new();
    b.push("(local.set $la (call $slen (local.get $a)))");
    b.push("(local.set $lb (call $slen (local.get $b)))");
    b.push("(local.set $m (select (local.get $la) (local.get $lb) (i32.lt_s (local.get $la) (local.get $lb))))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $m)))");
    b.push_in(
        2,
        "(local.set $ca (call $sat (local.get $a) (local.get $i)))",
    );
    b.push_in(
        2,
        "(local.set $cb (call $sat (local.get $b) (local.get $i)))",
    );
    b.push_in(
        2,
        "(if (i32.lt_u (local.get $ca) (local.get $cb)) (then (return (i32.const 1))))",
    );
    b.push_in(
        2,
        "(if (i32.gt_u (local.get $ca) (local.get $cb)) (then (return (i32.const 0))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(i32.lt_s (local.get $la) (local.get $lb))");
    fs.push(Func {
        signature: "(func $str_lt (param $a (ref null any)) (param $b (ref null any)) (result i32)"
            .into(),
        locals: vec![
            "(local $la i32)".into(),
            "(local $lb i32)".into(),
            "(local $m i32)".into(),
            "(local $i i32)".into(),
            "(local $ca i32)".into(),
            "(local $cb i32)".into(),
        ],
        body: b,
    });

    // $sort_lt: `a < b` for sorting — lexicographic for two strings, item by
    // item for two lists or two tuples ($seq_cmp), numeric otherwise.
    let mut b = Body::new();
    b.push(format!(
        "(if {SAME_SEQ} (then (return (call $seq_cmp (local.get $a) (local.get $b) (i32.const 2)))))"
    ));
    b.push("(if (i32.and (call $is_str (local.get $a)) (call $is_str (local.get $b)))");
    b.push_in(
        1,
        "(then (return (call $str_lt (local.get $a) (local.get $b)))))",
    );
    b.push("(f64.lt (call $unbox_f64 (local.get $a)) (call $unbox_f64 (local.get $b)))");
    fs.push(Func {
        signature: "(func $sort_lt (param $a (ref null any)) (param $b (ref null any)) (result i32)"
            .into(),
        locals: vec![],
        body: b,
    });

    // $py_sorted: a new sorted list (insertion sort; classroom-sized inputs).
    let mut b = Body::new();
    b.push("(local.set $n (call $py_len (local.get $seq)))");
    b.push("(local.set $items (array.new_default $ITEMS (local.get $n)))");
    b.push("(local.set $i (i32.const 0))");
    b.push("(block $cd (loop $cl");
    b.push_in(1, "(br_if $cd (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(array.set $ITEMS (local.get $items) (local.get $i) (call $py_index (local.get $seq) (local.get $i)))",
    );
    b.push_in(1, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(1, "(br $cl)))");
    // insertion sort
    b.push("(local.set $i (i32.const 1))");
    b.push("(block $od (loop $ol");
    b.push_in(1, "(br_if $od (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(local.set $key (array.get $ITEMS (local.get $items) (local.get $i)))",
    );
    b.push_in(1, "(local.set $j (i32.sub (local.get $i) (i32.const 1)))");
    b.push_in(1, "(block $id (loop $il");
    b.push_in(2, "(br_if $id (i32.lt_s (local.get $j) (i32.const 0)))");
    // Ascending shifts while key < items[j]; reverse swaps the operands so it
    // shifts while key > items[j] (descending). Stable in both directions.
    b.push_in(
        2,
        "(local.set $cmp (if (result i32) (local.get $rev) (then (call $sort_lt (array.get $ITEMS (local.get $items) (local.get $j)) (local.get $key))) (else (call $sort_lt (local.get $key) (array.get $ITEMS (local.get $items) (local.get $j))))))",
    );
    b.push_in(2, "(br_if $id (i32.eqz (local.get $cmp)))");
    b.push_in(
        2,
        "(array.set $ITEMS (local.get $items) (i32.add (local.get $j) (i32.const 1)) (array.get $ITEMS (local.get $items) (local.get $j)))",
    );
    b.push_in(2, "(local.set $j (i32.sub (local.get $j) (i32.const 1)))");
    b.push_in(2, "(br $il)))");
    b.push_in(
        1,
        "(array.set $ITEMS (local.get $items) (i32.add (local.get $j) (i32.const 1)) (local.get $key))",
    );
    b.push_in(1, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(1, "(br $ol)))");
    b.push("(struct.new $LIST (local.get $n) (local.get $items))");
    fs.push(Func {
        signature:
            "(func $py_sorted (param $seq (ref null any)) (param $rev i32) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $j i32)".into(),
            "(local $items (ref null $ITEMS))".into(),
            "(local $key (ref null any))".into(),
            "(local $cmp i32)".into(),
        ],
        body: b,
    });

    // $py_sorted_by_key: insertion sort over an array of $TUPLE(key, elem)
    // pairs, comparing by each pair's element 0 via $sort_lt and swapping
    // whole pairs — the generic half of `sorted(xs, key=...)`'s
    // decorate-sort-undecorate. It never knows what the key function was;
    // the caller already computed every key before calling this, the same
    // separation $py_sorted already has from its own callers.
    let mut b = Body::new();
    b.push("(local.set $n (array.len (local.get $pairs)))");
    b.push("(local.set $i (i32.const 1))");
    b.push("(block $od (loop $ol");
    b.push_in(1, "(br_if $od (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(local.set $pair (array.get $ITEMS (local.get $pairs) (local.get $i)))",
    );
    b.push_in(
        1,
        "(local.set $key (array.get $ITEMS (struct.get $TUPLE 1 (ref.cast (ref $TUPLE) (local.get $pair))) (i32.const 0)))",
    );
    b.push_in(1, "(local.set $j (i32.sub (local.get $i) (i32.const 1)))");
    b.push_in(1, "(block $id (loop $il");
    b.push_in(2, "(br_if $id (i32.lt_s (local.get $j) (i32.const 0)))");
    b.push_in(
        2,
        "(local.set $jkey (array.get $ITEMS (struct.get $TUPLE 1 (ref.cast (ref $TUPLE) (array.get $ITEMS (local.get $pairs) (local.get $j)))) (i32.const 0)))",
    );
    b.push_in(
        2,
        "(local.set $cmp (if (result i32) (local.get $rev) (then (call $sort_lt (local.get $jkey) (local.get $key))) (else (call $sort_lt (local.get $key) (local.get $jkey)))))",
    );
    b.push_in(2, "(br_if $id (i32.eqz (local.get $cmp)))");
    b.push_in(
        2,
        "(array.set $ITEMS (local.get $pairs) (i32.add (local.get $j) (i32.const 1)) (array.get $ITEMS (local.get $pairs) (local.get $j)))",
    );
    b.push_in(2, "(local.set $j (i32.sub (local.get $j) (i32.const 1)))");
    b.push_in(2, "(br $il)))");
    b.push_in(
        1,
        "(array.set $ITEMS (local.get $pairs) (i32.add (local.get $j) (i32.const 1)) (local.get $pair))",
    );
    b.push_in(1, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(1, "(br $ol)))");
    b.push("(local.get $pairs)");
    fs.push(Func {
        signature:
            "(func $py_sorted_by_key (param $pairs (ref null $ITEMS)) (param $rev i32) (result (ref null $ITEMS))"
                .into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $j i32)".into(),
            "(local $pair (ref null any))".into(),
            "(local $key (ref null any))".into(),
            "(local $jkey (ref null any))".into(),
            "(local $cmp i32)".into(),
        ],
        body: b,
    });

    // $list_sort: in-place insertion sort (matches sorted()'s comparison).
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $LIST) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(local.set $ll (ref.cast (ref $LIST) (local.get $r)))");
    b.push("(local.set $items (struct.get $LIST 1 (local.get $ll)))");
    b.push("(local.set $n (struct.get $LIST 0 (local.get $ll)))");
    b.push("(local.set $i (i32.const 1))");
    b.push("(block $od (loop $ol");
    b.push_in(1, "(br_if $od (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(local.set $key (array.get $ITEMS (local.get $items) (local.get $i)))",
    );
    b.push_in(1, "(local.set $j (i32.sub (local.get $i) (i32.const 1)))");
    b.push_in(1, "(block $id (loop $il");
    b.push_in(2, "(br_if $id (i32.lt_s (local.get $j) (i32.const 0)))");
    b.push_in(2, "(br_if $id (i32.eqz (call $sort_lt (local.get $key) (array.get $ITEMS (local.get $items) (local.get $j)))))");
    b.push_in(2, "(array.set $ITEMS (local.get $items) (i32.add (local.get $j) (i32.const 1)) (array.get $ITEMS (local.get $items) (local.get $j)))");
    b.push_in(
        2,
        "(local.set $j (i32.sub (local.get $j) (i32.const 1))) (br $il)))",
    );
    b.push_in(1, "(array.set $ITEMS (local.get $items) (i32.add (local.get $j) (i32.const 1)) (local.get $key))");
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $ol)))",
    );
    b.push("(global.get $NONE)");
    fs.push(Func {
        signature:
            "(func $list_sort (param $r (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ll (ref null $LIST))".into(),
            "(local $items (ref null $ITEMS))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $j i32)".into(),
            "(local $key (ref null any))".into(),
        ],
        body: b,
    });

    // $list_reverse: reverse in place.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $LIST) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(local.set $ll (ref.cast (ref $LIST) (local.get $r)))");
    b.push("(local.set $items (struct.get $LIST 1 (local.get $ll)))");
    b.push("(local.set $lo (i32.const 0))");
    b.push("(local.set $hi (i32.sub (struct.get $LIST 0 (local.get $ll)) (i32.const 1)))");
    b.push("(block $d (loop $l");
    b.push_in(1, "(br_if $d (i32.ge_s (local.get $lo) (local.get $hi)))");
    b.push_in(
        1,
        "(local.set $key (array.get $ITEMS (local.get $items) (local.get $lo)))",
    );
    b.push_in(1, "(array.set $ITEMS (local.get $items) (local.get $lo) (array.get $ITEMS (local.get $items) (local.get $hi)))");
    b.push_in(
        1,
        "(array.set $ITEMS (local.get $items) (local.get $hi) (local.get $key))",
    );
    b.push_in(1, "(local.set $lo (i32.add (local.get $lo) (i32.const 1)))");
    b.push_in(
        1,
        "(local.set $hi (i32.sub (local.get $hi) (i32.const 1))) (br $l)))",
    );
    b.push("(global.get $NONE)");
    fs.push(Func {
        signature:
            "(func $list_reverse (param $r (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ll (ref null $LIST))".into(),
            "(local $items (ref null $ITEMS))".into(),
            "(local $lo i32)".into(),
            "(local $hi i32)".into(),
            "(local $key (ref null any))".into(),
        ],
        body: b,
    });

    // $list_extend: append every element of an iterable.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $LIST) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(local.set $n (call $py_len (local.get $it)))");
    b.push("(block $d (loop $l");
    b.push_in(1, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(drop (call $list_append (local.get $r) (call $py_index (local.get $it) (local.get $i))))",
    );
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push("(global.get $NONE)");
    fs.push(Func {
        signature:
            "(func $list_extend (param $r (ref null any)) (param $it (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec!["(local $n i32)".into(), "(local $i i32)".into()],
        body: b,
    });

    // $list_insert: insert before index `iv` (clamped like Python).
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $LIST) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(local.set $ll (ref.cast (ref $LIST) (local.get $r)))");
    b.push("(local.set $n (struct.get $LIST 0 (local.get $ll)))");
    b.push("(local.set $idx (call $unbox (local.get $iv)))");
    b.push("(if (i32.lt_s (local.get $idx) (i32.const 0)) (then (local.set $idx (i32.add (local.get $idx) (local.get $n))) (if (i32.lt_s (local.get $idx) (i32.const 0)) (then (local.set $idx (i32.const 0))))))");
    b.push(
        "(if (i32.gt_s (local.get $idx) (local.get $n)) (then (local.set $idx (local.get $n))))",
    );
    // grow if full
    b.push("(local.set $items (struct.get $LIST 1 (local.get $ll)))");
    b.push("(if (i32.ge_s (local.get $n) (array.len (local.get $items)))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $new (array.new_default $ITEMS (i32.shl (i32.add (array.len (local.get $items)) (i32.const 4)) (i32.const 1))))");
    b.push_in(2, "(array.copy $ITEMS $ITEMS (local.get $new) (i32.const 0) (local.get $items) (i32.const 0) (local.get $n))");
    b.push_in(2, "(struct.set $LIST 1 (local.get $ll) (local.get $new))");
    b.push_in(2, "(local.set $items (local.get $new))))");
    // shift [idx..n) right by one, then place
    b.push("(array.copy $ITEMS $ITEMS (local.get $items) (i32.add (local.get $idx) (i32.const 1)) (local.get $items) (local.get $idx) (i32.sub (local.get $n) (local.get $idx)))");
    b.push("(array.set $ITEMS (local.get $items) (local.get $idx) (local.get $x))");
    b.push("(struct.set $LIST 0 (local.get $ll) (i32.add (local.get $n) (i32.const 1)))");
    b.push("(global.get $NONE)");
    fs.push(Func {
        signature:
            "(func $list_insert (param $r (ref null any)) (param $iv (ref null any)) (param $x (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ll (ref null $LIST))".into(),
            "(local $items (ref null $ITEMS))".into(),
            "(local $new (ref null $ITEMS))".into(),
            "(local $n i32)".into(),
            "(local $idx i32)".into(),
        ],
        body: b,
    });

    // $py_count: element count (list/tuple) or substring count (str); else
    // method dispatch.
    let mut b = Body::new();
    for (tycheck, ty) in [("$LIST", "$LIST"), ("$TUPLE", "$TUPLE")] {
        let _ = tycheck;
        b.push(format!("(if (ref.test (ref {ty}) (local.get $r))"));
        b.push_in(1, "(then");
        b.push_in(
            2,
            format!("(local.set $n (struct.get {ty} 0 (ref.cast (ref {ty}) (local.get $r))))"),
        );
        b.push_in(
            2,
            "(local.set $i (i32.const 0)) (local.set $cnt (i32.const 0))",
        );
        b.push_in(2, "(block $d (loop $l");
        b.push_in(3, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
        b.push_in(3, format!("(if (call $item_eq (array.get $ITEMS (struct.get {ty} 1 (ref.cast (ref {ty}) (local.get $r))) (local.get $i)) (local.get $v)) (then (local.set $cnt (i32.add (local.get $cnt) (i32.const 1)))))"));
        b.push_in(
            3,
            "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
        );
        b.push_in(2, "(return (call $box (local.get $cnt)))");
        b.push_in(1, "))");
    }
    b.push("(call $str_count (local.get $r) (local.get $v) (local.get $name) (local.get $args))");
    fs.push(Func {
        signature:
            "(func $py_count (param $r (ref null any)) (param $v (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $cnt i32)".into(),
        ],
        body: b,
    });

    // $py_index_of: first index of an element (list/tuple) or substring (str);
    // ValueError if absent; else method dispatch.
    let mut b = Body::new();
    for ty in ["$LIST", "$TUPLE"] {
        b.push(format!("(if (ref.test (ref {ty}) (local.get $r))"));
        b.push_in(1, "(then");
        b.push_in(
            2,
            format!("(local.set $n (struct.get {ty} 0 (ref.cast (ref {ty}) (local.get $r))))"),
        );
        b.push_in(2, "(local.set $i (i32.const 0))");
        b.push_in(2, "(block $d (loop $l");
        b.push_in(3, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
        b.push_in(3, format!("(if (call $item_eq (array.get $ITEMS (struct.get {ty} 1 (ref.cast (ref {ty}) (local.get $r))) (local.get $i)) (local.get $v)) (then (return (call $box (local.get $i)))))"));
        b.push_in(
            3,
            "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
        );
        b.push_in(2, "(call $raise_not_found) (unreachable)");
        b.push_in(1, "))");
    }
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $res (call $str_find (local.get $r) (local.get $v) (local.get $name) (local.get $args)))");
    b.push_in(2, "(if (i32.lt_s (call $unbox (local.get $res)) (i32.const 0)) (then (call $raise_not_found) (unreachable)))");
    b.push_in(2, "(return (local.get $res))");
    b.push_in(1, "))");
    b.push("(call $call_method (local.get $r) (local.get $name) (local.get $args))");
    fs.push(Func {
        signature:
            "(func $py_index_of (param $r (ref null any)) (param $v (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $res (ref null any))".into(),
        ],
        body: b,
    });

    // $is_space: ASCII whitespace test (space, tab, newline, carriage return).
    let mut b = Body::new();
    b.push("(i32.or (i32.or (i32.eq (local.get $c) (i32.const 32)) (i32.eq (local.get $c) (i32.const 9))) (i32.or (i32.eq (local.get $c) (i32.const 10)) (i32.eq (local.get $c) (i32.const 13))))");
    fs.push(Func {
        signature: "(func $is_space (param $c i32) (result i32)".into(),
        locals: vec![],
        body: b,
    });

    // $str_sub: a fresh string copy of s[start .. start+len].
    let mut b = Body::new();
    b.push("(local.set $out (array.new_default $U16S (local.get $len)))");
    b.push("(call $scopy (local.get $out) (i32.const 0) (local.get $s) (local.get $start) (local.get $len))");
    b.push("(call $finish (local.get $out))");
    fs.push(Func {
        signature:
            "(func $str_sub (param $s (ref null any)) (param $start i32) (param $len i32) (result (ref null any))"
                .into(),
        locals: vec!["(local $out (ref null any))".into()],
        body: b,
    });

    // $str_match_at: do the `sl` bytes of `sep` occur in `h` starting at `at`?
    let mut b = Body::new();
    b.push("(block $done (loop $next");
    b.push_in(2, "(br_if $done (i32.ge_s (local.get $j) (local.get $sl)))");
    b.push_in(
        2,
        "(if (i32.ne (call $sat (local.get $h) (i32.add (local.get $at) (local.get $j))) (call $sat (local.get $sep) (local.get $j))) (then (return (i32.const 0))))",
    );
    b.push_in(2, "(local.set $j (i32.add (local.get $j) (i32.const 1)))");
    b.push_in(2, "(br $next)))");
    b.push("(i32.const 1)");
    fs.push(Func {
        signature:
            "(func $str_match_at (param $h (ref null any)) (param $at i32) (param $sep (ref null any)) (param $sl i32) (result i32)"
                .into(),
        locals: vec!["(local $j i32)".into()],
        body: b,
    });

    // $str_upper / $str_lower: ASCII case shift. Non-strings fall back to method
    // dispatch (so a class may define these names).
    for (name, lo, hi, delta) in [("$str_upper", 97, 122, -32), ("$str_lower", 65, 90, 32)] {
        let mut b = Body::new();
        b.push("(if (i32.eqz (call $is_str (local.get $s)))");
        b.push_in(
            1,
            "(then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))",
        );
        b.push("(local.set $ss (local.get $s))");
        b.push("(local.set $n (call $slen (local.get $ss)))");
        b.push("(local.set $out (array.new_default $U16S (local.get $n)))");
        b.push("(block $done (loop $next");
        b.push_in(2, "(br_if $done (i32.ge_s (local.get $i) (local.get $n)))");
        b.push_in(
            2,
            "(local.set $c (call $sat (local.get $ss) (local.get $i)))",
        );
        b.push_in(
            2,
            format!("(if (i32.and (i32.ge_u (local.get $c) (i32.const {lo})) (i32.le_u (local.get $c) (i32.const {hi}))) (then (local.set $c (i32.add (local.get $c) (i32.const {delta})))))"),
        );
        b.push_in(
            2,
            "(array.set $U16S (ref.cast (ref $U16S) (local.get $out)) (local.get $i) (local.get $c))",
        );
        b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
        b.push_in(2, "(br $next)))");
        b.push("(call $finish (local.get $out))");
        fs.push(Func {
            signature: format!(
                "(func {name} (param $s (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
            ),
            locals: vec![
                "(local $ss (ref null any))".into(),
                "(local $n i32)".into(),
                "(local $i i32)".into(),
                "(local $c i32)".into(),
                "(local $out (ref null any))".into(),
            ],
            body: b,
        });
    }

    // $str_strip: drop leading/trailing ASCII whitespace.
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s)))");
    b.push_in(
        1,
        "(then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))",
    );
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(local.set $start (i32.const 0))");
    b.push("(block $ld (loop $ln");
    b.push_in(
        2,
        "(br_if $ld (i32.ge_s (local.get $start) (local.get $n)))",
    );
    b.push_in(
        2,
        "(br_if $ld (i32.eqz (call $is_space (call $sat (local.get $ss) (local.get $start)))))",
    );
    b.push_in(
        2,
        "(local.set $start (i32.add (local.get $start) (i32.const 1)))",
    );
    b.push_in(2, "(br $ln)))");
    b.push("(local.set $end (local.get $n))");
    b.push("(block $td (loop $tn");
    b.push_in(
        2,
        "(br_if $td (i32.le_s (local.get $end) (local.get $start)))",
    );
    b.push_in(
        2,
        "(br_if $td (i32.eqz (call $is_space (call $sat (local.get $ss) (i32.sub (local.get $end) (i32.const 1))))))",
    );
    b.push_in(
        2,
        "(local.set $end (i32.sub (local.get $end) (i32.const 1)))",
    );
    b.push_in(2, "(br $tn)))");
    b.push("(call $str_sub (local.get $ss) (local.get $start) (i32.sub (local.get $end) (local.get $start)))");
    fs.push(Func {
        signature:
            "(func $str_strip (param $s (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $start i32)".into(),
            "(local $end i32)".into(),
        ],
        body: b,
    });

    // $str_split: `sep` None -> split on whitespace runs (no empty tokens);
    // otherwise split on each occurrence of the separator string (Python
    // semantics, empty tokens kept).
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s)))");
    b.push_in(
        1,
        "(then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))",
    );
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(local.set $lst (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)))");
    b.push("(if (ref.test (ref $NONE_T) (local.get $sep))");
    b.push_in(1, "(then");
    // whitespace split
    b.push_in(2, "(block $wd (loop $wn");
    b.push_in(3, "(block $sk (loop $skn");
    b.push_in(4, "(br_if $sk (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        4,
        "(br_if $sk (i32.eqz (call $is_space (call $sat (local.get $ss) (local.get $i)))))",
    );
    b.push_in(4, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(4, "(br $skn)))");
    b.push_in(3, "(br_if $wd (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(3, "(local.set $start (local.get $i))");
    b.push_in(3, "(block $tk (loop $tkn");
    b.push_in(4, "(br_if $tk (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        4,
        "(br_if $tk (call $is_space (call $sat (local.get $ss) (local.get $i))))",
    );
    b.push_in(4, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(4, "(br $tkn)))");
    b.push_in(
        3,
        "(drop (call $list_append (local.get $lst) (call $str_sub (local.get $ss) (local.get $start) (i32.sub (local.get $i) (local.get $start)))))",
    );
    b.push_in(3, "(br $wn)))");
    b.push_in(1, ")");
    b.push_in(1, "(else");
    // separator split
    b.push_in(2, "(local.set $sepc (local.get $sep))");
    b.push_in(2, "(local.set $sl (call $slen (local.get $sepc)))");
    b.push_in(2, "(if (i32.eqz (local.get $sl))");
    b.push_in(3, "(then (call $raise_empty_sep)))");
    b.push_in(2, "(local.set $start (i32.const 0))");
    b.push_in(2, "(block $pd (loop $pn");
    b.push_in(
        3,
        "(br_if $pd (i32.gt_s (i32.add (local.get $i) (local.get $sl)) (local.get $n)))",
    );
    b.push_in(
        3,
        "(if (call $str_match_at (local.get $ss) (local.get $i) (local.get $sepc) (local.get $sl))",
    );
    b.push_in(4, "(then");
    b.push_in(
        5,
        "(drop (call $list_append (local.get $lst) (call $str_sub (local.get $ss) (local.get $start) (i32.sub (local.get $i) (local.get $start)))))",
    );
    b.push_in(5, "(local.set $i (i32.add (local.get $i) (local.get $sl)))");
    b.push_in(5, "(local.set $start (local.get $i)))");
    b.push_in(
        4,
        "(else (local.set $i (i32.add (local.get $i) (i32.const 1)))))",
    );
    b.push_in(3, "(br $pn)))");
    b.push_in(
        2,
        "(drop (call $list_append (local.get $lst) (call $str_sub (local.get $ss) (local.get $start) (i32.sub (local.get $n) (local.get $start)))))",
    );
    b.push_in(1, ")");
    b.push(")");
    b.push("(local.get $lst)");
    fs.push(Func {
        signature:
            "(func $str_split (param $s (ref null any)) (param $sep (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $start i32)".into(),
            "(local $lst (ref null any))".into(),
            "(local $sepc (ref null any))".into(),
            "(local $sl i32)".into(),
        ],
        body: b,
    });

    // $str_join: join the (string) elements of an iterable with `sep`.
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $sep)))");
    b.push_in(
        1,
        "(then (return (call $call_method (local.get $sep) (local.get $name) (local.get $args)))))",
    );
    b.push("(local.set $sepc (local.get $sep))");
    b.push("(local.set $sl (call $slen (local.get $sepc)))");
    b.push("(local.set $cnt (call $py_len (local.get $it)))");
    // total length = sum(len(elem)) + sl*(cnt-1)
    b.push("(block $ld (loop $ln");
    b.push_in(2, "(br_if $ld (i32.ge_s (local.get $i) (local.get $cnt)))");
    b.push_in(
        2,
        "(local.set $elem (call $py_index (local.get $it) (local.get $i)))",
    );
    b.push_in(2, "(if (i32.eqz (call $is_str (local.get $elem))) (then (call $raise_join_item (local.get $elem) (local.get $i))))");
    b.push_in(
        2,
        "(local.set $total (i32.add (local.get $total) (call $slen (local.get $elem))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $ln)))");
    b.push(
        "(if (i32.gt_s (local.get $cnt) (i32.const 0)) (then (local.set $total (i32.add (local.get $total) (i32.mul (local.get $sl) (i32.sub (local.get $cnt) (i32.const 1)))))))",
    );
    // build
    b.push("(local.set $out (array.new_default $U16S (local.get $total)))");
    b.push("(local.set $i (i32.const 0))");
    b.push("(local.set $pos (i32.const 0))");
    b.push("(block $bd (loop $bn");
    b.push_in(2, "(br_if $bd (i32.ge_s (local.get $i) (local.get $cnt)))");
    b.push_in(2, "(if (i32.gt_s (local.get $i) (i32.const 0))");
    b.push_in(3, "(then");
    b.push_in(
        4,
        "(call $scopy (local.get $out) (local.get $pos) (local.get $sepc) (i32.const 0) (local.get $sl))",
    );
    b.push_in(
        4,
        "(local.set $pos (i32.add (local.get $pos) (local.get $sl)))))",
    );
    b.push_in(
        2,
        "(local.set $elem (call $py_index (local.get $it) (local.get $i)))",
    );
    b.push_in(2, "(local.set $el (call $slen (local.get $elem)))");
    b.push_in(
        2,
        "(call $scopy (local.get $out) (local.get $pos) (local.get $elem) (i32.const 0) (local.get $el))",
    );
    b.push_in(
        2,
        "(local.set $pos (i32.add (local.get $pos) (local.get $el)))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $bn)))");
    b.push("(call $finish (local.get $out))");
    fs.push(Func {
        signature:
            "(func $str_join (param $sep (ref null any)) (param $it (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $sepc (ref null any))".into(),
            "(local $sl i32)".into(),
            "(local $cnt i32)".into(),
            "(local $i i32)".into(),
            "(local $total i32)".into(),
            "(local $out (ref null any))".into(),
            "(local $pos i32)".into(),
            "(local $elem (ref null any))".into(),
            "(local $el i32)".into(),
        ],
        body: b,
    });

    // $str_replace: replace every non-overlapping occurrence of `old` with
    // `new` (count, then build to the exact length). Empty `old` returns the
    // original (lenient).
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s)))");
    b.push_in(
        1,
        "(then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))",
    );
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $oldc (local.get $old))");
    b.push("(local.set $newc (local.get $new))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(local.set $ol (call $slen (local.get $oldc)))");
    b.push("(local.set $nl (call $slen (local.get $newc)))");
    b.push("(if (i32.eqz (local.get $ol)) (then (return (local.get $ss))))");
    b.push("(block $cd (loop $cl");
    b.push_in(
        2,
        "(br_if $cd (i32.gt_s (i32.add (local.get $i) (local.get $ol)) (local.get $n)))",
    );
    b.push_in(
        2,
        "(if (call $str_match_at (local.get $ss) (local.get $i) (local.get $oldc) (local.get $ol))",
    );
    b.push_in(
        3,
        "(then (local.set $cnt (i32.add (local.get $cnt) (i32.const 1))) (local.set $i (i32.add (local.get $i) (local.get $ol))))",
    );
    b.push_in(
        3,
        "(else (local.set $i (i32.add (local.get $i) (i32.const 1)))))",
    );
    b.push_in(2, "(br $cl)))");
    b.push(
        "(local.set $total (i32.add (local.get $n) (i32.mul (local.get $cnt) (i32.sub (local.get $nl) (local.get $ol)))))",
    );
    b.push("(local.set $out (array.new_default $U16S (local.get $total)))");
    b.push("(local.set $i (i32.const 0))");
    b.push("(local.set $pos (i32.const 0))");
    b.push("(block $bd (loop $bl");
    b.push_in(2, "(br_if $bd (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(2, "(local.set $mt (i32.const 0))");
    b.push_in(
        2,
        "(if (i32.le_s (i32.add (local.get $i) (local.get $ol)) (local.get $n))",
    );
    b.push_in(
        3,
        "(then (local.set $mt (call $str_match_at (local.get $ss) (local.get $i) (local.get $oldc) (local.get $ol)))))",
    );
    b.push_in(2, "(if (local.get $mt)");
    b.push_in(3, "(then");
    b.push_in(
        4,
        "(call $scopy (local.get $out) (local.get $pos) (local.get $newc) (i32.const 0) (local.get $nl))",
    );
    b.push_in(
        4,
        "(local.set $pos (i32.add (local.get $pos) (local.get $nl)))",
    );
    b.push_in(
        4,
        "(local.set $i (i32.add (local.get $i) (local.get $ol))))",
    );
    b.push_in(3, "(else");
    b.push_in(
        4,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $out)) (local.get $pos) (call $sat (local.get $ss) (local.get $i)))",
    );
    b.push_in(
        4,
        "(local.set $pos (i32.add (local.get $pos) (i32.const 1)))",
    );
    b.push_in(4, "(local.set $i (i32.add (local.get $i) (i32.const 1)))))");
    b.push_in(2, "(br $bl)))");
    b.push("(call $finish (local.get $out))");
    fs.push(Func {
        signature:
            "(func $str_replace (param $s (ref null any)) (param $old (ref null any)) (param $new (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $oldc (ref null any))".into(),
            "(local $newc (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $ol i32)".into(),
            "(local $nl i32)".into(),
            "(local $i i32)".into(),
            "(local $cnt i32)".into(),
            "(local $total i32)".into(),
            "(local $out (ref null any))".into(),
            "(local $pos i32)".into(),
            "(local $mt i32)".into(),
        ],
        body: b,
    });

    // $str_starts / $str_ends: prefix / suffix test, returning a bool value.
    for (fname, at_start) in [("$str_starts", true), ("$str_ends", false)] {
        let mut b = Body::new();
        b.push("(if (i32.eqz (call $is_str (local.get $s)))");
        b.push_in(
            1,
            "(then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))",
        );
        b.push("(local.set $ss (local.get $s))");
        b.push("(local.set $pc (local.get $p))");
        b.push("(local.set $n (call $slen (local.get $ss)))");
        b.push("(local.set $pl (call $slen (local.get $pc)))");
        b.push(
            "(if (i32.gt_s (local.get $pl) (local.get $n)) (then (return (global.get $FALSE))))",
        );
        let at = if at_start {
            "(i32.const 0)".to_string()
        } else {
            "(i32.sub (local.get $n) (local.get $pl))".to_string()
        };
        b.push(format!(
            "(call $bool (call $str_match_at (local.get $ss) {at} (local.get $pc) (local.get $pl)))"
        ));
        fs.push(Func {
            signature: format!(
                "(func {fname} (param $s (ref null any)) (param $p (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
            ),
            locals: vec![
                "(local $ss (ref null any))".into(),
                "(local $pc (ref null any))".into(),
                "(local $n i32)".into(),
                "(local $pl i32)".into(),
            ],
            body: b,
        });
    }

    // $str_count: count non-overlapping occurrences of `sub`. $str_find:
    // index of the first occurrence, or -1. Both fall back to method dispatch
    // for a non-string receiver.
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s)))");
    b.push_in(
        1,
        "(then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))",
    );
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $subc (local.get $sub))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(local.set $sl (call $slen (local.get $subc)))");
    b.push("(if (i32.eqz (local.get $sl)) (then (return (call $box (i32.add (local.get $n) (i32.const 1))))))");
    b.push("(block $cd (loop $cl");
    b.push_in(
        2,
        "(br_if $cd (i32.gt_s (i32.add (local.get $i) (local.get $sl)) (local.get $n)))",
    );
    b.push_in(
        2,
        "(if (call $str_match_at (local.get $ss) (local.get $i) (local.get $subc) (local.get $sl))",
    );
    b.push_in(
        3,
        "(then (local.set $cnt (i32.add (local.get $cnt) (i32.const 1))) (local.set $i (i32.add (local.get $i) (local.get $sl))))",
    );
    b.push_in(
        3,
        "(else (local.set $i (i32.add (local.get $i) (i32.const 1)))))",
    );
    b.push_in(2, "(br $cl)))");
    b.push("(call $box (local.get $cnt))");
    fs.push(Func {
        signature:
            "(func $str_count (param $s (ref null any)) (param $sub (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $subc (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $sl i32)".into(),
            "(local $i i32)".into(),
            "(local $cnt i32)".into(),
        ],
        body: b,
    });
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s)))");
    b.push_in(
        1,
        "(then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))",
    );
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $subc (local.get $sub))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(local.set $sl (call $slen (local.get $subc)))");
    b.push("(block $fd (loop $fl");
    b.push_in(
        2,
        "(br_if $fd (i32.gt_s (i32.add (local.get $i) (local.get $sl)) (local.get $n)))",
    );
    b.push_in(
        2,
        "(if (call $str_match_at (local.get $ss) (local.get $i) (local.get $subc) (local.get $sl)) (then (return (call $box (local.get $i)))))",
    );
    b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
    b.push_in(2, "(br $fl)))");
    b.push("(call $box (i32.const -1))");
    fs.push(Func {
        signature:
            "(func $str_find (param $s (ref null any)) (param $sub (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $subc (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $sl i32)".into(),
            "(local $i i32)".into(),
        ],
        body: b,
    });

    // $str_isdigit / $str_isalpha: non-empty and every char in the class.
    for (fname, lo1, hi1, lo2, hi2) in [
        ("$str_isdigit", 48, 57, 48, 57),
        ("$str_isalpha", 65, 90, 97, 122),
    ] {
        let mut b = Body::new();
        b.push("(if (i32.eqz (call $is_str (local.get $s)))");
        b.push_in(
            1,
            "(then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))",
        );
        b.push("(local.set $ss (local.get $s))");
        b.push("(local.set $n (call $slen (local.get $ss)))");
        b.push("(if (i32.eqz (local.get $n)) (then (return (global.get $FALSE))))");
        b.push("(block $d (loop $l");
        b.push_in(2, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
        b.push_in(
            2,
            "(local.set $c (call $sat (local.get $ss) (local.get $i)))",
        );
        b.push_in(
            2,
            format!("(if (i32.eqz (i32.or (i32.and (i32.ge_u (local.get $c) (i32.const {lo1})) (i32.le_u (local.get $c) (i32.const {hi1}))) (i32.and (i32.ge_u (local.get $c) (i32.const {lo2})) (i32.le_u (local.get $c) (i32.const {hi2}))))) (then (return (global.get $FALSE))))"),
        );
        b.push_in(2, "(local.set $i (i32.add (local.get $i) (i32.const 1)))");
        b.push_in(2, "(br $l)))");
        b.push("(global.get $TRUE)");
        fs.push(Func {
            signature: format!(
                "(func {fname} (param $s (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
            ),
            locals: vec![
                "(local $ss (ref null any))".into(),
                "(local $n i32)".into(),
                "(local $i i32)".into(),
                "(local $c i32)".into(),
            ],
            body: b,
        });
    }

    // $str_capitalize: first char upper, the rest lower.
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s))) (then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))");
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(local.set $out (array.new_default $U16S (local.get $n)))");
    b.push("(block $d (loop $l");
    b.push_in(1, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(local.set $c (call $sat (local.get $ss) (local.get $i)))",
    );
    b.push_in(1, "(if (i32.eqz (local.get $i))");
    b.push_in(2, "(then (if (i32.and (i32.ge_u (local.get $c) (i32.const 97)) (i32.le_u (local.get $c) (i32.const 122))) (then (local.set $c (i32.sub (local.get $c) (i32.const 32))))))");
    b.push_in(2, "(else (if (i32.and (i32.ge_u (local.get $c) (i32.const 65)) (i32.le_u (local.get $c) (i32.const 90))) (then (local.set $c (i32.add (local.get $c) (i32.const 32)))))))");
    b.push_in(
        1,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $out)) (local.get $i) (local.get $c))",
    );
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push("(call $finish (local.get $out))");
    fs.push(Func {
        signature:
            "(func $str_capitalize (param $s (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $c i32)".into(),
            "(local $out (ref null any))".into(),
        ],
        body: b,
    });

    // $str_title: first letter of each word upper, the rest lower.
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s))) (then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))");
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(local.set $out (array.new_default $U16S (local.get $n)))");
    b.push("(block $d (loop $l");
    b.push_in(1, "(br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(
        1,
        "(local.set $c (call $sat (local.get $ss) (local.get $i)))",
    );
    b.push_in(1, "(local.set $al (i32.or (i32.and (i32.ge_u (local.get $c) (i32.const 65)) (i32.le_u (local.get $c) (i32.const 90))) (i32.and (i32.ge_u (local.get $c) (i32.const 97)) (i32.le_u (local.get $c) (i32.const 122)))))");
    b.push_in(1, "(if (local.get $al)");
    b.push_in(2, "(then (if (i32.eqz (local.get $prev))");
    b.push_in(3, "(then (if (i32.and (i32.ge_u (local.get $c) (i32.const 97)) (i32.le_u (local.get $c) (i32.const 122))) (then (local.set $c (i32.sub (local.get $c) (i32.const 32))))))");
    b.push_in(3, "(else (if (i32.and (i32.ge_u (local.get $c) (i32.const 65)) (i32.le_u (local.get $c) (i32.const 90))) (then (local.set $c (i32.add (local.get $c) (i32.const 32)))))))))");
    b.push_in(
        1,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $out)) (local.get $i) (local.get $c))",
    );
    b.push_in(1, "(local.set $prev (local.get $al))");
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push("(call $finish (local.get $out))");
    fs.push(Func {
        signature:
            "(func $str_title (param $s (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $i i32)".into(),
            "(local $c i32)".into(),
            "(local $al i32)".into(),
            "(local $prev i32)".into(),
            "(local $out (ref null any))".into(),
        ],
        body: b,
    });

    // $str_has_unit: is code unit `c` one of the characters of `chars`?
    let mut b = Body::new();
    b.push("(local.set $n (call $slen (local.get $chars)))");
    b.push("(block $d (loop $l (br_if $d (i32.ge_s (local.get $i) (local.get $n)))");
    b.push_in(1, "(if (i32.eq (call $sat (local.get $chars) (local.get $i)) (local.get $c)) (then (return (i32.const 1))))");
    b.push_in(
        1,
        "(local.set $i (i32.add (local.get $i) (i32.const 1))) (br $l)))",
    );
    b.push("(i32.const 0)");
    fs.push(Func {
        signature: "(func $str_has_unit (param $chars (ref null any)) (param $c i32) (result i32)"
            .into(),
        locals: vec!["(local $n i32)".into(), "(local $i i32)".into()],
        body: b,
    });

    // $str_stripc: `s.strip(chars)` / lstrip / rstrip (mode 0 both, 1 left,
    // 2 right). `chars` None is the whitespace strip.
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s))) (then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))");
    b.push("(if (ref.test (ref $NONE_T) (local.get $chars)) (then");
    b.push_in(1, "(if (i32.eq (local.get $mode) (i32.const 1)) (then (return (call $str_lstrip (local.get $s) (local.get $name) (local.get $args)))))");
    b.push_in(1, "(if (i32.eq (local.get $mode) (i32.const 2)) (then (return (call $str_rstrip (local.get $s) (local.get $name) (local.get $args)))))");
    b.push_in(
        1,
        "(return (call $str_strip (local.get $s) (local.get $name) (local.get $args)))))",
    );
    b.push("(if (i32.eqz (call $is_str (local.get $chars))) (then (call $raise_strip_arg) (unreachable)))");
    b.push("(local.set $start (i32.const 0))");
    b.push("(local.set $end (call $slen (local.get $s)))");
    b.push("(if (i32.ne (local.get $mode) (i32.const 2)) (then (block $d (loop $l");
    b.push_in(
        1,
        "(br_if $d (i32.ge_s (local.get $start) (local.get $end)))",
    );
    b.push_in(1, "(br_if $d (i32.eqz (call $str_has_unit (local.get $chars) (call $sat (local.get $s) (local.get $start)))))");
    b.push_in(
        1,
        "(local.set $start (i32.add (local.get $start) (i32.const 1))) (br $l)))))",
    );
    b.push("(if (i32.ne (local.get $mode) (i32.const 1)) (then (block $d (loop $l");
    b.push_in(
        1,
        "(br_if $d (i32.le_s (local.get $end) (local.get $start)))",
    );
    b.push_in(1, "(br_if $d (i32.eqz (call $str_has_unit (local.get $chars) (call $sat (local.get $s) (i32.sub (local.get $end) (i32.const 1))))))");
    b.push_in(
        1,
        "(local.set $end (i32.sub (local.get $end) (i32.const 1))) (br $l)))))",
    );
    b.push("(call $str_sub (local.get $s) (local.get $start) (i32.sub (local.get $end) (local.get $start)))");
    fs.push(Func {
        signature: "(func $str_stripc (param $s (ref null any)) (param $chars (ref null any)) (param $mode i32) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))".into(),
        locals: vec!["(local $start i32)".into(), "(local $end i32)".into()],
        body: b,
    });

    // $str_just: ljust (kind 0) / rjust (1) / center (2), padded with `fill`
    // (None = a space). CPython's center puts an odd extra fill on the left
    // when the width is odd: left = pad // 2 + (pad & width & 1).
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s))) (then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))");
    b.push("(local.set $fc (i32.const 32))");
    b.push("(if (i32.eqz (ref.test (ref $NONE_T) (local.get $fill))) (then");
    b.push_in(1, "(if (i32.or (i32.eqz (call $is_str (local.get $fill))) (i32.ne (call $slen (local.get $fill)) (i32.const 1))) (then (call $raise_fill_char) (unreachable)))");
    b.push_in(
        1,
        "(local.set $fc (call $sat (local.get $fill) (i32.const 0)))))",
    );
    b.push("(if (i32.lt_s (local.get $kind) (i32.const 2)) (then (return (call $str_pad (local.get $s) (local.get $width) (local.get $fc) (local.get $kind)))))");
    b.push("(local.set $n (call $slen (local.get $s)))");
    b.push("(if (i32.le_s (local.get $width) (local.get $n)) (then (return (local.get $s))))");
    b.push("(local.set $pad (i32.sub (local.get $width) (local.get $n)))");
    b.push("(local.set $left (i32.add (i32.div_s (local.get $pad) (i32.const 2)) (i32.and (local.get $pad) (i32.and (local.get $width) (i32.const 1)))))");
    b.push("(call $str_pad (call $str_pad (local.get $s) (i32.add (local.get $n) (local.get $left)) (local.get $fc) (i32.const 1)) (local.get $width) (local.get $fc) (i32.const 0))");
    fs.push(Func {
        signature: "(func $str_just (param $s (ref null any)) (param $width i32) (param $fill (ref null any)) (param $kind i32) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))".into(),
        locals: vec!["(local $fc i32)".into(), "(local $n i32)".into(), "(local $pad i32)".into(), "(local $left i32)".into()],
        body: b,
    });
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::TYPE_FILL_CHAR, |_, _, _| {});
    fs.push(Func {
        signature: "(func $raise_fill_char".into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::TYPE_STRIP_ARG, |_, _, _| {});
    fs.push(Func {
        signature: "(func $raise_strip_arg".into(),
        locals: vec![],
        body: b,
    });

    // $py_copy: `xs.copy()` of a list or set (a fresh one, same items);
    // anything else dispatches the method (an instance's own copy()).
    let mut b = Body::new();
    b.push(
        "(if (ref.test (ref $LIST) (local.get $r)) (then (return (call $py_list (local.get $r)))))",
    );
    b.push("(if (call $is_frozen (local.get $r)) (then (return (local.get $r))))");
    b.push(
        "(if (ref.test (ref $SET) (local.get $r)) (then (return (call $py_set (local.get $r)))))",
    );
    b.push("(call $call_method (local.get $r) (local.get $name) (local.get $args))");
    fs.push(Func {
        signature: "(func $py_copy (param $r (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $float_is_integer: `x.is_integer()` — a finite float with no fraction.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $FLOAT) (local.get $r))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(local.set $x (struct.get $FLOAT 0 (ref.cast (ref $FLOAT) (local.get $r))))");
    b.push("(call $bool (i32.and (f64.eq (f64.sub (local.get $x) (local.get $x)) (f64.const 0)) (f64.eq (f64.floor (local.get $x)) (local.get $x))))");
    fs.push(Func {
        signature: "(func $float_is_integer (param $r (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))".into(),
        locals: vec!["(local $x f64)".into()],
        body: b,
    });

    // $int_bit_count: `n.bit_count()` — the ones in the binary form of
    // abs(n), as CPython counts them; a bool is an int here too.
    let mut b = Body::new();
    b.push("(if (i32.eqz (i32.or (i32.or (ref.test (ref i31) (local.get $r)) (ref.test (ref $INT) (local.get $r))) (ref.test (ref $BOOL) (local.get $r)))) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))");
    b.push("(local.set $x (call $unbox (local.get $r)))");
    b.push("(call $box (i32.popcnt (select (i32.sub (i32.const 0) (local.get $x)) (local.get $x) (i32.lt_s (local.get $x) (i32.const 0)))))");
    fs.push(Func {
        signature: "(func $int_bit_count (param $r (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))".into(),
        locals: vec!["(local $x i32)".into()],
        body: b,
    });

    // $str_lstrip / $str_rstrip: one-sided whitespace trim.
    for (fname, left) in [("$str_lstrip", true), ("$str_rstrip", false)] {
        let mut b = Body::new();
        b.push("(if (i32.eqz (call $is_str (local.get $s))) (then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))");
        b.push("(local.set $ss (local.get $s))");
        b.push("(local.set $n (call $slen (local.get $ss)))");
        b.push("(local.set $start (i32.const 0))");
        b.push("(local.set $end (local.get $n))");
        if left {
            b.push("(block $d (loop $l");
            b.push_in(
                1,
                "(br_if $d (i32.ge_s (local.get $start) (local.get $end)))",
            );
            b.push_in(1, "(br_if $d (i32.eqz (call $is_space (call $sat (local.get $ss) (local.get $start)))))");
            b.push_in(
                1,
                "(local.set $start (i32.add (local.get $start) (i32.const 1))) (br $l)))",
            );
        } else {
            b.push("(block $d (loop $l");
            b.push_in(
                1,
                "(br_if $d (i32.le_s (local.get $end) (local.get $start)))",
            );
            b.push_in(1, "(br_if $d (i32.eqz (call $is_space (call $sat (local.get $ss) (i32.sub (local.get $end) (i32.const 1))))))");
            b.push_in(
                1,
                "(local.set $end (i32.sub (local.get $end) (i32.const 1))) (br $l)))",
            );
        }
        b.push("(call $str_sub (local.get $ss) (local.get $start) (i32.sub (local.get $end) (local.get $start)))");
        fs.push(Func {
            signature: format!(
                "(func {fname} (param $s (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
            ),
            locals: vec![
                "(local $ss (ref null any))".into(),
                "(local $n i32)".into(),
                "(local $start i32)".into(),
                "(local $end i32)".into(),
            ],
            body: b,
        });
    }

    // $str_zfill: pad with leading zeros to `width`, keeping a leading sign.
    let mut b = Body::new();
    b.push("(if (i32.eqz (call $is_str (local.get $s))) (then (return (call $call_method (local.get $s) (local.get $name) (local.get $args)))))");
    b.push("(local.set $ss (local.get $s))");
    b.push("(local.set $n (call $slen (local.get $ss)))");
    b.push("(local.set $w (call $unbox (local.get $wv)))");
    b.push("(if (i32.ge_s (local.get $n) (local.get $w)) (then (return (local.get $ss))))");
    b.push("(local.set $out (array.new_default $U16S (local.get $w)))");
    b.push("(array.fill $U16S (ref.cast (ref $U16S) (local.get $out)) (i32.const 0) (i32.const 48) (local.get $w))");
    // a leading + or - stays in front, zeros after it
    b.push("(local.set $c (if (result i32) (i32.gt_s (local.get $n) (i32.const 0)) (then (call $sat (local.get $ss) (i32.const 0))) (else (i32.const 0))))");
    b.push("(if (i32.or (i32.eq (local.get $c) (i32.const 43)) (i32.eq (local.get $c) (i32.const 45)))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $out)) (i32.const 0) (local.get $c))",
    );
    b.push_in(2, "(call $scopy (local.get $out) (i32.add (i32.sub (local.get $w) (local.get $n)) (i32.const 1)) (local.get $ss) (i32.const 1) (i32.sub (local.get $n) (i32.const 1))))");
    b.push_in(1, "(else");
    b.push_in(2, "(call $scopy (local.get $out) (i32.sub (local.get $w) (local.get $n)) (local.get $ss) (i32.const 0) (local.get $n))))");
    b.push("(call $finish (local.get $out))");
    fs.push(Func {
        signature:
            "(func $str_zfill (param $s (ref null any)) (param $wv (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $ss (ref null any))".into(),
            "(local $n i32)".into(),
            "(local $w i32)".into(),
            "(local $c i32)".into(),
            "(local $out (ref null any))".into(),
        ],
        body: b,
    });

    // $dict_remove_at / $list_remove_at: drop the entry at `idx`, shifting the
    // tail down (array.copy handles the overlap) and decrementing the count.
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $DICT 0 (local.get $d)))");
    b.push(
        "(array.copy $ITEMS $ITEMS (struct.get $DICT 1 (local.get $d)) (local.get $idx) (struct.get $DICT 1 (local.get $d)) (i32.add (local.get $idx) (i32.const 1)) (i32.sub (i32.sub (local.get $n) (local.get $idx)) (i32.const 1)))",
    );
    b.push(
        "(array.copy $ITEMS $ITEMS (struct.get $DICT 2 (local.get $d)) (local.get $idx) (struct.get $DICT 2 (local.get $d)) (i32.add (local.get $idx) (i32.const 1)) (i32.sub (i32.sub (local.get $n) (local.get $idx)) (i32.const 1)))",
    );
    b.push("(struct.set $DICT 0 (local.get $d) (i32.sub (local.get $n) (i32.const 1)))");
    fs.push(Func {
        signature: "(func $dict_remove_at (param $d (ref null $DICT)) (param $idx i32)".into(),
        locals: vec!["(local $n i32)".into()],
        body: b,
    });
    let mut b = Body::new();
    b.push("(local.set $n (struct.get $LIST 0 (local.get $l)))");
    b.push(
        "(array.copy $ITEMS $ITEMS (struct.get $LIST 1 (local.get $l)) (local.get $idx) (struct.get $LIST 1 (local.get $l)) (i32.add (local.get $idx) (i32.const 1)) (i32.sub (i32.sub (local.get $n) (local.get $idx)) (i32.const 1)))",
    );
    b.push("(struct.set $LIST 0 (local.get $l) (i32.sub (local.get $n) (i32.const 1)))");
    fs.push(Func {
        signature: "(func $list_remove_at (param $l (ref null $LIST)) (param $idx i32)".into(),
        locals: vec!["(local $n i32)".into()],
        body: b,
    });

    // $dict_get: dict.get(key[, default]) -> value or default (never raises).
    // Non-dict receiver falls back to method dispatch.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $DICT) (local.get $d)))");
    b.push_in(
        1,
        "(then (return (call $call_method (local.get $d) (local.get $name) (local.get $args)))))",
    );
    b.push("(local.set $dd (ref.cast (ref $DICT) (local.get $d)))");
    b.push("(local.set $idx (call $dict_find (local.get $dd) (local.get $key)))");
    b.push(
        "(if (i32.ge_s (local.get $idx) (i32.const 0)) (then (return (array.get $ITEMS (struct.get $DICT 2 (local.get $dd)) (local.get $idx)))))",
    );
    b.push("(local.get $default)");
    fs.push(Func {
        signature:
            "(func $dict_get_default (param $d (ref null any)) (param $key (ref null any)) (param $default (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $dd (ref null $DICT))".into(),
            "(local $idx i32)".into(),
        ],
        body: b,
    });

    // $py_pop: dict.pop(key[, default]) and list.pop([index]). `nargs` is the
    // Python argument count. Non-dict/non-list falls back to method dispatch.
    let mut b = Body::new();
    b.push("(if (ref.test (ref $DICT) (local.get $r))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $dd (ref.cast (ref $DICT) (local.get $r)))");
    b.push_in(
        2,
        "(if (i32.lt_s (local.get $nargs) (i32.const 1)) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))",
    );
    b.push_in(
        2,
        "(local.set $idx (call $dict_find (local.get $dd) (local.get $arg)))",
    );
    b.push_in(2, "(if (i32.ge_s (local.get $idx) (i32.const 0))");
    b.push_in(3, "(then");
    b.push_in(
        4,
        "(local.set $val (array.get $ITEMS (struct.get $DICT 2 (local.get $dd)) (local.get $idx)))",
    );
    b.push_in(4, "(call $dict_remove_at (local.get $dd) (local.get $idx))");
    b.push_in(4, "(return (local.get $val))))");
    b.push_in(
        2,
        "(if (i32.ge_s (local.get $nargs) (i32.const 2)) (then (return (local.get $default))))",
    );
    b.push_in(2, "(call $raise_key (local.get $arg))");
    b.push_in(2, "(unreachable)))");
    b.push("(if (ref.test (ref $LIST) (local.get $r))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $ll (ref.cast (ref $LIST) (local.get $r)))");
    b.push_in(2, "(local.set $n (struct.get $LIST 0 (local.get $ll)))");
    // CPython checks emptiness before the index: `[].pop(5)` is "pop from
    // empty list".
    b.push_in(
        2,
        "(if (i32.eqz (local.get $n)) (then (call $raise_pop_empty) (unreachable)))",
    );
    b.push_in(
        2,
        "(local.set $li (if (result i32) (i32.ge_s (local.get $nargs) (i32.const 1)) (then (call $unbox (local.get $arg))) (else (i32.sub (local.get $n) (i32.const 1)))))",
    );
    b.push_in(
        2,
        "(if (i32.lt_s (local.get $li) (i32.const 0)) (then (local.set $li (i32.add (local.get $li) (local.get $n)))))",
    );
    b.push_in(
        2,
        "(if (i32.or (i32.lt_s (local.get $li) (i32.const 0)) (i32.ge_s (local.get $li) (local.get $n))) (then (call $raise_pop_range) (unreachable)))",
    );
    b.push_in(
        2,
        "(local.set $val (array.get $ITEMS (struct.get $LIST 1 (local.get $ll)) (local.get $li)))",
    );
    b.push_in(2, "(call $list_remove_at (local.get $ll) (local.get $li))");
    b.push_in(2, "(return (local.get $val))))");
    // set.pop(): our sets keep insertion order, so the last element goes —
    // the same one the native runtime and the Stepper take.
    b.push(FROZEN_HAS_NO_SUCH_METHOD);
    b.push("(if (i32.and (ref.test (ref $SET) (local.get $r)) (i32.eqz (local.get $nargs)))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $ss (ref.cast (ref $SET) (local.get $r)))");
    b.push_in(2, "(local.set $n (struct.get $SET 0 (local.get $ss)))");
    b.push_in(
        2,
        "(if (i32.eqz (local.get $n)) (then (call $raise_pop_empty_set) (unreachable)))",
    );
    b.push_in(
        2,
        "(local.set $val (array.get $ITEMS (struct.get $SET 1 (local.get $ss)) (i32.sub (local.get $n) (i32.const 1))))",
    );
    b.push_in(
        2,
        "(call $set_remove_at (local.get $ss) (i32.sub (local.get $n) (i32.const 1)))",
    );
    b.push_in(2, "(return (local.get $val))))");
    b.push("(call $call_method (local.get $r) (local.get $name) (local.get $args))");
    fs.push(Func {
        signature:
            "(func $py_pop (param $r (ref null any)) (param $arg (ref null any)) (param $default (ref null any)) (param $nargs i32) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $dd (ref null $DICT))".into(),
            "(local $ll (ref null $LIST))".into(),
            "(local $ss (ref null $SET))".into(),
            "(local $idx i32)".into(),
            "(local $li i32)".into(),
            "(local $n i32)".into(),
            "(local $val (ref null any))".into(),
        ],
        body: b,
    });

    // $str_to_float / $py_float: float(x) — a string is parsed by the host
    // (`is_f64` then `parse_f64`: correctly rounded, CPython's rules); a
    // number converts.
    let mut b = Body::new();
    b.push(
        "(if (i32.eqz (call $is_f64 (call $unwrap (local.get $s)))) (then (call $raise_float_parse (local.get $s)) (unreachable)))",
    );
    b.push("(struct.new $FLOAT (call $parse_f64 (call $unwrap (local.get $s))))");
    fs.push(Func {
        signature: "(func $str_to_float (param $s (ref null any)) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $r))");
    b.push_in(1, "(then (return (call $str_to_float (local.get $r)))))");
    // An instance converts through its class's __float__ (CPython: the
    // result must be a float, else TypeError).
    b.push("(if (ref.test (ref $OBJECT) (local.get $r)) (then");
    b.push_in(
        1,
        format!(
            "(local.set $m (call $class_lookup_method (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $r))) {}))",
            str_lit("__float__")
        ),
    );
    b.push_in(1, "(if (ref.test (ref $METHOD) (local.get $m)) (then");
    b.push_in(
        2,
        "(local.set $x (call_ref $MFUNC (local.get $r) (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)) (struct.get $METHOD 0 (ref.cast (ref $METHOD) (local.get $m)))))",
    );
    b.push_in(
        2,
        "(if (ref.test (ref $FLOAT) (local.get $x)) (then (return (local.get $x))))",
    );
    b.push_in(2, "(call $raise_float_dunder (local.get $x))");
    b.push_in(2, "unreachable))))");
    b.push("(struct.new $FLOAT (call $unbox_f64 (local.get $r)))");
    fs.push(Func {
        signature: "(func $py_float (param $r (ref null any)) (result (ref null any))".into(),
        locals: vec![
            "(local $m (ref null any))".into(),
            "(local $x (ref null any))".into(),
        ],
        body: b,
    });

    fs
}

/// `round(x, n)` and every float format (`.2f`, `.3e`, `g`, `%`, `.3`)
/// work from the float's EXACT value (2.675 is 2.67499999999999982…, so
/// both `round(2.675, 2)` and `f"{2.675:.2f}"` give 2.67, as CPython does).
/// The guest has no exact decimal arithmetic, so the host does it
/// (`p2w:float.round_f64` / `.fmt_float`, both from `decimal.rs`); emitted
/// only when a program uses them, so hosts that never see either need not
/// define them.
fn decimal_helpers() -> Vec<Func> {
    let mut fs = Vec::new();
    // A finite float never rounds to an infinity; the host answers one when
    // the rounded value is too large for a float (CPython: OverflowError).
    let mut b = Body::new();
    b.push("(local.set $x (call $unbox_f64 (local.get $r)))");
    b.push("(local.set $y (call $round_f64 (local.get $x) (local.get $n)))");
    b.push("(if (i32.and (f64.eq (f64.sub (local.get $x) (local.get $x)) (f64.const 0)) (f64.ne (f64.sub (local.get $y) (local.get $y)) (f64.const 0)))");
    b.push_in(1, "(then (call $raise_round_overflow)))");
    b.push("(struct.new $FLOAT (local.get $y))");
    fs.push(Func {
        signature:
            "(func $py_round2 (param $r (ref null any)) (param $n i32) (result (ref null any))"
                .into(),
        locals: vec!["(local $x f64)".into(), "(local $y f64)".into()],
        body: b,
    });
    let mut b = Body::new();
    push_raise(&mut b, 0, &crate::messages::ROUND_OVERFLOW, |_, _, _| {});
    fs.push(Func {
        signature: "(func $raise_round_overflow".into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    // `kind` is the format type's character code (`decimal::format`).
    b.push(
        "(struct.new $JSSTR (ref.as_non_null (call $fmt_float (local.get $x) (local.get $kind) (local.get $prec))))",
    );
    fs.push(Func {
        signature:
            "(func $f64_fmt (param $x f64) (param $kind i32) (param $prec i32) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });
    fs
}

/// `//` dispatch: floats floor-divide as f64 (zero divisor traps); ints use
/// the `$i32_floordiv` helper.
fn py_floordiv_helper() -> Func {
    let mut b = Body::new();
    b.push("(if (result (ref null any)) (call $either_float (local.get $a) (local.get $b))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $fb (call $unbox_f64 (local.get $b)))");
    b.push_in(
        2,
        "(if (f64.eq (local.get $fb) (f64.const 0)) (then (call $raise_zero_div)))",
    );
    b.push_in(
        2,
        "(struct.new $FLOAT (f64.floor (f64.div (call $unbox_f64 (local.get $a)) (local.get $fb))))",
    );
    b.push_in(1, ")");
    b.push_in(
        1,
        "(else (call $box (call $i32_floordiv (call $unbox (local.get $a)) (call $unbox (local.get $b))))))",
    );
    Func {
        signature:
            "(func $py_floordiv (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec!["(local $fb f64)".into()],
        body: b,
    }
}

/// `%` dispatch: float modulo follows Python (`a - floor(a/b)*b`, sign of the
/// divisor; zero divisor traps); ints use the `$i32_floormod` helper.
fn py_mod_helper() -> Func {
    let mut b = Body::new();
    b.push("(if (result (ref null any)) (call $either_float (local.get $a) (local.get $b))");
    b.push_in(1, "(then");
    b.push_in(2, "(local.set $fa (call $unbox_f64 (local.get $a)))");
    b.push_in(2, "(local.set $fb (call $unbox_f64 (local.get $b)))");
    b.push_in(
        2,
        "(if (f64.eq (local.get $fb) (f64.const 0)) (then (call $raise_zero_div)))",
    );
    b.push_in(
        2,
        "(struct.new $FLOAT (f64.sub (local.get $fa) (f64.mul (f64.floor (f64.div (local.get $fa) (local.get $fb))) (local.get $fb))))",
    );
    b.push_in(1, ")");
    b.push_in(
        1,
        "(else (call $box (call $i32_floormod (call $unbox (local.get $a)) (call $unbox (local.get $b))))))",
    );
    Func {
        signature:
            "(func $py_mod (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
                .into(),
        locals: vec!["(local $fa f64)".into(), "(local $fb f64)".into()],
        body: b,
    }
}

/// The class runtime: method resolution up the inheritance chain, dynamic
/// method dispatch via `call_ref`, instance construction, and attribute
/// get/set (reusing `$DICT`). Always emitted (cheap; unused if no classes).
/// The method-table call path (docs/CLASS_LAYOUT.md, step 4).
///
/// `$mcallN(obj, method id, a1..aN)`: when `obj` is an object whose class has
/// a typed entry for that id taking N parameters, call it directly — one
/// table read, no name lookup, no argument list. Anything else (not an
/// object, no such method, a different parameter count) takes the existing
/// `$call_method` path, which raises the right error.
///
/// `$mname(id)`: the method's name, for that slow path. Built on first use,
/// so it needs no ordering against the class definitions.
///
/// `$new_object(class)`: a fresh instance with every slot unset, the
/// allocation half of `$instantiate`.
fn method_table_helpers(g: &Gen) -> Vec<Func> {
    let mut fs = Vec::new();

    let mut b = Body::new();
    b.push(
        "(struct.new $OBJECT (ref.cast (ref $CLASS) (local.get $class)) (array.new $ITEMS (ref.null any) (struct.get $CLASS 4 (local.get $class))) (array.new $FITEMS (f64.reinterpret_i64 (i64.const 0x7ff8dead00000000)) (struct.get $CLASS 5 (local.get $class))))",
    );
    fs.push(Func {
        signature: "(func $new_object (param $class (ref null $CLASS)) (result (ref null any))"
            .into(),
        locals: vec![],
        body: b,
    });

    let names: String = g
        .method_ids
        .keys()
        .map(|m| format!(" {}", str_lit(m)))
        .collect();
    let mut b = Body::new();
    b.push("(if (ref.is_null (global.get $mnames))");
    b.push_in(
        1,
        format!(
            "(then (global.set $mnames (array.new_fixed $ITEMS {}{names}))))",
            g.method_ids.len()
        ),
    );
    b.push("(array.get $ITEMS (global.get $mnames) (local.get $mid))");
    fs.push(Func {
        signature: "(func $mname (param $mid i32) (result (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    for n in 0..=g.max_method_arity() {
        let params: String = (1..=n)
            .map(|i| format!(" (param $a{i} (ref null any))"))
            .collect();
        let args: String = (1..=n).map(|i| format!(" (local.get $a{i})")).collect();
        let mut b = Body::new();
        b.push("(if (ref.test (ref $OBJECT) (local.get $o))");
        b.push_in(1, "(then");
        b.push_in(
            2,
            "(local.set $f (array.get $VT (struct.get $CLASS 6 (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $o)))) (local.get $mid)))",
        );
        b.push_in(2, format!("(if (ref.test (ref $MT{n}) (local.get $f))"));
        b.push_in(
            3,
            format!(
                "(then (return (call_ref $MT{n} (local.get $o){args} (ref.cast (ref $MT{n}) (local.get $f))))))))"
            ),
        );
        b.push(format!(
            "(call $call_method (local.get $o) (call $mname (local.get $mid)) (struct.new $LIST (i32.const {n}) (array.new_fixed $ITEMS {n}{args})))"
        ));
        fs.push(Func {
            signature: format!(
                "(func $mcall{n} (param $o (ref null any)) (param $mid i32){params} (result (ref null any))"
            ),
            locals: vec!["(local $f (ref null func))".into()],
            body: b,
        });
    }
    fs
}

fn class_helpers() -> Vec<Func> {
    let mut fs = Vec::new();

    // $class_lookup_method: walk class -> base, return the $METHOD (eqref) for
    // `name`, or null. (Base chain handles single inheritance.)
    let mut b = Body::new();
    b.push("(local.set $c (local.get $class))");
    b.push("(block $done");
    b.push_in(1, "(loop $walk");
    b.push_in(2, "(br_if $done (ref.is_null (local.get $c)))");
    b.push_in(
        2,
        "(local.set $methods (struct.get $CLASS 1 (local.get $c)))",
    );
    b.push_in(
        2,
        "(local.set $idx (call $dict_find (local.get $methods) (local.get $name)))",
    );
    b.push_in(2, "(if (i32.ge_s (local.get $idx) (i32.const 0))");
    b.push_in(
        3,
        "(then (return (array.get $ITEMS (struct.get $DICT 2 (local.get $methods)) (local.get $idx)))))",
    );
    b.push_in(2, "(local.set $c (struct.get $CLASS 2 (local.get $c)))");
    b.push_in(2, "(br $walk)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(ref.null eq)");
    fs.push(Func {
        signature:
            "(func $class_lookup_method (param $class (ref null $CLASS)) (param $name (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $c (ref null $CLASS))".into(),
            "(local $idx i32)".into(),
            "(local $methods (ref null $DICT))".into(),
        ],
        body: b,
    });

    // $dispatch_from: look up `name` starting at a given class (not the
    // object's own), prepend self, call via call_ref. This is how
    // `super().m(...)` dispatches — from the enclosing class's base. Missing
    // method -> AttributeError.
    let mut b = Body::new();
    b.push("(local.set $m (call $class_lookup_method (local.get $class) (local.get $name)))");
    b.push("(if (i32.eqz (ref.test (ref $METHOD) (local.get $m)))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push(
        "(call_ref $MFUNC (local.get $obj) (local.get $args) (struct.get $METHOD 0 (ref.cast (ref $METHOD) (local.get $m))))",
    );
    fs.push(Func {
        signature:
            "(func $dispatch_from (param $obj (ref null any)) (param $class (ref null $CLASS)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec!["(local $m (ref null any))".into()],
        body: b,
    });

    // $call_method: dynamic dispatch — resolve from the object's own class.
    // Missing method (non-object receiver included) -> AttributeError.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $OBJECT) (local.get $obj)))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push(
        "(call $dispatch_from (local.get $obj) (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $obj))) (local.get $name) (local.get $args))",
    );
    fs.push(Func {
        signature:
            "(func $call_method (param $obj (ref null any)) (param $name (ref null any)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $instantiate: Cls(args) -> new instance with empty attrs, then __init__
    // (if defined) with self prepended.
    let mut b = Body::new();
    b.push(
        "(local.set $obj (struct.new $OBJECT (ref.cast (ref $CLASS) (local.get $class)) (array.new $ITEMS (ref.null any) (struct.get $CLASS 4 (local.get $class))) (array.new $FITEMS (f64.reinterpret_i64 (i64.const 0x7ff8dead00000000)) (struct.get $CLASS 5 (local.get $class)))))",
    );
    b.push(format!(
        "(local.set $init (call $class_lookup_method (local.get $class) {}))",
        str_lit("__init__")
    ));
    b.push("(if (ref.test (ref $METHOD) (local.get $init))");
    b.push_in(
        1,
        "(then (drop (call_ref $MFUNC (local.get $obj) (local.get $args) (struct.get $METHOD 0 (ref.cast (ref $METHOD) (local.get $init))))))",
    );
    // No `__init__` anywhere in the chain: the class takes no arguments
    // (CPython: "TypeError: E() takes no arguments"). It used to ignore them.
    b.push_in(
        1,
        "(else (if (i32.ne (call $py_len (local.get $args)) (i32.const 0)) (then (call $raise_arity)))))",
    );
    b.push("(local.get $obj)");
    fs.push(Func {
        signature:
            "(func $instantiate (param $class (ref null $CLASS)) (param $args (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $obj (ref null any))".into(),
            "(local $init (ref null any))".into(),
        ],
        body: b,
    });

    // $obj_getattr: attribute read when the object's class isn't known at
    // compile time — the attribute's module-wide id finds its slot through the
    // class's slot map; an absent or unset slot falls back to the class chain
    // (class variables). A class entry that is a $METHOD would be a bound
    // method, which v1 can't yield as a value -> clean error.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $OBJECT) (local.get $obj)))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push("(local.set $idx (call $slot_of (local.get $obj) (local.get $aid)))");
    b.push("(if (i32.ge_s (local.get $idx) (i32.const 0))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $m (array.get $ITEMS (struct.get $OBJECT 1 (ref.cast (ref $OBJECT) (local.get $obj))) (local.get $idx)))",
    );
    b.push_in(
        2,
        "(if (i32.eqz (ref.is_null (local.get $m))) (then (return (local.get $m))))))",
    );
    // A float field read where a boxed value is wanted (the compiler reads
    // these raw; this keeps the generic entry complete).
    b.push("(if (i32.le_s (local.get $idx) (i32.const -2))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(local.set $x (array.get $FITEMS (struct.get $OBJECT 2 (ref.cast (ref $OBJECT) (local.get $obj))) (i32.sub (i32.const -2) (local.get $idx))))",
    );
    b.push_in(
        2,
        "(if (i64.ne (i64.reinterpret_f64 (local.get $x)) (i64.const 0x7ff8dead00000000)) (then (return (struct.new $FLOAT (local.get $x)))))))",
    );
    // Fall back to the class namespace (class variables shared by instances).
    b.push(
        "(local.set $m (call $class_lookup_method (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $obj))) (local.get $name)))",
    );
    b.push("(if (ref.is_null (local.get $m))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push("(if (ref.test (ref $METHOD) (local.get $m))");
    b.push_in(
        1,
        "(then (call $raise_method_value (local.get $obj) (local.get $name))))",
    );
    b.push("(local.get $m)");
    fs.push(Func {
        signature:
            "(func $obj_getattr (param $obj (ref null any)) (param $aid i32) (param $name (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![
            "(local $idx i32)".into(),
            "(local $m (ref null any))".into(),
            "(local $x f64)".into(),
        ],
        body: b,
    });

    // $print_whole: print one value, a container as finished text.
    let mut b = Body::new();
    b.push("(if (i32.or (i32.or (ref.test (ref $LIST) (local.get $r)) (ref.test (ref $TUPLE) (local.get $r))) (i32.or (ref.test (ref $SET) (local.get $r)) (ref.test (ref $DICT) (local.get $r))))");
    b.push_in(1, "(then (call $print_str (call $to_str (local.get $r))))");
    b.push_in(1, "(else (call $print_value (local.get $r))))");
    fs.push(Func {
        signature: "(func $print_whole (param $r (ref null any))".into(),
        locals: vec![],
        body: b,
    });

    // $object_display: print an instance via its string form ($object_to_str
    // builds it — __str__/__repr__ result or the `<Name object>` default).
    let mut b = Body::new();
    b.push("(call $print_str (call $object_to_str (local.get $obj) (local.get $prefer_str)))");
    fs.push(Func {
        signature: "(func $object_display (param $obj (ref null any)) (param $prefer_str i32)"
            .into(),
        locals: vec![],
        body: b,
    });

    // $obj_has: 1 if `obj` is an instance whose class chain defines `name`.
    // Non-objects answer 0 — so operator helpers can probe for a dunder
    // (`__add__`, `__eq__`, …) without first knowing the operand's type.
    let mut b = Body::new();
    b.push("(if (call $is_str (local.get $obj)) (then (return (i32.const 0))))");
    b.push("(if (i32.eqz (ref.test (ref $OBJECT) (local.get $obj)))");
    b.push_in(1, "(then (return (i32.const 0))))");
    b.push(
        "(ref.test (ref $METHOD) (call $class_lookup_method (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $obj))) (local.get $name)))",
    );
    fs.push(Func {
        signature:
            "(func $obj_has (param $obj (ref null any)) (param $name (ref null any)) (result i32)"
                .into(),
        locals: vec![],
        body: b,
    });

    // $obj_call1 / $obj_call0: dispatch a method on `obj`'s own class with one
    // / zero arguments (operator dunders). Callers gate with $obj_has, so the
    // method is known to exist.
    let mut b = Body::new();
    b.push(
        "(call $dispatch_from (local.get $obj) (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $obj))) (local.get $name) (struct.new $LIST (i32.const 1) (array.new_fixed $ITEMS 1 (local.get $arg))))",
    );
    fs.push(Func {
        signature:
            "(func $obj_call1 (param $obj (ref null any)) (param $arg (ref null any)) (param $name (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });
    let mut b = Body::new();
    b.push(
        "(call $dispatch_from (local.get $obj) (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $obj))) (local.get $name) (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)))",
    );
    fs.push(Func {
        signature:
            "(func $obj_call0 (param $obj (ref null any)) (param $name (ref null any)) (result (ref null any))"
                .into(),
        locals: vec![],
        body: b,
    });

    // $slot_of: the slot of attribute id `aid` in `obj`'s class, or -1
    // (`obj` must be an $OBJECT; a negative id has no slot anywhere).
    let mut b = Body::new();
    b.push("(if (i32.lt_s (local.get $aid) (i32.const 0)) (then (return (i32.const -1))))");
    b.push(
        "(array.get $SLOTMAP (struct.get $CLASS 3 (struct.get $OBJECT 0 (ref.cast (ref $OBJECT) (local.get $obj)))) (local.get $aid))",
    );
    fs.push(Func {
        signature: "(func $slot_of (param $obj (ref null any)) (param $aid i32) (result i32)"
            .into(),
        locals: vec![],
        body: b,
    });

    // $obj_getattr_f / $obj_setattr_f: a float field read or written raw when
    // the object's class isn't known at compile time. An object without the
    // field, or with it unset, is an AttributeError.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $OBJECT) (local.get $obj)))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push("(local.set $idx (call $slot_of (local.get $obj) (local.get $aid)))");
    b.push("(if (i32.gt_s (local.get $idx) (i32.const -2))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push(
        "(local.set $x (array.get $FITEMS (struct.get $OBJECT 2 (ref.cast (ref $OBJECT) (local.get $obj))) (i32.sub (i32.const -2) (local.get $idx))))",
    );
    b.push("(if (i64.eq (i64.reinterpret_f64 (local.get $x)) (i64.const 0x7ff8dead00000000))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push("(local.get $x)");
    fs.push(Func {
        signature:
            "(func $obj_getattr_f (param $obj (ref null any)) (param $aid i32) (param $name (ref null any)) (result f64)"
                .into(),
        locals: vec!["(local $idx i32)".into(), "(local $x f64)".into()],
        body: b,
    });
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $OBJECT) (local.get $obj)))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push("(local.set $idx (call $slot_of (local.get $obj) (local.get $aid)))");
    b.push("(if (i32.gt_s (local.get $idx) (i32.const -2))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push(
        "(array.set $FITEMS (struct.get $OBJECT 2 (ref.cast (ref $OBJECT) (local.get $obj))) (i32.sub (i32.const -2) (local.get $idx)) (local.get $x))",
    );
    fs.push(Func {
        signature:
            "(func $obj_setattr_f (param $obj (ref null any)) (param $aid i32) (param $name (ref null any)) (param $x f64)"
                .into(),
        locals: vec!["(local $idx i32)".into()],
        body: b,
    });

    // $obj_setattr: instance attribute write when the object's class isn't
    // known at compile time. A class without that attribute is CPython's
    // AttributeError for a class with __slots__: the compiler has already
    // refused every such assignment it could see.
    let mut b = Body::new();
    b.push("(if (i32.eqz (ref.test (ref $OBJECT) (local.get $obj)))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push("(local.set $idx (call $slot_of (local.get $obj) (local.get $aid)))");
    // A float field given a boxed number (the compiler passes these raw).
    b.push("(if (i32.le_s (local.get $idx) (i32.const -2))");
    b.push_in(1, "(then");
    b.push_in(
        2,
        "(array.set $FITEMS (struct.get $OBJECT 2 (ref.cast (ref $OBJECT) (local.get $obj))) (i32.sub (i32.const -2) (local.get $idx)) (call $unbox_f64 (local.get $val)))",
    );
    b.push_in(2, "(return)))");
    b.push("(if (i32.lt_s (local.get $idx) (i32.const 0))");
    b.push_in(
        1,
        "(then (call $raise_no_attr (local.get $obj) (local.get $name))))",
    );
    b.push(
        "(array.set $ITEMS (struct.get $OBJECT 1 (ref.cast (ref $OBJECT) (local.get $obj))) (local.get $idx) (local.get $val))",
    );
    fs.push(Func {
        signature:
            "(func $obj_setattr (param $obj (ref null any)) (param $aid i32) (param $name (ref null any)) (param $val (ref null any))"
                .into(),
        locals: vec!["(local $idx i32)".into()],
        body: b,
    });

    fs
}

/// `$read_line`: read bytes from the `env.read_char` host import until a
/// newline or EOF (-1), returning a string with the newline stripped (a stray
/// `\r` is dropped, so `\r\n` input works). EOF before any character is
/// CPython's EOFError. Emitted only when `input()` is used.
fn read_line_helper() -> Func {
    let mut b = Body::new();
    b.push("(local.set $cap (i32.const 16))");
    b.push("(local.set $buf (array.new_default $U16S (local.get $cap)))");
    b.push("(local.set $len (i32.const 0))");
    b.push("(block $done");
    b.push_in(1, "(loop $next");
    b.push_in(2, "(local.set $c (call $read_char))");
    b.push_in(2, "(br_if $done (i32.lt_s (local.get $c) (i32.const 0)))"); // EOF
    b.push_in(2, "(br_if $done (i32.eq (local.get $c) (i32.const 10)))"); // \n
    b.push_in(2, "(if (i32.ne (local.get $c) (i32.const 13))"); // skip \r
    b.push_in(3, "(then");
    // grow if needed (double capacity, copy)
    b.push_in(4, "(if (i32.ge_s (local.get $len) (local.get $cap))");
    b.push_in(5, "(then");
    b.push_in(
        6,
        "(local.set $cap (i32.mul (local.get $cap) (i32.const 2)))",
    );
    b.push_in(
        6,
        "(local.set $new (array.new_default $U16S (local.get $cap)))",
    );
    b.push_in(
        6,
        "(call $scopy (local.get $new) (i32.const 0) (local.get $buf) (i32.const 0) (local.get $len))",
    );
    b.push_in(6, "(local.set $buf (local.get $new))))");
    b.push_in(
        4,
        "(array.set $U16S (ref.cast (ref $U16S) (local.get $buf)) (local.get $len) (local.get $c))",
    );
    b.push_in(
        4,
        "(local.set $len (i32.add (local.get $len) (i32.const 1)))))",
    );
    b.push_in(2, "(br $next)");
    b.push_in(1, ")");
    b.push(")");
    b.push("(if (i32.and (i32.lt_s (local.get $c) (i32.const 0)) (i32.eqz (local.get $len))) (then (call $raise_input_end)))");
    // Trim to exactly $len.
    b.push("(local.set $out (array.new_default $U16S (local.get $len)))");
    b.push("(call $scopy (local.get $out) (i32.const 0) (local.get $buf) (i32.const 0) (local.get $len))");
    b.push("(call $finish (local.get $out))");
    Func {
        signature: "(func $read_line (result (ref null any))".into(),
        locals: vec![
            "(local $cap i32)".into(),
            "(local $len i32)".into(),
            "(local $c i32)".into(),
            "(local $buf (ref null any))".into(),
            "(local $new (ref null any))".into(),
            "(local $out (ref null any))".into(),
        ],
        body: b,
    }
}

/// `Some(k)` when `d` is 2**k for 1 <= k <= 30, the divisors whose floor
/// quotient is `x >> k` and whose remainder is `x & (d - 1)`. Shared with
/// the native backend so both pick the same divisors. Kani proves that
/// identity for every i32 and every such k (runtime
/// `proofs::power_of_two_divisor_is_shift_and_mask`).
pub(crate) fn pow2_shift(d: i64) -> Option<u32> {
    (2..=1 << 30)
        .contains(&d)
        .then_some(d)
        .filter(|d| d & (d - 1) == 0)
        .map(|d| d.trailing_zeros())
}

/// Python floor division: truncating `i32.div_s` adjusted by -1 when the
/// signs differ and the division isn't exact (`-7 // 2` is -4, not -3).
fn floordiv_helper() -> Func {
    let mut b = Body::new();
    b.push("(if (i32.eqz (local.get $b)) (then (call $raise_zero_div)))");
    // -2147483648 // -1 is 2147483648: outside the 32-bit range, so it is
    // the overflow error, not the engine's bare div_s trap.
    b.push("(if (i32.and (i32.eq (local.get $a) (i32.const -2147483648)) (i32.eq (local.get $b) (i32.const -1))) (then (call $raise_overflow)))");
    b.push("(local.set $q (i32.div_s (local.get $a) (local.get $b)))");
    b.push("(if (i32.and");
    b.push_in(
        2,
        "(i32.ne (i32.rem_s (local.get $a) (local.get $b)) (i32.const 0))",
    );
    b.push_in(
        2,
        "(i32.ne (i32.lt_s (local.get $a) (i32.const 0)) (i32.lt_s (local.get $b) (i32.const 0))))",
    );
    b.push_in(
        1,
        "(then (local.set $q (i32.sub (local.get $q) (i32.const 1)))))",
    );
    b.push("(local.get $q)");
    Func {
        signature: "(func $i32_floordiv (param $a i32) (param $b i32) (result i32)".into(),
        locals: vec!["(local $q i32)".into()],
        body: b,
    }
}

/// Python modulo: the result takes the sign of the divisor (`-7 % 2` is 1).
fn floormod_helper() -> Func {
    let mut b = Body::new();
    b.push("(if (i32.eqz (local.get $b)) (then (call $raise_zero_div)))");
    b.push("(local.set $r (i32.rem_s (local.get $a) (local.get $b)))");
    b.push("(if (i32.and");
    b.push_in(2, "(i32.ne (local.get $r) (i32.const 0))");
    b.push_in(
        2,
        "(i32.ne (i32.lt_s (local.get $r) (i32.const 0)) (i32.lt_s (local.get $b) (i32.const 0))))",
    );
    b.push_in(
        1,
        "(then (local.set $r (i32.add (local.get $r) (local.get $b)))))",
    );
    b.push("(local.get $r)");
    Func {
        signature: "(func $i32_floormod (param $a i32) (param $b i32) (result i32)".into(),
        locals: vec!["(local $r i32)".into()],
        body: b,
    }
}

/// Module-wide codegen state.
#[derive(Default)]
struct Gen {
    /// The program has a `try`: errors are thrown (`throws.rs`).
    uses_try: bool,
    /// Some clause uses the text of its error.
    uses_error_text: bool,
    /// Set when `round(x, n)` or a `.nf` format is used — gates
    /// `decimal_helpers()` and the `p2w:float.fmt_float`/`round_f64` imports.
    uses_decimal: bool,
    uses_floordiv: bool,
    /// Names bound by `from math import ...` — resolved statically, so a
    /// bare `sqrt(x)` routes to gen_math_call. A user `def` of the same
    /// name shadows the import (checked first at the call site).
    from_math: std::collections::HashSet<String>,
    /// Names bound by `from random import ...` — same contract as `from_math`.
    from_random: std::collections::HashSet<String>,
    uses_random: bool,
    /// Fractional-capable `**` or math.exp/log/log2/log10/pow anywhere:
    /// splice the vendored math WAT (src/math_wat.rs) into the module.
    uses_math: bool,
    uses_floormod: bool,
    /// Set when `input()` is used, so the `env.read_char` import and the
    /// `$read_line` helper are only emitted (and only required of the host)
    /// when a program actually reads input.
    uses_input: bool,
    /// Set when `seed()` is used, so the `env.seed` host import is only emitted
    /// (and only required of the host) when a program actually calls it.
    uses_seed: bool,
    /// Set when `read_temperature` is used.
    uses_temperature: bool,
    /// Host-module functions called, as (module, function) → one env import each.
    host_used: std::collections::BTreeSet<(&'static str, &'static str)>,
    /// Set when `report()` is used → emit the forward string-marshalling base
    /// (shared with DOM strings) plus the `env.report` host import.
    uses_report: bool,
    /// Set when `set_field`/`get_field` are used → forward marshalling (shared)
    /// plus the field-storage imports and the `$get_field` reverse helper.
    uses_fields: bool,
    /// Set when `open()` is used → the file-capability host imports
    /// (`file_open`/`file_readline`/`file_close`) and the `$FILE` wrapper
    /// helpers. Per-filename capability checks live host-side (same width as
    /// `get_field`), not in this flag — see `HOST_INTERFACE.md`.
    uses_files: bool,
    /// Set when `evidence(key, value)` is used → forward marshalling (shared)
    /// plus the `env.evidence` import (the ECD structured-observable channel).
    uses_evidence: bool,
    /// Set when `emit_html(html)` is used → forward marshalling (shared) plus the
    /// `env.emit_html` import (the rich-output / _repr_html_ channel).
    uses_emit_html: bool,
    /// Set when `show(x)` is used → the `$show` helper (renders `_repr_html_()`
    /// via emit_html if present, else prints text). Implies `uses_emit_html`.
    uses_show: bool,
    /// User functions: name -> total parameter count (collected before any
    /// body compiles).
    funcs: HashMap<String, usize>,
    /// Default-value expressions for the trailing parameters of each function
    /// (evaluated at the call site to fill omitted arguments).
    func_defaults: HashMap<String, Vec<Expr>>,
    /// Typed call convention (annotations, trusted like the native emitter):
    /// per-param reprs and the return repr of each user function. Boxed
    /// everywhere unless `: int`/`: float` (param never rebound in the body)
    /// or `-> int`/`-> float` (every terminating path returns a value).
    func_param_reprs: HashMap<String, Vec<Repr>>,
    func_ret_reprs: HashMap<String, Repr>,
    /// Module globals with raw scalar wasm representations. Typed ONLY when
    /// inference proves every top-level binding Int/Float AND the first
    /// binding is in the leading all-assignments prefix — so nothing can run
    /// (and read a zero) before the global holds a real value.
    global_reprs: HashMap<String, Repr>,
    /// Module variables a function may read before they are set, and those
    /// the top level may (`unset.rs`).
    early_globals: std::collections::HashSet<String>,
    top_maybe_unset: std::collections::HashSet<String>,
    /// Parameter names of each function, for binding keyword arguments.
    func_params: HashMap<String, Vec<String>>,
    /// User classes: name -> base class name (None if no base). Collected in
    /// pass 1 so `Cls(args)` construction is distinguished from a function call.
    classes: HashMap<String, Option<String>>,
    /// Per-class class-variable and method NAMES (pass 1), so `Counter.limit`
    /// resolves at compile time (classes aren't runtime values).
    class_var_names: HashMap<String, Vec<String>>,
    class_method_names: HashMap<String, Vec<String>>,
    /// Method tables (docs/CLASS_LAYOUT.md, step 4). Per class, each method it
    /// defines with its parameter count NOT counting self; and a module-wide
    /// id per method name, the index into every class's method table.
    method_arity: HashMap<String, HashMap<String, usize>>,
    /// Per class, per method: the defaults of its last parameters (plain
    /// values only; see `ast::Method::defaults`).
    method_defaults: HashMap<String, HashMap<String, Vec<Expr>>>,
    method_ids: std::collections::BTreeMap<String, i32>,
    /// Each class's attribute slots (`attrs::slot_layouts`), and a
    /// module-wide id per attribute name, used when an object's class isn't
    /// known at compile time.
    slot_layouts: std::collections::BTreeMap<String, Vec<String>>,
    attr_ids: std::collections::BTreeMap<String, i32>,
    /// Attribute names stored as raw floats in every object that has them
    /// (`attrs::float_fields`), and each class's float fields in layout
    /// order. `slot_layouts` holds only the value slots once these are set.
    float_attrs: std::collections::BTreeSet<String>,
    fslot_layouts: std::collections::BTreeMap<String, Vec<String>>,
    /// Top-level Python variables, in definition order — WASM globals named
    /// `$g_<name>` so function bodies can read them.
    globals: Vec<String>,
    /// Imported module names (only `math` is supported), so `math.sqrt(...)`
    /// and `math.pi` resolve to built-in operations.
    imported: std::collections::HashSet<String>,
    /// Set when the program uses the interactive-web builtins (`on_click`,
    /// `flash`, `beep`, …), so the `env` DOM/audio imports and the `__dispatch`
    /// export are only emitted — and only required of the host — when used. The
    /// same gating as `uses_input`. See `docs/INTERACTIVE_WEB.md`.
    uses_dom: bool,
    /// Set when the string-argument web builtins are used (`set_attr`,
    /// `set_text`, `play_sound`, `on`) — gates the char-by-char string
    /// marshalling protocol (`s_begin`/`s_byte`/`s_push`) + `$marshal_str` and
    /// the string-op imports. Layer 3 of `docs/INTERACTIVE_WEB.md`.
    uses_dom_str: bool,
    /// Set when `every(ms, handler)` is used — gates the `env.every` import (the
    /// animation/game loop). Layer 4 of `docs/INTERACTIVE_WEB.md`.
    uses_timer: bool,
}

/// `robot.speed(...)` when the module has no `speed`: the same Attribute error
/// and suggestion `math` gives.
fn host_missing(hm: &crate::hostmod::HostModule, name: &str, line: usize) -> CompileError {
    let known = hm.names();
    CompileError::at(line, format!("{} has no attribute '{name}'", hm.name))
        .with_kind(crate::error::ErrorKind::Attribute)
        .with_fact(Fact::missing_part(hm.name, name, &known))
}

impl Gen {
    /// Whether `e` is a bare reference to an imported module (not shadowed by a
    /// variable), e.g. the `math` in `math.sqrt(x)`.
    fn is_module_ref(&self, cx: &FuncCx, e: &Expr) -> bool {
        if let ExprKind::Name(m) = &e.kind {
            self.imported.contains(m) && !cx.vars.contains_key(m) && !self.is_global(m)
        } else {
            false
        }
    }

    fn ensure_global(&mut self, name: &str) {
        if !self.globals.iter().any(|g| g == name) {
            self.globals.push(name.to_string());
        }
    }

    /// `name` isn't defined: suggest the closest thing the student has.
    fn unknown_name(&self, cx: &FuncCx, name: &str, called: bool) -> Fact {
        let mut known: Vec<&str> = Vec::new();
        known.extend(self.funcs.keys().map(String::as_str));
        if called {
            for builtin in crate::builtins::names() {
                known.push(builtin);
            }
        } else {
            known.extend(self.globals.iter().map(String::as_str));
            known.extend(cx.vars.keys().map(String::as_str));
        }
        Fact::UnknownName {
            name: name.to_string(),
            suggestion: crate::parser::did_you_mean(name, &known).map(str::to_string),
            called,
        }
    }

    fn is_global(&self, name: &str) -> bool {
        self.globals.iter().any(|g| g == name)
    }

    /// Zero-argument user functions, sorted by name — the event-handler
    /// candidates. Their index in this list is their stable `__dispatch` id, so
    /// a bare reference `foo` (function-as-value) and `__dispatch` agree.
    fn handler_defs(&self) -> Vec<String> {
        let mut hs: Vec<String> = self
            .funcs
            .iter()
            .filter(|&(_, &arity)| arity == 0)
            .map(|(name, _)| name.clone())
            .collect();
        hs.sort();
        hs
    }

    /// The `__dispatch` id of a zero-arg function, or `None` if it isn't one.
    fn handler_id(&self, name: &str) -> Option<i32> {
        self.handler_defs()
            .iter()
            .position(|h| h == name)
            .map(|i| i as i32)
    }
}

/// Per-function codegen state.
#[derive(Default)]
struct FuncCx {
    /// True for _start: assignments target module globals, `return` is an
    /// error.
    is_top: bool,
    vars: Vars,
    /// `(name, wat_type)` — Python variables are boxed values; compiler
    /// bookkeeping (loop counters, bound snapshots) stays raw i32.
    locals: Vec<(String, String)>,
    label: usize,
    scratch: usize,
    /// Enclosing loops as `(break_label, continue_label)`, innermost last.
    /// In a `for`, continue targets the inner `$c` block so the counter
    /// increment still runs; in a `while`, it targets the loop head (re-test).
    loops: Vec<(String, String)>,
    /// The `try` bodies around this point that have a `finally`.
    finals: Vec<Final>,
    /// The locals holding the errors of the clauses around this point.
    errors: Vec<String>,
    /// Inside a method: the enclosing class name and the `self` parameter
    /// name, so `super().m(...)` can resolve from the class's base with the
    /// real `self`. `None` at top level and in plain functions.
    current_class: Option<String>,
    self_name: Option<String>,
    /// In a method that never rebinds `self` (see `Gen::self_slot`).
    self_fixed: bool,
    /// Typed-slot tier: locals proven Int/Float by the SHARED inference
    /// (src/repr.rs) live in raw i32/f64 wasm locals. Absent = boxed.
    reprs: HashMap<String, Repr>,
    /// The enclosing function's scalar return repr, when its `-> T`
    /// annotation types the wasm result. None = boxed (ref null any).
    ret_scalar: Option<Repr>,
    /// User functions' return reprs (a per-function copy of
    /// `Gen::func_ret_reprs`), so inference can type `x = f()` without
    /// borrowing `self` inside the emitters.
    rets: HashMap<String, Repr>,
    /// Typed module globals (a copy of `Gen::global_reprs`), consulted for
    /// names that are NOT locals (`vars` decides which is which).
    greprs: HashMap<String, Repr>,
    /// Names this function declares `global`: assigning one sets the module
    /// variable.
    globals: std::collections::HashSet<String>,
    /// Names this function may read before they have a value (`unset.rs`).
    /// They stay boxed, null until set, and each read checks.
    maybe_unset: std::collections::HashSet<String>,
}

/// A `try` body every way out of which goes through its `finally`.
struct Final {
    n: usize,
    /// How many loops there were around the `try`.
    loops: usize,
    /// The ways out used so far. The first is number 2: 0 is reaching the end
    /// of the body, 1 an error.
    ways: Vec<Way>,
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Break,
    Continue,
    Return,
}

/// The local that holds a `return` value while a `finally` runs.
const RETURNED: &str = ".returned";

impl FuncCx {
    /// Whether assigning `name` here sets a module global: everything at top
    /// level, and a declared `global` inside a function.
    fn writes_global(&self, name: &str) -> bool {
        self.is_top || self.globals.contains(name)
    }

    fn fresh(&mut self) -> usize {
        let n = self.label;
        self.label += 1;
        n
    }

    /// A fresh compiler-internal local (`.`-prefixed, so it can't collide
    /// with a Python variable name).
    fn scratch_local(&mut self, ty: &str) -> String {
        let name = format!(".t{}", self.scratch);
        self.scratch += 1;
        self.locals.push((name.clone(), ty.to_string()));
        name
    }

    fn ensure_local(&mut self, name: &str) {
        if !self.vars.contains_key(name) {
            self.vars.insert(name.to_string(), Ty::Value);
            // A comprehension variable is removed from `vars` (scoping) but its
            // local declaration stays, so guard against re-declaring it.
            if !self.locals.iter().any(|(n, _)| n == name) {
                self.locals.push((name.to_string(), VAL.to_string()));
            }
        }
    }
}

impl Gen {
    fn stmts(&mut self, cx: &mut FuncCx, stmts: &[Stmt], out: &mut Body) -> Result<()> {
        for s in stmts {
            self.stmt(cx, s, out)?;
        }
        Ok(())
    }

    fn stmt(&mut self, cx: &mut FuncCx, s: &Stmt, out: &mut Body) -> Result<()> {
        match &s.kind {
            StmtKind::Assign(name, expr)
            | StmtKind::AnnAssign {
                name, value: expr, ..
            } => {
                self.type_of(cx, expr)?; // surface literal-misuse errors
                let value = self.value_expr(cx, expr)?;
                if cx.writes_global(name) {
                    self.ensure_global(name);
                    if let Some(r) = cx.greprs.get(name.as_str()).copied() {
                        let store = match self.scalar_expr(cx, expr, r) {
                            Some(sc) => sc,
                            None => match r {
                                Repr::Int => format!("(call $unbox {value})"),
                                _ => format!("(call $unbox_f64 {value})"),
                            },
                        };
                        out.push(format!("(global.set $g_{name} {store})"));
                    } else {
                        out.push(format!("(global.set $g_{name} {value})"));
                    }
                } else if let Some(r) = cx.reprs.get(name.as_str()).copied() {
                    // Typed slot: store the raw scalar. The inference proved
                    // every binding of this name has repr `r`, so the direct
                    // emitter handles it — and when it declines (a shape it
                    // doesn't cover), unboxing the boxed value is still
                    // correct, just slower.
                    let store = match self.scalar_expr(cx, expr, r) {
                        Some(sc) => sc,
                        None => match r {
                            Repr::Int => format!("(call $unbox {value})"),
                            _ => format!("(call $unbox_f64 {value})"),
                        },
                    };
                    out.push(format!("(local.set ${name} {store})"));
                    return Ok(());
                } else {
                    // Function locals are pre-registered by gen_def.
                    out.push(format!("(local.set ${name} {value})"));
                }
                Ok(())
            }
            StmtKind::Expr(e) => match &e.kind {
                ExprKind::Call(name, args) if name == "print" => self.gen_print(cx, args, out),
                ExprKind::Call(..) | ExprKind::MethodCall(..) => {
                    // A bare call: evaluate for its effects, drop the result.
                    let v = self.value_expr(cx, e)?;
                    out.push(format!("(drop {v})"));
                    Ok(())
                }
                _ => Err(CompileError::at(
                    s.line,
                    "a bare value on its own line has no effect; did you mean print(...)?",
                )
                .with_kind(crate::error::ErrorKind::NotSupported)),
            },
            StmtKind::Def { .. } => Err(CompileError::at(
                s.line,
                "functions can only be defined at the top level (not inside \
                 another function, loop, or if)",
            )
            .with_kind(crate::error::ErrorKind::NotSupported)),
            StmtKind::ClassDef { .. } => Err(CompileError::at(
                s.line,
                "classes can only be defined at the top level (not inside \
                 another function, loop, or if)",
            )
            .with_kind(crate::error::ErrorKind::NotSupported)),
            StmtKind::SetAttr { obj, attr, value } => {
                self.type_of(cx, value)?;
                // Class-name base: write the class variable in the owning
                // class's dict (all instances see it).
                if let ExprKind::Name(cn) = &obj.kind
                    && self.classes.contains_key(cn)
                    && !self.globals.contains(cn)
                {
                    let mut owner = None;
                    let mut cur = Some(cn.clone());
                    let mut hops = 0;
                    while let Some(c) = cur {
                        hops += 1;
                        if hops > self.classes.len() + 1 {
                            break;
                        }
                        if self
                            .class_var_names
                            .get(&c)
                            .is_some_and(|vs| vs.contains(attr))
                        {
                            owner = Some(c);
                            break;
                        }
                        cur = self.classes.get(&c).cloned().flatten();
                    }
                    if owner.is_none() {
                        return Err(CompileError::at(
                            s.line,
                            format!(
                                "'{attr}' isn't a class variable of '{cn}' — declare it in the class body first"
                            ),
                        ).with_kind(crate::error::ErrorKind::Attribute));
                    }
                    // CPython sets the attribute on the class NAMED, even when
                    // a base defines it: `K.count = 7` gives K its own `count`
                    // and leaves the base's alone. Reads walk the chain at run
                    // time, nearest first.
                    let v = self.value_expr(cx, value)?;
                    out.push(format!(
                        "(call $dict_set (struct.get $CLASS 1 (global.get $g_class_{cn})) {} {v})",
                        str_lit(attr)
                    ));
                    return Ok(());
                }
                if self.float_attrs.contains(attr) {
                    // A float field: the raw f64 goes straight into the
                    // object, nothing boxed. Every write is a proven float
                    // (`infer_float_attrs`); a boxed one is unboxed. Value
                    // first, then the object, as below.
                    let raw = match self.scalar_expr(cx, value, Repr::Float) {
                        Some(r) => r,
                        None => format!("(call $unbox_f64 {})", self.value_expr(cx, value)?),
                    };
                    let tmp = cx.scratch_local("f64");
                    out.push(format!("(local.set ${tmp} {raw})"));
                    let o = self.value_expr(cx, obj)?;
                    out.push(match self.self_fslot(cx, obj, attr) {
                        Some(f) => format!(
                            "(array.set $FITEMS (struct.get $OBJECT 2 (ref.cast (ref $OBJECT) {o})) (i32.const {f}) (local.get ${tmp}))"
                        ),
                        None => format!(
                            "(call $obj_setattr_f {o} (i32.const {}) {} (local.get ${tmp}))",
                            self.attr_ids[attr],
                            str_lit(attr)
                        ),
                    });
                    return Ok(());
                }
                // CPython evaluates the value first, then the object:
                // `g.x = f()` where f rebinds g sets the new object's x.
                let v = self.value_expr(cx, value)?;
                let tmp = cx.scratch_local(VAL);
                out.push(format!("(local.set ${tmp} {v})"));
                let o = self.value_expr(cx, obj)?;
                out.push(self.set_attr_wat(cx, obj, &o, attr, &format!("(local.get ${tmp})")));
                Ok(())
            }
            // Imports are recorded in pass 1; nothing to emit here.
            StmtKind::Import(_) => Ok(()),
            StmtKind::UnpackAssign { targets, value } => {
                self.type_of(cx, value)?;
                let v = self.value_expr(cx, value)?;
                let tmp = cx.scratch_local(VAL);
                out.push(format!("(local.set ${tmp} {v})"));
                let n = targets.len();
                // Length must match exactly (Python's unpack semantics).
                out.push(format!(
                    "(if (i32.ne (call $py_len (local.get ${tmp})) (i32.const {n})) (then (call $raise_unpack)))"
                ));
                for (i, target) in targets.iter().enumerate() {
                    let elem = format!("(call $py_index (local.get ${tmp}) (i32.const {i}))");
                    self.assign_target(cx, target, &elem, out)?;
                }
                Ok(())
            }
            StmtKind::Return(value) => {
                if cx.is_top {
                    return Err(CompileError::at(
                        s.line,
                        "'return' can only be used inside a function",
                    ));
                }
                if let (Some(r), Some(e)) = (cx.ret_scalar, value.as_ref()) {
                    self.type_of(cx, e)?;
                    let raw = match self.scalar_expr(cx, e, r) {
                        Some(sc) => sc,
                        None => {
                            let boxed = self.value_expr(cx, e)?;
                            match r {
                                Repr::Int => format!("(call $unbox {boxed})"),
                                _ => format!("(call $unbox_f64 {boxed})"),
                            }
                        }
                    };
                    self.gen_return(cx, raw, out);
                    return Ok(());
                }
                let v = match value {
                    Some(e) => {
                        self.type_of(cx, e)?;
                        self.value_expr(cx, e)?
                    }
                    None => "(global.get $NONE)".to_string(),
                };
                self.gen_return(cx, v, out);
                Ok(())
            }
            StmtKind::Raise { class, message } => {
                let name = Expr {
                    kind: ExprKind::Str(class.clone()),
                    line: s.line,
                    span: (0, 0),
                    full_span: (0, 0),
                };
                self.type_of(cx, message)?;
                let n = self.value_expr(cx, &name)?;
                let m = self.value_expr(cx, message)?;
                let class = match crate::messages::class_number(class) {
                    Some(c) if self.uses_try => format!(" (i32.const {c})"),
                    _ => String::new(),
                };
                out.push(format!("(call $raise_user{class} {n} {m})"));
                out.push("unreachable");
                Ok(())
            }
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => self.gen_if(cx, cond, body, elifs, else_body, out),
            StmtKind::For {
                var,
                start,
                end,
                step,
                body,
                ..
            } => self.gen_for(cx, var, start, end, step, body, s.line, out),
            StmtKind::ForEach {
                var,
                iterable,
                body,
            } => self.gen_foreach(cx, var, iterable, body, out),
            StmtKind::SetIndex {
                target,
                index,
                value,
            } => {
                // CPython evaluates the value first, then the target and the
                // index: `xs[0] = f()` where f rebinds xs stores into the
                // new list.
                self.type_of(cx, value)?;
                let v = self.value_expr(cx, value)?;
                let tmp = cx.scratch_local(VAL);
                out.push(format!("(local.set ${tmp} {v})"));
                let t = self.value_expr(cx, target)?;
                let k = self.value_expr(cx, index)?;
                out.push(format!(
                    "(call $py_set_subscript {t} {k} (local.get ${tmp}))"
                ));
                Ok(())
            }
            StmtKind::Try {
                body,
                handlers,
                else_body,
            } => self.gen_try(cx, body, handlers, else_body, out),
            StmtKind::TryFinally { body, finally } => {
                self.gen_try_finally(cx, body, finally, s.line, out)
            }
            StmtKind::Reraise => {
                let e = cx.errors.last().cloned().unwrap_or_default();
                out.push(format!("(throw $error (ref.as_non_null (local.get ${e})))"));
                Ok(())
            }
            StmtKind::While { cond, body } => self.gen_while(cx, cond, body, out),
            StmtKind::Break => self.leave(cx, Way::Break, s.line, out),
            StmtKind::Continue => self.leave(cx, Way::Continue, s.line, out),
            // `pass` — a no-op: emit no instructions.
            StmtKind::Pass | StmtKind::Global(_) => Ok(()),
        }
    }

    fn gen_print(&mut self, cx: &mut FuncCx, args: &[Expr], out: &mut Body) -> Result<()> {
        // CPython evaluates every argument before it writes anything:
        // `print(xs, xs.pop())` shows the list after the pop. So with more
        // than one argument, each non-literal one is evaluated into a local
        // first, in order, and only then written.
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            self.type_of(cx, arg)?; // surface literal-misuse errors
            // A literal has no effects to order, so it needs no local.
            let literal = matches!(
                arg.kind,
                ExprKind::Str(_)
                    | ExprKind::Int(_)
                    | ExprKind::Float(_)
                    | ExprKind::Bool(_)
                    | ExprKind::NoneLit
            );
            if literal || args.len() == 1 {
                values.push(None);
            } else {
                let v = self.value_expr(cx, arg)?;
                let t = cx.scratch_local(VAL);
                out.push(format!("(local.set ${t} {v})"));
                values.push(Some(format!("(local.get ${t})")));
            }
        }
        for (idx, (arg, value)) in args.iter().zip(values).enumerate() {
            if idx > 0 {
                emit_char(out, b' ');
            }
            if let ExprKind::Str(s) = &arg.kind {
                // Literal fast path: the interned literal goes out in ONE
                // write_str call. (This used to emit write_char per BYTE,
                // which turned non-ASCII literals to mojibake once the hosts
                // started decoding UTF-16 code units.)
                out.push(format!("(call $write_str (call $unwrap {}))", str_lit(s)));
            } else {
                let v = match value {
                    Some(local) => local,
                    None => self.value_expr(cx, arg)?,
                };
                // With classes, a container's text can come from a `__repr__`
                // that prints or raises: make all of it first, as CPython does.
                let print = if self.classes.is_empty() {
                    "$print_value"
                } else {
                    "$print_whole"
                };
                out.push(format!("(call {print} {v})"));
            }
        }
        emit_char(out, b'\n');
        Ok(())
    }

    fn gen_if(
        &mut self,
        cx: &mut FuncCx,
        cond: &Expr,
        body: &[Stmt],
        elifs: &[(Expr, Vec<Stmt>)],
        else_body: &Option<Vec<Stmt>>,
        out: &mut Body,
    ) -> Result<()> {
        self.type_of(cx, cond)?; // any value is a condition (strings: non-empty)
        let c = self.cond_i32(cx, cond)?;
        let mut then_b = Body::new();
        self.stmts(cx, body, &mut then_b)?;
        let else_b = self.else_chain(cx, elifs, else_body)?;

        out.push(format!("(if {c}"));
        out.push_in(1, "(then");
        out.append(then_b, 2);
        out.push_in(1, ")");
        if let Some(e) = else_b {
            out.push_in(1, "(else");
            out.append(e, 2);
            out.push_in(1, ")");
        }
        out.push(")");
        Ok(())
    }

    /// The else-side of an if: an elif chain lowers to a nested if inside the
    /// else. Returns None when there is no else at all.
    fn else_chain(
        &mut self,
        cx: &mut FuncCx,
        elifs: &[(Expr, Vec<Stmt>)],
        else_body: &Option<Vec<Stmt>>,
    ) -> Result<Option<Body>> {
        if let Some(((cond, body), rest)) = elifs.split_first() {
            self.type_of(cx, cond)?;
            let c = self.cond_i32(cx, cond)?;
            let mut then_b = Body::new();
            self.stmts(cx, body, &mut then_b)?;
            let inner = self.else_chain(cx, rest, else_body)?;

            let mut b = Body::new();
            b.push(format!("(if {c}"));
            b.push_in(1, "(then");
            b.append(then_b, 2);
            b.push_in(1, ")");
            if let Some(e) = inner {
                b.push_in(1, "(else");
                b.append(e, 2);
                b.push_in(1, ")");
            }
            b.push(")");
            Ok(Some(b))
        } else if let Some(body) = else_body {
            let mut b = Body::new();
            self.stmts(cx, body, &mut b)?;
            Ok(Some(b))
        } else {
            Ok(None)
        }
    }

    /// `return v`: the value is worked out before any `finally` runs, and kept
    /// while they do.
    fn gen_return(&mut self, cx: &mut FuncCx, v: String, out: &mut Body) {
        if cx.finals.is_empty() {
            out.push(format!("(return {v})"));
            return;
        }
        if !cx.locals.iter().any(|(n, _)| n == RETURNED) {
            let ty = match cx.ret_scalar {
                Some(Repr::Int) => "i32",
                Some(Repr::Float) => "f64",
                _ => VAL,
            };
            cx.locals.push((RETURNED.to_string(), ty.to_string()));
        }
        out.push(format!("(local.set ${RETURNED} {v})"));
        // Through a `finally`, so it can't fail.
        let _ = self.leave(cx, Way::Return, 0, out);
    }

    /// Go where `way` goes. A `finally` on the way runs first, and then
    /// carries on from here.
    fn leave(&mut self, cx: &mut FuncCx, way: Way, line: usize, out: &mut Body) -> Result<()> {
        let loops = cx.loops.len();
        if let Some(f) = cx.finals.last_mut()
            && (way == Way::Return || f.loops == loops)
        {
            let k = f.ways.iter().position(|w| *w == way).unwrap_or_else(|| {
                f.ways.push(way);
                f.ways.len() - 1
            });
            let n = f.n;
            out.push(format!("(local.set $.next{n} (i32.const {}))", k + 2));
            out.push(format!("(br $finally{n})"));
            return Ok(());
        }
        let outside =
            |what| CompileError::at(line, format!("'{what}' can only be used inside a loop"));
        out.push(match (way, cx.loops.last()) {
            (Way::Return, _) => format!("(return (local.get ${RETURNED}))"),
            (Way::Break, Some((brk, _))) => format!("(br {brk})"),
            (Way::Continue, Some((_, cont))) => format!("(br {cont})"),
            (Way::Break, None) => return Err(outside("break")),
            (Way::Continue, None) => return Err(outside("continue")),
        });
        Ok(())
    }

    /// `(local.set $e (the error body raises))`, with `after` run instead if
    /// it raises none.
    fn gen_tried(
        &mut self,
        cx: &mut FuncCx,
        body: &[Stmt],
        n: usize,
        out: &mut Body,
        after: &str,
    ) -> Result<String> {
        let e = format!(".error{n}");
        cx.locals.push((e.clone(), "(ref null $ERROR)".to_string()));
        let mut b = Body::new();
        self.stmts(cx, body, &mut b)?;
        out.push(format!(
            "(local.set ${e} (block $caught{n} (result (ref $ERROR))"
        ));
        out.append(crate::throws::tried(b, "", n, 1), 0);
        out.push_in(1, format!("{after}))"));
        Ok(e)
    }

    fn gen_try(
        &mut self,
        cx: &mut FuncCx,
        body: &[Stmt],
        handlers: &[Handler],
        else_body: &[Stmt],
        out: &mut Body,
    ) -> Result<()> {
        let n = cx.fresh();
        out.push(format!("(block $tryend{n}"));
        out.push(format!("(block $tryelse{n}"));
        let e = self.gen_tried(cx, body, n, out, &format!("(br $tryelse{n})"))?;
        for h in handlers {
            let tests: Vec<String> = h
                .classes
                .iter()
                .filter_map(|c| crate::messages::class_number(c))
                .map(|c| crate::throws::is_class(&format!("(local.get ${e})"), c))
                .collect();
            let test = tests
                .into_iter()
                .reduce(|a, b| format!("(i32.or {a} {b})"))
                .unwrap_or_default();
            out.push(format!("(if {test}"));
            out.push_in(1, "(then");
            let mut b = Body::new();
            cx.errors.push(e.clone());
            let r = self.stmts(cx, &h.body, &mut b);
            cx.errors.pop();
            r?;
            out.append(b, 2);
            out.push_in(2, format!("(br $tryend{n})))"));
        }
        // No clause is for it: on outward.
        out.push(format!(
            "(throw $error (ref.as_non_null (local.get ${e}))))"
        ));
        let mut b = Body::new();
        self.stmts(cx, else_body, &mut b)?;
        out.append(b, 0);
        out.push(")");
        Ok(())
    }

    /// One copy of `finally`, which every way out of the body goes to, having
    /// first written down where it was going.
    fn gen_try_finally(
        &mut self,
        cx: &mut FuncCx,
        body: &[Stmt],
        finally: &[Stmt],
        line: usize,
        out: &mut Body,
    ) -> Result<()> {
        let n = cx.fresh();
        cx.locals.push((format!(".next{n}"), "i32".to_string()));
        cx.finals.push(Final {
            n,
            loops: cx.loops.len(),
            ways: Vec::new(),
        });
        out.push(format!("(block $finally{n}"));
        let e = self.gen_tried(
            cx,
            body,
            n,
            out,
            &format!("(local.set $.next{n} (i32.const 0)) (br $finally{n})"),
        );
        let ways = cx.finals.pop().map(|f| f.ways).unwrap_or_default();
        let e = e?;
        out.push(format!("(local.set $.next{n} (i32.const 1)))"));
        let mut b = Body::new();
        self.stmts(cx, finally, &mut b)?;
        out.append(b, 0);
        out.push(format!(
            "(if (i32.eq (local.get $.next{n}) (i32.const 1)) (then (throw $error (ref.as_non_null (local.get ${e})))))"
        ));
        for (k, way) in ways.into_iter().enumerate() {
            let mut b = Body::new();
            self.leave(cx, way, line, &mut b)?;
            out.push(format!(
                "(if (i32.eq (local.get $.next{n}) (i32.const {})) (then",
                k + 2
            ));
            out.append(b, 1);
            out.push("))");
        }
        Ok(())
    }

    fn gen_while(
        &mut self,
        cx: &mut FuncCx,
        cond: &Expr,
        body: &[Stmt],
        out: &mut Body,
    ) -> Result<()> {
        self.type_of(cx, cond)?;
        let c = self.cond_i32(cx, cond)?;
        let n = cx.fresh();

        cx.loops.push((format!("$b{n}"), format!("$l{n}")));
        let mut body_b = Body::new();
        let r = self.stmts(cx, body, &mut body_b);
        cx.loops.pop();
        r?;

        out.push(format!("(block $b{n}"));
        out.push_in(1, format!("(loop $l{n}"));
        out.push_in(2, format!("(br_if $b{n} (i32.eqz {c}))"));
        out.append(body_b, 2);
        out.push_in(2, format!("(br $l{n})"));
        out.push_in(1, ")");
        out.push(")");
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_for(
        &mut self,
        cx: &mut FuncCx,
        var: &str,
        start: &Expr,
        end: &Expr,
        step: &Expr,
        body: &[Stmt],
        line: usize,
        out: &mut Body,
    ) -> Result<()> {
        self.require_value(cx, start, "a range start")?;
        self.require_value(cx, end, "a range end")?;
        if [start, end, step].iter().any(|b| const_float(b).is_some()) {
            return Err(
                CompileError::at(line, "range() needs whole numbers, not decimals")
                    .with_kind(crate::error::ErrorKind::Type),
            );
        }

        // A runtime step would need a sign-aware termination check; until that
        // lands, only constant steps are accepted (so the direction is known).
        let step_v = match const_int(step) {
            Some(0) => {
                return Err(CompileError::at(line, "range() step can't be zero")
                    .with_kind(crate::error::ErrorKind::Value));
            }
            Some(v) => i32::try_from(v).map_err(|_| {
                CompileError::at(line, "range() step is too big")
                    .with_kind(crate::error::ErrorKind::NotSupported)
            })?,
            None => {
                return Err(CompileError::at(
                    line,
                    "the range() step must be a plain number for now",
                )
                .with_kind(crate::error::ErrorKind::NotSupported));
            }
        };
        let done_cmp = if step_v > 0 { "i32.ge_s" } else { "i32.le_s" };

        // Counter and bounds are compiler bookkeeping: raw i32, not boxed.
        let start_wat = self.i32_expr(cx, start)?;
        // Python evaluates range() bounds once, before the loop — snapshot a
        // non-constant end so the body mutating its variables can't change
        // the iteration count.
        let end_wat = self.i32_expr(cx, end)?;
        let end_operand = if const_int(end).is_some() {
            end_wat
        } else {
            let snap = cx.scratch_local("i32");
            out.push(format!("(local.set ${snap} {end_wat})"));
            format!("(local.get ${snap})")
        };

        // Iterate a hidden counter and assign it (boxed) to the loop variable
        // at the top of each pass, so reassigning the variable in the body
        // doesn't change the iteration count (matching Python). The variable
        // is a function-level local, visible after the loop.
        let n = cx.fresh();
        let ctr = format!(".f{n}");
        cx.locals.push((ctr.clone(), "i32".to_string()));
        let set_var = if cx.writes_global(var) {
            self.ensure_global(var);
            if matches!(cx.greprs.get(var), Some(Repr::Int)) {
                format!("(global.set $g_{var} (local.get ${ctr}))")
            } else {
                format!("(global.set $g_{var} (call $box (local.get ${ctr})))")
            }
        } else if matches!(cx.reprs.get(var), Some(Repr::Int)) {
            // Typed slot: the counter IS the value — no box per iteration.
            format!("(local.set ${var} (local.get ${ctr}))")
        } else {
            format!("(local.set ${var} (call $box (local.get ${ctr})))")
        };

        cx.loops.push((format!("$b{n}"), format!("$c{n}")));
        let mut body_b = Body::new();
        let r = self.stmts(cx, body, &mut body_b);
        cx.loops.pop();
        r?;

        out.push(format!("(local.set ${ctr} {start_wat})"));
        out.push(format!("(block $b{n}"));
        out.push_in(1, format!("(loop $l{n}"));
        out.push_in(
            2,
            format!("(br_if $b{n} ({done_cmp} (local.get ${ctr}) {end_operand}))"),
        );
        out.push_in(2, set_var);
        out.push_in(2, format!("(block $c{n}"));
        out.append(body_b, 3);
        out.push_in(2, ")");
        out.push_in(
            2,
            format!("(local.set ${ctr} (i32.add (local.get ${ctr}) (i32.const {step_v})))"),
        );
        out.push_in(2, format!("(br $l{n})"));
        out.push_in(1, ")");
        out.push(")");
        Ok(())
    }

    /// The names a function may read before they have a value: its own
    /// locals, and module variables it could be called too early for.
    fn maybe_unset(&self, params: &[String], body: &[Stmt]) -> std::collections::HashSet<String> {
        let mut reads = std::collections::HashSet::new();
        crate::unset::maybe_unset_reads(body, &mut params.iter().cloned().collect(), &mut reads);
        let locals = crate::hoist::function_locals(params, body);
        reads.retain(|n| locals.contains(n) || self.early_globals.contains(n));
        reads
    }

    /// Compile one `def` into its own WASM function. Python scoping rule:
    /// names assigned anywhere in the body (plus parameters) are locals;
    /// everything else resolves to module globals.
    fn gen_def(&mut self, name: &str, params: &[String], body: &[Stmt]) -> Result<Func> {
        let mut cx = FuncCx {
            rets: self.func_ret_reprs.clone(),
            greprs: self.global_reprs.clone(),
            ..Default::default()
        };
        let preprs = self
            .func_param_reprs
            .get(name)
            .cloned()
            .unwrap_or_else(|| vec![Repr::Boxed; params.len()]);
        cx.ret_scalar = match self.func_ret_reprs.get(name) {
            Some(r @ (Repr::Int | Repr::Float)) => Some(*r),
            _ => None,
        };
        for p in params {
            cx.vars.insert(p.clone(), Ty::Value);
        }
        let assigned = function_assigned(body);
        cx.globals = crate::hoist::declared_globals(body).into_iter().collect();
        // Typed-slot tier (phase 1): the shared inference proves which locals
        // are Int/Float on every binding. Params stay boxed (they arrive as
        // (ref null any)), so they are `fixed` at Boxed — reads of them resolve
        // to "unknown" and demote whatever they flow into, exactly like the
        // native emitter's unannotated-param case.
        let mut fixed = HashMap::new();
        for (p, r) in params.iter().zip(&preprs) {
            fixed.insert(p.clone(), *r);
        }
        let rets = cx.rets.clone();
        let mut reprs = infer_slot_reprs(body, &fixed, &rets);
        // Phase-1 exclusions, all conservative: loop variables (gen_for /
        // gen_foreach still bind boxed) and any name a comprehension binds
        // (comp_for reuses the local for boxed elements).
        let mut demoted = std::collections::HashSet::new();
        collect_loop_and_comp_vars(body, &mut demoted);
        // A boxed local starts null, so use-before-assign is a loud NameError
        // at runtime; a raw i32/f64 slot would silently read 0. Keep the slot
        // ONLY when every read is preceded by a straight-line assignment —
        // assignments inside a branch or loop don't count for code after it.
        cx.maybe_unset = self.maybe_unset(params, body);
        demoted.extend(cx.maybe_unset.iter().cloned());
        for n in &demoted {
            reprs.remove(n);
        }
        // Typed params read like typed locals (raw get; boxed contexts box).
        for (p, r) in params.iter().zip(&preprs) {
            if matches!(r, Repr::Int | Repr::Float) {
                reprs.insert(p.clone(), *r);
            }
        }
        reprs.retain(|n, _| !cx.globals.contains(n));
        cx.reprs = reprs;
        let mut local_names: Vec<&String> = assigned.iter().collect();
        local_names.sort(); // deterministic output
        for a in local_names {
            if !cx.vars.contains_key(a) {
                match cx.reprs.get(a.as_str()) {
                    Some(Repr::Int) => {
                        cx.vars.insert(a.to_string(), Ty::Value);
                        cx.locals.push((a.to_string(), "i32".to_string()));
                    }
                    Some(Repr::Float) => {
                        cx.vars.insert(a.to_string(), Ty::Value);
                        cx.locals.push((a.to_string(), "f64".to_string()));
                    }
                    _ => cx.ensure_local(a),
                }
            }
        }

        let mut b = Body::new();
        self.stmts(&mut cx, body, &mut b)?;
        match cx.ret_scalar {
            // Every terminating path is `return <expr>` (pass 1 checked), so
            // the tail is unreachable; say so instead of pushing a boxed None
            // into a scalar result.
            Some(_) => b.push("(unreachable)"),
            // Falling off the end returns None, like Python.
            None => b.push("(global.get $NONE)"),
        }

        let param_decls: String = params
            .iter()
            .zip(&preprs)
            .map(|(p, r)| match r {
                Repr::Int => format!(" (param ${p} i32)"),
                Repr::Float => format!(" (param ${p} f64)"),
                _ => format!(" (param ${p} (ref null any))"),
            })
            .collect();
        let result_ty = match cx.ret_scalar {
            Some(Repr::Int) => "i32",
            Some(Repr::Float) => "f64",
            _ => "(ref null any)",
        };
        Ok(Func {
            signature: format!("(func $f_{name}{param_decls} (result {result_ty})"),
            locals: cx
                .locals
                .iter()
                .map(|(n, ty)| format!("(local ${n} {ty})"))
                .collect(),
            body: b,
        })
    }

    /// The slot of `self.<attr>` in a method whose `self` is never rebound,
    /// when the class has that attribute: `self` is then an instance of the
    /// method's class or a subclass, and subclasses keep the base's slots at
    /// the same indices. A read must still treat an unset slot as "look
    /// further" (class variables, possibly a subclass's).
    fn self_slot(&self, cx: &FuncCx, obj: &Expr, attr: &str) -> Option<usize> {
        if !cx.self_fixed {
            return None;
        }
        let ExprKind::Name(n) = &obj.kind else {
            return None;
        };
        if Some(n) != cx.self_name.as_ref() {
            return None;
        }
        let class = cx.current_class.as_deref()?;
        self.slot_layouts.get(class)?.iter().position(|s| s == attr)
    }

    /// The float-field index of `self.<attr>`, under `self_slot`'s conditions.
    fn self_fslot(&self, cx: &FuncCx, obj: &Expr, attr: &str) -> Option<usize> {
        if !cx.self_fixed {
            return None;
        }
        let ExprKind::Name(n) = &obj.kind else {
            return None;
        };
        if Some(n) != cx.self_name.as_ref() {
            return None;
        }
        let class = cx.current_class.as_deref()?;
        self.fslot_layouts
            .get(class)?
            .iter()
            .position(|s| s == attr)
    }

    /// `obj.attr = value` as WAT: a direct slot store for `self.x` in a
    /// method, otherwise through the attribute's module-wide id.
    fn set_attr_wat(&self, cx: &FuncCx, obj: &Expr, o: &str, attr: &str, v: &str) -> String {
        if let Some(k) = self.self_slot(cx, obj, attr) {
            return format!(
                "(array.set $ITEMS (struct.get $OBJECT 1 (ref.cast (ref $OBJECT) {o})) (i32.const {k}) {v})"
            );
        }
        let aid = self.attr_ids.get(attr).copied().unwrap_or(-1);
        format!(
            "(call $obj_setattr {o} (i32.const {aid}) {} {v})",
            str_lit(attr)
        )
    }

    /// `math.<fn>(args)`. sqrt/fabs return a float; floor/ceil/trunc return an
    /// int (Python's behavior). sqrt/fabs/floor/ceil/trunc are single WASM
    /// instructions; exp/log/log2/log10/pow call the vendored math WAT
    /// (src/math_wat.rs), spliced in only when one of them is used.
    /// `random.<fn>(args)` — every arm draws from the guest-side xorshift
    /// state, so sequences are reproducible from the host seed alone.
    /// `robot.set_motor(l, r)` and the like: a call into the host. Arguments
    /// unbox to the table's types and the result boxes back, so the host
    /// sees plain numbers and never a WASM-GC reference.
    fn gen_host_call(
        &mut self,
        cx: &mut FuncCx,
        hm: &'static crate::hostmod::HostModule,
        method: &str,
        args: &[Expr],
        line: usize,
    ) -> Result<String> {
        use crate::hostmod::HostTy;
        let Some(hf) = hm.func(method) else {
            return Err(host_missing(hm, method, line));
        };
        if args.len() != hf.params.len() {
            return Err(CompileError::at(
                line,
                format!(
                    "{}.{}() takes {} argument(s), got {}",
                    hm.name,
                    hf.name,
                    hf.params.len(),
                    args.len()
                ),
            )
            .with_kind(crate::error::ErrorKind::Type));
        }
        let mut lowered = String::new();
        for (a, (_, ty)) in args.iter().zip(hf.params) {
            if *ty == HostTy::Handler {
                // The handler's `__dispatch` id, as `every` hands over: the
                // host calls `__dispatch(id)` when the event happens.
                let ExprKind::Name(h) = &a.kind else {
                    return Err(CompileError::at_expr(
                        a,
                        crate::hostmod::handler_error(hm.name, hf.name, None),
                    )
                    .with_kind(crate::error::ErrorKind::Type));
                };
                let Some(id) = self.handler_id(h) else {
                    return Err(CompileError::at_expr(
                        a,
                        crate::hostmod::handler_error(hm.name, hf.name, Some(h)),
                    )
                    .with_kind(crate::error::ErrorKind::Type));
                };
                lowered.push_str(&format!(" (i32.const {id})"));
                continue;
            }
            let v = self.value_expr(cx, a)?;
            lowered.push_str(&match ty {
                HostTy::Float => format!(" (call $unbox_f64 {v})"),
                HostTy::Bool => format!(" (call $truthy {v})"),
                HostTy::Int | HostTy::None | HostTy::Handler => format!(" (call $unbox {v})"),
            });
        }
        self.host_used.insert((hm.name, hf.name));
        let call = format!("(call ${}{lowered})", hf.import_name(hm.name));
        Ok(match hf.ret {
            HostTy::Int => format!("(call $box {call})"),
            HostTy::Bool => format!("(call $bool {call})"),
            HostTy::Float => format!("(struct.new $FLOAT {call})"),
            HostTy::None => format!("(block (result (ref null any)) {call} (global.get $NONE))"),
            HostTy::Handler => unreachable!("a handler is a parameter, never a result"),
        })
    }

    fn gen_random_call(
        &mut self,
        cx: &mut FuncCx,
        method: &str,
        args: &[Expr],
        line: usize,
    ) -> Result<String> {
        let arity = |want: usize| -> Result<()> {
            if args.len() != want {
                return Err(CompileError::at(
                    line,
                    format!(
                        "random.{method}() takes {want} argument{}",
                        if want == 1 { "" } else { "s" }
                    ),
                )
                .with_kind(crate::error::ErrorKind::Type));
            }
            Ok(())
        };
        match method {
            "random" => {
                arity(0)?;
                Ok("(call $rnd_float)".into())
            }
            "randint" => {
                arity(2)?;
                let a = self.value_expr(cx, &args[0])?;
                let b = self.value_expr(cx, &args[1])?;
                Ok(format!(
                    "(call $rnd_int (call $unbox {a}) (call $unbox {b}))"
                ))
            }
            "choice" => {
                arity(1)?;
                let xs = self.value_expr(cx, &args[0])?;
                Ok(format!("(call $rnd_choice {xs})"))
            }
            "shuffle" => {
                arity(1)?;
                let xs = self.value_expr(cx, &args[0])?;
                let tmp = cx.scratch_local(VAL);
                Ok(format!(
                    "(block (result (ref null any)) (local.set ${tmp} {xs}) (call $rnd_shuffle (local.get ${tmp})) (global.get $NONE))"
                ))
            }
            "seed" => {
                arity(1)?;
                let n = self.value_expr(cx, &args[0])?;
                Ok(format!(
                    "(block (result (ref null any)) (call $rnd_init (call $unbox {n})) (global.get $NONE))"
                ))
            }
            _ => Err(
                CompileError::at(line, format!("random has no function '{method}'"))
                    .with_kind(crate::error::ErrorKind::Attribute)
                    .with_fact(Fact::missing_part("random", method, RANDOM_FNS)),
            ),
        }
    }

    fn gen_math_call(
        &mut self,
        cx: &mut FuncCx,
        method: &str,
        args: &[Expr],
        line: usize,
    ) -> Result<String> {
        // math.pow(x, y): always float, CPython's contract — unlike `**`,
        // which keeps int for int operands. Two args, so it precedes the
        // one-argument gate.
        if matches!(method, "pow" | "atan2" | "hypot") {
            if args.len() != 2 {
                return Err(
                    CompileError::at(line, format!("math.{method}() takes two arguments"))
                        .with_kind(crate::error::ErrorKind::Type),
                );
            }
            self.uses_math = true;
            let a0 = self.value_expr(cx, &args[0])?;
            let a1 = self.value_expr(cx, &args[1])?;
            if method == "pow" {
                let (x, y) = (cx.scratch_local("f64"), cx.scratch_local("f64"));
                return Ok(format!(
                    "(struct.new $FLOAT (call $pow_ck (local.tee ${x} (call $unbox_f64 {a0})) (local.tee ${y} (call $unbox_f64 {a1})) (call $mw_m_pow (local.get ${x}) (local.get ${y})) (i32.const 0)))"
                ));
            }
            // CPython gives infinity, not an error, for a hypot too large.
            return Ok(format!(
                "(struct.new $FLOAT (call $mw_m_{method} (call $unbox_f64 {a0}) (call $unbox_f64 {a1})))"
            ));
        }
        if args.len() != 1 {
            return Err(
                CompileError::at(line, format!("math.{method}() takes one argument"))
                    .with_kind(crate::error::ErrorKind::Type),
            );
        }
        let x = self.value_expr(cx, &args[0])?;
        let float = |op: &str| format!("(struct.new $FLOAT ({op} (call $unbox_f64 {x})))");
        let to_int = |op: &str| format!("(call $box (call $f_to_i ({op} (call $unbox_f64 {x}))))");
        match method {
            // Checked: an input they have no answer for is an error.
            "sqrt" | "exp" | "log" | "log2" | "log10" | "sin" | "cos" | "tan" | "asin" | "acos" => {
                let op = if method == "sqrt" {
                    "f64.sqrt".to_string()
                } else {
                    self.uses_math = true;
                    format!("call $mw_m_{method}")
                };
                let pole = i32::from(method.starts_with("log"));
                let t = cx.scratch_local("f64");
                Ok(format!(
                    "(struct.new $FLOAT (call $math_ck (local.tee ${t} (call $unbox_f64 {x})) ({op} (local.get ${t})) (i32.const {pole})))"
                ))
            }
            "atan" | "tanh" => {
                self.uses_math = true;
                Ok(float(&format!("call $mw_m_{method}")))
            }
            // CPython's own definitions: one multiply by pi/180 or 180/pi.
            "radians" => Ok(float(&format!("f64.mul (f64.const {:?})", RAD_PER_DEG))),
            "degrees" => Ok(float(&format!("f64.mul (f64.const {:?})", DEG_PER_RAD))),
            "fabs" => Ok(float("f64.abs")),
            // isfinite / isinf / isnan answer a bool, not a float.
            "isfinite" | "isinf" | "isnan" => {
                let t = cx.scratch_local("f64");
                let v = format!("(local.tee ${t} (call $unbox_f64 {x}))");
                let test = match method {
                    "isfinite" => format!("(f64.eq (f64.sub {v} (local.get ${t})) (f64.const 0))"),
                    "isinf" => format!("(f64.eq (f64.abs {v}) (f64.const inf))"),
                    _ => format!("(f64.ne {v} (local.get ${t}))"),
                };
                Ok(format!("(call $bool {test})"))
            }
            "floor" => Ok(to_int("f64.floor")),
            "ceil" => Ok(to_int("f64.ceil")),
            "trunc" => Ok(to_int("f64.trunc")),
            _ => Err(
                CompileError::at(line, format!("math has no function '{method}'"))
                    .with_kind(crate::error::ErrorKind::Attribute)
                    .with_fact(Fact::missing_part("math", method, MATH_FNS)),
            ),
        }
    }

    /// Format a value (given as WAT) by a format spec string — the shared core
    /// of `format(x, spec)` and an f-string/`str.format()` field.
    fn format_value_wat(
        &mut self,
        cx: &mut FuncCx,
        v: &str,
        spec: &str,
        line: usize,
    ) -> Result<String> {
        let (float_kind, prec, width, fill, align) =
            parse_format_spec(spec).map_err(|m| CompileError::at(line, m))?;
        if float_kind != 0 {
            self.uses_decimal = true;
            let base = format!(
                "(call $f64_fmt (call $unbox_f64 {v}) (i32.const {float_kind}) (i32.const {prec}))"
            );
            if width == 0 {
                return Ok(base);
            }
            return Ok(format!(
                "(call $str_pad {base} (i32.const {width}) (i32.const {fill}) (i32.const {align}))"
            ));
        }
        if width == 0 {
            return Ok(format!("(call $to_str {v})"));
        }
        if align == 3 {
            // Auto-align: numbers right, everything else left — at runtime.
            let t = cx.scratch_local(VAL);
            let base = format!("(call $to_str (local.tee ${t} {v}))");
            let numeric = format!(
                "(i32.or (i32.or (ref.test (ref i31) (local.get ${t})) (ref.test (ref $INT) (local.get ${t}))) (i32.or (ref.test (ref $BOOL) (local.get ${t})) (ref.test (ref $FLOAT) (local.get ${t}))))"
            );
            return Ok(format!(
                "(call $str_pad {base} (i32.const {width}) (i32.const {fill}) (if (result i32) {numeric} (then (i32.const 1)) (else (i32.const 0))))"
            ));
        }
        let base = format!("(call $to_str {v})");
        Ok(format!(
            "(call $str_pad {base} (i32.const {width}) (i32.const {fill}) (i32.const {align}))"
        ))
    }

    /// `"template".format(args)` — the template must be a string literal. Fields
    /// are `{}` (auto-numbered), `{n}` (indexed), each with an optional `:spec`;
    /// `{{`/`}}` are literal braces. Builds a `$py_add` concatenation.
    fn gen_str_format(
        &mut self,
        cx: &mut FuncCx,
        tmpl: &str,
        args: &[Expr],
        line: usize,
    ) -> Result<String> {
        let cs: Vec<char> = tmpl.chars().collect();
        let mut pieces: Vec<String> = Vec::new();
        let mut lit = String::new();
        let mut auto = 0usize;
        let mut i = 0;
        while i < cs.len() {
            match cs[i] {
                '{' if cs.get(i + 1) == Some(&'{') => {
                    lit.push('{');
                    i += 2;
                }
                '}' if cs.get(i + 1) == Some(&'}') => {
                    lit.push('}');
                    i += 2;
                }
                '{' => {
                    if !lit.is_empty() {
                        pieces.push(str_lit(&std::mem::take(&mut lit)));
                    }
                    let mut j = i + 1;
                    while j < cs.len() && cs[j] != '}' {
                        j += 1;
                    }
                    if j >= cs.len() {
                        return Err(CompileError::at(line, "missing '}' in format string")
                            .with_kind(crate::error::ErrorKind::Value));
                    }
                    let field: String = cs[i + 1..j].iter().collect();
                    let (name, spec) = match field.split_once(':') {
                        Some((n, s)) => (n, s),
                        None => (field.as_str(), ""),
                    };
                    let idx = if name.is_empty() {
                        let a = auto;
                        auto += 1;
                        a
                    } else {
                        name.parse::<usize>().map_err(|_| {
                            CompileError::at(
                                line,
                                "named format fields aren't supported; use {} or {0}",
                            )
                            .with_kind(crate::error::ErrorKind::NotSupported)
                        })?
                    };
                    let arg = args.get(idx).ok_or_else(|| {
                        CompileError::at(line, "not enough arguments for format string")
                            .with_kind(crate::error::ErrorKind::Index)
                    })?;
                    let v = self.value_expr(cx, arg)?;
                    pieces.push(self.format_value_wat(cx, &v, spec, line)?);
                    i = j + 1;
                }
                '}' => {
                    return Err(CompileError::at(line, "single '}' in format string")
                        .with_kind(crate::error::ErrorKind::Value));
                }
                c => {
                    lit.push(c);
                    i += 1;
                }
            }
        }
        if !lit.is_empty() {
            pieces.push(str_lit(&lit));
        }
        Ok(pieces
            .into_iter()
            .reduce(|acc, p| format!("(call $py_add {acc} {p})"))
            .unwrap_or_else(|| str_lit("")))
    }

    /// Build an `$LIST` from argument expressions (the method-call args
    /// container; same shape as a list literal).
    /// A built-in method's arguments, each evaluated once: every argument as
    /// its own expression, and the list of them that the helper hands on
    /// when the receiver turns out to be an instance with a method of that
    /// name. The list is built first, into a scratch local; the arguments
    /// are read back out of it. (The first argument's expression is the one
    /// that builds the list, so it must come before the others and before
    /// the list where they are used: every helper takes them in that order.)
    fn args_once(&mut self, cx: &mut FuncCx, args: &[Expr]) -> Result<(Vec<String>, String)> {
        let list = self.list_of(cx, args)?;
        if args.is_empty() {
            return Ok((Vec::new(), list));
        }
        let tmp = cx.scratch_local("(ref null $LIST)");
        let item = |from: String, i: usize| {
            format!("(array.get $ITEMS (struct.get $LIST 1 {from}) (i32.const {i}))")
        };
        let once = (0..args.len())
            .map(|i| match i {
                0 => item(format!("(local.tee ${tmp} {list})"), 0),
                _ => item(format!("(local.get ${tmp})"), i),
            })
            .collect();
        Ok((once, format!("(local.get ${tmp})")))
    }

    fn list_of(&mut self, cx: &mut FuncCx, args: &[Expr]) -> Result<String> {
        let mut items = String::new();
        for a in args {
            items.push(' ');
            items.push_str(&self.value_expr(cx, a)?);
        }
        let n = args.len();
        Ok(format!(
            "(struct.new $LIST (i32.const {n}) (array.new_fixed $ITEMS {n}{items}))"
        ))
    }

    /// Compile one method into a uniform-signature `$MFUNC` function. The
    /// instance comes in as the first WASM param (named after the Python
    /// `self`-parameter); the remaining declared params are unpacked from the
    /// `$.args` list in the prologue. Dispatched via `call_ref`.
    fn gen_method(
        &mut self,
        class: &str,
        m: &crate::ast::Method,
        line: usize,
    ) -> Result<(Func, Func)> {
        if m.params.is_empty() {
            return Err(CompileError::at(
                line,
                format!("method '{}' needs at least a 'self' parameter", m.name),
            )
            .with_kind(crate::error::ErrorKind::NotSupported));
        }
        let self_name = &m.params[0];
        let rest = &m.params[1..];

        let mut cx = FuncCx {
            current_class: Some(class.to_string()),
            self_name: Some(self_name.clone()),
            self_fixed: !crate::attrs::rebinds(&m.body, self_name),
            // Float fields are recorded here, so `self.x` reads type as raw
            // floats in methods as they do in functions.
            rets: self.func_ret_reprs.clone(),
            ..Default::default()
        };
        for p in &m.params {
            cx.vars.insert(p.clone(), Ty::Value);
        }
        let assigned = function_assigned(&m.body);
        cx.maybe_unset = self.maybe_unset(&m.params, &m.body);
        cx.globals = crate::hoist::declared_globals(&m.body)
            .into_iter()
            .collect();
        let mut local_names: Vec<&String> = assigned.iter().collect();
        local_names.sort();
        for a in local_names {
            if !cx.vars.contains_key(a) {
                cx.ensure_local(a);
            }
        }

        // The TYPED entry: the body, with self and every parameter as a real
        // WASM parameter. Method-table calls, `super().m(...)` and
        // construction call this directly, so no argument list is built.
        let mut b = Body::new();
        self.stmts(&mut cx, &m.body, &mut b)?;
        b.push("(global.get $NONE)");
        let params: String = rest
            .iter()
            .map(|p| format!(" (param ${p} (ref null any))"))
            .collect();
        let typed = Func {
            signature: format!(
                "(func $mt_{class}_{} (type $MT{}) (param ${self_name} (ref null any)){params} (result (ref null any))",
                m.name,
                rest.len()
            ),
            locals: cx
                .locals
                .iter()
                .map(|(n, ty)| format!("(local ${n} {ty})"))
                .collect(),
            body: b,
        };

        // The LIST entry, uniform `$MFUNC`: what every dynamic path uses
        // (lookup by name, operator dunders, the builtin-name fallbacks). It
        // checks the argument count and forwards to the typed entry.
        let mut w = Body::new();
        let required = rest.len() - m.defaults.len();
        if m.defaults.is_empty() {
            w.push(format!(
                "(if (i32.ne (call $py_len (local.get $.args)) (i32.const {})) (then (call $raise_arity)))",
                rest.len()
            ));
        } else {
            w.push(format!(
                "(if (i32.or (i32.lt_s (call $py_len (local.get $.args)) (i32.const {required})) (i32.gt_s (call $py_len (local.get $.args)) (i32.const {}))) (then (call $raise_arity)))",
                rest.len()
            ));
        }
        let mut forwarded = String::new();
        for i in 0..rest.len() {
            let given = format!("(call $py_index (local.get $.args) (i32.const {i}))");
            if i < required {
                forwarded.push_str(&format!(" {given}"));
            } else {
                // A plain value (the parser allows nothing else), so lowering
                // it needs no caller scope.
                let d = self.value_expr(&mut cx, &m.defaults[i - required])?;
                forwarded.push_str(&format!(
                    " (if (result (ref null any)) (i32.gt_s (call $py_len (local.get $.args)) (i32.const {i})) (then {given}) (else {d}))"
                ));
            }
        }
        w.push(format!(
            "(call $mt_{class}_{} (local.get $.self){forwarded})",
            m.name
        ));
        let wrapper = Func {
            signature: format!(
                "(func $m_{class}_{} (type $MFUNC) (param $.self (ref null any)) (param $.args (ref null any)) (result (ref null any))",
                m.name
            ),
            locals: vec![],
            body: w,
        };
        Ok((typed, wrapper))
    }

    /// Where `class.method` resolves at compile time: the class that defines
    /// it (walking the single-inheritance chain) and its parameter count not
    /// counting self.
    fn resolve_method(&self, class: &str, method: &str) -> Option<(String, usize)> {
        let mut cur = Some(class.to_string());
        for _ in 0..=self.classes.len() {
            let c = cur?;
            if let Some(&n) = self.method_arity.get(&c).and_then(|ms| ms.get(method)) {
                return Some((c, n));
            }
            cur = self.classes.get(&c).cloned().flatten();
        }
        None
    }

    /// The defaults of `owner.method` (empty when it has none).
    fn method_defaults_of(&self, owner: &str, method: &str) -> Vec<Expr> {
        self.method_defaults
            .get(owner)
            .and_then(|ms| ms.get(method))
            .cloned()
            .unwrap_or_default()
    }

    /// The largest parameter count (not counting self) of any method: the
    /// typed method types `$MT0..=$MTn` and call helpers go up to it.
    fn max_method_arity(&self) -> usize {
        self.method_arity
            .values()
            .flat_map(|ms| ms.values().copied())
            .max()
            .unwrap_or(0)
    }

    /// The arguments of a call, each evaluated once, left to right.
    fn arg_values(&mut self, cx: &mut FuncCx, args: &[Expr]) -> Result<String> {
        let mut out = String::new();
        for a in args {
            out.push(' ');
            out.push_str(&self.value_expr(cx, a)?);
        }
        Ok(out)
    }

    /// Emit the runtime construction of one class's `$CLASS` global into the
    /// `_start` prologue: build the class namespace (`$DICT` holding methods as
    /// `$METHOD` and class variables as their values) then `global.set`. Runs
    /// in source order, so a base class (built earlier) is available when a
    /// subclass references it. Class-variable initializers are evaluated here,
    /// in the top-level scope, before the program's other top-level statements.
    fn gen_class_init(
        &mut self,
        cx: &mut FuncCx,
        name: &str,
        base: &Option<String>,
        methods: &[crate::ast::Method],
        class_vars: &[(String, Expr)],
        out: &mut Body,
    ) -> Result<()> {
        out.push(
            "(local.set $.cd (struct.new $DICT (i32.const 0) (array.new_fixed $ITEMS 0) (array.new_fixed $ITEMS 0)))",
        );
        for m in methods {
            out.push(format!(
                "(call $dict_set (local.get $.cd) {} (struct.new $METHOD (ref.func $m_{name}_{})))",
                str_lit(&m.name),
                m.name
            ));
        }
        for (var, expr) in class_vars {
            self.type_of(cx, expr)?;
            let value = self.value_expr(cx, expr)?;
            out.push(format!(
                "(call $dict_set (local.get $.cd) {} {value})",
                str_lit(var)
            ));
        }
        let base_ref = match base {
            Some(b) => format!("(global.get $g_class_{b})"),
            None => "(ref.null $CLASS)".to_string(),
        };
        let slots = self.slot_layouts.get(name).cloned().unwrap_or_default();
        let fslots = self.fslot_layouts.get(name).cloned().unwrap_or_default();
        // Per attribute id: value slot `k`, float field `f` as `-(f + 2)`,
        // or -1 for none.
        let map: Vec<String> = self
            .attr_ids
            .keys()
            .map(|a| {
                let code = match slots.iter().position(|s| s == a) {
                    Some(k) => k as i32,
                    None => fslots
                        .iter()
                        .position(|s| s == a)
                        .map_or(-1, |f| -(f as i32 + 2)),
                };
                format!("(i32.const {code})")
            })
            .collect();
        // The method table: per method id, the typed entry this class's
        // objects run for it — its own, or the nearest base's — or null.
        // Resolved here, at compile time, so a call never walks the chain.
        let table: Vec<String> = self
            .method_ids
            .keys()
            .map(|m| match self.resolve_method(name, m) {
                Some((owner, _)) => format!("(ref.func $mt_{owner}_{m})"),
                None => "(ref.null func)".to_string(),
            })
            .collect();
        out.push(format!(
            "(global.set $g_class_{name} (struct.new $CLASS {} (local.get $.cd) {base_ref} (array.new_fixed $SLOTMAP {} {}) (i32.const {}) (i32.const {}) (array.new_fixed $VT {} {})))",
            str_lit(crate::modules::display_name(name)),
            map.len(),
            map.join(" "),
            slots.len(),
            fslots.len(),
            table.len(),
            table.join(" ")
        ));
        Ok(())
    }

    /// `for var in <sequence>:` — snapshot the iterable, index through it
    /// with $py_index. Length is re-read each pass (Python's list iterator
    /// does the same, so appending inside the loop extends it).
    fn gen_foreach(
        &mut self,
        cx: &mut FuncCx,
        var: &str,
        iterable: &Expr,
        body: &[Stmt],
        out: &mut Body,
    ) -> Result<()> {
        self.type_of(cx, iterable)?;
        let it_wat = self.value_expr(cx, iterable)?;
        let n = cx.fresh();
        let it = cx.scratch_local(VAL);
        let idx = format!(".f{n}");
        cx.locals.push((idx.clone(), "i32".to_string()));
        // $loop_src / $iter_has / $iter_item: an instance goes through its
        // __iter__, an iterator is consumed lazily, anything else by index.
        let set_var = if cx.writes_global(var) {
            self.ensure_global(var);
            format!("(global.set $g_{var} (call $iter_item (local.get ${it}) (local.get ${idx})))")
        } else {
            format!("(local.set ${var} (call $iter_item (local.get ${it}) (local.get ${idx})))")
        };

        cx.loops.push((format!("$b{n}"), format!("$c{n}")));
        let mut body_b = Body::new();
        let r = self.stmts(cx, body, &mut body_b);
        cx.loops.pop();
        r?;

        out.push(format!("(local.set ${it} (call $loop_src {it_wat}))"));
        out.push(format!("(local.set ${idx} (i32.const 0))"));
        out.push(format!("(block $b{n}"));
        out.push_in(1, format!("(loop $l{n}"));
        out.push_in(
            2,
            format!(
                "(br_if $b{n} (i32.eqz (call $iter_has (local.get ${it}) (local.get ${idx}))))"
            ),
        );
        out.push_in(2, set_var);
        out.push_in(2, format!("(block $c{n}"));
        out.append(body_b, 3);
        out.push_in(2, ")");
        out.push_in(
            2,
            format!("(local.set ${idx} (i32.add (local.get ${idx}) (i32.const 1)))"),
        );
        out.push_in(2, format!("(br $l{n})"));
        out.push_in(1, ")");
        out.push(")");
        Ok(())
    }

    /// Emit an assignment of an already-built value expression to one target
    /// (a `Name`, `Index`, or `Attr`). Used by tuple unpacking, where each
    /// target receives one element of the right-hand side.
    fn assign_target(
        &mut self,
        cx: &mut FuncCx,
        target: &Expr,
        value_wat: &str,
        out: &mut Body,
    ) -> Result<()> {
        match &target.kind {
            ExprKind::Name(name) => {
                if cx.writes_global(name) {
                    self.ensure_global(name);
                    out.push(format!("(global.set $g_{name} {value_wat})"));
                } else {
                    out.push(format!("(local.set ${name} {value_wat})"));
                }
            }
            ExprKind::Index(t, idx) => {
                let tw = self.value_expr(cx, t)?;
                let kw = self.value_expr(cx, idx)?;
                out.push(format!("(call $py_set_subscript {tw} {kw} {value_wat})"));
            }
            ExprKind::Attr(obj, attr) => {
                let ow = self.value_expr(cx, obj)?;
                out.push(self.set_attr_wat(cx, obj, &ow, attr, value_wat));
            }
            _ => return Err(CompileError::at(target.line, "invalid unpacking target")),
        }
        Ok(())
    }

    /// Recursively emit a comprehension's clauses into a `Body`. The innermost
    /// level appends to (list) or inserts into (dict) the accumulator `acc`;
    /// `key` is `Some` for dict comprehensions, `elem` is the element/value.
    ///
    /// A `for` target is a function-scoped local restored afterward so a fresh
    /// name doesn't leak (matching Python 3 for new names; a name that shadows
    /// an outer *local* still shares that local — a documented divergence).
    fn comp_loop(
        &mut self,
        cx: &mut FuncCx,
        clauses: &[CompClause],
        acc: &str,
        key: Option<&Expr>,
        elem: &Expr,
    ) -> Result<Body> {
        let Some((clause, rest)) = clauses.split_first() else {
            let mut b = Body::new();
            match key {
                Some(k) => {
                    let kw = self.value_expr(cx, k)?;
                    let vw = self.value_expr(cx, elem)?;
                    b.push(format!("(call $dict_set (local.get ${acc}) {kw} {vw})"));
                }
                None => {
                    let ew = self.value_expr(cx, elem)?;
                    b.push(format!(
                        "(drop (call $list_append (local.get ${acc}) {ew}))"
                    ));
                }
            }
            return Ok(b);
        };
        match clause {
            CompClause::If(cond) => {
                let c = self.cond_i32(cx, cond)?;
                let inner = self.comp_loop(cx, rest, acc, key, elem)?;
                let mut b = Body::new();
                b.push(format!("(if {c}"));
                b.push_in(1, "(then");
                b.append(inner, 2);
                b.push_in(1, "))");
                Ok(b)
            }
            CompClause::For { vars, iter } => {
                // Target names are function-scoped; save and restore so they
                // don't leak past the comprehension.
                let prev: Vec<(String, Option<Ty>)> = vars
                    .iter()
                    .map(|v| (v.clone(), cx.vars.get(v).copied()))
                    .collect();
                for v in vars {
                    cx.ensure_local(v);
                }
                let result = self.comp_for_clause(cx, vars, iter, rest, acc, key, elem);
                for (v, t) in prev {
                    match t {
                        Some(t) => {
                            cx.vars.insert(v, t);
                        }
                        None => {
                            cx.vars.remove(&v);
                        }
                    }
                }
                result
            }
        }
    }

    /// A `for` clause: bind one hidden loop variable, then (for a tuple target)
    /// unpack it into the named targets before the rest of the comprehension.
    #[allow(clippy::too_many_arguments)]
    fn comp_for_clause(
        &mut self,
        cx: &mut FuncCx,
        vars: &[String],
        iter: &Expr,
        rest: &[CompClause],
        acc: &str,
        key: Option<&Expr>,
        elem: &Expr,
    ) -> Result<Body> {
        let single = vars.len() == 1;
        let loopvar = if single {
            vars[0].clone()
        } else {
            cx.scratch_local(VAL)
        };
        let mut inner = self.comp_loop(cx, rest, acc, key, elem)?;
        if !single {
            let mut unpacked = Body::new();
            unpacked.push(format!(
                "(if (i32.ne (call $py_len (local.get ${loopvar})) (i32.const {})) (then (call $raise_unpack)))",
                vars.len()
            ));
            for (i, v) in vars.iter().enumerate() {
                unpacked.push(format!(
                    "(local.set ${v} (call $py_index (local.get ${loopvar}) (i32.const {i})))"
                ));
            }
            unpacked.append(inner, 0);
            inner = unpacked;
        }
        // `range(...)` over a single target is a counted i32 loop.
        if single
            && let ExprKind::Call(name, args) = &iter.kind
            && name == "range"
            && (1..=3).contains(&args.len())
            && !self.funcs.contains_key("range")
        {
            return self.comp_range_for(cx, &loopvar, args, inner, iter.line);
        }
        self.comp_for(cx, &loopvar, iter, inner)
    }

    /// Build a sequence-iterating comprehension loop around `inner`, binding
    /// `var` to each element via $py_index.
    fn comp_for(&mut self, cx: &mut FuncCx, var: &str, iter: &Expr, inner: Body) -> Result<Body> {
        self.type_of(cx, iter)?;
        let it_wat = self.value_expr(cx, iter)?;
        let it = cx.scratch_local(VAL);
        let idx = cx.scratch_local("i32");
        let n = cx.fresh();
        let mut b = Body::new();
        b.push(format!("(local.set ${it} (call $loop_src {it_wat}))"));
        b.push(format!("(local.set ${idx} (i32.const 0))"));
        b.push(format!("(block $b{n}"));
        b.push_in(1, format!("(loop $l{n}"));
        b.push_in(
            2,
            format!(
                "(br_if $b{n} (i32.eqz (call $iter_has (local.get ${it}) (local.get ${idx}))))"
            ),
        );
        b.push_in(
            2,
            format!("(local.set ${var} (call $iter_item (local.get ${it}) (local.get ${idx})))"),
        );
        b.append(inner, 2);
        b.push_in(
            2,
            format!("(local.set ${idx} (i32.add (local.get ${idx}) (i32.const 1)))"),
        );
        b.push_in(2, format!("(br $l{n})"));
        b.push_in(1, ")");
        b.push(")");
        Ok(b)
    }

    /// Build a counted `range(...)` comprehension loop around `inner`, binding
    /// `var` to the boxed counter (the for-statement's range fast path).
    fn comp_range_for(
        &mut self,
        cx: &mut FuncCx,
        var: &str,
        args: &[Expr],
        inner: Body,
        line: usize,
    ) -> Result<Body> {
        let (start_wat, end_expr, step_v): (String, &Expr, i32) = match args.len() {
            1 => ("(i32.const 0)".to_string(), &args[0], 1),
            2 => (self.i32_expr(cx, &args[0])?, &args[1], 1),
            _ => {
                let sv = const_int(&args[2]).ok_or_else(|| {
                    CompileError::at(line, "the range() step must be a plain number")
                        .with_kind(crate::error::ErrorKind::NotSupported)
                })?;
                if sv == 0 {
                    return Err(CompileError::at(line, "range() step can't be zero")
                        .with_kind(crate::error::ErrorKind::Value));
                }
                let sv = i32::try_from(sv).map_err(|_| {
                    CompileError::at(line, "range() step is too big")
                        .with_kind(crate::error::ErrorKind::NotSupported)
                })?;
                (self.i32_expr(cx, &args[0])?, &args[1], sv)
            }
        };
        if const_float(end_expr).is_some() {
            return Err(
                CompileError::at(line, "range() needs whole numbers, not decimals")
                    .with_kind(crate::error::ErrorKind::Type),
            );
        }
        let end_wat = self.i32_expr(cx, end_expr)?;
        let ctr = cx.scratch_local("i32");
        let endloc = cx.scratch_local("i32");
        let n = cx.fresh();
        let done_cmp = if step_v > 0 { "i32.ge_s" } else { "i32.le_s" };
        let mut b = Body::new();
        b.push(format!("(local.set ${endloc} {end_wat})"));
        b.push(format!("(local.set ${ctr} {start_wat})"));
        b.push(format!("(block $b{n}"));
        b.push_in(1, format!("(loop $l{n}"));
        b.push_in(
            2,
            format!("(br_if $b{n} ({done_cmp} (local.get ${ctr}) (local.get ${endloc})))"),
        );
        b.push_in(
            2,
            format!("(local.set ${var} (call $box (local.get ${ctr})))"),
        );
        b.append(inner, 2);
        b.push_in(
            2,
            format!("(local.set ${ctr} (i32.add (local.get ${ctr}) (i32.const {step_v})))"),
        );
        b.push_in(2, format!("(br $l{n})"));
        b.push_in(1, ")");
        b.push(")");
        Ok(b)
    }

    /// Generate WAT producing the boxed `(ref null any)` value of `e`.
    fn value_expr(&mut self, cx: &mut FuncCx, e: &Expr) -> Result<String> {
        // Fold integer constants — this is also where literals are
        // range-checked instead of silently wrapping.
        if let Some(v) = const_int(e) {
            return match i32::try_from(v) {
                Ok(v32) => {
                    if (I31_MIN..=I31_MAX).contains(&v) {
                        Ok(format!("(ref.i31 (i32.const {v32}))"))
                    } else {
                        Ok(format!("(struct.new $INT (i32.const {v32}))"))
                    }
                }
                Err(_) => Err(CompileError::at_expr(
                    e,
                    format!(
                        "the number {v} is too big — whole numbers from -2147483648 to 2147483647 are supported for now"
                    ),
                ).with_kind(crate::error::ErrorKind::NotSupported)),
            };
        }
        // Float constants (and negated ones) fold to a $FLOAT literal.
        if let Some(f) = const_float(e) {
            return Ok(format!("(struct.new $FLOAT (f64.const {f}))"));
        }
        match &e.kind {
            // All numeric literals (and negated ones) were folded above.
            ExprKind::Int(_) => unreachable!("integer literals are folded above"),
            ExprKind::Float(_) => unreachable!("float literals are folded above"),
            ExprKind::Bool(true) => Ok("(global.get $TRUE)".into()),
            ExprKind::Bool(false) => Ok("(global.get $FALSE)".into()),
            ExprKind::NoneLit => Ok("(global.get $NONE)".into()),
            ExprKind::Name(n) => {
                if let Some(r) = cx.reprs.get(n.as_str()) {
                    // Typed slot read in a boxed context: box it.
                    Ok(match r {
                        Repr::Int => format!("(call $box (local.get ${n}))"),
                        _ => format!("(struct.new $FLOAT (local.get ${n}))"),
                    })
                } else if cx.vars.contains_key(n) && cx.maybe_unset.contains(n) {
                    Ok(format!("(call $need_set (local.get ${n}))"))
                } else if cx.vars.contains_key(n) {
                    Ok(format!("(local.get ${n})"))
                } else if self.is_global(n) {
                    Ok(match cx.greprs.get(n.as_str()) {
                        Some(Repr::Int) => format!("(call $box (global.get $g_{n}))"),
                        Some(Repr::Float) => {
                            format!("(struct.new $FLOAT (global.get $g_{n}))")
                        }
                        None if cx.maybe_unset.contains(n) => {
                            format!("(call $need_set (global.get $g_{n}))")
                        }
                        _ => format!("(global.get $g_{n})"),
                    })
                } else if let Some(id) = self.handler_id(n) {
                    // A bare zero-arg function used as a value (e.g. an event
                    // handler `on_click(greet)`) becomes its `__dispatch` id,
                    // boxed like any int. See docs/INTERACTIVE_WEB.md.
                    Ok(format!("(call $box (i32.const {id}))"))
                } else if self.funcs.contains_key(n) {
                    Err(CompileError::at_expr(
                        e,
                        format!(
                            "'{n}' takes arguments — only a no-argument function can be used as an event handler"
                        ),
                    ).with_kind(crate::error::ErrorKind::NotSupported))
                } else {
                    Err(CompileError::at_expr(e, format!("unknown name '{n}'"))
                        .with_kind(crate::error::ErrorKind::Name)
                        .with_fact(self.unknown_name(cx, n, false)))
                }
            }
            ExprKind::Unary(UnOp::Neg, inner) => {
                let v = self.value_expr(cx, inner)?;
                Ok(format!("(call $py_neg {v})"))
            }
            ExprKind::Unary(UnOp::Invert, inner) => {
                let v = self.value_expr(cx, inner)?;
                Ok(format!("(call $py_invert {v})"))
            }
            ExprKind::Unary(UnOp::Not, inner) => {
                let c = self.cond_i32(cx, inner)?;
                Ok(format!("(call $bool (i32.eqz {c}))"))
            }
            ExprKind::Bin(BinOp::And, a, b) => {
                // Python value semantics with short-circuit: `a and b` is `a`
                // if a is falsy, else `b` (b unevaluated when a is falsy).
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                let t = cx.scratch_local(VAL);
                Ok(format!(
                    "(if (result (ref null any)) (call $truthy (local.tee ${t} {lhs})) (then {rhs}) (else (local.get ${t})))"
                ))
            }
            ExprKind::Bin(BinOp::Or, a, b) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                let t = cx.scratch_local(VAL);
                Ok(format!(
                    "(if (result (ref null any)) (call $truthy (local.tee ${t} {lhs})) (then (local.get ${t})) (else {rhs}))"
                ))
            }
            // `a + b + c + ...`: one scratch local takes each step in turn
            // (`t = a; t = t + b; t = t + c`), so the WAT stays flat however
            // long the chain, and each step is the same `$py_add` a nested
            // `+` would call, left to right.
            ExprKind::Chain(op, parts, _) => {
                assert_eq!(*op, BinOp::Add, "the parser chains only `+`");
                let t = cx.scratch_local(VAL);
                let first = self.value_expr(cx, &parts[0])?;
                let mut out = format!("(block (result {VAL}) (local.set ${t} {first})");
                for p in &parts[1..] {
                    let rhs = self.value_expr(cx, p)?;
                    out.push_str(&format!(
                        " (local.set ${t} (call $py_add (local.get ${t}) {rhs}))"
                    ));
                }
                out.push_str(&format!(" (local.get ${t}))"));
                Ok(out)
            }
            ExprKind::Bin(op @ (BinOp::Add | BinOp::IAdd), a, b) => {
                // `+` is concatenation when both sides are strings — runtime
                // dispatch via $py_add. The `+` of `+=` extends a list in
                // place ($py_iadd).
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                let f = if *op == BinOp::IAdd {
                    "$py_iadd"
                } else {
                    "$py_add"
                };
                Ok(format!("(call {f} {lhs} {rhs})"))
            }
            ExprKind::Bin(op @ (BinOp::Eq | BinOp::Ne), a, b) => {
                // The comparison's value: an instance's dunder answers with
                // whatever it returns ($cmp_value).
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!(
                    "(call $cmp_value {lhs} {rhs} (i32.const {}))",
                    cmp_code(*op)
                ))
            }
            ExprKind::Bin(BinOp::In, a, b) => {
                let item = self.value_expr(cx, a)?;
                let cont = self.value_expr(cx, b)?;
                Ok(format!("(call $bool (call $py_in {item} {cont}))"))
            }
            ExprKind::Bin(BinOp::NotIn, a, b) => {
                let item = self.value_expr(cx, a)?;
                let cont = self.value_expr(cx, b)?;
                Ok(format!(
                    "(call $bool (i32.eqz (call $py_in {item} {cont})))"
                ))
            }
            ExprKind::Bin(BinOp::Div, a, b) => {
                // Python `/` is true division: always a float.
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_div {lhs} {rhs})"))
            }
            // `-=`, `*=`, `|=`, `&=`, `^=`: the base operator's result, then
            // $py_inplace copies it into a list or set on the left (CPython's
            // __isub__, __imul__, ...), so every other name for it sees the
            // change. The left side is evaluated once, into a local.
            ExprKind::Bin(
                op @ (BinOp::ISub | BinOp::IMul | BinOp::IBitOr | BinOp::IBitAnd | BinOp::IBitXor),
                a,
                b,
            ) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                let t = cx.scratch_local(VAL);
                let base = match op.base() {
                    BinOp::Sub => format!("(call $py_sub (local.get ${t}) {rhs})"),
                    BinOp::Mul => format!("(call $py_mul (local.get ${t}) {rhs})"),
                    other => {
                        let mode = match other {
                            BinOp::BitOr => 0,
                            BinOp::BitAnd => 1,
                            _ => 2,
                        };
                        format!("(call $py_setop (local.get ${t}) {rhs} (i32.const {mode}))")
                    }
                };
                Ok(format!("(call $py_inplace (local.tee ${t} {lhs}) {base})"))
            }
            ExprKind::Bin(BinOp::Sub, a, b) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_sub {lhs} {rhs})"))
            }
            ExprKind::Bin(BinOp::Mul, a, b) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_mul {lhs} {rhs})"))
            }
            ExprKind::Bin(BinOp::MatMul, a, b) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_matmul {lhs} {rhs})"))
            }
            ExprKind::Bin(BinOp::Pow, a, b) => {
                // $py_pow does whole-number bases, and powers 0, 1, 2 and -1,
                // by itself; anything that might be another needs the
                // vendored pow.
                let literal = match &b.kind {
                    ExprKind::Int(n) => Some(*n),
                    ExprKind::Unary(UnOp::Neg, inner) => match inner.kind {
                        ExprKind::Int(n) => Some(-n),
                        _ => None,
                    },
                    _ => None,
                };
                let int_base = || {
                    let look = |n: &str| {
                        if cx.vars.contains_key(n) {
                            cx.reprs.get(n).copied()
                        } else {
                            cx.greprs.get(n).copied()
                        }
                    };
                    crate::repr::infer_expr_repr(a, &look, &cx.rets) == Some(Repr::Int)
                };
                match literal {
                    Some(-1..=2) => {}
                    Some(3..) if int_base() => {}
                    _ => self.uses_math = true,
                }
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_pow {lhs} {rhs})"))
            }
            // `is None` / `is not None` — the parser only accepts this
            // against `None`, and unlike `==`, it must never dispatch to a
            // custom `__eq__` (that's the whole reason `is` exists apart
            // from `==`). A representation-level check instead: `None` is
            // always the single `$NONE_T` struct, so testing BOTH operands'
            // runtime type against `$NONE_T` is correct regardless of which
            // side the parser let be the literal (the literal side always
            // trivially passes its own test).
            ExprKind::Bin(op @ (BinOp::Is | BinOp::IsNot), a, b) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                let both_none = format!(
                    "(i32.and (ref.test (ref $NONE_T) {lhs}) (ref.test (ref $NONE_T) {rhs}))"
                );
                let raw = if *op == BinOp::Is {
                    both_none
                } else {
                    format!("(i32.eqz {both_none})")
                };
                Ok(format!("(call $bool {raw})"))
            }
            // Set operators: union / intersection / symmetric difference
            // (modes 0/1/2). Both operands must be sets.
            ExprKind::Bin(op @ (BinOp::BitOr | BinOp::BitXor | BinOp::BitAnd), a, b) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                let mode = match op {
                    BinOp::BitOr => 0,
                    BinOp::BitAnd => 1,
                    _ => 2,
                };
                Ok(format!("(call $py_setop {lhs} {rhs} (i32.const {mode}))"))
            }
            ExprKind::Bin(BinOp::Shl, a, b) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_shl {lhs} {rhs})"))
            }
            ExprKind::Bin(BinOp::Shr, a, b) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_shr {lhs} {rhs})"))
            }
            ExprKind::Bin(BinOp::FloorDiv, a, b) => {
                self.uses_floordiv = true;
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_floordiv {lhs} {rhs})"))
            }
            ExprKind::Bin(BinOp::Mod, a, b) => {
                self.uses_floormod = true;
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!("(call $py_mod {lhs} {rhs})"))
            }
            ExprKind::Bin(op, a, b) => {
                // Boxed operands so a custom dunder can run; the helper falls
                // to an f64 compare (exact for every i32) for plain numbers.
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                cmp_helper(*op).expect("handled above");
                Ok(format!(
                    "(call $cmp_value {lhs} {rhs} (i32.const {}))",
                    cmp_code(*op)
                ))
            }
            ExprKind::Str(s) => Ok(str_lit(s)),
            ExprKind::List(elems) => {
                let mut items = String::new();
                for el in elems {
                    items.push(' ');
                    items.push_str(&self.value_expr(cx, el)?);
                }
                let n = elems.len();
                Ok(format!(
                    "(struct.new $LIST (i32.const {n}) (array.new_fixed $ITEMS {n}{items}))"
                ))
            }
            ExprKind::Tuple(elems) => {
                let mut items = String::new();
                for el in elems {
                    items.push(' ');
                    items.push_str(&self.value_expr(cx, el)?);
                }
                let n = elems.len();
                if n == 0 {
                    Ok("(struct.new $TUPLE (i32.const 0) (array.new_fixed $ITEMS 0))".to_string())
                } else {
                    Ok(format!(
                        "(struct.new $TUPLE (i32.const {n}) (array.new_fixed $ITEMS {n}{items}))"
                    ))
                }
            }
            ExprKind::Dict(entries) => {
                // Different text or whole-number literals can go straight into
                // the arrays. Any other key could repeat one, be unhashable
                // or do something, so those dicts are filled a pair at a
                // time, key then value, as in CPython.
                let mut seen: Vec<&ExprKind> = Vec::new();
                let plain = entries.iter().all(|(k, _)| {
                    let new = matches!(k.kind, ExprKind::Int(_) | ExprKind::Str(_))
                        && !seen.contains(&&k.kind);
                    seen.push(&k.kind);
                    new
                });
                if !plain {
                    let d = cx.scratch_local(VAL);
                    let mut sets = String::new();
                    for (k, v) in entries {
                        let (k, v) = (self.value_expr(cx, k)?, self.value_expr(cx, v)?);
                        sets.push_str(&format!(" (call $dict_set (local.get ${d}) {k} {v})"));
                    }
                    return Ok(format!(
                        "(block (result (ref null any)) (local.set ${d} (struct.new $DICT (i32.const 0) (array.new_fixed $ITEMS 0) (array.new_fixed $ITEMS 0))){sets} (local.get ${d}))"
                    ));
                }
                let mut keys = String::new();
                let mut vals = String::new();
                for (k, v) in entries {
                    keys.push(' ');
                    keys.push_str(&self.value_expr(cx, k)?);
                    vals.push(' ');
                    vals.push_str(&self.value_expr(cx, v)?);
                }
                let n = entries.len();
                Ok(format!(
                    "(struct.new $DICT (i32.const {n}) (array.new_fixed $ITEMS {n}{keys}) (array.new_fixed $ITEMS {n}{vals}))"
                ))
            }
            ExprKind::Index(obj, key) => {
                let o = self.value_expr(cx, obj)?;
                let k = self.value_expr(cx, key)?;
                Ok(format!("(call $py_subscript {o} {k})"))
            }
            ExprKind::Slice {
                obj,
                start,
                stop,
                step,
            } => {
                let o = self.value_expr(cx, obj)?;
                let none = "(global.get $NONE)".to_string();
                let s = match start {
                    Some(e) => self.value_expr(cx, e)?,
                    None => none.clone(),
                };
                let st = match stop {
                    Some(e) => self.value_expr(cx, e)?,
                    None => none.clone(),
                };
                let sp = match step {
                    Some(e) => self.value_expr(cx, e)?,
                    None => none,
                };
                // `obj[1:3]` on an object with __getitem__ is
                // obj.__getitem__(slice(1, 3, None)), as in CPython. The
                // `slice` class is spliced in only when some class defines
                // __getitem__/__setitem__ (`modules::lower_slice_class`), so
                // a program that only slices lists keeps the plain call.
                let class = crate::modules::SLICE_CLASS;
                if let Some((owner, 3)) = self.resolve_method(class, "__init__") {
                    let [vo, va, vb, vc, vs] = [VAL; 5].map(|t| cx.scratch_local(t));
                    let name = str_lit("__getitem__");
                    return Ok(format!(
                        "(block (result (ref null any)) \
                         (local.set ${vo} {o}) (local.set ${va} {s}) (local.set ${vb} {st}) (local.set ${vc} {sp}) \
                         (if (result (ref null any)) (call $obj_has (local.get ${vo}) {name}) \
                         (then \
                           (local.set ${vs} (call $new_object (global.get $g_class_{class}))) \
                           (drop (call $mt_{owner}___init__ (local.get ${vs}) (local.get ${va}) (local.get ${vb}) (local.get ${vc}))) \
                           (call $obj_call1 (local.get ${vo}) (local.get ${vs}) {name})) \
                         (else (call $py_slice (local.get ${vo}) (local.get ${va}) (local.get ${vb}) (local.get ${vc})))))"
                    ));
                }
                Ok(format!("(call $py_slice {o} {s} {st} {sp})"))
            }
            ExprKind::Attr(obj, name) => {
                // `math.pi` / `math.e` / `math.tau` — module constants.
                if self.is_module_ref(cx, obj) {
                    if let ExprKind::Name(m) = &obj.kind
                        && let Some(hm) = crate::hostmod::module(m)
                    {
                        return match hm.constant_def(name) {
                            Some(c) if c.ty == crate::hostmod::HostTy::Int => {
                                Ok(format!("(call $box (i32.const {}))", c.value as i32))
                            }
                            Some(c) => Ok(format!("(struct.new $FLOAT (f64.const {:?}))", c.value)),
                            None => Err(host_missing(hm, name, e.line)),
                        };
                    }
                    return match name.as_str() {
                        "pi" => Ok("(struct.new $FLOAT (f64.const 3.141592653589793))".into()),
                        "e" => Ok("(struct.new $FLOAT (f64.const 2.718281828459045))".into()),
                        "tau" => Ok("(struct.new $FLOAT (f64.const 6.283185307179586))".into()),
                        _ => Err(CompileError::at_expr(
                            e,
                            format!("math has no attribute '{name}'"),
                        )
                        .with_kind(crate::error::ErrorKind::Attribute)
                        .with_fact(Fact::missing_part("math", name, MATH_FNS))),
                    };
                }
                // `Counter.limit` — a class-name base resolves at compile
                // time to the owning class's dict (a same-named top-level
                // variable shadows the class, like CPython).
                if let ExprKind::Name(cn) = &obj.kind
                    && self.classes.contains_key(cn)
                    && !self.globals.contains(cn)
                {
                    let mut cur = Some(cn.clone());
                    let mut hops = 0;
                    while let Some(c) = cur {
                        hops += 1;
                        if hops > self.classes.len() + 1 {
                            break;
                        }
                        if self
                            .class_var_names
                            .get(&c)
                            .is_some_and(|vs| vs.contains(name))
                        {
                            // Through the chain at run time, from the class
                            // named: a subclass may have been given its own
                            // value (`K.count = 7`) since.
                            return Ok(format!(
                                "(call $class_lookup_method (global.get $g_class_{cn}) {})",
                                str_lit(name)
                            ));
                        }
                        if self
                            .class_method_names
                            .get(&c)
                            .is_some_and(|ms| ms.contains(name))
                        {
                            return Err(CompileError::at_expr(
                                e,
                                format!("a method isn't a value yet — call it: {cn}.{name}(...)"),
                            )
                            .with_kind(crate::error::ErrorKind::NotSupported));
                        }
                        cur = self.classes.get(&c).cloned().flatten();
                    }
                    return Err(CompileError::at_expr(
                        e,
                        format!("class '{cn}' has no attribute '{name}'"),
                    )
                    .with_kind(crate::error::ErrorKind::Attribute)
                    .with_fact(Fact::missing_part(cn, name, &[])));
                }
                if self.float_attrs.contains(name) {
                    // A float field where a boxed value is wanted: read it
                    // raw (below, in `scalar_expr`) and box the result.
                    let raw = self.scalar_expr(cx, e, Repr::Float).ok_or_else(|| {
                        CompileError::at_expr(
                            e,
                            format!("can't read the float field '{name}' here"),
                        )
                    })?;
                    return Ok(format!("(struct.new $FLOAT {raw})"));
                }
                let o = self.value_expr(cx, obj)?;
                if let Some(k) = self.self_slot(cx, obj, name) {
                    // `self.x` in a method: x's slot is known here. An unset
                    // slot takes the full lookup — `self` may be a subclass
                    // instance whose class supplies x as a class variable —
                    // so the name literal is built only on that path.
                    let t = cx.scratch_local(VAL);
                    let aid = self.attr_ids.get(name).copied().unwrap_or(-1);
                    return Ok(format!(
                        "(block (result (ref null any)) (local.set ${t} (array.get $ITEMS (struct.get $OBJECT 1 (ref.cast (ref $OBJECT) {o})) (i32.const {k}))) (if (ref.is_null (local.get ${t})) (then (local.set ${t} (call $obj_getattr {o} (i32.const {aid}) {})))) (local.get ${t}))",
                        str_lit(name)
                    ));
                }
                let aid = self.attr_ids.get(name).copied().unwrap_or(-1);
                Ok(format!(
                    "(call $obj_getattr {o} (i32.const {aid}) {})",
                    str_lit(name)
                ))
            }
            ExprKind::ListComp { element, clauses } => {
                let acc = cx.scratch_local(VAL);
                let inner = self.comp_loop(cx, clauses, &acc, None, element)?;
                let mut body = Body::new();
                body.push(format!(
                    "(local.set ${acc} (struct.new $LIST (i32.const 0) (array.new_fixed $ITEMS 0)))"
                ));
                body.append(inner, 0);
                let mut s = String::new();
                body.render(0, &mut s);
                Ok(format!(
                    "(block (result (ref null any))\n{s}(local.get ${acc}))"
                ))
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                let acc = cx.scratch_local(VAL);
                let inner = self.comp_loop(cx, clauses, &acc, Some(key), value)?;
                let mut body = Body::new();
                body.push(format!(
                    "(local.set ${acc} (struct.new $DICT (i32.const 0) (array.new_fixed $ITEMS 0) (array.new_fixed $ITEMS 0)))"
                ));
                body.append(inner, 0);
                let mut s = String::new();
                body.render(0, &mut s);
                Ok(format!(
                    "(block (result (ref null any))\n{s}(local.get ${acc}))"
                ))
            }
            ExprKind::SetComp { element, clauses } => {
                // Lower as `set([element for …])`: keep the AST first-class (so
                // `{…}` round-trips) but reuse the list-comp + set-constructor
                // machinery. The dedup is the set constructor's job.
                let listcomp = Expr {
                    kind: ExprKind::ListComp {
                        element: element.clone(),
                        clauses: clauses.clone(),
                    },
                    line: e.line,
                    span: e.span,
                    full_span: (0, 0),
                };
                let set_call = Expr {
                    kind: ExprKind::Call("set".into(), vec![listcomp]),
                    line: e.line,
                    span: e.span,
                    full_span: (0, 0),
                };
                self.value_expr(cx, &set_call)
            }
            ExprKind::IfExp { cond, then, orelse } => {
                // `then if cond else orelse` — only the taken branch runs.
                let c = self.value_expr(cx, cond)?;
                let t = self.value_expr(cx, then)?;
                let o = self.value_expr(cx, orelse)?;
                Ok(format!(
                    "(if (result (ref null any)) (call $truthy {c}) (then {t}) (else {o}))"
                ))
            }
            ExprKind::MethodCall(recv, method, args) => {
                if args.iter().any(|a| matches!(a.kind, ExprKind::Kwarg(..))) {
                    return Err(CompileError::at_expr(
                        e,
                        "keyword arguments aren't supported in method calls yet",
                    )
                    .with_kind(crate::error::ErrorKind::NotSupported));
                }
                // `super().m(args)` dispatches from the enclosing class's base
                // with the current `self` (resolved at compile time — v1 has
                // no first-class super).
                if let ExprKind::Call(callee, super_args) = &recv.kind
                    && callee == "super"
                {
                    if !super_args.is_empty() {
                        return Err(CompileError::at_expr(
                            e,
                            "super() takes no arguments in this subset",
                        )
                        .with_kind(crate::error::ErrorKind::NotSupported));
                    }
                    let class = cx.current_class.as_ref().ok_or_else(|| {
                        CompileError::at_expr(e, "super() can only be used inside a method")
                            .with_kind(crate::error::ErrorKind::NotSupported)
                    })?;
                    let base = self.classes.get(class).cloned().flatten().ok_or_else(|| {
                        CompileError::at_expr(
                            e,
                            format!("super() needs a base class, but '{class}' has none"),
                        )
                        .with_kind(crate::error::ErrorKind::NotSupported)
                    })?;
                    let self_name = cx.self_name.clone().expect("method has self");
                    // The base's method is known here: call its typed entry
                    // directly. A wrong argument count or a missing method
                    // keeps the dynamic path, which raises the right error.
                    if let Some((owner, n)) = self.resolve_method(&base, method)
                        && n == args.len()
                    {
                        let argv = self.arg_values(cx, args)?;
                        return Ok(format!(
                            "(call $mt_{owner}_{method} (local.get ${self_name}){argv})"
                        ));
                    }
                    let args_list = self.list_of(cx, args)?;
                    return Ok(format!(
                        "(call $dispatch_from (local.get ${self_name}) (global.get $g_class_{base}) {} {args_list})",
                        str_lit(method)
                    ));
                }
                // `math.fn(...)` / `random.fn(...)` — a module function, not
                // a value method.
                if self.is_module_ref(cx, recv) {
                    if let ExprKind::Name(m) = &recv.kind
                        && let Some(hm) = crate::hostmod::module(m)
                    {
                        return self.gen_host_call(cx, hm, method, args, e.line);
                    }
                    if matches!(&recv.kind, ExprKind::Name(m) if m == "random") {
                        return self.gen_random_call(cx, method, args, e.line);
                    }
                    return self.gen_math_call(cx, method, args, e.line);
                }
                // `"template".format(...)` with a literal template (a class with
                // a `.format` method still dispatches normally).
                if method == "format"
                    && let ExprKind::Str(tmpl) = &recv.kind
                {
                    let tmpl = tmpl.clone();
                    return self.gen_str_format(cx, &tmpl, args, e.line);
                }
                // File methods — ONLY when `open()` is called anywhere in the
                // program (`uses_files`, decided once in pass 1). Gating on
                // that rather than "this method name appeared" matters
                // because WASM resolves every declared import at
                // module-instantiation time regardless of whether it's ever
                // called: if this dispatch fired for ANY `.close()`/
                // `__enter__`/`__exit__` call, `with Guard(...) as g:` on a
                // plain class with no file anywhere would suddenly require
                // `file_open` etc. host imports it never needs — a real
                // regression this caught (see the commit this comment rode
                // in on). Same fallback shape as the string methods just
                // below either way: a non-`$FILE` receiver dispatches
                // normally, so a user class may still define these names.
                if self.uses_files {
                    match method.as_str() {
                        "readline" | "read" | "close" | "__enter__" if args.is_empty() => {
                            let r = self.value_expr(cx, recv)?;
                            let argl = self.list_of(cx, args)?;
                            let helper = match method.as_str() {
                                "readline" => "$file_readline",
                                "read" => "$file_read",
                                "close" => "$file_close",
                                "__enter__" => "$file_enter",
                                _ => unreachable!(),
                            };
                            return Ok(format!("(call {helper} {r} {} {argl})", str_lit(method)));
                        }
                        "write" if args.len() == 1 => {
                            let r = self.value_expr(cx, recv)?;
                            let argl = self.list_of(cx, args)?;
                            return Ok(format!(
                                "(call $file_write {r} {} {argl})",
                                str_lit(method)
                            ));
                        }
                        "__exit__" if args.len() == 3 => {
                            let r = self.value_expr(cx, recv)?;
                            let argl = self.list_of(cx, args)?;
                            return Ok(format!("(call $file_exit {r} {} {argl})", str_lit(method)));
                        }
                        _ => {}
                    }
                }
                // String methods. Each helper falls back to method dispatch for
                // a non-string receiver, so a class may reuse these names.
                match method.as_str() {
                    "upper" | "lower" | "strip" | "lstrip" | "rstrip" | "capitalize" | "title"
                        if args.is_empty() =>
                    {
                        let r = self.value_expr(cx, recv)?;
                        let argl = self.list_of(cx, args)?;
                        return Ok(format!(
                            "(call $str_{method} {r} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "strip" | "lstrip" | "rstrip" if args.len() == 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let chars = once[0].clone();
                        let mode = match method.as_str() {
                            "lstrip" => 1,
                            "rstrip" => 2,
                            _ => 0,
                        };
                        return Ok(format!(
                            "(call $str_stripc {r} {chars} (i32.const {mode}) {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "ljust" | "rjust" | "center" if (1..=2).contains(&args.len()) => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let w = once[0].clone();
                        let fill = match args.get(1) {
                            Some(_) => once[1].clone(),
                            None => "(global.get $NONE)".to_string(),
                        };
                        let kind = match method.as_str() {
                            "ljust" => 0,
                            "rjust" => 1,
                            _ => 2,
                        };
                        return Ok(format!(
                            "(call $str_just {r} (call $unbox {w}) {fill} (i32.const {kind}) {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "copy" if args.is_empty() => {
                        let r = self.value_expr(cx, recv)?;
                        let argl = self.list_of(cx, args)?;
                        return Ok(format!("(call $py_copy {r} {} {argl})", str_lit(method)));
                    }
                    "is_integer" if args.is_empty() => {
                        let r = self.value_expr(cx, recv)?;
                        let argl = self.list_of(cx, args)?;
                        return Ok(format!(
                            "(call $float_is_integer {r} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "bit_count" if args.is_empty() => {
                        let r = self.value_expr(cx, recv)?;
                        let argl = self.list_of(cx, args)?;
                        return Ok(format!(
                            "(call $int_bit_count {r} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "zfill" if args.len() == 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let w = once[0].clone();
                        return Ok(format!(
                            "(call $str_zfill {r} {w} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "split" if args.len() <= 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let sep = if args.len() == 1 {
                            once[0].clone()
                        } else {
                            "(global.get $NONE)".to_string()
                        };
                        return Ok(format!(
                            "(call $str_split {r} {sep} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "join" if args.len() == 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let it = format!("(call $as_seq {})", once[0].clone());
                        return Ok(format!(
                            "(call $str_join {r} {it} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    // count: element (list/tuple) or substring (str); find:
                    // substring (str); index: element/substring with ValueError.
                    "count" | "find" | "index" if args.len() == 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let sub = once[0].clone();
                        let helper = match method.as_str() {
                            "count" => "$py_count",
                            "find" => "$str_find",
                            _ => "$py_index_of",
                        };
                        return Ok(format!(
                            "(call {helper} {r} {sub} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    // in-place list methods.
                    "sort" | "reverse" if args.is_empty() => {
                        let r = self.value_expr(cx, recv)?;
                        let argl = self.list_of(cx, args)?;
                        let helper = if method == "sort" {
                            "$list_sort"
                        } else {
                            "$list_reverse"
                        };
                        return Ok(format!("(call {helper} {r} {} {argl})", str_lit(method)));
                    }
                    "extend" if args.len() == 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let it = once[0].clone();
                        return Ok(format!(
                            "(call $list_extend {r} {it} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "insert" if args.len() == 2 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let iv = once[0].clone();
                        let x = once[1].clone();
                        return Ok(format!(
                            "(call $list_insert {r} {iv} {x} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    // set algebra methods (accept any iterable).
                    "union"
                    | "intersection"
                    | "difference"
                    | "symmetric_difference"
                    | "issubset"
                    | "issuperset"
                    | "isdisjoint"
                    | "intersection_update"
                    | "symmetric_difference_update"
                    | "difference_update"
                        if args.len() == 1 =>
                    {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let o = once[0].clone();
                        let mode = match method.as_str() {
                            "union" => 0,
                            "intersection" => 1,
                            "symmetric_difference" => 2,
                            "difference" => 3,
                            "issubset" => 4,
                            "issuperset" => 5,
                            "isdisjoint" => 6,
                            "intersection_update" => 8,
                            "symmetric_difference_update" => 9,
                            _ => 10,
                        };
                        return Ok(format!(
                            "(call $set_method {r} {o} (i32.const {mode}) {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "union"
                    | "intersection"
                    | "difference"
                    | "update"
                    | "intersection_update"
                    | "difference_update"
                        if args.len() >= 2 =>
                    {
                        let r = self.value_expr(cx, recv)?;
                        let argl = self.list_of(cx, args)?;
                        return Ok(format!(
                            "(call $set_one_arg {r} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    // dict methods.
                    "update" if args.len() == 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let o = once[0].clone();
                        return Ok(format!(
                            "(call $dict_update {r} {o} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "clear" if args.is_empty() => {
                        let r = self.value_expr(cx, recv)?;
                        let argl = self.list_of(cx, args)?;
                        return Ok(format!("(call $dict_clear {r} {} {argl})", str_lit(method)));
                    }
                    "setdefault" if (1..=2).contains(&args.len()) => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let key = once[0].clone();
                        let default = if args.len() == 2 {
                            once[1].clone()
                        } else {
                            "(global.get $NONE)".to_string()
                        };
                        return Ok(format!(
                            "(call $dict_setdefault {r} {key} {default} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    // set methods: add / discard / remove.
                    "add" | "discard" | "remove" if args.len() == 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let v = once[0].clone();
                        let helper = match method.as_str() {
                            "add" => "$set_add",
                            "discard" => "$set_discard",
                            _ => "$set_remove",
                        };
                        return Ok(format!(
                            "(call {helper} {r} {v} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "isdigit" | "isalpha" if args.is_empty() => {
                        let r = self.value_expr(cx, recv)?;
                        let argl = self.list_of(cx, args)?;
                        let helper = if method == "isdigit" {
                            "$str_isdigit"
                        } else {
                            "$str_isalpha"
                        };
                        return Ok(format!("(call {helper} {r} {} {argl})", str_lit(method)));
                    }
                    "replace" if args.len() == 2 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let old = once[0].clone();
                        let new = once[1].clone();
                        return Ok(format!(
                            "(call $str_replace {r} {old} {new} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    "startswith" | "endswith" if args.len() == 1 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let p = once[0].clone();
                        let helper = if method == "startswith" {
                            "$str_starts"
                        } else {
                            "$str_ends"
                        };
                        return Ok(format!(
                            "(call {helper} {r} {p} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    // dict.get(key[, default]) — never raises.
                    "get" if (1..=2).contains(&args.len()) => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let key = once[0].clone();
                        let default = if args.len() == 2 {
                            once[1].clone()
                        } else {
                            "(global.get $NONE)".to_string()
                        };
                        return Ok(format!(
                            "(call $dict_get_default {r} {key} {default} {} {argl})",
                            str_lit(method)
                        ));
                    }
                    // dict.pop(key[, default]) and list.pop([index]).
                    "pop" if args.len() <= 2 => {
                        let r = self.value_expr(cx, recv)?;
                        let (once, argl) = self.args_once(cx, args)?;
                        let arg = if !args.is_empty() {
                            once[0].clone()
                        } else {
                            "(global.get $NONE)".to_string()
                        };
                        let default = if args.len() == 2 {
                            once[1].clone()
                        } else {
                            "(global.get $NONE)".to_string()
                        };
                        return Ok(format!(
                            "(call $py_pop {r} {arg} {default} (i32.const {}) {} {argl})",
                            args.len(),
                            str_lit(method)
                        ));
                    }
                    _ => {}
                }
                // dict.keys()/.values()/.items() — $dict_view falls back to
                // method dispatch for a non-dict, so a class may reuse the names.
                if args.is_empty()
                    && let Some(which) = match method.as_str() {
                        "keys" => Some(0),
                        "values" => Some(1),
                        "items" => Some(2),
                        _ => None,
                    }
                {
                    let r = self.value_expr(cx, recv)?;
                    let empty = self.list_of(cx, args)?;
                    return Ok(format!(
                        "(call $dict_view {r} (i32.const {which}) {} {empty})",
                        str_lit(method)
                    ));
                }
                // `.append(v)` is the list fast path; every other method is a
                // dynamic object dispatch.
                if method == "append" && args.len() == 1 {
                    let r = self.value_expr(cx, recv)?;
                    let v = self.value_expr(cx, &args[0])?;
                    Ok(format!("(call $list_append {r} {v})"))
                } else if let Some(&mid) = self.method_ids.get(method.as_str())
                    && args.len() <= self.max_method_arity()
                {
                    // A method some class defines: through the receiver's
                    // method table (`$mcallN`), no name and no argument list.
                    let r = self.value_expr(cx, recv)?;
                    let argv = self.arg_values(cx, args)?;
                    Ok(format!(
                        "(call $mcall{} {r} (i32.const {mid}){argv})",
                        args.len()
                    ))
                } else {
                    let r = self.value_expr(cx, recv)?;
                    let args_list = self.list_of(cx, args)?;
                    Ok(format!(
                        "(call $call_method {r} {} {args_list})",
                        str_lit(method)
                    ))
                }
            }
            ExprKind::Kwarg(..) => Err(CompileError::at_expr(
                e,
                "keyword arguments can only appear in a function call",
            )),
            ExprKind::Call(n, args) => {
                if n == "print" {
                    return Err(CompileError::at_expr(
                        e,
                        "print(...) can't be used inside an expression",
                    )
                    .with_kind(crate::error::ErrorKind::NotSupported));
                }
                if n == "super" {
                    return Err(CompileError::at_expr(
                        e,
                        "super() is only supported as super().method(...) in this subset",
                    )
                    .with_kind(crate::error::ErrorKind::NotSupported));
                }
                // Keyword arguments are bound only for user functions and the
                // few builtins that take one (`sorted(reverse=…, key=…)`).
                if args.iter().any(|a| matches!(a.kind, ExprKind::Kwarg(..)))
                    && !self.funcs.contains_key(n.as_str())
                    && n != "sorted"
                    && !(n == "sum"
                        && matches!(&args[..], [_, a] if matches!(&a.kind, ExprKind::Kwarg(k, _) if k == "start")))
                {
                    return Err(CompileError::at_expr(
                        e,
                        format!("keyword arguments aren't supported for '{n}'"),
                    )
                    .with_kind(crate::error::ErrorKind::Type));
                }
                // Class construction: `Cls(args)` builds an instance and runs
                // __init__ (which validates its own arity at runtime).
                if self.classes.contains_key(n.as_str()) {
                    // The class is named, so its `__init__` is known here:
                    // allocate, then call the typed entry directly. A wrong
                    // argument count is a compile error, with the native
                    // backend's words (it already refused these).
                    let init = self.resolve_method(n, "__init__");
                    let expect = init.as_ref().map_or(0, |(_, arity)| *arity);
                    let defaults = init
                        .as_ref()
                        .map(|(owner, _)| self.method_defaults_of(owner, "__init__"))
                        .unwrap_or_default();
                    if args.len() > expect || args.len() + defaults.len() < expect {
                        let takes = if defaults.is_empty() {
                            format!("{expect}")
                        } else {
                            format!("{} to {expect}", expect - defaults.len())
                        };
                        return Err(CompileError::at_expr(
                            e,
                            format!("{n}() takes {takes} argument(s), got {}", args.len()),
                        )
                        .with_kind(crate::error::ErrorKind::Type));
                    }
                    let Some((owner, _)) = init else {
                        return Ok(format!("(call $new_object (global.get $g_class_{n}))"));
                    };
                    let mut full = args.to_vec();
                    let required = expect - defaults.len();
                    full.extend_from_slice(&defaults[full.len() - required..]);
                    let argv = self.arg_values(cx, &full)?;
                    let t = cx.scratch_local(VAL);
                    return Ok(format!(
                        "(block (result (ref null any)) (local.set ${t} (call $new_object (global.get $g_class_{n}))) (drop (call $mt_{owner}___init__ (local.get ${t}){argv})) (local.get ${t}))"
                    ));
                }
                // Builtins with custom arity/codegen (user defs shadow them).
                if !self.funcs.contains_key(n.as_str()) {
                    match n.as_str() {
                        // isinstance(x, kind): the kinds are resolved here, at
                        // compile time; only the test on `x` runs.
                        "isinstance" => {
                            let kinds = crate::builtins::isinstance_kinds(args, |c| {
                                self.classes.contains_key(c)
                            })
                            .map_err(|m| {
                                CompileError::at_expr(e, m).with_kind(crate::error::ErrorKind::Type)
                            })?;
                            let x = self.value_expr(cx, &args[0])?;
                            let t = cx.scratch_local(VAL);
                            let v = format!("(local.get ${t})");
                            let test = |k: &crate::builtins::IsKind| -> String {
                                use crate::builtins::IsKind;
                                let rt = |ty: &str| format!("(ref.test (ref {ty}) {v})");
                                match k {
                                    IsKind::Class(c) => format!(
                                        "(call $isinstance_class {v} (global.get $g_class_{c}))"
                                    ),
                                    // bool is a subclass of int, as in CPython.
                                    IsKind::Builtin("int") => format!(
                                        "(i32.or (i32.or {} {}) {})",
                                        rt("i31"),
                                        rt("$INT"),
                                        rt("$BOOL")
                                    ),
                                    IsKind::Builtin("bool") => rt("$BOOL"),
                                    IsKind::Builtin("float") => rt("$FLOAT"),
                                    IsKind::Builtin("str") => format!("(call $is_str {v})"),
                                    IsKind::Builtin("list") => rt("$LIST"),
                                    IsKind::Builtin("tuple") => rt("$TUPLE"),
                                    IsKind::Builtin("set") => format!(
                                        "(i32.and {} (i32.eqz (call $is_frozen {v})))",
                                        rt("$SET")
                                    ),
                                    IsKind::Builtin("frozenset") => {
                                        format!("(call $is_frozen {v})")
                                    }
                                    IsKind::Builtin(_) => rt("$DICT"),
                                }
                            };
                            let any = kinds
                                .iter()
                                .map(test)
                                .reduce(|a, b| format!("(i32.or {a} {b})"))
                                .unwrap_or_else(|| "(i32.const 0)".into());
                            return Ok(format!(
                                "(block (result (ref null any)) (local.set ${t} {x}) (call $bool {any}))"
                            ));
                        }
                        // `range(...)` as a value materializes a list (the for
                        // statement and comprehensions use a counted loop).
                        "range" => {
                            let one = "(i32.const 1)".to_string();
                            let zero = "(i32.const 0)".to_string();
                            let (start, end, step) = match args.len() {
                                1 => (zero, self.i32_expr(cx, &args[0])?, one),
                                2 => (
                                    self.i32_expr(cx, &args[0])?,
                                    self.i32_expr(cx, &args[1])?,
                                    one,
                                ),
                                3 => (
                                    self.i32_expr(cx, &args[0])?,
                                    self.i32_expr(cx, &args[1])?,
                                    self.i32_expr(cx, &args[2])?,
                                ),
                                k => {
                                    return Err(CompileError::at_expr(
                                        e,
                                        format!("range() takes 1 to 3 arguments, got {k}"),
                                    )
                                    .with_kind(crate::error::ErrorKind::Type));
                                }
                            };
                            return Ok(format!("(call $range_list {start} {end} {step})"));
                        }
                        "iter" if args.len() == 1 => {
                            let x = self.value_expr(cx, &args[0])?;
                            return Ok(format!("(call $py_iter {x})"));
                        }
                        "next" if (1..=2).contains(&args.len()) => {
                            let x = self.value_expr(cx, &args[0])?;
                            let (d, has) = if args.len() == 2 {
                                (self.value_expr(cx, &args[1])?, 1)
                            } else {
                                ("(global.get $NONE)".to_string(), 0)
                            };
                            return Ok(format!("(call $py_next {x} {d} (i32.const {has}))"));
                        }
                        "enumerate" if (1..=2).contains(&args.len()) => {
                            let seq = format!("(call $as_seq {})", self.value_expr(cx, &args[0])?);
                            let start = if args.len() == 2 {
                                self.i32_expr(cx, &args[1])?
                            } else {
                                "(i32.const 0)".to_string()
                            };
                            return Ok(format!("(call $enumerate {seq} {start})"));
                        }
                        "zip" if args.len() == 2 => {
                            let a = format!("(call $as_seq {})", self.value_expr(cx, &args[0])?);
                            let b = format!("(call $as_seq {})", self.value_expr(cx, &args[1])?);
                            return Ok(format!("(call $zip2 {a} {b})"));
                        }
                        "sum" if args.len() == 1 || args.len() == 2 => {
                            let seq = format!("(call $as_seq {})", self.value_expr(cx, &args[0])?);
                            let start = match args.get(1) {
                                Some(a) => self.value_expr(cx, crate::ast::sum_start(a))?,
                                None => "(call $box (i32.const 0))".to_string(),
                            };
                            return Ok(format!("(call $py_sum {seq} {start})"));
                        }
                        // sorted(seq) / sorted(seq, reverse=<bool>) /
                        // sorted(seq, key=<name>) / both together, in either
                        // order. `key=` must name a known top-level `def`
                        // (exactly one required argument) or one of the few
                        // builtins that exist, arity-1, on BOTH backends —
                        // by the time this runs, fnval.rs has already ruled
                        // out any ambiguous binding, so the per-element call
                        // is always a direct call, same shape as any other
                        // resolved call.
                        "sorted" if (1..=3).contains(&args.len()) => {
                            let seq = format!("(call $as_seq {})", self.value_expr(cx, &args[0])?);
                            let mut rev_arg: Option<&Expr> = None;
                            let mut key_arg: Option<&Expr> = None;
                            for a in &args[1..] {
                                let ExprKind::Kwarg(k, v) = &a.kind else {
                                    return Err(CompileError::at_expr(
                                        e,
                                        "sorted()'s extra arguments must be reverse=... and/or key=...",
                                    ).with_kind(crate::error::ErrorKind::NotSupported));
                                };
                                match k.as_str() {
                                    "reverse" if rev_arg.is_none() => rev_arg = Some(v),
                                    "key" if key_arg.is_none() => key_arg = Some(v),
                                    "reverse" | "key" => {
                                        return Err(CompileError::at_expr(
                                            e,
                                            format!("sorted() got multiple values for '{k}='"),
                                        )
                                        .with_kind(crate::error::ErrorKind::Type));
                                    }
                                    other => {
                                        return Err(CompileError::at_expr(e, format!(
                                                "sorted() doesn't take a '{other}=' argument — only reverse= and key="
                                            ),
                                        ).with_kind(crate::error::ErrorKind::Type));
                                    }
                                }
                            }
                            let rev = match rev_arg {
                                Some(v) => {
                                    let vv = self.value_expr(cx, v)?;
                                    format!("(call $truthy {vv})")
                                }
                                None => "(i32.const 0)".to_string(),
                            };
                            let Some(key_expr) = key_arg else {
                                return Ok(format!("(call $py_sorted {seq} {rev})"));
                            };
                            let ExprKind::Name(key_name) = &key_expr.kind else {
                                return Err(CompileError::at_expr(
                                    e,
                                    "sorted()'s key= must be a plain function name, not an expression",
                                ).with_kind(crate::error::ErrorKind::NotSupported));
                            };
                            let seq_local = cx.scratch_local(VAL);
                            let n = cx.scratch_local("i32");
                            let pairs = cx.scratch_local("(ref null $ITEMS)");
                            let i = cx.scratch_local("i32");
                            let elem = cx.scratch_local(VAL);
                            let sorted_pairs = cx.scratch_local("(ref null $ITEMS)");
                            let result_items = cx.scratch_local("(ref null $ITEMS)");
                            let lbl1 = cx.fresh();
                            let lbl2 = cx.fresh();
                            let key_call = self.sorted_key_call(key_name, &elem, e.line)?;
                            let mut b = Body::new();
                            b.push(format!("(local.set ${seq_local} {seq})"));
                            b.push(format!(
                                "(local.set ${n} (call $py_len (local.get ${seq_local})))"
                            ));
                            b.push(format!(
                                "(local.set ${pairs} (array.new_default $ITEMS (local.get ${n})))"
                            ));
                            b.push(format!("(local.set ${i} (i32.const 0))"));
                            b.push(format!("(block $d{lbl1} (loop $l{lbl1}"));
                            b.push_in(
                                1,
                                format!(
                                    "(br_if $d{lbl1} (i32.ge_s (local.get ${i}) (local.get ${n})))"
                                ),
                            );
                            b.push_in(
                                1,
                                format!(
                                    "(local.set ${elem} (call $py_index (local.get ${seq_local}) (local.get ${i})))"
                                ),
                            );
                            b.push_in(
                                1,
                                format!(
                                    "(array.set $ITEMS (local.get ${pairs}) (local.get ${i}) (struct.new $TUPLE (i32.const 2) (array.new_fixed $ITEMS 2 {key_call} (local.get ${elem}))))"
                                ),
                            );
                            b.push_in(
                                1,
                                format!(
                                    "(local.set ${i} (i32.add (local.get ${i}) (i32.const 1)))"
                                ),
                            );
                            b.push_in(1, format!("(br $l{lbl1})))"));
                            b.push(format!(
                                "(local.set ${sorted_pairs} (call $py_sorted_by_key (local.get ${pairs}) {rev}))"
                            ));
                            b.push(format!(
                                "(local.set ${result_items} (array.new_default $ITEMS (local.get ${n})))"
                            ));
                            b.push(format!("(local.set ${i} (i32.const 0))"));
                            b.push(format!("(block $d{lbl2} (loop $l{lbl2}"));
                            b.push_in(
                                1,
                                format!(
                                    "(br_if $d{lbl2} (i32.ge_s (local.get ${i}) (local.get ${n})))"
                                ),
                            );
                            b.push_in(
                                1,
                                format!(
                                    "(array.set $ITEMS (local.get ${result_items}) (local.get ${i}) (array.get $ITEMS (struct.get $TUPLE 1 (ref.cast (ref $TUPLE) (array.get $ITEMS (local.get ${sorted_pairs}) (local.get ${i})))) (i32.const 1)))"
                                ),
                            );
                            b.push_in(
                                1,
                                format!(
                                    "(local.set ${i} (i32.add (local.get ${i}) (i32.const 1)))"
                                ),
                            );
                            b.push_in(1, format!("(br $l{lbl2})))"));
                            let mut s = String::new();
                            b.render(0, &mut s);
                            return Ok(format!(
                                "(block (result (ref null any))\n{s}(struct.new $LIST (local.get ${n}) (local.get ${result_items})))"
                            ));
                        }
                        "any" if args.len() == 1 => {
                            let seq = format!("(call $as_seq {})", self.value_expr(cx, &args[0])?);
                            return Ok(format!("(call $py_any {seq})"));
                        }
                        "all" if args.len() == 1 => {
                            let seq = format!("(call $as_seq {})", self.value_expr(cx, &args[0])?);
                            return Ok(format!("(call $py_all {seq})"));
                        }
                        // set() / set(iterable) (also the desugar target of set
                        // literals and set comprehensions).
                        "set" if args.len() <= 1 => {
                            let it = if args.len() == 1 {
                                format!("(call $as_seq {})", self.value_expr(cx, &args[0])?)
                            } else {
                                "(ref.null eq)".to_string()
                            };
                            return Ok(format!("(call $py_set {it})"));
                        }
                        "frozenset" if args.len() <= 1 => {
                            let it = if args.len() == 1 {
                                format!("(call $as_seq {})", self.value_expr(cx, &args[0])?)
                            } else {
                                "(ref.null eq)".to_string()
                            };
                            return Ok(format!("(call $freeze (call $py_set {it}))"));
                        }
                        // list() / list(iterable) and tuple() / tuple(iterable):
                        // materialize any iterable via the same len+index walk.
                        "list" | "tuple" if args.len() <= 1 => {
                            let it = if args.len() == 1 {
                                format!("(call $as_seq {})", self.value_expr(cx, &args[0])?)
                            } else {
                                "(ref.null eq)".to_string()
                            };
                            let h = if n == "list" { "$py_list" } else { "$py_tuple" };
                            return Ok(format!("(call {h} {it})"));
                        }
                        // dict() — empty mapping (the idiomatic spelling of `{}`).
                        // dict(arg) (copy/from-pairs) isn't supported yet.
                        "dict" if args.is_empty() => {
                            return Ok("(struct.new $DICT (i32.const 0) (array.new_fixed $ITEMS 0) (array.new_fixed $ITEMS 0))".to_string());
                        }
                        // format(value, "spec") — spec must be a string literal
                        // (always is, from an f-string `{x:spec}`).
                        "format" if args.len() == 2 => {
                            let v = self.value_expr(cx, &args[0])?;
                            let ExprKind::Str(spec) = &args[1].kind else {
                                return Err(CompileError::at_expr(
                                    e,
                                    "the format spec must be a string literal",
                                )
                                .with_kind(crate::error::ErrorKind::NotSupported));
                            };
                            let spec = spec.clone();
                            return self.format_value_wat(cx, &v, &spec, e.line);
                        }
                        // min/max: one iterable, or several positional args.
                        "min" | "max" if !args.is_empty() => {
                            let seq = if args.len() == 1 {
                                format!("(call $as_seq {})", self.value_expr(cx, &args[0])?)
                            } else {
                                self.list_of(cx, args)?
                            };
                            let h = if n == "min" { "$py_min" } else { "$py_max" };
                            return Ok(format!("(call {h} {seq})"));
                        }
                        "round" if (1..=2).contains(&args.len()) => {
                            let x = self.value_expr(cx, &args[0])?;
                            if args.len() == 2 {
                                let nd = self.i32_expr(cx, &args[1])?;
                                self.uses_decimal = true;
                                return Ok(format!("(call $py_round2 {x} {nd})"));
                            }
                            return Ok(format!("(call $py_round1 {x})"));
                        }
                        // Interactive-web builtins (Layer 1; see
                        // docs/INTERACTIVE_WEB.md). No-string for now: `flash`/
                        // `beep` are bare effects; `on_click(handler)` registers
                        // a zero-arg function (passed as its dispatch id) to run
                        // on the demo element's click. All return None.
                        "flash" if args.is_empty() => {
                            self.uses_dom = true;
                            return Ok(
                                "(block (result (ref null any)) (call $flash) (global.get $NONE))"
                                    .to_string(),
                            );
                        }
                        "beep" if args.is_empty() => {
                            self.uses_dom = true;
                            return Ok(
                                "(block (result (ref null any)) (call $beep) (global.get $NONE))"
                                    .to_string(),
                            );
                        }
                        "on_click" if args.len() == 1 => {
                            self.uses_dom = true;
                            let h = self.value_expr(cx, &args[0])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $on_click (call $unbox {h})) (global.get $NONE))"
                            ));
                        }
                        // Layer 3: string-argument capabilities. Each string is
                        // marshalled byte-by-byte to a JS-side arg stack via
                        // $marshal_str (WASM-GC strings aren't JS-readable), then
                        // the op consumes them. See docs/INTERACTIVE_WEB.md.
                        "set_attr" if args.len() == 3 => {
                            self.uses_dom_str = true;
                            let sel = self.value_expr(cx, &args[0])?;
                            let name = self.value_expr(cx, &args[1])?;
                            let val = self.value_expr(cx, &args[2])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {sel}) (call $marshal_str {name}) (call $marshal_str {val}) (call $dom_set_attr) (global.get $NONE))"
                            ));
                        }
                        // add_element(parent, tag, id): dynamic DOM/SVG creation —
                        // the enabling primitive for drawing surfaces and growing
                        // widgets. Three strings via the arg stack, like set_attr.
                        "add_element" if args.len() == 3 => {
                            self.uses_dom_str = true;
                            let parent = self.value_expr(cx, &args[0])?;
                            let tag = self.value_expr(cx, &args[1])?;
                            let id = self.value_expr(cx, &args[2])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {parent}) (call $marshal_str {tag}) (call $marshal_str {id}) (call $add_element) (global.get $NONE))"
                            ));
                        }
                        // pointer_x()/pointer_y(): the current event's pointer
                        // position, target-relative (host captures offsetX/Y at
                        // dispatch). Plain i32 reads, like seed().
                        "pointer_x" if args.is_empty() => {
                            self.uses_dom_str = true;
                            return Ok("(call $box (call $pointer_x))".to_string());
                        }
                        "pointer_y" if args.is_empty() => {
                            self.uses_dom_str = true;
                            return Ok("(call $box (call $pointer_y))".to_string());
                        }
                        "set_text" if args.len() == 2 => {
                            self.uses_dom_str = true;
                            let sel = self.value_expr(cx, &args[0])?;
                            let text = self.value_expr(cx, &args[1])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {sel}) (call $marshal_str {text}) (call $dom_set_text) (global.get $NONE))"
                            ));
                        }
                        // set_position(sel, x, y): the selector goes through the
                        // string arg stack; x/y ride the WASM stack as plain i32s.
                        "set_position" if args.len() == 3 => {
                            self.uses_dom_str = true;
                            let sel = self.value_expr(cx, &args[0])?;
                            let x = self.i32_expr(cx, &args[1])?;
                            let y = self.i32_expr(cx, &args[2])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {sel}) (call $set_position {x} {y}) (global.get $NONE))"
                            ));
                        }
                        "play_sound" if args.len() == 1 => {
                            self.uses_dom_str = true;
                            let name = self.value_expr(cx, &args[0])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {name}) (call $play_sound) (global.get $NONE))"
                            ));
                        }
                        // emit_html(html): marshal an HTML string to the host, which
                        // renders it inline (the rich-output / _repr_html_ channel,
                        // docs/RICH_OUTPUT.md). No-JS markup — injected via innerHTML.
                        "emit_html" if args.len() == 1 => {
                            self.uses_emit_html = true;
                            let html = self.value_expr(cx, &args[0])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {html}) (call $emit_html) (global.get $NONE))"
                            ));
                        }
                        // show(x): render x._repr_html_() as HTML if defined, else
                        // print it (the _repr_html_ protocol display; $show helper).
                        "show" if args.len() == 1 => {
                            self.uses_show = true;
                            self.uses_emit_html = true;
                            let v = self.value_expr(cx, &args[0])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $show {v}) (global.get $NONE))"
                            ));
                        }
                        // every(ms, handler): run a zero-arg handler repeatedly —
                        // the animation/game loop. State persists across ticks in
                        // module globals (the instance stays alive). Numeric args,
                        // so no string marshalling. See INTERACTIVE_WEB.md.
                        // on_frame(handler): the requestAnimationFrame game
                        // loop — once per displayed frame, pauses when hidden,
                        // never drifts or backlogs (unlike every(16)).
                        "on_frame" if args.len() == 1 => {
                            self.uses_dom = true; // handler dispatch
                            self.uses_timer = true;
                            let h = self.value_expr(cx, &args[0])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $on_frame (call $unbox {h})) (global.get $NONE))"
                            ));
                        }
                        "every" if args.len() == 2 => {
                            self.uses_dom = true; // handler dispatch
                            self.uses_timer = true;
                            let ms = self.i32_expr(cx, &args[0])?;
                            let h = self.value_expr(cx, &args[1])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $every {ms} (call $unbox {h})) (global.get $NONE))"
                            ));
                        }
                        // on_key(keyname, handler): run a handler when a specific
                        // key is pressed (e.g. "ArrowLeft") — keyboard for games.
                        // Reuses the forward string seam + dispatch.
                        "on_key" if args.len() == 2 => {
                            self.uses_dom = true; // handler dispatch
                            self.uses_dom_str = true; // key name string
                            let key = self.value_expr(cx, &args[0])?;
                            let h = self.value_expr(cx, &args[1])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {key}) (call $key_on (call $unbox {h})) (global.get $NONE))"
                            ));
                        }
                        // get_value(selector): read an element's value/text back
                        // into a string (reverse marshalling — JS fetches into a
                        // buffer, WASM pulls the bytes). See INTERACTIVE_WEB.md.
                        "get_value" if args.len() == 1 => {
                            self.uses_dom_str = true;
                            let sel = self.value_expr(cx, &args[0])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {sel}) (call $get_value))"
                            ));
                        }
                        // on(selector, event, handler): general event wiring.
                        "on" if args.len() == 3 => {
                            self.uses_dom = true; // handler dispatch
                            self.uses_dom_str = true; // selector/event strings
                            let sel = self.value_expr(cx, &args[0])?;
                            let ev = self.value_expr(cx, &args[1])?;
                            let h = self.value_expr(cx, &args[2])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {sel}) (call $marshal_str {ev}) (call $dom_on (call $unbox {h})) (global.get $NONE))"
                            ));
                        }
                        // seed() -> a host-provided per-attempt integer (the
                        // platform SEED capability): server-seeded freshness /
                        // reproducible variation. See ACTIVITY_INTERFACE.md.
                        "seed" if args.is_empty() => {
                            self.uses_seed = true;
                            return Ok("(call $box (call $seed))".to_string());
                        }
                        // read_temperature() -> degrees C from the host: the chip's
                        // own sensor on a board, a fixed stand-in elsewhere.
                        "read_temperature" if args.is_empty() => {
                            self.uses_temperature = true;
                            return Ok("(struct.new $FLOAT (call $read_temperature))".to_string());
                        }
                        // report(score, trace): the platform REPORT capability —
                        // push score + trace as strings; the host drains them as
                        // the authoritative outcome. See ACTIVITY_INTERFACE.md.
                        "report" if args.len() == 2 => {
                            self.uses_report = true;
                            let score = self.value_expr(cx, &args[0])?;
                            let trace = self.value_expr(cx, &args[1])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {trace}) (call $report (call $unbox_f64 {score})) (global.get $NONE))"
                            ));
                        }
                        // evidence(key, value): a structured observable for the ECD
                        // evidence model — both strings, accumulated by the host
                        // (many per run), distinct from the single summary report().
                        "evidence" if args.len() == 2 => {
                            self.uses_evidence = true;
                            let key = self.value_expr(cx, &args[0])?;
                            let val = self.value_expr(cx, &args[1])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {key}) (call $marshal_str {val}) (call $evidence) (global.get $NONE))"
                            ));
                        }
                        // set_field(key, value) / get_field(key): the platform
                        // FIELD storage capability (per-learner persistence);
                        // keys/values cross as marshalled strings.
                        "set_field" if args.len() == 2 => {
                            self.uses_fields = true;
                            let key = self.value_expr(cx, &args[0])?;
                            let val = self.value_expr(cx, &args[1])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {key}) (call $marshal_str {val}) (call $set_field) (global.get $NONE))"
                            ));
                        }
                        "get_field" if args.len() == 1 => {
                            self.uses_fields = true;
                            let key = self.value_expr(cx, &args[0])?;
                            return Ok(format!(
                                "(block (result (ref null any)) (call $marshal_str {key}) (call $get_field))"
                            ));
                        }
                        // input([prompt]) -> a line from stdin (newline
                        // stripped); a prompt is printed first.
                        // What `as e` sets `e` to.
                        crate::parser::ERROR_TEXT => {
                            self.uses_error_text = true;
                            let e = cx.errors.last().cloned().unwrap_or_default();
                            return Ok(format!(
                                "(call $error_text (ref.as_non_null (local.get ${e})))"
                            ));
                        }
                        "input" if args.len() <= 1 => {
                            self.uses_input = true;
                            if args.len() == 1 {
                                let p = self.value_expr(cx, &args[0])?;
                                return Ok(format!(
                                    "(block (result (ref null any)) (call $print_str (call $to_str {p})) (call $read_line))"
                                ));
                            }
                            return Ok("(call $read_line)".to_string());
                        }
                        // open(name[, mode]) -> a $FILE handle, or a trap
                        // (FileNotFoundError) if the host refuses the name.
                        // No try/except exists yet to catch it — same reason
                        // `with` doesn't need try/finally (see parser.rs's
                        // `with_stmt`): nothing can trap and keep running
                        // afterward regardless. `uses_files` is already
                        // decided (pass 1, `program_calls_open`), not set here.
                        "open" if args.len() == 1 || args.len() == 2 => {
                            let name = self.value_expr(cx, &args[0])?;
                            let mode = if args.len() == 2 {
                                self.value_expr(cx, &args[1])?
                            } else {
                                str_lit("r")
                            };
                            return Ok(format!("(call $file_open {name} {mode})"));
                        }
                        _ => {}
                    }
                }
                // User functions first (a `def len` shadows the builtin,
                // like Python); then the fixed-arity builtins.
                if !self.funcs.contains_key(n.as_str()) {
                    let builtin = match n.as_str() {
                        "len" => Some(("$py_len", 1, true)), // returns raw i32
                        "str" => Some(("$to_str", 1, false)),
                        "repr" => Some(("$repr_str", 1, false)),
                        "float" => Some(("$py_float", 1, false)),
                        "abs" => Some(("$py_abs", 1, false)),
                        "int" => Some(("$py_int", 1, false)),
                        "bool" => Some(("$py_bool", 1, false)),
                        _ => None,
                    };
                    if let Some((helper, arity, boxed_i32)) = builtin {
                        if args.len() != arity {
                            return Err(CompileError::at_expr(
                                e,
                                format!(
                                    "{n}() takes exactly {arity} argument{}",
                                    if arity == 1 { "" } else { "s" }
                                ),
                            )
                            .with_kind(crate::error::ErrorKind::Type));
                        }
                        let mut wat = format!("(call {helper}");
                        for a in args {
                            wat.push(' ');
                            wat.push_str(&self.value_expr(cx, a)?);
                        }
                        wat.push(')');
                        return Ok(if boxed_i32 {
                            format!("(call $box {wat})")
                        } else {
                            wat
                        });
                    }
                }
                let Some(&total) = self.funcs.get(n) else {
                    if self.from_random.contains(n.as_str()) {
                        return self.gen_random_call(cx, n, args, e.line);
                    }
                    // `from math import sqrt` makes the bare name callable.
                    // Checked AFTER user functions, so a `def sqrt` shadows
                    // the import, matching CPython's later-binding-wins.
                    if self.from_math.contains(n.as_str()) {
                        return self.gen_math_call(cx, n, args, e.line);
                    }
                    return Err(CompileError::at_expr(e, format!("unknown function '{n}'"))
                        .with_kind(crate::error::ErrorKind::Name)
                        .with_fact(self.unknown_name(cx, n, true)));
                };
                // Clone params/defaults so we can evaluate at the call site
                // without holding a borrow on self.
                let params = self.func_params.get(n).cloned().unwrap_or_default();
                let defaults = self.func_defaults.get(n).cloned().unwrap_or_default();
                let required = total - defaults.len();

                // Bind each parameter slot from positional args, then keyword
                // args, then defaults (in parameter order for the WASM call).
                let mut slots: Vec<Option<Expr>> = vec![None; total];
                let mut npos = 0usize;
                for a in args {
                    if let ExprKind::Kwarg(k, v) = &a.kind {
                        let Some(j) = params.iter().position(|p| p == k) else {
                            return Err(CompileError::at_expr(
                                e,
                                format!("{n}() got an unexpected keyword argument '{k}'"),
                            )
                            .with_kind(crate::error::ErrorKind::Type));
                        };
                        if slots[j].is_some() {
                            return Err(CompileError::at_expr(
                                e,
                                format!("{n}() got multiple values for argument '{k}'"),
                            )
                            .with_kind(crate::error::ErrorKind::Type));
                        }
                        slots[j] = Some((**v).clone());
                    } else {
                        if npos >= total {
                            return Err(CompileError::at_expr(
                                e,
                                format!("{n}() got too many positional arguments"),
                            )
                            .with_kind(crate::error::ErrorKind::Type)
                            .with_fact(Fact::TooManyArguments {
                                function: n.clone(),
                                max: total,
                            }));
                        }
                        slots[npos] = Some(a.clone());
                        npos += 1;
                    }
                }

                let preprs = self
                    .func_param_reprs
                    .get(n)
                    .cloned()
                    .unwrap_or_else(|| vec![Repr::Boxed; total]);
                let mut wat = format!("(call $f_{n}");
                for (j, slot) in slots.into_iter().enumerate() {
                    let bound = match slot {
                        Some(ex) => ex,
                        None if j >= required => defaults[j - required].clone(),
                        None => {
                            return Err(CompileError::at_expr(
                                e,
                                format!(
                                    "{n}() is missing a required argument '{}'",
                                    params.get(j).map(|s| s.as_str()).unwrap_or("?")
                                ),
                            )
                            .with_kind(crate::error::ErrorKind::Type)
                            .with_fact(Fact::MissingArgument {
                                function: n.clone(),
                                param: params.get(j).cloned().unwrap_or_default(),
                            }));
                        }
                    };
                    wat.push(' ');
                    let lowered = match preprs.get(j) {
                        Some(r @ (Repr::Int | Repr::Float)) => {
                            match self.scalar_expr(cx, &bound, *r) {
                                Some(sc) => sc,
                                None => {
                                    let boxed = self.value_expr(cx, &bound)?;
                                    match r {
                                        Repr::Int => format!("(call $unbox {boxed})"),
                                        _ => format!("(call $unbox_f64 {boxed})"),
                                    }
                                }
                            }
                        }
                        _ => self.value_expr(cx, &bound)?,
                    };
                    wat.push_str(&lowered);
                }
                wat.push(')');
                // A scalar return in this boxed context gets boxed here; the
                // scalar_expr Call arm consumes it raw instead.
                match self.func_ret_reprs.get(n) {
                    Some(Repr::Int) => Ok(format!("(call $box {wat})")),
                    Some(Repr::Float) => Ok(format!("(struct.new $FLOAT {wat})")),
                    _ => Ok(wat),
                }
            }
        }
    }

    /// Resolve `key=<name>` to a direct call on `(local.get $<elem_local>)`
    /// — either a user-defined top-level `def` taking exactly one argument,
    /// or one of the few builtins that exist, arity-1, on BOTH backends
    /// (`repr` doesn't exist natively yet, so it stays out of this list even
    /// though it's in the general one-arg builtin table above — "both
    /// targets or neither").
    fn sorted_key_call(&self, key_name: &str, elem_local: &str, line: usize) -> Result<String> {
        let elem = format!("(local.get ${elem_local})");
        if let Some(&total) = self.funcs.get(key_name) {
            if total != 1 {
                return Err(CompileError::at(
                    line,
                    "the key function must take exactly one argument",
                )
                .with_kind(crate::error::ErrorKind::Type));
            }
            let preprs = self
                .func_param_reprs
                .get(key_name)
                .cloned()
                .unwrap_or_else(|| vec![Repr::Boxed; 1]);
            let arg = match preprs.first() {
                Some(Repr::Int) => format!("(call $unbox {elem})"),
                Some(Repr::Float) => format!("(call $unbox_f64 {elem})"),
                _ => elem,
            };
            let call = format!("(call $f_{key_name} {arg})");
            return Ok(match self.func_ret_reprs.get(key_name) {
                Some(Repr::Int) => format!("(call $box {call})"),
                Some(Repr::Float) => format!("(struct.new $FLOAT {call})"),
                _ => call,
            });
        }
        let builtin = match key_name {
            "len" => Some(("$py_len", true)),
            "str" => Some(("$to_str", false)),
            "abs" => Some(("$py_abs", false)),
            "int" => Some(("$py_int", false)),
            "bool" => Some(("$py_bool", false)),
            "float" => Some(("$py_float", false)),
            _ => None,
        };
        if let Some((helper, boxed_i32)) = builtin {
            let call = format!("(call {helper} {elem})");
            return Ok(if boxed_i32 {
                format!("(call $box {call})")
            } else {
                call
            });
        }
        if key_name == "repr" {
            return Err(CompileError::at(
                line,
                "sorted()'s key=repr isn't supported (repr() doesn't exist on the native backend yet)",
            ).with_kind(crate::error::ErrorKind::NotSupported));
        }
        Err(CompileError::at(
            line,
            format!("unknown name '{key_name}' (define it with `{key_name} = ...` first)"),
        )
        .with_kind(crate::error::ErrorKind::Name))
    }

    /// Generate WAT producing the raw i32 of `e` — a constant directly,
    /// anything else via `$unbox`.
    fn i32_expr(&mut self, cx: &mut FuncCx, e: &Expr) -> Result<String> {
        if let Some(sc) = self.scalar_expr(cx, e, Repr::Int) {
            return Ok(sc);
        }
        if let Some(v) = const_int(e) {
            return match i32::try_from(v) {
                Ok(v32) => Ok(format!("(i32.const {v32})")),
                Err(_) => Err(CompileError::at_expr(
                    e,
                    format!(
                        "the number {v} is too big — whole numbers from -2147483648 to 2147483647 are supported for now"
                    ),
                ).with_kind(crate::error::ErrorKind::NotSupported)),
            };
        }
        Ok(format!("(call $unbox {})", self.value_expr(cx, e)?))
    }

    /// Generate WAT producing an i32 condition (0 = false). Comparisons and
    /// `not` skip the boxed-bool round-trip.
    fn cond_i32(&mut self, cx: &mut FuncCx, e: &Expr) -> Result<String> {
        match &e.kind {
            ExprKind::Bool(v) => Ok(format!("(i32.const {})", *v as i32)),
            ExprKind::Unary(UnOp::Not, inner) => {
                let c = self.cond_i32(cx, inner)?;
                Ok(format!("(i32.eqz {c})"))
            }
            ExprKind::Bin(op, a, b)
                if matches!(
                    op,
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                ) && self.scalar_cmp(cx, *op, a, b).is_some() =>
            {
                Ok(self.scalar_cmp(cx, *op, a, b).unwrap())
            }
            // In a condition, a comparison is the truth of its value: with an
            // instance on either side, the dunder (or reflected one) runs and
            // its result is tested ($cmp_cond); without, no boxing.
            ExprKind::Bin(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                a,
                b,
            ) => {
                let lhs = self.value_expr(cx, a)?;
                let rhs = self.value_expr(cx, b)?;
                Ok(format!(
                    "(call $cmp_cond {lhs} {rhs} (i32.const {}))",
                    cmp_code(*op)
                ))
            }
            ExprKind::Bin(BinOp::In, a, b) => {
                let item = self.value_expr(cx, a)?;
                let cont = self.value_expr(cx, b)?;
                Ok(format!("(call $py_in {item} {cont})"))
            }
            ExprKind::Bin(BinOp::NotIn, a, b) => {
                let item = self.value_expr(cx, a)?;
                let cont = self.value_expr(cx, b)?;
                Ok(format!("(i32.eqz (call $py_in {item} {cont}))"))
            }
            _ => {
                // A provably-Int expression is truthy iff nonzero — no boxing.
                if let Some(sc) = self.scalar_expr(cx, e, Repr::Int) {
                    return Ok(format!("(i32.ne {sc} (i32.const 0))"));
                }
                Ok(format!("(call $truthy {})", self.value_expr(cx, e)?))
            }
        }
    }

    /// A direct comparison when BOTH sides are provably numeric: Int/Int
    /// compares as i32, anything involving Float compares as f64 (ints
    /// convert exactly). Returns None when either side isn't provable —
    /// the caller falls back to the boxed helpers.
    fn scalar_cmp(&mut self, cx: &mut FuncCx, op: BinOp, a: &Expr, b: &Expr) -> Option<String> {
        let rets = cx.rets.clone();
        let look = |n: &str| {
            if cx.vars.contains_key(n) || cx.reprs.contains_key(n) {
                cx.reprs.get(n).copied()
            } else {
                cx.greprs.get(n).copied()
            }
        };
        let ra = infer_expr_repr(a, &look, &rets)?;
        let rb = infer_expr_repr(b, &look, &rets)?;
        if !matches!(ra, Repr::Int | Repr::Float) || !matches!(rb, Repr::Int | Repr::Float) {
            return None;
        }
        if ra == Repr::Int && rb == Repr::Int {
            let (x, y) = (
                self.scalar_expr(cx, a, Repr::Int)?,
                self.scalar_expr(cx, b, Repr::Int)?,
            );
            let w = match op {
                BinOp::Eq => "i32.eq",
                BinOp::Ne => "i32.ne",
                BinOp::Lt => "i32.lt_s",
                BinOp::Le => "i32.le_s",
                BinOp::Gt => "i32.gt_s",
                BinOp::Ge => "i32.ge_s",
                _ => return None,
            };
            return Some(format!("({w} {x} {y})"));
        }
        let (x, y) = (
            self.scalar_expr(cx, a, Repr::Float)?,
            self.scalar_expr(cx, b, Repr::Float)?,
        );
        let w = match op {
            BinOp::Eq => "f64.eq",
            BinOp::Ne => "f64.ne",
            BinOp::Lt => "f64.lt",
            BinOp::Le => "f64.le",
            BinOp::Gt => "f64.gt",
            BinOp::Ge => "f64.ge",
            _ => return None,
        };
        Some(format!("({w} {x} {y})"))
    }

    /// Emit `e` as a raw scalar of repr `want` (Int -> i32, Float -> f64),
    /// or None when any part isn't provable — callers fall back to the boxed
    /// path, which is always correct. Arithmetic stays CHECKED: +,-,* widen
    /// to i64 and narrow through $ck32 (OverflowError), //,% call the same
    /// $i32_floordiv/$i32_floormod the boxed path uses (ZeroDivisionError),
    /// and float / checks its divisor ($f_div). Same observable behavior,
    /// no boxing, no dynamic dispatch.
    fn scalar_expr(&mut self, cx: &mut FuncCx, e: &Expr, want: Repr) -> Option<String> {
        let rets = cx.rets.clone();
        let look = |n: &str| {
            if cx.vars.contains_key(n) || cx.reprs.contains_key(n) {
                cx.reprs.get(n).copied()
            } else {
                cx.greprs.get(n).copied()
            }
        };
        let r = infer_expr_repr(e, &look, &rets)?;
        if r != want && !(want == Repr::Float && r == Repr::Int) {
            return None;
        }
        match (&e.kind, want) {
            (ExprKind::Int(v), Repr::Int) => {
                let v32 = i32::try_from(*v).ok()?;
                Some(format!("(i32.const {v32})"))
            }
            (ExprKind::Int(v), Repr::Float) => Some(format!("(f64.const {})", *v as f64)),
            (ExprKind::Float(f), Repr::Float) => Some(format!("(f64.const {f})")),
            (ExprKind::Name(n), _) => {
                let (r, get) = if cx.vars.contains_key(n) || cx.reprs.contains_key(n.as_str()) {
                    (*cx.reprs.get(n.as_str())?, format!("(local.get ${n})"))
                } else {
                    (*cx.greprs.get(n.as_str())?, format!("(global.get $g_{n})"))
                };
                match (r, want) {
                    (Repr::Int, Repr::Int) | (Repr::Float, Repr::Float) => Some(get),
                    (Repr::Int, Repr::Float) => Some(format!("(f64.convert_i32_s {get})")),
                    _ => None,
                }
            }
            (ExprKind::Attr(obj, name), Repr::Float) if self.float_attrs.contains(name) => {
                // A float field: a raw f64, nothing allocated. No class has a
                // class variable of this name, so an unset field is simply
                // an AttributeError; the name literal is built only then.
                let o = self.value_expr(cx, obj).ok()?;
                match self.self_fslot(cx, obj, name) {
                    Some(f) => {
                        let t = cx.scratch_local("f64");
                        Some(format!(
                            "(block (result f64) (local.set ${t} (array.get $FITEMS (struct.get $OBJECT 2 (ref.cast (ref $OBJECT) {o})) (i32.const {f}))) (if (i64.eq (i64.reinterpret_f64 (local.get ${t})) (i64.const 0x7ff8dead00000000)) (then (call $raise_no_attr {o} {}))) (local.get ${t}))",
                            str_lit(name)
                        ))
                    }
                    None => Some(format!(
                        "(call $obj_getattr_f {o} (i32.const {}) {})",
                        self.attr_ids[name],
                        str_lit(name)
                    )),
                }
            }
            (ExprKind::Call(f, args), _) => {
                // A user function whose typed return matches: emit the raw
                // call (arg lowering happens in value_expr's Call arm — reuse
                // it by asking for the boxed form and unwrapping would double
                // the work, so lower here the same way).
                let ret = *cx.rets.get(f.as_str())?;
                if !(ret == want || (want == Repr::Float && ret == Repr::Int)) {
                    return None;
                }
                if args.iter().any(|a| matches!(a.kind, ExprKind::Kwarg(..))) {
                    return None; // kwarg reorder lives in the boxed path
                }
                let total = *self.funcs.get(f.as_str())?;
                let defaults = self
                    .func_defaults
                    .get(f.as_str())
                    .cloned()
                    .unwrap_or_default();
                if args.len() + defaults.len() < total || args.len() > total {
                    return None; // arity error: let the boxed path report it
                }
                let preprs = self
                    .func_param_reprs
                    .get(f.as_str())
                    .cloned()
                    .unwrap_or_else(|| vec![Repr::Boxed; total]);
                let mut wat = format!("(call $f_{f}");
                for j in 0..total {
                    let bound = if j < args.len() {
                        args[j].clone()
                    } else {
                        defaults[j - (total - defaults.len())].clone()
                    };
                    wat.push(' ');
                    let lowered = match preprs.get(j) {
                        Some(r2 @ (Repr::Int | Repr::Float)) => {
                            match self.scalar_expr(cx, &bound, *r2) {
                                Some(sc) => sc,
                                None => {
                                    let boxed = self.value_expr(cx, &bound).ok()?;
                                    match r2 {
                                        Repr::Int => format!("(call $unbox {boxed})"),
                                        _ => format!("(call $unbox_f64 {boxed})"),
                                    }
                                }
                            }
                        }
                        _ => self.value_expr(cx, &bound).ok()?,
                    };
                    wat.push_str(&lowered);
                }
                wat.push(')');
                if want == Repr::Float && ret == Repr::Int {
                    return Some(format!("(f64.convert_i32_s {wat})"));
                }
                Some(wat)
            }
            (ExprKind::Unary(UnOp::Neg, i), Repr::Int) => {
                let x = self.scalar_expr(cx, i, Repr::Int)?;
                Some(format!("(call $i_neg {x})"))
            }
            (ExprKind::Unary(UnOp::Neg, i), Repr::Float) => {
                let x = self.scalar_expr(cx, i, Repr::Float)?;
                Some(format!("(f64.neg {x})"))
            }
            // A typed `+` chain: the same checked i32 adds (or f64 adds) a
            // nested chain compiles to, through one scratch local.
            (ExprKind::Chain(BinOp::Add, parts, _), Repr::Int | Repr::Float) => {
                let mut steps = Vec::with_capacity(parts.len());
                for p in parts {
                    steps.push(self.scalar_expr(cx, p, want)?);
                }
                let wasm_ty = if want == Repr::Int { "i32" } else { "f64" };
                let t = cx.scratch_local(wasm_ty);
                let mut out = format!("(block (result {wasm_ty}) (local.set ${t} {})", steps[0]);
                for y in &steps[1..] {
                    let step = if want == Repr::Int {
                        format!(
                            "(call $ck32 (i64.add (i64.extend_i32_s (local.get ${t})) (i64.extend_i32_s {y})))"
                        )
                    } else {
                        format!("(f64.add (local.get ${t}) {y})")
                    };
                    out.push_str(&format!(" (local.set ${t} {step})"));
                }
                out.push_str(&format!(" (local.get ${t}))"));
                Some(out)
            }
            (ExprKind::Bin(op, a, b), Repr::Int) => {
                let x = self.scalar_expr(cx, a, Repr::Int)?;
                let y = self.scalar_expr(cx, b, Repr::Int)?;
                // +,-,* inline the i64 widen directly; $ck32 stays the one
                // call (the trap gate needs its operand twice — a helper is
                // cleaner than a scratch local per expression).
                let wide = match op.base() {
                    BinOp::Add | BinOp::IAdd => Some("i64.add"),
                    BinOp::Sub => Some("i64.sub"),
                    BinOp::Mul => Some("i64.mul"),
                    _ => None,
                };
                if let Some(w) = wide {
                    return Some(format!(
                        "(call $ck32 ({w} (i64.extend_i32_s {x}) (i64.extend_i32_s {y})))"
                    ));
                }
                // `x // 2**k` is an arithmetic shift and `x % 2**k` a mask:
                // both already round toward minus infinity, which is exactly
                // Python's floor (and the remainder takes the positive
                // divisor's sign). No zero check needed for a literal.
                if let (ExprKind::Int(d), BinOp::FloorDiv | BinOp::Mod) = (&b.kind, op)
                    && let Some(k) = pow2_shift(*d)
                {
                    return Some(if *op == BinOp::FloorDiv {
                        format!("(i32.shr_s {x} (i32.const {k}))")
                    } else {
                        format!("(i32.and {x} (i32.const {}))", (1i64 << k) - 1)
                    });
                }
                let f = match op {
                    BinOp::FloorDiv => {
                        self.uses_floordiv = true;
                        "$i32_floordiv"
                    }
                    BinOp::Mod => {
                        self.uses_floormod = true;
                        "$i32_floormod"
                    }
                    _ => return None,
                };
                Some(format!("(call {f} {x} {y})"))
            }
            (ExprKind::Bin(op, a, b), Repr::Float) => {
                let x = self.scalar_expr(cx, a, Repr::Float)?;
                let y = self.scalar_expr(cx, b, Repr::Float)?;
                match op {
                    BinOp::Add | BinOp::IAdd => Some(format!("(f64.add {x} {y})")),
                    BinOp::Sub => Some(format!("(f64.sub {x} {y})")),
                    BinOp::Mul => Some(format!("(f64.mul {x} {y})")),
                    BinOp::Div => Some(format!("(call $f_div {x} {y})")),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// A comparison's code for `$cmp_value` / `$cmp_cond`.
fn cmp_code(op: BinOp) -> i32 {
    match op {
        BinOp::Eq => 0,
        BinOp::Ne => 1,
        BinOp::Lt => 2,
        BinOp::Le => 3,
        BinOp::Gt => 4,
        BinOp::Ge => 5,
        _ => unreachable!("not a comparison"),
    }
}

/// The runtime helper for an ordered comparison (object-aware), or `None`
/// for operators handled elsewhere.
fn cmp_helper(op: BinOp) -> Option<&'static str> {
    Some(match op {
        BinOp::Lt => "$py_lt",
        BinOp::Le => "$py_le",
        BinOp::Gt => "$py_gt",
        BinOp::Ge => "$py_ge",
        _ => return None,
    })
}

fn emit_char(out: &mut Body, byte: u8) {
    out.push(format!("(call $write_char (i32.const {byte}))"));
}

/// Parse a (subset of the) Python format mini-language into
/// `(float_kind, precision, width, fill_char_code, align)` where align is
/// 0=left, 1=right, 2=center. Supports `[[fill]align][0][width][.prec][type]`
/// with type in `f F e E g G %` / `d` / `s` (or none). `float_kind` is 0
/// for a non-float format, else the character `decimal::format` takes: the
/// type itself, or `n` for a precision with no type (`f"{x:.3}"`, three
/// significant digits as in CPython, not three places).
pub(crate) fn parse_format_spec(
    spec: &str,
) -> std::result::Result<(i32, i32, i32, i32, i32), String> {
    let cs: Vec<char> = spec.chars().collect();
    let mut i = 0;
    let is_align = |c: char| matches!(c, '<' | '>' | '^');
    let mut fill = ' ';
    let mut align: Option<char> = None;
    if cs.len() >= 2 && is_align(cs[1]) {
        fill = cs[0];
        align = Some(cs[1]);
        i = 2;
    } else if !cs.is_empty() && is_align(cs[0]) {
        align = Some(cs[0]);
        i = 1;
    }
    // `0` zero-pad (right-aligns numbers, fills with '0').
    if i < cs.len() && cs[i] == '0' {
        if align.is_none() {
            align = Some('>');
            fill = '0';
        }
        i += 1;
    }
    let mut width = 0i32;
    while i < cs.len() && cs[i].is_ascii_digit() {
        width = width * 10 + (cs[i] as i32 - '0' as i32);
        i += 1;
    }
    let mut prec: Option<i32> = None;
    if i < cs.len() && cs[i] == '.' {
        i += 1;
        let start = i;
        let mut p = 0i32;
        while i < cs.len() && cs[i].is_ascii_digit() {
            p = p * 10 + (cs[i] as i32 - '0' as i32);
            i += 1;
        }
        if i == start {
            return Err("format precision needs a number after '.'".into());
        }
        prec = Some(p);
    }
    let mut ty = '\0';
    if i < cs.len() {
        ty = cs[i];
        i += 1;
    }
    if i != cs.len() {
        return Err(format!("unsupported format spec '{spec}'"));
    }
    if !matches!(
        ty,
        '\0' | 'f' | 'F' | 'e' | 'E' | 'g' | 'G' | '%' | 'd' | 's'
    ) {
        return Err(format!("unsupported format type '{ty}' in '{spec}'"));
    }
    let float_kind = match ty {
        'f' | 'F' | 'e' | 'E' | 'g' | 'G' | '%' => ty as i32,
        '\0' if prec.is_some() => 'n' as i32,
        _ => 0,
    };
    let is_float = float_kind != 0;
    // CPython's default precision is 6 for every float type.
    let prec_v = prec.unwrap_or(if is_float { 6 } else { 0 });
    let align_code = match align {
        Some('<') => 0,
        Some('^') => 2,
        Some('>') => 1,
        // Default: floats/`d` right-align; `s` left; a bare width with no type
        // is resolved at runtime by the value's type (code 3 = auto).
        _ if ty == 'd' || is_float => 1,
        _ if ty == 's' => 0,
        _ => 3,
    };
    Ok((float_kind, prec_v, width, fill as i32, align_code))
}

thread_local! {
    /// Per-compile string-literal intern table (compile is single-threaded;
    /// `generate` clears it on entry and drains it into quote-module imports
    /// at assembly). str_lit is called from Gen-less helper builders, which
    /// is why this is not a Gen field.
    static STR_LITS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A string literal as a VALUE: interned to an imported JS-string global
/// (the quote-module mechanism — the import NAME is the literal), read back
/// internalized so it lives in the (ref null any) universal value.
/// Are `$a` and `$b` two lists, or two tuples?
const SAME_SEQ: &str = "(i32.or (i32.and (ref.test (ref $LIST) (local.get $a)) (ref.test (ref $LIST) (local.get $b))) (i32.and (ref.test (ref $TUPLE) (local.get $a)) (ref.test (ref $TUPLE) (local.get $b))))";

/// The first thing a helper that would change a set does: a frozenset has
/// no such method, which the ordinary dispatch reports as CPython does.
const FROZEN_HAS_NO_SUCH_METHOD: &str = "(if (call $is_frozen (local.get $r)) (then (return (call $call_method (local.get $r) (local.get $name) (local.get $args)))))";

fn str_lit(s: &str) -> String {
    let idx = STR_LITS.with(|t| {
        let mut t = t.borrow_mut();
        if let Some(i) = t.iter().position(|x| x == s) {
            i
        } else {
            t.push(s.to_string());
            t.len() - 1
        }
    });
    format!("(struct.new $JSSTR (global.get $lit{idx}))")
}

/// WAT string-escape for an import name (literal text can hold anything).
fn wat_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for b in s.bytes() {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{b:02x}")),
        }
    }
    out
}

/// Constant value of an integer literal (handling unary minus), if it is one.
fn const_int(e: &Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Int(n) => Some(*n),
        ExprKind::Unary(UnOp::Neg, inner) => const_int(inner).map(|v| -v),
        _ => None,
    }
}

/// Constant value of a float literal (handling unary minus), if it is one.
fn const_float(e: &Expr) -> Option<f64> {
    match &e.kind {
        ExprKind::Float(f) => Some(*f),
        ExprKind::Unary(UnOp::Neg, inner) => const_float(inner).map(|v| -v),
        _ => None,
    }
}

/// Names phase 1 of the typed-slot tier must NOT type: loop variables
/// (gen_for/gen_foreach still bind boxed values) and comprehension variables
/// (comp_for stores boxed elements through the same local). Conservative
/// full-expression walk, so a comp nested anywhere still demotes its name.
fn collect_loop_and_comp_vars(body: &[Stmt], out: &mut std::collections::HashSet<String>) {
    fn expr(e: &Expr, out: &mut std::collections::HashSet<String>) {
        match &e.kind {
            ExprKind::ListComp { element, clauses } => {
                expr(element, out);
                clauses_vars(clauses, out);
            }
            ExprKind::SetComp { element, clauses } => {
                expr(element, out);
                clauses_vars(clauses, out);
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                expr(key, out);
                expr(value, out);
                clauses_vars(clauses, out);
            }
            ExprKind::Unary(_, i) => expr(i, out),
            ExprKind::Bin(_, a, b) => {
                expr(a, out);
                expr(b, out);
            }
            ExprKind::Chain(_, parts, _) => {
                for p in parts {
                    expr(p, out);
                }
            }
            ExprKind::Call(_, args) | ExprKind::List(args) | ExprKind::Tuple(args) => {
                for a in args {
                    expr(a, out);
                }
            }
            ExprKind::MethodCall(obj, _, args) => {
                expr(obj, out);
                for a in args {
                    expr(a, out);
                }
            }
            ExprKind::Dict(pairs) => {
                for (k, v) in pairs {
                    expr(k, out);
                    expr(v, out);
                }
            }
            ExprKind::Index(a, b) => {
                expr(a, out);
                expr(b, out);
            }
            ExprKind::Slice {
                obj,
                start,
                stop,
                step,
            } => {
                expr(obj, out);
                for o in [start, stop, step].into_iter().flatten() {
                    expr(o, out);
                }
            }
            ExprKind::Attr(a, _) | ExprKind::Kwarg(_, a) => expr(a, out),
            ExprKind::IfExp { cond, then, orelse } => {
                expr(cond, out);
                expr(then, out);
                expr(orelse, out);
            }
            _ => {}
        }
    }
    fn clauses_vars(clauses: &[CompClause], out: &mut std::collections::HashSet<String>) {
        for c in clauses {
            match c {
                CompClause::For { vars, iter } => {
                    for v in vars {
                        out.insert(v.clone());
                    }
                    expr(iter, out);
                }
                CompClause::If(e) => expr(e, out),
            }
        }
    }
    for st in body {
        match &st.kind {
            StmtKind::Assign(_, e) | StmtKind::AnnAssign { value: e, .. } | StmtKind::Expr(e) => {
                expr(e, out)
            }
            StmtKind::For {
                start,
                end,
                step,
                body,
                ..
            } => {
                // For-range counters are NOT demoted: gen_for binds the raw
                // hidden counter straight into a typed slot (the inference
                // joins the var at Int, matching the native emitter).
                expr(start, out);
                expr(end, out);
                expr(step, out);
                collect_loop_and_comp_vars(body, out);
            }
            StmtKind::ForEach {
                var,
                iterable,
                body,
            } => {
                out.insert(var.clone());
                expr(iterable, out);
                collect_loop_and_comp_vars(body, out);
            }
            StmtKind::While { cond, body } => {
                expr(cond, out);
                collect_loop_and_comp_vars(body, out);
            }
            StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
                for b in st.try_blocks() {
                    collect_loop_and_comp_vars(b, out);
                }
            }
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => {
                expr(cond, out);
                collect_loop_and_comp_vars(body, out);
                for (c, b) in elifs {
                    expr(c, out);
                    collect_loop_and_comp_vars(b, out);
                }
                if let Some(b) = else_body {
                    collect_loop_and_comp_vars(b, out);
                }
            }
            StmtKind::Return(Some(e)) => expr(e, out),
            StmtKind::SetIndex {
                target,
                index,
                value,
            } => {
                expr(target, out);
                expr(index, out);
                expr(value, out);
            }
            StmtKind::SetAttr { obj, value, .. } => {
                expr(obj, out);
                expr(value, out);
            }
            StmtKind::UnpackAssign { targets, value } => {
                for t in targets {
                    expr(t, out);
                }
                expr(value, out);
            }
            _ => {}
        }
    }
}

/// Every terminating path through `body` ends in `return <expr>` — the
/// precondition for giving a function a raw scalar wasm result. Bare
/// `return` and falling off the end both return None, which a scalar
/// result cannot represent, so they fail the check (the annotation then
/// simply doesn't type the signature; nothing is rejected).
fn all_paths_return(body: &[Stmt]) -> bool {
    match body.last() {
        Some(s) => match &s.kind {
            StmtKind::Return(v) => v.is_some(),
            StmtKind::If {
                body,
                elifs,
                else_body,
                ..
            } => {
                all_paths_return(body)
                    && elifs.iter().all(|(_, b)| all_paths_return(b))
                    && else_body.as_ref().is_some_and(|b| all_paths_return(b))
            }
            StmtKind::Try {
                body,
                handlers,
                else_body,
            } => {
                handlers.iter().all(|h| all_paths_return(&h.body))
                    && (all_paths_return(body) || all_paths_return(else_body))
            }
            StmtKind::TryFinally { body, .. } => all_paths_return(body),
            // The clause a `with` watches for errors with.
            StmtKind::Reraise => true,
            // Loops may run zero times; anything else doesn't return.
            _ => false,
        },
        None => false,
    }
}

/// A function body's locals by assignment: everything it assigns, minus the
/// names it declares `global`. Only for function bodies; at module level a
/// `global` statement changes nothing.
fn function_assigned(body: &[Stmt]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    collect_assigned(body, &mut out);
    for g in crate::hoist::declared_globals(body) {
        out.remove(&g);
    }
    out
}

/// Names assigned anywhere in a statement list (assignment targets and
/// for-loop variables) — Python's "assigned anywhere in the body = local".
fn collect_assigned(stmts: &[Stmt], out: &mut std::collections::HashSet<String>) {
    for s in stmts {
        match &s.kind {
            // AnnAssign binds a name exactly as Assign does. Omitting it here
            // meant an annotated local was registered only if some LATER plain
            // assignment happened to mention it — so `t: int = 0` followed by a
            // reassignment worked, while `t: int = 0` followed only by a read
            // failed with "unknown name". Found by compiling third-party code:
            // it blocked every program in the Alioth benchmark suite.
            StmtKind::Assign(name, _) | StmtKind::AnnAssign { name, .. } => {
                out.insert(name.clone());
            }
            StmtKind::For { var, body, .. } | StmtKind::ForEach { var, body, .. } => {
                out.insert(var.clone());
                collect_assigned(body, out);
            }
            StmtKind::UnpackAssign { targets, .. } => {
                for t in targets {
                    if let ExprKind::Name(n) = &t.kind {
                        out.insert(n.clone());
                    }
                }
            }
            StmtKind::SetIndex { .. } => {}
            StmtKind::While { body, .. } => collect_assigned(body, out),
            StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
                for b in s.try_blocks() {
                    collect_assigned(b, out);
                }
            }
            StmtKind::If {
                body,
                elifs,
                else_body,
                ..
            } => {
                collect_assigned(body, out);
                for (_, b) in elifs {
                    collect_assigned(b, out);
                }
                if let Some(b) = else_body {
                    collect_assigned(b, out);
                }
            }
            _ => {}
        }
    }
}

impl Gen {
    fn require_value(&self, cx: &FuncCx, e: &Expr, what: &str) -> Result<()> {
        match self.type_of(cx, e)? {
            Ty::Num | Ty::Value => Ok(()),
            Ty::Str => Err(CompileError::at_expr(
                e,
                format!("{what} needs to be a number, not text"),
            )
            .with_kind(crate::error::ErrorKind::Type)),
        }
    }

    /// The static type of `a op b` from the operands' types: the rule behind
    /// both a `Bin` and each step of a `Chain`. `e` is where a mistake points.
    #[allow(unused_variables)] // not every rule needs `cx`
    fn bin_type(&self, cx: &FuncCx, e: &Expr, op: &BinOp, ta: Ty, tb: Ty) -> Result<Ty> {
        match op.base() {
            // Equality, membership, and/or, and set operators accept any
            // mix (the result isn't a plain number).
            BinOp::Eq
            | BinOp::Ne
            | BinOp::Is
            | BinOp::IsNot
            | BinOp::And
            | BinOp::Or
            | BinOp::In
            | BinOp::NotIn
            | BinOp::BitOr
            | BinOp::BitAnd
            | BinOp::BitXor => Ok(Ty::Value),
            // `+` concatenates strings or adds numbers — never across
            // (only flagged when both sides are statically known).
            BinOp::Add | BinOp::IAdd => match (ta, tb) {
                (Ty::Str, Ty::Str) => Ok(Ty::Str),
                (Ty::Str, Ty::Num) | (Ty::Num, Ty::Str) => Err(CompileError::at_expr(
                    e,
                    "can't add text and a number together",
                )
                .with_kind(crate::error::ErrorKind::Type)),
                (Ty::Num, Ty::Num) => Ok(Ty::Num),
                _ => Ok(Ty::Value),
            },
            // `@` is matrix multiplication: no number or text has it,
            // so those are refused here, in the student's words.
            BinOp::MatMul => match (ta, tb) {
                (Ty::Num, Ty::Num) => Err(CompileError::at_expr(
                    e,
                    "`@` multiplies matrices (like numpy arrays), not plain numbers: use `*` to multiply numbers",
                )
                .with_kind(crate::error::ErrorKind::Type)),
                (Ty::Str, _) | (_, Ty::Str) => Err(CompileError::at_expr(
                    e,
                    "`@` multiplies matrices (like numpy arrays); it doesn't work on text",
                )
                .with_kind(crate::error::ErrorKind::Type)),
                _ => Ok(Ty::Value),
            },
            // `str * int` / `int * str` is repetition (result is text);
            // two strings can't be multiplied. List/tuple repetition is
            // dynamic (`Ty::Value`) and validated at runtime.
            BinOp::Mul => match (ta, tb) {
                (Ty::Str, Ty::Num) | (Ty::Num, Ty::Str) => Ok(Ty::Str),
                (Ty::Str, Ty::Str) => Err(CompileError::at_expr(
                    e,
                    "can't multiply one string by another",
                )
                .with_kind(crate::error::ErrorKind::Type)),
                (Ty::Num, Ty::Num) => Ok(Ty::Num),
                _ => Ok(Ty::Value),
            },
            // Two strings compare lexicographically, like CPython.
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                if ta == Ty::Str && tb == Ty::Str =>
            {
                Ok(Ty::Value)
            }
            // Text against a number, on the other hand, is a real
            // mistake and there is no answer we could give.
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                if ta == Ty::Str || tb == Ty::Str =>
            {
                Err(CompileError::at_expr(
                    e,
                    "can't compare text with a number — there's no way to say whether \
                     a word is bigger than 5",
                )
                .with_kind(crate::ErrorKind::Type))
            }
            _ => {
                if ta == Ty::Str || tb == Ty::Str {
                    Err(CompileError::at_expr(
                        e,
                        "this operator needs numbers on both sides",
                    )
                    .with_kind(crate::error::ErrorKind::Type))
                } else {
                    Ok(Ty::Num)
                }
            }
        }
    }

    /// Static type of an expression. This is a friendliness pass — it catches
    /// *definite* misuse (`5 - "a"`) at compile time; expressions involving
    /// variables or calls are `Value` (unknown) and dynamic misuse traps at
    /// run time until real runtime type errors land.
    fn type_of(&self, cx: &FuncCx, e: &Expr) -> Result<Ty> {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => Ok(Ty::Num),
            ExprKind::NoneLit => Ok(Ty::Value),
            ExprKind::Str(_) => Ok(Ty::Str),
            ExprKind::Unary(op, inner) => {
                let t = self.type_of(cx, inner)?;
                match op {
                    UnOp::Not => Ok(Ty::Num), // `not "x"` is a bool
                    UnOp::Neg | UnOp::Invert => match t {
                        Ty::Str => Err(CompileError::at_expr(
                            e,
                            "operator needs a number, not text",
                        )
                        .with_kind(crate::error::ErrorKind::Type)),
                        _ => Ok(Ty::Num),
                    },
                }
            }
            // Left to right, as the nested form would be typed: each step's
            // result meets the next operand, and a mistake points at that
            // step's operator.
            ExprKind::Chain(op, parts, ops) => {
                let mut acc = self.type_of(cx, &parts[0])?;
                for (p, at) in parts[1..].iter().zip(ops) {
                    let tb = self.type_of(cx, p)?;
                    let here = Expr {
                        kind: ExprKind::NoneLit,
                        line: at.0,
                        span: (0, 0),
                        full_span: (0, 0),
                    };
                    let step = Expr::chain_step(*op, here, p, *at, e.full_span.0);
                    acc = self.bin_type(cx, &step, op, acc, tb)?;
                }
                Ok(acc)
            }
            ExprKind::Bin(op, a, b) => {
                let (ta, tb) = (self.type_of(cx, a)?, self.type_of(cx, b)?);
                self.bin_type(cx, e, op, ta, tb)
            }
            ExprKind::Name(n) => {
                if cx.vars.contains_key(n) || self.is_global(n) {
                    Ok(Ty::Value)
                } else if self.funcs.contains_key(n) {
                    Err(CompileError::at_expr(
                        e,
                        format!("'{n}' is a function — call it with {n}(...)"),
                    )
                    .with_kind(crate::error::ErrorKind::NotSupported))
                } else {
                    Err(CompileError::at_expr(
                        e,
                        format!("unknown name '{n}' (define it with `{n} = ...` first)"),
                    )
                    .with_kind(crate::error::ErrorKind::Name)
                    .with_fact(self.unknown_name(cx, n, false)))
                }
            }
            ExprKind::Call(name, args) => {
                for (i, a) in args.iter().enumerate() {
                    // isinstance's kinds are names resolved at compile time
                    // (builtins::isinstance_kinds), never values.
                    if name == "isinstance" && i == 1 && !self.funcs.contains_key(name.as_str()) {
                        continue;
                    }
                    // `sorted(..., key=name)`'s key is a name REFERENCE
                    // resolved at the call site, not a value to type-check
                    // here — skip it so a builtin key like `len` (never a
                    // variable) doesn't get pre-rejected by the generic
                    // `Name` case above before `sorted`'s own lowering
                    // (which knows how to resolve it) ever runs.
                    if name == "sorted" && matches!(&a.kind, ExprKind::Kwarg(k, _) if k == "key") {
                        continue;
                    }
                    self.type_of(cx, a)?;
                }
                Ok(Ty::Value)
            }
            ExprKind::Kwarg(_, v) => {
                self.type_of(cx, v)?;
                Ok(Ty::Value)
            }
            ExprKind::List(elems) | ExprKind::Tuple(elems) => {
                for el in elems {
                    self.type_of(cx, el)?;
                }
                Ok(Ty::Value)
            }
            ExprKind::Attr(obj, _) => {
                // A module attribute (`math.pi`) isn't a value-attr read, and
                // a CLASS-NAME base (`Counter.limit`) resolves at compile
                // time — neither walks the base as a variable.
                let class_base = matches!(&obj.kind, ExprKind::Name(n)
                    if self.classes.contains_key(n) && !self.globals.contains(n));
                if !self.is_module_ref(cx, obj) && !class_base {
                    self.type_of(cx, obj)?;
                }
                Ok(Ty::Value)
            }
            ExprKind::Dict(entries) => {
                for (k, v) in entries {
                    self.type_of(cx, k)?;
                    self.type_of(cx, v)?;
                }
                Ok(Ty::Value)
            }
            ExprKind::Index(obj, idx) => {
                self.type_of(cx, obj)?;
                self.type_of(cx, idx)?;
                Ok(Ty::Value)
            }
            ExprKind::Slice {
                obj,
                start,
                stop,
                step,
            } => {
                self.type_of(cx, obj)?;
                for b in [start, stop, step].into_iter().flatten() {
                    self.type_of(cx, b)?;
                }
                Ok(Ty::Value)
            }
            // Comprehensions bind their own variables, which aren't in scope
            // here — checking happens during codegen where they're bound.
            ExprKind::ListComp { .. } | ExprKind::DictComp { .. } | ExprKind::SetComp { .. } => {
                Ok(Ty::Value)
            }
            ExprKind::IfExp { cond, then, orelse } => {
                self.type_of(cx, cond)?;
                self.type_of(cx, then)?;
                self.type_of(cx, orelse)?;
                Ok(Ty::Value)
            }
            ExprKind::MethodCall(recv, _, args) => {
                // A module receiver (`math`) isn't a value — don't type it.
                if !self.is_module_ref(cx, recv) {
                    self.type_of(cx, recv)?;
                }
                for a in args {
                    self.type_of(cx, a)?;
                }
                Ok(Ty::Value)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer::lex, parser::parse};

    fn compile(src: &str) -> Result<String> {
        generate(&parse(&lex(src).unwrap()).unwrap())
    }

    #[test]
    fn print_int_arithmetic() {
        let wat = compile("print(2 + 3 * 4)").unwrap();
        assert!(wat.contains("(export \"_start\")"));
        // All arithmetic dispatches at runtime: `+` might concatenate,
        // `*` might promote to float.
        assert!(wat.contains("(call $py_mul (ref.i31 (i32.const 3)) (ref.i31 (i32.const 4)))"));
        assert!(wat.contains("(call $py_add (ref.i31 (i32.const 2))"));
        assert!(wat.contains("(call $print_value"));
    }

    #[test]
    fn set_position_marshals_selector_and_passes_xy_as_i32() {
        let wat = compile(r##"set_position("#box", 120, 80)"##).unwrap();
        // The selector rides the string arg stack; x/y ride the WASM stack.
        assert!(
            wat.contains(
                r#"(import "env" "set_position" (func $set_position (param i32) (param i32)))"#
            ),
            "{wat}"
        );
        assert!(wat.contains("(call $marshal_str"), "{wat}");
        assert!(
            wat.contains("(call $set_position (i32.const 120) (i32.const 80))"),
            "{wat}"
        );
    }

    #[test]
    fn strings_are_js_strings() {
        // A string literal is an imported JS-string constant (the quote
        // module: the import NAME is the literal), wrapped in $JSSTR so
        // ref.test dispatch stays native GC.
        let wat = compile("x = \"hi\"\nprint(x)").unwrap();
        assert!(wat.contains("(type $JSSTR (struct (field (ref extern))))"));
        assert!(wat.contains(r#"(import "'" "hi" (global "#));
        assert!(wat.contains("(global.set $g_x (struct.new $JSSTR (global.get $lit"));
        assert!(wat.contains("(call $print_value (global.get $g_x))"));
    }

    #[test]
    fn string_equality_uses_py_eq() {
        let wat = compile("print(\"a\" == \"b\")").unwrap();
        assert!(wat.contains("(call $py_eq"));
        // In a condition its truth is tested with no boxed bool between
        // ($cmp_cond, which ends in $py_eq when neither side is an object).
        let wat = compile("if \"a\" == \"b\":\n    print(1)\n").unwrap();
        assert!(wat.contains("(if (call $cmp_cond"));
    }

    #[test]
    fn literal_type_misuse_is_a_compile_error() {
        assert!(
            compile("print(1 + \"a\")")
                .unwrap_err()
                .message
                .contains("can't add text and a number")
        );
        assert!(
            compile("print(\"a\" - 1)")
                .unwrap_err()
                .message
                .contains("numbers on both sides")
        );
        // "lexicographic: later" arrived — two strings compare like CPython.
        assert!(compile("print(\"a\" < \"b\")").is_ok());
        // Text against a number stays an error: there is no answer to give.
        assert!(
            compile("print(\"a\" < 1)")
                .unwrap_err()
                .message
                .contains("can't compare text with a number")
        );
        assert!(compile("for i in range(\"x\"):\n    print(i)\n").is_err());
    }

    #[test]
    fn variable_then_print() {
        let wat = compile("x = 5\nprint(x)").unwrap();
        // A provably-int module global is a raw i32 global now.
        assert!(wat.contains("(global $g_x (mut i32) (i32.const 0))"));
        assert!(wat.contains("(global.set $g_x (i32.const 5))"));
        assert!(wat.contains("(call $print_value (call $box (global.get $g_x)))"));
    }

    #[test]
    fn booleans_are_singletons_not_ints() {
        let wat = compile("x = True\nprint(x, False)").unwrap();
        assert!(wat.contains("(global.set $g_x (global.get $TRUE))"));
        assert!(wat.contains("(call $print_value (global.get $FALSE))"));
        // The runtime knows how to spell them.
        assert!(wat.contains("(type $BOOL (struct (field i8)))"));
    }

    #[test]
    fn big_literals_spill_to_int_struct() {
        let wat = compile("print(2147483647)").unwrap();
        assert!(wat.contains("(struct.new $INT (i32.const 2147483647))"));
        let wat = compile("print(5)").unwrap();
        assert!(wat.contains("(ref.i31 (i32.const 5))"));
    }

    #[test]
    fn start_returns_exit_code() {
        let wat = compile("print(1)").unwrap();
        assert!(wat.contains("(func $_start (export \"_start\") (result i32)"));
        assert!(wat.contains("(i32.const 0)\n  )"));
    }

    #[test]
    fn if_else_emits_branches() {
        let wat = compile("x = 3\nif x < 5:\n    print(1)\nelse:\n    print(2)\n").unwrap();
        // Comparison conditions skip the boxed-bool round-trip; the operands
        // stay boxed so a custom dunder could run.
        assert!(wat.contains("(if (i32.lt_s (global.get $g_x) (i32.const 5))"));
        assert!(wat.contains("(then"));
        assert!(wat.contains("(else"));
    }

    #[test]
    fn elif_chain_nests() {
        let src =
            "x = 2\nif x < 1:\n    print(1)\nelif x < 3:\n    print(2)\nelse:\n    print(3)\n";
        let wat = compile(src).unwrap();
        // Two conditions compile to two direct comparisons in _start.
        assert!(wat.contains("(if (i32.lt_s (global.get $g_x) (i32.const 1))"));
        assert!(wat.contains("(if (i32.lt_s (global.get $g_x) (i32.const 3))"));
    }

    #[test]
    fn for_loop_uses_raw_i32_counter() {
        let wat = compile("for i in range(3):\n    print(i)\n").unwrap();
        assert!(wat.contains("(global $g_i (mut i32) (i32.const 0))"));
        assert!(wat.contains("(local $.f0 i32)"));
        assert!(wat.contains("(local.set $.f0 (i32.const 0))"));
        assert!(wat.contains("(br_if $b0 (i32.ge_s (local.get $.f0) (i32.const 3)))"));
        // The Python-visible loop variable IS the raw counter now.
        assert!(wat.contains("(global.set $g_i (local.get $.f0))"));
        assert!(wat.contains("(local.set $.f0 (i32.add (local.get $.f0) (i32.const 1)))"));
    }

    #[test]
    fn for_loop_snapshots_nonconstant_end() {
        let wat = compile("n = 3\nfor i in range(0, n):\n    n = n + 1\n").unwrap();
        // The end bound is unboxed once into an i32 scratch local.
        assert!(wat.contains("(local $.t0 i32)"));
        assert!(wat.contains("(local.set $.t0 (global.get $g_n))"));
        assert!(wat.contains("(br_if $b0 (i32.ge_s (local.get $.f0) (local.get $.t0)))"));
    }

    #[test]
    fn nested_loops_get_unique_labels() {
        let src = "for i in range(2):\n    for j in range(2):\n        print(j)\n";
        let wat = compile(src).unwrap();
        assert!(wat.contains("$l0"));
        assert!(wat.contains("$l1"));
    }

    #[test]
    fn use_before_assignment_errors() {
        assert!(compile("print(x)").is_err());
    }

    #[test]
    fn codegen_errors_carry_lines() {
        let err = compile("x = 1\nprint(y)\n").unwrap_err();
        assert_eq!(err.line, Some(2));
        let err = compile("x = 1\n\nbreak\n").unwrap_err();
        assert_eq!(err.line, Some(3));
    }

    #[test]
    fn negative_step_counts_down() {
        let wat = compile("for i in range(5, 0, -1):\n    print(i)\n").unwrap();
        assert!(wat.contains("(i32.le_s (local.get $.f0) (i32.const 0))"));
        assert!(wat.contains("(i32.const -1)"));
    }

    #[test]
    fn zero_step_is_rejected() {
        assert!(compile("for i in range(0, 5, 0):\n    print(i)\n").is_err());
    }

    #[test]
    fn non_constant_step_is_rejected() {
        let err = compile("s = 1\nfor i in range(0, 5, s):\n    print(i)\n").unwrap_err();
        assert!(err.message.contains("step"));
    }

    #[test]
    fn while_emits_loop_with_negated_test() {
        let wat = compile("i = 3\nwhile i > 0:\n    i = i - 1\n").unwrap();
        assert!(wat.contains("(br_if $b0 (i32.eqz (i32.gt_s (global.get $g_i) (i32.const 0))))"));
        assert!(wat.contains("(br $l0)"));
    }

    #[test]
    fn break_and_continue_target_the_right_labels() {
        // In a for-loop, continue must reach the increment (the $c block),
        // and break must exit the whole loop (the $b block).
        let wat =
            compile("for i in range(3):\n    if i == 1:\n        continue\n    break\n").unwrap();
        assert!(wat.contains("(br $c0)"));
        assert!(wat.contains("(br $b0)"));
        // In a while, continue re-tests the condition (the loop head).
        let wat = compile("i = 0\nwhile i < 3:\n    i = i + 1\n    continue\n").unwrap();
        assert!(wat.contains("(br $l0)"));
    }

    #[test]
    fn break_continue_outside_loop_are_rejected() {
        assert!(
            compile("break\n")
                .unwrap_err()
                .message
                .contains("inside a loop")
        );
        assert!(
            compile("continue\n")
                .unwrap_err()
                .message
                .contains("inside a loop")
        );
        // ...including in an if that isn't inside a loop.
        assert!(compile("if 1:\n    break\n").is_err());
    }

    #[test]
    fn and_or_short_circuit_shape() {
        let wat = compile("print(2 and 1)").unwrap();
        assert!(wat.contains(
            "(if (result (ref null any)) (call $truthy (local.tee $.t0 (ref.i31 (i32.const 2)))) (then (ref.i31 (i32.const 1))) (else (local.get $.t0)))"
        ));
        let wat = compile("print(4 or 2)").unwrap();
        assert!(wat.contains("(then (local.get $.t0)) (else (ref.i31 (i32.const 2)))"));
    }

    #[test]
    fn power_of_two_divisors_are_shifts_and_masks() {
        assert_eq!(pow2_shift(2), Some(1));
        assert_eq!(pow2_shift(1024), Some(10));
        assert_eq!(pow2_shift(1 << 30), Some(30));
        for d in [-8, -1, 0, 1, 3, 6, 1 << 31] {
            assert_eq!(pow2_shift(d), None, "{d}");
        }
        let wat =
            compile("def f(a: int) -> int:\n    return a // 8 + a % 16\n\nprint(f(-7))").unwrap();
        assert!(
            wat.contains("(i32.shr_s (local.get $a) (i32.const 3))"),
            "{wat}"
        );
        assert!(wat.contains("(i32.and (local.get $a) (i32.const 15))"));
    }

    #[test]
    fn floordiv_and_mod_call_helpers() {
        let wat = compile("print(-7 // 2)\nprint(-7 % 2)").unwrap();
        assert!(
            wat.contains("(call $py_floordiv (ref.i31 (i32.const -7)) (ref.i31 (i32.const 2)))")
        );
        assert!(wat.contains("(call $py_mod (ref.i31 (i32.const -7)) (ref.i31 (i32.const 2)))"));
        // The dispatchers and their int helpers are both emitted.
        assert!(wat.contains("(func $py_floordiv"));
        assert!(wat.contains("(func $i32_floordiv"));
        assert!(wat.contains("(func $i32_floormod"));
    }

    #[test]
    fn math_spliced_only_when_used() {
        // Integer `**` provably never needs libm — no math, no memory.
        let wat = compile("print(2 ** 10)").unwrap();
        assert!(!wat.contains("$mw_"), "int pow must not splice math");
        assert!(!wat.contains("(memory"), "int pow must not add a memory");
        // A fractional exponent splices functions, memory, and tables.
        let wat = compile("print(2 ** 2.5)").unwrap();
        assert!(wat.contains("(func $mw_m_pow"));
        assert!(wat.contains(crate::math_wat::MATH_MEMORY));
        assert!(wat.contains("(data (i32.const 16384)"));
        // And adds NO capabilities: the math is pure computation.
        assert!(
            crate::capabilities(&wat)
                .iter()
                .all(|c| c.starts_with("write_"))
        );
    }

    #[test]
    fn helpers_omitted_when_unused() {
        let wat = compile("print(1 + 2)").unwrap();
        assert!(!wat.contains("$i32_floordiv"));
        assert!(!wat.contains("$i32_floormod"));
    }

    #[test]
    fn true_division_is_float() {
        let wat = compile("print(7 / 2)").unwrap();
        assert!(wat.contains("(call $py_div (ref.i31 (i32.const 7)) (ref.i31 (i32.const 2)))"));
        assert!(wat.contains("(type $FLOAT (struct (field f64)))"));
    }

    #[test]
    fn float_literals_fold_to_float_structs() {
        let wat = compile("x = 3.5\nprint(-2.5)").unwrap();
        assert!(wat.contains("(global.set $g_x (f64.const 3.5))"));
        assert!(wat.contains("(struct.new $FLOAT (f64.const -2.5))"));
    }

    #[test]
    fn range_rejects_decimals() {
        let err = compile("for i in range(2.5):\n    print(i)\n").unwrap_err();
        assert!(err.message.contains("whole numbers"));
    }

    #[test]
    fn out_of_range_literal_is_rejected() {
        assert!(compile("print(3000000000)").is_err());
        assert!(compile("print(-2147483649)").is_err());
        // The i32 boundary values themselves are fine.
        assert!(compile("print(2147483647)").is_ok());
        assert!(compile("print(-2147483648)").is_ok());
    }

    #[test]
    fn def_compiles_to_a_function() {
        let wat = compile("def add(a, b):\n    return a + b\nprint(add(2, 3))\n").unwrap();
        assert!(wat.contains(
            "(func $f_add (param $a (ref null any)) (param $b (ref null any)) (result (ref null any))"
        ));
        assert!(wat.contains("(call $f_add (ref.i31 (i32.const 2)) (ref.i31 (i32.const 3)))"));
        // Falling off the end returns None.
        assert!(wat.contains("(global.get $NONE)"));
    }

    #[test]
    fn function_locals_shadow_globals() {
        let wat = compile("x = 1\ndef f():\n    x = 2\n    return x\nprint(f(), x)\n").unwrap();
        // Global x exists; inside f, x is a local — and a provably-int one,
        // so the typed-slot tier gives it a raw i32 slot (boxed on return).
        assert!(wat.contains("(global $g_x (mut i32) (i32.const 0))"));
        assert!(wat.contains("(local $x i32)"));
        assert!(wat.contains("(local.set $x (i32.const 2))"));
        assert!(wat.contains("(return (call $box (local.get $x)))"));
    }

    #[test]
    fn def_error_cases() {
        // Arity mismatch is a compile error.
        let err = compile("def f(a):\n    return a\nprint(f(1, 2))\n").unwrap_err();
        assert!(err.message.contains("too many positional arguments"));
        // return at top level.
        assert!(
            compile("return 1\n")
                .unwrap_err()
                .message
                .contains("inside a function")
        );
        // Nested def.
        let err = compile("def f():\n    def g():\n        return 1\n    return 2\n").unwrap_err();
        assert!(err.message.contains("top level"));
        // Unknown function.
        assert!(
            compile("print(nope(1))\n")
                .unwrap_err()
                .message
                .contains("unknown function")
        );
        // Duplicate definition.
        assert!(
            compile("def f():\n    return 1\ndef f():\n    return 2\n")
                .unwrap_err()
                .message
                .contains("defined twice")
        );
        // Function used without calling.
        let err = compile("def f():\n    return 1\nprint(f + 1)\n").unwrap_err();
        assert!(err.message.contains("call it"));
    }

    #[test]
    fn chained_comparison_around_call_is_rejected() {
        // The guard fires in the parser (the middle operand would be cloned).
        let err = parse(&lex("def f():\n    return 2\nif 1 < f() < 3:\n    print(1)\n").unwrap())
            .unwrap_err();
        assert!(
            err.message
                .contains("chained comparisons around a function call")
        );
    }

    #[test]
    fn none_is_a_value() {
        let wat = compile("x = None\nprint(x == None)\n").unwrap();
        assert!(wat.contains("(global.set $g_x (global.get $NONE))"));
        assert!(wat.contains("(type $NONE_T (struct))"));
    }
}

#[cfg(test)]
mod dynamic_dom_tests {
    use super::*;
    use crate::{lexer::lex, parser::parse};

    fn compile(src: &str) -> String {
        generate(&parse(&lex(src).unwrap()).unwrap()).unwrap()
    }

    #[test]
    fn add_element_and_pointer_lower_to_host_imports() {
        let wat = compile(
            "def d():\n    add_element(\"#s\", \"circle\", \"dot\")\n    set_attr(\"#dot\", \"cx\", str(pointer_x()))\non(\"#s\", \"mousedown\", d)\n",
        );
        assert!(
            wat.contains(r#"(import "env" "add_element" (func $add_element))"#),
            "{wat}"
        );
        assert!(
            wat.contains(r#"(import "env" "pointer_x" (func $pointer_x (result i32)))"#),
            "{wat}"
        );
        assert!(wat.contains("(call $add_element)"), "{wat}");
        assert!(wat.contains("(call $box (call $pointer_x))"), "{wat}");
    }
}
