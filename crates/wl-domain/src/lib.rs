//! Pure domain core for the gated Rust rewrite (ADR 0001, Phase 1).
//!
//! Dependencies are limited to `serde_json` (`preserve_order` only) and
//! `zeroize`; no `std::fs`, `std::net`, `std::process`, and no `unsafe`
//! (plan binding item 3). Every coercion rule is a pure function that never
//! raises and is idempotent, mirroring Python `dictation_config.py`.
//!
//! Phase 1 scope: config document round-trip, M1–M12 provider-preset
//! normalization (`providers::normalize_config`), M13–M23 + K1–K8 secret
//! semantics, and secret hygiene. Normalization is VIEW-only: the document
//! keeps the stored provider bytes verbatim for byte-exact round-trip.

pub mod config;
pub mod dictation;
pub mod encoding;
pub mod error;
pub mod gemini_gate;
pub mod groq_wire;
pub mod indicator;
pub mod live;
pub mod local_model;
pub mod model_manifest;
pub mod model_pins;
pub mod pcm;
pub mod pcm_stream;
pub mod pipeline;
pub mod providers;
pub mod quota;
pub mod response;
pub mod retry;
pub mod secrets;
pub mod session_config;
pub mod session_state;
pub mod sha256;
pub mod shortcut;
pub mod span;
pub mod startup;
pub mod tray_menu;
pub mod vad_segmenter;
pub mod wire;

pub use config::document::{ConfigDocument, ParsedConfig, StoredEnvelope};
pub use config::envelope::{EnvelopeKind, SecretEnvelope};
pub use dictation::{
    min_segment_seconds, quota_engine_id, resolve_chunked_engine, trim_word_timings, EmissionKind,
    EmissionOut, SegmentIn, WordSpan,
};
pub use encoding::base64_encode;
pub use error::{ConfigParseError, SerializeError};
/// The ONE U2/F-2 consent gate — consumers import it THROUGH the crate root
/// so "check before ANY Gemini-bound request" has one home (plan phase13).
pub use gemini_gate::{require_gemini_route, routes_to_gemini, ConsentRequired};
pub use indicator::{
    compute_position, IndicatorFrame, IndicatorPosition, IndicatorState, INDICATOR_ARC_EXTENT_DEG,
    INDICATOR_BOTTOM_OFFSET_PX, INDICATOR_CANVAS_PX, INDICATOR_PHASE_STEP, INDICATOR_TICK_MS,
    SPI_GETCLIENTAREAANIMATION,
};
/// Local-model tier table + store-layout math (plan rust-rewrite-phase14
/// local): pure leaves, re-exported THROUGH the crate root so no upper layer
/// reaches around the domain for a tier decision.
pub use local_model::{
    default_store_dir, order_version_dirs, resolve_model_id, resolve_spec, ModelSpec, PlatformKind,
    StoreDirEnv,
};
pub use model_manifest::{
    find_artifact, is_safe_relative_path, is_valid_sha256_hex, parse_manifest, DigestVerifier,
    ManifestError, ModelArtifact, ModelFile, ModelManifest, RUST_KNOWN_KINDS, SILERO_VAD_FILE,
    SILERO_VAD_ID, SILERO_VAD_SHA256, SILERO_VAD_SIZE,
};
pub use model_pins::{
    rust_default_manifest, SILERO_VAD_HF_REPO_SHA, WHISPER_BASE_FILE, WHISPER_BASE_ID,
    WHISPER_BASE_SHA256, WHISPER_BASE_SIZE, WHISPER_CPP_HF_REPO_SHA, WHISPER_SMALL_FILE,
    WHISPER_SMALL_ID, WHISPER_SMALL_SHA256, WHISPER_SMALL_SIZE,
};
pub use pcm::{pcm16_to_samples, pcm16_to_wav_bytes, PCM_SAMPLE_RATE_HZ};
pub use pcm_stream::{
    float_block_to_pcm16, PcmRing, BLOCK_BYTES, BLOCK_MS, BLOCK_QUEUE_MAX, BLOCK_SAMPLES,
    MAX_PCM_RING_BYTES, PCM_CHANNELS,
};
/// Two-stage finish policy (plan rust-rewrite-phase10): consumers import the
/// entry point THROUGH the crate root so the no-raw-fallback rule has one home.
pub use pipeline::{finish_transcript, UnknownCleanupMode};
/// Pure quota ledger (plan rust-rewrite-phase15-quota): the D6 admission
/// gate, conservative billing, and the NO-failover accounting surface —
/// imported THROUGH the crate root so no upper layer reaches around the
/// domain for a quota decision (one-home rule).
pub use quota::{
    billable_units, charge, check_admission, default_engine_quota, empty_ledger, engine_paused,
    hhmm_hint, mark_exhausted, record_vendor_usage, remaining, Admission, EngineQuota, QuotaLedger,
    QuotaWindow, GROQ_BILL_FLOOR_S, SCHEMA_VERSION, WINDOW_DAY, WINDOW_MINUTE, WINDOW_REQUESTS,
};
/// Provider response-shape parsers (plan phase13) — untrusted bodies are
/// decoded through these typed results, never through ad-hoc indexing.
pub use response::{completion_text, parse_verbose_json, ResponseShapeError, VerboseTranscript};
/// The shared provider-reject vocabulary lives beside the retry policy that
/// reads it; `wl_http::ProviderError` is an alias of this type.
pub use retry::{AttemptFailure, ProviderReject};
pub use secrets::{SecretString, SlotOrigin};
/// JSON value/map types are owned by the domain's dependency set; upper
/// layers (application, CLI) import them THROUGH this crate so they never
/// declare `serde_json` themselves (plan binding items 3–4).
pub use serde_json::{Map, Value};
pub use session_config::{
    build_session_config, dialect_for_preset, resolve_transcription_model, SessionConfig,
};
pub use session_state::{
    can_transition, is_processing, legal_triggers, next_state, set_segment_status, DegradedNotice,
    SegmentRecord, SegmentStatus, SessionState, ABORT_REASONS, DEGRADED_KINDS,
    QUOTA_OFFERING_OPTIONS, TRIGGERS,
};
pub use sha256::{ct_eq_bytes, digest_hex, Sha256};
pub use shortcut::{
    parse_win32_shortcut, parse_x11_shortcut, x11_grab_masks, ParsedWin32Shortcut,
    ParsedX11Shortcut, ShortcutParseError, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    X11_ALT_MASK, X11_CONTROL_MASK, X11_LOCK_MASK, X11_NUMLOCK_MASK, X11_SHIFT_MASK,
    X11_SUPER_MASK,
};
/// Pure polish-span registry and emission gate (plan rust-rewrite-phase19-20).
pub use span::{
    invalidate_spans, latest_valid_span, next_seq, register_span, validate_emission, PolishSpan,
    TypedSpan, SPAN_REGISTRY_CAPACITY, SPAN_TTL_S,
};
pub use startup::{
    format_windows_run_command, format_xdg_desktop_entry, StartupFormatError, STARTUP_APP_NAME,
    WINDOWS_RUN_SUBKEY, XDG_DESKTOP_FILENAME,
};
pub use tray_menu::{
    build_tray_menu, should_hide_to_tray, TrayAction, TrayMenuItem, TRAY_DISPLAY_NAME,
};
pub use vad_segmenter::{
    window_floats, RawSpan, VadConfig, VadSegmenter, DEFAULT_ONSET_WINDOWS, DEFAULT_PAUSE_WINDOWS,
    DEFAULT_THRESHOLD, MAX_MERGE_PAUSE_S, MAX_UNIT_S, VAD_SAMPLE_RATE, WINDOW_BYTES,
    WINDOW_SAMPLES,
};
