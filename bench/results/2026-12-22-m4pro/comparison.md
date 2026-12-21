# tarae-bench baseline

- command: bench --runtime all --scenario all --out <out> --work <scratch> ;; bench --runtime all --scenario spawn,turn-done,survive --out <out> --work <scratch> ;; bench --runtime hc --scenario turn-done --out <out> --work <scratch> ;; bench --runtime tarae --scenario all --out <out> --work <scratch> ;; bench --runtime tarae --scenario survive --out <out> --work <scratch>
- date: 2026-12-22
- machine: Apple M4 Pro, 14 cores, macOS 27.2.1
- tools: hc 0.1.17; tmux 3.6a; zellij 0.43.1; shpool 0.11.8; abduco-0.6 © 2013-2016 Marc André Tanner; dtach - version 0.9, compiled on May  9 2016 at 01:34:34.; agent: tongs 0.1.7 (a531e7b3e aarch64-apple-darwin)

How to read the numbers. Cells are `min / p50 / p95 / max` over the samples of one run, in the unit the column names; a single value is a single sample; `yes n/m` counts samples. p95 is nearest rank, so with fewer than 20 samples it is the maximum. Every number that starts at "invoking the tool" includes starting that tool's CLI process, because a calling program pays for it. Durations inside the harness use a monotonic clock; anything that involves the agent's side is the difference of two wall-clock stamps on this one machine, one taken by the harness just before it forks the CLI and one taken by the probe that sits between the runtime and the agent. Scenarios ran one after another, never in parallel, each on a freshly set-up runtime. spawn, send, paste-no-submit, turn-done and read do one unrecorded warm-up first; premature-send, throughput, memory and survive do not. No sample was dropped: failures are counted in the cell and listed under the table.

## Adapters

**hc**

- calls: spawn = `hc run --bg --no-parent`; send = `hc send T TEXT`; submit = `hc keys T enter`; read = `hc read T` (`--lines 200000` for history); wait = `hc wait T`; send+wait = `hc send --wait`
- isolation: own core: HC_SESSION and HC_SOCKET of its own under <work>/hc, XDG_STATE_HOME and XDG_CONFIG_HOME under <work>/hc (empty config, so defaults). Not isolated: on macOS the core is started through a launchd job and leaves a /tmp/hc-launchd-* folder outside the work folder
- processes counted as the runtime: the core pid and every holder pid that `hc server status --json` reports for our isolated core

**tmux**

- calls: send = `send-keys -l -- TEXT ; send-keys Enter` in one invocation (the usual script idiom); paste = `load-buffer - ; paste-buffer -p -d` (bracketed when the program asked); submit = `send-keys Enter`; read = `capture-pane -p` (`-S -` for history)
- isolation: own server on a socket under <work>/tmux (`-S`) with `-f <work>/tmux/tmux.conf` (history-limit 200000, exit-empty off); the owner's default socket and ~/.tmux.conf are never opened
- processes counted as the runtime: the one process whose command starts with `tmux`, names our socket and has ppid 1 (the server)

**zellij**

- calls: spawn = `zellij attach -b NAME options --default-layout FILE`; paste = `action write-chars TEXT` (zellij's CLI has no bracketed paste); submit = `action write 13`; send = those two calls; read = `action dump-screen FILE` (`--full` for history)
- isolation: ZELLIJ_SOCKET_DIR and ZELLIJ_CONFIG_DIR under <work>/zj (session_serialization off), session names carry the run token, and only `kill-session`/`delete-session` by name are used, never the -all- commands. Not isolated: zellij's cache folder under ~/Library/Caches is shared with the owner's zellij, and `zellij ls` lists the owner's resurrectable sessions next to ours
- processes counted as the runtime: every `zellij --server <our socket dir>/...` process (zellij runs one server per session), plus the held client in the +client row

**zellij+client**

- calls: spawn = `zellij attach -b NAME options --default-layout FILE`; paste = `action write-chars TEXT` (zellij's CLI has no bracketed paste); submit = `action write 13`; send = those two calls; read = `action dump-screen FILE` (`--full` for history); plus a `zellij attach NAME` client held by the harness on its own pty, started in spawn
- isolation: ZELLIJ_SOCKET_DIR and ZELLIJ_CONFIG_DIR under <work>/zj (session_serialization off), session names carry the run token, and only `kill-session`/`delete-session` by name are used, never the -all- commands. Not isolated: zellij's cache folder under ~/Library/Caches is shared with the owner's zellij, and `zellij ls` lists the owner's resurrectable sessions next to ours
- processes counted as the runtime: every `zellij --server <our socket dir>/...` process (zellij runs one server per session), plus the held client in the +client row

**shpool**

- calls: spawn = `shpool attach -b -c CMD NAME`; no input, read or wait from the CLI
- isolation: own daemon started by the harness on `-s <work>/sp/s.sock -c <work>/sp/config.toml`; clients run with -D so none can start another daemon
- processes counted as the runtime: the daemon process the harness started (sessions are threads inside it)

**abduco**

- calls: spawn = `abduco -n ./NAME sh -c 'cd DIR && exec CMD...'` (the shell is the harness's, to set the directory: one more exec than the other rows); no input, read or wait from the CLI; kill = SIGTERM to the holder (abduco has no kill command)
- isolation: sessions are sockets under <work>/ab, named `./NAME` from that folder so abduco never looks in ~/.abduco; holders are found in the process list by the run token in the name
- processes counted as the runtime: every `abduco -n <path with our run token>` process: one holder per session, no server

**dtach**

- calls: spawn = `dtach -n SOCK CMD...`; paste = TEXT on stdin of `dtach -p SOCK` (verbatim, no bracketing); submit = `\r` the same way; send = TEXT then `\r` in one push; kill = SIGTERM to the holder
- isolation: sessions are sockets under <work>/dt given by absolute path; dtach has no shared state, and holders are found in the process list by that path
- processes counted as the runtime: every `dtach -n <socket under our folder>` process: one holder per session, no server

**tarae**

- calls: spawn = `tarae run --cwd DIR -- ARGV`; paste = `tarae paste S TEXT`; submit = `tarae keys S enter`; send = `tarae send S TEXT`; read = `tarae read S` (`--history 200000` for history); wait = `tarae wait S`; send+wait = `tarae send --wait S TEXT`; a line to a program without bracketed paste = `tarae send --raw S TEXT`
- isolation: own home: TARAE_HOME under <work>/tr, so its own daemon, socket and session records. Rings are POSIX shared memory named after a hash of that home
- processes counted as the runtime: the daemon pid from `tarae daemon info`, and for every session `tarae ls` lists, the parent of its program (the keeper)


## spawn

From invoking the tool's spawn command to: its CLI returning; the probe starting the agent; the agent's first output byte; the agent enabling bracketed paste (`ESC[?2004h`, ready for a prompt).

| runtime | CLI returns (ms) | program started (ms) | first output byte (ms) | ready for paste (2004h) (ms) | agent drew at full width |
|---|---|---|---|---|---|
| hc | 16.4 / 23.4 / 28.3 / 32.5 | 17.3 / 24.7 / 31.1 / 34.5 | 87.6 / 115 / 122 / 125 | 87.8 / 115 / 123 / 126 | yes 20/20 |
| tmux | 6.34 / 8.73 / 10.5 / 10.8 | 8.72 / 11.8 / 13.8 / 13.8 | 65.1 / 75.3 / 79.3 / 87.0 | 65.2 / 75.7 / 79.5 / 87.3 | yes 20/20 |
| zellij | 48.7 / 50.2 / 53.7 / 58.1 | 52.5 / 54.2 / 58.1 / 62.3 | 102 / 106 / 113 / 119 | 102 / 106 / 114 / 120 | yes 20/20 |
| zellij+client | 89.1 / 91.1 / 99.3 / 107 | 53.0 / 54.9 / 58.9 / 69.4 | 109 / 111 / 120 / 161 | 109 / 111 / 121 / 162 | yes 20/20 |
| shpool | 61.4 / 65.9 / 75.3 / 76.1 | 11.3 / 16.9 / 18.4 / 19.1 | 65.5 / 81.6 / 87.6 / 90.7 | 1068 / 1082 / 1090 / 1092 | yes 20/20 |
| abduco | 5.37 / 5.66 / 7.83 / 41.6 | 11.0 / 11.7 / 13.3 / 78.6 | 65.3 / 68.9 / 77.3 / 227 | 1066 / 1071 / 1079 / 1229 | yes 20/20 |
| dtach | 4.23 / 4.79 / 5.46 / 5.73 | 6.78 / 7.27 / 8.01 / 8.14 | 62.0 / 64.5 / 74.6 / 75.3 | 1063 / 1067 / 1077 / 1077 | no 0/20 |
| tarae | 6.08 / 9.62 / 11.1 / 21.3 | 7.74 / 11.9 / 14.3 / 23.8 | 64.1 / 74.4 / 82.5 / 88.5 | 64.2 / 74.5 / 83.2 / 88.7 | yes 20/20 |

- dtach, agent drew at full width: 19x drew one character per line; sizes the program was given: 0x0 at +0 ms
- dtach, agent drew at full width: 1x drew one character per line; sizes the program was given: 0x0 at +1 ms

## send

Agent idle and ready. A 3-line prompt (line 2 starts with `/` and ends in two spaces) through the tool's own send, then through paste followed by submit. Stamps are of bytes arriving at the agent's terminal.

| runtime | send: first byte in (ms) | send: submitting \r in (ms) | send: CLI returns (ms) | send: paste end to \r (ms) | send: text intact, one turn | paste+submit: \r in (ms) | paste+submit: CLIs return (ms) | paste+submit: text intact, one turn |
|---|---|---|---|---|---|---|---|---|
| hc | 4.97 / 21.6 / 633 / 634 | 208 / 223 / 836 / 837 | 209 / 226 / 837 / 839 | 201 / 202 / 204 / 204 | yes 20/20 | unsupported | unsupported | unsupported |
| tmux | 5.10 / 16.6 / 24.4 / 25.7 | 5.10 / 16.6 / 24.4 / 25.7 | 5.42 / 17.8 / 25.9 / 26.8 | unsupported | yes 20/20 | 16.3 / 27.5 / 33.5 / 35.7 | 16.7 / 28.1 / 34.1 / 36.3 | yes 20/20 |
| zellij | all 20 failed | all 20 failed | 23.0 / 24.5 / 62.0 / 62.5 | unsupported | no 0/20 | all 20 failed | 22.3 / 24.1 / 27.0 / 28.1 | no 0/20 |
| zellij+client | 8.76 / 12.0 / 15.0 / 22.6 | 19.5 / 24.4 / 92.0 / 112 | 20.2 / 25.1 / 101 / 114 | unsupported | yes 20/20 | 21.7 / 25.1 / 32.2 / 34.2 | 22.4 / 25.8 / 33.1 / 34.5 | yes 20/20 |
| shpool | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported |
| abduco | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported |
| dtach | 2.31 / 2.67 / 3.58 / 4.48 | 2.31 / 2.67 / 3.58 / 4.48 | 2.51 / 2.86 / 3.88 / 4.69 | unsupported | yes 20/20 | 4.51 / 5.25 / 6.42 / 6.58 | 4.76 / 5.43 / 6.63 / 6.78 | yes 20/20 |
| tarae | 6.11 / 12.2 / 13.6 / 15.3 | 22.6 / 28.1 / 31.0 / 33.7 | 28.9 / 37.3 / 41.9 / 42.6 | 14.7 / 16.5 / 18.4 / 18.7 | yes 20/20 | 24.4 / 35.1 / 39.8 / 40.2 | 25.0 / 35.9 / 40.5 / 41.0 | yes 20/20 |

- hc, unsupported (paste+submit: \r in; paste+submit: CLIs return; paste+submit: text intact, one turn): `hc send` always presses Enter after the paste, and `hc keys` takes key names, not text
- tmux, unsupported (send: paste end to \r): the send was not a bracketed paste, so there is no paste end to measure from
- zellij, unsupported (send: paste end to \r): the send was not a bracketed paste, so there is no paste end to measure from
- zellij, send: first byte in: 20x no byte reached the agent
- zellij, send: submitting \r in: 20x no \r reached the agent
- zellij, send: text intact, one turn: 20x intact=false turns=0 (no answer within 5s) bytes: 
- zellij, paste+submit: \r in: 20x no \r reached the agent
- zellij, paste+submit: text intact, one turn: 20x intact=false turns=0 (no answer within 5s) bytes: 
- zellij+client, unsupported (send: paste end to \r): the send was not a bracketed paste, so there is no paste end to measure from
- shpool, unsupported (send: first byte in; send: submitting \r in; send: CLI returns; send: paste end to \r; send: text intact, one turn; paste+submit: \r in; paste+submit: CLIs return; paste+submit: text intact, one turn): shpool's CLI cannot type into a session; input exists only through an attached client's terminal
- abduco, unsupported (send: first byte in; send: submitting \r in; send: CLI returns; send: paste end to \r; send: text intact, one turn; paste+submit: \r in; paste+submit: CLIs return; paste+submit: text intact, one turn): abduco has no command that types into a session; input exists only through an attached client's terminal
- dtach, unsupported (send: paste end to \r): the send was not a bracketed paste, so there is no paste end to measure from

## paste-no-submit

Paste two lines without submitting; within 1 s no submitting `\r` may arrive and no turn may start, and the text must be readable on the screen.

| runtime | first byte in (ms) | CLI returns (ms) | not submitted within 1s | text on screen |
|---|---|---|---|---|
| hc | unsupported | unsupported | unsupported | unsupported |
| tmux | 4.77 / 5.41 / 6.26 / 6.27 | 5.06 / 5.78 / 6.64 / 6.67 | yes 20/20 | yes 20/20 |
| zellij | 10.9 / 12.2 / 30.7 / 35.1 | 11.7 / 12.8 / 31.8 / 36.6 | yes 20/20 | all 20 failed |
| zellij+client | 10.6 / 11.4 / 12.7 / 13.6 | 11.2 / 12.5 / 13.4 / 14.4 | yes 20/20 | yes 20/20 |
| shpool | unsupported | unsupported | unsupported | unsupported |
| abduco | unsupported | unsupported | unsupported | unsupported |
| dtach | 2.18 / 2.51 / 3.64 / 3.79 | 2.34 / 2.72 / 3.83 / 4.02 | yes 20/20 | unsupported |
| tarae | 6.70 / 12.5 / 13.9 / 16.2 | 21.1 / 27.9 / 31.0 / 31.4 | yes 20/20 | yes 20/20 |

- hc, unsupported (first byte in; CLI returns; not submitted within 1s; text on screen): `hc send` always presses Enter after the paste, and `hc keys` takes key names, not text
- zellij, text on screen: 20x `zellij action dump-screen` exited 0 and wrote no file
- shpool, unsupported (first byte in; CLI returns; not submitted within 1s; text on screen): shpool's CLI cannot type into a session; input exists only through an attached client's terminal
- abduco, unsupported (first byte in; CLI returns; not submitted within 1s; text on screen): abduco has no command that types into a session; input exists only through an attached client's terminal
- dtach, unsupported (text on screen): dtach keeps no screen; it relays bytes to whoever is attached

## premature-send

Spawn and send at once, as a naive caller does. `slow` variants start the agent behind `sleep 1`. A turn counts as run when the scripted model's answer is drawn.

| runtime | turn ran (count) | arrived, no turn (count) | lost (count) | CLI refused (count) | typed before 2004h (count) | send CLI returns (ms) | prompt arrives, relative to 2004h (ms) | slow: turn ran (count) | slow: arrived, no turn (count) | slow: lost (count) | slow: CLI refused (count) | slow: typed before 2004h (count) | slow: send CLI returns (ms) | slow: prompt arrives, relative to 2004h (ms) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| hc | 20 | 0 | 0 | 0 | 0 | 1090 / 1100 / 1148 / 1154 | 821 / 825 / 870 / 871 | 0 | 20 | 0 | 0 | 20 | 990 / 995 / 1043 / 1043 | -329 / -315 / -260 / -253 |
| tmux | 0 | 20 | 0 | 0 | 20 | 4.14 / 4.53 / 8.48 / 11.4 | -102 / -62.1 / -57.7 / -57.2 | 0 | 20 | 0 | 0 | 20 | 3.77 / 4.54 / 5.25 / 6.12 | -1129 / -1076 / -1067 / -1066 |
| zellij | 0 | 20 | 0 | 0 | 20 | 21.1 / 22.0 / 23.9 / 28.5 | -63.3 / -54.1 / -49.5 / -48.8 | 0 | 20 | 0 | 0 | 20 | 21.1 / 21.6 / 23.1 / 24.7 | -1130 / -1110 / -1085 / -1081 |
| zellij+client | 15 | 5 | 0 | 0 | 20 | 20.6 / 21.6 / 23.4 / 29.8 | -30.6 / -9.87 / -8.93 / -8.89 | 0 | 20 | 0 | 0 | 20 | 19.3 / 21.1 / 23.6 / 26.1 | -1092 / -1068 / -1047 / -1047 |
| shpool | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported |
| abduco | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported |
| dtach | 0 | 20 | 0 | 0 | 20 | 1.89 / 2.13 / 2.51 / 2.55 | -1069 / -1061 / -1054 / -1054 | 0 | 20 | 0 | 0 | 20 | 1.92 / 2.20 / 3.46 / 3.71 | -2136 / -2119 / -2089 / -2083 |
| tarae | 20 | 0 | 0 | 0 | 0 | 91.6 / 94.7 / 97.2 / 98.6 | 0.94 / 1.02 / 1.10 / 1.19 | 20 | 0 | 0 | 0 | 0 | 1127 / 1159 / 1168 / 1176 | 0.96 / 1.27 / 1.56 / 1.66 |

- shpool, unsupported (turn ran; arrived, no turn; lost; CLI refused; typed before 2004h; send CLI returns; prompt arrives, relative to 2004h; slow: turn ran; slow: arrived, no turn; slow: lost; slow: CLI refused; slow: typed before 2004h; slow: send CLI returns; slow: prompt arrives, relative to 2004h): shpool's CLI cannot type into a session; input exists only through an attached client's terminal
- abduco, unsupported (turn ran; arrived, no turn; lost; CLI refused; typed before 2004h; send CLI returns; prompt arrives, relative to 2004h; slow: turn ran; slow: arrived, no turn; slow: lost; slow: CLI refused; slow: typed before 2004h; slow: send CLI returns; slow: prompt arrives, relative to 2004h): abduco has no command that types into a session; input exists only through an attached client's terminal

## turn-done

Each turn runs `sleep 0.5` in the agent's shell tool. Ground truth for the end of the turn is the stamp of the output chunk with the model's `done N`. Values are how long after that the tool's wait returned (negative: before). The `helper child` variant gives the agent a permanent `sleep` child; the descendant counts are what a "has child processes, so it is busy" rule would go by.

| runtime | agent's descendants mid-turn (count) | agent's descendants when idle (count) | wait on an idle agent returns (ms) | wait returns after turn end (ms) | send+wait returns after turn end (ms) | helper child: agent's descendants mid-turn (count) | helper child: agent's descendants when idle (count) | helper child: wait on an idle agent returns (ms) | helper child: wait returns after turn end (ms) | helper child: send+wait returns after turn end (ms) |
|---|---|---|---|---|---|---|---|---|---|---|
| hc | 1 | 0 | all 1 failed | all 5 failed | all 5 failed | 2 | 1 | all 1 failed | all 5 failed | all 5 failed |
| tmux | 1 | 0 | unsupported | unsupported | unsupported | 2 | 1 | unsupported | unsupported | unsupported |
| zellij | all 1 failed | no samples | unsupported | unsupported | unsupported | all 1 failed | no samples | unsupported | unsupported | unsupported |
| zellij+client | 1 | 0 | unsupported | unsupported | unsupported | 2 | 1 | unsupported | unsupported | unsupported |
| shpool | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported |
| abduco | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported | unsupported |
| dtach | 1 | 0 | unsupported | unsupported | unsupported | 2 | 1 | unsupported | unsupported | unsupported |
| tarae | 1 | 0 | 13.6 | 1602 / 1624 / 1624 / 1624 | 1609 / 1615 / 1632 / 1632 | 2 | 1 | 13.9 | 1596 / 1612 / 1627 / 1627 | 1599 / 1612 / 1628 / 1628 |

- hc, wait on an idle agent returns: 1x did not return within 3s although the agent was idle: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t1","turn":0}
- hc, wait returns after turn end: 5x did not return within 10 s although the turn had ended
- hc, send+wait returns after turn end: 5x did not return within 10 s although the turn had ended
- hc, helper child: wait on an idle agent returns: 1x did not return within 3s although the agent was idle: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t2","turn":0}
- hc, helper child: wait returns after turn end: 5x did not return within 10 s although the turn had ended
- hc, helper child: send+wait returns after turn end: 5x did not return within 10 s although the turn had ended
- tmux, unsupported (wait on an idle agent returns; wait returns after turn end; helper child: wait on an idle agent returns; helper child: wait returns after turn end): tmux has no notion of a program being idle; `wait-for` is a named channel the program itself must signal, and monitor-silence is a status-line alert, not something a CLI call can wait on
- tmux, unsupported (send+wait returns after turn end; helper child: send+wait returns after turn end): no single call that sends and waits
- zellij, unsupported (wait on an idle agent returns; wait returns after turn end; helper child: wait on an idle agent returns; helper child: wait returns after turn end): zellij's CLI has nothing that waits for a pane to go quiet or a command to finish
- zellij, unsupported (send+wait returns after turn end; helper child: send+wait returns after turn end): no single call that sends and waits
- zellij, agent's descendants mid-turn: 1x the counting turn did not run
- zellij, helper child: agent's descendants mid-turn: 1x the counting turn did not run
- zellij+client, unsupported (wait on an idle agent returns; wait returns after turn end; helper child: wait on an idle agent returns; helper child: wait returns after turn end): zellij's CLI has nothing that waits for a pane to go quiet or a command to finish
- zellij+client, unsupported (send+wait returns after turn end; helper child: send+wait returns after turn end): no single call that sends and waits
- shpool, unsupported (agent's descendants mid-turn; agent's descendants when idle; wait returns after turn end; helper child: agent's descendants mid-turn; helper child: agent's descendants when idle; helper child: wait returns after turn end): shpool's CLI cannot type into a session; input exists only through an attached client's terminal
- shpool, unsupported (wait on an idle agent returns; helper child: wait on an idle agent returns): shpool knows whether a client is attached, not whether the program is busy
- shpool, unsupported (send+wait returns after turn end; helper child: send+wait returns after turn end): no single call that sends and waits
- abduco, unsupported (agent's descendants mid-turn; agent's descendants when idle; wait returns after turn end; helper child: agent's descendants mid-turn; helper child: agent's descendants when idle; helper child: wait returns after turn end): abduco has no command that types into a session; input exists only through an attached client's terminal
- abduco, unsupported (wait on an idle agent returns; helper child: wait on an idle agent returns): abduco knows only whether the command has exited
- abduco, unsupported (send+wait returns after turn end; helper child: send+wait returns after turn end): no single call that sends and waits
- dtach, unsupported (wait on an idle agent returns; wait returns after turn end; helper child: wait on an idle agent returns; helper child: wait returns after turn end): dtach knows only whether the command has exited
- dtach, unsupported (send+wait returns after turn end; helper child: send+wait returns after turn end): no single call that sends and waits

## read

Time to read the screen, and the screen with history, of a shell that printed 100,000 numbered lines; and the screen of the agent.

| runtime | 100k-line shell: screen (ms) | 100k-line shell: with history (ms) | history lines returned (lines) | agent: screen (ms) |
|---|---|---|---|---|
| hc | 6.68 / 9.77 / 13.6 / 13.9 | 6.99 / 7.61 / 8.89 / 9.13 | 2658 | 3.91 / 5.75 / 7.28 / 10.0 |
| tmux | 3.19 / 4.34 / 9.28 / 14.3 | 20.2 / 21.1 / 23.0 / 27.3 | 100000 | 3.01 / 4.38 / 7.69 / 11.1 |
| zellij | all 20 failed | all 21 failed | no samples | all 20 failed |
| zellij+client | 9.77 / 10.8 / 20.9 / 22.8 | 9.87 / 10.7 / 13.1 / 14.1 | 10037 | 10.3 / 10.9 / 23.4 / 27.4 |
| shpool | unsupported | unsupported | unsupported | unsupported |
| abduco | unsupported | unsupported | unsupported | unsupported |
| dtach | unsupported | unsupported | unsupported | unsupported |
| tarae | 2.04 / 3.09 / 5.22 / 7.06 | 8.21 / 8.49 / 8.74 / 8.83 | 10039 | 2.15 / 2.93 / 7.35 / 8.86 |

- zellij, 100k-line shell: screen: 20x `zellij action dump-screen` exited 0 and wrote no file
- zellij, 100k-line shell: with history: 21x `zellij action dump-screen` exited 0 and wrote no file
- zellij, agent: screen: 20x `zellij action dump-screen` exited 0 and wrote no file
- shpool, unsupported (100k-line shell: screen; 100k-line shell: with history; history lines returned; agent: screen): shpool's CLI cannot print a session's screen; it is only replayed to a client on attach
- abduco, unsupported (100k-line shell: screen; 100k-line shell: with history; history lines returned; agent: screen): abduco keeps no screen; it relays bytes to whoever is attached
- dtach, unsupported (100k-line shell: screen; 100k-line shell: with history; history lines returned; agent: screen): dtach keeps no screen; it relays bytes to whoever is attached

## throughput

A program writes 100 MB to its terminal with nobody attached; wall time from the probe starting it to its exit, and the peak resident size of the runtime's own processes meanwhile.

| runtime | 100 MB written (ms) | rate (MB/s) | peak RSS of runtime (MB) |
|---|---|---|---|
| hc | 4483 / 4607 / 4737 / 4737 | 21.1 / 21.7 / 22.3 / 22.3 | 24.6 / 26.4 / 27.8 / 27.8 |
| tmux | 4347 / 4452 / 4474 / 4474 | 22.4 / 22.5 / 23.0 / 23.0 | 139 / 147 / 147 / 147 |
| zellij | 5173 / 5281 / 5512 / 5512 | 18.1 / 18.9 / 19.3 / 19.3 | 1512 / 1618 / 1619 / 1619 |
| zellij+client | 5215 / 5218 / 5232 / 5232 | 19.1 / 19.2 / 19.2 / 19.2 | 1662 / 1664 / 1666 / 1666 |
| shpool | 4364 / 4416 / 4432 / 4432 | 22.6 / 22.6 / 22.9 / 22.9 | 62.6 / 66.1 / 67.6 / 67.6 |
| abduco | 4485 / 4487 / 4504 / 4504 | 22.2 / 22.3 / 22.3 / 22.3 | 1.19 / 1.20 / 1.20 / 1.20 |
| dtach | 4462 / 4479 / 4542 / 4542 | 22.0 / 22.3 / 22.4 / 22.4 | 1.27 / 1.27 / 1.27 / 1.27 |
| tarae | 4460 / 4485 / 4549 / 4549 | 22.0 / 22.3 / 22.4 / 22.4 | 64.5 / 66.0 / 66.3 / 66.3 |
| (no runtime) | 3948 / 4013 / 4041 / 4041 | 24.7 / 24.9 / 25.3 / 25.3 | unsupported |

- (no runtime), unsupported (peak RSS of runtime): there is no runtime in this row

## memory

Resident size (`ps -o rss`) of the runtime's own processes with 0, 10 and 30 idle `sleep 3600` sessions; a fresh runtime for each repetition.

| runtime | 0 sessions (MB) | 10 sessions (MB) | 30 sessions (MB) | per session (0 to 30) (KB) |
|---|---|---|---|---|
| hc | 7.67 / 7.67 / 7.69 / 7.69 | 18.8 / 18.8 / 19.0 / 19.0 | 20.5 / 20.6 / 20.8 / 20.8 | 438 / 442 / 446 / 446 |
| tmux | 3.20 / 3.25 / 3.25 / 3.25 | 3.95 / 4.16 / 4.16 / 4.16 | 4.16 / 4.33 / 4.38 / 4.38 | 30.9 / 38.4 / 38.4 / 38.4 |
| zellij | 0.00 / 0.00 / 0.00 / 0.00 | 161 / 162 / 162 / 162 | 495 / 496 / 498 / 498 | 16905 / 16939 / 16985 / 16985 |
| zellij+client | 0.00 / 0.00 / 0.00 / 0.00 | 374 / 374 / 376 / 376 | 1133 / 1135 / 1137 / 1137 | 38677 / 38732 / 38797 / 38797 |
| shpool | 8.80 / 8.91 / 8.92 / 8.92 | 23.1 / 23.2 / 23.2 / 23.2 | 49.7 / 49.7 / 49.7 / 49.7 | 1392 / 1392 / 1396 / 1396 |
| abduco | 0.00 / 0.00 / 0.00 / 0.00 | 11.9 / 12.0 / 12.0 / 12.0 | 35.6 / 36.1 / 36.1 / 36.1 | 1216 / 1232 / 1232 / 1232 |
| dtach | 0.00 / 0.00 / 0.00 / 0.00 | 12.7 / 12.7 / 12.7 / 12.7 | 38.0 / 38.0 / 38.0 / 38.0 | 1296 / 1296 / 1296 / 1296 |
| tarae | 2.17 / 2.19 / 2.19 / 2.19 | 23.4 / 23.4 / 23.6 / 23.6 | 64.4 / 64.6 / 64.6 / 64.6 | 2125 / 2130 / 2131 / 2131 |

## survive

(a) kill -9 an attached client; (b) restart the server the tool's own way; (c) kill -9 the server and start it again. After each: is the program still running, and does input still reach it.

| runtime | client kill -9: program alive | client kill -9: input arrives | server restart: program alive | server restart: input arrives | server kill -9 + start: program alive | server kill -9 + start: input arrives |
|---|---|---|---|---|---|---|
| hc | yes 3/3 | yes 3/3 | yes 3/3 | yes 3/3 | yes 3/3 | yes 3/3 |
| tmux | yes 3/3 | yes 3/3 | unsupported | unsupported | no 0/3 | no 0/3 |
| zellij | yes 3/3 | no 0/3 | unsupported | unsupported | no 0/3 | no 0/3 |
| zellij+client | yes 3/3 | yes 3/3 | unsupported | unsupported | no 0/3 | no 0/3 |
| shpool | yes 3/3 | yes 3/3 | unsupported | unsupported | no 0/3 | no 0/3 |
| abduco | yes 3/3 | yes 3/3 | unsupported | unsupported | no 0/3 | no 0/3 |
| dtach | yes 3/3 | yes 3/3 | unsupported | unsupported | no 0/3 | no 0/3 |
| tarae | unsupported | unsupported | yes 3/3 | yes 3/3 | yes 3/3 | yes 3/3 |

- tmux, unsupported (server restart: program alive; server restart: input arrives): tmux cannot restart its server and keep sessions: the server owns the ptys, and kill-server ends every program
- tmux, server kill -9 + start: program alive: 3x program pid ##### is gone (the probe died before it could log an exit)
- tmux, server kill -9 + start: input arrives: 3x not tried: the program is gone
- zellij, unsupported (server restart: program alive; server restart: input arrives): zellij has no server restart; each session is its own server process
- zellij, client kill -9: input arrives: 3x send of "poke-a#" did not reach the program
- zellij, server kill -9 + start: program alive: 3x program pid ##### is gone (the probe died before it could log an exit)
- zellij, server kill -9 + start: input arrives: 3x not tried: the program is gone
- zellij+client, unsupported (server restart: program alive; server restart: input arrives): zellij has no server restart; each session is its own server process
- zellij+client, server kill -9 + start: program alive: 3x program pid ##### is gone (the probe died before it could log an exit)
- zellij+client, server kill -9 + start: input arrives: 3x not tried: the program is gone
- shpool, unsupported (server restart: program alive; server restart: input arrives): shpool has no restart that keeps sessions; the daemon owns the ptys
- shpool, server kill -9 + start: program alive: 3x program pid ##### is gone (the probe died before it could log an exit)
- shpool, server kill -9 + start: input arrives: 3x not tried: the program is gone
- abduco, unsupported (server restart: program alive; server restart: input arrives): abduco has no server; each session is its own holder process
- abduco, server kill -9 + start: program alive: 3x program pid ##### is gone (the probe died before it could log an exit)
- abduco, server kill -9 + start: input arrives: 3x not tried: the program is gone
- dtach, unsupported (server restart: program alive; server restart: input arrives): dtach has no server; each session is its own holder process
- dtach, server kill -9 + start: program alive: 3x program pid ##### is gone (the probe died before it could log an exit)
- dtach, server kill -9 + start: input arrives: 3x not tried: the program is gone
- tarae, unsupported (client kill -9: program alive; client kill -9: input arrives): no attach client yet: a caller holds no connection between calls, so there is no client to lose

## Findings

Every behaviour the run observed, with the line it was read from.

- **hc / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 200x120; 1 size events; full width: true
- **hc / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered \x1b[?0u\x1b[?62;22c; 2004h came under 0.9 s after the query
- **tmux / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 120x40; 1 size events; full width: true
- **tmux / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered \x1b[?1;2;4c; 2004h came under 0.9 s after the query
- **zellij / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 48x48; 1 size events; full width: true
- **zellij / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered \x1b[?0u\x1b[?62;4c; 2004h came under 0.9 s after the query
- **zellij+client / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 48x48; 2 size events; full width: true
- **zellij+client / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered \x1b[?0u\x1b[?62;4c; 2004h came under 0.9 s after the query
- **shpool / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 80x24; 1 size events; full width: true
- **shpool / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered nothing; 2004h came about 1 s (the agent's own timeout) after the query
- **abduco / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 80x25; 1 size events; full width: true
- **abduco / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered nothing; 2004h came about 1 s (the agent's own timeout) after the query
- **dtach / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 0x0; 1 size events; full width: false
- **dtach / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered nothing; 2004h came about 1 s (the agent's own timeout) after the query
- **tarae / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 120x40; 1 size events; full width: true
- **tarae / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered \x1b[?0u\x1b[?62;22c; 2004h came under 0.9 s after the query
- **hc / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: \x1b[200~alpha N\x0a/beta line  \x0agamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **tmux / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: alpha N\x0a/beta line  \x0agamma\x0d | bracketed=false intact=true turns started=1
- **tmux / send**: paste then submit of the same prompt arrived like this 20x
  - evidence: \x1b[200~alpha N\x0d/beta line  \x0dgamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **zellij / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence:  | bracketed=false intact=false turns started=0
- **zellij / send**: paste then submit of the same prompt arrived like this 20x
  - evidence:  | bracketed=false intact=false turns started=0
- **zellij+client / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: alpha N\x0a/beta line  \x0agamma\x0d | bracketed=false intact=true turns started=1
- **zellij+client / send**: paste then submit of the same prompt arrived like this 20x
  - evidence: alpha N\x0a/beta line  \x0agamma\x0d | bracketed=false intact=true turns started=1
- **dtach / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: alpha N\x0a/beta line  \x0agamma\x0d | bracketed=false intact=true turns started=1
- **dtach / send**: paste then submit of the same prompt arrived like this 20x
  - evidence: alpha N\x0a/beta line  \x0agamma\x0d | bracketed=false intact=true turns started=1
- **tarae / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: \x1b[200~alpha N\x0d/beta line  \x0dgamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **tarae / send**: paste then submit of the same prompt arrived like this 20x
  - evidence: \x1b[200~alpha N\x0d/beta line  \x0dgamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **tmux / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: \x1b[200~pns N one\x0dsecond line\x1b[201~
- **zellij / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: pns N one\x0asecond line
- **zellij+client / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: pns N one\x0asecond line
- **dtach / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: pns N one\x0asecond line
- **tarae / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: \x1b[200~pns N one\x0dsecond line\x1b[201~
- **hc / premature-send**: slow: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?0u\x1b[?62;22c
- **tmux / premature-send**: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?1;2;4c
- **tmux / premature-send**: slow: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?1;2;4c
- **zellij / premature-send**: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; screen not readable; all input: premature N hello\x1b[?0u\x1b[?62;4c
- **zellij / premature-send**: slow: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; screen not readable; all input: premature N hello\x1b[?0u\x1b[?62;4c
- **zellij+client / premature-send**: send right after spawn, 14x of 20
  - evidence: turn ran; typed before 2004h; prompt is on the screen; all input: premature N hello\x1b[?0u\x1b[?62;4c\x0d
- **zellij+client / premature-send**: send right after spawn, 5x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?0u\x1b[?62;4c
- **zellij+client / premature-send**: send right after spawn, 1x of 20
  - evidence: turn ran; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?0u\x1b[?62;4c
- **zellij+client / premature-send**: slow: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?0u\x1b[?62;4c
- **dtach / premature-send**: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; screen not readable; all input: premature N hello\x0a
- **dtach / premature-send**: slow: send right after spawn, 17x of 20
  - evidence: arrived, no turn; typed before 2004h; screen not readable; all input: premature N hello\x0a
- **dtach / premature-send**: slow: send right after spawn, 3x of 20
  - evidence: arrived, no turn; typed before 2004h; screen not readable; all input: premature N hello\x0d
- **tmux / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **tmux / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.75034"]; idle: ["sleep 100000.75034"]
- **zellij+client / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **zellij+client / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.75034"]; idle: ["sleep 100000.75034"]
- **dtach / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **dtach / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.75034"]; idle: ["sleep 100000.75034"]
- **hc / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **hc / turn-done**: wait after a send never returned
  - evidence: turn ended 1045 ms after the send; the wait was still pending 10 s later and said: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t1","turn":0}
- **hc / turn-done**: send+wait never returned
  - evidence: turn ended 816 ms after the call was made; it was still pending 10 s later and said: {"started":null,"status":null,"turn":0,"wait":{"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t1","turn":0}}
- **hc / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.93079"]; idle: ["sleep 100000.93079"]
- **hc / turn-done**: helper child: wait after a send never returned
  - evidence: turn ended 1003 ms after the send; the wait was still pending 10 s later and said: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t2","turn":0}
- **hc / turn-done**: helper child: send+wait never returned
  - evidence: turn ended 815 ms after the call was made; it was still pending 10 s later and said: {"started":null,"status":null,"turn":0,"wait":{"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t2","turn":0}}
- **tarae / turn-done**: wait on an agent that has not been given anything said
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":1003,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2}
- **tarae / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **tarae / turn-done**: wait after a send returned, saying
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":626,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2174}
- **tarae / turn-done**: send+wait returned, saying
  - evidence: {"echoed":true,"evidence":"output","paste_ms":13.023458,"pasted":true,"ready_ms":2,"submit_ms":8.968917,"submitted":"observed","total_ms":24.790458}
{"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":612,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2168}
- **tarae / turn-done**: helper child: wait on an agent that has not been given anything said
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":1002,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2}
- **tarae / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.99034"]; idle: ["sleep 100000.99034"]
- **tarae / turn-done**: helper child: wait after a send returned, saying
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":608,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2154}
- **tarae / turn-done**: helper child: send+wait returned, saying
  - evidence: {"echoed":true,"evidence":"output","paste_ms":13.344334,"pasted":true,"ready_ms":1,"submit_ms":10.872125,"submitted":"observed","total_ms":25.863458}
{"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":614,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2179}
- **hc / read**: screen read of the 100k-line shell returned
  - evidence: 120 lines, 721 bytes, last number shown: 100000
- **hc / read**: history read of the 100k-line shell returned
  - evidence: 2659 lines (2658 of the 100000 numbered ones), 15994 bytes, first number: 97343
- **hc / read**: screen read of the agent returned
  - evidence: 120 lines, 1338 bytes
- **tmux / read**: screen read of the 100k-line shell returned
  - evidence: 40 lines, 236 bytes, last number shown: 100000
- **tmux / read**: history read of the 100k-line shell returned
  - evidence: 100001 lines (100000 of the 100000 numbered ones), 588896 bytes, first number: 1
- **tmux / read**: screen read of the agent returned
  - evidence: 40 lines, 842 bytes
- **zellij / read**: screen read of the 100k-line shell returned
  - evidence: 47 lines, 283 bytes, last number shown: 100000
- **zellij / read**: screen read of the agent returned
  - evidence: 48 lines, 558 bytes
- **zellij+client / read**: screen read of the 100k-line shell returned
  - evidence: 37 lines, 223 bytes, last number shown: 100000
- **zellij+client / read**: history read of the 100k-line shell returned
  - evidence: 10037 lines (10037 of the 100000 numbered ones), 60223 bytes, first number: 89964
- **zellij+client / read**: screen read of the agent returned
  - evidence: 38 lines, 251 bytes
- **tarae / read**: screen read of the 100k-line shell returned
  - evidence: 39 lines, 235 bytes, last number shown: 100000
- **tarae / read**: history read of the 100k-line shell returned
  - evidence: 10039 lines (10039 of the 100000 numbered ones), 60235 bytes, first number: 89962
- **tarae / read**: screen read of the agent returned
  - evidence: 40 lines, 929 bytes
- **hc / memory**: processes counted as the runtime
  - evidence: 1 at 0 sessions, 2 at 10, 2 at 30; the core pid and every holder pid that `hc server status --json` reports for our isolated core
- **tmux / memory**: processes counted as the runtime
  - evidence: 1 at 0 sessions, 1 at 10, 1 at 30; the one process whose command starts with `tmux`, names our socket and has ppid 1 (the server)
- **zellij / memory**: processes counted as the runtime
  - evidence: 0 at 0 sessions, 10 at 10, 30 at 30; every `zellij --server <our socket dir>/...` process (zellij runs one server per session), plus the held client in the +client row
- **zellij+client / memory**: processes counted as the runtime
  - evidence: 0 at 0 sessions, 20 at 10, 60 at 30; every `zellij --server <our socket dir>/...` process (zellij runs one server per session), plus the held client in the +client row
- **shpool / memory**: processes counted as the runtime
  - evidence: 1 at 0 sessions, 1 at 10, 1 at 30; the daemon process the harness started (sessions are threads inside it)
- **abduco / memory**: processes counted as the runtime
  - evidence: 0 at 0 sessions, 10 at 10, 30 at 30; every `abduco -n <path with our run token>` process: one holder per session, no server
- **dtach / memory**: processes counted as the runtime
  - evidence: 0 at 0 sessions, 10 at 10, 30 at 30; every `dtach -n <socket under our folder>` process: one holder per session, no server
- **tarae / memory**: processes counted as the runtime
  - evidence: 1 at 0 sessions, 11 at 10, 31 at 30; the daemon pid from `tarae daemon info`, and for every session `tarae ls` lists, the parent of its program (the keeper)
- **hc / survive**: after kill -9 of an attached client
  - evidence: attach client pid 87475 (was attached, drew 325 bytes) killed with SIGKILL; program pid 87474 is running and the probe logged no exit; send of "poke-a0" reached the program
- **hc / survive**: after server restart
  - evidence: `hc server restart` -> exit 0: {"core":{"id":"6d031d219151cc7f32831e0f64fd8d84","name":"<host>"},"finished":0,"holder":{"current":true,"instance":"a92394b93ed2ce429f1ab013f5a493fa","pid":87689,"terminals":1},"holders":[{"; core/holders before Some((87656, [87689])), after Some((87709, [87689])); program pid 87691 is running and the probe logged no exit; send of "poke-b0" reached the program
- **hc / survive**: after server kill -9 + start
  - evidence: SIGKILL to core 88206; `hc server start` -> exit 0: {"core":{"id":"fc24a48cefccfd9a2f2d132b399412c4","name":"<host>"},"finished":0,"holder":{"current":true,"instance":"3fb25f967242be70db1cf316b82ad51f","pid":88239,"terminals":1},"holders":[{"; core/holders before Some((88206, [88239])), after Some((88259, [88239])); program pid 88241 is running and the probe logged no exit; send of "poke-b0" reached the program
- **tmux / survive**: after kill -9 of an attached client
  - evidence: attach client pid 88769 (was attached, drew 991 bytes) killed with SIGKILL; program pid 88768 is running and the probe logged no exit; send of "poke-a0" reached the program
- **tmux / survive**: after server kill -9 + start
  - evidence: SIGKILL to server [89033]; `start-server` -> exit 0: ; `list-sessions` -> exit 0: ; program pid 89046 is gone (the probe died before it could log an exit); not tried: the program is gone
- **zellij / survive**: after kill -9 of an attached client
  - evidence: attach client pid 89458 (was attached, drew 12908 bytes) killed with SIGKILL; program pid 89457 is running and the probe logged no exit; send of "poke-a0" did not reach the program
- **zellij / survive**: after server kill -9 + start
  - evidence: SIGKILL to the session's server [89938]; there is no separate server to start again; our sessions listed afterwards: []; program pid 89940 is gone (the probe died before it could log an exit); not tried: the program is gone
- **zellij+client / survive**: after kill -9 of an attached client
  - evidence: attach client pid 90349 (was attached, drew 13001 bytes) killed with SIGKILL; program pid 90348 is running and the probe logged no exit; send of "poke-a0" reached the program
- **zellij+client / survive**: after server kill -9 + start
  - evidence: SIGKILL to the session's server [90766]; there is no separate server to start again; our sessions listed afterwards: []; program pid 90769 is gone (the probe died before it could log an exit); not tried: the program is gone
- **shpool / survive**: after kill -9 of an attached client
  - evidence: attach client pid 91211 (was attached, drew 30 bytes) killed with SIGKILL; program pid 91193 is running and the probe logged no exit; "poke-a0" typed through a new attached client reached the program
- **shpool / survive**: after server kill -9 + start
  - evidence: SIGKILL to daemon 91398; daemon started again; `shpool list` -> exit 0: NAME	STATUS; program pid 91411 is gone (the probe died before it could log an exit); not tried: the program is gone
- **abduco / survive**: after kill -9 of an attached client
  - evidence: attach client pid 91683 (was attached, drew 11 bytes) killed with SIGKILL; program pid 91682 is running and the probe logged no exit; "poke-a0" typed through a new attached client reached the program
- **abduco / survive**: after server kill -9 + start
  - evidence: SIGKILL to the session's holder [91953]; there is nothing to start again; program pid 91955 is gone (the probe died before it could log an exit); not tried: the program is gone
- **dtach / survive**: after kill -9 of an attached client
  - evidence: attach client pid 92260 (was attached, drew 6 bytes) killed with SIGKILL; program pid 92259 is running and the probe logged no exit; send of "poke-a0" reached the program
- **dtach / survive**: after server kill -9 + start
  - evidence: SIGKILL to the session's holder [92520]; there is nothing to start again; program pid 92522 is gone (the probe died before it could log an exit); not tried: the program is gone
- **tarae / survive**: after server restart
  - evidence: exit 0: {"stopping":true}; next call started a daemon; daemon before Some(5989), after Some(5998); program pid 5994 is running and the probe logged no exit; send of "poke-b0" reached the program
- **tarae / survive**: after server kill -9 + start
  - evidence: SIGKILL to daemon 6139; next call started a daemon; daemon before Some(6139), after Some(6147); program pid 6144 is running and the probe logged no exit; send of "poke-b0" reached the program
