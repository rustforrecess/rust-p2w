//! Set methods given several arguments at once.
//!
//! CPython lets six set methods take any number of iterables:
//! `a.union(b, c)`, `intersection`, `difference`, and the in-place
//! `update`, `intersection_update`, `difference_update`. Every backend has
//! the one-argument form, so the longer call is written out in terms of it
//! here, once, before any backend sees it:
//!
//! ```text
//! a.union(b, c)                ->  a.union(b).union(c)
//! a.intersection(b, c)         ->  a.intersection(b).intersection(c)
//! a.difference(b, c)           ->  a.difference(b).difference(c)
//! a.update(b, c)               ->  a.update(set(b).union(c))
//! a.intersection_update(b, c)  ->  a.intersection_update(set(b).intersection(c))
//! a.difference_update(b, c)    ->  a.difference_update(set(b).union(c))
//! ```
//!
//! The receiver and each argument are still evaluated once, left to right.
//! (One narrowing: CPython evaluates every argument before it looks at any
//! of them, so an argument that isn't iterable is reported here before a
//! later argument's own side effects run.)
//!
//! Only the method name is known here, not what the receiver is. So a
//! program in which some class defines a method by one of these names is
//! left alone for that name: there the call may be the class's own, with
//! arguments that mean something else.

use std::collections::BTreeSet;

use crate::ast::{Expr, ExprKind, Stmt, StmtKind};

/// The new-set methods, which chain.
const CHAINED: [&str; 3] = ["union", "intersection", "difference"];

/// The in-place methods, and the method that folds their arguments into
/// the one set they are given.
const IN_PLACE: [(&str, &str); 3] = [
    ("update", "union"),
    ("intersection_update", "intersection"),
    ("difference_update", "union"),
];

pub(crate) fn lower_many_set_arguments(program: &mut [Stmt]) {
    let mut taken = BTreeSet::new();
    class_methods(program, &mut taken);
    each_expr(program, &mut |e| rewrite(e, &taken));
}

/// Every method name a class in the program defines.
fn class_methods(stmts: &[Stmt], out: &mut BTreeSet<String>) {
    for s in stmts {
        if let StmtKind::ClassDef { methods, .. } = &s.kind {
            out.extend(methods.iter().map(|m| m.name.clone()));
        }
    }
}

fn rewrite(e: &mut Expr, taken: &BTreeSet<String>) {
    let ExprKind::MethodCall(_, method, args) = &e.kind else {
        return;
    };
    if args.len() < 2 || taken.contains(method) {
        return;
    }
    let fold = if CHAINED.contains(&method.as_str()) {
        None
    } else if let Some((_, fold)) = IN_PLACE.iter().find(|(m, _)| m == method) {
        Some(*fold)
    } else {
        return;
    };
    let (line, span, full_span) = (e.line, e.span, e.full_span);
    let at = |kind| Expr {
        kind,
        line,
        span,
        full_span,
    };
    let ExprKind::MethodCall(recv, method, args) = std::mem::replace(&mut e.kind, ExprKind::Int(0))
    else {
        unreachable!("checked above")
    };
    let mut args = args.into_iter();
    e.kind = match fold {
        None => {
            let mut call = recv;
            for arg in args {
                call = Box::new(at(ExprKind::MethodCall(call, method.clone(), vec![arg])));
            }
            call.kind
        }
        Some(fold) => {
            let first = args.next().expect("two or more arguments");
            let mut all = at(ExprKind::Call("set".to_string(), vec![first]));
            for arg in args {
                all = at(ExprKind::MethodCall(
                    Box::new(all),
                    fold.to_string(),
                    vec![arg],
                ));
            }
            ExprKind::MethodCall(recv, method, vec![all])
        }
    };
}

/// Visit every expression in `stmts`, children before parents, descending
/// into nested blocks and method bodies.
fn each_expr(stmts: &mut [Stmt], f: &mut impl FnMut(&mut Expr)) {
    fn visit(e: &mut Expr, f: &mut impl FnMut(&mut Expr)) {
        crate::fnval::each_child_expr_mut(e, &mut |c| visit(c, f));
        f(e);
    }
    for s in stmts.iter_mut() {
        crate::hoist::stmt_exprs_mut(s, &mut |e| visit(e, f));
        crate::hoist::child_blocks_mut(s, &mut |b| each_expr(b, f));
    }
}
