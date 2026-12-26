//! The processes below a program, read from the OS.
//!
//! This is how tarae knows an agent is busy when the agent does not say so: a build, a test run or a `sleep` the
//! turn started is a live descendant. An agent's permanent helpers (language servers, MCP servers) are
//! descendants too, which is why every entry carries when it started: the caller compares against the moment a
//! prompt was submitted.

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

use tarae_vt::lists::Grow;

use super::c;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// Microseconds since the Unix epoch.
    pub started_us: u64,
}

/// Every live process, in the order of the parents. Reading that costs a call for each process, so whoever asks about several programs
/// reads it once.
///
/// A process forked during the read may be missing; the caller polls.
pub struct Processes(Vec<Proc>);

impl Processes {
    pub fn now() -> Processes {
        Processes::of(table())
    }

    fn of(mut all: Vec<Proc>) -> Processes {
        all.sort_by_key(|p| p.ppid);
        Processes(all)
    }

    /// Those below `root`, at any depth. `root` itself is not included.
    pub fn below(&self, root: i32) -> Vec<Proc> {
        below(root, &self.0)
    }
}

fn below(root: i32, all: &[Proc]) -> Vec<Proc> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        let first = all.partition_point(|p| p.ppid < pid);
        for child in all[first..].iter().take_while(|p| p.ppid == pid) {
            // A pid that is its own ancestor cannot happen in a consistent table, but the table is not a
            // snapshot; never loop on it.
            if child.pid != root && !out.iter().any(|p: &Proc| p.pid == child.pid) {
                out.put(*child);
                stack.put(child.pid);
            }
        }
    }
    out
}

/// The process that listens at the other end of a connected socket.
#[cfg(target_os = "macos")]
pub fn peer(stream: &UnixStream) -> Option<i32> {
    let mut pid: c::pid_t = 0;
    let mut len = size_of::<c::pid_t>() as u32;
    let fd = stream.as_raw_fd();
    // SAFETY: the out-pointer is valid for `len` bytes.
    let rc = unsafe {
        c::getsockopt(
            fd,
            c::SOL_LOCAL,
            c::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut len,
        )
    };
    (rc == 0 && pid > 0).then_some(pid)
}

/// The process that listens at the other end of a connected socket.
#[cfg(target_os = "linux")]
pub fn peer(stream: &UnixStream) -> Option<i32> {
    // SAFETY: zeroed ucred is valid; the kernel writes at most `len` bytes.
    unsafe {
        let mut cred: c::ucred = std::mem::zeroed();
        let mut len = size_of::<c::ucred>() as c::socklen_t;
        let rc = c::getsockopt(
            stream.as_raw_fd(),
            c::SOL_SOCKET,
            c::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        );
        (rc == 0 && cred.pid > 0).then_some(cred.pid)
    }
}

/// The parent of a live process of this user.
#[cfg(target_os = "macos")]
pub fn parent(pid: i32) -> Option<i32> {
    info(pid).map(|p| p.ppid)
}

/// The parent of a live process of this user.
#[cfg(target_os = "linux")]
pub fn parent(pid: i32) -> Option<i32> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    parse_stat(&stat).map(|(ppid, _)| ppid)
}

/// Tells a live process of this user from a later one with its number. Only good for comparing.
#[cfg(target_os = "macos")]
pub fn stamp(pid: i32) -> Option<u64> {
    info(pid).map(|p| p.started_us)
}

/// Tells a live process of this user from a later one with its number. Only good for comparing.
#[cfg(target_os = "linux")]
pub fn stamp(pid: i32) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let path = format!("/proc/{pid}");
    // SAFETY: getuid has no preconditions.
    if std::fs::metadata(&path).ok()?.uid() != unsafe { c::getuid() } {
        return None;
    }
    let stat = std::fs::read(format!("{path}/stat")).ok()?;
    // One that has ended stays in the table until its parent asks about it.
    let state = after_name(&stat)?.trim_start().bytes().next();
    if matches!(state, Some(b'Z' | b'X')) {
        return None;
    }
    parse_stat(&stat).map(|(_, started)| started)
}

/// Whether `pid` was started by `root`, or by something that `root` started.
pub fn is_below(pid: i32, root: i32) -> bool {
    let mut at = pid;
    // Numbers can be given again between two looks, so this could go round in a circle.
    for _ in 0..256 {
        match parent(at) {
            Some(parent) if parent == root => return true,
            Some(parent) if parent > 1 => at = parent,
            _ => return false,
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn info(pid: i32) -> Option<Proc> {
    // SAFETY: zeroed is a valid proc_bsdinfo, and the kernel writes at most its size.
    let mut info: c::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<c::proc_bsdinfo>() as std::ffi::c_int;
    // SAFETY: the out-pointer is valid for `size` bytes.
    let n = unsafe { c::proc_pidinfo(pid, c::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    // Other users' processes answer nothing; they cannot be descendants of ours.
    (n == size).then(|| Proc {
        pid,
        ppid: info.pbi_ppid as i32,
        started_us: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
    })
}

/// What the system calls a process, also one of another user.
#[cfg(target_os = "macos")]
pub fn name(pid: i32) -> Option<String> {
    // Its `pbsi_comm`, a name of up to 16 bytes, comes after four numbers.
    let mut info = [0u32; 16];
    let size = size_of_val(&info) as std::ffi::c_int;
    let into = info.as_mut_ptr().cast();
    // SAFETY: the out-pointer is valid for `size` bytes.
    if unsafe { c::proc_pidinfo(pid, c::PROC_PIDT_SHORTBSDINFO, 0, into, size) } != size {
        return None;
    }
    let bytes: Vec<u8> = info[4..8].iter().flat_map(|it| it.to_ne_bytes()).collect();
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

#[cfg(target_os = "linux")]
pub fn name(pid: i32) -> Option<String> {
    let name = std::fs::read(format!("/proc/{pid}/comm")).ok()?;
    Some(String::from_utf8_lossy(&name).trim_end().to_owned())
}

#[cfg(target_os = "macos")]
fn table() -> Vec<Proc> {
    // SAFETY: a null buffer asks for the count.
    let count = unsafe { c::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    // Room for processes born between the two calls.
    let mut pids = vec![0 as c::pid_t; count as usize + 64];
    let bytes = (pids.len() * size_of::<c::pid_t>()) as std::ffi::c_int;
    // SAFETY: the buffer is valid for `bytes`.
    let filled = unsafe { c::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if filled <= 0 {
        return Vec::new();
    }
    pids.truncate(filled as usize);
    pids.into_iter().filter_map(info).collect()
}

#[cfg(target_os = "linux")]
fn table() -> Vec<Proc> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let boot_us = boot_time_us();
    // SAFETY: sysconf has no preconditions.
    let ticks = unsafe { c::sysconf(c::_SC_CLK_TCK) }.max(1) as u64;
    let mut out = Vec::new();
    for entry in dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read(entry.path().join("stat")) else {
            continue;
        };
        if let Some((ppid, start_ticks)) = parse_stat(&stat) {
            out.put(Proc {
                pid,
                ppid,
                started_us: boot_us + start_ticks * 1_000_000 / ticks,
            });
        }
    }
    out
}

/// What a `/proc/<pid>/stat` line has after the program's name. That sits in parentheses and can be any bytes, also `)`,
/// spaces and, as Linux cuts it, half a character. So it ends at the last `)`.
#[cfg(any(target_os = "linux", test))]
fn after_name(stat: &[u8]) -> Option<&str> {
    let end = stat.iter().rposition(|&byte| byte == b')')?;
    std::str::from_utf8(&stat[end + 1..]).ok()
}

/// `ppid` and `starttime` from a `/proc/<pid>/stat` line.
#[cfg(any(target_os = "linux", test))]
fn parse_stat(stat: &[u8]) -> Option<(i32, u64)> {
    let mut fields = after_name(stat)?.split_ascii_whitespace();
    // After the name: state(3) ppid(4) … starttime(22).
    let ppid = fields.nth(1)?.parse().ok()?;
    let start = fields.nth(17)?.parse().ok()?;
    Some((ppid, start))
}

#[cfg(target_os = "linux")]
fn boot_time_us() -> u64 {
    std::fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("btime ")?.trim().parse::<u64>().ok())
        })
        .unwrap_or(0)
        * 1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn a_grandchild_is_found_and_gone_once_it_exits() {
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64;
        let mut sh = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & wait"])
            .stdin(Stdio::null())
            .spawn()
            .expect("sh");
        let me = std::process::id() as i32;
        let descendants = |root| Processes::now().below(root);
        let found = (0..200).find_map(|_| {
            let all = descendants(me);
            let child = all.iter().find(|p| p.pid == sh.id() as i32)?;
            let grand = all.iter().find(|p| p.ppid == child.pid)?;
            Some((*child, *grand))
        });
        let (child, grand) = found.unwrap_or_else(|| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            panic!("no grandchild below {me}: {:?}", descendants(me))
        });
        assert_eq!(child.ppid, me);
        // Start times are what tell a turn's work from a permanent helper; one second of slack for clock grain.
        assert!(
            grand.started_us + 1_000_000 >= before,
            "{grand:?} vs {before}"
        );

        // SAFETY: signals the two processes this test started.
        unsafe {
            c::kill(grand.pid, c::SIGKILL);
        }
        sh.wait().expect("wait");
        assert!(
            descendants(me)
                .iter()
                .all(|p| p.pid != grand.pid && p.pid != child.pid)
        );
    }

    #[test]
    fn a_table_with_a_cycle_does_not_loop() {
        let all = vec![
            Proc {
                pid: 2,
                ppid: 1,
                started_us: 0,
            },
            Proc {
                pid: 3,
                ppid: 2,
                started_us: 0,
            },
            Proc {
                pid: 1,
                ppid: 3,
                started_us: 0,
            },
            Proc {
                pid: 9,
                ppid: 8,
                started_us: 0,
            },
        ];
        let mut pids: Vec<i32> = Processes::of(all).below(1).iter().map(|p| p.pid).collect();
        pids.sort_unstable();
        assert_eq!(pids, [2, 3]);
    }

    #[test]
    fn a_stat_line_with_parentheses_in_the_name_parses() {
        let line =
            b"4242 (a b) c)) S 17 4242 4242 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 1 0 987654 1 2";
        assert_eq!(parse_stat(line), Some((17, 987_654)));
        assert_eq!(parse_stat(b"garbage"), None);
    }

    /// Linux keeps 15 bytes of a name, so it can end within a character.
    #[test]
    fn a_stat_line_with_half_a_character_in_the_name_parses() {
        let line = b"4242 (a-\xea\xb0\x80\xea\xb0\x80\xea\xb0\x80\xea\xb0\x80\xea) S 17 4242 4242 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 1 0 987654 1 2";
        assert_eq!(parse_stat(line), Some((17, 987_654)));
    }
}
