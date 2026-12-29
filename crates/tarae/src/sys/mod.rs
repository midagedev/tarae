//! Everything that asks the operating system for something std does not offer, here or in Rattle's library.
//!
//! `windows/` has the same modules for Windows.

#[cfg(target_os = "macos")]
pub mod apart;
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
pub use windows::{c, console, lacks, listener, proc, pty, start, too_old, user};

/// Gives the memory that the allocator keeps for later back to the system. To be called after something large that isn't
/// needed all the time. Rattle's allocator keeps up to 64 MiB of each freed block, and can be told. For the others there is
/// nothing to do.
pub fn release_kept() {
    #[cfg(feature = "rattle")]
    std::alloc::release_kept();
}

/// The file of this program, also when another one has been put in its place since it began: then it is that one. Linux says that the
/// old one was deleted, and gives a path that is nowhere.
pub fn program() -> std::io::Result<std::path::PathBuf> {
    let own = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    if let Some(path) = own.to_str().and_then(|it| it.strip_suffix(" (deleted)"))
        && !own.exists()
    {
        return Ok(path.into());
    }
    Ok(own)
}

/// A thread that the daemon has for a session or a caller. Windows counts the whole stack as used memory, and Rattle's library
/// gives each thread 8 MiB. The most that was seen is 450 KiB, for a request nested as deep as `json.rs` allows.
pub fn thread(name: &str) -> std::thread::Builder {
    let thread = std::thread::Builder::new().name(name.into());
    #[cfg(feature = "windows")]
    let thread = thread.stack_size(1 << 20);
    thread
}

/// Runs `work` on a thread that nobody waits for. The code that starts one is there once, and not for each closure.
pub fn aside(name: &str, work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    thread(name).spawn(work).map(drop)
}
