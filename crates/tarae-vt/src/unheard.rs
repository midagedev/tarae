//! What the scanner has no interest in, passed over at once instead of byte by byte: text and colours.
//!
//! Programs that write much write little else, and the tokenizer took longer for it than the core does to draw it.

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
/// A 1 in each byte.
const ONES: u64 = 0x0101_0101_0101_0101;

/// How many of `bytes`, which don't begin inside a sequence, hold nothing but text, controls other than BEL, and whole
/// sequences that set colours and the like (SGR, without a private marker). What comes after them doesn't begin inside a
/// sequence either.
pub(crate) fn unheard(bytes: &[u8]) -> usize {
    let mut at = 0;
    loop {
        at += text(&bytes[at..]);
        if !bytes[at..].starts_with(b"\x1b[") {
            return at;
        }
        let mut end = at + 2;
        while end < bytes.len() && (b'0'..=b';').contains(&bytes[end]) {
            end += 1;
        }
        // Another sequence, or one that isn't whole yet: the tokenizer's.
        if end == bytes.len() || bytes[end] != b'm' {
            return at;
        }
        at = end + 1;
    }
}

/// How many bytes come before the first ESC or BEL. Eight at a time, as most pieces of text are short.
fn text(bytes: &[u8]) -> usize {
    let mut at = 0;
    while let Some(word) = bytes[at..].first_chunk::<8>() {
        let word = u64::from_le_bytes(*word);
        let hits = zeros(word ^ (ONES * ESC as u64)) | zeros(word ^ (ONES * BEL as u64));
        if hits != 0 {
            return at + hits.trailing_zeros() as usize / 8;
        }
        at += 8;
    }
    while at < bytes.len() && bytes[at] != ESC && bytes[at] != BEL {
        at += 1;
    }
    at
}

/// The highest bit of each byte that is 0. One above such a byte may be marked as well, but none below the first.
const fn zeros(word: u64) -> u64 {
    word.wrapping_sub(ONES) & !word & (ONES << 7)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::{Token, Tokenizer};
    use proptest::prelude::*;

    /// What the scanner would make of `bytes`, without the tokens that it ignores.
    fn heard(bytes: &[u8], passes_over: bool) -> (Vec<(usize, String)>, bool) {
        let (mut tokens, mut out, mut at) = (Tokenizer::new(), Vec::new(), 0);
        while at < bytes.len() {
            if passes_over && !tokens.is_inside() {
                at += unheard(&bytes[at..]);
            }
            let (taken, token) = tokens.next(&bytes[at..]);
            at += taken;
            match token {
                None => break,
                Some(Token::Csi {
                    private: 0,
                    intermediates: [],
                    last: b'm',
                    ..
                }) => {}
                Some(token) => out.push((at, format!("{token:?}"))),
            }
        }
        (out, tokens.is_inside())
    }

    #[test]
    fn text_and_colours_are_passed_over_and_nothing_else() {
        let all =
            |bytes: &[u8]| assert_eq!(unheard(bytes), bytes.len(), "{}", bytes.escape_ascii());
        all(b"");
        all("plain text, 한글\r\n\tand more\x08\x18\x7f\u{9b}".as_bytes());
        all(b"\x1b[m\x1b[0m\x1b[38;5;12mred\x1b[4:3;58:2::1:2:3munder\x1b[0m");
        all(&b"x".repeat(100));
        for other in [
            &b"\x07"[..],
            b"\x1b",
            b"\x1b[",
            b"\x1b[38;5",
            b"\x1b[>4;2m",
            b"\x1b[?4m",
            b"\x1b[0 m",
            b"\x1b[1\x07m",
            b"\x1b[1\nm",
            b"\x1b[6n",
            b"\x1b]0;m\x07",
            b"\x1bc",
        ] {
            for before in [0, 1, 31, 32, 33, 70] {
                let bytes = [&b"a".repeat(before), &b"\x1b[1m"[..], other].concat();
                assert_eq!(unheard(&bytes), before + 4, "{}", bytes.escape_ascii());
            }
        }
    }

    #[test]
    fn text_ends_at_the_first_esc_or_bel() {
        for (stop, near) in [(ESC, BEL), (BEL, ESC)] {
            // Neighbours in value, which a borrow from the byte before could mark.
            for fill in [b'a', ESC + 1, BEL + 1, ESC - 1, 0, 0x80, 0xff] {
                for len in 0..40 {
                    let mut bytes = vec![fill; len];
                    assert_eq!(text(&bytes), len);
                    for at in (0..len).rev() {
                        bytes[at] = stop;
                        assert_eq!(text(&bytes), at);
                        bytes[at] = if at % 2 == 0 { near } else { stop };
                    }
                }
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]
        #[test]
        fn passing_over_changes_nothing_that_is_heard(
            parts in prop::collection::vec(prop_oneof![
                3 => prop::sample::select(vec![&b"\x1b[1;31m"[..], b"\x1b[m", b"\x1b[0", b"\x1b[>1m", b"\x1b[6n", b"\x1b]0;t",
                    b"\x07", b"\x1b\\", b"\x1b", b"\x18", b"\x1bP", b"\x1b_G", b"m", b"text that is longer than one block of bytes"])
                    .prop_map(<[u8]>::to_vec),
                1 => prop::collection::vec(prop::sample::select(b"\x1b[]?;:0159<=>$ mnhPX^_G\\\x07\x18\n".to_vec()), 0..12),
                1 => prop::collection::vec(any::<u8>(), 0..40),
            ], 0..24)
        ) {
            let bytes = parts.concat();
            prop_assert_eq!(heard(&bytes, true), heard(&bytes, false));
        }
    }
}
