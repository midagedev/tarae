//! Whether a person has something half-written in the program's input box.
//!
//! tarae cannot see the box; it sees every key an attached person presses. Text typed since the last Enter or
//! Ctrl-C counts as a draft, even if it was all deleted again: a prompt refused for nothing is retried, a prompt
//! pasted into the middle of someone's sentence is not taken back.

#[derive(Default)]
pub struct Draft {
    present: bool,
    in_paste: bool,
}

const PASTE_OPEN: &[u8] = b"\x1b[200~";
const PASTE_CLOSE: &[u8] = b"\x1b[201~";

impl Draft {
    pub fn present(&self) -> bool {
        self.present
    }

    pub fn clear(&mut self) {
        self.present = false;
    }

    /// Reads what a person's terminal sent.
    pub fn typed(&mut self, bytes: &[u8]) {
        let mut at = 0;
        while at < bytes.len() {
            let rest = &bytes[at..];
            if rest.starts_with(PASTE_CLOSE) {
                self.in_paste = false;
                at += PASTE_CLOSE.len();
            } else if rest.starts_with(PASTE_OPEN) {
                self.in_paste = true;
                at += PASTE_OPEN.len();
            } else if self.in_paste {
                self.present = true;
                at += 1;
            } else if rest[0] == 0x1b {
                at += self.escape(rest);
            } else {
                match rest[0] {
                    b'\r' | 0x03 => self.present = false,
                    0x20..=0x7e | 0x80.. => self.present = true,
                    _ => {}
                }
                at += 1;
            }
        }
    }

    /// Reads one escape sequence and returns its length. Arrows, mouse and focus reports are not text; a key
    /// spelled the kitty way (`CSI code ; modifiers u`) may be.
    fn escape(&mut self, seq: &[u8]) -> usize {
        match seq.get(1) {
            Some(b'[') => {
                let Some(end) = seq[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
                    return seq.len();
                };
                if seq[2 + end] == b'u' {
                    self.kitty(&seq[2..2 + end]);
                }
                end + 3
            }
            Some(b'O') => 3.min(seq.len()),
            Some(_) => 2,
            None => 1,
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
}
