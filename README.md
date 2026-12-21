# tarae

tarae keeps terminal programs alive and lets other programs talk to them. Start a coding agent in a real
terminal, put a prompt in its input box, find out when it has stopped working, read its screen, and come back
to it later. The agent runs as itself, in its own interface; nothing is run headless.

Early work: not released, the interface will change, macOS only so far (Linux compiles and is untested).

```sh
id=$(tarae run --label fix-login -- claude)     # a session; the program keeps running after this returns
tarae send fix-login "Read issue 142 and propose a fix."
tarae wait fix-login                            # returns when the agent has stopped working
tarae read fix-login                            # what its terminal shows, as text
tarae paste fix-login "one more thing: ..."     # into the input box, not submitted
```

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
own start-up. Cells are p50 over 20 runs unless noted. The full tables, the failures and the method are in
[`bench/results/2026-12-22-m4pro`](bench/results/2026-12-22-m4pro/comparison.md); the other tools' rows were
measured the day before.

| | tarae | herdr-core `hc` 0.1.17 | tmux 3.6a |
|---|---|---|---|
| start a session, command returns | 9.6 ms | 23.4 ms | 8.7 ms |
| send a 3-line prompt, command returns | 37 ms | 226 ms | 18 ms |
| …sent right after start: turns that ran | 20/20 | 20/20 | 0/20 |
| …same, agent 1 s slower to start | 20/20 | 0/20 | 0/20 |
| paste without submitting | 28 ms | no such call | 5.8 ms |
| wait for the turn to end (agent reports no status) | returns, 1.6 s after the turn's last line | does not return (10/10 timed out) | no such call |
| read the screen | 3.1 ms | 9.8 ms | 4.3 ms |
| program and input survive the server's `kill -9` | 3/3 | 3/3 | 0/3 |
| memory per session | 2.1 MB | 0.44 MB | 0.04 MB |

What the table does not flatter: tmux is faster at typing because it does not wait for anything, which is the
0/20 two rows down. tarae's wait is slow to notice the end of a turn when the agent says nothing about its
state, because it has to see the screen stay quiet; and it uses more memory per session than hc.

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

No telemetry and no network code: the daemon listens on a unix socket in `~/.tarae` and checks the caller's
user id.

MIT.
