//! Lightweight semantic lints over the parsed AST.
//!
//! All deliberately conservative — a lint that cries wolf is worse than no lint
//! in a K-12 tool. Currently:
//! - `typo_diagnostics` — "did you mean…?" for a call to a function that doesn't
//!   exist but near-misses a known name (`pint(i)` → `print`);
//! - `undefined_name_warnings` — a bare-name read of a variable bound nowhere in
//!   scope (the variable-name complement of the above), over-approximating
//!   "bound" so only genuinely-undefined names flag;
//! - `type_churn_warnings` — a name reused for a different *kind* of value
//!   (`x = 1` … `x = "hi"`), the instrument for the reject-vs-demote decision;
//! - `unused_assignment_warnings` — a function-local set but never read ("you
//!   set `result` but never used it"), scoped to the mainstream-safe subset;
//! - `mutable_default_warnings` — a list/dict/set as a function default arg (the
//!   shared-and-mutated footgun), suggesting the `=None` fix;
//! - `unreachable_code_warnings` — a statement that can never run after a
//!   `return`/`break`/`continue` in the same block;
//! - `shadowed_builtin_warnings` — a variable named after a built-in type/
//!   function (`list = …`), curated to the never-a-good-variable-name set;
//! - `component_clean_warnings` — a stamped component's API def reaching
//!   outside the component (foreign names, un-namespaced selectors or field
//!   keys) — the encapsulation teacher AND the WIT/PXC conversion
//!   precondition (LESSON_PLAYER.md step 5d);
//! - `self_comparison_warnings` — comparing/assigning something to itself
//!   (`x == x`, `x = x`), pure operands only;
//! - `may_form_cycle`, `set_typed_names`, `set_operator_spans` — analysis seams
//!   the backends / IDE consume.

use crate::ast::{BinOp, CompClause, Expr, ExprKind, Stmt, StmtKind, UnOp};
use crate::error::CompileError;
use crate::parser::did_you_mean;
use std::collections::HashMap;
use std::collections::HashSet;

/// A coarse *category* of value for the type-churn lint — NOT a real type, just
/// "what kind of thing" a name currently holds, to spot a name being reused for
/// a genuinely different kind of value (`x = 1` then `x = "hi"`). `Number`
/// deliberately merges int/float/bool: `avg = 0` then `avg = total / n` is a
/// natural numeric progression, not confusing churn, so it must NOT fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LintTy {
    Number,
    Text,
    List,
    Dict,
    Set,
    Tuple,
}

impl LintTy {
    /// The kid-facing noun for a message ("a number", "a list", …).
    fn noun(self) -> &'static str {
        match self {
            LintTy::Number => "a number",
            LintTy::Text => "text (a string)",
            LintTy::List => "a list",
            LintTy::Dict => "a dictionary",
            LintTy::Set => "a set",
            LintTy::Tuple => "a tuple",
        }
    }
}

/// The category of an expression, when it is *knowable* from syntax alone;
/// `None` means "don't know" (a call to a user function, a name, an index —
/// anything dynamic), and an unknown never triggers churn (we only warn when
/// two *known, different* categories collide). Conservative on purpose: a
/// false "unknown" just misses a warning; it never invents one.
fn lint_ty(e: &Expr) -> Option<LintTy> {
    match &e.kind {
        // (f-strings desugar in the parser to str concatenation / `str(...)`
        // calls, so they classify as Text through those arms — no FString
        // node here. Set literals parse as `Call("set", ...)`, handled below.)
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => Some(LintTy::Number),
        ExprKind::Str(_) => Some(LintTy::Text),
        ExprKind::List(_) | ExprKind::ListComp { .. } => Some(LintTy::List),
        ExprKind::Dict(_) | ExprKind::DictComp { .. } => Some(LintTy::Dict),
        ExprKind::SetComp { .. } => Some(LintTy::Set),
        ExprKind::Tuple(_) => Some(LintTy::Tuple),
        // A conditional expression is known-typed only if both branches agree.
        ExprKind::IfExp { then, orelse, .. } => match (lint_ty(then), lint_ty(orelse)) {
            (Some(a), Some(b)) if a == b => Some(a),
            _ => None,
        },
        ExprKind::Unary(UnOp::Neg, inner) => match lint_ty(inner) {
            Some(LintTy::Number) => Some(LintTy::Number),
            _ => None,
        },
        // Arithmetic/comparison over knowable operands stays a number; `+` is
        // overloaded (str/list concat too), so it only stays a number when
        // BOTH sides are known-numbers.
        // A `+` chain: the same rule as `a + b`, step by step.
        ExprKind::Chain(_, parts, _) => {
            let mut acc = lint_ty(&parts[0])?;
            for p in &parts[1..] {
                acc = match (acc, lint_ty(p)?) {
                    (LintTy::Number, LintTy::Number) => LintTy::Number,
                    (LintTy::Text, LintTy::Text) => LintTy::Text,
                    (LintTy::List, LintTy::List) => LintTy::List,
                    _ => return None,
                };
            }
            Some(acc)
        }
        ExprKind::Bin(op, a, b) => match op.base() {
            BinOp::Add | BinOp::IAdd => match (lint_ty(a), lint_ty(b)) {
                (Some(LintTy::Number), Some(LintTy::Number)) => Some(LintTy::Number),
                (Some(LintTy::Text), Some(LintTy::Text)) => Some(LintTy::Text),
                (Some(LintTy::List), Some(LintTy::List)) => Some(LintTy::List),
                _ => None,
            },
            BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::FloorDiv
            | BinOp::Mod
            | BinOp::Pow
            | BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Ge
            | BinOp::Eq
            | BinOp::Ne => Some(LintTy::Number),
            _ => None,
        },
        // The common conversion/measure builtins have a knowable result kind —
        // this is what lets `age = input()` (text) then `age = int(age)`
        // (number) surface, the canonical case the reject-vs-demote decision
        // wants data on (see docs/COMPILER_FRONTIER.md task 3).
        ExprKind::Call(name, _) => match name.as_str() {
            "int" | "float" | "len" | "abs" | "round" | "ord" => Some(LintTy::Number),
            "str" | "input" | "chr" => Some(LintTy::Text),
            "list" | "sorted" => Some(LintTy::List),
            "dict" => Some(LintTy::Dict),
            "set" | "frozenset" => Some(LintTy::Set),
            "tuple" => Some(LintTy::Tuple),
            _ => None,
        },
        _ => None,
    }
}

/// Type-churn warnings: a name reused for a genuinely different *kind* of value
/// within one scope (`x = 1` … `x = "hi"`). Each entry is `(line, message)`,
/// kid-facing. This is a **gentle lint only** — the compiler still runs the
/// program (an unannotated name that churns simply stays on the dynamic path,
/// output identical to CPython). It is the teaching surface *and* the
/// data-collection instrument for the deferred "demote vs. lint vs. reject"
/// policy in `docs/COMPILER_FRONTIER.md` task 3: measuring how often real
/// student code trips it (including the legit `age = int(age)` pattern) is
/// exactly the evidence that decision waits on.
///
/// Each scope (module top level, and every function/method body) is analyzed
/// independently — reusing `x` as a number in one function and text in another
/// is not churn. Within a scope, reassignments inside `if`/`for`/`while` bodies
/// count (they rebind the same name), but `def`/`class` bodies are separate
/// scopes, recursed on their own.
pub fn type_churn_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    churn_scope(stmts, &mut out);
    out.sort_by_key(|(line, _, _)| *line);
    out
}

/// Analyze one scope for churn, then recurse into nested `def`/`class` scopes.
fn churn_scope(stmts: &[Stmt], out: &mut Vec<(usize, (usize, usize), String)>) {
    // name -> (established category, whether we've already warned about it).
    let mut seen: HashMap<String, (LintTy, bool)> = HashMap::new();
    churn_walk(stmts, &mut seen, out);
    // Nested scopes are independent: descend only NEW-scope child blocks with
    // a fresh `seen` (same-scope blocks were handled inside churn_walk).
    for s in stmts {
        for_each_child_block(s, |b, scope| {
            if scope == BlockScope::New {
                churn_scope(b, out);
            }
        });
    }
}

/// Walk the assignments of one scope: same-scope child blocks (if/for/while
/// bodies rebind names in THIS scope) via the shared walker; `def`/`class`
/// bodies are separate scopes, handled by [`churn_scope`].
fn churn_walk(
    stmts: &[Stmt],
    seen: &mut HashMap<String, (LintTy, bool)>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    for s in stmts {
        if let StmtKind::Assign(name, value) | StmtKind::AnnAssign { name, value, .. } = &s.kind
            && let Some(ty) = lint_ty(value)
        {
            match seen.get_mut(name) {
                None => {
                    seen.insert(name.clone(), (ty, false));
                }
                Some((first, warned)) if *first != ty && !*warned => {
                    out.push((
                        s.line,
                        s.span,
                        format!(
                            "'{name}' held {} earlier but is {} here — reusing one \
                                 name for a different kind of value is a common source of \
                                 confusion; a new name is usually clearer",
                            first.noun(),
                            ty.noun()
                        ),
                    ));
                    *warned = true;
                }
                _ => {}
            }
        }
        for_each_child_block(s, |b, scope| {
            if scope == BlockScope::Same {
                churn_walk(b, seen, out);
            }
        });
    }
}

/// "Did you mean…?" diagnostics for calls to unknown, near-miss function names.
/// The known-builtins set comes from the central registry ([`crate::builtins`]),
/// so it can't drift from what codegen/blocks support.
pub fn typo_diagnostics(stmts: &[Stmt]) -> Vec<CompileError> {
    let mut defs: Vec<String> = Vec::new();
    collect_defs(stmts, &mut defs);
    let mut known: Vec<&str> = crate::builtins::names().collect();
    known.extend(defs.iter().map(String::as_str));

    let mut out = Vec::new();
    walk_stmts(stmts, &known, &mut out);
    out
}

/// Names the program defines and can call by bare name: `def`s and classes
/// (constructors), at any nesting.
fn collect_defs(stmts: &[Stmt], defs: &mut Vec<String>) {
    for s in stmts {
        match &s.kind {
            StmtKind::Def { name, .. } | StmtKind::ClassDef { name, .. } => {
                defs.push(name.clone());
            }
            _ => {}
        }
        for_each_child_block(s, |b, _| collect_defs(b, defs));
    }
}

fn walk_stmts(stmts: &[Stmt], known: &[&str], out: &mut Vec<CompileError>) {
    for s in stmts {
        stmt_exprs(s, &mut |e| walk_expr(e, known, out));
        for_each_child_block(s, |b, _| walk_stmts(b, known, out));
    }
}

fn walk_expr(e: &Expr, known: &[&str], out: &mut Vec<CompileError>) {
    if let ExprKind::Call(name, _) = &e.kind
        && !known.contains(&name.as_str())
        && let Some(sugg) = did_you_mean(name, known)
    {
        let message = format!("`{name}` isn't defined — did you mean `{sugg}`?");
        // The parser records the callee name's span on Call nodes, so the
        // editor can squiggle exactly the misspelled name. `(0, 0)` means
        // unset (e.g. a desugared call) — fall back to line-only.
        out.push(
            match e.span {
                (0, 0) => CompileError::at(e.line, message),
                span => CompileError::at_span(e.line, span, message),
            }
            .with_kind(crate::error::ErrorKind::Name),
        );
    }
    each_child_expr(e, &mut |c| walk_expr(c, known, out));
}

// --- cycle-freedom analysis ------------------------------------------------
//
// Plain reference counting frees everything *except* reference cycles. A cycle
// needs an already-built heap container to be mutated so it (transitively) holds
// a reference reaching back to itself — pure construction (literals,
// comprehensions) can't do it, and storing a scalar (number/bool/string, none of
// which hold references) can't either. So we soundly over-approximate: the
// program "may form a cycle" if it ever mutates a container (`append`/`insert`/
// `extend`, subscript-set, attribute-set) with a value that isn't provably
// cycle-safe. A `false` result is a guarantee — plain RC is leak-complete — and
// is the seam for a `--no-mutation` fast path / cycle collector (see
// MEMORY_MANAGEMENT.md).

/// Whether the program could create a reference cycle (and thus leak under RC).
/// Sound and conservative; `false` means provably cycle-free.
pub fn may_form_cycle(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_may_cycle)
}

/// A value that can't (transitively) hold a reference: numbers, bools, strings,
/// None, and arithmetic over them. A `Name` is unknown (could be a container), so
/// it's conservatively unsafe.
fn expr_is_cycle_safe(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::NoneLit => true,
        ExprKind::Unary(_, x) => expr_is_cycle_safe(x),
        ExprKind::Bin(_, a, b) => expr_is_cycle_safe(a) && expr_is_cycle_safe(b),
        ExprKind::Chain(_, parts, _) => parts.iter().all(expr_is_cycle_safe),
        _ => false,
    }
}

fn stmt_may_cycle(s: &Stmt) -> bool {
    let block = |b: &[Stmt]| b.iter().any(stmt_may_cycle);
    match &s.kind {
        StmtKind::Expr(e) => expr_may_cycle(e),
        StmtKind::Assign(_, e)
        | StmtKind::AnnAssign { value: e, .. }
        | StmtKind::Return(Some(e))
        | StmtKind::Raise { message: e, .. } => expr_may_cycle(e),
        // Storing a non-scalar into a container/attribute is the cycle source.
        StmtKind::SetIndex { value, .. } | StmtKind::SetAttr { value, .. } => {
            !expr_is_cycle_safe(value)
        }
        StmtKind::If {
            cond,
            body,
            elifs,
            else_body,
        } => {
            expr_may_cycle(cond)
                || block(body)
                || elifs.iter().any(|(c, b)| expr_may_cycle(c) || block(b))
                || else_body.as_deref().is_some_and(block)
        }
        StmtKind::While { cond, body } => expr_may_cycle(cond) || block(body),
        StmtKind::For { body, .. }
        | StmtKind::ForEach { body, .. }
        | StmtKind::Def { body, .. } => block(body),
        StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue => false,
        // ClassDef (mutable attributes), tuple-unpacking, and anything else: be
        // conservative and assume a cycle is possible.
        _ => true,
    }
}

fn expr_may_cycle(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::MethodCall(obj, m, args) => {
            (matches!(m.as_str(), "append" | "insert" | "extend")
                && args.iter().any(|a| !expr_is_cycle_safe(a)))
                || expr_may_cycle(obj)
                || args.iter().any(expr_may_cycle)
        }
        ExprKind::Bin(_, a, b) => expr_may_cycle(a) || expr_may_cycle(b),
        ExprKind::Chain(_, parts, _) => parts.iter().any(expr_may_cycle),
        ExprKind::Unary(_, x) => expr_may_cycle(x),
        ExprKind::Index(o, i) => expr_may_cycle(o) || expr_may_cycle(i),
        ExprKind::Call(_, args) => args.iter().any(expr_may_cycle),
        ExprKind::List(items) => items.iter().any(expr_may_cycle),
        ExprKind::Dict(pairs) => pairs
            .iter()
            .any(|(k, v)| expr_may_cycle(k) || expr_may_cycle(v)),
        ExprKind::ListComp { element, clauses } => {
            expr_may_cycle(element) || clauses_may_cycle(clauses)
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => expr_may_cycle(key) || expr_may_cycle(value) || clauses_may_cycle(clauses),
        ExprKind::SetComp { element, clauses } => {
            expr_may_cycle(element) || clauses_may_cycle(clauses)
        }
        ExprKind::IfExp { cond, then, orelse } => {
            expr_may_cycle(cond) || expr_may_cycle(then) || expr_may_cycle(orelse)
        }
        _ => false,
    }
}

fn clauses_may_cycle(clauses: &[CompClause]) -> bool {
    clauses.iter().any(|c| match c {
        CompClause::For { iter, .. } => expr_may_cycle(iter),
        CompClause::If(e) => expr_may_cycle(e),
    })
}

// --- set-type inference (for IDE glyph display) ----------------------------
//
// `&`/`|`/`-`/`^` are *also* the int bitwise / subtraction operators, so the IDE
// may only render them as set-theory glyphs (∩ ∪ ∖ ∆) when both operands are
// sets. Deciding that needs to know which *names* hold sets — which this infers.
// Flow-insensitive: a name assigned a set anywhere counts as a set everywhere.
// That's deliberately loose (a display hint, never a correctness gate) and keeps
// the analysis a simple fixed point.

/// Names that are bound to a set somewhere in the program. See
/// `acornstem-ide/SET_NOTATION_SPEC.md` (Part 2).
pub fn set_typed_names(stmts: &[Stmt]) -> Vec<String> {
    let mut out: Vec<String> = infer_set_names(stmts).into_iter().collect();
    out.sort();
    out
}

/// Names that hold strings, by the same fixed-point scheme as
/// [`infer_set_names`]: seeded from string literals and string-returning
/// builtins, then propagated through assignment and `+` (concatenation) until
/// nothing new is learned. Deliberately an UNDER-approximation — a miss only
/// means the blocks decompiler renders a `+` as the numeric block instead of
/// "join text", never wrong code.
pub(crate) fn str_typed_names(stmts: &[Stmt]) -> HashSet<String> {
    let mut assigns: Vec<(String, &Expr)> = Vec::new();
    let mut seen = HashSet::new(); // unused set-seed slot; reuse the collector
    collect_assigns(stmts, &mut assigns, &mut seen);
    let mut strs: HashSet<String> = HashSet::new();
    loop {
        let mut changed = false;
        for (name, rhs) in &assigns {
            if !strs.contains(name) && is_str_expr(rhs, &strs) {
                strs.insert(name.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    strs
}

/// Whether `e` is string-valued, given the names already known to be strings.
/// Conservative: only shapes that are certainly strings count.
pub(crate) fn is_str_expr(e: &Expr, strs: &HashSet<String>) -> bool {
    match &e.kind {
        ExprKind::Str(_) => true,
        ExprKind::Name(n) => strs.contains(n),
        // Concatenation: `+` with a known-string side is string-valued (with a
        // non-string other side it would be a runtime error, not a number).
        ExprKind::Bin(BinOp::Add | BinOp::IAdd, a, b) => {
            is_str_expr(a, strs) || is_str_expr(b, strs)
        }
        ExprKind::Chain(BinOp::Add, parts, _) => parts.iter().any(|p| is_str_expr(p, strs)),
        // Builtins that return strings.
        ExprKind::Call(name, _) => {
            matches!(
                name.as_str(),
                "str" | "repr" | "input" | "chr" | "get_value" | "get_field"
            )
        }
        // String methods that return strings, on a string receiver.
        ExprKind::MethodCall(obj, method, _) => {
            is_str_expr(obj, strs)
                && matches!(
                    method.as_str(),
                    "upper"
                        | "lower"
                        | "strip"
                        | "lstrip"
                        | "rstrip"
                        | "replace"
                        | "title"
                        | "capitalize"
                        | "swapcase"
                        | "zfill"
                        | "center"
                        | "ljust"
                        | "rjust"
                        | "format"
                        | "join"
                )
        }
        _ => false,
    }
}

/// The fixed-point set-name inference shared by `set_typed_names` and
/// `set_operator_spans`. `c = a & b` only resolves once a and b are known, so we
/// iterate until nothing new is learned (bounded by the number of names).
fn infer_set_names(stmts: &[Stmt]) -> HashSet<String> {
    let mut assigns: Vec<(String, &Expr)> = Vec::new();
    let mut sets: HashSet<String> = HashSet::new();
    collect_assigns(stmts, &mut assigns, &mut sets);
    loop {
        let mut changed = false;
        for (name, rhs) in &assigns {
            if !sets.contains(name) && is_set_expr(rhs, &sets) {
                sets.insert(name.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    sets
}

/// Byte spans of the `& | - ^` operators that are *set* operations (both
/// operands are sets), so the IDE can render exactly those as set-theory glyphs
/// (∩ ∪ ∖ ∆) — leaving int bitwise / subtraction alone. Because this works on
/// the real AST, it is precedence- and parenthesis-correct: `(A | B) & C`, a
/// `set(...)` result, or nested set ops all classify properly. See
/// `acornstem-ide/SET_NOTATION_SPEC.md` (Part 2). Spans are `[start, end)` byte
/// offsets into the source.
/// Spans of the `and` / `or` operators that mean logical ∧ / ∨, for the
/// IDE's notation views. Two ways to qualify: being in a condition's place
/// (an `if`/`elif`/`while` test, the operand of `not`, a comprehension's
/// `if`, a conditional expression's test), where only the truth of the
/// result is used; or having two sides that are both conditions
/// (comparisons, `not …`, True/False, isinstance/all/any, and/or of those),
/// where the result is True or False anyway. Left out: a value-returning use
/// such as `x = a or default`, where the view keeps the Python word.
pub fn logic_operator_spans(stmts: &[Stmt]) -> Vec<crate::ast::Span> {
    fn is_condition(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Bool(_) => true,
            ExprKind::Unary(crate::ast::UnOp::Not, _) => true,
            ExprKind::Bin(op, a, b) => match op {
                BinOp::Lt
                | BinOp::Le
                | BinOp::Gt
                | BinOp::Ge
                | BinOp::Eq
                | BinOp::Ne
                | BinOp::Is
                | BinOp::IsNot
                | BinOp::In
                | BinOp::NotIn => true,
                BinOp::And | BinOp::Or => is_condition(a) && is_condition(b),
                _ => false,
            },
            ExprKind::Call(f, _) => matches!(f.as_str(), "isinstance" | "all" | "any"),
            _ => false,
        }
    }
    /// `e` is in a condition's place: its and/or are logic whatever their
    /// operands.
    fn cond(e: &Expr, out: &mut Vec<crate::ast::Span>) {
        match &e.kind {
            ExprKind::Bin(BinOp::And | BinOp::Or, a, b) => {
                out.push(e.span);
                cond(a, out);
                cond(b, out);
            }
            ExprKind::Unary(crate::ast::UnOp::Not, x) => cond(x, out),
            _ => walk(e, out),
        }
    }
    fn walk(e: &Expr, out: &mut Vec<crate::ast::Span>) {
        if let ExprKind::Bin(BinOp::And | BinOp::Or, a, b) = &e.kind
            && is_condition(a)
            && is_condition(b)
        {
            out.push(e.span);
        }
        match &e.kind {
            ExprKind::Unary(crate::ast::UnOp::Not, x) => cond(x, out),
            ExprKind::IfExp { cond: c, .. } => cond(c, out),
            ExprKind::ListComp { clauses, .. }
            | ExprKind::SetComp { clauses, .. }
            | ExprKind::DictComp { clauses, .. } => {
                for cl in clauses {
                    if let crate::ast::CompClause::If(c) = cl {
                        cond(c, out);
                    }
                }
            }
            _ => {}
        }
        each_child_expr(e, &mut |c| walk(c, out));
    }
    fn stmts_walk(stmts: &[Stmt], out: &mut Vec<crate::ast::Span>) {
        for s in stmts {
            match &s.kind {
                StmtKind::If { cond: c, elifs, .. } => {
                    cond(c, out);
                    for (c, _) in elifs {
                        cond(c, out);
                    }
                }
                StmtKind::While { cond: c, .. } => cond(c, out),
                _ => {}
            }
            stmt_exprs(s, &mut |e| walk(e, out));
            for_each_child_block(s, |b, _| stmts_walk(b, out));
        }
    }
    let mut out = Vec::new();
    stmts_walk(stmts, &mut out);
    out.sort_unstable();
    out.dedup();
    out
}

pub fn set_operator_spans(stmts: &[Stmt]) -> Vec<crate::ast::Span> {
    let sets = infer_set_names(stmts);
    let mut out: Vec<crate::ast::Span> = Vec::new();
    spans_in_stmts(stmts, &sets, &mut out);
    out.sort_unstable(); // source order (tree walk visits outer-then-inner)
    out
}

fn spans_in_stmts(stmts: &[Stmt], sets: &HashSet<String>, out: &mut Vec<crate::ast::Span>) {
    for s in stmts {
        stmt_exprs(s, &mut |e| spans_in_expr(e, sets, out));
        for_each_child_block(s, |b, _| spans_in_stmts(b, sets, out));
    }
}

fn spans_in_expr(e: &Expr, sets: &HashSet<String>, out: &mut Vec<crate::ast::Span>) {
    if let ExprKind::Bin(op, a, b) = &e.kind
        && matches!(
            op.base(),
            BinOp::BitOr | BinOp::BitAnd | BinOp::BitXor | BinOp::Sub
        )
        && is_set_expr(a, sets)
        && is_set_expr(b, sets)
    {
        out.push(e.span);
    }
    // Recurse into every child expression.
    match &e.kind {
        ExprKind::Unary(_, x) | ExprKind::Attr(x, _) | ExprKind::Kwarg(_, x) => {
            spans_in_expr(x, sets, out)
        }
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => {
            spans_in_expr(a, sets, out);
            spans_in_expr(b, sets, out);
        }
        ExprKind::Chain(_, parts, _) => {
            for p in parts {
                spans_in_expr(p, sets, out);
            }
        }
        ExprKind::Call(_, args) => {
            for a in args {
                spans_in_expr(a, sets, out);
            }
        }
        ExprKind::MethodCall(recv, _, args) => {
            spans_in_expr(recv, sets, out);
            for a in args {
                spans_in_expr(a, sets, out);
            }
        }
        ExprKind::List(xs) | ExprKind::Tuple(xs) => {
            for x in xs {
                spans_in_expr(x, sets, out);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                spans_in_expr(k, sets, out);
                spans_in_expr(v, sets, out);
            }
        }
        ExprKind::Slice {
            obj,
            start,
            stop,
            step,
        } => {
            spans_in_expr(obj, sets, out);
            for o in [start, stop, step].into_iter().flatten() {
                spans_in_expr(o, sets, out);
            }
        }
        ExprKind::ListComp { element, clauses } => {
            spans_in_expr(element, sets, out);
            spans_in_clauses(clauses, sets, out);
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            spans_in_expr(key, sets, out);
            spans_in_expr(value, sets, out);
            spans_in_clauses(clauses, sets, out);
        }
        ExprKind::SetComp { element, clauses } => {
            spans_in_expr(element, sets, out);
            spans_in_clauses(clauses, sets, out);
        }
        ExprKind::IfExp { cond, then, orelse } => {
            spans_in_expr(cond, sets, out);
            spans_in_expr(then, sets, out);
            spans_in_expr(orelse, sets, out);
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Str(_)
        | ExprKind::Name(_) => {}
    }
}

fn spans_in_clauses(
    clauses: &[CompClause],
    sets: &HashSet<String>,
    out: &mut Vec<crate::ast::Span>,
) {
    for c in clauses {
        match c {
            CompClause::For { iter, .. } => spans_in_expr(iter, sets, out),
            CompClause::If(e) => spans_in_expr(e, sets, out),
        }
    }
}

/// Gather every `name = rhs` assignment (for the fixed point) and seed `sets`
/// with any `name: set = …` annotation (a declared set, regardless of the rhs).
fn collect_assigns<'a>(
    stmts: &'a [Stmt],
    assigns: &mut Vec<(String, &'a Expr)>,
    sets: &mut HashSet<String>,
) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(name, value) => assigns.push((name.clone(), value)),
            StmtKind::AnnAssign { name, ann, value } => {
                if matches!(&ann.kind, ExprKind::Name(n) if n == "set") {
                    sets.insert(name.clone());
                }
                assigns.push((name.clone(), value));
            }
            _ => {}
        }
        for_each_child_block(s, |b, _| collect_assigns(b, assigns, sets));
    }
}

/// Whether `e` evaluates to a set, given the set-typed names known so far. Set
/// literals desugar to `set(...)` in the parser (covered by the `Call("set", …)`
/// arm); a set comprehension is a first-class `SetComp` node.
fn is_set_expr(e: &Expr, sets: &HashSet<String>) -> bool {
    match &e.kind {
        ExprKind::Call(name, _) => name == "set" || name == "frozenset",
        ExprKind::SetComp { .. } => true,
        ExprKind::Name(n) => sets.contains(n),
        ExprKind::Bin(op, a, b)
            if matches!(
                op.base(),
                BinOp::BitOr | BinOp::BitAnd | BinOp::BitXor | BinOp::Sub
            ) =>
        {
            is_set_expr(a, sets) && is_set_expr(b, sets)
        }
        ExprKind::MethodCall(recv, m, _) => {
            matches!(
                m.as_str(),
                "union" | "intersection" | "difference" | "symmetric_difference" | "copy"
            ) && is_set_expr(recv, sets)
        }
        _ => false,
    }
}

/// Undefined-variable warnings: a bare-name READ of a variable that is bound
/// NOWHERE in scope — the complement of the "did you mean…?" *call-name* lint
/// (`typo_diagnostics`), covering value names (a typo'd or never-set variable).
/// Each entry is `(line, message)`, kid-facing, with a "did you mean…?" when
/// the name near-misses one that IS in scope.
///
/// Sound-as-a-lint by **over-approximating "bound"**: a name counts as defined
/// if it is a builtin, a `def`/`class` name, an `import`, a parameter, `self`,
/// or assigned/bound ANYWHERE in the same-or-enclosing scope — including loop
/// vars, unpack targets, and comprehension targets (matching Python's
/// "assigned anywhere → local" rule). So only a name bound *nowhere* is
/// flagged: always a real error, never a false alarm. Deliberately NOT
/// flow-sensitive — a forward / use-before-assignment (`print(x)` then
/// `x = 1`) is not flagged (that harder check invites false positives); this
/// catches the common "never defined at all" case. Type/annotation positions
/// (`x: int`, `-> bool`) are skipped — they name types, not variables.
pub fn undefined_name_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let builtins: HashSet<String> = crate::builtins::names().map(String::from).collect();
    let mut out = Vec::new();
    check_scope_names(stmts, &builtins, &mut out);
    out.sort_by_key(|(line, _, _)| *line);
    out
}

/// Names BOUND at this scope level — through control flow, but NOT into nested
/// `def`/`class` bodies (separate scopes).
fn scope_bindings(stmts: &[Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(name, _) | StmtKind::AnnAssign { name, .. } => {
                out.insert(name.clone());
            }
            StmtKind::For { var, body, .. } | StmtKind::ForEach { var, body, .. } => {
                out.insert(var.clone());
                scope_bindings(body, out);
            }
            StmtKind::While { body, .. } => scope_bindings(body, out),
            StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
                for b in s.try_blocks() {
                    scope_bindings(b, out);
                }
            }
            StmtKind::If {
                body,
                elifs,
                else_body,
                ..
            } => {
                scope_bindings(body, out);
                for (_, b) in elifs {
                    scope_bindings(b, out);
                }
                if let Some(b) = else_body {
                    scope_bindings(b, out);
                }
            }
            StmtKind::UnpackAssign { targets, .. } => {
                for t in targets {
                    if let ExprKind::Name(n) = &t.kind {
                        out.insert(n.clone());
                    }
                }
            }
            // A function's `global x; x = …` binds `x` out here, in the
            // scope enclosing the function (over-approximate for a nested
            // def, which is the safe direction for this lint).
            StmtKind::Def { name, body, .. } => {
                out.insert(name.clone());
                out.extend(crate::hoist::declared_globals(body));
            }
            StmtKind::ClassDef { name, methods, .. } => {
                out.insert(name.clone());
                for m in methods {
                    out.extend(crate::hoist::declared_globals(&m.body));
                }
            }
            // `import m` binds `m`; `from m import x` (parser encoding
            // "m:x") binds `x`; either with ` as y` binds `y`.
            StmtKind::Import(names) => {
                for n in names {
                    out.insert(crate::modules::import_binding(n).to_string());
                }
            }
            _ => {}
        }
    }
}

/// Check one scope's reads against `outer` (enclosing-visible names + builtins)
/// plus this scope's own bindings, then recurse into nested `def`/`class`
/// scopes (each seeing the accumulated outer names — over-approximate, so a
/// closure-style read never false-flags even though we don't model closures).
fn check_scope_names(
    stmts: &[Stmt],
    outer: &HashSet<String>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    let mut allowed = outer.clone();
    scope_bindings(stmts, &mut allowed);
    check_reads(stmts, &allowed, out);
    for s in stmts {
        match &s.kind {
            StmtKind::Def { params, body, .. } => {
                let mut inner = allowed.clone();
                inner.extend(params.iter().cloned());
                check_scope_names(body, &inner, out);
            }
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    let mut inner = allowed.clone();
                    inner.extend(m.params.iter().cloned());
                    check_scope_names(&m.body, &inner, out);
                }
            }
            _ => {}
        }
    }
}

/// Walk one scope's *value-read* positions (through control flow, but not into
/// nested def/class bodies — those recurse as their own scope). Annotation and
/// default-argument positions belonging to nested scopes are skipped;
/// class-var and default expressions evaluate in THIS scope and are checked.
fn check_reads(
    stmts: &[Stmt],
    allowed: &HashSet<String>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(_, value) | StmtKind::AnnAssign { value, .. } => {
                read_expr(value, allowed, out)
            }
            StmtKind::For {
                start,
                end,
                step,
                body,
                ..
            } => {
                read_expr(start, allowed, out);
                read_expr(end, allowed, out);
                read_expr(step, allowed, out);
                check_reads(body, allowed, out);
            }
            StmtKind::ForEach { iterable, body, .. } => {
                read_expr(iterable, allowed, out);
                check_reads(body, allowed, out);
            }
            StmtKind::While { cond, body } => {
                read_expr(cond, allowed, out);
                check_reads(body, allowed, out);
            }
            StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
                for b in s.try_blocks() {
                    check_reads(b, allowed, out);
                }
            }
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => {
                read_expr(cond, allowed, out);
                check_reads(body, allowed, out);
                for (c, b) in elifs {
                    read_expr(c, allowed, out);
                    check_reads(b, allowed, out);
                }
                if let Some(b) = else_body {
                    check_reads(b, allowed, out);
                }
            }
            StmtKind::Return(Some(e)) | StmtKind::Raise { message: e, .. } | StmtKind::Expr(e) => {
                read_expr(e, allowed, out)
            }
            StmtKind::SetIndex {
                target,
                index,
                value,
            } => {
                read_expr(target, allowed, out);
                read_expr(index, allowed, out);
                read_expr(value, allowed, out);
            }
            StmtKind::SetAttr { obj, value, .. } => {
                read_expr(obj, allowed, out);
                read_expr(value, allowed, out);
            }
            StmtKind::UnpackAssign { targets, value } => {
                read_expr(value, allowed, out);
                // A Name target BINDS; an Index/Attr target READS its container.
                for t in targets {
                    if !matches!(t.kind, ExprKind::Name(_)) {
                        read_expr(t, allowed, out);
                    }
                }
            }
            // Class-var values + default-arg exprs evaluate in THIS scope.
            StmtKind::ClassDef { class_vars, .. } => {
                for (_, e) in class_vars {
                    read_expr(e, allowed, out);
                }
            }
            StmtKind::Def { defaults, .. } => {
                for e in defaults {
                    read_expr(e, allowed, out);
                }
            }
            _ => {}
        }
    }
}

/// Check the bare-name reads inside one expression against `allowed`.
fn read_expr(e: &Expr, allowed: &HashSet<String>, out: &mut Vec<(usize, (usize, usize), String)>) {
    match &e.kind {
        ExprKind::Name(n) => {
            if !allowed.contains(n) {
                let cands: Vec<&str> = allowed.iter().map(String::as_str).collect();
                let msg = match did_you_mean(n, &cands) {
                    Some(sugg) => format!("`{n}` isn't defined — did you mean `{sugg}`?"),
                    None => format!(
                        "`{n}` isn't defined yet — set it first (e.g. `{n} = ...`) or check the spelling"
                    ),
                };
                out.push((e.line, e.span, msg));
            }
        }
        ExprKind::Unary(_, x) => read_expr(x, allowed, out),
        ExprKind::Bin(_, a, b) => {
            read_expr(a, allowed, out);
            read_expr(b, allowed, out);
        }
        ExprKind::Chain(_, parts, _) => {
            for p in parts {
                read_expr(p, allowed, out);
            }
        }
        // The callee NAME is owned by the call-name typo lint; only args here.
        ExprKind::Call(_, args) => {
            for a in args {
                read_expr(a, allowed, out);
            }
        }
        ExprKind::Kwarg(_, v) => read_expr(v, allowed, out),
        ExprKind::List(items) | ExprKind::Tuple(items) => {
            for it in items {
                read_expr(it, allowed, out);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                read_expr(k, allowed, out);
                read_expr(v, allowed, out);
            }
        }
        ExprKind::Index(o, i) => {
            read_expr(o, allowed, out);
            read_expr(i, allowed, out);
        }
        ExprKind::Slice {
            obj,
            start,
            stop,
            step,
        } => {
            read_expr(obj, allowed, out);
            for b in [start, stop, step].into_iter().flatten() {
                read_expr(b, allowed, out);
            }
        }
        ExprKind::MethodCall(obj, _, args) => {
            read_expr(obj, allowed, out);
            for a in args {
                read_expr(a, allowed, out);
            }
        }
        ExprKind::Attr(obj, _) => read_expr(obj, allowed, out),
        ExprKind::ListComp { element, clauses } => {
            let inner = comp_allowed(allowed, clauses);
            read_expr(element, &inner, out);
            read_comp_clauses(clauses, &inner, out);
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            let inner = comp_allowed(allowed, clauses);
            read_expr(key, &inner, out);
            read_expr(value, &inner, out);
            read_comp_clauses(clauses, &inner, out);
        }
        ExprKind::SetComp { element, clauses } => {
            let inner = comp_allowed(allowed, clauses);
            read_expr(element, &inner, out);
            read_comp_clauses(clauses, &inner, out);
        }
        ExprKind::IfExp { cond, then, orelse } => {
            read_expr(cond, allowed, out);
            read_expr(then, allowed, out);
            read_expr(orelse, allowed, out);
        }
        // Literals (Int/Float/Bool/Str/None) — nothing to read.
        _ => {}
    }
}

/// `allowed` plus every comprehension `for` target (over-approximate: even the
/// first clause's iter may reference a comp var, which only avoids false
/// positives).
fn comp_allowed(allowed: &HashSet<String>, clauses: &[CompClause]) -> HashSet<String> {
    let mut inner = allowed.clone();
    for c in clauses {
        if let CompClause::For { vars, .. } = c {
            inner.extend(vars.iter().cloned());
        }
    }
    inner
}

fn read_comp_clauses(
    clauses: &[CompClause],
    allowed: &HashSet<String>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    for c in clauses {
        match c {
            CompClause::For { iter, .. } => read_expr(iter, allowed, out),
            CompClause::If(cond) => read_expr(cond, allowed, out),
        }
    }
}

/// Unused-local warnings: a variable assigned inside a function/method but
/// never read anywhere in that function — the "you set `result` but never
/// used it" smell (usually a forgotten `return`/`print`, or a leftover line).
/// `(line, message)`, kid-facing.
///
/// Scoped to the **unimpeachably safe** subset every mainstream linter uses:
/// - only plain `x = …` / `x: T = …` assignments (NOT loop vars, unpack
///   targets, or parameters — an unused loop counter or unpacked half is
///   idiomatic, and a param is part of a signature);
/// - **module/class level is never flagged** (top-level names are, by
///   convention, treated as usable elsewhere — and it's where an intentional
///   discard lives);
/// - "read" is **over-approximated** — reads inside nested `def`/`class` bodies
///   (closures) count, so a used name is never flagged; the worst case is a
///   *missed* warning, never a false alarm;
/// - a `_`-prefixed name is a deliberate throwaway and is skipped;
/// - a name that reads itself (`x = x + 1`) counts as read, so accumulators
///   never fire.
pub fn unused_assignment_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    // Module top level is not a flagging scope; only recurse into functions.
    for s in stmts {
        collect_unused_in_defs(s, &mut out);
    }
    out.sort_by_key(|(line, _, _)| *line);
    out
}

/// Find function/method scopes under `s` and analyze each for unused locals.
fn collect_unused_in_defs(s: &Stmt, out: &mut Vec<(usize, (usize, usize), String)>) {
    match &s.kind {
        StmtKind::Def { params, body, .. } => analyze_fn_unused(body, params, out),
        StmtKind::ClassDef { methods, .. } => {
            for m in methods {
                analyze_fn_unused(&m.body, &m.params, out);
            }
        }
        // A def can be nested inside control flow at module level; keep looking.
        StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
            for b in s.try_blocks() {
                for st in b {
                    collect_unused_in_defs(st, out);
                }
            }
        }
        StmtKind::If {
            body,
            elifs,
            else_body,
            ..
        } => {
            for st in body {
                collect_unused_in_defs(st, out);
            }
            for (_, b) in elifs {
                for st in b {
                    collect_unused_in_defs(st, out);
                }
            }
            if let Some(b) = else_body {
                for st in b {
                    collect_unused_in_defs(st, out);
                }
            }
        }
        StmtKind::For { body, .. }
        | StmtKind::ForEach { body, .. }
        | StmtKind::While { body, .. } => {
            for st in body {
                collect_unused_in_defs(st, out);
            }
        }
        _ => {}
    }
}

/// Analyze one function/method body: flag its own plain assignments to names
/// never read anywhere in the body (nested scopes included). Then recurse into
/// nested functions/methods for their own analysis.
fn analyze_fn_unused(
    body: &[Stmt],
    params: &[String],
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    let mut reads: HashSet<String> = HashSet::new();
    collect_all_reads(body, &mut reads);
    // Setting a `global` is the function's effect on the program, not a
    // leftover: the rest of the program reads it.
    reads.extend(crate::hoist::declared_globals(body));
    flag_unused_assigns(body, params, &reads, out);
    // Nested scopes analyze independently.
    for s in body {
        collect_unused_in_defs(s, out);
    }
}

/// Flag plain assignments in this scope's statements (through control flow, NOT
/// into nested def/class bodies) whose target is never read.
fn flag_unused_assigns(
    stmts: &[Stmt],
    params: &[String],
    reads: &HashSet<String>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(name, _) | StmtKind::AnnAssign { name, .. } => {
                if !reads.contains(name)
                    && !name.starts_with('_')
                    && !params.iter().any(|p| p == name)
                {
                    out.push((
                        s.line,
                        s.span,
                        format!(
                            "`{name}` is set but never used — did you forget to use it (e.g. \
                             `return {name}` / `print({name})`), or is it a leftover line?"
                        ),
                    ));
                }
            }
            StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
                for b in s.try_blocks() {
                    flag_unused_assigns(b, params, reads, out);
                }
            }
            StmtKind::If {
                body,
                elifs,
                else_body,
                ..
            } => {
                flag_unused_assigns(body, params, reads, out);
                for (_, b) in elifs {
                    flag_unused_assigns(b, params, reads, out);
                }
                if let Some(b) = else_body {
                    flag_unused_assigns(b, params, reads, out);
                }
            }
            StmtKind::For { body, .. }
            | StmtKind::ForEach { body, .. }
            | StmtKind::While { body, .. } => flag_unused_assigns(body, params, reads, out),
            _ => {}
        }
    }
}

/// Every bare-name read anywhere under `stmts`, **including nested def/class
/// bodies** (a closure reading an outer local must suppress the warning). Over-
/// approximate on purpose: a nested scope's own same-named local also counts,
/// which only ever *misses* a warning — never invents one.
fn collect_all_reads(stmts: &[Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(_, value) | StmtKind::AnnAssign { value, .. } => reads_of(value, out),
            StmtKind::For {
                start,
                end,
                step,
                body,
                ..
            } => {
                reads_of(start, out);
                reads_of(end, out);
                reads_of(step, out);
                collect_all_reads(body, out);
            }
            StmtKind::ForEach { iterable, body, .. } => {
                reads_of(iterable, out);
                collect_all_reads(body, out);
            }
            StmtKind::While { cond, body } => {
                reads_of(cond, out);
                collect_all_reads(body, out);
            }
            StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
                for b in s.try_blocks() {
                    collect_all_reads(b, out);
                }
            }
            StmtKind::If {
                cond,
                body,
                elifs,
                else_body,
            } => {
                reads_of(cond, out);
                collect_all_reads(body, out);
                for (c, b) in elifs {
                    reads_of(c, out);
                    collect_all_reads(b, out);
                }
                if let Some(b) = else_body {
                    collect_all_reads(b, out);
                }
            }
            StmtKind::Return(Some(e)) | StmtKind::Raise { message: e, .. } | StmtKind::Expr(e) => {
                reads_of(e, out)
            }
            StmtKind::SetIndex {
                target,
                index,
                value,
            } => {
                reads_of(target, out);
                reads_of(index, out);
                reads_of(value, out);
            }
            StmtKind::SetAttr { obj, value, .. } => {
                reads_of(obj, out);
                reads_of(value, out);
            }
            StmtKind::UnpackAssign { targets, value } => {
                reads_of(value, out);
                for t in targets {
                    if !matches!(t.kind, ExprKind::Name(_)) {
                        reads_of(t, out);
                    }
                }
            }
            // Descend into nested scopes so a closure read counts.
            StmtKind::Def { body, defaults, .. } => {
                for e in defaults {
                    reads_of(e, out);
                }
                collect_all_reads(body, out);
            }
            StmtKind::ClassDef {
                methods,
                class_vars,
                ..
            } => {
                for (_, e) in class_vars {
                    reads_of(e, out);
                }
                for m in methods {
                    collect_all_reads(&m.body, out);
                }
            }
            _ => {}
        }
    }
}

/// Collect the bare-name reads of one expression (callee names excluded — they
/// aren't variable reads in this subset).
fn reads_of(e: &Expr, out: &mut HashSet<String>) {
    match &e.kind {
        ExprKind::Name(n) => {
            out.insert(n.clone());
        }
        ExprKind::Unary(_, x) => reads_of(x, out),
        ExprKind::Bin(_, a, b) => {
            reads_of(a, out);
            reads_of(b, out);
        }
        ExprKind::Chain(_, parts, _) => {
            for p in parts {
                reads_of(p, out);
            }
        }
        ExprKind::Call(_, args) => {
            for a in args {
                reads_of(a, out);
            }
        }
        ExprKind::Kwarg(_, v) => reads_of(v, out),
        ExprKind::List(items) | ExprKind::Tuple(items) => {
            for it in items {
                reads_of(it, out);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                reads_of(k, out);
                reads_of(v, out);
            }
        }
        ExprKind::Index(o, i) => {
            reads_of(o, out);
            reads_of(i, out);
        }
        ExprKind::Slice {
            obj,
            start,
            stop,
            step,
        } => {
            reads_of(obj, out);
            for b in [start, stop, step].into_iter().flatten() {
                reads_of(b, out);
            }
        }
        ExprKind::MethodCall(obj, _, args) => {
            reads_of(obj, out);
            for a in args {
                reads_of(a, out);
            }
        }
        ExprKind::Attr(obj, _) => reads_of(obj, out),
        ExprKind::ListComp { element, clauses } => {
            reads_of(element, out);
            for c in clauses {
                match c {
                    CompClause::For { iter, .. } => reads_of(iter, out),
                    CompClause::If(cond) => reads_of(cond, out),
                }
            }
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            reads_of(key, out);
            reads_of(value, out);
            for c in clauses {
                match c {
                    CompClause::For { iter, .. } => reads_of(iter, out),
                    CompClause::If(cond) => reads_of(cond, out),
                }
            }
        }
        ExprKind::SetComp { element, clauses } => {
            reads_of(element, out);
            for c in clauses {
                match c {
                    CompClause::For { iter, .. } => reads_of(iter, out),
                    CompClause::If(cond) => reads_of(cond, out),
                }
            }
        }
        ExprKind::IfExp { cond, then, orelse } => {
            reads_of(cond, out);
            reads_of(then, out);
            reads_of(orelse, out);
        }
        _ => {}
    }
}

// --- shared AST visitors (for the teaching lints below) --------------------

/// Apply `f` to each nested statement block of `s` — every control-flow body and
/// every function/method/class body. Lets the lints below recurse without each
/// re-spelling the whole `StmtKind` match.
/// Whether a child block runs in the SAME variable scope as its parent
/// (if/for/while bodies) or opens a NEW one (def/method bodies). Scope-aware
/// lints (type churn, shadowing, unused locals) filter on this; purely
/// structural walks ignore it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockScope {
    Same,
    New,
}

/// THE single encoding of "which child blocks does a statement have".
/// Exhaustive on purpose — no `_` arm — so adding an AST statement variant
/// fails compilation HERE (one audit point) instead of being silently skipped
/// by half a dozen hand-rolled walkers (an invisible lint false negative).
///
/// When you add an arm here, also audit the walkers that keep custom recursion
/// because their semantics are interwoven with scope/fold logic: the
/// undefined-name family (`scope_bindings`/`check_reads`/`read_expr`), the
/// unused-local family (`collect_all_reads`/`reads_of`), and the cycle
/// analysis (`stmt_may_cycle` — conservative-true, so a miss there is sound
/// but imprecise). Everything else traverses through this function,
/// [`stmt_exprs`], and [`each_child_expr`].
pub(crate) fn for_each_child_block<'a>(s: &'a Stmt, mut f: impl FnMut(&'a [Stmt], BlockScope)) {
    match &s.kind {
        StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
            for b in s.try_blocks() {
                f(b, BlockScope::Same);
            }
        }
        StmtKind::If {
            body,
            elifs,
            else_body,
            ..
        } => {
            f(body, BlockScope::Same);
            for (_, b) in elifs {
                f(b, BlockScope::Same);
            }
            if let Some(b) = else_body {
                f(b, BlockScope::Same);
            }
        }
        StmtKind::For { body, .. }
        | StmtKind::ForEach { body, .. }
        | StmtKind::While { body, .. } => f(body, BlockScope::Same),
        StmtKind::Def { body, .. } => f(body, BlockScope::New),
        StmtKind::ClassDef { methods, .. } => {
            for m in methods {
                f(&m.body, BlockScope::New);
            }
        }
        // No child blocks. Listed explicitly (not `_`) — see the doc comment.
        StmtKind::Expr(_)
        | StmtKind::Assign(..)
        | StmtKind::AnnAssign { .. }
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Pass
        | StmtKind::Global(_)
        | StmtKind::Return(_)
        | StmtKind::Reraise
        | StmtKind::Raise { .. }
        | StmtKind::SetIndex { .. }
        | StmtKind::SetAttr { .. }
        | StmtKind::UnpackAssign { .. }
        | StmtKind::Import(_) => {}
    }
}

/// Call `f` on each expression a statement evaluates *in place* (NOT descending
/// into nested blocks — those are walked via [`for_each_child_block`]).
pub(crate) fn stmt_exprs(s: &Stmt, f: &mut impl FnMut(&Expr)) {
    match &s.kind {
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
        // No in-place expressions. Explicit (not `_`) so a new statement
        // variant must be classified here — see for_each_child_block.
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

/// Call `f` on each direct child expression of `e` (one level; recurse by
/// calling this again inside `f`).
pub(crate) fn each_child_expr(e: &Expr, f: &mut impl FnMut(&Expr)) {
    match &e.kind {
        ExprKind::Unary(_, x) | ExprKind::Attr(x, _) | ExprKind::Kwarg(_, x) => f(x),
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => {
            f(a);
            f(b);
        }
        ExprKind::Chain(_, parts, _) => parts.iter().for_each(&mut *f),
        ExprKind::Call(_, args) => {
            for a in args {
                f(a);
            }
        }
        ExprKind::MethodCall(recv, _, args) => {
            f(recv);
            for a in args {
                f(a);
            }
        }
        ExprKind::List(xs) | ExprKind::Tuple(xs) => {
            for x in xs {
                f(x);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                f(k);
                f(v);
            }
        }
        ExprKind::Slice {
            obj,
            start,
            stop,
            step,
        } => {
            f(obj);
            for o in [start, stop, step].into_iter().flatten() {
                f(o);
            }
        }
        ExprKind::ListComp { element, clauses } => {
            f(element);
            for c in clauses {
                match c {
                    CompClause::For { iter, .. } => f(iter),
                    CompClause::If(x) => f(x),
                }
            }
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            f(key);
            f(value);
            for c in clauses {
                match c {
                    CompClause::For { iter, .. } => f(iter),
                    CompClause::If(x) => f(x),
                }
            }
        }
        ExprKind::SetComp { element, clauses } => {
            f(element);
            for c in clauses {
                match c {
                    CompClause::For { iter, .. } => f(iter),
                    CompClause::If(x) => f(x),
                }
            }
        }
        ExprKind::IfExp { cond, then, orelse } => {
            f(cond);
            f(then);
            f(orelse);
        }
        // Leaves. Explicit (not `_`) so a new expression variant must be
        // classified here — see for_each_child_block.
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Str(_)
        | ExprKind::Name(_) => {}
    }
}

// --- mutable default arguments ---------------------------------------------

/// `def f(x, acc=[])`: a list/dict/set default is created ONCE (when the `def`
/// runs) and shared by every call, so mutations silently leak between calls —
/// the classic Python surprise. Flags the `def` line and points at the standard
/// `=None` + make-a-fresh-one-inside fix. Only *mutable* defaults fire; a number,
/// string, `None`, or tuple default is fine and never flagged.
pub fn mutable_default_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    walk_mutable_defaults(stmts, &mut out);
    out.sort_by_key(|(line, _, _)| *line);
    out
}

/// The kid-facing noun if `e` is a *mutable* default value, else `None`. Covers
/// literals (`[]`, `{}`, `{1: 2}`) and the constructor calls (`list()`, `dict()`,
/// `set()`, and `{1, 2}` which the parser desugars to `set(...)`).
fn mutable_default_noun(e: &Expr) -> Option<&'static str> {
    match &e.kind {
        ExprKind::List(_) => Some("a list"),
        ExprKind::Dict(_) => Some("a dictionary"),
        ExprKind::Call(name, _) => match name.as_str() {
            "list" => Some("a list"),
            "dict" => Some("a dictionary"),
            "set" => Some("a set"),
            _ => None,
        },
        _ => None,
    }
}

fn walk_mutable_defaults(stmts: &[Stmt], out: &mut Vec<(usize, (usize, usize), String)>) {
    for s in stmts {
        if let StmtKind::Def {
            params, defaults, ..
        } = &s.kind
        {
            // defaults align to the trailing params (Python rule).
            let first = params.len().saturating_sub(defaults.len());
            for (i, d) in defaults.iter().enumerate() {
                if let Some(noun) = mutable_default_noun(d) {
                    let p = params.get(first + i).map(String::as_str).unwrap_or("it");
                    out.push((
                        s.line,
                        s.span,
                        format!(
                            "`{p}` uses {noun} as its default — that default is created once and \
                             SHARED by every call, so changes to it leak between calls. Use \
                             `{p}=None` and make a fresh one inside the function instead."
                        ),
                    ));
                }
            }
        }
        for_each_child_block(s, |b, _| walk_mutable_defaults(b, out));
    }
}

// --- unreachable code ------------------------------------------------------

/// A statement that unconditionally follows a `return`/`break`/`continue` in the
/// SAME block can never run. Only same-level exits count — a `return` inside an
/// `if` doesn't kill the code after the `if` — so every hit is a true finding.
/// Reports the first dead line per block (the rest below it is dead too).
pub fn unreachable_code_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    walk_unreachable(stmts, &mut out);
    out.sort_by_key(|(line, _, _)| *line);
    out
}

/// The keyword if `s` is an unconditional block-exit, else `None`.
fn terminator_kw(s: &Stmt) -> Option<&'static str> {
    match &s.kind {
        StmtKind::Return(_) => Some("return"),
        StmtKind::Raise { .. } | StmtKind::Reraise => Some("raise"),
        StmtKind::Break => Some("break"),
        StmtKind::Continue => Some("continue"),
        _ => None,
    }
}

fn walk_unreachable(stmts: &[Stmt], out: &mut Vec<(usize, (usize, usize), String)>) {
    let mut flagged = false;
    for (i, s) in stmts.iter().enumerate() {
        if !flagged
            && i > 0
            && let Some(kw) = terminator_kw(&stmts[i - 1])
        {
            out.push((
                s.line,
                s.span,
                format!(
                    "this line can't run — the `{kw}` just above always exits first. Move it above \
                     the `{kw}`, or remove it."
                ),
            ));
            flagged = true;
        }
        for_each_child_block(s, |b, _| walk_unreachable(b, out));
    }
}

// --- shadowed built-ins ----------------------------------------------------

/// Built-ins that are essentially never a good variable name, so binding one is
/// almost always an accidental shadow (`list = [...]` then `list(...)` breaks).
/// Deliberately EXCLUDES built-ins that ARE common, sensible variable names
/// (`sum`, `min`, `max`, `type`, `id`, `input`, `abs`, `round`, `open`,
/// `format`) so the lint never cries wolf over `sum = 0`.
const SHADOW_DANGEROUS: &[&str] = &[
    "list",
    "dict",
    "set",
    "str",
    "int",
    "float",
    "tuple",
    "bool",
    "range",
    "len",
    "print",
    "sorted",
    "reversed",
    "enumerate",
    "zip",
    "map",
    "filter",
];

/// Binding a name that shadows a common built-in type/function. Deduped to one
/// warning per shadowed name across the program, to stay calm.
pub fn shadowed_builtin_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    walk_shadow(stmts, &mut seen, &mut out);
    out.sort_by_key(|(line, _, _)| *line);
    out
}

fn shadow_check(
    name: &str,
    line: usize,
    seen: &mut HashSet<String>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    if SHADOW_DANGEROUS.contains(&name) && seen.insert(name.to_string()) {
        out.push((
            line,
            (0, 0),
            format!(
                "`{name}` is the name of a built-in — using it as a variable means you can't call \
                 `{name}(...)` afterwards. A name like `items` or `values` avoids the clash."
            ),
        ));
    }
}

fn walk_shadow(
    stmts: &[Stmt],
    seen: &mut HashSet<String>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign(name, _) | StmtKind::AnnAssign { name, .. } => {
                shadow_check(name, s.line, seen, out)
            }
            StmtKind::For { var, .. } | StmtKind::ForEach { var, .. } => {
                shadow_check(var, s.line, seen, out)
            }
            _ => {}
        }
        for_each_child_block(s, |b, _| walk_shadow(b, seen, out));
    }
}

// --- implicit declaration (unannotated first assignment) -------------------

/// `total = 0` where this is the first time `total` is created in its scope
/// — PEP 526 (Python 3.6) already gives Python a zero-cost way to say that
/// explicitly: `total: int = 0`. Still ordinary, unmodified Python (no
/// runtime change), but it marks a declaration as a declaration instead of
/// looking identical to every later rebinding. Advisory, not a gate: fires
/// once per name per scope, on the first bare `Assign`; a later rebinding of
/// the same name is an ordinary update, not flagged again. Parameters and
/// for-loop targets are already bindings. Suggests a concrete type only when
/// the value is a literal the lint is CONFIDENT about (`lint_ty`'s coarser
/// categories, e.g. "Number" for int/float/bool together, would sometimes
/// suggest the wrong one here).
/// The function that forgot `global`: a top-level `def` or method assigns a
/// name the program also has, so Python makes that name the function's own
/// variable for the WHOLE body, and the function reads it before giving it a
/// value. CPython stops there with UnboundLocalError (`score = score + 1` in a
/// callback is the classic). Flagged at the first statement that reads the
/// name before any statement in the function has assigned it, which keeps
/// false alarms out: assigning first, even only in a branch, is not flagged.
/// A nested `def` is skipped; its fix would be `nonlocal`, not `global`.
pub fn unbound_local_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut module = HashSet::new();
    scope_bindings(stmts, &mut module);
    for s in stmts {
        match &s.kind {
            StmtKind::Def { body, .. } => module.extend(crate::hoist::declared_globals(body)),
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    module.extend(crate::hoist::declared_globals(&m.body));
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for s in stmts {
        match &s.kind {
            StmtKind::Def {
                name, params, body, ..
            } => unbound_in_function(name, params, body, &module, &mut out),
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    unbound_in_function(&m.name, &m.params, &m.body, &module, &mut out);
                }
            }
            _ => {}
        }
    }
    out.sort_by_key(|(line, _, _)| *line);
    out
}

fn unbound_in_function(
    func: &str,
    params: &[String],
    body: &[Stmt],
    module: &HashSet<String>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    let locals = crate::hoist::function_locals(params, body);
    let watch: HashSet<&String> = locals
        .iter()
        .filter(|n| module.contains(*n) && !params.contains(n))
        .collect();
    if watch.is_empty() {
        return;
    }
    fn name_span(e: &Expr, n: &str) -> Option<(usize, usize)> {
        if matches!(&e.kind, ExprKind::Name(x) if x == n) {
            return Some(e.span);
        }
        let mut found = None;
        each_child_expr(e, &mut |c| {
            if found.is_none() {
                found = name_span(c, n);
            }
        });
        found
    }
    struct Walk<'a> {
        func: &'a str,
        watch: HashSet<&'a String>,
        assigned: HashSet<String>,
        out: &'a mut Vec<(usize, (usize, usize), String)>,
    }
    fn walk(stmts: &[Stmt], w: &mut Walk) {
        for s in stmts {
            let mut read = std::collections::BTreeSet::new();
            stmt_exprs(s, &mut |e| crate::reuse::vars_read(e, &mut read));
            for n in &read {
                if w.watch.contains(n) && !w.assigned.contains(n) {
                    let mut span = None;
                    stmt_exprs(s, &mut |e| {
                        if span.is_none() {
                            span = name_span(e, n);
                        }
                    });
                    let func = w.func;
                    w.out.push((
                        s.line,
                        span.unwrap_or(s.span),
                        format!(
                            "`{func}` sets `{n}`, so inside `{func}` the name `{n}` is \
                             {func}'s own variable, and this line reads it before {func} \
                             has given it a value (Python stops with UnboundLocalError). \
                             To change the program's `{n}`, put `global {n}` as the first \
                             line of `{func}`."
                        ),
                    ));
                    // One warning per name: the first read is the one to fix.
                    w.assigned.insert(n.clone());
                }
            }
            let mut own = std::collections::BTreeSet::new();
            match &s.kind {
                StmtKind::Assign(n, _) | StmtKind::AnnAssign { name: n, .. } => {
                    own.insert(n.clone());
                }
                StmtKind::For { var, .. } | StmtKind::ForEach { var, .. } => {
                    own.insert(var.clone());
                }
                StmtKind::UnpackAssign { targets, .. } => {
                    for t in targets {
                        if let ExprKind::Name(n) = &t.kind {
                            own.insert(n.clone());
                        }
                    }
                }
                _ => {}
            }
            w.assigned.extend(own);
            for_each_child_block(s, |b, scope| {
                if scope == BlockScope::Same {
                    walk(b, w);
                }
            });
        }
    }
    let mut w = Walk {
        func,
        watch,
        assigned: HashSet::new(),
        out,
    };
    walk(body, &mut w);
}

pub fn implicit_declaration_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    decl_scope(stmts, &mut HashSet::new(), &mut out);
    out.sort_by_key(|(line, _, _)| *line);
    out
}

fn literal_type_name(e: &Expr) -> Option<&'static str> {
    match &e.kind {
        ExprKind::Int(_) => Some("int"),
        ExprKind::Float(_) => Some("float"),
        ExprKind::Bool(_) => Some("bool"),
        ExprKind::Str(_) => Some("str"),
        ExprKind::List(_) | ExprKind::ListComp { .. } => Some("list"),
        ExprKind::Dict(_) | ExprKind::DictComp { .. } => Some("dict"),
        ExprKind::Tuple(_) => Some("tuple"),
        ExprKind::SetComp { .. } => Some("set"),
        ExprKind::Call(name, _) if name == "set" || name == "frozenset" => Some("set"),
        _ => None,
    }
}

fn decl_scope(
    stmts: &[Stmt],
    seen: &mut HashSet<String>,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    for s in stmts {
        match &s.kind {
            // A name starting with `.` is the parser's own (`with`, `+=`).
            StmtKind::Assign(name, value) => {
                if !name.starts_with('.') && seen.insert(name.clone()) {
                    let msg = match literal_type_name(value) {
                        Some(ty) => format!(
                            "first time `{name}` is created in this scope — spelling it \
                             `{name}: {ty} = ...` says so explicitly, still ordinary Python \
                             (PEP 526), and reads differently from a later rebinding"
                        ),
                        None => format!(
                            "first time `{name}` is created in this scope — spelling it \
                             `{name}: <type> = ...` says so explicitly, still ordinary \
                             Python (PEP 526), and reads differently from a later rebinding"
                        ),
                    };
                    out.push((s.line, s.span, msg));
                }
            }
            StmtKind::AnnAssign { name, .. } => {
                seen.insert(name.clone());
            }
            // A `global` is never declared inside the function: it belongs to
            // the program, and annotating it there is a SyntaxError.
            StmtKind::Def { params, body, .. } => {
                let mut inner: HashSet<String> = params.iter().cloned().collect();
                inner.extend(crate::hoist::declared_globals(body));
                decl_scope(body, &mut inner, out);
            }
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    let mut inner: HashSet<String> = m.params.iter().cloned().collect();
                    inner.extend(crate::hoist::declared_globals(&m.body));
                    decl_scope(&m.body, &mut inner, out);
                }
            }
            StmtKind::For { var, body, .. } | StmtKind::ForEach { var, body, .. } => {
                seen.insert(var.clone());
                decl_scope(body, seen, out);
            }
            StmtKind::Try { .. } | StmtKind::TryFinally { .. } => {
                for b in s.try_blocks() {
                    decl_scope(b, seen, out);
                }
            }
            StmtKind::If {
                body,
                elifs,
                else_body,
                ..
            } => {
                decl_scope(body, seen, out);
                for (_, b) in elifs {
                    decl_scope(b, seen, out);
                }
                if let Some(b) = else_body {
                    decl_scope(b, seen, out);
                }
            }
            StmtKind::While { body, .. } => decl_scope(body, seen, out),
            _ => {}
        }
    }
}

// --- self-comparison / no-op self-assignment -------------------------------

/// Comparing something to itself (`if x == x:` — always the same answer) or
/// assigning a variable to itself (`x = x` — does nothing). Only fires on *pure*
/// operands that contain a variable, so `random() == random()` (two calls, not
/// self-comparison) and constant folds like `1 == 1` are left alone.
pub fn self_comparison_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    walk_self_cmp(stmts, &mut out);
    out.sort_by_key(|(line, _, _)| *line);
    out
}

/// No calls anywhere inside — so evaluating `e` twice yields the same value with
/// no side effects (the precondition for calling `a <op> a` redundant).
fn is_pure(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::NoneLit
        | ExprKind::Name(_) => true,
        ExprKind::Unary(_, x) | ExprKind::Attr(x, _) => is_pure(x),
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => is_pure(a) && is_pure(b),
        ExprKind::Chain(_, parts, _) => parts.iter().all(is_pure),
        _ => false,
    }
}

/// Whether `e` references at least one variable (so `x == x` flags but `1 == 1`,
/// a constant comparison, does not — the "compare to itself" wording fits only
/// the variable case).
fn expr_has_name(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_) => true,
        ExprKind::Unary(_, x) | ExprKind::Attr(x, _) => expr_has_name(x),
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => expr_has_name(a) || expr_has_name(b),
        ExprKind::Chain(_, parts, _) => parts.iter().any(expr_has_name),
        _ => false,
    }
}

/// The constant result of a self-comparison `a <op> a`, for comparison ops only.
fn self_cmp_verdict(op: BinOp) -> Option<&'static str> {
    match op {
        BinOp::Eq | BinOp::Le | BinOp::Ge => Some("always True"),
        BinOp::Ne | BinOp::Lt | BinOp::Gt => Some("always False"),
        _ => None,
    }
}

fn walk_self_cmp(stmts: &[Stmt], out: &mut Vec<(usize, (usize, usize), String)>) {
    for s in stmts {
        // No-op self-assignment: `x = x`.
        if let StmtKind::Assign(name, value) = &s.kind
            && matches!(&value.kind, ExprKind::Name(n) if n == name)
        {
            out.push((
                s.line,
                s.span,
                format!(
                    "`{name} = {name}` doesn't do anything — a variable assigned to itself is \
                     unchanged. Did you mean to change it, or is it a leftover line?"
                ),
            ));
        }
        // Self-comparisons anywhere in the statement's expressions.
        stmt_exprs(s, &mut |e| find_self_cmp(e, out));
        for_each_child_block(s, |b, _| walk_self_cmp(b, out));
    }
}

fn find_self_cmp(e: &Expr, out: &mut Vec<(usize, (usize, usize), String)>) {
    if let ExprKind::Bin(op, a, b) = &e.kind
        && let Some(verdict) = self_cmp_verdict(*op)
        && is_pure(a)
        && expr_has_name(a)
        && a == b
    {
        out.push((
            e.line,
            e.span,
            format!(
                "this compares something to itself, so it's {verdict} — did you mean to compare \
                 two different things?"
            ),
        ));
    }
    each_child_expr(e, &mut |c| find_self_cmp(c, out));
}

// --- component-clean (acornstem/LESSON_PLAYER.md step 5d) -------------------
//
// A stamped component's API defs must be liftable onto ANY page: the WIT/PXC
// conversion precondition (step 5e extracts exactly these defs) and the
// encapsulation lesson are the same property, checked once here.

/// Builtins whose first argument names something on the PAGE — a `"#id"`
/// selector or a shared field key. These are the two doors through which a
/// def can reach outside its component's own markup and state.
const SELECTOR_ARG0: &[&str] = &[
    "on",
    "set_text",
    "set_attr",
    "set_position",
    "get_value",
    "add_element",
];
const FIELD_ARG0: &[&str] = &["set_field", "get_field", "evidence"];

/// The stamped instances of one component kind present in `stmts`: top-level
/// defs named `<X>_<first-api-name>` where `X` is `prefix` or `prefix` plus
/// digits (the designer's unique-id scheme: `grid`, `grid2`, …). Returns each
/// instance id `X`. Shared by the component-clean lint (below) and the
/// WIT/PXC converter's def-group discovery.
pub fn component_instances(stmts: &[Stmt], api: &[String], prefix: &str) -> Vec<String> {
    let Some(first) = api.first() else {
        return Vec::new();
    };
    let suffix = format!("_{first}");
    let mut out: Vec<String> = Vec::new();
    for s in stmts {
        if let StmtKind::Def { name, .. } = &s.kind {
            let Some(x) = name.strip_suffix(&suffix) else {
                continue;
            };
            let Some(rest) = x.strip_prefix(prefix) else {
                continue;
            };
            if rest.chars().all(|c| c.is_ascii_digit()) {
                out.push(x.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Every top-level def in `instance`'s namespace (`<instance>_…`) — the API
/// defs plus any stamped internal helpers (e.g. Draw's pen handlers, which
/// its registry row does NOT export). This is the def group the clean check
/// runs over and the converter extracts: a helper must be as liftable as the
/// exports it serves, and it is a legitimate sibling to call.
pub fn component_group(stmts: &[Stmt], instance: &str) -> Vec<String> {
    let pre = format!("{instance}_");
    stmts
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Def { name, .. } if name.starts_with(&pre) => Some(name.clone()),
            _ => None,
        })
        .collect()
}

/// The component-clean check. Each def in `group` (one instance's API defs,
/// e.g. `grid_set`/`grid_show` for instance `grid`) may touch only: its own
/// parameters and locals, sibling defs in the group, builtins, and page ids /
/// field keys namespaced under the instance id. Anything else is a reach
/// outside the component — code that breaks the moment the component lands on
/// someone else's page, and exactly what the converter cannot lift.
///
/// Selector/field-key checks fire only on a PROVEN-foreign literal head (an
/// f-string or `+`-chain whose leading literal already mismatches the
/// namespace); fully computed keys pass — conservative, per the module rule.
pub fn component_clean_warnings(
    stmts: &[Stmt],
    group: &[String],
    instance: &str,
) -> Vec<(usize, (usize, usize), String)> {
    let mut base: HashSet<String> = crate::builtins::names().map(String::from).collect();
    // `format` is the f-string desugar target — callable, not registry-listed.
    base.insert("format".to_string());
    base.extend(group.iter().cloned());
    let mut out = Vec::new();
    for s in stmts {
        if let StmtKind::Def {
            name, params, body, ..
        } = &s.kind
        {
            if !group.contains(name) {
                continue;
            }
            let mut scope = base.clone();
            scope.extend(params.iter().cloned());
            scope_bindings(body, &mut scope);
            component_body(body, &scope, instance, &mut out);
        }
    }
    out.sort_by_key(|(line, _, _)| *line);
    out.dedup();
    out
}

/// Walk one group def's body. Differs from the undefined-name walk in three
/// ways: callee NAMES are checked (calling a foreign def is a reach-out),
/// selector and field-key first arguments get the namespace check, and nested
/// defs EXTEND the scope rather than restarting it (over-approximate — a
/// closure-style read never false-flags).
fn component_body(
    stmts: &[Stmt],
    scope: &HashSet<String>,
    instance: &str,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    for s in stmts {
        stmt_exprs(s, &mut |e| component_expr(e, scope, instance, out));
        match &s.kind {
            StmtKind::Def { params, body, .. } => {
                let mut inner = scope.clone();
                inner.extend(params.iter().cloned());
                scope_bindings(body, &mut inner);
                component_body(body, &inner, instance, out);
            }
            StmtKind::ClassDef { methods, .. } => {
                for m in methods {
                    let mut inner = scope.clone();
                    inner.extend(m.params.iter().cloned());
                    scope_bindings(&m.body, &mut inner);
                    component_body(&m.body, &inner, instance, out);
                }
            }
            // Def/ClassDef are the only New-scope blocks, so the generic
            // recursion below only ever sees Same-scope bodies, whose
            // bindings `scope` already holds (scope_bindings recurses).
            _ => for_each_child_block(s, |b, _| component_body(b, scope, instance, out)),
        }
    }
}

fn component_expr(
    e: &Expr,
    scope: &HashSet<String>,
    instance: &str,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    match &e.kind {
        ExprKind::Name(n) => {
            if !scope.contains(n) {
                out.push((e.line, e.span, outside_msg(n, instance)));
            }
        }
        ExprKind::Call(f, args) => {
            if !scope.contains(f) {
                out.push((e.line, e.span, outside_msg(f, instance)));
            }
            if let Some(arg0) = args.first() {
                if SELECTOR_ARG0.contains(&f.as_str()) {
                    check_namespaced(arg0, instance, true, out);
                } else if FIELD_ARG0.contains(&f.as_str()) {
                    check_namespaced(arg0, instance, false, out);
                }
            }
            for a in args {
                component_expr(a, scope, instance, out);
            }
            return;
        }
        ExprKind::ListComp { element, clauses } => {
            let inner = comp_allowed(scope, clauses);
            component_expr(element, &inner, instance, out);
            component_comp_clauses(clauses, &inner, instance, out);
            return;
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            let inner = comp_allowed(scope, clauses);
            component_expr(key, &inner, instance, out);
            component_expr(value, &inner, instance, out);
            component_comp_clauses(clauses, &inner, instance, out);
            return;
        }
        ExprKind::SetComp { element, clauses } => {
            let inner = comp_allowed(scope, clauses);
            component_expr(element, &inner, instance, out);
            component_comp_clauses(clauses, &inner, instance, out);
            return;
        }
        // IfExp and everything else recurse structurally via each_child_expr.
        _ => {}
    }
    each_child_expr(e, &mut |c| component_expr(c, scope, instance, out));
}

fn component_comp_clauses(
    clauses: &[CompClause],
    scope: &HashSet<String>,
    instance: &str,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    for c in clauses {
        match c {
            CompClause::For { iter, .. } => component_expr(iter, scope, instance, out),
            CompClause::If(cond) => component_expr(cond, scope, instance, out),
        }
    }
}

fn outside_msg(name: &str, instance: &str) -> String {
    format!(
        "`{name}` lives outside this component — `{instance}`'s defs should only \
         use their own parameters, locals and sibling defs (pass outside values \
         in as parameters)"
    )
}

/// The leading string literal of a `"lit" + expr + …` chain (which is also
/// what an f-string desugars to), or the literal itself. `None` when the
/// expression starts with anything computed — then we can't prove anything.
fn literal_head(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Str(s) => Some(s),
        ExprKind::Bin(BinOp::Add | BinOp::IAdd, l, _) => literal_head(l),
        ExprKind::Chain(BinOp::Add, parts, _) => literal_head(&parts[0]),
        _ => None,
    }
}

/// Flag a selector / field-key argument whose literal head PROVABLY names
/// something outside `instance`'s namespace (`instance` itself, or
/// `instance_…`). A head that is a prefix of `instance` is an incomplete
/// literal — unprovable, so it passes.
fn check_namespaced(
    arg: &Expr,
    instance: &str,
    selector: bool,
    out: &mut Vec<(usize, (usize, usize), String)>,
) {
    let Some(head) = literal_head(arg) else {
        return;
    };
    let key = if selector {
        match head.strip_prefix('#') {
            Some(k) => k,
            // Tag/class selectors and non-`#` heads: out of scope here.
            None => return,
        }
    } else {
        head
    };
    let ok = key == instance
        || key
            .strip_prefix(instance)
            .is_some_and(|r| r.starts_with('_'))
        || instance.starts_with(key);
    if !ok {
        let msg = if selector {
            format!(
                "`{head}` is not one of this component's own ids — `{instance}` \
                 should only touch ids that start with `#{instance}`"
            )
        } else {
            format!(
                "`{head}` is a shared field key from outside this component — \
                 `{instance}` should only use keys that start with `{instance}_`"
            )
        };
        out.push((arg.line, arg.span, msg));
    }
}

// --- scaffolded fix ladders ------------------------------------------------
//
// Each concept-bearing lint carries a *fading hint ladder*: a guiding question,
// then a narrower hint, then the concrete fix. The student escalates only as far
// as they need, so they do the reasoning (self-explanation) without being
// stranded (completion-problem scaffolding). Two roles beyond teaching:
//   1. Assessment instrument — how far down the ladder a student goes is a
//      proficiency signal (Evidence-Centered Design / stealth assessment), the
//      kind of evidence the activity `report()` channel carries.
//   2. AI-tutor seam — the ladders are authored here as DATA (deterministic,
//      glass-box, offline). A future adaptive tutor can regenerate the rungs per
//      student; the "every diagnostic has a fading scaffold" contract is stable.
// Mechanical lints (a typo, a dead line) have no concept to teach, so they get
// no ladder (`scaffold` returns `None`) — a one-click fix, not a question.

/// `len()` of text that visibly contains non-ASCII characters — the one
/// place where "how long is a string" genuinely has three answers (letters a
/// person sees, code points, bytes). Python picks code points and so do we;
/// this lint TEACHES the choice instead of hiding it, the way Mojo's
/// compiler refuses to hide it — but as a lesson with a fading ladder, not a
/// refusal. Plain ASCII `len(name)` stays silent: the three answers agree
/// there and a week-two student needs no lecture.
pub fn string_length_meaning_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    walk_len_meaning(stmts, &mut out);
    out.sort_by_key(|(line, _, _)| *line);
    out
}

fn walk_len_meaning(stmts: &[Stmt], out: &mut Vec<(usize, (usize, usize), String)>) {
    for s in stmts {
        stmt_exprs(s, &mut |e| find_len_meaning(e, out));
        for_each_child_block(s, |b, _| walk_len_meaning(b, out));
    }
}

fn find_len_meaning(e: &Expr, out: &mut Vec<(usize, (usize, usize), String)>) {
    if let ExprKind::Call(name, args) = &e.kind
        && name == "len"
        && let Some(ExprKind::Str(text)) = args.first().map(|a| &a.kind)
        && !text.is_ascii()
    {
        let cps = text.chars().count();
        let bytes = text.len();
        out.push((
            e.line,
            e.span,
            format!(
                "len() here is {cps} — Python counts CODE POINTS. This text also has                  other 'lengths' ({bytes} bytes in memory), and they only differ for                  accents and emoji like these"
            ),
        ));
    }
    for_each_subexpr(e, &mut |sub| find_len_meaning(sub, out));
}

// --- Variants missing an operation (the data-definition template) ----------
//
// A base class with subclasses is a data definition with variants
// (`Part = Motor | Servo | Buzzer`), and a method that several variants
// define is an operation over that definition. The design-recipe template
// for such an operation has one case per variant; in method-per-subclass
// Python the cases are the sibling definitions. A variant with no case fails
// only when one reaches the call (`AttributeError` at run time, possibly on
// the third item of a list that worked for the first two), so this names it
// up front, at the class that lacks the method — the earliest recipe step
// where the program diverges from what its data definition would derive.
//
// Fires when at least two siblings define the method and another sibling
// neither defines nor inherits it. One sibling alone is a private method
// (`Motor.reverse`), not an operation over `Part`. Dunders are not
// operations over the data and are skipped. Advisory, like every lint: a
// program that never tells a Buzzer to `stop()` is a correct program.
//
// The "one case per variant" obligation is the design-recipe idea (HtDP,
// Sperber's DMdA — NOTICE, ideas only). The check, its wording, and its
// examples are ours: the examples are drawn from the robot kit the programs
// run on, not from the textbooks' shapes, so nothing here restates their
// material.

/// (line, span, message) per subclass that lacks a method two or more of
/// its siblings define and that no ancestor provides. Anchored at the
/// lacking class, where the recipe says the fix goes.
pub fn variant_missing_method_warnings(stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    struct Class<'a> {
        base: Option<&'a str>,
        methods: Vec<&'a str>,
        line: usize,
        span: (usize, usize),
    }
    let mut classes: Vec<(&str, Class)> = Vec::new();
    for s in stmts {
        if let StmtKind::ClassDef {
            name,
            base,
            methods,
            ..
        } = &s.kind
        {
            classes.push((
                name.as_str(),
                Class {
                    base: base.as_deref(),
                    methods: methods.iter().map(|m| m.name.as_str()).collect(),
                    line: s.line,
                    span: s.span,
                },
            ));
        }
    }
    let find = |n: &str| classes.iter().find(|(c, _)| *c == n).map(|(_, c)| c);
    // Does `name` or any ancestor define `method`? The walk is bounded: a
    // cycle in `base` is rejected elsewhere, but never spin on one here.
    let provides = |name: &str, method: &str| -> bool {
        let mut cur = Some(name);
        for _ in 0..=classes.len() {
            let Some(c) = cur.and_then(find) else {
                return false;
            };
            if c.methods.contains(&method) {
                return true;
            }
            cur = c.base;
        }
        false
    };
    let mut out = Vec::new();
    for (base_name, _) in &classes {
        // The direct subclasses are the variants of this data definition.
        let variants: Vec<&(&str, Class)> = classes
            .iter()
            .filter(|(_, c)| c.base == Some(*base_name))
            .collect();
        if variants.len() < 2 {
            continue;
        }
        // Operations = methods two or more variants define that the base
        // (or its ancestors) does not already provide.
        let mut ops: Vec<&str> = Vec::new();
        for (_, c) in &variants {
            for m in &c.methods {
                if m.starts_with("__") || ops.contains(m) || provides(base_name, m) {
                    continue;
                }
                let defined_by = variants
                    .iter()
                    .filter(|(_, v)| v.methods.contains(m))
                    .count();
                if defined_by >= 2 {
                    ops.push(m);
                }
            }
        }
        for (vname, v) in &variants {
            for m in &ops {
                if provides(vname, m) {
                    continue;
                }
                let have: Vec<&str> = variants
                    .iter()
                    .filter(|(_, o)| o.methods.contains(m))
                    .map(|(n, _)| *n)
                    .collect();
                out.push((
                    v.line,
                    v.span,
                    format!(
                        "{base_name} also has {vname}: {} define {m}(), and {vname} has \
                         no {m}() of its own or from {base_name}",
                        join_names(&have)
                    ),
                ));
            }
        }
    }
    out.sort_by_key(|(line, _, _)| *line);
    out
}

fn join_names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

// --- The Mojo-bridge profile -------------------------------------------------
//
// `p2w check --profile mojo`: findings for constructs OUTSIDE the Python∩Mojo
// intersection. p2w programs stay valid Python ALWAYS; a program with no
// findings here is additionally believed valid Mojo 1.0 (with the shipped
// `tools/mojo/p2w_prelude.mojo` aliasing the lowercase type names). "Believed"
// is honest: this v1 list covers what Mojo 1.0 documents as absent or
// different; the planned differential job (compile profile-clean oracle
// programs with the real, now-Apache-2.0 Mojo compiler) is what will refine
// it. See docs/MOJO_BRIDGE.md for the whole story and its reopen conditions.

/// Findings for the Mojo-bridge profile: (line, span, message) per construct
/// that keeps this program from ALSO being a valid Mojo program.
pub fn mojo_profile_warnings(source: &str, stmts: &[Stmt]) -> Vec<(usize, (usize, usize), String)> {
    let mut out = Vec::new();
    // f-strings desugar at parse (to `+`/str() chains), so the AST cannot see
    // them — the token stream can. Mojo 1.0 has no f-strings.
    if let Ok(tokens) = crate::lexer::lex(source) {
        for t in &tokens {
            if matches!(t.tok, crate::lexer::Tok::FStr(_)) {
                out.push((
                    t.line,
                    (t.start, t.end),
                    "Mojo has no f-strings — build this text with `+` and `str(...)` \
                     to keep the program Mojo-ready"
                        .to_string(),
                ));
            }
        }
    }
    walk_mojo(stmts, &mut out);
    // Mojo's variable rule IS the type-churn rule (a name keeps its first
    // type), so those findings are part of this profile verbatim.
    out.extend(type_churn_warnings(stmts));
    out.sort_by_key(|(line, _, _)| *line);
    out
}

fn walk_mojo(stmts: &[Stmt], out: &mut Vec<(usize, (usize, usize), String)>) {
    for s in stmts {
        match &s.kind {
            StmtKind::ClassDef { name, .. } => out.push((
                s.line,
                s.span,
                format!(
                    "Mojo doesn't have classes yet (its structs are close, but \
                     inheritance has no Mojo form) — `class {name}` keeps this \
                     program Python-only for now"
                ),
            )),
            StmtKind::Import(names) => {
                for n in names {
                    if n.split_once(" as ").map_or(n.as_str(), |(m, _)| m) == "random" {
                        out.push((
                            s.line,
                            s.span,
                            "Python's `random` module has no direct Mojo equivalent — \
                             the p2w prelude doesn't map it yet"
                                .to_string(),
                        ));
                    }
                }
            }
            _ => {}
        }
        stmt_exprs(s, &mut |e| find_mojo_exprs(e, out));
        for_each_child_block(s, |b, _| walk_mojo(b, out));
    }
}

/// Scalars that make one visible character out of SEVERAL code points —
/// where Python (code points) and Mojo (graphemes) count text differently,
/// so the same loop prints different numbers: SILENT divergence, the class
/// the bridge must refuse. Combining diacritics, the zero-width joiner,
/// variation selectors, skin-tone modifiers. Not a full UAX #29 table —
/// the differential job is the backstop for what this misses.
fn is_grapheme_splitting(c: char) -> bool {
    matches!(u32::from(c),
        0x0300..=0x036F      // combining diacritical marks
        | 0x200D             // zero-width joiner (emoji sequences)
        | 0xFE00..=0xFE0F    // variation selectors
        | 0x1F3FB..=0x1F3FF  // skin-tone modifiers
    )
}

fn find_mojo_exprs(e: &Expr, out: &mut Vec<(usize, (usize, usize), String)>) {
    // A literal whose text splits into different counts per language is
    // refused OUTRIGHT: iterating or measuring it would RUN on both sides
    // and print different answers — worse than failing to compile.
    if let ExprKind::Str(text) = &e.kind
        && text.chars().any(is_grapheme_splitting)
    {
        out.push((
            e.line,
            e.span,
            "this text contains joining or combining marks — Python counts its              pieces (code points) while Mojo counts what a person sees              (graphemes), so the SAME program would print different numbers.              Not Mojo-ready"
                .to_string(),
        ));
    }
    // len() of a string is a hard ERROR in Mojo 1.0 (UTF-8 makes one length
    // ambiguous; Python's len(str) means code points). Flagged when the
    // argument is visibly a string; dynamic cases are the differential
    // job's to find.
    if let ExprKind::Call(name, args) = &e.kind
        && name == "len"
        && matches!(args.first().map(|a| &a.kind), Some(ExprKind::Str(_)))
    {
        out.push((
            e.line,
            e.span,
            "Mojo refuses len() of a string (UTF-8 makes one length ambiguous), \
             so this program can't cross — count something else, or keep it \
             Python-only"
                .to_string(),
        ));
    }
    if let ExprKind::List(items) = &e.kind {
        let mut kinds = items.iter().filter_map(mojo_lit_kind);
        if let Some(first) = kinds.next()
            && let Some(other) = kinds.find(|k| *k != first)
        {
            out.push((
                e.line,
                e.span,
                format!(
                    "this list mixes {first} and {other} — a Mojo list holds ONE \
                     element type. Use a tuple for a few different things, or make \
                     the elements the same type"
                ),
            ));
        }
    }
    for_each_subexpr(e, &mut |sub| find_mojo_exprs(sub, out));
}

/// The literal kind of an element, for the homogeneity check — non-literals
/// return None and are not judged (a variable's type isn't knowable here).
fn mojo_lit_kind(e: &Expr) -> Option<&'static str> {
    match &e.kind {
        ExprKind::Int(_) => Some("int"),
        ExprKind::Float(_) => Some("float"),
        ExprKind::Bool(_) => Some("bool"),
        ExprKind::Str(_) => Some("str"),
        ExprKind::NoneLit => Some("None"),
        _ => None,
    }
}

/// Visit each DIRECT subexpression of `e` (one level; callers recurse).
fn for_each_subexpr(e: &Expr, f: &mut impl FnMut(&Expr)) {
    match &e.kind {
        ExprKind::Unary(_, x) | ExprKind::Attr(x, _) | ExprKind::Kwarg(_, x) => f(x),
        ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => {
            f(a);
            f(b);
        }
        ExprKind::Chain(_, parts, _) => parts.iter().for_each(&mut *f),
        ExprKind::Call(_, xs) | ExprKind::List(xs) | ExprKind::Tuple(xs) => {
            for x in xs {
                f(x);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                f(k);
                f(v);
            }
        }
        ExprKind::MethodCall(o, _, xs) => {
            f(o);
            for x in xs {
                f(x);
            }
        }
        ExprKind::Slice {
            obj,
            start,
            stop,
            step,
        } => {
            f(obj);
            for x in [start, stop, step].into_iter().flatten() {
                f(x);
            }
        }
        ExprKind::IfExp { cond, then, orelse } => {
            f(cond);
            f(then);
            f(orelse);
        }
        ExprKind::ListComp { element, clauses } | ExprKind::SetComp { element, clauses } => {
            f(element);
            for c in clauses {
                match c {
                    CompClause::For { iter, .. } => f(iter),
                    CompClause::If(cond) => f(cond),
                }
            }
        }
        ExprKind::DictComp {
            key,
            value,
            clauses,
        } => {
            f(key);
            f(value);
            for c in clauses {
                match c {
                    CompClause::For { iter, .. } => f(iter),
                    CompClause::If(cond) => f(cond),
                }
            }
        }
        _ => {}
    }
}

/// The fading ladder for a promoted type ERROR, keyed by its stable code
/// (`CompileError::code`). Tables from TYPE_ERROR_MESSAGES.md.
pub fn error_scaffold(code: &str) -> Option<Scaffold> {
    Some(match code {
        "type.str-plus-number" => Scaffold {
            question: "Is that value a number, or text that looks like a number?",
            hint: "Quotes make text. Python can join text to text and add numbers to \
                   numbers, but it can't add a number to text.",
            fix: "int(...) turns the text into a number first — e.g. `int(age) + 1`.",
        },
        "type.calling-a-value" => Scaffold {
            question: "What did the earlier line put in this name?",
            hint: "Round brackets after a name mean \"run this function\". This name holds \
                   a plain value, and a value isn't something that runs.",
            fix: "If you meant to multiply, write `name * 3`. If you meant a function, it \
                  needs a `def` with that name — and a different name for the value.",
        },
        "type.annotation-contradicted" => Scaffold {
            question: "You wrote a type after the name. Is the value on this line that kind \
                       of thing?",
            hint: "`: int` is a promise about what this name will hold. This value breaks \
                   the promise on the same line you made it.",
            fix: "Change the value to match the promise (e.g. start a count at `0`), or \
                  change the label to what you meant (e.g. `: str` for text).",
        },
        "type.return-contradicts-signature" => Scaffold {
            question: "The def line promises `-> ...`. What kind of thing does this `return` \
                       actually hand back?",
            hint: "str(...) and joining text make text; arithmetic makes numbers. The \
                   promise and the return have to agree.",
            fix: "Return the promised kind of thing, or change the `-> ...` to what you \
                  really want to give back.",
        },
        "type.argument-contradicts-signature" => Scaffold {
            question: "The def line says what each parameter should be. Is what you're \
                       passing that kind of thing?",
            hint: "The function is fine — it's this call that hands it the wrong kind of \
                   thing. Quotes make text; plain digits make a number.",
            fix: "Pass the kind the parameter asks for, e.g. `area(3, 4)` without the \
                  quotes — or int(...) to convert text that holds a number.",
        },
        "type.missing-return" => Scaffold {
            question: "Which situation makes this function skip its `return`? What should it \
                       give back then?",
            hint: "Every path through a function should hand something back. An `if` \
                   without an `else` is a path that returns nothing — Python quietly hands \
                   back None there.",
            fix: "Add an `else:` that returns the same kind of thing, or put a final \
                  `return ...` after the `if`.",
        },
        "type.unit-and-number" => Scaffold {
            question: "Is 12 millimetres or 12 inches? How would the program know?",
            hint: "A distance remembers its unit; a plain number doesn't have one. Before \
                   they can be added or compared, the number needs its unit.",
            fix: "Wrap the number in its unit, like `d < mm(200)` instead of `d < 200`.",
        },
        "type.unit-equals-number" => Scaffold {
            question: "Can a distance ever be the same thing as a plain number?",
            hint: "Python doesn't stop you asking: it just answers False, every time. That's \
                   why the check is useless as written.",
            fix: "Say which unit the number is: `d == inches(12)`.",
        },
        "type.unit-mismatch" => Scaffold {
            question: "What would 3 inches plus 4 degrees be?",
            hint: "A distance and an angle measure different things, so there's no sum and \
                   no bigger one. Check that each value is the kind you meant.",
            fix: "Use two distances (or two angles); if one came from the wrong sensor or \
                  function, change that line.",
        },
        "type.unit-times-unit" => Scaffold {
            question: "What is 3 inches times 3 inches? Is that still a length?",
            hint: "A length times a length is an area, a different kind of thing, and areas \
                   aren't a unit here yet.",
            fix: "Multiply by a plain number to scale: `d * 2` is twice as far.",
        },
        "type.comparing-text-with-number" => Scaffold {
            question: "Is a word bigger than 5? What would that even mean?",
            hint: "`<` and `>` order two numbers, or two pieces of text alphabetically — \
                   there's no order between a word and a number.",
            fix: "Compare two numbers (int(...) converts numeric text) or two pieces of \
                  text.",
        },
        "type.indexing-a-single-value" => Scaffold {
            question: "Square brackets pull one item out of a group. What group is this name?",
            hint: "The earlier line gave it a single value, not a list. A single value has \
                   no first item — it IS the value.",
            fix: "Use the name on its own. If you meant a list, write `name = [42]`.",
        },
        "type.len-of-single-value" => Scaffold {
            question: "len() counts how many things are in a group. Is this name a group?",
            hint: "The earlier line gave it one value. One number isn't a group of things \
                   to count.",
            fix: "If you meant the number itself, use it directly. If you meant a group, \
                  start it as a list: `name = [ ... ]`.",
        },
        "type.for-over-single-value" => Scaffold {
            question: "A loop steps through the items of a group. What group did you want \
                       it to step through?",
            hint: "The earlier line gave this name one value. To count up to it, a loop \
                   needs range(); to visit items, it needs a list, some text, a dict or a set.",
            fix: "`for i in range(name):` counts from 0 up to it. `for x in [ ... ]:` visits \
                  items.",
        },
        "type.str-in-arithmetic" => Scaffold {
            question: "\"ab\" + \"cd\" gives \"abcd\". What would \"abcd\" - \"cd\" mean — \
                       remove it from the end, from anywhere, or every copy?",
            hint: "That's exactly why it isn't allowed: there's more than one sensible \
                   answer, so Python makes you say which you want.",
            fix: "`text.replace(\"world\", \"\")` removes it; `text[:5]` keeps the first \
                  five letters. If the values were meant to be numbers, int(...) first.",
        },
        _ => return None,
    })
}

/// Which diagnostic produced a lint — used to look up its fix scaffold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintKind {
    Typo,
    UndefinedName,
    TypeChurn,
    UnusedLocal,
    MutableDefault,
    UnreachableCode,
    ShadowedBuiltin,
    SelfComparison,
    /// len() of visibly non-ASCII text — the string-length-is-three-questions
    /// lesson, taught where it is true instead of hidden (see
    /// `string_length_meaning_warnings`).
    StringLengthMeaning,
    /// A component API def reaching outside its component (step 5d) — the
    /// encapsulation teacher and the WIT/PXC conversion precondition.
    ComponentUnclean,
    /// A subclass lacking a method its siblings share — the data-definition
    /// template has one case per variant (see
    /// `variant_missing_method_warnings`).
    VariantMissingMethod,
    /// A bare first assignment (`total = 0`) where an annotated one
    /// (`total: int = 0`) would mark the declaration as a declaration — see
    /// `implicit_declaration_warnings`.
    ImplicitDeclaration,
    /// A function assigns a module name without `global`, then reads it
    /// first: UnboundLocalError at run time (see `unbound_local_warnings`).
    UnboundLocal,
}

impl LintKind {
    /// Every lint kind, so the code registry (`codes.rs`) can check each has a
    /// stable number. `_exhaustive` stops this list going stale: adding a
    /// variant without listing it here fails to compile.
    pub const ALL: &[LintKind] = &[
        LintKind::Typo,
        LintKind::UndefinedName,
        LintKind::TypeChurn,
        LintKind::UnusedLocal,
        LintKind::MutableDefault,
        LintKind::UnreachableCode,
        LintKind::ShadowedBuiltin,
        LintKind::SelfComparison,
        LintKind::StringLengthMeaning,
        LintKind::ComponentUnclean,
        LintKind::VariantMissingMethod,
        LintKind::ImplicitDeclaration,
        LintKind::UnboundLocal,
    ];
}

#[allow(dead_code)]
fn _exhaustive(k: LintKind) -> usize {
    match k {
        LintKind::Typo => 0,
        LintKind::UndefinedName => 1,
        LintKind::TypeChurn => 2,
        LintKind::UnusedLocal => 3,
        LintKind::MutableDefault => 4,
        LintKind::UnreachableCode => 5,
        LintKind::ShadowedBuiltin => 6,
        LintKind::SelfComparison => 7,
        LintKind::StringLengthMeaning => 8,
        LintKind::ComponentUnclean => 9,
        LintKind::VariantMissingMethod => 10,
        LintKind::ImplicitDeclaration => 11,
        LintKind::UnboundLocal => 12,
    }
}

/// A fading hint ladder for a concept-bearing lint. Rungs are least-help-first;
/// the student stops at whichever they can solve from.
#[derive(Debug, Clone, Copy)]
pub struct Scaffold {
    /// A guiding question that orients attention to the concept (no answer).
    pub question: &'static str,
    /// A narrower nudge for a student still stuck after the question.
    pub hint: &'static str,
    /// The concrete fix, shown only on request (the escape hatch).
    pub fix: &'static str,
}

/// The fix scaffold for a lint kind, or `None` for the mechanical / advisory
/// lints with no single concept to teach (a spelling typo, dead code after a
/// `return`, an undefined name, a type churn).
pub fn scaffold(kind: LintKind) -> Option<Scaffold> {
    Some(match kind {
        LintKind::StringLengthMeaning => Scaffold {
            question: "Three different things could be called this string's 'length': the                        characters a person sees, the code points Python counts, or the bytes                        it takes in memory. Which one do you mean?",
            hint: "Python's len() always counts CODE POINTS: len('café') is 4, and one emoji                    like '🦀' counts as 1 even though it is 4 bytes. For plain ASCII text all                    the answers agree — accents and emoji are where they split.",
            fix: "len(s) is the Python answer (code points), and that is what runs here. Some                   languages answer differently — Mojo makes you say which length you mean, and                   its loops count characters a person sees — but for everyday text the counting                   loop agrees everywhere: n = 0, then for c in s: n = n + 1.",
        },
        LintKind::MutableDefault => Scaffold {
            question: "This list (or dict) is made once and shared by EVERY call to the \
                       function. How could you give each call its own fresh one?",
            hint: "Start the parameter at `None` instead of `[]`, then create the list on the \
                   first line inside the function.",
            fix: "Change the default to `None` (e.g. `acc=None`), then make the first line \
                  `if acc is None:` and set `acc = []` inside it.",
        },
        LintKind::ShadowedBuiltin => Scaffold {
            question: "This variable has the same name as a built-in tool. If you renamed it, \
                       what name would still say what it holds?",
            hint: "Pick a name that describes the data — like `items`, `values`, or `numbers` \
                   — instead of the built-in's name.",
            fix: "Rename the variable everywhere it appears (e.g. `list` → `items`) so the \
                  built-in still works.",
        },
        LintKind::UnusedLocal => Scaffold {
            question: "You set this variable but nothing ever uses its value. What did you plan \
                       to do with it?",
            hint: "Did you mean to send it back with `return`, show it with `print(...)`, or \
                   use it on the next line?",
            fix: "Either use the value (e.g. `return <name>` / `print(<name>)`), or delete the \
                  line if it was left over.",
        },
        LintKind::SelfComparison => Scaffold {
            question: "This compares (or assigns) something to itself, so the result never \
                       changes. What did you actually mean to use on one side?",
            hint: "Look at both sides — one of them is probably meant to be a different \
                   variable or value.",
            fix: "Replace one side with what you meant to check against (e.g. `count == limit`, \
                  not `count == count`).",
        },
        LintKind::ComponentUnclean => Scaffold {
            question: "One of this component's defs reaches for something outside the \
                       component. If someone dropped the component onto a DIFFERENT page, \
                       would that thing be there?",
            hint: "A component may only use its own parameters and locals, its sibling defs, \
                   built-in tools, and ids or field keys that start with its own name. \
                   Anything from outside must come in through a parameter.",
            fix: "Add a parameter for the outside value and pass it in where the def is \
                  called — or, if it's an id or field key, rename it to start with the \
                  component's own id.",
        },
        LintKind::VariantMissingMethod => Scaffold {
            question: "A class with subclasses is a list of kinds: a Part is a Motor, a Servo, \
                       or a Buzzer. When the program tells a Part to stop(), which of the \
                       kinds can do it?",
            hint: "Two of the kinds define the method and one does not. A missing method only \
                   fails when that kind reaches the call — the Buzzer in a list of parts \
                   stops the program with AttributeError after the others worked.",
            fix: "Either give the missing kind its own def of the method, or define the method \
                  once on the base class so every kind inherits it, overriding it only where \
                  a kind differs.",
        },
        LintKind::ImplicitDeclaration => Scaffold {
            question: "This is the first time this name is used — is it being CREATED here, \
                       or is this meant to update something that already exists?",
            hint: "A name's first assignment is where it's created. Python lets you say that \
                   out loud instead of leaving it to look the same as every later rebinding.",
            fix: "Add a type after the name: `total = 0` becomes `total: int = 0`. Still \
                  ordinary Python (PEP 526) — nothing about how the program runs changes.",
        },
        LintKind::UnboundLocal => Scaffold {
            question: "Inside this function, is this name the program's variable, or a new \
                       one that belongs only to the function?",
            hint: "When a function assigns a name anywhere in its body, Python makes that \
                   name the function's own variable for the whole function, even on the \
                   lines before the assignment. Reading it first finds no value yet.",
            fix: "To change the program's variable, add `global name` (with your variable's \
                  name) as the first line of the function. Or pass the value in as a \
                  parameter and `return` the new one.",
        },
        LintKind::Typo
        | LintKind::UndefinedName
        | LintKind::UnreachableCode
        | LintKind::TypeChurn => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diags(src: &str) -> Vec<String> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        typo_diagnostics(&stmts)
            .iter()
            .map(|e| e.to_string())
            .collect()
    }

    fn cycles(src: &str) -> bool {
        let toks = crate::lexer::lex(src).unwrap();
        may_form_cycle(&crate::parser::parse(&toks).unwrap())
    }

    #[test]
    fn cycle_free_programs_are_recognized() {
        // Construction + scalar mutation + comprehensions can't cycle.
        assert!(!cycles(
            "xs = [1, 2, 3]\nxs.append(4)\nys = [x * x for x in xs]\n"
        ));
        assert!(!cycles("xs = [1, 2]\nxs[0] = 99\n"));
        assert!(!cycles("d = {n: n * n for n in range(3)}\n"));
    }

    #[test]
    fn container_holding_a_reference_may_cycle() {
        // Appending/storing a (possibly heap) value is the cycle source.
        assert!(cycles("a = []\nb = a\na.append(b)\n")); // self-reference
        assert!(cycles("a = []\nd = {}\nd[0] = a\n")); // dict holds a list
        assert!(cycles("xs = []\nys = [1]\nxs.append(ys)\n")); // list of lists
    }

    #[test]
    fn suggests_print_for_pint() {
        let d = diags("pint(\"hi\")\n");
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].contains("did you mean `print`"), "{}", d[0]);
        assert!(d[0].contains("line 1"));
    }

    #[test]
    fn typo_diagnostic_spans_the_misspelled_name() {
        let src = "x = 1\nresult = pint(x)\n";
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        let d = typo_diagnostics(&stmts);
        assert_eq!(d.len(), 1, "{d:?}");
        let (s, e) = d[0].span.expect("typo should carry the name's span");
        assert_eq!(&src[s..e], "pint"); // squiggles exactly the bad name
    }

    #[test]
    fn nested_calls_are_checked() {
        let d = diags("for i in range(3):\n    pint(i)\n");
        assert!(
            d.iter().any(|m| m.contains("did you mean `print`")),
            "{d:?}"
        );
    }

    #[test]
    fn user_defined_functions_are_not_flagged() {
        // `greet` is defined, so calling it is fine; `print` is a real builtin.
        let d = diags("def greet():\n    print(\"hi\")\n\ngreet()\n");
        assert!(d.is_empty(), "{d:?}");
    }

    #[test]
    fn unknown_but_not_a_near_miss_is_left_alone() {
        // Not close to any known name — probably a function they'll define.
        let d = diags("frobnicate(3)\n");
        assert!(d.is_empty(), "{d:?}");
    }

    #[test]
    fn correct_builtins_are_not_flagged() {
        let d = diags("print(len(range(3)))\n");
        assert!(d.is_empty(), "{d:?}");
    }

    fn sets(src: &str) -> Vec<String> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        set_typed_names(&stmts)
    }

    #[test]
    fn set_literals_and_calls_are_sets() {
        assert_eq!(sets("a = {1, 2, 3}\n"), vec!["a"]);
        assert_eq!(sets("a = set([1, 2])\n"), vec!["a"]);
        assert_eq!(sets("a = set()\n"), vec!["a"]);
        // Set comprehension is a first-class SetComp node.
        assert_eq!(sets("a = {x for x in range(3)}\n"), vec!["a"]);
    }

    #[test]
    fn set_operators_propagate_through_the_fixed_point() {
        // c depends on a and b, which are sets — the fixed point must catch it
        // regardless of how the assignment chain is ordered.
        assert_eq!(
            sets("a = {1, 2}\nb = {2, 3}\nc = a & b\nd = c | a\n"),
            vec!["a", "b", "c", "d"]
        );
    }

    #[test]
    fn non_sets_are_not_flagged() {
        // Bitwise/arith over ints, lists, and dicts are NOT sets.
        let s = sets("flags = 6 & 3\nn = 10 - 1\nxs = [1, 2]\nd = {1: 2}\n");
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn set_methods_and_annotation_count() {
        assert_eq!(
            sets("a = {1}\nb = a.union({2})\n"),
            vec!["a", "b"],
            "method result is a set"
        );
        // A `: set` annotation marks it even if the rhs is opaque (a param, say).
        assert_eq!(sets("s: set = make_it()\n"), vec!["s"]);
    }

    /// The operator chars at the returned spans, for readable assertions.
    fn op_chars(src: &str) -> Vec<char> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        set_operator_spans(&stmts)
            .into_iter()
            .map(|(s, _)| src[s..].chars().next().unwrap())
            .collect()
    }

    fn spans(src: &str) -> Vec<(usize, usize)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        set_operator_spans(&stmts)
    }

    #[test]
    fn operator_spans_point_at_set_operators_only() {
        // a=10, b={1,2}, c={3}; only the `&` is a set op (a&b would be int — but
        // a is not a set, so excluded). Here b & c both sets → the `&` spans.
        let src = "b = {1, 2}\nc = {3}\nx = b & c\n";
        assert_eq!(op_chars(src), vec!['&']);
        // The span actually lands on the `&` character.
        let (s, e) = spans(src)[0];
        assert_eq!(&src[s..e], "&");
    }

    #[test]
    fn operator_spans_are_precedence_and_paren_correct() {
        // (A | B) & C with all sets: both operators are set ops.
        let src = "A = {1}\nB = {2}\nC = {3}\nx = (A | B) & C\n";
        assert_eq!(op_chars(src), vec!['|', '&']);
        // Set literal operand and set(...) result, no set-typed names needed.
        assert_eq!(op_chars("x = {1, 2} - set([2])\n"), vec!['-']);
    }

    #[test]
    fn non_set_operators_have_no_spans() {
        // Int bitwise / subtraction, and a set mixed with a non-set, are excluded.
        assert!(op_chars("x = 6 & 3\n").is_empty());
        assert!(op_chars("n = 10 - 1\n").is_empty());
        assert!(op_chars("s = {1}\nx = s - 1\n").is_empty());
    }

    fn churn(src: &str) -> Vec<(usize, String)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        type_churn_warnings(&stmts)
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn churn_flags_cross_category_reuse() {
        // number -> text: the classic confusing reuse.
        let w = churn("x = 1\nprint(x)\nx = \"hi\"\nprint(x)\n");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].0, 3); // the line of the conflicting assignment
        assert!(w[0].1.contains("'x'") && w[0].1.contains("number") && w[0].1.contains("string"));
        // The canonical age pattern (text -> number via int()) surfaces — this
        // is the data the reject-vs-demote decision wants.
        assert_eq!(churn("age = input()\nage = int(age)\n").len(), 1);
        // list -> number is churn too.
        assert_eq!(churn("xs = [1, 2]\nxs = 5\n").len(), 1);
    }

    #[test]
    fn churn_does_not_cry_wolf() {
        // Numeric progression (int -> float) is NOT churn — both are numbers.
        assert!(churn("avg = 0\navg = total / n\n").is_empty());
        // Same-category reassignment (accumulator) — never fires.
        assert!(churn("total = 0\ntotal = total + 5\ntotal = total * 2\n").is_empty());
        // A dynamic source (unknown category) never triggers a warning.
        assert!(churn("x = something()\nx = other()\n").is_empty());
        assert!(churn("x = 1\nx = f(x)\n").is_empty());
        // One warning per name, not one per later assignment.
        assert_eq!(churn("x = 1\nx = \"a\"\nx = \"b\"\nx = \"c\"\n").len(), 1);
    }

    fn undef(src: &str) -> Vec<(usize, String)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        undefined_name_warnings(&stmts)
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn undef_flags_never_bound_names() {
        // A read of a name set nowhere.
        let w = undef("print(total)\n");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].0, 1);
        assert!(w[0].1.contains("`total`"));
        // A near-miss of an in-scope name suggests it.
        let w2 = undef("score = 10\nprint(scoer)\n");
        assert_eq!(w2.len(), 1);
        assert!(w2[0].1.contains("did you mean `score`"), "{}", w2[0].1);
        // Undefined inside a function body.
        assert_eq!(undef("def f(a):\n    return a + b\n").len(), 1);
    }

    #[test]
    fn undef_does_not_cry_wolf() {
        // Every legit binding form marks a name defined:
        assert!(undef("x = 1\nprint(x)\n").is_empty()); // assign
        assert!(undef("x: int = 1\nprint(x)\n").is_empty()); // annassign
        assert!(undef("for i in range(3):\n    print(i)\n").is_empty()); // loop var
        assert!(undef("for w in [1, 2]:\n    print(w)\n").is_empty()); // foreach var
        assert!(undef("a, b = 1, 2\nprint(a + b)\n").is_empty()); // unpack targets
        assert!(undef("def g(n):\n    return n * 2\nprint(g(3))\n").is_empty()); // param + def name
        assert!(undef("import math\nprint(math.pi)\n").is_empty()); // import name
        assert!(undef("ys = [x * 2 for x in [1, 2]]\nprint(ys)\n").is_empty()); // comp var
        assert!(undef("print(len([1, 2]))\n").is_empty()); // builtin call
        // Reassignment reading itself is fine (bound in scope).
        assert!(undef("t = 0\nt = t + 1\nprint(t)\n").is_empty());
        // A forward reference is deliberately NOT flagged (over-approximate).
        assert!(undef("print(y)\ny = 5\n").is_empty());
        // A function reads a module global.
        assert!(undef("g = 10\ndef f():\n    return g\n").is_empty());
        // self + attributes inside a method.
        assert!(
            undef("class C:\n    def __init__(self):\n        self.n = 0\n    def get(self):\n        return self.n\n")
                .is_empty()
        );
        // Handler-as-value: a def name passed as an argument.
        assert!(undef("def boom():\n    return 0\non_click(boom)\n").is_empty());
    }

    fn unused(src: &str) -> Vec<(usize, String)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        unused_assignment_warnings(&stmts)
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn unused_flags_dead_locals() {
        // A local set and never read → the forgotten-return smell.
        let w = unused("def f():\n    result = 1 + 2\n    return 5\n");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].0, 2);
        assert!(w[0].1.contains("`result`"));
        // Inside a method too.
        assert_eq!(
            unused("class C:\n    def m(self):\n        tmp = 9\n        return 0\n").len(),
            1
        );
    }

    #[test]
    fn unused_does_not_cry_wolf() {
        // Used locals never fire.
        assert!(unused("def f():\n    x = 1\n    return x\n").is_empty());
        // Self-referential accumulator (reads itself) — not dead.
        assert!(unused("def f():\n    t = 0\n    t = t + 1\n    return t\n").is_empty());
        // Read in another branch counts.
        assert!(
            unused("def f(c):\n    x = 1\n    if c:\n        return x\n    return 0\n").is_empty()
        );
        // Closure read (nested function) suppresses it.
        assert!(
            unused(
                "def outer():\n    n = 5\n    def inner():\n        return n\n    return inner\n"
            )
            .is_empty()
        );
        // `_`-prefixed is a deliberate throwaway.
        assert!(unused("def f():\n    _tmp = compute()\n    return 0\n").is_empty());
        // Loop vars, unpack targets, and params are NOT flagged.
        assert!(unused("def f():\n    for i in range(3):\n        print(\"hi\")\n").is_empty());
        assert!(unused("def f(pair):\n    a, b = pair\n    return a\n").is_empty());
        assert!(unused("def f(unused_param):\n    return 1\n").is_empty());
        // Module/class level is never flagged (conservative by design).
        assert!(unused("answer = 42\n").is_empty());
        // Used via attribute/index still counts as a read.
        assert!(unused("def f():\n    xs = [1, 2]\n    return xs[0]\n").is_empty());
    }

    fn mut_def(src: &str) -> Vec<(usize, String)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        mutable_default_warnings(&stmts)
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn mutable_default_flags_shared_containers() {
        // The classic footgun: a list default shared across calls.
        let w = mut_def("def add(x, acc=[]):\n    acc.append(x)\n    return acc\n");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].0, 1);
        assert!(
            w[0].1.contains("`acc`") && w[0].1.contains("a list"),
            "{}",
            w[0].1
        );
        // Dict and set literals + constructor calls also fire, on the right param.
        assert_eq!(mut_def("def f(a, b={}):\n    return b\n").len(), 1);
        assert_eq!(mut_def("def f(s=set()):\n    return s\n").len(), 1);
        assert_eq!(mut_def("def f(d=dict()):\n    return d\n").len(), 1);
    }

    #[test]
    fn mutable_default_does_not_cry_wolf() {
        // Immutable defaults are all fine.
        assert!(
            mut_def("def f(n=0, name=\"x\", flag=None, pair=(1, 2)):\n    return n\n").is_empty()
        );
        // No defaults at all.
        assert!(mut_def("def f(a, b):\n    return a + b\n").is_empty());
    }

    fn unreach(src: &str) -> Vec<(usize, String)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        unreachable_code_warnings(&stmts)
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn unreachable_flags_code_after_exit() {
        // After a return in the same block.
        let w = unreach("def f():\n    return 1\n    print(\"never\")\n");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].0, 3);
        assert!(w[0].1.contains("return"));
        // break / continue in a loop too.
        assert_eq!(
            unreach("for i in range(3):\n    break\n    print(i)\n").len(),
            1
        );
        assert_eq!(
            unreach("for i in range(3):\n    continue\n    print(i)\n").len(),
            1
        );
    }

    #[test]
    fn unreachable_does_not_cry_wolf() {
        // A return as the last statement is fine.
        assert!(unreach("def f():\n    x = 1\n    return x\n").is_empty());
        // A return INSIDE an if does NOT kill code after the if (the else path
        // continues) — this is the precision that keeps it honest.
        assert!(unreach("def f(c):\n    if c:\n        return 1\n    return 2\n").is_empty());
        // Code before the return is reachable.
        assert!(unreach("def f():\n    print(\"hi\")\n    return 1\n").is_empty());
    }

    fn shadow(src: &str) -> Vec<(usize, String)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        shadowed_builtin_warnings(&stmts)
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn shadow_flags_dangerous_builtins() {
        let w = shadow("list = [1, 2, 3]\n");
        assert_eq!(w.len(), 1);
        assert!(w[0].1.contains("`list`"));
        // A loop variable named after a builtin shadows it too.
        assert_eq!(
            shadow("for str in [\"a\", \"b\"]:\n    print(str)\n").len(),
            1
        );
        // Deduped: one warning per shadowed name.
        assert_eq!(shadow("dict = {}\ndict = {1: 2}\n").len(), 1);
    }

    #[test]
    fn shadow_does_not_cry_wolf() {
        // Builtins that ARE common variable names are deliberately allowed.
        assert!(shadow("sum = 0\nfor x in [1, 2]:\n    sum = sum + x\n").is_empty());
        assert!(shadow("max = 10\ntype = \"circle\"\ninput = get()\n").is_empty());
        // An ordinary name is fine.
        assert!(shadow("total = 0\nitems = []\n").is_empty());
    }

    fn decl(src: &str) -> Vec<(usize, String)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        implicit_declaration_warnings(&stmts)
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn implicit_declaration_flags_the_first_bare_assignment_only() {
        // Each name's FIRST bare assignment is flagged, once; the rebind on
        // line 2 is not — it's an update, not a declaration.
        let w = decl("total = 0\ntotal = total + 1\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0].0, 1);
        assert!(w[0].1.contains("total: int"), "{}", w[0].1);
        // A concrete type is suggested for each literal kind.
        assert!(decl("name = \"hello\"\n")[0].1.contains("name: str"));
        assert!(decl("pi = 3.14\n")[0].1.contains("pi: float"));
        assert!(decl("flag = True\n")[0].1.contains("flag: bool"));
        assert!(decl("items = [1, 2]\n")[0].1.contains("items: list"));
        // No guessable type: a generic placeholder, not a wrong guess.
        assert!(decl("x = f()\n")[0].1.contains("x: <type>"));
        // Already annotated: nothing to flag.
        assert!(decl("total: int = 0\n").is_empty());
    }

    #[test]
    fn implicit_declaration_respects_scope_and_bindings() {
        // A parameter and a for-loop target are already bindings.
        assert!(decl("def f(n):\n    return n\n").is_empty());
        assert!(decl("for i in range(5):\n    print(i)\n").is_empty());
        // The SAME name in two different function scopes is "first" in each.
        let w = decl(
            "def f():\n    acc = 0\n    return acc\n\ndef g():\n    acc = 1\n    return acc\n",
        );
        assert_eq!(w.len(), 2, "{w:?}");
        // A name first assigned inside an if/for is still flagged once,
        // where it's first seen (this lint is advisory only — no scoping
        // hazard the way auto-injecting Mojo's `var` would have had).
        let w = decl("if True:\n    total = 0\nelse:\n    total = 1\nprint(total)\n");
        assert_eq!(w.len(), 1, "{w:?}");
    }

    fn selfcmp(src: &str) -> Vec<(usize, String)> {
        let toks = crate::lexer::lex(src).unwrap();
        let (stmts, _) = crate::parser::parse_recovering(&toks);
        self_comparison_warnings(&stmts)
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn self_comparison_flags_redundant_checks() {
        // x == x is always True.
        let w = selfcmp("x = 5\nif x == x:\n    print(\"yes\")\n");
        assert_eq!(w.len(), 1);
        assert!(w[0].1.contains("always True"), "{}", w[0].1);
        // != is always False; attribute/index self-compares count.
        assert!(
            selfcmp("if a != a:\n    pass\n")[0]
                .1
                .contains("always False")
        );
        assert_eq!(selfcmp("if obj.x == obj.x:\n    pass\n").len(), 1);
        // No-op self-assignment.
        let a = selfcmp("x = 1\nx = x\n");
        assert_eq!(a.len(), 1);
        assert!(a[0].1.contains("doesn't do anything"), "{}", a[0].1);
    }

    #[test]
    fn self_comparison_does_not_cry_wolf() {
        // Two calls are NOT self-comparison (could differ / have effects).
        assert!(selfcmp("if roll() == roll():\n    pass\n").is_empty());
        // Comparing two different things is fine.
        assert!(selfcmp("if a == b:\n    pass\n").is_empty());
        // Constant folds (no variable) are left alone.
        assert!(selfcmp("if 1 == 1:\n    pass\n").is_empty());
        // A real reassignment is not a no-op.
        assert!(selfcmp("x = 1\nx = x + 1\n").is_empty());
    }

    #[test]
    fn scaffolds_cover_concept_lints_only() {
        // Concept-bearing lints have a 3-rung ladder.
        for k in [
            LintKind::MutableDefault,
            LintKind::ShadowedBuiltin,
            LintKind::UnusedLocal,
            LintKind::SelfComparison,
            LintKind::VariantMissingMethod,
            LintKind::ImplicitDeclaration,
            LintKind::UnboundLocal,
        ] {
            let s = scaffold(k).expect("concept lint should have a scaffold");
            assert!(!s.question.is_empty() && !s.hint.is_empty() && !s.fix.is_empty());
        }
        // Mechanical / advisory lints have none (nothing to teach, or no single fix).
        for k in [
            LintKind::Typo,
            LintKind::UnreachableCode,
            LintKind::UndefinedName,
            LintKind::TypeChurn,
        ] {
            assert!(scaffold(k).is_none(), "{k:?} should have no scaffold");
        }
    }

    fn variants(src: &str) -> Vec<(usize, String)> {
        variant_missing_method_warnings(&parse(src))
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    #[test]
    fn variant_missing_method_names_the_uncovered_kind() {
        // Part = Motor | Servo | Buzzer; stop() has cases for two of them.
        let src = "class Part:\n    pass\n\nclass Motor(Part):\n    def stop(self):\n        return 3\n\n\
                   class Servo(Part):\n    def stop(self):\n        return 4\n\n\
                   class Buzzer(Part):\n    def beep(self):\n        return 3\n";
        let w = variants(src);
        assert_eq!(w.len(), 1, "{w:?}");
        // Anchored at the class that lacks the case, not at a call site.
        assert_eq!(w[0].0, 12);
        assert_eq!(
            w[0].1,
            "Part also has Buzzer: Motor and Servo define stop(), and Buzzer has no \
             stop() of its own or from Part"
        );
        // Three siblings with the method: the list reads naturally.
        let src = "class S:\n    pass\n\nclass A(S):\n    def f(self):\n        return 1\n\n\
                   class B(S):\n    def f(self):\n        return 1\n\n\
                   class C(S):\n    def f(self):\n        return 1\n\n\
                   class D(S):\n    pass\n";
        let w = variants(src);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].1.contains("A, B and C define f()"), "{}", w[0].1);
    }

    #[test]
    fn variant_missing_method_does_not_cry_wolf() {
        // The base provides it: every kind can answer.
        assert!(
            variants(
                "class Part:\n    def stop(self):\n        return 0\n\n\
             class Motor(Part):\n    def stop(self):\n        return 3\n\n\
             class Servo(Part):\n    def stop(self):\n        return 4\n\n\
             class Buzzer(Part):\n    pass\n"
            )
            .is_empty()
        );
        // One sibling's private method is not an operation over the base.
        assert!(variants(
            "class Part:\n    pass\n\nclass Motor(Part):\n    def reverse(self):\n        return 1\n\n\
             class Servo(Part):\n    pass\n"
        )
        .is_empty());
        // Provided by an intermediate ancestor: Buzzer inherits Mover.stop.
        assert!(variants(
            "class Part:\n    pass\n\nclass Mover(Part):\n    def stop(self):\n        return 0\n\n\
             class Motor(Part):\n    def stop(self):\n        return 3\n\n\
             class Servo(Mover):\n    def stop(self):\n        return 4\n\n\
             class Buzzer(Mover):\n    pass\n"
        )
        .is_empty());
        // Dunders are not operations over the data.
        assert!(variants(
            "class Part:\n    pass\n\nclass Motor(Part):\n    def __init__(self):\n        self.r = 1\n\n\
             class Servo(Part):\n    def __init__(self):\n        self.s = 1\n\n\
             class Buzzer(Part):\n    pass\n"
        )
        .is_empty());
        // Unrelated classes with a shared method name are not variants of anything.
        assert!(variants(
            "class Dog:\n    def speak(self):\n        return 1\n\nclass Cat:\n    def speak(self):\n        return 2\n\n\
             class Rock:\n    pass\n"
        )
        .is_empty());
    }

    #[test]
    fn pass_is_never_flagged() {
        // `pass` is a statement, not a name — the undefined-variable lint (which
        // used to see `Name("pass")`) must not touch it, in a def or a loop.
        assert!(undef("def f():\n    pass\n").is_empty());
        assert!(undef("for i in range(3):\n    pass\n").is_empty());
        // And a `pass` before a `return` is reachable (no unreachable warning).
        assert!(unreach("def f():\n    pass\n    return 1\n").is_empty());
    }

    #[test]
    fn churn_is_scoped_per_function() {
        // `n` as a number in one function and text in another is NOT churn.
        let src = "def a(x):\n    n = 1\n    return n\ndef b(y):\n    n = \"hi\"\n    return n\n";
        assert!(churn(src).is_empty());
        // But churn INSIDE a single function is caught.
        let inside = "def f():\n    v = 1\n    v = \"x\"\n    return v\n";
        assert_eq!(churn(inside).len(), 1);
        // Reassignment inside a branch counts (same scope).
        let branch = "x = 1\nif x > 0:\n    x = \"pos\"\n";
        assert_eq!(churn(branch).len(), 1);
    }

    // --- component-clean (step 5d) ---

    fn parse(src: &str) -> Vec<Stmt> {
        let toks = crate::lexer::lex(src).unwrap();
        crate::parser::parse_recovering(&toks).0
    }

    fn clean(src: &str, group: &[&str], instance: &str) -> Vec<String> {
        let g: Vec<String> = group.iter().map(|s| s.to_string()).collect();
        component_clean_warnings(&parse(src), &g, instance)
            .into_iter()
            .map(|(_, _, m)| m)
            .collect()
    }

    #[test]
    fn component_instances_follow_the_unique_id_scheme() {
        let src = "def grid_set(row, col, value):\n    pass\n\
                   def grid2_set(row, col, value):\n    pass\n\
                   def gridx_set(a):\n    pass\n\
                   def poll_set(a):\n    pass\n";
        let api = vec!["set".to_string(), "show".to_string()];
        // `grid` + `grid2` match; `gridx` (non-digit tail) and `poll` don't.
        assert_eq!(
            component_instances(&parse(src), &api, "grid"),
            vec!["grid", "grid2"]
        );
        assert!(component_instances(&parse(src), &[], "grid").is_empty());
    }

    #[test]
    fn clean_component_passes() {
        // The Grid showcase shape: namespaced selector head, sibling call,
        // params, locals, loop vars, builtins — no warnings.
        let src = "def grid_set(row, col, value):\n    set_text(\"#grid_\" + str(row) + \"_\" + str(col), value)\n\
                   def grid_show(data):\n    for r in range(len(data)):\n        for c in range(len(data[r])):\n            grid_set(r, c, str(data[r][c]))\n";
        assert_eq!(
            clean(src, &["grid_set", "grid_show"], "grid"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn foreign_name_and_foreign_call_flag() {
        let src = "total = 0\ndef helper():\n    pass\n\
                   def grid_set(v):\n    x = total + 1\n    helper()\n    set_text(\"#grid\", str(x))\n";
        let msgs = clean(src, &["grid_set"], "grid");
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert!(msgs[0].contains("`total` lives outside"), "{msgs:?}");
        assert!(msgs[1].contains("`helper` lives outside"), "{msgs:?}");
    }

    #[test]
    fn foreign_selector_and_field_key_flag() {
        let src = "def grid_set(v):\n    set_text(\"#msg\", v)\n    set_field(\"score\", v)\n";
        let msgs = clean(src, &["grid_set"], "grid");
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert!(
            msgs[0].contains("`#msg` is not one of this component's own ids"),
            "{msgs:?}"
        );
        assert!(
            msgs[1].contains("`score` is a shared field key"),
            "{msgs:?}"
        );
    }

    #[test]
    fn sibling_instance_is_still_foreign() {
        // `grid` touching `grid2`'s cell: the digit boundary must catch it.
        let src = "def grid_set(v):\n    set_text(\"#grid2_0_0\", v)\n";
        assert_eq!(clean(src, &["grid_set"], "grid").len(), 1);
    }

    #[test]
    fn own_namespace_and_unprovable_heads_pass() {
        let src = "def poll_bump(option):\n    n = get_field(\"poll_\" + option)\n    set_field(\"poll_\" + option, n)\n    set_text(\"#poll\", n)\n    set_text(\"#\" + option, n)\n    set_text(option, n)\n";
        // Own field key, own root id, computed head (`\"#\" + …`, bare param):
        // nothing provably foreign, so nothing flags.
        assert_eq!(clean(src, &["poll_bump"], "poll"), Vec::<String>::new());
    }

    #[test]
    fn a_from_import_binds_its_name_not_the_encoding() {
        // `from units import Distance` binds `Distance` (the parser encodes
        // it as "units:Distance"); a bare read of it is not undefined.
        let stmts = crate::parser::parse(
            &crate::lexer::lex("from units import Distance\nprint(Distance)\n").unwrap(),
        )
        .unwrap();
        assert!(undefined_name_warnings(&stmts).is_empty());
    }

    #[test]
    fn fstring_selector_heads_are_seen_through_the_desugar() {
        // f"#msg_{v}" desugars to "#msg_" + str(v) — the head still convicts.
        let src = "def grid_set(v):\n    set_text(f\"#msg_{v}\", v)\n";
        assert_eq!(clean(src, &["grid_set"], "grid").len(), 1);
        // f"#grid_{v}" is inside the namespace.
        let ok = "def grid_set(v):\n    set_text(f\"#grid_{v}\", v)\n";
        assert_eq!(clean(ok, &["grid_set"], "grid"), Vec::<String>::new());
        // …and the format(x, "spec") desugar of `{x:spec}` is not a foreign call.
        let spec = "def grid_set(v):\n    set_text(f\"#grid_{v:>3}\", v)\n";
        assert_eq!(clean(spec, &["grid_set"], "grid"), Vec::<String>::new());
    }

    #[test]
    fn helpers_join_the_group_and_are_held_to_it() {
        let src = "def draw_dot(x, y):\n    set_text(\"#draw\", str(x))\n\
                   def draw_move():\n    draw_dot(1, 2)\n    set_text(\"#msg\", \"hi\")\n";
        // draw_move isn't in Draw's recorded API, but it's in the namespace:
        // calling draw_dot is fine (sibling), touching #msg is not.
        let group = component_group(&parse(src), "draw");
        assert_eq!(group, vec!["draw_dot", "draw_move"]);
        let g: Vec<String> = group;
        let msgs: Vec<String> = component_clean_warnings(&parse(src), &g, "draw")
            .into_iter()
            .map(|(_, _, m)| m)
            .collect();
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(msgs[0].contains("`#msg`"), "{msgs:?}");
    }

    #[test]
    fn component_unclean_has_a_ladder() {
        let sc = scaffold(LintKind::ComponentUnclean).expect("concept-bearing");
        assert!(sc.question.contains("DIFFERENT page"));
    }

    fn unbound(src: &str) -> Vec<(usize, String)> {
        unbound_local_warnings(&parse(src))
            .into_iter()
            .map(|(l, _, m)| (l, m))
            .collect()
    }

    /// The forgotten `global`: flagged at the first read, with the student's
    /// own function and variable names and the fix.
    #[test]
    fn unbound_local_flags_the_forgotten_global() {
        let w = unbound("score = 0\ndef hit():\n    score = score + 1\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0].0, 3);
        assert!(w[0].1.contains("`hit` sets `score`"), "{}", w[0].1);
        assert!(
            w[0].1
                .contains("put `global score` as the first line of `hit`")
        );
        // Methods too, and the read can sit in a condition.
        let w = unbound(
            "best = 0\nclass Bot:\n    def see(self, n):\n        if n > best:\n            best = n\n",
        );
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0].0, 4);
    }

    #[test]
    fn unbound_local_stays_quiet_when_the_program_is_fine() {
        // Declared global.
        assert!(
            unbound("score = 0\ndef hit():\n    global score\n    score = score + 1\n").is_empty()
        );
        // Assigned before it's read: an ordinary local.
        assert!(unbound("score = 0\ndef f():\n    score = 5\n    print(score)\n").is_empty());
        // Only read: Python reads the module variable.
        assert!(unbound("score = 0\ndef f():\n    print(score)\n").is_empty());
        // A parameter with a module name is bound on entry.
        assert!(unbound("n = 0\ndef f(n):\n    n = n + 1\n    return n\n").is_empty());
        // No module variable of that name: not this mistake.
        assert!(unbound("def f():\n    k = k + 1\n").is_empty());
    }

    /// Assigning a `global` is the function's effect, not a leftover, and it
    /// can't take an annotation, so neither lint suggests otherwise.
    #[test]
    fn global_assignments_are_neither_unused_nor_declarations() {
        let src = "def setup():\n    global name\n    name = \"robot\"\nsetup()\nprint(name)\n";
        assert!(unused(src).is_empty(), "{:?}", unused(src));
        assert!(implicit_declaration_warnings(&parse(src)).is_empty());
        // And a name a function creates with `global` is defined for the
        // rest of the program.
        assert!(undef(src).is_empty(), "{:?}", undef(src));
    }
}
