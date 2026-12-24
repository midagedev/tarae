//! The snapshot is a checkpoint: it rebuilds the screen, and the stream goes on from it as from the original.

mod common;

use common::{Run, assert_restored, assert_same, run, view};
use proptest::prelude::*;
use tarae_vt::{SnapshotOpts, Terminal, TextOpts};

const SCROLLBACK: usize = 200;

fn config() -> ProptestConfig {
    common::config(1500)
}

fn printable(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).escape_debug().to_string()
}

proptest! {
    #![proptest_config(config())]

    /// A → snapshot → fresh B: same cells, cursor, modes, title, screen; and B's snapshot is A's.
    /// Then the same tail into both: still the same, so the snapshot carried the state that decides where
    /// later bytes land (pen, pending wrap, saved cursor, scrolling region, origin, the hidden main screen).
    /// A twin of A that was never snapshotted shows taking a snapshot disturbs nothing.
    #[test]
    fn round_trip_and_continuation(run in run(0.3, 12)) {
        let Run { first, chunks, tail } = run;
        let mut a = Terminal::new(first.0, first.1, SCROLLBACK);
        let mut twin = Terminal::new(first.0, first.1, SCROLLBACK);
        for (bytes, resize) in &chunks {
            for term in [&mut a, &mut twin] {
                term.feed(bytes, false, 0);
                if let Some((cols, rows)) = resize {
                    term.resize(*cols, *rows);
                }
            }
        }
        let snapshot = a.snapshot(SnapshotOpts::default());
        let (cols, rows) = a.size();
        let mut b = Terminal::new(cols, rows, SCROLLBACK);
        b.feed(&snapshot, false, 0);
        let exact = assert_restored(&view(&a), &view(&b), &format!("after snapshot {}", printable(&snapshot)))?;
        if exact {
            let again = b.snapshot(SnapshotOpts::default());
            prop_assert_eq!(printable(&snapshot), printable(&again), "the snapshot of the copy");
        }

        for term in [&mut a, &mut twin, &mut b] {
            term.feed(&tail, false, 0);
        }
        assert_same(&view(&a), &view(&twin), "taking a snapshot changed the terminal")?;
        assert_restored(&view(&a), &view(&b), &format!("after the tail, from snapshot {}", printable(&snapshot)))?;
    }

    /// With history: the scrollback text comes back too, and still the same after more output scrolls.
    #[test]
    fn round_trip_with_history(run in run(0.3, 20)) {
        let Run { first, chunks, tail } = run;
        let mut a = Terminal::new(first.0, first.1, SCROLLBACK);
        for (bytes, _) in &chunks {
            a.feed(bytes, false, 0);
        }
        let opts = SnapshotOpts { history_lines: SCROLLBACK };
        let snapshot = a.snapshot(opts);
        let mut b = Terminal::new(first.0, first.1, SCROLLBACK);
        b.feed(&snapshot, false, 0);
        let rows = TextOpts { history_lines: SCROLLBACK, unwrap: false };
        let lines = TextOpts { history_lines: SCROLLBACK, unwrap: true };
        let exact = assert_restored(&view(&a), &view(&b), &format!("after snapshot {}", printable(&snapshot)))?;
        prop_assert_eq!(a.history_len(), b.history_len(), "history length, from snapshot {}", printable(&snapshot));
        prop_assert_eq!(a.text(rows), b.text(rows), "history, from snapshot {}", printable(&snapshot));
        if exact {
            prop_assert_eq!(a.text(lines), b.text(lines), "history unwrapped, from snapshot {}", printable(&snapshot));
            prop_assert_eq!(printable(&snapshot), printable(&b.snapshot(opts)), "the snapshot of the copy");
        }
        for term in [&mut a, &mut b] {
            term.feed(&tail, false, 0);
            term.feed(b"\x1b[?1049l", false, 0);
        }
        assert_restored(&view(&a), &view(&b), "after the tail")?;
        if exact {
            // A lost soft-wrap mark changes how many rows `CSI 2 J` moves into the scrollback.
            prop_assert_eq!(a.text(rows), b.text(rows), "history after the tail");
        }
    }
}

/// A step of a hand-written case.
enum Step {
    Feed(&'static str),
    Resize(u16, u16),
}
use Step::{Feed, Resize};

/// A name, the first size, what happens, and a tail.
type Case = (&'static str, (u16, u16), &'static [Step], &'static str);

/// States the properties above found a snapshot getting wrong, kept as plain cases: each is rebuilt from its
/// snapshot, and takes the same tail the same way afterwards.
#[test]
fn states_that_were_once_lost() {
    let cases: &[Case] = &[
        (
            "erase display on an empty screen",
            (10, 3),
            &[Feed("\x1b[2Jx")],
            "y",
        ),
        (
            "a wide character pushed to the next row",
            (5, 3),
            &[Feed("abcd한")],
            "\x1b[2J",
        ),
        (
            "the same, and the screen two columns wide",
            (2, 1),
            &[Feed(",한")],
            "z",
        ),
        (
            "the same, its second half erased since",
            (2, 1),
            &[Feed("a한\x1b[J")],
            "z",
        ),
        (
            "half a wide character at the end of a wrapped row",
            (2, 5),
            &[Feed("\x1b[30m한a\x1b[F\x1b[1K")],
            "_X한한",
        ),
        (
            "a pushed wide character, erased to half, on a wrapped row",
            (2, 3),
            &[Feed("é한AA,\x1b[E\x1b[12A\x1b[1K")],
            "q",
        ),
        (
            "about to wrap behind a wide character in three columns, under a pushed one",
            (3, 11),
            &[Feed(
                "\x1b[2;2Ha _,_aaaaaAa0aA_a_a00 漢字\x1b[11;2H\x1b[X한",
            )],
            "q",
        ),
        (
            "about to wrap on a wrapped row",
            (4, 3),
            &[Feed("abcdefgh\x1b[1;4H\x1b[1;3Hcd")],
            "Z",
        ),
        (
            "a pen background when the alternate screen comes up",
            (6, 3),
            &[Feed("\x1b[41m\x1b[?1049hq")],
            "\x1b[?1049l!",
        ),
        (
            "keyboard flags set without a push",
            (6, 3),
            &[Feed("\x1b[=5;1u")],
            "\x1b[<u",
        ),
        (
            "keyboard flags of the screen that is not up",
            (6, 3),
            &[Feed("\x1b[?1049h\x1b[>3u\x1b[?1049l")],
            "\x1b[?1049h",
        ),
        (
            "a region of one row",
            (6, 3),
            &[Feed("a\r\nb\r\nc\x1b[3;3r")],
            "\n\n",
        ),
        (
            "the main cursor after the screen shrank under the alternate one",
            (23, 3),
            &[Feed("a 0a_00\x1b[?1049h"), Resize(7, 4)],
            "\x1b[?1049l\x1b8 ",
        ),
        (
            "a coloured clear, then a wider screen",
            (4, 2),
            &[Feed("\n\x1b[41m\x1b[M\n\x1b[m"), Resize(12, 6)],
            "\x1b[3L\x1b[2J\x1b[H\x1b[5L",
        ),
        (
            "line drawing in the saved cursor",
            (8, 2),
            &[Feed("\x1b(0\x1b7\x1b(Bq")],
            "\x1b8q",
        ),
        (
            "origin mode inside a region",
            (8, 6),
            &[Feed("1\r\n2\r\n3\x1b[2;4r\x1b[?6h\x1b[2;3H")],
            "x\x1b[H^",
        ),
        (
            "origin mode in the saved cursor",
            (8, 6),
            &[Feed(
                "1\r\n2\x1b[2;4r\x1b[?6h\x1b[2;3H\x1b7\x1b[?6l\x1b[5;1H",
            )],
            "x\x1b8y\x1b[Hz",
        ),
        (
            "origin mode in the main screen's saved cursor",
            (8, 6),
            &[Feed("\x1b[2;4r\x1b[?6h\x1b[2;3H\x1b[?1049hq\x1b[?6l")],
            "\x1b[?1049lx\x1b[Hy",
        ),
        (
            "British and line drawing beside each other",
            (8, 2),
            &[Feed("\x1b(A\x1b)0#")],
            "#\x0eq\x0f#",
        ),
        (
            "a heart printed narrow, and a flag and a family as one",
            (12, 2),
            &[Feed("❤\u{fe0f}\x1b[?2027h🇰🇷👩\u{200d}💻\x1b[?2027l")],
            "🇰🇷",
        ),
        (
            "two half flags that are not one",
            (12, 2),
            &[Feed("🇰\x1b[1;2H🇷\x1b[?2027h")],
            "🇰🇷",
        ),
        (
            "about to wrap on a wrapped row, without autowrap",
            (4, 3),
            &[Feed("abcdefgh\x1b[1;4H\x1b[1;3Hcd\x1b7\x1b[?7l")],
            "Z\x1b[?7h\x1b8Z",
        ),
        (
            "insert mode and no autowrap",
            (5, 2),
            &[Feed("abcde\x1b[4h\x1b[?7l\x1b[1;2H")],
            "XYZ123",
        ),
    ];
    for (name, size, steps, tail) in cases {
        let mut a = Terminal::new(size.0, size.1, SCROLLBACK);
        for step in *steps {
            match step {
                Feed(bytes) => drop(a.feed(bytes.as_bytes(), false, 0)),
                Resize(cols, rows) => a.resize(*cols, *rows),
            }
        }
        let opts = SnapshotOpts {
            history_lines: SCROLLBACK,
        };
        let snapshot = a.snapshot(opts);
        let (cols, rows) = a.size();
        let mut b = Terminal::new(cols, rows, SCROLLBACK);
        let effects = b.feed(&snapshot, true, 0);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, tarae_vt::Effect::Reply(_))),
            "{name}: a snapshot asks nothing"
        );
        let what = format!("{name}: from {}", printable(&snapshot));
        assert_restored(&view(&a), &view(&b), &what).expect("rebuilt");
        assert_eq!(b.snapshot(opts), snapshot, "{name}: the copy's snapshot");
        let all = TextOpts {
            history_lines: SCROLLBACK,
            unwrap: true,
        };
        assert_eq!(b.text(all), a.text(all), "{name}: with history");
        a.feed(tail.as_bytes(), false, 0);
        b.feed(tail.as_bytes(), false, 0);
        assert_same(&view(&a), &view(&b), &format!("{name}: after the tail"))
            .expect("the same after the tail");
    }
}

/// Some terminals take U+009C for the end of the title and U+009B for the start of a sequence, also in UTF-8.
#[test]
fn a_title_brings_no_control_characters() {
    let mut term = Terminal::new(10, 2, 0);
    term.feed("\x1b]2;a\u{9c}b\u{9b}31m\x7f c\x07".as_bytes(), true, 0);
    assert_eq!(term.title(), "ab31m c");
    let snapshot = term.snapshot(SnapshotOpts::default());
    let snapshot = String::from_utf8(snapshot).unwrap();
    assert!(snapshot.contains("\x1b]2;ab31m c\x1b\\"), "{snapshot:?}");
}
