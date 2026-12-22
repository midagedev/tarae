//! How many columns a character takes.

use crate::width_table::{WIDE, ZERO};
use std::cmp::Ordering;

/// The version of the Unicode data behind [`char_width`].
pub const UNICODE_VERSION: &str = crate::width_table::UNICODE_VERSION;

/// Nearly all characters that are in use come before this one.
const COMMON: usize = 0x20000;

/// The widths of the code points below [`COMMON`], two bits for each. Looking in the ranges took about half of the time
/// for Korean text.
static WIDTHS: [u64; COMMON / 32] = widths();

const fn widths() -> [u64; COMMON / 32] {
    let mut widths = [0x5555_5555_5555_5555; COMMON / 32];
    set(&mut widths, &ZERO, 0);
    set(&mut widths, &WIDE, 2);
    widths
}

const fn set(widths: &mut [u64; COMMON / 32], table: &[(u32, u32)], width: u64) {
    let mut at = 0;
    while at < table.len() {
        let (first, last) = table[at];
        let mut point = first as usize;
        while point <= last as usize && point < COMMON {
            let shift = point % 32 * 2;
            widths[point / 32] = widths[point / 32] & !(3 << shift) | width << shift;
            point += 1;
        }
        at += 1;
    }
}

fn contains(table: &[(u32, u32)], point: u32) -> bool {
    table
        .binary_search_by(|&(first, last)| {
            if last < point {
                Ordering::Less
            } else if first > point {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

/// The columns `ch` takes on screen: 0, 1 or 2. Control characters are 0.
///
/// Each character counts by itself. An emoji with joiners takes the sum of its parts, unless mode 2027 is on
/// ([`crate::Modes::grapheme_clusters`]).
#[inline]
#[must_use]
pub fn char_width(ch: char) -> usize {
    let point = ch as u32;
    if matches!(point, 0..0x20 | 0x7f..0xa0) {
        0
    } else if point < 0x300 {
        // The one entry of either table below U+0300 is the soft hyphen, which terminals draw.
        1
    } else if let Some(widths) = WIDTHS.get(point as usize / 32) {
        (widths >> (point % 32 * 2) & 3) as usize
    } else if contains(&WIDE, point) {
        2
    } else if contains(&ZERO, point) {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_and_disjoint() {
        for table in [&WIDE[..], &ZERO[..]] {
            for pair in table.windows(2) {
                assert!(pair[0].1 < pair[1].0);
            }
            assert!(table.iter().all(|&(first, last)| first <= last));
        }
        for &(first, last) in &WIDE {
            assert!(!contains(&ZERO, first) && !contains(&ZERO, last));
        }
        assert!(WIDE[0].0 >= 0x300);
        assert_eq!(ZERO[0], (0xad, 0xad));
        assert!(ZERO[1].0 >= 0x300);
    }

    #[test]
    fn the_table_has_what_the_ranges_have() {
        for ch in '\u{300}'..=char::MAX {
            let point = u32::from(ch);
            let width = match (contains(&ZERO, point), contains(&WIDE, point)) {
                (true, _) => 0,
                (_, true) => 2,
                _ => 1,
            };
            assert_eq!(char_width(ch), width, "{ch:?}");
        }
    }

    #[test]
    fn samples() {
        for (ch, width) in [
            ('a', 1),
            ('\u{ad}', 1),
            ('é', 1),
            ('\u{301}', 0),
            ('\u{200d}', 0),
            ('\u{fe0f}', 0),
            ('한', 2),
            ('\u{1161}', 0),
            ('Ａ', 2),
            ('😀', 2),
            ('\u{3fffd}', 2),
            ('\u{7f}', 0),
            ('\u{9b}', 0),
        ] {
            assert_eq!(char_width(ch), width, "{ch:?}");
        }
    }
}
