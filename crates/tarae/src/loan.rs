//! Who gives a session its size.
//!
//! A session has one size, that of the window in which people see it. A guest, such as a phone, can borrow it: the program then
//! draws for the guest's few columns. A window must not stay narrow because a guest was carried away, went out of reach, or died,
//! and nobody but the daemon is sure to notice that. So it keeps the size to return to, also in a file for the next daemon, and
//! returns to it when the guest's connection has been gone for a moment, or as soon as somebody types at the window.
//!
//! A size stays for a moment, at least [`STAYS`]. A program that has other things to do looks at its size only some time after
//! the signal, and if the old one is back by then, it has nothing to draw anew, while its terminal has cut and folded the
//! screen twice: what was cut off is gone, and what it writes from then on goes between the rests.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tarae_vt::lists::{self, Grow};

/// A guest that joins again within this time, as after a short break of the network, finds the size as it was.
pub const GRACE: Duration = Duration::from_secs(3);

/// How long a size is there before the next one takes its place.
pub const STAYS: Duration = Duration::from_millis(150);

/// What a program writes later than this after a new size, it writes knowing it: it has been through its loop.
pub const UNSEEN_AT_MOST: Duration = Duration::from_millis(50);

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

/// Somebody who follows the output.
#[derive(Default)]
pub struct Follower {
    /// The size changed without them, so they need a new picture.
    changed: AtomicBool,
    /// The sizes that they gave the session themselves, and the position in the output from which on each holds.
    own: Mutex<VecDeque<(u64, Size)>>,
}

impl Follower {
    fn own(&self) -> MutexGuard<'_, VecDeque<(u64, Size)>> {
        self.own.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_due(&self) -> bool {
        self.changed.load(Ordering::Acquire)
    }

    /// To be called before a picture is taken, which has all sizes until then.
    pub fn gets_picture(&self) {
        self.changed.store(false, Ordering::Release);
        self.own().clear();
    }

    /// Has to be called while nothing is added to the output, or some of it could be sent before the size it was written for.
    pub fn resized(&self, pos: u64, size: Size) {
        self.own().push_back((pos, size));
    }

    /// The size that holds from `pos` on, if it is a new one.
    pub fn takes_size(&self, pos: u64) -> Option<Size> {
        let mut own = self.own();
        let is_here = own.front().is_some_and(|(at, _)| *at <= pos);
        if is_here {
            own.pop_front().map(|(_, size)| size)
        } else {
            None
        }
    }

    /// How many of the `count` bytes after `pos` come before the next size.
    pub fn until_size(&self, pos: u64, count: usize) -> usize {
        let next = self.own().front().map(|(at, _)| at.saturating_sub(pos));
        next.map_or(count, |left| count.min(left as usize))
    }

    pub fn has_size(&self) -> bool {
        !self.own().is_empty()
    }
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
    /// Everyone who follows the output.
    clients: Vec<(u64, Arc<Follower>)>,
    /// Since when the session has the size that it has.
    pub since: Option<Instant>,
    /// The size that takes its place once it has stayed long enough, and whose own that is.
    pub waiting: Option<(Size, Option<u64>)>,
    /// It was lent or returned, which all have to hear with the next size, also if that is the same.
    pub has_turned: bool,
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

    pub fn joins(&mut self) -> (u64, Arc<Follower>) {
        self.next += 1;
        let follower = Arc::new(Follower::default());
        self.clients.put((self.next, Arc::clone(&follower)));
        (self.next, follower)
    }

    pub fn follower(&self, client: Option<u64>) -> Option<Arc<Follower>> {
        let it = self.clients.iter().find(|(it, _)| Some(*it) == client);
        it.map(|(_, follower)| Arc::clone(follower))
    }

    /// How much longer the size stays that there is now.
    pub fn stays(&self) -> Duration {
        let since = self.since.map(|since| since.elapsed());
        since.map_or(Duration::ZERO, |since| STAYS.saturating_sub(since))
    }

    pub fn leaves(&mut self, client: u64) {
        lists::keep(&mut self.clients, |(it, _)| *it != client);
    }

    /// `by` made the change, and hears from which byte on it holds.
    pub fn tell(&self, by: Option<u64>) {
        for (client, follower) in &self.clients {
            if Some(*client) != by {
                follower.changed.store(true, Ordering::Release);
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

/// What a terminal has begun to report by itself. A read can end anywhere, so each connection keeps this between two of them.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Report {
    #[default]
    Nothing,
    Esc,
    Csi,
    /// That it is dark or light now, up to this byte of `dark_report`.
    Dark(usize),
    /// The mouse, up to the digits of its button.
    Button(u16),
    /// The pointer moved, and the digits and `;` of where to follow.
    Place,
    /// The mouse in its old form, of which three bytes are left, or two, or one.
    OldButton,
    OldX,
    OldY,
}

impl Report {
    /// Whether a person did something with these bytes, which follow those that it was asked about before. A terminal also
    /// reports by itself that it has the focus, that it has turned dark, or where the pointer passes over it.
    ///
    /// ESC is a key, so a read that ends with it or with `ESC [` is a use at once. If a report was cut there, that is wrong.
    pub fn is_use(&mut self, bytes: &[u8]) -> bool {
        let mut report = *self;
        *self = Report::Nothing;
        for &b in bytes {
            match report.after(b) {
                Some(next) => report = next,
                None => return true,
            }
        }
        if matches!(report, Report::Esc | Report::Csi) {
            return true;
        }
        *self = report;
        false
    }

    /// `None` if no terminal goes on like this by itself.
    fn after(self, b: u8) -> Option<Report> {
        match self {
            Report::Nothing if b == 0x1b => Some(Report::Esc),
            Report::Esc if b == b'[' => Some(Report::Csi),
            Report::Csi => match b {
                b'I' | b'O' => Some(Report::Nothing),
                b'?' => Some(Report::Dark(3)),
                b'<' => Some(Report::Button(0)),
                b'M' => Some(Report::OldButton),
                _ => None,
            },
            Report::Dark(at) => {
                let (dark, light) = (tarae_vt::dark_report(true), tarae_vt::dark_report(false));
                if dark.get(at) != Some(&b) && light.get(at) != Some(&b) {
                    None
                } else if at + 1 < dark.len() {
                    Some(Report::Dark(at + 1))
                } else {
                    Some(Report::Nothing)
                }
            }
            Report::Button(button) => {
                if !b.is_ascii_digit() {
                    if is_motion(button) { in_place(b) } else { None }
                } else if button < 100 {
                    Some(Report::Button(button * 10 + u16::from(b - b'0')))
                } else {
                    None
                }
            }
            Report::Place => in_place(b),
            Report::OldButton if is_motion(u16::from(b.saturating_sub(32))) => Some(Report::OldX),
            Report::OldX => Some(Report::OldY),
            Report::OldY => Some(Report::Nothing),
            _ => None,
        }
    }
}

fn is_motion(button: u16) -> bool {
    button & 32 != 0 && button & 64 == 0
}

fn in_place(b: u8) -> Option<Report> {
    match b {
        b'0'..=b'9' | b';' => Some(Report::Place),
        b'M' | b'm' => Some(Report::Nothing),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_use(bytes: &[u8]) -> bool {
        Report::default().is_use(bytes)
    }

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
            b"\x1b[<1600;10;4M",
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

    #[test]
    fn a_report_cut_between_two_reads_is_no_use_either() {
        let bytes = b"\x1b[<35;10;4M\x1b[I\x1b[?997;1n\x1b[MC!!";
        for (at, _) in bytes.iter().enumerate() {
            let (first, second) = bytes.split_at(at);
            // There a person may have pressed the key.
            if first.ends_with(b"\x1b") || first.ends_with(b"\x1b[") {
                continue;
            }
            let mut report = Report::default();
            assert!(!report.is_use(first), "{first:?}");
            assert!(!report.is_use(second), "{second:?} after {first:?}");
            assert!(report.is_use(b"4"), "{bytes:?} and a key");
        }
    }

    #[test]
    fn what_is_typed_after_a_report_without_an_end_is_a_use() {
        for bytes in [
            &b"\x1b[<35;10;4\r"[..],
            b"\x1b[<35;10;4hello",
            b"\x1b[<35\x1b[<0;10;4M",
        ] {
            assert!(is_use(bytes), "{bytes:?}");
        }
    }
}
