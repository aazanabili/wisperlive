//! A6 §5 — `wl-asr` port-adapter contract suite, **feature `whisper` OFF**
//! (Tier 3, QA-owned).
//!
//! QA-owned test-only file: it edits no production source, no governance and
//! no dependency manifest, and it opens NO socket, downloads NOTHING and
//! parses NO model file. This is the DEFAULT build — the `whisper` feature is
//! never enabled anywhere in this run (adding `--features whisper` to any
//! command is explicitly out of scope here; the feature-ON adapter body stays
//! code-reviewed only, honest `NOT RUN`).
//!
//! Headline proof (D8): with the feature OFF the adapter fails closed with
//! `AsrFailure::BackendUnavailable` from BOTH entry points, so
//! `LocalEngine::start` refuses to arm instead of failing at record time.
//!
//! Scope fence: behaviour vectors ONLY — no parity row of
//! `docs/parity/RUST_PARITY_CHECKLIST.md` is opened or marked here.

#![cfg(not(feature = "whisper"))]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use wl_app::{
    AsrEnginePort, AsrFailure, LiveDecoderPort, ModelManifest, ModelVerifyError, VadScorerPort,
    VerifiedModelStorePort,
};
use wl_asr::vad::VAD_WINDOW_SAMPLES;
use wl_asr::{
    transcribe_pcm16, validate_sample_rate, AsrError, CachedWhisperAsr, SileroVadScorer, VadError,
    WhisperCppAsr, WhisperCppLiveDecoder, SAMPLE_RATE_HZ,
};

/// §5(feature-OFF): the probe verdict that hides LOCAL WITH a reason.
#[test]
fn probe_backend_reports_backend_unavailable_when_the_feature_is_off() {
    assert_eq!(
        WhisperCppAsr.probe_backend(),
        Err(AsrFailure::BackendUnavailable),
        "the default build has no whisper backend, so the probe must fail closed"
    );
}

/// §5: `transcribe_pcm16` returns `Err(BackendUnavailable)` for ANY
/// arguments — an empty path, a path that does not exist, a real file, an
/// empty sample buffer, or a populated one. No argument can coax a transcript
/// out of a build without the backend (the returned `String` is never built).
#[test]
fn transcribe_never_returns_text_when_the_feature_is_off() {
    let asr = WhisperCppAsr;

    // Through the PORT (what `LocalEngine` calls).
    assert_eq!(
        asr.transcribe_pcm16(Path::new(""), &[]),
        Err(AsrFailure::BackendUnavailable)
    );
    assert_eq!(
        asr.transcribe_pcm16(
            Path::new(r"C:\definitely-absent\model.gguf"),
            &[1_i16, 2, 3]
        ),
        Err(AsrFailure::BackendUnavailable)
    );

    // Through the PINNED FREE FUNCTION (the seam itself).
    assert_eq!(
        transcribe_pcm16("", &[]),
        Err(AsrError::BackendUnavailable),
        "the pinned seam signature is unchanged and fails closed"
    );
    assert_eq!(
        transcribe_pcm16("/definitely/absent/model.bin", &[1_i16, 2, 3]),
        Err(AsrError::BackendUnavailable),
        "no filesystem access happens: an absent path is not even probed"
    );
}

/// §5: `AsrError` → `AsrFailure` maps 1:1 — the same three classes with the
/// SAME user-safe copy, so no second error vocabulary can appear (the
/// adapter's private mapper is only runtime-reachable for the
/// `BackendUnavailable` arm in this build — asserted above; the other two
/// classes are pinned here by their string-free `Display` parity).
#[test]
fn asr_error_and_asr_failure_are_the_same_three_classes() {
    assert_eq!(
        AsrError::ModelMissing.to_string(),
        AsrFailure::ModelMissing.to_string()
    );
    assert_eq!(
        AsrError::BadSampleRate.to_string(),
        AsrFailure::BadSampleRate.to_string()
    );
    assert_eq!(
        AsrError::BackendUnavailable.to_string(),
        AsrFailure::BackendUnavailable.to_string()
    );

    // String-free by construction: a rendered class never echoes a path, an
    // OS message, or transcript text.
    for rendered in [
        AsrError::ModelMissing.to_string(),
        AsrError::BadSampleRate.to_string(),
        AsrError::BackendUnavailable.to_string(),
    ] {
        assert!(!rendered.contains('/'), "no path in an error: {rendered:?}");
        assert!(
            !rendered.contains('\\'),
            "no path in an error: {rendered:?}"
        );
        assert!(
            !rendered.contains("transcript"),
            "no transcript in an error"
        );
    }
}

/// §5: the 16 kHz contract is reachable WITHOUT widening the pinned seam
/// signature (the only typed route to `BadSampleRate`).
#[test]
fn sample_rate_validation_typed_without_widening_the_seam() {
    assert_eq!(validate_sample_rate(SAMPLE_RATE_HZ), Ok(()));
    assert_eq!(validate_sample_rate(48_000), Err(AsrError::BadSampleRate));
    assert_eq!(validate_sample_rate(0), Err(AsrError::BadSampleRate));
}

/// §5 const pin: `wl_asr::SAMPLE_RATE_HZ == wl_domain::pcm::PCM_SAMPLE_RATE_HZ`.
///
/// PLATFORM/GRAPH NOTE: an integration test may only name the crate's OWN
/// declared dependencies, and `wl-asr` does not depend on `wl-domain`
/// (declaring it would require a manifest edit, which is outside this role's
/// write scope). The equality is therefore pinned TRANSITIVELY: this side
/// equals the literal below, and `crates/wl-domain/tests/local_model.rs`
/// pins `wl_domain::pcm::PCM_SAMPLE_RATE_HZ == 16_000` in the same run.
#[test]
fn asr_sample_rate_is_the_whisper_contract() {
    assert_eq!(SAMPLE_RATE_HZ, 16_000);
}

fn assert_send_sync<T: Send + Sync>() {}

/// Phase 23-Core (feature OFF): `CachedWhisperAsr` fails closed on both
/// `probe_backend` and `transcribe_pcm16`, never caches a context, handles
/// `clear_cache()` safely, and prints a redacted `Debug` output.
#[test]
fn cached_whisper_asr_fails_closed_and_redacts_debug_when_feature_is_off() {
    assert_send_sync::<CachedWhisperAsr>();

    let asr = CachedWhisperAsr::new();
    let default_asr = CachedWhisperAsr::default();
    assert!(!asr.has_cached_model());
    assert!(!default_asr.has_cached_model());

    assert_eq!(asr.probe_backend(), Err(AsrFailure::BackendUnavailable));
    assert_eq!(
        asr.transcribe_pcm16(Path::new(""), &[]),
        Err(AsrFailure::BackendUnavailable)
    );
    assert_eq!(
        asr.transcribe_pcm16(
            Path::new(r"C:\qa-secret-user\models\ggml-base.bin"),
            &[1_i16, -2, 3]
        ),
        Err(AsrFailure::BackendUnavailable)
    );
    assert!(!asr.has_cached_model());

    asr.clear_cache();
    asr.clear_cache();
    assert!(!asr.has_cached_model());

    let dbg = format!("{asr:?}");
    assert!(dbg.contains("CachedWhisperAsr"), "got {dbg:?}");
    assert!(dbg.contains("has_cached_model: false"), "got {dbg:?}");
    for forbidden in ["qa-secret-user", "ggml-base.bin", "/", "\\"] {
        assert!(
            !dbg.contains(forbidden),
            "Debug leaked {forbidden:?}: {dbg:?}"
        );
    }
}

/// Phase 23-Core (feature OFF): `WhisperCppLiveDecoder` fails closed on
/// `start` and `decode_words`, keeps `estimated_rtf() == None`, handles
/// `clear_cache()` safely, and redacts `store_dir` (`<redacted>`) in `Debug`.
#[test]
fn whisper_cpp_live_decoder_fails_closed_and_redacts_store_dir_when_feature_is_off() {
    assert_send_sync::<WhisperCppLiveDecoder>();

    let win_decoder = WhisperCppLiveDecoder::new(r"C:\qa-secret-store\tenant-42\whisper-models");
    let unix_decoder = WhisperCppLiveDecoder::new("/home/qa-secret-unix/whisper-models");

    assert_eq!(win_decoder.estimated_rtf(), None);
    for model_id in [
        "whisper-base",
        "whisper-small",
        "faster-whisper-base",
        "../escape",
    ] {
        assert_eq!(
            win_decoder.start(model_id),
            Err(AsrFailure::BackendUnavailable)
        );
    }
    assert_eq!(
        win_decoder.decode_words(&[]),
        Err(AsrFailure::BackendUnavailable)
    );
    assert_eq!(
        win_decoder.decode_words(&[42_i16; 320]),
        Err(AsrFailure::BackendUnavailable)
    );
    assert_eq!(win_decoder.estimated_rtf(), None);

    win_decoder.clear_cache();
    win_decoder.clear_cache();
    assert_eq!(win_decoder.estimated_rtf(), None);

    for decoder in [&win_decoder, &unix_decoder] {
        let dbg = format!("{decoder:?}");
        assert!(dbg.contains("WhisperCppLiveDecoder"), "got {dbg:?}");
        assert!(dbg.contains("<redacted>"), "missing <redacted> in {dbg:?}");
        for forbidden in [
            "qa-secret-store",
            "qa-secret-unix",
            "tenant-42",
            "whisper-models",
            "/",
            "\\",
        ] {
            assert!(
                !dbg.contains(forbidden),
                "Debug leaked {forbidden:?}: {dbg:?}"
            );
        }
    }
}

#[derive(Default)]
struct CountingVerifiedStore {
    verify_calls: AtomicUsize,
    ggml_calls: AtomicUsize,
    silero_calls: AtomicUsize,
}

impl CountingVerifiedStore {
    fn total_calls(&self) -> usize {
        self.verify_calls.load(Ordering::SeqCst)
            + self.ggml_calls.load(Ordering::SeqCst)
            + self.silero_calls.load(Ordering::SeqCst)
    }
}

impl VerifiedModelStorePort for CountingVerifiedStore {
    fn verify_file(
        &self,
        _path: &Path,
        _expected_sha256: &str,
        _expected_size: u64,
    ) -> Result<(), ModelVerifyError> {
        self.verify_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn locate_verified_ggml(
        &self,
        _store_dir: &Path,
        _manifest: &ModelManifest,
        _model_id: &str,
    ) -> Result<PathBuf, ModelVerifyError> {
        self.ggml_calls.fetch_add(1, Ordering::SeqCst);
        Err(ModelVerifyError::NotFound)
    }

    fn locate_verified_silero(
        &self,
        _store_dir: &Path,
        _manifest: &ModelManifest,
    ) -> Result<PathBuf, ModelVerifyError> {
        self.silero_calls.fetch_add(1, Ordering::SeqCst);
        Err(ModelVerifyError::NotFound)
    }
}

/// Phase 23-Quality (feature OFF): `WhisperCppLiveDecoder::with_verified_store`
/// fails closed with `AsrFailure::BackendUnavailable` on `start` / `decode_words`,
/// never touches the store, and prints `has_verified_store: true` with `<redacted>`
/// `store_dir` and zero path leakage in `Debug`.
#[test]
fn whisper_cpp_live_decoder_with_verified_store_fails_closed_and_redacts_debug() {
    assert_send_sync::<WhisperCppLiveDecoder>();

    let store = Arc::new(CountingVerifiedStore::default());
    let store_port: Arc<dyn VerifiedModelStorePort> = store.clone();
    let manifest = ModelManifest {
        version: 1,
        artifacts: Vec::new(),
    };

    let win_decoder = WhisperCppLiveDecoder::with_verified_store(
        r"C:\qa-secret-store\tenant-42\whisper-models",
        Arc::clone(&store_port),
        manifest.clone(),
    );
    let unix_decoder = WhisperCppLiveDecoder::with_verified_store(
        "/home/qa-secret-unix/whisper-models",
        store_port,
        manifest,
    );

    assert_eq!(win_decoder.estimated_rtf(), None);
    for model_id in [
        "whisper-base",
        "whisper-small",
        "fast",
        "standard",
        "faster-whisper-base",
        "../escape",
    ] {
        assert_eq!(
            win_decoder.start(model_id),
            Err(AsrFailure::BackendUnavailable)
        );
    }
    assert_eq!(
        win_decoder.decode_words(&[]),
        Err(AsrFailure::BackendUnavailable)
    );
    assert_eq!(
        win_decoder.decode_words(&[42_i16; 320]),
        Err(AsrFailure::BackendUnavailable)
    );
    assert_eq!(win_decoder.estimated_rtf(), None);
    assert_eq!(store.total_calls(), 0);

    win_decoder.clear_cache();
    assert_eq!(win_decoder.estimated_rtf(), None);

    let plain = WhisperCppLiveDecoder::new(r"C:\qa-secret-store\plain");
    let plain_dbg = format!("{plain:?}");
    assert!(
        plain_dbg.contains("has_verified_store: false"),
        "got {plain_dbg:?}"
    );

    for decoder in [&win_decoder, &unix_decoder] {
        let dbg = format!("{decoder:?}");
        assert!(dbg.contains("WhisperCppLiveDecoder"), "got {dbg:?}");
        assert!(dbg.contains("has_verified_store: true"), "got {dbg:?}");
        assert!(dbg.contains("has_cached_model: false"), "got {dbg:?}");
        assert!(dbg.contains("store_dir: \"<redacted>\""), "got {dbg:?}");
        for forbidden in [
            "qa-secret-store",
            "qa-secret-unix",
            "tenant-42",
            "whisper-models",
            "C:",
            "home",
            "/",
            "\\",
        ] {
            assert!(
                !dbg.contains(forbidden),
                "Debug leaked {forbidden:?}: {dbg:?}"
            );
        }
    }
}

fn assert_vad_scorer<T: VadScorerPort>() {}

/// Phase 23-Local (feature `silero-vad` OFF): `SileroVadScorer::probe_backend()`
/// fails closed with `VadError::BackendUnavailable`, implements `VadScorerPort`,
/// and pins `VAD_WINDOW_SAMPLES == 512` (16 kHz Silero v5 window).
#[cfg(not(feature = "silero-vad"))]
#[test]
fn silero_vad_probe_backend_fails_closed_when_feature_is_off() {
    assert_send_sync::<SileroVadScorer>();
    assert_vad_scorer::<SileroVadScorer>();
    assert_eq!(VAD_WINDOW_SAMPLES, 512);
    assert_eq!(
        SileroVadScorer::probe_backend(),
        Err(VadError::BackendUnavailable),
        "default build has silero-vad OFF, so probe_backend must fail closed"
    );
}

/// Phase 23-Local (feature `silero-vad` OFF): `SileroVadScorer::from_verified_store`
/// fails closed with `VadError::BackendUnavailable` BEFORE invoking
/// `VerifiedModelStorePort` (`silero_calls == 0`, `total_calls == 0`) regardless
/// of `dylib_path`.
#[cfg(not(feature = "silero-vad"))]
#[test]
fn silero_vad_from_verified_store_fails_closed_before_store_lookup_when_feature_is_off() {
    let store = Arc::new(CountingVerifiedStore::default());
    let store_port: Arc<dyn VerifiedModelStorePort> = store.clone();
    let manifest = ModelManifest {
        version: 1,
        artifacts: Vec::new(),
    };

    let without_dylib = SileroVadScorer::from_verified_store(
        Path::new(r"C:\qa-secret-store\tenant-42\models"),
        store_port.as_ref(),
        &manifest,
        None,
    );
    assert_eq!(without_dylib.err(), Some(VadError::BackendUnavailable));

    let with_dylib = SileroVadScorer::from_verified_store(
        Path::new("/home/qa-secret-unix/tenant-99/models"),
        store_port.as_ref(),
        &manifest,
        Some(Path::new(r"C:\qa-secret-ort\onnxruntime.dll")),
    );
    assert_eq!(with_dylib.err(), Some(VadError::BackendUnavailable));

    assert_eq!(
        store.silero_calls.load(Ordering::SeqCst),
        0,
        "from_verified_store must fail closed before invoking locate_verified_silero"
    );
    assert_eq!(store.total_calls(), 0);
}

/// Phase 23-Local (D11): every `VadError` variant renders static user-safe
/// `Display` / `Debug` text with zero filesystem paths, OS messages, or secrets.
#[test]
fn vad_error_display_and_debug_are_d11_safe_with_zero_paths_or_secrets() {
    assert_send_sync::<VadError>();
    let variants = [
        VadError::BackendUnavailable,
        VadError::ModelMissing,
        VadError::RuntimeLoadFailed,
        VadError::InferenceFailed,
    ];
    let mut rendered_displays = Vec::new();
    for err in variants {
        let std_err: &dyn std::error::Error = &err;
        let display = std_err.to_string();
        let debug = format!("{err:?}");
        assert!(!display.trim().is_empty());
        assert!(!rendered_displays.contains(&display));
        rendered_displays.push(display.clone());

        for text in [&display, &debug] {
            for forbidden in [
                "/",
                "\\",
                "C:",
                "..",
                "qa-secret",
                "tenant-",
                "onnxruntime.dll",
                "sk-",
                "token",
                "key",
                "password",
                "Users",
                "AppData",
                "home",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "VadError leaked {forbidden:?}: {text:?}"
                );
            }
        }
    }
}
