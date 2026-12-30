//! The daemon: the one socket callers talk to, and the sessions behind it.
//!
//! It owns no session. It starts keepers, reads their rings and answers questions; killed at any moment, it
//! comes back, finds the keepers still running, and answers the same questions.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tarae_vt::lists::{self, Grow};

use tarae_ring::{ChildState, Writer};
use tarae_vt::TaskStatus;
use tarae_vt::table::Table;

use crate::halfway::{self, Halfway};
use crate::home;
use crate::host::{self, Host};
use crate::json::{self, Value, json};
use crate::kept::{self, Has, Left};
use crate::loan::{self, whose};
use crate::resume;
use crate::session::{
    Follow, LABEL_FILE, MOST_CELLS, Revision, SCROLLBACK_STAYS, STOPPED_FILE, Session, View,
    blocked_kind, task_state,
};
use crate::sys::listener::Listener;
use crate::sys::proc::Processes;
use crate::sys::{self, c, pty, start};
use crate::wire::{self, Spec, from_client, to_client};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Every session that has written this much has all of it in memory, so it is small. `Behind` is for bursts, and what
/// comes back after a daemon's death depends on the checkpoints.
const RING_BYTES: u64 = 2 << 20;
/// More than this is not sent any more after Ctrl-C.
const SKIPPED: u64 = 64 << 10;
/// A snapshot with what is above the screen goes in pieces of this size, and ends early for the same reason.
const PART: usize = 32 << 10;
const CHECKPOINT_BYTES: u64 = 512 << 10;
/// A picture from here on is worth giving its memory back for: sessions are attached to one after the other, each on a
/// thread of its own.
const LARGE: usize = 256 << 10;
/// Who has typed so lately may go on in a moment.
const TYPES_ON: Duration = Duration::from_secs(3);

struct Daemon {
    home: PathBuf,
    sessions: Mutex<Table<String, Arc<Session>>>,
    /// Its bell is rung for every change to one of them, and when one comes or goes.
    host: Arc<Host>,
    next_id: Mutex<u64>,
    /// Ids whose program may already be running while `sessions` does not have them yet.
    starting: Mutex<Vec<String>>,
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
        let code = match e.kind() {
            io::ErrorKind::NotConnected => "session_ended",
            io::ErrorKind::WouldBlock => "input_full",
            _ => "io",
        };
        refuse(code, e.to_string())
    }
}

/// Runs the daemon in the foreground until it is told to stop. Returns an error only when it could not start.
pub fn run() -> io::Result<()> {
    let home = home::dir()?;
    let path = home.join("daemon.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        // Somebody may have made everything in the home read-only. Nothing is written into this one.
        .or_else(|why| std::fs::File::open(&path).map_err(|_| why))?;
    let path = home::socket(&home);
    // One that was told to stop is gone from its socket a moment before it lets go of the lock. Whoever started this one
    // waits for it, and nobody would start another.
    let deadline = Instant::now() + Duration::from_secs(2);
    // SAFETY: flock on a descriptor this function owns. Held for the life of the process.
    while unsafe { c::flock(lock.as_raw_fd(), c::LOCK_EX | c::LOCK_NB) } != 0 {
        if UnixStream::connect(&path).is_ok() || Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "a tarae daemon already runs for this home",
            ));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    // For whoever started this one and hears nothing of it: see `client::end_silent`.
    let _ = lock
        .set_len(0)
        .and_then(|()| (&lock).write_all(std::process::id().to_string().as_bytes()));
    #[cfg(not(feature = "windows"))]
    // SAFETY: ignoring signals has no preconditions. A caller that vanished mid-answer, or the terminal that
    // started the daemon closing, must not take it down.
    unsafe {
        c::signal(c::SIGPIPE, c::SIG_IGN);
        c::signal(c::SIGHUP, c::SIG_IGN);
    }
    let left = Left::read(&home);
    let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
    let listener = Listener::bind(&path)?;

    let daemon = Arc::new(Daemon {
        host: Arc::new(Host::new(&home)),
        home,
        sessions: Mutex::new(Table::new()),
        next_id: Mutex::new(1),
        starting: Mutex::default(),
    });
    daemon.recover(left);
    Left::note(&daemon.home);

    loop {
        let Ok(stream) = listener.accept() else {
            continue;
        };
        if !same_user(&stream) {
            continue;
        }
        let daemon = Arc::clone(&daemon);
        let _ = sys::thread("client").spawn(move || daemon.serve(stream));
    }
}

/// Only the user the daemon runs as may talk to it. The directory's mode says the same; this holds even if
/// someone loosens that.
#[cfg(not(feature = "windows"))]
pub(crate) fn same_user(stream: &UnixStream) -> bool {
    // SAFETY: getuid has no preconditions.
    let me = unsafe { c::getuid() };
    peer_uid(stream) == Some(me)
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
fn peer_uid(stream: &UnixStream) -> Option<c::uid_t> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: both out-pointers are valid.
    (unsafe { c::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

#[cfg(feature = "windows")]
pub(crate) use crate::sys::user::is_ours as same_user;

#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    not(feature = "windows")
))]
fn peer_uid(stream: &UnixStream) -> Option<c::uid_t> {
    // SAFETY: zeroed ucred is valid; the kernel writes at most `len` bytes.
    unsafe {
        let mut cred: c::ucred = std::mem::zeroed();
        let mut len = size_of::<c::ucred>() as c::socklen_t;
        let rc = c::getsockopt(
            stream.as_raw_fd(),
            c::SOL_SOCKET,
            c::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        );
        (rc == 0).then_some(cred.uid)
    }
}

impl Daemon {
    fn sessions(&self) -> std::sync::MutexGuard<'_, Table<String, Arc<Session>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Finds the sessions a previous daemon left running, or left finished and not yet removed.
    fn recover(&self, left: Left) {
        let Ok(entries) = std::fs::read_dir(self.home.join("sessions")) else {
            return;
        };
        let mut highest = 0;
        for entry in entries.flatten() {
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            // One that is near the end of the numbers isn't ours, and would leave none for the next.
            if let Some(n) = id.parse::<u64>().ok().filter(|n| *n < u64::MAX / 2) {
                highest = highest.max(n);
            }
            let dir = entry.path();
            let Some((mut spec, label)) = read_meta(&dir) else {
                continue;
            };
            // Earlier daemons wrote down the whole environment. No keeper reads the record: each had its own through
            // a pipe.
            if spec.forget_environment() {
                let _ = write_spec(&dir, &spec);
            }
            let host = Arc::clone(&self.host);
            match Session::recover(id.clone(), label, dir.clone(), spec, host, left) {
                Ok(session) => drop(self.sessions().insert(id, session)),
                // The ring is gone (a reboot, for a shared-memory ring): nothing of the session is left to show.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    home::forget(&dir);
                }
                // Its program may well be running, and the next daemon may get to it: this one had no memory or
                // descriptors to spare, or on Windows it was started by an administrator.
                Err(_) => {}
            }
        }
        *self.next_id.lock().unwrap_or_else(PoisonError::into_inner) = highest + 1;
        // They replay side by side, and nobody is answered before they are done: a screen half replayed, or not
        // at all, would be shown as if it were the program's.
        let deadline = Instant::now() + Duration::from_secs(5);
        for session in self.sessions().values() {
            session.catch_up(deadline.saturating_duration_since(Instant::now()));
        }
    }

    fn serve(&self, stream: UnixStream) {
        let Ok(read_half) = stream.try_clone() else {
            return;
        };
        let mut out = stream;
        let mut requests = BufReader::new(read_half);
        loop {
            let mut line = String::new();
            if !matches!(requests.read_line(&mut line), Ok(n) if n > 0) {
                return;
            }
            if line.trim().is_empty() {
                continue;
            }
            let request: Value = json::parse(&line).unwrap_or(Value::Null);
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let method = request.get("method").and_then(Value::as_str).unwrap_or("");
            let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
            // These two take the connection over.
            if matches!(method, "attach" | "events") {
                let session = p_session(&params).then(|| self.find(&params)).transpose();
                let refusal = match (method, session) {
                    (_, Err(r)) => r,
                    ("events", Ok(session)) => {
                        self.events(&mut out, &id, session.as_deref(), &params);
                        return;
                    }
                    (_, Ok(Some(session))) => {
                        // If this daemon makes way, the caller joins the next one, and has typed nothing here.
                        let begins = halfway::begin();
                        let _ = attach(&session, requests, out, &id, &params, begins);
                        return;
                    }
                    (_, Ok(None)) => refuse("bad_request", "which session? pass its id or label"),
                };
                let error = json!({"code": refusal.code, "message": refusal.message});
                if json::write_line(&mut out, &json!({"id": id, "error": error})).is_err() {
                    return;
                }
                continue;
            }
            let stop = method == "daemon.stop";
            // Of what only looks, or waits, nothing is lost with the answer: the caller asks the next daemon.
            let only_looks = matches!(
                method,
                "daemon.info" | "daemon.stop" | "list" | "get" | "read" | "wait"
            );
            let halfway = if only_looks {
                None
            } else {
                halfway::try_begin()
            };
            let answer = if halfway.is_some() || only_looks {
                self.call(method, &params)
            } else {
                Err(refuse(
                    "stopping",
                    "nothing was done: this daemon is about to make way for another; ask again",
                ))
            };
            let response = match answer {
                Ok(result) => json!({"id": id, "result": result}),
                Err(r) => json!({"id": id, "error": json!({"code": r.code, "message": r.message})}),
            };
            let is_told = json::write_line(&mut out, &response).is_ok();
            drop(halfway);
            if !is_told && !stop {
                return;
            }
            if stop && response.get("error").is_none() {
                // Sessions are not the daemon's to end: their keepers carry on, and the next daemon finds them. The socket
                // stays, for that one to know who was here: see `Left`.
                std::process::exit(0);
            }
        }
    }

    /// Finds a moment in which nobody loses anything if this daemon stops, or refuses. After it nothing begins here any more.
    fn make_way(&self) -> Result<(), Refusal> {
        let busy = |why: String| Err(refuse("busy", why));
        let sessions: Vec<_> = self.sessions().values().cloned().collect();
        if let Some(it) = sessions.iter().find(|it| it.is_typed_at(TYPES_ON)) {
            return busy(format!("a person is typing in session {}", it.id));
        }
        if !halfway::end(Duration::from_secs(1)) {
            return busy("something is being started, sent or ended".to_owned());
        }
        // Over a dead line nobody closes. Whoever typed nothing in all that time has nothing on the way either.
        let patience = Duration::from_secs(1);
        if !halfway::hang_up(patience) && sessions.iter().any(|it| it.is_typed_at(patience)) {
            halfway::go_on();
            return busy("a person has just typed something".to_owned());
        }
        let deadline = Instant::now() + Duration::from_millis(300);
        let left = || deadline.saturating_duration_since(Instant::now());
        if let Some(it) = sessions.iter().find(|it| !it.hand_over(left())) {
            halfway::go_on();
            return busy(format!(
                "the program in session {} hasn't read what was typed",
                it.id
            ));
        }
        Ok(())
    }

    fn call(&self, method: &str, p: &Value) -> Result<Value, Refusal> {
        match method {
            "daemon.info" => Ok(
                json!({"version": VERSION, "pid": std::process::id(), "sessions": self.sessions().len(), "guests": true, "stops_when_quiet": true}),
            ),
            "daemon.stop" => {
                if p.get("when_quiet").and_then(Value::as_bool) == Some(true) {
                    self.make_way()?;
                }
                Ok(json!({"stopping": true}))
            }
            "run" => self.run_session(p),
            "list" => {
                let mut processes = None;
                let one = |s: &Arc<Session>| describe(s, &mut processes);
                Ok(Value::Array(self.sessions().values().map(one).collect()))
            }
            "get" => {
                let session = self.find(p)?;
                Ok(describe(&session, &mut None))
            }
            "read" => {
                let screen = self.find(p)?.screen(uint(p, "history", 0) as usize);
                Ok(json!({
                    "text": screen.text, "cols": screen.cols, "rows": screen.rows,
                    "cursor": json!({"col": screen.cursor.0, "row": screen.cursor.1}),
                    "title": screen.title, "history": screen.history,
                    "history_complete": screen.history_complete, "partial": screen.partial,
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
                // Of a person's keys it remembers whether they leave something half-written.
                if p.get("person").and_then(Value::as_bool) == Some(true) {
                    session.input_of_person(text.as_bytes())?;
                } else {
                    session.input(text.as_bytes())?;
                }
                Ok(json!({"typed": text.len()}))
            }
            "recall" => {
                let word = |key: &str| p.get(key).and_then(Value::as_bool);
                let session = self.find(p)?;
                session.recall(word("draft"), word("helpers") == Some(true));
                Ok(describe(&session, &mut None))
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
                let (cols, rows) = (uint(p, "cols", 0), uint(p, "rows", 0));
                if cols == 0 || rows == 0 {
                    return Err(refuse("bad_request", "cols and rows must be at least 1"));
                }
                let most = u64::from(MOST_CELLS);
                let (cols, rows) = (cols.min(most) as u16, rows.min(most) as u16);
                session.resize((cols, rows), None)?;
                session.wait_for_size();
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
            "wheel" => {
                let session = self.find(p)?;
                let rows = uint(p, "rows", 0).min(32) as usize;
                if rows == 0 {
                    return Err(refuse("bad_request", "rows must be at least 1"));
                }
                let up = p.get("up").and_then(Value::as_bool) == Some(true);
                let place = |key| uint(p, key, 0).min(u64::from(u16::MAX)) as u16;
                let how = session.wheel(up, rows, (place("col"), place("row")))?;
                Ok(json!({"as": how}))
            }
            "click" => {
                let session = self.find(p)?;
                let place = |key| {
                    let at = p.get(key).and_then(Value::as_u64);
                    at.and_then(|at| u16::try_from(at).ok())
                        .ok_or_else(|| refuse("bad_request", "col and row are needed"))
                };
                let is_sent = session.click((place("col")?, place("row")?))?;
                Ok(json!({"as": is_sent.then_some("mouse")}))
            }
            "kill" => {
                let session = self.find(p)?;
                self.end(&session);
                Ok(describe(&session, &mut None))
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
                self.host.bell.ring();
                let _ = Writer::unlink(&session.backing);
                home::forget(&session.dir);
                Ok(json!({"removed": &session.id}))
            }
            "label" => {
                let session = self.find(p)?;
                let label = p.get("label").and_then(Value::as_str);
                session.set_label(label.filter(|l| !l.is_empty()).map(str::to_owned))?;
                Ok(json!({"id": &session.id, "label": session.label()}))
            }
            "colors" => {
                let colors = host::colors_of(p).ok_or_else(|| {
                    refuse(
                        "bad_request",
                        "foreground, background and cursor are #rrggbb, and dark is true or false",
                    )
                })?;
                self.host.set_colors(colors);
                let sessions: Vec<_> = self.sessions().values().cloned().collect();
                for session in &sessions {
                    session.recolor();
                }
                Ok(json!({"sessions": sessions.len()}))
            }
            "report" => {
                let session = self.find(p)?;
                let state =
                    match p.get("state").and_then(Value::as_str).unwrap_or("") {
                        "clear" => None,
                        name => Some(task_state(name).ok_or_else(|| {
                            refuse("bad_request", format!("unknown state {name:?}"))
                        })?),
                    };
                session.report(state.map(|state| {
                    let mut status = TaskStatus::new(state);
                    status.kind = p.get("kind").and_then(Value::as_str).and_then(blocked_kind);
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

    /// Writes a line whenever a session starts, ends, or changes what it can say about itself, until the caller
    /// hangs up. The first lines describe the sessions as they are, so a caller needs no separate `list` that
    /// something could slip past.
    fn events(&self, out: &mut UnixStream, id: &Value, only: Option<&Session>, p: &Value) {
        /// What is known of a session that hasn't been told.
        struct Seen {
            revision: Revision,
            /// When it became that.
            since: Instant,
            /// When its state can be another though nothing has happened that rings.
            again: Option<Instant>,
        }
        /// At most ten looks a second, however much the programs write.
        const PAUSE: Duration = Duration::from_millis(100);
        const SECOND: Duration = Duration::from_secs(1);
        let quiet = Duration::from_millis(uint(p, "quiet_ms", 600));
        let mut told: Table<String, Value> = Table::new();
        let mut seen: Table<String, Seen> = Table::new();
        let Ok(mut listener) = self.host.bell.listen() else {
            return;
        };
        if json::write_line(
            out,
            &json!({"id": id, "result": json!({"subscribed": true})}),
        )
        .is_err()
        {
            return;
        }
        let _ = out.set_nonblocking(true);
        let began = Instant::now();
        loop {
            let sessions: Vec<_> = self.sessions().values().cloned().collect();
            let now = Instant::now();
            // The same moment for all sessions, so that they share one look at the processes.
            let next_second = began + SECOND * (now.duration_since(began).as_secs() as u32 + 1);
            let mut processes = None;
            let mut lines = Vec::new();
            told.retain(|id, _| {
                let here = sessions.iter().any(|s| s.id == *id);
                if !here {
                    lines.put(json!({"event": "removed", "session": id}));
                }
                here
            });
            seen.retain(|id, _| told.contains_key(id));
            for s in &sessions {
                if only.is_some_and(|o| o.id != s.id) {
                    continue;
                }
                let revision = s.revision();
                let since = match seen.get(&s.id) {
                    Some(it) if it.revision == revision => {
                        if it.again.is_none_or(|again| again > now) {
                            continue;
                        }
                        it.since
                    }
                    _ => now,
                };
                let status = s.state_with(&mut processes);
                // Nothing rings for time that passes, nor for a child that starts or ends in silence. What the program states
                // has nothing to do with either. A prompt just submitted may not have started anything yet, so a session
                // rests only once nothing has moved for a second.
                let again = if status.is_stated() || status.source == "keeper" {
                    None
                } else if status.is_settled(quiet) && now.duration_since(since) >= SECOND {
                    Some(next_second)
                } else {
                    Some(now + PAUSE)
                };
                let line = json!({
                    "event": "status", "session": &s.id, "label": s.label(),
                    "state": status.state, "source": status.source,
                    "blocked_kind": status.blocked_kind, "message": status.message.as_ref(),
                    "tasks": status.tasks, "settled": status.is_settled(quiet),
                });
                if told.get(&s.id) != Some(&line) {
                    lines.put(line.clone());
                    told.insert(s.id.clone(), line);
                }
                let it = Seen {
                    revision,
                    since,
                    again,
                };
                seen.insert(s.id.clone(), it);
            }
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            // A caller that does not read must not hold a thread for ever; it is cut off instead.
            if !text.is_empty() && out.write_all(text.as_bytes()).is_err() {
                return;
            }
            let again = seen.values().filter_map(|it| it.again).min();
            listener.wait(
                out,
                again.map(|again| again.saturating_duration_since(Instant::now())),
            );
            // Nothing is expected from the caller: an end of file is it hanging up.
            match out.read(&mut [0u8; 256]) {
                Ok(0) => return,
                Err(e) if e.kind() != io::ErrorKind::WouldBlock => return,
                _ => {}
            }
            std::thread::sleep(PAUSE.saturating_sub(now.elapsed()));
        }
    }

    fn starting(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.starting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, p: &Value) -> Result<Arc<Session>, Refusal> {
        let wanted = match p.get("session") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => return Err(refuse("bad_request", "which session? pass its id or label")),
        };
        // A program can call back before the daemon has finished taking note of having started it.
        for _ in 0..1000 {
            if !self.starting().contains(&wanted) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let sessions = self.sessions();
        if let Some(found) = sessions.get(&wanted) {
            return Ok(Arc::clone(found));
        }
        let mut labelled = sessions
            .values()
            .filter(|s| s.label().as_deref() == Some(&wanted));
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
        let app = app(p)?;
        // A caller on another machine knows neither the folders here nor what an environment here has to say. Without them
        // the program gets this user's home directory, and what this daemon was started with.
        let cwd = match p.get("cwd").and_then(Value::as_str) {
            Some(dir) => PathBuf::from(dir),
            None => home::of_user()?,
        };
        let given = match p.get("env") {
            Some(Value::Array(_)) => strings("env"),
            _ => own_environment(),
        };
        let id = {
            let mut next = self.next_id.lock().unwrap_or_else(PoisonError::into_inner);
            let id = next.to_string();
            *next += 1;
            id
        };
        // The program talks to tarae's terminal, not the caller's: what the caller's TERM promised does not hold.
        let mut env: Vec<std::ffi::OsString> = given
            .into_iter()
            .filter(|e| {
                let e = e.to_string_lossy();
                ![
                    "TERM=",
                    "COLORTERM=",
                    "TARAE_SESSION=",
                    "TERM_PROGRAM=",
                    "TERM_PROGRAM_VERSION=",
                    // Of the terminal around the caller, which has nothing to learn of this one's programs.
                    resume::VARIABLE,
                ]
                .iter()
                .any(|k| e.starts_with(k))
            })
            .collect();
        env.extend(["TERM=xterm-256color".into(), "COLORTERM=truecolor".into()]);
        env.extend(app);
        env.put(format!("TARAE_SESSION={id}").into());
        env.put(format!("TARAE_HOME={}", self.home.display()).into());
        let resume_token = resume::new_token();
        if let Some(token) = &resume_token {
            env.put(format!("{}{token}", resume::VARIABLE).into());
        }

        let path_var = env.iter().find_map(|e| {
            let (name, value) = e.to_str()?.split_once('=')?;
            pty::is_same_variable(name, "PATH").then(|| std::ffi::OsString::from(value))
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
        home::ensure_private(&dir)?;
        let mut spec = Spec {
            socket: home::keeper_socket(&dir),
            ring: home::ring_name(&self.home, &id).into(),
            ring_is_file: false,
            ring_bytes: RING_BYTES,
            checkpoint_bytes: CHECKPOINT_BYTES,
            cols: uint(p, "cols", 120).clamp(2, MOST_CELLS.into()) as u16,
            rows: uint(p, "rows", 40).clamp(2, MOST_CELLS.into()) as u16,
            cwd,
            argv,
            env,
        };
        let label = p.get("label").and_then(Value::as_str).map(str::to_owned);
        self.starting().put(id.clone());
        let mut keeper = start_keeper(&spec);
        if keeper
            .as_ref()
            .is_err_and(|e| e.to_string().starts_with("ring:"))
        {
            // Containers get 64 MB of shared memory by default, about twenty sessions. A file works anywhere.
            spec.ring = dir.join("ring").into();
            spec.ring_is_file = true;
            keeper = start_keeper(&spec);
        }
        #[cfg(feature = "windows")]
        name_home(&mut spec.env);
        // The program has it now, and nobody else needs it: not the record, and not this process.
        spec.forget_environment();
        // As little is what the caller says so of, such as what a person asks of an agent first. What runs is always known.
        let unkept = usize::try_from(uint(p, "unkept", 0)).unwrap_or(usize::MAX);
        spec.argv
            .truncate(spec.argv.len().saturating_sub(unkept).max(1));
        let started = keeper.and_then(|pid| {
            write_meta(&dir, &spec, label.as_deref())?;
            let (cols, rows) = (spec.cols, spec.rows);
            // A caller that attaches next can say now what the program asks before that, which can be at once.
            let view = view(p);
            view.save(&dir);
            let host = Arc::clone(&self.host);
            let session =
                Session::adopt_new(id.clone(), label, dir.clone(), spec, host, resume_token)?;
            if view.cell.is_some() {
                let _ = session.resize((cols, rows), None);
            }
            Ok((pid, session))
        });
        match started {
            Ok((pid, session)) => {
                self.sessions().insert(id.clone(), Arc::clone(&session));
                // Others may have been said since it was opened, when it wasn't among the sessions yet.
                session.recolor();
                lists::keep(&mut self.starting(), |it| *it != id);
                self.host.bell.ring();
                Ok(json!({"id": id, "pid": pid}))
            }
            Err(e) => {
                lists::keep(&mut self.starting(), |it| *it != id);
                home::forget(&dir);
                Err(refuse("spawn_failed", e.to_string()))
            }
        }
    }

    fn paste(&self, p: &Value, submit: bool) -> Result<Value, Refusal> {
        let session = self.find(p)?;
        let text = text_of(p)?;
        let started = std::time::Instant::now();
        let raw = p.get("raw").and_then(Value::as_bool) == Some(true);
        let force = p.get("force").and_then(Value::as_bool) == Some(true);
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
        if !force {
            match session.draft() {
                Has::Nothing => {}
                Has::Something => {
                    return Err(refuse(
                        "draft_present",
                        "a person attached to this session is writing something; pass force to paste into it anyway",
                    ));
                }
                Has::Unknown => {
                    return Err(refuse(
                        "draft_unknown",
                        "a person may have left something half-written here, before this daemon came; it is known again once something is sent there by hand, or pass force",
                    ));
                }
            }
        }
        // An Enter at a question picks whatever answer is highlighted: "Update now", "No, exit", "Yes".
        let at_a_question = || {
            let status = session.status();
            (!force && status.state == "blocked").then(|| {
                let kind = status.blocked_kind.unwrap_or("question");
                refuse(
                    "blocked",
                    format!("the program is waiting for an answer ({kind}), and Enter would give one; answer it with keys, or pass force"),
                )
            })
        };
        if let Some(refusal) = at_a_question() {
            return Err(refusal);
        }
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
            if let Some(refusal) = at_a_question() {
                return Err(refusal);
            }
            let echoed = pasted.as_ref().is_none_or(|o| o.echoed);
            let outcome = session.submit(
                Duration::from_millis(uint(p, "watch_ms", 1_000)),
                raw,
                echoed,
            )?;
            out["submitted"] = json!(match (outcome.evidence, outcome.redrew) {
                (Some(_), _) => "observed",
                // It drew, and the prompt is still where the cursor is: most likely a line break.
                (None, true) => "unconfirmed",
                (None, false) => "unobserved",
            });
            out["evidence"] = json!(outcome.evidence);
            out["submit_ms"] = json!(outcome.took.as_secs_f64() * 1000.0);
        }
        out["total_ms"] = json!(started.elapsed().as_secs_f64() * 1000.0);
        Ok(out)
    }

    /// Ends a session the way closing its terminal window would, and insists if that is ignored.
    fn end(&self, session: &Session) {
        let _ = session.signal(c::SIGHUP);
        if !session.wait_ended(Duration::from_millis(1_500)) {
            let _ = session.signal(c::SIGKILL);
            session.wait_ended(Duration::from_millis(1_500));
        }
    }
}

/// Joins a person's terminal to `session` until either side leaves.
fn attach(
    session: &Arc<Session>,
    mut requests: BufReader<UnixStream>,
    mut out: UnixStream,
    id: &Value,
    p: &Value,
    begins: Halfway,
) -> io::Result<()> {
    struct Joined<'a>(&'a Arc<Session>, Option<u64>, Arc<AtomicBool>, u64);
    impl Drop for Joined<'_> {
        fn drop(&mut self) {
            self.0.unfollow(self.3);
            if let Some(client) = self.1 {
                self.0.leaves(client);
            }
            self.0.attached.fetch_sub(1, Ordering::Relaxed);
            self.2.store(true, Ordering::Release);
        }
    }
    session.attached.fetch_add(1, Ordering::Relaxed);
    let left = Arc::new(AtomicBool::new(false));
    let read_only = p.get("read_only").and_then(Value::as_bool) == Some(true);
    let view = view(p);
    // One that only looks does not change what the program is told, but gets the pictures if it draws them.
    // Nor does a guest, who borrows the size of the session and leaves everything else to its window.
    let guest = p.get("guest").and_then(Value::as_bool) == Some(true);
    let client = (!read_only && !guest).then(|| session.joins(view));
    let (me, sizes) = session.follower();
    let _joined = Joined(session, client, Arc::clone(&left), me);
    let resize = move |session: &Arc<Session>, cols: u16, rows: u16| {
        if guest && (cols, rows) == (0, 0) {
            if session.whose_size(me) == whose::YOURS {
                session.return_size();
            }
            Ok(())
        } else if cols < 2 || rows == 0 {
            Ok(())
        } else if guest {
            session.borrow_size(me, (cols, rows))
        } else {
            session.resize((cols, rows), Some(me))
        }
    };
    let (cols, rows) = (uint(p, "cols", 0) as u16, uint(p, "rows", 0) as u16);
    if !read_only && cols > 1 {
        let _ = resize(session, cols, rows);
        // Its first picture has the size that it came with.
        session.wait_for_size();
    }
    let again = Arc::new(AtomicBool::new(false));
    // Ctrl-C was typed. And how often anything was.
    let stops = Arc::new(AtomicBool::new(false));
    let inputs = Arc::new(AtomicU64::new(0));
    // How many lines from above the screen the caller wants in its pictures.
    let history = p.get("history").and_then(Value::as_u64);
    // And how much of pictures, if a slow line leads to it.
    let image_bytes = match (view.images, uint(p, "image_bytes", 0)) {
        (false, _) => 0,
        (true, 0) => crate::session::CLIENT_IMAGES,
        (true, most) => most as usize,
    };
    let answer = json!({"id": &session.id, "label": session.label(), "scrollback_stays": SCROLLBACK_STAYS, "says_sizes": true});
    json::write_line(&mut out, &json!({"id": id, "result": answer}))?;

    {
        let (session, left) = (Arc::clone(session), Arc::clone(&left));
        let again = Arc::clone(&again);
        let (stops, inputs) = (Arc::clone(&stops), Arc::clone(&inputs));
        let types = if read_only {
            None
        } else {
            halfway::types(&out)
        };
        drop(begins);
        let listens = sys::thread("attached").spawn(move || {
            let mut report = loan::Report::default();
            while let Ok((kind, payload)) = crate::attach::read_frame(&mut requests) {
                let done = match (kind, payload.as_slice()) {
                    (from_client::REPAINT, _) => {
                        again.store(true, Ordering::Release);
                        session.nudge();
                        Ok(())
                    }
                    _ if read_only => Ok(()),
                    (from_client::HERE, _) => {
                        if !guest {
                            session.is_used();
                        }
                        Ok(())
                    }
                    (from_client::INPUT, bytes) => {
                        if report.is_use(bytes) {
                            session.is_typed_at_now();
                            if !guest {
                                session.is_used();
                            }
                        }
                        inputs.fetch_add(1, Ordering::Relaxed);
                        let done = session.typed_by_person(bytes, || left.load(Ordering::Acquire));
                        if matches!(bytes, b"\x03" | b"\x1b[99;5u") {
                            stops.store(true, Ordering::Release);
                            session.nudge();
                        }
                        done
                    }
                    (from_client::RESIZE, &[a, b, c, d]) => {
                        let (cols, rows) = (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]));
                        resize(&session, cols, rows)
                    }
                    (from_client::RESIZE_PIXELS, &[a, b, c, d, w0, w1, h0, h1]) => {
                        let cell = (u16::from_le_bytes([w0, w1]), u16::from_le_bytes([h0, h1]));
                        if let Some(client) = client {
                            session.looks(client, known(cell));
                        }
                        let (cols, rows) = (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]));
                        resize(&session, cols, rows)
                    }
                    _ => Ok(()),
                };
                if done.is_err() {
                    break;
                }
            }
            halfway::types_no_more(types);
            left.store(true, Ordering::Release);
            session.nudge();
        });
        if let Err(why) = listens {
            halfway::types_no_more(types);
            return Err(why);
        }
    }

    let mut send = |kind: u8, payload: &[u8]| {
        let mut framed = Vec::with_capacity(payload.len() + wire::FRAME_HEADER);
        // Only a picture can be larger than a frame, and only as a run of frames does it still paint once.
        let mut kind = kind;
        for part in payload
            .chunks(wire::FRAME_MAX)
            .chain(payload.is_empty().then_some(&[][..]))
        {
            wire::frame(kind, part, &mut framed);
            kind = to_client::OUTPUT;
        }
        out.write_all(&framed)
    };
    // Gives where the output goes on, or nothing if Ctrl-C was typed meanwhile and the rest was left out. The next snapshot takes its place.
    let repaint = |send: &mut dyn FnMut(u8, &[u8]) -> io::Result<()>, lines: u64| {
        sizes.gets_picture();
        let picture = session.picture(lines as usize, image_bytes);
        if history.is_some() {
            let size = [picture.cols, picture.rows].map(u16::to_le_bytes).concat();
            let whose = session.whose_size(me);
            send(to_client::SIZE, &[&size[..], &[whose]].concat())?;
            let mut about = Vec::with_capacity(8);
            about.extend_from_slice(&picture.cols.to_le_bytes());
            about.extend_from_slice(&picture.rows.to_le_bytes());
            about.extend_from_slice(&(picture.bytes.len() as u32).to_le_bytes());
            send(to_client::PICTURE, &about)?;
        }
        let mut is_whole = true;
        if lines == 0 {
            send(to_client::REPAINT, &picture.bytes)?;
        } else {
            for part in picture.bytes.chunks(PART) {
                if stops.load(Ordering::Acquire) {
                    is_whole = false;
                    break;
                }
                send(to_client::REPAINT, part)?;
            }
        }
        let (pos, large) = (picture.pos, picture.bytes.len() >= LARGE);
        drop(picture);
        if large {
            sys::release_kept();
        }
        io::Result::Ok(is_whole.then_some(pos))
    };
    let lines = history.unwrap_or(0);
    let mut pos = repaint(&mut send, lines)?;
    let mut buf = vec![0u8; 64 << 10];
    // A client without `history` can't tell a new picture from more output, so it is not sent one for another size.
    let is_due = || history.is_some() && sizes.is_due() || again.load(Ordering::Acquire);
    while !left.load(Ordering::Acquire) {
        if pos.is_some() && is_due() {
            again.store(false, Ordering::Release);
            pos = repaint(&mut send, lines)?;
            continue;
        }
        // Whoever stops a flood wants to see that it has stopped, and not first all of it that is still to come over a slow line.
        // The screen goes at once, and what is above it when nothing was typed for a moment.
        let is_stopped = stops.swap(false, Ordering::AcqRel) && history.is_some();
        let far = pos.filter(|pos| !is_stopped || session.is_ahead_of(*pos) <= SKIPPED);
        let Some(from) = far else {
            pos = repaint(&mut send, 0)?;
            let session = Arc::clone(session);
            let (again, left, inputs) =
                (Arc::clone(&again), Arc::clone(&left), Arc::clone(&inputs));
            sys::thread("whole").spawn(move || {
                for _ in 0..10 {
                    let before = inputs.load(Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(500));
                    if left.load(Ordering::Acquire) || inputs.load(Ordering::Relaxed) == before {
                        break;
                    }
                }
                again.store(true, Ordering::Release);
                session.nudge();
            })?;
            continue;
        };
        if let Some((cols, rows)) = sizes.takes_size(from) {
            if history.is_some() {
                let size = [cols, rows].map(u16::to_le_bytes).concat();
                send(to_client::RESIZED, &size)?;
            }
            continue;
        }
        let stop = || left.load(Ordering::Acquire) || is_due() || sizes.has_size();
        match session.follow(from, &mut buf, stop) {
            Follow::Bytes(n) => {
                // A size may have come meanwhile, and what follows it was written for that.
                let n = sizes.until_size(from, n);
                if n == 0 {
                    continue;
                }
                send(to_client::OUTPUT, &buf[..n])?;
                pos = Some(from + n as u64);
            }
            Follow::Nothing => {}
            Follow::Behind => pos = repaint(&mut send, lines)?,
            Follow::Ended => {
                send(
                    to_client::ENDED,
                    describe(session, &mut None).to_string().as_bytes(),
                )?;
                break;
            }
        }
    }
    Ok(())
}

/// A size with nothing in it is not one.
fn known(cell: (u16, u16)) -> Option<(u16, u16)> {
    (cell.0 > 0 && cell.1 > 0).then_some(cell)
}

/// How a caller says that it draws: `images`, `cell_width` and `cell_height`. Without them it does not draw pictures.
fn view(p: &Value) -> View {
    let side = |key| u16::try_from(uint(p, key, 0)).unwrap_or(0);
    View {
        images: p.get("images").and_then(Value::as_bool) == Some(true),
        cell: known((side("cell_width"), side("cell_height"))),
    }
}

/// `TERM_PROGRAM` and its version: the application that the person sees the program in, if the caller says that it is one
/// (`app`, `app_version`). What the caller's own environment says is left out, as that is the terminal around the caller.
fn app(p: &Value) -> Result<Vec<std::ffi::OsString>, Refusal> {
    let word = |key: &str| match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(it)) if !it.is_empty() && !it.chars().any(char::is_control) => {
            Ok(Some(it.clone()))
        }
        _ => Err(refuse("bad_request", format!("{key} is not a name"))),
    };
    let (name, version) = (word("app")?, word("app_version")?);
    let Some(name) = name else {
        return Ok(vec!["TERM_PROGRAM=tarae".into()]);
    };
    let mut all = vec![format!("TERM_PROGRAM={name}").into()];
    if let Some(version) = version {
        all.put(format!("TERM_PROGRAM_VERSION={version}").into());
    }
    Ok(all)
}

fn p_session(p: &Value) -> bool {
    p.get("session").is_some_and(|s| !s.is_null())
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
        "message": status.message.as_ref(),
        "tasks": status.tasks,
        "busy_children": status.busy_children,
        "quiet_ms": status.quiet_ms,
        "ready": status.ready,
        "bracketed_paste": status.bracketed_paste,
        "draft": match status.draft {
            Has::Nothing => Some(false),
            Has::Something => Some(true),
            Has::Unknown => None,
        },
        "helpers_known": status.helpers_known,
    })
}

fn describe(session: &Arc<Session>, processes: &mut Option<Processes>) -> Value {
    let status = session.status_with(processes);
    let (pid, exit) = match status.child {
        ChildState::Running { pid } => (Some(pid), Value::Null),
        ChildState::Exited { pid, code } => (Some(pid), json!({"code": code})),
        ChildState::Signaled { pid, signal } => (Some(pid), json!({"signal": signal})),
        ChildState::NotStarted => (None, Value::Null),
    };
    let stopped_by = (!exit.is_null())
        .then(|| std::fs::read_to_string(session.dir.join(STOPPED_FILE)).ok())
        .flatten();
    json!({
        "id": &session.id,
        "label": session.label(),
        "pid": pid,
        "exit": exit,
        "stopped_by": stopped_by,
        "cwd": session.spec.cwd.to_string_lossy().into_owned(),
        "argv": session.spec.argv.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        "status": status_json(&status),
        "attached": session.attached.load(Ordering::Relaxed),
        "used": session.last_used(),
        "cell": session.cell().map(|(width, height)| vec![u64::from(width), u64::from(height)]),
        "output_bytes": session.head(),
        "resume": session.resumes_with(),
    })
}

/// The program that keeps sessions: this one. A build can name another, which is how the tests run one compiler's
/// daemon with the other's keeper.
fn keeper_program() -> io::Result<PathBuf> {
    match option_env!("TARAE_KEEPER_PROGRAM") {
        Some(path) => Ok(PathBuf::from(path)),
        None => crate::sys::program(),
    }
}

static APART: AtomicBool = AtomicBool::new(false);

/// For a program that has the daemon in it: from here on it is as with `TARAE_APART`, see `ask_keeper`. Other systems than macOS
/// have no need of it.
pub fn keep_apart() {
    APART.store(true, Ordering::Relaxed);
}

/// With `TARAE_APART` in its environment the daemon has each keeper in a coalition of its own, see `sys::apart`. It isn't
/// always so because macOS then asks for what a program may see in the name of this program, and not of the terminal that
/// it was started from.
#[cfg(target_os = "macos")]
fn ask_keeper(program: &Path, spec: &Spec) -> io::Result<String> {
    if (APART.load(Ordering::Relaxed) || std::env::var_os("TARAE_APART").is_some())
        && let Some(dir) = spec.socket.parent()
        && let Some(verdict) = crate::sys::apart::ask(program, "__keeper", dir, &spec.encode())?
    {
        return Ok(verdict);
    }
    start::ask(program, "__keeper", &spec.encode())
}

#[cfg(not(target_os = "macos"))]
fn ask_keeper(program: &Path, spec: &Spec) -> io::Result<String> {
    start::ask(program, "__keeper", &spec.encode())
}

/// Starts a keeper for `spec` and returns the program's pid once the program is running.
fn start_keeper(spec: &Spec) -> io::Result<u32> {
    let verdict = ask_keeper(&keeper_program()?, spec)?;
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

fn own_environment() -> Vec<std::ffi::OsString> {
    let mut all = Vec::new();
    for (name, value) in std::env::vars_os() {
        let mut pair = name;
        pair.push("=");
        pair.push(&value);
        all.put(pair);
    }
    all
}

/// The session's record on disk: what a later daemon needs to find its keeper and ring again. Not what the program got in
/// its environment, which can have secrets; see `Spec::forget_environment`.
fn write_meta(dir: &Path, spec: &Spec, label: Option<&str>) -> io::Result<()> {
    write_spec(dir, spec)?;
    if let Some(label) = label {
        std::fs::write(dir.join(LABEL_FILE), label)?;
    }
    Ok(())
}

/// In one step: without it a session is lost.
fn write_spec(dir: &Path, spec: &Spec) -> io::Result<()> {
    kept::replace(dir, "spec", &spec.encode())
}

fn read_meta(dir: &Path) -> Option<(Spec, Option<String>)> {
    let spec = Spec::decode(&std::fs::read(dir.join("spec")).ok()?)?;
    Some((spec, std::fs::read_to_string(dir.join(LABEL_FILE)).ok()))
}

/// The record keeps `HOME`, which is another variable on Windows. The program doesn't hear of this.
#[cfg(feature = "windows")]
fn name_home(env: &mut Vec<std::ffi::OsString>) {
    let has = |wanted: &str, pair: &std::ffi::OsString| {
        let pair = pair.to_string_lossy();
        let (name, value) = pair.split_once('=')?;
        pty::is_same_variable(name, wanted).then(|| value.to_owned())
    };
    if !env.iter().any(|it| has("HOME", it).is_some())
        && let Some(home) = env.iter().find_map(|it| has("USERPROFILE", it))
    {
        env.put(format!("HOME={home}").into());
    }
}

fn signal_number(name: &str) -> Option<i32> {
    Some(match name.trim_start_matches("SIG") {
        "INT" => c::SIGINT,
        "TERM" => c::SIGTERM,
        "HUP" => c::SIGHUP,
        "KILL" => c::SIGKILL,
        "QUIT" => c::SIGQUIT,
        #[cfg(not(feature = "windows"))]
        "USR1" => c::SIGUSR1,
        #[cfg(not(feature = "windows"))]
        "USR2" => c::SIGUSR2,
        #[cfg(not(feature = "windows"))]
        "WINCH" => c::SIGWINCH,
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
