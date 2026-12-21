//! hc (herdr-core): a core process, holders that keep the ptys, and a CLI that talks to the core.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::runtime::{Bounce, Call, Fail, Res, Runtime, Session, Waited, expect_ok, unsupported};
use crate::util::{Cmd, Out, alive, ps, signal, sleep_ms};

pub struct Hc {
    dir: PathBuf,
    /// Every core and holder pid this adapter was ever told about, so teardown can make sure of them.
    seen: Vec<i32>,
}

impl Hc {
    pub fn new(dir: PathBuf) -> Self {
        Hc {
            dir,
            seen: Vec::new(),
        }
    }
    fn sock(&self) -> PathBuf {
        self.dir.join("c.sock")
    }
    fn hc(&self, args: &[&str]) -> Cmd {
        let mut argv = vec!["hc".to_owned()];
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        Cmd::new(&argv).envs(&self.env())
    }
    fn run(&self, args: &[&str]) -> Out {
        self.hc(args).run()
    }
    fn status(&mut self) -> Option<(i32, Vec<i32>)> {
        let out = self.run(&["server", "status", "--json"]);
        let v: Value = serde_json::from_slice(&out.stdout).ok()?;
        let core = v.get("pid")?.as_i64()? as i32;
        let holders: Vec<i32> = v
            .get("holders")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|h| h.get("pid")?.as_i64())
                    .map(|p| p as i32)
                    .collect()
            })
            .unwrap_or_default();
        for p in std::iter::once(core).chain(holders.iter().copied()) {
            if !self.seen.contains(&p) {
                self.seen.push(p);
            }
        }
        Some((core, holders))
    }
    fn waited(out: &Out) -> Waited {
        let text = out.text().trim().to_owned();
        if out.timed_out() {
            return Waited::TimedOut("still waiting at the harness deadline; killed".to_owned());
        }
        // `wait` prints the outcome itself; `send --wait` nests it under "wait".
        let reason = serde_json::from_str::<Value>(&text).ok().and_then(|v| {
            let own = v.get("reason").and_then(Value::as_str);
            let nested = v
                .get("wait")
                .and_then(|w| w.get("reason"))
                .and_then(Value::as_str);
            own.or(nested).map(str::to_owned)
        });
        match reason.as_deref() {
            Some("timeout") => Waited::TimedOut(text),
            _ if out.ok() => Waited::Idle(text),
            _ => Waited::TimedOut(out.describe()),
        }
    }
}

impl Runtime for Hc {
    fn name(&self) -> &'static str {
        "hc"
    }
    fn isolation(&self) -> String {
        "own core: HC_SESSION and HC_SOCKET of its own under <work>/hc, XDG_STATE_HOME and XDG_CONFIG_HOME under \
         <work>/hc (empty config, so defaults). Not isolated: on macOS the core is started through a launchd job \
         and leaves a /tmp/hc-launchd-* folder outside the work folder"
            .to_owned()
    }
    fn idioms(&self) -> String {
        "spawn = `hc run --bg --no-parent`; send = `hc send T TEXT`; submit = `hc keys T enter`; read = `hc read T` \
         (`--lines 200000` for history); wait = `hc wait T`; send+wait = `hc send --wait`"
            .to_owned()
    }
    fn env(&self) -> BTreeMap<String, String> {
        let d = |s: &str| self.dir.join(s).display().to_string();
        BTreeMap::from([
            ("HC_SESSION".to_owned(), "tarae-bench".to_owned()),
            ("HC_SOCKET".to_owned(), self.sock().display().to_string()),
            ("XDG_STATE_HOME".to_owned(), d("state")),
            ("XDG_CONFIG_HOME".to_owned(), d("config")),
        ])
    }

    fn setup(&mut self) -> Res<()> {
        for sub in ["state", "config"] {
            std::fs::create_dir_all(self.dir.join(sub)).map_err(|e| Fail::Error(e.to_string()))?;
        }
        // Holders listen beside the core on `c.holder.<8 hex>.sock`, the longest name hc makes here.
        super::check_socket_len(&self.dir.join("c.holder.00000000.sock"))?;
        expect_ok("hc server start", self.run(&["server", "start"]))?;
        if self.status().is_none() {
            return Err(Fail::Error(
                "hc server status gave no pid after start".to_owned(),
            ));
        }
        Ok(())
    }

    fn teardown(&mut self) {
        // This core is ours alone, so every terminal on it is one we made.
        let ls = self.run(&["ls", "--all", "--json"]);
        if let Ok(v) = serde_json::from_slice::<Value>(&ls.stdout) {
            for t in v
                .get("terminals")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(a) = t.get("address").and_then(Value::as_str) {
                    let _ = self.run(&["kill", a]);
                    let _ = self.run(&["rm", a]);
                }
            }
        }
        let _ = self.status();
        let _ = self.run(&["server", "stop"]);
        sleep_ms(300);
        let dir = self.dir.display().to_string();
        let procs = ps();
        for &pid in &self.seen {
            // A pid can be reused; the holder names our socket on its command line and the core was started
            // with --hc-launchd, so anything else at that number is left alone.
            let ours = procs.iter().any(|p| {
                p.pid == pid && (p.command.contains(&dir) || p.command.contains("--hc-launchd"))
            });
            if ours && alive(pid) {
                signal(pid, libc::SIGKILL);
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn spawn(&mut self, argv: &[String], cwd: &Path) -> Res<(Session, Call)> {
        let cwd_s = cwd.display().to_string();
        let mut args = vec![
            "run",
            "--bg",
            "--no-parent",
            "--json",
            "--cwd",
            &cwd_s,
            "--",
        ];
        args.extend(argv.iter().map(String::as_str));
        let out = expect_ok("hc run --bg", self.run(&args))?;
        let v: Value =
            serde_json::from_slice(&out.stdout).map_err(|e| Fail::Error(format!("hc run: {e}")))?;
        let id = v
            .get("address")
            .and_then(Value::as_str)
            .ok_or_else(|| Fail::Error(format!("hc run printed no address: {}", out.text())))?
            .to_owned();
        Ok((
            Session {
                id,
                cwd: cwd.to_owned(),
            },
            Call::from(&out),
        ))
    }

    fn paste(&mut self, _s: &Session, _text: &str) -> Res<Call> {
        unsupported(
            "`hc send` always presses Enter after the paste, and `hc keys` takes key names, not text",
        )
    }

    fn submit(&mut self, s: &Session) -> Res<Call> {
        Ok(Call::from(&expect_ok(
            "hc keys enter",
            self.run(&["keys", &s.id, "enter"]),
        )?))
    }

    fn send(&mut self, s: &Session, text: &str) -> Res<Call> {
        Ok(Call::from(&expect_ok(
            "hc send",
            self.run(&["send", "--json", &s.id, text]),
        )?))
    }

    fn read_screen(&mut self, s: &Session) -> Res<(String, Call)> {
        let out = expect_ok("hc read", self.run(&["read", &s.id]))?;
        Ok((out.text(), Call::from(&out)))
    }

    fn read_history(&mut self, s: &Session) -> Res<(String, Call)> {
        let out = expect_ok(
            "hc read --lines",
            self.run(&["read", "--lines", "200000", &s.id]),
        )?;
        Ok((out.text(), Call::from(&out)))
    }

    fn wait_idle(&mut self, s: &Session, timeout: Duration) -> Res<(Waited, Call)> {
        let secs = timeout.as_secs().max(1).to_string();
        // hc gives up on its own at --timeout; the harness deadline sits a little after, so hc's own answer
        // is what gets recorded when it has one.
        let out = self
            .hc(&["wait", "--json", "--timeout", &secs, &s.id])
            .timeout(timeout + Duration::from_secs(3))
            .run();
        Ok((Self::waited(&out), Call::from(&out)))
    }

    fn send_wait(&mut self, s: &Session, text: &str, timeout: Duration) -> Res<(Waited, Call)> {
        let secs = timeout.as_secs().max(1).to_string();
        let out = self
            .hc(&["send", "--json", "--wait", "--timeout", &secs, &s.id, text])
            .timeout(timeout + Duration::from_secs(3))
            .run();
        Ok((Self::waited(&out), Call::from(&out)))
    }

    fn kill(&mut self, s: &Session) -> Res<()> {
        let killed = self.run(&["kill", &s.id]);
        let _ = self.run(&["rm", &s.id]);
        expect_ok("hc kill", killed)?;
        Ok(())
    }

    fn attach_argv(&self, s: &Session) -> Res<Vec<String>> {
        Ok(vec!["hc".to_owned(), "attach".to_owned(), s.id.clone()])
    }

    fn runtime_pids(&mut self) -> Vec<i32> {
        match self.status() {
            Some((core, holders)) => std::iter::once(core).chain(holders).collect(),
            None => Vec::new(),
        }
    }
    fn attribution(&self) -> String {
        "the core pid and every holder pid that `hc server status --json` reports for our isolated core".to_owned()
    }

    fn bounce(&mut self, how: Bounce) -> Res<String> {
        let before = self.status();
        match how {
            Bounce::Graceful => {
                let out = self
                    .hc(&["server", "restart"])
                    .timeout(Duration::from_secs(30))
                    .run();
                let after = self.status();
                Ok(format!(
                    "`hc server restart` -> {}; core/holders before {before:?}, after {after:?}",
                    out.describe()
                ))
            }
            Bounce::Kill => {
                let Some((core, _)) = before else {
                    return Err(Fail::Error("no core pid to kill".to_owned()));
                };
                signal(core, libc::SIGKILL);
                sleep_ms(300);
                let out = self
                    .hc(&["server", "start"])
                    .timeout(Duration::from_secs(30))
                    .run();
                let after = self.status();
                Ok(format!(
                    "SIGKILL to core {core}; `hc server start` -> {}; core/holders before {before:?}, after {after:?}",
                    out.describe()
                ))
            }
        }
    }
}
