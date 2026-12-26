//! The screen as text, and the smaller things a caller reads off a terminal.

use tarae_vt::{Attrs, Cell, CellWidth, Color, Effect, Modes, MouseMode, Pen, Terminal, TextOpts};

fn fed(cols: u16, rows: u16, bytes: &str) -> Terminal {
    let mut term = Terminal::new(cols, rows, 100);
    term.feed(bytes.as_bytes(), false, 0);
    term
}

const ROWS: TextOpts = TextOpts {
    history_lines: 0,
    unwrap: false,
};
const LINES: TextOpts = TextOpts {
    history_lines: 0,
    unwrap: true,
};

#[test]
fn one_line_per_row_trailing_blanks_trimmed() {
    let term = fed(10, 3, "ab  \r\n  cd");
    assert_eq!(term.text(ROWS), "ab\n  cd\n\n");
    assert_eq!(Terminal::new(10, 2, 0).text(ROWS), "\n\n");
}

#[test]
fn wrapped_lines() {
    let term = fed(10, 4, "0123456789abcdefghijKLM\r\nnext");
    assert_eq!(
        term.text(ROWS),
        "0123456789\nabcdefghij\nKLM\nnext\n",
        "as the screen shows it"
    );
    assert_eq!(
        term.text(LINES),
        "0123456789abcdefghijKLM\nnext\n",
        "as the program printed it"
    );
    assert!(term.row_wrapped(0) && term.row_wrapped(1) && !term.row_wrapped(2));
    // A full row ended by a newline is not a wrapped row.
    let term = fed(10, 3, "0123456789\r\nabc");
    assert_eq!(term.text(LINES), "0123456789\nabc\n\n");
    // A cursor waiting at the right margin has not wrapped anything yet.
    assert_eq!(fed(10, 3, "0123456789").text(LINES), "0123456789\n\n\n");
}

#[test]
fn wide_characters_and_combining_marks() {
    let term = fed(10, 3, "한글 ok 😀\r\ne\u{301}!");
    assert_eq!(term.text(ROWS), "한글 ok 😀\ne\u{301}!\n\n");
    let row = term.row(0);
    assert_eq!((row[0].ch, row[0].width), ('한', CellWidth::Wide));
    assert_eq!(row[1].width, CellWidth::Continuation);
    assert_eq!((row[4].ch, row[4].width), (' ', CellWidth::Single));
    assert_eq!(term.row(1)[0].combining, "\u{301}");
    assert_eq!(term.cursor(), (2, 1));
    // A wide character that does not fit the last column moves to the next row whole.
    let term = fed(5, 3, "abcd한");
    assert_eq!(term.text(ROWS), "abcd\n한\n\n");
    assert_eq!(
        term.text(LINES),
        "abcd한\n\n",
        "the column it left empty is not part of the line"
    );
}

#[test]
fn the_alternate_screen_is_the_text_while_it_is_up() {
    let mut term = fed(10, 3, "main one\r\nmain two");
    term.feed(b"\x1b[?1049h\x1b[2J\x1b[Halt", false, 0);
    assert_eq!(term.text(ROWS), "alt\n\n\n");
    assert!(term.modes().alt_screen);
    assert_eq!(
        term.text(TextOpts {
            history_lines: 50,
            unwrap: false
        }),
        "alt\n\n\n",
        "the alternate screen has no history"
    );
    term.feed(b"\x1b[?1049l", false, 0);
    assert_eq!(term.text(ROWS), "main one\nmain two\n\n");
}

#[test]
fn history_is_prepended_on_request() {
    let term = fed(10, 3, "1\r\n2\r\n3\r\n4\r\n5\r\n6");
    assert_eq!(term.history_len(), 3);
    assert_eq!(term.text(ROWS), "4\n5\n6\n");
    assert_eq!(
        term.text(TextOpts {
            history_lines: 2,
            unwrap: false
        }),
        "2\n3\n4\n5\n6\n"
    );
    assert_eq!(
        term.text(TextOpts {
            history_lines: 99,
            unwrap: false
        }),
        "1\n2\n3\n4\n5\n6\n"
    );
    // A line that wrapped while scrolling off comes back in one piece.
    let term = fed(10, 2, "0123456789abcdefghijKLM\r\nx\r\ny");
    assert_eq!(
        term.text(TextOpts {
            history_lines: 99,
            unwrap: true
        }),
        "0123456789abcdefghijKLM\nx\ny\n"
    );
    // No scrollback kept, none shown.
    let mut none = Terminal::new(10, 2, 0);
    none.feed(b"1\r\n2\r\n3", false, 0);
    assert_eq!(
        (
            none.history_len(),
            none.text(TextOpts {
                history_lines: 9,
                unwrap: false
            })
        ),
        (0, "2\n3\n".to_owned())
    );
}

#[test]
fn the_scrollback_can_stay() {
    let all = |term: &Terminal| {
        term.text(TextOpts {
            history_lines: 9,
            unwrap: true,
        })
    };
    for stays in [false, true] {
        let mut term = fed(10, 2, "1\r\n2\r\n3\r\n4");
        term.set_scrollback_stays(stays);
        term.resize(12, 4);
        let screen = if stays { "3\n4\n\n\n" } else { "1\n2\n3\n4\n" };
        assert_eq!(term.text(ROWS), screen);
        assert_eq!(all(&term).trim_end(), "1\n2\n3\n4");
    }
}

#[test]
fn resize_reflows_wrapped_lines() {
    let mut term = fed(10, 4, "0123456789abcdefghij\r\nz");
    term.resize(20, 4);
    assert_eq!(term.size(), (20, 4));
    assert_eq!(term.text(ROWS), "0123456789abcdefghij\nz\n\n\n");
    term.resize(5, 6);
    assert_eq!(
        term.text(TextOpts {
            history_lines: 9,
            unwrap: true
        })
        .trim_end(),
        "0123456789abcdefghij\nz"
    );
    term.resize(0, 0);
    assert_eq!(term.size(), (2, 1), "never smaller than a wide character");
}

#[test]
fn cells_carry_colours_and_rendition() {
    let term = fed(
        20,
        2,
        "\x1b[1;3;4;9;31;48;5;200mA\x1b[0;2;7;38;2;1;2;3mB\x1b[0;4:3;92mC\x1b[0mD",
    );
    let row = term.row(0);
    let cell = |ch: char, pen: Pen| Cell {
        ch,
        combining: String::new(),
        pen,
        width: CellWidth::Single,
    };
    assert_eq!(
        row[0],
        cell(
            'A',
            Pen {
                fg: Color::Indexed(1),
                bg: Color::Indexed(200),
                attrs: Attrs::BOLD | Attrs::ITALIC | Attrs::UNDERLINE | Attrs::STRIKETHROUGH,
            }
        )
    );
    assert_eq!(
        row[1],
        cell(
            'B',
            Pen {
                fg: Color::Rgb(1, 2, 3),
                bg: Color::Default,
                attrs: Attrs::DIM | Attrs::INVERSE
            }
        )
    );
    assert_eq!(
        row[2],
        cell(
            'C',
            Pen {
                fg: Color::Indexed(10),
                bg: Color::Default,
                attrs: Attrs::CURLY_UNDERLINE
            }
        )
    );
    assert_eq!(row[3], cell('D', Pen::default()));
    assert!(row[4].is_blank() && !row[3].is_blank());
    assert_eq!(term.row(5), Vec::new(), "a row that does not exist");
}

#[test]
fn title_cwd_bell_and_notifications() {
    let mut term = Terminal::new(20, 2, 0);
    let effects = term.feed(
        "\x1b]0;one\x07\x1b]2;two; with semicolon\x1b\\\x1b]2;two; with semicolon\x07\x1b]7;file://host/Users/me/my%20proj/%ED%95%9C\x07\x07\x1b]9;done\x07\x1b]777;notify;Build;all green; really\x07\x1b]9;4;1;50\x07"
            .as_bytes(),
        true,
        0,
    );
    assert_eq!(
        effects,
        [
            Effect::Title("one".to_owned()),
            Effect::Title("two; with semicolon".to_owned()),
            Effect::Cwd("/Users/me/my proj/한".to_owned()),
            Effect::Bell,
            Effect::Notification {
                title: None,
                body: "done".to_owned()
            },
            Effect::Notification {
                title: Some("Build".to_owned()),
                body: "all green; really".to_owned()
            },
        ]
    );
    assert_eq!(term.title(), "two; with semicolon");
    assert_eq!(term.cwd(), Some("/Users/me/my proj/한"));
    // The title stack, and a full reset.
    let effects = term.feed(b"\x1b[22;0t\x1b]0;temporary\x07\x1b[23;0t\x1bc", true, 0);
    let titles: Vec<_> = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Title(_)))
        .collect();
    assert_eq!(
        titles,
        [
            &Effect::Title("temporary".to_owned()),
            &Effect::Title("two; with semicolon".to_owned()),
            &Effect::Title(String::new())
        ]
    );
    assert_eq!(Terminal::new(2, 1, 0).cwd(), None);
}

#[test]
fn modes_are_tracked_and_announced_per_change() {
    let mut term = Terminal::new(20, 4, 0);
    assert_eq!(term.modes(), Modes::default());
    let effects = term.feed(b"\x1b[?2004h\x1b[?2004h\x1b[?1049h\x1b[?25l\x1b[?1004;1006h\x1b[?1003h\x1b[?1h\x1b=\x1b[?2026h\x1b[>5u\x1b[4h", true, 0);
    let announced: Vec<Modes> = effects
        .iter()
        .map(|effect| match effect {
            Effect::ModesChanged(modes) => *modes,
            other => panic!("only mode changes expected, got {other:?}"),
        })
        .collect();
    assert_eq!(
        announced.len(),
        10,
        "one per sequence that changed something; the repeated 2004h changed nothing"
    );
    assert!(announced[0].bracketed_paste && !announced[0].alt_screen);
    let want = Modes {
        bracketed_paste: true,
        alt_screen: true,
        focus_reporting: true,
        cursor_visible: false,
        mouse: MouseMode::Motion,
        mouse_sgr: true,
        application_cursor: true,
        application_keypad: true,
        synchronized_output: true,
        kitty_keyboard: 5,
        insert: true,
        ..Modes::default()
    };
    assert_eq!(term.modes(), want);
    assert_eq!(announced.last(), Some(&want));
    // h then l inside one call is two changes, not none.
    let effects = term.feed(b"\x1b[?2004l\x1b[?2004h", true, 0);
    assert_eq!(effects.len(), 2);
    // A full reset puts everything back.
    term.feed(b"\x1bc", true, 0);
    assert_eq!(term.modes(), Modes::default());
}

#[test]
fn last_output_is_the_callers_clock() {
    let mut term = Terminal::new(20, 4, 0);
    assert_eq!(term.last_output_ms(), None);
    term.feed(b"", true, 5);
    assert_eq!(term.last_output_ms(), None, "no bytes, no output");
    term.feed(b"x", true, 7);
    term.feed(b"y", false, 9);
    assert_eq!(term.last_output_ms(), Some(9));
}

#[test]
fn mid_sequence_says_when_a_position_is_not_a_boundary() {
    let mut term = Terminal::new(20, 4, 0);
    assert!(!term.mid_sequence());
    let steps: &[(&[u8], bool)] = &[
        (b"plain", false),
        (b"\x1b", true),
        (b"[1", true),
        (b"m", false),
        (b"\x1b]0;half a ti", true),
        (b"tle\x1b", true),
        (b"\\", false),
        (b"\x1b]0;other\x07", false),
        (b"\xed\x95", true),
        (b"\x9c", false),
        (b"\x1b[6", true),
        (b"\x18", false),
        (b"text\x1b[1mmore\x1b[", true),
        (b"0m\r\n", false),
        (b"\x1bP1$q", true),
        (b"m\x1b\\", false),
    ];
    for (bytes, want) in steps {
        term.feed(bytes, false, 0);
        assert_eq!(
            term.mid_sequence(),
            *want,
            "after {:?}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn the_keyboard_stack_is_bounded() {
    // The core's own stack is not, and the path it takes when it overflows panics.
    let mut term = Terminal::new(20, 4, 0);
    for _ in 0..5000 {
        term.feed(b"\x1b[>1u", true, 0);
    }
    assert_eq!(term.modes().kitty_keyboard, 1);
    term.feed(b"\x1b[<64u", true, 0);
    assert_eq!(
        term.modes().kitty_keyboard,
        0,
        "64 pops empty it: nothing was pushed beyond the bound"
    );
}

#[test]
fn a_widened_screen_clears_rows_that_were_cleared_with_a_colour() {
    // A core that takes such a row for an empty one keeps the old background at the next clear.
    let mut term = Terminal::new(4, 2, 10);
    term.feed(b"\n\x1b[41m\x1b[M\n\x1b[m", false, 0);
    term.resize(12, 6);
    term.feed(b"\x1b[3L\x1b[2J\x1b[H\x1b[5L", false, 0);
    for row in 0..6 {
        assert!(
            term.row(row).iter().all(Cell::is_blank),
            "row {row}: {:?}",
            term.row(row)
        );
    }
}

#[test]
fn a_terminal_can_move_to_another_thread() {
    fn assert_send<T: Send>() {}
    assert_send::<Terminal>();
}
