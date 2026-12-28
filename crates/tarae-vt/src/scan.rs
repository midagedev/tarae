//! The narrow scanner: a second pass over the same bytes for what an emulator core ignores or would answer in
//! its own voice — status, titles, notifications, and the queries a terminal owes a reply to.
//!
//! It reads the tokens of [`crate::token`], which end where the core's sequences end. When a token needs the
//! core's state to be answered (the cursor position, a mode), [`ScanState::token`] returns a [`Deferred`];
//! `Terminal::feed` brings the core up to that byte and resolves it.

use crate::status::{Osc7501, PromptMark, QUERY_REPLY, StatusTable};
use crate::token::{Params, Token};
use crate::{DefaultColors, Effect, ProgramStatus};

const MAX_TITLE_STACK: usize = 64;
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The version of yeoul, which doesn't say it itself. A test holds it to the one in Cargo.lock.
const YEOUL: &str = "0.1.1";

/// Work that needs the core to have consumed everything up to and including the sequence that asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Deferred {
    /// `CSI 6 n` / `CSI ? 6 n`.
    CursorPosition { private: bool },
    /// `CSI Ps $ p` / `CSI ? Ps $ p`.
    ModeReport { private: bool, mode: u16 },
    /// `CSI ? u`.
    KittyKeyboard,
    /// `CSI 18 t`.
    TextAreaSize,
    /// `CSI 14 t` for the text area, `CSI 16 t` for a cell.
    PixelSize { cell: bool },
    /// A command of kitty's graphics protocol, which the core answers.
    Graphics,
    /// `CSI > flags u`: a push onto the kitty keyboard stack. The one sequence the core is not handed whole:
    /// `Terminal::feed` holds its final byte back until it has decided whether the stack may grow.
    KittyPush,
    /// The sequence may have changed a mode.
    ModesMayHaveChanged,
}

/// What the scanner remembers between sequences.
#[derive(Clone)]
pub(crate) struct ScanState {
    pub title: String,
    title_stack: Vec<String>,
    pub cwd: Option<String>,
    pub status: StatusTable,
    /// The status last announced, so an [`Effect::Status`] is emitted only on change.
    pub announced: ProgramStatus,
    pub colors: DefaultColors,
    /// Whether programs are told that they can show pictures.
    pub images: bool,
}

impl ScanState {
    pub(crate) fn new() -> ScanState {
        ScanState {
            title: String::new(),
            title_stack: Vec::new(),
            cwd: None,
            status: StatusTable::default(),
            announced: ProgramStatus::default(),
            colors: DefaultColors::default(),
            images: false,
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

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// What is left of a title goes out again in a snapshot, where some terminals take U+009C for its end and U+009B for the
/// start of a sequence.
fn without_controls(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

/// `text` up to the first semicolon, and what comes after it if there is one.
fn split(text: &[u8]) -> (&[u8], Option<&[u8]>) {
    let mut at = 0;
    while at < text.len() {
        if text[at] == b';' {
            return (&text[..at], Some(&text[at + 1..]));
        }
        at += 1;
    }
    (text, None)
}

/// `file://host/path%20with` → `/path with`. Anything that is not a path stays unreported.
fn cwd_from_url(url: &str) -> Option<String> {
    Some(text(&percent_decoded(path_of(url)?.as_bytes())))
}

/// The path of a URL, or all of a text that is no URL, if it begins with a slash.
fn path_of(url: &str) -> Option<&str> {
    let path = match url.split_once("://") {
        Some((_scheme, rest)) => &rest[rest.find('/')?..],
        None => url,
    };
    path.starts_with('/').then_some(path)
}

/// Each `%` with two hex digits is the byte that they give. Any other stays as it is.
fn percent_decoded(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match (bytes[at], hex_at(bytes, at + 1), hex_at(bytes, at + 2)) {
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
    out
}

/// The value of the hex digit at `index`, if one is there.
fn hex_at(bytes: &[u8], index: usize) -> Option<u32> {
    char::from(*bytes.get(index)?).to_digit(16)
}

/// The answer to XTVERSION. Programs know by the name which pictures a terminal can place, so with pictures it is that of the
/// terminal that draws them: such a client has yeoul too. One without can be any terminal.
fn name_reply(images: bool) -> Vec<u8> {
    if images {
        format!("\x1bP>|yeoul {YEOUL}\x1b\\").into_bytes()
    } else {
        format!("\x1bP>|tarae {VERSION}\x1b\\").into_bytes()
    }
}

/// Where the effects of a token go.
pub(crate) struct Sink<'a> {
    pub out: &'a mut Vec<Effect>,
    /// Whether the bytes were just produced. Replies exist only for live bytes.
    pub live: bool,
}

impl Sink<'_> {
    fn reply(&mut self, bytes: Vec<u8>) {
        if self.live {
            self.out.push(Effect::Reply(bytes));
        }
    }

    /// A reply that ends the way its question did.
    fn reply_osc(&mut self, text: &str, bell: bool) {
        let end = if bell { "\x07" } else { "\x1b\\" };
        self.reply(format!("\x1b]{text}{end}").into_bytes());
    }
}

impl ScanState {
    /// Takes in one token. Returns what is left to do once the core has consumed it too.
    pub(crate) fn token(&mut self, token: Token<'_>, sink: &mut Sink<'_>) -> Option<Deferred> {
        match token {
            Token::Bell => {
                sink.out.push(Effect::Bell);
                None
            }
            Token::Graphics => (sink.live && self.images).then_some(Deferred::Graphics),
            Token::Osc { text, bell } => {
                self.osc(text, bell, sink);
                None
            }
            Token::Csi {
                private,
                params,
                intermediates,
                last,
            } => {
                let deferred = self.csi(private, params, intermediates, last, sink)?;
                let query = matches!(
                    deferred,
                    Deferred::CursorPosition { .. }
                        | Deferred::ModeReport { .. }
                        | Deferred::KittyKeyboard
                        | Deferred::TextAreaSize
                        | Deferred::PixelSize { .. }
                );
                // Nothing to work out for a query that gets no reply.
                (sink.live || !query).then_some(deferred)
            }
            Token::Escape {
                intermediates: [],
                last,
            } => self.escape(last, sink),
            Token::Escape { .. } => None,
        }
    }

    fn color_query(&self, first: u16, params: &[u8], bell: bool, sink: &mut Sink<'_>) {
        // `OSC 10 ; ? ; ?` asks for 10 and 11: each further parameter addresses the next colour.
        for (number, param) in (first..=12).zip(params.split(|byte| *byte == b';')) {
            let (r, g, b) = match number {
                10 => self.colors.foreground,
                11 => self.colors.background,
                _ => self.colors.cursor,
            };
            if param == b"?" {
                let rgb = format!("{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}");
                sink.reply_osc(&format!("{number};rgb:{rgb}"), bell);
            }
        }
    }

    fn prompt_mark(&mut self, params: &[u8], sink: &mut Sink<'_>) {
        let (kind, rest) = split(params);
        let mark = match kind.first() {
            Some(b'A') => PromptMark::PromptStart,
            Some(b'B') => PromptMark::CommandStart,
            Some(b'C') => PromptMark::OutputStart,
            Some(b'D') => PromptMark::CommandEnd {
                exit_code: rest
                    .and_then(|rest| std::str::from_utf8(split(rest).0).ok())
                    .and_then(|code| code.parse().ok()),
            },
            _ => return,
        };
        sink.out.push(Effect::PromptMark(mark));
        self.status.prompt_mark(mark);
        self.announce_status(sink.out);
    }

    fn osc(&mut self, whole: &[u8], bell: bool, sink: &mut Sink<'_>) {
        let (number, rest) = split(whole);
        let Some(rest) = rest else {
            return;
        };
        match number {
            b"0" | b"2" => self.set_title(without_controls(&text(rest)), sink.out),
            b"7" => {
                if let Some(cwd) = cwd_from_url(&text(rest))
                    && self.cwd.as_deref() != Some(cwd.as_str())
                {
                    self.cwd = Some(cwd.clone());
                    sink.out.push(Effect::Cwd(cwd));
                }
            }
            // `OSC 9 ; 4 ; …` is the ConEmu progress report, not a notification.
            b"9" if split(rest).0 != b"4" => sink.out.push(Effect::Notification {
                title: None,
                body: text(rest),
            }),
            b"777" => {
                if let (b"notify", Some(rest)) = split(rest) {
                    let (title, body) = match split(rest) {
                        (title, Some(body)) => (Some(text(title)), text(body)),
                        (body, None) => (None, text(body)),
                    };
                    sink.out.push(Effect::Notification { title, body });
                }
            }
            b"133" => self.prompt_mark(rest, sink),
            b"7501" => match self.status.osc_7501(rest) {
                Osc7501::Query => sink.reply_osc(&format!("7501;{QUERY_REPLY}"), bell),
                Osc7501::Report => self.announce_status(sink.out),
                Osc7501::Ignored => {}
            },
            b"7577" if sink.live => sink.out.push(Effect::Resume(rest.to_vec())),
            b"10" => self.color_query(10, rest, bell, sink),
            b"11" => self.color_query(11, rest, bell, sink),
            b"12" => self.color_query(12, rest, bell, sink),
            _ => {}
        }
    }

    fn csi(
        &mut self,
        private: u8,
        params: Params<'_>,
        intermediates: &[u8],
        last: u8,
        sink: &mut Sink<'_>,
    ) -> Option<Deferred> {
        let first = params.get(0);
        match (private, intermediates, last) {
            // A VT220 with colour, and with sixel.
            (0, [], b'c') if first == 0 && self.images => {
                sink.reply(b"\x1b[?62;4;22c".to_vec());
            }
            (0, [], b'c') if first == 0 => sink.reply(b"\x1b[?62;22c".to_vec()),
            (b'>', [], b'c') if first == 0 => sink.reply(b"\x1b[>1;0;0c".to_vec()),
            (0, [], b'n') if first == 5 => sink.reply(b"\x1b[0n".to_vec()),
            (b'?', [], b'n') if first == 996 => {
                if let Some(dark) = self.colors.dark {
                    sink.reply(crate::dark_report(dark).to_vec());
                }
            }
            (0 | b'?', [], b'n') if first == 6 => {
                return Some(Deferred::CursorPosition {
                    private: private != 0,
                });
            }
            (0 | b'?', [b'$'], b'p') => {
                return Some(Deferred::ModeReport {
                    private: private != 0,
                    mode: first,
                });
            }
            // XTSMGRAPHICS: how many colours a sixel picture can have, and how large it can be, to be read only.
            (b'?', [], b'S') if self.images && matches!(first, 1 | 2) => {
                let most = if first == 1 { "1024" } else { "10000;10000" };
                sink.reply(match params.get(1) {
                    1 | 4 => format!("\x1b[?{first};0;{most}S").into_bytes(),
                    _ => format!("\x1b[?{first};3S").into_bytes(),
                });
            }
            (b'>', [], b'q') if first == 0 => sink.reply(name_reply(self.images)),
            (b'?', [], b'u') => return Some(Deferred::KittyKeyboard),
            (b'>', [], b'u') => return Some(Deferred::KittyPush),
            // Modes set, saved ones brought back (XTRESTORE), and what comes back with a saved cursor or a soft
            // reset.
            (b'<' | b'=' | 0, [], b'u')
            | (0 | b'?', [], b'h' | b'l')
            | (b'?', [], b'r')
            | (0, [b'!'], b'p') => return Some(Deferred::ModesMayHaveChanged),
            (0, [], b't') => match first {
                14 | 16 => return Some(Deferred::PixelSize { cell: first == 16 }),
                18 => return Some(Deferred::TextAreaSize),
                22 if matches!(params.get(1), 0 | 2) => {
                    if self.title_stack.len() == MAX_TITLE_STACK {
                        self.title_stack.remove(0);
                    }
                    self.title_stack.push(self.title.clone());
                }
                23 => {
                    if let Some(title) = self.title_stack.pop() {
                        self.set_title(title, sink.out);
                    }
                }
                _ => {}
            },
            _ => {}
        }
        None
    }

    fn escape(&mut self, last: u8, sink: &mut Sink<'_>) -> Option<Deferred> {
        match last {
            // RIS: everything the stream set is gone, including what only the scanner knows.
            b'c' => {
                self.title_stack.clear();
                self.set_title(String::new(), sink.out);
                self.status.reset();
                self.announce_status(sink.out);
                Some(Deferred::ModesMayHaveChanged)
            }
            // DECRC brings origin mode back with the cursor.
            b'=' | b'>' | b'8' => Some(Deferred::ModesMayHaveChanged),
            _ => None,
        }
    }
}
