//! Variables a program might read before they have a value.
//!
//! CPython raises NameError (UnboundLocalError) at such a read. Both backends
//! keep these variables in a slot that can say "not set" (null in the
//! browser, 0 natively; never a raw int or float) and check it at each read.
//! Every other variable is proved set and costs nothing.
//!
//! Conservative: an assignment inside a loop doesn't count after it, since
//! the loop may run zero times.

use std::collections::HashSet;

use crate::ast::{CompClause, Expr, ExprKind, Stmt, StmtKind};

/// The names `body` may read before assigning them, added to `out`. `defined`
/// holds the names assigned on every path so far; a name that is never
/// assigned here (a global, a function) is reported too, for the caller to
/// sort out.
pub(crate) fn maybe_unset_reads(
    body: &[Stmt],
    defined: &mut HashSet<String>,
    out: &mut HashSet<String>,
) {
    for st in body {
        match &st.kind {
            StmtKind::Assign(name, e) | StmtKind::AnnAssign { name, value: e, .. } => {
                reads(e, defined, out);
                defined.insert(name.clone());
            }
            StmtKind::Expr(e) | StmtKind::Return(Some(e)) => reads(e, defined, out),
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => {
                reads(cond, defined, out);
                let mut arms = vec![body];
                for (c, b) in elifs {
                    reads(c, defined, out);
                    arms.push(b);
                }
                arms.extend(else_body);
                // After the `if`: what every arm that gets to its end has
                // assigned. With no `else`, the arm that does nothing counts.
                let mut after: Option<HashSet<String>> =
                    else_body.is_none().then(|| defined.clone());
                for arm in arms {
                    let mut d = defined.clone();
                    maybe_unset_reads(arm, &mut d, out);
                    if !arm.iter().any(crate::parser::never_finishes) {
                        after = Some(match after {
                            Some(a) => a.intersection(&d).cloned().collect(),
                            None => d,
                        });
                    }
                }
                if let Some(a) = after {
                    *defined = a;
                }
            }
            // The body may stop before any of its lines, so a clause starts
            // with only what was set before it. After the statement: what
            // every way through has set.
            StmtKind::Try {
                body,
                handlers,
                else_body,
            } => {
                let mut whole = defined.clone();
                maybe_unset_reads(body, &mut whole, out);
                maybe_unset_reads(else_body, &mut whole, out);
                let ends = |b: &[Stmt]| b.iter().any(crate::parser::never_finishes);
                let mut after = (!ends(body) && !ends(else_body)).then_some(whole);
                for h in handlers {
                    let mut d = defined.clone();
                    maybe_unset_reads(&h.body, &mut d, out);
                    if !ends(&h.body) {
                        after = Some(match after {
                            Some(a) => a.intersection(&d).cloned().collect(),
                            None => d,
                        });
                    }
                }
                if let Some(a) = after {
                    *defined = a;
                }
            }
            StmtKind::TryFinally { body, finally } => {
                let mut whole = defined.clone();
                maybe_unset_reads(body, &mut whole, out);
                maybe_unset_reads(finally, &mut defined.clone(), out);
                // It can only be reported twice: the second walk knows more.
                maybe_unset_reads(finally, &mut whole, out);
                *defined = whole;
            }
            StmtKind::While { cond, body } => {
                reads(cond, defined, out);
                let mut d = defined.clone();
                maybe_unset_reads(body, &mut d, out);
            }
            StmtKind::For {
                var,
                start,
                end,
                step,
                body,
                ..
            } => {
                reads(start, defined, out);
                reads(end, defined, out);
                reads(step, defined, out);
                let mut d = defined.clone();
                d.insert(var.clone());
                maybe_unset_reads(body, &mut d, out);
            }
            StmtKind::ForEach {
                var,
                iterable,
                body,
            } => {
                reads(iterable, defined, out);
                let mut d = defined.clone();
                d.insert(var.clone());
                maybe_unset_reads(body, &mut d, out);
            }
            StmtKind::SetIndex {
                target,
                index,
                value,
            } => {
                reads(target, defined, out);
                reads(index, defined, out);
                reads(value, defined, out);
            }
            StmtKind::SetAttr { obj, value, .. } => {
                reads(obj, defined, out);
                reads(value, defined, out);
            }
            StmtKind::UnpackAssign { targets, value } => {
                reads(value, defined, out);
                for t in targets {
                    if let ExprKind::Name(n) = &t.kind {
                        defined.insert(n.clone());
                    } else {
                        reads(t, defined, out);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Module variables a function or method may read before the module has
/// assigned them: an early call, or a method of an object built early. Not
/// the ones assigned by the module's first statements, before anything that
/// could run the program's own functions.
pub(crate) fn globals_read_early(stmts: &[Stmt]) -> HashSet<String> {
    let mut read = HashSet::new();
    let mut own = HashSet::new();
    let mut function = |params: &[String], body: &[Stmt]| {
        // A local is not the module's variable, set or not.
        let locals = crate::hoist::function_locals(params, body);
        let mut reads = HashSet::new();
        maybe_unset_reads(body, &mut locals.into_iter().collect(), &mut reads);
        read.extend(reads);
    };
    for s in stmts {
        match &s.kind {
            StmtKind::Def {
                name, params, body, ..
            } => {
                own.insert(name.as_str());
                function(params, body);
            }
            StmtKind::ClassDef { name, methods, .. } => {
                own.insert(name.as_str());
                for m in methods {
                    function(&m.params, &m.body);
                }
            }
            _ => {}
        }
    }
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(name, value) | StmtKind::AnnAssign { name, value, .. } => {
                if runs_own_code(value, &own) {
                    break;
                }
                read.remove(name);
            }
            StmtKind::Def { .. } | StmtKind::ClassDef { .. } | StmtKind::Import(_) => {}
            _ => break,
        }
    }
    read
}

/// Could evaluating `e` call one of the program's `own` functions? Only a
/// plain value or a builtin call on plain values is sure not to.
fn runs_own_code(e: &Expr, own: &HashSet<&str>) -> bool {
    let any = |es: &[Expr]| es.iter().any(|e| runs_own_code(e, own));
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Str(_)
        | ExprKind::Name(_) => false,
        ExprKind::Unary(_, a) | ExprKind::Attr(a, _) | ExprKind::Kwarg(_, a) => {
            runs_own_code(a, own)
        }
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => {
            runs_own_code(a, own) || runs_own_code(b, own)
        }
        ExprKind::Chain(_, es, _) | ExprKind::List(es) | ExprKind::Tuple(es) => any(es),
        ExprKind::Dict(pairs) => pairs
            .iter()
            .any(|(k, v)| runs_own_code(k, own) || runs_own_code(v, own)),
        ExprKind::Call(name, args) => own.contains(name.as_str()) || any(args),
        _ => true,
    }
}

fn reads(e: &Expr, defined: &HashSet<String>, out: &mut HashSet<String>) {
    match &e.kind {
        ExprKind::Name(n) => {
            if !defined.contains(n) {
                out.insert(n.clone());
            }
        }
        ExprKind::Unary(_, i) => reads(i, defined, out),
        ExprKind::Bin(_, a, b) => {
            reads(a, defined, out);
            reads(b, defined, out);
        }
        ExprKind::Chain(_, parts, _) => {
            for p in parts {
                reads(p, defined, out);
            }
        }
        ExprKind::Call(_, args) | ExprKind::List(args) | ExprKind::Tuple(args) => {
            for a in args {
                reads(a, defined, out);
            }
        }
        ExprKind::MethodCall(obj, _, args) => {
            reads(obj, defined, out);
            for a in args {
                reads(a, defined, out);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                reads(k, defined, out);
                reads(v, defined, out);
            }
        }
        ExprKind::Index(a, b) => {
            reads(a, defined, out);
            reads(b, defined, out);
        }
        ExprKind::Slice {
            obj,
            start,
            stop,
            step,
        } => {
            reads(obj, defined, out);
            for o in [start, stop, step].into_iter().flatten() {
                reads(o, defined, out);
            }
        }
        ExprKind::Attr(a, _) | ExprKind::Kwarg(_, a) => reads(a, defined, out),
        ExprKind::IfExp { cond, then, orelse } => {
            reads(cond, defined, out);
            reads(then, defined, out);
            reads(orelse, defined, out);
        }
        ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
            let inner = clause_reads(clauses, defined, out);
            reads(element, &inner, out);
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            let inner = clause_reads(clauses, defined, out);
            reads(key, &inner, out);
            reads(value, &inner, out);
        }
        _ => {}
    }
}

/// The reads in a comprehension's clauses; returns `defined` with the
/// comprehension's own variables, for its element.
fn clause_reads(
    clauses: &[CompClause],
    defined: &HashSet<String>,
    out: &mut HashSet<String>,
) -> HashSet<String> {
    let mut inner = defined.clone();
    for c in clauses {
        match c {
            CompClause::For { vars, iter } => {
                reads(iter, &inner, out);
                inner.extend(vars.iter().cloned());
            }
            CompClause::If(e) => reads(e, &inner, out),
        }
    }
    inner
}
