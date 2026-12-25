//! The ring itself: [`Writer`], [`Viewer`], [`Reader`].
//!
//! # How a read stays consistent
//!
//! The writer keeps two positions in the mapping. `claim` is where the write in progress will end; `head` is
//! where the last finished write ended. A write of `n` bytes at `head` does
//!
//! 1. `claim = head + n`, then a full memory barrier,
//! 2. copy the bytes (the ring is a power of two, so position `p` lives at offset `p & mask`),
//! 3. `head = head + n`.
//!
//! Step 2 destroys the bytes at positions below `claim - ring`. So a reader copies first and then, after a
//! barrier of its own, loads `claim`: if the position it read from is below `claim - ring` the copy may be torn
//! and is reported as [`Lapped`]; otherwise no byte it copied had been touched when the copy ended. Checking
//! `head` instead would be wrong — `head` does not move until the overwrite is complete.
//!
//! The two barriers are what make "the reader saw an overwritten byte" imply "the reader sees the claim that
//! announced it" on hardware that reorders stores (arm64). It is the scheme of the Linux `seqcount`, with a
//! position where the kernel has a counter.
//!
//! A writer that dies inside step 2 leaves `claim` ahead of `head` for good. Nothing is lost that was ever
//! published; the positions the dead write had started to overwrite stay `Lapped`, and [`Viewer::oldest`]
//! accounts for it.
//!
//! # Trust
//!
//! Each side keeps its geometry (sizes, offsets, mask) in its own memory after validating it once, and the
//! writer keeps its own `head`. Whatever the other side scribbles into the mapping can change the *values* a
//! process reads, never *where* it reads or writes: offsets are masked or bounds-checked against the local
//! geometry on every access.

use crate::layout::{
    Geometry, Layout, OFF_ANSWERED, OFF_CHILD_PID, OFF_CHILD_STATUS, OFF_CLAIM, OFF_HEAD,
    OFF_MODES, OFF_WAITING, SLOT_HEADER_BYTES, SLOT_LEN, SLOT_POS, SLOT_SEQ, SLOT_SUM,
};
use crate::modes::Modes;
use crate::place;
use crate::sys::{self, Access, Mapping};
use std::fmt;
use std::io;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Relaxed, SeqCst};
use std::sync::atomic::fence;

/// What holds the ring's memory. Both are mapped shared.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Backing {
    /// POSIX shared memory (`shm_open`). The default in tarae: output never reaches a disk, and the object
    /// survives every process but not a reboot. `name` is a single path component; a leading `/` is added if
    /// missing. macOS limits the name to about 30 bytes.
    Shm {
        /// Name of the shared memory object.
        name: String,
    },
    /// A regular file, for a ring that should outlive a reboot.
    File {
        /// Path of the file.
        path: PathBuf,
    },
}

impl Backing {
    fn create(&self) -> io::Result<sys::Object> {
        match self {
            Backing::Shm { name } => sys::create_shm(name),
            Backing::File { path } => sys::create_file(path),
        }
    }

    fn open(&self, access: Access) -> io::Result<sys::Object> {
        match self {
            Backing::Shm { name } => sys::open_shm(name, access),
            Backing::File { path } => sys::open_file(path, access),
        }
    }

    fn unlink(&self) -> io::Result<()> {
        match self {
            Backing::Shm { name } => sys::unlink_shm(name),
            Backing::File { path } => sys::unlink_file(path),
        }
    }
}

/// The position asked for is older than what the ring still holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lapped {
    /// The oldest position that was still readable when the read was refused.
    pub oldest: u64,
}

impl fmt::Display for Lapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "position overwritten; the ring now starts at {}",
            self.oldest
        )
    }
}

impl std::error::Error for Lapped {}

/// A checkpoint payload does not fit a slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TooLarge {
    /// Size of the payload.
    pub len: usize,
    /// Size of a slot ([`Layout::checkpoint_bytes`]).
    pub capacity: usize,
}

impl fmt::Display for TooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "checkpoint of {} bytes exceeds the slot size of {}",
            self.len, self.capacity
        )
    }
}

impl std::error::Error for TooLarge {}

/// What the keeper knows about the program it runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChildState {
    /// Nothing has been started yet.
    NotStarted,
    /// The program is running.
    Running {
        /// Its process id.
        pid: u32,
    },
    /// The program exited.
    Exited {
        /// Its process id.
        pid: u32,
        /// Its exit code.
        code: i32,
    },
    /// The program was killed by a signal.
    Signaled {
        /// Its process id.
        pid: u32,
        /// The signal.
        signal: i32,
    },
}

const CHILD_RUNNING: u64 = 1;
const CHILD_EXITED: u64 = 2;
const CHILD_SIGNALED: u64 = 3;

impl ChildState {
    /// The pid and the status word that say it in the header: how it is with the program in the high half, and in the
    /// low one the exit code or the signal.
    #[inline]
    fn to_words(self) -> (u32, u64) {
        let (kind, pid, value) = match self {
            ChildState::NotStarted => (0, 0, 0),
            ChildState::Running { pid } => (CHILD_RUNNING, pid, 0),
            ChildState::Exited { pid, code } => (CHILD_EXITED, pid, code),
            ChildState::Signaled { pid, signal } => (CHILD_SIGNALED, pid, signal),
        };
        (pid, (kind << 32) | u64::from(value.cast_unsigned()))
    }

    /// What the two words say. `proof/ring` proves that it undoes [`to_words`](ChildState::to_words).
    #[inline]
    fn from_words(pid: u32, status: u64) -> ChildState {
        let value = ((status & 0xffff_ffff) as u32).cast_signed();
        match status >> 32 {
            CHILD_RUNNING => ChildState::Running { pid },
            CHILD_EXITED => ChildState::Exited { pid, code: value },
            CHILD_SIGNALED => ChildState::Signaled { pid, signal: value },
            _ => ChildState::NotStarted,
        }
    }
}

/// A mapping and the geometry this process trusts for it. Shared by all three handles.
struct Shared {
    map: Mapping,
    geo: Geometry,
}

impl Shared {
    fn open(backing: &Backing, access: Access) -> io::Result<Shared> {
        let file = backing.open(access)?;
        // Map what is really there, then make the header prove it fits. Never map past the object's end:
        // touching such a page is a SIGBUS, not an error.
        let len = usize::try_from(sys::size(&file)?)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "object too large to map"))?;
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shorter than a ring header",
            ));
        }
        let map = sys::map(&file, len, access)?;
        let geo = Geometry::read_header(&map)?;
        Ok(Shared { map, geo })
    }

    fn head(&self) -> u64 {
        self.map.word(OFF_HEAD).load(SeqCst)
    }

    /// The oldest position not touched by any write, finished or in progress.
    fn floor(&self, head: u64) -> u64 {
        let claim = self.map.word(OFF_CLAIM).load(Relaxed);
        place::floor(claim, head, self.geo.ring)
    }

    fn read_at(&self, pos: u64, buf: &mut [u8]) -> Result<usize, Lapped> {
        let head = self.head();
        let floor = self.floor(head);
        // At most a whole ring, whatever a hostile writer put in `head`.
        let len = place::readable(pos, head, floor, buf.len())?;
        if len == 0 {
            return Ok(0);
        }
        let buf = &mut buf[..len];
        let (off, first) = place::place(pos, len, self.geo.ring, self.geo.mask);
        self.map.load(self.geo.ring_off + off, &mut buf[..first]);
        self.map.load(self.geo.ring_off, &mut buf[first..]);
        // Order the copy before the look at `claim`; pairs with the barrier in `Writer::write`.
        fence(SeqCst);
        let floor = self.floor(head);
        if pos < floor {
            return Err(Lapped { oldest: floor });
        }
        Ok(len)
    }

    fn child(&self) -> ChildState {
        // Status first: the writer stores the pid before the status that makes it meaningful.
        let status = self.map.word(OFF_CHILD_STATUS).load(SeqCst);
        let pid = self.map.half(OFF_CHILD_PID).load(SeqCst);
        ChildState::from_words(pid, status)
    }

    fn slot(&self, index: usize, field: usize) -> &std::sync::atomic::AtomicU64 {
        self.map.word(self.geo.slots[index] + field)
    }

    fn read_slot(&self, index: usize) -> Option<(u64, Vec<u8>)> {
        let seq = self.slot(index, SLOT_SEQ).load(SeqCst);
        if !place::is_complete(seq) {
            return None; // never written, or a write is (or died) in progress
        }
        let pos = self.slot(index, SLOT_POS).load(Relaxed);
        let sum = self.slot(index, SLOT_SUM).load(Relaxed);
        // The length is loaded once and checked against the local geometry before it sizes anything.
        let len = usize::try_from(self.slot(index, SLOT_LEN).load(Relaxed)).ok()?;
        if len > self.geo.checkpoint {
            return None;
        }
        let mut payload = vec![0u8; len];
        self.map
            .load(self.geo.slots[index] + SLOT_HEADER_BYTES, &mut payload);
        fence(SeqCst);
        if self.slot(index, SLOT_SEQ).load(SeqCst) != seq {
            return None;
        }
        (checksum(seq, pos, &payload) == sum).then_some((pos, payload))
    }

    fn read_checkpoint(&self) -> Option<(u64, Vec<u8>)> {
        let second = self.slot(1, SLOT_SEQ).load(SeqCst);
        let newer = place::newer_slot(self.slot(0, SLOT_SEQ).load(SeqCst), second);
        self.read_slot(newer).or_else(|| self.read_slot(newer ^ 1))
    }

    fn write_checkpoint(&self, pos: u64, payload: &[u8]) -> Result<(), TooLarge> {
        if payload.len() > self.geo.checkpoint {
            return Err(TooLarge {
                len: payload.len(),
                capacity: self.geo.checkpoint,
            });
        }
        let first = self.slot(0, SLOT_SEQ).load(SeqCst);
        let (target, writing) = place::slot_to_write(first, self.slot(1, SLOT_SEQ).load(SeqCst));
        let done = writing.wrapping_add(1);
        self.slot(target, SLOT_SEQ).store(writing, Relaxed);
        fence(SeqCst);
        self.slot(target, SLOT_POS).store(pos, Relaxed);
        self.slot(target, SLOT_LEN)
            .store(payload.len() as u64, Relaxed);
        self.slot(target, SLOT_SUM)
            .store(checksum(done, pos, payload), Relaxed);
        self.map
            .store(self.geo.slots[target] + SLOT_HEADER_BYTES, payload);
        self.slot(target, SLOT_SEQ).store(done, SeqCst);
        Ok(())
    }
}

/// Odd, so that multiplying by it loses nothing.
const K: u64 = 0x9e37_79b9_7f4a_7c15;

/// One step of [`checksum`]. With either argument fixed, no two values of the other give the same.
#[inline]
fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(K).rotate_left(29)
}

/// Detects a torn or damaged checkpoint. Not cryptographic: the other side is a crash, not an adversary.
/// Covers the slot's sequence number and position as well as the payload, so a payload that was complete for
/// an earlier write does not verify under a later header. A single wrong word of 8 bytes is always found, as
/// `proof/ring` proves; more than one is only very likely to be.
fn checksum(seq: u64, pos: u64, payload: &[u8]) -> u64 {
    let mut h = mix(mix(mix(K, seq), pos), payload.len() as u64);
    let words = payload.chunks_exact(8);
    let rest = words.remainder();
    for chunk in words {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        h = mix(h, u64::from_le_bytes(word));
    }
    let mut last = [0u8; 8];
    last[..rest.len()].copy_from_slice(rest);
    h = mix(h, u64::from_le_bytes(last));
    h ^= h >> 32;
    h = h.wrapping_mul(K);
    h ^ (h >> 29)
}

/// The keeper's side: the one process that appends to the ring.
///
/// Nothing here blocks, waits for, or depends on a reader. The only field of the mapping the writer ever reads
/// that it does not own is the reader's `waiting` flag, and only to turn it into a `bool`.
pub struct Writer {
    shared: Shared,
    /// The authoritative head. The copy in the mapping is for readers.
    head: u64,
}

impl Writer {
    /// Creates the backing object (it must not exist; mode 0600), sizes it and writes the header.
    pub fn create(backing: &Backing, layout: Layout) -> io::Result<Writer> {
        let geo = layout
            .geometry()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        let file = backing.create()?;
        let zero_fill = matches!(backing, Backing::File { .. });
        let map = sys::allocate(&file, geo.total, zero_fill)
            .and_then(|()| sys::map(&file, geo.total, Access::ReadWrite));
        let map = match map {
            Ok(map) => map,
            Err(err) => {
                // We made the object, so we may remove it; leave nothing half-built behind.
                let _ = backing.unlink();
                return Err(err);
            }
        };
        geo.write_header(&map);
        Ok(Writer {
            shared: Shared { map, geo },
            head: 0,
        })
    }

    /// Removes the backing object. Processes that have it mapped keep their mapping.
    pub fn unlink(backing: &Backing) -> io::Result<()> {
        backing.unlink()
    }

    /// On Windows shared memory is gone with the last process that has it, so whoever made it stays until somebody has
    /// removed it. This waits for that. It returns at once for a file.
    #[cfg(feature = "windows")]
    pub fn wait_until_unlinked(&self) {
        self.shared.map.wait_until_unlinked();
    }

    /// The layout the ring was created with.
    pub fn layout(&self) -> Layout {
        self.shared.geo.layout()
    }

    /// Total bytes ever written: the absolute position of the next byte.
    pub fn head(&self) -> u64 {
        self.head
    }

    /// Appends `bytes`. Never blocks and cannot fail. Of a chunk larger than the ring only the last
    /// `ring_bytes` are kept; the head still advances by the full length.
    pub fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let geo = &self.shared.geo;
        let map = &self.shared.map;
        let end = self.head.wrapping_add(bytes.len() as u64);
        // Announce the overwrite before the first byte of it; pairs with the barrier in `read_at`.
        map.word(OFF_CLAIM).store(end, Relaxed);
        fence(SeqCst);
        let kept = &bytes[bytes.len().saturating_sub(geo.ring)..];
        let start = end.wrapping_sub(kept.len() as u64);
        let (off, first) = place::place(start, kept.len(), geo.ring, geo.mask);
        map.store(geo.ring_off + off, &kept[..first]);
        map.store(geo.ring_off, &kept[first..]);
        // SeqCst: one half of the wake-up handshake, see `reader_waiting`.
        map.word(OFF_HEAD).store(end, SeqCst);
        self.head = end;
    }

    /// Publishes the mode latch's result.
    pub fn set_modes(&self, modes: Modes) {
        self.shared.map.half(OFF_MODES).store(modes.bits(), SeqCst);
    }

    /// Publishes what is known about the program.
    pub fn set_child(&self, child: ChildState) {
        let (pid, status) = child.to_words();
        let map = &self.shared.map;
        map.half(OFF_CHILD_PID).store(pid, SeqCst);
        map.word(OFF_CHILD_STATUS).store(status, SeqCst);
    }

    /// Whether the reader has parked itself and wants a wake-up byte on the control socket.
    ///
    /// Call it after [`write`](Writer::write). The reader sets the flag and *then* looks at the head; the writer
    /// publishes the head and *then* looks at the flag; all four accesses are sequentially consistent, so one of
    /// the two always sees the other and a wake-up cannot be lost.
    pub fn reader_waiting(&self) -> bool {
        self.shared.map.half(OFF_WAITING).load(SeqCst) != 0
    }

    /// Like [`reader_waiting`](Writer::reader_waiting), and clears the flag, so one park costs one wake-up byte
    /// however many writes follow before the reader runs.
    pub fn take_reader_waiting(&self) -> bool {
        self.shared.map.half(OFF_WAITING).swap(0, SeqCst) != 0
    }
}

/// Read-only access to a ring: positions, bytes, modes, child state, the newest checkpoint.
///
/// A `Viewer` maps the object read-only, so it cannot disturb anything; several may exist. A [`Reader`] is a
/// `Viewer` that may also write the reader-owned fields.
pub struct Viewer {
    shared: Shared,
}

impl Viewer {
    /// Opens an existing ring read-only. The header is validated against the object's real size; any
    /// inconsistency is an [`io::ErrorKind::InvalidData`] error.
    pub fn open(backing: &Backing) -> io::Result<Viewer> {
        Ok(Viewer {
            shared: Shared::open(backing, Access::ReadOnly)?,
        })
    }

    /// The layout the ring was created with.
    pub fn layout(&self) -> Layout {
        self.shared.geo.layout()
    }

    /// Total bytes ever published: the absolute position one past the newest readable byte.
    pub fn head(&self) -> u64 {
        self.shared.head()
    }

    /// The oldest position that can still be read: `head - ring_bytes` (0 until the ring has wrapped) while no
    /// write is in progress, and further ahead by the size of the write in progress otherwise.
    pub fn oldest(&self) -> u64 {
        self.shared.floor(self.shared.head())
    }

    /// Copies up to `buf.len()` bytes starting at absolute position `pos` and returns how many.
    ///
    /// `Ok(0)` means `pos` is at (or beyond) the head, or `buf` is empty. `Err(Lapped)` means `pos` has been
    /// overwritten — possibly while this call was copying, in which case `buf` holds garbage. Bytes returned as
    /// `Ok` are exactly the bytes written at those positions.
    pub fn read_at(&self, pos: u64, buf: &mut [u8]) -> Result<usize, Lapped> {
        self.shared.read_at(pos, buf)
    }

    /// The modes last published by the keeper's latch.
    pub fn modes(&self) -> Modes {
        Modes::from_bits_truncate(self.shared.map.half(OFF_MODES).load(SeqCst))
    }

    /// What the keeper last published about the program.
    pub fn child(&self) -> ChildState {
        self.shared.child()
    }

    /// The position up to which terminal queries have been answered.
    pub fn answered(&self) -> u64 {
        self.shared.map.word(OFF_ANSWERED).load(SeqCst)
    }

    /// The newest checkpoint whose checksum verifies, as `(position, payload)`.
    pub fn read_checkpoint(&self) -> Option<(u64, Vec<u8>)> {
        self.shared.read_checkpoint()
    }

    /// Both checkpoints, the newest first, without those whose checksum doesn't verify.
    pub fn read_checkpoints(&self) -> Vec<(u64, Vec<u8>)> {
        let mut found: Vec<_> = (0..2)
            .filter_map(|slot| self.shared.read_slot(slot))
            .collect();
        found.sort_by_key(|(pos, _)| std::cmp::Reverse(*pos));
        found
    }
}

/// The daemon's side: everything a [`Viewer`] can do, plus the reader-owned fields (the wake-up flag,
/// `answered`, the checkpoint slots). One live `Reader` per ring is assumed for those; a second one cannot
/// corrupt memory, only make the two overwrite each other's checkpoints.
pub struct Reader {
    viewer: Viewer,
}

impl Deref for Reader {
    type Target = Viewer;

    fn deref(&self) -> &Viewer {
        &self.viewer
    }
}

impl Reader {
    /// Opens an existing ring read-write, validating it as [`Viewer::open`] does.
    pub fn open(backing: &Backing) -> io::Result<Reader> {
        Ok(Reader {
            viewer: Viewer {
                shared: Shared::open(backing, Access::ReadWrite)?,
            },
        })
    }

    /// Announces that the reader is about to park (or has stopped). To park without losing a wake-up: set the
    /// flag, look at [`head`](Viewer::head) once more, and sleep only if it has not moved.
    pub fn set_waiting(&self, waiting: bool) {
        self.viewer
            .shared
            .map
            .half(OFF_WAITING)
            .store(u32::from(waiting), SeqCst);
    }

    /// Raises `answered` to `pos`. It never goes back.
    pub fn advance_answered(&self, pos: u64) {
        self.viewer
            .shared
            .map
            .word(OFF_ANSWERED)
            .fetch_max(pos, SeqCst);
    }

    /// Stores a checkpoint for position `pos` in the slot that does not hold the newest valid one. If the
    /// process dies part-way, the previous checkpoint is still what [`Viewer::read_checkpoint`] returns.
    pub fn write_checkpoint(&self, pos: u64, payload: &[u8]) -> Result<(), TooLarge> {
        self.viewer.shared.write_checkpoint(pos, payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{
        HEADER_BYTES, OFF_CHECKPOINT_BYTES, OFF_HEADER_BYTES, OFF_MAGIC, OFF_RING_BYTES,
        OFF_TOTAL_BYTES, OFF_VERSION,
    };
    use proptest::prelude::*;
    use std::os::unix::fs::{FileExt, PermissionsExt};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A backing with a unique name, removed when the test ends.
    struct Temp(Backing);

    impl Temp {
        fn unique() -> String {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            format!(
                "tr{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )
        }

        fn file() -> Temp {
            Temp(Backing::File {
                path: std::env::temp_dir().join(format!("{}.ring", Temp::unique())),
            })
        }

        fn shm() -> Temp {
            Temp(Backing::Shm {
                name: Temp::unique(),
            })
        }

        fn path(&self) -> &std::path::Path {
            match &self.0 {
                Backing::File { path } => path,
                Backing::Shm { .. } => panic!("not a file"),
            }
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = Writer::unlink(&self.0);
        }
    }

    fn small(ring_bytes: usize) -> Layout {
        Layout {
            ring_bytes,
            checkpoint_bytes: 64,
        }
    }

    /// The byte every test writes at absolute position `pos`.
    fn pat(pos: u64) -> u8 {
        (pos.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as u8
    }

    fn pattern(from: u64, len: usize) -> Vec<u8> {
        (from..from + len as u64).map(pat).collect()
    }

    fn write_pattern(w: &mut Writer, len: usize) {
        let bytes = pattern(w.head(), len);
        w.write(&bytes);
    }

    fn read_exact(v: &Viewer, pos: u64, len: usize) -> Result<Vec<u8>, Lapped> {
        let mut buf = vec![0xa5; len];
        let n = v.read_at(pos, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    #[test]
    fn empty_ring() {
        for t in [Temp::file(), Temp::shm()] {
            let w = Writer::create(&t.0, small(64)).unwrap();
            let r = Reader::open(&t.0).unwrap();
            assert_eq!((w.head(), r.head(), r.oldest()), (0, 0, 0));
            assert_eq!(read_exact(&r, 0, 16), Ok(vec![]));
            assert_eq!(read_exact(&r, 5, 16), Ok(vec![]), "beyond the head");
            assert_eq!(r.modes(), Modes::empty());
            assert_eq!(r.child(), ChildState::NotStarted);
            assert_eq!(r.answered(), 0);
            assert_eq!(r.read_checkpoint(), None);
            assert!(!w.reader_waiting());
            assert_eq!(
                r.layout(),
                Layout {
                    ring_bytes: 64,
                    checkpoint_bytes: 64
                }
            );
        }
    }

    #[test]
    fn create_is_exclusive_and_private() {
        let t = Temp::file();
        let _w = Writer::create(&t.0, small(64)).unwrap();
        let again = Writer::create(&t.0, small(64)).map(|_| ()).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        let mode = std::fs::metadata(t.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // The failed create must not have removed the ring that exists.
        assert!(Reader::open(&t.0).is_ok());

        let t = Temp::shm();
        let _w = Writer::create(&t.0, small(64)).unwrap();
        let again = Writer::create(&t.0, small(64)).map(|_| ()).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert!(Reader::open(&t.0).is_ok());
        let Backing::Shm { name } = &t.0 else {
            unreachable!()
        };
        let object = sys::open_shm(name, Access::ReadOnly).unwrap();
        let mode = object.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "shared memory object");
    }

    #[test]
    fn a_file_backing_is_not_sparse() {
        use std::os::unix::fs::MetadataExt;
        let t = Temp::file();
        let layout = Layout {
            ring_bytes: 1 << 20,
            checkpoint_bytes: 4096,
        };
        let _w = Writer::create(&t.0, layout).unwrap();
        let meta = std::fs::metadata(t.path()).unwrap();
        assert_eq!(meta.len() as usize, layout.total_bytes().unwrap());
        assert!(
            meta.blocks() * 512 >= meta.len(),
            "{} blocks for {} bytes",
            meta.blocks(),
            meta.len()
        );
    }

    #[test]
    fn create_rejects_bad_layouts() {
        for layout in [
            small(0),
            small(63),
            small(96),
            small(32),
            Layout {
                ring_bytes: 64,
                checkpoint_bytes: 12,
            },
            Layout {
                ring_bytes: 1 << 41,
                checkpoint_bytes: 0,
            },
            Layout {
                ring_bytes: 64,
                checkpoint_bytes: (1 << 32) + 8,
            },
        ] {
            let t = Temp::file();
            let err = Writer::create(&t.0, layout).map(|_| ()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{layout:?}");
            assert!(!t.path().exists(), "nothing created for {layout:?}");
            assert_eq!(layout.total_bytes(), None);
        }
        assert_eq!(
            Layout::default().total_bytes(),
            Some(512 + 2 * (32 + (512 << 10)) + (8 << 20))
        );
    }

    #[test]
    fn unlink_and_missing() {
        let t = Temp::file();
        assert_eq!(
            Reader::open(&t.0).map(|_| ()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let s = Temp::shm();
        assert_eq!(
            Viewer::open(&s.0).map(|_| ()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        for t in [t, s] {
            let mut w = Writer::create(&t.0, small(64)).unwrap();
            let r = Reader::open(&t.0).unwrap();
            Writer::unlink(&t.0).unwrap();
            assert!(Writer::unlink(&t.0).is_err(), "already gone");
            // The mappings outlive the name.
            write_pattern(&mut w, 40);
            assert_eq!(read_exact(&r, 0, 64), Ok(pattern(0, 40)));
        }
        for name in ["", "/", "a/b", "nul\0byte"] {
            let b = Backing::Shm { name: name.into() };
            let err = Writer::create(&b, small(64)).map(|_| ()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
    }

    #[test]
    fn wrap_around() {
        let t = Temp::shm();
        let mut w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        write_pattern(&mut w, 40);
        assert_eq!((r.head(), r.oldest()), (40, 0));
        assert_eq!(read_exact(&r, 0, 100), Ok(pattern(0, 40)));
        // This write straddles the end of the ring.
        write_pattern(&mut w, 40);
        assert_eq!((r.head(), r.oldest()), (80, 16));
        assert_eq!(read_exact(&r, 16, 100), Ok(pattern(16, 64)));
        assert_eq!(read_exact(&r, 15, 100), Err(Lapped { oldest: 16 }));
        assert_eq!(read_exact(&r, 0, 1), Err(Lapped { oldest: 16 }));
        // A read that itself straddles the end, at every start and length.
        for pos in 16..=80 {
            for len in 0..70 {
                let want = pattern(pos, len.min((80 - pos) as usize));
                assert_eq!(read_exact(&r, pos, len), Ok(want), "pos {pos} len {len}");
            }
        }
    }

    #[test]
    fn exact_capacity_writes() {
        let t = Temp::shm();
        let mut w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        write_pattern(&mut w, 64);
        assert_eq!((r.head(), r.oldest()), (64, 0));
        assert_eq!(read_exact(&r, 0, 64), Ok(pattern(0, 64)));
        write_pattern(&mut w, 64);
        assert_eq!((r.head(), r.oldest()), (128, 64));
        assert_eq!(read_exact(&r, 64, 64), Ok(pattern(64, 64)));
        assert_eq!(read_exact(&r, 63, 64), Err(Lapped { oldest: 64 }));
        // The same from an unaligned head.
        write_pattern(&mut w, 3);
        write_pattern(&mut w, 64);
        assert_eq!((r.head(), r.oldest()), (195, 131));
        assert_eq!(read_exact(&r, 131, 64), Ok(pattern(131, 64)));
    }

    #[test]
    fn oversized_writes_keep_the_tail() {
        let t = Temp::shm();
        let mut w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        for (i, len) in [65usize, 64 * 3 + 7, 1000, 129].into_iter().enumerate() {
            write_pattern(&mut w, 5 + i); // start each one off the word and ring boundaries
            write_pattern(&mut w, len);
            let head = w.head();
            assert_eq!((r.head(), r.oldest()), (head, head - 64), "len {len}");
            assert_eq!(
                read_exact(&r, head - 64, 100),
                Ok(pattern(head - 64, 64)),
                "len {len}"
            );
            assert_eq!(
                read_exact(&r, head - 65, 100),
                Err(Lapped { oldest: head - 64 })
            );
        }
    }

    #[test]
    fn every_offset_and_length() {
        // All combinations of start offset within a word and write length, so every lead/body/tail split of
        // the word-wise copy is taken, each verified in full.
        let t = Temp::shm();
        let mut w = Writer::create(&t.0, small(128)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        for len in 0..40 {
            for _ in 0..9 {
                write_pattern(&mut w, len);
                let (head, oldest) = (r.head(), r.oldest());
                assert_eq!(head, w.head());
                assert_eq!(
                    read_exact(&r, oldest, 128),
                    Ok(pattern(oldest, (head - oldest) as usize))
                );
            }
        }
        assert!(w.head() > 128 * 50);
    }

    #[test]
    fn positions_near_the_end_of_u64() {
        // Position arithmetic must not depend on the head being small. The writer's head is private, so start
        // it high the only way a test can: directly.
        let t = Temp::shm();
        let mut w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        let start = u64::MAX - 1000;
        w.head = start;
        w.shared.map.word(OFF_HEAD).store(start, SeqCst);
        w.shared.map.word(OFF_CLAIM).store(start, SeqCst);
        write_pattern(&mut w, 300);
        let head = start + 300;
        assert_eq!((r.head(), r.oldest()), (head, head - 64));
        assert_eq!(read_exact(&r, head - 64, 64), Ok(pattern(head - 64, 64)));
        assert_eq!(read_exact(&r, head - 10, 64), Ok(pattern(head - 10, 10)));
        assert_eq!(read_exact(&r, 0, 8), Err(Lapped { oldest: head - 64 }));
        assert_eq!(read_exact(&r, u64::MAX, 8), Ok(vec![]));
    }

    #[test]
    fn survives_the_writer() {
        for t in [Temp::file(), Temp::shm()] {
            let mut w = Writer::create(&t.0, small(256)).unwrap();
            write_pattern(&mut w, 700);
            w.set_modes(Modes::BRACKETED_PASTE);
            w.set_child(ChildState::Exited { pid: 7, code: 3 });
            drop(w);
            for _ in 0..2 {
                let r = Reader::open(&t.0).unwrap();
                assert_eq!((r.head(), r.oldest()), (700, 444));
                assert_eq!(read_exact(&r, 444, 256), Ok(pattern(444, 256)));
                assert_eq!(r.modes(), Modes::BRACKETED_PASTE);
                assert_eq!(r.child(), ChildState::Exited { pid: 7, code: 3 });
                r.write_checkpoint(700, b"screen").unwrap();
            }
            let v = Viewer::open(&t.0).unwrap();
            assert_eq!(v.read_checkpoint(), Some((700, b"screen".to_vec())));
            assert_eq!(read_exact(&v, 690, 256), Ok(pattern(690, 10)));
        }
    }

    #[test]
    fn a_write_in_progress_laps_what_it_overwrites() {
        // What a reader must see while the writer is inside its copy — or died there: `claim` moved, `head`
        // did not. Re-reading `head` alone would call these positions readable.
        let t = Temp::shm();
        let mut w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        write_pattern(&mut w, 100);
        assert_eq!(r.oldest(), 36);
        w.shared.map.word(OFF_CLAIM).store(100 + 20, SeqCst);
        assert_eq!(r.head(), 100);
        assert_eq!(r.oldest(), 56);
        assert_eq!(read_exact(&r, 36, 8), Err(Lapped { oldest: 56 }));
        assert_eq!(read_exact(&r, 55, 8), Err(Lapped { oldest: 56 }));
        assert_eq!(read_exact(&r, 56, 100), Ok(pattern(56, 44)));
    }

    #[test]
    fn modes_child_answered_waiting() {
        let t = Temp::shm();
        let w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        let v = Viewer::open(&t.0).unwrap();

        let all = Modes::from_bits_truncate(u32::MAX);
        w.set_modes(all);
        assert_eq!((r.modes(), v.modes()), (all, all));
        w.set_modes(Modes::ALT_SCREEN);
        assert_eq!(v.modes(), Modes::ALT_SCREEN);

        for child in [
            ChildState::Running { pid: 4242 },
            ChildState::Exited { pid: 4242, code: 0 },
            ChildState::Exited {
                pid: u32::MAX,
                code: -1,
            },
            ChildState::Exited {
                pid: 1,
                code: i32::MIN,
            },
            ChildState::Signaled {
                pid: 4242,
                signal: 9,
            },
            ChildState::NotStarted,
        ] {
            w.set_child(child);
            assert_eq!((r.child(), v.child()), (child, child));
        }

        r.advance_answered(10);
        r.advance_answered(5);
        assert_eq!(v.answered(), 10, "never goes back");
        r.advance_answered(11);
        assert_eq!(r.answered(), 11);

        assert!(!w.reader_waiting());
        r.set_waiting(true);
        assert!(w.reader_waiting() && w.reader_waiting());
        r.set_waiting(false);
        assert!(!w.reader_waiting());
        r.set_waiting(true);
        assert!(w.take_reader_waiting());
        assert!(!w.take_reader_waiting() && !w.reader_waiting());
    }

    #[test]
    fn checkpoint_newest_wins_and_slots_alternate() {
        let t = Temp::shm();
        let _w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        let s = &r.viewer.shared;
        assert_eq!(r.read_checkpoint(), None);
        let mut used = Vec::new();
        for i in 0..7u64 {
            let payload = vec![i as u8; (i * 9) as usize];
            r.write_checkpoint(1000 + i, &payload).unwrap();
            assert_eq!(r.read_checkpoint(), Some((1000 + i, payload)));
            used.push(usize::from(
                s.slot(1, SLOT_SEQ).load(SeqCst) > s.slot(0, SLOT_SEQ).load(SeqCst),
            ));
        }
        assert_eq!(used, [0, 1, 0, 1, 0, 1, 0]);
        // Newest is decided by write order, not by position.
        r.write_checkpoint(5, b"older position, newer write")
            .unwrap();
        assert_eq!(
            r.read_checkpoint(),
            Some((5, b"older position, newer write".to_vec()))
        );
        // Empty and full payloads.
        r.write_checkpoint(6, b"").unwrap();
        assert_eq!(r.read_checkpoint(), Some((6, vec![])));
        r.write_checkpoint(7, &[0xee; 64]).unwrap();
        assert_eq!(r.read_checkpoint(), Some((7, vec![0xee; 64])));
    }

    #[test]
    fn checkpoint_too_large() {
        let t = Temp::shm();
        let _w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        r.write_checkpoint(1, b"kept").unwrap();
        assert_eq!(
            r.write_checkpoint(2, &[0; 65]),
            Err(TooLarge {
                len: 65,
                capacity: 64
            })
        );
        assert_eq!(
            r.read_checkpoint(),
            Some((1, b"kept".to_vec())),
            "a refused write changes nothing"
        );

        let t = Temp::shm();
        let zero = Layout {
            ring_bytes: 64,
            checkpoint_bytes: 0,
        };
        let _w = Writer::create(&t.0, zero).unwrap();
        let r = Reader::open(&t.0).unwrap();
        assert!(r.write_checkpoint(1, b"x").is_err());
        r.write_checkpoint(9, b"").unwrap();
        assert_eq!(r.read_checkpoint(), Some((9, vec![])));
    }

    /// Which slot holds the newest checkpoint.
    fn newest_slot(s: &Shared) -> usize {
        usize::from(s.slot(1, SLOT_SEQ).load(SeqCst) > s.slot(0, SLOT_SEQ).load(SeqCst))
    }

    #[test]
    fn checkpoint_torn_write_falls_back_to_the_other_slot() {
        let t = Temp::shm();
        let _w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        let s = &r.viewer.shared;
        let old = (1u64, b"the previous checkpoint".to_vec());
        let new_payload = [0x77u8; 48];

        // Every way the newest slot can be damaged; each time the previous one must come back.
        type Damage = fn(&Shared, usize);
        let damages: [(&str, Damage); 6] = [
            ("died before the final sequence store", |s, i| {
                let seq = s.slot(i, SLOT_SEQ).load(SeqCst);
                s.slot(i, SLOT_SEQ).store(seq - 1, SeqCst);
            }),
            ("payload changed mid-way", |s, i| {
                let w = s.map.word(s.geo.slots[i] + SLOT_HEADER_BYTES + 24);
                w.store(!w.load(SeqCst), SeqCst);
            }),
            ("one bit of the payload", |s, i| {
                let w = s.map.word(s.geo.slots[i] + SLOT_HEADER_BYTES);
                w.store(w.load(SeqCst) ^ 1, SeqCst);
            }),
            ("position changed", |s, i| {
                s.slot(i, SLOT_POS).store(999, SeqCst)
            }),
            ("length shortened", |s, i| {
                s.slot(i, SLOT_LEN).store(47, SeqCst)
            }),
            ("length beyond the slot", |s, i| {
                s.slot(i, SLOT_LEN).store(u64::MAX, SeqCst)
            }),
        ];
        for (what, damage) in damages {
            r.write_checkpoint(old.0, &old.1).unwrap();
            r.write_checkpoint(2, &new_payload).unwrap();
            assert_eq!(r.read_checkpoint(), Some((2, new_payload.to_vec())));
            let torn = newest_slot(s);
            damage(s, torn);
            assert_eq!(r.read_checkpoint(), Some(old.clone()), "{what}");

            // The next write must go to the damaged slot, not over the only good one...
            let good_seq = s.slot(torn ^ 1, SLOT_SEQ).load(SeqCst);
            r.write_checkpoint(3, b"after recovery").unwrap();
            if what == "died before the final sequence store" {
                assert_eq!(s.slot(torn ^ 1, SLOT_SEQ).load(SeqCst), good_seq, "{what}");
            }
            // ...and be the newest whichever slot it took.
            assert_eq!(
                r.read_checkpoint(),
                Some((3, b"after recovery".to_vec())),
                "{what}"
            );
        }

        // A write that dies at each step: header fields and payload partly new, sequence odd.
        r.write_checkpoint(old.0, &old.1).unwrap();
        r.write_checkpoint(2, &new_payload).unwrap();
        let target = newest_slot(s) ^ 1; // where the next write goes
        let seq = s.slot(target ^ 1, SLOT_SEQ).load(SeqCst);
        s.slot(target, SLOT_SEQ).store(seq + 1, SeqCst);
        assert_eq!(r.read_checkpoint(), Some((2, new_payload.to_vec())));
        s.slot(target, SLOT_POS).store(3, SeqCst);
        s.slot(target, SLOT_LEN).store(10, SeqCst);
        s.map
            .store(s.geo.slots[target] + SLOT_HEADER_BYTES, b"half");
        assert_eq!(r.read_checkpoint(), Some((2, new_payload.to_vec())));
        // Even if the sequence then looks finished, the checksum does not verify.
        s.slot(target, SLOT_SEQ).store(seq + 2, SeqCst);
        assert_eq!(r.read_checkpoint(), Some((2, new_payload.to_vec())));

        // Both slots damaged: nothing, rather than something wrong.
        let other = target ^ 1;
        s.slot(other, SLOT_SUM).store(0, SeqCst);
        assert_eq!(r.read_checkpoint(), None);
        r.write_checkpoint(4, b"fresh").unwrap();
        assert_eq!(r.read_checkpoint(), Some((4, b"fresh".to_vec())));
    }

    #[test]
    fn checksum_separates_what_it_must() {
        let base = checksum(2, 10, b"payload");
        assert_ne!(base, checksum(4, 10, b"payload"));
        assert_ne!(base, checksum(2, 11, b"payload"));
        assert_ne!(base, checksum(2, 10, b"payloae"));
        assert_ne!(base, checksum(2, 10, b"payload\0"));
        assert_ne!(checksum(2, 0, b""), checksum(2, 0, b"\0"));
        assert_ne!(checksum(2, 0, &[0; 8]), checksum(2, 0, &[0; 16]));
        // Every single-bit flip of a payload changes it.
        let payload = pattern(0, 67);
        let sum = checksum(8, 1, &payload);
        for bit in 0..payload.len() * 8 {
            let mut p = payload.clone();
            p[bit / 8] ^= 1 << (bit % 8);
            assert_ne!(sum, checksum(8, 1, &p), "bit {bit}");
        }
    }

    #[test]
    fn a_hostile_reader_cannot_stop_the_writer() {
        // Everything in the mapping the writer does not own, overwritten with garbage — including the constant
        // block, which a reader with write access can reach. The writer keeps its own geometry and head.
        let t = Temp::file();
        let mut w = Writer::create(&t.0, small(256)).unwrap();
        write_pattern(&mut w, 300);
        let raw = std::fs::OpenOptions::new()
            .write(true)
            .open(t.path())
            .unwrap();
        let ring_off = w.shared.geo.ring_off;
        for garbage in [0xffu8, 0x00, 0x5a] {
            raw.write_all_at(&[garbage; OFF_HEAD], 0).unwrap(); // constant block
            raw.write_all_at(&vec![garbage; ring_off - 256], 256)
                .unwrap(); // reader block and both slots
            let _ = w.reader_waiting();
            let _ = w.take_reader_waiting();
            for len in [1, 7, 64, 255, 256, 257, 1000] {
                write_pattern(&mut w, len);
            }
            w.set_modes(Modes::FOCUS);
            w.set_child(ChildState::Running { pid: 1 });
            assert_eq!(w.layout(), small(256));
        }
        // The ring is still right; put the constant block back to look at it.
        let head = w.head();
        w.shared.geo.write_header(&w.shared.map);
        let r = Reader::open(&t.0).unwrap();
        assert_eq!(r.head(), head);
        assert_eq!(
            read_exact(&r, head - 256, 256),
            Ok(pattern(head - 256, 256))
        );
        assert_eq!(
            r.read_checkpoint(),
            None,
            "garbage slots are not a checkpoint"
        );
        r.write_checkpoint(head, b"works again").unwrap();
        assert_eq!(r.read_checkpoint(), Some((head, b"works again".to_vec())));
    }

    #[test]
    fn a_hostile_writer_cannot_take_the_reader_out_of_bounds() {
        // The reverse: every dynamic field set to extreme values. Results may be nonsense; no call may panic
        // or touch memory outside the mapping.
        let t = Temp::shm();
        let mut w = Writer::create(&t.0, small(64)).unwrap();
        write_pattern(&mut w, 100);
        let r = Reader::open(&t.0).unwrap();
        let m = &w.shared.map;
        let values = [0, 1, 63, 64, 65, 100, 1 << 32, u64::MAX - 1, u64::MAX];
        let mut buf = [0u8; 200];
        for head in values {
            for claim in values {
                m.word(OFF_HEAD).store(head, SeqCst);
                m.word(OFF_CLAIM).store(claim, SeqCst);
                for pos in values {
                    if let Ok(n) = r.read_at(pos, &mut buf) {
                        assert!(n <= 64, "head {head} claim {claim} pos {pos}: {n}");
                    }
                }
                let _ = r.oldest();
            }
        }
        for v in values {
            m.half(OFF_MODES).store(v as u32, SeqCst);
            assert!(r.modes().bits() <= 0b1111);
            m.word(OFF_CHILD_STATUS).store(v, SeqCst);
            m.half(OFF_CHILD_PID).store(v as u32, SeqCst);
            let _ = r.child();
            for slot in 0..2 {
                for field in [SLOT_SEQ, SLOT_POS, SLOT_LEN, SLOT_SUM] {
                    w.shared.slot(slot, field).store(v, SeqCst);
                    let _ = r.read_checkpoint();
                }
            }
            r.write_checkpoint(v, b"x").unwrap();
            assert_eq!(r.read_checkpoint(), Some((v, b"x".to_vec())));
        }
    }

    /// A valid ring file to damage, and its bytes.
    fn valid_file(layout: Layout) -> (Temp, Vec<u8>) {
        let t = Temp::file();
        let mut w = Writer::create(&t.0, layout).unwrap();
        write_pattern(&mut w, 10);
        drop(w);
        let bytes = std::fs::read(t.path()).unwrap();
        (t, bytes)
    }

    fn open_err(t: &Temp) -> io::Error {
        let reader = Reader::open(&t.0).map(|_| ()).unwrap_err();
        let viewer = Viewer::open(&t.0).map(|_| ()).unwrap_err();
        assert_eq!(reader.kind(), viewer.kind());
        reader
    }

    #[test]
    fn header_validation() {
        let layout = small(128);
        let (t, good) = valid_file(layout);
        let total = layout.total_bytes().unwrap();
        assert_eq!(good.len(), total);
        assert!(Reader::open(&t.0).is_ok());

        let put = |bytes: &mut Vec<u8>, off: usize, value: &[u8]| {
            bytes[off..off + value.len()].copy_from_slice(value)
        };
        let with = |off: usize, value: &[u8]| {
            let mut b = good.clone();
            put(&mut b, off, value);
            b
        };
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty file", vec![]),
            ("one byte", good[..1].to_vec()),
            ("shorter than the header", good[..HEADER_BYTES - 1].to_vec()),
            ("header only", good[..HEADER_BYTES].to_vec()),
            ("truncated by one byte", good[..total - 1].to_vec()),
            ("truncated in the slots", good[..HEADER_BYTES + 40].to_vec()),
            ("all zero", vec![0; total]),
            ("wrong magic", with(OFF_MAGIC, b"taraeRNX")),
            ("magic of another byte order", with(OFF_MAGIC, b"GNReerat")),
            ("version 0", with(OFF_VERSION, &0u32.to_le_bytes())),
            ("version 2", with(OFF_VERSION, &2u32.to_le_bytes())),
            (
                "header size",
                with(OFF_HEADER_BYTES, &4096u32.to_le_bytes()),
            ),
            (
                "ring not a power of two",
                with(OFF_RING_BYTES, &96u64.to_le_bytes()),
            ),
            ("ring zero", with(OFF_RING_BYTES, &0u64.to_le_bytes())),
            ("ring too small", with(OFF_RING_BYTES, &32u64.to_le_bytes())),
            (
                "ring larger than the file",
                with(OFF_RING_BYTES, &256u64.to_le_bytes()),
            ),
            (
                "ring smaller than created",
                with(OFF_RING_BYTES, &64u64.to_le_bytes()),
            ),
            (
                "ring 2^63",
                with(OFF_RING_BYTES, &(1u64 << 63).to_le_bytes()),
            ),
            (
                "ring u64::MAX",
                with(OFF_RING_BYTES, &u64::MAX.to_le_bytes()),
            ),
            (
                "checkpoint not word-sized",
                with(OFF_CHECKPOINT_BYTES, &60u64.to_le_bytes()),
            ),
            (
                "checkpoint larger than the file",
                with(OFF_CHECKPOINT_BYTES, &4096u64.to_le_bytes()),
            ),
            (
                "checkpoint smaller than created",
                with(OFF_CHECKPOINT_BYTES, &56u64.to_le_bytes()),
            ),
            (
                "checkpoint u64::MAX",
                with(OFF_CHECKPOINT_BYTES, &u64::MAX.to_le_bytes()),
            ),
            (
                "total too small",
                with(OFF_TOTAL_BYTES, &(total as u64 - 8).to_le_bytes()),
            ),
            (
                "total too large",
                with(OFF_TOTAL_BYTES, &(total as u64 + 8).to_le_bytes()),
            ),
            (
                "total u64::MAX",
                with(OFF_TOTAL_BYTES, &u64::MAX.to_le_bytes()),
            ),
        ];
        for (what, bytes) in cases {
            std::fs::write(t.path(), &bytes).unwrap();
            let err = open_err(&t);
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{what}: {err}");
        }

        // A consistent header for a bigger ring over a file that is too short for it.
        let (big, big_bytes) = valid_file(small(1024));
        std::fs::write(big.path(), &big_bytes[..big_bytes.len() - 512]).unwrap();
        assert_eq!(open_err(&big).kind(), io::ErrorKind::InvalidData);

        // Longer than needed is accepted (a shared memory object is rounded up to whole pages), and reads work.
        let mut longer = good.clone();
        longer.extend_from_slice(&[0xff; 5000]);
        std::fs::write(t.path(), &longer).unwrap();
        let r = Reader::open(&t.0).unwrap();
        assert_eq!(r.layout(), layout);
        assert_eq!(read_exact(&r, 0, 64), Ok(pattern(0, 10)));

        // Not a ring at all.
        std::fs::write(t.path(), b"#!/bin/sh\necho hello\n".repeat(100)).unwrap();
        assert_eq!(open_err(&t).kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn shm_is_rounded_to_pages_and_still_validates() {
        // On macOS a shared memory object's size comes back rounded up to a page; the header's total does not
        // have to equal it.
        let t = Temp::shm();
        let layout = small(128);
        let mut w = Writer::create(&t.0, layout).unwrap();
        write_pattern(&mut w, 500);
        let r = Reader::open(&t.0).unwrap();
        assert!(r.viewer.shared.map.len() >= layout.total_bytes().unwrap());
        assert_eq!(read_exact(&r, 372, 128), Ok(pattern(372, 128)));
    }

    #[derive(Clone, Debug)]
    enum Op {
        Write(usize),
        /// Read `len` bytes at `back` bytes before the head (or beyond it if negative).
        Read {
            back: i64,
            len: usize,
        },
        ReadAbsolute {
            pos: u64,
            len: usize,
        },
    }

    fn op(ring: usize) -> impl Strategy<Value = Op> {
        let r = ring as i64;
        prop_oneof![
            4 => (0..ring / 2).prop_map(Op::Write),
            1 => (ring - 2..ring + 3).prop_map(Op::Write),
            1 => (ring..ring * 3 + 9).prop_map(Op::Write),
            6 => (-3..r + 8, 0..ring * 2).prop_map(|(back, len)| Op::Read { back, len }),
            1 => (r - 2..r + 3, 0..ring + 3).prop_map(|(back, len)| Op::Read { back, len }),
            2 => (0..ring as u64 * 6, 0..ring + 3).prop_map(|(pos, len)| Op::ReadAbsolute { pos, len }),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(600))]

        /// Any sequence of writes and reads: every read returns exactly the bytes written at those absolute
        /// positions, or `Lapped` exactly when the position is older than one ring. With no concurrency the
        /// answer is fully determined, so the model decides which — "everything lapped" cannot pass.
        #[test]
        fn reads_match_a_model(
            ring_log in 6u32..9,
            ops in prop::collection::vec(op(64), 1..120),
            content in any::<u64>(),
        ) {
            let ring = 1usize << ring_log;
            let scale = ring / 64;
            let t = Temp::shm();
            let mut w = Writer::create(&t.0, small(ring)).unwrap();
            let r = Reader::open(&t.0).unwrap();
            let mut model: Vec<u8> = Vec::new();
            let mut next = content | 1;
            for op in ops {
                let (pos, len) = match op {
                    Op::Write(len) => {
                        let len = len * scale + (len & 7);
                        let chunk: Vec<u8> = (0..len).map(|_| {
                            // Arbitrary content, so a result cannot be right by position alone.
                            next ^= next << 13; next ^= next >> 7; next ^= next << 17;
                            next as u8
                        }).collect();
                        w.write(&chunk);
                        model.extend_from_slice(&chunk);
                        prop_assert_eq!(w.head(), model.len() as u64);
                        prop_assert_eq!(r.head(), model.len() as u64);
                        continue;
                    }
                    Op::Read { back, len } => {
                        let back = back * scale as i64;
                        ((model.len() as i64 - back).max(0) as u64, len * scale)
                    }
                    Op::ReadAbsolute { pos, len } => (pos * scale as u64, len * scale),
                };
                let head = model.len() as u64;
                let oldest = head.saturating_sub(ring as u64);
                prop_assert_eq!(r.oldest(), oldest);
                let got = read_exact(&r, pos, len);
                if pos < oldest {
                    prop_assert_eq!(got, Err(Lapped { oldest }));
                } else if pos >= head {
                    prop_assert_eq!(got, Ok(vec![]));
                } else {
                    let end = (pos as usize + len).min(model.len());
                    prop_assert_eq!(got, Ok(model[pos as usize..end].to_vec()));
                }
            }
            // Whatever the ring still holds reads back in full at the end.
            let head = model.len() as u64;
            let oldest = head.saturating_sub(ring as u64);
            prop_assert_eq!(read_exact(&r, oldest, ring), Ok(model[oldest as usize..].to_vec()));
        }

        /// A header of arbitrary bytes never panics `open`, and if it is accepted every call stays in bounds.
        #[test]
        fn arbitrary_headers_never_panic(
            edits in prop::collection::vec((0usize..48, any::<u8>()), 0..6),
            dynamic in prop::collection::vec((128usize..512 + 2 * 96, any::<u8>()), 0..24),
            cut in prop::option::of(0usize..1200),
        ) {
            let (t, mut bytes) = valid_file(small(128));
            for (off, value) in edits { bytes[off] = value; }
            for (off, value) in dynamic { bytes[off] = value; }
            if let Some(cut) = cut { bytes.truncate(cut.min(bytes.len())); }
            std::fs::write(t.path(), &bytes).unwrap();
            if let Ok(r) = Reader::open(&t.0) {
                let mut buf = [0u8; 300];
                for pos in [0, r.oldest(), r.head().wrapping_sub(1), r.head(), u64::MAX] {
                    if let Ok(n) = r.read_at(pos, &mut buf) {
                        prop_assert!(n <= r.layout().ring_bytes);
                    }
                }
                let _ = (r.modes(), r.child(), r.answered(), r.read_checkpoint());
                r.write_checkpoint(1, b"ok").unwrap();
                prop_assert_eq!(r.read_checkpoint(), Some((1, b"ok".to_vec())));
            }
        }

        /// Checkpoints of any size and content come back exactly, newest first.
        #[test]
        fn checkpoints_round_trip(
            writes in prop::collection::vec((any::<u64>(), prop::collection::vec(any::<u8>(), 0..65)), 1..12),
        ) {
            let t = Temp::shm();
            let _w = Writer::create(&t.0, small(64)).unwrap();
            let r = Reader::open(&t.0).unwrap();
            for (pos, payload) in writes {
                r.write_checkpoint(pos, &payload).unwrap();
                prop_assert_eq!(Viewer::open(&t.0).unwrap().read_checkpoint(), Some((pos, payload)));
            }
        }
    }

    #[test]
    fn model_test_reads_real_bytes() {
        // Guards the property test above against being vacuous: a fixed run of the same shape must verify a
        // known amount of data, including reads that straddle the wrap.
        let t = Temp::shm();
        let mut w = Writer::create(&t.0, small(64)).unwrap();
        let r = Reader::open(&t.0).unwrap();
        let mut verified = 0;
        let mut lapped = 0;
        for i in 0..2000usize {
            write_pattern(&mut w, i % 23);
            let head = r.head();
            for back in [1u64, 13, 63, 64, 65, 200] {
                let pos = head.saturating_sub(back);
                match read_exact(&r, pos, 64) {
                    Ok(bytes) => {
                        assert_eq!(bytes, pattern(pos, (head - pos) as usize));
                        verified += bytes.len();
                    }
                    Err(Lapped { oldest }) => {
                        assert_eq!(oldest, head - 64);
                        assert!(pos < oldest);
                        lapped += 1;
                    }
                }
            }
        }
        assert!(verified > 250_000, "{verified}");
        assert!(lapped > 3000, "{lapped}");
    }

    #[test]
    fn handles_are_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<Writer>();
        check::<Reader>();
        check::<Viewer>();
    }
}
