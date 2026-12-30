//! tarae as a calling program sees it: the command line, a daemon, and real programs on real terminals.
//!
//! Each test has a home of its own, and so a daemon of its own. The programs are shell one-liners that behave
//! like the parts of an agent's terminal interface a caller depends on.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

static NEXT: AtomicU32 = AtomicU32::new(0);

/// The program under test: cargo's build, or those that `TARAE_PROGRAM` names, with `:` between them and each in
/// its turn. So two compilers' builds take turns as the caller, and as the daemon that a caller starts.
fn tarae() -> PathBuf {
    static TURN: AtomicU32 = AtomicU32::new(0);
    let Some(named) = std::env::var_os("TARAE_PROGRAM") else {
        return env!("CARGO_BIN_EXE_tarae").into();
    };
    let programs: Vec<PathBuf> = std::env::split_paths(&named).collect();
    programs[TURN.fetch_add(1, Ordering::Relaxed) as usize % programs.len()].clone()
}

struct Home(PathBuf);

impl Home {
    fn new() -> Home {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        // Short on purpose: a unix socket path has about a hundred bytes.
        let dir = PathBuf::from(format!("/tmp/tarae-t{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Home(dir)
    }

    fn cmd(&self, args: &[&str]) -> Output {
        Command::new(tarae())
            .args(args)
            .env("TARAE_HOME", &self.0)
            .env_remove("TARAE_SESSION")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.ok(args);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?} printed {out:?}: {e}"))
    }

    /// Starts `script` under `/bin/sh` and returns the session id.
    fn run(&self, script: &str) -> String {
        self.ok(&[
            "run", "--cols", "100", "--rows", "30", "--", "/bin/sh", "-c", script,
        ])
        .trim()
        .to_owned()
    }

    fn screen(&self, id: &str) -> String {
        self.ok(&["read", id])
    }

    fn until(&self, id: &str, what: &str, done: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let screen = self.screen(id);
            if done(&screen) {
                return screen;
            }
            assert!(
                Instant::now() < deadline,
                "never: {what}\nscreen:\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn daemon_pid(&self) -> i32 {
        self.cmd(&["ls"]);
        self.json(&["daemon", "info"])["pid"].as_i64().unwrap() as i32
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for line in text(&self.cmd(&["ls"]).stdout).lines() {
            if let Ok(session) = serde_json::from_str::<Value>(line) {
                self.cmd(&["rm", session["id"].as_str().unwrap_or(""), "--force"]);
            }
        }
        self.cmd(&["daemon", "stop"]);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A program that takes pastes and shows every byte it receives, control bytes spelled out.
const SHOWS_INPUT: &str = "stty raw -echo; printf '\\033[?2004h'; exec cat -v";

/// An agent in miniature: accepts pastes, and on Enter works for half a second in a child, then answers.
const WORKS_ON_ENTER: &str = "stty -echo; printf '\\033[?2004hready\\n'; \
     n=0; while read line; do sleep 0.5; n=$((n+1)); printf 'answer %s\\n' $n; done";

#[test]
fn a_program_runs_in_the_callers_directory_and_shows_on_read() {
    let home = Home::new();
    let dir = std::env::temp_dir().canonicalize().unwrap();
    let out = Command::new(tarae())
        .args([
            "run",
            "--label",
            "here",
            "--",
            "sh",
            "-c",
            "pwd; echo $TARAE_SESSION; echo $TERM; sleep 30",
        ])
        .env("TARAE_HOME", &home.0)
        .current_dir(&dir)
        .output()
        .unwrap();
    let id = text(&out.stdout).trim().to_owned();
    let screen = home.until("here", "the three lines", |s| s.lines().count() >= 3);
    assert_eq!(
        screen.lines().collect::<Vec<_>>(),
        [dir.to_str().unwrap(), id.as_str(), "xterm-256color"]
    );
    let got = home.json(&["get", "here"]);
    assert_eq!(got["id"], id.as_str());
    assert_eq!(got["exit"], Value::Null);
}

#[test]
fn a_paste_arrives_bracketed_and_whole_and_is_not_submitted() {
    let home = Home::new();
    let id = home.run(SHOWS_INPUT);
    let answer = home.json(&["paste", &id, "/first line\nsecond  \nthird"]);
    assert_eq!(answer["pasted"], true);
    assert_eq!(answer.get("submitted"), None);
    let screen = home.until(&id, "the paste", |s| s.contains("201~"));
    assert_eq!(
        screen.trim(),
        "^[[200~/first line^Msecond  ^Mthird^[[201~",
        "exactly the paste, nothing after it"
    );
}

#[test]
fn a_send_is_the_paste_then_one_enter_with_no_fixed_wait() {
    let home = Home::new();
    let id = home.run(SHOWS_INPUT);
    home.until(&id, "start-up", |_| {
        home.json(&["get", &id])["status"]["bracketed_paste"] == true
    });
    let started = Instant::now();
    // This program only echoes, so no submit can be seen; what is measured is what was typed, and how soon.
    let sent = home.cmd(&["send", "--watch", "20", &id, "hello"]);
    let took = started.elapsed();
    let answer = text(&sent.stdout);
    assert_eq!(home.screen(&id).trim(), "^[[200~hello^[[201~^M");
    // The tools this is measured against sleep 200 ms between the paste and the Enter.
    assert!(
        took < Duration::from_millis(150),
        "send took {took:?}: {answer}"
    );
}

#[test]
fn a_send_before_the_program_is_ready_waits_instead_of_typing_into_the_void() {
    let home = Home::new();
    let gate = home.0.join("go");
    // Until it has started up, this program is not taking pastes, as a starting interface is not.
    let id = home.run(&format!(
        "stty raw -echo; while [ ! -e {} ]; do sleep 0.02; done; printf '\\033[?2004h'; exec cat -v",
        gate.display()
    ));
    let answer = std::thread::scope(|scope| {
        let sending = scope.spawn(|| home.cmd(&["send", "--watch", "20", &id, "kept"]));
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !sending.is_finished(),
            "the send did not wait for the program"
        );
        assert_eq!(
            home.screen(&id).trim(),
            "",
            "typed before the program was ready"
        );
        std::fs::write(&gate, "").unwrap();
        serde_json::from_slice::<Value>(&sending.join().unwrap().stdout).unwrap()
    });
    assert!(answer["ready_ms"].as_u64().unwrap() >= 250, "{answer}");
    assert_eq!(home.screen(&id).trim(), "^[[200~kept^[[201~^M");
}

#[test]
fn a_multi_line_paste_is_refused_at_a_program_that_would_run_it_line_by_line() {
    let home = Home::new();
    let id = home.run("exec cat -v");
    let out = home.cmd(&[
        "paste",
        "--ready-timeout",
        "200",
        &id,
        "echo one\nrm -rf /tmp/x",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["error"]["code"], "not_ready");
    assert_eq!(home.screen(&id).trim(), "", "nothing was typed");
    // The caller can insist.
    home.ok(&["paste", "--raw", &id, "typed anyway"]);
    home.until(&id, "the raw text", |s| s.contains("typed anyway"));
}

#[test]
fn wait_returns_when_the_turn_is_over_for_a_program_that_never_says_so() {
    let home = Home::new();
    let id = home.run(WORKS_ON_ENTER);
    home.until(&id, "ready", |s| s.contains("ready"));
    let sent = home.json(&["send", &id, "do the thing"]);
    assert_eq!(sent["evidence"], "children", "{sent}");
    let started = Instant::now();
    let waited = home.json(&["wait", &id, "--quiet", "200", "--timeout", "8000"]);
    let took = started.elapsed();
    assert_eq!(waited["reached"], true, "{waited}");
    assert_eq!(
        waited["source"], "output",
        "an inference, and it says so: {waited}"
    );
    assert!(
        home.screen(&id).contains("answer 1"),
        "returned before the answer"
    );
    assert!(
        took >= Duration::from_millis(350) && took < Duration::from_secs(3),
        "{took:?}"
    );
}

#[test]
fn a_turn_is_not_over_the_moment_its_child_ends() {
    let home = Home::new();
    // After its child it still needs a moment for the answer, as every program does, only longer.
    let id = home.run(
        r#"stty -echo; exec perl -e '$| = 1; print "\e[?2004hready\n"; while (<STDIN>) {
            system "sleep 0.6"; select undef, undef, undef, 0.2; print "answer ", ++$n, "\n" }'"#,
    );
    home.until(&id, "ready", |s| s.contains("ready"));
    std::thread::sleep(Duration::from_millis(500));
    for turn in 1..=3 {
        home.ok(&["send", &id, "do the thing"]);
        let waited = home.json(&["wait", &id, "--quiet", "400", "--timeout", "8000"]);
        assert_eq!(waited["reached"], true, "{waited}");
        assert!(
            home.screen(&id).contains(&format!("answer {turn}")),
            "returned before the answer: {waited}"
        );
    }
}

#[test]
fn a_program_that_was_just_given_something_is_not_done_with_it() {
    let home = Home::new();
    // It starts nothing and shows nothing until it has the answer.
    let id = home.run(
        r#"stty -echo; exec perl -e '$| = 1; print "ready\n"; while (<STDIN>) {
            select undef, undef, undef, 0.3; print "answer\n" }'"#,
    );
    home.until(&id, "ready", |s| s.contains("ready"));
    std::thread::sleep(Duration::from_millis(700));
    home.ok(&["type", &id, "a line\n"]);
    let waited = home.json(&["wait", &id, "--quiet", "600", "--timeout", "8000"]);
    assert_eq!(waited["reached"], true, "{waited}");
    assert!(
        home.screen(&id).contains("answer"),
        "returned before the answer: {waited}"
    );
}

#[test]
fn a_permanent_helper_process_does_not_make_the_program_look_busy_forever() {
    let home = Home::new();
    // A helper that outlives every turn, as a language server or an MCP server does.
    let id = home.run(&format!("sleep 1000 & {WORKS_ON_ENTER}"));
    home.until(&id, "ready", |s| s.contains("ready"));
    assert_eq!(home.json(&["get", &id])["status"]["busy_children"], 0);
    home.ok(&["send", &id, "go"]);
    let waited = home.json(&["wait", &id, "--quiet", "200", "--timeout", "8000"]);
    assert_eq!(waited["reached"], true, "{waited}");
    assert!(home.screen(&id).contains("answer 1"));
}

#[test]
fn a_question_is_told_with_its_words_while_a_background_task_runs() {
    let home = Home::new();
    // "approve?" in base64.
    let id = home.run(
        "printf '\\033]7501;id=build:state=working\\007'; \
         printf '\\033]7501;state=blocked:kind=permission:msg=YXBwcm92ZT8=\\007asked\\n'; sleep 30",
    );
    home.until(&id, "the question", |s| s.contains("asked"));
    let check = |status: &Value| {
        assert_eq!(status["state"], "blocked", "{status}");
        assert_eq!(status["blocked_kind"], "permission", "{status}");
        assert_eq!(status["message"], "approve?", "{status}");
        assert_eq!(status["tasks"], 1, "{status}");
    };
    check(&home.json(&["get", &id])["status"]);
    home.ok(&["daemon", "stop"]);
    check(&home.json(&["get", &id])["status"]);
}

#[test]
fn a_daemon_that_lets_nobody_in_is_not_taken_for_none() {
    use std::os::unix::fs::PermissionsExt;
    // Whom root asks, answers.
    if text(&Command::new("id").arg("-u").output().unwrap().stdout).trim() == "0" {
        return;
    }
    let home = Home::new();
    let pid = home.daemon_pid();
    let socket = home.0.join("daemon.sock");
    let may = |mode: u32| {
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    may(0);
    for word in ["stop", "info"] {
        let out = home.cmd(&["daemon", word]);
        assert_eq!(out.status.code(), Some(64), "{word}");
        assert_eq!(text(&out.stdout), "", "{word}");
        assert!(
            text(&out.stderr).contains("cannot reach the daemon"),
            "{word}"
        );
    }
    may(0o600);
    assert_eq!(home.daemon_pid(), pid);
    home.ok(&["daemon", "stop"]);
    // Without one there is nothing to stop, and that is well.
    home.ok(&["daemon", "stop"]);
    assert_eq!(
        text(&home.cmd(&["daemon", "info"]).stdout).trim(),
        "{\"running\":false}"
    );
}

#[test]
fn a_daemon_that_hangs_up_was_not_stopped() {
    let home = Home::new();
    std::fs::create_dir_all(&home.0).unwrap();
    let socket = home.0.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || listener.incoming().for_each(drop));
    let out = home.cmd(&["daemon", "stop"]);
    assert_eq!(out.status.code(), Some(64), "{}", text(&out.stdout));
    assert!(text(&out.stderr).contains("cannot reach the daemon"));
    std::fs::remove_file(&socket).unwrap();
}

#[test]
fn a_label_can_change_and_the_next_daemon_knows_it() {
    let home = Home::new();
    let id = home.run("sleep 30");
    assert_eq!(home.json(&["get", &id])["label"], Value::Null);
    home.ok(&["label", &id, "first"]);
    home.ok(&["label", "first", "고친 이름"]);
    assert_eq!(home.json(&["get", "고친 이름"])["id"], id.as_str());
    assert_eq!(home.cmd(&["get", "first"]).status.code(), Some(1));
    home.ok(&["daemon", "stop"]);
    assert_eq!(home.json(&["get", &id])["label"], "고친 이름");
    home.ok(&["label", &id, ""]);
    home.ok(&["daemon", "stop"]);
    assert_eq!(home.json(&["get", &id])["label"], Value::Null);
}

#[test]
fn a_daemon_that_is_not_quite_gone_yet_does_not_keep_the_next_one_away() {
    use std::os::fd::AsRawFd;
    let home = Home::new();
    let id = home.run("sleep 30");
    home.ok(&["daemon", "stop"]);
    // As the last one has it for a moment after its socket is gone.
    let lock = std::fs::File::open(home.0.join("daemon.lock")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    // SAFETY: flock on a descriptor that this test owns.
    while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(lock);
        });
        assert_eq!(home.json(&["get", &id])["id"], id.as_str());
    });
}

#[test]
fn a_status_the_program_states_decides_and_a_background_task_keeps_it_working() {
    let home = Home::new();
    let gate = home.0.join("go");
    let id = home.run(&format!(
        "printf '\\033[?2004h\\033]7501;state=working\\007\\033]7501;id=build/1:state=working\\007'; \
         printf '\\033]7501;state=done\\007root says done\\n'; \
         while [ ! -e {} ]; do sleep 0.02; done; \
         printf '\\033]7501;id=build/1:state=done\\007all done\\n'; sleep 30",
        gate.display()
    ));
    home.until(&id, "the root's done", |s| s.contains("root says done"));
    let status = &home.json(&["get", &id])["status"];
    assert_eq!(
        (&status["state"], &status["source"]),
        (&"working".into(), &"osc7501".into()),
        "{status}"
    );
    let waited = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| home.json(&["wait", &id, "--timeout", "8000"]));
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !waiting.is_finished(),
            "the wait returned while a task was still working"
        );
        std::fs::write(&gate, "").unwrap();
        waiting.join().unwrap()
    });
    assert_eq!(
        (&waited["state"], &waited["source"]),
        (&"done".into(), &"osc7501".into()),
        "{waited}"
    );
    assert!(home.screen(&id).contains("all done"));
}

#[test]
fn a_program_that_asks_its_terminal_gets_one_answer_even_across_a_daemon_restart() {
    let home = Home::new();
    // Asks whether the terminal speaks the status protocol and what it is, then shows what came back.
    let id = home.run("stty raw -echo; printf '\\033]7501;?\\007\\033[c'; exec cat -v");
    let asked = home.until(&id, "the two answers", |s| {
        s.contains("states=") && s.matches("^[[?").count() == 1
    });
    assert!(
        asked.contains(
            "^[]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth^G"
        ),
        "{asked}"
    );
    assert!(
        asked.find("7501").unwrap() < asked.find("^[[?").unwrap(),
        "the status answer comes first: {asked}"
    );

    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(100));
    home.ok(&["type", &id, "after"]);
    let after = home.until(&id, "the typed word", |s| s.contains("after"));
    assert_eq!(
        after.matches("states=").count(),
        1,
        "the old question was answered again: {after}"
    );
    assert_eq!(after.matches("^[[?").count(), 1, "{after}");
}

#[test]
fn the_session_and_its_screen_outlive_a_daemon_killed_without_warning() {
    let home = Home::new();
    let id = home.run(WORKS_ON_ENTER);
    home.until(&id, "ready", |s| s.contains("ready"));
    home.ok(&["send", &id, "one"]);
    home.until(&id, "the first answer", |s| s.contains("answer 1"));
    let before = home.daemon_pid();

    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(before, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(100));

    // The next call starts a daemon, and that daemon finds the session where it was.
    let screen = home.screen(&id);
    assert_ne!(home.daemon_pid(), before);
    assert!(
        screen.contains("ready") && screen.contains("answer 1"),
        "the screen was lost:\n{screen}"
    );
    let status = &home.json(&["get", &id])["status"];
    assert_eq!(status["bracketed_paste"], true, "{status}");
    home.ok(&["send", &id, "two"]);
    home.until(&id, "the second answer", |s| s.contains("answer 2"));
}

#[test]
fn nothing_left_in_the_home_keeps_the_next_daemon_from_starting() {
    let home = Home::new();
    let id = home.run("echo here; sleep 30");
    home.until(&id, "the word", |s| s.contains("here"));
    let kill = || {
        // SAFETY: kills the daemon this test started.
        unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(100));
    };

    kill();
    std::fs::create_dir(home.0.join("sessions").join(u64::MAX.to_string())).unwrap();
    assert!(home.screen(&id).contains("here"));
    let next = home.run("sleep 30");
    assert_eq!(next, "2");

    kill();
    let lock = home.0.join("daemon.lock");
    let mut rights = std::fs::metadata(&lock).unwrap().permissions();
    rights.set_readonly(true);
    std::fs::set_permissions(&lock, rights).unwrap();
    assert!(home.screen(&id).contains("here"));

    kill();
    let socket = home.0.join("daemon.sock");
    std::fs::remove_file(&socket).unwrap();
    std::fs::create_dir(&socket).unwrap();
    assert!(home.screen(&id).contains("here"));
}

/// A daemon that cannot open the ring now, for whatever reason, may not forget a program that runs.
#[test]
fn a_session_whose_ring_cannot_be_opened_yet_is_there_for_a_later_daemon() {
    let home = Home::new();
    let id = home.run("echo here; sleep 30");
    home.until(&id, "the word", |s| s.contains("here"));
    let (spec, mut other) = record(&home, &id);
    let whole = std::fs::read(&spec).unwrap();
    let kill = || {
        // SAFETY: kills the daemon this test started.
        unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(100));
    };
    other.ring_is_file = true;
    // It is there and can't be opened as a ring.
    other.ring = spec.clone().into();
    kill();
    std::fs::write(&spec, other.encode()).unwrap();
    assert!(!home.cmd(&["get", &id]).status.success());
    kill();
    std::fs::write(&spec, whole).unwrap();
    assert!(home.screen(&id).contains("here"));
}

#[test]
fn a_size_beyond_any_screen_is_cut_down_to_one_that_can_be() {
    let home = Home::new();
    let id = home.run("sleep 30");
    home.ok(&["resize", &id, "3000", "2000"]);
    let seen = request(&home, "read", serde_json::json!({"session": id}));
    assert_eq!(
        (&seen["result"]["cols"], &seen["result"]["rows"]),
        (&Value::from(1000), &Value::from(1000))
    );
}

#[test]
fn a_hook_can_state_the_status_from_inside_the_session() {
    let home = Home::new();
    let tarae = tarae();
    let tarae = tarae.display();
    let gate = home.0.join("go");
    let id = home.run(&format!(
        "printf '\\033[?2004h'; {tarae} report working >/dev/null; echo started; \
         while [ ! -e {gate} ]; do sleep 0.02; done; \
         {tarae} report blocked --kind permission >/dev/null; echo asking; sleep 30",
        gate = gate.display()
    ));
    home.until(&id, "the first report", |s| s.contains("started"));
    let status = &home.json(&["get", &id])["status"];
    assert_eq!(
        (&status["state"], &status["source"]),
        (&"working".into(), &"reported".into()),
        "{status}"
    );
    let waited = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| home.json(&["wait", &id, "--timeout", "8000"]));
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !waiting.is_finished(),
            "the wait returned while the program said it was working"
        );
        std::fs::write(&gate, "").unwrap();
        waiting.join().unwrap()
    });
    assert_eq!(waited["state"], "blocked", "{waited}");
    assert_eq!(waited["blocked_kind"], "permission", "{waited}");
}

#[test]
fn an_ended_session_keeps_its_last_screen_until_it_is_removed() {
    let home = Home::new();
    let id = home.run("echo last words; exit 3");
    home.until(&id, "the exit", |_| {
        home.json(&["get", &id])["exit"]["code"] == 3
    });
    assert_eq!(home.screen(&id).trim(), "last words");
    assert_eq!(home.json(&["get", &id])["status"]["state"], "exited");
    let out = home.cmd(&["send", "--ready-timeout", "200", &id, "anyone?"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    home.ok(&["rm", &id]);
    assert_eq!(home.cmd(&["get", &id]).status.code(), Some(1));
}

#[test]
fn kill_ends_a_program_that_ignores_being_hung_up_on() {
    let home = Home::new();
    let id = home.run("trap '' HUP; echo armed; while :; do sleep 1; done");
    home.until(&id, "the trap", |s| s.contains("armed"));
    let ended = home.json(&["kill", &id]);
    assert_eq!(ended["status"]["state"], "exited", "{ended}");
    assert_eq!(ended["exit"]["signal"], libc::SIGKILL, "{ended}");
}

#[test]
fn a_program_that_is_not_there_is_refused_with_the_reason() {
    let home = Home::new();
    let out = home.cmd(&["run", "--", "no-such-agent-binary"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("no such program on PATH"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(home.ok(&["ls"]), "", "a session was left behind");
}

/// A person's terminal: `tarae attach` on a pty of its own, whose output the test reads.
struct Person {
    child: std::process::Child,
    master: std::fs::File,
    seen: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

impl Person {
    fn attach(home: &Home, args: &[&str], cols: u16, rows: u16) -> Person {
        use std::io::Read;
        use std::os::fd::{FromRawFd, OwnedFd};
        let (mut master, mut slave) = (0, 0);
        let mut size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty fills the two descriptors; the name and termios arguments may be null.
        let (master, slave) = unsafe {
            let null = std::ptr::null_mut();
            assert_eq!(
                libc::openpty(&mut master, &mut slave, null, null.cast(), &raw mut size),
                0
            );
            (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
        };
        let child = Command::new(tarae())
            .arg("attach")
            .args(args)
            .env("TARAE_HOME", &home.0)
            .env_remove("TARAE_SESSION")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave)
            .spawn()
            .unwrap();
        let master = std::fs::File::from(master);
        let seen: std::sync::Arc<std::sync::Mutex<Vec<u8>>> = std::sync::Arc::default();
        let (mut from, into) = (master.try_clone().unwrap(), std::sync::Arc::clone(&seen));
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                into.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Person {
            child,
            master,
            seen,
        }
    }

    fn types(&mut self, bytes: &[u8]) {
        use std::io::Write;
        self.master.write_all(bytes).unwrap();
    }

    fn sees(&self, what: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let seen = text(&self.seen.lock().unwrap());
            if seen.contains(what) {
                return seen;
            }
            assert!(Instant::now() < deadline, "never saw {what:?} in {seen:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn leaves(&mut self) -> Option<i32> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(Instant::now() < deadline, "attach never returned");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Person {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_person_can_look_in_type_leave_and_come_back() {
    let home = Home::new();
    let id = home
        .run("stty -echo; echo was here before; while read l; do echo \"got $l\"; stty size; done");
    home.until(&id, "the first line", |s| s.contains("was here before"));

    let mut person = Person::attach(&home, &[&id], 77, 21);
    person.sees("was here before");
    person.types(b"hello\r");
    person.sees("got hello");
    person.sees("21 77");
    assert_eq!(home.json(&["get", &id])["attached"], 1);
    person.types(b"\x1d");
    assert_eq!(person.leaves(), Some(0));
    person.sees("detached");

    let mut again = Person::attach(&home, &[&id], 77, 21);
    again.sees("got hello");
    // The key as a terminal in the kitty keyboard mode spells it.
    again.types(b"\x1b[93;5u");
    assert_eq!(again.leaves(), Some(0));
    assert_eq!(home.json(&["get", &id])["exit"], Value::Null);
}

/// What came after the key would be typed into whatever runs next, such as a shell.
#[test]
fn a_long_paste_with_the_detach_key_in_it_reaches_the_program_whole() {
    let home = Home::new();
    let id = home.run("stty raw -echo; echo up; head -c 5013 | wc -c; echo all; cat");
    let mut person = Person::attach(&home, &[&id], 80, 24);
    person.sees("up");
    // More than a terminal gives in one read.
    let pasted = [&[b'a'; 4000][..], b"\x1d", &[b'b'; 1000]].concat();
    person.types(&[b"\x1b[200~", &pasted[..], b"\x1b[201~"].concat());
    person.sees("5013");
    person.sees("all");
    person.types(b"\x1d");
    assert_eq!(person.leaves(), Some(0));
}

#[test]
fn an_attached_person_gets_the_programs_exit_code() {
    let home = Home::new();
    let id = home.run("stty -echo; echo up; read l; exit 7");
    let mut person = Person::attach(&home, &[&id], 80, 24);
    person.sees("up");
    person.types(b"\r");
    assert_eq!(person.leaves(), Some(7));
}

#[test]
fn a_watcher_neither_types_nor_resizes() {
    let home = Home::new();
    let id = home.run("stty -echo; echo up; while read l; do echo \"got $l\"; done");
    let mut watcher = Person::attach(&home, &[&id, "--read-only"], 40, 10);
    watcher.sees("up");
    watcher.types(b"mine\r");
    home.ok(&["send", "--raw", &id, "theirs"]);
    let seen = watcher.sees("got theirs");
    assert!(!seen.contains("got mine"), "{seen}");
    assert!(!home.screen(&id).contains("got mine"));
}

#[test]
fn a_question_the_program_asks_does_not_reach_the_persons_terminal() {
    let home = Home::new();
    let id = home
        .run("stty raw -echo; echo up; read l; printf '\\033[c\\033[6nasked\\r\\n'; exec cat -v");
    let mut person = Person::attach(&home, &[&id], 80, 24);
    person.sees("up");
    person.types(b"\n");
    let seen = person.sees("asked");
    assert!(
        !seen.contains("\x1b[c") && !seen.contains("\x1b[6n"),
        "{seen:?}"
    );
}

/// A client that speaks the socket's protocol itself, as a window does.
struct Window {
    stream: std::io::BufReader<std::os::unix::net::UnixStream>,
    seen: Vec<u8>,
}

impl Window {
    fn attach(home: &Home, id: &str, how: Value) -> Window {
        use std::io::{BufRead, Write};
        let stream = std::os::unix::net::UnixStream::connect(home.0.join("daemon.sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut stream = std::io::BufReader::new(stream);
        let mut params = how;
        params["session"] = id.into();
        let request = serde_json::json!({"id": 1, "method": "attach", "params": params});
        writeln!(stream.get_mut(), "{request}").unwrap();
        let mut answer = String::new();
        stream.read_line(&mut answer).unwrap();
        assert!(answer.contains("result"), "{answer}");
        // Only a console of Windows wants its scrollback left alone.
        assert!(answer.contains(r#""scrollback_stays":false"#), "{answer}");
        assert!(answer.contains(r#""says_sizes":true"#), "{answer}");
        Window {
            stream,
            seen: Vec::new(),
        }
    }

    fn frame(&mut self, kind: u8, numbers: &[u16]) {
        use std::io::Write;
        let mut frame = vec![kind];
        frame.extend_from_slice(&(numbers.len() as u32 * 2).to_le_bytes());
        frame.extend(numbers.iter().flat_map(|it| it.to_le_bytes()));
        self.stream.get_mut().write_all(&frame).unwrap();
    }

    /// The next word about the size, with nothing drawn for another one after it: columns, rows, and whose it is.
    fn size(&mut self) -> [u16; 3] {
        use std::io::Read;
        loop {
            let mut header = [0u8; 5];
            self.stream.read_exact(&mut header).unwrap();
            let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
            let mut payload = vec![0; length as usize];
            self.stream.read_exact(&mut payload).unwrap();
            if header[0] == 5 {
                let number = |at: usize| u16::from_le_bytes([payload[at], payload[at + 1]]);
                return [number(0), number(2), payload[4].into()];
            }
        }
    }

    fn types(&mut self, bytes: &[u8]) {
        use std::io::Write;
        let mut frame = vec![1];
        frame.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        frame.extend_from_slice(bytes);
        self.stream.get_mut().write_all(&frame).unwrap();
    }

    fn sees(&mut self, what: &str) -> String {
        use std::io::Read;
        while !text(&self.seen).contains(what) {
            let mut header = [0u8; 5];
            let got = self.stream.read_exact(&mut header);
            assert!(got.is_ok(), "never saw {what:?} in {:?}", text(&self.seen));
            let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
            let mut payload = vec![0; length as usize];
            self.stream.read_exact(&mut payload).unwrap();
            self.seen.extend_from_slice(&payload);
        }
        text(&self.seen)
    }
}

#[test]
fn a_program_is_told_that_pictures_work_only_while_whoever_is_attached_draws_them() {
    let home = Home::new();
    // At each line it gets, asks for a picture, for the attributes and for a cell's size, and shows the answers.
    let id = home.run(
        "stty raw -echo; printf 'up\\r\\n'; while :; do head -c 1 > /dev/null; \
         printf '\\033_Ga=q,i=31,s=1,v=1,f=24;AAAA\\033\\\\\\033[c\\033[16t'; \
         stty min 0 time 2; cat -v; stty min 1 time 0; printf ' end\\r\\n'; done",
    );
    home.until(&id, "the start", |s| s.contains("up"));
    let ends = |count: usize| {
        home.ok(&["type", &id, "x"]);
        let screen = home.until(&id, "the answers", |s| s.matches(" end").count() == count);
        let line = screen
            .lines()
            .filter(|line| line.contains(" end"))
            .nth(count - 1);
        line.unwrap().to_owned()
    };
    assert_eq!(ends(1), "^[[?62;22c end", "nobody is there");
    let draws = serde_json::json!({"cols": 90, "rows": 28, "images": true, "cell_width": 8, "cell_height": 17});
    let window = Window::attach(&home, &id, draws);
    let all = "^[_Gi=31;OK^[\\^[[?62;4;22c^[[6;17;8t end";
    assert_eq!(ends(2), all);
    // The next daemon says the same, also with nobody there.
    drop(window);
    std::thread::sleep(Duration::from_millis(700));
    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(ends(3), all);
    // One in a terminal that may have none.
    let person = Person::attach(&home, &[&id], 90, 28);
    person.sees("end");
    assert_eq!(ends(4), "^[[?62;22c end");
}

#[test]
fn what_the_starter_says_holds_for_the_programs_first_question() {
    use std::io::{BufRead, Write};
    let home = Home::new();
    home.ok(&["ls"]);
    let script = "printf '\\033_Ga=q,i=31,s=1,v=1,f=24;AAAA\\033\\\\\\033[>q\\033[c\\033[16t'; stty raw -echo; exec cat -v";
    let stream = std::os::unix::net::UnixStream::connect(home.0.join("daemon.sock")).unwrap();
    let mut stream = std::io::BufReader::new(stream);
    for id in 1..=10 {
        let request = serde_json::json!({"id": id, "method": "run", "params": {
            "argv": ["/bin/sh", "-c", script], "cwd": "/tmp", "env": ["PATH=/usr/bin:/bin"],
            "images": true, "cell_width": 9, "cell_height": 19}});
        writeln!(stream.get_mut(), "{request}").unwrap();
        let mut answer = String::new();
        stream.read_line(&mut answer).unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let session = answer["result"]["id"].as_str().unwrap().to_owned();
        let screen = home.until(&session, "the answers", |s| s.contains("9t"));
        assert!(
            screen.contains("Gi=31;OK")
                && screen.contains("P>|yeoul ")
                && screen.contains("[?62;4;22c")
                && screen.contains("[6;19;9t"),
            "{screen}"
        );
    }
}

#[test]
fn a_program_hears_which_application_it_is_in() {
    use std::io::{BufRead, Write};
    let home = Home::new();
    home.ok(&["ls"]);
    let run = |more: Value| {
        let stream = std::os::unix::net::UnixStream::connect(home.0.join("daemon.sock")).unwrap();
        let mut stream = std::io::BufReader::new(stream);
        let script = "echo \"<$TERM_PROGRAM|${TERM_PROGRAM_VERSION-none}>\"; exec cat";
        let mut params = serde_json::json!({"argv": ["/bin/sh", "-c", script], "cwd": "/tmp",
            "env": ["PATH=/usr/bin:/bin", "TERM_PROGRAM=around", "TERM_PROGRAM_VERSION=9"]});
        let more = more.as_object().unwrap().clone();
        params.as_object_mut().unwrap().extend(more);
        let request = serde_json::json!({"id": 1, "method": "run", "params": params});
        writeln!(stream.get_mut(), "{request}").unwrap();
        let mut answer = String::new();
        stream.read_line(&mut answer).unwrap();
        serde_json::from_str::<Value>(&answer).unwrap()
    };
    let hears = |more: Value, what: &str| {
        let answer = run(more);
        let id = answer["result"]["id"].as_str().unwrap().to_owned();
        let screen = home.until(&id, "the name", |s| s.contains('>'));
        assert!(screen.contains(what), "{screen}");
    };
    hears(serde_json::json!({}), "<tarae|none>");
    hears(
        serde_json::json!({"app": "Example", "app_version": "1.2"}),
        "<Example|1.2>",
    );
    hears(serde_json::json!({"app": "Example"}), "<Example|none>");
    for wrong in ["", "a\nb", "a\0b"] {
        let answer = run(serde_json::json!({ "app": wrong }));
        assert!(answer.to_string().contains("bad_request"), "{answer}");
    }
}

#[test]
fn the_terminal_has_a_size_in_pixels_and_changes_once() {
    let home = Home::new();
    let python = "import fcntl,termios,struct,signal,time\n\
        def show(*_): print(struct.unpack('4H', fcntl.ioctl(0, termios.TIOCGWINSZ, bytes(8))), flush=True)\n\
        signal.signal(signal.SIGWINCH, show); show()\n\
        while True: time.sleep(9)";
    let id = home.run(&format!(
        "exec python3 -c \"$(printf '{}')\"",
        python.replace('\'', "'\\''").replace('\n', "\\n")
    ));
    home.until(&id, "the first size", |s| s.contains("(30, 100, 0, 0)"));
    let mut window = Window::attach(&home, &id, serde_json::json!({"images": true}));
    window.frame(3, &[80, 25, 9, 18]);
    window.frame(2, &[80, 25]);
    let screen = home.until(&id, "the size", |s| s.contains("(25, 80, 720, 450)"));
    assert_eq!(screen.matches('(').count(), 2, "{screen}");
    // An older client has only the one.
    window.frame(2, &[70, 20]);
    home.until(&id, "the third", |s| s.contains("(20, 70, "));
}

/// A program that shows no byte it gets but keeps each one in a file. `S` has it want to hear of the colours, `U` not any
/// more, and `A` has it ask for them. No answer has a capital letter.
struct Colours<'a> {
    home: &'a Home,
    id: String,
    file: PathBuf,
    want: String,
}

const DARK: &str = "\x1b[?997;1n";
const LIGHT: &str = "\x1b[?997;2n";
const PAPER: [&str; 3] = ["#1d1e1f", "#fbfaf8", "#203040"];
const INK: [&str; 3] = ["#e8e9ea", "#101214", "#e8e9ea"];

impl Colours<'_> {
    fn new(home: &Home) -> Colours<'_> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        home.ok(&["ls"]);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let file = home.0.join(format!("got{count}"));
        let python = "import os,sys,tty\n\
            tty.setraw(0); out = open(sys.argv[1], 'wb', 0)\n\
            say = {b'S': b'\\x1b[?2031h', b'U': b'\\x1b[?2031l',\n\
                b'A': b'\\x1b]10;?\\x07\\x1b]11;?\\x07\\x1b]12;?\\x07\\x1b[?996n\\x1b[?2031$p'}\n\
            os.write(1, b'up')\n\
            while True:\n    c = os.read(0, 1); out.write(c); os.write(1, say.get(c, b''))\n";
        let id = home.ok(&["run", "--", "python3", "-c", python, file.to_str().unwrap()]);
        let id = id.trim().to_owned();
        home.until(&id, "the start", |s| s.contains("up"));
        Colours {
            home,
            id,
            file,
            want: String::new(),
        }
    }

    /// Types a letter, after which `more` is to come and nothing else.
    fn types(&mut self, letter: &str, more: &str) {
        self.home.ok(&["type", &self.id, letter]);
        self.gets(&format!("{letter}{more}"));
        // What the program wrote has to be taken in before the next step.
        std::thread::sleep(Duration::from_millis(50));
    }

    fn asks(&mut self, colors: [&str; 3], dark: Option<bool>, wants: bool) {
        let mut more = String::new();
        for (number, color) in (10..).zip(colors) {
            let [r, g, b] = [1, 3, 5].map(|at| color[at..at + 2].repeat(2));
            more += &format!("\x1b]{number};rgb:{r}/{g}/{b}\x07");
        }
        more += dark.map_or("", |dark| if dark { DARK } else { LIGHT });
        more += if wants {
            "\x1b[?2031;1$y"
        } else {
            "\x1b[?2031;2$y"
        };
        self.types("A", &more);
    }

    /// `more` has come since the last time, once and to the byte.
    fn gets(&mut self, more: &str) {
        self.want += more;
        let deadline = Instant::now() + Duration::from_secs(10);
        let got = || text(&std::fs::read(&self.file).unwrap_or_default());
        while got().len() < self.want.len() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if more.is_empty() || more.ends_with('n') {
            // Time for what must not come.
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(got(), self.want);
    }
}

/// One request to the daemon that runs.
fn request(home: &Home, method: &str, params: Value) -> Value {
    use std::io::{BufRead, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(home.0.join("daemon.sock")).unwrap();
    let request = serde_json::json!({"id": 1, "method": method, "params": params});
    writeln!(stream, "{request}").unwrap();
    let mut answer = String::new();
    std::io::BufReader::new(stream)
        .read_line(&mut answer)
        .unwrap();
    serde_json::from_str(&answer).unwrap()
}

fn say_colors(home: &Home, [foreground, background, cursor]: [&str; 3], dark: bool) {
    let params = serde_json::json!({
        "foreground": foreground, "background": background, "cursor": cursor, "dark": dark});
    let answer = request(home, "colors", params);
    assert!(answer["result"]["sessions"].is_u64(), "{answer}");
}

#[test]
fn a_program_is_told_the_colours_of_whoever_said_them_last_and_a_change_once() {
    let home = Home::new();
    let mut one = Colours::new(&home);
    let mut other = Colours::new(&home);
    let before = ["#d8d8d8", "#181818", "#d8d8d8"];
    one.asks(before, None, false);
    one.types("S", "");
    one.asks(before, None, true);
    // What it was told so far was dark.
    say_colors(&home, INK, true);
    one.gets("");
    one.asks(INK, Some(true), true);
    say_colors(&home, PAPER, false);
    one.gets(LIGHT);
    one.asks(PAPER, Some(false), true);
    // Said again, and with another colour that is light too.
    say_colors(&home, PAPER, false);
    let mist = ["#1e1f21", "#eef5fa", "#1e1f21"];
    say_colors(&home, mist, false);
    one.gets("");
    one.asks(mist, Some(false), true);
    // One that wants to know only from now on, and one that doesn't any more.
    other.gets("");
    other.types("S", "");
    one.types("U", "");
    say_colors(&home, INK, true);
    other.gets(DARK);
    one.gets("");
    one.types("S", "");
    say_colors(&home, PAPER, false);
    one.gets(LIGHT);
    other.gets(LIGHT);
    // A new one is answered so from its first question.
    Colours::new(&home).asks(PAPER, Some(false), false);
    // Half of it is refused, and changes nothing.
    let answer = request(&home, "colors", serde_json::json!({"dark": true}));
    assert_eq!(answer["error"]["code"], "bad_request");
    one.asks(PAPER, Some(false), true);
}

#[test]
fn the_next_daemon_knows_the_colours_and_who_wants_to_hear_of_them() {
    let home = Home::new();
    let mut program = Colours::new(&home);
    program.types("S", "");
    say_colors(&home, PAPER, false);
    program.gets(LIGHT);
    let next = || {
        // SAFETY: kills the daemon this test started.
        unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(100));
        home.daemon_pid();
    };
    next();
    program.gets("");
    program.asks(PAPER, Some(false), true);
    say_colors(&home, PAPER, false);
    program.gets("");
    next();
    say_colors(&home, INK, true);
    program.gets(DARK);
    Colours::new(&home).asks(INK, Some(true), false);
    // More than the ring holds, so that only a checkpoint has the mode.
    let id = home.run(
        "stty raw -echo; printf '\\033[?2031h'; head -c 5000000 /dev/zero | tr '\\0' x; printf ' up '; exec cat -v",
    );
    home.until(&id, "the end", |s| s.contains("up"));
    std::thread::sleep(Duration::from_millis(200));
    next();
    say_colors(&home, PAPER, false);
    home.until(&id, "the report", |s| s.contains("^[[?997;2n"));
}

#[test]
fn a_client_that_reports_the_colours_itself_doesnt_make_it_two_reports() {
    use std::io::Write;
    let home = Home::new();
    let mut program = Colours::new(&home);
    program.types("S", "");
    let mut first = Window::attach(&home, &program.id, serde_json::json!({}));
    let mut second = Window::attach(&home, &program.id, serde_json::json!({}));
    let report = |window: &mut Window, what: &str| {
        let mut frame = Vec::new();
        tarae::wire::frame(tarae::wire::from_client::INPUT, what.as_bytes(), &mut frame);
        window.stream.get_mut().write_all(&frame).unwrap();
    };
    // Nobody has said the colours: it goes on as it comes, from whichever comes first.
    report(&mut first, LIGHT);
    program.gets(LIGHT);
    report(&mut second, LIGHT);
    say_colors(&home, PAPER, false);
    program.gets("");
    say_colors(&home, INK, true);
    program.gets(DARK);
    report(&mut first, DARK);
    report(&mut second, DARK);
    program.gets("");
    // The other way round.
    report(&mut second, LIGHT);
    program.gets(LIGHT);
    say_colors(&home, PAPER, false);
    program.gets("");
}

#[test]
fn a_picture_is_there_for_the_next_window() {
    let home = Home::new();
    let id = home.run("printf 'one\\033_Ga=T,i=5,f=24,s=1,v=1;/wAA\\033\\\\two\\r\\n'; exec cat");
    home.until(&id, "the text", |s| s.contains("two"));
    let mut window = Window::attach(&home, &id, serde_json::json!({"images": true}));
    let seen = window.sees("two");
    assert!(seen.contains("m=0;/wAA\x1b\\"), "{seen:?}");
    let mut without = Window::attach(&home, &id, serde_json::json!({}));
    assert!(!without.sees("two").contains("/wAA"));
    // One on a slow line, which has no room for it.
    let small = serde_json::json!({"images": true, "image_bytes": 2, "guest": true, "cell_width": 7, "cell_height": 9});
    assert!(
        !Window::attach(&home, &id, small)
            .sees("two")
            .contains("/wAA")
    );
    let cell = |home: &Home| {
        request(home, "get", serde_json::json!({"session": id}))["result"]["cell"].clone()
    };
    assert_eq!(cell(&home), serde_json::Value::Null);
    let sized = serde_json::json!({"images": true, "cell_width": 8, "cell_height": 17});
    let mut sized = Window::attach(&home, &id, sized);
    sized.sees("two");
    assert_eq!(cell(&home), serde_json::json!([8, 17]));
    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(100));
    home.screen(&id);
    let mut next = Window::attach(&home, &id, serde_json::json!({"images": true}));
    assert!(next.sees("two").contains("m=0;/wAA\x1b\\"));
}

#[test]
fn a_link_is_there_for_the_next_window_also_after_the_daemon() {
    let home = Home::new();
    // More than the ring holds comes after the link, so that only a checkpoint has it.
    let id = home.run(
        "printf '\\033]8;id=a;https://example.com/a\\033\\\\one\\033]8;;\\033\\\\\\r\\n'; \
         head -c 5000000 /dev/zero | tr '\\0' '\\r'; echo two; exec cat",
    );
    home.until(&id, "the text", |s| s.contains("two"));
    let link = "\x1b]8;id=a;https://example.com/a\x1b\\one";
    let mut window = Window::attach(&home, &id, serde_json::json!({}));
    let seen = window.sees("two");
    assert!(seen.contains(link), "{seen:?}");
    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(100));
    home.screen(&id);
    let mut next = Window::attach(&home, &id, serde_json::json!({}));
    let seen = next.sees("two");
    assert!(seen.contains(link), "{seen:?}");
}

#[test]
fn an_attached_person_stays_attached_when_the_daemon_is_killed() {
    let home = Home::new();
    let id = home.run("stty -echo; echo up; while read l; do echo \"got $l\"; done");
    let mut person = Person::attach(&home, &[&id], 80, 24);
    person.sees("up");
    // SAFETY: the pid is this test's own daemon.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    let deadline = Instant::now() + Duration::from_secs(10);
    // Keys pressed in the gap are lost with the daemon, so press until one lands.
    while !text(&person.seen.lock().unwrap()).contains("got again") {
        assert!(Instant::now() < deadline);
        person.types(b"again\r");
        std::thread::sleep(Duration::from_millis(100));
    }
    person.types(b"\x1d");
    assert_eq!(person.leaves(), Some(0));
}

#[test]
fn a_prompt_does_not_land_in_what_a_person_is_writing() {
    let home = Home::new();
    let id = home.run(SHOWS_INPUT);
    let mut person = Person::attach(&home, &[&id], 80, 24);
    person.types(b"half a sent");
    home.until(&id, "the draft", |s| s.contains("half a sent"));

    for verb in ["send", "paste"] {
        let refused = home.cmd(&[verb, &id, "a prompt"]);
        assert_eq!(refused.status.code(), Some(1));
        let answer: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(answer["error"]["code"], "draft_present");
    }
    assert!(!home.screen(&id).contains("a prompt"));
    home.ok(&["paste", "--force", &id, "forced"]);

    person.types(b"\r");
    home.until(&id, "the Enter", |s| s.contains("^M"));
    home.ok(&["paste", &id, "after"]);
    home.until(&id, "the paste", |s| s.contains("after"));
}

#[test]
fn an_enter_that_only_broke_the_line_is_not_called_a_submit() {
    let home = Home::new();
    // Echoes everything, Enter included, and never acts on it: an input box that took the Enter as text.
    let id = home.run(SHOWS_INPUT);
    let sent = home.cmd(&["send", "--watch", "300", &id, "please fix the build"]);
    let answer: Value = serde_json::from_slice(&sent.stdout).unwrap();
    assert_eq!(answer["submitted"], "unconfirmed", "{answer}");
    assert_eq!(sent.status.code(), Some(3));
}

#[test]
fn events_tell_a_turn_from_start_to_end_without_being_asked() {
    use std::io::{BufRead, BufReader};
    let home = Home::new();
    let id = home.run(WORKS_ON_ENTER);
    home.until(&id, "ready", |s| s.contains("ready"));
    let mut events = Command::new(tarae())
        .args(["events", &id])
        .env("TARAE_HOME", &home.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(events.stdout.take().unwrap()).lines();
    // A missing event must fail the test, not hang it.
    let pid = events.id() as i32;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        // SAFETY: at worst the process is gone and has been reaped with the test process about to end.
        unsafe { libc::kill(pid, libc::SIGKILL) }
    });
    let mut next = |state: &str, settled: bool| loop {
        let line: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(line["session"], id.as_str());
        if line["state"] == state && line["settled"] == settled {
            break;
        }
    };
    next("quiet", true);
    home.ok(&["send", &id, "go"]);
    next("working", false);
    next("quiet", true);
    home.ok(&["kill", &id]);
    next("exited", true);
    let _ = events.kill();
    let _ = events.wait();
}

#[test]
fn events_and_waits_wake_for_what_happens_in_any_session() {
    use std::io::{BufRead, BufReader};
    let home = Home::new();
    let states = "stty -echo; while read s; do printf '\\033]7501;state=%s\\007' $s; done";
    let first = home.run(states);
    let mut events = Command::new(tarae())
        .arg("events")
        .env("TARAE_HOME", &home.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (say, heard) = std::sync::mpsc::channel();
    let lines = BufReader::new(events.stdout.take().unwrap()).lines();
    std::thread::spawn(move || {
        for line in lines.map_while(Result::ok) {
            let _ = say.send(serde_json::from_str::<Value>(&line).unwrap());
        }
    });
    let next = |what: &str, fits: &dyn Fn(&Value) -> bool| {
        while !fits(&heard.recv_timeout(Duration::from_secs(5)).expect(what)) {}
    };
    let is = |id: &str, state: &str| {
        let (id, state) = (id.to_owned(), state.to_owned());
        move |it: &Value| it["session"] == id.as_str() && it["state"] == state.as_str()
    };
    next("the first", &is(&first, "quiet"));
    let second = home.run(states);
    next("another session", &is(&second, "quiet"));
    // Long enough for everything to rest.
    std::thread::sleep(Duration::from_millis(1_500));
    for (id, state) in [(&first, "working"), (&second, "working"), (&first, "idle")] {
        home.ok(&["type", id, &format!("{state}\n")]);
        next(state, &is(id, state));
    }
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| home.json(&["wait", &second, "--timeout", "8000"]));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished());
        home.ok(&["type", &second, "done\n"]);
        let waited = waiting.join().unwrap();
        assert_eq!(
            (&waited["state"], &waited["reached"]),
            (&"done".into(), &true.into())
        );
        assert!(waited["waited_ms"].as_u64().unwrap() < 5_000, "{waited}");
    });
    home.ok(&["label", &first, "named"]);
    next("a label", &|it| it["label"] == "named");
    home.ok(&["rm", &first, "--force"]);
    next("its end", &|it| {
        it["event"] == "removed" && it["session"] == first.as_str()
    });
    let _ = events.kill();
    let _ = events.wait();
}

#[test]
fn asking_about_the_daemon_does_not_start_one() {
    let home = Home::new();
    let info = home.cmd(&["daemon", "info"]);
    assert_eq!(info.status.code(), Some(1));
    assert!(!home.0.join("daemon.sock").exists());
}

#[test]
fn a_prompt_is_not_sent_at_a_question_where_enter_would_answer_it() {
    let home = Home::new();
    let id = home.run(
        "stty raw -echo; printf '\\033[?2004h\\033]7501;state=blocked:kind=permission\\033\\\\Update now?'; exec cat -v",
    );
    home.until(&id, "the question", |s| s.contains("Update now?"));
    assert_eq!(home.json(&["get", &id])["status"]["ready"], false);
    for verb in ["send", "paste"] {
        let refused = home.cmd(&[verb, &id, "fix it"]);
        let answer: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(answer["error"]["code"], "blocked", "{answer}");
    }
    assert_eq!(home.screen(&id).trim(), "Update now?");
    home.cmd(&["send", "--force", "--watch", "20", &id, "fix it"]);
    home.until(&id, "the forced prompt", |s| s.contains("fix it"));
}

#[test]
fn what_is_known_of_the_status_outlives_the_daemon() {
    let home = Home::new();
    // Enough output after the statement that the ring no longer holds it: only a checkpoint can.
    let asks = home.run(
        "printf '\\033[?2004h\\033]7501;state=blocked:kind=permission\\033\\\\'; \
         yes 'a line that takes up some room in the ring' | head -n 300000; echo finished; sleep 60",
    );
    let told = home.run("echo up; sleep 60");
    home.ok(&["report", "blocked", "--kind", "auth", "--session", &told]);
    home.until(&asks, "the output", |s| s.contains("finished"));
    // SAFETY: the pid is this test's own daemon.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    for (id, source, kind) in [
        (&asks, "osc7501", "permission"),
        (&told, "reported", "auth"),
    ] {
        let status = &home.json(&["get", id])["status"];
        assert_eq!(status["state"], "blocked", "{status}");
        assert_eq!(status["source"], source);
        assert_eq!(status["blocked_kind"], kind);
    }
}

#[test]
fn a_prompt_that_leaves_the_sent_line_above_it_took_the_submit() {
    let home = Home::new();
    let id = home.run("printf '\\033[?2004h>>> '; while read l; do printf '>>> '; done");
    home.until(&id, "the prompt", |s| s.contains(">>>"));
    let answer = home.json(&["send", &id, "x = 1"]);
    assert_eq!(answer["submitted"], "observed", "{answer}");
}

#[test]
fn a_box_erased_and_drawn_again_with_the_prompt_in_it_is_not_a_submit() {
    let home = Home::new();
    // On Enter it clears its line, and only a moment later draws the text back: a line break in two writes.
    let id = home.run(
        "stty raw -echo; printf '\\033[?2004h'; exec perl -e '$|=1; $t=\"\"; \
         while (sysread STDIN, $c, 4096) { \
         if ($c eq \"\\r\") { print \"\\r\\033[K\"; select undef,undef,undef,0.008; print \"$t\\r\\n\"; } \
         else { $c =~ s/\\033\\[20[01]~//g; $t .= $c; print $c } }'",
    );
    home.until(&id, "start-up", |_| {
        home.json(&["get", &id])["status"]["bracketed_paste"] == true
    });
    let sent = home.cmd(&["send", "--watch", "1000", &id, "please fix the build"]);
    assert_eq!(sent.status.code(), Some(3), "{}", text(&sent.stdout));
}

#[test]
fn a_wait_goes_on_through_the_death_of_the_daemon() {
    let home = Home::new();
    let id = home.run(
        "printf '\\033]7501;state=working\\033\\\\up'; sleep 1.5; printf '\\033]7501;state=done\\033\\\\'; sleep 60",
    );
    home.until(&id, "start-up", |s| s.contains("up"));
    let waited = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| home.cmd(&["wait", "--timeout", "10000", &id]));
        std::thread::sleep(Duration::from_millis(300));
        // SAFETY: the pid is this test's own daemon.
        unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
        waiting.join().unwrap()
    });
    assert!(waited.status.success(), "{}", text(&waited.stderr));
    assert!(
        text(&waited.stdout).contains("\"done\""),
        "{}",
        text(&waited.stdout)
    );
}

#[test]
fn a_command_that_must_not_run_twice_still_finds_the_next_daemon() {
    let home = Home::new();
    let id = home.run("printf '\\033[?2004hready'; cat");
    home.until(&id, "ready", |s| s.contains("ready"));
    for n in 0..10 {
        // SAFETY: the pid is this test's own daemon.
        unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
        home.ok(&["type", &id, &format!("mark{n} ")]);
    }
    let screen = home.until(&id, "the last mark", |s| s.contains("mark9"));
    for n in 0..10 {
        assert!(screen.contains(&format!("mark{n}")), "{n}:\n{screen}");
    }
}

#[test]
fn a_paste_drawn_late_is_not_taken_for_the_answer_to_enter() {
    let home = Home::new();
    // It takes its time to draw what was pasted, and then keeps it: Enter is only another character to it.
    let id = home.run(
        "stty raw -echo; printf '\\033[?2004h> '; exec perl -e '$|=1; \
         while (sysread STDIN, $c, 4096) { \
         $c =~ s/\\033\\[20[01]~|\\r//g; select undef,undef,undef,0.4; print $c }'",
    );
    home.until(&id, "start-up", |s| s.contains('>'));
    let sent = home.cmd(&["send", "--watch", "1000", &id, "please fix the build"]);
    assert_eq!(sent.status.code(), Some(3), "{}", text(&sent.stdout));
}

/// What a caller left open must not be held by a daemon or a keeper that lives on after it: whoever reads the
/// other end would wait for ever.
#[test]
fn nothing_that_the_caller_had_open_is_kept() {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let home = Home::new();
    let mut fds = [-1; 2];
    // SAFETY: the array has room for both descriptors, which are then owned here.
    let (mut reading, writing) = unsafe {
        assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        libc::fcntl(fds[0], libc::F_SETFL, libc::O_NONBLOCK);
        (
            std::fs::File::from_raw_fd(fds[0]),
            OwnedFd::from_raw_fd(fds[1]),
        )
    };
    let theirs = writing.as_raw_fd();
    let mut command = Command::new(tarae());
    command
        .args(["run", "--", "/bin/sh", "-c", "sleep 30"])
        .env("TARAE_HOME", &home.0)
        .stdin(Stdio::null());
    // SAFETY: dup2 is async-signal-safe. The copy at 40 is inherited.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(theirs, 40) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    assert!(command.output().unwrap().status.success());
    drop(writing);
    // For a moment the programs that other tests start have it too, between fork and exec. The session has 30 seconds.
    let deadline = Instant::now() + Duration::from_secs(3);
    while reading.read(&mut [0u8; 8]).ok() != Some(0) {
        assert!(
            Instant::now() < deadline,
            "somebody still has the pipe open"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_read_says_when_older_lines_are_no_longer_kept() {
    let home = Home::new();
    let id = home.run("seq 1 100; echo few; read go; seq 1 20000; echo many; sleep 30");
    let read = |json: bool| {
        let mut args = vec!["read", &id, "--history", "15000"];
        args.extend(json.then_some("--json"));
        home.cmd(&args)
    };
    let note = "there may have been older ones";

    home.until(&id, "the first lines", |s| s.contains("few"));
    let few: Value = serde_json::from_str(&text(&read(true).stdout)).unwrap();
    assert_eq!(few["history_complete"], true);
    assert!(!text(&read(false).stderr).contains(note));

    home.ok(&["keys", &id, "enter"]);
    home.until(&id, "the last line", |s| s.contains("many"));
    let many = read(false);
    assert!(text(&many.stdout).lines().count() > 10_000);
    assert!(text(&many.stderr).contains("10000 lines above the screen"));
    // Whoever asks for less than is kept has all that they asked for.
    let less = home.cmd(&["read", &id, "--history", "50"]);
    assert!(!text(&less.stderr).contains(note));

    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(100));
    assert!(text(&read(false).stderr).contains(note));
}

#[test]
fn a_daemon_that_dies_right_after_a_checkpoint_still_leaves_most_lines() {
    let home = Home::new();
    // Each round is a little more than the megabyte after which a checkpoint is made.
    let id = home.run(
        "n=0; while [ $n -lt 4 ]; do n=$((n+1)); \
         awk -v r=$n 'BEGIN { for (i = 1; i <= 11000; i++) \
         printf \"round %d line %05d %080d\\n\", r, i, 0 }'; echo over $n; read go; done",
    );
    let after_a_death = || -> Value {
        // SAFETY: kills the daemon this test started.
        unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(50));
        home.json(&["read", &id, "--history", "10000", "--json"])
    };
    for round in 1..=3 {
        home.until(&id, "a round", |s| s.contains(&format!("over {round}")));
        if round < 3 {
            home.ok(&["keys", &id, "enter"]);
        }
    }
    let read = after_a_death();
    let lines = read["history"].as_u64().unwrap();
    assert!(lines >= 9_000, "{lines} lines came back");
    let text = read["text"].as_str().unwrap();
    let kept: Vec<u32> = text
        .lines()
        .filter_map(|l| l.strip_prefix("round 3 line ")?.get(..5)?.parse().ok())
        .collect();
    assert!(kept.windows(2).all(|two| two[0] + 1 == two[1]) && kept.last() == Some(&11_000));

    // The checkpoint before the newest is from before this size, which is not in the output.
    let size = format!("{{\"session\":\"{id}\",\"cols\":90,\"rows\":20}}");
    frames(&home, &size, |_, _| true);
    home.ok(&["keys", &id, "enter"]);
    home.until(&id, "a round", |s| s.contains("over 4"));
    let read = after_a_death();
    assert_eq!((&read["cols"], &read["rows"]), (&90.into(), &20.into()));
}

/// Joins as an app would, and gives the kinds and payloads of the frames up to the first one that `last` names.
fn frames(home: &Home, params: &str, last: impl Fn(u8, &[u8]) -> bool) -> Vec<(u8, Vec<u8>)> {
    use std::io::{BufRead, BufReader, Read, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(home.0.join("daemon.sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    writeln!(
        stream,
        "{{\"id\":1,\"method\":\"attach\",\"params\":{params}}}"
    )
    .unwrap();
    let mut stream = BufReader::new(stream);
    let mut answer = String::new();
    stream.read_line(&mut answer).unwrap();
    assert!(answer.contains("result"), "{answer}");
    let mut all = Vec::new();
    loop {
        let mut header = [0u8; 5];
        stream.read_exact(&mut header).unwrap();
        let length = u32::from_le_bytes(header[1..].try_into().unwrap());
        assert!(length <= 1 << 20, "a frame of {length} bytes");
        let mut payload = vec![0; length as usize];
        stream.read_exact(&mut payload).unwrap();
        // The size, which `Window` looks at.
        if header[0] == 5 {
            continue;
        }
        let done = last(header[0], &payload);
        all.push((header[0], payload));
        if done {
            return all;
        }
    }
}

#[test]
fn whoever_attaches_gets_the_lines_above_the_screen_only_by_asking() {
    const REPAINT: u8 = 2;
    const PICTURE: u8 = 4;
    let home = Home::new();
    // Colours that change with each word, so that the picture takes more than one frame.
    let id = home.run(
        "awk 'BEGIN { for (n = 1; n <= 9000; n++) { printf \"line %d\", n; \
         for (i = 0; i < 8; i++) printf \" \\033[38;5;%dmabcdefg\\033[0m\", (n + i) % 200 + 16; print \"\" } }'; \
         echo end; sleep 30",
    );
    home.until(&id, "the last line", |s| s.contains("end"));

    let plain = frames(
        &home,
        &format!("{{\"session\":\"{id}\",\"cols\":90,\"rows\":20}}"),
        |_, _| true,
    );
    assert_eq!(plain[0].0, REPAINT);
    let screen = text(&plain[0].1);
    assert!(screen.contains("line 9000") && !screen.contains("line 8000"));

    let params = format!("{{\"session\":\"{id}\",\"cols\":80,\"rows\":25,\"history\":9500}}");
    let whole = |first: &[(u8, Vec<u8>)]| {
        assert_eq!(first[0].0, PICTURE);
        assert_eq!(
            first[0].1[..4],
            [80, 0, 25, 0],
            "the size asked for comes first"
        );
        u32::from_le_bytes(first[0].1[4..].try_into().unwrap()) as usize
    };
    let head = frames(&home, &params, |kind, _| kind == PICTURE);
    let length = whole(&head);
    assert!(length > 1 << 20, "{length} bytes fit in one frame");
    let got = std::cell::Cell::new(0);
    let all = frames(&home, &params, |kind, payload| {
        got.set(got.get() + if kind == PICTURE { 0 } else { payload.len() });
        kind != PICTURE && got.get() >= length
    });
    assert_eq!((whole(&all), got.get()), (length, length));
    assert_eq!(all[1].0, REPAINT);
    let picture = text(
        &all[1..]
            .iter()
            .flat_map(|f| f.1.clone())
            .collect::<Vec<_>>(),
    );
    assert!(picture.contains("line 1000") && picture.contains("line 9000"));
}

#[test]
fn whoever_stops_a_flood_sees_that_first_and_gets_what_was_above_it_after() {
    let home = Home::new();
    let id = home.run(
        "trap 'echo stopped' INT; echo up; read l; \
         awk 'BEGIN { for (n = 1; n <= 40000; n++) print \"line\", n, \"of a flood that is long\" }'; \
         echo end; while :; do sleep 1; done",
    );
    let mut window = Window::attach(
        &home,
        &id,
        serde_json::json!({"cols": 80, "rows": 24, "history": 9000}),
    );
    window.sees("up");
    window.types(b"\n");
    // It reads nothing meanwhile, as one behind a slow line.
    home.until(&id, "the end of the flood", |s| s.contains("end"));
    window.types(b"\x03");
    home.until(&id, "that it has stopped", |s| s.contains("stopped"));
    let seen = window.sees("stopped").len();
    assert!(seen < 400_000, "{seen} bytes came first");
    window.seen.clear();
    window.sees("line 32000 of");
}

impl Home {
    fn typed(&self, id: &str, input: &str) -> Output {
        use std::io::Write;
        let mut child = Command::new(tarae())
            .args(["type", id])
            .env("TARAE_HOME", &self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        within(Duration::from_secs(10), child, "type")
    }

    /// The answer to a call that has to come at once.
    fn soon(&self, args: &[&str]) -> String {
        let child = Command::new(tarae())
            .args(args)
            .env("TARAE_HOME", &self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let out = within(Duration::from_secs(1), child, &format!("{args:?}"));
        assert!(out.status.success(), "{args:?}: {}", text(&out.stdout));
        text(&out.stdout)
    }
}

fn within(limit: Duration, mut child: std::process::Child, what: &str) -> Output {
    let deadline = Instant::now() + limit;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("{what}: no answer within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    child.wait_with_output().unwrap()
}

/// `bytes` bytes in numbered lines, so that a piece lost, doubled or out of place shows.
fn numbered(name: &str, bytes: usize) -> String {
    let mut out = String::with_capacity(bytes + 32);
    let mut n = 0;
    while out.len() < bytes {
        out.push_str(&format!("{name} {n}\n"));
        n += 1;
    }
    out.truncate(bytes);
    out
}

#[test]
fn a_program_that_does_not_read_holds_up_nobody_and_gets_all_of_it_later() {
    let home = Home::new();
    let (gate, got, size) = (home.0.join("go"), home.0.join("got"), home.0.join("size"));
    let id = home.run(&format!(
        "stty raw -echo; echo up; while [ ! -e {} ]; do stty size > {}; sleep 0.05; done; exec cat > {}",
        gate.display(),
        size.display(),
        got.display()
    ));
    home.until(&id, "start-up", |s| s.contains("up"));
    let other = home.run("read line; echo \"got $line\"; sleep 30");

    let parts = ["a", "b", "c"].map(|name| numbered(name, 5_000_000));
    for part in &parts {
        let out = home.typed(&id, part);
        assert!(out.status.success(), "{}", text(&out.stdout));
    }
    // No room for this one: none of it is taken, and the answer says so.
    let refused = home.typed(&id, &numbered("d", 5_000_000));
    assert_eq!(refused.status.code(), Some(1));
    let answer: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(answer["error"]["code"], "input_full", "{answer}");

    home.soon(&["ls"]);
    assert!(home.soon(&["read", &id]).contains("up"));
    home.soon(&["resize", &id, "91", "17"]);
    home.soon(&["type", &id, "small"]);
    home.soon(&["type", &other, "hello\n"]);
    home.until(&other, "the other session", |s| s.contains("got hello"));
    home.until(&id, "the new size", |_| {
        std::fs::read_to_string(&size).is_ok_and(|s| s.trim() == "17 91")
    });

    std::fs::write(&gate, "").unwrap();
    let mut expected = parts.concat() + "small";
    let arrived = |expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        let length = || std::fs::metadata(&got).map_or(0, |m| m.len() as usize);
        while length() < expected.len() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let got = std::fs::read(&got).unwrap();
        assert_eq!(got.len(), expected.len());
        assert!(got == expected.as_bytes(), "the bytes differ");
    };
    arrived(&expected);
    // There is room again, for as much as before.
    let more = numbered("e", 12_000_000);
    let out = home.typed(&id, &more);
    assert!(out.status.success(), "{}", text(&out.stdout));
    expected += &more;
    arrived(&expected);
}

#[test]
fn a_program_that_does_not_read_can_be_signalled_and_killed() {
    let home = Home::new();
    let id =
        home.run("trap 'echo usr1' USR1; stty raw -echo; echo up; while :; do sleep 0.05; done");
    home.until(&id, "start-up", |s| s.contains("up"));
    for name in ["a", "b", "c", "d"] {
        home.typed(&id, &numbered(name, 5_000_000));
    }
    home.soon(&["signal", &id, "USR1"]);
    home.until(&id, "the signal", |s| s.contains("usr1"));
    home.soon(&["kill", &id]);
    assert_ne!(home.json(&["get", &id])["exit"], Value::Null);
}

const NONE: [PathBuf; 0] = [];
/// Not a word that anything else in a session's files could have.
const SECRET: &str = "hunter2-correct-horse";

/// The files below `dir` that have `SECRET` in them.
fn files_with_the_secret(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            found.extend(files_with_the_secret(&path));
        } else if std::fs::read(&path)
            .is_ok_and(|it| it.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()))
        {
            found.push(path);
        }
    }
    found
}

/// A session whose program has `SECRET` in its environment, and says so when it is asked.
fn run_with_the_secret(home: &Home) -> String {
    // The arguments are in the record, so the secret is not whole in them.
    let (one, other) = SECRET.split_at(8);
    let script = format!(
        "stty -echo; echo up; while read go; do [ \"$A_TOKEN\" = {one}''{other} ] && echo has it; done"
    );
    let out = Command::new(tarae())
        .args(["run", "--", "/bin/sh", "-c", &script])
        .env("TARAE_HOME", &home.0)
        .env("A_TOKEN", SECRET)
        .env("CLAUDE_CONFIG_DIR", "/its/folder")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let id = text(&out.stdout).trim().to_owned();
    home.until(&id, "the program", |s| s.contains("up"));
    id
}

fn record(home: &Home, id: &str) -> (PathBuf, tarae::wire::Spec) {
    let path = home.0.join("sessions").join(id).join("spec");
    let spec = tarae::wire::Spec::decode(&std::fs::read(&path).unwrap()).unwrap();
    (path, spec)
}

#[test]
fn the_environment_reaches_the_program_and_no_file() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let id = run_with_the_secret(&home);
    assert_eq!(files_with_the_secret(&home.0), NONE);
    assert!(!home.ok(&["get", &id]).contains(SECRET));
    let (path, spec) = record(&home, &id);
    let mode = |path: &std::path::Path| path.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));
    let names = |env: &[std::ffi::OsString]| -> Vec<String> {
        let name =
            |it: &std::ffi::OsString| it.to_str().unwrap().split('=').next().map(str::to_owned);
        env.iter().filter_map(name).collect()
    };
    let mut kept = names(&spec.env);
    kept.sort();
    assert_eq!(kept, ["CLAUDE_CONFIG_DIR", "HOME"]);

    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    home.ok(&["keys", &id, "enter"]);
    home.until(&id, "the program after the daemon", |s| {
        s.contains("has it")
    });
    assert_eq!(files_with_the_secret(&home.0), NONE);
}

#[test]
fn what_is_said_not_to_be_kept_reaches_the_program_and_no_file() {
    let home = Home::new();
    let script = "stty -echo; echo \"up ${#2}\"; while read go; do echo \"$1 ${#2}\"; done";
    let run = |unkept: u64| -> String {
        let argv = ["/bin/sh", "-c", script, "sh", "--", SECRET];
        let answer = request(
            &home,
            "run",
            serde_json::json!({"argv": argv, "cwd": "/tmp", "unkept": unkept}),
        );
        answer["result"]["id"].as_str().unwrap().to_owned()
    };
    home.ok(&["ls"]);
    let id = run(2);
    let up = format!("up {}", SECRET.len());
    home.until(&id, "the program", |s| s.contains(&up));
    let kept = ["/bin/sh", "-c", script, "sh"].map(std::ffi::OsString::from);
    assert_eq!(record(&home, &id).1.argv, kept);
    assert_eq!(files_with_the_secret(&home.0), NONE);
    assert!(
        !home.ok(&["get", &id]).contains(SECRET) && !home.ok(&["ls", "--json"]).contains(SECRET)
    );
    // The next daemon has it from the record, and starts nothing again.
    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    home.ok(&["keys", &id, "enter"]);
    let again = format!("-- {}", SECRET.len());
    home.until(&id, "the program after the daemon", |s| s.contains(&again));
    assert_eq!(home.screen(&id).matches(&up).count(), 1);
    assert_eq!(record(&home, &id).1.argv, kept);
    // What runs is always known.
    let all = run(99);
    assert_eq!(record(&home, &all).1.argv, kept[..1]);
}

#[test]
fn a_record_from_before_loses_the_environment_and_the_session_goes_on() {
    let home = Home::new();
    let id = run_with_the_secret(&home);
    home.ok(&["daemon", "stop"]);
    // As daemons wrote it once.
    let (path, mut spec) = record(&home, &id);
    spec.env = vec![
        format!("A_TOKEN={SECRET}").into(),
        "CLAUDE_CONFIG_DIR=/its/folder".into(),
        "PATH=/bin".into(),
    ];
    std::fs::write(&path, spec.encode()).unwrap();
    assert_eq!(files_with_the_secret(&home.0).len(), 1);

    home.ok(&["keys", &id, "enter"]);
    home.until(&id, "the program", |s| s.contains("has it"));
    assert_eq!(files_with_the_secret(&home.0), NONE);
    spec.env = vec!["CLAUDE_CONFIG_DIR=/its/folder".into()];
    assert_eq!(record(&home, &id).1, spec);
}

/// A program that runs the lines it is given. `say PID TIME PAIRS` writes a report of OSC 7577 (the Program Resume Protocol),
/// as the script in its specification does; `$K` is the token.
const SAYS_HOW_TO_RESUME: &str = "stty -echo; K=$OSC7577_TOKEN; \
     say() { front=\"pid=$1:time=$2:$3\"; \
       mac=$(printf '%s:%s' \"$front\" \"$K\" | { sha256sum 2>/dev/null || shasum -a 256; } | cut -c1-64); \
       printf '\\033]7577;%s:mac=%s\\033\\\\' \"$front\" \"$mac\"; }; \
     now() { date +%s; }; \
     n=0; echo up; while read -r line; do eval \"$line\"; n=$((n+1)); echo \"did $n.\"; done";

struct Talker<'a> {
    home: &'a Home,
    id: String,
    lines: u32,
}

impl Talker<'_> {
    fn new(home: &Home) -> Talker<'_> {
        let id = home.run(SAYS_HOW_TO_RESUME);
        home.until(&id, "the program", |s| s.contains("up"));
        Talker { home, id, lines: 0 }
    }

    /// Has the program run a line, and returns what tarae then says about resuming it.
    fn does(&mut self, line: &str) -> Value {
        self.home.ok(&["type", &self.id, &format!("{line}\n")]);
        self.lines += 1;
        let did = format!("did {}.", self.lines);
        self.home.until(&self.id, line, |s| s.contains(&did));
        self.resume()
    }

    fn resume(&self) -> Value {
        self.home.json(&["get", &self.id])["resume"].clone()
    }

    fn file(&self) -> PathBuf {
        self.home.0.join("sessions").join(&self.id).join("resume")
    }

    fn becomes_null(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.resume() != Value::Null {
            assert!(Instant::now() < deadline, "it stayed: {}", self.resume());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// `codex`, `resume`, `one` and `two`, and `/work`.
const ONE: &str = "argv=Y29kZXg=,cmVzdW1l,b25l:cwd=L3dvcms=";
const TWO: &str = "argv=Y29kZXg=,cmVzdW1l,dHdv";

#[test]
fn a_program_says_what_brings_it_back_and_nothing_that_is_only_shown_does() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let mut it = Talker::new(&home);
    assert_eq!(it.resume(), Value::Null);

    let first = it.does(&format!("say $$ $(now) {ONE}"));
    assert_eq!(first["argv"], serde_json::json!(["codex", "resume", "one"]));
    assert_eq!(first["cwd"], "/work");
    assert!(first["time"].as_u64().is_some());
    let mode = it.file().metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // What a file, a log or another machine shows: without the token, with somebody else's, and from long ago.
    let shown = home.0.join("shown");
    let shown = shown.display();
    for line in [
        format!(
            "printf '\\033]7577;pid=%s:time=%s:{TWO}\\033\\\\' $$ $(now) > {shown}; cat {shown}"
        ),
        format!(
            "K=another-token-of-22-chars; say $$ $(now) {TWO} > {shown}; K=$OSC7577_TOKEN; cat {shown}"
        ),
        "K=another-token-of-22-chars; say $$ $(now) clear=1; K=$OSC7577_TOKEN".to_owned(),
        format!("say $$ $(($(now) - 61)) {TWO}"),
        format!("say $$ $(($(now) + 90)) {TWO}"),
        "printf '\\033c\\033[!p\\033]133;A\\033\\\\'".to_owned(),
    ] {
        assert_eq!(it.does(&line), first, "after {line}");
    }

    // A recording of the program itself.
    it.does(&format!(
        "say $$ $(now) {ONE} > {shown}; sleep 1.1; cat {shown}"
    ));
    let second = it.does(&format!("say $$ $(now) {TWO}"));
    assert_eq!(second["argv"][2], "two");
    assert_eq!(second["cwd"], Value::Null);
    assert_eq!(it.does(&format!("cat {shown}")), second);

    // Too long to be looked at, and with a rule broken: then the one before doesn't hold either.
    let long = "x=$(head -c 20000 /dev/zero | tr '\\0' y)";
    assert_eq!(
        it.does(&format!("say $$ $(now) \"clear=1:{long}\"")),
        second
    );
    assert_eq!(it.does("say $$ $(now) argv=Li9ydW4uc2g="), Value::Null);
    assert!(!it.file().exists());

    it.does("sleep 1.1");
    assert_ne!(it.does(&format!("say $$ $(now) {ONE}")), Value::Null);
    assert_eq!(it.does("sleep 1.1; say $$ $(now) clear=1"), Value::Null);
    assert_eq!(it.does(&format!("cat {shown}")), Value::Null);
    assert!(!it.file().exists());
}

#[test]
fn what_brings_a_program_back_outlives_the_daemon_and_its_token_is_nowhere() {
    let home = Home::new();
    let mut it = Talker::new(&home);
    let elsewhere = PathBuf::from(format!("{}-token", home.0.display()));
    let first = it.does(&format!(
        "printf %s \"$K\" > {}; say $$ $(now) {ONE}",
        elsewhere.display()
    ));
    let token = std::fs::read_to_string(&elsewhere).unwrap();
    let _ = std::fs::remove_file(&elsewhere);
    assert!(
        token.len() >= 22 && token.bytes().all(|b| b.is_ascii_alphanumeric()),
        "{}",
        token.len()
    );

    // SAFETY: kills the daemon this test started.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    assert_eq!(it.resume(), first);
    // The next one can tell the program's word from others', and history is not said again.
    assert_eq!(
        it.does(&format!("K=x; say $$ $(now) {TWO}; K=$OSC7577_TOKEN")),
        first
    );
    assert_eq!(it.does(&format!("say $$ $(now) {TWO}"))["argv"][2], "two");
    // SAFETY: as before.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    std::fs::remove_file(it.file()).unwrap();
    let again = it.resume();
    assert_eq!(again, Value::Null, "the ring's history said it again");
    it.does(&format!("say $$ $(now) {ONE}"));
    assert_eq!(it.does("say $$ $(now) clear=1"), Value::Null);

    let holds = |bytes: &[u8]| bytes.windows(token.len()).any(|w| w == token.as_bytes());
    let mut folders = vec![home.0.clone()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir() {
                folders.push(entry.path());
            } else if let Ok(bytes) = std::fs::read(entry.path()) {
                assert!(!holds(&bytes), "in {}", entry.path().display());
            }
        }
    }
    let id = it.id.as_str();
    for told in [
        &["ls"][..],
        &["get", id],
        &["read", id, "--history", "1000"],
        &["daemon", "info"],
    ] {
        assert!(!holds(home.ok(told).as_bytes()), "{told:?}");
    }
}

#[test]
fn each_session_has_a_token_of_its_own_and_not_the_callers() {
    let home = Home::new();
    let shows = "case $OSC7577_TOKEN in callers*) echo bad ;; '') echo none ;; *) echo \"[$OSC7577_TOKEN]\" ;; esac; sleep 30";
    let tokens: Vec<String> = (0..2)
        .map(|_| {
            let out = Command::new(tarae())
                .args(["run", "--", "/bin/sh", "-c", shows])
                .env("TARAE_HOME", &home.0)
                .env("OSC7577_TOKEN", "callers-token-0123456789")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            home.until(text(&out.stdout).trim(), "the token", |s| s.contains(']'))
        })
        .collect();
    assert_ne!(tokens[0], tokens[1]);
}

#[test]
fn a_program_that_ended_in_a_shell_is_not_brought_back_but_one_that_ended_with_it_is() {
    let home = Home::new();
    let mut it = Talker::new(&home);
    let told = it.does(&format!("sleep 30 & P=$!; say $P $(now) {ONE}"));
    assert_eq!(told["argv"][2], "one");
    it.does("kill $P; wait $P 2>/dev/null");
    it.becomes_null();

    // The session itself is killed: then its program would have gone on.
    let told = it.does(&format!("sleep 30 & P=$!; say $P $(now) {ONE}"));
    let pid = home.json(&["get", &it.id])["pid"].as_i64().unwrap() as i32;
    // SAFETY: the process group of the program that this test started.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    home.cmd(&["wait", &it.id]);
    std::thread::sleep(Duration::from_millis(2_500));
    assert_ne!(home.json(&["get", &it.id])["exit"], Value::Null);
    assert_eq!(it.resume(), told);
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// Says how large its terminal is whenever that changes.
const SAYS_ITS_SIZE: &str = "trap 'stty size' WINCH; stty size; while :; do sleep 0.05; done";

#[test]
fn a_guest_has_the_size_until_it_leaves_or_somebody_uses_the_window() {
    const RESIZE: u8 = 2;
    let home = Home::new();
    let id = home.run(SAYS_ITS_SIZE);
    let ends = |size: &str| {
        home.until(&id, size, |s| s.trim_end().ends_with(size));
    };
    let mut window = Window::attach(&home, &id, parsed(r#"{"cols":90,"rows":28,"history":100}"#));
    assert_eq!(window.size(), [90, 28, 0]);
    ends("28 90");
    let as_guest = |params: &str| Window::attach(&home, &id, parsed(params));
    let mut phone = as_guest(r#"{"guest":true,"cols":46,"rows":33,"history":100}"#);
    assert_eq!(phone.size(), [46, 33, 2]);
    assert_eq!(window.size(), [46, 33, 1]);
    ends("33 46");

    // What the window does by itself takes nothing back, and its new size waits.
    window.types(b"\x1b[O");
    window.types(b"\x1b[<35;3;3M");
    window.frame(RESIZE, &[95, 29]);
    phone.frame(RESIZE, &[50, 33]);
    assert_eq!(phone.size(), [50, 33, 2]);
    assert_eq!(window.size(), [50, 33, 1]);
    ends("33 50");
    // Not a letter: its echo may come after the size, and then the screen doesn't end with that.
    window.types(b"\r");
    assert_eq!(window.size(), [95, 29, 0]);
    assert_eq!(phone.size(), [95, 29, 0]);
    ends("29 95");
    // Somebody who only looks hears of a window that changes.
    window.frame(RESIZE, &[96, 29]);
    assert_eq!(phone.size(), [96, 29, 0]);

    // So does going to it there, without a key.
    phone.frame(RESIZE, &[46, 33]);
    assert_eq!(phone.size(), [46, 33, 2]);
    assert_eq!(window.size(), [46, 33, 1]);
    window.frame(5, &[]);
    assert_eq!(window.size(), [96, 29, 0]);
    assert_eq!(phone.size(), [96, 29, 0]);
    assert!(home.json(&["get", &id])["used"].as_u64() > Some(1_700_000_000_000));

    // By its own wish, and by leaving. A short break is none.
    phone.frame(RESIZE, &[46, 33]);
    assert_eq!(phone.size(), [46, 33, 2]);
    ends("33 46");
    phone.frame(RESIZE, &[0, 0]);
    assert_eq!(phone.size(), [96, 29, 0]);
    phone.frame(RESIZE, &[46, 33]);
    ends("33 46");
    drop(phone);
    std::thread::sleep(Duration::from_millis(500));
    let mut phone = as_guest(r#"{"guest":true,"cols":46,"rows":33,"history":100}"#);
    assert_eq!(phone.size(), [46, 33, 2]);
    std::thread::sleep(Duration::from_millis(3500));
    ends("33 46");
    drop(phone);
    drop(window);
    ends("29 96");
}

#[test]
fn a_size_stays_until_a_busy_program_can_have_seen_it() {
    let home = Home::new();
    // It isn't told, and looks now and then.
    let id = home.run(
        "had=; while :; do now=$(stty size); [ \"$now\" = \"$had\" ] || echo \"$now\"; had=$now; sleep 0.05; done",
    );
    let mut window = Window::attach(&home, &id, parsed(r#"{"cols":90,"rows":28,"history":100}"#));
    home.until(&id, "the window's size", |s| s.contains("28 90"));
    let guest = r#"{"guest":true,"cols":46,"rows":33,"history":100}"#;
    let phone = Window::attach(&home, &id, parsed(guest));
    window.frame(5, &[]);
    home.until(&id, "both sizes", |s| s.contains("33 46\n28 90"));
    drop(phone);
}

#[test]
fn a_program_that_missed_that_the_size_was_lent_has_its_screen_again() {
    let home = Home::new();
    // It is in the middle of writing when the size changes, and then has other things to do.
    let id = home.run(
        r#"trap 'printf "\033[5;5Hlate"; trap : WINCH' WINCH
        printf '\033[?1049h\033[2;80Hfar right\033[27;1Hfar below'; while :; do sleep 0.01; done"#,
    );
    let mut window = Window::attach(
        &home,
        &id,
        parsed(r#"{"cols":100,"rows":30,"history":100}"#),
    );
    window.sees("far below");
    let guest = r#"{"guest":true,"cols":46,"rows":12,"history":100}"#;
    let phone = Window::attach(&home, &id, parsed(guest));
    std::thread::sleep(Duration::from_millis(400));
    assert!(!home.screen(&id).contains("far right"));
    window.frame(5, &[]);
    home.until(&id, "what was cut off", |s| {
        ["far right", "far below", "late"]
            .iter()
            .all(|it| s.contains(it))
    });
    drop(phone);
}

/// The next frame, or nothing if none comes for a while.
fn next_frame(window: &mut Window) -> Option<(u8, Vec<u8>)> {
    use std::io::Read;
    let mut header = [0u8; 5];
    window.stream.read_exact(&mut header).ok()?;
    let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
    let mut payload = vec![0; length as usize];
    window.stream.read_exact(&mut payload).ok()?;
    Some((header[0], payload))
}

#[test]
fn a_window_hears_from_which_byte_on_its_new_size_holds() {
    let home = Home::new();
    // Of what is folded and cut in the wrong width, something stays.
    let id = home.run(
        "i=0; while [ $i -lt 5000 ]; do i=$((i+1)); printf '%s the quick brown fox jumps over the lazy dog and on\\033[3G' $i; \
         [ $((i % 7)) -gt 0 ] || printf '\\r\\n%070d' $i; [ $((i % 50)) -gt 0 ] || sleep 0.01; done; printf 'the end'; sleep 60",
    );
    let how = r#"{"cols":90,"rows":28,"history":1000}"#;
    let mut window = Window::attach(&home, &id, parsed(how));
    let wait = Some(Duration::from_millis(700));
    window.stream.get_ref().set_read_timeout(wait).unwrap();
    let mut term = tarae_vt::Terminal::new(90, 28, 10_000);
    let (mut frames, mut asked, mut heard) = (0, 0, 0);
    let mut last = std::time::Instant::now();
    while let Some((kind, bytes)) = next_frame(&mut window) {
        match kind {
            1 | 2 => drop(term.feed(&bytes, false, 0)),
            6 => {
                heard += 1;
                let number = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
                term.resize(number(0), number(2));
            }
            _ => {}
        }
        frames += 1;
        if asked < 12 && last.elapsed() > Duration::from_millis(20) {
            asked += 1;
            last = std::time::Instant::now();
            window.frame(2, &[40 + asked * 9 % 60, 20 + asked % 5]);
        }
    }
    assert!(heard > 0, "{asked} sizes, {frames} frames");
    let mut fresh = Window::attach(&home, &id, parsed(r#"{"read_only":true,"history":1000}"#));
    fresh.stream.get_ref().set_read_timeout(wait).unwrap();
    let mut theirs: Option<tarae_vt::Terminal> = None;
    while let Some((kind, bytes)) = next_frame(&mut fresh) {
        let number = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        match (kind, &mut theirs) {
            (4, _) => theirs = Some(tarae_vt::Terminal::new(number(0), number(2), 10_000)),
            (1 | 2, Some(theirs)) => drop(theirs.feed(&bytes, false, 0)),
            _ => {}
        }
    }
    let theirs = theirs.unwrap();
    assert_eq!(term.size(), theirs.size());
    let of = |term: &tarae_vt::Terminal| {
        let opts = tarae_vt::SnapshotOpts { history_lines: 0 };
        String::from_utf8_lossy(&term.snapshot(opts)).into_owned()
    };
    assert_eq!(of(&term), of(&theirs));
}

#[test]
fn a_size_that_was_lent_is_returned_by_the_next_daemon() {
    let home = Home::new();
    let id = home.run(SAYS_ITS_SIZE);
    let mut phone = Window::attach(
        &home,
        &id,
        parsed(r#"{"guest":true,"cols":46,"rows":33,"history":100}"#),
    );
    assert_eq!(phone.size(), [46, 33, 2]);
    home.until(&id, "the guest's size", |s| s.trim_end().ends_with("33 46"));
    // SAFETY: the daemon of this test.
    unsafe { libc::kill(home.daemon_pid(), libc::SIGKILL) };
    drop(phone);
    home.until(&id, "the size it had", |s| s.trim_end().ends_with("30 100"));
}

#[test]
fn a_client_that_fell_behind_can_ask_for_the_picture_again() {
    let home = Home::new();
    let id = home.run("echo here; sleep 30");
    home.until(&id, "its line", |s| s.contains("here"));
    let mut window = Window::attach(&home, &id, parsed(r#"{"history":10}"#));
    window.sees("here");
    window.seen.clear();
    window.frame(4, &[]);
    window.sees("here");
}

#[test]
fn the_wheel_goes_to_a_program_the_way_it_asked_for() {
    let home = Home::new();
    let turn = |script: &str| {
        let id = home.run(&format!("stty raw -echo; printf '{script}ok'; exec cat -v"));
        home.until(&id, "its start", |s| s.contains("ok"));
        let params = format!(r#"{{"session":"{id}","rows":2,"up":true,"col":4,"row":300}}"#);
        let answer = &request(&home, "wheel", parsed(&params))["result"];
        (id, answer["as"].as_str().map(str::to_owned))
    };
    let (_, how) = turn("");
    assert_eq!(how, None);
    for (script, how, what) in [
        (
            r"\033[?1000h\033[?1006h",
            "mouse",
            "^[[<64;5;30M^[[<64;5;30M",
        ),
        (r"\033[?1002h", "mouse", "^[[M`%>^[[M`%>"),
        (r"\033[?1049h", "keys", "^[[A^[[A"),
        (r"\033[?1049h\033[?1h", "keys", "^[OA^[OA"),
    ] {
        let (id, got) = turn(script);
        assert_eq!(got.as_deref(), Some(how));
        home.until(&id, what, |s| s.contains(what));
    }
    // There the arrows would choose another answer.
    let (id, how) = turn(r"\033[?1049h\033]7501;state=blocked:kind=question\007");
    assert_eq!(how.as_deref(), Some("held"));
    assert!(!home.screen(&id).contains('^'));
}

#[test]
fn a_press_goes_only_to_a_program_that_asked_for_the_mouse() {
    let home = Home::new();
    let start = |script: &str| {
        let id = home.run(&format!("stty raw -echo; printf '{script}ok'; exec cat -v"));
        home.until(&id, "its start", |s| s.contains("ok"));
        id
    };
    let press = |id: &str, col: u32, row: u32| {
        let params = format!(r#"{{"session":"{id}","col":{col},"row":{row}}}"#);
        request(&home, "click", parsed(&params))["result"]["as"]
            .as_str()
            .map(str::to_owned)
    };
    for (script, what) in [
        (r"\033[?1000h\033[?1006h", "ok^[[<0;5;3M^[[<0;5;3m"),
        (r"\033[?1002h\033[?1006h", "ok^[[<0;5;3M^[[<0;5;3m"),
        (r"\033[?1003h\033[?1006h", "ok^[[<0;5;3M^[[<0;5;3m"),
        (r"\033[?1000h", "ok^[[M %#^[[M#%#"),
        (r"\033[?1003h\033[?1005h", "ok^[[M %#^[[M#%#"),
    ] {
        let id = start(script);
        assert_eq!(press(&id, 4, 2).as_deref(), Some("mouse"));
        // What comes after it shows that it came once.
        request(
            &home,
            "type",
            parsed(&format!(r#"{{"session":"{id}","text":"."}}"#)),
        );
        home.until(&id, "one press", |s| {
            s.trim_end().ends_with(&format!("{what}."))
        });
    }
    // Not asked for, no longer asked for, and off the screen: not a byte.
    for (script, col, row) in [
        ("", 4, 2),
        (r"\033[?1049h", 4, 2),
        (r"\033[?1003h\033[?1006h\033[?1003l", 4, 2),
        (r"\033[?1003h\033[?1006h", 100, 2),
        (r"\033[?1003h\033[?1006h", 4, 30),
    ] {
        let id = start(script);
        assert_eq!(press(&id, col, row), None);
        request(
            &home,
            "type",
            parsed(&format!(r#"{{"session":"{id}","text":"."}}"#)),
        );
        home.until(&id, "nothing", |s| s.trim_end().ends_with("ok."));
    }
    // A cell that one byte can't say is not another cell.
    let id = start(r"\033[?1000h");
    request(
        &home,
        "resize",
        parsed(&format!(r#"{{"session":"{id}","cols":300,"rows":30}}"#)),
    );
    assert_eq!(press(&id, 223, 2), None);
    assert_eq!(press(&id, 222, 2).as_deref(), Some("mouse"));
    let refused = request(
        &home,
        "click",
        parsed(&format!(r#"{{"session":"{id}","row":2}}"#)),
    );
    assert_eq!(refused["error"]["code"].as_str(), Some("bad_request"));
}

/// macOS ends all of a coalition together, see `sys/apart.rs`.
#[cfg(target_os = "macos")]
#[test]
fn a_session_can_be_in_a_coalition_of_its_own() {
    fn coalition(pid: i32) -> u64 {
        let mut ids = [0u64; 5];
        let size = size_of_val(&ids) as i32;
        // SAFETY: PROC_PIDCOALITIONINFO writes at most `size` bytes.
        let n = unsafe { libc::proc_pidinfo(pid, 20, 0, ids.as_mut_ptr().cast(), size) };
        assert_eq!(n, size, "no coalition of {pid}");
        ids[0]
    }
    let home = Home::new();
    let started = Command::new(tarae())
        .args(["ls"])
        .env("TARAE_HOME", &home.0)
        .env("TARAE_APART", "1")
        .output()
        .unwrap();
    assert!(started.status.success());
    let ids = [
        home.run("echo one; read x; exit 7"),
        home.run("echo two; read x"),
    ];
    home.until(&ids[0], "its output", |s| s.contains("one"));
    home.until(&ids[1], "its output", |s| s.contains("two"));
    let own = coalition(std::process::id() as i32);
    let pids = ids
        .each_ref()
        .map(|id| home.json(&["get", id])["pid"].as_i64().unwrap() as i32);
    let [one, two] = pids.map(coalition);
    // Where launchd starts nothing, as over ssh, they run all the same.
    if Command::new("/bin/launchctl")
        .args(["print", &format!("gui/{}", unsafe { libc::getuid() })])
        .output()
        .unwrap()
        .status
        .success()
    {
        assert!(one != two && one != own && two != own, "{one} {two} {own}");
    }
    let left = std::fs::read_dir(home.0.join("sessions").join(&ids[0])).unwrap();
    for file in left {
        let name = file.unwrap().file_name();
        assert!(name != "a.sock" && name != "job.plist", "{name:?} is left");
    }
    let jobs = Command::new("/bin/launchctl").arg("list").output().unwrap();
    assert!(
        !text(&jobs.stdout).contains(home.0.to_str().unwrap()),
        "launchd has it still"
    );
    home.ok(&["keys", &ids[0], "Enter"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while home.json(&["get", &ids[0]])["exit"].is_null() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(home.json(&["get", &ids[0]])["exit"]["code"], 7);

    // Something else ends the keeper of the other one, and its name is told.
    let keeper = Command::new("ps")
        .args(["-o", "ppid=", "-p", &pids[1].to_string()])
        .output()
        .unwrap();
    // SAFETY: signals the keeper this test started.
    unsafe { libc::kill(text(&keeper.stdout).trim().parse().unwrap(), libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(10);
    while home.json(&["get", &ids[1]])["exit"].is_null() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let [one, two] = ids.each_ref().map(|id| home.json(&["get", id]));
    assert!(one["stopped_by"].is_null(), "{one}");
    assert!(
        two["stopped_by"]
            .as_str()
            .is_some_and(|it| it.starts_with("daemon")),
        "{two}"
    );
}

/// What people write, a line at a time, as an agent's input box has it: a paste goes in where the cursor is, and Enter sends all of it.
const AN_INPUT_BOX: &str = "stty raw -echo; printf '\\033[?2004hready\\r\\n'; exec perl -e '$|=1; $b=\"\"; \
     while (sysread STDIN, $c, 1) { $e .= $c; next if $e =~ /^\\x1b(\\[[0-9]*)?$/; \
     if ($e =~ /^\\x1b/) { $e = \"\"; next } $e = \"\"; \
     if ($c eq \"\\r\") { print \"\\r\\ngot[$b]\\r\\n\"; $b = \"\" } else { $b .= $c; print $c } }'";

impl Home {
    fn draft(&self, id: &str) -> Value {
        self.json(&["get", id])["status"]["draft"].clone()
    }

    fn kill_the_daemon(&self) {
        // SAFETY: the daemon of this test.
        unsafe { libc::kill(self.daemon_pid(), libc::SIGKILL) };
    }

    fn refusal(&self, args: &[&str]) -> Value {
        let out = self.cmd(args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{args:?}: {}",
            text(&out.stdout)
        );
        parsed(&text(&out.stdout))["error"]["code"].clone()
    }

    /// As a daemon from before these were kept leaves it: it takes the socket of the one before it away, and its own when it stops.
    fn an_older_daemon_was_here(&self) {
        self.ok(&["daemon", "stop"]);
        let _ = std::fs::remove_file(self.0.join("daemon.sock"));
    }
}

#[test]
fn what_a_person_left_half_written_is_still_theirs_after_the_daemon() {
    let home = Home::new();
    let id = home.run(AN_INPUT_BOX);
    home.until(&id, "its start", |s| s.contains("ready"));
    let mut person = Person::attach(&home, &[&id], 80, 24);
    person.types(b"rm -rf build and ");
    home.until(&id, "the draft", |s| s.contains("and"));
    drop(person);
    for crashes in [true, false] {
        if crashes {
            home.kill_the_daemon();
        } else {
            home.ok(&["daemon", "stop"]);
        }
        assert_eq!(home.draft(&id), true);
        assert_eq!(home.refusal(&["send", &id, "a letter"]), "draft_present");
        assert!(!home.screen(&id).contains("a letter"));
    }
    // This is what it would have been: one line, sent by somebody who didn't write it.
    home.cmd(&["send", "--watch", "100", "--force", &id, "a letter"]);
    home.until(&id, "both in one", |s| {
        s.contains("got[rm -rf build and a letter]")
    });
    // Sent is sent, for the next daemon too.
    assert_eq!(home.draft(&id), false);
    home.kill_the_daemon();
    assert_eq!(home.draft(&id), false);
    home.cmd(&["send", "--watch", "100", &id, "alone"]);
    home.until(&id, "it alone", |s| s.contains("got[alone]"));
}

#[test]
fn a_draft_that_no_daemon_saw_is_unknown_and_not_none() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let id = home.run(AN_INPUT_BOX);
    home.until(&id, "its start", |s| s.contains("ready"));
    let file = home.0.join("sessions").join(&id).join("draft");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    home.an_older_daemon_was_here();
    assert_eq!(home.draft(&id), Value::Null);
    for verb in ["send", "paste"] {
        assert_eq!(home.refusal(&[verb, &id, "a letter"]), "draft_unknown");
    }
    // It stays so for the daemons after it.
    home.kill_the_daemon();
    assert_eq!(home.draft(&id), Value::Null);
    let mut person = Person::attach(&home, &[&id], 80, 24);
    person.sees("ready");
    person.types(b"ab\x7f\x7f");
    home.until(&id, "what is typed", |s| s.contains("ab"));
    assert_eq!(home.draft(&id), Value::Null);
    person.types(b"\r");
    home.until(&id, "the Enter", |s| s.contains("got["));
    assert_eq!(home.draft(&id), false);
    home.cmd(&["send", "--watch", "100", &id, "a letter"]);
    home.until(&id, "the letter", |s| s.contains("got[a letter]"));
    // Half a file says nothing.
    home.ok(&["daemon", "stop"]);
    std::fs::write(&file, "").unwrap();
    assert_eq!(home.draft(&id), Value::Null);
    // Whoever had asked the daemon before can say it.
    let told = parsed(&format!(
        r#"{{"session":"{id}","draft":false,"helpers":true}}"#
    ));
    assert_eq!(
        request(&home, "recall", told)["result"]["status"]["draft"],
        false
    );
    home.kill_the_daemon();
    assert_eq!(home.draft(&id), false);
}

#[test]
fn helpers_stay_helpers_and_a_command_stays_one() {
    let home = Home::new();
    // A helper from the start, and a command that begins with the prompt.
    let id = home.run(
        "sleep 60 & stty -echo; printf '\\033[?2004hready\\n'; read a; sleep 61 & echo began; wait",
    );
    home.until(&id, "its start", |s| s.contains("ready"));
    let busy = || {
        let status = &home.json(&["get", &id])["status"];
        (
            status["busy_children"].as_u64().unwrap(),
            status["helpers_known"].clone(),
        )
    };
    assert_eq!(busy(), (0, true.into()));
    home.kill_the_daemon();
    assert_eq!(busy(), (0, true.into()));
    home.cmd(&["send", "--watch", "300", &id, "go"]);
    home.until(&id, "the command", |s| s.contains("began"));
    assert_eq!(busy(), (1, true.into()));
    home.kill_the_daemon();
    assert_eq!(busy(), (1, true.into()));
    // Without a word of them all are taken for helpers, and it is said that nobody knows.
    home.an_older_daemon_was_here();
    assert_eq!(busy(), (0, false.into()));
}

#[test]
fn a_daemon_that_stops_when_it_is_quiet_takes_no_letter_with_it() {
    let home = Home::new();
    let log = home.0.join("log");
    let id = home.run(&format!(
        "stty raw -echo; printf ready; exec cat > {}",
        log.display()
    ));
    home.until(&id, "its start", |s| s.contains("ready"));
    let mut person = Person::attach(&home, &[&id], 80, 24);
    person.sees("ready");
    let first = home.daemon_pid();
    person.types(b"x");
    let written = || std::fs::read_to_string(&log).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while written().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    // Somebody types.
    assert_eq!(home.refusal(&["daemon", "stop", "--when-quiet"]), "busy");
    assert_eq!(home.daemon_pid(), first);
    // Somebody starts again just when it stops. All that they type arrives, once, whichever daemon had it.
    let mut all = String::from("x");
    for round in 0.. {
        assert!(round < 6, "it was never quiet");
        std::thread::sleep(Duration::from_millis(3100));
        let stops = std::thread::scope(|scope| {
            let stops =
                scope.spawn(|| request(&home, "daemon.stop", parsed(r#"{"when_quiet":true}"#)));
            // At the first key the daemon has to have found that nobody types.
            std::thread::sleep(Duration::from_micros(500 << round));
            for n in 0..100 {
                let key = format!("{round}.{n} ");
                for b in key.bytes() {
                    person.types(&[b]);
                    std::thread::sleep(Duration::from_micros(200));
                }
                all.push_str(&key);
            }
            stops.join().unwrap()
        });
        if stops["error"].is_null() {
            break;
        }
        assert_eq!(stops["error"]["code"], "busy");
    }
    assert_ne!(home.daemon_pid(), first);
    let deadline = Instant::now() + Duration::from_secs(5);
    while written().len() < all.len() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(written(), all);
}

#[test]
fn a_daemon_that_makes_way_finishes_what_it_began_and_begins_nothing() {
    let home = Home::new();
    let id = home.run(WORKS_ON_ENTER);
    home.until(&id, "its start", |s| s.contains("ready"));
    let waits = Command::new(tarae())
        .args(["wait", &id])
        .env("TARAE_HOME", &home.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // One after the other, until the daemon has been another twice.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for n in 1..=12 {
                home.ok(&["send", &id, &format!("prompt {n}")]);
            }
        });
        let mut seen = vec![home.daemon_pid()];
        let deadline = Instant::now() + Duration::from_secs(20);
        while seen.len() < 3 {
            assert!(Instant::now() < deadline, "it was never quiet");
            if home
                .cmd(&["daemon", "stop", "--when-quiet"])
                .status
                .success()
            {
                seen.push(home.daemon_pid());
            }
        }
    });
    home.until(&id, "each answer, once", |s| {
        s.contains("answer 12") && !s.contains("answer 13")
    });
    assert!(
        within(Duration::from_secs(10), waits, "the wait")
            .status
            .success()
    );
}
