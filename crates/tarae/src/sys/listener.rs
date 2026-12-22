//! A unix socket that others connect to. Rattle's library has `UnixStream` and no `UnixListener`.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;

use super::c;

pub struct Listener(OwnedFd);

/// Connections that wait for `accept`: as many as the system allows, like std's.
#[cfg(target_os = "linux")]
const BACKLOG: std::ffi::c_int = -1;
#[cfg(not(target_os = "linux"))]
const BACKLOG: std::ffi::c_int = 128;

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Listener> {
        let (address, len) = address(path)?;
        let socket = socket()?;
        // SAFETY: the address is valid for `len` bytes.
        if unsafe { c::bind(socket.as_raw_fd(), &address, len) } != 0 {
            return Err(c::last_error());
        }
        // SAFETY: a plain call on a descriptor this function owns.
        if unsafe { c::listen(socket.as_raw_fd(), BACKLOG) } != 0 {
            return Err(c::last_error());
        }
        Ok(Listener(socket))
    }

    pub fn set_nonblocking(&self) -> io::Result<()> {
        // SAFETY: fcntl on a descriptor this value owns.
        unsafe {
            let flags = c::fcntl_get(self.0.as_raw_fd(), c::F_GETFL);
            if flags < 0 || c::fcntl_set(self.0.as_raw_fd(), c::F_SETFL, flags | c::O_NONBLOCK) < 0
            {
                return Err(c::last_error());
            }
        }
        Ok(())
    }

    /// The next connection. It isn't inherited by programs that this process starts.
    pub fn accept(&self) -> io::Result<UnixStream> {
        loop {
            match accept(self.0.as_raw_fd()) {
                // SAFETY: the descriptor was just made and is owned by nobody else.
                Ok(fd) => return Ok(unsafe { UnixStream::from_raw_fd(fd) }),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl AsRawFd for Listener {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

fn address(path: &Path) -> io::Result<(c::sockaddr_un, u32)> {
    let bytes = path.as_os_str().as_bytes();
    let mut place = [0u8; size_of::<c::sockaddr_un>() - 2];
    // One byte is left for the NUL.
    if bytes.is_empty() || bytes.len() >= place.len() || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a socket's path must be shorter than about 100 bytes and have no NUL",
        ));
    }
    place[..bytes.len()].copy_from_slice(bytes);
    let len = bytes.len() + 3;
    Ok((c::sockaddr_un::new(len, place), len as u32))
}

#[cfg(target_os = "linux")]
fn socket() -> io::Result<OwnedFd> {
    // SAFETY: no preconditions; the result is checked and then owned here.
    unsafe {
        let fd = c::socket(c::AF_UNIX, c::SOCK_STREAM | c::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(c::last_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

#[cfg(target_os = "linux")]
fn accept(socket: RawFd) -> io::Result<RawFd> {
    // SAFETY: the address of the other side isn't asked for.
    let fd = unsafe {
        c::accept4(
            socket,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            c::SOCK_CLOEXEC,
        )
    };
    if fd < 0 { Err(c::last_error()) } else { Ok(fd) }
}

#[cfg(not(target_os = "linux"))]
fn socket() -> io::Result<OwnedFd> {
    // SAFETY: no preconditions; the result is checked and then owned here.
    let socket = unsafe {
        let fd = c::socket(c::AF_UNIX, c::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(c::last_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    super::pty::set_cloexec(socket.as_raw_fd())?;
    Ok(socket)
}

#[cfg(not(target_os = "linux"))]
fn accept(socket: RawFd) -> io::Result<RawFd> {
    // SAFETY: the address of the other side isn't asked for.
    let fd = unsafe { c::accept(socket, std::ptr::null_mut(), std::ptr::null_mut()) };
    if fd < 0 {
        return Err(c::last_error());
    }
    if let Err(e) = super::pty::set_cloexec(fd) {
        // SAFETY: closes the descriptor that was just made.
        unsafe { c::close(fd) };
        return Err(e);
    }
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("tarae-l-{}-{name}", std::process::id()))
    }

    #[test]
    fn a_connection_carries_bytes_both_ways_and_is_not_inherited() {
        let path = path("both");
        let _ = std::fs::remove_file(&path);
        let listener = Listener::bind(&path).unwrap();
        let mut near = UnixStream::connect(&path).unwrap();
        let mut far = listener.accept().unwrap();
        near.write_all(b"ping").unwrap();
        far.write_all(b"pong").unwrap();
        let mut got = [0u8; 4];
        far.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"ping");
        near.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"pong");
        for fd in [listener.as_raw_fd(), far.as_raw_fd()] {
            // SAFETY: reads the flags of an open descriptor.
            let flags = unsafe { c::fcntl_get(fd, c::F_GETFD) };
            assert_eq!(flags & c::FD_CLOEXEC, c::FD_CLOEXEC);
        }

        listener.set_nonblocking().unwrap();
        let nobody = listener.accept().unwrap_err();
        assert_eq!(nobody.kind(), io::ErrorKind::WouldBlock);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_path_that_does_not_fit_or_is_taken_is_refused() {
        let long = path(&"x".repeat(200));
        assert_eq!(
            Listener::bind(&long).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
        let path = path("taken");
        let _ = std::fs::remove_file(&path);
        let _first = Listener::bind(&path).unwrap();
        assert_eq!(
            Listener::bind(&path).err().unwrap().kind(),
            io::ErrorKind::AddrInUse
        );
        let _ = std::fs::remove_file(&path);
    }
}
