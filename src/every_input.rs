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
//!
//! A function that passes and has an `ensures` then has its contract
//! tested: see [`Strength`].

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
const RESULT: &str = "_p2w_result";
const DONE: &str = "_p2w_done";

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
    /// Whether a wrong version gets past the contract: only for a function
    /// that passed, promises something with `ensures`, and returns an `int`
    /// or a `bool`.
    pub strength: Option<Strength>,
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

    /// What the strength check found, one line, if there is anything to say.
    pub fn strength_text(&self) -> Option<String> {
        let f = &self.function;
        Some(match self.strength.as_ref()? {
            Strength::Weak {
                change,
                inputs,
                right,
                wrong,
            } => {
                let args: Vec<&str> = inputs.iter().map(|(_, v)| v.as_str()).collect();
                format!(
                    "`{f}` keeps its promise, but so does a wrong version: with {change}, \
                     {f}({}) gives {wrong} instead of {right}. Can you promise more?",
                    args.join(", ")
                )
            }
            Strength::NoneFound { tried } => format!(
                "`{f}`: {tried} wrong {} tried, and the contract caught {}.",
                plural(*tried as u64, "version", "versions"),
                if *tried == 1 { "it" } else { "every one" }
            ),
        })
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
    let names = contract_names(&program);
    let mut out = Vec::new();
    let mut promised = false;
    for s in &program {
        let StmtKind::Def { name, .. } = &s.kind else {
            continue;
        };
        // The program compiled, so a decorator on a function is `ensures`.
        if name.starts_with(crate::parser::DECORATOR_MARK) {
            promised = true;
            continue;
        }
        out.push(check_function(
            source,
            &program,
            &kept,
            s,
            std::mem::take(&mut promised),
            &names,
        )?);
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

/// What the contracts are called in this file: local names, each with the
/// contract it is, from `from contracts import requires [as r]`, and the
/// module's own from `import contracts [as m]`.
struct ContractNames {
    local: Vec<(String, String)>,
    modules: Vec<String>,
}

fn contract_names(program: &[Stmt]) -> ContractNames {
    let mut names = ContractNames {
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
                    Some(("contracts", item)) => names
                        .local
                        .push((alias.unwrap_or(item).to_string(), item.to_string())),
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
fn leading_requires(body: &[Stmt], names: &ContractNames, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for s in body {
        let StmtKind::Expr(e) = &s.kind else { break };
        let arg = match &e.kind {
            ExprKind::Str(_) if out.is_empty() => continue,
            ExprKind::Call(n, args)
                if names.local.iter().any(|(l, c)| l == n && c == "requires") =>
            {
                args.first()
            }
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

/// One input's answer, for comparing versions of a function.
struct Answer {
    inputs: Vec<(String, String)>,
    result: String,
}

struct Run {
    outcome: Outcome,
    /// Each input's answer, in order, when the plan asks for answers.
    answers: Vec<Answer>,
    steps: u64,
}

/// How to run a function on every small input: worked out once, then run
/// for the function itself and for each wrong version of it.
struct Plan {
    name: String,
    params: Vec<String>,
    kinds: Vec<Param>,
    range: i64,
    conditions: Vec<String>,
    tried: u64,
    /// Keep each answer (the function returns an `int` or a `bool`).
    answers: bool,
}

fn check_function(
    source: &str,
    program: &[Stmt],
    kept: &[String],
    def: &Stmt,
    promised: bool,
    names: &ContractNames,
) -> Result<FunctionReport, CompileError> {
    let StmtKind::Def {
        name,
        params,
        param_types,
        return_type,
        body,
        ..
    } = &def.kind
    else {
        unreachable!("only functions are checked")
    };
    let mut kinds = Vec::new();
    for (p, t) in params.iter().zip(param_types) {
        match param_kind(t) {
            Some(k) => kinds.push(k),
            None => {
                return Ok(FunctionReport {
                    function: name.clone(),
                    covered: String::new(),
                    outcome: Outcome::NotChecked {
                        reason: format!(
                            "because `{p}` isn't marked `int` or `bool` (level 1 tries only those)"
                        ),
                    },
                    strength: None,
                });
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
    let returns = param_kind(return_type).filter(|_| promised);
    let plan = Plan {
        name: name.clone(),
        params: params.clone(),
        kinds,
        range: r,
        conditions: leading_requires(body, names, source),
        tried,
        answers: returns.is_some(),
    };
    let run = plan.run(kept, u64::MAX);
    let strength = match (returns, &run.outcome) {
        (Some(returns), Outcome::Passed { .. }) => strength(
            source,
            program,
            &plan,
            versions(source, def, &plan.kinds, returns, names)?,
            &run.answers,
        ),
        _ => None,
    };
    Ok(FunctionReport {
        function: name.clone(),
        covered,
        outcome: run.outcome,
        strength,
    })
}

impl Plan {
    /// Run the function as `kept` defines it, on every input, for at most
    /// `budget` statements in all.
    fn run(&self, kept: &[String], budget: u64) -> Run {
        let Plan {
            name,
            params,
            kinds,
            range: r,
            conditions,
            tried,
            ..
        } = self;
        let (r, tried) = (*r, *tried);
        // The generated program: the kept setup, then the precondition and
        // the driver loop.
        let mut lines: Vec<String> = kept.to_vec();
        lines.push(String::new());
        if !conditions.is_empty() {
            let sig = params
                .iter()
                .zip(kinds)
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
            // A loop all the same, so every driver has a case variable in
            // scope.
            lines.push(format!("for {CASE}once in range(1):"));
            indent.push_str("    ");
        }
        for (p, k) in params.iter().zip(kinds) {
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
        let call_line = lines.len() + 1;
        if self.answers {
            // The line after the call is where the answer can be read.
            lines.push(format!("{indent}{RESULT} = {name}({args})"));
            lines.push(format!("{indent}{DONE} = 0"));
        } else {
            lines.push(format!("{indent}{name}({args})"));
        }
        let program = lines.join("\n") + "\n";

        let mut answers = Vec::new();
        let mut total = 0u64;
        let mut vm = match Vm::new(&program) {
            Ok(vm) => vm,
            Err(e) => {
                return Run {
                    outcome: Outcome::NotChecked {
                        reason: format!("because its test program didn't build: {e}"),
                    },
                    answers,
                    steps: 0,
                };
            }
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
                // The driver is where its case variables are in scope.
                // (Spliced modules keep their own files' line numbers; the Vm
                // doesn't pause in them, and this test doesn't depend on
                // that.)
                let vars = vm.variables_at(0).unwrap_or_default();
                if vars.iter().any(|(n, _)| n.starts_with(CASE)) {
                    let value = |key: &str| {
                        vars.iter()
                            .find(|(n, _)| n == key)
                            .map(|(_, v)| v.clone())
                            .unwrap_or_else(|| "?".into())
                    };
                    last_top_line = line;
                    inputs = params
                        .iter()
                        .map(|p| (p.clone(), value(&format!("{CASE}{p}"))))
                        .collect();
                    if line == call_line {
                        ran += 1;
                        steps = 0;
                    } else if self.answers && line == call_line + 1 {
                        answers.push(Answer {
                            inputs: inputs.clone(),
                            result: value(RESULT),
                        });
                    }
                }
            }
            vm.step();
            steps += 1;
            total += 1;
            if steps > STEP_BUDGET || total > budget {
                return Run {
                    outcome: Outcome::DidNotFinish { inputs },
                    answers,
                    steps: total,
                };
            }
        }
        let outcome = match vm.status().clone() {
            Status::Error { message, .. } => {
                if last_top_line == call_line {
                    Outcome::Failed { inputs, message }
                } else if last_top_line != 0 && Some(last_top_line) == pre_line {
                    Outcome::RequiresFailed { inputs, message }
                } else {
                    Outcome::NotChecked {
                        reason: format!("because the program's setup stopped: {message}"),
                    }
                }
            }
            _ => Outcome::Passed { ran, tried },
        };
        Run {
            outcome,
            answers,
            steps: total,
        }
    }
}

/// Wrong versions tried per function, and the statements they may run
/// between them, before the strength check stops looking.
pub const MAX_VERSIONS: usize = 40;
pub const STRENGTH_BUDGET: u64 = 5_000_000;

/// How much a function's contract rules out: small wrong versions of its
/// body are run on the same inputs, and one that gives a different answer
/// somewhere without breaking any contract shows what the contract leaves
/// open. Advice, never a failure: a weak contract is still a true one.
#[derive(Debug, Clone, PartialEq)]
pub enum Strength {
    /// A wrong version got past every contract.
    Weak {
        /// The change, in words: "line 6 changed to `return n // 3`".
        change: String,
        /// The smallest input it gets wrong, and both answers there.
        inputs: Vec<(String, String)>,
        right: String,
        wrong: String,
    },
    /// Every wrong version that ran to an answer broke a contract.
    /// This says only that: not that the contract is complete.
    NoneFound { tried: usize },
}

/// One changed copy of the source, line for line with the original.
struct Version {
    source: String,
    change: String,
}

/// Is `s` a contract on its own line (`requires(...)`, `invariant(...)`)?
fn is_contract(s: &Stmt, names: &ContractNames) -> bool {
    let StmtKind::Expr(e) = &s.kind else {
        return false;
    };
    match &e.kind {
        ExprKind::Call(n, _) => names.local.iter().any(|(l, _)| l == n),
        ExprKind::MethodCall(obj, _, _) => {
            matches!(&obj.kind, ExprKind::Name(o) if names.modules.contains(o))
        }
        _ => false,
    }
}

/// The wrong versions of one function, simplest first: the body replaced by
/// one constant or one parameter, every answer off by one, then each number,
/// comparison, `+` and `-` in it changed, one at a time. Contract lines are never changed.
fn versions(
    source: &str,
    def: &Stmt,
    kinds: &[Param],
    returns: Param,
    names: &ContractNames,
) -> Result<Vec<Version>, CompileError> {
    use crate::ast::BinOp;
    use crate::lexer::Tok;
    let StmtKind::Def { params, body, .. } = &def.kind else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();

    // The code starts after the docstring and the leading contracts.
    let is_doc =
        |s: &Stmt| matches!(&s.kind, StmtKind::Expr(e) if matches!(e.kind, ExprKind::Str(_)));
    let Some(first) = body.iter().find(|s| !is_doc(s) && !is_contract(s, names)) else {
        return Ok(out);
    };
    let (start, end) = (first.span.0, def.span.1);
    if start == 0 || end <= start || end > source.len() {
        return Ok(out);
    }
    let old = &source[start..end];
    let constants: &[&str] = match returns {
        Param::Int => &["0", "1"],
        Param::Bool => &["False", "True"],
    };
    let whole = constants.iter().map(|c| c.to_string()).chain(
        params
            .iter()
            .zip(kinds)
            .filter(|(_, k)| **k == returns)
            .map(|(p, _)| p.clone()),
    );
    for value in whole {
        // Blank lines stand in for the lines removed, so the rest of the
        // file keeps its line numbers.
        let blank = "\n".repeat(old.matches('\n').count());
        out.push(Version {
            source: format!(
                "{}return {value}{blank}{}",
                &source[..start],
                &source[end..]
            ),
            change: format!("its code replaced by `return {value}`"),
        });
    }

    let mut contracts = Vec::new();
    let mut answers = Vec::new();
    let mut nested = false;
    crate::roles::for_each_stmt(body, &mut |s| {
        if is_contract(s, names) {
            contracts.push(s.span);
        }
        match &s.kind {
            StmtKind::Return(Some(e)) => answers.push(e.full_span),
            StmtKind::Def { .. } => nested = true,
            _ => {}
        }
    });
    // Every answer one too big, then one too small: what "at least" and "at
    // most" leave open. (A function inside this one has returns of its own.)
    if returns == Param::Int && !nested && !answers.is_empty() {
        for (op, change) in [
            ("+", "1 added to every answer"),
            ("-", "1 taken from every answer"),
        ] {
            let mut changed = source.to_string();
            for (a, b) in answers.iter().rev() {
                changed.replace_range(*a..*b, &format!("({}) {op} 1", &source[*a..*b]));
            }
            out.push(Version {
                source: changed,
                change: change.into(),
            });
        }
    }
    let tokens = crate::lexer::lex(source)?;
    for (i, t) in tokens.iter().enumerate() {
        if t.start < start
            || t.end > end
            || contracts.iter().any(|(a, b)| t.start >= *a && t.end <= *b)
        {
            continue;
        }
        // `-n` is a sign, not a subtraction: only a value before it makes
        // `+` or `-` join two things.
        let after_value = i > 0
            && matches!(
                &tokens[i - 1].tok,
                Tok::Int(_) | Tok::RParen | Tok::RBracket
            )
            || i > 0
                && matches!(&tokens[i - 1].tok, Tok::Name(n)
                    if !matches!(n.as_str(),
                        "return" | "if" | "elif" | "while" | "and" | "or" | "not" | "in"
                            | "else" | "is" | "lambda"));
        let changed: Vec<String> = match &t.tok {
            Tok::Int(n) if *n > 0 => vec![(n - 1).to_string(), (n + 1).to_string()],
            Tok::Int(n) => vec![(n + 1).to_string()],
            Tok::Lt => vec!["<=".into()],
            Tok::Le => vec!["<".into()],
            Tok::Gt => vec![">=".into()],
            Tok::Ge => vec![">".into()],
            Tok::EqEq => vec!["!=".into()],
            Tok::BangEq => vec!["==".into()],
            Tok::Plus if after_value => vec!["-".into()],
            Tok::Minus if after_value => vec!["+".into()],
            Tok::AugAssign(BinOp::IAdd) => vec!["-=".into()],
            Tok::AugAssign(BinOp::ISub) => vec!["+=".into()],
            _ => Vec::new(),
        };
        for new in changed {
            let changed = format!("{}{new}{}", &source[..t.start], &source[t.end..]);
            let line = changed.lines().nth(t.line - 1).unwrap_or("").trim();
            let change = format!("line {} changed to `{line}`", t.line);
            out.push(Version {
                source: changed,
                change,
            });
        }
    }
    Ok(out)
}

/// How far from zero an input is: the smallest wrong one is the easiest to
/// check by hand.
fn size(inputs: &[(String, String)]) -> (i64, usize) {
    let value = |v: &str| match v {
        "True" => 1,
        "False" => 0,
        n => n.parse::<i64>().unwrap_or(i64::MAX / 64),
    };
    (
        inputs.iter().map(|(_, v)| value(v).abs()).sum(),
        inputs.iter().filter(|(_, v)| value(v) < 0).count(),
    )
}

/// Try the wrong versions of a function that passed. `None` when there was
/// nothing to learn: no wrong version ran to a different answer or broke a
/// contract.
fn strength(
    source: &str,
    program: &[Stmt],
    plan: &Plan,
    versions: Vec<Version>,
    answers: &[Answer],
) -> Option<Strength> {
    let mut tried = 0;
    let mut left = STRENGTH_BUDGET;
    debug_assert!(
        versions
            .iter()
            .all(|v| v.source.lines().count() == source.lines().count())
    );
    for v in versions.into_iter().take(MAX_VERSIONS) {
        let run = plan.run(&setup_lines(&v.source, program), left);
        left = left.saturating_sub(run.steps);
        match run.outcome {
            Outcome::Passed { .. } => {
                let wrong = answers
                    .iter()
                    .zip(&run.answers)
                    .filter(|(a, b)| a.result != b.result)
                    .min_by_key(|(a, _)| size(&a.inputs));
                // The same answer everywhere: another way to write the same
                // function, not a wrong one.
                if let Some((a, b)) = wrong {
                    return Some(Strength::Weak {
                        change: v.change,
                        inputs: a.inputs.clone(),
                        right: a.result.clone(),
                        wrong: b.result.clone(),
                    });
                }
            }
            // Only a contract counts as having caught it, not a crash.
            Outcome::Failed { message, .. } if message.starts_with("AssertionError") => tried += 1,
            _ => {}
        }
        if left == 0 {
            break;
        }
    }
    (tried > 0).then_some(Strength::NoneFound { tried })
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

    const E: &str = "from contracts import requires, ensures, invariant\n\n\n";

    #[test]
    fn a_weak_contract_is_shown_a_wrong_version_it_accepts() {
        let r = one(&format!(
            "{E}@ensures(lambda n, result: result >= 0)\ndef half(n: int) -> int:\n    requires(n >= 0)\n    return n // 2\n"
        ));
        assert!(r.ok(), "advice, not a failure");
        assert_eq!(
            r.strength_text().unwrap(),
            "`half` keeps its promise, but so does a wrong version: with its code replaced by \
             `return 0`, half(2) gives 0 instead of 1. Can you promise more?"
        );
    }

    #[test]
    fn a_contract_that_pins_the_answer_catches_every_version() {
        let r = one(&format!(
            "{E}@ensures(lambda n, result: 2 * result <= n and n < 2 * result + 2)\ndef half(n: int) -> int:\n    requires(n >= 0)\n    return n // 2\n"
        ));
        assert!(
            matches!(r.strength, Some(Strength::NoneFound { tried }) if tried >= 4),
            "{:?}",
            r.strength
        );
        assert!(
            r.strength_text()
                .unwrap()
                .ends_with("and the contract caught every one.")
        );
    }

    /// The change is named by the student's own line, and the contract
    /// lines, `invariant` in the loop included, are never the ones changed.
    #[test]
    fn a_changed_line_is_shown_and_contracts_are_never_changed() {
        let src = format!(
            "{E}@ensures(lambda n, result: result >= n and result != 0 and result != 1 or n < 2)\ndef total(n: int) -> int:\n    requires(n >= 0)\n    t = 0\n    i = 0\n    while i < n:\n        invariant(t >= 0)\n        i = i + 1\n        t = t + i\n    return t\n"
        );
        let r = one(&src);
        assert!(r.ok(), "{r:?}");
        assert!(matches!(r.strength, Some(Strength::Weak { .. })), "{r:?}");

        let program = crate::parser::parse(&crate::lexer::lex(&src).unwrap()).unwrap();
        let names = contract_names(&program);
        let def = program
            .iter()
            .find(|s| matches!(&s.kind, StmtKind::Def { name, .. } if name == "total"))
            .unwrap();
        let vs = versions(&src, def, &[Param::Int], Param::Int, &names).unwrap();
        let changes: Vec<&str> = vs.iter().map(|v| v.change.as_str()).collect();
        assert!(
            changes.contains(&"line 9 changed to `while i <= n:`"),
            "{changes:?}"
        );
        assert!(
            changes.contains(&"line 12 changed to `t = t - i`"),
            "{changes:?}"
        );
        for v in &vs {
            assert_eq!(
                v.source.lines().count(),
                src.lines().count(),
                "{}",
                v.change
            );
            for contract in ["@ensures(lambda n, result: result >= n", "requires(n >= 0)"] {
                assert!(v.source.contains(contract), "{}", v.change);
            }
            assert!(
                v.change.starts_with("its code") || v.source.contains("invariant(t >= 0)"),
                "{}",
                v.change
            );
        }
    }

    /// "At least as big as both" also allows one more than the bigger.
    #[test]
    fn an_at_least_promise_lets_an_answer_one_too_big_through() {
        let body =
            "def bigger(a: int, b: int) -> int:\n    if a > b:\n        return a\n    return b\n";
        let r = one(&format!(
            "{E}@ensures(lambda a, b, result: result >= a and result >= b)\n{body}"
        ));
        assert_eq!(
            r.strength_text().unwrap(),
            "`bigger` keeps its promise, but so does a wrong version: with 1 added to every \
             answer, bigger(0, 0) gives 1 instead of 0. Can you promise more?"
        );
        let r = one(&format!(
            "{E}@ensures(lambda a, b, result: result >= a and result >= b and (result == a or result == b))\n{body}"
        ));
        assert!(
            matches!(r.strength, Some(Strength::NoneFound { .. })),
            "{r:?}"
        );
    }

    #[test]
    fn strength_is_only_checked_where_there_is_a_promise_kept() {
        // No `ensures`.
        assert_eq!(
            one("def double(n: int) -> int:\n    return n * 2\n").strength,
            None
        );
        // A broken one: the failure is the news.
        let r = one(&format!(
            "{E}@ensures(lambda n, result: result > n)\ndef same(n: int) -> int:\n    return n\n"
        ));
        assert!(!r.ok());
        assert_eq!(r.strength, None);
    }

    #[test]
    fn a_bool_answer_is_checked_too() {
        let r = one(&format!(
            "{E}@ensures(lambda n, result: result or n != 0)\ndef small(n: int) -> bool:\n    return n < 10 and n > -10\n"
        ));
        assert_eq!(
            r.strength_text().unwrap(),
            "`small` keeps its promise, but so does a wrong version: with its code replaced by \
             `return True`, small(10) gives True instead of False. Can you promise more?"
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
