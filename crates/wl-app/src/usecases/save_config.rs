//! `SaveConfig` — the guarded write path (library function only; there is no
//! CLI `save` subcommand in Phase 1: plan binding item 6).
//!
//! Fail-closed save rules (A6 E2/E4, A3 §7.2, D-1):
//!
//! * an envelope already stored in the document is written back BYTE-IDENTICAL
//!   unless we possess a key the user just set (`UserSet`) or no envelope
//!   exists yet for our plaintext (K2/K8 materialization);
//! * `Unavailable` slots never receive `protect("")` — the stored bytes stay
//!   untouched and no plaintext is emitted;
//! * `ProtectUnavailable` aborts BEFORE the store is touched, so no temp file
//!   is ever created on a failed protect (A6 E5/E8);
//! * the store refuses the resolved production config directory (binding C1):
//!   this use case only ever reaches explicit test/temp directories.

use wl_domain::config::document::{API_KEYS_PROTECTED, API_KEY_PROTECTED_LEGACY};
use wl_domain::config::managed::{coerce_key_map, disk_key_map};
use wl_domain::config::ordering::serialize_for_disk;
use wl_domain::{Map, SecretString, SlotOrigin, Value};

use crate::error::SaveError;
use crate::ports::{ConfigStorePort, SecretProtectorPort};
use crate::usecases::load_config::{CurrentKey, LoadedConfig};

pub struct SaveConfig<'a, S, P> {
    store: &'a S,
    protector: &'a P,
}

impl<'a, S, P> SaveConfig<'a, S, P>
where
    S: ConfigStorePort,
    P: SecretProtectorPort,
{
    pub fn new(store: &'a S, protector: &'a P) -> Self {
        Self { store, protector }
    }

    /// Serialize the canonical disk shape and hand it to the atomic writer.
    /// The production config path is refused inside the store (typed
    /// `SaveError::ProductionWriteForbidden`, no temp file created).
    pub fn run(&self, loaded: &LoadedConfig) -> Result<(), SaveError> {
        let vendor_slot = loaded.document.get(API_KEYS_PROTECTED);
        let slot_in_document = matches!(
            vendor_slot
                .and_then(Value::as_object)
                .and_then(|map| map.get(&loaded.vendor)),
            Some(Value::String(_))
        );
        let legacy_raw = loaded.document.get(API_KEY_PROTECTED_LEGACY);

        let (disk_keys, legacy_out) = match &loaded.current_key {
            // Fail-closed: preserve every stored byte verbatim (E2/D-1).
            CurrentKey::Unavailable => (
                coerce_key_map(loaded.view.get(API_KEYS_PROTECTED)),
                legacy_raw.cloned(),
            ),
            // Nothing stored: Python parity — the empty key is protected so
            // the on-disk shape matches a Python-written file exactly.
            CurrentKey::Absent => {
                let blob = self.fresh_blob("")?;
                (insert_slot(loaded, blob.clone()), Some(Value::String(blob)))
            }
            CurrentKey::Available { plaintext, origin } => {
                // E4: refresh ONLY when the user just set the key, or when no
                // envelope exists yet for our plaintext (K2/K8 migration).
                let materialize = matches!(origin, SlotOrigin::UserSet) || !slot_in_document;
                if materialize {
                    let blob = self.fresh_blob(plaintext.expose())?;
                    (insert_slot(loaded, blob.clone()), Some(Value::String(blob)))
                } else {
                    // Stored envelope stays byte-identical (A3 §7.2); the
                    // legacy mirror is only created when it was never there.
                    let legacy = match legacy_raw {
                        Some(value) => Some(value.clone()),
                        None => Some(Value::String(self.fresh_blob(plaintext.expose())?)),
                    };
                    (coerce_key_map(loaded.view.get(API_KEYS_PROTECTED)), legacy)
                }
            }
        };

        let content = serialize_for_disk(
            &loaded.view,
            &loaded.document,
            &disk_keys,
            legacy_out.as_ref(),
        )
        .map_err(|error| SaveError::Serialize(error.to_string()))?;
        self.store
            .write_atomic(content.as_bytes())
            .map_err(SaveError::from)
    }

    /// Fresh K4 blob. A protect failure aborts the whole save before any
    /// file or directory is created (A6 E5: never a base64/plaintext
    /// downgrade on Windows, never a partial write).
    fn fresh_blob(&self, plaintext: &str) -> Result<String, SaveError> {
        self.protector
            .protect(&SecretString::new(plaintext))
            .map(|envelope| envelope.raw().to_owned())
            .map_err(|_| SaveError::ProtectUnavailable)
    }
}

/// K4 slot write into the disk map (view-coerced base).
fn insert_slot(loaded: &LoadedConfig, blob: String) -> Map<String, Value> {
    disk_key_map(
        coerce_key_map(loaded.view.get(API_KEYS_PROTECTED)),
        &loaded.vendor,
        &blob,
    )
}
