//! Ending a daemon that answers nobody, and never anybody else. What is somebody else's here is a program that the test has started.

use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tarae::client::{Client, Said, Silent, has_holder};

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Home {
        let dir = PathBuf::from(format!("/tmp/tarae-s{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Home(dir)
    }

    fn cmd(&self, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_tarae"))
            .args(args)
            .env("TARAE_HOME", &self.0)
            .env_remove("TARAE_SESSION")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success(), said)
    }

    fn get(&self, of: &[&str], key: &str) -> i32 {
        let said = self.cmd(of).1;
        let value: serde_json::Value = serde_json::from_str(&said).unwrap();
        value[key].as_i64().unwrap() as i32
    }

    fn ask(&self) -> io::Result<Said> {
        Client::connect_to(&self.0.join("daemon.sock"))?.info(Duration::from_millis(300))
    }

    fn silent(&self) -> Silent {
        match self.ask().unwrap() {
            Said::Silent(it) => it,
            Said::Info(it) => panic!("it said {it}"),
        }
    }

    /// A session, and the daemon that has it.
    fn begin(&self) -> (String, i32) {
        let (good, id) = self.cmd(&["run", "--", "/bin/sleep", "60"]);
        assert!(good);
        (id, self.get(&["daemon", "info"], "pid"))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.cmd(&["rm", "1", "--force"]);
        self.cmd(&["daemon", "stop"]);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Somebody else's program, whose number the lock file has.
struct Stranger(Child);

impl Stranger {
    fn noted_in(home: &Path) -> Stranger {
        let child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        std::fs::write(home.join("daemon.lock"), child.id().to_string()).unwrap();
        Stranger(child)
    }

    fn is_well(&mut self) -> bool {
        // A signal that was sent has done its work by then.
        std::thread::sleep(Duration::from_millis(200));
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Stranger {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A daemon that stands still, and so answers nobody. It goes on at the end, or a test that fails would wait for it for ever.
struct Still(i32);

impl Still {
    fn new(daemon: i32) -> Still {
        signal(daemon, libc::SIGSTOP);
        Still(daemon)
    }
}

impl Drop for Still {
    fn drop(&mut self) {
        // SAFETY: as in `signal`. It does nothing to a process that runs.
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}

fn signal(pid: i32, signal: i32) {
    // SAFETY: kill has no preconditions. It is a daemon that a test here started.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

fn is_gone(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    // SAFETY: as above, and it sends nothing.
    while unsafe { libc::kill(pid, 0) } == 0 {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn the_daemon_that_was_asked_is_ended_and_not_whom_the_lock_file_names() {
    let home = Home::new("asked");
    let (id, daemon) = home.begin();
    let program = home.get(&["get", &id], "pid");
    let mut stranger = Stranger::noted_in(&home.0);
    assert!(matches!(home.ask(), Ok(Said::Info(_))));

    let _still = Still::new(daemon);
    assert!(home.silent().end().unwrap());
    assert!(is_gone(daemon));
    assert!(stranger.is_well());
    assert_eq!(home.get(&["get", &id], "pid"), program);
    assert_ne!(home.get(&["daemon", "info"], "pid"), daemon);
}

#[test]
fn who_holds_the_lock_and_can_not_be_asked_is_left_alone() {
    let home = Home::new("held");
    std::fs::create_dir_all(&home.0).unwrap();
    assert!(!has_holder(&home.0).unwrap());
    let mut stranger = Stranger::noted_in(&home.0);
    assert!(!has_holder(&home.0).unwrap());
    let lock = std::fs::File::open(home.0.join("daemon.lock")).unwrap();
    // SAFETY: flock on a descriptor that this test owns.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);

    assert!(has_holder(&home.0).unwrap());
    assert!(home.ask().is_err());
    assert!(!home.cmd(&["ls"]).0);
    assert!(stranger.is_well());
}

#[test]
fn one_that_went_by_itself_takes_nobody_with_it() {
    let home = Home::new("went");
    let (id, daemon) = home.begin();
    let _still = Still::new(daemon);
    let silent = home.silent();
    signal(daemon, libc::SIGKILL);
    assert!(is_gone(daemon));
    // The next one is there already, and has the lock and the socket.
    assert!(home.cmd(&["ls"]).0);
    let next = home.get(&["daemon", "info"], "pid");
    let mut stranger = Stranger::noted_in(&home.0);
    assert!(silent.end().unwrap());
    assert!(stranger.is_well());
    assert_eq!(home.get(&["daemon", "info"], "pid"), next);
    assert!(home.cmd(&["get", &id]).0);
}

#[test]
fn one_that_answers_late_or_is_this_very_program_goes_on() {
    let home = Home::new("late");
    let (_, daemon) = home.begin();
    let _still = Still::new(daemon);
    let silent = home.silent();
    signal(daemon, libc::SIGCONT);
    std::thread::sleep(Duration::from_millis(300));
    assert!(silent.end().is_err());
    assert_eq!(home.get(&["daemon", "info"], "pid"), daemon);

    let path = home.0.join("own.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let asked = Client::connect_to(&path)
        .unwrap()
        .info(Duration::from_millis(50));
    let Ok(Said::Silent(own)) = asked else {
        panic!("nobody was there to answer");
    };
    assert!(own.end().is_err());
}
