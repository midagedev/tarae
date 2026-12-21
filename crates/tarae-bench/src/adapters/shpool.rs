//! shpool: a daemon that keeps shells (or one command) alive between attaches. Persistence only: its CLI can
//! create, list and kill, and everything else happens through an attached terminal.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Duration;

use crate::runtime::{Bounce, Call, Fail, Res, Runtime, Session, Waited, expect_ok, unsupported};
use crate::util::{Cmd, Out, signal, sleep_ms, wait_for};

pub struct Shpool {
    dir: PathBuf,
    token: String,
    n: u32,
    daemon: Option<Child>,
}

const NO_INPUT: &str = "shpool's CLI cannot type into a session; input exists only through an attached client's terminal";
const NO_READ: &str =
    "shpool's CLI cannot print a session's screen; it is only replayed to a client on attach";

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl Shpool {
    pub fn new(dir: PathBuf, token: &str) -> Self {
        Shpool {
            dir,
            token: token.to_owned(),
            n: 0,
            daemon: None,
        }
    }
    fn sock(&self) -> String {
        self.dir.join("s.sock").display().to_string()
    }
    fn conf(&self) -> String {
        self.dir.join("config.toml").display().to_string()
    }
    fn sp(&self, args: &[&str]) -> Cmd {
        // -D: a client must never start a daemon of its own behind the harness's back.
        let mut argv = vec![
            "shpool".to_owned(),
            "-s".to_owned(),
            self.sock(),
            "-c".to_owned(),
            self.conf(),
            "-D".to_owned(),
        ];
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        Cmd::new(&argv)
    }
    fn run(&self, args: &[&str]) -> Out {
        self.sp(args).run()
    }
    fn start_daemon(&mut self) -> Res<()> {
        let log = std::fs::File::create(self.dir.join("daemon.log"))
            .map_err(|e| Fail::Error(e.to_string()))?;
        let err = log.try_clone().map_err(|e| Fail::Error(e.to_string()))?;
        let mut c =
            Cmd::new(&["shpool", "-s", &self.sock(), "-c", &self.conf(), "daemon"]).command();
        c.stdin(Stdio::null()).stdout(log).stderr(err);
        self.daemon = Some(
            c.spawn()
                .map_err(|e| Fail::Error(format!("shpool daemon: {e}")))?,
        );
        let sock = self.dir.join("s.sock");
        wait_for(Duration::from_secs(5), || sock.exists().then_some(()))
            .ok_or_else(|| Fail::Error("shpool daemon made no socket within 5s".to_owned()))?;
        Ok(())
    }
}

impl Runtime for Shpool {
    fn name(&self) -> &'static str {
        "shpool"
    }
    fn isolation(&self) -> String {
        "own daemon started by the harness on `-s <work>/sp/s.sock -c <work>/sp/config.toml`; clients run with -D \
         so none can start another daemon"
            .to_owned()
    }
    fn idioms(&self) -> String {
        "spawn = `shpool attach -b -c CMD NAME`; no input, read or wait from the CLI".to_owned()
    }
    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn setup(&mut self) -> Res<()> {
        std::fs::create_dir_all(&self.dir).map_err(|e| Fail::Error(e.to_string()))?;
        super::check_socket_len(&self.dir.join("s.sock"))?;
        std::fs::write(self.conf(), "prompt_prefix = \"\"\n")
            .map_err(|e| Fail::Error(e.to_string()))?;
        self.start_daemon()
    }

    fn teardown(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            signal(d.id() as i32, libc::SIGTERM);
            sleep_ms(200);
            let _ = d.kill();
            let _ = d.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn spawn(&mut self, argv: &[String], cwd: &Path) -> Res<(Session, Call)> {
        self.n += 1;
        let id = format!("{}-{}", self.token, self.n);
        let line = argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");
        let cwd_s = cwd.display().to_string();
        let out = expect_ok(
            "shpool attach -b",
            self.run(&["attach", "-b", "-d", &cwd_s, "-c", &line, &id]),
        )?;
        Ok((
            Session {
                id,
                cwd: cwd.to_owned(),
            },
            Call::from(&out),
        ))
    }

    fn paste(&mut self, _s: &Session, _text: &str) -> Res<Call> {
        unsupported(NO_INPUT)
    }
    fn submit(&mut self, _s: &Session) -> Res<Call> {
        unsupported(NO_INPUT)
    }
    fn send(&mut self, _s: &Session, _text: &str) -> Res<Call> {
        unsupported(NO_INPUT)
    }
    fn read_screen(&mut self, _s: &Session) -> Res<(String, Call)> {
        unsupported(NO_READ)
    }
    fn read_history(&mut self, _s: &Session) -> Res<(String, Call)> {
        unsupported(NO_READ)
    }
    fn wait_idle(&mut self, _s: &Session, _timeout: Duration) -> Res<(Waited, Call)> {
        unsupported("shpool knows whether a client is attached, not whether the program is busy")
    }

    fn kill(&mut self, s: &Session) -> Res<()> {
        expect_ok("shpool kill", self.run(&["kill", &s.id]))?;
        Ok(())
    }

    fn attach_argv(&self, s: &Session) -> Res<Vec<String>> {
        Ok(self.sp(&["attach", &s.id]).argv)
    }

    fn runtime_pids(&mut self) -> Vec<i32> {
        self.daemon.iter().map(|d| d.id() as i32).collect()
    }
    fn attribution(&self) -> String {
        "the daemon process the harness started (sessions are threads inside it)".to_owned()
    }

    fn bounce(&mut self, how: Bounce) -> Res<String> {
        match how {
            Bounce::Graceful => {
                unsupported("shpool has no restart that keeps sessions; the daemon owns the ptys")
            }
            Bounce::Kill => {
                let Some(mut d) = self.daemon.take() else {
                    return Err(Fail::Error("no daemon to kill".to_owned()));
                };
                let pid = d.id();
                let _ = d.kill();
                let _ = d.wait();
                sleep_ms(300);
                let _ = std::fs::remove_file(self.dir.join("s.sock"));
                self.start_daemon()?;
                let ls = self.run(&["list"]);
                Ok(format!(
                    "SIGKILL to daemon {pid}; daemon started again; `shpool list` -> {}",
                    ls.describe()
                ))
            }
        }
    }
}
