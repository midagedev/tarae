//! dtach: like abduco, one holder per session, plus `-p`, which copies stdin to the program verbatim.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::runtime::{Bounce, Call, Fail, Res, Runtime, Session, Waited, expect_ok, unsupported};
use crate::util::{Cmd, ps, signal, sleep_ms};

pub struct Dtach {
    dir: PathBuf,
    token: String,
    n: u32,
}

const NO_READ: &str = "dtach keeps no screen; it relays bytes to whoever is attached";

impl Dtach {
    pub fn new(dir: PathBuf, token: &str) -> Self {
        Dtach {
            dir,
            token: token.to_owned(),
            n: 0,
        }
    }
    fn sock(&self, id: &str) -> String {
        self.dir.join(id).display().to_string()
    }
    fn holders(&self, only: Option<&str>) -> Vec<i32> {
        let dir = self.dir.display().to_string();
        ps().iter()
            .filter(|p| p.command.starts_with("dtach -n ") && p.command.contains(&dir))
            .filter(|p| {
                only.is_none_or(|id| {
                    p.command.split_whitespace().nth(2) == Some(self.sock(id).as_str())
                })
            })
            .map(|p| p.pid)
            .collect()
    }
    fn push(&self, s: &Session, bytes: &[u8]) -> Res<Call> {
        let out = Cmd::new(&["dtach", "-p", &self.sock(&s.id)])
            .stdin(bytes)
            .run();
        Ok(Call::from(&expect_ok("dtach -p", out)?))
    }
}

impl Runtime for Dtach {
    fn name(&self) -> &'static str {
        "dtach"
    }
    fn isolation(&self) -> String {
        "sessions are sockets under <work>/dt given by absolute path; dtach has no shared state, and holders are \
         found in the process list by that path"
            .to_owned()
    }
    fn idioms(&self) -> String {
        "spawn = `dtach -n SOCK CMD...`; paste = TEXT on stdin of `dtach -p SOCK` (verbatim, no bracketing); submit \
         = `\\r` the same way; send = TEXT then `\\r` in one push; kill = SIGTERM to the holder"
            .to_owned()
    }
    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn setup(&mut self) -> Res<()> {
        std::fs::create_dir_all(&self.dir).map_err(|e| Fail::Error(e.to_string()))?;
        super::check_socket_len(&self.dir.join(format!("{}-0000", self.token)))
    }

    fn teardown(&mut self) {
        for pid in self.holders(None) {
            signal(pid, libc::SIGKILL);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn spawn(&mut self, argv: &[String], cwd: &Path) -> Res<(Session, Call)> {
        self.n += 1;
        let id = format!("{}-{}", self.token, self.n);
        let mut a = vec!["dtach".to_owned(), "-n".to_owned(), self.sock(&id)];
        a.extend(argv.iter().cloned());
        let out = expect_ok("dtach -n", Cmd::new(&a).cwd(cwd).run())?;
        Ok((
            Session {
                id,
                cwd: cwd.to_owned(),
            },
            Call::from(&out),
        ))
    }

    fn paste(&mut self, s: &Session, text: &str) -> Res<Call> {
        self.push(s, text.as_bytes())
    }
    fn submit(&mut self, s: &Session) -> Res<Call> {
        self.push(s, b"\r")
    }
    fn send(&mut self, s: &Session, text: &str) -> Res<Call> {
        self.push(s, format!("{text}\r").as_bytes())
    }
    fn read_screen(&mut self, _s: &Session) -> Res<(String, Call)> {
        unsupported(NO_READ)
    }
    fn read_history(&mut self, _s: &Session) -> Res<(String, Call)> {
        unsupported(NO_READ)
    }
    fn wait_idle(&mut self, _s: &Session, _timeout: Duration) -> Res<(Waited, Call)> {
        unsupported("dtach knows only whether the command has exited")
    }

    fn kill(&mut self, s: &Session) -> Res<()> {
        let pids = self.holders(Some(&s.id));
        if pids.is_empty() {
            return Err(Fail::Error(format!("no dtach holder found for {}", s.id)));
        }
        for p in pids {
            signal(p, libc::SIGTERM);
        }
        Ok(())
    }

    fn attach_argv(&self, s: &Session) -> Res<Vec<String>> {
        Ok(vec!["dtach".to_owned(), "-a".to_owned(), self.sock(&s.id)])
    }

    fn runtime_pids(&mut self) -> Vec<i32> {
        self.holders(None)
    }
    fn attribution(&self) -> String {
        "every `dtach -n <socket under our folder>` process: one holder per session, no server"
            .to_owned()
    }

    fn bounce(&mut self, how: Bounce) -> Res<String> {
        match how {
            Bounce::Graceful => {
                unsupported("dtach has no server; each session is its own holder process")
            }
            Bounce::Kill => {
                let pids = self.holders(None);
                for &p in &pids {
                    signal(p, libc::SIGKILL);
                }
                sleep_ms(300);
                Ok(format!(
                    "SIGKILL to the session's holder {pids:?}; there is nothing to start again"
                ))
            }
        }
    }
}
