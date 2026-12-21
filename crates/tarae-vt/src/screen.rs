//! The seam between tarae and whichever emulator core keeps the grid.
//!
//! Everything outside `core_alacritty.rs` talks to the core through [`Screen`] and the plain data types here, so
//! replacing the core is one new file and one line in `Terminal::new`.

use crate::cell::{Cell, Pen};

/// Modes the core tracks. `synchronized_output` is not among them: the scanner owns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CoreModes {
    pub bracketed_paste: bool,
    pub alt_screen: bool,
    pub focus_reporting: bool,
    pub cursor_visible: bool,
    pub mouse_click: bool,
    pub mouse_drag: bool,
    pub mouse_motion: bool,
    pub mouse_sgr: bool,
    pub mouse_utf8: bool,
    pub alternate_scroll: bool,
    pub application_cursor: bool,
    pub application_keypad: bool,
    pub kitty_keyboard: u8,
    pub origin: bool,
    pub insert: bool,
    pub autowrap: bool,
    pub linefeed_newline: bool,
}

/// Where the cursor is. `pending_wrap`: it sits on the last column and the next printed character wraps first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CursorState {
    pub row: u16,
    pub col: u16,
    pub pending_wrap: bool,
}

/// One row of a grid and whether it continues on the next row (soft wrap).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RowDump {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
    /// The last cell is empty because the wide character that came next did not fit and went to the next row.
    pub pushed_wide: bool,
}

/// Everything about one grid (main or alternate) a snapshot needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GridDump {
    /// Scrollback rows first (oldest first), then the visible rows.
    pub rows: Vec<RowDump>,
    pub cursor: CursorState,
    pub pen: Pen,
    pub saved_cursor: CursorState,
    pub saved_pen: Pen,
    /// The kitty keyboard flags in force on this grid.
    pub kitty_keyboard: u8,
    /// Which of G0–G3 are designated as DEC special graphics (line drawing).
    pub line_drawing: [bool; 4],
    /// The same, as the saved cursor holds it.
    pub saved_line_drawing: [bool; 4],
}

/// Both grids. `main` is present only while the alternate screen is active, when it is the hidden one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScreenDump {
    pub main_under_alt: Option<GridDump>,
    pub active: GridDump,
}

/// An emulator core: bytes in, grid out.
pub(crate) trait Screen {
    /// Parses and applies `bytes`. May be called with a sequence split anywhere.
    fn feed(&mut self, bytes: &[u8]);
    fn resize(&mut self, cols: u16, rows: u16);
    /// `(cols, rows)`.
    fn size(&self) -> (u16, u16);
    fn modes(&self) -> CoreModes;
    fn cursor(&self) -> CursorState;
    /// Scrollback rows held for the active grid.
    fn history_len(&self) -> usize;
    /// A row of the active grid: `0..rows` are visible, `-1` is the newest scrollback row.
    fn row(&self, line: i32) -> RowDump;
    /// Both grids with up to `history_lines` of scrollback for the main one.
    fn dump(&self, history_lines: usize) -> ScreenDump;
}
