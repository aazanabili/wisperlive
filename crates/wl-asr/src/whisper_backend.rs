//! Cached whisper.cpp execution helpers for `--features whisper` builds (Phase 23-Core).
//!
//! Separated from `cached.rs` so each production file stays compact (`<= 350` lines)
//! and feature-OFF builds compile cleanly with zero unused code.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};
use wl_app::{
    order_version_dirs, resolve_spec, AsrFailure, ModelManifest, ModelSpec, VerifiedModelStorePort,
    WordSpan,
};

use crate::live_words::extract_word_spans;

/// Bounded D12 adaptive-cadence sample window (`local_engine::RTF_WINDOW`).
pub(crate) const RTF_WINDOW: usize = 8;

/// Process-local cached GGML model (`PathBuf` + thread-safe `Arc<WhisperContext>`).
pub(crate) type ContextCache = Mutex<Option<(PathBuf, Arc<WhisperContext>)>>;

#[derive(Default)]
pub(crate) struct LiveState {
    pub(crate) active_model: Option<PathBuf>,
    pub(crate) rtf_samples: VecDeque<f64>,
}

pub(crate) fn clear_context_cache(cache: &ContextCache) {
    let mut guard = match cache.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = None;
}

pub(crate) fn has_cached_context(cache: &ContextCache) -> bool {
    let guard = match cache.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.is_some()
}

pub(crate) fn load_context(
    cache: &ContextCache,
    model_path: &Path,
) -> Result<Arc<WhisperContext>, AsrFailure> {
    validate_ggml_file(model_path)?;
    {
        let guard = match cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some((cached_path, ctx)) = guard.as_ref() {
            if cached_path == model_path {
                return Ok(Arc::clone(ctx));
            }
        }
    }
    let mut context_params = WhisperContextParameters::default();
    context_params.use_gpu(false);
    let loaded = WhisperContext::new_with_params(model_path, context_params)
        .map_err(|_| AsrFailure::ModelMissing)?;
    let shared = Arc::new(loaded);
    let mut guard = match cache.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = Some((model_path.to_path_buf(), Arc::clone(&shared)));
    Ok(shared)
}

pub(crate) fn transcribe_cached(
    cache: &ContextCache,
    model_path: &Path,
    samples_16k_mono: &[i16],
) -> Result<String, AsrFailure> {
    let context = load_context(cache, model_path)?;
    if samples_16k_mono.is_empty() {
        return Ok(String::new());
    }
    let mut state = context
        .create_state()
        .map_err(|_| AsrFailure::BackendUnavailable)?;
    let audio = pcm16_to_f32(samples_16k_mono);
    state
        .full(base_full_params(false), &audio)
        .map_err(|_| AsrFailure::BackendUnavailable)?;
    let mut transcript = String::new();
    for segment in state.as_iter() {
        let text = segment
            .to_str_lossy()
            .map_err(|_| AsrFailure::BackendUnavailable)?;
        transcript.push_str(&text);
    }
    Ok(transcript)
}

pub(crate) fn start_live_decoder(
    cache: &ContextCache,
    state_lock: &Mutex<LiveState>,
    store_dir: &Path,
    model_id: &str,
    verifier: Option<&(Arc<dyn VerifiedModelStorePort>, ModelManifest)>,
) -> Result<(), AsrFailure> {
    let model_path = match verifier {
        Some((store, manifest)) => {
            let spec = resolve_live_spec(model_id).ok_or(AsrFailure::ModelMissing)?;
            store
                .locate_verified_ggml(store_dir, manifest, spec.model_id)
                .map_err(|_| AsrFailure::ModelMissing)?
        }
        None => locate_ggml_for_live(store_dir, model_id)?,
    };
    let _ = load_context(cache, &model_path)?;
    let mut guard = match state_lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.active_model = Some(model_path);
    guard.rtf_samples.clear();
    Ok(())
}

pub(crate) fn decode_live_words(
    cache: &ContextCache,
    state_lock: &Mutex<LiveState>,
    samples_16k_mono: &[i16],
) -> Result<Vec<WordSpan>, AsrFailure> {
    let model_path = {
        let guard = match state_lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.active_model.clone().ok_or(AsrFailure::ModelMissing)?
    };
    if samples_16k_mono.is_empty() {
        return Ok(Vec::new());
    }
    let context = load_context(cache, &model_path)?;
    let mut whisper_state = context
        .create_state()
        .map_err(|_| AsrFailure::BackendUnavailable)?;
    let audio = pcm16_to_f32(samples_16k_mono);
    let started = Instant::now();
    whisper_state
        .full(base_full_params(true), &audio)
        .map_err(|_| AsrFailure::BackendUnavailable)?;
    let words = extract_word_spans(&context, &whisper_state)?;
    let audio_seconds = samples_16k_mono.len() as f64 / f64::from(crate::SAMPLE_RATE_HZ);
    if audio_seconds > 0.0 {
        let ratio = started.elapsed().as_secs_f64() / audio_seconds;
        if ratio.is_finite() && ratio > 0.0 {
            let mut guard = match state_lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if guard.rtf_samples.len() == RTF_WINDOW {
                guard.rtf_samples.pop_front();
            }
            guard.rtf_samples.push_back(ratio);
        }
    }
    Ok(words)
}

pub(crate) fn mean_rtf(state_lock: &Mutex<LiveState>) -> Option<f64> {
    let guard = match state_lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.rtf_samples.is_empty() {
        return None;
    }
    let sum: f64 = guard.rtf_samples.iter().copied().sum();
    Some(sum / guard.rtf_samples.len() as f64)
}

pub(crate) fn clear_live_state(cache: &ContextCache, state_lock: &Mutex<LiveState>) {
    clear_context_cache(cache);
    let mut guard = match state_lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.active_model = None;
    guard.rtf_samples.clear();
}

fn resolve_live_spec(model_id: &str) -> Option<ModelSpec> {
    match model_id {
        "whisper-base" | "fast" => Some(resolve_spec("fast", false)),
        "whisper-small" | "standard" => Some(resolve_spec("standard", false)),
        _ => None,
    }
}

fn locate_ggml_for_live(store_dir: &Path, model_id: &str) -> Result<PathBuf, AsrFailure> {
    let spec = resolve_live_spec(model_id).ok_or(AsrFailure::ModelMissing)?;
    let model_root = store_dir.join(spec.model_id);
    if model_root.join("model.bin").is_file() {
        return Err(AsrFailure::ModelMissing);
    }
    let flat = model_root.join(spec.model_file);
    if flat.is_file() {
        return Ok(flat);
    }
    let mut subdir_names = Vec::new();
    let entries = fs::read_dir(&model_root).map_err(|_| AsrFailure::ModelMissing)?;
    for entry in entries.flatten() {
        if matches!(entry.file_type(), Ok(kind) if kind.is_dir()) {
            if let Some(name) = entry.file_name().to_str() {
                subdir_names.push(name.to_owned());
            }
        }
    }
    for dir in order_version_dirs(&model_root, subdir_names) {
        if dir.join("model.bin").is_file() {
            return Err(AsrFailure::ModelMissing);
        }
        let candidate = dir.join(spec.model_file);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(AsrFailure::ModelMissing)
}

fn validate_ggml_file(model_path: &Path) -> Result<(), AsrFailure> {
    if model_path.as_os_str().is_empty() || !model_path.is_file() {
        return Err(AsrFailure::ModelMissing);
    }
    let is_ct2 = model_path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("model.bin"));
    if is_ct2 {
        return Err(AsrFailure::ModelMissing);
    }
    Ok(())
}

fn pcm16_to_f32(samples: &[i16]) -> Vec<f32> {
    samples
        .iter()
        .map(|&sample| f32::from(sample) / 32_768.0)
        .collect()
}

fn base_full_params(token_timestamps: bool) -> FullParams<'static, 'static> {
    let mut parameters = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    parameters.set_print_progress(false);
    parameters.set_print_realtime(false);
    parameters.set_print_special(false);
    parameters.set_print_timestamps(false);
    parameters.set_translate(false);
    parameters.set_language(None);
    parameters.set_token_timestamps(token_timestamps);
    parameters.set_split_on_word(token_timestamps);
    parameters
}
