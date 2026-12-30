//! tarae keeps terminal programs alive and lets other programs talk to them.
//!
//! The binary is three programs in one: the keeper (one per session, holds the terminal), the daemon (derives
//! screens and status from what keepers recorded) and the command line. See `docs/design.md`.

pub mod attach;
mod behind;
mod bell;
pub mod bridge;
pub mod cli;
pub mod client;
pub mod daemon;
pub mod draft;
pub mod filter;
mod flow;
pub mod halfway;
mod held;
pub mod home;
mod host;
pub mod hosts;
mod inbox;
pub mod json;
#[cfg(not(feature = "windows"))]
pub mod keeper;
#[cfg(feature = "windows")]
#[path = "keeper_windows.rs"]
pub mod keeper;
pub mod kept;
pub mod link;
pub mod loan;
mod mux;
mod queue;
mod resume;
pub mod session;
pub mod sys;
mod unread;
pub mod wire;
