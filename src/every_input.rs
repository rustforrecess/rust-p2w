//! Level 1 of docs/CONTRACTS.md "How sure": run each function on every
//! small input and report the first one that breaks a contract, raises an
//! error, or doesn't finish.
//!
//! For each top-level function whose parameters are all `int` or `bool`,
//! one program is generated: the student's file with its top-level
//! statements other than definitions, imports and assignments blanked out
//! (so every line number is still the student's), and a driver loop after
//! it that calls the function on each input. An input that doesn't meet
//! the function's own leading `requires` lines is skipped, not run: those
//! lines say which inputs the function is for. The program runs in the step
//! debugger's `Vm`, which gives the same answers as both backends, one
//! statement per step; a case that takes more than `STEP_BUDGET` steps is
//! reported as not finishing.

use crate::ast::{Expr, ExprKind, Stmt, StmtKind};
use crate::debug::{Status, Vm};
use crate::error::CompileError;

/// Each `int` parameter ranges over `-RANGE..=RANGE`, shrunk so all the
/// combinations fit under `MAX_CASES`.
pub const RANGE: i64 = 50;
pub const MAX_CASES: u64 = 10_000;
/// Statements one case may run before it counts as not finishing.
pub const STEP_BUDGET: u64 = 100_000;

const CASE: &str = "_p2w_case_";
const PRE: &str = "_p2w_pre";

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Every input ran with no error: `ran` of the `tried` inputs met
    /// `requires` (all of them when there is none).
    Passed { ran: u64, tried: u64 },
    /// The first failing input, as `name = value` pairs, and the error.
    Failed {
        inputs: Vec<(String, String)>,
        message: String,
    },
    /// The first input that ran past the step budget.
    DidNotFinish { inputs: Vec<(String, String)> },
    /// A `requires` condition itself raised an error on this input.
    RequiresFailed {
        inputs: Vec<(String, String)>,
        message: String,
    },
    /// Not run, and why.
    NotChecked { reason: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct FunctionReport {
    pub function: String,
    /// What was tried, in words: `n from -50 to 50`.
    pub covered: String,
    pub outcome: Outcome,
}

impl FunctionReport {
    /// One line for the student.
    pub fn text(&self) -> String {
        let f = &self.function;
        let pairs = |inputs: &[(String, String)]| {
            if inputs.is_empty() {
                "no inputs".to_string()
            } else {
                inputs
                    .iter()
                    .map(|(n, v)| format!("{n} = {v}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        match &self.outcome {
            Outcome::Passed { ran, tried } if ran == tried => {
                format!(
                    "`{f}`: no error for any {} ({tried} {}).",
                    self.covered,
                    plural(*tried, "input", "inputs")
                )
            }
            Outcome::Passed { ran, tried } => format!(
                "`{f}`: no error for any {} that meets `requires` ({ran} of {tried} inputs).",
                self.covered
            ),
            Outcome::Failed { inputs, message } => {
                format!("`{f}` fails for {}: {message}", pairs(inputs))
            }
            Outcome::DidNotFinish { inputs } => format!(
                "`{f}` didn't finish within {STEP_BUDGET} steps for {}.",
                pairs(inputs)
            ),
            Outcome::RequiresFailed { inputs, message } => format!(
                "`{f}`: its `requires` condition itself fails for {}: {message}",
                pairs(inputs)
            ),
            Outcome::NotChecked { reason } => format!("`{f}`: not checked, {reason}."),
        }
    }

    pub fn ok(&self) -> bool {
        matches!(
            self.outcome,
            Outcome::Passed { .. } | Outcome::NotChecked { .. }
        )
    }
}

fn plural(n: u64, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

#[derive(Clone, Copy, PartialEq)]
enum Param {
    Int,
    Bool,
}

/// Check every top-level function of `source`. A program that doesn't
/// compile is refused with its compile error.
pub fn check(source: &str) -> Result<Vec<FunctionReport>, CompileError> {
    // Refuse what Run refuses, with Run's message, before generating anything.
    Vm::new(source)?;
    let tokens = crate::lexer::lex(source)?;
    let program = crate::parser::parse(&tokens)?;
    let kept = setup_lines(source, &program);
    let requires_names = requires_names(&program);
    let mut out = Vec::new();
    for s in &program {
        if let StmtKind::Def {
            name,
            params,
            param_types,
            body,
            ..
        } = &s.kind
            && !name.starts_with(crate::parser::DECORATOR_MARK)
        {
            out.push(check_function(
                source,
                &kept,
                name,
                params,
                param_types,
                body,
                &requires_names,
            ));
        }
    }
    Ok(out)
}

/// The source with every top-level statement but definitions, imports and
/// assignments blanked out, line for line.
fn setup_lines(source: &str, program: &[Stmt]) -> Vec<String> {
    let mut lines: Vec<String> = source.lines().map(str::to_string).collect();
    let starts: Vec<usize> = program.iter().map(|s| s.line).collect();
    for (i, s) in program.iter().enumerate() {
        let keep = matches!(
            s.kind,
            StmtKind::Def { .. }
                | StmtKind::ClassDef { .. }
                | StmtKind::Import(_)
                | StmtKind::Assign(..)
                | StmtKind::AnnAssign { .. }
        );
        if keep {
            continue;
        }
        let first = s.line.max(1);
        let last = starts
            .get(i + 1)
            .map(|n| n.saturating_sub(1))
            .unwrap_or(lines.len());
        for l in lines.iter_mut().take(last).skip(first - 1) {
            l.clear();
        }
    }
    lines
}

/// What `requires` is called in this file: local names bound to it by
/// `from contracts import requires [as r]`, and `m.requires` for each
/// `import contracts [as m]`.
struct RequiresNames {
    local: Vec<String>,
    modules: Vec<String>,
}

fn requires_names(program: &[Stmt]) -> RequiresNames {
    let mut names = RequiresNames {
        local: Vec::new(),
        modules: Vec::new(),
    };
    for s in program {
        if let StmtKind::Import(items) = &s.kind {
            for n in items {
                let (path, alias) = match n.split_once(" as ") {
                    Some((p, a)) => (p, Some(a)),
                    None => (n.as_str(), None),
                };
                match path.split_once(':') {
                    Some(("contracts", "requires")) => {
                        names.local.push(alias.unwrap_or("requires").to_string())
                    }
                    None if path == "contracts" => {
                        names.modules.push(alias.unwrap_or("contracts").to_string())
                    }
                    _ => {}
                }
            }
        }
    }
    names
}

/// The conditions of a function's leading `requires` lines (after its
/// docstring), as the student wrote them.
fn leading_requires(body: &[Stmt], names: &RequiresNames, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for s in body {
        let StmtKind::Expr(e) = &s.kind else { break };
        let arg = match &e.kind {
            ExprKind::Str(_) if out.is_empty() => continue,
            ExprKind::Call(n, args) if names.local.contains(n) => args.first(),
            ExprKind::MethodCall(obj, m, args) if m == "requires" => match &obj.kind {
                ExprKind::Name(o) if names.modules.contains(o) => args.first(),
                _ => break,
            },
            _ => break,
        };
        let Some(arg) = arg else { break };
        out.push(text(source, arg));
    }
    out
}

fn text(source: &str, e: &Expr) -> String {
    let (a, b) = e.full_span;
    source.get(a..b).unwrap_or("True").to_string()
}

fn param_kind(t: &Option<Expr>) -> Option<Param> {
    match t.as_ref().map(|e| &e.kind) {
        Some(ExprKind::Name(n)) if n == "int" => Some(Param::Int),
        Some(ExprKind::Name(n)) if n == "bool" => Some(Param::Bool),
        _ => None,
    }
}

/// The largest `r <= RANGE` with `(2r + 1)^ints * 2^bools <= MAX_CASES`.
fn range_for(ints: u32, bools: u32) -> i64 {
    let fits = |r: i64| {
        let mut n: u64 = 1u64 << bools;
        for _ in 0..ints {
            n = n.saturating_mul((2 * r + 1) as u64);
        }
        n <= MAX_CASES
    };
    (0..=RANGE).rev().find(|&r| fits(r)).unwrap_or(0)
}

fn check_function(
    source: &str,
    kept: &[String],
    name: &str,
    params: &[String],
    param_types: &[Option<Expr>],
    body: &[Stmt],
    names: &RequiresNames,
) -> FunctionReport {
    let report = |covered: String, outcome| FunctionReport {
        function: name.to_string(),
        covered,
        outcome,
    };
    let mut kinds = Vec::new();
    for (p, t) in params.iter().zip(param_types) {
        match param_kind(t) {
            Some(k) => kinds.push(k),
            None => {
                return report(
                    String::new(),
                    Outcome::NotChecked {
                        reason: format!(
                            "because `{p}` isn't marked `int` or `bool` (level 1 tries only those)"
                        ),
                    },
                );
            }
        }
    }
    let ints = kinds.iter().filter(|k| **k == Param::Int).count() as u32;
    let bools = kinds.len() as u32 - ints;
    let r = range_for(ints, bools);
    let covered = if params.is_empty() {
        "call (it takes no inputs)".to_string()
    } else {
        params
            .iter()
            .zip(&kinds)
            .map(|(p, k)| match k {
                Param::Int => format!("{p} from {} to {r}", -r),
                Param::Bool => format!("{p} False or True"),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let tried: u64 = kinds
        .iter()
        .map(|k| match k {
            Param::Int => (2 * r + 1) as u64,
            Param::Bool => 2,
        })
        .product();
    let conditions = leading_requires(body, names, source);

    // The generated program: the kept setup, then the precondition and the
    // driver loop.
    let mut lines: Vec<String> = kept.to_vec();
    lines.push(String::new());
    if !conditions.is_empty() {
        let sig = params
            .iter()
            .zip(&kinds)
            .map(|(p, k)| format!("{p}: {}", if *k == Param::Int { "int" } else { "bool" }))
            .collect::<Vec<_>>()
            .join(", ");
        let all = conditions
            .iter()
            .map(|c| format!("({c})"))
            .collect::<Vec<_>>()
            .join(" and ");
        lines.push(format!("def {PRE}({sig}) -> bool:"));
        lines.push(format!("    return {all}"));
        lines.push(String::new());
    }
    let mut indent = String::new();
    if params.is_empty() {
        // A loop all the same, so every driver has a case variable in scope.
        lines.push(format!("for {CASE}once in range(1):"));
        indent.push_str("    ");
    }
    for (p, k) in params.iter().zip(&kinds) {
        let over = match k {
            Param::Int => format!("range({}, {})", -r, r + 1),
            Param::Bool => "[False, True]".to_string(),
        };
        lines.push(format!("{indent}for {CASE}{p} in {over}:"));
        indent.push_str("    ");
    }
    let args = params
        .iter()
        .map(|p| format!("{CASE}{p}"))
        .collect::<Vec<_>>()
        .join(", ");
    let pre_line = if conditions.is_empty() {
        None
    } else {
        lines.push(format!("{indent}if {PRE}({args}):"));
        indent.push_str("    ");
        Some(lines.len())
    };
    lines.push(format!("{indent}{name}({args})"));
    let call_line = lines.len();
    let program = lines.join("\n") + "\n";

    let mut vm = match Vm::new(&program) {
        Ok(vm) => vm,
        Err(e) => {
            return report(
                covered,
                Outcome::NotChecked {
                    reason: format!("because its test program didn't build: {e}"),
                },
            );
        }
    };
    let case_now = |vm: &Vm| -> Vec<(String, String)> {
        let vars = vm.variables_at(0).unwrap_or_default();
        params
            .iter()
            .map(|p| {
                let key = format!("{CASE}{p}");
                let v = vars
                    .iter()
                    .find(|(n, _)| *n == key)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| "?".into());
                (p.clone(), v)
            })
            .collect()
    };
    // The driver is where its case variables are in scope. (Spliced modules
    // keep their own files' line numbers; the Vm doesn't pause in them, and
    // this test doesn't depend on that.)
    let in_driver = |vm: &Vm| {
        vm.variables_at(0)
            .unwrap_or_default()
            .iter()
            .any(|(n, _)| n.starts_with(CASE))
    };
    let mut ran = 0u64;
    let mut steps = 0u64;
    let mut inputs = Vec::new();
    let mut last_top_line = 0usize;
    while vm.is_paused() {
        if vm.call_stack().len() == 1
            && let Some(line) = vm.current_line()
        {
            last_top_line = 0;
            if in_driver(&vm) {
                last_top_line = line;
                inputs = case_now(&vm);
                if line == call_line {
                    ran += 1;
                    steps = 0;
                }
            }
        }
        vm.step();
        steps += 1;
        if steps > STEP_BUDGET {
            return report(covered, Outcome::DidNotFinish { inputs });
        }
    }
    match vm.status().clone() {
        Status::Error { message, .. } => {
            let outcome = if last_top_line == call_line {
                Outcome::Failed { inputs, message }
            } else if Some(last_top_line) == pre_line {
                Outcome::RequiresFailed { inputs, message }
            } else {
                Outcome::NotChecked {
                    reason: format!("because the program's setup stopped: {message}"),
                }
            };
            report(covered, outcome)
        }
        _ => report(covered, Outcome::Passed { ran, tried }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(src: &str) -> FunctionReport {
        let mut r = check(src).expect("compiles");
        assert_eq!(r.len(), 1, "{r:?}");
        r.remove(0)
    }

    const H: &str = "from contracts import requires, invariant\n\n\n";

    #[test]
    fn a_function_that_holds_reports_what_was_covered() {
        let r = one(&format!(
            "{H}def half(n: int) -> int:\n    requires(n >= 0)\n    return n // 2\n\n\nprint(half(8))\n"
        ));
        assert_eq!(
            r.outcome,
            Outcome::Passed {
                ran: 51,
                tried: 101
            }
        );
        assert_eq!(
            r.text(),
            "`half`: no error for any n from -50 to 50 that meets `requires` (51 of 101 inputs)."
        );
    }

    #[test]
    fn without_requires_every_input_runs() {
        let r = one("def double(n: int) -> int:\n    return n * 2\n");
        assert_eq!(
            r.text(),
            "`double`: no error for any n from -50 to 50 (101 inputs)."
        );
    }

    #[test]
    fn a_broken_invariant_names_the_first_input_and_the_students_lines() {
        let r = one(&format!(
            "{H}def total(n: int) -> int:\n    requires(n >= 0)\n    t = 0\n    i = 0\n    while i < n:\n        invariant(t >= i)\n        t = t + i - 3\n        i = i + 1\n    return t\n"
        ));
        assert_eq!(
            r.text(),
            "`total` fails for n = 2: AssertionError: the loop on line 8 should keep t >= i, but t = -3, i = 1 (line 9)."
        );
    }

    #[test]
    fn a_wrong_answer_is_found_through_ensures() {
        let r = one(
            "from contracts import ensures\n\n\n@ensures(lambda n, result: result >= n)\ndef bump(n: int) -> int:\n    if n > 7:\n        return n - 1\n    return n + 1\n",
        );
        assert_eq!(
            r.text(),
            "`bump` fails for n = 8: AssertionError: `bump` promised result >= n, but returned 7 for n = 8 (line 4)."
        );
    }

    #[test]
    fn an_error_on_some_input_is_found() {
        let r = one("def share(n: int) -> int:\n    return 100 // n\n");
        match &r.outcome {
            Outcome::Failed { inputs, message } => {
                assert_eq!(inputs, &[("n".to_string(), "0".to_string())]);
                assert!(message.contains("ZeroDivisionError"), "{message}");
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn a_loop_that_never_ends_is_reported() {
        let r =
            one("def spin(n: int) -> int:\n    while n != 0:\n        n = n - 1\n    return n\n");
        assert_eq!(
            r.text(),
            "`spin` didn't finish within 100000 steps for n = -50."
        );
    }

    #[test]
    fn two_parameters_shrink_the_range_and_bools_take_both_values() {
        let r = one(
            "def pick(a: int, b: int, first: bool) -> int:\n    if first:\n        return a\n    return b\n",
        );
        // 69 * 69 * 2 = 9522 fits under MAX_CASES; 71 * 71 * 2 = 10082 doesn't.
        assert_eq!(
            r.covered,
            "a from -34 to 34, b from -34 to 34, first False or True"
        );
        assert_eq!(
            r.outcome,
            Outcome::Passed {
                ran: 69 * 69 * 2,
                tried: 69 * 69 * 2
            }
        );
    }

    #[test]
    fn other_parameter_types_are_not_checked() {
        let r = one("def first(xs: list[int]) -> int:\n    return xs[0]\n");
        assert_eq!(
            r.text(),
            "`first`: not checked, because `xs` isn't marked `int` or `bool` (level 1 tries only those)."
        );
    }

    #[test]
    fn top_level_code_is_not_run() {
        let r = one("def double(n: int) -> int:\n    return n * 2\n\n\nprint(1 // 0)\n");
        assert!(r.ok(), "{r:?}");
    }

    /// `requires` skips inputs only at the function being checked: a call
    /// inside it that breaks another function's `requires` is a bug found.
    #[test]
    fn a_call_that_breaks_anothers_requires_is_a_failure() {
        let r = check(&format!(
            "{H}def half(n: int) -> int:\n    requires(n >= 0)\n    return n // 2\n\n\ndef quarter(n: int) -> int:\n    return half(half(n))\n"
        ))
        .expect("compiles");
        assert!(r[0].ok(), "{:?}", r[0]);
        assert_eq!(
            r[1].text(),
            "`quarter` fails for n = -50: AssertionError: `half` needs n >= 0, but was called with n = -50 (line 5)."
        );
    }
}
