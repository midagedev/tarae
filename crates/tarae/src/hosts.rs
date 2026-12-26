//! The sessions of other machines. `tarae link NAME -- COMMAND…` starts a command, an `ssh` as a rule, that runs
//! `tarae bridge` over there, and listens on a socket here that is as good as that machine's daemon: the same requests and
//! the same answers. It starts the command again when the line breaks.
//!
//! What is in `$TARAE_HOME/hosts/NAME`: `daemon.sock`, the file `state`, and `lock`, which one link holds.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::bridge::{self, Greeting, Line, PROTOCOL};
use crate::client::Client;
use crate::json::{self, Value, json};
use crate::sys::listener::Listener;
use crate::sys::{self, c, pty, start};
use crate::{daemon, home};

/// How often the other side is asked for a sign of life, and how often in vain before the line counts as dead.
const ASK: Duration = Duration::from_secs(2);
/// The same after this machine has slept, or when somebody says that now is a good time.
const ASK_SOON: Duration = Duration::from_secs(1);
const IN_VAIN: u32 = 3;
/// How long the command may take until the greeting is there.
const GREETING: Duration = Duration::from_secs(30);
/// How long it waits before the next try, twice as long each time.
const RETRY: Duration = Duration::from_secs(1);
const RETRY_MOST: Duration = Duration::from_secs(15);
/// The same if trying again won't help until somebody has done something about it. An `ssh` server may lock out whoever is
/// refused often.
const RETRY_REFUSED: Duration = Duration::from_secs(300);
/// A line that was up for so long is worth an immediate try.
const WAS_UP: Duration = Duration::from_secs(10);
/// This much more on the clock than was waited for means that the machine slept.
const SLEPT: Duration = Duration::from_secs(3);

const NAME_MOST: usize = 64;
const WHY_MOST: usize = 200;

/// What is known of a link, as the file `state` says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// `connecting`, `up`, `down`, which it gets out of by itself, or `refused`, which somebody has to look at.
    pub state: String,
    /// What went wrong, in the words of the command if it had any.
    pub why: Option<String>,
    /// Which tarae runs there, if that was ever said.
    pub version: Option<String>,
    /// When this state began, in seconds since 1970.
    pub since: u64,
    /// The process of the link. The file stays when it is killed.
    pub pid: u32,
}

/// Whether it can be the name of a link: letters, digits, `.`, `_` and `-`, and neither `.` nor `-` in front.
pub fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MOST
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|it| it.is_ascii_alphanumeric() || matches!(it, b'.' | b'_' | b'-'))
}

fn dir(name: &str) -> io::Result<PathBuf> {
    if !is_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{name:?} can't be a host's name: up to {NAME_MOST} letters, digits, '.', '_' and '-'"
            ),
        ));
    }
    Ok(home::host_dir(&home::dir()?, name))
}

/// Where the link of that name listens, for `Client::connect_to`. There needn't be one.
pub fn socket(name: &str) -> io::Result<PathBuf> {
    Ok(home::socket(&dir(name)?))
}

/// What the link of that name last said of itself. `None` if there never was one.
pub fn state(name: &str) -> Option<State> {
    let text = std::fs::read_to_string(dir(name).ok()?.join("state")).ok()?;
    let it: Value = json::parse(&text).ok()?;
    let word = |key: &str| it.get(key).and_then(Value::as_str).map(str::to_owned);
    let number = |key: &str| it.get(key).and_then(Value::as_u64);
    Some(State {
        state: word("state")?,
        why: word("why"),
        version: word("version"),
        since: number("since")?,
        pid: number("pid")? as u32,
    })
}

/// A client of the daemon over there. An error is also for a person.
pub fn connect(name: &str) -> io::Result<Client> {
    Client::connect_to(&socket(name)?).map_err(|_| {
        // The file may be from a link that was killed.
        io::Error::other(format!(
            "{name} isn't linked; `tarae link {name} -- COMMAND…` does that"
        ))
    })
}

/// How the link is, in a few words for a person.
pub fn condition(name: &str) -> String {
    match state(name) {
        Some(State {
            state,
            why: Some(why),
            ..
        }) => format!("{name} is {state}: {why}"),
        Some(it) => format!("{name} is {}", it.state),
        None => format!("{name} isn't linked"),
    }
}

/// What the threads of a link tell its first one.
struct Now {
    /// Where new connections go, while it is up.
    line: Option<Arc<Line>>,
    /// Counts the commands, so that a thread of an earlier one isn't heard.
    turn: u32,
    stage: Stage,
    /// The last line that the command wrote to its errors, and whether that has ended.
    error: String,
    errors_over: bool,
    /// Somebody said that now is a good time to try.
    is_asked: bool,
    /// Whoever wanted the link is gone.
    is_over: bool,
}

#[derive(Clone)]
enum Stage {
    Starting,
    /// With the version of the other side.
    Up(String),
    /// What came first wasn't the greeting that was expected.
    Refused(String),
    /// With what was wrong if it didn't just end.
    Ended(Option<String>),
    /// It has stopped answering, or nobody wants it any more.
    Dead(String),
}

struct Link {
    name: String,
    dir: PathBuf,
    now: Mutex<Now>,
    changed: Condvar,
    /// The state that was last said, and since when it is so.
    said: Mutex<(String, u64)>,
}

/// How a command ended.
struct Ended {
    is_refused: bool,
    was_up: Duration,
    why: String,
}

/// `tarae link`: keeps the line up until it is killed, or until stdin ends if it is `while_stdin`. Then each line on stdin
/// means that now is a good time to ask the other side, or to try again.
pub fn run(name: &str, command: &[String], while_stdin: bool) -> io::Result<()> {
    let dir = dir(name)?;
    let cwd = std::env::current_dir()?;
    let path = std::env::var_os("PATH");
    let Some((program, arguments)) = command.split_first() else {
        return Err(io::Error::other("the command is missing"));
    };
    let program = pty::resolve_program(program.as_ref(), path.as_deref(), &cwd)
        .ok_or_else(|| io::Error::other(format!("{program}: no such program on PATH")))?;

    home::ensure_private(&home::dir()?.join("hosts"))?;
    home::ensure_private(&dir)?;
    // Held until this process ends.
    let _lock = lock(&dir, name)?;
    let socket = home::socket(&dir);
    let _ = std::fs::remove_file(&socket);
    let listener = Listener::bind(&socket).map_err(|e| {
        let len = socket.as_os_str().len();
        match e.kind() {
            io::ErrorKind::InvalidInput => io::Error::other(format!(
                "{} has {len} bytes, and a socket's path can have about 100: use a shorter name, or a shorter TARAE_HOME",
                socket.display()
            )),
            _ => e,
        }
    })?;

    let link = Arc::new(Link {
        name: name.to_owned(),
        dir,
        now: Mutex::new(Now {
            line: None,
            turn: 0,
            stage: Stage::Starting,
            error: String::new(),
            errors_over: false,
            is_asked: false,
            is_over: false,
        }),
        changed: Condvar::new(),
        said: Mutex::default(),
    });
    let accepts = Arc::clone(&link);
    sys::aside("accept", Box::new(move || accepts.accept(&listener)))?;
    if while_stdin {
        let listens = Arc::clone(&link);
        sys::aside("stdin", Box::new(move || listens.listen()))?;
    }
    link.keep(&program, arguments);
    let _ = std::fs::remove_file(&socket);
    Ok(())
}

fn lock(dir: &Path, name: &str) -> io::Result<File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { c::flock(file.as_raw_fd(), c::LOCK_EX | c::LOCK_NB) } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("{name} is already linked by another process"),
        ));
    }
    Ok(file)
}

impl Link {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut Now)) {
        change(&mut self.now());
        self.changed.notify_all();
    }

    /// Waits until something changes, or for so long.
    fn wait<'a>(&self, now: MutexGuard<'a, Now>, patience: Duration) -> MutexGuard<'a, Now> {
        self.changed
            .wait_timeout(now, patience)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    fn accept(&self, listener: &Listener) {
        loop {
            let Ok(stream) = listener.accept() else {
                // Such as when there are too many open files.
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            // Without a line it is closed right here: a caller had better hear it than wait.
            let line = self.now().line.clone();
            if let Some(line) = line
                && daemon::same_user(&stream)
            {
                line.open(stream);
            }
        }
    }

    fn listen(&self) {
        let mut bytes = [0u8; 256];
        loop {
            match io::stdin().read(&mut bytes) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(n) if n > 0 => {
                    if bytes[..n].contains(&b'\n') {
                        self.change(|now| now.is_asked = true);
                    }
                }
                _ => return self.change(|now| now.is_over = true),
            }
        }
    }

    /// Has a command running all the time, with a pause after each that ended.
    fn keep(self: &Arc<Link>, program: &Path, arguments: &[String]) {
        let mut version = None;
        let mut pause = RETRY;
        self.say("connecting", None, None);
        loop {
            let ended = self.once(program, arguments, &mut version);
            if self.now().is_over {
                return self.say("down", Some("the link was ended"), version.as_deref());
            }
            let state = if ended.is_refused { "refused" } else { "down" };
            self.say(state, Some(&ended.why), version.as_deref());
            if ended.was_up >= WAS_UP {
                pause = RETRY;
            }
            let until = Instant::now()
                + if ended.is_refused {
                    RETRY_REFUSED
                } else {
                    pause
                };
            pause = (pause * 2).min(RETRY_MOST);

            let mut now = self.now();
            loop {
                if now.is_over {
                    drop(now);
                    return self.say("down", Some("the link was ended"), version.as_deref());
                }
                if std::mem::take(&mut now.is_asked) {
                    drop(now);
                    pause = RETRY;
                    self.say("connecting", None, version.as_deref());
                    break;
                }
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                let (nap, clock) = (left.min(ASK), SystemTime::now());
                now = self.wait(now, nap);
                // Whatever was wrong may have been the network that this machine had before.
                now.is_asked |= has_slept(clock, nap);
            }
        }
    }

    /// Runs the command once, for as long as the line is good.
    fn once(
        self: &Arc<Link>,
        program: &Path,
        arguments: &[String],
        version: &mut Option<String>,
    ) -> Ended {
        let turn = {
            let mut now = self.now();
            now.turn = now.turn.wrapping_add(1);
            now.stage = Stage::Starting;
            now.error.clear();
            now.errors_over = false;
            now.turn
        };
        let (child, [input, output, errors]) = match start::piped(program, arguments) {
            Ok(started) => started,
            Err(e) => {
                return Ended {
                    is_refused: false,
                    was_up: Duration::ZERO,
                    why: format!("the command can't be started: {e}"),
                };
            }
        };
        let line = Line::new(false);
        let (reads, hears) = (Arc::clone(self), Arc::clone(&line));
        let (notes, writes) = (Arc::clone(self), Arc::clone(&line));
        let started = sys::aside("errors", Box::new(move || notes.note(turn, errors)))
            .and_then(|()| sys::aside("line", Box::new(move || reads.hear(turn, &hears, output))));

        let mut up_since = None;
        let mut stage = match started {
            Ok(()) => self.starting(),
            Err(e) => Stage::Dead(e.to_string()),
        };
        if let Stage::Up(theirs) = &stage {
            *version = Some(theirs.clone());
            up_since = Some(Instant::now());
            let started = sys::aside("line-to", Box::new(move || writes.write_to(input)));
            stage = match started {
                Ok(()) => {
                    self.now().line = Some(Arc::clone(&line));
                    self.say("up", None, version.as_deref());
                    self.watch(&line)
                }
                Err(e) => Stage::Dead(e.to_string()),
            };
        }
        self.now().line = None;
        line.end();

        // One that has closed its output is about to say how it ended.
        let is_ended = matches!(stage, Stage::Ended(_));
        let patience = if is_ended { 500 } else { 0 };
        let code = child.end(Duration::from_millis(patience));
        let mut is_refused = false;
        let why = match stage {
            Stage::Starting => format!("no answer within {} s", GREETING.as_secs()),
            Stage::Refused(why) => {
                is_refused = true;
                why
            }
            Stage::Up(why) | Stage::Dead(why) | Stage::Ended(Some(why)) => why,
            Stage::Ended(None) => {
                let said = self.last_error();
                is_refused = up_since.is_none() && is_refusal(code, &said);
                match code {
                    _ if !said.is_empty() => said,
                    Some(code) if up_since.is_none() => {
                        format!("the command exited with {code} before tarae answered there")
                    }
                    _ => "the line was closed".into(),
                }
            }
        };
        Ended {
            is_refused,
            was_up: up_since.map_or(Duration::ZERO, |it| it.elapsed()),
            why,
        }
    }

    /// Waits for the greeting. `Starting` if there was none in time.
    fn starting(&self) -> Stage {
        let until = Instant::now() + GREETING;
        let mut now = self.now();
        loop {
            if now.is_over {
                return Stage::Dead("the link was ended".into());
            }
            // It is being tried right now.
            now.is_asked = false;
            let left = until.saturating_duration_since(Instant::now());
            if !matches!(now.stage, Stage::Starting) || left.is_zero() {
                return now.stage.clone();
            }
            now = self.wait(now, left);
        }
    }

    /// Asks the other side again and again whether it is there, and says how the line ended.
    fn watch(&self, line: &Line) -> Stage {
        let mut in_vain = 0;
        let mut pause = ASK;
        // Whether it is there was just said.
        line.was_heard();
        loop {
            line.ping();
            let (until, clock) = (Instant::now() + pause, SystemTime::now());
            let mut now = self.now();
            let was_asked = loop {
                if now.is_over {
                    return Stage::Dead("the link was ended".into());
                }
                if !matches!(now.stage, Stage::Up(_)) {
                    return now.stage.clone();
                }
                if std::mem::take(&mut now.is_asked) {
                    break true;
                }
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break false;
                }
                now = self.wait(now, left);
            };
            drop(now);
            if was_asked || has_slept(clock, pause) {
                // From here on it has to answer again.
                line.was_heard();
                (in_vain, pause) = (0, ASK_SOON);
            } else if line.was_heard() {
                (in_vain, pause) = (0, ASK);
            } else {
                in_vain += 1;
                if in_vain >= IN_VAIN {
                    let waited = pause.as_secs() * u64::from(IN_VAIN);
                    return Stage::Dead(format!("no answer for {waited} s"));
                }
            }
        }
    }

    /// Reads what the command prints: the greeting, and then frames.
    fn hear(&self, turn: u32, line: &Line, mut output: File) {
        let mut bytes = Vec::new();
        let mut room = [0u8; 4096];
        let (theirs, end) = loop {
            let refused = match bridge::greeting(&bytes) {
                Greeting::Is {
                    protocol,
                    version,
                    end,
                } => {
                    if protocol == PROTOCOL {
                        break (version, end);
                    }
                    format!(
                        "tarae {version} there speaks protocol {protocol} on the line, and this one {PROTOCOL}"
                    )
                }
                Greeting::None => "the command isn't a tarae bridge: it prints other things".into(),
                Greeting::Changed => {
                    "line ends are changed on the way: the command must not have a terminal (ssh -T)"
                        .into()
                }
                Greeting::NotYet => match output.read(&mut room) {
                    Ok(n) if n > 0 => {
                        bytes.extend_from_slice(&room[..n]);
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    _ => {
                        return self.reach(turn, Stage::Ended(None));
                    }
                },
            };
            return self.reach(turn, Stage::Refused(refused));
        };
        self.reach(turn, Stage::Up(theirs));
        bytes.drain(..end);
        // The far side opens none.
        let why = line.read_from(output, bytes, &|_| {});
        self.reach(turn, Stage::Ended(why));
    }

    fn reach(&self, turn: u32, stage: Stage) {
        self.change(|now| {
            if now.turn == turn {
                if matches!(stage, Stage::Up(_)) {
                    // What was said until here, such as a warning of `ssh`, isn't why the line ends later.
                    now.error.clear();
                }
                now.stage = stage;
            }
        });
    }

    /// Reads what the command says is wrong, and keeps the last line.
    fn note(&self, turn: u32, mut errors: File) {
        let mut room = [0u8; 4096];
        let mut line = Vec::new();
        loop {
            let count = match errors.read(&mut room) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => 0,
            };
            let is_over = count == 0;
            let mut last = None;
            for &byte in &room[..count] {
                if byte == b'\n' {
                    last = plain(&line).or(last);
                    line.clear();
                } else if line.len() < WHY_MOST * 4 {
                    line.extend_from_slice(&[byte]);
                }
            }
            if is_over {
                last = plain(&line);
            }
            self.change(|now| {
                if now.turn == turn {
                    if let Some(last) = last {
                        now.error = last;
                    }
                    now.errors_over = is_over;
                }
            });
            if is_over {
                return;
            }
        }
    }

    /// The command's last line of errors, once there can be no other. Something that it left running may still have the pipe.
    fn last_error(&self) -> String {
        let until = Instant::now() + Duration::from_millis(300);
        let mut now = self.now();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if now.errors_over || left.is_zero() {
                return now.error.clone();
            }
            now = self.wait(now, left);
        }
    }

    /// Writes the state down in one step, and says it to whoever watches.
    fn say(&self, state: &str, why: Option<&str>, version: Option<&str>) {
        let since = {
            let mut said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
            if said.0 != state {
                let now = SystemTime::now().duration_since(UNIX_EPOCH);
                *said = (state.to_owned(), now.map_or(0, |it| it.as_secs()));
            }
            said.1
        };
        let text = json!({"state": state, "why": why, "version": version, "since": since, "pid": std::process::id()});
        let new = self.dir.join("state.new");
        let _ = std::fs::remove_file(&new);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)
            .and_then(|mut file| file.write_all(format!("{text}\n").as_bytes()))
            .and_then(|()| std::fs::rename(new, self.dir.join("state")));
        let mut line = format!("{}: {state}", self.name);
        for more in [why, version.filter(|_| state == "up")]
            .into_iter()
            .flatten()
        {
            line.push_str(", ");
            line.push_str(more);
        }
        if let Err(e) = written {
            line.push_str(&format!(" (its state can't be written: {e})"));
        }
        // There may be nobody to read it.
        let _ = writeln!(io::stderr(), "{line}");
    }
}

fn has_slept(since: SystemTime, waited: Duration) -> bool {
    SystemTime::now()
        .duration_since(since)
        .is_ok_and(|it| it > waited + SLEPT)
}

/// Whether trying again is no use: the machine answered, and it has no tarae, or `ssh` was turned away. `ssh` exits with 255
/// for all that is wrong with itself or the network, and else with the code of what it ran.
fn is_refusal(code: Option<i32>, said: &str) -> bool {
    match code {
        Some(255) => ["Permission denied", "Host key verification failed"]
            .iter()
            .any(|it| said.contains(it)),
        Some(_) => true,
        None => false,
    }
}

/// A line without what a terminal would obey, and not too long. `None` if nothing is left.
fn plain(line: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(line);
    let text: String = text
        .chars()
        .filter(|it| !it.is_control())
        .take(WHY_MOST)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_only_ever_a_file_in_its_place() {
        for good in ["devbox", "my-pc.lan", "A_1"] {
            assert!(is_name(good), "{good}");
        }
        let long = "x".repeat(NAME_MOST + 1);
        for bad in [
            "", ".", "..", "../x", "a/b", "a\\b", "c:", "-o", "a b", "a\n", "집", &long,
        ] {
            assert!(!is_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn what_needs_somebody_to_look_is_told_from_what_passes() {
        assert!(is_refusal(Some(127), "sh: tarae: not found"));
        assert!(is_refusal(
            Some(255),
            "me@devbox: Permission denied (publickey)."
        ));
        assert!(!is_refusal(
            Some(255),
            "ssh: connect to host devbox port 22: Connection refused"
        ));
        assert!(!is_refusal(None, ""));
    }

    #[test]
    fn a_reason_is_a_short_line_that_no_terminal_obeys() {
        assert_eq!(plain(b"\x1b[2Jgone\x07 \r").unwrap(), "[2Jgone");
        assert_eq!(plain(b" \r"), None);
        assert_eq!(
            plain("가".repeat(900).as_bytes()).unwrap().chars().count(),
            WHY_MOST
        );
    }
}
