//! The emulator core, `yeoul`, as the rest of the crate sees it: bytes in, plain data out.

use yeoul::{Attrs, Charset, Cursor, Event, Grid, Row, Term, char_width};

use crate::cell::{Cell, Pen};
use crate::link::{self, Link, Links};
use crate::picture::PicturesDump;
use crate::{Modes, MouseMode};

/// One row of a grid and whether it continues on the next row (soft wrap).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RowDump {
    pub cells: Vec<Cell>,
    /// Which link each of `cells` has, from 1, or 0 for none. It ends with the last that has one.
    pub links: Vec<u16>,
    pub wrapped: bool,
    /// The last cell is empty because the wide character that came next did not fit and went to the next row.
    pub pushed_wide: bool,
    /// In place of `cells`, which is then empty.
    pub text: Option<TextRow>,
}

/// A row that text and pens are enough for, as nearly all are. A scrollback is mostly these, and to take one apart
/// into cells and put it together again costs far more than to copy it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextRow {
    pub text: String,
    /// The columns that `text` takes. The ones after it are blank.
    pub used: usize,
    pub cols: usize,
    /// Up to which byte of `text`, with which pen and which link.
    pub runs: Vec<(usize, Pen, u16)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CursorDump {
    pub row: u16,
    pub col: u16,
    /// It sits on the last column and the next printed character wraps first.
    pub pending_wrap: bool,
    pub pen: Pen,
    /// The link that is open, or 0.
    pub link: u16,
    /// What is designated as G0–G3.
    pub charsets: [Charset; 4],
}

/// What a snapshot needs of one grid, main or alternate.
#[derive(Clone, Debug)]
pub(crate) struct GridDump {
    /// Scrollback rows first (oldest first), then the visible rows.
    pub rows: Vec<RowDump>,
    pub cursor: CursorDump,
    pub saved_cursor: CursorDump,
    /// Origin mode as it was saved with the cursor.
    pub saved_origin: bool,
    pub pictures: PicturesDump,
}

#[derive(Clone, Debug)]
pub(crate) struct ScreenDump {
    /// How many of a grid's rows are visible: the last ones.
    pub screen_rows: usize,
    /// The main screen while the alternate one is shown.
    pub main_under_alt: Option<GridDump>,
    pub active: GridDump,
    /// The scrolling region when it is not the whole screen: its first row, and the row after its last one.
    pub scroll_region: Option<(u16, u16)>,
    /// The kitty keyboard stack of the screen that is shown, bottom first, and of the other one. The last entry
    /// is the flags in force.
    pub kitty_stack: Vec<u8>,
    pub kitty_stack_hidden: Vec<u8>,
    /// Mode 2027: characters that belong together share a cell.
    pub grapheme_clusters: bool,
    /// What the numbers of links in both grids mean: the first of these is 1.
    pub links: Vec<Link>,
}

/// The most bytes of pictures that a session keeps.
const MAX_IMAGE_BYTES: usize = 32 << 20;
/// The size of a cell in pixels while nobody has said it.
const CELL: (u16, u16) = (10, 20);

#[derive(Clone)]
pub(crate) struct Core {
    term: Term,
    cell: Option<(u16, u16)>,
}

fn clamp(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn pen(core: yeoul::Pen) -> Pen {
    let mut attrs = core.attrs;
    // Protection from selective erase is no rendition, and SGR does not set it.
    attrs.remove(Attrs::PROTECTED);
    Pen {
        fg: core.fg,
        bg: core.bg,
        attrs,
    }
}

/// Whether `ch` always has a cell, or two, to itself: nothing before or after it joins it, whatever the mode.
fn stands_alone(ch: char) -> bool {
    matches!(ch, ' '..='~' | '\u{a1}'..='\u{ac}' | '\u{ae}'..='\u{24f}' | '\u{2010}'..='\u{2027}'
        | '\u{2190}'..='\u{25ff}' | '\u{2800}'..='\u{28ff}' | '\u{3000}'..='\u{3029}' | '\u{3041}'..='\u{3096}'
        | '\u{30a0}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}')
}

/// `row` as text, unless there is something in it that text doesn't tell.
fn text_row(row: Row<'_>, cols: usize, links: &mut Links<'_>) -> Option<TextRow> {
    if row.is_wide_pushed() {
        return None;
    }
    let mut text = row.text();
    let ascii = text.is_ascii();
    if !ascii && !text.chars().all(stands_alone) {
        return None;
    }
    let mut runs = Vec::new();
    // How far the loop is, in bytes and in columns.
    let (mut at, mut col) = (0, 0);
    for (range, core) in row.runs() {
        let (pen, link) = (pen(core), links.number(core.link));
        if ascii {
            col = col.max(range.end.min(text.len()));
            at = at.max(col);
        } else {
            for ch in text[at..].chars() {
                if col >= range.end {
                    break;
                }
                at += ch.len_utf8();
                col += char_width(ch);
            }
        }
        if col < range.end && (pen != Pen::default() || link != 0) {
            // Blanks with a colour or a link of their own, after the last character. Perhaps there are plain ones before them.
            if col < range.start {
                text.extend(std::iter::repeat_n(' ', range.start - col));
                runs.push((text.len(), Pen::default(), 0));
                col = range.start;
            }
            text.extend(std::iter::repeat_n(' ', range.end - col));
            at = text.len();
            col = range.end;
        }
        runs.push((at, pen, link));
    }
    Some(TextRow {
        text,
        used: col,
        cols,
        runs,
    })
}

fn cells(row: Row<'_>) -> Vec<Cell> {
    row.cells()
        .map(|cell| Cell {
            ch: cell.ch,
            combining: cell.marks().collect(),
            pen: pen(cell.pen()),
            width: cell.width,
        })
        .collect()
}

fn row_dump(row: Row<'_>, links: &mut Links<'_>) -> RowDump {
    let mut linked = Vec::new();
    for (range, core) in row.runs() {
        let link = links.number(core.link);
        if link != 0 {
            linked.resize(range.start, 0);
            linked.resize(range.end, link);
        }
    }
    RowDump {
        cells: cells(row),
        links: linked,
        wrapped: row.is_wrapped(),
        pushed_wide: row.is_wide_pushed(),
        text: None,
    }
}

fn cursor_dump(cursor: &Cursor, links: &mut Links<'_>) -> CursorDump {
    CursorDump {
        row: clamp(cursor.row),
        col: clamp(cursor.col),
        pending_wrap: cursor.pending_wrap,
        pen: pen(cursor.pen),
        link: links.number(cursor.pen.link),
        charsets: cursor.charsets,
    }
}

impl Core {
    pub(crate) fn new(cols: u16, rows: u16, scrollback_lines: usize) -> Core {
        let mut term = Term::new(usize::from(cols), usize::from(rows), scrollback_lines);
        // Also while nobody can see them: the next client may.
        term.set_image_limit(MAX_IMAGE_BYTES);
        term.set_cell_size(CELL.0, CELL.1);
        Core { term, cell: None }
    }

    /// Applies `bytes`, which may end anywhere in a sequence.
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        // The core reports titles, bells and replies. The scanner derives all of those from the same bytes: one
        // owner per reply is what makes "exactly one reply per query" true by construction.
        drop(self.term.feed(bytes));
    }

    /// The same for the end of a graphics command. What the program is told about that, only the core knows: whether the
    /// picture was good, and is still there.
    pub(crate) fn feed_graphics(&mut self, bytes: &[u8]) -> Vec<String> {
        let replies = self.term.feed(bytes).into_iter();
        let graphics = replies.filter_map(|event| match event {
            Event::Reply(text) if text.starts_with("\x1b_G") => Some(text),
            _ => None,
        });
        graphics.collect()
    }

    /// The size of a cell in pixels, if it is known.
    pub(crate) fn cell_size(&self) -> Option<(u16, u16)> {
        self.cell
    }

    pub(crate) fn set_cell_size(&mut self, cell: Option<(u16, u16)>) {
        self.cell = cell;
        let (width, height) = cell.unwrap_or(CELL);
        self.term.set_cell_size(width, height);
    }

    pub(crate) fn has_images(&self) -> bool {
        self.term.image_bytes() > 0
    }

    pub(crate) fn set_scrollback_stays(&mut self, stays: bool) {
        self.term.set_scrollback_stays(stays);
    }

    pub(crate) fn resize(&mut self, cols: u16, rows: u16) {
        self.term.resize(usize::from(cols), usize::from(rows));
    }

    /// `(cols, rows)`.
    pub(crate) fn size(&self) -> (u16, u16) {
        (clamp(self.term.cols()), clamp(self.term.rows()))
    }

    pub(crate) fn modes(&self) -> Modes {
        let modes = self.term.modes();
        let mouse = if modes.mouse_motion {
            MouseMode::Motion
        } else if modes.mouse_drag {
            MouseMode::Drag
        } else if modes.mouse_click {
            MouseMode::Click
        } else {
            MouseMode::Off
        };
        Modes {
            bracketed_paste: modes.bracketed_paste,
            alt_screen: modes.alt_screen,
            focus_reporting: modes.focus_reporting,
            color_scheme_reports: modes.color_scheme_reports,
            cursor_visible: modes.cursor_visible,
            mouse,
            mouse_sgr: modes.mouse_sgr,
            mouse_utf8: modes.mouse_utf8,
            alternate_scroll: modes.alternate_scroll,
            synchronized_output: modes.synchronized_output,
            application_cursor: modes.application_cursor,
            application_keypad: modes.application_keypad,
            kitty_keyboard: self.term.grid().kitty_keyboard(),
            origin: modes.origin,
            insert: modes.insert,
            autowrap: modes.autowrap,
            linefeed_newline: modes.linefeed_newline,
        }
    }

    /// The cursor as `(col, row)`.
    pub(crate) fn cursor(&self) -> (u16, u16) {
        let cursor = self.term.cursor();
        (clamp(cursor.col), clamp(cursor.row))
    }

    /// Scrollback rows held for the active grid.
    pub(crate) fn history_len(&self) -> usize {
        self.term.grid().history_len()
    }

    /// A row of the active grid: `0..rows` are visible, `-1` is the newest scrollback row.
    pub(crate) fn row(&self, line: isize) -> Option<Row<'_>> {
        self.term.row(line)
    }

    pub(crate) fn cells(&self, line: isize) -> Option<Vec<Cell>> {
        self.row(line).map(cells)
    }

    /// The link of a cell: the number that all cells of the same link have for now, its `id` and its target.
    pub(crate) fn link(&self, line: isize, col: usize) -> Option<(u16, &str, &str)> {
        let id = self.row(line)?.cells().nth(col)?.pen().link;
        let link = self.term.hyperlink(id)?;
        Some((id.number(), &link.id, &link.uri))
    }

    /// For a test that takes rows by themselves.
    #[cfg(test)]
    pub(crate) fn links(&self) -> Links<'_> {
        Links::new(&self.term, true)
    }

    #[cfg(test)]
    pub(crate) fn row_dump(&self, line: isize, links: &mut Links<'_>) -> Option<RowDump> {
        self.row(line).map(|row| row_dump(row, links))
    }

    /// How many entries the kitty keyboard stack of the active screen holds.
    pub(crate) fn kitty_depth(&self) -> usize {
        self.term.grid().kitty_stack().len()
    }

    fn grid_dump(
        &self,
        grid: &Grid,
        history_lines: usize,
        image_bytes: usize,
        links: &mut Links<'_>,
        link_bytes: usize,
    ) -> GridDump {
        let history = grid.history_len().min(history_lines);
        let first = 0isize.saturating_sub_unsigned(history);
        let end = 0isize.saturating_add_unsigned(self.term.rows());
        let (width, height) = self.cell.unwrap_or(CELL);
        let mut rows: Vec<RowDump> = (first..end)
            .filter_map(|line| Some((line, grid.row(line)?)))
            .map(|(line, row)| {
                // The cursor may be in one that is on the screen, and that takes cells.
                let text = (line < 0)
                    .then(|| text_row(row, self.term.cols(), links))
                    .flatten();
                match text {
                    Some(text) => RowDump {
                        wrapped: row.is_wrapped(),
                        text: Some(text),
                        ..RowDump::default()
                    },
                    None => row_dump(row, links),
                }
            })
            .collect();
        link::limit(&mut rows, &links.found, link_bytes);
        GridDump {
            rows,
            cursor: cursor_dump(grid.cursor(), links),
            saved_cursor: cursor_dump(grid.saved_cursor(), links),
            saved_origin: grid.saved_origin(),
            pictures: PicturesDump::new(
                grid,
                image_bytes,
                first,
                history + self.term.rows(),
                self.term.rows(),
                (f64::from(width), f64::from(height)),
            ),
        }
    }

    /// Both grids, with up to `history_lines` of scrollback for the main one, and `image_bytes` of pictures and
    /// `link_bytes` of links for each.
    pub(crate) fn dump(
        &self,
        history_lines: usize,
        image_bytes: usize,
        link_bytes: usize,
    ) -> ScreenDump {
        let mut links = Links::new(&self.term, link_bytes > 0);
        let mut dump =
            |grid| self.grid_dump(grid, history_lines, image_bytes, &mut links, link_bytes);
        let (main, alt) = (self.term.main_grid(), self.term.alt_grid());
        let on_alt = self.term.modes().alt_screen;
        let (shown, hidden) = if on_alt { (alt, main) } else { (main, alt) };
        let (top, bottom) = self.term.scroll_region();
        ScreenDump {
            screen_rows: self.term.rows(),
            main_under_alt: on_alt.then(|| dump(main)),
            active: dump(shown),
            scroll_region: (top > 0 || bottom < self.term.rows())
                .then_some((clamp(top), clamp(bottom))),
            kitty_stack: shown.kitty_stack().to_vec(),
            kitty_stack_hidden: hidden.kitty_stack().to_vec(),
            grapheme_clusters: self.term.modes().grapheme_clusters,
            links: links.found,
        }
    }
}
