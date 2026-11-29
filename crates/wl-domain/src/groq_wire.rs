//! Groq `POST /audio/transcriptions` wire constants — Python
//! `whisper_http.py` parity (plan rust-rewrite-phase13-chunked, step 13.1).
//!
//! WHY: the multipart transcription route has its OWN response cap (4 MiB)
//! distinct from the chat route's 16 MiB `wire::MAX_RESPONSE_BYTES`, and the
//! form-field order is part of the V1-verified vendor contract. Keeping the
//! constants and the field builder here preserves the domain/transport split:
//! this module performs NO I/O, NO sockets, and NO logging (plan binding).

/// Python `whisper_http.ENGINE_ID` — the resolved engine id, NOT the
/// registry provider id (`"groq"`); they are different strings on purpose.
pub const GROQ_ENGINE_ID: &str = "groq-whisper";

/// Registry provider id whose endpoint serves the dedicated ASR route
/// (Python `providers.resolve_base_url("groq")`).
pub const GROQ_PROVIDER_ID: &str = "groq";

/// Python `whisper_http.DEFAULT_MODEL` — A3 R2 registry constant (V1
/// verified); used when no `chunked_asr_model` is configured.
pub const GROQ_DEFAULT_MODEL: &str = "whisper-large-v3-turbo";

/// Python `whisper_http.DEFAULT_BASE_URL` — the Groq registry endpoint, and
/// the empty-base fallback for the transcription route.
pub const GROQ_DEFAULT_BASE_URL: &str = "https://api.groq.com/openai/v1";

/// Python `whisper_http.MAX_RESPONSE_BYTES` — the transcription response cap
/// is 4 MiB, DISTINCT from [`crate::wire::MAX_RESPONSE_BYTES`] (16 MiB) which
/// only governs the chat-completions route.
pub const GROQ_MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Path suffix appended to the validated base URL for the transcription
/// route (Python `_endpoint(base_url, "/audio/transcriptions")`).
pub const GROQ_TRANSCRIPTION_SUFFIX: &str = "/audio/transcriptions";

/// Ordered `multipart/form-data` text parts for ONE transcription request —
/// byte-order parity with Python `whisper_http.transcribe_wav`:
/// `model` (trimmed, registry default when blank), `response_format`,
/// `timestamp_granularities[]`, then `language` ONLY when non-empty.
///
/// `model` resolution mirrors `(model or DEFAULT_MODEL).strip() or
/// DEFAULT_MODEL`: a blank or whitespace-only value falls back to
/// [`GROQ_DEFAULT_MODEL`]. `language` is an already-mapped ISO-639-1 code or
/// `""` (auto-detect), and Python's truthiness check is `!is_empty()` here —
/// no trim, so a whitespace value would be sent exactly like Python sends it.
pub fn groq_transcription_fields(model: &str, language: &str) -> Vec<(String, String)> {
    let trimmed = model.trim();
    let model = if trimmed.is_empty() {
        GROQ_DEFAULT_MODEL
    } else {
        trimmed
    };
    let mut fields = vec![
        ("model".to_owned(), model.to_owned()),
        ("response_format".to_owned(), "verbose_json".to_owned()),
        ("timestamp_granularities[]".to_owned(), "word".to_owned()),
    ];
    if !language.is_empty() {
        fields.push(("language".to_owned(), language.to_owned()));
    }
    fields
}
