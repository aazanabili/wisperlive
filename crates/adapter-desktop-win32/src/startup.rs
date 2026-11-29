//! Win32 HKCU Run startup registration (`startup.py` parity) + reduced-motion flag.

use std::fmt;
#[cfg(windows)]
use std::ptr;

#[cfg(windows)]
use wl_app::WINDOWS_RUN_SUBKEY;
use wl_app::{
    format_windows_run_command, StartupError, StartupRegistrationPort, STARTUP_APP_NAME,
};

#[cfg(windows)]
const HKEY_CURRENT_USER: isize = -2147483647_isize;
#[cfg(windows)]
const KEY_READ: u32 = 0x20019;
#[cfg(windows)]
const KEY_SET_VALUE: u32 = 0x0002;
#[cfg(windows)]
const REG_SZ: u32 = 1;
#[cfg(windows)]
const ERROR_FILE_NOT_FOUND: i32 = 2;

/// Controls Windows `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` registration.
pub struct Win32Startup {
    app_name: String,
    command: String,
}

impl Win32Startup {
    pub fn new(executable: &str, args: &[&str]) -> Result<Self, StartupError> {
        let command = format_windows_run_command(executable, args)?;
        Ok(Self {
            app_name: STARTUP_APP_NAME.to_owned(),
            command,
        })
    }

    pub fn command_value(&self) -> &str {
        &self.command
    }
}

impl fmt::Debug for Win32Startup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Win32Startup")
            .field("app_name", &self.app_name)
            .field("command", &"<redacted>")
            .finish()
    }
}

impl StartupRegistrationPort for Win32Startup {
    fn is_enabled(&self) -> bool {
        is_enabled_impl(&self.app_name)
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), StartupError> {
        set_enabled_impl(&self.app_name, &self.command, enabled)
    }
}

#[cfg(windows)]
fn to_wide_nul(text: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    wide
}

#[cfg(windows)]
struct RegKeyGuard(*mut std::ffi::c_void);

#[cfg(windows)]
impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle was opened by `RegOpenKeyExW` or `RegCreateKeyExW`.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn is_enabled_impl(app_name: &str) -> bool {
    let subkey = to_wide_nul(WINDOWS_RUN_SUBKEY);
    let value_name = to_wide_nul(app_name);
    let mut hkey: *mut std::ffi::c_void = ptr::null_mut();
    // SAFETY: NUL-terminated UTF-16 strings; `hkey` receives owned handle.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER as *mut std::ffi::c_void,
            subkey.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if status != 0 || hkey.is_null() {
        return false;
    }
    let _guard = RegKeyGuard(hkey);
    let mut reg_type: u32 = 0;
    let mut size: u32 = 0;
    // SAFETY: probing size only (`lp_data = NULL`).
    let q = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            ptr::null_mut(),
            &mut size,
        )
    };
    q == 0 && reg_type == REG_SZ && size > std::mem::size_of::<u16>() as u32
}

#[cfg(not(windows))]
fn is_enabled_impl(_app_name: &str) -> bool {
    false
}

#[cfg(windows)]
fn set_enabled_impl(app_name: &str, command: &str, enabled: bool) -> Result<(), StartupError> {
    let subkey = to_wide_nul(WINDOWS_RUN_SUBKEY);
    let value_name = to_wide_nul(app_name);
    let mut hkey: *mut std::ffi::c_void = ptr::null_mut();

    if enabled {
        let mut disp: u32 = 0;
        // SAFETY: opens or creates `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER as *mut std::ffi::c_void,
                subkey.as_ptr(),
                0,
                ptr::null(),
                0,
                KEY_SET_VALUE,
                ptr::null(),
                &mut hkey,
                &mut disp,
            )
        };
        if status != 0 || hkey.is_null() {
            return Err(StartupError::Failed);
        }
        let _guard = RegKeyGuard(hkey);
        let wide_cmd = to_wide_nul(command);
        let byte_len = (wide_cmd.len() * std::mem::size_of::<u16>()) as u32;
        // SAFETY: `wide_cmd` is UTF-16 NUL-terminated and length matches `byte_len`.
        let written = unsafe {
            RegSetValueExW(
                hkey,
                value_name.as_ptr(),
                0,
                REG_SZ,
                wide_cmd.as_ptr().cast::<u8>(),
                byte_len,
            )
        };
        if written == 0 {
            Ok(())
        } else {
            Err(StartupError::Failed)
        }
    } else {
        // SAFETY: opens Run key if present; missing key means already disabled.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER as *mut std::ffi::c_void,
                subkey.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if status != 0 || hkey.is_null() {
            return Err(StartupError::Failed);
        }
        let _guard = RegKeyGuard(hkey);
        // SAFETY: NUL-terminated value name.
        let deleted = unsafe { RegDeleteValueW(hkey, value_name.as_ptr()) };
        if deleted == 0 || deleted == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(StartupError::Failed)
        }
    }
}

#[cfg(not(windows))]
fn set_enabled_impl(_app_name: &str, _command: &str, _enabled: bool) -> Result<(), StartupError> {
    Err(StartupError::Unavailable)
}

#[cfg(windows)]
#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        h_key: *mut std::ffi::c_void,
        lp_sub_key: *const u16,
        ul_options: u32,
        sam_desired: u32,
        phk_result: *mut *mut std::ffi::c_void,
    ) -> i32;
    fn RegCreateKeyExW(
        h_key: *mut std::ffi::c_void,
        lp_sub_key: *const u16,
        reserved: u32,
        lp_class: *const u16,
        dw_options: u32,
        sam_desired: u32,
        lp_security_attributes: *const std::ffi::c_void,
        phk_result: *mut *mut std::ffi::c_void,
        lpdw_disposition: *mut u32,
    ) -> i32;
    fn RegQueryValueExW(
        h_key: *mut std::ffi::c_void,
        lp_value_name: *const u16,
        lp_reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        h_key: *mut std::ffi::c_void,
        lp_value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegDeleteValueW(h_key: *mut std::ffi::c_void, lp_value_name: *const u16) -> i32;
    fn RegCloseKey(h_key: *mut std::ffi::c_void) -> i32;
}
