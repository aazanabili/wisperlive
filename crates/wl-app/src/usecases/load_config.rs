//! `LoadConfig` — the Python `load_config`/`_normalized` pipeline, Phase 1
//! read-only edition:
//!
//! * corrupt or non-object input yields in-memory defaults and NEVER writes
//!   (A6 E10, binding Step 1.4);
//! * the K8 one-time secret rewrite is computed as a flag only — no write
//!   (binding C1);
//! * M1–M12 provider normalization rewrites the five provider keys in the
//!   VIEW before M13–M23 (Python `_normalized` order); the document keeps
//!   the stored bytes verbatim and `api_key` fields are never touched (M12);
//! * decrypt failures are typed + user-visible with the envelope preserved
//!   byte-identical in the document (D-1 / A6 E2/E3).

use std::str;

use wl_domain::config::document::{
    ConfigDocument, ParsedConfig, API_KEYS_PROTECTED, API_KEY_PROTECTED_LEGACY,
};
use wl_domain::config::managed::{
    base64_fallback_count, coerce_key_map, default_config, derive_current_key, migrate_legacy_key,
    needs_secret_rewrite, normalize_dictation_keys, resolve_provider_id, view_from_document,
};
use wl_domain::providers;
use wl_domain::{Map, SecretEnvelope, SecretString, SlotOrigin, Value};

use crate::events::DomainEvent;
use crate::ports::{ConfigStorePort, NoticePort, SecretProtectorPort};

/// Where the in-memory config came from (A3 §2 discovery contract). This
/// doubles as the CLI's exit-code classification: `Canonical`/`Legacy` = 0,
/// `ReadFailed` = 1, `Corrupt`/`NotAnObject` = 2, `Missing` = 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadOutcome {
    Canonical,
    Legacy,
    Missing,
    ReadFailed,
    Corrupt,
    NotAnObject,
}

/// Provenance-tracked current key (A6 E4 save rules).
pub enum CurrentKey {
    /// Plaintext in memory; `origin` decides fresh-protect vs byte-preserve.
    Available {
        plaintext: SecretString,
        origin: SlotOrigin,
    },
    /// A stored envelope could not be decrypted: the document keeps its bytes
    /// and the app holds NO key for this vendor (E2/E3, fail-closed D-1).
    Unavailable,
    /// Nothing was ever stored anywhere.
    Absent,
}

/// Result of a load. Deliberately has NO derived `Debug`: `view` may hold the
/// in-memory plaintext `api_key` and must never be formatted (A6 E7).
pub struct LoadedConfig {
    /// Authoritative raw document: unknown keys and envelope bytes verbatim.
    pub document: ConfigDocument,
    /// Normalized managed values (M1–M12 + M13–M23 + K1); may hold
    /// in-memory plaintext.
    pub view: Map<String, Value>,
    pub outcome: LoadOutcome,
    /// Resolved vendor id for key-map operations (K2/K3/K4 guard), derived
    /// from the normalized view — the `provider` bytes in the document are
    /// never rewritten.
    pub vendor: String,
    pub current_key: CurrentKey,
    /// K8 flag: first load of a plaintext/pre-map file. Phase 1 performs NO
    /// write (binding C1) — callers assert the flag only.
    pub needs_rewrite: bool,
    /// D9/D11: stored `base64:` entries this load — a count, never bytes.
    pub base64_fallback_count: usize,
}

pub struct LoadConfig<'a, S, P, N> {
    store: &'a S,
    protector: &'a P,
    notices: &'a N,
}

impl<'a, S, P, N> LoadConfig<'a, S, P, N>
where
    S: ConfigStorePort,
    P: SecretProtectorPort,
    N: NoticePort,
{
    pub fn new(store: &'a S, protector: &'a P, notices: &'a N) -> Self {
        Self {
            store,
            protector,
            notices,
        }
    }

    /// Canonical file → parse → normalize → K1/K2/K3 → K8 flag; on a missing
    /// canonical file, legacy candidates are read IN PLACE (no migration
    /// write in Phase 1); otherwise in-memory defaults. Never returns `Err`:
    /// failure always degrades to defaults with the file untouched.
    pub fn run(&self) -> LoadedConfig {
        match self.store.read_bytes() {
            Ok(Some(bytes)) => self
                .try_build(&bytes, LoadOutcome::Canonical, true)
                .unwrap_or_else(|| self.defaults(LoadOutcome::Corrupt)),
            Ok(None) => self.load_legacy_or_defaults(),
            Err(_) => {
                self.notices.notify(&DomainEvent::ConfigReadFailed);
                self.defaults(LoadOutcome::ReadFailed)
            }
        }
    }

    fn load_legacy_or_defaults(&self) -> LoadedConfig {
        for candidate in self.store.legacy_candidates() {
            let Ok(Some(bytes)) = self.store.read_legacy_bytes(&candidate) else {
                continue;
            };
            // A parse failure skips the candidate (Python `continue`); a
            // non-object candidate stops the search as `{}` does in Python.
            if let Some(loaded) = self.try_build(&bytes, LoadOutcome::Legacy, false) {
                return loaded;
            }
        }
        self.defaults(LoadOutcome::Missing)
    }

    /// Parse + build; `None` when this input is unusable (notices emitted).
    fn try_build(
        &self,
        bytes: &[u8],
        outcome: LoadOutcome,
        check_rewrite: bool,
    ) -> Option<LoadedConfig> {
        let text = match str::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                self.notices.notify(&DomainEvent::ConfigParseFailed);
                return None;
            }
        };
        match ConfigDocument::parse_json(text) {
            Ok(ParsedConfig::Object(document)) => {
                Some(self.build(document, outcome, check_rewrite))
            }
            Ok(ParsedConfig::NonObject) => {
                self.notices.notify(&DomainEvent::ConfigNotAnObject);
                Some(self.build(ConfigDocument::empty(), LoadOutcome::NotAnObject, false))
            }
            Err(_) => {
                self.notices.notify(&DomainEvent::ConfigParseFailed);
                None
            }
        }
    }

    fn defaults(&self, outcome: LoadOutcome) -> LoadedConfig {
        let mut view = default_config();
        normalize_dictation_keys(&mut view);
        let vendor = resolve_provider_id(view.get("provider"));
        LoadedConfig {
            document: ConfigDocument::empty(),
            view,
            outcome,
            vendor,
            current_key: CurrentKey::Absent,
            needs_rewrite: false,
            base64_fallback_count: 0,
        }
    }

    /// The `_normalized` pipeline (A3 §6), never raising and never writing.
    fn build(
        &self,
        document: ConfigDocument,
        outcome: LoadOutcome,
        check_rewrite: bool,
    ) -> LoadedConfig {
        // 1. Typed view: fresh defaults merged with the document's managed
        //    keys; unknown keys stay in the document for byte-exact writes.
        let mut view = view_from_document(&document);
        // 2. Vendor id (derived only — the stored `provider` in the document
        //    is untouched). M1–M3 is idempotent, so this id equals the one
        //    derived after step 4's provider normalization (Python derives
        //    it post-normalize; same result either way).
        let vendor = resolve_provider_id(view.get("provider"));
        // 3. Legacy single-key envelope: decrypt in memory. The raw bytes
        //    remain in the document (A3 §6 4a side channel = the document),
        //    so an undecryptable blob can be re-emitted verbatim on save.
        let (legacy_secret, legacy_failed) = match document.get(API_KEY_PROTECTED_LEGACY) {
            Some(Value::String(raw)) => {
                let envelope = SecretEnvelope::new(raw.clone());
                match self.protector.unprotect(&envelope) {
                    Ok(secret) => (Some(secret), false),
                    Err(error) => {
                        self.notice_unprotect_failure(error, &vendor);
                        (None, true)
                    }
                }
            }
            Some(_) => {
                // Type-invalid legacy value: preserve it, hold no plaintext.
                self.notices.notify(&DomainEvent::UnsupportedEnvelope {
                    vendor: vendor.clone(),
                });
                (None, true)
            }
            None => (None, false),
        };
        // 4. M1–M12 provider normalization, then M13–M23 (+K1 inside), on the
        //    typed view — the order Python `_normalized` runs them in; the
        //    document keeps the stored provider bytes for round-trip.
        providers::normalize_config(&mut view);
        normalize_dictation_keys(&mut view);
        // 5. D9/D11: ONE aggregated count over STORED entries (pre-K2), so a
        //    fresh migration cannot double-count within the same load.
        let count = base64_fallback_count(view.get(API_KEYS_PROTECTED));
        if count > 0 {
            self.notices
                .notify(&DomainEvent::Base64FallbackUsed { count });
        }
        // 6. K2 (K7 guard): legacy migrates only into an empty slot; a
        //    protect failure leaves the map unchanged (in-memory only — the
        //    Phase 1 load never writes: binding C1).
        let keys = migrate_legacy_key(
            coerce_key_map(view.get(API_KEYS_PROTECTED)),
            legacy_secret.as_ref().map(SecretString::expose),
            &vendor,
            |plaintext: &str| {
                self.protector
                    .protect(&SecretString::new(plaintext))
                    .map(|envelope| envelope.raw().to_owned())
            },
        );
        view.insert(API_KEYS_PROTECTED.to_owned(), Value::Object(keys.clone()));
        // 7. K3: an existing slot beats the legacy value; a decrypt failure
        //    is typed + noticed (D-1: never clobber, never silent "").
        let current_key = match derive_current_key(&keys, &vendor, |entry: &str| {
            self.protector
                .unprotect(&SecretEnvelope::new(entry.to_owned()))
        }) {
            Some(Ok(plaintext)) => CurrentKey::Available {
                plaintext,
                origin: SlotOrigin::DerivedFromEnvelope,
            },
            Some(Err(error)) => {
                self.notice_unprotect_failure(error, &vendor);
                CurrentKey::Unavailable
            }
            None => match legacy_secret {
                Some(plaintext) => CurrentKey::Available {
                    plaintext,
                    origin: SlotOrigin::LegacyInMemory,
                },
                None if legacy_failed => CurrentKey::Unavailable,
                None => CurrentKey::Absent,
            },
        };
        // 8. K8: flag only on the canonical file — Phase 1 never writes.
        let needs_rewrite = check_rewrite && needs_secret_rewrite(document.raw());
        LoadedConfig {
            document,
            view,
            outcome,
            vendor,
            current_key,
            needs_rewrite,
            base64_fallback_count: count,
        }
    }

    /// Map a typed decrypt failure onto its redacted user-visible notice
    /// (vendor id only — never bytes).
    fn notice_unprotect_failure(&self, error: crate::error::UnprotectError, vendor: &str) {
        use crate::error::UnprotectError;
        let event = match error {
            UnprotectError::UnsupportedEnvelope => DomainEvent::UnsupportedEnvelope {
                vendor: vendor.to_owned(),
            },
            UnprotectError::DecryptFailed | UnprotectError::InvalidEncoding => {
                DomainEvent::SecretDecryptFailed {
                    vendor: vendor.to_owned(),
                }
            }
        };
        self.notices.notify(&event);
    }
}
