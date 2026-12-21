//! Which instances can be a dict key or a set member.
//!
//! Python's rule: a class that defines `__eq__` and no `__hash__` of its own
//! gets `__hash__ = None`, so its instances are unhashable, even when a
//! parent class has a `__hash__`. A subclass that defines `__hash__` is
//! hashable again; a class with neither inherits whatever its parent has.
//!
//! Here that rule is written into the program once, before any backend sees
//! it: such a class is given a `__hash__` that raises CPython's TypeError.
//! Every surface then has one thing to do wherever a key is used: if the
//! instance's class resolves a `__hash__`, call it. The ordinary method
//! lookup along the class chain gives Python's answer in each of the cases
//! above.

use crate::ast::{Expr, ExprKind, Method, Stmt, StmtKind};

pub(crate) const HASH: &str = "__hash__";

pub(crate) fn lower_unhashable(program: &mut [Stmt]) {
    for stmt in program {
        let line = stmt.line;
        let StmtKind::ClassDef { name, methods, .. } = &mut stmt.kind else {
            continue;
        };
        let defines = |m: &str| methods.iter().any(|x| x.name == m);
        if !defines("__eq__") || defines(HASH) {
            continue;
        }
        let text = crate::messages::TYPE_UNHASHABLE
            .text
            .replace("{type}", crate::modules::display_name(name));
        let message = text
            .strip_prefix("TypeError: ")
            .expect("the unhashable message is a TypeError");
        methods.push(Method {
            name: HASH.to_string(),
            params: vec!["self".to_string()],
            defaults: Vec::new(),
            body: vec![Stmt {
                kind: StmtKind::Raise {
                    class: "TypeError".to_string(),
                    message: Expr {
                        kind: ExprKind::Str(message.to_string()),
                        line,
                        span: (0, 0),
                        full_span: (0, 0),
                    },
                },
                line,
                span: (0, 0),
            }],
            property: false,
        });
    }
}
