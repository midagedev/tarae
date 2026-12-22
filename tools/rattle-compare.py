#!/usr/bin/env python3
"""Measures builds of tarae side by side, in turns, on a machine that may be noisy.

    rattle-compare.py ROUNDS NAME=FOLDER...

Each FOLDER has the programs `tarae`, `throughput` and `ring-bench` of one compiler. Every round runs all of them, in
an order that rotates, and the table has the median over the rounds and their range. Linux only.
"""

import collections
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

# It says that it works, which is how `send` sees that the Enter arrived; without that, `send` exits with 3.
AGENT = (
    r"printf '\033[?2004h\033]7501;state=idle\007ready> '; while read line; do "
    r"printf '\033]7501;state=working\007'; sleep 0.05; printf 'answer\r\n\033]7501;state=idle\007ready> '; done"
)
BIG = 100 << 20


class Tarae:
    def __init__(self, program, home):
        self.program = program
        self.env = dict(os.environ, TARAE_HOME=home)
        self.env.pop("TARAE_SESSION", None)

    def __call__(self, *arguments):
        done = subprocess.run([self.program, *arguments], env=self.env, stdin=subprocess.DEVNULL, capture_output=True)
        if done.returncode != 0:
            raise SystemExit(f"{self.program} {arguments}: {done.returncode} {done.stderr!r}")
        return done.stdout.decode()

    def daemon(self):
        return json.loads(self("daemon", "info"))["pid"]


def median_ms(count, action):
    times = []
    for _ in range(count):
        start = time.perf_counter()
        action()
        times.append((time.perf_counter() - start) * 1000)
    return statistics.median(times)


def until(seconds, is_done):
    end = time.monotonic() + seconds
    while not is_done():
        if time.monotonic() > end:
            raise SystemExit("rattle-compare: waited too long")
        time.sleep(0.001)


def private_kib(pid):
    """What the process would give back if it ended, which leaves out the shared ring."""
    with open(f"/proc/{pid}/smaps_rollup") as lines:
        sizes = {line.split(":")[0]: int(line.split()[1]) for line in lines if line.endswith("kB\n")}
    return sizes["Private_Clean"] + sizes["Private_Dirty"]


def keeper_of(program_pid):
    with open(f"/proc/{program_pid}/stat") as stat:
        return int(stat.read().rsplit(")", 1)[1].split()[1])


def measure_program(folder, big):
    out = {}
    home = tempfile.mkdtemp(prefix="tarae-c", dir="/tmp")
    tarae = Tarae(f"{folder}/tarae", home)
    out["program, KiB"] = os.path.getsize(tarae.program) / 1024
    try:
        tarae("ls")
        ids = []
        out["run, ms"] = median_ms(20, lambda: ids.append(tarae("run", "--", "sh", "-c", AGENT).strip()))
        one = ids[0]
        out["get, ms"] = median_ms(100, lambda: tarae("get", one))
        out["read, ms"] = median_ms(100, lambda: tarae("read", one))
        out["ls of 20 sessions, ms"] = median_ms(60, lambda: tarae("ls"))
        times = []
        for _ in range(15):
            until(10, lambda: json.loads(tarae("get", one))["status"]["state"] == "idle")
            times.append(median_ms(1, lambda: tarae("send", one, "hello there")))
        out["send until it is seen, ms"] = statistics.median(times)
        out["keeper, private KiB"] = private_kib(keeper_of(json.loads(tarae("get", one))["pid"]))
        long = tarae("run", "--", "sh", "-c", "seq 1 100000; echo done.; sleep 1000").strip()
        until(30, lambda: "done." in tarae("read", long))
        out["read --history 10000, ms"] = median_ms(15, lambda: tarae("read", long, "--history", "10000"))
        out["daemon with 21 sessions, private KiB"] = private_kib(tarae.daemon())

        def restart():
            os.kill(tarae.daemon(), 9)
            tarae("get", one)

        out["kill -9 the daemon, then get, ms"] = median_ms(5, restart)
        floods = []

        def flood():
            it = tarae("run", "--", "sh", "-c", f"cat {big}; echo; echo done.; sleep 1000").strip()
            floods.append(it)
            until(120, lambda: "done." in tarae("read", it))

        out["100 MiB of text through a session, ms"] = median_ms(3, flood)
        for it in [*ids, long, *floods]:
            tarae("rm", it, "--force")
    finally:
        subprocess.run([tarae.program, "daemon", "stop"], env=tarae.env, capture_output=True)
        shutil.rmtree(home, ignore_errors=True)
    return out


def measure_parts(folder):
    out = {}
    text = subprocess.run([f"{folder}/throughput"], check=True, capture_output=True, text=True).stdout
    for name, rate in re.findall(r"^(\S+) +(\d+) MiB/s", text, re.M):
        out[f"emulator, {name}, MiB/s"] = float(rate)
    text = subprocess.run([f"{folder}/ring-bench"], check=True, capture_output=True, text=True).stdout
    part = ""
    for line in text.splitlines():
        if line and not line.startswith(" "):
            part = re.split(r"[(,]", line)[0].strip()
        found = re.match(r"  (.+?) +([\d.]+) ([GM])B/s", line)
        if found:
            rate = float(found[2]) * (1000 if found[3] == "G" else 1)
            out[f"ring, {part}: {' '.join(found[1].split())}, MB/s"] = rate
    return out


def main():
    rounds, builds = int(sys.argv[1]), dict(word.split("=", 1) for word in sys.argv[2:])
    names = list(builds)
    big = tempfile.NamedTemporaryFile(prefix="tarae-big", dir="/tmp")
    line = b"The quick brown fox jumps over the lazy dog; 0123456789 abcdefghijklmnopqrstuvwxyz.\n"
    big.write((line * (BIG // len(line) + 1))[:BIG])
    big.flush()
    found = collections.defaultdict(lambda: collections.defaultdict(list))
    for turn in range(rounds):
        print(f"round {turn + 1}", file=sys.stderr, flush=True)
        for at in range(len(names)):
            name = names[(turn + at) % len(names)]
            for measure in (lambda f: measure_program(f, big.name), measure_parts):
                for what, value in measure(builds[name]).items():
                    found[what][name].append(value)
    show = lambda v: f"{v:.2f}" if v < 100 else f"{v:.0f}"
    print(f"Median of {rounds} rounds in turns (lowest to highest). A ratio is to {names[0]}.\n")
    print("| | " + " | ".join(names) + " |\n|---" * 1 + "|---" * len(names) + "|")
    for what, by in found.items():
        base = statistics.median(by[names[0]])
        cells = []
        for name in names:
            middle = statistics.median(by[name])
            ratio = "" if name == names[0] else f", ×{middle / base:.2f}"
            cells.append(f"{show(middle)} ({show(min(by[name]))} to {show(max(by[name]))}){ratio}")
        print(f"| {what} | " + " | ".join(cells) + " |")


main()
