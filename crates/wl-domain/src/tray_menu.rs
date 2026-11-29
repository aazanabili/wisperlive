//! Pure tray menu schema & hide-to-tray reachability policy (`tray.py` parity).

/// Visible menu header / tooltip display name (`tray.py` L16 / `app_metadata.DISPLAY_NAME`).
pub const TRAY_DISPLAY_NAME: &str = "WhisperLive";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    PolishLastDictation,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayMenuItem {
    pub action: TrayAction,
    pub label: &'static str,
    pub default: bool,
}

/// Build tray menu items (`tray.py` L19-28): `Polish last dictation` is emitted
/// ONLY when an active polish handler exists (`R-U6`).
pub fn build_tray_menu(has_polish_handler: bool) -> Vec<TrayMenuItem> {
    let mut items = vec![TrayMenuItem {
        action: TrayAction::ShowWindow,
        label: "Show WhisperLive",
        default: true,
    }];
    if has_polish_handler {
        items.push(TrayMenuItem {
            action: TrayAction::PolishLastDictation,
            label: "Polish last dictation",
            default: false,
        });
    }
    items.push(TrayMenuItem {
        action: TrayAction::Quit,
        label: "Quit",
        default: false,
    });
    items
}

/// Never hide the window to tray when no tray backend is active (`tray.py` L30-31).
pub fn should_hide_to_tray(tray_available: bool, minimize_to_tray: bool) -> bool {
    tray_available && minimize_to_tray
}
