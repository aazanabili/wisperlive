//! Use cases: config load (read-only in Phase 1), the guarded save, the
//! chunked dictation engine with its failure taxonomy, the shared stage-2
//! cleanup policy, the local dictation engine with its taxonomy, the quota
//! admission gate both engines run before dispatch, and the live engines
//! (cloud + LA-2 local) with the live failure taxonomy.

pub mod block_queue;
pub mod chunked_engine;
pub mod chunked_error;
pub mod cleanup;
pub mod desktop_lifecycle;
pub mod dictation_session;
pub mod live_cloud_engine;
pub mod live_error;
pub mod live_local_engine;
pub mod load_config;
pub mod local_engine;
pub mod local_error;
pub mod polish_engine;
pub mod quota_gate;
pub mod quota_persistence;
pub mod save_config;
pub mod segment_queue;
pub mod session_error;
pub mod session_factories;
pub mod session_loops;
pub mod session_preflight;
pub mod session_runtime;
pub mod session_worker;

pub use chunked_error::ChunkedError;
pub use desktop_lifecycle::{
    HotkeyController, IndicatorController, SingleInstanceGuard, TrayDispatcher,
};
pub use dictation_session::{DictationSession, QuotaSnapshot, QuotaWindowSnapshot};
pub use live_error::{LiveError, LiveStartError};
pub use polish_engine::{
    apply_polish, polish_last, PolishApplyOptions, PolishConfig, PolishError, PolishOutcome,
};
pub use quota_persistence::{load_quota_ledger, save_quota_ledger};
pub use session_factories::SessionFactories;
