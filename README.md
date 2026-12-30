# tarae

[![crates.io](https://img.shields.io/crates/v/tarae.svg)](https://crates.io/crates/tarae)
[![ci](https://github.com/midagedev/tarae/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/midagedev/tarae/actions/workflows/ci.yml)

Send a prompt to a coding agent running in a terminal, and know that it was submitted.

tarae runs Claude Code, Codex or any other terminal program in a real terminal, as itself, not headless. A script or
another agent starts it, puts a prompt in its input box, learns when its turn is over, and reads its screen. You can
look in at any time. It replaces `tmux send-keys`, `sleep` and polling `capture-pane`.

```sh
tarae run --label fix-login -- claude          # start a session; the program keeps running after this returns
tarae send --wait fix-login "Read issue 142
and propose a fix."                            # submit, then return when the turn is over
tarae read fix-login                           # what its terminal shows, as text
tarae attach fix-login                         # look in yourself; ctrl-] leaves, the program stays
```

## Install

macOS and Linux, with Rust 1.93 or later:

```sh
cargo install --locked tarae
```

There is nothing to set up: the first command starts the daemon. To let an agent drive other agents, give it
[`skills/tarae/SKILL.md`](https://github.com/midagedev/tarae/blob/main/skills/tarae/SKILL.md).

## Why not `tmux send-keys`

Because it exits 0 while the prompt is still sitting in the input box. We sent the same prompt in four ways to a freshly
started agent, five times each. A prompt counts as submitted when all of it reached the model's endpoint:

| | `send-keys … Enter` | `send-keys`, 0.5 s, Enter | `paste-buffer -p`, 0.5 s, Enter | `tarae send` |
|---|---|---|---|---|
| Claude Code, ready, one line | 5/5 | 5/5 | 5/5 | 5/5 |
| Claude Code, ready, 19 lines | **0/5** | **1/5** | 5/5 | 5/5 |
| Claude Code, just started, 19 lines | **0/5** | 3/5 | 2/5 | 5/5 |
| Codex, ready, one line | **0/5** | 5/5 | 5/5 | 5/5 |
| Codex, ready, 19 lines | **0/5** | **0/5** | 5/5 | 5/5 |
| Codex, just started, 19 lines | **0/5** | 4/5 | 2/5 | 5/5 |

Every tmux command in that table exited 0. If you stay on tmux, use `paste-buffer -p` and wait before Enter. The "just
started" rows are a race and come out differently each time. Versions, method and the script to repeat it are in
[`real-agents.md`](https://github.com/midagedev/tarae/blob/main/bench/results/2026-12-22-m4pro/real-agents.md).

## What it does

**`send` says whether the prompt was submitted.** It waits until the program takes pastes, pastes, waits until the paste
has been drawn, and presses Enter. It exits 0 only when something showed that the submit was taken, and 3 when nothing
did, so that a script can look instead of carrying on.

**It does not press Enter where Enter means something else.** When the agent reports a permission prompt, a trust dialog
or a menu, `send` refuses and types nothing. It also refuses while an attached person is halfway through a sentence.
`--force` overrides both.

**`wait` knows when a turn is over, and says how it knows.** Claude Code and Codex report their status to a terminal that
understands it (OSC 7501), and tarae does. For a program that reports nothing, a turn is over when nothing that it
started is still running and the screen has been quiet.

**`events` replaces polling.** You get one JSON line for each change, for one session or all of them.

**Sessions outlive the daemon.** A small process of its own holds each program's terminal. Kill the daemon with `-9`, and
the next command starts another that finds every session where it was. An attached person is reconnected.

**It knows the command that brings a program back,** if the program says it, as Codex does (OSC 7577). `get` shows it as
`resume`. It is signed for this session, so a file that is merely shown can't put a command there. tarae never runs
it by itself.

**It reaches the sessions of another machine** through a command that you give it, usually `ssh`, with tarae installed there:

```sh
tarae link devbox -- ssh -T devbox tarae bridge &    # keeps the line up, and starts it again when it breaks
tarae --host devbox list
tarae --host devbox attach fix-login
```

## In a script

Answers are JSON, one object per line; `run` prints the session's id and `read` prints text. The exit code says what to
do next:

| `tarae send` exits with | What happened | What to do |
|---|---|---|
| 0 | the submit was seen | go on |
| 3 | nothing showed that it was taken | `tarae read` and look; don't send again, the text may still be in the input box |
| 1, code `blocked` | the program waits for an answer | `tarae read`, then answer with `tarae keys fix-login down enter` or ask a person |
| 1, code `draft_present` | a person is writing there | leave it to them |
| 1, code `draft_unknown` | a person may have been, before this daemon came | read the screen; `--force` if the input box is empty |
| 124, with `--wait` | `--timeout` passed and the turn isn't over | `tarae wait` again |

A long prompt goes in on stdin: `tarae send fix-login < prompt.md`. To follow several sessions at once, read
`tarae events`:

```json
{"event":"status","session":"1","label":"fix-login","state":"blocked","blocked_kind":"permission","message":"approve Bash: make","tasks":0,"settled":true,"source":"osc7501"}
```

`source` says where the state comes from: the program itself (`osc7501`), a hook that ran `tarae report` (`reported`), the
processes it started (`children`), or only a quiet screen (`output`).

`tarae --help` has all commands. The command line is a thin client of a unix socket that any program can speak to; its
[methods](https://github.com/midagedev/tarae/blob/main/docs/design.md#api) are in the design document.

## How it works

```
 your script ── unix socket ──▶ daemon ──▶ keeper ── terminal ── claude
                                   ▲          │
                                   └── ring ◀─┘   every byte of output, in order
```

Each session has a **keeper**, a small process that owns the terminal and does little more than copy bytes. It writes the
output to a **ring** in shared memory. The **daemon** reads the rings and works out everything else from them: the
screen, the status, the events. So the part with most of the code can crash or be upgraded while the programs run.
[`docs/design.md`](https://github.com/midagedev/tarae/blob/main/docs/design.md) has the whole design and its reasons.

## Speed

Medians on an Apple M4 Pro, 20 samples unless a cell says otherwise, each tool called through its command line, measured
on 2026-12-22. The agent is [tongs](https://github.com/midagedev/tongs) with a scripted model. hc is another daemon that
hosts agent sessions.

| | tarae | hc 0.1.17 | tmux 3.6a |
|---|---|---|---|
| start a session, command returns | 7.4 ms | 18 ms | 6.3 ms |
| send a three-line prompt, command returns | 56 ms | 208 ms | 4.7 ms |
| sent right after start: turns that ran | 20/20 | 20/20 | 0/20 |
| the same, agent one second slower to start | 20/20 | 0/20 | 0/20 |
| read the agent's screen | 2.2 ms | 5.3 ms | 3.9 ms |
| `wait`, for an agent that reports no status | 1.6 s after the turn ended | not within 10 s, 5 of 5 | no such command |
| memory per session, 3 samples | 2.1 MB | 0.44 MB | 0.04 MB |

tmux sends faster because it waits for nothing; the third and fourth rows are what that costs. tarae uses the most memory
of the three: a process for each session, plus the screen and its history. Method and full tables:
[`bench/results/2026-12-22-m4pro`](https://github.com/midagedev/tarae/blob/main/bench/results/2026-12-22-m4pro/README.md).

## What is checked, and how

- **Proofs.** For many functions of the core, a prover has checked that they do what a written contract says, for every
  input: among them the frames between the processes, the JSON parser, the filter in front of an attached terminal, and
  what a client is sent to draw a screen again. The same functions were also broken on purpose, in almost 700 places
  altogether, and the prover refused each of them. This does not mean that tarae has no bugs.
  [`docs/proofs.md`](https://github.com/midagedev/tarae/blob/main/docs/proofs.md) says what is proved, what is assumed,
  and what is only tested. The prover is that of [Rattle](https://github.com/anthropics/rattle), run through a
  [port to macOS](https://github.com/punnerud/rattle-macos) that isn't Anthropic's.
- **Tests** start real daemons and real programs, and kill them.
- **Two compilers.** The same source is built with rustc and with Rattle, and CI tests the two builds against each
  other on Linux. What `cargo install` gives you comes from rustc.

## Security and privacy

- There is no telemetry, and the program contains no network code; `tarae link` runs the command that you give it. The daemon listens on a unix socket in `~/.tarae`
  and accepts only your own user.
- What programs print is kept in shared memory, not on disk. When that is full, as it soon is in a container with the
  default 64 MB, a session's output goes to a file that only you can read, until `tarae rm`.
- [yeoul](https://crates.io/crates/yeoul), the terminal emulator, is the only dependency from outside this repository.

## Limits

- It is early, and the interface will change.
- It is not a multiplexer: no panes, no tabs, no sidebar. Use it under one.
- Tried with Claude Code 2.1.354, Codex 0.177.4 and tongs. Others should work if they use bracketed paste, but that has
  not been checked. For a program that doesn't, there is `send --raw`.
- `blocked` is only as good as the agent's own report. A dialog that the agent doesn't report is not recognised.
- A person's draft is noticed only when it is typed through `tarae attach`.
- `read --history` has the last 10,000 lines above the screen, and can have fewer after a daemon restart. It says so on
  stderr when older lines may be gone.
- `tarae attach` doesn't show pictures. Programs are told that pictures work only when a client says that it draws them.
- There is no Windows build to download. The source has one, tried on Windows 11 only: see
  [the design](https://github.com/midagedev/tarae/blob/main/docs/design.md#windows).

## Contributing

Bug reports, fixes and ideas are welcome, in English or Korean, also when made with coding agents. The most useful are
reports of agents that tarae wasn't tried with:
[`CONTRIBUTING.md`](https://github.com/midagedev/tarae/blob/main/CONTRIBUTING.md).

| Crate | |
|---|---|
| [`tarae`](https://github.com/midagedev/tarae/tree/main/crates/tarae) | the keeper, the daemon and the command line |
| [`tarae-ring`](https://github.com/midagedev/tarae/tree/main/crates/tarae-ring) | the shared memory that a keeper writes and the daemon reads |
| [`tarae-vt`](https://github.com/midagedev/tarae/tree/main/crates/tarae-vt) | bytes in; screen, status and a terminal's replies out |
| [`tarae-bench`](https://github.com/midagedev/tarae/tree/main/crates/tarae-bench) | the measurements above, for each of the tools |

[MIT](https://github.com/midagedev/tarae/blob/main/LICENSE)
