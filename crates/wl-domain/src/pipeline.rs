//! Two-stage transcript finishing — Python `llm_api.process_audio` and
//! `chunked_engine._cleanup` parity (plan rust-rewrite-phase10-pipeline).
//!
//! WHY: stage 1 (transcription) and stage 2 (cleanup/translation) are
//! separate billable calls, and the raw stage-1 transcript is a distorted
//! artifact the user never asked to receive (ARCHITECTURE_LOCK A1). This
//! module owns the ONLY legal finish policy: `off` hands back the stage-1
//! text verbatim, `cloud` and `local-ollama` delegate to the injected
//! stage-2 call and propagate its error untouched, and any other mode fails
//! closed instead of degrading to raw text. The module performs NO I/O, NO
//! retries, and NO logging — the transcript never reaches a sink (plan
//! binding "do not log the transcript").

use std::fmt;

/// Unsupported cleanup mode (Python `chunked_engine._cleanup` raises
/// `EngineUnavailableError(engine_id="cleanup", reason=...)` before touching
/// any provider). Carries the mode tag ONLY — never the transcript, the
/// prompt, or provider bytes (error hygiene: diagnostics stay leak-free).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownCleanupMode {
    mode: String,
}

impl UnknownCleanupMode {
    pub fn new(mode: impl Into<String>) -> Self {
        Self { mode: mode.into() }
    }

    /// The rejected config tag (e.g. `"nope"`), never transcript text.
    pub fn mode(&self) -> &str {
        &self.mode
    }
}

/// Maximum raw tag length rendered verbatim by [`UnknownCleanupMode`]'s
/// `Display`; longer tags are replaced by their length only.
const MAX_DISPLAY_MODE_LEN: usize = 32;

/// Render the stored tag safely for user-visible diagnostics: only ASCII
/// letters, digits, `_`, and `-` within [`MAX_DISPLAY_MODE_LEN`] bytes are
/// echoed back; anything else (control bytes, RTL overrides, oversized
/// payloads) degrades to a length, never the raw bytes.
fn safe_mode_tag(mode: &str) -> String {
    let is_plain = !mode.is_empty()
        && mode.len() <= MAX_DISPLAY_MODE_LEN
        && mode
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if is_plain {
        mode.to_owned()
    } else {
        format!("<{} bytes>", mode.len())
    }
}

impl fmt::Display for UnknownCleanupMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "cleanup mode is not available yet; choose Cloud cleanup in Settings (reason: {})",
            safe_mode_tag(&self.mode)
        )
    }
}

impl std::error::Error for UnknownCleanupMode {}

/// Finish a stage-1 transcript under the session cleanup policy (Python
/// `llm_api.process_audio` + `chunked_engine._cleanup`; plan binding: a
/// stage-2 failure NEVER returns the raw transcript as success).
///
/// * `"off"` — the stage-1 text IS the product; `stage2` is never invoked.
/// * `"cloud"` / `"local-ollama"` — delegate to `stage2`; its `Ok` text is
///   returned as-is and its `Err` is returned verbatim (no fallback, no
///   retry, no logging of `raw`).
/// * anything else — fail closed with [`UnknownCleanupMode`], never raw text.
///
/// The caller injects stage 2 so this module stays pure: target language,
/// provider endpoint, and model selection live in the closure's captured
/// config, mirroring Python's `post_process_text(...)` call site.
pub fn finish_transcript<E>(
    cleanup_mode: &str,
    raw: &str,
    stage2: impl FnOnce(&str) -> Result<String, E>,
) -> Result<String, E>
where
    E: From<UnknownCleanupMode>,
{
    match cleanup_mode {
        // Python `_cleanup`: "off" is raw — stage 2 must not run at all.
        "off" => Ok(raw.to_owned()),
        // Python `process_audio` / `_cleanup`: success and failure both come
        // from stage 2; an Err propagates so raw can never surface as Ok.
        "cloud" | "local-ollama" => stage2(raw),
        // Python raises EngineUnavailableError — unknown is an error, NOT
        // raw text and NOT a silent cloud/ollama fallback (D6).
        other => Err(UnknownCleanupMode::new(other).into()),
    }
}
