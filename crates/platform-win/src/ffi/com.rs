//! COM on a thread, and the COM values the backends read.

#![allow(unsafe_code)]

use opendive_core::platform::PlatformError;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoInitializeEx,
    CoUninitialize, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_I4};

/// COM on this thread for the guard's life. Not `Send`: it is undone on
/// the thread that did it.
pub struct Com(bool, std::marker::PhantomData<*const ()>);

impl Com {
    /// The multithreaded apartment (UI Automation, capture, audio).
    pub fn init() -> Com {
        // SAFETY: no reserved pointer is passed; a success is balanced by
        // CoUninitialize on this same thread when the guard drops.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Com(hr.is_ok(), std::marker::PhantomData)
    }

    /// A single-threaded apartment (the shell's).
    pub fn sta() -> Com {
        // SAFETY: as in `init`.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Com(hr.is_ok(), std::marker::PhantomData)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances this thread's successful CoInitializeEx.
            unsafe { CoUninitialize() };
        }
    }
}

/// A BSTR's text (lossily: unpaired surrogates become U+FFFD).
pub fn text(b: &windows::core::BSTR) -> String {
    String::from_utf16_lossy(b)
}

/// A Windows error as a backend error, saying what failed.
pub fn err(what: &str) -> impl Fn(windows_core::Error) -> PlatformError + '_ {
    move |e| PlatformError::Backend(format!("{what}: {e}"))
}

/// The 32-bit integers of a one-dimensional `SAFEARRAY` of `VT_I4` (a
/// runtime id). The array is left to its owner.
///
/// # Safety
///
/// `sa` is null or points to a live one-dimensional SAFEARRAY of 4-byte
/// integers that nothing else accesses during the call.
pub unsafe fn i32_array(sa: *const SAFEARRAY) -> Vec<i32> {
    if sa.is_null() {
        return Vec::new();
    }
    // SAFETY: the caller guarantees a live one-dimensional array.
    let (lo, hi) = unsafe { (SafeArrayGetLBound(sa, 1), SafeArrayGetUBound(sa, 1)) };
    let (Ok(lo), Ok(hi)) = (lo, hi) else {
        return Vec::new();
    };
    let n = crate::uia::bounds_len(lo, hi);
    let mut data: *mut core::ffi::c_void = core::ptr::null_mut();
    // SAFETY: as above; the data pointer is released by
    // SafeArrayUnaccessData below, on every path.
    if unsafe { SafeArrayAccessData(sa, &mut data) }.is_err() || data.is_null() {
        return Vec::new();
    }
    // SAFETY: the array holds `n` contiguous i32s while it is accessed.
    let out = unsafe { std::slice::from_raw_parts(data as *const i32, n) }.to_vec();
    // SAFETY: balances the successful SafeArrayAccessData.
    let _ = unsafe { SafeArrayUnaccessData(sa) };
    out
}

/// Destroy a `SAFEARRAY` the caller owns (as `GetRuntimeId` returns).
///
/// # Safety
///
/// `sa` is null or an array the caller owns and no longer uses.
pub unsafe fn destroy_array(sa: *mut SAFEARRAY) {
    if !sa.is_null() {
        // SAFETY: the caller owns the array and is done with it.
        let _ = unsafe { SafeArrayDestroy(sa) };
    }
}

/// The integers of a `VARIANT` holding a `VT_ARRAY | VT_I4` (a cached
/// runtime id); empty for anything else.
pub fn variant_i32s(v: &VARIANT) -> Vec<i32> {
    // SAFETY: reading the type tag of an initialised VARIANT is always
    // valid; the array member is read only when the tag says it is one of
    // VT_I4, and the VARIANT (which owns it) outlives the read.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        if inner.vt == (VT_ARRAY | VT_I4) {
            i32_array(inner.Anonymous.parray)
        } else {
            Vec::new()
        }
    }
}
