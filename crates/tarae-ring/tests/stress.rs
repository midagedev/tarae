//! One writer flooding, readers racing it, through the public API only.
//!
//! Every byte is a function of its absolute position, so a torn, duplicated, shifted or missing byte in anything
//! `read_at` returns as `Ok` fails the test.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use tarae_ring::{Backing, Lapped, Layout, Reader, Viewer, Writer};

fn pat(pos: u64) -> u8 {
    (pos.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as u8
}

fn fill(from: u64, buf: &mut [u8]) {
    for (i, b) in buf.iter_mut().enumerate() {
        *b = pat(from + i as u64);
    }
}

#[track_caller]
fn verify(pos: u64, bytes: &[u8]) {
    for (i, b) in bytes.iter().enumerate() {
        let at = pos + i as u64;
        assert_eq!(
            *b,
            pat(at),
            "wrong byte at position {at} (read started at {pos}, {} bytes)",
            bytes.len()
        );
    }
}

struct Temp(Backing);

impl Temp {
    fn shm(tag: &str) -> Temp {
        let backing = Backing::Shm {
            name: format!("trs{}-{tag}", std::process::id()),
        };
        let _ = Writer::unlink(&backing);
        Temp(backing)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = Writer::unlink(&self.0);
    }
}

/// A small deterministic generator; the stress tests need variety, not quality.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Default, Debug)]
struct Tally {
    ok_reads: u64,
    ok_bytes: u64,
    lapped: u64,
}

fn flood(ring_bytes: usize, total: u64, max_chunk: usize, tag: &str) {
    let temp = Temp::shm(tag);
    let layout = Layout {
        ring_bytes,
        checkpoint_bytes: 64,
    };
    let mut writer = Writer::create(&temp.0, layout).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(4));
    let ring = ring_bytes as u64;

    // Follows the head and reads everything it can, resynchronising when it is lapped.
    let chaser = {
        let (reader, done, start) = (Reader::open(&temp.0).unwrap(), done.clone(), start.clone());
        thread::spawn(move || {
            let mut tally = Tally::default();
            let mut buf = vec![0u8; 8192];
            let mut pos = 0u64;
            start.wait();
            loop {
                let finished = done.load(Ordering::Acquire);
                match reader.read_at(pos, &mut buf) {
                    Ok(0) => {
                        if finished {
                            break;
                        }
                        std::hint::spin_loop();
                    }
                    Ok(n) => {
                        verify(pos, &buf[..n]);
                        pos += n as u64;
                        tally.ok_reads += 1;
                        tally.ok_bytes += n as u64;
                    }
                    Err(Lapped { oldest }) => {
                        assert!(oldest > pos, "lapped at {pos} but oldest is {oldest}");
                        pos = oldest;
                        tally.lapped += 1;
                    }
                }
            }
            (tally, pos)
        })
    };

    // Reads at the very edge the writer is about to overwrite: this is the reader a check of `head` alone
    // would hand torn bytes to.
    let edge = {
        let (reader, done, start) = (Reader::open(&temp.0).unwrap(), done.clone(), start.clone());
        thread::spawn(move || {
            let mut tally = Tally::default();
            let mut buf = vec![0u8; 4096];
            let mut rng = Rng(0x1234_5678_9abc_def1);
            start.wait();
            while !done.load(Ordering::Acquire) {
                let pos = reader.oldest() + rng.below(64);
                let len = 1 + rng.below(buf.len() as u64) as usize;
                match reader.read_at(pos, &mut buf[..len]) {
                    Ok(n) => {
                        verify(pos, &buf[..n]);
                        tally.ok_reads += u64::from(n > 0);
                        tally.ok_bytes += n as u64;
                    }
                    Err(Lapped { oldest }) => {
                        assert!(oldest > pos);
                        tally.lapped += 1;
                    }
                }
            }
            tally
        })
    };

    // A read-only viewer reading anywhere in (and around) the window, with reads up to the whole ring.
    let roamer = {
        let (viewer, done, start) = (Viewer::open(&temp.0).unwrap(), done.clone(), start.clone());
        thread::spawn(move || {
            let mut tally = Tally::default();
            let mut buf = vec![0u8; ring_bytes];
            let mut rng = Rng(0x0fed_cba9_8765_4321);
            start.wait();
            while !done.load(Ordering::Acquire) {
                let head = viewer.head();
                let pos = head.saturating_sub(rng.below(ring + ring / 4 + 1));
                let len = 1 + rng.below(ring) as usize;
                match viewer.read_at(pos, &mut buf[..len]) {
                    Ok(n) => {
                        verify(pos, &buf[..n]);
                        tally.ok_reads += u64::from(n > 0);
                        tally.ok_bytes += n as u64;
                    }
                    Err(_) => tally.lapped += 1,
                }
            }
            tally
        })
    };

    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut chunk = vec![0u8; max_chunk];
    start.wait();
    while writer.head() < total {
        // Mostly small writes, sometimes exactly the ring or more than it.
        let len = match rng.below(64) {
            0 => ring_bytes.min(max_chunk),
            1 => max_chunk,
            2..=20 => 1 + rng.below(64) as usize,
            _ => 1 + rng.below(max_chunk.min(ring_bytes / 2) as u64) as usize,
        };
        fill(writer.head(), &mut chunk[..len]);
        writer.write(&chunk[..len]);
        if rng.below(512) == 0 {
            // Let readers catch up now and then, so they see quiet states as well as a flood.
            thread::yield_now();
        }
    }
    let head = writer.head();
    done.store(true, Ordering::Release);

    let (chase, chased_to) = chaser.join().unwrap();
    let edge = edge.join().unwrap();
    let roam = roamer.join().unwrap();
    eprintln!(
        "ring {ring_bytes}, {head} bytes written\n  chaser {chase:?}\n  edge   {edge:?}\n  roamer {roam:?}"
    );

    assert_eq!(chased_to, head, "the chaser ends exactly at the head");
    // None of this is worth anything if the readers only ever saw `Lapped` — or never did.
    assert!(
        chase.ok_bytes >= ring.min(head),
        "chaser verified too little: {chase:?}"
    );
    assert!(edge.ok_bytes > 0, "edge reader verified nothing: {edge:?}");
    assert!(edge.lapped > 0, "edge reader was never lapped: {edge:?}");
    assert!(roam.ok_bytes > 0, "roamer verified nothing: {roam:?}");

    // Quiet again: the whole window reads back, and a fresh reader agrees.
    let reader = Reader::open(&temp.0).unwrap();
    assert_eq!(reader.head(), head);
    assert_eq!(reader.oldest(), head - ring);
    let mut window = vec![0u8; ring_bytes];
    assert_eq!(reader.read_at(head - ring, &mut window), Ok(ring_bytes));
    verify(head - ring, &window);
}

fn megabytes(debug: u64, release: u64) -> u64 {
    (if cfg!(debug_assertions) {
        debug
    } else {
        release
    }) << 20
}

#[test]
fn flood_small_ring() {
    // A ring this small is lapped thousands of times a second; chunks may exceed it.
    flood(4096, megabytes(24, 256), 6000, "a");
}

#[test]
fn flood_medium_ring() {
    flood(64 << 10, megabytes(48, 1024), 16 << 10, "b");
}

#[test]
fn flood_unaligned_tiny_ring() {
    // 64 bytes: nearly every write wraps and nearly every read straddles the end.
    flood(64, megabytes(4, 32), 150, "c");
}

/// The wake-up handshake: a reader that parks only after `set_waiting(true)` and one more look at the head is
/// never left asleep with bytes unread.
#[test]
fn no_lost_wakeup() {
    let temp = Temp::shm("w");
    let layout = Layout {
        ring_bytes: 4096,
        checkpoint_bytes: 0,
    };
    let mut writer = Writer::create(&temp.0, layout).unwrap();
    let reader = Reader::open(&temp.0).unwrap();
    let rounds: u64 = if cfg!(debug_assertions) {
        200_000
    } else {
        2_000_000
    };

    // The "socket": the keeper unparks the reader thread instead of sending a byte.
    let consumer = thread::spawn(move || {
        let mut seen = 0u64;
        let mut parks = 0u64;
        while seen < rounds {
            let head = reader.head();
            if head > seen {
                seen = head;
                continue;
            }
            reader.set_waiting(true);
            if reader.head() > seen {
                reader.set_waiting(false);
                continue;
            }
            // If a wake-up were lost this would hit the timeout with the head already moved.
            let before = std::time::Instant::now();
            thread::park_timeout(std::time::Duration::from_secs(20));
            parks += 1;
            assert!(
                before.elapsed() < std::time::Duration::from_secs(20),
                "reader slept through a write: head {} seen {seen}",
                reader.head()
            );
            reader.set_waiting(false);
        }
        parks
    });

    let mut wakeups = 0u64;
    for i in 0..rounds {
        writer.write(&[i as u8]);
        if writer.take_reader_waiting() {
            consumer.thread().unpark();
            wakeups += 1;
        }
        if i % 4096 == 0 {
            thread::yield_now();
        }
    }
    // The reader may park once more after the last write was seen... it cannot: it exits at `rounds`.
    let parks = consumer.join().unwrap();
    eprintln!("{rounds} writes, {wakeups} wake-ups sent, {parks} parks");
}
