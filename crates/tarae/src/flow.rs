//! How much data may be on its way over a line, so that a key waits for little of it. No I/O and no clock.
//!
//! What has left can't be overtaken: it lies in `ssh`, in the sockets and in the network, and on a slow line a fixed window is a long
//! wait: 256 KiB take 400 ms at 5 Mbit/s. So the window follows the line, as TCP BBR does it: what arrives in the shortest time
//! that a piece ever took to arrive, at the best rate that was seen, and a little more. With that much the line is never idle, and what is more
//! than that only waits.

use std::collections::VecDeque;

/// The most, whatever the line could carry. The other side holds us to it.
pub const MOST: usize = 256 << 10;
/// The other side says what has arrived whenever it is this much. One from before there was this module does at `OLD_STEP`, and would say
/// nothing if less than that could be on its way.
pub const STEP: usize = 4 << 10;
const OLD_STEP: usize = 64 << 10;
const LEAST: usize = 2 * STEP;
const OLD_LEAST: usize = 2 * OLD_STEP;
/// Until the line is known.
const FIRST: usize = 32 << 10;
/// What one frame has at least, if there is so much.
const PIECE_LEAST: usize = 2 << 10;

/// How long data may lie in front of the narrowest place, in µs: a tenth of the way there and back, within these.
const REST: (u64, u64) = (1_000, 3_000);
/// The shortest time counts for so long, twice at most: the way may have become a longer one.
const REMEMBER: u64 = 5_000_000;
/// The best rate counts for so many ways there and back, twice at most.
const ROUNDS: u32 = 8;

/// A piece that has left.
struct Sent {
    /// All that had left with it, and when that was.
    end: u64,
    at: u64,
    /// What had arrived by then, and when that was heard.
    had: u64,
    had_at: u64,
    /// The window was used up.
    is_full: bool,
}

pub struct Flow {
    sent: VecDeque<Sent>,
    left: u64,
    arrived: u64,
    heard_at: u64,
    knows_step: bool,
    /// The shortest time there and back in µs, now and in the time before, and when now began.
    least: [u64; 2],
    least_since: u64,
    /// The best rate in bytes per second, now and before.
    best: [u64; 2],
    round: u32,
    /// The round ends when something arrives that left after this much had arrived.
    round_ends: u64,
    /// While the rate still grows from round to round: how often it didn't, and what it was.
    starting: Option<(u32, u64)>,
    window: usize,
}

impl Flow {
    pub fn new() -> Flow {
        Flow {
            sent: VecDeque::new(),
            left: 0,
            arrived: 0,
            heard_at: 0,
            knows_step: false,
            least: [u64::MAX; 2],
            least_since: 0,
            best: [0; 2],
            round: 0,
            round_ends: 0,
            starting: Some((0, 0)),
            window: OLD_LEAST,
        }
    }

    /// How much may be on its way.
    pub fn window(&self) -> usize {
        self.window
    }

    /// How much one frame may have. A key waits for the one before it, too.
    pub fn piece(&self, most: usize) -> usize {
        (self.window / 4).clamp(PIECE_LEAST, most)
    }

    pub fn on_its_way(&self) -> usize {
        (self.left - self.arrived) as usize
    }

    /// `count` bytes leave at `now`, in µs.
    pub fn leaves(&mut self, count: usize, now: u64) {
        if self.left == self.arrived {
            // How long nothing was sent says nothing about the line.
            self.heard_at = now;
        }
        self.left += count as u64;
        self.sent.push_back(Sent {
            end: self.left,
            at: now,
            had: self.arrived,
            had_at: self.heard_at,
            is_full: self.on_its_way() + self.piece(usize::MAX) > self.window,
        });
    }

    /// The other side says that `count` more have arrived. `false` if there weren't so many.
    pub fn arrives(&mut self, count: usize, now: u64) -> bool {
        if count > self.on_its_way() {
            return false;
        }
        self.arrived += count as u64;
        self.knows_step |= count > 0 && count < OLD_STEP;
        let mut last = None;
        while self.sent.front().is_some_and(|it| it.end <= self.arrived) {
            last = self.sent.pop_front();
        }
        self.heard_at = now;
        if let Some(it) = last {
            self.learn(&it, now);
        }
        self.window = self.fitting();
        true
    }

    fn learn(&mut self, it: &Sent, now: u64) {
        let took = now.saturating_sub(it.at).max(1);
        if now.saturating_sub(self.least_since) > REMEMBER {
            self.least = [u64::MAX, self.least[0]];
            self.least_since = now;
        }
        self.least[0] = self.least[0].min(took);

        let time = now.saturating_sub(it.had_at).max(took);
        let rate = (self.arrived - it.had) * 1_000_000 / time;
        // One that had no more to send says only that the line can do this much.
        if it.is_full || rate > self.rate() {
            self.best[0] = self.best[0].max(rate);
        }
        if it.had >= self.round_ends && it.is_full {
            self.round_ends = self.left;
            self.round += 1;
            if let Some((idle, before)) = self.starting {
                let rate = self.rate();
                self.starting = match (rate > before + before / 4, idle) {
                    (true, _) => Some((0, rate)),
                    (false, 2..) => None,
                    (false, _) => Some((idle + 1, before)),
                };
            }
            if self.round.is_multiple_of(ROUNDS) {
                self.best = [0, self.best[0]];
            }
        }
    }

    fn rate(&self) -> u64 {
        self.best[0].max(self.best[1])
    }

    fn fitting(&self) -> usize {
        let (least, rate) = (self.least[0].min(self.least[1]), self.rate());
        let floor = if self.knows_step { LEAST } else { OLD_LEAST };
        if rate == 0 {
            return FIRST.max(floor);
        }
        let rest = (least / 10).clamp(REST.0, REST.1);
        let time = match self.round % ROUNDS {
            _ if self.starting.is_some() => 2 * least + rest,
            // Now and then a little more, to see whether the line can do more by now, and then less, to see how short the way is when nothing
            // lies on it.
            0 => least + 3 * rest,
            1 => least.saturating_sub(rest).max(least / 2),
            _ => least + rest,
        };
        let fits = u128::from(rate) * u128::from(time) / 1_000_000;
        usize::try_from(fits).unwrap_or(MOST).clamp(floor, MOST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                let mut flow = Flow::new();
                let (got, longest) = run(&mut flow, 0, way, rate, 20_000_000, STEP);
                // No more than the window allows can be on its way.
                let can = rate.min((MOST - (16 << 10)) as u64 * 1_000_000 / way);
                assert!(got > can * 7 / 10, "{way} {rate}: {got} of {can}");
                // With what is on its way anyhow, and the least that has to be.
                let most = way + way / 3 + 6_000 + 2 * LEAST as u64 * 1_000_000 / rate;
                assert!(longest < most, "{way} {rate}: {longest} of {most}");
            }
        }
    }

    #[test]
    fn it_follows_a_line_that_changes() {
        let mut flow = Flow::new();
        run(&mut flow, 0, 5_000, 12_500_000, 5_000_000, STEP);
        let (got, longest) = run(&mut flow, 6_000_000, 40_000, 1_000_000, 30_000_000, STEP);
        assert!(got > 700_000 && longest < 80_000, "{got} {longest}");
        let (got, _) = run(&mut flow, 40_000_000, 5_000, 12_500_000, 30_000_000, STEP);
        assert!(got > 8_000_000, "{got}");
    }

    #[test]
    fn one_that_says_seldom_what_arrived_is_never_waited_for_in_vain() {
        for rate in [100_000, 40_000_000] {
            let mut flow = Flow::new();
            let (got, _) = run(&mut flow, 0, 20_000, rate, 20_000_000, OLD_STEP);
            assert!(got > 0);
            assert!(flow.window() >= OLD_LEAST);
        }
    }

    #[test]
    fn more_than_was_sent_can_not_arrive() {
        let mut flow = Flow::new();
        flow.leaves(10, 5);
        assert!(!flow.arrives(11, 6));
        assert!(flow.arrives(10, 6) && flow.on_its_way() == 0);
        assert!(flow.arrives(0, 6) && !flow.arrives(1, 7));
    }
}
