//! What a program wrote faster than its screen could be drawn, kept from being overwritten in the ring.
//!
//! A ring is small, as every session that has written enough has all of it in memory. A burst can be larger: a terminal lets
//! through more in a second than the emulator takes in when the machine is busy. Copying is a hundred times faster than
//! drawing, so the thread that draws first copies what is there. That memory exists only while the screen is behind.

use tarae_ring::Reader;

/// A burst can get about this much ahead of the screen before anything is lost.
const MOST: usize = 16 << 20;

/// Bytes of the ring from the position `start` on.
#[derive(Default)]
pub struct Behind {
    start: u64,
    /// Not a queue: taking bytes in one by one is slower than the programs that this is for.
    bytes: Vec<u8>,
}

impl Behind {
    fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    /// Before the screen takes in what is at `pos`: copies what comes after it if that is much. `buf` is only room to work
    /// with, and `ring` is the ring's size.
    pub fn keep_up(&mut self, reader: &Reader, ring: u64, pos: u64, buf: &mut [u8]) {
        let ahead = reader.head().saturating_sub(pos);
        if ahead <= ring / 8 {
            if !self.bytes.is_empty() {
                *self = Behind::default();
            }
            return;
        }
        if self.bytes.is_empty() && ahead <= ring / 4 {
            return;
        }
        if pos < self.start || pos > self.end() {
            self.bytes.clear();
        }
        if self.bytes.is_empty() {
            self.start = pos;
        }
        // Whoever follows the output is a little behind the screen. The rest is moved seldom, as that costs, too.
        let done = pos.saturating_sub(self.start + ring / 2) as usize;
        if done as u64 > ring / 2 {
            self.bytes.drain(..done);
            self.start += done as u64;
        }
        while self.bytes.len() < MOST {
            match reader.read_at(self.end(), buf) {
                Ok(n) if n > 0 => self.bytes.extend_from_slice(&buf[..n]),
                // All of it, or the program was faster than even this: the screen comes to the gap in its time.
                _ => break,
            }
        }
    }

    pub fn read_at(&self, pos: u64, buf: &mut [u8]) -> Option<usize> {
        let at = usize::try_from(pos.checked_sub(self.start)?).ok()?;
        let part = self.bytes.get(at..)?;
        let n = part.len().min(buf.len());
        buf[..n].copy_from_slice(&part[..n]);
        (n > 0).then_some(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tarae_ring::{Backing, Layout, Writer};

    const RING: usize = 64 << 10;

    fn ring(name: &str) -> (Writer, Reader) {
        let path = std::env::temp_dir().join(format!("tarae-b-{}-{name}", std::process::id()));
        let backing = Backing::File { path };
        let _ = Writer::unlink(&backing);
        let layout = Layout {
            ring_bytes: RING,
            checkpoint_bytes: 4096,
        };
        let writer = Writer::create(&backing, layout).unwrap();
        let reader = Reader::open(&backing).unwrap();
        Writer::unlink(&backing).unwrap();
        (writer, reader)
    }

    /// Different at each position for longer than the ring.
    fn byte(pos: u64) -> u8 {
        (pos ^ (pos >> 8) ^ (pos >> 16)) as u8
    }

    fn write(writer: &mut Writer, count: usize) {
        let from = writer.head();
        let bytes: Vec<u8> = (from..from + count as u64).map(byte).collect();
        writer.write(&bytes);
    }

    #[test]
    fn a_burst_of_many_rings_is_read_whole_by_a_slow_screen_and_who_follows_it() {
        let (mut writer, reader) = ring("burst");
        let (mut behind, mut buf) = (Behind::default(), vec![0; 4096]);
        let read = |behind: &Behind, pos: u64, buf: &mut [u8]| {
            let n = reader
                .read_at(pos, buf)
                .ok()
                .or_else(|| behind.read_at(pos, buf))
                .expect("overwritten");
            assert!((pos..).zip(&buf[..n]).all(|(at, b)| *b == byte(at)));
            n as u64
        };
        let (mut pos, mut written) = (0, 0);
        while pos < 40 * RING as u64 {
            // Eight times as fast as the screen, for as long as that lasts.
            if written < 40 * RING {
                write(&mut writer, RING / 2);
                written += RING / 2;
            }
            behind.keep_up(&reader, RING as u64, pos, &mut buf);
            pos += read(&behind, pos, &mut buf);
            read(&behind, pos.saturating_sub(RING as u64 / 4), &mut buf);
        }
        behind.keep_up(&reader, RING as u64, pos, &mut buf);
        assert_eq!(
            behind.bytes.capacity(),
            0,
            "memory for a screen that is up to date"
        );
    }

    #[test]
    fn a_gap_is_told_and_what_follows_it_is_kept_again() {
        let (mut writer, reader) = ring("gap");
        let (mut behind, mut buf) = (Behind::default(), vec![0; 4096]);
        write(&mut writer, RING);
        behind.keep_up(&reader, RING as u64, 0, &mut buf);
        write(&mut writer, 3 * RING);
        behind.keep_up(&reader, RING as u64, 100, &mut buf);
        let gap = RING as u64;
        assert_eq!(behind.end(), gap);
        assert_eq!(behind.read_at(gap - 1, &mut buf), Some(1));
        assert_eq!(
            (
                behind.read_at(gap, &mut buf),
                reader.read_at(gap, &mut buf).is_err()
            ),
            (None, true)
        );

        let later = reader.oldest() + 10;
        behind.keep_up(&reader, RING as u64, later, &mut buf);
        write(&mut writer, RING);
        assert!(reader.read_at(later, &mut buf).is_err());
        assert_eq!(behind.read_at(later, &mut buf), Some(4096));
        assert_eq!(buf[0], byte(later));
        assert_eq!(behind.read_at(later - 1, &mut buf), None);
    }

    #[test]
    fn it_does_not_grow_for_ever() {
        let (mut writer, reader) = ring("most");
        let (mut behind, mut buf) = (Behind::default(), vec![0; 4096]);
        for _ in 0..2 * MOST / RING {
            write(&mut writer, RING);
            behind.keep_up(&reader, RING as u64, 0, &mut buf);
        }
        assert!((MOST..MOST + 4096).contains(&behind.bytes.len()));
    }
}
