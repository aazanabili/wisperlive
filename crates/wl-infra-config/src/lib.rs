//! Filesystem adapter: path resolution, the atomic writer (Python
//! `_atomic_write` parity), and the `ConfigStorePort` implementation.
//!
//! Phase 1 rule (binding C1): the production config directory is READ-ONLY —
//! both write entry points refuse it before creating any temp file or
//! directory, so no Rust write can race the shipping Python writer.

pub mod app_logging;
pub mod atomic_file;
pub mod config_store;
pub mod model_store;
pub mod paths;
pub mod quota_store;

pub use app_logging::{
    sanitize_basename, sanitize_log_line, RotatingFileLogger, LOG_BACKUP_COUNT, LOG_FILE_NAME,
    MAX_LOG_BYTES,
};
pub use config_store::ConfigStore;
pub use model_store::VerifiedModelStore;
pub use paths::{
    production_config_directory, production_config_path, production_quota_path, CONFIG_FILE,
    CONFIG_SUBDIR, QUOTA_FILE,
};
pub use quota_store::QuotaStore;
