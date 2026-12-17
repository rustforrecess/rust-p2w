//! Step 5e: the WIT/PXC component converter's front half
//! (acornstem/LESSON_PLAYER.md, "The convertibility contract").
//!
//! Takes a program containing a stamped component instance and produces the
//! three generated inputs the native chain (`tools/componentize.sh`) builds
//! into a real Component-Model component:
//!
//! - **`python`** — the instance's def group, extracted VERBATIM by source
//!   lines (glass-box: the kid's own text is what compiles). The
//!   component-clean lint is the mechanical precondition, so the extract is
//!   self-contained by construction — a clean group can only reference
//!   itself and builtins.
//! - **`wit`** — the world: exports from the recorded API surface + param
//!   annotations; imports = exactly the host capabilities the group uses
//!   (plus `p2w-putc`, the runtime's own output seam).
//! - **`shim_c`** — the canonical-ABI shim: `cabi_realloc` (bump), import
//!   wrappers (p2w string Value → ptr/len; readers rebuild returned strings
//!   from the retptr), export wrappers (canonical params → p2w values,
//!   call per the def's BORROW MASK — borrowed strings released post-call —
//!   and release the result).
//!
//! Type mapping (as-built): `int -> s32` (the linear-memory runtime's int
//! width today — the spec's `s64` arrives when the value model widens),
//! `float -> f64`, `str -> string`, `list[T] -> list<T>` (nested, marshalled
//! by generated `mk_list_of_*` builders from the canonical `(ptr, len)`
//! layout). An API def with an unannotated or otherwise-unmappable param
//! stays INTERNAL (compiled, callable from exports, just not exported);
//! a def group that exports nothing is an error, not a silent empty world.

use crate::ast::{Expr, ExprKind, Stmt, StmtKind};
use crate::lint;

/// A host capability the converter knows how to carry across the component
/// boundary in v1: its builtin name, WIT declaration, and the C shim body
/// that unmarshals p2w Values (all args cross the LLVM seam BOXED — see the
/// `p2w_host_*` lowering) into canonical-ABI scalars.
struct Cap {
    name: &'static str,
    wit: &'static str,
    /// (canonical import C signature, wrapper body) — see `shim_c` assembly.
    c_import: &'static str,
    c_wrapper: &'static str,
}

const CAPS: &[Cap] = &[
    Cap {
        name: "set_text",
        wit: "set-text: func(selector: string, text: string);",
        c_import: "extern void imp_set_text(int sp, int sl, int tp, int tl);",
        c_wrapper: "void p2w_host_set_text(int sel, int txt) {\n  imp_set_text(p2w_str_ptr(sel), p2w_str_len(sel), p2w_str_ptr(txt), p2w_str_len(txt));\n}",
    },
    Cap {
        name: "set_attr",
        wit: "set-attr: func(selector: string, name: string, value: string);",
        c_import: "extern void imp_set_attr(int sp, int sl, int np, int nl, int vp, int vl);",
        c_wrapper: "void p2w_host_set_attr(int sel, int name, int val) {\n  imp_set_attr(p2w_str_ptr(sel), p2w_str_len(sel), p2w_str_ptr(name), p2w_str_len(name), p2w_str_ptr(val), p2w_str_len(val));\n}",
    },
    Cap {
        name: "set_position",
        wit: "set-position: func(selector: string, x: s32, y: s32);",
        c_import: "extern void imp_set_position(int sp, int sl, int x, int y);",
        c_wrapper: "void p2w_host_set_position(int sel, int x, int y) {\n  imp_set_position(p2w_str_ptr(sel), p2w_str_len(sel), p2w_unbox_int(x), p2w_unbox_int(y));\n}",
    },
    Cap {
        name: "set_field",
        wit: "set-field: func(key: string, value: string);",
        c_import: "extern void imp_set_field(int kp, int kl, int vp, int vl);",
        c_wrapper: "void p2w_host_set_field(int key, int val) {\n  imp_set_field(p2w_str_ptr(key), p2w_str_len(key), p2w_str_ptr(val), p2w_str_len(val));\n}",
    },
    Cap {
        name: "evidence",
        wit: "evidence: func(key: string, value: string);",
        c_import: "extern void imp_evidence(int kp, int kl, int vp, int vl);",
        c_wrapper: "void p2w_host_evidence(int key, int val) {\n  imp_evidence(p2w_str_ptr(key), p2w_str_len(key), p2w_str_ptr(val), p2w_str_len(val));\n}",
    },
    Cap {
        name: "add_element",
        wit: "add-element: func(parent: string, tag: string, id: string);",
        c_import: "extern void imp_add_element(int pp, int pl, int tp, int tl, int ip, int il);",
        c_wrapper: "void p2w_host_add_element(int parent, int tag, int id) {\n  imp_add_element(p2w_str_ptr(parent), p2w_str_len(parent), p2w_str_ptr(tag), p2w_str_len(tag), p2w_str_ptr(id), p2w_str_len(id));\n}",
    },
    // Readers: a canonical string RETURN flows host -> guest through a
    // retptr — jco lands the bytes in guest memory via our cabi_realloc and
    // writes [ptr, len] at the retarea; the wrapper copies them into an
    // OWNED p2w string (rc 1 — the LLVM caller releases it downstream).
    Cap {
        name: "get_field",
        wit: "get-field: func(key: string) -> string;",
        c_import: "extern void imp_get_field(int kp, int kl, int* ret);",
        c_wrapper: "static int gf_ret[2];\nint p2w_host_get_field(int key) {\n  imp_get_field(p2w_str_ptr(key), p2w_str_len(key), gf_ret);\n  return p2w_str((const unsigned char*)gf_ret[0], gf_ret[1]);\n}",
    },
    Cap {
        name: "get_value",
        wit: "get-value: func(selector: string) -> string;",
        c_import: "extern void imp_get_value(int sp, int sl, int* ret);",
        c_wrapper: "static int gv_ret[2];\nint p2w_host_get_value(int sel) {\n  imp_get_value(p2w_str_ptr(sel), p2w_str_len(sel), gv_ret);\n  return p2w_str((const unsigned char*)gv_ret[0], gv_ret[1]);\n}",
    },
    Cap {
        name: "pointer_x",
        wit: "pointer-x: func() -> s32;",
        c_import: "extern int imp_pointer_x(void);",
        c_wrapper: "int p2w_host_pointer_x(void) { return p2w_int(imp_pointer_x()); }",
    },
    Cap {
        name: "pointer_y",
        wit: "pointer-y: func() -> s32;",
        c_import: "extern int imp_pointer_y(void);",
        c_wrapper: "int p2w_host_pointer_y(void) { return p2w_int(imp_pointer_y()); }",
    },
];

/// Host builtins a component def may NOT use yet — callbacks need an event
/// bridge design (how does a host deliver events INTO a component?), and the
/// rest are app/activity-level, not component-level. The message names the
/// cap so the fix is obvious. Everything else non-cap (print, len, str, …)
/// compiles normally.
const UNSUPPORTED_CAPS: &[&str] = &[
    "on",
    "on_click",
    "on_key",
    "every",
    "on_frame",
    "play_sound",
    "beep",
    "flash",
    "seed",
    "read_temperature",
    "report",
    "emit_html",
    "show",
    "input",
];

/// A WIT type the converter can carry across the canonical ABI (from a
/// Python annotation): scalars plus (possibly nested) lists. `list[int]` ->
/// `List(S32)`, `list[list[int]]` -> `List(List(S32))`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WitType {
    S32,
    F64,
    Str,
    List(Box<WitType>),
}

impl WitType {
    /// The WIT surface syntax (`s32`, `f64`, `string`, `list<...>`).
    pub fn wit(&self) -> String {
        match self {
            WitType::S32 => "s32".to_string(),
            WitType::F64 => "f64".to_string(),
            WitType::Str => "string".to_string(),
            WitType::List(e) => format!("list<{}>", e.wit()),
        }
    }
    /// A C-identifier fragment for naming generated helpers (`s32`, `string`,
    /// `list_of_s32`, `list_of_list_of_s32`).
    fn c_frag(&self) -> String {
        match self {
            WitType::S32 => "s32".to_string(),
            WitType::F64 => "f64".to_string(),
            WitType::Str => "string".to_string(),
            WitType::List(e) => format!("list_of_{}", e.c_frag()),
        }
    }
    /// Crosses the LLVM seam BOXED (an i32 p2w Value) vs. unboxed. `int` and
    /// lists/strings are boxed i32; `float` is a raw double.
    fn is_double(&self) -> bool {
        matches!(self, WitType::F64)
    }
}

/// One exported function of the component: the recorded API name (`set`),
/// the def it binds to (`grid_set`), and the WIT-typed signature.
#[derive(Debug)]
pub struct WitExport {
    pub api_name: String,
    pub def_name: String,
    /// `(param name, wit type)`.
    pub params: Vec<(String, WitType)>,
    /// Per-param borrow mask under the emitted calling convention: `true` =
    /// the def BORROWS it (a non-escaping heap param), so the shim — the
    /// caller — must release the value it built AFTER the call; `false` =
    /// the def consumes it. Positional with `params`.
    pub param_borrowed: Vec<bool>,
    /// The annotated scalar return type, or `None` for a value-less export.
    pub result: Option<WitType>,
}

/// One event wiring the HOST must set up (LESSON_PLAYER.md step 5e-c): a
/// component is a WIT component with no DOM of its own, so a top-level
/// `on("#poll_a", "click", poll_vote_a)` is not component BEHAVIOR — it's an
/// instruction to the host. It becomes `(selector, event, handler-export)`:
/// the host listens for `event` on `selector` and calls the named no-arg
/// export. Reuses the delegated-stage-events model (match by `closest()` at
/// event time), just calling a component export instead of a Python closure.
#[derive(Debug, Clone, PartialEq)]
pub struct WitWiring {
    pub selector: String,
    /// The exported (kebab) handler name the host calls when the event fires.
    pub handler: String,
    pub event: String,
}

/// The converter's output: everything the native chain needs, plus the
/// surface lists for display.
#[derive(Debug)]
pub struct ComponentExtract {
    pub python: String,
    pub wit: String,
    pub shim_c: String,
    pub exports: Vec<WitExport>,
    /// Host capability builtin names the group uses (WIT imports).
    pub imports: Vec<&'static str>,
    /// Event wirings the host installs (see [`WitWiring`]); empty for a
    /// component with no top-level `on(...)` calls.
    pub wiring: Vec<WitWiring>,
    /// API defs kept internal (present but not exportable in v1), with why.
    pub skipped: Vec<(String, String)>,
}

impl ComponentExtract {
    /// The wiring manifest as JSON (`[{"selector","event","handler"}, …]`) —
    /// the sidecar the host reads to install DOM listeners. Hand-rolled to
    /// stay serde-free like the rest of the crate.
    pub fn wiring_json(&self) -> String {
        let mut s = String::from("[");
        for (i, w) in self.wiring.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "{{\"selector\":{},\"event\":{},\"handler\":{}}}",
                json_str(&w.selector),
                json_str(&w.event),
                json_str(&w.handler)
            ));
        }
        s.push(']');
        s
    }
}

/// Minimal JSON string escaping (quotes + backslashes + control chars we can
/// hit in a selector). No serde in this crate.
fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Convert one stamped instance. `instance` is the stamped id (`grid`,
/// `grid2`, …); `api` is the registry row's recorded API surface.
pub fn to_component(
    source: &str,
    instance: &str,
    api: &[String],
) -> Result<ComponentExtract, String> {
    let toks = crate::lexer::lex(source).map_err(|e| e.to_string())?;
    let stmts = crate::parser::parse(&toks).map_err(|e| e.to_string())?;

    let group = lint::component_group(&stmts, instance);
    if group.is_empty() {
        return Err(format!(
            "no defs named `{instance}_…` found — is `{instance}` the stamped instance id?"
        ));
    }

    // The component-clean lint is the conversion PRECONDITION, mechanically:
    // a clean group references only itself and builtins, so the extract
    // below is self-contained by construction.
    let unclean = lint::component_clean_warnings(&stmts, &group, instance);
    if !unclean.is_empty() {
        let mut msg = String::from("not component-clean — fix these first:\n");
        for (line, _span, m) in &unclean {
            msg.push_str(&format!("  line {line}: {m}\n"));
        }
        return Err(msg);
    }

    // Caps: collect what the group uses; refuse what v1 can't carry.
    let (imports, blocked) = scan_caps(&stmts, &group);
    if let Some((line, name)) = blocked {
        return Err(format!(
            "line {line}: `{name}` can't cross the component boundary yet — \
             v1 converts components that only use: {}",
            CAPS.iter().map(|c| c.name).collect::<Vec<_>>().join(", ")
        ));
    }

    let python = extract_group_source(source, &stmts, &group);

    // Export surface: annotated scalar/string API defs. Others stay internal.
    let mut exports = Vec::new();
    let mut skipped = Vec::new();
    for a in api {
        let def_name = format!("{instance}_{a}");
        let Some((params, param_types, return_type)) = find_def(&stmts, &def_name) else {
            skipped.push((a.clone(), "no such def in this instance".to_string()));
            continue;
        };
        let mask = crate::llvm::param_borrow_mask(&stmts, &def_name);
        match export_sig(a, &def_name, params, param_types, return_type, mask) {
            Ok(x) => exports.push(x),
            Err(why) => skipped.push((a.clone(), why)),
        }
    }
    // Event wiring (5e-c): top-level `on("#sel", "event", handler)` calls are
    // host instructions, not component behavior. Capture them as the wiring
    // manifest and AUTO-EXPORT each referenced no-arg handler def (it's in the
    // group, so it's already convertible — it just wasn't in the recorded
    // API). The host installs the listeners and calls the export on the event.
    let mut wiring = Vec::new();
    for (sel, event, handler) in scan_wiring(&stmts, &group) {
        if !exports.iter().any(|x| x.def_name == handler) {
            // A no-arg handler exports as `func()` — no annotations needed.
            let mask = crate::llvm::param_borrow_mask(&stmts, &handler);
            match export_sig(&handler, &handler, &[], &[], &None, mask) {
                Ok(x) => exports.push(x),
                Err(why) => {
                    skipped.push((handler.clone(), format!("event handler: {why}")));
                    continue;
                }
            }
        }
        wiring.push(WitWiring {
            selector: sel,
            event,
            handler: kebab(&handler),
        });
    }

    if exports.is_empty() {
        return Err(format!(
            "none of the API defs are exportable — annotate their parameters \
             (int / float / str) to give them WIT types. Skipped: {}",
            skipped
                .iter()
                .map(|(n, w)| format!("{n} ({w})"))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }

    let wit = wit_world(instance, &exports, &imports);
    let shim_c = shim_c(&exports, &imports);
    Ok(ComponentExtract {
        python,
        wit,
        shim_c,
        exports,
        imports,
        wiring,
        skipped,
    })
}

/// Top-level `on("#sel", "event", handler)` calls whose handler is a no-arg
/// def in this instance's group: returns `(selector, event, handler_def)` for
/// each. Only literal selector+event and a bare-name handler are captured — a
/// computed wiring can't be a static manifest, so it's left for the (self-
/// wiring) unsupported path. `on()` INSIDE a def body is not wiring; it's
/// self-wiring and still blocks via `scan_caps`.
fn scan_wiring(stmts: &[Stmt], group: &[String]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for s in stmts {
        let StmtKind::Expr(e) = &s.kind else { continue };
        let ExprKind::Call(f, args) = &e.kind else {
            continue;
        };
        if f != "on" || args.len() != 3 {
            continue;
        }
        let (ExprKind::Str(sel), ExprKind::Str(event), ExprKind::Name(handler)) =
            (&args[0].kind, &args[1].kind, &args[2].kind)
        else {
            continue;
        };
        if !group.contains(handler) {
            continue;
        }
        // Only no-arg handlers can be driven by a plain DOM event.
        if let Some((params, _, _)) = find_def(stmts, handler)
            && params.is_empty()
        {
            out.push((sel.clone(), event.clone(), handler.clone()));
        }
    }
    out
}

/// Walk the group defs' bodies collecting used capability names; the first
/// unsupported cap (with its line) blocks conversion.
fn scan_caps(stmts: &[Stmt], group: &[String]) -> (Vec<&'static str>, Option<(usize, String)>) {
    let mut used: Vec<&'static str> = Vec::new();
    let mut blocked: Option<(usize, String)> = None;
    for s in stmts {
        if let StmtKind::Def { name, body, .. } = &s.kind
            && group.contains(name)
        {
            scan_body(body, &mut used, &mut blocked);
        }
    }
    (used, blocked)
}

fn scan_body(stmts: &[Stmt], used: &mut Vec<&'static str>, blocked: &mut Option<(usize, String)>) {
    for s in stmts {
        lint::stmt_exprs(s, &mut |e| scan_expr(e, used, blocked));
        lint::for_each_child_block(s, |b, _| scan_body(b, used, blocked));
    }
}

fn scan_expr(e: &Expr, used: &mut Vec<&'static str>, blocked: &mut Option<(usize, String)>) {
    if let ExprKind::Call(f, _) = &e.kind {
        if let Some(cap) = CAPS.iter().find(|c| c.name == f) {
            if !used.contains(&cap.name) {
                used.push(cap.name);
            }
        } else if UNSUPPORTED_CAPS.contains(&f.as_str()) && blocked.is_none() {
            *blocked = Some((e.line, f.clone()));
        }
    }
    lint::each_child_expr(e, &mut |c| scan_expr(c, used, blocked));
}

/// Slice the group defs out of `source` by line span: each top-level group
/// def runs from its own line to the line before the next top-level
/// statement (or EOF), trailing blanks trimmed. Verbatim — the kid's text.
fn extract_group_source(source: &str, stmts: &[Stmt], group: &[String]) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = String::new();
    for (i, s) in stmts.iter().enumerate() {
        let StmtKind::Def { name, .. } = &s.kind else {
            continue;
        };
        if !group.contains(name) {
            continue;
        }
        let start = s.line.saturating_sub(1); // 1-based -> 0-based
        let end = stmts
            .get(i + 1)
            .map_or(lines.len(), |n| n.line.saturating_sub(1));
        let chunk = lines[start..end.min(lines.len())].join("\n");
        out.push_str(chunk.trim_end());
        out.push_str("\n\n");
    }
    out.trim_end().to_string() + "\n"
}

/// A def's callable surface: (params, per-param annotations, return
/// annotation), borrowed from the AST.
type DefSig<'a> = (&'a [String], &'a [Option<Expr>], &'a Option<Expr>);

fn find_def<'a>(stmts: &'a [Stmt], def_name: &str) -> Option<DefSig<'a>> {
    stmts.iter().find_map(|s| match &s.kind {
        StmtKind::Def {
            name,
            params,
            param_types,
            return_type,
            ..
        } if name == def_name => Some((params.as_slice(), param_types.as_slice(), return_type)),
        _ => None,
    })
}

/// The WIT type of an annotation, or `None` for anything the ABI can't carry
/// yet (bool needs an i1 story). `int`/`float`/`str` -> scalars;
/// `list[T]` (subscript of `list`) -> `List(wit_ty(T))`, nested.
fn wit_ty(ann: &Option<Expr>) -> Option<WitType> {
    let e = ann.as_ref()?;
    match &e.kind {
        ExprKind::Name(n) if n == "int" => Some(WitType::S32),
        ExprKind::Name(n) if n == "float" => Some(WitType::F64),
        ExprKind::Name(n) if n == "str" => Some(WitType::Str),
        // `list[T]` parses as a subscript of the name `list`.
        ExprKind::Index(base, elem) if matches!(&base.kind, ExprKind::Name(n) if n == "list") => {
            let inner = wit_ty(&Some((**elem).clone()))?;
            Some(WitType::List(Box::new(inner)))
        }
        _ => None,
    }
}

fn export_sig(
    api_name: &str,
    def_name: &str,
    params: &[String],
    param_types: &[Option<Expr>],
    return_type: &Option<Expr>,
    param_borrowed: Vec<bool>,
) -> Result<WitExport, String> {
    let mut sig = Vec::new();
    for (i, p) in params.iter().enumerate() {
        let ann: Option<Expr> = param_types.get(i).cloned().flatten();
        match wit_ty(&ann) {
            Some(t) => sig.push((p.clone(), t)),
            None => {
                return Err(format!(
                    "parameter `{p}` needs an int / float / str / list[...] annotation"
                ));
            }
        }
    }
    let result = match return_type {
        None => None,
        Some(_) => match wit_ty(return_type) {
            // A string / list return (any nesting) spills to the canonical
            // return area + cabi_post (see shim_c). The whole returned tree is
            // kept alive until cabi_post, so element bytes at every depth
            // survive the host's copy.
            Some(t) => Some(t),
            None => {
                return Err(
                    "the return annotation must be int / float / str / list[...]".to_string(),
                );
            }
        },
    };
    Ok(WitExport {
        api_name: api_name.to_string(),
        def_name: def_name.to_string(),
        params: sig,
        param_borrowed,
        result,
    })
}

fn kebab(name: &str) -> String {
    name.replace('_', "-")
}

/// Collect every `List(...)` subtype of `t` into `out`, INNER shapes first
/// and deduped — the order the shim emits `mk_list_of_*` builders so a nested
/// builder's dependency is already defined above it.
fn collect_list_types(t: &WitType, out: &mut Vec<WitType>) {
    if let WitType::List(elem) = t {
        collect_list_types(elem, out);
        if !out.contains(t) {
            out.push(t.clone());
        }
    }
}

/// The C expression that builds ONE p2w element value from the canonical list
/// buffer `a` (an `int*` over guest memory) at index `i`. Scalars stride one
/// slot; string/list elements stride two (a canonical `(ptr, len)` pair).
fn list_elem_expr(elem: &WitType) -> String {
    match elem {
        WitType::S32 => "p2w_int(a[i])".to_string(),
        WitType::F64 => "p2w_float(((double*)ptr)[i])".to_string(),
        WitType::Str => "p2w_str((const unsigned char*)a[i * 2], a[i * 2 + 1])".to_string(),
        WitType::List(_) => format!("mk_{}(a[i * 2], a[i * 2 + 1])", elem.c_frag()),
    }
}

/// The reverse of `list_elem_expr`: how a `lower_list_of_*` result builder
/// writes ONE p2w element `e` into the canonical buffer at index `i`.
/// Returns `(buffer C type, element stride bytes, alignment, write stmt)`.
/// Only scalar elements — flat list returns (nested returns are refused).
fn lower_list_elem(elem: &WitType) -> (&'static str, usize, usize, String) {
    match elem {
        WitType::S32 => ("int", 4, 4, "buf[i] = p2w_unbox_int(e);".to_string()),
        WitType::F64 => ("double", 8, 8, "buf[i] = p2w_unbox_float(e);".to_string()),
        // A string element is a canonical (ptr, len) pair pointing at the p2w
        // string's bytes — which stay valid because the owning list is only
        // freed in cabi_post, after the host has copied the result out.
        WitType::Str => (
            "int",
            8,
            4,
            "buf[i * 2] = p2w_str_ptr(e); buf[i * 2 + 1] = p2w_str_len(e);".to_string(),
        ),
        // A nested list element: recursively lower the inner list into its own
        // canonical buffer (it stays alive via the outer list until cabi_post),
        // then store its (ptr, len) pair.
        WitType::List(_) => (
            "int",
            8,
            4,
            format!(
                "int elen; buf[i * 2] = lower_{}(e, &elen); buf[i * 2 + 1] = elen;",
                elem.c_frag()
            ),
        ),
    }
}

/// WIT keywords and built-in type names — using one as an identifier needs
/// the explicit-identifier `%` prefix (`option: string` is a parse error,
/// `%option: string` is fine). Kids' param names hit these constantly
/// (`option`, `list`, `type`, `result`, …). Over-listing is harmless: `%` on
/// a non-keyword is still a legal identifier.
const WIT_KEYWORDS: &[&str] = &[
    "use",
    "type",
    "resource",
    "func",
    "record",
    "enum",
    "flags",
    "variant",
    "static",
    "interface",
    "world",
    "import",
    "export",
    "package",
    "include",
    "constructor",
    "as",
    "from",
    "with",
    "own",
    "borrow",
    "async",
    "option",
    "result",
    "list",
    "tuple",
    "string",
    "bool",
    "char",
    "future",
    "stream",
    "u8",
    "u16",
    "u32",
    "u64",
    "s8",
    "s16",
    "s32",
    "s64",
    "f32",
    "f64",
];

/// A name as a WIT identifier: kebab-cased, `%`-escaped if it collides with
/// a WIT keyword.
fn wit_ident(name: &str) -> String {
    let k = kebab(name);
    if WIT_KEYWORDS.contains(&k.as_str()) {
        format!("%{k}")
    } else {
        k
    }
}

/// The WIT world text. One `host` import interface carrying exactly the used
/// caps plus `p2w-putc` (the runtime's unconditional output seam), exports
/// from the API surface, and `live` — the RC oracle rides along so hosts can
/// assert live==0 like every other backend.
fn wit_world(instance: &str, exports: &[WitExport], imports: &[&'static str]) -> String {
    let mut w = String::from("package acorn:component;\n\ninterface host {\n");
    w.push_str("  p2w-putc: func(byte: s32);\n");
    for cap in CAPS {
        if imports.contains(&cap.name) {
            w.push_str("  ");
            w.push_str(cap.wit);
            w.push('\n');
        }
    }
    w.push_str("}\n\nworld ");
    w.push_str(&kebab(instance));
    w.push_str(" {\n  import host;\n");
    for x in exports {
        w.push_str("  export ");
        w.push_str(&wit_ident(&x.api_name));
        w.push_str(": func(");
        let ps: Vec<String> = x
            .params
            .iter()
            .map(|(n, t)| format!("{}: {}", wit_ident(n), t.wit()))
            .collect();
        w.push_str(&ps.join(", "));
        w.push(')');
        if let Some(r) = &x.result {
            w.push_str(&format!(" -> {}", r.wit()));
        }
        w.push_str(";\n");
    }
    w.push_str("  export live: func() -> s32;\n");
    // Teardown: frees the literal caches main's exit epilogue would have
    // freed (a resident component never runs main), resetting the slots so
    // the component stays usable. After dispose, live must be 0.
    w.push_str("  export dispose: func();\n}\n");
    w
}

/// The generated canonical-ABI shim. Layout: runtime externs, `cabi_realloc`
/// (bump — reset at each export entry; canonical params are consumed into
/// p2w values immediately), a stubbed `p2w_getc` (components have no stdin),
/// import wrappers, export wrappers.
fn shim_c(exports: &[WitExport], imports: &[&'static str]) -> String {
    let mut c = String::from(
        "/* generated by rust-p2w's component converter (LESSON_PLAYER.md step 5e) */\n\
         extern int p2w_int(int n);\n\
         extern int p2w_float(double x);\n\
         extern double p2w_unbox_float(int v);\n\
         extern int p2w_str(const unsigned char* p, int len);\n\
         extern int p2w_str_ptr(int v);\n\
         extern int p2w_str_len(int v);\n\
         extern int p2w_unbox_int(int v);\n\
         extern int p2w_list_new(void);\n\
         extern int p2w_list_append(int list, int v);\n\
         extern int p2w_len(int v);\n\
         extern int p2w_index(int list, int i);\n\
         extern void p2w_release(int v);\n\
         extern int p2w_live(void);\n\
         int p2w_getc(void) { return -1; } /* components have no stdin */\n\
         /* An error ends the component with a trap: its host gets the error and\n\
            can start a new instance. It controls nothing that must be made safe. */\n\
         void p2w_host_make_safe(void) { }\n\
         void p2w_host_stopped(void) { __builtin_trap(); }\n\
         /* nor files: open() finds nothing. The rest link because the runtime\n\
            closes a file when it is released. */\n\
         int p2w_host_file_open(const char* n, int nl, const char* m, int ml) {\n\
           (void)n; (void)nl; (void)m; (void)ml; return -1;\n\
         }\n\
         int p2w_host_file_readline(int h) { (void)h; return p2w_str((const unsigned char*)\"\", 0); }\n\
         int p2w_host_file_read(int h) { (void)h; return p2w_str((const unsigned char*)\"\", 0); }\n\
         void p2w_host_file_write(int h, const char* t, int n) { (void)h; (void)t; (void)n; }\n\
         void p2w_host_file_close(int h) { (void)h; }\n\n\
         /* canonical-ABI guest allocator: a bump over a static page, reset per\n\
            export call (lowered params are consumed into p2w values at entry) */\n\
         static unsigned char cabi_buf[65536];\n\
         static unsigned long cabi_off = 0;\n\
         __attribute__((export_name(\"cabi_realloc\")))\n\
         void* cabi_realloc(void* old, unsigned long old_size, unsigned long align, unsigned long size) {\n\
           (void)old; (void)old_size;\n\
           cabi_off = (cabi_off + align - 1) & ~(align - 1);\n\
           void* p = cabi_buf + cabi_off;\n\
           cabi_off += size;\n\
           return p;\n\
         }\n\n",
    );

    // p2w-putc always: the runtime's print path imports it.
    c.push_str(
        "__attribute__((import_module(\"acorn:component/host\"), import_name(\"p2w-putc\")))\n\
         extern void imp_putc(int byte);\n\
         void p2w_putc(int ch) { imp_putc(ch); }\n\n",
    );
    for cap in CAPS {
        if imports.contains(&cap.name) {
            c.push_str(&format!(
                "__attribute__((import_module(\"acorn:component/host\"), import_name(\"{}\")))\n",
                kebab(cap.name)
            ));
            c.push_str(cap.c_import);
            c.push('\n');
            c.push_str(cap.c_wrapper);
            c.push_str("\n\n");
        }
    }

    // List params cross as canonical `(ptr, len)` into guest memory (jco
    // lowers them via our cabi_realloc BEFORE the export runs). Generate one
    // `mk_list_of_*` builder per distinct list shape (inner shapes first, so
    // a nested builder can call the shape it depends on) that reads the
    // canonical layout and constructs an OWNED p2w list — p2w_list_append
    // transfers each element in, so nothing leaks.
    let mut list_types: Vec<WitType> = Vec::new();
    for x in exports {
        for (_, t) in &x.params {
            collect_list_types(t, &mut list_types);
        }
    }
    for lt in &list_types {
        let WitType::List(elem) = lt else { continue };
        let elem_expr = list_elem_expr(elem);
        c.push_str(&format!(
            "static int mk_{}(int ptr, int len) {{\n  \
               int lst = p2w_list_new();\n  int* a = (int*)ptr; (void)a;\n  \
               for (int i = 0; i < len; i++) p2w_list_append(lst, {elem_expr});\n  \
               return lst;\n}}\n\n",
            lt.c_frag()
        ));
    }

    // List RESULTS lower the other way: read a p2w list into a canonical
    // `(ptr, len)` buffer the host copies out. One `lower_list_of_*` per list
    // shape, inner shapes first (a nested builder calls the shape it holds).
    // The whole returned tree stays alive until cabi_post — string elements at
    // every depth point into it; numbers are copied by value.
    let mut result_lists: Vec<WitType> = Vec::new();
    for x in exports {
        if let Some(t) = &x.result {
            collect_list_types(t, &mut result_lists);
        }
    }
    for lt in &result_lists {
        let WitType::List(elem) = lt else { continue };
        let (buf_ty, stride, align, write) = lower_list_elem(elem);
        c.push_str(&format!(
            "static int lower_{}(int list, int* len_out) {{\n  \
               int len = p2w_unbox_int(p2w_len(list));\n  *len_out = len;\n  \
               {buf_ty}* buf = ({buf_ty}*)cabi_realloc(0, 0, {align}, len * {stride});\n  \
               for (int i = 0; i < len; i++) {{\n    int e = p2w_index(list, p2w_int(i));\n    {write}\n    p2w_release(e);\n  }}\n  \
               return (int)buf;\n}}\n\n",
            lt.c_frag(),
        ));
    }

    for x in exports {
        // The compiled def's C-visible signature: `int`-annotated params are
        // UNBOXED i32 (Repr::Int), `float` is a double, everything else
        // (string, list) is a boxed Value (i32).
        let ext_params: Vec<&str> = x
            .params
            .iter()
            .map(|(_, t)| if t.is_double() { "double" } else { "int" })
            .collect();
        let ret_c = if matches!(x.result, Some(WitType::F64)) {
            "double"
        } else {
            "int"
        };
        c.push_str(&format!(
            "extern {ret_c} u_{}({});\n",
            x.def_name,
            ext_params.join(", ")
        ));
        // The canonical export wrapper. String/list params bind to temps
        // because ownership is per-param (the def's borrow mask): an OWNED
        // param is consumed by the call, a BORROWED one stays ours — release
        // it after the call or it leaks once per call (the poll_bump lesson).
        let mut sig = Vec::new();
        let mut pre = String::new();
        let mut args = Vec::new();
        let mut post = String::new();
        for (i, (_, t)) in x.params.iter().enumerate() {
            let borrowed = x.param_borrowed.get(i).copied().unwrap_or(false);
            match t {
                WitType::Str => {
                    sig.push(format!("unsigned char* p{i}, int p{i}_len"));
                    pre.push_str(&format!("  int s{i} = p2w_str(p{i}, p{i}_len);\n"));
                    args.push(format!("s{i}"));
                    if borrowed {
                        post.push_str(&format!("  p2w_release(s{i});\n"));
                    }
                }
                WitType::List(_) => {
                    sig.push(format!("int p{i}, int p{i}_len"));
                    pre.push_str(&format!(
                        "  int s{i} = mk_{}(p{i}, p{i}_len);\n",
                        t.c_frag()
                    ));
                    args.push(format!("s{i}"));
                    if borrowed {
                        post.push_str(&format!("  p2w_release(s{i});\n"));
                    }
                }
                WitType::F64 => {
                    sig.push(format!("double p{i}"));
                    args.push(format!("p{i}"));
                }
                WitType::S32 => {
                    sig.push(format!("int p{i}"));
                    args.push(format!("p{i}"));
                }
            }
        }
        let kebab_name = kebab(&x.api_name);
        let call = format!("u_{}({})", x.def_name, args.join(", "));
        match &x.result {
            // A string result spills to a canonical return area: the export
            // returns a pointer to [ptr, len] over the p2w string's bytes, and
            // `cabi_post_<name>` (which the host calls after copying the
            // string out) releases the value. The bytes stay valid across that
            // window because the value is only released in cabi_post.
            Some(WitType::Str) => {
                c.push_str(&format!(
                    "static int {api}_ret[2];\nstatic int {api}_saved;\n\
                     __attribute__((export_name(\"{kebab}\")))\n\
                     int x_{api}({sig}) {{\n  cabi_off = 0;\n{pre}  int v = {call};\n{post}  \
                     {api}_saved = v;\n  {api}_ret[0] = p2w_str_ptr(v);\n  \
                     {api}_ret[1] = p2w_str_len(v);\n  return (int){api}_ret;\n}}\n\
                     __attribute__((export_name(\"cabi_post_{kebab}\")))\n\
                     void cabi_post_x_{api}(int ptr) {{ (void)ptr; p2w_release({api}_saved); }}\n\n",
                    api = x.api_name,
                    kebab = kebab_name,
                    sig = sig.join(", "),
                ));
            }
            // A (flat) list result: lower the p2w list into a canonical
            // (ptr, len) buffer via the generated lower_* helper, write it to
            // the return area, and free the list in cabi_post (string elements
            // point into it, so it must outlive the host's copy).
            Some(WitType::List(_)) => {
                let frag = x.result.as_ref().unwrap().c_frag();
                c.push_str(&format!(
                    "static int {api}_ret[2];\nstatic int {api}_saved;\n\
                     __attribute__((export_name(\"{kebab}\")))\n\
                     int x_{api}({sig}) {{\n  cabi_off = 0;\n{pre}  int v = {call};\n{post}  \
                     {api}_saved = v;\n  int {api}_len;\n  \
                     {api}_ret[0] = lower_{frag}(v, &{api}_len);\n  \
                     {api}_ret[1] = {api}_len;\n  return (int){api}_ret;\n}}\n\
                     __attribute__((export_name(\"cabi_post_{kebab}\")))\n\
                     void cabi_post_x_{api}(int ptr) {{ (void)ptr; p2w_release({api}_saved); }}\n\n",
                    api = x.api_name,
                    kebab = kebab_name,
                    sig = sig.join(", "),
                ));
            }
            Some(r) => {
                let rc = if r.is_double() { "double" } else { "int" };
                c.push_str(&format!(
                    "__attribute__((export_name(\"{kebab_name}\")))\n\
                     {rc} x_{}({}) {{\n  cabi_off = 0;\n{pre}  {rc} r = {call};\n{post}  return r;\n}}\n\n",
                    x.api_name,
                    sig.join(", "),
                ));
            }
            None => {
                c.push_str(&format!(
                    "__attribute__((export_name(\"{kebab_name}\")))\n\
                     void x_{}({}) {{\n  cabi_off = 0;\n{pre}  p2w_release({call});\n{post}}}\n\n",
                    x.api_name,
                    sig.join(", "),
                ));
            }
        }
    }

    c.push_str("__attribute__((export_name(\"live\")))\nint x_live(void) { return p2w_live(); }\n");
    c.push_str(
        "extern void p2w_dispose(void);\n\
         __attribute__((export_name(\"dispose\")))\nvoid x_dispose(void) { p2w_dispose(); }\n",
    );
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: &str = "def grid_set(row: int, col: int, value: str):\n    set_text(\"#grid_\" + str(row) + \"_\" + str(col), value)\n\ndef grid_show(data):\n    for r in range(len(data)):\n        for c in range(len(data[r])):\n            grid_set(r, c, str(data[r][c]))\n";

    fn api(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn grid_converts_with_set_exported_and_show_internal() {
        let x = to_component(GRID, "grid", &api(&["set", "show"])).expect("convert");
        // set is exported with WIT types from the annotations…
        assert_eq!(x.exports.len(), 1);
        assert_eq!(x.exports[0].api_name, "set");
        assert!(
            x.wit
                .contains("export set: func(row: s32, col: s32, value: string);"),
            "{}",
            x.wit
        );
        // …show stays internal (unannotated list param), named in `skipped`.
        assert_eq!(x.skipped.len(), 1);
        assert!(x.skipped[0].1.contains("annotation"), "{:?}", x.skipped);
        // Imports = exactly the used caps (+ putc, always).
        assert_eq!(x.imports, vec!["set_text"]);
        assert!(x.wit.contains("p2w-putc"), "{}", x.wit);
        assert!(
            x.wit.contains("set-text: func(selector: string"),
            "{}",
            x.wit
        );
        assert!(
            !x.wit.contains("set-attr"),
            "unused cap leaked in: {}",
            x.wit
        );
        // The extract is the verbatim def group and still compiles standalone.
        assert!(
            x.python.starts_with("def grid_set(row: int"),
            "{}",
            x.python
        );
        assert!(x.python.contains("def grid_show(data):"), "{}", x.python);
        crate::compile_to_wat(&x.python).expect("extract compiles standalone");
        // The shim wires the canonical shapes.
        assert!(x.shim_c.contains("export_name(\"set\")"), "{}", x.shim_c);
        assert!(
            x.shim_c.contains("int s2 = p2w_str(p2, p2_len);"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c.contains("p2w_release(u_grid_set(p0, p1, s2));"),
            "{}",
            x.shim_c
        );
        assert!(x.shim_c.contains("cabi_realloc"), "{}", x.shim_c);
        assert!(
            x.shim_c.contains("import_name(\"set-text\")"),
            "{}",
            x.shim_c
        );
        // The world is the instance, kebab-cased, with the RC oracle and the
        // resident-teardown export.
        assert!(x.wit.contains("world grid {"), "{}", x.wit);
        assert!(x.wit.contains("export live: func() -> s32;"), "{}", x.wit);
        assert!(x.wit.contains("export dispose: func();"), "{}", x.wit);
        assert!(
            x.shim_c.contains("export_name(\"dispose\")"),
            "{}",
            x.shim_c
        );
    }

    #[test]
    fn dispose_releases_and_resets_every_cache_slot() {
        // The emitted module carries p2w_dispose: for each literal-cache slot,
        // release THEN reset to 0 — so a resident component can prove live==0
        // at teardown and still keep working (next call re-interns).
        let toks = crate::lexer::lex(GRID).unwrap();
        let stmts = crate::parser::parse(&toks).unwrap();
        let ir = crate::llvm::emit_llvm_ir(&stmts, crate::llvm::Unwind::Tries).expect("emit");
        let dispose = ir
            .split("define void @p2w_dispose()")
            .nth(1)
            .expect("dispose emitted");
        let dispose = &dispose[..dispose.find('}').unwrap()];
        // GRID interns two literals ("#grid_" and "_") — both released + zeroed.
        assert_eq!(
            dispose.matches("call void @p2w_release").count(),
            2,
            "{dispose}"
        );
        assert_eq!(
            dispose.matches("store i32 0, ptr @").count(),
            2,
            "{dispose}"
        );
    }

    #[test]
    fn caps_are_in_lockstep_with_the_llvm_lowering() {
        // component::CAPS (WIT + shim) and llvm::HOST_CAPS (the lowering)
        // must agree exactly, or a cap converts on one side only.
        let here: Vec<&str> = CAPS.iter().map(|c| c.name).collect();
        let llvm: Vec<&str> = crate::llvm::HOST_CAPS.iter().map(|(n, _, _)| *n).collect();
        assert_eq!(here, llvm);
    }

    #[test]
    fn host_caps_lower_to_shim_symbols_in_the_ir() {
        let toks = crate::lexer::lex(GRID).unwrap();
        let stmts = crate::parser::parse(&toks).unwrap();
        let ir = crate::llvm::emit_llvm_ir(&stmts, crate::llvm::Unwind::Tries).expect("emit");
        // The call is a void call on the shim-resolved symbol…
        assert!(ir.contains("call void @p2w_host_set_text(i32"), "{ir}");
        // …declared in the runtime ABI header.
        assert!(
            ir.contains("declare void @p2w_host_set_text(i32, i32)"),
            "{ir}"
        );
    }

    #[test]
    fn list_params_export_and_the_shim_marshals_nested_lists() {
        // Grid's show, now annotated: list[list[int]] crosses as list<list<s32>>.
        let src = "def grid_set(row: int, col: int, value: str):\n    set_text(\"#grid_\" + str(row) + \"_\" + str(col), value)\n\ndef grid_show(data: list[list[int]]):\n    for r in range(len(data)):\n        for c in range(len(data[r])):\n            grid_set(r, c, str(data[r][c]))\n";
        let x = to_component(src, "grid", &api(&["set", "show"])).expect("convert");
        // Both defs export now — show is no longer internal.
        assert_eq!(x.exports.len(), 2, "{:?}", x.skipped);
        assert!(
            x.wit.contains("export show: func(data: list<list<s32>>);"),
            "{}",
            x.wit
        );
        // The shim emits the nested builders inner-first, and the outer one
        // calls the inner (dependency defined above it).
        let inner = x
            .shim_c
            .find("mk_list_of_s32(int ptr")
            .expect("inner builder");
        let outer = x
            .shim_c
            .find("mk_list_of_list_of_s32(int ptr")
            .expect("outer builder");
        assert!(
            inner < outer,
            "inner builder must precede outer:\n{}",
            x.shim_c
        );
        assert!(
            x.shim_c
                .contains("p2w_list_append(lst, mk_list_of_s32(a[i * 2], a[i * 2 + 1]))"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c.contains("p2w_list_append(lst, p2w_int(a[i]))"),
            "{}",
            x.shim_c
        );
        // The list param binds to a temp and (borrowed — data doesn't escape)
        // is released after the call.
        assert!(
            x.shim_c
                .contains("int s0 = mk_list_of_list_of_s32(p0, p0_len);"),
            "{}",
            x.shim_c
        );
    }

    #[test]
    fn flat_list_of_strings_marshals() {
        let src = "def tags_load(items: list[str]):\n    for t in items:\n        set_text(\"#tags\", t)\n";
        let x = to_component(src, "tags", &api(&["load"])).expect("convert");
        assert!(
            x.wit.contains("export load: func(items: list<string>);"),
            "{}",
            x.wit
        );
        assert!(
            x.shim_c.contains(
                "p2w_list_append(lst, p2w_str((const unsigned char*)a[i * 2], a[i * 2 + 1]))"
            ),
            "{}",
            x.shim_c
        );
    }

    #[test]
    fn top_level_on_becomes_a_wiring_manifest_with_exported_handlers() {
        // The full Poll shape, incl. its top-level wiring. bump is the api;
        // vote_a/vote_b are no-arg handlers referenced by on() — they get
        // auto-exported and the on() calls become the manifest.
        let src = "def poll_bump(option: str):\n    n = get_field(\"poll_\" + option)\n    if n == \"\":\n        n = \"0\"\n    set_field(\"poll_\" + option, str(int(n) + 1))\n\ndef poll_vote_a():\n    poll_bump(\"a\")\n\ndef poll_vote_b():\n    poll_bump(\"b\")\n\non(\"#poll_a\", \"click\", poll_vote_a)\non(\"#poll_b\", \"click\", poll_vote_b)\n";
        let x = to_component(src, "poll", &api(&["bump"])).expect("convert");
        // The manifest names host wirings, handler kebab-cased.
        assert_eq!(x.wiring.len(), 2, "{:?}", x.wiring);
        assert_eq!(
            x.wiring[0],
            WitWiring {
                selector: "#poll_a".into(),
                event: "click".into(),
                handler: "poll-vote-a".into(),
            }
        );
        assert!(
            x.wiring_json().contains(
                "{\"selector\":\"#poll_a\",\"event\":\"click\",\"handler\":\"poll-vote-a\"}"
            ),
            "{}",
            x.wiring_json()
        );
        // The handlers are now EXPORTS (no-arg funcs), alongside the api.
        // (`option` is a WIT keyword → %-escaped, the 5e-b fix.)
        assert!(
            x.wit.contains("export bump: func(%option: string);"),
            "{}",
            x.wit
        );
        assert!(x.wit.contains("export poll-vote-a: func();"), "{}", x.wit);
        assert!(x.wit.contains("export poll-vote-b: func();"), "{}", x.wit);
        // …and the shim wraps them (no-arg, result released).
        assert!(
            x.shim_c.contains("export_name(\"poll-vote-a\")"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c.contains("p2w_release(u_poll_vote_a());"),
            "{}",
            x.shim_c
        );
        // The wiring is NOT dragged into the component's own source.
        assert!(!x.python.contains("on("), "{}", x.python);
    }

    #[test]
    fn a_component_with_no_wiring_has_an_empty_manifest() {
        let x = to_component(GRID, "grid", &api(&["set", "show"])).expect("convert");
        assert!(x.wiring.is_empty());
        assert_eq!(x.wiring_json(), "[]");
    }

    #[test]
    fn unclean_groups_are_refused_with_the_lint_text() {
        let src = "def grid_set(v: str):\n    set_text(\"#msg\", v)\n";
        let err = to_component(src, "grid", &api(&["set"])).unwrap_err();
        assert!(err.contains("not component-clean"), "{err}");
        assert!(err.contains("#msg"), "{err}");
    }

    #[test]
    fn unsupported_caps_are_named() {
        let src = "def grid_set(v: str):\n    set_text(\"#grid_a\", v)\n    on_frame(grid_set)\n";
        let err = to_component(src, "grid", &api(&["set"])).unwrap_err();
        assert!(err.contains("`on_frame`"), "{err}");
        assert!(
            err.contains("can't cross the component boundary yet"),
            "{err}"
        );
    }

    #[test]
    fn all_api_defs_unexportable_is_an_error_naming_the_gaps() {
        let src = "def grid_show(data):\n    print(data)\n";
        let err = to_component(src, "grid", &api(&["show"])).unwrap_err();
        assert!(err.contains("annotate"), "{err}");
        assert!(err.contains("show"), "{err}");
    }

    #[test]
    fn reader_caps_convert_with_canonical_string_returns() {
        // The Poll shape: a def that READS host state (get_field) and writes
        // it back — the canonical-string-return machinery end to end.
        let src = "def poll_bump(option: str):\n    n = get_field(\"poll_\" + option)\n    if n == \"\":\n        n = \"0\"\n    set_field(\"poll_\" + option, str(int(n) + 1))\n    set_text(\"#poll_count_\" + option, str(int(n) + 1))\n";
        let x = to_component(src, "poll", &api(&["bump"])).expect("convert");
        assert!(
            x.wit.contains("get-field: func(key: string) -> string;"),
            "{}",
            x.wit
        );
        // The reader wrapper goes retptr -> owned p2w string…
        assert!(
            x.shim_c
                .contains("imp_get_field(p2w_str_ptr(key), p2w_str_len(key), gf_ret)"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c
                .contains("return p2w_str((const unsigned char*)gf_ret[0], gf_ret[1])"),
            "{}",
            x.shim_c
        );
        // …and the IR calls it as a VALUE (not void).
        let toks = crate::lexer::lex(src).unwrap();
        let stmts = crate::parser::parse(&toks).unwrap();
        let ir = crate::llvm::emit_llvm_ir(&stmts, crate::llvm::Unwind::Tries).expect("emit");
        assert!(ir.contains("call i32 @p2w_host_get_field(i32"), "{ir}");
        // poll_bump's `option` is BORROW-masked (it never escapes), so the
        // shim — the caller — must release the string it built, or one
        // string leaks per call (found by the live oracle under jco).
        assert_eq!(
            x.exports[0].param_borrowed,
            vec![true],
            "{:?}",
            x.exports[0]
        );
        assert!(
            x.shim_c.contains("p2w_release(poll_bump(s0));")
                || x.shim_c.contains("p2w_release(s0);"),
            "borrowed param must be released post-call:\n{}",
            x.shim_c
        );
        // pointer caps ride the same table: no-arg s32 readers.
        let draw = "def draw_dot():\n    add_element(\"#draw\", \"circle\", \"draw_d1\")\n    set_attr(\"#draw_d1\", \"cx\", str(pointer_x()))\n";
        let d = to_component(draw, "draw", &api(&["dot"])).expect("convert draw");
        assert!(d.wit.contains("pointer-x: func() -> s32;"), "{}", d.wit);
        assert!(
            d.wit
                .contains("add-element: func(parent: string, tag: string, id: string);"),
            "{}",
            d.wit
        );
    }

    #[test]
    fn scalar_and_string_returns_export() {
        let src = "def calc_area(w: int, h: int) -> int:\n    return w * h\n";
        let x = to_component(src, "calc", &api(&["area"])).expect("convert");
        assert!(
            x.wit.contains("export area: func(w: s32, h: s32) -> s32;"),
            "{}",
            x.wit
        );
        // A scalar-returning export returns the unboxed result — no release.
        assert!(
            x.shim_c.contains("int r = u_calc_area(p0, p1);"),
            "{}",
            x.shim_c
        );

        // A STRING return spills to the canonical return area + cabi_post.
        let s = "def calc_label(n: int) -> str:\n    return \"n=\" + str(n)\n";
        let x = to_component(s, "calc", &api(&["label"])).expect("convert");
        assert!(
            x.wit.contains("export label: func(n: s32) -> string;"),
            "{}",
            x.wit
        );
        // Return area holds [ptr, len] over the p2w string's bytes…
        assert!(
            x.shim_c.contains("label_ret[0] = p2w_str_ptr(v);"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c.contains("label_ret[1] = p2w_str_len(v);"),
            "{}",
            x.shim_c
        );
        assert!(x.shim_c.contains("return (int)label_ret;"), "{}", x.shim_c);
        // …and cabi_post frees the stashed value AFTER the host copies it out.
        assert!(
            x.shim_c.contains("export_name(\"cabi_post_label\")"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c.contains("p2w_release(label_saved);"),
            "{}",
            x.shim_c
        );

        // A non-list/str/scalar return annotation is still rejected.
        let bad = "def calc_it(n: int) -> bytes:\n    return n\n";
        let err = to_component(bad, "calc", &api(&["it"])).unwrap_err();
        assert!(err.contains("must be int / float / str / list"), "{err}");
    }

    #[test]
    fn nested_list_returns_lower_inner_first() {
        // `-> list[list[int]]` — the whole tree stays alive until cabi_post, so
        // inner buffers are safe. Builders emit inner-first (dependency order).
        let src = "def grid_rows(a: int, b: int) -> list[list[int]]:\n    return [[a], [b]]\n";
        let x = to_component(src, "grid", &api(&["rows"])).expect("convert");
        assert!(
            x.wit
                .contains("export rows: func(a: s32, b: s32) -> list<list<s32>>;"),
            "{}",
            x.wit
        );
        let inner = x
            .shim_c
            .find("lower_list_of_s32(int list")
            .expect("inner builder");
        let outer = x
            .shim_c
            .find("lower_list_of_list_of_s32(int list")
            .expect("outer builder");
        assert!(
            inner < outer,
            "inner builder must precede outer:\n{}",
            x.shim_c
        );
        // The outer builder lowers each inner list recursively.
        assert!(
            x.shim_c
                .contains("buf[i * 2] = lower_list_of_s32(e, &elen);"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c
                .contains("lower_list_of_list_of_s32(v, &rows_len);"),
            "{}",
            x.shim_c
        );
    }

    #[test]
    fn flat_list_returns_lower_to_canonical_buffers() {
        // A component that COMPUTES and returns a list — the compute-and-report
        // class extended to sequences.
        let src = "def stats_summary(a: int, b: int, c: int) -> list[int]:\n    return [a, b, c]\n";
        let x = to_component(src, "stats", &api(&["summary"])).expect("convert");
        assert!(
            x.wit
                .contains("export summary: func(a: s32, b: s32, c: s32) -> list<s32>;"),
            "{}",
            x.wit
        );
        // A lower_* builder reads the p2w list into a canonical (ptr, len) buffer…
        assert!(
            x.shim_c
                .contains("static int lower_list_of_s32(int list, int* len_out)"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c.contains("buf[i] = p2w_unbox_int(e);"),
            "{}",
            x.shim_c
        );
        // …the wrapper writes it to the return area and frees the list post-copy.
        assert!(
            x.shim_c.contains("lower_list_of_s32(v, &summary_len);"),
            "{}",
            x.shim_c
        );
        assert!(
            x.shim_c.contains("export_name(\"cabi_post_summary\")"),
            "{}",
            x.shim_c
        );

        // list<string> returns: elements point into the still-owned list.
        let s = "def tags_all() -> list[str]:\n    return [\"a\", \"b\"]\n";
        let x = to_component(s, "tags", &api(&["all"])).expect("convert");
        assert!(
            x.wit.contains("export all: func() -> list<string>;"),
            "{}",
            x.wit
        );
        assert!(
            x.shim_c
                .contains("buf[i * 2] = p2w_str_ptr(e); buf[i * 2 + 1] = p2w_str_len(e);"),
            "{}",
            x.shim_c
        );
    }
}
