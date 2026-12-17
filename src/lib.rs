//! rust-p2w — the language substrate for the AcornSTEM K-12 IDE: a Python-subset
//! compiler, **plus the analyses built on the same AST**.
//!
//! Pipeline: source -> `lexer` -> tokens -> `parser` -> spanned AST ->
//! `codegen` -> WAT (via the emit module's module/function builders). A second
//! backend (`llvm`) takes the same AST to native code for the microcontroller
//! target, and `component` takes it to a Component-Model component.
//!
//! ## The name understates what is here, deliberately
//!
//! About a third of this crate compiles nothing. `debug` is an interpreter and
//! stepper — a second implementation of the language, for the debugger. `lint`
//! carries the teaching lints and their fix ladders, `roles` classifies
//! variable roles for assessment, `blockly` round-trips blocks and code, and
//! `evidence` extracts concepts.
//!
//! **The organising principle is not "Python to WASM" — it is "shares the
//! AST".** Every one of those breaks when the AST changes, so keeping them
//! together beats five crates version-locked to one definition that moves
//! weekly. The parts with the weakest claim to being here are the ones that
//! need no AST at all: `harness` (feature-gated, so not always present) and
//! [`capabilities`], which read the emitted artifact rather than the source.
//!
//! Derived from MIT-licensed p2w (semantics / WAT conventions) and informed by
//! the design of ruff_python_parser (front-end architecture). See the NOTICE
//! file for full attribution.

pub mod activity;
mod ast;
mod attrs;
mod blockly;
mod builtins;
mod check;
mod codegen;
pub mod codes;
mod component;
mod contracts;
mod crmath;
mod debug;
mod decimal;
mod emit;
mod enums;
mod error;
pub mod every_input;
mod evidence;
mod floatfmt;
mod fnval;
mod hoist;
mod hostmod;
mod lexer;
mod lint;
mod llvm;
mod math_wat;
mod modules;
mod parser;
mod repr;
mod reuse;
mod roles;
pub mod sim;
mod tries;
mod unset;
mod unwind;

pub use ast::{BinOp, Expr, ExprKind, Span, Stmt, StmtKind, UnOp};
pub use blockly::{BlocksOutcome, to_blockly_json, to_blocks};
pub use builtins::{BUILTINS, Builtin, SIMULATED_TEMPERATURE_C, builtins_json};
pub use check::{GATED, TypeFinding, is_gated};
pub use component::{ComponentExtract, WitExport, WitWiring, to_component};
pub use debug::{FieldValue, ObjectFields, Status, Stepper, Value, Vm};
pub use error::{CompileError, ErrorKind, Fact};
pub use evidence::{Concept, concept_evidence, concept_vocab};
pub use floatfmt::{py_float_repr, py_format_float, py_parse_float, py_round_float};
pub use hostmod::{HOST_MODULES, HostConst, HostFn, HostModule, HostTy, c_stand_ins};
pub use kid_messages::explain_runtime_error;
pub use lexer::Comment;
pub use lint::error_scaffold;
pub use math_wat::{MATH_DATA, MATH_FUNCS, MATH_GLOBALS, MATH_MEMORY};
pub use roles::{
    Role, VarRole, classify_sort, classify_sort_by_passes, confirm_container_shrinks,
    confirm_organizer_multiset, confirm_sorts, confirm_walker_is_data_driven, roles_of,
    variable_roles, variable_roles_verified,
};

/// Recover the `#` comments a student wrote, in source order. Comments never
/// reach the AST, so this is the way for the IDE / analysis layer to surface
/// or store what the student wrote alongside their code. Returns an empty list
/// if the source can't even be tokenized.
pub fn comments(source: &str) -> Vec<Comment> {
    lexer::lex_with_comments(source)
        .map(|(_tokens, comments)| comments)
        .unwrap_or_default()
}

/// Compile Python (the supported subset) to WebAssembly text (WAT).
///
/// Returns a friendly, line-numbered error string on failure — suitable to
/// show a K-12 student directly.
pub fn compile_to_wat(source: &str) -> Result<String, String> {
    try_compile(source).map_err(|e| e.to_string())
}

/// Like [`compile_to_wat`], but returns the structured error (line +
/// message) so callers can highlight the offending line (e.g. the IDE).
pub fn try_compile(source: &str) -> Result<String, CompileError> {
    let tokens = lexer::lex(source)?;
    let stmts = parser::parse(&tokens)?;
    let mut stmts = hoist::hoist_nested_functions(stmts, source)?;
    // First-class functions (monomorphic case): resolves and desugars away
    // before either backend sees the AST, so neither needs to know it exists.
    fnval::resolve(&mut stmts)?;
    // The type checker's promoted rules refuse here, in the shared front-end,
    // before either backend — the same words on every surface.
    check::gate(&stmts)?;
    let mut first = None;
    roles::for_each_stmt(&stmts, &mut |s| {
        if !s.try_blocks().is_empty() && first.is_none() {
            first = Some(s.line);
        }
    });
    if let Some(line) = first {
        return Err(CompileError::at(
            line,
            "`try` only works on a board so far, not in the browser",
        )
        .with_kind(ErrorKind::NotSupported));
    }
    codegen::generate(&stmts)
}

#[cfg(feature = "run")]
pub mod harness;
/// The wasm:js-string polyfill the harness links — shared by path-include
/// with the test hosts so the reference host cannot drift from the rig.
#[cfg(feature = "run")]
mod js_string_host;
/// Executing a program under a fuel budget — `p2w run`. Behind the `run`
/// feature so a default build keeps one runtime dependency.
/// The message table: every runtime diagnostic, keyed, in one place. All
/// three surfaces (codegen, the native runtime, the Stepper) read text from
/// here so it cannot drift between them.
mod kid_messages;
pub mod lean;
pub mod messages;
pub mod prove;

/// Minimal RFC 8259 string escaping, for the harness's hand-written JSON.
///
/// Public because both the `check` and `run` paths emit JSON and one escaping
/// routine is better than two that can disagree. Hand-written rather than
/// pulling in serde: this crate has one runtime dependency and adding a second
/// for a binary's output would make it permanent.
pub fn json_escape(s: &str) -> String {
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

/// The host functions a compiled module imports — its **capability manifest**.
///
/// Read out of the EMITTED MODULE, deliberately, rather than from codegen's
/// internal `uses_*` flags. The imports are the ground truth about what a
/// program can reach; a flag is only a claim about it, and the two could drift.
/// Reading the artifact means this cannot report a capability the module does
/// not have, or miss one it does.
///
/// This is the whole security story in one list. The subset has **no ambient
/// authority** — no filesystem, no clock, no network, no randomness — so
/// everything a program can touch has to arrive through a host import and
/// therefore appears here. That is what makes "this program reaches nothing
/// outside the whitelist" a question a verifier can answer mechanically
/// instead of a claim someone has to trust.
///
/// It stays true only while names cannot be resolved dynamically (no `eval`,
/// no computed `getattr`) — see `SUBSET_POLICY.md`. With those, the call graph
/// stops being decidable and the import list stops being the whole statement.
///
/// Sorted and deduplicated, so callers can diff two programs' reach.
pub fn capabilities(wat: &str) -> Vec<String> {
    let mut out: Vec<String> = wat
        .lines()
        .filter_map(|l| {
            // (import "env" "NAME" (func ...))  — take NAME, the second string.
            let rest = l.trim().strip_prefix("(import \"env\" \"")?;
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Compile Python to textual LLVM IR — Phase 0 of the native Pico 2 W backend
/// (the integer subset; see `PICO_BACKEND.md`). Text only: turning this into an
/// RP2350 binary is a later, toolchain-gated phase.
pub fn compile_to_llvm_ir(source: &str) -> Result<String, String> {
    llvm_ir(source, llvm::Unwind::Tries)
}

/// The same, with every function able to pass an error on (`unwind.rs`), as
/// those a `try` can reach will be. For tests: with nothing catching, a
/// program must behave just as it does without. `inject` also lets the test
/// host make any call fail.
#[doc(hidden)]
pub fn compile_to_llvm_ir_unwinding(source: &str, inject: bool) -> Result<String, String> {
    use llvm::Unwind::{Inject, On};
    llvm_ir(source, if inject { Inject } else { On })
}

fn llvm_ir(source: &str, unwind: llvm::Unwind) -> Result<String, String> {
    let tokens = lexer::lex(source).map_err(|e| e.to_string())?;
    let stmts = parser::parse(&tokens).map_err(|e| e.to_string())?;
    let mut stmts = hoist::hoist_nested_functions(stmts, source).map_err(|e| e.to_string())?;
    fnval::resolve(&mut stmts).map_err(|e| e.to_string())?;
    check::gate(&stmts).map_err(|e| e.to_string())?;
    // Run the WASM generator as a CHECKER first, discarding its output. The
    // compile-time type checks (literal string arithmetic, annotation misuse,
    // arity…) live inside it, and running the SAME code is the only way the
    // two targets reject the same programs with the same words — every
    // GC-compile-error-vs-native-trap divergence row came from skipping this.
    // Interim by design: the standalone front-end type checker will extract
    // those checks, and this call disappears with them. The cost is one extra
    // compile of a kid-sized program on the offline path.
    codegen::generate(&stmts).map_err(|e| e.to_string())?;
    llvm::emit_llvm_ir(&stmts, unwind)
}

/// Whether `source` could create a reference cycle — and so leak under plain
/// reference counting. A `false` result is a guarantee that the program is
/// cycle-free (RC frees everything); unparseable source is conservatively `true`.
/// This is the seam for a `--no-mutation` fast path and for surfacing a
/// "leak-free" signal in the editor. See `MEMORY_MANAGEMENT.md`.
pub fn may_form_cycle(source: &str) -> bool {
    match lexer::lex(source).and_then(|t| parser::parse(&t)) {
        Ok(stmts) => lint::may_form_cycle(&stmts),
        Err(_) => true,
    }
}

/// Names bound to a set somewhere in `source` — the seam the IDE uses to decide
/// when `&`/`|`/`-`/`^` should *display* as set-theory glyphs (∩ ∪ ∖ ∆), since
/// those are also int/bitwise operators (see `acornstem-ide/SET_NOTATION_SPEC.md`,
/// Part 2). Uses error-recovering parse so a half-typed program still classifies;
/// returns empty when nothing lexes.
pub fn set_typed_names(source: &str) -> Vec<String> {
    match lexer::lex(source) {
        Ok(toks) => {
            let (stmts, _) = parser::parse_recovering(&toks);
            lint::set_typed_names(&stmts)
        }
        Err(_) => Vec::new(),
    }
}

/// Byte spans `[start, end)` of the `& | - ^` operators that are *set* operations
/// (both operands are sets), so the IDE can render exactly those as set-theory
/// glyphs (∩ ∪ ∖ ∆) while leaving int bitwise / subtraction as ASCII. Unlike a
/// token heuristic this is precedence- and parenthesis-correct (`(A | B) & C`,
/// `set(...)` results, nested set ops). Offsets index into `source`. See
/// `acornstem-ide/SET_NOTATION_SPEC.md` (Part 2). Empty when `source` doesn't lex.
pub fn set_operator_spans(source: &str) -> Vec<(usize, usize)> {
    match lexer::lex(source) {
        Ok(toks) => {
            let (stmts, _) = parser::parse_recovering(&toks);
            lint::set_operator_spans(&stmts)
        }
        Err(_) => Vec::new(),
    }
}

/// Byte spans `[start, end)` of the `and` / `or` operators that are logical
/// (both sides are conditions), for the IDE's notation views (∧ ∨, AND OR).
/// `x or default`, which returns a value, is not included; neither is the
/// `and` a comparison chain such as `0 < a < b` means but doesn't write.
/// Empty when `source` doesn't lex.
pub fn logic_operator_spans(source: &str) -> Vec<(usize, usize)> {
    match lexer::lex(source) {
        Ok(toks) => {
            let (stmts, _) = parser::parse_recovering(&toks);
            // An operator's span is its first character; widen it to the
            // whole word, and drop what isn't written `and`/`or`.
            lint::logic_operator_spans(&stmts)
                .into_iter()
                .filter_map(|(s, _)| {
                    let rest = source.get(s..)?;
                    ["and", "or"].iter().find_map(|w| {
                        let after = rest.get(w.len()..)?;
                        let ends = !after.starts_with(|c: char| c.is_alphanumeric() || c == '_');
                        (rest.starts_with(w) && ends).then_some((s, s + w.len()))
                    })
                })
                .collect()
        }
        Err(_) => Vec::new(),
    }
}

pub use lint::{LintKind, Scaffold, scaffold};

/// The zero-argument top-level functions, sorted by name — their index is the
/// stable `__dispatch` id the WASM-GC backend assigns to each (see codegen's
/// `handler_defs`). A browser host driving a CONVERTED component's events
/// (LESSON_PLAYER.md step 5e-c / browser host-side wiring) reads `wiring.json`
/// for `(selector, event, handler)`, resolves the handler name to its index
/// here, and calls the module's `__dispatch(index)` when the event fires.
/// Empty when `source` doesn't parse.
pub fn event_handler_names(source: &str) -> Vec<String> {
    let Ok(toks) = lexer::lex(source) else {
        return Vec::new();
    };
    let (stmts, _) = parser::parse_recovering(&toks);
    let mut hs: Vec<String> = stmts
        .iter()
        .filter_map(|s| match &s.kind {
            ast::StmtKind::Def { name, params, .. } if params.is_empty() => Some(name.clone()),
            _ => None,
        })
        .collect();
    hs.sort();
    hs
}

/// A single gentle lint, tagged with which diagnostic produced it so the IDE can
/// attach the right fix scaffold ([`scaffold`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Lint {
    pub line: usize,
    /// Byte range `[start, end)` of the offending node, so the editor can
    /// underline it precisely. `(0, 0)` when the lint isn't localized to a
    /// single span (the IDE then falls back to a whole-line marker).
    pub span: (usize, usize),
    pub message: String,
    pub kind: LintKind,
}

/// Run every gentle warning-style lint over `source` and return them tagged by
/// kind, line-sorted — one call for the IDE's Suggestions panel. (The call-name
/// typo lint is a `CompileError` surfaced through the blocks/error path, not
/// here.) Each is a pure over-approximating analysis; see the `lint` module.
/// Error-recovering parse; empty when nothing lexes.
pub fn lints(source: &str) -> Vec<Lint> {
    let Ok(toks) = lexer::lex(source) else {
        return Vec::new();
    };
    let (stmts, _) = parser::parse_recovering(&toks);
    lints_parsed(&stmts)
}

/// The type checker, phase A (docs/TYPE_CHECKER_DESIGN.md): ADVISORY
/// findings from flow-sensitive inference with a provenance ledger —
/// "`age` is text because line 1 assigned it". Zero behavior change:
/// compilation is untouched, `Dyn` is silent, and every `tests/oracle/ok/`
/// program produces nothing (the executable false-positive gate).
pub fn type_findings(source: &str) -> Vec<TypeFinding> {
    let Ok(toks) = lexer::lex(source) else {
        return Vec::new();
    };
    let (stmts, _) = parser::parse_recovering(&toks);
    let Ok(stmts) = hoist::hoist_nested_functions(stmts, source) else {
        return Vec::new();
    };
    check::type_findings(&stmts)
}

/// The three-lengths lesson, as an OPT-IN tier — not part of [`lints`].
/// The default story a young student lives with is ONE view, and it is
/// true: "len counts characters" (`len('café')` is 4, `len('🦀')` is 1).
/// This lesson — that "length" splits into characters/code points/bytes,
/// and that languages disagree — is for the advanced tier (the Mojo bridge,
/// a Unicode lesson), where the ambiguity is the subject rather than noise.
/// Fires only where the split is real: len() of visibly non-ASCII text.
/// Pair each finding with `scaffold(LintKind::StringLengthMeaning)`.
pub fn string_length_lessons(source: &str) -> Vec<Lint> {
    let Ok(toks) = lexer::lex(source) else {
        return Vec::new();
    };
    let (stmts, _) = parser::parse_recovering(&toks);
    lint::string_length_meaning_warnings(&stmts)
        .into_iter()
        .map(|(line, span, message)| Lint {
            line,
            span,
            message,
            kind: LintKind::StringLengthMeaning,
        })
        .collect()
}

/// The Mojo-bridge profile (`p2w check --profile mojo`): findings for
/// constructs outside the Python∩Mojo intersection. Empty = this program is
/// believed valid Mojo 1.0 too, given the shipped prelude
/// (`tools/mojo/p2w_prelude.mojo`). See `docs/MOJO_BRIDGE.md`.
pub fn mojo_profile(source: &str) -> Vec<(usize, (usize, usize), String)> {
    let Ok(toks) = lexer::lex(source) else {
        return Vec::new();
    };
    let (stmts, _) = parser::parse_recovering(&toks);
    lint::mojo_profile_warnings(source, &stmts)
}

/// Component-clean lints for every stamped instance of the given component
/// kinds (LESSON_PLAYER.md step 5d). `specs` = one `(id-prefix, recorded API)`
/// pair per component kind; instances (`grid`, `grid2`, …) are discovered from
/// the parsed top-level defs, so ONE parse covers every widget — this rides
/// the IDE's per-keystroke path next to [`analyze`]. Kind is always
/// [`LintKind::ComponentUnclean`], which carries the encapsulation scaffold.
pub fn component_lints(source: &str, specs: &[(String, Vec<String>)]) -> Vec<Lint> {
    let Ok(toks) = lexer::lex(source) else {
        return Vec::new();
    };
    let (stmts, _) = parser::parse_recovering(&toks);
    let mut out = Vec::new();
    for (prefix, api) in specs {
        for inst in lint::component_instances(&stmts, api, prefix) {
            // The whole namespace, not just the API list: stamped internal
            // helpers (Draw's pen handlers) are checked AND callable siblings.
            let group = lint::component_group(&stmts, &inst);
            for (line, span, message) in lint::component_clean_warnings(&stmts, &group, &inst) {
                out.push(Lint {
                    line,
                    span,
                    message,
                    kind: LintKind::ComponentUnclean,
                });
            }
        }
    }
    out.sort_by_key(|l| l.line);
    out
}

/// The AST alone, for a tool that wants to walk it directly (e.g. a
/// diagram/flowchart view) rather than consume `analyze`'s derived
/// outputs. Deliberately its own lex+parse, not threaded through
/// `analyze`'s hot path — that path runs on every keystroke even when
/// such a tool's view isn't open; this one is meant to be called lazily,
/// only while that view is actually visible. Strict (fails on the first
/// error), unlike `analyze`'s `parse_recovering` — callers that want
/// partial-program recovery should use `analyze`/`to_blocks` instead.
pub fn parse(source: &str) -> Result<Vec<Stmt>, CompileError> {
    let toks = lexer::lex(source)?;
    parser::parse(&toks)
}

/// Blocks conversion + the full lint set from ONE lex+parse. This pair runs on
/// every editor keystroke; calling [`to_blocks`] and [`lints`] separately parses
/// the identical source twice, which is pure waste on the IDE's hottest path.
pub fn analyze(source: &str) -> (blockly::BlocksOutcome, Vec<Lint>) {
    let toks = match lexer::lex(source) {
        Ok(t) => t,
        Err(e) => {
            // Same shape to_blocks reports for a lex error; nothing to lint.
            return (
                blockly::BlocksOutcome {
                    json: "{\"blocks\":{\"languageVersion\":0,\"blocks\":[]}}".to_string(),
                    error_lines: e.line.into_iter().collect(),
                    error_spans: e.span.into_iter().collect(),
                    errors: vec![e],
                },
                Vec::new(),
            );
        }
    };
    let (stmts, parse_errors) = parser::parse_recovering(&toks);
    let lints = lints_parsed(&stmts);
    (blockly::to_blocks_parsed(&stmts, parse_errors), lints)
}

/// The post-parse half of [`lints`] (see [`analyze`]).
fn lints_parsed(stmts: &[ast::Stmt]) -> Vec<Lint> {
    #[allow(clippy::type_complexity)] // a literal table; naming it adds nothing
    let groups: [(LintKind, Vec<(usize, (usize, usize), String)>); 10] = [
        (
            LintKind::UndefinedName,
            lint::undefined_name_warnings(stmts),
        ),
        (LintKind::TypeChurn, lint::type_churn_warnings(stmts)),
        (
            LintKind::UnusedLocal,
            lint::unused_assignment_warnings(stmts),
        ),
        (
            LintKind::MutableDefault,
            lint::mutable_default_warnings(stmts),
        ),
        (
            LintKind::UnreachableCode,
            lint::unreachable_code_warnings(stmts),
        ),
        (
            LintKind::ShadowedBuiltin,
            lint::shadowed_builtin_warnings(stmts),
        ),
        (
            LintKind::SelfComparison,
            lint::self_comparison_warnings(stmts),
        ),
        (
            LintKind::VariantMissingMethod,
            lint::variant_missing_method_warnings(stmts),
        ),
        (
            LintKind::ImplicitDeclaration,
            lint::implicit_declaration_warnings(stmts),
        ),
        (LintKind::UnboundLocal, lint::unbound_local_warnings(stmts)),
    ];
    let mut out: Vec<Lint> = Vec::new();
    for (kind, warns) in groups {
        for (line, span, message) in warns {
            out.push(Lint {
                line,
                span,
                message,
                kind,
            });
        }
    }
    out.sort_by_key(|l| l.line);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_to_end_hello() {
        let wat = compile_to_wat("print(\"hello world\")").unwrap();
        assert!(wat.contains("(export \"_start\")"));
        assert!(wat.contains("call $write_char"));
    }

    #[test]
    fn parse_returns_the_ast_for_a_well_formed_program() {
        let stmts = parse("x = 1\nif x > 0:\n    print(x)\n").unwrap();
        assert_eq!(stmts.len(), 2);
        assert!(matches!(stmts[0].kind, StmtKind::Assign(..)));
        assert!(matches!(stmts[1].kind, StmtKind::If { .. }));
    }

    #[test]
    fn parse_fails_on_the_first_error_unlike_analyze() {
        // Strict, not recovering — a caller that wants partial recovery
        // should use `analyze`/`to_blocks` instead.
        assert!(parse("if x\n    print(x)\n").is_err());
    }

    #[test]
    fn a_printing_program_reaches_only_the_output_sink() {
        let wat = compile_to_wat("print(1)\n").unwrap();
        let caps = capabilities(&wat);
        assert!(caps.contains(&"write_char".to_string()), "{caps:?}");
        // The point of the whole exercise: nothing else is reachable.
        for forbidden in ["read_char", "seed", "set_field", "play_sound"] {
            assert!(
                !caps.contains(&forbidden.to_string()),
                "a program that only prints must not reach {forbidden}: {caps:?}"
            );
        }
    }

    #[test]
    fn asking_for_input_shows_up_as_a_capability() {
        // Reading input is a distinct power from writing output, and the
        // manifest has to say so — otherwise it is not measuring anything.
        let caps = capabilities(&compile_to_wat("x = input()\nprint(x)\n").unwrap());
        assert!(caps.contains(&"read_char".to_string()), "{caps:?}");
    }

    #[test]
    fn the_manifest_is_sorted_and_free_of_duplicates() {
        // Callers diff these lists; unstable order would make every diff noise.
        let caps = capabilities(&compile_to_wat("x = input()\nprint(x)\nprint(x)\n").unwrap());
        let mut sorted = caps.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(caps, sorted, "manifest must be sorted and deduplicated");
    }

    #[test]
    fn lints_carry_precise_spans() {
        // `foo` is undefined; the lint's span should bracket exactly `foo`
        // (bytes 6..9), so the editor can squiggle the name, not the whole line.
        let src = "print(foo)\n";
        let undef = lints(src)
            .into_iter()
            .find(|l| l.kind == LintKind::UndefinedName)
            .expect("undefined-name lint");
        assert_eq!(&src[undef.span.0..undef.span.1], "foo");
    }

    #[test]
    fn event_handler_names_are_the_sorted_zero_arg_defs() {
        // Poll's extract: bump takes an arg (not a handler); vote_a/vote_b are
        // the zero-arg handlers, sorted -> dispatch ids 0 and 1.
        let src = "def poll_bump(o: str):\n    pass\ndef poll_vote_b():\n    poll_bump(\"b\")\ndef poll_vote_a():\n    poll_bump(\"a\")\n";
        assert_eq!(
            event_handler_names(src),
            vec!["poll_vote_a".to_string(), "poll_vote_b".to_string()]
        );
    }

    #[test]
    fn end_to_end_math_and_strings() {
        let src = "print(\"answer:\", 6 * 7)\nprint(100 - 1)";
        let wat = compile_to_wat(src).unwrap();
        assert!(wat.contains("call $write_i32"));
        assert!(wat.contains("(call $py_mul (ref.i31 (i32.const 6)) (ref.i31 (i32.const 7)))"));
    }

    #[test]
    fn errors_are_friendly() {
        let err = compile_to_wat("print(3 $ 4)").unwrap_err();
        assert!(err.contains("unexpected character"));
        assert!(err.starts_with("line 1:"));
    }

    #[test]
    fn structured_errors_carry_the_line() {
        let err = try_compile("x = 1\nprint(\"ok\")\nprint(zzz)\n").unwrap_err();
        assert_eq!(err.line, Some(3));
        assert!(err.message.contains("zzz"));
    }

    #[test]
    fn errors_carry_a_byte_span_for_underlining() {
        // Lexer error: the span points exactly at the bad character.
        let src = "print(3 $ 4)";
        let err = try_compile(src).unwrap_err();
        let (s, e) = err.span.expect("lexer error should carry a span");
        assert_eq!(&src[s..e], "$");

        // Parser error: the span covers the unexpected token.
        let src = "x = 1 2\n";
        let err = try_compile(src).unwrap_err();
        let (s, e) = err.span.expect("parser error should carry a span");
        assert!(s < e && e <= src.len(), "valid range: {s}..{e}");
    }

    #[test]
    fn full_program_with_loop_and_if() {
        // A realistic K-12 program should compile to a runnable module.
        let src = "\
total = 0
for i in range(1, 6):
    if i % 2 == 0:
        total = total + i
print(\"sum of evens:\", total)
";
        let wat = compile_to_wat(src).unwrap();
        assert!(wat.contains("(export \"_start\")"));
        assert!(wat.contains("loop $l0"));
        // `i % 2` on a known int is a mask, not a division.
        assert!(wat.contains("i32.and"));
    }

    /// Validate that emitted WAT is well-formed by parsing it to WASM with the
    /// same crate the IDE runner uses. Catches folded-form mistakes that
    /// string-contains assertions would miss.
    fn assert_valid_wasm(src: &str) {
        let wat = compile_to_wat(src).unwrap_or_else(|e| panic!("compile failed: {e}"));
        wat::parse_str(&wat).unwrap_or_else(|e| panic!("emitted WAT is invalid: {e}\n---\n{wat}"));
    }

    #[test]
    fn emitted_wat_parses_print() {
        assert_valid_wasm("print(\"hi\", 6 * 7)\nx = 5\nprint(x)\n");
    }

    #[test]
    fn interactive_web_seam_compiles() {
        // Layer 1 of the interactive-web backend: a zero-arg handler passed to
        // on_click (function-as-id), plus the effect builtins. See
        // docs/INTERACTIVE_WEB.md.
        let src = "def boom():\n    flash()\n    beep()\non_click(boom)\n";
        let wat = compile_to_wat(src).unwrap();
        assert!(wat.contains(r#"(import "env" "on_click""#), "{wat}");
        assert!(wat.contains(r#"(import "env" "flash""#), "{wat}");
        assert!(wat.contains(r#"(import "env" "beep""#), "{wat}");
        assert!(
            wat.contains(r#"(export "__dispatch")"#),
            "dispatch export: {wat}"
        );
        // `boom` is the only zero-arg def -> dispatch id 0, passed boxed.
        assert!(
            wat.contains("(call $box (i32.const 0))"),
            "handler-as-id: {wat}"
        );
        // And it's all valid WASM.
        assert_valid_wasm(src);
        // A normal program emits none of the DOM imports (host stays minimal).
        assert!(!compile_to_wat("print(1)\n").unwrap().contains("on_click"));
    }

    #[test]
    fn ternary_compiles_on_both_backends() {
        // `then if cond else orelse` — WASM-GC + native, valid on both.
        let src = "x = 5\ny = \"big\" if x > 3 else \"small\"\nprint(y)\n";
        let wat = compile_to_wat(src).unwrap();
        assert!(
            wat.contains("$truthy"),
            "ternary uses the truthiness test: {wat}"
        );
        assert_valid_wasm(src);
        // native path: emits a branch with a result slot (only the taken branch).
        let ir = compile_to_llvm_ir(src).unwrap();
        assert!(ir.contains("alloca i32") && ir.contains("br i1"), "{ir}");
        // Right-associative and nestable, and works in a comprehension element.
        assert_valid_wasm(
            "xs = [1, -2, 3]\nsigns = [\"+\" if v > 0 else \"-\" for v in xs]\nprint(signs)\n",
        );
        assert_valid_wasm(
            "g = 85\nletter = \"A\" if g >= 90 else \"B\" if g >= 80 else \"C\"\nprint(letter)\n",
        );
    }

    #[test]
    fn set_comprehension_is_first_class_and_compiles() {
        // `{elem for …}` is a SetComp node (not the old `set([…])` desugar), on
        // both backends.
        let src = "s = {x * x for x in range(4)}\nprint(len(s))\n";
        assert_valid_wasm(src);
        compile_to_llvm_ir(src).unwrap();
        // The parser keeps it a SetComp (round-trips as `{…}`, not `set([…])`).
        let toks = lexer::lex("s = {x for x in range(3)}\n").unwrap();
        let stmts = parser::parse(&toks).unwrap();
        let ast::StmtKind::Assign(_, val) = &stmts[0].kind else {
            panic!("expected assign");
        };
        assert!(
            matches!(val.kind, ast::ExprKind::SetComp { .. }),
            "set comp should be a first-class SetComp node, got {:?}",
            val.kind
        );
        // A multi-filter comprehension still parses (the ternary suppression
        // in comprehension clauses must not swallow the second `if`).
        assert_valid_wasm("xs = range(10)\nys = [x for x in xs if x > 2 if x < 8]\nprint(ys)\n");
    }

    #[test]
    fn zero_arg_handlers_export_dispatch_even_without_on() {
        // A converted component's extracted source has NO on() calls (they
        // became the host's wiring manifest), yet the HOST must still drive the
        // handlers by id — so __dispatch is emitted whenever zero-arg handlers
        // exist, not only when this source wires them. (Browser host-side
        // wiring, LESSON_PLAYER.md.)
        let src = "def poll_vote_a():\n    set_field(\"poll_a\", \"1\")\n";
        let wat = compile_to_wat(src).unwrap();
        assert!(wat.contains(r#"(export "__dispatch")"#), "{wat}");
        assert!(wat.contains("(call $f_poll_vote_a)"), "{wat}");
        // But NOT the on_click/flash/beep host imports (this source uses none).
        assert!(!wat.contains(r#"(import "env" "on_click""#), "{wat}");
        assert_valid_wasm(src);
        // A program with no zero-arg defs still emits no __dispatch.
        assert!(!compile_to_wat("print(1)\n").unwrap().contains("__dispatch"));
    }

    #[test]
    fn interactive_web_string_ops_compile() {
        // Layer 3: string-argument capabilities marshal each string via
        // $marshal_str, then call the op. See docs/INTERACTIVE_WEB.md.
        let src = "def grow():\n    set_attr(\"#box\", \"fill\", \"gold\")\n    set_text(\"#msg\", \"hi\")\n    play_sound(\"beep\")\non(\"#box\", \"click\", grow)\n";
        let wat = compile_to_wat(src).unwrap();
        for imp in [
            r#"(import "env" "s_str""#,
            r#"(import "env" "dom_set_attr""#,
            r#"(import "env" "dom_set_text""#,
            r#"(import "env" "play_sound""#,
            r#"(import "env" "dom_on""#,
        ] {
            assert!(wat.contains(imp), "missing {imp}: {wat}");
        }
        assert!(wat.contains("call $marshal_str"), "marshalling: {wat}");
        assert!(wat.contains("(func $marshal_str"), "marshal helper: {wat}");
        assert_valid_wasm(src);

        // get_value reads a value back (reverse marshalling).
        let gv = "name = get_value(\"#name\")\nset_text(\"#msg\", name)\n";
        let wat = compile_to_wat(gv).unwrap();
        assert!(wat.contains(r#"(import "env" "gv_fetch""#), "{wat}");
        assert!(wat.contains("(func $get_value"), "get_value helper: {wat}");
        assert_valid_wasm(gv);

        // every(ms, handler): the animation/game loop (numeric args + dispatch).
        let ev = "from units import ms\ndef step():\n    set_attr(\"#b\", \"cx\", \"5\")\nevery(ms(30), step)\n";
        let wat = compile_to_wat(ev).unwrap();
        assert!(wat.contains(r#"(import "env" "every""#), "{wat}");
        assert!(wat.contains(r#"(export "__dispatch")"#), "{wat}");
        assert_valid_wasm(ev);

        // robot.on_tilt(handler): a host subscription; the handler's
        // __dispatch id crosses as a constant, as every() hands over its own.
        let sub = "import robot\ndef zeta():\n    print(2)\ndef alpha():\n    print(1)\nrobot.on_tilt(zeta)\nrobot.on_tag(alpha)\n";
        let wat = compile_to_wat(sub).unwrap();
        assert!(wat.contains("(call $robot_on_tilt (i32.const 1))"), "{wat}");
        assert!(wat.contains("(call $robot_on_tag (i32.const 0))"), "{wat}");
        assert!(wat.contains(r#"(export "__dispatch")"#), "{wat}");
        assert_valid_wasm(sub);
        for (bad, want) in [
            (
                "import robot\nrobot.on_tilt(3)\n",
                "needs the name of a function, like robot.on_tilt(tilt_changed)",
            ),
            (
                "import robot\ndef f(x):\n    return x\nrobot.on_tag(f)\n",
                "'f' must be a function with no arguments to run with robot.on_tag()",
            ),
        ] {
            let err = compile_to_wat(bad).unwrap_err().to_string();
            assert!(err.contains(want), "{err}");
        }

        // on_key(keyname, handler): keyboard for games (forward string + dispatch).
        let key = "def left():\n    set_attr(\"#b\", \"cx\", \"1\")\non_key(\"ArrowLeft\", left)\n";
        let wat = compile_to_wat(key).unwrap();
        assert!(wat.contains(r#"(import "env" "key_on""#), "{wat}");
        assert!(
            wat.contains("call $marshal_str"),
            "key name marshalled: {wat}"
        );
        assert_valid_wasm(key);
        // String ops are gated separately: a flash/beep-only program emits none
        // of the string-marshalling machinery (host stays minimal).
        let noarg = compile_to_wat("def b():\n    flash()\non_click(b)\n").unwrap();
        assert!(!noarg.contains("dom_set_attr"));
        assert!(!noarg.contains("$marshal_str"));
    }

    #[test]
    fn emit_html_marshals_to_the_host() {
        // Rich output: emit_html(s) marshals the string and calls env.emit_html.
        let src = "emit_html(\"<b>hi</b>\")\n";
        let wat = compile_to_wat(src).unwrap();
        assert!(wat.contains(r#"(import "env" "emit_html""#), "{wat}");
        assert!(wat.contains("call $marshal_str"), "marshalling: {wat}");
        assert!(wat.contains("call $emit_html"), "{wat}");
        assert_valid_wasm(src);
        // A program that doesn't use it emits no emit_html import.
        assert!(!compile_to_wat("print(1)\n").unwrap().contains("emit_html"));
    }

    #[test]
    fn repr_html_method_returns_a_string() {
        // Layer 2 prerequisite: a class can define a method that returns a
        // string, and that string can feed emit_html. (The `_repr_html_`
        // protocol baseline — see docs/RICH_OUTPUT.md.)
        let src = "class Model:\n    def _repr_html_(self):\n        return \"<b>model</b>\"\n\nm = Model()\nemit_html(m._repr_html_())\n";
        let wat = compile_to_wat(src).unwrap_or_else(|e| panic!("compile failed: {e}"));
        assert!(wat.contains(r#"(import "env" "emit_html""#), "{wat}");
        assert_valid_wasm(src);
    }

    #[test]
    fn show_dispatches_repr_html_or_text() {
        // show(obj) emits the $show helper, which renders _repr_html_() as HTML
        // (emit_html) when present and falls back to printing as text.
        let src = "class Model:\n    def _repr_html_(self):\n        return \"<b>m</b>\"\n\nshow(Model())\nshow(42)\n";
        let wat = compile_to_wat(src).unwrap_or_else(|e| panic!("compile failed: {e}"));
        assert!(wat.contains("(func $show "), "{wat}");
        assert!(
            wat.contains(r#"(import "env" "emit_html""#),
            "show implies emit_html"
        );
        assert!(
            wat.contains("call $class_lookup_method"),
            "runtime method lookup"
        );
        assert!(wat.contains("call $print_value"), "text fallback: {wat}");
        assert_valid_wasm(src);
        // No show -> no $show helper.
        assert!(
            !compile_to_wat("print(1)\n")
                .unwrap()
                .contains("(func $show ")
        );
    }

    #[test]
    fn chain_map_consumes_the_dying_source() {
        // Drop-reuse (step 3): both chain stages consume their dying source's
        // buffer — each emits a runtime unique() guard.
        let ir = compile_to_llvm_ir(
            "a: list[int] = [1, 2, 3]\nb = [x + 1 for x in a]\nc = [y * 2 for y in b]\nprint(c)\n",
        )
        .unwrap();
        assert_eq!(ir.matches("call i1 @p2w_unique").count(), 2, "{ir}");
        // Source still read later -> no death token -> no reuse guard.
        let ir2 = compile_to_llvm_ir(
            "a: list[int] = [1, 2, 3]\nb = [x + 1 for x in a]\nprint(a)\nprint(b)\n",
        )
        .unwrap();
        assert_eq!(ir2.matches("call i1 @p2w_unique").count(), 0, "{ir2}");
        // A borrowed param's buffer is never stolen, even when it dies in the
        // callee (rc==1 is the CALLER's count) — no guard emitted.
        let ir3 = compile_to_llvm_ir(
            "def dbl(xs: list[int]) -> int:\n    b = [x * 2 for x in xs]\n    return b[0]\nys: list[int] = [3, 4]\nprint(dbl(ys))\nprint(ys)\n",
        )
        .unwrap();
        assert_eq!(ir3.matches("call i1 @p2w_unique").count(), 0, "{ir3}");
        // A non-whitelisted element (str(x) isn't int-typed) never adopts the
        // packed buffer.
        let ir4 = compile_to_llvm_ir("a: list[int] = [1, 2]\nb = [str(x) for x in a]\nprint(b)\n")
            .unwrap();
        assert_eq!(ir4.matches("call i1 @p2w_unique").count(), 0, "{ir4}");
    }

    #[test]
    fn literal_reassignment_reuses_in_place() {
        // Assign-site drop-reuse: reassigning with a literal emits the runtime
        // can-reuse guard (tag + unique + exact length).
        let ir = compile_to_llvm_ir("xs = [1, 2]\nxs = [3, 4]\nprint(xs)\n").unwrap();
        assert_eq!(ir.matches("call i1 @p2w_can_reuse_list").count(), 1, "{ir}");
        // Annotated slots use the packed predicate.
        let ir2 = compile_to_llvm_ir("ys: list[int] = [1, 2]\nys = [3, 4]\nprint(ys)\n").unwrap();
        assert_eq!(
            ir2.matches("call i1 @p2w_can_reuse_iarray").count(),
            1,
            "{ir2}"
        );
        // Elements reading the container must NOT reuse (swap, not smear).
        let ir3 = compile_to_llvm_ir("xs = [1, 2]\nxs = [xs[1], xs[0]]\nprint(xs)\n").unwrap();
        assert_eq!(ir3.matches("call i1 @p2w_can_reuse").count(), 0, "{ir3}");
        // A first assignment (no old value) has nothing to reuse.
        let ir4 = compile_to_llvm_ir("xs = [1, 2]\nprint(xs)\n").unwrap();
        assert_eq!(ir4.matches("call i1 @p2w_can_reuse").count(), 0, "{ir4}");
    }

    #[test]
    fn typed_call_elements_adopt_the_dying_buffer() {
        // Task 3 (type inference): an annotated `-> int` call element is now
        // PROVABLY int, so the comprehension steals the dying packed source.
        let ir = compile_to_llvm_ir(
            "def dbl(n: int) -> int:\n    return n * 2\na: list[int] = [1, 2, 3]\nb = [dbl(x) for x in a]\nprint(b)\n",
        )
        .unwrap();
        assert_eq!(ir.matches("call i1 @p2w_unique").count(), 1, "{ir}");
        // An UNANNOTATED callee proves nothing — no adoption.
        let ir2 = compile_to_llvm_ir(
            "def g(n):\n    return n * 2\na: list[int] = [1, 2]\nb = [g(x) for x in a]\nprint(b)\n",
        )
        .unwrap();
        assert_eq!(ir2.matches("call i1 @p2w_unique").count(), 0, "{ir2}");
        // Regression (pre-existing bug): an all-int element must NOT adopt a
        // float buffer — CPython gives `[7 for x in floats]` ints, not floats.
        let ir3 = compile_to_llvm_ir("a: list[float] = [1.5, 2.5]\nb = [7 for x in a]\nprint(b)\n")
            .unwrap();
        assert_eq!(ir3.matches("call i1 @p2w_unique").count(), 0, "{ir3}");
    }

    #[test]
    fn raw_scalar_args_to_borrowed_boxed_params_are_boxed() {
        // Regression (pre-existing bug): `x: int` is a RAW i32 slot; passing
        // it to an unannotated (Boxed, borrowed) param must box it — the old
        // fast path handed the untagged word straight to the callee (trap).
        let ir =
            compile_to_llvm_ir("def g(n):\n    return n * 2\nx: int = 3\nprint(g(x))\n").unwrap();
        assert!(ir.contains("call i32 @p2w_int"), "boxes the raw arg: {ir}");
    }

    #[test]
    fn lambda_desugars_to_a_def_on_every_path() {
        // `f = lambda x: x + 1` is sugar for `def f(x): return x + 1` — the
        // parser rewrites it, so WASM, native, and the debugger all get it.
        let wat = compile_to_wat("f = lambda x: x + 1\nprint(f(2))\n").unwrap();
        assert!(wat.contains("(func $f_f"), "browser def: {wat}");
        let ir = compile_to_llvm_ir("f = lambda x: x + 1\nprint(f(2))\n").unwrap();
        assert!(ir.contains("define i32 @u_f("), "native def: {ir}");
        // Defaults ride along on the def machinery.
        let ir2 = compile_to_llvm_ir("g = lambda n, k=10: n + k\nprint(g(5))\n").unwrap();
        assert!(ir2.contains("define i32 @u_g("), "{ir2}");
        // Any other position is a friendly, specific error.
        let e = compile_to_llvm_ir("print(lambda x: x)\n").unwrap_err();
        assert!(e.contains("name = lambda"), "{e}");
        let e2 = compile_to_llvm_ir("xs = [1]\nxs[0] = lambda x: x\n").unwrap_err();
        assert!(e2.contains("simple name"), "{e2}");
    }

    #[test]
    fn native_classes_dispatch_and_guard_dunders() {
        // The canonical class program emits: construction, a generated
        // dispatcher (switch on class id), and the module's p2w_obj_repr.
        let ir = compile_to_llvm_ir(
            "class A:\n    def __init__(self, n):\n        self.n = n\n    def get(self):\n        return self.n\na = A(3)\nprint(a.get())\n",
        )
        .unwrap();
        // One slot (`n`); inside a method `self.n` is a direct slot access,
        // while `a.n` from outside goes through the attribute id.
        assert!(
            ir.contains("call i32 @p2w_obj_new(i32 0, i32 1, i32 0)"),
            "{ir}"
        );
        assert!(ir.contains("call i32 @p2w_slot_peek(i32 "), "{ir}");
        assert!(ir.contains("call void @p2w_slot_set(i32 "), "{ir}");
        assert!(
            ir.contains("define i32 @p2w_slot_of(i32 %cid, i32 %aid)"),
            "{ir}"
        );
        assert!(ir.contains("define i32 @dyn_get_0"), "dispatcher: {ir}");
        assert!(ir.contains("define i32 @p2w_obj_repr"), "{ir}");
        // Every module defines p2w_obj_repr (the runtime links against it),
        // classes or not.
        let plain = compile_to_llvm_ir("print(1)\n").unwrap();
        assert!(plain.contains("define i32 @p2w_obj_repr"), "{plain}");
        // Operator dunders ARE dispatched now: __eq__ compiles, and the module
        // generates the p2w_obj_op switch (direct, reflected, then identity —
        // a raw compare that can't recurse into the runtime's eq).
        let ir_eq = compile_to_llvm_ir(
            "class V:\n    def __eq__(self, o):\n        return True\nprint(V() == V())\n",
        )
        .unwrap();
        assert!(ir_eq.contains("call i32 @m_V___eq__"), "{ir_eq}");
        assert!(ir_eq.contains("icmp eq i32 %a, %b"), "identity: {ir_eq}");
        // A dunder the backend still doesn't dispatch stays an ERROR (never
        // silently ignored — the deferral line from CLASSES_DESIGN.md).
        let e = compile_to_llvm_ir("class V:\n    def __delitem__(self, k):\n        return 0\n")
            .unwrap_err();
        assert!(e.contains("__delitem__"), "{e}");
        // ...and a dispatched dunder with the wrong arity is a clean error.
        let e_ar = compile_to_llvm_ir("class V:\n    def __eq__(self):\n        return True\n")
            .unwrap_err();
        assert!(e_ar.contains("exactly 2"), "{e_ar}");
        // Class variables: instance attrs shadow, the chain falls back.
        let cv = compile_to_llvm_ir("class K:\n    count = 0\nk = K()\nprint(k.count)\n").unwrap();
        assert!(cv.contains("@cv_K_count"), "{cv}");
        // Class-NAME access: compile-time resolution on all three paths (the
        // browser build must stay valid WAT too).
        assert_valid_wasm(
            "class Counter:\n    made = 0\n    def __init__(self):\n        Counter.made = Counter.made + 1\na = Counter()\nprint(Counter.made)\n",
        );
        let cn = compile_to_llvm_ir("class K:\n    count = 7\nprint(K.count)\n").unwrap();
        assert!(cn.contains("load i32, ptr @cv_K_count"), "{cn}");
        // A method via the class name isn't a value; writing an undeclared
        // class attr is a compile-time error.
        let e_m = compile_to_llvm_ir("class K:\n    def go(self):\n        return 1\nx = K.go\n")
            .unwrap_err();
        assert!(e_m.contains("isn't a value"), "{e_m}");
        let e_w = compile_to_llvm_ir("class K:\n    v = 1\nK.other = 2\n").unwrap_err();
        assert!(e_w.contains("declare it in the class body"), "{e_w}");
        // A field every write proves float is a raw f64 on both backends:
        // one value slot (n), two float fields (v, x), no boxing in `step`.
        let body = "class Body:\n    def __init__(self):\n        self.x = 0.0\n        self.v = 1.5\n        self.n = 0\n    def step(self):\n        self.x = self.x + self.v\n        self.n = self.n + 1\nb = Body()\nb.step()\nprint(b.x)\n";
        let ir = compile_to_llvm_ir(body).unwrap();
        assert!(
            ir.contains("call i32 @p2w_obj_new(i32 0, i32 1, i32 2)"),
            "{ir}"
        );
        assert!(ir.contains("call double @p2w_fslot_get(i32 "), "{ir}");
        assert!(ir.contains("call void @p2w_fslot_set(i32 "), "{ir}");
        // Outside the class the object's class isn't known: by attribute id.
        assert!(ir.contains("call double @p2w_getattr_f(i32 "), "{ir}");
        let step = ir.split("define i32 @m_Body_step").nth(1).unwrap();
        let step = step.split("\n}\n").next().unwrap();
        assert!(!step.contains("@p2w_float("), "step boxes a float: {step}");
        let wat = compile_to_wat(body).unwrap();
        assert!(wat.contains("(array.set $FITEMS"), "{wat}");
        assert!(wat.contains("(array.get $FITEMS"), "{wat}");
        assert_valid_wasm(body);
        // One int write keeps the field boxed everywhere.
        let mixed = "class B:\n    def __init__(self):\n        self.x = 0\n    def step(self):\n        self.x = self.x + 0.5\nb = B()\nb.step()\nprint(b.x)\n";
        let ir = compile_to_llvm_ir(mixed).unwrap();
        assert!(
            ir.contains("call i32 @p2w_obj_new(i32 0, i32 1, i32 0)"),
            "{ir}"
        );
        assert!(!ir.contains("call double @p2w_fslot_get"), "{ir}");
        // Method tables on WASM: a typed entry per method plus the list
        // wrapper, a call through `$mcallN` with no name or argument list,
        // and direct calls where the target is known at compile time
        // (`super().m()`, construction).
        let wat = compile_to_wat(
            "class A:\n    def __init__(self, n):\n        self.n = n\n    def get(self):\n        return self.n\n    def plus(self, k):\n        return self.n + k\nclass B(A):\n    def get(self):\n        return super().get() + 1\nb = B(2)\nprint(b.get(), b.plus(3))\n",
        )
        .unwrap();
        assert!(wat.contains("(func $mt_A_plus (type $MT1)"), "{wat}");
        assert!(wat.contains("(func $m_A_plus (type $MFUNC)"), "{wat}");
        assert!(wat.contains("(call $mcall0 "), "{wat}");
        assert!(wat.contains("(call $mcall1 "), "{wat}");
        assert!(
            wat.contains("(call $mt_A_get (local.get $self))"),
            "super: {wat}"
        );
        assert!(wat.contains("(call $mt_A___init__ "), "construction: {wat}");
        // B's table holds its own `get` and A's `plus` and `__init__`.
        assert!(wat.contains("(ref.func $mt_B_get)"), "{wat}");
        // A constructor's argument count is checked at compile time, with
        // the native backend's words.
        for src in [
            "class A:\n    def __init__(self, n):\n        self.n = n\na = A()\n",
            "class E:\n    pass\ne = E(3)\n",
        ] {
            let w = compile_to_wat(src).unwrap_err().to_string();
            let n = compile_to_llvm_ir(src).unwrap_err();
            assert!(w.contains("argument(s), got"), "{w}");
            assert!(n.contains("argument(s), got"), "{n}");
        }
        // super() outside a method / unknown base are clean errors.
        let e3 = compile_to_llvm_ir("class B(Missing):\n    def m(self):\n        return 1\n")
            .unwrap_err();
        assert!(e3.contains("unknown"), "{e3}");
    }

    #[test]
    fn self_slice_consumes_the_old_value() {
        // `s = s[1:]` lowers to p2w_slice_assign (the old value consumed as a
        // reuse token: in-place compaction when unique).
        let ir = compile_to_llvm_ir("s = \"hello\"\nwhile len(s) > 2:\n    s = s[1:]\nprint(s)\n")
            .unwrap();
        assert_eq!(ir.matches("call i32 @p2w_slice_assign").count(), 1, "{ir}");
        // A dying source is consumed too, and its slot is zeroed (moved).
        let ir2 = compile_to_llvm_ir("xs = [1, 2, 3]\nys = xs[1:]\nprint(ys)\n").unwrap();
        assert_eq!(
            ir2.matches("call i32 @p2w_slice_assign").count(),
            1,
            "{ir2}"
        );
        assert!(ir2.contains("store i32 0, ptr %v_xs"), "moved: {ir2}");
        // A source that's still read later keeps the plain copying slice.
        let ir3 =
            compile_to_llvm_ir("xs = [1, 2, 3]\nys = xs[1:]\nprint(xs)\nprint(ys)\n").unwrap();
        assert_eq!(
            ir3.matches("call i32 @p2w_slice_assign").count(),
            0,
            "{ir3}"
        );
        assert_eq!(ir3.matches("call i32 @p2w_slice(").count(), 1, "{ir3}");
        // A reassigned param ESCAPES -> owned-by-transfer (the callee holds
        // its own +1), so the self-slice consume is sound and fires; a caller
        // that keeps its binding makes rc >= 2, flipping the runtime guard to
        // the copy path (the oracle's slice_borrowed case proves it).
        let ir4 = compile_to_llvm_ir(
            "def peel(s):\n    s = s[1:]\n    return s\na = \"hey\"\nprint(peel(a))\nprint(a)\n",
        )
        .unwrap();
        assert_eq!(
            ir4.matches("call i32 @p2w_slice_assign").count(),
            1,
            "{ir4}"
        );
        // A genuinely borrowed param (no escape) never produces a token and
        // isn't the self case — the plain copying slice.
        let ir5 = compile_to_llvm_ir(
            "def head(s):\n    u = s[1:]\n    return u\na = \"hey\"\nprint(head(a))\nprint(a)\n",
        )
        .unwrap();
        assert_eq!(
            ir5.matches("call i32 @p2w_slice_assign").count(),
            0,
            "{ir5}"
        );
    }

    #[test]
    fn branch_arms_inherit_the_dying_source_token() {
        // xs's last mention is the `if` as a whole; the token is re-placed in
        // EACH mutually-exclusive arm, so both comprehensions guard + reuse.
        let ir = compile_to_llvm_ir(
            "flag = 1\nxs: list[int] = [1, 2, 3]\nif flag == 1:\n    ys = [x * 2 for x in xs]\nelse:\n    ys = [x * 3 for x in xs]\nprint(ys)\n",
        )
        .unwrap();
        assert_eq!(ir.matches("call i1 @p2w_unique").count(), 2, "{ir}");
        // Read after the if -> no token -> no guards in the arms.
        let ir2 = compile_to_llvm_ir(
            "flag = 1\nxs: list[int] = [1, 2, 3]\nif flag == 1:\n    ys = [x * 2 for x in xs]\nelse:\n    ys = [x * 3 for x in xs]\nprint(xs)\nprint(ys)\n",
        )
        .unwrap();
        assert_eq!(ir2.matches("call i1 @p2w_unique").count(), 0, "{ir2}");
    }

    #[test]
    fn self_concat_consumes_the_old_value() {
        // `s = s + "x"` on a Boxed slot lowers to p2w_add_assign (the old value
        // consumed as a reuse token: in-place growth when unique).
        let ir = compile_to_llvm_ir("s = \"\"\ns = s + \"x\"\nprint(s)\n").unwrap();
        assert_eq!(ir.matches("call i32 @p2w_add_assign").count(), 1, "{ir}");
        // A different target isn't the pattern. (Match the CALL form — the
        // declare line exists in every module's runtime ABI header.)
        let ir2 = compile_to_llvm_ir("s = \"a\"\nt = s + \"x\"\nprint(t)\n").unwrap();
        assert_eq!(ir2.matches("call i32 @p2w_add_assign").count(), 0, "{ir2}");
        // Typed int slots take the native add, never the dynamic path.
        let ir3 = compile_to_llvm_ir("n: int = 1\nn = n + 1\nprint(n)\n").unwrap();
        assert_eq!(ir3.matches("call i32 @p2w_add_assign").count(), 0, "{ir3}");
    }

    #[test]
    fn string_literals_are_cached_per_site() {
        // Each literal site gets a lazily-filled module-global cache slot: a
        // literal in a loop materializes once, later iterations load + retain.
        let ir = compile_to_llvm_ir("s = \"\"\nfor i in range(8):\n    s = s + \"x\"\nprint(s)\n")
            .unwrap();
        assert!(ir.contains("@sc_main_"), "cache slot global: {ir}");
        assert!(
            ir.contains("internal global i32 0"),
            "zero-init cache slots: {ir}"
        );
        // main frees every cache slot at exit (live == 0 stays exact): at least
        // as many releases as there are cache slots.
        let slots = ir.matches("= internal global i32 0").count();
        assert!(slots >= 2, "two literal sites expected: {ir}");
        // A function's literal cache is also freed by main, not the function.
        let ir2 = compile_to_llvm_ir(
            "def tag(n):\n    return \"#\" + str(n)\nprint(tag(1))\nprint(tag(2))\n",
        )
        .unwrap();
        assert!(ir2.contains("@sc_tag_"), "function-site cache slot: {ir2}");
    }

    #[test]
    fn emitted_wat_parses_if_elif_else() {
        assert_valid_wasm(
            "x = 2\nif x < 1:\n    print(1)\nelif x < 3:\n    print(2)\nelse:\n    print(3)\n",
        );
    }

    #[test]
    fn emitted_wat_parses_nested_for() {
        assert_valid_wasm("for i in range(3):\n    for j in range(3):\n        print(i * j)\n");
    }

    #[test]
    fn emitted_wat_parses_while_break_continue() {
        assert_valid_wasm(
            "i = 0\nwhile i < 10:\n    i = i + 1\n    if i % 2 == 0:\n        continue\n    if i > 7:\n        break\n    print(i)\n",
        );
    }

    #[test]
    fn emitted_wat_parses_fizzbuzz_core() {
        let src = "\
for i in range(1, 16):
    if i % 15 == 0:
        print(\"FizzBuzz\")
    elif i % 3 == 0:
        print(\"Fizz\")
    elif i % 5 == 0:
        print(\"Buzz\")
    else:
        print(i)
";
        assert_valid_wasm(src);
    }
}

#[cfg(test)]
mod error_kind_tests {
    #[test]
    fn logic_operator_spans_are_the_logical_ones() {
        let src = "if a > 0 and not b or c == 1:\n    x = y or 5\nz = 0 < a < b\nw = isinstance(a, int) and all([a])\n";
        let words: Vec<&str> = crate::logic_operator_spans(src)
            .into_iter()
            .map(|(s, e)| &src[s..e])
            .collect();
        // Two in the `if`, one in `w`; not `y or 5` (a value) nor the chain.
        assert_eq!(words, ["and", "or", "and"]);
        let firsts: Vec<usize> = crate::logic_operator_spans(src)
            .iter()
            .map(|p| p.0)
            .collect();
        assert_eq!(firsts, [9, 19, src.find(") and").unwrap() + 2]);
        // In a condition's place, any operands: only the truth is used.
        let cond_src = "if ok and n:\n    pass\nwhile a or b:\n    pass\nv = not (p and q)\nu = [x for x in xs if x and y]\nt = a or b\n";
        let at: Vec<usize> = crate::logic_operator_spans(cond_src)
            .iter()
            .map(|p| p.0)
            .collect();
        let want: Vec<usize> = ["ok and", "a or b:", "p and", "x and"]
            .iter()
            .map(|w| cond_src.find(w).unwrap() + w.find(' ').unwrap() + 1)
            .collect();
        assert_eq!(at, want, "and `t = a or b` keeps its word");
    }

    use super::*;

    #[test]
    fn unknown_name_classifies_as_name_error_not_syntax() {
        // An undefined variable is a NAME problem — labeling it "syntax"
        // points a student at punctuation instead of the missing definition.
        let e = try_compile("msg = \"answered \" + answer\n").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Name, "{e}");
        // A genuine parse error stays Syntax.
        let e = try_compile("if answer\n    print(1)\n").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Syntax, "{e}");
    }
}

/// A long expression compiles in a small stack (regression tests).
mod stack_probe;
