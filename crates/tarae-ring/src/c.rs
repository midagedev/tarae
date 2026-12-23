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

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::shm_open;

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
    #[link_name = "__errno_location"]
    #[cfg(target_os = "linux")]
    fn errno() -> *mut c_int;
    #[link_name = "__error"]
    #[cfg(target_os = "macos")]
    fn errno() -> *mut c_int;
    #[cfg(target_os = "linux")]
    pub(crate) fn posix_fallocate(fd: c_int, offset: i64, len: i64) -> c_int;
}

/// The error for a number of this system. On macOS, Rattle's library reads the number as Linux's, where 35, which is
/// `EAGAIN` here, is a deadlock. The two agree up to 34 but for 11.
pub(crate) fn error_of(number: c_int) -> std::io::Error {
    use std::io::{Error, ErrorKind};
    let own = Error::from_raw_os_error(number);
    if cfg!(not(target_os = "macos"))
        || Error::from_raw_os_error(35).kind() == ErrorKind::WouldBlock
    {
        return own;
    }
    Error::from_raw_os_error(match number {
        ..=34 if number != 11 => return own,
        11 => 35,
        35 => 11,
        // Not supported, address in use, no buffer space, reset, not connected, timed out, refused.
        45 => 95,
        48 => 98,
        55 => 105,
        54 => 104,
        57 => 107,
        60 => 110,
        61 => 111,
        // Too many links, a name too long, a directory that isn't empty.
        62 => 40,
        63 => 36,
        66 => 39,
        _ => 5,
    })
}

/// What the last failed call of these functions left in `errno`. `std::io::Error::last_os_error` isn't in Rattle's
/// library. Ask at once: the next call may change it.
pub(crate) fn last_error() -> std::io::Error {
    // SAFETY: the C library's pointer to this thread's `errno`.
    error_of(unsafe { *errno() })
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
