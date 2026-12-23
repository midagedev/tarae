//! Input that a keeper has and the program hasn't taken, and how much of it the daemon still believes to be there.
//! `proof/held` proves that it goes to the program once and in order, and that the daemon's count comes out right.

use std::collections::VecDeque;

use crate::wire;

/// An emptied queue larger than this is given back.
const KEPT: usize = 64 << 10;

#[derive(Default)]
pub struct Held {
    /// Oldest first.
    bytes: VecDeque<u8>,
    /// How much of what this daemon sent is gone from here without the daemon having been told. Less than
    /// `wire::TAKEN_STEP`.
    unsaid: usize,
}

impl Held {
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        // `extend` would do, but its contract in Rattle's library says nothing about the result.
        self.bytes.append(&mut VecDeque::from(bytes.to_vec()));
    }

    /// What goes to the program next.
    pub fn next(&self) -> &[u8] {
        self.bytes.as_slices().0
    }

    /// The program took the first `count` bytes of `next`. What to tell the daemon with `TAKEN`, if it is time to.
    pub fn advance(&mut self, count: usize) -> Option<u32> {
        self.bytes.drain(..count);
        if self.bytes.is_empty() && self.bytes.capacity() > KEPT {
            self.bytes = VecDeque::new();
        }
        self.gone(count)
    }

    /// Nobody will read what is here. What to tell the daemon, as with `advance`.
    pub fn give_up(&mut self) -> Option<u32> {
        let count = self.bytes.len();
        self.bytes = VecDeque::new();
        self.gone(count)
    }

    /// Input of `count` bytes came and went without being kept. What to tell the daemon, as with `advance`.
    pub fn gone(&mut self, count: usize) -> Option<u32> {
        self.unsaid += count;
        if self.unsaid < wire::TAKEN_STEP {
            return None;
        }
        let said = self.unsaid as u32;
        self.unsaid = 0;
        Some(said)
    }

    /// Another daemon is there. What to tell it with `HOLDS`.
    pub fn greet(&mut self) -> u32 {
        self.unsaid = 0;
        self.bytes.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that counts as `Link` does, and a program that reads what it likes.
    #[test]
    fn the_program_gets_every_byte_and_the_daemon_knows_how_many() {
        let mut seed = 88_172_645_463_325_252_u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % below
        };
        let mut held = Held::default();
        let (mut sent, mut typed) = (Vec::new(), Vec::new());
        let mut unread = 0;
        for number in 0..100_000_usize {
            match random(100) {
                0 => unread = held.greet() as usize,
                1..40 => {
                    let bytes: Vec<u8> = (0..random(3_000)).map(|n| (n ^ number) as u8).collect();
                    sent.extend_from_slice(&bytes);
                    unread += bytes.len();
                    held.push(&bytes);
                }
                _ => {
                    let count = random(held.next().len().min(3_000) + 1);
                    typed.extend_from_slice(&held.next()[..count]);
                    unread -= held.advance(count).map_or(0, |said| said as usize);
                }
            }
            assert!(held.is_empty() || !held.next().is_empty());
            assert_eq!(held.len(), sent.len() - typed.len());
            assert!((held.len()..held.len() + wire::TAKEN_STEP).contains(&unread));
        }
        assert!(typed == sent[..typed.len()]);
        unread -= held.give_up().map_or(0, |said| said as usize);
        assert!(held.is_empty() && unread < wire::TAKEN_STEP);
    }
}
