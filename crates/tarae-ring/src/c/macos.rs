//! `shm_open` as macOS has it: with a variadic mode. Rattle refuses `...` even where a `cfg` is false.
//!
//! On arm64 a variadic argument is always on the stack there, in 8 bytes of its own, while the first eight others are in
//! registers. So a declaration that fills those registers puts the next argument where the function looks for it.

use std::ffi::{c_char, c_int};

unsafe extern "C" {
    #[cfg(target_arch = "aarch64")]
    #[link_name = "shm_open"]
    fn shm_open_filled(
        name: *const c_char,
        flags: c_int,
        x2: usize,
        x3: usize,
        x4: usize,
        x5: usize,
        x6: usize,
        x7: usize,
        mode: u64,
    ) -> c_int;
    #[cfg(not(target_arch = "aarch64"))]
    #[link_name = "shm_open"]
    fn shm_open_plain(name: *const c_char, flags: c_int, mode: u32) -> c_int;
}

/// # Safety
/// As C's.
pub(crate) unsafe fn shm_open(name: *const c_char, flags: c_int, mode: u32) -> c_int {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the caller's. The filling isn't looked at.
    return unsafe { shm_open_filled(name, flags, 0, 0, 0, 0, 0, 0, mode.into()) };
    #[cfg(not(target_arch = "aarch64"))]
    // SAFETY: the caller's.
    return unsafe { shm_open_plain(name, flags, mode) };
}
