//! Hand-written DPAPI FFI mirroring `config_manager.py`'s declared `argtypes`
//! / `restype` EXACTLY (plan binding item 5, A6 E6):
//!
//! * `BOOL` → `i32`, pointers → `*mut`/`*const`, output blob freed exactly
//!   once with `LocalFree` through an RAII guard on every path;
//! * `szDataDescr = NULL`, `pOptionalEntropy = NULL`, `dwFlags = 0` — the
//!   hard floor: no entropy parameter, flags 0 (user-scope);
//! * no `windows`/`windows-sys` crate anywhere in the dependency graph.
//!
//! The module compiles only on Windows; non-Windows builds fail `dpapi:`
//! decrypts at the adapter layer (A3 §7.1 — unavailable, never deleted).

use std::ffi::c_void;
use std::ptr;

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        data_in: *const DataBlob,
        data_descr: *const u16,
        optional_entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;

    fn CryptUnprotectData(
        data_in: *const DataBlob,
        data_descr: *const u16,
        optional_entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
}

/// RAII: the DPAPI output blob is freed exactly ONCE on every path — early
/// returns, errors, and panics alike (A6 E6 "output freed with LocalFree").
struct OutputBlob(DataBlob);

impl Drop for OutputBlob {
    fn drop(&mut self) {
        if !self.0.pb_data.is_null() {
            let _ = unsafe { LocalFree(self.0.pb_data.cast::<c_void>()) };
        }
    }
}

/// User-scope protect: plaintext bytes → DPAPI ciphertext.
pub(crate) fn protect(value: &[u8]) -> Result<Vec<u8>, ()> {
    transform(value, true)
}

/// User-scope unprotect: DPAPI ciphertext → plaintext bytes.
pub(crate) fn unprotect(value: &[u8]) -> Result<Vec<u8>, ()> {
    transform(value, false)
}

fn transform(value: &[u8], encrypt: bool) -> Result<Vec<u8>, ()> {
    let input = DataBlob {
        cb_data: value.len() as u32,
        pb_data: value.as_ptr() as *mut u8,
    };
    let mut output = OutputBlob(DataBlob {
        cb_data: 0,
        pb_data: ptr::null_mut(),
    });
    // SAFETY: both blobs are valid for the duration of the call; description,
    // entropy, reserved, and prompt pointers are NULL and flags are 0 —
    // exactly the ABI `config_manager.py` declares. `output` is freed by its
    // guard exactly once even when the call fails.
    let succeeded = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                &mut output.0,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                &mut output.0,
            )
        }
    };
    if succeeded == 0 || output.0.pb_data.is_null() {
        return Err(());
    }
    // SAFETY: on success DPAPI initialized the output blob; the length came
    // from the same call and the guard keeps the buffer alive while copying.
    let copied = unsafe { std::slice::from_raw_parts(output.0.pb_data, output.0.cb_data as usize) };
    Ok(copied.to_vec())
}
