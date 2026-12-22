//! The mode flags a program can set.

/// Modes of the terminal. The kitty keyboard flags are per screen, so [`crate::Grid::kitty_keyboard`] has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    /// `CSI ? 2004 h`.
    pub bracketed_paste: bool,
    /// `CSI ? 2027 h`: characters that belong together share a cell, as Unicode's rules for grapheme clusters say.
    pub grapheme_clusters: bool,
    /// `CSI ? 2026 h`: the program is drawing, so the host should go on showing what it shows now. It should not wait
    /// for the end for longer than a moment, as a program can fail to send it.
    pub synchronized_output: bool,
    /// The alternate screen is shown (`CSI ? 47 h`, `1047`, `1049`).
    pub alt_screen: bool,
    /// `CSI ? 1004 h`.
    pub focus_reporting: bool,
    /// DECTCEM, `CSI ? 25 h`.
    pub cursor_visible: bool,
    /// `CSI ? 1000 h`. At most one of this, `mouse_drag` and `mouse_motion` is set.
    pub mouse_click: bool,
    /// `CSI ? 1002 h`.
    pub mouse_drag: bool,
    /// `CSI ? 1003 h`.
    pub mouse_motion: bool,
    /// `CSI ? 1006 h`. Excludes `mouse_utf8`.
    pub mouse_sgr: bool,
    /// `CSI ? 1005 h`.
    pub mouse_utf8: bool,
    /// `CSI ? 1007 h`. On from the start.
    pub alternate_scroll: bool,
    /// DECCKM, `CSI ? 1 h`.
    pub application_cursor: bool,
    /// DECKPAM, `ESC =`.
    pub application_keypad: bool,
    /// DECOM, `CSI ? 6 h`: rows and columns count from the margins.
    pub origin: bool,
    /// DECLRMM, `CSI ? 69 h`: there can be left and right margins, and `CSI s` sets them.
    pub left_right_margins: bool,
    /// IRM, `CSI 4 h`.
    pub insert: bool,
    /// DECAWM, `CSI ? 7 h`.
    pub autowrap: bool,
    /// LNM, `CSI 20 h`: a line feed also returns the carriage.
    pub linefeed_newline: bool,
}

impl Default for Modes {
    fn default() -> Modes {
        Modes {
            bracketed_paste: false,
            grapheme_clusters: false,
            synchronized_output: false,
            alt_screen: false,
            focus_reporting: false,
            cursor_visible: true,
            mouse_click: false,
            mouse_drag: false,
            mouse_motion: false,
            mouse_sgr: false,
            mouse_utf8: false,
            alternate_scroll: true,
            application_cursor: false,
            application_keypad: false,
            origin: false,
            left_right_margins: false,
            insert: false,
            autowrap: true,
            linefeed_newline: false,
        }
    }
}

/// The shape of the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CursorShape {
    /// The whole cell.
    Block,
    /// A line below the character.
    Underline,
    /// A line before the character.
    Bar,
}

/// How the program wants the cursor to look: DECSCUSR, `CSI Ps SP q`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CursorStyle {
    /// The shape.
    pub shape: CursorShape,
    /// Whether it blinks.
    pub blinking: bool,
}
