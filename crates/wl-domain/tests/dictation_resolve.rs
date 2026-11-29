//! A6 §6.1 — pure chunked-engine resolution leaves (Tier 3, QA-owned).
//!
//! QA-owned test-only file: it edits no production source, no governance, no
//! dependency manifest, opens no socket, spawns no process, and never reads
//! `.env*`. Everything here is a pure-function table over the domain leaves
//! `resolve_chunked_engine`, `min_segment_seconds`, `quota_engine_id`, and
//! `trim_word_timings`.
//!
//! The oracle is Python `dictation_types.resolve_chunked_engine` /
//! `min_segment_seconds` / the D6 quota id rule / `vad_segmenter
//! .trim_word_timings`, restated as explicit rows below so a refactor that
//! silently rewrites the resolution rule fails here first.

use serde_json::{Map, Value};
use wl_domain::dictation::{min_segment_seconds, quota_engine_id, resolve_chunked_engine};
use wl_domain::{trim_word_timings, WordSpan};

/// Build a resolution config from ordered key/value pairs.
fn config(pairs: &[(&str, Value)]) -> Map<String, Value> {
    let mut map = Map::new();
    for (key, value) in pairs {
        map.insert((*key).to_owned(), value.clone());
    }
    map
}

// --- resolve_chunked_engine --------------------------------------------------

#[test]
fn stored_engine_passes_through_when_it_is_groq_or_a_known_preset() {
    for stored in [
        "groq-whisper",
        "  groq-whisper  ",
        "openai",
        " google-gemini ",
        "xiaomi-mimo",
        "custom",
        "ollama-local",
    ] {
        let map = config(&[("chunked_engine", Value::String(stored.to_owned()))]);
        assert_eq!(
            resolve_chunked_engine(&map),
            stored.trim(),
            "a stored RESOLVED engine id must pass through verbatim (trimmed): {stored:?}"
        );
    }
}

#[test]
fn stored_engine_takes_precedence_over_the_provider_key() {
    let map = config(&[
        ("chunked_engine", Value::String("groq-whisper".to_owned())),
        ("provider", Value::String("openai".to_owned())),
    ]);
    assert_eq!(
        resolve_chunked_engine(&map),
        "groq-whisper",
        "the stored engine id wins; the provider key is only the fallback"
    );
}

#[test]
fn empty_non_string_and_garbage_engine_inherit_the_provider() {
    let cases = [
        (config(&[]), "custom"),
        // Absent `provider` → Python `resolve_provider_id(None)` → `custom`.
        (
            config(&[("chunked_engine", Value::String("".to_owned()))]),
            "custom",
        ),
        (
            config(&[("chunked_engine", Value::String("   ".to_owned()))]),
            "custom",
        ),
        (
            config(&[
                ("chunked_engine", Value::String("".to_owned())),
                ("provider", Value::String("groq".to_owned())),
            ]),
            "groq",
        ),
        (
            config(&[
                (
                    "chunked_engine",
                    Value::String("not-a-real-engine".to_owned()),
                ),
                ("provider", Value::String("groq".to_owned())),
            ]),
            "groq",
        ),
        (
            config(&[
                ("chunked_engine", Value::String(" x ".to_owned())),
                ("provider", Value::String("openai".to_owned())),
            ]),
            "openai",
        ),
        // Non-string stored values (number / bool / null / object / array)
        // must fall through to `provider` exactly like Python's `isinstance`
        // guard — never a panic, never a stringify of the value.
        (config(&[("chunked_engine", Value::from(7_i64))]), "custom"),
        (config(&[("chunked_engine", Value::Bool(true))]), "custom"),
        (
            config(&[
                ("chunked_engine", Value::Null),
                ("provider", Value::String("mistral".to_owned())),
            ]),
            "mistral",
        ),
        (
            config(&[
                ("chunked_engine", json_object(&[("k", Value::from(1_i64))])),
                ("provider", Value::String("deepseek".to_owned())),
            ]),
            "deepseek",
        ),
        (
            config(&[
                (
                    "chunked_engine",
                    Value::Array(vec![Value::String("openai".to_owned())]),
                ),
                ("provider", Value::String("custom".to_owned())),
            ]),
            "custom",
        ),
        // Unknown provider fallback: Python M1/M2/M3 → `custom`.
        (
            config(&[
                ("chunked_engine", Value::String("whatever".to_owned())),
                ("provider", Value::String("not-a-preset".to_owned())),
            ]),
            "custom",
        ),
        (
            config(&[("provider", Value::String("  openai  ".to_owned()))]),
            "openai",
        ),
        (
            config(&[("provider", Value::String("nope".to_owned()))]),
            "custom",
        ),
    ];
    for (map, expected) in cases {
        assert_eq!(
            resolve_chunked_engine(&map),
            expected,
            "resolution must be total and provider-inheriting for {map:?}"
        );
    }
}

/// Small `json_object` helper (the `json!` macro cannot be imported here
/// because the domain re-exports only `Map`/`Value`, not the macro).
fn json_object(entries: &[(&str, Value)]) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert((*key).to_owned(), value.clone());
    }
    Value::Object(map)
}

// --- min_segment_seconds -----------------------------------------------------

#[test]
fn min_segment_seconds_reads_the_d5_table_and_defaults_to_zero() {
    assert_eq!(min_segment_seconds(Some("groq-whisper")), 10.0);
    assert_eq!(min_segment_seconds(Some("google-gemini")), 20.0);
    assert_eq!(min_segment_seconds(Some("xiaomi-mimo")), 5.0);
    // Unknown / absent ids are `0.0`, never a panic (N1 `.get(..., 0.0)`).
    assert_eq!(min_segment_seconds(Some("openai")), 0.0);
    assert_eq!(min_segment_seconds(Some("")), 0.0);
    assert_eq!(min_segment_seconds(None), 0.0);
}

// --- quota_engine_id ---------------------------------------------------------

#[test]
fn quota_engine_id_keeps_groq_verbatim_and_prefixes_everything_else() {
    assert_eq!(quota_engine_id("groq-whisper", "openai"), "groq-whisper");
    assert_eq!(quota_engine_id("groq-whisper", ""), "groq-whisper");
    assert_eq!(
        quota_engine_id("xiaomi-mimo", "xiaomi-mimo"),
        "chat:xiaomi-mimo"
    );
    // Python `chunked_engine or provider_id` truthiness: EMPTY falls back to
    // the provider, whitespace does NOT (it is truthy in Python too).
    assert_eq!(quota_engine_id("", "openai"), "chat:openai");
    assert_eq!(quota_engine_id(" ", "openai"), "chat: ");
    assert_eq!(quota_engine_id("", ""), "chat:");
}

// --- trim_word_timings -------------------------------------------------------

fn word(start_ms: i64, end_ms: i64, text: &str) -> WordSpan {
    WordSpan {
        start_ms,
        end_ms,
        text: text.to_owned(),
    }
}

#[test]
fn trim_word_timings_keeps_midpoints_on_both_inclusive_bounds() {
    // Midpoints (seconds): 0.1, 0.5, 0.7 for the three words below.
    let words = [
        word(0, 200, "first"),
        word(400, 600, "second"),
        word(600, 800, "third"),
    ];
    let kept = trim_word_timings(&words, 0.0, 0.1, 0.5);
    assert_eq!(
        kept,
        [words[0].clone(), words[1].clone()],
        "midpoint == speech_start_s and midpoint == speech_end_s are BOTH kept \
         (inclusive bounds); the word past speech_end_s is dropped"
    );
}

#[test]
fn trim_word_timings_drops_words_outside_the_span_including_before_it() {
    let words = [
        word(0, 100, "before"),
        word(100, 300, "inside"),
        word(900, 1100, "after"),
    ];
    let kept = trim_word_timings(&words, 0.0, 0.2, 0.5);
    assert_eq!(
        kept,
        [words[1].clone()],
        "only the word whose midpoint falls inside [speech_start_s, speech_end_s] survives"
    );
}

#[test]
fn trim_word_timings_applies_the_unit_offset_before_the_span_test() {
    let words = [word(0, 200, "shifted")];
    // midpoint 0.1 s, offset +1.0 s → 1.1 s.
    let kept = trim_word_timings(&words, 1.0, 1.1, 1.5);
    assert_eq!(
        kept,
        [words[0].clone()],
        "the offset is added to the midpoint before the inclusive bounds test"
    );
    // The SAME word without the offset is outside a 1.1..1.5 span.
    let dropped = trim_word_timings(&words, 0.0, 1.1, 1.5);
    assert!(
        dropped.is_empty(),
        "an omitted offset must not keep a word that sits before the span"
    );
    // With a huge offset the same word leaves the span entirely.
    let shifted_out = trim_word_timings(&words, 10.0, 1.1, 1.5);
    assert!(
        shifted_out.is_empty(),
        "an offset must be able to push a word OUT of the span"
    );
}

#[test]
fn trim_word_timings_preserves_order_and_never_fabricates_entries() {
    let words = [
        word(0, 200, "a"),
        word(200, 400, "b"),
        word(400, 600, "c"),
        word(600, 800, "d"),
    ];
    let kept = trim_word_timings(&words, 0.0, 0.0, 1.0);
    assert_eq!(kept.len(), 4, "every word inside the span survives");
    let texts: Vec<&str> = kept.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(texts, ["a", "b", "c", "d"], "order is preserved");
    let partial = trim_word_timings(&words, 0.0, 0.0, 0.35);
    let partial_texts: Vec<&str> = partial.iter().map(|entry| entry.text.as_str()).collect();
    // NB: the upper bound is deliberately 0.35, not 0.3 — this function does
    // FLOAT-exact parity with Python's `(start_ms/1000.0 + end_ms/1000.0) /
    // 2.0`, where (0.2 + 0.4) / 2.0 == 0.30000000000000004 > 0.3. Python
    // would drop that word at an exact 0.3 too, so pinning 0.3 here would
    // pin a float artefact, not the rule.
    assert_eq!(
        partial_texts,
        ["a", "b"],
        "a partial trim keeps a SUBSET in order — no reordering, no duplicates, no invention"
    );
}
