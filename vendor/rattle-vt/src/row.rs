//! The rows of a grid.

use crate::cell::{Attrs, Style};
use crate::packed::Packed;
use crate::read::{Cells, Runs, Styles};
use crate::width::char_width;

/// In place of a character: the second half of the wide one before it.
pub(crate) const CONTINUATION: char = '\0';

/// The most marks that a cell keeps. The Unicode Standard Annex #15 has this number in its Stream-Safe Text Format, as
/// more than any language needs.
const MAX_MARKS: usize = 30;

/// One row of a grid, on the screen or in the scrollback.
///
/// The two halves of a wide character are always next to each other: whatever overwrites, erases or shifts one half
/// away turns the other into a blank.
#[derive(Clone, Copy, Debug)]
pub struct Row<'a>(Place<'a>);

#[derive(Clone, Copy, Debug)]
pub(crate) enum Place<'a> {
    Screen(&'a Line),
    /// With the number of columns.
    Scrollback(&'a Packed, usize),
}

impl<'a> Row<'a> {
    pub(crate) fn on_screen(line: &'a Line) -> Row<'a> {
        Row(Place::Screen(line))
    }

    pub(crate) fn in_scrollback(packed: &'a Packed, cols: usize) -> Row<'a> {
        Row(Place::Scrollback(packed, cols))
    }

    /// The cells, one per column. Reading them allocates nothing.
    #[must_use]
    pub fn cells(self) -> Cells<'a> {
        Cells::new(self.0)
    }

    /// The columns with the same pen: each range with its pen, in order, up to the last column.
    #[must_use]
    pub fn runs(self) -> Runs<'a> {
        let (styles, cols) = match self.0 {
            Place::Screen(line) => (Styles::Listed(&line.styles[..line.used]), line.cols()),
            Place::Scrollback(packed, cols) => (Styles::Runs(&packed.runs), cols),
        };
        Runs {
            styles,
            at: 0,
            cols,
        }
    }

    /// Whether the text goes on in the next row because it reached the last column.
    #[must_use]
    pub fn is_wrapped(self) -> bool {
        match self.0 {
            Place::Screen(line) => line.wrapped,
            Place::Scrollback(packed, _) => packed.wrapped,
        }
    }

    /// Whether the last cell is only empty because the wide character that came next did not fit in it.
    #[must_use]
    pub fn is_wide_pushed(self) -> bool {
        match self.0 {
            Place::Screen(line) => line.pushed_wide,
            Place::Scrollback(packed, _) => packed.pushed_wide,
        }
    }

    /// The characters, without trailing spaces.
    #[must_use]
    pub fn text(self) -> String {
        let mut text = String::new();
        self.push_text(&mut text);
        text
    }

    /// Adds what [`Row::text`] gives to the end of `out`.
    pub fn push_text(self, out: &mut String) {
        match self.0 {
            Place::Screen(line) => out.push_str(&line.text()),
            Place::Scrollback(packed, _) => packed.push_text(out),
        }
    }
}

/// Whether all of them are printable ASCII, so not [`CONTINUATION`] either.
fn is_ascii(chars: &[char]) -> bool {
    for &ch in chars {
        if !matches!(ch, ' '..='~') {
            return false;
        }
    }
    true
}

/// Cells taken out of a row. Where only half of a wide character was among them, there is a space.
pub(crate) struct Part {
    chars: Vec<char>,
    styles: Vec<Style>,
    /// With the columns counted from the first cell here.
    marks: Vec<(usize, char)>,
    clusters: bool,
}

/// A row that can change. What the cells hold is in one list for each kind, which is quicker to fill and to search than
/// one list of cells.
#[derive(Clone, Debug)]
pub(crate) struct Line {
    /// The base characters, or [`CONTINUATION`].
    pub(crate) chars: Vec<char>,
    pub(crate) styles: Vec<Style>,
    /// The zero-width characters and the columns of the cells they are stacked on, in the order of the text.
    pub(crate) marks: Vec<(usize, char)>,
    /// Every cell from this one on is as in a new row. Most rows are short, so this saves looking at the rest.
    pub(crate) used: usize,
    pub(crate) wrapped: bool,
    pub(crate) pushed_wide: bool,
    /// A cell of mode 2027 may be here whose columns [`char_width`] of its characters doesn't tell.
    pub(crate) clusters: bool,
}

impl Line {
    pub(crate) fn blank(cols: usize, style: Style) -> Line {
        Line {
            chars: vec![' '; cols],
            styles: vec![style; cols],
            marks: Vec::new(),
            used: if style == Style::default() { 0 } else { cols },
            wrapped: false,
            pushed_wide: false,
            clusters: false,
        }
    }

    pub(crate) fn cols(&self) -> usize {
        self.chars.len()
    }

    /// Whether the second half of a wide character is at `col`.
    pub(crate) fn is_continuation(&self, col: usize) -> bool {
        self.chars.get(col) == Some(&CONTINUATION)
    }

    /// The characters, each with its marks, up to the last one that isn't a space without marks.
    pub(crate) fn text(&self) -> String {
        let chars = &self.chars[..self.text_end()];
        let marks = &self.marks;
        if marks.is_empty() && is_ascii(chars) {
            let mut bytes = vec![0; chars.len()];
            let mut at = 0;
            while at < bytes.len() {
                bytes[at] = chars[at] as u8;
                at += 1;
            }
            return String::from_utf8(bytes).unwrap_or_default();
        }
        let mut size = 0;
        for &ch in chars {
            size += ch.len_utf8();
        }
        for &(_, mark) in marks {
            size += mark.len_utf8();
        }
        let mut text = String::with_capacity(size);
        let mut marks = &marks[..];
        for (col, &ch) in chars.iter().enumerate() {
            if ch != CONTINUATION {
                text.push(ch);
                while let [(at, mark), rest @ ..] = marks
                    && *at == col
                {
                    text.push(*mark);
                    marks = rest;
                }
            }
        }
        text
    }

    /// The column after the last mark.
    fn marked(&self) -> usize {
        self.marks.last().map_or(0, |&(col, _)| col + 1)
    }

    /// The column after the last character that isn't a space without marks.
    pub(crate) fn text_end(&self) -> usize {
        let last = self.chars[..self.used].iter().rposition(|&ch| ch != ' ');
        last.map_or(0, |last| last + 1).max(self.marked())
    }

    /// The column after the last cell with something to keep: other than a space whose rendition doesn't show.
    pub(crate) fn content_end(&self) -> usize {
        let last = (0..self.used).rfind(|&col| self.chars[col] != ' ' || self.styles[col].shows());
        last.map_or(0, |last| last + 1).max(self.marked())
    }

    /// Whether nothing is in the row, not even spaces that ran on into the next one.
    pub(crate) fn is_unused(&self) -> bool {
        !self.wrapped && self.content_end() == 0
    }

    fn drop_marks(&mut self, start: usize, end: usize) {
        if !self.marks.is_empty() {
            self.marks.retain(|&(col, _)| col < start || col >= end);
        }
    }

    /// If the edge before `col` runs through a wide character, blanks both halves.
    fn cut(&mut self, col: usize) {
        if self.is_continuation(col) {
            self.drop_marks(col - 1, col);
            self.chars[col - 1..=col].fill(' ');
        }
    }

    /// The last cell changes, so the row no longer runs on into the next one.
    fn end_changed(&mut self) {
        self.wrapped = false;
        self.pushed_wide = false;
    }

    /// Makes `start..end` ready to be overwritten.
    fn open(&mut self, start: usize, end: usize) {
        self.cut(start);
        self.cut(end);
        self.drop_marks(start, end);
        if end >= self.cols() {
            self.end_changed();
        }
        self.used = self.used.max(end);
    }

    /// Blanks `start..end`.
    pub(crate) fn erase(&mut self, start: usize, end: usize, style: Style) {
        let mut end = end.min(self.cols());
        if start >= end {
            return;
        }
        let used = self.used;
        self.open(start, end);
        if style == Style::default() && end >= used {
            end = used.max(start);
            self.used = used.min(start);
        }
        self.chars[start..end].fill(' ');
        self.styles[start..end].fill(style);
    }

    /// DECSEL and its like: what isn't protected in `start..end` becomes a space in the same style. A wide character goes
    /// as a whole.
    pub(crate) fn erase_unprotected(&mut self, start: usize, end: usize) {
        for col in start..end.min(self.used) {
            let first = col - usize::from(self.is_continuation(col));
            if self.styles[first].is_protected() {
                continue;
            }
            self.cut(col);
            self.cut(col + 1);
            self.drop_marks(col, col + 1);
            self.chars[col] = ' ';
            if col + 1 == self.cols() {
                self.end_changed();
            }
        }
    }

    /// Blanks the row.
    pub(crate) fn clear(&mut self, style: Style) {
        self.erase(0, self.cols(), style);
        self.clusters = false;
    }

    /// Puts a character of one column into every cell.
    pub(crate) fn fill(&mut self, ch: char) {
        let cols = self.cols();
        self.open(0, cols);
        self.chars.fill(ch);
        self.styles.fill(Style::default());
    }

    /// Puts a character of `width` columns at `col`. It has to fit.
    pub(crate) fn put(&mut self, col: usize, ch: char, style: Style, width: usize) {
        self.open(col, col + width);
        self.chars[col] = ch;
        self.styles[col] = style;
        if width == 2 {
            self.chars[col + 1] = CONTINUATION;
            self.styles[col + 1] = style;
        }
    }

    /// Puts one-column characters at `col`. They have to fit.
    pub(crate) fn put_ascii(&mut self, col: usize, text: &[u8], style: Style) {
        let end = col + text.len();
        self.open(col, end);
        for (at, ch) in self.chars[col..end].iter_mut().enumerate() {
            *ch = text[at] as char;
        }
        self.styles[col..end].fill(style);
    }

    /// Puts characters at `col` for as long as they end before `limit` and take a column. Returns how many it put, and
    /// the column after them.
    pub(crate) fn put_text(
        &mut self,
        col: usize,
        limit: usize,
        text: &[char],
        style: Style,
    ) -> (usize, usize) {
        let mut end = col;
        let mut count = 0;
        for &ch in text {
            let width = char_width(ch);
            if width == 0 || end + width > limit {
                break;
            }
            if count == 0 {
                self.cut(col);
            }
            self.chars[end] = ch;
            if width == 2 {
                self.chars[end + 1] = CONTINUATION;
            }
            end += width;
            count += 1;
        }
        if count > 0 {
            // The first half of a wide character here has been replaced.
            if self.is_continuation(end) {
                self.chars[end] = ' ';
            }
            self.styles[col..end].fill(style);
            self.open(col, end);
        }
        (count, end)
    }

    /// Makes `col..end` ready to be shifted.
    fn open_shift(&mut self, col: usize, end: usize) {
        self.cut(col);
        self.cut(end);
        if end == self.cols() {
            self.end_changed();
        }
        self.used = self.used.max(end);
    }

    /// Shifts the cells in `col..end` to the right by `count` and blanks the gap. What passes the end is lost.
    pub(crate) fn insert(&mut self, col: usize, end: usize, count: usize, style: Style) {
        let count = count.min(end - col);
        if count == 0 {
            return;
        }
        self.open_shift(col, end);
        self.cut(end - count);
        self.drop_marks(end - count, end);
        self.chars[col..end].rotate_right(count);
        self.chars[col..col + count].fill(' ');
        self.styles[col..end].rotate_right(count);
        self.styles[col..col + count].fill(style);
        for (at, _) in &mut self.marks {
            if *at >= col && *at < end {
                *at += count;
            }
        }
    }

    /// Removes `count` cells at `col`; the rest up to `end` moves left and blanks fill the gap.
    pub(crate) fn delete(&mut self, col: usize, end: usize, count: usize, style: Style) {
        let count = count.min(end - col);
        if count == 0 {
            return;
        }
        self.open_shift(col, end);
        self.cut(col + count);
        self.drop_marks(col, col + count);
        self.chars[col..end].rotate_left(count);
        self.chars[end - count..end].fill(' ');
        self.styles[col..end].rotate_left(count);
        self.styles[end - count..end].fill(style);
        for (at, _) in &mut self.marks {
            if *at >= col && *at < end {
                *at -= count;
            }
        }
    }

    /// The cells `start..end`, of which there is at least one.
    pub(crate) fn part(&self, start: usize, end: usize) -> Part {
        let mut chars = self.chars[start..end].to_vec();
        if chars[0] == CONTINUATION {
            chars[0] = ' ';
        }
        let mut whole = end;
        if self.is_continuation(end) {
            whole = end - 1;
            chars[whole - start] = ' ';
        }
        let mut marks = Vec::new();
        for &(col, mark) in &self.marks {
            if col >= start && col < whole {
                marks.push((col - start, mark));
            }
        }
        Part {
            chars,
            styles: self.styles[start..end].to_vec(),
            marks,
            clusters: self.clusters,
        }
    }

    /// Puts cells at `col`. They have to fit.
    pub(crate) fn put_part(&mut self, col: usize, part: &Part) {
        let end = col + part.chars.len();
        self.open(col, end);
        self.chars[col..end].copy_from_slice(&part.chars);
        self.styles[col..end].copy_from_slice(&part.styles);
        self.clusters |= part.clusters;
        if !part.marks.is_empty() {
            let after = self.marks.partition_point(|&(at, _)| at < col);
            let rest = self.marks.split_off(after);
            for &(at, mark) in &part.marks {
                self.marks.push((col + at, mark));
            }
            self.marks.extend(rest);
        }
    }

    /// Puts a character of one column into each of `start..end`.
    pub(crate) fn fill_part(&mut self, start: usize, end: usize, ch: char, style: Style) {
        self.open(start, end);
        self.chars[start..end].fill(ch);
        self.styles[start..end].fill(style);
    }

    /// Calls `change` for the attributes of the cells `start..end`, and of the other half of a wide character that is
    /// only half in there.
    pub(crate) fn change_attrs(&mut self, start: usize, end: usize, change: impl Fn(&mut Attrs)) {
        let start = start - usize::from(self.is_continuation(start));
        let end = end + usize::from(self.is_continuation(end));
        for style in &mut self.styles[start..end] {
            change(&mut style.attrs);
        }
        self.used = self.used.max(end);
    }

    /// Stacks a zero-width character on the cell at `col`, or on the wide character that `col` is the end of.
    pub(crate) fn mark(&mut self, col: usize, mark: char) {
        let col = col - usize::from(self.is_continuation(col));
        // Text comes from left to right, so it's nearly always the last cell with marks.
        let end = match self.marks.last() {
            Some(&(last, _)) if last > col => self.marks.partition_point(|&(at, _)| at <= col),
            _ => self.marks.len(),
        };
        let mut first = end;
        while first > 0 && self.marks[first - 1].0 == col {
            first -= 1;
        }
        if end - first < MAX_MARKS {
            self.marks.insert(end, (col, mark));
        }
        self.used = self.used.max(col + 1);
    }

    pub(crate) fn marks_at(&self, col: usize) -> Vec<char> {
        let mut found = Vec::new();
        for &(at, mark) in &self.marks {
            if at == col {
                found.push(mark);
            }
        }
        found
    }

    /// Makes the cell at `col` two columns wide. The next column has to be there.
    pub(crate) fn widen(&mut self, col: usize) {
        self.open(col + 1, col + 2);
        self.chars[col + 1] = CONTINUATION;
        self.styles[col + 1] = self.styles[col];
        self.clusters = true;
    }

    /// Cuts the row or fills it up with blanks.
    pub(crate) fn set_width(&mut self, cols: usize) {
        if cols != self.cols() {
            self.cut(cols);
            self.drop_marks(cols, usize::MAX);
            self.end_changed();
            self.chars.resize(cols, ' ');
            self.styles.resize(cols, Style::default());
            self.used = self.used.min(cols);
        }
    }
}
