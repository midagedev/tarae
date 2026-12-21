//! The narrow scanner: a second pass over the same bytes for what an emulator core ignores or would answer in
//! its own voice — status, titles, notifications, and the queries a terminal owes a reply to.
//!
//! It is driven by the same `vte` tokenizer as the core, so both passes agree on where every sequence ends. When
//! a sequence needs the core's state to be answered (the cursor position, a mode), the scanner stops right after
//! it; `Terminal::feed` brings the core up to that byte and resolves the [`Deferred`].

use vte::{Params, Perform};

use crate::status::{Osc7501, PromptMark, QUERY_REPLY, StatusTable};
use crate::{DefaultColors, Effect, ProgramStatus};

const MAX_TITLE_STACK: usize = 64;

/// Work that needs the core to have consumed everything up to and including the sequence that asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Deferred {
    /// `CSI 6 n` / `CSI ? 6 n`.
    CursorPosition { private: bool },
    /// `CSI Ps $ p` / `CSI ? Ps $ p`.
    ModeReport { private: bool, mode: u16 },
    /// `CSI ? u`.
    KittyKeyboard,
    /// `CSI > flags u`: a push onto the kitty keyboard stack. The one sequence the core is not handed whole:
    /// `Terminal::feed` holds its final byte back until it has decided whether the stack may grow.
    KittyPush { flags: u8 },
    /// The sequence may have changed a mode.
    ModesMayHaveChanged,
}

/// What the scanner remembers between sequences.
pub(crate) struct ScanState {
    pub title: String,
    title_stack: Vec<String>,
    pub cwd: Option<String>,
    pub status: StatusTable,
    /// The status last announced, so an [`Effect::Status`] is emitted only on change.
    pub announced: ProgramStatus,
    pub synchronized_output: bool,
    /// The scrolling region as `(top, bottom)`, 0-based and inclusive, when it is not the whole screen. The core
    /// keeps its own and does not show it; this is the shadow the snapshot emits.
    pub scroll_region: Option<(u16, u16)>,
    /// The kitty keyboard stack of the active screen, and of the other one. Shadows of the core's, which it
    /// does not show; `Terminal::feed` swaps them when the alternate screen is entered or left.
    pub kitty_stack: Vec<u8>,
    pub kitty_stack_inactive: Vec<u8>,
    pub cols: u16,
    pub rows: u16,
    pub colors: DefaultColors,
    /// Set by every tokenizer report that can only come from outside a sequence, or that ends one.
    pub saw_ground: bool,
}

impl ScanState {
    pub(crate) fn new(cols: u16, rows: u16) -> ScanState {
        ScanState {
            title: String::new(),
            title_stack: Vec::new(),
            cwd: None,
            status: StatusTable::default(),
            announced: ProgramStatus::default(),
            synchronized_output: false,
            scroll_region: None,
            kitty_stack: Vec::new(),
            kitty_stack_inactive: Vec::new(),
            cols,
            rows,
            colors: DefaultColors::default(),
            saw_ground: false,
        }
    }

    /// Announces the aggregated status if it is not the one announced last.
    pub(crate) fn announce_status(&mut self, out: &mut Vec<Effect>) {
        let status = self.status.aggregate();
        if status != self.announced {
            self.announced = status.clone();
            out.push(Effect::Status(status));
        }
    }

    fn set_title(&mut self, title: String, out: &mut Vec<Effect>) {
        if title != self.title {
            self.title.clone_from(&title);
            out.push(Effect::Title(title));
        }
    }
}

pub(crate) struct Scanner<'a> {
    pub state: &'a mut ScanState,
    pub out: &'a mut Vec<Effect>,
    /// Whether the bytes were just produced. Replies exist only for live bytes.
    pub live: bool,
    pub stop: Option<Deferred>,
}

fn join(params: &[&[u8]]) -> String {
    String::from_utf8_lossy(&params.join(&b';')).into_owned()
}

fn terminator(bell_terminated: bool) -> &'static [u8] {
    if bell_terminated { b"\x07" } else { b"\x1b\\" }
}

/// `file://host/path%20with` → `/path with`. Anything that is not a path stays unreported.
fn cwd_from_url(url: &str) -> Option<String> {
    let rest = match url.split_once("://") {
        Some((_scheme, rest)) => &rest[rest.find('/')?..],
        None => url,
    };
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |index: usize| {
            bytes
                .get(index)
                .and_then(|byte| char::from(*byte).to_digit(16))
        };
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push(u8::try_from(high * 16 + low).unwrap_or(b'?'));
                at += 3;
            }
            (byte, _, _) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

impl Scanner<'_> {
    fn reply(&mut self, bytes: impl Into<Vec<u8>>) {
        if self.live {
            self.out.push(Effect::Reply(bytes.into()));
        }
    }

    /// Stops the scan for a query whose answer needs the core. Nothing to stop for when no reply will be sent.
    fn defer_query(&mut self, deferred: Deferred) {
        if self.live {
            self.stop = Some(deferred);
        }
    }

    fn color_query(&mut self, first: u16, params: &[&[u8]], bell_terminated: bool) {
        // `OSC 10 ; ? ; ?` asks for 10 and 11: each further parameter addresses the next colour.
        for (number, param) in (first..).zip(params) {
            let (r, g, b) = match number {
                10 => self.state.colors.foreground,
                11 => self.state.colors.background,
                12 => self.state.colors.cursor,
                _ => break,
            };
            if *param == b"?" {
                let mut reply =
                    format!("\x1b]{number};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
                        .into_bytes();
                reply.extend_from_slice(terminator(bell_terminated));
                self.reply(reply);
            }
        }
    }

    fn prompt_mark(&mut self, params: &[&[u8]]) {
        let mark = match params.first().and_then(|param| param.first()) {
            Some(b'A') => PromptMark::PromptStart,
            Some(b'B') => PromptMark::CommandStart,
            Some(b'C') => PromptMark::OutputStart,
            Some(b'D') => PromptMark::CommandEnd {
                exit_code: params
                    .get(1)
                    .and_then(|code| std::str::from_utf8(code).ok())
                    .and_then(|code| code.parse().ok()),
            },
            _ => return,
        };
        self.out.push(Effect::PromptMark(mark));
        self.state.status.prompt_mark(mark);
        self.state.announce_status(self.out);
    }
}

impl Perform for Scanner<'_> {
    fn print(&mut self, _c: char) {
        self.state.saw_ground = true;
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.out.push(Effect::Bell),
            // CAN and SUB abort whatever sequence is open.
            0x18 | 0x1a => self.state.saw_ground = true,
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        // Ended by BEL, the OSC is over. Ended by ST, the tokenizer has seen ST's ESC and still waits for
        // its backslash.
        self.state.saw_ground = bell_terminated;
        let Some((number, rest)) = params.split_first() else {
            return;
        };
        match *number {
            b"0" | b"2" if !rest.is_empty() => self.state.set_title(join(rest), self.out),
            b"7" => {
                if let Some(cwd) = cwd_from_url(&join(rest))
                    && self.state.cwd.as_deref() != Some(&cwd)
                {
                    self.state.cwd = Some(cwd.clone());
                    self.out.push(Effect::Cwd(cwd));
                }
            }
            // `OSC 9 ; 4 ; …` is the ConEmu progress report, not a notification.
            b"9" if !rest.is_empty() && rest[0] != b"4" => self.out.push(Effect::Notification {
                title: None,
                body: join(rest),
            }),
            b"777" if rest.len() >= 2 && rest[0] == b"notify" => {
                let (title, body) = if rest.len() == 2 {
                    (None, join(&rest[1..]))
                } else {
                    (Some(join(&rest[1..2])), join(&rest[2..]))
                };
                self.out.push(Effect::Notification { title, body });
            }
            b"133" => self.prompt_mark(rest),
            b"7501" => match self.state.status.osc_7501(&rest.join(&b';')) {
                Osc7501::Query => {
                    let mut reply = format!("\x1b]7501;{QUERY_REPLY}").into_bytes();
                    reply.extend_from_slice(terminator(bell_terminated));
                    self.reply(reply);
                }
                Osc7501::Report => self.state.announce_status(self.out),
                Osc7501::Ignored => {}
            },
            b"10" => self.color_query(10, rest, bell_terminated),
            b"11" => self.color_query(11, rest, bell_terminated),
            b"12" => self.color_query(12, rest, bell_terminated),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        self.state.saw_ground = true;
        if ignore {
            return;
        }
        let mut values = params.iter().map(|param| param[0]);
        let first = values.next().unwrap_or(0);
        match (action, intermediates) {
            ('c', []) if first == 0 => self.reply(b"\x1b[?62;22c"),
            ('c', [b'>']) if first == 0 => self.reply(b"\x1b[>1;0;0c"),
            ('n', []) if first == 5 => self.reply(b"\x1b[0n"),
            ('n', []) if first == 6 => {
                self.defer_query(Deferred::CursorPosition { private: false })
            }
            ('n', [b'?']) if first == 6 => {
                self.defer_query(Deferred::CursorPosition { private: true })
            }
            ('p', [b'?', b'$']) => self.defer_query(Deferred::ModeReport {
                private: true,
                mode: first,
            }),
            ('p', [b'$']) => self.defer_query(Deferred::ModeReport {
                private: false,
                mode: first,
            }),
            ('q', [b'>']) if first == 0 => {
                self.reply(format!("\x1bP>|tarae {}\x1b\\", env!("CARGO_PKG_VERSION")));
            }
            ('u', [b'?']) => self.defer_query(Deferred::KittyKeyboard),
            ('u', [b'>']) => {
                self.stop = Some(Deferred::KittyPush {
                    flags: u8::try_from(first & 0x1f).unwrap_or(0),
                });
            }
            ('u', [b'<']) => {
                let keep = self
                    .state
                    .kitty_stack
                    .len()
                    .saturating_sub(usize::from(first.max(1)));
                self.state.kitty_stack.truncate(keep);
                self.stop = Some(Deferred::ModesMayHaveChanged);
            }
            ('u', [b'=']) => self.stop = Some(Deferred::ModesMayHaveChanged),
            ('h' | 'l', [b'?']) => {
                if std::iter::once(first)
                    .chain(values)
                    .any(|mode| mode == 2026)
                {
                    self.state.synchronized_output = action == 'h';
                }
                self.stop = Some(Deferred::ModesMayHaveChanged);
            }
            ('h' | 'l', []) => self.stop = Some(Deferred::ModesMayHaveChanged),
            ('r', []) => {
                // The same arithmetic as the core's DECSTBM, so the shadow cannot drift from it.
                let rows = self.state.rows;
                let top = first.max(1);
                let bottom = values.next().filter(|bottom| *bottom != 0).unwrap_or(rows);
                if top < bottom {
                    let region = (top.min(rows + 1) - 1, bottom.min(rows) - 1);
                    let whole = region.0 == 0 && region.1 + 1 >= rows;
                    self.state.scroll_region = if whole || region.0 > region.1 {
                        None
                    } else {
                        Some(region)
                    };
                }
            }
            ('t', []) => match first {
                18 => self.reply(format!("\x1b[8;{};{}t", self.state.rows, self.state.cols)),
                22 if matches!(values.next().unwrap_or(0), 0 | 2) => {
                    if self.state.title_stack.len() == MAX_TITLE_STACK {
                        self.state.title_stack.remove(0);
                    }
                    self.state.title_stack.push(self.state.title.clone());
                }
                23 => {
                    if let Some(title) = self.state.title_stack.pop() {
                        self.state.set_title(title, self.out);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        self.state.saw_ground = true;
        if ignore || !intermediates.is_empty() {
            return;
        }
        match byte {
            // RIS: everything the stream set is gone, including what only the scanner knows.
            b'c' => {
                self.state.title_stack.clear();
                self.state.set_title(String::new(), self.out);
                self.state.synchronized_output = false;
                self.state.scroll_region = None;
                self.state.kitty_stack.clear();
                self.state.kitty_stack_inactive.clear();
                self.state.status.reset();
                self.state.announce_status(self.out);
                self.stop = Some(Deferred::ModesMayHaveChanged);
            }
            b'=' | b'>' => self.stop = Some(Deferred::ModesMayHaveChanged),
            _ => {}
        }
    }

    fn terminated(&self) -> bool {
        self.stop.is_some()
    }
}
