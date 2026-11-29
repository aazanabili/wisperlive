//! Cached whisper.cpp ASR + LA-2 live word-timed decoder (Phase 23-Core).
//!
//! * Feature `whisper` stays OFF by default: both adapters fail closed with
//!   `AsrFailure::BackendUnavailable` so builds require zero C++/CMake tools.
//! * `CachedWhisperAsr` caches ONE `Arc<WhisperContext>` keyed by model path and
//!   drops the cache mutex BEFORE loading a model or running `state.full()`.
//! * `WhisperCppLiveDecoder` implements `LiveDecoderPort` read-only (`D7`:
//!   never downloads, rejects CT2 `model.bin` fail-closed) with bounded RTF.
//! * D11 redaction: manual `Debug` never prints paths, audio, or transcripts.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "whisper")]
use std::sync::Mutex;

use wl_app::{
    AsrEnginePort, AsrFailure, LiveDecoderPort, ModelManifest, VerifiedModelStorePort, WordSpan,
};

#[cfg(feature = "whisper")]
use crate::whisper_backend::{
    clear_context_cache, clear_live_state, decode_live_words, has_cached_context, mean_rtf,
    start_live_decoder, transcribe_cached, ContextCache, LiveState,
};

/// Cached `AsrEnginePort` over whisper.cpp (`Arc<WhisperContext>` per model).
pub struct CachedWhisperAsr {
    #[cfg(feature = "whisper")]
    cache: ContextCache,
    #[cfg(not(feature = "whisper"))]
    _disabled: (),
}

impl CachedWhisperAsr {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "whisper")]
            cache: Mutex::new(None),
            #[cfg(not(feature = "whisper"))]
            _disabled: (),
        }
    }

    /// Release any cached `WhisperContext` so memory can be reclaimed on close.
    pub fn clear_cache(&self) {
        #[cfg(feature = "whisper")]
        clear_context_cache(&self.cache);
    }

    /// Whether a GGML context is currently resident in memory.
    pub fn has_cached_model(&self) -> bool {
        #[cfg(feature = "whisper")]
        {
            has_cached_context(&self.cache)
        }
        #[cfg(not(feature = "whisper"))]
        {
            false
        }
    }
}

impl Default for CachedWhisperAsr {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for CachedWhisperAsr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CachedWhisperAsr")
            .field("has_cached_model", &self.has_cached_model())
            .finish()
    }
}

impl AsrEnginePort for CachedWhisperAsr {
    #[cfg(feature = "whisper")]
    fn probe_backend(&self) -> Result<(), AsrFailure> {
        Ok(())
    }

    #[cfg(not(feature = "whisper"))]
    fn probe_backend(&self) -> Result<(), AsrFailure> {
        Err(AsrFailure::BackendUnavailable)
    }

    #[cfg(not(feature = "whisper"))]
    fn transcribe_pcm16(
        &self,
        _model_path: &Path,
        _samples_16k_mono: &[i16],
    ) -> Result<String, AsrFailure> {
        Err(AsrFailure::BackendUnavailable)
    }

    #[cfg(feature = "whisper")]
    fn transcribe_pcm16(
        &self,
        model_path: &Path,
        samples_16k_mono: &[i16],
    ) -> Result<String, AsrFailure> {
        transcribe_cached(&self.cache, model_path, samples_16k_mono)
    }
}

/// Word-timed LA-2 live decoder backed by `CachedWhisperAsr`.
pub struct WhisperCppLiveDecoder {
    #[cfg_attr(not(feature = "whisper"), allow(dead_code))]
    store_dir: PathBuf,
    asr: CachedWhisperAsr,
    #[cfg_attr(not(feature = "whisper"), allow(dead_code))]
    verifier: Option<(Arc<dyn VerifiedModelStorePort>, ModelManifest)>,
    #[cfg(feature = "whisper")]
    state: Mutex<LiveState>,
}

impl WhisperCppLiveDecoder {
    pub fn new(store_dir: impl Into<PathBuf>) -> Self {
        Self {
            store_dir: store_dir.into(),
            asr: CachedWhisperAsr::new(),
            verifier: None,
            #[cfg(feature = "whisper")]
            state: Mutex::new(LiveState::default()),
        }
    }

    /// Enforce streaming SHA-256 & size verification through `VerifiedModelStorePort`
    /// before caching/loading any GGML model file.
    pub fn with_verified_store(
        store_dir: impl Into<PathBuf>,
        store: Arc<dyn VerifiedModelStorePort>,
        manifest: ModelManifest,
    ) -> Self {
        Self {
            store_dir: store_dir.into(),
            asr: CachedWhisperAsr::new(),
            verifier: Some((store, manifest)),
            #[cfg(feature = "whisper")]
            state: Mutex::new(LiveState::default()),
        }
    }

    pub fn clear_cache(&self) {
        #[cfg(feature = "whisper")]
        clear_live_state(&self.asr.cache, &self.state);
        #[cfg(not(feature = "whisper"))]
        self.asr.clear_cache();
    }
}

impl fmt::Debug for WhisperCppLiveDecoder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WhisperCppLiveDecoder")
            .field("store_dir", &"<redacted>")
            .field("has_cached_model", &self.asr.has_cached_model())
            .field("has_verified_store", &self.verifier.is_some())
            .finish()
    }
}

impl LiveDecoderPort for WhisperCppLiveDecoder {
    #[cfg(not(feature = "whisper"))]
    fn start(&self, _model_id: &str) -> Result<(), AsrFailure> {
        Err(AsrFailure::BackendUnavailable)
    }

    #[cfg(feature = "whisper")]
    fn start(&self, model_id: &str) -> Result<(), AsrFailure> {
        start_live_decoder(
            &self.asr.cache,
            &self.state,
            &self.store_dir,
            model_id,
            self.verifier.as_ref(),
        )
    }

    #[cfg(not(feature = "whisper"))]
    fn decode_words(&self, _samples_16k_mono: &[i16]) -> Result<Vec<WordSpan>, AsrFailure> {
        Err(AsrFailure::BackendUnavailable)
    }

    #[cfg(feature = "whisper")]
    fn decode_words(&self, samples_16k_mono: &[i16]) -> Result<Vec<WordSpan>, AsrFailure> {
        decode_live_words(&self.asr.cache, &self.state, samples_16k_mono)
    }

    #[cfg(not(feature = "whisper"))]
    fn estimated_rtf(&self) -> Option<f64> {
        None
    }

    #[cfg(feature = "whisper")]
    fn estimated_rtf(&self) -> Option<f64> {
        mean_rtf(&self.state)
    }
}
