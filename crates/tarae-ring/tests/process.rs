//! Two real processes on one ring, one of them killed with SIGKILL.
//!
//! The child is this test binary re-executed with `TARAE_RING_CHILD` set; `child_entry` is then the only test
//! that runs and it never returns. The parent owns the backing object's name and removes it — a process killed
//! with SIGKILL cannot.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tarae_ring::{Backing, ChildState, Lapped, Layout, ModeLatch, Modes, Reader, Viewer, Writer};

const ROLE: &str = "TARAE_RING_CHILD";
const KIND: &str = "TARAE_RING_KIND";
const NAME: &str = "TARAE_RING_NAME";

const LAYOUT: Layout = Layout {
    ring_bytes: 1 << 20,
    checkpoint_bytes: 4096,
};

/// Content repeats with a prime period, so a chunk for any position is a slice of one table and the writing
/// process spends its time inside `write` (where the kill should land), while a byte moved by any multiple of
/// the ring size is still wrong.
const PERIOD: u64 = 65_521;

fn pat(pos: u64) -> u8 {
    ((pos % PERIOD).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as u8
}

/// `table(n)[pos % PERIOD..][..len]` is the content for `len <= n` bytes at `pos`.
fn table(max_len: usize) -> Vec<u8> {
    (0..PERIOD + max_len as u64).map(pat).collect()
}

fn chunk_at(table: &[u8], pos: u64, len: usize) -> &[u8] {
    &table[(pos % PERIOD) as usize..][..len]
}

#[track_caller]
fn verify(pos: u64, bytes: &[u8]) {
    for (i, b) in bytes.iter().enumerate() {
        let at = pos + i as u64;
        assert_eq!(*b, pat(at), "wrong byte at position {at}");
    }
}

fn backing_from(kind: &str, name: &str) -> Backing {
    match kind {
        "shm" => Backing::Shm { name: name.into() },
        "file" => Backing::File { path: name.into() },
        other => panic!("unknown backing kind {other}"),
    }
}

/// Not a test of its own: the body of the child process.
#[test]
fn child_entry() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    let backing = backing_from(&std::env::var(KIND).unwrap(), &std::env::var(NAME).unwrap());
    match role.as_str() {
        "flooding-writer" => flooding_writer(&backing),
        "misbehaving-reader" => misbehaving_reader(&backing),
        other => panic!("unknown role {other}"),
    }
}

/// The largest chunk the flooding writer uses: what a keeper reads from a pty at once.
const MAX_CHUNK: usize = 64 << 10;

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

fn spawn(role: &str, backing: &Backing) -> Child {
    let (kind, name) = match backing {
        Backing::Shm { name } => ("shm", name.clone()),
        Backing::File { path } => ("file", path.to_str().unwrap().to_owned()),
    };
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_entry", "--nocapture", "--test-threads=1"])
        .env(ROLE, role)
        .env(KIND, kind)
        .env(NAME, name)
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

/// Kills the child on every way out of a test, including a failed assertion, and removes the ring.
struct Guard {
    child: Child,
    backing: Backing,
}

impl Guard {
    fn kill(&mut self) -> std::process::ExitStatus {
        self.child.kill().unwrap(); // SIGKILL
        self.child.wait().unwrap()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = Writer::unlink(&self.backing);
    }
}

fn backings(tag: &str) -> [Backing; 2] {
    let id = std::process::id();
    [
        Backing::Shm {
            name: format!("trp{id}-{tag}"),
        },
        Backing::File {
            path: std::env::temp_dir().join(format!("trp{id}-{tag}.ring")),
        },
    ]
}

fn megabytes(debug: u64, release: u64) -> u64 {
    (if cfg!(debug_assertions) {
        debug
    } else {
        release
    }) << 20
}

#[test]
fn writer_killed_mid_flood() {
    if std::env::var(ROLE).is_ok() {
        return;
    }
    for backing in backings("k") {
        let _ = Writer::unlink(&backing);
        let mut guard = Guard {
            child: spawn("flooding-writer", &backing),
            backing: backing.clone(),
        };

        // The ring appears when the child has created it; until its header is complete, open fails cleanly.
        let deadline = Instant::now() + Duration::from_secs(30);
        let reader = loop {
            match Reader::open(&backing) {
                Ok(reader) => break reader,
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(err) => panic!("the child never produced a ring: {err}"),
            }
        };
        assert_eq!(reader.layout(), LAYOUT);

        // Chase the live writer, verifying every byte that is handed out.
        let ring = LAYOUT.ring_bytes as u64;
        let mut buf = vec![0u8; 32 << 10];
        let mut pos = 0u64;
        let (mut verified, mut lapped) = (0u64, 0u64);
        let goal = megabytes(64, 512);
        let deadline = Instant::now() + Duration::from_secs(120);
        while verified < goal {
            assert!(Instant::now() < deadline, "the writer stalled at {pos}");
            match reader.read_at(pos, &mut buf) {
                Ok(n) => {
                    verify(pos, &buf[..n]);
                    pos += n as u64;
                    verified += n as u64;
                }
                Err(Lapped { oldest }) => {
                    assert!(oldest > pos);
                    pos = oldest;
                    lapped += 1;
                }
            }
        }
        assert_eq!(
            reader.modes(),
            Modes::BRACKETED_PASTE.union(Modes::ALT_SCREEN)
        );
        assert_eq!(
            reader.child(),
            ChildState::Running {
                pid: guard.child.id()
            }
        );

        // Let the writer loose, then SIGKILL it somewhere inside a write.
        reader.set_waiting(true);
        let unleashed = reader.head() + megabytes(64, 1024);
        let deadline = Instant::now() + Duration::from_secs(60);
        while reader.head() < unleashed {
            assert!(Instant::now() < deadline, "the writer is not flooding");
            std::thread::sleep(Duration::from_millis(1));
        }
        let status = guard.kill();
        assert!(!status.success());

        // Nothing moves any more, and everything from `oldest` to the last published head is intact — for
        // this reader and for one that opens the ring only now.
        let head = reader.head();
        let oldest = reader.oldest();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!((reader.head(), reader.oldest()), (head, oldest));
        assert!(head >= verified && oldest <= head);
        // At most the write that was in progress is missing from the window; the rest must be there.
        assert!(
            head > ring && oldest >= head - ring,
            "oldest {oldest} head {head}"
        );
        assert!(
            head - oldest >= ring - MAX_CHUNK as u64,
            "only {} bytes survived the kill",
            head - oldest
        );
        let late = Viewer::open(&backing).unwrap();
        assert_eq!((late.head(), late.oldest()), (head, oldest));
        for view in [&*reader, &late] {
            let mut at = oldest;
            while at < head {
                let n = view
                    .read_at(at, &mut buf)
                    .expect("published bytes are readable");
                assert!(n > 0);
                verify(at, &buf[..n]);
                at += n as u64;
            }
            assert_eq!(view.read_at(head, &mut buf), Ok(0));
            if oldest > 0 {
                assert_eq!(view.read_at(oldest - 1, &mut buf), Err(Lapped { oldest }));
            }
        }
        // What the dead writer published beside the bytes is still there, and the reader side still works.
        assert_eq!(
            late.modes(),
            Modes::BRACKETED_PASTE.union(Modes::ALT_SCREEN)
        );
        reader
            .write_checkpoint(head, b"after the keeper died")
            .unwrap();
        assert_eq!(
            late.read_checkpoint(),
            Some((head, b"after the keeper died".to_vec()))
        );
        eprintln!(
            "{backing:?}: verified {verified} live bytes ({lapped} laps), killed at head {head}, \
             {} bytes readable, {} lost to the write in progress",
            head - oldest,
            ring.min(head) - (head - oldest),
        );
    }
}

#[test]
fn reader_killed_writer_unaffected() {
    if std::env::var(ROLE).is_ok() {
        return;
    }
    for backing in backings("r") {
        let _ = Writer::unlink(&backing);
        let mut writer = Writer::create(&backing, LAYOUT).unwrap();
        let mut guard = Guard {
            child: spawn("misbehaving-reader", &backing),
            backing: backing.clone(),
        };
        let max_len = 64 << 10;
        let table = table(max_len);
        let write_some = |writer: &mut Writer, bytes: u64| {
            let until = writer.head() + bytes;
            let mut slowest = Duration::ZERO;
            let mut i = 0usize;
            while writer.head() < until {
                i += 1;
                let len = 1 + (i * 7919) % max_len;
                let chunk = chunk_at(&table, writer.head(), len);
                let before = Instant::now();
                writer.write(chunk);
                let _ = writer.reader_waiting();
                slowest = slowest.max(before.elapsed());
            }
            slowest
        };

        // With the reader alive and misbehaving. Wait until it has demonstrably been at work.
        let viewer = Viewer::open(&backing).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut slowest = Duration::ZERO;
        while viewer.read_checkpoint().is_none() || viewer.answered() != u64::MAX {
            assert!(
                Instant::now() < deadline,
                "the reader child never got going"
            );
            slowest = slowest.max(write_some(&mut writer, 1 << 20));
        }
        slowest = slowest.max(write_some(&mut writer, megabytes(32, 256)));
        assert!(
            guard.child.try_wait().unwrap().is_none(),
            "the reader child died on its own (it verifies what it reads)"
        );

        // Kill it mid-whatever (quite possibly mid-checkpoint) and keep writing.
        let status = guard.kill();
        assert!(!status.success());
        let waiting_left_behind = writer.reader_waiting();
        slowest = slowest.max(write_some(&mut writer, megabytes(32, 256)));
        writer.set_modes(Modes::FOCUS);
        writer.set_child(ChildState::Signaled { pid: 1, signal: 9 });
        // Generous: this catches a writer that blocks, not one that was descheduled.
        assert!(slowest < Duration::from_secs(5), "a write took {slowest:?}");

        // A new daemon picks up where things are.
        let head = writer.head();
        let reader = Reader::open(&backing).unwrap();
        let ring = LAYOUT.ring_bytes as u64;
        assert_eq!((reader.head(), reader.oldest()), (head, head - ring));
        let mut window = vec![0u8; LAYOUT.ring_bytes];
        assert_eq!(reader.read_at(head - ring, &mut window), Ok(window.len()));
        verify(head - ring, &window);
        assert_eq!(reader.modes(), Modes::FOCUS);
        assert_eq!(reader.child(), ChildState::Signaled { pid: 1, signal: 9 });
        assert_eq!(
            reader.answered(),
            u64::MAX,
            "the garbage the dead reader left"
        );
        // Its last complete checkpoint survives even if it died inside the next one...
        let (_, payload) = reader.read_checkpoint().expect("a complete checkpoint");
        assert_eq!(payload, vec![0xabu8; LAYOUT.checkpoint_bytes]);
        // ...and a new one replaces it.
        reader.write_checkpoint(head, b"new daemon").unwrap();
        assert_eq!(
            reader.read_checkpoint(),
            Some((head, b"new daemon".to_vec()))
        );
        reader.set_waiting(false);
        assert!(!writer.reader_waiting());
        eprintln!(
            "{backing:?}: wrote {head} bytes, slowest write {slowest:?}, waiting flag left {waiting_left_behind}"
        );
    }
}
