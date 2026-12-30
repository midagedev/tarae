//! The caller's side of the daemon socket.

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read};
use std::net::Shutdown;
#[cfg(not(feature = "windows"))]
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::home;
use crate::json::{self, Value, json};
use crate::sys::start;
#[cfg(not(feature = "windows"))]
use crate::sys::{c, proc};

/// The longest answer that is taken. One that never ends, as from another machine that isn't what it says, would otherwise be
/// gathered until there is no memory left.
const LONGEST: u64 = 64 << 20;

pub struct Client {
    stream: BufReader<UnixStream>,
    next: u64,
    whose: Whose,
}

/// Whom it goes back to when the connection ends.
enum Whose {
    /// The daemon of this home, or the next one, which it may start.
    Own,
    /// The same, if somebody else starts it.
    Running,
    /// Whoever listens there.
    At(PathBuf),
}

/// What the daemon refused, with the code a program can match on.
#[derive(Debug)]
pub struct Refused {
    pub code: String,
    pub message: String,
}

impl Client {
    /// Connects to the daemon of this home, starting one if none answers.
    pub fn connect() -> io::Result<Client> {
        Ok(Client::on(reach()?, Whose::Own))
    }

    /// Connects only if a daemon is already running, and never starts one later either.
    pub fn connect_existing() -> io::Result<Client> {
        let stream = UnixStream::connect(home::socket(&home::dir()?))?;
        Ok(Client::on(stream, Whose::Running))
    }

    /// Connects to the socket at `path` and to no other, also when it has to connect again. It never starts a daemon. For
    /// another machine's sessions, `hosts::socket` has the path.
    pub fn connect_to(path: &Path) -> io::Result<Client> {
        let stream = UnixStream::connect(path)?;
        Ok(Client::on(stream, Whose::At(path.to_path_buf())))
    }

    fn on(stream: UnixStream, whose: Whose) -> Client {
        Client {
            stream: BufReader::new(stream),
            next: 1,
            whose,
        }
    }

    /// Gives up the connection, with whatever the daemon has already sent on it.
    pub fn into_stream(self) -> BufReader<UnixStream> {
        self.stream
    }

    /// The next line of a call that answers with more than one.
    pub fn next_line(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        Ok((self.stream.read_line(&mut line)? > 0).then_some(line))
    }

    /// Asks the daemon. One that dies before it answers is replaced and asked again, but only where asking twice
    /// is the same as asking once: a prompt may already have been typed. The others are preceded by a question that
    /// can be repeated, so what they reach is a daemon that answers and not the socket of one just killed.
    pub fn call(&mut self, method: &str, params: Value) -> io::Result<Result<Value, Refused>> {
        let again = matches!(
            method,
            "list" | "get" | "read" | "wait" | "report" | "colors" | "events" | "attach"
        );
        if !again && !method.starts_with("daemon.") {
            let _ = self.call("get", json!({}))?;
        }
        let mut tries = if again { 5 } else { 0 };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.ask(method, &params) {
                // It makes way for the next daemon and has begun nothing.
                Ok(Err(refused)) if refused.code == "stopping" && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                    self.connect_again()?;
                }
                // The next answer would be as long.
                Err(e) if tries > 0 && e.kind() != io::ErrorKind::InvalidData => {
                    tries -= 1;
                    std::thread::sleep(Duration::from_millis(20));
                    self.connect_again()?;
                }
                answer => return answer,
            }
        }
    }

    fn connect_again(&mut self) -> io::Result<()> {
        *self = match &self.whose {
            Whose::Own => Client::connect()?,
            Whose::Running => Client::connect_existing()?,
            Whose::At(path) => Client::connect_to(path)?,
        };
        Ok(())
    }

    fn ask(&mut self, method: &str, params: &Value) -> io::Result<Result<Value, Refused>> {
        let id = self.next;
        self.next += 1;
        let request = json!({"id": id, "method": method, "params": params});
        json::write_line(self.stream.get_mut(), &request)?;
        let mut line = String::new();
        if (&mut self.stream).take(LONGEST).read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the daemon closed the connection",
            ));
        }
        if !line.ends_with('\n') && line.len() as u64 >= LONGEST {
            // What follows would be taken for the next answer.
            let _ = self.stream.get_ref().shutdown(Shutdown::Both);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the daemon's answer is too long",
            ));
        }
        let mut response: Value = json::parse(&line).map_err(io::Error::other)?;
        Ok(match response.get_mut("error") {
            Some(error) => Err(Refused {
                code: error["code"].as_str().unwrap_or("error").to_owned(),
                message: error["message"].as_str().unwrap_or("").to_owned(),
            }),
            None => Ok(response["result"].take()),
        })
    }
}

/// A connection to the daemon of this home, which is started if none answers.
pub fn reach() -> io::Result<UnixStream> {
    let path = home::socket(&home::dir()?);
    if let Ok(stream) = UnixStream::connect(&path) {
        return Ok(stream);
    }
    start_daemon()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match UnixStream::connect(&path) {
            Ok(stream) => return Ok(stream),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
}

/// Starts the daemon as a process of its own: no terminal, no parent to hang up on it, nothing inherited that
/// would keep a caller's pipe open.
fn start_daemon() -> io::Result<()> {
    if is_started_as_daemon(std::env::args_os().skip(1)) {
        return Err(io::Error::other(
            "this program was started as the daemon, and has none in it",
        ));
    }
    let named = PROGRAM
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let program = match named {
        Some(it) => it,
        None => crate::sys::program()?,
    };
    // Not waited for on purpose: a second starter loses the lock and exits; the winner runs on.
    start::detached(&program, "daemon")
}

/// Whether this very process is what `start_daemon` has started. A program that asks for the daemon and doesn't look at its arguments
/// would start itself again, and that one too, until the system has room for no other process.
fn is_started_as_daemon(mut arguments: impl Iterator<Item = OsString>) -> bool {
    arguments.next().is_some_and(|it| it == "daemon") && arguments.next().is_none()
}

static PROGRAM: Mutex<Option<PathBuf>> = Mutex::new(None);

/// For a program that has the daemon in it: from here on the daemon is started from this file, which is a copy of the program, and so
/// are the keepers. Windows starts no newer version of a package from its Store while a process of the older one runs, and sessions run
/// for days. Or it is the last program whose daemon worked, when this one's doesn't.
pub fn daemon_from(program: PathBuf) {
    *PROGRAM.lock().unwrap_or_else(PoisonError::into_inner) = Some(program);
}

/// What came of asking a daemon about itself.
pub enum Said {
    Info(Value),
    /// It took the call and said nothing in all that time.
    Silent(Silent),
}

/// The connection to a daemon that answers nobody. It is the only thing that such a daemon can be ended with: whoever is at its other
/// end is who was asked. A number out of a file may be anybody's by now.
pub struct Silent(UnixStream);

impl Client {
    /// Asks what `daemon.info` tells, and waits so long for it.
    pub fn info(mut self, patience: Duration) -> io::Result<Said> {
        // None at all would be for ever.
        let patience = patience.max(Duration::from_millis(1));
        self.stream.get_ref().set_read_timeout(Some(patience))?;
        match self.ask("daemon.info", &json!({})) {
            Ok(Ok(info)) => Ok(Said::Info(info)),
            Ok(Err(refused)) => Err(io::Error::other(refused.message)),
            Err(e) if is_timeout(&e) => Ok(Said::Silent(Silent(self.stream.into_inner()))),
            Err(e) => Err(e),
        }
    }
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

#[cfg(not(feature = "windows"))]
impl Silent {
    /// Ends it, for another to take its place. The sessions go on. Says whether it is gone. An error if the system doesn't tell who it
    /// is: then nobody was touched.
    pub fn end(mut self) -> io::Result<bool> {
        let unknown = |why: &str| io::Error::other(format!("the daemon isn't ended: {why}"));
        if self.is_gone()? {
            return Ok(true);
        }
        let pid = proc::peer(&self.0).ok_or_else(|| unknown("the system doesn't say who it is"))?;
        if pid <= 1 || pid == std::process::id() as i32 {
            return Err(unknown("it isn't a process of its own"));
        }
        let born = proc::stamp(pid).ok_or_else(|| unknown("it isn't a process of this user"))?;
        // Linux knows the number also of one that is gone. As the connection is there still, the process that was just looked at is it.
        if self.is_gone()? {
            return Ok(true);
        }
        if proc::stamp(pid) != Some(born) {
            return Ok(true);
        }
        // SAFETY: kill has no preconditions.
        if unsafe { c::kill(pid, c::SIGKILL) } != 0 {
            return Err(c::last_error());
        }
        // Its end of the connection is closed when it is gone, and by nobody else.
        self.0.set_read_timeout(Some(Duration::from_secs(2)))?;
        Ok(!matches!(self.0.read(&mut [0]), Err(e) if is_timeout(&e)))
    }

    /// Whether the other end is closed. An error if it says something after all.
    fn is_gone(&mut self) -> io::Result<bool> {
        self.0.set_nonblocking(true)?;
        let read = self.0.read(&mut [0]);
        self.0.set_nonblocking(false)?;
        match read {
            Err(e) if is_timeout(&e) => Ok(false),
            Ok(1..) => Err(io::Error::other(
                "the daemon isn't ended: it answers after all",
            )),
            _ => Ok(true),
        }
    }
}

/// Whether some process is the daemon of `home`, or was and hasn't quite gone, also if nobody can connect to it. Nothing says which one.
#[cfg(not(feature = "windows"))]
pub fn has_holder(home: &Path) -> io::Result<bool> {
    let lock = match std::fs::File::open(home.join("daemon.lock")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        it => it?,
    };
    // SAFETY: flock on a descriptor that this function owns. It lets go of it when it returns.
    Ok(unsafe { c::flock(lock.as_raw_fd(), c::LOCK_EX | c::LOCK_NB) } != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    #[test]
    fn who_was_started_as_the_daemon_starts_none() {
        let is = |all: &[&str]| is_started_as_daemon(all.iter().map(OsString::from));
        assert!(is(&["daemon"]));
        assert!(!is(&[]) && !is(&["run"]) && !is(&["daemon", "stop"]) && !is(&["read", "daemon"]));
    }

    #[test]
    fn an_answer_that_never_ends_is_given_up() {
        let path = std::env::temp_dir().join(format!("tarae-long-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let endless = std::thread::spawn(move || {
            let (mut to, _) = listener.accept().unwrap();
            let much = vec![b' '; 1 << 20];
            let mut sent = 0;
            while to.write_all(&much).is_ok() {
                sent += 1;
            }
            sent
        });
        let mut client = Client::connect_to(&path).unwrap();
        let why = client.call("list", json!({})).unwrap_err();
        assert_eq!(why.kind(), io::ErrorKind::InvalidData);
        drop(client);
        assert!(endless.join().unwrap() <= 1 + (LONGEST >> 20));
        let _ = std::fs::remove_file(&path);
    }
}
