//! What two terminals must agree on to be called the same, and a generator of terminal programs.
#![allow(dead_code, reason = "each test binary uses a different part")]

use proptest::prelude::*;
use tarae_vt::{Cell, Modes, Terminal};

/// `cases` runs of a property, or as many as `PROPTEST_CASES` says. Failures are not persisted to a file: the
/// shrunk input is in the failure message, and a regression worth keeping becomes a test of its own.
pub fn config(cases: u32) -> ProptestConfig {
    let mut config = ProptestConfig {
        max_shrink_iters: 20_000,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    // As a gate the properties run a fixed set of programs: the snapshot has a few known gaps a random program
    // reaches about once in several hundred thousand (see `Terminal::snapshot`), and a gate must not fail by
    // the draw. With `PROPTEST_CASES` set it is a search instead, with a fresh seed each run.
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = cases;
        config.rng_seed = proptest::test_runner::RngSeed::Fixed(0x0074_6172_6165);
    }
    config
}

/// Everything observable about a terminal's screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub size: (u16, u16),
    pub rows: Vec<Vec<Cell>>,
    /// The `id` and the target of the link that each cell has.
    pub links: Vec<Vec<Option<(String, String)>>>,
    /// The soft-wrap mark of every row.
    pub wrapped: Vec<bool>,
    pub cursor: (u16, u16),
    pub modes: Modes,
    pub title: String,
}

/// The links of all cells, with `history` rows of the scrollback: the `id`, the target, and whether it is the same link as
/// that of the cell before. That one can be in the row above.
pub fn links(term: &Terminal, history: usize) -> Vec<Option<(String, String, bool)>> {
    let (cols, rows) = term.size();
    let first = -(term.history_len().min(history) as isize);
    let mut before = None;
    (first..rows as isize)
        .flat_map(|row| (0..usize::from(cols)).map(move |col| (row, col)))
        .map(|(row, col)| {
            let link = term.link(row, col);
            let number = link.map(|link| link.0);
            let goes_on = number == std::mem::replace(&mut before, number);
            link.map(|(_, id, uri)| (id.to_owned(), uri.to_owned(), goes_on))
        })
        .collect()
}

/// That the copy has the links of the original, as [`links`] gives them. A cell that is painted once more for a cursor that
/// is about to wrap may be in a link of its own; there are two cursors. Links that were two are never one.
pub fn assert_links(
    original: &Terminal,
    copy: &Terminal,
    history: usize,
    what: &str,
) -> Result<(), TestCaseError> {
    let (mut left, right) = (links(original, history), links(copy, history));
    let mut cut = 0;
    for (left, right) in left.iter_mut().zip(&right) {
        if let (Some(left), Some(right)) = (left, right)
            && left.2
            && !right.2
        {
            left.2 = false;
            cut += 1;
        }
    }
    prop_assert_eq!(left, right, "links, from snapshot {}", what);
    // Before the cell and after it.
    prop_assert!(cut <= 4, "{} links were cut, from snapshot {}", cut, what);
    Ok(())
}

pub fn view(term: &Terminal) -> View {
    let (cols, rows) = term.size();
    let link = |row: u16, col| {
        let link = term.link(row as isize, col);
        link.map(|(_, id, uri)| (id.to_owned(), uri.to_owned()))
    };
    View {
        size: term.size(),
        rows: (0..rows).map(|row| term.row(row)).collect(),
        links: (0..rows)
            .map(|row| (0..usize::from(cols)).map(|col| link(row, col)).collect())
            .collect(),
        wrapped: (0..rows).map(|row| term.row_wrapped(row)).collect(),
        cursor: term.cursor(),
        modes: term.modes(),
        title: term.title().to_owned(),
    }
}

/// A short rendering of a view for failure messages.
pub fn show(view: &View) -> String {
    let mut out = format!(
        "{:?} cursor {:?} title {:?}\n{:?}\n",
        view.size, view.cursor, view.title, view.modes
    );
    for (index, row) in view.rows.iter().enumerate() {
        let text: String = row.iter().map(|cell| cell.ch).collect();
        let wrapped = view.wrapped.get(index).copied().unwrap_or(false);
        out.push_str(&format!("|{text}|{}\n", if wrapped { "↩" } else { "" }));
    }
    out
}

pub fn assert_same(left: &View, right: &View, what: &str) -> Result<(), TestCaseError> {
    if left == right {
        return Ok(());
    }
    for (index, (a, b)) in left.rows.iter().zip(&right.rows).enumerate() {
        for (col, (a, b)) in a.iter().zip(b).enumerate() {
            prop_assert_eq!(
                a,
                b,
                "{}: cell at row {} col {}\n{}\n{}",
                what,
                index,
                col,
                show(left),
                show(right)
            );
        }
    }
    prop_assert_eq!(left, right, "{}\n{}\n{}", what, show(left), show(right));
    Ok(())
}

/// A terminal rebuilt from a snapshot of `original`: everything the same, except that the soft-wrap mark of the
/// bottom row may be missing — the documented gap (after the tail it may have scrolled to another row). A mark
/// is never invented.
///
/// Returns whether the two are the same without that allowance.
pub fn assert_restored(original: &View, copy: &View, what: &str) -> Result<bool, TestCaseError> {
    let mut lenient = copy.clone();
    lenient.wrapped.clone_from(&original.wrapped);
    assert_same(original, &lenient, what)?;
    let lost = original
        .wrapped
        .iter()
        .zip(&copy.wrapped)
        .filter(|(a, b)| **a && !**b)
        .count();
    let invented = original
        .wrapped
        .iter()
        .zip(&copy.wrapped)
        .filter(|(a, b)| !**a && **b)
        .count();
    prop_assert_eq!(
        invented,
        0,
        "{}: a soft-wrap mark was invented\n{}\n{}",
        what,
        show(original),
        show(copy)
    );
    prop_assert!(
        lost <= 1,
        "{}: {} soft-wrap marks lost\n{}\n{}",
        what,
        lost,
        show(original),
        show(copy)
    );
    Ok(lost == 0)
}

fn text() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        8 => "[a-zA-Z0-9 .,:/_-]{1,12}".prop_map(String::into_bytes),
        2 => prop::sample::select(vec!["한", "글", "漢字", "😀", "🚀", "é", "e\u{301}", "ｱ", "→", "│", "█", "🇰🇷", "👩\u{200d}💻", "❤\u{fe0f}", "각"]).prop_map(|text| text.as_bytes().to_vec()),
        1 => "[a-z]{20,60}".prop_map(String::into_bytes),
    ];
    // REP (`CSI n b`) repeats the last printed character. Which character that was is not in a snapshot, so
    // the generator only ever uses it right behind the text it repeats.
    (
        prop::collection::vec(piece, 1..4),
        prop::option::weighted(0.1, 0u16..12),
    )
        .prop_map(|(pieces, repeat)| {
            let mut bytes = pieces.concat();
            if let Some(count) = repeat {
                bytes.extend_from_slice(format!("\x1b[{count}b").as_bytes());
            }
            bytes
        })
}

fn sgr() -> impl Strategy<Value = Vec<u8>> {
    let code = prop_oneof![
        Just("0".to_owned()),
        prop::sample::select(vec![
            "1", "2", "3", "4", "7", "8", "9", "21", "22", "23", "24", "27", "28", "29", "39",
            "49", "4:3", "4:4", "4:5", "4:2", "5", "25", "53", "55"
        ])
        .prop_map(str::to_owned),
        (30u8..38).prop_map(|n| n.to_string()),
        (40u8..48).prop_map(|n| n.to_string()),
        (90u8..98).prop_map(|n| n.to_string()),
        (100u8..108).prop_map(|n| n.to_string()),
        any::<u8>().prop_map(|n| format!("38;5;{n}")),
        any::<u8>().prop_map(|n| format!("48;5;{n}")),
        any::<(u8, u8, u8)>().prop_map(|(r, g, b)| format!("38;2;{r};{g};{b}")),
        any::<(u8, u8, u8)>().prop_map(|(r, g, b)| format!("48;2;{r};{g};{b}")),
    ];
    prop::collection::vec(code, 0..4)
        .prop_map(|codes| format!("\x1b[{}m", codes.join(";")).into_bytes())
}

fn link() -> impl Strategy<Value = Vec<u8>> {
    let id = prop::sample::select(vec!["", "", "id=1", "id=2", "x=y:id=1"]);
    let uri = prop::sample::select(vec![
        "https://example.com/a",
        "https://example.com/b?c;d:e",
        "file:///한",
    ]);
    prop_oneof![
        3 => (id, uri).prop_map(|(id, uri)| format!("\x1b]8;{id};{uri}\x1b\\").into_bytes()),
        2 => Just(b"\x1b]8;;\x07".to_vec()),
    ]
}

fn csi(final_byte: &'static str) -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![Just(String::new()), (0u16..30).prop_map(|n| n.to_string())]
        .prop_map(move |n| format!("\x1b[{n}{final_byte}").into_bytes())
}

fn movement() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        4 => (0u16..30, 0u16..90).prop_map(|(row, col)| format!("\x1b[{row};{col}H").into_bytes()),
        2 => prop::sample::select(vec!["A", "B", "C", "D", "E", "F", "G", "d"]).prop_flat_map(csi),
        4 => prop::sample::select(vec!["\r", "\n", "\r\n", "\x08", "\t", "\x1bM", "\x1bE", "\x1bD"]).prop_map(|text| text.as_bytes().to_vec()),
    ]
}

fn edit() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        3 => prop::sample::select(vec!["\x1b[K", "\x1b[1K", "\x1b[2K", "\x1b[J", "\x1b[1J", "\x1b[2J"]).prop_map(|text| text.as_bytes().to_vec()),
        3 => prop::sample::select(vec!["X", "@", "P", "L", "M", "S", "T"]).prop_flat_map(csi),
    ]
}

/// `rows_floor`: the fewest rows the screen has while the program runs. A scrolling region that starts below the
/// screen is accepted by the core as an empty region, which no sequence can set up again on purpose; the
/// generator stays out of it.
fn state(rows_floor: u16) -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        3 => (0u16..=rows_floor, 0u16..26).prop_map(|(top, bottom)| format!("\x1b[{top};{bottom}r").into_bytes()),
        1 => Just(b"\x1b[r".to_vec()),
        3 => prop::sample::select(vec!["\x1b7", "\x1b8", "\x1b[s", "\x1b[u"]).prop_map(|text| text.as_bytes().to_vec()),
        3 => prop::sample::select(vec!["\x1b[?1049h", "\x1b[?1049l"]).prop_map(|text| text.as_bytes().to_vec()),
        6 => (prop::sample::select(vec![1u16, 7, 25, 1000, 1002, 1003, 1004, 1005, 1006, 1007, 2004, 2026, 2027, 2031, 1048]), any::<bool>())
            .prop_map(|(mode, on)| format!("\x1b[?{mode}{}", if on { 'h' } else { 'l' }).into_bytes()),
        1 => (prop::sample::select(vec![4u16, 20]), any::<bool>()).prop_map(|(mode, on)| format!("\x1b[{mode}{}", if on { 'h' } else { 'l' }).into_bytes()),
        1 => prop::sample::select(vec!["\x1b=", "\x1b>", "\x1b(0", "\x1b(B", "\x1b(A", "\x1b)0", "\x1b*0", "\x1b+A", "\x1b[!p", "\x1b[<u", "\x1b[<2u"]).prop_map(|text| text.as_bytes().to_vec()),
        2 => (0u8..32).prop_map(|flags| format!("\x1b[>{flags}u").into_bytes()),
        1 => (0u8..32, 1u8..4).prop_map(|(flags, how)| format!("\x1b[={flags};{how}u").into_bytes()),
        2 => "[a-zA-Z0-9 ;:~-]{0,12}".prop_map(|title| format!("\x1b]2;{title}\x07").into_bytes()),
    ]
}

/// One step of a terminal program, within what a snapshot promises to reproduce.
pub fn step(rows_floor: u16) -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        10 => text(),
        5 => sgr(),
        3 => link(),
        5 => movement(),
        3 => edit(),
        3 => state(rows_floor),
    ]
}

pub fn program(max_steps: usize, rows_floor: u16) -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(step(rows_floor), 0..max_steps).prop_map(|steps| steps.concat())
}

pub fn size() -> impl Strategy<Value = (u16, u16)> {
    (2u16..40, 1u16..12)
}

/// A piece of program, and the size the screen is given after it, if it changes.
pub type Chunk = (Vec<u8>, Option<(u16, u16)>);

/// A run: the first size, then chunks of program each optionally followed by a resize, then a tail.
#[derive(Clone, Debug)]
pub struct Run {
    pub first: (u16, u16),
    pub chunks: Vec<Chunk>,
    pub tail: Vec<u8>,
}

pub fn run(resize_chance: f64, max_steps: usize) -> impl Strategy<Value = Run> {
    (
        size(),
        prop::collection::vec(prop::option::weighted(resize_chance, size()), 1..5),
    )
        .prop_flat_map(move |(first, resizes)| {
            let floor = resizes
                .iter()
                .flatten()
                .map(|size| size.1)
                .chain([first.1])
                .min()
                .unwrap_or(1);
            let chunks = resizes
                .into_iter()
                .map(|resize| (program(max_steps, floor), Just(resize)))
                .collect::<Vec<_>>();
            (chunks, program(max_steps, floor)).prop_map(move |(chunks, tail)| Run {
                first,
                chunks,
                tail,
            })
        })
}
