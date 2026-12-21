//! Lift nested `def`s to module level, converting closures by lambda lifting.
//!
//! Functions aren't first-class values here (`return inner` / `g = f` / `f(g)`
//! are all errors) and there's no `nonlocal`, so a nested function can never
//! escape its enclosing call and can never *rebind* an enclosing local — it can
//! only read one. That makes **lambda lifting** exactly equivalent to real
//! closures for this subset: a captured variable becomes an extra parameter,
//! and each call site passes its current value. Python's closures capture the
//! variable (cell), not the value, but passing the value *at the call* observes
//! the same thing — `x = 1; def s(): return x; x = 2; s()` still sees 2 — and a
//! captured container is passed by reference, so mutation through it still
//! shows. No closure objects, no environment allocation, no GC/RC involvement:
//! it's a pure AST transform, so both backends and the debugger get it free.
//!
//! Captured params are **prepended** (defaults align to the trailing params, so
//! appending would break `def f(a, b=1)`). Function names must be unique across
//! the program (no mangling), so a call resolves to exactly one function.

use crate::ast::{CompClause, Expr, ExprKind, Stmt, StmtKind};
use crate::error::CompileError;
use crate::lint::{BlockScope, each_child_expr, for_each_child_block, stmt_exprs};
use crate::reuse::vars_read;
use std::collections::{BTreeMap, BTreeSet};

/// Names ASSIGNED at this function level (params are added by the caller):
/// `Assign` / `AnnAssign` / `for` var / unpack targets, recursing into
/// `if`/`for`/`while` but NOT into nested `def`/`class` bodies (their own scope).
pub(crate) fn assigned_here(stmts: &[Stmt], out: &mut BTreeSet<String>) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(n, _) | StmtKind::AnnAssign { name: n, .. } => {
                out.insert(n.clone());
            }
            StmtKind::For { var, .. } | StmtKind::ForEach { var, .. } => {
                out.insert(var.clone());
            }
            StmtKind::UnpackAssign { targets, .. } => {
                for t in targets {
                    if let ExprKind::Name(n) = &t.kind {
                        out.insert(n.clone());
                    }
                }
            }
            _ => {}
        }
        for_each_child_block(s, |body, scope| {
            if scope == BlockScope::Same {
                assigned_here(body, out);
            }
        });
    }
}

/// Names READ at this function level (recursing into `if`/`for`/`while` but not
/// nested `def`/`class` bodies). `vars_read` skips call *callees* and literals,
/// so plain function calls aren't mistaken for captured variables.
fn reads_here(stmts: &[Stmt], out: &mut BTreeSet<String>) {
    for s in stmts {
        stmt_exprs(s, &mut |e| vars_read(e, out));
        for_each_child_block(s, |body, scope| {
            if scope == BlockScope::Same {
                reads_here(body, out);
            }
        });
    }
}

/// Names a `global` statement declares at this function level (recursing into
/// `if`/`for`/`while`, not nested `def`/`class` bodies). Python applies a
/// `global` to the whole function wherever it sits, so position doesn't matter
/// here; `check_global_decls` rejects the out-of-order cases CPython rejects.
pub(crate) fn declared_globals(stmts: &[Stmt]) -> BTreeSet<String> {
    fn walk(stmts: &[Stmt], out: &mut BTreeSet<String>) {
        for s in stmts {
            if let StmtKind::Global(names) = &s.kind {
                out.extend(names.iter().cloned());
            }
            for_each_child_block(s, |body, scope| {
                if scope == BlockScope::Same {
                    walk(body, out);
                }
            });
        }
    }
    let mut out = BTreeSet::new();
    walk(stmts, &mut out);
    out
}

/// A function's local names: params plus everything it assigns (this scope),
/// minus the names it declares `global`, which stay the module's.
pub(crate) fn function_locals(params: &[String], body: &[Stmt]) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = params.iter().cloned().collect();
    assigned_here(body, &mut set);
    for g in declared_globals(body) {
        set.remove(&g);
    }
    set
}

/// Module names a function's subtree uses: what it reads from outside
/// (`free_vars_of`) plus what it, or a function nested in it, declares
/// `global`. A `global x; x = 1` function never reads `x` but still needs
/// the module variable.
pub(crate) fn module_names_used(params: &[String], body: &[Stmt]) -> BTreeSet<String> {
    let mut used = free_vars_of(params, body);
    used.extend(declared_globals(body));
    for g in nested_defs(body) {
        if let StmtKind::Def {
            params: gp,
            body: gb,
            ..
        } = &g.kind
        {
            used.extend(module_names_used(gp, gb));
        }
    }
    used
}

/// CPython's compile-time rules for `global`, checked in every scope: a
/// parameter can't also be global, and a scope can't use a name before its
/// own `global` statement for that name.
pub(crate) fn check_global_decls(program: &[Stmt]) -> Result<(), CompileError> {
    fn own_targets(s: &Stmt, out: &mut BTreeSet<String>) {
        match &s.kind {
            StmtKind::Assign(n, _) | StmtKind::AnnAssign { name: n, .. } => {
                out.insert(n.clone());
            }
            StmtKind::For { var, .. } | StmtKind::ForEach { var, .. } => {
                out.insert(var.clone());
            }
            StmtKind::UnpackAssign { targets, .. } => {
                for t in targets {
                    if let ExprKind::Name(n) = &t.kind {
                        out.insert(n.clone());
                    }
                }
            }
            _ => {}
        }
    }
    struct Scope<'a> {
        what: &'a str,
        params: &'a [String],
        read: BTreeSet<String>,
        assigned: BTreeSet<String>,
        /// Every name this scope annotates (`x: int = 0`), wherever it sits:
        /// CPython rejects an annotated global even after the `global`.
        annotated: BTreeSet<String>,
    }
    fn walk(stmts: &[Stmt], scope: &mut Scope) -> Result<(), CompileError> {
        for s in stmts {
            if let StmtKind::Global(names) = &s.kind {
                for n in names {
                    if scope.params.contains(n) {
                        return Err(CompileError::at(
                            s.line,
                            format!(
                                "name '{n}' is parameter and global: `{n}` already comes \
                                 into {} as a parameter, so it can't also mean the \
                                 module's `{n}`",
                                scope.what
                            ),
                        ));
                    }
                    if scope.annotated.contains(n) {
                        return Err(CompileError::at(
                            s.line,
                            format!(
                                "annotated name '{n}' can't be global: give `{n}` its \
                                 type where the program first sets it, outside {}",
                                scope.what
                            ),
                        ));
                    }
                    // CPython's two wordings, exactly.
                    let used = if scope.assigned.contains(n) {
                        Some("assigned to before")
                    } else if scope.read.contains(n) {
                        Some("used prior to")
                    } else {
                        None
                    };
                    if let Some(used) = used {
                        return Err(CompileError::at(
                            s.line,
                            format!(
                                "name '{n}' is {used} global declaration: move \
                                 `global {n}` to the top of {}, before it uses `{n}`",
                                scope.what
                            ),
                        ));
                    }
                }
            }
            stmt_exprs(s, &mut |e| vars_read(e, &mut scope.read));
            own_targets(s, &mut scope.assigned);
            let mut result = Ok(());
            for_each_child_block(s, |body, kind| {
                if result.is_ok() && kind == BlockScope::Same {
                    result = walk(body, scope);
                }
            });
            result?;
            match &s.kind {
                StmtKind::Def {
                    name, params, body, ..
                } => function(&format!("`{name}`"), params, body)?,
                StmtKind::ClassDef { methods, .. } => {
                    for m in methods {
                        function(&format!("`{}`", m.name), &m.params, &m.body)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn function(what: &str, params: &[String], body: &[Stmt]) -> Result<(), CompileError> {
        walk(
            body,
            &mut Scope {
                what,
                params,
                read: BTreeSet::new(),
                assigned: BTreeSet::new(),
                annotated: annotated_here(body),
            },
        )
    }
    fn annotated_here(stmts: &[Stmt]) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for s in stmts {
            if let StmtKind::AnnAssign { name, .. } = &s.kind {
                out.insert(name.clone());
            }
            for_each_child_block(s, |body, scope| {
                if scope == BlockScope::Same {
                    out.extend(annotated_here(body));
                }
            });
        }
        out
    }
    function("the program", &[], program)
}

/// The `def`s directly in this body (the only ones we lift; a `def` tucked
/// inside an `if`/`for` stays put and is rejected downstream).
fn nested_defs(body: &[Stmt]) -> Vec<&Stmt> {
    body.iter()
        .filter(|s| matches!(s.kind, StmtKind::Def { .. }))
        .collect()
}

/// Names this function's whole subtree needs from OUTSIDE it: what it reads at
/// its own level, plus what its nested functions need, minus its own locals.
/// (So a doubly-nested function's capture is threaded through the middle one.)
pub(crate) fn free_vars_of(params: &[String], body: &[Stmt]) -> BTreeSet<String> {
    let locals = function_locals(params, body);
    let mut free = BTreeSet::new();
    reads_here(body, &mut free); // includes nested defs' *default* exprs
    for g in nested_defs(body) {
        if let StmtKind::Def {
            params: gp,
            body: gb,
            ..
        } = &g.kind
        {
            free.extend(free_vars_of(gp, gb));
        }
    }
    // A name declared `global` here is the module's, never a capture.
    let globals = declared_globals(body);
    free.retain(|v| !locals.contains(v) && !globals.contains(v));
    free
}

/// Every function name called anywhere in these statements (descending into
/// nested defs too, so a sibling call from a deeper level still counts).
fn collect_calls(stmts: &[Stmt], out: &mut BTreeSet<String>) {
    fn in_expr(e: &Expr, out: &mut BTreeSet<String>) {
        if let ExprKind::Call(n, _) = &e.kind {
            out.insert(n.clone());
        }
        each_child_expr(e, &mut |c| in_expr(c, out));
    }
    for s in stmts {
        stmt_exprs(s, &mut |e| in_expr(e, out));
        for_each_child_block(s, |body, _| collect_calls(body, out));
    }
}

/// Prepend each lifted function's captured arguments at its call sites.
fn rewrite_calls(stmts: &mut [Stmt], caps: &BTreeMap<String, Vec<String>>) {
    for s in stmts.iter_mut() {
        stmt_exprs_mut(s, &mut |e| rewrite_call_expr(e, caps));
        child_blocks_mut(s, &mut |body| rewrite_calls(body, caps));
    }
}

fn rewrite_call_expr(e: &mut Expr, caps: &BTreeMap<String, Vec<String>>) {
    let line = e.line;
    match &mut e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Str(_)
        | ExprKind::Name(_) => {}
        ExprKind::Unary(_, x) | ExprKind::Kwarg(_, x) | ExprKind::Attr(x, _) => {
            rewrite_call_expr(x, caps)
        }
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => {
            rewrite_call_expr(a, caps);
            rewrite_call_expr(b, caps);
        }
        ExprKind::Chain(_, parts, _) => {
            for p in parts {
                rewrite_call_expr(p, caps);
            }
        }
        ExprKind::List(v) | ExprKind::Tuple(v) => {
            for x in v {
                rewrite_call_expr(x, caps);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                rewrite_call_expr(k, caps);
                rewrite_call_expr(v, caps);
            }
        }
        ExprKind::Slice {
            obj,
            start,
            stop,
            step,
        } => {
            rewrite_call_expr(obj, caps);
            for x in [start, stop, step].into_iter().flatten() {
                rewrite_call_expr(x, caps);
            }
        }
        ExprKind::MethodCall(recv, _, args) => {
            rewrite_call_expr(recv, caps);
            for a in args {
                rewrite_call_expr(a, caps);
            }
        }
        ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
            rewrite_call_expr(element, caps);
            rewrite_clauses(clauses, caps);
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            rewrite_call_expr(key, caps);
            rewrite_call_expr(value, caps);
            rewrite_clauses(clauses, caps);
        }
        ExprKind::IfExp { cond, then, orelse } => {
            rewrite_call_expr(cond, caps);
            rewrite_call_expr(then, caps);
            rewrite_call_expr(orelse, caps);
        }
        ExprKind::Call(name, args) => {
            for a in args.iter_mut() {
                rewrite_call_expr(a, caps);
            }
            if let Some(cs) = caps.get(name.as_str())
                && !cs.is_empty()
            {
                let mut new_args: Vec<Expr> = cs
                    .iter()
                    .map(|c| Expr {
                        kind: ExprKind::Name(c.clone()),
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    })
                    .collect();
                new_args.append(args);
                *args = new_args;
            }
        }
    }
}

fn rewrite_clauses(clauses: &mut [CompClause], caps: &BTreeMap<String, Vec<String>>) {
    for c in clauses {
        match c {
            CompClause::For { iter, .. } => rewrite_call_expr(iter, caps),
            CompClause::If(e) => rewrite_call_expr(e, caps),
        }
    }
}

/// Mutable twin of `lint::stmt_exprs` (expressions a statement evaluates in
/// place, not descending into child blocks). `pub(crate)`: also reused by
/// `fnval.rs`'s call-rewriting pass.
pub(crate) fn stmt_exprs_mut(s: &mut Stmt, f: &mut impl FnMut(&mut Expr)) {
    match &mut s.kind {
        StmtKind::Expr(e)
        | StmtKind::Assign(_, e)
        | StmtKind::AnnAssign { value: e, .. }
        | StmtKind::Return(Some(e))
        | StmtKind::Raise { message: e, .. } => f(e),
        StmtKind::If { cond, elifs, .. } => {
            f(cond);
            for (c, _) in elifs {
                f(c);
            }
        }
        StmtKind::For {
            start, end, step, ..
        } => {
            f(start);
            f(end);
            f(step);
        }
        StmtKind::ForEach { iterable, .. } => f(iterable),
        StmtKind::While { cond, .. } => f(cond),
        StmtKind::SetIndex {
            target,
            index,
            value,
        } => {
            f(target);
            f(index);
            f(value);
        }
        StmtKind::SetAttr { obj, value, .. } => {
            f(obj);
            f(value);
        }
        StmtKind::UnpackAssign { targets, value } => {
            for t in targets {
                f(t);
            }
            f(value);
        }
        StmtKind::Def { defaults, .. } => {
            for d in defaults {
                f(d);
            }
        }
        StmtKind::ClassDef { class_vars, .. } => {
            for (_, e) in class_vars {
                f(e);
            }
        }
        StmtKind::Return(None)
        | StmtKind::Reraise
        | StmtKind::Try { .. }
        | StmtKind::TryFinally { .. }
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Pass
        | StmtKind::Global(_)
        | StmtKind::Import(_) => {}
    }
}

/// Mutable twin of `lint::for_each_child_block` (every nested statement
/// block) — unconditionally descends into a nested `Def`'s body too (unlike
/// the `BlockScope`-aware original), which is exactly what lifting wants and
/// exactly what a scope-sensitive caller must NOT reuse as-is.
pub(crate) fn child_blocks_mut(s: &mut Stmt, f: &mut impl FnMut(&mut Vec<Stmt>)) {
    match &mut s.kind {
        StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
            for b in s.try_blocks_mut() {
                f(b);
            }
        }
        StmtKind::If {
            body,
            elifs,
            else_body,
            ..
        } => {
            f(body);
            for (_, b) in elifs {
                f(b);
            }
            if let Some(b) = else_body {
                f(b);
            }
        }
        StmtKind::For { body, .. }
        | StmtKind::ForEach { body, .. }
        | StmtKind::While { body, .. }
        | StmtKind::Def { body, .. } => f(body),
        StmtKind::ClassDef { methods, .. } => {
            for m in methods {
                f(&mut m.body);
            }
        }
        _ => {}
    }
}

/// Give every comprehension its own scope, as Python 3 does: `x = 5;
/// ys = [x * 2 for x in range(3)]` leaves `x` at 5. Each comprehension's loop
/// variables are renamed to names no program can write (`x` -> `x.c1`)
/// everywhere inside it, so they can't collide with, or leak into, the
/// enclosing function. Done here, in the front end every surface shares, so
/// the backends need no scoping of their own and can't disagree.
///
/// Python's rules, kept exactly:
/// - the first `for` clause's iterable is evaluated in the ENCLOSING scope
///   (`[x for x in x]` reads the outer `x`), so it is not renamed;
/// - everything else — later iterables, conditions, the element — sees the
///   comprehension's variables;
/// - a nested comprehension is its own scope that can read the outer one's
///   variables: inner comprehensions are renamed first, so their own
///   variables no longer match the outer names.
pub(crate) fn scope_comprehensions(program: &mut [Stmt]) {
    fn rename_uses(e: &mut Expr, vars: &BTreeSet<String>, id: usize) {
        match &mut e.kind {
            ExprKind::Name(n) if vars.contains(n.as_str()) => *n = format!("{n}.c{id}"),
            // A comprehension variable called like a function: `[f(1) for f in fs]`.
            ExprKind::Call(n, _) if vars.contains(n.as_str()) => *n = format!("{n}.c{id}"),
            _ => {}
        }
        crate::fnval::each_child_expr_mut(e, &mut |c| rename_uses(c, vars, id));
    }
    fn in_expr(e: &mut Expr, next: &mut usize) {
        // Inner comprehensions first.
        crate::fnval::each_child_expr_mut(e, &mut |c| in_expr(c, next));
        let (clauses, parts): (&mut Vec<crate::ast::CompClause>, Vec<&mut Expr>) =
            match &mut e.kind {
                ExprKind::ListComp { element, clauses }
                | ExprKind::SetComp { element, clauses } => (clauses, vec![&mut **element]),
                ExprKind::DictComp {
                    key,
                    value,
                    clauses,
                } => (clauses, vec![&mut **key, &mut **value]),
                _ => return,
            };
        let vars: BTreeSet<String> = clauses
            .iter()
            .filter_map(|c| match c {
                crate::ast::CompClause::For { vars, .. } => Some(vars.clone()),
                crate::ast::CompClause::If(_) => None,
            })
            .flatten()
            .collect();
        if vars.is_empty() {
            return;
        }
        *next += 1;
        let id = *next;
        for (i, c) in clauses.iter_mut().enumerate() {
            match c {
                crate::ast::CompClause::For { vars: bound, iter } => {
                    for v in bound.iter_mut() {
                        *v = format!("{v}.c{id}");
                    }
                    if i > 0 {
                        rename_uses(iter, &vars, id);
                    }
                }
                crate::ast::CompClause::If(cond) => rename_uses(cond, &vars, id),
            }
        }
        for p in parts {
            rename_uses(p, &vars, id);
        }
    }
    fn in_stmts(stmts: &mut [Stmt], next: &mut usize) {
        for s in stmts {
            stmt_exprs_mut(s, &mut |e| in_expr(e, next));
            child_blocks_mut(s, &mut |b| in_stmts(b, next));
        }
    }
    in_stmts(program, &mut 0);
}

/// Lift the nested functions out of one function, converting captures into
/// leading parameters. Lifted functions (deepest first) are pushed to `out`.
fn lift_in_function(
    def_stmt: &mut Stmt,
    names: &mut BTreeSet<String>,
    out: &mut Vec<Stmt>,
) -> Result<(), CompileError> {
    let StmtKind::Def { params, body, .. } = &mut def_stmt.kind else {
        return Ok(());
    };

    // Split this body into the statements we keep and the defs we lift.
    let mut nested: Vec<Stmt> = Vec::new();
    let mut kept: Vec<Stmt> = Vec::new();
    for s in std::mem::take(body) {
        if matches!(s.kind, StmtKind::Def { .. }) {
            nested.push(s);
        } else {
            kept.push(s);
        }
    }
    if nested.is_empty() {
        *body = kept;
        return Ok(());
    }
    let outer_locals = function_locals(params, &kept);
    let def_name = |s: &Stmt| match &s.kind {
        StmtKind::Def { name, .. } => name.clone(),
        _ => unreachable!(),
    };
    let siblings: BTreeSet<String> = nested.iter().map(def_name).collect();

    // What each nested function captures from THIS function's locals.
    let mut caps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for g in &nested {
        let StmtKind::Def {
            name,
            params: gp,
            body: gb,
            ..
        } = &g.kind
        else {
            unreachable!()
        };
        let free = free_vars_of(gp, gb);
        caps.insert(
            name.clone(),
            free.intersection(&outer_locals).cloned().collect(),
        );
    }

    // A nested function that CALLS a capturing sibling must also receive that
    // sibling's captures so it can pass them along. Iterate to a fixpoint.
    loop {
        let mut changed = false;
        for g in &nested {
            let name = def_name(g);
            let StmtKind::Def { body: gb, .. } = &g.kind else {
                unreachable!()
            };
            let mut called = BTreeSet::new();
            collect_calls(gb, &mut called);
            let mut add: BTreeSet<String> = BTreeSet::new();
            for h in called.intersection(&siblings) {
                if h != &name
                    && let Some(hc) = caps.get(h)
                {
                    add.extend(hc.iter().cloned());
                }
            }
            let entry = caps.get_mut(&name).expect("seeded above");
            let before = entry.len();
            entry.extend(add);
            if entry.len() != before {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // A pass-through capture can't survive a same-named local in the middle
    // function — it would pass its own value instead of the enclosing one.
    for g in &nested {
        let StmtKind::Def {
            name,
            params: gp,
            body: gb,
            ..
        } = &g.kind
        else {
            unreachable!()
        };
        let own = function_locals(gp, gb);
        if let Some(c) = caps[name].iter().find(|c| own.contains(*c)) {
            return Err(CompileError::at(
                g.line,
                format!(
                    "nested function '{name}' has its own '{c}', which shadows the \
                     '{c}' a function it calls captures — rename one of them"
                ),
            ));
        }
    }

    let cap_args: BTreeMap<String, Vec<String>> = caps
        .iter()
        .map(|(k, v)| (k.clone(), v.iter().cloned().collect()))
        .collect();

    // Pass the captures at every call site (in this body and in the lifted
    // functions, including recursive and sibling calls).
    rewrite_calls(&mut kept, &cap_args);
    for g in &mut nested {
        if let StmtKind::Def { body: gb, .. } = &mut g.kind {
            rewrite_calls(gb, &cap_args);
        }
    }

    // Captures become leading parameters, then lift (recursing first so a
    // deeper function is emitted before the one that calls it).
    for mut g in nested {
        let name = def_name(&g);
        if let StmtKind::Def {
            params: gp,
            param_types,
            ..
        } = &mut g.kind
        {
            let cs = &cap_args[&name];
            let mut np = cs.clone();
            np.append(gp);
            *gp = np;
            let mut nt: Vec<Option<Expr>> = cs.iter().map(|_| None).collect();
            nt.append(param_types);
            *param_types = nt;
        }
        if !names.insert(name.clone()) {
            return Err(CompileError::at(
                g.line,
                format!(
                    "a function named '{name}' is already defined — nested \
                     function names must be unique (no shadowing yet)"
                ),
            ));
        }
        lift_in_function(&mut g, names, out)?;
        out.push(g);
    }
    *body = kept;
    Ok(())
}

/// The constants `from math import ...` can bind, with CPython's exact values
/// (the same ones `math.pi` / `math.e` / `math.tau` compile to).
pub(crate) const MATH_CONSTANTS: &[(&str, f64)] = &[
    ("pi", std::f64::consts::PI),
    ("e", std::f64::consts::E),
    ("tau", std::f64::consts::TAU),
];

/// `from math import pi` binds the name `pi` to a float where the import
/// runs, exactly as CPython does — so it lowers to `pi = 3.141592653589793`
/// at that spot (a local inside a function, a module variable at top level),
/// and every backend handles it as the ordinary assignment it is. Function
/// imports (`from math import sqrt`) stay in the `Import`, as before.
fn bind_math_constants(stmts: &mut Vec<Stmt>) {
    let mut out = Vec::with_capacity(stmts.len());
    for mut s in std::mem::take(stmts) {
        match &mut s.kind {
            StmtKind::Import(names) => {
                let mut binds = Vec::new();
                names.retain(|n| match n.split_once(':') {
                    Some(("math", c)) => match MATH_CONSTANTS.iter().find(|(k, _)| *k == c) {
                        Some(&(_, v)) => {
                            binds.push((c.to_string(), v));
                            false
                        }
                        None => true,
                    },
                    _ => true,
                });
                let (line, span) = (s.line, s.span);
                if !names.is_empty() {
                    out.push(s);
                }
                for (name, v) in binds {
                    let value = Expr {
                        kind: ExprKind::Float(v),
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    };
                    out.push(Stmt {
                        kind: StmtKind::Assign(name, value),
                        line,
                        span,
                    });
                }
                continue;
            }
            StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
                for b in s.try_blocks_mut() {
                    bind_math_constants(b);
                }
            }
            StmtKind::If {
                body,
                elifs,
                else_body,
                ..
            } => {
                bind_math_constants(body);
                for (_, b) in elifs {
                    bind_math_constants(b);
                }
                if let Some(b) = else_body {
                    bind_math_constants(b);
                }
            }
            StmtKind::For { body, .. }
            | StmtKind::ForEach { body, .. }
            | StmtKind::While { body, .. }
            | StmtKind::Def { body, .. } => bind_math_constants(body),
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    bind_math_constants(&mut m.body);
                }
            }
            _ => {}
        }
        out.push(s);
    }
    *stmts = out;
}

/// Lift every nested function to module level (converting captures to leading
/// parameters). Statement order is preserved: each lifted function is inserted
/// just before the function it came out of, so the step debugger — which
/// registers a `def` when it executes it — still sees definitions before use.
/// Drop docstrings: a block's first statement when it is just a string (the
/// module, every def and method). Nothing reads them at runtime (no
/// `__doc__` yet), so no backend needs to see them.
pub(crate) fn drop_docstrings(block: &mut Vec<Stmt>) {
    if let Some(first) = block.first()
        && let StmtKind::Expr(e) = &first.kind
        && matches!(e.kind, ExprKind::Str(_))
    {
        let doc = block.remove(0);
        // `def f(): """Doc."""` alone: keep the body non-empty.
        if block.is_empty() {
            block.push(Stmt {
                kind: StmtKind::Pass,
                line: doc.line,
                span: doc.span,
            });
        }
    }
    for s in block.iter_mut() {
        child_blocks_mut(s, &mut drop_docstrings);
    }
}

/// Is `e` a number written straight into the source (`50`, `0.5`, `-2`)?
fn is_number_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Unary(crate::ast::UnOp::Neg, inner) => is_number_literal(inner),
        _ => false,
    }
}

/// `every(duration, fn)`: both backends take whole milliseconds, so the
/// duration becomes `int(d.millis)` here, once, for every surface. A bare
/// number is refused in the student's words, since `every(50, drive)` does
/// not say 50 of what (docs/UNITS.md, decided 2026-11-21). A program that
/// defines its own `every` is left alone.
fn lower_every(program: &mut [Stmt]) -> Result<(), CompileError> {
    let user_defined = program
        .iter()
        .any(|s| matches!(&s.kind, StmtKind::Def { name, .. } if name == "every"));
    if user_defined {
        return Ok(());
    }
    fn visit(e: &mut Expr, err: &mut Option<CompileError>) {
        crate::fnval::each_child_expr_mut(e, &mut |c| visit(c, err));
        if err.is_some() {
            return;
        }
        let line = e.line;
        if let ExprKind::Call(name, args) = &mut e.kind
            && name == "every"
            && args.len() == 2
        {
            if is_number_literal(&args[0]) {
                let n = match &args[0].kind {
                    ExprKind::Int(i) => i.to_string(),
                    ExprKind::Float(x) => format!("{x}"),
                    _ => "that number".into(),
                };
                let handler = match &args[1].kind {
                    ExprKind::Name(h) => h.clone(),
                    _ => "your_function".into(),
                };
                *err = Some(
                    CompileError::at(
                        line,
                        format!(
                            "every({n}, {handler}): {n} what? Say the unit: \
                             every(ms({n}), {handler}), with `from units import ms` at the top"
                        ),
                    )
                    .with_kind(crate::error::ErrorKind::Type),
                );
                return;
            }
            let d = args[0].clone();
            let millis = Expr {
                kind: ExprKind::Attr(Box::new(d), "millis".into()),
                line,
                span: args[0].span,
                full_span: args[0].full_span,
            };
            args[0] = Expr {
                kind: ExprKind::Call("int".into(), vec![millis]),
                line,
                span: args[0].span,
                full_span: args[0].full_span,
            };
        }
    }
    fn walk(stmts: &mut [Stmt], err: &mut Option<CompileError>) {
        for s in stmts.iter_mut() {
            stmt_exprs_mut(s, &mut |e| visit(e, err));
            child_blocks_mut(s, &mut |b| walk(b, err));
        }
    }
    let mut err = None;
    walk(program, &mut err);
    err.map_or(Ok(()), Err)
}

pub fn hoist_nested_functions(
    mut program: Vec<Stmt>,
    source: &str,
) -> Result<Vec<Stmt>, CompileError> {
    // Contracts first: their import is consumed before modules are spliced
    // (docs/CONTRACTS.md).
    crate::contracts::lower(&mut program, source)?;
    drop_docstrings(&mut program);
    crate::modules::lower_import_aliases(&mut program)?;
    crate::modules::lower_modules(&mut program)?;
    crate::modules::lower_slice_class(&mut program)?;
    crate::modules::lower_prelude_functions(&mut program)?;
    crate::modules::lower_properties(&mut program)?;
    crate::enums::lower_enums(&mut program)?;
    crate::hashing::lower_unhashable(&mut program);
    crate::setargs::lower_many_set_arguments(&mut program);
    lower_every(&mut program)?;
    bind_math_constants(&mut program);
    check_global_decls(&program)?;
    crate::attrs::check_attribute_sets(&program)?;
    scope_comprehensions(&mut program);
    let mut names: BTreeSet<String> = program
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Def { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    let mut out: Vec<Stmt> = Vec::new();
    for mut s in program {
        if matches!(s.kind, StmtKind::Def { .. }) {
            let mut lifted = Vec::new();
            lift_in_function(&mut s, &mut names, &mut lifted)?;
            out.extend(lifted);
        }
        out.push(s);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_refuses_a_bare_number_in_the_students_words() {
        let e = crate::compile_to_wat("def drive():\n    print(1)\nevery(50, drive)\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("every(50, drive): 50 what?"), "{e}");
        assert!(e.contains("every(ms(50), drive)"), "{e}");
    }

    #[test]
    fn every_takes_a_duration_on_both_backends() {
        let src = "from units import ms, seconds\ndef tick():\n    print(1)\nd = seconds(0.5)\nevery(ms(50), tick)\nevery(d, tick)\n";
        let wat = crate::compile_to_wat(src).expect("wasm");
        assert!(wat.contains("(call $every"), "{wat}");
        let ir = crate::compile_to_llvm_ir(src).expect("native");
        assert!(ir.contains("call void @p2w_host_every"), "{ir}");
    }

    #[test]
    fn a_program_with_its_own_every_is_left_alone() {
        let src = "def every(n, f):\n    return n\nprint(every(50, 3))\n";
        crate::compile_to_wat(src).expect("its own every");
    }

    use super::*;
    use crate::{lexer, parser};

    fn hoist(src: &str) -> Result<Vec<Stmt>, String> {
        let toks = lexer::lex(src).unwrap();
        let stmts = parser::parse(&toks).unwrap();
        hoist_nested_functions(stmts, src).map_err(|e| e.message)
    }

    /// Every top-level def, as (name, params) — and no nested defs survive.
    fn defs(stmts: &[Stmt]) -> Vec<(String, Vec<String>)> {
        for s in stmts {
            if let StmtKind::Def { body, .. } = &s.kind {
                assert!(
                    !body.iter().any(|b| matches!(b.kind, StmtKind::Def { .. })),
                    "a nested def survived hoisting"
                );
            }
        }
        stmts
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::Def { name, params, .. } => Some((name.clone(), params.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn lifts_a_non_capturing_nested_def() {
        let out = hoist("def outer():\n    def inner():\n        return 1\n    return inner()\n")
            .unwrap();
        assert_eq!(
            defs(&out),
            vec![("inner".into(), vec![]), ("outer".into(), vec![])]
        );
    }

    #[test]
    fn a_capture_becomes_a_leading_parameter() {
        let out = hoist(
            "def outer():\n    x = 5\n    def inner():\n        return x + 1\n    return inner()\n",
        )
        .unwrap();
        assert_eq!(
            defs(&out),
            vec![("inner".into(), vec!["x".into()]), ("outer".into(), vec![])]
        );
    }

    #[test]
    fn captures_prepend_before_existing_params_so_defaults_stay_trailing() {
        let out = hoist(
            "def outer(n):\n    def add(a, b=2):\n        return a + b + n\n    return add(1)\n",
        )
        .unwrap();
        assert_eq!(
            defs(&out),
            vec![
                ("add".into(), vec!["n".into(), "a".into(), "b".into()]),
                ("outer".into(), vec!["n".into()])
            ]
        );
    }

    #[test]
    fn multiple_captures_are_deterministic_and_sorted() {
        let out = hoist(
            "def outer():\n    b = 1\n    a = 2\n    def f():\n        return a + b\n    return f()\n",
        )
        .unwrap();
        assert_eq!(defs(&out)[0], ("f".into(), vec!["a".into(), "b".into()]));
    }

    #[test]
    fn a_deeper_function_threads_its_capture_through_the_middle() {
        // `deep` needs outer's `x`, so `mid` must receive it to pass along.
        let out = hoist(
            "def outer():\n    x = 7\n    def mid():\n        def deep():\n            return x\n        return deep()\n    return mid()\n",
        )
        .unwrap();
        let d = defs(&out);
        assert_eq!(d.iter().find(|(n, _)| n == "mid").unwrap().1, vec!["x"]);
        assert_eq!(d.iter().find(|(n, _)| n == "deep").unwrap().1, vec!["x"]);
    }

    #[test]
    fn calling_a_capturing_sibling_propagates_the_capture() {
        let out = hoist(
            "def outer():\n    x = 1\n    def a():\n        return b()\n    def b():\n        return x\n    return a()\n",
        )
        .unwrap();
        let d = defs(&out);
        // `a` doesn't read x itself, but must receive it to pass to `b`.
        assert_eq!(d.iter().find(|(n, _)| n == "a").unwrap().1, vec!["x"]);
        assert_eq!(d.iter().find(|(n, _)| n == "b").unwrap().1, vec!["x"]);
    }

    #[test]
    fn reading_a_global_or_calling_a_function_is_not_capture() {
        let hp = |src: &str| -> Vec<String> {
            let out = hoist(src).unwrap();
            defs(&out)
                .into_iter()
                .find(|(n, _)| n == "h")
                .expect("h was lifted")
                .1
        };
        // A module global isn't an enclosing local, so it isn't captured.
        assert!(hp("G = 1\ndef o():\n    def h():\n        return G\n    return h()\n").is_empty());
        // Nor is a call to another function.
        assert!(
            hp("def t():\n    return 1\ndef o():\n    def h():\n        return t()\n    return h()\n")
                .is_empty()
        );
    }

    #[test]
    fn a_shadowing_pass_through_is_a_clean_error() {
        // `a` must pass outer's y to `b`, but has its own y — ambiguous.
        let err = hoist(
            "def outer():\n    y = 1\n    def b():\n        return y\n    def a():\n        y = 99\n        return b()\n    return a()\n",
        )
        .unwrap_err();
        assert!(err.contains("shadows"), "{err}");
    }

    #[test]
    fn duplicate_nested_names_error() {
        let err = hoist(
            "def a():\n    def h():\n        return 1\n    return h()\ndef b():\n    def h():\n        return 2\n    return h()\n",
        )
        .unwrap_err();
        assert!(err.contains("already defined"), "{err}");
    }

    #[test]
    fn statement_order_is_preserved_with_the_lift_before_its_parent() {
        let out =
            hoist("x = 1\ndef o():\n    def i():\n        return 2\n    return i()\nprint(o())\n")
                .unwrap();
        // x = 1 stays first; `i` is inserted just before `o`; print stays last.
        assert!(matches!(out[0].kind, StmtKind::Assign(..)));
        assert_eq!(defs(&out), vec![("i".into(), vec![]), ("o".into(), vec![])]);
        assert!(matches!(out[3].kind, StmtKind::Expr(_)));
    }

    #[test]
    fn a_program_without_nested_defs_is_unchanged() {
        let out = hoist("def f():\n    return 1\nx = f()\nprint(x)\n").unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(defs(&out), vec![("f".into(), vec![])]);
    }

    /// CPython's three compile-time `global` errors, each naming the
    /// student's own variable and function.
    #[test]
    fn global_misplacements_are_cpython_syntax_errors() {
        let err = hoist("def f(x):\n    global x\n").unwrap_err();
        assert!(err.starts_with("name 'x' is parameter and global"), "{err}");
        let err = hoist("x = 0\ndef f():\n    print(x)\n    global x\n").unwrap_err();
        assert!(
            err.starts_with("name 'x' is used prior to global declaration"),
            "{err}"
        );
        assert!(err.contains("top of `f`"), "{err}");
        let err = hoist("def f():\n    x = 1\n    global x\n").unwrap_err();
        assert!(
            err.starts_with("name 'x' is assigned to before global"),
            "{err}"
        );
        let err = hoist("def f():\n    global x\n    x: int = 1\n").unwrap_err();
        assert!(
            err.starts_with("annotated name 'x' can't be global"),
            "{err}"
        );
        // Methods are checked too.
        let err = hoist("class C:\n    def m(self):\n        global self\n").unwrap_err();
        assert!(err.contains("parameter and global"), "{err}");
        // At module level a `global` is legal and changes nothing.
        assert!(hoist("global q\nq = 3\n").is_ok());
    }

    /// A comprehension's variables are renamed inside it and nowhere else:
    /// the first iterable keeps the enclosing name, a nested comprehension
    /// gets its own, and the statement after is untouched.
    #[test]
    fn comprehension_variables_get_their_own_names() {
        fn names(e: &Expr, out: &mut Vec<String>) {
            if let ExprKind::Name(n) = &e.kind {
                out.push(n.clone());
            }
            crate::lint::each_child_expr(e, &mut |c| names(c, out));
        }
        let out = hoist("x = [1, 2]\nys = [x + y for x in x for y in [x]]\nprint(x)\n").unwrap();
        let StmtKind::Assign(_, comp) = &out[1].kind else {
            unreachable!()
        };
        let ExprKind::ListComp { element, clauses } = &comp.kind else {
            unreachable!()
        };
        let mut used = Vec::new();
        names(element, &mut used);
        assert_eq!(used, vec!["x.c1", "y.c1"]);
        let crate::ast::CompClause::For { vars, iter } = &clauses[0] else {
            unreachable!()
        };
        assert_eq!(vars, &vec!["x.c1".to_string()]);
        // The first iterable is the enclosing `x`; the second sees the
        // comprehension's.
        assert!(matches!(&iter.kind, ExprKind::Name(n) if n == "x"));
        let crate::ast::CompClause::For { iter: second, .. } = &clauses[1] else {
            unreachable!()
        };
        let mut used = Vec::new();
        names(second, &mut used);
        assert_eq!(used, vec!["x.c1"]);
        // After the comprehension, `x` is still the module's.
        let StmtKind::Expr(call) = &out[2].kind else {
            unreachable!()
        };
        let mut used = Vec::new();
        names(call, &mut used);
        assert_eq!(used, vec!["x"]);

        // A nested comprehension: the inner `x` is its own, and the inner's
        // first iterable reads the outer comprehension's `x`.
        let out = hoist("zs = [[x for x in range(x)] for x in range(3)]\n").unwrap();
        let StmtKind::Assign(_, outer) = &out[0].kind else {
            unreachable!()
        };
        let ExprKind::ListComp { element, clauses } = &outer.kind else {
            unreachable!()
        };
        let crate::ast::CompClause::For { vars, .. } = &clauses[0] else {
            unreachable!()
        };
        let outer_x = vars[0].clone();
        let ExprKind::ListComp {
            element: inner_el,
            clauses: inner,
        } = &element.kind
        else {
            unreachable!()
        };
        let crate::ast::CompClause::For {
            vars: inner_vars,
            iter: inner_iter,
        } = &inner[0]
        else {
            unreachable!()
        };
        assert_ne!(inner_vars[0], outer_x);
        assert!(matches!(&inner_el.kind, ExprKind::Name(n) if *n == inner_vars[0]));
        let mut used = Vec::new();
        names(inner_iter, &mut used);
        assert_eq!(used, vec![outer_x]);
    }

    /// A nested def's `global x` is the module's `x`, never a capture of the
    /// enclosing function's local `x`.
    #[test]
    fn a_global_in_a_nested_def_is_not_captured() {
        let out = hoist(
            "x = 5\ndef outer():\n    x = 1\n    def inner():\n        global x\n        x = x + 10\n    inner()\n    return x\n",
        )
        .unwrap();
        assert_eq!(
            defs(&out),
            vec![("inner".into(), vec![]), ("outer".into(), vec![])]
        );
    }

    #[test]
    fn declared_globals_leave_function_locals() {
        let body = |src: &str| match hoist(src).unwrap().remove(0).kind {
            StmtKind::Def { params, body, .. } => (params, body),
            _ => unreachable!(),
        };
        let (params, b) = body("def f(n):\n    global total\n    total = total + n\n    k = 1\n");
        assert_eq!(
            function_locals(&params, &b),
            BTreeSet::from(["k".to_string(), "n".to_string()])
        );
        assert_eq!(declared_globals(&b), BTreeSet::from(["total".to_string()]));
        assert!(module_names_used(&params, &b).contains("total"));
    }
}
