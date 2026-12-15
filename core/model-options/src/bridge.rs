//! Call-owned UTF-8 buffers shared by Swift and JNI.
#![allow(unsafe_code)]
use std::panic::{AssertUnwindSafe, catch_unwind};
#[repr(C)]
pub struct MoResult {
    pub status: u32,
    pub data: *mut u8,
    pub len: usize,
}

/// # Safety
/// `input` must be readable for `len` bytes for this call, or null when len is zero.
/// Copy the output and release it exactly once with `mo_release`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mo_resolve(platform: u32, input: *const u8, len: usize) -> MoResult {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let platform = match platform {
            1 => super::Platform::Ios,
            2 => super::Platform::Android,
            _ => return Err(()),
        };
        if len > isize::MAX as usize || (len > 0 && input.is_null()) {
            return Err(());
        }
        let bytes = if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(input, len) } };
        super::resolve(bytes, platform).map_err(|_| ())
    }))
    .unwrap_or(Err(()));
    let (status, bytes) = match result {
        Ok(bytes) => (0, bytes),
        Err(()) => (1, Vec::new()),
    };
    let mut bytes = bytes.into_boxed_slice();
    let output = MoResult { status, data: bytes.as_mut_ptr(), len: bytes.len() };
    std::mem::forget(bytes);
    output
}

/// # Safety
/// Pass an unreleased pointer/length pair returned by `mo_resolve`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mo_release(data: *mut u8, len: usize) {
    if !data.is_null() {
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(data, len)) });
    }
}
