//! Starting another copy of tarae, as `sys/start.rs` does.
//!
//! What it starts has no console, so closing the window that it was started from doesn't end it. Windows ends a process
//! with its parent only through a job object, and a terminal or an ssh server may have put this process in one. So the
//! new one leaves that job, if the job lets it.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use tarae_ring::call;
use tarae_ring::windows::{Handle, Owned, last_error, wide};
use tarae_vt::lists::Grow;

use super::user;

/// `STARTUPINFOEXW`.
#[repr(C)]
pub(super) struct Startup {
    size: u32,
    names: [usize; 3],
    place: [u32; 7],
    flags: u32,
    shown: [u16; 2],
    more: usize,
    streams: [Handle; 3],
    attributes: usize,
}

/// `PROCESS_INFORMATION`.
#[repr(C)]
struct Started {
    process: Handle,
    thread: Handle,
    pid: u32,
    thread_id: u32,
}

const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x8_0000;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x400;
const DETACHED_PROCESS: u32 = 8;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x100_0000;
const CREATE_NO_WINDOW: u32 = 0x800_0000;

/// What a process gets besides its streams: `PROC_THREAD_ATTRIBUTE_…` and the value's address and size.
pub(super) const HANDLES: usize = 0x2_0002;
pub(super) const JOBS: usize = 0x2_000D;
pub(super) const PSEUDOCONSOLE: usize = 0x2_0016;

struct Attributes(Vec<u64>);

impl Attributes {
    fn new(all: &[(usize, usize, usize)]) -> io::Result<Attributes> {
        let count = all.len() as u32;
        let mut size = 0usize;
        call!("kernel32.dll", "InitializeProcThreadAttributeList",
            (0 => usize, count => u32, 0 => u32, &mut size => *mut usize) -> i32);
        let mut list = vec![0u64; size.div_ceil(8)];
        let at = list.as_mut_ptr();
        if call!("kernel32.dll", "InitializeProcThreadAttributeList",
            (at => *mut u64, count => u32, 0 => u32, &mut size => *mut usize) -> i32)
            == 0
        {
            return Err(last_error("a list of attributes"));
        }
        let list = Attributes(list);
        for &(what, value, size) in all {
            if call!("kernel32.dll", "UpdateProcThreadAttribute",
                (at => *mut u64, 0 => u32, what => usize, value => usize, size => usize, 0 => usize, 0 => usize) -> i32)
                == 0
            {
                return Err(last_error("an attribute"));
            }
        }
        Ok(list)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        call!("kernel32.dll", "DeleteProcThreadAttributeList", (self.0.as_mut_ptr() => *mut u64) -> ());
    }
}

/// What to start: the program's path, the whole command line, the environment as `NAME=value`, and the directory.
pub(super) struct Launch<'a> {
    pub program: &'a str,
    pub line: &'a str,
    pub env: Vec<String>,
    pub cwd: &'a str,
}

/// The process and its number.
pub(super) fn launch(
    it: &Launch<'_>,
    streams: Option<[Handle; 3]>,
    attributes: &[(usize, usize, usize)],
    flags: u32,
) -> io::Result<(Owned, u32)> {
    launch_as(None, it, streams, attributes, flags)
}

/// The same, with another token than this process has.
fn launch_as(
    token: Option<Handle>,
    it: &Launch<'_>,
    streams: Option<[Handle; 3]>,
    attributes: &[(usize, usize, usize)],
    flags: u32,
) -> io::Result<(Owned, u32)> {
    let attributes = Attributes::new(attributes)?;
    /// `STARTF_USESTDHANDLES`. Also without any: a program in a pseudoconsole would get this process's own instead.
    const USE_STREAMS: u32 = 0x100;
    let startup = Startup {
        size: size_of::<Startup>() as u32,
        names: [0; 3],
        place: [0; 7],
        flags: USE_STREAMS,
        shown: [0; 2],
        more: 0,
        streams: streams.unwrap_or([0; 3]),
        attributes: attributes.0.as_ptr() as usize,
    };
    let mut started = Started {
        process: 0,
        thread: 0,
        pid: 0,
        thread_id: 0,
    };
    let (program, mut line, cwd) = (wide(it.program), wide(it.line), wide(it.cwd));
    let env = block(&it.env);
    let flags = flags | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
    let inherits = i32::from(streams.is_some());
    let ok = match token {
        None => call!("kernel32.dll", "CreateProcessW",
            (program.as_ptr() => *const u16, line.as_mut_ptr() => *mut u16, 0 => usize, 0 => usize,
             inherits => i32, flags => u32, env.as_ptr() => *const u16, cwd.as_ptr() => *const u16,
             &startup => *const Startup, &mut started => *mut Started) -> i32),
        Some(token) => call!("advapi32.dll", "CreateProcessAsUserW",
            (token => Handle, program.as_ptr() => *const u16, line.as_mut_ptr() => *mut u16, 0 => usize, 0 => usize,
             inherits => i32, flags => u32, env.as_ptr() => *const u16, cwd.as_ptr() => *const u16,
             &startup => *const Startup, &mut started => *mut Started) -> i32),
    };
    if ok == 0 {
        return Err(last_error("starting it"));
    }
    drop(Owned::new(started.thread, "its thread"));
    Ok((Owned::new(started.process, "starting it")?, started.pid))
}

/// Windows wants the names in order, whatever their case.
fn block(env: &[String]) -> Vec<u16> {
    let mut sorted: Vec<(String, &String)> = env
        .iter()
        .map(|pair| (pair.split('=').next().unwrap_or("").to_uppercase(), pair))
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::new();
    for (_, pair) in sorted {
        out.extend(pair.encode_utf16());
        out.put(0);
    }
    if out.is_empty() {
        out.put(0);
    }
    out.put(0);
    out
}

/// Starts `program` with one argument, without a console and with nothing as its standard streams. It isn't waited for.
///
/// An administrator who is logged in over ssh has all rights there. What starts there and stays has to be the same as if it
/// had been started at the screen, or the person's own programs, which are trusted with less, couldn't talk to it. So it
/// gets the rights of a usual program.
pub fn detached(program: &Path, argument: &str) -> io::Result<()> {
    let usual = if user::is_among_services() && user::is_administrator() {
        user::usual().ok()
    } else {
        None
    };
    let null = null()?;
    let token = usual.as_ref().map(|it| it.raw());
    spawn(token, program, argument, [null.raw(); 3])
}

/// Starts `program` with one argument, gives it `input`, and returns what it printed until it closed its output. It may
/// go on after that, as a keeper does.
pub fn ask(program: &Path, argument: &str, input: &[u8]) -> io::Result<String> {
    let null = null()?;
    let (theirs_in, ours_in) = inherited_pipe(true)?;
    let (theirs_out, ours_out) = inherited_pipe(false)?;
    spawn(
        None,
        program,
        argument,
        [theirs_in.raw(), theirs_out.raw(), null.raw()],
    )?;
    // The other ends are the child's alone, or the reads below would never end.
    drop((theirs_in, theirs_out, null));

    let mut to_child = file(ours_in);
    let sent = to_child.write_all(input);
    drop(to_child);
    let mut answer = String::new();
    let got = file(ours_out).read_to_string(&mut answer);
    sent?;
    got?;
    Ok(answer)
}

/// A program whose standard streams this process has, and a job with all that it starts.
pub struct Piped {
    process: Owned,
    job: Owned,
}

/// Starts `program` with pipes as its standard streams. The pipes are its input, output and errors.
pub fn piped(program: &Path, arguments: &[String]) -> io::Result<(Piped, [File; 3])> {
    let mut argv = vec![program.to_string_lossy().into_owned()];
    argv.extend(arguments.iter().cloned());
    let (program, line) = super::pty::command_line(&argv)?;
    let mut env = Vec::new();
    for (name, value) in std::env::vars_os() {
        env.put(format!(
            "{}={}",
            name.to_string_lossy(),
            value.to_string_lossy()
        ));
    }
    let cwd = std::env::current_dir()?;
    let it = Launch {
        program: &program,
        line: &line,
        env,
        cwd: &cwd.to_string_lossy(),
    };
    let job = call!("kernel32.dll", "CreateJobObjectW", (0 => usize, 0 => usize) -> Handle);
    let job = Owned::new(job, "a job")?;
    let (theirs_in, ours_in) = inherited_pipe(true)?;
    let (theirs_out, ours_out) = inherited_pipe(false)?;
    let (theirs_err, ours_err) = inherited_pipe(false)?;
    let streams = [theirs_in.raw(), theirs_out.raw(), theirs_err.raw()];
    let jobs = [job.raw()];
    let attributes = [
        (HANDLES, streams.as_ptr() as usize, size_of::<[Handle; 3]>()),
        (JOBS, jobs.as_ptr() as usize, size_of::<Handle>()),
    ];
    let (process, _) = launch(&it, Some(streams), &attributes, CREATE_NO_WINDOW)?;
    Ok((
        Piped { process, job },
        [file(ours_in), file(ours_out), file(ours_err)],
    ))
}

impl Piped {
    /// Waits so long for its end, and then ends it with all that it started. The code that it exited with by itself.
    pub fn end(self, patience: Duration) -> Option<i32> {
        let millis = patience.as_millis() as u32;
        let waited = call!("kernel32.dll", "WaitForSingleObject", (self.process.raw() => Handle, millis => u32) -> u32);
        if waited != 0 {
            call!("kernel32.dll", "TerminateJobObject", (self.job.raw() => Handle, 1 => u32) -> i32);
            return None;
        }
        let mut code = 0u32;
        call!("kernel32.dll", "GetExitCodeProcess", (self.process.raw() => Handle, &mut code => *mut u32) -> i32);
        Some(code.cast_signed())
    }
}

/// Takes this process's standard input and output for itself. They are pipes or files, whose bytes nothing here changes:
/// line ends are the C library's doing, and there is none.
pub fn take_streams() -> io::Result<(File, File)> {
    let take = |which: i32| {
        let which = which.cast_unsigned();
        let stream = call!("kernel32.dll", "GetStdHandle", (which => u32) -> Handle);
        let stream = Owned::new(stream, "a standard stream")?;
        call!("kernel32.dll", "SetStdHandle", (which => u32, 0 => Handle) -> i32);
        io::Result::Ok(file(stream))
    };
    Ok((take(-10)?, take(-11)?))
}

fn file(handle: Owned) -> File {
    // SAFETY: a file's descriptor is its handle, and nobody else has this one.
    unsafe { File::from_raw_fd(handle.into_raw() as RawFd) }
}

/// `SECURITY_ATTRIBUTES` of a handle that a child can inherit.
#[repr(C)]
struct Inherited {
    size: u32,
    descriptor: usize,
    inherit: i32,
}

const INHERITED: Inherited = Inherited {
    size: 24,
    descriptor: 0,
    inherit: 1,
};

fn null() -> io::Result<Owned> {
    let name = wide("NUL");
    const READ_AND_WRITE: u32 = 0xC000_0000;
    const OPEN_EXISTING: u32 = 3;
    let handle = call!("kernel32.dll", "CreateFileW",
        (name.as_ptr() => *const u16, READ_AND_WRITE => u32, 3 => u32, &INHERITED => *const Inherited,
         OPEN_EXISTING => u32, 0 => u32, 0 => usize) -> Handle);
    Owned::new(handle, "opening NUL")
}

/// Both ends of a pipe, the child's first, which is the only one that it can inherit.
fn inherited_pipe(child_reads: bool) -> io::Result<(Owned, Owned)> {
    let (mut read, mut write): (Handle, Handle) = (0, 0);
    let ok = call!("kernel32.dll", "CreatePipe",
        (&mut read => *mut Handle, &mut write => *mut Handle, &INHERITED => *const Inherited, 0 => u32) -> i32);
    if ok == 0 {
        return Err(last_error("a pipe"));
    }
    let (read, write) = (Owned::new(read, "a pipe")?, Owned::new(write, "a pipe")?);
    let (theirs, ours) = if child_reads {
        (read, write)
    } else {
        (write, read)
    };
    call!("kernel32.dll", "SetHandleInformation", (ours.raw() => Handle, 1 => u32, 0 => u32) -> i32);
    Ok((theirs, ours))
}

/// Two connected sockets, the one to read from first: `poll` knows no pipes here.
///
/// `UnixStream::pair` meets in the temporary folder, and not if that has a letter beyond ASCII, as with a Korean user's
/// name. This meets in tarae's own directory, where nobody else can come between.
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let number = COUNT.fetch_add(1, Ordering::Relaxed);
    let path = crate::home::dir()?.join(format!("p{}-{number}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let joined = UnixStream::connect(&path).and_then(|near| Ok((listener.accept()?.0, near)));
    let _ = std::fs::remove_file(&path);
    let (far, near) = joined?;
    Ok((OwnedFd::from(far), OwnedFd::from(near)))
}

/// The folder of Windows itself. What runs for days there keeps nobody from removing the folder that it was started in.
pub(super) fn system_folder() -> String {
    let mut room = [0u16; 260];
    let len = call!("kernel32.dll", "GetSystemDirectoryW", (room.as_mut_ptr() => *mut u16, 260 => u32) -> u32);
    String::from_utf16_lossy(&room[..(len as usize).min(room.len())])
}

/// This process's own, for one that runs in another folder.
fn environment() -> io::Result<Vec<String>> {
    let mut env = Vec::new();
    for (name, value) in std::env::vars_os() {
        let (name, mut value) = (name.to_string_lossy(), value.to_string_lossy().into_owned());
        // It runs in another folder.
        if name == "TARAE_HOME" && !value.is_empty() {
            value = std::path::absolute(&value)?.to_string_lossy().into_owned();
        }
        env.put(format!("{name}={value}"));
    }
    Ok(env)
}

fn spawn(
    token: Option<Handle>,
    program: &Path,
    argument: &str,
    streams: [Handle; 3],
) -> io::Result<()> {
    let program = program.to_string_lossy();
    let it = Launch {
        program: &program,
        line: &format!("\"{program}\" {argument}"),
        env: environment()?,
        cwd: &system_folder(),
    };
    // It inherits these and nothing else. The list has each handle once.
    let mut handles = streams.to_vec();
    handles.sort_unstable();
    handles.dedup();
    let attributes = [(
        HANDLES,
        handles.as_ptr() as usize,
        handles.len() * size_of::<Handle>(),
    )];
    let launch = |flags: u32| launch_as(token, &it, Some(streams), &attributes, flags);
    launch(DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| launch(DETACHED_PROCESS))
        .map(drop)
}
