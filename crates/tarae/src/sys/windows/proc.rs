//! The processes below a program, as `sys/proc.rs` has them.
//!
//! This is only about what a program has running now. What ends with a session is its job object, see `pty.rs`: Windows
//! doesn't give an orphan another parent, so a walk along the parents misses those whose parent has gone.

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

use tarae_ring::call;
use tarae_ring::windows::{Handle, Owned, PROCESS_QUERY_LIMITED_INFORMATION, Process};
use tarae_vt::lists::{self, Grow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// Microseconds since the Unix epoch.
    pub started_us: u64,
}

/// Every live process as (parent, process), in the order of the parents. One look for whoever asks about several
/// programs.
pub struct Processes(Vec<(i32, i32)>);

/// `PROCESSENTRY32W`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    name: [u16; 260],
}

impl Processes {
    pub fn now() -> Processes {
        const PROCESSES: u32 = 2;
        let mut all = Vec::new();
        let look = call!("kernel32.dll", "CreateToolhelp32Snapshot", (PROCESSES => u32, 0 => u32) -> Handle);
        let Ok(look) = Owned::new(look, "a look at the processes") else {
            return Processes(all);
        };
        let mut entry = Entry {
            size: size_of::<Entry>() as u32,
            usage: 0,
            pid: 0,
            heap: 0,
            module: 0,
            threads: 0,
            parent: 0,
            priority: 0,
            flags: 0,
            name: [0; 260],
        };
        let mut more = call!("kernel32.dll", "Process32FirstW", (look.raw() => Handle, &mut entry => *mut Entry) -> i32);
        while more != 0 {
            all.put((entry.parent as i32, entry.pid as i32));
            more = call!("kernel32.dll", "Process32NextW", (look.raw() => Handle, &mut entry => *mut Entry) -> i32);
        }
        lists::sort_by_key(&mut all, |it| it.0);
        Processes(all)
    }

    /// Those below `root`, at any depth. `root` itself is not included.
    pub fn below(&self, root: i32) -> Vec<Proc> {
        let mut out = Vec::new();
        // A number is given again once its process is gone, and a child keeps the number of its parent. So whoever is
        // older than its parent has another one.
        let mut stack = vec![(root, stamp(root).unwrap_or(0))];
        while let Some((parent, since)) = stack.pop() {
            let first = self.0.partition_point(|it| it.0 < parent);
            for &(_, pid) in self.0[first..].iter().take_while(|it| it.0 == parent) {
                if pid == root || out.iter().any(|it: &Proc| it.pid == pid) {
                    continue;
                }
                let Some(started) = stamp(pid).filter(|it| *it >= since) else {
                    continue;
                };
                out.put(Proc {
                    pid,
                    ppid: parent,
                    started_us: started.saturating_sub(EPOCH) / 10,
                });
                stack.put((pid, started));
            }
        }
        out
    }
}

/// 1970 in units of 100 nanoseconds since 1601.
const EPOCH: u64 = 116_444_736_000_000_000;

/// Tells a live process of this user from a later one with its number. Only good for comparing.
pub fn stamp(pid: i32) -> Option<u64> {
    let process = Process::open(pid as u32, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    // One that has ended is there as long as somebody has a handle, as the keeper does.
    if process.has_ended() {
        return None;
    }
    process.started().ok()
}

/// Whether `pid` was started by `root`, or by something that `root` started.
pub fn is_below(pid: i32, root: i32) -> bool {
    Processes::now().below(root).iter().any(|it| it.pid == pid)
}

/// The process at the other end of a connected socket.
pub fn peer(stream: &UnixStream) -> Option<i32> {
    /// `SIO_AF_UNIX_GETPEERPID`.
    const PEER_PID: u32 = 0x5800_0100;
    let socket = stream.as_raw_fd() as Handle - 1;
    let (mut pid, mut filled) = (0u32, 0u32);
    let failed = call!("ws2_32.dll", "WSAIoctl",
        (socket => Handle, PEER_PID => u32, 0 => usize, 0 => u32, &mut pid => *mut u32, 4 => u32,
         &mut filled => *mut u32, 0 => usize, 0 => usize) -> i32);
    (failed == 0 && pid != 0).then_some(pid as i32)
}
