//! What the rest of this crate takes from `sys/c.rs`, for Windows.

#![allow(non_camel_case_types, reason = "the names are C's")]

use std::ffi::{c_int, c_short};

pub type pid_t = i32;
pub type nfds_t = u64;

// The numbers of Linux. They name what is meant and go to no system call: see `signal` in the keeper.
pub const SIGHUP: c_int = 1;
pub const SIGINT: c_int = 2;
pub const SIGQUIT: c_int = 3;
pub const SIGKILL: c_int = 9;
pub const SIGTERM: c_int = 15;

pub const LOCK_EX: c_int = 2;
pub const LOCK_NB: c_int = 4;
pub const POLLIN: c_short = 1;
pub const POLLOUT: c_short = 4;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct pollfd {
    pub fd: c_int,
    pub events: c_short,
    pub revents: c_short,
}

/// Only for sockets.
///
/// # Safety
/// `fds` has room for `count` records.
pub unsafe fn poll(fds: *mut pollfd, count: nfds_t, millis: c_int) -> c_int {
    let len = count as usize * size_of::<pollfd>();
    // SAFETY: the caller's, and any bytes are valid in it.
    let bytes = unsafe { std::slice::from_raw_parts_mut(fds.cast::<u8>(), len) };
    std::os::linux::poll(bytes, count as u32, millis.cast_unsigned()) as c_int
}

/// 0 if this process has the lock now. Windows takes it back when the process ends, however it does.
///
/// # Safety
/// None is needed. It is C's where this stands beside C's.
pub unsafe fn flock(fd: c_int, how: c_int) -> c_int {
    let answer = std::os::linux::flock(fd.cast_unsigned(), how.cast_unsigned());
    if answer < 0 { -1 } else { 0 }
}
