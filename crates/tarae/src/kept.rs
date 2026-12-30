//! What a daemon knows of a session from having been there, and so has to leave to the next one: whether a person has something
//! half-written, and which children are the program's helpers. The ring has neither.
//!
//! A file that isn't there, or that a daemon from before there were these has left as it was, says nothing. That is another
//! answer than no: see [`Left`].

use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::UNIX_EPOCH;

use tarae_vt::lists::ToList;

use crate::draft::Draft;
use crate::home;

/// `1` or `0`: whether there is something in the program's input box. Never what.
const DRAFT_FILE: &str = "draft";
/// Their pids, or `-` for a program that is still starting up.
const HELPERS_FILE: &str = "helpers";
/// In the home: which socket the daemon had that kept the two above for all sessions.
const KEEPS_FILE: &str = "daemon.keeps";

/// Puts a file in the place of an older one in one step, readable for its owner only. Whoever reads it finds the one or the other.
pub fn replace(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let new = dir.join([name, ".new"].concat());
    let _ = std::fs::remove_file(&new);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)?;
    file.write_all(bytes)?;
    std::fs::rename(new, dir.join(name))
}

/// The same for what is of no use once it isn't right any more: if it can't be written, there is none.
fn keep(dir: &Path, name: &str, text: &str) {
    if replace(dir, name, text.as_bytes()).is_err() {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Whether the daemon that was here last kept these files.
///
/// An older one that ran in between leaves no word of it, and what it saw isn't in them. But each daemon takes the socket of the
/// one before it away, and an older one its own as well when it stops. So one that keeps them notes which socket it has, and
/// leaves that where it is.
#[derive(Clone, Copy)]
pub struct Left(bool);

impl Left {
    /// To be asked before the socket is taken away.
    pub fn read(home: &Path) -> Left {
        let noted = std::fs::read_to_string(home.join(KEEPS_FILE)).ok();
        Left(noted.is_some() && noted == stamp(home))
    }

    /// Notes that this daemon keeps them, once all sessions have been read.
    pub fn note(home: &Path) {
        match stamp(home) {
            Some(stamp) => keep(home, KEEPS_FILE, &stamp),
            None => drop(std::fs::remove_file(home.join(KEEPS_FILE))),
        }
    }
}

/// Nobody writes into a socket's file, so its time is that of its making.
fn stamp(home: &Path) -> Option<String> {
    let made = std::fs::symlink_metadata(home::socket(home))
        .ok()?
        .modified()
        .ok()?;
    let since = made.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{}.{:09}", since.as_secs(), since.subsec_nanos()))
}

/// What a person has in the program's input box, as far as is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Has {
    Nothing,
    Something,
    /// Nobody was there to see it, and nothing was sent or dropped since.
    Unknown,
}

pub struct Written {
    seen: Draft,
    /// What may have been there before. It ends where any draft surely does: with Enter or Ctrl-C.
    before: Draft,
    /// What the file says. `None` until this daemon has written it, or found it right.
    kept: Option<Has>,
}

/// A draft of which only Enter or Ctrl-C makes none.
fn endless() -> Draft {
    let mut draft = Draft::default();
    draft.typed(b"x\n\x1b[D");
    draft
}

impl Written {
    /// Of a program that has just been started.
    pub fn none() -> Written {
        Written {
            seen: Draft::default(),
            before: Draft::default(),
            kept: None,
        }
    }

    pub fn read(dir: &Path, left: Left) -> Written {
        let text = std::fs::read_to_string(dir.join(DRAFT_FILE)).unwrap_or_default();
        let mut out = Written::none();
        match (left.0, text.trim()) {
            (true, "0") => out.kept = Some(Has::Nothing),
            (true, "1") => (out.seen, out.kept) = (endless(), Some(Has::Something)),
            _ => out.before = endless(),
        }
        out
    }

    pub fn has(&self) -> Has {
        if self.seen.present() {
            Has::Something
        } else if self.before.present() {
            Has::Unknown
        } else {
            Has::Nothing
        }
    }

    pub fn typed(&mut self, bytes: &[u8]) {
        self.seen.typed(bytes);
        self.before.typed(bytes);
    }

    pub fn answered(&mut self, bytes: &[u8]) {
        self.seen.answered(bytes);
        self.before.answered(bytes);
    }

    pub fn clear(&mut self) {
        self.seen.clear();
        self.before.clear();
    }

    /// Somebody who asked the daemon before this one says what that knew. It counts only while nobody here knows better.
    pub fn told(&mut self, is_there: bool) {
        if self.has() == Has::Unknown {
            self.clear();
            if is_there {
                self.seen = endless();
            }
        }
    }

    /// Writes it down if the file has another, which it hasn't with most keys.
    pub fn keep(&mut self, dir: &Path) {
        let now = self.has();
        if self.kept == Some(now) {
            return;
        }
        match now {
            Has::Nothing => keep(dir, DRAFT_FILE, "0\n"),
            Has::Something => keep(dir, DRAFT_FILE, "1\n"),
            Has::Unknown => drop(std::fs::remove_file(dir.join(DRAFT_FILE))),
        }
        self.kept = Some(now);
    }
}

/// The program's helpers: descendants that say nothing about whether a turn is running.
pub struct Helpers {
    /// `None` until the program has started up.
    pub pids: Option<Vec<i32>>,
    /// Whether somebody saw which they are. Otherwise they are those that this daemon found, and one of them may be a command
    /// that the program had begun.
    pub are_known: bool,
}

impl Helpers {
    pub fn none() -> Helpers {
        Helpers {
            pids: None,
            are_known: true,
        }
    }

    /// `now` are the descendants that there are.
    pub fn read(dir: &Path, left: Left, now: impl FnOnce() -> Vec<i32>) -> Helpers {
        let text = std::fs::read_to_string(dir.join(HELPERS_FILE)).ok();
        let of = |text: String| {
            // Written in one step, so it is whole. An empty line is a program without any.
            let line = text.strip_suffix('\n')?.to_owned();
            if line == "-" {
                return Some(Helpers::none());
            }
            let all = line.split_whitespace().map(|it| it.parse::<i32>());
            Some(Helpers {
                pids: Some(all.collect::<Result<Vec<_>, _>>().ok()?),
                are_known: true,
            })
        };
        let known = text.filter(|_| left.0).and_then(of);
        known.unwrap_or_else(|| Helpers {
            pids: Some(now()),
            are_known: false,
        })
    }

    pub fn has(&self, pid: i32) -> bool {
        self.pids.as_ref().is_some_and(|all| all.contains(&pid))
    }

    pub fn are(&mut self, pids: Vec<i32>, dir: &Path) {
        if !self.are_known || self.pids.as_ref() != Some(&pids) {
            (self.pids, self.are_known) = (Some(pids), true);
            self.keep(dir);
        }
    }

    /// Those that are taken for helpers are.
    pub fn told(&mut self, dir: &Path) {
        if !self.are_known {
            self.are_known = true;
            self.keep(dir);
        }
    }

    pub fn keep(&self, dir: &Path) {
        if !self.are_known {
            return drop(std::fs::remove_file(dir.join(HELPERS_FILE)));
        }
        let text = match &self.pids {
            None => "-".to_owned(),
            Some(all) => all.iter().map(|it| it.to_string()).listed().join(" "),
        };
        let mut line = text;
        line.push('\n');
        keep(dir, HELPERS_FILE, &line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tarae-kept-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_nobody_saw_is_unknown_until_it_is_sent_or_dropped() {
        let dir = folder("unknown");
        let unknown = || Written::read(&dir, Left(true));
        assert_eq!(unknown().has(), Has::Unknown);
        for (keys, has) in [
            (&b"\r"[..], Has::Nothing),
            (b"\x03", Has::Nothing),
            (b"\x1b[13u", Has::Nothing),
            // What is deleted here says nothing of what was there before, nor does a cursor that moves.
            (b"\x7f\x7f\x7f", Has::Unknown),
            (b"\x15", Has::Unknown),
            (b"\x1b[A", Has::Unknown),
            (b"ab\x7f\x7f", Has::Unknown),
            (b"ab", Has::Something),
            (b"ab\r", Has::Nothing),
            (b"\x1b[200~a\rb\x1b[201~", Has::Something),
        ] {
            let mut it = unknown();
            it.typed(keys);
            assert_eq!(it.has(), has, "{}", keys.escape_ascii());
        }
        let mut it = unknown();
        it.answered(b"1\r");
        assert_eq!(it.has(), Has::Unknown);
        for is_there in [true, false] {
            let mut it = unknown();
            it.told(is_there);
            let has = if is_there {
                Has::Something
            } else {
                Has::Nothing
            };
            assert_eq!(it.has(), has);
            it.told(!is_there);
            assert_eq!(it.has(), has);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_next_one_knows_what_was_kept_and_no_more() {
        let dir = folder("next");
        let mut it = Written::none();
        for (keys, has) in [
            (&b"a"[..], Has::Something),
            (b"\r", Has::Nothing),
            (b"b", Has::Something),
        ] {
            it.typed(keys);
            it.keep(&dir);
            assert_eq!(Written::read(&dir, Left(true)).has(), has);
            // An older daemon was here since, which kept nothing.
            assert_eq!(Written::read(&dir, Left(false)).has(), Has::Unknown);
        }
        let mode = std::fs::metadata(dir.join(DRAFT_FILE)).unwrap();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode.permissions()) & 0o777,
            0o600
        );
        // Half a file is none.
        for text in ["", "x", "10"] {
            std::fs::write(dir.join(DRAFT_FILE), text).unwrap();
            assert_eq!(Written::read(&dir, Left(true)).has(), Has::Unknown);
        }
        // What an older one has left there is taken away, as it would be believed later.
        let mut it = Written::read(&dir, Left(false));
        it.keep(&dir);
        assert!(!dir.join(DRAFT_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn it_is_written_once_for_a_sentence() {
        let dir = folder("once");
        let mut it = Written::none();
        it.keep(&dir);
        it.typed(b"a");
        it.keep(&dir);
        std::fs::remove_file(dir.join(DRAFT_FILE)).unwrap();
        for _ in 0..100 {
            it.typed(b"b");
            it.keep(&dir);
        }
        assert!(!dir.join(DRAFT_FILE).exists());
        it.typed(b"\r");
        it.keep(&dir);
        assert_eq!(std::fs::read(dir.join(DRAFT_FILE)).unwrap(), b"0\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn helpers_are_known_or_those_that_are_there() {
        let dir = folder("helpers");
        let read = |left: bool| Helpers::read(&dir, Left(left), || vec![7, 8]);
        let is = |it: &Helpers| (it.pids.clone(), it.are_known);
        assert_eq!(is(&read(true)), (Some(vec![7, 8]), false));
        Helpers::none().keep(&dir);
        assert_eq!(is(&read(true)), (None, true));
        let mut it = Helpers::none();
        it.are(vec![], &dir);
        assert_eq!(is(&read(true)), (Some(vec![]), true));
        it.are(vec![3, 40], &dir);
        assert_eq!(is(&read(true)), (Some(vec![3, 40]), true));
        assert_eq!(is(&read(false)), (Some(vec![7, 8]), false));
        for half in ["", "3 4", "3 x\n"] {
            std::fs::write(dir.join(HELPERS_FILE), half).unwrap();
            assert!(!read(true).are_known, "{half:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_daemon_that_keeps_nothing_is_noticed_afterwards() {
        let dir = folder("left");
        let socket = dir.join("daemon.sock");
        let bind = || {
            let _ = std::fs::remove_file(&socket);
            std::thread::sleep(std::time::Duration::from_millis(2));
            drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        };
        assert!(!Left::read(&dir).0);
        bind();
        Left::note(&dir);
        assert!(Left::read(&dir).0);
        // It was killed, or it was stopped and took its socket away.
        bind();
        assert!(!Left::read(&dir).0);
        Left::note(&dir);
        std::fs::remove_file(&socket).unwrap();
        assert!(!Left::read(&dir).0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
