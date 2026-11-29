//! MiMo ASR transcription-payload SHAPE parity (Tier 2, rust-rewrite-phase7).
//!
//! QA-owned test-only file: it edits no production source, no governance, and
//! performs no network I/O. The single source of truth for the wire shape is
//! the shipping Python artifact `llm_payloads.py::_mimo_transcription_payload`
//! (plan ruling R4), so this test calls BOTH implementations and demands
//! byte-identical compact JSON:
//!
//! * Rust `wl_domain::wire::mimo_transcription_payload` (in-process), and
//! * Python `llm_payloads._mimo_transcription_payload` (spawned `python -c`
//!   from the repo root — the same cross-language pattern as
//!   `wl-config-tool/tests/cross_writer.rs`).
//!
//! String equality on the compact serialisation pins the top-level key
//! ORDER (serde_json `preserve_order` vs Python dict insertion order), the
//! one-part `content` array, the Data-URL `data`, and — critically — the
//! ABSENCE of both the `format` key inside `input_audio` and any text prompt
//! part, because a missing key changes the compared string. The structural
//! assertions below restate those invariants explicitly so a future
//! refactor of the comparison itself cannot silently weaken them.

use std::path::{Path, PathBuf};
use std::process::Command;

use wl_domain::wire::{mimo_asr_language, mimo_transcription_payload, MIMO_DATA_URL_PREFIX};

/// Synthetic audio material — never a real recording or credential.
const AUDIO_B64: &str = "UklGRiQAAABXQVZF";
const MODEL: &str = "mimo-asr-test-model";

/// Repo root = `<root>/crates/wl-domain` → two levels up (same helper shape
/// as the cross-writer contract).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate must live under <root>/crates/<crate>")
        .to_path_buf()
}

/// Run `llm_payloads._mimo_transcription_payload` and return its compact
/// JSON text exactly as `json.dumps(..., separators=(',', ':'))` emitted it,
/// so it can be compared byte-for-byte with the Rust serialisation.
///
/// `target_language` mirrors the Python contract: a real string or `None`
/// (Python's `isinstance(x, str)` guard path).
fn python_mimo_payload(model: &str, audio_b64: &str, target_language: Option<&str>) -> String {
    let model_literal = serde_json::to_string(model).expect("model is a JSON string literal");
    let audio_literal = serde_json::to_string(audio_b64).expect("audio is a JSON string literal");
    let language_literal = match target_language {
        Some(language) => serde_json::to_string(language).expect("language is a JSON literal"),
        None => "None".to_owned(),
    };
    let script = format!(
        "import json, os, sys; \
         sys.path.insert(0, os.getcwd()); \
         import llm_payloads as p; \
         print(json.dumps(p._mimo_transcription_payload({model_literal}, {audio_literal}, \
         {language_literal}), ensure_ascii=False, separators=(',', ':')))"
    );
    let output = Command::new("python")
        .arg("-c")
        .arg(script)
        .current_dir(repo_root())
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .expect("python must be installed for the MiMo payload parity contract");
    assert!(
        output.status.success(),
        "python step failed (exit {:?})\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("python stdout must be UTF-8")
        .trim()
        .to_owned()
}

/// Object keys of a JSON object in serialised order (empty for non-objects).
fn keys_of(value: &serde_json::Value) -> Vec<&str> {
    value
        .as_object()
        .map(|object| object.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

#[test]
fn mimo_transcription_payload_matches_llm_payloads_py_shape() {
    // --- 1. Byte-identical shape (key order included) vs. the Python source.
    // `Français`/empty/non-string map to "auto" on BOTH sides (R4: only the
    // documented auto|zh|en values are ever emitted).
    for (target_language, expected_language) in [
        (Some("English"), "en"),
        (Some("  ENGLISH  "), "en"),
        (Some("Chinese"), "zh"),
        (Some("Français"), "auto"),
        (Some(""), "auto"),
        (None, "auto"),
    ] {
        let rust_payload = mimo_transcription_payload(MODEL, AUDIO_B64, target_language);
        let rust_json = serde_json::to_string(&rust_payload).expect("rust payload serialises");
        let python_json = python_mimo_payload(MODEL, AUDIO_B64, target_language);
        assert_eq!(
            rust_json, python_json,
            "MiMo payload drifted from llm_payloads.py for target_language={target_language:?}"
        );
        assert_eq!(
            mimo_asr_language(target_language),
            expected_language,
            "asr_options.language mapping drifted for target_language={target_language:?}"
        );
        assert!(
            rust_json.contains(&format!("\"{expected_language}\"")),
            "asr_options.language must be present in the wire payload"
        );
    }

    // --- 2. Structural invariants of the MiMo dialect (ruling R4), stated
    // explicitly so they survive any change to the comparison above.
    let payload = mimo_transcription_payload(MODEL, AUDIO_B64, Some("English"));

    let object = payload
        .as_object()
        .expect("payload must be a JSON object (model/messages/asr_options)");
    assert_eq!(
        object.keys().map(String::as_str).collect::<Vec<_>>(),
        ["model", "messages", "asr_options"],
        "top-level key order must match the Python dict exactly"
    );
    assert_eq!(payload["model"], MODEL, "model must pass through verbatim");

    let messages = payload["messages"]
        .as_array()
        .expect("messages must be an array");
    assert_eq!(messages.len(), 1, "exactly one message");
    assert_eq!(messages[0]["role"], "user", "single user message");

    let content = messages[0]["content"]
        .as_array()
        .expect("content must be an array of parts");
    assert_eq!(
        content.len(),
        1,
        "MiMo dialect has ONE input_audio part and NO text prompt part"
    );

    let part = &content[0];
    assert_eq!(
        keys_of(part),
        ["type", "input_audio"],
        "part must carry only type + input_audio"
    );
    assert_eq!(part["type"], "input_audio", "part type is input_audio");

    let input_audio = part["input_audio"]
        .as_object()
        .expect("input_audio must be an object");
    assert_eq!(
        input_audio.keys().map(String::as_str).collect::<Vec<_>>(),
        ["data"],
        "R4: input_audio carries ONLY `data` — a `format` key is forbidden"
    );
    assert!(
        input_audio.get("format").is_none(),
        "MiMo dialect must never send `format` (strict documented contract)"
    );
    let expected_data = format!("{MIMO_DATA_URL_PREFIX}{AUDIO_B64}");
    assert_eq!(
        input_audio["data"].as_str(),
        Some(expected_data.as_str()),
        "input_audio.data must be the audio/wav Data URL prefix + raw base64"
    );

    let asr_options = payload["asr_options"]
        .as_object()
        .expect("top-level asr_options object is required by the MiMo dialect");
    assert_eq!(
        asr_options.keys().map(String::as_str).collect::<Vec<_>>(),
        ["language"],
        "asr_options carries exactly `language`"
    );
    assert_eq!(payload["asr_options"]["language"], "en");
}
