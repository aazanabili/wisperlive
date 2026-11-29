//! Polish / translate-last-dictation over [`crate::SpanRegistry`] (`polish_engine.py` parity, D3/U3).
//!
//! Default `polish_mode = "insert"` pastes a fresh insert via clipboard;
//! `"replace-experimental"` selects back ONLY on Windows while focus is provably
//! unchanged AND the registry holds an unexpired valid span — otherwise it
//! automatically falls back to safe insert. Stage-2 errors propagate untouched
//! (never falling back to raw transcript text).

use std::collections::BTreeMap;
use std::fmt;

use wl_domain::{finish_transcript, SessionConfig};

use crate::error::InjectionError;
use crate::injection::session_clipboard::{OwnedSessionClipboard, SessionClipboard};
use crate::injection::span_registry::SpanRegistry;
use crate::injection::typer_actor::TyperActor;
use crate::ports::{ForegroundPort, ProviderGatewayPort};

use super::cleanup::{run_stage2, stage2_error_copy, Stage2Config, Stage2Error};
use super::segment_queue::SessionTyperPort;

pub const INSERT_MODE: &str = "insert";
pub const REPLACE_EXPERIMENTAL: &str = "replace-experimental";

/// Result of applying polished text to the target app (`polish_engine.apply_polish`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolishOutcome {
    Insert,
    Replace,
    None,
}

/// D11-safe error surface for `polish_last` (no transcript, key, or URL).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolishError {
    Stage2(Stage2Error),
    Injection(InjectionError),
}

impl fmt::Display for PolishError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PolishError::Stage2(err) => formatter.write_str(&stage2_error_copy(err)),
            PolishError::Injection(err) => write!(formatter, "{err}"),
        }
    }
}

impl std::error::Error for PolishError {}

impl From<Stage2Error> for PolishError {
    fn from(value: Stage2Error) -> Self {
        PolishError::Stage2(value)
    }
}

impl From<InjectionError> for PolishError {
    fn from(value: InjectionError) -> Self {
        PolishError::Injection(value)
    }
}

/// Borrowed polish configuration projection (manual `Debug` redacts `api_keys`, D11).
#[derive(Clone, Copy)]
pub struct PolishConfig<'a> {
    pub cleanup_mode: &'a str,
    pub cleanup_model: &'a str,
    pub post_model: &'a str,
    pub provider_id: &'a str,
    pub provider_base_url: &'a str,
    pub target_language: &'a str,
    pub polish_mode: &'a str,
    pub gemini_enabled: bool,
    pub api_keys: &'a BTreeMap<String, String>,
}

impl<'a> PolishConfig<'a> {
    pub fn from_session(config: &'a SessionConfig) -> Self {
        Self {
            cleanup_mode: &config.cleanup_mode,
            cleanup_model: &config.cleanup_model,
            post_model: &config.post_model,
            provider_id: &config.provider_id,
            provider_base_url: &config.provider_base_url,
            target_language: &config.target_language,
            polish_mode: &config.polish_mode,
            gemini_enabled: config.gemini_enabled,
            api_keys: &config.api_keys,
        }
    }

    fn stage2_config(&self) -> Stage2Config<'a> {
        Stage2Config {
            cleanup_mode: self.cleanup_mode,
            cleanup_model: self.cleanup_model,
            post_model: self.post_model,
            provider_id: self.provider_id,
            provider_base_url: self.provider_base_url,
            target_language: self.target_language,
            gemini_enabled: self.gemini_enabled,
            api_keys: self.api_keys,
        }
    }
}

impl fmt::Debug for PolishConfig<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PolishConfig")
            .field("cleanup_mode", &self.cleanup_mode)
            .field("cleanup_model", &self.cleanup_model)
            .field("post_model", &self.post_model)
            .field("provider_id", &self.provider_id)
            .field("provider_base_url", &self.provider_base_url)
            .field("target_language", &self.target_language)
            .field("polish_mode", &self.polish_mode)
            .field("gemini_enabled", &self.gemini_enabled)
            .field("api_keys", &"<redacted>")
            .finish()
    }
}

/// Abstract clipboard insert-and-paste target shared by [`apply_polish`],
/// [`OwnedSessionClipboard`], [`SessionClipboard`], and [`TyperActor`].
pub trait PolishClipboardSink {
    fn put_and_paste_text(&mut self, text: &str) -> Result<(), InjectionError>;
}

impl PolishClipboardSink for OwnedSessionClipboard {
    fn put_and_paste_text(&mut self, text: &str) -> Result<(), InjectionError> {
        self.put_and_paste(text)
    }
}

impl PolishClipboardSink for SessionClipboard<'_> {
    fn put_and_paste_text(&mut self, text: &str) -> Result<(), InjectionError> {
        self.put_and_paste(text)
    }
}

impl<F: ForegroundPort + Send + Sync + 'static> PolishClipboardSink for &TyperActor<F> {
    fn put_and_paste_text(&mut self, text: &str) -> Result<(), InjectionError> {
        self.paste_clipboard(text)
    }
}

/// Contextual knobs passed to [`apply_polish`] (`mode`, unchanged focus proof, clock, platform).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolishApplyOptions<'a> {
    pub mode: &'a str,
    pub focus_unchanged: bool,
    pub now_epoch: i64,
    pub on_windows: bool,
}

/// U.3/D3 apply: safe `Insert` by default; `Replace` ONLY when mode is
/// `replace-experimental` on Windows with proven unchanged focus and a valid
/// registry span, and even then any tap/type failure falls back cleanly to `Insert`.
pub fn apply_polish<C, Tap, Type>(
    cleaned_text: &str,
    registry: &SpanRegistry,
    options: PolishApplyOptions<'_>,
    mut tap_back: Tap,
    mut type_text: Type,
    clipboard: &mut C,
) -> Result<PolishOutcome, InjectionError>
where
    C: PolishClipboardSink,
    Tap: FnMut(i32) -> Result<(), InjectionError>,
    Type: FnMut(&str) -> Result<(), InjectionError>,
{
    if cleaned_text.is_empty() {
        return Ok(PolishOutcome::None);
    }
    let span = registry.latest_valid_default(options.now_epoch);
    let replace_ok = options.mode == REPLACE_EXPERIMENTAL
        && options.on_windows
        && options.focus_unchanged
        && span.is_some();
    if let (true, Some(span)) = (replace_ok, span) {
        if let Ok(len) = i32::try_from(span.length) {
            if tap_back(len).is_ok() && type_text(cleaned_text).is_ok() {
                registry.invalidate_all();
                return Ok(PolishOutcome::Replace);
            }
        }
    }
    clipboard.put_and_paste_text(cleaned_text)?;
    registry.invalidate_all();
    Ok(PolishOutcome::Insert)
}

/// U.4 entry: re-run stage-2 cleanup (`off` returns verbatim; `cloud` and
/// `local-ollama` share [`run_stage2`]) over `last_text`, then [`apply_polish`].
pub fn polish_last<G, F>(
    last_text: &str,
    actor: &TyperActor<F>,
    gateway: &G,
    config: &PolishConfig<'_>,
    now_epoch: i64,
    on_windows: bool,
) -> Result<PolishOutcome, PolishError>
where
    G: ProviderGatewayPort,
    F: ForegroundPort + Send + Sync + 'static,
{
    let cleaned = finish_transcript(config.cleanup_mode, last_text, |raw| {
        run_stage2(gateway, &config.stage2_config(), raw)
    })?;
    let mut actor_sink = actor;
    let outcome = apply_polish(
        &cleaned,
        actor.registry().as_ref(),
        PolishApplyOptions {
            mode: config.polish_mode,
            focus_unchanged: actor.focus_guard().unchanged(),
            now_epoch,
            on_windows,
        },
        |count| actor.tap_back(count),
        |text| actor.type_text(text),
        &mut actor_sink,
    )?;
    Ok(outcome)
}

impl PolishClipboardSink for &dyn SessionTyperPort {
    fn put_and_paste_text(&mut self, text: &str) -> Result<(), InjectionError> {
        self.paste_clipboard(text)
    }
}

/// Object-safe session variant of [`polish_last`] operating on the surviving
/// [`SessionTyperPort`] handle held by [`super::DictationSession`].
pub fn polish_last_with_typer(
    last_text: &str,
    typer: &dyn SessionTyperPort,
    gateway: &dyn ProviderGatewayPort,
    config: &PolishConfig<'_>,
    now_epoch: i64,
    on_windows: bool,
) -> Result<PolishOutcome, PolishError> {
    let cleaned = finish_transcript(config.cleanup_mode, last_text, |raw| {
        run_stage2(&gateway, &config.stage2_config(), raw)
    })?;
    let mut sink = typer;
    let outcome = apply_polish(
        &cleaned,
        typer.registry().as_ref(),
        PolishApplyOptions {
            mode: config.polish_mode,
            focus_unchanged: typer.focus_unchanged(),
            now_epoch,
            on_windows,
        },
        |count| typer.tap_back(count),
        |text| typer.type_text(text),
        &mut sink,
    )?;
    Ok(outcome)
}

impl ProviderGatewayPort for &dyn ProviderGatewayPort {
    fn chat_completion(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        payload: &wl_domain::Value,
    ) -> Result<wl_domain::Value, wl_domain::retry::AttemptFailure<wl_domain::retry::ProviderReject>>
    {
        (*self).chat_completion(base_url, api_key, payload)
    }

    fn transcribe_multipart(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        fields: &[(&str, &str)],
        file_part: (&str, &str, &str, &[u8]),
    ) -> Result<wl_domain::Value, wl_domain::retry::AttemptFailure<wl_domain::retry::ProviderReject>>
    {
        (*self).transcribe_multipart(base_url, api_key, fields, file_part)
    }

    fn probe_presence(
        &self,
        base_url: &str,
        timeout: std::time::Duration,
    ) -> Result<(), crate::ports::PresenceError> {
        (*self).probe_presence(base_url, timeout)
    }
}
