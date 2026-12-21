//! Bytes a terminal program wrote go in; out come the things the tarae daemon serves: the screen as text, the
//! modes, the program's status, the replies a real terminal would have typed back, and a snapshot that repaints
//! the current screen in a freshly attached client.
//!
//! A pure library: no I/O, no threads, no clock. Time is a number the caller passes to [`Terminal::feed`].
//!
//! # Two passes over the same bytes
//!
//! * An **emulator core** keeps the grid, the scrollback and the modes. It sits behind the private `Screen`
//!   trait; everything else in the crate sees only plain data from it.
//! * A **narrow scanner** (`vte`, the tokenizer the core also parses with) reads what a core ignores or would
//!   answer in its own voice: OSC 7501 program status, OSC 133 prompt marks, OSC 7, titles, notifications, and
//!   every query a terminal owes a reply to. It is the only author of replies, so each query gets exactly one,
//!   in stream order, and replayed history (`live == false`) gets none.
//!
//! Where an answer needs the core's state (the cursor position, a mode), the scanner stops right after the
//! query, the core is fed up to that byte, and the answer is read off it. Effects are produced per sequence,
//! never by comparing state before and after a call, so how a stream is cut into `feed` calls changes neither
//! the final state nor the effects.
//!
//! # Why the core is `alacritty_terminal`
//!
//! `alacritty_terminal` 0.26 and `vt100` 0.18 were fed the same probe programs on a 10×4 screen. Both got
//! scroll regions, reverse index, insert/delete line and character, scroll up/down, wide characters at the
//! margin and colon-form SGR right. `vt100` got these wrong, `alacritty_terminal` right:
//!
//! | probe | `vt100` 0.18 |
//! |---|---|
//! | SGR 9 strikethrough | attribute not stored |
//! | `CSI 4 h` insert mode | overwrites |
//! | `CSI ? 7 l` autowrap off | wraps anyway |
//! | `ESC ( 0` line drawing | prints `lqk` |
//! | `CSI s` / `CSI u` cursor save/restore | ignored |
//! | `ESC H` tab stop, `CSI Z` back-tab | ignored / off by one |
//! | `CSI a`, `CSI e` relative moves | ignored |
//! | resize | truncates; no reflow of wrapped lines |
//! | focus reporting (1004), kitty keyboard flags | not tracked |
//!
//! Throughput of the two cores alone was comparable (plain text 105 vs 73 MB/s, dense SGR 261 vs 247 MB/s on the
//! probe's input, M4 Pro). [`Terminal::feed`], which runs both passes, is measured by `examples/throughput`.
//! `vt100` ships a `contents_formatted` that would have been a head start on [`Terminal::snapshot`], but a
//! snapshot built from the grid is needed either way to carry state `vt100` does not hold, and a core that
//! draws the screen wrong cannot be repaired from outside. The cost of the choice: `alacritty_terminal` pulls
//! in its pty and event-loop dependencies, which are compiled and never called; and it hides the inactive
//! grid, the scrolling region and the tab stops, which shapes the gaps listed on [`Terminal::snapshot`].
//!
//! The core's parser buffers synchronized updates (mode 2026) against a wall-clock timeout. Here its timeout
//! is never pending: the grid follows the bytes, and mode 2026 is tracked by the scanner as a plain flag.

#![forbid(unsafe_code)]

mod cell;
mod core_alacritty;
mod scan;
mod screen;
mod snapshot;
mod status;

use core_alacritty::AlacrittyScreen;
use scan::{Deferred, ScanState, Scanner};
use screen::{CoreModes, Screen};

pub use cell::{Attrs, Cell, CellWidth, Color, Pen};
pub use status::{
    BlockedKind, ProgramStatus, PromptMark, SessionState, StatusSource, TaskState, TaskStatus,
};

/// Which mouse events the program asked to be sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MouseMode {
    #[default]
    Off,
    /// Mode 1000: presses and releases.
    Click,
    /// Mode 1002: also motion while a button is held.
    Drag,
    /// Mode 1003: all motion.
    Motion,
}

/// The terminal modes a program has set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Modes {
    /// Mode 2004. A paste will be taken as a paste.
    pub bracketed_paste: bool,
    /// Mode 1049.
    pub alt_screen: bool,
    /// Mode 1004.
    pub focus_reporting: bool,
    /// Mode 25.
    pub cursor_visible: bool,
    pub mouse: MouseMode,
    /// Mode 1006.
    pub mouse_sgr: bool,
    /// Mode 1005.
    pub mouse_utf8: bool,
    /// Mode 1007: the wheel sends arrow keys on the alternate screen. On by default.
    pub alternate_scroll: bool,
    /// Mode 2026.
    pub synchronized_output: bool,
    /// Mode 1 (DECCKM).
    pub application_cursor: bool,
    /// `ESC =` / `ESC >` (DECKPAM).
    pub application_keypad: bool,
    /// The kitty keyboard protocol flags in force (0 = legacy keys).
    pub kitty_keyboard: u8,
    /// Mode 6 (DECOM).
    pub origin: bool,
    /// ANSI mode 4 (IRM).
    pub insert: bool,
    /// Mode 7 (DECAWM). On by default.
    pub autowrap: bool,
    /// ANSI mode 20 (LNM).
    pub linefeed_newline: bool,
}

impl Default for Modes {
    /// The modes of a terminal nothing has been written to.
    fn default() -> Modes {
        Modes {
            bracketed_paste: false,
            alt_screen: false,
            focus_reporting: false,
            cursor_visible: true,
            mouse: MouseMode::Off,
            mouse_sgr: false,
            mouse_utf8: false,
            alternate_scroll: true,
            synchronized_output: false,
            application_cursor: false,
            application_keypad: false,
            kitty_keyboard: 0,
            origin: false,
            insert: false,
            autowrap: true,
            linefeed_newline: false,
        }
    }
}

/// Something `feed` learned from the bytes, in the order the bytes said it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Bytes to write back to the program. Only ever produced for live bytes.
    Reply(Vec<u8>),
    /// The title changed (OSC 0/2, a title-stack pop, a full reset).
    Title(String),
    /// The working directory changed (OSC 7).
    Cwd(String),
    Bell,
    /// The aggregated status is no longer the one last announced.
    Status(ProgramStatus),
    /// OSC 9 or OSC 777;notify.
    Notification {
        title: Option<String>,
        body: String,
    },
    /// OSC 133.
    PromptMark(PromptMark),
    /// A mode changed; these are all of them now.
    ModesChanged(Modes),
}

/// The colours answered to OSC 10/11/12 queries, as `(r, g, b)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DefaultColors {
    pub foreground: (u8, u8, u8),
    pub background: (u8, u8, u8),
    pub cursor: (u8, u8, u8),
}

impl Default for DefaultColors {
    /// Light text on a dark background.
    fn default() -> DefaultColors {
        DefaultColors {
            foreground: (0xd8, 0xd8, 0xd8),
            background: (0x18, 0x18, 0x18),
            cursor: (0xd8, 0xd8, 0xd8),
        }
    }
}

/// How [`Terminal::text`] renders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextOpts {
    /// Prepend up to this many rows of scrollback.
    pub history_lines: usize,
    /// Join rows the terminal soft-wrapped into the one line the program printed, instead of one line per
    /// screen row.
    pub unwrap: bool,
}

/// What [`Terminal::snapshot`] includes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotOpts {
    /// Also restore up to this many rows of scrollback (of the main screen).
    pub history_lines: usize,
}

/// One terminal: feed it what the program wrote, ask it what a terminal would know.
pub struct Terminal {
    core: Box<dyn Screen + Send>,
    parser: vte::Parser,
    scan: ScanState,
    /// The modes last announced with [`Effect::ModesChanged`].
    modes: Modes,
    /// The first bytes of a character whose rest has not arrived.
    carry: Vec<u8>,
    /// Whether the last byte parsed ended a sequence or was plain text.
    settled: bool,
    last_output_ms: Option<u64>,
}

/// How many entries the kitty keyboard stack holds; a push beyond is ignored. (kitty itself keeps 8.)
const MAX_KITTY_STACK: usize = 64;

fn size(cols: u16, rows: u16) -> (u16, u16) {
    // The core cannot hold a wide character in fewer than two columns.
    (cols.max(2), rows.max(1))
}

impl Terminal {
    /// A terminal of `cols`×`rows` (at least 2×1) keeping up to `scrollback_lines` rows of history.
    #[must_use]
    pub fn new(cols: u16, rows: u16, scrollback_lines: usize) -> Terminal {
        let (cols, rows) = size(cols, rows);
        Terminal {
            core: Box::new(AlacrittyScreen::new(cols, rows, scrollback_lines)),
            parser: vte::Parser::new(),
            scan: ScanState::new(cols, rows),
            modes: Modes::default(),
            carry: Vec::new(),
            settled: true,
            last_output_ms: None,
        }
    }

    /// Applies bytes the program wrote. They may be cut anywhere, also inside a character or a sequence.
    ///
    /// `live` says these bytes were just produced. Replies to terminal queries are produced only for live
    /// bytes: a reply is typed into the program, and one to a query from replayed history would be typed in a
    /// second time, or long after the program stopped waiting for it. A query cut in two is judged by the call
    /// that brings its last byte.
    pub fn feed(&mut self, bytes: &[u8], live: bool, now_ms: u64) -> Vec<Effect> {
        let mut out = Vec::new();
        if bytes.is_empty() {
            return out;
        }
        self.last_output_ms = Some(now_ms);
        // A character cut in two by the end of the call is kept back whole and parsed with what follows. The
        // tokenizer would carry the half itself, but it then treats some characters (C1 controls written as
        // UTF-8) differently from when it sees them in one piece, and the result must not depend on the cut.
        let joined;
        let bytes = if self.carry.is_empty() {
            bytes
        } else {
            joined = [self.carry.as_slice(), bytes].concat();
            self.carry.clear();
            &joined
        };
        let (bytes, tail) = bytes.split_at(bytes.len() - incomplete_utf8_tail(bytes));
        self.carry.extend_from_slice(tail);
        // Whether the stream now stands between sequences. A sequence starts with ESC and nothing else, so
        // only what follows the last ESC can be unfinished, and it is finished if the tokenizer reported
        // something that only happens outside a sequence.
        match bytes.iter().rposition(|byte| *byte == 0x1b) {
            Some(last_escape) => {
                self.process(&bytes[..last_escape], live, &mut out);
                self.scan.saw_ground = false;
                self.process(&bytes[last_escape..], live, &mut out);
                self.settled = self.scan.saw_ground;
            }
            None => {
                self.scan.saw_ground = false;
                self.process(bytes, live, &mut out);
                self.settled |= self.scan.saw_ground;
            }
        }
        out
    }

    fn process(&mut self, bytes: &[u8], live: bool, out: &mut Vec<Effect>) {
        let mut at = 0;
        while at < bytes.len() {
            let mut scanner = Scanner {
                state: &mut self.scan,
                out,
                live,
                stop: None,
            };
            let taken = self
                .parser
                .advance_until_terminated(&mut scanner, &bytes[at..]);
            let stop = scanner.stop;
            let end = at + taken;
            let stop = match stop {
                Some(Deferred::KittyPush { flags }) => {
                    // The core's keyboard stack is unbounded in practice and its overflow path panics, so
                    // the depth is bounded here: a push too many reaches the core as a cancelled sequence.
                    self.core.feed(&bytes[at..end - 1]);
                    if self.scan.kitty_stack.len() < MAX_KITTY_STACK {
                        self.scan.kitty_stack.push(flags);
                        self.core.feed(&bytes[end - 1..end]);
                    } else {
                        self.core.feed(b"\x18");
                    }
                    Some(Deferred::ModesMayHaveChanged)
                }
                // The core now stands exactly behind the sequence the scanner stopped at.
                other => {
                    self.core.feed(&bytes[at..end]);
                    other
                }
            };
            at = end;
            match stop {
                None | Some(Deferred::KittyPush { .. }) => {}
                Some(Deferred::ModesMayHaveChanged) => {
                    let modes = self.modes();
                    if modes != self.modes {
                        if modes.alt_screen != self.modes.alt_screen {
                            std::mem::swap(
                                &mut self.scan.kitty_stack,
                                &mut self.scan.kitty_stack_inactive,
                            );
                        }
                        self.modes = modes;
                        out.push(Effect::ModesChanged(modes));
                    }
                }
                Some(Deferred::CursorPosition { private }) => {
                    let cursor = self.core.cursor();
                    let mark = if private { "?" } else { "" };
                    out.push(Effect::Reply(
                        format!("\x1b[{mark}{};{}R", cursor.row + 1, cursor.col + 1).into_bytes(),
                    ));
                }
                Some(Deferred::ModeReport { private, mode }) => {
                    let value = match mode_value(&self.modes(), private, mode) {
                        Some(true) => 1,
                        Some(false) => 2,
                        None => 0,
                    };
                    let mark = if private { "?" } else { "" };
                    out.push(Effect::Reply(
                        format!("\x1b[{mark}{mode};{value}$y").into_bytes(),
                    ));
                }
                Some(Deferred::KittyKeyboard) => {
                    out.push(Effect::Reply(
                        format!("\x1b[?{}u", self.core.modes().kitty_keyboard).into_bytes(),
                    ));
                }
            }
        }
    }

    /// Resizes the screen (to at least 2×1). Wrapped lines reflow; the scrolling region is reset.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = size(cols, rows);
        if (cols, rows) == self.core.size() {
            return;
        }
        self.core.resize(cols, rows);
        self.scan.cols = cols;
        self.scan.rows = rows;
        self.scan.scroll_region = None;
    }

    /// `(cols, rows)`.
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        self.core.size()
    }

    #[must_use]
    pub fn modes(&self) -> Modes {
        let CoreModes {
            bracketed_paste,
            alt_screen,
            focus_reporting,
            cursor_visible,
            mouse_click,
            mouse_drag,
            mouse_motion,
            mouse_sgr,
            mouse_utf8,
            alternate_scroll,
            application_cursor,
            application_keypad,
            kitty_keyboard,
            origin,
            insert,
            autowrap,
            linefeed_newline,
        } = self.core.modes();
        let mouse = if mouse_motion {
            MouseMode::Motion
        } else if mouse_drag {
            MouseMode::Drag
        } else if mouse_click {
            MouseMode::Click
        } else {
            MouseMode::Off
        };
        Modes {
            bracketed_paste,
            alt_screen,
            focus_reporting,
            cursor_visible,
            mouse,
            mouse_sgr,
            mouse_utf8,
            alternate_scroll,
            synchronized_output: self.scan.synchronized_output,
            application_cursor,
            application_keypad,
            kitty_keyboard,
            origin,
            insert,
            autowrap,
            linefeed_newline,
        }
    }

    /// The window title the program set, or `""`.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.scan.title
    }

    /// The working directory the program reported with OSC 7.
    #[must_use]
    pub fn cwd(&self) -> Option<&str> {
        self.scan.cwd.as_deref()
    }

    /// The cursor as `(col, row)`, 0-based.
    #[must_use]
    pub fn cursor(&self) -> (u16, u16) {
        let cursor = self.core.cursor();
        (cursor.col, cursor.row)
    }

    /// Rows of scrollback held for the active screen.
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.core.history_len()
    }

    /// The cells of a visible row, `cols` of them. Empty for a row that does not exist.
    #[must_use]
    pub fn row(&self, row: u16) -> Vec<Cell> {
        if row >= self.core.size().1 {
            return Vec::new();
        }
        self.core.row(i32::from(row)).cells
    }

    /// Whether a visible row soft-wraps into the next one.
    #[must_use]
    pub fn row_wrapped(&self, row: u16) -> bool {
        row < self.core.size().1 && self.core.row(i32::from(row)).wrapped
    }

    /// The active screen as plain text: one line per row, trailing blanks trimmed, every line ended by `\n`.
    #[must_use]
    pub fn text(&self, opts: TextOpts) -> String {
        let history =
            i32::try_from(self.core.history_len().min(opts.history_lines)).unwrap_or(i32::MAX);
        let rows = i32::from(self.core.size().1);
        let mut out = String::new();
        let mut line = String::new();
        for index in -history..rows {
            let row = self.core.row(index);
            let joins = opts.unwrap && row.wrapped && index + 1 < rows;
            // The column a wide character left empty when it moved to the next row is not part of the line.
            let cells = if joins && row.pushed_wide {
                &row.cells[..row.cells.len() - 1]
            } else {
                &row.cells[..]
            };
            for cell in cells
                .iter()
                .filter(|cell| cell.width != CellWidth::Continuation)
            {
                line.push(cell.ch);
                line.push_str(&cell.combining);
            }
            if !joins {
                out.push_str(line.trim_end());
                out.push('\n');
                line.clear();
            }
        }
        out
    }

    /// What is known about the program's state, and how it is known.
    #[must_use]
    pub fn status(&self) -> ProgramStatus {
        self.scan.status.aggregate()
    }

    /// Records what the program (or a hook of it) said about itself out of band — the strongest source, ranked
    /// above OSC 7501. It stands until the next report; `None` withdraws it. A full reset in the byte stream
    /// does not touch it.
    pub fn report(&mut self, status: Option<TaskStatus>) -> Vec<Effect> {
        let mut out = Vec::new();
        self.scan.status.report(status);
        self.scan.announce_status(&mut out);
        out
    }

    /// Takes back a status from a checkpoint, after feeding that checkpoint's snapshot to a fresh terminal.
    ///
    /// A snapshot repaints the screen and the modes; the status is not on the screen and travels beside it.
    /// What comes back is everything [`ProgramStatus`] holds. Two things it does not hold are lost: whether a
    /// shell command was running (OSC 133) underneath a stronger source, and task titles under `Reported`.
    pub fn restore_status(&mut self, status: &ProgramStatus) {
        self.scan.status.restore(status);
        self.scan.announced = self.scan.status.aggregate();
    }

    /// When bytes were last fed, as the caller's clock had it.
    #[must_use]
    pub fn last_output_ms(&self) -> Option<u64> {
        self.last_output_ms
    }

    /// Whether the bytes fed so far may end inside an escape sequence or a character.
    ///
    /// A snapshot describes the state the complete sequences produced; the open one is in neither the snapshot
    /// nor the bytes that follow its position. So a checkpoint, or the position handed to an attaching client,
    /// belongs where this is `false`. It errs towards `true`: after a sequence the tokenizer swallows without
    /// a word (a malformed CSI), it stays `true` until the next text or complete sequence.
    #[must_use]
    pub fn mid_sequence(&self) -> bool {
        !self.settled || !self.carry.is_empty()
    }

    /// Sets the colours answered to OSC 10/11/12 queries.
    pub fn set_default_colors(&mut self, colors: DefaultColors) {
        self.scan.colors = colors;
    }

    /// Escape sequences that rebuild this terminal's screen in another one.
    ///
    /// Fed to a fresh [`Terminal`] of the same size (`live == false`), or written to a real terminal, they
    /// reproduce: every visible cell with its character, colours (16, 256, truecolor) and rendition (bold, dim,
    /// italic, the underline styles, inverse, hidden, strikethrough), wide characters and combining marks,
    /// which rows soft-wrap, which screen is active — and, under an active alternate screen, the main screen
    /// that returns when the program leaves it — the cursor position, its pending wrap and visibility, the
    /// pen, the saved cursor, the scrolling region, the modes in [`Modes`], the kitty keyboard stack, the
    /// line-drawing designations and the title; with `history_lines`, also that much scrollback. Bytes the program writes afterwards
    /// therefore land as they would have: a snapshot plus the stream from its position is a checkpoint.
    ///
    /// Not reproduced:
    /// * tab stops set with `ESC H` (the default every-8 stops are assumed), and which of G0/G1 is shifted in;
    /// * the title stack (the current title is), and the character `CSI b` would repeat;
    /// * hyperlinks (OSC 8), underline colour (SGR 58), cursor shape, palette changes (OSC 4/104);
    /// * the alternate screen's saved cursor while the main screen is active;
    /// * the soft-wrap mark of the bottom row. A mark matters to a later reflow, to [`TextOpts::unwrap`], and
    ///   to how many rows `CSI 2 J` moves into the scrollback;
    /// * a cursor outside the scrolling region under origin mode, and half a wide character whose other half
    ///   was erased, in the few places where printing and erasing cannot put it back;
    /// * on a terminal other than this crate's: a cursor about to wrap, in the rare case where no cell can be
    ///   printed again to leave it so. The snapshot then sends a wide character to the last column with
    ///   autowrap off, which this core drops and another terminal may draw. Round trips are tested against
    ///   this crate's own terminal only;
    /// * a sequence the stream stands in the middle of — see [`Terminal::mid_sequence`];
    /// * the program status: it is not screen state, see [`Terminal::restore_status`].
    #[must_use]
    pub fn snapshot(&self, opts: SnapshotOpts) -> Vec<u8> {
        let (_, rows) = self.core.size();
        snapshot::build(&snapshot::Parts {
            dump: &self.core.dump(opts.history_lines),
            modes: self.modes(),
            title: &self.scan.title,
            scroll_region: self.scan.scroll_region,
            kitty_stack: &self.scan.kitty_stack,
            kitty_stack_inactive: &self.scan.kitty_stack_inactive,
            rows,
        })
    }
}

/// How many bytes at the end of `bytes` are the start of a UTF-8 character that is not all there yet.
fn incomplete_utf8_tail(bytes: &[u8]) -> usize {
    for (back, byte) in bytes.iter().rev().take(3).enumerate() {
        let needs = match byte {
            0x80..=0xbf => continue,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 0,
        };
        return if needs > back + 1 { back + 1 } else { 0 };
    }
    0
}

/// DECRQM: whether a mode is set, or `None` for a mode this terminal does not have.
fn mode_value(modes: &Modes, private: bool, mode: u16) -> Option<bool> {
    if !private {
        return match mode {
            4 => Some(modes.insert),
            20 => Some(modes.linefeed_newline),
            _ => None,
        };
    }
    Some(match mode {
        1 => modes.application_cursor,
        6 => modes.origin,
        7 => modes.autowrap,
        25 => modes.cursor_visible,
        1000 => modes.mouse == MouseMode::Click,
        1002 => modes.mouse == MouseMode::Drag,
        1003 => modes.mouse == MouseMode::Motion,
        1004 => modes.focus_reporting,
        1005 => modes.mouse_utf8,
        1006 => modes.mouse_sgr,
        1007 => modes.alternate_scroll,
        1049 => modes.alt_screen,
        2004 => modes.bracketed_paste,
        2026 => modes.synchronized_output,
        _ => return None,
    })
}
