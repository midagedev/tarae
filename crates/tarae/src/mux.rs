//! Many connections over one line, such as the two pipes of an `ssh`: the frames, whose turn it is, and how much may be on
//! its way. No I/O: `bridge.rs` has the threads around it. `docs/design.md` says why it is made like this.
//!
//! A frame is its kind, the number of a connection and the length of what follows (`u8`, `u32`, `u32`, little-endian).
//! The other side is another machine, so nothing that it says is trusted: what breaks a rule ends the line.

use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar};

use crate::flow::{self, Flow};
use tarae_vt::lists::{self, Grow};

pub mod kind {
    /// A new connection. Only the near side opens them, each with a higher number than the one before.
    pub const OPEN: u8 = 1;
    pub const DATA: u8 = 2;
    /// `bytes: u32`: so much of the connection's data has been delivered since the last such frame.
    pub const ROOM: u8 = 3;
    /// No more data comes this way. The other way goes on.
    pub const END: u8 = 4;
    /// No more data comes this way, and none is taken any more. What came before still counts.
    pub const CLOSE: u8 = 5;
    /// `bytes: u32`: so much data of all connections has arrived, delivered or not, since the last such frame.
    pub const GOT: u8 = 6;
    /// To be answered with a `PONG`. Neither is about a connection.
    pub const PING: u8 = 7;
    pub const PONG: u8 = 8;
}

pub const HEADER: usize = 9;
/// The most that follows a header.
pub const PIECE: usize = 16 << 10;
/// How much data of one connection the other side keeps for a reader that is slow.
pub const ROOM: usize = 256 << 10;
/// How much data of all connections may be on its way at most. `Flow` says how much it is now.
pub const LINE: usize = flow::MOST;
/// A connection with no more than this to send goes before the others, and may still send when the line is full.
const SMALL: usize = 1 << 10;
const FOR_SMALL: usize = 64 << 10;
/// Of the pieces of those with much to send, so many in a row are for the one that a person typed in last.
const IN_A_ROW: u32 = 3;
/// For so long after a key the next one is thought to come soon, in µs.
const TYPES: u64 = 5_000_000;
/// Connections at a time.
pub const MOST: usize = 256;

pub fn frame(kind: u8, connection: u32, payload: &[u8], out: &mut Vec<u8>) {
    out.put(kind);
    out.extend_from_slice(&connection.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
}

pub enum Parsed<'a> {
    /// A whole frame, and how many bytes of the buffer it used.
    Frame {
        kind: u8,
        connection: u32,
        payload: &'a [u8],
        used: usize,
    },
    NeedMore,
    TooLarge,
}

pub fn parse(bytes: &[u8]) -> Parsed<'_> {
    let Some(head) = bytes.first_chunk::<HEADER>() else {
        return Parsed::NeedMore;
    };
    let len = u32::from_le_bytes([head[5], head[6], head[7], head[8]]) as usize;
    if len > PIECE {
        return Parsed::TooLarge;
    }
    match bytes.get(HEADER..HEADER + len) {
        Some(payload) => Parsed::Frame {
            kind: head[0],
            connection: u32::from_le_bytes([head[1], head[2], head[3], head[4]]),
            payload,
            used: HEADER + len,
        },
        None => Parsed::NeedMore,
    }
}

struct Connection {
    number: u32,
    /// Rung for its two threads when something here has changed.
    bell: Arc<Condvar>,
    /// Shut down when the connection goes, which ends the threads that wait for it.
    stream: Option<UnixStream>,

    /// `OPEN` is still to be sent.
    is_new: bool,
    /// Read here and not sent yet. Less than two pieces.
    out: Vec<u8>,
    /// How much the other side has room for.
    may_send: usize,
    /// Nothing comes after `out`, and whether that was sent, as an `END` or a `CLOSE`.
    out_over: bool,
    end_sent: bool,
    close_sent: bool,
    /// Nobody is there any more on this side, or on the other.
    is_gone: bool,
    is_deaf: bool,

    /// Arrived and not taken for delivery yet.
    into: Vec<u8>,
    /// How much the other side may still send.
    may_come: usize,
    /// Delivered, and not told yet.
    delivered: usize,
    into_over: bool,
    /// Which was the last to hear something: the higher, the later.
    heard: u64,
    /// The end was delivered too.
    into_done: bool,
}

impl Connection {
    fn close(&self) {
        if let Some(stream) = &self.stream {
            let _ = stream.shutdown(Shutdown::Both);
        }
        self.bell.notify_all();
    }

    fn has_end_to_say(&self) -> bool {
        // A `CLOSE` may still follow an `END`.
        let is_said = if self.is_gone {
            self.close_sent
        } else {
            self.end_sent
        };
        self.out_over && !is_said && !self.is_deaf && self.out.is_empty()
    }
}

/// What a connection has for the thread that delivers it.
pub enum Arrived {
    Bytes(Vec<u8>),
    Nothing,
    /// The other side sends no more. Said once everything before it was taken.
    End,
    Gone,
}

pub struct Mux {
    /// Whether the other side opens the connections.
    is_far: bool,
    all: Vec<Connection>,
    /// The highest number so far.
    last: u32,
    /// Which connection sent last of those with much to send, and of those with little.
    turns: [u32; 2],
    /// Whether the last of all had little.
    was_small: bool,
    /// How many of the last pieces were for the one that heard something last.
    in_a_row: u32,
    /// Data that the other side hasn't said it has, and how much of it there may be.
    flow: Flow,
    /// What `at` said, in µs.
    now: u64,
    /// How often one of the connections heard something.
    heard: u64,
    /// Which was the last to, and when.
    heard_last: Option<(u32, u64)>,
    /// How much data may still come, and how much has come and wasn't told.
    may_come: usize,
    arrived: usize,
    /// Whether the other side was ever told. It learns from the first time how often it will be.
    has_told: bool,
    /// Connections that the other side opened in vain, which it is still to hear.
    gone: Vec<u32>,
    ping: bool,
    pong: bool,
    is_over: bool,
}

const LINE_AND_SMALL: usize = LINE + FOR_SMALL;

impl Mux {
    pub fn new(is_far: bool) -> Mux {
        Mux {
            is_far,
            all: Vec::new(),
            last: 0,
            turns: [0; 2],
            was_small: false,
            in_a_row: 0,
            flow: Flow::new(),
            now: 0,
            heard: 0,
            heard_last: None,
            may_come: LINE_AND_SMALL,
            arrived: 0,
            has_told: false,
            gone: Vec::new(),
            ping: false,
            pong: false,
            is_over: false,
        }
    }

    /// Says what time it is, in µs since anything. For `write` and `hear`.
    pub fn at(&mut self, now: u64) {
        self.now = now;
        // The far side hears what is typed. If then another connection has much to send, the next key would wait for it.
        let types = self
            .heard_last
            .filter(|it| self.is_far && now.saturating_sub(it.1) < TYPES);
        let is_held = types.is_some_and(|(number, _)| {
            let mut others = self.all.iter().filter(|it| it.number != number);
            self.flow.is_held() || others.any(|it| it.out.len() > SMALL)
        });
        self.flow.hold(is_held);
    }

    /// Whether the other side is to be told what has arrived.
    fn has_to_tell(&self) -> bool {
        self.arrived >= flow::STEP || self.arrived > 0 && !self.has_told
    }

    pub fn is_over(&self) -> bool {
        self.is_over
    }

    /// The line is gone, and every connection with it.
    pub fn end(&mut self) {
        self.is_over = true;
        for it in &self.all {
            it.close();
        }
        self.all.clear();
    }

    /// Asks the other side for a sign of life. Once is enough if it wasn't sent yet.
    pub fn ping(&mut self) {
        self.ping = true;
    }

    /// A new connection to the other side, or `None` if there are too many. It can be used at once.
    pub fn open(&mut self) -> Option<u32> {
        if self.is_over || self.all.len() >= MOST {
            return None;
        }
        let number = self.last.checked_add(1)?;
        self.add(number, true);
        Some(number)
    }

    fn add(&mut self, number: u32, is_new: bool) {
        self.last = number;
        self.all.put(Connection {
            number,
            bell: Arc::new(Condvar::new()),
            stream: None,
            is_new,
            out: Vec::new(),
            may_send: ROOM,
            out_over: false,
            end_sent: false,
            close_sent: false,
            is_gone: false,
            is_deaf: false,
            into: Vec::new(),
            may_come: ROOM,
            delivered: 0,
            into_over: false,
            heard: 0,
            into_done: false,
        });
    }

    fn get(&mut self, number: u32) -> Option<&mut Connection> {
        self.all.iter_mut().find(|it| it.number == number)
    }

    /// What is rung when the connection has changed, or `None` if it is gone.
    pub fn joins(&mut self, number: u32, stream: UnixStream) -> Option<Arc<Condvar>> {
        let it = self.get(number)?;
        it.stream = Some(stream);
        Some(Arc::clone(&it.bell))
    }

    /// Whether more should be read for it, or `None` if nobody takes it.
    pub fn wants_more(&mut self, number: u32) -> Option<bool> {
        let it = self.get(number)?;
        (!it.is_deaf && !it.is_gone).then_some(it.out.len() < PIECE)
    }

    /// `bytes`, no more than a piece, are to be sent. To be called if `wants_more`.
    pub fn send(&mut self, number: u32, bytes: &[u8]) {
        if let Some(it) = self.get(number)
            && !it.is_deaf
        {
            it.out.extend_from_slice(bytes);
        }
    }

    /// Nothing more is to be sent. With `is_gone` nothing is taken either.
    pub fn send_end(&mut self, number: u32, is_gone: bool) {
        if let Some(it) = self.get(number) {
            it.out_over = true;
            it.is_gone |= is_gone;
        }
    }

    /// Takes what has arrived for it. `delivered` is to be called for that once it is.
    pub fn take(&mut self, number: u32) -> Arrived {
        let Some(it) = self.get(number) else {
            return Arrived::Gone;
        };
        if !it.into.is_empty() {
            return Arrived::Bytes(std::mem::take(&mut it.into));
        }
        if it.into_over {
            Arrived::End
        } else {
            Arrived::Nothing
        }
    }

    pub fn delivered(&mut self, number: u32, count: usize) {
        if let Some(it) = self.get(number) {
            it.delivered += count;
        }
    }

    pub fn end_delivered(&mut self, number: u32) {
        if let Some(it) = self.get(number) {
            it.into_done = true;
        }
        self.sweep();
    }

    /// Nobody is there any more on this side. What was read before is still sent, unless the other side has no room for it: it
    /// is to stop sending now, and may take more only when it has.
    pub fn close(&mut self, number: u32) {
        if let Some(it) = self.get(number) {
            if it.out.len() > it.may_send {
                it.out.clear();
            }
            self.send_end(number, true);
        }
    }

    /// Forgets those that have ended both ways.
    fn sweep(&mut self) {
        lists::keep(&mut self.all, |it| {
            let is_over = it.close_sent
                || it.end_sent && it.into_done
                || it.is_deaf && (it.into_done || it.is_gone);
            if is_over {
                it.close();
            }
            !is_over
        });
    }

    /// Whether `write` has something.
    pub fn has_frames(&self) -> bool {
        self.ping
            || self.pong
            || !self.gone.is_empty()
            || self.has_to_tell()
            || self
                .all
                .iter()
                .any(|it| it.is_new || it.delivered >= ROOM / 4 || it.has_end_to_say())
            || self.next().is_some()
    }

    /// Which connection sends next, and whether it has little to send. Those with little and those with much take turns, so
    /// that a key waits for one piece at most, and no number of small ones keeps the rest from moving. Among its like each
    /// comes after the one before. But of those with much, the one that heard something last has most of the turns: it is where a person types,
    /// and what it redraws for a key isn't to wait for what nobody looks at.
    fn next(&self) -> Option<(usize, bool, bool)> {
        let mut best = None;
        let has_much = |it: &&Connection| it.out.len() > SMALL && it.may_send > 0;
        let latest = self.all.iter().filter(has_much).map(|it| it.heard).max();
        let latest = latest.unwrap_or(0);
        let has_favourite = latest > 0 && self.in_a_row < IN_A_ROW;
        for (at, it) in self.all.iter().enumerate() {
            if it.out.is_empty() || it.may_send == 0 {
                continue;
            }
            let count = it.out.len().min(it.may_send).min(self.flow.piece(PIECE));
            let is_small = it.out.len() <= SMALL;
            let most = self.flow.window() + if is_small { FOR_SMALL } else { 0 };
            if self.flow.on_its_way() + count > most {
                continue;
            }
            let last = self.turns[usize::from(is_small)];
            let distance = it.number.wrapping_sub(last).wrapping_sub(1);
            let is_favourite = has_favourite && !is_small && it.heard == latest;
            let rank = (is_small == self.was_small, !is_favourite, distance);
            if best.is_none_or(|(best, _)| rank < best) {
                best = Some((rank, (at, is_small, is_favourite)));
            }
        }
        best.map(|it| it.1)
    }

    /// Adds the next frames to `out`: all that are short, and one piece of data at most, so that whatever comes meanwhile gets
    /// its turn before the next.
    pub fn write(&mut self, out: &mut Vec<u8>) {
        if std::mem::take(&mut self.ping) {
            frame(kind::PING, 0, &[], out);
        }
        if std::mem::take(&mut self.pong) {
            frame(kind::PONG, 0, &[], out);
        }
        if self.has_to_tell() {
            self.has_told = true;
            frame(kind::GOT, 0, &(self.arrived as u32).to_le_bytes(), out);
            self.may_come += self.arrived;
            self.arrived = 0;
        }
        for number in self.gone.drain(..) {
            frame(kind::CLOSE, number, &[], out);
        }
        for it in &mut self.all {
            if std::mem::take(&mut it.is_new) {
                frame(kind::OPEN, it.number, &[], out);
            }
            if it.delivered >= ROOM / 4 {
                let count = (it.delivered as u32).to_le_bytes();
                frame(kind::ROOM, it.number, &count, out);
                it.may_come += it.delivered;
                it.delivered = 0;
            }
        }
        if let Some((at, is_small, is_favourite)) = self.next() {
            let it = &mut self.all[at];
            let count = it.out.len().min(it.may_send).min(self.flow.piece(PIECE));
            frame(kind::DATA, it.number, &it.out[..count], out);
            it.out.drain(..count);
            it.may_send -= count;
            it.bell.notify_all();
            self.flow.leaves(count, self.now);
            // The favourite has a turn between those of the others, which go on where they were.
            if !is_favourite {
                self.turns[usize::from(is_small)] = it.number;
            }
            self.was_small = is_small;
            if !is_small {
                self.in_a_row = if is_favourite { self.in_a_row + 1 } else { 0 };
            }
        }
        let mut has_ended = false;
        for it in &mut self.all {
            if it.has_end_to_say() {
                let how = if it.is_gone { kind::CLOSE } else { kind::END };
                frame(how, it.number, &[], out);
                it.end_sent = true;
                it.close_sent = it.is_gone;
                has_ended = true;
            }
        }
        if has_ended {
            self.sweep();
        }
    }

    /// Takes a frame of the other side, and gives the number of a connection that it opened. An error says which rule was
    /// broken, and then the line has to end.
    pub fn hear(
        &mut self,
        kind: u8,
        number: u32,
        payload: &[u8],
    ) -> Result<Option<u32>, &'static str> {
        match kind {
            kind::PING => self.pong = true,
            kind::OPEN => {
                if !self.is_far || number <= self.last {
                    return Err("a connection was opened that can't be");
                }
                if self.all.len() < MOST {
                    self.add(number, false);
                    return Ok(Some(number));
                }
                if self.gone.len() >= MOST {
                    return Err("too many connections were opened");
                }
                self.last = number;
                self.gone.put(number);
            }
            kind::DATA => {
                let Some(left) = self.may_come.checked_sub(payload.len()) else {
                    return Err("more was sent than the line has room for");
                };
                self.may_come = left;
                self.arrived += payload.len();
                self.heard += 1;
                let heard = self.heard;
                self.heard_last = Some((number, self.now));
                // One that isn't there has just been closed here, or never was. Its data goes nowhere.
                if let Some(it) = self.get(number) {
                    if it.into_over {
                        return Err("data came after its end");
                    }
                    let Some(left) = it.may_come.checked_sub(payload.len()) else {
                        return Err("more was sent than a connection has room for");
                    };
                    it.may_come = left;
                    it.heard = heard;
                    it.into.extend_from_slice(payload);
                    it.bell.notify_all();
                }
            }
            kind::ROOM => {
                let count = count(payload)?;
                if let Some(it) = self.get(number) {
                    if count > ROOM - it.may_send {
                        return Err("more was delivered than was sent");
                    }
                    it.may_send += count;
                }
            }
            kind::GOT => {
                if !self.flow.arrives(count(payload)?, self.now) {
                    return Err("more has arrived than was sent");
                }
            }
            kind::END => {
                if let Some(it) = self.get(number) {
                    it.into_over = true;
                    it.bell.notify_all();
                }
            }
            kind::CLOSE => {
                if let Some(it) = self.get(number) {
                    it.into_over = true;
                    it.is_deaf = true;
                    it.out.clear();
                    // Whoever writes there hears that nobody reads.
                    if let Some(stream) = &it.stream {
                        let _ = stream.shutdown(Shutdown::Read);
                    }
                    it.bell.notify_all();
                }
                self.sweep();
            }
            // A `PONG`, of which it is enough that it came, or what a later version says.
            _ => {}
        }
        Ok(None)
    }
}

fn count(payload: &[u8]) -> Result<usize, &'static str> {
    let bytes: &[u8; 4] = payload
        .try_into()
        .map_err(|_| "a number of another length")?;
    Ok(u32::from_le_bytes(*bytes) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn random(seed: &mut u64, below: usize) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed as usize % below
    }

    /// Lets `to` hear the whole frames in `line`, and gives the connections that were opened.
    fn hear_all(to: &mut Mux, line: &mut Vec<u8>) -> Result<Vec<u32>, &'static str> {
        let mut opened = Vec::new();
        let mut at = 0;
        loop {
            match parse(&line[at..]) {
                Parsed::Frame {
                    kind,
                    connection,
                    payload,
                    used,
                } => {
                    opened.extend(to.hear(kind, connection, payload)?);
                    at += used;
                }
                Parsed::NeedMore => break,
                Parsed::TooLarge => return Err("too large"),
            }
        }
        line.drain(..at);
        Ok(opened)
    }

    fn first_kinds(line: &[u8]) -> Vec<(u8, u32)> {
        let (mut all, mut at) = (Vec::new(), 0);
        while let Parsed::Frame {
            kind,
            connection,
            used,
            ..
        } = parse(&line[at..])
        {
            all.push((kind, connection));
            at += used;
        }
        all
    }

    /// What one side of a connection has sent and the other has got.
    #[derive(Default)]
    struct Way {
        sent: Vec<u8>,
        got: Vec<u8>,
        is_ended: bool,
        end_came: bool,
        /// Its receiver is gone, so not all of it has to come.
        is_cut: bool,
    }

    #[test]
    fn in_any_order_of_calls_every_byte_arrives_once_and_no_room_is_exceeded() {
        let mut seed = 88_172_645_463_325_252_u64;
        for _ in 0..60 {
            let mut sides = [Mux::new(false), Mux::new(true)];
            let mut lines = [Vec::new(), Vec::new()];
            let mut ways: BTreeMap<(u32, usize), Way> = BTreeMap::new();
            let mut open = Vec::new();
            for step in 0.. {
                // Later nothing new comes, and all that is there has to arrive.
                let is_late = step > 3_000;
                let side = random(&mut seed, 2);
                match random(&mut seed, 10) {
                    0 if !is_late && open.len() < 12 => {
                        let number = sides[0].open().unwrap();
                        open.push(number);
                        ways.insert((number, 0), Way::default());
                        ways.insert((number, 1), Way::default());
                    }
                    1..=3 if !open.is_empty() => {
                        let number = open[random(&mut seed, open.len())];
                        let way = ways.get_mut(&(number, side)).unwrap();
                        if way.is_ended && random(&mut seed, 40) == 0 {
                            sides[side].close(number);
                            ways.get_mut(&(number, 1 - side)).unwrap().is_cut = true;
                        } else if !way.is_ended && sides[side].wants_more(number) == Some(true) {
                            if is_late || random(&mut seed, 60) == 0 {
                                way.is_ended = true;
                                let is_gone = random(&mut seed, 3) == 0;
                                sides[side].send_end(number, is_gone);
                                ways.get_mut(&(number, 1 - side)).unwrap().is_cut |= is_gone;
                            } else {
                                let most = [20, PIECE][random(&mut seed, 2)];
                                let bytes: Vec<u8> = (0..=random(&mut seed, most))
                                    .map(|n| (n * 7 + step) as u8)
                                    .collect();
                                way.sent.extend_from_slice(&bytes);
                                sides[side].send(number, &bytes);
                            }
                        }
                    }
                    4..=5 if !open.is_empty() => {
                        let number = open[random(&mut seed, open.len())];
                        match sides[side].take(number) {
                            Arrived::Bytes(bytes) => {
                                assert!(bytes.len() <= ROOM);
                                sides[side].delivered(number, bytes.len());
                                let way = ways.get_mut(&(number, 1 - side)).unwrap();
                                way.got.extend_from_slice(&bytes);
                            }
                            Arrived::End => {
                                ways.get_mut(&(number, 1 - side)).unwrap().end_came = true;
                                sides[side].end_delivered(number);
                            }
                            Arrived::Nothing | Arrived::Gone => {}
                        }
                    }
                    6..=7 => {
                        let had = sides[side].has_frames();
                        let before = lines[side].len();
                        sides[side].write(&mut lines[side]);
                        assert_eq!(had, lines[side].len() > before);
                    }
                    _ => {
                        // The line delivers in any pieces.
                        let count = random(&mut seed, lines[side].len() + 1);
                        let mut piece: Vec<u8> = lines[side].drain(..count).collect();
                        hear_all(&mut sides[1 - side], &mut piece).unwrap();
                        piece.append(&mut lines[side]);
                        lines[side] = piece;
                    }
                }
                for side in &sides {
                    assert!(side.flow.on_its_way() <= LINE_AND_SMALL);
                }
                if is_late
                    && ways.values().all(|it| it.end_came || it.is_cut)
                    && sides.iter().all(|it| it.all.is_empty() && !it.has_frames())
                {
                    break;
                }
                assert!(step < 400_000, "it came to a stop");
            }
            for way in ways.values() {
                assert!(way.sent == way.got || way.is_cut && way.sent.starts_with(&way.got));
            }
        }
    }

    #[test]
    fn whatever_arrives_it_neither_panics_nor_keeps_more_than_its_room() {
        let mut seed = 6_172_645_463_325_251_u64;
        for round in 0..3_000 {
            let mut mux = Mux::new(round % 2 == 0);
            for _ in 0..random(&mut seed, 4) {
                mux.open();
            }
            let mut line = Vec::new();
            for _ in 0..random(&mut seed, 80) {
                let kind = random(&mut seed, 11) as u8;
                let number = match random(&mut seed, 8) {
                    0 => u32::MAX - random(&mut seed, 3) as u32,
                    _ => random(&mut seed, 9) as u32,
                };
                let payload = match random(&mut seed, 4) {
                    0 => (random(&mut seed, 1 << 20) as u32).to_le_bytes().to_vec(),
                    1 => u32::MAX.to_le_bytes().to_vec(),
                    2 => Vec::new(),
                    _ => vec![7; random(&mut seed, PIECE + 1)],
                };
                frame(kind, number, &payload, &mut line);
            }
            // Some are damaged on the way.
            for _ in 0..random(&mut seed, 4) {
                if !line.is_empty() {
                    let at = random(&mut seed, line.len());
                    line[at] = random(&mut seed, 256) as u8;
                }
            }
            let _ = hear_all(&mut mux, &mut line);
            assert!(mux.all.len() <= MOST && mux.gone.len() <= MOST);
            let kept: usize = mux.all.iter().map(|it| it.into.len()).sum();
            assert!(kept <= LINE_AND_SMALL);
            assert!(mux.all.iter().all(|it| it.may_send <= ROOM));
            mux.write(&mut Vec::new());
            mux.end();
        }
    }

    #[test]
    fn what_breaks_a_rule_ends_the_line() {
        let mut far = Mux::new(true);
        assert_eq!(far.hear(kind::OPEN, 3, &[]), Ok(Some(3)));
        assert!(far.hear(kind::OPEN, 3, &[]).is_err(), "opened twice");
        assert!(far.hear(kind::OPEN, 2, &[]).is_err(), "an older number");
        assert!(far.hear(kind::ROOM, 3, &1u32.to_le_bytes()).is_err());
        assert!(far.hear(kind::GOT, 0, &1u32.to_le_bytes()).is_err());
        assert!(far.hear(kind::ROOM, 3, &[1]).is_err());
        assert!(Mux::new(false).hear(kind::OPEN, 1, &[]).is_err());
        // What a later version may say, and what crossed with a close.
        assert_eq!(far.hear(99, 3, b"x"), Ok(None));
        assert_eq!(far.hear(kind::DATA, 77, b"x"), Ok(None));
        assert_eq!(far.hear(kind::CLOSE, 77, &[]), Ok(None));

        for _ in 0..ROOM / PIECE {
            assert_eq!(far.hear(kind::DATA, 3, &[0; PIECE]), Ok(None));
        }
        assert!(far.hear(kind::DATA, 3, &[0]).is_err(), "over its room");
        assert_eq!(far.hear(kind::END, 3, &[]), Ok(None));
        assert!(far.hear(kind::DATA, 3, &[]).is_err(), "after its end");

        let mut header = Vec::new();
        frame(kind::DATA, 1, &[], &mut header);
        header[5..9].copy_from_slice(&(PIECE as u32 + 1).to_le_bytes());
        assert!(matches!(parse(&header), Parsed::TooLarge));
    }

    #[test]
    fn more_connections_than_there_may_be_are_closed_again() {
        let mut far = Mux::new(true);
        for number in 1..=MOST as u32 {
            assert_eq!(far.hear(kind::OPEN, number, &[]), Ok(Some(number)));
        }
        let more = MOST as u32 + 1;
        assert_eq!(far.hear(kind::OPEN, more, &[]), Ok(None));
        let mut line = Vec::new();
        far.write(&mut line);
        assert_eq!(first_kinds(&line), [(kind::CLOSE, more)]);
    }

    /// Fills the line from two connections with much to send.
    fn full() -> (Mux, [u32; 3]) {
        let mut mux = Mux::new(false);
        let (a, b, quiet) = (
            mux.open().unwrap(),
            mux.open().unwrap(),
            mux.open().unwrap(),
        );
        let mut line = Vec::new();
        for _ in 0..LINE / PIECE {
            for it in [a, b] {
                if mux.wants_more(it) == Some(true) {
                    mux.send(it, &[1; PIECE]);
                }
            }
            while mux.has_frames() {
                mux.write(&mut line);
            }
        }
        mux.send(a, &[1; PIECE]);
        mux.send(b, &[1; PIECE]);
        assert!(!mux.has_frames());
        assert_eq!(mux.flow.on_its_way(), mux.flow.window());
        (mux, [a, b, quiet])
    }

    #[test]
    fn a_key_goes_before_the_pieces_that_wait_and_when_the_line_is_full() {
        let (mut mux, [a, b, quiet]) = full();
        mux.send(quiet, b"k");
        mux.ping();
        let mut line = Vec::new();
        mux.write(&mut line);
        assert_eq!(first_kinds(&line), [(kind::PING, 0), (kind::DATA, quiet)]);
        assert!(!mux.has_frames());

        // And when there is room again it is the first, but the others still get theirs.
        let got = (4 * PIECE as u32).to_le_bytes();
        mux.hear(kind::GOT, 0, &got).unwrap();
        mux.send(quiet, b"k");
        mux.was_small = false;
        let mut order = Vec::new();
        for _ in 0..4 {
            line.clear();
            mux.write(&mut line);
            order.push(first_kinds(&line)[0].1);
            mux.send(quiet, b"k");
        }
        assert!(order == [quiet, a, quiet, b] || order == [quiet, b, quiet, a]);
    }

    #[test]
    fn less_is_on_its_way_only_while_somebody_types_beside_a_flood() {
        let mut far = Mux::new(true);
        for number in 1..=2 {
            far.hear(kind::OPEN, number, &[]).unwrap();
        }
        far.hear(kind::DATA, 1, b"a command that says much")
            .unwrap();
        far.send(1, &[1; ROOM]);
        far.at(1);
        assert_eq!(far.flow.window(), LINE);
        far.hear(kind::DATA, 2, b"k").unwrap();
        far.at(2);
        assert!(far.flow.window() < LINE);
        far.at(1 + TYPES);
        assert_eq!(far.flow.window(), LINE);
        // The near side hears what programs write, not keys.
        let mut near = Mux::new(false);
        let (a, b) = (near.open().unwrap(), near.open().unwrap());
        near.send(a, &[1; ROOM]);
        near.hear(kind::DATA, b, b"k").unwrap();
        near.at(1);
        assert_eq!(near.flow.window(), LINE);
    }

    #[test]
    fn what_the_one_typed_in_last_has_to_say_comes_first_and_starves_nobody() {
        let mut far = Mux::new(true);
        for number in 1..=3 {
            far.hear(kind::OPEN, number, &[]).unwrap();
            far.send(number, &[1; ROOM]);
        }
        far.hear(kind::DATA, 1, b"k").unwrap();
        far.hear(kind::DATA, 2, b"k").unwrap();
        let mut counts = [0; 4];
        for _ in 0..24 {
            let mut line = Vec::new();
            far.write(&mut line);
            for (_, number) in first_kinds(&line).iter().filter(|it| it.0 == kind::DATA) {
                counts[*number as usize] += 1;
            }
            let there = far.flow.on_its_way() as u32;
            far.hear(kind::GOT, 0, &there.to_le_bytes()).unwrap();
        }
        assert!(
            counts[2] >= 16 && counts[1] >= 2 && counts[3] >= 2,
            "{counts:?}"
        );
    }

    #[test]
    fn the_first_data_is_told_at_once_and_then_every_few_thousand_bytes() {
        let mut far = Mux::new(true);
        far.hear(kind::OPEN, 1, &[]).unwrap();
        let mut line = Vec::new();
        for (count, is_told) in [(1, true), (1, false), (flow::STEP - 2, false), (1, true)] {
            far.hear(kind::DATA, 1, &vec![1; count]).unwrap();
            line.clear();
            far.write(&mut line);
            assert_eq!(first_kinds(&line) == [(kind::GOT, 0)], is_told, "{count}");
        }
    }

    #[test]
    fn one_that_nobody_reads_holds_up_no_other() {
        let mut near = Mux::new(false);
        let mut far = Mux::new(true);
        let (stuck, other) = (near.open().unwrap(), near.open().unwrap());
        let (mut there, mut back) = (Vec::new(), Vec::new());
        let mut got = 0;
        for _ in 0..1_000 {
            for it in [stuck, other] {
                if near.wants_more(it) == Some(true) {
                    near.send(it, &[1; PIECE]);
                }
            }
            while near.has_frames() {
                near.write(&mut there);
            }
            hear_all(&mut far, &mut there).unwrap();
            if let Arrived::Bytes(bytes) = far.take(other) {
                got += bytes.len();
                far.delivered(other, bytes.len());
            }
            far.write(&mut back);
            hear_all(&mut near, &mut back).unwrap();
        }
        assert!(got > 900 * PIECE, "{got}");
        assert_eq!(far.get(stuck).unwrap().into.len(), ROOM);
    }
}
