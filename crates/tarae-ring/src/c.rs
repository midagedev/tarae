//! The C library's functions and constants that this crate uses, declared here for 64-bit Linux and macOS. The
//! tests compare every number with the `libc` crate's.

use std::ffi::{c_char, c_int, c_void};

#[cfg(not(all(
    target_pointer_width = "64",
    any(target_os = "macos", target_os = "linux")
)))]
compile_error!("the declarations in this file are for 64-bit Linux and for macOS");

pub(crate) const PROT_READ: c_int = 1;
pub(crate) const PROT_WRITE: c_int = 2;
pub(crate) const MAP_SHARED: c_int = 1;
pub(crate) const MAP_FAILED: *mut c_void = std::ptr::without_provenance_mut(usize::MAX);
pub(crate) const O_RDONLY: c_int = 0;
pub(crate) const O_RDWR: c_int = 2;
#[cfg(target_os = "linux")]
pub(crate) const O_CREAT: c_int = 0o100;
#[cfg(target_os = "linux")]
pub(crate) const O_EXCL: c_int = 0o200;
#[cfg(target_os = "macos")]
pub(crate) const O_CREAT: c_int = 0x200;
#[cfg(target_os = "macos")]
pub(crate) const O_EXCL: c_int = 0x800;
#[cfg(target_os = "linux")]
pub(crate) const EINTR: c_int = 4;

unsafe extern "C" {
    pub(crate) fn mmap(
        address: *mut c_void,
        len: usize,
        protection: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    pub(crate) fn munmap(address: *mut c_void, len: usize) -> c_int;
    pub(crate) fn shm_unlink(name: *const c_char) -> c_int;
    #[cfg(target_os = "linux")]
    pub(crate) fn shm_open(name: *const c_char, flags: c_int, mode: u32) -> c_int;
    /// The mode is an argument of its own on Linux and a variadic one here, which arm64 passes differently.
    #[cfg(target_os = "macos")]
    pub(crate) fn shm_open(name: *const c_char, flags: c_int, ...) -> c_int;
    #[link_name = "__errno_location"]
    #[cfg(target_os = "linux")]
    fn errno() -> *mut c_int;
    #[link_name = "__error"]
    #[cfg(target_os = "macos")]
    fn errno() -> *mut c_int;
    #[cfg(target_os = "linux")]
    pub(crate) fn posix_fallocate(fd: c_int, offset: i64, len: i64) -> c_int;
}

/// What the last failed call of these functions left in `errno`. `std::io::Error::last_os_error` isn't in Rattle's
/// library. Ask at once: the next call may change it.
pub(crate) fn last_error() -> std::io::Error {
    // SAFETY: the C library's pointer to this thread's `errno`.
    std::io::Error::from_raw_os_error(unsafe { *errno() })
}

#[cfg(test)]
mod tests {
    #[test]
    fn constants() {
        macro_rules! same {
            ($($name:ident)*) => { $(assert_eq!(super::$name, libc::$name, stringify!($name));)* };
        }
        same!(PROT_READ PROT_WRITE MAP_SHARED MAP_FAILED O_RDONLY O_RDWR O_CREAT O_EXCL);
        #[cfg(target_os = "linux")]
        same!(EINTR);
        // The type of a length in a file.
        let _: libc::off_t = 0i64;
    }
}
