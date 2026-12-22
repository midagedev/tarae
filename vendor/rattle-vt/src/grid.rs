//! One screen: its rows, its scrollback, its cursor and what belongs to each screen separately.

use crate::cell::{Pen, Style};
use crate::link::LinkId;
use crate::packed::Packed;
use crate::reflow;
use crate::row::{Line, Row};
use std::collections::VecDeque;

/// A character set that can be designated as G0-G3.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Charset {
    /// ASCII. Other sets this library doesn't know count as ASCII too.
    #[default]
    Ascii,
    /// DEC Special Graphics: line drawing in place of the lowercase letters.
    LineDrawing,
    /// The British set: ASCII with the pound sign in place of the number sign.
    British,
}

/// The cursor and the state that DECSC saves with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    /// The row on the visible screen, from 0.
    pub row: usize,
    /// The column, from 0.
    pub col: usize,
    /// The cursor is on the last column and has printed there: the next character goes to the next row first.
    pub pending_wrap: bool,
    /// Colours and rendition for the text printed next.
    pub pen: Pen,
    /// What is designated as G0-G3.
    pub charsets: [Charset; 4],
    /// Which of G0-G3 is in use.
    pub active_charset: usize,
    /// G2 or G3 for the next character only (SS2, SS3).
    pub single_shift: Option<usize>,
}

/// A stack this deep is a program that pushes in a loop. The protocol has the oldest entry go then.
const MAX_KITTY_STACK: usize = 256;

/// A screen, main or alternate.
#[derive(Clone, Debug)]
pub struct Grid {
    cols: usize,
    rows: usize,
    /// The scrollback, oldest first.
    history: VecDeque<Packed>,
    /// The visible rows.
    screen: VecDeque<Line>,
    max_history: usize,
    pub(crate) cursor: Cursor,
    pub(crate) saved: Cursor,
    /// DECOM as DECSC saved it.
    pub(crate) saved_origin: bool,
    /// The flags in force are the last entry's. Empty means none.
    kitty: Vec<u8>,
}

impl Grid {
    pub(crate) fn new(cols: usize, rows: usize, max_history: usize) -> Grid {
        let mut screen = VecDeque::with_capacity(rows);
        for _ in 0..rows {
            screen.push_back(Line::blank(cols, Style::default()));
        }
        Grid {
            cols,
            rows,
            history: VecDeque::new(),
            screen,
            max_history,
            cursor: Cursor::default(),
            saved: Cursor::default(),
            saved_origin: false,
            kitty: Vec::new(),
        }
    }

    /// How many rows of scrollback there are.
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// A row: `0..rows` are visible, `-1` is the newest one in the scrollback.
    #[must_use]
    pub fn row(&self, line: isize) -> Option<Row<'_>> {
        if let Ok(row) = usize::try_from(line) {
            return self.screen.get(row).map(Row::on_screen);
        }
        let index = self.history.len().checked_sub(line.unsigned_abs())?;
        let packed = self.history.get(index)?;
        Some(Row::in_scrollback(packed, self.cols))
    }

    /// The cursor.
    #[must_use]
    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    /// The cursor as DECSC saved it, or in its initial state.
    #[must_use]
    pub fn saved_cursor(&self) -> &Cursor {
        &self.saved
    }

    /// Origin mode as DECSC saved it, which DECRC brings back.
    #[must_use]
    pub fn saved_origin(&self) -> bool {
        self.saved_origin
    }

    /// The kitty keyboard flags of this screen that a pop brings back, oldest first, and the ones in force last.
    /// Empty if none were set.
    #[must_use]
    pub fn kitty_stack(&self) -> &[u8] {
        &self.kitty
    }

    /// The kitty keyboard flags in force on this screen.
    #[must_use]
    pub fn kitty_keyboard(&self) -> u8 {
        self.kitty.last().copied().unwrap_or(0)
    }

    pub(crate) fn kitty_set(&mut self, flags: u8) {
        match self.kitty.last_mut() {
            Some(top) => *top = flags,
            None => self.kitty.push(flags),
        }
    }

    pub(crate) fn kitty_push(&mut self, flags: u8) {
        if self.kitty.len() == MAX_KITTY_STACK {
            self.kitty.remove(0);
        }
        self.kitty.push(flags);
    }

    pub(crate) fn kitty_pop(&mut self, count: usize) {
        let kept = self.kitty.len().saturating_sub(count);
        self.kitty.truncate(kept);
    }

    /// A visible row.
    pub(crate) fn line(&mut self, row: usize) -> &mut Line {
        &mut self.screen[row]
    }

    /// The row the cursor is on.
    pub(crate) fn cursor_line(&mut self) -> &mut Line {
        self.line(self.cursor.row)
    }

    /// The links of all cells and of both cursors.
    pub(crate) fn links(&mut self) -> impl Iterator<Item = &mut LinkId> {
        let runs = self.history.iter_mut().flat_map(|row| row.runs.iter_mut());
        let styles = self
            .screen
            .iter_mut()
            .flat_map(|line| line.styles.iter_mut());
        runs.map(|run| &mut run.style.link)
            .chain(styles.map(|style| &mut style.link))
            .chain([&mut self.cursor.pen.link, &mut self.saved.pen.link])
    }

    fn trim_history(&mut self) {
        while self.history.len() > self.max_history {
            self.history.pop_front();
        }
    }

    pub(crate) fn max_history(&self) -> usize {
        self.max_history
    }

    pub(crate) fn clear_history(&mut self) {
        self.history.clear();
    }

    /// Blanks the visible rows `start..end`.
    pub(crate) fn clear_rows(&mut self, start: usize, end: usize, style: Style) {
        for row in start..end {
            self.line(row).clear(style);
        }
    }

    /// Moves the rows `top..bottom` up by `count`. Rows that leave at the top of the screen go to the scrollback.
    pub(crate) fn scroll_up(&mut self, top: usize, bottom: usize, count: usize, style: Style) {
        if top > 0 || self.max_history == 0 {
            self.delete_rows(top, bottom, count, style);
            return;
        }
        for _ in 0..count.min(bottom) {
            if let Some(mut line) = self.screen.pop_front() {
                if self.history.len() == self.max_history {
                    self.history.pop_front();
                }
                self.history.push_back(Packed::new(&line));
                line.clear(style);
                self.screen.insert(bottom - 1, line);
            }
        }
    }

    /// Removes `count` rows at `top`; the rest up to `bottom` moves up and blank rows fill the end.
    pub(crate) fn delete_rows(&mut self, top: usize, bottom: usize, count: usize, style: Style) {
        for _ in 0..count.min(bottom - top) {
            if let Some(mut line) = self.screen.remove(top) {
                line.clear(style);
                self.screen.insert(bottom - 1, line);
            }
        }
    }

    /// Moves the rows `top..bottom` down by `count`. Rows that leave at the bottom are lost.
    pub(crate) fn scroll_down(&mut self, top: usize, bottom: usize, count: usize, style: Style) {
        for _ in 0..count.min(bottom - top) {
            if let Some(mut line) = self.screen.remove(bottom - 1) {
                line.clear(style);
                self.screen.insert(top, line);
            }
        }
    }

    /// Moves the columns `left..right` of the rows `top..bottom` up or down by `count` and blanks what is left. Rows of
    /// which only a part moves don't go to the scrollback.
    pub(crate) fn scroll_part(
        &mut self,
        (top, bottom): (usize, usize),
        (left, right): (usize, usize),
        count: usize,
        up: bool,
        style: Style,
    ) {
        for step in 0..bottom - top {
            // Each row after the one that takes its cells.
            let row = if up { top + step } else { bottom - 1 - step };
            if count < bottom - top - step {
                let from = if up { row + count } else { row - count };
                let part = self.line(from).part(left, right);
                self.line(row).put_part(left, &part);
            } else {
                self.line(row).erase(left, right, style);
            }
        }
    }

    /// Clears the visible rows after moving those up to the last one in use to the scrollback.
    pub(crate) fn clear_to_history(&mut self, style: Style) {
        let mut used = self.rows;
        while used > 0 && self.line(used - 1).is_unused() {
            used -= 1;
        }
        self.scroll_up(0, self.rows, used, style);
        self.clear_rows(0, self.rows, style);
    }

    /// Changes the size and only cuts or adds cells at the right.
    pub(crate) fn resize_plain(&mut self, cols: usize, rows: usize) {
        self.set_rows(rows);
        self.cols = cols;
        for line in &mut self.screen {
            line.set_width(cols);
        }
        self.clamp_cursors();
    }

    /// Changes the size and wraps long lines anew.
    pub(crate) fn resize_reflow(&mut self, cols: usize, rows: usize) {
        self.set_rows(rows);
        if cols != self.cols {
            self.reflow(cols);
        }
        self.clamp_cursors();
    }

    fn reflow(&mut self, cols: usize) {
        let history = std::mem::take(&mut self.history);
        let screen = std::mem::take(&mut self.screen);
        let mut marks = [self.cursor, self.saved].map(|cursor| reflow::Mark {
            row: history.len() + cursor.row.min(self.rows - 1),
            col: cursor.col + usize::from(cursor.pending_wrap),
        });
        let old_cols = self.cols;
        let old = history.into_iter().map(|row| row.unpack(old_cols));
        self.cols = cols;
        reflow::reflow(old.chain(screen), cols, &mut marks, |line| {
            if self.screen.len() == self.rows {
                self.first_to_history();
            }
            self.screen.push_back(line);
        });
        // Rows that are still empty below the cursor make room before anything goes to the scrollback.
        while !self.history.is_empty()
            && self.history.len() + self.screen.len() > marks[0].row + 1
            && self.screen.back().is_some_and(Line::is_unused)
        {
            self.screen.pop_back();
            self.last_from_history();
        }
        while self.screen.len() < self.rows {
            self.screen.push_back(Line::blank(cols, Style::default()));
        }
        let history = self.history.len();
        for (cursor, mark) in [&mut self.cursor, &mut self.saved].into_iter().zip(marks) {
            cursor.row = mark.row.saturating_sub(history);
            cursor.pending_wrap = mark.col >= cols;
            cursor.col = mark.col.min(cols - 1);
        }
        self.trim_history();
    }

    /// Moves the first visible row to the scrollback, whether it has room or not.
    fn first_to_history(&mut self) {
        if let Some(line) = self.screen.pop_front() {
            self.history.push_back(Packed::new(&line));
        }
    }

    /// Makes the newest row of the scrollback the first visible one. False if there is none.
    fn last_from_history(&mut self) -> bool {
        let Some(row) = self.history.pop_back() else {
            return false;
        };
        self.screen.push_front(row.unpack(self.cols));
        true
    }

    /// Changes the number of rows. The cursor stays on its text: rows come back from the scrollback at the top, and
    /// only as many go there as it takes to keep the cursor on the screen.
    fn set_rows(&mut self, rows: usize) {
        while self.screen.len() < rows && self.last_from_history() {
            self.cursor.row += 1;
            self.saved.row += 1;
        }
        while self.screen.len() < rows {
            self.screen
                .push_back(Line::blank(self.cols, Style::default()));
        }
        let up = (self.cursor.row + 1).saturating_sub(rows);
        for _ in 0..up {
            self.first_to_history();
        }
        self.screen.truncate(rows);
        self.rows = rows;
        self.cursor.row -= up;
        self.saved.row = self.saved.row.saturating_sub(up);
        self.trim_history();
    }

    fn clamp_cursors(&mut self) {
        let (cols, rows) = (self.cols, self.rows);
        for cursor in [&mut self.cursor, &mut self.saved] {
            cursor.row = cursor.row.min(rows - 1);
            cursor.col = cursor.col.min(cols - 1);
            cursor.pending_wrap = cursor.pending_wrap && cursor.col == cols - 1;
        }
    }

    /// Fills the visible rows with `ch`.
    pub(crate) fn fill(&mut self, ch: char) {
        for row in 0..self.rows {
            self.line(row).fill(ch);
        }
    }
}
