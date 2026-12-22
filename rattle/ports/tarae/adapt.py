"""adapt.py TREE: makes a copy of tarae's source use shim.c, for Rattle on macOS."""
import re, sys
tree = sys.argv[1]
def edit(path, *pairs):
    text = open(f'{tree}/{path}').read()
    for old, new in pairs:
        assert text.count(old) >= 1, (path, old)
        text = text.replace(old, new)
    open(f'{tree}/{path}', 'w').write(text)
path = f'{tree}/crates/tarae/src/sys/c/macos.rs'
text = open(path).read()
text = text[:text.index('/// # Safety\n/// As `fcntl`, with a command that takes no')]
text = text.replace('    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;\n    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;\n', '''
    #[link_name = "tarae_fcntl_get"]
    pub fn fcntl_get(fd: c_int, command: c_int) -> c_int;
    #[link_name = "tarae_fcntl_set"]
    pub fn fcntl_set(fd: c_int, command: c_int, value: c_int) -> c_int;
    #[link_name = "tarae_ioctl_int"]
    pub fn ioctl_int(fd: c_int, request: c_ulong, value: c_int) -> c_int;
    #[link_name = "tarae_ioctl_winsize"]
    pub fn ioctl_winsize(fd: c_int, request: c_ulong, size: *mut winsize) -> c_int;
    pub fn tarae_signals_to(fd: c_int);
''')
assert '...' not in text
open(path, 'w').write(text)
edit('crates/tarae-ring/src/c/macos.rs', ('since Rattle refuses `...` even', 'since Rattle refuses it even'),
     ('pub(crate) fn shm_open(name: *const c_char, flags: c_int, ...)', '#[link_name = "tarae_shm_open"]\n    pub(crate) fn shm_open(name: *const c_char, flags: c_int, mode: u32)'))
path = f'{tree}/crates/tarae/src/keeper.rs'
text = open(path).read()
start = text.index('#[cfg(not(target_os = "linux"))]\nextern "C" fn on_signal'); text = text[:start] + text[text.index('struct Keeper {', start):]
start = text.index('        let mut action: c::sigaction'); end = text.index('        ignore_bystanders();', start)
text = text[:start] + '        c::tarae_signals_to(fds[1]);\n' + text[end:]
open(path, 'w').write(text)
version = re.search(r'(?m)^version = "(.*)"', open(f'{tree}/Cargo.toml').read()) or re.search(r'(?m)^version = "(.*)"', open(f'{tree}/crates/tarae/Cargo.toml').read())
for name in ('crates/tarae/src/daemon.rs', 'crates/tarae-vt/src/scan.rs'):
    edit(name, ('env!("CARGO_PKG_VERSION")', f'"{version[1]}"'))
edit('crates/tarae/src/daemon.rs', ('option_env!("TARAE_KEEPER_PROGRAM")', 'None::<&str>'))
