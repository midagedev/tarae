# tarae

Send a prompt to a coding agent running in a terminal, and know that it was submitted.

tarae runs Claude Code, Codex or any other terminal program in a real terminal, as itself, not headless. Other
programs start it, put a prompt in its input box, learn when its turn is over, and read its screen. A person can
look in at any time. It is the layer for scripts and orchestrators that today call `tmux send-keys`, sleep, and
poll `capture-pane`.

```sh
tarae run --label fix-login -- claude          # a session; the program keeps running after this returns
tarae send --wait fix-login "Read issue 142
and propose a fix."                            # submitted, then returns when the turn is over
tarae read fix-login                           # what its terminal shows, as text
tarae attach fix-login                         # look in on it yourself; ctrl-] leaves, the program stays
```

## Why not `tmux send-keys`

Because it exits 0 when the prompt is still sitting in the input box. The same prompt sent four ways to a freshly
started agent, five trials each, counted as submitted when the whole prompt reached the model endpoint:

| | `send-keys … Enter` | `send-keys`, 0.5 s, Enter | `paste-buffer -p`, 0.5 s, Enter | `tarae send` |
|---|---|---|---|---|
| Claude Code, ready, one line | 5/5 | 5/5 | 5/5 | 5/5 |
| Claude Code, ready, 19 lines | **0/5** | **1/5** | 5/5 | 5/5 |
| Claude Code, just started, 19 lines | **0/5** | 3/5 | 2/5 | 5/5 |
| Codex, ready, one line | **0/5** | 5/5 | 5/5 | 5/5 |
| Codex, ready, 19 lines | **0/5** | **0/5** | 5/5 | 5/5 |
| Codex, just started, 19 lines | **0/5** | 4/5 | 2/5 | 5/5 |

Every tmux command in that table exited 0. If you stay on tmux, use `paste-buffer -p` and wait before Enter; the
"just started" rows are a race and come out differently each time. Versions, method and the script to repeat it:
[`real-agents.md`](https://github.com/midagedev/tarae/blob/main/bench/results/2026-12-22-m4pro/real-agents.md).

## What it does

**`send` waits for the program instead of sleeping, and says what it saw.** It pastes once the program takes
pastes, presses Enter once the paste has been drawn, and exits 0 only when something showed the submit was taken.
If the prompt is still at the cursor it exits 3, so a script can look instead of carrying on.

**It does not press Enter where Enter means something else.** At a permission prompt, a trust dialog or an
"Update now?" menu that the agent reports, `send` refuses with `blocked` and types nothing. If a person is
attached and halfway through a sentence, it refuses with `draft_present`. `--force` overrides both.

**`wait` knows when a turn is over, and how it knows.** Claude Code and Codex state their status to a terminal
that says it understands (OSC 7501), and tarae does. For a program that says nothing, a turn is over when nothing
it started is still running and the screen has been quiet; the answer names which of the two it was.

**`events` replaces polling.** One JSON line per change, for one session or all of them:

```json
{"event":"status","session":"1","label":"fix-login","state":"blocked","blocked_kind":"permission","message":"approve Bash: make","tasks":0,"settled":true,"source":"osc7501"}
```

**It knows how to bring a program back, if the program says so.** Codex and others tell their terminal the command that
continues a conversation (OSC 7577), and `get` has it as `resume`, signed for this session: a file that is shown can't put a
command there. tarae never runs it by itself.

**Sessions outlive the daemon.** Each program's terminal is held by a small process of its own. Kill the daemon
with `-9` and the next command starts another that finds every session where it was; an attached person is
reconnected.

## Install

macOS and Linux, Rust 1.93:

```sh
cargo install --locked tarae
```

[`skills/tarae/SKILL.md`](https://github.com/midagedev/tarae/blob/main/skills/tarae/SKILL.md) teaches an agent to drive other agents with it.

## Speed

Medians on an Apple M4 Pro, 20 samples unless a cell says otherwise, each tool called through its command line.
The agent is tongs with a scripted model. hc is another daemon that hosts agent sessions.

| | tarae | hc 0.1.17 | tmux 3.6a |
|---|---|---|---|
| start a session, command returns | 7.4 ms | 18 ms | 6.3 ms |
| send a three-line prompt, command returns | 56 ms | 208 ms | 4.7 ms |
| sent right after start: turns that ran | 20/20 | 20/20 | 0/20 |
| the same, agent one second slower to start | 20/20 | 0/20 | 0/20 |
| read the agent's screen | 2.2 ms | 5.3 ms | 3.9 ms |
| `wait`, for an agent that reports no status | 1.6 s after the turn ended | not within 10 s, 5 of 5 | no such command |
| memory per session, 3 samples | 2.1 MB | 0.44 MB | 0.04 MB |

tmux sends faster because it waits for nothing; the third and fourth rows are what that costs. Of tarae's 56 ms, 25 are spent
making sure the prompt stays gone from the input box; an agent that reports its status can end that sooner. tarae uses the
most memory of the three: a process per session, plus the screen and its history. Most of the process is what macOS
charges for any: 1.3 MB, where a C program that only waits has 1.2. Method and full tables:
[`bench/results/2026-12-22-m4pro`](https://github.com/midagedev/tarae/blob/main/bench/results/2026-12-22-m4pro/README.md).

## Limits

- Early: the interface will change, and there is no Windows build to download. The source has one, see
  [`docs/design.md`](docs/design.md#windows).
- Agents tried: Claude Code 2.1.354, Codex 0.177.4 and [tongs](https://github.com/midagedev/tongs). Others should
  work as far as they use bracketed paste; whether they do has not been checked.
- `blocked` is only as good as the agent's own report. A dialog the agent does not report is not recognised.
- A person's draft is noticed only when it is typed through `tarae attach`.
- When shared memory is full, as it soon is in a container with the default 64 MB, a session's output is kept in a
  file (mode 0600) until `tarae rm`.
- Screen recovery after a daemon restart replays a snapshot whose known gaps are listed on `Terminal::snapshot`
  in `tarae-vt`.
- Programs are told that pictures work (kitty's protocol, sixel) only when a client says that it draws them. `tarae attach`
  does not say so.
- `read --history` has the last 10,000 lines above the screen, and can have fewer after a daemon restart. It says so
  on stderr when older lines may be gone.
- It is not a multiplexer: no panes, no tabs, no sidebar. Use it under one.

## Contributing

[`CONTRIBUTING.md`](https://github.com/midagedev/tarae/blob/main/CONTRIBUTING.md). Contributions made with coding agents are welcome.

## Layout

- `crates/tarae`: the keeper, the daemon and the command line. `docs/design.md` is the design they follow.
- `crates/tarae-ring`: the shared memory a keeper writes and the daemon reads.
- `crates/tarae-vt`: bytes in; screen, status and a terminal's replies out.
- `crates/tarae-bench`: the scripted model server, a relay that timestamps every byte crossing a terminal,
  and the harness that runs the same scenarios against each runtime.

No telemetry, and the runtime crates (`tarae`, `tarae-ring`, `tarae-vt`) contain no network code: the daemon
listens on a unix socket in `~/.tarae` and checks the caller's user id.

MIT.
