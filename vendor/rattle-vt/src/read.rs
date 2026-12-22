//! Reading a row without making a copy of it.

use crate::cell::{Cell, CellWidth, Kept, Marks, NO_MARKS, Pen, Style};
use crate::packed::{Run, first_cell};
use crate::row::{CONTINUATION, Place};
use std::ops::Range;

/// The styles of a row. The columns after them have the default one.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Styles<'a> {
    /// One for each column, the first for the current one.
    Listed(&'a [Style]),
    Runs(&'a [Run]),
}

/// The columns of a row with the same pen; see [`crate::Row::runs`].
#[derive(Clone, Debug)]
pub struct Runs<'a> {
    pub(crate) styles: Styles<'a>,
    /// The column that the next run starts at.
    pub(crate) at: usize,
    pub(crate) cols: usize,
}

impl Iterator for Runs<'_> {
    type Item = (Range<usize>, Pen);

    fn next(&mut self) -> Option<(Range<usize>, Pen)> {
        let start = self.at;
        if start == self.cols {
            return None;
        }
        let (end, style) = match &mut self.styles {
            Styles::Listed(styles) => match styles.first() {
                Some(&style) => {
                    let len = styles.iter().position(|other| *other != style);
                    let len = len.unwrap_or(styles.len());
                    *styles = &styles[len..];
                    (start + len, style)
                }
                None => (self.cols, Style::default()),
            },
            Styles::Runs(runs) => match runs.split_first() {
                Some((run, rest)) => {
                    *runs = rest;
                    (run.end as usize, run.style)
                }
                None => (self.cols, Style::default()),
            },
        };
        let none_left = match self.styles {
            Styles::Listed(styles) => styles.is_empty(),
            Styles::Runs(runs) => runs.is_empty(),
        };
        self.at = if none_left && style == Style::default() {
            self.cols
        } else {
            end
        };
        Some((start..self.at, style.pen()))
    }
}

/// What is left of a row.
#[derive(Clone, Copy, Debug)]
enum Left<'a> {
    /// On the screen: for each column its character and, as far as the row is in use, its style. The marks are those
    /// that are left.
    Listed(&'a [char], &'a [Style], &'a [(usize, char)]),
    /// In the scrollback: the text and the runs that are left, and whether the second half of a wide character comes
    /// before that text.
    Packed(&'a str, &'a [Run], bool),
}

/// The cells of a row; see [`crate::Row::cells`].
#[derive(Clone, Debug)]
pub struct Cells<'a> {
    left: Left<'a>,
    /// The next column.
    col: usize,
    cols: usize,
    /// If the row has runs, the style of the current one and where it ends.
    style: Style,
    end: usize,
}

impl<'a> Cells<'a> {
    pub(crate) fn new(place: Place<'a>) -> Cells<'a> {
        let (left, cols) = match place {
            Place::Screen(line) => {
                let styles = &line.styles[..line.used];
                (Left::Listed(&line.chars, styles, &line.marks), line.cols())
            }
            Place::Scrollback(packed, cols) => {
                (Left::Packed(&packed.text, &packed.runs, false), cols)
            }
        };
        Cells {
            left,
            col: 0,
            cols,
            style: Style::default(),
            end: 0,
        }
    }
}

// What is rare has functions of its own, so that the rest is small enough to be inlined where it is called. They take
// and give values, not references into the iterator, so that it can stay in registers.
impl<'a> Iterator for Cells<'a> {
    type Item = Cell<'a>;

    // A call for each cell, with the cell given back in memory, takes four times as long as the rest. `rustc` leaves it
    // at that if there are several places that call this.
    #[inline(always)]
    fn next(&mut self) -> Option<Cell<'a>> {
        let col = self.col;
        if col == self.cols {
            return None;
        }
        self.col += 1;
        let cell = match self.left {
            Left::Listed(chars, styles, marks) => {
                let ch = chars.get(col).copied().unwrap_or(' ');
                let (ch, width) = if ch == CONTINUATION {
                    (' ', CellWidth::Continuation)
                } else if chars.get(col + 1) == Some(&CONTINUATION) {
                    (ch, CellWidth::Wide)
                } else {
                    (ch, CellWidth::Single)
                };
                let mut here = NO_MARKS;
                if marks.first().is_some_and(|&(at, _)| at == col) {
                    let rest;
                    (here, rest) = split_marks(marks, col);
                    self.left = Left::Listed(chars, styles, rest);
                }
                Cell {
                    ch,
                    width,
                    style: styles.get(col).copied().unwrap_or_default(),
                    marks: here,
                }
            }
            Left::Packed(text, mut runs, second) => {
                if col == self.end {
                    (self.end, self.style) = (self.cols, Style::default());
                    if let [run, rest @ ..] = runs {
                        (self.end, self.style) = (run.end as usize, run.style);
                        runs = rest;
                    }
                }
                let (ch, width, marks, rest) = match *text.as_bytes() {
                    _ if second => (' ', CellWidth::Continuation, NO_MARKS, text),
                    [] => (' ', CellWidth::Single, NO_MARKS, text),
                    // Below the first byte of U+0300. No mark comes before that one.
                    [ch @ ..0x80, next, ..] if next < 0xcc => {
                        let rest = text.get(1..).unwrap_or("");
                        (char::from(ch), CellWidth::Single, NO_MARKS, rest)
                    }
                    _ => split_cell(text),
                };
                self.left = Left::Packed(rest, runs, width == CellWidth::Wide);
                Cell {
                    ch,
                    width,
                    style: self.style,
                    marks,
                }
            }
        };
        Some(cell)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.cols - self.col;
        (left, Some(left))
    }
}

impl ExactSizeIterator for Cells<'_> {}

/// The marks of the cell at `col`, and those after them.
fn split_marks(marks: &[(usize, char)], col: usize) -> (Marks<'_>, &[(usize, char)]) {
    let count = marks.partition_point(|&(at, _)| at == col);
    let (here, rest) = marks.split_at(count);
    (Marks(Kept::Listed(here)), rest)
}

/// The first character with its width and its marks, and the text after them.
fn split_cell(text: &str) -> (char, CellWidth, Marks<'_>, &str) {
    let (ch, width, marks, rest) = first_cell(text);
    let width = if width == 2 {
        CellWidth::Wide
    } else {
        CellWidth::Single
    };
    (ch, width, Marks(Kept::Text(marks)), rest)
}
