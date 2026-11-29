//! Win32 `#[repr(C)]` structs and `extern "system"` FFI bindings for `tray.rs`.

use std::ffi::c_void;
use std::ptr;

use wl_app::TRAY_DISPLAY_NAME;

pub(crate) const WM_QUIT: u32 = 0x0012;
pub(crate) const WM_DESTROY: u32 = 0x0002;
pub(crate) const WM_USER_TRAY: u32 = 0x0400 + 17;
pub(crate) const WM_LBUTTONDBLCLK: usize = 0x0203;
pub(crate) const WM_RBUTTONUP: usize = 0x0205;
pub(crate) const NIM_ADD: u32 = 0x0000_0000;
pub(crate) const NIM_DELETE: u32 = 0x0000_0002;
pub(crate) const NIF_MESSAGE: u32 = 0x0000_0001;
pub(crate) const NIF_ICON: u32 = 0x0000_0002;
pub(crate) const NIF_TIP: u32 = 0x0000_0004;
pub(crate) const TPM_RETURNCMD: u32 = 0x0100;
pub(crate) const TPM_NONOTIFY: u32 = 0x0080;
const IDI_APPLICATION: usize = 32512;

#[repr(C)]
pub(crate) struct Point {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
pub(crate) struct Msg {
    pub hwnd: *mut c_void,
    pub message: u32,
    pub w_param: usize,
    pub l_param: isize,
    pub time: u32,
    pub pt: Point,
    pub l_private: u32,
}

impl Msg {
    pub(crate) fn empty() -> Self {
        Self {
            hwnd: ptr::null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
            l_private: 0,
        }
    }
}

#[repr(C)]
pub(crate) struct WndClassExW {
    pub cb_size: u32,
    pub style: u32,
    pub lpfn_wnd_proc: Option<extern "system" fn(*mut c_void, u32, usize, isize) -> isize>,
    pub cb_cls_extra: i32,
    pub cb_wnd_extra: i32,
    pub h_instance: *mut c_void,
    pub h_icon: *mut c_void,
    pub h_cursor: *mut c_void,
    pub hbr_background: *mut c_void,
    pub lpsz_menu_name: *const u16,
    pub lpsz_class_name: *const u16,
    pub h_icon_sm: *mut c_void,
}

impl WndClassExW {
    pub(crate) fn zeroed() -> Self {
        Self {
            cb_size: 0,
            style: 0,
            lpfn_wnd_proc: None,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: ptr::null_mut(),
            h_icon: ptr::null_mut(),
            h_cursor: ptr::null_mut(),
            hbr_background: ptr::null_mut(),
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: ptr::null(),
            h_icon_sm: ptr::null_mut(),
        }
    }
}

#[repr(C)]
pub(crate) struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub(crate) const fn zeroed() -> Self {
        Self {
            data1: 0,
            data2: 0,
            data3: 0,
            data4: [0; 8],
        }
    }
}

#[repr(C)]
pub(crate) struct NotifyIconDataW {
    pub cb_size: u32,
    pub hwnd: *mut c_void,
    pub u_id: u32,
    pub u_flags: u32,
    pub u_callback_message: u32,
    pub h_icon: *mut c_void,
    pub sz_tip: [u16; 128],
    pub dw_state: u32,
    pub dw_state_mask: u32,
    pub sz_info: [u16; 256],
    pub u_timeout_or_version: u32,
    pub sz_info_title: [u16; 64],
    pub dw_info_flags: u32,
    pub guid_item: Guid,
    pub h_balloon_icon: *mut c_void,
}

impl NotifyIconDataW {
    pub(crate) fn new(hwnd: *mut c_void) -> Self {
        let mut tip = [0_u16; 128];
        for (dst, ch) in tip.iter_mut().zip(TRAY_DISPLAY_NAME.encode_utf16()) {
            *dst = ch;
        }
        Self {
            cb_size: std::mem::size_of::<Self>() as u32,
            hwnd,
            u_id: 1,
            u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            u_callback_message: WM_USER_TRAY,
            h_icon: unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION as *const u16) },
            sz_tip: tip,
            dw_state: 0,
            dw_state_mask: 0,
            sz_info: [0; 256],
            u_timeout_or_version: 0,
            sz_info_title: [0; 64],
            dw_info_flags: 0,
            guid_item: Guid::zeroed(),
            h_balloon_icon: ptr::null_mut(),
        }
    }
}

#[link(name = "shell32")]
extern "system" {
    pub(crate) fn Shell_NotifyIconW(dw_message: u32, lp_data: *mut NotifyIconDataW) -> i32;
}

#[link(name = "user32")]
extern "system" {
    pub(crate) fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
    pub(crate) fn UnregisterClassW(lp_class_name: *const u16, h_instance: *mut c_void) -> i32;
    pub(crate) fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        hwnd_parent: *mut c_void,
        hmenu: *mut c_void,
        hinstance: *mut c_void,
        lpparam: *const c_void,
    ) -> *mut c_void;
    pub(crate) fn DestroyWindow(hwnd: *mut c_void) -> i32;
    pub(crate) fn DefWindowProcW(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize;
    pub(crate) fn GetMessageW(lp_msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
    pub(crate) fn TranslateMessage(lp_msg: *const Msg) -> i32;
    pub(crate) fn DispatchMessageW(lp_msg: *const Msg) -> isize;
    pub(crate) fn PostThreadMessageW(
        id_thread: u32,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> i32;
    pub(crate) fn PostQuitMessage(exit_code: i32);
    pub(crate) fn LoadIconW(hinstance: *mut c_void, name: *const u16) -> *mut c_void;
    pub(crate) fn CreatePopupMenu() -> *mut c_void;
    pub(crate) fn DestroyMenu(hmenu: *mut c_void) -> i32;
    pub(crate) fn AppendMenuW(
        hmenu: *mut c_void,
        flags: u32,
        new_item_id: usize,
        lp_new_item: *const u16,
    ) -> i32;
    pub(crate) fn TrackPopupMenuEx(
        hmenu: *mut c_void,
        flags: u32,
        x: i32,
        y: i32,
        hwnd: *mut c_void,
        lptpm: *const c_void,
    ) -> i32;
    pub(crate) fn GetCursorPos(lp_point: *mut Point) -> i32;
    pub(crate) fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    pub(crate) fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    pub(crate) fn GetCurrentThreadId() -> u32;
}
