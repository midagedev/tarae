//! The line between two machines. `Line` has the threads that carry connections over it, on both sides, and `run` is the
//! far side: `tarae bridge`, which an `ssh` starts. The near side is `hosts.rs`.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::client;
use crate::daemon::VERSION;
use crate::mux::{Arrived, Mux, PIECE, Parsed, parse};
use crate::sys;
use crate::sys::start;
use tarae_vt::lists::Grow;

/// Both sides have to have the same. What one side can skip needs no new one.
pub const PROTOCOL: u32 = 1;

const GREETING: &[u8] = b"TARAE-BRIDGE ";
/// How long the line of the greeting may be, and how much may come before it: a shell's start-up files may print something.
const GREETING_MOST: usize = 100;
const BEFORE_GREETING: usize = 64 << 10;

/// How often the far side looks whether the near one has said something, and how often in vain before it ends. The near side
/// asks every two seconds. A network that is gone doesn't end the `ssh` server's side for hours, and an attached client that
/// is no more would keep its session at its size.
const LOOK: Duration = Duration::from_secs(5);
const IN_VAIN: u32 = 6;

pub enum Greeting {
    /// The other side's protocol and version, and where in the bytes its frames begin.
    Is {
        protocol: u32,
        version: String,
        end: usize,
    },
    NotYet,
    /// There is none in as much as may come before it.
    None,
    /// It came changed, so frames would too.
    Changed,
}

/// Looks for the greeting in all that has come so far.
pub fn greeting(bytes: &[u8]) -> Greeting {
    let mut from = 0;
    while let Some(at) = bytes[from..]
        .windows(GREETING.len())
        .position(|it| it == GREETING)
    {
        from += at + GREETING.len();
        let rest = &bytes[from..];
        let Some(end) = rest.iter().take(GREETING_MOST).position(|it| *it == b'\n') else {
            if rest.len() < GREETING_MOST {
                return Greeting::NotYet;
            }
            continue;
        };
        let Ok(line) = std::str::from_utf8(&rest[..end]) else {
            continue;
        };
        if line.ends_with('\r') {
            return Greeting::Changed;
        }
        if let Some((protocol, version)) = line.split_once(' ')
            && let Ok(protocol) = protocol.parse()
            && version.bytes().all(|it| it.is_ascii_graphic())
        {
            return Greeting::Is {
                protocol,
                version: version.to_owned(),
                end: from + end + 1,
            };
        }
    }
    if bytes.len() > BEFORE_GREETING {
        Greeting::None
    } else {
        Greeting::NotYet
    }
}

pub struct Line {
    mux: Mutex<Mux>,
    began: Instant,
    /// Rung when there may be frames to write.
    due: Condvar,
    /// Something came since this was last asked.
    heard: AtomicBool,
}

impl Line {
    pub fn new(is_far: bool) -> Arc<Line> {
        Arc::new(Line {
            mux: Mutex::new(Mux::new(is_far)),
            began: Instant::now(),
            due: Condvar::new(),
            heard: AtomicBool::new(false),
        })
    }

    fn mux(&self) -> MutexGuard<'_, Mux> {
        self.mux.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Rings for the thread that writes, if there is something for it.
    fn ring(&self, mux: MutexGuard<'_, Mux>) {
        let is_due = mux.is_over() || mux.has_frames();
        drop(mux);
        if is_due {
            self.due.notify_one();
        }
    }

    /// Closes all connections, and has the threads end.
    pub fn end(&self) {
        let mut mux = self.mux();
        mux.end();
        self.ring(mux);
    }

    pub fn ping(&self) {
        let mut mux = self.mux();
        mux.ping();
        self.ring(mux);
    }

    /// Whether something has come since the last call.
    pub fn was_heard(&self) -> bool {
        self.heard.swap(false, Ordering::AcqRel)
    }

    /// Writes frames until the line ends. Nobody else waits when the line is slow.
    pub fn write_to(&self, mut to: File) {
        let mut frames = Vec::new();
        let mut mux = self.mux();
        while !mux.is_over() {
            frames.clear();
            mux.at(self.began.elapsed().as_micros() as u64);
            mux.write(&mut frames);
            // What may leave now leaves together: `ssh` packs it better, and nothing could have overtaken it.
            while frames.len() < PIECE && mux.has_frames() {
                mux.write(&mut frames);
            }
            if frames.is_empty() {
                mux = self.due.wait(mux).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            drop(mux);
            if to.write_all(&frames).is_err() {
                return self.end();
            }
            mux = self.mux();
        }
    }

    /// Hears frames until the line ends, and says what was wrong if it wasn't just closed. `bytes` have come already. `opened` gets each new connection, and
    /// must not wait.
    pub fn read_from(
        &self,
        mut from: File,
        mut bytes: Vec<u8>,
        opened: &dyn Fn(u32),
    ) -> Option<String> {
        let mut room = vec![0u8; 64 << 10];
        let why = 'line: loop {
            let mut at = 0;
            let mut new = Vec::new();
            let mut mux = self.mux();
            mux.at(self.began.elapsed().as_micros() as u64);
            loop {
                match parse(&bytes[at..]) {
                    Parsed::Frame {
                        kind,
                        connection,
                        payload,
                        used,
                    } => {
                        match mux.hear(kind, connection, payload) {
                            Ok(None) => {}
                            Ok(Some(number)) => new.put(number),
                            Err(why) => {
                                break 'line Some(format!("the other side is wrong: {why}"));
                            }
                        }
                        at += used;
                    }
                    Parsed::NeedMore => break,
                    Parsed::TooLarge => {
                        break 'line Some("the other side is wrong: a frame is too large".into());
                    }
                }
            }
            if mux.is_over() {
                break None;
            }
            self.ring(mux);
            bytes.drain(..at);
            for number in new {
                opened(number);
            }
            match from.read(&mut room) {
                Ok(0) => break None,
                Ok(n) => {
                    self.heard.store(true, Ordering::Release);
                    bytes.extend_from_slice(&room[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => break Some(e.to_string()),
            }
        };
        self.end();
        why
    }

    /// Opens a connection to the other side for `stream`. It is closed at once if that can't be.
    pub fn open(self: &Arc<Line>, stream: UnixStream) {
        let mut mux = self.mux();
        let Some(number) = mux.open() else {
            return;
        };
        self.ring(mux);
        self.carry(number, stream);
    }

    /// Joins `stream` to a connection, with a thread for each way.
    fn carry(self: &Arc<Line>, number: u32, stream: UnixStream) {
        if self.start(number, stream).is_err() {
            self.close(number);
        }
    }

    fn start(self: &Arc<Line>, number: u32, stream: UnixStream) -> io::Result<()> {
        let (reads, writes) = (stream.try_clone()?, stream.try_clone()?);
        let Some(bell) = self.mux().joins(number, stream) else {
            // It has ended meanwhile.
            return reads.shutdown(Shutdown::Both);
        };
        let (line, bell_too) = (Arc::clone(self), Arc::clone(&bell));
        sys::aside(
            "line-in",
            Box::new(move || line.send(number, reads, &bell_too)),
        )?;
        let line = Arc::clone(self);
        sys::aside(
            "line-out",
            Box::new(move || line.deliver(number, writes, &bell)),
        )
    }

    fn close(&self, number: u32) {
        let mut mux = self.mux();
        mux.close(number);
        self.ring(mux);
    }

    /// From the socket to the line.
    fn send(&self, number: u32, mut stream: UnixStream, bell: &Condvar) {
        let mut room = vec![0u8; PIECE];
        loop {
            let mut mux = self.mux();
            loop {
                match mux.wants_more(number) {
                    None => return,
                    Some(true) => break,
                    Some(false) => mux = bell.wait(mux).unwrap_or_else(PoisonError::into_inner),
                }
            }
            drop(mux);
            let count = match stream.read(&mut room) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return self.close(number),
                Ok(n) => n,
            };
            let mut mux = self.mux();
            if count == 0 {
                // One that has closed its end takes nothing more either, and one that has only said its last does. A write of
                // nothing tells them apart. It matters on macOS, where half an end now and then wakes nobody at the other
                // socket (27.3, one in some hundred under load), and a session would keep a client that is gone.
                mux.send_end(number, stream.write(&[]).is_err());
                return self.ring(mux);
            }
            mux.send(number, &room[..count]);
            self.ring(mux);
        }
    }

    /// From the line to the socket.
    fn deliver(&self, number: u32, mut stream: UnixStream, bell: &Condvar) {
        let mut mux = self.mux();
        loop {
            match mux.take(number) {
                Arrived::Gone => return,
                Arrived::Nothing => {
                    mux = bell.wait(mux).unwrap_or_else(PoisonError::into_inner);
                }
                Arrived::Bytes(bytes) => {
                    drop(mux);
                    if stream.write_all(&bytes).is_err() {
                        return self.close(number);
                    }
                    mux = self.mux();
                    mux.delivered(number, bytes.len());
                    self.ring(mux);
                    mux = self.mux();
                }
                Arrived::End => {
                    let _ = stream.shutdown(Shutdown::Write);
                    return mux.end_delivered(number);
                }
            }
        }
    }
}

/// `tarae bridge`: joins each connection that comes over stdin and stdout to this home's daemon, until stdin ends.
pub fn run() -> io::Result<()> {
    let (from, mut to) = start::take_streams()?;
    to.write_all(GREETING)?;
    to.write_all(format!("{PROTOCOL} {VERSION}\n").as_bytes())?;

    let line = Line::new(true);
    let writer = Arc::clone(&line);
    sys::aside("line", Box::new(move || writer.write_to(to)))?;
    let watched = Arc::clone(&line);
    sys::aside(
        "watch",
        Box::new(move || {
            let mut in_vain = 0;
            while in_vain < IN_VAIN {
                std::thread::sleep(LOOK);
                in_vain = if watched.was_heard() { 0 } else { in_vain + 1 };
            }
            // Also if a thread is stuck in a write that nobody reads.
            std::process::exit(1);
        }),
    )?;

    let joined = Arc::clone(&line);
    line.read_from(from, Vec::new(), &move |number| {
        let line = Arc::clone(&joined);
        // On a thread of its own, as a daemon may have to be started first.
        let started = sys::aside(
            "open",
            Box::new(move || match client::reach() {
                Ok(stream) => line.carry(number, stream),
                Err(why) => {
                    // `ssh` brings it to the near side.
                    let _ = writeln!(io::stderr(), "tarae bridge: cannot reach the daemon: {why}");
                    line.close(number);
                }
            }),
        );
        if started.is_err() {
            joined.close(number);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(bytes: &[u8]) -> Option<(u32, String, usize)> {
        match greeting(bytes) {
            Greeting::Is {
                protocol,
                version,
                end,
            } => Some((protocol, version, end)),
            _ => None,
        }
    }

    #[test]
    fn the_greeting_is_found_after_whatever_a_shell_prints_and_in_any_pieces() {
        for before in [
            "",
            "Welcome!\r\n\r\nLast login: today\n",
            "no line end",
            "TARAE-BRIDGE is what comes\n",
            "TARAE-BRIDGE TARAE-BRIDGE ",
            "\u{1b}[1mTARAE-BRIDGE",
        ] {
            let mut all = before.as_bytes().to_vec();
            all.extend_from_slice(b"TARAE-BRIDGE 7 1.2.3+abc\n");
            let whole = all.len();
            all.extend_from_slice(b"\x07\x00TARAE-BRIDGE 8 x\n");
            for end in 0..whole {
                assert!(matches!(greeting(&all[..end]), Greeting::NotYet));
            }
            for end in whole..=all.len() {
                let it = found(&all[..end]);
                assert_eq!(it, Some((7, "1.2.3+abc".to_owned(), whole)), "{before:?}");
            }
        }
    }

    #[test]
    fn what_is_no_greeting_is_said_so() {
        assert!(matches!(
            greeting(b"TARAE-BRIDGE 1 0.1.2\r\n"),
            Greeting::Changed
        ));
        assert!(matches!(
            greeting(&vec![b'x'; BEFORE_GREETING + 1]),
            Greeting::None
        ));
        for wrong in ["x 1\n", "1\n", "1 a b\n", "4294967296 1\n", "1 \u{1b}[2J\n"] {
            let line = format!("TARAE-BRIDGE {wrong}");
            assert!(
                matches!(greeting(line.as_bytes()), Greeting::NotYet),
                "{wrong:?}"
            );
        }
    }
}
