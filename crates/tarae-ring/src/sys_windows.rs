//! What `sys.rs` is for POSIX, for Windows: `CreateFileMapping` and `MapViewOfFile`.
//!
//! Shared memory has no name here. The names of Windows differ from one login session to the next, so a daemon that was
//! started over ssh wouldn't find what one on the desktop had made, and any process may ask for a name. Instead the
//! "name" is the path of a small file in the session's directory. It says which process has the memory and under which
//! number, and the reader takes a handle of its own from that process, which Windows allows the same user only.
//!
//! The memory lives as long as a process has it. So its maker stays until `unlink_shm` was called, see
//! [`crate::Writer::wait_until_unlinked`].

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use crate::call;
use crate::windows::{self, Handle, Owned};

const PAGE_READWRITE: u32 = 4;
const PAGE_READONLY: u32 = 2;
const FILE_MAP_WRITE: u32 = 2;
const FILE_MAP_READ: u32 = 4;
const EVENT_MODIFY_STATE: u32 = 2;
/// How often a maker looks whether the note is still there, in case somebody removed the directory by hand.
const LOOK_MILLIS: u32 = 60_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Access {
    ReadOnly,
    ReadWrite,
}

/// What a ring is made of, before it is mapped.
pub(crate) struct Object {
    file: File,
    /// Of the note, if this is memory.
    note: Option<PathBuf>,
    size: u64,
    /// The memory, once there is some.
    section: Cell<Option<Owned>>,
    /// Set by whoever removes the memory. Only its maker has this.
    unlinked: Cell<Option<Owned>>,
}

/// Its size in bytes.
pub(crate) fn size(object: &Object) -> io::Result<u64> {
    Ok(object.size)
}

/// A view of the whole object. Unmapped on drop.
pub(crate) struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
    /// Others take theirs from here.
    _section: Option<Owned>,
    /// For the maker of memory: what tells it that it can go, and the note.
    unlinked: Option<(Owned, PathBuf)>,
}

// SAFETY: as in `sys.rs`: all access goes through atomics. A handle can be used by any thread.
unsafe impl Send for Mapping {}
// SAFETY: as above.
unsafe impl Sync for Mapping {}

impl Mapping {
    pub(crate) fn ptr(&self) -> NonNull<u8> {
        self.ptr
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn wait_until_unlinked(&self) {
        let Some((unlinked, note)) = &self.unlinked else {
            return;
        };
        const TIMED_OUT: u32 = 258;
        while call!("kernel32.dll", "WaitForSingleObject", (unlinked.raw() => Handle, LOOK_MILLIS => u32) -> u32)
            == TIMED_OUT
        {
            if !note.exists() {
                return;
            }
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        call!("kernel32.dll", "UnmapViewOfFile", (self.ptr.as_ptr() => *mut u8) -> i32);
    }
}

pub(crate) fn map(object: &Object, len: usize, access: Access) -> io::Result<Mapping> {
    let rights = match access {
        Access::ReadOnly => FILE_MAP_READ,
        Access::ReadWrite => FILE_MAP_READ | FILE_MAP_WRITE,
    };
    let section = match object.section.take() {
        Some(section) => section,
        None => {
            let protection = match access {
                Access::ReadOnly => PAGE_READONLY,
                Access::ReadWrite => PAGE_READWRITE,
            };
            section(object.file.as_raw_fd() as Handle, protection, 0)?
        }
    };
    // More than the object has is an error here, and not only when it is touched.
    let at = call!("kernel32.dll", "MapViewOfFile",
        (section.raw() => Handle, rights => u32, 0 => u32, 0 => u32, len => usize) -> *mut u8);
    let Some(ptr) = NonNull::new(at) else {
        return Err(windows::last_error("mapping the ring"));
    };
    Ok(Mapping {
        ptr,
        len,
        _section: Some(section),
        unlinked: object.unlinked.take().zip(object.note.clone()),
    })
}

/// Of a file, or of memory if that is `usize::MAX`. With a length of 0 it is as long as the file.
fn section(file: Handle, protection: u32, len: u64) -> io::Result<Owned> {
    let handle = call!("kernel32.dll", "CreateFileMappingW",
        (file => Handle, 0 => usize, protection => u32, (len >> 32) as u32 => u32, len as u32 => u32, 0 => usize) -> Handle);
    Owned::new(handle, "memory for the ring")
}

fn new_file(path: &Path) -> io::Result<File> {
    // Who may open it follows from the directory.
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
}

fn object(file: File, note: Option<PathBuf>, size: u64, section: Option<Owned>) -> Object {
    Object {
        file,
        note,
        size,
        section: Cell::new(section),
        unlinked: Cell::new(None),
    }
}

/// Creates a regular file that must not exist yet.
pub(crate) fn create_file(path: &Path) -> io::Result<Object> {
    Ok(object(new_file(path)?, None, 0, None))
}

/// Gives the new object its size, with its storage reserved now.
pub(crate) fn allocate(object: &Object, len: usize, _zero_fill: bool) -> io::Result<()> {
    let mut out = &object.file;
    if object.note.is_some() {
        let memory = section(usize::MAX, PAGE_READWRITE, len as u64)?;
        let event = call!("kernel32.dll", "CreateEventW", (0 => usize, 1 => i32, 0 => i32, 0 => usize) -> Handle);
        let event = Owned::new(event, "an event")?;
        let handles = windows::note_of([memory.raw(), event.raw()])?;
        out.write_all(format!("{handles} {len}\n").as_bytes())?;
        object.section.set(Some(memory));
        object.unlinked.set(Some(event));
        return Ok(());
    }
    let zeros = [0u8; 64 << 10];
    let mut left = len;
    while left > 0 {
        let n = left.min(zeros.len());
        out.write_all(&zeros[..n])?;
        left -= n;
    }
    Ok(())
}

/// Opens an existing regular file.
pub(crate) fn open_file(path: &Path, access: Access) -> io::Result<Object> {
    let file = OpenOptions::new()
        .read(true)
        .write(access == Access::ReadWrite)
        .open(path)?;
    let size = file.metadata()?.len();
    Ok(object(file, None, size, None))
}

/// Removes a regular file. One that is mapped somewhere can go too, but its name stays taken until it isn't.
pub(crate) fn unlink_file(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path)
}

/// Creates shared memory that is found through the file `name`, which must not exist yet.
pub(crate) fn create_shm(name: &str) -> io::Result<Object> {
    let note = PathBuf::from(name);
    Ok(object(new_file(&note)?, Some(note), 0, None))
}

fn read_note(name: &str) -> io::Result<(File, String)> {
    let mut file = File::open(name)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok((file, text))
}

/// Opens the shared memory that is found through the file `name`.
pub(crate) fn open_shm(name: &str, access: Access) -> io::Result<Object> {
    let (file, text) = read_note(name)?;
    let size = text
        .split_ascii_whitespace()
        .nth(4)
        .and_then(|it| it.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a note of handles"))?;
    let rights = match access {
        Access::ReadOnly => FILE_MAP_READ,
        Access::ReadWrite => FILE_MAP_READ | FILE_MAP_WRITE,
    };
    let section = windows::handle_from(&text, 0, rights)?;
    Ok(object(file, None, size, Some(section)))
}

/// Removes shared memory: its maker may go. Existing mappings stay valid.
pub(crate) fn unlink_shm(name: &str) -> io::Result<()> {
    let (_, text) = read_note(name)?;
    // Without its maker, or if that never got so far, there is nobody to tell.
    if let Ok(event) = windows::handle_from(&text, 1, EVENT_MODIFY_STATE) {
        call!("kernel32.dll", "SetEvent", (event.raw() => Handle) -> i32);
    }
    std::fs::remove_file(name)
}
