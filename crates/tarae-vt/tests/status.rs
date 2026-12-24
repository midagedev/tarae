//! OSC 7501 (Program Status Protocol rev 0.4), OSC 133, explicit reports, and how they aggregate.

use tarae_vt::{
    BlockedKind, Effect, ProgramStatus, PromptMark, SessionState, StatusSource, TaskState,
    TaskStatus, Terminal,
};

fn osc(body: &str) -> Vec<u8> {
    format!("\x1b]7501;{body}\x07").into_bytes()
}

fn after(reports: &[&str]) -> ProgramStatus {
    let mut term = Terminal::new(80, 24, 0);
    for report in reports {
        term.feed(&osc(report), true, 0);
    }
    term.status()
}

#[test]
fn nothing_said_is_unknown_not_idle() {
    let status = Terminal::new(80, 24, 0).status();
    assert_eq!(status.state, SessionState::Unknown);
    assert_eq!(status.source, StatusSource::None);
    assert!(status.tasks.is_empty());
}

#[test]
fn each_state_is_read() {
    for (word, state) in [
        ("idle", SessionState::Idle),
        ("working", SessionState::Working),
        ("done", SessionState::Done),
        ("blocked", SessionState::Blocked),
        ("error", SessionState::Error),
    ] {
        let status = after(&[&format!("state={word}")]);
        assert_eq!(status.state, state, "{word}");
        assert_eq!(status.source, StatusSource::Osc7501, "{word}");
        assert_eq!(status.tasks.keys().collect::<Vec<_>>(), [""], "{word}");
    }
}

#[test]
fn both_terminators_end_a_report() {
    for terminator in ["\x07", "\x1b\\"] {
        let mut term = Terminal::new(80, 24, 0);
        term.feed(
            format!("\x1b]7501;state=working{terminator}").as_bytes(),
            true,
            0,
        );
        assert_eq!(term.status().state, SessionState::Working, "{terminator:?}");
    }
}

#[test]
fn every_field_is_read() {
    // "Run tests?" and "tests" in base64.
    let status = after(&[
        "state=blocked:id=build/1:kind=permission:progress=40:app=tongs:title=dGVzdHM=:msg=UnVuIHRlc3RzPw==",
    ]);
    assert_eq!(status.state, SessionState::Blocked);
    assert_eq!(status.blocked_kind, Some(BlockedKind::Permission));
    assert_eq!(status.progress, Some(40));
    assert_eq!(status.app.as_deref(), Some("tongs"));
    assert_eq!(status.message.as_deref(), Some("Run tests?"));
    assert_eq!(
        status.tasks.get("build/1"),
        Some(&TaskStatus {
            state: TaskState::Blocked,
            kind: Some(BlockedKind::Permission),
            progress: Some(40),
            app: Some("tongs".to_owned()),
            title: Some("tests".to_owned()),
            message: Some("Run tests?".to_owned()),
        })
    );
}

#[test]
fn grammar_table() {
    // (report, the root record's state afterwards or None if there is no root record, why)
    let cases: &[(&str, Option<TaskState>, &str)] = &[
        ("state=working", Some(TaskState::Working), "plain"),
        (
            " state = working ",
            Some(TaskState::Working),
            "whitespace around key and value is stripped",
        ),
        (
            "state=working:color=red",
            Some(TaskState::Working),
            "unknown keys are ignored",
        ),
        (
            "state=idle:state=working",
            Some(TaskState::Working),
            "the last of a repeated key wins",
        ),
        (
            "bogus:state=working",
            Some(TaskState::Working),
            "a pair without = is skipped, the rest counts",
        ),
        (
            "state=working:msg",
            Some(TaskState::Working),
            "a key without a value is skipped",
        ),
        ("STATE=working", None, "keys are lower case"),
        (
            "state=WORKING",
            None,
            "an unrecognised state discards the report",
        ),
        (
            "state=sleeping",
            None,
            "an unknown state discards the report",
        ),
        ("progress=10", None, "state is required"),
        ("", None, "empty body"),
        (
            "state=working:id=",
            Some(TaskState::Working),
            "an empty id is the root",
        ),
        (
            "state=working:id=a//b",
            None,
            "an empty id segment discards the report",
        ),
        (
            "state=working:id=a b",
            Some(TaskState::Working),
            "a value with a space is a skipped pair: the root is addressed",
        ),
        (
            "state=working:id=a,b",
            None,
            "an id outside the id alphabet discards the report",
        ),
        (
            "state=working:msg=!!!",
            Some(TaskState::Working),
            "a value outside the alphabet is a skipped pair",
        ),
        (
            "state=working:msg=QQ=Q",
            None,
            "base64 that does not decode discards the report",
        ),
        (
            "state=working:msg=/w==",
            None,
            "base64 that is not UTF-8 discards the report",
        ),
        (
            "state=working:msg=YQpi",
            None,
            "a control character (newline) in msg discards the report",
        ),
        (
            "state=working:title=G1swbQ==",
            None,
            "an escape sequence in title discards the report",
        ),
        (
            "state=working:msg=aGk",
            Some(TaskState::Working),
            "base64 padding is optional",
        ),
    ];
    for (report, want, why) in cases {
        let status = after(&[report]);
        assert_eq!(
            status.tasks.get("").map(|task| task.state),
            *want,
            "{report:?}: {why}"
        );
        if want.is_none() {
            assert!(status.tasks.is_empty(), "{report:?}: {why}");
            assert_eq!(
                status.source,
                StatusSource::None,
                "{report:?}: a discarded report is not a report"
            );
        }
    }
}

#[test]
fn field_values_table() {
    let root = |report: &str| {
        after(&[report])
            .tasks
            .get("")
            .cloned()
            .expect("a root record")
    };
    assert_eq!(root("state=working:progress=0").progress, Some(0));
    assert_eq!(root("state=working:progress=100").progress, Some(100));
    assert_eq!(
        root("state=working:progress=101").progress,
        None,
        "out of range is indeterminate"
    );
    assert_eq!(root("state=working:progress=half").progress, None);
    assert_eq!(root("state=working:progress=-1").progress, None);
    assert_eq!(
        root("state=idle:progress=50").progress,
        None,
        "progress belongs to working and blocked"
    );
    assert_eq!(root("state=blocked:progress=50").progress, Some(50));
    assert_eq!(
        root("state=blocked:kind=question").kind,
        Some(BlockedKind::Question)
    );
    assert_eq!(
        root("state=blocked:kind=auth").kind,
        Some(BlockedKind::Auth)
    );
    assert_eq!(
        root("state=blocked:kind=mood").kind,
        None,
        "an unknown kind is absent, the report stands"
    );
    assert_eq!(
        root("state=working:kind=auth").kind,
        None,
        "kind belongs to blocked"
    );
    assert_eq!(
        root("state=idle:app=my-app_1.2+x").app.as_deref(),
        Some("my-app_1.2+x")
    );
    assert_eq!(
        root(&format!("state=idle:app={}", "a".repeat(32))).app,
        Some("a".repeat(32))
    );
    assert_eq!(
        root(&format!("state=idle:app={}", "a".repeat(33))).app,
        None,
        "app is at most 32 bytes"
    );
    assert_eq!(root("state=idle:app=a/b").app, None, "app is one name");
    assert_eq!(
        root("state=idle:msg=7ZWc6riAIPCfmIA=").message.as_deref(),
        Some("한글 😀")
    );
}

#[test]
fn limits() {
    let big = |len: usize| "QUFB".repeat(len / 4);
    // The whole body.
    let padding = "x".repeat(4096 - "state=working:zz=".len());
    assert_eq!(
        after(&[&format!("state=working:zz={padding}")]).state,
        SessionState::Working,
        "4096 bytes is in"
    );
    assert_eq!(
        after(&[&format!("state=working:zz={padding}x")]).state,
        SessionState::Unknown,
        "4097 bytes is out"
    );
    // msg: 2732 encoded, 2048 decoded.
    assert_eq!(
        after(&[&format!("state=working:msg={}", big(2728))]).state,
        SessionState::Working
    );
    assert_eq!(
        after(&[&format!("state=working:msg={}", big(2736))]).state,
        SessionState::Unknown
    );
    // title: 256 encoded, 192 decoded.
    assert_eq!(
        after(&[&format!("state=working:title={}", big(256))]).state,
        SessionState::Working
    );
    assert_eq!(
        after(&[&format!("state=working:title={}", big(260))]).state,
        SessionState::Unknown
    );
    // id: 32 bytes a segment, 8 levels, 128 bytes.
    assert!(
        after(&[&format!("state=working:id={}", "s".repeat(32))])
            .tasks
            .len()
            == 1
    );
    assert!(
        after(&[&format!("state=working:id={}", "s".repeat(33))])
            .tasks
            .is_empty()
    );
    assert!(after(&["state=working:id=1/2/3/4/5/6/7/8"]).tasks.len() == 1);
    assert!(
        after(&["state=working:id=1/2/3/4/5/6/7/8/9"])
            .tasks
            .is_empty()
    );
    let long = [
        "s".repeat(32),
        "s".repeat(32),
        "s".repeat(32),
        "s".repeat(30),
    ]
    .join("/");
    assert_eq!(long.len(), 129);
    assert!(
        after(&[&format!("state=working:id={long}")])
            .tasks
            .is_empty()
    );
    // A discarded report changes nothing that was there.
    let status = after(&["state=done", &format!("state=working:msg={}", big(2736))]);
    assert_eq!(status.state, SessionState::Done);
}

#[test]
fn records_are_capped_and_the_least_recently_updated_goes() {
    let mut term = Terminal::new(80, 24, 0);
    for index in 0..256 {
        term.feed(&osc(&format!("state=idle:id=t{index}")), true, 0);
    }
    term.feed(&osc("state=idle:id=t0"), true, 0);
    term.feed(&osc("state=idle:id=new"), true, 0);
    let tasks = term.status().tasks;
    assert_eq!(tasks.len(), 256);
    assert!(tasks.contains_key("t0"), "t0 was refreshed");
    assert!(!tasks.contains_key("t1"), "t1 was the oldest");
    assert!(tasks.contains_key("new"));
}

#[test]
fn a_report_replaces_its_record_whole() {
    let status = after(&["state=working:progress=10:msg=aGk=", "state=working"]);
    let root = status.tasks.get("").unwrap();
    assert_eq!((root.progress, root.message.as_deref()), (None, None));
}

#[test]
fn a_replay_brings_back_the_question_and_its_words() {
    for words in ["aA==", "aGk=", "aGk/", "7JiIPw=="] {
        let said = after(&[
            &format!("state=blocked:kind=permission:msg={words}"),
            "state=working:id=a",
        ]);
        assert!(said.message.is_some(), "{words}");
        let mut term = Terminal::new(80, 24, 0);
        term.feed(&said.replay(), false, 0);
        assert_eq!(term.status(), said, "{words}");
    }
}

#[test]
fn aggregation() {
    let state = |reports: &[&str]| after(reports).state;
    // The reason this crate exists: the root saying done while a sub-task still works is not idle.
    assert_eq!(
        state(&["state=working:id=build/1", "state=done"]),
        SessionState::Working,
        "root done + child working"
    );
    assert_eq!(
        state(&["state=idle", "state=working:id=a/b/c"]),
        SessionState::Working,
        "root idle + grandchild working"
    );
    assert_eq!(
        state(&["state=blocked:id=a", "state=working:id=b", "state=error"]),
        SessionState::Blocked,
        "a question wins, whatever runs beside it"
    );
    assert_eq!(
        state(&["state=working:id=a", "state=blocked", "state=error:id=b"]),
        SessionState::Blocked,
        "the root's own question too"
    );
    assert_eq!(
        state(&["state=working:id=a", "state=error", "state=done:id=b"]),
        SessionState::Working,
        "then working"
    );
    assert_eq!(
        state(&["state=error:id=a", "state=done"]),
        SessionState::Error,
        "then error"
    );
    assert_eq!(
        state(&["state=done", "state=idle:id=a"]),
        SessionState::Done,
        "otherwise the root"
    );
    assert_eq!(
        state(&["state=idle", "state=done:id=a"]),
        SessionState::Idle,
        "otherwise the root"
    );
    assert_eq!(
        state(&["state=done:id=a", "state=idle:id=b"]),
        SessionState::Done,
        "no root: done before idle"
    );
    assert_eq!(
        state(&["state=idle:id=a"]),
        SessionState::Idle,
        "no root, one child"
    );
    // The child that finishes hands the session back to the root.
    assert_eq!(
        state(&[
            "state=working:id=build/1",
            "state=done",
            "state=done:id=build/1"
        ]),
        SessionState::Done
    );

    let status = after(&[
        "state=done:app=tongs",
        "state=blocked:id=tool/1:kind=question:msg=aGk=",
    ]);
    assert_eq!(status.state, SessionState::Blocked);
    assert_eq!(status.blocked_kind, Some(BlockedKind::Question));
    assert_eq!(status.message.as_deref(), Some("hi"));
    assert_eq!(
        status.app.as_deref(),
        Some("tongs"),
        "app is inherited from the nearest ancestor that names one"
    );
    assert_eq!(status.tasks.len(), 2);
}

#[test]
fn clear() {
    let ids = |reports: &[&str]| after(reports).tasks.keys().cloned().collect::<Vec<_>>();
    let base = [
        "state=idle",
        "state=working:id=a",
        "state=working:id=a/b",
        "state=working:id=ab",
    ];
    let with = |last: &'static str| base.iter().copied().chain([last]).collect::<Vec<_>>();
    assert_eq!(
        ids(&with("state=clear:id=a/b")),
        ["", "a", "ab"],
        "clear removes the id"
    );
    assert_eq!(
        ids(&with("state=clear:id=a")),
        ["", "ab"],
        "and everything beneath it, but not a sibling with the prefix"
    );
    assert_eq!(
        ids(&with("state=clear")),
        Vec::<String>::new(),
        "on the root, every record"
    );
    assert_eq!(
        ids(&with("state=clear:id=nope")),
        ["", "a", "a/b", "ab"],
        "clearing what is not there is fine"
    );

    let status = after(&["state=working", "state=clear"]);
    assert_eq!(
        status.state,
        SessionState::Unknown,
        "after clear the program says nothing: unknown, not idle"
    );
    assert_eq!(status.source, StatusSource::Osc7501);
    assert_eq!(
        after(&["state=working:id=a", "state=idle", "state=clear:id=a"]).state,
        SessionState::Idle
    );
}

#[test]
fn status_effects_are_emitted_on_change_only() {
    let mut term = Terminal::new(80, 24, 0);
    let statuses = |effects: Vec<Effect>| {
        effects
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Status(status) => Some(status.state),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        statuses(term.feed(&osc("state=working"), true, 0)),
        [SessionState::Working]
    );
    assert_eq!(
        statuses(term.feed(&osc("state=working"), true, 0)),
        [],
        "the same report again"
    );
    assert_eq!(
        statuses(term.feed(&osc("state=working:progress=5"), true, 0)).len(),
        1,
        "progress is a change"
    );
    assert_eq!(
        statuses(term.feed(&osc("state=bogus"), true, 0)),
        [],
        "a discarded report"
    );
    assert_eq!(
        statuses(term.feed(&osc("?"), true, 0)),
        [],
        "the query is not a report"
    );
    let both = [osc("state=done"), osc("state=idle")].concat();
    assert_eq!(
        statuses(term.feed(&both, false, 0)),
        [SessionState::Done, SessionState::Idle],
        "also for history"
    );
}

#[test]
fn osc_133_is_a_running_command_between_c_and_d() {
    let mut term = Terminal::new(80, 24, 0);
    let mut marks = Vec::new();
    let mut states = Vec::new();
    for mark in ["A", "B", "C", "D;0", "A", "C", "D;130", "D"] {
        for effect in term.feed(format!("\x1b]133;{mark}\x07").as_bytes(), true, 0) {
            if let Effect::PromptMark(mark) = effect {
                marks.push(mark);
            }
        }
        states.push(term.status().state);
        assert_eq!(term.status().source, StatusSource::Osc133);
    }
    use PromptMark::{CommandEnd, CommandStart, OutputStart, PromptStart};
    assert_eq!(
        marks,
        [
            PromptStart,
            CommandStart,
            OutputStart,
            CommandEnd { exit_code: Some(0) },
            PromptStart,
            OutputStart,
            CommandEnd {
                exit_code: Some(130)
            },
            CommandEnd { exit_code: None },
        ]
    );
    use SessionState::{Idle, Working};
    assert_eq!(
        states,
        [Idle, Idle, Working, Idle, Idle, Working, Idle, Idle]
    );
}

#[test]
fn osc_133_counts_only_until_a_7501_report_is_seen() {
    let mut term = Terminal::new(80, 24, 0);
    term.feed(b"\x1b]133;C\x07", true, 0);
    assert_eq!(
        (term.status().state, term.status().source),
        (SessionState::Working, StatusSource::Osc133)
    );
    term.feed(&osc("state=idle"), true, 0);
    assert_eq!(
        (term.status().state, term.status().source),
        (SessionState::Idle, StatusSource::Osc7501)
    );
    term.feed(b"\x1b]133;D;0\x07\x1b]133;C\x07", true, 0);
    assert_eq!(
        (term.status().state, term.status().source),
        (SessionState::Idle, StatusSource::Osc7501)
    );
}

#[test]
fn a_new_shell_prompt_drops_working_and_blocked_records() {
    // The protocol: the program that was working is gone when the shell draws its prompt; done and error stay.
    let mut term = Terminal::new(80, 24, 0);
    for report in [
        "state=working:id=a",
        "state=blocked:id=b",
        "state=error:id=c",
        "state=done",
    ] {
        term.feed(&osc(report), true, 0);
    }
    term.feed(b"\x1b]133;A\x07", true, 0);
    let status = term.status();
    assert_eq!(status.tasks.keys().collect::<Vec<_>>(), ["", "c"]);
    assert_eq!(status.state, SessionState::Error);
}

#[test]
fn a_full_reset_forgets_what_the_stream_said() {
    let mut term = Terminal::new(80, 24, 0);
    term.feed(&osc("state=working"), true, 0);
    term.feed(b"\x1b[!p", true, 0);
    assert_eq!(
        term.status().state,
        SessionState::Working,
        "a soft reset keeps the records"
    );
    let effects = term.feed(b"\x1bc", true, 0);
    assert_eq!(term.status(), ProgramStatus::default());
    assert!(effects.contains(&Effect::Status(ProgramStatus::default())));
}

#[test]
fn an_explicit_report_outranks_the_stream() {
    let mut term = Terminal::new(80, 24, 0);
    term.feed(&osc("state=working:id=build"), true, 0);
    let effects = term.report(Some(TaskStatus::new(TaskState::Idle)));
    let status = term.status();
    assert_eq!(
        (status.state, status.source),
        (SessionState::Idle, StatusSource::Reported)
    );
    assert_eq!(effects, [Effect::Status(status.clone())]);
    assert_eq!(status.tasks.len(), 1, "the 7501 records are still shown");
    assert_eq!(
        term.report(Some(TaskStatus::new(TaskState::Idle))),
        [],
        "the same report again changes nothing"
    );
    term.feed(b"\x1bc", true, 0);
    assert_eq!(
        term.status().source,
        StatusSource::Reported,
        "a reset in the stream does not withdraw it"
    );
    term.feed(&osc("state=working"), true, 0);
    term.report(None);
    assert_eq!(
        (term.status().state, term.status().source),
        (SessionState::Working, StatusSource::Osc7501)
    );
}

#[test]
fn a_checkpointed_status_can_be_taken_back() {
    let mut blocked = TaskStatus::new(TaskState::Blocked);
    blocked.kind = Some(BlockedKind::Auth);
    blocked.message = Some("log in".to_owned());
    let setups: [&dyn Fn(&mut Terminal); 5] = [
        &|_| {},
        &|term| drop(term.feed(b"\x1b]133;A\x07\x1b]133;C\x07", true, 0)),
        &|term| {
            drop(
                term.feed(
                    &[
                        osc("state=done:app=x"),
                        osc("state=working:id=a/b:progress=3:msg=aGk="),
                    ]
                    .concat(),
                    true,
                    0,
                ),
            )
        },
        &|term| {
            drop(term.feed(
                &[osc("state=working"), osc("state=clear")].concat(),
                true,
                0,
            ))
        },
        &|term| {
            term.feed(&osc("state=working:id=t"), true, 0);
            term.report(Some(blocked.clone()));
        },
    ];
    for (index, setup) in setups.iter().enumerate() {
        let mut original = Terminal::new(80, 24, 0);
        setup(&mut original);
        let mut restored = Terminal::new(80, 24, 0);
        restored.restore_status(&original.status());
        assert_eq!(restored.status(), original.status(), "setup {index}");
        // And it goes on from there the same way.
        for term in [&mut original, &mut restored] {
            term.feed(&osc("state=error:id=late"), true, 0);
        }
        assert_eq!(
            restored.status(),
            original.status(),
            "setup {index}, continued"
        );
    }
}

/// Whatever a program and its shell have said: after a replay in a new terminal the states, how they are known and the
/// question are the same, and stay so whatever comes next.
#[test]
fn a_replay_says_the_same_as_the_stream_did() {
    let mut said = Vec::new();
    for mark in ["A", "B", "C", "D;1"] {
        said.push(format!("\x1b]133;{mark}\x07").into_bytes());
    }
    for id in ["", "id=a:", "id=a/b:", "id=b:"] {
        for state in [
            "idle",
            "working",
            "done",
            "error",
            "clear",
            "blocked",
            "blocked:kind=auth:msg=aGk=",
        ] {
            said.push(osc(&format!("{id}state={state}")));
        }
    }
    let mut seed = 1u64;
    let mut random = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 20) as usize % below
    };
    let known = |term: &Terminal| {
        let status = term.status();
        let tasks: Vec<_> = status
            .tasks
            .into_iter()
            .map(|(id, task)| (id, task.state, task.kind))
            .collect();
        let question = status.message;
        (
            status.state,
            status.source,
            status.blocked_kind,
            question,
            tasks,
        )
    };
    for _ in 0..20_000 {
        let mut original = Terminal::new(20, 5, 0);
        let mut stream = Vec::new();
        for _ in 0..random(7) {
            stream.extend_from_slice(&said[random(said.len())]);
        }
        original.feed(&stream, true, 0);
        let mut replayed = Terminal::new(20, 5, 0);
        replayed.feed(&original.status().replay(), false, 0);
        assert_eq!(
            known(&replayed),
            known(&original),
            "{}",
            stream.escape_ascii()
        );
        for term in [&mut original, &mut replayed] {
            term.feed(b"\x1b]133;A\x07\x1b]133;C\x07", true, 0);
        }
        assert_eq!(
            known(&replayed),
            known(&original),
            "{}, continued",
            stream.escape_ascii()
        );
    }
}
