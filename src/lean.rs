//! Python functions as Lean 4 definitions (docs/VERIFY.md, plan step 1).
//!
//! A student's function is translated so that a theorem about it can be
//! stated and proved in Lean. The translation is a trusted part: a mistake
//! here makes every proof about the wrong function. So it is small, it
//! refuses everything outside the first slice (with the reason) instead of
//! translating part of a function, and `tools/lean_diff.py` runs each
//! translated function in p2w, CPython and Lean on the same inputs.
//!
//! The first slice: functions whose parameters and result are annotated
//! `int`, built from `return`, local assignment and `if`/`elif`/`else`,
//! over `+ - * // %`, comparisons, `and`/`or`/`not`, and calls to other
//! translated functions. Every path must end in `return`.
//!
//! Faithfulness, each checked by running both languages (docs/VERIFY.md):
//! - `//` and `%` are floor division. By a positive number written in the
//!   code they become Lean's `/` and `%`, which are Euclidean and agree with
//!   floor division when the divisor is positive (and which Lean's `omega`
//!   reasons about); by anything else, `Int.fdiv` and `Int.fmod`, which are
//!   floor division for every divisor.
//! - Lean's division is total (`Int.fdiv 7 0 = 0`) where Python raises, so
//!   each divisor is listed as an obligation in the output.
//! - p2w's integers are 32-bit and stop with OverflowError outside that
//!   range; Lean's `Int` is unbounded. A proof holds for every run that
//!   finishes, and the output says so.

use crate::ast::{BinOp, Expr, ExprKind, Stmt, StmtKind, UnOp};
use crate::error::CompileError;
use std::collections::{BTreeMap, BTreeSet};

/// What came of translating a program's functions.
#[derive(Debug, Clone, PartialEq)]
pub struct LeanTranslation {
    /// The Lean source: a header, then each translated function in an order
    /// where every function comes after the ones it calls.
    pub lean: String,
    /// The functions translated, in that order.
    pub translated: Vec<String>,
    /// The functions not translated: (name, line, reason).
    pub refused: Vec<(String, usize, String)>,
}

/// Translate every top-level function of `source` that the first slice
/// covers. Code outside functions is not translated.
pub fn to_lean(source: &str) -> Result<LeanTranslation, CompileError> {
    let tokens = crate::lexer::lex(source)?;
    let program = crate::parser::parse(&tokens)?;
    let defs: Vec<&Stmt> = program
        .iter()
        .filter(|s| matches!(s.kind, StmtKind::Def { .. }))
        .collect();
    let names: BTreeSet<String> = defs.iter().map(|s| def_name(s).to_string()).collect();

    // Translate each on its own, noting what it calls.
    let mut done: BTreeMap<String, (String, BTreeSet<String>, usize)> = BTreeMap::new();
    let mut refused: Vec<(String, usize, String)> = Vec::new();
    for s in &defs {
        let name = def_name(s).to_string();
        let mut t = Translator {
            functions: &names,
            calls: BTreeSet::new(),
            divisors: Vec::new(),
        };
        match t.def(s) {
            Ok(text) => {
                let mut calls = t.calls;
                calls.remove(&name);
                done.insert(name, (text, calls, s.line));
            }
            Err(reason) => refused.push((name, s.line, reason)),
        }
    }

    // A function is refused if anything it calls is. Calling itself is
    // fine: `def` wrote its measure (docs/VERIFY.md, "Totality"), and the
    // self-edge is left out of `calls`.
    loop {
        let mut out: Vec<(String, usize, String)> = Vec::new();
        for (name, (_, calls, line)) in &done {
            if let Some(c) = calls.iter().find(|c| !done.contains_key(*c)) {
                out.push((
                    name.clone(),
                    *line,
                    format!("it calls `{c}`, which isn't translated"),
                ));
            }
        }
        if out.is_empty() {
            break;
        }
        for (name, line, reason) in out {
            done.remove(&name);
            refused.push((name, line, reason));
        }
    }

    // Callees first. Mutual recursion would loop here, but it was refused
    // above: a cycle means some function calls one that isn't done.
    let mut order: Vec<String> = Vec::new();
    while order.len() < done.len() {
        let before = order.len();
        for (name, (_, calls, _)) in &done {
            if !order.contains(name) && calls.iter().all(|c| order.contains(c)) {
                order.push(name.clone());
            }
        }
        if order.len() == before {
            // Mutual recursion: refuse the whole cycle.
            let stuck: Vec<String> = done
                .keys()
                .filter(|n| !order.contains(n))
                .cloned()
                .collect();
            for n in &stuck {
                let line = done[n].2;
                refused.push((
                    n.clone(),
                    line,
                    "it is part of a cycle of functions calling each other, which comes in a later step (a function may call itself)".to_string(),
                ));
                done.remove(n);
            }
        }
    }
    refused.sort_by_key(|r| r.1);

    let mut lean = String::from(HEADER);
    for (name, line, reason) in &refused {
        lean.push_str(&format!(
            "-- not translated: `{name}` (line {line}): {reason}\n"
        ));
    }
    if !refused.is_empty() {
        lean.push('\n');
    }
    for name in &order {
        lean.push_str(&done[name].0);
        lean.push('\n');
    }
    Ok(LeanTranslation {
        lean,
        translated: order,
        refused,
    })
}

/// Candidate measures for a recursive function, as Lean text, in the order
/// tried: each parameter some recursive call changes (passes something
/// other than the parameter itself, or the body reassigns), as `p.toNat`;
/// then the gap between a changed parameter and another, `(q - p).toNat`
/// and `(p - q).toNat` (`sum_range(i + 1, n)` counts up to `n`); then the
/// sum of the changed ones, `x.toNat + y.toNat` (`drain` takes one from
/// either pile). Empty only when no call changes anything.
fn measures(name: &str, params: &[String], body: &[Stmt]) -> Vec<String> {
    let mut calls: Vec<Vec<Expr>> = Vec::new();
    crate::roles::for_each_expr(body, &mut |e| {
        if let ExprKind::Call(f, args) = &e.kind
            && f == name
        {
            calls.push(args.clone());
        }
    });
    let mut assigned: BTreeSet<String> = BTreeSet::new();
    crate::roles::for_each_stmt(body, &mut |s| {
        if let StmtKind::Assign(n, _) = &s.kind {
            assigned.insert(n.clone());
        }
    });
    let changed: Vec<&String> = params
        .iter()
        .enumerate()
        .filter(|(i, p)| {
            assigned.contains(*p)
                || calls.iter().any(|args| {
                    !matches!(args.get(*i).map(|a| &a.kind), Some(ExprKind::Name(n)) if n == *p)
                })
        })
        .map(|(_, p)| p)
        .collect();
    let mut out: Vec<String> = changed
        .iter()
        .map(|p| format!("{}.toNat", ident(p)))
        .collect();
    for p in &changed {
        for q in params.iter().filter(|q| q != p) {
            out.push(format!("({} - {}).toNat", ident(q), ident(p)));
            out.push(format!("({} - {}).toNat", ident(p), ident(q)));
        }
    }
    if changed.len() > 1 {
        let sum: Vec<String> = changed
            .iter()
            .map(|p| format!("{}.toNat", ident(p)))
            .collect();
        out.push(sum.join(" + "));
    }
    out
}

const HEADER: &str = "\
-- Translated from Python by p2w (docs/VERIFY.md).
-- Integers: p2w's are 32-bit and stop with OverflowError outside
-- -2147483648..2147483647; Lean's Int is unbounded. Recursion: Python
-- stops with RecursionError when calls nest too deep; Lean has no limit.
-- A proof about these definitions holds for every run that finishes.

";

fn def_name(s: &Stmt) -> &str {
    match &s.kind {
        StmtKind::Def { name, .. } => name,
        _ => unreachable!("only defs are passed"),
    }
}

/// Lean 4 keywords a Python name could collide with; written «name».
const LEAN_KEYWORDS: &[&str] = &[
    "abbrev",
    "at",
    "by",
    "calc",
    "deriving",
    "do",
    "else",
    "end",
    "example",
    "export",
    "extends",
    "from",
    "fun",
    "have",
    "if",
    "import",
    "in",
    "instance",
    "let",
    "local",
    "match",
    "mut",
    "namespace",
    "open",
    "partial",
    "private",
    "protected",
    "rec",
    "return",
    "section",
    "show",
    "structure",
    "suffices",
    "then",
    "theorem",
    "this",
    "universe",
    "unsafe",
    "variable",
    "where",
    "with",
    "def",
    "class",
    "Type",
    "Prop",
    "Sort",
];

fn ident(name: &str) -> String {
    if LEAN_KEYWORDS.contains(&name) {
        format!("«{name}»")
    } else {
        name.to_string()
    }
}

fn is_int(ann: Option<&Expr>) -> bool {
    matches!(ann.map(|e| &e.kind), Some(ExprKind::Name(n)) if n == "int")
}

struct Translator<'a> {
    functions: &'a BTreeSet<String>,
    calls: BTreeSet<String>,
    /// Divisors, as Lean text: each must not be 0, where Python raises.
    divisors: Vec<String>,
}

/// Binding strength of a printed Lean expression, for parentheses.
const P_OR: u8 = 30;
const P_AND: u8 = 35;
const P_NOT: u8 = 40;
const P_CMP: u8 = 50;
const P_ADD: u8 = 65;
const P_MUL: u8 = 70;
const P_APP: u8 = 100;
const P_ATOM: u8 = 110;

fn wrap(text: String, prec: u8, need: u8) -> String {
    if prec < need {
        format!("({text})")
    } else {
        text
    }
}

impl Translator<'_> {
    fn def(&mut self, s: &Stmt) -> Result<String, String> {
        let StmtKind::Def {
            name,
            params,
            param_types,
            defaults,
            return_type,
            body,
        } = &s.kind
        else {
            unreachable!("only defs are passed")
        };
        if !defaults.is_empty() {
            return Err("it has default values, which come in a later step".to_string());
        }
        for (p, t) in params.iter().zip(param_types) {
            if !is_int(t.as_ref()) {
                return Err(format!(
                    "parameter `{p}` isn't annotated `int`; the first step covers whole numbers only"
                ));
            }
        }
        if !is_int(return_type.as_ref()) {
            return Err("its result isn't annotated `-> int`".to_string());
        }
        let body_stmts = body;
        let body = self.block(body, 2)?;
        let mut out = String::new();
        for d in &self.divisors {
            out.push_str(&format!(
                "-- obligation: {d} ≠ 0 (Python raises ZeroDivisionError; Lean's Int.fdiv and Int.fmod give a value)\n"
            ));
        }
        let python_params: &[String] = params;
        let params: Vec<String> = params.iter().map(|p| ident(p)).collect();
        let sig = if params.is_empty() {
            String::new()
        } else {
            format!(" ({} : Int)", params.join(" "))
        };
        out.push_str(&format!("def {}{sig} : Int :=\n{body}\n", ident(name)));
        if self.calls.contains(name) {
            // Lean needs a measure that goes down at every recursive call
            // (it has no structural recursion on Int; measured). `toNat`
            // counts negatives as 0. The first candidate the checker proves
            // is used; if none, the first, and Lean refuses it with a
            // counterexample (`n == 0` for n = -1), which is the lesson.
            let candidates = measures(name, python_params, body_stmts);
            let first = candidates.first().cloned().ok_or(
                "it calls itself with the same values every time, so it could never finish",
            )?;
            let with =
                |m: &str| format!("{out}termination_by {m}\ndecreasing_by all_goals omega\n");
            let chosen = candidates
                .iter()
                .find(|m| crate::prove::check(&with(m)).ok())
                .unwrap_or(&first);
            return Ok(with(chosen));
        }
        Ok(out)
    }

    /// A block as a Lean term, indented by `ind`. Every path must return.
    fn block(&mut self, stmts: &[Stmt], ind: usize) -> Result<String, String> {
        let pad = " ".repeat(ind);
        let mut i = 0;
        while let Some(s) = stmts.get(i) {
            match &s.kind {
                // A docstring, or `pass`: nothing to translate.
                StmtKind::Expr(e) if matches!(e.kind, ExprKind::Str(_)) => {}
                StmtKind::Pass => {}
                StmtKind::Return(Some(e)) => return Ok(format!("{pad}{}", self.term(e)?.0)),
                StmtKind::Return(None) => {
                    return Err(format!(
                        "line {}: a bare `return` gives None, not a whole number",
                        s.line
                    ));
                }
                StmtKind::Assign(name, e) | StmtKind::AnnAssign { name, value: e, .. } => {
                    if let StmtKind::AnnAssign { ann, .. } = &s.kind
                        && !is_int(Some(ann))
                    {
                        return Err(format!("line {}: `{name}` isn't annotated `int`", s.line));
                    }
                    let value = self.term(e)?.0;
                    let rest = self.block(&stmts[i + 1..], ind)?;
                    return Ok(format!("{pad}let {} := {value}\n{rest}", ident(name)));
                }
                StmtKind::If {
                    cond,
                    body,
                    elifs,
                    else_body,
                } => {
                    // The code after the `if` runs after whichever branch
                    // was taken, so each branch continues with it (a branch
                    // that returns never reaches it): `if d < 0: d = -d`
                    // then `return d` is two paths that both return d.
                    let after = &stmts[i + 1..];
                    let then =
                        |b: &[Stmt]| -> Vec<Stmt> { b.iter().chain(after).cloned().collect() };
                    let mut branches: Vec<(&Expr, Vec<Stmt>)> = vec![(cond, then(body))];
                    branches.extend(elifs.iter().map(|(c, b)| (c, then(b))));
                    let rest = match else_body {
                        Some(b) => then(b),
                        None => after.to_vec(),
                    };
                    // When what's left is itself an `if`, print `else if`,
                    // the chain the Python reads as; otherwise indent it.
                    let same = self.block(&rest, ind)?;
                    let chained = same.starts_with(&format!("{pad}if "));
                    let mut out = String::new();
                    for (k, (c, b)) in branches.iter().enumerate() {
                        let c = self.prop(c)?;
                        let b = self.block(b, ind + 2)?;
                        let lead = if k == 0 {
                            pad.clone()
                        } else {
                            format!("\n{pad}else ")
                        };
                        out.push_str(&format!("{lead}if {c} then\n{b}"));
                    }
                    if chained {
                        out.push_str(&format!("\n{pad}else {}", same.trim_start()));
                    } else {
                        let last = self.block(&rest, ind + 2)?;
                        out.push_str(&format!("\n{pad}else\n{last}"));
                    }
                    return Ok(out);
                }
                other => {
                    return Err(format!(
                        "line {}: {} isn't in the first step",
                        s.line,
                        describe_stmt(other)
                    ));
                }
            }
            i += 1;
        }
        Err("a path reaches the end of the function without `return`".to_string())
    }

    /// An `int`-valued expression: its Lean text and binding strength.
    fn term(&mut self, e: &Expr) -> Result<(String, u8), String> {
        match &e.kind {
            ExprKind::Int(n) if *n < 0 => Ok((n.to_string(), P_NOT)),
            ExprKind::Int(n) => Ok((n.to_string(), P_ATOM)),
            ExprKind::Name(n) => Ok((ident(n), P_ATOM)),
            ExprKind::Unary(UnOp::Neg, x) => {
                let (x, p) = self.term(x)?;
                Ok((format!("-{}", wrap(x, p, P_ATOM)), P_NOT))
            }
            ExprKind::Bin(op, a, b) => self.arith(op.base(), a, b, e.line),
            ExprKind::Chain(op, parts, _) => {
                let mut acc = self.term(&parts[0])?;
                for p in &parts[1..] {
                    let (r, rp) = self.term(p)?;
                    acc = self.combine(op.base(), acc, (r, rp), e.line)?;
                }
                Ok(acc)
            }
            ExprKind::Call(f, args) if self.functions.contains(f) => {
                self.calls.insert(f.clone());
                let mut out = ident(f);
                for a in args {
                    if matches!(a.kind, ExprKind::Kwarg(..)) {
                        return Err(format!(
                            "line {}: keyword arguments come in a later step",
                            e.line
                        ));
                    }
                    let (t, p) = self.term(a)?;
                    out.push(' ');
                    out.push_str(&wrap(t, p, P_ATOM));
                }
                Ok((out, P_APP))
            }
            ExprKind::Call(f, _) => Err(format!(
                "line {}: it calls `{f}`, which isn't one of this file's functions",
                e.line
            )),
            ExprKind::Bool(_) => Err(format!(
                "line {}: True/False as a value isn't in the first step (whole numbers only)",
                e.line
            )),
            ExprKind::Float(_) => Err(format!(
                "line {}: decimal numbers aren't in the first step: Lean's Float isn't the real numbers",
                e.line
            )),
            _ => Err(format!(
                "line {}: {} isn't in the first step",
                e.line,
                describe_expr(&e.kind)
            )),
        }
    }

    fn arith(
        &mut self,
        op: BinOp,
        a: &Expr,
        b: &Expr,
        line: usize,
    ) -> Result<(String, u8), String> {
        let l = self.term(a)?;
        let r = self.term(b)?;
        self.combine(op, l, r, line)
    }

    fn combine(
        &mut self,
        op: BinOp,
        (l, lp): (String, u8),
        (r, rp): (String, u8),
        line: usize,
    ) -> Result<(String, u8), String> {
        let infix = |sym: &str, prec: u8| {
            (
                format!(
                    "{} {sym} {}",
                    wrap(l.clone(), lp, prec),
                    wrap(r.clone(), rp, prec + 1)
                ),
                prec,
            )
        };
        Ok(match op {
            BinOp::Add => infix("+", P_ADD),
            BinOp::Sub => infix("-", P_ADD),
            BinOp::Mul => infix("*", P_MUL),
            BinOp::FloorDiv | BinOp::Mod if matches!(r.parse::<i64>(), Ok(n) if n > 0) => {
                // Euclidean = floor when the divisor is positive.
                infix(if op == BinOp::FloorDiv { "/" } else { "%" }, P_MUL)
            }
            BinOp::FloorDiv | BinOp::Mod => {
                let f = if op == BinOp::FloorDiv {
                    "Int.fdiv"
                } else {
                    "Int.fmod"
                };
                // A divisor that is a nonzero number needs no obligation.
                let literal = matches!(r.parse::<i64>(), Ok(n) if n != 0);
                if !literal && !self.divisors.contains(&r) {
                    self.divisors.push(r.clone());
                }
                (
                    format!("{f} {} {}", wrap(l, lp, P_ATOM), wrap(r, rp, P_ATOM)),
                    P_APP,
                )
            }
            BinOp::Div => {
                return Err(format!(
                    "line {line}: `/` makes a decimal number; use `//` for whole-number division"
                ));
            }
            BinOp::Pow => {
                return Err(format!("line {line}: `**` comes in a later step"));
            }
            _ => {
                return Err(format!(
                    "line {line}: this operator isn't in the first step (+ - * // % only)"
                ));
            }
        })
    }

    /// A condition: a Lean proposition, and its binding strength.
    fn prop(&mut self, e: &Expr) -> Result<String, String> {
        Ok(self.prop_p(e)?.0)
    }

    fn prop_p(&mut self, e: &Expr) -> Result<(String, u8), String> {
        let cmp = |op: BinOp| match op {
            BinOp::Lt => Some("<"),
            BinOp::Le => Some("≤"),
            BinOp::Gt => Some(">"),
            BinOp::Ge => Some("≥"),
            BinOp::Eq => Some("="),
            BinOp::Ne => Some("≠"),
            _ => None,
        };
        match &e.kind {
            ExprKind::Bin(op @ (BinOp::And | BinOp::Or), a, b) => {
                let (sym, prec) = if *op == BinOp::And {
                    ("∧", P_AND)
                } else {
                    ("∨", P_OR)
                };
                let (l, lp) = self.prop_p(a)?;
                let (r, rp) = self.prop_p(b)?;
                // ∧ and ∨ group to the right in Lean; Python's `and`/`or`
                // group to the left. Either way round means the same, but
                // the left side is bracketed so the text reads as written.
                Ok((
                    format!("{} {sym} {}", wrap(l, lp, prec + 1), wrap(r, rp, prec)),
                    prec,
                ))
            }
            ExprKind::Unary(UnOp::Not, x) => {
                let (x, p) = self.prop_p(x)?;
                Ok((format!("¬{}", wrap(x, p, P_CMP)), P_NOT))
            }
            ExprKind::Bin(op, a, b) if cmp(*op).is_some() => {
                let (l, lp) = self.term(a)?;
                let (r, rp) = self.term(b)?;
                Ok((
                    format!(
                        "{} {} {}",
                        wrap(l, lp, P_CMP + 1),
                        cmp(*op).unwrap_or("="),
                        wrap(r, rp, P_CMP + 1)
                    ),
                    P_CMP,
                ))
            }
            ExprKind::Bool(true) => Ok(("True".to_string(), P_ATOM)),
            ExprKind::Bool(false) => Ok(("False".to_string(), P_ATOM)),
            // `if n:` — a whole number is true when it isn't 0.
            _ => {
                let (t, p) = self.term(e)?;
                Ok((format!("{} ≠ 0", wrap(t, p, P_CMP + 1)), P_CMP))
            }
        }
    }
}

fn describe_stmt(k: &StmtKind) -> &'static str {
    match k {
        StmtKind::While { .. } => "a `while` loop",
        StmtKind::For { .. } | StmtKind::ForEach { .. } => "a `for` loop",
        StmtKind::Expr(_) => "a line that isn't an assignment or a return (like `print(...)`)",
        StmtKind::Global(_) => "`global`",
        StmtKind::Raise { .. } => "`raise`",
        StmtKind::Def { .. } => "a function inside a function",
        _ => "this statement",
    }
}

fn describe_expr(k: &ExprKind) -> &'static str {
    match k {
        ExprKind::Str(_) => "text",
        ExprKind::List(_) => "a list",
        ExprKind::Tuple(_) => "a tuple",
        ExprKind::Dict(_) => "a dict",
        ExprKind::Index(..) | ExprKind::Slice { .. } => "indexing",
        ExprKind::MethodCall(..) => "a method call",
        ExprKind::Attr(..) => "an attribute",
        ExprKind::NoneLit => "None",
        _ => "this expression",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lean(src: &str) -> LeanTranslation {
        to_lean(src).expect("parses")
    }

    /// The docs/VERIFY.md example: this text compiled in Lean 4.36.0.
    #[test]
    fn clamp_translates_as_in_the_design() {
        let t = lean(
            "def clamp(x: int, lo: int, hi: int) -> int:\n    if x < lo:\n        return lo\n    if x > hi:\n        return hi\n    return x\n",
        );
        assert_eq!(t.translated, ["clamp"]);
        assert!(t.refused.is_empty());
        assert!(
            t.lean.ends_with(
                "def clamp (x lo hi : Int) : Int :=\n  if x < lo then\n    lo\n  else if x > hi then\n    hi\n  else\n    x\n\n"
            ),
            "{}",
            t.lean
        );
    }

    #[test]
    fn floor_division_and_its_obligation() {
        let t = lean("def half(n: int, d: int) -> int:\n    return n // d + n % (d - 1)\n");
        assert!(
            t.lean.contains("Int.fdiv n d + Int.fmod n (d - 1)"),
            "{}",
            t.lean
        );
        assert!(t.lean.contains("-- obligation: d ≠ 0"), "{}", t.lean);
        assert!(t.lean.contains("-- obligation: d - 1 ≠ 0"), "{}", t.lean);
    }

    #[test]
    fn conditions_use_the_theorem_symbols() {
        let t = lean(
            "def f(a: int, b: int) -> int:\n    if a > 0 and not b <= 0 or a == b:\n        return 1\n    elif a:\n        return 2\n    else:\n        return 3\n",
        );
        assert!(
            // ∧ binds tighter than ∨ in Lean, as `and` than `or` in Python.
            t.lean.contains("if a > 0 ∧ ¬b ≤ 0 ∨ a = b then"),
            "{}",
            t.lean
        );
        assert!(t.lean.contains("else if a ≠ 0 then"), "{}", t.lean);
    }

    #[test]
    fn locals_become_lets_and_callees_come_first() {
        let t = lean(
            "def area(w: int, h: int) -> int:\n    a = w * h\n    return a\n\ndef twice(w: int) -> int:\n    return area(w, 2) + area(-w, w + 1)\n",
        );
        assert_eq!(t.translated, ["area", "twice"]);
        assert!(t.lean.contains("  let a := w * h\n  a"), "{}", t.lean);
        assert!(
            t.lean.contains("area w 2 + area (-w) (w + 1)"),
            "{}",
            t.lean
        );
    }

    /// docs/VERIFY.md, "Totality": a function calling itself gets a measure,
    /// the first parameter its calls change, and Lean decides whether it
    /// goes down (the `n == 0` version is refused there, not here).
    #[test]
    fn recursion_gets_a_measure() {
        let t = lean(
            "def fact(n: int) -> int:\n    if n <= 0:\n        return 1\n    return n * fact(n - 1)\n\ndef steps(x: int, n: int) -> int:\n    if n <= 0:\n        return x\n    return steps(x, n - 1) + 1\n",
        );
        assert_eq!(t.translated, ["fact", "steps"], "{:?}", t.refused);
        assert!(
            t.lean.contains(
                "    n * fact (n - 1)\ntermination_by n.toNat\ndecreasing_by all_goals omega\n"
            ),
            "{}",
            t.lean
        );
        // `x` is passed unchanged, so the measure is `n`.
        assert!(
            t.lean
                .contains("steps x (n - 1) + 1\ntermination_by n.toNat"),
            "{}",
            t.lean
        );
    }

    /// Counting up: no parameter goes down, but the gap to `n` does, and the
    /// checker proves it. When nothing proves, the first candidate is kept
    /// and Lean refuses it with a counterexample.
    /// Two piles, one taken from at a time: neither parameter changes in
    /// every call, so the measure is their sum. Only calls that change
    /// nothing at all are refused as never finishing.
    #[test]
    fn a_measure_can_be_the_sum_of_the_changing_parameters() {
        let t = lean(
            "def drain(x: int, y: int) -> int:\n    if x <= 0 and y <= 0:\n        return 0\n    if x > 0:\n        return 1 + drain(x - 1, y)\n    return 1 + drain(x, y - 1)\n\ndef stuck(x: int, y: int) -> int:\n    if x <= 0:\n        return y\n    return stuck(x, y)\n",
        );
        assert!(
            t.lean.contains("termination_by x.toNat + y.toNat"),
            "{}",
            t.lean
        );
        assert_eq!(t.refused.len(), 1, "{:?}", t.refused);
        assert!(
            t.refused[0].2.contains("same values every time"),
            "{:?}",
            t.refused
        );
    }

    #[test]
    fn the_measure_is_the_first_one_the_checker_proves() {
        let t = lean(
            "def sum_range(i: int, n: int) -> int:\n    if i >= n:\n        return 0\n    return i + sum_range(i + 1, n)\n\ndef fact_eq(n: int) -> int:\n    if n == 0:\n        return 1\n    return n * fact_eq(n - 1)\n",
        );
        assert!(
            t.lean
                .contains("i + sum_range (i + 1) n\ntermination_by (n - i).toNat"),
            "{}",
            t.lean
        );
        assert!(
            t.lean
                .contains("n * fact_eq (n - 1)\ntermination_by n.toNat"),
            "{}",
            t.lean
        );
    }

    #[test]
    fn what_is_outside_the_slice_is_refused_by_name() {
        let t = lean(
            "def forever(n: int) -> int:\n    return forever(n)\n\ndef avg(a: int, b: int) -> int:\n    return (a + b) / 2\n\ndef loud(x: int) -> int:\n    print(x)\n    return x\n\ndef up(x) -> int:\n    return x\n\ndef uses(x: int) -> int:\n    return loud(x)\n\ndef maybe(x: int) -> int:\n    if x > 0:\n        return x\n",
        );
        assert!(t.translated.is_empty(), "{:?}", t.translated);
        let why = |f: &str| {
            t.refused
                .iter()
                .find(|(n, _, _)| n == f)
                .map(|(_, _, r)| r.clone())
                .unwrap_or_default()
        };
        assert!(
            why("forever").contains("calls itself with the same values every time"),
            "{}",
            why("forever")
        );
        assert!(why("avg").contains("use `//`"), "{}", why("avg"));
        assert!(why("loud").contains("like `print(...)`"), "{}", why("loud"));
        assert!(
            why("up").contains("`x` isn't annotated `int`"),
            "{}",
            why("up")
        );
        assert!(why("uses").contains("calls `loud`"), "{}", why("uses"));
        assert!(
            why("maybe").contains("without `return`"),
            "{}",
            why("maybe")
        );
        assert!(
            t.lean.contains("-- not translated: `avg` (line 4)"),
            "{}",
            t.lean
        );
    }

    #[test]
    fn code_after_an_if_continues_each_branch() {
        let t = lean(
            "def distance(a: int, b: int) -> int:\n    d = a - b\n    if d < 0:\n        d = -d\n    return d\n",
        );
        assert_eq!(t.translated, ["distance"], "{:?}", t.refused);
        assert!(
            t.lean.contains(
                "  let d := a - b\n  if d < 0 then\n    let d := -d\n    d\n  else\n    d"
            ),
            "{}",
            t.lean
        );
        // A literal divisor needs no obligation.
        let t = lean("def f(y: int) -> int:\n    return y % 4\n");
        assert!(!t.lean.contains("obligation"), "{}", t.lean);
    }

    #[test]
    fn a_lean_keyword_is_escaped() {
        let t = lean("def f(at: int) -> int:\n    show = at + 1\n    return show\n");
        assert!(
            t.lean
                .contains("def f («at» : Int) : Int :=\n  let «show» := «at» + 1\n  «show»"),
            "{}",
            t.lean
        );
    }
}
