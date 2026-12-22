//! Contracts (docs/CONTRACTS.md): `requires`, `invariant` and `implies`,
//! from `stdlib/contracts.py`, rewritten into ordinary checks before
//! anything else in the front end runs, so every surface (WASM, native,
//! the step debugger) checks them the same way.
//!
//! `requires(c)` becomes `if not (c): contracts.requires_failed(function,
//! text, line, names, values)`, and `invariant(c)` the same with
//! `invariant_failed` and the loop's line: every fact is known here (the
//! text is the student's own, sliced from the source as CPython's
//! `ast.get_source_segment` gives it), and only the values, `str()` of each
//! variable, are worked out while running, when the check fails.
//! `implies(a, b)` becomes a call of the module's `implies`.
//! `decreases(e)` keeps `e` from the time before in a variable of the
//! function, set afresh before the loop, and calls `decreases_failed` when
//! `e` is below 0 or no smaller than it was.
//!
//! The messages are written once, in `stdlib/contracts.py`, which is then
//! spliced in like any Python-written module, minus its CPython-only
//! section (`CPYTHON_ONLY`): CPython runs `requires` and `invariant`
//! themselves, which read the calling frame and call the same `_failed`
//! functions.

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

const SOURCE: &str = include_str!("../stdlib/contracts.py");

/// The functions of `stdlib/contracts.py` that only CPython runs: p2w has
/// rewritten every contract before the file is spliced, so it drops them.
/// `the_cpython_only_list_matches_the_file` keeps this in step.
pub(crate) const CPYTHON_ONLY: &[&str] = &[
    "requires",
    "invariant",
    "decreases",
    "_watch",
    "_ran_line",
    "_returned",
    "ensures",
    "_site",
    "_names",
    "_read",
];

/// The module's names once spliced: `contracts.implies`, a name no
/// program can write.
fn spliced(name: &str) -> String {
    format!("contracts.{name}")
}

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
    let mut cx = Cx {
        local,
        modules,
        source,
    };
    // Decorators first, even without the import: one p2w doesn't know is
    // refused here, naming the ones it does.
    cx.decorators(program)?;
    if cx.local.is_empty() && cx.modules.is_empty() {
        return Ok(());
    }
    cx.block(program, None, None)?;
    splice(program)
}

/// The name a decorated function's arguments are kept under (as passed,
/// for `ensures`) and its result: names no program can write.
fn kept(name: &str) -> String {
    format!("ensures.{name}")
}

/// Replace each `return` in `block` (not inside a nested `def` or class)
/// with the statements `make` gives for its value.
fn rewrite_returns(block: &mut Vec<Stmt>, make: &dyn Fn(Option<Expr>, usize) -> Vec<Stmt>) {
    let mut out = Vec::with_capacity(block.len());
    for mut s in std::mem::take(block) {
        match &mut s.kind {
            StmtKind::Return(v) => {
                out.extend(make(v.take(), s.line));
                continue;
            }
            StmtKind::Def { .. } | StmtKind::ClassDef { .. } => {}
            _ => crate::hoist::child_blocks_mut(&mut s, &mut |b| rewrite_returns(b, make)),
        }
        out.push(s);
    }
    *block = out;
}

/// One `@ensures(lambda ...)` above a function: its line, the student's
/// text of the condition, and the condition with the lambda's parameters
/// renamed to the kept arguments and result.
struct Promise {
    line: usize,
    text: String,
    cond: Expr,
}

impl Cx<'_> {
    /// The decorators in `stmts` and every block inside: each must be
    /// `ensures` from `contracts`, and becomes checks in the function below
    /// it.
    fn decorators(&self, stmts: &mut Vec<Stmt>) -> Result<(), CompileError> {
        let mut out = Vec::with_capacity(stmts.len());
        let mut waiting: Vec<Stmt> = Vec::new();
        for mut s in std::mem::take(stmts) {
            if let StmtKind::Def { name, .. } = &s.kind
                && let Some(d) = name.strip_prefix(crate::parser::DECORATOR_MARK)
            {
                self.known_decorator(d, s.line)?;
                waiting.push(s);
                continue;
            }
            let mut result = Ok(());
            crate::hoist::child_blocks_mut(&mut s, &mut |b| {
                if result.is_ok() {
                    result = self.decorators(b);
                }
            });
            result?;
            if !waiting.is_empty() {
                self.ensure(&mut s, std::mem::take(&mut waiting))?;
            }
            out.push(s);
        }
        *stmts = out;
        Ok(())
    }

    /// `@d`: refused unless it names `ensures` through this file's imports.
    fn known_decorator(&self, d: &str, line: usize) -> Result<(), CompileError> {
        let ensures = match d.split_once('.') {
            None => self.local.get(d) == Some(&Kind::Ensures),
            Some((m, item)) => self.modules.contains(m) && item == "ensures",
        };
        if ensures {
            return Ok(());
        }
        let message = if d == "ensures" || d.ends_with(".ensures") {
            "`ensures` comes from contracts: add `from contracts import ensures` at the top".into()
        } else {
            format!(
                "`@{d}` isn't a decorator p2w knows: it knows `@ensures`, from contracts, \
                 and `@property` on a method"
            )
        };
        Err(CompileError::at(line, message).with_kind(ErrorKind::NotSupported))
    }

    /// Add the promises' checks to `def`: keep each argument as passed, and
    /// at every `return`, check each promise (the one nearest the `def`
    /// first, as CPython's wrappers do) against those and the result.
    fn ensure(&self, def: &mut Stmt, marks: Vec<Stmt>) -> Result<(), CompileError> {
        let StmtKind::Def {
            name,
            params,
            body,
            return_type,
            ..
        } = &mut def.kind
        else {
            unreachable!("the parser puts a decorator's lambda just above a def")
        };
        let mut promises = Vec::new();
        for m in marks.into_iter().rev() {
            let StmtKind::Def {
                params: lambda_params,
                body: lambda_body,
                ..
            } = m.kind
            else {
                unreachable!("a decorator's lambda is a def")
            };
            if lambda_params.len() != params.len() + 1 {
                let wanted: Vec<&str> = params
                    .iter()
                    .map(String::as_str)
                    .chain(["result"])
                    .collect();
                return Err(err(
                    m.line,
                    format!(
                        "the promise's lambda takes `{name}`'s parameters and then its result: \
                         @ensures(lambda {}: ...)",
                        wanted.join(", ")
                    ),
                ));
            }
            let Some(StmtKind::Return(Some(mut cond))) =
                lambda_body.into_iter().next().map(|s| s.kind)
            else {
                unreachable!("a lambda's body is one return")
            };
            let text = self.text(&cond);
            let mut map: BTreeMap<String, String> = lambda_params
                .iter()
                .zip(params.iter())
                .map(|(l, p)| (l.clone(), kept(p)))
                .collect();
            map.insert(
                lambda_params.last().cloned().unwrap_or_default(),
                kept("result"),
            );
            crate::modules::rename_expr(&mut cond, &map);
            promises.push(Promise {
                line: m.line,
                text,
                cond,
            });
        }

        let is_none = |t: &Option<Expr>| match t {
            None => true,
            Some(e) => {
                matches!(e.kind, ExprKind::NoneLit)
                    || matches!(&e.kind, ExprKind::Name(n) if n == "None")
            }
        };
        if is_none(return_type)
            && !matches!(body.last().map(|s| &s.kind), Some(StmtKind::Return(_)))
        {
            let line = body.last().map(|s| s.line).unwrap_or(def.line);
            body.push(Stmt {
                kind: StmtKind::Return(None),
                line,
                span: (0, 0),
            });
        }

        let function = name.clone();
        let param_names = params.clone();
        let make = |value: Option<Expr>, line: usize| -> Vec<Stmt> {
            let stmt = |kind| Stmt {
                kind,
                line,
                span: (0, 0),
            };
            let at = |kind| mk(kind, line);
            let value = value.unwrap_or_else(|| at(ExprKind::NoneLit));
            let shown = |n: &str| {
                at(ExprKind::Call(
                    "str".into(),
                    vec![at(ExprKind::Name(kept(n)))],
                ))
            };
            let mut out = vec![stmt(StmtKind::Assign(kept("result"), value))];
            for p in &promises {
                let report = at(ExprKind::Call(
                    spliced("ensures_failed"),
                    vec![
                        at(ExprKind::Str(function.clone())),
                        at(ExprKind::Str(p.text.clone())),
                        at(ExprKind::Int(p.line as i64)),
                        shown("result"),
                        at(ExprKind::List(
                            param_names
                                .iter()
                                .map(|n| at(ExprKind::Str(n.clone())))
                                .collect(),
                        )),
                        at(ExprKind::List(
                            param_names.iter().map(|n| shown(n)).collect(),
                        )),
                    ],
                ));
                out.push(stmt(StmtKind::If {
                    cond: at(ExprKind::Unary(UnOp::Not, Box::new(p.cond.clone()))),
                    body: vec![stmt(StmtKind::Expr(report))],
                    elifs: Vec::new(),
                    else_body: None,
                }));
            }
            out.push(stmt(StmtKind::Return(Some(at(ExprKind::Name(kept(
                "result",
            )))))));
            out
        };
        rewrite_returns(body, &make);
        let entry: Vec<Stmt> = params
            .iter()
            .map(|p| Stmt {
                kind: StmtKind::Assign(kept(p), mk(ExprKind::Name(p.clone()), def.line)),
                line: def.line,
                span: (0, 0),
            })
            .collect();
        // After a docstring, which has to stay the first line to be one.
        let after_doc = usize::from(matches!(
            body.first().map(|s| &s.kind),
            Some(StmtKind::Expr(e)) if matches!(e.kind, ExprKind::Str(_))
        ));
        body.splice(after_doc..after_doc, entry);
        Ok(())
    }
}

/// `stdlib/contracts.py` without its CPython-only section, every name
/// renamed `contracts.<name>`, and only what the program reaches.
fn splice(program: &mut Vec<Stmt>) -> Result<(), CompileError> {
    let mut stmts = p2w_side()?;
    let map = crate::modules::top_level_names(&stmts)
        .into_iter()
        .map(|n| {
            let to = spliced(&n);
            (n, to)
        })
        .collect();
    crate::modules::rename(&mut stmts, &map);
    crate::modules::prune_unreached(&mut stmts, program);
    stmts.append(program);
    *program = stmts;
    Ok(())
}

/// The file as p2w compiles it: parsed whole, then the CPython-only
/// functions and the docstrings dropped.
fn p2w_side() -> Result<Vec<Stmt>, CompileError> {
    let tokens = crate::lexer::lex(SOURCE)?;
    let mut stmts = crate::parser::parse(&tokens)?;
    stmts.retain(
        |s| !matches!(&s.kind, StmtKind::Def { name, .. } if CPYTHON_ONLY.contains(&name.as_str())),
    );
    crate::hoist::drop_docstrings(&mut stmts);
    Ok(stmts)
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
        stmts: &mut Vec<Stmt>,
        func: Option<&str>,
        loop_line: Option<usize>,
    ) -> Result<(), CompileError> {
        // `decreases(e)` among a loop's own lines: its check there, and the
        // two variables the check keeps given their first values before
        // the loop, each time the loop starts.
        let mut i = 0;
        while i < stmts.len() {
            let loop_at = stmts[i].line;
            let mut before = Vec::new();
            if let StmtKind::While { body, .. }
            | StmtKind::For { body, .. }
            | StmtKind::ForEach { body, .. } = &mut stmts[i].kind
            {
                let mut out = Vec::with_capacity(body.len());
                for s in std::mem::take(body) {
                    match &s.kind {
                        StmtKind::Expr(e)
                            if matches!(self.contract(e), Some((Kind::Decreases, _))) =>
                        {
                            let args = self.contract(e).map(|(_, a)| a).unwrap_or_default();
                            let (first, each) = self.decreases(args, s.line, loop_at)?;
                            before.extend(first);
                            out.extend(each);
                        }
                        _ => out.push(s),
                    }
                }
                *body = out;
            }
            let n = before.len();
            stmts.splice(i..i, before);
            i += n + 1;
        }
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
            e.kind = ExprKind::Call(spliced("implies"), args);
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
                return Err(err(
                    line,
                    "`decreases` belongs in a loop's first lines".into(),
                ));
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
        let str_lit = |s: String| mk(ExprKind::Str(s), line);
        let int_lit = |n: usize| mk(ExprKind::Int(n as i64), line);
        let (failed, first) = match (kind, func, loop_line) {
            (Kind::Requires, Some(f), _) => ("requires_failed", str_lit(f.to_string())),
            (Kind::Requires, None, _) => {
                return Err(err(
                    line,
                    "`requires` belongs in a function's first lines".into(),
                ));
            }
            (Kind::Invariant, _, Some(l)) => ("invariant_failed", int_lit(l)),
            (Kind::Invariant, _, None) => {
                return Err(err(
                    line,
                    "`invariant` belongs in a loop's first lines".into(),
                ));
            }
            _ => unreachable!("handled above"),
        };
        let name_list = names.iter().map(|n| str_lit(n.clone())).collect();
        let value_list = names
            .iter()
            .map(|n| {
                mk(
                    ExprKind::Call("str".into(), vec![mk(ExprKind::Name(n.clone()), line)]),
                    line,
                )
            })
            .collect();
        let call = mk(
            ExprKind::Call(
                spliced(failed),
                vec![
                    first,
                    str_lit(text),
                    int_lit(line),
                    mk(ExprKind::List(name_list), line),
                    mk(ExprKind::List(value_list), line),
                ],
            ),
            line,
        );
        Ok(Stmt {
            kind: StmtKind::If {
                cond: mk(ExprKind::Unary(UnOp::Not, Box::new(cond)), line),
                body: vec![Stmt {
                    kind: StmtKind::Expr(call),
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

    /// `decreases(e)` on `line` of the loop on `loop_line`: what goes
    /// before the loop, and the check in its place. The measure is worked
    /// out once each time round, then compared with 0 and with the time
    /// before.
    fn decreases(
        &mut self,
        mut args: Vec<Expr>,
        line: usize,
        loop_line: usize,
    ) -> Result<(Vec<Stmt>, Vec<Stmt>), CompileError> {
        if args.len() != 1 {
            return Err(err(
                line,
                "`decreases` takes one number that shrinks, like decreases(n - i)".into(),
            ));
        }
        let mut measure = args.remove(0);
        self.rewrite_expr(&mut measure, line)?;
        let text = self.text(&measure);
        let var = |what: &str| format!("decreases.{line}.{what}");
        let name = |what: &str| mk(ExprKind::Name(var(what)), line);
        let int = |n: i64| mk(ExprKind::Int(n), line);
        let stmt = |kind: StmtKind| Stmt {
            kind,
            line,
            span: (0, 0),
        };
        let set = |what: &str, to: Expr| stmt(StmtKind::Assign(var(what), to));
        let cmp =
            |op: BinOp, a: Expr, b: Expr| mk(ExprKind::Bin(op, Box::new(a), Box::new(b)), line);
        let fail = || {
            stmt(StmtKind::Expr(mk(
                ExprKind::Call(
                    spliced("decreases_failed"),
                    vec![
                        int(loop_line as i64),
                        mk(ExprKind::Str(text.clone()), line),
                        int(line as i64),
                        name("before"),
                        name("now"),
                    ],
                ),
                line,
            )))
        };
        let when = |cond: Expr, body: Vec<Stmt>| {
            stmt(StmtKind::If {
                cond,
                body,
                elifs: Vec::new(),
                else_body: None,
            })
        };
        let first = vec![
            set("seen", mk(ExprKind::Bool(false), line)),
            set("before", int(0)),
        ];
        let each = vec![
            set("now", measure),
            when(cmp(BinOp::Lt, name("now"), int(0)), vec![fail()]),
            when(
                name("seen"),
                vec![when(
                    cmp(BinOp::Ge, name("now"), name("before")),
                    vec![fail()],
                )],
            ),
            set("before", name("now")),
            set("seen", mk(ExprKind::Bool(true), line)),
        ];
        Ok((first, each))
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
        assert!(
            refusal(&format!(
                "{h}def f(n: int) -> int:\n    decreases(n)\n    return n\n"
            ))
            .contains("`decreases` belongs in a loop's first lines")
        );
        assert!(
            refusal(&format!(
                "{h}def f(n: int) -> int:\n    while n > 0:\n        if n > 5:\n            decreases(n)\n        n = n - 1\n    return n\n"
            ))
            .contains("`decreases` belongs in a loop's first lines")
        );
        assert!(
            refusal(&format!(
                "{h}def f(n: int) -> int:\n    while n > 0:\n        decreases(n, 1)\n        n = n - 1\n    return n\n"
            ))
            .contains("`decreases` takes one number that shrinks")
        );
    }

    #[test]
    fn decorators_p2w_doesnt_know_are_refused() {
        let def = "def f(n: int) -> int:\n    return n\n";
        assert!(
            refusal(&format!("@cache(lambda n, r: r)\n{def}"))
                .contains("`@cache` isn't a decorator p2w knows: it knows `@ensures`")
        );
        assert!(
            refusal(&format!("@ensures(lambda n, result: result > 0)\n{def}"))
                .contains("`ensures` comes from contracts: add `from contracts import ensures`")
        );
        assert!(
            refusal(&format!(
                "from contracts import ensures\n\n\n@ensures(lambda result: result > 0)\n{def}"
            ))
            .contains(
                "takes `f`'s parameters and then its result: @ensures(lambda n, result: ...)"
            )
        );
        assert!(
            refusal(
                "from contracts import ensures\n\n\n@ensures(lambda n, result: result > 0)\nx = 1\n"
            )
            .contains("`@ensures` goes on the line just above a `def`")
        );
        // Plain decorators keep the parser's own refusal.
        assert!(refusal(&format!("@cache\n{def}")).contains("decorators"));
    }

    /// stdlib/contracts.py parses in p2w (the CPython-only section too,
    /// since the whole file is parsed before it is dropped), CPYTHON_ONLY
    /// names exactly the functions under the file's "CPython only" heading,
    /// and the contract calls themselves are among them.
    #[test]
    fn the_cpython_only_list_matches_the_file() {
        use crate::ast::StmtKind;
        let marker = "# CPython only";
        let at = super::SOURCE
            .find(marker)
            .expect("the CPython-only heading");
        let marker_line = super::SOURCE[..at].lines().count() + 1;
        let tokens = crate::lexer::lex(super::SOURCE).unwrap();
        let stmts = crate::parser::parse(&tokens).unwrap();
        let below: Vec<&str> = stmts
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::Def { name, .. } if s.line > marker_line => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(below, super::CPYTHON_ONLY);
        assert!(super::CPYTHON_ONLY.contains(&"requires"));
        assert!(super::CPYTHON_ONLY.contains(&"invariant"));
        assert!(super::p2w_side().is_ok());
    }

    #[test]
    fn a_program_without_contracts_is_untouched() {
        let src = "def requires(n: int) -> int:\n    return n\n\n\nprint(requires(3))\n";
        assert!(crate::compile_to_wat(src).is_ok());
    }
}
