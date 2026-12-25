//! Finding the functions of Windows, for this crate and for tarae.
//!
//! Rattle links only the functions of a list that has no mappings and no pseudoconsole. So the program imports two, and
//! asks them for the others when it runs.

use std::io;

/// What Windows calls a `HANDLE`.
pub type Handle = usize;

unsafe extern "C" {
    fn GetProcAddress(module: Handle, name: *const u8) -> usize;
    fn LoadLibraryExW(name: *const u16, file: Handle, flags: u32) -> Handle;
}

unsafe extern "win64" {
    fn GetLastError() -> u32;
}

/// Only from the system's folder, never from the program's or the current one.
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;

/// Text as Windows takes it, with the zero at its end.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// The address of a function that every supported Windows has. The program ends if it is not there.
pub fn find(dll: &str, name: &str) -> usize {
    let at = seek(dll, name);
    assert!(at != 0, "Windows has no {name} in {dll}");
    at
}

/// The same, or 0 if this Windows does not have it.
pub fn seek(dll: &str, name: &str) -> usize {
    let dll = wide(dll);
    let name: Vec<u8> = name.bytes().chain(Some(0)).collect();
    // SAFETY: both end in zero and live until the calls return.
    unsafe {
        match LoadLibraryExW(dll.as_ptr(), 0, LOAD_LIBRARY_SEARCH_SYSTEM32) {
            0 => 0,
            module => GetProcAddress(module, name.as_ptr()),
        }
    }
}

/// The number of what went wrong in this thread's last call. To be asked at once.
pub fn last_code() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetLastError() }
}

/// An error for a number of Windows. Its kind is what callers go by, and the number is what a person can look up.
pub fn error_of(what: &str, code: u32) -> io::Error {
    let number = std::os::windows::error::errno_of(code);
    let kind = io::Error::from_raw_os_error(i32::from(number)).kind();
    io::Error::new(kind, format!("{what} (Windows error {code})"))
}

/// What went wrong in this thread's last call. To be asked at once.
pub fn last_error(what: &str) -> io::Error {
    error_of(what, last_code())
}

/// `call!("kernel32.dll", "SetEvent", (event => Handle) -> i32)` calls it. The caller answers for the types, and for what
/// the function asks of its arguments.
#[macro_export]
macro_rules! call {
    ($dll:literal, $name:literal, ($($value:expr => $kind:ty),* $(,)?) -> $back:ty) => {{
        // SAFETY: the address is that function's, which has this type, as the caller says.
        let function: unsafe extern "win64" fn($($kind),*) -> $back =
            unsafe { ::std::mem::transmute($crate::windows::find($dll, $name)) };
        // SAFETY: the caller's.
        unsafe { function($($value),*) }
    }};
}

/// A handle that is closed when this goes.
#[derive(Debug)]
pub struct Owned(Handle);

impl Owned {
    /// Takes over a handle, or says why there is none, right after the call that should have made it.
    pub fn new(handle: Handle, what: &str) -> io::Result<Owned> {
        match handle {
            0 | usize::MAX => Err(last_error(what)),
            _ => Ok(Owned(handle)),
        }
    }

    /// For the calls of Windows.
    pub fn raw(&self) -> Handle {
        self.0
    }

    /// Gives it away.
    pub fn into_raw(self) -> Handle {
        let handle = self.0;
        std::mem::forget(self);
        handle
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        call!("kernel32.dll", "CloseHandle", (self.0 => Handle) -> i32);
    }
}

const PROCESS_DUP_HANDLE: u32 = 0x40;
/// Enough to ask when a process started, how it ended, and who it is.
pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

/// A live or just ended process.
pub struct Process(Owned);

impl Process {
    /// The one with that number now.
    pub fn open(pid: u32, access: u32) -> io::Result<Process> {
        let handle =
            call!("kernel32.dll", "OpenProcess", (access => u32, 0 => i32, pid => u32) -> Handle);
        // Windows says that the argument is wrong if there is none.
        if handle == 0 && last_code() == 87 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "there is no such process",
            ));
        }
        Owned::new(handle, "opening a process").map(Process)
    }

    /// For the calls of Windows.
    pub fn raw(&self) -> Handle {
        self.0.raw()
    }

    /// When it started, in units of 100 nanoseconds since 1601. With the number it tells a process from all others.
    pub fn started(&self) -> io::Result<u64> {
        started(self.raw())
    }

    /// Whether it has ended. It can be looked at as long as somebody has a handle.
    pub fn has_ended(&self) -> bool {
        let mut times = [0u64; 4];
        let at = times.as_mut_ptr();
        // SAFETY: four places for four times.
        let ok = unsafe {
            call!("kernel32.dll", "GetProcessTimes",
                (self.raw() => Handle, at => *mut u64, at.add(1) => *mut u64, at.add(2) => *mut u64, at.add(3) => *mut u64) -> i32)
        };
        ok != 0 && times[1] != 0
    }
}

fn started(process: Handle) -> io::Result<u64> {
    let mut times = [0u64; 4];
    let at = times.as_mut_ptr();
    // SAFETY: four places for four times.
    let ok = unsafe {
        call!("kernel32.dll", "GetProcessTimes",
            (process => Handle, at => *mut u64, at.add(1) => *mut u64, at.add(2) => *mut u64, at.add(3) => *mut u64) -> i32)
    };
    if ok == 0 {
        return Err(last_error("asking when a process started"));
    }
    Ok(times[0])
}

/// This process, for calls that take one. It needn't be closed.
pub const THIS_PROCESS: Handle = usize::MAX;

/// Where another process finds handles of this one: the process, when it started, and their numbers.
pub(crate) fn note_of(handles: [Handle; 2]) -> io::Result<String> {
    let [first, second] = handles;
    let (pid, since) = (std::process::id(), started(THIS_PROCESS)?);
    Ok(format!("{pid} {since} {first} {second}"))
}

/// The handle at `place` in such a note, as one of this process with the rights in `access`. Windows gives it only to the
/// same user and to administrators.
pub(crate) fn handle_from(note: &str, place: usize, access: u32) -> io::Result<Owned> {
    let wrong = || io::Error::new(io::ErrorKind::InvalidData, "not a note of handles");
    let mut words = note.split_ascii_whitespace();
    let mut next = || {
        words
            .next()
            .and_then(|it| it.parse::<u64>().ok())
            .ok_or_else(wrong)
    };
    let (pid, since) = (next()?, next()?);
    let mut theirs = next()?;
    for _ in 0..place {
        theirs = next()?;
    }
    let pid = u32::try_from(pid).map_err(|_| wrong())?;
    let process = Process::open(pid, PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION)?;
    if process.started()? != since || process.has_ended() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the process that had it is gone",
        ));
    }
    let mut ours: Handle = 0;
    let ok = call!("kernel32.dll", "DuplicateHandle",
        (process.raw() => Handle, theirs as Handle => Handle, THIS_PROCESS => Handle, &mut ours => *mut Handle,
         access => u32, 0 => i32, 0 => u32) -> i32);
    if ok == 0 {
        return Err(last_error("taking a handle of another process"));
    }
    Owned::new(ours, "taking a handle of another process")
}
