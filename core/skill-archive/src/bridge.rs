//! Ownership boundary for Swift and JNI; no filesystem access or global mutable state.
#![allow(unsafe_code)]
use std::panic::{AssertUnwindSafe, catch_unwind};

#[repr(C)]
pub struct SaResult {
    pub status: u32,
    pub data: *mut u8,
    pub len: usize,
}

/// # Safety
/// `input` must be readable for `len` bytes, or null with zero length, for this call.
/// Release each returned buffer exactly once with `sa_release` after copying it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sa_call(action: u32, input: *const u8, len: usize) -> SaResult {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let limit = if action == 1 || action == 4 { super::ARCHIVE_LIMIT } else { super::PACKET_LIMIT };
        if len > limit || (len != 0 && input.is_null()) {
            return Err("Invalid skill archive input");
        }
        let bytes = if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(input, len) } };
        match action {
            1 => super::pack(&super::decode(bytes)?),
            4 => super::pack(&super::decode_in_local_order(bytes)?),
            2 | 3 => super::encode(&super::unpack(bytes)?, action == 3),
            _ => Err("Unknown skill archive action"),
        }
    }))
    .unwrap_or(Err("Skill archive operation failed"));
    let (status, bytes) = match result {
        Ok(bytes) => (0, bytes),
        Err(error) => (1, error.as_bytes().to_vec()),
    };
    let mut bytes = bytes.into_boxed_slice();
    let output = SaResult { status, data: bytes.as_mut_ptr(), len: bytes.len() };
    std::mem::forget(bytes);
    output
}

/// # Safety
/// The pointer and length must be an unreleased pair returned by `sa_call`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sa_release(data: *mut u8, len: usize) {
    if !data.is_null() {
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(data, len)) });
    }
}
