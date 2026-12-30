//! A person's terminal joined to a session: raw keys in, the program's output out, and a clean way to leave.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::json::{self, Value, json};
#[cfg(not(feature = "windows"))]
use crate::sys::c;
#[cfg(feature = "windows")]
use crate::sys::console::{self, RawTerminal, window_size};

use crate::client::Client;
use crate::filter::QueryFilter;
use crate::wire::{self, from_client, to_client};

/// Undoes every mode a program may have left on, without erasing what is on the screen.
const RESET: &[u8] = b"\x1b[?2026l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1004l\
\x1b[?2004l\x1b[?2031l\x1b[<99u\x1b[=0u\x1b[>4;0m\x1b[?1l\x1b>\x1b[?6l\x1b[?7h\x1b[4l\x1b[20l\x1b(B\x0f\
\x1b[r\x1b[0m\x1b]8;;\x1b\\\x1b[0 q\x1b[?25h";
const LEAVE_ALT: &[u8] = b"\x1b[?1049l";
/// How long after the daemon went away what is typed is still taken.
const BLIND: Duration = Duration::from_secs(2);

pub struct Options {
    /// Where to look for the session, if not at this home's daemon. See `hosts::socket`.
    pub socket: Option<PathBuf>,
    pub session: String,
    /// Watch without typing and without changing the session's size.
    pub read_only: bool,
    pub resize: bool,
    /// The control byte that detaches.
    pub detach: u8,
}

/// `ctrl-]` and its like as the byte a terminal sends.
pub fn detach_key(name: &str) -> Option<u8> {
    let key = name.to_ascii_lowercase();
    let key = key
        .strip_prefix("ctrl-")
        .or_else(|| key.strip_prefix("c-"))?;
    match key.as_bytes() {
        // Enter, tab and escape are these bytes too; a detach on them would be a trap.
        b"i" | b"j" | b"m" | b"[" => None,
        [c @ b'a'..=b'z'] => Some(c - b'a' + 1),
        [c @ (b'\\' | b']' | b'^' | b'_')] => Some(c - 0x40),
        _ => None,
    }
}

/// Whether the terminal is in the middle of a paste. A long paste takes many reads, and a read may end anywhere, also
/// within `ESC [ 200 ~`, which begins it, or `ESC [ 201 ~`, which ends it.
#[derive(Default)]
struct Paste {
    pasting: bool,
    /// How many bytes of such a mark have come; 6 stands for the five of `ESC [ 201`.
    mark: u8,
}

impl Paste {
    fn heard(&mut self, b: u8) {
        self.mark = match (self.mark, b) {
            (_, 0x1b) => 1,
            (1, b'[') => 2,
            (2, b'2') => 3,
            (3, b'0') => 4,
            (4, b'0') => 5,
            (4, b'1') => 6,
            (5 | 6, b'~') => {
                self.pasting = self.mark == 5;
                0
            }
            _ => 0,
        };
    }
}

/// How long the field is that `rest` starts with, its `;` too, if it says Ctrl and no other modifier: 5, one more than
/// Ctrl's 4. To that kitty adds 64 while Caps Lock is on, and 128 while Num Lock is.
fn ctrl_alone(rest: &[u8]) -> Option<usize> {
    match rest {
        [b';', b'5', ..] => Some(2),
        [b';', b'6', b'9', ..] => Some(3),
        [b';', b'1', b'3', b'3', ..] | [b';', b'1', b'9', b'7', ..] => Some(4),
        _ => None,
    }
}

/// Whether `tail`, which follows `ESC [` and the code of a key, says that the key was pressed with Ctrl alone:
/// `:shifted:base` may come first; then the modifiers, perhaps with `:event` or more fields, and `u`.
fn with_ctrl(tail: &[u8]) -> bool {
    let mut at = 0;
    if !tail.is_empty() && tail[0] == b':' {
        while at < tail.len() && tail[at] != b';' && !(0x40..=0x7e).contains(&tail[at]) {
            at += 1;
        }
    }
    let Some(rest) = tail.get(at..) else {
        return false;
    };
    let Some(field) = ctrl_alone(rest) else {
        return false;
    };
    let mut end = at + field;
    if end < tail.len() && (tail[end] == b':' || tail[end] == b';') {
        while end < tail.len() && !(0x40..=0x7e).contains(&tail[end]) {
            end += 1;
        }
    }
    end < tail.len() && tail[end] == b'u'
}

/// Whether `input` starts with the detach key, in either spelling: the control byte, or the key as the kitty protocol
/// and xterm's modifyOtherKeys write it once a program has asked for that.
fn is_detach(input: &[u8], key: u8) -> bool {
    if !input.is_empty() && input[0] == key {
        return true;
    }
    let Some(rest) = input.strip_prefix(b"\x1b[") else {
        return false;
    };
    let code = key + if key <= 26 { 0x60 } else { 0x40 };
    let digits = [b'0' + code / 100, b'0' + code / 10 % 10, b'0' + code % 10];
    let digits = if code < 100 {
        &digits[1..]
    } else {
        &digits[..]
    };
    if let Some(xterm) = rest.strip_prefix(b"27;5;")
        && let Some(tail) = xterm.strip_prefix(digits)
    {
        return !tail.is_empty() && tail[0] == b'~';
    }
    match rest.strip_prefix(digits) {
        Some(tail) => with_ctrl(tail),
        None => false,
    }
}

/// Where in `input` the detach key is, outside of a paste. `paste` is what the reads before this one left.
fn find_detach(input: &[u8], key: u8, paste: &mut Paste) -> Option<usize> {
    for at in 0..input.len() {
        let rest = &input[at..];
        paste.heard(rest[0]);
        if paste.pasting {
            continue;
        }
        if is_detach(rest, key) {
            return Some(at);
        }
    }
    None
}

#[cfg(not(feature = "windows"))]
struct RawTerminal(c::termios);

#[cfg(not(feature = "windows"))]
impl RawTerminal {
    fn enter() -> io::Result<RawTerminal> {
        // SAFETY: zeroed termios is a valid out-parameter; both calls only touch it.
        unsafe {
            let mut saved: c::termios = std::mem::zeroed();
            if c::tcgetattr(0, &mut saved) != 0 {
                return Err(c::last_error());
            }
            let mut raw = saved;
            c::cfmakeraw(&mut raw);
            if c::tcsetattr(0, c::TCSADRAIN, &raw) != 0 {
                return Err(c::last_error());
            }
            Ok(RawTerminal(saved))
        }
    }
}

#[cfg(not(feature = "windows"))]
impl Drop for RawTerminal {
    fn drop(&mut self) {
        // The release of the detach key, or a mouse report already on its way, is not for the shell.
        std::thread::sleep(Duration::from_millis(30));
        // SAFETY: restores what tcgetattr gave.
        unsafe { c::tcsetattr(0, c::TCSAFLUSH, &self.0) };
    }
}

#[cfg(not(feature = "windows"))]
fn window_size() -> Option<(u16, u16)> {
    // SAFETY: TIOCGWINSZ writes a winsize through a valid pointer.
    let size = unsafe {
        let mut size: c::winsize = std::mem::zeroed();
        (c::ioctl_winsize(1, c::TIOCGWINSZ, &mut size) == 0).then_some(size)
    }?;
    (size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col, size.ws_row))
}

struct Shared {
    stream: Mutex<UnixStream>,
    detached: AtomicBool,
}

impl Shared {
    fn send(&self, kind: u8, payload: &[u8]) {
        let mut out = Vec::with_capacity(payload.len() + wire::FRAME_HEADER);
        wire::frame(kind, payload, &mut out);
        // A daemon that is gone is noticed, and replaced, by the side that reads.
        let _ = self
            .stream
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_all(&out);
    }
}

fn open(options: &Options) -> Result<(Value, std::io::BufReader<UnixStream>), String> {
    let size = window_size().filter(|_| options.resize && !options.read_only);
    let mut client = match &options.socket {
        Some(path) => Client::connect_to(path),
        None => Client::connect(),
    }
    .map_err(|e| format!("cannot reach the daemon: {e}"))?;
    let answer = client
        .call(
            "attach",
            json!({"session": &options.session, "read_only": options.read_only,
                   "cols": size.map(|s| s.0), "rows": size.map(|s| s.1)}),
        )
        .map_err(|e| e.to_string())?
        .map_err(|r| r.message)?;
    Ok((answer, client.into_stream()))
}

#[cfg(not(feature = "windows"))]
fn is_at_a_terminal() -> bool {
    // SAFETY: isatty only inspects the descriptor.
    unsafe { c::isatty(0) == 1 && c::isatty(1) == 1 }
}

#[cfg(feature = "windows")]
use console::is_here as is_at_a_terminal;

pub fn run(options: Options) -> Result<ExitCode, String> {
    if !is_at_a_terminal() {
        return Err("attach: needs a terminal; use read, send and events from a program".into());
    }
    let (joined, mut stream) = open(&options)?;
    let id = joined["id"].as_str().unwrap_or("").to_owned();
    // The same number on another machine is another session.
    let is_here = options.socket.is_none();
    if is_here && std::env::var("TARAE_SESSION").is_ok_and(|own| own == id) {
        return Err("attach: this terminal is that session; it would show itself to itself".into());
    }
    let name = joined["label"].as_str().unwrap_or(&id).to_owned();
    let raw = RawTerminal::enter().map_err(|e| format!("attach: {e}"))?;
    let shared = Arc::new(Shared {
        stream: Mutex::new(stream.get_ref().try_clone().map_err(|e| e.to_string())?),
        detached: AtomicBool::new(false),
    });
    {
        let shared = Arc::clone(&shared);
        let (detach, read_only, resize) = (options.detach, options.read_only, options.resize);
        std::thread::spawn(move || keyboard(&shared, detach, read_only, resize));
    }

    let mut out = io::stdout();
    // What the shell had on screen goes to the scrollback instead of being painted over.
    let lines = window_size().map_or(24, |s| s.1);
    let _ = out.write_all(b"\x1b[22;2t\x1b[999;1H");
    let _ = out.write_all("\n".repeat(lines.into()).as_bytes());

    let mut filter = QueryFilter::default();
    let mut buf = Vec::new();
    let ended = 'session: loop {
        match read_frame(&mut stream) {
            Ok((to_client::OUTPUT, bytes)) => {
                buf.clear();
                filter.feed(&bytes, &mut buf);
                let _ = out.write_all(&buf);
                let _ = out.flush();
            }
            Ok((to_client::REPAINT, snapshot)) => {
                buf.clear();
                if filter.alt_screen() {
                    buf.extend_from_slice(LEAVE_ALT);
                }
                buf.extend_from_slice(RESET);
                buf.extend_from_slice(b"\x1b[H\x1b[2J");
                filter = QueryFilter::default();
                filter.feed(&snapshot, &mut buf);
                let _ = out.write_all(&buf);
                let _ = out.flush();
            }
            Ok((to_client::ENDED, about)) => {
                break Some(
                    std::str::from_utf8(&about)
                        .ok()
                        .and_then(|about| json::parse(about).ok())
                        .unwrap_or_default(),
                );
            }
            Ok(_) => {}
            Err(_) if shared.detached.load(Ordering::Acquire) => break None,
            Err(_) => {
                // The daemon went away; the session did not. Come back to it through the next daemon. Another machine's may
                // take as long as an `ssh` does.
                // What is typed meanwhile waits for that one, but not for long: nobody sees what it would be the answer to.
                let since = Instant::now();
                let lock = || shared.stream.lock().unwrap_or_else(PoisonError::into_inner);
                let mut typing = Some(lock());
                // A daemon that makes way reads until here. `Both` does nothing on macOS once the other side has ended its half.
                let _ = stream.get_ref().shutdown(std::net::Shutdown::Write);
                for _ in 0..if is_here { 20 } else { 300 } {
                    if let Ok((_, next)) = open(&options)
                        && let Ok(writer) = next.get_ref().try_clone()
                    {
                        *typing.take().unwrap_or_else(lock) = writer;
                        stream = next;
                        continue 'session;
                    }
                    if since.elapsed() > BLIND {
                        typing = None;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                break Some(json!({"lost": true}));
            }
        }
    };

    if filter.alt_screen() {
        let _ = out.write_all(LEAVE_ALT);
    }
    let _ = out.write_all(RESET);
    let _ = out.write_all(b"\x1b[23;2t\x1b[999;1H\r\n");
    let _ = out.flush();
    drop(raw);
    Ok(match ended {
        None => {
            eprintln!("[detached from {name}; it keeps running]");
            ExitCode::SUCCESS
        }
        Some(about) if about.get("lost").is_some() => {
            eprintln!("[lost the daemon while attached to {name}]");
            ExitCode::from(1)
        }
        Some(about) => {
            eprintln!("[{name} ended]");
            match (
                about["exit"]["code"].as_u64(),
                about["exit"]["signal"].as_u64(),
            ) {
                (Some(code), _) => ExitCode::from(code as u8),
                (_, Some(signal)) => ExitCode::from((128 + signal) as u8),
                _ => ExitCode::from(1),
            }
        }
    })
}

/// What the keyboard has given.
#[cfg(not(feature = "windows"))]
struct Keys([u8; 16 << 10]);

#[cfg(not(feature = "windows"))]
impl Default for Keys {
    fn default() -> Keys {
        Keys([0; 16 << 10])
    }
}

#[cfg(not(feature = "windows"))]
impl Keys {
    /// Whether there is something to read within so many milliseconds.
    fn wait(millis: i32) -> bool {
        let mut poll = c::pollfd {
            fd: 0,
            events: c::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        unsafe { c::poll(&mut poll, 1, millis) > 0 }
    }

    /// `None` at the end of the terminal.
    fn read(&mut self) -> Option<&[u8]> {
        match io::stdin().read(&mut self.0) {
            Ok(0) => None,
            Ok(n) => Some(&self.0[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Some(&[]),
            Err(_) => None,
        }
    }
}

#[cfg(feature = "windows")]
use console::Keys;

/// Reads keys until the detach key or the end of the terminal, and tells the session when the window changes.
fn keyboard(shared: &Shared, detach: u8, read_only: bool, resize: bool) {
    let mut size = window_size();
    let mut keys = Keys::default();
    let mut paste = Paste::default();
    let leave = || {
        shared.detached.store(true, Ordering::Release);
        let _ = shared
            .stream
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutdown(std::net::Shutdown::Both);
    };
    loop {
        // How soon a resized window is noticed.
        let ready = Keys::wait(150);
        let now = window_size();
        if resize && !read_only && now != size {
            size = now;
            if let Some((cols, rows)) = now {
                let payload = [cols.to_le_bytes(), rows.to_le_bytes()].concat();
                shared.send(from_client::RESIZE, &payload);
            }
        }
        if !ready {
            continue;
        }
        let Some(read) = keys.read() else {
            return leave();
        };
        let cut = find_detach(read, detach, &mut paste);
        let typed = &read[..cut.unwrap_or(read.len())];
        if !read_only && !typed.is_empty() {
            shared.send(from_client::INPUT, typed);
        }
        if cut.is_some() {
            return leave();
        }
    }
}

pub fn read_frame(stream: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0u8; wire::FRAME_HEADER];
    stream.read_exact(&mut header)?;
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > wire::FRAME_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload)?;
    Ok((header[0], payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_in_one(input: &[u8], key: u8) -> Option<usize> {
        find_detach(input, key, &mut Paste::default())
    }

    #[test]
    fn the_detach_key_is_found_however_the_terminal_spells_it() {
        let key = detach_key("ctrl-]").unwrap();
        assert_eq!(key, 0x1d);
        assert_eq!(find_in_one(b"ab\x1dcd", key), Some(2));
        assert_eq!(find_in_one(b"\x1b[93;5u", key), Some(0));
        assert_eq!(find_in_one(b"x\x1b[93;5:1u", key), Some(1));
        assert_eq!(find_in_one(b"\x1b[93:125;5u", key), Some(0));
        assert_eq!(find_in_one(b"\x1b[27;5;93~", key), Some(0));
        assert_eq!(
            find_in_one(b"\x1b[113;5u", detach_key("c-q").unwrap()),
            Some(0)
        );
    }

    #[test]
    fn the_detach_key_is_found_with_caps_lock_or_num_lock_on() {
        let key = detach_key("ctrl-]").unwrap();
        for input in [
            &b"\x1b[93;69u"[..],
            b"\x1b[93;133u",
            b"\x1b[93;197u",
            b"\x1b[93;133:1u",
            b"\x1b[93;133;;4711u",
            b"\x1b[93::93;69;93u",
        ] {
            assert_eq!(find_in_one(input, key), Some(0), "{input:?}");
        }
    }

    #[test]
    fn ctrl_with_another_modifier_does_not_detach() {
        let key = detach_key("ctrl-]").unwrap();
        let with_ctrl = [5, 69, 133, 197];
        for modifiers in (0..=1024).filter(|it| !with_ctrl.contains(it)) {
            for rest in ["", ":1", ";93"] {
                let input = format!("\x1b[93;{modifiers}{rest}u");
                assert_eq!(find_in_one(input.as_bytes(), key), None, "{input:?}");
            }
        }
        for input in [
            "93;05u", "93;0133u", "93;5", "93;133", "93;19", "93;1u", "93;5~",
        ] {
            let input = format!("\x1b[{input}");
            assert_eq!(find_in_one(input.as_bytes(), key), None, "{input:?}");
        }
    }

    #[test]
    fn nothing_else_detaches() {
        let key = detach_key("ctrl-]").unwrap();
        assert_eq!(find_in_one(b"]", key), None);
        assert_eq!(find_in_one(b"\x1b[93u\x1b[93;2u\x1b[935;5u", key), None);
        assert_eq!(find_in_one(b"\x1b[200~a\x1db\x1b[201~", key), None);
        assert!(detach_key("ctrl-m").is_none());
        assert!(detach_key("q").is_none());
    }

    #[test]
    fn a_paste_that_takes_more_than_one_read_does_not_detach() {
        let key = detach_key("ctrl-]").unwrap();
        let input = b"\x1b[200~one\x1dtwo\x1b[201\x1b[201~\x1d";
        let last = input.len() - 1;
        for first in 0..=last {
            for second in first..=last {
                let mut paste = Paste::default();
                assert_eq!(find_detach(&input[..first], key, &mut paste), None);
                assert_eq!(find_detach(&input[first..second], key, &mut paste), None);
                let found = find_detach(&input[second..], key, &mut paste);
                assert_eq!(found, Some(last - second));
            }
        }
    }
}
