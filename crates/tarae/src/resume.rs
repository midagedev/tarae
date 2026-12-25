//! What brings a program back, as the program itself says it: OSC 7577, the Program Resume Protocol, rev 0.6.
//!
//! Anything that is shown on a terminal can contain such a report: a file, a log, what another machine sends. So each
//! ends with a hash over itself and a token that only the session's program was given. What doesn't fit the token or the
//! clock is ignored as if it weren't there. Nothing here runs a command; whoever does that decides about it.

use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use tarae_vt::lists::{self, Grow};

use crate::json::{self, Value, json};
use crate::sys::{c, proc};

/// What the token is called in the program's environment.
pub const VARIABLE: &str = "OSC7577_TOKEN=";
/// The command, in the session's directory, while there is one.
const FILE: &str = "resume";

/// The protocol asks for 2048 bytes and 64 arguments at least. A longer report with the right hash is refused, one that is
/// too long for the tokenizer is never seen.
const MAX_BODY: usize = 8192;
const MAX_ARGUMENTS: usize = 256;
/// How far a report's time may be from this clock, in seconds.
const WINDOW: u64 = 60;
/// Reports that wait for the keeper to tell the token, after a daemon's restart.
const MAX_EARLY: usize = 8;
/// Programs whose last report is remembered, so that no older one follows it.
const MAX_LAST: usize = 32;

/// A new token for a session. `None` for root, whose programs nobody should bring back without being asked, and without
/// random numbers: then the program isn't told that it can report.
pub fn new_token() -> Option<String> {
    if is_root() {
        return None;
    }
    let mut bytes = [0u8; 16];
    random(&mut bytes)?;
    Some(hex(&bytes))
}

#[cfg(not(feature = "windows"))]
fn is_root() -> bool {
    // SAFETY: getuid has no preconditions.
    unsafe { c::getuid() == 0 }
}

#[cfg(not(feature = "windows"))]
fn random(bytes: &mut [u8]) -> Option<()> {
    let mut random = std::fs::File::open("/dev/urandom").ok()?;
    random.read_exact(bytes).ok()
}

#[cfg(feature = "windows")]
use crate::sys::user::is_administrator as is_root;

#[cfg(feature = "windows")]
fn random(bytes: &mut [u8]) -> Option<()> {
    crate::sys::user::random(bytes).then_some(())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.put(hex_digit(byte >> 4));
        out.put(hex_digit(byte & 15));
    }
    out
}

fn hex_digit(four: u8) -> char {
    char::from(if four < 10 {
        b'0' + four
    } else {
        b'a' + four - 10
    })
}

// ---- Reading a report

/// A report that has the right hash and time.
#[derive(Debug, PartialEq, Eq)]
struct Report {
    /// The process that the command brings back.
    pid: i32,
    time: u64,
    says: Says,
}

#[derive(Debug, PartialEq, Eq)]
enum Says {
    Resume {
        argv: Vec<String>,
        cwd: Option<String>,
    },
    Clear,
    /// It breaks a rule. What the program said before no longer holds either.
    Wrong,
}

/// Reads the body of one `OSC 7577 ; body ST`. `None` for one that is to be ignored.
fn read(body: &[u8], token: &[u8], now: u64) -> Option<Report> {
    let (front, mac) = split_mac(body)?;
    let mut signed = front.to_vec();
    signed.put(b':');
    signed.extend_from_slice(token);
    if hex(&sha256(signed)).as_bytes() != mac {
        return None;
    }
    let time = number(value_of(front, b"time")?)?;
    if time.abs_diff(now) > WINDOW {
        return None;
    }
    // Without one process that it is about there is nothing to change.
    let pid = i32::try_from(number(value_of(front, b"pid")?)?).ok()?;
    if pairs(front)
        .iter()
        .filter(|(key, _)| *key == b"pid")
        .count()
        != 1
    {
        return None;
    }
    let says = if body.len() > MAX_BODY {
        Says::Wrong
    } else {
        says(front).unwrap_or(Says::Wrong)
    };
    Some(Report { pid, time, says })
}

/// What comes before the final `:mac=`, and the hash after it.
fn split_mac(body: &[u8]) -> Option<(&[u8], &[u8])> {
    let (rest, mac) = body.split_last_chunk::<64>()?;
    match rest {
        [front @ .., b':', b'm', b'a', b'c', b'='] => Some((front, mac)),
        _ => None,
    }
}

/// The pairs, each cut at its first `=`. One without that has an empty key, which no rule allows.
fn pairs(front: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut pairs = Vec::new();
    for pair in front.split(|byte| *byte == b':') {
        pairs.put(match pair.iter().position(|byte| *byte == b'=') {
            Some(at) => (&pair[..at], &pair[at + 1..]),
            None => (&[][..], pair),
        });
    }
    pairs
}

fn value_of<'a>(front: &'a [u8], wanted: &[u8]) -> Option<&'a [u8]> {
    for (key, value) in pairs(front) {
        if key == wanted {
            return Some(value);
        }
    }
    None
}

/// `[1-9][0-9]*`, if it isn't too large.
fn number(digits: &[u8]) -> Option<u64> {
    if matches!(digits, [] | [b'0', ..]) {
        return None;
    }
    let mut value = 0u64;
    for digit in digits {
        if !digit.is_ascii_digit() {
            return None;
        }
        value = value
            .checked_mul(10)?
            .checked_add(u64::from(*digit - b'0'))?;
    }
    Some(value)
}

fn is_key(key: &[u8]) -> bool {
    !key.is_empty() && key.iter().all(u8::is_ascii_lowercase)
}

fn is_value_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
}

/// What a report says that keeps to all rules.
fn says(front: &[u8]) -> Option<Says> {
    let mut seen: Vec<&[u8]> = Vec::new();
    let (mut argv, mut cwd, mut clear) = (None, None, false);
    for (key, value) in pairs(front) {
        if !is_key(key) || !value.iter().all(|byte| is_value_byte(*byte)) || seen.contains(&key) {
            return None;
        }
        seen.put(key);
        match key {
            b"pid" | b"time" => {
                number(value)?;
            }
            b"argv" => argv = Some(command(value)?),
            b"cwd" => cwd = Some(text(value).filter(|path| path.starts_with('/'))?),
            b"clear" if value == b"1" => clear = true,
            b"clear" | b"mac" => return None,
            b"need" if !value.split(|byte| *byte == b',').all(is_known) => return None,
            _ => {}
        }
    }
    match (argv, clear) {
        (Some(argv), false) => Some(Says::Resume { argv, cwd }),
        (None, true) => Some(Says::Clear),
        _ => None,
    }
}

/// A key that means something here.
fn is_known(key: &[u8]) -> bool {
    matches!(
        key,
        b"pid" | b"time" | b"mac" | b"argv" | b"cwd" | b"clear" | b"need"
    )
}

fn command(value: &[u8]) -> Option<Vec<String>> {
    let mut argv = Vec::new();
    for element in value.split(|byte| *byte == b',') {
        if argv.len() == MAX_ARGUMENTS {
            return None;
        }
        argv.put(text(element)?);
    }
    let program = argv.first()?;
    let is_name = !program.is_empty() && !program.starts_with('-') && !program.contains('/');
    (is_name || program.starts_with('/')).then_some(argv)
}

/// Base64 of text without control characters.
fn text(value: &[u8]) -> Option<String> {
    let text = String::from_utf8(base64(value)?).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

/// The standard alphabet. Padding may be left out, and is right if it is there.
fn base64(value: &[u8]) -> Option<Vec<u8>> {
    let data = match value {
        [data @ .., b'=', b'='] | [data @ .., b'='] if value.len().is_multiple_of(4) => data,
        _ => value,
    };
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 3);
    for part in data.chunks(4) {
        let mut bits = 0u32;
        for at in 0..4 {
            bits = bits << 6 | part.get(at).map_or(Some(0), |byte| six(*byte))?;
        }
        out.extend_from_slice(&bits.to_be_bytes()[1..]);
    }
    // The last part may stand for one or two bytes only.
    out.truncate(data.len() / 4 * 3 + data.len() % 4 * 3 / 4);
    Some(out)
}

fn six(byte: u8) -> Option<u32> {
    Some(u32::from(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    }))
}

const ROUNDS: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

fn sha256(mut message: Vec<u8>) -> [u8; 32] {
    pad(&mut message);
    let mut state = [
        0x6a09_e667u32,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    for block in message.chunks_exact(64) {
        add_block(&mut state, block);
    }
    let mut out = [0; 32];
    let mut at = 0;
    while at < 32 {
        out[at] = state[at / 4].to_be_bytes()[at % 4];
        at += 1;
    }
    out
}

/// Fills up the last block, with the message's length in bits at its end.
fn pad(message: &mut Vec<u8>) {
    let bits = (message.len() as u64).wrapping_mul(8);
    message.put(0x80);
    while message.len() % 64 != 56 {
        message.put(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
}

fn words_of(block: &[u8]) -> [u32; 16] {
    let mut words = [0; 16];
    let mut at = 0;
    while at < 16 {
        let four = [
            block[at * 4],
            block[at * 4 + 1],
            block[at * 4 + 2],
            block[at * 4 + 3],
        ];
        words[at] = u32::from_be_bytes(four);
        at += 1;
    }
    words
}

/// What the hash is after one more block of 64 bytes.
fn add_block(state: &mut [u32; 8], block: &[u8]) {
    // The next sixteen words of the schedule: number `n` is at `n % 16`.
    let mut words = words_of(block);
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    let mut round = 0;
    while round < 64 {
        let at = round % 16;
        let word = words[at];
        let one = h
            .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
            .wrapping_add((e & f) ^ (!e & g))
            .wrapping_add(ROUNDS[round])
            .wrapping_add(word);
        let two = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22))
            .wrapping_add((a & b) ^ (a & c) ^ (b & c));
        (h, g, f, e) = (g, f, e, d.wrapping_add(one));
        (d, c, b, a) = (c, b, a, one.wrapping_add(two));
        let (near, far) = (words[(at + 1) % 16], words[(at + 14) % 16]);
        words[at] = word
            .wrapping_add(near.rotate_right(7) ^ near.rotate_right(18) ^ (near >> 3))
            .wrapping_add(words[(at + 9) % 16])
            .wrapping_add(far.rotate_right(17) ^ far.rotate_right(19) ^ (far >> 10));
        round += 1;
    }
    *state = [
        state[0].wrapping_add(a),
        state[1].wrapping_add(b),
        state[2].wrapping_add(c),
        state[3].wrapping_add(d),
        state[4].wrapping_add(e),
        state[5].wrapping_add(f),
        state[6].wrapping_add(g),
        state[7].wrapping_add(h),
    ];
}

// ---- What is kept of them

/// The command that is kept for a session: one, of the program nearest to the session's own.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Kept {
    argv: Vec<String>,
    cwd: Option<String>,
    time: u64,
    pid: i32,
    /// Tells that process from a later one with its number. 0 for one that had ended.
    started: u64,
}

pub struct Resume {
    dir: PathBuf,
    /// `None` while the keeper hasn't told it, and for good if it is from before there was one.
    token: Option<Vec<u8>>,
    /// What came meanwhile, and when.
    early: Vec<(u64, Vec<u8>)>,
    /// The time of each process's last report.
    last: Vec<(i32, u64)>,
    kept: Option<Kept>,
    /// The process that it would bring back is gone, and somebody waits to see whether the session goes on.
    leaving: bool,
}

impl Resume {
    /// For the session in `dir`, with what an earlier daemon kept there.
    pub fn open(dir: PathBuf, token: Option<String>) -> Resume {
        let kept = std::fs::read_to_string(dir.join(FILE))
            .ok()
            .and_then(|text| Kept::read(&json::parse(&text).ok()?));
        Resume {
            dir,
            token: token.map(String::into_bytes),
            early: Vec::new(),
            last: Vec::new(),
            kept,
            leaving: false,
        }
    }

    /// The keeper says what the program's token is.
    pub fn learn(&mut self, token: Vec<u8>, program: Option<i32>) {
        self.token = Some(token);
        for (now, body) in std::mem::take(&mut self.early) {
            self.judge(&body, now, program);
        }
    }

    /// Takes a report that the program has just written. `program` is the session's own.
    pub fn hear(&mut self, body: Vec<u8>, program: Option<i32>) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        if self.token.is_some() {
            self.judge(&body, now, program);
        } else if self.early.len() < MAX_EARLY {
            self.early.put((now, body));
        }
    }

    fn judge(&mut self, body: &[u8], now: u64, program: Option<i32>) {
        let Some(report) = self.token.as_ref().and_then(|it| read(body, it, now)) else {
            return;
        };
        let pid = report.pid;
        if self
            .last
            .iter()
            .any(|(it, time)| *it == pid && report.time < *time)
        {
            return;
        }
        lists::keep(&mut self.last, |(it, _)| *it != pid);
        if self.last.len() == MAX_LAST {
            self.last.remove(0);
        }
        self.last.put((pid, report.time));

        let own = self.kept.as_ref().is_some_and(|kept| kept.pid == pid);
        let started = proc::stamp(pid);
        // The session's own program may have ended meanwhile, and with it the session.
        let is_here = program == Some(pid)
            || (started.is_some() && program.is_some_and(|program| proc::is_below(pid, program)));
        match report.says {
            Says::Resume { argv, cwd } if is_here => {
                // What a program started is for that program to bring back.
                let above = self.kept.as_ref().filter(|kept| !own && kept.is_alive());
                if above.is_some_and(|kept| proc::is_below(pid, kept.pid)) {
                    return;
                }
                self.keep(Some(Kept {
                    argv,
                    cwd,
                    time: report.time,
                    pid,
                    started: started.unwrap_or(0),
                }));
            }
            _ if own => self.keep(None),
            _ => {}
        }
    }

    /// Whether the command's process is gone though the session goes on, as far as is known. Says so once: whoever asked then
    /// waits a moment and calls [`Resume::left`], as at a shutdown a program can end just before its terminal does.
    pub fn is_leaving(&mut self, program: Option<i32>) -> bool {
        let gone = |kept: &Kept| program != Some(kept.pid) && !kept.is_alive();
        if self.leaving || !self.kept.as_ref().is_some_and(gone) {
            return false;
        }
        self.leaving = true;
        true
    }

    /// The moment is over.
    pub fn left(&mut self, session_goes_on: bool) {
        self.leaving = false;
        if session_goes_on && self.kept.as_ref().is_some_and(|kept| !kept.is_alive()) {
            self.keep(None);
        }
    }

    /// In the file first: the daemon can end at any moment.
    fn keep(&mut self, kept: Option<Kept>) {
        let path = self.dir.join(FILE);
        let written = match &kept {
            Some(kept) => self.write(&kept.value().to_string()),
            None => Ok(()),
        };
        // An older command in the place of one that couldn't be written would be the wrong one.
        if kept.is_none() || written.is_err() {
            let _ = std::fs::remove_file(path);
        }
        self.kept = kept;
    }

    fn write(&self, text: &str) -> io::Result<()> {
        let new = self.dir.join("resume.new");
        let _ = std::fs::remove_file(&new);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(text.as_bytes())?;
        std::fs::rename(new, self.dir.join(FILE))
    }

    /// For a caller: the command, its folder and when it was said, in seconds since 1970. `Null` if there is none.
    pub fn told(&self) -> Value {
        self.kept.as_ref().map_or(
            Value::Null,
            |kept| json!({"argv": kept.argv.clone(), "cwd": kept.cwd.as_ref(), "time": kept.time}),
        )
    }
}

impl Kept {
    fn is_alive(&self) -> bool {
        proc::stamp(self.pid).is_some_and(|started| started == self.started)
    }

    fn value(&self) -> Value {
        json!({
            "argv": self.argv.clone(), "cwd": self.cwd.as_ref(), "time": self.time,
            "pid": self.pid, "started": self.started,
        })
    }

    fn read(it: &Value) -> Option<Kept> {
        let number = |key: &str| it.get(key).and_then(Value::as_u64);
        let argv = it.get("argv").and_then(Value::as_array)?;
        Some(Kept {
            argv: argv
                .iter()
                .map(|word| word.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()?,
            cwd: it.get("cwd").and_then(Value::as_str).map(str::to_owned),
            time: number("time")?,
            pid: i32::try_from(number("pid")?).ok()?,
            started: number("started")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The protocol's own examples were made with it.
    const EXAMPLE: &[u8] = b"dummy-token-replace-me";
    const THEN: u64 = 1_795_543_200;

    fn sign(front: &str) -> Vec<u8> {
        let mac = hex(&sha256([front.as_bytes(), b":", EXAMPLE].concat()));
        format!("{front}:mac={mac}").into_bytes()
    }

    fn encode(text: &str) -> String {
        const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for part in text.as_bytes().chunks(3) {
            let at = |i: usize| u32::from(part.get(i).copied().unwrap_or(0));
            let bits = at(0) << 16 | at(1) << 8 | at(2);
            for i in 0..=part.len() {
                out.push(char::from(LETTERS[(bits >> (18 - 6 * i)) as usize & 63]));
            }
        }
        out
    }

    fn says(front: &str) -> Option<Says> {
        read(&sign(front), EXAMPLE, THEN).map(|report| report.says)
    }

    #[test]
    fn the_examples_of_the_protocol_are_read_as_it_says() {
        let of = |body: &str| read(body.as_bytes(), EXAMPLE, THEN + 60).unwrap();
        let resume = |argv: &[&str], cwd: Option<&str>| Says::Resume {
            argv: argv.iter().map(|it| (*it).to_owned()).collect(),
            cwd: cwd.map(str::to_owned),
        };
        let nvim = of(
            "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b",
        );
        assert_eq!((nvim.pid, nvim.time), (74877, THEN));
        let file = "/home/user/.local/state/nvim/sessions/8f2c1d.vim";
        assert_eq!(nvim.says, resume(&["nvim", "-S", file], None));
        let clear = of(
            "pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93",
        );
        assert_eq!(clear.says, Says::Clear);
        let lazygit = of(
            "pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1",
        );
        let folder = Some("/home/user/src/project");
        assert_eq!(lazygit.says, resume(&["lazygit"], folder));
        let wrapped = of(
            "pid=90412:time=1795543200:argv=cmVzdW1lLXdyYXA=,c3No,ZGV2Ym94:mac=e76149d0ba54a83570ffab0583867dacdfa23928ba9d18604f0badea88b62b65",
        );
        assert_eq!(
            wrapped.says,
            resume(&["resume-wrap", "ssh", "devbox"], None)
        );
    }

    #[test]
    fn a_report_that_does_not_fit_the_token_or_the_clock_is_as_if_it_were_not_there() {
        let front = format!("pid=7:time={THEN}:argv=bnZpbQ");
        let good = sign(&front);
        assert!(read(&good, EXAMPLE, THEN).is_some());
        assert!(read(&good, b"dummy-token-replace-mf", THEN).is_none());
        assert!(read(&good, b"", THEN).is_none());
        // Whatever one byte becomes, and wherever it ends early.
        for at in 0..good.len() {
            let mut other = good.clone();
            other[at] ^= 1;
            assert!(read(&other, EXAMPLE, THEN).is_none(), "byte {at}");
            assert!(read(&good[..at], EXAMPLE, THEN).is_none());
        }
        for body in ["?", "", ":mac=", front.as_str()] {
            assert!(read(body.as_bytes(), EXAMPLE, THEN).is_none());
        }
        let upper = String::from_utf8(good.clone()).unwrap();
        let (_, mac) = upper.split_once("mac=").unwrap();
        let upper = upper.replace(mac, &mac.to_uppercase());
        assert!(read(upper.as_bytes(), EXAMPLE, THEN).is_none());

        let at = |now: u64| read(&good, EXAMPLE, now).is_some();
        assert!(at(THEN + 60) && at(THEN - 60) && !at(THEN + 61) && !at(THEN - 61));
        for front in [
            "pid=7:argv=bnZpbQ",
            "pid=7:time=0:argv=bnZpbQ",
            "pid=7:time=99999999999999999999999:argv=bnZpbQ",
            &format!("time={THEN}:argv=bnZpbQ"),
            &format!("pid=07:time={THEN}:clear=1"),
            &format!("pid=4294967297:time={THEN}:clear=1"),
            &format!("pid=7:pid=8:time={THEN}:clear=1"),
        ] {
            assert_eq!(says(front), None, "{front}");
        }
    }

    #[test]
    fn a_report_that_breaks_a_rule_is_refused_as_a_whole() {
        let wrong = |rest: &str| says(&format!("pid=7:time={THEN}:{rest}")) == Some(Says::Wrong);
        let argv = |words: &[&str]| {
            let words: Vec<String> = words.iter().map(|it| encode(it)).collect();
            format!("argv={}", words.join(","))
        };
        for rest in [
            "argv=Li9ydW4uc2g=",
            "argv=bnZpbQ==:clear=1",
            "argv=bnZpbQ==:cwd=cHJvamVjdA==",
            "argv=bnZpbQ==:need=later",
            "argv=bnZpbQ==:need=",
            "argv=",
            "argv=bnZpbQ=",
            "argv=bnZpbQ===",
            "argv=bnZpb",
            "argv=bn=pbQ",
            "argv=bnZpbQ:argv=bnZpbQ",
            "argv=bnZpbQ:x",
            "argv=bnZpbQ:X=1",
            "argv=bnZpbQ:x=a b",
            "argv=bnZpbQ:",
            "argv=/w",
            "clear=0",
            "x=1",
        ] {
            assert!(wrong(rest), "{rest}");
        }
        for words in [
            &["-S"][..],
            &["a/b"],
            &["", "a"],
            &["a", "b\nc"],
            &["a", "\u{85}"],
        ] {
            assert!(wrong(&argv(words)), "{words:?}");
        }
        assert!(wrong(&argv(&["a"; MAX_ARGUMENTS + 1])));
        assert!(wrong(&format!("clear=1:x={}", "y".repeat(MAX_BODY))));

        // And these keep to them.
        for words in [
            &["a", ""][..],
            &["/a b/c", "$(reboot)", "\u{202e}한글"],
            &["a"; 64],
        ] {
            let Some(Says::Resume { argv, cwd: None }) = says(&format!(
                "pid=7:time={THEN}:later=1:need=argv,pid:{}",
                argv(words)
            )) else {
                panic!("{words:?}")
            };
            assert_eq!(argv, words);
        }
    }

    #[test]
    fn no_bytes_make_it_panic() {
        // Signed, or nothing but the hash would be looked at.
        let pieces: [&[u8]; 16] = [
            b"pid=",
            b"7",
            b"time=",
            b"1795543200",
            b"argv=",
            b"bnZpbQ==",
            b"cwd=",
            b"Lw",
            b":",
            b",",
            b"=",
            b"clear=1",
            b"need=",
            b"\xff\xfe",
            b"\0",
            b"0",
        ];
        let mut state = 1u64;
        let mut some = 0;
        for _ in 0..60_000 {
            let mut front = b"pid=7:time=1795543200:".to_vec();
            for _ in 0..state % 9 {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                front.extend_from_slice(pieces[(state >> 40) as usize % pieces.len()]);
            }
            state = state.wrapping_add(state >> 33);
            let mac = hex(&sha256([&front[..], b":", EXAMPLE].concat()));
            let body = [&front[..], b":mac=", mac.as_bytes()].concat();
            let says = read(&body, EXAMPLE, THEN).map(|report| report.says);
            some += u32::from(matches!(says, Some(Says::Resume { .. } | Says::Clear)));
        }
        assert!(some > 100, "only {some} meant something");
    }

    #[test]
    fn the_hash_is_the_right_one_for_every_length_of_the_last_block() {
        let of = |bytes: &[u8]| hex(&sha256(bytes.to_vec()));
        assert_eq!(
            of(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            of(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // The hash of the hashes of 0 to 129 times `a`.
        let all: String = (0..130).map(|n| of(&vec![b'a'; n])).collect();
        assert_eq!(
            of(all.as_bytes()),
            "c665ed20ef30f158e90c7e921d8182bc0943c4b087a82f64a18d417bcdfadce7"
        );
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let dir =
                std::env::temp_dir().join(format!("tarae-resume-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }

        fn open(&self) -> Resume {
            Resume::open(self.0.clone(), Some("dummy-token-replace-me".to_owned()))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn command_of(resume: &Resume) -> String {
        let told = resume.told();
        let words = told.get("argv").and_then(Value::as_array);
        let words = words.into_iter().flatten().filter_map(Value::as_str);
        words.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_last_word_of_the_program_counts_and_the_next_daemon_has_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new("last");
        let me = std::process::id() as i32;
        let mut resume = dir.open();
        let say = |resume: &mut Resume, at: u64, rest: &str| {
            let body = sign(&format!("pid={me}:time={}:{rest}", THEN + at));
            resume.judge(&body, THEN + 10, Some(me));
        };
        say(&mut resume, 5, &format!("argv={}", encode("one")));
        assert_eq!(command_of(&resume), "one");
        let mode = dir.0.join(FILE).metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(command_of(&dir.open()), "one");
        // Somebody shows a recording of what it said before.
        say(&mut resume, 4, &format!("argv={}", encode("older")));
        say(&mut resume, 4, "clear=1");
        assert_eq!(command_of(&resume), "one");
        say(&mut resume, 5, &format!("argv={}", encode("two")));
        assert_eq!(command_of(&resume), "two");
        say(&mut resume, 6, "argv=:x=1");
        assert_eq!(
            resume.told(),
            Value::Null,
            "what broke a rule left the old one"
        );
        say(&mut resume, 7, &format!("argv={}", encode("three")));
        say(&mut resume, 8, "clear=1");
        assert_eq!(resume.told(), Value::Null);
        assert!(!dir.0.join(FILE).exists());
        say(&mut resume, 7, &format!("argv={}", encode("three")));
        assert_eq!(resume.told(), Value::Null, "it came back after `clear`");
    }

    #[test]
    fn a_report_before_the_token_is_known_waits_for_it() {
        let dir = Dir::new("early");
        let me = std::process::id() as i32;
        let mut resume = Resume::open(dir.0.clone(), None);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let front = format!("pid={me}:time={}:argv={}", now.as_secs(), encode("one"));
        for _ in 0..MAX_EARLY - 1 {
            resume.hear(b"pid=1:mac=".to_vec(), Some(me));
        }
        resume.hear(sign(&front), Some(me));
        assert_eq!(resume.told(), Value::Null);
        resume.learn(EXAMPLE.to_vec(), Some(me));
        assert_eq!(command_of(&resume), "one");
    }

    #[test]
    fn only_programs_of_the_session_are_brought_back_and_the_topmost_first() {
        let dir = Dir::new("whose");
        let me = std::process::id() as i32;
        let mut below = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let child = below.id() as i32;
        let mut resume = dir.open();
        let mut at = 0;
        let mut say = |resume: &mut Resume, pid: i32, word: &str, program: i32| {
            at += 1;
            let front = format!("pid={pid}:time={}:argv={}", THEN + at, encode(word));
            resume.judge(&sign(&front), THEN, Some(program));
        };
        // Not a process above it, nor one that isn't there.
        say(&mut resume, me, "above", child);
        say(&mut resume, i32::MAX, "nobody", me);
        assert_eq!(resume.told(), Value::Null);
        say(&mut resume, child, "child", me);
        assert_eq!(command_of(&resume), "child");
        assert!(!resume.is_leaving(Some(me)));
        say(&mut resume, me, "parent", me);
        say(&mut resume, child, "child", me);
        assert_eq!(command_of(&resume), "parent");

        resume.keep(None);
        say(&mut resume, child, "child", me);
        below.kill().unwrap();
        below.wait().unwrap();
        // For the session's own program its end is that of the session, and nothing is to be waited for.
        assert!(!resume.is_leaving(Some(child)));
        assert!(resume.is_leaving(Some(me)) && !resume.is_leaving(Some(me)));
        resume.left(false);
        assert_eq!(command_of(&resume), "child");
        assert!(resume.is_leaving(Some(me)));
        resume.left(true);
        assert_eq!(resume.told(), Value::Null);
    }
}
