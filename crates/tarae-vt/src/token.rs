//! Terminal bytes cut into the tokens the scanner reads.
//!
//! The rules are the emulator core's (`yeoul`, `parser.rs`), so that both passes agree on where every sequence
//! ends: C1 controls exist only in their 7-bit form, a control inside a sequence runs at once, CAN and SUB drop
//! whatever is open, and any ESC ends a string.

/// How many parameters of a sequence are kept. The rest are dropped, and the sequence still counts.
const MAX_PARAMS: usize = 32;
const MAX_INTERMEDIATES: usize = 2;
/// An OSC longer than this is none that anyone here reads. It is skipped, not cut: half a path is another path.
const MAX_OSC: usize = 16 << 10;

/// What the scanner wants to know about. Text, and controls other than BEL, are passed over.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Token<'a> {
    /// BEL, other than the one that ends an OSC.
    Bell,
    Escape {
        intermediates: &'a [u8],
        last: u8,
    },
    Csi {
        /// One of `<=>?`, or 0.
        private: u8,
        /// Missing ones are 0. Subparameters count like parameters.
        params: Params<'a>,
        intermediates: &'a [u8],
        last: u8,
    },
    Osc {
        text: &'a [u8],
        /// Ended by BEL, not by an ESC.
        bell: bool,
    },
    /// The end of an APC that starts with `G`, a command of kitty's graphics protocol. The core reads those.
    Graphics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Params<'a>(&'a [u16]);

impl Params<'_> {
    /// Parameter `index`, or 0.
    pub(crate) fn get(self, index: usize) -> u16 {
        self.0.get(index).copied().unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    Osc,
    /// An APC, before its first byte.
    Apc,
    Graphics,
    /// DCS, SOS, PM or another APC.
    OtherString,
}

#[derive(Clone)]
pub(crate) struct Tokenizer {
    state: State,
    private: u8,
    params: [u16; MAX_PARAMS],
    params_len: usize,
    /// A separator has asked for one more parameter than fits.
    params_full: bool,
    intermediates: [u8; MAX_INTERMEDIATES],
    intermediates_len: usize,
    intermediates_overflow: bool,
    osc: Vec<u8>,
    osc_too_long: bool,
}

/// What ended, before its parts are borrowed for the token.
enum End {
    Bell,
    Escape(u8),
    Csi(u8),
    Osc { bell: bool },
    Graphics,
}

impl Tokenizer {
    pub(crate) fn new() -> Tokenizer {
        Tokenizer {
            state: State::Ground,
            private: 0,
            params: [0; MAX_PARAMS],
            params_len: 0,
            params_full: false,
            intermediates: [0; MAX_INTERMEDIATES],
            intermediates_len: 0,
            intermediates_overflow: false,
            osc: Vec::new(),
            osc_too_long: false,
        }
    }

    /// Whether the bytes so far end inside a sequence.
    pub(crate) fn is_inside(&self) -> bool {
        self.state != State::Ground
    }

    /// Reads up to and including the byte that completes a token. Returns how many bytes that took, and the token,
    /// or `None` once all bytes are read. An OSC that ESC ends is complete at that ESC.
    pub(crate) fn next(&mut self, bytes: &[u8]) -> (usize, Option<Token<'_>>) {
        let mut at = 0;
        while at < bytes.len() {
            if self.state == State::Ground {
                // Nearly all bytes of nearly all streams go by here.
                while at < bytes.len() && bytes[at] != 0x1b && bytes[at] != 0x07 {
                    at += 1;
                }
                if at == bytes.len() {
                    break;
                }
            }
            let end = self.byte(bytes[at]);
            at += 1;
            if let Some(end) = end {
                return (at, Some(self.token(end)));
            }
        }
        (at, None)
    }

    fn token(&self, end: End) -> Token<'_> {
        let intermediates = &self.intermediates[..self.intermediates_len];
        match end {
            End::Bell => Token::Bell,
            End::Escape(last) => Token::Escape {
                intermediates,
                last,
            },
            End::Csi(last) => Token::Csi {
                private: self.private,
                params: Params(&self.params[..self.params_len]),
                intermediates,
                last,
            },
            End::Osc { bell } => Token::Osc {
                text: &self.osc,
                bell,
            },
            End::Graphics => Token::Graphics,
        }
    }

    fn byte(&mut self, byte: u8) -> Option<End> {
        match byte {
            0x1b => {
                let ended = match self.state {
                    State::Osc if !self.osc_too_long => Some(End::Osc { bell: false }),
                    State::Graphics => Some(End::Graphics),
                    _ => None,
                };
                self.state = State::Escape;
                self.private = 0;
                self.params_len = 0;
                self.params_full = false;
                self.intermediates_len = 0;
                self.intermediates_overflow = false;
                ended
            }
            0x18 | 0x1a => {
                self.state = State::Ground;
                None
            }
            _ => self.in_state(byte),
        }
    }

    /// A byte other than ESC, CAN and SUB.
    fn in_state(&mut self, byte: u8) -> Option<End> {
        match self.state {
            State::Osc => {
                match byte {
                    0x07 => {
                        self.state = State::Ground;
                        return (!self.osc_too_long).then_some(End::Osc { bell: true });
                    }
                    0x00..=0x1f => {}
                    _ if self.osc.len() < MAX_OSC => self.osc.push(byte),
                    _ => self.osc_too_long = true,
                }
                return None;
            }
            State::OtherString | State::Graphics => return None,
            State::Apc => {
                match byte {
                    0x00..=0x1f => {}
                    b'G' => self.state = State::Graphics,
                    _ => self.state = State::OtherString,
                }
                return None;
            }
            _ if byte == 0x07 => return Some(End::Bell),
            // Other controls inside a sequence are the core's; DEL and what is not ASCII mean nothing there.
            _ if !(0x20..0x7f).contains(&byte) => return None,
            State::Ground => {}
            State::Escape => match byte {
                0x20..=0x2f => {
                    self.intermediate(byte);
                    self.state = State::EscapeIntermediate;
                }
                b'[' => self.state = State::CsiEntry,
                b']' => {
                    self.osc.clear();
                    self.osc_too_long = false;
                    self.state = State::Osc;
                }
                b'_' => self.state = State::Apc,
                b'P' | b'X' | b'^' => self.state = State::OtherString,
                _ => return self.end(End::Escape(byte)),
            },
            State::EscapeIntermediate => match byte {
                0x20..=0x2f => self.intermediate(byte),
                _ => return self.end(End::Escape(byte)),
            },
            State::CsiEntry | State::CsiParam => match byte {
                b'0'..=b'9' => {
                    self.digit(byte - b'0');
                    self.state = State::CsiParam;
                }
                b':' | b';' => {
                    self.separator();
                    self.state = State::CsiParam;
                }
                0x3c..=0x3f if self.state == State::CsiEntry => {
                    self.private = byte;
                    self.state = State::CsiParam;
                }
                0x3c..=0x3f => self.state = State::CsiIgnore,
                0x20..=0x2f => {
                    self.intermediate(byte);
                    self.state = State::CsiIntermediate;
                }
                _ => return self.end(End::Csi(byte)),
            },
            State::CsiIntermediate => match byte {
                0x20..=0x2f => self.intermediate(byte),
                0x30..=0x3f => self.state = State::CsiIgnore,
                _ => return self.end(End::Csi(byte)),
            },
            State::CsiIgnore => {
                if byte >= 0x40 {
                    self.state = State::Ground;
                }
            }
        }
        None
    }

    fn end(&mut self, end: End) -> Option<End> {
        self.state = State::Ground;
        (!self.intermediates_overflow).then_some(end)
    }

    fn intermediate(&mut self, byte: u8) {
        if self.intermediates_len == MAX_INTERMEDIATES {
            self.intermediates_overflow = true;
        } else {
            self.intermediates[self.intermediates_len] = byte;
            self.intermediates_len += 1;
        }
    }

    fn digit(&mut self, digit: u8) {
        if self.params_full {
            return;
        }
        if self.params_len == 0 {
            self.params[0] = 0;
            self.params_len = 1;
        }
        let value = &mut self.params[self.params_len - 1];
        *value = value.saturating_mul(10).saturating_add(u16::from(digit));
    }

    fn separator(&mut self) {
        if self.params_len == 0 {
            self.params[0] = 0;
            self.params_len = 1;
        }
        if self.params_len == MAX_PARAMS {
            self.params_full = true;
            return;
        }
        self.params[self.params_len] = 0;
        self.params_len += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tokens, checked to be the same for single bytes.
    fn tokens(bytes: &[u8]) -> Vec<String> {
        let whole = read(&[bytes]);
        let single: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(read(&single), whole, "byte by byte");
        whole
    }

    fn read(chunks: &[&[u8]]) -> Vec<String> {
        let mut tokenizer = Tokenizer::new();
        let mut out = Vec::new();
        for chunk in chunks {
            let mut at = 0;
            while at < chunk.len() {
                let (taken, token) = tokenizer.next(&chunk[at..]);
                at += taken;
                out.extend(token.map(|token| match token {
                    Token::Bell => "bell".to_owned(),
                    Token::Escape {
                        intermediates,
                        last,
                    } => format!("esc {}{}", intermediates.escape_ascii(), char::from(last)),
                    Token::Csi {
                        private,
                        params,
                        intermediates,
                        last,
                    } => format!(
                        "csi {} {:?} {}{}",
                        private.escape_ascii(),
                        params.0,
                        intermediates.escape_ascii(),
                        char::from(last)
                    ),
                    Token::Osc { text, bell } => {
                        let end = if bell { "bel" } else { "st" };
                        format!("osc {} {end}", String::from_utf8_lossy(text))
                    }
                    Token::Graphics => "graphics".to_owned(),
                }));
            }
        }
        out
    }

    #[test]
    fn sequences_end_where_the_core_ends_them() {
        assert_eq!(tokens("한a\u{9b}m\r\n".as_bytes()), [""; 0]);
        assert_eq!(
            tokens(b"\x1b[m\x1b[;m\x1b[?25$p\x1b[4:3;1m\x1b[99999A"),
            [
                "csi \\x00 [] m",
                "csi \\x00 [0, 0] m",
                "csi ? [25] $p",
                "csi \\x00 [4, 3, 1] m",
                "csi \\x00 [65535] A"
            ]
        );
        assert_eq!(tokens(b"\x1b(0\x1b7"), ["esc (0", "esc 7"]);
        assert_eq!(tokens(b"\x1b[3\x071m"), ["bell", "csi \\x00 [31] m"]);
        assert_eq!(
            tokens(b"\x1b[3\x18m\x1b[3\x1b[4m"),
            ["csi \\x00 [4] m"],
            "CAN and ESC cancel"
        );
        assert_eq!(tokens(b"\x1b[1?2mx\x1b[1 2mx\x1b[   qx\x1b   Fx"), [""; 0]);
    }

    #[test]
    fn strings() {
        assert_eq!(
            tokens("\x1b]0;제\n목\x1b\\x\x1b]2;b\x07\x07".as_bytes()),
            ["osc 0;제목 st", "esc \\", "osc 2;b bel", "bell"]
        );
        assert_eq!(
            tokens(b"\x1b]0;a\x1b[mx\x1b]0;b\x18x"),
            ["osc 0;a st", "csi \\x00 [] m"],
            "another sequence ends it, CAN drops it"
        );
        assert_eq!(tokens(b"\x1bP$qm\x07\x1b\\\x1b_Gi=1\x18"), ["esc \\"]);
        assert_eq!(
            tokens(b"\x1b_\nGi=1;\x07AA\x1b\\\x1b_xG\x1b\\"),
            ["graphics", "esc \\", "esc \\"]
        );
        for (len, count) in [(MAX_OSC, 2), (MAX_OSC + 1, 1)] {
            let long = format!("\x1b]{}\x07\x1b]e\x07", "a".repeat(len));
            assert_eq!(read(&[long.as_bytes()]).len(), count, "{len} bytes");
        }
    }

    #[test]
    fn extra_parameters_are_dropped() {
        let input = format!("\x1b[{}m", "7;".repeat(40));
        assert_eq!(
            tokens(input.as_bytes()),
            [format!("csi \\x00 {:?} m", [7; MAX_PARAMS])]
        );
    }
}
