//! What the parser can't see one line at a time about `try`: how the name in
//! `as e` is used, what leaves a `finally`, and what an `__exit__` does with
//! the error it is told about (docs/EXCEPTIONS.md, "What is refused").
//!
//! Every surface reads programs through the parser, so a program refused here
//! is refused the same way on all of them.

use std::collections::BTreeSet;

use crate::ast::{BinOp, CompClause, Expr, ExprKind, Handler, Method, Stmt, StmtKind};
use crate::error::{CompileError, ErrorKind};
use crate::lint::{BlockScope, for_each_child_block, stmt_exprs};

type Result<T> = std::result::Result<T, CompileError>;

pub(crate) fn check(program: &[Stmt]) -> Result<()> {
    class_names_are_pythons(program)?;
    scope(program, &[])
}

fn refuse<T>(line: usize, words: impl Into<String>) -> Result<T> {
    Err(CompileError::at(line, words).with_kind(ErrorKind::NotSupported))
}

/// The name `as` gives the error of this clause.
pub(crate) fn error_name(h: &Handler) -> Option<&str> {
    match h.body.first().map(|s| &s.kind) {
        Some(StmtKind::Assign(name, e)) if is_error_text(e) => Some(name),
        _ => None,
    }
}

pub(crate) fn is_error_text(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Call(f, _) if f == crate::parser::ERROR_TEXT)
}

/// Does this block use `raise` alone for the error of the clause it is the
/// body of? Not a clause inside it, whose `raise` is for its own error.
pub(crate) fn raises_again(block: &[Stmt]) -> bool {
    block.iter().any(|s| match &s.kind {
        StmtKind::Reraise => true,
        StmtKind::Try {
            body, else_body, ..
        } => raises_again(body) || raises_again(else_body),
        StmtKind::TryFinally { body, .. } => raises_again(body),
        _ => {
            let mut found = false;
            for_each_child_block(s, |b, scope| {
                found |= scope == BlockScope::Same && raises_again(b);
            });
            found
        }
    })
}

/// One function's body, or the module's, then the functions inside it.
fn scope(body: &[Stmt], params: &[String]) -> Result<()> {
    let mut names = BTreeSet::new();
    collect_error_names(body, &mut names);
    if let Some(p) = params.iter().find(|p| names.contains(p.as_str())) {
        return elsewhere(body.first().map_or(0, |s| s.line), p);
    }
    Uses {
        names,
        active: Vec::new(),
    }
    .block(body)?;
    functions(body)
}

fn functions(body: &[Stmt]) -> Result<()> {
    for s in body {
        match &s.kind {
            StmtKind::Def { params, body, .. } => scope(body, params)?,
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    if m.name == "__exit__" {
                        exit_method(m)?;
                    }
                    scope(&m.body, &m.params)?;
                }
            }
            StmtKind::TryFinally { finally, .. } => {
                if let Some((word, line)) = leaves(finally, false) {
                    return refuse(
                        line,
                        format!(
                            "A `{word}` here would hide any error that is on its way out. Put \
                             it after the `try`."
                        ),
                    );
                }
            }
            _ => {}
        }
        let mut inner = Ok(());
        for_each_child_block(s, |b, at| {
            if inner.is_ok() && at == BlockScope::Same {
                inner = functions(b);
            }
        });
        inner?;
    }
    Ok(())
}

fn collect_error_names(body: &[Stmt], out: &mut BTreeSet<String>) {
    for s in body {
        if let StmtKind::Try { handlers, .. } = &s.kind {
            out.extend(handlers.iter().filter_map(error_name).map(String::from));
        }
        for_each_child_block(s, |b, at| {
            if at == BlockScope::Same {
                collect_error_names(b, out);
            }
        });
    }
}

fn elsewhere<T>(line: usize, name: &str) -> Result<T> {
    refuse(
        line,
        format!(
            "Python throws `{name}` away when this `except` ends. Give the error a name you \
             don't use anywhere else."
        ),
    )
}

/// How one scope uses its error names.
struct Uses {
    names: BTreeSet<String>,
    /// Those of the clauses around this point.
    active: Vec<String>,
}

impl Uses {
    fn block(&mut self, body: &[Stmt]) -> Result<()> {
        if self.names.is_empty() {
            return Ok(());
        }
        for s in body {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<()> {
        let mut bound = BTreeSet::new();
        crate::reuse::vars_assigned(s, &mut bound);
        match &s.kind {
            StmtKind::Global(names) => bound.extend(names.iter().cloned()),
            // A function inside this scope sees its names unless it has its own.
            StmtKind::Def {
                name, params, body, ..
            } => {
                bound.insert(name.clone());
                bound.extend(crate::hoist::module_names_used(params, body));
            }
            StmtKind::ClassDef { name, methods, .. } => {
                bound.insert(name.clone());
                for m in methods {
                    bound.extend(crate::hoist::module_names_used(&m.params, &m.body));
                }
            }
            _ => {}
        }
        if let Some(n) = bound.iter().find(|n| self.names.contains(*n)) {
            return elsewhere(s.line, n);
        }
        let mut found = Ok(());
        stmt_exprs(s, &mut |e| {
            if found.is_ok() {
                found = self.expr(e, s.line);
            }
        });
        found?;
        if let StmtKind::Try {
            body,
            handlers,
            else_body,
        } = &s.kind
        {
            self.block(body)?;
            for h in handlers {
                let Some(name) = error_name(h) else {
                    self.block(&h.body)?;
                    continue;
                };
                // Inside a clause with the same name, it would end that one's.
                if self.active.iter().any(|a| a == name) {
                    return elsewhere(h.line, name);
                }
                self.active.push(name.to_string());
                let inside = self.block(&h.body[1..]);
                self.active.pop();
                inside?;
            }
            return self.block(else_body);
        }
        let mut inner = Ok(());
        for_each_child_block(s, |b, at| {
            if inner.is_ok() && at == BlockScope::Same {
                inner = self.block(b);
            }
        });
        inner
    }

    /// `print(e)` and `str(e)` (an f-string is made of those) use the error's
    /// text. Nothing else may touch the error.
    fn expr(&self, e: &Expr, line: usize) -> Result<()> {
        let here = |name: &str| self.active.iter().any(|a| a == name);
        let used = |name: &str| {
            if here(name) {
                return refuse(
                    line,
                    format!(
                        "`{name}` is the error itself. To use its message, write `str({name})`."
                    ),
                );
            }
            elsewhere(line, name)
        };
        let clauses = match &e.kind {
            ExprKind::Name(n) if self.names.contains(n) => return used(n),
            ExprKind::Call(f, _) if self.names.contains(f) => return used(f),
            ExprKind::Call(f, args) if f == "print" || (f == "str" && args.len() == 1) => {
                for a in args {
                    if !matches!(&a.kind, ExprKind::Name(n) if here(n)) {
                        self.expr(a, line)?;
                    }
                }
                return Ok(());
            }
            ExprKind::ListComp { clauses, .. }
            | ExprKind::SetComp { clauses, .. }
            | ExprKind::DictComp { clauses, .. } => clauses.as_slice(),
            _ => &[],
        };
        for c in clauses {
            if let CompClause::For { vars, .. } = c
                && let Some(v) = vars.iter().find(|v| self.names.contains(*v))
            {
                return elsewhere(line, v);
            }
        }
        let mut found = Ok(());
        crate::lint::each_child_expr(e, &mut |c| {
            if found.is_ok() {
                found = self.expr(c, line);
            }
        });
        found
    }
}

/// The first `return`, `break` or `continue` in `body` that leaves it.
fn leaves(body: &[Stmt], in_loop: bool) -> Option<(&'static str, usize)> {
    for s in body {
        let inner_loop = match &s.kind {
            StmtKind::Return(_) => return Some(("return", s.line)),
            StmtKind::Break if !in_loop => return Some(("break", s.line)),
            StmtKind::Continue if !in_loop => return Some(("continue", s.line)),
            StmtKind::While { .. } | StmtKind::For { .. } | StmtKind::ForEach { .. } => true,
            _ => in_loop,
        };
        let mut found = None;
        for_each_child_block(s, |b, at| {
            if found.is_none() && at == BlockScope::Same {
                found = leaves(b, inner_loop);
            }
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

/// `__exit__` is told whether there was an error, never which, and can't hide
/// it (rules 22 and 23).
fn exit_method(m: &Method) -> Result<()> {
    fn told(e: &Expr, args: &[String], line: usize) -> Result<()> {
        if let ExprKind::Bin(BinOp::Is | BinOp::IsNot, a, b) = &e.kind
            && matches!(&a.kind, ExprKind::Name(n) if args.contains(n))
            && matches!(b.kind, ExprKind::NoneLit)
        {
            return Ok(());
        }
        if let ExprKind::Name(n) = &e.kind
            && args.contains(n)
        {
            return refuse(
                line,
                format!(
                    "`{n}` only says whether there was an error, so ask `{n} is None` or `{n} is \
                     not None`. To handle an error, use `try` and `except`."
                ),
            );
        }
        let mut found = Ok(());
        crate::lint::each_child_expr(e, &mut |c| {
            if found.is_ok() {
                found = told(c, args, line);
            }
        });
        found
    }
    fn block(body: &[Stmt], args: &[String]) -> Result<()> {
        for s in body {
            if let StmtKind::Return(Some(e)) = &s.kind
                && !matches!(e.kind, ExprKind::NoneLit | ExprKind::Bool(false))
            {
                return refuse(
                    s.line,
                    "This would hide every error in the `with` block. Use `try` and `except` to \
                     handle the one you expect.",
                );
            }
            let mut found = Ok(());
            stmt_exprs(s, &mut |e| {
                if found.is_ok() {
                    found = told(e, args, s.line);
                }
            });
            for_each_child_block(s, |b, at| {
                if found.is_ok() && at == BlockScope::Same {
                    found = block(b, args);
                }
            });
            found?;
        }
        Ok(())
    }
    block(&m.body, m.params.get(1..).unwrap_or_default())
}

/// A program with a `ValueError` of its own can't also catch Python's by name.
fn class_names_are_pythons(program: &[Stmt]) -> Result<()> {
    fn caught(body: &[Stmt], own: &BTreeSet<String>) -> Result<()> {
        for s in body {
            if let StmtKind::Try { handlers, .. } = &s.kind {
                for h in handlers {
                    if let Some(c) = h.classes.iter().find(|c| own.contains(*c)) {
                        return refuse(
                            h.line,
                            format!(
                                "`{c}` is something of your own in this program, so `except {c}` \
                                 doesn't mean Python's error. Give yours another name."
                            ),
                        );
                    }
                }
            }
            let mut found = Ok(());
            for_each_child_block(s, |b, _| {
                if found.is_ok() {
                    found = caught(b, own);
                }
            });
            found?;
        }
        Ok(())
    }
    let mut own = BTreeSet::new();
    for s in program {
        crate::reuse::vars_assigned(s, &mut own);
        if let StmtKind::Def { name, .. } | StmtKind::ClassDef { name, .. } = &s.kind {
            own.insert(name.clone());
        }
    }
    caught(program, &own)
}
