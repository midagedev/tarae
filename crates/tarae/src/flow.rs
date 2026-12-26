//! How much data may be on its way over a line, so that a key waits for little of it. No I/O and no clock.
//!
//! What has left can't be overtaken: it lies in `ssh`, in the sockets and in the network, and on a slow line a fixed window is a long
//! wait: 256 KiB take 400 ms at 5 Mbit/s. So the window follows the line: it grows while a piece arrives about as soon as the
//! quickest ever did, as then nothing lay before it, and shrinks when it took longer than that and a little more. TCP Vegas and FAST do the same.
//! The rate isn't asked for. A window made of a measured rate made itself smaller and smaller here, as what was measured was the window.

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

/// How long data may lie before the narrowest place, in µs: a tenth of the way there and back, within these.
const REST: (u64, u64) = (1_000, 1_500);
/// The shortest time counts for so long, twice at most: the way may have become a longer one.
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

pub struct Flow {
    sent: VecDeque<Sent>,
    left: u64,
    arrived: u64,
    knows_step: bool,
    /// The shortest time there and back in µs, now and in the time before, and when now began.
    least: [u64; 2],
    least_since: u64,
    /// A round ends when something arrives that left after this much had arrived. The shortest time in it, and whether the window was
    /// ever used up: if not, it says nothing about the line that nothing waited.
    round_ends: u64,
    low: u64,
    was_full: bool,
    /// When it began, and what had arrived by then.
    round_since: (u64, u64),
    /// Nothing ever waited yet.
    is_starting: bool,
    /// For so many rounds half of the window, to see how short the way is when little lies on it: what leaves in the first is heard of in
    /// the second.
    rests: u8,
    window: usize,
}

impl Flow {
    pub fn new() -> Flow {
        Flow {
            sent: VecDeque::new(),
            left: 0,
            arrived: 0,
            knows_step: false,
            least: [u64::MAX; 2],
            least_since: 0,
            round_ends: 0,
            low: u64::MAX,
            was_full: false,
            round_since: (0, 0),
            is_starting: true,
            rests: 0,
            window: FIRST,
        }
    }

    /// How much may be on its way.
    pub fn window(&self) -> usize {
        let window = if self.rests > 0 {
            self.window / 2
        } else {
            self.window
        };
        window.max(if self.knows_step { LEAST } else { OLD_LEAST })
    }

    /// How much one frame may have. A key waits for the one before it, too.
    pub fn piece(&self, most: usize) -> usize {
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
        self.knows_step |= count > 0 && count < OLD_STEP;
        let mut last = None;
        while self.sent.front().is_some_and(|it| it.end <= self.arrived) {
            last = self.sent.pop_front();
        }
        if let Some(it) = last {
            self.learn(&it, now);
        }
        true
    }

    fn learn(&mut self, it: &Sent, now: u64) {
        let took = now.saturating_sub(it.at).max(1);
        self.least[0] = self.least[0].min(took);
        self.low = self.low.min(took);
        self.was_full |= it.is_full;
        if it.had < self.round_ends {
            return;
        }
        // The first that left after all of the round before had arrived.
        self.round_ends = self.left;
        let (low, was_full) = (self.low, self.was_full);
        (self.low, self.was_full) = (u64::MAX, false);
        let (since, had) = std::mem::replace(&mut self.round_since, (now, self.arrived));
        // The shortest time is that of a key. A piece is longer and is told of in steps, and on a slow line that takes a while and isn't
        // waiting. While too little is on its way this comes out too long, and lets the window grow.
        let pass =
            now.saturating_sub(since) * (PIECE_LEAST + STEP) as u64 / (self.arrived - had).max(1);
        let was_resting = self.rests > 0;
        self.rests = self.rests.saturating_sub(1);
        if was_full && !was_resting {
            self.fit(low, pass);
        }
        if now.saturating_sub(self.least_since) > REMEMBER {
            self.least = [u64::MAX, self.least[0]];
            self.least_since = now;
            self.rests = 2;
        }
    }

    /// Fits the window to a round in which each piece took `low` or longer, of which `pass` can't be helped.
    fn fit(&mut self, low: u64, pass: u64) {
        let least = self.least[0].min(self.least[1]);
        let wanted = least + (least / 10).clamp(REST.0, REST.1) + pass.min(least + REST.1);
        self.is_starting &= low <= wanted;
        // By so many parts of 1024.
        let part = if self.is_starting {
            2048
        } else if low <= wanted {
            (wanted * 1024 / low).clamp(1024 + 64, 2048)
        } else {
            (wanted * 1024 / low).max(768)
        };
        self.window = (self.window * part as usize / 1024).clamp(LEAST, MOST);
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
                assert!(got > can * 8 / 10, "{way} {rate}: {got} of {can}");
                // With what is on its way anyhow, and the least that has to be.
                let most = way + way / 2 + 6_000 + 5 * LEAST as u64 * 1_000_000 / rate;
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
