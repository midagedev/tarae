//! A program on a pseudo-terminal of its own.

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// What to run and the world it runs in. The caller's world, not the keeper's: a keeper is started by a daemon
/// that may have been launched hours earlier from another directory.
pub struct Command<'a> {
    pub argv: &'a [OsString],
    pub cwd: &'a Path,
    /// The complete environment, `NAME=value` each. Nothing is inherited.
    pub env: &'a [OsString],
    pub cols: u16,
    pub rows: u16,
}

pub struct Child {
    pub pid: libc::pid_t,
    /// The terminal's controlling side. Reads are the program's output; writes are its input.
    pub master: OwnedFd,
}

/// Why the program did not start, as the child saw it: which step failed and the errno.
#[derive(Debug)]
pub struct SpawnError {
    pub step: &'static str,
    pub source: io::Error,
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.step, self.source)
    }
}

impl std::error::Error for SpawnError {}

fn os_err(step: &'static str) -> SpawnError {
    SpawnError {
        step,
        source: io::Error::last_os_error(),
    }
}

fn cstring(step: &'static str, s: &OsStr) -> Result<CString, SpawnError> {
    CString::new(s.as_bytes()).map_err(|_| SpawnError {
        step,
        source: io::Error::new(io::ErrorKind::InvalidInput, "NUL in string"),
    })
}

// The steps the child can fail at, as one byte each on the report pipe.
const STEPS: [&str; 5] = ["setsid", "controlling terminal", "chdir", "dup2", "exec"];

/// Starts `cmd` as the leader of a new session whose controlling terminal is a fresh pty.
///
/// The calling process must have one thread: between `fork` and `exec` the child only makes async-signal-safe
/// calls, and every allocation it needs is made before the fork, but a second thread holding a lock at fork time
/// would still be a hazard for whatever runs after a failed exec.
pub fn spawn(cmd: &Command<'_>) -> Result<Child, SpawnError> {
    if cmd.argv.is_empty() {
        return Err(SpawnError {
            step: "argv",
            source: io::Error::new(io::ErrorKind::InvalidInput, "nothing to run"),
        });
    }
    let argv: Vec<CString> = cmd
        .argv
        .iter()
        .map(|a| cstring("argv", a))
        .collect::<Result<_, _>>()?;
    let env: Vec<CString> = cmd
        .env
        .iter()
        .map(|e| cstring("env", e))
        .collect::<Result<_, _>>()?;
    let cwd = cstring("cwd", cmd.cwd.as_os_str())?;
    let mut argv_ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());
    let mut env_ptrs: Vec<*const libc::c_char> = env.iter().map(|e| e.as_ptr()).collect();
    env_ptrs.push(std::ptr::null());

    let mut size = libc::winsize {
        ws_row: cmd.rows,
        ws_col: cmd.cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (mut master, mut slave): (RawFd, RawFd) = (-1, -1);
    // SAFETY: both out-pointers are valid; name and termios are optional and null.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut size,
        )
    } != 0
    {
        return Err(os_err("openpty"));
    }
    // SAFETY: openpty returned two descriptors this function now owns.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    set_cloexec(master.as_raw_fd()).map_err(|source| SpawnError {
        step: "cloexec",
        source,
    })?;

    // A pipe closed by a successful exec: the parent reads either nothing (started) or the failed step and errno.
    let mut report = [-1 as RawFd; 2];
    // SAFETY: the array has room for the two descriptors.
    if unsafe { libc::pipe(report.as_mut_ptr()) } != 0 {
        return Err(os_err("pipe"));
    }
    // SAFETY: pipe returned two descriptors this function now owns.
    let (report_r, report_w) = unsafe {
        (
            OwnedFd::from_raw_fd(report[0]),
            OwnedFd::from_raw_fd(report[1]),
        )
    };
    set_cloexec(report_w.as_raw_fd()).map_err(|source| SpawnError {
        step: "cloexec",
        source,
    })?;

    // SAFETY: the process is single-threaded here (see the function's contract).
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(os_err("fork"));
    }
    if pid == 0 {
        // SAFETY: only async-signal-safe calls on descriptors and pointers prepared before the fork.
        unsafe {
            child(
                slave.as_raw_fd(),
                report_w.as_raw_fd(),
                &cwd,
                &argv_ptrs,
                &env_ptrs,
            )
        }
    }
    drop(slave);
    drop(report_w);

    let mut buf = [0u8; 5];
    let mut got = 0;
    while got < buf.len() {
        // SAFETY: the buffer is valid for the remaining length.
        let n = unsafe {
            libc::read(
                report_r.as_raw_fd(),
                buf[got..].as_mut_ptr().cast(),
                buf.len() - got,
            )
        };
        if n > 0 {
            got += n as usize;
        } else if n == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            break;
        }
    }
    if got == buf.len() {
        let mut status = 0;
        // SAFETY: reaps the child that just reported it could not start.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        let errno = i32::from_ne_bytes([buf[1], buf[2], buf[3], buf[4]]);
        let step = STEPS.get(buf[0] as usize).copied().unwrap_or("start");
        return Err(SpawnError {
            step,
            source: io::Error::from_raw_os_error(errno),
        });
    }
    Ok(Child { pid, master })
}

/// Runs in the forked child and never returns.
///
/// # Safety
/// Must be called only in a freshly forked child; every pointer must outlive the call, which they do because
/// the address space is a copy of the parent's.
unsafe fn child(
    slave: RawFd,
    report: RawFd,
    cwd: &CString,
    argv: &[*const libc::c_char],
    env: &[*const libc::c_char],
) -> ! {
    unsafe {
        let fail = |step: u8| -> ! {
            let errno = *errno_location();
            let mut msg = [step, 0, 0, 0, 0];
            msg[1..].copy_from_slice(&errno.to_ne_bytes());
            libc::write(report, msg.as_ptr().cast(), msg.len());
            libc::_exit(127)
        };
        if libc::setsid() < 0 {
            fail(0);
        }
        if libc::ioctl(slave, libc::TIOCSCTTY as _, 0) < 0 {
            fail(1);
        }
        if libc::chdir(cwd.as_ptr()) < 0 {
            fail(2);
        }
        for fd in 0..3 {
            if libc::dup2(slave, fd) < 0 {
                fail(3);
            }
        }
        if slave > 2 {
            libc::close(slave);
        }
        // The keeper blocks or ignores signals of its own; the program starts with the defaults.
        for sig in [
            libc::SIGPIPE,
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGTERM,
            libc::SIGHUP,
            libc::SIGCHLD,
        ] {
            libc::signal(sig, libc::SIG_DFL);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        libc::execve(argv[0], argv.as_ptr(), env.as_ptr());
        fail(4)
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
unsafe fn errno_location() -> *mut libc::c_int {
    unsafe { libc::__error() }
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
unsafe fn errno_location() -> *mut libc::c_int {
    unsafe { libc::__errno_location() }
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor the caller owns.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Tells the terminal, and through it the program (SIGWINCH), its new size.
pub fn resize(master: &OwnedFd, cols: u16, rows: u16) -> io::Result<()> {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCSWINSZ reads one winsize from a valid pointer.
    if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Resolves a bare program name against `PATH` the way a shell would, because `execve` does not.
pub fn resolve_program(
    program: &OsStr,
    path_var: Option<&OsStr>,
    cwd: &Path,
) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let runnable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let as_path = Path::new(program);
    if program.as_bytes().contains(&b'/') {
        let full = if as_path.is_absolute() {
            as_path.to_path_buf()
        } else {
            cwd.join(as_path)
        };
        return runnable(&full).then_some(full);
    }
    std::env::split_paths(path_var?)
        .map(|dir| dir.join(as_path))
        .find(|p| p.is_absolute() && runnable(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn run(argv: &[&str], cwd: &Path) -> (libc::pid_t, String) {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let env = [
            OsString::from("PATH=/usr/bin:/bin"),
            OsString::from("TARAE_T=yes"),
        ];
        let child = spawn(&Command {
            argv: &argv,
            cwd,
            env: &env,
            cols: 91,
            rows: 17,
        })
        .expect("spawn");
        let mut out = Vec::new();
        let mut file = std::fs::File::from(child.master);
        let mut buf = [0u8; 4096];
        // A pty master answers EIO, not EOF, once the last slave closed.
        while let Ok(n) = file.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let mut status = 0;
        // SAFETY: reaps the child this test started.
        unsafe { libc::waitpid(child.pid, &mut status, 0) };
        (child.pid, String::from_utf8_lossy(&out).into_owned())
    }

    #[test]
    fn the_program_gets_the_callers_directory_environment_and_size() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let (_, out) = run(
            &[
                "/bin/sh",
                "-c",
                "pwd; echo $TARAE_T; echo ${HOME-unset}; stty size",
            ],
            &dir,
        );
        let lines: Vec<&str> = out.lines().map(str::trim).collect();
        assert_eq!(
            lines,
            [dir.to_str().unwrap(), "yes", "unset", "17 91"],
            "{out:?}"
        );
    }

    #[test]
    fn the_program_leads_a_session_with_the_pty_as_its_terminal() {
        let (pid, out) = run(
            &["/bin/sh", "-c", "ps -o pid=,pgid=,tty= -p $$"],
            Path::new("/"),
        );
        let fields: Vec<&str> = out.split_whitespace().collect();
        assert_eq!(fields[0], pid.to_string(), "{out:?}");
        assert_eq!(fields[1], pid.to_string(), "leads its group: {out:?}");
        assert!(
            fields[2] != "??" && fields[2] != "?",
            "has a terminal: {out:?}"
        );
    }

    #[test]
    fn a_program_that_cannot_start_says_which_step_failed() {
        let argv = [OsString::from("/nonexistent/program")];
        let Err(err) = spawn(&Command {
            argv: &argv,
            cwd: Path::new("/"),
            env: &[],
            cols: 80,
            rows: 24,
        }) else {
            panic!("started a program that does not exist");
        };
        assert_eq!(err.step, "exec");
        assert_eq!(err.source.kind(), io::ErrorKind::NotFound);

        let argv = [OsString::from("/bin/sh")];
        let Err(err) = spawn(&Command {
            argv: &argv,
            cwd: Path::new("/nonexistent/dir"),
            env: &[],
            cols: 80,
            rows: 24,
        }) else {
            panic!("started in a directory that does not exist");
        };
        assert_eq!(err.step, "chdir");
    }

    #[test]
    fn a_bare_name_resolves_on_the_given_path_only() {
        let path = OsString::from("/nonexistent:/bin");
        assert_eq!(
            resolve_program(OsStr::new("sh"), Some(&path), Path::new("/")),
            Some(std::path::PathBuf::from("/bin/sh"))
        );
        assert_eq!(
            resolve_program(OsStr::new("sh"), None, Path::new("/")),
            None
        );
        assert_eq!(
            resolve_program(OsStr::new("no-such-program-x"), Some(&path), Path::new("/")),
            None
        );
        assert_eq!(
            resolve_program(OsStr::new("bin/sh"), None, Path::new("/")),
            Some(std::path::PathBuf::from("/bin/sh"))
        );
    }
}
