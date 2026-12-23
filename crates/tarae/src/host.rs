//! What the sessions of a daemon have in common: whom to wake, and the colours of the terminal that people see them in.
//!
//! Programs ask for the colours at any time, mostly before anybody is attached. So the caller that draws the sessions says
//! them once for all, and they are kept in a file for the next daemon.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tarae_vt::DefaultColors;

use crate::bell::Bell;
use crate::json::Value;

type Rgb = (u8, u8, u8);

pub struct Host {
    pub bell: Arc<Bell>,
    file: PathBuf,
    /// `None` until somebody has said them.
    colors: Mutex<Option<DefaultColors>>,
}

impl Host {
    pub fn new(home: &Path) -> Host {
        let file = home.join("colors");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        Host {
            bell: Arc::default(),
            file,
            colors: Mutex::new(read(&text)),
        }
    }

    /// Whoever passes them on to a program holds this until that is done, so that an older word can't come last.
    pub fn colors(&self) -> MutexGuard<'_, Option<DefaultColors>> {
        self.colors.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_colors(&self, colors: DefaultColors) {
        let mut now = self.colors();
        if *now == Some(colors) {
            return;
        }
        *now = Some(colors);
        let new = self.file.with_file_name("colors.new");
        let _ =
            std::fs::write(&new, write(&colors)).and_then(|()| std::fs::rename(new, &self.file));
    }
}

/// `#rrggbb`.
fn rgb(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let all = u32::from_str_radix(digits, 16).ok()?;
    let [_, r, g, b] = all.to_be_bytes();
    Some((r, g, b))
}

/// What a caller says: `foreground`, `background` and `cursor` as `#rrggbb`, and `dark`, whether it is light on dark.
pub fn colors_of(p: &Value) -> Option<DefaultColors> {
    let one = |key| rgb(p.get(key)?.as_str()?);
    Some(DefaultColors {
        foreground: one("foreground")?,
        background: one("background")?,
        cursor: one("cursor")?,
        dark: Some(p.get("dark")?.as_bool()?),
    })
}

fn write(colors: &DefaultColors) -> String {
    let hex = |(r, g, b): Rgb| format!("#{r:02x}{g:02x}{b:02x}");
    let look = if colors.dark == Some(false) {
        "light"
    } else {
        "dark"
    };
    format!(
        "{} {} {} {look}\n",
        hex(colors.foreground),
        hex(colors.background),
        hex(colors.cursor)
    )
}

fn read(text: &str) -> Option<DefaultColors> {
    let mut words = text.split_whitespace();
    Some(DefaultColors {
        foreground: rgb(words.next()?)?,
        background: rgb(words.next()?)?,
        cursor: rgb(words.next()?)?,
        dark: match words.next()? {
            "dark" => Some(true),
            "light" => Some(false),
            _ => return None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_come_back_from_their_file_and_half_a_file_is_none() {
        for dark in [true, false] {
            let colors = DefaultColors {
                foreground: (1, 2, 3),
                background: (0xff, 0, 0xa0),
                cursor: (9, 0x80, 0x7f),
                dark: Some(dark),
            };
            let text = write(&colors);
            assert_eq!(read(&text), Some(colors));
            assert_eq!(read(&text[..text.len() / 2]), None);
        }
        assert_eq!(read(""), None);
        for wrong in [
            "#12345", "123456", "#+12345", "#12345g", "#1234567", "#é1234",
        ] {
            assert_eq!(rgb(wrong), None, "{wrong}");
        }
    }
}
