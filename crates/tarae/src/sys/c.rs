//! The C library's functions, constants and structures that this crate uses, declared here for Linux (glibc) and
//! macOS on 64-bit machines. The tests compare every number and layout with the `libc` crate's.

#![allow(non_camel_case_types, non_snake_case, reason = "the names are C's")]

use std::ffi::{c_char, c_int, c_short, c_uchar, c_uint, c_ulong, c_ushort, c_void};

#[cfg(not(all(
    target_pointer_width = "64",
    any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))
)))]
compile_error!("the declarations in this file are for 64-bit Linux with glibc and for macOS");

pub type pid_t = i32;
pub type uid_t = u32;

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;

pub const SIGHUP: c_int = 1;
pub const SIGINT: c_int = 2;
pub const SIGQUIT: c_int = 3;
pub const SIGKILL: c_int = 9;
pub const SIGPIPE: c_int = 13;
pub const SIGTERM: c_int = 15;
pub const SIGWINCH: c_int = 28;
pub const SIG_DFL: usize = 0;
pub const SIG_IGN: usize = 1;

pub const F_GETFD: c_int = 1;
pub const F_SETFD: c_int = 2;
pub const F_GETFL: c_int = 3;
pub const F_SETFL: c_int = 4;
pub const FD_CLOEXEC: c_int = 1;
pub const LOCK_EX: c_int = 2;
pub const LOCK_NB: c_int = 4;
pub const POLLIN: c_short = 1;
pub const POLLOUT: c_short = 4;
pub const TCSADRAIN: c_int = 1;
pub const TCSAFLUSH: c_int = 2;
pub const WNOHANG: c_int = 1;

/// Whether a wait status says that a signal ended the process.
pub fn WIFSIGNALED(status: c_int) -> bool {
    // 0 is an exit, 0x7f a stop.
    !matches!(status & 0x7f, 0 | 0x7f)
}

pub fn WTERMSIG(status: c_int) -> c_int {
    status & 0x7f
}

pub fn WEXITSTATUS(status: c_int) -> c_int {
    (status >> 8) & 0xff
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct pollfd {
    pub fd: c_int,
    pub events: c_short,
    pub revents: c_short,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct winsize {
    pub ws_row: c_ushort,
    pub ws_col: c_ushort,
    pub ws_xpixel: c_ushort,
    pub ws_ypixel: c_ushort,
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::c_long;

    use super::*;

    pub type nfds_t = c_ulong;
    pub type socklen_t = u32;

    pub const SIGUSR1: c_int = 10;
    pub const SIGUSR2: c_int = 12;
    pub const SIGCHLD: c_int = 17;
    pub const SIG_SETMASK: c_int = 2;
    pub const SA_RESTART: c_int = 0x1000_0000;
    pub const SA_NOCLDSTOP: c_int = 1;
    pub const O_NONBLOCK: c_int = 0o4000;
    pub const TIOCSCTTY: c_ulong = 0x540e;
    pub const TIOCGWINSZ: c_ulong = 0x5413;
    pub const TIOCSWINSZ: c_ulong = 0x5414;
    pub const SOL_SOCKET: c_int = 1;
    pub const SO_PEERCRED: c_int = 17;
    pub const _SC_CLK_TCK: c_int = 2;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct sigset_t {
        bits: [c_ulong; 16],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct sigaction {
        pub sa_sigaction: usize,
        pub sa_mask: sigset_t,
        pub sa_flags: c_int,
        pub sa_restorer: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct termios {
        pub c_iflag: c_uint,
        pub c_oflag: c_uint,
        pub c_cflag: c_uint,
        pub c_lflag: c_uint,
        pub c_line: c_uchar,
        pub c_cc: [c_uchar; 32],
        pub c_ispeed: c_uint,
        pub c_ospeed: c_uint,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct ucred {
        pub pid: pid_t,
        pub uid: uid_t,
        pub gid: u32,
    }

    unsafe extern "C" {
        pub fn __errno_location() -> *mut c_int;
        pub fn getsockopt(
            socket: c_int,
            level: c_int,
            name: c_int,
            value: *mut c_void,
            len: *mut socklen_t,
        ) -> c_int;
        pub fn sysconf(name: c_int) -> c_long;
    }

    // Its own library until glibc 2.34, an empty one since.
    #[link(name = "util")]
    unsafe extern "C" {
        pub fn openpty(
            master: *mut c_int,
            slave: *mut c_int,
            name: *mut c_char,
            termios: *const termios,
            size: *const winsize,
        ) -> c_int;
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    pub type nfds_t = c_uint;
    pub type sigset_t = u32;

    pub const SIGUSR1: c_int = 30;
    pub const SIGUSR2: c_int = 31;
    pub const SIGCHLD: c_int = 20;
    pub const SIG_SETMASK: c_int = 3;
    pub const SA_RESTART: c_int = 2;
    pub const SA_NOCLDSTOP: c_int = 8;
    pub const O_NONBLOCK: c_int = 4;
    pub const TIOCSCTTY: c_ulong = 0x2000_7461;
    pub const TIOCGWINSZ: c_ulong = 0x4008_7468;
    pub const TIOCSWINSZ: c_ulong = 0x8008_7467;
    pub const PROC_PIDTBSDINFO: c_int = 3;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct sigaction {
        pub sa_sigaction: usize,
        pub sa_mask: sigset_t,
        pub sa_flags: c_int,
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
        pub fn __error() -> *mut c_int;
        pub fn getpeereid(socket: c_int, uid: *mut uid_t, gid: *mut u32) -> c_int;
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
}

unsafe extern "C" {
    pub fn _exit(status: c_int) -> !;
    pub fn cfmakeraw(termios: *mut termios);
    pub fn chdir(path: *const c_char) -> c_int;
    pub fn close(fd: c_int) -> c_int;
    pub fn dup2(from: c_int, to: c_int) -> c_int;
    pub fn execve(
        path: *const c_char,
        argv: *const *const c_char,
        env: *const *const c_char,
    ) -> c_int;
    pub fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
    pub fn flock(fd: c_int, operation: c_int) -> c_int;
    pub fn fork() -> pid_t;
    pub fn getuid() -> uid_t;
    pub fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    pub fn isatty(fd: c_int) -> c_int;
    pub fn kill(pid: pid_t, signal: c_int) -> c_int;
    pub fn pipe(fds: *mut c_int) -> c_int;
    pub fn poll(fds: *mut pollfd, count: nfds_t, timeout: c_int) -> c_int;
    pub fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    pub fn setsid() -> pid_t;
    #[link_name = "sigaction"]
    pub fn set_sigaction(signal: c_int, new: *const sigaction, old: *mut sigaction) -> c_int;
    pub fn sigemptyset(set: *mut sigset_t) -> c_int;
    pub fn signal(signal: c_int, handler: usize) -> usize;
    pub fn sigprocmask(how: c_int, set: *const sigset_t, old: *mut sigset_t) -> c_int;
    pub fn tcgetattr(fd: c_int, termios: *mut termios) -> c_int;
    pub fn tcsetattr(fd: c_int, action: c_int, termios: *const termios) -> c_int;
    pub fn waitpid(pid: pid_t, status: *mut c_int, options: c_int) -> pid_t;
    pub fn write(fd: c_int, buffer: *const c_void, count: usize) -> isize;
}

#[cfg(test)]
mod tests {
    use std::mem::{align_of, offset_of, size_of};

    /// Constants with the same number and the same type.
    macro_rules! same {
        ($($name:ident)*) => { $({
            fn typed<T: PartialEq + std::fmt::Debug>(ours: T, theirs: T) {
                assert_eq!(ours, theirs, stringify!($name));
            }
            typed(super::$name, libc::$name);
        })* };
    }

    /// Structures of the same size and alignment, with the named fields in the same places.
    macro_rules! same_layout {
        ($($name:ident { $($field:ident)* })*) => { $(
            assert_eq!(size_of::<super::$name>(), size_of::<libc::$name>(), stringify!($name));
            assert_eq!(align_of::<super::$name>(), align_of::<libc::$name>(), stringify!($name));
            $(assert_eq!(
                offset_of!(super::$name, $field),
                offset_of!(libc::$name, $field),
                concat!(stringify!($name), ".", stringify!($field))
            );)*
        )* };
    }

    #[test]
    fn constants() {
        same!(SIGHUP SIGINT SIGQUIT SIGKILL SIGPIPE SIGTERM SIGWINCH SIGUSR1 SIGUSR2 SIGCHLD SIG_DFL SIG_IGN
            SIG_SETMASK SA_RESTART SA_NOCLDSTOP F_GETFD F_SETFD F_GETFL F_SETFL FD_CLOEXEC O_NONBLOCK LOCK_EX
            LOCK_NB POLLIN POLLOUT TCSADRAIN TCSAFLUSH WNOHANG TIOCGWINSZ TIOCSWINSZ);
        #[cfg(target_os = "linux")]
        same!(TIOCSCTTY SOL_SOCKET SO_PEERCRED _SC_CLK_TCK);
        #[cfg(target_os = "macos")]
        {
            same!(PROC_PIDTBSDINFO);
            // The one constant the other side types differently.
            assert_eq!(super::TIOCSCTTY, u64::from(libc::TIOCSCTTY));
        }
    }

    #[test]
    fn layouts() {
        same_layout! {
            pollfd { fd events revents }
            winsize { ws_row ws_col ws_xpixel ws_ypixel }
            sigset_t {}
            sigaction { sa_sigaction sa_mask sa_flags }
            termios { c_iflag c_oflag c_cflag c_lflag c_cc c_ispeed c_ospeed }
            pid_t {}
            uid_t {}
            nfds_t {}
        }
        #[cfg(target_os = "linux")]
        same_layout! {
            ucred { pid uid gid }
            socklen_t {}
        }
        #[cfg(target_os = "macos")]
        same_layout! {
            proc_bsdinfo {
                pbi_flags pbi_status pbi_xstatus pbi_pid pbi_ppid pbi_comm pbi_name pbi_nfiles pbi_pgid
                pbi_pjobc e_tdev e_tpgid pbi_nice pbi_start_tvsec pbi_start_tvusec
            }
        }
    }

    #[test]
    fn wait_statuses() {
        for status in 0..=0xffff {
            assert_eq!(
                super::WIFSIGNALED(status),
                libc::WIFSIGNALED(status),
                "{status:#x}"
            );
            assert_eq!(
                super::WTERMSIG(status),
                libc::WTERMSIG(status),
                "{status:#x}"
            );
            assert_eq!(
                super::WEXITSTATUS(status),
                libc::WEXITSTATUS(status),
                "{status:#x}"
            );
        }
    }
}
