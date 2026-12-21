//! Where everything sits in the mapping, and the checks that turn an untrusted header into trusted offsets.

use crate::sys::Mapping;
use std::io;
use std::sync::atomic::Ordering::SeqCst;

/// `"taraeRNG"` read as a little-endian `u64`.
pub(crate) const MAGIC: u64 = u64::from_le_bytes(*b"taraeRNG");
/// Bumped whenever an offset or the meaning of a field changes.
pub(crate) const VERSION: u32 = 1;
/// Bytes before the first checkpoint slot.
pub(crate) const HEADER_BYTES: usize = 512;
/// Bytes of a checkpoint slot before its payload: `seq`, `pos`, `len`, `sum`.
pub(crate) const SLOT_HEADER_BYTES: usize = 32;

// Constant block, written once by `Writer::create`.
pub(crate) const OFF_MAGIC: usize = 0;
pub(crate) const OFF_VERSION: usize = 8; // u32
pub(crate) const OFF_HEADER_BYTES: usize = 12; // u32
pub(crate) const OFF_RING_BYTES: usize = 16;
pub(crate) const OFF_CHECKPOINT_BYTES: usize = 24;
pub(crate) const OFF_TOTAL_BYTES: usize = 32;
// Writer-owned block.
pub(crate) const OFF_HEAD: usize = 128;
pub(crate) const OFF_CLAIM: usize = 136;
pub(crate) const OFF_MODES: usize = 144; // u32
pub(crate) const OFF_CHILD_PID: usize = 152; // u32
pub(crate) const OFF_CHILD_STATUS: usize = 160;
// Reader-owned block.
pub(crate) const OFF_WAITING: usize = 256; // u32
pub(crate) const OFF_ANSWERED: usize = 264;
// Within a checkpoint slot.
pub(crate) const SLOT_SEQ: usize = 0;
pub(crate) const SLOT_POS: usize = 8;
pub(crate) const SLOT_LEN: usize = 16;
pub(crate) const SLOT_SUM: usize = 24;

const MIN_RING_BYTES: usize = 64;
const MAX_RING_BYTES: usize = 1 << 40;
const MAX_CHECKPOINT_BYTES: usize = 1 << 32;

/// The two sizes a ring is created with. Everything else follows from them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layout {
    /// Bytes of output the ring holds. A power of two, 64 bytes to 1 TiB.
    pub ring_bytes: usize,
    /// Largest checkpoint payload, per slot. A multiple of 8, at most 4 GiB; 0 disables checkpoints.
    pub checkpoint_bytes: usize,
}

impl Default for Layout {
    /// An 8 MiB ring and two 512 KiB checkpoint slots.
    fn default() -> Self {
        Layout {
            ring_bytes: 8 << 20,
            checkpoint_bytes: 512 << 10,
        }
    }
}

impl Layout {
    /// Size of the whole mapping for this layout, or `None` if the layout is invalid.
    pub fn total_bytes(&self) -> Option<usize> {
        self.geometry().ok().map(|geo| geo.total)
    }

    pub(crate) fn geometry(&self) -> io::Result<Geometry> {
        let ring = self.ring_bytes;
        let checkpoint = self.checkpoint_bytes;
        if !ring.is_power_of_two() || !(MIN_RING_BYTES..=MAX_RING_BYTES).contains(&ring) {
            return Err(invalid(
                "ring_bytes must be a power of two between 64 and 2^40",
            ));
        }
        if !checkpoint.is_multiple_of(8) || checkpoint > MAX_CHECKPOINT_BYTES {
            return Err(invalid(
                "checkpoint_bytes must be a multiple of 8, at most 2^32",
            ));
        }
        // The bounds above keep this far from overflowing a 64-bit usize.
        let slot_bytes = SLOT_HEADER_BYTES + checkpoint;
        let ring_off = HEADER_BYTES + 2 * slot_bytes;
        Ok(Geometry {
            ring,
            mask: ring as u64 - 1,
            checkpoint,
            slots: [HEADER_BYTES, HEADER_BYTES + slot_bytes],
            ring_off,
            total: ring_off + ring,
        })
    }
}

/// Offsets and sizes a process trusts: computed from a validated [`Layout`] and kept in process memory, so
/// nothing another process later writes into the header can move them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Geometry {
    pub(crate) ring: usize,
    pub(crate) mask: u64,
    pub(crate) checkpoint: usize,
    pub(crate) slots: [usize; 2],
    pub(crate) ring_off: usize,
    pub(crate) total: usize,
}

impl Geometry {
    pub(crate) fn layout(&self) -> Layout {
        Layout {
            ring_bytes: self.ring,
            checkpoint_bytes: self.checkpoint,
        }
    }

    /// Writes the constant block into a fresh, zero-filled mapping. The magic goes last, so a reader that opens
    /// the object while it is being set up is turned away instead of seeing a half-written header.
    pub(crate) fn write_header(&self, map: &Mapping) {
        map.half(OFF_VERSION).store(VERSION, SeqCst);
        map.half(OFF_HEADER_BYTES)
            .store(HEADER_BYTES as u32, SeqCst);
        map.word(OFF_RING_BYTES).store(self.ring as u64, SeqCst);
        map.word(OFF_CHECKPOINT_BYTES)
            .store(self.checkpoint as u64, SeqCst);
        map.word(OFF_TOTAL_BYTES).store(self.total as u64, SeqCst);
        map.word(OFF_MAGIC).store(MAGIC, SeqCst);
    }

    /// Reads the constant block of a mapping somebody else made and checks every field against the mapping's
    /// real length. The header is untrusted input: this returns an error, never panics, for any content.
    pub(crate) fn read_header(map: &Mapping) -> io::Result<Geometry> {
        if map.len() < HEADER_BYTES {
            return Err(invalid("shorter than a ring header"));
        }
        if map.word(OFF_MAGIC).load(SeqCst) != MAGIC {
            return Err(invalid("not a tarae ring (bad magic)"));
        }
        if map.half(OFF_VERSION).load(SeqCst) != VERSION {
            return Err(invalid("unsupported ring layout version"));
        }
        if map.half(OFF_HEADER_BYTES).load(SeqCst) as usize != HEADER_BYTES {
            return Err(invalid("unexpected header size"));
        }
        let field = |off: usize| {
            usize::try_from(map.word(off).load(SeqCst)).map_err(|_| invalid("size out of range"))
        };
        let geo = Layout {
            ring_bytes: field(OFF_RING_BYTES)?,
            checkpoint_bytes: field(OFF_CHECKPOINT_BYTES)?,
        }
        .geometry()?;
        if field(OFF_TOTAL_BYTES)? != geo.total {
            return Err(invalid("total size does not follow from the layout"));
        }
        if geo.total > map.len() {
            return Err(invalid("sizes in the header exceed the mapping"));
        }
        Ok(geo)
    }
}

fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}
