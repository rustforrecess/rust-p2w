//! Contracts (docs/CONTRACTS.md): `requires`, `invariant` and `implies`,
//! from `stdlib/contracts.py`, rewritten into ordinary checks before
//! anything else in the front end runs, so every surface (WASM, native,
//! the step debugger) checks them the same way.
//!
//! `requires(c)` and `invariant(c)` become `if not (c): raise
//! AssertionError(...)`, the message built from the student's own text of
//! the condition (sliced from the source, as CPython's
//! `ast.get_source_segment` gives it), the function or loop, the line, and
//! each variable's value. `implies(a, b)` becomes a call of a spliced
//! helper that evaluates both arguments, as CPython's function call does.
//!
//! `stdlib/contracts.py` is CPython's side and is never spliced: the
//! import is consumed here. It recovers the same facts from the calling
//! frame and builds the same messages.

use crate::ast::{BinOp, Expr, ExprKind, Stmt, StmtKind, UnOp};
use crate::error::{CompileError, ErrorKind};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Requires,
    Ensures,
    Invariant,
    Decreases,
    Implies,
}

const NAMES: &[(&str, Kind)] = &[
    ("requires", Kind::Requires),
    ("ensures", Kind::Ensures),
    ("invariant", Kind::Invariant),
    ("decreases", Kind::Decreases),
    ("implies", Kind::Implies),
];

/// The helper `implies(a, b)` becomes: a name no program can write.
const IMPLIES: &str = "contracts.implies";

fn kind_of(name: &str) -> Option<Kind> {
    NAMES.iter().find(|(n, _)| *n == name).map(|(_, k)| *k)
}

fn err(line: usize, message: String) -> CompileError {
    CompileError::at(line, message).with_kind(ErrorKind::Name)
}

fn mk(kind: ExprKind, line: usize) -> Expr {
    Expr {
        kind,
        line,
        span: (0, 0),
        full_span: (0, 0),
    }
}

struct Cx<'a> {
    /// Local names bound to contract functions (`from contracts import
    /// requires as r` binds `r`).
    local: BTreeMap<String, Kind>,
    /// Names bound to the module itself (`import contracts as c`).
    modules: BTreeSet<String>,
    source: &'a str,
    used_implies: bool,
}

/// Rewrite the contracts in `program` (docs/CONTRACTS.md). A program that
/// doesn't import `contracts` is left as it is.
pub fn lower(program: &mut Vec<Stmt>, source: &str) -> Result<(), CompileError> {
    let mut local = BTreeMap::new();
    let mut modules = BTreeSet::new();
    let mut keep = Vec::with_capacity(program.len());
    for mut s in std::mem::take(program) {
        if let StmtKind::Import(names) = &mut s.kind {
            let mut rest = Vec::new();
            for n in names.drain(..) {
                let (path, alias) = match n.split_once(" as ") {
                    Some((p, a)) => (p.to_string(), Some(a.to_string())),
                    None => (n.clone(), None),
                };
                match path.split_once(':') {
                    Some(("contracts", item)) => {
                        let k = kind_of(item).ok_or_else(|| {
                            err(
                                s.line,
                                format!(
                                    "`contracts` has requires, ensures, invariant, decreases and implies; \
                                     there's no `{item}`"
                                ),
                            )
                        })?;
                        local.insert(alias.unwrap_or_else(|| item.to_string()), k);
                    }
                    None if path == "contracts" => {
                        modules.insert(alias.unwrap_or(path));
                    }
                    _ => rest.push(n),
                }
            }
            if rest.is_empty() {
                continue;
            }
            *names = rest;
        }
        keep.push(s);
    }
    *program = keep;
    if local.is_empty() && modules.is_empty() {
        return Ok(());
    }
    let mut cx = Cx {
        local,
        modules,
        source,
        used_implies: false,
    };
    cx.block(program, None, None)?;
    if cx.used_implies {
        program.insert(0, implies_def());
    }
    Ok(())
}

/// `def contracts.implies(a, b): return not a or b`: both arguments are
/// evaluated before the call, as in CPython.
fn implies_def() -> Stmt {
    let name = |n: &str| mk(ExprKind::Name(n.to_string()), 0);
    let value = mk(
        ExprKind::Bin(
            BinOp::Or,
            Box::new(mk(ExprKind::Unary(UnOp::Not, Box::new(name("a"))), 0)),
            Box::new(name("b")),
        ),
        0,
    );
    Stmt {
        kind: StmtKind::Def {
            name: IMPLIES.to_string(),
            params: vec!["a".to_string(), "b".to_string()],
            param_types: vec![None, None],
            defaults: Vec::new(),
            return_type: None,
            body: vec![Stmt {
                kind: StmtKind::Return(Some(value)),
                line: 0,
                span: (0, 0),
            }],
        },
        line: 0,
        span: (0, 0),
    }
}

impl Cx<'_> {
    /// The contract a call names, if it is one: `requires(c)` through a
    /// local name, or `contracts.requires(c)` through the module.
    fn contract(&self, e: &Expr) -> Option<(Kind, Vec<Expr>)> {
        match &e.kind {
            ExprKind::Call(n, args) => self.local.get(n).map(|k| (*k, args.clone())),
            ExprKind::MethodCall(obj, m, args) => match &obj.kind {
                ExprKind::Name(o) if self.modules.contains(o) => {
                    kind_of(m).map(|k| (k, args.clone()))
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn block(
        &mut self,
        stmts: &mut [Stmt],
        func: Option<&str>,
        loop_line: Option<usize>,
    ) -> Result<(), CompileError> {
        for s in stmts.iter_mut() {
            // A contract on its own line becomes its check.
            if let StmtKind::Expr(e) = &s.kind
                && let Some((kind, args)) = self.contract(e)
                && kind != Kind::Implies
            {
                *s = self.check(kind, args, s.line, func, loop_line)?;
                continue;
            }
            // `implies` anywhere in an expression; any other contract used
            // as a value is refused.
            let mut found: Result<(), CompileError> = Ok(());
            let line = s.line;
            crate::hoist::stmt_exprs_mut(s, &mut |e| {
                if found.is_ok() {
                    found = self.rewrite_expr(e, line);
                }
            });
            found?;
            match &mut s.kind {
                StmtKind::Def { name, body, .. } => {
                    let name = name.clone();
                    self.block(body, Some(&name), None)?;
                }
                StmtKind::ClassDef { methods, .. } => {
                    for m in methods {
                        let name = m.name.clone();
                        self.block(&mut m.body, Some(&name), None)?;
                    }
                }
                StmtKind::While { body, .. }
                | StmtKind::For { body, .. }
                | StmtKind::ForEach { body, .. } => {
                    self.block(body, func, Some(line))?;
                }
                _ => {
                    let mut result = Ok(());
                    crate::hoist::child_blocks_mut(s, &mut |b| {
                        if result.is_ok() {
                            result = self.block(b, func, loop_line);
                        }
                    });
                    result?;
                }
            }
        }
        Ok(())
    }

    fn rewrite_expr(&mut self, e: &mut Expr, line: usize) -> Result<(), CompileError> {
        let mut result = Ok(());
        crate::fnval::each_child_expr_mut(e, &mut |c| {
            if result.is_ok() {
                result = self.rewrite_expr(c, line);
            }
        });
        result?;
        if let Some((kind, args)) = self.contract(e) {
            if kind != Kind::Implies {
                return Err(err(
                    e.line.max(line),
                    format!(
                        "`{}` is a statement on its own line, not a value",
                        NAMES
                            .iter()
                            .find(|(_, k)| *k == kind)
                            .map(|(n, _)| *n)
                            .unwrap_or("?")
                    ),
                ));
            }
            if args.len() != 2 {
                return Err(err(
                    e.line.max(line),
                    "`implies` takes two conditions, like implies(a, b)".into(),
                ));
            }
            self.used_implies = true;
            e.kind = ExprKind::Call(IMPLIES.to_string(), args);
        }
        Ok(())
    }

    /// The check a contract line becomes.
    fn check(
        &mut self,
        kind: Kind,
        mut args: Vec<Expr>,
        line: usize,
        func: Option<&str>,
        loop_line: Option<usize>,
    ) -> Result<Stmt, CompileError> {
        let what = NAMES
            .iter()
            .find(|(_, k)| *k == kind)
            .map(|(n, _)| *n)
            .unwrap_or("?");
        match kind {
            Kind::Ensures => {
                return Err(err(
                    line,
                    "`ensures` goes on the `def`, as a decorator: @ensures(lambda n, result: ...)"
                        .into(),
                ));
            }
            Kind::Decreases => {
                return Err(err(line, "`decreases` comes in a later step".into()));
            }
            _ => {}
        }
        if args.len() != 1 {
            return Err(err(
                line,
                format!("`{what}` takes one condition, like {what}(n >= 0)"),
            ));
        }
        let mut cond = args.remove(0);
        // `implies` inside the condition.
        self.rewrite_expr(&mut cond, line)?;
        let text = self.text(&cond);
        let names = names_in(&cond);
        let head = match (kind, func, loop_line) {
            (Kind::Requires, Some(f), _) => format!("`{f}` needs {text}"),
            (Kind::Requires, None, _) => {
                return Err(err(
                    line,
                    "`requires` belongs in a function's first lines".into(),
                ));
            }
            (Kind::Invariant, _, Some(l)) => format!("the loop on line {l} should keep {text}"),
            (Kind::Invariant, _, None) => {
                return Err(err(
                    line,
                    "`invariant` belongs in a loop's first lines".into(),
                ));
            }
            _ => unreachable!("handled above"),
        };
        let joiner = if kind == Kind::Requires {
            ", but was called with "
        } else {
            ", but "
        };
        let str_lit = |s: String| mk(ExprKind::Str(s), line);
        let mut message = str_lit(head);
        let add = |a: Expr, b: Expr| mk(ExprKind::Bin(BinOp::Add, Box::new(a), Box::new(b)), line);
        for (i, n) in names.iter().enumerate() {
            let lead = if i == 0 {
                joiner.to_string()
            } else {
                ", ".to_string()
            };
            message = add(message, str_lit(format!("{lead}{n} = ")));
            message = add(
                message,
                mk(
                    ExprKind::Call("str".into(), vec![mk(ExprKind::Name(n.clone()), line)]),
                    line,
                ),
            );
        }
        message = add(message, str_lit(format!(" (line {line}).")));
        Ok(Stmt {
            kind: StmtKind::If {
                cond: mk(ExprKind::Unary(UnOp::Not, Box::new(cond)), line),
                body: vec![Stmt {
                    kind: StmtKind::Raise {
                        class: "AssertionError".into(),
                        message,
                    },
                    line,
                    span: (0, 0),
                }],
                elifs: Vec::new(),
                else_body: None,
            },
            line,
            span: (0, 0),
        })
    }

    /// The student's own text of an expression.
    fn text(&self, e: &Expr) -> String {
        let (a, b) = e.full_span;
        self.source.get(a..b).unwrap_or("?").to_string()
    }
}

/// The variables an expression reads, each once, in the order they first
/// appear in the source (CPython's side sorts the same way): not the ones a
/// comprehension inside it binds, and not the names of functions called.
fn names_in(e: &Expr) -> Vec<String> {
    fn walk(e: &Expr, bound: &BTreeSet<String>, out: &mut Vec<(usize, String)>) {
        match &e.kind {
            ExprKind::Name(n) => {
                if !bound.contains(n) {
                    out.push((e.full_span.0, n.clone()));
                }
            }
            ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
                let mut inner = bound.clone();
                for c in clauses {
                    if let crate::ast::CompClause::For { vars, .. } = c {
                        inner.extend(vars.iter().cloned());
                    }
                }
                comp_clauses(clauses, bound, &inner, out);
                walk(element, &inner, out);
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                let mut inner = bound.clone();
                for c in clauses {
                    if let crate::ast::CompClause::For { vars, .. } = c {
                        inner.extend(vars.iter().cloned());
                    }
                }
                comp_clauses(clauses, bound, &inner, out);
                walk(key, &inner, out);
                walk(value, &inner, out);
            }
            _ => crate::lint::each_child_expr(e, &mut |c| walk(c, bound, out)),
        }
    }
    // The first clause's iterable is read outside the comprehension, the
    // rest inside it (Python's scoping, as hoist::scope_comprehensions).
    fn comp_clauses(
        clauses: &[crate::ast::CompClause],
        outer: &BTreeSet<String>,
        inner: &BTreeSet<String>,
        out: &mut Vec<(usize, String)>,
    ) {
        for (i, c) in clauses.iter().enumerate() {
            match c {
                crate::ast::CompClause::For { iter, .. } => {
                    walk(iter, if i == 0 { outer } else { inner }, out);
                }
                crate::ast::CompClause::If(cond) => walk(cond, inner, out),
            }
        }
    }
    let mut found = Vec::new();
    walk(e, &BTreeSet::new(), &mut found);
    found.sort_by_key(|(at, _)| *at);
    let mut out: Vec<String> = Vec::new();
    for (_, n) in found {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    fn refusal(src: &str) -> String {
        crate::compile_to_wat(src).unwrap_err()
    }

    #[test]
    fn contracts_in_the_wrong_place_say_where_they_go() {
        let h = "from contracts import requires, invariant, ensures, decreases, implies\n";
        assert!(
            refusal(&format!("{h}requires(1 > 0)\n"))
                .contains("`requires` belongs in a function's first lines")
        );
        assert!(
            refusal(&format!(
                "{h}def f(n: int) -> int:\n    invariant(n > 0)\n    return n\n"
            ))
            .contains("`invariant` belongs in a loop's first lines")
        );
        assert!(
            refusal(&format!(
                "{h}def f(n: int) -> int:\n    x = requires(n > 0)\n    return n\n"
            ))
            .contains("`requires` is a statement on its own line, not a value")
        );
        assert!(
            refusal(&format!(
                "{h}def f(n: int) -> bool:\n    return implies(n > 0)\n"
            ))
            .contains("`implies` takes two conditions")
        );
        assert!(refusal("from contracts import assume\n").contains("there's no `assume`"));
    }

    #[test]
    fn a_program_without_contracts_is_untouched() {
        let src = "def requires(n: int) -> int:\n    return n\n\n\nprint(requires(3))\n";
        assert!(crate::compile_to_wat(src).is_ok());
    }
}
