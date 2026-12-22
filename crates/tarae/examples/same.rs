//! Prints what the parts of tarae that have no input or output make of random input, so that two compilers' builds
//! can be compared: `same CASES` prints a hash for each case, and `same CASES CASE` all of that one.
//!
//! Rattle has a standard library of its own, so code that both compilers take may still behave differently, and only
//! running both shows it (`docs/rattle.md`).

use std::fmt::Write;

use tarae::draft::Draft;
use tarae::filter::QueryFilter;
use tarae::json;
use tarae::wire::{self, Parsed, Spec};
use tarae_ring::ModeLatch;
use tarae_vt::{SnapshotOpts, Terminal, TextOpts};

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }
}

const TEXT: &[&str] = &[
    "hello ",
    "a",
    "0123456789",
    "  ",
    "한글",
    "漢字",
    "😀",
    "e\u{301}",
    "👩\u{200d}💻",
    "🇰🇷",
    "→│█",
    "ｱ",
    "\r\n",
    "\n",
    "\r",
    "\t",
    "\x08",
    "\x7f",
    "ready> ",
];

const SEQUENCES: &[&str] = &[
    "\x1b[?2004h",
    "\x1b[?2004l",
    "\x1b[?1049h",
    "\x1b[?1049l",
    "\x1b[?1004h",
    "\x1b[?25l",
    "\x1b[?2026h",
    "\x1b[?1000;1006h",
    "\x1b[?1;2004$p",
    "\x1b[H",
    "\x1b[2J",
    "\x1b[K",
    "\x1b[1J",
    "\x1b[c",
    "\x1b[>c",
    "\x1b[6n",
    "\x1b[5n",
    "\x1b[?u",
    "\x1b[>1u",
    "\x1b[<u",
    "\x1b[0m",
    "\x1b[1;31m",
    "\x1b[38;5;200m",
    "\x1b[48;2;1;2;3m",
    "\x1b[4:3m",
    "\x1b[7m",
    "\x1b]0;title\x07",
    "\x1b]2;제목\x1b\\",
    "\x1b]7;file:///tmp/a%20b\x07",
    "\x1b]10;?\x07",
    "\x1b]11;?\x1b\\",
    "\x1b]4;1;?\x07",
    "\x1b]133;A\x07",
    "\x1b]133;B\x07",
    "\x1b]133;C\x07",
    "\x1b]133;D;1\x07",
    "\x1b]7501;?\x07",
    "\x1b]7501;state=working\x07",
    "\x1b]7501;state=blocked;kind=permission\x07",
    "\x1b]7501;state=done;id=a/1\x07",
    "\x1b]7501;state=working;id=a/1;message=eA==\x07",
    "\x1b]9;note\x07",
    "\x1b]777;notify;t;b\x07",
    "\x1b]8;;http://example.com\x07",
    "\x1b]8;;\x07",
    "\x1b7",
    "\x1b8",
    "\x1bM",
    "\x1bD",
    "\x1b(0",
    "\x1b(B",
    "\x1b[r",
    "\x1bc",
    "\x1bP$qm\x1b\\",
    "\x1bP+q544e\x1b\\",
    "\x1b[>q",
    "\x1b[18t",
    "\x1b[3;",
    "\x1b]0;cut",
    "\x1b",
];

/// What a program prints, whole sequences and torn ones.
fn output(random: &mut Random, pieces: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..pieces {
        match random.below(12) {
            0..=4 => out.extend_from_slice(random.pick(TEXT).as_bytes()),
            5..=8 => out.extend_from_slice(random.pick(SEQUENCES).as_bytes()),
            9 | 10 => {
                let (a, b) = (random.below(45), random.below(130));
                let end = random.pick(&[
                    "H", "A", "B", "C", "D", "G", "d", "r", "L", "M", "P", "@", "X", "S", "T", "J",
                    "K",
                ]);
                out.extend_from_slice(format!("\x1b[{a};{b}{end}").as_bytes());
            }
            _ => out.push(random.next() as u8),
        }
    }
    out
}

fn terminal(random: &mut Random, out: &mut String) {
    let size = |random: &mut Random| (2 + random.below(120) as u16, 1 + random.below(40) as u16);
    let (cols, rows) = size(random);
    let mut term = Terminal::new(cols, rows, 200);
    let mut latch = ModeLatch::new();
    let mut filter = QueryFilter::default();
    let mut now = 0;
    for _ in 0..1 + random.below(6) {
        let pieces = random.below(60);
        let bytes = output(random, pieces);
        let live = random.below(4) > 0;
        let mut at = 0;
        while at < bytes.len() {
            let n = (1 + random.below(40)).min(bytes.len() - at);
            let piece = &bytes[at..at + n];
            at += n;
            now += random.below(50) as u64;
            for effect in term.feed(piece, live, now) {
                let _ = writeln!(out, "{effect:?}");
            }
            let _ = writeln!(
                out,
                "latch {:?} mid {}",
                latch.feed(piece),
                term.mid_sequence()
            );
            let mut passed = Vec::new();
            filter.feed(piece, &mut passed);
            let _ = writeln!(out, "passed {passed:?} {}", filter.alt_screen());
        }
        if random.below(3) == 0 {
            let (cols, rows) = size(random);
            term.resize(cols, rows);
        }
        let _ = writeln!(out, "{:?}\n{:?}", term.modes(), term.status());
        let _ = writeln!(
            out,
            "{:?} {:?} {:?} {:?} {} {:?}",
            term.size(),
            term.title(),
            term.cwd(),
            term.cursor(),
            term.history_len(),
            term.last_output_ms()
        );
    }
    let (_, rows) = term.size();
    for row in 0..rows {
        let _ = writeln!(out, "{} {:?}", term.row_wrapped(row), term.row(row));
    }
    let history_lines = random.below(300);
    let text = TextOpts {
        history_lines,
        unwrap: random.below(2) == 0,
    };
    let snapshot = SnapshotOpts { history_lines };
    let _ = writeln!(out, "{}\n{:?}", term.text(text), term.snapshot(snapshot));
    let _ = writeln!(out, "{:?}", term.status().replay());
}

/// Mostly well formed.
fn json_text(random: &mut Random, depth: usize, out: &mut String) {
    match random.below(if depth > 4 { 7 } else { 10 }) {
        0 => out.push_str(random.pick(&["null", "true", "false", "nul", "", "tru e"])),
        1 | 2 => out.push_str(random.pick(&[
            "0",
            "-0",
            "1",
            "-1",
            "18446744073709551615",
            "18446744073709551616",
            "-9223372036854775808",
            "-9223372036854775809",
            "1e5",
            "1E-7",
            "1.5",
            "0.1",
            "1e999",
            "01",
            "1.",
            "123456789.123456789",
            "5e-324",
            "1.7976931348623157e308",
            "2.2250738585072014e-308",
            "-",
            "1e",
            "9007199254740993",
        ])),
        3 => {
            let bits = f64::from_bits(random.next());
            let _ = write!(out, "{bits:e}");
        }
        4..=6 => {
            out.push('"');
            for _ in 0..random.below(5) {
                out.push_str(random.pick(&[
                    "a",
                    "é",
                    "한",
                    "\\n",
                    "\\\"",
                    "\\\\",
                    "\\/",
                    "\\u0041",
                    "\\ud83d\\ude00",
                    "\\ud83d",
                    "\\udc00x",
                    "\\x",
                    "\\u12",
                    "\u{1}",
                    "\u{7f}",
                    "\\u0000",
                    "\\b\\f\\r\\t",
                ]));
            }
            out.push('"');
        }
        7 | 8 => {
            out.push('[');
            for index in 0..random.below(4) {
                if index > 0 {
                    out.push_str(random.pick(&[",", ", ", ",", ",\n"]));
                }
                json_text(random, depth + 1, out);
            }
            out.push(']');
        }
        _ => {
            out.push('{');
            for index in 0..random.below(4) {
                if index > 0 {
                    out.push(',');
                }
                let key = random.pick(&["\"b\"", "\"a\"", "\"a\\u0062\"", "\"\"", "\"한\"", "x"]);
                let _ = write!(out, "{key}: ");
                json_text(random, depth + 1, out);
            }
            out.push('}');
        }
    }
}

fn protocol(random: &mut Random, out: &mut String) {
    for _ in 0..20 {
        let mut text = String::new();
        json_text(random, 0, &mut text);
        match json::parse(&text) {
            Ok(value) => {
                let _ = writeln!(out, "{text} => {value} {value:?}");
                let _ = writeln!(
                    out,
                    "again {}",
                    json::parse(&value.to_string()) == Ok(value)
                );
            }
            Err(why) => {
                let _ = writeln!(out, "{text} => {why}");
            }
        }
    }
    let mut frames = Vec::new();
    for _ in 0..random.below(5) {
        let len = random.below(40);
        let payload = output(random, len);
        wire::frame(random.next() as u8, &payload, &mut frames);
    }
    frames.truncate(random.below(frames.len() + 1).max(frames.len() / 2));
    let mut at = 0;
    while let Parsed::Frame {
        kind,
        payload,
        used,
    } = wire::parse(&frames[at..])
    {
        let _ = writeln!(out, "frame {kind} {payload:?} {used}");
        at += used;
    }
    let mut noise = Vec::new();
    for _ in 0..random.below(300) {
        noise.push(random.next() as u8);
    }
    let _ = writeln!(out, "{:?}", Spec::decode(&noise).map(|s| s.encode()));
    let mut draft = Draft::default();
    for _ in 0..10 {
        let typed = output(random, 3);
        draft.typed(&typed);
        let _ = writeln!(out, "draft {typed:?} {}", draft.present());
    }
}

fn main() {
    let mut arguments = std::env::args()
        .skip(1)
        .filter_map(|a| a.parse::<u64>().ok());
    let cases = arguments.next().unwrap_or(1000);
    let only = arguments.next();
    for case in 0..cases {
        if only.is_some_and(|only| only != case) {
            continue;
        }
        let mut random = Random((case + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut out = String::new();
        if case % 2 == 0 {
            terminal(&mut random, &mut out);
        } else {
            protocol(&mut random, &mut out);
        }
        if only.is_some() {
            print!("{out}");
        }
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in out.as_bytes() {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
        println!("{case} {} {hash:016x}", out.len());
    }
}
