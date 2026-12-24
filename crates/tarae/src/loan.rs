//! Who gives a session its size.
//!
//! A session has one size, that of the window in which people see it. A guest, such as a phone, can borrow it: the program then
//! draws for the guest's few columns. A window must not stay narrow because a guest was carried away, went out of reach, or died,
//! and nobody but the daemon is sure to notice that. So it keeps the size to return to, also in a file for the next daemon, and
//! returns to it when the guest's connection has been gone for a moment, or as soon as somebody types at the window.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tarae_vt::lists::{self, Grow};

/// A guest that joins again within this time, as after a short break of the network, finds the size as it was.
pub const GRACE: Duration = Duration::from_secs(3);

pub type Size = (u16, u16);

const FILE: &str = "home-size";

/// How the size that a client is told stands to it, as the byte in a `SIZE` frame.
pub mod whose {
    /// Nobody has borrowed it.
    pub const HOME: u8 = 0;
    /// A guest has, and it isn't this client.
    pub const LENT: u8 = 1;
    /// This client has.
    pub const YOURS: u8 = 2;
}

#[derive(Default)]
pub struct Loan {
    /// What to return to. `None` if nothing is lent.
    pub home: Option<Size>,
    /// Who has it. `None` while a guest is gone and may come back.
    pub guest: Option<u64>,
    /// Changes with each loan and each return, so that whoever waited knows whether it is still about the same one.
    pub turn: u64,
    next: u64,
    /// Everyone who follows the output, and whether the size changed without them.
    clients: Vec<(u64, Arc<AtomicBool>)>,
}

impl Loan {
    /// What a daemon before this one had lent.
    pub fn read(dir: &Path) -> Loan {
        let home = std::fs::read_to_string(dir.join(FILE))
            .ok()
            .and_then(|text| {
                let (cols, rows) = text.trim().split_once(' ')?;
                let size: Size = (cols.parse().ok()?, rows.parse().ok()?);
                (size.0 > 1 && size.1 > 0).then_some(size)
            });
        Loan {
            home,
            ..Loan::default()
        }
    }

    pub fn save(&self, dir: &Path) {
        let file = dir.join(FILE);
        let _ = match self.home {
            Some((cols, rows)) => std::fs::write(file, format!("{cols} {rows}")),
            None => std::fs::remove_file(file),
        };
    }

    pub fn joins(&mut self) -> (u64, Arc<AtomicBool>) {
        self.next += 1;
        let changed = Arc::new(AtomicBool::new(false));
        self.clients.put((self.next, Arc::clone(&changed)));
        (self.next, changed)
    }

    pub fn leaves(&mut self, client: u64) {
        lists::keep(&mut self.clients, |(it, _)| *it != client);
    }

    /// `by` made the change and knows of it.
    pub fn tell(&self, by: Option<u64>) {
        for (client, changed) in &self.clients {
            if Some(*client) != by {
                changed.store(true, Ordering::Release);
            }
        }
    }

    pub fn whose(&self, client: u64) -> u8 {
        match (self.home, self.guest) {
            (None, _) => whose::HOME,
            (_, Some(guest)) if guest == client => whose::YOURS,
            _ => whose::LENT,
        }
    }
}

/// Whether a person did something with these bytes. A terminal also reports by itself that it has the focus, that it has turned
/// dark, or where the pointer passes over it.
pub fn is_use(mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        match own_report(bytes) {
            Some(rest) => bytes = rest,
            None => return true,
        }
    }
    false
}

/// What comes after the report that `bytes` begin with, if a terminal makes such a one by itself.
fn own_report(bytes: &[u8]) -> Option<&[u8]> {
    let fixed = [
        b"\x1b[I",
        b"\x1b[O",
        tarae_vt::dark_report(true),
        tarae_vt::dark_report(false),
    ];
    if let Some(rest) = fixed.iter().find_map(|it| bytes.strip_prefix(*it)) {
        return Some(rest);
    }
    let motion = |button: u32| button & 32 != 0 && button & 64 == 0;
    if let Some(rest) = bytes.strip_prefix(b"\x1b[<") {
        let digits = rest.iter().take(4).take_while(|b| b.is_ascii_digit());
        let button = digits.fold(0, |sum, b| sum * 10 + u32::from(b - b'0'));
        // A read may end in the middle of it.
        let end = rest.iter().position(|b| matches!(b, b'M' | b'm'));
        return motion(button).then(|| end.map_or(&[][..], |end| &rest[end + 1..]));
    }
    match bytes.strip_prefix(b"\x1b[M") {
        Some([button, rest @ ..]) if motion(u32::from(button.saturating_sub(32))) => {
            Some(rest.get(2..).unwrap_or_default())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_terminal_says_by_itself_is_no_use_of_it() {
        for bytes in [
            &b""[..],
            b"\x1b[I",
            b"\x1b[O",
            b"\x1b[<35;10;4M",
            b"\x1b[<32;10;4M",
            b"\x1b[MC!!",
            // One read can bring several.
            b"\x1b[I\x1b[<35;10;4M\x1b[<35;11;4M",
            b"\x1b[O\x1b[I",
            b"\x1b[MC!!\x1b[?997;1n\x1b[O",
        ] {
            assert!(!is_use(bytes), "{bytes:?}");
        }
        for bytes in [
            &b"a"[..],
            b"\r",
            b"\x1b",
            b"\x1b[A",
            b"\x1b[<0;10;4M",
            b"\x1b[<64;10;4M",
            b"\x1b[M !!",
            b"\x1b[M`!!",
            b"\x1b[200~x\x1b[201~",
            b"\x1b[<35;10;4Ma",
            b"\x1b[<35;10;4M\x1b[<0;10;4M",
            b"\x1b[I\r",
        ] {
            assert!(is_use(bytes), "{bytes:?}");
        }
    }
}
