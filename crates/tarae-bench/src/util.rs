//! Running a tool's CLI with a deadline, and asking the system about processes.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Wall clock in unix nanoseconds: the only clock shared with the probe, which runs in another process.
pub fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

pub fn ms(ns: i128) -> f64 {
    ns as f64 / 1e6
}

pub fn sleep_ms(n: u64) {
    std::thread::sleep(Duration::from_millis(n));
}

/// Variables that would point a tool at the owner's own instance, or make it believe it runs inside one.
const SCRUB: &[&str] = &[
    "TMUX",
    "TMUX_PANE",
    "ZELLIJ",
    "ZELLIJ_SESSION_NAME",
    "ZELLIJ_PANE_ID",
    "HC_TERMINAL_ID",
    "HC_TERMINAL_SOCKET",
    "HC_SESSION",
    "HC_SOCKET",
    "SHPOOL_SESSION_NAME",
    "ABDUCO_SOCKET_DIR",
    "ABDUCO_CMD",
];

pub struct Cmd {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    pub stdin: Option<Vec<u8>>,
    pub timeout: Duration,
}

pub struct Out {
    /// `None` when the deadline killed it.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
    /// Monotonic, from just before the fork to the exit being observed.
    pub elapsed: Duration,
    /// Wall clock just before the fork, comparable with probe stamps.
    pub invoked_ns: u128,
    pub returned_ns: u128,
}

impl Out {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
    pub fn timed_out(&self) -> bool {
        self.code.is_none()
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    /// One line saying how it ended, for failure lists.
    pub fn describe(&self) -> String {
        let how = match self.code {
            Some(c) => format!("exit {c}"),
            None => "killed at the deadline".to_owned(),
        };
        let err = self.stderr.trim();
        let out = String::from_utf8_lossy(&self.stdout);
        let said = if err.is_empty() { out.trim() } else { err };
        let said: String = said.chars().take(200).collect();
        format!("{how}: {}", said.replace('\n', " | "))
    }
}

impl Cmd {
    pub fn new<S: AsRef<str>>(argv: &[S]) -> Cmd {
        Cmd {
            argv: argv.iter().map(|s| s.as_ref().to_owned()).collect(),
            env: BTreeMap::new(),
            cwd: None,
            stdin: None,
            timeout: Duration::from_secs(20),
        }
    }
    pub fn envs(mut self, env: &BTreeMap<String, String>) -> Cmd {
        self.env.extend(env.clone());
        self
    }
    pub fn cwd(mut self, dir: &Path) -> Cmd {
        self.cwd = Some(dir.to_owned());
        self
    }
    pub fn stdin(mut self, bytes: &[u8]) -> Cmd {
        self.stdin = Some(bytes.to_vec());
        self
    }
    pub fn timeout(mut self, t: Duration) -> Cmd {
        self.timeout = t;
        self
    }

    pub fn command(&self) -> Command {
        let mut c = Command::new(&self.argv[0]);
        c.args(&self.argv[1..]);
        for k in SCRUB {
            c.env_remove(k);
        }
        c.envs(&self.env);
        if let Some(d) = &self.cwd {
            c.current_dir(d);
        }
        c
    }

    /// Runs it to the end or to the deadline, whichever comes first. A CLI that never returns is an outcome the
    /// scenarios record, so nothing here may block for longer than `timeout`.
    pub fn run(&self) -> Out {
        let mut c = self.command();
        c.stdin(if self.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let invoked_ns = now_ns();
        let t0 = Instant::now();
        let mut child = match c.spawn() {
            Ok(c) => c,
            Err(e) => {
                return Out {
                    code: Some(127),
                    stdout: Vec::new(),
                    stderr: format!("{}: {e}", self.argv[0]),
                    elapsed: t0.elapsed(),
                    invoked_ns,
                    returned_ns: now_ns(),
                };
            }
        };
        let pid = child.id() as libc::pid_t;
        if let (Some(bytes), Some(mut si)) = (self.stdin.clone(), child.stdin.take()) {
            std::thread::spawn(move || {
                let _ = si.write_all(&bytes);
            });
        }
        // Readers on their own threads: a tool that prints a hundred thousand lines must not stall on a full pipe.
        let mut so = child.stdout.take();
        let mut se = child.stderr.take();
        let out_t = std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(s) = so.as_mut() {
                let _ = s.read_to_end(&mut v);
            }
            v
        });
        let err_t = std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(s) = se.as_mut() {
                let _ = s.read_to_end(&mut v);
            }
            v
        });
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let st = child.wait();
            let _ = tx.send((st, Instant::now(), now_ns()));
        });
        let (code, done, returned_ns) = match rx.recv_timeout(self.timeout) {
            Ok((st, at, ns)) => (st.ok().map(|s| s.code().unwrap_or(-1)), at, ns),
            Err(_) => {
                // SAFETY: pid is the child this call started and has not reaped yet.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                let _ = rx.recv_timeout(Duration::from_secs(2));
                (None, Instant::now(), now_ns())
            }
        };
        // A daemonised grandchild can hold the pipes open long after the CLI is gone; the readers are left to it
        // rather than joined forever.
        let stdout = join_for(out_t, Duration::from_millis(300));
        let stderr = join_for(err_t, Duration::from_millis(300));
        Out {
            code,
            stdout,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            elapsed: done - t0,
            invoked_ns,
            returned_ns,
        }
    }
}

fn join_for(h: std::thread::JoinHandle<Vec<u8>>, limit: Duration) -> Vec<u8> {
    let end = Instant::now() + limit;
    while !h.is_finished() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
    }
    if h.is_finished() {
        h.join().unwrap_or_default()
    } else {
        Vec::new()
    }
}

pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub rss_kb: u64,
    pub command: String,
}

/// Every process of this user's view, with resident size as `ps` reports it (kilobytes).
pub fn ps() -> Vec<Proc> {
    let out = Cmd::new(&["ps", "-axo", "pid=,ppid=,rss=,command="]).run();
    out.text()
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let pid = it.next()?.parse().ok()?;
            let ppid = it.next()?.parse().ok()?;
            let rss_kb = it.next()?.parse().ok()?;
            let command = it.collect::<Vec<_>>().join(" ");
            Some(Proc {
                pid,
                ppid,
                rss_kb,
                command,
            })
        })
        .collect()
}

pub fn rss_kb(pids: &[i32]) -> u64 {
    if pids.is_empty() {
        return 0;
    }
    ps().iter()
        .filter(|p| pids.contains(&p.pid))
        .map(|p| p.rss_kb)
        .sum()
}

pub fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

pub fn signal(pid: i32, sig: libc::c_int) {
    if pid > 1 {
        // SAFETY: the callers pass only pids they started or matched by a path inside the harness's own folder.
        unsafe { libc::kill(pid, sig) };
    }
}

/// Polls `f` until it yields or the time is up. Only used to *notice* things; the stamps come from the probe.
pub fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The full path of a program on PATH. Some runtimes start programs with a PATH of their own, and a bare name
/// that works in one row would then fail in another.
pub fn which(name: &str) -> String {
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
        .map_or_else(|| name.to_owned(), |p| p.display().to_string())
}

/// Shows bytes the way the probe log does, so evidence lines read the same everywhere.
pub fn escape(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes {
        match b {
            b'\\' => s.push_str("\\\\"),
            0x20..=0x7e => s.push(b as char),
            _ => s.push_str(&format!("\\x{b:02x}")),
        }
    }
    s
}

pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Text with the escape sequences taken out (CSI and OSC), so a search is not defeated by a colour change
/// between two letters.
pub fn plain(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        match bytes.get(i + 1) {
            Some(b'[') => {
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                i += 1;
            }
            Some(b']') => {
                i += 2;
                while i < bytes.len() && bytes[i] != 0x07 && !bytes[i..].starts_with(b"\x1b\\") {
                    i += 1;
                }
                i += if bytes.get(i) == Some(&0x07) { 1 } else { 2 };
            }
            _ => i += 2,
        }
    }
    out
}

/// The processes below `pid`, as the words of their commands: what a "has children, so it is busy" rule sees.
pub fn descendants(pid: i32) -> Vec<String> {
    let all = ps();
    let mut found = Vec::new();
    let mut frontier = vec![pid];
    while let Some(parent) = frontier.pop() {
        for p in all.iter().filter(|p| p.ppid == parent) {
            frontier.push(p.pid);
            let name = p
                .command
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ");
            found.push(name);
        }
    }
    found.sort();
    found
}
