//! Where tarae keeps its sockets and session records.

use std::io;
#[cfg(not(feature = "windows"))]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// `$TARAE_HOME`, else `~/.tarae`. One directory, owner-only: the sockets in it are the whole access control
/// besides the peer check, and a unix socket path has to stay short, which rules out the deep per-user
/// temporary directories.
///
/// On Windows the home is `%USERPROFILE%`, and the path is made a full one, as the daemon runs in another folder.
pub fn dir() -> io::Result<PathBuf> {
    let dir = match std::env::var_os("TARAE_HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => of_user()?.join(".tarae"),
    };
    #[cfg(feature = "windows")]
    let dir = std::path::absolute(dir)?;
    ensure_private(&dir)?;
    ensure_private(&dir.join("sessions"))?;
    Ok(dir)
}

/// The user's own home directory.
pub fn of_user() -> io::Result<PathBuf> {
    std::env::var_os(USER_HOME)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other(format!("{USER_HOME} is not set")))
}

#[cfg(not(feature = "windows"))]
const USER_HOME: &str = "HOME";
#[cfg(feature = "windows")]
const USER_HOME: &str = "USERPROFILE";

#[cfg(feature = "windows")]
pub use crate::sys::user::ensure_private;

#[cfg(not(feature = "windows"))]
pub fn ensure_private(dir: &Path) -> io::Result<()> {
    match std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
    {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::metadata(dir)?;
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub fn socket(home: &Path) -> PathBuf {
    home.join("daemon.sock")
}

pub fn session_dir(home: &Path, id: &str) -> PathBuf {
    home.join("sessions").join(id)
}

/// A session's keeper listens here.
pub fn keeper_socket(session: &Path) -> PathBuf {
    session.join("k.sock")
}

/// What belongs to the link to another machine, see `hosts.rs`.
pub fn host_dir(home: &Path, name: &str) -> PathBuf {
    home.join("hosts").join(name)
}

/// Removes all that is kept of a session.
pub fn forget(session: &Path) {
    // Alone, as `remove_dir_all` stops at a socket on Windows. One of a keeper that ended by itself is gone already.
    let _ = std::fs::remove_file(keeper_socket(session));
    let _ = std::fs::remove_dir_all(session);
}

/// Where a session's ring is found, see `sys_windows.rs` of tarae-ring.
#[cfg(feature = "windows")]
pub fn ring_name(home: &Path, id: &str) -> String {
    let note = session_dir(home, id).join("memory");
    note.to_string_lossy().into_owned()
}

/// A shared-memory name for a session's ring: unique per home (two homes on one machine must not collide) and
/// inside the 30 bytes macOS allows.
#[cfg(not(feature = "windows"))]
pub fn ring_name(home: &Path, id: &str) -> String {
    use std::os::unix::ffi::OsStrExt;
    // FNV-1a; the name only has to differ between homes, it guards nothing.
    let mut hash: u32 = 0x811c_9dc5;
    for b in home.as_os_str().as_bytes() {
        hash = (hash ^ u32::from(*b)).wrapping_mul(0x0100_0193);
    }
    format!("tarae.{hash:08x}.{id}")
}
