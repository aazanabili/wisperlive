//! Provider response-shape parsers — Python `llm_api._completion_text` and
//! `whisper_http._parse_verbose_json` parity (plan rust-rewrite-phase13-
//! chunked, step 13.1).
//!
//! WHY: a provider response is UNTRUSTED input, so decoding happens once,
//! strictly, and with a string-free error vocabulary — a parse failure can
//! never echo a provider body back to a caller, a log, or the UI (D11).
//! Pure: no I/O, no sockets, no logging (plan binding).
//!
//! D11: [`VerboseTranscript`]'s `text` is transcript-bearing and carries a
//! MANUAL `Debug` that prints `<redacted>`; word text is redacted by
//! [`crate::dictation::WordSpan`]'s own `Debug`.

use std::fmt;

use serde_json::Value;

use crate::dictation::WordSpan;

/// Why a response body did not match the expected shape. Deliberately
/// string-free: no provider-supplied text, URL, or body bytes can travel
/// through this error (Python `LLMError("…unexpected…")` /
/// `LLMError("…empty completion.")` class parity).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseShapeError {
    /// The body was not the documented shape (missing keys, wrong types).
    Unexpected,
    /// The shape was right but the payload carried no usable text.
    Empty,
}

impl fmt::Display for ResponseShapeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            ResponseShapeError::Unexpected => "The provider returned an unexpected response.",
            ResponseShapeError::Empty => "The provider returned an empty completion.",
        })
    }
}

impl std::error::Error for ResponseShapeError {}

/// `choices[0].message.content` of a chat-completion body, trimmed (Python
/// `llm_api._completion_text`):
///
/// * a string → trimmed; blank → [`ResponseShapeError::Empty`];
/// * an array → the `text` parts of its OBJECT entries joined, then trimmed
///   (blank → [`ResponseShapeError::Empty`]);
/// * anything else (missing key, wrong nesting, a scalar) →
///   [`ResponseShapeError::Unexpected`].
///
/// Every step is total: a malformed body yields a typed error, never a panic.
pub fn completion_text(payload: &Value) -> Result<String, ResponseShapeError> {
    let content = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(Value::as_object)
        .and_then(|choice| choice.get("message"))
        .and_then(Value::as_object)
        .and_then(|message| message.get("content"))
        .ok_or(ResponseShapeError::Unexpected)?;
    let joined = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.as_object())
            .filter_map(|part| part.get("text"))
            .filter_map(Value::as_str)
            .collect::<String>(),
        _ => return Err(ResponseShapeError::Unexpected),
    };
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        return Err(ResponseShapeError::Empty);
    }
    Ok(trimmed.to_owned())
}

/// Parsed `verbose_json` transcription result. `text` is transcript-bearing
/// (D11: hidden from every `Debug`); word timings are [`WordSpan`]s already
/// converted to MILLISECONDS.
#[derive(Clone, PartialEq, Eq)]
pub struct VerboseTranscript {
    /// Vendor transcript, trimmed — NEVER printed by `{:?}` (D11).
    pub text: String,
    /// Vendor word timings in milliseconds, malformed entries already dropped.
    pub words: Vec<WordSpan>,
}

impl fmt::Debug for VerboseTranscript {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VerboseTranscript")
            .field("text", &"<redacted>")
            .field("words", &self.words)
            .finish()
    }
}

/// `verbose_json` → [`VerboseTranscript`] (Python `whisper_http
/// ._parse_verbose_json`):
///
/// * `text` must be a string (trimmed) — anything else is
///   [`ResponseShapeError::Unexpected`];
/// * `words[]` entries with a string `word` and numeric `start`/`end`
///   (vendor SECONDS) become [`WordSpan`]s via `int(seconds * 1000)`
///   truncation parity; malformed entries are SILENTLY SKIPPED, and a
///   non-object `words` container yields no words at all.
///
/// Deliberate divergence (proposal §7.2): Python accepts `bool` as a number
/// because `isinstance(True, int)` — Rust drops bool timings, which is
/// strictly safer and never occurs in a real vendor payload.
pub fn parse_verbose_json(payload: &Value) -> Result<VerboseTranscript, ResponseShapeError> {
    let fields = payload.as_object().ok_or(ResponseShapeError::Unexpected)?;
    let text = fields
        .get("text")
        .and_then(Value::as_str)
        .ok_or(ResponseShapeError::Unexpected)?;
    let words = fields
        .get("words")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |entries| {
            entries
                .iter()
                .filter_map(parse_word_entry)
                .collect::<Vec<_>>()
        });
    Ok(VerboseTranscript {
        text: text.trim().to_owned(),
        words,
    })
}

/// One `words[]` entry → [`WordSpan`], or `None` when the entry is not an
/// object or lacks a string `word` / numeric `start` / numeric `end`
/// (Python skips these identically — never guessed, never fabricated).
fn parse_word_entry(entry: &Value) -> Option<WordSpan> {
    let fields = entry.as_object()?;
    let token = fields.get("word").and_then(Value::as_str)?;
    let start = seconds_to_millis(fields.get("start")?)?;
    let end = seconds_to_millis(fields.get("end")?)?;
    Some(WordSpan {
        start_ms: start,
        end_ms: end,
        text: token.to_owned(),
    })
}

/// Vendor SECONDS → milliseconds with Python `int(x * 1000)` truncation
/// parity (Rust's `as` cast truncates toward zero, exactly like `int()` on a
/// finite value). `None` for non-numbers — including JSON booleans, which
/// Python's `isinstance` check would wrongly accept.
fn seconds_to_millis(value: &Value) -> Option<i64> {
    let seconds = value.as_f64()?;
    Some((seconds * 1000.0) as i64)
}
