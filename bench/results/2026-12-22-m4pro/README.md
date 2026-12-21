# tarae beside the others, 2026-12-22, Apple M4 Pro

`comparison.md` is yesterday's baseline (`../2026-12-21-m4pro`) with tarae's rows merged in. The other
runtimes' rows are the baseline's own numbers, not re-measured; tarae's were taken a day later on the same
machine, with the same harness plus the two changes listed below.

```sh
cargo build --release -p tarae -p tarae-bench
cp target/release/{bench,probe,fake-model,tarae} <scratch>/bin/
cp bench/results/2026-12-21-m4pro/baseline.* <scratch>/out/
TARAE_BIN=<scratch>/bin/tarae TMPDIR=<scratch>/tmp <scratch>/bin/bench --runtime tarae --scenario all \
    --out <scratch>/out --work <scratch>/w --merge
TARAE_BIN=<scratch>/bin/tarae TMPDIR=<scratch>/tmp <scratch>/bin/bench --runtime tarae --scenario survive \
    --out <scratch>/out --work <scratch>/w --merge
```

Harness changes since the baseline: the tarae adapter exists, and `survive` sends its marker through
`Runtime::send_line`, which is `send` for every runtime except tarae. tarae's `send` refuses a program that
never turned bracketed paste on (`cat`, in that scenario), so its adapter uses `tarae send --raw` there. The
first tarae run predates that change and scored input 0/3 after a daemon restart for that reason alone; the
second invocation above replaced those rows.

## Reading tarae's rows

- **send** returns once the submit was observed. Of its ~37 ms, ~17 ms is the wait for the agent's redraw of
  the paste to go quiet before Enter; hc sleeps a fixed ~202 ms at the same point.
- **premature-send**: the prompt arrived about 1 ms after the agent turned bracketed paste on, in both the
  normal and the slow start, and all 40 turns ran. The slow-start send takes ~1.16 s because it waited for
  the agent.
- **turn-done**: the agent (tongs) reports no status, so `wait` returned on "nothing the turn started is
  running and the screen has been quiet for 600 ms". It came back ~1.6 s after the turn's last line because
  the agent keeps repainting for about a second after it. With a reported status the wait ends on the report.
- **read with history** returned 10,039 of 100,000 lines: the terminal model keeps 10,000 lines of history
  and the output does not say that more existed.
- **memory** is higher than hc's per session: a keeper process (~1.2 MB resident, like dtach's holder) plus
  the daemon's screen and history for it.
- **throughput** does not separate any runtime here; the probe itself tops out near 25 MB/s.
- **survive, client kill -9** is unsupported because there is no attach client yet.
