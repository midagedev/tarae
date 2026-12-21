# tarae-bench baseline

- command: bench --runtime tarae,hc,tmux --scenario spawn,send,paste-no-submit,premature-send,read,turn-done --out <out> --work <scratch>
- date: 2026-12-22
- machine: Apple M4 Pro, 14 cores, macOS 27.2.1
- tools: hc 0.1.17; tmux 3.6a; zellij 0.43.1; shpool 0.11.8; abduco-0.6 © 2013-2016 Marc André Tanner; dtach - version 0.9, compiled on May  9 2016 at 01:34:34.; agent: tongs 0.1.7 (a531e7b3e aarch64-apple-darwin)

How to read the numbers. Cells are `min / p50 / p95 / max` over the samples of one run, in the unit the column names; a single value is a single sample; `yes n/m` counts samples. p95 is nearest rank, so with fewer than 20 samples it is the maximum. Every number that starts at "invoking the tool" includes starting that tool's CLI process, because a calling program pays for it. Durations inside the harness use a monotonic clock; anything that involves the agent's side is the difference of two wall-clock stamps on this one machine, one taken by the harness just before it forks the CLI and one taken by the probe that sits between the runtime and the agent. Scenarios ran one after another, never in parallel, each on a freshly set-up runtime. spawn, send, paste-no-submit, turn-done and read do one unrecorded warm-up first; premature-send, throughput, memory and survive do not. No sample was dropped: failures are counted in the cell and listed under the table.

## Adapters

**tarae**

- calls: spawn = `tarae run --cwd DIR -- ARGV`; paste = `tarae paste S TEXT`; submit = `tarae keys S enter`; send = `tarae send S TEXT`; read = `tarae read S` (`--history 200000` for history); wait = `tarae wait S`; send+wait = `tarae send --wait S TEXT`; a line to a program without bracketed paste = `tarae send --raw S TEXT`
- isolation: own home: TARAE_HOME under <work>/tr, so its own daemon, socket and session records. Rings are POSIX shared memory named after a hash of that home
- processes counted as the runtime: the daemon pid from `tarae daemon info`, and for every session `tarae ls` lists, the parent of its program (the keeper)

**hc**

- calls: spawn = `hc run --bg --no-parent`; send = `hc send T TEXT`; submit = `hc keys T enter`; read = `hc read T` (`--lines 200000` for history); wait = `hc wait T`; send+wait = `hc send --wait`
- isolation: own core: HC_SESSION and HC_SOCKET of its own under <work>/hc, XDG_STATE_HOME and XDG_CONFIG_HOME under <work>/hc (empty config, so defaults). Not isolated: on macOS the core is started through a launchd job and leaves a /tmp/hc-launchd-* folder outside the work folder
- processes counted as the runtime: the core pid and every holder pid that `hc server status --json` reports for our isolated core

**tmux**

- calls: send = `send-keys -l -- TEXT ; send-keys Enter` in one invocation (the usual script idiom); paste = `load-buffer - ; paste-buffer -p -d` (bracketed when the program asked); submit = `send-keys Enter`; read = `capture-pane -p` (`-S -` for history)
- isolation: own server on a socket under <work>/tmux (`-S`) with `-f <work>/tmux/tmux.conf` (history-limit 200000, exit-empty off); the owner's default socket and ~/.tmux.conf are never opened
- processes counted as the runtime: the one process whose command starts with `tmux`, names our socket and has ppid 1 (the server)


## spawn

From invoking the tool's spawn command to: its CLI returning; the probe starting the agent; the agent's first output byte; the agent enabling bracketed paste (`ESC[?2004h`, ready for a prompt).

| runtime | CLI returns (ms) | program started (ms) | first output byte (ms) | ready for paste (2004h) (ms) | agent drew at full width |
|---|---|---|---|---|---|
| tarae | 6.60 / 8.70 / 11.1 / 17.6 | 8.63 / 10.9 / 14.3 / 20.3 | 66.3 / 72.8 / 80.2 / 83.9 | 66.5 / 72.9 / 80.4 / 84.0 | yes 20/20 |
| hc | 17.8 / 23.1 / 29.8 / 33.9 | 15.3 / 25.9 / 31.7 / 36.9 | 84.5 / 114 / 126 / 127 | 84.7 / 115 / 126 / 128 | yes 20/20 |
| tmux | 6.42 / 8.75 / 9.76 / 10.7 | 8.74 / 11.9 / 13.1 / 15.6 | 62.6 / 74.1 / 79.2 / 79.3 | 62.8 / 74.3 / 79.3 / 79.4 | yes 20/20 |

## send

Agent idle and ready. A 3-line prompt (line 2 starts with `/` and ends in two spaces) through the tool's own send, then through paste followed by submit. Stamps are of bytes arriving at the agent's terminal.

| runtime | send: first byte in (ms) | send: submitting \r in (ms) | send: CLI returns (ms) | send: paste end to \r (ms) | send: text intact, one turn | paste+submit: \r in (ms) | paste+submit: CLIs return (ms) | paste+submit: text intact, one turn |
|---|---|---|---|---|---|---|---|---|
| tarae | 2.93 / 11.9 / 15.2 / 18.5 | 15.8 / 29.4 / 34.6 / 37.1 | 24.9 / 39.1 / 44.6 / 47.7 | 12.9 / 16.9 / 18.7 / 22.5 | yes 20/20 | 17.6 / 36.5 / 40.6 / 43.6 | 17.9 / 37.0 / 41.3 / 44.2 | yes 20/20 |
| hc | 15.5 / 21.7 / 598 / 602 | 217 / 225 / 799 / 805 | 219 / 227 / 803 / 808 | 201 / 202 / 204 / 207 | yes 20/20 | unsupported | unsupported | unsupported |
| tmux | 3.52 / 16.8 / 24.0 / 27.2 | 3.52 / 16.8 / 24.0 / 27.2 | 3.76 / 18.1 / 25.4 / 28.2 | unsupported | yes 20/20 | 22.2 / 29.5 / 37.8 / 43.3 | 22.9 / 30.1 / 37.7 / 43.9 | yes 20/20 |

- hc, unsupported (paste+submit: \r in; paste+submit: CLIs return; paste+submit: text intact, one turn): `hc send` always presses Enter after the paste, and `hc keys` takes key names, not text
- tmux, unsupported (send: paste end to \r): the send was not a bracketed paste, so there is no paste end to measure from

## paste-no-submit

Paste two lines without submitting; within 1 s no submitting `\r` may arrive and no turn may start, and the text must be readable on the screen.

| runtime | first byte in (ms) | CLI returns (ms) | not submitted within 1s | text on screen |
|---|---|---|---|---|
| tarae | 3.83 / 12.0 / 15.8 / 18.0 | 19.4 / 28.2 / 34.3 / 36.9 | yes 20/20 | yes 20/20 |
| hc | unsupported | unsupported | unsupported | unsupported |
| tmux | 5.87 / 19.4 / 22.4 / 22.8 | 6.24 / 20.2 / 23.9 / 27.4 | yes 20/20 | yes 20/20 |

- hc, unsupported (first byte in; CLI returns; not submitted within 1s; text on screen): `hc send` always presses Enter after the paste, and `hc keys` takes key names, not text

## premature-send

Spawn and send at once, as a naive caller does. `slow` variants start the agent behind `sleep 1`. A turn counts as run when the scripted model's answer is drawn.

| runtime | turn ran (count) | arrived, no turn (count) | lost (count) | CLI refused (count) | typed before 2004h (count) | send CLI returns (ms) | prompt arrives, relative to 2004h (ms) | slow: turn ran (count) | slow: arrived, no turn (count) | slow: lost (count) | slow: CLI refused (count) | slow: typed before 2004h (count) | slow: send CLI returns (ms) | slow: prompt arrives, relative to 2004h (ms) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| tarae | 20 | 0 | 0 | 0 | 0 | 80.4 / 95.1 / 101 / 103 | 0.96 / 1.08 / 1.21 / 1.21 | 20 | 0 | 0 | 0 | 0 | 1107 / 1151 / 1174 / 1181 | 0.94 / 1.45 / 1.63 / 1.67 |
| hc | 20 | 0 | 0 | 0 | 0 | 1102 / 1154 / 1159 / 1160 | 824 / 857 / 867 / 868 | 0 | 20 | 0 | 0 | 20 | 992 / 999 / 1003 / 1003 | -349 / -335 / -309 / -303 |
| tmux | 0 | 20 | 0 | 0 | 20 | 4.19 / 5.75 / 6.76 / 7.07 | -68.7 / -62.8 / -57.5 / -55.9 | 0 | 20 | 0 | 0 | 20 | 4.21 / 5.76 / 6.14 / 12.2 | -1129 / -1117 / -1093 / -1088 |

## turn-done

Each turn runs `sleep 0.5` in the agent's shell tool. Ground truth for the end of the turn is the stamp of the output chunk with the model's `done N`. Values are how long after that the tool's wait returned (negative: before). The `helper child` variant gives the agent a permanent `sleep` child; the descendant counts are what a "has child processes, so it is busy" rule would go by.

| runtime | agent's descendants mid-turn (count) | agent's descendants when idle (count) | wait on an idle agent returns (ms) | wait returns after turn end (ms) | send+wait returns after turn end (ms) | helper child: agent's descendants mid-turn (count) | helper child: agent's descendants when idle (count) | helper child: wait on an idle agent returns (ms) | helper child: wait returns after turn end (ms) | helper child: send+wait returns after turn end (ms) |
|---|---|---|---|---|---|---|---|---|---|---|
| tarae | 1 | 0 | 9.49 | 1604 / 1605 / 1623 / 1623 | 1602 / 1626 / 1635 / 1635 | 2 | 1 | 10.2 | 1592 / 1611 / 1622 / 1622 | 1600 / 1612 / 1620 / 1620 |
| hc | 1 | 0 | all 1 failed | all 5 failed | all 5 failed | 2 | 1 | all 1 failed | all 5 failed | all 5 failed |
| tmux | 1 | 0 | unsupported | unsupported | unsupported | 2 | 1 | unsupported | unsupported | unsupported |

- hc, wait on an idle agent returns: 1x did not return within 3s although the agent was idle: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t1","turn":0}
- hc, wait returns after turn end: 5x did not return within 10 s although the turn had ended
- hc, send+wait returns after turn end: 5x did not return within 10 s although the turn had ended
- hc, helper child: wait on an idle agent returns: 1x did not return within 3s although the agent was idle: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t2","turn":0}
- hc, helper child: wait returns after turn end: 5x did not return within 10 s although the turn had ended
- hc, helper child: send+wait returns after turn end: 5x did not return within 10 s although the turn had ended
- tmux, unsupported (wait on an idle agent returns; wait returns after turn end; helper child: wait on an idle agent returns; helper child: wait returns after turn end): tmux has no notion of a program being idle; `wait-for` is a named channel the program itself must signal, and monitor-silence is a status-line alert, not something a CLI call can wait on
- tmux, unsupported (send+wait returns after turn end; helper child: send+wait returns after turn end): no single call that sends and waits

## read

Time to read the screen, and the screen with history, of a shell that printed 100,000 numbered lines; and the screen of the agent.

| runtime | 100k-line shell: screen (ms) | 100k-line shell: with history (ms) | history lines returned (lines) | agent: screen (ms) |
|---|---|---|---|---|
| tarae | 2.11 / 2.84 / 7.31 / 10.1 | 8.09 / 8.61 / 8.72 / 8.72 | 10039 | 1.95 / 2.71 / 6.86 / 10.2 |
| hc | 6.26 / 9.49 / 14.9 / 22.7 | 6.01 / 7.07 / 8.37 / 8.80 | 2658 | 4.04 / 5.10 / 11.7 / 16.7 |
| tmux | 3.18 / 4.21 / 6.62 / 13.1 | 20.4 / 22.1 / 25.3 / 27.6 | 100000 | 3.00 / 4.16 / 8.76 / 13.6 |

## Findings

Every behaviour the run observed, with the line it was read from.

- **tarae / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 120x40; 1 size events; full width: true
- **tarae / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered \x1b[?0u\x1b[?62;22c; 2004h came under 0.9 s after the query
- **hc / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 200x120; 1 size events; full width: true
- **hc / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered \x1b[?0u\x1b[?62;22c; 2004h came under 0.9 s after the query
- **tmux / spawn**: terminal size the agent was given (cols x rows), 20x
  - evidence: first size 120x40; 1 size events; full width: true
- **tmux / spawn**: terminal queries at agent start, 20x
  - evidence: agent wrote \x1b[?u\x1b[c; before 2004h the runtime answered \x1b[?1;2;4c; 2004h came under 0.9 s after the query
- **tarae / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: \x1b[200~alpha N\x0d/beta line  \x0dgamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **tarae / send**: paste then submit of the same prompt arrived like this 20x
  - evidence: \x1b[200~alpha N\x0d/beta line  \x0dgamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **hc / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: \x1b[200~alpha N\x0a/beta line  \x0agamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **tmux / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: alpha N\x0a/beta line  \x0agamma\x0d | bracketed=false intact=true turns started=1
- **tmux / send**: paste then submit of the same prompt arrived like this 20x
  - evidence: \x1b[200~alpha N\x0d/beta line  \x0dgamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **tarae / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: \x1b[200~pns N one\x0dsecond line\x1b[201~
- **tmux / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: \x1b[200~pns N one\x0dsecond line\x1b[201~
- **hc / premature-send**: slow: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?0u\x1b[?62;22c
- **tmux / premature-send**: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?1;2;4c
- **tmux / premature-send**: slow: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?1;2;4c
- **tarae / turn-done**: wait on an agent that has not been given anything said
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":993,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2}
- **tarae / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **tarae / turn-done**: wait after a send returned, saying
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":608,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2143}
- **tarae / turn-done**: send+wait returned, saying
  - evidence: {"echoed":true,"evidence":"output","paste_ms":13.5575,"pasted":true,"ready_ms":1,"submit_ms":9.148416,"submitted":"observed","total_ms":24.312625}
{"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":629,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2184}
- **tarae / turn-done**: helper child: wait on an agent that has not been given anything said
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":996,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2}
- **tarae / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.8980"]; idle: ["sleep 100000.8980"]
- **tarae / turn-done**: helper child: wait after a send returned, saying
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":615,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2157}
- **tarae / turn-done**: helper child: send+wait returned, saying
  - evidence: {"echoed":true,"evidence":"output","paste_ms":14.387958,"pasted":true,"ready_ms":2,"submit_ms":12.43375,"submitted":"observed","total_ms":29.670665999999997}
{"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"quiet_ms":613,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2181}
- **hc / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **hc / turn-done**: wait after a send never returned
  - evidence: turn ended 1055 ms after the send; the wait was still pending 10 s later and said: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t1","turn":0}
- **hc / turn-done**: send+wait never returned
  - evidence: turn ended 800 ms after the call was made; it was still pending 10 s later and said: {"started":null,"status":null,"turn":0,"wait":{"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t1","turn":0}}
- **hc / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.8980"]; idle: ["sleep 100000.8980"]
- **hc / turn-done**: helper child: wait after a send never returned
  - evidence: turn ended 1046 ms after the send; the wait was still pending 10 s later and said: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t2","turn":0}
- **hc / turn-done**: helper child: send+wait never returned
  - evidence: turn ended 830 ms after the call was made; it was still pending 10 s later and said: {"started":null,"status":null,"turn":0,"wait":{"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t2","turn":0}}
- **tmux / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **tmux / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.8980"]; idle: ["sleep 100000.8980"]
- **tarae / read**: screen read of the 100k-line shell returned
  - evidence: 39 lines, 235 bytes, last number shown: 100000
- **tarae / read**: history read of the 100k-line shell returned
  - evidence: 10039 lines (10039 of the 100000 numbered ones), 60235 bytes, first number: 89962
- **tarae / read**: screen read of the agent returned
  - evidence: 40 lines, 928 bytes
- **hc / read**: screen read of the 100k-line shell returned
  - evidence: 120 lines, 721 bytes, last number shown: 100000
- **hc / read**: history read of the 100k-line shell returned
  - evidence: 2659 lines (2658 of the 100000 numbered ones), 15994 bytes, first number: 97343
- **hc / read**: screen read of the agent returned
  - evidence: 120 lines, 1328 bytes
- **tmux / read**: screen read of the 100k-line shell returned
  - evidence: 40 lines, 236 bytes, last number shown: 100000
- **tmux / read**: history read of the 100k-line shell returned
  - evidence: 100001 lines (100000 of the 100000 numbered ones), 588896 bytes, first number: 1
- **tmux / read**: screen read of the agent returned
  - evidence: 40 lines, 924 bytes
