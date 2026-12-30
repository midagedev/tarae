//! Whether something is halfway in this daemon that would be lost with it: a prompt between its text and its Enter, a program whose
//! caller hasn't heard of it yet. A daemon that is asked to stop when that is quiet waits for it, and begins nothing else then.

use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tarae_vt::lists::{self, Grow};

struct Now {
    /// How many things are.
    count: usize,
    /// This daemon ends, so nothing begins any more.
    ends: bool,
    /// The connections on which people type.
    typing: Vec<(u64, UnixStream)>,
    next: u64,
}

static NOW: Mutex<Now> = Mutex::new(Now {
    count: 0,
    ends: false,
    typing: Vec::new(),
    next: 0,
});

fn now() -> MutexGuard<'static, Now> {
    NOW.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Until this is dropped the daemon doesn't stop, if it was asked to do that in a quiet moment.
pub struct Halfway(());

impl Drop for Halfway {
    fn drop(&mut self) {
        now().count -= 1;
    }
}

/// `None` if the daemon is about to end: there is no time left to begin anything.
pub fn try_begin() -> Option<Halfway> {
    let mut now = now();
    if now.ends {
        return None;
    }
    now.count += 1;
    Some(Halfway(()))
}

/// Doesn't come back if the daemon ends. Also for a thread of a program that has the daemon in it.
pub fn begin() -> Halfway {
    loop {
        if let Some(it) = try_begin() {
            return it;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Waits for all that is halfway, and then lets nothing begin.
pub fn end(patience: Duration) -> bool {
    let deadline = Instant::now() + patience;
    let mut it = now();
    while it.count > 0 && !it.ends {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        drop(it);
        std::thread::sleep(left.min(Duration::from_millis(5)));
        it = now();
    }
    !std::mem::replace(&mut it.ends, true)
}

/// It was asked to end, and can't after all.
pub fn go_on() {
    now().ends = false;
}

/// Somebody types over this connection until `types_no_more`.
pub fn types(stream: &UnixStream) -> Option<u64> {
    let stream = stream.try_clone().ok()?;
    let mut now = now();
    now.next += 1;
    let id = now.next;
    now.typing.put((id, stream));
    Some(id)
}

pub fn types_no_more(id: Option<u64>) {
    lists::keep(&mut now().typing, |(it, _)| Some(*it) != id);
}

/// Hangs up on whoever is attached, but goes on reading: their side closes then, and all that was typed before that has come. Says
/// whether all have closed.
pub fn hang_up(patience: Duration) -> bool {
    for (_, stream) in &now().typing {
        let _ = stream.shutdown(Shutdown::Write);
    }
    let deadline = Instant::now() + patience;
    while !now().typing.is_empty() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}
