//! The harness behind `bench`: one adapter per runtime, the scenarios that drive them, and the report.
//!
//! Every adapter shells out to the tool's CLI, because that is what a calling program (an issue tracker, another
//! agent) does; the cost of starting that CLI is therefore part of every number, on purpose.

pub mod adapters;
pub mod probelog;
pub mod pty;
pub mod report;
pub mod runtime;
pub mod scenarios;
pub mod util;
