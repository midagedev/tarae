//! A program in a pseudoconsole of its own (ConPTY), as `sys/pty.rs` has one on a pseudo-terminal.
//!
//! A `conhost` stands between: it keeps the program's screen and writes what changes as escape sequences. It reads input
//! at once and keeps it for the program, so nobody hears here whether the program has read it.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use tarae_ring::call;
use tarae_ring::windows::{Handle, Owned, last_error};
use tarae_vt::lists::Grow;

use super::start::{self, Launch};

/// What to run and the world it runs in, as in `sys/pty.rs`.
pub struct Command<'a> {
    pub argv: &'a [OsString],
    pub cwd: &'a Path,
    /// The complete environment, `NAME=value` each. Nothing is inherited.
    pub env: &'a [OsString],
    pub cols: u16,
    pub rows: u16,
}

pub struct Child {
    pub pid: i32,
    pub process: Owned,
    /// What it started, and what those started, unless one was let out. They needn't end with the session, as on Unix.
    pub job: Owned,
    pub console: Console,
    /// Its input is written here, and its output read there.
    pub input: Owned,
    pub output: Owned,
}

/// The pseudoconsole, until it is closed.
pub struct Console(Mutex<Option<Handle>>);

impl Console {
    pub fn resize(&self, cols: u16, rows: u16) {
        let console = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(console) = *console {
            call!("kernel32.dll", "ResizePseudoConsole", (console => Handle, size(cols, rows) => u32) -> i32);
        }
    }

    /// Ends every program that is still in it, as closing a terminal's window does: each hears of it and has five seconds.
    /// Its last output comes after this, and then the end of the output. It may take until then, so somebody else has to
    /// read meanwhile.
    pub fn close(&self) {
        let console = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(console) = console {
            call!("kernel32.dll", "ClosePseudoConsole", (console => Handle) -> ());
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.close();
    }
}

fn size(cols: u16, rows: u16) -> u32 {
    let most = i16::MAX as u16;
    u32::from(cols.min(most)) | u32::from(rows.min(most)) << 16
}

fn pipe() -> io::Result<(Owned, Owned)> {
    let (mut read, mut write): (Handle, Handle) = (0, 0);
    let ok = call!("kernel32.dll", "CreatePipe",
        (&mut read => *mut Handle, &mut write => *mut Handle, 0 => usize, 0 => u32) -> i32);
    if ok == 0 {
        return Err(last_error("a pipe"));
    }
    Ok((Owned::new(read, "a pipe")?, Owned::new(write, "a pipe")?))
}

/// Starts `cmd` in a fresh pseudoconsole and a fresh job.
pub fn spawn(cmd: &Command<'_>) -> io::Result<Child> {
    let argv: Vec<String> = cmd.argv.iter().map(|it| text(it)).collect();
    let env: Vec<String> = cmd.env.iter().map(|it| text(it)).collect();
    let cwd = text(cmd.cwd.as_os_str());
    if argv.is_empty() || argv.iter().chain(&env).any(|it| it.contains('\0')) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "nothing to run, or NUL in a string",
        ));
    }
    let (program, line) = command_line(&argv)?;

    let job = call!("kernel32.dll", "CreateJobObjectW", (0 => usize, 0 => usize) -> Handle);
    let job = Owned::new(job, "a job")?;
    let (theirs_in, input) = pipe()?;
    let (output, theirs_out) = pipe()?;
    let mut console: Handle = 0;
    let result = call!("kernel32.dll", "CreatePseudoConsole",
        (size(cmd.cols, cmd.rows) => u32, theirs_in.raw() => Handle, theirs_out.raw() => Handle, 0 => u32,
         &mut console => *mut Handle) -> i32);
    if result < 0 {
        return Err(io::Error::other(format!(
            "a pseudoconsole (Windows result {result:#010x})"
        )));
    }
    let closing = Console(Mutex::new(Some(console)));
    drop((theirs_in, theirs_out));

    // Whoever started this process may have had it ignore Ctrl-C, which the program would inherit.
    call!("kernel32.dll", "SetConsoleCtrlHandler", (0 => usize, 0 => i32) -> i32);
    let jobs = [job.raw()];
    let attributes = [
        (start::PSEUDOCONSOLE, console, size_of::<Handle>()),
        (start::JOBS, jobs.as_ptr() as usize, size_of::<Handle>()),
    ];
    let it = Launch {
        program: &program,
        line: &line,
        env,
        cwd: &cwd,
    };
    let (process, pid) = start::launch(&it, None, &attributes, 0)?;
    Ok(Child {
        pid: pid as i32,
        process,
        job,
        console: closing,
        input,
        output,
    })
}

fn text(it: &OsStr) -> String {
    it.to_string_lossy().into_owned()
}

/// The program that Windows starts for `argv`, and its command line. A program gets one text and takes it apart itself,
/// most of them by the rules of Microsoft's C library.
pub(super) fn command_line(argv: &[String]) -> io::Result<(String, String)> {
    let program = &argv[0];
    if !is_script(program) {
        let words: Vec<String> = argv.iter().map(|it| quoted(it)).collect();
        return Ok((program.clone(), words.join(" ")));
    }
    // `cmd.exe` reads the line of a script by rules of its own, before the script's program reads it again. npm installs
    // its programs as such scripts.
    let mut line = "cmd.exe /e:ON /v:OFF /d /c \"".to_owned();
    line.push_str(&in_quotes(program)?);
    for argument in &argv[1..] {
        line.push(' ');
        line.push_str(&in_quotes(argument)?);
    }
    line.push('"');
    Ok((format!("{}\\cmd.exe", start::system_folder()), line))
}

fn is_script(program: &str) -> bool {
    let program = program.to_ascii_lowercase();
    program.ends_with(".cmd") || program.ends_with(".bat")
}

/// One argument for a program that reads its line like `CommandLineToArgvW`.
fn quoted(argument: &str) -> String {
    if !argument.is_empty() && !argument.contains([' ', '\t', '\n', '\x0b', '"']) {
        return argument.to_owned();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in argument.chars() {
        if c == '\\' {
            backslashes += 1;
        } else {
            // Before a quote each of them needs another one, and the quote needs one too.
            if c == '"' {
                out.push_str(&"\\".repeat(backslashes + 1));
            }
            backslashes = 0;
        }
        out.push(c);
    }
    out.push_str(&"\\".repeat(backslashes));
    out.push('"');
    out
}

/// One argument for a script: always in quotes, in which `cmd.exe` takes everything as it is but for `"` and `%`.
fn in_quotes(argument: &str) -> io::Result<String> {
    // The line ends there for `cmd.exe`, and no spelling helps.
    if argument.contains(['\r', '\n']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a script of cmd.exe can't get a line break in an argument",
        ));
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in argument.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes));
                // Two quotes are one for the program, and for `cmd.exe` they don't end the quotes.
                out.push('"');
                backslashes = 0;
            }
            // `%cd:~,%` is the current folder's first nothing. So `%NAME%` no longer stands there.
            '%' => {
                out.push_str("%%cd:~,");
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        out.push(c);
    }
    out.push_str(&"\\".repeat(backslashes));
    out.push('"');
    Ok(out)
}

/// Whether two names are of the same variable.
pub fn is_same_variable(one: &str, other: &str) -> bool {
    one.eq_ignore_ascii_case(other)
}

/// Finds a program by its name in `path_var`, as a shell does, or from `cwd` if the name has a folder. Unlike `cmd.exe`
/// this doesn't look in the current folder for a bare name, where anybody's files may be.
pub fn resolve_program(program: &OsStr, path_var: Option<&OsStr>, cwd: &Path) -> Option<PathBuf> {
    let name = text(program);
    if name.is_empty() {
        return None;
    }
    // npm puts a script for Unix beside the one for Windows, under the bare name. So a name without an ending of a
    // program is not the file with just that name.
    const ENDINGS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];
    let lower = name.to_ascii_lowercase();
    let has_ending = ENDINGS.iter().any(|it| lower.ends_with(it));
    let find = |folder: &Path| -> Option<PathBuf> {
        let mut names = Vec::new();
        if has_ending {
            names.put(name.clone());
        }
        names.extend(ENDINGS.iter().map(|it| format!("{name}{it}")));
        names
            .into_iter()
            .map(|it| folder.join(it))
            .find(|it| it.is_file())
    };
    if name.contains(['/', '\\', ':']) {
        // An absolute one replaces `cwd`.
        let found = find(cwd)?;
        // `cmd.exe` takes what follows a slash for an option.
        return std::path::absolute(&found).ok().or(Some(found));
    }
    std::env::split_paths(path_var?)
        .filter(|it| it.is_absolute())
        .find_map(|it| find(&it))
}
