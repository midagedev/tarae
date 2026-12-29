//! MB/s of `Terminal::feed` on plain text and on dense SGR output, and how long a snapshot of what that leaves takes.
//!
//! `cargo run --release -p tarae-vt --example throughput`

use std::time::Instant;

use tarae_vt::{SnapshotOpts, Terminal, TextOpts};

const SIZE: usize = 32 << 20;

fn plain() -> Vec<u8> {
    let line =
        b"The quick brown fox jumps over the lazy dog; 0123456789 abcdefghijklmnopqrstuvwxyz.\r\n";
    line.iter().copied().cycle().take(SIZE).collect()
}

fn dense_sgr() -> Vec<u8> {
    let mut out = Vec::with_capacity(SIZE + 64);
    let mut n = 0u32;
    while out.len() < SIZE {
        let (r, g, b) = (n % 256, (n * 7) % 256, (n * 13) % 256);
        out.extend_from_slice(
            format!(
                "\x1b[38;2;{r};{g};{b}m\x1b[1mab\x1b[0m\x1b[48;5;{}mc",
                n % 256
            )
            .as_bytes(),
        );
        n += 1;
        if n.is_multiple_of(20) {
            out.extend_from_slice(b"\x1b[0m\r\n");
        }
    }
    out
}

fn measure(name: &str, data: &[u8]) {
    let mut best = 0f64;
    for _ in 0..3 {
        let mut term = Terminal::new(120, 40, 10_000);
        let start = Instant::now();
        // The size a daemon reads from a ring in one go.
        for chunk in data.chunks(64 << 10) {
            std::hint::black_box(term.feed(chunk, true, 0));
        }
        let megabytes = data.len() as f64 / (1 << 20) as f64;
        best = best.max(megabytes / start.elapsed().as_secs_f64());
        // Also keeps a compiler that ignores `black_box` from leaving the work out.
        assert!(term.history_len() == 10_000 && !term.text(TextOpts::default()).is_empty());
    }
    let mut term = Terminal::new(120, 40, 10_000);
    term.feed(data, true, 0);
    let opts = SnapshotOpts {
        history_lines: 10_000,
    };
    let mut times: Vec<f64> = (0..101)
        .map(|_| {
            let start = Instant::now();
            std::hint::black_box(term.snapshot(opts));
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    times.sort_by(f64::total_cmp);
    println!(
        "{name:<10} {best:>7.0} MiB/s, a snapshot with 10,000 rows of history {:.2} ms",
        times[50]
    );
}

fn main() {
    measure("plain", &plain());
    measure("dense-sgr", &dense_sgr());
}
