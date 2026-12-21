//! [`Screen`] on top of `alacritty_terminal`.

use std::cell::RefCell;
use std::time::Duration;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell as CoreCell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color as CoreColor, Handler, KeyboardModes, KeyboardModesApplyBehavior,
    NamedColor, Processor, StandardCharset, Timeout,
};

use crate::cell::{Attrs, Cell, CellWidth, Color, Pen};
use crate::screen::{CoreModes, CursorState, GridDump, RowDump, Screen, ScreenDump};

/// The core wants to tell a window about titles, bells and replies. tarae derives all of those in its scanner,
/// from the same bytes, so the core's own are dropped: one owner per reply is what makes "exactly one reply per
/// query" true by construction.
struct Dropped;

impl EventListener for Dropped {
    fn send_event(&self, _event: Event) {}
}

/// The core's parser buffers a synchronized update (mode 2026) until it ends or a wall-clock timeout fires. tarae
/// has no clock and wants the grid to follow the bytes, so this timeout is never pending and nothing is buffered.
#[derive(Default)]
struct NeverPending;

impl Timeout for NeverPending {
    fn set_timeout(&mut self, _duration: Duration) {}

    fn clear_timeout(&mut self) {}

    fn pending_timeout(&self) -> bool {
        false
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

pub(crate) struct AlacrittyScreen {
    /// `RefCell` only for [`Screen::dump`], which has to swap to the hidden main grid and back to read it; the
    /// core offers no shared access to the inactive grid.
    term: RefCell<Term<Dropped>>,
    parser: Processor<NeverPending>,
}

impl AlacrittyScreen {
    pub(crate) fn new(cols: u16, rows: u16, scrollback_lines: usize) -> AlacrittyScreen {
        let config = Config {
            scrolling_history: scrollback_lines,
            kitty_keyboard: true,
            ..Config::default()
        };
        let size = Size {
            cols: usize::from(cols),
            rows: usize::from(rows),
        };
        AlacrittyScreen {
            term: RefCell::new(Term::new(config, &size, Dropped)),
            parser: Processor::new(),
        }
    }
}

fn color(color: CoreColor) -> Color {
    match color {
        CoreColor::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        CoreColor::Indexed(index) => Color::Indexed(index),
        CoreColor::Named(named) => match u8::try_from(named as usize) {
            Ok(index) if index < 16 => Color::Indexed(index),
            _ => {
                debug_assert!(matches!(
                    named,
                    NamedColor::Foreground
                        | NamedColor::Background
                        | NamedColor::BrightForeground
                        | NamedColor::DimForeground
                ));
                Color::Default
            }
        },
    }
}

fn pen(cell: &CoreCell) -> Pen {
    const MAP: [(Flags, Attrs); 11] = [
        (Flags::BOLD, Attrs::BOLD),
        (Flags::DIM, Attrs::DIM),
        (Flags::ITALIC, Attrs::ITALIC),
        (Flags::UNDERLINE, Attrs::UNDERLINE),
        (Flags::INVERSE, Attrs::INVERSE),
        (Flags::STRIKEOUT, Attrs::STRIKETHROUGH),
        (Flags::HIDDEN, Attrs::HIDDEN),
        (Flags::DOUBLE_UNDERLINE, Attrs::DOUBLE_UNDERLINE),
        (Flags::UNDERCURL, Attrs::CURLY_UNDERLINE),
        (Flags::DOTTED_UNDERLINE, Attrs::DOTTED_UNDERLINE),
        (Flags::DASHED_UNDERLINE, Attrs::DASHED_UNDERLINE),
    ];
    let mut attrs = Attrs::empty();
    for (flag, attr) in MAP {
        if cell.flags.contains(flag) {
            attrs.insert(attr);
        }
    }
    Pen {
        fg: color(cell.fg),
        bg: color(cell.bg),
        attrs,
    }
}

fn cell(core: &CoreCell) -> Cell {
    let width = if core.flags.contains(Flags::WIDE_CHAR) {
        CellWidth::Wide
    } else if core.flags.contains(Flags::WIDE_CHAR_SPACER) {
        CellWidth::Continuation
    } else {
        CellWidth::Single
    };
    Cell {
        // The core keeps a tab as a tab in the cell it started in; on screen it is blank.
        ch: if core.c == '\t' { ' ' } else { core.c },
        combining: core
            .zerowidth()
            .map(|chars| chars.iter().collect())
            .unwrap_or_default(),
        pen: pen(core),
        width,
    }
}

fn row(grid: &Grid<CoreCell>, line: i32) -> RowDump {
    let cols = grid.columns();
    let source = &grid[Line(line)];
    let mut cells = Vec::with_capacity(cols);
    for col in 0..cols {
        cells.push(cell(&source[Column(col)]));
    }
    // Both marks live on the row's last cell.
    let last = source[Column(cols.saturating_sub(1))].flags;
    RowDump {
        cells,
        wrapped: last.contains(Flags::WRAPLINE),
        pushed_wide: last.contains(Flags::LEADING_WIDE_CHAR_SPACER),
    }
}

fn kitty(mode: TermMode) -> u8 {
    const BITS: [(TermMode, u8); 5] = [
        (TermMode::DISAMBIGUATE_ESC_CODES, 1),
        (TermMode::REPORT_EVENT_TYPES, 2),
        (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
        (TermMode::REPORT_ASSOCIATED_TEXT, 16),
    ];
    BITS.iter()
        .filter(|(flag, _)| mode.contains(*flag))
        .map(|(_, bit)| bit)
        .sum()
}

fn clamp(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn cursor_of(cursor: &alacritty_terminal::grid::Cursor<CoreCell>) -> CursorState {
    CursorState {
        row: clamp(usize::try_from(cursor.point.line.0).unwrap_or(0)),
        col: clamp(cursor.point.column.0),
        pending_wrap: cursor.input_needs_wrap,
    }
}

/// Runs `f` with the hidden grid swapped in as the active one, and puts everything the two swaps disturb back.
///
/// The core has no accessor for its inactive grid. Swapping *into* the alternate screen is an entry: it clears
/// the alternate grid, resets its cursor and overwrites main's saved cursor. And either swap reloads the kitty
/// keyboard flags from the stack, dropping flags that were set without a push.
///
/// One thing is not put back: coming back from the main grid makes its saved cursor its cursor. `resize` keeps
/// the two equal while the alternate screen is up, so nothing is lost by it.
fn with_hidden_grid<R>(term: &mut Term<Dropped>, f: impl FnOnce(&mut Term<Dropped>) -> R) -> R {
    let flags = KeyboardModes::from_bits_truncate(kitty(*term.mode()));
    let result = if term.mode().contains(TermMode::ALT_SCREEN) {
        let alt = term.grid().clone();
        term.swap_alt();
        let result = f(term);
        term.swap_alt();
        *term.grid_mut() = alt;
        result
    } else {
        let saved = term.grid().saved_cursor.clone();
        term.swap_alt();
        let result = f(term);
        term.swap_alt();
        term.grid_mut().saved_cursor = saved;
        result
    };
    Handler::set_keyboard_mode(term, flags, KeyboardModesApplyBehavior::Replace);
    result
}

fn mark_rows_written(grid: &mut Grid<CoreCell>) {
    let last = Column(grid.columns().saturating_sub(1));
    let first = -i32::try_from(grid.history_size()).unwrap_or(i32::MAX);
    let end = i32::try_from(grid.screen_lines()).unwrap_or(i32::MAX);
    for line in first..end {
        let _: &mut CoreCell = &mut grid[Line(line)][last];
    }
}

fn dump_grid(term: &Term<Dropped>, history_lines: usize) -> GridDump {
    let grid = term.grid();
    let history = grid.history_size().min(history_lines);
    let first = -i32::try_from(history).unwrap_or(i32::MAX);
    let last = i32::try_from(grid.screen_lines()).unwrap_or(i32::MAX);
    let line_drawing = |cursor: &alacritty_terminal::grid::Cursor<CoreCell>| {
        [
            CharsetIndex::G0,
            CharsetIndex::G1,
            CharsetIndex::G2,
            CharsetIndex::G3,
        ]
        .map(|index| cursor.charsets[index] == StandardCharset::SpecialCharacterAndLineDrawing)
    };
    GridDump {
        rows: (first..last).map(|line| row(grid, line)).collect(),
        cursor: cursor_of(&grid.cursor),
        pen: pen(&grid.cursor.template),
        saved_cursor: cursor_of(&grid.saved_cursor),
        saved_pen: pen(&grid.saved_cursor.template),
        kitty_keyboard: kitty(*term.mode()),
        line_drawing: line_drawing(&grid.cursor),
        saved_line_drawing: line_drawing(&grid.saved_cursor),
    }
}

impl Screen for AlacrittyScreen {
    fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(self.term.get_mut(), bytes);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let term = self.term.get_mut();
        let widened = usize::from(cols) > term.columns();
        term.resize(Size {
            cols: usize::from(cols),
            rows: usize::from(rows),
        });
        // What the core's resize leaves behind is put right here, once, so that every state this terminal can
        // be in is one a program could have produced and a snapshot can therefore carry. On both grids:
        //
        // 1. Reflow can leave "about to wrap" set with the cursor away from the last column.
        // 2. A row remembers how many of its cells were written, to clear only those. A row cleared with a
        //    coloured background counts as unwritten, and once it has been widened the next clear skips it:
        //    the old colour stays on a row that should be blank. Addressing a row's last cell mutably marks
        //    the whole row written.
        // 3. Entering the alternate screen makes the main screen's saved cursor its cursor, and reflow then
        //    moves the two apart. The visit to the hidden grid makes them one again, as a side effect of the
        //    swap back.
        let settle = |term: &mut Term<Dropped>| {
            let last = term.columns().saturating_sub(1);
            let grid = term.grid_mut();
            for cursor in [&mut grid.cursor, &mut grid.saved_cursor] {
                if cursor.point.column.0 != last {
                    cursor.input_needs_wrap = false;
                }
            }
            if widened {
                mark_rows_written(grid);
            }
        };
        settle(term);
        with_hidden_grid(term, settle);
    }

    fn size(&self) -> (u16, u16) {
        let term = self.term.borrow();
        (clamp(term.columns()), clamp(term.screen_lines()))
    }

    fn modes(&self) -> CoreModes {
        let mode = *self.term.borrow().mode();
        CoreModes {
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
            focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
            cursor_visible: mode.contains(TermMode::SHOW_CURSOR),
            mouse_click: mode.contains(TermMode::MOUSE_REPORT_CLICK),
            mouse_drag: mode.contains(TermMode::MOUSE_DRAG),
            mouse_motion: mode.contains(TermMode::MOUSE_MOTION),
            mouse_sgr: mode.contains(TermMode::SGR_MOUSE),
            mouse_utf8: mode.contains(TermMode::UTF8_MOUSE),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
            application_cursor: mode.contains(TermMode::APP_CURSOR),
            application_keypad: mode.contains(TermMode::APP_KEYPAD),
            kitty_keyboard: kitty(mode),
            origin: mode.contains(TermMode::ORIGIN),
            insert: mode.contains(TermMode::INSERT),
            autowrap: mode.contains(TermMode::LINE_WRAP),
            linefeed_newline: mode.contains(TermMode::LINE_FEED_NEW_LINE),
        }
    }

    fn cursor(&self) -> CursorState {
        cursor_of(&self.term.borrow().grid().cursor)
    }

    fn history_len(&self) -> usize {
        self.term.borrow().grid().history_size()
    }

    fn row(&self, line: i32) -> RowDump {
        row(self.term.borrow().grid(), line)
    }

    fn dump(&self, history_lines: usize) -> ScreenDump {
        let mut term = self.term.borrow_mut();
        if !term.mode().contains(TermMode::ALT_SCREEN) {
            return ScreenDump {
                main_under_alt: None,
                active: dump_grid(&term, history_lines),
            };
        }
        let active = dump_grid(&term, 0);
        let main = with_hidden_grid(&mut term, |term| dump_grid(term, history_lines));
        ScreenDump {
            main_under_alt: Some(main),
            active,
        }
    }
}
