//! Raw bindings to the Swift bridge (`swift/*.swift`). The only `unsafe`
//! code in the crate lives here, and each call states why it is sound.

#![allow(unsafe_code)]

/// Doubles per record written by `od_displays`.
pub(crate) const DISPLAY_RECORD: usize = 8;

unsafe extern "C" {
    fn od_permissions() -> u32;
    fn od_displays(out: *mut f64, capacity: i32) -> i32;
}

pub(crate) fn permission_bits() -> u32 {
    // SAFETY: takes no arguments and only calls TCC preflight functions.
    unsafe { od_permissions() }
}

/// One record per active display, or `None` if CoreGraphics failed.
pub(crate) fn display_records() -> Option<Vec<[f64; DISPLAY_RECORD]>> {
    // SAFETY: a null buffer only queries the count; nothing is written.
    let n = unsafe { od_displays(std::ptr::null_mut(), 0) };
    let n = usize::try_from(n).ok()?;
    let mut buf = vec![[0f64; DISPLAY_RECORD]; n];
    let capacity = i32::try_from(n).ok()?;
    // SAFETY: `buf` is `n` contiguous records of DISPLAY_RECORD f64s, and the
    // bridge writes at most `capacity` (= n) records.
    let m = unsafe { od_displays(buf.as_mut_ptr().cast::<f64>(), capacity) };
    // A display may have been unplugged between the two calls.
    buf.truncate(usize::try_from(m).ok()?.min(n));
    Some(buf)
}
