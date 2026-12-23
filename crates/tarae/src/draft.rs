//! Whether a person has something half-written in the program's input box.
//!
//! tarae cannot see the box; it sees every key a person presses. Text typed since the last Enter or Ctrl-C counts as a
//! draft until as much was deleted again. Where it can't know how much a key deletes, or what else is in the box, it goes
//! on calling it a draft: a prompt refused for nothing is retried, a prompt pasted into the middle of someone's sentence
//! is not taken back.

#[derive(Default)]
pub struct Draft {
    /// Letters in the box, as far as known. None is no draft.
    letters: usize,
    /// Whether `letters` may be wrong, as after a paste, or with the cursor elsewhere than at the end.
    unsure: bool,
    /// Whether there is more than one line.
    lines: bool,
    in_paste: bool,
    /// The beginning of an escape sequence, or in a paste of what ends it, as far as it came: a read may end anywhere.
    held: Vec<u8>,
}

const PASTE_CLOSE: &[u8] = b"\x1b[201~";
/// Of a longer sequence only the beginning is kept.
const HELD_MAX: usize = 64;

impl Draft {
    pub fn present(&self) -> bool {
        self.letters > 0
    }

    pub fn clear(&mut self) {
        (self.letters, self.unsure, self.lines) = (0, false, false);
    }

    fn deleted(&mut self) {
        if !self.unsure {
            self.letters = self.letters.saturating_sub(1);
            if self.letters == 0 {
                self.clear();
            }
        }
    }

    /// Something happens to the text, and nobody here knows what.
    fn edited(&mut self) {
        self.unsure = self.letters > 0;
    }

    fn new_line(&mut self) {
        self.letters = self.letters.saturating_add(1);
        self.lines = true;
    }

    fn control(&mut self, b: u8) {
        match b {
            b'\r' | 0x03 => self.clear(),
            b'\n' => self.new_line(),
            0x08 | 0x7f => self.deleted(),
            // Everything before the cursor on its line.
            0x15 if !self.unsure && !self.lines => self.clear(),
            // What was cut or undone comes back.
            0x19 | 0x1f => {
                self.letters = self.letters.max(1);
                self.unsure = true;
            }
            _ => self.edited(),
        }
    }

    /// Reads what a person's terminal sent.
    pub fn typed(&mut self, bytes: &[u8]) {
        // An ESC that ended a read was the key, unless what follows makes it a sequence.
        let goes_on = matches!(bytes.first(), None | Some(b'[' | b'O'));
        if !self.in_paste && self.held.len() == 1 && !goes_on {
            self.held.clear();
        }
        for &b in bytes {
            if self.in_paste {
                self.pasted(b);
            } else {
                self.key(b);
            }
        }
    }

    /// Reads what a person's terminal sent as the answer to a question: it is no text, but a paste may end in it.
    pub fn answered(&mut self, bytes: &[u8]) {
        let before = (self.letters, self.unsure, self.lines);
        self.typed(bytes);
        (self.letters, self.unsure, self.lines) = before;
    }

    fn pasted(&mut self, b: u8) {
        if b == PASTE_CLOSE[self.held.len()] {
            self.held.push(b);
            if self.held.len() == PASTE_CLOSE.len() {
                self.held.clear();
                self.in_paste = false;
            }
            return;
        }
        (self.letters, self.unsure) = (self.letters.max(1), true);
        self.held.clear();
        if b == 0x1b {
            self.held.push(b);
        }
    }

    /// Arrows, mouse and focus reports are not text; a key spelled the kitty way (`CSI code ; modifiers u`) may be.
    fn key(&mut self, b: u8) {
        if b == 0x1b {
            self.held.clear();
            self.held.push(b);
            return;
        }
        match self.held.len() {
            0 => match b {
                0x20..=0x7e | 0xc0.. => self.letters = self.letters.saturating_add(1),
                // The rest of a letter.
                0x80..=0xbf => {}
                _ => self.control(b),
            },
            1 if matches!(b, b'[' | b'O') => self.held.push(b),
            // Alt and a key.
            1 => {
                self.held.clear();
                if b == b'\r' {
                    self.new_line();
                } else {
                    self.edited();
                }
            }
            _ if self.held[1] == b'O' => {
                self.held.clear();
                self.edited();
            }
            _ if (0x40..=0x7e).contains(&b) => {
                let held = std::mem::take(&mut self.held);
                match b {
                    b'u' => self.kitty(&held[2..]),
                    b'~' if held[2..] == *b"200" => self.in_paste = true,
                    // The keys that move the cursor, or delete after it.
                    b'~' | b'A'..=b'H' => self.edited(),
                    _ => {}
                }
            }
            n if n < HELD_MAX => self.held.push(b),
            _ => {}
        }
    }

    fn kitty(&mut self, body: &[u8]) {
        let Ok(body) = std::str::from_utf8(body) else {
            return;
        };
        let mut fields = body.split(';');
        let number = |s: Option<&str>| s.and_then(|s| s.split(':').next()?.parse::<u32>().ok());
        let Some(code) = number(fields.next()) else {
            return;
        };
        let second = fields.next();
        // A key that was let go.
        if second.and_then(|s| s.split(':').nth(1)) == Some("3") {
            return;
        }
        let modifiers = number(second).unwrap_or(1).saturating_sub(1);
        let (shift, other) = (modifiers & 1 != 0, modifiers & 0b11_1110 != 0);
        match code {
            13 if !shift && !other => self.clear(),
            13 => self.new_line(),
            99 if modifiers & 0b100 != 0 => self.clear(),
            97..=122 if modifiers & 0b11_1111 == 0b100 => self.control(code as u8 - 96),
            127 if !other => self.deleted(),
            // The private-use block holds keys such as F13 and the modifiers themselves.
            32..=126 | 128..=57343 if !other => self.letters = self.letters.saturating_add(1),
            9 | 32..=57343 => self.edited(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(input: &[&[u8]]) -> bool {
        let mut d = Draft::default();
        for i in input {
            d.typed(i);
        }
        d.present()
    }

    #[test]
    fn text_is_a_draft_until_it_is_sent_or_dropped() {
        assert!(after(&[b"fix the"]));
        assert!(after(&["한".as_bytes()]));
        assert!(!after(&[b"fix it\r"]));
        assert!(!after(&[b"fix it", b"\x03"]));
        assert!(after(&[b"one\r", b"two"]));
    }

    #[test]
    fn what_was_all_deleted_again_is_no_draft() {
        assert!(!after(&[b"ab\x7f", b"\x7f"]));
        assert!(!after(&["한글\x7f\x7f".as_bytes()]));
        assert!(!after(&[b"abc\x15"]));
        assert!(!after(&[b"a\x1b\r\x7f\x7f"]));
        assert!(!after(&[b"\x1b[97u\x1b[97;1:3u\x1b[127u\x1b[127;1:3u"]));
        assert!(!after(&[b"abc\x1b[117;5u"]));
        assert!(!after(&[b"\x7f\x7f"]));
        assert!(after(&[b"\x7f\x7fa"]));
        assert!(after(&[b"ab\x7f"]));
        assert!(after(&["한글\x7f".as_bytes()]));
    }

    #[test]
    fn it_stays_a_draft_where_nobody_knows_what_was_deleted() {
        for input in [
            // With the cursor at the start there is nothing before it to delete.
            &b"ab\x01\x7f\x7f"[..],
            b"ab\x1b[D\x7f\x7f",
            b"ab\x1bOH\x7f\x7f",
            b"ab\x1b[H\x15",
            // Completed to more than what was typed.
            b"/he\t\x7f\x7f\x7f",
            b"one two\x17",
            b"one\ntwo\x15",
            b"\x1b[200~ab\x1b[201~\x7f\x7f",
            b"ab\x15\x19",
            b"a\x7f\x1f",
            b"ab\x1b[127;1:3u\x1b[127;1:3u",
        ] {
            assert!(after(&[input]), "{}", input.escape_ascii());
        }
        assert!(!after(&[b"ab\x01\x7f\r"]));
        assert!(!after(&[b"ab\x01\r", b"c\x7f"]));
    }

    #[test]
    fn moving_about_is_not_writing() {
        assert!(!after(&[
            b"\x1b[A\x1b[B\x1bOC\x1b[I\x1b[<0;10;5M\x1b[<0;10;5m\t"
        ]));
        assert!(!after(&[b"\x1bf\x1b"]));
    }

    #[test]
    fn a_paste_is_a_draft_whatever_line_ends_it_holds() {
        assert!(after(&[b"\x1b[200~one\rtwo\r\x1b[201~"]));
        assert!(after(&[b"\x1b[200~one\r", b"two\r\x1b[201~"]));
        assert!(!after(&[b"\x1b[200~one\x1b[201~\r"]));
    }

    #[test]
    fn keys_spelled_the_kitty_way_mean_the_same() {
        assert!(after(&[b"\x1b[97u"]));
        assert!(after(&[b"\x1b[97;2u"]));
        assert!(!after(&[b"\x1b[97;5u"]));
        assert!(!after(&[b"x\x1b[13u"]));
        assert!(after(&[b"x\x1b[13;2u"]));
        assert!(!after(&[b"x\x1b[99;5u"]));
    }

    /// A terminal hands over a long paste in pieces, and the kernel cuts them anywhere.
    #[test]
    fn it_makes_no_difference_where_the_input_is_cut() {
        for (input, draft) in [
            (&b"\x1b[200~one\rtwo\x1b[201~\r"[..], false),
            (b"\x1b[200~one\r\x1b[201~", true),
            (b"x\x1b[200~a\x1b[201\x1b[201~\r", false),
            (b"\x1b[<0;10;5M\x1b[A", false),
            (b"x\x1b[13;2u", true),
            (b"x\x1b[13u", false),
            (b"\x1bOC", false),
        ] {
            for a in 0..=input.len() {
                for b in a..=input.len() {
                    let pieces = [&input[..a], &input[a..b], &input[b..]];
                    assert_eq!(
                        after(&pieces),
                        draft,
                        "{:?}",
                        pieces.map(|p| p.escape_ascii().to_string())
                    );
                }
            }
        }
    }

    /// The end of a read tells the Escape key from Alt and a letter.
    #[test]
    fn an_escape_key_hides_nothing_that_is_typed_after_it() {
        assert!(!after(&[b"x\x1b", b"\r"]));
        assert!(after(&[b"\x1b", b"y"]));
        assert!(!after(&[b"\x1by"]));
        assert!(!after(&[b"\x1b\x1b[A"]));
    }

    #[test]
    fn an_answer_is_no_draft_but_a_paste_can_end_in_it() {
        let mut d = Draft::default();
        d.answered(b"y");
        assert!(!d.present());
        d.typed(b"\x1b[200~one");
        d.answered(b"\x1b[201~\r");
        assert!(d.present());
        d.typed(b"\r");
        assert!(!d.present());
    }
}
