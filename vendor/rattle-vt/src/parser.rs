//! Bytes to text, controls and sequences.
//!
//! The state machine is the one of DEC's terminals as described at <https://vt100.net/emu/dec_ansi_parser>, with
//! these changes: text is UTF-8, so C1 controls exist only in their 7-bit form; a colon separates subparameters; CAN and
//! SUB drop an OSC or DCS string; of the DCS strings only those that start with `$q` or `+q` are kept; and the other
//! strings (SOS, PM, APC) are skipped.
//!
//! All state between bytes is in [`Parser`], so it makes no difference how the input is cut into chunks.

/// How many parameters of a sequence are kept. The rest are dropped, and the sequence still runs.
pub(crate) const MAX_PARAMS: usize = 32;
const MAX_INTERMEDIATES: usize = 2;
/// How many bytes of an OSC or DCS string are kept.
pub(crate) const MAX_STRING: usize = 4096;

/// The longest run of characters other than ASCII that is given on at once.
const MAX_RUN: usize = 64;

/// The parameters of a control sequence. A missing one is 0.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Params {
    values: [u16; MAX_PARAMS],
    /// Bit `i` is set if a colon, not a semicolon, comes before parameter `i`.
    colons: u32,
    len: usize,
    /// A separator has asked for one more parameter than fits.
    full: bool,
}

impl Params {
    fn new() -> Params {
        Params {
            values: [0; MAX_PARAMS],
            colons: 0,
            len: 0,
            full: false,
        }
    }

    /// Starts anew. A value is set to 0 when its parameter starts, so what the last sequence left stays for now.
    fn clear(&mut self) {
        self.values[0] = 0;
        self.colons = 0;
        self.len = 0;
        self.full = false;
    }

    fn digit(&mut self, digit: u8) {
        if self.full {
            return;
        }
        self.len = self.len.max(1);
        let value = &mut self.values[self.len - 1];
        *value = value.saturating_mul(10).saturating_add(u16::from(digit));
    }

    fn separator(&mut self, colon: bool) {
        self.len = self.len.max(1);
        if self.len == MAX_PARAMS {
            self.full = true;
            return;
        }
        if colon {
            self.colons |= 1 << self.len;
        }
        self.values[self.len] = 0;
        self.len += 1;
    }

    /// How many parameters there are, counting subparameters.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Parameter `index`, or 0.
    pub(crate) fn get(&self, index: usize) -> u16 {
        if index < self.len {
            self.values[index]
        } else {
            0
        }
    }

    /// Parameter `index` as a count or a position that starts at 1.
    pub(crate) fn at_least_1(&self, index: usize) -> usize {
        usize::from(self.get(index).max(1))
    }

    /// The index after the last subparameter of the parameter at `start`.
    pub(crate) fn group_end(&self, start: usize) -> usize {
        let mut end = start + 1;
        while end < self.len && self.colons & (1 << end) != 0 {
            end += 1;
        }
        end
    }

    /// The parameters from `start` up to `end`.
    pub(crate) fn slice(&self, start: usize, end: usize) -> &[u16] {
        &self.values[start..end.min(self.len)]
    }
}

/// The bytes between the parameters and the final byte, or between ESC and the final byte.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Intermediates {
    bytes: [u8; MAX_INTERMEDIATES],
    len: usize,
    overflow: bool,
}

impl Intermediates {
    fn new() -> Intermediates {
        Intermediates {
            bytes: [0; MAX_INTERMEDIATES],
            len: 0,
            overflow: false,
        }
    }

    fn push(&mut self, byte: u8) {
        if self.len == MAX_INTERMEDIATES {
            self.overflow = true;
        } else {
            self.bytes[self.len] = byte;
            self.len += 1;
        }
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// What the parser finds.
pub(crate) trait Actions {
    /// A run of printable ASCII, never empty.
    fn print_ascii(&mut self, text: &[u8]);
    /// A run of any characters but C0 controls and DEL, never empty.
    fn print(&mut self, text: &[char]);
    /// A C0 control.
    fn control(&mut self, byte: u8);
    /// An escape sequence.
    fn escape(&mut self, intermediates: &[u8], last: u8);
    /// A control sequence. `private` is one of `<=>?`, or 0.
    fn csi(&mut self, private: u8, params: &Params, intermediates: &[u8], last: u8);
    /// An OSC string without its controls. `cut` says that more came than was kept.
    /// `bell` says that BEL ended it, not ESC.
    fn osc(&mut self, text: &[u8], cut: bool, bell: bool);
    /// A DCS string without its controls, if it starts with `$q` or `+q`.
    fn dcs(&mut self, text: &[u8]);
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
    /// OSC, which xterm also lets BEL end.
    Osc,
    /// DCS for as long as it can be one of those that count.
    Dcs,
    /// Another DCS, SOS, PM or APC.
    OtherString,
}

/// A character that is not complete yet.
#[derive(Clone, Copy, Debug)]
struct Partial {
    /// How many more bytes it needs. 0 if there is none.
    missing: u8,
    bits: u32,
    /// The range that the next byte has to be in.
    low: u8,
    high: u8,
}

const NO_PARTIAL: Partial = Partial {
    missing: 0,
    bits: 0,
    low: 0x80,
    high: 0xbf,
};

#[derive(Clone, Debug)]
pub(crate) struct Parser {
    state: State,
    partial: Partial,
    private: u8,
    params: Params,
    intermediates: Intermediates,
    /// What is kept of an OSC or DCS string.
    string: Vec<u8>,
    string_cut: bool,
}

impl Parser {
    pub(crate) fn new() -> Parser {
        Parser {
            state: State::Ground,
            partial: NO_PARTIAL,
            private: 0,
            params: Params::new(),
            intermediates: Intermediates::new(),
            string: Vec::new(),
            string_cut: false,
        }
    }

    pub(crate) fn feed<A: Actions>(&mut self, actions: &mut A, bytes: &[u8]) {
        let mut at = 0;
        while at < bytes.len() {
            if self.state == State::Ground && self.partial.missing == 0 {
                let run = ascii_run(&bytes[at..]);
                if run > 0 {
                    actions.print_ascii(&bytes[at..at + run]);
                    at += run;
                    continue;
                }
                if bytes[at] >= 0x80 {
                    let mut text = [' '; MAX_RUN];
                    let mut len = 0;
                    let mut rest = &bytes[at..];
                    while len < MAX_RUN
                        && let Some((ch, after)) = decode(rest)
                    {
                        text[len] = ch;
                        len += 1;
                        rest = after;
                    }
                    at = bytes.len() - rest.len();
                    if len > 0 {
                        actions.print(&text[..len]);
                        continue;
                    }
                }
            }
            self.byte(actions, bytes[at]);
            at += 1;
        }
    }

    fn byte<A: Actions>(&mut self, actions: &mut A, byte: u8) {
        if self.state == State::Ground {
            self.ground(actions, byte);
            return;
        }
        match byte {
            0x1b => {
                // It starts ST, and any other sequence ends the string too.
                if self.state == State::Osc {
                    self.end_osc(actions, false);
                } else if self.state == State::Dcs {
                    self.end_dcs(actions);
                }
                self.enter_escape();
            }
            // CAN and SUB end any sequence.
            0x18 | 0x1a => {
                self.state = State::Ground;
                actions.control(byte);
            }
            _ => self.in_sequence(actions, byte),
        }
    }

    fn enter_escape(&mut self) {
        self.state = State::Escape;
        self.private = 0;
        self.params.clear();
        self.intermediates = Intermediates::new();
    }

    /// Decodes UTF-8. Ill-formed input gives one U+FFFD for each maximal subpart, as the Unicode Standard recommends
    /// in section 3.9.
    fn ground<A: Actions>(&mut self, actions: &mut A, byte: u8) {
        if self.partial.missing > 0 {
            if byte >= self.partial.low && byte <= self.partial.high {
                let bits = (self.partial.bits << 6) | u32::from(byte & 0x3f);
                if self.partial.missing == 1 {
                    self.partial = NO_PARTIAL;
                    actions.print(&[char::from_u32(bits).unwrap_or(char::REPLACEMENT_CHARACTER)]);
                } else {
                    self.partial = Partial {
                        missing: self.partial.missing - 1,
                        bits,
                        ..NO_PARTIAL
                    };
                }
                return;
            }
            self.partial = NO_PARTIAL;
            actions.print(&[char::REPLACEMENT_CHARACTER]);
        }
        let (missing, bits, low, high) = match byte {
            0x1b => return self.enter_escape(),
            0x00..=0x1f => return actions.control(byte),
            0x20..=0x7e => return actions.print_ascii(&[byte]),
            0x7f => return,
            0xc2..=0xdf => (1, byte & 0x1f, 0x80, 0xbf),
            0xe0 => (2, 0, 0xa0, 0xbf),
            0xed => (2, 0x0d, 0x80, 0x9f),
            0xe1..=0xef => (2, byte & 0x0f, 0x80, 0xbf),
            0xf0 => (3, 0, 0x90, 0xbf),
            0xf1..=0xf3 => (3, byte & 0x07, 0x80, 0xbf),
            0xf4 => (3, 4, 0x80, 0x8f),
            _ => return actions.print(&[char::REPLACEMENT_CHARACTER]),
        };
        self.partial = Partial {
            missing,
            bits: u32::from(bits),
            low,
            high,
        };
    }

    /// A byte other than CAN, SUB and ESC, in any state but ground.
    fn in_sequence<A: Actions>(&mut self, actions: &mut A, byte: u8) {
        match self.state {
            State::Ground => {}
            State::Osc => match byte {
                0x07 => {
                    self.end_osc(actions, true);
                    self.state = State::Ground;
                }
                0x00..=0x1f => {}
                _ if self.string.len() < MAX_STRING => self.string.push(byte),
                _ => self.string_cut = true,
            },
            State::Dcs => {
                if byte >= 0x20 && self.string.len() < MAX_STRING {
                    self.string.push(byte);
                    if self.string.len() == 2 && !matches!(self.string[..], [b'$' | b'+', b'q']) {
                        self.string.clear();
                        self.state = State::OtherString;
                    }
                }
            }
            State::OtherString => {}
            _ if byte < 0x20 => actions.control(byte),
            // DEL and what isn't ASCII have no meaning inside a sequence.
            _ if byte >= 0x7f => {}
            State::Escape => match byte {
                0x20..=0x2f => {
                    self.intermediates.push(byte);
                    self.state = State::EscapeIntermediate;
                }
                b'[' => self.state = State::CsiEntry,
                b']' => {
                    self.string.clear();
                    self.string_cut = false;
                    self.state = State::Osc;
                }
                b'P' => {
                    self.string.clear();
                    self.state = State::Dcs;
                }
                b'X' | b'^' | b'_' => self.state = State::OtherString,
                _ => self.end_escape(actions, byte),
            },
            State::EscapeIntermediate => match byte {
                0x20..=0x2f => self.intermediates.push(byte),
                _ => self.end_escape(actions, byte),
            },
            State::CsiEntry | State::CsiParam => match byte {
                b'0'..=b'9' => {
                    self.params.digit(byte - b'0');
                    self.state = State::CsiParam;
                }
                b':' | b';' => {
                    self.params.separator(byte == b':');
                    self.state = State::CsiParam;
                }
                0x3c..=0x3f if self.state == State::CsiEntry => {
                    self.private = byte;
                    self.state = State::CsiParam;
                }
                0x3c..=0x3f => self.state = State::CsiIgnore,
                0x20..=0x2f => {
                    self.intermediates.push(byte);
                    self.state = State::CsiIntermediate;
                }
                _ => self.end_csi(actions, byte),
            },
            State::CsiIntermediate => match byte {
                0x20..=0x2f => self.intermediates.push(byte),
                0x30..=0x3f => self.state = State::CsiIgnore,
                _ => self.end_csi(actions, byte),
            },
            State::CsiIgnore => {
                if byte >= 0x40 {
                    self.state = State::Ground;
                }
            }
        }
    }

    fn end_escape<A: Actions>(&mut self, actions: &mut A, last: u8) {
        self.state = State::Ground;
        if !self.intermediates.overflow {
            actions.escape(self.intermediates.as_slice(), last);
        }
    }

    fn end_osc<A: Actions>(&mut self, actions: &mut A, bell: bool) {
        actions.osc(&self.string, self.string_cut, bell);
        self.string.clear();
        self.string_cut = false;
    }

    fn end_dcs<A: Actions>(&mut self, actions: &mut A) {
        if self.string.len() >= 2 {
            actions.dcs(&self.string);
        }
        self.string.clear();
    }

    fn end_csi<A: Actions>(&mut self, actions: &mut A, last: u8) {
        self.state = State::Ground;
        if !self.intermediates.overflow {
            actions.csi(
                self.private,
                &self.params,
                self.intermediates.as_slice(),
                last,
            );
        }
    }
}

/// The first character and what comes after it, if it is well-formed, complete, and not a control. Whatever else comes is
/// left to [`Parser::ground`].
fn decode(bytes: &[u8]) -> Option<(char, &[u8])> {
    let (point, least, rest) = match *bytes {
        [a @ 0x20..=0x7e, ref rest @ ..] => (a as u32, 0x20, rest),
        [a @ 0xc2..=0xdf, b @ 0x80..=0xbf, ref rest @ ..] => {
            let point = ((a & 0x1f) as u32) << 6 | (b & 0x3f) as u32;
            (point, 0x80, rest)
        }
        [
            a @ 0xe0..=0xef,
            b @ 0x80..=0xbf,
            c @ 0x80..=0xbf,
            ref rest @ ..,
        ] => {
            let point = ((a & 0x0f) as u32) << 12 | ((b & 0x3f) as u32) << 6 | (c & 0x3f) as u32;
            (point, 0x800, rest)
        }
        [
            a @ 0xf0..=0xf4,
            b @ 0x80..=0xbf,
            c @ 0x80..=0xbf,
            d @ 0x80..=0xbf,
            ref rest @ ..,
        ] => {
            let point = ((a & 0x07) as u32) << 18
                | ((b & 0x3f) as u32) << 12
                | ((c & 0x3f) as u32) << 6
                | (d & 0x3f) as u32;
            (point, 0x10000, rest)
        }
        _ => return None,
    };
    if point < least {
        return None;
    }
    Some((char::from_u32(point)?, rest))
}

/// How many of the first bytes are printable ASCII.
fn ascii_run(bytes: &[u8]) -> usize {
    let mut run = 0;
    for &byte in bytes {
        if !matches!(byte, 0x20..=0x7e) {
            break;
        }
        run += 1;
    }
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(String);

    impl Actions for Log {
        fn print_ascii(&mut self, text: &[u8]) {
            for &byte in text {
                self.print(&[char::from(byte)]);
            }
        }

        fn print(&mut self, text: &[char]) {
            self.0.extend(text);
        }

        fn control(&mut self, byte: u8) {
            self.0.push_str(&format!("<{byte:02x}>"));
        }

        fn escape(&mut self, intermediates: &[u8], last: u8) {
            self.0
                .push_str(&format!("<ESC {intermediates:?} {}>", char::from(last)));
        }

        fn csi(&mut self, private: u8, params: &Params, intermediates: &[u8], last: u8) {
            let mut text = String::new();
            for index in 0..params.len() {
                if index > 0 {
                    text.push(if params.colons & (1 << index) != 0 {
                        ':'
                    } else {
                        ';'
                    });
                }
                text.push_str(&params.get(index).to_string());
            }
            self.0.push_str(&format!(
                "<CSI {private} {text} {intermediates:?} {}>",
                char::from(last)
            ));
        }

        fn osc(&mut self, text: &[u8], cut: bool, bell: bool) {
            let text = String::from_utf8_lossy(text);
            let (cut, bell) = (if cut { " cut" } else { "" }, if bell { "" } else { " ST" });
            self.0.push_str(&format!("<OSC {text}{cut}{bell}>"));
        }

        fn dcs(&mut self, text: &[u8]) {
            self.0
                .push_str(&format!("<DCS {}>", String::from_utf8_lossy(text)));
        }
    }

    /// The log, checked to be the same for every way to cut the input in two and for single bytes.
    fn log(bytes: &[u8]) -> String {
        let run = |chunks: &[&[u8]]| {
            let mut parser = Parser::new();
            let mut log = Log::default();
            for chunk in chunks {
                parser.feed(&mut log, chunk);
            }
            log.0
        };
        let whole = run(&[bytes]);
        for at in 0..=bytes.len() {
            assert_eq!(run(&[&bytes[..at], &bytes[at..]]), whole, "cut at {at}");
        }
        assert_eq!(run(&bytes.chunks(1).collect::<Vec<_>>()), whole);
        whole
    }

    #[test]
    fn text_and_ill_formed_text() {
        assert_eq!(log("aé한😀\u{7f}b".as_bytes()), "aé한😀b");
        // The example of table 3-8 in the Unicode Standard.
        assert_eq!(
            log(b"\x61\xf1\x80\x80\xe1\x80\xc2\x62\x80\x63\x80\xbf\x64"),
            "a\u{fffd}\u{fffd}\u{fffd}b\u{fffd}c\u{fffd}\u{fffd}d"
        );
        assert_eq!(log(b"\xc0\xaf"), "\u{fffd}\u{fffd}");
        assert_eq!(log(b"\xed\xa0\x80"), "\u{fffd}\u{fffd}\u{fffd}");
        assert_eq!(log(b"\xe2\x82\x1b[m"), "\u{fffd}<CSI 0  [] m>");
        assert_eq!(log(b"\xe2\x82\n"), "\u{fffd}<0a>");
    }

    #[test]
    fn sequences() {
        assert_eq!(log(b"\x1b[m\x1b[;m"), "<CSI 0  [] m><CSI 0 0;0 [] m>");
        assert_eq!(log(b"\x1b[38:2::1:2:3;4m"), "<CSI 0 38:2:0:1:2:3;4 [] m>");
        assert_eq!(log(b"\x1b[?25$p"), "<CSI 63 25 [36] p>");
        assert_eq!(log(b"\x1b[99999A"), "<CSI 0 65535 [] A>");
        assert_eq!(log(b"\x1b(0\x1b7"), "<ESC [40] 0><ESC [] 7>");
        // A control inside a sequence runs at once.
        assert_eq!(log(b"\x1b[3\n1m"), "<0a><CSI 0 31 [] m>");
        // CAN and ESC cancel.
        assert_eq!(log(b"\x1b[3\x18m"), "<18>m");
        assert_eq!(log(b"\x1b[3\x1b[4m"), "<CSI 0 4 [] m>");
        // Malformed: a private marker or a digit where it can't be, and three intermediates.
        assert_eq!(log(b"\x1b[1?2mx\x1b[1 2mx\x1b[   qx\x1b   Fx"), "xxxx");
    }

    #[test]
    fn strings() {
        assert_eq!(log(b"\x1b]0;title\x07x"), "<OSC 0;title>x");
        assert_eq!(
            log("\x1b]0;제\n목\x1b\\x".as_bytes()),
            "<OSC 0;제목 ST><ESC [] \\>x"
        );
        // Another sequence ends it, and CAN drops it.
        assert_eq!(log(b"\x1b]0;a\x1b[mx"), "<OSC 0;a ST><CSI 0  [] m>x");
        assert_eq!(log(b"\x1b]0;a\x18x\x1b]b\x07"), "<18>x<OSC b>");
        assert_eq!(log("\x1bPq\x07한\n\x1b\\x".as_bytes()), "<ESC [] \\>x");
        assert_eq!(log(b"\x1b_Gi=1\x18x"), "<18>x");
        // Of DCS strings, only two kinds.
        assert_eq!(log(b"\x1bP$q\nm\x07\x1b\\x"), "<DCS $qm><ESC [] \\>x");
        assert_eq!(log(b"\x1bP+q41;42\x1b[m"), "<DCS +q41;42><CSI 0  [] m>");
        assert_eq!(log(b"\x1bP$qm\x18x"), "<18>x");
        assert_eq!(
            log(b"\x1bP$\x1b\\\x1bP1$qm\x1b\\x"),
            "<ESC [] \\><ESC [] \\>x"
        );
        assert_eq!(log(b"\x1bP$q\x1b\\x"), "<DCS $q><ESC [] \\>x");
    }

    #[test]
    fn long_strings_are_cut() {
        let kept = "a".repeat(MAX_STRING);
        for more in ["", "b", "bcd"] {
            let mut parser = Parser::new();
            let mut log = Log::default();
            parser.feed(&mut log, format!("\x1b]{kept}{more}").as_bytes());
            assert_eq!(parser.string.len(), MAX_STRING);
            parser.feed(&mut log, b"\x07\x1b]e\x07");
            let cut = if more.is_empty() { "" } else { " cut" };
            assert_eq!(log.0, format!("<OSC {kept}{cut}><OSC e>"));
        }
        let mut parser = Parser::new();
        let mut log = Log::default();
        parser.feed(&mut log, format!("\x1bP$q{kept}{kept}").as_bytes());
        assert_eq!(parser.string.len(), MAX_STRING);
        // One that doesn't count takes no room.
        parser.feed(&mut log, format!("\x18\x1bPq{kept}").as_bytes());
        assert_eq!((parser.string.len(), log.0.as_str()), (0, "<18>"));
    }

    #[test]
    fn extra_parameters_are_dropped() {
        let mut input = String::from("\x1b[");
        for index in 1..=40 {
            input.push_str(&format!("{index};"));
        }
        input.push('m');
        let kept: Vec<String> = (1..=MAX_PARAMS).map(|value| value.to_string()).collect();
        assert_eq!(
            log(input.as_bytes()),
            format!("<CSI 0 {} [] m>", kept.join(";"))
        );
    }
}
