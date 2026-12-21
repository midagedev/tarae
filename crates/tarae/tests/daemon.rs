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
        Command::new(env!("CARGO_BIN_EXE_tarae"))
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
    let out = Command::new(env!("CARGO_BIN_EXE_tarae"))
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
    let answer = home.json(&["send", &id, "hello"]);
    let took = started.elapsed();
    assert_eq!(answer["submitted"], "observed", "{answer}");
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
        let sending = scope.spawn(|| home.json(&["send", &id, "kept"]));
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
        sending.join().unwrap()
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
fn a_hook_can_state_the_status_from_inside_the_session() {
    let home = Home::new();
    let tarae = env!("CARGO_BIN_EXE_tarae");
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
