//! Win32 reduced-motion accessibility probe (`SPI_GETCLIENTAREAANIMATION`,
//! `indicator.py` L16-43 parity).

use wl_app::{ReducedMotionPort, SPI_GETCLIENTAREAANIMATION};

#[derive(Debug, Default, Clone, Copy)]
pub struct Win32ReducedMotion;

impl ReducedMotionPort for Win32ReducedMotion {
    fn animations_enabled(&self) -> bool {
        animations_enabled_impl()
    }
}

#[cfg(windows)]
fn animations_enabled_impl() -> bool {
    let mut enabled: i32 = 1;
    // SAFETY: `pv_param` receives a single `BOOL` (`i32`) for `SPI_GETCLIENTAREAANIMATION`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast::<std::ffi::c_void>(),
            0,
        )
    };
    if ok == 0 {
        true
    } else {
        enabled != 0
    }
}

#[cfg(not(windows))]
fn animations_enabled_impl() -> bool {
    let _ = SPI_GETCLIENTAREAANIMATION;
    true
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn SystemParametersInfoW(
        ui_action: u32,
        ui_param: u32,
        pv_param: *mut std::ffi::c_void,
        f_win_ini: u32,
    ) -> i32;
}
