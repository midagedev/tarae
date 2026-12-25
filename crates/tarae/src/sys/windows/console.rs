//! The console that `tarae attach` runs in.

use std::io::{self, IsTerminal};
use std::time::Duration;

use tarae_ring::call;
use tarae_ring::windows::{Handle, last_error};
use tarae_vt::lists::Grow;

const INPUT: u32 = -10i32 as u32;
const OUTPUT: u32 = -11i32 as u32;

fn stream(which: u32) -> Handle {
    call!("kernel32.dll", "GetStdHandle", (which => u32) -> Handle)
}

pub fn is_here() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

fn mode(which: u32) -> io::Result<u32> {
    let mut mode = 0u32;
    match call!("kernel32.dll", "GetConsoleMode", (stream(which) => Handle, &mut mode => *mut u32) -> i32)
    {
        0 => Err(last_error("the console's mode")),
        _ => Ok(mode),
    }
}

fn set_mode(which: u32, mode: u32) -> io::Result<()> {
    match call!("kernel32.dll", "SetConsoleMode", (stream(which) => Handle, mode => u32) -> i32) {
        0 => Err(last_error("the console's mode")),
        _ => Ok(()),
    }
}

/// While this is there keys come as a terminal on Unix sends them, and escape sequences are obeyed.
pub struct RawTerminal {
    input: u32,
    output: u32,
}

impl RawTerminal {
    pub fn enter() -> io::Result<RawTerminal> {
        const VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
        // Processed, wrapped at the edge, with escape sequences, and a line feed that only goes down.
        const AS_A_TERMINAL: u32 = 1 | 2 | 4 | 8;
        let saved = RawTerminal {
            input: mode(INPUT)?,
            output: mode(OUTPUT)?,
        };
        set_mode(OUTPUT, AS_A_TERMINAL)?;
        if let Err(e) = set_mode(INPUT, VIRTUAL_TERMINAL_INPUT) {
            let _ = set_mode(OUTPUT, saved.output);
            return Err(e);
        }
        Ok(saved)
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        // The release of the detach key, or a mouse report already on its way, is not for the shell.
        std::thread::sleep(Duration::from_millis(30));
        call!("kernel32.dll", "FlushConsoleInputBuffer", (stream(INPUT) => Handle) -> i32);
        let _ = set_mode(INPUT, self.input);
        let _ = set_mode(OUTPUT, self.output);
    }
}

pub fn window_size() -> Option<(u16, u16)> {
    // `CONSOLE_SCREEN_BUFFER_INFO`: the buffer's size, the cursor, colours, then the window's left, top, right and bottom.
    let mut info = [0i16; 11];
    let ok = call!("kernel32.dll", "GetConsoleScreenBufferInfo", (stream(OUTPUT) => Handle, info.as_mut_ptr() => *mut i16) -> i32);
    let (cols, rows) = (info[7] - info[5] + 1, info[8] - info[6] + 1);
    (ok != 0 && cols > 0 && rows > 0).then_some((cols as u16, rows as u16))
}

/// Whether something happened at the console within so many milliseconds. It may be no key.
fn wait(millis: u32) -> bool {
    call!("kernel32.dll", "WaitForSingleObject", (stream(INPUT) => Handle, millis => u32) -> u32)
        == 0
}

/// `INPUT_RECORD` with a key in it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Record {
    kind: u16,
    pad: u16,
    down: i32,
    repeat: u16,
    key: u16,
    scan: u16,
    unit: u16,
    state: u32,
}

/// What was typed. Text comes as UTF-16, and half of a character may come before the other.
#[derive(Default)]
pub struct Keys {
    units: Vec<u16>,
    text: Vec<u8>,
}

impl Keys {
    /// Whether something happened within so many milliseconds. It may be no key.
    pub fn wait(millis: i32) -> bool {
        wait(millis.cast_unsigned())
    }

    /// `None` at the end of the console. It waits if nothing has happened.
    pub fn read(&mut self) -> Option<&[u8]> {
        const KEY: u16 = 1;
        const ALT: u16 = 0x12;
        let none = Record {
            kind: 0,
            pad: 0,
            down: 0,
            repeat: 0,
            key: 0,
            scan: 0,
            unit: 0,
            state: 0,
        };
        let mut records = [none; 256];
        let mut count = 0u32;
        let ok = call!("kernel32.dll", "ReadConsoleInputW",
            (stream(INPUT) => Handle, records.as_mut_ptr() => *mut Record, 256 => u32, &mut count => *mut u32) -> i32);
        if ok == 0 {
            return None;
        }
        for it in &records[..count as usize] {
            // A character typed by its number comes when Alt is let go.
            if it.kind == KEY && it.unit != 0 && (it.down != 0 || it.key == ALT) {
                for _ in 0..it.repeat.max(1) {
                    self.units.put(it.unit);
                }
            }
        }
        let whole = match self.units.last() {
            Some(0xD800..=0xDBFF) => self.units.len() - 1,
            _ => self.units.len(),
        };
        let units: Vec<u16> = self.units.drain(..whole).collect();
        self.text = String::from_utf16_lossy(&units).into_bytes();
        Some(&self.text)
    }
}
