//! Wrapping lines anew when the width changes.
//!
//! No standard says what this has to do. What holds here:
//!
//! - The text of every line, joined over its wrapped rows, stays the same, and so do its cells.
//! - Unused cells after the end of a line's text are not text. They neither wrap nor push anything away.
//! - A marked position (the cursor) stays before the same character.

use crate::cell::Style;
use crate::row::Line;

/// A position to follow: `col` may be one past the last column, for a cursor about to wrap.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mark {
    pub(crate) row: usize,
    pub(crate) col: usize,
}

/// How many of a row's cells are text.
fn text_len(row: &Line) -> usize {
    if row.wrapped {
        row.cols() - usize::from(row.pushed_wide)
    } else {
        row.content_end()
    }
}

/// Wraps the rows to `cols` and gives the new ones to `out`, in order. `marks` count rows from the first one.
pub(crate) fn reflow(
    rows: impl Iterator<Item = Line>,
    cols: usize,
    marks: &mut [Mark; 2],
    mut out: impl FnMut(Line),
) {
    let mut first = 0;
    let mut moved = *marks;
    let mut line = Line::blank(0, Style::default());
    // For each mark on the current line, its distance from the line's start.
    let mut offsets: [Option<usize>; 2] = [None; 2];
    let mut rows = rows.enumerate().peekable();
    while let Some((index, row)) = rows.next() {
        let len = text_len(&row);
        for (mark, offset) in marks.iter().zip(&mut offsets) {
            if mark.row == index {
                let col = if row.wrapped {
                    mark.col.min(len)
                } else {
                    mark.col
                };
                *offset = Some(line.cols() + col);
            }
        }
        let start = line.cols();
        line.clusters |= row.clusters;
        line.chars.extend_from_slice(&row.chars[..len]);
        line.styles.extend_from_slice(&row.styles[..len]);
        // Not a mark on the last cell if a wide character didn't fit in it: that cell is no text.
        let kept = row.marks.iter().filter(|&&(col, _)| col < len);
        line.marks
            .extend(kept.map(|&(col, mark)| (start + col, mark)));
        if row.wrapped && rows.peek().is_some() {
            continue;
        }
        let starts = wrap(&line, cols, &mut out);
        for (offset, mark) in offsets.iter_mut().zip(&mut moved) {
            if let Some(offset) = offset.take() {
                // The last row that starts at or before it.
                let row = starts
                    .iter()
                    .rposition(|&start| start <= offset)
                    .unwrap_or(0);
                let col = offset - starts[row];
                // One past the last column only right after text that ends there.
                let full = line.cols() - starts[row] >= cols;
                *mark = Mark {
                    row: first + row,
                    col: col.min(if full { cols } else { cols - 1 }),
                };
            }
        }
        first += starts.len();
        line.chars.clear();
        line.styles.clear();
        line.marks.clear();
        line.clusters = false;
    }
    *marks = moved;
}

/// Gives the rows for one line to `out`, and returns where in the line each of them starts.
fn wrap(line: &Line, cols: usize, out: &mut impl FnMut(Line)) -> Vec<usize> {
    let len = line.cols();
    let mut starts = Vec::new();
    let mut start = 0;
    let mut marks = line.marks.iter().peekable();
    loop {
        starts.push(start);
        let mut end = (start + cols).min(len);
        let pushed_wide = end < len && line.is_continuation(end);
        if pushed_wide {
            end -= 1;
        }
        let mut row = Line::blank(cols, Style::default());
        row.chars[..end - start].copy_from_slice(&line.chars[start..end]);
        row.styles[..end - start].copy_from_slice(&line.styles[start..end]);
        while let Some(&(col, mark)) = marks.next_if(|&&(col, _)| col < end) {
            row.marks.push((col - start, mark));
        }
        row.used = end - start;
        row.wrapped = end < len;
        row.clusters = line.clusters;
        row.pushed_wide = pushed_wide;
        out(row);
        if end == len {
            return starts;
        }
        start = end;
    }
}
