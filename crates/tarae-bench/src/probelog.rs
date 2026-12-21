//! Reading what `probe` wrote: the ground truth between a runtime and the program it holds.

use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Start,
    In,
    Out,
    Size,
    Exit,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub ns: u128,
    pub kind: Kind,
    pub len: usize,
    /// The chunk itself when the probe ran with `--full`, else its first 48 bytes.
    pub data: Vec<u8>,
}

#[derive(Default, Clone, Debug)]
pub struct Log {
    pub events: Vec<Event>,
}

fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            if b[i + 1] == b'\\' {
                out.push(b'\\');
                i += 2;
                continue;
            }
            if b[i + 1] == b'x' && i + 3 < b.len() {
                let hex = std::str::from_utf8(&b[i + 2..i + 4]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

impl Log {
    pub fn read(path: &Path) -> Log {
        let Ok(bytes) = std::fs::read(path) else {
            return Log::default();
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut events = Vec::new();
        for line in text.lines() {
            let mut it = line.splitn(4, ' ');
            let (Some(ns), Some(kind), Some(len)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            let Ok(ns) = ns.parse() else { continue };
            let kind = match kind {
                "start" => Kind::Start,
                "in" => Kind::In,
                "out" => Kind::Out,
                "size" => Kind::Size,
                "exit" => Kind::Exit,
                _ => continue,
            };
            events.push(Event {
                ns,
                kind,
                len: len.parse().unwrap_or(0),
                data: unescape(it.next().unwrap_or("")),
            });
        }
        Log { events }
    }

    pub fn start(&self) -> Option<u128> {
        self.events
            .iter()
            .find(|e| e.kind == Kind::Start)
            .map(|e| e.ns)
    }
    pub fn exit(&self) -> Option<&Event> {
        self.events.iter().find(|e| e.kind == Kind::Exit)
    }
    pub fn first(&self, kind: Kind, after: u128) -> Option<&Event> {
        self.events.iter().find(|e| e.kind == kind && e.ns >= after)
    }
    pub fn last(&self, kind: Kind) -> Option<&Event> {
        self.events.iter().rev().find(|e| e.kind == kind)
    }

    /// One direction as a single stream, with the stamp of the chunk each byte arrived in.
    fn stream(&self, kind: Kind, after: u128) -> (Vec<u8>, Vec<(usize, u128)>) {
        let mut bytes = Vec::new();
        let mut ends = Vec::new();
        for e in self
            .events
            .iter()
            .filter(|e| e.kind == kind && e.ns >= after)
        {
            bytes.extend_from_slice(&e.data);
            ends.push((bytes.len(), e.ns));
        }
        (bytes, ends)
    }

    fn stamp_at(ends: &[(usize, u128)], offset: usize) -> u128 {
        ends.iter()
            .find(|(end, _)| offset < *end)
            .map_or(0, |(_, ns)| *ns)
    }

    /// When the last byte of `needle` passed, searching the stream from `after` on. A needle split over two
    /// chunks is found, and stamped with the chunk that completed it.
    pub fn find(&self, kind: Kind, needle: &[u8], after: u128) -> Option<u128> {
        let (bytes, ends) = self.stream(kind, after);
        let at = crate::util::find(&bytes, needle)?;
        Some(Self::stamp_at(&ends, at + needle.len() - 1))
    }

    /// Everything that went one way from `after` on.
    pub fn bytes(&self, kind: Kind, after: u128) -> Vec<u8> {
        self.stream(kind, after).0
    }

    /// Answers the scripted model gave: `(stamp, n)` for each `ok N` or `done N` the program drew as a line of its
    /// own. The agent draws it after a line feed or straight after an erase (`ESC[J`), so the test is "not in the
    /// middle of a word, and the line ends after the number". A redraw repeats old answers, so callers compare
    /// `n` with what was seen before.
    pub fn answers(&self, word: &str) -> Vec<(u128, u64)> {
        let (bytes, ends) = self.stream(Kind::Out, 0);
        let lead = format!("{word} ");
        let lead = lead.as_bytes();
        let mut found = Vec::new();
        let mut from = 0;
        while let Some(rel) = crate::util::find(&bytes[from..], lead) {
            let at = from + rel;
            let digits_at = at + lead.len();
            let mut end = digits_at;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            let fresh_line = at > 0 && matches!(bytes[at - 1], b'\n' | b'J');
            // The carriage return also proves the number is complete and not still arriving.
            if fresh_line && end > digits_at && bytes.get(end) == Some(&b'\r') {
                let n = std::str::from_utf8(&bytes[digits_at..end])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                found.push((Self::stamp_at(&ends, end), n));
            }
            from = digits_at;
        }
        // A terminal that was given no width makes the agent draw one character per line: `o`, `k`, `3`, `5`.
        // The same answer, so the same stamp; only the shape differs.
        let tall: Vec<u8> = word.bytes().flat_map(|c| [c, b'\r', b'\n']).collect();
        let mut from = 0;
        while let Some(rel) = crate::util::find(&bytes[from..], &tall) {
            let at = from + rel;
            let mut end = at + tall.len();
            let mut n = 0u64;
            let mut digits = 0;
            while end + 2 < bytes.len()
                && bytes[end].is_ascii_digit()
                && &bytes[end + 1..end + 3] == b"\r\n"
            {
                n = n * 10 + u64::from(bytes[end] - b'0');
                digits += 1;
                end += 3;
            }
            if at > 0
                && bytes[at - 1] == b'\n'
                && digits > 0
                && end < bytes.len()
                && !bytes[end].is_ascii_digit()
            {
                found.push((Self::stamp_at(&ends, end - 1), n));
            }
            from = at + tall.len();
        }
        found.sort_unstable();
        found
    }

    /// The first answer that had not been drawn before `after`: the turn that a send at `after` started.
    pub fn new_answer(&self, word: &str, after: u128) -> Option<(u128, u64)> {
        let all = self.answers(word);
        let seen: Vec<u64> = all
            .iter()
            .filter(|(ns, _)| *ns < after)
            .map(|(_, n)| *n)
            .collect();
        all.into_iter()
            .find(|(ns, n)| *ns >= after && !seen.contains(n))
    }

    /// How many distinct new answers appeared from `after` on.
    pub fn new_answers(&self, word: &str, after: u128) -> usize {
        let all = self.answers(word);
        let seen: Vec<u64> = all
            .iter()
            .filter(|(ns, _)| *ns < after)
            .map(|(_, n)| *n)
            .collect();
        let mut fresh: Vec<u64> = all
            .iter()
            .filter(|(ns, n)| *ns >= after && !seen.contains(n))
            .map(|(_, n)| *n)
            .collect();
        fresh.sort_unstable();
        fresh.dedup();
        fresh.len()
    }
}

/// The exit line of a log too big to parse on every poll (the throughput run writes a line per kilobyte).
pub fn tail_exit(path: &Path) -> Option<(u128, i32)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(256))).ok()?;
    // The window can open in the middle of an escaped byte or a character; lossy reading shrugs that off.
    let mut raw = Vec::new();
    f.read_to_end(&mut raw).ok()?;
    let s = String::from_utf8_lossy(&raw);
    let line = s.lines().rev().find(|l| l.contains(" exit "))?;
    let mut it = line.split(' ');
    let ns = it.next()?.parse().ok()?;
    let code = it.nth(1)?.parse().ok()?;
    Some((ns, code))
}

/// The start stamp, read from the head of the file for the same reason.
pub fn head_start(path: &Path) -> Option<u128> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 512];
    let n = f.read(&mut buf).ok()?;
    let s = String::from_utf8_lossy(&buf[..n]);
    let line = s.lines().next()?;
    let mut it = line.split(' ');
    let ns = it.next()?.parse().ok()?;
    (it.next()? == "start").then_some(ns)
}
