//! Linux/X11 tray fallback & reduced-motion adapter (`Phase 22`).
//!
//! No third-party tray crate (`tray-icon` / GTK) is admitted yet, so `X11Tray`
//! returns `Err(TrayError::Unavailable)` honestly (`TrayDispatcher` keeps
//! the window reachable and disables minimize-to-tray, `tray.py` L30-31 parity).

use wl_app::{ReducedMotionPort, TrayActionHandler, TrayError, TrayMenuItem, TrayPort};

#[derive(Debug, Default, Clone, Copy)]
pub struct X11Tray;

impl TrayPort for X11Tray {
    fn start(
        &self,
        _items: &[TrayMenuItem],
        _on_action: TrayActionHandler,
    ) -> Result<(), TrayError> {
        Err(TrayError::Unavailable)
    }

    fn stop(&self) {}
}

#[derive(Debug, Default, Clone, Copy)]
pub struct X11ReducedMotion;

impl ReducedMotionPort for X11ReducedMotion {
    fn animations_enabled(&self) -> bool {
        !matches!(
            std::env::var("WL_REDUCED_MOTION").ok().as_deref(),
            Some("1" | "true" | "TRUE")
        )
    }
}
