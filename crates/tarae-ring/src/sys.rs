//! Everything that talks to the operating system: creating and opening the backing object, and mapping it.
//!
//! This is the POSIX implementation (macOS, Linux). `sys_windows.rs` has the same functions for Windows.
//!
//! Regular files go through `std` (no `unsafe`); the C library is needed only for `shm_open`, `shm_unlink`, `mmap` and
//! `munmap`.

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::ptr::NonNull;

use crate::c;

/// Permissions of a new backing object: the owner only.
const MODE: u32 = 0o600;

/// What a ring is made of, before it is mapped.
pub(crate) type Object = File;

/// Its size in bytes.
pub(crate) fn size(object: &Object) -> io::Result<u64> {
    Ok(object.metadata()?.len())
}

/// How a mapping may be used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Access {
    /// `PROT_READ` over a descriptor opened read-only.
    ReadOnly,
    /// `PROT_READ | PROT_WRITE`.
    ReadWrite,
}

/// A `MAP_SHARED` mapping of the whole backing object. Unmapped on drop.
///
/// The memory is shared with other processes, so it is only ever accessed through atomics (see `mem.rs`); no
/// reference to plain data inside it is ever formed.
pub(crate) struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is plain shared memory with no thread affinity; every access to it goes through atomic
// types (`mem.rs`), which is what makes sharing it between threads — and processes — sound.
unsafe impl Send for Mapping {}
// SAFETY: as above; `&Mapping` only hands out references to atomics.
unsafe impl Sync for Mapping {}

impl Mapping {
    /// Base address. Page-aligned, so an offset's alignment is the address's alignment.
    pub(crate) fn ptr(&self) -> NonNull<u8> {
        self.ptr
    }

    /// Length in bytes.
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`len` are exactly what `mmap` returned in `map`, and nothing borrowed from the mapping
        // can outlive `self` (the accessors in `mem.rs` tie their lifetimes to `&self`).
        unsafe {
            c::munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}

/// Maps the first `len` bytes of `file` shared. The caller has checked that the object is at least `len` long;
/// touching pages past the end of the object would raise `SIGBUS`.
pub(crate) fn map(file: &File, len: usize, access: Access) -> io::Result<Mapping> {
    if len == 0 || len > isize::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mapping length out of range",
        ));
    }
    let prot = match access {
        Access::ReadOnly => c::PROT_READ,
        Access::ReadWrite => c::PROT_READ | c::PROT_WRITE,
    };
    // SAFETY: a fresh mapping at an address chosen by the kernel aliases nothing in this process; the
    // descriptor is valid for the duration of the call. Failure is reported as MAP_FAILED and checked.
    let ptr = unsafe {
        c::mmap(
            std::ptr::null_mut(),
            len,
            prot,
            c::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if ptr == c::MAP_FAILED {
        return Err(c::last_error());
    }
    match NonNull::new(ptr.cast::<u8>()) {
        Some(ptr) => Ok(Mapping { ptr, len }),
        None => Err(io::Error::other("mmap returned a null mapping")),
    }
}

/// Creates a regular file that must not exist yet, mode 0600.
pub(crate) fn create_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(MODE)
        .open(path)
}

/// Gives the new object its size, with its storage reserved now. A sparse object would let the keeper be
/// killed by `SIGBUS` on a later write into the mapping when the disk (or `/dev/shm`) is full; reserving turns
/// that into an error here.
pub(crate) fn allocate(file: &File, len: usize, zero_fill: bool) -> io::Result<()> {
    file.set_len(len as u64)?;
    if zero_fill {
        // A regular file: write every block once. Portable, and the mapping must start out zero anyway.
        use std::io::Write;
        let zeros = [0u8; 64 << 10];
        let mut out = file;
        let mut left = len;
        while left > 0 {
            let n = left.min(zeros.len());
            out.write_all(&zeros[..n])?;
            left -= n;
        }
        return Ok(());
    }
    reserve_shm(file, len)
}

/// Linux backs shared memory with tmpfs, which allocates lazily; macOS has no call for this and accounts
/// shared memory like anonymous memory.
#[cfg(target_os = "linux")]
fn reserve_shm(file: &File, len: usize) -> io::Result<()> {
    let len = i64::try_from(len).map_err(|_| io::Error::other("size out of range"))?;
    loop {
        // SAFETY: a plain system call on a descriptor that is open for the duration of the call.
        match unsafe { c::posix_fallocate(file.as_raw_fd(), 0, len) } {
            0 => return Ok(()),
            c::EINTR => {}
            errno => return Err(c::error_of(errno)),
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn reserve_shm(_file: &File, _len: usize) -> io::Result<()> {
    Ok(())
}

/// Opens an existing regular file.
pub(crate) fn open_file(path: &Path, access: Access) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(access == Access::ReadWrite)
        .open(path)
}

/// Removes a regular file.
pub(crate) fn unlink_file(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path)
}

/// The name as `shm_open` wants it: one leading slash, no interior NUL.
fn shm_name(name: &str) -> io::Result<CString> {
    let bare = name.strip_prefix('/').unwrap_or(name);
    if bare.is_empty() || bare.contains('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shared memory name must be one non-empty path component",
        ));
    }
    CString::new(format!("/{bare}")).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "shared memory name contains a NUL byte",
        )
    })
}

fn shm_open(name: &str, flags: std::ffi::c_int) -> io::Result<File> {
    let name = shm_name(name)?;
    loop {
        // SAFETY: `name` is a valid NUL-terminated string that outlives the call. The mode is passed as
        // an `unsigned int`, which is what the variadic macOS prototype promotes to and what `mode_t` is on Linux.
        let fd = unsafe { c::shm_open(name.as_ptr(), flags, MODE) };
        if fd >= 0 {
            // SAFETY: `fd` was just returned by `shm_open` and is owned by nobody else.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let err = c::last_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Creates a POSIX shared memory object that must not exist yet, mode 0600.
pub(crate) fn create_shm(name: &str) -> io::Result<File> {
    shm_open(name, c::O_RDWR | c::O_CREAT | c::O_EXCL)
}

/// Opens an existing POSIX shared memory object.
pub(crate) fn open_shm(name: &str, access: Access) -> io::Result<File> {
    shm_open(
        name,
        match access {
            Access::ReadOnly => c::O_RDONLY,
            Access::ReadWrite => c::O_RDWR,
        },
    )
}

/// Removes a POSIX shared memory object. Existing mappings stay valid.
pub(crate) fn unlink_shm(name: &str) -> io::Result<()> {
    let name = shm_name(name)?;
    // SAFETY: `name` is a valid NUL-terminated string that outlives the call.
    if unsafe { c::shm_unlink(name.as_ptr()) } == 0 {
        Ok(())
    } else {
        Err(c::last_error())
    }
}
