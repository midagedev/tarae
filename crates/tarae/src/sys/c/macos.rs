//! What only macOS has.

use std::ffi::{c_char, c_int, c_short, c_uchar, c_uint, c_ulong, c_void};

use super::{AF_UNIX, uid_t, winsize};

pub type nfds_t = c_uint;
pub type sigset_t = u32;
pub type posix_spawnattr_t = *mut c_void;
pub type posix_spawn_file_actions_t = *mut c_void;

pub const SIGUSR1: c_int = 30;
pub const SIGUSR2: c_int = 31;
pub const SIGCHLD: c_int = 20;
pub const SIG_SETMASK: c_int = 3;
pub const SA_RESTART: c_int = 2;
pub const SA_NOCLDSTOP: c_int = 8;
pub const SA_SIGINFO: c_int = 0x40;
pub const O_NONBLOCK: c_int = 4;
pub const F_DUPFD_CLOEXEC: c_int = 67;
pub const POSIX_SPAWN_SETSIGDEF: c_short = 4;
pub const POSIX_SPAWN_SETSIGMASK: c_short = 8;
pub const POSIX_SPAWN_SETSID: c_short = 0x400;
/// The child gets the descriptors that the file actions name, and no others.
pub const POSIX_SPAWN_CLOEXEC_DEFAULT: c_short = 0x4000;
pub const TIOCSCTTY: c_ulong = 0x2000_7461;
pub const TIOCGWINSZ: c_ulong = 0x4008_7468;
pub const TIOCSWINSZ: c_ulong = 0x8008_7467;
pub const IUTF8: c_ulong = 0x4000;
pub const PROC_PIDTBSDINFO: c_int = 3;
/// Less, and also of the processes of other users.
pub const PROC_PIDT_SHORTBSDINFO: c_int = 13;
pub const SOL_LOCAL: c_int = 0;
pub const LOCAL_PEERPID: c_int = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct sigaction {
    pub sa_sigaction: Option<extern "C" fn(c_int, *const siginfo_t, *const c_void)>,
    pub sa_mask: sigset_t,
    pub sa_flags: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct siginfo_t {
    pub si_signo: c_int,
    pub si_errno: c_int,
    pub si_code: c_int,
    /// Who sent it.
    pub si_pid: c_int,
    /// What nothing here reads.
    rest: [u64; 11],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct termios {
    pub c_iflag: c_ulong,
    pub c_oflag: c_ulong,
    pub c_cflag: c_ulong,
    pub c_lflag: c_ulong,
    pub c_cc: [c_uchar; 20],
    pub c_ispeed: c_ulong,
    pub c_ospeed: c_ulong,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct sockaddr_un {
    pub sun_len: c_uchar,
    pub sun_family: c_uchar,
    pub sun_path: [u8; 104],
}

impl sockaddr_un {
    pub fn new(len: usize, sun_path: [u8; 104]) -> sockaddr_un {
        sockaddr_un {
            sun_len: len as c_uchar,
            sun_family: AF_UNIX as c_uchar,
            sun_path,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct proc_bsdinfo {
    pub pbi_flags: u32,
    pub pbi_status: u32,
    pub pbi_xstatus: u32,
    pub pbi_pid: u32,
    pub pbi_ppid: u32,
    /// Six user and group ids, and a reserved field.
    pub ids: [u32; 7],
    pub pbi_comm: [c_char; 16],
    pub pbi_name: [c_char; 32],
    pub pbi_nfiles: u32,
    pub pbi_pgid: u32,
    pub pbi_pjobc: u32,
    pub e_tdev: u32,
    pub e_tpgid: u32,
    pub pbi_nice: i32,
    pub pbi_start_tvsec: u64,
    pub pbi_start_tvusec: u64,
}

unsafe extern "C" {
    #[link_name = "__error"]
    pub fn errno() -> *mut c_int;
    pub fn accept(socket: c_int, address: *mut c_void, len: *mut u32) -> c_int;
    // Variadic, without `...`, which Rattle refuses even where a `cfg` is false. On arm64 a variadic argument is always
    // on the stack, in 8 bytes of its own, so these fill the registers before it.
    #[cfg(target_arch = "aarch64")]
    #[link_name = "fcntl"]
    fn fcntl_filled(
        fd: c_int,
        command: c_int,
        x2: usize,
        x3: usize,
        x4: usize,
        x5: usize,
        x6: usize,
        x7: usize,
        value: i64,
    ) -> c_int;
    #[cfg(target_arch = "aarch64")]
    #[link_name = "ioctl"]
    fn ioctl_filled(
        fd: c_int,
        request: c_ulong,
        x2: usize,
        x3: usize,
        x4: usize,
        x5: usize,
        x6: usize,
        x7: usize,
        value: i64,
    ) -> c_int;
    #[cfg(not(target_arch = "aarch64"))]
    #[link_name = "fcntl"]
    fn fcntl_plain(fd: c_int, command: c_int, value: i64) -> c_int;
    #[cfg(not(target_arch = "aarch64"))]
    #[link_name = "ioctl"]
    fn ioctl_plain(fd: c_int, request: c_ulong, value: i64) -> c_int;
    #[link_name = "sigaction"]
    pub fn set_sigaction(signal: c_int, new: *const sigaction, old: *mut sigaction) -> c_int;
    pub fn sigaddset(set: *mut sigset_t, signal: c_int) -> c_int;
    pub fn getpeereid(socket: c_int, uid: *mut uid_t, gid: *mut u32) -> c_int;
    pub fn getsockopt(
        socket: c_int,
        level: c_int,
        name: c_int,
        value: *mut c_void,
        len: *mut u32,
    ) -> c_int;
    pub fn openpty(
        master: *mut c_int,
        slave: *mut c_int,
        name: *mut c_char,
        termios: *mut termios,
        size: *mut winsize,
    ) -> c_int;
    pub fn proc_listallpids(buffer: *mut c_void, bytes: c_int) -> c_int;
    pub fn proc_pidinfo(
        pid: c_int,
        flavor: c_int,
        arg: u64,
        buffer: *mut c_void,
        bytes: c_int,
    ) -> c_int;
}

unsafe fn fcntl(fd: c_int, command: c_int, value: i64) -> c_int {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the caller's. The filling isn't looked at.
    return unsafe { fcntl_filled(fd, command, 0, 0, 0, 0, 0, 0, value) };
    #[cfg(not(target_arch = "aarch64"))]
    // SAFETY: the caller's.
    return unsafe { fcntl_plain(fd, command, value) };
}

unsafe fn ioctl(fd: c_int, request: c_ulong, value: i64) -> c_int {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the caller's. The filling isn't looked at.
    return unsafe { ioctl_filled(fd, request, 0, 0, 0, 0, 0, 0, value) };
    #[cfg(not(target_arch = "aarch64"))]
    // SAFETY: the caller's.
    return unsafe { ioctl_plain(fd, request, value) };
}

/// # Safety
/// As `fcntl`, with a command that takes no argument.
pub unsafe fn fcntl_get(fd: c_int, command: c_int) -> c_int {
    unsafe { fcntl(fd, command, 0) }
}

/// # Safety
/// As `fcntl`, with a command that takes an `int`.
pub unsafe fn fcntl_set(fd: c_int, command: c_int, value: c_int) -> c_int {
    unsafe { fcntl(fd, command, value.into()) }
}

/// # Safety
/// As `ioctl`, with a request that takes an `int`.
pub unsafe fn ioctl_int(fd: c_int, request: c_ulong, value: c_int) -> c_int {
    unsafe { ioctl(fd, request, value.into()) }
}

/// # Safety
/// As `ioctl`, with a request that reads or writes one `winsize`.
pub unsafe fn ioctl_winsize(fd: c_int, request: c_ulong, size: *mut winsize) -> c_int {
    unsafe { ioctl(fd, request, size as i64) }
}
