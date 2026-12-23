//! Where tarae keeps its sockets and session records.

use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// `$TARAE_HOME`, else `~/.tarae`. One directory, owner-only: the sockets in it are the whole access control
/// besides the peer check, and a unix socket path has to stay short, which rules out the deep per-user
/// temporary directories.
pub fn dir() -> io::Result<PathBuf> {
    let dir = match std::env::var_os("TARAE_HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => PathBuf::from(
            std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?,
        )
        .join(".tarae"),
    };
    ensure_private(&dir)?;
    ensure_private(&dir.join("sessions"))?;
    Ok(dir)
}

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

/// A shared-memory name for a session's ring: unique per home (two homes on one machine must not collide) and
/// inside the 30 bytes macOS allows.
pub fn ring_name(home: &Path, id: &str) -> String {
    use std::os::unix::ffi::OsStrExt;
    // FNV-1a; the name only has to differ between homes, it guards nothing.
    let mut hash: u32 = 0x811c_9dc5;
    for b in home.as_os_str().as_bytes() {
        hash = (hash ^ u32::from(*b)).wrapping_mul(0x0100_0193);
    }
    format!("tarae.{hash:08x}.{id}")
}
