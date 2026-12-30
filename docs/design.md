# tarae — design

Status: decisions for the first build. Numbers marked *(target)* are goals to be checked by `tarae-bench`, not
measurements. Measured numbers live in `bench/results/`.

## What it is for

A program (an issue tracker, a script, another agent) wants to start a coding agent in a real terminal, put text in
its input box, learn when it is working and when it is waiting, read what it showed, and let a person take the
terminal over at any time. The session must outlive whatever started it.

tarae is that runtime and nothing else: no panes, no layouts, no agent registry, no accounts, no network. (Another
machine is reached through a command such as `ssh`, see [below](#another-machine).)

## What the existing tools get wrong (the bar)

From the issue trackers of the tools in this space and from measuring them here:

1. **State that is true.** Tools report idle while a background task runs, or know nothing unless the agent speaks
   OSC 7501. `hc wait` on an agent that does not emit 7501 never returns (measured with tongs).
2. **Prompt delivery that is safe.** Prompts typed before the agent is ready are lost; a fixed sleep stands between
   paste and Enter (`hc send`: 230 ms measured, 200 of it a sleep); nothing says whether the submit was seen.
3. **Sessions that survive the runtime.** A crash or an upgrade of the server takes the terminals with it, or the
   scrollback.
4. **A documented local API with caller checks.**
5. **Cost.** Tens of milliseconds per call and megabytes per session add up when an orchestrator polls.

"10x" is claimed only where a baseline sleeps, polls, replays or copies. Raw pty throughput is bounded by the kernel
and is expected to be at par.

## Shape: a keeper per session, one replaceable daemon

```
 caller ── unix socket ──▶ taraed ──(control socket)──▶ keeper ── pty ── program
 (CLI, gadak, agent)         │  ▲                          │
                             │  └──── shared ring ◀────────┘  (every output byte, in order)
                             └─ VT state, status, events — all derived from the ring
```

**keeper** — one small process per session. It is the session: it owns the pty master and the child, and it is the
only process that ever reads the pty. It does three things: copy pty output into the session's ring, write input it
is handed to the pty, and report the child's exit. It parses nothing. It is started detached (own session, no
controlling terminal), so it outlives the caller and the daemon. Because it is small and never changes behaviour
with features, it is the part that must not crash, and it is written to be audited in one sitting.

**ring** — a fixed-size single-writer ring per session, memory-mapped by the keeper (writer) and the daemon
(reader). Positions are absolute byte offsets (`u64`), so a reader that fell more than one ring behind knows it and
knows by how much. The writer never blocks on a reader: a slow or dead daemon cannot stall the program. It can only slow it
down, see `is_outrun` in `keeper.rs`: a program that writes in large pieces while a daemon is connected that hasn't had
everything for a quarter of the ring waits 10 microseconds or more for each kilobyte.

The ring lives in POSIX shared memory by default: what a program prints includes secrets, and a terminal that
quietly writes its scrollback to disk is not what anyone expects. It survives the daemon, not a reboot.
When shared memory has no room for another ring (a container gets 64 MB unless told otherwise, about twenty sessions),
the ring is a file in the session's directory instead (0600, in a 0700 directory), and what the program prints is
on disk until `rm`. A session that starts is worth more than one that refuses to.

Beside the bytes the mapping carries three small things that make recovery exact:

- **a mode latch.** The one exception to "the keeper parses nothing": a fixed-table matcher for the handful of
  DEC private modes a caller's safety depends on (2004 bracketed paste, 1049 alternate screen, 1004 focus). A
  program turns bracketed paste on once, in its first bytes; after the ring wraps, no replay can recover that.
  The latch can.
- **checkpoints.** The daemon stores a snapshot (the escape sequences that repaint screen and modes), the status,
  and the ring position they describe, in two alternating slots, at least once per half ring. A restarted daemon
  feeds the newest snapshot to a fresh emulator and replays from its position. A snapshot has 512 KiB and takes as many
  of the last 2,000, 1,000, 500, 250 or 125 lines above the screen as fit; after a restart those and what came since are
  the scrollback. It starts from the checkpoint before the newest instead if the ring still has all that came after that
  one, with a quarter of the ring to spare, and the size is the same: the same number of lines, and more output after them.
  Links (OSC 8) come with it, the newest 64 KiB of each screen, or none if there is no room for the lines with them.
  If no checkpoint covers the bytes
  still in the ring, the screen is reported as `unknown` until the program repaints; tarae does not guess.
- **`answered`**, the position up to which terminal queries have been replied to (see below).

**taraed** — the daemon. Everything a caller sees is derived state it computes by reading rings: the screen, the
modes (bracketed paste, alternate screen), the title, the status, the events. It holds nothing that cannot be
rebuilt, or it writes it down ([what a daemon leaves to the next one](#what-a-daemon-leaves-to-the-next-one)): after a crash, `kill -9` or an upgrade it scans the state directory, reconnects to the keepers, replays
each ring, and is back with the same screens. Callers auto-start it.

It answers nobody until that replay is done, five seconds at most, because a screen half replayed would pass for
the program's. A caller whose daemon dies under it is connected to the next one and asks again if asking twice is
the same as asking once (`get`, `read`, `wait`, `events`, ...). `run`, `send`, `paste`, `keys` and `type` are never
asked twice; they first ask something harmless, so that they are not handed to a socket whose daemon was just
killed. A program that calls back while `run` is still recording it waits for that.

Why not one process per session doing everything (abduco plus a parser)? A parser bug would take the program with
it. Why not one daemon owning the ptys (tmux, the usual shape)? Then the daemon cannot be replaced while sessions
run. The split puts all the code that grows on the side that is allowed to die.

Why a ring instead of a socket between keeper and daemon? No backpressure path from daemon to program, no data lost
while the daemon is away, one mechanism for "live stream", "history" and "recovery", and a viewer can be handed the
ring to read output with no hop at all.

## The terminal model

The daemon runs each ring through a terminal emulator core (grid, scrollback, modes) and a second, narrow scanner
for the sequences an emulator ignores but tarae lives on: OSC 7501 (program status), OSC 133 (shell prompt marks),
OSC 7 (cwd), OSC 0/2 (title), OSC 9/777 (notifications).

A program on a pty with no terminal attached still asks its terminal questions (device attributes, cursor
position, the 7501 `?` query, colours, keyboard protocol). Nobody answers in a detached multiplexer, and programs
wait or degrade. tarae answers as a terminal: the daemon writes the replies back through the keeper, and replies to
the 7501 query with the vocabulary of spec rev 0.4 before the DA1 reply, as the spec asks.

OSC 7577 (what brings the program back) is read here too, and judged elsewhere: see below.

A reply is typed into the program, so a query must be answered exactly once and only while it is fresh. The daemon
advances `answered` in the shared mapping before it writes a reply, never answers a query below it, and never
answers one it meets while replaying history: a query the program asked while the daemon was away stays
unanswered, which a program handles, rather than arriving late in its input box, which it does not.

### Colours

Agents ask for the background (OSC 11) as they start and choose their colours by the answer. The daemon answers, often
with nobody attached, so whoever draws the sessions says once for all of them what they look like: `colors` with
`foreground`, `background` and `cursor` as `#rrggbb`, and `dark`, true or false. What was said last counts. It is kept in the
file `colors` of the runtime directory for the next daemon. Until somebody has said it, the answer is light grey on nearly black, and
`CSI ? 996 n` (is it dark?) gets none.

A program that turned mode 2031 on is told when dark becomes light or back: once, by the daemon, attached or not. Another
theme that is as dark isn't told, as the mode has no words for that. A client whose terminal reports the change by itself, as
the one around `tarae attach` does, still may; the daemon passes on whichever comes first and drops the same said again. The mode is
part of a checkpoint, so the next daemon knows who wants to hear. Only if it finds no checkpoint in the ring does it not.

### Pictures

The core keeps what a program shows with kitty's graphics protocol, sixel or iTerm2's `File=`, up to 32 MiB for a session,
whether anybody can see it or not: the next client may. What a program is *told* depends on who is attached, because a
program that hears yes sends pictures instead of its text fallback:

- A client says in `attach` that it draws pictures (`images: true`) and how large a cell is (`cell_width`, `cell_height`, in
  pixels). `session.run` takes the same, for a program that asks before anybody has attached.
- Pictures work while every client that types says so. Then the device attributes have the `4` of sixel, and commands of
  kitty's protocol and XTSMGRAPHICS are answered. Otherwise neither is: that is how a terminal without them behaves.
  `tarae attach` says nothing, as it doesn't know what the terminal around it can do, so there the answer is no.
- The name in the answer to `CSI > q` (XTVERSION) goes with that: `yeoul` and its version while pictures work, `tarae` and its
  version otherwise. Some programs show pictures only in terminals that they know by name, and the one that draws them is the
  client's yeoul. `TERM_PROGRAM` is another thing, the application that a person sees the program in. `session.run` takes it as
  `app` and `app_version`, and without them it is `tarae`. It stays as it was at the start, whoever attaches. One in `env` is left
  out: that is the terminal around the caller.
- `CSI 14 t` and `CSI 16 t` are answered once a cell's size is known, by the client that spoke last. `get` has it as `cell`, for a
  guest, whose own cells the program never hears of: it needs this one to lay pictures out as the session does.
- When everybody has left, what was last true stays so, also for the next daemon, which reads it from the file `view`. So a
  program that was told yes can get a client later that draws nothing. It isn't told, as no protocol has a message for that.
- A client with `images` gets the pictures in its snapshot, the newest 16 MiB of each screen, as commands of kitty's
  protocol. One of them has a key of the core's own (`B=1`, a picture that is the content of its cells), so such a client
  has to have the same core. With `image_bytes` it gets no more than that, as for a slow line. A checkpoint has room for 192 KiB. After a daemon's restart larger ones come back only if the
  ring still has them.
- A new size in pixels is a frame of its own, before the older one with columns and rows: whoever doesn't know it skips it,
  and whoever does ignores the second. The program gets one SIGWINCH.

A larger screen takes lines back from the scrollback, but not for a program on Windows. The console there knows only its
screen and draws it anew from the first row after each change of size, so what came back would be written over. The answer to
`attach` says which it is (`scrollback_stays`), and the client's own terminal has to do the same, on whatever system it runs. An
older daemon says nothing, and takes them back.

The emulator is touched by one file (`core.rs`), so the core can be replaced without touching the rest.

The emulator core, yeoul, is the binary's only dependency from outside this repository: the C library's functions it calls are declared in `sys/c.rs` and in
tarae-ring's `c.rs`, and `json.rs` is the JSON it speaks. The `libc` and `serde_json` crates are what the tests
compare these with.

## Status: say only what is known, and say how it is known

```json
{"state":"working","source":"osc7501","tasks":1}
{"state":"blocked","source":"osc7501","blocked_kind":"permission","message":"approve Bash: make","tasks":0}
{"state":"working","source":"children","detail":"1 child process","since_ms":420}
{"state":"quiet","source":"output","quiet_ms":1500,"ready":true}
```

Sources, strongest first:

0. **Reported**: the program, or a hook of it, ran `tarae report <state>` (the session is in its environment as
   `TARAE_SESSION`). Agents that have hooks but no 7501 can be exact this way. It is kept in a file beside the
   session, since the ring cannot bring back what was never in the output.
1. **OSC 7501**, kept per task id. The session is `blocked` while *any* id is blocked, since nothing but an answer
   ends that, and a background task running beside the question must not hide it. Otherwise it is `working` while
   any id is working: the root saying `done` while a background task still runs does not make the session idle.
   `blocked` carries its `kind`, and `message` what is asked. `tasks` counts the ids below the root that work or wait.
2. **OSC 133** for shells: a command is running between `C` and `D`.
3. **The process tree** under the program, against a baseline: an agent with MCP or language servers always has
   descendants, so what counts is descendants born after the last submit (or after `ready` was first seen). A
   build, a test run or a `sleep` started by the turn makes it busy whatever the screen says. The keeper answers
   this from the OS; it needs no cooperation from the agent.
4. **Output**: only ever reported as `quiet` with its age, never promoted to `idle`. The age counts from the last output, from
   the last input, or from when a child of the turn was last seen running, whichever was last. A program whose build has just
   ended hasn't said yet what came of it, however long ago it wrote something.

`ready` means "a paste will be taken as a paste": bracketed paste is on, and the program is neither `working` nor
`blocked`.
`tarae wait` takes the states and sources a caller will accept, so "wait until done" on an agent without 7501
returns on `quiet` + no children instead of hanging, and says that is what it returned on.

## What brings a program back

A program can say which command resumes it: OSC 7577, the
[Program Resume Protocol](https://superlogical.com/rex/docs/build/program-resume), rev 0.6. tarae keeps the command and tells it
as `resume` in `get` and `ls`: `{"argv":["codex","resume","ID"],"cwd":"/work","time":1795543200}`, or `null`. It never
runs it. Whoever does should ask a person first, as this is a command that a program chose.

**Who can say it.** Whatever is shown on a terminal can contain such a report: a file, a log, what another machine sends over
ssh. So each session's program gets a token of its own in `OSC7577_TOKEN`, and a report ends with a SHA-256 over itself and
the token. One with a wrong hash, or a time more than 60 seconds from the clock's, or older than the last one of the same process
is as if it weren't there. So are those in a ring's history after a daemon's start. A program that has the token can say anything: that is every
program in the session that wasn't denied it by the one that started it. Other programs of the same user can read it from the
environment, and could write to the session's directory anyway.

**Where the token is.** In the program's environment, in the daemon, and in the keeper, which tells it to each daemon that
connects (`RESUME_TOKEN` in `wire.rs`). In no file, so that a backup of tarae's directory can't sign anything, and in no
answer. A session whose keeper is from before this has no token, and its `resume` stays `null`. A daemon from before it skips
the frame. The token of a terminal around the caller isn't passed on, and root's programs get none.

**What is kept.** One command for a session, in the file `resume` beside its record (0600), written when it is said, so that it
outlives the daemon. `clear` removes it, and so does a report with a right hash that breaks a rule: whatever the program
wanted to say, the command before it no longer holds. The process it is about has to be the session's program or below it. If
both report, the upper one counts, as it brings back what it started. When the process ends and the session goes on, as in a
shell, the command goes two seconds later. When it is the session that ends, it stays until `rm`.

A report may have 8 KiB and 256 arguments. Not done: what was said while no daemon ran is lost until the program says it
again, and without `cwd` in the report there is none in the answer, though the protocol would have tarae look up the process's.

## A session apart from the others, on a Mac

macOS puts every process in a coalition, that of whoever started it, and there is no way out of it: `setsid` and a second
fork change nothing, and `coalition_create` is only for root. So all sessions share the one of the program that started
the daemon. When an app ends, `loginwindow` looks at its coalition, and if it gets no answer about what may stay there it sends
SIGTERM to all that is left in it. A test that opens a window is such an app. One that ran in one session ended 11 others, and
their agents, on 2026-12-26 (macOS 27.3; it took 24 more tries without seeing it once).

What `launchd` starts has a coalition of its own. With `TARAE_APART` in the daemon's environment, or `daemon::keep_apart()` in a
program that has the daemon in it, a keeper is a job of `gui/UID` that runs once (`sys/apart.rs`): `launchctl bootstrap` of a file that
is deleted again, and the program, folder and environment go to the keeper over a socket that only this user can open, so
that they are in no file. The job is gone as soon as the keeper has forked. It takes 10 to 17 ms more. Without a login on the
screen, as over ssh, there is no `gui/UID`, and the keeper is started as ever.

It isn't the usual way because of what macOS asks for: a program that `launchd` started answers for itself when it wants the
Desktop folder or the microphone, and not the terminal it was started from. For an app that has its own keeper in it nothing
changes.

This doesn't save the session in which the app ran. Therefore the keeper, when it is told to stop, writes the name of the process that
said so into `stopped`, before it hangs up on the program. `get` and `ls` have it as `stopped_by` once the session has ended: a
name, an empty text if that process had gone already, or `null` if nobody told the keeper to stop.

## Putting text in a program

- `paste` — text into the input box, no submit. Refused unless bracketed paste is on (so a shell prompt never
  executes a multi-line paste), unless `--raw`.
- `send` — paste, then submit. No fixed sleep: after the paste tarae waits for the program's echo to settle
  (output following the paste, then a short quiet gap, bounded), presses Enter, and watches for evidence that the
  submit was taken: a stated status, a new child process, or output after which the prompt is no longer at the
  cursor. The answer says which: `{"submitted":"observed","evidence":"osc7501"}`. The prompt
  has to stay gone from the cursor for 25 ms, or 250 ms when the cursor's line is blank, or a redraw caught halfway
  would count; and output is no evidence when the paste itself was never seen on the screen. Output with the prompt still at
  the cursor is `"unconfirmed"` (an Enter taken as a line break looks like that), no output is `"unobserved"`, and
  the command exits 3 for both. tarae never presses Enter a second time on its own: the first may only be slow.
- At a question (`blocked`), Enter picks the highlighted answer. `send` and `paste` refuse there unless `--force`.
- A send before the program is ready waits for `ready` (bounded) instead of typing into the void.
- A person's draft is not overwritten. All input passes through tarae, so it knows when an attached client has
  typed since the last submit, and not deleted as much again; `send` and `paste` then refuse with `draft_present` unless
  `--force`. `type` with `person` counts as such typing, for a client that has a person's keys and isn't attached.
- A daemon that wasn't there can't know. `draft` is then `null`, and both refuse with `draft_unknown` until somebody has pressed
  Enter or Ctrl-C there: a prompt that is added to a line nobody remembers is sent together with it.
- A program that doesn't read its input holds up nobody. Input for it waits in the keeper, up to 16 MiB; `send`, `paste`,
  `type` and `keys` that don't fit are refused with `input_full` before any of it is typed. The last 64 KiB are for keys, so
  that a paste that was taken can still be submitted. An attached person's input waits for room instead, on its own
  connection. The keeper says how much the program has taken (`HOLDS` and `TAKEN` in `wire.rs`), and the daemon never
  sends it more than it has room for, so it always reads on to the next signal or resize.
- A keeper from before that says nothing, and stops reading at 4 MiB. The daemon keeps up to 16 MiB more for it, in whole
  frames, and signals the program itself, after checking that it is still that keeper's child. A resize gets
  there when the program reads. What such a keeper hasn't taken is lost if the daemon ends.

## What a daemon leaves to the next one

The ring brings the screen back, but not what the daemon knew from having been there. Two things of that matter, and it keeps them
in the session's directory (`kept.rs`), each written in one step and readable for its owner only:

- `draft`: whether a person has something half-written, as `1` or `0` and never what. It is written when that changes, which is at
  the first key of a message and at its Enter, and not for the keys between (a change costs about 0.6 ms, a key 0.06 ms as before).
  `1` is there before the program gets the key, and `0` only after it has the Enter, so a daemon that dies in between leaves no
  wrong `0`.
- `helpers`: the pids of the baseline above. Without them all children are taken for helpers, and `helpers_known` in the status is
  `false`: one of them may be a command that the turn had begun, so whoever would end the session because nothing runs should ask.

A missing file says "unknown" and not "no". So does one that an older daemon had under its hands without knowing of it. That is
noticed by the socket: a daemon that keeps these notes the time of its socket in `daemon.keeps` and leaves the socket where it is
when it stops; an older one makes another, or takes its own away. Whoever asks an older daemon before it stops can tell the next one
with `recall` (`draft`, and `helpers`: those that are there are helpers). It counts only while nothing better is known.

What is lost with a daemon: `quiet_ms` starts anew, so do the revisions and `used`, and calls in flight. `list`, `get`, `read`,
`wait` and `events` are asked again by the client, and whoever is attached joins the next one, with what they type meanwhile.

`daemon.stop` with `when_quiet` loses none of the rest. It refuses with `busy` while a person has typed in the last three seconds or a
call is under way that does something, such as `send` between its text and its Enter. Otherwise it begins nothing any more (a call
gets `stopping`, and the client asks the next daemon), hangs up on whoever is attached, reads what they had typed until then, waits
for the keepers to have it, and ends. `stops_when_quiet` in `daemon.info` says that it can; an older one stops at once. A program that
has the daemon in it holds it back with `halfway::begin` while it does something of its own.

A daemon that takes a call and answers nobody can be ended by a program that has asked it (`client::Client::info`, then `Silent::end`). It
is ended through the connection on which it was asked: the kernel says which process is at its other end, and that this is still there.
`daemon.lock` has no number in it, and nobody is ended for one in a file: numbers are given out again. Who holds the lock without a socket
that can be asked is left alone, and `client::has_holder` says that there is one.

## API

One unix socket in the runtime directory (0700 directory, 0600 socket). The daemon checks the peer's uid on every
connection. Requests and responses are one JSON object per line; `attach` upgrades the connection to length-prefixed binary
frames for terminal bytes (`wire.rs` has the kinds), and `events` turns it into a stream of JSON lines.

`session.run` carries the caller's working directory and environment: the keeper is forked by a daemon that may
have been started hours ago from somewhere else. Without them the program gets the daemon's own environment and starts in the
user's home, which is what a caller on another machine wants: its own folders and variables mean nothing there.

The environment can have tokens in it, so it goes to the keeper through a pipe and to no file (the keeper remembers one of
them, see above). The session's record
(`sessions/ID/spec`, mode 0600) keeps two variables, `HOME` and `CLAUDE_CONFIG_DIR`: a caller that looks for what an agent
wrote about itself needs the folder, also when the agent is gone. The arguments are in the record, as everybody can see them
in `ps`, but for as many of the last ones as `unkept` of `session.run` says: the program gets those, and no record, `list` or
`get` has them, so whoever starts a session with a person's words says how many arguments these are. Records from before this had everything; a daemon that finds one writes it anew. What programs print is another
matter: see the ring's file above.

Methods: `session.run`, `list`, `get`, `read`, `paste`, `send`, `keys`, `signal`, `resize`, `wait`, `kill`,
`remove`, `label`, `colors`, `wheel`, `click`, `events`, `attach`. The CLI is a thin client of the same socket; there is no second
way in.

`wheel` and `click` are for a client without a mouse, such as a phone, and say in `as` how the program got it. `click` presses the
first button on a cell and lets it go, as `mouse`, in the way the program asked for. If it didn't ask for the mouse, nothing is
written and `as` is null; likewise for a cell that is not there or that the program's way can't say, as a press on another cell
would be another decision. Whoever sends one has to know that the screen is still the one that was pressed: the daemon doesn't.

`attach` answers with a snapshot — the escape sequences that paint the current screen and modes — and then streams from
the ring position it corresponds to. If it comes with a size, the session is resized before the picture is made.
Attaching costs the size of the screen, not of the history. The links of a program (OSC 8) are in it, with at most a
megabyte of targets for each screen, the newest first: a program can put 2 KB on every cell. A client that falls so far
behind that the ring has moved past it gets a new snapshot instead of a gap. The client drops the questions a program
asks its terminal, because the daemon has answered them already; a second answer would arrive as typed text. When the
daemon dies the client attaches again through the next one.

Ctrl-C from a client with more than 64 KiB still to come, or in the middle of a long snapshot, skips the rest: over a line with 50 ms there and back, two megabytes of a flood
took half a second to pass before one saw that it had stopped. A snapshot of the screen alone goes at once, and one with
the lines above it (`history`, below) when nothing was typed for half a second. Without `history` a client can't tell a
snapshot from more output, and nothing is skipped.

A client that keeps a terminal of its own, such as an app, passes `history`, a number of lines. Each snapshot then has up to
that many lines from above the screen, and a `PICTURE` frame before it says the size it was made at and its length: it may
take several frames, one `REPAINT` and then `OUTPUT`. The client builds a new terminal of that size out of sight and puts it
in the place of the old one, so nothing is seen half painted and no line is in the scrollback twice. Without `history`
nothing changes, and a daemon that doesn't know it sends no `PICTURE`. The daemon keeps 10,000 lines.

A session has one size, that of its window. A client that attaches with `guest`, such as a phone, borrows it: the program draws
for the guest's columns, and every client with `history` gets a `SIZE` frame, which says whose size it is, and a new picture.
The daemon returns the size, and not the guest, because a guest can be carried away, crash or lose its network: three seconds
after its connection has closed, or at once when somebody types in a window or goes to the session there (`HERE`). What a window
says by itself, such as its focus, its pointer or its own new size, takes nothing back; the new size is kept for the return. The
size to return to is in a file, so a daemon that is killed meanwhile has the next one return it. `daemon.info` has `guests` if a
daemon can do this. An older one would leave the session narrow, so ask before attaching.

The client that gave the session its new size gets no picture, but a `RESIZED` frame, between the last byte that went into a
terminal of the old size and the first that went into one of the new. A client that has given its own terminal that size
already, so that a person sees it at once, may have read output for the old size in it meanwhile, which goes to other places
there. It knows by this frame, and asks for a picture (`REPAINT`) if so. A program that redraws only what it changes would leave
the rests of that on screen until the next change of size. The answer to `attach` has `says_sizes` if the daemon does
this. With an older one, such a client asks for a picture after each size that it gives.

A size stays for 150 ms at least, and one that comes earlier waits, the last of several. A guest can come and somebody use the
window right after, and a program that is busy looks at its size only then: it finds the one it had, draws nothing anew, and what the
terminal cut off for the guest stays away. One that is busy for longer than that writes nothing meanwhile, so if nothing was
written since the size was lent, the terminal is put back as it was before. On the alternate screen what comes in the first 50 ms
doesn't count, as it can be the rest of what the program was writing: it goes into both. A client that attaches with a size gets its first picture when it has it.

What is left above the screen, measured on a Mac with 200 columns, asking for 10,000 lines (release build of rustc):

| The program wrote | Picture | First frame after | Lines | Lines after `kill -9` of the daemon |
|---|---|---|---|---|
| 60,000 short lines, 0.7 MB | 0.12 MB | 1 ms | 10,048 | 10,048 |
| 3,000 lines of 180 columns, 0.5 MB | 0.54 MB | 1 ms | 3,000 | 3,000 |
| 60,000 lines of 180 columns, 11 MB | 1.84 MB | 2 ms | 10,048 | 9,800 |
| 60,000 lines with 20 colours in each, 28 MB | 5.06 MB | 12 ms | 10,048 | 5,000 |

The last column depends on when the last checkpoint was made, which is every megabyte of output, half a ring. The daemon goes
back over at least half a megabyte.

The ring has 2 MiB. It had 8, with a checkpoint every 2 MB, always the newest used. Stopped at 12 places in 3 to 7 MB of output,
on a terminal of 200 columns that had 10,000 lines above the screen, this many were left (least, mean):

| | 8 MiB | 2 MiB |
|---|---|---|
| a build's log | 5,581, 9,322 | 10,000, 10,000 |
| lines of 180 columns | 3,442, 7,692 | 5,315, 7,499 |
| 20 colours in each line | 1,616, 3,868 | 2,495, 3,480 |
| an agent's interface with 949 lines above | 414, 681 | 414, 681 |

Pictures over 192 KiB came back only if they were in the last stretch, with either size. What is worse with the smaller one: a
program that writes more than 1 to 2 MB while no daemon runs, where it was 6 to 8, has a screen marked as partial until it
paints again.

A daemon that runs can be slower than a program that writes without pause: built with Rattle, on a busy Mac. So before it
draws, and while somebody else has the screen, it copies what is ahead out of the ring, up to 16 MiB, which it gives back as
soon as it has caught up (`behind.rs`). Outrun, of 24 times each, on a machine with other builds on it:

| written at once | 8 MiB | 2 MiB without that | 2 MiB with it |
|---|---|---|---|
| 47 MB of pictures | 9 | 24 | 7 |
| 10 MB with 20 colours in each line | 0 | 12 | 0 |
| 10 MB of a build's log, 5 MB of colours, a picture of 4 MB | 0 | 0 | 0 |

Those numbers are from before the keeper slowed such a program down. A Mac's terminal holds one kilobyte, and the keeper slept
until the next one was there. That limited a program to 100 to 150 MB/s, by chance about what the daemon can draw: of eight times
200 MB of coloured text in blocks of 64 KiB, two were outrun. Now the keeper reads on without sleeping while the daemon keeps up,
which makes large plain output about twice as fast, and is slower on purpose while it doesn't. Of eight times, none was outrun.

The daemon that was outrun all the same goes on from the middle of the
ring, not from its oldest byte, which would be gone before it could be read.

## Layout

```
crates/tarae-ring     the shared ring: mapping, positions, wake-ups. The only crate with real unsafe.
crates/tarae-vt       bytes in → screen, modes, status, replies, snapshot. No I/O.
crates/tarae          the binary: keeper (`tarae __keeper`), daemon, CLI
crates/tarae-bench    measurement tools (never published)
```

OS specifics (pty, process tree, peer credentials, shared memory) live in one `sys` module per crate that needs
them. The one for Windows stands beside the one for Unix, with the same functions. Only the keeper's loop is written twice,
since Windows can't wait for a pipe, a process and a socket in one call: `keeper_windows.rs` has a thread for each.

## Another machine

```
 client ── hosts/NAME/daemon.sock ── tarae link ══ COMMAND's stdin and stdout ══ tarae bridge ── daemon.sock ── daemon
                                                   (ssh, or anything else)
```

`tarae link NAME -- COMMAND…` listens on a unix socket in the home, and COMMAND starts `tarae bridge` on the other machine. Each
connection to that socket becomes one to the daemon there, byte for byte, so every client works unchanged, `attach` and
`events` included. tarae opens no port and sees no key or password: who gets in is COMMAND's business. The whole command is
in no file and no message.

**Why not `ssh -L`**, which forwards a unix socket too: the ssh server that comes with Windows refuses that. It also
doesn't say whether the other side has a tarae, and which, and a line that hangs looks like one that is quiet.

**The greeting.** A login shell may print something first, so the near side looks for `TARAE-BRIDGE 1 VERSION\n` in the first
64 KiB, and only then sends. The number is that of the protocol. A `\r\n` at its end means that a terminal is in between, which would
damage what follows, and it says so.

**Frames** follow, both ways: kind (1 byte), connection (4), length (4), little-endian, then that many bytes, at most 16 KiB.

| Kind | |
|---|---|
| 1 `OPEN` | a new connection; only the near side opens them, and never uses a number twice |
| 2 `DATA` | bytes of it |
| 3 `ROOM` | so many bytes more may be sent on this connection |
| 4 `END` | nothing more comes this way; the other way goes on |
| 5 `CLOSE` | nothing more comes this way, and nothing is taken any more |
| 6 `GOT` | so many bytes have come off the line |
| 7 `PING`, 8 `PONG` | is somebody there |

A kind that isn't known is skipped, for later versions. Anything else against the rules, such as more bytes than there was room
for, ends the line. Neither side trusts the other's lengths.

**Two windows.** Each connection may have 256 KiB on the way that its receiver hasn't taken, so one that nobody reads stops only
itself, and memory is bounded. The line as a whole has a window too, as what has left can't be overtaken:
a key would wait behind all of a flood that lies in the buffers of `ssh` and of the network. 256 KiB are the most, which is 5 MB/s at
50 ms, but on a line of 5 Mbit/s they would be 400 ms of waiting. A guess about a line may be wrong, though, and costs what it
carries. So it is 256 KiB unless somebody types beside a flood: the far side heard something on one connection within 5 seconds, and
another has much to send. The first key after a pause still waits for what has left. Then the sender looks at how long the quickest piece of a round trip
takes to be told as arrived (`flow.rs`), and lets more be on its way while that is about as short as with half the window, and less when
it is 1 to 1.5 ms longer: then it lay in front of something. Every 2.5 seconds, and when the window has become much smaller, it is
halved for two round trips to see what is usual. It isn't compared with the quickest ever, as TCP Vegas does: a line whose times vary by
a few ms, or one that has become longer, was taken for a full one, and carried as little as a tenth. The receiver says `GOT` for the
first data at once and then for every 4 KiB. One from before says it for every 64 KiB. That is too seldom to learn from, so 256 KiB may
always be on their way to it, as before.

Frames up to 1 KiB have 64 KiB of their own and take turns with the big ones. Of those with much to send, the one that heard something
last has three turns of four: that is the session in which a person types.

**`END` and `CLOSE`** differ because macOS (27.3) now and then doesn't wake the reader at the other end of a unix socket
after `shutdown(SHUT_WR)`. If that were how a client's end is passed on, the daemon would now and then keep one that is
gone. So a client that has closed is told apart from one that has only said its last, and its connection there is
closed, which always wakes.

**A line that is gone** often says nothing. The near side asks every 2 seconds, and after 6 without an answer it ends COMMAND with all
it started, closes every connection at once, and begins again after 1, 2, 4, 8, then 15 seconds. Meanwhile whoever connects is
closed at once and not kept waiting. After the machine has slept, or when a line comes on its stdin with `--while-stdin`, it asks at once
and doesn't wait for the next try. The far side ends when its stdin does, or after 30 seconds in which it heard nothing.

**`hosts/NAME/state`** is one line of JSON, replaced as a whole: `state`, `why`, `version` (of the tarae there), `since` (seconds
since 1970) and `pid`. `refused` is what trying again won't mend, such as no tarae there or a key that isn't accepted; it is
tried again after 5 minutes or when asked. The rest are `connecting`, `up` and `down`.

`--while-stdin` ends the link when its stdin does, so that an app that crashes leaves none behind. There is one link for a
NAME, held by a lock. NAME is a directory, so it may only have letters, digits, `.`, `-` and `_`, and begins with neither `.` nor `-`.

A daemon that `ssh` started has the environment of that login, often with a short `PATH`, and so have the programs it starts.

Threads and blocking reads carry it, not `poll`, because Windows can't wait for a pipe and a socket in one call.

## Windows

Rattle compiles it, with the feature `windows` of tarae and tarae-ring (see [rattle.md](rattle.md)). Tried on Windows 11 only.

- **Clients** connect to a unix socket, as elsewhere. Windows has them since version 1803, and asks for write access to
  the socket's file. A named pipe would have needed another client in every program that talks to tarae. The home and each
  directory in it are open to this user and the system only, whatever the directory above says; one that belongs to somebody
  else is refused. Besides, the daemon and the keeper ask who is at the other end: the same user, and trusted at least as much
  as they are. So a usual program can't have a daemon that runs as administrator start something for it. The other way round
  works.
- **The home** is `%USERPROFILE%\.tarae`, unless `TARAE_HOME` says otherwise.
- **The ring** is memory without a name. Names differ from one login session to the next, and any process may try one. The file
  `memory` in the session's directory says which process has the memory and as which handle, and the daemon takes a handle
  of its own from that process, if it is the one that started at that time. Windows allows that to the same user and to
  administrators. Such memory goes with the last process that has it, so a keeper stays after its program's end until `rm`.
  If it is killed before that, the last screen is lost with it. If there is no memory the ring is a file, as elsewhere.
- **The keeper** has no console, so it outlives the window that it was started from, and it leaves the job object of
  whoever started it, if that lets it. If it doesn't, the keeper ends with that job.
- **Over ssh** a process is in session 0, that of the services, which has no screen, and an administrator has all rights there. A
  daemon like that would shut out the same person's programs at the screen. So a daemon that is started there has a token with
  the rights of a usual program. It stays in session 0: a program that its sessions start works, but its windows aren't
  seen until a daemon is started from the screen. A child of `explorer.exe` would be in session 0 as well, and what it
  starts ends at once, as it may open no desktop there (0xC0000142). The ssh server ends its job with the connection, and the daemon
  has left that. With a daemon started at the screen nothing changes.
- **What a session started** is in a job object, not found by a walk along the parents: Windows keeps the number of a parent
  that is gone, and gives the number to another process. The walk only says what is running now. The job isn't ended with
  the session, so an editor that was opened from a shell stays, as on a desktop.
- **Signals** don't exist. INT and QUIT are Ctrl-C and Ctrl-Break, typed. HUP and TERM close the console, of which each
  program in it hears; Windows ends those that don't go. KILL ends the whole job. Others are refused. The exit is `signal`
  if the program's code says that the console ended it, else `code`.
- **The lock** of the daemon is `LockFileEx`, which Windows gives back when the process ends, however it does.
- **A program's arguments** are one text on Windows. It is quoted for Microsoft's C library, and for `cmd.exe` if the program
  is a `.cmd` or `.bat`, as those of npm are. A name is looked for in `PATH` with `.com`, `.exe`, `.bat` and `.cmd`, and not in
  the current directory.
- `conhost` stands between the program and the ring. It reads input at once, so nobody hears that a program doesn't read.
  Its escape sequences aren't the program's own, but OSC 7501 and bracketed paste get through. `cmd.exe` doesn't
  accept pastes, so it needs `send --raw`.
- `bridge` has run there, started by the ssh server that comes with Windows. `link` has only been type-checked.

## Not in the first build

Agent conversation resume across a reboot (the ring keeps the last screen; restarting the
agent's own conversation is the agent's protocol). Panes and layouts, ever.

## Rules

- No network code (the command given to `link` may well use a network), no telemetry, nothing fetched at run time.
- Fixtures are synthetic: no capture of a real agent session is committed.
- Every claim of speed or reliability in the README is a row in `bench/results/` that can be re-run.
