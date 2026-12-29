//! The snapshot is a checkpoint: it rebuilds the screen, and the stream goes on from it as from the original.

mod common;

use common::{Run, assert_links, assert_restored, assert_same, links, run, view};
use proptest::prelude::*;
use tarae_vt::{SnapshotOpts, Terminal, TextOpts};

const SCROLLBACK: usize = 200;

fn config() -> ProptestConfig {
    common::config(1500)
}

fn printable(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).escape_debug().to_string()
}

/// The same without what opens a link that is open already, which makes another one of it. A cell that is painted once more
/// for a cursor that is about to wrap is in one of its own in the copy, so the copy's snapshot has more of these.
fn links_opened_once(snapshot: &[u8]) -> String {
    let snapshot = std::str::from_utf8(snapshot).unwrap();
    let mut pieces = snapshot.split("\x1b]8;");
    let mut out = pieces.next().unwrap_or("").to_owned();
    let mut open = "";
    for piece in pieces {
        let (link, rest) = piece.split_once("\x1b\\").unwrap();
        if link != std::mem::replace(&mut open, link) {
            out.push_str(&format!("\x1b]8;{link}\x1b\\"));
        }
        out.push_str(rest);
    }
    printable(out.as_bytes())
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
        assert_links(&a, &b, 0, &printable(&snapshot))?;
        if exact {
            let again = b.snapshot(SnapshotOpts::default());
            prop_assert_eq!(links_opened_once(&snapshot), links_opened_once(&again), "the snapshot of the copy");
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
        assert_links(&a, &b, SCROLLBACK, &printable(&snapshot))?;
        if exact {
            prop_assert_eq!(a.text(lines), b.text(lines), "history unwrapped, from snapshot {}", printable(&snapshot));
            prop_assert_eq!(links_opened_once(&snapshot), links_opened_once(&b.snapshot(opts)), "the snapshot of the copy");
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

const ALL: SnapshotOpts = SnapshotOpts {
    history_lines: usize::MAX,
};

const OPEN: &str = "\x1b]8;;https://example.com/a\x1b\\";
const CLOSE: &str = "\x1b]8;;\x1b\\";

fn fed(cols: u16, rows: u16, bytes: &str) -> Terminal {
    let mut term = Terminal::new(cols, rows, SCROLLBACK);
    term.feed(bytes.as_bytes(), false, 0);
    term
}

/// A copy of `term`, made from its snapshot.
fn copy_of(term: &Terminal) -> Terminal {
    let (cols, rows) = term.size();
    let mut copy = Terminal::new(cols, rows, SCROLLBACK);
    copy.feed(&term.snapshot(ALL), false, 0);
    copy
}

fn linked(term: &Terminal) -> usize {
    links(term, SCROLLBACK).iter().flatten().count()
}

/// Each case has links in so many cells. The copy has the same, and where one link goes on from cell to cell, so it does there.
#[test]
fn links_come_back() {
    let rows = "row\r\n".repeat(20);
    let long = "x".repeat(25);
    let cases = [
        ("plain", format!("a {OPEN}link{CLOSE} b"), 4),
        (
            "with an id, in two pieces",
            "\x1b]8;id=x;u:v;w\x07one\x1b]8;;\x07 \x1b]8;id=x;u:v;w\x07two\x1b]8;;\x07".to_owned(),
            6,
        ),
        ("over three rows", format!("{OPEN}{long}{CLOSE}."), 25),
        (
            "up to the last column",
            format!("{OPEN}{}\r", &long[..20]),
            20,
        ),
        (
            "over a line break",
            format!("{OPEN}{}\r\nmore{CLOSE}", &long[..10]),
            14,
        ),
        (
            "a wide character that went to the next row",
            format!("{OPEN}123456789\u{d55c}{CLOSE}"),
            12,
        ),
        (
            "in the scrollback",
            format!("{OPEN}above{CLOSE}\r\n{rows}"),
            5,
        ),
        (
            "over rows of the scrollback",
            format!("{OPEN}{long}{CLOSE}\r\n{rows}"),
            25,
        ),
        (
            "only blanks, in the scrollback",
            format!("{OPEN}  \x1b[41m  {CLOSE}\x1b[m\r\n{rows}"),
            4,
        ),
        (
            "two that touch and lead to the same place",
            format!("{OPEN}one{OPEN}two{CLOSE}"),
            6,
        ),
        (
            "two that touch over the end of a row",
            format!("{OPEN}1234567890{OPEN}two{CLOSE}"),
            13,
        ),
        (
            "blanks at the end of a row",
            format!("a{OPEN}   {CLOSE}"),
            3,
        ),
        (
            "in more than one pen",
            format!("{OPEN}a\x1b[1mb\x1b[0mc{CLOSE}"),
            3,
        ),
        (
            "in clusters",
            format!("\x1b[?2027h{OPEN}\u{1f1f0}\u{1f1f7}\u{1f1f0}\u{1f1f7}{CLOSE}"),
            4,
        ),
    ];
    for (name, bytes, cells) in cases {
        let term = fed(10, 6, &bytes);
        assert_eq!(linked(&term), cells, "{name}");
        let copy = copy_of(&term);
        assert_eq!(links(&copy, SCROLLBACK), links(&term, SCROLLBACK), "{name}");
        assert_eq!(view(&copy), view(&term), "{name}");
        assert_eq!(copy.snapshot(ALL), term.snapshot(ALL), "{name}");
    }
}

#[test]
fn links_under_the_alternate_screen_come_back_when_the_program_leaves_it() {
    let main = format!("{OPEN}{}\x1b[?1049h", "main ".repeat(20));
    let mut term = fed(10, 4, &format!("{main}\x1b[H{CLOSE}x\x1b]8;id=1;b\x07alt"));
    let mut copy = copy_of(&term);
    assert_eq!(links(&copy, 0), links(&term, 0));
    assert_eq!(links(&term, 0).iter().flatten().count(), 3);
    for it in [&mut term, &mut copy] {
        // The link that was open on the main screen is open again.
        it.feed(b"\x1b[?1049lgoes on", false, 0);
    }
    assert_eq!(view(&copy), view(&term));
    assert_eq!(linked(&term), 107);
    assert_eq!(links(&copy, SCROLLBACK), links(&term, SCROLLBACK));
}

#[test]
fn text_goes_on_in_the_link_that_was_open() {
    let id = "\x1b]8;id=1;b\x1b\\";
    let cases = [
        ("at the cursor", format!("{OPEN}ab"), "cd", 4),
        ("with an id", format!("{id}ab"), "cd", 4),
        ("before any text", OPEN.to_owned(), "\x1b[0mcd", 2),
        ("at the end of a row", format!("{OPEN}1234567890"), "cd", 12),
        (
            "at the saved cursor",
            format!("{OPEN}ab\x1b7{CLOSE}cd"),
            "\x1b8xyz",
            5,
        ),
        (
            "another at the saved cursor",
            format!("{OPEN}ab\x1b7{id}cd"),
            "ef\x1b8xyz",
            6,
        ),
        ("nowhere", format!("{OPEN}ab{CLOSE}"), "cd", 2),
    ];
    for (name, before, after, cells) in cases {
        let mut term = fed(10, 4, &before);
        let mut copy = copy_of(&term);
        for it in [&mut term, &mut copy] {
            it.feed(after.as_bytes(), false, 0);
        }
        assert_eq!(view(&copy), view(&term), "{name}");
        assert_eq!(linked(&copy), cells, "{name}");
    }
}

#[test]
fn a_snapshot_ends_the_link_that_was_open_where_it_is_painted() {
    let mut copy = fed(10, 2, OPEN);
    copy.feed(&fed(10, 2, "ab").snapshot(ALL), false, 0);
    copy.feed(b"cd", false, 0);
    assert_eq!(linked(&copy), 0);
}

/// A program can have a long target on each cell. The newest links are kept, up to a megabyte, and the text of all.
#[test]
fn links_have_a_budget_that_goes_to_the_newest() {
    let uri = "u".repeat(2000);
    let term = fed(10, 5, &format!("\x1b]8;;{uri}\x1b\\x").repeat(1000));
    let size = term.snapshot(ALL).len();
    assert!(
        (1_000_000..(1 << 20) + 10_000).contains(&size),
        "{size} bytes"
    );
    let copy = copy_of(&term);
    let text = TextOpts {
        history_lines: SCROLLBACK,
        unwrap: false,
    };
    assert_eq!(copy.text(text), term.text(text));
    let kept = links(&copy, SCROLLBACK);
    let first = kept.iter().position(Option::is_some).unwrap();
    assert!(first > 0 && first.is_multiple_of(10), "{first}");
    assert_eq!(kept[first..], links(&term, SCROLLBACK)[first..]);

    // One that goes on over many rows is sent once.
    let term = fed(10, 5, &format!("\x1b]8;;{uri}\x1b\\{}", "x".repeat(1000)));
    let small = term.snapshot_within(ALL, 0, 2100, usize::MAX);
    assert!(small.len() < 10_000);
    assert_eq!(small, term.snapshot(ALL));
}

#[test]
fn links_are_left_out_where_there_is_no_room_for_them() {
    let term = fed(10, 5, &format!("{OPEN}{}", "x".repeat(200)));
    let with = term.snapshot(ALL);
    let within = |room| term.snapshot_within(ALL, 0, 1000, room);
    assert_eq!(within(with.len()), with);
    let without = fed(10, 5, &"x".repeat(200)).snapshot(ALL);
    assert_eq!(within(with.len() - 1), without);
    // The rest is there also if there is no room for that.
    assert_eq!(within(0), without);
}

/// U+009C ends a sequence in some terminals. Without it the link would lead elsewhere, so there is none.
#[test]
fn a_link_that_would_not_arrive_as_it_is_is_left_out() {
    let mut term = fed(
        40,
        2,
        "\x1b]8;;a\u{9c}b\x07one\x1b]8;id=\u{9b}m;c\x07two\x1b]8;id=1;d\x07three",
    );
    // More than a link can have, as each of these bytes is replaced by a character of three.
    term.feed(b"\x1b]8;;", false, 0);
    term.feed(&[0xff; 2000], false, 0);
    term.feed(b"\x07four", false, 0);
    assert_eq!(linked(&term), 15);
    let snapshot = String::from_utf8(term.snapshot(ALL)).unwrap();
    assert!(!snapshot.contains(|ch| ('\u{80}'..'\u{a0}').contains(&ch)));
    let copy = copy_of(&term);
    assert_eq!(
        copy.text(TextOpts::default()),
        term.text(TextOpts::default())
    );
    let kept: Vec<_> = links(&copy, 0).into_iter().flatten().collect();
    let expected = [false, true, true, true, true];
    assert_eq!(
        kept,
        expected.map(|on| ("1".to_owned(), "d".to_owned(), on))
    );
}
