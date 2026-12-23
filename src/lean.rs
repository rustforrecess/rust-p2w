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
    /// Each translated function's `ensures`, as a theorem to prove.
    pub promises: Vec<Promise>,
    /// The promises that couldn't be stated: (function, the decorator's
    /// line, reason). The function wasn't translated, or the condition
    /// uses something outside the slice.
    pub unstated: Vec<(String, usize, String)>,
}

/// What a function promises, `@ensures(lambda args..., result: c)`, as a
/// Lean theorem (docs/CONTRACTS.md, "In Lean"): `result` is the function's
/// call, and each `requires(c)` at the top of its body is a hypothesis.
#[derive(Debug, Clone, PartialEq)]
pub struct Promise {
    pub function: String,
    /// The function's parameters, as written.
    pub params: Vec<String>,
    /// The decorator's line.
    pub line: usize,
    /// The promised condition, as the student wrote it.
    pub python: String,
    /// The function's `requires` conditions, as written.
    pub requires: Vec<String>,
    /// The theorem's name: `f_ensures`, then `f_ensures2`, ...
    pub name: String,
    /// The theorem up to its proof:
    /// `theorem f_ensures (n : Int) (h : n ≥ 0) : f n ≥ 0`.
    pub statement: String,
    /// The names the statement gives the `requires` hypotheses: `h`, `h2`.
    pub hypotheses: Vec<String>,
    /// For a function that runs loops with `invariant` lines, one after
    /// another: what a proof by induction on each loop is made of.
    pub induction: Option<Induction>,
}

/// A promise about a function with loops, as a theorem about each loop's
/// helper (docs/CONTRACTS.md, "In Lean"): from any values that meet the
/// loop's invariants, the helper's answer keeps the promise. Induction on
/// the helper proves it, the invariants being what each step hands the
/// next; where a loop ends by running the next one, that loop's theorem
/// finishes the case. The function's own theorem follows its branches to
/// where each starts a loop: that loop's theorem, at the first values.
#[derive(Debug, Clone, PartialEq)]
pub struct Induction {
    /// The function's `requires` conditions, as Lean propositions.
    pub requires: Vec<String>,
    /// The promise, with `result` standing for the function's call.
    pub goal: String,
    /// Every loop of the function, each after the loops it runs into: the
    /// order their theorems are written in.
    pub loops: Vec<LoopClaim>,
}

/// One loop's part of an [`Induction`].
#[derive(Debug, Clone, PartialEq)]
pub struct LoopClaim {
    /// The loop's helper, `f.loop`, `f.loop2`.
    pub helper: String,
    /// The line the loop starts on.
    pub line: usize,
    /// The helper's variables, in its order.
    pub variables: Vec<String>,
    /// Each `invariant(c)`: as a Lean proposition, and as written.
    pub invariants: Vec<(String, String)>,
    /// What the loop's theorem says. The promise, with `result` standing
    /// for the helper's call; or, for a loop inside another loop, where it
    /// ends: its invariants and its test false, at the values its helpers
    /// give.
    pub goal: String,
    /// For a loop inside another loop: the variables it changes, each
    /// with a helper of its own, `f.loop2.total`. Empty for any other.
    pub results: Vec<String>,
}

/// What the built-in checker makes of a promise by itself.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// It holds for every input that meets `requires`.
    Proved,
    /// It is false for these values, which meet `requires`: `x = -1`.
    False(String),
    /// Unfolding the function and linear arithmetic don't settle it: it
    /// needs a proof written by hand (a loop's needs induction).
    Undecided,
}

/// A promise, and what came of trying to prove it.
#[derive(Debug, Clone, PartialEq)]
pub struct PromiseCheck {
    pub promise: Promise,
    pub verdict: Verdict,
    /// The checker's steps: the derivation, or how the values were found.
    pub steps: String,
    /// The proof that was accepted, as Lean: the theorem (and, for a loop,
    /// the theorem about its helper first) with its tactics.
    pub proof: Option<String>,
    /// For a loop whose invariants don't prove the promise: which of the
    /// three things the proof needs fails first, with values.
    pub fault: Option<crate::prove::LoopFault>,
}

/// The functions whose translation the checker refuses, each with the
/// first reason: `f`, for a problem in `def f` or in its loop's helper
/// `def f.loop`.
fn refused_definitions(lean: &str) -> BTreeMap<String, String> {
    let mut owner: Vec<Option<String>> = Vec::new();
    let mut current = None;
    for line in lean.lines() {
        if let Some(rest) = line.strip_prefix("def ") {
            let name = rest.split_whitespace().next().unwrap_or_default();
            current = Some(
                name.split('.')
                    .next()
                    .unwrap_or(name)
                    .trim_matches(['«', '»'])
                    .to_string(),
            );
        }
        owner.push(current.clone());
    }
    let mut out = BTreeMap::new();
    for e in crate::prove::check(lean).errors {
        // "line 20: omega could not prove ..."
        let Some((at, reason)) = e
            .strip_prefix("line ")
            .and_then(|rest| rest.split_once(": "))
        else {
            continue;
        };
        if let Some(Some(f)) = at.parse::<usize>().ok().and_then(|n| owner.get(n - 1)) {
            out.entry(f.clone()).or_insert_with(|| reason.to_string());
        }
    }
    out
}

/// A name for a hypothesis, out of the way of the variables in scope.
fn fresh(base: &str, i: usize, taken: &[String]) -> String {
    let mut name = if i == 0 {
        base.to_string()
    } else {
        format!("{base}{}", i + 1)
    };
    while taken.contains(&name) {
        name.push('_');
    }
    name
}

/// The proof of a promise by induction on each loop. `with_requires[k]`:
/// which of the function's `requires` conditions loop k's theorem takes.
/// `defs` is the translation, for each helper's branches.
fn induction_proof(
    defs: &str,
    p: &Promise,
    ind: &Induction,
    with_requires: &[Vec<bool>],
) -> String {
    // `f.loop2`'s theorem is `f_loop2_ensures`; `f_loop2_ends` when the
    // loop is inside another, and the theorem says where it ends.
    let theorem_of = |helper: &str| {
        let part = helper.rsplit('.').next().unwrap_or("loop");
        let says = match ind.loops.iter().find(|l| l.helper == helper) {
            Some(l) if !l.results.is_empty() => "ends",
            _ => "ensures",
        };
        p.name.replacen("_ensures", &format!("_{part}_{says}"), 1)
    };
    // What a theorem needs after its variables: each a proof by `omega`.
    let needs = |k: usize| {
        let takes = with_requires[k].iter().filter(|w| **w).count();
        " (by omega)".repeat(takes + ind.loops[k].invariants.len())
    };
    let mut text = String::new();
    for (k, l) in ind.loops.iter().enumerate() {
        text.push_str(&format!(
            "theorem {} {}",
            theorem_of(&l.helper),
            typed(&l.variables)
        ));
        for (i, lean) in ind.requires.iter().enumerate() {
            if with_requires[k][i] {
                let h = fresh("h", i, &l.variables);
                text.push_str(&format!(" ({h} : {lean})"));
            }
        }
        for (i, (lean, _)) in l.invariants.iter().enumerate() {
            let inv = fresh("inv", i, &l.variables);
            text.push_str(&format!(" ({inv} : {lean})"));
        }
        let variables: Vec<String> = l.variables.iter().map(|v| ident(v)).collect();
        if !l.results.is_empty() {
            // A loop inside another: induction on one of its helpers, the
            // others opened one step beside it (`unfold`), and arithmetic,
            // which goes through the `if`s that shows by cases.
            let helpers: Vec<String> = l
                .results
                .iter()
                .map(|v| format!("{}.{}", l.helper, ident(v)))
                .filter(|h| l.goal.contains(&format!("{h} ")))
                .collect();
            text.push_str(&format!(" : {} := by\n", l.goal));
            match helpers.split_first() {
                None => text.push_str("  omega\n\n"),
                Some((first, others)) => {
                    text.push_str(&format!(
                        "  fun_induction {first} {}\n",
                        variables.join(" ")
                    ));
                    if !others.is_empty() {
                        text.push_str(&format!("  all_goals unfold {}\n", others.join(" ")));
                    }
                    text.push_str("  all_goals omega\n\n");
                }
            }
            continue;
        }
        text.push_str(&format!(
            " : {} := by\n  fun_induction {} {}\n",
            l.goal,
            l.helper,
            variables.join(" ")
        ));
        // Where a case uses what a loop inside this one gives, it needs
        // where that loop ends: its theorem, as a fact (`have`), at the
        // values it starts with there. The case's variables get their
        // names back first (`rename_i`), to write those values with.
        let (varying, cases) = crate::prove::induction_cases(defs, &l.helper).unwrap_or_default();
        let mut taken: Vec<String> = l.variables.clone();
        taken.extend(p.hypotheses.iter().cloned());
        taken.extend((0..l.invariants.len()).map(|i| fresh("inv", i, &l.variables)));
        let facts: Vec<Vec<String>> = cases
            .iter()
            .map(|case| {
                let mut seen: Vec<(usize, &Vec<String>)> = Vec::new();
                for (f, values) in &case.calls {
                    let inside = ind.loops[..k].iter().position(|m| {
                        m.results
                            .iter()
                            .any(|v| *f == format!("{}.{}", m.helper, ident(v)))
                    });
                    if let Some(m) = inside
                        && !seen.contains(&(m, values))
                    {
                        seen.push((m, values));
                    }
                }
                if seen.is_empty() {
                    return Vec::new();
                }
                let mut names = varying.clone();
                names.extend((0..case.conditions).map(|i| fresh("hc", i, &taken)));
                names.extend((0..case.recursions).map(|i| fresh("ih", i, &taken)));
                let mut lines = vec![format!("rename_i {}", names.join(" "))];
                for (i, (m, values)) in seen.iter().enumerate() {
                    lines.push(format!(
                        "have {} := {} {}{}",
                        fresh("ends", i, &taken),
                        theorem_of(&ind.loops[*m].helper),
                        values.join(" "),
                        needs(*m)
                    ));
                }
                lines
            })
            .collect();
        // A branch that ends by running a loop whose theorem is above is
        // that theorem, at the values the goal shows (`_`: the variables
        // the loop changes have no names to write in this case).
        let runs_into: Vec<Option<usize>> = crate::prove::branch_calls(defs, &l.helper)
            .unwrap_or_default()
            .iter()
            .map(|call| {
                let call = call.as_deref()?;
                ind.loops[..k].iter().position(|m| m.helper == call)
            })
            .collect();
        if runs_into.iter().all(Option::is_none) && facts.iter().all(Vec::is_empty) {
            text.push_str("  all_goals omega\n\n");
        } else {
            for (case, m) in runs_into.into_iter().enumerate() {
                let mut lines = facts.get(case).cloned().unwrap_or_default();
                lines.push(match m {
                    None => "omega".to_string(),
                    Some(m) => format!(
                        "exact {}{}{}",
                        theorem_of(&ind.loops[m].helper),
                        " _".repeat(ind.loops[m].variables.len()),
                        needs(m)
                    ),
                });
                text.push_str(&format!("  · {}\n", lines.join("\n    ")));
            }
            text.push('\n');
        }
    }
    // The function's own theorem: down its branches (`split` at each
    // `if`), and where one starts a loop, that loop's theorem at the first
    // values; where one runs no loop, arithmetic.
    let starts = |helper: &str, first: &[String]| -> Option<String> {
        let m = ind.loops.iter().position(|l| l.helper == helper)?;
        let given: String = p
            .hypotheses
            .iter()
            .zip(&with_requires[m])
            .filter(|(_, with)| **with)
            .map(|(h, _)| format!(" {h}"))
            .collect();
        Some(format!(
            "exact {} {}{given}{}",
            theorem_of(helper),
            first.join(" "),
            " (by omega)".repeat(ind.loops[m].invariants.len())
        ))
    };
    fn ways(
        shape: &crate::prove::Shape,
        indent: usize,
        bullet: bool,
        starts: &dyn Fn(&str, &[String]) -> Option<String>,
        text: &mut String,
    ) {
        use crate::prove::Shape;
        text.push_str(&" ".repeat(indent));
        let inner = if bullet {
            text.push_str("· ");
            indent + 2
        } else {
            indent
        };
        match shape {
            Shape::If(yes, no) => {
                text.push_str("split\n");
                ways(yes, inner, true, starts, text);
                ways(no, inner, true, starts, text);
            }
            Shape::Call(f, first) => {
                text.push_str(&starts(f, first).unwrap_or_else(|| "omega".to_string()));
                text.push('\n');
            }
            Shape::Value => text.push_str("omega\n"),
        }
    }
    text.push_str(&format!(
        "{} := by\n  unfold {}\n",
        p.statement,
        ident(&p.function)
    ));
    let shape =
        crate::prove::shape(defs, &ident(&p.function)).unwrap_or(crate::prove::Shape::Value);
    ways(&shape, 2, false, &starts, &mut text);
    text
}

/// Which loops' theorems take the function's `requires`, in the order to
/// try: none first, then as few loops as will do.
fn requires_choices(loops: usize, requires: usize) -> Vec<Vec<Vec<bool>>> {
    let all = |on: bool| vec![on; requires];
    if requires == 0 {
        return vec![vec![Vec::new(); loops]];
    }
    if loops > 4 {
        return vec![vec![all(false); loops], vec![all(true); loops]];
    }
    let mut masks: Vec<u32> = (0..1u32 << loops).collect();
    masks.sort_by_key(|m| m.count_ones());
    masks
        .into_iter()
        .map(|m| (0..loops).map(|k| all(m >> k & 1 == 1)).collect())
        .collect()
}

/// Try each promise of `source`'s functions with the built-in checker:
/// unfold the function, then `omega`. A promise about a function with no
/// loop or recursion, over `+ -`, comparisons and `* // %` by a number, is
/// decided this way: proved for every input, or false with the values.
pub fn check_promises(source: &str) -> Result<(LeanTranslation, Vec<PromiseCheck>), CompileError> {
    let mut t = to_lean(source)?;
    // A definition the checker refuses (a loop it can't show ends) has no
    // theorems worth trying: its promises go to `unstated`, with the
    // reason. Every other promise is tried as if that definition weren't
    // there.
    let refused = refused_definitions(&t.lean);
    let (kept, dropped): (Vec<Promise>, Vec<Promise>) = std::mem::take(&mut t.promises)
        .into_iter()
        .partition(|p| !refused.contains_key(&p.function));
    t.promises = kept;
    for p in dropped {
        t.unstated.push((
            p.function.clone(),
            p.line,
            format!(
                "Lean doesn't accept the function as written: {}",
                refused[&p.function]
            ),
        ));
    }
    t.unstated.sort_by_key(|u| u.1);
    // Problems in the translation are the refused definitions'; a proof is
    // judged by its own.
    const TRANSLATION: &str = "in the translation, ";
    let own = |c: &crate::prove::Checked| -> Vec<String> {
        c.errors
            .iter()
            .filter(|e| !e.starts_with(TRANSLATION))
            .cloned()
            .collect()
    };
    let checks = t
        .promises
        .iter()
        .map(|p| {
            let theorem = format!(
                "{} := by\n  unfold {}\n  omega\n",
                p.statement,
                ident(&p.function)
            );
            // Loops with invariants: induction on each helper. A loop's
            // theorem takes only the `requires` conditions its proof needs
            // (a hypothesis a proof doesn't use is one Lean warns about):
            // the first choice of loops that works, then without each
            // condition the proof still goes through without.
            if let Some(ind) = &p.induction {
                let works = |with: &[Vec<bool>]| {
                    let proof = induction_proof(&t.lean, p, ind, with);
                    let c = crate::prove::check_theorems(&t.lean, &proof);
                    own(&c).is_empty().then_some((proof, c.steps))
                };
                let found = requires_choices(ind.loops.len(), ind.requires.len())
                    .into_iter()
                    .find_map(|with| Some((works(&with)?, with)));
                if let Some((mut best, mut with)) = found {
                    for k in 0..with.len() {
                        for i in 0..with[k].len() {
                            if with[k][i] {
                                with[k][i] = false;
                                match works(&with) {
                                    Some(fewer) => best = fewer,
                                    None => with[k][i] = true,
                                }
                            }
                        }
                    }
                    return PromiseCheck {
                        promise: p.clone(),
                        verdict: Verdict::Proved,
                        steps: best.1,
                        proof: Some(best.0),
                        fault: None,
                    };
                }
            }
            let c = crate::prove::check_theorems(&t.lean, &theorem);
            const FALSE_WHEN: &str = "it is false when ";
            let errors = own(&c);
            // Real values only: the checker also gives a value to what it
            // can't see into (a loop's helper, `a * b`), and those are
            // guesses about the function, not runs of it.
            let real = |values: &String| {
                values.split(", ").all(|pair| {
                    pair.split_once(" = ")
                        .is_some_and(|(name, _)| p.params.iter().any(|q| ident(q) == name))
                })
            };
            let verdict = if errors.is_empty() {
                Verdict::Proved
            } else if let Some(values) = errors
                .iter()
                .find_map(|e| e.split_once(FALSE_WHEN).map(|(_, v)| v.trim().to_string()))
                .filter(real)
            {
                Verdict::False(values)
            } else {
                Verdict::Undecided
            };
            let fault = match (&verdict, &p.induction) {
                (Verdict::Undecided, Some(ind)) => {
                    let invariants: Vec<Vec<String>> = ind
                        .loops
                        .iter()
                        .map(|l| l.invariants.iter().map(|(lean, _)| lean.clone()).collect())
                        .collect();
                    let loops: Vec<crate::prove::LoopPart> = ind
                        .loops
                        .iter()
                        .zip(&invariants)
                        .map(|(l, invariants)| crate::prove::LoopPart {
                            helper: &l.helper,
                            invariants,
                            goal: &l.goal,
                            results: &l.results,
                        })
                        .collect();
                    let params: Vec<String> = p.params.iter().map(|q| ident(q)).collect();
                    crate::prove::loop_fault(
                        &t.lean,
                        &crate::prove::LoopProof {
                            function: &ident(&p.function),
                            params: &params,
                            requires: &ind.requires,
                            goal: &ind.goal,
                            loops: &loops,
                        },
                    )
                }
                _ => None,
            };
            // A value of what a loop inside another gives, in the fault's
            // values: `(f.loop2.c rows 0) = 4` reads `c = 4 after the loop
            // on line 14`.
            let fault = fault.map(|mut fault| {
                if let Some(ind) = &p.induction {
                    let values = fault.values_mut();
                    *values = values
                        .split(", ")
                        .map(|pair| {
                            for l in &ind.loops {
                                for v in &l.results {
                                    let call = format!("({}.{} ", l.helper, ident(v));
                                    if let Some(rest) = pair.strip_prefix(&call)
                                        && let Some((_, value)) = rest.rsplit_once(") = ")
                                    {
                                        return format!(
                                            "{v} = {value} after the loop on line {}",
                                            l.line
                                        );
                                    }
                                }
                            }
                            pair.to_string()
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                }
                fault
            });
            // False on a way through that runs no loop is false, with the
            // values: a run of the function, as for one with no loop.
            let (verdict, fault) = match fault {
                Some(crate::prove::LoopFault::NoLoop { values }) if real(&values) => {
                    (Verdict::False(values), None)
                }
                Some(crate::prove::LoopFault::NoLoop { .. }) => (verdict, None),
                fault => (verdict, fault),
            };
            PromiseCheck {
                promise: p.clone(),
                proof: (verdict == Verdict::Proved).then_some(theorem),
                verdict,
                steps: c.steps,
                fault,
            }
        })
        .collect();
    Ok((t, checks))
}

/// `requires(c)`, `invariant(c)` or `decreases(e)` on a line of its own:
/// the name and the argument.
fn contract_call(s: &Stmt) -> Option<(&str, &Expr)> {
    match &s.kind {
        StmtKind::Expr(e) => match &e.kind {
            ExprKind::Call(name, args) if args.len() == 1 => Some((name.as_str(), &args[0])),
            _ => None,
        },
        _ => None,
    }
}

/// A function's body after its opening `requires(c)` lines (a docstring may
/// come first), and those conditions.
fn split_requires(body: &[Stmt]) -> (Vec<&Expr>, &[Stmt]) {
    let mut conditions = Vec::new();
    let mut start = 0;
    for (i, s) in body.iter().enumerate() {
        let docstring =
            i == 0 && matches!(&s.kind, StmtKind::Expr(e) if matches!(e.kind, ExprKind::Str(_)));
        match contract_call(s) {
            Some(("requires", c)) => conditions.push(c),
            _ if docstring => {}
            _ => break,
        }
        start = i + 1;
    }
    (conditions, &body[start..])
}

/// Translate every top-level function of `source` that the first slice
/// covers. Code outside functions is not translated.
pub fn to_lean(source: &str) -> Result<LeanTranslation, CompileError> {
    let tokens = crate::lexer::lex(source)?;
    let program = crate::parser::parse(&tokens)?;
    // A decorator's lambda (`@ensures(...)`) is the parser's mark, not a
    // function: contracts become theorems in a later step
    // (docs/CONTRACTS.md, "In Lean").
    let defs: Vec<&Stmt> = program
        .iter()
        .filter(|s| {
            matches!(&s.kind, StmtKind::Def { name, .. }
                if !name.starts_with(crate::parser::DECORATOR_MARK))
        })
        .collect();
    let names: BTreeSet<String> = defs.iter().map(|s| def_name(s).to_string()).collect();
    // Each function's `@ensures` lambdas: the parser puts a decorator's
    // lambda just before the `def` it is on.
    let mut ensures: BTreeMap<String, Vec<&Stmt>> = BTreeMap::new();
    let mut waiting: Vec<&Stmt> = Vec::new();
    for s in &program {
        if let StmtKind::Def { name, .. } = &s.kind {
            match name.strip_prefix(crate::parser::DECORATOR_MARK) {
                Some("ensures") => waiting.push(s),
                Some(_) => {}
                None => {
                    ensures.insert(name.clone(), std::mem::take(&mut waiting));
                }
            }
        }
    }
    let mut promises: Vec<Promise> = Vec::new();
    let mut unstated: Vec<(String, usize, String)> = Vec::new();

    // Translate each on its own, noting what it calls.
    let mut done: BTreeMap<String, (String, BTreeSet<String>, usize)> = BTreeMap::new();
    let mut refused: Vec<(String, usize, String)> = Vec::new();
    for s in &defs {
        let name = def_name(s).to_string();
        let mut t = Translator {
            functions: &names,
            calls: BTreeSet::new(),
            inline: BTreeMap::new(),
            order: Vec::new(),
            helpers: Vec::new(),
            built: BTreeMap::new(),
            inner: BTreeMap::new(),
            divisors: Vec::new(),
            requires: Vec::new(),
            source,
            loops: Vec::new(),
        };
        let promised = ensures.get(&name).map(Vec::as_slice).unwrap_or(&[]);
        match t.def(s) {
            Ok(text) => {
                for (k, lambda) in promised.iter().enumerate() {
                    match t.promise(s, lambda, k) {
                        Ok(p) => promises.push(p),
                        Err(reason) => unstated.push((name.clone(), lambda.line, reason)),
                    }
                }
                let mut calls = t.calls;
                calls.remove(&name);
                done.insert(name, (text, calls, s.line));
            }
            Err(reason) => {
                for lambda in promised {
                    unstated.push((
                        name.clone(),
                        lambda.line,
                        "the function isn't translated".to_string(),
                    ));
                }
                refused.push((name, s.line, reason));
            }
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
    // A promise about a function that was dropped after all (it calls one
    // that isn't translated) can't be stated either.
    promises.retain(|p| {
        let kept = done.contains_key(&p.function);
        if !kept {
            unstated.push((
                p.function.clone(),
                p.line,
                "the function isn't translated".to_string(),
            ));
        }
        kept
    });
    unstated.sort_by_key(|u| u.1);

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
        // What it promises, as the theorem to prove (a comment here: the
        // proof is the student's, or `check_promises`').
        for p in promises.iter().filter(|p| &p.function == name) {
            lean.push_str(&format!("-- promised (line {}): {}\n", p.line, p.statement));
        }
        lean.push('\n');
    }
    Ok(LeanTranslation {
        lean,
        translated: order,
        refused,
        promises,
        unstated,
    })
}

/// What a loop's paths need: the helper's name, its variables in order,
/// the code after the loop (where `break` and the loop's end continue), and
/// a `for` loop's counter and step.
struct LoopStep {
    fname: String,
    helper: String,
    state: Vec<String>,
    after: Vec<Stmt>,
    counter: Option<(String, i64)>,
    /// For a loop inside another loop: the variable this helper gives the
    /// last value of. Its end, and a `break`, are that variable.
    result: Option<String>,
}

/// What a loop statement is made of: its body, its test (a `while`'s
/// condition, or a `for`'s counter, end and step), the counter with its
/// step, and the variables its body assigns.
type LoopParts<'s> = (
    &'s [Stmt],
    Result<Expr, (String, Expr, i64)>,
    Option<(String, i64)>,
    Vec<String>,
);

/// Variables as Lean binders, `(a b : Int)`.
fn typed(vs: &[String]) -> String {
    format!(
        "({} : Int)",
        vs.iter().map(|v| ident(v)).collect::<Vec<_>>().join(" ")
    )
}

/// The names an expression reads.
fn names_in(e: &Expr) -> Vec<String> {
    let mut out = Vec::new();
    crate::roles::for_each_expr(
        std::slice::from_ref(&Stmt {
            kind: StmtKind::Return(Some(e.clone())),
            line: 0,
            span: (0, 0),
        }),
        &mut |x| {
            if let ExprKind::Name(n) = &x.kind {
                out.push(n.clone());
            }
        },
    );
    out
}

/// `x = e` or `x: int = e`, as (name, value).
fn assignment(s: &Stmt) -> Option<(String, Expr)> {
    match &s.kind {
        StmtKind::Assign(n, e) => Some((n.clone(), e.clone())),
        StmtKind::AnnAssign { name, ann, value } if is_int(Some(ann)) => {
            Some((name.clone(), value.clone()))
        }
        _ => None,
    }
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
    let changed: Vec<String> = changed.into_iter().cloned().collect();
    candidate_measures(&changed, params)
}

/// The measures tried, in order: each changed variable as `v.toNat`; the
/// gap between a changed one and another, both ways; the same gap plus one
/// (`while i <= n`); the sum of the changed ones.
fn candidate_measures(changed: &[String], all: &[String]) -> Vec<String> {
    let mut out: Vec<String> = changed
        .iter()
        .map(|p| format!("{}.toNat", ident(p)))
        .collect();
    for p in changed {
        for q in all.iter().filter(|q| *q != p) {
            out.push(format!("({} - {}).toNat", ident(q), ident(p)));
            out.push(format!("({} - {}).toNat", ident(p), ident(q)));
        }
    }
    // `while i <= n` still runs at i = n, where n - i is already 0: one more.
    for p in changed {
        for q in all.iter().filter(|q| *q != p) {
            out.push(format!("({} - {} + 1).toNat", ident(q), ident(p)));
            out.push(format!("({} - {} + 1).toNat", ident(p), ident(q)));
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
-- A loop's helper takes every variable the loop has, used or not.
set_option linter.unusedVariables false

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

/// A loop the translator built a helper for: the helper's name, its
/// variables in order, and the loop's `invariant` conditions (as Lean, and
/// as written).
struct LoopFacts {
    helper: String,
    line: usize,
    variables: Vec<String>,
    invariants: Vec<(String, String)>,
    /// For a loop inside another loop: the variables it changes, each with
    /// a helper of its own, `f.loop2.total`. Empty for any other loop,
    /// whose one helper gives the function's answer.
    results: Vec<String>,
    /// For a loop inside another loop: where it ends, as a Lean
    /// proposition about its helpers' calls.
    ends: String,
}

struct Translator<'a> {
    functions: &'a BTreeSet<String>,
    calls: BTreeSet<String>,
    /// Names that stand for an expression instead of themselves, as Lean
    /// text and its binding strength: a loop's assignments, folded into the
    /// call that carries them (`total = total + i` makes `total` mean
    /// `total + i` in the next call's arguments).
    inline: BTreeMap<String, (String, u8)>,
    /// The names `inline` holds, in the order they first got a value: a
    /// loop's helper takes them in that order.
    order: Vec<String>,
    /// The loop helpers built for the function being translated, in the
    /// order to print them (a later loop's first).
    helpers: Vec<String>,
    /// Each loop's helper, by the loop's line, with the variables it takes.
    built: BTreeMap<usize, (String, Vec<String>)>,
    /// Each loop inside another loop, by its line: its helpers' shared
    /// name (`f.loop2`), the variables they take, and the ones it changes.
    inner: BTreeMap<usize, (String, Vec<String>, Vec<String>)>,
    /// Divisors, as Lean text: each must not be 0, where Python raises.
    divisors: Vec<String>,
    /// The function's `requires` conditions: as a Lean proposition, and as
    /// written.
    requires: Vec<(String, String)>,
    /// The program's text, for a condition's own words.
    source: &'a str,
    /// Each loop built for the function.
    loops: Vec<LoopFacts>,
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
        // Contracts are read as data, not translated as statements
        // (docs/CONTRACTS.md, "In Lean"): `requires` becomes a hypothesis
        // of the function's theorems.
        let (conditions, body) = split_requires(body);
        for c in conditions {
            let lean = self.prop(c)?;
            self.requires.push((lean, self.text(c)));
        }
        let body_stmts = body;
        let mut all_loops = 0;
        crate::roles::for_each_stmt(body, &mut |s| {
            if matches!(
                s.kind,
                StmtKind::While { .. } | StmtKind::For { .. } | StmtKind::ForEach { .. }
            ) {
                all_loops += 1;
            }
        });
        if all_loops > 0 {
            return self.loop_def(name, params, body);
        }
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

    /// A function with one loop (docs/VERIFY.md, "Totality"): `while c:`,
    /// or `for i in range(a, b, k)` with `k` a number. The loop becomes a
    /// helper, `f.loop`, that tests the condition and runs the body as
    /// paths: each ends in a call of itself with that path's next values
    /// (the body's end, `continue`), or in a value (`return e`, or `break`,
    /// which gives what the code after the loop would). `f` calls it with
    /// the first values. Assignments are folded into the values, never
    /// `let`, which keeps the helper's termination goal plain (measured:
    /// Lean shows let-bound copies otherwise). Before the loop only
    /// assignments; after it only a `return`.
    fn loop_def(&mut self, name: &str, params: &[String], body: &[Stmt]) -> Result<String, String> {
        // The whole body runs as paths, outside any loop: assignments fold
        // in, `if`s branch, and each loop reached becomes a helper called
        // with the values in hand.
        self.inline.clear();
        self.order.clear();
        self.helpers.clear();
        self.built.clear();
        self.inner.clear();
        let top = LoopStep {
            fname: name.to_string(),
            helper: String::new(),
            state: params.to_vec(),
            after: Vec::new(),
            counter: None,
            result: None,
        };
        let call = self.loop_paths(body, 2, &top, false)?;
        self.inline.clear();

        let mut out = String::new();
        for d in &self.divisors {
            out.push_str(&format!(
                "-- obligation: {d} ≠ 0 (Python raises ZeroDivisionError; Lean's Int.fdiv and Int.fmod give a value)\n"
            ));
        }
        // Each helper after the ones it calls: a later loop's helper was
        // built first.
        for h in &self.helpers {
            out.push_str(h);
            out.push('\n');
        }
        let sig = if params.is_empty() {
            String::new()
        } else {
            format!(" {}", typed(params))
        };
        out.push_str(&format!("def {}{sig} : Int :=\n{call}\n", ident(name)));
        Ok(out)
    }

    /// A loop reached with `known` variables holding the values `inline`
    /// gives them: its helper (built once per loop), and the call to it.
    fn enter_loop(
        &mut self,
        fname: &str,
        stmt: &Stmt,
        after: &[Stmt],
        known: &[String],
    ) -> Result<String, String> {
        let mut state = known.to_vec();
        if let StmtKind::For { var, start, .. } = &stmt.kind {
            let v = self.term(start)?;
            self.inline.insert(var.clone(), v);
            if !state.contains(var) {
                state.push(var.clone());
            }
        }
        let helper = match self.built.get(&stmt.line).cloned() {
            Some((h, st)) if st == state => h,
            Some(_) => {
                return Err(format!(
                    "line {}: the loop is reached on different paths with different variables set; \
                     give every variable a value on every path before it",
                    stmt.line
                ));
            }
            None => {
                let saved = std::mem::take(&mut self.inline);
                let saved_order = std::mem::take(&mut self.order);
                let built = self.build_loop(fname, stmt, after, &state);
                self.inline = saved;
                self.order = saved_order;
                built?
            }
        };
        Ok(format!("{helper}{}", self.state_args(&state)))
    }

    /// One loop's helper, `f.loop` (`f.loop2`, ... for later loops): test,
    /// then the body's paths; or the code after the loop. Pushed to
    /// `helpers` with its measure.
    fn build_loop(
        &mut self,
        fname: &str,
        stmt: &Stmt,
        after: &[Stmt],
        state: &[String],
    ) -> Result<String, String> {
        let (lbody, test, counter, assigned) = Self::loop_parts(stmt, after, state)?;
        let helper = format!("{}.{}", ident(fname), self.next_loop_name());
        self.built
            .insert(stmt.line, (helper.clone(), state.to_vec()));
        let step = LoopStep {
            fname: fname.to_string(),
            helper: helper.clone(),
            state: state.to_vec(),
            after: after.to_vec(),
            counter: counter.clone(),
            result: None,
        };
        self.inline.clear();
        let test = self.loop_test(&test)?.0;
        let paths = self.loop_paths(lbody, 4, &step, true)?;
        self.inline.clear();
        let done = self.loop_paths(after, 4, &step, false)?;
        self.inline.clear();
        let text = format!(
            "def {helper} {} : Int :=\n  if {test} then\n{paths}\n  else\n{done}\n",
            typed(state)
        );
        let measure = self.pick_measure(stmt, lbody, state, &assigned, &counter, &text)?;
        self.helpers.push(format!(
            "{text}termination_by {measure}\ndecreasing_by all_goals omega\n"
        ));
        let invariants = self.invariants_of(lbody)?;
        self.loops.push(LoopFacts {
            helper: helper.clone(),
            line: stmt.line,
            variables: state.to_vec(),
            invariants,
            results: Vec::new(),
            ends: String::new(),
        });
        Ok(helper)
    }

    /// `loop`, then `loop2`, ...: the loops of a function in the order
    /// they are reached.
    fn next_loop_name(&self) -> String {
        match self.built.len() + self.inner.len() {
            0 => "loop".to_string(),
            n => format!("loop{}", n + 1),
        }
    }

    /// A loop's test as a Lean proposition: the `while` condition, or a
    /// `for` loop's counter short of its end.
    fn loop_test(
        &mut self,
        test: &Result<Expr, (String, Expr, i64)>,
    ) -> Result<(String, u8), String> {
        match test {
            Ok(cond) => self.prop_p(cond),
            Err((var, end, k)) => {
                let (v, vp) = self
                    .inline
                    .get(var)
                    .cloned()
                    .unwrap_or((ident(var), P_ATOM));
                let (e, ep) = self.term(end)?;
                let op = if *k > 0 { "<" } else { ">" };
                Ok((
                    format!("{} {op} {}", wrap(v, vp, P_CMP + 1), wrap(e, ep, P_CMP + 1)),
                    P_CMP,
                ))
            }
        }
    }

    /// The loop's `invariant(c)` lines, the first lines of its body: each
    /// as a condition on the helper's variables, and as written.
    fn invariants_of(&mut self, lbody: &[Stmt]) -> Result<Vec<(String, String)>, String> {
        let mut invariants = Vec::new();
        for s in lbody {
            match contract_call(s) {
                Some(("invariant", c)) => invariants.push((self.prop(c)?, self.text(c))),
                Some(("decreases", _)) => {}
                _ => break,
            }
        }
        Ok(invariants)
    }

    /// A loop statement taken apart, with the checks every loop gets.
    /// `after` is the code that runs once the loop is over, and `state`
    /// the variables that have a value when it starts.
    fn loop_parts<'s>(
        stmt: &'s Stmt,
        after: &[Stmt],
        state: &[String],
    ) -> Result<LoopParts<'s>, String> {
        let mut assigned: Vec<String> = Vec::new();
        let (lbody, test, counter) = match &stmt.kind {
            StmtKind::While { cond, body: lbody } => (lbody, Ok(cond.clone()), None),
            StmtKind::For {
                var,
                end,
                step,
                body: lbody,
                ..
            } => {
                let k = match &step.kind {
                    ExprKind::Int(n) => *n,
                    ExprKind::Unary(UnOp::Neg, x) => match x.kind {
                        ExprKind::Int(n) => -n,
                        _ => 0,
                    },
                    _ => 0,
                };
                if k == 0 {
                    return Err(format!(
                        "line {}: the step of `range` is a number written in the code, other than 0, in the first step",
                        stmt.line
                    ));
                }
                crate::roles::for_each_stmt(lbody, &mut |st| {
                    if let Some((n, _)) = assignment(st) {
                        assigned.push(n);
                    }
                });
                if assigned.contains(var) {
                    return Err(format!(
                        "`{var}` is changed inside the loop; `range` would carry on from its own next value, so leave `{var}` to the loop"
                    ));
                }
                let ends = names_in(end);
                if let Some(n) = ends.iter().find(|n| assigned.contains(n)) {
                    return Err(format!(
                        "`{n}` is changed inside the loop, but `range` reads its end once, before the loop starts; use another variable inside"
                    ));
                }
                let mut uses = Vec::new();
                crate::roles::for_each_expr(after, &mut |e| {
                    if let ExprKind::Name(n) = &e.kind {
                        uses.push(n.clone());
                    }
                });
                if uses.contains(var) {
                    return Err(format!(
                        "`{var}` is used after the loop; Python leaves it at the last value (or unset, if the range was empty), so keep the value you need in another variable"
                    ));
                }
                (
                    lbody,
                    Err((var.clone(), end.clone(), k)),
                    Some((var.clone(), k)),
                )
            }
            _ => unreachable!("only loops are entered"),
        };
        crate::roles::for_each_stmt(lbody, &mut |st| {
            if let Some((n, _)) = assignment(st) {
                assigned.push(n);
            }
        });
        // Each variable the loop changes must have a value before it: Python
        // can't use it after a loop that never ran.
        for n in &assigned {
            if !state.contains(n) {
                return Err(format!(
                    "`{n}` first gets a value inside the loop; give it one before the loop, \
                     so it has one even if the loop never runs"
                ));
            }
        }
        Ok((lbody, test, counter, assigned))
    }

    /// The measure for a loop's helper (`text`, without one): the loop's
    /// `decreases(e)` if it has one, else the first candidate the checker
    /// proves goes down.
    fn pick_measure(
        &mut self,
        stmt: &Stmt,
        lbody: &[Stmt],
        state: &[String],
        assigned: &[String],
        counter: &Option<(String, i64)>,
        text: &str,
    ) -> Result<String, String> {
        let mut changed: Vec<String> = Vec::new();
        if let Some((v, _)) = counter {
            changed.push(v.clone());
        }
        for n in assigned {
            if !changed.contains(n) {
                changed.push(n.clone());
            }
        }
        let mut candidates = Vec::new();
        // A `for` loop counts towards its end: that gap first.
        if let (Some((v, k)), StmtKind::For { end, .. }) = (counter, &stmt.kind) {
            let (e, ep) = self.term(end)?;
            candidates.push(if *k > 0 {
                format!("({} - {}).toNat", wrap(e, ep, P_ADD), ident(v))
            } else {
                format!("({} - {}).toNat", ident(v), wrap(e, ep, P_ADD + 1))
            });
        }
        // From the loop's own test: `while a < b` closes the gap between its
        // sides (`while j < 3` needs `(3 - j).toNat`), both ways, and each
        // plus one (`while i <= n` still runs at i = n).
        let mut from_test: Vec<String> = Vec::new();
        if let StmtKind::While { cond, .. } = &stmt.kind
            && let ExprKind::Bin(op, a, b) = &cond.kind
            && matches!(
                op,
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Ne
            )
        {
            let (ta, pa) = self.term(a)?;
            let (tb, pb) = self.term(b)?;
            for (x, px, y, py) in [(&tb, pb, &ta, pa), (&ta, pa, &tb, pb)] {
                let gap = format!(
                    "{} - {}",
                    wrap(x.clone(), px, P_ADD),
                    wrap(y.clone(), py, P_ADD + 1)
                );
                from_test.push(format!("({gap}).toNat"));
                from_test.push(format!("({gap} + 1).toNat"));
            }
        }
        let general = candidate_measures(&changed, state);
        let singles = general.iter().take(changed.len()).cloned();
        for m in singles
            .chain(from_test.iter().cloned())
            .chain(general.iter().cloned())
        {
            if !candidates.contains(&m) {
                candidates.push(m);
            }
        }
        // When no candidate proves, Lean refuses the one kept, and its
        // counterexample is the lesson: keep the test's gap (`while i != n`
        // keeps `(n - i).toNat`, whose counterexample is i above n, where
        // Python loops forever).
        let first_candidate = from_test
            .first()
            .or(candidates.first())
            .cloned()
            .ok_or("the loop changes nothing, so it could never finish")?;
        // With the helpers built so far: a loop with a loop inside calls
        // those.
        let before: String = self.helpers.iter().map(|h| format!("{h}\n")).collect();
        let with =
            |m: &str| format!("{before}{text}termination_by {m}\ndecreasing_by all_goals omega\n");
        // `decreases(e)` among the loop's first lines is the measure, with
        // no search: `(e + 1).toNat` goes down exactly when e is 0 or more
        // and the next e is smaller, which is what the running check asks.
        let mut stated = None;
        for s in lbody {
            match contract_call(s) {
                Some(("decreases", e)) => {
                    let (t, p) = self.term(e)?;
                    stated = Some(format!("({} + 1).toNat", wrap(t, p, P_ADD)));
                }
                Some(("invariant", _)) => {}
                _ => break,
            }
        }
        if let Some(m) = stated {
            return Ok(m);
        }
        if let Some(m) = candidates
            .iter()
            .find(|m| crate::prove::check(&with(m)).ok())
        {
            return Ok(m.clone());
        }
        // No measure proves. When a loop inside this one changes what this
        // loop's test reads, that is why: how far the loop inside moves it
        // is in that loop's invariants, which a measure doesn't use yet.
        if let StmtKind::While { cond, .. } = &stmt.kind {
            let reads = names_in(cond);
            let mut inside = None;
            crate::roles::for_each_stmt(lbody, &mut |st| {
                if let Some((_, _, results)) = self.inner.get(&st.line)
                    && let Some(v) = results.iter().find(|v| reads.contains(v))
                    && inside.is_none()
                {
                    inside = Some((st.line, v.clone()));
                }
            });
            if let Some((line, v)) = inside {
                return Err(format!(
                    "line {}: the loop inside it (line {line}) changes `{v}`, which this \
                     loop's test reads; showing this loop ends then needs the inside loop's \
                     invariants, which comes in a later step. Count this loop with a variable \
                     the loop inside leaves alone",
                    stmt.line
                ));
            }
        }
        Ok(first_candidate)
    }

    /// A loop inside another loop (docs/VERIFY.md, "Totality"): it can't
    /// have a helper that gives the function's answer, since the loop
    /// around it carries on afterwards (the two helpers would call each
    /// other). So it gets a helper for each variable it changes,
    /// `f.loop2.total`, that gives that variable's value when the loop is
    /// over, and from here on the variable means that helper's call. A
    /// `break` ends such a helper with the variable as it is there.
    fn enter_inner(&mut self, step: &LoopStep, stmt: &Stmt, rest: &[Stmt]) -> Result<(), String> {
        let mut state = step.state.clone();
        for n in &self.order {
            if self.inline.contains_key(n) && !state.contains(n) {
                state.push(n.clone());
            }
        }
        let mut own_counter = None;
        if let StmtKind::For { var, start, .. } = &stmt.kind {
            if state.contains(var) {
                return Err(format!(
                    "line {}: `{var}` already has a value before this loop, and a loop inside \
                     another loop needs a counter of its own; use another name",
                    stmt.line
                ));
            }
            let v = self.term(start)?;
            self.inline.insert(var.clone(), v);
            state.push(var.clone());
            own_counter = Some(var.clone());
        }
        let args = self.state_args(&state);
        let (base, results) = match self.inner.get(&stmt.line).cloned() {
            Some((base, st, results)) if st == state => (base, results),
            Some(_) => {
                return Err(format!(
                    "line {}: the loop is reached on different paths with different variables set; \
                     give every variable a value on every path before it",
                    stmt.line
                ));
            }
            None => {
                let saved = std::mem::take(&mut self.inline);
                let saved_order = std::mem::take(&mut self.order);
                let built = self.build_inner(&step.fname, stmt, rest, &state);
                self.inline = saved;
                self.order = saved_order;
                built?
            }
        };
        for v in &results {
            if own_counter.as_ref() != Some(v) {
                self.inline
                    .insert(v.clone(), (format!("{base}.{}{args}", ident(v)), P_APP));
            }
        }
        // A `for` loop's counter is the loop's own: nothing reads it later
        // (`loop_parts` checked), so it has no value to carry on.
        if let Some(var) = own_counter {
            self.inline.remove(&var);
        }
        Ok(())
    }

    /// The helpers of a loop inside another loop: one for each variable it
    /// changes, all with the same test, paths and measure. Returns their
    /// shared name and those variables.
    fn build_inner(
        &mut self,
        fname: &str,
        stmt: &Stmt,
        rest: &[Stmt],
        state: &[String],
    ) -> Result<(String, Vec<String>), String> {
        let (lbody, test, counter, assigned) = Self::loop_parts(stmt, rest, state)?;
        let base = format!("{}.{}", ident(fname), self.next_loop_name());
        let mut results: Vec<String> = Vec::new();
        for v in counter.iter().map(|(v, _)| v).chain(&assigned) {
            if !results.contains(v) {
                results.push(v.clone());
            }
        }
        if results.is_empty() {
            return Err(format!(
                "line {}: the loop changes nothing, so it could never finish",
                stmt.line
            ));
        }
        self.inner
            .insert(stmt.line, (base.clone(), state.to_vec(), results.clone()));
        self.inline.clear();
        let test_parts = test;
        let test = self.loop_test(&test_parts)?.0;
        let mut texts = Vec::new();
        for v in &results {
            let helper = format!("{base}.{}", ident(v));
            let step = LoopStep {
                fname: fname.to_string(),
                helper: helper.clone(),
                state: state.to_vec(),
                after: Vec::new(),
                counter: counter.clone(),
                result: Some(v.clone()),
            };
            self.inline.clear();
            self.order.clear();
            let paths = self.loop_paths(lbody, 4, &step, true)?;
            self.inline.clear();
            texts.push(format!(
                "def {helper} {} : Int :=\n  if {test} then\n{paths}\n  else\n    {}\n",
                typed(state),
                ident(v)
            ));
        }
        let measure = self.pick_measure(stmt, lbody, state, &assigned, &counter, &texts[0])?;
        for text in texts {
            self.helpers.push(format!(
                "{text}termination_by {measure}\ndecreasing_by all_goals omega\n"
            ));
        }
        let invariants = self.invariants_of(lbody)?;
        // Where the loop ends: each invariant, and the test false, with
        // every variable the loop changes standing for its helper's call.
        let variables: String = state.iter().map(|v| format!(" {}", ident(v))).collect();
        self.inline.clear();
        for v in &results {
            self.inline.insert(
                v.clone(),
                (format!("{base}.{}{variables}", ident(v)), P_APP),
            );
        }
        let mut ends = Vec::new();
        for s in lbody {
            match contract_call(s) {
                Some(("invariant", c)) => {
                    let (text, strength) = self.prop_p(c)?;
                    ends.push(wrap(text, strength, P_AND + 1));
                }
                Some(("decreases", _)) => {}
                _ => break,
            }
        }
        // The test is false there too, unless a `break` can leave it.
        fn breaks(stmts: &[Stmt]) -> bool {
            stmts.iter().any(|s| match &s.kind {
                StmtKind::Break => true,
                StmtKind::If {
                    body,
                    elifs,
                    else_body,
                    ..
                } => {
                    breaks(body)
                        || elifs.iter().any(|(_, b)| breaks(b))
                        || else_body.as_deref().is_some_and(breaks)
                }
                _ => false,
            })
        }
        if !breaks(lbody) {
            let (text, strength) = self.loop_test(&test_parts)?;
            ends.push(format!("¬{}", wrap(text, strength, P_CMP)));
        }
        self.inline.clear();
        // One part alone needs no brackets round it.
        let ends = match ends.as_slice() {
            [only] => only
                .strip_prefix('(')
                .and_then(|inner| inner.strip_suffix(')'))
                .filter(|inner| !inner.contains(['(', ')']))
                .unwrap_or(only)
                .to_string(),
            parts => parts.join(" ∧ "),
        };
        self.loops.push(LoopFacts {
            helper: base.clone(),
            line: stmt.line,
            variables: state.to_vec(),
            invariants,
            results: results.clone(),
            ends,
        });
        Ok((base, results))
    }

    /// The loop's variables as call arguments, each the expression it stands
    /// for now.
    fn state_args(&self, state: &[String]) -> String {
        state
            .iter()
            .map(|v| {
                let (text, prec) = self.inline.get(v).cloned().unwrap_or((ident(v), P_ATOM));
                format!(" {}", wrap(text, prec, P_ATOM))
            })
            .collect()
    }

    /// One pass of a loop's body, as paths, indented by `ind`. Each path
    /// keeps its own meaning of the names (`inline`), so a condition or a
    /// call sees the values as Python would at that point.
    fn loop_paths(
        &mut self,
        stmts: &[Stmt],
        ind: usize,
        step: &LoopStep,
        in_loop: bool,
    ) -> Result<String, String> {
        let pad = " ".repeat(ind);
        let mut i = 0;
        while let Some(s) = stmts.get(i) {
            match &s.kind {
                StmtKind::Pass => {}
                StmtKind::Expr(e) if matches!(e.kind, ExprKind::Str(_)) => {}
                // A loop's contracts are data too. (They become theorems
                // about the loop's helper in a later step.)
                _ if matches!(contract_call(s), Some(("invariant" | "decreases", _))) => {}
                StmtKind::Assign(..) | StmtKind::AnnAssign { .. } => {
                    let (n, e) =
                        assignment(s).ok_or(format!("line {}: isn't annotated `int`", s.line))?;
                    let v = self.term(&e)?;
                    if !self.order.contains(&n) {
                        self.order.push(n.clone());
                    }
                    self.inline.insert(n, v);
                }
                StmtKind::Return(Some(_)) if step.result.is_some() => {
                    return Err(format!(
                        "line {}: `return` inside a loop that is inside another loop comes in \
                         a later step; `break`, and return after the loops",
                        s.line
                    ));
                }
                StmtKind::Return(Some(e)) => return Ok(format!("{pad}{}", self.term(e)?.0)),
                // In a loop inside another loop, `break` ends the helper
                // with its variable as it is here.
                StmtKind::Break if in_loop && step.result.is_some() => {
                    let v = step.result.clone().unwrap_or_default();
                    let (text, _) = self.inline.get(&v).cloned().unwrap_or((ident(&v), P_ATOM));
                    return Ok(format!("{pad}{text}"));
                }
                // `break` goes on with the code after the loop, with the
                // values as they are at the break.
                StmtKind::Break if in_loop => {
                    let after = step.after.clone();
                    return self.loop_paths(&after, ind, step, false);
                }
                StmtKind::Continue if in_loop => {
                    return Ok(format!("{pad}{}", self.next_call(step)));
                }
                StmtKind::If {
                    cond,
                    body,
                    elifs,
                    else_body,
                } => {
                    let rest = &stmts[i + 1..];
                    let then =
                        |b: &[Stmt]| -> Vec<Stmt> { b.iter().chain(rest).cloned().collect() };
                    let mut branches: Vec<(&Expr, Vec<Stmt>)> = vec![(cond, then(body))];
                    branches.extend(elifs.iter().map(|(c, b)| (c, then(b))));
                    let other = match else_body {
                        Some(b) => then(b),
                        None => rest.to_vec(),
                    };
                    let saved = self.inline.clone();
                    let saved_order = self.order.clone();
                    let mut out = String::new();
                    for (k, (c, b)) in branches.iter().enumerate() {
                        self.inline = saved.clone();
                        self.order = saved_order.clone();
                        let c = self.prop(c)?;
                        let b = self.loop_paths(b, ind + 2, step, in_loop)?;
                        let lead = if k == 0 {
                            pad.clone()
                        } else {
                            format!("\n{pad}else ")
                        };
                        out.push_str(&format!("{lead}if {c} then\n{b}"));
                    }
                    self.inline = saved.clone();
                    self.order = saved_order.clone();
                    let last = self.loop_paths(&other, ind + 2, step, in_loop)?;
                    self.inline = saved;
                    self.order = saved_order;
                    out.push_str(&format!("\n{pad}else\n{last}"));
                    return Ok(out);
                }
                StmtKind::Return(None) => {
                    return Err(format!(
                        "line {}: a bare `return` gives None, not a whole number",
                        s.line
                    ));
                }
                // A later loop, after this one: its own helper, called with
                // the values in hand.
                StmtKind::While { .. } | StmtKind::For { .. } if !in_loop => {
                    let mut known = step.state.clone();
                    for n in &self.order {
                        if self.inline.contains_key(n) && !known.contains(n) {
                            known.push(n.clone());
                        }
                    }
                    let call = self.enter_loop(&step.fname, s, &stmts[i + 1..], &known)?;
                    return Ok(format!("{pad}{call}"));
                }
                // A loop inside this one: from here its variables are what
                // its helpers give.
                StmtKind::While { .. } | StmtKind::For { .. } => {
                    self.enter_inner(step, s, &stmts[i + 1..])?;
                }
                other => {
                    let place = if in_loop { "inside" } else { "after" };
                    return Err(format!(
                        "line {}: {} {place} the loop isn't in the first step",
                        s.line,
                        describe_stmt(other)
                    ));
                }
            }
            i += 1;
        }
        if in_loop {
            Ok(format!("{pad}{}", self.next_call(step)))
        } else {
            Err("every way through the code after the loop needs to end in a `return`".to_string())
        }
    }

    /// The helper called with the current values; a `for` loop's counter
    /// moves on by its step.
    fn next_call(&self, step: &LoopStep) -> String {
        let mut t = self.inline.clone();
        if let Some((v, k)) = &step.counter {
            let (text, prec) = t.get(v).cloned().unwrap_or((ident(v), P_ATOM));
            let moved = if *k > 0 {
                format!("{} + {k}", wrap(text, prec, P_ADD))
            } else {
                format!("{} - {}", wrap(text, prec, P_ADD), -k)
            };
            t.insert(v.clone(), (moved, P_ADD));
        }
        let args: String = step
            .state
            .iter()
            .map(|v| {
                let (text, prec) = t.get(v).cloned().unwrap_or((ident(v), P_ATOM));
                format!(" {}", wrap(text, prec, P_ATOM))
            })
            .collect();
        format!("{}{args}", step.helper)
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
            ExprKind::Name(n) => Ok(self
                .inline
                .get(n)
                .cloned()
                .unwrap_or_else(|| (ident(n), P_ATOM))),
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

    /// An expression as the student wrote it.
    fn text(&self, e: &Expr) -> String {
        let (a, b) = e.full_span;
        self.source.get(a..b).unwrap_or("?").to_string()
    }

    /// The theorem for one `@ensures(lambda args..., result: c)` of the
    /// function `s`, which `def` has translated: `c` with the lambda's
    /// names standing for the function's parameters and `result` for its
    /// call, under the function's `requires` conditions.
    fn promise(&mut self, s: &Stmt, lambda: &Stmt, k: usize) -> Result<Promise, String> {
        let (
            StmtKind::Def { name, params, .. },
            StmtKind::Def {
                params: lambda_params,
                body,
                ..
            },
        ) = (&s.kind, &lambda.kind)
        else {
            unreachable!("only defs are passed")
        };
        let [
            Stmt {
                kind: StmtKind::Return(Some(condition)),
                ..
            },
        ] = body.as_slice()
        else {
            unreachable!("a lambda is one expression")
        };
        if lambda_params.len() != params.len() + 1 {
            return Err(format!(
                "its lambda takes {} names, and `{name}` has {} parameters and a result",
                lambda_params.len(),
                params.len()
            ));
        }
        let call = if params.is_empty() {
            (ident(name), P_ATOM)
        } else {
            (
                format!(
                    "{} {}",
                    ident(name),
                    params
                        .iter()
                        .map(|p| ident(p))
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
                P_APP,
            )
        };
        self.inline.clear();
        for (theirs, ours) in lambda_params.iter().zip(params) {
            self.inline.insert(theirs.clone(), (ident(ours), P_ATOM));
        }
        if let Some(result) = lambda_params.last() {
            self.inline.insert(result.clone(), call);
        }
        let goal = self.prop(condition);
        // The same promise about each loop's helper, at any values.
        let stated = goal
            .clone()
            .ok()
            .filter(|_| self.loops.iter().any(|l| !l.invariants.is_empty()));
        let induction = stated.and_then(|goal| {
            let result = lambda_params.last()?.clone();
            let mut loops = Vec::new();
            for l in &self.loops {
                let at_any = format!(
                    "{} {}",
                    l.helper,
                    l.variables
                        .iter()
                        .map(|v| ident(v))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                loops.push((
                    l.helper.clone(),
                    l.line,
                    l.variables.clone(),
                    l.invariants.clone(),
                    at_any,
                    l.results.clone(),
                    l.ends.clone(),
                ));
            }
            let mut claims = Vec::new();
            for (helper, line, variables, invariants, at_any, results, ends) in loops {
                self.inline.insert(result.clone(), (at_any, P_APP));
                claims.push(LoopClaim {
                    helper,
                    line,
                    variables,
                    invariants,
                    goal: if results.is_empty() {
                        self.prop(condition).ok()?
                    } else {
                        ends
                    },
                    results,
                });
            }
            Some(Induction {
                requires: self.requires.iter().map(|(lean, _)| lean.clone()).collect(),
                goal,
                loops: claims,
            })
        });
        self.inline.clear();
        let goal = goal?;

        let mut statement = format!("theorem {}_ensures", name);
        if k > 0 {
            statement.push_str(&(k + 1).to_string());
        }
        if !params.is_empty() {
            statement.push_str(&format!(" {}", typed(params)));
        }
        let mut hypotheses = Vec::new();
        for (i, (lean, _)) in self.requires.iter().enumerate() {
            // `h`, `h2`, ...: out of the way of a parameter of that name.
            let h = fresh("h", i, params);
            statement.push_str(&format!(" ({h} : {lean})"));
            hypotheses.push(h);
        }
        statement.push_str(&format!(" : {goal}"));
        Ok(Promise {
            function: name.clone(),
            params: params.clone(),
            line: lambda.line,
            python: self.text(condition),
            requires: self.requires.iter().map(|(_, py)| py.clone()).collect(),
            name: statement
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string(),
            statement,
            hypotheses,
            induction,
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
        StmtKind::Raise { .. } | StmtKind::Reraise => "`raise`",
        StmtKind::Try { .. } | StmtKind::TryFinally { .. } => "`try`",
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

    const CONTRACTS: &str = include_str!("../tests/lean/contracts.py");

    /// `requires` is a hypothesis and `ensures` the goal, with `result` the
    /// function's call (docs/CONTRACTS.md, "In Lean"). The body is
    /// translated without them.
    #[test]
    fn a_promise_is_a_theorem_with_requires_as_hypotheses() {
        let t = lean(CONTRACTS);
        assert!(t.refused.is_empty() && t.unstated.is_empty(), "{t:?}");
        let stated = |name: &str| {
            t.promises
                .iter()
                .find(|p| p.name == name)
                .unwrap_or_else(|| panic!("no {name}"))
                .statement
                .clone()
        };
        assert_eq!(
            stated("keep_within_ensures"),
            "theorem keep_within_ensures (reading low high : Int) (h : low ≤ high) : \
             low ≤ keep_within reading low high ∧ keep_within reading low high ≤ high"
        );
        // Two requires lines after a docstring, and two promises on one function.
        assert_eq!(
            stated("after_trip_ensures"),
            "theorem after_trip_ensures (battery drain : Int) (h : battery ≥ 0) (h2 : drain ≥ 0) : \
             after_trip battery drain ≥ 0 ∧ after_trip battery drain ≤ battery"
        );
        assert_eq!(
            stated("throttle_ensures2"),
            "theorem throttle_ensures2 (speed : Int) : throttle speed ≤ 100"
        );
        let p = &t.promises[0];
        assert_eq!((p.function.as_str(), p.line), ("throttle", 8));
        assert_eq!(p.python, "result >= 0");
        // The definition has no trace of the contract, and the theorem is
        // written under it as a comment.
        assert!(
            t.lean.contains(
                "def there_and_back (steps : Int) : Int :=\n  2 * steps\n\
                 -- promised (line 35): theorem there_and_back_ensures (steps : Int) : there_and_back steps % 2 = 0\n"
            ),
            "{}",
            t.lean
        );
        assert!(!t.lean.contains("requires") && !t.lean.contains("invariant"));
    }

    /// `decreases(e)` is the loop's measure, with no search: `(e + 1).toNat`,
    /// which goes down when e is 0 or more and the next e is smaller. `drive`
    /// spends a boost to add to its charge, which no searched measure
    /// follows; `back` states one that Lean refuses, with the value.
    #[test]
    fn decreases_is_the_measure_with_no_search() {
        let t = lean(CONTRACTS);
        assert!(
            t.lean
                .contains("termination_by (charge + 2 * boost + 1).toNat"),
            "{}",
            t.lean
        );
        assert!(crate::prove::check(&t.lean).ok());
        let src = "from contracts import decreases\n\n\ndef back(n: int) -> int:\n    while n != 0:\n        decreases(n)\n        n = n - 2\n    return n\n";
        let t = lean(src);
        assert!(
            t.lean.contains("termination_by (n + 1).toNat"),
            "{}",
            t.lean
        );
        let errors = crate::prove::check(&t.lean).errors;
        assert!(
            errors.iter().any(|e| e.contains("it is false when n = -1")),
            "{errors:?}"
        );
    }

    /// When a loop's invariants don't prove the promise, the first of the
    /// three things the proof needs that fails is named, with values: true
    /// at the start, kept by one time round, enough at the end.
    #[test]
    fn a_loop_proof_that_fails_says_which_part_fails() {
        use crate::prove::LoopFault;
        let fault = |src: &str| {
            let (_, checks) = check_promises(src).expect("parses");
            assert_eq!(checks[0].verdict, Verdict::Undecided, "{src}");
            checks[0].fault.clone()
        };
        // Says nothing about `total`: not enough when the loop ends.
        assert!(matches!(
            fault(
                "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda laps, result: result == 3 * laps)\ndef paces(laps: int) -> int:\n    requires(laps >= 0)\n    total = 0\n    i = 0\n    while i < laps:\n        invariant(i <= laps)\n        total = total + 3\n        i = i + 1\n    return total\n"
            ),
            Some(LoopFault::NotEnough { .. })
        ));
        // `total == 3 * i + 1`, with total and i both 0 at the start.
        assert_eq!(
            fault(
                "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda laps, result: result == 3 * laps)\ndef paces(laps: int) -> int:\n    requires(laps >= 0)\n    total = 0\n    i = 0\n    while i < laps:\n        invariant(total == 3 * i + 1)\n        invariant(i <= laps)\n        total = total + 3\n        i = i + 1\n    return total\n"
            ),
            Some(LoopFault::NotAtStart {
                in_loop: 0,
                invariant: 0,
                values: "laps = 0".into()
            })
        );
        // The loop adds 2, the invariant says 3.
        assert!(matches!(
            fault(
                "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda laps, result: result == 3 * laps)\ndef paces(laps: int) -> int:\n    requires(laps >= 0)\n    total = 0\n    i = 0\n    while i < laps:\n        invariant(total == 3 * i)\n        invariant(i <= laps)\n        total = total + 2\n        i = i + 1\n    return total\n"
            ),
            Some(LoopFault::NotKept {
                in_loop: 0,
                invariant: 0,
                ..
            })
        ));
        // No `requires`: `i <= laps` is false at the start for laps below 0.
        assert_eq!(
            fault(
                "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda laps, result: result == 3 * laps)\ndef paces(laps: int) -> int:\n    total = 0\n    i = 0\n    while i < laps:\n        invariant(total == 3 * i)\n        invariant(i <= laps)\n        total = total + 3\n        i = i + 1\n    return total\n"
            ),
            Some(LoopFault::NotAtStart {
                in_loop: 0,
                invariant: 1,
                values: "laps = -1".into()
            })
        );
        // Two loops (listed last first: 0 is the second loop, 1 the
        // first). The first loop's invariants don't say where it ends, so
        // the second loop's first invariant isn't known when it starts.
        let trip = |first: &str, step: &str| {
            format!(
                "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda out, back, result: result == 3 * out + 2 * back)\ndef trip(out: int, back: int) -> int:\n    requires(out >= 0)\n    requires(back >= 0)\n    paces = 0\n    i = 0\n    while i < out:\n        invariant(paces == 3 * i)\n{first}        paces = paces + 3\n        i = i + 1\n    j = 0\n    while j < back:\n        invariant(paces == 3 * out + 2 * j)\n        invariant(j <= back)\n        paces = paces + {step}\n        j = j + 1\n    return paces\n"
            )
        };
        assert!(matches!(
            fault(&trip("", "2")),
            Some(LoopFault::NotHandedOn {
                from: 1,
                in_loop: 0,
                invariant: 0,
                ..
            })
        ));
        // The second loop adds 3 where its invariant says 2. `requires`
        // still holds inside it, so `back = -1` isn't offered instead.
        assert!(matches!(
            fault(&trip("        invariant(i <= out)\n", "3")),
            Some(LoopFault::NotKept {
                in_loop: 0,
                invariant: 0,
                ..
            })
        ));
    }

    /// Loops one after another: a theorem for each loop's helper, the last
    /// loop's first. Where a loop ends by running the next, the case is
    /// that loop's theorem, its values read off the goal (`_`) and its
    /// invariants shown to hold there. Each theorem takes only the
    /// `requires` it needs.
    #[test]
    fn a_promise_is_proved_through_loops_one_after_another() {
        let (_, checks) = check_promises(CONTRACTS).expect("parses");
        let of = |f: &str| {
            checks
                .iter()
                .find(|c| c.promise.function == f)
                .unwrap_or_else(|| panic!("no {f}"))
        };
        assert_eq!(
            of("trip").proof.as_deref(),
            Some(
                "theorem trip_loop2_ensures (out back paces i j : Int) (inv : paces = 3 * out + 2 * j) (inv2 : j ≤ back) : \
                 trip.loop2 out back paces i j = 3 * out + 2 * back := by\n  \
                 fun_induction trip.loop2 out back paces i j\n  all_goals omega\n\n\
                 theorem trip_loop_ensures (out back paces i : Int) (h2 : back ≥ 0) (inv : paces = 3 * i) (inv2 : i ≤ out) : \
                 trip.loop out back paces i = 3 * out + 2 * back := by\n  \
                 fun_induction trip.loop out back paces i\n  \
                 · omega\n  \
                 · exact trip_loop2_ensures _ _ _ _ _ (by omega) (by omega)\n\n\
                 theorem trip_ensures (out back : Int) (h : out ≥ 0) (h2 : back ≥ 0) : trip out back = 3 * out + 2 * back := by\n  \
                 unfold trip\n  exact trip_loop_ensures out back 0 0 h2 (by omega) (by omega)\n"
            )
        );
        // A `break` leaves for the next loop as well: two of the first
        // loop's three cases are the second loop's theorem.
        let rest = of("charge_then_rest");
        let proof = rest.proof.as_deref().expect("proved");
        assert_eq!(
            rest.promise.induction.as_ref().map(|i| i.loops.len()),
            Some(3)
        );
        assert_eq!(
            proof
                .matches("  · exact charge_then_rest_loop2_ensures _ _ _ _ (by omega)\n")
                .count(),
            2,
            "{proof}"
        );
    }

    /// Code before the loop that branches: the function's theorem goes
    /// down its branches with `split`. Where one starts the loop, it is the
    /// loop's theorem at that branch's first values; where one runs no
    /// loop, arithmetic. A branch that breaks the promise without a loop is
    /// a real run, so the promise is false, with the values; a branch that
    /// starts the loop with an invariant false is named with its values.
    #[test]
    fn a_promise_is_proved_past_code_that_branches_before_the_loop() {
        let (_, checks) = check_promises(CONTRACTS).expect("parses");
        let proof = checks
            .iter()
            .find(|c| c.promise.function == "geared")
            .and_then(|c| c.proof.as_deref())
            .expect("proved");
        assert!(
            proof.ends_with(
                "theorem geared_ensures (steps gear : Int) (h : steps ≥ 0) : geared steps gear ≥ 0 := by\n  \
                 unfold geared\n  \
                 split\n  \
                 · omega\n  \
                 · split\n    \
                 · exact geared_loop_ensures steps gear 1 0 0 (by omega) (by omega) (by omega)\n    \
                 · split\n      \
                 · exact geared_loop_ensures steps gear 2 0 0 (by omega) (by omega) (by omega)\n      \
                 · exact geared_loop_ensures steps gear 3 0 0 (by omega) (by omega) (by omega)\n"
            ),
            "{proof}"
        );

        let program = |early: &str, top: &str| {
            format!(
                "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda steps, gear, result: result >= 0)\ndef geared(steps: int, gear: int) -> int:\n    requires(steps >= 0)\n    if gear <= 0:\n        return {early}\n    if gear == 1:\n        stride = 1\n    else:\n        stride = {top}\n    moved = 0\n    i = 0\n    while i < steps:\n        invariant(1 <= stride and stride <= 3)\n        invariant(moved >= 0)\n        moved = moved + stride\n        i = i + 1\n    return moved\n"
            )
        };
        let check = |early: &str, top: &str| {
            let (_, mut checks) = check_promises(&program(early, top)).expect("parses");
            let c = checks.remove(0);
            (c.verdict, c.fault)
        };
        assert_eq!(check("0", "3"), (Verdict::Proved, None));
        assert_eq!(
            check("-1", "3"),
            (Verdict::False("steps = 0, gear = 0".to_string()), None)
        );
        assert_eq!(
            check("0", "4"),
            (
                Verdict::Undecided,
                Some(crate::prove::LoopFault::NotAtStart {
                    in_loop: 0,
                    invariant: 0,
                    values: "steps = 0, gear = 2".to_string()
                })
            )
        );
    }

    /// A loop inside a loop: its theorem says where it ends (its
    /// invariants, and its test false, at what its helpers give), proved
    /// by induction on one helper with the other opened beside it. The
    /// loop around it brings that in as a fact for the case that runs it.
    #[test]
    fn a_promise_is_proved_through_a_loop_inside_a_loop() {
        let (_, checks) = check_promises(CONTRACTS).expect("parses");
        let of = |f: &str| {
            checks
                .iter()
                .find(|c| c.promise.function == f)
                .and_then(|c| c.proof.as_deref())
                .unwrap_or_else(|| panic!("{f} isn't proved"))
        };
        assert_eq!(
            of("plant"),
            "theorem plant_loop2_ends (rows seeds r c : Int) (inv : 0 ≤ c ∧ c ≤ 4) (inv2 : seeds = 4 * r + c) : \
             (0 ≤ plant.loop2.c rows seeds r c ∧ plant.loop2.c rows seeds r c ≤ 4) ∧ \
             plant.loop2.seeds rows seeds r c = 4 * r + plant.loop2.c rows seeds r c ∧ \
             ¬plant.loop2.c rows seeds r c < 4 := by\n  \
             fun_induction plant.loop2.c rows seeds r c\n  \
             all_goals unfold plant.loop2.seeds\n  \
             all_goals omega\n\n\
             theorem plant_loop_ensures (rows seeds r : Int) (inv : 0 ≤ r ∧ r ≤ rows) (inv2 : seeds = 4 * r) : \
             plant.loop rows seeds r = 4 * rows := by\n  \
             fun_induction plant.loop rows seeds r\n  \
             · rename_i seeds r hc ih\n    \
             have ends := plant_loop2_ends rows seeds r 0 (by omega) (by omega)\n    \
             omega\n  \
             · omega\n\n\
             theorem plant_ensures (rows : Int) (h : rows ≥ 0) : plant rows = 4 * rows := by\n  \
             unfold plant\n  \
             exact plant_loop_ensures rows 0 0 (by omega) (by omega)\n"
        );
        // With a `break`, where the loop ends is its invariants alone.
        assert!(
            of("pack").starts_with(
                "theorem pack_loop2_ends (bins cap load b item : Int) (inv : 0 ≤ load ∧ load ≤ cap) : \
                 0 ≤ pack.loop2.load bins cap load b item ∧ pack.loop2.load bins cap load b item ≤ cap := by\n  \
                 fun_induction pack.loop2.load bins cap load b item\n  \
                 all_goals omega\n"
            ),
            "{}",
            of("pack")
        );
    }

    /// What can be wrong with a loop inside a loop, each said of the right
    /// loop: an invariant false where it starts, one it doesn't keep, one
    /// a `break` leaves false; and the loop around it, which counts on
    /// where the inside one ends (its values named by variable and line).
    #[test]
    fn a_loop_inside_a_loop_that_fails_says_which_part_fails() {
        use crate::prove::LoopFault;
        let program = |first: &str, step: &str, bound: &str, extra: &str| {
            format!(
                "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda rows, result: result == 4 * rows)\ndef plant(rows: int) -> int:\n    requires(rows >= 0)\n    seeds = 0\n    r = 0\n    c = 0\n    while r < rows:\n        invariant(0 <= r and r <= rows)\n        invariant(seeds == 4 * r)\n        c = {first}\n        while c < 4:\n            invariant({bound})\n            invariant(seeds == 4 * r + c)\n            seeds = seeds + {step}\n{extra}            c = c + 1\n        r = r + 1\n    return seeds\n"
            )
        };
        let fault = |first: &str, step: &str, bound: &str, extra: &str| {
            let (_, mut checks) =
                check_promises(&program(first, step, bound, extra)).expect("parses");
            let c = checks.remove(0);
            (c.verdict, c.fault)
        };
        const BOUND: &str = "0 <= c and c <= 4";
        assert_eq!(fault("0", "1", BOUND, ""), (Verdict::Proved, None));
        // Loops are listed the inside one first: 0 is the loop on line
        // 14, 1 the loop on line 10.
        assert_eq!(
            fault("1", "1", BOUND, "").1,
            Some(LoopFault::NotAtInner {
                outer: 1,
                in_loop: 0,
                invariant: 1,
                values: "rows = 1, r = 0, seeds = 0".to_string()
            })
        );
        assert_eq!(
            fault("0", "2", BOUND, "").1,
            Some(LoopFault::NotKept {
                in_loop: 0,
                invariant: 1,
                values: "rows = 0, c = 0, seeds = 0, r = 0".to_string()
            })
        );
        assert_eq!(
            fault(
                "0",
                "1",
                BOUND,
                "            if seeds > 100:\n                break\n"
            )
            .1,
            Some(LoopFault::NotAtBreak {
                in_loop: 0,
                invariant: 1,
                values: "rows = 0, c = 0, seeds = 100, r = 25".to_string()
            })
        );
        // The inside loop keeps `0 <= c`, which doesn't say where it ends.
        assert_eq!(
            fault("0", "1", "0 <= c", "").1,
            Some(LoopFault::NotKept {
                in_loop: 1,
                invariant: 1,
                values: "rows = 1, r = 0, seeds = 0, c = 5 after the loop on line 14, \
                         seeds = 5 after the loop on line 14"
                    .to_string()
            })
        );
    }

    /// The proofs file states each theorem exactly as the translator does:
    /// tools/lean_prove_diff.py checks that file in real Lean.
    #[test]
    fn the_proofs_file_states_the_promises_as_the_translator_does() {
        let proofs = include_str!("../tests/lean/contracts.proofs.lean");
        let (_, checks) = check_promises(CONTRACTS).expect("parses");
        let mut theorems = 0;
        for c in checks.iter().filter(|c| c.verdict == Verdict::Proved) {
            let proof = c.proof.as_ref().expect("a proved promise has its proof");
            assert!(proofs.contains(proof.as_str()), "missing:\n{proof}");
            theorems += proof.matches("theorem ").count();
        }
        assert_eq!(proofs.matches("\ntheorem ").count(), theorems);
    }

    /// A loop's promise is the loop's theorem at the first values: the
    /// invariants are its hypotheses, induction on the helper proves it,
    /// and `requires` goes into it only when the proof needs it.
    #[test]
    fn a_loop_promise_is_proved_by_induction_from_its_invariants() {
        let (_, checks) = check_promises(CONTRACTS).expect("parses");
        let proof = |f: &str| {
            checks
                .iter()
                .find(|c| c.promise.function == f)
                .unwrap_or_else(|| panic!("no {f}"))
                .proof
                .clone()
                .unwrap_or_else(|| panic!("{f} isn't proved"))
        };
        assert_eq!(
            proof("paces"),
            "theorem paces_loop_ensures (laps total i : Int) (inv : total = 3 * i) (inv2 : i ≤ laps) : \
             paces.loop laps total i = 3 * laps := by\n  \
             fun_induction paces.loop laps total i\n  all_goals omega\n\n\
             theorem paces_ensures (laps : Int) (h : laps ≥ 0) : paces laps = 3 * laps := by\n  \
             unfold paces\n  exact paces_loop_ensures laps 0 0 (by omega) (by omega)\n"
        );
        // A `for` loop's counter is one of the helper's variables.
        assert!(proof("load").contains("fun_induction load.loop boxes weight b"));
        // The loop's theorem takes the `requires` when it can't do without.
        assert!(
            proof("fill").contains(
                "theorem fill_loop_ensures (size level : Int) (h : size ≥ 10) (inv : level ≤ 10)"
            ) && proof("fill").contains("exact fill_loop_ensures size 0 h (by omega)")
        );
        // An invariant that doesn't carry the promise proves nothing, and
        // no value is made up for what the loop returns.
        let weak = checks
            .iter()
            .find(|c| c.promise.function == "paces_weak")
            .expect("paces_weak");
        assert_eq!((&weak.verdict, &weak.proof), (&Verdict::Undecided, &None));
    }

    /// A loop the checker can't show ends is a definition Lean refuses:
    /// that function's promise is set aside with the reason, and the other
    /// functions' promises are judged as before.
    #[test]
    fn a_refused_definition_spoils_only_its_own_promise() {
        let src = "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda start, result: result == 0)\ndef countdown(start: int) -> int:\n    requires(start >= 0)\n    left = start\n    while left != 0:\n        invariant(left >= 0)\n        left = left - 1\n    return left\n\n\n@ensures(lambda speed, result: result >= 0)\ndef throttle(speed: int) -> int:\n    if speed < 0:\n        return 0\n    return speed\n";
        let (t, checks) = check_promises(src).expect("parses");
        assert_eq!(checks.len(), 1);
        assert_eq!(
            (checks[0].promise.function.as_str(), &checks[0].verdict),
            ("throttle", &Verdict::Proved)
        );
        assert_eq!(t.unstated.len(), 1);
        let (function, line, reason) = &t.unstated[0];
        assert_eq!((function.as_str(), *line), ("countdown", 4));
        assert!(
            reason.starts_with("Lean doesn't accept the function as written: "),
            "{reason}"
        );
    }

    /// Proved for every input; false, with values that meet `requires`;
    /// or, for a loop, left for a written proof: never a guess about what
    /// the loop returns.
    #[test]
    fn each_promise_is_proved_refuted_or_left() {
        let (_, checks) = check_promises(CONTRACTS).expect("parses");
        let verdict = |f: &str| {
            checks
                .iter()
                .find(|c| c.promise.function == f)
                .unwrap_or_else(|| panic!("no {f}"))
                .verdict
                .clone()
        };
        assert_eq!(verdict("keep_within"), Verdict::Proved);
        assert_eq!(verdict("after_trip"), Verdict::Proved);
        assert_eq!(verdict("there_and_back"), Verdict::Proved);
        assert_eq!(
            verdict("double_turn"),
            Verdict::False("turn = -1".to_string())
        );
        assert_eq!(verdict("handshakes"), Verdict::Undecided);
        for looped in ["paces", "load", "drain_to_reserve", "countdown", "fill"] {
            assert_eq!(verdict(looped), Verdict::Proved, "{looped}");
        }

        // Without its `requires`, the same promise is false, and the values
        // say where.
        let loose = "from contracts import ensures\n\n\n@ensures(lambda battery, drain, result: result >= 0 and result <= battery)\ndef after_trip(battery: int, drain: int) -> int:\n    if drain > battery:\n        return 0\n    return battery - drain\n";
        let (_, checks) = check_promises(loose).expect("parses");
        assert!(
            matches!(&checks[0].verdict, Verdict::False(v) if v.contains("battery = ") && v.contains("drain = ")),
            "{:?}",
            checks[0].verdict
        );
    }

    /// A promise that can't be stated says why, and names the function.
    #[test]
    fn a_promise_outside_the_slice_is_unstated() {
        let t = lean(
            "from contracts import ensures\n\n\n@ensures(lambda xs, result: result >= 0)\ndef count(xs: list) -> int:\n    return len(xs)\n",
        );
        assert!(t.promises.is_empty());
        assert_eq!(
            t.unstated,
            [(
                "count".to_string(),
                4,
                "the function isn't translated".to_string()
            )]
        );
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

    /// A `while` loop becomes a helper that calls itself with the next
    /// values (the assignments folded into its arguments), and the
    /// function calls it with the first ones.
    #[test]
    fn a_while_loop_becomes_a_helper() {
        let t = lean(
            "def sum_to(n: int) -> int:\n    total = 0\n    i = 0\n    while i < n:\n        total = total + i\n        i = i + 1\n    return total\n",
        );
        assert_eq!(t.translated, ["sum_to"], "{:?}", t.refused);
        assert!(
            t.lean.contains(
                "def sum_to.loop (n total i : Int) : Int :=\n  if i < n then\n    sum_to.loop n (total + i) (i + 1)\n  else\n    total\ntermination_by (n - i).toNat\ndecreasing_by all_goals omega\n\ndef sum_to (n : Int) : Int :=\n  sum_to.loop n 0 0\n"
            ),
            "{}",
            t.lean
        );
        // Outside the first step for loops, refused with the reason.
        let t = lean(
            "def a(n: int) -> int:\n    i = 0\n    while i < n:\n        if i > 5:\n            return i\n        i = i + 1\n    return i\n\ndef b(n: int) -> int:\n    while n > 0:\n        k = n\n        n = n - 1\n    return n\n",
        );
        // `a` has an `if` inside its loop, which is a path now; `b` gives
        // `k` its first value inside the loop, which is refused.
        assert_eq!(t.translated, ["a"], "{:?}", t.refused);
        assert!(
            t.refused[0]
                .2
                .contains("`k` first gets a value inside the loop"),
            "{:?}",
            t.refused
        );
    }

    /// The code after a loop runs as paths too, ending in `return`; `break`
    /// goes on with it under the values at the break; `while i <= n` gets
    /// the gap plus one.
    #[test]
    fn code_after_a_loop_and_break_into_it() {
        let t = lean(
            "def first_multiple(n: int, k: int) -> int:\n    i = 1\n    found = 0\n    while i <= n:\n        if i % k == 0:\n            found = i\n            break\n        i = i + 1\n    if found == 0:\n        return -1\n    return found * 10\n\ndef open_end(n: int) -> int:\n    i = 0\n    while i < n:\n        i = i + 1\n    if i > 3:\n        return i\n",
        );
        assert!(
            t.lean.contains("    if Int.fmod i k = 0 then\n      if i = 0 then\n        -1\n      else\n        i * 10\n"),
            "{}",
            t.lean
        );
        assert!(
            t.lean.contains("termination_by (n - i + 1).toNat"),
            "{}",
            t.lean
        );
        assert!(
            t.refused[0].2.contains("needs to end in a `return`"),
            "{:?}",
            t.refused
        );
    }

    /// Loops one after another: each has its own helper, the first's exit
    /// calls the second's, and a `break` path reaches the same one. A
    /// loop's test gives measures (`while j < 3`: `(3 - j).toNat`).
    #[test]
    fn loops_one_after_another_chain_their_helpers() {
        let t = lean(
            "def f(n: int) -> int:\n    i = 0\n    while i < n:\n        if i == 5:\n            break\n        i = i + 1\n    j = 0\n    while j < 3:\n        i = i * 2\n        j = j + 1\n    return i\n",
        );
        assert_eq!(t.translated, ["f"], "{:?}", t.refused);
        assert!(
            t.lean.contains("def f.loop2 (n i j : Int) : Int :="),
            "{}",
            t.lean
        );
        assert!(
            t.lean.contains("termination_by (3 - j).toNat"),
            "{}",
            t.lean
        );
        assert_eq!(t.lean.matches("def f.loop2 ").count(), 1, "{}", t.lean);
        // f.loop2 is printed first: f.loop calls it.
        assert!(
            t.lean.find("def f.loop2 ") < t.lean.find("def f.loop "),
            "{}",
            t.lean
        );
        assert!(t.lean.contains("      f.loop2 n i 0\n"), "{}", t.lean);
    }

    /// A loop inside another gets a helper for each variable it changes,
    /// which gives that variable's value when the loop is over; the loop
    /// around it carries on with those. A `break` ends such a helper with
    /// its variable as it is there.
    #[test]
    fn a_loop_inside_a_loop_gives_each_variable_it_changes() {
        let t = lean(
            "def fill(bins: int, cap: int) -> int:\n    load = 0\n    for b in range(bins):\n        for item in range(4):\n            if load + 3 > cap:\n                break\n            load = load + 3\n    return load\n",
        );
        assert_eq!(t.translated, ["fill"], "{:?}", t.refused);
        assert!(
            t.lean.contains(
                "def fill.loop2.load (bins cap load b item : Int) : Int :=\n  \
                 if item < 4 then\n    \
                 if load + 3 > cap then\n      \
                 load\n    \
                 else\n      \
                 fill.loop2.load bins cap (load + 3) b (item + 1)\n  \
                 else\n    \
                 load\n\
                 termination_by (4 - item).toNat\n"
            ),
            "{}",
            t.lean
        );
        assert!(
            t.lean
                .contains("def fill.loop2.item (bins cap load b item : Int) : Int :="),
            "{}",
            t.lean
        );
        // The loop around it takes what the helper gives; the loop
        // inside's own counter isn't one of its variables.
        assert!(
            t.lean.contains(
                "def fill.loop (bins cap load b : Int) : Int :=\n  \
                 if b < bins then\n    \
                 fill.loop bins cap (fill.loop2.load bins cap load b 0) (b + 1)\n"
            ),
            "{}",
            t.lean
        );
        // `return` there would leave both loops at once.
        let t = lean(
            "def f(n: int) -> int:\n    t = 0\n    for i in range(n):\n        for j in range(3):\n            if t > 9:\n                return t\n            t = t + 1\n    return t\n",
        );
        assert!(
            t.refused[0]
                .2
                .contains("`return` inside a loop that is inside another loop"),
            "{:?}",
            t.refused
        );
        // The loop inside moves what the loop around it counts with.
        let t = lean(
            "def g(n: int) -> int:\n    i = 0\n    while i < n:\n        while i < 3:\n            i = i + 1\n        i = i + 1\n    return i\n",
        );
        assert!(
            t.refused[0]
                .2
                .contains("the loop inside it (line 4) changes `i`, which this loop's test reads"),
            "{:?}",
            t.refused
        );
    }

    /// A loop inside an `if` gets its helper there; the variables keep the
    /// order they first got a value in.
    #[test]
    fn a_loop_inside_an_if() {
        let t = lean(
            "def pick(n: int, fast: int) -> int:\n    total = 0\n    if fast > 0:\n        i = 0\n        while i < n:\n            total = total + 2\n            i = i + 1\n        return total\n    return total\n",
        );
        assert_eq!(t.translated, ["pick"], "{:?}", t.refused);
        assert!(
            t.lean
                .contains("def pick.loop (n fast total i : Int) : Int :="),
            "{}",
            t.lean
        );
        assert!(
            t.lean.contains("def pick (n fast : Int) : Int :=\n  if fast > 0 then\n    pick.loop n fast 0 0\n  else\n    0\n"),
            "{}",
            t.lean
        );
    }

    /// Inside a loop, each path ends in the next call (the end, `continue`)
    /// or a value (`return`, `break`); a `for` over `range` steps its
    /// counter and measures the gap to its end.
    #[test]
    fn loop_bodies_are_paths_and_range_loops_count() {
        let t = lean(
            "def skip(n: int) -> int:\n    total = 0\n    i = 0\n    while i < n:\n        i = i + 1\n        if i % 3 == 0:\n            continue\n        total = total + i\n    return total\n\ndef upto(n: int) -> int:\n    total = 0\n    for i in range(1, n + 1):\n        total = total + i\n    return total\n\ndef bad(n: int) -> int:\n    total = 0\n    for i in range(n):\n        i = i + 1\n    return total\n",
        );
        assert!(
            t.lean.contains("    if (i + 1) % 3 = 0 then\n      skip.loop n total (i + 1)\n    else\n      skip.loop n (total + (i + 1)) (i + 1)\n"),
            "{}",
            t.lean
        );
        assert!(
            t.lean.contains("  if i < n + 1 then\n    upto.loop n (total + i) (i + 1)\n  else\n    total\ntermination_by (n + 1 - i).toNat"),
            "{}",
            t.lean
        );
        assert!(
            t.refused[0].2.contains("`i` is changed inside the loop"),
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
