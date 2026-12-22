//! The colours behind the names: what the host has, what a program sets instead, and how both are written.

/// Red, green and blue.
type Rgb = (u8, u8, u8);

/// A colour that a program can ask for and change: OSC 4 and 10 to 12.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slot {
    /// One of the 256 palette colours.
    Indexed(u8),
    /// The colour of text without another one.
    Foreground,
    /// What is behind it.
    Background,
    /// The cursor's.
    Cursor,
}

impl Slot {
    fn index(self) -> usize {
        match self {
            Slot::Indexed(index) => usize::from(index),
            Slot::Foreground => 256,
            Slot::Background => 257,
            Slot::Cursor => 258,
        }
    }

    /// The one for OSC 10, 11 or 12.
    fn dynamic(number: usize) -> Option<Slot> {
        match number {
            10 => Some(Slot::Foreground),
            11 => Some(Slot::Background),
            12 => Some(Slot::Cursor),
            _ => None,
        }
    }
}

const SLOTS: usize = 259;

/// Colours for some or all of the slots. None at first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Colors {
    /// One for each slot, or nothing at all.
    values: Vec<Option<Rgb>>,
}

impl Colors {
    /// The first 16 palette colours, with the other 240 as xterm has them: a cube of 6 by 6 by 6 and 24 greys.
    #[must_use]
    pub fn from_ansi(first: &[(u8, u8, u8); 16]) -> Colors {
        let mut colors = Colors::default();
        for (index, &rgb) in first.iter().enumerate() {
            colors.set(Slot::Indexed(index as u8), rgb);
        }
        let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
        for index in 0..216 {
            let rgb = (level(index / 36), level(index / 6 % 6), level(index % 6));
            colors.set(Slot::Indexed(16 + index), rgb);
        }
        for index in 0..24 {
            let grey = 8 + 10 * index;
            colors.set(Slot::Indexed(232 + index), (grey, grey, grey));
        }
        colors
    }

    /// Gives `slot` a colour.
    pub fn set(&mut self, slot: Slot, rgb: (u8, u8, u8)) {
        if self.values.is_empty() {
            self.values.resize(SLOTS, None);
        }
        self.values[slot.index()] = Some(rgb);
    }

    /// The colour of `slot`, if it has one.
    #[must_use]
    pub fn get(&self, slot: Slot) -> Option<(u8, u8, u8)> {
        self.values.get(slot.index()).copied().flatten()
    }

    fn unset(&mut self, slot: Slot) {
        if let Some(value) = self.values.get_mut(slot.index()) {
            *value = None;
        }
    }
}

/// One thing that an OSC string asks for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Request {
    /// With the number of the OSC.
    Tell(usize, Slot),
    Set(Slot, Rgb),
}

/// The digits of a number, without a sign.
fn number(text: &[u8]) -> Option<usize> {
    let mut value = 0;
    for &byte in text {
        if !byte.is_ascii_digit() || value > 9999 {
            return None;
        }
        value = value * 10 + usize::from(byte - b'0');
    }
    if text.is_empty() { None } else { Some(value) }
}

/// What OSC 4 (`command` 4) or 10 to 12 with `text` after it asks for, in order.
pub(crate) fn requests(command: usize, text: &[u8]) -> Vec<Request> {
    let mut found = Vec::new();
    let mut slot = None;
    let mut next = command;
    for part in text.split(|&byte| byte == b';') {
        if command == 4 && next == 4 {
            slot = number(part).and_then(|index| u8::try_from(index).ok());
            next = 5;
            continue;
        }
        let (shown, slot) = if command == 4 {
            next = 4;
            (4, slot.map(Slot::Indexed))
        } else {
            next += 1;
            (next - 1, Slot::dynamic(next - 1))
        };
        if let Some(slot) = slot {
            if part == b"?" {
                found.push(Request::Tell(shown, slot));
            } else if let Some(rgb) = parse(part) {
                found.push(Request::Set(slot, rgb));
            }
        }
    }
    found
}

/// OSC 104, for the colours in `text` or all of them.
pub(crate) fn reset_palette(colors: &mut Colors, text: &[u8]) {
    if text.is_empty() {
        for index in 0..=255 {
            colors.unset(Slot::Indexed(index));
        }
    } else {
        for part in text.split(|&byte| byte == b';') {
            if let Some(Ok(index)) = number(part).map(u8::try_from) {
                colors.unset(Slot::Indexed(index));
            }
        }
    }
}

/// OSC 110 to 112, which take back what 10 to 12 (`number`) set.
pub(crate) fn reset_dynamic(colors: &mut Colors, number: usize) {
    if let Some(slot) = Slot::dynamic(number) {
        colors.unset(slot);
    }
}

fn hex(byte: u8) -> Option<u32> {
    char::from(byte).to_digit(16)
}

/// 1 to 4 digits, and how many they were.
fn digits(text: &[u8]) -> Option<(u32, usize)> {
    if text.is_empty() || text.len() > 4 {
        return None;
    }
    let mut value = 0;
    for &byte in text {
        value = value * 16 + hex(byte)?;
    }
    Some((value, text.len()))
}

/// A colour in one of the two forms with digits that `XParseColor` has. Names are the host's window system's, so there are
/// none here.
fn parse(text: &[u8]) -> Option<Rgb> {
    let mut parts = [0; 3];
    if let [b'#', rest @ ..] = text {
        // The highest digits of each part.
        let len = rest.len() / 3;
        if !matches!(rest.len(), 3 | 6 | 9 | 12) {
            return None;
        }
        for (at, part) in parts.iter_mut().enumerate() {
            let (value, _) = digits(&rest[at * len..(at + 1) * len])?;
            *part = (value << (16 - 4 * len) >> 8) as u8;
        }
    } else {
        let (name, rest) = text.split_at_checked(4)?;
        if !name.eq_ignore_ascii_case(b"rgb:") {
            return None;
        }
        let mut count = 0;
        for part in rest.split(|&byte| byte == b'/') {
            // Scaled: the highest value of so many digits is all of the colour.
            let (value, len) = digits(part)?;
            let most = (1 << (4 * len)) - 1;
            *parts.get_mut(count)? = ((value * 255 + most / 2) / most) as u8;
            count += 1;
        }
        if count < 3 {
            return None;
        }
    }
    Some((parts[0], parts[1], parts[2]))
}

/// A colour in the form that xterm answers in.
pub(crate) fn format(rgb: Rgb) -> String {
    let (red, green, blue) = rgb;
    format!("rgb:{red:02x}{red:02x}/{green:02x}{green:02x}/{blue:02x}{blue:02x}")
}
