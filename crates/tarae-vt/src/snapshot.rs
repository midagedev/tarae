//! The snapshot: escape sequences that, written to a terminal in its initial state and of the same size,
//! rebuild what this one holds.
//!
//! Built from a [`ScreenDump`] and the modes only, never from the core, so it stays true whichever core is in
//! use. The order of the sections is the contract; each depends on the terminal state the earlier ones leave.

use std::fmt::Write as _;

use crate::cell::{Attrs, Cell, CellWidth, Color, Pen};
use crate::screen::{CursorState, RowDump, ScreenDump};
use crate::{Modes, MouseMode};

pub(crate) struct Parts<'a> {
    pub dump: &'a ScreenDump,
    pub modes: Modes,
    pub title: &'a str,
    /// 0-based inclusive, when not the whole screen.
    pub scroll_region: Option<(u16, u16)>,
    /// The kitty keyboard stack of the active screen, bottom first, and of the other screen.
    pub kitty_stack: &'a [u8],
    pub kitty_stack_inactive: &'a [u8],
    pub rows: u16,
}

/// A grid's dumped rows: those on the screen, and the scrollback that was dumped above them.
#[derive(Clone, Copy)]
struct Rows<'a> {
    history: &'a [RowDump],
    visible: &'a [RowDump],
}

impl<'a> Rows<'a> {
    fn of(rows: &'a [RowDump], screen_rows: u16) -> Self {
        let (history, visible) = rows.split_at(rows.len().saturating_sub(usize::from(screen_rows)));
        Self { history, visible }
    }
}

/// How the row being painted is reached from the soft-wrapped row above it.
#[derive(Clone, Copy)]
enum Wrap {
    /// By printing a blank in its first cell.
    Blank,
    /// By printing a wide character, which does not fit the row above. The pen of the column left empty.
    WideCharacter(Pen),
}

struct Writer {
    out: String,
    /// The rendition the receiving terminal currently has.
    pen: Pen,
    /// Rows of the screen being painted.
    screen_rows: u16,
}

fn color(out: &mut String, color: Color, foreground: bool) {
    let (base, bright, extended) = if foreground {
        (30, 90, 38)
    } else {
        (40, 100, 48)
    };
    // Writing to a String cannot fail.
    let _ = match color {
        Color::Default => Ok(()),
        Color::Indexed(index @ 0..=7) => write!(out, ";{}", base + u16::from(index)),
        Color::Indexed(index @ 8..=15) => write!(out, ";{}", bright + u16::from(index) - 8),
        Color::Indexed(index) => write!(out, ";{extended};5;{index}"),
        Color::Rgb(r, g, b) => write!(out, ";{extended};2;{r};{g};{b}"),
    };
}

impl Writer {
    /// Makes `pen` the current rendition. Always from a full reset, so the output never depends on history.
    fn pen(&mut self, pen: Pen) {
        const CODES: [(Attrs, &str); 11] = [
            (Attrs::BOLD, ";1"),
            (Attrs::DIM, ";2"),
            (Attrs::ITALIC, ";3"),
            (Attrs::UNDERLINE, ";4"),
            (Attrs::INVERSE, ";7"),
            (Attrs::HIDDEN, ";8"),
            (Attrs::STRIKETHROUGH, ";9"),
            (Attrs::DOUBLE_UNDERLINE, ";4:2"),
            (Attrs::CURLY_UNDERLINE, ";4:3"),
            (Attrs::DOTTED_UNDERLINE, ";4:4"),
            (Attrs::DASHED_UNDERLINE, ";4:5"),
        ];
        if pen == self.pen {
            return;
        }
        self.pen = pen;
        self.out.push_str("\x1b[0");
        for (attr, code) in CODES {
            if pen.attrs.contains(attr) {
                self.out.push_str(code);
            }
        }
        color(&mut self.out, pen.fg, true);
        color(&mut self.out, pen.bg, false);
        self.out.push('m');
    }

    fn cell(&mut self, cell: &Cell) {
        self.pen(cell.pen);
        self.out.push(cell.ch);
        self.out.push_str(&cell.combining);
    }

    /// A cell that cannot be reproduced as it is (half of a wide character with the other half gone).
    fn blank(&mut self, pen: Pen) {
        self.pen(pen);
        self.out.push(' ');
    }

    fn goto(&mut self, row: u16, col: u16) {
        let _ = write!(self.out, "\x1b[{};{}H", row + 1, col + 1);
    }

    /// Moves within the row, to a 0-based column.
    fn column(&mut self, col: usize) {
        let _ = write!(self.out, "\x1b[{}G", col + 1);
    }

    /// Prints a wide character over `col - 1` and `col` and erases its first half, which leaves a second half
    /// alone at `col`.
    fn lone_second(&mut self, col: usize, pen: Pen) {
        self.column(col - 1);
        self.pen(pen);
        self.out.push('\u{3000}');
        self.column(col - 1);
        self.pen(Pen::default());
        self.out.push_str("\x1b[X");
    }

    /// Prints the first `end` cells of an empty row, the cursor standing at its start.
    ///
    /// Halves of wide characters whose other half was erased or shifted away are terminal state too — writing
    /// over such a half later blanks its neighbour — so they are rebuilt the way they come about: the whole
    /// character is printed and the other half erased, deleted or pushed off the row. That happens first,
    /// while the cells it prints through are still empty.
    ///
    /// `wraps`: the row must end with the cursor about to wrap, which only printing the last cell achieves.
    fn cells(&mut self, cells: &[Cell], end: usize, wraps: bool) {
        let last = cells.len().saturating_sub(1);
        let lone_second = |col: usize| {
            cells[col].width == CellWidth::Continuation
                && (col == 0 || cells[col - 1].width != CellWidth::Wide)
        };
        let mut placed = vec![false; cells.len()];
        // A lone second half in the last column of a row that must end about to wrap. One way there: a wide
        // character printed onto it, which the core then takes back, leaving a blank beside it.
        let wrap_on_lone = wraps
            && last > 0
            && lone_second(last)
            && !lone_second(0)
            && cells[last - 1].width == CellWidth::Single
            && cells[last - 1].ch == ' '
            && cells[last - 1].combining.is_empty()
            && cells[last - 1].pen == cells[last].pen;
        if last > 0 && lone_second(0) {
            // A second half in the first column got there by a delete. Every lone second half is placed one
            // column to the right and the row is then shifted left by one.
            for col in (0..last).rev().filter(|col| lone_second(*col)) {
                self.lone_second(col + 1, cells[col].pen);
                placed[col] = true;
            }
            self.column(0);
            self.out.push_str("\x1b[P");
        } else {
            if last > 0 && cells[last].width == CellWidth::Wide && !wraps {
                // A first half alone in the last column: its second half was pushed off the row by an insert.
                self.column(last - 1);
                self.cell(&cells[last]);
                self.column(last - 1);
                self.pen(Pen::default());
                self.out.push_str("\x1b[@");
                placed[last] = true;
            }
            // Right to left: placing one prints through the cell on its left.
            for col in (1..=last)
                .rev()
                .filter(|col| lone_second(*col) && !(wraps && *col == last && !wrap_on_lone))
            {
                self.lone_second(col, cells[col].pen);
                placed[col] = true;
            }
        }
        if placed.contains(&true) {
            self.column(0);
        }
        let mut col = 0;
        while col < end {
            let cell = &cells[col];
            match cell.width {
                CellWidth::Single if wrap_on_lone && col + 1 == last => {
                    self.pen(cell.pen);
                    self.out.push('\u{3000}');
                    break;
                }
                CellWidth::Single => self.cell(cell),
                CellWidth::Wide if col < last => {
                    self.cell(cell);
                    if cells[col + 1].width == CellWidth::Continuation {
                        col += 1;
                    } else {
                        // A lone first half: erase the second, and go on from there.
                        self.column(col + 1);
                        self.pen(Pen::default());
                        self.out.push_str("\x1b[X");
                    }
                }
                // A lone half placed above: step over it.
                CellWidth::Wide | CellWidth::Continuation if placed[col] => {
                    if col < last {
                        self.out.push_str("\x1b[C");
                    }
                }
                // What is not rebuilt: a lone half where the last cell has to be printed, and the rarer
                // combinations of lone halves in both the first and the last column.
                CellWidth::Wide | CellWidth::Continuation => self.blank(cell.pen),
            }
            col += 1;
        }
    }

    /// Paints rows as one stream of lines from the home position: a row break is CR LF, except after a row that
    /// soft-wraps, where the next character wraps by itself and the terminal marks the row as wrapped again.
    /// With more rows than the screen has, the first ones scroll off into the receiver's scrollback, which is
    /// how history is restored.
    fn rows(&mut self, rows: &[RowDump]) {
        // Erase with the default background: a screen just switched to is filled with the pen's.
        self.pen(Pen::default());
        self.out.push_str("\x1b[H\x1b[J");
        let mut after: Option<Wrap> = None;
        // The cell left of a lone second half that ended the row above, still to be put in its place.
        let mut owed: Option<(usize, &Cell)> = None;
        for (index, row) in rows.iter().enumerate() {
            let last = index + 1 == rows.len();
            // The bottom row cannot be left "wrapping into" a row that does not exist.
            let wrapped = row.wrapped && !last;
            let cells = &row.cells;
            let used = cells
                .iter()
                .rposition(|cell| !cell.is_blank())
                .map_or(0, |at| at + 1);
            let mut end = if wrapped { cells.len() } else { used };
            // Printing is what performs the wrap, so something is printed before the row is addressed by
            // column. When the wrap scrolls, the new row is filled with the background of the pen in force;
            // with a non-default one every cell is painted to put it right.
            if let (Some(wrap), Some(first)) = (after, cells.first()) {
                let pen = match wrap {
                    Wrap::Blank => {
                        self.blank(first.pen);
                        first.pen
                    }
                    // A wide character does not fit the one column left: it wraps by itself and marks that
                    // column as left empty for it. A stand-in does it here and is erased again; the row's
                    // own cells follow as on any row.
                    Wrap::WideCharacter(pen) => {
                        self.pen(pen);
                        self.out.push('\u{3000}');
                        self.column(0);
                        self.pen(Pen::default());
                        self.out.push_str("\x1b[2X");
                        pen
                    }
                };
                self.column(0);
                if pen.bg != Color::Default {
                    end = cells.len();
                }
                if let Some((col, cell)) = owed.take() {
                    // The row above ended in a whole stand-in character. Its first half goes, and what
                    // belongs there is printed, now that the wrap is done and marked.
                    self.out.push_str("\x1b[A");
                    self.column(col);
                    self.pen(Pen::default());
                    self.out.push_str("\x1b[X");
                    if *cell != Cell::default() {
                        self.cell(cell);
                    }
                    self.out.push_str("\x1b[B");
                    self.column(0);
                }
            }
            // A row whose last column a wide character left empty is printed without that column.
            let pushed = cells
                .last()
                .filter(|_| wrapped && row.pushed_wide)
                .map(|cell| cell.pen);
            // A row that wraps and ends in a lone second half: only a whole wide character leaves that half
            // there with the cursor about to wrap. The row above must still be on the screen afterwards.
            let lone_end = wrapped
                && pushed.is_none()
                && self.screen_rows >= 2
                && cells.len() >= 2
                && cells[cells.len() - 1].width == CellWidth::Continuation
                && cells[cells.len() - 2].width == CellWidth::Single
                && cells[0].width != CellWidth::Continuation;
            if pushed.is_some() {
                self.cells(cells, cells.len() - 1, false);
                self.column(cells.len() - 1);
            } else if lone_end {
                let col = cells.len() - 2;
                // The cells before it. Given the whole row, `cells` would place the lone half itself, by a
                // wide character where the stand-in goes next; printing over a wide character in the first
                // columns takes away the mark of a wide character pushed down from the row above.
                let before = &cells[..col];
                if before.iter().all(|cell| cell.width == CellWidth::Single) {
                    self.cells(before, col, false);
                } else {
                    self.cells(cells, col, false);
                }
                self.column(col);
                self.pen(cells[col + 1].pen);
                self.out.push('\u{3000}');
                owed = Some((col, &cells[col]));
            } else {
                self.cells(cells, end, wrapped);
            }
            if !wrapped && !last {
                // A line feed that scrolls fills the new row with the current background.
                if self.pen.bg != Color::Default {
                    self.pen(Pen::default());
                }
                self.out.push_str("\r\n");
            }
            after = match (wrapped, pushed) {
                (false, _) => None,
                (true, Some(pen)) => Some(Wrap::WideCharacter(pen)),
                (true, None) => Some(Wrap::Blank),
            };
        }
    }

    /// Prints the cell in the last column of `cells` again (both halves, if it is wide), which leaves the
    /// cursor on it and about to wrap. `false` when that cell is half a character.
    fn reprint_last(&mut self, goto_row: u16, cells: &[Cell]) -> bool {
        let Some(last) = cells.len().checked_sub(1) else {
            return false;
        };
        let col = match cells[last].width {
            CellWidth::Single => last,
            CellWidth::Continuation if last > 0 && cells[last - 1].width == CellWidth::Wide => {
                last - 1
            }
            CellWidth::Continuation | CellWidth::Wide => return false,
        };
        self.goto(goto_row, u16::try_from(col).unwrap_or(u16::MAX));
        self.cell(&cells[col]);
        true
    }

    /// Puts the cursor at `cursor` with `pen`.
    ///
    /// `region`: the scrolling region in force, 0-based inclusive. `origin`: CUP counts from its top.
    fn cursor(
        &mut self,
        cursor: CursorState,
        pen: Pen,
        rows: Rows<'_>,
        region: (u16, u16),
        origin: bool,
    ) {
        let CursorState {
            row,
            col,
            pending_wrap,
        } = cursor;
        let origin_top = if origin { region.0 } else { 0 };
        let last_col = rows
            .visible
            .get(usize::from(row))
            .map_or(0, |row| row.cells.len().saturating_sub(1));
        if pending_wrap && usize::from(col) == last_col {
            self.about_to_wrap(row, rows, region, origin);
        } else {
            self.goto(row.saturating_sub(origin_top), col);
        }
        self.pen(pen);
    }

    /// Leaves the cursor on the last column of `row`, about to wrap: the state printing in that column leaves.
    fn about_to_wrap(&mut self, row: u16, rows: Rows<'_>, region: (u16, u16), origin: bool) {
        let Rows { history, visible } = rows;
        let origin_top = if origin { region.0 } else { 0 };
        let at = |row: u16| visible.get(usize::from(row));
        // The bottom row's soft-wrap mark is not painted (see `rows`), so it counts as absent throughout.
        let marked = |row: u16| {
            usize::from(row) + 1 < visible.len() && at(row).is_some_and(|row| row.wrapped)
        };
        // Printing the row's last cell once more does it, and is what any terminal understands. But printing
        // takes the row's soft-wrap mark away, and printing a wide character in the first columns takes away
        // the mark the row above carries for it.
        let harmless = |row: u16| {
            at(row).is_some_and(|here| {
                // The cell printed again is a wide character that starts in the first two columns.
                let wide_at_start = (2..=3).contains(&here.cells.len())
                    && here.cells[here.cells.len() - 2].width == CellWidth::Wide;
                let above = match row.checked_sub(1) {
                    Some(above) => at(above),
                    None => history.last(),
                };
                let above_pushed = above.is_some_and(|above| above.pushed_wide);
                !(marked(row) || wide_at_start && above_pushed)
            })
        };
        if let Some(here) = at(row)
            && harmless(row)
            && self.reprint_last(row.saturating_sub(origin_top), &here.cells)
        {
            return;
        }
        // Else a neighbouring row lends the state: its last cell is printed, and an index or reverse index,
        // which keep the state, steps over. Not across the edge of the scrolling region, where they scroll.
        if !origin {
            if let Some(below) =
                at(row + 1).filter(|_| harmless(row + 1) && row + 1 != region.0 && row < region.1)
                && self.reprint_last(row + 1, &below.cells)
            {
                self.out.push_str("\x1bM");
                return;
            }
            if let Some(above) = row
                .checked_sub(1)
                .and_then(at)
                .filter(|_| harmless(row - 1) && row - 1 != region.1)
                && self.reprint_last(row - 1, &above.cells)
            {
                self.out.push_str("\x1bD");
                return;
            }
        }
        // Last resort, for this crate's own terminal: with autowrap off, a wide character sent to the last
        // column is not printed and leaves exactly this state. Other terminals may draw it over that cell.
        self.out.push_str("\x1b[?7l");
        self.goto(
            row.saturating_sub(origin_top),
            u16::try_from(at(row).map_or(0, |row| row.cells.len().saturating_sub(1)))
                .unwrap_or(u16::MAX),
        );
        self.out.push_str("\u{3000}\x1b[?7h");
    }

    /// Rebuilds a kitty keyboard stack and the flags in force, which differ from the top of the stack when the
    /// program set them without pushing.
    fn kitty_keyboard(&mut self, stack: &[u8], flags: u8) {
        for entry in stack {
            let _ = write!(self.out, "\x1b[>{entry}u");
        }
        if flags != stack.last().copied().unwrap_or(0) {
            let _ = write!(self.out, "\x1b[={flags};1u");
        }
    }

    /// Designates G0–G3 as line drawing where `line_drawing` says so, or back to ASCII with `on == false`.
    fn charsets(&mut self, line_drawing: [bool; 4], on: bool) {
        for (designate, _) in ['(', ')', '*', '+']
            .into_iter()
            .zip(line_drawing)
            .filter(|(_, set)| *set)
        {
            self.out.push('\x1b');
            self.out.push(designate);
            self.out.push(if on { '0' } else { 'B' });
        }
    }

    fn private_mode(&mut self, mode: u16, on: bool, initially: bool) {
        if on != initially {
            let _ = write!(self.out, "\x1b[?{mode}{}", if on { 'h' } else { 'l' });
        }
    }
}

pub(crate) fn build(parts: &Parts<'_>) -> Vec<u8> {
    let Parts {
        dump,
        modes,
        title,
        scroll_region,
        kitty_stack,
        kitty_stack_inactive,
        rows,
    } = *parts;
    let mut writer = Writer {
        out: String::new(),
        pen: Pen::default(),
        screen_rows: rows,
    };
    let whole = (0, rows.saturating_sub(1));
    // 1. A known ground to paint on. On a terminal in its initial state all of this changes nothing.
    writer
        .out
        .push_str("\x1b[?1049l\x1b[0m\x1b[r\x1b[?6l\x1b[?7h\x1b[4l\x1b[20l\x0f\x1b(B");

    // The alternate screen's keyboard stack while the main screen is up: only reachable by going there.
    if dump.main_under_alt.is_none() && !kitty_stack_inactive.is_empty() {
        writer.out.push_str("\x1b[?1049h");
        writer.kitty_keyboard(
            kitty_stack_inactive,
            kitty_stack_inactive.last().copied().unwrap_or(0),
        );
        writer.out.push_str("\x1b[?1049l");
    }

    // 2. While the alternate screen is up, the main screen under it: content, cursor, keyboard flags. Entering
    //    the alternate screen then copies that cursor, as it did when the program entered it.
    if let Some(main) = &dump.main_under_alt {
        writer.rows(&main.rows);
        writer.cursor(
            main.cursor,
            main.pen,
            Rows::of(&main.rows, rows),
            whole,
            false,
        );
        writer.kitty_keyboard(kitty_stack_inactive, main.kitty_keyboard);
        writer.charsets(main.line_drawing, true);
        writer.out.push_str("\x1b[?1049h");
        writer.charsets(main.line_drawing, false);
    }

    // 3. The active grid.
    let grid = &dump.active;
    writer.rows(&grid.rows);
    let visible = Rows::of(&grid.rows, rows);

    // 4. The saved cursor (DECSC), by putting the cursor there and saving it.
    writer.cursor(grid.saved_cursor, grid.saved_pen, visible, whole, false);
    writer.charsets(grid.saved_line_drawing, true);
    writer.out.push_str("\x1b7");
    writer.charsets(grid.saved_line_drawing, false);

    // 5. Scrolling region, then origin mode: both move the cursor home, so they come before the cursor.
    if let Some((top, bottom)) = scroll_region {
        // A one-row region exists only as the bottom row, set by naming a bottom below the screen.
        let below = if top == bottom { 2 } else { 1 };
        let _ = write!(writer.out, "\x1b[{};{}r", top + 1, bottom + below);
    }
    if modes.origin {
        writer.out.push_str("\x1b[?6h");
    }

    // 6. The cursor and the pen. Insert and no-autowrap would change how the re-printed cell lands, so they
    //    follow it; none of what follows moves the cursor or clears a pending wrap.
    writer.cursor(
        grid.cursor,
        grid.pen,
        visible,
        scroll_region.unwrap_or(whole),
        modes.origin,
    );
    if modes.insert {
        writer.out.push_str("\x1b[4h");
    }
    if modes.linefeed_newline {
        writer.out.push_str("\x1b[20h");
    }
    writer.private_mode(7, modes.autowrap, true);
    writer.charsets(grid.line_drawing, true);

    // 7. Input modes.
    writer.private_mode(1, modes.application_cursor, false);
    if modes.application_keypad {
        writer.out.push_str("\x1b=");
    }
    writer.private_mode(25, modes.cursor_visible, true);
    writer.private_mode(1000, modes.mouse == MouseMode::Click, false);
    writer.private_mode(1002, modes.mouse == MouseMode::Drag, false);
    writer.private_mode(1003, modes.mouse == MouseMode::Motion, false);
    writer.private_mode(1006, modes.mouse_sgr, false);
    writer.private_mode(1005, modes.mouse_utf8, false);
    writer.private_mode(1007, modes.alternate_scroll, true);
    writer.private_mode(1004, modes.focus_reporting, false);
    writer.private_mode(2004, modes.bracketed_paste, false);
    writer.kitty_keyboard(kitty_stack, modes.kitty_keyboard);
    if !title.is_empty() {
        let _ = write!(writer.out, "\x1b]2;{title}\x1b\\");
    }

    // 8. Last, because a terminal that honours it stops painting until it is switched off.
    writer.private_mode(2026, modes.synchronized_output, false);
    writer.out.into_bytes()
}
