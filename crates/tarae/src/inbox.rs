//! What has arrived from the other side and is not done yet. The bytes come in any pieces, the frames go out whole.
//! `proof/wire` proves that the pieces make no difference.

use crate::wire::{Parsed, parse};

#[derive(Default)]
pub struct Inbox {
    bytes: Vec<u8>,
    /// How much of `bytes` went out as frames.
    at: usize,
}

impl Inbox {
    pub fn receive(&mut self, bytes: &[u8]) {
        self.bytes.drain(..self.at);
        self.at = 0;
        self.bytes.extend_from_slice(bytes);
    }

    /// The next frame, which then counts as done, or why there is none.
    pub fn next(&mut self) -> Parsed<'_> {
        let parsed = parse(&self.bytes[self.at..]);
        if let Parsed::Frame { used, .. } = &parsed {
            self.at += *used;
        }
        parsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::frame;

    #[test]
    fn frames_are_the_same_however_the_bytes_are_cut() {
        let mut seed = 88_172_645_463_325_252_u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % below
        };
        for _ in 0..2_000 {
            let mut stream = Vec::new();
            let mut sent = Vec::new();
            for _ in 0..random(12) {
                let payload: Vec<u8> = (0..random(40)).map(|_| random(256) as u8).collect();
                let kind = random(256) as u8;
                frame(kind, &payload, &mut stream);
                sent.push((kind, payload));
            }
            let mut heard = Vec::new();
            let mut inbox = Inbox::default();
            let mut rest = &stream[..];
            while !rest.is_empty() {
                let (piece, others) = rest.split_at((1 + random(60)).min(rest.len()));
                inbox.receive(piece);
                // Whoever listens may also stop in between, and go on after more has come.
                while random(8) > 0
                    && let Parsed::Frame { kind, payload, .. } = inbox.next()
                {
                    heard.push((kind, payload.to_vec()));
                }
                rest = others;
            }
            while let Parsed::Frame { kind, payload, .. } = inbox.next() {
                heard.push((kind, payload.to_vec()));
            }
            assert_eq!(heard, sent);
            assert!(matches!(inbox.next(), Parsed::NeedMore));
        }
    }
}
