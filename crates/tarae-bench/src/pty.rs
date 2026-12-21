//! A terminal the harness owns, for the commands that insist on one (`attach`).
//!
//! The harness plays the person at the keyboard: it holds the terminal open, throws away what is drawn, and can
//! type. Killing the process on it is how "the client died" is staged.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::util::Cmd;

pub struct PtyClient {
    child: Child,
    master: File,
    drawn: Arc<AtomicUsize>,
    head: Arc<Mutex<Vec<u8>>>,
}

impl PtyClient {
    pub fn spawn(
        argv: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&Path>,
    ) -> std::io::Result<Self> {
        let mut master = -1;
        let mut slave = -1;
        let mut ws = libc::winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty fills the two descriptors; name and termios may be null, ws is a valid winsize.
        if unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut ws,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: both descriptors were just created for this call and are owned nowhere else.
        let (master, slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        // SAFETY: setting close-on-exec on a descriptor we own, so the child sees only the slave side.
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        let mut cmd = Cmd::new(argv).envs(env);
        if let Some(d) = cwd {
            cmd = cmd.cwd(d);
        }
        let mut c = cmd.command();
        c.env("TERM", "xterm-256color");
        c.stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // SAFETY: between fork and exec only setsid and ioctl run, both async-signal-safe; descriptor 0 is the
        // slave by then, and it becomes the controlling terminal of the new session.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = c.spawn()?;
        let master = File::from(master);
        let mut reader = master.try_clone()?;
        let drawn = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&drawn);
        let head = Arc::new(Mutex::new(Vec::new()));
        let first = Arc::clone(&head);
        // Nobody reads the picture, but somebody has to take it off the terminal or the client blocks on a full
        // buffer and stops being a client.
        std::thread::spawn(move || {
            let mut buf = [0u8; 65536];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                count.fetch_add(n, Ordering::Relaxed);
                if let Ok(mut h) = first.lock()
                    && h.len() < 160
                {
                    let room = 160 - h.len();
                    h.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        });
        Ok(PtyClient {
            child,
            master,
            drawn,
            head,
        })
    }

    pub fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    /// Bytes the client has drawn so far: proof that it attached and showed something.
    pub fn drawn(&self) -> usize {
        self.drawn.load(Ordering::Relaxed)
    }

    /// The first bytes it drew: when a client gives up at once, this is where it says why.
    pub fn head(&self) -> Vec<u8> {
        self.head.lock().map(|h| h.clone()).unwrap_or_default()
    }

    pub fn type_bytes(&mut self, bytes: &[u8]) -> bool {
        self.master.write_all(bytes).is_ok()
    }

    pub fn exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    pub fn kill9(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
