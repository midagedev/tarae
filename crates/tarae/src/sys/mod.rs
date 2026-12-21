//! Everything that asks the operating system for something std does not offer.
//!
//! Callers see `Pty`, `spawn` and `descendants`; a Windows build would supply the same three from ConPTY and the
//! toolhelp snapshot without the rest of the crate changing.

pub mod proc;
pub mod pty;
