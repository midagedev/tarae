//! Whether a person has something half-written in the program's input box.
//!
//! tarae cannot see the box; it sees every key an attached person presses. Text typed since the last Enter or
//! Ctrl-C counts as a draft, even if it was all deleted again: a prompt refused for nothing is retried, a prompt
//! pasted into the middle of someone's sentence is not taken back.

#[derive(Default)]
pub struct Draft {
    present: bool,
    in_paste: bool,
    /// The beginning of an escape sequence, or in a paste of what ends it, as far as it came: a read may end anywhere.
    held: Vec<u8>,
}

const PASTE_CLOSE: &[u8] = b"\x1b[201~";
/// Of a longer sequence only the beginning is kept.
const HELD_MAX: usize = 64;

impl Draft {
    pub fn present(&self) -> bool {
        self.present
    }

    pub fn clear(&mut self) {
        self.present = false;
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
        let present = self.present;
        self.typed(bytes);
        self.present = present;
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
        self.present = true;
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
                b'\r' | 0x03 => self.present = false,
                0x20..=0x7e | 0x80.. => self.present = true,
                _ => {}
            },
            1 if matches!(b, b'[' | b'O') => self.held.push(b),
            // Alt and a letter.
            1 => self.held.clear(),
            _ if self.held[1] == b'O' => self.held.clear(),
            _ if (0x40..=0x7e).contains(&b) => {
                let held = std::mem::take(&mut self.held);
                match b {
                    b'u' => self.kitty(&held[2..]),
                    b'~' => self.in_paste = held[2..] == *b"200",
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
        let modifiers = number(fields.next()).unwrap_or(1).saturating_sub(1);
        let (shift, other) = (modifiers & 1 != 0, modifiers & 0b11_1110 != 0);
        match code {
            13 if !shift && !other => self.present = false,
            99 if modifiers & 0b100 != 0 => self.present = false,
            // The private-use block holds keys such as F13 and the modifiers themselves.
            32..=126 | 128..=57343 if !other => self.present = true,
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
