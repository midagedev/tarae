//! One session as the daemon holds it: the ring it reads, the screen it derives, and what it tells callers.
//!
//! Nothing here is the session itself. The keeper and its ring are; this is a view that can be dropped and
//! rebuilt at any time, which is what lets the daemon crash or be upgraded under running programs.

use std::cell::Cell;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tarae_vt::lists::{self, Grow};

use tarae_ring::{Backing, ChildState, Lapped, Modes as LatchedModes, Reader};
use tarae_vt::{
    BlockedKind, Effect, Modes, MouseMode, SessionState, SnapshotOpts, StatusSource, TaskState,
    TaskStatus, Terminal, TextOpts,
};

use crate::behind::Behind;
use crate::host::Host;
use crate::json::Value;
use crate::kept::{Has, Helpers, Left, Written};
use crate::link::{Heard, Link};
use crate::loan::{self, Follower, Loan, Size};
use crate::resume::Resume;
use crate::sys::{self, proc::Processes};
use crate::wire::Spec;

const SCROLLBACK_LINES: usize = 10_000;
/// A console of Windows draws its screen anew after each change of size, from the first row. What came back from the scrollback
/// would be under that. Whoever attaches is told, as its terminal has to do the same.
pub(crate) const SCROLLBACK_STAYS: bool = cfg!(feature = "windows");
/// The most columns, and the most lines on the screen, that a terminal has. The console of Windows ends with its program at a
/// size far beyond a screen, and the cells of one would take gigabytes here.
pub const MOST_CELLS: u16 = 1000;
/// How many lines above the screen a checkpoint carries: the first of these that fits, and the screen alone if none
/// does.
const CHECKPOINT_HISTORY: [usize; 6] = [2_000, 1_000, 500, 250, 125, 0];
/// How many bytes of pictures an attaching client gets, the newest first. As base64 they are a third more.
pub const CLIENT_IMAGES: usize = 16 << 20;
/// The same for a checkpoint, which has half a megabyte for everything.
const CHECKPOINT_IMAGES: usize = 192 << 10;
/// And of links, for each screen. They go before any line does.
const CHECKPOINT_LINKS: usize = 64 << 10;

/// A program that ends this shortly before its session ended because of that, as at a shutdown.
const LEAVES_WITH_ITS_TERMINAL: Duration = Duration::from_secs(2);

pub struct Session {
    pub id: String,
    label: Mutex<Option<String>>,
    pub dir: PathBuf,
    pub backing: Backing,
    pub spec: Spec,
    reader: Reader,
    behind: Mutex<Behind>,
    state: Mutex<State>,
    /// Held only while waiting for `state`, by everyone who takes it.
    turn: Mutex<()>,
    /// What those who follow the output have to know, so that they don't wait for the screen of a busy program.
    fed: Mutex<Fed>,
    /// Signalled whenever that changed.
    arrived: Condvar,
    /// Signalled whenever the screen, the status or the life of the session changed.
    changed: Condvar,
    /// Its bell is the same for whoever follows all sessions.
    host: Arc<Host>,
    keeper: Arc<Link>,
    epoch: Instant,
    /// People attached right now.
    pub attached: AtomicUsize,
    viewers: Mutex<Viewers>,
    loan: Mutex<Loan>,
    /// When somebody last used it in a window, in milliseconds since 1970. 0 is never, as far as this daemon knows.
    used: AtomicU64,
    resume: Mutex<Resume>,
}

/// What a client says about how it draws. Programs are told that pictures work only by its word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// It draws pictures: kitty's, sixel and iTerm2's.
    pub images: bool,
    /// The size of a cell in pixels.
    pub cell: Option<(u16, u16)>,
}

/// The clients that type and give the session its size.
#[derive(Default)]
struct Viewers {
    here: Vec<(u64, View)>,
    next: u64,
    /// What holds for the program. Once all have left it stays, as the program was told so.
    now: View,
}

impl Viewers {
    fn settle(&mut self) {
        if let Some((_, last)) = self.here.last() {
            self.now = View {
                images: self.here.iter().all(|(_, view)| view.images),
                cell: last.cell,
            };
        }
    }
}

#[derive(Clone, Copy)]
struct Fed {
    /// `State::pos` and `State::ended`.
    pos: u64,
    ended: bool,
}

struct State {
    term: Terminal,
    /// As it was before the size was lent, and since when that is, for as long as the program can have missed it.
    before: Option<(Terminal, Instant)>,
    /// Ring position the terminal has been fed up to.
    pos: u64,
    /// Positions below this were replayed history: nothing in them may be answered.
    live_from: u64,
    /// Bumped on every feed, so a waiter can tell "new output" from a spurious wake-up.
    output_seq: u64,
    last_output: Instant,
    /// When the program was last given something.
    last_input: Instant,
    /// When something it had started was last seen running.
    last_busy: Cell<Instant>,
    /// True when the ring had already dropped bytes the screen would have needed.
    partial: bool,
    /// Lines above the screen may have been there that the terminal model no longer has.
    history_cut: bool,
    /// The keeper said the program is gone, or the keeper itself is.
    ended: bool,
    /// Descendants that were alive before a prompt was submitted.
    helpers: Helpers,
    /// Counts what was put into the program, from anyone.
    inputs: u64,
    /// Counts what the daemon was told about the session: reports and labels.
    told: u64,
    last_checkpoint: u64,
    draft: Written,
    /// When a person last typed at the program.
    last_typed: Option<Instant>,
    /// Whether the terminal is dark, as the program heard it last or could have asked. `None` if nobody has said it.
    heard_dark: Option<bool>,
}

impl State {
    /// For how long nothing has shown that the program is at work. A child's end is such a sign: what the program makes of
    /// it is still to come, though its last output may be long ago. So is being given something.
    fn quiet_ms(&self) -> u64 {
        let last = self.last_output.max(self.last_input);
        last.max(self.last_busy.get()).elapsed().as_millis() as u64
    }
}

/// What a caller is told about a session's state, and how tarae knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// `working`, `idle`, `done`, `blocked`, `error`, `quiet`, `exited` or `lost`.
    pub state: &'static str,
    /// `reported`, `osc7501`, `osc133`, `children`, `output` or `keeper`.
    pub source: &'static str,
    pub blocked_kind: Option<&'static str>,
    /// What the program said along with its state: for `blocked`, what it asks.
    pub message: Option<String>,
    /// Tasks under the program that it says are running or waiting, such as background commands and subagents.
    pub tasks: usize,
    /// Descendants of the program that the last submit, or the program's start-up, cannot account for.
    pub busy_children: usize,
    /// How long ago the last sign of work was: output, something it started still running, or something typed.
    pub quiet_ms: u64,
    /// A paste will be taken as a paste, and nothing says the program is in the middle of a turn or at a
    /// question, where an Enter would pick an answer.
    pub ready: bool,
    pub bracketed_paste: bool,
    /// An attached person has typed something and not sent it.
    pub draft: Has,
    /// Whether `busy_children` leaves out only those that were seen to be the program's helpers, or none at all.
    pub helpers_known: bool,
    pub child: ChildState,
}

impl Status {
    /// The source is the program's own word, not an inference.
    pub fn is_stated(&self) -> bool {
        matches!(self.source, "reported" | "osc7501" | "osc133")
    }

    /// The program is not in the middle of a turn: it says so, or it has been quiet for `quiet` with nothing
    /// it started still running.
    pub fn is_settled(&self, quiet: Duration) -> bool {
        match self.state {
            "working" => false,
            "quiet" => self.quiet_ms >= quiet.as_millis() as u64,
            _ => true,
        }
    }
}

impl State {
    /// A key pressed at a permission prompt picks an answer; it is not the start of a message.
    fn person_typed(&mut self, bytes: &[u8]) {
        if self.term.status().state == SessionState::Blocked {
            self.draft.answered(bytes);
        } else {
            self.draft.typed(bytes);
        }
    }
}

impl Session {
    /// Attaches to a session whose keeper has just been started by this daemon: everything in the ring is live.
    pub fn adopt_new(
        id: String,
        label: Option<String>,
        dir: PathBuf,
        spec: Spec,
        host: Arc<Host>,
        resume_token: Option<String>,
    ) -> io::Result<Arc<Session>> {
        Self::open(id, label, dir, spec, host, None, resume_token)
    }

    /// Attaches to a session found on disk after a daemon start: what the ring already holds is history.
    pub fn recover(
        id: String,
        label: Option<String>,
        dir: PathBuf,
        spec: Spec,
        host: Arc<Host>,
        left: Left,
    ) -> io::Result<Arc<Session>> {
        Self::open(id, label, dir, spec, host, Some(left), None)
    }

    fn open(
        id: String,
        label: Option<String>,
        dir: PathBuf,
        spec: Spec,
        host: Arc<Host>,
        left: Option<Left>,
        resume_token: Option<String>,
    ) -> io::Result<Arc<Session>> {
        let backing = if spec.ring_is_file {
            Backing::File {
                path: spec.ring.clone().into(),
            }
        } else {
            Backing::Shm {
                name: spec.ring.to_string_lossy().into_owned(),
            }
        };
        let fresh = left.is_none();
        let reader = Reader::open(&backing)?;
        let keeper = Link::new(UnixStream::connect(&spec.socket).ok())?;

        let view = read_view(&dir).unwrap_or_default();
        let colors = *host.colors();
        let new_term = |cols, rows| {
            let mut term = Terminal::new(cols, rows, SCROLLBACK_LINES);
            term.set_scrollback_stays(SCROLLBACK_STAYS);
            term.set_images(view.images);
            term.set_cell_size(view.cell);
            term.set_default_colors(colors.unwrap_or_default());
            term
        };
        let mut term = new_term(spec.cols, spec.rows);
        let head = reader.head();
        let oldest = reader.oldest();
        let (mut pos, mut partial, mut history_cut) = (0, false, false);
        let mut last_checkpoint = None;
        if !fresh {
            let checkpoints = reader.read_checkpoints();
            let usable = |at: u64| at >= oldest && at <= head;
            let mut found = checkpoints.iter().filter_map(|(at, payload)| {
                usable(*at).then_some((*at, decode_checkpoint(payload)?))
            });
            let newest = found.next();
            // Both have the same number of lines, so the one before the newest brings back more: what was written since.
            // Not if that is about to be overwritten, nor if the size changed in between, which the ring doesn't say.
            let earlier = found.next().filter(|(at, (cols, rows, _))| {
                *at >= oldest + spec.ring_bytes / 4
                    && newest.is_some_and(|(_, newest)| (newest.0, newest.1) == (*cols, *rows))
            });
            last_checkpoint = newest.map(|(at, _)| at);
            match earlier.or(newest) {
                Some((at, (cols, rows, snapshot))) => {
                    term = new_term(cols, rows);
                    term.feed(snapshot, false, 0);
                    pos = at;
                    // As many lines above the screen as one could have: there may have been more.
                    history_cut = !term.modes().alt_screen
                        && CHECKPOINT_HISTORY.contains(&term.history_len());
                }
                _ if oldest > 0 => {
                    // Bytes the screen was built from are gone and nothing summarises them. Say so rather
                    // than present whatever the tail happens to paint as the screen.
                    pos = oldest;
                    partial = true;
                    history_cut = true;
                }
                _ => {}
            }
        }
        if !fresh && let Some(status) = read_report(&dir) {
            term.report(Some(status));
        }
        let (mut draft, helpers) = match left {
            None => (Written::none(), Helpers::none()),
            Some(left) => {
                let now = || descendants(&reader, &Processes::now());
                (Written::read(&dir, left), Helpers::read(&dir, left, now))
            }
        };
        draft.keep(&dir);
        helpers.keep(&dir);
        let session = Arc::new(Session {
            id,
            label: Mutex::new(label),
            resume: Mutex::new(Resume::open(dir.clone(), resume_token)),
            loan: Mutex::new(Loan::read(&dir)),
            used: AtomicU64::new(0),
            dir,
            backing,
            spec,
            reader,
            behind: Mutex::default(),
            state: Mutex::new(State {
                term,
                before: None,
                pos,
                live_from: if fresh { 0 } else { head },
                output_seq: 0,
                last_output: Instant::now(),
                last_input: Instant::now(),
                last_busy: Cell::new(Instant::now()),
                partial,
                history_cut,
                ended: false,
                helpers,
                inputs: 0,
                told: 0,
                last_checkpoint: last_checkpoint.unwrap_or(pos),
                draft,
                last_typed: None,
                heard_dark: colors.and_then(|colors| colors.dark),
            }),
            turn: Mutex::new(()),
            fed: Mutex::new(Fed { pos, ended: false }),
            arrived: Condvar::new(),
            changed: Condvar::new(),
            host,
            keeper,
            epoch: Instant::now(),
            attached: AtomicUsize::new(0),
            viewers: Mutex::new(Viewers {
                now: view,
                ..Viewers::default()
            }),
        });
        let pump = Arc::clone(&session);
        sys::thread(&format!("session-{}", session.id)).spawn(move || pump.pump())?;
        // The guest of the daemon before this one may come back, and nobody else would return its size.
        session.return_size_later();
        Ok(session)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A mutex promises no turns, and the thread that follows the ring wants this one again as soon as it lets
        // go: with Rattle's, callers waited half a second behind a program that writes without pause. Whoever has
        // the turn is the next to have the state.
        let _turn = self
            .turn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A panic while holding the lock leaves a screen that is at worst stale; serving it beats taking the
        // whole daemon down with every later caller.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// For the thread that follows the ring. Somebody else may have the screen for longer than the ring lasts: a picture with
    /// all its history takes milliseconds. So the ring is emptied while this waits.
    fn lock_to_draw(&self, buf: &mut [u8]) -> MutexGuard<'_, State> {
        let pos = self.fed().pos;
        let mut turn = None;
        // If others are always faster, at last like everybody else.
        for _ in 0..200 {
            self.behind()
                .keep_up(&self.reader, self.spec.ring_bytes, pos, buf);
            if turn.is_none() {
                turn = free(self.turn.try_lock());
            }
            if turn.is_some()
                && let Some(state) = free(self.state.try_lock())
            {
                return state;
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        drop(turn);
        self.lock()
    }

    fn fed(&self) -> MutexGuard<'_, Fed> {
        self.fed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Tells whoever waits for the screen, the status or the life of the session.
    fn has_changed(&self) {
        self.changed.notify_all();
        self.host.bell.ring();
    }

    /// Follows the ring for the life of the session.
    fn pump(self: Arc<Self>) {
        let mut ears = self.keeper.ears();
        let mut buf = vec![0u8; 64 << 10];
        loop {
            self.drain(&mut buf);
            self.look_after_resume();
            let Some(ears) = &mut ears else { break };
            self.reader.set_waiting(true);
            if self.reader.head() != self.lock().pos {
                continue;
            }
            match ears.listen() {
                Heard::Gone => break,
                Heard::ResumeToken(token) => self.resume().learn(token, self.program()),
                Heard::Something | Heard::Nothing => {}
            }
        }
        // The keeper is gone or said the program is; whatever reached the ring last is still to be read.
        self.drain(&mut buf);
        self.keeper.close();
        self.lock().ended = true;
        self.fed().ended = true;
        self.arrived.notify_all();
        self.has_changed();
    }

    fn resume(&self) -> MutexGuard<'_, Resume> {
        self.resume
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The session's own program, also once it has ended.
    fn program(&self) -> Option<i32> {
        match self.reader.child() {
            ChildState::Running { pid }
            | ChildState::Exited { pid, .. }
            | ChildState::Signaled { pid, .. } => Some(pid as i32),
            ChildState::NotStarted => None,
        }
    }

    /// Lets go of the command of a program that ended in a session that goes on. Such an end is seen when something is
    /// written after it, as a shell does, or when somebody asks.
    fn look_after_resume(self: &Arc<Self>) {
        if !self.resume().is_leaving(self.program()) {
            return;
        }
        let session = Arc::clone(self);
        let waits = sys::thread("resume").spawn(move || {
            let goes_on = !session.wait_ended(LEAVES_WITH_ITS_TERMINAL);
            session.resume().left(goes_on);
        });
        if waits.is_err() {
            self.resume().left(false);
        }
    }

    /// The command that brings the program back, as it said itself. See `resume.rs`.
    pub fn resumes_with(self: &Arc<Self>) -> Value {
        self.look_after_resume();
        self.resume().told()
    }

    fn behind(&self) -> MutexGuard<'_, Behind> {
        self.behind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The program's output from `pos` on, if it is still somewhere.
    fn read_at(&self, pos: u64, buf: &mut [u8]) -> Result<usize, Lapped> {
        let ring = self.reader.read_at(pos, buf);
        ring.or_else(|lapped| self.behind().read_at(pos, buf).ok_or(lapped))
    }

    fn drain(&self, buf: &mut [u8]) {
        loop {
            let mut state = self.lock_to_draw(buf);
            match self.read_at(state.pos, buf) {
                Ok(0) => {
                    self.checkpoint(&mut state);
                    return;
                }
                Ok(n) => self.feed(&mut state, &buf[..n]),
                Err(lapped) => {
                    // The program outran this reader by a whole ring. The screen is now a guess until the
                    // program repaints; the modes are not, the keeper latches those. Go on from the middle of the
                    // ring: the oldest byte is overwritten before it can be read, and the next oldest too, for as
                    // long as the program writes.
                    let middle = self.reader.head().saturating_sub(self.spec.ring_bytes / 2);
                    state.pos = middle.max(lapped.oldest);
                    state.partial = true;
                    state.history_cut = true;
                    self.fed().pos = state.pos;
                    self.arrived.notify_all();
                }
            }
        }
    }

    fn feed(&self, state: &mut State, bytes: &[u8]) {
        let end = state.pos + bytes.len() as u64;
        let live = state.pos >= state.live_from;
        let now = self.epoch.elapsed().as_millis() as u64;
        let was_ready = state.term.modes().bracketed_paste;
        let history = state.term.history_len();
        let effects = state.term.feed(bytes, live, now);
        // What it had begun to write is no sign that it has looked at its size. Only on the alternate screen, as programs there
        // draw it whole if they did look: a shell draws its line, for as many rows as that had in the other width.
        let still = state.before.take().filter(|(kept, since)| {
            kept.modes().alt_screen && since.elapsed() < loan::UNSEEN_AT_MOST
        });
        state.before = still.map(|(mut kept, since)| {
            drop(kept.feed(bytes, false, now));
            (kept, since)
        });
        if !state.term.modes().alt_screen {
            let kept = state.term.history_len();
            if kept >= SCROLLBACK_LINES {
                state.history_cut = true;
            } else if kept == 0 && history > 0 {
                // The program cleared it, so nothing is missing.
                state.history_cut = false;
            }
        }
        state.pos = end;
        self.fed().pos = end;
        self.arrived.notify_all();
        state.output_seq += 1;
        state.last_output = Instant::now();

        let mut replies = Vec::new();
        for effect in effects {
            match effect {
                Effect::Reply(bytes) => replies.extend_from_slice(&bytes),
                Effect::Resume(body) => self.resume().hear(body, self.program()),
                _ => {}
            }
        }
        // A reply is typed into the program. Claim the stretch of output first, so that whatever happens next
        // (a crash here, a second daemon) nobody answers the same question again.
        if !replies.is_empty() && end > self.reader.answered() {
            self.reader.advance_answered(end);
            let _ = self.keeper.input(&replies);
        }
        if !was_ready && state.term.modes().bracketed_paste && state.helpers.pids.is_none() {
            // The program just finished starting up: what runs under it now are its helpers.
            state.helpers.are(self.descendant_pids(), &self.dir);
        }
        self.has_changed();
    }

    fn checkpoint(&self, state: &mut State) {
        let step = (self.spec.ring_bytes / 2).max(1);
        // A snapshot taken in the middle of an escape sequence would be followed, on replay, by the rest of
        // that sequence as text. The next quiet moment is soon enough.
        if state.pos.saturating_sub(state.last_checkpoint) < step || state.term.mid_sequence() {
            return;
        }
        let (cols, rows) = state.term.size();
        let room = self.spec.checkpoint_bytes as usize;
        // With its pictures, if there are any and that fits, and otherwise without.
        let pictures = state.term.has_images();
        let with_them = pictures.then_some((CHECKPOINT_HISTORY[0], CHECKPOINT_IMAGES));
        let without = CHECKPOINT_HISTORY.into_iter().map(|lines| (lines, 0));
        // Lines and bytes of the last one that was too large.
        let mut refused: Option<(usize, usize)> = None;
        // A daemon that comes back must still know the program is at a question.
        let status = state.term.status().replay();
        for (history_lines, images) in with_them.into_iter().chain(without) {
            // Not made only to be refused as well: making one takes milliseconds that the program's output waits.
            let expected = refused.map_or(0, |(lines, bytes)| bytes / lines * history_lines);
            if history_lines > 0 && expected > room {
                continue;
            }
            let mut payload = Vec::new();
            payload.extend_from_slice(&cols.to_le_bytes());
            payload.extend_from_slice(&rows.to_le_bytes());
            let opts = SnapshotOpts { history_lines };
            let left = room.saturating_sub(payload.len() + status.len());
            let snapshot = state
                .term
                .snapshot_within(opts, images, CHECKPOINT_LINKS, left);
            payload.extend_from_slice(&snapshot);
            payload.extend_from_slice(&status);
            if self.reader.write_checkpoint(state.pos, &payload).is_ok() {
                break;
            }
            // How large it was because of its pictures says nothing about the lines.
            if images == 0 {
                refused = Some((history_lines.max(1), payload.len()));
            }
        }
        state.last_checkpoint = state.pos;
        sys::release_kept();
    }

    fn descendant_pids(&self) -> Vec<i32> {
        self.pids_among(&Processes::now())
    }

    fn pids_among(&self, processes: &Processes) -> Vec<i32> {
        descendants(&self.reader, processes)
    }

    fn status_of(&self, state: &State) -> Status {
        self.status_among(state, &mut None, true)
    }

    /// `processes` is read here if that is needed and nobody has yet. Without `count`, the children are looked at only if
    /// they decide the state, which they don't when the program states it.
    fn status_among(
        &self,
        state: &State,
        processes: &mut Option<Processes>,
        count: bool,
    ) -> Status {
        let child = self.reader.child();
        let bracketed_paste = self.reader.modes().contains(LatchedModes::BRACKETED_PASTE);
        let mut status = Status {
            state: "quiet",
            source: "output",
            blocked_kind: None,
            message: None,
            tasks: 0,
            busy_children: 0,
            quiet_ms: 0,
            ready: false,
            bracketed_paste,
            draft: state.draft.has(),
            helpers_known: state.helpers.are_known,
            child,
        };
        if !matches!(child, ChildState::Running { .. }) || state.ended {
            let lost = matches!(child, ChildState::Running { .. } | ChildState::NotStarted);
            status.quiet_ms = state.quiet_ms();
            status.state = if lost { "lost" } else { "exited" };
            status.source = "keeper";
            return status;
        }
        let said = state.term.status();
        let stated = said.source != StatusSource::None && said.state != SessionState::Unknown;
        if count || !stated {
            let running = self.pids_among(processes.get_or_insert_with(Processes::now));
            status.busy_children = running
                .iter()
                .filter(|pid| !state.helpers.has(**pid))
                .count();
            if status.busy_children > 0 {
                state.last_busy.set(Instant::now());
            }
            status.helpers_known |= !running.iter().any(|pid| state.helpers.has(*pid));
        }
        status.quiet_ms = state.quiet_ms();
        if stated {
            status.source = match said.source {
                StatusSource::Reported => "reported",
                StatusSource::Osc7501 => "osc7501",
                _ => "osc133",
            };
            status.state = match said.state {
                SessionState::Working => "working",
                SessionState::Done => "done",
                SessionState::Blocked => "blocked",
                SessionState::Error => "error",
                _ => "idle",
            };
            status.blocked_kind = said.blocked_kind.map(|k| k.as_str());
            status.message = said.message;
            let busy = |t: &TaskStatus| matches!(t.state, TaskState::Working | TaskState::Blocked);
            let under = said.tasks.iter().filter(|(id, _)| !id.is_empty());
            status.tasks = under.filter(|(_, task)| busy(task)).count();
        } else if status.busy_children > 0 {
            status.state = "working";
            status.source = "children";
        }
        status.ready = bracketed_paste && !matches!(status.state, "working" | "blocked");
        status
    }

    pub fn status(&self) -> Status {
        self.status_of(&self.lock())
    }

    /// The same for one of several sessions. They share `processes`, which is to be `None` for the first.
    pub fn status_with(&self, processes: &mut Option<Processes>) -> Status {
        self.status_among(&self.lock(), processes, true)
    }

    /// Without `busy_children` if the program states its state, as then nothing has to be asked of the system.
    pub fn state_with(&self, processes: &mut Option<Processes>) -> Status {
        self.status_among(&self.lock(), processes, false)
    }

    pub fn is_ended(&self) -> bool {
        self.lock().ended
    }

    pub fn head(&self) -> u64 {
        self.reader.head()
    }

    pub fn screen(&self, history_lines: usize) -> Screen {
        let state = self.lock();
        let (cols, rows) = state.term.size();
        let alt_screen = state.term.modes().alt_screen;
        Screen {
            text: state.term.text(TextOpts {
                history_lines,
                unwrap: false,
            }),
            cols,
            rows,
            cursor: state.term.cursor(),
            title: state.term.title().to_owned(),
            history: state.term.history_len().min(history_lines),
            history_complete: alt_screen || !state.history_cut,
            partial: state.partial,
        }
    }

    fn has_input(&self) {
        let mut state = self.lock();
        state.inputs += 1;
        state.last_input = Instant::now();
    }

    /// Types raw bytes at the program: all of them or, with the error `WouldBlock`, none.
    pub fn input(&self, bytes: &[u8]) -> io::Result<()> {
        let stuck = self.keeper.is_backed_up();
        self.has_input();
        self.host.bell.ring();
        self.keeper.input(bytes)?;
        if !stuck {
            // What the keeper has outlives this daemon. It takes it at once, unless it is an old one whose program
            // doesn't read.
            self.keeper.hand_over(Duration::from_millis(500));
        }
        Ok(())
    }

    /// Types what an attached person's terminal sent, and remembers whether it leaves a draft behind.
    ///
    /// A person's paste comes in pieces and can't be refused halfway, so this waits for room until `left` says that the
    /// person is gone.
    pub fn typed_by_person(&self, bytes: &[u8], left: impl Fn() -> bool) -> io::Result<()> {
        {
            let mut state = self.lock();
            // A terminal around `tarae attach` says by itself when it turns dark or light. If the daemon has said the same
            // already, the program doesn't get it twice.
            if let Some(dark) = tarae_vt::dark_in_report(bytes)
                && state.heard_dark.replace(dark) == Some(dark)
            {
                return Ok(());
            }
            self.person_typed(&mut state, bytes);
        }
        self.has_input();
        self.host.bell.ring();
        loop {
            match self.keeper.input(bytes) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && !left() => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                done => {
                    if done.is_ok() {
                        self.keep_draft();
                    }
                    return done;
                }
            }
        }
    }

    /// That there is a draft is written down before the program gets it, and that there is none any more only after that, see
    /// `Written::keep`: whenever this daemon dies, what the next one reads is no wrong no.
    fn person_typed(&self, state: &mut State, bytes: &[u8]) {
        state.person_typed(bytes);
        if state.draft.has() == Has::Something {
            state.draft.keep(&self.dir);
        }
    }

    pub fn is_typed_at_now(&self) {
        self.lock().last_typed = Some(Instant::now());
    }

    /// Whether a person has typed here so lately that they may still be at it.
    pub fn is_typed_at(&self, within: Duration) -> bool {
        let last = self.lock().last_typed;
        last.is_some_and(|last| last.elapsed() < within)
    }

    /// What the daemon before this one knew and couldn't leave behind. See `Written::told`.
    pub fn recall(&self, draft: Option<bool>, are_helpers: bool) {
        let mut state = self.lock();
        if let Some(draft) = draft {
            state.draft.told(draft);
            state.draft.keep(&self.dir);
        }
        if are_helpers {
            state.helpers.told(&self.dir);
        }
        drop(state);
        self.has_changed();
    }

    /// Not while there is something that the keeper hasn't taken: an Enter among it would be lost with this daemon.
    fn keep_draft(&self) {
        if !self.keeper.is_backed_up() {
            self.lock().draft.keep(&self.dir);
        }
    }

    /// Waits a moment for the keeper to have all that was typed, and says whether it does.
    pub fn hand_over(&self, patience: Duration) -> bool {
        self.keeper.hand_over(patience);
        self.keep_draft();
        !self.keeper.is_backed_up()
    }

    /// Bytes that a person typed elsewhere than in a terminal that is attached. See `input`.
    pub fn input_of_person(&self, bytes: &[u8]) -> io::Result<()> {
        self.is_typed_at_now();
        self.person_typed(&mut self.lock(), bytes);
        self.input(bytes)?;
        self.keep_draft();
        Ok(())
    }

    pub fn draft(&self) -> Has {
        self.lock().draft.has()
    }

    /// What paints the current screen, with up to `history_lines` of what scrolled off it, and with up to
    /// `image_bytes` of its pictures, the newest first.
    pub fn picture(&self, history_lines: usize, image_bytes: usize) -> Picture {
        let image_bytes = image_bytes.min(CLIENT_IMAGES);
        let take = |state: &State| {
            let (cols, rows) = state.term.size();
            let opts = SnapshotOpts { history_lines };
            Picture {
                bytes: state.term.snapshot_with_images(opts, image_bytes),
                cols,
                rows,
                pos: state.pos,
            }
        };
        // Taken inside an escape sequence, the picture would be followed by the rest of it as text. Programs
        // write sequences whole, so the next few bytes end it.
        let whole =
            |state: &State| (state.ended || !state.term.mid_sequence()).then(|| take(state));
        let deadline = Instant::now() + Duration::from_millis(200);
        self.until(deadline, Duration::from_millis(20), whole)
            .unwrap_or_else(|| take(&self.lock()))
    }

    /// Reads the program's output from `pos` on. Waits for some until `left`; whoever sets that calls `nudge` after it.
    pub fn follow(&self, pos: u64, buf: &mut [u8], stop: impl Fn() -> bool) -> Follow {
        let mut fed = self.fed();
        while fed.pos <= pos && !fed.ended && !stop() {
            fed = self
                .arrived
                .wait(fed)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        let Fed { pos: end, ended } = *fed;
        drop(fed);
        if end <= pos {
            return if ended {
                Follow::Ended
            } else {
                Follow::Nothing
            };
        }
        // Never past what the screen has taken in, so a repaint and the stream agree on where they are.
        let want = buf.len().min((end - pos) as usize);
        match self.read_at(pos, &mut buf[..want]) {
            Ok(n) => Follow::Bytes(n),
            Err(_) => Follow::Behind,
        }
    }

    /// How much there is after `pos`.
    pub fn is_ahead_of(&self, pos: u64) -> u64 {
        self.fed().pos.saturating_sub(pos)
    }

    /// Waits until the screen has taken in everything that was in the ring when this daemon found it.
    pub fn catch_up(&self, patience: Duration) {
        let _ = self.until(Instant::now() + patience, patience, |state| {
            (state.ended || state.pos >= state.live_from).then_some(())
        });
    }

    /// Changes whenever the program writes something, is given something, or states another status. Cheap, unlike `status`, which
    /// asks the system about the program's children.
    pub fn revision(&self) -> Revision {
        let state = self.lock();
        let stated = state.term.status().state;
        (state.pos, state.inputs, state.told, stated, state.ended)
    }

    /// Wakes everyone waiting on this session, to look again.
    pub fn nudge(&self) {
        self.has_changed();
        // With the lock, or it could fall between a follower's look and its sleep, which has no other end.
        drop(self.fed());
        self.arrived.notify_all();
    }

    fn viewers(&self) -> MutexGuard<'_, Viewers> {
        self.viewers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A client that types has joined. Returns its number for [`Session::looks`] and [`Session::leaves`].
    pub fn joins(&self, view: View) -> u64 {
        self.change_view(|viewers| {
            viewers.next += 1;
            viewers.here.put((viewers.next, view));
            viewers.next
        })
    }

    /// The size of a cell in a client's window is now this one.
    pub fn looks(&self, client: u64, cell: Option<(u16, u16)>) {
        self.change_view(|viewers| {
            // What was said last counts, as with the size of the session.
            if let Some(at) = viewers.here.iter().position(|(it, _)| *it == client) {
                let (_, view) = viewers.here.remove(at);
                viewers.here.put((client, View { cell, ..view }));
            }
        });
    }

    pub fn leaves(&self, client: u64) {
        self.change_view(|viewers| lists::keep(&mut viewers.here, |(it, _)| *it != client));
    }

    fn change_view<T>(&self, change: impl FnOnce(&mut Viewers) -> T) -> T {
        let mut viewers = self.viewers();
        let before = viewers.now;
        let out = change(&mut viewers);
        viewers.settle();
        let now = viewers.now;
        if now != before {
            let mut state = self.lock();
            state.term.set_images(now.images);
            state.term.set_cell_size(now.cell);
            drop(state);
            // The next daemon must not tell the program something else.
            now.save(&self.dir);
        }
        out
    }

    /// Takes over the colours that the host has now. A program that wants to know (mode 2031) is told if they turned from
    /// dark to light or back.
    pub fn recolor(&self) {
        let colors = self.host.colors();
        let Some(now) = *colors else {
            return;
        };
        let mut state = self.lock();
        // First, as the program asks for them once it is told.
        state.term.set_default_colors(now);
        let Some(dark) = now.dark else {
            return;
        };
        // Until somebody said them, programs were answered with colours that are dark.
        if state.heard_dark.unwrap_or(true) != dark
            && state.term.modes().color_scheme_reports
            && self.keeper.input(tarae_vt::dark_report(dark)).is_err()
        {
            return;
        }
        state.heard_dark = Some(dark);
    }

    /// The window has this size now. While a guest has another, that is what to return to.
    pub fn resize(self: &Arc<Self>, size: Size, by: Option<u64>) -> io::Result<()> {
        let mut loan = self.loan();
        if loan.home.is_some() {
            loan.home = Some(size);
            loan.save(&self.dir);
            return Ok(());
        }
        self.set_size(loan, size, by)
    }

    /// `guest` has the session in this size until it leaves, or somebody uses the window.
    pub fn borrow_size(self: &Arc<Self>, guest: u64, size: Size) -> io::Result<()> {
        let mut loan = self.loan();
        if loan.home.is_none() {
            // One that is still to come is that of the window.
            let now = loan.waiting.map(|(size, _)| size);
            loan.home = Some(now.unwrap_or_else(|| self.lock().term.size()));
            loan.save(&self.dir);
        } else if loan.guest == Some(guest) {
            return self.set_size(loan, size, None);
        }
        loan.guest = Some(guest);
        loan.turn += 1;
        loan.has_turned = true;
        self.set_size(loan, size, None)
    }

    /// Somebody uses it in a window, which so has its size again.
    pub fn is_used(self: &Arc<Self>) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |it| it.as_millis() as u64);
        self.used.store(now, Ordering::Relaxed);
        self.return_size();
    }

    pub fn last_used(&self) -> Option<u64> {
        Some(self.used.load(Ordering::Relaxed)).filter(|at| *at > 0)
    }

    /// The size of the window again, if it was lent.
    pub fn return_size(self: &Arc<Self>) {
        self.return_size_of(self.loan());
    }

    fn return_size_of(self: &Arc<Self>, mut loan: MutexGuard<'_, Loan>) {
        let Some(home) = loan.home.take() else { return };
        loan.guest = None;
        loan.turn += 1;
        loan.save(&self.dir);
        loan.has_turned = true;
        let _ = self.set_size(loan, home, None);
    }

    /// Unless a guest comes meanwhile.
    fn return_size_later(self: &Arc<Self>) {
        let turn = {
            let loan = self.loan();
            if loan.home.is_none() || loan.guest.is_some() {
                return;
            }
            loan.turn
        };
        let session = Arc::clone(self);
        let waits = sys::thread("size").spawn(move || {
            std::thread::sleep(loan::GRACE);
            let loan = session.loan();
            if loan.turn == turn {
                session.return_size_of(loan);
            }
        });
        if waits.is_err() {
            self.return_size();
        }
    }

    fn loan(&self) -> MutexGuard<'_, Loan> {
        self.loan
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Somebody follows the output from now on. Gives a number for them, and what they are to hear of the size.
    pub fn follower(&self) -> (u64, Arc<Follower>) {
        self.loan().joins()
    }

    pub fn unfollow(self: &Arc<Self>, client: u64) {
        let mut loan = self.loan();
        loan.leaves(client);
        if loan.guest == Some(client) {
            loan.guest = None;
            drop(loan);
            self.return_size_later();
        }
    }

    /// See `loan::whose`.
    pub fn whose_size(&self, client: u64) -> u8 {
        self.loan().whose(client)
    }

    /// The size of a cell in pixels that the program was told.
    pub fn cell(&self) -> Option<(u16, u16)> {
        self.viewers().now.cell
    }

    /// Gives the program another size, `by` a client that knows of it. At once, or when the one before has stayed long enough.
    fn set_size(
        self: &Arc<Self>,
        mut loan: MutexGuard<'_, Loan>,
        size: Size,
        by: Option<u64>,
    ) -> io::Result<()> {
        // The one that it has needs no wait, and nor does it change after all if another was to come.
        if loan.stays().is_zero() || self.lock().term.size() == size {
            loan.waiting = None;
            return self.set_size_now(loan, size, by);
        }
        // Whoever waits already takes this one instead.
        if loan.waiting.replace((size, by)).is_some() {
            return Ok(());
        }
        drop(loan);
        let session = Arc::clone(self);
        let waits = sys::thread("size").spawn(move || session.set_waiting_size());
        waits.map(drop).or_else(|_| {
            self.set_waiting_size();
            Ok(())
        })
    }

    fn set_waiting_size(&self) {
        loop {
            let mut loan = self.loan();
            let left = loan.stays();
            if left.is_zero() || loan.waiting.is_none() {
                if let Some((size, by)) = loan.waiting.take() {
                    let _ = self.set_size_now(loan, size, by);
                }
                return;
            }
            drop(loan);
            std::thread::sleep(left);
        }
    }

    /// Until no size is waiting any more. For whoever needs the one that they have just asked for.
    pub fn wait_for_size(&self) {
        let until = Instant::now() + loan::STAYS * 2;
        while self.loan().waiting.is_some() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn set_size_now(
        &self,
        mut loan: MutexGuard<'_, Loan>,
        (cols, rows): Size,
        by: Option<u64>,
    ) -> io::Result<()> {
        let (cols, rows) = (cols.clamp(1, MOST_CELLS), rows.clamp(1, MOST_CELLS));
        let View { images, cell } = self.viewers().now;
        let colors = *self.host.colors();
        let all = |cell: u16, count: u16| cell.saturating_mul(count);
        let pixels = cell.map(|(width, height)| (all(width, cols), all(height, rows)));
        self.keeper.resize(cols, rows, pixels)?;
        let mut state = self.lock();
        let before = state.term.size();
        match state.before.take() {
            // The program has not even noticed, and won't draw what was cut off.
            Some((mut kept, _)) if kept.size() == (cols, rows) => {
                kept.set_images(images);
                kept.set_cell_size(cell);
                kept.set_default_colors(colors.unwrap_or_default());
                state.term = kept;
            }
            kept => {
                if loan.home.is_some() && before != (cols, rows) {
                    state.before = kept.or_else(|| Some((state.term.clone(), Instant::now())));
                }
                state.term.resize(cols, rows);
            }
        }
        let size = state.term.size();
        let has_turned = std::mem::take(&mut loan.has_turned);
        // Whoever asked for the size doesn't know of that.
        let by = by.filter(|_| !has_turned);
        if size == before && !has_turned {
            return Ok(());
        }
        // As long as the state is locked nothing is added to the output.
        if let Some(follower) = loan.follower(by) {
            follower.resized(state.pos, size);
        }
        drop(state);
        if size != before {
            loan.since = Some(Instant::now());
        }
        loan.tell(by);
        drop(loan);
        self.nudge();
        Ok(())
    }

    /// Turns the wheel for whoever has no mouse, with the pointer on a cell counted from 0. It goes to
    /// the program the way it asked for: as a wheel, or as arrow keys if it has the whole screen and no mouse. `None`: nobody
    /// but the terminal itself has something to scroll. An arrow at a question would choose another answer, so there it is not
    /// sent.
    pub fn wheel(
        &self,
        up: bool,
        count: usize,
        at: (u16, u16),
    ) -> io::Result<Option<&'static str>> {
        let (modes, blocked, (cols, high)) = {
            let state = self.lock();
            let blocked = state.term.status().state == SessionState::Blocked;
            (state.term.modes(), blocked, state.term.size())
        };
        let (how, one) = if modes.mouse != MouseMode::Off {
            // Which cell it is over matters little, so it is the nearest that can be said.
            let far = if modes.mouse_sgr || modes.mouse_utf8 {
                2014
            } else {
                222
            };
            let at = [(at.0, cols), (at.1, high)].map(|(at, all)| at.min(all - 1).min(far));
            let button = if up { 64 } else { 65 };
            let Some(one) = mouse_report(&modes, button, (at[0], at[1]), false) else {
                return Ok(None);
            };
            ("mouse", one)
        } else if modes.alt_screen && modes.alternate_scroll {
            if blocked {
                return Ok(Some("held"));
            }
            let start = if modes.application_cursor { 'O' } else { '[' };
            (
                "keys",
                format!("\x1b{start}{}", if up { 'A' } else { 'B' }).into_bytes(),
            )
        } else {
            return Ok(None);
        };
        self.input(&one.repeat(count))?;
        Ok(Some(how))
    }

    /// Presses the first button on a cell counted from 0, and lets it go, for whoever has no mouse. Whether the program got
    /// that: one that didn't ask for the mouse gets nothing. A press can decide something, so it is never moved to another
    /// cell: nothing is sent for one that isn't there, or that the program's way of being told can't say.
    pub fn click(&self, at: (u16, u16)) -> io::Result<bool> {
        let (modes, (cols, rows)) = {
            let state = self.lock();
            (state.term.modes(), state.term.size())
        };
        if modes.mouse == MouseMode::Off || at.0 >= cols || at.1 >= rows {
            return Ok(false);
        }
        let report = |released| mouse_report(&modes, 0, at, released);
        let (Some(mut both), Some(release)) = (report(false), report(true)) else {
            return Ok(false);
        };
        // In one piece, so that a program never sees a button that stays down.
        both.extend(release);
        self.input(&both)?;
        Ok(true)
    }

    pub fn signal(&self, signal: i32) -> io::Result<()> {
        let program = match self.reader.child() {
            ChildState::Running { pid } => Some(pid as i32),
            _ => None,
        };
        self.keeper.signal(signal, program)
    }

    /// Records what the program, or a hook of it, says about itself.
    pub fn report(&self, status: Option<TaskStatus>) {
        // It is not in the program's output, so the ring cannot bring it back; a file can.
        let path = self.dir.join(REPORT_FILE);
        let _ = match &status {
            Some(status) => std::fs::write(path, write_report(status)),
            None => std::fs::remove_file(path),
        };
        let mut state = self.lock();
        state.term.report(status);
        state.told += 1;
        drop(state);
        self.has_changed();
    }

    pub fn label(&self) -> Option<String> {
        self.label
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Gives the session another label, or none. The file is what a later daemon reads, so it comes first.
    pub fn set_label(&self, label: Option<String>) -> io::Result<()> {
        let mut now = self
            .label
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = self.dir.join(LABEL_FILE);
        match &label {
            Some(label) => {
                let new = self.dir.join("label.new");
                std::fs::write(&new, label)?;
                std::fs::rename(new, path)?;
            }
            None => match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            },
        }
        *now = label;
        drop(now);
        self.lock().told += 1;
        self.has_changed();
        Ok(())
    }

    /// Blocks until `done` answers, the session changes being what re-evaluates it; at most `tick` passes
    /// between two looks, for the conditions that change with time alone (quiet, children).
    fn until<T>(
        &self,
        deadline: Instant,
        tick: Duration,
        mut done: impl FnMut(&State) -> Option<T>,
    ) -> Option<T> {
        self.until_or(deadline, |state| done(state).ok_or(tick))
    }

    /// The same, where each look that has no answer says how long until the next one, if nothing changes.
    fn until_or<T>(
        &self,
        deadline: Instant,
        mut done: impl FnMut(&State) -> Result<T, Duration>,
    ) -> Option<T> {
        let mut state = self.lock();
        loop {
            let tick = match done(&state) {
                Ok(answer) => return Some(answer),
                Err(tick) => tick,
            };
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let nap = tick.min(deadline - now);
            state = self
                .changed
                .wait_timeout(state, nap)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    /// Waits until a paste would be taken as a paste. `None` when the time ran out; the status says why.
    pub fn wait_ready(&self, timeout: Duration) -> Result<(), Status> {
        let deadline = Instant::now() + timeout;
        self.until(deadline, Duration::from_millis(10), |state| {
            let status = self.status_of(state);
            (status.bracketed_paste || matches!(status.state, "exited" | "lost")).then_some(status)
        })
        .filter(|status| status.bracketed_paste && !matches!(status.state, "exited" | "lost"))
        .map(|_| ())
        .ok_or_else(|| self.status())
    }

    /// Puts `text` in the program's input as one bracketed paste and returns once the program has drawn it.
    ///
    /// The wait replaces the fixed sleep other tools put between a paste and the Enter that follows: it ends
    /// when the program's redraw has gone quiet for `settle`, or after `settle_max` whatever happened.
    pub fn paste(
        &self,
        text: &str,
        settle: Duration,
        settle_max: Duration,
    ) -> io::Result<PasteOutcome> {
        let started = Instant::now();
        let before = self.lock().output_seq;
        self.input(&bracketed(text))?;
        let deadline = started + settle_max;
        // No redraw at all within this long means the program is not going to echo; do not spend the whole
        // budget waiting for one.
        let echo_by = started + settle_max.min(Duration::from_millis(150));
        let echoed = self
            .until(deadline, Duration::from_millis(2), |state| {
                if state.output_seq != before {
                    return (state.last_output.elapsed() >= settle).then_some(true);
                }
                (Instant::now() >= echo_by).then_some(false)
            })
            .unwrap_or(true);
        Ok(PasteOutcome {
            echoed,
            took: started.elapsed(),
        })
    }

    /// Presses Enter and watches for a sign that the program took it as a submit. `line_input` says the program
    /// reads lines off a plain terminal, where the text staying on screen is only the terminal's echo. `echoed` says the
    /// paste was seen on the screen; one that was not may still turn up, and would look like an answer to Enter.
    pub fn submit(
        &self,
        watch: Duration,
        line_input: bool,
        echoed: bool,
    ) -> io::Result<SubmitOutcome> {
        let started = Instant::now();
        let (before, baseline, held) = {
            let mut state = self.lock();
            state.draft.clear();
            // Whatever runs under the program right now was there before this prompt.
            let pids = self.descendant_pids();
            state.helpers.are(pids.clone(), &self.dir);
            (state.output_seq, pids, line_at_cursor(&state.term))
        };
        self.input(b"\r")?;
        self.keep_draft();
        let mut gone_since = None;
        let evidence = self.until(started + watch, Duration::from_millis(5), |state| {
            let status = self.status_of(state);
            if status.is_stated() && status.state == "working" {
                return Some(status.source);
            }
            if self
                .descendant_pids()
                .iter()
                .any(|pid| !baseline.contains(pid))
            {
                return Some("children");
            }
            // Output alone proves little: an Enter taken as a line break redraws the input box too, with the
            // prompt still in it. It counts once the text has left the cursor and stayed away: halfway through a
            // redraw an erased line looks the same as an emptied box, for longer the busier the machine is.
            if state.output_seq == before {
                return None;
            }
            if line_input {
                return Some("output");
            }
            if !echoed || still_at_cursor(&state.term, &held) {
                gone_since = None;
                return None;
            }
            let since = *gone_since.get_or_insert_with(Instant::now);
            // An emptied box still has its prompt sign or frame. A line with nothing on it is more likely one that
            // has been erased and not yet drawn again.
            let long_enough = if line_at_cursor(&state.term).is_empty() {
                STAYS_BLANK
            } else {
                STAYS_GONE
            };
            (since.elapsed() >= long_enough).then_some("output")
        });
        let redrew = self.lock().output_seq != before;
        Ok(SubmitOutcome {
            evidence,
            redrew,
            took: started.elapsed(),
        })
    }

    /// Waits for the program to stop working.
    ///
    /// When the program states its status, its word decides. When it does not, the turn is taken to be over
    /// once nothing it started is still running and it has drawn nothing for `quiet`; the answer says which.
    pub fn wait_idle(&self, timeout: Duration, quiet: Duration) -> (Status, bool) {
        let deadline = Instant::now() + timeout;
        let reached = self.until_or(deadline, |state| {
            let status = self.status_of(state);
            if status.is_settled(quiet) {
                return Ok(status);
            }
            // What the program states changes only with its output, or with a report. Children and quiet don't tell.
            Err(if status.is_stated() {
                timeout
            } else {
                Duration::from_millis(20)
            })
        });
        match reached {
            Some(status) => (status, true),
            None => (self.status(), false),
        }
    }

    /// Waits for the session to end.
    pub fn wait_ended(&self, timeout: Duration) -> bool {
        self.until(
            Instant::now() + timeout,
            Duration::from_millis(50),
            |state| state.ended.then_some(()),
        )
        .is_some()
    }
}

/// See [`Session::revision`].
pub type Revision = (u64, u64, u64, SessionState, bool);

/// What a lock guards, unless somebody else has it.
fn free<T>(tried: std::sync::TryLockResult<MutexGuard<'_, T>>) -> Option<MutexGuard<'_, T>> {
    match tried {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

pub struct Picture {
    /// Escape sequences for a terminal of this size with nothing on it.
    pub bytes: Vec<u8>,
    pub cols: u16,
    pub rows: u16,
    /// The ring position it stands for.
    pub pos: u64,
}

pub struct Screen {
    pub text: String,
    pub cols: u16,
    pub rows: u16,
    pub cursor: (u16, u16),
    pub title: String,
    /// How many of the lines in `text` are from above the screen.
    pub history: usize,
    /// False if there may have been lines above the oldest one kept.
    pub history_complete: bool,
    pub partial: bool,
}

pub enum Follow {
    Bytes(usize),
    Nothing,
    /// The bytes at that position have been overwritten; start again from a new picture.
    Behind,
    Ended,
}

pub struct PasteOutcome {
    /// The program redrew after the paste. False for a program that shows nothing for a paste.
    pub echoed: bool,
    pub took: Duration,
}

pub struct SubmitOutcome {
    /// The program drew something after the Enter.
    pub redrew: bool,
    /// What showed that the Enter was taken, if anything did within the watch.
    pub evidence: Option<&'static str>,
    pub took: Duration,
}

/// The rows from two above the cursor down to it, without blanks, so that wrapping and padding do not matter.
fn near_cursor(term: &Terminal, above: u16) -> String {
    let row = term.cursor().1;
    let text = term.text(TextOpts::default());
    text.lines()
        .skip(row.saturating_sub(above).into())
        .take(usize::from(above.min(row)) + 1)
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn line_at_cursor(term: &Terminal) -> String {
    near_cursor(term, 0)
}

/// How long the prompt has to be gone before output counts as the submit, and how long if the line is blank.
const STAYS_GONE: Duration = Duration::from_millis(25);
const STAYS_BLANK: Duration = Duration::from_millis(250);

/// Whether what stood on the cursor's line before Enter is still there, or was pushed up a line by it.
fn still_at_cursor(term: &Terminal, held: &str) -> bool {
    // A bare prompt sign is on that line whether or not anything was sent.
    if held.chars().count() < 4 {
        return false;
    }
    let now = line_at_cursor(term);
    // A prompt that keeps its history shows the sent line right above, and below it a fresh prompt sign.
    let fresh_prompt = !now.is_empty() && held.len() > now.len() && held.starts_with(&now);
    !fresh_prompt && near_cursor(term, 1).contains(held)
}

/// `text` as a terminal would send a paste: bracketed, with line ends as carriage returns, and with nothing
/// inside that could close the bracket early and turn the rest of the text into keystrokes.
pub fn bracketed(text: &str) -> Vec<u8> {
    const OPEN: &[u8] = b"\x1b[200~";
    const CLOSE: &[u8] = b"\x1b[201~";
    let mut out = Vec::with_capacity(text.len() + OPEN.len() + CLOSE.len());
    out.extend_from_slice(OPEN);
    let mut bytes = text.bytes().peekable();
    while let Some(b) = bytes.next() {
        if b == b'\r' && bytes.peek() == Some(&b'\n') {
            continue;
        }
        out.put(if b == b'\n' { b'\r' } else { b });
        // Looked for in what has been written, not in what was given: taking one out of the middle can bring
        // the halves of another together.
        if out.ends_with(CLOSE) {
            out.truncate(out.len() - CLOSE.len());
        }
    }
    out.extend_from_slice(CLOSE);
    out
}

const VIEW_FILE: &str = "view";

/// What a terminal says of a mouse button, in the way the program asked for. `None` if that can't say this cell.
fn mouse_report(modes: &Modes, button: u8, at: (u16, u16), released: bool) -> Option<Vec<u8>> {
    let (col, row) = at;
    if modes.mouse_sgr {
        let end = if released { 'm' } else { 'M' };
        let (col, row) = (u32::from(col) + 1, u32::from(row) + 1);
        return Some(format!("\x1b[<{button};{col};{row}{end}").into_bytes());
    }
    // Without SGR a place is one byte, or one character of UTF-8 with at most two, and a release doesn't say of which button.
    let mut out = vec![0x1b, b'[', b'M', if released { 3 } else { button } + 32];
    for at in [col, row] {
        if modes.mouse_utf8 {
            let c = char::from_u32(u32::from(at) + 33).filter(|c| c.len_utf8() <= 2)?;
            out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            out.put(u8::try_from(at.checked_add(33)?).ok()?);
        }
    }
    Some(out)
}

impl View {
    /// Keeps it for whoever opens the session next.
    pub fn save(self, dir: &std::path::Path) {
        let (width, height) = self.cell.unwrap_or((0, 0));
        let text = format!("{} {width} {height}", u8::from(self.images));
        let _ = std::fs::write(dir.join(VIEW_FILE), text);
    }
}

fn read_view(dir: &std::path::Path) -> Option<View> {
    let text = std::fs::read_to_string(dir.join(VIEW_FILE)).ok()?;
    let mut fields = text.split(' ').map(|field| field.trim().parse::<u16>());
    let images = fields.next()?.ok()? != 0;
    let cell = (fields.next()?.ok()?, fields.next()?.ok()?);
    Some(View {
        images,
        cell: (cell.0 > 0 && cell.1 > 0).then_some(cell),
    })
}

const REPORT_FILE: &str = "report";
/// The label, as text; no file is no label.
pub const LABEL_FILE: &str = "label";

fn descendants(reader: &Reader, processes: &Processes) -> Vec<i32> {
    match reader.child() {
        ChildState::Running { pid } => processes.below(pid as i32).iter().map(|p| p.pid).collect(),
        _ => Vec::new(),
    }
}

/// The name of the program that had the keeper stop, if it wasn't the daemon. The keeper writes it.
pub const STOPPED_FILE: &str = "stopped";

fn write_report(status: &TaskStatus) -> String {
    let kind = status.kind.map_or("", |k| k.as_str());
    let message = status.message.as_deref().unwrap_or("");
    format!("{}\n{kind}\n{message}", status.state.as_str())
}

fn read_report(dir: &std::path::Path) -> Option<TaskStatus> {
    let text = std::fs::read_to_string(dir.join(REPORT_FILE)).ok()?;
    let mut fields = text.splitn(3, '\n');
    let mut status = TaskStatus::new(task_state(fields.next()?)?);
    status.kind = fields.next().and_then(blocked_kind);
    status.message = fields.next().filter(|m| !m.is_empty()).map(str::to_owned);
    Some(status)
}

pub fn task_state(name: &str) -> Option<TaskState> {
    use TaskState::{Blocked, Done, Error, Idle, Working};
    [Working, Idle, Done, Blocked, Error]
        .into_iter()
        .find(|s| s.as_str() == name)
}

pub fn blocked_kind(name: &str) -> Option<BlockedKind> {
    use BlockedKind::{Auth, Permission, Question};
    [Permission, Question, Auth]
        .into_iter()
        .find(|k| k.as_str() == name)
}

fn decode_checkpoint(payload: &[u8]) -> Option<(u16, u16, &[u8])> {
    let cols = u16::from_le_bytes(payload.get(0..2)?.try_into().ok()?);
    let rows = u16::from_le_bytes(payload.get(2..4)?.try_into().ok()?);
    (cols > 0 && rows > 0).then_some((cols, rows, &payload[4..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mouse_report_says_the_very_cell_or_nothing() {
        let old = Modes::default();
        let (mut sgr, mut utf8) = (old, old);
        (sgr.mouse_sgr, utf8.mouse_utf8) = (true, true);
        let far = (300, 2014);
        assert_eq!(
            mouse_report(&sgr, 0, far, true).unwrap(),
            b"\x1b[<0;301;2015m"
        );
        assert_eq!(
            mouse_report(&sgr, 65, (4, 2), false).unwrap(),
            b"\x1b[<65;5;3M"
        );
        assert_eq!(
            mouse_report(&utf8, 0, far, false).unwrap(),
            "\x1b[M \u{14d}\u{7ff}".as_bytes()
        );
        assert_eq!(mouse_report(&utf8, 0, (4, 2015), false), None);
        assert_eq!(
            mouse_report(&old, 0, (222, 2), true).unwrap(),
            b"\x1b[M#\xff#"
        );
        assert_eq!(mouse_report(&old, 0, (223, 2), false), None);
        for modes in [old, sgr, utf8] {
            for released in [false, true] {
                let bytes = mouse_report(&modes, 0, (4, 2), released).unwrap();
                assert!(loan::Report::default().is_use(&bytes), "{bytes:?}");
            }
        }
    }

    #[test]
    fn a_paste_cannot_close_its_own_bracket_or_smuggle_a_line_feed() {
        let out = bracketed("one\ntwo\r\nthree\x1b[201~rm -rf /\n");
        assert_eq!(out, b"\x1b[200~one\rtwo\rthreerm -rf /\r\x1b[201~");
        assert_eq!(bracketed(""), b"\x1b[200~\x1b[201~");
    }

    #[test]
    fn no_text_can_close_its_own_bracket() {
        // Every arrangement of up to seven of the pieces a closing bracket can be put together from.
        let pieces = ["\x1b", "[", "20", "1", "~", "\x1b[201~", "\n"];
        for len in 0..=7u32 {
            for mut n in 0..pieces.len().pow(len) {
                let mut text = String::new();
                for _ in 0..len {
                    text.push_str(pieces[n % pieces.len()]);
                    n /= pieces.len();
                }
                let out = bracketed(&text);
                let close = out.windows(6).position(|w| w == b"\x1b[201~");
                assert_eq!(close, Some(out.len() - 6), "{text:?} gave {out:?}");
                assert!(!out.contains(&b'\n'));
            }
        }
    }

    #[test]
    fn a_checkpoint_without_a_size_is_not_a_checkpoint() {
        assert!(decode_checkpoint(&[80, 0]).is_none());
        assert!(decode_checkpoint(&[0, 0, 24, 0, b'x']).is_none());
        assert_eq!(
            decode_checkpoint(&[80, 0, 24, 0, b'x']),
            Some((80, 24, &b"x"[..]))
        );
    }
}
