//! The byte layout of what the daemon and a keeper say to each other.
//!
//! Both ends are this binary, but not necessarily the same build of it: a keeper outlives daemon upgrades. So the
//! layout is fixed-width little-endian, frames carry their length, and an unknown frame kind is skipped rather
//! than fatal.

use std::ffi::OsString;
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use tarae_vt::lists::{self, Grow};

pub const SPEC_VERSION: u8 = 1;

/// Frame kinds, daemon to keeper.
pub mod to_keeper {
    /// Bytes to type at the program.
    pub const INPUT: u8 = 1;
    /// `cols: u16, rows: u16`.
    pub const RESIZE: u8 = 2;
    /// `signal: i32`, delivered to the program's process group.
    pub const SIGNAL: u8 = 3;
    /// `cols: u16, rows: u16, width: u16, height: u16`, the last two in pixels for the whole terminal. A `RESIZE` with
    /// the same `cols` and `rows` follows, for a keeper that does not know this frame.
    pub const RESIZE_PIXELS: u8 = 4;
}

/// Frame kinds, keeper to daemon.
pub mod to_daemon {
    /// The reader parked itself and the ring has moved since.
    pub const WAKE: u8 = 0x80;
    /// The program is gone and its last output is in the ring; the keeper exits after this.
    pub const GONE: u8 = 0x81;
    /// `bytes: u32`: input the keeper has from earlier daemons and the program hasn't taken. The first frame on a
    /// connection. It also says that `TAKEN` will come and that the keeper reads on while it holds less than
    /// `INPUT_ROOM`; keepers from before it stop at 4 MiB and say nothing.
    pub const HOLDS: u8 = 0x82;
    /// `bytes: u32`: input that the program has taken since the last such frame. Not sent for every key: up to
    /// `TAKEN_STEP` may be unsaid.
    pub const TAKEN: u8 = 0x83;
    /// What the program signs its reports of OSC 7577 with, if it was given that. After `HOLDS`: the keeper is the only
    /// place where a later daemon can learn it, as it is in no file.
    pub const RESUME_TOKEN: u8 = 0x84;
}

/// Frame kinds, daemon to an attached client, after the one-line answer to `attach`.
pub mod to_client {
    /// Bytes the program wrote.
    pub const OUTPUT: u8 = 1;
    /// Bytes that paint the whole screen from nothing: the first frame, and again whenever the client fell so
    /// far behind that the bytes between are gone.
    pub const REPAINT: u8 = 2;
    /// The program is gone; the payload is the session as `get` describes it. The last frame.
    pub const ENDED: u8 = 3;
    /// `cols: u16, rows: u16, length: u32`, little-endian: the size the next `REPAINT` was made at, and how many
    /// bytes it has together with the `OUTPUT` frames that carry the rest of it. Only for a client that asked for
    /// `history`, so that it can build the terminal out of sight and knows where the live output begins.
    pub const PICTURE: u8 = 4;
    /// `cols: u16, rows: u16, whose: u8`, little-endian: the size the session has now, and whether it is that of its window
    /// (0), borrowed by another client (1) or by this one (2). Before each `PICTURE`. One comes also when another client has
    /// changed the size, as what follows is drawn for that.
    pub const SIZE: u8 = 5;
    /// `cols: u16, rows: u16`, little-endian: from here on the output is of a terminal of this size, which this client asked
    /// for itself. No picture follows. Only for a client that asked for `history`.
    pub const RESIZED: u8 = 6;
}

/// Frame kinds, attached client to daemon. Closing the connection detaches.
pub mod from_client {
    /// Bytes a person typed.
    pub const INPUT: u8 = 1;
    /// `cols: u16, rows: u16`, little-endian. From a guest it borrows the size, and 0, 0 returns it.
    pub const RESIZE: u8 = 2;
    /// `cols: u16, rows: u16, width: u16, height: u16`, the last two of one cell in pixels, 0 if not known. A client sends
    /// a `RESIZE` with the same `cols` and `rows` after it, for a daemon that does not know this frame.
    pub const RESIZE_PIXELS: u8 = 3;
    /// Paint everything again. A client that let output go by, because it could not keep up, goes on from there.
    pub const REPAINT: u8 = 4;
    /// A person went to this session in the client's window. A size that was lent is returned, as when they type there.
    pub const HERE: u8 = 5;
}

/// Input a keeper holds before it stops reading its socket, and with it signals. The daemon never sends it so much.
pub const INPUT_ROOM: usize = 16 << 20;
pub const TAKEN_STEP: usize = 32 << 10;

pub const FRAME_HEADER: usize = 5;
/// No frame is larger than this; a header that claims more is a protocol error, not an allocation.
pub const FRAME_MAX: usize = 1 << 20;

pub fn frame(kind: u8, payload: &[u8], out: &mut Vec<u8>) {
    debug_assert!(payload.len() <= FRAME_MAX);
    out.put(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
}

pub enum Parsed<'a> {
    /// A whole frame and how many bytes of the buffer it used.
    Frame {
        kind: u8,
        payload: &'a [u8],
        used: usize,
    },
    NeedMore,
    TooLarge,
}

pub fn parse(buf: &[u8]) -> Parsed<'_> {
    if buf.len() < FRAME_HEADER {
        return Parsed::NeedMore;
    }
    let len = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    if len > FRAME_MAX {
        return Parsed::TooLarge;
    }
    match buf.get(FRAME_HEADER..FRAME_HEADER + len) {
        Some(payload) => Parsed::Frame {
            kind: buf[0],
            payload,
            used: FRAME_HEADER + len,
        },
        None => Parsed::NeedMore,
    }
}

/// What a frame from the daemon asks of a keeper.
pub enum Order<'a> {
    Input(&'a [u8]),
    /// Columns and rows, and with `RESIZE_PIXELS` also the width and height.
    Size {
        cells: (u16, u16),
        pixels: Option<(u16, u16)>,
    },
    Signal(i32),
}

/// `None` for a frame that this keeper doesn't know, as a newer daemon may send one.
pub fn order(kind: u8, payload: &[u8]) -> Option<Order<'_>> {
    if kind == to_keeper::INPUT {
        return Some(Order::Input(payload));
    }
    if kind == to_keeper::RESIZE && payload.len() == 4 {
        return Some(Order::Size {
            cells: (two(payload, 0), two(payload, 2)),
            pixels: None,
        });
    }
    if kind == to_keeper::RESIZE_PIXELS && payload.len() == 8 {
        return Some(Order::Size {
            cells: (two(payload, 0), two(payload, 2)),
            pixels: Some((two(payload, 4), two(payload, 6))),
        });
    }
    if kind == to_keeper::SIGNAL && payload.len() == 4 {
        let signal = [payload[0], payload[1], payload[2], payload[3]];
        return Some(Order::Signal(i32::from_le_bytes(signal)));
    }
    None
}

fn two(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// The frames that tell a keeper a size of the terminal. The one in pixels comes first, see `RESIZE_PIXELS`.
pub fn sizes(cells: (u16, u16), pixels: Option<(u16, u16)>) -> Vec<u8> {
    let mut framed = Vec::new();
    let ([a, b], [c, d]) = (cells.0.to_le_bytes(), cells.1.to_le_bytes());
    if let Some((width, height)) = pixels {
        let ([e, f], [g, h]) = (width.to_le_bytes(), height.to_le_bytes());
        let size = [a, b, c, d, e, f, g, h];
        frame(to_keeper::RESIZE_PIXELS, &size, &mut framed);
    }
    frame(to_keeper::RESIZE, &[a, b, c, d], &mut framed);
    framed
}

/// The number in a `HOLDS` or `TAKEN`.
pub fn count(payload: &[u8]) -> Option<usize> {
    let bytes = payload.first_chunk::<4>()?;
    Some(u32::from_le_bytes(*bytes) as usize)
}

/// Everything a keeper needs to become a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// Where the keeper listens for the daemon.
    pub socket: PathBuf,
    /// The ring's shared-memory name, or its file path when `ring_is_file`.
    pub ring: OsString,
    pub ring_is_file: bool,
    pub ring_bytes: u64,
    pub checkpoint_bytes: u64,
    pub cols: u16,
    pub rows: u16,
    pub cwd: PathBuf,
    pub argv: Vec<OsString>,
    /// The program's whole environment on the way to a keeper. In the record of a session only what `KEPT` names.
    pub env: Vec<OsString>,
}

/// The variables that a session's record keeps: where the program has its own files, for a caller that looks something up
/// there when the program is gone. Their values are paths. Nothing that can be a secret belongs here.
const KEPT: [&str; 2] = ["HOME", "CLAUDE_CONFIG_DIR"];

impl Spec {
    /// Drops the environment, but for what `KEPT` names. Whether there was something to drop.
    pub fn forget_environment(&mut self) -> bool {
        let before = self.env.len();
        lists::keep(&mut self.env, |pair| is_kept(pair.as_os_str().as_bytes()));
        self.env.len() < before
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![SPEC_VERSION, u8::from(self.ring_is_file)];
        out.extend_from_slice(&self.ring_bytes.to_le_bytes());
        out.extend_from_slice(&self.checkpoint_bytes.to_le_bytes());
        out.extend_from_slice(&self.cols.to_le_bytes());
        out.extend_from_slice(&self.rows.to_le_bytes());
        put_block(self.socket.as_path().as_os_str().as_bytes(), &mut out);
        put_block(self.ring.as_os_str().as_bytes(), &mut out);
        put_block(self.cwd.as_path().as_os_str().as_bytes(), &mut out);
        put_list(&self.argv, &mut out);
        put_list(&self.env, &mut out);
        out
    }

    /// The spec that comes from `from`, or `None` if what came until its end isn't one. It returns with the last byte of
    /// the spec and waits for no end: macOS now and then doesn't wake a reader of a unix socket for a `shutdown` that
    /// follows the last bytes closely, and the keeper then slept forever, with the daemon waiting for its verdict.
    pub fn read_from(from: &mut impl Read) -> io::Result<Option<Spec>> {
        let mut raw = Vec::new();
        let mut some = [0; 16 << 10];
        loop {
            match from.read(&mut some) {
                Ok(0) => return Ok(None),
                Ok(n) => raw.extend_from_slice(&some[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
            // No beginning of a spec is one itself.
            if let Some(spec) = Spec::decode(&raw) {
                return Ok(Some(spec));
            }
        }
    }

    pub fn decode(buf: &[u8]) -> Option<Spec> {
        let mut rest = Rest { bytes: buf };
        let [version, ring_is_file] = rest.array::<2>()?;
        if version != SPEC_VERSION {
            return None;
        }
        let ring_bytes = u64::from_le_bytes(rest.array::<8>()?);
        let checkpoint_bytes = u64::from_le_bytes(rest.array::<8>()?);
        let cols = u16::from_le_bytes(rest.array::<2>()?);
        let rows = u16::from_le_bytes(rest.array::<2>()?);
        let socket = PathBuf::from(OsString::from_vec(rest.block()?.to_vec()));
        let ring = OsString::from_vec(rest.block()?.to_vec());
        let cwd = PathBuf::from(OsString::from_vec(rest.block()?.to_vec()));
        let argv = rest.list()?;
        let env = rest.list()?;
        Some(Spec {
            socket,
            ring,
            ring_is_file: ring_is_file != 0,
            ring_bytes,
            checkpoint_bytes,
            cols,
            rows,
            cwd,
            argv,
            env,
        })
    }
}

/// Whether `KEPT` names the variable of `pair`, which is `NAME=value`.
fn is_kept(pair: &[u8]) -> bool {
    let mut end = 0;
    while end < pair.len() && pair[end] != b'=' {
        end += 1;
    }
    for kept in &KEPT {
        if pair[..end] == *kept.as_bytes() {
            return true;
        }
    }
    false
}

/// Bytes with their length before them.
fn put_block(bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// The number of items, with its length before it as [`put_block`] writes it, and the items.
fn put_list(items: &[OsString], out: &mut Vec<u8>) {
    put_block(&(items.len() as u32).to_le_bytes(), out);
    for item in items {
        put_block(item.as_os_str().as_bytes(), out);
    }
}

/// What is left to read of a spec.
struct Rest<'a> {
    bytes: &'a [u8],
}

impl<'a> Rest<'a> {
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (front, rest) = self.bytes.split_first_chunk::<N>()?;
        self.bytes = rest;
        Some(*front)
    }

    /// What [`put`] wrote.
    fn block(&mut self) -> Option<&'a [u8]> {
        let len = u32::from_le_bytes(self.array::<4>()?) as usize;
        let (front, rest) = self.bytes.split_at_checked(len)?;
        self.bytes = rest;
        Some(front)
    }

    /// What [`put_list`] wrote.
    fn list(&mut self) -> Option<Vec<OsString>> {
        let count = <[u8; 4]>::try_from(self.block()?).ok()?;
        let count = u32::from_le_bytes(count) as usize;
        // Every item costs at least its four-byte length; a count beyond that is a lie.
        if count > self.bytes.len() / 4 {
            return None;
        }
        let mut items = Vec::new();
        for _ in 0..count {
            items.put(OsString::from_vec(self.block()?.to_vec()));
        }
        Some(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            socket: "/run/x/keeper.sock".into(),
            ring: "tarae.0123456789ab".into(),
            ring_is_file: false,
            ring_bytes: 1 << 23,
            checkpoint_bytes: 1 << 19,
            cols: 120,
            rows: 40,
            cwd: "/work dir/é".into(),
            argv: vec![
                "claude".into(),
                "--flag=a b".into(),
                OsString::from_vec(vec![0xff, 0xfe]),
            ],
            env: vec!["PATH=/bin".into(), "EMPTY=".into()],
        }
    }

    #[test]
    fn only_the_two_names_stay_of_an_environment() {
        let pairs = [
            "HOME=/home/x",
            "CLAUDE_CONFIG_DIR=/c=d",
            "HOME",
            "HOME=",
            "HOM=x",
            "HOMER=x",
            "home=x",
            " HOME=x",
            "=HOME",
            "",
            "=",
            "TOKEN=HOME",
            "TOKEN=HOME=x",
            "CLAUDE_CONFIG_DI=x",
            "CLAUDE_CONFIG_DIR2=x",
        ];
        let mut spec = Spec {
            env: pairs.iter().map(Into::into).collect(),
            ..spec()
        };
        spec.env.push(OsString::from_vec(b"HOME\xff=x".to_vec()));
        spec.env.push(OsString::from_vec(b"HOME=\xff".to_vec()));
        assert!(spec.forget_environment());
        let mut stay: Vec<OsString> = ["HOME=/home/x", "CLAUDE_CONFIG_DIR=/c=d", "HOME", "HOME="]
            .map(Into::into)
            .into();
        stay.push(OsString::from_vec(b"HOME=\xff".to_vec()));
        assert_eq!(spec.env, stay);
        assert!(!spec.forget_environment());
    }

    #[test]
    fn a_spec_survives_the_trip() {
        assert_eq!(Spec::decode(&spec().encode()), Some(spec()));
    }

    #[test]
    fn a_cut_or_lying_spec_is_refused_not_trusted() {
        let whole = spec().encode();
        for len in 0..whole.len() {
            assert_eq!(
                Spec::decode(&whole[..len]),
                None,
                "accepted {len} of {} bytes",
                whole.len()
            );
        }
        let mut lying = whole.clone();
        let argv_count = whole.len()
            - spec().argv.iter().map(|a| a.len() + 4).sum::<usize>()
            - spec().env.iter().map(|a| a.len() + 4).sum::<usize>()
            - 8
            - 4;
        lying[argv_count..argv_count + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Spec::decode(&lying), None);
    }

    /// Gives what it has in parts of `part` bytes, and fails whoever asks for more than that.
    struct Parts<'a> {
        left: &'a [u8],
        part: usize,
        ends: bool,
    }

    impl Read for Parts<'_> {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            assert!(self.ends || !self.left.is_empty(), "waits for an end");
            let n = self.part.min(self.left.len()).min(to.len());
            let (front, rest) = self.left.split_at(n);
            to[..n].copy_from_slice(front);
            self.left = rest;
            Ok(n)
        }
    }

    #[test]
    fn a_spec_is_read_without_waiting_for_an_end() {
        let mut large = spec();
        large
            .env
            .put(OsString::from("A=".to_owned() + &"x".repeat(40_000)));
        for (spec, part) in [(spec(), 1), (spec(), 1 << 20), (large, 8192)] {
            let whole = spec.encode();
            let mut from = Parts {
                left: &whole,
                part,
                ends: false,
            };
            assert_eq!(Spec::read_from(&mut from).unwrap(), Some(spec));
        }
        let whole = spec().encode();
        let mut cut = Parts {
            left: &whole[..whole.len() - 1],
            part: 100,
            ends: true,
        };
        assert_eq!(Spec::read_from(&mut cut).unwrap(), None);
    }

    #[test]
    fn frames_parse_one_at_a_time_from_a_stream() {
        let mut stream = Vec::new();
        frame(to_keeper::INPUT, b"hello", &mut stream);
        frame(to_daemon::WAKE, b"", &mut stream);
        let Parsed::Frame {
            kind,
            payload,
            used,
        } = parse(&stream)
        else {
            panic!("first")
        };
        assert_eq!((kind, payload), (to_keeper::INPUT, &b"hello"[..]));
        let Parsed::Frame {
            kind,
            payload,
            used: second,
        } = parse(&stream[used..])
        else {
            panic!("second")
        };
        assert_eq!(
            (kind, payload, used + second),
            (to_daemon::WAKE, &b""[..], stream.len())
        );
        assert!(matches!(parse(&stream[..used - 1]), Parsed::NeedMore));
        assert!(matches!(
            parse(&[1, 0xff, 0xff, 0xff, 0x7f]),
            Parsed::TooLarge
        ));
    }
}
