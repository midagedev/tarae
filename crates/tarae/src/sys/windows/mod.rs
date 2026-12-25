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
