//! The keeper as its starter and its daemon see it: a real process, a real pty, a real ring.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use tarae::wire::{self, Spec, to_daemon, to_keeper};
use tarae_ring::{Backing, ChildState, Modes, Reader, Writer};

static NEXT: AtomicU32 = AtomicU32::new(0);

/// The program under test: cargo's build, or the one that `TARAE_PROGRAM` names, such as Rattle's.
fn tarae() -> PathBuf {
    std::env::var_os("TARAE_PROGRAM")
        .map_or_else(|| env!("CARGO_BIN_EXE_tarae").into(), PathBuf::from)
}

struct Session {
    backing: Backing,
    socket: PathBuf,
    dir: PathBuf,
    program: u32,
    reader: Reader,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: signals the program this test started; harmless if it is already gone.
        unsafe { libc::kill(-(self.program as i32), libc::SIGKILL) };
        let _ = Writer::unlink(&self.backing);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn spec(script: &str) -> Spec {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tarae-k-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    Spec {
        socket: dir.join("k.sock"),
        ring: OsString::from(format!("tarae.k{}.{n}", std::process::id())),
        ring_is_file: false,
        ring_bytes: 1 << 20,
        checkpoint_bytes: 1 << 16,
        cols: 80,
        rows: 24,
        cwd: dir,
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        env: vec!["PATH=/usr/bin:/bin".into()],
    }
}

/// Starts a keeper the way the daemon does and returns its one line of verdict.
fn start_raw(spec: &Spec) -> String {
    let mut command = Command::new(tarae());
    command.arg("__keeper");
    verdict_of(command, spec)
}

fn verdict_of(mut command: Command, spec: &Spec) -> String {
    let mut starter = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    starter
        .stdin
        .take()
        .unwrap()
        .write_all(&spec.encode())
        .unwrap();
    let mut verdict = String::new();
    starter
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut verdict)
        .unwrap();
    // The process that was started is not the session: it is already gone, with nothing left to reap later.
    assert!(
        starter.wait().unwrap().success() || verdict.starts_with("err"),
        "{verdict:?}"
    );
    verdict.trim().to_owned()
}

fn start(script: &str) -> Session {
    let spec = spec(script);
    let verdict = start_raw(&spec);
    session(spec, &verdict)
}

fn session(spec: Spec, verdict: &str) -> Session {
    let program = verdict
        .strip_prefix("ok ")
        .unwrap_or_else(|| panic!("{verdict}"))
        .parse()
        .unwrap();
    let backing = Backing::Shm {
        name: spec.ring.to_string_lossy().into_owned(),
    };
    let reader = Reader::open(&backing).unwrap();
    Session {
        backing,
        socket: spec.socket,
        dir: spec.cwd,
        program,
        reader,
    }
}

impl Session {
    fn connect(&self) -> UnixStream {
        let stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
    }

    /// Everything the ring holds from `from` on, as text.
    fn output(&self, from: u64) -> String {
        let mut out = Vec::new();
        let mut at = from;
        let mut buf = [0u8; 8192];
        while let Ok(n) = self.reader.read_at(at, &mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            at += n as u64;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn until(&self, what: &str, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "never: {what}; ring holds {:?}",
                self.output(0)
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn send(stream: &mut UnixStream, kind: u8, payload: &[u8]) {
    let mut frame = Vec::new();
    wire::frame(kind, payload, &mut frame);
    stream.write_all(&frame).unwrap();
}

fn next_frame(stream: &mut UnixStream) -> u8 {
    let mut header = [0u8; wire::FRAME_HEADER];
    stream.read_exact(&mut header).unwrap();
    let mut payload = vec![0; u32::from_le_bytes(header[1..].try_into().unwrap()) as usize];
    stream.read_exact(&mut payload).unwrap();
    match header[0] {
        // How much input it has, which most tests don't ask.
        to_daemon::HOLDS | to_daemon::TAKEN => next_frame(stream),
        kind => kind,
    }
}

#[test]
fn what_the_daemon_types_reaches_the_program_and_what_it_prints_reaches_the_ring() {
    let s = start("printf 'ready\\n'; read line; printf 'got <%s>\\n' \"$line\"; sleep 30");
    s.until("the program's first line", |s| {
        s.output(0).contains("ready")
    });
    let mut daemon = s.connect();
    send(&mut daemon, to_keeper::INPUT, b"hello there\n");
    s.until("the echo", |s| s.output(0).contains("got <hello there>"));
    assert_eq!(s.reader.child(), ChildState::Running { pid: s.program });
}

#[test]
fn with_nobody_connected_a_flood_is_neither_slowed_nor_lost() {
    let started = Instant::now();
    let s = start("head -c 20000000 /dev/zero | tr '\\0' 'x'; printf END; sleep 30");
    s.until("the end of the flood", |s| s.reader.head() >= 20_000_003);
    assert_eq!(s.reader.head(), 20_000_003);
    assert!(s.output(s.reader.head() - 8).ends_with("xxxxxEND"));
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "took {:?}",
        started.elapsed()
    );
}

/// The program writes 131 MB in large pieces, faster than this daemon reads them.
#[test]
fn a_flood_does_not_outrun_a_daemon_that_is_slower_than_the_program() {
    let mut spec =
        spec("read go; dd if=/dev/zero bs=65536 count=2000 2>/dev/null; printf END; sleep 30");
    spec.ring_bytes = 8 << 20;
    let verdict = start_raw(&spec);
    let s = session(spec, &verdict);
    let mut daemon = s.connect();
    send(&mut daemon, to_keeper::INPUT, b"\n");
    let (mut at, mut buf) = (0, vec![0u8; 64 << 10]);
    let end = |tail: &[u8]| tail.ends_with(b"END");
    let mut drawn = Instant::now();
    loop {
        let n = s.reader.read_at(at, &mut buf).expect("overwritten unread");
        if n == 0 {
            // As the daemon does: first the wish, then another look, then sleep.
            s.reader.set_waiting(true);
            if s.reader.head() == at {
                while next_frame(&mut daemon) != to_daemon::WAKE {}
            }
            continue;
        }
        at += n as u64;
        // 80 MB in a second, however late this thread gets its turn.
        drawn = drawn.max(Instant::now() - Duration::from_millis(20));
        drawn += Duration::from_nanos(n as u64 * 1000 / 80);
        while Instant::now() < drawn {
            std::hint::spin_loop();
        }
        if end(&buf[..n]) {
            break;
        }
    }
    assert!(at >= (2000 << 16) + 3);
}

#[test]
fn a_daemon_that_reads_nothing_does_not_stop_the_program() {
    let s = start("read go; head -c 20000000 /dev/zero | tr '\\0' 'x'; printf END; sleep 30");
    let mut daemon = s.connect();
    send(&mut daemon, to_keeper::INPUT, b"\n");
    s.until("the end of the flood", |s| s.reader.head() >= 20_000_003);
}

#[test]
fn a_parked_reader_is_woken_once_for_new_output() {
    let s = start("read go; printf 'one\\n'; read go; printf 'two\\n'; sleep 30");
    let mut daemon = s.connect();
    for word in ["one", "two"] {
        s.reader.set_waiting(true);
        send(&mut daemon, to_keeper::INPUT, b"\n");
        assert_eq!(next_frame(&mut daemon), to_daemon::WAKE);
        s.until(word, |s| s.output(0).contains(word));
    }
    // Not parked: output arrives and no frame does.
    daemon
        .set_read_timeout(Some(Duration::from_millis(150)))
        .unwrap();
    assert!(
        daemon.read(&mut [0u8; 1]).is_err(),
        "a wake-up nobody asked for"
    );
}

#[test]
fn a_restarted_daemon_takes_over_the_same_session() {
    let s = start("while read line; do printf 'echo <%s>\\n' \"$line\"; done");
    let mut first = s.connect();
    send(&mut first, to_keeper::INPUT, b"a\n");
    s.until("first echo", |s| s.output(0).contains("echo <a>"));
    drop(first); // the daemon dies
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        s.reader.child(),
        ChildState::Running { pid: s.program },
        "the session outlived its daemon"
    );

    let mut second = s.connect();
    s.reader.set_waiting(true);
    send(&mut second, to_keeper::INPUT, b"b\n");
    assert_eq!(next_frame(&mut second), to_daemon::WAKE);
    s.until("second echo", |s| s.output(0).contains("echo <b>"));
}

#[test]
fn the_mode_a_program_set_once_is_still_known_after_the_ring_wrapped() {
    let s = start(
        "printf '\\033[?2004h'; head -c 3000000 /dev/zero | tr '\\0' 'x'; printf END; sleep 30",
    );
    s.until("the flood", |s| {
        s.output(s.reader.head().saturating_sub(3)).ends_with("END")
    });
    assert!(
        s.reader.oldest() > 8,
        "the ring did not wrap; the test proves nothing"
    );
    assert!(s.reader.modes().contains(Modes::BRACKETED_PASTE));
}

#[test]
fn the_exit_of_the_program_is_recorded_announced_and_final() {
    let s = start("read go; printf 'last words'; exit 7");
    let mut daemon = s.connect();
    send(&mut daemon, to_keeper::INPUT, b"\n");
    assert_eq!(next_frame(&mut daemon), to_daemon::GONE);
    // Announced only after both: the status and the last byte.
    assert_eq!(
        s.reader.child(),
        ChildState::Exited {
            pid: s.program,
            code: 7
        }
    );
    assert!(s.output(0).ends_with("last words"), "{:?}", s.output(0));
    s.until("the socket to go", |s| !s.socket.exists());
    // The ring outlives the keeper: this is what `read` serves for a finished session.
    assert!(Reader::open(&s.backing).is_ok());
}

#[test]
fn a_signal_from_the_daemon_reaches_the_whole_job() {
    let s = start("sleep 300 & wait");
    let mut daemon = s.connect();
    send(&mut daemon, to_keeper::SIGNAL, &libc::SIGTERM.to_le_bytes());
    assert_eq!(next_frame(&mut daemon), to_daemon::GONE);
    assert_eq!(
        s.reader.child(),
        ChildState::Signaled {
            pid: s.program,
            signal: libc::SIGTERM
        }
    );
}

#[test]
fn a_megabyte_typed_at_a_program_that_is_not_reading_yet_arrives_whole() {
    let s = start("stty raw -echo; printf R; sleep 0.4; head -c 1000000 | wc -c; sleep 30");
    s.until("raw mode", |s| s.output(0).contains('R'));
    let mut daemon = s.connect();
    for _ in 0..100 {
        send(&mut daemon, to_keeper::INPUT, &[b'y'; 10_000]);
    }
    s.until("the count", |s| s.output(0).contains("1000000"));
}

#[test]
fn a_resize_is_seen_by_the_program() {
    let s = start("read go; stty size; sleep 30");
    let mut daemon = s.connect();
    send(&mut daemon, to_keeper::RESIZE, &[132, 0, 43, 0]);
    send(&mut daemon, to_keeper::INPUT, b"\n");
    s.until("the new size", |s| s.output(0).contains("43 132"));
}

#[test]
fn a_program_that_cannot_start_leaves_a_reason_and_nothing_else() {
    let mut spec = spec("true");
    spec.argv = vec!["/nonexistent/agent".into()];
    let verdict = start_raw(&spec);
    assert!(verdict.starts_with("err exec:"), "{verdict}");
    let backing = Backing::Shm {
        name: spec.ring.to_string_lossy().into_owned(),
    };
    assert!(Reader::open(&backing).is_err(), "a ring was left behind");
    assert!(!spec.socket.exists(), "a socket was left behind");
    let _ = std::fs::remove_dir_all(&spec.cwd);
}

#[test]
fn asked_to_stop_the_keeper_hangs_up_on_the_program_and_records_it() {
    let s = start("sleep 300");
    let ps = Command::new("ps")
        .args(["-o", "ppid=", "-p", &s.program.to_string()])
        .output()
        .unwrap();
    let keeper: i32 = String::from_utf8_lossy(&ps.stdout).trim().parse().unwrap();
    // SAFETY: signals the keeper this test started.
    unsafe { libc::kill(keeper, libc::SIGTERM) };
    s.until("the hang-up", |s| {
        s.reader.child()
            == ChildState::Signaled {
                pid: s.program,
                signal: libc::SIGHUP,
            }
    });
    // Who did that is there once the end is known: this test.
    let by = std::fs::read_to_string(s.dir.join("stopped")).unwrap();
    assert!(
        !by.is_empty() && "keeper".starts_with(&by[..6.min(by.len())]),
        "{by:?}"
    );
}

/// A starter that ignores SIGCHLD passes that on, and the kernel then reaps children by itself. The keeper has to
/// undo it, or the exit code is gone.
#[test]
fn an_exit_code_is_seen_even_if_the_starter_ignored_the_deaths_of_children() {
    use std::os::unix::process::CommandExt;
    let spec = spec("exit 7");
    let mut command = Command::new(tarae());
    command.arg("__keeper");
    // SAFETY: signal is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        });
    }
    let verdict = verdict_of(command, &spec);
    let session = session(spec, &verdict);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match session.reader.child() {
            ChildState::Exited { code, .. } => return assert_eq!(code, 7),
            other => assert!(Instant::now() < deadline, "still {other:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_signal_and_a_size_get_past_input_that_the_program_does_not_read() {
    let s = start("trap 'stty size' USR1; stty raw -echo; echo up; while :; do sleep 0.05; done");
    s.until("start-up", |s| s.output(0).contains("up"));
    let mut daemon = s.connect();
    daemon
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    for _ in 0..24 {
        send(&mut daemon, to_keeper::INPUT, &[b'x'; 500_000]);
    }
    send(&mut daemon, to_keeper::RESIZE, &[91, 0, 17, 0]);
    send(&mut daemon, to_keeper::SIGNAL, &libc::SIGUSR1.to_le_bytes());
    s.until("the size", |s| s.output(0).contains("17 91"));

    // The next daemon is told what is still there.
    drop(daemon);
    let mut next = s.connect();
    let mut frame = [0u8; wire::FRAME_HEADER + 4];
    next.read_exact(&mut frame).unwrap();
    assert_eq!(frame[0], to_daemon::HOLDS);
    let held = u32::from_le_bytes(frame[wire::FRAME_HEADER..].try_into().unwrap());
    assert!((11_900_000..=12_000_000).contains(&held), "{held}");
}
