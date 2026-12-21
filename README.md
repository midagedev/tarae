# tarae

tarae keeps terminal programs alive and lets other programs talk to them. Start a coding agent in a real
terminal, put a prompt in its input box, find out when it has stopped working, read its screen, and come back
to it later. The agent runs as itself, in its own interface; nothing is run headless.

Early work: not released, the interface will change, and it has only ever run on macOS (the runtime crates
type-check for Linux; nothing has been executed there).

```sh
id=$(tarae run --label fix-login -- tongs chat) # a session; the program keeps running after this returns
tarae send fix-login "Read issue 142 and propose a fix."
tarae wait fix-login                            # returns when the agent has stopped working
tarae read fix-login                            # what its terminal shows, as text
tarae paste fix-login "one more thing: ..."     # into the input box, not submitted
```

Agents tried so far: [tongs](https://github.com/midagedev/tongs), which every number below was measured with,
and Claude Code 2.1.353, tried by hand and not in the tables. Claude Code asks its terminal whether it takes
status reports; tarae answers, and from then on Claude Code states its own status. In that one session `wait`
returned in the same second its turn ended (three turns, one of them sent with `send --wait` on top of an
earlier finished turn), a permission prompt read as `blocked` with kind `permission`, and Esc in the middle of
a turn read as `idle` one second later. No hook was needed. An earlier version of this page said `wait` was not
reliable with Claude Code; that was concluded without watching a turn and was wrong.

## What it does differently

**A prompt is delivered, not typed at a guess.** `send` waits until the program has asked for bracketed
paste, pastes, waits for the program's redraw of the paste to go quiet, presses Enter, and reports what it
saw that showed the submit was taken. `paste` stops before Enter. A program that never turned bracketed paste
on is refused a multi-line paste unless the caller says `--raw`: a shell would run each line.

**It says when a turn is over, and how it knows.** `wait` returns on the program's own word when there is one
(a hook calling `tarae report`, or OSC 7501 status), and otherwise when nothing the turn started is still
running and the screen has been quiet. The answer names its source, so a caller can tell a statement from an
inference.

**The daemon is disposable.** Each session has a small keeper process that owns the terminal and copies its
output into shared memory. The daemon derives screens and status from that memory. Kill it with `-9` and the
next command starts another, which finds every session where it was.

## Measured

One machine (Apple M4 Pro), tongs as the agent against a scripted model, every number including the command's
own start-up. The timing rows are p50 over 20 runs from a single invocation that measured the three tools one
after another with nothing else running
([`same-run.md`](bench/results/2026-12-22-m4pro/same-run.md)); the last two rows are from 3 runs each, taken
separately ([`comparison.md`](bench/results/2026-12-22-m4pro/comparison.md), which also has zellij, shpool,
abduco and dtach). Both files list every failure and how each cell was obtained.

| | tarae | herdr-core `hc` 0.1.17 | tmux 3.6a |
|---|---|---|---|
| start a session, command returns | 8.7 ms | 23.1 ms | 8.8 ms |
| send a 3-line prompt, command returns | 39 ms | 227 ms | 18 ms |
| …sent right after start: turns that ran | 20/20 | 20/20 | 0/20 |
| …same, agent 1 s slower to start | 20/20 | 0/20 | 0/20 |
| paste without submitting | 28 ms | no such call | 20 ms |
| wait for the turn to end, agent reporting no status (5 turns) | returns 1.6 s after the answer is drawn | never returned (5/5 hit the 10 s limit) | no such call |
| read the screen | 2.8 ms | 9.5 ms | 4.2 ms |
| program and input survive the server's `kill -9` (3 runs) | 3/3 | 3/3 | 0/3 |
| memory per session (3 runs) | 2.1 MB | 0.44 MB | 0.04 MB |

What the table does not flatter. tmux types faster because it waits for nothing, which is the 0/20 two rows
down. tarae's `wait` is 1.6 s late when the agent says nothing about its state: tongs keeps repainting for
about a second after its answer (measured on the relay's log), and tarae then wants 600 ms of quiet. tarae
uses about five times hc's memory per session. And the send is six times faster than hc's, not ten.

## Not there yet

An attach client for a person to look in on a session; an event stream; protection for a draft the person was
typing when a prompt arrives; hooks installed for each agent; Linux and Windows. Screen recovery after a
daemon restart replays a snapshot whose known gaps are listed on `Terminal::snapshot` in `tarae-vt`.

## Layout

- `crates/tarae`: the keeper, the daemon and the command line. `docs/design.md` is the design they follow.
- `crates/tarae-ring`: the shared memory a keeper writes and the daemon reads.
- `crates/tarae-vt`: bytes in; screen, status and a terminal's replies out.
- `crates/tarae-bench`: the scripted model server, a relay that timestamps every byte crossing a terminal,
  and the harness that runs the same scenarios against each runtime.

No telemetry, and the runtime crates (`tarae`, `tarae-ring`, `tarae-vt`) contain no network code: the daemon
listens on a unix socket in `~/.tarae` and checks the caller's user id. The bench crate's scripted model is a
loopback HTTP server, because that is what the agent under test talks to.

MIT.
