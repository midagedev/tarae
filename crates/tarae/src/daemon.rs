//! The daemon: the one socket callers talk to, and the sessions behind it.
//!
//! It owns no session. It starts keepers, reads their rings and answers questions; killed at any moment, it
//! comes back, finds the keepers still running, and answers the same questions.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tarae_ring::{ChildState, Writer};
use tarae_vt::{BlockedKind, TaskState, TaskStatus};

use crate::home;
use crate::session::Session;
use crate::sys::pty;
use crate::wire::Spec;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const RING_BYTES: u64 = 8 << 20;
const CHECKPOINT_BYTES: u64 = 512 << 10;

struct Daemon {
    home: PathBuf,
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    next_id: Mutex<u64>,
}

/// A refusal a caller can act on: a stable code, and a sentence for a person.
struct Refusal {
    code: &'static str,
    message: String,
}

fn refuse(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

impl From<io::Error> for Refusal {
    fn from(e: io::Error) -> Refusal {
        let code = if e.kind() == io::ErrorKind::NotConnected {
            "session_ended"
        } else {
            "io"
        };
        refuse(code, e.to_string())
    }
}

/// Runs the daemon in the foreground until it is told to stop. Returns an error only when it could not start.
pub fn run() -> io::Result<()> {
    let home = home::dir()?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("daemon.lock"))?;
    // SAFETY: flock on a descriptor this function owns. Held for the life of the process.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "a tarae daemon already runs for this home",
        ));
    }
    // SAFETY: ignoring signals has no preconditions. A caller that vanished mid-answer, or the terminal that
    // started the daemon closing, must not take it down.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let path = home::socket(&home);
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;

    let daemon = Arc::new(Daemon {
        home,
        sessions: Mutex::new(BTreeMap::new()),
        next_id: Mutex::new(1),
    });
    daemon.recover();

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if !same_user(&stream) {
            continue;
        }
        let daemon = Arc::clone(&daemon);
        let _ = std::thread::Builder::new()
            .name("client".into())
            .spawn(move || daemon.serve(stream));
    }
    drop(lock);
    Ok(())
}

/// Only the user the daemon runs as may talk to it. The directory's mode says the same; this holds even if
/// someone loosens that.
fn same_user(stream: &UnixStream) -> bool {
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    peer_uid(stream) == Some(me)
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: both out-pointers are valid.
    (unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    // SAFETY: zeroed ucred is valid; the kernel writes at most `len` bytes.
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = size_of::<libc::ucred>() as libc::socklen_t;
        let rc = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        );
        (rc == 0).then_some(cred.uid)
    }
}

impl Daemon {
    fn sessions(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<Session>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Finds the sessions a previous daemon left running, or left finished and not yet removed.
    fn recover(&self) {
        let Ok(entries) = std::fs::read_dir(self.home.join("sessions")) else {
            return;
        };
        let mut highest = 0;
        for entry in entries.flatten() {
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if let Ok(n) = id.parse::<u64>() {
                highest = highest.max(n);
            }
            let dir = entry.path();
            let Some((spec, label)) = read_meta(&dir) else {
                continue;
            };
            match Session::recover(id.clone(), label, dir.clone(), spec) {
                Ok(session) => drop(self.sessions().insert(id, session)),
                // The ring is gone (a reboot, for a shared-memory ring): nothing of the session is left to show.
                Err(_) => drop(std::fs::remove_dir_all(&dir)),
            }
        }
        *self.next_id.lock().unwrap_or_else(PoisonError::into_inner) = highest + 1;
    }

    fn serve(&self, stream: UnixStream) {
        let Ok(read_half) = stream.try_clone() else {
            return;
        };
        let mut out = stream;
        for line in BufReader::new(read_half).lines() {
            let Ok(line) = line else { return };
            if line.trim().is_empty() {
                continue;
            }
            let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let method = request.get("method").and_then(Value::as_str).unwrap_or("");
            let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
            let stop = method == "daemon.stop";
            let response = match self.call(method, &params) {
                Ok(result) => json!({"id": id, "result": result}),
                Err(r) => json!({"id": id, "error": {"code": r.code, "message": r.message}}),
            };
            if writeln!(out, "{response}").is_err() {
                return;
            }
            if stop {
                // Sessions are not the daemon's to end: their keepers carry on, and the next daemon finds them.
                let _ = std::fs::remove_file(home::socket(&self.home));
                std::process::exit(0);
            }
        }
    }

    fn call(&self, method: &str, p: &Value) -> Result<Value, Refusal> {
        match method {
            "daemon.info" => Ok(
                json!({"version": VERSION, "pid": std::process::id(), "sessions": self.sessions().len()}),
            ),
            "daemon.stop" => Ok(json!({"stopping": true})),
            "run" => self.run_session(p),
            "list" => Ok(Value::Array(
                self.sessions().values().map(|s| describe(s)).collect(),
            )),
            "get" => {
                let session = self.find(p)?;
                Ok(describe(&session))
            }
            "read" => {
                let screen = self.find(p)?.screen(uint(p, "history", 0) as usize);
                Ok(json!({
                    "text": screen.text, "cols": screen.cols, "rows": screen.rows,
                    "cursor": {"col": screen.cursor.0, "row": screen.cursor.1},
                    "title": screen.title, "partial": screen.partial,
                }))
            }
            "paste" => self.paste(p, false),
            "send" => self.paste(p, true),
            "keys" => {
                let session = self.find(p)?;
                let mut bytes = Vec::new();
                for key in p
                    .get("keys")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let name = key.as_str().unwrap_or("");
                    bytes.extend(
                        key_bytes(name).ok_or_else(|| {
                            refuse("unknown_key", format!("unknown key {name:?}"))
                        })?,
                    );
                }
                session.input(&bytes)?;
                Ok(json!({"typed": bytes.len()}))
            }
            "type" => {
                let session = self.find(p)?;
                let text = text_of(p)?;
                session.input(text.as_bytes())?;
                Ok(json!({"typed": text.len()}))
            }
            "wait" => {
                let session = self.find(p)?;
                let timeout = Duration::from_millis(uint(p, "timeout_ms", 600_000));
                let quiet = Duration::from_millis(uint(p, "quiet_ms", 600));
                let started = std::time::Instant::now();
                let (status, reached) = session.wait_idle(timeout, quiet);
                let mut out = status_json(&status);
                out["reached"] = json!(reached);
                out["waited_ms"] = json!(started.elapsed().as_millis() as u64);
                Ok(out)
            }
            "resize" => {
                let session = self.find(p)?;
                let (cols, rows) = (uint(p, "cols", 0) as u16, uint(p, "rows", 0) as u16);
                if cols == 0 || rows == 0 {
                    return Err(refuse("bad_request", "cols and rows must be at least 1"));
                }
                session.resize(cols, rows)?;
                Ok(json!({"cols": cols, "rows": rows}))
            }
            "signal" => {
                let session = self.find(p)?;
                let name = p.get("signal").and_then(Value::as_str).unwrap_or("TERM");
                let number = signal_number(name)
                    .ok_or_else(|| refuse("bad_request", format!("unknown signal {name:?}")))?;
                session.signal(number)?;
                Ok(json!({"signal": name}))
            }
            "kill" => {
                let session = self.find(p)?;
                self.end(&session);
                Ok(describe(&session))
            }
            "remove" => {
                let session = self.find(p)?;
                if !session.is_ended() {
                    if p.get("force").and_then(Value::as_bool) != Some(true) {
                        return Err(refuse(
                            "still_running",
                            "the session is still running; kill it first, or pass force",
                        ));
                    }
                    self.end(&session);
                }
                self.sessions().remove(&session.id);
                let _ = Writer::unlink(&session.backing);
                let _ = std::fs::remove_dir_all(&session.dir);
                Ok(json!({"removed": session.id}))
            }
            "report" => {
                let session = self.find(p)?;
                let state = match p.get("state").and_then(Value::as_str).unwrap_or("") {
                    "working" => Some(TaskState::Working),
                    "idle" => Some(TaskState::Idle),
                    "done" => Some(TaskState::Done),
                    "blocked" => Some(TaskState::Blocked),
                    "error" => Some(TaskState::Error),
                    "clear" => None,
                    other => return Err(refuse("bad_request", format!("unknown state {other:?}"))),
                };
                session.report(state.map(|state| {
                    let mut status = TaskStatus::new(state);
                    status.kind = match p.get("kind").and_then(Value::as_str) {
                        Some("permission") => Some(BlockedKind::Permission),
                        Some("question") => Some(BlockedKind::Question),
                        Some("auth") => Some(BlockedKind::Auth),
                        _ => None,
                    };
                    status.message = p.get("message").and_then(Value::as_str).map(str::to_owned);
                    status
                }));
                Ok(status_json(&session.status()))
            }
            other => Err(refuse(
                "unknown_method",
                format!("unknown method {other:?}"),
            )),
        }
    }

    fn find(&self, p: &Value) -> Result<Arc<Session>, Refusal> {
        let wanted = match p.get("session") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => return Err(refuse("bad_request", "which session? pass its id or label")),
        };
        let sessions = self.sessions();
        if let Some(found) = sessions.get(&wanted) {
            return Ok(Arc::clone(found));
        }
        let mut labelled = sessions
            .values()
            .filter(|s| s.label.as_deref() == Some(&wanted));
        match (labelled.next(), labelled.next()) {
            (Some(one), None) => Ok(Arc::clone(one)),
            (Some(_), Some(_)) => Err(refuse(
                "ambiguous",
                format!("more than one session is labelled {wanted:?}; use an id"),
            )),
            _ => Err(refuse("no_such_session", format!("no session {wanted:?}"))),
        }
    }

    fn run_session(&self, p: &Value) -> Result<Value, Refusal> {
        let strings = |key: &str| -> Vec<std::ffi::OsString> {
            p.get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(Into::into)
                .collect()
        };
        let mut argv = strings("argv");
        if argv.is_empty() {
            return Err(refuse("bad_request", "nothing to run"));
        }
        let cwd = PathBuf::from(
            p.get("cwd")
                .and_then(Value::as_str)
                .ok_or_else(|| refuse("bad_request", "cwd is required"))?,
        );
        let id = {
            let mut next = self.next_id.lock().unwrap_or_else(PoisonError::into_inner);
            let id = next.to_string();
            *next += 1;
            id
        };
        // The program talks to tarae's terminal, not the caller's: what the caller's TERM promised does not hold.
        let mut env: Vec<std::ffi::OsString> = strings("env")
            .into_iter()
            .filter(|e| {
                let e = e.to_string_lossy();
                ![
                    "TERM=",
                    "COLORTERM=",
                    "TARAE_SESSION=",
                    "TERM_PROGRAM=",
                    "TERM_PROGRAM_VERSION=",
                ]
                .iter()
                .any(|k| e.starts_with(k))
            })
            .collect();
        env.extend([
            "TERM=xterm-256color".into(),
            "COLORTERM=truecolor".into(),
            "TERM_PROGRAM=tarae".into(),
        ]);
        env.push(format!("TARAE_SESSION={id}").into());
        env.push(format!("TARAE_HOME={}", self.home.display()).into());

        let path_var = env.iter().find_map(|e| {
            e.to_str()?
                .strip_prefix("PATH=")
                .map(std::ffi::OsString::from)
        });
        let program =
            pty::resolve_program(&argv[0], path_var.as_deref(), &cwd).ok_or_else(|| {
                refuse(
                    "not_found",
                    format!("{}: no such program on PATH", argv[0].to_string_lossy()),
                )
            })?;
        argv[0] = program.into();

        let dir = home::session_dir(&self.home, &id);
        std::fs::create_dir_all(&dir)?;
        let spec = Spec {
            socket: dir.join("k.sock"),
            ring: home::ring_name(&self.home, &id).into(),
            ring_is_file: false,
            ring_bytes: RING_BYTES,
            checkpoint_bytes: CHECKPOINT_BYTES,
            cols: uint(p, "cols", 120).clamp(2, 1000) as u16,
            rows: uint(p, "rows", 40).clamp(2, 1000) as u16,
            cwd,
            argv,
            env,
        };
        let label = p.get("label").and_then(Value::as_str).map(str::to_owned);
        let started = start_keeper(&spec).and_then(|pid| {
            write_meta(&dir, &spec, label.as_deref())?;
            let session = Session::adopt_new(id.clone(), label, dir.clone(), spec)?;
            Ok((pid, session))
        });
        match started {
            Ok((pid, session)) => {
                self.sessions().insert(id.clone(), session);
                Ok(json!({"id": id, "pid": pid}))
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(refuse("spawn_failed", e.to_string()))
            }
        }
    }

    fn paste(&self, p: &Value, submit: bool) -> Result<Value, Refusal> {
        let session = self.find(p)?;
        let text = text_of(p)?;
        let started = std::time::Instant::now();
        let raw = p.get("raw").and_then(Value::as_bool) == Some(true);
        if !raw {
            // A multi-line paste into something that is not taking pastes is a script run line by line.
            let ready = Duration::from_millis(uint(p, "ready_timeout_ms", 15_000));
            session.wait_ready(ready).map_err(|status| {
                let why = match status.state {
                    "exited" | "lost" => "the program is gone".to_owned(),
                    _ => format!("the program did not turn bracketed paste on within {} ms; pass raw to type the text anyway", ready.as_millis()),
                };
                refuse(if status.bracketed_paste { "session_ended" } else { "not_ready" }, why)
            })?;
        }
        let waited_ready = started.elapsed();
        let settle = Duration::from_millis(uint(p, "settle_ms", 12));
        let settle_max = Duration::from_millis(uint(p, "settle_max_ms", 400));
        let pasted = if raw {
            session.input(text.as_bytes())?;
            None
        } else {
            Some(session.paste(&text, settle, settle_max)?)
        };
        let mut out = json!({
            "pasted": true,
            "ready_ms": waited_ready.as_millis() as u64,
            "echoed": pasted.as_ref().map(|o| o.echoed),
            "paste_ms": pasted.as_ref().map(|o| o.took.as_secs_f64() * 1000.0),
        });
        if submit {
            let outcome = session.submit(Duration::from_millis(uint(p, "watch_ms", 1_000)))?;
            out["submitted"] = json!(if outcome.evidence.is_some() {
                "observed"
            } else {
                "unobserved"
            });
            out["evidence"] = json!(outcome.evidence);
            out["submit_ms"] = json!(outcome.took.as_secs_f64() * 1000.0);
        }
        out["total_ms"] = json!(started.elapsed().as_secs_f64() * 1000.0);
        Ok(out)
    }

    /// Ends a session the way closing its terminal window would, and insists if that is ignored.
    fn end(&self, session: &Session) {
        let _ = session.signal(libc::SIGHUP);
        if !session.wait_ended(Duration::from_millis(1_500)) {
            let _ = session.signal(libc::SIGKILL);
            session.wait_ended(Duration::from_millis(1_500));
        }
    }
}

fn uint(p: &Value, key: &str, default: u64) -> u64 {
    p.get(key).and_then(Value::as_u64).unwrap_or(default)
}

fn text_of(p: &Value) -> Result<String, Refusal> {
    p.get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| refuse("bad_request", "text is required"))
}

fn status_json(status: &crate::session::Status) -> Value {
    json!({
        "state": status.state,
        "source": status.source,
        "blocked_kind": status.blocked_kind,
        "busy_children": status.busy_children,
        "quiet_ms": status.quiet_ms,
        "ready": status.ready,
        "bracketed_paste": status.bracketed_paste,
    })
}

fn describe(session: &Session) -> Value {
    let status = session.status();
    let (pid, exit) = match status.child {
        ChildState::Running { pid } => (Some(pid), Value::Null),
        ChildState::Exited { pid, code } => (Some(pid), json!({"code": code})),
        ChildState::Signaled { pid, signal } => (Some(pid), json!({"signal": signal})),
        ChildState::NotStarted => (None, Value::Null),
    };
    json!({
        "id": session.id,
        "label": session.label,
        "pid": pid,
        "exit": exit,
        "cwd": session.spec.cwd,
        "argv": session.spec.argv.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>(),
        "status": status_json(&status),
        "output_bytes": session.head(),
    })
}

/// Starts a keeper for `spec` and returns the program's pid once the program is running.
fn start_keeper(spec: &Spec) -> io::Result<u32> {
    let mut starter = Command::new(std::env::current_exe()?)
        .arg("__keeper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = starter.stdin.take() {
        stdin.write_all(&spec.encode())?;
    }
    let mut verdict = String::new();
    if let Some(mut stdout) = starter.stdout.take() {
        stdout.read_to_string(&mut verdict)?;
    }
    let _ = starter.wait();
    let verdict = verdict.trim();
    match verdict.strip_prefix("ok ").and_then(|pid| pid.parse().ok()) {
        Some(pid) => Ok(pid),
        None => Err(io::Error::other(
            verdict
                .strip_prefix("err ")
                .unwrap_or("the keeper said nothing")
                .to_owned(),
        )),
    }
}

/// The session's record on disk: what a later daemon needs to find its keeper and ring again.
fn write_meta(dir: &Path, spec: &Spec, label: Option<&str>) -> io::Result<()> {
    std::fs::write(dir.join("spec"), spec.encode())?;
    if let Some(label) = label {
        std::fs::write(dir.join("label"), label)?;
    }
    Ok(())
}

fn read_meta(dir: &Path) -> Option<(Spec, Option<String>)> {
    let spec = Spec::decode(&std::fs::read(dir.join("spec")).ok()?)?;
    Some((spec, std::fs::read_to_string(dir.join("label")).ok()))
}

fn signal_number(name: &str) -> Option<i32> {
    Some(match name.trim_start_matches("SIG") {
        "INT" => libc::SIGINT,
        "TERM" => libc::SIGTERM,
        "HUP" => libc::SIGHUP,
        "KILL" => libc::SIGKILL,
        "QUIT" => libc::SIGQUIT,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        "WINCH" => libc::SIGWINCH,
        _ => return None,
    })
}

/// The bytes a terminal sends for a named key.
fn key_bytes(name: &str) -> Option<Vec<u8>> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "enter" | "return" => b"\r".to_vec(),
        "tab" => b"\t".to_vec(),
        "shift-tab" | "backtab" => b"\x1b[Z".to_vec(),
        "escape" | "esc" => b"\x1b".to_vec(),
        "backspace" => b"\x7f".to_vec(),
        "delete" => b"\x1b[3~".to_vec(),
        "space" => b" ".to_vec(),
        "up" => b"\x1b[A".to_vec(),
        "down" => b"\x1b[B".to_vec(),
        "right" => b"\x1b[C".to_vec(),
        "left" => b"\x1b[D".to_vec(),
        "home" => b"\x1b[H".to_vec(),
        "end" => b"\x1b[F".to_vec(),
        "pageup" => b"\x1b[5~".to_vec(),
        "pagedown" => b"\x1b[6~".to_vec(),
        _ => {
            let letter = lower
                .strip_prefix("ctrl-")
                .or_else(|| lower.strip_prefix("c-"))?;
            match letter.as_bytes() {
                [c @ b'a'..=b'z'] => vec![c - b'a' + 1],
                b"[" => vec![0x1b],
                b"\\" => vec![0x1c],
                b"]" => vec![0x1d],
                _ => return None,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_are_what_a_terminal_sends() {
        assert_eq!(key_bytes("Enter").unwrap(), b"\r");
        assert_eq!(key_bytes("ctrl-c").unwrap(), [3]);
        assert_eq!(key_bytes("C-d").unwrap(), [4]);
        assert_eq!(key_bytes("esc").unwrap(), [0x1b]);
        assert!(key_bytes("ctrl-").is_none());
        assert!(key_bytes("hyper-x").is_none());
    }
}
