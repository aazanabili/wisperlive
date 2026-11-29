//! Chunked dictation engine — Python `chunked_engine.py` parity (plan
//! rust-rewrite-phase13-chunked, step 13.2).
//!
//! WHY: the classic two-stage pipeline IS this engine (war-room D1): for a
//! chat-completions preset, `process` reuses the transcription + post-process
//! stages verbatim; for `groq-whisper` it drives the multipart transport. The
//! engine owns ORCHESTRATION only — credential preflight, the H1 size gate,
//! cleanup policy, consent, and presence — and reaches every provider through
//! the injected [`ProviderGatewayPort`], so no socket is ever opened here.
//!
//! Cleanup (D2) composes the EXISTING `wl_domain::finish_transcript` policy:
//! `off` emits raw, `cloud`/`local-ollama` delegate to the stage-2 closure
//! below, and any other mode fails closed. A stage-2 `Err` is returned
//! UNTOUCHED — `.unwrap_or(raw)` and any raw-text rescue are forbidden at
//! this seam (NV-RS10-01).
//!
//! D11: configuration carries the decrypted least-privilege key map and is
//! rendered through a MANUAL `Debug` that prints `<redacted>`; no error
//! variant holds transcript text, prompts, audio, or key material.

use std::collections::BTreeMap;
use std::fmt;

use wl_domain::dictation::{trim_word_timings, EmissionOut, SegmentIn, WordSpan};
use wl_domain::encoding::base64_encode;
use wl_domain::finish_transcript;
use wl_domain::gemini_gate;
use wl_domain::pcm::{pcm16_to_wav_bytes, PCM_SAMPLE_RATE_HZ};
use wl_domain::providers;
use wl_domain::response::{completion_text, parse_verbose_json, VerboseTranscript};
use wl_domain::wire;

use crate::ports::ProviderGatewayPort;

use wl_domain::groq_wire::{self, GROQ_DEFAULT_MODEL, GROQ_ENGINE_ID, GROQ_PROVIDER_ID};

/// Python `polish_engine.OLLAMA_BASE_URL` — re-exported from the ONE
/// stage-2 home (proposal a6-local §2) so `usecases::chunked_engine` stays
/// the canonical import path for this constant (its public surface and the
/// pinned test suite import it here, unchanged).
pub use super::cleanup::OLLAMA_BASE_URL;

use super::cleanup::run_stage2;
use super::quota_gate::{reserve_shared, SharedQuotaGate};

/// Vendor slot Python checks for the Groq credential (a different key from
/// the registry id `"groq"` ONLY in spelling — they are equal here; the
/// engine id `"groq-whisper"` is the one that must never be used as a slot).
const GROQ_KEY_SLOT: &str = "groq";

/// The engine's INPUT projection of Python's `SessionConfig` — exactly the
/// fields `start`/`process`/stage-2 read, resolved by the caller (a future
/// session-snapshot slice converts the full snapshot here; this is a seam,
/// NOT a second `SessionConfig`).
#[derive(Clone, PartialEq, Eq)]
pub struct ChunkedEngineConfig {
    /// RESOLVED engine id (`"groq-whisper"` or a known provider id).
    pub chunked_engine: String,
    /// Groq ASR model (`""` → registry default).
    pub chunked_asr_model: String,
    pub provider_id: String,
    pub provider_base_url: String,
    pub dialect: String,
    pub transcription_model: String,
    pub post_model: String,
    /// `"off"` | `"cloud"` | `"local-ollama"` (D2).
    pub cleanup_mode: String,
    /// `""` = inherit `post_model`.
    pub cleanup_model: String,
    pub target_language: String,
    /// U2 snapshot: consent OR paid-key attestation, already literal-`true`
    /// OR-ed (M20) — this layer performs no lookup, so it cannot be coerced.
    pub gemini_enabled: bool,
    /// Decrypted least-privilege keys for exactly the vendors this session
    /// may call. D11: NEVER printed — see the manual `Debug` below.
    pub api_keys: BTreeMap<String, String>,
}

impl fmt::Debug for ChunkedEngineConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChunkedEngineConfig")
            .field("chunked_engine", &self.chunked_engine)
            .field("chunked_asr_model", &self.chunked_asr_model)
            .field("provider_id", &self.provider_id)
            .field("provider_base_url", &self.provider_base_url)
            .field("dialect", &self.dialect)
            .field("transcription_model", &self.transcription_model)
            .field("post_model", &self.post_model)
            .field("cleanup_mode", &self.cleanup_mode)
            .field("cleanup_model", &self.cleanup_model)
            .field("target_language", &self.target_language)
            .field("gemini_enabled", &self.gemini_enabled)
            .field("api_keys", &"<redacted>")
            .finish()
    }
}

/// Chunked-engine failure taxonomy — declared and rendered in
/// [`chunked_error`](super::chunked_error); re-exported here so
/// `usecases::chunked_engine::ChunkedError` stays the canonical import path
/// for the engine's callers.
pub use super::chunked_error::ChunkedError;

/// `SegmentEngine` for `dictation_mode="chunked"` (A6 s3b) — one instance per
/// session worker thread (Python semantics): `start`/`close` take `&mut self`,
/// `process` takes `&self`, and the ONLY shared state is the session's
/// [`SharedQuotaGate`] (parity-mandated exception N-W4: `WORKER_COUNT` for
/// chunked is 2 — both workers share ONE ledger under ONE lock). No DB or
/// Redis is involved in this slice.
pub struct ChunkedEngine<'a, G: ProviderGatewayPort> {
    gateway: &'a G,
    /// Session-scoped quota admission gate, shared with the other worker.
    quota: SharedQuotaGate,
    config: Option<ChunkedEngineConfig>,
    groq: bool,
}

impl<'a, G: ProviderGatewayPort> ChunkedEngine<'a, G> {
    /// Wrap the injected gateway and the session's shared quota gate; the
    /// engine is inert (NOT started) until [`Self::start`] succeeds.
    pub fn new(gateway: &'a G, quota: SharedQuotaGate) -> Self {
        Self {
            gateway,
            quota,
            config: None,
            groq: false,
        }
    }

    /// Arm the engine. NEVER contacts the network (Python `start`).
    ///
    /// Fail-closed preflight (U4/D6): groq-whisper without a non-empty `groq`
    /// key is [`ChunkedError::MissingCredential`] BEFORE any state is armed,
    /// so a failed start leaves the engine `NotStarted`. Keyless local
    /// providers need no key (D2).
    pub fn start(&mut self, config: ChunkedEngineConfig) -> Result<(), ChunkedError> {
        let groq = config.chunked_engine == GROQ_ENGINE_ID;
        let has_groq_key = config
            .api_keys
            .get(GROQ_KEY_SLOT)
            .is_some_and(|key| !key.is_empty());
        if groq && !has_groq_key {
            return Err(ChunkedError::MissingCredential);
        }
        self.groq = groq;
        self.config = Some(config);
        Ok(())
    }

    /// Release the session snapshot (Python `close`); a later `process` is
    /// [`ChunkedError::NotStarted`]. No other teardown — this engine owns no
    /// sockets.
    pub fn close(&mut self) {
        self.config = None;
        self.groq = false;
    }

    /// Transcribe ONE merged unit, run the cleanup policy, and emit at most
    /// one final phrase (Python `ChunkedEngine.process`).
    ///
    /// Order: [`ChunkedError::NotStarted`] guard → D6 quota reserve (N-W1/N-W2) → consent
    /// gate → dispatch. A refusal returns BEFORE any gateway byte, keeps the
    /// conservative reservation, and names no other engine (A3 R1).
    ///
    /// Cleanup composes [`wl_domain::finish_transcript`]: a stage-2 failure
    /// propagates UNTOUCHED as `Err` (NV-RS10-01 — raw text can never escape
    /// as success), and a blank cleaned transcript yields an EMPTY vector.
    pub fn process(&self, segment: &SegmentIn) -> Result<Vec<EmissionOut>, ChunkedError> {
        let config = self.config.as_ref().ok_or(ChunkedError::NotStarted)?;
        // D6 admission (Python `_process_one` 682-698): after the state
        // guard, BEFORE consent and BEFORE any gateway byte — no dispatch,
        // no refund, no failover on refusal.
        reserve_shared(&self.quota, segment.audio_seconds).map_err(ChunkedError::from)?;
        // F-RS13-01 = the existing F-2 rule (dictation_session.py 209–213):
        // consent FIRST, so a refused gate never reaches the gateway — chat
        // transcription unless the engine is Groq, or cloud cleanup on ANY
        // engine. Groq with cleanup `off`/`local-ollama` stays ungated.
        if !self.groq || config.cleanup_mode == "cloud" {
            gemini_gate::require_gemini_route(
                &config.provider_id,
                &config.provider_base_url,
                config.gemini_enabled,
            )
            .map_err(|_| ChunkedError::ConsentRequired)?;
        }
        let (raw, words) = if self.groq {
            self.transcribe_groq(config, segment)?
        } else {
            self.transcribe_chat(config, segment)?
        };
        let cleaned =
            finish_transcript(&config.cleanup_mode, &raw, |raw| self.stage2(config, raw))?;
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![EmissionOut {
            text: trimmed.to_owned(),
            segment_seq: segment.segment_seq,
            words,
            ..EmissionOut::default()
        }])
    }

    /// groq-whisper: in-memory WAV → multipart transcription (D5 midpoint trim
    /// on the vendor words). The base URL is ALWAYS the Groq registry endpoint
    /// — never the chat provider's base (the engine may differ from provider).
    fn transcribe_groq(
        &self,
        config: &ChunkedEngineConfig,
        segment: &SegmentIn,
    ) -> Result<(String, Vec<WordSpan>), ChunkedError> {
        let wav = pcm16_to_wav_bytes(&segment.pcm16, PCM_SAMPLE_RATE_HZ);
        if wav.is_empty() {
            return Err(ChunkedError::EmptyRecording);
        }
        let base_url = providers::get_provider(GROQ_PROVIDER_ID)
            .map_or(groq_wire::GROQ_DEFAULT_BASE_URL, |preset| preset.base_url);
        let model = config.chunked_asr_model.trim();
        let model = if model.is_empty() {
            GROQ_DEFAULT_MODEL
        } else {
            model
        };
        let language = wire::groq_language(Some(&config.target_language));
        let owned = groq_wire::groq_transcription_fields(model, language);
        let fields: Vec<(&str, &str)> = owned
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let api_key = config.api_keys.get(GROQ_KEY_SLOT).map(String::as_str);
        let payload = self
            .gateway
            .transcribe_multipart(
                base_url,
                api_key,
                &fields,
                ("file", "segment.wav", "audio/wav", &wav),
            )
            .map_err(ChunkedError::Transport)?;
        let VerboseTranscript { text, words } =
            parse_verbose_json(&payload).map_err(|_| ChunkedError::UnexpectedResponse)?;
        let kept = trim_word_timings(
            &words,
            segment.speech_start_s,
            segment.speech_start_s,
            segment.speech_end_s,
        );
        Ok((text, kept))
    }

    /// Chat-completions: the CLASSIC stage-1 path (D1) over in-memory bytes —
    /// model check → H1 size gate → base64 → payload → ONE gateway call.
    /// Divergence (proposal §7.1): Python writes and deletes a temp WAV; the
    /// wire bytes are identical and audio here never touches a filesystem
    /// (D10).
    fn transcribe_chat(
        &self,
        config: &ChunkedEngineConfig,
        segment: &SegmentIn,
    ) -> Result<(String, Vec<WordSpan>), ChunkedError> {
        let model = config.transcription_model.trim();
        if model.is_empty() {
            return Err(ChunkedError::MissingModel);
        }
        let wav = pcm16_to_wav_bytes(&segment.pcm16, PCM_SAMPLE_RATE_HZ);
        let (limit, label) = wire::audio_size_limit(Some(config.dialect.as_str()));
        if wav.len() > limit {
            return Err(ChunkedError::AudioTooLarge { label });
        }
        let audio_b64 = base64_encode(&wav);
        let payload = wire::build_transcription_payload(
            model,
            &audio_b64,
            Some(config.dialect.as_str()),
            Some(config.target_language.as_str()),
        );
        let response = self
            .gateway
            .chat_completion(
                &config.provider_base_url,
                config.api_keys.get(&config.provider_id).map(String::as_str),
                &payload,
            )
            .map_err(ChunkedError::Transport)?;
        let raw = completion_text(&response).map_err(|_| ChunkedError::UnexpectedResponse)?;
        Ok((raw, Vec::new()))
    }

    /// D2 stage 2 — only ever reached for `cloud`/`local-ollama`
    /// (`finish_transcript` owns the dispatch); any other mode fails closed
    /// instead of guessing a route. The policy bodies live in the ONE shared
    /// home [`run_stage2`] (proposal a6-local §2, one-copy rule) — this
    /// engine keeps consent-before-dispatch here in `process` and translates
    /// only the verdict into its own taxonomy.
    fn stage2(&self, config: &ChunkedEngineConfig, raw: &str) -> Result<String, ChunkedError> {
        run_stage2(self.gateway, &config.stage2_config(), raw).map_err(ChunkedError::from)
    }
}
