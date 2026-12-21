//! abduco: one small process per session that holds the pty; you can create, attach, and nothing else.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::runtime::{Bounce, Call, Fail, Res, Runtime, Session, Waited, expect_ok, unsupported};
use crate::util::{Cmd, ps, signal, sleep_ms};

pub struct Abduco {
    dir: PathBuf,
    token: String,
    n: u32,
}

const NO_INPUT: &str = "abduco has no command that types into a session; input exists only through an attached client's terminal";
const NO_READ: &str = "abduco keeps no screen; it relays bytes to whoever is attached";

impl Abduco {
    pub fn new(dir: PathBuf, token: &str) -> Self {
        Abduco {
            dir,
            token: token.to_owned(),
            n: 0,
        }
    }
    /// abduco joins the directory it runs in and the name it is given, and that whole string has to fit a
    /// socket name (about a hundred bytes). So it always runs in its own folder with a `./name`.
    fn rel(id: &str) -> String {
        format!("./{id}")
    }
    fn holders(&self, only: Option<&str>) -> Vec<i32> {
        ps().iter()
            .filter(|p| p.command.starts_with("abduco -n ") && p.command.contains(&self.token))
            .filter(|p| {
                only.is_none_or(|id| {
                    p.command
                        .split_whitespace()
                        .nth(2)
                        .is_some_and(|a| a.ends_with(id))
                })
            })
            .map(|p| p.pid)
            .collect()
    }
}

impl Runtime for Abduco {
    fn name(&self) -> &'static str {
        "abduco"
    }
    fn isolation(&self) -> String {
        "sessions are sockets under <work>/ab, named `./NAME` from that folder so abduco never looks in \
         ~/.abduco; holders are found in the process list by the run token in the name"
            .to_owned()
    }
    fn idioms(&self) -> String {
        "spawn = `abduco -n ./NAME sh -c 'cd DIR && exec CMD...'` (the shell is the harness's, to set the \
         directory: one more exec than the other rows); no input, read or wait from the CLI; kill = SIGTERM to the holder \
         (abduco has no kill command)"
            .to_owned()
    }
    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn setup(&mut self) -> Res<()> {
        std::fs::create_dir_all(&self.dir).map_err(|e| Fail::Error(e.to_string()))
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
        // Running in abduco's folder means the program's own directory has to be set by a shell in between:
        // one extra exec that the other tools' spawn numbers do not carry.
        let mut a: Vec<String> = [
            "abduco",
            "-n",
            &Self::rel(&id),
            "sh",
            "-c",
            "cd \"$0\" && exec \"$@\"",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        a.push(cwd.display().to_string());
        a.extend(argv.iter().cloned());
        let out = expect_ok("abduco -n", Cmd::new(&a).cwd(&self.dir).run())?;
        Ok((
            Session {
                id,
                // Where attach has to run from, since the name is relative to it.
                cwd: self.dir.clone(),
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
        unsupported("abduco knows only whether the command has exited")
    }

    fn kill(&mut self, s: &Session) -> Res<()> {
        let pids = self.holders(Some(&s.id));
        if pids.is_empty() {
            return Err(Fail::Error(format!("no abduco holder found for {}", s.id)));
        }
        for p in pids {
            signal(p, libc::SIGTERM);
        }
        Ok(())
    }

    fn attach_argv(&self, s: &Session) -> Res<Vec<String>> {
        Ok(vec!["abduco".to_owned(), "-a".to_owned(), Self::rel(&s.id)])
    }

    fn runtime_pids(&mut self) -> Vec<i32> {
        self.holders(None)
    }
    fn attribution(&self) -> String {
        "every `abduco -n <path with our run token>` process: one holder per session, no server"
            .to_owned()
    }

    fn bounce(&mut self, how: Bounce) -> Res<String> {
        match how {
            Bounce::Graceful => {
                unsupported("abduco has no server; each session is its own holder process")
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
