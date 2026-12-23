//! The caller's side of the daemon socket.

use std::io::{self, BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crate::home;
use crate::json::{self, Value, json};
use crate::sys::start;

pub struct Client {
    stream: BufReader<UnixStream>,
    next: u64,
    /// Whether it may start a daemon in place of one that dies.
    starts: bool,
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
        let home = home::dir()?;
        let path = home::socket(&home);
        let stream = match UnixStream::connect(&path) {
            Ok(stream) => stream,
            Err(_) => {
                start_daemon()?;
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    match UnixStream::connect(&path) {
                        Ok(stream) => break stream,
                        Err(e) if Instant::now() >= deadline => return Err(e),
                        Err(_) => std::thread::sleep(Duration::from_millis(2)),
                    }
                }
            }
        };
        Ok(Client {
            stream: BufReader::new(stream),
            next: 1,
            starts: true,
        })
    }

    /// Connects only if a daemon is already running, and never starts one later either.
    pub fn connect_existing() -> io::Result<Client> {
        let stream = UnixStream::connect(home::socket(&home::dir()?))?;
        Ok(Client {
            stream: BufReader::new(stream),
            next: 1,
            starts: false,
        })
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
        loop {
            match self.ask(method, &params) {
                Err(_) if tries > 0 => {
                    tries -= 1;
                    std::thread::sleep(Duration::from_millis(20));
                    *self = if self.starts {
                        Client::connect()?
                    } else {
                        Client::connect_existing()?
                    };
                }
                answer => return answer,
            }
        }
    }

    fn ask(&mut self, method: &str, params: &Value) -> io::Result<Result<Value, Refused>> {
        let id = self.next;
        self.next += 1;
        let request = json!({"id": id, "method": method, "params": params});
        json::write_line(self.stream.get_mut(), &request)?;
        let mut line = String::new();
        if self.stream.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the daemon closed the connection",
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

/// Starts the daemon as a process of its own: no terminal, no parent to hang up on it, nothing inherited that
/// would keep a caller's pipe open.
fn start_daemon() -> io::Result<()> {
    // Not waited for on purpose: a second starter loses the lock and exits; the winner runs on.
    start::detached(&std::env::current_exe()?, "daemon")
}
