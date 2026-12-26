//! Whom a process belongs to, and directories that nobody else can look into.

use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;

use tarae_ring::call;
use tarae_ring::windows::{
    Handle, Owned, PROCESS_QUERY_LIMITED_INFORMATION, Process, THIS_PROCESS, error_of, last_error,
    wide,
};

/// What Windows gives as text or as a descriptor, freed when this goes.
struct Local(usize);

impl Local {
    /// The text that it is, up to its zero.
    fn text(&self) -> String {
        let at = self.0 as *const u16;
        let mut units = Vec::new();
        // SAFETY: Windows ends its texts with a zero.
        unsafe {
            while *at.add(units.len()) != 0 {
                units.push(*at.add(units.len()));
            }
        }
        String::from_utf16_lossy(&units)
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        call!("kernel32.dll", "LocalFree", (self.0 => usize) -> usize);
    }
}

/// Who a process is, and how much it is trusted with.
#[derive(PartialEq, Eq)]
struct User {
    sid: String,
    /// 0x2000 for a usual program, 0x3000 for one that was started as administrator, less for a browser's insides.
    integrity: u32,
}

impl User {
    fn of(process: Handle) -> io::Result<User> {
        const TOKEN_QUERY: u32 = 8;
        const TOKEN_USER: u32 = 1;
        const TOKEN_INTEGRITY_LEVEL: u32 = 25;
        let mut token: Handle = 0;
        call!("advapi32.dll", "OpenProcessToken", (process => Handle, TOKEN_QUERY => u32, &mut token => *mut Handle) -> i32);
        let token = Owned::new(token, "asking who a process is")?;
        // Both answers begin with the address of a SID, which is in the same room. So it is read before the room goes.
        let ask = |what: u32| {
            let mut room = [0u64; 32];
            let mut filled = 0u32;
            let ok = call!("advapi32.dll", "GetTokenInformation",
                (token.raw() => Handle, what => u32, room.as_mut_ptr() => *mut u64, 256 => u32, &mut filled => *mut u32) -> i32);
            if ok == 0 {
                return Err(last_error("asking who a process is"));
            }
            sid_text(room[0] as usize)
        };
        let label = ask(TOKEN_INTEGRITY_LEVEL)?;
        Ok(User {
            sid: ask(TOKEN_USER)?,
            integrity: label
                .rsplit('-')
                .next()
                .and_then(|it| it.parse().ok())
                .unwrap_or(0),
        })
    }
}

fn sid_text(sid: usize) -> io::Result<String> {
    let mut text = Local(0);
    let ok = call!("advapi32.dll", "ConvertSidToStringSidW", (sid => usize, &mut text.0 => *mut usize) -> i32);
    if ok == 0 {
        return Err(last_error("a user's name"));
    }
    Ok(text.text())
}

/// Whether the process at the other end is this user's, and trusted at least as much as this one. An ordinary program
/// must not have one that runs as administrator start something for it.
///
/// It could already open the socket's file, which only this user, the system and administrators can. So a usual process
/// takes one that it may not ask as one of an administrator, whom Windows shields from it. One that runs as administrator
/// may ask everybody, and doesn't take one that has shut it out.
pub fn is_ours(stream: &UnixStream) -> bool {
    let Ok(me) = User::of(THIS_PROCESS) else {
        return false;
    };
    let theirs = super::proc::peer(stream)
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        .and_then(|pid| Process::open(pid as u32, PROCESS_QUERY_LIMITED_INFORMATION))
        .and_then(|process| User::of(process.raw()));
    match theirs {
        Ok(they) => me.sid == they.sid && they.integrity >= me.integrity,
        Err(why) => me.integrity < ADMINISTRATOR && why.kind() == io::ErrorKind::PermissionDenied,
    }
}

/// The integrity of what was started as administrator.
const ADMINISTRATOR: u32 = 0x3000;

/// Whether this process runs as administrator. It is asked for where Unix is asked for root.
pub fn is_administrator() -> bool {
    User::of(THIS_PROCESS).is_ok_and(|me| me.integrity >= ADMINISTRATOR)
}

/// Whether this process is in the session of the services, which has no screen. An ssh server starts what it starts there.
pub(super) fn is_among_services() -> bool {
    let mut session = 0u32;
    let ok = call!("kernel32.dll", "ProcessIdToSessionId", (std::process::id() => u32, &mut session => *mut u32) -> i32);
    ok != 0 && session == 0
}

/// The integrity of what a person starts at the screen.
const USUAL: u32 = 0x2000;

/// This process's token without the rights of an administrator, as Windows gives it to what is started from the desktop.
pub(super) fn usual() -> io::Result<Owned> {
    const DUPLICATE_AND_USE_AND_ASK_AND_CHANGE: u32 = 0x2 | 0x1 | 0x8 | 0x80;
    const LUA_TOKEN: u32 = 4;
    let what = "a token with less rights";
    let mut mine: Handle = 0;
    call!("advapi32.dll", "OpenProcessToken",
        (THIS_PROCESS => Handle, DUPLICATE_AND_USE_AND_ASK_AND_CHANGE => u32, &mut mine => *mut Handle) -> i32);
    let mine = Owned::new(mine, what)?;
    let mut less: Handle = 0;
    call!("advapi32.dll", "CreateRestrictedToken",
        (mine.raw() => Handle, LUA_TOKEN => u32, 0 => u32, 0 => usize, 0 => u32, 0 => usize, 0 => u32, 0 => usize,
         &mut less => *mut Handle) -> i32);
    let less = Owned::new(less, what)?;
    // `TOKEN_OWNER`, `TOKEN_DEFAULT_DACL` and `TOKEN_MANDATORY_LABEL` begin with an address, and the last has flags too.
    // The first two had been the administrators', who this one doesn't belong to any more.
    const LABEL_OF_INTEGRITY: usize = 0x20;
    let me = User::of(THIS_PROCESS)?.sid;
    let owner = sid(&me)?;
    let (_kept, list) = descriptor(&format!("D:(A;;GA;;;{me})(A;;GA;;;SY)"))?;
    let label = sid(&format!("S-1-16-{USUAL}"))?;
    for (which, value) in [
        (4u32, [owner.0, 0]),
        (6, [list, 0]),
        (25, [label.0, LABEL_OF_INTEGRITY]),
    ] {
        let size = if which == 25 { 16u32 } else { 8 };
        let ok = call!("advapi32.dll", "SetTokenInformation",
            (less.raw() => Handle, which => u32, value.as_ptr() => *const usize, size => u32) -> i32);
        if ok == 0 {
            return Err(last_error(what));
        }
    }
    Ok(less)
}

fn sid(text: &str) -> io::Result<Local> {
    let mut made = Local(0);
    let ok = call!("advapi32.dll", "ConvertStringSidToSidW", (wide(text).as_ptr() => *const u16, &mut made.0 => *mut usize) -> i32);
    if ok == 0 {
        return Err(last_error("a user's name"));
    }
    Ok(made)
}

/// Random bytes that nobody can guess. False if there are none.
pub fn random(into: &mut [u8]) -> bool {
    std::os::linux::getrandom(into, 0) == into.len() as isize
}

const SE_FILE_OBJECT: u32 = 1;
const OWNER: u32 = 1;
const DACL: u32 = 4;
/// The directory's list stands alone, whatever the ones above it say.
const PROTECTED_DACL: u32 = 0x8000_0000;

/// A security descriptor from its text, and the list of rights in it.
fn descriptor(text: &str) -> io::Result<(Local, usize)> {
    let mut made = Local(0);
    let source = wide(text);
    let ok = call!("advapi32.dll", "ConvertStringSecurityDescriptorToSecurityDescriptorW",
        (source.as_ptr() => *const u16, 1 => u32, &mut made.0 => *mut usize, 0 => usize) -> i32);
    if ok == 0 {
        return Err(last_error("a list of rights"));
    }
    let (mut present, mut list, mut default) = (0i32, 0usize, 0i32);
    call!("advapi32.dll", "GetSecurityDescriptorDacl",
        (made.0 => usize, &mut present => *mut i32, &mut list => *mut usize, &mut default => *mut i32) -> i32);
    Ok((made, list))
}

/// The entries of the list in a descriptor, as Windows writes them. `None` if others are inherited.
fn entries(descriptor: &Local) -> io::Result<Option<String>> {
    let mut text = Local(0);
    let ok = call!("advapi32.dll", "ConvertSecurityDescriptorToStringSecurityDescriptorW",
        (descriptor.0 => usize, 1 => u32, DACL => u32, &mut text.0 => *mut usize, 0 => usize) -> i32);
    if ok == 0 {
        return Err(last_error("a list of rights"));
    }
    // `D:P(…)`, or `D:PAI(…)` once it was set again.
    let text = text.text();
    let entries = text.find('(').map_or("", |at| &text[at..]);
    Ok(text.starts_with("D:P").then(|| entries.to_owned()))
}

/// A directory that only this user and the system can open, with all that is made in it. Made if it is missing. One that
/// is there gets the rights if it hasn't got them, and is refused if it belongs to somebody else, who could take them
/// back.
pub fn ensure_private(dir: &Path) -> io::Result<()> {
    let me = User::of(THIS_PROCESS)?.sid;
    let (wanted, list) = descriptor(&format!("D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)"))?;
    if let Some(above) = dir.parent() {
        std::fs::create_dir_all(above)?;
    }
    let path = wide(&dir.to_string_lossy());

    /// `SECURITY_ATTRIBUTES`.
    #[repr(C)]
    struct Attributes {
        size: u32,
        descriptor: usize,
        inherit: i32,
    }
    let attributes = Attributes {
        size: 24,
        descriptor: wanted.0,
        inherit: 0,
    };
    if call!("kernel32.dll", "CreateDirectoryW", (path.as_ptr() => *const u16, &attributes => *const Attributes) -> i32)
        != 0
    {
        return Ok(());
    }
    let why = last_error("making a directory");
    if why.kind() != io::ErrorKind::AlreadyExists {
        return Err(why);
    }

    let mut now = Local(0);
    let mut owner = 0usize;
    let code = call!("advapi32.dll", "GetNamedSecurityInfoW",
        (path.as_ptr() => *const u16, SE_FILE_OBJECT => u32, OWNER | DACL => u32, &mut owner => *mut usize, 0 => usize,
         0 => usize, 0 => usize, &mut now.0 => *mut usize) -> u32);
    if code != 0 {
        return Err(error_of("asking who may open a directory", code));
    }
    let owner = sid_text(owner)?;
    // What an administrator's program makes belongs to all administrators, who can open everything anyway.
    if owner != me && owner != "S-1-5-32-544" && owner != "S-1-5-18" {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another user", dir.display()),
        ));
    }
    if entries(&now)? == entries(&wanted)? {
        return Ok(());
    }
    let code = call!("advapi32.dll", "SetNamedSecurityInfoW",
        (path.as_ptr() => *const u16, SE_FILE_OBJECT => u32, DACL | PROTECTED_DACL => u32, 0 => usize, 0 => usize,
         list => usize, 0 => usize) -> u32);
    if code != 0 {
        return Err(error_of("closing a directory to others", code));
    }
    Ok(())
}
