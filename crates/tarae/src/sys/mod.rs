//! Everything that asks the operating system for something std does not offer, here or in Rattle's library.
//!
//! `windows/` has the same modules for Windows.

#[cfg(not(feature = "windows"))]
pub mod c;
#[cfg(not(feature = "windows"))]
pub mod listener;
#[cfg(not(feature = "windows"))]
pub mod proc;
#[cfg(not(feature = "windows"))]
pub mod pty;
#[cfg(not(feature = "windows"))]
pub mod start;

#[cfg(feature = "windows")]
mod windows;
#[cfg(feature = "windows")]
pub use windows::{c, console, listener, proc, pty, start, user};

/// Gives the memory that the allocator keeps for later back to the system. To be called after something large that isn't
/// needed all the time. Rattle's allocator keeps up to 64 MiB of each freed block, and can be told. For the others there is
/// nothing to do.
pub fn release_kept() {
    #[cfg(feature = "rattle")]
    std::alloc::release_kept();
}
