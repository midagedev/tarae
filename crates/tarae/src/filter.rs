//! What stands between a program's output and the terminal of a person who attached to it.
//!
//! A program asks its terminal questions: device attributes, cursor position, colours. tarae has already
//! answered them. If the person's terminal saw them too it would answer again, and the second answer would arrive
//! as keystrokes. So the questions are taken out of the stream; everything else passes byte for byte.

/// A string sequence longer than this (an image, say) is not a question. It stops being held back.
const HOLD_MAX: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum At {
    Ground,
    Esc,
    /// ESC with an intermediate, e.g. `ESC ( 0`.
    EscMore,
    Csi,
    /// OSC, DCS, APC, PM or SOS; `true` once an ESC inside it may be opening the terminator.
    Str(bool),
    /// A string too long to be a question: passing through until it ends.
    LongStr(bool),
}

pub struct QueryFilter {
    at: At,
    held: Vec<u8>,
    alt_screen: bool,
}

impl Default for QueryFilter {
    fn default() -> Self {
        QueryFilter {
            at: At::Ground,
            held: Vec::new(),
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

    fn byte(&mut self, b: u8, out: &mut Vec<u8>) {
        match self.at {
            At::Ground => match b {
                0x1b => {
                    self.held.push(b);
                    self.at = At::Esc;
                }
                // ENQ asks for the answerback string.
                0x05 => {}
                _ => out.push(b),
            },
            At::Esc => {
                if b == 0x1b {
                    out.append(&mut self.held);
                    self.held.push(b);
                    return;
                }
                self.held.push(b);
                match b {
                    b'[' => self.at = At::Csi,
                    b']' | b'P' | b'_' | b'^' | b'X' => self.at = At::Str(false),
                    0x20..=0x2f => self.at = At::EscMore,
                    // DECID, the oldest way to ask what the terminal is.
                    b'Z' => {
                        self.held.clear();
                        self.at = At::Ground;
                    }
                    _ => self.pass(out),
                }
            }
            At::EscMore => {
                self.held.push(b);
                if !(0x20..=0x2f).contains(&b) {
                    self.pass(out);
                }
            }
            At::Csi => match b {
                0x1b => {
                    self.pass(out);
                    self.held.push(b);
                    self.at = At::Esc;
                }
                0x18 | 0x1a => {
                    self.held.push(b);
                    self.pass(out);
                }
                0x40..=0x7e => {
                    self.held.push(b);
                    if csi_asks(&self.held[2..]) {
                        self.held.clear();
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
            At::Str(esc) => {
                self.held.push(b);
                let bel = b == 0x07 && self.held[1] == b']';
                if bel || (esc && b == b'\\') {
                    let end = self.held.len() - if bel { 1 } else { 2 };
                    if string_asks(self.held[1], &self.held[2..end]) {
                        self.held.clear();
                    }
                    self.pass(out);
                } else if matches!(b, 0x18 | 0x1a) {
                    self.pass(out);
                } else if self.held.len() > HOLD_MAX {
                    out.append(&mut self.held);
                    self.at = At::LongStr(b == 0x1b);
                } else {
                    self.at = At::Str(b == 0x1b);
                }
            }
            At::LongStr(esc) => {
                out.push(b);
                self.at = if b == 0x07 || (esc && b == b'\\') || matches!(b, 0x18 | 0x1a) {
                    At::Ground
                } else {
                    At::LongStr(b == 0x1b)
                };
            }
        }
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

    #[test]
    fn it_knows_which_screen_the_terminal_was_left_on() {
        let (mut f, mut out) = (QueryFilter::default(), Vec::new());
        f.feed(b"\x1b[?25l\x1b[?1049h", &mut out);
        assert!(f.alt_screen());
        f.feed(b"\x1b[?1049;25l", &mut out);
        assert!(!f.alt_screen());
    }
}
