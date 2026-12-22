//! Micro-benchmark of the ring and the mode latch. Plain `std::time`, best of several runs.
//!
//! ```text
//! cargo run --release -p tarae-ring --example bench
//! ```

use std::hint::black_box;
use std::time::Instant;
use tarae_ring::{Backing, Layout, ModeLatch, Reader, Writer};

const RUNS: usize = 5;

/// Runs `work` (which processes `bytes` bytes) several times and returns the best rate in bytes per second.
fn best(bytes: u64, mut work: impl FnMut()) -> f64 {
    (0..RUNS)
        .map(|_| {
            let start = Instant::now();
            work();
            bytes as f64 / start.elapsed().as_secs_f64()
        })
        .fold(0.0, f64::max)
}

fn gb(rate: f64) -> String {
    format!("{:6.2} GB/s", rate / 1e9)
}

fn mb(rate: f64) -> String {
    format!("{:8.0} MB/s", rate / 1e6)
}

fn text(len: usize) -> Vec<u8> {
    let line = b"   Compiling tarae-ring v0.0.0 (/home/user/src/tarae/crates/tarae-ring)\r\n";
    line.iter().copied().cycle().take(len).collect()
}

fn coloured(len: usize) -> Vec<u8> {
    let line = b"\x1b[1m\x1b[32m   Compiling\x1b[0m tarae-ring v0.0.0 \x1b[38;5;244m(/home/user/src/tarae)\x1b[0m\r\n";
    line.iter().copied().cycle().take(len).collect()
}

fn main() {
    let backing = Backing::Shm {
        name: format!("trbench{}", std::process::id()),
    };
    let _ = Writer::unlink(&backing);
    let layout = Layout::default();
    let mut writer = Writer::create(&backing, layout).expect("create ring");
    let reader = Reader::open(&backing).expect("open ring");
    println!(
        "ring {} MiB, checkpoint slots {} KiB, shared memory",
        layout.ring_bytes >> 20,
        layout.checkpoint_bytes >> 10
    );

    let total: u64 = 4 << 30;
    println!("\nwriter ({} GiB per run, best of {RUNS})", total >> 30);
    for chunk_len in [64usize, 4 << 10, 64 << 10, 1 << 20] {
        let chunk = text(chunk_len);
        // Unaligned on purpose: a pty read rarely lands on a word boundary.
        writer.write(b"abc");
        let count = total / chunk_len as u64;
        let rate = best(count * chunk_len as u64, || {
            for _ in 0..count {
                writer.write(black_box(&chunk));
            }
        });
        println!(
            "  write {:>8}-byte chunks   {}   {:7.1} ns/call",
            chunk_len,
            gb(rate),
            chunk_len as f64 / rate * 1e9
        );
    }

    println!("\nwriter + latch, as the keeper runs them (4 KiB chunks)");
    for (name, data) in [("plain text", text(4096)), ("coloured", coloured(4096))] {
        let mut latch = ModeLatch::new();
        let count = total / 4096;
        let rate = best(count * 4096, || {
            for _ in 0..count {
                let modes = latch.feed(black_box(&data));
                writer.write(&data);
                writer.set_modes(modes);
                black_box(writer.reader_waiting());
            }
        });
        println!("  {name:<12} {}", gb(rate));
    }

    println!(
        "\nreader, ring full and quiet ({} GiB per run)",
        total >> 30
    );
    for buf_len in [4usize << 10, 64 << 10, 1 << 20] {
        let mut buf = vec![0u8; buf_len];
        let count = total / buf_len as u64;
        let span = (layout.ring_bytes - buf_len) as u64;
        let rate = best(count * buf_len as u64, || {
            let oldest = reader.oldest();
            let mut at = 0u64;
            for _ in 0..count {
                let n = reader.read_at(oldest + at, &mut buf).expect("not lapped");
                assert_eq!(n, buf_len);
                black_box(&buf);
                // Walk the ring at an odd stride so reads are unaligned and wrap.
                at = (at + buf_len as u64 + 13) % span;
            }
        });
        println!(
            "  read_at {:>8}-byte buffer {}   {:7.1} ns/call",
            buf_len,
            gb(rate),
            buf_len as f64 / rate * 1e9
        );
    }

    println!(
        "\ncheckpoint ({} KiB payload)",
        layout.checkpoint_bytes >> 10
    );
    let payload = text(layout.checkpoint_bytes);
    let count = 2000u64;
    let rate = best(count * payload.len() as u64, || {
        for i in 0..count {
            reader.write_checkpoint(i, black_box(&payload)).unwrap();
        }
    });
    println!(
        "  write_checkpoint  {}   {:6.1} us/call",
        gb(rate),
        payload.len() as f64 / rate * 1e6
    );
    let rate = best(count * payload.len() as u64, || {
        for _ in 0..count {
            black_box(reader.read_checkpoint().unwrap());
        }
    });
    println!(
        "  read_checkpoint   {}   {:6.1} us/call",
        gb(rate),
        payload.len() as f64 / rate * 1e6
    );

    println!("\nmode latch (1 GiB per run)");
    let total: u64 = 1 << 30;
    let escapes: Vec<u8> = b"\x1b[?2004h\x1b[?1049;2004l\x1b[38;2;1;2;3m"
        .iter()
        .copied()
        .cycle()
        .take(64 << 10)
        .collect();
    let binary: Vec<u8> = (0..64u32 << 10)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    for (name, data) in [
        ("plain text, 64 KiB chunks", text(64 << 10)),
        ("plain text, 4 KiB chunks", text(4 << 10)),
        ("plain text, 64-byte chunks", text(64)),
        ("coloured build log, 4 KiB", coloured(4 << 10)),
        ("random bytes, 64 KiB", binary),
        ("nothing but escapes, 64 KiB", escapes),
    ] {
        let mut latch = ModeLatch::new();
        let count = total / data.len() as u64;
        let rate = best(count * data.len() as u64, || {
            for _ in 0..count {
                black_box(latch.feed(black_box(&data)));
            }
        });
        println!("  {name:<28} {}", mb(rate));
    }
    // The same without trust in `black_box`, which a compiler may ignore: the text changes with every call, and
    // the answer is only right if the scan has got as far as the escape at its end.
    let mut latch = ModeLatch::new();
    let mut data = text(64 << 10);
    let end = data.len() - 8;
    let count = total / data.len() as u64;
    let rate = best(total, || {
        let mut on = 0;
        for i in 0..count {
            data[(i as usize * 4099) % end] ^= 1;
            data[end..].copy_from_slice(if i % 3 == 0 {
                b"\x1b[?2004h"
            } else {
                b"\x1b[?2004l"
            });
            on += u64::from(!latch.feed(&data).is_empty());
        }
        assert_eq!(on, count.div_ceil(3));
    });
    println!("  {:<28} {}", "checked text, 64 KiB chunks", mb(rate));

    Writer::unlink(&backing).expect("unlink ring");
}
