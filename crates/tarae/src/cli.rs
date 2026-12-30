//! The command line: a thin caller of the daemon's socket. Whatever it can do, any program can.

use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;

use crate::json::{Value, json};

use crate::client::Client;
use crate::hosts;

const USAGE: &str = "\
tarae keeps terminal programs alive and lets other programs talk to them.

  tarae run [--label L] [--cols N] [--rows N] [--cwd DIR] -- PROGRAM [ARGS…]
                                 start a program in a terminal of its own; prints the session id
  tarae ls                       sessions, one JSON object per line
  tarae get SESSION              one session: status, pid, exit
  tarae read SESSION [--history N] [--json]
                                 what the terminal shows, as text; --history adds up to N lines from above it
                                 (10000 are kept) and says on stderr when older ones may be gone
  tarae paste SESSION [TEXT]     put text in the program's input; does not submit
  tarae send SESSION [TEXT]      paste, then submit; says whether the submit was seen
                                 --wait [--timeout MS] then blocks until the program stops working
                                 exit 3 when nothing shows the submit was taken
                                 refused while the program waits for an answer (a permission prompt, a menu)
                                 or an attached person is writing; --force sends anyway
  tarae attach SESSION [--read-only] [--no-resize] [--detach-key ctrl-]]
                                 look in on it from this terminal; ctrl-] leaves, the program stays
  tarae events [SESSION] [--quiet MS]
                                 one JSON line per change of status, as it happens; no polling
  tarae keys SESSION KEY…        press keys: enter esc tab up down ctrl-c …
  tarae type SESSION [TEXT]      type text as keystrokes, no bracketed paste
  tarae wait SESSION [--timeout MS] [--quiet MS]
                                 block until the program stops working
  tarae report STATE [--kind K] [--message M] [--session S]
                                 for the program's own hooks: working idle done blocked error clear
  tarae label SESSION LABEL      call it something else; an empty one takes the label away
  tarae resize SESSION COLS ROWS
  tarae signal SESSION NAME      INT TERM HUP KILL …
  tarae kill SESSION             end the program; the session's last screen stays readable
  tarae rm SESSION [--force]     forget an ended session
  tarae daemon [stop|info]       run the daemon in the foreground, stop it, or ask what runs; `stop --when-quiet` refuses with
                                 `busy` while a person types or something is being started or sent

  tarae link NAME [--while-stdin] -- COMMAND…
                                 reach the sessions of another machine, where COMMAND runs `tarae bridge`, such as
                                 ssh -T devbox tarae bridge; it runs until it is killed, and starts COMMAND again when the
                                 line breaks. --while-stdin ends it with its stdin, a line on which means: try now
  tarae --host NAME COMMAND…     any command above but `daemon stop`, for the sessions there; `run` starts in the home
                                 directory there unless --cwd says otherwise, with the environment of the daemon there
  tarae bridge                   what `link` starts over there: carries its connections over stdin and stdout

SESSION is an id or a label. TEXT is read from stdin when it is not an argument.
paste and send wait until the program accepts pastes; --raw skips that and types the text as it is.
";

struct Args {
    rest: Vec<String>,
}

impl Args {
    /// Removes `--name VALUE` or `--name=VALUE` wherever it stands before a `--`.
    fn option(&mut self, name: &str) -> Option<String> {
        let end = self
            .rest
            .iter()
            .position(|a| a == "--")
            .unwrap_or(self.rest.len());
        let at = self.rest[..end]
            .iter()
            .position(|a| a == name || a.starts_with(&format!("{name}=")))?;
        let arg = self.rest.remove(at);
        match arg.split_once('=') {
            Some((_, value)) => Some(value.to_owned()),
            None if at < self.rest.len() && self.rest[at] != "--" => Some(self.rest.remove(at)),
            None => Some(String::new()),
        }
    }

    fn flag(&mut self, name: &str) -> bool {
        let end = self
            .rest
            .iter()
            .position(|a| a == "--")
            .unwrap_or(self.rest.len());
        match self.rest[..end].iter().position(|a| a == name) {
            Some(at) => {
                self.rest.remove(at);
                true
            }
            None => false,
        }
    }

    fn number(&mut self, name: &str) -> Result<Option<u64>, String> {
        match self.option(name) {
            Some(v) => v
                .parse()
                .map(Some)
                .map_err(|_| format!("{name} takes a number, not {v:?}")),
            None => Ok(None),
        }
    }

    fn next(&mut self, what: &str) -> Result<String, String> {
        if self.rest.is_empty() {
            return Err(format!("missing {what}"));
        }
        Ok(self.rest.remove(0))
    }

    /// The text argument, or stdin when there is none.
    fn text(&mut self) -> Result<String, String> {
        // A lone dash is how most tools say stdin; nobody means to send one to an agent.
        if !self.rest.is_empty() && self.rest != ["-"] {
            return Ok(self.rest.join(" "));
        }
        if std::io::stdin().is_terminal() {
            return Err("missing text: pass it as an argument or on stdin".into());
        }
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        Ok(text)
    }
}

pub fn main(argv: Vec<String>) -> ExitCode {
    match run(argv) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("tarae: {message}");
            ExitCode::from(64)
        }
    }
}

/// Whose sessions a command is about.
struct Whose(Option<String>);

impl Whose {
    fn client(&self) -> Result<Client, String> {
        match &self.0 {
            Some(name) => hosts::connect(name).map_err(|e| e.to_string()),
            None => Client::connect().map_err(|e| format!("cannot reach the daemon: {e}")),
        }
    }

    /// What to say when a call got no answer.
    fn no_answer(&self, why: &std::io::Error) -> String {
        match &self.0 {
            Some(name) => format!("no answer ({why}); {}", hosts::condition(name)),
            None => format!("the daemon did not answer: {why}"),
        }
    }
}

/// The daemon that runs, or `None` without one. One that doesn't let this process in is there all the same.
fn running() -> Result<Option<Client>, String> {
    match Client::connect_existing() {
        Ok(client) => Ok(Some(client)),
        Err(why) if why.kind() == std::io::ErrorKind::PermissionDenied => {
            Err(format!("cannot reach the daemon: {why}"))
        }
        Err(_) => Ok(None),
    }
}

/// Takes `--host NAME` from the front.
fn host_of(argv: &mut Vec<String>) -> Result<Whose, String> {
    let name = match argv.first().map(String::as_str) {
        Some("--host") if argv.len() > 1 => {
            argv.remove(0);
            argv.remove(0)
        }
        Some("--host") => return Err("--host: missing the name".into()),
        Some(it) => match it.strip_prefix("--host=") {
            Some(name) => {
                let name = name.to_owned();
                argv.remove(0);
                name
            }
            None => return Ok(Whose(None)),
        },
        None => return Ok(Whose(None)),
    };
    match argv.first().map(String::as_str) {
        None => Err("--host: missing the command".into()),
        Some("link" | "bridge") => Err(format!("{} is not for another host", argv[0])),
        Some("daemon") if argv.get(1).map(String::as_str) != Some("info") => {
            Err("the daemon of another host is started and stopped there".into())
        }
        Some(_) => Ok(Whose(Some(name))),
    }
}

fn run(mut argv: Vec<String>) -> Result<ExitCode, String> {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        // Whoever reads it may stop in the middle, as `head` does. That isn't a crash.
        let _ = std::io::stdout().write_all(USAGE.as_bytes());
        return Ok(ExitCode::SUCCESS);
    }
    if matches!(argv[0].as_str(), "-V" | "--version") {
        println!("tarae {}", crate::daemon::VERSION);
        return Ok(ExitCode::SUCCESS);
    }
    #[cfg(feature = "windows")]
    if let Some(why) = crate::sys::too_old() {
        return Err(why.into());
    }
    let whose = host_of(&mut argv)?;
    let verb = argv.remove(0);
    let mut args = Args { rest: argv };

    let (method, params) = match verb.as_str() {
        "daemon" => match args.rest.first().map(String::as_str) {
            None => {
                return crate::daemon::run()
                    .map(|()| ExitCode::SUCCESS)
                    .map_err(|e| e.to_string());
            }
            Some("stop") => {
                // Nothing to stop is success: the caller wanted no daemon, and there is none.
                let Some(mut client) = running()? else {
                    return Ok(ExitCode::SUCCESS);
                };
                // One that hangs up at a question doesn't take orders from this process, or it is about to end anyway.
                let info = match client.call("daemon.info", json!({})) {
                    Ok(info) => info,
                    Err(why) => {
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        return match running()? {
                            None => Ok(ExitCode::SUCCESS),
                            Some(_) => Err(format!("cannot reach the daemon: {why}")),
                        };
                    }
                };
                let when_quiet = args.rest.get(1).map(String::as_str) == Some("--when-quiet");
                // One that doesn't know the word would stop at once.
                if when_quiet && !info.is_ok_and(|it| it.get("stops_when_quiet").is_some()) {
                    return Err("daemon stop: this daemon is older than --when-quiet".into());
                }
                let how = json!({"when_quiet": when_quiet});
                return finish(&whose, "daemon.stop", client.call("daemon.stop", how));
            }
            Some("info") => {
                if whose.0.is_some() {
                    let answer = whose.client()?.call("daemon.info", json!({}));
                    return finish(&whose, "daemon.info", answer);
                }
                // Asking whether a daemon runs must not start one.
                let Some(mut client) = running()? else {
                    println!("{}", json!({"running": false}));
                    return Ok(ExitCode::from(1));
                };
                return finish(&whose, "daemon.info", client.call("daemon.info", json!({})));
            }
            Some(other) => return Err(format!("daemon: unknown subcommand {other:?}")),
        },
        "bridge" => {
            return crate::bridge::run()
                .map(|()| ExitCode::SUCCESS)
                .map_err(|e| format!("bridge: {e}"));
        }
        "link" => {
            let while_stdin = args.flag("--while-stdin");
            let name = args.next("the host's name")?;
            if args.rest.first().map(String::as_str) != Some("--") || args.rest.len() < 2 {
                return Err("link: missing -- and the command".into());
            }
            return hosts::run(&name, &args.rest[1..], while_stdin)
                .map(|()| ExitCode::SUCCESS)
                .map_err(|e| format!("link: {e}"));
        }
        "run" => {
            let label = args.option("--label");
            let cols = args.number("--cols")?;
            let rows = args.number("--rows")?;
            let cwd = match args.option("--cwd") {
                // As it is: only that machine knows its folders.
                Some(dir) if whose.0.is_some() => Some(dir),
                None if whose.0.is_some() => None,
                Some(dir) => Some(text_of(std::path::absolute(dir))?),
                None => Some(text_of(std::env::current_dir())?),
            };
            if args.rest.first().map(String::as_str) == Some("--") {
                args.rest.remove(0);
            }
            if args.rest.is_empty() {
                return Err("run: missing the program to run".into());
            }
            // It says where things are on this machine, and can have secrets that aren't meant for another.
            let env: Option<Vec<String>> = whose.0.is_none().then(|| {
                std::env::vars_os()
                    .filter_map(|(k, v)| Some(format!("{}={}", k.to_str()?, v.to_str()?)))
                    .collect()
            });
            (
                "run",
                json!({"argv": args.rest, "cwd": cwd, "env": env, "label": label, "cols": cols, "rows": rows}),
            )
        }
        "ls" | "list" => ("list", json!({})),
        "get" => ("get", json!({"session": args.next("the session")?})),
        "read" => {
            let history = args.number("--history")?;
            let as_json = args.flag("--json");
            let session = args.next("the session")?;
            let mut client = whose.client()?;
            let answer = client
                .call("read", json!({"session": session, "history": history}))
                .map_err(|e| whose.no_answer(&e))?;
            return Ok(match answer {
                Ok(screen) if !as_json => {
                    // The screen is a fixed number of rows; the blank ones below the last line are not content.
                    let text = screen["text"]
                        .as_str()
                        .unwrap_or("")
                        .trim_end_matches(['\n', ' ']);
                    let mut out = std::io::stdout().lock();
                    let _ = out.write_all(text.as_bytes());
                    let _ = out.write_all(b"\n");
                    if screen["partial"].as_bool() == Some(true) {
                        eprintln!(
                            "tarae: the start of the output is gone, so parts of this screen may be missing"
                        );
                    }
                    let kept = screen["history"].as_u64();
                    if screen["history_complete"].as_bool() == Some(false) && kept < history {
                        eprintln!(
                            "tarae: {} lines above the screen are kept; there may have been older ones",
                            kept.unwrap_or(0)
                        );
                    }
                    ExitCode::SUCCESS
                }
                other => print_answer(other),
            });
        }
        "paste" | "send" | "type" => {
            let raw = args.flag("--raw");
            let force = args.flag("--force");
            let and_wait = verb == "send" && args.flag("--wait");
            let wait_timeout = args.number("--timeout")?;
            let wait_quiet = args.number("--quiet")?;
            let ready = args.number("--ready-timeout")?;
            let settle = args.number("--settle")?;
            let watch = args.number("--watch")?;
            let session = args.next("the session")?;
            let text = args.text()?;
            let method = match verb.as_str() {
                "paste" => "paste",
                "send" => "send",
                _ => "type",
            };
            let params = json!({"session": &session, "text": text, "raw": raw, "force": force, "ready_timeout_ms": ready, "settle_ms": settle, "watch_ms": watch});
            if and_wait {
                // Two calls on one connection: the send's own answer, then the wait's, one line each.
                let mut client = whose.client()?;
                let sent = client
                    .call("send", params)
                    .map_err(|e| whose.no_answer(&e))?;
                let code = print_answer(sent);
                // Refused, or perhaps never taken: there is no turn to wait for.
                if code != ExitCode::SUCCESS {
                    return Ok(code);
                }
                let waited = client.call(
                    "wait",
                    json!({"session": session, "timeout_ms": wait_timeout, "quiet_ms": wait_quiet}),
                );
                return finish(&whose, "wait", waited);
            }
            (method, params)
        }
        "attach" => {
            let key = args.option("--detach-key").unwrap_or("ctrl-]".into());
            let detach = crate::attach::detach_key(&key).ok_or_else(|| {
                format!("attach: {key:?} cannot be a detach key; use ctrl- and a letter")
            })?;
            let socket = match &whose.0 {
                Some(name) => Some(hosts::socket(name).map_err(|e| e.to_string())?),
                None => None,
            };
            let options = crate::attach::Options {
                socket,
                read_only: args.flag("--read-only"),
                resize: !args.flag("--no-resize"),
                detach,
                session: args.next("the session")?,
            };
            return crate::attach::run(options);
        }
        "events" => {
            let quiet = args.number("--quiet")?;
            let session = args.next("the session").ok();
            let mut client = whose.client()?;
            let started = client
                .call("events", json!({"session": session, "quiet_ms": quiet}))
                .map_err(|e| whose.no_answer(&e))?;
            if started.is_err() {
                return Ok(print_answer(started));
            }
            let mut out = std::io::stdout();
            while let Ok(Some(line)) = client.next_line() {
                if out
                    .write_all(line.as_bytes())
                    .and_then(|()| out.flush())
                    .is_err()
                {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            return Err("events: the daemon went away".into());
        }
        "keys" => {
            let session = args.next("the session")?;
            ("keys", json!({"session": session, "keys": args.rest}))
        }
        "wait" => {
            let timeout = args.number("--timeout")?;
            let quiet = args.number("--quiet")?;
            (
                "wait",
                json!({"session": args.next("the session")?, "timeout_ms": timeout, "quiet_ms": quiet}),
            )
        }
        "report" => {
            let kind = args.option("--kind");
            let message = args.option("--message");
            let session = match args.option("--session") {
                Some(s) => s,
                None if whose.0.is_some() => {
                    return Err("report: which session there? pass --session".into());
                }
                None => std::env::var("TARAE_SESSION")
                    .map_err(|_| "report: not inside a tarae session; pass --session")?,
            };
            (
                "report",
                json!({"session": session, "state": args.next("the state")?, "kind": kind, "message": message}),
            )
        }
        "label" => {
            let session = args.next("the session")?;
            (
                "label",
                json!({"session": session, "label": args.next("the label")?}),
            )
        }
        "resize" => {
            let session = args.next("the session")?;
            let cols: u64 = args
                .next("cols")?
                .parse()
                .map_err(|_| "cols must be a number")?;
            let rows: u64 = args
                .next("rows")?
                .parse()
                .map_err(|_| "rows must be a number")?;
            (
                "resize",
                json!({"session": session, "cols": cols, "rows": rows}),
            )
        }
        "signal" => {
            let session = args.next("the session")?;
            (
                "signal",
                json!({"session": session, "signal": args.next("the signal")?}),
            )
        }
        "kill" => ("kill", json!({"session": args.next("the session")?})),
        "rm" | "remove" => {
            let force = args.flag("--force");
            (
                "remove",
                json!({"session": args.next("the session")?, "force": force}),
            )
        }
        other => return Err(format!("unknown command {other:?}; see tarae --help")),
    };

    let mut client = whose.client()?;
    let answer = client.call(method, params);
    if method == "run"
        && let Ok(Ok(started)) = &answer
    {
        println!("{}", started["id"].as_str().unwrap_or(""));
        return Ok(ExitCode::SUCCESS);
    }
    if method == "list"
        && let Ok(Ok(Value::Array(sessions))) = &answer
    {
        for session in sessions {
            println!("{session}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    finish(&whose, method, answer)
}

fn text_of(path: std::io::Result<std::path::PathBuf>) -> Result<String, String> {
    path.map(|it| it.to_string_lossy().into_owned())
        .map_err(|e| e.to_string())
}

fn finish(
    whose: &Whose,
    method: &str,
    answer: std::io::Result<Result<Value, crate::client::Refused>>,
) -> Result<ExitCode, String> {
    match answer {
        Ok(answer) => {
            let code = print_answer(answer);
            Ok(code)
        }
        // The daemon exits right after answering a stop; a closed connection is that answer arriving late.
        Err(_) if method == "daemon.stop" => Ok(ExitCode::SUCCESS),
        Err(e) => Err(whose.no_answer(&e)),
    }
}

fn print_answer(answer: Result<Value, crate::client::Refused>) -> ExitCode {
    match answer {
        Ok(value) => {
            println!("{value}");
            // A wait that ran out of time is an answer, and also not what was asked for.
            if value.get("reached") == Some(&Value::Bool(false)) {
                ExitCode::from(124)
            } else if value
                .get("submitted")
                .is_some_and(|s| s.as_str() != Some("observed"))
            {
                // The silent failure this tool exists to end: the text is in the box and nobody sent it.
                ExitCode::from(3)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(refused) => {
            eprintln!("tarae: {}", refused.message);
            println!(
                "{}",
                json!({"error": json!({"code": refused.code, "message": refused.message})})
            );
            ExitCode::from(1)
        }
    }
}
