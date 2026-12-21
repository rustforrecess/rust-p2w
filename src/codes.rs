//! Every diagnostic code the compiler can emit, in one registry, each with a
//! stable number.
//!
//! The string `code` is the identity: what the IDE, the kid messages, xAPI
//! evidence and the error corpus key on, and what other tools would share.
//! The `number` is a compact form of the same thing, for places where a
//! string is too expensive (a microcontroller printing `E101` over a serial
//! port, for the host to expand). Both are **append-only**: once shipped, a
//! code and its number never change or get reused.
//!
//! `layer` says how a diagnostic relates to CPython, which is what makes
//! codes shareable with other Python-subset tools:
//!
//! - [`Layer::Python`]: CPython raises this exception for the same program,
//!   so any tool that matches CPython means the same thing by it.
//! - [`Layer::Refusal`]: valid Python this subset doesn't run (CPython
//!   accepts the program).
//! - [`Layer::P2w`]: specific to p2w (annotation checks, totality, its
//!   integer range, teaching warnings).
//! - [`Layer::Internal`]: a compiler or runtime bug, never a student mistake.
//!
//! Number ranges by source: 1–99 error families, 101–199 runtime messages
//! (`messages.rs`), 201–299 type-checker codes (`check.rs`), 301–399 lints.
//! `ERROR_CODES.md` is generated from this table (`P2W_BLESS=1 cargo test
//! --test error_codes`), and tests keep the table complete.

use crate::error::ErrorKind;
use crate::lint::LintKind;

/// How a diagnostic relates to CPython (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// CPython raises this exception (its name) for the same program.
    Python(&'static str),
    /// Valid Python that the subset doesn't run.
    Refusal,
    /// Specific to p2w.
    P2w,
    /// A compiler or runtime bug.
    Internal,
}

/// Which part of the compiler emits the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A compile error's family, when the site has no more specific code.
    Family,
    /// A runtime diagnostic (`messages.rs`).
    Runtime,
    /// A type-checker finding (`check.rs`); gated ones are compile errors.
    TypeCheck,
    /// A teaching lint (a warning, never a gate).
    Lint,
}

/// One registered diagnostic code.
#[derive(Debug, Clone, Copy)]
pub struct Code {
    pub code: &'static str,
    pub number: u16,
    pub source: Source,
    pub layer: Layer,
}

const fn c(code: &'static str, number: u16, source: Source, layer: Layer) -> Code {
    Code {
        code,
        number,
        source,
        layer,
    }
}

use Layer::{Internal, P2w, Python, Refusal};
use Source::{Family, Lint, Runtime, TypeCheck};

/// The registry. Append only.
pub const CODES: &[Code] = &[
    // --- error families (1-99) ---------------------------------------------
    c("syntax", 1, Family, Python("SyntaxError")),
    c("name", 2, Family, Python("NameError")),
    c("type", 3, Family, Python("TypeError")),
    c("attribute", 4, Family, Python("AttributeError")),
    c("import", 5, Family, Python("ModuleNotFoundError")),
    c("value", 6, Family, Python("ValueError")),
    c("index", 7, Family, Python("IndexError")),
    c("not-supported", 8, Family, Refusal),
    // --- runtime messages (101-199) ----------------------------------------
    c("name.use-before-assign", 101, Runtime, Python("NameError")),
    c("type.expected-number", 102, Runtime, Python("TypeError")),
    c("type.no-len", 103, Runtime, Python("TypeError")),
    c("type.not-subscriptable", 104, Runtime, Python("TypeError")),
    c("type.no-item-assign", 105, Runtime, Python("TypeError")),
    c("type.arg-not-iterable", 106, Runtime, Python("TypeError")),
    c(
        "type.in-string-left-operand",
        107,
        Runtime,
        Python("TypeError"),
    ),
    c("type.str-unsupported", 108, Runtime, Refusal),
    c("type.unhashable", 109, Runtime, Python("TypeError")),
    c("type.for-not-iterable", 110, Runtime, Python("TypeError")),
    c("type.method-as-value", 111, Runtime, Refusal),
    c("type.set-op", 112, Runtime, Python("TypeError")),
    c("type.method-arity", 113, Runtime, Python("TypeError")),
    c("type.pow-fractional", 114, Runtime, Refusal),
    c("attr.missing", 115, Runtime, Python("AttributeError")),
    c("attr.no-append", 116, Runtime, Python("AttributeError")),
    c("attr.not-found", 117, Runtime, Python("AttributeError")),
    c("attr.not-object", 118, Runtime, Python("AttributeError")),
    c("attr.no-slot", 119, Runtime, Python("AttributeError")),
    c("attr.slot-range", 120, Runtime, Internal),
    c("index.out-of-range", 121, Runtime, Python("IndexError")),
    c("index.choice-empty", 122, Runtime, Python("IndexError")),
    c("key.missing", 123, Runtime, Python("KeyError")),
    c("value.int-parse", 124, Runtime, Python("ValueError")),
    c("value.float-parse", 125, Runtime, Python("ValueError")),
    c("value.not-in-sequence", 126, Runtime, Python("ValueError")),
    c("value.empty-sequence", 127, Runtime, Python("ValueError")),
    c("value.unpack-count", 128, Runtime, Python("ValueError")),
    c("value.slice-step-zero", 129, Runtime, Python("ValueError")),
    c("value.randint-order", 130, Runtime, Python("ValueError")),
    c(
        "arith.zero-division",
        131,
        Runtime,
        Python("ZeroDivisionError"),
    ),
    c("file.not-found", 132, Runtime, Python("FileNotFoundError")),
    c("arith.int-overflow", 133, Runtime, P2w),
    c(
        "type.float-returned-non-float",
        134,
        Runtime,
        Python("TypeError"),
    ),
    c(
        "type.unsupported-operand",
        135,
        Runtime,
        Python("TypeError"),
    ),
    c("type.index-not-int", 136, Runtime, Python("TypeError")),
    c(
        "arith.round-overflow",
        137,
        Runtime,
        Python("OverflowError"),
    ),
    c("iter.stop", 138, Runtime, Python("StopIteration")),
    c("type.not-an-iterator", 139, Runtime, Python("TypeError")),
    c("type.obj-not-iterable", 140, Runtime, Python("TypeError")),
    c("iter.needs-exceptions", 141, Runtime, P2w),
    c("type.iter-non-iterator", 142, Runtime, Python("TypeError")),
    c("type.fill-char", 143, Runtime, Python("TypeError")),
    c("type.strip-arg", 144, Runtime, Python("TypeError")),
    c("index.pop-empty", 145, Runtime, Python("IndexError")),
    c("index.pop-range", 146, Runtime, Python("IndexError")),
    c("key.pop-empty-set", 147, Runtime, Python("KeyError")),
    // CPython never checks a `list[int]` annotation, so this one is ours.
    c("type.packed-element", 148, Runtime, P2w),
    c("value.list-remove", 149, Runtime, Python("ValueError")),
    c("input.end", 150, Runtime, Python("EOFError")),
    c("math.domain", 151, Runtime, Python("ValueError")),
    c("math.range", 152, Runtime, Python("OverflowError")),
    c(
        "value.int-from-infinity",
        153,
        Runtime,
        Python("OverflowError"),
    ),
    c("value.int-from-nan", 154, Runtime, Python("ValueError")),
    c("value.negative-shift", 155, Runtime, Python("ValueError")),
    c("arith.pow-complex", 156, Runtime, Refusal),
    c("value.empty-separator", 157, Runtime, Python("ValueError")),
    c("type.join-item", 158, Runtime, Python("TypeError")),
    c("type.not-an-integer", 159, Runtime, Python("TypeError")),
    c("type.operands", 160, Runtime, Python("TypeError")),
    c("type.file-text", 161, Runtime, Python("TypeError")),
    c("type.update-pairs", 162, Runtime, Refusal),
    c("type.set-one-argument", 163, Runtime, Refusal),
    // --- type-checker codes (201-299) --------------------------------------
    c("type.str-plus-number", 201, TypeCheck, Python("TypeError")),
    c(
        "type.str-in-arithmetic",
        202,
        TypeCheck,
        Python("TypeError"),
    ),
    c("type.calling-a-value", 203, TypeCheck, Python("TypeError")),
    c(
        "type.indexing-a-single-value",
        204,
        TypeCheck,
        Python("TypeError"),
    ),
    c(
        "type.len-of-single-value",
        205,
        TypeCheck,
        Python("TypeError"),
    ),
    c(
        "type.for-over-single-value",
        206,
        TypeCheck,
        Python("TypeError"),
    ),
    c(
        "type.comparing-text-with-number",
        207,
        TypeCheck,
        Python("TypeError"),
    ),
    c("type.annotation-contradicted", 208, TypeCheck, P2w),
    c("type.return-contradicts-signature", 209, TypeCheck, P2w),
    c("type.argument-contradicts-signature", 210, TypeCheck, P2w),
    c("type.missing-return", 211, TypeCheck, P2w),
    // Units (docs/UNITS.md, step 4). CPython raises TypeError for these two
    // (units.py says which unit is missing); `==` quietly answers False, and
    // a distance compared with an angle is False too, so those are p2w's.
    c("type.unit-and-number", 212, TypeCheck, Python("TypeError")),
    c("type.unit-times-unit", 213, TypeCheck, Python("TypeError")),
    c("type.unit-equals-number", 214, TypeCheck, P2w),
    c("type.unit-mismatch", 215, TypeCheck, P2w),
    // --- lints (301-399) ---------------------------------------------------
    c("typo", 301, Lint, P2w),
    c("undefined_name", 302, Lint, P2w),
    c("type_churn", 303, Lint, P2w),
    c("unused_local", 304, Lint, P2w),
    c("mutable_default", 305, Lint, P2w),
    c("unreachable_code", 306, Lint, P2w),
    c("shadowed_builtin", 307, Lint, P2w),
    c("self_comparison", 308, Lint, P2w),
    c("string_length_meaning", 309, Lint, P2w),
    c("component_unclean", 310, Lint, P2w),
    c("variant_missing_method", 311, Lint, P2w),
    c("implicit_declaration", 312, Lint, P2w),
    c("unbound_local", 313, Lint, P2w),
];

/// The registered entry for a code, if any.
pub fn lookup(code: &str) -> Option<&'static Code> {
    CODES.iter().find(|c| c.code == code)
}

/// The stable number for a code, if registered.
pub fn number(code: &str) -> Option<u16> {
    lookup(code).map(|c| c.number)
}

/// The family code for a compile error with no more specific code.
pub fn family_code(k: ErrorKind) -> &'static str {
    match k {
        ErrorKind::Syntax => "syntax",
        ErrorKind::Name => "name",
        ErrorKind::Type => "type",
        ErrorKind::Attribute => "attribute",
        ErrorKind::Import => "import",
        ErrorKind::Value => "value",
        ErrorKind::Index => "index",
        ErrorKind::NotSupported => "not-supported",
    }
}

/// A lint's code, derived from its kind's name so a new kind can't ship
/// without one: `MutableDefault` -> `mutable_default`. (The registry test
/// then requires the new code to be registered with a number.)
pub fn lint_code(k: LintKind) -> String {
    let name = format!("{k:?}");
    let mut out = String::with_capacity(name.len() + 4);
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn codes_and_numbers_are_unique() {
        let mut codes = HashSet::new();
        let mut numbers = HashSet::new();
        for c in CODES {
            assert!(codes.insert(c.code), "duplicate code {}", c.code);
            assert!(numbers.insert(c.number), "duplicate number {}", c.number);
        }
    }

    #[test]
    fn numbers_sit_in_their_source_range() {
        for c in CODES {
            let range = match c.source {
                Source::Family => 1..=99,
                Source::Runtime => 101..=199,
                Source::TypeCheck => 201..=299,
                Source::Lint => 301..=399,
            };
            assert!(
                range.contains(&c.number),
                "{} {} out of range",
                c.code,
                c.number
            );
        }
    }

    #[test]
    fn every_family_is_registered_with_its_cpython_name() {
        for k in ErrorKind::ALL {
            let entry = lookup(family_code(k)).expect("family registered");
            assert_eq!(entry.source, Source::Family);
            let want = match k.python_name() {
                Some(n) => Layer::Python(n),
                None => Layer::Refusal,
            };
            assert_eq!(entry.layer, want, "{:?}", k);
        }
    }

    #[test]
    fn every_runtime_message_is_registered_and_named_as_it_prints() {
        for m in crate::messages::ALL {
            let entry = lookup(m.key).unwrap_or_else(|| panic!("{} unregistered", m.key));
            assert_eq!(entry.source, Source::Runtime, "{}", m.key);
            // `except` catches exactly what CPython raises too.
            assert_eq!(
                m.catchable,
                matches!(entry.layer, Layer::Python(_)),
                "{}",
                m.key
            );
            // A Python-layer message must print the exception it claims
            // (alone, when CPython has no message for it: `StopIteration`).
            if let Layer::Python(name) = entry.layer {
                assert!(
                    m.text.starts_with(&format!("{name}:")) || m.text == name,
                    "{} claims {name} but prints {:?}",
                    m.key,
                    m.text
                );
            }
        }
        let runtime = CODES.iter().filter(|c| c.source == Source::Runtime).count();
        assert_eq!(runtime, crate::messages::ALL.len(), "stale runtime entries");
    }

    #[test]
    fn every_gated_type_code_is_registered() {
        for code in crate::check::GATED {
            let entry = lookup(code).unwrap_or_else(|| panic!("{code} unregistered"));
            assert_eq!(entry.source, Source::TypeCheck, "{code}");
        }
    }

    #[test]
    fn every_type_code_the_checker_emits_is_registered() {
        // The checker writes its codes as literals; read them from the source
        // so an advisory code can't ship unregistered either.
        let src = include_str!("check.rs");
        let mut seen = 0;
        for part in src.split("code: \"").skip(1) {
            let code = &part[..part.find('"').unwrap()];
            if code.starts_with("type.") {
                seen += 1;
                let entry = lookup(code).unwrap_or_else(|| panic!("{code} unregistered"));
                assert_eq!(entry.source, Source::TypeCheck, "{code}");
            }
        }
        assert!(seen > 0, "found no type codes in check.rs");
    }

    #[test]
    fn every_lint_is_registered() {
        for k in LintKind::ALL {
            let code = lint_code(*k);
            let entry = lookup(&code).unwrap_or_else(|| panic!("{code} unregistered"));
            assert_eq!(entry.source, Source::Lint, "{code}");
        }
        let lints = CODES.iter().filter(|c| c.source == Source::Lint).count();
        assert_eq!(lints, LintKind::ALL.len(), "stale lint entries");
    }

    #[test]
    fn lint_codes_are_snake_case_from_the_kind() {
        assert_eq!(lint_code(LintKind::MutableDefault), "mutable_default");
        assert_eq!(lint_code(LintKind::Typo), "typo");
    }
}
