//! zellij. A session is created in the background from a layout file, then driven with `zellij action`.
//!
//! Two rows come out of this adapter. `zellij` is the detached session a calling program gets. `zellij+client`
//! is the same with the harness holding an attached client on a terminal of its own, because several actions
//! are defined in terms of "the focused pane of a client".

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::pty::PtyClient;
use crate::runtime::{Bounce, Call, Fail, Res, Runtime, Session, Waited, expect_ok, unsupported};
use crate::util::{Cmd, Out, ps, signal, sleep_ms, wait_for};

pub struct Zellij {
    dir: PathBuf,
    token: String,
    with_client: bool,
    n: u32,
    made: Vec<String>,
    clients: HashMap<String, PtyClient>,
}

fn kdl(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Zellij {
    pub fn new(dir: PathBuf, token: &str, with_client: bool) -> Self {
        Zellij {
            dir,
            token: token.to_owned(),
            with_client,
            n: 0,
            made: Vec::new(),
            clients: HashMap::new(),
        }
    }
    fn sockdir(&self) -> PathBuf {
        self.dir.join("s")
    }
    fn zj(&self, args: &[&str]) -> Cmd {
        let mut argv = vec!["zellij".to_owned()];
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        Cmd::new(&argv).envs(&self.env())
    }
    fn run(&self, args: &[&str]) -> Out {
        self.zj(args).run()
    }
    fn action(&self, s: &Session, args: &[&str]) -> Out {
        let mut a = vec!["--session", s.id.as_str(), "action"];
        a.extend(args);
        self.run(&a)
    }
    fn server_pids(&self) -> Vec<i32> {
        let needle = format!("--server {}", self.sockdir().display());
        ps().iter()
            .filter(|p| p.command.contains("zellij") && p.command.contains(&needle))
            .map(|p| p.pid)
            .collect()
    }
    fn dump(&mut self, s: &Session, full: bool) -> Res<(String, Call)> {
        let file = self.dir.join(format!("dump-{}.txt", s.id));
        let _ = std::fs::remove_file(&file);
        let file_s = file.display().to_string();
        let mut args = vec!["dump-screen", file_s.as_str()];
        if full {
            args.push("--full");
        }
        let out = expect_ok("zellij action dump-screen", self.action(s, &args))?;
        match std::fs::read(&file) {
            Ok(b) => Ok((String::from_utf8_lossy(&b).into_owned(), Call::from(&out))),
            Err(_) => Err(Fail::Error(
                "`zellij action dump-screen` exited 0 and wrote no file".to_owned(),
            )),
        }
    }
}

impl Runtime for Zellij {
    fn name(&self) -> &'static str {
        if self.with_client {
            "zellij+client"
        } else {
            "zellij"
        }
    }
    fn isolation(&self) -> String {
        "ZELLIJ_SOCKET_DIR and ZELLIJ_CONFIG_DIR under <work>/zj (session_serialization off), session names carry \
         the run token, and only `kill-session`/`delete-session` by name are used, never the -all- commands. Not \
         isolated: zellij's cache folder under ~/Library/Caches is shared with the owner's zellij, and \
         `zellij ls` lists the owner's resurrectable sessions next to ours"
            .to_owned()
    }
    fn idioms(&self) -> String {
        let base = "spawn = `zellij attach -b NAME options --default-layout FILE`; paste = `action write-chars \
                    TEXT` (zellij's CLI has no bracketed paste); submit = `action write 13`; send = those two \
                    calls; read = `action dump-screen FILE` (`--full` for history)";
        if self.with_client {
            format!(
                "{base}; plus a `zellij attach NAME` client held by the harness on its own pty, started in spawn"
            )
        } else {
            base.to_owned()
        }
    }
    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "ZELLIJ_SOCKET_DIR".to_owned(),
                self.sockdir().display().to_string(),
            ),
            (
                "ZELLIJ_CONFIG_DIR".to_owned(),
                self.dir.join("cfg").display().to_string(),
            ),
        ])
    }

    fn setup(&mut self) -> Res<()> {
        for sub in ["s", "cfg"] {
            std::fs::create_dir_all(self.dir.join(sub)).map_err(|e| Fail::Error(e.to_string()))?;
        }
        // <sockdir>/<version>/<session name>: allow for a version string and a name with a four-digit counter.
        super::check_socket_len(
            &self
                .sockdir()
                .join("0.00.0")
                .join(format!("{}-0000", self.token)),
        )?;
        // Serialization off so a session we kill does not linger in the shared cache as "resurrectable".
        std::fs::write(
            self.dir.join("cfg/config.kdl"),
            "session_serialization false\nshow_startup_tips false\nshow_release_notes false\n",
        )
        .map_err(|e| Fail::Error(e.to_string()))?;
        Ok(())
    }

    fn teardown(&mut self) {
        for (_, mut c) in self.clients.drain() {
            c.kill9();
        }
        for name in std::mem::take(&mut self.made) {
            let _ = self.run(&["kill-session", &name]);
            let _ = self.run(&["delete-session", "--force", &name]);
        }
        sleep_ms(100);
        for pid in self.server_pids() {
            signal(pid, libc::SIGKILL);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn spawn(&mut self, argv: &[String], cwd: &Path) -> Res<(Session, Call)> {
        self.n += 1;
        let id = format!("{}-{}", self.token, self.n);
        let layout = self.dir.join(format!("{id}.kdl"));
        let args = if argv.len() > 1 {
            format!(
                "        args {}\n",
                argv[1..]
                    .iter()
                    .map(|a| kdl(a))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        } else {
            String::new()
        };
        // close_on_exit: without it zellij keeps a finished command's pane and offers to run it again.
        let text = format!(
            "layout {{\n    pane command={} cwd={} close_on_exit=true {{\n{args}    }}\n}}\n",
            kdl(&argv[0]),
            kdl(&cwd.display().to_string())
        );
        std::fs::write(&layout, text).map_err(|e| Fail::Error(e.to_string()))?;
        let layout_s = layout.display().to_string();
        let out = expect_ok(
            "zellij attach -b",
            self.run(&[
                "attach",
                "-b",
                &id,
                "options",
                "--default-layout",
                &layout_s,
            ]),
        )?;
        self.made.push(id.clone());
        let mut call = Call::from(&out);
        let s = Session {
            id: id.clone(),
            cwd: cwd.to_owned(),
        };
        if self.with_client {
            let t = std::time::Instant::now();
            let argv = self.attach_argv(&s)?;
            let client = PtyClient::spawn(&argv, &self.env(), None)
                .map_err(|e| Fail::Error(e.to_string()))?;
            // The client is there once it has drawn; before that, actions still see a session with nobody in it.
            let drew = wait_for(Duration::from_secs(5), || {
                (client.drawn() > 0).then_some(())
            });
            self.clients.insert(id, client);
            if drew.is_none() {
                return Err(Fail::Error(
                    "the attached client drew nothing within 5s".to_owned(),
                ));
            }
            call.elapsed += t.elapsed();
            call.returned_ns = crate::util::now_ns();
        }
        Ok((s, call))
    }

    fn paste(&mut self, s: &Session, text: &str) -> Res<Call> {
        let out = expect_ok(
            "zellij action write-chars",
            self.action(s, &["write-chars", text]),
        )?;
        Ok(Call::from(&out))
    }

    fn submit(&mut self, s: &Session) -> Res<Call> {
        let out = expect_ok("zellij action write 13", self.action(s, &["write", "13"]))?;
        Ok(Call::from(&out))
    }

    fn send(&mut self, s: &Session, text: &str) -> Res<Call> {
        let a = self.paste(s, text)?;
        let b = self.submit(s)?;
        Ok(a.then(b))
    }

    fn read_screen(&mut self, s: &Session) -> Res<(String, Call)> {
        self.dump(s, false)
    }

    fn read_history(&mut self, s: &Session) -> Res<(String, Call)> {
        self.dump(s, true)
    }

    fn wait_idle(&mut self, _s: &Session, _timeout: Duration) -> Res<(Waited, Call)> {
        unsupported(
            "zellij's CLI has nothing that waits for a pane to go quiet or a command to finish",
        )
    }

    fn kill(&mut self, s: &Session) -> Res<()> {
        if let Some(mut c) = self.clients.remove(&s.id) {
            c.kill9();
        }
        let out = self.run(&["kill-session", &s.id]);
        let _ = self.run(&["delete-session", "--force", &s.id]);
        expect_ok("zellij kill-session", out)?;
        Ok(())
    }

    fn attach_argv(&self, s: &Session) -> Res<Vec<String>> {
        Ok(vec!["zellij".to_owned(), "attach".to_owned(), s.id.clone()])
    }

    fn runtime_pids(&mut self) -> Vec<i32> {
        let mut pids = self.server_pids();
        pids.extend(self.clients.values().map(PtyClient::pid));
        pids
    }
    fn attribution(&self) -> String {
        "every `zellij --server <our socket dir>/...` process (zellij runs one server per session), plus the \
         held client in the +client row"
            .to_owned()
    }

    fn bounce(&mut self, how: Bounce) -> Res<String> {
        match how {
            Bounce::Graceful => {
                unsupported("zellij has no server restart; each session is its own server process")
            }
            Bounce::Kill => {
                let pids = self.server_pids();
                for &p in &pids {
                    signal(p, libc::SIGKILL);
                }
                sleep_ms(300);
                let ls = self.run(&["list-sessions", "--no-formatting"]);
                let ours: Vec<String> = ls
                    .text()
                    .lines()
                    .filter(|l| l.contains(&self.token))
                    .map(str::to_owned)
                    .collect();
                Ok(format!(
                    "SIGKILL to the session's server {pids:?}; there is no separate server to start again; our \
                     sessions listed afterwards: {ours:?}"
                ))
            }
        }
    }
}
