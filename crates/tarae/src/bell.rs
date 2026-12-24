//! Wakes whoever follows all the sessions at once, so that nobody has to look at them again and again.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::sys::{c, start};
use tarae_vt::lists::Grow;

#[derive(Default)]
pub struct Bell {
    listeners: Mutex<Vec<Arc<Line>>>,
}

struct Line {
    /// There is a byte in the pipe, or about to be: one is enough, and the pipe is never full.
    rung: AtomicBool,
    pipe: File,
}

/// Hears each ring since it was made, several of them perhaps as one.
pub struct Listener {
    bell: Arc<Bell>,
    line: Arc<Line>,
    pipe: File,
}

impl Bell {
    fn listeners(&self) -> MutexGuard<'_, Vec<Arc<Line>>> {
        self.listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Something can be seen now that couldn't before. To be called after that is so.
    pub fn ring(&self) {
        for line in self.listeners().iter() {
            if !line.rung.swap(true, Ordering::SeqCst) {
                let _ = (&line.pipe).write(b"!");
            }
        }
    }

    pub fn listen(self: &Arc<Bell>) -> io::Result<Listener> {
        let (ours, theirs) = start::pipe()?;
        let line = Arc::new(Line {
            rung: AtomicBool::new(false),
            pipe: File::from(theirs),
        });
        self.listeners().put(Arc::clone(&line));
        Ok(Listener {
            bell: Arc::clone(self),
            line,
            pipe: File::from(ours),
        })
    }
}

impl Listener {
    /// Waits for a ring, for something to read from `caller`, or for `patience`, if there is any, to end. Whoever looks at
    /// the sessions after this sees what the rings were for.
    pub fn wait(&mut self, caller: &UnixStream, patience: Option<Duration>) {
        let on = |fd| c::pollfd {
            fd,
            events: c::POLLIN,
            revents: 0,
        };
        let mut fds = [on(self.pipe.as_raw_fd()), on(caller.as_raw_fd())];
        // Rounded up, or the last part of a millisecond would be spent awake.
        let millis = patience.map_or(-1, |it| it.as_millis().min(1 << 30) as i32 + 1);
        // SAFETY: the array is valid for its length.
        let ready = unsafe { c::poll(fds.as_mut_ptr(), fds.len() as c::nfds_t, millis) };
        if ready > 0 && fds[0].revents != 0 {
            let _ = self.pipe.read(&mut [0u8; 1]);
            // Before the look at the sessions: a ring from here on is for the next wait.
            self.line.rung.store(false, Ordering::SeqCst);
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.bell
            .listeners()
            .retain(|line| !Arc::ptr_eq(line, &self.line));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::time::Instant;

    #[test]
    fn no_ring_is_lost_and_many_are_one() {
        let bell = Arc::new(Bell::default());
        let (caller, other) = UnixStream::pair().unwrap();
        let mut listener = bell.listen().unwrap();
        for _ in 0..100_000 {
            bell.ring();
        }
        listener.wait(&caller, None);
        let began = Instant::now();
        listener.wait(&caller, Some(Duration::from_millis(30)));
        assert!(began.elapsed() >= Duration::from_millis(30));

        // Each number has to be seen without another ring after it.
        let number = Arc::new(AtomicU32::new(0));
        let seen = Arc::new(AtomicU32::new(0));
        let ringer = {
            let (bell, number, seen) = (Arc::clone(&bell), Arc::clone(&number), Arc::clone(&seen));
            std::thread::spawn(move || {
                for n in 1..=20_000 {
                    number.store(n, Ordering::SeqCst);
                    bell.ring();
                    while n % 7 == 0 && seen.load(Ordering::SeqCst) < n {
                        std::thread::yield_now();
                    }
                }
            })
        };
        while seen.load(Ordering::SeqCst) < 20_000 {
            listener.wait(&caller, Some(Duration::from_secs(10)));
            let now = number.load(Ordering::SeqCst);
            assert!(now > 0);
            seen.store(now, Ordering::SeqCst);
        }
        ringer.join().unwrap();

        drop(other);
        listener.wait(&caller, None);
        drop(listener);
        assert!(bell.listeners().is_empty());
        bell.ring();
    }
}
