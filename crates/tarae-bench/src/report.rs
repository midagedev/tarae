//! Results: the numbers as JSON with a fixed shape, and the same thing as tables a person reads.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::runtime::Fail;

#[derive(Debug, Clone)]
pub struct Metric {
    pub runtime: String,
    pub scenario: String,
    pub metric: String,
    /// `ms`, `MB`, `KB`, `MB/s`, `count`, `lines`, or `bool` (1 = yes, 0 = no).
    pub unit: String,
    pub samples: Vec<f64>,
    pub failures: Vec<String>,
    pub unsupported: Option<String>,
}

impl Metric {
    pub fn new(runtime: &str, scenario: &str, metric: &str, unit: &str) -> Metric {
        Metric {
            runtime: runtime.to_owned(),
            scenario: scenario.to_owned(),
            metric: metric.to_owned(),
            unit: unit.to_owned(),
            samples: Vec::new(),
            failures: Vec::new(),
            unsupported: None,
        }
    }
    pub fn add(&mut self, v: f64) {
        self.samples.push(v);
    }
    pub fn yes_no(&mut self, yes: bool, evidence_if_no: &str) {
        self.samples.push(if yes { 1.0 } else { 0.0 });
        if !yes {
            self.failures.push(evidence_if_no.to_owned());
        }
    }
    /// Files a failed step. Returns true when the tool simply cannot do this, so the caller stops asking.
    pub fn fail(&mut self, f: &Fail) -> bool {
        match f {
            Fail::Unsupported(r) => {
                self.unsupported = Some(r.clone());
                true
            }
            Fail::Error(e) => {
                self.failures.push(e.clone());
                false
            }
        }
    }
    pub fn unsupported(mut self, why: &str) -> Metric {
        self.unsupported = Some(why.to_owned());
        self
    }

    fn sorted(&self) -> Vec<f64> {
        let mut v = self.samples.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v
    }
    /// Nearest rank: with few samples p95 is simply the largest, and says so rather than interpolating.
    fn pct(sorted: &[f64], p: f64) -> Option<f64> {
        if sorted.is_empty() {
            return None;
        }
        let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
        Some(sorted[rank.clamp(1, sorted.len()) - 1])
    }
    pub fn stats(&self) -> Option<(f64, f64, f64, f64)> {
        let s = self.sorted();
        Some((
            *s.first()?,
            Self::pct(&s, 50.0)?,
            Self::pct(&s, 95.0)?,
            *s.last()?,
        ))
    }

    fn to_json(&self) -> Value {
        let st = self.stats();
        let r = |v: f64| (v * 1000.0).round() / 1000.0;
        json!({
            "runtime": self.runtime,
            "scenario": self.scenario,
            "metric": self.metric,
            "unit": self.unit,
            "samples": self.samples.iter().map(|v| r(*v)).collect::<Vec<_>>(),
            "min": st.map(|s| r(s.0)),
            "p50": st.map(|s| r(s.1)),
            "p95": st.map(|s| r(s.2)),
            "max": st.map(|s| r(s.3)),
            "failures": self.failures,
            "unsupported": self.unsupported,
        })
    }

    fn from_json(v: &Value) -> Option<Metric> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Metric {
            runtime: s("runtime")?,
            scenario: s("scenario")?,
            metric: s("metric")?,
            unit: s("unit")?,
            samples: v
                .get("samples")?
                .as_array()?
                .iter()
                .filter_map(Value::as_f64)
                .collect(),
            failures: v
                .get("failures")?
                .as_array()?
                .iter()
                .filter_map(|f| f.as_str().map(str::to_owned))
                .collect(),
            unsupported: s("unsupported"),
        })
    }

    fn num(v: f64) -> String {
        if v.abs() >= 100.0 {
            format!("{v:.0}")
        } else if v.abs() >= 10.0 {
            format!("{v:.1}")
        } else {
            format!("{v:.2}")
        }
    }

    fn cell(&self) -> String {
        if self.unsupported.is_some() {
            return "unsupported".to_owned();
        }
        let n = self.samples.len();
        let fails = if self.failures.is_empty() {
            String::new()
        } else {
            format!(" ({} failed)", self.failures.len())
        };
        let Some((min, p50, p95, max)) = self.stats() else {
            return if self.failures.is_empty() {
                "no samples".to_owned()
            } else {
                format!("all {} failed", self.failures.len())
            };
        };
        match self.unit.as_str() {
            "bool" => {
                let yes = self.samples.iter().filter(|v| **v > 0.5).count();
                let word = if yes == n {
                    "yes"
                } else if yes == 0 {
                    "no"
                } else {
                    "mixed"
                };
                format!("{word} {yes}/{n}")
            }
            "count" | "lines" if n == 1 => format!("{min:.0}{fails}"),
            _ if n == 1 => format!("{}{fails}", Self::num(min)),
            _ => format!(
                "{} / {} / {} / {}{fails}",
                Self::num(min),
                Self::num(p50),
                Self::num(p95),
                Self::num(max)
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub runtime: String,
    pub scenario: String,
    pub text: String,
    pub evidence: String,
}

#[derive(Default)]
pub struct Report {
    pub meta: BTreeMap<String, String>,
    /// Per runtime: how it is isolated, what its send and paste are, how its processes are attributed.
    pub adapters: BTreeMap<String, BTreeMap<String, String>>,
    pub metrics: Vec<Metric>,
    pub findings: Vec<Finding>,
    /// Text that must not reach the files (home, user, host, the work folder), and what stands in for it.
    pub scrub: Vec<(String, String)>,
}

pub const SCENARIOS: &[(&str, &str)] = &[
    (
        "spawn",
        "From invoking the tool's spawn command to: its CLI returning; the probe starting the agent; the agent's \
         first output byte; the agent enabling bracketed paste (`ESC[?2004h`, ready for a prompt).",
    ),
    (
        "send",
        "Agent idle and ready. A 3-line prompt (line 2 starts with `/` and ends in two spaces) through the tool's \
         own send, then through paste followed by submit. Stamps are of bytes arriving at the agent's terminal.",
    ),
    (
        "paste-no-submit",
        "Paste two lines without submitting; within 1 s no submitting `\\r` may arrive and no turn may start, and \
         the text must be readable on the screen.",
    ),
    (
        "premature-send",
        "Spawn and send at once, as a naive caller does. `slow` variants start the agent behind `sleep 1`. A turn \
         counts as run when the scripted model's answer is drawn.",
    ),
    (
        "turn-done",
        "Each turn runs `sleep 0.5` in the agent's shell tool. Ground truth for the end of the turn is the stamp \
         of the output chunk with the model's `done N`. Values are how long after that the tool's wait returned \
         (negative: before). The `helper child` variant gives the agent a permanent `sleep` child; the descendant counts are \
         what a \"has child processes, so it is busy\" rule would go by.",
    ),
    (
        "read",
        "Time to read the screen, and the screen with history, of a shell that printed 100,000 numbered lines; \
         and the screen of the agent.",
    ),
    (
        "throughput",
        "A program writes 100 MB to its terminal with nobody attached; wall time from the probe starting it to \
         its exit, and the peak resident size of the runtime's own processes meanwhile.",
    ),
    (
        "memory",
        "Resident size (`ps -o rss`) of the runtime's own processes with 0, 10 and 30 idle `sleep 3600` \
         sessions; a fresh runtime for each repetition.",
    ),
    (
        "survive",
        "(a) kill -9 an attached client; (b) restart the server the tool's own way; (c) kill -9 the server and \
         start it again. After each: is the program still running, and does input still reach it.",
    ),
];

impl Report {
    pub fn push(&mut self, m: Metric) {
        self.metrics.push(m);
    }
    pub fn find(&mut self, runtime: &str, scenario: &str, text: &str, evidence: &str) {
        self.findings.push(Finding {
            runtime: runtime.to_owned(),
            scenario: scenario.to_owned(),
            text: text.to_owned(),
            evidence: evidence.to_owned(),
        });
    }

    fn clean(&self, s: &str) -> String {
        let mut out = s.to_owned();
        for (from, to) in &self.scrub {
            if !from.is_empty() {
                out = out.replace(from, to);
            }
        }
        out
    }

    /// Drops what an earlier run said about the (runtime, scenario) pairs measured now and keeps the rest, so
    /// one scenario can be run again without the hour the others take.
    pub fn merge_from(&mut self, path: &Path) {
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            return;
        };
        let fresh: Vec<(String, String)> = self
            .metrics
            .iter()
            .map(|m| (m.runtime.clone(), m.scenario.clone()))
            .collect();
        let kept = |r: &str, s: &str| !fresh.iter().any(|(fr, fs)| fr == r && fs == s);
        // The file is then the work of several invocations; keep every command line that went into it.
        if let Some(old) = v
            .get("meta")
            .and_then(|m| m.get("command"))
            .and_then(Value::as_str)
        {
            let new = self.meta.get("command").cloned().unwrap_or_default();
            if !old.split(" ;; ").any(|c| c == new) {
                self.meta
                    .insert("command".to_owned(), format!("{old} ;; {new}"));
            } else {
                self.meta.insert("command".to_owned(), old.to_owned());
            }
        }
        let mut metrics: Vec<Metric> = v
            .get("results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Metric::from_json)
            .filter(|m| kept(&m.runtime, &m.scenario))
            .collect();
        metrics.append(&mut self.metrics);
        self.metrics = metrics;
        let mut findings: Vec<Finding> = v
            .get("findings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let s = |k: &str| f.get(k).and_then(Value::as_str).map(str::to_owned);
                Some(Finding {
                    runtime: s("runtime")?,
                    scenario: s("scenario")?,
                    text: s("text")?,
                    evidence: s("evidence")?,
                })
            })
            .filter(|f| kept(&f.runtime, &f.scenario))
            .collect();
        findings.append(&mut self.findings);
        self.findings = findings;
        if let Some(old) = v.get("adapters").and_then(Value::as_object) {
            for (name, fields) in old {
                let entry = self.adapters.entry(name.clone()).or_default();
                for (k, val) in fields.as_object().into_iter().flatten() {
                    if let Some(s) = val.as_str() {
                        entry.entry(k.clone()).or_insert_with(|| s.to_owned());
                    }
                }
            }
        }
    }

    pub fn json(&self) -> String {
        let v = json!({
            "schema": 1,
            "meta": self.meta,
            "adapters": self.adapters,
            "results": self.metrics.iter().map(Metric::to_json).collect::<Vec<_>>(),
            "findings": self.findings.iter().map(|f| json!({
                "runtime": f.runtime, "scenario": f.scenario, "text": f.text, "evidence": f.evidence,
            })).collect::<Vec<_>>(),
        });
        self.clean(&serde_json::to_string_pretty(&v).unwrap_or_default()) + "\n"
    }

    pub fn markdown(&self) -> String {
        let mut md = String::from("# tarae-bench baseline\n\n");
        for (k, v) in &self.meta {
            md.push_str(&format!("- {k}: {v}\n"));
        }
        md.push_str(
            "\nHow to read the numbers. Cells are `min / p50 / p95 / max` over the samples of one run, in the \
             unit the column names; a single value is a single sample; `yes n/m` counts samples. p95 is nearest \
             rank, so with fewer than 20 samples it is the maximum. Every number that starts at \"invoking the \
             tool\" includes starting that tool's CLI process, because a calling program pays for it. Durations \
             inside the harness use a monotonic clock; anything that involves the agent's side is the difference \
             of two wall-clock stamps on this one machine, one taken by the harness just before it forks the CLI \
             and one taken by the probe that sits between the runtime and the agent. Scenarios ran one after \
             another, never in parallel, each on a freshly set-up runtime. spawn, send, paste-no-submit, turn-done and read do one \
             unrecorded warm-up first; premature-send, throughput, memory and survive do not. No \
             sample was dropped: failures are counted in the cell and listed under the table.\n",
        );
        let mut runtimes: Vec<String> = Vec::new();
        for m in &self.metrics {
            if !runtimes.contains(&m.runtime) {
                runtimes.push(m.runtime.clone());
            }
        }
        md.push_str("\n## Adapters\n\n");
        for r in &runtimes {
            if let Some(a) = self.adapters.get(r) {
                md.push_str(&format!("**{r}**\n\n"));
                for (k, v) in a {
                    md.push_str(&format!("- {k}: {v}\n"));
                }
                md.push('\n');
            }
        }
        for (scenario, blurb) in SCENARIOS {
            let rows: Vec<&Metric> = self
                .metrics
                .iter()
                .filter(|m| m.scenario == *scenario)
                .collect();
            if rows.is_empty() {
                continue;
            }
            md.push_str(&format!("\n## {scenario}\n\n{blurb}\n\n"));
            let mut cols: Vec<(String, String)> = Vec::new();
            for m in &rows {
                if !cols.iter().any(|(name, _)| *name == m.metric) {
                    cols.push((m.metric.clone(), m.unit.clone()));
                }
            }
            md.push_str("| runtime |");
            for (name, unit) in &cols {
                let unit = if unit == "bool" {
                    String::new()
                } else {
                    format!(" ({unit})")
                };
                md.push_str(&format!(" {name}{unit} |"));
            }
            md.push_str("\n|---|");
            md.push_str(&"---|".repeat(cols.len()));
            md.push('\n');
            let mut notes: Vec<String> = Vec::new();
            for r in &runtimes {
                let mine: Vec<&&Metric> = rows.iter().filter(|m| m.runtime == *r).collect();
                if mine.is_empty() {
                    continue;
                }
                md.push_str(&format!("| {r} |"));
                for (name, _) in &cols {
                    let cell = mine
                        .iter()
                        .find(|m| m.metric == *name)
                        .map_or("-".to_owned(), |m| m.cell());
                    md.push_str(&format!(" {cell} |"));
                }
                md.push('\n');
                // One line per distinct reason; a reason shared by several columns names them all.
                let mut why: Vec<(String, Vec<String>)> = Vec::new();
                for m in &mine {
                    if let Some(u) = &m.unsupported {
                        match why.iter_mut().find(|(reason, _)| reason == u) {
                            Some((_, cols)) => cols.push(m.metric.clone()),
                            None => why.push((u.clone(), vec![m.metric.clone()])),
                        }
                    }
                }
                for (reason, cols) in why {
                    notes.push(format!(
                        "- {r}, unsupported ({}): {reason}",
                        cols.join("; ")
                    ));
                }
                for m in &mine {
                    let mut counted: Vec<(String, usize)> = Vec::new();
                    for f in &m.failures {
                        match counted.iter_mut().find(|(t, _)| t == f) {
                            Some((_, n)) => *n += 1,
                            None => counted.push((f.clone(), 1)),
                        }
                    }
                    for (f, n) in counted {
                        notes.push(format!("- {r}, {}: {n}x {f}", m.metric));
                    }
                }
            }
            if !notes.is_empty() {
                md.push('\n');
                md.push_str(&notes.join("\n"));
                md.push('\n');
            }
        }
        md.push_str("\n## Findings\n\nEvery behaviour the run observed, with the line it was read from.\n\n");
        for (scenario, _) in SCENARIOS {
            for f in self.findings.iter().filter(|f| f.scenario == *scenario) {
                md.push_str(&format!(
                    "- **{} / {}**: {}\n  - evidence: {}\n",
                    f.runtime,
                    f.scenario,
                    f.text,
                    if f.evidence.is_empty() {
                        "-"
                    } else {
                        &f.evidence
                    }
                ));
            }
        }
        self.clean(&md)
    }

    pub fn write(&self, out: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(out)?;
        std::fs::write(out.join("baseline.json"), self.json())?;
        std::fs::write(out.join("baseline.md"), self.markdown())
    }
}
