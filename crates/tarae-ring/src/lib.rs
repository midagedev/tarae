//! The per-session shared ring of tarae.
//!
//! One **keeper** process owns a program's pty and copies every byte it prints into this ring ([`Writer`]). The
//! **daemon** reads it ([`Reader`]) and may be absent, slow, killed and restarted at any time; a viewer can read
//! along with no write access at all ([`Viewer`]). The mapping is a POSIX shared memory object or a file
//! ([`Backing`]) and outlives either side.
//!
//! Positions are absolute: the `n`-th byte the program ever printed is at position `n - 1` for the life of the
//! session. The ring holds the newest [`Layout::ring_bytes`] of them; asking for an older one yields
//! [`Lapped`], which says where the ring starts now. The writer never waits for, and cannot be stopped by, a
//! reader.
//!
//! Beside the bytes the mapping carries what a restarted daemon cannot recover from a ring that has wrapped:
//! the terminal modes latched by [`ModeLatch`], the program's [`ChildState`], the `answered` position, and two
//! checkpoint slots.
//!
//! # Layout of the mapping (version 1)
//!
//! All fields are fixed-width and little-endian, at offsets that are multiples of their size; gaps are zero.
//! The three header blocks sit 128 bytes apart so that the writer's and the reader's fields never share a cache
//! line. `C` = [`Layout::checkpoint_bytes`], `R` = [`Layout::ring_bytes`].
//!
//! | offset        | size | field              | written by | meaning                                              |
//! |---------------|------|--------------------|------------|------------------------------------------------------|
//! | 0             | 8    | `magic`            | create     | `"taraeRNG"`; stored last, so it also means "ready"  |
//! | 8             | 4    | `version`          | create     | 1                                                    |
//! | 12            | 4    | `header_bytes`     | create     | 512                                                  |
//! | 16            | 8    | `ring_bytes`       | create     | `R`, a power of two                                  |
//! | 24            | 8    | `checkpoint_bytes` | create     | `C`, a multiple of 8                                 |
//! | 32            | 8    | `total_bytes`      | create     | `576 + 2C + R`                                       |
//! | 40            | 88   | —                  |            | zero                                                 |
//! | 128           | 8    | `head`             | writer     | bytes ever published                                 |
//! | 136           | 8    | `claim`            | writer     | where the write in progress ends (≥ `head`)          |
//! | 144           | 4    | `modes`            | writer     | [`Modes`] bits                                       |
//! | 148           | 4    | —                  |            | zero                                                 |
//! | 152           | 4    | `child_pid`        | writer     | process id of the program                            |
//! | 156           | 4    | —                  |            | zero                                                 |
//! | 160           | 8    | `child_status`     | writer     | kind in the high half (0 none, 1 running, 2 exited, 3 signaled), exit code or signal in the low half |
//! | 168           | 88   | —                  |            | zero                                                 |
//! | 256           | 4    | `waiting`          | reader     | non-zero: the reader is parked and wants a wake-up   |
//! | 260           | 4    | —                  |            | zero                                                 |
//! | 264           | 8    | `answered`         | reader     | queries below this position have been answered       |
//! | 272           | 240  | —                  |            | zero                                                 |
//! | 512           | 32+C | checkpoint slot 0  | reader     | see below                                            |
//! | 544 + C       | 32+C | checkpoint slot 1  | reader     |                                                      |
//! | 576 + 2C      | R    | ring               | writer     | position `p` is the byte at `p mod R`                |
//!
//! A checkpoint slot:
//!
//! | offset | size | field     | meaning                                                                  |
//! |--------|------|-----------|--------------------------------------------------------------------------|
//! | 0      | 8    | `seq`     | 0 never written; odd while being written; the larger even value is newer |
//! | 8      | 8    | `pos`     | ring position the payload describes                                      |
//! | 16     | 8    | `len`     | payload length, ≤ `C`                                                    |
//! | 24     | 8    | `sum`     | checksum over `seq`, `pos`, `len` and the payload                        |
//! | 32     | C    | `payload` |                                                                          |
//!
//! # Safety model
//!
//! The memory is changed by another process at any moment, so it is never viewed as `&[u8]`. Every access is an
//! atomic load or store of an aligned word (`mem.rs`); a copy that races with the writer is detected by position
//! afterwards (`ring.rs`), not prevented. `unsafe` is confined to `sys.rs` (the system calls `mmap`, `munmap`,
//! `shm_open`, `shm_unlink` and, on Linux, `posix_fallocate`; taking ownership of the descriptor; and the
//! `Send`/`Sync` promise for the mapping) and `mem.rs` (two pointer casts).
//!
//! The header is untrusted: [`Reader::open`] checks it against the real size of the object, and afterwards each
//! side works from its own copy of the geometry.
//!
//! What this cannot defend against: a process with write access that *shrinks* a file-backed ring makes every
//! other process fault (`SIGBUS`) on the pages that are gone. Shared memory objects cannot be resized on macOS;
//! on Linux, and for files everywhere, the protection is the 0600 mode.

#![warn(missing_docs)]

#[cfg(not(all(target_pointer_width = "64", target_endian = "little")))]
compile_error!("tarae-ring supports 64-bit little-endian targets only");

#[cfg(not(unix))]
compile_error!(
    "tarae-ring has no implementation of `sys` for this platform and compiler, see docs/rattle.md for Windows"
);

#[cfg(not(feature = "windows"))]
mod c;
mod layout;
mod mem;
pub mod modes;
mod place;
mod ring;
#[cfg(not(feature = "windows"))]
mod sys;
#[cfg(feature = "windows")]
#[path = "sys_windows.rs"]
mod sys;
#[cfg(feature = "windows")]
pub mod windows;

pub use layout::Layout;
pub use modes::{ModeLatch, Modes};
pub use ring::{Backing, ChildState, Lapped, Reader, TooLarge, Viewer, Writer};
