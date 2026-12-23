//! What stands between a program's output and the terminal of a person who attached to it.
//!
//! A program asks its terminal questions: device attributes, cursor position, colours. tarae has already
//! answered them. If the person's terminal saw them too it would answer again, and the second answer would arrive
//! as keystrokes. So the questions are taken out of the stream; everything else passes byte for byte. Where a question
//! came in the middle of something, an end is left in its place, or what is on both sides of it would become one.

/// A string sequence longer than this (an image, say) is not a question. It stops being held back.
const HOLD_MAX: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum At {
    Ground,
    Esc,
    /// After an ESC and an intermediate, e.g. `ESC ( 0`. That is never a question: passing through until it ends.
    EscMore,
    Csi,
    /// OSC, DCS, APC, PM or SOS.
    Str,
    /// An ESC in one. It ends the string, be it the first half of the terminator or of something else.
    StrEsc,
    /// A string too long to be a question: passing through until it ends.
    LongStr,
}

pub struct QueryFilter {
    at: At,
    held: Vec<u8>,
    /// Whether what passed before the held bytes was in the middle of something, which their ESC ends.
    cut: bool,
    alt_screen: bool,
}

impl Default for QueryFilter {
    fn default() -> Self {
        QueryFilter {
            at: At::Ground,
            held: Vec::new(),
            cut: false,
            alt_screen: false,
        }
    }
}

impl QueryFilter {
    /// Whether the bytes passed so far leave the terminal on its alternate screen.
    pub fn alt_screen(&self) -> bool {
        self.alt_screen
    }

    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        for &b in bytes {
            self.byte(b, out);
        }
    }

    fn pass(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.held);
        self.at = At::Ground;
    }

    /// An ESC came: something begins.
    fn begin(&mut self, cut: bool) {
        self.held.push(0x1b);
        self.at = At::Esc;
        self.cut = cut;
    }

    /// Takes out what is held.
    fn drop_held(&mut self, out: &mut Vec<u8>) {
        self.held.clear();
        if self.cut {
            out.push(0x1b);
            out.push(b'\\');
        }
    }

    fn byte(&mut self, b: u8, out: &mut Vec<u8>) {
        match self.at {
            At::Ground => match b {
                0x1b => self.begin(false),
                // ENQ asks for the answerback string.
                0x05 => {}
                _ => out.push(b),
            },
            At::Esc => self.after_esc(b, out),
            At::EscMore => {
                if b == 0x1b {
                    self.begin(true);
                } else {
                    out.push(b);
                    if !(0x20..=0x2f).contains(&b) {
                        self.at = At::Ground;
                    }
                }
            }
            At::Csi => match b {
                0x1b => {
                    self.pass(out);
                    self.begin(true);
                }
                0x18 | 0x1a => {
                    self.held.push(b);
                    self.pass(out);
                }
                0x40..=0x7e => {
                    self.held.push(b);
                    if csi_asks(&self.held[2..]) {
                        self.drop_held(out);
                    } else {
                        self.note_screen();
                    }
                    self.pass(out);
                }
                _ => {
                    self.held.push(b);
                    if self.held.len() > HOLD_MAX {
                        self.pass(out);
                    }
                }
            },
            At::Str => {
                self.held.push(b);
                if b == 0x1b {
                    self.at = At::StrEsc;
                } else if b == 0x07 && self.held[1] == b']' {
                    self.end_string(1, out);
                    self.pass(out);
                } else if matches!(b, 0x18 | 0x1a) {
                    self.pass(out);
                } else if self.held.len() > HOLD_MAX {
                    self.pass(out);
                    self.at = At::LongStr;
                }
            }
            At::StrEsc => {
                if b == b'\\' {
                    self.held.push(b);
                    self.end_string(2, out);
                    self.pass(out);
                } else {
                    // A string that was cut off, and the beginning of what came after it.
                    let asked = self.end_string(1, out);
                    self.held.pop();
                    self.pass(out);
                    self.begin(!asked);
                    self.after_esc(b, out);
                }
            }
            At::LongStr => {
                if b == 0x1b {
                    self.begin(true);
                } else {
                    out.push(b);
                    if matches!(b, 0x07 | 0x18 | 0x1a) {
                        self.at = At::Ground;
                    }
                }
            }
        }
    }

    /// The byte after an ESC, which is all that is held.
    fn after_esc(&mut self, b: u8, out: &mut Vec<u8>) {
        if b == 0x1b {
            self.pass(out);
            self.begin(true);
            return;
        }
        self.held.push(b);
        match b {
            b'[' => self.at = At::Csi,
            b']' | b'P' | b'_' | b'^' | b'X' => self.at = At::Str,
            0x20..=0x2f => {
                self.pass(out);
                self.at = At::EscMore;
            }
            // DECID, the oldest way to ask what the terminal is.
            b'Z' => {
                self.drop_held(out);
                self.at = At::Ground;
            }
            _ => self.pass(out),
        }
    }

    /// The string that is held has ended, with this many bytes for its end. A question is taken out; says whether
    /// it was one.
    fn end_string(&mut self, end: usize, out: &mut Vec<u8>) -> bool {
        let asked = string_asks(self.held[1], &self.held[2..self.held.len() - end]);
        if asked {
            self.drop_held(out);
        }
        asked
    }

    fn note_screen(&mut self) {
        let body = &self.held[2..];
        let Some((&last, params)) = body.split_last() else {
            return;
        };
        let Some(params) = params.strip_prefix(b"?") else {
            return;
        };
        if matches!(last, b'h' | b'l')
            && params
                .split(|b| *b == b';')
                .any(|p| matches!(p, b"1049" | b"1047" | b"47"))
        {
            self.alt_screen = last == b'h';
        }
    }
}

/// `body` is everything after `ESC [`, final byte included.
fn csi_asks(body: &[u8]) -> bool {
    let Some((&last, rest)) = body.split_last() else {
        return false;
    };
    let mark = rest.first().copied().filter(|b| (b'<'..=b'?').contains(b));
    let inter = rest.last().copied().filter(|b| (0x20..=0x2f).contains(b));
    match (last, mark, inter) {
        // Device attributes, primary to tertiary.
        (b'c', _, None) => true,
        // Status and cursor position reports. `CSI > n` sets a key option instead.
        (b'n', mark, None) => mark != Some(b'>'),
        // The kitty keyboard flags in force.
        (b'u', Some(b'?'), None) => true,
        // Whether a mode is supported; presentation state.
        (b'p' | b'w', _, Some(b'$')) => true,
        // The terminal's name and version.
        (b'q', Some(b'>'), None) => true,
        (b'x', None, None) => true,
        // Graphics limits, key modifier options.
        (b'S' | b'm', Some(b'?'), None) => true,
        (b't', None, None) => {
            let first = rest.split(|b| *b == b';').next().unwrap_or(b"");
            matches!(
                first,
                b"11" | b"13" | b"14" | b"15" | b"16" | b"18" | b"19" | b"20" | b"21"
            )
        }
        _ => false,
    }
}

fn string_asks(kind: u8, body: &[u8]) -> bool {
    match kind {
        b'P' => body.starts_with(b"$q") || body.starts_with(b"+q"),
        b'_' => {
            let control = body.split(|b| *b == b';').next().unwrap_or(b"");
            control
                .strip_prefix(b"G")
                .is_some_and(|c| c.split(|b| *b == b',').any(|kv| kv == b"a=q"))
        }
        b']' => {
            let mut fields = body.split(|b| *b == b';');
            let number = fields.next().unwrap_or(b"");
            match number {
                b"0" | b"1" | b"2" | b"7" | b"8" | b"9" | b"133" | b"777" => false,
                b"1337" => fields.next().is_some_and(|f| {
                    f == b"ReportCellSize"
                        || f == b"Capabilities"
                        || f.starts_with(b"ReportVariable")
                }),
                b"99" => fields
                    .next()
                    .is_some_and(|f| f.split(|b| *b == b':').any(|kv| kv == b"p=?")),
                _ => fields.any(|f| f == b"?" || f.ends_with(b"=?")),
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn through(chunks: &[&[u8]]) -> Vec<u8> {
        let (mut f, mut out) = (QueryFilter::default(), Vec::new());
        for c in chunks {
            f.feed(c, &mut out);
        }
        out
    }

    #[test]
    fn questions_are_taken_out_and_what_is_around_them_is_not() {
        for q in [
            &b"\x1b[c"[..],
            b"\x1b[0c",
            b"\x1b[>c",
            b"\x1b[6n",
            b"\x1b[?6n",
            b"\x1b[?u",
            b"\x1b[?2026$p",
            b"\x1b[>0q",
            b"\x1b[14t",
            b"\x1b]10;?\x07",
            b"\x1b]11;?\x1b\\",
            b"\x1b]4;1;?\x07",
            b"\x1b]7501;?\x1b\\",
            b"\x1bP+q544e\x1b\\",
            b"\x1bP$qm\x1b\\",
            b"\x1b_Gi=31,a=q,s=1;AAAA\x1b\\",
            b"\x05",
        ] {
            let stream = [b"a", q, b"b"].concat();
            assert_eq!(
                through(&[&stream]),
                b"ab",
                "{:?}",
                q.escape_ascii().to_string()
            );
            // However the bytes were cut on the way.
            let cut: Vec<&[u8]> = stream.chunks(1).collect();
            assert_eq!(through(&cut), b"ab");
        }
    }

    #[test]
    fn everything_else_passes_byte_for_byte() {
        for s in [
            &b"\x1b[31mred\x1b[0m\r\n"[..],
            "한글 ❯ █".as_bytes(),
            b"\x1b[?1049h\x1b[2J\x1b[H\x1b[?25l",
            b"\x1b[>1u\x1b[<u\x1b[=0u",
            b"\x1b[>4;2m\x1b[>4n",
            b"\x1b[8;24;80t\x1b[22;2t",
            b"\x1b[2 q\x1b[!p\x1b(0\x1b=\x1b7",
            b"\x1b]2;is this it?\x07",
            b"\x1b]8;;http://example.com/?\x1b\\x\x1b]8;;\x1b\\",
            b"\x1b]52;c;aGk=\x07",
            b"\x1b_Ga=T,f=100;AAAA\x1b\\",
            b"\x1b\x1b[A",
        ] {
            assert_eq!(through(&[s]), s, "{}", s.escape_ascii());
        }
        let long = [b"\x1bPq", vec![b'?'; 20_000].as_slice(), b"\x1b\\after"].concat();
        assert_eq!(through(&[&long]), long);
    }

    /// A program that was killed in the middle of one, say. For a terminal, any ESC ends a string.
    #[test]
    fn a_string_that_was_cut_off_hides_no_question_and_holds_nothing_back() {
        let long = [b"\x1b]0;".as_slice(), &[b'x'; 5000]].concat();
        for (stream, passed) in [
            (&b"\x1b]0;tit\x1b[6n$ "[..], &b"\x1b]0;tit\x1b\\$ "[..]),
            (b"\x1b]0;tit\x1b[31m$ ", b"\x1b]0;tit\x1b[31m$ "),
            (b"\x1b]11;?\x1b[31m$ ", b"\x1b[31m$ "),
            (b"\x1b]0;tit\x1b\x1b[c$ ", b"\x1b]0;tit\x1b\x1b\\$ "),
            (b"\x1bPq\x1b]11;?\x07$ ", b"\x1bPq\x1b\\$ "),
            (b"\x1b(\x1b[c$ ", b"\x1b(\x1b\\$ "),
            // Not `ESC [ c`, which is a question.
            (b"\x1b\x1b[6n[c", b"\x1b\x1b\\[c"),
            (b"\x1b[\x1b[6nc", b"\x1b[\x1b\\c"),
            (b"\x1b    ", b"\x1b    "),
            (
                &[&long, &b"\x1b[6n$ "[..]].concat(),
                &[&long, &b"\x1b\\$ "[..]].concat(),
            ),
        ] {
            assert_eq!(through(&[stream]), passed, "{}", stream.escape_ascii());
            let cut: Vec<&[u8]> = stream.chunks(1).collect();
            assert_eq!(through(&cut), passed);
        }
    }

    /// Whole questions and pieces of them, in any order and however they are cut on the way: tarae's own emulator,
    /// which answers what it is asked, finds nothing to answer in what has passed. Not so for control characters
    /// in the middle of `ESC [ 6 n`: the emulator reads on, and the filter lets the pieces through as they are.
    #[test]
    fn nothing_that_tarae_answers_gets_through() {
        const PARTS: &[&[u8]] = &[
            b"\x1b",
            b"[",
            b"]",
            b"P",
            b"_G",
            b"(",
            b"\\",
            b"\x18",
            b"?",
            b">",
            b"$",
            b" ",
            b";",
            b"0",
            b"1",
            b"c",
            b"n",
            b"m",
            b"6n",
            b"5n",
            b"u",
            b"q",
            b"$p",
            b"x",
            b"t",
            b"14",
            b"18",
            b"10;?",
            b"4;1;?",
            b"7501;?",
            b"$qm",
            b"+q544e",
            b"a=q",
            b"i=1",
            b"\x1b[6n",
            b"\x1b]11;?\x07",
            b"\x1b\\",
            b"\x1b[?2026$p",
            b"text",
        ];
        let mut state = 1u64;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % below
        };
        let (mut asked, mut wrong) = (0, Vec::new());
        for _ in 0..200_000 {
            let mut stream = Vec::new();
            for _ in 0..1 + random(9) {
                stream.extend_from_slice(PARTS[random(PARTS.len())]);
            }
            let at = random(stream.len() + 1);
            let passed = through(&[&stream]);
            assert_eq!(through(&[&stream[..at], &stream[at..]]), passed);
            let answers = |bytes: &[u8]| {
                tarae_vt::Terminal::new(20, 5, 0)
                    .feed(bytes, true, 0)
                    .iter()
                    .any(|effect| matches!(effect, tarae_vt::Effect::Reply(_)))
            };
            asked += usize::from(answers(&stream));
            if answers(&passed) {
                wrong.push(passed.escape_ascii().to_string());
            }
        }
        wrong.sort_by_key(String::len);
        wrong.truncate(20);
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(asked > 10_000, "{asked}");
    }

    #[test]
    fn it_knows_which_screen_the_terminal_was_left_on() {
        let (mut f, mut out) = (QueryFilter::default(), Vec::new());
        f.feed(b"\x1b[?25l\x1b[?1049h", &mut out);
        assert!(f.alt_screen());
        f.feed(b"\x1b[?1049;25l", &mut out);
        assert!(!f.alt_screen());
    }
}
