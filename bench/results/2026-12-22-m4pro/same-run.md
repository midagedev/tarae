# tarae-bench baseline

- command: bench --runtime tarae,hc,tmux --scenario spawn,send,paste-no-submit,premature-send,read,turn-done --out <out> --work <scratch> ;; bench --runtime tarae --scenario spawn,send,paste-no-submit,premature-send,read,turn-done --out <out> --work <scratch> ;; bench --runtime tarae --scenario send,memory,survive --out <out> --work <scratch> ;; bench --runtime tarae --scenario send,paste-no-submit,premature-send --out <out> --work <scratch>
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

**tarae**

- calls: spawn = `tarae run --cwd DIR -- ARGV`; paste = `tarae paste S TEXT`; submit = `tarae keys S enter`; send = `tarae send S TEXT`; read = `tarae read S` (`--history 200000` for history); wait = `tarae wait S`; send+wait = `tarae send --wait S TEXT`; a line to a program without bracketed paste = `tarae send --raw S TEXT`
- isolation: own home: TARAE_HOME under <work>/tr, so its own daemon, socket and session records. Rings are POSIX shared memory named after a hash of that home
- processes counted as the runtime: the daemon pid from `tarae daemon info`, and for every session `tarae ls` lists, the parent of its program (the keeper)


## spawn

From invoking the tool's spawn command to: its CLI returning; the probe starting the agent; the agent's first output byte; the agent enabling bracketed paste (`ESC[?2004h`, ready for a prompt).

| runtime | CLI returns (ms) | program started (ms) | first output byte (ms) | ready for paste (2004h) (ms) | agent drew at full width |
|---|---|---|---|---|---|
| hc | 16.4 / 18.0 / 21.1 / 21.5 | 17.6 / 19.5 / 21.8 / 36.3 | 83.9 / 91.5 / 95.0 / 119 | 84.1 / 91.7 / 95.2 / 119 | yes 20/20 |
| tmux | 5.71 / 6.34 / 7.10 / 10.1 | 7.90 / 8.61 / 9.71 / 12.4 | 61.7 / 65.9 / 71.3 / 85.6 | 61.9 / 66.1 / 71.4 / 85.7 | yes 20/20 |
| tarae | 6.17 / 7.36 / 7.94 / 8.01 | 8.08 / 9.26 / 10.2 / 11.2 | 63.2 / 67.6 / 72.8 / 91.3 | 63.4 / 67.8 / 73.0 / 91.5 | yes 20/20 |

## send

Agent idle and ready. A 3-line prompt (line 2 starts with `/` and ends in two spaces) through the tool's own send, then through paste followed by submit. Stamps are of bytes arriving at the agent's terminal.

| runtime | send: first byte in (ms) | send: submitting \r in (ms) | send: CLI returns (ms) | send: paste end to \r (ms) | send: text intact, one turn | paste+submit: \r in (ms) | paste+submit: CLIs return (ms) | paste+submit: text intact, one turn |
|---|---|---|---|---|---|---|---|---|
| hc | 5.06 / 5.90 / 632 / 634 | 206 / 208 / 834 / 836 | 207 / 208 / 834 / 837 | 201 / 202 / 203 / 212 | yes 20/20 | unsupported | unsupported | unsupported |
| tmux | 4.19 / 4.38 / 5.15 / 5.36 | 4.19 / 4.38 / 5.15 / 5.36 | 4.50 / 4.69 / 5.50 / 5.72 | unsupported | yes 20/20 | 7.94 / 9.43 / 12.1 / 12.4 | 8.21 / 9.73 / 11.4 / 12.7 | yes 20/20 |
| tarae | 2.92 / 3.52 / 12.9 / 13.4 | 16.2 / 18.3 / 31.0 / 31.7 | 47.2 / 55.7 / 68.0 / 91.4 | 13.2 / 14.9 / 18.2 / 18.4 | yes 20/20 | 28.2 / 34.2 / 40.6 / 41.9 | 28.9 / 35.2 / 41.4 / 42.5 | yes 20/20 |

- hc, unsupported (paste+submit: \r in; paste+submit: CLIs return; paste+submit: text intact, one turn): `hc send` always presses Enter after the paste, and `hc keys` takes key names, not text
- tmux, unsupported (send: paste end to \r): the send was not a bracketed paste, so there is no paste end to measure from

## paste-no-submit

Paste two lines without submitting; within 1 s no submitting `\r` may arrive and no turn may start, and the text must be readable on the screen.

| runtime | first byte in (ms) | CLI returns (ms) | not submitted within 1s | text on screen |
|---|---|---|---|---|
| hc | unsupported | unsupported | unsupported | unsupported |
| tmux | 4.33 / 4.89 / 5.34 / 5.37 | 4.59 / 5.20 / 5.70 / 5.73 | yes 20/20 | yes 20/20 |
| tarae | 7.22 / 12.8 / 16.0 / 16.0 | 22.9 / 27.1 / 33.4 / 34.4 | yes 20/20 | yes 20/20 |

- hc, unsupported (first byte in; CLI returns; not submitted within 1s; text on screen): `hc send` always presses Enter after the paste, and `hc keys` takes key names, not text

## premature-send

Spawn and send at once, as a naive caller does. `slow` variants start the agent behind `sleep 1`. A turn counts as run when the scripted model's answer is drawn.

| runtime | turn ran (count) | arrived, no turn (count) | lost (count) | CLI refused (count) | typed before 2004h (count) | send CLI returns (ms) | prompt arrives, relative to 2004h (ms) | slow: turn ran (count) | slow: arrived, no turn (count) | slow: lost (count) | slow: CLI refused (count) | slow: typed before 2004h (count) | slow: send CLI returns (ms) | slow: prompt arrives, relative to 2004h (ms) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| hc | 20 | 0 | 0 | 0 | 0 | 1094 / 1102 / 1149 / 1151 | 820 / 823 / 869 / 872 | 0 | 20 | 0 | 0 | 20 | 992 / 995 / 1044 / 1044 | -316 / -308 / -257 / -255 |
| tmux | 0 | 20 | 0 | 0 | 20 | 3.91 / 4.47 / 5.08 / 6.52 | -65.8 / -61.0 / -56.0 / -55.8 | 0 | 20 | 0 | 0 | 20 | 4.04 / 4.40 / 4.95 / 5.08 | -1192 / -1072 / -1066 / -1063 |
| tarae | 20 | 0 | 0 | 0 | 0 | 90.8 / 102 / 261 / 408 | 1.22 / 1.41 / 2.07 / 2.31 | 20 | 0 | 0 | 0 | 0 | 1130 / 1144 / 1213 / 1215 | 1.32 / 1.85 / 2.56 / 2.64 |

## turn-done

Each turn runs `sleep 0.5` in the agent's shell tool. Ground truth for the end of the turn is the stamp of the output chunk with the model's `done N`. Values are how long after that the tool's wait returned (negative: before). The `helper child` variant gives the agent a permanent `sleep` child; the descendant counts are what a "has child processes, so it is busy" rule would go by.

| runtime | agent's descendants mid-turn (count) | agent's descendants when idle (count) | wait on an idle agent returns (ms) | wait returns after turn end (ms) | send+wait returns after turn end (ms) | helper child: agent's descendants mid-turn (count) | helper child: agent's descendants when idle (count) | helper child: wait on an idle agent returns (ms) | helper child: wait returns after turn end (ms) | helper child: send+wait returns after turn end (ms) |
|---|---|---|---|---|---|---|---|---|---|---|
| hc | 1 | 0 | all 1 failed | all 5 failed | all 5 failed | 2 | 1 | all 1 failed | all 5 failed | all 5 failed |
| tmux | 1 | 0 | unsupported | unsupported | unsupported | 2 | 1 | unsupported | unsupported | unsupported |
| tarae | 1 | 0 | 3.66 | 1587 / 1598 / 1610 / 1610 | 1592 / 1602 / 1614 / 1614 | 2 | 1 | 3.51 | 1588 / 1603 / 1612 / 1612 | 1603 / 1606 / 1624 / 1624 |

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
| hc | 6.06 / 7.05 / 8.16 / 9.86 | 6.37 / 6.96 / 7.51 / 8.07 | 2658 | 5.08 / 5.32 / 5.80 / 5.83 |
| tmux | 3.07 / 3.59 / 3.98 / 4.07 | 21.3 / 22.0 / 24.4 / 24.6 | 100000 | 3.49 / 3.86 / 4.11 / 4.32 |
| tarae | 1.92 / 2.15 / 2.41 / 2.53 | 9.32 / 9.58 / 9.79 / 9.97 | 10039 | 1.88 / 2.22 / 2.53 / 2.63 |

## memory

Resident size (`ps -o rss`) of the runtime's own processes with 0, 10 and 30 idle `sleep 3600` sessions; a fresh runtime for each repetition.

| runtime | 0 sessions (MB) | 10 sessions (MB) | 30 sessions (MB) | per session (0 to 30) (KB) |
|---|---|---|---|---|
| tarae | 2.22 / 2.22 / 2.22 / 2.22 | 23.8 / 23.8 / 23.8 / 23.8 | 64.3 / 64.7 / 64.7 / 64.7 | 2119 / 2133 / 2133 / 2133 |

## survive

(a) kill -9 an attached client; (b) restart the server the tool's own way; (c) kill -9 the server and start it again. After each: is the program still running, and does input still reach it.

| runtime | client kill -9: program alive | client kill -9: input arrives | server restart: program alive | server restart: input arrives | server kill -9 + start: program alive | server kill -9 + start: input arrives |
|---|---|---|---|---|---|---|
| tarae | unsupported | unsupported | yes 3/3 | yes 3/3 | yes 3/3 | yes 3/3 |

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
- **tarae / send**: native send of `alpha N\n/beta line  \ngamma` arrived like this 20x
  - evidence: \x1b[200~alpha N\x0d/beta line  \x0dgamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **tarae / send**: paste then submit of the same prompt arrived like this 20x
  - evidence: \x1b[200~alpha N\x0d/beta line  \x0dgamma\x1b[201~\x0d | bracketed=true intact=true turns started=1
- **tmux / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: \x1b[200~pns N one\x0dsecond line\x1b[201~
- **tarae / paste-no-submit**: paste of `pns N one\nsecond line` arrived like this 20x
  - evidence: \x1b[200~pns N one\x0dsecond line\x1b[201~
- **hc / premature-send**: slow: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?0u\x1b[?62;22c
- **tmux / premature-send**: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?1;2;4c
- **tmux / premature-send**: slow: send right after spawn, 20x of 20
  - evidence: arrived, no turn; typed before 2004h; prompt is on the screen; all input: premature N hello\x0d\x1b[?1;2;4c
- **hc / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **hc / turn-done**: wait after a send never returned
  - evidence: turn ended 1034 ms after the send; the wait was still pending 10 s later and said: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t1","turn":0}
- **hc / turn-done**: send+wait never returned
  - evidence: turn ended 779 ms after the call was made; it was still pending 10 s later and said: {"started":null,"status":null,"turn":0,"wait":{"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t1","turn":0}}
- **hc / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.14690"]; idle: ["sleep 100000.14690"]
- **hc / turn-done**: helper child: wait after a send never returned
  - evidence: turn ended 997 ms after the send; the wait was still pending 10 s later and said: {"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t2","turn":0}
- **hc / turn-done**: helper child: send+wait never returned
  - evidence: turn ended 786 ms after the call was made; it was still pending 10 s later and said: {"started":null,"status":null,"turn":0,"wait":{"children":[],"ended":false,"exit_code":null,"reason":"timeout","signal":null,"status":null,"terminal":"t2","turn":0}}
- **tmux / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **tmux / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.14690"]; idle: ["sleep 100000.14690"]
- **tarae / turn-done**: wait on an agent that has not been given anything said
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"draft":false,"quiet_ms":989,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":0}
- **tarae / turn-done**: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500"]; idle: []
- **tarae / turn-done**: wait after a send returned, saying
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"draft":false,"quiet_ms":602,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2127}
- **tarae / turn-done**: send+wait returned, saying
  - evidence: {"echoed":true,"evidence":"children","paste_ms":14.413208,"pasted":true,"ready_ms":0,"submit_ms":20.072458,"submitted":"observed","total_ms":35.88925}
{"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"draft":false,"quiet_ms":612,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2133}
- **tarae / turn-done**: helper child: wait on an agent that has not been given anything said
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"draft":false,"quiet_ms":991,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":0}
- **tarae / turn-done**: helper child: processes below the agent, 250 ms into a turn and 1.5 s after it ended
  - evidence: mid-turn: ["sleep 0.500", "sleep 100000.91145"]; idle: ["sleep 100000.91145"]
- **tarae / turn-done**: helper child: wait after a send returned, saying
  - evidence: {"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"draft":false,"quiet_ms":612,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2129}
- **tarae / turn-done**: helper child: send+wait returned, saying
  - evidence: {"echoed":true,"evidence":"children","paste_ms":12.296667,"pasted":true,"ready_ms":0,"submit_ms":8.120041,"submitted":"observed","total_ms":21.86625}
{"blocked_kind":null,"bracketed_paste":true,"busy_children":0,"draft":false,"quiet_ms":620,"reached":true,"ready":true,"source":"output","state":"quiet","waited_ms":2152}
- **hc / read**: screen read of the 100k-line shell returned
  - evidence: 120 lines, 721 bytes, last number shown: 100000
- **hc / read**: history read of the 100k-line shell returned
  - evidence: 2659 lines (2658 of the 100000 numbered ones), 15994 bytes, first number: 97343
- **hc / read**: screen read of the agent returned
  - evidence: 120 lines, 1329 bytes
- **tmux / read**: screen read of the 100k-line shell returned
  - evidence: 40 lines, 236 bytes, last number shown: 100000
- **tmux / read**: history read of the 100k-line shell returned
  - evidence: 100001 lines (100000 of the 100000 numbered ones), 588896 bytes, first number: 1
- **tmux / read**: screen read of the agent returned
  - evidence: 40 lines, 925 bytes
- **tarae / read**: screen read of the 100k-line shell returned
  - evidence: 39 lines, 235 bytes, last number shown: 100000
- **tarae / read**: history read of the 100k-line shell returned
  - evidence: 10039 lines (10039 of the 100000 numbered ones), 60235 bytes, first number: 89962
- **tarae / read**: screen read of the agent returned
  - evidence: 40 lines, 930 bytes
- **tarae / memory**: processes counted as the runtime
  - evidence: 1 at 0 sessions, 11 at 10, 31 at 30; the daemon pid from `tarae daemon info`, and for every session `tarae ls` lists, the parent of its program (the keeper)
- **tarae / survive**: after server restart
  - evidence: exit 0: {"stopping":true}; next call started a daemon; daemon before Some(81559), after None; program pid 81564 is running and the probe logged no exit; send of "poke-b0" reached the program
- **tarae / survive**: after server kill -9 + start
  - evidence: SIGKILL to daemon 81790; next call started a daemon; daemon before Some(81790), after None; program pid 81795 is running and the probe logged no exit; send of "poke-b0" reached the program
