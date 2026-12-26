//! The keeper: one process per session, and the only one that ever holds the terminal.
//!
//! It copies what the program prints into the session's ring, types what the daemon hands it, and says when the
//! program is gone. It interprets nothing beyond the mode latch, has one thread, allocates no more than its two
//! bounded queues after start-up, and depends on no daemon being alive: with nobody connected it keeps copying.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
#[cfg(not(target_os = "linux"))]
use std::sync::atomic::{AtomicI32, Ordering};

use tarae_ring::{Backing, ChildState, Layout, ModeLatch, Writer};

use crate::held::Held;
use crate::inbox::Inbox;
use crate::resume;
use crate::session::STOPPED_FILE;
use crate::sys::listener::Listener;
use crate::sys::{c, proc, pty};
use crate::wire::{self, Order, Parsed, Spec, to_daemon};

/// Input accepted from the daemon but not yet taken by the program. Past this the keeper stops reading the
/// daemon, signals included. A daemon that listens to `TAKEN` never lets it come to that; this is for one that
/// doesn't.
const INPUT_QUEUE_MAX: usize = wire::INPUT_ROOM;
const READ_CHUNK: usize = 64 << 10;
/// A read of this much took all that a Mac's terminal holds, so the program is waiting to write more.
const TERMINAL_FULL: usize = 1024;
/// How often the terminal is asked again after such a read. The program needs a few microseconds to write the next part.
/// Going to sleep and being woken for each took longer than all the rest.
const ASK_AGAIN: usize = 20;
/// How long the program has to wait instead after such a read if the daemon is behind, see `is_outrun`.
const BREATH: std::time::Duration = std::time::Duration::from_micros(10);
/// How often a daemon is read from, at most, when the next one is there.
const LAST_READS: usize = 64;

/// Entry point of `tarae __keeper`: the spec arrives on stdin, one line of verdict leaves on stdout. With the path of a
/// socket after it, both go over that: launchd has no pipes for what it starts.
///
/// The process that was started exits at once and the session continues in its orphaned child, so whoever
/// started the keeper has nothing to reap and nothing to keep alive.
pub fn main() -> ! {
    if let Some(path) = std::env::args_os().nth(2)
        && !UnixStream::connect(&path).is_ok_and(|it| become_stdio(&it))
    {
        std::process::exit(1);
    }
    let mut raw = Vec::new();
    if io::stdin().lock().read_to_end(&mut raw).is_err() {
        verdict_and_exit("err reading the spec");
    }
    let Some(spec) = Spec::decode(&raw) else {
        verdict_and_exit("err the spec does not parse")
    };

    // SAFETY: this process has one thread and the child continues with a full copy of it.
    match unsafe { c::fork() } {
        -1 => verdict_and_exit("err fork"),
        0 => {}
        // SAFETY: nothing here needs unwinding or flushing; the child owns the session from now on.
        _ => unsafe { c::_exit(0) },
    }
    // SAFETY: a new session, so no terminal hang-up or job-control signal of the starter reaches the keeper.
    unsafe { c::setsid() };

    match Keeper::start(&spec) {
        Ok(mut keeper) => {
            let pid = keeper.child_pid;
            verdict(&format!("ok {pid}"));
            detach_stdio();
            keeper.run();
            let _ = std::fs::remove_file(&spec.socket);
            std::process::exit(0)
        }
        Err(why) => verdict_and_exit(&format!("err {why}")),
    }
}

fn verdict(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn verdict_and_exit(line: &str) -> ! {
    verdict(line);
    std::process::exit(1)
}

fn become_stdio(it: &impl AsRawFd) -> bool {
    // SAFETY: dup2 onto two standard descriptors of this process.
    (0..2).all(|fd| unsafe { c::dup2(it.as_raw_fd(), fd) } == fd)
}

/// Lets go of whatever the starter passed as stdio, so its pipes see end-of-file once the verdict is out.
fn detach_stdio() {
    if let Ok(null) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
    {
        for fd in 0..3 {
            // SAFETY: dup2 onto the three standard descriptors of this process.
            unsafe { c::dup2(null.as_raw_fd(), fd) };
        }
    }
}

/// Write end of the pipe the signal handler pokes.
#[cfg(not(target_os = "linux"))]
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

/// Who sent the last SIGTERM.
#[cfg(not(target_os = "linux"))]
static STOPPER: AtomicI32 = AtomicI32::new(0);

#[cfg(not(target_os = "linux"))]
extern "C" fn on_signal(
    signal: std::ffi::c_int,
    info: *const c::siginfo_t,
    _: *const std::ffi::c_void,
) {
    if signal == c::SIGTERM {
        // SAFETY: with SA_SIGINFO the kernel passes a valid record.
        STOPPER.store(unsafe { (*info).si_pid }, Ordering::Relaxed);
    }
    let fd = SIGNAL_PIPE.load(Ordering::Relaxed);
    let byte = [if signal == c::SIGCHLD { b'c' } else { b't' }];
    // SAFETY: write is async-signal-safe; the pipe is non-blocking, and a full pipe already holds a wake-up.
    unsafe { c::write(fd, byte.as_ptr().cast(), 1) };
}

struct Keeper {
    ring: Writer,
    latch: ModeLatch,
    modes: u32,
    master: OwnedFd,
    /// False once the terminal reported end of output.
    master_open: bool,
    /// The columns and rows of the last size that came with one in pixels, unless another came since.
    sized_in_pixels: Option<(u16, u16)>,
    child_pid: c::pid_t,
    child_gone: bool,
    listener: Listener,
    daemon: Option<Daemon>,
    /// Up to where the ring was written when the daemon last waited for more, and so had read all before.
    daemon_had: u64,
    signals: OwnedFd,
    /// Where it says who had this process stop.
    stopped: std::path::PathBuf,
    /// Bytes for the program.
    input: Held,
    /// What the program signs its reports of OSC 7577 with. Empty if it was given nothing.
    resume_token: Vec<u8>,
}

struct Daemon {
    stream: UnixStream,
    inbox: Inbox,
    /// Frames for the daemon that its socket would not take yet.
    outbox: Vec<u8>,
    /// It takes nothing any more: it is gone, or as good as. What it had sent before is still to be read.
    deaf: bool,
}

impl Daemon {
    fn write(&mut self) {
        if self.deaf {
            self.outbox.clear();
            return;
        }
        match self.stream.write(&self.outbox) {
            Ok(n) => drop(self.outbox.drain(..n)),
            Err(e) if is_for_later(&e) => {}
            Err(_) => {
                self.deaf = true;
                self.outbox.clear();
            }
        }
    }
}

fn is_for_later(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

impl Keeper {
    fn start(spec: &Spec) -> Result<Keeper, String> {
        let backing = if spec.ring_is_file {
            Backing::File {
                path: spec.ring.clone().into(),
            }
        } else {
            Backing::Shm {
                name: spec.ring.to_string_lossy().into_owned(),
            }
        };
        let layout = Layout {
            ring_bytes: spec.ring_bytes as usize,
            checkpoint_bytes: spec.checkpoint_bytes as usize,
        };
        let ring = Writer::create(&backing, layout).map_err(|e| format!("ring: {e}"))?;
        // From here on a failure leaves no ring behind: nothing was ever written to it.
        let fail = |what: String| {
            let _ = Writer::unlink(&backing);
            what
        };

        let _ = std::fs::remove_file(&spec.socket);
        let listener = Listener::bind(&spec.socket).map_err(|e| fail(format!("socket: {e}")))?;
        listener
            .set_nonblocking()
            .map_err(|e| fail(format!("socket: {e}")))?;

        let signals = signal_pipe().map_err(|e| fail(format!("signals: {e}")))?;

        let child = pty::spawn(&pty::Command {
            argv: &spec.argv,
            cwd: &spec.cwd,
            env: &spec.env,
            cols: spec.cols,
            rows: spec.rows,
        })
        .map_err(|e| {
            let _ = std::fs::remove_file(&spec.socket);
            fail(e.to_string())
        })?;
        set_nonblocking(child.master.as_raw_fd());
        ring.set_child(ChildState::Running {
            pid: child.pid as u32,
        });

        Ok(Keeper {
            ring,
            latch: ModeLatch::default(),
            modes: 0,
            master: child.master,
            master_open: true,
            sized_in_pixels: None,
            child_pid: child.pid,
            child_gone: false,
            listener,
            daemon: None,
            daemon_had: 0,
            signals,
            stopped: spec.socket.with_file_name(STOPPED_FILE),
            input: Held::default(),
            resume_token: spec
                .env
                .iter()
                .find_map(|pair| pair.as_bytes().strip_prefix(resume::VARIABLE.as_bytes()))
                .unwrap_or_default()
                .to_vec(),
        })
    }

    /// Runs until the program is gone and its last byte is in the ring.
    fn run(&mut self) {
        let mut chunk = vec![0u8; READ_CHUNK];
        while self.master_open || !self.child_gone {
            let mut fds = [
                pollfd(self.signals.as_raw_fd(), c::POLLIN),
                pollfd(self.listener.as_raw_fd(), c::POLLIN),
                pollfd(-1, 0),
                pollfd(-1, 0),
            ];
            if self.master_open {
                let want = if self.input.is_empty() {
                    c::POLLIN
                } else {
                    c::POLLIN | c::POLLOUT
                };
                fds[2] = pollfd(self.master.as_raw_fd(), want);
            }
            if let Some(daemon) = &self.daemon {
                let mut want = 0;
                if self.input.len() < INPUT_QUEUE_MAX {
                    want |= c::POLLIN;
                }
                if !daemon.outbox.is_empty() {
                    want |= c::POLLOUT;
                }
                // Without a wish not even its end is of interest, which would be reported again and again.
                if want != 0 {
                    fds[3] = pollfd(daemon.stream.as_raw_fd(), want);
                }
            }
            // SAFETY: the array is valid for its length.
            if unsafe { c::poll(fds.as_mut_ptr(), fds.len() as c::nfds_t, -1) } < 0 {
                continue; // interrupted by a signal; its byte is in the pipe
            }

            // Output first: a program's last words must reach the ring before its exit is acted on.
            if fds[2].revents != 0 {
                if fds[2].revents & c::POLLOUT != 0 {
                    self.type_input();
                }
                self.copy_output(&mut chunk);
            }
            if fds[0].revents != 0 {
                self.on_signals();
            }
            if fds[1].revents != 0 {
                self.accept();
            }
            if fds[3].revents != 0 {
                self.serve_daemon();
            }
            self.wake_reader();
        }
        self.say(to_daemon::GONE, &[]);
        if let Some(daemon) = &mut self.daemon {
            // The last frame, and the keeper is about to exit: this one write may wait for the daemon.
            let _ = daemon.stream.set_nonblocking(false);
            let _ = daemon
                .stream
                .set_write_timeout(Some(std::time::Duration::from_secs(2)));
            let _ = daemon.stream.write_all(&daemon.outbox);
        }
    }

    /// Copies what is there, and after that also what a program in the middle of writing much adds at once. No more than a
    /// chunk, as the daemon is woken only afterwards, and its input has to get its turn.
    fn copy_output(&mut self, chunk: &mut [u8]) {
        let is_outrun = self.is_outrun();
        let (mut copied, mut asks) = (0, 0);
        while copied < chunk.len() {
            // SAFETY: the buffer is valid for its length.
            let n = unsafe {
                c::read(
                    self.master.as_raw_fd(),
                    chunk.as_mut_ptr().cast(),
                    chunk.len(),
                )
            };
            if n > 0 {
                let bytes = &chunk[..n as usize];
                self.ring.write(bytes);
                let modes = self.latch.feed(bytes);
                if modes.bits() != self.modes {
                    self.modes = modes.bits();
                    self.ring.set_modes(modes);
                }
                if bytes.len() < TERMINAL_FULL {
                    return;
                }
                if is_outrun {
                    std::thread::sleep(BREATH);
                    return;
                }
                copied += bytes.len();
                asks = ASK_AGAIN;
                continue;
            }
            let err = c::last_error();
            if n < 0
                && matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                )
            {
                if asks == 0 {
                    return;
                }
                asks -= 1;
                continue;
            }
            // Zero bytes, or EIO: the last process holding the terminal let go of it.
            self.master_open = false;
            let said = self.input.give_up();
            self.say_taken(said);
            return;
        }
    }

    /// Whether there is a daemon that hasn't had everything for a while. A program can write faster than a screen is drawn, and
    /// what is overwritten in the ring before the daemon has read it is lost. So such a program is slowed down, by half or
    /// more, until the daemon has caught up. It is never stopped, whatever the daemon does.
    fn is_outrun(&self) -> bool {
        let quarter = self.ring.layout().ring_bytes as u64 / 4;
        self.daemon.is_some() && self.ring.head() - self.daemon_had > quarter
    }

    fn type_input(&mut self) {
        while !self.input.is_empty() {
            let front = self.input.next();
            // SAFETY: the slice is valid for its length.
            let n =
                unsafe { c::write(self.master.as_raw_fd(), front.as_ptr().cast(), front.len()) };
            if n <= 0 {
                return; // full, or gone; either way the poll loop decides what happens next
            }
            let said = self.input.advance(n as usize);
            self.say_taken(said);
        }
    }

    fn say_taken(&mut self, said: Option<u32>) {
        if let Some(taken) = said {
            self.say(to_daemon::TAKEN, &taken.to_le_bytes());
        }
    }

    fn on_signals(&mut self) {
        let Some(stopper) = take_signals(&self.signals) else {
            return;
        };
        if let Some(who) = stopper {
            // Written down first, so that it is there once the end is known. Whoever has a session ended goes to the
            // daemon, so this is somebody who may not have meant it.
            let _ = std::fs::write(&self.stopped, proc::name(who).unwrap_or_default());
            // Asked to stop: the session ends the way a closed terminal window ends it.
            self.signal_program(c::SIGHUP);
        }
        let mut status = 0;
        // SAFETY: reaps only the program this keeper started.
        if !self.child_gone
            && unsafe { c::waitpid(self.child_pid, &mut status, c::WNOHANG) } == self.child_pid
        {
            self.child_gone = true;
            let pid = self.child_pid as u32;
            self.ring.set_child(if c::WIFSIGNALED(status) {
                ChildState::Signaled {
                    pid,
                    signal: c::WTERMSIG(status),
                }
            } else {
                ChildState::Exited {
                    pid,
                    code: c::WEXITSTATUS(status),
                }
            });
        }
    }

    fn signal_program(&self, signal: i32) {
        if !self.child_gone {
            // SAFETY: the program leads its own process group (it is a session leader), and it has not been
            // reaped, so the group id still names it.
            unsafe { c::kill(-self.child_pid, signal) };
        }
    }

    fn accept(&mut self) {
        // The newest connection is the daemon: an older one belongs to a daemon that restarted or died.
        while let Ok(stream) = self.listener.accept() {
            if stream.set_nonblocking(true).is_ok() {
                // It told somebody that what it sent here was typed. More than a socket holds comes only from one that
                // still runs, and that one has to end some time.
                for _ in 0..LAST_READS {
                    if !self.hear_daemon() {
                        break;
                    }
                }
                self.daemon = Some(Daemon {
                    stream,
                    inbox: Inbox::default(),
                    outbox: Vec::new(),
                    deaf: false,
                });
                let held = self.input.greet();
                self.say(to_daemon::HOLDS, &held.to_le_bytes());
                if !self.resume_token.is_empty() {
                    let token = self.resume_token.clone();
                    self.say(to_daemon::RESUME_TOKEN, &token);
                }
            }
        }
    }

    fn serve_daemon(&mut self) {
        let Some(daemon) = &mut self.daemon else {
            return;
        };
        if !daemon.outbox.is_empty() {
            daemon.write();
        }
        if self.input.len() < INPUT_QUEUE_MAX {
            self.hear_daemon();
        }
    }

    /// Reads once from the daemon and does what it says. False if there was nothing.
    fn hear_daemon(&mut self) -> bool {
        let Some(daemon) = &mut self.daemon else {
            return false;
        };
        let mut buf = [0u8; 16 << 10];
        match daemon.stream.read(&mut buf) {
            Ok(n) if n > 0 => daemon.inbox.receive(&buf[..n]),
            Err(e) if is_for_later(&e) => return false,
            _ => {
                self.daemon = None;
                return false;
            }
        }
        let mut inbox = std::mem::take(&mut daemon.inbox);
        loop {
            match inbox.next() {
                Parsed::Frame { kind, payload, .. } => self.obey(kind, payload),
                Parsed::NeedMore => break,
                Parsed::TooLarge => {
                    self.daemon = None;
                    return false;
                }
            }
        }
        if let Some(daemon) = &mut self.daemon {
            daemon.inbox = inbox;
        }
        if !self.input.is_empty() {
            self.type_input();
        }
        true
    }

    fn obey(&mut self, kind: u8, payload: &[u8]) {
        match wire::order(kind, payload) {
            Some(Order::Input(bytes)) if self.master_open => self.input.push(bytes),
            // The program let go of its terminal and runs on: nobody will read this.
            Some(Order::Input(bytes)) => {
                let said = self.input.gone(bytes.len());
                self.say_taken(said);
            }
            Some(Order::Size { cells, pixels }) => {
                if let Some(pixels) = pixels_to_set(&mut self.sized_in_pixels, cells, pixels) {
                    let _ = pty::resize(&self.master, cells.0, cells.1, pixels);
                }
            }
            Some(Order::Signal(signal)) => self.signal_program(signal),
            None => {}
        }
    }

    /// One wake-up frame per time the reader parked, sent only when there is something new for it.
    fn wake_reader(&mut self) {
        if self.daemon.is_some() && self.ring.take_reader_waiting() {
            self.daemon_had = self.ring.head();
            self.say(to_daemon::WAKE, &[]);
        }
    }

    fn say(&mut self, kind: u8, payload: &[u8]) {
        let Some(daemon) = &mut self.daemon else {
            return;
        };
        wire::frame(kind, payload, &mut daemon.outbox);
        daemon.write();
    }
}

/// The width and height that the terminal gets with a size of `cells`, or `None` if it stays as it is.
/// `last` is `Keeper::sized_in_pixels`.
fn pixels_to_set(
    last: &mut Option<(u16, u16)>,
    cells: (u16, u16),
    pixels: Option<(u16, u16)>,
) -> Option<(u16, u16)> {
    if pixels.is_some() {
        *last = Some(cells);
        return pixels;
    }
    // The size in pixels came just before, and setting it to 0 would be another change for the program.
    if *last == Some(cells) {
        return None;
    }
    *last = None;
    Some((0, 0))
}

fn pollfd(fd: RawFd, events: std::ffi::c_short) -> c::pollfd {
    c::pollfd {
        fd,
        events,
        revents: 0,
    }
}

fn set_nonblocking(fd: RawFd) {
    // SAFETY: fcntl on a descriptor this process owns.
    unsafe {
        let flags = c::fcntl_get(fd, c::F_GETFL);
        c::fcntl_set(fd, c::F_SETFL, flags | c::O_NONBLOCK);
    }
}

/// Makes the keeper deaf to the signals that kill bystanders: a closed terminal, a Ctrl-C in the shell that
/// started the daemon, a vanished daemon socket.
fn ignore_bystanders() {
    for ignored in [c::SIGHUP, c::SIGINT, c::SIGPIPE, c::SIGQUIT] {
        // SAFETY: ignoring a signal has no preconditions.
        unsafe { c::signal(ignored, c::SIG_IGN) };
    }
}

/// A descriptor that the poll loop reads SIGCHLD and SIGTERM from. No handler runs: Rattle's functions can't be
/// called from one.
#[cfg(target_os = "linux")]
fn signal_pipe() -> io::Result<OwnedFd> {
    ignore_bystanders();
    // SAFETY: plain calls on a set that this function owns. The program gets an empty mask back in `pty::spawn`.
    unsafe {
        let mut set: c::sigset_t = std::mem::zeroed();
        c::sigemptyset(&mut set);
        for signal in [c::SIGCHLD, c::SIGTERM] {
            // A starter that ignores SIGCHLD would have the kernel reap the program, and its status lost.
            c::signal(signal, c::SIG_DFL);
            c::sigaddset(&mut set, signal);
        }
        if c::sigprocmask(c::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
            return Err(c::last_error());
        }
        let fd = c::signalfd(-1, &set, c::SFD_NONBLOCK | c::SFD_CLOEXEC);
        if fd < 0 {
            return Err(c::last_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// Takes what has arrived: who sent the SIGTERM among it, if there is one, or `None` for nothing.
#[cfg(target_os = "linux")]
fn take_signals(signals: &OwnedFd) -> Option<Option<i32>> {
    let mut taken = None;
    loop {
        // SAFETY: zeroed is a valid record, and the kernel writes whole ones; the descriptor doesn't block.
        let (n, info) = unsafe {
            let mut info: c::signalfd_siginfo = std::mem::zeroed();
            let size = size_of::<c::signalfd_siginfo>();
            let n = c::read(signals.as_raw_fd(), (&raw mut info).cast(), size);
            (n, info)
        };
        if n <= 0 {
            return taken;
        }
        let stopper = (info.ssi_signo == c::SIGTERM as u32).then_some(info.ssi_pid as i32);
        taken = Some(stopper.or(taken.flatten()));
    }
}

#[cfg(not(target_os = "linux"))]
fn take_signals(signals: &OwnedFd) -> Option<Option<i32>> {
    let mut buf = [0u8; 64];
    // SAFETY: the buffer is valid for its length; the pipe is non-blocking.
    let n = unsafe { c::read(signals.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    (n > 0).then(|| {
        buf[..n as usize]
            .contains(&b't')
            .then(|| STOPPER.load(Ordering::Relaxed))
    })
}

/// Routes SIGCHLD and SIGTERM into a pipe the poll loop reads.
#[cfg(not(target_os = "linux"))]
fn signal_pipe() -> io::Result<OwnedFd> {
    let mut fds = [-1 as RawFd; 2];
    // SAFETY: the array has room for both descriptors.
    if unsafe { c::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(c::last_error());
    }
    for fd in fds {
        set_nonblocking(fd);
        // SAFETY: fcntl on a descriptor this process owns.
        unsafe { c::fcntl_set(fd, c::F_SETFD, c::FD_CLOEXEC) };
    }
    SIGNAL_PIPE.store(fds[1], Ordering::Relaxed);
    // SAFETY: the handler only calls write(2); zeroed sigaction is a valid starting value.
    unsafe {
        let mut action: c::sigaction = std::mem::zeroed();
        action.sa_sigaction = Some(on_signal);
        action.sa_flags = c::SA_RESTART | c::SA_NOCLDSTOP | c::SA_SIGINFO;
        c::sigemptyset(&mut action.sa_mask);
        c::set_sigaction(c::SIGCHLD, &action, std::ptr::null_mut());
        c::set_sigaction(c::SIGTERM, &action, std::ptr::null_mut());
        ignore_bystanders();
        Ok(OwnedFd::from_raw_fd(fds[0]))
    }
}
