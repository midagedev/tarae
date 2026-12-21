//! A transparent terminal relay that writes down when bytes passed.
//!
//!     probe --log FILE -- program [args...]
//!
//! It runs `program` on a pty of its own and copies bytes both ways, so it can sit between any runtime and any
//! agent. Every chunk becomes one line of FILE:
//!
//!     <unix nanoseconds> <in|out|start|exit|size> <bytes> <first bytes, escaped>
//!
//! With `--full` (before `--`) a line carries the whole chunk instead of its first 48 bytes: the harness needs that
//! to find a mode switch or an answer in the middle of a redraw. It stays off where the volume is the measurement.
//!
//! `in` is what the runtime typed at the program, `out` what the program drew. The measurements read these stamps
//! instead of asking the runtime under test, which is the party being measured.

use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static RESIZED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_winch(_: libc::c_int) {
    RESIZED.store(true, Ordering::Relaxed);
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

fn escaped(bytes: &[u8], limit: usize) -> String {
    let mut s = String::new();
    for &b in bytes.iter().take(limit) {
        match b {
            b'\\' => s.push_str("\\\\"),
            0x20..=0x7e => s.push(b as char),
            _ => s.push_str(&format!("\\x{b:02x}")),
        }
    }
    s
}

fn fail(what: &str) -> ! {
    let err = std::io::Error::last_os_error();
    eprintln!("probe: {what}: {err}");
    std::process::exit(71)
}

fn copy_size(from: RawFd, to: RawFd) -> Option<libc::winsize> {
    // SAFETY: winsize is plain data; the ioctls read or write exactly one of them through a valid pointer.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(from, libc::TIOCGWINSZ, &mut ws) != 0 {
            return None;
        }
        libc::ioctl(to, libc::TIOCSWINSZ, &ws);
        Some(ws)
    }
}

fn write_all(fd: RawFd, mut buf: &[u8]) -> bool {
    while !buf.is_empty() {
        // SAFETY: buf is a live slice; write reads at most buf.len() bytes from it.
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted
                || e.kind() == std::io::ErrorKind::WouldBlock
            {
                continue;
            }
            return false;
        }
        buf = &buf[n as usize..];
    }
    true
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut log_path = None;
    let mut limit = 48;
    let mut program: Vec<String> = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--log" => log_path = args.next(),
            "--full" => limit = usize::MAX,
            "--" => {
                program.extend(args.by_ref());
            }
            other => {
                eprintln!(
                    "probe: unexpected argument {other:?}; usage: probe --log FILE [--full] -- program [args...]"
                );
                std::process::exit(64);
            }
        }
    }
    let (Some(log_path), false) = (log_path, program.is_empty()) else {
        eprintln!("usage: probe --log FILE [--full] -- program [args...]");
        std::process::exit(64);
    };
    let mut log = match File::options().create(true).append(true).open(&log_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("probe: {log_path}: {e}");
            std::process::exit(73);
        }
    };

    let mut master: RawFd = -1;
    let mut slave: RawFd = -1;
    // SAFETY: openpty fills the two descriptors; the name, termios and winsize pointers may be null.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } != 0
    {
        fail("openpty");
    }
    let first_size = copy_size(0, master);
    let had_tty = first_size.is_some();

    let argv: Vec<CString> = program
        .iter()
        .filter_map(|a| CString::new(a.as_bytes()).ok())
        .collect();
    let mut argv_ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());

    // SAFETY: fork in a single-threaded program; the child only calls async-signal-safe functions before exec.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        fail("fork");
    }
    if pid == 0 {
        // SAFETY: child side: new session, the slave becomes the controlling terminal and stdio, then exec.
        unsafe {
            libc::setsid();
            libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
            libc::dup2(slave, 0);
            libc::dup2(slave, 1);
            libc::dup2(slave, 2);
            if slave > 2 {
                libc::close(slave);
            }
            libc::close(master);
            libc::execvp(argv_ptrs[0], argv_ptrs.as_ptr());
            libc::_exit(127);
        }
    }
    // SAFETY: slave is ours and no longer needed on this side.
    unsafe { libc::close(slave) };
    // SAFETY: master is a descriptor this process owns exclusively from here on.
    let master_owned = unsafe { OwnedFd::from_raw_fd(master) };
    let master = master_owned.as_raw_fd();

    // Our own terminal goes raw so keys reach the program untouched; restored on the way out.
    // SAFETY: termios is plain data filled by tcgetattr before use.
    let saved = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if had_tty && libc::tcgetattr(0, &mut t) == 0 {
            let mut raw = t;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            Some(t)
        } else {
            None
        }
    };
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGWINCH, on_winch as *const () as libc::sighandler_t);
    }

    let _ = writeln!(
        log,
        "{} start {} {}",
        now_ns(),
        pid,
        escaped(program.join(" ").as_bytes(), limit)
    );
    // What the program finds when it first asks how big its terminal is; later changes are logged as they come.
    if let Some(ws) = first_size {
        let _ = writeln!(log, "{} size {} {}", now_ns(), ws.ws_col, ws.ws_row);
    }
    let mut buf = vec![0u8; 1 << 16];
    let mut stdin_open = true;
    loop {
        if RESIZED.swap(false, Ordering::Relaxed)
            && let Some(ws) = copy_size(0, master)
        {
            let _ = writeln!(log, "{} size {} {}", now_ns(), ws.ws_col, ws.ws_row);
        }
        let mut fds = [
            libc::pollfd {
                fd: master,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if stdin_open { 0 } else { -1 },
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: fds is a live array of two pollfd.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if fds[1].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            // SAFETY: buf is a live buffer of buf.len() bytes.
            let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                stdin_open = false;
            } else {
                let chunk = &buf[..n as usize];
                let _ = writeln!(log, "{} in {} {}", now_ns(), n, escaped(chunk, limit));
                if !write_all(master, chunk) {
                    break;
                }
            }
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            // SAFETY: as above.
            let n = unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            let chunk = &buf[..n as usize];
            let _ = writeln!(log, "{} out {} {}", now_ns(), n, escaped(chunk, limit));
            if !write_all(1, chunk) {
                break;
            }
        }
    }
    let mut status = 0;
    // SAFETY: pid is our child; status is a valid out pointer.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    let code = if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    };
    let _ = writeln!(log, "{} exit {} -", now_ns(), code);
    if let Some(t) = saved {
        // SAFETY: t came from tcgetattr on the same descriptor.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
    }
    drop(master_owned);
    std::process::exit(code);
}
