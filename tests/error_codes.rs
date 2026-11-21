//! Generates `ERROR_CODES.md` from the diagnostic registry
//! (`rust_p2w::codes`) and fails if the committed file has drifted.
//!
//! Regenerate with `P2W_BLESS=1 cargo test --test error_codes`.

use rust_p2w::codes::{CODES, Layer, Source};

fn layer_text(l: Layer) -> String {
    match l {
        Layer::Python(name) => format!("`{name}` (as CPython)"),
        Layer::Refusal => "subset refusal (CPython accepts)".to_string(),
        Layer::P2w => "p2w only".to_string(),
        Layer::Internal => "internal (a bug, not a mistake)".to_string(),
    }
}

fn message_for(code: &str) -> String {
    rust_p2w::messages::ALL
        .iter()
        .find(|m| m.key == code)
        .map(|m| format!("`{}`", m.text.replace('|', "\\|")))
        .unwrap_or_default()
}

fn render() -> String {
    let mut out = String::from(
        "# Diagnostic codes\n\n\
         Generated from `src/codes.rs` by `P2W_BLESS=1 cargo test --test error_codes`. \
         Do not edit by hand.\n\n\
         Every diagnostic p2w emits has a stable string **code** (the identity: what the IDE, \
         the kid messages, evidence and the error corpus key on) and a stable **number** (a \
         compact form, for a microcontroller printing `E101` for the host to expand). Both are \
         append-only: once shipped, neither changes nor is reused.\n\n\
         The **layer** says how a diagnostic relates to CPython, which is what makes codes \
         shareable with other Python-subset tools: a `Python` code means the exception CPython \
         raises for the same program, a refusal is valid Python this subset doesn't run, and \
         `p2w only` covers its own checks and teaching warnings.\n\n\
         `p2w check` reports each diagnostic with `source`, `code` and `number`.\n",
    );
    let sections = [
        (
            Source::Family,
            "Error families (compile errors without a more specific code)",
        ),
        (Source::Runtime, "Runtime messages (`src/messages.rs`)"),
        (Source::TypeCheck, "Type-checker codes (`src/check.rs`)"),
        (Source::Lint, "Teaching lints (warnings, never gates)"),
    ];
    for (source, title) in sections {
        out.push_str(&format!("\n## {title}\n\n"));
        if source == Source::Runtime {
            out.push_str("| number | code | layer | message |\n|---|---|---|---|\n");
        } else {
            out.push_str("| number | code | layer |\n|---|---|---|\n");
        }
        for c in CODES.iter().filter(|c| c.source == source) {
            if source == Source::Runtime {
                out.push_str(&format!(
                    "| {} | `{}` | {} | {} |\n",
                    c.number,
                    c.code,
                    layer_text(c.layer),
                    message_for(c.code)
                ));
            } else {
                out.push_str(&format!(
                    "| {} | `{}` | {} |\n",
                    c.number,
                    c.code,
                    layer_text(c.layer)
                ));
            }
        }
    }
    out
}

#[test]
fn error_codes_doc_is_current() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ERROR_CODES.md");
    let want = render();
    if std::env::var("P2W_BLESS").is_ok() {
        std::fs::write(&path, &want).expect("write ERROR_CODES.md");
        return;
    }
    let have = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        have == want,
        "ERROR_CODES.md is stale. Regenerate with `P2W_BLESS=1 cargo test --test error_codes`."
    );
}
