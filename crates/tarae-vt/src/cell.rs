//! What one screen cell looks like to a caller.

pub use rattle_vt::{Attrs, CellWidth, Color};

/// Colours and rendition: what SGR sets, for a cell or for the text a program prints next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Pen {
    pub fg: Color,
    pub bg: Color,
    pub attrs: Attrs,
}

/// One cell of the screen.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    /// The base character. A blank cell is a space.
    pub ch: char,
    /// What is stacked on the base: combining marks, joiners, variation selectors.
    pub combining: String,
    pub pen: Pen,
    pub width: CellWidth,
}

impl Default for Cell {
    fn default() -> Cell {
        Cell {
            ch: ' ',
            combining: String::new(),
            pen: Pen::default(),
            width: CellWidth::Single,
        }
    }
}

impl Cell {
    /// A cell nothing was ever drawn in, or one indistinguishable from it.
    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.ch == ' '
            && self.combining.is_empty()
            && self.pen == Pen::default()
            && self.width == CellWidth::Single
    }
}
