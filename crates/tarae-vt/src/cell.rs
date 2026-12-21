//! What one screen cell looks like, independent of the emulator core that stores it.

/// A colour as a program can set it with SGR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    /// The terminal's default foreground or background.
    #[default]
    Default,
    /// One of the 256 palette colours. 0–7 are what SGR 30–37 set, 8–15 what SGR 90–97 set.
    Indexed(u8),
    /// 24-bit colour.
    Rgb(u8, u8, u8),
}

/// The rendition flags of a cell. A set of the constants on this type.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Attrs(u16);

impl Attrs {
    pub const BOLD: Attrs = Attrs(1);
    pub const DIM: Attrs = Attrs(1 << 1);
    pub const ITALIC: Attrs = Attrs(1 << 2);
    pub const UNDERLINE: Attrs = Attrs(1 << 3);
    pub const INVERSE: Attrs = Attrs(1 << 4);
    pub const STRIKETHROUGH: Attrs = Attrs(1 << 5);
    pub const HIDDEN: Attrs = Attrs(1 << 6);
    pub const DOUBLE_UNDERLINE: Attrs = Attrs(1 << 7);
    pub const CURLY_UNDERLINE: Attrs = Attrs(1 << 8);
    pub const DOTTED_UNDERLINE: Attrs = Attrs(1 << 9);
    pub const DASHED_UNDERLINE: Attrs = Attrs(1 << 10);

    /// No flags.
    #[must_use]
    pub const fn empty() -> Attrs {
        Attrs(0)
    }

    /// Whether every flag of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Attrs) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether no flag is set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Sets the flags of `other`.
    pub const fn insert(&mut self, other: Attrs) {
        self.0 |= other.0;
    }
}

impl std::ops::BitOr for Attrs {
    type Output = Attrs;

    fn bitor(self, rhs: Attrs) -> Attrs {
        Attrs(self.0 | rhs.0)
    }
}

impl std::fmt::Debug for Attrs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const NAMES: [(Attrs, &str); 11] = [
            (Attrs::BOLD, "bold"),
            (Attrs::DIM, "dim"),
            (Attrs::ITALIC, "italic"),
            (Attrs::UNDERLINE, "underline"),
            (Attrs::INVERSE, "inverse"),
            (Attrs::STRIKETHROUGH, "strikethrough"),
            (Attrs::HIDDEN, "hidden"),
            (Attrs::DOUBLE_UNDERLINE, "double-underline"),
            (Attrs::CURLY_UNDERLINE, "curly-underline"),
            (Attrs::DOTTED_UNDERLINE, "dotted-underline"),
            (Attrs::DASHED_UNDERLINE, "dashed-underline"),
        ];
        let mut list = f.debug_set();
        for (flag, name) in NAMES {
            if self.contains(flag) {
                list.entry(&name);
            }
        }
        list.finish()
    }
}

/// Colours and rendition: what SGR sets, for a cell or for the text a program prints next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Pen {
    pub fg: Color,
    pub bg: Color,
    pub attrs: Attrs,
}

/// How many columns a cell's character takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CellWidth {
    /// An ordinary one-column character.
    #[default]
    Single,
    /// The first column of a two-column character (CJK, most emoji).
    Wide,
    /// The second column of a two-column character. It has no character of its own.
    Continuation,
}

/// One cell of the screen.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cell {
    /// The base character. A blank cell is a space.
    pub ch: char,
    /// Zero-width characters stacked on the base (combining marks, joiners, variation selectors).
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
