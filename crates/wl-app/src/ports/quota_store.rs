//! Outbound port for persisted `quota_state.json` storage (A3 s2.5, Phase 25).

use crate::error::StoreError;

/// Persistence boundary for `quota_state.json` (implemented in `wl-infra-config`).
/// Zero production-directory writes remain enforced inside the adapter.
pub trait QuotaStorePort: Send + Sync {
    /// Read raw JSON bytes from `<dir>/quota_state.json`, or `None` when absent.
    fn read_bytes(&self) -> Result<Option<Vec<u8>>, StoreError>;
    /// Atomically replace `<dir>/quota_state.json` (never touching production dir).
    fn write_atomic(&self, bytes: &[u8]) -> Result<(), StoreError>;
}
