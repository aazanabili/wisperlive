//! Application layer: use cases, outbound ports, typed errors, and domain
//! events. Depends strictly inward on `wl-domain` plus `thiserror` only
//! (plan binding item 4); no adapter, async, or UI crate ever appears here.
//! The `injection` module is the pure typing/focus/clipboard policy half —
//! zero FFI, zero OS calls (plan rust-rewrite-phase18-injection).

pub mod error;
pub mod events;
pub mod injection;
pub mod ports;
pub mod usecases;

pub use error::{
    FocusLostError, InjectionError, ProtectError, SaveError, StoreError, UnprotectError,
};
pub use events::DomainEvent;
pub use injection::focus_guard::FocusGuard;
pub use injection::order_buffer::MAX_GAP_SUBMISSIONS;
pub use injection::paste::{paste_text, PasteDeps, SharedClipboard};
pub use injection::session_clipboard::{OwnedSessionClipboard, SessionClipboard};
pub use injection::span_registry::SpanRegistry;
pub use injection::typer_actor::{
    ActorClock, EmissionResult, ExitCheck, StatusSink, TyperActor, TyperActorDeps,
    FOCUS_PAUSED_MESSAGE,
};
pub use injection::unicode::{
    paste_key_events, send_unicode_text, shift_left_events, submit_batches, tap_shift_left,
    unicode_events, utf16_units,
};
pub use ports::{
    build_tray_menu, compute_position, format_windows_run_command, format_xdg_desktop_entry,
    parse_win32_shortcut, parse_x11_shortcut, should_hide_to_tray, x11_grab_masks, AsrEnginePort,
    AsrFailure, AudioBlockSink, AudioCapturePort, ClipboardPort, ConfigStorePort, CopyError,
    DiscardNotices, ForegroundPort, GlobalHotkeyPort, HotkeyCallback, HotkeyError, IndicatorFrame,
    IndicatorPort, IndicatorPosition, IndicatorState, InjectorPort, InputEvent, KeyHookPort,
    LiveDecoderPort, ModelVerifyError, NoticePort, NullSessionUi, ParsedWin32Shortcut,
    ParsedX11Shortcut, PresenceError, ProviderGatewayPort, QuotaStorePort, RecorderError,
    ReducedMotionPort, RestoreSchedulerPort, SecretProtectorPort, SessionUiPort,
    ShortcutParseError, SingleInstanceError, SingleInstanceLockHandle, SingleInstancePort,
    SleeperPort, StartupError, StartupFormatError, StartupRegistrationPort, TrayAction,
    TrayActionHandler, TrayError, TrayMenuItem, TrayPort, VadScorerPort, VerifiedModelStorePort,
    WindowToken, INDICATOR_ARC_EXTENT_DEG, INDICATOR_BOTTOM_OFFSET_PX, INDICATOR_CANVAS_PX,
    INDICATOR_PHASE_STEP, INDICATOR_TICK_MS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    MOD_WIN, SPI_GETCLIENTAREAANIMATION, STARTUP_APP_NAME, TRAY_DISPLAY_NAME, WINDOWS_RUN_SUBKEY,
    X11_ALT_MASK, X11_CONTROL_MASK, X11_LOCK_MASK, X11_NUMLOCK_MASK, X11_SHIFT_MASK,
    X11_SUPER_MASK, XDG_DESKTOP_FILENAME,
};
pub use usecases::block_queue::{BlockQueue, BlockTake};
pub use usecases::chunked_engine::{ChunkedEngine, ChunkedEngineConfig, ChunkedError};
pub use usecases::desktop_lifecycle::{
    HotkeyController, IndicatorController, SingleInstanceGuard, TrayDispatcher,
};
pub use usecases::dictation_session::{DictationSession, QuotaSnapshot, QuotaWindowSnapshot};
pub use usecases::load_config::{CurrentKey, LoadConfig, LoadOutcome, LoadedConfig};
pub use usecases::local_engine::{LocalEngine, LocalEngineConfig, LocalError};
pub use usecases::polish_engine::{
    apply_polish, polish_last, polish_last_with_typer, PolishApplyOptions, PolishClipboardSink,
    PolishConfig, PolishError, PolishOutcome, INSERT_MODE, REPLACE_EXPERIMENTAL,
};
pub use usecases::quota_persistence::{load_quota_ledger, save_quota_ledger};
pub use usecases::save_config::SaveConfig;
pub use usecases::segment_queue::{SessionTyperPort, SEGMENT_QUEUE_MAX};
pub use usecases::session_error::{
    SessionEngineError, SessionPreflightError, SessionSegmentEngine, SessionStartError,
};
pub use usecases::session_factories::SessionFactories;
pub use wl_domain::dictation::WordSpan;
pub use wl_domain::local_model::{order_version_dirs, resolve_spec, ModelSpec};
pub use wl_domain::model_manifest::ModelManifest;
