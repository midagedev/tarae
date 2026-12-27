//! The keeper on Windows. What it is for and what it says is as in `keeper.rs`.
//!
//! It has a thread for each thing that it waits for, since Windows can't wait for a pipe, a process and a socket at once:
//! the program's output (the main thread), its end, its input, and the daemon. What they share is behind one lock, which
//! nobody holds while waiting. The one that waits for the end also finishes, as the output may never end.
//!
//! When the program is gone and its output has ended, this process stays, asleep, until the session is removed: the ring is
//! memory that goes with the last process that has it.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tarae_ring::call;
use tarae_ring::windows::{Handle, Owned};
use tarae_ring::{Backing, ChildState, Layout, ModeLatch, Writer};

use crate::held::Held;
use crate::inbox::Inbox;
use crate::resume;
use crate::sys::listener::Listener;
use crate::sys::pty::{self, Console};
use crate::sys::{c, start};
use crate::wire::{self, Order, Parsed, Spec, to_daemon};

const READ_CHUNK: usize = 64 << 10;
/// How much is written to the program at once.
const WRITE_CHUNK: usize = 16 << 10;
/// How long the program's output waits if the daemon is behind, see `State::is_outrun`.
const BREATH: Duration = Duration::from_micros(10);
/// How long the console may take to end its output once the program is gone. Whatever else is in it has five seconds to go.
const CLOSING: Duration = Duration::from_secs(10);
/// The same once all of the session was killed.
const KILLING: Duration = Duration::from_secs(1);
/// How often a daemon is read from, at most, when the next one is there.
const LAST_READS: usize = 64;

/// Entry point of `tarae __keeper`: the spec arrives on stdin, one line of verdict leaves on stdout.
///
/// Whoever started it reads until stdout is closed and doesn't wait for its end.
pub fn main() -> ! {
    let mut raw = Vec::new();
    if io::stdin().lock().read_to_end(&mut raw).is_err() {
        verdict_and_exit("err reading the spec");
    }
    let Some(spec) = Spec::decode(&raw) else {
        verdict_and_exit("err the spec does not parse")
    };
    drop(raw);
    match Keeper::start(&spec) {
        Ok((keeper, listener, wakes)) => {
            verdict(&format!("ok {}", keeper.pid));
            detach_stdio();
            keeper.run(listener, wakes, move |keeper| {
                let _ = std::fs::remove_file(&spec.socket);
                if !spec.ring_is_file {
                    keeper.linger();
                }
                std::process::exit(0)
            })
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

/// Lets go of whatever the starter passed as stdio, so its pipes see end-of-file once the verdict is out.
fn detach_stdio() {
    for which in [-10i32, -11, -12].map(i32::cast_unsigned) {
        let stream = call!("kernel32.dll", "GetStdHandle", (which => u32) -> Handle);
        call!("kernel32.dll", "SetStdHandle", (which => u32, 0 => Handle) -> i32);
        drop(Owned::new(stream, "a standard stream"));
    }
}

struct Keeper {
    pid: i32,
    process: Owned,
    job: Owned,
    console: Console,
    input: Owned,
    output: Owned,
    state: Mutex<State>,
    /// There is input for the program, or there will never be any again.
    typing: Condvar,
    /// The output has ended, or there is another time to wait for that.
    ending: Condvar,
}

struct State {
    ring: Writer,
    latch: ModeLatch,
    modes: u32,
    /// False once the console reported the end of output.
    output_open: bool,
    /// What asked the program to end, if something here did.
    ended_by: Option<i32>,
    child_gone: bool,
    /// When it is over even if the console never says that its output has ended.
    patience: Option<Instant>,
    /// The columns and rows that the console has.
    size: (u16, u16),
    daemon: Option<Daemon>,
    /// Up to where the ring was written when the daemon last waited for more, and so had read all before.
    daemon_had: u64,
    /// Bytes for the program.
    held: Held,
    /// Keys that a signal stands for. They aren't the daemon's input, which it counts.
    keys: Vec<u8>,
    resume_token: Vec<u8>,
    /// Wakes the thread that waits for the daemon.
    wake: UnixStream,
}

struct Daemon {
    stream: UnixStream,
    inbox: Inbox,
    /// Frames for the daemon that its socket would not take yet.
    outbox: Vec<u8>,
    /// It takes nothing any more. What it had sent before is still to be read.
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

/// What an order leaves to do once nobody holds the state.
enum Then {
    Nothing,
    Resize(u16, u16),
    /// Close the console, or if that is what it takes, end all of the session.
    End {
        all: bool,
    },
}

impl Keeper {
    fn start(spec: &Spec) -> Result<(Arc<Keeper>, Listener, UnixStream), String> {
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
        let fail = |what: String| {
            let _ = Writer::unlink(&backing);
            let _ = std::fs::remove_file(&spec.socket);
            what
        };
        let _ = std::fs::remove_file(&spec.socket);
        let listener = Listener::bind(&spec.socket).map_err(|e| fail(format!("socket: {e}")))?;
        listener
            .set_nonblocking()
            .map_err(|e| fail(format!("socket: {e}")))?;
        let (wakes, wake) = start::pipe().map_err(|e| fail(format!("socket: {e}")))?;
        let (wakes, wake) = (UnixStream::from(wakes), UnixStream::from(wake));
        for end in [&wakes, &wake] {
            end.set_nonblocking(true)
                .map_err(|e| fail(format!("socket: {e}")))?;
        }

        let child = pty::spawn(&pty::Command {
            argv: &spec.argv,
            cwd: &spec.cwd,
            env: &spec.env,
            cols: spec.cols,
            rows: spec.rows,
        })
        .map_err(|e| fail(format!("exec: {e}")))?;
        ring.set_child(ChildState::Running {
            pid: child.pid as u32,
        });
        let state = State {
            ring,
            latch: ModeLatch::default(),
            modes: 0,
            output_open: true,
            ended_by: None,
            child_gone: false,
            patience: None,
            size: (spec.cols, spec.rows),
            daemon: None,
            daemon_had: 0,
            held: Held::default(),
            keys: Vec::new(),
            resume_token: spec
                .env
                .iter()
                .find_map(|pair| pair.as_bytes().strip_prefix(resume::VARIABLE.as_bytes()))
                .unwrap_or_default()
                .to_vec(),
            wake,
        };
        let keeper = Arc::new(Keeper {
            pid: child.pid,
            process: child.process,
            job: child.job,
            console: child.console,
            input: child.input,
            output: child.output,
            state: Mutex::new(state),
            typing: Condvar::new(),
            ending: Condvar::new(),
        });
        Ok((keeper, listener, wakes))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Goes on until the program is gone and its last byte is in the ring, or until the console had its time to say so.
    /// `finish` comes after that, and doesn't return.
    fn run(
        self: &Arc<Self>,
        listener: Listener,
        wakes: UnixStream,
        finish: impl FnOnce(&Keeper) -> ! + Send + 'static,
    ) -> ! {
        let keeper = Arc::clone(self);
        start_thread(move || {
            keeper.watch_program();
            keeper.say_goodbye();
            finish(&keeper)
        });
        let keeper = Arc::clone(self);
        start_thread(move || keeper.type_input());
        let keeper = Arc::clone(self);
        start_thread(move || keeper.serve(&listener, &wakes));

        self.copy_output();
        loop {
            std::thread::park();
        }
    }

    fn say_goodbye(&self) {
        let mut state = self.wait_for_the_end();
        state.say(to_daemon::GONE, &[]);
        if let Some(daemon) = &mut state.daemon {
            let _ = daemon.stream.set_nonblocking(false);
            let _ = daemon
                .stream
                .set_write_timeout(Some(Duration::from_secs(2)));
            let _ = daemon.stream.write_all(&daemon.outbox);
            let _ = daemon.stream.shutdown(std::net::Shutdown::Write);
            daemon.outbox.clear();
            daemon.deaf = true;
        }
    }

    /// Closing a console can take forever, and with it the end of the output, which nobody here can help. Whoever ends a
    /// session has to get it ended though.
    fn wait_for_the_end(&self) -> MutexGuard<'_, State> {
        let mut state = self.state();
        while state.output_open || !state.child_gone {
            let now = Instant::now();
            let left = state.patience.filter(|_| state.child_gone);
            let Some(left) = left.map(|until| until.saturating_duration_since(now)) else {
                state = self
                    .ending
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            if left.is_zero() {
                state.output_open = false;
                let said = state.held.give_up();
                state.say_taken(said);
                self.typing.notify_all();
                break;
            }
            state = self
                .ending
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        state
    }

    /// Waits until the session is removed. Meanwhile daemons find the ring here.
    fn linger(&self) {
        let mut state = self.state();
        state.daemon = None;
        state.ring.wait_until_unlinked();
    }

    /// Copies what the program prints until the console is closed.
    fn copy_output(&self) {
        let mut chunk = vec![0u8; READ_CHUNK];
        loop {
            let mut n = 0u32;
            let ok = call!("kernel32.dll", "ReadFile",
                (self.output.raw() => Handle, chunk.as_mut_ptr() => *mut u8, READ_CHUNK as u32 => u32, &mut n => *mut u32,
                 0 => usize) -> i32);
            let mut state = self.state();
            // It wasn't waited for any longer.
            if !state.output_open {
                return;
            }
            if ok == 0 {
                state.output_open = false;
                let said = state.held.give_up();
                state.say_taken(said);
                self.typing.notify_all();
                self.ending.notify_all();
                return;
            }
            let bytes = &chunk[..n as usize];
            state.ring.write(bytes);
            let modes = state.latch.feed(bytes);
            if modes.bits() != state.modes {
                state.modes = modes.bits();
                state.ring.set_modes(modes);
            }
            state.wake_reader();
            let is_outrun = state.is_outrun();
            drop(state);
            if is_outrun {
                std::thread::sleep(BREATH);
            }
        }
    }

    /// Waits for the program's end and then closes its console, which ends the output. Programs that it left behind in the
    /// console end with it, as when a terminal's window is closed.
    fn watch_program(self: &Arc<Self>) {
        call!("kernel32.dll", "WaitForSingleObject", (self.process.raw() => Handle, u32::MAX => u32) -> u32);
        let mut code = 0u32;
        call!("kernel32.dll", "GetExitCodeProcess", (self.process.raw() => Handle, &mut code => *mut u32) -> i32);
        {
            let mut state = self.state();
            state.child_gone = true;
            // What it left behind has five seconds of its own.
            state.end_within(CLOSING);
            let child = how_it_ended(self.pid as u32, code, state.ended_by);
            state.ring.set_child(child);
        }
        let keeper = Arc::clone(self);
        start_thread(move || keeper.console.close());
    }

    fn type_input(&self) {
        loop {
            let (bytes, counted) = {
                let mut state = self.state();
                while state.keys.is_empty() && state.held.is_empty() && state.output_open {
                    state = self
                        .typing
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                if !state.output_open {
                    return;
                }
                if state.keys.is_empty() {
                    (state.held.whole(WRITE_CHUNK), true)
                } else {
                    (std::mem::take(&mut state.keys), false)
                }
            };
            let mut n = 0u32;
            let ok = call!("kernel32.dll", "WriteFile",
                (self.input.raw() => Handle, bytes.as_ptr() => *const u8, bytes.len() as u32 => u32, &mut n => *mut u32,
                 0 => usize) -> i32);
            let mut state = self.state();
            // Meanwhile the output may have ended, and what was held was given up.
            if !counted || !state.output_open {
                continue;
            }
            let said = if ok == 0 {
                state.held.give_up()
            } else {
                state.held.advance(n as usize)
            };
            state.say_taken(said);
        }
    }

    /// Listens to the daemon, and for the next one.
    fn serve(self: &Arc<Self>, listener: &Listener, wakes: &UnixStream) {
        loop {
            let mut fds = [
                pollfd(listener.as_raw_fd(), c::POLLIN),
                pollfd(wakes.as_raw_fd(), c::POLLIN),
                pollfd(-1, 0),
            ];
            {
                let state = self.state();
                if let Some(daemon) = &state.daemon {
                    let mut want = 0;
                    if state.held.len() < wire::INPUT_ROOM {
                        want |= c::POLLIN;
                    }
                    if !daemon.outbox.is_empty() {
                        want |= c::POLLOUT;
                    }
                    if want != 0 {
                        fds[2] = pollfd(daemon.stream.as_raw_fd(), want);
                    }
                }
            }
            // Only this thread closes the daemon's socket while the session runs.
            // SAFETY: the array is valid for its length.
            if unsafe { c::poll(fds.as_mut_ptr(), fds.len() as c::nfds_t, -1) } < 0 {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            if fds[1].revents != 0 {
                let mut wakes = wakes;
                let _ = wakes.read(&mut [0u8; 64]);
            }
            if fds[0].revents != 0 {
                self.accept(listener);
            }
            if fds[2].revents != 0 {
                let has_room = {
                    let mut state = self.state();
                    if let Some(daemon) = &mut state.daemon
                        && !daemon.outbox.is_empty()
                    {
                        daemon.write();
                    }
                    state.held.len() < wire::INPUT_ROOM
                };
                if has_room {
                    self.hear_daemon();
                }
            }
        }
    }

    fn accept(self: &Arc<Self>, listener: &Listener) {
        // The newest connection is the daemon: an older one belongs to a daemon that restarted or died.
        while let Ok(stream) = listener.accept() {
            if !crate::sys::user::is_ours(&stream) || stream.set_nonblocking(true).is_err() {
                continue;
            }
            // It told somebody that what it sent here was typed.
            for _ in 0..LAST_READS {
                if !self.hear_daemon() {
                    break;
                }
            }
            let mut state = self.state();
            state.daemon = Some(Daemon {
                stream,
                inbox: Inbox::default(),
                outbox: Vec::new(),
                deaf: false,
            });
            let held = state.held.greet();
            state.say(to_daemon::HOLDS, &held.to_le_bytes());
            if !state.resume_token.is_empty() {
                let token = state.resume_token.clone();
                state.say(to_daemon::RESUME_TOKEN, &token);
            }
        }
    }

    /// Reads once from the daemon and does what it says. False if there was nothing.
    fn hear_daemon(self: &Arc<Self>) -> bool {
        let mut then = Vec::new();
        {
            let mut state = self.state();
            let Some(daemon) = &mut state.daemon else {
                return false;
            };
            let mut buf = [0u8; 16 << 10];
            match daemon.stream.read(&mut buf) {
                Ok(n) if n > 0 => daemon.inbox.receive(&buf[..n]),
                Err(e) if is_for_later(&e) => return false,
                _ => {
                    state.daemon = None;
                    return false;
                }
            }
            let mut inbox = std::mem::take(&mut daemon.inbox);
            loop {
                match inbox.next() {
                    Parsed::Frame { kind, payload, .. } => then.push(state.obey(kind, payload)),
                    Parsed::NeedMore => break,
                    Parsed::TooLarge => {
                        state.daemon = None;
                        return false;
                    }
                }
            }
            if let Some(daemon) = &mut state.daemon {
                daemon.inbox = inbox;
            }
        }
        self.typing.notify_all();
        for it in then {
            match it {
                Then::Nothing => {}
                Then::Resize(cols, rows) => self.console.resize(cols, rows),
                // On some versions this takes until the programs are gone, and a KILL may be on its way.
                Then::End { all: false } => {
                    let keeper = Arc::clone(self);
                    start_thread(move || keeper.console.close());
                }
                Then::End { all: true } => {
                    self.ending.notify_all();
                    call!("kernel32.dll", "TerminateJobObject", (self.job.raw() => Handle, 1 => u32) -> i32);
                }
            }
        }
        true
    }
}

impl State {
    fn obey(&mut self, kind: u8, payload: &[u8]) -> Then {
        match wire::order(kind, payload) {
            Some(Order::Input(bytes)) if self.output_open => self.held.push(bytes),
            Some(Order::Input(bytes)) => {
                let said = self.held.gone(bytes.len());
                self.say_taken(said);
            }
            // A pseudoconsole has no size in pixels, and the one in cells comes after it.
            Some(Order::Size {
                cells,
                pixels: None,
            }) if cells != self.size => {
                self.size = cells;
                return Then::Resize(cells.0, cells.1);
            }
            Some(Order::Signal(signal)) => return self.signal(signal),
            _ => {}
        }
        Then::Nothing
    }

    /// Windows has no signals. What each stands for:
    ///
    /// - INT and QUIT are Ctrl-C and Ctrl-Break, typed. A program that reads its keys itself gets them as keys.
    /// - TERM and HUP close the console. Each program in it is told so and is ended if it doesn't go within 5 seconds.
    /// - KILL ends all that the session started, also what had left the console.
    fn signal(&mut self, signal: i32) -> Then {
        /// Pressed and let go, as the console's own protocol for keys has them. It has no other name for Break.
        const CTRL_BREAK: &[u8] = b"\x1b[3;70;0;1;8;1_\x1b[3;70;0;0;8;1_";
        if self.child_gone {
            // What it left behind may still hold the console.
            if signal == c::SIGKILL {
                self.end_within(KILLING);
                return Then::End { all: true };
            }
            return Then::Nothing;
        }
        match signal {
            c::SIGINT => self.keys.push(3),
            c::SIGQUIT => self.keys.extend_from_slice(CTRL_BREAK),
            c::SIGTERM | c::SIGHUP => {
                self.ended_by.get_or_insert(signal);
                return Then::End { all: false };
            }
            c::SIGKILL => {
                self.ended_by = Some(signal);
                self.end_within(KILLING);
                return Then::End { all: true };
            }
            _ => {}
        }
        Then::Nothing
    }

    /// Only ever sooner.
    fn end_within(&mut self, time: Duration) {
        let until = Instant::now() + time;
        self.patience = Some(self.patience.map_or(until, |it| it.min(until)));
    }

    /// Whether there is a daemon that hasn't had everything for a while. See `keeper.rs`.
    fn is_outrun(&self) -> bool {
        let quarter = self.ring.layout().ring_bytes as u64 / 4;
        self.daemon.is_some() && self.ring.head() - self.daemon_had > quarter
    }

    fn say_taken(&mut self, said: Option<u32>) {
        if let Some(taken) = said {
            self.say(to_daemon::TAKEN, &taken.to_le_bytes());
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
        // Whoever waits for the daemon doesn't wait for room yet. A full pipe already holds a wake-up.
        if !daemon.outbox.is_empty() {
            let _ = self.wake.write(b"!");
        }
    }
}

/// Windows counts the whole stack of a thread as used memory, and there is a keeper for each session.
fn start_thread(work: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
    const STACK: usize = 256 << 10;
    match std::thread::Builder::new().stack_size(STACK).spawn(work) {
        Ok(thread) => thread,
        Err(why) => panic!("no thread for the keeper: {why}"),
    }
}

/// What the ring says of a program that ended with `code`. Windows has only a number, but the one for a console that was
/// closed, or a Ctrl-C that nobody handled, is known.
fn how_it_ended(pid: u32, code: u32, ended_by: Option<i32>) -> ChildState {
    const CONTROL_C_EXIT: u32 = 0xC000_013A;
    let signal = match ended_by {
        Some(c::SIGKILL) => Some(c::SIGKILL),
        by if code == CONTROL_C_EXIT => Some(by.unwrap_or(c::SIGINT)),
        _ => None,
    };
    match signal {
        Some(signal) => ChildState::Signaled { pid, signal },
        None => ChildState::Exited {
            pid,
            code: code.cast_signed(),
        },
    }
}

fn pollfd(fd: i32, events: std::ffi::c_short) -> c::pollfd {
    c::pollfd {
        fd,
        events,
        revents: 0,
    }
}
