//! A6 §6.3 — Groq multipart field order + `verbose_json` parse tolerance
//! (Tier 3, QA-owned).
//!
//! QA-owned test-only file: no production edit, no governance edit, no
//! dependency manifest edit, NO socket, and only the repo's own `python -c`
//! oracle for the `int(seconds * 1000)` truncation parity (the same
//! cross-language pattern as `mimo_payload_parity.rs`).
//!
//! Vectors: the V1-verified form-field ORDER, the default-model fallback, the
//! `language` omission rule, and every documented tolerance of
//! `whisper_http._parse_verbose_json` — malformed word entries are skipped
//! silently, non-string `text` fails closed as `Unexpected`, and JSON
//! booleans are dropped (documented divergence §7.2, strictly safer than
//! Python's `isinstance(True, int)`).

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use wl_domain::groq_wire::{
    groq_transcription_fields, GROQ_DEFAULT_BASE_URL, GROQ_DEFAULT_MODEL, GROQ_ENGINE_ID,
    GROQ_MAX_RESPONSE_BYTES, GROQ_PROVIDER_ID, GROQ_TRANSCRIPTION_SUFFIX,
};
use wl_domain::response::{parse_verbose_json, ResponseShapeError};
use wl_domain::wire::MAX_RESPONSE_BYTES;

/// Repo root = `<root>/crates/wl-domain` → two levels up.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate must live under <root>/crates/<crate>")
        .to_path_buf()
}

/// Run a `python -c` script from the repo root and return trimmed stdout.
fn python_stdout(script: &str) -> String {
    let output = Command::new("python")
        .arg("-c")
        .arg(script)
        .current_dir(repo_root())
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .expect("python must be installed for the truncation-parity contract");
    assert!(
        output.status.success(),
        "python oracle failed (exit {:?})\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("python stdout must be UTF-8")
        .trim()
        .to_owned()
}

// --- constants ---------------------------------------------------------------

#[test]
fn groq_constants_match_the_python_whisper_http_values() {
    assert_eq!(GROQ_ENGINE_ID, "groq-whisper");
    assert_eq!(GROQ_PROVIDER_ID, "groq");
    assert_eq!(GROQ_DEFAULT_MODEL, "whisper-large-v3-turbo");
    assert_eq!(GROQ_DEFAULT_BASE_URL, "https://api.groq.com/openai/v1");
    assert_eq!(GROQ_TRANSCRIPTION_SUFFIX, "/audio/transcriptions");
    // The transcription cap is 4 MiB and DISTINCT from the chat route's
    // 16 MiB — mixing them up would silently widen the ASR read bound.
    assert_eq!(GROQ_MAX_RESPONSE_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_RESPONSE_BYTES, 16 * 1024 * 1024);
    assert_ne!(GROQ_MAX_RESPONSE_BYTES, MAX_RESPONSE_BYTES);
}

// --- field order -------------------------------------------------------------

#[test]
fn transcription_fields_keep_the_v1_wire_order() {
    let fields = groq_transcription_fields("whisper-1", "ar");
    assert_eq!(
        fields,
        [
            ("model".to_owned(), "whisper-1".to_owned()),
            ("response_format".to_owned(), "verbose_json".to_owned()),
            ("timestamp_granularities[]".to_owned(), "word".to_owned()),
            ("language".to_owned(), "ar".to_owned()),
        ],
        "field ORDER is part of the V1-verified vendor contract"
    );
    let names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "model",
            "response_format",
            "timestamp_granularities[]",
            "language"
        ]
    );
}

#[test]
fn blank_model_falls_back_to_the_registry_default_after_trimming() {
    for raw in ["", "   ", "\t \n"] {
        let fields = groq_transcription_fields(raw, "en");
        assert_eq!(
            fields[0],
            ("model".to_owned(), GROQ_DEFAULT_MODEL.to_owned()),
            "a blank model must fall back to {GROQ_DEFAULT_MODEL} (raw {raw:?})"
        );
    }
    // Whitespace around a REAL model is stripped, never echoed back.
    let fields = groq_transcription_fields("  whisper-large-v3  ", "en");
    assert_eq!(fields[0].1, "whisper-large-v3");
}

#[test]
fn language_is_omitted_entirely_when_it_maps_to_auto_detect() {
    // `groq_language` returns "" for `None`, an unknown language, and the
    // NO_TRANSLATION sentinel — the field must VANISH, not be sent empty.
    let fields = groq_transcription_fields("whisper-1", "");
    assert_eq!(
        fields.len(),
        3,
        "an empty language must omit the field entirely: {fields:?}"
    );
    assert!(
        fields.iter().all(|(name, _)| name != "language"),
        "the `language` part must be absent, got {fields:?}"
    );
    // A whitespace-only value is NOT empty in Python's `if language:` check,
    // so it rides the wire exactly as given (documented parity).
    let fields = groq_transcription_fields("whisper-1", " ");
    assert_eq!(
        fields
            .last()
            .map(|(name, value)| (name.as_str(), value.as_str())),
        Some(("language", " "))
    );
}

// --- parse_verbose_json ------------------------------------------------------

/// One `words[]` entry as the vendor sends it (SECONDS as JSON numbers).
fn word(start: f64, end: f64, token: &str) -> serde_json::Value {
    json!({"word": token, "start": start, "end": end})
}

#[test]
fn verbose_json_parses_text_and_word_millis_in_order() {
    let payload = json!({
        "text": "  hello world  ",
        "words": [
            word(0.0, 0.5, "hello"),
            word(0.5, 1.125, "world"),
        ],
    });
    let transcript = parse_verbose_json(&payload).expect("a well-formed body must parse");
    assert_eq!(transcript.text, "hello world", "`text` is trimmed");
    assert_eq!(
        transcript.words.len(),
        2,
        "order preserved, nothing dropped"
    );
    assert_eq!(transcript.words[0].start_ms, 0);
    assert_eq!(transcript.words[0].end_ms, 500);
    assert_eq!(transcript.words[0].text, "hello");
    assert_eq!(transcript.words[1].start_ms, 500);
    assert_eq!(transcript.words[1].end_ms, 1125);
    assert_eq!(transcript.words[1].text, "world");
}

#[test]
fn verbose_json_truncation_matches_python_int_of_times_1000() {
    // Dyadic values only: their decimal → double conversion is exact in BOTH
    // languages, so this pins the TRUNCATION semantics (toward zero) rather
    // than a parser's rounding behaviour.
    let samples: [f64; 5] = [0.001_953_125, -0.001_953_125, 1.125, 0.5, 2.0];
    let payload = json!({
        "text": "x",
        "words": samples
            .iter()
            .map(|value| word(*value, *value, "w"))
            .collect::<Vec<_>>(),
    });
    let transcript = parse_verbose_json(&payload).expect("well-formed body");
    let rust_millis: Vec<i64> = transcript
        .words
        .iter()
        .map(|entry| entry.start_ms)
        .collect();

    let script = format!("print(','.join(str(int(x * 1000)) for x in {samples:?}))");
    let python = python_stdout(&script);
    let python_millis: Vec<i64> = python
        .split(',')
        .map(|token| token.trim().parse::<i64>().expect("python emitted an i64"))
        .collect();

    assert_eq!(
        rust_millis, python_millis,
        "`int(seconds * 1000)` truncation drifted from Python"
    );
    assert_eq!(
        rust_millis,
        [1, -1, 1125, 500, 2000],
        "truncation toward zero on both sides — 0.001953125 s is 1 ms, never 2"
    );
}

#[test]
fn verbose_json_skips_every_malformed_word_entry_without_failing() {
    let payload = json!({
        "text": "kept",
        "words": [
            word(0.0, 0.5, "good"),
            7,                                  // not an object
            json!({"start": 0.0, "end": 0.5}),  // no `word`
            json!({"word": 5, "start": 0.0, "end": 0.5}), // non-str `word`
            json!({"word": "no-start", "end": 0.5}),
            json!({"word": "str-start", "start": "0.1", "end": 0.5}),
            json!({"word": "no-end", "start": 0.1}),
            json!({"word": "bool-start", "start": true, "end": 0.5}),
            word(1.0, 1.5, "also-good"),
            json!({"word": "null-end", "start": 0.1, "end": null}),
        ],
    });
    let transcript = parse_verbose_json(&payload).expect("a usable body must not fail");
    let kept: Vec<&str> = transcript
        .words
        .iter()
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(
        kept,
        ["good", "also-good"],
        "exactly the well-formed entries survive, in order"
    );
}

#[test]
fn verbose_json_with_no_words_container_yields_no_words() {
    let transcript = parse_verbose_json(&json!({"text": "only text"}))
        .expect("a body without `words` still parses");
    assert!(transcript.words.is_empty());
    assert_eq!(transcript.text, "only text");

    let transcript = parse_verbose_json(&json!({"text": "t", "words": "not-an-array"}))
        .expect("a non-array `words` container degrades to zero words");
    assert!(transcript.words.is_empty());
}

#[test]
fn verbose_json_fails_closed_on_a_non_string_text() {
    for payload in [
        json!({"text": 42, "words": []}),
        json!({"text": null, "words": []}),
        json!({"text": {"nested": "value"}, "words": []}),
        json!({"words": []}),           // missing `text`
        json!("a bare string body"),    // not an object at all
        json!(["array", "body"]),       // not an object at all
        json!({"text": {"nested": 1}}), // missing `text`
    ] {
        assert_eq!(
            parse_verbose_json(&payload),
            Err(ResponseShapeError::Unexpected),
            "a non-string `text` must be Unexpected, never a stringified body: {payload}"
        );
    }
}

#[test]
fn verbose_json_debug_never_reveals_the_transcript() {
    let payload = json!({"text": "SECRET-TRANSCRIPT", "words": [word(0.0, 1.0, "SECRET-WORD")]});
    let transcript = parse_verbose_json(&payload).expect("parses");
    let rendered = format!("{transcript:?}");
    assert!(
        !rendered.contains("SECRET-TRANSCRIPT"),
        "D11: VerboseTranscript's Debug leaked the transcript: {rendered}"
    );
    assert!(
        !rendered.contains("SECRET-WORD"),
        "D11: the word text must be redacted by WordSpan's Debug: {rendered}"
    );
    assert!(
        rendered.contains("<redacted>"),
        "the redaction marker must be visible: {rendered}"
    );
}
