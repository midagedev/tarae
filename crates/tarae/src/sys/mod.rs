//! Everything that asks the operating system for something std does not offer, here or in Rattle's library.
//!
//! Callers see `Pty`, `spawn` and `descendants`; a Windows build would supply the same three from ConPTY and the
//! toolhelp snapshot without the rest of the crate changing.

pub mod c;
pub mod listener;
pub mod proc;
pub mod pty;
pub mod start;

/// Gives the memory that the allocator keeps for later back to the system. To be called after something large that isn't
/// needed all the time. Rattle's allocator keeps up to 64 MiB of each freed block, and can be told. For the others there is
/// nothing to do.
pub fn release_kept() {
    #[cfg(feature = "rattle")]
    std::alloc::release_kept();
}
