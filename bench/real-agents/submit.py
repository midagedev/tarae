#!/usr/bin/env python3
"""Does a prompt sent to a real agent get submitted?

Starts Claude Code or Codex in tmux and in tarae, sends one prompt, and counts it as submitted only when the
whole prompt arrives at a model endpoint. The endpoint is this script: it answers every request with an error,
so no trial reaches a real model or spends anyone's quota.

  submit.py --tarae PATH [--trials 5] [--agents claude,codex] [--jobs 5]

Codex runs without its shared background server, which would outlive the trial and unpack half a gigabyte into
each configuration directory. Both agents run with a configuration directory made for the trial; the caller's own is not read or changed.
"""
import argparse, concurrent.futures as cf, http.server, json, os, shutil, subprocess, re, tempfile, threading, time, uuid

ap = argparse.ArgumentParser()
ap.add_argument("--tarae", required=True)
ap.add_argument("--trials", type=int, default=5)
ap.add_argument("--agents", default="claude,codex")
ap.add_argument("--jobs", type=int, default=5)
ap.add_argument("--cwd", default=os.getcwd())
ap.add_argument("--show", action="store_true", help="print the screen of every trial that failed")
a = ap.parse_args()

got = {}
class Endpoint(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *_): pass
    def do_HEAD(self): self.reply()
    def do_GET(self): self.reply()
    def do_POST(self):
        if self.headers.get("transfer-encoding") == "chunked":
            body = b""
            while (n := int(self.rfile.readline().strip() or b"0", 16)):
                body += self.rfile.read(n); self.rfile.readline()
            self.rfile.readline()
        else:
            body = self.rfile.read(int(self.headers.get("content-length", 0)))
        got.setdefault(self.path.split("/")[1], []).append(body)
        self.reply()
    def reply(self):
        out = b'{"type":"error","error":{"type":"invalid_request_error","message":"test endpoint"}}'
        self.send_response(400); self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(out))); self.end_headers()
        if self.command != "HEAD": self.wfile.write(out)

server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Endpoint)
threading.Thread(target=server.serve_forever, daemon=True).start()
base = f"http://127.0.0.1:{server.server_port}"
work = tempfile.mkdtemp(prefix="tsub", dir="/tmp")
sock = f"tsub{os.getpid()}"
env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE", "TARAE", "TMUX", "ANTHROPIC"))}
env["TARAE_HOME"] = f"{work}/t"

SHORT = "Reply with only the word ok."
LONG = "\n".join(f"Line {n}: context the agent should read before it answers, nothing to do here." for n in range(1, 19)) + "\n" + SHORT

def agent(kind, trial):
    home = f"{work}/{trial}"; os.makedirs(home)
    if kind == "claude":
        with open(f"{home}/.claude.json", "w") as f:
            json.dump({"hasCompletedOnboarding": True, "theme": "dark", "customApiKeyResponses": {"approved": ["test-key-not-a-secret"[-20:]], "rejected": []},
                       "projects": {os.path.realpath(a.cwd): {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True}}}, f)
        return {"CLAUDE_CONFIG_DIR": home, "ANTHROPIC_API_KEY": "test-key-not-a-secret", "ANTHROPIC_BASE_URL": f"{base}/{trial}"}, ["claude"]
    with open(f"{home}/config.toml", "w") as f:
        f.write(f'''model = "test"\nmodel_provider = "test"\ncheck_for_update_on_startup = false
[model_providers.test]\nname = "test"\nbase_url = "{base}/{trial}/v1"\nwire_api = "responses"\nrequest_max_retries = 0\nstream_max_retries = 0
[projects.{json.dumps(os.path.realpath(a.cwd))}]\ntrust_level = "trusted"\n''')
    return {"CODEX_HOME": home}, ["codex", "--no-daemon", "-s", "read-only"]

def tmux(*args): return subprocess.run(["tmux", "-L", sock, "-f", "/dev/null", *args], env=env, capture_output=True, text=True)
def tarae(*args): return subprocess.run([a.tarae, *args], env=env, capture_output=True, text=True)

def squeeze(b):
    """Without blanks and line ends, however JSON spells them: agents differ in how they keep those."""
    return re.sub(rb"\\\\[nrt]|\\s", b"", b)

def one(kind, how, when, size):
    trial = uuid.uuid4().hex[:8]
    prompt = f"[{trial}] " + (LONG if size == "long" else SHORT)
    extra, argv = agent(kind, trial)
    said = None
    try:
        if how == "tarae":
            r = subprocess.run([a.tarae, "run", "--label", trial, "--cwd", a.cwd, "--", *argv], env=env | extra, capture_output=True, text=True)
            assert r.returncode == 0, r.stderr
            if when == "ready": time.sleep(6)
            r = tarae("send", trial, prompt); said = r.returncode == 0
        else:
            sets = [x for k, v in extra.items() for x in ("-e", f"{k}={v}")]
            r = tmux("new-session", "-d", "-s", trial, "-x", "120", "-y", "40", "-c", a.cwd, *sets, *argv)
            assert r.returncode == 0, r.stderr
            if when == "ready": time.sleep(6)
            if how == "send-keys":
                r = tmux("send-keys", "-t", trial, prompt, "Enter")
            else:
                if how.startswith("paste"):
                    tmux("set-buffer", "-b", trial, prompt); tmux("paste-buffer", "-p", "-d", "-b", trial, "-t", trial)
                else:
                    tmux("send-keys", "-t", trial, "-l", prompt)
                time.sleep(0.5); r = tmux("send-keys", "-t", trial, "Enter")
            said = r.returncode == 0
        needle = squeeze(json.dumps(prompt)[1:-1].encode())
        deadline = time.time() + 12
        ok = False
        while time.time() < deadline and not ok:
            ok = any(needle in squeeze(b) for b in list(got.get(trial, []))); time.sleep(0.1)
        if not ok and a.show:
            screen = tarae("read", trial).stdout if how == "tarae" else tmux("capture-pane", "-p", "-t", trial).stdout
            print(f"--- {kind} {how} {when} {size} posts={[len(b) for b in got.get(trial, [])]}\n" + "\n".join(l[:110] for l in screen.splitlines() if l.strip())[-1500:], flush=True)
        return ok, said
    finally:
        tarae("rm", trial, "--force") if how == "tarae" else tmux("kill-session", "-t", trial)
        shutil.rmtree(f"{work}/{trial}", ignore_errors=True)

if shutil.disk_usage(work).free < 5 << 30:
    raise SystemExit("less than 5 GB free: an agent that cannot write would be counted as a lost prompt")
tmux("new-session", "-d", "-s", "keep", "sleep 3600"); tarae("ls")
cells = [(k, h, w, s) for k in a.agents.split(",") for w, s in (("ready", "short"), ("ready", "long"), ("at once", "long")) for h in ("send-keys", "send-keys, 0.5 s, Enter", "paste-buffer -p, 0.5 s, Enter", "tarae")]
try:
    with cf.ThreadPoolExecutor(a.jobs) as pool:
        runs = {c: [pool.submit(one, *c) for _ in range(a.trials)] for c in cells}
        print("| agent | sent | prompt | how | submitted | the sender was told it worked, and it had not |\n|---|---|---|---|---|---|")
        for (k, h, w, s), fs in runs.items():
            rs = [f.result() for f in fs]
            print(f"| {k} | {w} | {s} | {h} | {sum(o for o, _ in rs)}/{len(rs)} | {sum(1 for o, d in rs if d and not o)} |", flush=True)
finally:
    tmux("kill-server"); tarae("daemon", "stop"); shutil.rmtree(work, ignore_errors=True)
