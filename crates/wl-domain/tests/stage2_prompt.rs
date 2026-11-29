//! Stage-2 prompt byte-parity with the shipping Python artifact (Tier 2,
//! rust-rewrite-phase11).
//!
//! QA-owned test-only file: it edits no production source, no governance and
//! no dependency manifest, performs NO network I/O, and never opens `.env*`
//! (only the repo-root Python modules are imported, which is read-only).
//!
//! The single source of truth for the stage-2 prompt is the Python artifact
//! `llm_payloads._POST_PROCESS_PROMPT_TEMPLATE` formatted by
//! `llm_api.post_process_text` with `llm_api._translation_instruction`. This
//! test therefore SPAWNS the real Python implementation (same cross-language
//! pattern as `mimo_payload_parity.rs` and `wl-config-tool/tests/
//! cross_writer.rs`) and demands a byte-identical string for:
//!
//! * an empty target language (and the `None` / no-target path),
//! * the `NO_TRANSLATION` sentinel ("Original language", i.e. the UI's
//!   "no translation" selection) plus the literal label `No translation`,
//! * a real target language (`Arabic`).
//!
//! Both sides are compared through a lossless JSON round-trip
//! (`json.dumps(..., ensure_ascii=True)` on the Python side), so Windows
//! stdout encoding or newline translation can never fake or mask a drift.
//! The raw text deliberately embeds BOTH placeholder spellings and a line
//! break: substituted values must never be re-scanned for placeholders.

use std::path::{Path, PathBuf};
use std::process::Command;

use wl_domain::wire::{
    post_process_prompt, translation_instruction, NO_TRANSLATION, POST_PROCESS_PROMPT_TEMPLATE,
};

/// Synthetic raw transcript — never a real recording, user data or credential.
/// It embeds `{raw_text}`, `{translation_instruction}`, a literal newline and
/// a `%` sign to pin that substituted values are never re-formatted.
const RAW_TEXT: &str =
    "قال المتحدث: {raw_text} ثم {translation_instruction}\nوفسره بنسبة 4.5% قبل المراجعة.";

/// Repo root = `<root>/crates/wl-domain` → two levels up (same helper shape as
/// the sibling parity contracts).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate must live under <root>/crates/<crate>")
        .to_path_buf()
}

/// Spawn `python -c <script>` from the repo root and return its stdout decoded
/// as a JSON string. `python` is already a workspace test prerequisite (see
/// `mimo_payload_parity.rs`), so no new runtime dependency is introduced.
fn python_json_string(script: &str, args: &[&str]) -> String {
    let mut command = Command::new("python");
    command
        .arg("-c")
        .arg(script)
        .current_dir(repo_root())
        .env("PYTHONIOENCODING", "utf-8");
    for arg in args {
        command.arg(arg);
    }
    let output = command
        .output()
        .expect("python must be installed for the stage-2 prompt parity contract");
    assert!(
        output.status.success(),
        "python step failed (exit {:?})\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("python stdout must be UTF-8");
    serde_json::from_str::<String>(&stdout).unwrap_or_else(|error| {
        panic!("python must emit a JSON string literal: {error}\nstdout: {stdout}")
    })
}

/// The REAL Python stage-2 prompt: `_POST_PROCESS_PROMPT_TEMPLATE.format`
/// with `llm_api._translation_instruction(target_language)`. `None` is passed
/// as a missing argv entry so Python sees `None`, exactly like the Rust
/// `Option<&str>` path.
fn python_post_process_prompt(raw_text: &str, target_language: Option<&str>) -> String {
    const SCRIPT: &str = r#"
import json, os, sys
sys.path.insert(0, os.getcwd())
from llm_payloads import _POST_PROCESS_PROMPT_TEMPLATE
from llm_api import _translation_instruction
raw = sys.argv[1]
target = sys.argv[2] if len(sys.argv) > 2 else None
sys.stdout.write(json.dumps(
    _POST_PROCESS_PROMPT_TEMPLATE.format(
        translation_instruction=_translation_instruction(target),
        raw_text=raw,
    ),
    ensure_ascii=True,
))
"#;
    let mut args = vec![raw_text];
    if let Some(language) = target_language {
        args.push(language);
    }
    python_json_string(SCRIPT, &args)
}

/// The VERBATIM Python template source, JSON-encoded for a lossless handoff.
fn python_post_process_template() -> String {
    const SCRIPT: &str = r#"
import json, os, sys
sys.path.insert(0, os.getcwd())
from llm_payloads import _POST_PROCESS_PROMPT_TEMPLATE
sys.stdout.write(json.dumps(_POST_PROCESS_PROMPT_TEMPLATE, ensure_ascii=True))
"#;
    python_json_string(SCRIPT, &[])
}

/// A precise drift signature for the QA receipt: first differing BYTE plus a
/// short lossy context window from each side and the total lengths.
fn first_diff(expected: &str, actual: &str) -> String {
    let expected_bytes = expected.as_bytes();
    let actual_bytes = actual.as_bytes();
    let shared = expected_bytes.len().min(actual_bytes.len());
    let mut index = 0;
    while index < shared && expected_bytes[index] == actual_bytes[index] {
        index += 1;
    }
    if index == shared && expected_bytes.len() == actual_bytes.len() {
        return "no byte difference".to_string();
    }
    let window = |bytes: &[u8]| {
        let start = index.saturating_sub(12);
        let end = (index + 12).min(bytes.len());
        String::from_utf8_lossy(&bytes[start..end]).into_owned()
    };
    let byte_at = |bytes: &[u8]| match bytes.get(index) {
        Some(byte) => format!("0x{byte:02x}"),
        None => "<eof>".to_string(),
    };
    format!(
        "first differing byte at index {index}: python={} rust={} | python len {} vs rust len {} | python…{:?}… rust…{:?}…",
        byte_at(expected_bytes),
        byte_at(actual_bytes),
        expected_bytes.len(),
        actual_bytes.len(),
        window(expected_bytes),
        window(actual_bytes),
    )
}

/// 1. Byte-identical prompt vs. the real Python `str.format` pipeline for the
///    empty target, the no-translation selection and `Arabic`.
#[test]
fn post_process_prompt_is_byte_identical_to_python_llm_payloads_format() {
    let cases: [(Option<&str>, &str); 5] = [
        (None, "no target language (None)"),
        (Some(""), "empty target language"),
        (
            Some(NO_TRANSLATION),
            "NO_TRANSLATION sentinel (the UI's no-translation selection)",
        ),
        (Some("No translation"), "literal 'No translation' label"),
        (Some("Arabic"), "Arabic"),
    ];

    for (target_language, label) in cases {
        let expected = python_post_process_prompt(RAW_TEXT, target_language);
        let actual = post_process_prompt(RAW_TEXT, target_language);
        assert_eq!(
            actual, expected,
            "stage-2 prompt drifted from llm_payloads._POST_PROCESS_PROMPT_TEMPLATE for {label} ({target_language:?}): {}",
            first_diff(&expected, &actual)
        );

        // Structural pins that survive a change to the comparison itself.
        let instruction = translation_instruction(target_language);
        assert_eq!(
            actual.matches(&instruction).count(),
            1,
            "the translation instruction must appear exactly once for {label}"
        );
        assert_eq!(
            actual.matches(RAW_TEXT).count(),
            1,
            "the raw text must be substituted exactly once and never re-scanned for {label}"
        );
        let expects_translation = target_language
            .map(|language| {
                let trimmed = language.trim();
                !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(NO_TRANSLATION)
            })
            .unwrap_or(false);
        if expects_translation {
            let named = format!(
                "ترجم المخرج النهائي إلى اللغة '{}'.",
                target_language.unwrap_or_default().trim()
            );
            assert_eq!(
                instruction, named,
                "named-language instruction drifted for {label}"
            );
            assert!(
                actual.contains(&named),
                "the named-language branch must be selected for {label}"
            );
        } else {
            assert_eq!(
                instruction, "لا تترجم النص؛ أخرجه في لغة المتحدث الأصلية كما هي.",
                "no-translation instruction drifted for {label}"
            );
            assert!(
                actual.contains("لا تترجم"),
                "the no-translation branch must be selected for {label}"
            );
        }
    }
}

/// 3. Negative control: the byte comparison must be SENSITIVE (not vacuous).
///    If the two sides were pinned to the same constant, or if the helper could
///    not locate a drift, this would still pass — so it must not.
#[test]
fn byte_comparison_detects_prompt_drift() {
    let arabic = python_post_process_prompt(RAW_TEXT, Some("Arabic"));
    let no_translation = python_post_process_prompt(RAW_TEXT, Some(NO_TRANSLATION));
    assert_ne!(
        arabic, no_translation,
        "the Python pipeline must actually vary with the target language"
    );
    let signature = first_diff(&no_translation, &arabic);
    assert!(
        signature.starts_with("first differing byte at index "),
        "the drift signature must localise a real difference: {signature}"
    );
    assert_ne!(
        post_process_prompt(RAW_TEXT, Some("Arabic")),
        no_translation,
        "the Rust prompt for Arabic must differ from the no-translation prompt"
    );
    // Substituted values are inserted verbatim: no escaping, no reflow.
    assert!(
        arabic.contains(RAW_TEXT),
        "raw text passes through verbatim"
    );
    // The RAW TEXT itself embeds both placeholder spellings (see RAW_TEXT), so
    // only the TEMPLATE-level occurrences may be gone — proving the fill is
    // one-directional and substituted data is never re-scanned.
    assert!(
        !arabic.contains("\n        4. {translation_instruction}"),
        "the instruction placeholder must be fully substituted"
    );
    assert!(
        !arabic.contains("\n        {raw_text}\n"),
        "the raw-text placeholder must be fully substituted"
    );
}

/// 2. The Rust `POST_PROCESS_PROMPT_TEMPLATE` constant itself must stay
///    VERBATIM to `llm_payloads._POST_PROCESS_PROMPT_TEMPLATE`, so a reflow of
///    the 8-space indents or of the closing `---` fence cannot slip through the
///    substitution above (the substitution would still match on both sides only
///    if the shared skeleton is compared literally).
#[test]
fn post_process_prompt_template_is_byte_identical_to_python_source() {
    let expected = python_post_process_template();
    assert_eq!(
        POST_PROCESS_PROMPT_TEMPLATE,
        expected,
        "Rust POST_PROCESS_PROMPT_TEMPLATE drifted from llm_payloads.py: {}",
        first_diff(&expected, POST_PROCESS_PROMPT_TEMPLATE)
    );
    // The two placeholders that `post_process_prompt` fills must exist.
    assert_eq!(
        POST_PROCESS_PROMPT_TEMPLATE
            .matches("{translation_instruction}")
            .count(),
        1
    );
    assert_eq!(
        POST_PROCESS_PROMPT_TEMPLATE.matches("{raw_text}").count(),
        1
    );
}
