//! tmux, driven the way scripts drive it: `new-session -d`, `send-keys`, `paste-buffer`, `capture-pane`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::runtime::{Bounce, Call, Fail, Res, Runtime, Session, Waited, expect_ok, unsupported};
use crate::util::{Cmd, Out, ps, signal, sleep_ms};

pub struct Tmux {
    dir: PathBuf,
    token: String,
    n: u32,
}

impl Tmux {
    pub fn new(dir: PathBuf, token: &str) -> Self {
        Tmux {
            dir,
            token: token.to_owned(),
            n: 0,
        }
    }
    fn sock(&self) -> PathBuf {
        self.dir.join("t.sock")
    }
    fn conf(&self) -> PathBuf {
        self.dir.join("tmux.conf")
    }
    fn tmux(&self, args: &[&str]) -> Cmd {
        let mut argv = vec![
            "tmux".to_owned(),
            "-S".to_owned(),
            self.sock().display().to_string(),
            "-f".to_owned(),
            self.conf().display().to_string(),
        ];
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        Cmd::new(&argv)
    }
    fn run(&self, args: &[&str]) -> Out {
        self.tmux(args).run()
    }
    fn server_pids(&self) -> Vec<i32> {
        let sock = self.sock().display().to_string();
        // The server is the one that left its parent; clients running at this instant still have theirs.
        ps().iter()
            .filter(|p| p.ppid == 1 && p.command.starts_with("tmux") && p.command.contains(&sock))
            .map(|p| p.pid)
            .collect()
    }
}

impl Runtime for Tmux {
    fn name(&self) -> &'static str {
        "tmux"
    }
    fn isolation(&self) -> String {
        "own server on a socket under <work>/tmux (`-S`) with `-f <work>/tmux/tmux.conf` (history-limit 200000, exit-empty \
         off); the owner's default socket and ~/.tmux.conf are never opened"
            .to_owned()
    }
    fn idioms(&self) -> String {
        "send = `send-keys -l -- TEXT ; send-keys Enter` in one invocation (the usual script idiom); paste = \
         `load-buffer - ; paste-buffer -p -d` (bracketed when the program asked); submit = `send-keys Enter`; read \
         = `capture-pane -p` (`-S -` for history)"
            .to_owned()
    }
    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn setup(&mut self) -> Res<()> {
        std::fs::create_dir_all(&self.dir).map_err(|e| Fail::Error(e.to_string()))?;
        super::check_socket_len(&self.sock())?;
        // The default 2000 lines of history would turn "read 100,000 lines" into "read 2,000"; exit-empty off
        // lets the server stand with no sessions, which is the state a long-lived caller finds it in.
        std::fs::write(
            self.conf(),
            "set -g history-limit 200000\nset -g exit-empty off\n",
        )
        .map_err(|e| Fail::Error(e.to_string()))?;
        expect_ok("tmux start-server", self.run(&["start-server"]))?;
        Ok(())
    }

    fn teardown(&mut self) {
        let _ = self.run(&["kill-server"]);
        sleep_ms(100);
        for pid in self.server_pids() {
            signal(pid, libc::SIGKILL);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn spawn(&mut self, argv: &[String], cwd: &Path) -> Res<(Session, Call)> {
        self.n += 1;
        let id = format!("{}-{}", self.token, self.n);
        let cwd_s = cwd.display().to_string();
        let mut args = vec![
            "new-session",
            "-d",
            "-s",
            &id,
            "-x",
            "120",
            "-y",
            "40",
            "-c",
            &cwd_s,
            "--",
        ];
        args.extend(argv.iter().map(String::as_str));
        let out = expect_ok("tmux new-session", self.run(&args))?;
        Ok((
            Session {
                id,
                cwd: cwd.to_owned(),
            },
            Call::from(&out),
        ))
    }

    fn paste(&mut self, s: &Session, text: &str) -> Res<Call> {
        let out = self
            .tmux(&[
                "load-buffer",
                "-b",
                "tb",
                "-",
                ";",
                "paste-buffer",
                "-p",
                "-d",
                "-b",
                "tb",
                "-t",
                &s.id,
            ])
            .stdin(text.as_bytes())
            .run();
        Ok(Call::from(&expect_ok("tmux paste-buffer", out)?))
    }

    fn submit(&mut self, s: &Session) -> Res<Call> {
        let out = self.run(&["send-keys", "-t", &s.id, "Enter"]);
        Ok(Call::from(&expect_ok("tmux send-keys Enter", out)?))
    }

    fn send(&mut self, s: &Session, text: &str) -> Res<Call> {
        let out = self.run(&[
            "send-keys",
            "-t",
            &s.id,
            "-l",
            "--",
            text,
            ";",
            "send-keys",
            "-t",
            &s.id,
            "Enter",
        ]);
        Ok(Call::from(&expect_ok("tmux send-keys", out)?))
    }

    fn read_screen(&mut self, s: &Session) -> Res<(String, Call)> {
        let out = expect_ok(
            "tmux capture-pane",
            self.run(&["capture-pane", "-p", "-t", &s.id]),
        )?;
        Ok((out.text(), Call::from(&out)))
    }

    fn read_history(&mut self, s: &Session) -> Res<(String, Call)> {
        let out = expect_ok(
            "tmux capture-pane -S -",
            self.run(&["capture-pane", "-p", "-S", "-", "-t", &s.id]),
        )?;
        Ok((out.text(), Call::from(&out)))
    }

    fn wait_idle(&mut self, _s: &Session, _timeout: Duration) -> Res<(Waited, Call)> {
        unsupported(
            "tmux has no notion of a program being idle; `wait-for` is a named channel the program itself must \
             signal, and monitor-silence is a status-line alert, not something a CLI call can wait on",
        )
    }

    fn kill(&mut self, s: &Session) -> Res<()> {
        expect_ok(
            "tmux kill-session",
            self.run(&["kill-session", "-t", &s.id]),
        )?;
        Ok(())
    }

    fn attach_argv(&self, s: &Session) -> Res<Vec<String>> {
        Ok(self.tmux(&["attach-session", "-t", &s.id]).argv)
    }

    fn runtime_pids(&mut self) -> Vec<i32> {
        self.server_pids()
    }
    fn attribution(&self) -> String {
        "the one process whose command starts with `tmux`, names our socket and has ppid 1 (the server)".to_owned()
    }

    fn bounce(&mut self, how: Bounce) -> Res<String> {
        match how {
            Bounce::Graceful => unsupported(
                "tmux cannot restart its server and keep sessions: the server owns the ptys, and kill-server ends \
                 every program",
            ),
            Bounce::Kill => {
                let pids = self.server_pids();
                for &p in &pids {
                    signal(p, libc::SIGKILL);
                }
                sleep_ms(300);
                let started = self.run(&["start-server"]);
                let ls = self.run(&["list-sessions"]);
                Ok(format!(
                    "SIGKILL to server {pids:?}; `start-server` -> {}; `list-sessions` -> {}",
                    started.describe(),
                    ls.describe()
                ))
            }
        }
    }
}
