//! A proof checker for a reduced Lean 4 (docs/VERIFY.md, plan step 3).
//!
//! It reads the Lean that `p2w lean` writes plus a student's theorems, runs
//! the reduced tactic set (`intro`, `unfold`, `split`, `constructor`,
//! `exact` (a hypothesis, or a theorem proved above with what it needs),
//! `rfl`, `omega`, `fun_induction`, with `·` bullets and `<;>`), and prints goal
//! states exactly as Lean prints them, so a classroom without Lean sees what
//! Lean would show. Real Lean is the oracle: `tools/lean_prove_diff.py`
//! runs both on the same files and the goal states and verdicts must match.
//!
//! What it adds to Lean is the reason. Where Lean's `omega` says only that
//! a goal holds or prints constraints over renamed variables, this one
//! keeps the derivation: for a proved case, the steps that combine the
//! facts into an impossibility (each checkable by hand); for a failed one,
//! a counterexample in the student's own names.
//!
//! Its `omega` follows the measured behaviour of Lean's (docs/VERIFY.md):
//! hypotheses built with ∧ ∨ ¬ → ↔ over (in)equalities of integers, `≠`,
//! a goal that starts with ∀, an `if` split into its two cases,
//! `/` and `%` by a positive number (a new whole number with its bounds),
//! and every other subterm that isn't linear (a call, `a * b`,
//! `Int.fdiv`) as an opaque atom. It eliminates variables
//! Fourier-Motzkin style, tightening each inequality by the gcd of its
//! coefficients (sound over the integers), and gives up rather than guess
//! where that is not enough to decide.

use std::collections::BTreeMap;
use std::fmt::Write as _;

mod picture;
pub use picture::{Cell, Part, Picture, Region};

// ---------------------------------------------------------------------------
// Terms and propositions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum E {
    Num(i128),
    Var(String),
    App(String, Vec<E>),
    Neg(Box<E>),
    Arith(char, Box<E>, Box<E>),
    Cmp(Cmp, Box<E>, Box<E>),
    And(Box<E>, Box<E>),
    Or(Box<E>, Box<E>),
    Not(Box<E>),
    Imp(Box<E>, Box<E>),
    Iff(Box<E>, Box<E>),
    Forall(Vec<String>, Box<E>),
    Ite(Box<E>, Box<E>, Box<E>),
    True,
    False,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

impl Cmp {
    fn sym(self) -> &'static str {
        match self {
            Cmp::Lt => "<",
            Cmp::Le => "≤",
            Cmp::Gt => ">",
            Cmp::Ge => "≥",
            Cmp::Eq => "=",
            Cmp::Ne => "≠",
        }
    }
}

fn b(e: E) -> Box<E> {
    Box::new(e)
}

/// Replace free variables, by name.
fn subst(e: &E, map: &BTreeMap<String, E>) -> E {
    let s = |x: &E| b(subst(x, map));
    match e {
        E::Var(v) => map.get(v).cloned().unwrap_or_else(|| e.clone()),
        E::Num(_) | E::True | E::False => e.clone(),
        E::App(f, args) => E::App(f.clone(), args.iter().map(|a| subst(a, map)).collect()),
        E::Neg(x) => E::Neg(s(x)),
        E::Not(x) => E::Not(s(x)),
        E::Arith(o, x, y) => E::Arith(*o, s(x), s(y)),
        E::Cmp(o, x, y) => E::Cmp(*o, s(x), s(y)),
        E::And(x, y) => E::And(s(x), s(y)),
        E::Or(x, y) => E::Or(s(x), s(y)),
        E::Imp(x, y) => E::Imp(s(x), s(y)),
        E::Iff(x, y) => E::Iff(s(x), s(y)),
        E::Ite(c, x, y) => E::Ite(s(c), s(x), s(y)),
        E::Forall(vs, body) => {
            let mut inner = map.clone();
            for v in vs {
                inner.remove(v);
            }
            E::Forall(vs.clone(), b(subst(body, &inner)))
        }
    }
}

/// Rewrite every subterm equal to `from` into `to`.
fn replace(e: &E, from: &E, to: &E) -> E {
    if e == from {
        return to.clone();
    }
    let r = |x: &E| b(replace(x, from, to));
    match e {
        E::Num(_) | E::Var(_) | E::True | E::False => e.clone(),
        E::App(f, args) => E::App(
            f.clone(),
            args.iter().map(|a| replace(a, from, to)).collect(),
        ),
        E::Neg(x) => E::Neg(r(x)),
        E::Not(x) => E::Not(r(x)),
        E::Arith(o, x, y) => E::Arith(*o, r(x), r(y)),
        E::Cmp(o, x, y) => E::Cmp(*o, r(x), r(y)),
        E::And(x, y) => E::And(r(x), r(y)),
        E::Or(x, y) => E::Or(r(x), r(y)),
        E::Imp(x, y) => E::Imp(r(x), r(y)),
        E::Iff(x, y) => E::Iff(r(x), r(y)),
        E::Ite(c, x, y) => E::Ite(r(c), r(x), r(y)),
        E::Forall(vs, body) => E::Forall(vs.clone(), r(body)),
    }
}

/// Find values for the variables `blanks` that make `pattern` the same as
/// `target`, adding them to `found`. A variable met twice must get the same
/// value both times.
fn match_blanks(pattern: &E, target: &E, blanks: &[&str], found: &mut BTreeMap<String, E>) -> bool {
    let mut m = |x: &E, y: &E| match_blanks(x, y, blanks, found);
    match (pattern, target) {
        (E::Var(v), _) if blanks.contains(&v.as_str()) => match found.get(v) {
            Some(value) => value == target,
            None => {
                found.insert(v.clone(), target.clone());
                true
            }
        },
        (E::App(f, xs), E::App(g, ys)) => {
            f == g && xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| m(x, y))
        }
        (E::Neg(x), E::Neg(y)) | (E::Not(x), E::Not(y)) => m(x, y),
        (E::Arith(o, x1, x2), E::Arith(p, y1, y2)) => o == p && m(x1, y1) && m(x2, y2),
        (E::Cmp(o, x1, x2), E::Cmp(p, y1, y2)) => o == p && m(x1, y1) && m(x2, y2),
        (E::And(x1, x2), E::And(y1, y2))
        | (E::Or(x1, x2), E::Or(y1, y2))
        | (E::Imp(x1, x2), E::Imp(y1, y2))
        | (E::Iff(x1, x2), E::Iff(y1, y2)) => m(x1, y1) && m(x2, y2),
        (E::Ite(c, x1, x2), E::Ite(d, y1, y2)) => m(c, d) && m(x1, y1) && m(x2, y2),
        // Under a ∀ nothing is filled in: the two must already agree.
        _ => pattern == target,
    }
}

/// The first `if` in reading order, the one Lean's `split` takes.
fn first_ite(e: &E) -> Option<&E> {
    match e {
        E::Ite(..) => Some(e),
        E::Num(_) | E::Var(_) | E::True | E::False => None,
        E::App(_, args) => args.iter().find_map(first_ite),
        E::Neg(x) | E::Not(x) => first_ite(x),
        E::Forall(_, x) => first_ite(x),
        E::Arith(_, x, y)
        | E::Cmp(_, x, y)
        | E::And(x, y)
        | E::Or(x, y)
        | E::Imp(x, y)
        | E::Iff(x, y) => first_ite(x).or_else(|| first_ite(y)),
    }
}

// ---------------------------------------------------------------------------
// Printing, as Lean prints
// ---------------------------------------------------------------------------

const MAX: u32 = 1024;

/// Text, binding strength, and whether it ends in an open `if` or `∀` (which
/// then needs brackets anywhere but last).
fn show(e: &E) -> (String, u32, bool) {
    let paren = |t: (String, u32, bool), need: u32, last: bool| -> String {
        if t.1 < need && !(last && t.2) || (t.2 && !last) {
            format!("({})", t.0)
        } else {
            t.0
        }
    };
    match e {
        E::Num(n) => (n.to_string(), MAX, false),
        E::Var(v) => (v.clone(), MAX, false),
        E::True => ("True".into(), MAX, false),
        E::False => ("False".into(), MAX, false),
        // Lean prints `Int.toNat x` as `x.toNat`, `(n - 1).toNat`.
        E::App(f, args) if f == "Int.toNat" && args.len() == 1 => (
            format!("{}.toNat", paren(show(&args[0]), MAX, false)),
            MAX,
            false,
        ),
        E::App(f, args) => {
            let mut s = f.clone();
            for a in args {
                s.push(' ');
                s.push_str(&paren(show(a), MAX, false));
            }
            (s, MAX - 1, false)
        }
        E::Neg(x) => (format!("-{}", paren(show(x), 75, false)), 75, false),
        E::Not(x) => {
            let t = show(x);
            let open = t.2;
            (format!("¬{}", paren(t, 40, true)), 40, open)
        }
        E::Arith(o, x, y) => {
            let p = if matches!(o, '*' | '/' | '%') { 70 } else { 65 };
            let r = show(y);
            let open = r.2;
            (
                format!("{} {o} {}", paren(show(x), p, false), paren(r, p + 1, true)),
                p,
                open,
            )
        }
        E::Cmp(o, x, y) => {
            let r = show(y);
            let open = r.2;
            (
                format!(
                    "{} {} {}",
                    paren(show(x), 51, false),
                    o.sym(),
                    paren(r, 51, true)
                ),
                50,
                open,
            )
        }
        E::And(x, y) | E::Or(x, y) | E::Imp(x, y) | E::Iff(x, y) => {
            let (sym, p) = match e {
                E::And(..) => ("∧", 35),
                E::Or(..) => ("∨", 30),
                E::Imp(..) => ("→", 25),
                _ => ("↔", 20),
            };
            let r = show(y);
            let open = r.2;
            (
                format!(
                    "{} {sym} {}",
                    paren(show(x), p + 1, false),
                    paren(r, p, true)
                ),
                p,
                open,
            )
        }
        E::Ite(c, x, y) => (
            format!(
                "if {} then {} else {}",
                show(c).0,
                show(x).0,
                paren(show(y), 0, true)
            ),
            0,
            true,
        ),
        E::Forall(vs, body) => (
            format!("∀ ({} : Int), {}", vs.join(" "), show(body).0),
            0,
            true,
        ),
    }
}

fn text(e: &E) -> String {
    show(e).0
}

// ---------------------------------------------------------------------------
// Reading the reduced Lean
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Id(String),
    Num(i128),
    Sym(&'static str),
}

const SYMS: &[(&str, &str)] = &[
    ("<;>", "<;>"),
    (":=", ":="),
    ("<->", "↔"),
    ("<=", "≤"),
    (">=", "≥"),
    ("!=", "≠"),
    ("->", "→"),
    ("/\\", "∧"),
    ("\\/", "∨"),
    ("↔", "↔"),
    ("≤", "≤"),
    ("≥", "≥"),
    ("≠", "≠"),
    ("→", "→"),
    ("∧", "∧"),
    ("∨", "∨"),
    ("¬", "¬"),
    ("∀", "∀"),
    ("·", "·"),
    ("(", "("),
    (")", ")"),
    (":", ":"),
    (",", ","),
    ("<", "<"),
    (">", ">"),
    ("=", "="),
    ("+", "+"),
    ("-", "-"),
    ("*", "*"),
    ("/", "/"),
    ("%", "%"),
    (".toNat", ".toNat"),
];

fn lex(s: &str, line: usize) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        if c.is_whitespace() {
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if let Some((pat, sym)) = SYMS.iter().find(|(p, _)| rest.starts_with(p)) {
            out.push(Tok::Sym(sym));
            rest = &rest[pat.len()..];
            continue;
        }
        if c == '«' {
            let end = rest
                .find('»')
                .ok_or(format!("line {line}: a « without its »"))?;
            out.push(Tok::Id(rest[..end + '»'.len_utf8()].to_string()));
            rest = &rest[end + '»'.len_utf8()..];
            continue;
        }
        if c.is_ascii_digit() {
            let n = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let v = rest[..n]
                .parse::<i128>()
                .map_err(|_| format!("line {line}: a number too big for this checker"))?;
            out.push(Tok::Num(v));
            rest = &rest[n..];
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let n = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '\'' || c == '.'))
                .unwrap_or(rest.len());
            let word = &rest[..n];
            if word == "forall" {
                out.push(Tok::Sym("∀"));
            } else {
                out.push(Tok::Id(word.to_string()));
            }
            rest = &rest[n..];
            continue;
        }
        return Err(format!("line {line}: `{c}` isn't in the reduced Lean"));
    }
    Ok(out)
}

struct Parser<'a> {
    toks: &'a [Tok],
    i: usize,
    line: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i)
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Sym(x)) if *x == s)
    }
    fn is_id(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Id(x)) if x == s)
    }
    fn eat(&mut self, s: &str) -> Result<(), String> {
        if self.is_sym(s) || self.is_id(s) {
            self.i += 1;
            Ok(())
        } else {
            Err(self.err(&format!("`{s}`")))
        }
    }
    fn err(&self, want: &str) -> String {
        match self.peek() {
            Some(t) => format!("line {}: expected {want}, found {}", self.line, tok_text(t)),
            None => format!("line {}: expected {want}, but the line ends", self.line),
        }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(Tok::Id(s)) => {
                let s = s.clone();
                self.i += 1;
                Ok(s)
            }
            _ => Err(self.err("a name")),
        }
    }

    /// `(x y : Int)` binders and `(h : P)` hypotheses, in order.
    fn binders(&mut self) -> Result<Vec<Entry>, String> {
        let mut out = Vec::new();
        while self.is_sym("(") {
            self.i += 1;
            let mut names = vec![self.ident()?];
            while let Some(Tok::Id(_)) = self.peek() {
                names.push(self.ident()?);
            }
            self.eat(":")?;
            if self.is_id("Int") {
                self.i += 1;
                out.extend(names.into_iter().map(|n| Entry {
                    name: Some(n),
                    ty: Ty::Int,
                }));
            } else {
                let p = self.expr(0)?;
                out.extend(names.into_iter().map(|n| Entry {
                    name: Some(n),
                    ty: Ty::Prop(p.clone()),
                }));
            }
            self.eat(")")?;
        }
        Ok(out)
    }

    fn expr(&mut self, min: u32) -> Result<E, String> {
        let mut lhs = self.prefix()?;
        loop {
            let (lp, rp, mk): (u32, u32, fn(E, E) -> E) = match self.peek() {
                Some(Tok::Sym("↔")) => (20, 21, |a, c| E::Iff(b(a), b(c))),
                Some(Tok::Sym("→")) => (25, 25, |a, c| E::Imp(b(a), b(c))),
                Some(Tok::Sym("∨")) => (30, 30, |a, c| E::Or(b(a), b(c))),
                Some(Tok::Sym("∧")) => (35, 35, |a, c| E::And(b(a), b(c))),
                Some(Tok::Sym("<")) => (50, 51, |a, c| E::Cmp(Cmp::Lt, b(a), b(c))),
                Some(Tok::Sym("≤")) => (50, 51, |a, c| E::Cmp(Cmp::Le, b(a), b(c))),
                Some(Tok::Sym(">")) => (50, 51, |a, c| E::Cmp(Cmp::Gt, b(a), b(c))),
                Some(Tok::Sym("≥")) => (50, 51, |a, c| E::Cmp(Cmp::Ge, b(a), b(c))),
                Some(Tok::Sym("=")) => (50, 51, |a, c| E::Cmp(Cmp::Eq, b(a), b(c))),
                Some(Tok::Sym("≠")) => (50, 51, |a, c| E::Cmp(Cmp::Ne, b(a), b(c))),
                Some(Tok::Sym("+")) => (65, 66, |a, c| E::Arith('+', b(a), b(c))),
                Some(Tok::Sym("-")) => (65, 66, |a, c| E::Arith('-', b(a), b(c))),
                Some(Tok::Sym("*")) => (70, 71, |a, c| E::Arith('*', b(a), b(c))),
                Some(Tok::Sym("/")) => (70, 71, |a, c| E::Arith('/', b(a), b(c))),
                Some(Tok::Sym("%")) => (70, 71, |a, c| E::Arith('%', b(a), b(c))),
                _ => break,
            };
            if lp < min {
                break;
            }
            self.i += 1;
            let rhs = self.expr(rp)?;
            lhs = mk(lhs, rhs);
        }
        Ok(lhs)
    }

    fn starts_atom(&self) -> bool {
        matches!(self.peek(), Some(Tok::Num(_)) | Some(Tok::Sym("(")))
            || matches!(self.peek(), Some(Tok::Id(s)) if !KEYWORDS.contains(&s.as_str()))
    }

    fn atom(&mut self) -> Result<E, String> {
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.i += 1;
                Ok(E::Num(n))
            }
            Some(Tok::Sym("(")) => {
                self.i += 1;
                let e = self.expr(0)?;
                self.eat(")")?;
                // `(n - 1).toNat`
                if self.is_sym(".toNat") {
                    self.i += 1;
                    return Ok(E::App("Int.toNat".into(), vec![e]));
                }
                Ok(e)
            }
            Some(Tok::Id(s)) if s == "True" => {
                self.i += 1;
                Ok(E::True)
            }
            Some(Tok::Id(s)) if s == "False" => {
                self.i += 1;
                Ok(E::False)
            }
            // `n.toNat` lexes as one name.
            Some(Tok::Id(s)) if s.ends_with(".toNat") && s.len() > ".toNat".len() => {
                self.i += 1;
                let base = s.trim_end_matches(".toNat").to_string();
                Ok(E::App("Int.toNat".into(), vec![E::Var(base)]))
            }
            Some(Tok::Id(s)) if !KEYWORDS.contains(&s.as_str()) => {
                self.i += 1;
                Ok(E::Var(s))
            }
            _ => Err(self.err("a term")),
        }
    }

    fn prefix(&mut self) -> Result<E, String> {
        if self.is_sym("-") {
            self.i += 1;
            return Ok(E::Neg(b(self.expr(75)?)));
        }
        if self.is_sym("¬") {
            self.i += 1;
            return Ok(E::Not(b(self.expr(40)?)));
        }
        if self.is_id("if") {
            self.i += 1;
            let c = self.expr(0)?;
            self.eat("then")?;
            let x = self.expr(0)?;
            self.eat("else")?;
            let y = self.expr(0)?;
            return Ok(E::Ite(b(c), b(x), b(y)));
        }
        if self.is_sym("∀") {
            self.i += 1;
            let mut vs = Vec::new();
            if self.is_sym("(") {
                for e in self.binders()? {
                    if e.ty != Ty::Int {
                        return Err(format!(
                            "line {}: ∀ over something other than Int isn't in the reduced Lean",
                            self.line
                        ));
                    }
                    vs.push(e.name.unwrap_or_default());
                }
            } else {
                while let Some(Tok::Id(_)) = self.peek() {
                    if self.is_id("Int") {
                        break;
                    }
                    vs.push(self.ident()?);
                }
                if self.is_sym(":") {
                    self.i += 1;
                    self.eat("Int")?;
                }
            }
            self.eat(",")?;
            let body = self.expr(0)?;
            return Ok(E::Forall(vs, b(body)));
        }
        let head = self.atom()?;
        if let E::Var(f) = &head
            && self.starts_atom()
        {
            let mut args = Vec::new();
            while self.starts_atom() {
                args.push(self.atom()?);
            }
            return Ok(E::App(f.clone(), args));
        }
        Ok(head)
    }
}

const KEYWORDS: &[&str] = &["if", "then", "else", "Int", "by", "fun", "let"];

fn tok_text(t: &Tok) -> String {
    match t {
        Tok::Id(s) => format!("`{s}`"),
        Tok::Num(n) => format!("`{n}`"),
        Tok::Sym(s) => format!("`{s}`"),
    }
}

// ---------------------------------------------------------------------------
// Goals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Ty {
    Int,
    Prop(E),
}

/// One line of the context: a variable or a hypothesis. A `None` name is
/// inaccessible (Lean's `h✝`): made by `split`, unusable by name.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    name: Option<String>,
    ty: Ty,
}

#[derive(Debug, Clone)]
struct Goal {
    tag: String,
    ctx: Vec<Entry>,
    target: E,
}

const SUPERSCRIPTS: [char; 10] = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];

fn superscript(n: usize) -> String {
    n.to_string()
        .chars()
        .map(|c| SUPERSCRIPTS[c.to_digit(10).unwrap_or(0) as usize])
        .collect()
}

impl Goal {
    /// The goal as Lean prints it.
    fn render(&self) -> String {
        let mut out = String::new();
        if !self.tag.is_empty() {
            let _ = writeln!(out, "case {}", self.tag);
        }
        // Inaccessible names count back from the newest: h✝, h✝¹, h✝², …
        let total = self.ctx.iter().filter(|e| e.name.is_none()).count();
        let mut seen = 0;
        let names: Vec<String> = self
            .ctx
            .iter()
            .map(|e| match &e.name {
                Some(n) => n.clone(),
                None => {
                    seen += 1;
                    let age = total - seen;
                    if age == 0 {
                        "h✝".to_string()
                    } else {
                        format!("h✝{}", superscript(age))
                    }
                }
            })
            .collect();
        let mut i = 0;
        while i < self.ctx.len() {
            let mut j = i + 1;
            while j < self.ctx.len() && self.ctx[j].ty == self.ctx[i].ty {
                j += 1;
            }
            let ty = match &self.ctx[i].ty {
                Ty::Int => "Int".to_string(),
                Ty::Prop(p) => text(p),
            };
            let _ = writeln!(out, "{} : {ty}", names[i..j].join(" "));
            i = j;
        }
        let _ = write!(out, "⊢ {}", text(&self.target));
        out
    }

    fn hyp(&self, name: &str) -> Option<&E> {
        self.ctx.iter().rev().find_map(|e| match (&e.name, &e.ty) {
            (Some(n), Ty::Prop(p)) if n == name => Some(p),
            _ => None,
        })
    }
}

fn render_goals(goals: &[Goal]) -> String {
    goals
        .iter()
        .map(Goal::render)
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn join_tag(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_string()
    } else {
        format!("{parent}.{child}")
    }
}

// ---------------------------------------------------------------------------
// Tactics
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Tac {
    Intro(Vec<String>),
    Unfold(Vec<String>),
    /// `unfold f at h`: in hypothesis h instead of the goal.
    UnfoldAt(Vec<String>, String),
    Split,
    Constructor,
    Exact(String),
    /// `exact name a b h (by omega)`: a theorem proved above, with a value
    /// for each of its variables and a proof of each of its hypotheses, in
    /// its own order.
    ExactTheorem(String, Vec<String>),
    Rfl,
    Omega,
    Trace,
    Bullet(Vec<(usize, Tac)>),
    All(Box<Tac>, Box<Tac>),
    /// `all_goals t`: `t` on every goal.
    AllGoals(Box<Tac>),
    /// `fun_induction f x y`: induction following `f`'s own branches.
    FunInduction(String, Vec<String>),
    /// `rename_i a b h`: names for the last unnamed things in the goal
    /// (the `x✝` ones), in their order.
    RenameI(Vec<String>),
    /// `have name := theorem a b (by omega)`: what a theorem proved above
    /// says at these values, as a new hypothesis.
    Have(String, String, Vec<String>),
}

/// A definition `p2w lean` wrote: parameters and body.
#[derive(Debug, Clone)]
struct Def {
    params: Vec<String>,
    body: E,
    /// Calls itself, with a measure (`termination_by`). Lean won't compute
    /// such a definition in `rfl` or `decide` (measured): only `#eval` runs it.
    recursive: bool,
}

/// What the checker says about one file.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    /// What Lean would print: `trace_state` goals and `#eval` values, in order.
    pub output: String,
    /// One per problem, in the student's terms, with its line.
    pub errors: Vec<String>,
    /// The teaching view: each tactic, the goals after it, and for `omega`
    /// the derivation or the counterexample.
    pub steps: String,
    /// Theorems that pass but prove nothing: their hypotheses can never all
    /// be true, so anything follows from them. Lean accepts these; the
    /// student should know. One per theorem, with its line.
    pub warnings: Vec<String>,
    /// A picture of A and B for each theorem that has one (`picture.rs`).
    pub pictures: Vec<Picture>,
}

impl Checked {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// How deeply `#eval` follows a definition calling itself.
const MAX_EVAL_DEPTH: u32 = 2000;

struct Checker {
    defs: BTreeMap<String, Def>,
    /// The theorems proved so far: what each takes and what it says.
    theorems: BTreeMap<String, (Vec<Entry>, E)>,
    /// The current depth of `#eval` inside recursive definitions.
    depth: std::cell::Cell<u32>,
    out: String,
    steps: String,
    warnings: Vec<String>,
    /// Values for the variables a picture doesn't put on an axis, keyed
    /// `theorem.variable`; 0 when absent.
    fixed: BTreeMap<String, i128>,
    pictures: Vec<Picture>,
}

/// Check every `def`, `theorem`, `example` and `#eval` in `source`.
pub fn check(source: &str) -> Checked {
    check_parts(&[("", source)], &BTreeMap::new())
}

/// Check a student's `theorems` against the definitions `p2w lean` wrote
/// (`defs`). Line numbers in the result are the theorems' own, as the
/// student sees them; a problem inside the translation says so.
pub fn check_theorems(defs: &str, theorems: &str) -> Checked {
    check_theorems_at(defs, theorems, &BTreeMap::new())
}

/// [`check_theorems`], with the pictures' other variables fixed at
/// `fixed` (keyed `theorem.variable`).
pub fn check_theorems_at(defs: &str, theorems: &str, fixed: &BTreeMap<String, i128>) -> Checked {
    check_parts(&[("in the translation, ", defs), ("", theorems)], fixed)
}

/// Why a function's loop invariants don't prove its promise: the first
/// thing a proof by induction needs that fails, with values that show it.
/// `in_loop` counts the loops as [`LoopProof::loops`] lists them.
#[derive(Debug, Clone, PartialEq)]
pub enum LoopFault {
    /// Invariant number `invariant` of the loop the function starts is
    /// false before the first time round, for these values of the
    /// function's parameters.
    NotAtStart {
        in_loop: usize,
        invariant: usize,
        values: String,
    },
    /// From these values, which meet every invariant and the loop's test,
    /// one time round leaves invariant number `invariant` false.
    NotKept {
        in_loop: usize,
        invariant: usize,
        values: String,
    },
    /// Loop `from` can end with these values, which meet all its
    /// invariants, and they make invariant number `invariant` of the loop
    /// that runs next, `in_loop`, false before its first time round.
    NotHandedOn {
        from: usize,
        in_loop: usize,
        invariant: usize,
        values: String,
    },
    /// These values meet every invariant with the loop finished, and the
    /// promise is false there.
    NotEnough { in_loop: usize, values: String },
    /// The promise is false for these values of the function's parameters,
    /// on a way through it that runs no loop: `check_promises` gives the
    /// promise as false, with the values.
    NoLoop { values: String },
    /// One time round loop `outer` can reach the loop inside it,
    /// `in_loop`, with these values, which meet all of `outer`'s
    /// invariants, and they make invariant number `invariant` of `in_loop`
    /// false before its first time round.
    NotAtInner {
        outer: usize,
        in_loop: usize,
        invariant: usize,
        values: String,
    },
    /// From these values, which meet every invariant of `in_loop`, a loop
    /// inside another, a `break` leaves it with invariant number
    /// `invariant` false: the loop around it counts on the invariants
    /// where this one ends.
    NotAtBreak {
        in_loop: usize,
        invariant: usize,
        values: String,
    },
}

impl LoopFault {
    /// The values that show the fault, as text: `x = 1, y = 0`.
    pub fn values_mut(&mut self) -> &mut String {
        match self {
            LoopFault::NotAtStart { values, .. }
            | LoopFault::NotKept { values, .. }
            | LoopFault::NotHandedOn { values, .. }
            | LoopFault::NotEnough { values, .. }
            | LoopFault::NoLoop { values }
            | LoopFault::NotAtInner { values, .. }
            | LoopFault::NotAtBreak { values, .. } => values,
        }
    }
}

/// One loop of a proof, as Lean text: its helper, its invariants, and
/// what its theorem says (the promise about the helper's call; for a loop
/// inside another, where it ends). `results`: for a loop inside another,
/// the variables it changes, each with the helper `helper.variable`.
pub struct LoopPart<'a> {
    pub helper: &'a str,
    pub invariants: &'a [String],
    pub goal: &'a str,
    pub results: &'a [String],
}

/// What a proof about a function's loops is made of, as Lean text: the
/// function, its parameters, its `requires` conditions, its promise, and
/// each loop. Where the function starts each loop, and with what values,
/// is read from its definition.
pub struct LoopProof<'a> {
    pub function: &'a str,
    pub params: &'a [String],
    pub requires: &'a [String],
    pub goal: &'a str,
    pub loops: &'a [LoopPart<'a>],
}

/// The shape of a definition's body: its `if` tree, and what each branch
/// ends in.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// `if c then a else b`: the two branches.
    If(Box<Shape>, Box<Shape>),
    /// A branch that is nothing but a call: the function, and each value
    /// it is given, as Lean text.
    Call(String, Vec<String>),
    /// A branch that is anything else.
    Value,
}

/// A value as it is written after a function's name: in brackets unless
/// it is one word.
fn as_argument(e: &E) -> String {
    let (text, strength, _) = show(e);
    if strength < MAX || text.starts_with('-') {
        format!("({text})")
    } else {
        text
    }
}

/// The shape of the definition `name`'s body.
pub fn shape(defs: &str, name: &str) -> Option<Shape> {
    fn of(e: &E) -> Shape {
        match e {
            E::Ite(_, x, y) => Shape::If(Box::new(of(x)), Box::new(of(y))),
            E::App(f, args) => Shape::Call(f.clone(), args.iter().map(as_argument).collect()),
            _ => Shape::Value,
        }
    }
    Some(of(&definitions(defs).defs.get(name)?.body))
}

/// One case `fun_induction` makes of a definition: a branch of its body.
#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    /// How many `if` conditions lead to the branch: one unnamed hypothesis
    /// each.
    pub conditions: usize,
    /// How many times the branch calls the definition itself: one
    /// induction hypothesis each.
    pub recursions: usize,
    /// Every other function the branch calls, in its conditions or its
    /// value, each once, a call's own arguments before it: the function,
    /// and each value it is given, as Lean text.
    pub calls: Vec<(String, Vec<String>)>,
}

/// What `fun_induction name ...` makes: the parameters it gives new,
/// unnamed variables for (the ones a recursive call changes), and its
/// cases in order.
pub fn induction_cases(defs: &str, name: &str) -> Option<(Vec<String>, Vec<Case>)> {
    fn calls_in(e: &E, own: &str, out: &mut Vec<(String, Vec<String>)>) {
        match e {
            E::App(f, args) => {
                for a in args {
                    calls_in(a, own, out);
                }
                let call = (f.clone(), args.iter().map(as_argument).collect());
                if f != own && !out.contains(&call) {
                    out.push(call);
                }
            }
            E::Num(_) | E::Var(_) | E::True | E::False => {}
            E::Neg(x) | E::Not(x) | E::Forall(_, x) => calls_in(x, own, out),
            E::Arith(_, x, y)
            | E::Cmp(_, x, y)
            | E::And(x, y)
            | E::Or(x, y)
            | E::Imp(x, y)
            | E::Iff(x, y) => {
                calls_in(x, own, out);
                calls_in(y, own, out);
            }
            E::Ite(c, x, y) => {
                calls_in(c, own, out);
                calls_in(x, own, out);
                calls_in(y, own, out);
            }
        }
    }
    let c = definitions(defs);
    let def = c.defs.get(name)?;
    let mut recursive = Vec::new();
    recursive_calls(&def.body, name, &mut Vec::new(), &mut recursive);
    let varying: Vec<String> = def
        .params
        .iter()
        .enumerate()
        .filter(|(i, p)| {
            !recursive
                .iter()
                .all(|(args, _)| args.get(*i) == Some(&E::Var((*p).clone())))
        })
        .map(|(_, p)| p.clone())
        .collect();
    let mut leaves = Vec::new();
    branches(&def.body, &mut Vec::new(), &mut leaves);
    let cases = leaves
        .iter()
        .map(|(conds, leaf)| {
            let mut own = Vec::new();
            recursive_calls(leaf, name, &mut Vec::new(), &mut own);
            let mut calls = Vec::new();
            for cond in conds {
                calls_in(cond, name, &mut calls);
            }
            calls_in(leaf, name, &mut calls);
            Case {
                conditions: conds.len(),
                recursions: own.len(),
                calls,
            }
        })
        .collect();
    Some((varying, cases))
}

fn definitions(defs: &str) -> Checker {
    let mut c = Checker {
        defs: BTreeMap::new(),
        theorems: BTreeMap::new(),
        depth: std::cell::Cell::new(0),
        out: String::new(),
        steps: String::new(),
        warnings: Vec::new(),
        fixed: BTreeMap::new(),
        pictures: Vec::new(),
    };
    for item in items(defs) {
        let _ = c.item(&item);
    }
    c
}

/// For each branch of the definition `name`, in `fun_induction`'s order:
/// the function it ends by calling, when it is nothing but a call.
pub fn branch_calls(defs: &str, name: &str) -> Option<Vec<Option<String>>> {
    let c = definitions(defs);
    let mut leaves = Vec::new();
    branches(&c.defs.get(name)?.body, &mut Vec::new(), &mut leaves);
    Some(
        leaves
            .into_iter()
            .map(|(_, leaf)| match leaf {
                E::App(f, _) => Some(f),
                _ => None,
            })
            .collect(),
    )
}

/// Find what is wrong with the invariants (docs/CONTRACTS.md, step 4):
/// each must be true when its loop starts (from the function's first
/// values, or from where the loop before it ends), each must be kept by
/// every way through one time round, and together they must give the
/// promise when the loops end. Each is one arithmetic goal. None when all
/// hold as far as `omega` can tell, or it can't give values.
pub fn loop_fault(defs: &str, proof: &LoopProof) -> Option<LoopFault> {
    let c = definitions(defs);
    let prop = |text: &String| -> Option<E> {
        let toks = lex(text, 0).ok()?;
        let mut p = Parser {
            toks: &toks,
            i: 0,
            line: 0,
        };
        let e = p.expr(0).ok()?;
        (p.i == toks.len()).then_some(e)
    };
    let all = |texts: &[String]| texts.iter().map(prop).collect::<Option<Vec<E>>>();
    let requires = all(proof.requires)?;
    // A loop: its variables, and each of its helpers with the variable it
    // gives (one helper, giving the function's answer, unless the loop is
    // inside another).
    struct Part<'a> {
        helper: &'a str,
        vars: &'a [String],
        answer: Option<&'a Def>,
        results: Vec<(&'a String, String, &'a Def)>,
        invariants: Vec<E>,
        goal: E,
    }
    let parts = proof
        .loops
        .iter()
        .map(|l| {
            let results = l
                .results
                .iter()
                .map(|v| {
                    let name = format!("{}.{v}", l.helper);
                    let def = c.defs.get(&name)?;
                    Some((v, name, def))
                })
                .collect::<Option<Vec<_>>>()?;
            let answer = if results.is_empty() {
                Some(c.defs.get(l.helper)?)
            } else {
                None
            };
            Some(Part {
                helper: l.helper,
                vars: &answer.or(results.first().map(|r| r.2))?.params,
                answer,
                results,
                invariants: all(l.invariants)?,
                goal: prop(&l.goal.to_string())?,
            })
        })
        .collect::<Option<Vec<Part>>>()?;
    let int = |v: &String| Entry {
        name: Some(v.clone()),
        ty: Ty::Int,
    };
    let given = |e: &E| Entry {
        name: None,
        ty: Ty::Prop(e.clone()),
    };
    // The values that make `target` false with `facts` true, if any.
    const FALSE_WHEN: &str = "it is false when ";
    let fails = |vars: &[String], facts: &[&E], target: E| -> Result<(), Option<String>> {
        let r = omega(&Goal {
            tag: String::new(),
            ctx: vars
                .iter()
                .map(int)
                .chain(facts.iter().map(|e| given(e)))
                .collect(),
            target,
        });
        if r.proved {
            Ok(())
        } else {
            Err(r.short.strip_prefix(FALSE_WHEN).map(str::to_string))
        }
    };
    let at = |part: &Part, values: &[E]| -> Option<BTreeMap<String, E>> {
        (values.len() == part.vars.len()).then(|| {
            part.vars
                .iter()
                .cloned()
                .zip(values.iter().cloned())
                .collect()
        })
    };
    // The function's `requires` are facts inside a loop too, while they
    // still hold of its variables: at the values the loop is reached with,
    // and after each time round.
    let still = |vars: &[String], known: &[&E], values: &BTreeMap<String, E>| {
        let facts: Vec<&E> = requires.iter().chain(known.iter().copied()).collect();
        requires
            .iter()
            .all(|r| fails(vars, &facts, subst(r, values)).is_ok())
    };
    let mut reached = vec![true; parts.len()];
    // 1. Each way through the function before a loop: the invariants are
    // true where it starts one, and the promise where it runs none.
    let function = c.defs.get(proof.function)?;
    let own_call = if function.params.is_empty() {
        E::Var(proof.function.to_string())
    } else {
        E::App(
            proof.function.to_string(),
            function.params.iter().map(|v| E::Var(v.clone())).collect(),
        )
    };
    let goal = prop(&proof.goal.to_string())?;
    let mut ways = Vec::new();
    branches(&function.body, &mut Vec::new(), &mut ways);
    for (conds, leaf) in &ways {
        let facts: Vec<&E> = requires.iter().chain(conds).collect();
        let entry = match leaf {
            E::App(f, args) => parts
                .iter()
                .position(|p| p.answer.is_some() && p.helper == f)
                .and_then(|m| Some((m, at(&parts[m], args)?))),
            _ => None,
        };
        let Some((entry, start)) = entry else {
            if let Err(values) = fails(proof.params, &facts, replace(&goal, &own_call, leaf)) {
                return values.map(|values| LoopFault::NoLoop { values });
            }
            continue;
        };
        for (invariant, inv) in parts[entry].invariants.iter().enumerate() {
            if let Err(values) = fails(proof.params, &facts, subst(inv, &start)) {
                return values.map(|values| LoopFault::NotAtStart {
                    in_loop: entry,
                    invariant,
                    values,
                });
            }
        }
        let conds: Vec<&E> = conds.iter().collect();
        if !still(proof.params, &conds, &start) {
            reached[entry] = false;
        }
    }
    // Where a way through a loop ends.
    enum End {
        /// Round again, with these values.
        Again(BTreeMap<String, E>),
        /// On to another loop, with these values.
        To(usize, BTreeMap<String, E>),
        /// The function's answer.
        Answer(E),
        /// Out of a loop inside another, each variable it changes with
        /// its value there.
        Out(BTreeMap<String, E>),
    }
    // Every start of a loop inside loop `own` that `e` shows: the loop,
    // and the values it starts with; one it starts from before it. (A
    // call of `own`'s helper is its next time round, not a start.)
    fn starts(e: &E, own: usize, parts: &[Part], out: &mut Vec<(usize, Vec<E>)>) {
        match e {
            E::App(f, args) => {
                for a in args {
                    starts(a, own, parts, out);
                }
                let inside = parts
                    .iter()
                    .position(|p| p.results.iter().any(|(_, name, _)| name == f));
                if let Some(m) = inside
                    && m != own
                    && !out.contains(&(m, args.clone()))
                {
                    out.push((m, args.clone()));
                }
            }
            E::Num(_) | E::Var(_) | E::True | E::False => {}
            E::Neg(x) | E::Not(x) | E::Forall(_, x) => starts(x, own, parts, out),
            E::Arith(_, x, y)
            | E::Cmp(_, x, y)
            | E::And(x, y)
            | E::Or(x, y)
            | E::Imp(x, y)
            | E::Iff(x, y) => {
                starts(x, own, parts, out);
                starts(y, own, parts, out);
            }
            E::Ite(c, x, y) => {
                starts(c, own, parts, out);
                starts(x, own, parts, out);
                starts(y, own, parts, out);
            }
        }
    }
    // 2. Kept by each way through one time round, true where a loop
    // inside starts, handed on to the loop that runs next, and 3. enough
    // at the end. The loops in the order they run: each is listed after
    // the ones it runs into, and after the ones inside it. Three times
    // over, so the first fault found is the first one to fix: where the
    // loops inside start; then those loops by themselves; then the rest,
    // which count on where the loops inside end.
    for (phase, k) in (0..3).flat_map(|phase| (0..parts.len()).rev().map(move |k| (phase, k))) {
        let part = &parts[k];
        let vars = part.vars;
        // Each way through one time round: its conditions, what it shows
        // (for the loops inside), and where it ends.
        let mut ways: Vec<(Vec<E>, Vec<E>, End)> = Vec::new();
        if let Some(def) = part.answer {
            let mut leaves = Vec::new();
            branches(&def.body, &mut Vec::new(), &mut leaves);
            for (conds, leaf) in leaves {
                let next = match &leaf {
                    E::App(f, args) => parts
                        .iter()
                        .position(|p| p.answer.is_some() && p.helper == f)
                        .and_then(|m| Some((m, at(&parts[m], args)?))),
                    _ => None,
                };
                let end = match next {
                    Some((m, next)) if m == k => End::Again(next),
                    Some((m, next)) => End::To(m, next),
                    None => End::Answer(leaf.clone()),
                };
                ways.push((conds, vec![leaf], end));
            }
        } else {
            // The helpers of a loop inside another share their branches:
            // each gives its own variable at the end of each.
            let mut each: Vec<Vec<(Vec<E>, E)>> = Vec::new();
            for (_, _, def) in &part.results {
                let mut leaves = Vec::new();
                branches(&def.body, &mut Vec::new(), &mut leaves);
                each.push(leaves);
            }
            let count = each.first()?.len();
            if each.iter().any(|leaves| leaves.len() != count) {
                return None;
            }
            for way in 0..count {
                let conds = each[0][way].0.clone();
                let shown: Vec<E> = each.iter().map(|leaves| leaves[way].1.clone()).collect();
                let end = match &shown[0] {
                    E::App(f, args) if *f == part.results[0].1 => End::Again(at(part, args)?),
                    _ => End::Out(
                        part.results
                            .iter()
                            .zip(&shown)
                            .map(|((v, _, _), leaf)| ((*v).clone(), leaf.clone()))
                            .collect(),
                    ),
                };
                ways.push((conds, shown, end));
            }
        }
        let carried = reached[k]
            && ways.iter().all(|(conds, _, end)| match end {
                End::Again(next) => {
                    let conds: Vec<&E> = conds.iter().collect();
                    still(vars, &conds, next)
                }
                _ => true,
            });
        let call = E::App(
            part.helper.to_string(),
            vars.iter().map(|v| E::Var(v.clone())).collect(),
        );
        let mut later = None;
        for (conds, shown, end) in &ways {
            // The loops inside that this way runs: each must start with
            // its invariants true, and then gives where it ends as a fact.
            let mut inside = Vec::new();
            for e in conds.iter().chain(shown) {
                starts(e, k, &parts, &mut inside);
            }
            let mut ended: Vec<E> = Vec::new();
            for (m, values) in &inside {
                let start = at(&parts[*m], values)?;
                let facts: Vec<&E> = requires
                    .iter()
                    .filter(|_| carried)
                    .chain(&part.invariants)
                    .chain(conds)
                    .chain(&ended)
                    .collect();
                for (invariant, inv) in parts[*m].invariants.iter().enumerate() {
                    if phase == 0
                        && let Err(values) = fails(vars, &facts, subst(inv, &start))
                    {
                        return values.map(|values| LoopFault::NotAtInner {
                            outer: k,
                            in_loop: *m,
                            invariant,
                            values,
                        });
                    }
                }
                let known: Vec<&E> = part.invariants.iter().chain(conds).chain(&ended).collect();
                if phase == 0 && !(carried && still(vars, &known, &start)) {
                    reached[*m] = false;
                }
                ended.push(subst(&parts[*m].goal, &start));
            }
            if let (0, End::To(m, next)) = (phase, end) {
                let known: Vec<&E> = conds.iter().chain(&ended).collect();
                if !(carried && still(vars, &known, next)) {
                    reached[*m] = false;
                }
            }
            if phase != if part.answer.is_some() { 2 } else { 1 } {
                continue;
            }
            let facts: Vec<&E> = requires
                .iter()
                .filter(|_| carried)
                .chain(&part.invariants)
                .chain(conds)
                .chain(&ended)
                .collect();
            match end {
                End::Again(next) => {
                    for (invariant, inv) in part.invariants.iter().enumerate() {
                        if let Err(values) = fails(vars, &facts, subst(inv, next)) {
                            return values.map(|values| LoopFault::NotKept {
                                in_loop: k,
                                invariant,
                                values,
                            });
                        }
                    }
                }
                End::To(m, next) => {
                    for (invariant, inv) in parts[*m].invariants.iter().enumerate() {
                        if later.is_none()
                            && let Err(values) = fails(vars, &facts, subst(inv, next))
                        {
                            later = Some(values.map(|values| LoopFault::NotHandedOn {
                                from: k,
                                in_loop: *m,
                                invariant,
                                values,
                            }));
                        }
                    }
                }
                End::Answer(leaf) => {
                    if later.is_none()
                        && let Err(values) = fails(vars, &facts, replace(&part.goal, &call, leaf))
                    {
                        later =
                            Some(values.map(|values| LoopFault::NotEnough { in_loop: k, values }));
                    }
                }
                End::Out(last) => {
                    for (invariant, inv) in part.invariants.iter().enumerate() {
                        if let Err(values) = fails(vars, &facts, subst(inv, last)) {
                            return values.map(|values| LoopFault::NotAtBreak {
                                in_loop: k,
                                invariant,
                                values,
                            });
                        }
                    }
                }
            }
        }
        if let Some(fault) = later {
            return fault;
        }
    }
    None
}

fn check_parts(parts: &[(&str, &str)], fixed: &BTreeMap<String, i128>) -> Checked {
    let mut c = Checker {
        defs: BTreeMap::new(),
        theorems: BTreeMap::new(),
        depth: std::cell::Cell::new(0),
        out: String::new(),
        steps: String::new(),
        warnings: Vec::new(),
        fixed: fixed.clone(),
        pictures: Vec::new(),
    };
    let mut errors = Vec::new();
    for (label, source) in parts {
        for item in items(source) {
            if let Err(e) = c.item(&item) {
                errors.push(format!("{label}{e}"));
            }
        }
    }
    Checked {
        output: c.out,
        errors,
        steps: c.steps,
        warnings: c.warnings,
        pictures: c.pictures,
    }
}

/// A top-level item: its first line number and its lines (number, text),
/// comments removed.
struct Item {
    lines: Vec<(usize, String)>,
}

fn items(source: &str) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    for (n, raw) in source.lines().enumerate() {
        let line = match raw.find("--") {
            Some(i) => &raw[..i],
            None => raw,
        };
        if line.trim().is_empty() {
            continue;
        }
        // `termination_by` and `decreasing_by` start at column 0 but belong
        // to the `def` above them.
        let starts = !line.starts_with(char::is_whitespace)
            && !line.starts_with("termination_by")
            && !line.starts_with("decreasing_by");
        if starts || out.is_empty() {
            out.push(Item { lines: Vec::new() });
        }
        if let Some(it) = out.last_mut() {
            it.lines.push((n + 1, line.trim_end().to_string()));
        }
    }
    out
}

impl Checker {
    fn item(&mut self, item: &Item) -> Result<(), String> {
        let (first_line, first) = &item.lines[0];
        let word = first.split_whitespace().next().unwrap_or("");
        match word {
            "def" => self.def(item),
            "theorem" | "example" => self.theorem(item),
            "#eval" => {
                let all: String = item
                    .lines
                    .iter()
                    .map(|(_, l)| l.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let toks = lex(all.trim_start_matches("#eval"), *first_line)?;
                let mut p = Parser {
                    toks: &toks,
                    i: 0,
                    line: *first_line,
                };
                let e = p.expr(0)?;
                let v = self.eval(&e, *first_line)?;
                let _ = writeln!(self.out, "{v}");
                Ok(())
            }
            // The one option the translation sets: a warning Lean gives and
            // this checker never does, so there is nothing to turn off.
            "set_option" if first.trim() == "set_option linter.unusedVariables false" => Ok(()),
            _ => Err(format!(
                "line {first_line}: `{word}` isn't in the reduced Lean"
            )),
        }
    }

    fn def(&mut self, item: &Item) -> Result<(), String> {
        let line = item.lines[0].0;
        // The definition, then `termination_by M`, then `decreasing_by` and
        // its tactics (on that line or the indented lines after it).
        let end = item
            .lines
            .iter()
            .position(|(_, l)| l.starts_with("termination_by") || l.starts_with("decreasing_by"))
            .unwrap_or(item.lines.len());
        let mut measure_text: Option<(usize, String)> = None;
        let mut decreasing: Option<(usize, TacticLines)> = None;
        for (n, l) in &item.lines[end..] {
            if let Some(m) = l.strip_prefix("termination_by") {
                measure_text = Some((*n, m.trim().to_string()));
            } else if let Some(rest) = l.strip_prefix("decreasing_by") {
                let mut lines = Vec::new();
                if !rest.trim().is_empty() {
                    lines.push((*n, usize::MAX / 2, rest.trim().to_string()));
                }
                decreasing = Some((*n, lines));
            } else if let Some((_, lines)) = decreasing.as_mut() {
                let indent = l.len() - l.trim_start().len();
                lines.push((*n, indent, l.trim().to_string()));
            }
        }
        let all: String = item.lines[..end]
            .iter()
            .map(|(_, l)| l.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if all.contains(" let ") || all.contains(":= let") {
            // Kept off the reduced set for now: Lean's goals then show `let`.
            let name = all.split_whitespace().nth(1).unwrap_or("?").to_string();
            self.defs.insert(
                name,
                Def {
                    params: Vec::new(),
                    body: E::Var("let".into()),
                    recursive: false,
                },
            );
            return Ok(());
        }
        let toks = lex(&all, line)?;
        let mut p = Parser {
            toks: &toks,
            i: 0,
            line,
        };
        p.eat("def")?;
        let name = p.ident()?;
        let params: Vec<String> = p
            .binders()?
            .into_iter()
            .filter(|e| e.ty == Ty::Int)
            .filter_map(|e| e.name)
            .collect();
        p.eat(":")?;
        p.eat("Int")?;
        p.eat(":=")?;
        let body = p.expr(0)?;
        if p.peek().is_some() {
            return Err(p.err("the end of the definition"));
        }
        let mut calls = Vec::new();
        recursive_calls(&body, &name, &mut Vec::new(), &mut calls);
        let recursive = !calls.is_empty();
        // Registered before the check, as Lean keeps a definition whose
        // termination proof fails (later uses then fail too).
        self.defs.insert(
            name.clone(),
            Def {
                params: params.clone(),
                body,
                recursive,
            },
        );
        if !recursive {
            return Ok(());
        }
        let Some((mline, mtext)) = measure_text else {
            return Err(format!(
                "line {line}: `{name}` calls itself, and Lean can't see that it ends: give a measure \
                 that goes down at each call, with `termination_by` (Int has no built-in one)"
            ));
        };
        let toks = lex(&mtext, mline)?;
        let mut mp = Parser {
            toks: &toks,
            i: 0,
            line: mline,
        };
        let measure = mp.expr(0)?;
        if mp.peek().is_some() {
            return Err(mp.err("the end of the measure"));
        }
        let (dline, dlines) = decreasing.ok_or(format!(
            "line {mline}: say how the measure goes down, with `decreasing_by` and tactics"
        ))?;
        let tactics = parse_block(&dlines)?;
        // One goal per recursive call: the measure at the call's arguments
        // is smaller, under the `if` conditions on the way to it.
        // The context lists the parameters as Lean does (measured): those
        // every call passes unchanged come first, and only if the body uses
        // them otherwise; then the ones the calls change, in order.
        let fixed = |i: usize| {
            calls
                .iter()
                .all(|(args, _)| args.get(i) == Some(&E::Var(params[i].clone())))
        };
        let mut shown: Vec<&String> = (0..params.len())
            .filter(|&i| {
                fixed(i) && count_var(&body_of(&self.defs, &name), &params[i]) > calls.len()
            })
            .map(|i| &params[i])
            .collect();
        shown.extend((0..params.len()).filter(|&i| !fixed(i)).map(|i| &params[i]));
        let goals: Vec<Goal> = calls
            .iter()
            .map(|(args, conds)| {
                let map: BTreeMap<String, E> =
                    params.iter().cloned().zip(args.iter().cloned()).collect();
                let mut ctx: Vec<Entry> = shown
                    .iter()
                    .map(|p| Entry {
                        name: Some((*p).clone()),
                        ty: Ty::Int,
                    })
                    .collect();
                ctx.extend(conds.iter().map(|c| Entry {
                    name: None,
                    ty: Ty::Prop(c.clone()),
                }));
                Goal {
                    tag: String::new(),
                    ctx,
                    target: E::Cmp(Cmp::Lt, b(subst(&measure, &map)), b(measure.clone())),
                }
            })
            .collect();
        let _ = writeln!(
            self.steps,
            "termination of {name}: the measure goes down at each call"
        );
        let left = self.run(&tactics, goals)?;
        if !left.is_empty() {
            return Err(format!(
                "line {dline}: `{name}`'s measure isn't shown to go down; still to prove:\n{}",
                render_goals(&left)
            ));
        }
        let _ = writeln!(self.steps, "  {name} always finishes\n");
        Ok(())
    }

    fn theorem(&mut self, item: &Item) -> Result<(), String> {
        let line = item.lines[0].0;
        // The statement runs up to `:= by`; the tactics follow.
        let all: Vec<&(usize, String)> = item.lines.iter().collect();
        let mut head = String::new();
        let mut tactic_lines: Vec<(usize, usize, String)> = Vec::new(); // (line, indent, text)
        let mut in_proof = false;
        for (n, l) in &all {
            if in_proof {
                let indent = l.len() - l.trim_start().len();
                tactic_lines.push((*n, indent, l.trim().to_string()));
                continue;
            }
            if let Some(i) = l.find(":= by") {
                head.push_str(&l[..i]);
                head.push(' ');
                in_proof = true;
                let rest = l[i + ":= by".len()..].trim();
                if !rest.is_empty() {
                    tactic_lines.push((*n, usize::MAX / 2, rest.to_string()));
                }
            } else {
                head.push_str(l);
                head.push(' ');
            }
        }
        if !in_proof {
            return Err(format!(
                "line {line}: a theorem here is proved with `:= by` and tactics"
            ));
        }
        let toks = lex(&head, line)?;
        let mut p = Parser {
            toks: &toks,
            i: 0,
            line,
        };
        let kind = p.ident()?;
        let name = if kind == "theorem" {
            p.ident()?
        } else {
            "example".to_string()
        };
        let ctx = p.binders()?;
        p.eat(":")?;
        let target = p.expr(0)?;
        if p.peek().is_some() {
            return Err(p.err("`:= by`"));
        }
        let tactics = parse_block(&tactic_lines)?;
        let _ = writeln!(self.steps, "theorem {name}");
        let hyps: Vec<String> = ctx
            .iter()
            .filter(|e| matches!(e.ty, Ty::Prop(_)))
            .filter_map(|e| e.name.clone())
            .collect();
        // The hypotheses alone, with nothing to prove: if omega finds them
        // contradictory, any goal would follow. Atoms it can't see inside
        // (calls) stay opaque, so this only warns when it is sure.
        let vacuous = !hyps.is_empty()
            && omega(&Goal {
                tag: String::new(),
                ctx: ctx.clone(),
                target: E::False,
            })
            .proved;
        if let Some(pic) = self.picture(&name, &ctx, &target) {
            self.pictures.push(pic);
        }
        let stated = (ctx.clone(), target.clone());
        let goals = vec![Goal {
            tag: String::new(),
            ctx,
            target,
        }];
        let left = self.run(&tactics, goals)?;
        if !left.is_empty() {
            return Err(format!(
                "line {line}: `{name}` isn't finished; still to prove:\n{}",
                render_goals(&left)
            ));
        }
        if kind == "theorem" {
            self.theorems.insert(name.clone(), stated);
        }
        if vacuous {
            let never = match hyps.len() {
                1 => format!("{} can never be true", hyps[0]),
                2 => format!("{} can never both be true", hyps.join(" and ")),
                _ => format!("{} can never all be true", hyps.join(", ")),
            };
            let warning = format!(
                "line {line}: `{name}` is proved, but {never}, \
                 so it proves nothing: any claim follows from them"
            );
            let _ = writeln!(
                self.steps,
                "  proved, but it proves nothing:\n    {never}\n"
            );
            self.warnings.push(warning);
        } else {
            let _ = writeln!(self.steps, "  proved\n");
        }
        Ok(())
    }

    /// Run tactics on the goals; the goals left.
    fn run(&mut self, tactics: &[(usize, Tac)], mut goals: Vec<Goal>) -> Result<Vec<Goal>, String> {
        for (line, t) in tactics {
            // The tactic first, then what it worked out (omega's cases),
            // then the goals it leaves; a tactic that fails still shows.
            let shown = !matches!(t, Tac::Trace | Tac::Bullet(_));
            if shown {
                let _ = writeln!(self.steps, "  line {line}: {}", tac_name(t));
            }
            goals = self.tactic(*line, t, goals)?;
            if shown {
                let state = if goals.is_empty() {
                    "no goals".to_string()
                } else {
                    render_goals(&goals)
                };
                let _ = writeln!(self.steps, "{}\n", indent(&state));
            }
        }
        Ok(goals)
    }

    fn tactic(&mut self, line: usize, t: &Tac, mut goals: Vec<Goal>) -> Result<Vec<Goal>, String> {
        if let Tac::Trace = t {
            let _ = writeln!(self.out, "{}", render_goals(&goals));
            return Ok(goals);
        }
        if goals.is_empty() {
            return Err(format!(
                "line {line}: there are no goals left for `{}`",
                tac_name(t)
            ));
        }
        if let Tac::AllGoals(each) = t {
            let mut out = Vec::new();
            for g in goals {
                out.extend(self.tactic(line, each, vec![g])?);
            }
            return Ok(out);
        }
        if let Tac::All(first, then) = t {
            let g = goals.remove(0);
            let made = self.tactic(line, first, vec![g])?;
            let mut out = Vec::new();
            for g in made {
                out.extend(self.tactic(line, then, vec![g])?);
            }
            out.extend(goals);
            return Ok(out);
        }
        if let Tac::Bullet(inner) = t {
            let g = goals.remove(0);
            let left = self.run(inner, vec![g])?;
            if !left.is_empty() {
                return Err(format!(
                    "line {line}: this `·` leaves goals unproved:\n{}",
                    render_goals(&left)
                ));
            }
            return Ok(goals);
        }
        let g = goals.remove(0);
        let mut made = self.one(line, t, g)?;
        made.extend(goals);
        Ok(made)
    }

    /// One tactic on the main goal; the goals it leaves.
    fn one(&mut self, line: usize, t: &Tac, mut g: Goal) -> Result<Vec<Goal>, String> {
        match t {
            Tac::FunInduction(f, args) => self.fun_induction(line, f, args, g),
            Tac::Intro(names) => {
                for n in names {
                    g.target = match g.target {
                        E::Forall(mut vs, body) if !vs.is_empty() => {
                            let v = vs.remove(0);
                            let body = subst(&body, &BTreeMap::from([(v, E::Var(n.clone()))]));
                            g.ctx.push(Entry {
                                name: Some(n.clone()),
                                ty: Ty::Int,
                            });
                            if vs.is_empty() {
                                body
                            } else {
                                E::Forall(vs, b(body))
                            }
                        }
                        E::Imp(a, c) => {
                            g.ctx.push(Entry {
                                name: Some(n.clone()),
                                ty: Ty::Prop(*a),
                            });
                            *c
                        }
                        other => {
                            return Err(format!(
                                "line {line}: `intro {n}` needs a goal that starts with ∀ or →; the goal is {}",
                                text(&other)
                            ));
                        }
                    };
                }
                Ok(vec![g])
            }
            Tac::Unfold(fs) => {
                for f in fs {
                    let def = self
                        .defs
                        .get(f)
                        .ok_or(format!(
                            "line {line}: there's no definition `{f}` to unfold"
                        ))?
                        .clone();
                    if def.body == E::Var("let".into()) {
                        return Err(format!(
                            "line {line}: `{f}` uses `let`, which this checker doesn't unfold yet"
                        ));
                    }
                    let before = g.target.clone();
                    g.target = unfold(&g.target, f, &def);
                    if g.target == before {
                        return Err(format!("line {line}: the goal doesn't mention `{f}`"));
                    }
                }
                Ok(vec![g])
            }
            Tac::UnfoldAt(fs, h) => {
                let Some(at) = g
                    .ctx
                    .iter()
                    .rposition(|e| e.name.as_deref() == Some(h.as_str()))
                else {
                    return Err(format!("line {line}: there's no hypothesis `{h}`"));
                };
                let Ty::Prop(mut p) = g.ctx[at].ty.clone() else {
                    return Err(format!("line {line}: `{h}` is a number, not a hypothesis"));
                };
                for f in fs {
                    let def = self
                        .defs
                        .get(f)
                        .ok_or(format!(
                            "line {line}: there's no definition `{f}` to unfold"
                        ))?
                        .clone();
                    if def.body == E::Var("let".into()) {
                        return Err(format!(
                            "line {line}: `{f}` uses `let`, which this checker doesn't unfold yet"
                        ));
                    }
                    let before = p.clone();
                    p = unfold(&p, f, &def);
                    if p == before {
                        return Err(format!("line {line}: `{h}` doesn't mention `{f}`"));
                    }
                }
                g.ctx[at].ty = Ty::Prop(p);
                Ok(vec![g])
            }
            Tac::Split => {
                let ite = first_ite(&g.target).cloned().ok_or(format!(
                    "line {line}: `split` needs an `if` in the goal; there isn't one"
                ))?;
                let E::Ite(c, _, _) = &ite else {
                    unreachable!()
                };
                let mut yes = g.clone();
                yes.tag = join_tag(&g.tag, "isTrue");
                yes.ctx.push(Entry {
                    name: None,
                    ty: Ty::Prop((**c).clone()),
                });
                yes.target = resolve_ites(&g.target, &yes.ctx);
                let mut no = g.clone();
                no.tag = join_tag(&g.tag, "isFalse");
                no.ctx.push(Entry {
                    name: None,
                    ty: Ty::Prop(E::Not(c.clone())),
                });
                no.target = resolve_ites(&g.target, &no.ctx);
                Ok(vec![yes, no])
            }
            Tac::Constructor => match &g.target {
                E::And(x, y) => {
                    let mut l = g.clone();
                    l.tag = join_tag(&g.tag, "left");
                    l.target = (**x).clone();
                    let mut r = g.clone();
                    r.tag = join_tag(&g.tag, "right");
                    r.target = (**y).clone();
                    Ok(vec![l, r])
                }
                other => Err(format!(
                    "line {line}: `constructor` splits a goal of the form A ∧ B; the goal is {}",
                    text(other)
                )),
            },
            Tac::Exact(h) => match g.hyp(h) {
                Some(p) if *p == g.target => Ok(Vec::new()),
                Some(p) => Err(format!(
                    "line {line}: `{h}` says {}, but the goal is {}",
                    text(p),
                    text(&g.target)
                )),
                None => Err(format!("line {line}: there's no hypothesis named `{h}`")),
            },
            Tac::ExactTheorem(name, args) => {
                let says = self.theorem_at(line, name, args, &g, true)?;
                if says == g.target {
                    Ok(Vec::new())
                } else {
                    Err(format!(
                        "line {line}: with these values `{name}` says {}, but the goal is {}",
                        text(&says),
                        text(&g.target)
                    ))
                }
            }
            Tac::Rfl => match &g.target {
                E::Cmp(Cmp::Eq, x, y)
                    if x != y && (self.mentions_recursive(x) || self.mentions_recursive(y)) =>
                {
                    Err(format!(
                        "line {line}: `rfl` can't compute {}: Lean doesn't run a definition \
                         that calls itself inside a proof (`#eval` shows its value)",
                        text(&g.target)
                    ))
                }
                E::Cmp(Cmp::Eq, x, y)
                    if x == y
                        || matches!(
                            (self.eval(x, line), self.eval(y, line)),
                            (Ok(a), Ok(c)) if a == c
                        ) =>
                {
                    Ok(Vec::new())
                }
                other => Err(format!(
                    "line {line}: `rfl` proves a goal whose two sides are the same; {} isn't",
                    text(other)
                )),
            },
            Tac::Omega => {
                let report = omega(&g);
                let _ = writeln!(self.steps, "{}", indent(&report.explanation));
                if report.proved {
                    Ok(Vec::new())
                } else {
                    Err(format!(
                        "line {line}: omega could not prove the goal: {}",
                        report.short
                    ))
                }
            }
            Tac::RenameI(names) => {
                // The unnamed things, in the goal's order: the last ones
                // get the names.
                let unnamed: Vec<usize> = (0..g.ctx.len())
                    .filter(|&i| g.ctx[i].name.as_deref().is_none_or(|n| n.ends_with('✝')))
                    .collect();
                if names.len() > unnamed.len() {
                    return Err(format!(
                        "line {line}: `rename_i` has {} names, and the goal has {} unnamed \
                         things (the ones shown with ✝)",
                        names.len(),
                        unnamed.len()
                    ));
                }
                let at = &unnamed[unnamed.len() - names.len()..];
                let mut renamed: BTreeMap<String, E> = BTreeMap::new();
                for (&i, new) in at.iter().zip(names) {
                    if g.ctx[i].ty == Ty::Int {
                        let taken = g.ctx.iter().enumerate().any(|(j, e)| {
                            j != i && e.ty == Ty::Int && e.name.as_deref() == Some(new.as_str())
                        });
                        if taken {
                            return Err(format!(
                                "line {line}: there is already a number named `{new}` here; \
                                 give `rename_i` another name"
                            ));
                        }
                        if let Some(old) = &g.ctx[i].name {
                            renamed.insert(old.clone(), E::Var(new.clone()));
                        }
                    }
                    g.ctx[i].name = Some(new.clone());
                }
                for e in &mut g.ctx {
                    if let Ty::Prop(p) = &e.ty {
                        e.ty = Ty::Prop(subst(p, &renamed));
                    }
                }
                g.target = subst(&g.target, &renamed);
                Ok(vec![g])
            }
            Tac::Have(name, theorem, args) => {
                let says = self.theorem_at(line, theorem, args, &g, false)?;
                g.ctx.push(Entry {
                    name: Some(name.clone()),
                    ty: Ty::Prop(says),
                });
                Ok(vec![g])
            }
            Tac::Trace | Tac::Bullet(_) | Tac::All(..) | Tac::AllGoals(_) => {
                unreachable!("handled by the caller")
            }
        }
    }

    /// The value of a closed term, as `#eval` prints it.
    /// Whether `e` calls a recursive definition anywhere.
    fn mentions_recursive(&self, e: &E) -> bool {
        let mut found = false;
        let mut stack = vec![e];
        while let Some(x) = stack.pop() {
            match x {
                E::App(f, args) => {
                    if self.defs.get(f).is_some_and(|d| d.recursive) {
                        found = true;
                    }
                    stack.extend(args);
                }
                E::Num(_) | E::Var(_) | E::True | E::False => {}
                E::Neg(a) | E::Not(a) | E::Forall(_, a) => stack.push(a),
                E::Arith(_, a, c)
                | E::Cmp(_, a, c)
                | E::And(a, c)
                | E::Or(a, c)
                | E::Imp(a, c)
                | E::Iff(a, c) => {
                    stack.push(a);
                    stack.push(c);
                }
                E::Ite(a, c, d) => {
                    stack.push(a);
                    stack.push(c);
                    stack.push(d);
                }
            }
        }
        found
    }

    fn eval(&self, e: &E, line: usize) -> Result<i128, String> {
        let ev = |x: &E| self.eval(x, line);
        let over = || format!("line {line}: a number too big for this checker");
        match e {
            E::Num(n) => Ok(*n),
            E::Neg(x) => ev(x)?.checked_neg().ok_or_else(over),
            E::Arith(o, x, y) => {
                let (a, c) = (ev(x)?, ev(y)?);
                match o {
                    '+' => a.checked_add(c),
                    '-' => a.checked_sub(c),
                    // Lean's Int `/` and `%` are Euclidean, and total:
                    // a / 0 = 0, a % 0 = a.
                    '/' if c == 0 => Some(0),
                    '%' if c == 0 => Some(a),
                    '/' => a.checked_div_euclid(c),
                    '%' => a.checked_rem_euclid(c),
                    _ => a.checked_mul(c),
                }
                .ok_or_else(over)
            }
            E::App(f, args) if f == "Int.toNat" && args.len() == 1 => Ok(ev(&args[0])?.max(0)),
            E::App(f, args) if f == "Int.fdiv" || f == "Int.fmod" => {
                let (a, c) = (ev(&args[0])?, ev(&args[1])?);
                if c == 0 {
                    // Lean's division is total: fdiv a 0 = 0, fmod a 0 = a.
                    return Ok(if f == "Int.fdiv" { 0 } else { a });
                }
                let q = a.div_euclid(c) - if c < 0 && a.rem_euclid(c) != 0 { 1 } else { 0 };
                Ok(if f == "Int.fdiv" { q } else { a - q * c })
            }
            E::App(f, args) => {
                let def = self
                    .defs
                    .get(f)
                    .ok_or(format!("line {line}: there's no definition `{f}`"))?;
                if def.body == E::Var("let".into()) {
                    return Err(format!(
                        "line {line}: `{f}` uses `let`, which this checker doesn't run yet"
                    ));
                }
                let mut map = BTreeMap::new();
                for (p, a) in def.params.iter().zip(args) {
                    map.insert(p.clone(), E::Num(ev(a)?));
                }
                if self.depth.get() >= MAX_EVAL_DEPTH {
                    return Err(format!(
                        "line {line}: `{f}` calls itself more than {MAX_EVAL_DEPTH} levels deep, too deep for this checker"
                    ));
                }
                self.depth.set(self.depth.get() + 1);
                let v = ev(&subst(&def.body, &map));
                self.depth.set(self.depth.get() - 1);
                v
            }
            E::Ite(c, x, y) => {
                if self.truth(c, line)? {
                    ev(x)
                } else {
                    ev(y)
                }
            }
            _ => Err(format!(
                "line {line}: {} isn't a whole number this checker can compute",
                text(e)
            )),
        }
    }

    fn truth(&self, p: &E, line: usize) -> Result<bool, String> {
        match p {
            E::True => Ok(true),
            E::False => Ok(false),
            E::Not(x) => Ok(!self.truth(x, line)?),
            E::And(x, y) => Ok(self.truth(x, line)? && self.truth(y, line)?),
            E::Or(x, y) => Ok(self.truth(x, line)? || self.truth(y, line)?),
            E::Imp(x, y) => Ok(!self.truth(x, line)? || self.truth(y, line)?),
            E::Iff(x, y) => Ok(self.truth(x, line)? == self.truth(y, line)?),
            E::Cmp(o, x, y) => {
                let (a, c) = (self.eval(x, line)?, self.eval(y, line)?);
                Ok(match o {
                    Cmp::Lt => a < c,
                    Cmp::Le => a <= c,
                    Cmp::Gt => a > c,
                    Cmp::Ge => a >= c,
                    Cmp::Eq => a == c,
                    Cmp::Ne => a != c,
                })
            }
            _ => Err(format!(
                "line {line}: {} isn't a condition this checker can decide",
                text(p)
            )),
        }
    }
}

fn unfold(e: &E, f: &str, def: &Def) -> E {
    match e {
        // One level: the body put in is not unfolded again, so a recursive
        // definition shows its own call, as Lean's `unfold` does (measured).
        E::App(g, args) if g == f => {
            let args: Vec<E> = args.iter().map(|a| unfold(a, f, def)).collect();
            let map: BTreeMap<String, E> = def.params.iter().cloned().zip(args).collect();
            subst(&def.body, &map)
        }
        E::App(g, args) => E::App(g.clone(), args.iter().map(|a| unfold(a, f, def)).collect()),
        E::Num(_) | E::Var(_) | E::True | E::False => e.clone(),
        E::Neg(x) => E::Neg(b(unfold(x, f, def))),
        E::Not(x) => E::Not(b(unfold(x, f, def))),
        E::Arith(o, x, y) => E::Arith(*o, b(unfold(x, f, def)), b(unfold(y, f, def))),
        E::Cmp(o, x, y) => E::Cmp(*o, b(unfold(x, f, def)), b(unfold(y, f, def))),
        E::And(x, y) => E::And(b(unfold(x, f, def)), b(unfold(y, f, def))),
        E::Or(x, y) => E::Or(b(unfold(x, f, def)), b(unfold(y, f, def))),
        E::Imp(x, y) => E::Imp(b(unfold(x, f, def)), b(unfold(y, f, def))),
        E::Iff(x, y) => E::Iff(b(unfold(x, f, def)), b(unfold(y, f, def))),
        E::Ite(c, x, y) => E::Ite(
            b(unfold(c, f, def)),
            b(unfold(x, f, def)),
            b(unfold(y, f, def)),
        ),
        E::Forall(vs, body) => E::Forall(vs.clone(), b(unfold(body, f, def))),
    }
}

/// Each call of `f` in `e`, with the `if` conditions on the way to it (a
/// then-branch adds the condition, an else-branch its negation): the
/// hypotheses Lean gives each termination goal, outermost first.
fn recursive_calls(e: &E, f: &str, conds: &mut Vec<E>, out: &mut Vec<(Vec<E>, Vec<E>)>) {
    match e {
        E::Ite(c, x, y) => {
            recursive_calls(c, f, conds, out);
            conds.push((**c).clone());
            recursive_calls(x, f, conds, out);
            conds.pop();
            conds.push(E::Not(c.clone()));
            recursive_calls(y, f, conds, out);
            conds.pop();
        }
        E::App(g, args) => {
            if g == f {
                out.push((args.clone(), conds.clone()));
            }
            for a in args {
                recursive_calls(a, f, conds, out);
            }
        }
        E::Num(_) | E::Var(_) | E::True | E::False => {}
        E::Neg(x) | E::Not(x) | E::Forall(_, x) => recursive_calls(x, f, conds, out),
        E::Arith(_, x, y)
        | E::Cmp(_, x, y)
        | E::And(x, y)
        | E::Or(x, y)
        | E::Imp(x, y)
        | E::Iff(x, y) => {
            recursive_calls(x, f, conds, out);
            recursive_calls(y, f, conds, out);
        }
    }
}

/// The branches of a function body: the leaves of its `if` tree, each with
/// the conditions on the way (a then-branch adds the condition, an
/// else-branch its negation), in source order. `fun_induction` makes one
/// case of each (measured).
fn branches(e: &E, conds: &mut Vec<E>, out: &mut Vec<(Vec<E>, E)>) {
    if let E::Ite(c, x, y) = e {
        conds.push((**c).clone());
        branches(x, conds, out);
        conds.pop();
        conds.push(E::Not(c.clone()));
        branches(y, conds, out);
        conds.pop();
    } else {
        out.push((conds.clone(), e.clone()));
    }
}

fn mentions_any(e: &E, vars: &[String]) -> bool {
    vars.iter().any(|v| count_var(e, v) > 0)
}

impl Checker {
    /// `fun_induction f x y` (measured in Lean 4.36.0): one case per branch
    /// of `f`, `case1`, `case2`, ... Each lists the theorem's hypotheses
    /// that don't mention the variables `f`'s calls change; those
    /// variables, renamed (`x✝` when there is one, else `a✝ b✝` after
    /// `f`'s parameters); the branch's conditions; one hypothesis per
    /// recursive call, numbered from the last (`ih2✝` then `ih1✝`), whose
    /// premises are the hypotheses that mention the variables; then those
    /// hypotheses. The goal has `f`'s call replaced by the branch's value.
    fn fun_induction(
        &mut self,
        line: usize,
        f: &str,
        args: &[String],
        g: Goal,
    ) -> Result<Vec<Goal>, String> {
        let def = self
            .defs
            .get(f)
            .cloned()
            .ok_or(format!("line {line}: there's no definition `{f}`"))?;
        if !def.recursive {
            return Err(format!(
                "line {line}: `{f}` doesn't call itself; `unfold {f}` opens it"
            ));
        }
        if args.len() != def.params.len() {
            return Err(format!(
                "line {line}: `{f}` takes {} values; give one variable for each",
                def.params.len()
            ));
        }
        for a in args {
            let is_int_var = g
                .ctx
                .iter()
                .any(|e| e.name.as_deref() == Some(a.as_str()) && e.ty == Ty::Int);
            if !is_int_var {
                return Err(format!(
                    "line {line}: `fun_induction` needs the theorem's own variables; `{a}` isn't one"
                ));
            }
        }
        let mut calls = Vec::new();
        recursive_calls(&def.body, f, &mut Vec::new(), &mut calls);
        let fixed: Vec<bool> = (0..def.params.len())
            .map(|i| {
                calls
                    .iter()
                    .all(|(cargs, _)| cargs.get(i) == Some(&E::Var(def.params[i].clone())))
            })
            .collect();
        let varying: Vec<usize> = (0..args.len()).filter(|&i| !fixed[i]).collect();
        let vary_vars: Vec<String> = varying.iter().map(|&i| args[i].clone()).collect();
        let new_names: Vec<String> = if varying.len() == 1 {
            vec!["x✝".to_string()]
        } else {
            varying
                .iter()
                .map(|&i| format!("{}✝", def.params[i]))
                .collect()
        };
        // The theorem's context, split: what stays on top, and the
        // hypotheses about the changing variables, which move to the end.
        let mut kept: Vec<Entry> = Vec::new();
        let mut dependent: Vec<(String, E)> = Vec::new();
        for e in &g.ctx {
            match (&e.name, &e.ty) {
                (Some(n), Ty::Int) if vary_vars.contains(n) => {}
                (name, Ty::Prop(p)) if mentions_any(p, &vary_vars) => {
                    dependent.push((name.clone().unwrap_or_else(|| "h✝".into()), p.clone()));
                }
                _ => kept.push(e.clone()),
            }
        }
        let rename: BTreeMap<String, E> = vary_vars
            .iter()
            .cloned()
            .zip(new_names.iter().map(|n| E::Var(n.clone())))
            .collect();
        // f's parameters as the case sees them.
        let as_case: BTreeMap<String, E> = def
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let v = if fixed[i] {
                    E::Var(args[i].clone())
                } else {
                    rename[&args[i]].clone()
                };
                (p.clone(), v)
            })
            .collect();
        let call_here = E::App(
            f.to_string(),
            def.params.iter().map(|p| as_case[p].clone()).collect(),
        );
        let target = subst(&g.target, &rename);
        let mut leaves = Vec::new();
        branches(&def.body, &mut Vec::new(), &mut leaves);
        let mut out = Vec::new();
        for (k, (conds, leaf)) in leaves.iter().enumerate() {
            let mut ctx = kept.clone();
            ctx.extend(new_names.iter().map(|n| Entry {
                name: Some(n.clone()),
                ty: Ty::Int,
            }));
            ctx.extend(conds.iter().map(|c| Entry {
                name: None,
                ty: Ty::Prop(subst(c, &as_case)),
            }));
            let mut leaf_calls = Vec::new();
            recursive_calls(leaf, f, &mut Vec::new(), &mut leaf_calls);
            let m = leaf_calls.len();
            for (j, (cargs, _)) in leaf_calls.iter().enumerate() {
                // The claim at this call's arguments.
                let at_call: BTreeMap<String, E> = varying
                    .iter()
                    .map(|&i| (args[i].clone(), subst(&cargs[i], &as_case)))
                    .collect();
                let mut ih = subst(&g.target, &at_call);
                for (_, h) in dependent.iter().rev() {
                    ih = E::Imp(b(subst(h, &at_call)), b(ih));
                }
                ctx.push(Entry {
                    name: Some(format!("ih{}✝", m - j)),
                    ty: Ty::Prop(ih),
                });
            }
            ctx.extend(dependent.iter().map(|(n, h)| Entry {
                name: Some(n.clone()),
                ty: Ty::Prop(subst(h, &rename)),
            }));
            out.push(Goal {
                tag: join_tag(&g.tag, &format!("case{}", k + 1)),
                ctx,
                target: replace(&target, &call_here, &subst(leaf, &as_case)),
            });
        }
        Ok(out)
    }
}

impl Checker {
    /// What the theorem `name`, proved above, says at `args`: a value for
    /// each of its variables and a proof of each of its hypotheses, in its
    /// own order. `for_goal`: a `_` for a variable is read off the goal.
    fn theorem_at(
        &mut self,
        line: usize,
        name: &str,
        args: &[String],
        g: &Goal,
        for_goal: bool,
    ) -> Result<E, String> {
        let Some((takes, says)) = self.theorems.get(name).cloned() else {
            return Err(format!(
                "line {line}: there's no theorem named `{name}` proved above this line"
            ));
        };
        let order = || {
            takes
                .iter()
                .filter_map(|e| e.name.as_deref())
                .collect::<Vec<_>>()
                .join(" ")
        };
        if args.len() != takes.len() {
            return Err(format!(
                "line {line}: `{name}` takes {} things after it, in this order: {}",
                takes.len(),
                order()
            ));
        }
        // Each variable's value goes into what follows it.
        let mut values: BTreeMap<String, E> = BTreeMap::new();
        // `_` for a variable: its value is read off the goal, which
        // is what the theorem says at the values wanted.
        let blanks: Vec<&str> = takes
            .iter()
            .zip(args)
            .filter(|(entry, arg)| entry.ty == Ty::Int && arg.as_str() == "_")
            .filter_map(|(entry, _)| entry.name.as_deref())
            .collect();
        if !blanks.is_empty() && !for_goal {
            return Err(format!(
                "line {line}: write each value out for `{name}` here: `_` is read \
                     off a goal, and `have` has none to read"
            ));
        }
        if !blanks.is_empty() {
            // Every variable is matched, so one written out doesn't
            // get in the way; only the `_` ones are taken from here.
            let all: Vec<&str> = takes
                .iter()
                .filter(|entry| entry.ty == Ty::Int)
                .filter_map(|entry| entry.name.as_deref())
                .collect();
            let mut found = BTreeMap::new();
            if !match_blanks(&says, &g.target, &all, &mut found) {
                return Err(format!(
                    "line {line}: `{name}` says {}, and no values for its `_` make \
                         that the goal, {}",
                    text(&says),
                    text(&g.target)
                ));
            }
            if let Some(missing) = blanks.iter().find(|v| !found.contains_key(**v)) {
                return Err(format!(
                    "line {line}: the goal doesn't show what `{missing}` is in \
                         `{name}`; write its value instead of `_`"
                ));
            }
            found.retain(|v, _| blanks.contains(&v.as_str()));
            values = found;
        }
        for (entry, arg) in takes.iter().zip(args) {
            let binder = entry.name.as_deref().unwrap_or("_");
            match &entry.ty {
                Ty::Int if arg == "_" => {}
                Ty::Int => {
                    let toks = lex(arg, line)?;
                    let mut p = Parser {
                        toks: &toks,
                        i: 0,
                        line,
                    };
                    let value = p.atom().map_err(|_| {
                        format!(
                            "line {line}: `{name}` takes a whole number for `{binder}`, \
                                 and `{arg}` isn't one (its order: {})",
                            order()
                        )
                    })?;
                    if p.peek().is_some() {
                        return Err(format!(
                            "line {line}: put brackets round `{arg}` to give it to `{name}`"
                        ));
                    }
                    values.insert(binder.to_string(), value);
                }
                Ty::Prop(needs) => {
                    let needs = subst(needs, &values);
                    if arg == "(by omega)" {
                        let report = omega(&Goal {
                            tag: String::new(),
                            ctx: g.ctx.clone(),
                            target: needs.clone(),
                        });
                        let _ = writeln!(
                            self.steps,
                            "    `{name}` needs {}:\n{}",
                            text(&needs),
                            indent(&report.explanation)
                        );
                        if !report.proved {
                            return Err(format!(
                                "line {line}: `{name}` needs {}, and omega could not \
                                     prove it here: {}",
                                text(&needs),
                                report.short
                            ));
                        }
                    } else {
                        match g.hyp(arg) {
                            Some(h) if *h == needs => {}
                            Some(h) => {
                                return Err(format!(
                                    "line {line}: `{name}` needs {} for `{binder}`, \
                                         but `{arg}` says {}",
                                    text(&needs),
                                    text(h)
                                ));
                            }
                            None => {
                                return Err(format!(
                                    "line {line}: `{name}` needs {} for `{binder}`: give \
                                         a hypothesis that says so, or `(by omega)`",
                                    text(&needs)
                                ));
                            }
                        }
                    }
                }
            }
        }
        Ok(subst(&says, &values))
    }
}

/// The body of a definition just registered.
fn body_of(defs: &BTreeMap<String, Def>, name: &str) -> E {
    defs.get(name).map(|d| d.body.clone()).unwrap_or(E::True)
}

/// How many times `v` appears in `e`.
fn count_var(e: &E, v: &str) -> usize {
    match e {
        E::Var(x) => usize::from(x == v),
        E::Num(_) | E::True | E::False => 0,
        E::App(_, args) => args.iter().map(|a| count_var(a, v)).sum(),
        E::Neg(x) | E::Not(x) | E::Forall(_, x) => count_var(x, v),
        E::Arith(_, x, y)
        | E::Cmp(_, x, y)
        | E::And(x, y)
        | E::Or(x, y)
        | E::Imp(x, y)
        | E::Iff(x, y) => count_var(x, v) + count_var(y, v),
        E::Ite(c, x, y) => count_var(c, v) + count_var(x, v) + count_var(y, v),
    }
}

/// `x.toNat` as `if x ≥ 0 then x else 0`, which it is: `omega` then splits
/// it into its two cases like any `if`.
fn lower_to_nat(e: &E) -> E {
    match e {
        E::App(f, args) if f == "Int.toNat" && args.len() == 1 => {
            let x = lower_to_nat(&args[0]);
            E::Ite(
                b(E::Cmp(Cmp::Ge, b(x.clone()), b(E::Num(0)))),
                b(x),
                b(E::Num(0)),
            )
        }
        E::App(f, args) => E::App(f.clone(), args.iter().map(lower_to_nat).collect()),
        E::Num(_) | E::Var(_) | E::True | E::False => e.clone(),
        E::Neg(x) => E::Neg(b(lower_to_nat(x))),
        E::Not(x) => E::Not(b(lower_to_nat(x))),
        E::Forall(v, x) => E::Forall(v.clone(), b(lower_to_nat(x))),
        E::Arith(o, x, y) => E::Arith(*o, b(lower_to_nat(x)), b(lower_to_nat(y))),
        E::Cmp(o, x, y) => E::Cmp(*o, b(lower_to_nat(x)), b(lower_to_nat(y))),
        E::And(x, y) => E::And(b(lower_to_nat(x)), b(lower_to_nat(y))),
        E::Or(x, y) => E::Or(b(lower_to_nat(x)), b(lower_to_nat(y))),
        E::Imp(x, y) => E::Imp(b(lower_to_nat(x)), b(lower_to_nat(y))),
        E::Iff(x, y) => E::Iff(b(lower_to_nat(x)), b(lower_to_nat(y))),
        E::Ite(c, x, y) => E::Ite(b(lower_to_nat(c)), b(lower_to_nat(x)), b(lower_to_nat(y))),
    }
}

/// What `split` does after splitting, as measured in Lean 4.36.0: every
/// `if` in the goal whose condition is written exactly as a hypothesis is
/// replaced by its branch: `c` gives the then-branch, `¬c` (or `x ≠ y` for
/// `x = y`) the else-branch. The match is by the text (`0 = b` doesn't
/// decide `if b = 0`), and the earliest hypothesis in the context wins.
fn resolve_ites(target: &E, ctx: &[Entry]) -> E {
    let decides = |c: &E| -> Option<bool> {
        ctx.iter().find_map(|e| match &e.ty {
            Ty::Prop(p) if p == c => Some(true),
            Ty::Prop(E::Not(p)) if **p == *c => Some(false),
            Ty::Prop(E::Cmp(Cmp::Ne, a, b)) if *c == E::Cmp(Cmp::Eq, a.clone(), b.clone()) => {
                Some(false)
            }
            _ => None,
        })
    };
    fn find(e: &E, decides: &dyn Fn(&E) -> Option<bool>) -> Option<(E, E)> {
        if let E::Ite(c, x, y) = e
            && let Some(v) = decides(c)
        {
            return Some((e.clone(), if v { (**x).clone() } else { (**y).clone() }));
        }
        match e {
            E::Num(_) | E::Var(_) | E::True | E::False => None,
            E::App(_, args) => args.iter().find_map(|a| find(a, decides)),
            E::Neg(x) | E::Not(x) | E::Forall(_, x) => find(x, decides),
            E::Arith(_, x, y)
            | E::Cmp(_, x, y)
            | E::And(x, y)
            | E::Or(x, y)
            | E::Imp(x, y)
            | E::Iff(x, y) => find(x, decides).or_else(|| find(y, decides)),
            E::Ite(c, x, y) => find(c, decides)
                .or_else(|| find(x, decides))
                .or_else(|| find(y, decides)),
        }
    }
    let mut t = target.clone();
    while let Some((ite, branch)) = find(&t, &decides) {
        t = replace(&t, &ite, &branch);
    }
    t
}

fn tac_name(t: &Tac) -> String {
    match t {
        Tac::Intro(n) => format!("intro {}", n.join(" ")),
        Tac::Unfold(n) => format!("unfold {}", n.join(" ")),
        Tac::UnfoldAt(n, h) => format!("unfold {} at {h}", n.join(" ")),
        Tac::Split => "split".into(),
        Tac::Constructor => "constructor".into(),
        Tac::Exact(h) => format!("exact {h}"),
        Tac::ExactTheorem(name, args) => format!("exact {name} {}", args.join(" ")),
        Tac::Rfl => "rfl".into(),
        Tac::Omega => "omega".into(),
        Tac::Trace => "trace_state".into(),
        Tac::Bullet(_) => "·".into(),
        Tac::All(a, c) => format!("{} <;> {}", tac_name(a), tac_name(c)),
        Tac::AllGoals(t) => format!("all_goals {}", tac_name(t)),
        Tac::FunInduction(f, args) => format!("fun_induction {f} {}", args.join(" ")),
        Tac::RenameI(names) => format!("rename_i {}", names.join(" ")),
        Tac::Have(name, theorem, args) => {
            format!("have {name} := {theorem} {}", args.join(" "))
        }
    }
}

fn indent(s: &str) -> String {
    s.lines()
        .map(|l| format!("    {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Tactic lines (line, indent, text) into tactics. A `·` takes the lines
/// indented past it.
/// Tactic lines as (line number, indent, text).
type TacticLines = Vec<(usize, usize, String)>;

fn parse_block(lines: &[(usize, usize, String)]) -> Result<Vec<(usize, Tac)>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (n, ind, t) = &lines[i];
        if let Some(rest) = t.strip_prefix('·').or_else(|| t.strip_prefix(". ")) {
            let mut inner = vec![(*n, ind + 2, rest.trim().to_string())];
            let mut j = i + 1;
            while j < lines.len() && lines[j].1 > *ind && lines[j].1 != usize::MAX / 2 {
                inner.push(lines[j].clone());
                j += 1;
            }
            out.push((*n, Tac::Bullet(parse_block(&inner)?)));
            i = j;
            continue;
        }
        out.push((*n, parse_tactic(t, *n)?));
        i += 1;
    }
    Ok(out)
}

fn parse_tactic(t: &str, line: usize) -> Result<Tac, String> {
    if let Some((a, c)) = t.split_once("<;>") {
        return Ok(Tac::All(
            b_tac(parse_tactic(a.trim(), line)?),
            b_tac(parse_tactic(c.trim(), line)?),
        ));
    }
    if let Some(rest) = t.strip_prefix("all_goals ") {
        return Ok(Tac::AllGoals(b_tac(parse_tactic(rest.trim(), line)?)));
    }
    if let Some(rest) = t.strip_prefix("have ") {
        let wanted = || {
            format!("line {line}: write `have name := theorem values`, with a theorem proved above")
        };
        let (name, from) = rest.split_once(":=").ok_or_else(wanted)?;
        let name = name.trim();
        let mut parts = spaced_parts(from);
        if parts.is_empty() || name.is_empty() || name.contains(char::is_whitespace) {
            return Err(wanted());
        }
        let theorem = parts.remove(0);
        return Ok(Tac::Have(name.to_string(), theorem, parts));
    }
    let mut words = t.split_whitespace();
    let head = words.next().unwrap_or("");
    let args: Vec<String> = words.map(str::to_string).collect();
    let none = |tac: Tac| -> Result<Tac, String> {
        if args.is_empty() {
            Ok(tac)
        } else {
            Err(format!("line {line}: `{head}` takes nothing after it here"))
        }
    };
    match head {
        "fun_induction" if args.iter().any(|a| a == "with") => Err(format!(
            "line {line}: write `fun_induction f x` and prove the cases with `·`; \
             naming the cases with `with` isn't in the reduced set"
        )),
        "fun_induction" if args.len() >= 2 => {
            Ok(Tac::FunInduction(args[0].clone(), args[1..].to_vec()))
        }
        "fun_induction" => Err(format!(
            "line {line}: say which function and which variables, like `fun_induction digits n`"
        )),
        "intro" if !args.is_empty() => Ok(Tac::Intro(args)),
        "intro" => Err(format!(
            "line {line}: name what `intro` introduces, like `intro h`"
        )),
        "unfold" if args.len() >= 3 && args[args.len() - 2] == "at" => Ok(Tac::UnfoldAt(
            args[..args.len() - 2].to_vec(),
            args[args.len() - 1].clone(),
        )),
        "unfold" if args.iter().any(|a| a == "at") => Err(format!(
            "line {line}: write `unfold f at h`, with one hypothesis after `at`"
        )),
        "unfold" if !args.is_empty() => Ok(Tac::Unfold(args)),
        "unfold" => Err(format!(
            "line {line}: say which definition to unfold, like `unfold clamp`"
        )),
        "exact" if args.len() == 1 => Ok(Tac::Exact(args[0].clone())),
        "exact" if args.is_empty() => Err(format!(
            "line {line}: `exact` takes the name of a hypothesis, or a theorem and what it needs"
        )),
        "exact" => {
            // `exact name a (b + 1) h (by omega)`.
            let rest = t.trim_start().trim_start_matches("exact").trim();
            let mut parts = spaced_parts(rest);
            let name = parts.remove(0);
            Ok(Tac::ExactTheorem(name, parts))
        }
        "rename_i" if !args.is_empty() => Ok(Tac::RenameI(args)),
        "rename_i" => Err(format!(
            "line {line}: give `rename_i` the names, like `rename_i n h`"
        )),
        "split" => none(Tac::Split),
        "constructor" => none(Tac::Constructor),
        "rfl" => none(Tac::Rfl),
        "omega" => none(Tac::Omega),
        "trace_state" => none(Tac::Trace),
        other => Err(format!(
            "line {line}: `{other}` isn't in the reduced tactic set (intro, unfold, split, \
             constructor, exact, have, rename_i, rfl, omega, fun_induction, all_goals)"
        )),
    }
}

fn b_tac(t: Tac) -> Box<Tac> {
    Box::new(t)
}

/// `name a (b + 1) h (by omega)` as its parts: split at the spaces outside
/// brackets.
fn spaced_parts(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut depth = 0usize;
    let mut word = String::new();
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if c.is_whitespace() && depth == 0 {
            if !word.is_empty() {
                parts.push(std::mem::take(&mut word));
            }
        } else {
            word.push(c);
        }
    }
    if !word.is_empty() {
        parts.push(word);
    }
    parts
}

// ---------------------------------------------------------------------------
// omega
// ---------------------------------------------------------------------------

/// A linear form Σ c·atom + k over integer atoms.
#[derive(Debug, Clone, PartialEq)]
struct Lin {
    c: BTreeMap<usize, i128>,
    k: i128,
}

impl Lin {
    fn konst(k: i128) -> Lin {
        Lin {
            c: BTreeMap::new(),
            k,
        }
    }
    fn add(&self, o: &Lin, s: i128) -> Option<Lin> {
        let mut c = self.c.clone();
        for (a, v) in &o.c {
            let e = c.entry(*a).or_insert(0);
            *e = e.checked_add(v.checked_mul(s)?)?;
            if *e == 0 {
                c.remove(a);
            }
        }
        Some(Lin {
            c,
            k: self.k.checked_add(o.k.checked_mul(s)?)?,
        })
    }
    fn scale(&self, s: i128) -> Option<Lin> {
        Lin::konst(0).add(self, s)
    }
}

/// A constraint `lin ≤ 0` or `lin = 0`, with how it was obtained.
#[derive(Debug, Clone)]
struct Fact {
    lin: Lin,
    eq: bool,
    why: String,
}

struct Atoms {
    list: Vec<E>,
}

impl Atoms {
    fn id(&mut self, e: &E) -> usize {
        if let Some(i) = self.list.iter().position(|x| x == e) {
            return i;
        }
        self.list.push(e.clone());
        self.list.len() - 1
    }
    fn name(&self, i: usize) -> String {
        match &self.list[i] {
            E::Var(v) => v.clone(),
            e => format!("({})", text(e)),
        }
    }
}

fn linear(e: &E, atoms: &mut Atoms) -> Option<Lin> {
    Some(match e {
        E::Num(n) => Lin::konst(*n),
        E::Neg(x) => linear(x, atoms)?.scale(-1)?,
        E::Arith('+', x, y) => linear(x, atoms)?.add(&linear(y, atoms)?, 1)?,
        E::Arith('-', x, y) => linear(x, atoms)?.add(&linear(y, atoms)?, -1)?,
        E::Arith('*', x, y) => {
            let (l, r) = (linear(x, atoms)?, linear(y, atoms)?);
            if l.c.is_empty() {
                r.scale(l.k)?
            } else if r.c.is_empty() {
                l.scale(r.k)?
            } else {
                atom(e, atoms)
            }
        }
        // By a positive number, x / k is a new whole number q (its meaning
        // is added as facts in `omega`) and x % k is x - k·q; by 0, Lean
        // gives 0 and x. Any other divisor is opaque, as in Lean.
        E::Arith('/', _, k) if **k == E::Num(0) => Lin::konst(0),
        E::Arith('%', x, k) if **k == E::Num(0) => linear(x, atoms)?,
        E::Arith('%', x, k) if matches!(**k, E::Num(n) if n > 0) => {
            let E::Num(n) = **k else { unreachable!() };
            let q = atom(&E::Arith('/', x.clone(), k.clone()), atoms);
            linear(x, atoms)?.add(&q, -n)?
        }
        _ => atom(e, atoms),
    })
}

/// What `x / k` means, for each such atom with k > 0: 0 ≤ x - k·q ≤ k - 1,
/// as two facts. Atoms found while linearizing x are handled too.
fn division_facts(atoms: &mut Atoms, facts: &mut Vec<Fact>) -> Option<()> {
    let mut i = 0;
    while i < atoms.list.len() {
        if let E::Arith('/', x, k) = atoms.list[i].clone()
            && let E::Num(n) = *k
            && n > 0
        {
            let q = Lin {
                c: BTreeMap::from([(i, 1)]),
                k: 0,
            };
            let r = linear(&x, atoms)?.add(&q, -n)?;
            let q = text(&atoms.list[i]);
            let rest = format!("{} - {n} × ({q})", text(&x));
            facts.push(Fact {
                lin: r.scale(-1)?,
                eq: false,
                why: format!("0 ≤ {rest}   (what {q} means)"),
            });
            facts.push(Fact {
                lin: r.add(&Lin::konst(n - 1), -1)?,
                eq: false,
                why: format!("{rest} ≤ {}   (what {q} means)", n - 1),
            });
        }
        i += 1;
    }
    Some(())
}

fn atom(e: &E, atoms: &mut Atoms) -> Lin {
    Lin {
        c: BTreeMap::from([(atoms.id(e), 1)]),
        k: 0,
    }
}

/// A literal: a comparison, possibly negated.
#[derive(Debug, Clone)]
struct Lit {
    cmp: Cmp,
    x: E,
    y: E,
    why: String,
}

/// The proposition as a disjunction of conjunctions of literals (DNF), or
/// None if it isn't arithmetic.
fn dnf(p: &E, positive: bool, why: &str) -> Option<Vec<Vec<Lit>>> {
    let neg = |c: Cmp| match c {
        Cmp::Lt => Cmp::Ge,
        Cmp::Le => Cmp::Gt,
        Cmp::Gt => Cmp::Le,
        Cmp::Ge => Cmp::Lt,
        Cmp::Eq => Cmp::Ne,
        Cmp::Ne => Cmp::Eq,
    };
    let and = |a: Vec<Vec<Lit>>, c: Vec<Vec<Lit>>| -> Vec<Vec<Lit>> {
        let mut out = Vec::new();
        for x in &a {
            for y in &c {
                out.push(x.iter().chain(y).cloned().collect());
            }
        }
        out
    };
    Some(match (p, positive) {
        (E::True, true) | (E::False, false) => vec![vec![]],
        (E::True, false) | (E::False, true) => vec![],
        (E::Cmp(c, x, y), pos) => vec![vec![Lit {
            cmp: if pos { *c } else { neg(*c) },
            x: (**x).clone(),
            y: (**y).clone(),
            why: why.to_string(),
        }]],
        (E::Not(x), pos) => dnf(x, !pos, why)?,
        (E::And(x, y), true) | (E::Or(x, y), false) => {
            and(dnf(x, positive, why)?, dnf(y, positive, why)?)
        }
        (E::Or(x, y), true) | (E::And(x, y), false) => {
            let mut a = dnf(x, positive, why)?;
            a.extend(dnf(y, positive, why)?);
            a
        }
        (E::Imp(x, y), true) => {
            let mut a = dnf(x, false, why)?;
            a.extend(dnf(y, true, why)?);
            a
        }
        (E::Imp(x, y), false) => and(dnf(x, true, why)?, dnf(y, false, why)?),
        (E::Iff(x, y), pos) => {
            // (x ∧ y) ∨ (¬x ∧ ¬y), or its negation.
            let both = and(dnf(x, true, why)?, dnf(y, pos, why)?);
            let neither = and(dnf(x, false, why)?, dnf(y, !pos, why)?);
            both.into_iter().chain(neither).collect()
        }
        _ => return None,
    })
}

/// The cases of `p` (or of its opposite), with every `if` in it taken both
/// ways: `P[if c then a else b]` holds when `c ∧ P[a]` or `¬c ∧ P[b]`, and
/// fails when `c ∧ ¬P[a]` or `¬c ∧ ¬P[b]`, so each `if` doubles the cases
/// whichever is asked. Lean's omega reasons by cases on an `if` in a fact
/// or the goal (measured: it proves `clamp x lo hi ≤ hi` after one
/// `split`), rather than treating it as an opaque number. None if it isn't
/// arithmetic, or has more cases than this checker takes.
fn cases_of(p: &E, positive: bool, why: &str) -> Option<Vec<Vec<Lit>>> {
    let Some(ite) = first_ite(p).cloned() else {
        return dnf(p, positive, why);
    };
    let E::Ite(c, x, y) = &ite else {
        unreachable!("first_ite gives an `if`")
    };
    let mut out = Vec::new();
    for (holds, branch) in [(true, x), (false, y)] {
        let when = dnf(c, holds, why)?;
        let rest = cases_of(&replace(p, &ite, branch), positive, why)?;
        for w in &when {
            for r in &rest {
                out.push(w.iter().chain(r).cloned().collect());
            }
        }
        if out.len() > MAX_CASES {
            return None;
        }
    }
    Some(out)
}

struct OmegaReport {
    proved: bool,
    short: String,
    explanation: String,
}

const MAX_CASES: usize = 4096;
const MAX_FACTS: usize = 4000;

fn omega(g: &Goal) -> OmegaReport {
    // A goal ∀ x, P: omega introduces x itself.
    let mut target = g.target.clone();
    while let E::Forall(_, body) = target {
        target = *body;
    }
    let target = lower_to_nat(&target);
    let mut parts: Vec<Vec<Vec<Lit>>> = Vec::new();
    for e in &g.ctx {
        if let Ty::Prop(p) = &e.ty {
            let why = e.name.clone().unwrap_or_else(|| "h✝".to_string());
            if let Some(d) = cases_of(&lower_to_nat(p), true, &why) {
                parts.push(d);
            }
        }
    }
    let Some(goal) = cases_of(&target, false, "the goal's opposite") else {
        return OmegaReport {
            proved: false,
            short: "the goal isn't about whole numbers".into(),
            explanation: "omega: the goal isn't arithmetic".into(),
        };
    };
    parts.push(goal);
    let mut cases: Vec<Vec<Lit>> = vec![vec![]];
    for d in parts {
        let mut next = Vec::new();
        for c in &cases {
            for x in &d {
                next.push(c.iter().chain(x).cloned().collect::<Vec<_>>());
            }
        }
        cases = next;
        if cases.len() > MAX_CASES {
            return OmegaReport {
                proved: false,
                short: "too many cases for this checker".into(),
                explanation: "omega: too many cases".into(),
            };
        }
    }
    let mut explanation =
        String::from("omega: assume the goal is false and look for a contradiction.\n");
    let many = cases.len() > 1;
    let mut undecided: Option<String> = None;
    for (n, case) in cases.iter().enumerate() {
        let mut atoms = Atoms { list: Vec::new() };
        let mut facts = Vec::new();
        let mut ne = Vec::new();
        for l in case {
            let (Some(x), Some(y)) = (linear(&l.x, &mut atoms), linear(&l.y, &mut atoms)) else {
                return give_up("a number too big for this checker");
            };
            let Some(d) = x.add(&y, -1) else {
                return give_up("a number too big for this checker");
            };
            let lit = format!("{} {} {}", text(&l.x), l.cmp.sym(), text(&l.y));
            let why = format!("{lit}   (from {})", l.why);
            let le = |lin: Lin| Fact {
                lin,
                eq: false,
                why: why.clone(),
            };
            match l.cmp {
                Cmp::Le => facts.push(le(d)),
                Cmp::Lt => facts.push(le(d.add(&Lin::konst(1), 1).unwrap_or(d))),
                Cmp::Ge => facts.push(le(d.scale(-1).unwrap_or(d))),
                Cmp::Gt => facts.push(le(d
                    .scale(-1)
                    .and_then(|m| m.add(&Lin::konst(1), 1))
                    .unwrap_or(d))),
                Cmp::Eq => facts.push(Fact {
                    lin: d,
                    eq: true,
                    why,
                }),
                Cmp::Ne => ne.push((d, lit.clone(), l.why.clone(), text(&l.x), text(&l.y))),
            }
        }
        if division_facts(&mut atoms, &mut facts).is_none() {
            return give_up("a number too big for this checker");
        }
        // a ≠ b splits into a < b or a > b, each its own case.
        let mut variants: Vec<(Vec<String>, Vec<Fact>)> = vec![(Vec::new(), facts)];
        for (d, lit, from, x, y) in ne {
            let mut next = Vec::new();
            for (label, v) in &variants {
                let sides = [
                    (format!("{x} < {y}"), d.add(&Lin::konst(1), 1)),
                    (
                        format!("{x} > {y}"),
                        d.scale(-1).and_then(|m| m.add(&Lin::konst(1), 1)),
                    ),
                ];
                for (side, lin) in sides {
                    let Some(lin) = lin else {
                        return give_up("a number too big for this checker");
                    };
                    let mut w = v.clone();
                    w.push(Fact {
                        lin,
                        eq: false,
                        why: format!("{side}   (one way {lit} holds; from {from})"),
                    });
                    let mut l = label.clone();
                    l.push(side);
                    next.push((l, w));
                }
            }
            variants = next;
        }
        for (label, facts) in variants {
            match (many, label.is_empty()) {
                (true, true) => {
                    let _ = writeln!(explanation, "case {}:", n + 1);
                }
                (true, false) => {
                    let _ = writeln!(explanation, "case {}, with {}:", n + 1, label.join(" and "));
                }
                (false, false) => {
                    let _ = writeln!(explanation, "with {}:", label.join(" and "));
                }
                (false, true) => {}
            }
            // Only a real counterexample is reported as one: every literal
            // of this case must hold at its values, computed directly (so
            // x / k is the real quotient, not the solver's guess). Failing
            // that, look for one near 0.
            let found = match refute(facts, &atoms) {
                Refuted::Yes(steps) => {
                    explanation.push_str(&steps);
                    continue;
                }
                Refuted::No(val, steps) => {
                    explanation.push_str(&steps);
                    if case_holds(case, &atoms, &val) {
                        Ok(val)
                    } else {
                        search_example(case, &atoms).ok_or_else(|| {
                            "no contradiction found, but no whole-number example either".to_string()
                        })
                    }
                }
                Refuted::Unknown(why) => search_example(case, &atoms).ok_or(why),
            };
            let val = match found {
                Ok(val) => val,
                Err(why) => {
                    // Undecided; a later case may still have a real
                    // counterexample, which is the better answer.
                    let _ = writeln!(explanation, "  {why}");
                    undecided.get_or_insert(why);
                    continue;
                }
            };
            // The quotients x / k follow from the rest; not shown.
            let model: Vec<String> = (0..atoms.list.len())
                .filter(|i| !is_division(&atoms.list[*i]))
                .map(|i| format!("{} = {}", atoms.name(i), val.get(&i).copied().unwrap_or(0)))
                .collect();
            let short = format!("it is false when {}", model.join(", "));
            let _ = writeln!(explanation, "  no contradiction: {short}");
            return OmegaReport {
                proved: false,
                short,
                explanation,
            };
        }
    }
    if let Some(why) = undecided {
        return OmegaReport {
            proved: false,
            short: why,
            explanation,
        };
    }
    let _ = writeln!(explanation, "every case is impossible, so the goal holds.");
    OmegaReport {
        proved: true,
        short: String::new(),
        explanation,
    }
}

fn is_division(e: &E) -> bool {
    matches!(e, E::Arith('/', _, k) if matches!(**k, E::Num(n) if n > 0))
}

/// The value of an arithmetic term, computing + - * and / % by a positive
/// number directly; every other atom takes its value from `val`.
fn value(e: &E, atoms: &Atoms, val: &BTreeMap<usize, i128>) -> Option<i128> {
    let opaque = |e: &E| -> Option<i128> {
        let i = atoms.list.iter().position(|x| x == e)?;
        Some(val.get(&i).copied().unwrap_or(0))
    };
    match e {
        E::Num(n) => Some(*n),
        E::Neg(x) => value(x, atoms, val)?.checked_neg(),
        E::Arith(o, x, k) if matches!(o, '/' | '%') => match **k {
            E::Num(n) if n > 0 => {
                let a = value(x, atoms, val)?;
                Some(if *o == '/' {
                    a.div_euclid(n)
                } else {
                    a.rem_euclid(n)
                })
            }
            E::Num(0) => {
                let a = value(x, atoms, val)?;
                Some(if *o == '/' { 0 } else { a })
            }
            _ => opaque(e),
        },
        E::Arith(o, x, y) => {
            let (a, b) = (value(x, atoms, val)?, value(y, atoms, val)?);
            match o {
                '+' => a.checked_add(b),
                '-' => a.checked_sub(b),
                '*' => a.checked_mul(b),
                _ => None,
            }
        }
        _ => opaque(e),
    }
}

fn case_holds(case: &[Lit], atoms: &Atoms, val: &BTreeMap<usize, i128>) -> bool {
    case.iter().all(
        |l| match (value(&l.x, atoms, val), value(&l.y, atoms, val)) {
            (Some(x), Some(y)) => match l.cmp {
                Cmp::Lt => x < y,
                Cmp::Le => x <= y,
                Cmp::Gt => x > y,
                Cmp::Ge => x >= y,
                Cmp::Eq => x == y,
                Cmp::Ne => x != y,
            },
            _ => false,
        },
    )
}

/// A counterexample near 0, when every atom is a variable or a quotient by
/// a positive number (so the literals can be computed outright): values
/// tried in order of size, the largest first allowed shrinking with the
/// number of variables.
fn search_example(case: &[Lit], atoms: &Atoms) -> Option<BTreeMap<usize, i128>> {
    let vars: Vec<usize> = (0..atoms.list.len())
        .filter(|i| !is_division(&atoms.list[*i]))
        .collect();
    if vars.iter().any(|i| !matches!(atoms.list[*i], E::Var(_))) {
        return None;
    }
    let bound: i128 = match vars.len() {
        1 => 2000,
        2 => 60,
        3 => 15,
        4 => 6,
        _ => return None,
    };
    // Values in the order tried: 0, 1, -1, 2, -2, …
    let order: Vec<i128> = std::iter::once(0)
        .chain((1..=bound).flat_map(|v| [v, -v]))
        .collect();
    for r in 0..=bound {
        // Every point whose largest coordinate (by size) is r, each
        // coordinate taken in `order`.
        let width = (2 * r + 1) as usize;
        let mut idx = vec![0usize; vars.len()];
        loop {
            let point: Vec<i128> = idx.iter().map(|i| order[*i]).collect();
            if point.iter().any(|v| v.abs() == r) {
                let val: BTreeMap<usize, i128> = vars.iter().copied().zip(point).collect();
                if case_holds(case, atoms, &val) {
                    return Some(val);
                }
            }
            let mut i = 0;
            while i < idx.len() && idx[i] + 1 == width {
                idx[i] = 0;
                i += 1;
            }
            if i == idx.len() {
                break;
            }
            idx[i] += 1;
        }
    }
    None
}

fn give_up(why: &str) -> OmegaReport {
    OmegaReport {
        proved: false,
        short: why.to_string(),
        explanation: format!("omega: {why}"),
    }
}

enum Refuted {
    Yes(String),
    /// Whole-number values for the atoms, by atom number.
    No(BTreeMap<usize, i128>, String),
    Unknown(String),
}

fn gcd(a: i128, b: i128) -> i128 {
    if b == 0 { a.abs() } else { gcd(b, a % b) }
}

fn show_fact(f: &Fact, atoms: &Atoms) -> String {
    let mut s = String::new();
    for (a, c) in &f.lin.c {
        let term = match *c {
            1 => atoms.name(*a),
            -1 => format!("-{}", atoms.name(*a)),
            c => format!("{c}·{}", atoms.name(*a)),
        };
        if s.is_empty() {
            s = term;
        } else if let Some(t) = term.strip_prefix('-') {
            let _ = write!(s, " - {t}");
        } else {
            let _ = write!(s, " + {term}");
        }
    }
    let k = -f.lin.k;
    if s.is_empty() {
        s = "0".into();
    }
    format!("{s} {} {k}", if f.eq { "=" } else { "≤" })
}

/// Tighten `Σ c·x + k ≤ 0` by the gcd g of the c's: `Σ (c/g)·x ≤ ⌊-k/g⌋`.
fn tighten(f: &mut Fact) -> bool {
    let g = f.lin.c.values().fold(0, |a, v| gcd(a, *v));
    if g > 1 && !f.eq {
        for v in f.lin.c.values_mut() {
            *v /= g;
        }
        // -k/g rounded down, as a ≤ bound.
        f.lin.k = -((-f.lin.k).div_euclid(g));
        return true;
    }
    false
}

fn refute(mut facts: Vec<Fact>, atoms: &Atoms) -> Refuted {
    let mut steps = String::new();
    for f in &facts {
        let _ = writeln!(steps, "  {}", f.why);
    }
    // Equalities: solve one with a ±1 coefficient and substitute; one whose
    // coefficients share a factor not dividing the constant is impossible.
    let mut solved: Vec<(usize, Lin)> = Vec::new();
    while let Some(i) = facts.iter().position(|f| f.eq) {
        let f = facts.remove(i);
        if f.lin.c.is_empty() {
            if f.lin.k != 0 {
                let _ = writeln!(steps, "  {} is impossible.", show_fact(&f, atoms));
                return Refuted::Yes(steps);
            }
            continue;
        }
        let g = f.lin.c.values().fold(0, |a, v| gcd(a, *v));
        if f.lin.k % g != 0 {
            let _ = writeln!(
                steps,
                "  {}: the left side is a multiple of {g} and the right side isn't, so this is impossible for whole numbers.",
                show_fact(&f, atoms)
            );
            return Refuted::Yes(steps);
        }
        match f
            .lin
            .c
            .iter()
            .find(|(_, c)| c.abs() == 1)
            .map(|(a, c)| (*a, *c))
        {
            Some((a, c)) => {
                // a = -(rest)/c: substitute everywhere.
                let mut rest = f.lin.clone();
                rest.c.remove(&a);
                let Some(value) = rest.scale(-c) else {
                    return Refuted::Unknown("a number too big for this checker".into());
                };
                let _ = writeln!(
                    steps,
                    "  from {}: {} = {}",
                    show_fact(&f, atoms),
                    atoms.name(a),
                    show_lin(&value, atoms)
                );
                for h in facts.iter_mut() {
                    if let Some(k) = h.lin.c.remove(&a) {
                        match h.lin.add(&value, k) {
                            Some(l) => h.lin = l,
                            None => {
                                return Refuted::Unknown(
                                    "a number too big for this checker".into(),
                                );
                            }
                        }
                    }
                }
                solved.push((a, value));
            }
            None => {
                // Keep it as two inequalities.
                let (lo, hi) = (f.lin.clone(), f.lin.scale(-1));
                let Some(hi) = hi else {
                    return Refuted::Unknown("a number too big for this checker".into());
                };
                facts.push(Fact {
                    lin: lo,
                    eq: false,
                    why: f.why.clone(),
                });
                facts.push(Fact {
                    lin: hi,
                    eq: false,
                    why: f.why,
                });
            }
        }
    }
    // Inequalities: eliminate atoms one by one.
    for f in facts.iter_mut() {
        tighten(f);
    }
    let mut order: Vec<usize> = Vec::new();
    // The facts that bounded each eliminated atom, for the counterexample.
    let mut bounds: Vec<(usize, Vec<Fact>)> = Vec::new();
    loop {
        if let Some(f) = facts.iter().find(|f| f.lin.c.is_empty() && f.lin.k > 0) {
            let _ = writeln!(steps, "  so {}, which is impossible.", show_fact(f, atoms));
            return Refuted::Yes(steps);
        }
        let Some(&a) = facts.iter().flat_map(|f| f.lin.c.keys()).min() else {
            break;
        };
        order.push(a);
        let (with, without): (Vec<Fact>, Vec<Fact>) =
            facts.into_iter().partition(|f| f.lin.c.contains_key(&a));
        let (ups, downs): (Vec<&Fact>, Vec<&Fact>) = with.iter().partition(|f| f.lin.c[&a] > 0);
        let mut next = without;
        for u in &ups {
            for d in &downs {
                let (cu, cd) = (u.lin.c[&a], -d.lin.c[&a]);
                let l = cu / gcd(cu, cd) * cd;
                let (mu, md) = (l / cu, l / cd);
                let Some(lin) = u.lin.scale(mu).and_then(|x| x.add(&d.lin, md)) else {
                    return Refuted::Unknown("a number too big for this checker".into());
                };
                let mut f = Fact {
                    lin,
                    eq: false,
                    why: String::new(),
                };
                tighten(&mut f);
                if f.lin.c.is_empty() && f.lin.k > 0 {
                    let _ = writeln!(
                        steps,
                        "  {mu} × ({}) + {md} × ({}) gives {}, which is impossible.",
                        show_fact(u, atoms),
                        show_fact(d, atoms),
                        show_fact(&f, atoms)
                    );
                    return Refuted::Yes(steps);
                }
                if !f.lin.c.is_empty() {
                    next.push(f);
                }
            }
        }
        facts = next;
        if facts.len() > MAX_FACTS {
            return Refuted::Unknown("too many steps for this checker".into());
        }
        bounds.push((a, with));
    }
    // No contradiction: build whole-number values, last-eliminated first.
    let mut val: BTreeMap<usize, i128> = BTreeMap::new();
    for (a, with) in bounds.into_iter().rev() {
        let (mut lo, mut hi) = (i128::MIN, i128::MAX);
        for f in &with {
            let c = f.lin.c[&a];
            let mut rest = f.lin.k;
            for (x, cx) in &f.lin.c {
                if *x != a {
                    rest += cx * val.get(x).copied().unwrap_or(0);
                }
            }
            // c·a + rest ≤ 0
            if c > 0 {
                hi = hi.min((-rest).div_euclid(c));
            } else {
                let q = rest.div_euclid(-c);
                lo = lo.max(if rest.rem_euclid(-c) == 0 { q } else { q + 1 });
            }
        }
        if lo > hi {
            return Refuted::Unknown(
                "no contradiction found, but no whole-number example either".into(),
            );
        }
        let v = if lo <= 0 && 0 <= hi {
            0
        } else if lo > 0 {
            lo
        } else {
            hi
        };
        val.insert(a, v);
    }
    for (a, lin) in solved.iter().rev() {
        let mut v = lin.k;
        for (x, c) in &lin.c {
            v += c * val.get(x).copied().unwrap_or(0);
        }
        val.insert(*a, v);
    }
    Refuted::No(val, steps)
}

fn show_lin(l: &Lin, atoms: &Atoms) -> String {
    let f = Fact {
        lin: l.clone(),
        eq: true,
        why: String::new(),
    };
    // "Σ = -k" printed as an expression: reuse the fact printer's left side.
    let s = show_fact(
        &Fact {
            lin: Lin {
                c: f.lin.c.clone(),
                k: 0,
            },
            ..f.clone()
        },
        atoms,
    );
    let left = s.trim_end_matches(" = 0").to_string();
    match l.k {
        0 => left,
        k if left == "0" => k.to_string(),
        k if k > 0 => format!("{left} + {k}"),
        k => format!("{left} - {}", -k),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAMP: &str = "def clamp (x lo hi : Int) : Int :=\n  if x < lo then\n    lo\n  else if x > hi then\n    hi\n  else\n    x\n";

    /// What Lean 4.36.0 printed for the same file (docs/VERIFY.md).
    #[test]
    fn clamp_goal_states_match_lean() {
        let src = format!(
            "{CLAMP}\ntheorem t1 (x lo hi : Int) (h : lo ≤ hi) :\n    lo ≤ clamp x lo hi ∧ clamp x lo hi ≤ hi := by\n  unfold clamp\n  trace_state\n  split\n  trace_state\n  · omega\n  · split\n    trace_state\n    · omega\n    · omega\n"
        );
        let c = check(&src);
        assert!(c.ok(), "{:?}", c.errors);
        let want = "x lo hi : Int
h : lo ≤ hi
⊢ (lo ≤ if x < lo then lo else if x > hi then hi else x) ∧ (if x < lo then lo else if x > hi then hi else x) ≤ hi
case isTrue
x lo hi : Int
h : lo ≤ hi
h✝ : x < lo
⊢ lo ≤ lo ∧ lo ≤ hi

case isFalse
x lo hi : Int
h : lo ≤ hi
h✝ : ¬x < lo
⊢ (lo ≤ if x > hi then hi else x) ∧ (if x > hi then hi else x) ≤ hi
case isFalse.isTrue
x lo hi : Int
h : lo ≤ hi
h✝¹ : ¬x < lo
h✝ : x > hi
⊢ lo ≤ hi ∧ hi ≤ hi

case isFalse.isFalse
x lo hi : Int
h : lo ≤ hi
h✝¹ : ¬x < lo
h✝ : ¬x > hi
⊢ lo ≤ x ∧ x ≤ hi
";
        assert_eq!(c.output, want);
    }

    #[test]
    fn intro_constructor_and_grouped_hypotheses_match_lean() {
        let c = check(
            "theorem t2 : ∀ (a b : Int), a < b → a ≤ b ∧ a ≠ b := by\n  intro a b hab\n  trace_state\n  constructor\n  trace_state\n  · omega\n  · omega\n\ntheorem t4 (a b : Int) (h1 : a ≤ b) (h2 : a ≤ b) : a ≤ b := by\n  trace_state\n  exact h1\n",
        );
        assert!(c.ok(), "{:?}", c.errors);
        assert_eq!(
            c.output,
            "a b : Int\nhab : a < b\n⊢ a ≤ b ∧ a ≠ b\ncase left\na b : Int\nhab : a < b\n⊢ a ≤ b\n\ncase right\na b : Int\nhab : a < b\n⊢ a ≠ b\na b : Int\nh1 h2 : a ≤ b\n⊢ a ≤ b\n"
        );
    }

    /// The hypothesis shapes Lean's omega was measured to accept, and the
    /// one it rejected (Int.fdiv is an opaque atom).
    #[test]
    fn omega_accepts_what_lean_accepted() {
        let src = "def f (x : Int) : Int := x + 1
theorem o1 (a b : Int) (h : a < b → b < 5) (h2 : a < b) : b < 5 := by omega
theorem o2 (a : Int) (h : a < 0 ∨ a > 10) (h2 : 0 ≤ a) : a > 10 := by omega
theorem o3 (a : Int) (h : ¬ (a ≤ 3)) : a ≥ 4 := by omega
theorem o4 (a : Int) (h : a ≠ 3) (h2 : 3 ≤ a) (h3 : a ≤ 3) : False := by omega
theorem o5 (a : Int) (h : f a > 2) : f a ≥ 3 := by omega
theorem o6 (a b : Int) (h : a * b > 2) : a * b ≥ 3 := by omega
theorem o7 (a : Int) (h : 2 * a = 1) : False := by omega
theorem o8 (a : Int) (h : (if a < 0 then -a else a) > 2) : (if a < 0 then -a else a) ≥ 3 := by omega
theorem o10 : ∀ (a : Int), a < a + 1 := by omega
theorem o11 (a : Int) (h : a ≤ 3 ∧ a ≥ 3) : a = 3 := by omega
theorem o12 (a b : Int) (h : a ≤ b ↔ b ≤ 0) (h2 : a = 5) (h3 : b = 7) : False := by omega
";
        let c = check(src);
        assert!(c.ok(), "{:?}", c.errors);
        let c = check("theorem o9 (a : Int) : Int.fdiv a 2 * 2 ≤ a := by omega\n");
        assert_eq!(c.errors.len(), 1, "{:?}", c.errors);
    }

    /// A false theorem: the counterexample is in the student's names, and
    /// actually is one.
    #[test]
    fn a_false_theorem_gets_a_real_counterexample() {
        let c = check(&format!(
            "{CLAMP}\ntheorem w (x lo hi : Int) (h : lo ≤ hi) : clamp x lo hi = x := by\n  unfold clamp\n  split <;> omega\n"
        ));
        assert_eq!(c.errors.len(), 1, "{:?}", c.errors);
        let e = &c.errors[0];
        assert!(
            e.contains("omega could not prove the goal: it is false when"),
            "{e}"
        );
        // The case x < lo: e.g. x = -1, lo = 0 makes clamp return lo ≠ x.
        assert!(e.contains("x = ") && e.contains("lo = "), "{e}");
    }

    #[test]
    fn rfl_computes_and_eval_prints() {
        let c = check(&format!(
            "{CLAMP}\ntheorem r (a : Int) : 2 + 2 = 4 ∧ a = a := by\n  constructor\n  · rfl\n  · rfl\n#eval clamp 5 0 3\n#eval Int.fdiv 7 (-2)\n#eval Int.fmod 7 (-2)\n#eval Int.fdiv 7 0\n"
        ));
        assert!(c.ok(), "{:?}", c.errors);
        assert_eq!(c.output, "3\n-4\n-1\n0\n");
    }

    #[test]
    fn the_teaching_view_shows_the_derivation() {
        let c = check("theorem t (a : Int) (h : a > 3) : a * 2 > 5 := by omega\n");
        assert!(c.ok(), "{:?}", c.errors);
        assert!(c.steps.contains("assume the goal is false"), "{}", c.steps);
        // The tactic's heading comes before its reasoning.
        let at = |w: &str| c.steps.find(w).unwrap_or(usize::MAX);
        assert!(
            at("line 1: omega") < at("assume the goal is false"),
            "{}",
            c.steps
        );
        assert!(c.steps.contains("which is impossible"), "{}", c.steps);
    }

    /// Theorems checked against a translation report their own line numbers.
    #[test]
    fn theorems_report_their_own_lines() {
        let c = check_theorems(
            CLAMP,
            "theorem ok (x lo hi : Int) (h : lo ≤ hi) : clamp x lo hi ≤ hi := by\n  unfold clamp\n  split <;> (try split) <;> omega\n",
        );
        // `(try split)` isn't in the reduced set; the error is on line 3 of
        // the theorems, not line 10 of the combined text.
        assert_eq!(c.errors.len(), 1, "{:?}", c.errors);
        assert!(c.errors[0].starts_with("line 3:"), "{:?}", c.errors);
        let c = check_theorems(
            CLAMP,
            "theorem ok (x lo hi : Int) (h : lo ≤ hi) : clamp x lo hi ≤ hi := by\n  unfold clamp\n  split\n  · omega\n  · split <;> omega\n",
        );
        assert!(c.ok(), "{:?}", c.errors);
    }

    #[test]
    fn outside_the_reduced_set_is_named() {
        let c = check("theorem t (a : Int) : a = a := by\n  simp\n");
        assert!(
            c.errors[0].contains("`simp` isn't in the reduced tactic set"),
            "{:?}",
            c.errors
        );
        let c = check("theorem t (a b : Int) (h : a < b) : a ≤ b := by\n  exact h\n");
        assert!(
            c.errors[0].contains("`h` says a < b, but the goal is a ≤ b"),
            "{:?}",
            c.errors
        );
    }

    #[test]
    fn division_by_a_number_is_understood() {
        // omega knows 0 ≤ y - 4·(y / 4) ≤ 3, so divisibility follows.
        let c = check("theorem t (y : Int) (h : y % 400 = 0) : y % 4 = 0 := by\n  omega\n");
        assert!(c.ok(), "{:?}", c.errors);
        // And the counterexample is a real number, checked by computing %.
        let c = check("theorem t (y : Int) (h : y % 4 = 0) : y % 400 = 0 := by\n  omega\n");
        assert!(
            c.errors[0].ends_with("it is false when y = 4"),
            "{:?}",
            c.errors
        );
        // Lean's `/` and `%` are Euclidean and total.
        let c = check("#eval (-7) / 2\n#eval (-7) % 2\n#eval 7 / 0\n#eval 7 % 0\n");
        assert_eq!(c.output, "-4\n1\n0\n7\n");
    }

    #[test]
    fn a_real_counterexample_is_found_past_undecided_cases() {
        let leap = "def leap (y : Int) : Int :=\n  if y % 400 = 0 then 1\n  else if y % 100 = 0 then 0\n  else if y % 4 = 0 then 1\n  else 0\n";
        let c = check_theorems(
            leap,
            "theorem t (y : Int) (h : y % 4 = 0) : leap y = 1 := by\n  unfold leap\n  omega\n",
        );
        assert!(
            c.errors[0].ends_with("it is false when y = 100"),
            "{:?}",
            c.errors
        );
        let c = check_theorems(
            leap,
            "theorem t (y : Int) (h : leap y = 1) : y % 4 = 0 := by\n  unfold leap at h\n  omega\n",
        );
        assert!(c.ok(), "{:?}", c.errors);
    }

    #[test]
    fn split_resolves_the_ifs_a_hypothesis_decides() {
        let c = check(
            "example (a b : Int) (h1 : b = 0) : (if a = 0 then b else if b = 0 then b else a) = b := by\n  split\n  trace_state\n  · rfl\n  · rfl\n",
        );
        assert!(c.ok(), "{:?}", c.errors);
        assert!(c.output.ends_with("h✝ : ¬a = 0\n⊢ b = b\n"), "{}", c.output);
    }

    const FACT: &str = "def fact (n : Int) : Int :=\n  if n ≤ 0 then 1 else n * fact (n - 1)\ntermination_by n.toNat\ndecreasing_by all_goals omega\n";

    #[test]
    fn a_recursive_definition_needs_its_measure_to_go_down() {
        // Accepted, and #eval runs it.
        let c = check(&format!("{FACT}#eval fact 5\n#eval fact (-3)\n"));
        assert!(c.ok(), "{:?}", c.errors);
        assert_eq!(c.output, "120\n1\n");
        assert!(c.steps.contains("fact always finishes"), "{}", c.steps);
        // `n = 0` as the base case: refused, with the input Python loops on.
        let c = check(&FACT.replace("n ≤ 0", "n = 0"));
        assert!(
            c.errors[0].ends_with("it is false when n = -1"),
            "{:?}",
            c.errors
        );
        // No measure at all.
        let c = check("def f (n : Int) : Int :=\n  if n ≤ 0 then 1 else f (n - 1)\n");
        assert!(
            c.errors[0].contains("calls itself, and Lean can't see that it ends"),
            "{:?}",
            c.errors
        );
    }

    #[test]
    fn the_measure_goal_is_shown_as_lean_shows_it() {
        let c = check(&FACT.replace(
            "decreasing_by all_goals omega",
            "decreasing_by\n  trace_state\n  omega",
        ));
        assert!(c.ok(), "{:?}", c.errors);
        assert_eq!(
            c.output,
            "n : Int\nh✝ : ¬n ≤ 0\n⊢ (n - 1).toNat < n.toNat\n"
        );
    }

    #[test]
    fn rfl_does_not_compute_a_recursive_definition() {
        let c = check(&format!("{FACT}theorem t : fact 3 = 6 := by\n  rfl\n"));
        assert!(
            c.errors[0].contains("`rfl` can't compute fact 3 = 6"),
            "{:?}",
            c.errors
        );
        // unfold opens one level, and the base case proves.
        let c = check(&format!(
            "{FACT}theorem t (n : Int) (h : n ≤ 0) : fact n = 1 := by\n  unfold fact\n  split\n  · rfl\n  · omega\n"
        ));
        assert!(c.ok(), "{:?}", c.errors);
    }

    const COUNT: &str = "def count (n : Int) : Int :=\n  if n ≤ 0 then 0 else 1 + count (n - 1)\ntermination_by n.toNat\ndecreasing_by all_goals omega\n";

    #[test]
    fn fun_induction_follows_the_functions_branches() {
        let c = check(&format!(
            "{COUNT}theorem t (n : Int) (h : n ≥ 0) : count n = n := by\n  fun_induction count n\n  trace_state\n  all_goals omega\n"
        ));
        assert!(c.ok(), "{:?}", c.errors);
        // As Lean 4.36.0 prints it: one case per branch, n renamed x✝, the
        // hypothesis after the induction hypothesis, which needs it.
        assert_eq!(
            c.output,
            "case case1\nx✝ : Int\nh✝ : x✝ ≤ 0\nh : x✝ ≥ 0\n⊢ 0 = x✝\n\n\
             case case2\nx✝ : Int\nh✝ : ¬x✝ ≤ 0\nih1✝ : x✝ - 1 ≥ 0 → count (x✝ - 1) = x✝ - 1\nh : x✝ ≥ 0\n⊢ 1 + count (x✝ - 1) = x✝\n"
        );
        // Without the hypothesis the claim is false, and says where.
        let c = check(&format!(
            "{COUNT}theorem t (n : Int) : count n = n := by\n  fun_induction count n\n  all_goals omega\n"
        ));
        assert!(
            c.errors[0].ends_with("it is false when x✝ = -1"),
            "{:?}",
            c.errors
        );
    }

    #[test]
    fn fun_induction_names_what_it_needs() {
        let c = check(&format!(
            "{COUNT}theorem t (n : Int) : count (n + 1) ≥ 0 := by\n  fun_induction count (n + 1)\n"
        ));
        assert!(!c.ok());
        let c = check(&format!(
            "{COUNT}theorem t (n : Int) : count n ≥ 0 := by\n  fun_induction count n with\n"
        ));
        assert!(
            c.errors[0].contains("naming the cases with `with` isn't in the reduced set"),
            "{:?}",
            c.errors
        );
        let c = check(
            "def f (n : Int) : Int :=\n  n + 1\ntheorem t (n : Int) : f n ≥ n := by\n  fun_induction f n\n",
        );
        assert!(
            c.errors[0].contains("doesn't call itself; `unfold f` opens it"),
            "{:?}",
            c.errors
        );
    }

    /// `exact name a b h (by omega)`: a theorem proved above, given a value
    /// for each variable and a proof of each hypothesis, in its order. The
    /// goal must be exactly what it then says (measured in Lean 4.36.0:
    /// tests/lean/contracts.proofs.lean).
    /// Each `toNat` is an `if`, and each `if` doubles the cases: six of
    /// them are 64 cases, the same whether the goal or its opposite is
    /// asked. (Taking the opposite of the cases already joined multiplied
    /// them out of memory.)
    #[test]
    fn a_goal_with_many_ifs_is_decided_case_by_case() {
        let def = |m: &str| {
            format!(
                "def drive.loop (charge boost steps : Int) : Int :=\n  if charge > 0 ∧ boost ≥ 0 then\n    if boost > 0 then\n      drive.loop (charge + 1) (boost - 1) (steps + 1)\n    else\n      drive.loop (charge - 1) boost (steps + 1)\n  else\n    steps\ntermination_by {m}\ndecreasing_by all_goals omega\n"
            )
        };
        let r = check(&def("charge.toNat + boost.toNat + steps.toNat"));
        assert!(
            r.errors.iter().any(|e| e.contains("it is false when")),
            "{:?}",
            r.errors
        );
        assert!(check(&def("(charge + 2 * boost + 1).toNat")).ok());
    }

    /// `rename_i` and `have`, on the page checked against Lean
    /// (tests/lean/proofs/rename_have.lean): the goals print as Lean
    /// prints them, and each misuse is said.
    #[test]
    fn rename_and_have_do_what_lean_does() {
        let page = include_str!("../tests/lean/proofs/rename_have.lean");
        let c = check(page);
        assert!(c.ok(), "{:?}", c.errors);
        assert!(
            c.output.contains(
                "case case1\n\
                 n s r : Int\n\
                 h : r < n\n\
                 ih : lap.in.s s 0 ≥ 0 → lap n (lap.in.s s 0) (r + 1) ≥ 0\n\
                 hs : s ≥ 0\n\
                 ends : lap.in.s s 0 + 0 = s + lap.in.c s 0 ∧ lap.in.c s 0 = 2\n\
                 ⊢ lap n (lap.in.s s 0) (r + 1) ≥ 0\n"
            ),
            "{}",
            c.output
        );
        let with = |from: &str, to: &str| {
            assert_eq!(page.matches(from).count(), 1, "{from}");
            check(&page.replace(from, to)).errors.join("\n")
        };
        // More names than there are unnamed things.
        let e = with("rename_i s r h ih", "rename_i a s r h ih");
        assert!(
            e.contains("`rename_i` has 5 names, and the goal has 4 unnamed things"),
            "{e}"
        );
        // A name a number in the goal already has.
        let e = with("rename_i s r h ih", "rename_i n r h ih");
        assert!(
            e.contains("there is already a number named `n` here"),
            "{e}"
        );
        // `have` has no goal to read a `_` off.
        let e = with("in_ends s 0 (by omega)", "in_ends _ 0 (by omega)");
        assert!(e.contains("write each value out for `in_ends` here"), "{e}");
        // What the theorem needs has to hold where it is brought in.
        let e = with("in_ends s 0 (by omega)", "in_ends s 3 (by omega)");
        assert!(
            e.contains("`in_ends` needs 3 ≤ 2, and omega could not prove it here"),
            "{e}"
        );
    }

    #[test]
    fn exact_applies_a_theorem_proved_above() {
        let defs = "def twice (n : Int) : Int :=\n  n + n\n\n\
                    theorem twice_big (n : Int) (h : n ≥ 0) : twice n ≥ n := by\n  unfold twice\n  omega\n\n";
        let ok = format!(
            "{defs}theorem at_three (k : Int) (hk : k ≥ 3) : twice (k - 3) ≥ k - 3 := by\n  \
             exact twice_big (k - 3) (by omega)\n"
        );
        let c = check(&ok);
        assert!(c.ok(), "{:?}", c.errors);
        assert!(
            c.steps.contains("`twice_big` needs k - 3 ≥ 0"),
            "{}",
            c.steps
        );

        let says = |proof: &str| {
            let c = check(&format!(
                "{defs}theorem t (k : Int) (hk : k ≥ 0) : twice k ≥ k := by\n  {proof}\n"
            ));
            c.errors.join("; ")
        };
        assert_eq!(says("exact twice_big k hk"), "");
        assert!(says("exact twice_big k").contains("takes 2 things after it, in this order: n h"));
        assert!(
            says("exact twice_big (k + 1) hk")
                .contains("needs k + 1 ≥ 0 for `h`, but `hk` says k ≥ 0")
        );
        assert!(
            says("exact twice_big (k - 9) (by omega)")
                .contains("needs k - 9 ≥ 0, and omega could not prove it here")
        );
        assert!(
            says("exact twice_small k hk")
                .contains("there's no theorem named `twice_small` proved above this line")
        );
        // `_` for a variable: its value is read off the goal.
        assert_eq!(says("exact twice_big _ hk"), "");
        assert_eq!(says("exact twice_big _ (by omega)"), "");
        let blank = check(&format!(
            "{defs}theorem t (k : Int) (hk : k ≥ 3) : twice (k - 3) ≥ k - 3 := by\n  \
             exact twice_big _ (by omega)\n"
        ));
        assert!(blank.ok(), "{:?}", blank.errors);
        assert!(
            blank.steps.contains("`twice_big` needs k - 3 ≥ 0"),
            "{}",
            blank.steps
        );
        let no_fit = check(&format!(
            "{defs}theorem t (k : Int) (hk : k ≥ 0) : twice k ≥ 0 := by\n  exact twice_big _ hk\n"
        ));
        assert!(
            no_fit.errors[0].contains("no values for its `_` make that the goal"),
            "{:?}",
            no_fit.errors
        );
        // The goal must be what the theorem says with those values.
        let other = check(&format!(
            "{defs}theorem t (k : Int) (hk : k ≥ 0) : twice k ≥ 0 := by\n  exact twice_big k hk\n"
        ));
        assert!(
            other.errors.join("; ").contains(
                "with these values `twice_big` says twice k ≥ k, but the goal is twice k ≥ 0"
            ),
            "{:?}",
            other.errors
        );
    }

    #[test]
    fn hypotheses_that_cannot_hold_are_named() {
        // Lean accepts this, so it is not an error; it proves nothing.
        let c = check_theorems(
            CLAMP,
            "theorem t (x lo hi : Int) (h1 : lo ≤ hi) (h2 : hi < lo) :\n    clamp x lo hi = 42 := by\n  omega\n",
        );
        assert!(c.ok(), "{:?}", c.errors);
        assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
        assert!(
            c.warnings[0]
                .starts_with("line 1: `t` is proved, but h1 and h2 can never both be true"),
            "{:?}",
            c.warnings
        );
        assert!(
            c.steps.contains("proved, but it proves nothing"),
            "{}",
            c.steps
        );
        // One hypothesis against itself.
        let c = check("theorem t (a : Int) (h : a < a) : a = 7 := by\n  omega\n");
        assert!(
            c.warnings[0].contains("h can never be true"),
            "{:?}",
            c.warnings
        );
        // Hypotheses that can hold: no warning.
        let c = check_theorems(
            CLAMP,
            "theorem t (x lo hi : Int) (h1 : lo ≤ x) (h2 : x ≤ hi) :\n    clamp x lo hi = x := by\n  unfold clamp\n  omega\n",
        );
        assert!(
            c.ok() && c.warnings.is_empty(),
            "{:?} {:?}",
            c.errors,
            c.warnings
        );
    }
}
