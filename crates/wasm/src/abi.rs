//! The exported functions. This is the only module that may use unsafe code: the caller hands
//! over raw addresses, and exporting a symbol is itself an unsafe promise that its name is
//! unique.
//!
//! Buffers are boxed byte slices that travel as (address, length). Whoever holds a buffer
//! returns it through [`sb_free`] with the length it was made with.
#![allow(unsafe_code)]

use crate::calls::{self, Answer};
use serde::Serialize;

/// A buffer of `len` bytes for the caller to fill.
#[no_mangle]
pub extern "C" fn sb_alloc(len: usize) -> *mut u8 {
    // Zeroed, so that reading it is defined even if the caller fills only a part.
    into_raw(vec![0; len].into_boxed_slice())
}

/// Releases a buffer from [`sb_alloc`], or a result, whose length is 4 plus its prefix.
///
/// # Safety
/// `ptr` must come from this module, `len` must be the buffer's length, and the buffer must
/// not be used again.
#[no_mangle]
pub unsafe extern "C" fn sb_free(ptr: *mut u8, len: usize) {
    // SAFETY: by contract this is exactly what `into_raw` took apart.
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}

fn into_raw(buffer: Box<[u8]>) -> *mut u8 {
    Box::into_raw(buffer).cast()
}

macro_rules! export {
    ($($symbol:ident => $call:path),+ $(,)?) => {$(
        /// Takes UTF-8 JSON, returns the address of `[u32 length, little-endian][JSON]`.
        ///
        /// # Safety
        /// `ptr` must point to `len` readable bytes that nobody writes to during the call.
        #[no_mangle]
        pub unsafe extern "C" fn $symbol(ptr: *const u8, len: usize) -> *mut u8 {
            // SAFETY: forwarded to our caller.
            unsafe { exchange(ptr, len, $call) }
        }
    )+};
}

export! {
    sb_generate => calls::generate,
    sb_run => calls::run,
    sb_account => calls::account,
    sb_hunt => calls::hunt,
    sb_shrink_start => calls::shrink_start,
    sb_shrink_step => calls::shrink_step,
    sb_bugs => calls::bugs,
}

/// # Safety
/// As for the exported calls.
unsafe fn exchange(ptr: *const u8, len: usize, call: fn(&str) -> Answer) -> *mut u8 {
    // SAFETY: the caller vouches for the range. Even an empty buffer from `sb_alloc` has a
    // non-null address, which is all an empty slice needs.
    let input = unsafe { std::slice::from_raw_parts(ptr, len) };
    let answer = std::str::from_utf8(input)
        .map_err(|e| format!("the input is not UTF-8: {e}"))
        .and_then(call);
    let json = answer.unwrap_or_else(|error| {
        #[derive(Serialize)]
        struct Failure {
            error: String,
        }
        serde_json::to_string(&Failure { error }).expect("a string serialises")
    });
    let len = u32::try_from(json.len()).expect("a 32-bit address space holds no larger string");
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend(len.to_le_bytes());
    out.extend(json.as_bytes());
    into_raw(out.into_boxed_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Does what the page does: allocate, fill, call, read, free both.
    fn call(f: unsafe extern "C" fn(*const u8, usize) -> *mut u8, input: &[u8]) -> String {
        let ptr = sb_alloc(input.len());
        // SAFETY: `ptr` has room for the input, `out` starts with the length of what follows,
        // and both buffers are freed once with the length they were made with.
        unsafe {
            ptr.copy_from_nonoverlapping(input.as_ptr(), input.len());
            let out = f(ptr, input.len());
            let len = u32::from_le_bytes(*out.cast()) as usize;
            let json = std::slice::from_raw_parts(out.add(4), len).to_vec();
            sb_free(out, 4 + len);
            sb_free(ptr, input.len());
            String::from_utf8(json).unwrap()
        }
    }

    #[test]
    fn answers_cross_the_boundary_intact() {
        assert_eq!(call(sb_bugs, b""), calls::bugs("").unwrap());
        let input = r#"{"seed":"7","bugs":["stale-read"]}"#;
        let scenario = call(sb_generate, input.as_bytes());
        assert_eq!(scenario, calls::generate(input).unwrap());
        assert_eq!(
            call(sb_run, scenario.as_bytes()),
            calls::run(&scenario).unwrap()
        );
    }

    #[test]
    fn errors_are_json_too() {
        let error = call(sb_run, b"\xff");
        assert!(
            error.starts_with(r#"{"error":"the input is not UTF-8"#),
            "{error}"
        );
        let error = call(sb_generate, br#"{"seed":"7","bugs":["\"quoted\""]}"#);
        let error: serde_json::Value = serde_json::from_str(&error).unwrap();
        assert_eq!(error["error"], r#"unknown bug "\"quoted\"""#);
    }
}
