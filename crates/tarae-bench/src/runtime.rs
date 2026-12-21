//! What a runtime has to offer a calling program, as one trait. An adapter says `Unsupported` with the reason
//! when the tool has no such thing; that is a result, and the report prints it as one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::util::Out;

#[derive(Debug, Clone)]
pub enum Fail {
    /// The tool has no way to do this from its CLI.
    Unsupported(String),
    /// It has a way, and the way failed this time.
    Error(String),
}

impl Fail {
    pub fn text(&self) -> String {
        match self {
            Fail::Unsupported(r) => format!("unsupported: {r}"),
            Fail::Error(e) => e.clone(),
        }
    }
}

pub type Res<T> = Result<T, Fail>;

pub fn unsupported<T>(why: &str) -> Res<T> {
    Err(Fail::Unsupported(why.to_owned()))
}

/// A CLI call that has to have worked for the step to count.
pub fn expect_ok(what: &str, out: Out) -> Res<Out> {
    if out.ok() {
        Ok(out)
    } else {
        Err(Fail::Error(format!("{what}: {}", out.describe())))
    }
}

#[derive(Debug, Clone)]
pub struct Session {
    /// What the tool calls it: an address, a session name, a socket path.
    pub id: String,
    /// Where the tool was run from, for the ones that name sessions by relative path.
    pub cwd: PathBuf,
}

/// How long one call took for the caller, and when it was made on the clock the probe shares.
#[derive(Debug, Clone, Copy)]
pub struct Call {
    pub invoked_ns: u128,
    pub returned_ns: u128,
    pub elapsed: Duration,
}

impl From<&Out> for Call {
    fn from(o: &Out) -> Call {
        Call {
            invoked_ns: o.invoked_ns,
            returned_ns: o.returned_ns,
            elapsed: o.elapsed,
        }
    }
}

impl Call {
    /// Two calls made back to back, seen as the one step they were for the caller.
    pub fn then(self, next: Call) -> Call {
        Call {
            invoked_ns: self.invoked_ns,
            returned_ns: next.returned_ns,
            elapsed: self.elapsed + next.elapsed,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Waited {
    /// The tool said the program stopped working; the text is what it printed.
    Idle(String),
    /// It gave up on its own or was killed at our deadline.
    TimedOut(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bounce {
    /// The tool's own restart or stop-then-start.
    Graceful,
    /// SIGKILL to the server process, then whatever starts it again.
    Kill,
}

pub trait Runtime {
    fn name(&self) -> &'static str;
    /// One line for the report: how this adapter keeps away from the owner's instance.
    fn isolation(&self) -> String;
    /// What `send` and `paste` do with this tool, for the report's legend.
    fn idioms(&self) -> String;
    fn env(&self) -> BTreeMap<String, String>;

    fn setup(&mut self) -> Res<()>;
    fn teardown(&mut self);

    fn spawn(&mut self, argv: &[String], cwd: &Path) -> Res<(Session, Call)>;
    fn paste(&mut self, s: &Session, text: &str) -> Res<Call>;
    fn submit(&mut self, s: &Session) -> Res<Call>;
    fn send(&mut self, s: &Session, text: &str) -> Res<Call>;
    /// One line for a program that reads lines and never asked for bracketed paste (`cat`, a shell).
    fn send_line(&mut self, s: &Session, text: &str) -> Res<Call> {
        self.send(s, text)
    }
    fn read_screen(&mut self, s: &Session) -> Res<(String, Call)>;
    /// The screen and everything that scrolled off it.
    fn read_history(&mut self, s: &Session) -> Res<(String, Call)>;
    fn wait_idle(&mut self, s: &Session, timeout: Duration) -> Res<(Waited, Call)>;
    /// Send and wait as one native call, where the tool has that.
    fn send_wait(&mut self, _s: &Session, _text: &str, _timeout: Duration) -> Res<(Waited, Call)> {
        unsupported("no single call that sends and waits")
    }
    fn kill(&mut self, s: &Session) -> Res<()>;

    /// The command a person would run to look at the session.
    fn attach_argv(&self, s: &Session) -> Res<Vec<String>>;
    /// The runtime's own processes (servers, holders), never the programs it runs.
    fn runtime_pids(&mut self) -> Vec<i32>;
    /// How `runtime_pids` decided, for the report.
    fn attribution(&self) -> String;
    /// Takes the server away and brings it back. Returns what was done, as evidence.
    fn bounce(&mut self, how: Bounce) -> Res<String>;
}
