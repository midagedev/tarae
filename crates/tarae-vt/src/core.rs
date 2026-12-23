//! The emulator core, `yeoul`, as the rest of the crate sees it: bytes in, plain data out.

use yeoul::{Attrs, Charset, Cursor, Event, Grid, Row, Term};

use crate::cell::{Cell, Pen};
use crate::picture::PicturesDump;
use crate::{Modes, MouseMode};

/// One row of a grid and whether it continues on the next row (soft wrap).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RowDump {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
    /// The last cell is empty because the wide character that came next did not fit and went to the next row.
    pub pushed_wide: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CursorDump {
    pub row: u16,
    pub col: u16,
    /// It sits on the last column and the next printed character wraps first.
    pub pending_wrap: bool,
    pub pen: Pen,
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
}

/// The most bytes of pictures that a session keeps.
const MAX_IMAGE_BYTES: usize = 32 << 20;
/// The size of a cell in pixels while nobody has said it.
const CELL: (u16, u16) = (10, 20);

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

fn row_dump(row: Row<'_>) -> RowDump {
    RowDump {
        cells: row
            .cells()
            .map(|cell| Cell {
                ch: cell.ch,
                combining: cell.marks().collect(),
                pen: pen(cell.pen()),
                width: cell.width,
            })
            .collect(),
        wrapped: row.is_wrapped(),
        pushed_wide: row.is_wide_pushed(),
    }
}

fn cursor_dump(cursor: &Cursor) -> CursorDump {
    CursorDump {
        row: clamp(cursor.row),
        col: clamp(cursor.col),
        pending_wrap: cursor.pending_wrap,
        pen: pen(cursor.pen),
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

    pub(crate) fn row_dump(&self, line: isize) -> Option<RowDump> {
        self.row(line).map(row_dump)
    }

    /// How many entries the kitty keyboard stack of the active screen holds.
    pub(crate) fn kitty_depth(&self) -> usize {
        self.term.grid().kitty_stack().len()
    }

    fn grid_dump(&self, grid: &Grid, history_lines: usize, image_bytes: usize) -> GridDump {
        let history = grid.history_len().min(history_lines);
        let first = 0isize.saturating_sub_unsigned(history);
        let end = 0isize.saturating_add_unsigned(self.term.rows());
        let (width, height) = self.cell.unwrap_or(CELL);
        GridDump {
            rows: (first..end)
                .filter_map(|line| grid.row(line))
                .map(row_dump)
                .collect(),
            cursor: cursor_dump(grid.cursor()),
            saved_cursor: cursor_dump(grid.saved_cursor()),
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

    /// Both grids, with up to `history_lines` of scrollback for the main one and `image_bytes` of pictures for each.
    pub(crate) fn dump(&self, history_lines: usize, image_bytes: usize) -> ScreenDump {
        let (main, alt) = (self.term.main_grid(), self.term.alt_grid());
        let on_alt = self.term.modes().alt_screen;
        let (shown, hidden) = if on_alt { (alt, main) } else { (main, alt) };
        let (top, bottom) = self.term.scroll_region();
        ScreenDump {
            screen_rows: self.term.rows(),
            main_under_alt: on_alt.then(|| self.grid_dump(main, history_lines, image_bytes)),
            active: self.grid_dump(shown, history_lines, image_bytes),
            scroll_region: (top > 0 || bottom < self.term.rows())
                .then_some((clamp(top), clamp(bottom))),
            kitty_stack: shown.kitty_stack().to_vec(),
            kitty_stack_hidden: hidden.kitty_stack().to_vec(),
            grapheme_clusters: self.term.modes().grapheme_clusters,
        }
    }
}
