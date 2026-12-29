//! A keeper in a coalition of its own.
//!
//! macOS puts every process into the coalition of the one that started it, and nothing but launchd can make another.
//! When a program that has shown itself as an app ends, `loginwindow` may end all others of its coalition with it. That
//! can be a test of a game that runs for 50 ms in one session, and the coalition is that of the app that the daemon was
//! started from, with all sessions since. So launchd is asked to start the keeper, as a job that it forgets at once: the
//! process it knows of exits as soon as its child has the session.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;

use super::c;
use super::listener::Listener;
use super::start;

/// How long launchd may take, which is 15 ms as a rule. Then the caller starts the keeper itself.
const PATIENCE_MS: std::ffi::c_int = 5_000;

/// As `start::ask`: starts `program` with `argument` and the path of a socket, gives it `input` over that, and returns what
/// it said before it let go of it, or `None` if launchd didn't start it. The socket is made in `dir`, which is for this user alone, and is gone afterwards.
pub fn ask(program: &Path, argument: &str, dir: &Path, input: &[u8]) -> io::Result<Option<String>> {
    // No longer than the keeper's own socket, so that it fits where that one does. launchd reads no file of another name.
    let (socket, job) = (dir.join("a.sock"), dir.join("job.plist"));
    let _ = std::fs::remove_file(&socket);
    let listener = Listener::bind(&socket)?;
    let started = launch(program, argument, &socket, &job)
        .and_then(|()| wait_for(&listener))
        .and_then(|()| listener.accept());
    // One that comes too late finds no socket, or nobody at it, and exits.
    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_file(&job);
    drop(listener);
    let Ok(mut stream) = started else {
        return Ok(None);
    };
    stream.write_all(input)?;
    // For a keeper of an older build, which reads to the end. This one may have answered and let go by now, and that is no
    // failure: what it said is still there to read.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(Some(answer))
}

fn wait_for(listener: &Listener) -> io::Result<()> {
    let mut one = c::pollfd {
        fd: listener.as_raw_fd(),
        events: c::POLLIN,
        revents: 0,
    };
    // SAFETY: one record, valid for the call.
    match unsafe { c::poll(&mut one, 1, PATIENCE_MS) } {
        n if n > 0 => Ok(()),
        0 => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "launchd took too long",
        )),
        _ => Err(c::last_error()),
    }
}

fn launch(program: &Path, argument: &str, socket: &Path, job: &Path) -> io::Result<()> {
    let refused = || io::Error::new(io::ErrorKind::InvalidInput, "a path that isn't text");
    let words = [
        program.to_str().ok_or_else(refused)?,
        argument,
        socket.to_str().ok_or_else(refused)?,
    ];
    // SAFETY: no preconditions.
    let user = unsafe { c::getuid() };
    // The socket's path is of this session only. launchd takes a label with a `/` for a path of its own.
    let label = format!("tarae.keeper{}", words[2].replace('/', "."));
    std::fs::write(job, describe(&label, &words))?;
    let ended_well = start::run(
        Path::new("/bin/launchctl"),
        &[
            "bootstrap",
            &format!("gui/{user}"),
            job.to_str().ok_or_else(refused)?,
        ],
    )?;
    // Without a desktop, as over ssh, there is no such domain.
    if ended_well {
        Ok(())
    } else {
        Err(io::Error::other("launchd refused"))
    }
}

/// `LaunchOnlyOnce`: it is off launchd's list when the process exits. `AbandonProcessGroup`: what that leaves behind lives
/// on. `Interactive`: without it timers come late, 6 ms for 1 ms.
fn describe(label: &str, words: &[&str]) -> String {
    let words: String = words
        .iter()
        .map(|word| format!("<string>{}</string>", escaped(word)))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
         <key>Label</key><string>{}</string><key>ProgramArguments</key><array>{words}</array>\
         <key>RunAtLoad</key><true/><key>LaunchOnlyOnce</key><true/><key>AbandonProcessGroup</key><true/>\
         <key>ProcessType</key><string>Interactive</string></dict></plist>\n",
        escaped(label)
    )
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_can_have_what_means_something_in_xml() {
        let job = describe("a&b", &["/x <y>/tarae", "__keeper"]);
        assert!(job.contains("<key>Label</key><string>a&amp;b</string>"));
        assert!(job.contains(
            "<array><string>/x &lt;y&gt;/tarae</string><string>__keeper</string></array>"
        ));
    }
}
