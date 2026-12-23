//! What is on its way to a keeper: whole frames, in order, of which the socket may have taken a part of the first.
//! `proof/queue` proves that no byte is lost, doubled or put in another's place.

use std::collections::VecDeque;

use crate::wire::to_keeper;

pub struct Queue {
    /// Oldest first, none of them empty.
    frames: VecDeque<Vec<u8>>,
    /// How much of the first one is sent. Less than all of it.
    sent: usize,
    /// The bytes in `frames`, without `sent`.
    left: usize,
}

impl Queue {
    pub fn new() -> Queue {
        Queue {
            frames: VecDeque::new(),
            sent: 0,
            left: 0,
        }
    }

    pub fn left(&self) -> usize {
        self.left
    }

    /// `frame` is not empty.
    pub fn push(&mut self, frame: Vec<u8>) {
        self.left += frame.len();
        self.frames.push_back(frame);
    }

    /// What is to be sent next, unless there is nothing.
    pub fn next(&self) -> Option<&[u8]> {
        let frame = self.frames.front()?;
        Some(&frame[self.sent..])
    }

    /// The first `count` bytes of `next` are sent.
    pub fn advance(&mut self, count: usize) {
        let Some(frame) = self.frames.front() else {
            return;
        };
        let whole = frame.len();
        self.sent += count;
        self.left -= count;
        if self.sent == whole {
            self.frames.pop_front();
            self.sent = 0;
        }
    }

    /// Takes back the last frame if it is a size, and nothing of it is sent.
    pub fn take_back_size(&mut self) {
        if self.frames.len() == 1 && self.sent > 0 {
            return;
        }
        let Some(last) = self.frames.back() else {
            return;
        };
        let kind = last[0];
        if kind == to_keeper::RESIZE || kind == to_keeper::RESIZE_PIXELS {
            self.left -= last.len();
            self.frames.pop_back();
        }
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.sent = 0;
        self.left = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the plainest way to keep the same: every byte with the number of its frame.
    #[test]
    fn any_order_of_calls_sends_every_frame_whole_and_once() {
        let mut seed = 88_172_645_463_325_252_u64;
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let mut queue = Queue::new();
        let mut plain: Vec<(u64, u8)> = Vec::new();
        let mut whole = 0; // the length of the last frame
        for number in 0..300_000 {
            match random(8) {
                0..=2 => {
                    let mut frame = vec![random(5) as u8 + 1];
                    frame.extend((0..random(6)).map(|_| random(256) as u8));
                    plain.extend(frame.iter().map(|byte| (number, *byte)));
                    whole = frame.len();
                    queue.push(frame);
                }
                3 => {
                    if let Some(&(last, _)) = plain.last() {
                        let from = plain.iter().position(|(n, _)| *n == last).unwrap();
                        let is_size =
                            [to_keeper::RESIZE, to_keeper::RESIZE_PIXELS].contains(&plain[from].1);
                        if plain.len() - from == whole && is_size {
                            plain.truncate(from);
                            whole = match plain.last() {
                                Some((last, _)) => queue_length(&queue, *last, &plain),
                                None => 0,
                            };
                        }
                    }
                    queue.take_back_size();
                }
                4 if random(200) == 0 => {
                    plain.clear();
                    queue.clear();
                }
                _ => {
                    if let Some(next) = queue.next() {
                        assert!(!next.is_empty());
                        let count = random(next.len() as u64 + 1) as usize;
                        assert!(next.iter().eq(plain[..next.len()].iter().map(|(_, b)| b)));
                        queue.advance(count);
                        plain.drain(..count);
                    }
                }
            }
            assert_eq!(queue.left(), plain.len());
            assert_eq!(queue.next().is_none(), plain.is_empty());
        }
    }

    /// The whole length of the last frame, also when a part of it is sent.
    fn queue_length(queue: &Queue, last: u64, plain: &[(u64, u8)]) -> usize {
        let here = plain.iter().filter(|(n, _)| *n == last).count();
        let sent = if here == plain.len() { queue.sent } else { 0 };
        here + sent
    }
}
