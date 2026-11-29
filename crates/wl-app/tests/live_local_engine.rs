//! A6 §6 C6 + §8 (local halves) — headless `LiveLocalEngine` suite
//! (proposal a6-live §6/§8; Tier 3, QA-owned).
//!
//! The local LA-2 driver has NO reconnect/resume (R8), NEVER downloads a
//! model (D7 — readiness is only *probed* through the injected
//! [`LiveDecoderPort`]), and its start gate fails closed when the adapter is
//! absent. No network, no model file, no provider call exists in this file:
//! every decoder verdict is scripted below. Scope fence: behaviour vectors
//! ONLY — no parity row is opened or marked.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use wl_app::ports::live_decoder::LiveDecoderPort;
use wl_app::ports::live_stream::{EmitFn, LiveClock};
use wl_app::ports::{AsrFailure, LiveEngineConfig, LiveStreamEngine};
use wl_app::usecases::live_error::{LiveStartError, LOCAL_BACKEND_MESSAGE};
use wl_app::usecases::live_local_engine::LiveLocalEngine;
use wl_domain::dictation::{EmissionOut, WordSpan};
use wl_domain::live::DEFAULT_INTERVAL;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn silent_emit() -> EmitFn {
    Arc::new(|_emission: EmissionOut| {})
}

fn monotonic_clock() -> LiveClock {
    let base = Instant::now();
    Arc::new(move || base.elapsed().as_millis() as u64)
}

fn local_config(model_size: &str) -> LiveEngineConfig {
    LiveEngineConfig {
        model_size: model_size.to_owned(),
        gemini_enabled: false,
        api_keys: BTreeMap::new(),
    }
}

/// Scripted `LiveDecoderPort`: records every `start` (the ONLY readiness
/// seam — this type has no download/fetch method at all, which is how D7 is
/// structurally true) and replays scripted verdicts.
#[derive(Default)]
struct FakeDecoder {
    started_with: Mutex<Vec<String>>,
    start_verdicts: Mutex<VecDeque<Result<(), AsrFailure>>>,
    decodes: AtomicUsize,
}

impl FakeDecoder {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn script_starts(&self, verdicts: Vec<Result<(), AsrFailure>>) {
        *lock(&self.start_verdicts) = verdicts.into();
    }

    fn start_models(&self) -> Vec<String> {
        lock(&self.started_with).clone()
    }

    fn decode_count(&self) -> usize {
        self.decodes.load(Ordering::SeqCst)
    }
}

impl LiveDecoderPort for FakeDecoder {
    fn start(&self, model_id: &str) -> Result<(), AsrFailure> {
        lock(&self.started_with).push(model_id.to_owned());
        lock(&self.start_verdicts).pop_front().unwrap_or(Ok(()))
    }

    fn decode_words(&self, _samples_16k_mono: &[i16]) -> Result<Vec<WordSpan>, AsrFailure> {
        self.decodes.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }

    fn estimated_rtf(&self) -> Option<f64> {
        // Honest unknown: the cadence must keep its current value.
        None
    }
}

fn decoder_port(decoder: &Arc<FakeDecoder>) -> Arc<dyn LiveDecoderPort> {
    decoder.clone()
}

#[test]
fn an_absent_decoder_fails_closed_without_arming_and_all_calls_stay_guarded() {
    let mut engine = LiveLocalEngine::new(None);
    let verdict = engine
        .start(local_config("auto"), silent_emit())
        .expect_err("no adapter must fail closed");
    assert_eq!(
        verdict,
        LiveStartError::EngineUnavailable {
            message: LOCAL_BACKEND_MESSAGE,
            reason: "local decoder not installed"
        }
    );
    assert_eq!(verdict.to_string(), LOCAL_BACKEND_MESSAGE);

    // §8.3 class guards: total, bounded no-ops on a never-started engine.
    engine.push_audio(&[0_u8; 640]);
    engine.flush();
    engine.close();
    engine.close(); // idempotent
}

#[test]
fn a_missing_model_is_typed_and_the_adapter_is_only_probed_never_downloaded() {
    let decoder = FakeDecoder::new();
    decoder.script_starts(vec![Err(AsrFailure::ModelMissing)]);
    let mut engine = LiveLocalEngine::new(Some(decoder_port(&decoder)));

    let verdict = engine
        .start(local_config("standard"), silent_emit())
        .expect_err("a missing model must fail closed");
    assert_eq!(
        verdict,
        LiveStartError::ModelNotDownloaded {
            model_id: "whisper-base".to_owned()
        }
    );
    // The conservative probe tier (capability_probe → false) resolves `base`
    // for every non-fast size: no ISA claim, no whisper-small surprise, and
    // exactly ONE read-only readiness probe.
    assert_eq!(
        decoder.start_models(),
        vec!["whisper-base".to_owned()],
        "readiness is probed once, never fetched (D7)"
    );
    assert_eq!(
        decoder.decode_count(),
        0,
        "nothing decoded before a good start"
    );
    engine.close();
}

#[test]
fn backend_and_samplerate_failures_map_to_typed_start_verdicts() {
    let decoder = FakeDecoder::new();
    decoder.script_starts(vec![Err(AsrFailure::BackendUnavailable)]);
    let mut engine = LiveLocalEngine::new(Some(decoder_port(&decoder)));
    assert_eq!(
        engine
            .start(local_config("auto"), silent_emit())
            .expect_err("unavailable backend fails closed"),
        LiveStartError::EngineUnavailable {
            message: LOCAL_BACKEND_MESSAGE,
            reason: "local backend unavailable"
        }
    );
    engine.close();

    let decoder = FakeDecoder::new();
    decoder.script_starts(vec![Err(AsrFailure::BadSampleRate)]);
    let mut engine = LiveLocalEngine::new(Some(decoder_port(&decoder)));
    assert_eq!(
        engine
            .start(local_config("auto"), silent_emit())
            .expect_err("bad sample rate fails closed"),
        LiveStartError::EngineUnavailable {
            message: LOCAL_BACKEND_MESSAGE,
            reason: "bad sample rate"
        }
    );
    engine.close();
}

#[test]
fn start_is_idempotent_push_and_flush_stay_bounded_and_close_is_idempotent() {
    let decoder = FakeDecoder::new();
    let mut engine = LiveLocalEngine::with_clock(Some(decoder_port(&decoder)), monotonic_clock());

    engine
        .start(local_config("auto"), silent_emit())
        .expect("a ready adapter must arm the engine");
    assert_eq!(
        decoder.start_models(),
        vec!["whisper-base".to_owned()],
        "first start resolves the tier once"
    );

    // Python L120-121: a running engine ignores a second start entirely.
    engine
        .start(local_config("auto"), silent_emit())
        .expect("start is idempotent while running");
    assert_eq!(
        decoder.start_models().len(),
        1,
        "idempotent start must not re-probe the backend"
    );

    assert_eq!(
        engine.decode_interval(),
        DEFAULT_INTERVAL,
        "the cadence starts at the §3.3 default"
    );

    engine.push_audio(&[0_u8; 3_200]); // synthetic silence, memory only
    engine.flush(); // bounded confirm-all: returns once the emission is delivered
    assert!(
        decoder.decode_count() >= 1,
        "the flush must have driven at least one decode"
    );
    assert_eq!(
        engine.decode_interval(),
        DEFAULT_INTERVAL,
        "rtf=None keeps the current cadence (honest unknown, §8.6)"
    );

    engine.close();
    engine.close(); // idempotent teardown
    assert!(
        decoder.decode_count() >= 1,
        "the decode thread ran and was reaped"
    );
}
