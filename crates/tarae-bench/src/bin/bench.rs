//! Runs the same scenarios against each runtime and writes what it measured.
//!
//!     bench --runtime hc,tmux --scenario all --iterations 20 --out DIR [--work DIR] [--merge] [--keep-logs]
//!
//! `--work` is where sockets, agent state and probe logs go; it must be short (unix socket names stop at about a
//! hundred bytes) and it is removed at the end unless `--keep-logs`. `--merge` keeps what an earlier run in the
//! same `--out` said about the runtime and scenario pairs not measured this time.

use std::path::PathBuf;

use tarae_bench::adapters;
use tarae_bench::report::Report;
use tarae_bench::runtime::Runtime;
use tarae_bench::scenarios::{self, Cx, FakeModel};
use tarae_bench::util::Cmd;

fn usage() -> ! {
    eprintln!(
        "usage: bench --runtime NAME[,NAME...]|all --scenario NAME[,NAME...]|all [--iterations N] --out DIR \
         [--work DIR] [--merge] [--keep-logs]\n  runtimes: {}, tarae\n  scenarios: {}",
        adapters::ALL.join(", "),
        scenarios::NAMES.join(", ")
    );
    std::process::exit(64)
}

fn said(argv: &[&str]) -> String {
    let out = Cmd::new(argv).run();
    let text = out.text();
    let err = out.stderr;
    text.lines()
        .chain(err.lines())
        .next()
        .unwrap_or("")
        .trim()
        .to_owned()
}

fn main() {
    let mut runtimes = "all".to_owned();
    let mut which = "all".to_owned();
    let mut iterations = None;
    let mut out = None;
    let mut work = None;
    let mut merge = false;
    let mut keep = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--runtime" => runtimes = args.next().unwrap_or_else(|| usage()),
            "--scenario" => which = args.next().unwrap_or_else(|| usage()),
            "--iterations" => {
                iterations = args.next().and_then(|v| v.parse().ok()).or_else(|| usage())
            }
            "--out" => out = args.next().map(PathBuf::from),
            "--work" => work = args.next().map(PathBuf::from),
            "--merge" => merge = true,
            "--keep-logs" => keep = true,
            _ => usage(),
        }
    }
    let Some(out) = out else { usage() };
    let token = format!("tb{}", std::process::id());
    let work = work
        .unwrap_or_else(|| std::env::temp_dir().join("tarae-bench"))
        .join(&token);
    if let Err(e) = std::fs::create_dir_all(&work) {
        eprintln!("bench: {}: {e}", work.display());
        std::process::exit(73);
    }
    let work = work.canonicalize().unwrap_or(work);
    let bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_default();

    let runtime_names: Vec<String> = if runtimes == "all" {
        adapters::ALL.iter().map(|s| (*s).to_owned()).collect()
    } else {
        runtimes.split(',').map(str::to_owned).collect()
    };
    let scenario_names: Vec<String> = if which == "all" {
        scenarios::NAMES.iter().map(|s| (*s).to_owned()).collect()
    } else {
        which.split(',').map(str::to_owned).collect()
    };
    for s in &scenario_names {
        if !scenarios::NAMES.contains(&s.as_str()) {
            eprintln!("bench: unknown scenario {s:?}");
            usage();
        }
    }
    for r in &runtime_names {
        if adapters::make(r, &work, &token).is_none() {
            eprintln!("bench: unknown runtime {r:?}");
            usage();
        }
    }

    let mut report = Report::default();
    // Nothing that names this machine's owner may reach the files. Longest first, so a path is replaced whole
    // before the user name inside it would be.
    let home = std::env::var("HOME").unwrap_or_default();
    let user = std::env::var("USER").unwrap_or_default();
    let host = said(&["hostname"]);
    let repo = said(&["git", "rev-parse", "--show-toplevel"]);
    let mut scrub = vec![
        (work.display().to_string(), "<scratch>".to_owned()),
        (bin.display().to_string(), "<bin>".to_owned()),
        (repo, "<repo>".to_owned()),
        (home, "~".to_owned()),
        (host.clone(), "<host>".to_owned()),
        (
            host.split('.').next().unwrap_or("").to_owned(),
            "<host>".to_owned(),
        ),
        (user, "<user>".to_owned()),
        (token.clone(), "tbN".to_owned()),
    ];
    scrub.retain(|(from, _)| from.len() >= 3);
    scrub.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
    report.scrub = scrub;

    let meta = &mut report.meta;
    meta.insert("date".to_owned(), said(&["date", "+%Y-%m-%d"]));
    meta.insert(
        "machine".to_owned(),
        format!(
            "{}, {} cores, macOS {}",
            said(&["sysctl", "-n", "machdep.cpu.brand_string"]),
            said(&["sysctl", "-n", "hw.ncpu"]),
            said(&["sw_vers", "-productVersion"])
        ),
    );
    meta.insert(
        "tools".to_owned(),
        format!(
            "{}; {}; {}; {}; {}; {}; agent: {}",
            said(&["hc", "--version"]),
            said(&["tmux", "-V"]),
            said(&["zellij", "--version"]),
            said(&["shpool", "version"]),
            said(&["abduco", "-v"]),
            said(&["dtach", "--version"]),
            said(&["tongs", "--version"])
        ),
    );
    meta.insert(
        "command".to_owned(),
        format!(
            "bench --runtime {runtimes} --scenario {which}{} --out <out> --work <scratch>",
            iterations.map_or(String::new(), |n| format!(" --iterations {n}"))
        ),
    );

    let mut text = match FakeModel::start(&bin, "text") {
        Ok(m) => m,
        Err(e) => {
            eprintln!("bench: {e}");
            std::process::exit(1);
        }
    };
    let mut worker = match FakeModel::start(&bin, "work:500") {
        Ok(m) => m,
        Err(e) => {
            eprintln!("bench: {e}");
            text.stop();
            std::process::exit(1);
        }
    };

    {
        let mut cx = Cx {
            work: work.clone(),
            bin: bin.clone(),
            iterations,
            text_url: text.url.clone(),
            work_url: worker.url.clone(),
            report: &mut report,
            seq: 0,
        };
        for scenario in &scenario_names {
            if scenario == "throughput" {
                eprintln!("[bench] throughput / (no runtime)");
                scenarios::throughput_floor(&mut cx);
            }
            for name in &runtime_names {
                let Some(mut rt) = adapters::make(name, &work, &token) else {
                    continue;
                };
                let started = std::time::Instant::now();
                eprintln!("[bench] {scenario} / {name}");
                revive(&mut text, "text", &mut cx.text_url, &bin, None);
                revive(&mut worker, "work:500", &mut cx.work_url, &bin, None);
                let info = cx.report.adapters.entry(name.clone()).or_default();
                info.insert("isolation".to_owned(), rt.isolation());
                info.insert("calls".to_owned(), rt.idioms());
                info.insert(
                    "processes counted as the runtime".to_owned(),
                    rt.attribution(),
                );
                match rt.setup() {
                    Err(f) => {
                        cx.report
                            .find(name, scenario, "setup failed; scenario not run", &f.text());
                    }
                    Ok(()) => run(scenario, rt.as_mut(), &mut cx),
                }
                rt.teardown();
                // A model that died while the scenario ran leaves numbers about a connection error; say so
                // next to them.
                let at = Some((name.as_str(), scenario.as_str()));
                revive(
                    &mut text,
                    "text",
                    &mut cx.text_url,
                    &bin,
                    at.map(|a| (a, &mut *cx.report)),
                );
                revive(
                    &mut worker,
                    "work:500",
                    &mut cx.work_url,
                    &bin,
                    at.map(|a| (a, &mut *cx.report)),
                );
                eprintln!("[bench]   {:.1}s", started.elapsed().as_secs_f64());
            }
        }
    }
    text.stop();
    worker.stop();
    scenarios::sweep_helpers(true);

    if merge {
        report.merge_from(&out.join("baseline.json"));
    }
    if let Err(e) = report.write(&out) {
        eprintln!("bench: {}: {e}", out.display());
        std::process::exit(74);
    }
    if keep {
        eprintln!("[bench] logs kept in {}", work.display());
    } else {
        let _ = std::fs::remove_dir_all(&work);
    }
    eprintln!("[bench] wrote {}", out.join("baseline.md").display());
}

/// Starts the scripted model again if it has ended, and files a finding when that happened under a scenario.
fn revive(
    model: &mut FakeModel,
    kind: &str,
    url: &mut String,
    bin: &std::path::Path,
    during: Option<((&str, &str), &mut Report)>,
) {
    let Some(how) = model.ended() else { return };
    eprintln!("[bench]   fake-model {kind} had ended ({how}); starting another");
    if let Some(((runtime, scenario), report)) = during {
        let last = std::fs::read_to_string(
            std::env::temp_dir().join(format!("tarae-bench-fake-{}.err", std::process::id())),
        )
        .unwrap_or_default();
        report.find(
            runtime,
            scenario,
            "HARNESS: the scripted model ended during this scenario; agent results in it are suspect",
            &format!("{how}; stderr tail: {}", last.lines().last().unwrap_or("(empty)")),
        );
    }
    match FakeModel::start(bin, kind) {
        Ok(m) => {
            *url = m.url.clone();
            *model = m;
        }
        Err(e) => eprintln!("[bench]   {e}"),
    }
}

fn run(scenario: &str, rt: &mut dyn Runtime, cx: &mut Cx) {
    match scenario {
        "spawn" => scenarios::spawn(rt, cx),
        "send" => scenarios::send(rt, cx),
        "paste-no-submit" => scenarios::paste_no_submit(rt, cx),
        "premature-send" => scenarios::premature_send(rt, cx),
        "turn-done" => scenarios::turn_done(rt, cx),
        "read" => scenarios::read(rt, cx),
        "throughput" => scenarios::throughput(rt, cx),
        "memory" => scenarios::memory(rt, cx),
        "survive" => scenarios::survive(rt, cx),
        _ => {}
    }
}
