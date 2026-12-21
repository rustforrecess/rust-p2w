//! Modules written in Python (`stdlib/*.py`), spliced into the program in the
//! shared front end, so every surface (WASM, native, the Stepper) runs the
//! same module code. Each file is also exactly what CPython imports when
//! `stdlib/` is on its path, so the two cannot drift (docs/UNITS.md, step 2).
//!
//! `from units import mm` or `import units` adds the module's statements to
//! the front of the program with every top-level name renamed to `units.mm`,
//! a name no program can write (as comprehension variables become `x.c1`).
//! The student's uses are rewritten to match: `mm(5)` and `units.mm(5)` both
//! become a call of `units.mm`. Everything is resolved here, at compile time,
//! so no name is looked up at runtime (SUBSET_POLICY.md, the bright line).
//!
//! Refused, each with a message: importing a name the module does not export
//! (missing, or private with a leading `_`), rebinding an imported name, and
//! `import` of a module inside a function.

use crate::ast::{Expr, ExprKind, Stmt, StmtKind};
use crate::error::{CompileError, ErrorKind};
use std::collections::{BTreeMap, BTreeSet};

/// Every Python-written module: the name a program imports, and its source.
/// `numpy` is our NumPy subset, kept in stdlib/ndarray.py so the file never
/// shadows real NumPy for CPython, which is its oracle.
pub(crate) const MODULES: &[(&str, &str)] = &[
    ("units", include_str!("../stdlib/units.py")),
    ("numpy", include_str!("../stdlib/ndarray.py")),
    ("robot", include_str!("../stdlib/robot.py")),
];

/// A module that is also a host module (`robot`): its file declares the host
/// table's names too, as stand-ins for CPython, and p2w takes those from the
/// host. Only the rest of the file is spliced; `import robot` and
/// `robot.set_motor(...)` stay host references.
fn host_of(module: &str) -> Option<&'static crate::hostmod::HostModule> {
    crate::hostmod::module(module)
}

fn is_host_name(module: &str, name: &str) -> bool {
    host_of(module).is_some_and(|h| {
        h.fns.iter().any(|f| f.name == name) || h.consts.iter().any(|c| c.name == name)
    })
}

/// Whether a top-level statement of `module`'s file defines a name its host
/// table provides (a stand-in p2w doesn't splice).
fn defines_host_name(module: &str, s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Def { name, .. }
        | StmtKind::Assign(name, _)
        | StmtKind::AnnAssign { name, .. } => is_host_name(module, name),
        _ => false,
    }
}

/// How a class is shown to the student: CPython's `__name__`, so a spliced
/// `units.Angle` displays as `Angle` (in error messages and the default
/// `<Angle object>`), while the internal name stays unique.
pub(crate) fn display_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Is `name` one the front end gave to spliced library code: a
/// Python-written module's (`units.mm`), the contracts module's
/// (`contracts.requires_failed`), or a prelude built-in's (`builtins.slice`)?
/// No program can write a dotted name, so none of these is the student's.
pub(crate) fn is_library_name(name: &str) -> bool {
    name.split_once('.').is_some_and(|(head, _)| {
        head == "contracts" || head == "builtins" || MODULES.iter().any(|(m, _)| *m == head)
    })
}

/// A top-level statement that defines spliced library code.
pub(crate) fn is_library_stmt(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Def { name, .. }
        | StmtKind::ClassDef { name, .. }
        | StmtKind::Assign(name, _)
        | StmtKind::AnnAssign { name, .. } => is_library_name(name),
        _ => false,
    }
}

fn source_of(module: &str) -> Option<&'static str> {
    MODULES.iter().find(|(n, _)| *n == module).map(|(_, s)| *s)
}

/// The names a module defines at top level, in source order.
pub(crate) fn top_level_names(stmts: &[Stmt]) -> Vec<String> {
    let mut out = Vec::new();
    for s in stmts {
        let n = match &s.kind {
            StmtKind::Def { name, .. } | StmtKind::ClassDef { name, .. } => Some(name.clone()),
            StmtKind::Assign(name, _) | StmtKind::AnnAssign { name, .. } => Some(name.clone()),
            _ => None,
        };
        if let Some(n) = n
            && !out.contains(&n)
        {
            out.push(n);
        }
    }
    out
}

/// Rename every reference in `stmts` (definitions, names, calls, class
/// bases, class-name attribute bases) through `map`.
pub(crate) fn rename(stmts: &mut [Stmt], map: &BTreeMap<String, String>) {
    for s in stmts.iter_mut() {
        match &mut s.kind {
            StmtKind::Def { name, .. }
            | StmtKind::Assign(name, _)
            | StmtKind::AnnAssign { name, .. } => {
                if let Some(to) = map.get(name.as_str()) {
                    *name = to.clone();
                }
            }
            StmtKind::ClassDef {
                name, base, mixin, ..
            } => {
                if let Some(to) = map.get(name.as_str()) {
                    *name = to.clone();
                }
                for b in [base, mixin].into_iter().flatten() {
                    if let Some(to) = map.get(b.as_str()) {
                        *b = to.clone();
                    }
                }
            }
            StmtKind::Global(names) => {
                for n in names.iter_mut() {
                    if let Some(to) = map.get(n.as_str()) {
                        *n = to.clone();
                    }
                }
            }
            _ => {}
        }
        crate::hoist::stmt_exprs_mut(s, &mut |e| rename_expr(e, map));
        crate::hoist::child_blocks_mut(s, &mut |b| rename(b, map));
    }
}

pub(crate) fn rename_expr(e: &mut Expr, map: &BTreeMap<String, String>) {
    crate::fnval::each_child_expr_mut(e, &mut |c| rename_expr(c, map));
    match &mut e.kind {
        ExprKind::Name(n) | ExprKind::Call(n, _) => {
            if let Some(to) = map.get(n.as_str()) {
                *n = to.clone();
            }
        }
        _ => {}
    }
}

/// `units.mm(5)` / `units.Distance` in student code -> the spliced names.
fn rewrite_module_refs(
    stmts: &mut [Stmt],
    module: &str,
    exported: &BTreeSet<String>,
) -> Result<(), CompileError> {
    let mut err = None;
    for s in stmts.iter_mut() {
        crate::hoist::stmt_exprs_mut(s, &mut |e| {
            if err.is_none()
                && let Err(x) = rewrite_ref_expr(e, module, exported)
            {
                err = Some(x);
            }
        });
        crate::hoist::child_blocks_mut(s, &mut |b| {
            if err.is_none()
                && let Err(x) = rewrite_module_refs(b, module, exported)
            {
                err = Some(x);
            }
        });
    }
    err.map_or(Ok(()), Err)
}

fn rewrite_ref_expr(
    e: &mut Expr,
    module: &str,
    exported: &BTreeSet<String>,
) -> Result<(), CompileError> {
    let mut err = None;
    crate::fnval::each_child_expr_mut(e, &mut |c| {
        if err.is_none()
            && let Err(x) = rewrite_ref_expr(c, module, exported)
        {
            err = Some(x);
        }
    });
    if let Some(x) = err {
        return Err(x);
    }
    let line = e.line;
    let check = |attr: &str| -> Result<String, CompileError> {
        if exported.contains(attr) {
            Ok(format!("{module}.{attr}"))
        } else {
            Err(missing(line, module, attr, exported))
        }
    };
    match &mut e.kind {
        // `robot._tilt_deg()`: the module's own, under the names it shares.
        ExprKind::MethodCall(obj, attr, _) | ExprKind::Attr(obj, attr)
            if matches!(&obj.kind, ExprKind::Name(n) if n == module) && attr.starts_with('_') =>
        {
            return Err(private(line, module, attr, exported));
        }
        // `robot.set_motor(...)`: the host's, untouched.
        ExprKind::MethodCall(obj, attr, _) | ExprKind::Attr(obj, attr)
            if matches!(&obj.kind, ExprKind::Name(n) if n == module)
                && is_host_name(module, attr) => {}
        // A name neither the file nor the host has: the host's wording, with
        // a did-you-mean over everything the module shares (`robot.tlt()`
        // -> tilt, which is the file's, not the host's).
        ExprKind::MethodCall(obj, attr, _) | ExprKind::Attr(obj, attr)
            if matches!(&obj.kind, ExprKind::Name(n) if n == module)
                && host_of(module).is_some()
                && !exported.contains(attr.as_str()) =>
        {
            let shared = shared_names(module, exported);
            let known: Vec<&str> = shared.iter().map(String::as_str).collect();
            return Err(
                CompileError::at(line, format!("{module} has no attribute '{attr}'"))
                    .with_kind(ErrorKind::Attribute)
                    .with_fact(crate::error::Fact::missing_part(module, attr, &known)),
            );
        }
        ExprKind::MethodCall(obj, attr, args) if matches!(&obj.kind, ExprKind::Name(n) if n == module) =>
        {
            let to = check(attr)?;
            let args = std::mem::take(args);
            e.kind = ExprKind::Call(to, args);
        }
        ExprKind::Attr(obj, attr) if matches!(&obj.kind, ExprKind::Name(n) if n == module) => {
            let to = check(attr)?;
            e.kind = ExprKind::Name(to);
        }
        _ => {}
    }
    Ok(())
}

/// The names a program can use from `module`: the file's and, for a host
/// module, the host table's public ones.
fn shared_names(module: &str, exported: &BTreeSet<String>) -> Vec<String> {
    let mut list: Vec<String> = exported.iter().cloned().collect();
    if let Some(h) = host_of(module) {
        list.extend(h.fns.iter().map(|f| f.name.to_string()));
        list.extend(h.consts.iter().map(|c| c.name.to_string()));
    }
    list.retain(|n| !n.starts_with('_'));
    list.sort_unstable();
    list.dedup();
    list
}

fn private(line: usize, module: &str, name: &str, exported: &BTreeSet<String>) -> CompileError {
    CompileError::at(
        line,
        format!(
            "`{module}.{name}` belongs to {module} itself (its name starts with `_`). \
             A program uses the names {module} shares: {}",
            shared_names(module, exported).join(", ")
        ),
    )
    .with_kind(ErrorKind::Attribute)
}

fn missing(line: usize, module: &str, name: &str, exported: &BTreeSet<String>) -> CompileError {
    let list: Vec<&str> = exported.iter().map(String::as_str).collect();
    CompileError::at(
        line,
        format!(
            "{module} has no `{name}` you can import. It has: {}",
            list.join(", ")
        ),
    )
    .with_kind(ErrorKind::Name)
}

/// Every name the student program binds at top level or in a function
/// (assignments, defs, classes, parameters, loop variables).
fn bound_names(stmts: &[Stmt], out: &mut Vec<(String, usize)>) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(n, _) | StmtKind::AnnAssign { name: n, .. } => {
                out.push((n.clone(), s.line))
            }
            StmtKind::Def {
                name, params, body, ..
            } => {
                out.push((name.clone(), s.line));
                for p in params {
                    out.push((p.clone(), s.line));
                }
                bound_names(body, out);
                continue;
            }
            StmtKind::ClassDef { name, .. } => out.push((name.clone(), s.line)),
            StmtKind::For { var, .. } | StmtKind::ForEach { var, .. } => {
                out.push((var.clone(), s.line))
            }
            _ => {}
        }
        crate::lint::for_each_child_block(s, |b, _| bound_names(b, out));
    }
}

pub fn lower_modules(program: &mut Vec<Stmt>) -> Result<(), CompileError> {
    // 1. Collect the imports of Python-written modules; refuse ones nested
    //    in functions (a module is spliced once, at the top).
    let mut plain: BTreeSet<String> = BTreeSet::new(); // `import units`
    let mut from: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new(); // `from units import mm`
    for s in program.iter_mut() {
        if let StmtKind::Import(names) = &mut s.kind {
            for n in names.iter() {
                let (module, name) = match n.split_once(':') {
                    Some((m, x)) => (m, Some(x)),
                    None => (n.as_str(), None),
                };
                if source_of(module).is_none() {
                    continue;
                }
                if let Some(x) = name.filter(|x| x.starts_with('_')) {
                    return Err(private(s.line, module, x, &BTreeSet::new()));
                }
                if name.is_some_and(|x| is_host_name(module, x)) {
                    continue; // `from robot import set_motor`: the host's
                }
                match name {
                    Some(x) => from
                        .entry(module.to_string())
                        .or_default()
                        .push((x.to_string(), s.line)),
                    None => {
                        plain.insert(module.to_string());
                    }
                }
            }
            names.retain(|n| {
                let (module, name) = match n.split_once(':') {
                    Some((m, x)) => (m, Some(x)),
                    None => (n.as_str(), None),
                };
                source_of(module).is_none()
                    || (host_of(module).is_some() && name.is_none_or(|x| is_host_name(module, x)))
            });
        }
    }
    for s in program.iter() {
        let mut nested = None;
        crate::lint::for_each_child_block(s, |b, _| {
            for t in b {
                if let StmtKind::Import(names) = &t.kind
                    && names.iter().any(|n| {
                        let m = n.split_once(':').map_or(n.as_str(), |(m, _)| m);
                        source_of(m).is_some() && host_of(m).is_none()
                    })
                {
                    nested.get_or_insert(t.line);
                }
            }
        });
        if let Some(line) = nested {
            return Err(CompileError::at(
                line,
                "put this `import` at the top of the program, not inside a block".to_string(),
            )
            .with_kind(ErrorKind::NotSupported));
        }
    }
    program.retain(|s| !matches!(&s.kind, StmtKind::Import(names) if names.is_empty()));
    let used: BTreeSet<String> = plain.iter().cloned().chain(from.keys().cloned()).collect();
    if used.is_empty() {
        return Ok(());
    }

    // 2. Load each used module and the modules it imports, dependencies
    //    first; splice each once, its top-level names renamed `module.name`.
    let mut order: Vec<String> = Vec::new();
    let mut loaded: BTreeMap<String, Vec<Stmt>> = BTreeMap::new();
    for module in &used {
        load_module(module, &mut Vec::new(), &mut order, &mut loaded)?;
    }
    let mut spliced: Vec<Stmt> = Vec::new();
    let mut exports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for module in &order {
        let mut stmts = loaded.remove(module).expect("loaded in order");
        let (deps_plain, deps_from) = take_module_imports(&mut stmts);
        let names = top_level_names(&stmts);
        let map: BTreeMap<String, String> = names
            .iter()
            .map(|n| (n.clone(), format!("{module}.{n}")))
            .collect();
        rename(&mut stmts, &map);
        for d in &deps_plain {
            rewrite_module_refs(&mut stmts, d, &exports[d])?;
        }
        let mut dep_map: BTreeMap<String, String> = BTreeMap::new();
        for (d, x, line) in &deps_from {
            if !exports[d].contains(x) {
                return Err(missing(*line, d, x, &exports[d]));
            }
            dep_map.insert(x.clone(), format!("{d}.{x}"));
        }
        rename_uses_only(&mut stmts, &dep_map);
        if host_of(module).is_some() {
            // The file calls its host functions by their bare names; they are
            // the host's (`robot._tilt_deg()`), reached through the import.
            host_refs(&mut stmts, module);
            spliced.push(Stmt {
                kind: StmtKind::Import(vec![module.clone()]),
                line: 1,
                span: (0, 0),
            });
        }
        spliced.extend(stmts);
        exports.insert(
            module.clone(),
            names.into_iter().filter(|n| !n.starts_with('_')).collect(),
        );
    }

    // 3. What the student program takes from its own imports.
    let mut student_map: BTreeMap<String, String> = BTreeMap::new();
    let mut bound = Vec::new();
    bound_names(program, &mut bound);
    for module in &used {
        let exported = &exports[module];
        if plain.contains(module) {
            if (host_of(module).is_none() || !exported.is_empty())
                && let Some((_, line)) = bound.iter().find(|(n, _)| n == module)
            {
                return Err(CompileError::at(
                    *line,
                    format!("`{module}` is the module you imported; pick another name here"),
                )
                .with_kind(ErrorKind::NotSupported));
            }
            rewrite_module_refs(program, module, exported)?;
        }
        for (name, line) in from.get(module).map(Vec::as_slice).unwrap_or(&[]) {
            if name == "*" {
                return Err(CompileError::at(
                    *line,
                    format!("import the names you use, like `from {module} import mm, inches`"),
                )
                .with_kind(ErrorKind::NotSupported));
            }
            if !exported.contains(name) {
                return Err(missing(*line, module, name, exported));
            }
            if let Some((_, l)) = bound.iter().find(|(n, _)| n == name) {
                return Err(CompileError::at(
                    *l,
                    format!("`{name}` was imported from {module}; pick another name here"),
                )
                .with_kind(ErrorKind::NotSupported));
            }
            student_map.insert(name.clone(), format!("{module}.{name}"));
        }
    }

    // 4. The student's own uses of imported names, then splice what they
    //    reach.
    rename_uses_only(program, &student_map);
    prune_unreached(&mut spliced, program);
    spliced.append(program);
    *program = spliced;
    Ok(())
}

/// Drop the spliced functions and classes nothing reaches: not the program,
/// not a statement of a module that always runs, not another kept
/// definition. Repeated until nothing more goes. Besides the size, this is
/// what keeps `capabilities()` exact: robot.py's `tilt()` calls the host's
/// `_tilt_deg`, and a program that never asks for the tilt must not import
/// it.
pub(crate) fn prune_unreached(spliced: &mut Vec<Stmt>, program: &[Stmt]) {
    fn defined(s: &Stmt) -> Option<&str> {
        match &s.kind {
            StmtKind::Def { name, .. } | StmtKind::ClassDef { name, .. } => Some(name),
            _ => None,
        }
    }
    loop {
        let dead: Vec<usize> = (0..spliced.len())
            .filter(|&i| {
                defined(&spliced[i]).is_some_and(|name| {
                    !uses(program, name)
                        && !spliced
                            .iter()
                            .enumerate()
                            .any(|(j, s)| j != i && uses(std::slice::from_ref(s), name))
                })
            })
            .collect();
        if dead.is_empty() {
            return;
        }
        let mut i = 0;
        spliced.retain(|_| {
            i += 1;
            !dead.contains(&(i - 1))
        });
    }
}

/// Parse `module`'s file (host stand-ins and docstring dropped), first
/// loading the Python-written modules it imports, so `order` lists every
/// module after the ones it needs.
fn load_module(
    module: &str,
    stack: &mut Vec<String>,
    order: &mut Vec<String>,
    loaded: &mut BTreeMap<String, Vec<Stmt>>,
) -> Result<(), CompileError> {
    if order.iter().any(|m| m == module) {
        return Ok(());
    }
    if stack.iter().any(|m| m == module) {
        return Err(CompileError::at(
            1,
            format!(
                "the modules {} import each other in a circle",
                stack.join(" -> ") + " -> " + module
            ),
        )
        .with_kind(ErrorKind::Import));
    }
    let src = source_of(module).expect("a Python-written module");
    let tokens = crate::lexer::lex(src)?;
    let mut stmts = crate::parser::parse(&tokens)?;
    stmts.retain(|s| !defines_host_name(module, s));
    // Its docstrings (the module's, its functions' and classes') are
    // expression statements; drop them, as the program's own already are.
    crate::hoist::drop_docstrings(&mut stmts);
    stack.push(module.to_string());
    for s in &stmts {
        if let StmtKind::Import(names) = &s.kind {
            for n in names {
                let d = n.split_once(':').map_or(n.as_str(), |(m, _)| m);
                if source_of(d).is_some() {
                    load_module(d, stack, order, loaded)?;
                }
            }
        }
    }
    stack.pop();
    loaded.insert(module.to_string(), stmts);
    order.push(module.to_string());
    Ok(())
}

/// Take a module file's own imports of Python-written modules out of it:
/// the plain ones (`import units`) and the from-imports
/// (`from units import degrees`, as (module, name, line)). Others, such as
/// `from enum import Enum`, stay for later passes.
#[allow(clippy::type_complexity)]
fn take_module_imports(stmts: &mut Vec<Stmt>) -> (BTreeSet<String>, Vec<(String, String, usize)>) {
    let mut plain = BTreeSet::new();
    let mut from = Vec::new();
    for s in stmts.iter_mut() {
        if let StmtKind::Import(names) = &mut s.kind {
            for n in names.iter() {
                match n.split_once(':') {
                    Some((m, x)) if source_of(m).is_some() => {
                        from.push((m.to_string(), x.to_string(), s.line))
                    }
                    None if source_of(n).is_some() => {
                        plain.insert(n.clone());
                    }
                    _ => {}
                }
            }
            names.retain(|n| source_of(n.split_once(':').map_or(n.as_str(), |(m, _)| m)).is_none());
        }
    }
    stmts.retain(|s| !matches!(&s.kind, StmtKind::Import(names) if names.is_empty()));
    (plain, from)
}

/// In a host module's own file: a bare host name becomes the host
/// reference, `_tilt_deg()` -> `robot._tilt_deg()`.
fn host_refs(stmts: &mut [Stmt], module: &str) {
    fn expr(e: &mut Expr, module: &str) {
        crate::fnval::each_child_expr_mut(e, &mut |c| expr(c, module));
        let line = e.line;
        let qualify = || Expr {
            kind: ExprKind::Name(module.to_string()),
            line,
            span: (0, 0),
            full_span: (0, 0),
        };
        match &mut e.kind {
            ExprKind::Call(n, args) if is_host_name(module, n) => {
                let (n, args) = (n.clone(), std::mem::take(args));
                e.kind = ExprKind::MethodCall(Box::new(qualify()), n, args);
            }
            ExprKind::Name(n) if is_host_name(module, n) => {
                let n = n.clone();
                e.kind = ExprKind::Attr(Box::new(qualify()), n);
            }
            _ => {}
        }
    }
    for s in stmts.iter_mut() {
        crate::hoist::stmt_exprs_mut(s, &mut |e| expr(e, module));
        crate::hoist::child_blocks_mut(s, &mut |b| host_refs(b, module));
    }
}

/// Like `rename`, but only uses (names, calls, class bases): the student
/// program never defines an imported name (refused above).
fn rename_uses_only(stmts: &mut [Stmt], map: &BTreeMap<String, String>) {
    if map.is_empty() {
        return;
    }
    for s in stmts.iter_mut() {
        if let StmtKind::ClassDef { base, mixin, .. } = &mut s.kind {
            for b in [base, mixin].into_iter().flatten() {
                if let Some(to) = map.get(b.as_str()) {
                    *b = to.clone();
                }
            }
        }
        crate::hoist::stmt_exprs_mut(s, &mut |e| rename_expr(e, map));
        crate::hoist::child_blocks_mut(s, &mut |b| rename_uses_only(b, map));
    }
}

/// The spliced `slice` class's internal name: one no program can write, so
/// the parser's `a[i, 1:3]` reaches it even if a program has its own
/// `slice`. Shown to the student as `slice` (`display_name`).
pub(crate) const SLICE_CLASS: &str = "builtins.slice";

const SLICE_SOURCE: &str = include_str!("../stdlib/_slice.py");

/// Does the program reach `name` anywhere (a call, a read, a class base)?
fn uses(stmts: &[Stmt], name: &str) -> bool {
    first_use(stmts, name).is_some()
}

/// The `slice` built-in (stdlib/_slice.py), spliced in like a module when
/// a program can use it: it names `slice`, it slices inside a tuple index
/// (`a[i, 1:3]`, which the parser turns into a `slice(...)` call), or some
/// class defines `__getitem__`/`__setitem__` (so `obj[1:3]` hands it a
/// slice). A program that only slices lists and strings never gets it.
///
/// Every call is normalised to three arguments first, CPython's two
/// spellings: `slice(stop)` and `slice(start, stop[, step])`.
pub fn lower_slice_class(program: &mut Vec<Stmt>) -> Result<(), CompileError> {
    let mut bound = Vec::new();
    bound_names(program, &mut bound);
    let own_slice = bound.iter().any(|(n, _)| n == "slice");
    if !own_slice && uses(program, "slice") {
        let map = BTreeMap::from([("slice".to_string(), SLICE_CLASS.to_string())]);
        rename_uses_only(program, &map);
    }
    let has_item_dunder = program.iter().any(|s| {
        matches!(&s.kind, StmtKind::ClassDef { methods, .. }
            if methods.iter().any(|m| m.name == "__getitem__" || m.name == "__setitem__"))
    });
    if !has_item_dunder && !uses(program, SLICE_CLASS) {
        return Ok(());
    }
    normalise_slice_calls(program)?;
    let tokens = crate::lexer::lex(SLICE_SOURCE)?;
    let mut stmts = crate::parser::parse(&tokens)?;
    let map = BTreeMap::from([("slice".to_string(), SLICE_CLASS.to_string())]);
    rename(&mut stmts, &map);
    stmts.retain(|s| !matches!(&s.kind, StmtKind::Expr(e) if matches!(e.kind, ExprKind::Str(_))));
    stmts.append(program);
    *program = stmts;
    Ok(())
}

/// `slice(stop)` -> `slice(None, stop, None)`; `slice(a, b)` -> `slice(a,
/// b, None)`; any other count is CPython's TypeError, at compile time.
fn normalise_slice_calls(stmts: &mut [Stmt]) -> Result<(), CompileError> {
    fn fix(e: &mut Expr, err: &mut Option<CompileError>) {
        crate::fnval::each_child_expr_mut(e, &mut |c| fix(c, err));
        let line = e.line;
        if let ExprKind::Call(n, args) = &mut e.kind
            && n == SLICE_CLASS
        {
            let none = |e: &Expr| Expr {
                kind: ExprKind::NoneLit,
                line: e.line,
                span: e.span,
                full_span: e.full_span,
            };
            match args.len() {
                1 => {
                    let stop = args.remove(0);
                    *args = vec![none(&stop), stop.clone(), none(&stop)];
                }
                2 => {
                    let n = none(&args[1]);
                    args.push(n);
                }
                3 => {}
                k => {
                    let text = if k == 0 {
                        "TypeError: slice expected at least 1 argument, got 0".to_string()
                    } else {
                        format!("TypeError: slice expected at most 3 arguments, got {k}")
                    };
                    err.get_or_insert(CompileError::at(line, text).with_kind(ErrorKind::Type));
                }
            }
        }
    }
    let mut err = None;
    for s in stmts.iter_mut() {
        crate::hoist::stmt_exprs_mut(s, &mut |e| fix(e, &mut err));
        if err.is_none() {
            crate::hoist::child_blocks_mut(s, &mut |b| {
                if err.is_none()
                    && let Err(x) = normalise_slice_calls(b)
                {
                    err = Some(x);
                }
            });
        }
    }
    err.map_or(Ok(()), Err)
}

/// Built-in functions written in Python (`stdlib/_<name>.py`): each is
/// spliced in, like the `slice` class, when a program calls it and doesn't
/// define its own, under the internal name `builtins.<name>`.
const PRELUDE_FUNCTIONS: &[(&str, &str)] = &[("divmod", include_str!("../stdlib/_divmod.py"))];

/// Splice the prelude functions a program uses (see PRELUDE_FUNCTIONS).
pub fn lower_prelude_functions(program: &mut Vec<Stmt>) -> Result<(), CompileError> {
    let mut bound = Vec::new();
    bound_names(program, &mut bound);
    for (name, source) in PRELUDE_FUNCTIONS {
        if bound.iter().any(|(n, _)| n == name) || !uses(program, name) {
            continue;
        }
        let map = BTreeMap::from([(name.to_string(), format!("builtins.{name}"))]);
        rename_uses_only(program, &map);
        let tokens = crate::lexer::lex(source)?;
        let mut stmts = crate::parser::parse(&tokens)?;
        rename(&mut stmts, &map);
        stmts.retain(
            |s| !matches!(&s.kind, StmtKind::Expr(e) if matches!(e.kind, ExprKind::Str(_))),
        );
        stmts.append(program);
        *program = stmts;
    }
    Ok(())
}

/// `@property` methods, read as attributes. Every read `obj.name` of a
/// property's name becomes the method call `obj.name()`, which every
/// backend already dispatches on the object's class at run time; the
/// property itself stays an ordinary method. As in CPython (without a
/// setter), assigning to a property is refused, and so is calling one.
///
/// The rewrite goes by NAME, since an object's class isn't known here: so
/// a name that is a property in one class may not also be an ordinary
/// method, class variable or attribute in another. That case is refused
/// with its own message rather than guessed at.
pub fn lower_properties(program: &mut [Stmt]) -> Result<(), CompileError> {
    let mut props: BTreeMap<String, String> = BTreeMap::new();
    let mut plain: BTreeMap<String, String> = BTreeMap::new();
    for s in program.iter() {
        if let StmtKind::ClassDef {
            name,
            methods,
            class_vars,
            ..
        } = &s.kind
        {
            for m in methods {
                let into = if m.property { &mut props } else { &mut plain };
                into.insert(m.name.clone(), name.clone());
            }
            for (v, _) in class_vars {
                plain.insert(v.clone(), name.clone());
            }
        }
    }
    if props.is_empty() {
        return Ok(());
    }
    if let Some((n, c)) = props.iter().find(|(n, _)| plain.contains_key(*n)) {
        return Err(CompileError::at(
            0,
            format!(
                "`{n}` is a property of {} and also a method or class variable of {}: \
                 give one of them another name",
                display_name(c),
                display_name(&plain[n])
            ),
        )
        .with_kind(ErrorKind::NotSupported));
    }
    check_property_uses(program, &props)?;
    fn rewrite(e: &mut Expr, props: &BTreeMap<String, String>) {
        crate::fnval::each_child_expr_mut(e, &mut |c| rewrite(c, props));
        if let ExprKind::Attr(obj, name) = &mut e.kind
            && props.contains_key(name.as_str())
        {
            let obj = std::mem::replace(
                obj,
                Box::new(Expr {
                    kind: ExprKind::NoneLit,
                    line: 0,
                    span: (0, 0),
                    full_span: (0, 0),
                }),
            );
            e.kind = ExprKind::MethodCall(obj, std::mem::take(name), Vec::new());
        }
    }
    fn walk(stmts: &mut [Stmt], props: &BTreeMap<String, String>) {
        for s in stmts.iter_mut() {
            if let StmtKind::ClassDef { methods, .. } = &mut s.kind {
                for m in methods.iter_mut() {
                    walk(&mut m.body, props);
                }
            }
            crate::hoist::stmt_exprs_mut(s, &mut |e| rewrite(e, props));
            crate::hoist::child_blocks_mut(s, &mut |b| walk(b, props));
        }
    }
    walk(program, &props);
    Ok(())
}

/// Assigning to a property, or calling one, before the reads are rewritten.
fn check_property_uses(
    stmts: &[Stmt],
    props: &BTreeMap<String, String>,
) -> Result<(), CompileError> {
    fn in_expr(e: &Expr, props: &BTreeMap<String, String>) -> Option<CompileError> {
        if let ExprKind::MethodCall(_, m, _) = &e.kind
            && let Some(c) = props.get(m)
        {
            return Some(
                CompileError::at(
                    e.line,
                    format!(
                        "`{m}` is a property of {}: read it without brackets, `obj.{m}`",
                        display_name(c)
                    ),
                )
                .with_kind(ErrorKind::Type),
            );
        }
        let mut found = None;
        crate::lint::each_child_expr(e, &mut |c| {
            if found.is_none() {
                found = in_expr(c, props);
            }
        });
        found
    }
    let no_setter = |attr: &str, line: usize| {
        props.get(attr).map(|c| {
            // CPython's words when it is the property's own class; and the
            // name may instead belong to another class's attribute, which
            // the by-name rewrite can't tell apart.
            CompileError::at(
                line,
                format!(
                    "AttributeError: property '{attr}' of '{}' object has no setter                      (if this `{attr}` is another class's attribute, give one of them                      another name)",
                    display_name(c)
                ),
            )
            .with_kind(ErrorKind::Attribute)
        })
    };
    for s in stmts {
        match &s.kind {
            StmtKind::SetAttr { attr, .. } => {
                if let Some(e) = no_setter(attr, s.line) {
                    return Err(e);
                }
            }
            StmtKind::UnpackAssign { targets, .. } => {
                for t in targets {
                    if let ExprKind::Attr(_, attr) = &t.kind
                        && let Some(e) = no_setter(attr, s.line)
                    {
                        return Err(e);
                    }
                }
            }
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    check_property_uses(&m.body, props)?;
                }
            }
            _ => {}
        }
        let mut err = None;
        crate::lint::stmt_exprs(s, &mut |e| {
            if err.is_none() {
                err = in_expr(e, props);
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        let mut nested = Ok(());
        crate::lint::for_each_child_block(s, |b, _| {
            if nested.is_ok() {
                nested = check_property_uses(b, props);
            }
        });
        nested?;
    }
    Ok(())
}

/// The name an import entry binds in the program: `"numpy as np"` binds
/// `np`, `"math:sqrt"` binds `sqrt`, `"math"` binds `math`. (The parser
/// keeps an alias in the entry as ` as name`; see `lower_import_aliases`.)
pub(crate) fn import_binding(entry: &str) -> &str {
    if let Some((_, alias)) = entry.split_once(" as ") {
        return alias;
    }
    entry.split_once(':').map_or(entry, |(_, x)| x)
}

/// The first line where the program uses `name` (reads it, calls it, or
/// takes an attribute of it), if anywhere.
fn first_use(stmts: &[Stmt], name: &str) -> Option<usize> {
    fn in_expr(e: &Expr, name: &str) -> Option<usize> {
        if let ExprKind::Name(n) | ExprKind::Call(n, _) = &e.kind
            && n == name
        {
            return Some(e.line);
        }
        let mut found = None;
        crate::lint::each_child_expr(e, &mut |c| {
            if found.is_none() {
                found = in_expr(c, name);
            }
        });
        found
    }
    let mut found = None;
    for s in stmts {
        if found.is_some() {
            break;
        }
        if let StmtKind::ClassDef { base, mixin, .. } = &s.kind
            && [base, mixin].into_iter().flatten().any(|b| b == name)
        {
            return Some(s.line);
        }
        crate::lint::stmt_exprs(s, &mut |e| {
            if found.is_none() {
                found = in_expr(e, name);
            }
        });
        crate::lint::for_each_child_block(s, |b, _| {
            if found.is_none() {
                found = first_use(b, name);
            }
        });
    }
    found
}

/// `import numpy as np` and `from math import sqrt as root`, rewritten away
/// before anything else reads the program: the import becomes the plain
/// one (`import numpy`, `from math import sqrt`) and every use of the alias
/// becomes the real name (`np.zeros` → `numpy.zeros`, `root(2)` →
/// `sqrt(2)`). Everything downstream (the module splicer, both backends,
/// the Stepper) sees only plain imports.
///
/// As in Python, an alias is the ONLY name the import binds: after
/// `import math as m`, `math.pi` is a NameError in CPython, so it is
/// refused here too (every p2w program must also run in CPython). The
/// alias can't be rebound, and the real name can't be bound either, since
/// the rewrite would make the two the same name.
pub fn lower_import_aliases(program: &mut [Stmt]) -> Result<(), CompileError> {
    // alias -> (real name the program will use, the import as written)
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    let mut shown: BTreeMap<String, String> = BTreeMap::new();
    let mut plain_bound: BTreeSet<String> = BTreeSet::new();
    for s in program.iter_mut() {
        let StmtKind::Import(names) = &mut s.kind else {
            continue;
        };
        for n in names.iter_mut() {
            let Some((entry, alias)) = n.split_once(" as ") else {
                plain_bound.insert(import_binding(n).to_string());
                continue;
            };
            let (entry, alias) = (entry.to_string(), alias.to_string());
            let real = entry.split_once(':').map_or(entry.as_str(), |(_, x)| x);
            let written = match entry.split_once(':') {
                Some((m, x)) => format!("from {m} import {x} as {alias}"),
                None => format!("import {entry} as {alias}"),
            };
            if let Some(other) = map.get(&alias)
                && other != real
            {
                return Err(CompileError::at(
                    s.line,
                    format!(
                        "`{alias}` already stands for `{other}`; pick a different name for `{real}`"
                    ),
                )
                .with_kind(ErrorKind::NotSupported));
            }
            if alias != real {
                map.insert(alias.clone(), real.to_string());
                shown.insert(alias, written);
            }
            *n = entry;
        }
    }
    // Aliases inside a block would need the rewrite scoped to it; keep
    // them at the top, as modules are.
    for s in program.iter() {
        let mut nested = None;
        crate::lint::for_each_child_block(s, |b, _| {
            for t in b {
                if let StmtKind::Import(names) = &t.kind
                    && names.iter().any(|n| n.contains(" as "))
                {
                    nested.get_or_insert(t.line);
                }
            }
        });
        if let Some(line) = nested {
            return Err(CompileError::at(
                line,
                "put an `import ... as ...` at the top of the program, not inside a block"
                    .to_string(),
            )
            .with_kind(ErrorKind::NotSupported));
        }
    }
    if map.is_empty() {
        return Ok(());
    }
    let mut bound = Vec::new();
    bound_names(program, &mut bound);
    for (alias, real) in &map {
        let written = &shown[alias];
        if let Some((_, line)) = bound.iter().find(|(n, _)| n == alias) {
            return Err(CompileError::at(
                *line,
                format!("`{alias}` is the name `{written}` gave; pick another name here"),
            )
            .with_kind(ErrorKind::NotSupported));
        }
        if plain_bound.contains(real) {
            continue; // imported under its own name as well: both are fine
        }
        if let Some(line) = first_use(program, real) {
            return Err(CompileError::at(
                line,
                format!(
                    "`{real}` isn't a name in this program: `{written}` calls it `{alias}`, \
                     so write `{alias}` here"
                ),
            )
            .with_kind(ErrorKind::Name));
        }
        if let Some((_, line)) = bound.iter().find(|(n, _)| n == real) {
            return Err(CompileError::at(
                *line,
                format!(
                    "`{real}` here would be confused with `{alias}` (`{written}`); \
                     pick another name here"
                ),
            )
            .with_kind(ErrorKind::NotSupported));
        }
    }
    rename_uses_only(program, &map);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn import_aliases_compile_like_the_plain_import() {
        for src in [
            "import math as m\nprint(m.sqrt(2.0), m.pi)\n",
            "from math import sqrt as root, pi\nprint(root(2.0) * pi)\n",
            "import units as u\nprint(u.mm(5))\n",
            "from units import mm as millimetres\nprint(millimetres(5))\n",
            "import math as m\nimport math\nprint(m.pi, math.pi)\n",
        ] {
            crate::compile_to_wat(src).unwrap_or_else(|e| panic!("{src}: {e}"));
            crate::compile_to_llvm_ir(src).unwrap_or_else(|e| panic!("{src}: {e}"));
        }
    }

    #[test]
    fn properties_are_read_as_attributes() {
        let src = "class M:\n    def __init__(self, n):\n        self.n = n\n\
                   \x20   @property\n    def double(self):\n        return self.n * 2\n\
                   m = M(4)\nprint(m.double, m.double + 1)\n";
        crate::compile_to_wat(src).expect("wasm");
        crate::compile_to_llvm_ir(src).expect("native");
    }

    #[test]
    fn property_misuse_is_refused() {
        let err = |src: &str| crate::compile_to_wat(src).unwrap_err().to_string();
        let class = "class M:\n    @property\n    def size(self):\n        return 1\n";
        assert!(err(&format!("{class}m = M()\nm.size = 3\n")).contains("has no setter"));
        assert!(err(&format!("{class}m = M()\nprint(m.size())\n")).contains("without brackets"));
        assert!(
            err(&format!(
                "{class}class N:\n    def size(self):\n        return 2\n"
            ))
            .contains("give one of them another name")
        );
        assert!(err("@property\ndef f():\n    return 1\n").contains("only goes on a method"));
        assert!(
            err("class M:\n    @property\n    def size(self, k):\n        return k\n")
                .contains("takes only `self`")
        );
        assert!(
            err("class M:\n    @staticmethod\n    def f():\n        return 1\n")
                .contains("except `@property`")
        );
    }

    #[test]
    fn an_alias_is_the_only_name_bound() {
        let err = |src: &str| crate::compile_to_wat(src).unwrap_err().to_string();
        assert!(err("import math as m\nprint(math.pi)\n").contains("calls it `m`"));
        assert!(
            err("from math import sqrt as root\nprint(sqrt(2.0))\n").contains("calls it `root`")
        );
        assert!(err("import math as m\nm = 3\n").contains("pick another name"));
        assert!(err("import math as m, random as m\n").contains("already stands for"));
        assert!(err("def f():\n    import math as m\n    return m.pi\n").contains("at the top"));
    }

    #[test]
    fn units_module_parses_and_uses_only_the_subset() {
        // Every Python-written module must compile on both backends.
        let src = "from units import mm, inches, feet\nprint(feet(inches(12)))\nprint(mm(5))\n";
        crate::compile_to_wat(src).expect("wasm");
        crate::compile_to_llvm_ir(src).expect("native");
    }

    #[test]
    fn robot_py_declares_exactly_the_host_table() {
        // stdlib/robot.py is what CPython runs; the host table is what p2w
        // runs. Same names, same parameters and types, same stand-ins.
        use crate::hostmod::{HostTy, ROBOT};
        let src = super::source_of("robot").expect("robot.py is in MODULES");
        let lines: Vec<&str> = src.lines().collect();
        let py = |t: HostTy| match t {
            HostTy::Int => "int",
            HostTy::Float => "float",
            HostTy::Bool => "bool",
            HostTy::None => "None",
            HostTy::Handler => unreachable!("a handler parameter has no annotation"),
        };
        let literal = |t: HostTy, v: f64| match t {
            HostTy::Float => format!("{v:?}"),
            HostTy::Bool => (if v != 0.0 { "True" } else { "False" }).to_string(),
            _ => format!("{}", v as i64),
        };
        for f in ROBOT.fns {
            let params: Vec<String> = f
                .params
                .iter()
                .map(|&(n, t)| match t {
                    HostTy::Handler => n.to_string(),
                    t => format!("{n}: {}", py(t)),
                })
                .collect();
            let def = format!("def {}({}) -> {}:", f.name, params.join(", "), py(f.ret));
            let at = lines
                .iter()
                .position(|l| *l == def)
                .unwrap_or_else(|| panic!("robot.py lacks `{def}`"));
            let body = lines[at + 1].trim();
            let want = match f.ret {
                HostTy::None => "pass".to_string(),
                t => format!("return {}", literal(t, f.stand_in)),
            };
            assert_eq!(body, want, "body of {}", f.name);
        }
        assert!(
            ROBOT.consts.is_empty(),
            "robot's named values are Tilt and Tag"
        );
        // A `_` function in the file is the host's: a Python helper there
        // would be dropped by the splicer for having a host name, or
        // shadow one.
        for l in lines.iter().filter(|l| l.starts_with("def _")) {
            let name = &l[4..l.find('(').unwrap()];
            assert!(
                ROBOT.func(name).is_some(),
                "robot.py's {name} isn't the host's"
            );
        }
        // The codes the host answers (0, 1, 2: src/sim.rs, device/boot.c)
        // become members in this order.
        let text = src.replace("\r\n", "\n");
        for want in [
            "    if code == 2:\n        return Tilt.FLIPPED\n    if code == 1:\n        return Tilt.TILTED\n    return Tilt.LEVEL",
            "    if code == 2:\n        return Tag.IMMUNE\n    if code == 1:\n        return Tag.TAGGED\n    return Tag.FREE",
        ] {
            assert!(text.contains(want), "robot.py lacks:\n{want}");
        }
        assert_eq!(
            (crate::sim::FREE, crate::sim::TAGGED, crate::sim::IMMUNE),
            (0, 1, 2)
        );
        // Tilt's states begin where the host classifies them.
        for (member, deg) in [
            ("LEVEL", 0.0),
            ("TILTED", crate::hostmod::TILTED_DEG),
            ("FLIPPED", crate::hostmod::FLIPPED_DEG),
        ] {
            let line = format!("    {member} = {}", deg as i64);
            assert!(lines.contains(&line.as_str()), "robot.py lacks `{line}`");
        }
    }

    #[test]
    fn robot_programs_keep_the_host_path() {
        for src in [
            "import robot\nrobot.set_motor(50, 50)\nprint(robot.distance(0), robot.Tilt.TILTED)\n",
            "from robot import distance, Tilt\nprint(distance(0), Tilt.FLIPPED)\n",
            "import robot\ndef hit():\n    print(robot.tag_state())\nrobot.on_tag(hit)\n",
            "import robot as r\nr.stop()\n",
        ] {
            crate::compile_to_wat(src).unwrap_or_else(|e| panic!("{src}: {e}"));
            crate::compile_to_llvm_ir(src).unwrap_or_else(|e| panic!("{src}: {e}"));
        }
        let err = crate::compile_to_wat("import robot\nrobot.fly()\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("robot has no attribute 'fly'"), "{err}");
        let err = crate::compile_to_wat("import robot\nprint(robot._tilt_deg())\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("`robot._tilt_deg` belongs to robot itself"),
            "{err}"
        );
        assert!(
            err.contains("distance") && !err.contains("_tag_code"),
            "{err}"
        );
        // Still refused, as before robot.py existed: the names stay with
        // the module.
        let err = crate::compile_to_wat("from robot import set_motor\nset_motor(1, 2)\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("write `import robot`"), "{err}");
    }

    #[test]
    fn a_modules_underscore_names_are_its_own() {
        let err = |src: &str| crate::compile_to_wat(src).unwrap_err().to_string();
        let e = err("import units\nprint(units._PI)\n");
        assert!(e.contains("`units._PI` belongs to units itself"), "{e}");
        assert!(e.contains("degrees") && !e.contains("_angle"), "{e}");
        let e = err("from units import _angle\n");
        assert!(e.contains("`units._angle` belongs to units itself"), "{e}");
    }

    #[test]
    fn a_module_class_shows_its_own_name() {
        // CPython's __name__ (`Angle`), not the spliced `units.Angle`.
        assert_eq!(super::display_name("units.Angle"), "Angle");
        assert_eq!(super::display_name("Robot"), "Robot");
    }

    #[test]
    fn mixing_kinds_fails_loudly() {
        // mm + degrees must not silently add millimetres to degrees: the
        // checker refuses it before running (docs/UNITS.md, step 4), and
        // units.py raises a TypeError where the checker can't see.
        let src = "from units import mm, degrees\nprint(mm(5) + degrees(3))\n";
        let e = crate::compile_to_wat(src).unwrap_err();
        assert!(e.contains("distances and angles can't be added"), "{e}");
    }

    #[test]
    fn refuses_a_private_or_missing_name() {
        let e = crate::compile_to_wat("from units import _distance\n")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("`units._distance` belongs to units itself"),
            "{e}"
        );
        let e = crate::compile_to_wat("from units import yards\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("units has no `yards`"), "{e}");
    }

    #[test]
    fn refuses_rebinding_an_imported_name() {
        let e = crate::compile_to_wat("from units import mm\nmm = 5\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("`mm` was imported from units"), "{e}");
    }

    #[test]
    fn module_attribute_form_works() {
        let src = "import units\nd = units.cm(3)\nprint(d)\nprint(units.feet(units.inches(12)))\n";
        crate::compile_to_wat(src).expect("wasm");
        let e = crate::compile_to_wat("import units\nprint(units.yards(1))\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("units has no `yards`"), "{e}");
    }
}
