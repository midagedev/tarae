//! The replies a terminal owes a program: each query answered once, in stream order, and only when live.

use tarae_vt::{DefaultColors, Effect, Terminal};

fn replies(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Reply(bytes) => {
                Some(String::from_utf8(bytes.clone()).expect("replies are ASCII"))
            }
            _ => None,
        })
        .collect()
}

fn ask(setup: &[u8], query: &[u8]) -> Vec<String> {
    let mut term = Terminal::new(80, 24, 100);
    term.feed(setup, false, 0);
    replies(&term.feed(query, true, 1))
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A name, what is fed first, the query, and the replies it owes.
type Case<'a> = (&'a str, &'a [u8], &'a [u8], &'a [&'a str]);

#[test]
fn every_query_gets_its_reply() {
    let xtversion = format!("\x1bP>|tarae {VERSION}\x1b\\");
    let cases: &[Case<'_>] = &[
        ("DA1", b"", b"\x1b[c", &["\x1b[?62;22c"]),
        ("DA1 with explicit 0", b"", b"\x1b[0c", &["\x1b[?62;22c"]),
        ("DA2", b"", b"\x1b[>c", &["\x1b[>1;0;0c"]),
        ("DSR status", b"", b"\x1b[5n", &["\x1b[0n"]),
        ("cursor position, home", b"", b"\x1b[6n", &["\x1b[1;1R"]),
        (
            "cursor position, moved",
            b"\x1b[5;10H",
            b"\x1b[6n",
            &["\x1b[5;10R"],
        ),
        (
            "cursor position after text in the same chunk",
            b"",
            b"ab\r\ncde\x1b[6n",
            &["\x1b[2;4R"],
        ),
        (
            "cursor position sees only what precedes it",
            b"",
            b"ab\x1b[6ncd",
            &["\x1b[1;3R"],
        ),
        ("DECXCPR", b"\x1b[3;4H", b"\x1b[?6n", &["\x1b[?3;4R"]),
        (
            "DECRQM bracketed paste, reset",
            b"",
            b"\x1b[?2004$p",
            &["\x1b[?2004;2$y"],
        ),
        (
            "DECRQM bracketed paste, set",
            b"\x1b[?2004h",
            b"\x1b[?2004$p",
            &["\x1b[?2004;1$y"],
        ),
        (
            "DECRQM set in the same chunk",
            b"",
            b"\x1b[?2004h\x1b[?2004$p\x1b[?2004l\x1b[?2004$p",
            &["\x1b[?2004;1$y", "\x1b[?2004;2$y"],
        ),
        (
            "DECRQM synchronized output",
            b"\x1b[?2026h",
            b"\x1b[?2026$p",
            &["\x1b[?2026;1$y"],
        ),
        (
            "DECRQM alternate screen",
            b"\x1b[?1049h",
            b"\x1b[?1049$p",
            &["\x1b[?1049;1$y"],
        ),
        (
            "DECRQM focus reporting",
            b"\x1b[?1004h",
            b"\x1b[?1004$p",
            &["\x1b[?1004;1$y"],
        ),
        (
            "DECRQM cursor visible",
            b"\x1b[?25l",
            b"\x1b[?25$p",
            &["\x1b[?25;2$y"],
        ),
        (
            "DECRQM mouse",
            b"\x1b[?1002h",
            b"\x1b[?1000$p\x1b[?1002$p",
            &["\x1b[?1000;2$y", "\x1b[?1002;1$y"],
        ),
        (
            "DECRQM unknown mode",
            b"",
            b"\x1b[?9999$p",
            &["\x1b[?9999;0$y"],
        ),
        (
            "DECRQM ANSI insert mode",
            b"\x1b[4h",
            b"\x1b[4$p",
            &["\x1b[4;1$y"],
        ),
        ("XTVERSION", b"", b"\x1b[>q", &[&xtversion]),
        ("kitty keyboard, legacy", b"", b"\x1b[?u", &["\x1b[?0u"]),
        (
            "kitty keyboard, pushed",
            b"\x1b[>1u",
            b"\x1b[?u",
            &["\x1b[?1u"],
        ),
        (
            "kitty keyboard, pushed then popped",
            b"\x1b[>5u",
            b"\x1b[?u\x1b[<1u\x1b[?u",
            &["\x1b[?5u", "\x1b[?0u"],
        ),
        (
            "foreground colour, BEL",
            b"",
            b"\x1b]10;?\x07",
            &["\x1b]10;rgb:d8d8/d8d8/d8d8\x07"],
        ),
        (
            "background colour, ST",
            b"",
            b"\x1b]11;?\x1b\\",
            &["\x1b]11;rgb:1818/1818/1818\x1b\\"],
        ),
        (
            "cursor colour",
            b"",
            b"\x1b]12;?\x07",
            &["\x1b]12;rgb:d8d8/d8d8/d8d8\x07"],
        ),
        (
            "two colours in one query",
            b"",
            b"\x1b]10;?;?\x07",
            &[
                "\x1b]10;rgb:d8d8/d8d8/d8d8\x07",
                "\x1b]11;rgb:1818/1818/1818\x07",
            ],
        ),
        (
            "setting a colour is not a query",
            b"",
            b"\x1b]10;#ffffff\x07",
            &[],
        ),
        ("text area size", b"", b"\x1b[18t", &["\x1b[8;24;80t"]),
        (
            "7501 query, BEL",
            b"",
            b"\x1b]7501;?\x07",
            &[
                "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x07",
            ],
        ),
        (
            "7501 query, ST",
            b"",
            b"\x1b]7501;?\x1b\\",
            &[
                "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\",
            ],
        ),
    ];
    for (name, setup, query, want) in cases {
        assert_eq!(ask(setup, query), *want, "{name}");
    }
}

#[test]
fn configured_colours_are_the_ones_reported() {
    let mut term = Terminal::new(80, 24, 0);
    term.set_default_colors(DefaultColors {
        foreground: (0x01, 0x23, 0x45),
        background: (0xff, 0xff, 0xff),
        cursor: (0xab, 0xcd, 0xef),
        dark: Some(false),
    });
    let got = replies(&term.feed(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07", true, 0));
    assert_eq!(
        got,
        [
            "\x1b]10;rgb:0101/2323/4545\x07",
            "\x1b]11;rgb:ffff/ffff/ffff\x07",
            "\x1b]12;rgb:abab/cdcd/efef\x07"
        ]
    );
}

#[test]
fn whether_it_is_dark_is_answered_only_once_it_is_known() {
    let mut term = Terminal::new(80, 24, 0);
    let ask = b"\x1b[?996n";
    assert!(replies(&term.feed(ask, true, 0)).is_empty());
    for (dark, want) in [(true, "\x1b[?997;1n"), (false, "\x1b[?997;2n")] {
        term.set_default_colors(DefaultColors {
            dark: Some(dark),
            ..DefaultColors::default()
        });
        assert_eq!(replies(&term.feed(ask, true, 0)), [want]);
        assert!(replies(&term.feed(ask, false, 0)).is_empty(), "history");
        assert_eq!(tarae_vt::dark_in_report(want.as_bytes()), Some(dark));
    }
    // Without the question mark it is no such question, and a report with more around it is no report.
    assert!(replies(&term.feed(b"\x1b[996n", true, 0)).is_empty());
    assert_eq!(tarae_vt::dark_in_report(b"\x1b[?997;1nx"), None);
}

/// A stream with every query tarae answers.
const ALL_QUERIES: &[u8] = b"\x1b]7501;?\x07\x1b[c\x1b[>c\x1b[5n\x1b[6n\x1b[?6n\x1b[?2004$p\x1b[4$p\x1b[>q\x1b[?u\x1b]10;?\x07\x1b]11;?\x1b\\\x1b]12;?\x07\x1b[18t";

#[test]
fn replies_come_in_the_order_the_queries_were_asked() {
    let mut term = Terminal::new(80, 24, 0);
    let got = replies(&term.feed(ALL_QUERIES, true, 0));
    let want = [
        "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x07"
            .to_owned(),
        "\x1b[?62;22c".to_owned(),
        "\x1b[>1;0;0c".to_owned(),
        "\x1b[0n".to_owned(),
        "\x1b[1;1R".to_owned(),
        "\x1b[?1;1R".to_owned(),
        "\x1b[?2004;2$y".to_owned(),
        "\x1b[4;2$y".to_owned(),
        format!("\x1bP>|tarae {VERSION}\x1b\\"),
        "\x1b[?0u".to_owned(),
        "\x1b]10;rgb:d8d8/d8d8/d8d8\x07".to_owned(),
        "\x1b]11;rgb:1818/1818/1818\x1b\\".to_owned(),
        "\x1b]12;rgb:d8d8/d8d8/d8d8\x07".to_owned(),
        "\x1b[8;24;80t".to_owned(),
    ];
    assert_eq!(got, want);
}

#[test]
fn the_7501_reply_precedes_the_da1_reply() {
    // The protocol's detection: the program sends the 7501 query and DA1 back to back and takes whichever
    // answer arrives first as the verdict.
    let mut term = Terminal::new(80, 24, 0);
    let got = replies(&term.feed(b"\x1b]7501;?\x1b\\\x1b[c", true, 0));
    assert_eq!(got.len(), 2);
    assert!(got[0].starts_with("\x1b]7501;?"), "{got:?}");
    assert_eq!(got[1], "\x1b[?62;22c");
}

#[test]
fn replayed_history_gets_no_reply_at_all() {
    let mut term = Terminal::new(80, 24, 0);
    let effects = term.feed(ALL_QUERIES, false, 0);
    assert_eq!(replies(&effects), Vec::<String>::new());
    // Byte by byte, too: no reply may leak from a sequence completed in a later call.
    let mut term = Terminal::new(80, 24, 0);
    for byte in ALL_QUERIES {
        assert_eq!(
            replies(&term.feed(&[*byte], false, 0)),
            Vec::<String>::new()
        );
    }
}

#[test]
fn a_query_is_answered_by_the_call_that_completes_it() {
    // Asked in history, completed live: the terminating byte is what makes it a query, so it is live.
    let mut term = Terminal::new(80, 24, 0);
    assert!(replies(&term.feed(b"\x1b[6", false, 0)).is_empty());
    assert_eq!(replies(&term.feed(b"n", true, 0)), ["\x1b[1;1R"]);
    // And the other way round.
    let mut term = Terminal::new(80, 24, 0);
    assert!(replies(&term.feed(b"\x1b[6", true, 0)).is_empty());
    assert!(replies(&term.feed(b"n", false, 0)).is_empty());
}

#[test]
fn each_query_gets_exactly_one_reply() {
    // The core would answer some of these itself; only the scanner's answer may come out.
    for query in [
        &b"\x1b[c"[..],
        b"\x1b[>c",
        b"\x1b[5n",
        b"\x1b[6n",
        b"\x1b[?2004$p",
        b"\x1b[?u",
        b"\x1b[18t",
        b"\x1b]11;?\x07",
    ] {
        let mut term = Terminal::new(80, 24, 0);
        assert_eq!(
            replies(&term.feed(query, true, 0)).len(),
            1,
            "{:?}",
            String::from_utf8_lossy(query)
        );
    }
}
