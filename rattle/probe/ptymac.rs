use std::ffi::{c_char, c_int, c_void};
unsafe extern "C" {
    fn openpty(m: *mut c_int, s: *mut c_int, name: *mut c_char, t: *const c_void, w: *const c_void) -> c_int;
    fn fork() -> c_int;
    fn setsid() -> c_int;
    fn dup2(a: c_int, b: c_int) -> c_int;
    fn close(a: c_int) -> c_int;
    fn execv(p: *const u8, argv: *const *const u8) -> c_int;
    fn _exit(c: c_int) -> !;
    fn read(fd: c_int, b: *mut u8, n: usize) -> isize;
    fn waitpid(p: c_int, s: *mut c_int, o: c_int) -> c_int;
    fn mmap(a: *mut c_void, n: usize, p: c_int, f: c_int, fd: c_int, o: i64) -> *mut c_void;
}
#[cfg(target_os = "macos")]
const SHARED_ANON: c_int = 0x1001;
#[cfg(not(target_os = "macos"))]
const SHARED_ANON: c_int = 0x1001;

fn main() {
    unsafe {
        let ring = mmap(std::ptr::null_mut(), 65536, 3, SHARED_ANON, -1, 0) as *mut u8;
        let mut m: c_int = -1;
        let mut s: c_int = -1;
        let rc = openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), std::ptr::null());
        println!("openpty {} ring null {}", rc, ring.is_null());
        let sh = b"/bin/sh\0";
        let c = b"-c\0";
        let cmd = b"test -t 1 && echo child has a tty\0";
        let argv = [sh.as_ptr(), c.as_ptr(), cmd.as_ptr(), std::ptr::null()];
        let pid = fork();
        if pid == 0 {
            ring.write(42);
            setsid();
            dup2(s, 0); dup2(s, 1); dup2(s, 2);
            close(m);
            execv(sh.as_ptr(), argv.as_ptr());
            _exit(127);
        }
        close(s);
        let mut buf = [0u8; 256];
        let n = read(m, buf.as_mut_ptr(), 256);
        let mut st: c_int = 0;
        waitpid(pid, &mut st, 0);
        println!("read {:?} status {} shared byte {}", std::str::from_utf8(&buf[..n.max(0) as usize]), st, ring.read());
    }
}
