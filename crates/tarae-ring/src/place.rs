//! Where bytes go and which of them are still whole: the ring's arithmetic, apart from the memory that it is about.
//!
//! What these functions promise is stated and proved in `proof/ring`.

use crate::ring::Lapped;

/// The oldest position that no write has touched, finished or in progress.
#[inline]
pub(crate) fn floor(claim: u64, head: u64, ring: usize) -> u64 {
    claim.max(head).saturating_sub(ring as u64)
}

/// How many bytes can be read from `pos` on, at most `want`.
#[inline]
pub(crate) fn readable(pos: u64, head: u64, floor: u64, want: usize) -> Result<usize, Lapped> {
    if pos < floor {
        return Err(Lapped { oldest: floor });
    }
    if pos >= head {
        return Ok(0);
    }
    Ok((head - pos).min(want as u64) as usize)
}

/// Where the `len` bytes from position `start` on are, at most a whole ring of them: the offset of the first, and how
/// many come before the ring's end. The others are at its beginning.
#[inline]
pub(crate) fn place(start: u64, len: usize, ring: usize, mask: u64) -> (usize, usize) {
    let off = (start & mask) as usize;
    (off, len.min(ring - off))
}

/// Whether a checkpoint slot with this sequence number was written to its end.
#[inline]
pub(crate) fn is_complete(seq: u64) -> bool {
    seq != 0 && seq & 1 == 0
}

/// The checkpoint slot to look at first.
#[inline]
pub(crate) fn newer_slot(first: u64, second: u64) -> usize {
    if second > first { 1 } else { 0 }
}

/// The checkpoint slot to write to, never the one that a reader would take, and its sequence number until it is complete.
/// The one after that says that it is.
#[inline]
pub(crate) fn slot_to_write(first: u64, second: u64) -> (usize, u64) {
    // The one that a dead write left odd, or else the older one.
    let target = match (first & 1, second & 1) {
        (1, 0) => 0,
        (0, 1) => 1,
        _ => newer_slot(second, first),
    };
    (target, (first.max(second) | 1).wrapping_add(2))
}
