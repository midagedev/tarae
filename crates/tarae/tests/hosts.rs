//! The sessions of another machine. The machine is another home here, and `tarae bridge` runs without an `ssh`.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::Value;

static NEXT: AtomicU32 = AtomicU32::new(0);

/// See `daemon.rs`.
fn tarae() -> PathBuf {
    static TURN: AtomicU32 = AtomicU32::new(0);
    let Some(named) = std::env::var_os("TARAE_PROGRAM") else {
        return env!("CARGO_BIN_EXE_tarae").into();
    };
    let programs: Vec<PathBuf> = std::env::split_paths(&named).collect();
    programs[TURN.fetch_add(1, Ordering::Relaxed) as usize % programs.len()].clone()
}

/// Two homes: `near`, with a link, and `far`, whose sessions it is for.
struct Two {
    root: PathBuf,
    link: Option<Child>,
}

impl Two {
    fn new() -> Two {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/tarae-h{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("user")).unwrap();
        Two { root, link: None }
    }

    fn near(&self) -> PathBuf {
        self.root.join("n")
    }

    fn far(&self) -> PathBuf {
        self.root.join("f")
    }

    /// What starts the bridge. Its shell writes its number down, which stays that of the bridge.
    fn bridge(&self, before: &str) -> String {
        format!(
            "{before} unset ONLY_NEAR; echo $$ > {root}/pid; TARAE_HOME={far} HOME={root}/user exec {tarae} bridge",
            root = self.root.display(),
            far = self.far().display(),
            tarae = tarae().display()
        )
    }

    fn try_link(&self, name: &str, script: &str) -> Command {
        let mut command = Command::new(tarae());
        command
            .args(["link", name, "--while-stdin", "--", "/bin/sh", "-c", script])
            .env("TARAE_HOME", self.near())
            .env("ONLY_NEAR", "a secret")
            .stdin(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    fn link(&mut self, script: &str) {
        self.link = Some(self.try_link("far", script).spawn().unwrap());
    }

    fn linked() -> Two {
        let mut two = Two::new();
        let bridge = two.bridge("");
        two.link(&bridge);
        two.until("up");
        two
    }

    fn state(&self) -> Value {
        std::fs::read_to_string(self.near().join("hosts/far/state"))
            .ok()
            .map_or(Value::Null, |it| serde_json::from_str(&it).unwrap())
    }

    fn until(&self, state: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let now = self.state();
            if now["state"] == state {
                return now;
            }
            assert!(Instant::now() < deadline, "never {state}: {now}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn pid(&self) -> i32 {
        let text = std::fs::read_to_string(self.root.join("pid")).unwrap();
        text.trim().parse().unwrap()
    }

    fn signal(&self, signal: i32) {
        // SAFETY: a plain call, with the number of a process that the test's link has started.
        unsafe { libc::kill(self.pid(), signal) };
    }

    /// A command here.
    fn cmd(&self, args: &[&str]) -> Output {
        Command::new(tarae())
            .args(args)
            .env("TARAE_HOME", self.near())
            .env("ONLY_NEAR", "a secret")
            .env_remove("TARAE_SESSION")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// A command here for the sessions there.
    fn there(&self, args: &[&str]) -> String {
        let out = self.cmd(&[&["--host", "far"], args].concat());
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout).trim_end().to_owned()
    }

    fn until_shows(&self, id: &str, what: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let screen = self.there(&["read", id]);
            if screen.contains(what) {
                return screen;
            }
            assert!(Instant::now() < deadline, "never {what:?}:\n{screen}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn connect(&self) -> UnixStream {
        let stream = UnixStream::connect(self.near().join("hosts/far/daemon.sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        stream
    }

    /// Answers for the daemon there: a connection that sends `b` gets `BULK` bytes, others get back what they send.
    /// What it gives says each time that one has ended.
    fn answers(&self, bulk: usize) -> Receiver<()> {
        std::fs::create_dir_all(self.far()).unwrap();
        let listener = UnixListener::bind(self.far().join("daemon.sock")).unwrap();
        let (says, ends) = channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let says = says.clone();
                std::thread::spawn(move || {
                    let _says = Says(says);
                    let mut room = vec![0u8; 64 << 10];
                    while let Ok(n @ 1..) = stream.read(&mut room) {
                        if room[0] != b'b' {
                            let _ = stream.write_all(&room[..n]);
                            continue;
                        }
                        let mut left = bulk;
                        while left > 0 {
                            let count = left.min(room.len());
                            if stream.write_all(&room[..count]).is_err() {
                                return;
                            }
                            left -= count;
                        }
                        return;
                    }
                });
            }
        });
        ends
    }
}

/// Says that a thread has ended, however it did.
struct Says(Sender<()>);

impl Drop for Says {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

impl Drop for Two {
    fn drop(&mut self) {
        if let Some(mut link) = self.link.take() {
            drop(link.stdin.take());
            let _ = link.wait();
        }
        for home in [self.near(), self.far()] {
            if !home.join("daemon.lock").exists() {
                continue;
            }
            let run = |args: &[&str]| {
                Command::new(tarae())
                    .args(args)
                    .env("TARAE_HOME", &home)
                    .output()
                    .unwrap()
            };
            for line in text(&run(&["ls"]).stdout).lines() {
                if let Ok(session) = serde_json::from_str::<Value>(line) {
                    run(&["rm", session["id"].as_str().unwrap_or(""), "--force"]);
                }
            }
            run(&["daemon", "stop"]);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn is_alive(pid: i32) -> bool {
    // SAFETY: only asks.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A key there and back.
fn key(stream: &mut UnixStream) -> Duration {
    let began = Instant::now();
    stream.write_all(b"k").unwrap();
    stream.read_exact(&mut [0u8]).unwrap();
    began.elapsed()
}

#[test]
fn the_sessions_there_are_used_as_those_here() {
    let two = Two::linked();
    let state = two.state();
    let version = text(&two.cmd(&["--version"]).stdout);
    assert_eq!(
        version.trim(),
        format!("tarae {}", state["version"].as_str().unwrap())
    );
    assert_eq!(state["why"], Value::Null);
    assert_eq!(state["pid"], two.link.as_ref().unwrap().id());

    // There was no daemon there. This starts one, and none here.
    let script = "pwd; echo \"[$ONLY_NEAR]\"; stty -echo; exec cat";
    let id = two.there(&["run", "--label", "over", "--", "sh", "-c", script]);
    let screen = two.until_shows(&id, "[]");
    assert!(screen.contains("/user"), "not in the home there: {screen}");
    assert!(two.far().join("daemon.lock").exists());
    assert_eq!(two.cmd(&["daemon", "info"]).status.code(), Some(1));

    two.there(&["type", "over", "한글이 갔다가 온다\r"]);
    two.until_shows("over", "한글이 갔다가 온다");
    assert!(two.there(&["ls"]).contains("\"over\""));
    assert!(two.there(&["daemon", "info"]).contains("\"sessions\":1"));

    // Attached: the frames of the daemon there, unchanged.
    let mut stream = two.connect();
    stream
        .write_all(b"{\"id\":1,\"method\":\"attach\",\"params\":{\"session\":\"over\"}}\n")
        .unwrap();
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).unwrap();
    assert!(line.contains("\"result\""), "{line}");
    let mut read = || tarae::attach::read_frame(&mut stream).unwrap();
    let (kind, picture) = read();
    assert_eq!(kind, tarae::wire::to_client::REPAINT);
    assert!(text(&picture).contains("한글이"));
    two.there(&["type", "over", "live\r"]);
    let mut seen = String::new();
    while !seen.contains("live") {
        seen.push_str(&text(&read().1));
    }

    let missing = two.cmd(&["--host", "far", "get", "no-such"]);
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn what_belongs_to_the_other_machine_is_left_to_it() {
    let two = Two::linked();
    for args in [
        &["daemon", "stop"][..],
        &["daemon"],
        &["bridge"],
        &["link", "x", "--", "true"],
        &["report", "idle"],
        &[],
    ] {
        let out = two.cmd(&[&["--host", "far"], args].concat());
        assert_eq!(out.status.code(), Some(64), "{args:?}");
    }
    let out = two.cmd(&["--host", "nowhere", "ls"]);
    assert!(text(&out.stderr).contains("nowhere isn't linked"));
    assert_eq!(two.state()["state"], "up");
}

#[test]
fn twenty_connections_at_once_get_their_own_bytes_back() {
    let mut two = Two::new();
    let _ends = two.answers(0);
    let bridge = two.bridge("");
    two.link(&bridge);
    two.until("up");
    std::thread::scope(|scope| {
        for number in 0..20u8 {
            let mut stream = two.connect();
            scope.spawn(move || {
                let sent: Vec<u8> = (0..700_000)
                    .map(|n: u32| (n as u8).wrapping_mul(31) ^ number | 0x80)
                    .collect();
                let mut got = vec![0u8; sent.len()];
                let mut reads = stream.try_clone().unwrap();
                std::thread::scope(|scope| {
                    scope.spawn(|| stream.write_all(&sent).unwrap());
                    reads.read_exact(&mut got).unwrap();
                });
                assert!(got == sent, "connection {number}");
            });
        }
    });
}

#[test]
fn a_connection_ends_there_as_it_did_here() {
    let mut two = Two::new();
    let ends = two.answers(300_000);
    let bridge = two.bridge("");
    two.link(&bridge);
    two.until("up");
    // One that has said its last still gets what comes, and then the end.
    let mut stream = two.connect();
    stream.write_all(b"last words").unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut got = String::new();
    stream.read_to_string(&mut got).unwrap();
    assert_eq!(got, "last words");
    // The other side closes after all it had to say.
    let mut stream = two.connect();
    stream.write_all(b"b").unwrap();
    let mut got = Vec::new();
    stream.read_to_end(&mut got).unwrap();
    assert_eq!(got.len(), 300_000);
    ends.recv_timeout(Duration::from_secs(5)).unwrap();
    ends.recv_timeout(Duration::from_secs(5)).unwrap();
    // Those that go are gone there too, also from one that is still sending to them.
    for round in 0..300 {
        let mut stream = two.connect();
        stream
            .write_all(if round % 2 == 0 { b"b" } else { b"k" })
            .unwrap();
        if round % 3 > 0 {
            stream.read_exact(&mut [0u8]).unwrap();
        }
    }
    for round in 0..300 {
        let ended = ends.recv_timeout(Duration::from_secs(5));
        assert!(ended.is_ok(), "{round} of 300 were let go");
    }
}

#[test]
fn a_flood_on_one_connection_holds_up_no_key_on_another() {
    const BULK: usize = 200 << 20;
    let mut two = Two::new();
    let _ends = two.answers(BULK);
    let bridge = two.bridge("");
    two.link(&bridge);
    two.until("up");

    let mut keys = two.connect();
    let mut quiet: Vec<Duration> = (0..200).map(|_| key(&mut keys)).collect();
    // One that nobody reads, too.
    let mut stuck = two.connect();
    stuck.write_all(b"b").unwrap();

    let mut flood = two.connect();
    flood.write_all(b"b").unwrap();
    let began = Instant::now();
    let reader = std::thread::spawn(move || {
        let mut room = vec![0u8; 64 << 10];
        let mut got = 0;
        while let n @ 1.. = flood.read(&mut room).unwrap() {
            got += n;
        }
        (got, began.elapsed())
    });
    let mut busy = Vec::new();
    while !reader.is_finished() {
        busy.push(key(&mut keys));
    }
    let (got, took) = reader.join().unwrap();
    assert_eq!(got, BULK);
    quiet.sort();
    busy.sort();
    let at = |all: &[Duration], part: usize| all[(all.len() - 1) * part / 100];
    println!(
        "200 MiB in {took:?}; a key: alone {:?} (99%: {:?}), beside it {:?} (99%: {:?}, worst {:?}, {} keys)",
        at(&quiet, 50),
        at(&quiet, 99),
        at(&busy, 50),
        at(&busy, 99),
        at(&busy, 100),
        busy.len()
    );
    assert!(at(&busy, 50) < Duration::from_millis(50));
    assert_eq!(two.state()["state"], "up");
}

#[test]
fn a_line_that_freezes_is_given_up_and_made_again() {
    let two = Two::linked();
    let id = two.there(&["run", "--", "sh", "-c", "echo here; exec cat"]);
    two.until_shows(&id, "here");
    let mut held = two.connect();
    let frozen = two.pid();
    two.signal(libc::SIGSTOP);
    let began = Instant::now();
    assert_eq!(
        held.read(&mut [0u8]).unwrap(),
        0,
        "closed, not left to wait"
    );
    let took = began.elapsed();
    assert!(
        took > Duration::from_secs(3) && took < Duration::from_secs(10),
        "{took:?}"
    );
    let down = two.until("down");
    assert_eq!(down["why"], "no answer for 6 s");
    two.until("up");
    println!(
        "frozen: closed after {took:?}, up again after {:?}",
        began.elapsed()
    );
    assert!(!is_alive(frozen), "the frozen command is left");
    two.until_shows(&id, "here");
}

#[test]
fn a_command_that_is_killed_is_started_again() {
    let two = Two::linked();
    let id = two.there(&["run", "--", "sh", "-c", "echo here; exec cat"]);
    two.until_shows(&id, "here");
    let mut held = two.connect();
    two.signal(libc::SIGKILL);
    let began = Instant::now();
    assert_eq!(held.read(&mut [0u8]).unwrap(), 0);
    let took = began.elapsed();
    assert!(took < Duration::from_secs(1), "{took:?}");
    two.until("down");
    two.until("up");
    println!(
        "killed: closed after {took:?}, up again after {:?}",
        began.elapsed()
    );
    two.until_shows(&id, "here");
}

#[test]
fn while_there_is_no_line_a_caller_hears_so_at_once() {
    let mut two = Two::new();
    two.link("echo $$ > /dev/null; exec sleep 60");
    two.until("connecting");
    let began = Instant::now();
    assert_eq!(two.connect().read(&mut [0u8]).unwrap_or(0), 0);
    let out = two.cmd(&["--host", "far", "ls"]);
    assert_eq!(out.status.code(), Some(64));
    assert!(
        text(&out.stderr).contains("far is connecting"),
        "{}",
        text(&out.stderr)
    );
    assert!(began.elapsed() < Duration::from_secs(2));
}

#[test]
fn it_finds_the_greeting_behind_what_a_shell_prints() {
    let mut two = Two::new();
    let noise = "echo Welcome; echo a warning >&2; printf 'no line end';";
    let bridge = two.bridge(noise);
    two.link(&bridge);
    assert_eq!(two.until("up")["why"], Value::Null);
    assert_eq!(two.there(&["ls"]), "");
}

#[test]
fn it_says_why_the_other_side_is_no_use_and_tries_again_when_asked() {
    let mut two = Two::new();
    let ready = two.root.join("ready");
    let bridge = two.bridge("");
    two.link(&format!(
        "if [ ! -e {} ]; then printf 'motd\\n'; echo 'sh: tarae: not found' >&2; exit 127; fi; {bridge}",
        ready.display()
    ));
    assert_eq!(two.until("refused")["why"], "sh: tarae: not found");
    std::fs::write(&ready, "").unwrap();
    let mut stdin = two.link.as_mut().unwrap().stdin.take().unwrap();
    stdin.write_all(b"\n").unwrap();
    two.until("up");
    two.link.as_mut().unwrap().stdin = Some(stdin);

    for (script, why) in [
        ("printf 'TARAE-BRIDGE 99 9.9\\n'; sleep 9", "protocol 99"),
        ("printf 'TARAE-BRIDGE 1 9.9\\r\\n'; sleep 9", "ssh -T"),
        ("head -c 100000 /dev/zero; sleep 9", "isn't a tarae bridge"),
        ("exit 3", "exited with 3"),
    ] {
        let mut two = Two::new();
        two.link(script);
        let said = two.until("refused");
        assert!(said["why"].as_str().unwrap().contains(why), "{said}");
    }
    // It greets, and then says what no bridge does.
    let mut two = Two::new();
    two.link("printf 'TARAE-BRIDGE 1 9.9\\n'; head -c 100000 /dev/urandom; sleep 9");
    let said = two.until("down");
    assert!(
        said["why"].as_str().unwrap().contains("the other side is"),
        "{said}"
    );
}

#[test]
fn a_link_ends_with_its_stdin_and_its_command_with_it() {
    let mut two = Two::linked();
    let command = two.pid();
    let mut link = two.link.take().unwrap();
    drop(link.stdin.take());
    assert!(link.wait().unwrap().success());
    assert!(!is_alive(command));
    assert_eq!(two.state()["state"], "down");
    assert!(!two.near().join("hosts/far/daemon.sock").exists());
}

#[test]
fn a_bridge_ends_when_its_link_is_killed() {
    let mut two = Two::linked();
    let command = two.pid();
    let mut link = two.link.take().unwrap();
    link.kill().unwrap();
    link.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_alive(command) {
        assert!(Instant::now() < deadline, "the bridge is left");
        std::thread::sleep(Duration::from_millis(5));
    }
    // What it left behind is in nobody's way.
    let bridge = two.bridge("");
    two.link(&bridge);
    let deadline = Instant::now() + Duration::from_secs(10);
    while two.state()["pid"] != two.link.as_ref().unwrap().id() || two.state()["state"] != "up" {
        assert!(Instant::now() < deadline, "{}", two.state());
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_name_is_linked_once_and_has_to_fit() {
    let two = Two::linked();
    let refused = |two: &Two, name: &str| {
        let mut command = two.try_link(name, "sleep 60");
        let out = command.stderr(Stdio::piped()).output().unwrap();
        assert_eq!(out.status.code(), Some(64), "{name}");
        text(&out.stderr)
    };
    assert!(refused(&two, "far").contains("already linked"));
    assert!(refused(&two, "../far").contains("can't be a host's name"));
    let long = "x".repeat(60);
    let mut deep = Two::new();
    deep.root = deep.root.join("a-folder-with-a-long-name");
    std::fs::create_dir_all(&deep.root).unwrap();
    assert!(refused(&deep, &long).contains("bytes, and a socket's path"));
    let top: &Path = deep.root.parent().unwrap();
    let _ = std::fs::remove_dir_all(top);
    assert_eq!(two.state()["state"], "up");
}
