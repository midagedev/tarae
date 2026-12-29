//! The snapshot: escape sequences that, written to a terminal in its initial state and of the same size,
//! rebuild what this one holds.
//!
//! The order of the sections in [`build`] is the contract; each depends on the terminal state the earlier ones
//! leave.

use std::fmt::Write as _;

use yeoul::{Charset, char_width};

use crate::cell::{Attrs, Cell, CellWidth, Color, Pen};
use crate::core::{CursorDump, GridDump, RowDump, ScreenDump};
use crate::link::Link;
use crate::picture::PicturesDump;
use crate::{Modes, MouseMode};

struct Writer {
    out: String,
    /// The rendition the receiving terminal currently has.
    pen: Pen,
    /// The link that is open there, or 0.
    link: u16,
    /// How many of a grid's rows are on the screen. The ones before them are scrollback.
    screen_rows: usize,
    /// Whether the receiving terminal currently is in mode 2027, where a character can join the one before it.
    clusters: bool,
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

/// Whether the cell takes mode 2027 to print. Without it a flag or a family is several characters, and a heart
/// that a variation selector made wide is narrow; with it, one that is narrow would become wide.
fn is_cluster(cell: &Cell) -> bool {
    let cols = match cell.width {
        CellWidth::Single => 1,
        CellWidth::Wide => 2,
        CellWidth::Continuation => return false,
    };
    char_width(cell.ch) != cols || cell.combining.chars().any(|ch| char_width(ch) > 0)
}

/// The number of the link that a cell of a row with cells has.
fn link_at(row: &RowDump, col: usize) -> u16 {
    row.links.get(col).copied().unwrap_or(0)
}

impl Writer {
    /// Makes `pen` the current rendition. Always from a full reset, so the output never depends on history.
    fn pen(&mut self, pen: Pen) {
        if pen == self.pen {
            return;
        }
        self.pen = pen;
        self.out.push_str("\x1b[0");
        if !pen.attrs.is_empty() {
            for (attr, code) in &[
                (Attrs::BOLD, ";1"),
                (Attrs::DIM, ";2"),
                (Attrs::ITALIC, ";3"),
                (Attrs::UNDERLINE, ";4"),
                (Attrs::BLINK, ";5"),
                (Attrs::INVERSE, ";7"),
                (Attrs::HIDDEN, ";8"),
                (Attrs::STRIKETHROUGH, ";9"),
                (Attrs::DOUBLE_UNDERLINE, ";4:2"),
                (Attrs::CURLY_UNDERLINE, ";4:3"),
                (Attrs::DOTTED_UNDERLINE, ";4:4"),
                (Attrs::DASHED_UNDERLINE, ";4:5"),
                (Attrs::OVERLINE, ";53"),
            ] {
                if pen.attrs.contains(*attr) {
                    self.out.push_str(code);
                }
            }
        }
        color(&mut self.out, pen.fg, true);
        color(&mut self.out, pen.bg, false);
        self.out.push('m');
    }

    /// Makes `link` the open one, or closes the one that is. Not anew if it is open already: without an `id` that would be
    /// another link.
    fn link(&mut self, link: u16, links: &[Link]) {
        if link == self.link {
            return;
        }
        self.link = link;
        let link = links.get(usize::from(link).wrapping_sub(1));
        let (id, uri) = link.map_or(("", ""), |link| (link.id.as_str(), link.uri.as_str()));
        let key = if id.is_empty() { "" } else { "id=" };
        let _ = write!(self.out, "\x1b]8;{key}{id};{uri}\x1b\\");
    }

    fn cell(&mut self, cell: &Cell, link: u16, links: &[Link]) {
        self.grapheme_clusters(is_cluster(cell));
        if self.clusters {
            // A control that does nothing but end the cluster before it.
            self.out.push('\0');
        }
        self.link(link, links);
        self.pen(cell.pen);
        self.out.push(cell.ch);
        self.out.push_str(&cell.combining);
    }

    fn grapheme_clusters(&mut self, on: bool) {
        self.private_mode(2027, on, self.clusters);
        self.clusters = on;
    }

    /// The first `end` columns of a row with cells.
    fn cells(&mut self, row: &RowDump, end: usize, links: &[Link]) {
        for (col, cell) in row.cells[..end].iter().enumerate() {
            // It came with the character before it.
            if cell.width != CellWidth::Continuation {
                self.cell(cell, link_at(row, col), links);
            }
        }
    }

    /// The first `end` columns of a row.
    fn row(&mut self, dump: &RowDump, end: usize, links: &[Link]) {
        let Some(row) = &dump.text else {
            return self.cells(dump, end, links);
        };
        let mut at = 0;
        for &(to, pen, link) in &row.runs {
            if to > at {
                self.grapheme_clusters(false);
                self.link(link, links);
                self.pen(pen);
                self.out.push_str(&row.text[at..to]);
                at = to;
            }
        }
        if end > row.used {
            self.grapheme_clusters(false);
            self.link(0, links);
            self.pen(Pen::default());
            for _ in row.used..end {
                self.out.push(' ');
            }
        }
    }

    fn goto(&mut self, row: usize, col: usize) {
        let _ = write!(self.out, "\x1b[{};{}H", row + 1, col + 1);
    }

    /// Paints rows as one stream of lines from the home position: a row break is CR LF, except after a row that
    /// soft-wraps, where the next character wraps by itself and the terminal marks the row as wrapped again.
    /// With more rows than the screen has, the first ones scroll off into the receiver's scrollback, which is
    /// how history is restored.
    fn rows(&mut self, rows: &[RowDump], pictures: &PicturesDump, links: &[Link]) {
        // Erase with the default background: a screen just switched to is filled with the pen's.
        self.pen(Pen::default());
        self.out.push_str("\x1b[H\x1b[J");
        self.out.push_str(pictures.send());
        // The row above, when it runs on into this one.
        let mut above: Option<&RowDump> = None;
        for (index, row) in rows.iter().enumerate() {
            let last = index + 1 == rows.len();
            // How many columns there are, how many are not blank at the end, and the pen of the first.
            let (cols, mut end, first) = match &row.text {
                Some(text) => (
                    text.cols,
                    text.used,
                    text.runs.first().map_or(Pen::default(), |run| run.1),
                ),
                None => (
                    row.cells.len(),
                    row.cells
                        .iter()
                        .rposition(|cell| !cell.is_blank())
                        .map_or(0, |at| at + 1)
                        .max(row.links.len()),
                    row.cells.first().map_or(Pen::default(), |cell| cell.pen),
                ),
            };
            if let Some(above) = above.filter(|_| cols > 0) {
                // Printing is what performs the wrap.
                end = end.max(1);
                let mut pen = first;
                if above.pushed_wide {
                    // A wide character does not fit the one column left: it wraps by itself, and that column gets
                    // its pen. A stand-in does it here and is erased again.
                    pen = above.cells.last().map_or(pen, |cell| cell.pen);
                    self.pen(pen);
                    self.link(link_at(above, above.cells.len().wrapping_sub(1)), links);
                    self.out.push_str("\u{3000}\r");
                    self.pen(Pen::default());
                    self.out.push_str("\x1b[2X");
                }
                // A wrap that scrolls fills the new row with the background of the pen in force.
                if pen.bg != Color::Default {
                    end = cols;
                }
            }
            // The bottom row cannot be left "wrapping into" a row that does not exist.
            above = Some(row).filter(|row| row.wrapped && !last);
            if above.is_some() {
                end = cols - usize::from(row.pushed_wide);
            }
            self.row(row, end, links);
            // After all of the rows they are in, as what is printed takes the place of some.
            if let Some(put) = pictures.after_row(index) {
                self.out.push_str(put);
            }
            if above.is_none() && !last {
                // A line feed that scrolls does the same.
                if self.pen.bg != Color::Default {
                    self.pen(Pen::default());
                }
                self.out.push_str("\r\n");
            }
        }
    }

    /// Puts the cursor at `cursor` with its pen and its link. `top` is the row that CUP counts from.
    fn cursor(
        &mut self,
        cursor: &CursorDump,
        rows: &[RowDump],
        top: u16,
        autowrap: bool,
        links: &[Link],
    ) {
        let (row, col) = (usize::from(cursor.row), usize::from(cursor.col));
        let visible = &rows[rows.len().saturating_sub(self.screen_rows)..];
        let line = row - usize::from(top.min(cursor.row));
        match visible.get(row) {
            // About to wrap: the state that printing in the last column leaves.
            Some(here) if cursor.pending_wrap && col + 1 == here.cells.len() => {
                if here.wrapped && row + 1 < visible.len() {
                    // Printing there would take the row's soft-wrap mark away. With autowrap off, a wide character
                    // sent to the last column is not printed and leaves exactly this state.
                    self.out.push_str("\x1b[?7l");
                    self.goto(line, col);
                    self.out.push('\u{3000}');
                    if autowrap {
                        self.out.push_str("\x1b[?7h");
                    }
                } else {
                    // The last cell once more, which is what any terminal understands.
                    let start = col - usize::from(here.cells[col].width == CellWidth::Continuation);
                    self.goto(line, start);
                    self.cell(&here.cells[start], link_at(here, start), links);
                }
            }
            _ => self.goto(line, col),
        }
        self.pen(cursor.pen);
        self.link(cursor.link, links);
    }

    /// The saved cursor (DECSC), put in place to be saved by whatever comes next. Under origin mode, if it was
    /// saved with that; the region is still the whole screen, so rows count the same.
    fn saved_cursor(&mut self, grid: &GridDump, links: &[Link]) {
        if grid.saved_origin {
            self.out.push_str("\x1b[?6h");
        }
        self.cursor(&grid.saved_cursor, &grid.rows, 0, true, links);
        self.designate(&grid.saved_cursor);
    }

    /// Takes back what [`Writer::saved_cursor`] switched on.
    fn end_saved_cursor(&mut self, grid: &GridDump) {
        for (slot, set) in ['(', ')', '*', '+']
            .into_iter()
            .zip(grid.saved_cursor.charsets)
        {
            if set != Charset::Ascii {
                self.out.push('\x1b');
                self.out.push(slot);
                self.out.push('B');
            }
        }
        if grid.saved_origin {
            self.out.push_str("\x1b[?6l");
        }
    }

    fn designate(&mut self, cursor: &CursorDump) {
        for (slot, set) in ['(', ')', '*', '+'].into_iter().zip(cursor.charsets) {
            let set = match set {
                Charset::Ascii => continue,
                Charset::LineDrawing => '0',
                Charset::British => 'A',
            };
            self.out.push('\x1b');
            self.out.push(slot);
            self.out.push(set);
        }
    }

    fn kitty_keyboard(&mut self, stack: &[u8]) {
        for flags in stack {
            let _ = write!(self.out, "\x1b[>{flags}u");
        }
    }

    fn private_mode(&mut self, mode: u16, on: bool, initially: bool) {
        if on != initially {
            let _ = write!(self.out, "\x1b[?{mode}{}", if on { 'h' } else { 'l' });
        }
    }
}

pub(crate) fn build(dump: &ScreenDump, modes: &Modes, title: &str) -> Vec<u8> {
    let grid = &dump.active;
    let links: &[Link] = &dump.links;
    let mut writer = Writer {
        out: String::new(),
        pen: Pen::default(),
        link: 0,
        screen_rows: dump.screen_rows,
        clusters: false,
    };
    // 1. A known ground to paint on. On a terminal in its initial state all of this changes nothing.
    writer.out.push_str(
        "\x1b[?1049l\x1b[0m\x1b]8;;\x1b\\\x1b[r\x1b[?6l\x1b[?7h\x1b[4l\x1b[20l\x0f\x1b(B",
    );

    match &dump.main_under_alt {
        // 2. While the alternate screen is up, the main screen under it: content, saved cursor, keyboard flags.
        //    Entering the alternate screen saves the cursor, as it did when the program entered it.
        Some(main) => {
            writer.rows(&main.rows, &main.pictures, links);
            writer.kitty_keyboard(&dump.kitty_stack_hidden);
            writer.saved_cursor(main, links);
            writer.out.push_str("\x1b[?1049h");
            writer.end_saved_cursor(main);
        }
        // The alternate screen's keyboard stack while the main screen is up: only reachable by going there.
        None if !dump.kitty_stack_hidden.is_empty() => {
            writer.out.push_str("\x1b[?1049h");
            writer.kitty_keyboard(&dump.kitty_stack_hidden);
            writer.out.push_str("\x1b[?1049l");
        }
        None => {}
    }

    // 3. The active grid.
    writer.rows(&grid.rows, &grid.pictures, links);

    // 4. The saved cursor, by putting the cursor there and saving it.
    writer.saved_cursor(grid, links);
    writer.out.push_str("\x1b7");
    writer.end_saved_cursor(grid);

    // 5. Scrolling region, then origin mode: both move the cursor home, so they come before the cursor. So does
    //    autowrap, because switching it off ends a pending wrap.
    if let Some((top, end)) = dump.scroll_region {
        let _ = write!(writer.out, "\x1b[{};{end}r", top + 1);
    }
    writer.private_mode(6, modes.origin, false);
    writer.private_mode(7, modes.autowrap, true);

    // 6. The cursor and the pen. Insert would change how the re-printed cell lands, so it follows; none of what
    //    follows moves the cursor or clears a pending wrap.
    let top = match dump.scroll_region {
        Some((top, _)) if modes.origin => top,
        _ => 0,
    };
    writer.cursor(&grid.cursor, &grid.rows, top, modes.autowrap, links);
    if modes.insert {
        writer.out.push_str("\x1b[4h");
    }
    if modes.linefeed_newline {
        writer.out.push_str("\x1b[20h");
    }
    writer.designate(&grid.cursor);
    writer.grapheme_clusters(dump.grapheme_clusters);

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
    writer.private_mode(2031, modes.color_scheme_reports, false);
    writer.kitty_keyboard(&dump.kitty_stack);
    if !title.is_empty() {
        let _ = write!(writer.out, "\x1b]2;{title}\x1b\\");
    }

    // 8. Last, because a terminal that honours it stops painting until it is switched off.
    writer.private_mode(2026, modes.synchronized_output, false);
    writer.out.into_bytes()
}

#[cfg(test)]
mod tests {
    use crate::core::Core;
    use crate::{Modes, MouseMode};

    /// What rows taken as text paint is what the same rows taken as cells paint.
    #[test]
    fn a_row_of_text_is_painted_as_its_cells_are() {
        const PIECES: [&str; 29] = [
            "word",
            "a longer piece of text ",
            "   ",
            "\u{d55c}\u{ae00}",
            "\u{2500}\u{2502}\u{2588}",
            "e\u{301}",
            "\u{2764}\u{fe0f}",
            "\u{1f468}\u{200d}\u{1f469}",
            "\u{1f1f0}\u{1f1f7}",
            "\u{1100}\u{1161}",
            "\x1b[31m",
            "\x1b[1;4;48;5;20m",
            "\x1b[7m",
            "\x1b[m",
            "\x1b[m",
            "\x1b[K",
            "\x1b[1K",
            "\x1b[5C",
            "\x1b[3D",
            "\x1b[2@",
            "\x1b[?2027h",
            "\x1b[?2027l",
            "\r\n",
            "\r\n",
            "\r\n",
            "\t",
            "\x1b]8;;a:b\x1b\\",
            "\x1b]8;id=1;c\x1b\\",
            "\x1b]8;;\x1b\\",
        ];
        let modes = Modes {
            bracketed_paste: false,
            alt_screen: false,
            focus_reporting: false,
            color_scheme_reports: false,
            cursor_visible: true,
            mouse: MouseMode::Off,
            mouse_sgr: false,
            mouse_utf8: false,
            alternate_scroll: true,
            synchronized_output: false,
            application_cursor: false,
            application_keypad: false,
            kitty_keyboard: 0,
            origin: false,
            insert: false,
            autowrap: true,
            linefeed_newline: false,
        };
        let mut random = 1u64;
        let (mut as_text, mut as_cells) = (0, 0);
        for round in 0..400 {
            let mut core = Core::new(5 + round % 30, 3, 500);
            for _ in 0..300 {
                random = random
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                core.feed(PIECES[(random >> 40) as usize % PIECES.len()].as_bytes());
            }
            let quick = core.dump(500, 0, usize::MAX);
            let mut slow = quick.clone();
            let rows = slow.active.rows.len();
            let mut links = core.links();
            for (index, row) in slow.active.rows.iter_mut().enumerate() {
                match row.text {
                    Some(_) => as_text += 1,
                    None => as_cells += 1,
                }
                let line = index as isize - (rows - slow.screen_rows) as isize;
                *row = core.row_dump(line, &mut links).unwrap();
            }
            let paint = |dump| String::from_utf8(super::build(dump, &modes, "")).unwrap();
            assert_eq!(paint(&quick), paint(&slow), "round {round}");
        }
        assert!(as_text > 5_000 && as_cells > 1_000, "{as_text} {as_cells}");
    }
}
