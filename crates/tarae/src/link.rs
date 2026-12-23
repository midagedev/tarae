//! The daemon's way to one keeper: what is typed, resized and signalled goes through here, and nothing here waits.
//!
//! A program that doesn't read its input fills the terminal, then the keeper, then the socket. Whoever then waited for
//! the socket would keep everybody else from the session, and from the one thing that helps: ending it. So the socket
//! doesn't block, what it won't take is kept here in whole frames, and there is a limit, past which input is refused
//! before any of it is taken.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::sys::{c, proc};
use crate::wire::{self, Parsed, to_daemon, to_keeper};

/// Input that the program hasn't read, past which more is refused.
pub const INPUT_MAX: usize = wire::INPUT_ROOM;
/// The last of it is for keys and for answers to the program's questions, so that the Enter after a paste that was
/// taken is taken too.
const FOR_KEYS: usize = 64 << 10;
const KEYS_MAX: usize = 1 << 10;

pub struct Link {
    out: Mutex<Out>,
}

struct Out {
    /// `None` once the keeper is gone.
    stream: Option<UnixStream>,
    /// Frames that the socket hasn't taken, oldest first, and how much of the first one it has.
    frames: VecDeque<Vec<u8>>,
    sent: usize,
    /// The bytes in `frames`, without `sent`.
    left: usize,
    /// A thread is waiting to write them.
    writing: bool,
    /// Input that was accepted here and that the keeper hasn't reported as taken by the program.
    unread: usize,
    /// The keeper reports that. One from before it did stops reading its socket when it has 4 MiB, signals included.
    reports: bool,
}

pub enum Heard {
    /// Time to look at the ring.
    Something,
    Nothing,
    /// See `to_daemon::RESUME_TOKEN`.
    ResumeToken(Vec<u8>),
    /// The program is gone, or the keeper is.
    Gone,
}

impl Link {
    pub fn new(stream: Option<UnixStream>) -> io::Result<Arc<Link>> {
        if let Some(stream) = &stream {
            stream.set_nonblocking(true)?;
        }
        Ok(Arc::new(Link {
            out: Mutex::new(Out {
                stream,
                frames: VecDeque::new(),
                sent: 0,
                left: 0,
                writing: false,
                unread: 0,
                reports: false,
            }),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Out> {
        self.out.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self) -> io::Result<MutexGuard<'_, Out>> {
        let out = self.lock();
        if out.stream.is_none() {
            return Err(ended());
        }
        Ok(out)
    }

    /// The other half, for the one thread that listens to the keeper.
    pub fn ears(self: &Arc<Self>) -> Option<Ears> {
        let stream = self.lock().stream.as_ref()?.try_clone().ok()?;
        Some(Ears {
            link: Arc::clone(self),
            stream,
            inbox: Vec::new(),
        })
    }

    /// Takes all of `bytes` for the program or, with `WouldBlock`, none of them.
    pub fn input(self: &Arc<Self>, bytes: &[u8]) -> io::Result<()> {
        let mut out = self.open()?;
        let max = if bytes.len() <= KEYS_MAX {
            INPUT_MAX
        } else {
            INPUT_MAX - FOR_KEYS
        };
        let waiting = out.waiting();
        // Less than, because a keeper with that much stops reading.
        if waiting + bytes.len() >= max {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "none of the {} bytes were typed: the program has not read the {waiting} bytes before them, and {max} is the limit",
                    bytes.len()
                ),
            ));
        }
        out.unread += bytes.len();
        // Large input goes as several frames so no single one exceeds what a keeper accepts.
        for part in bytes.chunks(wire::FRAME_MAX / 2) {
            out.push(to_keeper::INPUT, part);
        }
        self.write(out)
    }

    /// `pixels` is the size of the whole terminal, if it is known.
    pub fn resize(
        self: &Arc<Self>,
        cols: u16,
        rows: u16,
        pixels: Option<(u16, u16)>,
    ) -> io::Result<()> {
        // Both frames as one entry of the queue, as they belong together.
        let mut framed = Vec::new();
        if let Some((width, height)) = pixels {
            let size = [cols, rows, width, height].map(u16::to_le_bytes);
            wire::frame(to_keeper::RESIZE_PIXELS, &size.concat(), &mut framed);
        }
        let size = [cols, rows].map(u16::to_le_bytes);
        wire::frame(to_keeper::RESIZE, &size.concat(), &mut framed);
        let mut out = self.open()?;
        // Somebody who drags a window's edge doesn't fill the queue: a size still to be sent is replaced.
        let untouched = out.frames.len() > 1 || out.sent == 0;
        let is_size = |kind| matches!(kind, to_keeper::RESIZE | to_keeper::RESIZE_PIXELS);
        if untouched && out.frames.back().is_some_and(|last| is_size(last[0])) {
            let last = out.frames.pop_back().map_or(0, |last| last.len());
            out.left -= last;
        }
        out.push_framed(framed);
        self.write(out)
    }

    /// Signals the process group of `program`, which the keeper started.
    pub fn signal(self: &Arc<Self>, signal: i32, program: Option<i32>) -> io::Result<()> {
        let mut out = self.open()?;
        let listens = out.reports && out.unread < INPUT_MAX;
        if !listens
            && let (Some(stream), Some(program)) = (&out.stream, program)
            && signal_directly(stream, program, signal)
        {
            return Ok(());
        }
        out.push(to_keeper::SIGNAL, &signal.to_le_bytes());
        self.write(out)
    }

    /// Waits a moment for the keeper to have everything, so that it outlives this daemon. Not if somebody else's input
    /// is stuck already.
    pub fn hand_over(&self, patience: Duration) {
        let deadline = Instant::now() + patience;
        while self.lock().left > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn is_backed_up(&self) -> bool {
        self.lock().left > 0
    }

    pub fn close(&self) {
        self.lock().close();
    }

    /// Writes what the socket takes now and leaves the rest to a thread, which ends when it is done.
    fn write(self: &Arc<Self>, mut out: MutexGuard<'_, Out>) -> io::Result<()> {
        if out.writing {
            return Ok(());
        }
        out.flush()?;
        if out.left == 0 {
            return Ok(());
        }
        // Without a descriptor or a thread to spare, what was taken stays in line for the next call, or for
        // `Ears::listen`, once the keeper says that the program has read something.
        let Some(stream) = out.stream.as_ref().and_then(|s| s.try_clone().ok()) else {
            return Ok(());
        };
        out.writing = true;
        drop(out);
        let link = Arc::clone(self);
        let started = std::thread::Builder::new()
            .name("typing".into())
            .spawn(move || {
                loop {
                    wait_for(&stream, c::POLLOUT, 500);
                    let mut out = link.lock();
                    if out.flush().is_err() || out.left == 0 {
                        out.writing = false;
                        return;
                    }
                }
            });
        if started.is_err() {
            self.lock().writing = false;
        }
        Ok(())
    }
}

impl Out {
    fn waiting(&self) -> usize {
        // Without reports, what the keeper has may have been read long ago.
        if self.reports { self.unread } else { self.left }
    }

    fn push(&mut self, kind: u8, payload: &[u8]) {
        let mut framed = Vec::with_capacity(payload.len() + wire::FRAME_HEADER);
        wire::frame(kind, payload, &mut framed);
        self.push_framed(framed);
    }

    fn push_framed(&mut self, framed: Vec<u8>) {
        self.left += framed.len();
        self.frames.push_back(framed);
    }

    fn flush(&mut self) -> io::Result<()> {
        let Some(stream) = &mut self.stream else {
            self.close();
            return Err(ended());
        };
        while let Some(frame) = self.frames.front() {
            match stream.write(&frame[self.sent..]) {
                Ok(n) if n > 0 => {
                    self.sent += n;
                    self.left -= n;
                    if self.sent == frame.len() {
                        self.frames.pop_front();
                        self.sent = 0;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(_) => {
                    self.close();
                    return Err(io::ErrorKind::WriteZero.into());
                }
                Err(e) => {
                    self.close();
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    fn close(&mut self) {
        self.stream = None;
        self.frames.clear();
        self.sent = 0;
        self.left = 0;
    }
}

fn ended() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "the session ended")
}

pub struct Ears {
    link: Arc<Link>,
    stream: UnixStream,
    inbox: Vec<u8>,
}

impl Ears {
    /// Waits until the keeper says something, or is gone.
    pub fn listen(&mut self) -> Heard {
        loop {
            match wire::parse(&self.inbox) {
                Parsed::Frame {
                    kind,
                    payload,
                    used,
                } => {
                    let count = payload
                        .get(..4)
                        .map(|n| u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize);
                    let token = (kind == to_daemon::RESUME_TOKEN).then(|| payload.to_vec());
                    self.inbox.drain(..used);
                    if let Some(token) = token {
                        return Heard::ResumeToken(token);
                    }
                    match (kind, count) {
                        (to_daemon::GONE, _) => return Heard::Gone,
                        (to_daemon::HOLDS, Some(held)) => {
                            let mut out = self.link.lock();
                            out.reports = true;
                            out.unread += held;
                        }
                        (to_daemon::TAKEN, Some(taken)) => {
                            let mut out = self.link.lock();
                            out.unread = out.unread.saturating_sub(taken);
                        }
                        // A newer keeper may say things that this daemon doesn't know.
                        _ => return Heard::Something,
                    }
                    continue;
                }
                Parsed::NeedMore => {}
                Parsed::TooLarge => return Heard::Gone,
            }
            let stranded = {
                let mut out = self.link.lock();
                if out.left > 0 && !out.writing {
                    let _ = out.flush();
                }
                out.left > 0 && !out.writing
            };
            let events = if stranded {
                c::POLLIN | c::POLLOUT
            } else {
                c::POLLIN
            };
            if !wait_for(&self.stream, events, -1) {
                return Heard::Nothing;
            }
            let mut buf = [0u8; 1024];
            match self.stream.read(&mut buf) {
                Ok(0) => return Heard::Gone,
                Ok(n) => self.inbox.extend_from_slice(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Heard::Nothing;
                }
                Err(_) => return Heard::Gone,
            }
        }
    }
}

/// Whether `stream` is ready for `events`, or closed, within so many milliseconds, or at any time if that is
/// -1.
fn wait_for(stream: &UnixStream, events: std::ffi::c_short, millis: i32) -> bool {
    let mut fd = c::pollfd {
        fd: stream.as_raw_fd(),
        events,
        revents: 0,
    };
    // SAFETY: one valid record.
    unsafe { c::poll(&mut fd, 1, millis) > 0 }
}

/// For a keeper that may not be reading. The keeper can't confuse `program` with a later process of the same number,
/// since it is the one that reaps it; from here the same follows from `program` still being the keeper's child.
fn signal_directly(keeper: &UnixStream, program: i32, signal: i32) -> bool {
    let theirs = proc::parent(program);
    if program <= 1 || theirs.is_none() || theirs != proc::peer(keeper) {
        return false;
    }
    // SAFETY: the program leads its own process group, as `pty::spawn` made it do.
    unsafe { c::kill(-program, signal) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    fn say(keeper: &mut UnixStream, kind: u8, count: usize) {
        let mut out = Vec::new();
        wire::frame(kind, &(count as u32).to_le_bytes(), &mut out);
        keeper.write_all(&out).unwrap();
    }

    /// Reads whole frames until `input` bytes of input have come; the input, and the other frames' kinds.
    fn read(keeper: &mut UnixStream, input: usize) -> (Vec<u8>, Vec<u8>) {
        let (mut typed, mut others) = (Vec::new(), Vec::new());
        while typed.len() < input {
            let mut header = [0u8; wire::FRAME_HEADER];
            keeper.read_exact(&mut header).unwrap();
            let len = u32::from_le_bytes(header[1..].try_into().unwrap()) as usize;
            assert!(len <= wire::FRAME_MAX);
            let mut payload = vec![0; len];
            keeper.read_exact(&mut payload).unwrap();
            match header[0] {
                to_keeper::INPUT => typed.extend(payload),
                kind => others.push(kind),
            }
        }
        (typed, others)
    }

    #[test]
    fn a_keeper_that_does_not_read_gets_whole_frames_in_order_once_it_does() {
        let (ours, mut keeper) = UnixStream::pair().unwrap();
        let link = Link::new(Some(ours)).unwrap();
        let mut expected = Vec::new();
        let mut refused = 0;
        for n in 0..40u8 {
            let part = vec![n; 700_000 + usize::from(n)];
            match link.input(&part) {
                Ok(()) => expected.extend(part),
                Err(e) => {
                    assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
                    refused += 1;
                }
            }
            let pixels = (n % 3 != 0).then_some((800, 600));
            link.resize(80, 24 + u16::from(n), pixels).unwrap();
        }
        assert!(refused > 0 && expected.len() > INPUT_MAX - 1_000_000);
        link.input(b"\r").unwrap();
        expected.push(b'\r');
        let (typed, others) = read(&mut keeper, expected.len());
        assert!(typed == expected);
        assert!(others.len() < 40, "sizes nobody needs any more were kept");
        link.hand_over(Duration::from_secs(5));
        assert!(!link.is_backed_up());
        link.input(&vec![1; 1_000_000]).unwrap();
        assert_eq!(read(&mut keeper, 1_000_000).0.len(), 1_000_000);
    }

    #[test]
    fn what_the_keeper_holds_counts_until_the_program_has_taken_it() {
        let (ours, mut keeper) = UnixStream::pair().unwrap();
        let link = Link::new(Some(ours)).unwrap();
        let mut ears = link.ears().unwrap();
        // From an earlier daemon.
        say(&mut keeper, to_daemon::HOLDS, INPUT_MAX - FOR_KEYS - 5_000);
        say(&mut keeper, to_daemon::WAKE, 0);
        assert!(matches!(ears.listen(), Heard::Something));
        link.input(&[b'x'; 4_000]).unwrap();
        assert!(link.input(&[b'x'; 4_000]).is_err());
        link.input(b"\r").unwrap();
        say(&mut keeper, to_daemon::TAKEN, 100_000);
        say(&mut keeper, to_daemon::GONE, 0);
        assert!(matches!(ears.listen(), Heard::Gone));
        link.input(&[b'x'; 90_000]).unwrap();
        link.close();
        let ended = link.input(b"x").unwrap_err();
        assert_eq!(ended.kind(), io::ErrorKind::NotConnected);
    }

    #[test]
    fn a_keeper_that_does_not_report_is_not_needed_for_a_signal() {
        // This process is both the keeper and the parent of the program.
        let (ours, _keeper) = UnixStream::pair().unwrap();
        let link = Link::new(Some(ours)).unwrap();
        let mut program = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        link.signal(c::SIGKILL, Some(program.id() as i32)).unwrap();
        assert!(!program.wait().unwrap().success());
        assert!(!link.is_backed_up());
        // A process that isn't the keeper's child is left alone.
        let ours = link.lock().stream.as_ref().unwrap().try_clone().unwrap();
        // SAFETY: getppid has no preconditions.
        let not_its_child = unsafe { libc::getppid() };
        assert!(!signal_directly(&ours, not_its_child, 0));
    }
}
