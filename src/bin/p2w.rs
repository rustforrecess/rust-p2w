//! `p2w` — the headless harness: source in, structured JSON out.
//!
//! This is the machine-facing front door to the compiler. It exists so that
//! something *other than a human at an IDE* can ask the questions the IDE
//! asks: does this compile, what is wrong with it, what is worth teaching
//! about it, and which concepts does it exercise.
//!
//! Two consumers, one shape:
//!
//! * **Curriculum CI** — compile-check every code example in every lesson on
//!   commit. Needs no AI, and is the reason this is worth building on its own:
//!   a broken snippet in a lesson is currently discovered by a child.
//! * **An agent's inner loop** — a copilot writing p2w gets errors, lints and
//!   concept tags back in milliseconds, and iterates against them. See
//!   `PRIOR-ART-AGENTIC.md` for what that pattern is and is not.
//!
//! ## Why the diagnostic shape looks borrowed
//!
//! It is. Fields follow `rustc`'s JSON diagnostics and LSP's `Diagnostic` —
//! `line`, `span`, `message`, `severity`, `code` — because agents and editors
//! already parse those. Inventing a format costs tooling and buys nothing.
//! The parts with no precedent (`concepts`, `scaffold`) ride as extra fields
//! rather than as a new dialect.
//!
//! ## Why the JSON is hand-written
//!
//! `rust-p2w` has exactly one runtime dependency (`ryu`). Adding `serde` for a
//! binary's output would make it two, and permanently. The precedent is
//! `sequent`'s `json.rs`: dependency-free emission with the contract pinned by
//! tests. The mess lives here in the binary, not in the library.

use rust_p2w::codes::{family_code, lint_code};
use std::io::Read;

/// `p2w prove FILE.py`: one line for each promise, and the exit code: 1 if
/// a promise is false or the file doesn't compile, else 0.
fn prove_promises(source: &str, steps: bool, as_lean: bool) -> i32 {
    use rust_p2w::lean::Verdict;
    let (translation, checks) = match rust_p2w::lean::check_promises(source) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("p2w: {e}");
            return 1;
        }
    };
    // `--lean`: the proofs that were accepted, as Lean to put after
    // `p2w lean`'s output, and nothing else.
    if as_lean {
        for proof in checks.iter().filter_map(|c| c.proof.as_ref()) {
            println!("{proof}");
        }
        return i32::from(
            checks
                .iter()
                .any(|c| matches!(c.verdict, Verdict::False(_))),
        );
    }
    if checks.is_empty() && translation.unstated.is_empty() {
        println!("No function here makes a promise (`@ensures(lambda ..., result: ...)`).");
    }
    let mut code = 0;
    for c in &checks {
        let p = &c.promise;
        let every = match p.params.as_slice() {
            [] => String::new(),
            [one] => format!(" for every {one}"),
            [first @ .., last] => format!(" for every {} and {last}", first.join(", ")),
        };
        let meets = match (p.requires.is_empty(), p.params.len()) {
            (true, _) => "",
            (false, 1) => " that meets `requires`",
            (false, _) => " that meet `requires`",
        };
        match &c.verdict {
            Verdict::Proved => println!(
                "`{}`: `{}` holds{every}{meets}. Proved{}.",
                p.function,
                p.python,
                match p.induction.as_ref().map(|ind| ind.loops.len()) {
                    Some(1) => ", by induction on the loop from its invariants",
                    Some(_) => ", by induction on each loop from its invariants",
                    None => "",
                }
            ),
            Verdict::False(values) => {
                code = 1;
                let meets = if p.requires.is_empty() {
                    ""
                } else {
                    ", which meets `requires`"
                };
                println!(
                    "`{}`: `{}` is false when {values}{meets}.",
                    p.function, p.python
                );
            }
            Verdict::Undecided => {
                use rust_p2w::prove::LoopFault;
                let loops = p.induction.as_ref().map_or(&[][..], |ind| &ind.loops);
                // Which loop, when the function has more than one.
                let the_loop = |k: &usize| match (loops.len(), loops.get(*k)) {
                    (2.., Some(l)) => format!("the loop on line {}", l.line),
                    _ => "the loop".to_string(),
                };
                let written = |k: &usize, i: &usize| {
                    loops
                        .get(*k)
                        .and_then(|l| l.invariants.get(*i))
                        .map(|(_, python)| python.as_str())
                        .unwrap_or("?")
                };
                let why = match (&c.fault, &p.induction) {
                    (
                        Some(LoopFault::NotAtStart {
                            in_loop,
                            invariant,
                            values,
                        }),
                        _,
                    ) => format!(
                        "`invariant({})` is already false when {} starts, for {values}",
                        written(in_loop, invariant),
                        the_loop(in_loop)
                    ),
                    (
                        Some(LoopFault::NotKept {
                            in_loop,
                            invariant,
                            values,
                        }),
                        _,
                    ) => format!(
                        "one time round {} can break `invariant({})`: with {values} \
                         every invariant holds, and after that time round this one doesn't. \
                         If the loop never gets to those values, another invariant has to say so",
                        the_loop(in_loop),
                        written(in_loop, invariant)
                    ),
                    (
                        Some(LoopFault::NotHandedOn {
                            from,
                            in_loop,
                            invariant,
                            values,
                        }),
                        _,
                    ) => format!(
                        "`invariant({})` can be false when {} starts: {} can end with \
                         {values}, which meets all of its own invariants. If it never ends \
                         there, an invariant or a `requires` has to say so",
                        written(in_loop, invariant),
                        the_loop(in_loop),
                        the_loop(from)
                    ),
                    (
                        Some(LoopFault::NotAtInner {
                            outer,
                            in_loop,
                            invariant,
                            values,
                        }),
                        _,
                    ) => format!(
                        "`invariant({})` can be false when {} starts: one time round {} \
                         can get there with {values}, which meets all of that loop's own \
                         invariants. If it never gets there with those values, an invariant \
                         of that loop has to say so",
                        written(in_loop, invariant),
                        the_loop(in_loop),
                        the_loop(outer)
                    ),
                    (
                        Some(LoopFault::NotAtBreak {
                            in_loop,
                            invariant,
                            values,
                        }),
                        _,
                    ) => format!(
                        "`break` can leave {} with `invariant({})` false: with {values} \
                         every invariant holds, and at the `break` this one doesn't. The loop \
                         around it counts on the invariants where this loop ends",
                        the_loop(in_loop),
                        written(in_loop, invariant)
                    ),
                    (Some(LoopFault::NotEnough { in_loop, values }), _) => format!(
                        "the invariants hold every time round, but they don't give the \
                         promise when {} ends: {values} meets them all with the loop \
                         finished, and the promise is false there. Another invariant has to \
                         rule those values out",
                        the_loop(in_loop)
                    ),
                    (None | Some(LoopFault::NoLoop { .. }), Some(ind)) if ind.loops.len() > 1 => {
                        "the loops' invariants don't prove it by themselves, \
                         so it needs a stronger invariant or a proof written out"
                            .to_string()
                    }
                    (None | Some(LoopFault::NoLoop { .. }), Some(_)) => {
                        "the loop's invariants don't prove it by themselves, \
                                        so it needs a stronger invariant or a proof written out"
                            .to_string()
                    }
                    (_, None) => "it needs a proof written out".to_string(),
                };
                println!(
                    "`{}`: `{}` is not decided here: {why}. In Lean:\n  {}",
                    p.function, p.python, p.statement
                );
            }
        }
        if steps {
            print!("{}", c.steps);
        }
    }
    for (function, line, reason) in &translation.unstated {
        let why = translation
            .refused
            .iter()
            .find(|(name, ..)| name == function)
            .map_or(reason, |(_, _, why)| why);
        println!("`{function}`: its promise on line {line} can't be checked here yet: {why}");
    }
    code
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, rest) = match args.split_first() {
        Some((c, r)) => (c.as_str(), r),
        None => {
            usage();
            std::process::exit(2);
        }
    };

    match cmd {
        "check" => {
            // `--profile mojo` adds the Mojo-bridge findings to the report;
            // everything else in `rest` is the file argument.
            let mut mojo = false;
            let mut file_args: Vec<String> = Vec::new();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--profile" => match it.next().map(String::as_str) {
                        Some("mojo") => mojo = true,
                        other => {
                            eprintln!(
                                "p2w: unknown profile {:?} — the only profile is `mojo`",
                                other.unwrap_or("")
                            );
                            std::process::exit(2);
                        }
                    },
                    other => file_args.push(other.to_string()),
                }
            }
            let source = match read_source(&file_args) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("p2w: {e}");
                    std::process::exit(2);
                }
            };
            let report = check(&source, mojo);
            println!("{}", report.json);
            // Exit code is the CI contract: 0 clean, 1 has errors. Lints alone
            // do not fail a build — they are teaching, not gates.
            std::process::exit(if report.ok { 0 } else { 1 });
        }
        "lean" => {
            let source = match read_source(rest) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("p2w: {e}");
                    std::process::exit(2);
                }
            };
            match rust_p2w::lean::to_lean(&source) {
                Ok(t) => print!("{}", t.lean),
                Err(e) => {
                    eprintln!("p2w: {e}");
                    std::process::exit(1);
                }
            }
        }
        "prove" => {
            let steps = rest.iter().any(|a| a == "--steps");
            let pictures = rest.iter().any(|a| a == "--pictures");
            let as_lean = rest.iter().any(|a| a == "--lean");
            let files: Vec<String> = rest
                .iter()
                .filter(|a| *a != "--steps" && *a != "--pictures" && *a != "--lean")
                .cloned()
                .collect();
            let source = match read_source(&files) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("p2w: {e}");
                    std::process::exit(2);
                }
            };
            // A Python file: its functions' promises (`@ensures`), each
            // tried by unfolding the function and `omega`.
            if files.first().is_some_and(|f| f.ends_with(".py")) {
                std::process::exit(prove_promises(&source, steps, as_lean));
            }
            let c = rust_p2w::prove::check(&source);
            print!("{}", c.output);
            if steps {
                print!("{}", c.steps);
            }
            if pictures {
                for p in &c.pictures {
                    println!("picture of {}\n{}\n{}", p.theorem, p.describe(), p.grid());
                }
            }
            for w in &c.warnings {
                eprintln!("warning: {w}");
            }
            for e in &c.errors {
                eprintln!("{e}");
            }
            std::process::exit(if c.ok() { 0 } else { 1 });
        }
        "every-input" => {
            let source = match read_source(rest) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("p2w: {e}");
                    std::process::exit(2);
                }
            };
            match rust_p2w::every_input::check(&source) {
                Ok(reports) => {
                    for r in &reports {
                        println!("{}", r.text());
                        if let Some(s) = r.strength_text() {
                            println!("  {s}");
                        }
                    }
                    std::process::exit(if reports.iter().all(|r| r.ok()) { 0 } else { 1 });
                }
                Err(e) => {
                    eprintln!("p2w: {e}");
                    std::process::exit(1);
                }
            }
        }
        "concepts" => {
            let source = match read_source(rest) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("p2w: {e}");
                    std::process::exit(2);
                }
            };
            println!("{}", concepts_json(&source));
        }
        // `run` is one CLI with a conditional subcommand rather than a second
        // binary: executing needs wasmtime, and a default build should not.
        // When it is absent the command still EXISTS and says how to get it —
        // an unknown-command error would look like a typo.
        #[cfg(feature = "run")]
        "run" => {
            let mut fuel = rust_p2w::harness::DEFAULT_FUEL;
            let mut stdin_text = String::new();
            let mut path: Option<String> = None;
            let mut files: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--fuel" => match it.next().and_then(|v| v.parse().ok()) {
                        Some(v) => fuel = v,
                        None => {
                            eprintln!("p2w: --fuel needs a whole number");
                            std::process::exit(2);
                        }
                    },
                    "--stdin" => match it.next() {
                        Some(v) => stdin_text = v.clone(),
                        None => {
                            eprintln!("p2w: --stdin needs a value");
                            std::process::exit(2);
                        }
                    },
                    "--file" => match it.next() {
                        Some(spec) => match spec.split_once('=') {
                            Some((name, disk_path)) => match std::fs::read_to_string(disk_path) {
                                Ok(content) => {
                                    files.insert(name.to_string(), content);
                                }
                                Err(e) => {
                                    eprintln!("p2w: --file {disk_path}: {e}");
                                    std::process::exit(2);
                                }
                            },
                            None => {
                                eprintln!("p2w: --file needs NAME=PATH, got {spec:?}");
                                std::process::exit(2);
                            }
                        },
                        None => {
                            eprintln!("p2w: --file needs a value (NAME=PATH)");
                            std::process::exit(2);
                        }
                    },
                    other => path = Some(other.to_string()),
                }
            }
            let source = match rust_p2w::harness::read_source(path.as_deref()) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("p2w: {e}");
                    std::process::exit(2);
                }
            };
            let r = rust_p2w::harness::run_with_files(&source, fuel, &stdin_text, &files);
            println!("{}", r.json);
            std::process::exit(r.exit);
        }
        #[cfg(not(feature = "run"))]
        "run" => {
            eprintln!(
                "p2w: `run` executes a program, which needs wasmtime, so it is not in this \
                 build.\n     Rebuild with:  cargo build --features run"
            );
            std::process::exit(2);
        }
        "-h" | "--help" | "help" => usage(),
        other => {
            eprintln!("p2w: unknown command `{other}`");
            usage();
            std::process::exit(2);
        }
    }
}

fn usage() {
    eprintln!(
        "\
p2w — headless compiler harness

USAGE:
    p2w check [FILE]        compile-check; JSON to stdout
                            exit 0 = compiles, 1 = errors, 2 = bad invocation
                            --profile mojo  adds the Mojo-bridge findings
    p2w concepts [FILE]     concept evidence only, as JSON
    p2w every-input [FILE]  run each int/bool function on every small input
                            (docs/CONTRACTS.md, level 1); one line each,
                            exit 1 if any breaks a contract, errors or hangs;
                            with `ensures`, also says whether a wrong version
                            gets past the contract (advice, never exit 1)
    p2w lean [FILE]         its int functions as Lean 4 definitions
                            (docs/VERIFY.md); the rest listed with reasons
    p2w prove [FILE]        check a reduced-Lean file's theorems; prints what
                            Lean would (trace_state, #eval), errors to stderr
                            FILE.py: each function's promise (`@ensures`),
                            proved for every input (a loop's by induction,
                            from its `invariant` lines), or false with the
                            values, or left for a written proof; exit 1 if
                            one is false
                            --lean  only the accepted proofs, as Lean
                            --steps  the goals after every tactic, and why
                            omega holds or a counterexample
                            --pictures  each theorem's A and B as squares
    p2w run [FILE]          execute it under a fuel budget; JSON to stdout
                            --fuel N, --stdin TEXT  (needs --features run)
                            --file NAME=PATH  stage a real file for open()
                            (repeatable; the program sees NAME, not PATH)

With no FILE, reads stdin. Lints never affect the exit code."
    );
}

fn read_source(rest: &[String]) -> Result<String, String> {
    match rest.first() {
        Some(path) if path != "-" => {
            std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
        }
        _ => {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| format!("stdin: {e}"))?;
            Ok(s)
        }
    }
}

struct Report {
    ok: bool,
    json: String,
}

/// The whole check: does it compile, what is wrong, what is worth teaching,
/// what concepts does it touch. `mojo` adds the Mojo-bridge profile section.
fn check(source: &str, mojo: bool) -> Report {
    let compile = rust_p2w::try_compile(source);
    let ok = compile.is_ok();

    let mut out = String::from("{\n  \"ok\": ");
    out.push_str(if ok { "true" } else { "false" });

    // ---- errors ---------------------------------------------------------
    // Built as items then joined, so an empty result is `[]` and not `[\n  ]`
    // — consumers diffing JSON deserve a stable empty form.
    let mut items: Vec<String> = Vec::new();
    if let Err(e) = &compile {
        let mut it = String::from("{");
        push_field(&mut it, "severity", &json_str("error"), true);
        push_field(&mut it, "source", &json_str("p2w"), false);
        // The specific key when the diagnostic has one (promoted type
        // rules), else the family code — and the ladder that goes with it.
        let code = e.code.unwrap_or(family_code(e.kind));
        push_field(&mut it, "code", &json_str(code), false);
        push_number(&mut it, code);
        match e.code.and_then(rust_p2w::error_scaffold) {
            Some(s) => {
                let ladder = format!(
                    "{{\"question\": {}, \"hint\": {}, \"fix\": {}}}",
                    json_str(s.question),
                    json_str(s.hint),
                    json_str(s.fix)
                );
                push_field(&mut it, "scaffold", &ladder, false);
            }
            None => push_field(&mut it, "scaffold", "null", false),
        }
        push_field(&mut it, "headline", &json_str(e.kind.headline()), false);
        push_field(&mut it, "message", &json_str(&e.message), false);
        match e.line {
            Some(l) => push_field(&mut it, "line", &l.to_string(), false),
            None => push_field(&mut it, "line", "null", false),
        }
        match e.span {
            Some((a, b)) => push_field(&mut it, "span", &format!("[{a}, {b}]"), false),
            None => push_field(&mut it, "span", "null", false),
        }
        it.push_str("\n    }");
        items.push(it);
    }
    out.push_str(",\n  \"errors\": ");
    out.push_str(&join_array(&items));

    // ---- lints ----------------------------------------------------------
    // Teaching output, not gates. Each carries its fading hint ladder when the
    // lint has a concept behind it, so a consumer can offer help without
    // knowing anything about our pedagogy.
    let mut items: Vec<String> = Vec::new();
    for l in rust_p2w::lints(source) {
        let mut it = String::from("{");
        push_field(&mut it, "severity", &json_str("warning"), true);
        push_field(&mut it, "source", &json_str("p2w"), false);
        let code = lint_code(l.kind);
        push_field(&mut it, "code", &json_str(&code), false);
        push_number(&mut it, &code);
        push_field(&mut it, "message", &json_str(&l.message), false);
        push_field(&mut it, "line", &l.line.to_string(), false);
        let (a, b) = l.span;
        push_field(&mut it, "span", &format!("[{a}, {b}]"), false);
        match rust_p2w::scaffold(l.kind) {
            Some(s) => {
                let ladder = format!(
                    "{{\"question\": {}, \"hint\": {}, \"fix\": {}}}",
                    json_str(s.question),
                    json_str(s.hint),
                    json_str(s.fix)
                );
                push_field(&mut it, "scaffold", &ladder, false);
            }
            None => push_field(&mut it, "scaffold", "null", false),
        }
        it.push_str("\n    }");
        items.push(it);
    }
    out.push_str(",\n  \"lints\": ");
    out.push_str(&join_array(&items));

    // ---- type advisories (phase A of docs/TYPE_CHECKER_DESIGN.md) -------
    // Flow-sensitive inference findings with provenance-ledger messages.
    // Advisory: they never gate, and an empty array is the normal case.
    let mut items: Vec<String> = Vec::new();
    // Promoted (gated) codes are compile errors above, not advice here.
    for f in rust_p2w::type_findings(source)
        .into_iter()
        .filter(|f| !rust_p2w::is_gated(f.code))
    {
        let mut it = String::from("{");
        push_field(&mut it, "severity", &json_str("advice"), true);
        push_field(&mut it, "source", &json_str("p2w"), false);
        push_field(&mut it, "code", &json_str(f.code), false);
        push_number(&mut it, f.code);
        push_field(&mut it, "message", &json_str(&f.message), false);
        push_field(&mut it, "line", &f.line.to_string(), false);
        let (a, b) = f.span;
        push_field(&mut it, "span", &format!("[{a}, {b}]"), false);
        it.push_str(
            "
    }",
        );
        items.push(it);
    }
    out.push_str(
        ",
  \"types\": ",
    );
    out.push_str(&join_array(&items));

    // ---- capabilities ---------------------------------------------------
    // What the program can actually TOUCH, read out of the module's import
    // list. The subset grants no ambient authority — no filesystem, clock,
    // network or randomness — so this list is the complete statement of a
    // program's reach, and CI or a teacher can check it without reading WAT.
    //
    // Empty when compilation failed: a program that does not build has no
    // manifest, and guessing one would be worse than saying nothing.
    let caps: Vec<String> = match &compile {
        Ok(wat) => rust_p2w::capabilities(wat)
            .iter()
            .map(|c| json_str(c))
            .collect(),
        Err(_) => Vec::new(),
    };
    out.push_str(",\n  \"capabilities\": ");
    out.push_str(&join_array(&caps));

    // ---- concepts -------------------------------------------------------
    // The field with no precedent elsewhere: what this program is *reaching
    // for*, not just whether it is well-formed.
    out.push_str(",\n  \"concepts\": ");
    out.push_str(&concept_array(source));

    // ---- Mojo-bridge profile (opt-in) ------------------------------------
    // Findings for constructs outside the Python∩Mojo intersection. `ready`
    // means: still valid Python (always true of p2w), and believed valid
    // Mojo 1.0 as well, given tools/mojo/p2w_prelude.mojo. docs/MOJO_BRIDGE.md
    // records what "believed" rests on and how it gets verified.
    if mojo {
        let findings = rust_p2w::mojo_profile(source);
        let mut items: Vec<String> = Vec::new();
        for (line, (a, b), message) in &findings {
            let mut it = String::from("{");
            push_field(&mut it, "message", &json_str(message), true);
            push_field(&mut it, "line", &line.to_string(), false);
            push_field(&mut it, "span", &format!("[{a}, {b}]"), false);
            it.push_str("\n    }");
            items.push(it);
        }
        out.push_str(",\n  \"mojo_profile\": {\n    \"ready\": ");
        out.push_str(if ok && findings.is_empty() {
            "true"
        } else {
            "false"
        });
        out.push_str(",\n    \"findings\": ");
        out.push_str(&join_array(&items).replace('\n', "\n  "));
        out.push_str("\n  }");
    }

    out.push_str("\n}");
    Report { ok, json: out }
}

fn concepts_json(source: &str) -> String {
    format!("{{\n  \"concepts\": {}\n}}", concept_array(source))
}

fn concept_array(source: &str) -> String {
    let cs = rust_p2w::concept_evidence(source);
    if cs.is_empty() {
        return "[]".to_string();
    }
    let mut s = String::from("[");
    for (i, c) in cs.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "\n    {{\"name\": {}, \"count\": {}}}",
            json_str(c.name),
            c.count
        ));
    }
    s.push_str("\n  ]");
    s
}

/// Stable machine codes. Deliberately not the human headline — consumers
/// match on these, humans read `message`.
/// A diagnostic's stable number from the registry (`rust_p2w::codes`), or
/// `null` for a code that isn't registered (the registry tests make that a
/// bug, not a normal case).
fn push_number(it: &mut String, code: &str) {
    match rust_p2w::codes::number(code) {
        Some(n) => push_field(it, "number", &n.to_string(), false),
        None => push_field(it, "number", "null", false),
    }
}

/// `[]` when empty, otherwise one item per line. A stable empty form matters:
/// consumers diff this output, and `[\n  ]` versus `[]` is a spurious change.
fn join_array(items: &[String]) -> String {
    if items.is_empty() {
        return "[]".to_string();
    }
    let mut s = String::from("[\n    ");
    s.push_str(&items.join(",\n    "));
    s.push_str("\n  ]");
    s
}

fn push_field(out: &mut String, key: &str, value: &str, first: bool) {
    if !first {
        out.push(',');
    }
    out.push_str("\n      \"");
    out.push_str(key);
    out.push_str("\": ");
    out.push_str(value);
}

/// Minimal RFC 8259 string escaping — the only part of JSON that is easy to
/// get subtly wrong, so it is the part with tests.
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_survives_hostile_strings() {
        assert_eq!(json_str(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(json_str("a\\b"), r#""a\\b""#);
        assert_eq!(json_str("line\nbreak"), r#""line\nbreak""#);
        assert_eq!(json_str("tab\there"), r#""tab\there""#);
        // Control characters are ESCAPED, not dropped.
        assert_eq!(json_str("\u{7}"), r#""\u0007""#);
    }

    #[test]
    fn clean_program_reports_ok_and_no_errors() {
        let r = check("print('hello')\n", false);
        assert!(r.ok, "should compile: {}", r.json);
        assert!(r.json.contains("\"ok\": true"));
        assert!(r.json.contains("\"errors\": []"));
    }

    #[test]
    fn broken_program_reports_an_error_with_a_code() {
        let r = check("for i in range(3)\n    print(i)\n", false);
        assert!(!r.ok, "should not compile: {}", r.json);
        assert!(r.json.contains("\"ok\": false"));
        assert!(r.json.contains("\"severity\": \"error\""));
        assert!(r.json.contains("\"code\": \"syntax\""));
    }

    #[test]
    fn the_mojo_profile_is_opt_in_and_judges_the_intersection() {
        // Without the flag: no section at all (the report shape is stable).
        let r = check("print('hello')\n", false);
        assert!(!r.json.contains("mojo_profile"), "{}", r.json);

        // A typed procedural program IS the intersection: ready.
        let r = check(
            "def double(n: int) -> int:\n    return n * 2\nprint(double(21))\n",
            true,
        );
        assert!(r.json.contains("\"ready\": true"), "{}", r.json);

        // Each construct outside the intersection is a finding, not an error:
        // the program stays valid p2w/Python either way.
        for (src, expect) in [
            (
                "class Dog:\n    def __init__(self):\n        self.n = 1\nd = Dog()\n",
                "classes",
            ),
            ("name = 'Ada'\nprint(f'hi {name}')\n", "f-strings"),
            ("xs = [1, 'two']\nprint(xs)\n", "ONE"),
            ("import random\nprint(random.randint(1, 6))\n", "random"),
            ("x = 5\nx = 'now text'\nprint(x)\n", "type"),
            ("print(len('abc'))\n", "len()"),
        ] {
            let r = check(src, true);
            assert!(r.ok, "still compiles as p2w: {src}");
            assert!(r.json.contains("\"ready\": false"), "{src}: {}", r.json);
            assert!(
                r.json.contains(expect),
                "{src} should mention {expect}: {}",
                r.json
            );
        }
    }

    #[test]
    fn string_length_lesson_is_an_opt_in_tier_not_a_default_lint() {
        // The default path shows a young student ONE view — "len counts
        // characters" — by saying NOTHING: no lesson lint, ASCII or not.
        let r = check("print(len('café'))\n", false);
        assert!(r.ok, "{}", r.json);
        assert!(
            !r.json.contains("string_length_meaning"),
            "the lesson must not reach the default tier: {}",
            r.json
        );
        // The advanced tier asks for it and gets the ladder.
        let lessons = rust_p2w::string_length_lessons("print(len('café'))\n");
        assert_eq!(lessons.len(), 1);
        let s = rust_p2w::scaffold(lessons[0].kind).expect("ladder");
        assert!(s.hint.contains("CODE POINTS"));
        assert!(s.fix.contains("for c in s"));
        // And it stays quiet where the split isn't real, even when asked.
        assert!(rust_p2w::string_length_lessons("print(len('Ada'))\n").is_empty());
    }

    #[test]
    fn type_advisories_ride_the_report_and_never_gate() {
        // A promoted rule (phase C): the classic is a compile ERROR now,
        // carrying its stable code and its fading ladder, and it names the
        // CAUSE line.
        let r = check(
            "age = '12'
next_year = age + 1
print(next_year)
",
            false,
        );
        assert!(!r.ok, "promoted rules gate: {}", r.json);
        assert!(
            r.json.contains("\"code\": \"type.str-plus-number\""),
            "{}",
            r.json
        );
        assert!(
            r.json.contains("\"question\""),
            "ladder expected: {}",
            r.json
        );
        assert!(r.json.contains("Line 1"), "cause cited: {}", r.json);
        // Every confident shape is promoted now, so a gated program's
        // advisory section is EMPTY — promoted codes never appear under
        // "types" (they are the error above, not advice below).
        let r = check("n = 5\nw = 'b'\nprint(n < w)\n", false);
        assert!(!r.ok, "{}", r.json);
        assert!(
            r.json
                .contains("\"code\": \"type.comparing-text-with-number\""),
            "{}",
            r.json
        );
        assert!(r.json.contains("\"types\": []"), "{}", r.json);
        // Clean code: the section is present and empty.
        let r = check(
            "x = 5
print(x + 3)
",
            false,
        );
        assert!(r.json.contains("\"types\": []"), "{}", r.json);
    }

    #[test]
    fn concepts_are_reported_for_a_loop() {
        let r = check("for i in range(3):\n    print(i)\n", false);
        assert!(r.json.contains("\"concepts\""), "{}", r.json);
        assert!(
            r.json.contains("\"loop\""),
            "loop concept expected: {}",
            r.json
        );
    }

    #[test]
    fn lint_codes_are_snake_case_from_the_kind() {
        assert_eq!(
            lint_code(rust_p2w::LintKind::MutableDefault),
            "mutable_default"
        );
        assert_eq!(lint_code(rust_p2w::LintKind::Typo), "typo");
        assert_eq!(lint_code(rust_p2w::LintKind::UnusedLocal), "unused_local");
    }

    #[test]
    fn a_kind_missing_its_siblings_method_is_named_before_it_runs() {
        // Compiles fine and fails at run time on the Buzzer; the report
        // says so up front, at the class, with the recipe's ladder attached.
        let r = check(
            "class Part:\n    pass\n\nclass Motor(Part):\n    def stop(self):\n        return 3\n\n\
             class Servo(Part):\n    def stop(self):\n        return 4\n\n\
             class Buzzer(Part):\n    pass\n",
            false,
        );
        assert!(r.json.contains("\"ok\": true"), "{}", r.json);
        assert!(r.json.contains("\"variant_missing_method\""), "{}", r.json);
        assert!(r.json.contains("Part also has Buzzer"), "{}", r.json);
        assert!(r.json.contains("\"line\": 12"), "{}", r.json);
        assert!(r.json.contains("which of the"), "{}", r.json);
    }

    #[test]
    fn the_report_states_what_the_program_can_reach() {
        let r = check("print(1)\n", false);
        assert!(r.json.contains("\"capabilities\""), "{}", r.json);
        assert!(r.json.contains("\"write_char\""), "{}", r.json);
        // A program that only prints must not claim the input capability.
        assert!(!r.json.contains("\"read_char\""), "{}", r.json);
    }

    #[test]
    fn a_broken_program_claims_no_capabilities() {
        // No module, no manifest. Guessing would be worse than silence.
        let r = check("for i in range(3)\n    print(i)\n", false);
        assert!(!r.ok);
        assert!(r.json.contains("\"capabilities\": []"), "{}", r.json);
    }

    #[test]
    fn a_lint_carries_its_fix_ladder() {
        // Mutable default is the canonical scaffolded lint.
        let r = check(
            "def f(x, acc=[]):\n    acc.append(x)\n    return acc\n",
            false,
        );
        if r.json.contains("mutable_default") {
            assert!(
                r.json.contains("\"scaffold\"") && r.json.contains("\"question\""),
                "scaffolded lint should carry its ladder: {}",
                r.json
            );
        }
    }
}
