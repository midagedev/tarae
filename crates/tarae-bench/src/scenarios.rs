//! The scenarios. Each takes a freshly set-up runtime, drives it as a calling program would, and reads the times
//! from the probe's log wherever the agent's side of the story matters.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Duration;

use crate::probelog::{Kind, Log, head_start, tail_exit};
use crate::pty::PtyClient;
use crate::report::{Metric, Report};
use crate::runtime::{Bounce, Call, Fail, Res, Runtime, Session, Waited};
use crate::util::{
    Cmd, alive, descendants, escape, find, ms, now_ns, plain, ps, rss_kb, signal, sleep_ms,
    wait_for, which,
};

pub const NAMES: &[&str] = &[
    "spawn",
    "send",
    "paste-no-submit",
    "premature-send",
    "turn-done",
    "read",
    "throughput",
    "memory",
    "survive",
];

const READY: &[u8] = b"\x1b[?2004h";
const PASTE_OPEN: &[u8] = b"\x1b[200~";
const PASTE_CLOSE: &[u8] = b"\x1b[201~";

/// The scripted model, held by a pipe: it serves until its stdin closes, so it cannot outlive the harness.
pub struct FakeModel {
    child: Child,
    pub url: String,
}

impl FakeModel {
    pub fn start(bin: &Path, kind: &str) -> Result<FakeModel, String> {
        let mut c = Cmd::new(&[
            bin.join("fake-model").display().to_string(),
            kind.to_owned(),
        ])
        .command();
        // Its last words go to a file: if it dies mid-run, that file is the only account of why.
        let err = std::fs::File::options()
            .create(true)
            .append(true)
            .open(std::env::temp_dir().join(format!("tarae-bench-fake-{}.err", std::process::id())))
            .map_or_else(|_| Stdio::null(), Stdio::from);
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(err);
        let mut child = c.spawn().map_err(|e| format!("fake-model: {e}"))?;
        let mut url = String::new();
        if let Some(out) = child.stdout.take() {
            BufReader::new(out)
                .read_line(&mut url)
                .map_err(|e| e.to_string())?;
        }
        let url = url.trim().to_owned();
        if !url.starts_with("http://127.0.0.1") {
            let _ = child.kill();
            return Err(format!(
                "fake-model printed {url:?} instead of a loopback URL"
            ));
        }
        Ok(FakeModel { child, url })
    }
    pub fn stop(mut self) {
        drop(self.child.stdin.take());
        sleep_ms(50);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
    /// Says how the server ended, if it has. Agents started after that would only draw a connection error, and
    /// every number taken from them would be about that error.
    pub fn ended(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.to_string()),
            _ => None,
        }
    }
}

pub struct Cx<'a> {
    /// The harness's own folder: logs, agent state, and each adapter's sockets.
    pub work: PathBuf,
    /// Where `probe` and `fake-model` were built.
    pub bin: PathBuf,
    /// `--iterations`, when given; otherwise each scenario's own default.
    pub iterations: Option<usize>,
    pub text_url: String,
    pub work_url: String,
    pub report: &'a mut Report,
    pub seq: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wrap {
    Plain,
    /// The agent starts a second late, the way a real one does behind a shell profile or a cold cache.
    SlowStart,
    /// The agent has a child that never exits, the way a real one has language servers and watchers.
    Helper,
}

struct Probed {
    session: Session,
    log: PathBuf,
    call: Call,
}

impl Cx<'_> {
    fn n(&self, default: usize) -> usize {
        self.iterations.unwrap_or(default).max(1)
    }

    fn next_log(&mut self, rt: &str, what: &str) -> PathBuf {
        self.seq += 1;
        let dir = self.work.join("logs");
        let _ = std::fs::create_dir_all(&dir);
        dir.join(format!("{}-{what}-{}.log", rt.replace('+', "_"), self.seq))
    }

    fn probe_argv(&self, log: &Path, full: bool, program: &[String]) -> Vec<String> {
        let mut v = vec![
            self.bin.join("probe").display().to_string(),
            "--log".to_owned(),
            log.display().to_string(),
        ];
        if full {
            v.push("--full".to_owned());
        }
        v.push("--".to_owned());
        v.extend(program.iter().cloned());
        v
    }

    fn agent_program(&mut self, url: &str, wrap: Wrap) -> (Vec<String>, PathBuf) {
        self.seq += 1;
        let dir = self.work.join("agents").join(self.seq.to_string());
        let _ = std::fs::create_dir_all(dir.join("work"));
        let _ = std::fs::create_dir_all(dir.join("state"));
        let tongs_bin = which("tongs");
        let tongs: Vec<String> = [
            tongs_bin.as_str(),
            "chat",
            "--endpoint",
            url,
            "--work",
            &dir.join("work").display().to_string(),
            "--state-dir",
            &dir.join("state").display().to_string(),
            "--no-mcp",
            "--no-skills",
            "--no-memory",
            "--mode",
            "all",
            "--allow-all",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let sh = |script: &str| {
            let mut v = vec![
                "sh".to_owned(),
                "-c".to_owned(),
                script.to_owned(),
                "sh".to_owned(),
            ];
            v.extend(tongs.iter().cloned());
            v
        };
        let program = match wrap {
            Wrap::Plain => tongs.clone(),
            Wrap::SlowStart => sh("sleep 1; exec \"$@\""),
            Wrap::Helper => sh(&format!("{} & exec \"$@\"", helper())),
        };
        (program, dir.join("work"))
    }

    fn spawn_agent(
        &mut self,
        rt: &mut dyn Runtime,
        what: &str,
        url: &str,
        wrap: Wrap,
    ) -> Res<Probed> {
        let log = self.next_log(rt.name(), what);
        let (program, cwd) = self.agent_program(url, wrap);
        let argv = self.probe_argv(&log, true, &program);
        let (session, call) = rt.spawn(&argv, &cwd)?;
        Ok(Probed { session, log, call })
    }

    fn spawn_program(
        &mut self,
        rt: &mut dyn Runtime,
        what: &str,
        full: bool,
        program: &[&str],
    ) -> Res<Probed> {
        let log = self.next_log(rt.name(), what);
        let program: Vec<String> = program.iter().map(|s| (*s).to_owned()).collect();
        let argv = self.probe_argv(&log, full, &program);
        let cwd = self.work.join("logs");
        let (session, call) = rt.spawn(&argv, &cwd)?;
        Ok(Probed { session, log, call })
    }
}

fn wait_ready(log: &Path, timeout: Duration) -> Option<u128> {
    wait_for(timeout, || Log::read(log).find(Kind::Out, READY, 0))
}

fn wait_answer(log: &Path, word: &str, after: u128, timeout: Duration) -> Option<(u128, u64)> {
    wait_for(timeout, || Log::read(log).new_answer(word, after))
}

fn since(a: u128, b: u128) -> f64 {
    ms(a as i128 - b as i128)
}

/// The helper child's command. The fraction is this harness's pid, so the process list can be searched for
/// helpers of this run and nobody else's `sleep`.
pub fn helper() -> String {
    format!("sleep 100000.{}", std::process::id())
}

/// Kills helpers this run left behind: the ones whose agent is gone (reparented to 1), or all of them.
pub fn sweep_helpers(all: bool) {
    let mine = helper();
    for q in ps()
        .iter()
        .filter(|q| q.command == mine && (all || q.ppid == 1))
    {
        signal(q.pid, libc::SIGKILL);
    }
}

/// Ends a session and, for the helper-child wrap, makes sure the helper went with it.
fn end(rt: &mut dyn Runtime, p: &Probed) {
    let agent_pid = Log::read(&p.log).events.first().map(|e| e.len as i32);
    let mine = helper();
    let helpers: Vec<i32> = match agent_pid {
        Some(pid) => ps()
            .iter()
            .filter(|q| q.ppid == pid && q.command == mine)
            .map(|q| q.pid)
            .collect(),
        None => Vec::new(),
    };
    let _ = rt.kill(&p.session);
    if !helpers.is_empty() {
        sleep_ms(200);
        let now = ps();
        for h in helpers {
            if now.iter().any(|q| q.pid == h && q.command == mine) {
                signal(h, libc::SIGKILL);
            }
        }
        sweep_helpers(false);
    }
}

// --- 1. spawn ---------------------------------------------------------------------------------------------------

pub fn spawn(rt: &mut dyn Runtime, cx: &mut Cx) {
    let (r, s) = (rt.name(), "spawn");
    let mut cli = Metric::new(r, s, "CLI returns", "ms");
    let mut start = Metric::new(r, s, "program started", "ms");
    let mut first = Metric::new(r, s, "first output byte", "ms");
    let mut ready = Metric::new(r, s, "ready for paste (2004h)", "ms");
    let mut wide = Metric::new(r, s, "agent drew at full width", "bool");
    let mut sizes: Vec<(String, usize)> = Vec::new();
    let mut queries: Vec<(String, usize)> = Vec::new();
    let url = cx.text_url.clone();
    let n = cx.n(20);
    for i in 0..=n {
        let warmup = i == 0;
        let p = match cx.spawn_agent(rt, s, &url, Wrap::Plain) {
            Ok(p) => p,
            Err(f) => {
                if cli.fail(&f) {
                    for m in [&mut start, &mut first, &mut ready, &mut wide] {
                        m.fail(&f);
                    }
                    break;
                }
                continue;
            }
        };
        let t0 = p.call.invoked_ns;
        let got = wait_ready(&p.log, Duration::from_secs(10));
        let log = Log::read(&p.log);
        if !warmup {
            cli.add(p.call.elapsed.as_secs_f64() * 1e3);
            match log.start() {
                Some(t) => start.add(since(t, t0)),
                None => start
                    .failures
                    .push("the program never started (no probe log)".to_owned()),
            }
            match log.first(Kind::Out, 0) {
                Some(e) => first.add(since(e.ns, t0)),
                None => first.failures.push("no output within 10s".to_owned()),
            }
            match got {
                Some(t) => ready.add(since(t, t0)),
                None => ready
                    .failures
                    .push("bracketed paste not enabled within 10s".to_owned()),
            }
            // The agent's banner drawn one letter per line means it was told its terminal has no width.
            sleep_ms(150);
            let log = Log::read(&p.log);
            let t_start = log.start().unwrap_or(0);
            let seen: Vec<String> = log
                .events
                .iter()
                .filter(|e| e.kind == Kind::Size)
                .map(|e| {
                    let rows = String::from_utf8_lossy(&e.data).into_owned();
                    format!("{}x{rows} at +{:.0} ms", e.len, since(e.ns, t_start))
                })
                .collect();
            let said = if seen.is_empty() {
                "none (the terminal the runtime gave had no size the probe could read)".to_owned()
            } else {
                seen.join(", ")
            };
            let narrow = find(&plain(&log.bytes(Kind::Out, 0)), b"t\r\nh\r\ne\r\n").is_some();
            // What the agent asked its terminal at start, and whether anything answered before it went on.
            let asked = log.first(Kind::Out, 0).map(|e| (e.ns, escape(&e.data)));
            if let (Some((t_ask, ask)), Some(t_ready)) = (asked, got) {
                let replies = escape(
                    &log.events
                        .iter()
                        .filter(|e| e.kind == Kind::In && e.ns <= t_ready)
                        .flat_map(|e| e.data.clone())
                        .collect::<Vec<u8>>(),
                );
                let waited = since(t_ready, t_ask);
                tally(
                    &mut queries,
                    format!(
                        "agent wrote {ask}; before 2004h the runtime answered {}; 2004h came {} after the query",
                        if replies.is_empty() {
                            "nothing".to_owned()
                        } else {
                            replies
                        },
                        if waited > 900.0 {
                            "about 1 s (the agent's own timeout)"
                        } else {
                            "under 0.9 s"
                        }
                    ),
                );
            }
            wide.yes_no(
                !narrow,
                &format!("drew one character per line; sizes the program was given: {said}"),
            );
            // Round the times so equal behaviours count together.
            let coarse: String = said.split(" at +").next().unwrap_or("").to_owned();
            tally(
                &mut sizes,
                format!(
                    "first size {coarse}; {} size events; full width: {}",
                    seen.len(),
                    !narrow
                ),
            );
        }
        end(rt, &p);
        sleep_ms(50);
    }
    for (shape, count) in sizes {
        cx.report.find(
            r,
            s,
            &format!("terminal size the agent was given (cols x rows), {count}x"),
            &shape,
        );
    }
    for (shape, count) in queries {
        cx.report.find(
            r,
            s,
            &format!("terminal queries at agent start, {count}x"),
            &shape,
        );
    }
    for m in [cli, start, first, ready, wide] {
        cx.report.push(m);
    }
}

// --- 2. send ----------------------------------------------------------------------------------------------------

struct Arrival {
    first_in: Option<u128>,
    /// The `\r` that submits: the last chunk of input that ends in one.
    cr: Option<u128>,
    paste_close: Option<u128>,
    wrapped: bool,
    intact: bool,
    turns: usize,
    /// The bytes that arrived, with the iteration number blanked so equal shapes compare equal.
    shape: String,
}

fn arrival(log: &Log, after: u128, prompt: &str, tag: &str) -> Arrival {
    let bytes = log.bytes(Kind::In, after);
    let open = find(&bytes, PASTE_OPEN);
    let close = find(&bytes, PASTE_CLOSE);
    let wrapped = matches!((open, close), (Some(a), Some(b)) if a < b);
    let payload: Vec<u8> = match (open, close) {
        (Some(a), Some(b)) if a < b => bytes[a + PASTE_OPEN.len()..b].to_vec(),
        _ => {
            let mut v = bytes.clone();
            if v.last() == Some(&b'\r') {
                v.pop();
            }
            v
        }
    };
    let text = String::from_utf8_lossy(&payload)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let cr = log
        .events
        .iter()
        .rev()
        .find(|e| e.kind == Kind::In && e.ns >= after && e.data.last() == Some(&b'\r'))
        .map(|e| e.ns);
    Arrival {
        first_in: log.first(Kind::In, after).map(|e| e.ns),
        cr,
        paste_close: log.find(Kind::In, PASTE_CLOSE, after),
        wrapped,
        intact: text == prompt,
        turns: log.new_answers("ok", after),
        shape: escape(&bytes).replace(tag, "N"),
    }
}

fn tally(shapes: &mut Vec<(String, usize)>, shape: String) {
    match shapes.iter_mut().find(|(s, _)| *s == shape) {
        Some((_, n)) => *n += 1,
        None => shapes.push((shape, 1)),
    }
}

pub fn send(rt: &mut dyn Runtime, cx: &mut Cx) {
    let (r, s) = (rt.name(), "send");
    let n = cx.n(20);
    let url = cx.text_url.clone();
    let mut m_first = Metric::new(r, s, "send: first byte in", "ms");
    let mut m_cr = Metric::new(r, s, "send: submitting \\r in", "ms");
    let mut m_cli = Metric::new(r, s, "send: CLI returns", "ms");
    let mut m_gap = Metric::new(r, s, "send: paste end to \\r", "ms");
    let mut m_intact = Metric::new(r, s, "send: text intact, one turn", "bool");
    let mut p_cr = Metric::new(r, s, "paste+submit: \\r in", "ms");
    let mut p_cli = Metric::new(r, s, "paste+submit: CLIs return", "ms");
    let mut p_intact = Metric::new(r, s, "paste+submit: text intact, one turn", "bool");

    let p = match cx.spawn_agent(rt, s, &url, Wrap::Plain) {
        Ok(p) => p,
        Err(f) => {
            for mut m in [m_first, m_cr, m_cli, m_gap, m_intact, p_cr, p_cli, p_intact] {
                m.fail(&f);
                cx.report.push(m);
            }
            return;
        }
    };
    if wait_ready(&p.log, Duration::from_secs(10)).is_none() {
        m_first
            .failures
            .push("agent not ready within 10s".to_owned());
    }
    sleep_ms(500);

    let mut shapes: Vec<(String, usize)> = Vec::new();
    for i in 0..=n {
        let tag = format!("{}", 1000 + i);
        let prompt = format!("alpha {tag}\n/beta line  \ngamma");
        let call = match rt.send(&p.session, &prompt) {
            Ok(c) => c,
            Err(f) => {
                if m_cli.fail(&f) {
                    for m in [&mut m_first, &mut m_cr, &mut m_gap, &mut m_intact] {
                        m.fail(&f);
                    }
                    break;
                }
                continue;
            }
        };
        // An unwrapped three-line prompt can be three turns; give the others time to show before counting.
        let answered = wait_answer(&p.log, "ok", call.invoked_ns, Duration::from_secs(5));
        sleep_ms(1200);
        let log = Log::read(&p.log);
        let a = arrival(&log, call.invoked_ns, &prompt, &tag);
        if i == 0 {
            continue;
        }
        m_cli.add(call.elapsed.as_secs_f64() * 1e3);
        match a.first_in {
            Some(t) => m_first.add(since(t, call.invoked_ns)),
            None => m_first
                .failures
                .push("no byte reached the agent".to_owned()),
        }
        match a.cr {
            Some(t) => m_cr.add(since(t, call.invoked_ns)),
            None => m_cr.failures.push("no \\r reached the agent".to_owned()),
        }
        if let (Some(c), Some(e)) = (a.paste_close, a.cr) {
            m_gap.add(since(e, c));
        }
        let why = format!(
            "intact={} turns={}{} bytes: {}",
            a.intact,
            a.turns,
            if answered.is_none() {
                " (no answer within 5s)"
            } else {
                ""
            },
            a.shape
        );
        m_intact.yes_no(a.intact && a.turns == 1, &why);
        tally(
            &mut shapes,
            format!(
                "{} | bracketed={} intact={} turns started={}",
                a.shape, a.wrapped, a.intact, a.turns
            ),
        );
    }
    if m_gap.samples.is_empty() && m_gap.unsupported.is_none() {
        m_gap.unsupported = Some(
            "the send was not a bracketed paste, so there is no paste end to measure from"
                .to_owned(),
        );
    }
    for (shape, count) in shapes {
        cx.report.find(
            r,
            s,
            &format!("native send of `alpha N\\n/beta line  \\ngamma` arrived like this {count}x"),
            &shape,
        );
    }

    // The same prompt as two steps, for the tools that have a paste of their own.
    let mut shapes: Vec<(String, usize)> = Vec::new();
    for i in 0..=n {
        let tag = format!("{}", 2000 + i);
        let prompt = format!("alpha {tag}\n/beta line  \ngamma");
        let pasted = match rt.paste(&p.session, &prompt) {
            Ok(c) => c,
            Err(f) => {
                if p_cli.fail(&f) {
                    p_cr.fail(&f);
                    p_intact.fail(&f);
                    break;
                }
                continue;
            }
        };
        let call = match rt.submit(&p.session) {
            Ok(c) => pasted.then(c),
            Err(f) => {
                if p_cli.fail(&f) {
                    p_cr.fail(&f);
                    p_intact.fail(&f);
                    break;
                }
                continue;
            }
        };
        let answered = wait_answer(&p.log, "ok", call.invoked_ns, Duration::from_secs(5));
        sleep_ms(1200);
        let log = Log::read(&p.log);
        let a = arrival(&log, call.invoked_ns, &prompt, &tag);
        if i == 0 {
            continue;
        }
        p_cli.add(call.elapsed.as_secs_f64() * 1e3);
        match a.cr {
            Some(t) => p_cr.add(since(t, call.invoked_ns)),
            None => p_cr.failures.push("no \\r reached the agent".to_owned()),
        }
        let why = format!(
            "intact={} turns={}{} bytes: {}",
            a.intact,
            a.turns,
            if answered.is_none() {
                " (no answer within 5s)"
            } else {
                ""
            },
            a.shape
        );
        p_intact.yes_no(a.intact && a.turns == 1, &why);
        tally(
            &mut shapes,
            format!(
                "{} | bracketed={} intact={} turns started={}",
                a.shape, a.wrapped, a.intact, a.turns
            ),
        );
    }
    for (shape, count) in shapes {
        cx.report.find(
            r,
            s,
            &format!("paste then submit of the same prompt arrived like this {count}x"),
            &shape,
        );
    }
    end(rt, &p);
    for m in [m_first, m_cr, m_cli, m_gap, m_intact, p_cr, p_cli, p_intact] {
        cx.report.push(m);
    }
}

// --- 3. paste-no-submit -----------------------------------------------------------------------------------------

/// True when a `\r` arrived outside a bracketed paste: inside one it is a line break, outside it is Enter.
fn bare_cr(bytes: &[u8]) -> bool {
    let mut inside = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(PASTE_OPEN) {
            inside = true;
            i += PASTE_OPEN.len();
        } else if bytes[i..].starts_with(PASTE_CLOSE) {
            inside = false;
            i += PASTE_CLOSE.len();
        } else {
            if bytes[i] == b'\r' && !inside {
                return true;
            }
            i += 1;
        }
    }
    false
}

pub fn paste_no_submit(rt: &mut dyn Runtime, cx: &mut Cx) {
    let (r, s) = (rt.name(), "paste-no-submit");
    let n = cx.n(20);
    let url = cx.text_url.clone();
    let mut m_first = Metric::new(r, s, "first byte in", "ms");
    let mut m_cli = Metric::new(r, s, "CLI returns", "ms");
    let mut m_held = Metric::new(r, s, "not submitted within 1s", "bool");
    let mut m_seen = Metric::new(r, s, "text on screen", "bool");
    let mut p = match cx.spawn_agent(rt, s, &url, Wrap::Plain) {
        Ok(p) => p,
        Err(f) => {
            for mut m in [m_first, m_cli, m_held, m_seen] {
                m.fail(&f);
                cx.report.push(m);
            }
            return;
        }
    };
    let _ = wait_ready(&p.log, Duration::from_secs(10));
    sleep_ms(500);
    let mut shapes: Vec<(String, usize)> = Vec::new();
    for i in 0..=n {
        let tag = format!("{}", 3000 + i);
        let text = format!("pns {tag} one\nsecond line");
        let call = match rt.paste(&p.session, &text) {
            Ok(c) => c,
            Err(f) => {
                if m_cli.fail(&f) {
                    for m in [&mut m_first, &mut m_held, &mut m_seen] {
                        m.fail(&f);
                    }
                    break;
                }
                continue;
            }
        };
        sleep_ms(1000);
        let log = Log::read(&p.log);
        let bytes = log.bytes(Kind::In, call.invoked_ns);
        let turns = log.new_answers("ok", call.invoked_ns);
        let screen = rt.read_screen(&p.session);
        if i > 0 {
            m_cli.add(call.elapsed.as_secs_f64() * 1e3);
            match log.first(Kind::In, call.invoked_ns) {
                Some(e) => m_first.add(since(e.ns, call.invoked_ns)),
                None => m_first
                    .failures
                    .push("no byte reached the agent".to_owned()),
            }
            let shape = escape(&bytes).replace(&tag, "N");
            m_held.yes_no(
                !bare_cr(&bytes) && turns == 0,
                &format!("turns started={turns}, bytes: {shape}"),
            );
            tally(&mut shapes, shape);
            match &screen {
                Ok((text, _)) => {
                    let both =
                        text.contains(&format!("pns {tag} one")) && text.contains("second line");
                    m_seen.yes_no(both, "the screen read back did not show both pasted lines");
                }
                Err(f) => {
                    m_seen.fail(f);
                }
            }
        }
        // Empty the composer for the next round by sending what is in it; if that cannot be done, start over.
        let cleared = rt
            .submit(&p.session)
            .ok()
            .and_then(|c| wait_answer(&p.log, "ok", c.invoked_ns, Duration::from_secs(5)));
        if cleared.is_none() {
            end(rt, &p);
            match cx.spawn_agent(rt, s, &url, Wrap::Plain) {
                Ok(np) => p = np,
                Err(f) => {
                    m_cli.fail(&f);
                    break;
                }
            }
            let _ = wait_ready(&p.log, Duration::from_secs(10));
            sleep_ms(500);
        } else {
            sleep_ms(300);
        }
    }
    for (shape, count) in shapes {
        cx.report.find(
            r,
            s,
            &format!("paste of `pns N one\\nsecond line` arrived like this {count}x"),
            &shape,
        );
    }
    end(rt, &p);
    for m in [m_first, m_cli, m_held, m_seen] {
        cx.report.push(m);
    }
}

// --- 4. premature-send ------------------------------------------------------------------------------------------

pub fn premature_send(rt: &mut dyn Runtime, cx: &mut Cx) {
    for (wrap, label) in [(Wrap::Plain, ""), (Wrap::SlowStart, "slow: ")] {
        premature_variant(rt, cx, wrap, label);
    }
}

fn premature_variant(rt: &mut dyn Runtime, cx: &mut Cx, wrap: Wrap, label: &str) {
    let (r, s) = (rt.name(), "premature-send");
    let n = cx.n(20);
    let url = cx.text_url.clone();
    let name = |m: &str| format!("{label}{m}");
    let mut m_ok = Metric::new(r, s, &name("turn ran"), "count");
    let mut m_stuck = Metric::new(r, s, &name("arrived, no turn"), "count");
    let mut m_lost = Metric::new(r, s, &name("lost"), "count");
    let mut m_refused = Metric::new(r, s, &name("CLI refused"), "count");
    let mut m_early = Metric::new(r, s, &name("typed before 2004h"), "count");
    let mut m_cli = Metric::new(r, s, &name("send CLI returns"), "ms");
    let mut m_lead = Metric::new(r, s, &name("prompt arrives, relative to 2004h"), "ms");
    let (mut ok, mut stuck, mut lost, mut refused, mut early) = (0, 0, 0, 0, 0);
    let mut unsupported = None;
    let mut examples: Vec<(String, usize)> = Vec::new();
    for i in 0..n {
        let tag = format!("{}", 4000 + i);
        let prompt = format!("premature {tag} hello");
        let p = match cx.spawn_agent(rt, s, &url, wrap) {
            Ok(p) => p,
            Err(Fail::Unsupported(u)) => {
                unsupported = Some(u);
                break;
            }
            Err(Fail::Error(e)) => {
                m_ok.failures.push(format!("spawn: {e}"));
                continue;
            }
        };
        let sent = rt.send(&p.session, &prompt);
        let invoked = p.call.invoked_ns;
        match &sent {
            Err(Fail::Unsupported(u)) => {
                unsupported = Some(u.clone());
                end(rt, &p);
                break;
            }
            Err(Fail::Error(e)) => {
                refused += 1;
                tally(
                    &mut examples,
                    format!(
                        "refused: {}",
                        e.replace(&tag, "N").replace(&p.session.id, "T")
                    ),
                );
            }
            Ok(c) => m_cli.add(c.elapsed.as_secs_f64() * 1e3),
        }
        let wait = if wrap == Wrap::SlowStart { 7 } else { 5 };
        let answered = wait_answer(&p.log, "ok", invoked, Duration::from_secs(wait));
        let log = Log::read(&p.log);
        let ready = log.find(Kind::Out, READY, 0);
        let typed = log.find(Kind::In, b"premature", 0);
        let before = matches!((typed, ready), (Some(t), Some(rd)) if t < rd)
            || (typed.is_some() && ready.is_none());
        if before {
            early += 1;
        }
        if sent.is_ok() {
            let outcome = if answered.is_some() {
                ok += 1;
                "turn ran"
            } else if typed.is_some() {
                stuck += 1;
                "arrived, no turn"
            } else {
                lost += 1;
                "lost"
            };
            let when = match (typed, ready) {
                (Some(t), Some(rd)) => {
                    m_lead.add(since(t, rd));
                    if t < rd {
                        "typed before 2004h"
                    } else {
                        "typed after 2004h"
                    }
                }
                (Some(_), None) => "agent never enabled 2004",
                (None, _) => "prompt bytes never reached the agent",
            };
            if outcome != "turn ran" || before {
                // Where the text ended up, when it did not become a turn: the composer, or nowhere.
                let on_screen = match rt.read_screen(&p.session) {
                    Ok((text, _)) if text.contains(&prompt) => "prompt is on the screen",
                    Ok(_) => "prompt is not on the screen",
                    Err(_) => "screen not readable",
                };
                let ins = escape(&log.bytes(Kind::In, 0)).replace(&tag, "N");
                tally(
                    &mut examples,
                    format!("{outcome}; {when}; {on_screen}; all input: {ins}"),
                );
            }
        }
        end(rt, &p);
        sleep_ms(50);
    }
    if let Some(u) = unsupported {
        for mut m in [m_ok, m_stuck, m_lost, m_refused, m_early, m_cli, m_lead] {
            m.unsupported = Some(u.clone());
            cx.report.push(m);
        }
        return;
    }
    examples.sort_by(|a, b| b.1.cmp(&a.1));
    for (text, count) in examples {
        cx.report.find(
            r,
            s,
            &format!("{label}send right after spawn, {count}x of {n}"),
            &text,
        );
    }
    m_ok.add(ok as f64);
    m_stuck.add(stuck as f64);
    m_lost.add(lost as f64);
    m_refused.add(refused as f64);
    m_early.add(early as f64);
    for m in [m_ok, m_stuck, m_lost, m_refused, m_early, m_cli, m_lead] {
        cx.report.push(m);
    }
}

// --- 5. turn-done -----------------------------------------------------------------------------------------------

pub fn turn_done(rt: &mut dyn Runtime, cx: &mut Cx) {
    for (wrap, label) in [(Wrap::Plain, ""), (Wrap::Helper, "helper child: ")] {
        turn_done_variant(rt, cx, wrap, label);
    }
}

fn turn_done_variant(rt: &mut dyn Runtime, cx: &mut Cx, wrap: Wrap, label: &str) {
    let (r, s) = (rt.name(), "turn-done");
    let n = cx.n(5);
    let url = cx.work_url.clone();
    let limit = Duration::from_secs(10);
    let name = |m: &str| format!("{label}{m}");
    let mut m_idle = Metric::new(r, s, &name("wait on an idle agent returns"), "ms");
    let mut m_wait = Metric::new(r, s, &name("wait returns after turn end"), "ms");
    let mut m_sw = Metric::new(r, s, &name("send+wait returns after turn end"), "ms");
    let p = match cx.spawn_agent(rt, s, &url, wrap) {
        Ok(p) => p,
        Err(f) => {
            for mut m in [m_idle, m_wait, m_sw] {
                m.fail(&f);
                cx.report.push(m);
            }
            return;
        }
    };
    let _ = wait_ready(&p.log, Duration::from_secs(10));
    sleep_ms(1000);

    // Before any turn: the agent sits at an empty prompt. A wait that means "until it stops working" has
    // nothing to wait for.
    match rt.wait_idle(&p.session, Duration::from_secs(3)) {
        Ok((Waited::Idle(said), c)) => {
            m_idle.add(c.elapsed.as_secs_f64() * 1e3);
            cx.report.find(
                r,
                s,
                &format!("{label}wait on an agent that has not been given anything said"),
                &said,
            );
        }
        Ok((Waited::TimedOut(said), _)) => {
            m_idle.failures.push(format!(
                "did not return within 3s although the agent was idle: {said}"
            ));
        }
        Err(f) => {
            m_idle.fail(&f);
        }
    }

    // The agent's start-up request takes the first scripted reply, which leaves its first turn without the
    // `sleep`: one turn is spent here so every measured turn is a working one.
    if let Ok(c) = rt.send(&p.session, "warm up") {
        let _ = wait_answer(&p.log, "done", c.invoked_ns, Duration::from_secs(8));
        sleep_ms(1500);
    }

    // What a "it has child processes, so it is working" rule would see, at the two moments that matter:
    // in the middle of a turn's `sleep 0.5`, and well after the turn has ended.
    let mut m_busy = Metric::new(r, s, &name("agent's descendants mid-turn"), "count");
    let mut m_rest = Metric::new(r, s, &name("agent's descendants when idle"), "count");
    let agent_pid = Log::read(&p.log).events.first().map_or(0, |e| e.len as i32);
    match rt.send(&p.session, "count children") {
        Err(f) => {
            m_busy.fail(&f);
            m_rest.fail(&f);
        }
        Ok(c) => {
            let entered = wait_for(Duration::from_secs(5), || {
                Log::read(&p.log)
                    .events
                    .iter()
                    .find(|e| {
                        e.kind == Kind::In && e.ns >= c.invoked_ns && e.data.last() == Some(&b'\r')
                    })
                    .map(|e| e.ns)
            });
            sleep_ms(250);
            let mid = descendants(agent_pid);
            let ended = wait_answer(&p.log, "done", c.invoked_ns, Duration::from_secs(8));
            sleep_ms(1500);
            let rest = descendants(agent_pid);
            match (entered, ended) {
                (Some(_), Some(_)) => {
                    m_busy.add(mid.len() as f64);
                    m_rest.add(rest.len() as f64);
                    cx.report.find(
                        r,
                        s,
                        &format!("{label}processes below the agent, 250 ms into a turn and 1.5 s after it ended"),
                        &format!("mid-turn: {mid:?}; idle: {rest:?}"),
                    );
                }
                _ => m_busy
                    .failures
                    .push("the counting turn did not run".to_owned()),
            }
        }
    }
    cx.report.push(m_busy);
    cx.report.push(m_rest);

    for i in 0..n {
        let sent = match rt.send(&p.session, &format!("task {}", 5000 + i)) {
            Ok(c) => c,
            Err(f) => {
                if m_wait.fail(&f) {
                    break;
                }
                continue;
            }
        };
        let waited = rt.wait_idle(&p.session, limit);
        let truth = wait_answer(&p.log, "done", sent.invoked_ns, Duration::from_secs(8));
        match (waited, truth) {
            (Err(f), _) => {
                if m_wait.fail(&f) {
                    break;
                }
            }
            (Ok(_), None) => m_wait
                .failures
                .push("the turn itself never finished (no `done N` drawn)".to_owned()),
            (Ok((Waited::Idle(said), c)), Some((t, _))) => {
                let d = since(c.returned_ns, t);
                if m_wait.samples.is_empty() {
                    cx.report.find(
                        r,
                        s,
                        &format!("{label}wait after a send returned, saying"),
                        &said,
                    );
                }
                m_wait.add(d);
                if d < 0.0 {
                    m_wait.failures.push(format!(
                        "returned {:.0} ms BEFORE the turn ended, {:.0} ms after the send; it said: {said}",
                        -d,
                        since(c.returned_ns, sent.invoked_ns)
                    ));
                }
            }
            (Ok((Waited::TimedOut(said), _)), Some((t, _))) => {
                // The same sentence each time, so the report can count it; the times go to a finding once.
                if m_wait.failures.is_empty() {
                    cx.report.find(
                        r,
                        s,
                        &format!("{label}wait after a send never returned"),
                        &format!(
                            "turn ended {:.0} ms after the send; the wait was still pending {} s later and said: {said}",
                            since(t, sent.invoked_ns),
                            limit.as_secs()
                        ),
                    );
                }
                m_wait.failures.push(format!(
                    "did not return within {} s although the turn had ended",
                    limit.as_secs()
                ));
            }
        }
        sleep_ms(800);
    }

    for i in 0..n {
        let invoked = now_ns();
        let waited = rt.send_wait(&p.session, &format!("task {}", 6000 + i), limit);
        let truth = wait_answer(&p.log, "done", invoked, Duration::from_secs(8));
        match (waited, truth) {
            (Err(f), _) => {
                if m_sw.fail(&f) {
                    break;
                }
            }
            (Ok(_), None) => m_sw
                .failures
                .push("the turn itself never finished (no `done N` drawn)".to_owned()),
            (Ok((Waited::Idle(said), c)), Some((t, _))) => {
                let d = since(c.returned_ns, t);
                if m_sw.samples.is_empty() {
                    cx.report
                        .find(r, s, &format!("{label}send+wait returned, saying"), &said);
                }
                m_sw.add(d);
                if d < 0.0 {
                    m_sw.failures.push(format!(
                        "returned {:.0} ms BEFORE the turn ended, {:.0} ms after the send; it said: {said}",
                        -d,
                        since(c.returned_ns, c.invoked_ns)
                    ));
                }
            }
            (Ok((Waited::TimedOut(said), c)), Some((t, _))) => {
                if m_sw.failures.is_empty() {
                    cx.report.find(
                        r,
                        s,
                        &format!("{label}send+wait never returned"),
                        &format!(
                            "turn ended {:.0} ms after the call was made; it was still pending {} s later and said: {said}",
                            since(t, c.invoked_ns),
                            limit.as_secs()
                        ),
                    );
                }
                m_sw.failures.push(format!(
                    "did not return within {} s although the turn had ended",
                    limit.as_secs()
                ));
            }
        }
        sleep_ms(800);
    }
    end(rt, &p);
    for m in [m_idle, m_wait, m_sw] {
        cx.report.push(m);
    }
}

// --- 6. read ----------------------------------------------------------------------------------------------------

pub fn read(rt: &mut dyn Runtime, cx: &mut Cx) {
    let (r, s) = (rt.name(), "read");
    let n = cx.n(20);
    let mut m_screen = Metric::new(r, s, "100k-line shell: screen", "ms");
    let mut m_hist = Metric::new(r, s, "100k-line shell: with history", "ms");
    let mut m_lines = Metric::new(r, s, "history lines returned", "lines");
    let mut m_agent = Metric::new(r, s, "agent: screen", "ms");

    match cx.spawn_program(rt, s, true, &["sh", "-c", "seq 1 100000; exec cat"]) {
        Err(f) => {
            for m in [&mut m_screen, &mut m_hist, &mut m_lines] {
                m.fail(&f);
            }
        }
        Ok(p) => {
            let printed = wait_for(Duration::from_secs(60), || {
                Log::read(&p.log).find(Kind::Out, b"\n100000\r\n", 0)
            });
            if printed.is_none() {
                m_screen
                    .failures
                    .push("the shell did not finish printing within 60s".to_owned());
            }
            // The runtime has to digest what the program wrote before a read can show it.
            sleep_ms(1500);
            for i in 0..=n {
                match rt.read_screen(&p.session) {
                    Ok((text, c)) => {
                        if i == 0 {
                            cx.report.find(
                                r,
                                s,
                                "screen read of the 100k-line shell returned",
                                &format!(
                                    "{} lines, {} bytes, last number shown: {}",
                                    text.lines().count(),
                                    text.len(),
                                    text.lines()
                                        .rev()
                                        .find(|l| !l.trim().is_empty())
                                        .unwrap_or("")
                                        .trim()
                                ),
                            );
                        } else {
                            m_screen.add(c.elapsed.as_secs_f64() * 1e3);
                        }
                    }
                    Err(f) => {
                        if m_screen.fail(&f) {
                            break;
                        }
                    }
                }
            }
            for i in 0..=n {
                match rt.read_history(&p.session) {
                    Ok((text, c)) => {
                        let numbered = text
                            .lines()
                            .filter(|l| l.trim().parse::<u32>().is_ok())
                            .count();
                        if i == 0 {
                            m_lines.add(numbered as f64);
                            cx.report.find(
                                r,
                                s,
                                "history read of the 100k-line shell returned",
                                &format!(
                                    "{} lines ({numbered} of the 100000 numbered ones), {} bytes, first number: {}",
                                    text.lines().count(),
                                    text.len(),
                                    text.lines().find(|l| l.trim().parse::<u32>().is_ok()).unwrap_or("none").trim()
                                ),
                            );
                        } else {
                            m_hist.add(c.elapsed.as_secs_f64() * 1e3);
                        }
                    }
                    Err(f) => {
                        if m_hist.fail(&f) {
                            m_lines.fail(&f);
                            break;
                        }
                    }
                }
            }
            end(rt, &p);
        }
    }

    let url = cx.text_url.clone();
    match cx.spawn_agent(rt, s, &url, Wrap::Plain) {
        Err(f) => {
            m_agent.fail(&f);
        }
        Ok(p) => {
            let _ = wait_ready(&p.log, Duration::from_secs(10));
            sleep_ms(800);
            for i in 0..=n {
                match rt.read_screen(&p.session) {
                    Ok((text, c)) => {
                        if i == 0 {
                            // Only its size: what an agent's screen says is nobody's business here.
                            cx.report.find(
                                r,
                                s,
                                "screen read of the agent returned",
                                &format!("{} lines, {} bytes", text.lines().count(), text.len()),
                            );
                        } else {
                            m_agent.add(c.elapsed.as_secs_f64() * 1e3);
                        }
                    }
                    Err(f) => {
                        if m_agent.fail(&f) {
                            break;
                        }
                    }
                }
            }
            end(rt, &p);
        }
    }
    for m in [m_screen, m_hist, m_lines, m_agent] {
        cx.report.push(m);
    }
}

// --- 7. throughput ----------------------------------------------------------------------------------------------

const FLOOD: &str = "head -c 104857600 /dev/zero | tr '\\0' x";

/// The same program with no runtime at all: the probe's own terminal drained into /dev/null. Every row above
/// it pays at least this, most of it the probe writing a log line per chunk.
pub fn throughput_floor(cx: &mut Cx) {
    let (r, s) = ("(no runtime)", "throughput");
    let mut m_time = Metric::new(r, s, "100 MB written", "ms");
    let mut m_rate = Metric::new(r, s, "rate", "MB/s");
    for _ in 0..cx.n(3) {
        let log = cx.next_log("none", s);
        let argv = cx.probe_argv(
            &log,
            false,
            &["sh".to_owned(), "-c".to_owned(), FLOOD.to_owned()],
        );
        let mut c = Cmd::new(&argv).command();
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = c.spawn() else { continue };
        let _ = child.wait();
        if let (Some(a), Some((b, _))) = (head_start(&log), tail_exit(&log)) {
            let t = since(b, a);
            m_time.add(t);
            m_rate.add(100.0 / (t / 1e3));
        }
        let _ = std::fs::remove_file(&log);
    }
    cx.report.push(m_time);
    cx.report.push(m_rate);
    cx.report.push(
        Metric::new(r, s, "peak RSS of runtime", "MB")
            .unsupported("there is no runtime in this row"),
    );
}

pub fn throughput(rt: &mut dyn Runtime, cx: &mut Cx) {
    let (r, s) = (rt.name(), "throughput");
    let mut m_time = Metric::new(r, s, "100 MB written", "ms");
    let mut m_rate = Metric::new(r, s, "rate", "MB/s");
    let mut m_rss = Metric::new(r, s, "peak RSS of runtime", "MB");
    let limit = Duration::from_secs(120);
    for _ in 0..cx.n(3) {
        let p = match cx.spawn_program(rt, s, false, &["sh", "-c", FLOOD]) {
            Ok(p) => p,
            Err(f) => {
                if m_time.fail(&f) {
                    m_rate.fail(&f);
                    m_rss.fail(&f);
                    break;
                }
                continue;
            }
        };
        // Asked once: for some tools the list costs a CLI call, which should not run beside the measurement.
        let pids = rt.runtime_pids();
        let mut peak = 0u64;
        let mut polls = 0u32;
        let done = wait_for(limit, || {
            polls += 1;
            if polls.is_multiple_of(100) {
                peak = peak.max(rss_kb(&pids));
            }
            tail_exit(&p.log)
        });
        peak = peak.max(rss_kb(&pids));
        match (head_start(&p.log), done) {
            (Some(a), Some((b, _))) => {
                let t = since(b, a);
                m_time.add(t);
                m_rate.add(100.0 / (t / 1e3));
                m_rss.add(peak as f64 / 1024.0);
            }
            (None, _) => m_time.failures.push("the program never started".to_owned()),
            (Some(_), None) => {
                let size = std::fs::metadata(&p.log).map_or(0, |m| m.len());
                m_time.failures.push(format!(
                    "not finished after {} s with nobody attached (probe log stopped at {size} bytes): the \
                     runtime stopped draining the terminal",
                    limit.as_secs()
                ));
                end(rt, &p);
                let _ = std::fs::remove_file(&p.log);
                // One stall is the answer; two more would only cost four minutes.
                break;
            }
        }
        end(rt, &p);
        let _ = std::fs::remove_file(&p.log);
        sleep_ms(300);
    }
    for m in [m_time, m_rate, m_rss] {
        cx.report.push(m);
    }
}

// --- 8. memory --------------------------------------------------------------------------------------------------

pub fn memory(rt: &mut dyn Runtime, cx: &mut Cx) {
    let (r, s) = (rt.name(), "memory");
    let mut m0 = Metric::new(r, s, "0 sessions", "MB");
    let mut m10 = Metric::new(r, s, "10 sessions", "MB");
    let mut m30 = Metric::new(r, s, "30 sessions", "MB");
    let mut per = Metric::new(r, s, "per session (0 to 30)", "KB");
    let cwd = cx.work.join("logs");
    let _ = std::fs::create_dir_all(&cwd);
    let argv = vec!["sleep".to_owned(), "3600".to_owned()];
    'reps: for rep in 0..cx.n(3) {
        if rep > 0 {
            rt.teardown();
            if let Err(f) = rt.setup() {
                m0.fail(&f);
                break;
            }
        }
        sleep_ms(500);
        let pids = rt.runtime_pids();
        let base = rss_kb(&pids);
        let mut sessions = Vec::new();
        let mut marks = Vec::new();
        for target in [10usize, 30] {
            while sessions.len() < target {
                match rt.spawn(&argv, &cwd) {
                    Ok((sess, _)) => sessions.push(sess),
                    Err(f) => {
                        let stop = m10.fail(&f);
                        for m in [&mut m0, &mut m30, &mut per] {
                            m.fail(&f);
                        }
                        for sess in &sessions {
                            let _ = rt.kill(sess);
                        }
                        if stop {
                            break 'reps;
                        }
                        continue 'reps;
                    }
                }
            }
            sleep_ms(1500);
            let pids = rt.runtime_pids();
            marks.push((rss_kb(&pids), pids.len()));
        }
        m0.add(base as f64 / 1024.0);
        m10.add(marks[0].0 as f64 / 1024.0);
        m30.add(marks[1].0 as f64 / 1024.0);
        per.add((marks[1].0 as f64 - base as f64) / 30.0);
        if rep == 0 {
            cx.report.find(
                r,
                s,
                "processes counted as the runtime",
                &format!(
                    "{} at 0 sessions, {} at 10, {} at 30; {}",
                    pids.len(),
                    marks[0].1,
                    marks[1].1,
                    rt.attribution()
                ),
            );
        }
        for sess in &sessions {
            let _ = rt.kill(sess);
        }
    }
    for m in [m0, m10, m30, per] {
        cx.report.push(m);
    }
}

// --- 9. survive -------------------------------------------------------------------------------------------------

/// Types a marker at the program and looks for it in the probe log. Uses the tool's send when it has one and
/// an attached client's keyboard when it does not; says which.
fn poke(rt: &mut dyn Runtime, p: &Probed, marker: &str) -> (bool, String) {
    let landed = |log: &Path| {
        wait_for(Duration::from_secs(3), || {
            Log::read(log).find(Kind::In, marker.as_bytes(), 0)
        })
        .is_some()
    };
    match rt.send_line(&p.session, marker) {
        Ok(_) => {
            let ok = landed(&p.log);
            (
                ok,
                format!(
                    "send of {marker:?} {} the program",
                    if ok { "reached" } else { "did not reach" }
                ),
            )
        }
        Err(Fail::Error(e)) => (false, format!("send failed: {e}")),
        Err(Fail::Unsupported(_)) => {
            let Ok(argv) = rt.attach_argv(&p.session) else {
                return (false, "no send and no attach to type through".to_owned());
            };
            match PtyClient::spawn(&argv, &rt.env(), Some(&p.session.cwd)) {
                Err(e) => (false, format!("attach to type: {e}")),
                Ok(mut c) => {
                    sleep_ms(700);
                    c.type_bytes(format!("{marker}\r").as_bytes());
                    let ok = landed(&p.log);
                    let gone = c.exited();
                    c.kill9();
                    (
                        ok,
                        format!(
                            "{marker:?} typed through a new attached client {} the program{}",
                            if ok { "reached" } else { "did not reach" },
                            if gone { " (the client had exited)" } else { "" }
                        ),
                    )
                }
            }
        }
    }
}

fn program_alive(log: &Path) -> (bool, String) {
    let l = Log::read(log);
    let pid = l.events.first().map_or(0, |e| e.len as i32);
    match l.exit() {
        Some(e) => (
            false,
            format!("probe logged the program's exit with code {}", e.len),
        ),
        None if pid > 0 && alive(pid) => (
            true,
            format!("program pid {pid} is running and the probe logged no exit"),
        ),
        None => (
            false,
            format!("program pid {pid} is gone (the probe died before it could log an exit)"),
        ),
    }
}

pub fn survive(rt: &mut dyn Runtime, cx: &mut Cx) {
    let (r, s) = (rt.name(), "survive");
    let n = cx.n(3);

    let mut a_alive = Metric::new(r, s, "client kill -9: program alive", "bool");
    let mut a_input = Metric::new(r, s, "client kill -9: input arrives", "bool");
    for i in 0..n {
        let p = match cx.spawn_program(rt, s, true, &["cat"]) {
            Ok(p) => p,
            Err(f) => {
                if a_alive.fail(&f) {
                    a_input.fail(&f);
                    break;
                }
                continue;
            }
        };
        wait_for(Duration::from_secs(5), || Log::read(&p.log).start());
        let argv = match rt.attach_argv(&p.session) {
            Ok(a) => a,
            Err(f) => {
                a_alive.fail(&f);
                a_input.fail(&f);
                end(rt, &p);
                break;
            }
        };
        // A tool may still be letting go of the session it just created; a client that is turned away is tried
        // again, and one that never gets in is a scene that could not be staged, not a "no".
        let mut staged = None;
        let mut refusal = String::new();
        for _ in 0..4 {
            match PtyClient::spawn(&argv, &rt.env(), Some(&p.session.cwd)) {
                Err(e) => refusal = format!("attach: {e}"),
                Ok(mut c) => {
                    sleep_ms(800);
                    if c.exited() {
                        refusal = format!(
                            "attach client exited at once, saying: {}",
                            escape(&c.head())
                        );
                        sleep_ms(500);
                    } else {
                        staged = Some(c);
                        break;
                    }
                }
            }
        }
        match staged {
            None => {
                let why = format!("could not stage an attached client: {refusal}");
                a_alive.failures.push(why.clone());
                a_input.failures.push(why);
            }
            Some(mut c) => {
                let pid = c.pid();
                let attached = !c.exited();
                let drew = c.drawn();
                let head = escape(&c.head());
                c.kill9();
                sleep_ms(400);
                let (up, how) = program_alive(&p.log);
                let (fed, fed_how) = poke(rt, &p, &format!("poke-a{i}"));
                let note = format!(
                    "attach client pid {pid} ({}, drew {drew} bytes) killed with SIGKILL; {how}; {fed_how}",
                    if attached {
                        "was attached".to_owned()
                    } else {
                        format!("had already exited, after drawing: {head}")
                    }
                );
                a_alive.yes_no(
                    up && attached,
                    &how.replace(|c: char| c.is_ascii_digit(), "#"),
                );
                a_input.yes_no(fed, &fed_how.replace(|c: char| c.is_ascii_digit(), "#"));
                if i == 0 {
                    cx.report
                        .find(r, s, "after kill -9 of an attached client", &note);
                }
            }
        }
        end(rt, &p);
    }
    cx.report.push(a_alive);
    cx.report.push(a_input);

    for (how, label) in [
        (Bounce::Graceful, "server restart"),
        (Bounce::Kill, "server kill -9 + start"),
    ] {
        let mut b_alive = Metric::new(r, s, &format!("{label}: program alive"), "bool");
        let mut b_input = Metric::new(r, s, &format!("{label}: input arrives"), "bool");
        for i in 0..n {
            // A killed server leaves this adapter's state in doubt; start every round from a clean one.
            rt.teardown();
            if let Err(f) = rt.setup() {
                b_alive.fail(&f);
                b_input.fail(&f);
                break;
            }
            let p = match cx.spawn_program(rt, s, true, &["cat"]) {
                Ok(p) => p,
                Err(f) => {
                    if b_alive.fail(&f) {
                        b_input.fail(&f);
                        break;
                    }
                    continue;
                }
            };
            wait_for(Duration::from_secs(5), || Log::read(&p.log).start());
            sleep_ms(300);
            match rt.bounce(how) {
                Err(f) => {
                    let stop = b_alive.fail(&f);
                    b_input.fail(&f);
                    end(rt, &p);
                    if stop {
                        break;
                    }
                }
                Ok(did) => {
                    sleep_ms(500);
                    let (up, up_how) = program_alive(&p.log);
                    let (fed, fed_how) = if up {
                        poke(rt, &p, &format!("poke-b{i}"))
                    } else {
                        (false, "not tried: the program is gone".to_owned())
                    };
                    let note = format!("{did}; {up_how}; {fed_how}");
                    b_alive.yes_no(up, &up_how.replace(|c: char| c.is_ascii_digit(), "#"));
                    b_input.yes_no(fed, &fed_how.replace(|c: char| c.is_ascii_digit(), "#"));
                    if i == 0 {
                        cx.report.find(r, s, &format!("after {label}"), &note);
                    }
                    end(rt, &p);
                    // Whatever the runtime did, the program this round started must not outlive it.
                    let l = Log::read(&p.log);
                    if let (Some(e), None) = (l.events.first(), l.exit()) {
                        let pid = e.len as i32;
                        sleep_ms(200);
                        if ps()
                            .iter()
                            .any(|q| q.pid == pid && q.command.starts_with("cat"))
                        {
                            signal(pid, libc::SIGKILL);
                        }
                    }
                }
            }
        }
        cx.report.push(b_alive);
        cx.report.push(b_input);
    }
}
