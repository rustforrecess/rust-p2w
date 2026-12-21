//! The type checker, phase A: ADVISORY. (docs/TYPE_CHECKER_DESIGN.md)
//!
//! A standalone flow-sensitive pass over the shared AST that infers types
//! and reports the confident mistakes — with a PROVENANCE LEDGER, so every
//! message can name the line that made a value what it is: "`age` is text
//! because line 1 assigned it" rather than "cannot add str and int".
//!
//! Phase A changes NO behavior: findings ride `p2w check` as their own
//! section, compilation is untouched, and anything unprovable is `Dyn` —
//! an honest "don't know", never an error. The open pedagogy questions
//! (branch disagreement, type-changing reassignment, mixed lists) are
//! deliberately NOT flagged here; they are `Dyn` until phase C decides
//! them. The false-positive gate is executable: every `tests/oracle/ok/`
//! program must produce ZERO findings.

use crate::ast::{BinOp, Expr, ExprKind, Stmt, StmtKind};
use crate::lint::for_each_child_block;
use std::collections::HashMap;

mod units;
use units::Dim;

/// One advisory finding: a stable key, a derivation-rendered message, and
/// where to point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeFinding {
    pub line: usize,
    pub span: (usize, usize),
    /// Stable key, e.g. `type.str-in-arithmetic` — the corpus and the IDE
    /// hang behavior off this, never off the wording.
    pub code: &'static str,
    pub message: String,
}

/// The tier-1 lattice (design D2). `Dyn` is the honest top: it compiles
/// exactly as today and is never reported.
#[derive(Debug, Clone, PartialEq)]
enum Ty {
    Int,
    Float,
    Bool,
    Str,
    NoneT,
    List(Box<Ty>),
    Tuple,
    Dict,
    Set,
    Func,
    Class,
    /// A distance, angle or duration from `units` (docs/UNITS.md, step 4),
    /// and the unit to name in a suggestion (`inches`).
    Unit(Dim, String),
    Dyn,
}

impl Ty {
    fn numeric(&self) -> bool {
        matches!(self, Ty::Int | Ty::Float | Ty::Bool)
    }
    /// The student-facing name — matches the runtime's type_name vocabulary.
    fn name(&self) -> &'static str {
        match self {
            Ty::Int => "a whole number",
            Ty::Float => "a decimal number",
            Ty::Bool => "True/False",
            Ty::Str => "text",
            Ty::NoneT => "None",
            Ty::List(_) => "a list",
            Ty::Tuple => "a tuple",
            Ty::Dict => "a dict",
            Ty::Set => "a set",
            Ty::Func => "a function",
            Ty::Class => "a class",
            Ty::Unit(d, _) => d.noun(),
            Ty::Dyn => "unknown",
        }
    }
}

/// What a name is, and WHY — the provenance the messages are built from.
#[derive(Debug, Clone)]
struct Fact {
    ty: Ty,
    /// Where it became this type.
    line: usize,
    /// A short phrase completing "line N …", e.g. "put quotes around 12, and
    /// quotes make text".
    why: String,
    /// The name this fact is about (empty for anonymous facts).
    name: String,
}

impl Fact {
    fn name_or(&self, fallback: &str) -> String {
        if self.name.is_empty() {
            fallback.to_string()
        } else {
            format!("`{}`", self.name)
        }
    }
}

/// A function's declared surface, for call-site checking. Only ANNOTATED
/// parts participate in phase A — an unannotated function is `Dyn` all over
/// and stays silent.
#[derive(Debug, Clone)]
struct FnSig {
    line: usize,
    params: Vec<(String, Ty)>,
    ret: Ty,
    n_required: usize,
    n_params: usize,
}

/// Phase C: the finding codes that are compile ERRORS now, not advice —
/// promoted one rule at a time, each with its semantics-row diff read and
/// blessed (docs/TYPE_CHECKER_DESIGN.md D4). Everything else stays advisory.
pub const GATED: &[&str] = &[
    "type.str-plus-number",
    "type.str-in-arithmetic",
    "type.calling-a-value",
    "type.indexing-a-single-value",
    "type.len-of-single-value",
    "type.for-over-single-value",
    "type.annotation-contradicted",
    "type.return-contradicts-signature",
    "type.argument-contradicts-signature",
    "type.comparing-text-with-number",
    "type.missing-return",
    "type.unit-and-number",
    "type.unit-equals-number",
    "type.unit-mismatch",
    "type.unit-times-unit",
];

pub fn is_gated(code: &str) -> bool {
    GATED.contains(&code)
}

/// The shared front-end gate: the FIRST promoted finding becomes the compile
/// error. Every entry point (Run, native, the Stepper) calls this after
/// hoisting, so all surfaces refuse the same programs with the same words.
pub fn gate(stmts: &[Stmt]) -> Result<(), crate::error::CompileError> {
    match type_findings(stmts).into_iter().find(|f| is_gated(f.code)) {
        Some(f) => {
            let mut e = crate::error::CompileError::at(f.line, f.message)
                .with_kind(crate::error::ErrorKind::Type)
                .with_code(f.code);
            e.span = Some(f.span);
            Err(e)
        }
        None => Ok(()),
    }
}

pub fn type_findings(stmts: &[Stmt]) -> Vec<TypeFinding> {
    let mut ck = Checker {
        sigs: HashMap::new(),
        out: Vec::new(),
    };
    // Pass 1: function surfaces (a call may precede the def textually).
    for s in stmts {
        if let StmtKind::Def {
            name,
            params,
            param_types,
            defaults,
            return_type,
            ..
        } = &s.kind
        {
            ck.sigs.insert(
                name.clone(),
                FnSig {
                    line: s.line,
                    params: params
                        .iter()
                        .zip(param_types)
                        .map(|(p, t)| (p.clone(), ann_ty(t.as_ref())))
                        .collect(),
                    ret: ann_ty(return_type.as_ref()),
                    n_required: params.len().saturating_sub(defaults.len()),
                    n_params: params.len(),
                },
            );
        }
    }
    // Pass 2: module flow, then each function body in its own scope.
    let mut env: HashMap<String, Fact> = HashMap::new();
    ck.block(stmts, &mut env, None);
    for s in stmts {
        if let StmtKind::Def {
            name,
            params,
            param_types,
            return_type,
            body,
            ..
        } = &s.kind
        {
            let mut fenv: HashMap<String, Fact> = HashMap::new();
            for (p, t) in params.iter().zip(param_types) {
                let ty = ann_ty(t.as_ref());
                let why = match t {
                    Some(_) => format!("declared it {} in `{name}`'s signature", ty.name()),
                    None => "made it a parameter (no annotation, so its type is open)".into(),
                };
                fenv.insert(
                    p.clone(),
                    Fact {
                        name: p.clone(),
                        ty,
                        line: s.line,
                        why,
                    },
                );
            }
            let ret = return_type
                .as_ref()
                .map(|r| (ann_ty(Some(r)), s.line, name.as_str()));
            ck.block(
                body,
                &mut fenv,
                ret.as_ref().map(|(t, l, n)| (t.clone(), *l, *n)),
            );
            ck.total_function(name, s.line, s.span, body);
        }
    }
    ck.out
}

/// Map an annotation expression to a lattice type. Unknown names are `Dyn` —
/// annotations we don't understand stay silent, never wrong.
fn ann_ty(ann: Option<&Expr>) -> Ty {
    let Some(a) = ann else { return Ty::Dyn };
    match &a.kind {
        ExprKind::Name(n) => match n.as_str() {
            "int" => Ty::Int,
            "float" => Ty::Float,
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            _ => Ty::Dyn,
        },
        _ => Ty::Dyn, // list[int] etc. — tier 2
    }
}

struct Checker {
    sigs: HashMap<String, FnSig>,
    out: Vec<TypeFinding>,
}

impl Checker {
    /// `units.inches(...)` / `robot.distance(...)`: a spliced module function
    /// (hoisting splices modules in, so the name says where it came from)
    /// that makes a distance, angle or duration.
    fn unit_call(name: &str) -> Option<Ty> {
        let (module, f) = name.split_once('.')?;
        let made = units::table().func(module, f)?;
        Some(Ty::Unit(made.dim, made.unit.clone()))
    }

    /// `robot.Tilt.FLIPPED`, spliced as `Attr(Name("robot.Tilt"), "FLIPPED")`:
    /// a member of a unit enum.
    fn unit_member(obj: &Expr) -> Option<Ty> {
        let ExprKind::Name(c) = &obj.kind else {
            return None;
        };
        let (module, class) = c.split_once('.')?;
        let made = units::table().member(module, class)?;
        Some(Ty::Unit(made.dim, made.unit))
    }
}

impl Checker {
    /// Walk one block, threading the environment. `ret` = (declared return
    /// type, signature line, function name) when inside an annotated def.
    fn block(
        &mut self,
        stmts: &[Stmt],
        env: &mut HashMap<String, Fact>,
        ret: Option<(Ty, usize, &str)>,
    ) {
        for s in stmts {
            match &s.kind {
                StmtKind::Assign(name, value) => {
                    let (ty, _) = self.expr(value, env);
                    let why = describe_value(value, &ty);
                    env.insert(
                        name.clone(),
                        Fact {
                            name: name.clone(),
                            ty,
                            line: s.line,
                            why,
                        },
                    );
                }
                StmtKind::AnnAssign { name, ann, value } => {
                    let declared = ann_ty(Some(ann));
                    let (actual, prov) = self.expr(value, env);
                    if declared != Ty::Dyn && actual != Ty::Dyn && declared != actual {
                        self.out.push(TypeFinding {
                            line: s.line,
                            span: s.span,
                            code: "type.annotation-contradicted",
                            message: format!(
                                "you said `{name}` would be {}, but gave it {}{}.",
                                declared.name(),
                                actual.name(),
                                prov_clause(&prov),
                            ),
                        });
                    }
                    // Downstream trusts the ANNOTATION (one finding, no cascade),
                    // except one the checker can't read (`d: Distance = ...`):
                    // then a unit the value carries is kept.
                    let (ty, why) = match (&declared, &actual) {
                        (Ty::Dyn, Ty::Unit(..)) => (actual.clone(), describe_value(value, &actual)),
                        _ => (
                            declared.clone(),
                            format!("declared it {} here", declared.name()),
                        ),
                    };
                    env.insert(
                        name.clone(),
                        Fact {
                            name: name.clone(),
                            ty,
                            line: s.line,
                            why,
                        },
                    );
                }
                StmtKind::Expr(e) => {
                    self.expr(e, env);
                }
                StmtKind::If {
                    cond,
                    body,
                    elifs,
                    else_body,
                } => {
                    self.expr(cond, env);
                    // Branch environments walk from a copy; the join is the
                    // phase-C question, so names the branches disagree on
                    // simply become Dyn (honest, silent).
                    let before = env.clone();
                    let mut outcomes: Vec<HashMap<String, Fact>> = Vec::new();
                    let mut b1 = before.clone();
                    self.block(body, &mut b1, ret.clone());
                    outcomes.push(b1);
                    for (c, eb) in elifs {
                        self.expr(c, env);
                        let mut bi = before.clone();
                        self.block(eb, &mut bi, ret.clone());
                        outcomes.push(bi);
                    }
                    if let Some(eb) = else_body {
                        let mut be = before.clone();
                        self.block(eb, &mut be, ret.clone());
                        outcomes.push(be);
                    } else {
                        outcomes.push(before.clone());
                    }
                    join_into(env, &outcomes);
                }
                StmtKind::Reraise => {}
                StmtKind::Try {
                    body,
                    handlers,
                    else_body,
                } => {
                    let stopped = self.may_stop(body, env, &ret);
                    self.block(else_body, env, ret.clone());
                    let mut outcomes = vec![env.clone()];
                    for h in handlers {
                        let mut e = stopped.clone();
                        self.block(&h.body, &mut e, ret.clone());
                        outcomes.push(e);
                    }
                    join_into(env, &outcomes);
                }
                StmtKind::TryFinally { body, finally } => {
                    let mut stopped = self.may_stop(body, env, &ret);
                    join_into(&mut stopped, std::slice::from_ref(env));
                    self.block(finally, &mut stopped, ret.clone());
                    *env = stopped;
                }
                StmtKind::While { cond, body } => {
                    self.expr(cond, env);
                    self.loop_body(body, env, &ret);
                }
                StmtKind::For {
                    var,
                    start,
                    end,
                    step,
                    body,
                    ..
                } => {
                    for e in [start, end, step] {
                        self.expr(e, env);
                    }
                    env.insert(
                        var.clone(),
                        Fact {
                            name: var.clone(),
                            ty: Ty::Int,
                            line: s.line,
                            why: "made it count through range() (whole numbers)".into(),
                        },
                    );
                    self.loop_body(body, env, &ret);
                }
                StmtKind::ForEach {
                    var,
                    iterable,
                    body,
                } => {
                    let (ity, prov) = self.expr(iterable, env);
                    let vty = match &ity {
                        Ty::List(t) => (**t).clone(),
                        Ty::Str => Ty::Str,
                        Ty::Dict | Ty::Set | Ty::Tuple | Ty::Dyn => Ty::Dyn,
                        Ty::Int | Ty::Float | Ty::Bool | Ty::NoneT => {
                            self.out.push(TypeFinding {
                                line: s.line,
                                span: s.span,
                                code: "type.for-over-single-value",
                                message: single_value_message(
                                    &prov,
                                    &ity,
                                    "and a loop needs a group to step through — a list, some \
                                     text, a dict or a set. range(n) counts, if counting was \
                                     the plan",
                                ),
                            });
                            Ty::Dyn
                        }
                        _ => Ty::Dyn,
                    };
                    env.insert(
                        var.clone(),
                        Fact {
                            name: var.clone(),
                            ty: vty,
                            line: s.line,
                            why: "the loop hands it each item in turn".into(),
                        },
                    );
                    self.loop_body(body, env, &ret);
                }
                StmtKind::Return(value) => {
                    let actual = match value {
                        Some(v) => self.expr(v, env),
                        None => (Ty::NoneT, None),
                    };
                    if let Some((declared, sig_line, fname)) = &ret
                        && *declared != Ty::Dyn
                        && actual.0 != Ty::Dyn
                        && actual.0 != *declared
                        && !(actual.0 == Ty::Int && *declared == Ty::Float)
                    {
                        self.out.push(TypeFinding {
                            line: s.line,
                            span: s.span,
                            code: "type.return-contradicts-signature",
                            message: format!(
                                "`{fname}` promises to give back {} (line {sig_line}), but this \
                                 returns {}{}.",
                                declared.name(),
                                actual.0.name(),
                                prov_clause(&actual.1),
                            ),
                        });
                    }
                }
                StmtKind::SetIndex {
                    target,
                    index,
                    value,
                } => {
                    self.expr(target, env);
                    self.expr(index, env);
                    self.expr(value, env);
                }
                StmtKind::SetAttr { obj, value, .. } => {
                    self.expr(obj, env);
                    self.expr(value, env);
                }
                StmtKind::UnpackAssign { targets, value } => {
                    self.expr(value, env);
                    for t in targets {
                        if let ExprKind::Name(n) = &t.kind {
                            env.insert(
                                n.clone(),
                                Fact {
                                    name: n.clone(),
                                    ty: Ty::Dyn,
                                    line: s.line,
                                    why: "unpacked it here".into(),
                                },
                            );
                        }
                    }
                }
                // Defs/classes register elsewhere; the NAME is callable here.
                StmtKind::Def { name, .. } => {
                    env.insert(
                        name.clone(),
                        Fact {
                            name: name.clone(),
                            ty: Ty::Func,
                            line: s.line,
                            why: format!("defined the function `{name}` here"),
                        },
                    );
                }
                StmtKind::ClassDef { name, .. } => {
                    env.insert(
                        name.clone(),
                        Fact {
                            name: name.clone(),
                            ty: Ty::Class,
                            line: s.line,
                            why: format!("defined the class `{name}` here"),
                        },
                    );
                }
                _ => {}
            }
        }
    }

    /// Total functions (design D6a, decided 2026-08-23): if any path gives
    /// back a value, every path must. An `if` without an `else` that holds
    /// the only `return` is a path that returns nothing — Python hands back
    /// None there, and "what should it give back when the number is small?"
    /// is the lesson.
    fn total_function(&mut self, name: &str, line: usize, span: (usize, usize), body: &[Stmt]) {
        let Some(value_line) = first_value_return(body) else {
            return; // a procedure: no value returned anywhere, nothing owed
        };
        let bare = first_bare_return(body);
        if !falls_off_the_end(body) && bare.is_none() {
            return;
        }
        let gap = match bare {
            Some(b) => format!("line {b} returns without one"),
            None => "it can also finish without one".to_string(),
        };
        self.out.push(TypeFinding {
            line,
            span,
            code: "type.missing-return",
            message: format!(
                "`{name}` gives back a value on some paths (line {value_line}) but {gap} \
                 — what should it give back in the other case?"
            ),
        });
    }

    /// A loop body runs zero-or-more times: walk it once for findings, then
    /// demote to Dyn any name whose type the body changed (the honest join).
    fn loop_body(
        &mut self,
        body: &[Stmt],
        env: &mut HashMap<String, Fact>,
        ret: &Option<(Ty, usize, &str)>,
    ) {
        let before = env.clone();
        self.block(body, env, ret.clone());
        for (name, fact) in env.iter_mut() {
            if let Some(prev) = before.get(name) {
                if prev.ty != fact.ty {
                    fact.ty = Ty::Dyn;
                }
            } else {
                // Born inside the loop: may not exist after zero iterations.
                fact.ty = fact.ty.clone(); // type kept; existence is a lint's job
            }
        }
    }

    /// Check a `try` body. Returns what is known if it stopped anywhere
    /// inside: a name it sets can have any type it had on the way.
    fn may_stop(
        &mut self,
        body: &[Stmt],
        env: &mut HashMap<String, Fact>,
        ret: &Option<(Ty, usize, &str)>,
    ) -> HashMap<String, Fact> {
        let mut stopped = env.clone();
        self.block(body, env, ret.clone());
        let mut set = std::collections::BTreeSet::new();
        crate::roles::for_each_stmt(body, &mut |s| crate::reuse::vars_assigned(s, &mut set));
        for name in set {
            if let Some(f) = stopped.get_mut(&name).or(env.get_mut(&name)) {
                f.ty = Ty::Dyn;
                let f = f.clone();
                stopped.insert(name, f);
            }
        }
        stopped
    }

    /// Infer an expression's type. The second value is provenance for the
    /// OUTERMOST name involved, when there is one — the ledger entry a
    /// message cites.
    fn expr(&mut self, e: &Expr, env: &mut HashMap<String, Fact>) -> (Ty, Option<Fact>) {
        match &e.kind {
            ExprKind::Int(_) => (Ty::Int, None),
            ExprKind::Float(_) => (Ty::Float, None),
            ExprKind::Bool(_) => (Ty::Bool, None),
            ExprKind::Str(_) => (Ty::Str, None),
            ExprKind::NoneLit => (Ty::NoneT, None),
            ExprKind::Name(n) => match env.get(n) {
                Some(f) => (f.ty.clone(), Some(f.clone())),
                None => (
                    if self.sigs.contains_key(n) {
                        Ty::Func
                    } else {
                        Ty::Dyn
                    },
                    None,
                ),
            },
            ExprKind::List(items) => {
                let mut elem = Ty::Dyn;
                let mut first = true;
                for it in items {
                    let (t, _) = self.expr(it, env);
                    if first {
                        elem = t;
                        first = false;
                    } else if elem != t {
                        elem = Ty::Dyn; // mixed list: phase-C question, silent
                    }
                }
                (Ty::List(Box::new(elem)), None)
            }
            ExprKind::Tuple(items) => {
                for it in items {
                    self.expr(it, env);
                }
                (Ty::Tuple, None)
            }
            ExprKind::Dict(pairs) => {
                for (k, v) in pairs {
                    self.expr(k, env);
                    self.expr(v, env);
                }
                (Ty::Dict, None)
            }
            ExprKind::Bin(op, a, b) => self.binop(e, *op, a, b, env),
            // Left to right, as the nested form would be checked: each step's
            // result meets the next operand, and a finding points at that
            // step's operator.
            ExprKind::Chain(op, parts, ops) => {
                let mut acc = self.expr(&parts[0], env);
                for (p, at) in parts[1..].iter().zip(ops) {
                    let right = self.expr(p, env);
                    let here = Expr {
                        kind: ExprKind::NoneLit,
                        line: at.0,
                        span: (0, 0),
                        full_span: (0, 0),
                    };
                    let step = Expr::chain_step(*op, here, p, *at, e.full_span.0);
                    let texts = (None, operand_text(p));
                    acc = self.binop_types(&step, *op, acc, right, texts);
                }
                acc
            }
            ExprKind::Unary(_, x) => {
                self.expr(x, env);
                (Ty::Dyn, None)
            }
            ExprKind::Index(obj, idx) => {
                let (oty, prov) = self.expr(obj, env);
                self.expr(idx, env);
                match oty {
                    Ty::List(t) => ((*t).clone(), None),
                    Ty::Str => (Ty::Str, None),
                    Ty::Dict | Ty::Tuple | Ty::Set | Ty::Dyn | Ty::Class | Ty::Func => {
                        (Ty::Dyn, None)
                    }
                    Ty::Int | Ty::Float | Ty::Bool | Ty::NoneT | Ty::Unit(..) => {
                        self.out.push(TypeFinding {
                            line: e.line,
                            span: e.span,
                            code: "type.indexing-a-single-value",
                            message: single_value_message(
                                &prov,
                                &oty,
                                "so there's nothing inside it to get with square brackets",
                            ),
                        });
                        (Ty::Dyn, None)
                    }
                }
            }
            ExprKind::Slice {
                obj,
                start,
                stop,
                step,
            } => {
                let (oty, _) = self.expr(obj, env);
                for part in [start, stop, step].into_iter().flatten() {
                    self.expr(part, env);
                }
                (oty, None)
            }
            ExprKind::Call(name, args) if let Some(t) = Self::unit_call(name) => {
                for a in args {
                    self.expr(a, env);
                }
                (t, None)
            }
            ExprKind::Call(name, args) => self.call(e, name, args, env),
            ExprKind::MethodCall(obj, method, args) => {
                if let Some(hm) = host_module(obj, env)
                    && let Some(hf) = hm.func(method)
                {
                    return self.host_call(e, hm, hf, args, env);
                }
                self.expr(obj, env);
                for a in args {
                    self.expr(a, env);
                }
                (Ty::Dyn, None)
            }
            ExprKind::Attr(obj, attr) => {
                // `robot.FLIPPED` (a state, an int) / `robot.FLIPPED_DEG` (a
                // threshold, a float): typed from the host table.
                if let Some(hm) = host_module(obj, env)
                    && let Some(c) = hm.constant_def(attr)
                {
                    return (host_ty(c.ty), None);
                }
                if let Some(t) = Self::unit_member(obj) {
                    return (t, None);
                }
                self.expr(obj, env);
                (Ty::Dyn, None)
            }
            ExprKind::IfExp { cond, then, orelse } => {
                self.expr(cond, env);
                let (t1, _) = self.expr(then, env);
                let (t2, _) = self.expr(orelse, env);
                (if t1 == t2 { t1 } else { Ty::Dyn }, None)
            }
            ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
                // Comprehension scope: bind loop vars as Dyn, walk parts.
                let mut inner = env.clone();
                for c in clauses {
                    match c {
                        crate::ast::CompClause::For { vars, iter } => {
                            self.expr(iter, &mut inner);
                            for v in vars {
                                inner.insert(
                                    v.clone(),
                                    Fact {
                                        name: v.clone(),
                                        ty: Ty::Dyn,
                                        line: e.line,
                                        why: "comprehension variable".into(),
                                    },
                                );
                            }
                        }
                        crate::ast::CompClause::If(cond) => {
                            self.expr(cond, &mut inner);
                        }
                    }
                }
                self.expr(element, &mut inner);
                (
                    if matches!(e.kind, ExprKind::SetComp { .. }) {
                        Ty::Set
                    } else {
                        Ty::List(Box::new(Ty::Dyn))
                    },
                    None,
                )
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                let mut inner = env.clone();
                for c in clauses {
                    match c {
                        crate::ast::CompClause::For { vars, iter } => {
                            self.expr(iter, &mut inner);
                            for v in vars {
                                inner.insert(
                                    v.clone(),
                                    Fact {
                                        name: v.clone(),
                                        ty: Ty::Dyn,
                                        line: e.line,
                                        why: "comprehension variable".into(),
                                    },
                                );
                            }
                        }
                        crate::ast::CompClause::If(cond) => {
                            self.expr(cond, &mut inner);
                        }
                    }
                }
                self.expr(key, &mut inner);
                self.expr(value, &mut inner);
                (Ty::Dict, None)
            }
            _ => (Ty::Dyn, None),
        }
    }

    fn binop(
        &mut self,
        e: &Expr,
        op: BinOp,
        a: &Expr,
        b: &Expr,
        env: &mut HashMap<String, Fact>,
    ) -> (Ty, Option<Fact>) {
        let left = self.expr(a, env);
        let right = self.expr(b, env);
        self.binop_types(e, op, left, right, (operand_text(a), operand_text(b)))
    }

    /// The rule behind a `Bin` and each step of a `Chain`, from the operands'
    /// already-checked types and facts. `e` is where a finding points.
    fn binop_types(
        &mut self,
        e: &Expr,
        op: BinOp,
        (ta, pa): (Ty, Option<Fact>),
        (tb, pb): (Ty, Option<Fact>),
        texts: (Option<String>, Option<String>),
    ) -> (Ty, Option<Fact>) {
        if let Some(r) = self.unit_rule(e, op, (&ta, &pa), (&tb, &pb), texts) {
            return r;
        }
        match op.base() {
            BinOp::Add | BinOp::IAdd => match (&ta, &tb) {
                (Ty::Str, Ty::Str) => (Ty::Str, None),
                (Ty::Str, t) | (t, Ty::Str) if t.numeric() => {
                    let sp = if ta == Ty::Str { &pa } else { &pb };
                    self.out.push(TypeFinding {
                        line: e.line,
                        span: e.span,
                        code: "type.str-plus-number",
                        message: str_plus_number_message(sp),
                    });
                    (Ty::Dyn, None)
                }
                _ if ta.numeric() && tb.numeric() => (num_join(&ta, &tb), None),
                (Ty::List(x), Ty::List(_)) => (Ty::List(x.clone()), None),
                _ => (Ty::Dyn, None),
            },
            // `@` is defined by no built-in type; its result is whatever
            // the class's __matmul__ returns.
            BinOp::MatMul => (Ty::Dyn, None),
            BinOp::Sub | BinOp::Div | BinOp::FloorDiv | BinOp::Mod | BinOp::Pow => {
                for (i, (t, p)) in [(&ta, &pa), (&tb, &pb)].into_iter().enumerate() {
                    if matches!(t, Ty::Str) {
                        self.out.push(TypeFinding {
                            line: e.line,
                            span: e.span,
                            code: "type.str-in-arithmetic",
                            message: str_in_arithmetic_message(op, p, i == 0),
                        });
                        return (Ty::Dyn, None);
                    }
                }
                if ta.numeric() && tb.numeric() {
                    if matches!(op, BinOp::Div) {
                        (Ty::Float, None)
                    } else {
                        (num_join(&ta, &tb), None)
                    }
                } else {
                    (Ty::Dyn, None)
                }
            }
            BinOp::Mul => match (&ta, &tb) {
                (Ty::Str, t) | (t, Ty::Str) if t.numeric() => (Ty::Str, None),
                _ if ta.numeric() && tb.numeric() => (num_join(&ta, &tb), None),
                _ => (Ty::Dyn, None),
            },
            BinOp::Eq | BinOp::Ne | BinOp::In | BinOp::NotIn | BinOp::Is | BinOp::IsNot => {
                (Ty::Bool, None)
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                // Mixed text/number ordering on NAMES is a real mistake, but
                // the literal case is a compile error already; stay quiet on
                // Dyn and let phase C revisit.
                if (ta == Ty::Str && tb.numeric()) || (tb == Ty::Str && ta.numeric()) {
                    let sp = if ta == Ty::Str { &pa } else { &pb };
                    self.out.push(TypeFinding {
                        line: e.line,
                        span: e.span,
                        code: "type.comparing-text-with-number",
                        message: format!(
                            "there is no way to say whether text{} is bigger than a number — \
                             compare two numbers (int(...) converts) or two pieces of text",
                            prov_clause(sp),
                        ),
                    });
                }
                (Ty::Bool, None)
            }
            BinOp::And | BinOp::Or => (if ta == tb { ta } else { Ty::Dyn }, None),
            _ => (Ty::Dyn, None),
        }
    }

    fn call(
        &mut self,
        e: &Expr,
        name: &str,
        args: &[Expr],
        env: &mut HashMap<String, Fact>,
    ) -> (Ty, Option<Fact>) {
        // A name that holds a VALUE, used with call parentheses.
        if let Some(f) = env.get(name).cloned()
            && !matches!(f.ty, Ty::Func | Ty::Class | Ty::Dyn)
        {
            self.out.push(TypeFinding {
                line: e.line,
                span: e.span,
                code: "type.calling-a-value",
                message: format!(
                    "`{name}` is {} (line {}), not something you can call.",
                    f.ty.name(),
                    f.line,
                ),
            });
            for a in args {
                self.expr(a, env);
            }
            return (Ty::Dyn, None);
        }
        // Annotated user function: check each argument against its promise.
        if let Some(sig) = self.sigs.get(name).cloned() {
            for (i, arg) in args.iter().enumerate() {
                let (at, prov) = self.expr(arg, env);
                if let Some((pname, want)) = sig.params.get(i)
                    && *want != Ty::Dyn
                    && at != Ty::Dyn
                    && at != *want
                    && !(at == Ty::Int && *want == Ty::Float)
                    && !(at == Ty::Bool && *want == Ty::Int)
                {
                    self.out.push(TypeFinding {
                        line: e.line,
                        span: e.span,
                        code: "type.argument-contradicts-signature",
                        message: format!(
                            "`{name}` wants {} for `{pname}` (line {}), but this passes {}{}.",
                            want.name(),
                            sig.line,
                            at.name(),
                            prov_clause(&prov),
                        ),
                    });
                }
            }
            if args.len() < sig.n_required || args.len() > sig.n_params {
                // Arity is a compile error already; no advisory duplicate.
            }
            return (sig.ret.clone(), None);
        }
        // Builtins the derivations lean on.
        let ret = match name {
            "input" | crate::parser::ERROR_TEXT => Ty::Str,
            "str" => Ty::Str,
            "int" => Ty::Int,
            "float" | "read_temperature" => Ty::Float,
            "bool" => Ty::Bool,
            "len" => {
                if let Some(arg) = args.first() {
                    let (t, prov) = self.expr(arg, env);
                    if matches!(t, Ty::Int | Ty::Float | Ty::Bool | Ty::NoneT) {
                        self.out.push(TypeFinding {
                            line: e.line,
                            span: e.span,
                            code: "type.len-of-single-value",
                            message: single_value_message(
                                &prov,
                                &t,
                                "and len() counts the items in a group — a single value \
                                 isn't a group",
                            ),
                        });
                    }
                }
                return (Ty::Int, None);
            }
            // The kinds are names resolved at compile time, not values.
            "isinstance" => {
                if let Some(x) = args.first() {
                    self.expr(x, env);
                }
                return (Ty::Bool, None);
            }
            "range" => Ty::Dyn,
            "abs" | "round" | "sum" | "min" | "max" => Ty::Dyn,
            "sorted" | "list" => Ty::List(Box::new(Ty::Dyn)),
            "set" | "frozenset" => Ty::Set,
            "tuple" => Ty::Tuple,
            "dict" => Ty::Dict,
            "print" => Ty::NoneT,
            _ => Ty::Dyn,
        };
        for a in args {
            self.expr(a, env);
        }
        (ret, None)
    }
}

/// `robot` in `robot.tilt()`: a host module, unless the program shadows the
/// name with a variable of its own.
fn host_module(
    obj: &Expr,
    env: &HashMap<String, Fact>,
) -> Option<&'static crate::hostmod::HostModule> {
    match &obj.kind {
        ExprKind::Name(m) if !env.contains_key(m) => crate::hostmod::module(m),
        _ => None,
    }
}

/// The lattice type of a value crossing the host boundary.
fn host_ty(t: crate::hostmod::HostTy) -> Ty {
    use crate::hostmod::HostTy;
    match t {
        HostTy::Int => Ty::Int,
        HostTy::Float => Ty::Float,
        HostTy::Bool => Ty::Bool,
        HostTy::None => Ty::NoneT,
        HostTy::Handler => Ty::Func,
    }
}

impl Checker {
    /// `robot.set_motor(l, r)`: the table is the signature. A number
    /// parameter given text, None or a collection is the same mistake as a
    /// user function's contradicted annotation, said the same way. Ints,
    /// floats and bools are all numbers here: the host converts between them.
    fn host_call(
        &mut self,
        e: &Expr,
        hm: &crate::hostmod::HostModule,
        hf: &crate::hostmod::HostFn,
        args: &[Expr],
        env: &mut HashMap<String, Fact>,
    ) -> (Ty, Option<Fact>) {
        use crate::hostmod::HostTy;
        for (i, arg) in args.iter().enumerate() {
            let (at, prov) = self.expr(arg, env);
            let Some((pname, want)) = hf.params.get(i) else {
                continue; // arity is a compile error already
            };
            let wants_number = matches!(want, HostTy::Int | HostTy::Float | HostTy::Bool);
            if wants_number && !at.numeric() && at != Ty::Dyn && at != Ty::Func && at != Ty::Class {
                self.out.push(TypeFinding {
                    line: e.line,
                    span: e.span,
                    code: "type.argument-contradicts-signature",
                    message: format!(
                        "`{}.{}` wants {} for `{pname}`, but this passes {}{}.",
                        hm.name,
                        hf.name,
                        host_ty(*want).name(),
                        at.name(),
                        prov_clause(&prov),
                    ),
                });
            }
        }
        (host_ty(hf.ret), None)
    }
}

/// The line of the first `return <value>` anywhere in the body, if any.
fn first_value_return(stmts: &[Stmt]) -> Option<usize> {
    for s in stmts {
        match &s.kind {
            StmtKind::Return(Some(_)) => return Some(s.line),
            _ => {
                let mut found = None;
                for_each_child_block(s, |b, _| {
                    if found.is_none() {
                        found = first_value_return(b);
                    }
                });
                if found.is_some() {
                    return found;
                }
            }
        }
    }
    None
}

/// The line of the first bare `return` (no value) anywhere in the body.
fn first_bare_return(stmts: &[Stmt]) -> Option<usize> {
    for s in stmts {
        match &s.kind {
            StmtKind::Return(None) => return Some(s.line),
            _ => {
                let mut found = None;
                for_each_child_block(s, |b, _| {
                    if found.is_none() {
                        found = first_bare_return(b);
                    }
                });
                if found.is_some() {
                    return found;
                }
            }
        }
    }
    None
}

/// Whether every path through `stmts` ends in a `return`: the last statement
/// is a return, or an if/elif/else whose every arm definitely returns.
/// Loops never count (they may run zero times) — conservative on purpose.
/// Can control "fall off the end" of these statements — Python folklore for
/// reaching the implicit `return None` (mypy reports it as "Missing return
/// statement"; the JLS calls the concept "completes normally"). False when
/// the last statement returns on every path, or when some statement
/// diverges (a `while True:` with no `break` of its own never finishes, so
/// nothing after it runs; the internal never/bottom). Only the
/// literal-`True` spelling counts as diverging: a truthy-but-computed
/// condition stays conservative, which can only report falling-off where
/// we always did, never accept less.
fn falls_off_the_end(stmts: &[Stmt]) -> bool {
    if stmts.iter().any(diverges) {
        return false;
    }
    match stmts.last().map(|s| &s.kind) {
        Some(StmtKind::Return(_)) => false,
        Some(StmtKind::If {
            body,
            elifs,
            else_body,
            ..
        }) => {
            let Some(else_body) = else_body else {
                return true;
            };
            falls_off_the_end(body)
                || elifs.iter().any(|(_, b)| falls_off_the_end(b))
                || falls_off_the_end(else_body)
        }
        Some(StmtKind::Try {
            body,
            handlers,
            else_body,
        }) => {
            handlers.iter().any(|h| falls_off_the_end(&h.body))
                || (falls_off_the_end(body) && falls_off_the_end(else_body))
        }
        Some(StmtKind::TryFinally { body, finally }) => {
            falls_off_the_end(body) && !finally.iter().any(diverges)
        }
        _ => true,
    }
}

/// `while True:` whose body has no `break` bound to it. Any `return` inside
/// is fine — that path returns a value; the point is only that control never
/// reaches the statement after the loop. A `raise` diverges too.
pub(crate) fn diverges(s: &Stmt) -> bool {
    if matches!(s.kind, StmtKind::Raise { .. } | StmtKind::Reraise) {
        return true;
    }
    if let StmtKind::While { cond, body } = &s.kind
        && matches!(cond.kind, ExprKind::Bool(true))
    {
        return !has_own_break(body);
    }
    false
}

/// A `break` that would exit THIS loop: don't descend into nested loops
/// (their breaks bind to them), do descend into `if` arms.
fn has_own_break(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| match &s.kind {
        StmtKind::Break => true,
        StmtKind::If {
            body,
            elifs,
            else_body,
            ..
        } => {
            has_own_break(body)
                || elifs.iter().any(|(_, b)| has_own_break(b))
                || else_body.as_deref().is_some_and(has_own_break)
        }
        StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
            s.try_blocks().into_iter().any(|b| has_own_break(b))
        }
        _ => false,
    })
}

fn num_join(a: &Ty, b: &Ty) -> Ty {
    if *a == Ty::Float || *b == Ty::Float {
        Ty::Float
    } else {
        Ty::Int
    }
}

/// Join branch outcomes into `env`: agreement keeps the fact, disagreement
/// becomes Dyn (silent — the phase-C question).
fn join_into(env: &mut HashMap<String, Fact>, outcomes: &[HashMap<String, Fact>]) {
    let mut names: Vec<&String> = outcomes.iter().flat_map(|o| o.keys()).collect();
    names.sort();
    names.dedup();
    let mut joined: HashMap<String, Fact> = HashMap::new();
    for name in names {
        let facts: Vec<Option<&Fact>> = outcomes.iter().map(|o| o.get(name)).collect();
        let Some(Some(first)) = facts.first() else {
            continue;
        };
        let mut fact = (*first).clone();
        for f in facts.iter().skip(1) {
            match f {
                Some(f) if f.ty == fact.ty => {}
                _ => fact.ty = Ty::Dyn,
            }
        }
        joined.insert(name.clone(), fact);
    }
    *env = joined;
}

/// The ledger clause: " — line N assigned it …" when we know, empty when
/// we don't. Keeps every message honest about what it can actually cite.
fn prov_clause(p: &Option<Fact>) -> String {
    match p {
        Some(f) => format!(" (line {} {})", f.line, f.why),
        None => String::new(),
    }
}

/// TYPE_ERROR_MESSAGES.md, "`score = 42` then `score[0]`": name what the
/// value IS and where it became that, then the consequence.
fn single_value_message(p: &Option<Fact>, ty: &Ty, consequence: &str) -> String {
    match p {
        Some(f) => format!(
            "{} holds one value — {} (line {}) — {consequence}.",
            f.name_or("this"),
            ty.name(),
            f.line
        ),
        None => format!("this is {}, one single value, {consequence}.", ty.name()),
    }
}

/// TYPE_ERROR_MESSAGES.md, "`age = \"12\"` then `age + 1`": at the `+`,
/// ALSO pointing at the line that made it text.
fn str_plus_number_message(p: &Option<Fact>) -> String {
    match p {
        Some(f) => format!(
            "{} holds text, not a number, so a number can't be added to it. Line {} {}.",
            f.name_or("this"),
            f.line,
            f.why
        ),
        None => "this adds a number to text, and there's no way to do that — quotes make \
                 text. int(...) turns text that looks like a number into one"
            .to_string(),
    }
}

/// TYPE_ERROR_MESSAGES.md, "`\"hello world\" - \"world\"`": the expectation is
/// reasonable (`+` joins text), so the message says why THIS one can't work.
fn str_in_arithmetic_message(op: BinOp, p: &Option<Fact>, text_on_left: bool) -> String {
    let op = op.base(); // an in-place form computes its base operator
    // `"..." % x` is Python's old formatting trick, not arithmetic — a
    // student who wrote it meant formatting, and the subset's answer is
    // f-strings. (The feature-probe doc pins this wording.)
    if matches!(op, BinOp::Mod) && text_on_left {
        return "`%` after text is Python's old way of filling in values, which this \
                subset doesn't have — write an f-string instead: f\"...{value}...\""
            .to_string();
    }
    let cannot = match op {
        BinOp::Sub => "take one piece of text away from another",
        BinOp::Div | BinOp::FloorDiv => "divide text",
        BinOp::Mod => "take the remainder of text",
        BinOp::Pow => "raise text to a power",
        _ => "do this arithmetic on text",
    };
    match p {
        Some(f) => format!(
            "`+` joins text together, but there's no way to {cannot}. {} holds text — \
             line {} {}.",
            f.name_or("this"),
            f.line,
            f.why
        ),
        None => format!("`+` joins text together, but there's no way to {cannot}."),
    }
}

/// An operand as the student wrote it, when it is short and plain: `12`,
/// `-3.5`, `inches(3)`, `robot.distance(0)`, `robot.Tilt.FLIPPED`. For
/// messages about a value that has no name.
fn operand_text(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Int(n) => Some(n.to_string()),
        ExprKind::Float(f) => Some(f.to_string()),
        ExprKind::Name(n) => Some(written(n)),
        ExprKind::Unary(_, x) => operand_text(x).map(|t| format!("-{t}")),
        ExprKind::Call(f, args) => {
            let args: Option<Vec<String>> = args.iter().map(operand_text).collect();
            Some(format!("{}({})", written(f), args?.join(", ")))
        }
        ExprKind::Attr(..) => dotted(e).map(|d| written(&d)),
        _ => None,
    }
}

/// A spliced name as the student wrote it: `units.inches` was `inches`
/// (units are imported by name); `robot.distance` is written that way.
fn written(name: &str) -> String {
    name.strip_prefix("units.").unwrap_or(name).to_string()
}

/// `robot.Tilt.FLIPPED` as written, for the ledger.
fn dotted(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Name(n) => Some(n.clone()),
        ExprKind::Attr(o, a) => Some(format!("{}.{a}", dotted(o)?)),
        _ => None,
    }
}

impl Checker {
    /// docs/UNITS.md, step 4: a distance, angle or duration meeting a plain
    /// number or a different kind of unit. None when neither side is a unit,
    /// or the combination is fine and the general rules apply.
    fn unit_rule(
        &mut self,
        e: &Expr,
        op: BinOp,
        (ta, pa): (&Ty, &Option<Fact>),
        (tb, pb): (&Ty, &Option<Fact>),
        (xa, xb): (Option<String>, Option<String>),
    ) -> Option<(Ty, Option<Fact>)> {
        let base = op.base();
        let compare = matches!(base, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        let equal = matches!(base, BinOp::Eq | BinOp::Ne);
        let add = matches!(base, BinOp::Add | BinOp::Sub);
        let result = |t: Ty| if compare || equal { Ty::Bool } else { t };
        let who = |p: &Option<Fact>, text: &Option<String>| match (p, text) {
            (Some(f), _) if !f.name.is_empty() => format!("`{}`", f.name),
            (_, Some(t)) => format!("`{t}`"),
            _ => "this".to_string(),
        };
        let mut push = |code: &'static str, message: String| {
            self.out.push(TypeFinding {
                line: e.line,
                span: e.span,
                code,
                message,
            })
        };
        match (ta, tb) {
            (Ty::Unit(d1, u1), Ty::Unit(d2, _)) => {
                if d1 != d2 && (add || compare || equal) {
                    let doing = match base {
                        BinOp::Add => "added",
                        BinOp::Sub => "taken from each other",
                        _ => "compared",
                    };
                    push(
                        "type.unit-mismatch",
                        format!(
                            "{} is {}{} and {} is {}{}: {} and {} can't be {doing}.",
                            who(pa, &xa),
                            d1.noun(),
                            prov_clause(pa),
                            who(pb, &xb),
                            d2.noun(),
                            prov_clause(pb),
                            d1.plural(),
                            d2.plural(),
                        ),
                    );
                    return Some((result(Ty::Dyn), None));
                }
                if matches!(base, BinOp::Mul) {
                    push(
                        "type.unit-times-unit",
                        format!(
                            "multiplying two {} would make an area, which isn't a unit here yet: multiply {} by a plain number, like {} * 2.",
                            d1.plural(),
                            d1.noun(),
                            pa.as_ref()
                                .map(|f| f.name.clone())
                                .filter(|n| !n.is_empty())
                                .unwrap_or("d".into()),
                        ),
                    );
                    return Some((Ty::Dyn, None));
                }
                if add || compare || equal {
                    return Some((result(Ty::Unit(*d1, u1.clone())), None));
                }
                Some((Ty::Dyn, None))
            }
            (Ty::Unit(d, u), n) | (n, Ty::Unit(d, u)) if n.numeric() => {
                let unit_left = matches!(ta, Ty::Unit(..));
                let (up, utext, np, ntext) = if unit_left {
                    (pa, &xa, pb, &xb)
                } else {
                    (pb, &xb, pa, &xa)
                };
                let number = match (ntext, np) {
                    (Some(t), _) => t.clone(),
                    (None, Some(f)) if !f.name.is_empty() => format!("`{}`", f.name),
                    _ => "that number".into(),
                };
                let inside = match (ntext, np) {
                    (Some(t), _) => t.clone(),
                    (None, Some(f)) if !f.name.is_empty() => f.name.clone(),
                    _ => "12".into(),
                };
                let like = format!("{u}({inside})");
                if add || compare {
                    let can_t = match base {
                        BinOp::Add => "added to it",
                        BinOp::Sub => "taken from it",
                        _ => "compared with it: there's no saying which is bigger",
                    };
                    push(
                        "type.unit-and-number",
                        format!(
                            "{} is {}{}, and {number} is a plain number, so it can't be {can_t}. Say which unit {number} is, like {like}.",
                            who(up, utext),
                            d.noun(),
                            prov_clause(up),
                        ),
                    );
                    return Some((result(Ty::Dyn), None));
                }
                if equal {
                    push(
                        "type.unit-equals-number",
                        format!(
                            "{} is {}{}, so it is never equal to the plain number {number}: Python would just answer False. Say which unit {number} is, like {like}.",
                            who(up, utext),
                            d.noun(),
                            prov_clause(up),
                        ),
                    );
                    return Some((Ty::Bool, None));
                }
                if matches!(base, BinOp::Mul) && unit_left {
                    return Some((Ty::Unit(*d, u.clone()), None));
                }
                Some((Ty::Dyn, None))
            }
            (Ty::Unit(..), _) | (_, Ty::Unit(..)) => Some((result(Ty::Dyn), None)),
            _ => None,
        }
    }
}

/// A short phrase for WHY an assignment made a name its type — the ledger
/// entry later messages cite.
fn describe_value(value: &Expr, ty: &Ty) -> String {
    match &value.kind {
        ExprKind::Str(s) if s.len() <= 12 => {
            format!("put quotes around `{s}`, and quotes make text")
        }
        ExprKind::Str(_) => "gave it text (quotes make text)".into(),
        ExprKind::Int(n) => format!("gave it {n}, a whole number"),
        ExprKind::Float(_) => "gave it a decimal number".into(),
        ExprKind::Call(n, _) if n == "input" => {
            "gave it input(), and everything typed in arrives as text".into()
        }
        ExprKind::Call(n, _) => format!("assigned it {}(...)", written(n)),
        ExprKind::MethodCall(obj, m, _) if dotted(obj).is_some() => {
            format!("assigned it {}.{m}(...)", dotted(obj).unwrap_or_default())
        }
        ExprKind::Attr(..) if dotted(value).is_some() => {
            format!("assigned it {}", dotted(value).unwrap_or_default())
        }
        ExprKind::List(_) => "assigned it a list".into(),
        _ => format!("made it {}", ty.name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn findings(src: &str) -> Vec<TypeFinding> {
        let toks = crate::lexer::lex(src).expect("lex");
        let stmts = crate::parser::parse(&toks).expect("parse");
        let stmts = crate::hoist::hoist_nested_functions(stmts, src).expect("hoist");
        type_findings(&stmts)
    }

    /// docs/UNITS.md, step 4: the checker knows units from units.py and
    /// robot.py, and names the missing unit in the student's terms.
    #[test]
    fn units_meeting_numbers_or_other_units_are_named() {
        let one = |src: &str| {
            let f = findings(src);
            assert_eq!(f.len(), 1, "{src}: {f:?}");
            (f[0].code, f[0].message.clone())
        };
        let (code, msg) = one("from units import inches\nd = inches(12)\nprint(d < 12)\n");
        assert_eq!(code, "type.unit-and-number");
        assert_eq!(
            msg,
            "`d` is a distance (line 2 assigned it inches(...)), and 12 is a plain number, so it \
             can't be compared with it: there's no saying which is bigger. Say which unit 12 is, \
             like inches(12)."
        );
        let (code, msg) = one("from units import inches\nprint(inches(12) == 12)\n");
        assert_eq!(code, "type.unit-equals-number");
        assert!(
            msg.starts_with(
                "`inches(12)` is a distance, so it is never equal to the plain number 12"
            ),
            "{msg}"
        );
        let (code, msg) =
            one("from units import inches, degrees\nd = inches(3)\na = degrees(4)\nprint(d + a)\n");
        assert_eq!(code, "type.unit-mismatch");
        assert!(
            msg.ends_with("distances and angles can't be added."),
            "{msg}"
        );
        let (code, _) = one("from units import inches\nd = inches(3)\nprint(d * d)\n");
        assert_eq!(code, "type.unit-times-unit");
        // A robot reading suggests the unit the robot reports in.
        let (code, msg) = one("import robot\nif robot.distance(0) < 200:\n    robot.stop()\n");
        assert_eq!(code, "type.unit-and-number");
        assert!(
            msg.starts_with("`robot.distance(0)` is a distance"),
            "{msg}"
        );
        assert!(msg.ends_with("like mm(200)."), "{msg}");
        // An aliased import and an annotation the checker can't read keep the unit.
        let (_, msg) = one(
            "from units import mm as millimetres\nd: Distance = millimetres(5)\nprint(d + 1)\n",
        );
        assert!(msg.contains("like mm(1)"), "{msg}");
    }

    #[test]
    fn units_used_correctly_are_silent() {
        for src in [
            "from units import inches, mm\nd = inches(12)\nprint(d < mm(400), d + mm(10), d * 2, d == inches(12))\n",
            "import robot\nfrom units import mm\nif robot.distance(0) < mm(200) and robot.tilt() >= robot.Tilt.FLIPPED:\n    robot.stop()\n",
            "import robot\nif robot.tilt_state() == robot.Tilt.FLIPPED or robot.tag_state() == robot.Tag.TAGGED:\n    robot.stop()\n",
            "from units import seconds\nprint(float(seconds(2)) < 3)\n",
        ] {
            assert!(findings(src).is_empty(), "{src}: {:?}", findings(src));
        }
    }

    /// A mistake inside a `+` chain points at the operator where it happens,
    /// as it did when the chain was nested binary nodes.
    #[test]
    fn a_chain_finding_points_at_its_own_plus() {
        // name = "x"; 0123456789...: the second `+` is at byte 23.
        let src = "name = \"x\"\nr = name + name + 5 + name\n";
        let f = findings(src);
        let hit = f
            .iter()
            .find(|f| f.code == "type.str-plus-number")
            .expect("a str + number finding");
        assert_eq!(hit.line, 2);
        let plus = src.match_indices('+').nth(1).unwrap().0;
        assert_eq!(
            hit.span,
            (plus, plus + 1),
            "the second `+`, not the first or last"
        );
    }

    #[test]
    fn the_flagship_derivation_names_the_cause_line() {
        // The message the whole design exists for: the error is at line 2,
        // the CAUSE is line 1, and the message says so.
        let f = findings("age = \"12\"\nnext_year = age + 1\nprint(next_year)\n");
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].code, "type.str-plus-number");
        assert_eq!(f[0].line, 2);
        assert!(f[0].message.contains("Line 1"), "{}", f[0].message);
        assert!(f[0].message.contains("`12`"), "{}", f[0].message);
    }

    #[test]
    fn input_is_the_classic_cause_and_the_ledger_says_so() {
        let f = findings("name = input()\nprint(name + 5)\n");
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].message.contains("arrives as text"), "{}", f[0].message);
    }

    #[test]
    fn every_must_reject_shape_produces_a_finding() {
        for (src, code) in [
            (
                "count: int = \"none yet\"\nprint(count)\n",
                "type.annotation-contradicted",
            ),
            (
                "def area(width: int, height: int) -> int:\n    return width * height\nprint(area(\"3\", 4))\n",
                "type.argument-contradicts-signature",
            ),
            ("total = 5\nprint(total(3))\n", "type.calling-a-value"),
            (
                "score = 42\nprint(score[0])\n",
                "type.indexing-a-single-value",
            ),
            (
                "def double(n: int) -> int:\n    return \"twice \" + str(n)\nprint(double(3))\n",
                "type.return-contradicts-signature",
            ),
            (
                "full = \"hello world\"\nshort = full - \"world\"\nprint(short)\n",
                "type.str-in-arithmetic",
            ),
            ("n = 5\nprint(len(n))\n", "type.len-of-single-value"),
            (
                "n = 5\nfor x in n:\n    print(x)\n",
                "type.for-over-single-value",
            ),
        ] {
            let f = findings(src);
            assert!(
                f.iter().any(|x| x.code == code),
                "expected {code} for {src:?}, got {f:?}"
            );
        }
    }

    #[test]
    fn the_ok_shapes_stay_silent() {
        // The false-positive gate in miniature (the oracle test covers the
        // real files): inference must survive beginner code untouched.
        for src in [
            "x = 5\ny = x + 3\nprint(y)\n",
            "a = 1 + 2.5\nb = 3 * 1.5\nc = 7 / 2\nprint(a)\nprint(b)\nprint(c)\n",
            "total = 0\nfor i in range(5):\n    total = total + i\nprint(total)\n",
            "s = \"\"\nfor i in range(3):\n    s = s + \"ab\"\nprint(s)\n",
            "def area(w: int, h: int) -> int:\n    return w * h\nprint(area(3, 4))\n",
            "def f(n: int) -> float:\n    return n / 2\nprint(f(5))\n",
            "xs = [1, 2, 3]\nprint(xs[0] + 1)\n",
            "name = input()\nprint(\"hi \" + name)\n",
            "x = 5\nif x > 3:\n    y = 1\nelse:\n    y = 2\nprint(y + 1)\n",
        ] {
            let f = findings(src);
            assert!(f.is_empty(), "false positive on {src:?}: {f:?}");
        }
    }

    #[test]
    fn total_functions_every_path_must_return_when_any_does() {
        let f = findings(
            "def label(n: int) -> str:\n    if n > 5:\n        return \"big\"\nprint(label(2))\n",
        );
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].code, "type.missing-return");
        assert!(f[0].message.contains("line 3"), "{}", f[0].message);
        // A bare `return` next to value returns is the same gap.
        let f = findings("def f(n):\n    if n:\n        return 1\n    return\n");
        assert_eq!(f.len(), 1, "{f:?}");
        // Total shapes stay silent: if/else both return; early return then
        // final return; a procedure with no value returns at all; a loop
        // followed by a return.
        for src in [
            "def f(n):\n    if n > 5:\n        return 1\n    else:\n        return 2\n",
            "def f(n):\n    if n > 5:\n        return 1\n    return 2\n",
            "def f(n):\n    print(n)\n",
            "def f(n):\n    if n:\n        return\n    print(n)\n",
            "def f(xs):\n    for x in xs:\n        print(x)\n    return 0\n",
            "def f(n):\n    if n > 5:\n        return 1\n    elif n > 2:\n        return 2\n    else:\n        return 3\n",
        ] {
            let f = findings(src);
            assert!(f.is_empty(), "false positive on {src:?}: {f:?}");
        }
    }

    /// Host-module calls are typed from the host table, so the derivations
    /// reach them like any builtin.
    #[test]
    fn robot_calls_are_typed_from_the_host_table() {
        // (robot.tilt() and robot.distance() are robot.py's Python, an angle
        // and a distance; typing them is docs/UNITS.md step 4.)
        let f = findings("import robot\nx: str = robot.read_line(0)\n");
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].code, "type.annotation-contradicted");
        let f = findings("import robot\nspeed = input()\nrobot.set_motor(speed, 50)\n");
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(
            f[0].message
                .contains("`robot.set_motor` wants a whole number for `left`"),
            "{}",
            f[0].message
        );
        assert!(f[0].message.contains("line 2"), "{}", f[0].message);
        // Numbers of any kind are fine, and so is everything the table types.
        assert!(
            findings("import robot\nrobot.set_motor(50.5, True)\nok: bool = robot.read_line(1)\n")
                .is_empty()
        );
        // A variable named like the module is the variable.
        assert!(findings("robot = 3\nx: str = robot.read_line(0)\n").is_empty());
    }

    #[test]
    fn dyn_stays_honest_and_silent() {
        // A name the pass can't type produces NOTHING — no finding, no guess.
        let f = findings("a, b = 1, 2\nprint(a + \"x\")\n");
        assert!(f.is_empty(), "unpack targets are Dyn in tier 1: {f:?}");
    }
}
