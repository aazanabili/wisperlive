//! Outbound ports (hexagonal): implemented by `wl-infra-config`,
//! `wl-protector`, `wl-http`, `wl-asr`, and the injection adapters
//! (`adapter-inject-win32` / `adapter-inject-x11`), consumed by the use
//! cases and the `injection` policy modules.

pub mod asr_engine;
pub mod audio_capture;
pub mod clipboard;
pub mod config_store;
pub mod desktop;
pub mod focus;
pub mod injection;
pub mod live_decoder;
pub mod live_stream;
pub mod live_transport;
pub mod model_store;
pub mod notice;
pub mod provider_gateway;
pub mod quota_store;
pub mod secret_protector;

pub use asr_engine::{AsrEnginePort, AsrFailure};
pub use audio_capture::{
    AudioBlockSink, AudioCapturePort, NullSessionUi, RecorderError, SessionUiPort, VadScorerPort,
};
pub use clipboard::{ClipboardPort, CopyError};
pub use config_store::ConfigStorePort;
pub use desktop::{
    build_tray_menu, compute_position, format_windows_run_command, format_xdg_desktop_entry,
    parse_win32_shortcut, parse_x11_shortcut, should_hide_to_tray, x11_grab_masks,
    GlobalHotkeyPort, HotkeyCallback, HotkeyError, IndicatorFrame, IndicatorPort,
    IndicatorPosition, IndicatorState, ParsedWin32Shortcut, ParsedX11Shortcut, ReducedMotionPort,
    ShortcutParseError, SingleInstanceError, SingleInstanceLockHandle, SingleInstancePort,
    StartupError, StartupFormatError, StartupRegistrationPort, TrayAction, TrayActionHandler,
    TrayError, TrayMenuItem, TrayPort, INDICATOR_ARC_EXTENT_DEG, INDICATOR_BOTTOM_OFFSET_PX,
    INDICATOR_CANVAS_PX, INDICATOR_PHASE_STEP, INDICATOR_TICK_MS, MOD_ALT, MOD_CONTROL,
    MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, SPI_GETCLIENTAREAANIMATION, STARTUP_APP_NAME,
    TRAY_DISPLAY_NAME, WINDOWS_RUN_SUBKEY, X11_ALT_MASK, X11_CONTROL_MASK, X11_LOCK_MASK,
    X11_NUMLOCK_MASK, X11_SHIFT_MASK, X11_SUPER_MASK, XDG_DESKTOP_FILENAME,
};
pub use focus::{ForegroundPort, KeyHookPort, WindowToken};
pub use injection::{
    InjectorPort, InputEvent, RestoreSchedulerPort, SleeperPort, INPUT_KEYBOARD, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, LLKHF_INJECTED, MAX_INPUT_EVENTS, VK_CONTROL, VK_LEFT, VK_SHIFT, VK_V,
};
pub use live_decoder::LiveDecoderPort;
pub use live_stream::{EmitFn, LiveEngineConfig, LiveStreamEngine};
pub use live_transport::{AuthHeader, LiveConnection, LiveEndpoint, LiveTransportPort};
pub use model_store::{ModelVerifyError, VerifiedModelStorePort};
pub use notice::{DiscardNotices, NoticePort};
pub use provider_gateway::{PresenceError, ProviderGatewayPort};
pub use quota_store::QuotaStorePort;
pub use secret_protector::SecretProtectorPort;
