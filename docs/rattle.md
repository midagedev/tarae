# Building with Rattle

The keeper, the daemon and the command line compile with Rattle as well as with rustc, from the same source. This is
what works, what it took, and how the two compare.

## State

- `tools/rattle-build.sh tarae OUT -O3` compiles yeoul, tarae-ring, tarae-vt and tarae. It needs x86-64 Linux and a
  prebuilt Rattle; `.github/workflows/rattle.yml` pins one (commit 3237c1496) by its hash.
- The build is `--unproved`. Some functions of the core have proofs, which are checked apart from the build:
  [proofs.md](proofs.md) says which, and what they assume.
- On an Apple silicon Mac the same source compiles with [punnerud/rattle-macos](https://github.com/punnerud/rattle-macos)
  (release 2026-12-22b), whose compiler is a port and not Anthropic's. It keeps sessions, and 3 MB typed at once arrives
  whole. The test suites haven't run against that build. Nothing for arm64 Linux has been made with Rattle.
- For Windows (x86-64) v0.1.0-preview.2 compiles it with `--feature tarae/windows --feature tarae_ring/windows`. The feature is
  needed because `target_os` is `linux` in `.rs` files there too. The program has to be linked with an import library that has
  `GetProcAddress` and `LoadLibraryExW`; `tarae_ring::windows` finds the rest with them. The test suites haven't run there.
- The unit tests inside the crates have only run as rustc's builds. Rattle's programs are tested from outside, as below.

## What is tested

On every push, with Rattle's build at its default level and at `-O3`:

| Program under test | Tests |
|---|---|
| all Rattle | `daemon.rs`, `keeper.rs` |
| Rattle's daemon, rustc's keeper | `daemon.rs` |
| rustc's daemon, Rattle's keeper | `daemon.rs` |
| the two in turn, also as each other's next daemon | `daemon.rs`, eleven times |
| one ring, with a process of each | tarae-ring's `process.rs`, eleven times |
| `same`: 20,000 random inputs to the emulator, the filters, JSON and the frames | output equal to rustc's |

`TARAE_PROGRAM` and `TARAE_RING_PEER` name the programs. `TARAE_KEEPER_PROGRAM`, when compiling, names the keeper that
the daemon starts.

The ring's order of operations was also read in the `-O3` code. `write` stores the claim, then does an `xchg` for the
fence, copies, and publishes the head with another `xchg`. `read_at` copies, does an `xchg` for the fence, and looks at
the claim again. That was done by hand, once; the workflow only prints how many such instructions each function has.
`no_wakeup_is_lost_between_processes` failed in two runs of three with the writer's store and its look at the flag
both relaxed, on an arm64 Mac. It did not fail with only the reader's store relaxed, so it says little about that side.

## What the source had to change

Rattle has a standard library of its own, which cannot start a process, and it refuses some of the language.

- `sys::start` starts the daemon and the keeper with `posix_spawn`, in both builds. Descriptors above 2 are closed in the
  child. Before this, a keeper kept whatever its caller had open, such as the pipe of a script that waited for its end;
  `nothing_that_the_caller_had_open_is_kept` failed on the old build.
- `sys::listener` is the listening socket.
- On Linux the keeper learns of its child's end from a `signalfd`, since C cannot call a Rattle function as a signal
  handler there. macOS keeps the handler and its pipe, and the port's Rattle can be called by C.
- A variadic C function is declared once for each list of arguments. Apple's arm64 has the variadic ones on the stack, so
  the declarations in `c/macos.rs` fill the registers first.
- Rattle's library reads every error number as Linux's, also on a Mac, where `EAGAIN` is 35. `error_of` translates. Before
  it, a keeper on a Mac took "try again" for a failure and dropped the rest of what was typed, from about 20 KB on.
- `Value` in `json.rs` no longer compares with a `str`.

## Speed and size

GitHub's `ubuntu-latest`, AMD EPYC 9V45, 4 cores, 7 rounds in turns, `tools/rattle-compare.py`: the median and, in
parentheses, the range. rustc is 1.93.1 with this repository's release profile (level 3, thin LTO, one codegen unit). The
last column is the ratio in an earlier run on another machine, an Intel Xeon 6975P-C. For times and sizes less is better,
for rates more.

| | rustc | Rattle -O3 | ratio | on the Xeon |
|---|---|---|---|---|
| program, KiB | 958 (958 to 958) | 1336 (1336 to 1336) | ×1.39 | ×1.39 |
| run, ms | 4.90 (4.73 to 5.11) | 4.78 (4.66 to 4.83) | ×0.98 | ×1.00 |
| get, ms | 2.60 (2.54 to 2.76) | 2.33 (2.28 to 2.38) | ×0.90 | ×0.87 |
| read, ms | 0.71 (0.69 to 2.61) | 0.65 (0.63 to 0.69) | ×0.92 | ×0.90 |
| ls of 20 sessions, ms | 37.69 (36.84 to 38.50) | 33.21 (32.60 to 33.85) | ×0.88 | ×0.83 |
| send until it is seen, ms | 24.39 (24.30 to 24.57) | 22.98 (22.75 to 28.24) | ×0.94 | ×0.95 |
| keeper, private KiB | 288 (288 to 292) | 288 (284 to 288) | ×1.00 | ×1.00 |
| read --history 10000, ms | 0.99 (0.97 to 1.00) | 0.98 (0.96 to 1.02) | ×0.99 | ×0.97 |
| daemon with 21 sessions, private KiB | 8140 (8140 to 8208) | 10924 (10856 to 11056) | ×1.34 | ×1.33 |
| kill -9 the daemon, then get, ms | 24.63 (22.73 to 42.14) | 42.03 (22.51 to 42.97) | ×1.71 | ×1.00 |
| 100 MiB of text through a session, ms | 1136 (1005 to 1240) | 1159 (1053 to 1180) | ×1.02 | ×1.22 |
| emulator, plain, MiB/s | 401 (397 to 405) | 525 (518 to 530) | ×1.31 | ×1.27 |
| emulator, dense-sgr, MiB/s | 175 (170 to 175) | 227 (225 to 228) | ×1.30 | ×1.35 |
| ring, writer: write 64-byte chunks, MB/s | 2910 (2900 to 2910) | 2710 (2710 to 2720) | ×0.93 | ×0.86 |
| ring, writer: write 4096-byte chunks, MB/s | 47130 (46890 to 47350) | 16280 (15550 to 16680) | ×0.35 | ×0.46 |
| ring, writer: write 65536-byte chunks, MB/s | 52940 (52700 to 53380) | 15770 (15750 to 15850) | ×0.30 | ×0.45 |
| ring, writer: write 1048576-byte chunks, MB/s | 52210 (51830 to 52630) | 17620 (17390 to 17910) | ×0.34 | ×0.55 |
| ring, writer + latch: plain text, MB/s | 18650 (18460 to 18690) | 12790 (12750 to 12920) | ×0.69 | ×0.91 |
| ring, writer + latch: coloured, MB/s | 1410 (1410 to 1410) | 2240 (2210 to 2250) | ×1.59 | ×1.35 |
| ring, reader: read_at 4096-byte buffer, MB/s | 49080 (47060 to 49300) | 20940 (20430 to 21160) | ×0.43 | ×0.80 |
| ring, reader: read_at 65536-byte buffer, MB/s | 51290 (49330 to 51730) | 23800 (23390 to 24130) | ×0.46 | ×0.83 |
| ring, reader: read_at 1048576-byte buffer, MB/s | 51160 (48940 to 51870) | 22560 (22430 to 22730) | ×0.44 | ×0.91 |
| ring, checkpoint: write_checkpoint, MB/s | 6420 (6130 to 6430) | 5140 (5120 to 5140) | ×0.80 | ×0.79 |
| ring, checkpoint: read_checkpoint, MB/s | 6280 (5960 to 6290) | 5410 (5390 to 5420) | ×0.86 | ×0.91 |
| ring, mode latch: plain text, 64 KiB chunks, MB/s | 28713 (27119 to 28746) | 71695 (71675 to 71784) | ×2.50 | ×2.77 |
| ring, mode latch: plain text, 4 KiB chunks, MB/s | 28353 (27016 to 28643) | 70449 (70392 to 70567) | ×2.48 | ×2.51 |
| ring, mode latch: plain text, 64-byte chunks, MB/s | 19179 (18106 to 19204) | 31697 (31501 to 31889) | ×1.65 | ×1.76 |
| ring, mode latch: coloured build log, 4 KiB, MB/s | 1454 (1449 to 1456) | 2620 (2590 to 2634) | ×1.80 | ×1.50 |
| ring, mode latch: random bytes, 64 KiB, MB/s | 16427 (15676 to 16530) | 36503 (36141 to 36857) | ×2.22 | ×1.88 |
| ring, mode latch: nothing but escapes, 64 KiB, MB/s | 692 (660 to 693) | 917 (897 to 925) | ×1.33 | ×1.07 |
| ring, mode latch: checked text, 64 KiB chunks, MB/s | 28365 (26449 to 28468) | 75112 (72068 to 77844) | ×2.65 | not run |

rustc for x86-64-v3, the level that Rattle's code is for, was measured too. In this run it differs from the plain build by
5% or less, but for the latch on plain text (up to 16% faster) and the time after a killed daemon (see below).

- Rattle is behind at copying into and out of the ring, by a factor of two to three on this machine. Its loop for
  `u64::from_ne_bytes` goes through the stack for each word. At 16 GB/s that isn't what limits a session, so the source
  stays as it is.
- Its daemon has a third more memory of its own, and its program is 39% larger. The cause of the memory was not looked for.
- It is behind at checkpoints too, by a fifth or less.
- It is ahead at the emulator (1.3 times) and at the mode latch. "Checked text" changes the input with each call and
  checks the answer, so that work was done and not optimized away.
- The time after a killed daemon is either about 23 or about 42 ms for every build, so its median says nothing.
- A session with 100 MiB of text was too noisy on the Xeon, and shows no difference here.
