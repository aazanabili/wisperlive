//! Injected port seams, factories, and engine runners for [`super::DictationSession`].

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use wl_domain::{
    min_segment_seconds, ModelManifest, SessionConfig, SessionState, VadConfig, MAX_PCM_RING_BYTES,
};

use crate::ports::live_decoder::LiveDecoderPort;
use crate::ports::live_stream::{LiveSeams, LiveStreamEngine};
use crate::ports::live_transport::LiveTransportPort;
use crate::ports::{
    AsrEnginePort, AudioCapturePort, NullSessionUi, ProviderGatewayPort, SessionUiPort,
    VadScorerPort, VerifiedModelStorePort,
};
use crate::usecases::block_queue::BlockQueue;
use crate::usecases::chunked_engine::ChunkedEngine;
use crate::usecases::live_cloud_engine::LiveCloudEngine;
use crate::usecases::live_local_engine::LiveLocalEngine;
use crate::usecases::local_engine::LocalEngine;
use crate::usecases::quota_gate::{Clock, SharedQuotaGate};
use crate::usecases::segment_queue::{lock_unpoison, SessionTyperPort};
use crate::usecases::session_error::{
    chunked_config_from, live_config_from, local_config_from, ArcAsr, ArcGateway,
    SessionPreflightError, SessionSegmentEngine, SessionStartError,
};
use crate::usecases::session_loops::{spawn_live_threads, spawn_segment_threads};
use crate::usecases::session_runtime::{FallbackPasteFn, SessionMutable, SessionShared};
use crate::usecases::session_worker::WorkerRunner;

const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(240);
const DEFAULT_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

pub type SegmentEngineFactoryFn = Box<
    dyn Fn(&SessionConfig, &SharedQuotaGate) -> Vec<Box<dyn SessionSegmentEngine>> + Send + Sync,
>;
pub type LiveEngineFactoryFn =
    Box<dyn Fn(&SessionConfig, &SharedQuotaGate) -> Box<dyn LiveStreamEngine + Send> + Send + Sync>;
pub type VadScorerFactoryFn = Box<dyn Fn(&SessionConfig) -> Box<dyn VadScorerPort> + Send + Sync>;
pub type TyperFactoryFn = Box<dyn Fn(&SessionConfig) -> Arc<dyn SessionTyperPort> + Send + Sync>;

/// Injected infrastructure ports & test seams for [`super::DictationSession`].
pub struct SessionFactories {
    pub capture: Arc<dyn AudioCapturePort>,
    pub asr: Option<Arc<dyn AsrEnginePort + Send + Sync>>,
    pub live_decoder: Option<Arc<dyn LiveDecoderPort>>,
    pub live_transport: Option<Arc<dyn LiveTransportPort>>,
    pub gateway: Arc<dyn ProviderGatewayPort + Send + Sync>,
    pub ui: Arc<dyn SessionUiPort>,
    pub clock: Clock,
    pub utc_offset_secs: i32,
    pub drain_timeout: Duration,
    pub join_timeout: Duration,
    pub ring_cap_bytes: usize,
    pub vad_config: VadConfig,
    pub fallback_paste: Option<FallbackPasteFn>,
    pub segment_engine_factory: Option<SegmentEngineFactoryFn>,
    pub live_engine_factory: Option<LiveEngineFactoryFn>,
    pub vad_scorer_factory: Option<VadScorerFactoryFn>,
    pub typer_factory: Option<TyperFactoryFn>,
    pub verified_store: Option<(Arc<dyn VerifiedModelStorePort>, ModelManifest)>,
}

impl SessionFactories {
    pub fn with_ports(
        capture: Arc<dyn AudioCapturePort>,
        gateway: Arc<dyn ProviderGatewayPort + Send + Sync>,
    ) -> Self {
        Self {
            capture,
            asr: None,
            live_decoder: None,
            live_transport: None,
            gateway,
            ui: Arc::new(NullSessionUi),
            clock: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64)
            }),
            utc_offset_secs: 0,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            join_timeout: DEFAULT_JOIN_TIMEOUT,
            ring_cap_bytes: MAX_PCM_RING_BYTES,
            vad_config: VadConfig::default(),
            fallback_paste: None,
            segment_engine_factory: None,
            live_engine_factory: None,
            vad_scorer_factory: None,
            typer_factory: None,
            verified_store: None,
        }
    }

    /// Enforce streaming SHA-256 / byte-size verification through
    /// `VerifiedModelStorePort` before arming any local engine (HN-RS23-04).
    pub fn with_verified_store(
        mut self,
        store: Arc<dyn VerifiedModelStorePort>,
        manifest: ModelManifest,
    ) -> Self {
        self.verified_store = Some((store, manifest));
        self
    }

    pub fn build_segment_runners(
        &self,
        mode: &str,
        snapshot: &SessionConfig,
        quota: &SharedQuotaGate,
    ) -> Result<Vec<WorkerRunner>, SessionStartError> {
        if let Some(factory) = &self.segment_engine_factory {
            return Ok(factory(snapshot, quota)
                .into_iter()
                .map(|engine| WorkerRunner::Custom {
                    engine,
                    quota: Arc::clone(quota),
                })
                .collect());
        }
        if mode == "chunked" {
            let gw = ArcGateway(Arc::clone(&self.gateway));
            let cfg = chunked_config_from(snapshot);
            ChunkedEngine::new(&gw, Arc::clone(quota))
                .start(cfg.clone())
                .map_err(SessionStartError::Chunked)?;
            return Ok((0..2)
                .map(|_| WorkerRunner::Chunked {
                    gateway: Arc::clone(&self.gateway),
                    config: cfg.clone(),
                    quota: Arc::clone(quota),
                })
                .collect());
        }
        let asr = self.asr.as_ref().ok_or(SessionStartError::Preflight(
            SessionPreflightError::LocalBackendUnavailable,
        ))?;
        let asr_wrap = ArcAsr(Arc::clone(asr));
        let gw_wrap = ArcGateway(Arc::clone(&self.gateway));
        let cfg = local_config_from(snapshot);
        // HN-RS23-07 (Design A): skipping verification is a typed fail-closed
        // error, never a silent `LocalEngine::new` fallback. Checked BEFORE any
        // engine construction / capture arming (HN-RS23-04 ordering).
        let (store, manifest) =
            self.verified_store
                .as_ref()
                .ok_or(SessionStartError::Preflight(
                    SessionPreflightError::VerifiedModelStoreRequired,
                ))?;
        let mut engine = LocalEngine::with_verified_store(
            &asr_wrap,
            &gw_wrap,
            Arc::clone(quota),
            store.as_ref(),
            manifest.clone(),
        );
        engine
            .start(cfg.clone())
            .map_err(SessionStartError::Local)?;
        Ok(vec![WorkerRunner::Local {
            asr: Arc::clone(asr),
            gateway: Arc::clone(&self.gateway),
            config: cfg,
            quota: Arc::clone(quota),
            verified_store: (Arc::clone(store), manifest.clone()),
        }])
    }

    pub fn build_live_engine(
        &self,
        shared: &Arc<SessionShared>,
        snapshot: &SessionConfig,
        engine_id: &str,
        quota: &SharedQuotaGate,
    ) -> Box<dyn LiveStreamEngine + Send> {
        if let Some(factory) = &self.live_engine_factory {
            return factory(snapshot, quota);
        }
        if engine_id == "local" {
            return Box::new(LiveLocalEngine::new(self.live_decoder.clone()));
        }
        let engine = LiveCloudEngine::new(
            engine_id,
            self.live_transport.clone(),
            Arc::clone(quota),
            LiveSeams::default(),
        );
        engine.set_degraded_sink(SessionShared::live_degraded_sink(shared));
        Box::new(engine)
    }

    pub fn build_scorer(&self, snapshot: &SessionConfig) -> Box<dyn VadScorerPort> {
        if let Some(factory) = &self.vad_scorer_factory {
            return factory(snapshot);
        }
        Box::new(SilentFallbackScorer)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_pipeline(
        &self,
        shared: &Arc<SessionShared>,
        threads: &mut Vec<JoinHandle<()>>,
        mode: &str,
        resolved: &str,
        snapshot: SessionConfig,
        engine_id: String,
        quota: SharedQuotaGate,
    ) -> Result<Arc<BlockQueue>, SessionStartError> {
        shared.aborted.store(false, Ordering::SeqCst);
        {
            let mut guard = lock_unpoison(&shared.mutable);
            let history = std::mem::take(&mut guard.last_dictation);
            *guard = SessionMutable {
                state: SessionState::Idle,
                last_dictation: history,
                ..SessionMutable::default()
            };
        }
        *lock_unpoison(&shared.snapshot) = Some(snapshot.clone());
        *lock_unpoison(&shared.engine_id) = engine_id.clone();
        *lock_unpoison(&shared.quota) = Some(Arc::clone(&quota));

        let mut vad_cfg = self.vad_config;
        vad_cfg.min_segment_s = if mode == "chunked" {
            min_segment_seconds(Some(resolved))
        } else {
            0.0
        };
        let block_q = Arc::new(BlockQueue::default());
        let typer = self.typer_factory.as_ref().map(|f| f(&snapshot));
        if let Some(ref actor) = typer {
            actor.start();
        }
        *lock_unpoison(&shared.typer) = typer;
        let scorer = self.build_scorer(&snapshot);
        if mode == "live" {
            let mut live = self.build_live_engine(shared, &snapshot, &engine_id, &quota);
            let emit_fn = SessionShared::make_live_emit(shared);
            if let Err(err) = live.start(live_config_from(&snapshot), emit_fn) {
                shared.stop_typer();
                return Err(SessionStartError::Live(err));
            }
            if let Err(err) = self.arm_capture(shared, &block_q) {
                live.close();
                return Err(err);
            }
            spawn_live_threads(threads, shared, live, vad_cfg, Arc::clone(&block_q), scorer);
        } else {
            let runners = match self.build_segment_runners(mode, &snapshot, &quota) {
                Ok(runners) => runners,
                Err(err) => {
                    shared.stop_typer();
                    return Err(err);
                }
            };
            self.arm_capture(shared, &block_q)?;
            spawn_segment_threads(
                threads,
                shared,
                runners,
                &snapshot,
                vad_cfg,
                Arc::clone(&block_q),
                scorer,
                self.ring_cap_bytes,
            );
        }
        Ok(block_q)
    }

    fn arm_capture(
        &self,
        shared: &SessionShared,
        block_q: &Arc<BlockQueue>,
    ) -> Result<(), SessionStartError> {
        let sink_q = Arc::clone(block_q);
        let on_block = Arc::new(move |bytes: Vec<u8>| {
            sink_q.offer(bytes);
        });
        if let Err(err) = self.capture.start_block_stream(on_block) {
            shared.stop_typer();
            return Err(SessionStartError::Recorder(err));
        }
        let mut guard = lock_unpoison(&shared.mutable);
        guard.state = SessionState::Recording;
        guard.workers_done = false;
        drop(guard);
        self.ui.set_processing(true);
        Ok(())
    }
}

struct SilentFallbackScorer;

impl VadScorerPort for SilentFallbackScorer {
    fn score_window(&mut self, _samples_512: &[f32]) -> f32 {
        0.0
    }
}
