//! Pictures: who answers for them, and that a snapshot brings them back.

use tarae_vt::{Effect, SnapshotOpts, Terminal};
use yeoul::{Placement, Term};

const PIXEL: &str = "\x1b_Ga=q,i=31,s=1,v=1,f=24;AAAA\x1b\\";

fn replies(term: &mut Terminal, input: &str, live: bool) -> Vec<String> {
    let effects = term.feed(input.as_bytes(), live, 0).into_iter();
    let replies = effects.filter_map(|effect| match effect {
        Effect::Reply(bytes) => Some(String::from_utf8(bytes).unwrap().replace('\x1b', "^")),
        _ => None,
    });
    replies.collect()
}

#[test]
fn only_with_a_client_that_draws_them() {
    let mut term = Terminal::new(80, 24, 100);
    let ask = format!("{PIXEL}\x1b[c\x1b[?2;1;0S\x1b[16t\x1b[14t");
    assert_eq!(replies(&mut term, &ask, true), ["^[?62;22c"]);
    term.set_images(true);
    term.set_cell_size(Some((8, 17)));
    // In the order of the questions, by which kitty's protocol tells a terminal without it.
    let all = [
        "^_Gi=31;OK^\\",
        "^[?62;4;22c",
        "^[?2;0;10000;10000S",
        "^[6;17;8t",
        "^[4;408;640t",
    ];
    assert_eq!(replies(&mut term, &ask, true), all);
    assert!(replies(&mut term, &ask, false).is_empty(), "history");
    let mut one_by_one = Vec::new();
    for byte in ask.split_inclusive(|_| true) {
        one_by_one.extend(replies(&mut term, byte, true));
    }
    assert_eq!(one_by_one, all);
    // What the core knows: that a picture is gone.
    let show = "\x1b_Ga=t,i=1,s=1,v=1,f=24;AAAA\x1b\\\x1b_Ga=p,i=1\x1b\\\x1b_Ga=d,d=I,i=1\x1b\\\x1b_Ga=p,i=1\x1b\\";
    assert_eq!(
        replies(&mut term, show, true),
        [
            "^_Gi=1;OK^\\",
            "^_Gi=1;OK^\\",
            "^_Gi=1;ENOENT:no such image^\\"
        ]
    );
    term.set_images(false);
    assert_eq!(replies(&mut term, &ask, true).len(), 3);
}

#[test]
fn the_name_is_that_of_who_draws_them() {
    let lock = include_str!("../../../Cargo.lock");
    let (_, yeoul) = lock.split_once("name = \"yeoul\"\nversion = \"").unwrap();
    let yeoul = format!("^P>|yeoul {}^\\", yeoul.split('"').next().unwrap());
    let tarae = format!("^P>|tarae {}^\\", env!("CARGO_PKG_VERSION"));
    let mut term = Terminal::new(80, 24, 0);
    assert_eq!(replies(&mut term, "\x1b[>q", true), [tarae.as_str()]);
    term.set_images(true);
    assert_eq!(replies(&mut term, "\x1b[>q", true), [yeoul.as_str()]);
    assert_eq!(replies(&mut term, "\x1b[>0q", true), [yeoul.as_str()]);
    assert!(replies(&mut term, "\x1b[>q", false).is_empty(), "history");
    term.set_images(false);
    assert_eq!(replies(&mut term, "\x1b[>q", true), [tarae.as_str()]);
}

fn client(cols: u16, rows: u16, cell: (u16, u16)) -> Term {
    let mut term = Term::new(cols.into(), rows.into(), 1000);
    term.set_image_limit(64 << 20);
    term.set_cell_size(cell.0, cell.1);
    term
}

/// All that is in the scrollback and on the screen, in one order: which part of a picture shows where. The same can be
/// said as a piece of a large picture or as a small one.
fn shown(term: &Term, lines: isize) -> Vec<String> {
    let text = |it: &Placement| {
        let (left, top) = (it.x.max(0.0), it.y.max(0.0));
        let (right, bottom) = (
            (it.x + it.width).min(it.cols as f64),
            (it.y + it.height).min(it.rows as f64),
        );
        let col =
            |at: f64| f64::from(it.source.x) + (at - it.x) / it.width * f64::from(it.source.width);
        let row = |at: f64| {
            f64::from(it.source.y) + (at - it.y) / it.height * f64::from(it.source.height)
        };
        format!(
            "{} {} {}x{}: {left:.2}-{right:.2} {top:.2}-{bottom:.2} of {:?} {:.0}-{:.0} {:.0}-{:.0} z {} cells {}",
            it.line,
            it.col,
            it.rows,
            it.cols,
            it.image,
            col(left),
            col(right),
            row(top),
            row(bottom),
            it.z,
            it.in_cells
        )
    };
    let lines = -lines..term.rows() as isize;
    let mut all: Vec<String> = term.pictures(lines).iter().map(text).collect();
    all.sort();
    all
}

/// Feeds `input` to the daemon's terminal, and its snapshot to a client that has other things on the screen.
fn comes_back(size: (u16, u16), lines: usize, input: &str) -> Vec<String> {
    let cell = (9, 18);
    let mut term = Terminal::new(size.0, size.1, 1000);
    term.set_cell_size(Some(cell));
    let mut same = client(size.0, size.1, cell);
    term.feed(input.as_bytes(), false, 0);
    same.feed(input.as_bytes());
    let opts = SnapshotOpts {
        history_lines: lines,
    };
    let mut late = client(size.0, size.1, cell);
    late.feed(&term.snapshot_with_images(opts, 16 << 20));
    let want = shown(&same, lines as isize);
    assert_eq!(shown(&late, lines as isize), want);
    assert_eq!(late.text(), same.text());
    assert_eq!(late.cursor(), same.cursor());
    want
}

fn picture(control: &str, width: usize, height: usize) -> String {
    let data = "AAAA".repeat(width * height);
    format!("\x1b_Gq=2,f=24,s={width},v={height},{control};{data}\x1b\\")
}

#[test]
fn a_snapshot_brings_them_back() {
    let png = "\x1b]1337;File=inline=1:iVBORw0KGgoAAAANSUhEUgAAADAAAAAgCAYAAAA=\x07";
    let input = format!(
        "one {} two\r\n{}\r\nthree {png} four\r\n\x1bPq#1!40~-!40~-!40~-!40~\x1b\\\r\n\
         \x1b[2;4Hx\x1b[7H{}\x1b[5;9H한글",
        picture("a=T,i=7,p=2,z=-3", 20, 30),
        picture("a=T,X=3,Y=5", 40, 20),
        picture("a=T,i=9,c=7,C=1", 33, 21),
    );
    let whole = comes_back((40, 12), 0, &input);
    assert!(whole.len() >= 4, "{whole:#?}");
    // Partly in the scrollback: with it, and without.
    let up = format!("{input}\x1b[12H\n\n\n");
    comes_back((40, 12), 100, &up);
    let mut term = Terminal::new(40, 12, 100);
    term.set_cell_size(Some((9, 18)));
    term.feed(up.as_bytes(), false, 0);
    let mut late = client(40, 12, (9, 18));
    late.feed(&term.snapshot_with_images(SnapshotOpts::default(), 1 << 20));
    assert_eq!(late.pictures(-9..0).len(), 0);
    assert!(late.pictures(0..12).len() >= 3);
    // Under the alternate screen.
    let both = format!("{input}\x1b[?1049h{}", picture("a=T,i=7", 20, 30));
    assert_eq!(comes_back((40, 12), 100, &both).len(), 1);
    // On rows that run on, where the cursor must not end a line.
    comes_back(
        (10, 6),
        100,
        &format!("{}{}bbbbbb", picture("a=T,C=1", 9, 18), "a".repeat(20)),
    );
    // Higher than the screen.
    comes_back((10, 4), 100, &picture("a=T,i=3", 9, 18 * 4));
}

#[test]
fn one_higher_than_the_screen_comes_in_pieces() {
    let mut term = Terminal::new(10, 4, 1000);
    term.set_cell_size(Some((9, 18)));
    term.feed(picture("a=T,i=3", 9, 18 * 10).as_bytes(), false, 0);
    let mut late = client(10, 4, (9, 18));
    let opts = SnapshotOpts { history_lines: 100 };
    late.feed(&term.snapshot_with_images(opts, 1 << 20));
    let pieces: Vec<_> = late
        .pictures(-100..4)
        .iter()
        .map(|it| (it.line, it.rows, it.source.y))
        .collect();
    assert_eq!(pieces, [(-6, 4, 0), (-2, 4, 72), (2, 2, 144)]);
}

#[test]
fn the_newest_that_there_is_room_for() {
    let mut term = Terminal::new(40, 12, 100);
    for id in 1..=4 {
        term.feed(picture(&format!("a=T,i={id}"), 10, 10).as_bytes(), false, 0);
    }
    let mut late = client(40, 12, (10, 20));
    late.feed(&term.snapshot_with_images(SnapshotOpts::default(), 700));
    let ids: Vec<u32> = late.grid().images().iter().map(|it| it.0).collect();
    assert_eq!(ids, [3, 4]);
    let without = term.snapshot(SnapshotOpts::default());
    assert!(!without.windows(3).any(|it| it == b"\x1b_G"));
}

#[test]
fn numbers_and_characters_come_back_too() {
    let mut term = Terminal::new(40, 12, 100);
    let input = picture("a=T,I=5,U=1,c=3,r=1", 10, 10);
    term.feed(input.as_bytes(), false, 0);
    let id = 0x4000_0005u32;
    let fg = format!(
        "\x1b[38;2;{};{};{}m",
        id >> 16 & 255,
        id >> 8 & 255,
        id & 255
    );
    // The mark for 64, the highest byte of the number.
    let high = "\u{610}";
    let cells = format!("{fg}\u{10eeee}\u{305}\u{305}{high}\u{10eeee}\u{10eeee}\x1b[m");
    let mut same = client(40, 12, (10, 20));
    same.feed(input.as_bytes());
    same.feed(cells.as_bytes());
    term.feed(cells.as_bytes(), false, 0);
    let mut late = client(40, 12, (10, 20));
    late.feed(&term.snapshot_with_images(SnapshotOpts::default(), 1 << 20));
    assert_eq!(shown(&late, 0), shown(&same, 0));
    assert_eq!(late.grid().images()[0].1, 5);
}
