//! tarae itself, driven the way the others are: through its command line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::runtime::{Bounce, Call, Fail, Res, Runtime, Session, Waited, expect_ok, unsupported};
use crate::util::{Cmd, Out, ps, signal, sleep_ms};

pub struct Tarae {
    dir: PathBuf,
    bin: String,
}

impl Tarae {
    pub fn new(dir: PathBuf) -> Self {
        // The binary under test is named, not found: a stale install on PATH must never be what gets measured.
        let bin = std::env::var("TARAE_BIN").unwrap_or_else(|_| "tarae".to_owned());
        Tarae { dir, bin }
    }
    fn cmd(&self, args: &[&str]) -> Cmd {
        let mut argv = vec![self.bin.clone()];
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        Cmd::new(&argv).envs(&self.env())
    }
    fn run(&self, args: &[&str]) -> Out {
        self.cmd(args).run()
    }
    fn daemon_pid(&self) -> Option<i32> {
        let out = self.run(&["daemon", "info"]);
        let v: Value = serde_json::from_slice(&out.stdout).ok()?;
        Some(v.get("pid")?.as_i64()? as i32)
    }
    fn sessions(&self) -> Vec<Value> {
        self.run(&["ls"])
            .text()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
    fn waited(out: &Out) -> Waited {
        let text = out.text().trim().to_owned();
        match out.code {
            Some(0) => Waited::Idle(text),
            Some(124) => Waited::TimedOut(text),
            _ => Waited::TimedOut(out.describe()),
        }
    }
}

impl Runtime for Tarae {
    fn name(&self) -> &'static str {
        "tarae"
    }
    fn isolation(&self) -> String {
        "own home: TARAE_HOME under <work>/tr, so its own daemon, socket and session records. Rings are POSIX \
         shared memory named after a hash of that home"
            .to_owned()
    }
    fn idioms(&self) -> String {
        "spawn = `tarae run --cwd DIR -- ARGV`; paste = `tarae paste S TEXT`; submit = `tarae keys S enter`; \
         send = `tarae send S TEXT`; read = `tarae read S` (`--history 200000` for history); wait = `tarae wait S`; \
         send+wait = `tarae send --wait S TEXT`; a line to a program without bracketed paste = `tarae send --raw S TEXT`"
            .to_owned()
    }
    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([("TARAE_HOME".to_owned(), self.dir.display().to_string())])
    }

    fn setup(&mut self) -> Res<()> {
        std::fs::create_dir_all(&self.dir).map_err(|e| Fail::Error(e.to_string()))?;
        super::check_socket_len(&self.dir.join("sessions/00000/k.sock"))?;
        // The first call starts the daemon; starting it is not what the scenarios measure.
        expect_ok("tarae daemon info", self.run(&["daemon", "info"]))?;
        Ok(())
    }

    fn teardown(&mut self) {
        for session in self.sessions() {
            if let Some(id) = session.get("id").and_then(Value::as_str) {
                let _ = self.run(&["rm", "--force", id]);
            }
        }
        let _ = self.run(&["daemon", "stop"]);
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn spawn(&mut self, argv: &[String], cwd: &Path) -> Res<(Session, Call)> {
        let cwd_s = cwd.display().to_string();
        let mut args = vec!["run", "--cwd", &cwd_s, "--"];
        args.extend(argv.iter().map(String::as_str));
        let out = expect_ok("tarae run", self.run(&args))?;
        let id = out.text().trim().to_owned();
        if id.is_empty() {
            return Err(Fail::Error("tarae run printed no id".to_owned()));
        }
        Ok((
            Session {
                id,
                cwd: cwd.to_owned(),
            },
            Call::from(&out),
        ))
    }

    fn paste(&mut self, s: &Session, text: &str) -> Res<Call> {
        Ok(Call::from(&expect_ok(
            "tarae paste",
            self.run(&["paste", &s.id, text]),
        )?))
    }

    fn submit(&mut self, s: &Session) -> Res<Call> {
        Ok(Call::from(&expect_ok(
            "tarae keys enter",
            self.run(&["keys", &s.id, "enter"]),
        )?))
    }

    fn send(&mut self, s: &Session, text: &str) -> Res<Call> {
        Ok(Call::from(&expect_ok(
            "tarae send",
            self.run(&["send", &s.id, text]),
        )?))
    }

    fn send_line(&mut self, s: &Session, text: &str) -> Res<Call> {
        // `send` refuses a program that never turned bracketed paste on; `--raw` is the stated way past that.
        Ok(Call::from(&expect_ok(
            "tarae send --raw",
            self.run(&["send", "--raw", &s.id, text]),
        )?))
    }

    fn read_screen(&mut self, s: &Session) -> Res<(String, Call)> {
        let out = expect_ok("tarae read", self.run(&["read", &s.id]))?;
        Ok((out.text(), Call::from(&out)))
    }

    fn read_history(&mut self, s: &Session) -> Res<(String, Call)> {
        let out = expect_ok(
            "tarae read --history",
            self.run(&["read", "--history", "200000", &s.id]),
        )?;
        Ok((out.text(), Call::from(&out)))
    }

    fn wait_idle(&mut self, s: &Session, timeout: Duration) -> Res<(Waited, Call)> {
        let ms = timeout.as_millis().to_string();
        let out = self
            .cmd(&["wait", "--timeout", &ms, &s.id])
            .timeout(timeout + Duration::from_secs(3))
            .run();
        Ok((Self::waited(&out), Call::from(&out)))
    }

    fn send_wait(&mut self, s: &Session, text: &str, timeout: Duration) -> Res<(Waited, Call)> {
        let ms = timeout.as_millis().to_string();
        let out = self
            .cmd(&["send", "--wait", "--timeout", &ms, &s.id, text])
            .timeout(timeout + Duration::from_secs(3))
            .run();
        Ok((Self::waited(&out), Call::from(&out)))
    }

    fn kill(&mut self, s: &Session) -> Res<()> {
        expect_ok("tarae rm --force", self.run(&["rm", "--force", &s.id]))?;
        Ok(())
    }

    fn attach_argv(&self, _s: &Session) -> Res<Vec<String>> {
        unsupported(
            "no attach client yet: a caller holds no connection between calls, so there is no client to lose",
        )
    }

    fn runtime_pids(&mut self) -> Vec<i32> {
        let mut pids: Vec<i32> = self.daemon_pid().into_iter().collect();
        // A keeper is the parent of its session's program.
        let programs: Vec<i64> = self
            .sessions()
            .iter()
            .filter_map(|s| s.get("pid")?.as_i64())
            .collect();
        for p in ps() {
            if programs.contains(&i64::from(p.pid)) && !pids.contains(&p.ppid) {
                pids.push(p.ppid);
            }
        }
        pids
    }
    fn attribution(&self) -> String {
        "the daemon pid from `tarae daemon info`, and for every session `tarae ls` lists, the parent of its program \
         (the keeper)"
            .to_owned()
    }

    fn bounce(&mut self, how: Bounce) -> Res<String> {
        let before = self.daemon_pid();
        let did = match how {
            Bounce::Graceful => self.run(&["daemon", "stop"]).describe(),
            Bounce::Kill => {
                let Some(pid) = before else {
                    return Err(Fail::Error("no daemon pid to kill".to_owned()));
                };
                signal(pid, libc::SIGKILL);
                format!("SIGKILL to daemon {pid}")
            }
        };
        sleep_ms(300);
        // There is no start command to run: the next call of any kind starts a daemon.
        let after = self.daemon_pid();
        Ok(format!(
            "{did}; next call started a daemon; daemon before {before:?}, after {after:?}"
        ))
    }
}
