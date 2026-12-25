//! What `sys` has for Unix, for Windows. Only Rattle compiles it: see the feature `windows` in Cargo.toml.
//!
//! Rattle's library has files and unix sockets here as elsewhere, under the numbers of Linux: a file's descriptor is its
//! handle, and a socket's is one more than its. What it lacks is looked up when it is needed (`tarae_ring::call`).

pub mod c;
pub mod console;
pub mod listener;
pub mod proc;
pub mod pty;
pub mod start;
pub mod user;

/// Why there can be no sessions on this Windows, if so. To be asked before anything else, since the program ends at the first
/// function that is missing. The pseudoconsole is the newest thing that is needed.
pub fn too_old() -> Option<&'static str> {
    lacks("kernel32.dll", "CreatePseudoConsole")
}

/// The same for a function that is said.
pub fn lacks(dll: &str, function: &str) -> Option<&'static str> {
    (tarae_ring::windows::seek(dll, function) == 0)
        .then_some("this needs Windows 10, version 1809, or a later one")
}
