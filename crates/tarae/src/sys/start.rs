//! Starting another copy of tarae. Rattle's library can't start a process.
//!
//! `posix_spawn` and not `fork`: the daemon has many threads, and after a fork a child of such a process may only
//! make async-signal-safe calls. The C library keeps that promise here, and no code of ours runs in the child.

use std::ffi::{CString, OsStr, c_char};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

use super::c;
use tarae_vt::lists::Grow;

/// Starts `program` with one argument, in a session of its own, with `/dev/null` as its standard streams. It isn't
/// waited for.
pub fn detached(program: &Path, argument: &str) -> io::Result<()> {
    let null = null()?;
    let null = null.as_raw_fd();
    spawn(program, &[argument], [null, null, null], true).map(drop)
}

/// Runs `program` with `/dev/null` as its standard streams until it has exited, and says whether it did so with 0.
#[cfg(target_os = "macos")]
pub fn run(program: &Path, arguments: &[&str]) -> io::Result<bool> {
    let null = null()?;
    let null = null.as_raw_fd();
    let pid = spawn(program, arguments, [null, null, null], false)?;
    Ok(wait(pid) == 0)
}

/// Starts `program` with one argument, gives it `input`, and returns what it printed once it has exited.
pub fn ask(program: &Path, argument: &str, input: &[u8]) -> io::Result<String> {
    let null = null()?;
    let (theirs_in, ours_in) = pipe()?;
    let (ours_out, theirs_out) = pipe()?;
    let streams = [
        theirs_in.as_raw_fd(),
        theirs_out.as_raw_fd(),
        null.as_raw_fd(),
    ];
    let pid = spawn(program, &[argument], streams, false)?;
    // The other ends are the child's alone, or the reads below would never end.
    drop((theirs_in, theirs_out, null));

    let mut to_child = File::from(ours_in);
    let sent = to_child.write_all(input);
    drop(to_child);
    let mut answer = String::new();
    let got = File::from(ours_out).read_to_string(&mut answer);
    wait(pid);
    sent?;
    got?;
    Ok(answer)
}

/// A program whose standard streams this process has, in a session of its own: no terminal that it could ask at, and what it
/// started can be ended with it.
pub struct Piped {
    pid: c::pid_t,
}

/// Starts `program` with pipes as its standard streams. The pipes are its input, output and errors.
pub fn piped(program: &Path, arguments: &[String]) -> io::Result<(Piped, [File; 3])> {
    let (theirs_in, ours_in) = pipe()?;
    let (ours_out, theirs_out) = pipe()?;
    let (ours_err, theirs_err) = pipe()?;
    let streams = [
        theirs_in.as_raw_fd(),
        theirs_out.as_raw_fd(),
        theirs_err.as_raw_fd(),
    ];
    let mut words: Vec<&str> = Vec::new();
    for word in arguments {
        words.put(word);
    }
    let pid = spawn(program, &words, streams, true)?;
    Ok((Piped { pid }, [ours_in, ours_out, ours_err].map(File::from)))
}

impl Piped {
    /// Waits so long for its end, and then ends it with all that is in its session. The code that it exited with by itself.
    pub fn end(self, patience: Duration) -> Option<i32> {
        if let Some(status) = self.wait(patience) {
            return (!c::WIFSIGNALED(status)).then(|| c::WEXITSTATUS(status));
        }
        // One that is stopped hears only the second.
        for (signal, patience) in [(c::SIGTERM, 300), (c::SIGKILL, 5_000)] {
            // SAFETY: a plain call. It isn't reaped, so the number is still its own, also as that of its group.
            unsafe { c::kill(-self.pid, signal) };
            if self.wait(Duration::from_millis(patience)).is_some() {
                break;
            }
        }
        None
    }

    fn wait(&self, patience: Duration) -> Option<std::ffi::c_int> {
        let deadline = Instant::now() + patience;
        loop {
            let mut status = 0;
            // SAFETY: reaps the child that `piped` started, once.
            if unsafe { c::waitpid(self.pid, &mut status, c::WNOHANG) } == self.pid {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Takes this process's standard input and output for itself. Whatever else reads or prints finds `/dev/null` there.
pub fn take_streams() -> io::Result<(File, File)> {
    let null = null()?;
    let take = |fd: RawFd| {
        // SAFETY: a copy of a descriptor, which is then owned here, and another one in its place.
        unsafe {
            let own = c::fcntl_set(fd, c::F_DUPFD_CLOEXEC, 3);
            if own < 0 || c::dup2(null.as_raw_fd(), fd) < 0 {
                return Err(c::last_error());
            }
            Ok(File::from_raw_fd(own))
        }
    };
    Ok((take(0)?, take(1)?))
}

fn null() -> io::Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
}

fn wait(pid: c::pid_t) -> std::ffi::c_int {
    let mut status = 0;
    // SAFETY: reaps the child that `spawn` started.
    while unsafe { c::waitpid(pid, &mut status, 0) } < 0
        && c::last_error().kind() == io::ErrorKind::Interrupted
    {}
    status
}

/// Both ends, the reading one first. Neither is inherited.
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as RawFd; 2];
    // SAFETY: the array has room for both descriptors.
    if unsafe { make_pipe(&mut fds) } != 0 {
        return Err(c::last_error());
    }
    // SAFETY: two new descriptors that nobody else owns.
    let ends = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(not(target_os = "linux"))]
    {
        super::pty::set_cloexec(ends.0.as_raw_fd())?;
        super::pty::set_cloexec(ends.1.as_raw_fd())?;
    }
    Ok(ends)
}

#[cfg(target_os = "linux")]
unsafe fn make_pipe(fds: &mut [RawFd; 2]) -> std::ffi::c_int {
    unsafe { c::pipe2(fds.as_mut_ptr(), c::SOCK_CLOEXEC) }
}

/// Another thread may start a program between this and `set_cloexec`; `POSIX_SPAWN_CLOEXEC_DEFAULT` covers that.
#[cfg(not(target_os = "linux"))]
unsafe fn make_pipe(fds: &mut [RawFd; 2]) -> std::ffi::c_int {
    unsafe { c::pipe(fds.as_mut_ptr()) }
}

/// Marks what this process inherited itself, so that it goes no further. Its own descriptors all have the mark
/// from the start. macOS has a flag for this.
#[cfg(target_os = "linux")]
fn keep_descriptors_from_children() {
    let Ok(open) = std::fs::read_dir("/proc/self/fd") else {
        return;
    };
    for entry in open.flatten() {
        let name = entry.file_name();
        if let Some(fd) = name.to_str().and_then(|n| n.parse::<RawFd>().ok())
            && fd > 2
        {
            // It may be closed by now, which changes nothing.
            let _ = super::pty::set_cloexec(fd);
        }
    }
}

#[cfg(target_os = "linux")]
const ONLY_NAMED_DESCRIPTORS: std::ffi::c_short = 0;
#[cfg(not(target_os = "linux"))]
const ONLY_NAMED_DESCRIPTORS: std::ffi::c_short = c::POSIX_SPAWN_CLOEXEC_DEFAULT;

fn text(s: &OsStr) -> io::Result<CString> {
    CString::new(s.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in string"))
}

fn pointers(of: &[CString]) -> Vec<*const c_char> {
    let mut out: Vec<*const c_char> = of.iter().map(|s| s.as_ptr()).collect();
    out.put(std::ptr::null());
    out
}

/// `streams` become the child's descriptors 0, 1 and 2, and it gets no others.
fn spawn(
    program: &Path,
    arguments: &[&str],
    streams: [RawFd; 3],
    own_session: bool,
) -> io::Result<c::pid_t> {
    let path = text(program.as_os_str())?;
    let mut argv = vec![path.clone()];
    for argument in arguments {
        argv.put(text(OsStr::new(argument))?);
    }
    let mut env = Vec::new();
    for (name, value) in std::env::vars_os() {
        let mut pair = name;
        pair.push("=");
        pair.push(&value);
        env.put(text(&pair)?);
    }
    let (argv_pointers, env_pointers) = (pointers(&argv), pointers(&env));
    #[cfg(target_os = "linux")]
    keep_descriptors_from_children();

    let mut flags = c::POSIX_SPAWN_SETSIGDEF | c::POSIX_SPAWN_SETSIGMASK | ONLY_NAMED_DESCRIPTORS;
    if own_session {
        flags |= c::POSIX_SPAWN_SETSID;
    }
    let mut pid: c::pid_t = 0;
    // SAFETY: zeroed is valid storage for what the two `init` calls fill in, every pointer outlives the calls, and
    // both objects are destroyed once.
    let failed = unsafe {
        let mut actions: c::posix_spawn_file_actions_t = std::mem::zeroed();
        let mut attributes: c::posix_spawnattr_t = std::mem::zeroed();
        let mut none: c::sigset_t = std::mem::zeroed();
        c::sigemptyset(&mut none);
        let mut defaults = none;
        // Both compilers' runtimes ignore it, and that is inherited.
        c::sigaddset(&mut defaults, c::SIGPIPE);

        let mut failed = c::posix_spawn_file_actions_init(&mut actions);
        if failed != 0 {
            return Err(c::error_of(failed));
        }
        failed = c::posix_spawnattr_init(&mut attributes);
        if failed != 0 {
            c::posix_spawn_file_actions_destroy(&mut actions);
            return Err(c::error_of(failed));
        }
        // A `dup2` onto itself also clears the mark that would close it.
        for (to, from) in (0..).zip(streams) {
            if failed == 0 {
                failed = c::posix_spawn_file_actions_adddup2(&mut actions, from, to);
            }
        }
        if failed == 0 {
            failed = c::posix_spawnattr_setsigdefault(&mut attributes, &defaults);
        }
        if failed == 0 {
            failed = c::posix_spawnattr_setsigmask(&mut attributes, &none);
        }
        if failed == 0 {
            failed = c::posix_spawnattr_setflags(&mut attributes, flags);
        }
        if failed == 0 {
            failed = c::posix_spawn(
                &mut pid,
                path.as_ptr(),
                &actions,
                &attributes,
                argv_pointers.as_ptr(),
                env_pointers.as_ptr(),
            );
        }
        c::posix_spawnattr_destroy(&mut attributes);
        c::posix_spawn_file_actions_destroy(&mut actions);
        failed
    };
    if failed != 0 {
        return Err(c::error_of(failed));
    }
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script that `ask` can run: it takes one argument, which these tests don't use.
    fn script(name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("tarae-s-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&path)
            .unwrap()
            .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        path
    }

    /// Runs it, again if another test's child still holds the new script open for writing.
    fn run(path: &Path, input: &[u8]) -> io::Result<String> {
        const TEXT_FILE_BUSY: i32 = 26;
        loop {
            match ask(path, "x", input) {
                Err(e) if e.raw_os_error() == Some(TEXT_FILE_BUSY) => std::thread::yield_now(),
                done => return done,
            }
        }
    }

    #[test]
    fn a_program_gets_its_input_and_its_answer_comes_back() {
        let path = script("cat", "cat; echo \" $1\"");
        assert_eq!(run(&path, b"hello").unwrap(), "hello x\n");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(run(&path, b"").unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_program_gets_three_descriptors_whatever_is_open_here() {
        // One that is inherited unless `spawn` sees to it.
        let null = null().unwrap();
        let leak = 63;
        // SAFETY: makes one descriptor, at a number that no test uses.
        unsafe {
            assert_eq!(c::dup2(null.as_raw_fd(), leak), leak);
            assert_eq!(c::fcntl_get(leak, c::F_GETFD) & c::FD_CLOEXEC, 0);
        }
        let path = script(
            "fds",
            "for fd in 0 1 2 63; do if [ -e /dev/fd/$fd ]; then echo $fd; fi; done",
        );
        let open = run(&path, b"").unwrap();
        // SAFETY: closes the one made above.
        unsafe { c::close(leak) };
        std::fs::remove_file(&path).unwrap();
        assert_eq!(open, "0\n1\n2\n");
    }
}
