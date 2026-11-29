//! Local dictation engine — Python `local_engine.py` parity behind injected
//! outbound ports (plan rust-rewrite-phase14-local, step 14.3).
//!
//! WHY a use case: `LocalEngine` owns ORCHESTRATION only — D8 backend probe,
//! the D12 RTF window, the F-RS13-01 consent gate, and the cleanup policy —
//! and reaches whisper.cpp through [`AsrEnginePort`] plus every provider
//! exchange through the injected [`ProviderGatewayPort`], so no socket and no
//! GGML load happens here (D7: the verified local store is the ONLY model
//! source; this slice never fetches, never creates, never writes).
//!
//! Composed policy: `process` runs the EXISTING `wl_domain::finish_transcript`
//! over [`run_stage2`] — a stage-2 `Err` propagates UNTOUCHED and
//! `.unwrap_or(raw)` is forbidden at this seam (NV-RS10-01). Emissions carry
//! `words: []` (named divergence §6.1: the pinned seam returns text only, so
//! word timings are never fabricated).
//!
//! D11: configuration carries the decrypted least-privilege key map and is
//! rendered through a MANUAL `Debug` that prints `<redacted>`; the engine
//! never logs, and no error variant holds transcript, audio, prompts, or keys.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use wl_domain::dictation::{EmissionKind, EmissionOut, SegmentIn};
use wl_domain::finish_transcript;
use wl_domain::gemini_gate;
use wl_domain::local_model::{
    default_store_dir, order_version_dirs, resolve_spec, PlatformKind, StoreDirEnv,
};
use wl_domain::pcm::pcm16_to_samples;

use crate::ports::{AsrEnginePort, ProviderGatewayPort, VerifiedModelStorePort};
use wl_domain::ModelManifest;

use super::cleanup::run_stage2;
/// `LocalError` is re-exported HERE so `usecases::local_engine::LocalError`
/// stays the canonical import path (the `ChunkedError` precedent).
pub use super::local_error::LocalError;
use super::quota_gate::{reserve_shared, SharedQuotaGate};

/// Python `ENGINE_ID = "local"` — the session's resolved engine id.
pub const ENGINE_ID: &str = "local";

/// Python `RTF_WINDOW = 8` — measured-RTF samples kept for D12 adaptive
/// cadence (bounded by construction: `pop_front` before every `push_back`).
pub const RTF_WINDOW: usize = 8;

/// Engine config projection; `api_keys` is `<redacted>` in `Debug` (D11).
#[derive(Clone, PartialEq, Eq)]
pub struct LocalEngineConfig {
    /// `"fast"` | `"standard"` | `"auto"` (anything else resolves as auto).
    pub model_size: String,
    /// `""` → platform default store root.
    pub model_store_dir: String,
    /// `"off"` | `"cloud"` | `"local-ollama"` (D2).
    pub cleanup_mode: String,
    /// `""` = inherit `post_model`.
    pub cleanup_model: String,
    pub post_model: String,
    pub target_language: String,
    pub provider_id: String,
    pub provider_base_url: String,
    /// Consent OR paid-key attestation (M20).
    pub gemini_enabled: bool,
    /// Decrypted vendor keys (`<redacted>` in `Debug`).
    pub api_keys: BTreeMap<String, String>,
}

impl fmt::Debug for LocalEngineConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalEngineConfig")
            .field("model_size", &self.model_size)
            .field("model_store_dir", &self.model_store_dir)
            .field("cleanup_mode", &self.cleanup_mode)
            .field("cleanup_model", &self.cleanup_model)
            .field("post_model", &self.post_model)
            .field("target_language", &self.target_language)
            .field("provider_id", &self.provider_id)
            .field("provider_base_url", &self.provider_base_url)
            .field("gemini_enabled", &self.gemini_enabled)
            .field("api_keys", &"<redacted>")
            .finish()
    }
}

/// `SegmentEngine` for `dictation_mode="local"` (A6 s3b) — one instance per
/// session worker thread (Python semantics): `start`/`close`/`process` take
/// `&mut self` (the D12 RTF window is engine state — named divergence §6.6),
/// and the ONLY shared state is the session's [`SharedQuotaGate`] (parity
/// exception N-W4). No DB or Redis here.
pub struct LocalEngine<'a, A: AsrEnginePort, G: ProviderGatewayPort> {
    asr: &'a A,
    gateway: &'a G,
    /// Session-scoped quota admission gate, shared across session workers.
    quota: SharedQuotaGate,
    verifier: Option<(&'a dyn VerifiedModelStorePort, ModelManifest)>,
    config: Option<LocalEngineConfig>,
    model: Option<PathBuf>,
    /// Resolved static tier constant; populated on success and KEPT across
    /// `close` (Python parity — the accessor outlives the session).
    model_id: String,
    /// Measured decode-cost ratios (numbers only, D11 — never logged here).
    rtf_samples: VecDeque<f64>,
}

impl<'a, A: AsrEnginePort, G: ProviderGatewayPort> LocalEngine<'a, A, G> {
    /// Wrap the injected ports and the session's shared quota gate; the
    /// engine is inert (NOT started) until [`Self::start`] succeeds.
    pub fn new(asr: &'a A, gateway: &'a G, quota: SharedQuotaGate) -> Self {
        Self {
            asr,
            gateway,
            quota,
            verifier: None,
            config: None,
            model: None,
            model_id: String::new(),
            rtf_samples: VecDeque::with_capacity(RTF_WINDOW),
        }
    }

    /// Construct a `LocalEngine` that enforces streaming SHA-256/size verification
    /// through `VerifiedModelStorePort` before arming any GGML model path.
    pub fn with_verified_store(
        asr: &'a A,
        gateway: &'a G,
        quota: SharedQuotaGate,
        store: &'a dyn VerifiedModelStorePort,
        manifest: ModelManifest,
    ) -> Self {
        Self {
            asr,
            gateway,
            quota,
            verifier: Some((store, manifest)),
            config: None,
            model: None,
            model_id: String::new(),
            rtf_samples: VecDeque::with_capacity(RTF_WINDOW),
        }
    }

    /// The resolved tier id (Python `LocalEngine.model_id` property).
    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    /// Arm the engine (Python `LocalEngine.start`). NEVER contacts the
    /// network and NEVER touches the store beyond read-only metadata probes.
    ///
    /// Fail-closed order (D8/D7): a second `start` is IGNORED; then the
    /// backend probe runs BEFORE any state is armed, so a build without the
    /// whisper backend leaves the engine `NotStarted`; then the tier resolves,
    /// and an absent model file raises [`LocalError::ModelNotDownloaded`]
    /// with the store untouched (Settings/model_store owns downloads).
    pub fn start(&mut self, config: LocalEngineConfig) -> Result<(), LocalError> {
        if self.model.is_some() {
            return Ok(());
        }
        self.asr
            .probe_backend()
            .map_err(|_| LocalError::BackendUnavailable)?;
        let (capable, _reason) = capability_probe();
        let spec = resolve_spec(&config.model_size, capable);
        let root = default_store_dir(
            &config.model_store_dir,
            PlatformKind::current(),
            &store_dir_env_from_process(),
        );
        let path = match &self.verifier {
            Some((store, manifest)) => store
                .locate_verified_ggml(&root, manifest, spec.model_id)
                .map_err(|_| LocalError::ModelNotDownloaded {
                model_id: spec.model_id.to_owned(),
            })?,
            None => find_model_file(&root, spec.model_id, spec.model_file).ok_or_else(|| {
                LocalError::ModelNotDownloaded {
                    model_id: spec.model_id.to_owned(),
                }
            })?,
        };
        // Arm ONLY after every fail-closed check passed (D8: a failed start
        // leaves `process` -> `NotStarted`; no eager GGML load exists on the
        // pinned seam, so validity surfaces at the first `transcribe_pcm16`).
        self.model_id = spec.model_id.to_owned();
        self.model = Some(path);
        self.config = Some(config);
        Ok(())
    }

    /// Transcribe ONE merged unit, run the cleanup policy, and emit at most
    /// one final phrase with an EMPTY word list (Python `LocalEngine.process`
    /// minus the named word-timing divergence §6.1).
    ///
    /// Order (Python parity): [`LocalError::NotStarted`] guards → D6 quota
    /// reserve (N-W1/N-W2) → consent gate BEFORE ASR (F-RS13-01), measured
    /// RTF after decode, empty raw short-circuits BEFORE stage 2 (§6.7 — a
    /// pointless billable call never happens), then the EXISTING
    /// [`finish_transcript`] policy whose `Err` propagates untouched.
    pub fn process(&mut self, segment: &SegmentIn) -> Result<Vec<EmissionOut>, LocalError> {
        let config = self.config.as_ref().ok_or(LocalError::NotStarted)?;
        let model = self.model.as_ref().ok_or(LocalError::NotStarted)?;
        // D6 admission (Python `_process_one` 682-698): after the state
        // guard, BEFORE consent and BEFORE any ASR/gateway dispatch — no
        // call, no refund, no failover on refusal (the local skip-charge
        // rule makes this admission-only by default).
        reserve_shared(&self.quota, segment.audio_seconds).map_err(LocalError::from)?;
        if config.cleanup_mode == "cloud" {
            // A refused gate never reaches ASR or the gateway (chunked
            // precedent; Python preflights cleanup consent before recording).
            gemini_gate::require_gemini_route(
                &config.provider_id,
                &config.provider_base_url,
                config.gemini_enabled,
            )
            .map_err(|_| LocalError::ConsentRequired)?;
        }
        let samples = pcm16_to_samples(&segment.pcm16);
        let started = Instant::now();
        // Auto-detect the spoken language — translation belongs to stage 2
        // (D2); independent units, no drift.
        let raw = self
            .asr
            .transcribe_pcm16(model, &samples)
            .map_err(|failure| LocalError::from_asr(failure, &self.model_id))?;
        if segment.audio_seconds > 0.0 {
            // Field-scoped borrow (NOT `&mut self`) so the `config`/`model`
            // reads above and below stay valid across the push.
            Self::record_rtf(
                &mut self.rtf_samples,
                started.elapsed().as_secs_f64() / segment.audio_seconds,
            );
        }
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let cleaned = finish_transcript(&config.cleanup_mode, &raw, |raw| {
            run_stage2(self.gateway, &config.stage2_config(), raw).map_err(LocalError::from)
        })?;
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![EmissionOut {
            text: trimmed.to_owned(),
            segment_seq: segment.segment_seq,
            kind: EmissionKind::Phrase,
            is_final: true,
            words: Vec::new(),
            // `emission_seq` stays `-1`: the session assigns ordering (R-U1).
            ..EmissionOut::default()
        }])
    }

    /// Measured decode-cost hook for LA-2/adaptive cadence (D12); `None`
    /// until at least one decode completed (never a fabricated number) and
    /// the mean of the bounded [`RTF_WINDOW`] samples after that.
    pub fn estimated_rtf(&self) -> Option<f64> {
        if self.rtf_samples.is_empty() {
            return None;
        }
        let sum: f64 = self.rtf_samples.iter().sum();
        Some(sum / self.rtf_samples.len() as f64)
    }

    /// Release the session state (Python `close`): config + model path drop,
    /// `model_id` stays populated, a later `process` is [`LocalError::NotStarted`].
    /// Infallible by construction (idempotent — Rust teardown cannot raise;
    /// Python's `except Exception` guard has no counterpart).
    pub fn close(&mut self) {
        self.config = None;
        self.model = None;
    }

    /// Push ONE measured ratio into the bounded window (numbers only).
    fn record_rtf(window: &mut VecDeque<f64>, ratio: f64) {
        if window.len() == RTF_WINDOW {
            window.pop_front();
        }
        window.push_back(ratio);
    }
}

/// D12 capability probe: whisper.cpp exposes NO CPU compute-type probe (the
/// ctranslate2 `int8` question has no counterpart), so the verdict is
/// CONSERVATIVE `false` with a reason — never an ISA claim, never a
/// fabricated capability. The pure `resolve_spec(size, capable)` mapping
/// keeps the small-tier path reachable for a future real probe (or QA
/// vectors) without touching policy (§6.3).
pub fn capability_probe() -> (bool, &'static str) {
    (
        false,
        "the local engine exposes no CPU capability probe; using the fast model tier",
    )
}

/// Locate the READY GGML artifact (proposal a6-local §2): flat
/// `<root>/<id>/<model_file>` first, then the devops version subdirs newest
/// (`order_version_dirs` = sorted-then-reversed) first. Read-only metadata
/// probes ONLY — never writes, never creates, never downloads (D7); `None`
/// means the caller raises `ModelNotDownloaded`.
pub fn find_model_file(root: &Path, model_id: &str, model_file: &str) -> Option<PathBuf> {
    let target = root.join(model_id);
    let flat = target.join(model_file);
    if flat.is_file() {
        return Some(flat);
    }
    let mut subdir_names = Vec::new();
    for entry in fs::read_dir(&target).ok()?.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if let Some(name) = entry.file_name().to_str() {
                subdir_names.push(name.to_owned());
            }
        }
    }
    for directory in order_version_dirs(&target, subdir_names) {
        let candidate = directory.join(model_file);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Environment snapshot for the domain's pure `default_store_dir` — the
/// `std::env` reads live HERE in wl-app (inherent impls must sit in the
/// defining crate, so this is a free function, not `StoreDirEnv::from_process`).
/// Home selection mirrors Python `expanduser`: `%USERPROFILE%` on Windows,
/// `$HOME` elsewhere, with the other as fallback.
fn store_dir_env_from_process() -> StoreDirEnv {
    let home = if cfg!(windows) {
        std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME"))
    } else {
        std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
    };
    StoreDirEnv {
        local_app_data: std::env::var("LOCALAPPDATA").ok(),
        xdg_data_home: std::env::var("XDG_DATA_HOME").ok(),
        home: home.ok(),
    }
}
