# Baseline, 2026-12-21, Apple M4 Pro

The first measurement of the tools tarae will be compared with, taken before tarae has any runtime code.
`baseline.md` is the report, `baseline.json` the same numbers for machines.

## How it was produced

From the repository root, three invocations. The first measured everything; the second repeated three
scenarios after the harness learned to record more about them (terminal size and start-up queries in spawn,
process counts in turn-done, a retried attach in survive); the third repeated one pair after a wording change
in how its failures are counted. `baseline.json` lists the same three under `meta.command`.

```sh
cargo build --release -p tarae-bench
cp target/release/bench target/release/probe target/release/fake-model <scratch>/bin/
TMPDIR=<scratch>/tmp <scratch>/bin/bench --runtime all --scenario all \
    --out bench/results/2026-12-21-m4pro --work <scratch>/w --keep-logs
TMPDIR=<scratch>/tmp <scratch>/bin/bench --runtime all --scenario spawn,turn-done,survive \
    --out bench/results/2026-12-21-m4pro --work <scratch>/w --keep-logs --merge
TMPDIR=<scratch>/tmp <scratch>/bin/bench --runtime hc --scenario turn-done \
    --out bench/results/2026-12-21-m4pro --work <scratch>/w --merge
```

The build and the copy were repeated before the second and third invocation, because the harness had changed.

So send, paste-no-submit, premature-send, read, throughput and memory are from the first invocation and spawn,
turn-done and survive from the later ones. The run began late on 2026-12-21 and ended after midnight, which is
why the folder and the date inside the report differ by a day.

`--runtime all` is hc, tmux, zellij, zellij+client, shpool, abduco, dtach. `--iterations` was not given, so each
scenario used its own default: 20 for spawn, send, paste-no-submit, premature-send and read; 5 turns for turn-done
(each wait that never returns costs its 10 s limit); 3 for throughput, memory and survive.

`<scratch>` is a short folder outside the repository. It holds every socket, each agent's state and the probe
logs, and it has to be short because unix socket names stop at about a hundred bytes on macOS. The probe logs
are the raw evidence behind the report; they are not kept in the repository. `TMPDIR` pointed into the same
folder for the run, so the tools' own temporary files stayed there too.

The binaries were copied out of `target/release` before each invocation so that a rebuild during the hour the
first one takes could not change the tool mid-measurement.

## What is under test

- The agent is the installed `tongs` TUI, version 0.1.7 for every number in the files (the installed binary
  changed from 0.1.6 to 0.1.7 shortly before the first invocation; only the harness's own shake-out runs, which
  are not recorded here, saw 0.1.6), talking to `fake-model` (tongs' scripted OpenAI-compatible server) on
  loopback. `fake-model text` answers each turn with `ok N`; `fake-model work:500` makes each turn run
  `sleep 0.5` through the agent's shell tool and then answer `done N`.
- Every program a runtime starts is wrapped in `probe`, which gives it a terminal of its own and logs every chunk
  in either direction with a wall-clock stamp. All timings that involve the agent are read from those logs.
- Each adapter shells out to the tool's CLI, as a calling program would. Starting that CLI is part of every
  number.

## Re-running one part

```sh
target/release/bench --runtime tmux --scenario read \
    --out bench/results/2026-12-21-m4pro --work <scratch> --merge
```

`--merge` keeps what the files already say about the runtime and scenario pairs not measured this time, and
appends the command line to `meta.command`.

## What the numbers are not

- `throughput` is bounded by the probe itself (the `(no runtime)` row): it reads its terminal about a kilobyte
  at a time and writes a log line per chunk. The rows say how much a runtime adds to that floor, not how fast
  the runtime could go.
- "Ready for paste" at about 1.07 s under shpool, abduco and dtach is the agent waiting one second for an answer
  to the terminal queries it sends at start, which those tools never give. It is not time the tool spent.
- abduco's spawn carries one `sh` exec the others do not: abduco joins its working directory and the session
  name into the socket path, so it has to run from its own folder and a shell sets the program's directory.
- zellij+client is not something a calling program gets from zellij's CLI: the harness keeps a client attached
  on a terminal of its own. It is there to separate "zellij cannot" from "zellij cannot while nobody is attached".
- The owner's own hc core was running on the machine throughout and was not touched; it and everything else on
  the machine are background load the run did not control.
- `memory`'s per-session column is the average from 0 to 30 sessions, which folds in one-off costs (hc starts
  one holder process with the first session). From the p50 values, the marginal cost from 10 to 30 sessions is
  about 90 KB a session for hc, 9 KB for tmux, 17 MB for zellij, 1.2 to 1.4 MB for shpool, abduco and dtach.
- `throughput` does not separate the runtimes: every row is within about 30% of the floor.
- One machine, and one recorded sample set per cell. No sample inside an invocation was dropped. Two things were
  repeated and are said here: spawn, turn-done and survive were measured again by the later invocations and
  those replace the first invocation's cells; and in survive the harness tries up to four times to get its own
  client attached before it kills it (shpool turns a client away while the creating client is still leaving).

## Checked by hand, once each

Not part of the files' numbers; done to explain them.

- zellij, session with no client: of three `action write-chars` calls in a row, a `write 13` and a
  `dump-screen`, all of which exited 0, only the first `write-chars` reached the program; no dump file was
  written and `list-clients` was empty. That is the shape behind every failed cell in the `zellij` row: the first
  action on a fresh detached session lands, later ones do nothing and say nothing.
- tmux, prompt sent before the agent is up: the bytes were first echoed back by the terminal itself (it was
  still in line mode), then appeared in the agent's composer once it started, unsubmitted. No turn ran until a
  second Enter was sent three seconds later; that one started a turn. So "arrived, no turn" in premature-send
  means, in the one case looked at, "sitting in the input box with its Enter eaten".

## Edited after the run

Three strings in `baseline.md` and `baseline.json` were changed by hand, none of them a measurement: the
doubled word in the shpool version, and the names the harness gave its own hc core and tmux socket in the
"isolation" lines (replaced by a description). The source was changed to match.
