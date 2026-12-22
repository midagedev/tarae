//! In a file of its own, since Rattle refuses `...` even where a `cfg` is false.

use std::ffi::{c_char, c_int};

unsafe extern "C" {
    /// The mode is an argument of its own on Linux and a variadic one here, which arm64 passes differently.
    pub(crate) fn shm_open(name: *const c_char, flags: c_int, ...) -> c_int;
}
