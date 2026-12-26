//! How much data may be on its way over a line, so that a key waits for little of it. No I/O and no clock.
//!
//! What has left can't be overtaken: it lies in `ssh`, in the sockets and in the network, and on a slow line a fixed window is a long
//! wait: 256 KiB take 400 ms at 5 Mbit/s. So the window follows the line: it grows while a piece arrives about as soon as with half
//! the window, as then nothing lay before it, and shrinks when it took longer than that and a little more. TCP Vegas and FAST do alike.
//! They compare with the quickest ever, and so take a line that is uneven for one that is full: here that left a sixth of what the line
//! carried. With half a window the line is as uneven, so that this cancels out.
//! Only while it is held, which is while a person types beside a flood: any guess about a line may be wrong, and nobody gains by a small
//! window when no key waits. Otherwise the window is `MOST`.
//! The rate isn't asked for. A window made of a measured rate made itself smaller and smaller here, as what was measured was the window.

use std::collections::VecDeque;

/// The most, whatever the line could carry. The other side holds us to it.
pub const MOST: usize = 256 << 10;
/// The other side says what has arrived whenever it is this much. One from before there was this module does at `OLD_STEP`.
pub const STEP: usize = 4 << 10;
const OLD_STEP: usize = 64 << 10;
const LEAST: usize = 2 * STEP;
/// Until the line is known.
const FIRST: usize = 32 << 10;
/// What one frame has at least, if there is so much.
const PIECE_LEAST: usize = 2 << 10;

/// How long data may lie before the narrowest place, in µs: a tenth of the way there and back, within these.
const REST: (u64, u64) = (1_000, 1_500);
/// How often the window is halved to see how long a piece usually takes, in µs.
const REMEMBER: u64 = 2_500_000;

/// A piece that has left.
struct Sent {
    /// All that had left with it, and when that was.
    end: u64,
    at: u64,
    /// What had arrived by then.
    had: u64,
    /// The window was used up.
    is_full: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Peer {
    Unknown,
    TellsOften,
    /// It tells of 64 KiB at a time. Too seldom to learn anything from, so it gets what it always got.
    Old,
}

pub struct Flow {
    is_held: bool,
    sent: VecDeque<Sent>,
    left: u64,
    arrived: u64,
    peer: Peer,
    /// How long the quickest piece of a round takes with half the window, in µs.
    usual: u64,
    /// When the window was halved last, and what it was.
    rested_at: u64,
    rested_with: usize,
    /// A round ends when something arrives that left after this much had arrived. The shortest time in it, and whether the window was
    /// ever used up: if not, it says nothing about the line that nothing waited.
    round_ends: u64,
    low: u64,
    was_full: bool,
    /// Nothing ever waited yet.
    is_starting: bool,
    /// The window is halved for two rounds: what leaves in the first is heard of in the second. So the one after them says nothing yet about
    /// the whole window, and isn't looked at.
    rests: u8,
    window: usize,
}

impl Flow {
    pub fn new() -> Flow {
        Flow {
            is_held: false,
            sent: VecDeque::new(),
            left: 0,
            arrived: 0,
            peer: Peer::Unknown,
            usual: u64::MAX,
            rested_at: 0,
            rested_with: 0,
            round_ends: 0,
            low: u64::MAX,
            was_full: false,
            is_starting: true,
            rests: 0,
            window: FIRST,
        }
    }

    pub fn is_held(&self) -> bool {
        self.is_held
    }

    /// Whether a key could have to wait. Each time it begins the line is learned anew, from what leaves from then on.
    pub fn hold(&mut self, is_held: bool) {
        if is_held && !self.is_held {
            (self.usual, self.window, self.is_starting) = (u64::MAX, FIRST, true);
            (self.round_ends, self.low, self.was_full) = (self.left, u64::MAX, false);
            self.rests = 0;
        }
        self.is_held = is_held;
    }

    /// How much may be on its way.
    pub fn window(&self) -> usize {
        match self.peer {
            _ if !self.is_held => MOST,
            Peer::Old => MOST,
            // With less, an old one would never say anything.
            Peer::Unknown => 2 * OLD_STEP,
            Peer::TellsOften if self.rests > 1 => (self.window / 2).max(LEAST),
            Peer::TellsOften => self.window,
        }
    }

    /// How much one frame may have. A key waits for the one before it, too.
    pub fn piece(&self, most: usize) -> usize {
        if !self.is_held {
            return most.min(MOST / 16);
        }
        (self.window() / 32).clamp(PIECE_LEAST, most)
    }

    pub fn on_its_way(&self) -> usize {
        (self.left - self.arrived) as usize
    }

    /// `count` bytes leave at `now`, in µs.
    pub fn leaves(&mut self, count: usize, now: u64) {
        self.left += count as u64;
        self.sent.push_back(Sent {
            end: self.left,
            at: now,
            had: self.arrived,
            is_full: self.on_its_way() + self.piece(usize::MAX) > self.window(),
        });
    }

    /// The other side says that `count` more have arrived. `false` if there weren't so many.
    pub fn arrives(&mut self, count: usize, now: u64) -> bool {
        if count > self.on_its_way() {
            return false;
        }
        self.arrived += count as u64;
        if self.peer == Peer::Unknown && count > 0 {
            self.peer = if count < OLD_STEP {
                Peer::TellsOften
            } else {
                Peer::Old
            };
        }
        let mut last = None;
        while self.sent.front().is_some_and(|it| it.end <= self.arrived) {
            last = self.sent.pop_front();
            // Of each, as several arrive at once and the one that filled the window may not be the last.
            self.was_full |= last.as_ref().is_some_and(|it| it.is_full);
        }
        if let Some(it) = last.filter(|_| self.is_held) {
            self.learn(&it, now);
        }
        true
    }

    fn learn(&mut self, it: &Sent, now: u64) {
        self.low = self.low.min(now.saturating_sub(it.at).max(1));
        if it.had < self.round_ends {
            return;
        }
        // The first that left after all of the round before had arrived.
        self.round_ends = self.left;
        let low = std::mem::replace(&mut self.low, u64::MAX);
        let was_full = std::mem::take(&mut self.was_full);
        if self.rests > 0 {
            self.rests -= 1;
            if self.rests == 1 && was_full {
                // One round alone may have been a lucky one. But when it is quite another time, it is another way.
                self.usual = if low.abs_diff(self.usual) <= self.usual / 4 {
                    (self.usual + low) / 2
                } else {
                    low
                };
            }
        } else if was_full {
            self.fit(low);
            // Also when it has become much smaller: maybe the way is longer now, and it isn't our own data that a piece waits for.
            let is_small = self.window < self.rested_with / 8 * 5;
            let is_long_ago = now.saturating_sub(self.rested_at) > REMEMBER;
            if !self.is_starting && (is_long_ago || is_small) {
                (self.rests, self.rested_at, self.rested_with) = (3, now, self.window);
            }
        }
    }

    /// Fits the window to a round in which each piece took `low` or longer.
    fn fit(&mut self, low: u64) {
        if self.is_starting {
            self.usual = self.usual.min(low);
        }
        let wanted = self.usual + (self.usual / 10).clamp(REST.0, REST.1);
        if self.is_starting {
            if low <= wanted + self.usual / 8 && self.window < MOST {
                self.window = (self.window * 2).min(MOST);
                return;
            }
            self.is_starting = false;
            // The first piece was a small one, and quicker than others can be. So look soon.
            self.rested_with = usize::MAX;
        }
        let window = if low <= wanted {
            self.window + self.window / 8
        } else {
            // By so many parts of 1024.
            let part = (wanted * 1024 / low).max(768);
            self.window * part as usize / 1024
        };
        self.window = (window + STEP).clamp(LEAST, MOST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held() -> Flow {
        let mut flow = Flow::new();
        flow.hold(true);
        flow
    }

    /// A line that takes `way` µs there and back and carries `rate` bytes per second. It sends as much as it may for `time` µs, and gives the
    /// bytes per second that arrived and the longest that one lay on the way, both in the second half.
    fn run(flow: &mut Flow, from: u64, way: u64, rate: u64, time: u64, step: usize) -> (u64, u64) {
        let (mut now, mut free_at) = (from, from);
        let mut there: VecDeque<(u64, u64, usize)> = VecDeque::new();
        let (mut untold, mut got, mut longest) = (0, 0, 0);
        while now < from + time {
            while flow.on_its_way() + flow.piece(16 << 10) <= flow.window() {
                let count = flow.piece(16 << 10);
                flow.leaves(count, now);
                free_at = free_at.max(now) + count as u64 * 1_000_000 / rate;
                there.push_back((free_at + way, now, count));
            }
            let Some((at, left, count)) = there.pop_front() else {
                panic!("it came to a stop");
            };
            now = now.max(at);
            untold += count;
            if now > from + time / 2 {
                got += count as u64;
                longest = longest.max(now - left);
            }
            if untold >= step {
                assert!(flow.arrives(untold, now));
                untold = 0;
            }
        }
        assert!(flow.arrives(untold, now + way));
        let rest: usize = there.iter().map(|it| it.2).sum();
        assert!(flow.arrives(rest, now + 2 * way));
        (got * 2_000_000 / time, longest)
    }

    #[test]
    fn it_fills_the_line_and_little_waits() {
        for way in [300, 5_000, 20_000, 50_000, 150_000] {
            for rate in [100_000, 625_000, 2_500_000, 12_500_000, 40_000_000] {
                let mut flow = held();
                let (got, longest) = run(&mut flow, 0, way, rate, 20_000_000, STEP);
                // No more than the window allows can be on its way.
                let can = rate.min((MOST - (16 << 10)) as u64 * 1_000_000 / way);
                assert!(got > can * 8 / 10, "{way} {rate}: {got} of {can}");
                // With what is on its way anyhow, and the least that has to be.
                let most = way + way / 2 + 6_000 + 5 * LEAST as u64 * 1_000_000 / rate;
                assert!(longest < most, "{way} {rate}: {longest} of {most}");
            }
        }
    }

    /// As `run`, with a line that carries `rate` bytes per ms, and is as uneven as real ones are: each piece and each word back takes up to `jitter` ms
    /// longer, and every 10 ms or so the one that sends sleeps for `stall` ms. Gives MB/s in the seconds from `from` to `to`.
    fn uneven(
        flow: &mut Flow,
        way: impl Fn(f64) -> f64,
        rate: f64,
        (jitter, stall): (f64, f64),
        step: usize,
        (from, to): (f64, f64),
    ) -> f64 {
        let mut seed = 88172645463325252u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-9)
        };
        let mut there: VecDeque<(f64, usize)> = VecDeque::new();
        let mut back: VecDeque<(f64, usize)> = VecDeque::new();
        let (mut now, mut free_at, mut awake, mut next) = (0.0f64, 0.0f64, 0.0, 0.0);
        let (mut last_there, mut last_back) = (0.0f64, 0.0f64);
        let (mut untold, mut got, mut has_told) = (0, 0, step == OLD_STEP);
        while now < to * 1e3 {
            if now >= next {
                awake = now - stall * random().ln();
                next = now - 10.0 * random().ln();
            }
            let half = way(now / 1e3) / 2.0;
            while now >= awake && there.front().is_some_and(|it| it.0 <= now) {
                let count = there.pop_front().unwrap().1;
                untold += count;
                if now > from * 1e3 {
                    got += count;
                }
                if untold >= step || !has_told {
                    last_back = last_back.max(now + half + jitter * random());
                    back.push_back((last_back, untold));
                    (untold, has_told) = (0, true);
                }
            }
            while now >= awake && back.front().is_some_and(|it| it.0 <= now) {
                assert!(flow.arrives(back.pop_front().unwrap().1, (now * 1e3) as u64));
            }
            while now >= awake && flow.on_its_way() + flow.piece(16 << 10) <= flow.window() {
                let count = flow.piece(16 << 10);
                flow.leaves(count, (now * 1e3) as u64);
                free_at = free_at.max(now) + count as f64 / rate;
                last_there = last_there.max(free_at + half + jitter * random());
                there.push_back((last_there, count));
            }
            now += 0.05;
        }
        got as f64 / (to - from) / 1e6
    }

    /// What the line gave before there was this module: 256 KiB on their way, told of every 64 KiB.
    fn before(way: f64, rate: f64, how: (f64, f64)) -> f64 {
        uneven(&mut Flow::new(), |_| way, rate, how, OLD_STEP, (5.0, 20.0))
    }

    #[test]
    fn while_nobody_types_it_gives_what_it_always_gave() {
        for way in [0.4, 48.0, 157.0] {
            for rate in [2_500.0, 50_000.0] {
                for how in [(0.0, 0.0), (0.0, 6.0), (8.0, 2.0)] {
                    let got = uneven(&mut Flow::new(), |_| way, rate, how, STEP, (5.0, 20.0));
                    let had = before(way, rate, how);
                    assert!(got > had * 0.95, "{way} {rate} {how:?}: {got} of {had}");
                }
            }
        }
    }

    #[test]
    fn a_line_that_was_filled_is_learned_anew_when_it_is_held() {
        let mut flow = Flow::new();
        uneven(&mut flow, |_| 20.0, 625.0, (0.0, 0.0), STEP, (0.0, 3.0));
        assert_eq!(flow.window(), MOST);
        // What had left is gone by now.
        assert!(flow.arrives(flow.on_its_way(), 4_000_000));
        flow.hold(true);
        let (got, longest) = run(&mut flow, 5_000_000, 20_000, 625_000, 10_000_000, STEP);
        assert!(got > 500_000 && longest < 90_000, "{got} {longest}");
    }

    #[test]
    fn an_uneven_line_is_not_a_full_one() {
        for (way, least) in [(20.0, 7.0), (48.0, 3.8), (149.0, 1.3)] {
            for how in [(0.0, 2.0), (0.0, 6.0), (8.0, 2.0)] {
                let got = uneven(&mut held(), |_| way, 50_000.0, how, STEP, (5.0, 20.0));
                assert!(got > least, "{way} {how:?}: {got}");
            }
        }
    }

    #[test]
    fn a_way_that_becomes_much_longer_is_soon_used_again() {
        let way = |at| if at < 10.0 { 48.0 } else { 157.0 };
        for (rate, least) in [(625.0, 0.45), (2_500.0, 1.2)] {
            let got = uneven(&mut held(), way, rate, (2.0, 2.0), STEP, (18.0, 30.0));
            assert!(got > least, "{rate}: {got}");
        }
    }

    #[test]
    fn one_from_before_gets_what_it_always_got() {
        let mut flow = held();
        let got = uneven(
            &mut flow,
            |_| 149.0,
            2_500.0,
            (0.0, 0.0),
            OLD_STEP,
            (5.0, 20.0),
        );
        assert!(got > 1.4 && flow.window() == MOST, "{got}");
    }

    #[test]
    fn it_follows_a_line_that_changes() {
        let mut flow = held();
        run(&mut flow, 0, 5_000, 12_500_000, 5_000_000, STEP);
        let (got, longest) = run(&mut flow, 6_000_000, 40_000, 1_000_000, 30_000_000, STEP);
        assert!(got > 700_000 && longest < 80_000, "{got} {longest}");
        let (got, _) = run(&mut flow, 40_000_000, 5_000, 12_500_000, 30_000_000, STEP);
        assert!(got > 8_000_000, "{got}");
    }

    #[test]
    fn one_that_says_seldom_what_arrived_is_never_waited_for_in_vain() {
        for rate in [100_000, 40_000_000] {
            let mut flow = held();
            let (got, _) = run(&mut flow, 0, 20_000, rate, 20_000_000, OLD_STEP);
            assert!(got > 0);
        }
    }

    #[test]
    fn more_than_was_sent_can_not_arrive() {
        let mut flow = held();
        flow.leaves(10, 5);
        assert!(!flow.arrives(11, 6));
        assert!(flow.arrives(10, 6) && flow.on_its_way() == 0);
        assert!(flow.arrives(0, 6) && !flow.arrives(1, 7));
    }
}
