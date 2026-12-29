//! Bytes a terminal program wrote go in; out come the things the tarae daemon serves: the screen as text, the
//! modes, the program's status, the replies a real terminal would have typed back, and a snapshot that repaints
//! the current screen in a freshly attached client.
//!
//! A pure library: no I/O, no threads, no clock. Time is a number the caller passes to [`Terminal::feed`].
//!
//! # Two passes over the same bytes
//!
//! * An **emulator core** (`yeoul`) keeps the grid, the scrollback and the modes. Only `core.rs` touches it;
//!   everything else in the crate sees plain data from it.
//! * A **narrow scanner** reads what a core ignores or would answer in its own voice: OSC 7501 program status,
//!   OSC 133 prompt marks, OSC 7, titles, notifications, and every query a terminal owes a reply to. It is the
//!   only author of replies, so each query gets exactly one, in stream order, and replayed history
//!   (`live == false`) gets none.
//!
//! Where an answer needs the core's state (the cursor position, a mode), the scanner stops right after the
//! query, the core is fed up to that byte, and the answer is read off it. Effects are produced per sequence,
//! never by comparing state before and after a call, so how a stream is cut into `feed` calls changes neither
//! the final state nor the effects.
//!
//! Synchronized updates (mode 2026) are not held back: the grid follows the bytes, and the mode is a plain flag.

#![forbid(unsafe_code)]

mod cell;
mod core;
mod link;
pub mod lists;
mod picture;
mod scan;
mod snapshot;
mod status;
pub mod table;
mod token;
mod unheard;

use crate::core::Core;
use scan::{Deferred, ScanState, Sink};
use token::Tokenizer;
use unheard::unheard;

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
    /// Mode 2031: the program wants to be told when the colours turn from dark to light or back. Doing that is the caller's.
    pub color_scheme_reports: bool,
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
            color_scheme_reports: false,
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
    /// OSC 7577: what comes after the number, as it is. Whether to believe it is for whoever knows the session's token.
    /// Only ever produced for live bytes.
    Resume(Vec<u8>),
    /// A mode changed; these are all of them now.
    ModesChanged(Modes),
}

/// The colours answered to OSC 10/11/12 queries, as `(r, g, b)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DefaultColors {
    pub foreground: (u8, u8, u8),
    pub background: (u8, u8, u8),
    pub cursor: (u8, u8, u8),
    /// Whether they are light on dark, answered to `CSI ? 996 n`. While it is `None` there is no answer.
    pub dark: Option<bool>,
}

impl Default for DefaultColors {
    /// Light text on a dark background.
    fn default() -> DefaultColors {
        DefaultColors {
            foreground: (0xd8, 0xd8, 0xd8),
            background: (0x18, 0x18, 0x18),
            cursor: (0xd8, 0xd8, 0xd8),
            dark: None,
        }
    }
}

/// What a program is told of the colours when it asks, and by itself under mode 2031.
#[must_use]
pub fn dark_report(dark: bool) -> &'static [u8] {
    if dark {
        b"\x1b[?997;1n"
    } else {
        b"\x1b[?997;2n"
    }
}

/// What such a report says, if `bytes` are one and nothing else.
#[must_use]
pub fn dark_in_report(bytes: &[u8]) -> Option<bool> {
    if bytes == dark_report(true) {
        Some(true)
    } else if bytes == dark_report(false) {
        Some(false)
    } else {
        None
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
#[derive(Clone)]
pub struct Terminal {
    core: Core,
    tokens: Tokenizer,
    scan: ScanState,
    /// The modes last announced with [`Effect::ModesChanged`].
    modes: Modes,
    /// The last bytes fed, at most three: enough to tell whether they stop inside a character.
    tail: Vec<u8>,
    last_output_ms: Option<u64>,
}

/// The most bytes of links that a snapshot has for each screen, unless it is asked for fewer.
const MAX_LINK_BYTES: usize = 1 << 20;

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
            core: Core::new(cols, rows, scrollback_lines),
            tokens: Tokenizer::new(),
            scan: ScanState::new(),
            modes: Modes::default(),
            tail: Vec::new(),
            last_output_ms: None,
        }
    }

    /// Sets whether the scrollback stays as it is when the size changes, instead of filling a larger screen. For programs in
    /// a console of Windows, which draws its screen anew after each change, over what has come back.
    pub fn set_scrollback_stays(&mut self, stays: bool) {
        self.core.set_scrollback_stays(stays);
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
        self.tail
            .extend_from_slice(&bytes[bytes.len().saturating_sub(3)..]);
        let old = self.tail.len().saturating_sub(3);
        self.tail.drain(..old);

        // The core has had the bytes before `fed`, the scanner those before `at`.
        let (mut fed, mut at) = (0, 0);
        while at < bytes.len() {
            if !self.tokens.is_inside() {
                at += unheard(&bytes[at..]);
            }
            let (taken, token) = self.tokens.next(&bytes[at..]);
            at += taken;
            let Some(token) = token else {
                break;
            };
            let mut sink = Sink {
                out: &mut out,
                live,
            };
            let Some(deferred) = self.scan.token(token, &mut sink) else {
                continue;
            };
            if deferred == Deferred::Graphics {
                for reply in self.core.feed_graphics(&bytes[fed..at]) {
                    out.push(Effect::Reply(reply.into_bytes()));
                }
            } else if deferred == Deferred::KittyPush {
                // Programs that push and never pop are cut off here: a push too many reaches the core as a
                // cancelled sequence.
                self.core.feed(&bytes[fed..at - 1]);
                let full = self.core.kitty_depth() >= MAX_KITTY_STACK;
                self.core
                    .feed(if full { b"\x18" } else { &bytes[at - 1..at] });
            } else {
                self.core.feed(&bytes[fed..at]);
            }
            fed = at;
            self.resolve(deferred, &mut out);
        }
        self.core.feed(&bytes[fed..]);
        out
    }

    /// Does what a sequence asked for, now that the core stands exactly behind it.
    fn resolve(&mut self, deferred: Deferred, out: &mut Vec<Effect>) {
        let mark = |private: bool| if private { "?" } else { "" };
        let reply = match deferred {
            Deferred::ModesMayHaveChanged | Deferred::KittyPush => {
                let modes = self.modes();
                if modes != self.modes {
                    self.modes = modes;
                    out.push(Effect::ModesChanged(modes));
                }
                return;
            }
            Deferred::Graphics => return,
            Deferred::PixelSize { cell } => {
                let Some((width, height)) = self.core.cell_size() else {
                    return;
                };
                let (cols, rows) = self.core.size();
                let (width, height) = (u32::from(width), u32::from(height));
                if cell {
                    format!("\x1b[6;{height};{width}t")
                } else {
                    let (width, height) = (width * u32::from(cols), height * u32::from(rows));
                    format!("\x1b[4;{height};{width}t")
                }
            }
            Deferred::CursorPosition { private } => {
                let (col, row) = self.core.cursor();
                format!("\x1b[{}{};{}R", mark(private), row + 1, col + 1)
            }
            Deferred::ModeReport { private, mode } => {
                let value = match mode_value(&self.modes(), private, mode) {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                format!("\x1b[{}{mode};{value}$y", mark(private))
            }
            Deferred::KittyKeyboard => format!("\x1b[?{}u", self.modes().kitty_keyboard),
            Deferred::TextAreaSize => {
                let (cols, rows) = self.core.size();
                format!("\x1b[8;{rows};{cols}t")
            }
        };
        out.push(Effect::Reply(reply.into_bytes()));
    }

    /// Resizes the screen (to at least 2×1). Wrapped lines reflow; the scrolling region is reset.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = size(cols, rows);
        if (cols, rows) == self.core.size() {
            return;
        }
        self.core.resize(cols, rows);
    }

    /// `(cols, rows)`.
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        self.core.size()
    }

    #[must_use]
    pub fn modes(&self) -> Modes {
        self.core.modes()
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
        self.core.cursor()
    }

    /// Rows of scrollback held for the active screen.
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.core.history_len()
    }

    /// The cells of a visible row, `cols` of them. Empty for a row that does not exist.
    #[must_use]
    pub fn row(&self, row: u16) -> Vec<Cell> {
        self.core.cells(row as isize).unwrap_or_default()
    }

    /// The link (OSC 8) of a cell of the active screen, of which `-1` is the newest row of the scrollback: a number that
    /// all cells of the link have until more is fed, its `id`, which may be empty, and its target.
    #[must_use]
    pub fn link(&self, row: isize, col: usize) -> Option<(u16, &str, &str)> {
        self.core.link(row, col)
    }

    /// Whether a visible row soft-wraps into the next one.
    #[must_use]
    pub fn row_wrapped(&self, row: u16) -> bool {
        self.core
            .row(row as isize)
            .is_some_and(|row| row.is_wrapped())
    }

    /// The active screen as plain text: one line per row, trailing blanks trimmed, every line ended by `\n`.
    #[must_use]
    pub fn text(&self, opts: TextOpts) -> String {
        let history = self.core.history_len().min(opts.history_lines);
        let rows = self.core.size().1 as isize;
        let mut out = String::new();
        // Where the current line starts in `out`.
        let mut start = 0;
        for index in 0isize.saturating_sub_unsigned(history)..rows {
            let Some(row) = self.core.row(index) else {
                continue;
            };
            if opts.unwrap && row.is_wrapped() && index + 1 < rows {
                // The column a wide character left empty when it moved to the next row is not part of the line.
                let cells = row.cells();
                let count = cells.len() - usize::from(row.is_wide_pushed());
                for cell in cells.take(count) {
                    if cell.width != CellWidth::Continuation {
                        out.push(cell.ch);
                        out.extend(cell.marks());
                    }
                }
            } else {
                row.push_text(&mut out);
                let end = start + out[start..].trim_end().len();
                out.truncate(end);
                out.push('\n');
                start = out.len();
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
    /// belongs where this is `false`.
    #[must_use]
    pub fn mid_sequence(&self) -> bool {
        self.tokens.is_inside() || incomplete_utf8_tail(&self.tail) > 0
    }

    /// Sets the colours answered to OSC 10/11/12 and `CSI ? 996 n` queries.
    pub fn set_default_colors(&mut self, colors: DefaultColors) {
        self.scan.colors = colors;
    }

    /// Whether programs are told that they can show pictures (kitty's graphics protocol, sixel): in the device
    /// attributes, by an answer to graphics commands, and by the name (XTVERSION), which is then yeoul's and not tarae's. So
    /// it is for a client that draws with yeoul. Not at first. The pictures themselves are kept either way.
    pub fn set_images(&mut self, images: bool) {
        self.scan.images = images;
    }

    /// Sets the size of a cell in pixels, `None` for one that is not known. Pictures take as many cells as it says, and
    /// programs that ask for sizes in pixels get no answer without it.
    pub fn set_cell_size(&mut self, cell: Option<(u16, u16)>) {
        self.core
            .set_cell_size(cell.filter(|(width, height)| *width > 0 && *height > 0));
    }

    /// Escape sequences that rebuild this terminal's screen in another one.
    ///
    /// Fed to a fresh [`Terminal`] of the same size (`live == false`), or written to a real terminal, they
    /// reproduce: every visible cell with its character, colours (16, 256, truecolor) and rendition (bold, dim,
    /// italic, the underline styles, blink, inverse, hidden, strikethrough, overline), wide characters, combining
    /// marks and grapheme clusters, which rows soft-wrap, which screen is active — and, under an active alternate
    /// screen, the main screen that returns when the program leaves it — the cursor position, its pending wrap and
    /// visibility, the pen, the saved cursor, the scrolling region, the modes in [`Modes`], the kitty keyboard
    /// stack, the line-drawing and British designations, the title and hyperlinks (OSC 8), also the one that is open at
    /// the cursor or the saved cursor; with `history_lines`, also that much
    /// scrollback. Bytes the program writes afterwards therefore land as they would have: a snapshot plus the
    /// stream from its position is a checkpoint.
    ///
    /// Not reproduced:
    /// * tab stops set with `ESC H` (the default every-8 stops are assumed), and which of G0–G3 is shifted in;
    /// * the title stack (the current title is), modes put aside with XTSAVE, and the character `CSI b` would
    ///   repeat;
    /// * that pieces of a hyperlink are one, if it has no `id` and there is something else between them. What is printed
    ///   next into a link that is open is such a piece too if the saved cursor is not in that link, and so is the last
    ///   cell of a row while a cursor is about to wrap there;
    /// * hyperlinks above the last ones, with their targets a megabyte for each screen, and any with a control character;
    /// * underline colour (SGR 58), cursor shape, palette changes (OSC 4/104), protection from
    ///   selective erase (DECSCA);
    /// * left and right margins (DECSLRM), which tarae does not say it has;
    /// * the alternate screen's saved cursor while the main screen is active, and what `CSI ? 47 h` would find on
    ///   it;
    /// * the soft-wrap mark of the bottom row. A mark matters to a later reflow, to [`TextOpts::unwrap`], and
    ///   to how many rows `CSI 2 J` moves into the scrollback;
    /// * on a terminal other than this crate's: a cursor about to wrap on a row that already runs on into the
    ///   next one, which only a restored cursor (DECRC) can be. The snapshot then sends a wide character to the
    ///   last column with autowrap off, which this core drops and another terminal may draw;
    /// * a sequence the stream stands in the middle of — see [`Terminal::mid_sequence`];
    /// * pictures, which [`Terminal::snapshot_with_images`] has;
    /// * the program status: it is not screen state, see [`Terminal::restore_status`].
    #[must_use]
    pub fn snapshot(&self, opts: SnapshotOpts) -> Vec<u8> {
        self.snapshot_with_images(opts, 0)
    }

    /// Whether the program has sent any pictures that are still kept.
    #[must_use]
    pub fn has_images(&self) -> bool {
        self.core.has_images()
    }

    /// The same with pictures, at most `image_bytes` of them for each screen, those that were placed last first. It is
    /// for a client with the core of this crate, as it has a key of that in kitty's commands.
    ///
    /// Not reproduced: a picture on the alternate screen while the main one is active; one that has not come whole; and to
    /// the pixel, a piece of a scaled one that something else has overwritten a part of.
    #[must_use]
    pub fn snapshot_with_images(&self, opts: SnapshotOpts, image_bytes: usize) -> Vec<u8> {
        self.snapshot_within(opts, image_bytes, MAX_LINK_BYTES, usize::MAX)
    }

    /// The same for a place with room for `room` bytes: with at most `link_bytes` of hyperlinks for each screen, and with
    /// none if there is no room for the rest with them. It can still be larger without.
    #[must_use]
    pub fn snapshot_within(
        &self,
        opts: SnapshotOpts,
        image_bytes: usize,
        link_bytes: usize,
        room: usize,
    ) -> Vec<u8> {
        let mut link_bytes = link_bytes;
        loop {
            let dump = self.core.dump(opts.history_lines, image_bytes, link_bytes);
            let bytes = snapshot::build(&dump, &self.modes(), &self.scan.title);
            if bytes.len() <= room || dump.links.is_empty() {
                return bytes;
            }
            link_bytes = 0;
        }
    }
}

/// How many bytes at the end of `bytes` are the start of a UTF-8 character that is not all there yet. None if no byte
/// that follows can finish it.
fn incomplete_utf8_tail(bytes: &[u8]) -> usize {
    match *bytes {
        [.., 0xc2..=0xf4] => 1,
        [.., first, second] if can_follow(first, second) => 2,
        [.., first @ 0xf0..=0xf4, second, 0x80..=0xbf] if can_follow(first, second) => 3,
        _ => 0,
    }
}

/// Whether a character of three or four bytes can begin with these two.
fn can_follow(first: u8, second: u8) -> bool {
    let (least, most) = match first {
        0xe0 => (0xa0, 0xbf),
        0xed => (0x80, 0x9f),
        0xf0 => (0x90, 0xbf),
        0xf4 => (0x80, 0x8f),
        0xe1..=0xf3 => (0x80, 0xbf),
        _ => return false,
    };
    least <= second && second <= most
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
        2031 => modes.color_scheme_reports,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the library says of `bytes`: the part at the end that more bytes could still make a character.
    fn unfinished(bytes: &[u8]) -> usize {
        let from = bytes.len().saturating_sub(3);
        (from..bytes.len())
            .find(|at| {
                let error = std::str::from_utf8(&bytes[*at..]).err();
                error.is_some_and(|it| it.valid_up_to() == 0 && it.error_len().is_none())
            })
            .map_or(0, |at| bytes.len() - at)
    }

    #[test]
    fn a_character_is_unfinished_only_if_more_bytes_can_finish_it() {
        for a in 0..=0xff {
            assert_eq!(incomplete_utf8_tail(&[a]), unfinished(&[a]), "{a:x}");
            for b in 0..=0xff {
                let bytes = [a, b];
                assert_eq!(
                    incomplete_utf8_tail(&bytes),
                    unfinished(&bytes),
                    "{bytes:x?}"
                );
                for c in 0..=0xff {
                    let bytes = [a, b, c];
                    assert_eq!(
                        incomplete_utf8_tail(&bytes),
                        unfinished(&bytes),
                        "{bytes:x?}"
                    );
                }
            }
        }
    }

    #[test]
    fn broken_bytes_at_the_end_leave_nothing_open() {
        for bytes in [&b"a\xe0\x80"[..], b"\xed\xa0", b"\xf0\x80\x80", b"\xf4\x90"] {
            let mut term = Terminal::new(20, 4, 0);
            term.feed(bytes, true, 0);
            assert!(!term.mid_sequence(), "{bytes:x?}");
        }
    }
}
