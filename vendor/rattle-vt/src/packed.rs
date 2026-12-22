//! How the scrollback keeps a row.
//!
//! Nothing changes there any more, and most rows are short text in one style. So a row is its text as UTF-8 and the
//! columns where the style changes, without what is blank at the end.

use crate::cell::Style;
use crate::row::{CONTINUATION, Line};
use crate::width::char_width;

/// Before a cell whose columns [`char_width`] doesn't tell: it has one or two of them, and [`END`] comes after its
/// characters. The parser never gives these controls to the screen.
pub(crate) const ONE: char = '\u{80}';
pub(crate) const TWO: char = '\u{81}';
pub(crate) const END: char = '\u{82}';

#[derive(Clone, Debug)]
pub(crate) struct Packed {
    /// The characters, each with its marks. The columns after them have spaces. How many columns a character has is
    /// not kept, as [`char_width`] knows it, other than for the cells between [`ONE`] or [`TWO`] and [`END`].
    pub(crate) text: Box<str>,
    pub(crate) runs: Box<[Run]>,
    pub(crate) wrapped: bool,
    pub(crate) pushed_wide: bool,
    /// Whether the text has such cells.
    clusters: bool,
}

/// Cells in the same style. Those after the last run have the default one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Run {
    /// The column after the last one.
    pub(crate) end: u32,
    pub(crate) style: Style,
}

impl Packed {
    pub(crate) fn new(line: &Line) -> Packed {
        let mut runs = Vec::new();
        let styles = &line.styles[..line.used];
        let mut start = 0;
        while let Some(&style) = styles.get(start) {
            let len = styles[start..].iter().position(|other| *other != style);
            let end = len.map_or(styles.len(), |len| start + len);
            if end < styles.len() || style != Style::default() {
                runs.push(Run {
                    end: end as u32,
                    style,
                });
            }
            start = end;
        }
        let (text, clusters) = if line.clusters {
            let (text, found) = marked_text(line);
            // A copy, as cutting off what is left over would leave holes between the rows that nothing fits in.
            (Box::from(text.as_str()), found)
        } else {
            (line.text().into_boxed_str(), false)
        };
        Packed {
            clusters,
            text,
            runs: runs.into_boxed_slice(),
            wrapped: line.wrapped,
            pushed_wide: line.pushed_wide,
        }
    }

    /// The row as it was, `cols` wide.
    pub(crate) fn unpack(&self, cols: usize) -> Line {
        let mut line = Line::blank(cols, Style::default());
        let mut col = 0;
        let mut text = &self.text[..];
        while !text.is_empty() {
            let (ch, width, marks, rest) = first_cell(text);
            line.put(col, ch, Style::default(), width);
            for mark in marks.chars() {
                line.mark(col, mark);
            }
            col += width;
            text = rest;
        }
        let mut start = 0;
        for run in &self.runs {
            let end = run.end as usize;
            line.styles[start..end].fill(run.style);
            start = end;
        }
        line.used = col.max(start);
        line.wrapped = self.wrapped;
        line.pushed_wide = self.pushed_wide;
        line.clusters = self.clusters;
        line
    }

    /// Adds the characters to the end of `out`.
    #[inline]
    pub(crate) fn push_text(&self, out: &mut String) {
        if self.clusters {
            self.push_unmarked(out);
        } else {
            out.push_str(&self.text);
        }
    }

    /// The same without the controls that mark cells, which are two bytes each.
    #[cold]
    fn push_unmarked(&self, out: &mut String) {
        let bytes = self.text.as_bytes();
        let mut start = 0;
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at] == 0xc2 && at + 1 < bytes.len() && matches!(bytes[at + 1], 0x80..=0x82) {
                out.push_str(&self.text[start..at]);
                at += 2;
                start = at;
            } else {
                at += 1;
            }
        }
        out.push_str(&self.text[start..]);
    }
}

/// The text of a row that may have such cells, and whether it has.
fn marked_text(line: &Line) -> (String, bool) {
    let chars = &line.chars[..line.text_end()];
    let mut marks = &line.marks[..];
    let mut size = 0;
    for &ch in chars {
        size += ch.len_utf8();
    }
    for &(_, mark) in marks {
        // With the controls, as most such cells have marks.
        size += mark.len_utf8() + 2 * ONE.len_utf8();
    }
    let mut text = String::with_capacity(size);
    let mut found = false;
    for (col, &ch) in chars.iter().enumerate() {
        if ch == CONTINUATION {
            continue;
        }
        let width = 1 + usize::from(line.is_continuation(col + 1));
        let mut marked = width != char_width(ch);
        let mut count = 0;
        while let Some(&(at, mark)) = marks.get(count)
            && at == col
        {
            marked |= char_width(mark) > 0;
            count += 1;
        }
        if marked {
            text.push(if width == 2 { TWO } else { ONE });
            found = true;
        }
        text.push(ch);
        let (here, rest) = marks.split_at(count);
        marks = rest;
        for &(_, mark) in here {
            text.push(mark);
        }
        if marked {
            text.push(END);
        }
    }
    (text, found)
}

/// The first character of the text of a row with its columns and its marks, and the text after them.
#[inline]
pub(crate) fn first_cell(text: &str) -> (char, usize, &str, &str) {
    let mut chars = text.chars();
    let ch = chars.next().unwrap_or(' ');
    let rest = chars.as_str();
    if ch == ONE || ch == TWO {
        return marked_cell(1 + usize::from(ch == TWO), rest);
    }
    // Without a look at the next character if it has a byte below the first one of U+0300.
    let mut len = 0;
    if rest.as_bytes().first().is_some_and(|&byte| byte >= 0xcc) {
        len = rest
            .find(|ch| char_width(ch) > 0 || ch < '\u{a0}')
            .unwrap_or(rest.len());
    }
    let (marks, rest) = rest.split_at(len);
    (ch, char_width(ch), marks, rest)
}

/// The cell whose characters `text` starts with, up to [`END`].
fn marked_cell(width: usize, text: &str) -> (char, usize, &str, &str) {
    let mut chars = text.chars();
    let ch = chars.next().unwrap_or(' ');
    let (marks, rest) = chars.as_str().split_once(END).unwrap_or(("", ""));
    (ch, width, marks, rest)
}
