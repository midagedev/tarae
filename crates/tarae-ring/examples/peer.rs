//! The other process of a ring, for `tests/process.rs`: `peer ROLE KIND NAME`.
//!
//! The tests run it as a copy of themselves. A copy that another compiler made, named by `TARAE_RING_PEER`, holds
//! the two to one layout and one order of the atomic operations.

use std::io::{Read, Write};
use std::time::{Duration, Instant};
use tarae_ring::{Backing, ChildState, Lapped, Layout, ModeLatch, Reader, Viewer, Writer};

pub const LAYOUT: Layout = Layout {
    ring_bytes: 1 << 20,
    checkpoint_bytes: 4096,
};

/// Content repeats with a prime period, so a chunk for any position is a slice of one table and the writing
/// process spends its time inside `write` (where the kill should land), while a byte moved by any multiple of
/// the ring size is still wrong.
pub const PERIOD: u64 = 65_521;

pub fn pat(pos: u64) -> u8 {
    ((pos % PERIOD).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as u8
}

/// `table(n)[pos % PERIOD..][..len]` is the content for `len <= n` bytes at `pos`.
pub fn table(max_len: usize) -> Vec<u8> {
    (0..PERIOD + max_len as u64).map(pat).collect()
}

pub fn chunk_at(table: &[u8], pos: u64, len: usize) -> &[u8] {
    &table[(pos % PERIOD) as usize..][..len]
}

#[track_caller]
pub fn verify(pos: u64, bytes: &[u8]) {
    for (i, b) in bytes.iter().enumerate() {
        let at = pos + i as u64;
        assert_eq!(*b, pat(at), "wrong byte at position {at}");
    }
}

pub fn backing_from(kind: &str, name: &str) -> Backing {
    match kind {
        "shm" => Backing::Shm { name: name.into() },
        "file" => Backing::File { path: name.into() },
        other => panic!("unknown backing kind {other}"),
    }
}

/// Plays `role` until it is done or killed.
pub fn play(role: &str, backing: &Backing) {
    match role {
        "flooding-writer" => flooding_writer(backing),
        "misbehaving-reader" => misbehaving_reader(backing),
        "waking-writer" => waking_writer(
            &mut Writer::create(backing, LAYOUT).unwrap(),
            backing,
            &mut std::io::stdout(),
        ),
        "parking-reader" => {
            parking_reader(&Reader::open(backing).unwrap(), &mut std::io::stdin());
        }
        other => panic!("unknown role {other}"),
    }
}

/// The largest chunk the flooding writer uses: what a keeper reads from a pty at once.
pub const MAX_CHUNK: usize = 64 << 10;

/// Creates the ring and writes until killed, in chunks of one byte to `MAX_CHUNK`.
///
/// Unthrottled it laps a 1 MiB ring every few tens of microseconds, which starves any reader. So it first
/// writes at a pace a reader can follow (a pause per quarter ring), and once the reader raises its `waiting`
/// flag — the parent's signal that it has verified enough — it does nothing but write, so that the kill
/// almost always lands inside a copy.
fn flooding_writer(backing: &Backing) -> ! {
    let mut writer = Writer::create(backing, LAYOUT).unwrap();
    writer.set_child(ChildState::Running {
        pid: std::process::id(),
    });
    let mut latch = ModeLatch::new();
    writer.set_modes(latch.feed(b"\x1b[?2004h\x1b[?1049h"));
    let table = table(MAX_CHUNK);
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut paced = 0usize;
    loop {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let len = match seed % 16 {
            0 => MAX_CHUNK,
            1..=4 => 1 + (seed >> 8) as usize % 64,
            _ => 1 + (seed >> 8) as usize % MAX_CHUNK,
        };
        writer.write(chunk_at(&table, writer.head(), len));
        paced += len;
        if paced >= LAYOUT.ring_bytes / 4 {
            paced = 0;
            if !writer.reader_waiting() {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
    }
}

/// Opens the ring as the daemon would and then does everything a broken or hostile reader can do through the
/// API, until killed.
fn misbehaving_reader(backing: &Backing) -> ! {
    let reader = Reader::open(backing).unwrap();
    let mut buf = vec![0u8; 64 << 10];
    let payload = vec![0xabu8; LAYOUT.checkpoint_bytes];
    let mut pos = reader.oldest();
    let mut n = 0u64;
    loop {
        n += 1;
        match reader.read_at(pos, &mut buf) {
            Ok(len) => {
                verify(pos, &buf[..len]);
                pos += len as u64;
            }
            Err(Lapped { oldest }) => pos = oldest,
        }
        reader.set_waiting(n.is_multiple_of(2));
        reader.advance_answered(if n.is_multiple_of(3) { u64::MAX } else { pos });
        if n.is_multiple_of(64) {
            reader.write_checkpoint(pos, &payload).unwrap();
        }
    }
}

/// How often the two sides below race for the wake-up.
pub const ROUNDS: u64 = 200_000;

/// Writes a byte, wakes the reader if it says that it is parked, and waits until it has taken the byte.
///
/// The reader parks at about the time of the next write, so one of the two has to see the other: here, that it is
/// waiting, or there, that the head has moved. Neither does if either side's store and load change places.
pub fn waking_writer(writer: &mut Writer, backing: &Backing, wake: &mut impl Write) {
    let answered = Viewer::open(backing).unwrap();
    for round in 0..ROUNDS {
        // Shifts the write across the other side's parking.
        for step in 0..round % 509 {
            std::hint::black_box(step);
        }
        writer.write(&[pat(round)]);
        if writer.take_reader_waiting() {
            wake.write_all(b"w").unwrap();
            wake.flush().unwrap();
        }
        let asked = Instant::now();
        let mut spins = 0u32;
        while answered.answered() <= round {
            std::hint::spin_loop();
            spins += 1;
            if spins == 1 << 16 {
                spins = 0;
                std::thread::yield_now();
                assert!(
                    asked.elapsed() < Duration::from_secs(10),
                    "the wake-up of round {round} was lost"
                );
            }
        }
    }
}

/// Takes the bytes of [`waking_writer`], and parks in a read of `wake` when there is none. Returns how often.
pub fn parking_reader(reader: &Reader, wake: &mut impl Read) -> u64 {
    let mut pos = 0;
    let mut parks = 0;
    let mut buf = [0u8; 64];
    while pos < ROUNDS {
        let n = reader.read_at(pos, &mut buf).unwrap();
        verify(pos, &buf[..n]);
        pos += n as u64;
        if n > 0 {
            reader.advance_answered(pos);
            continue;
        }
        reader.set_waiting(true);
        if reader.head() == pos {
            parks += 1;
            assert!(wake.read(&mut buf).unwrap() > 0, "the writer gave up");
        }
        reader.set_waiting(false);
    }
    parks
}

// The test takes this file as a module.
#[allow(dead_code)]
fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [role, kind, name] = arguments.as_slice() else {
        panic!("peer ROLE KIND NAME");
    };
    play(role, &backing_from(kind, name));
}
