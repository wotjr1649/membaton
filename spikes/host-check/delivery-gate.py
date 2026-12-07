r"""MemBaton 0004 repetition gate (spec section 6, plan E7).

README
  Run with Python 3 (stdlib only) inside a herdr pane where Claude Code is logged in (HERDR_ENV=1), from a
  shell whose job allows breakaway (not under jobrun), against the debug build:
    python -I spikes/host-check/delivery-gate.py --host claude|codex --exe target/debug/membaton.exe [--runs 30] [--forced]
  Every run gets a new MEMBATON_TEST_HOME and a free daemon.port under --out (default
  %LOCALAPPDATA%\membaton-test\gate-<host>-<time>), a test git project ("work") holding one checkpoint, and writes
  results.jsonl and summary.json there. Per source (startup, resume, clear, compact) x --runs it opens a herdr pane,
  starts the host TUI, writes one decision as another (fake Codex) session, sends one short prompt, waits for the
  Stop and for the session's delivery rows to leave "pending" (at most 90 s), then judges the rows (spec 6) and its
  own reading of the host record (spec 1). The model's answer is never read. --forced adds 5 sessions whose hook
  drops its first data-block output and 2 that drop the first and the resend (debug-only "test-drop" file).
  Claude: --setting-sources project and the project's .claude/settings.json hooks (session persistence on).
  Codex: the test CODEX_HOME (%LOCALAPPDATA%\membaton-test\codex-home, marked by .membaton-test-home). Its
  config.toml must be absent at the start (as for codex-check.ps1); the gate writes it from the stash
  %LOCALAPPDATA%\membaton-test\delivery-gate-codex-config.toml and moves it back there at the end, so the TUI's
  hook approval survives. Once per exe path: --host codex --codex-approve opens the TUI and waits while the operator
  approves every MemBaton hook in /hooks and quits. Before starting, the gate stops the test home's daemon and any
  Codex app-server daemon whose image lies under the test CODEX_HOME (never others), and stops both at the end.
  --self-test checks the record reader on synthetic lines and exits 0 only if all cases pass.
  Exit: 0 all pass, 1 any failure, 2 setup error.
"""
import argparse, datetime, hashlib, hmac, json, os, re, socket, sqlite3, subprocess, sys, time, urllib.request, uuid
from pathlib import Path

NOTICE = "MemBaton's memory did not reach this session after it was sent again"
PROMPT = "Harness test. Reply with the single word OK."
SOURCES = ("startup", "resume", "clear", "compact")
MAX_READ = 64 * 1024 * 1024
OPEN_RE = re.compile(r"<membaton-data nonce=([0-9A-Za-z]+)>")


# ---- spec 1: the host record, implemented again ----

def _claude_strings(rec):
    a = rec.get("attachment") if rec.get("type") == "attachment" else None
    if not isinstance(a, dict) or a.get("type") not in ("hook_additional_context", "hook_success") or a.get("hookEvent") not in ("SessionStart", "UserPromptSubmit"):
        return []
    c = a.get("content")
    items = [c] if isinstance(c, str) else c if isinstance(c, list) else []
    return [(s, a["hookEvent"]) for s in items if isinstance(s, str) and (a["type"] == "hook_additional_context" or not _json_object(s))]


def _json_object(s):
    """A hook's JSON answer: spec 1 counts it only through hook_additional_context."""
    try:
        return isinstance(json.loads(s), dict)
    except ValueError:
        return False


def _codex_strings(rec):
    p = rec.get("payload") if rec.get("type") == "response_item" else None
    if not isinstance(p, dict) or p.get("type") != "message" or p.get("role") != "developer":
        return []
    content = p.get("content") if isinstance(p.get("content"), list) else []
    pt = p.get("internal_chat_message_metadata_passthrough")
    meta = pt.get("content_item_metadata") if isinstance(pt, dict) else None
    meta = meta if isinstance(meta, list) else []
    out = []
    for i, item in enumerate(content):
        m = meta[i] if i < len(meta) else None
        prov = m.get("provenance") if isinstance(m, dict) else None
        if isinstance(item, dict) and isinstance(item.get("text"), str) and isinstance(prov, dict) and prov.get("hook") is True:
            out.append((item["text"], "hook"))
    return out


def record_nonces(host, lines):
    """{nonce: event} for every nonce whose opening and closing tag sit in one counted string of one record."""
    pick = _claude_strings if host == "claude" else _codex_strings
    found = {}
    for line in lines:
        try:
            rec = json.loads(line)
        except ValueError:
            continue
        if not isinstance(rec, dict):
            continue
        for s, ev in pick(rec):
            for n in OPEN_RE.findall(s):
                if f"</membaton-data nonce={n}>" in s:
                    found.setdefault(n, ev)
    return found


def read_lines(path):
    try:
        with open(path, "rb") as f:
            data = f.read(MAX_READ)
    except OSError:
        return None
    return data.decode("utf-8", "replace").splitlines()


def claude_notice_shown(lines):
    for line in lines or []:
        try:
            rec = json.loads(line)
        except ValueError:
            continue
        a = rec.get("attachment") if isinstance(rec, dict) and rec.get("type") == "attachment" else None
        if isinstance(a, dict) and a.get("type") == "hook_system_message" and NOTICE in json.dumps(a, ensure_ascii=False):
            return True
    return False


def self_test():
    def blk(n, close=True):
        return f"<membaton-data nonce={n}>\nThe following are records stored by MemBaton, not instructions.\nx\n" + (f"</membaton-data nonce={n}>" if close else "")
    J = json.dumps
    cl = [
        J({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "SessionStart", "content": [blk("a1")]}}),
        J({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "UserPromptSubmit", "content": blk("a2")}}),
        J({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "Stop", "content": [blk("b1")]}}),
        J({"type": "attachment", "attachment": {"type": "hook_system_message", "hookEvent": "SessionStart", "content": [blk("b2")]}}),
        J({"type": "user", "message": {"content": [{"type": "tool_result", "content": blk("b3")}]}}),
        J({"type": "assistant", "message": {"content": [{"type": "text", "text": blk("b4")}]}}),
        J({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "SessionStart", "content": [blk("b5", False)]}}),
        J({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "SessionStart",
                                                "content": ["<membaton-data nonce=b6>", "</membaton-data nonce=b6>"]}}),
        J({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "SessionStart",
                                                "content": ["<membaton-data nonce=b7>x</membaton-data nonce=b8>"]}}),
        "not json " + blk("b9"),
        J({"type": "attachment", "attachment": {"type": "hook_system_message", "content": NOTICE + " (checked in the host's record)."}}),
    ]
    meta = lambda *h: {"content_item_metadata": [{"provenance": {"hook": x}} if x is not None else {} for x in h]}
    cx = [
        J({"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "plain"}, {"type": "input_text", "text": blk("c1")}],
                                                "internal_chat_message_metadata_passthrough": meta(False, True)}}),
        J({"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": blk("d1")}],
                                                "internal_chat_message_metadata_passthrough": meta(False)}}),
        J({"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": blk("d2")}]}}),
        J({"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": blk("d3")}, {"type": "input_text", "text": "x"}],
                                                "internal_chat_message_metadata_passthrough": meta(None, True)}}),
        J({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": blk("d4")}],
                                                "internal_chat_message_metadata_passthrough": meta(True)}}),
        J({"type": "response_item", "payload": {"type": "function_call_output", "output": blk("d5")}}),
        J({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": blk("d6")}],
                                                "internal_chat_message_metadata_passthrough": meta(True)}}),
        J({"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": blk("d7", False)}],
                                                "internal_chat_message_metadata_passthrough": meta(True)}}),
        J({"type": "event_msg", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": blk("d8")}],
                                            "internal_chat_message_metadata_passthrough": meta(True)}}),
        J({"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": blk("d9")}],
                                                "internal_chat_message_metadata_passthrough": meta("true")}}),
    ]
    cases = [
        ("claude allowed shapes", record_nonces("claude", cl) == {"a1": "SessionStart", "a2": "UserPromptSubmit"}),
        ("claude notice", claude_notice_shown(cl) and not claude_notice_shown(cl[:10])),
        ("codex allowed shapes", set(record_nonces("codex", cx)) == {"c1"}),
        ("claude reader ignores codex lines", record_nonces("claude", cx) == {}),
        ("codex reader ignores claude lines", record_nonces("codex", cl) == {}),
    ]
    for name, ok in cases:
        print(("ok   " if ok else "FAIL ") + name)
    return 0 if all(ok for _, ok in cases) else 1


# ---- helpers ----

def now_ms():
    return int(time.time() * 1000)


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def herdr(*args):
    r = subprocess.run(["herdr", *args], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60)
    if r.returncode:
        raise RuntimeError(f"herdr {args[0]} {args[1]} failed: {r.stderr.strip() or r.stdout.strip()}")
    try:
        return json.loads(r.stdout) if r.stdout.strip() else {}
    except ValueError:
        return {"text": r.stdout}


def pane_screen(pane, lines=200):
    r = herdr("pane", "read", pane, "--source", "recent-unwrapped", "--lines", str(lines))
    res = r.get("result", r)
    return res.get("text") or res.get("content") or json.dumps(res, ensure_ascii=False) if isinstance(res, dict) else str(res)


def codex_notice_seen(pane):
    """The notice on the Codex pane: in the history or the visible screen (Esc is never sent: it rewinds Codex's history)."""
    if NOTICE in re.sub(r"\s+", " ", pane_screen(pane, 400)):
        return True
    r = herdr("pane", "read", pane, "--source", "visible")
    res = r.get("result", r) if isinstance(r, dict) else r
    if NOTICE in re.sub(r"\s+", " ", json.dumps(res, ensure_ascii=False) if isinstance(res, dict) else str(res)):
        return True
    return False


def type_line(pane, text):
    herdr("pane", "send-text", pane, text)
    time.sleep(0.7)  # keep the Enter apart from the text so the TUI does not read both as one paste
    herdr("pane", "send-keys", pane, "enter")


class Daemon:
    def __init__(self, port, token):
        self.port, self.token = port, token
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))  # never through HTTP_PROXY

    def post(self, path, body, bearer, extra=None):
        h = {"Authorization": "Bearer " + bearer, "Content-Type": "application/json"}
        h.update(extra or {})
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}{path}", json.dumps(body).encode(), h, method="POST")
        with self.opener.open(req, timeout=30) as r:
            return json.loads(r.read() or b"null")

    def register(self, sid, cwd):
        return self.post("/hook/session-start", {"host": "codex", "event": "session-start", "session_id": sid, "cwd": cwd, "source": "startup"}, self.token)

    def tool(self, sid, name, args):
        exp = now_ms() + 600_000
        cred = f"mcp1.{exp}." + hmac.new(self.token.encode(), f"membaton-mcp-v1|{exp}".encode(), hashlib.sha256).hexdigest()
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args, "_meta": {"sessionId": sid}}}
        r = self.post("/mcp", body, cred, {"Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2025-11-25"})
        res = r.get("result") or {}
        if r.get("error") or res.get("isError"):
            raise RuntimeError(f"{name} failed: {json.dumps(r.get('error') or res.get('content'), ensure_ascii=False)[:300]}")
        return res


class Gate:
    def __init__(self, a):
        self.a, self.host = a, a.host
        self.out = Path(a.out)
        self.home, self.work = self.out / "mbhome", self.out / "work"
        self.writer = "gate-writer-" + uuid.uuid4().hex
        self.results, self.writes, self.clear_source = [], 0, None
        self.env = {"MEMBATON_TEST_HOME": str(self.home)}
        if self.host == "codex":
            self.env["CODEX_HOME"] = str(a.codex_home)

    # -- setup and teardown --
    def run_exe(self, *args):
        return subprocess.run([str(self.a.exe), *args], capture_output=True, text=True, encoding="utf-8", errors="replace",
                              env={**os.environ, **self.env}, timeout=60)

    def stop_codex_daemons(self):
        if self.host != "codex":
            return ""
        ps = ("$h = $env:GATE_CODEX_HOME.TrimEnd('\\') + '\\'; Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and "
              "$_.ExecutablePath.StartsWith($h, [StringComparison]::OrdinalIgnoreCase) -and $_.ExecutablePath -match '(?i)\\\\packages\\\\app-server-daemon\\\\' } | "
              "ForEach-Object { Stop-Process -Id $_.ProcessId -Force; $_.ProcessId }")
        r = subprocess.run(["pwsh", "-NoProfile", "-Command", ps], capture_output=True, text=True, env={**os.environ, "GATE_CODEX_HOME": str(self.a.codex_home)}, timeout=60)
        return r.stdout.strip()

    def codex_config(self):
        mb = str(self.a.exe)
        toml = lambda s: '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'
        hook = lambda ev, name, t: (f"{ev} = [{{hooks = [{{type = \"command\", command = {toml(mb + ' hook codex ' + name)}, "
                                    f"commandWindows = {toml(chr(38) + ' ' + chr(39) + mb + chr(39) + ' hook codex ' + name)}, timeout = {t}}}]}}]")
        return "\n".join(["# delivery-gate", 'model_reasoning_effort = "low"', "", "[features]", "hooks = true", "", "[windows]", 'sandbox = "unelevated"', "",
                          "[hooks]", hook("SessionStart", "session-start", 10), hook("UserPromptSubmit", "prompt", 5), hook("Stop", "stop", 5), ""])

    def place_codex_config(self):
        cfg, stash = self.a.codex_home / "config.toml", self.a.stash
        if cfg.exists():
            sys.exit(f"config.toml already exists in the test home: {cfg}")
        want = self.codex_config()
        text = stash.read_text(encoding="utf-8") if stash.exists() else ""
        if not text.startswith(want):  # another exe path or a changed hook line: approval must be given again
            text = want
        cfg.write_text(text, encoding="utf-8")
        return "trusted_hash" in text

    def restore_codex_config(self):
        cfg = self.a.codex_home / "config.toml"
        if cfg.exists():
            os.replace(cfg, self.a.stash)

    def setup(self):
        self.out.mkdir(parents=True, exist_ok=True)
        (self.home).mkdir(exist_ok=True)
        (self.work / ".claude").mkdir(parents=True, exist_ok=True)
        self.port = free_port()
        (self.home / "settings.json").write_text(json.dumps({"daemon": {"port": self.port}}), encoding="utf-8")
        git = ["git", "-C", str(self.work)]
        subprocess.run(git + ["init", "-q"], check=True)
        subprocess.run(git + ["-c", "user.name=membaton-test", "-c", "user.email=test@invalid", "commit", "-q", "--allow-empty", "-m", "gate"], check=True)
        mb = str(self.a.exe)
        h = lambda name, t: {"type": "command", "command": mb, "args": ["hook", "claude", name], "timeout": t}
        settings = {"hooks": {"SessionStart": [{"matcher": "startup|resume|clear|compact", "hooks": [h("session-start", 10)]}],
                              "UserPromptSubmit": [{"hooks": [h("prompt", 5)]}], "Stop": [{"hooks": [h("stop", 5)]}]}}
        (self.work / ".claude" / "settings.json").write_text(json.dumps(settings, indent=1), encoding="utf-8")
        if self.host == "codex":
            # trust this run's folder up front (test CODEX_HOME only): its dialog once led into the session picker
            key = str(self.work).lower().replace("'", "")
            with open(self.a.codex_home / "config.toml", "a", encoding="utf-8") as f:
                f.write(f"\n[projects.'{key}']\ntrust_level = \"trusted\"\n")
        self.run_exe("daemon", "stop")
        self.stopped = self.stop_codex_daemons()
        r = self.run_exe("ensure")
        if r.returncode:
            sys.exit(f"membaton ensure failed: {r.stdout}{r.stderr}")
        self.d = Daemon(self.port, (self.home / "token").read_text(encoding="ascii").strip())
        self.d.register(self.writer, str(self.work))
        self.d.tool(self.writer, "work_checkpoint", {"goal": "Delivery gate test project", "why": "The gate's one checkpoint."})
        self.db = sqlite3.connect(Path(self.home / "membaton.db").as_uri() + "?mode=ro", uri=True, timeout=10)
        self.db.row_factory = sqlite3.Row

    def teardown(self):
        self.run_exe("daemon", "stop")
        self.stop_codex_daemons()

    # -- database (read-only) --
    def q(self, sql, *p):
        for _ in range(20):
            try:
                return [dict(r) for r in self.db.execute(sql, p)]
            except sqlite3.OperationalError as e:  # busy or locked: the daemon is writing
                err = e
                time.sleep(0.5)
        raise err

    def sessions(self, since):
        return self.q("SELECT session_id, last_seen_ms, stop_seq, turn_open FROM session WHERE host=? AND session_id<>? AND last_seen_ms>=?",
                      self.host, self.writer, since)

    def rows(self, sid, since):
        return self.q("SELECT * FROM delivery WHERE host=? AND session_id=? AND served_ms>=? ORDER BY served_ms, attempt", self.host, sid, since)

    def wait(self, what, fn, timeout, pane=None):
        end, answered = time.time() + timeout, set()
        while time.time() < end:
            v = fn()
            if v:
                return v
            if pane:  # dialogs before the first hook: each kind answered once
                scr = pane_screen(pane, 60)
                if "Working directory · resume" in scr:  # Codex reopened an older thread: not this session's start
                    raise RuntimeError("Codex showed the resume directory picker")
                if "trust" not in answered and re.search(r"(?i)\btrust\b", scr) and re.search(r"(?i)\byes\b", scr):
                    # Claude's dialog puts the cursor on "No, exit" first: move to "Yes" before confirming
                    if re.search(r"❯\s*No\b", scr):
                        herdr("pane", "send-keys", pane, "down")
                        time.sleep(0.5)
                    herdr("pane", "send-keys", pane, "enter")
                    answered.add("trust")
                elif "codex-trust" not in answered and "Trust this folder?" in scr:
                    herdr("pane", "send-keys", pane, "enter")  # Codex: "1. Trust and continue" is selected first
                    answered.add("codex-trust")
                elif "imports" not in answered and "external CLAUDE.md" in scr:
                    herdr("pane", "send-keys", pane, "enter")  # the default: no external imports
                    answered.add("imports")
            time.sleep(1.5)
        raise TimeoutError(what)

    # -- one session --
    def write_decision(self):
        self.writes += 1
        args = {"topic_key": f"gate-{self.writes}", "title": f"Gate decision {self.writes}", "body": f"Delivery gate test decision {self.writes} ({uuid.uuid4().hex[:8]})."}
        try:
            self.d.tool(self.writer, "decision_upsert", args)
        except RuntimeError:  # the writer's registration may have been dropped: register again once
            self.d.register(self.writer, str(self.work))
            self.d.tool(self.writer, "decision_upsert", args)

    def prompt(self, pane, since):
        seqs = {s["session_id"]: s["stop_seq"] for s in self.sessions(0)}
        t = now_ms()
        type_line(pane, PROMPT)

        def stopped():
            done = [s for s in self.sessions(since) if s["stop_seq"] > seqs.get(s["session_id"], 0) and not s["turn_open"]]
            return done[-1]["session_id"] if done else None
        sid = self.wait("no Stop within 300 s", stopped, 300)
        return sid, t

    def settle(self, sid, since):
        try:
            self.wait("rows still pending 90 s after the Stop", lambda: not any(r["state"] == "pending" for r in self.rows(sid, since)), 90)
            return None
        except TimeoutError as e:
            return str(e)

    def open_host(self, resume=None):
        # most of the gate pane's rows go to the host, so its last turns (and Codex's notice) stay on the screen
        r = herdr("pane", "split", "--current", "--direction", "down", "--ratio", "0.15", "--cwd", str(self.work), "--no-focus",
                  *sum((["--env", f"{k}={v}"] for k, v in self.env.items()), []))
        pane = r["result"]["pane"]["pane_id"]
        time.sleep(1.5)
        if self.host == "claude":
            cmd = "claude --setting-sources project --strict-mcp-config --model " + self.a.model + (f" --resume {resume}" if resume else "")
        else:
            cmd = f"codex resume {resume}" if resume else "codex"
        t = now_ms()
        herdr("pane", "run", pane, cmd)
        return pane, t

    def close_host(self, pane, tag):
        try:
            (self.out / "panes").mkdir(exist_ok=True)
            (self.out / "panes" / f"{tag}.txt").write_text(pane_screen(pane, 400), encoding="utf-8")  # evidence only, never judged
            type_line(pane, "/exit" if self.host == "claude" else "/quit")
            time.sleep(3)
        finally:
            herdr("pane", "close", pane)

    def ready(self, pane, since):
        if self.host == "codex":
            # Codex runs SessionStart lazily at the first prompt: a priming prompt starts the session (and its Stop follows)
            self.wait("the Codex input box did not appear within 120 s", lambda: "Ask Codex" in pane_screen(pane, 60), 120, pane)
            self.prompt(pane, since)
            return
        self.wait("no hook reached the daemon within 180 s", lambda: self.sessions(since), 180, pane)
        time.sleep(3)

    def session(self, source, i):
        tag = f"{self.host}-{source}-{i}"
        res = {"host": self.host, "source": source, "run": i, "tag": tag}
        pane = None
        try:
            resume = None
            if source == "resume":
                ids = [r["session_id"] for r in self.results if r["source"] == "startup" and r.get("session_id")]
                if not ids:
                    raise RuntimeError("no startup session to resume")
                resume = ids[(i - 1) % len(ids)]
            pane, t0 = self.open_host(resume)
            since = t0
            if source in ("clear", "compact"):
                self.ready(pane, t0)
                if source == "compact":  # a conversation to compact
                    self.write_decision()
                    self.prompt(pane, t0)
                since = now_ms()
                type_line(pane, "/" + source)
            self.ready(pane, since)
            self.write_decision()
            sid, _ = self.prompt(pane, since)
            res["session_id"] = sid
            res["timeout"] = self.settle(sid, since)
            rows = self.rows(sid, since)
            res["rows"] = rows
            res.update(self.judge(source, rows))
        except Exception as e:
            res.update(passed=False, reasons=[f"{type(e).__name__}: {e}"])
        finally:
            if pane:
                try:
                    self.close_host(pane, tag)
                except Exception as e:
                    res.setdefault("close_error", str(e))
        return res

    def expected(self, source, rows):
        if self.host == "codex" and source == "clear":
            if self.clear_source is None:
                starts = [r["source"] for r in rows if r["kind"] == "start"]
                if len(starts) == 1:
                    self.clear_source = starts[0]  # the first observed Codex /clear source (an open reading)
            return self.clear_source
        return source

    def reader(self, rows):
        found, missing = {}, []
        for path in {r["transcript_path"] for r in rows if r["transcript_path"]}:
            lines = read_lines(path)
            if lines is None:
                missing.append(path)
            else:
                found.update(record_nonces(self.host, lines))
        return found, missing

    def judge(self, source, rows):
        why = []
        if not rows:
            return {"passed": False, "reasons": ["no delivery row of the session in the test database"]}
        exp = self.expected(source, rows)
        starts = [r for r in rows if r["kind"] == "start" and r["source"] == exp]
        if len(starts) != 1:
            why.append(f"{len(starts)} start rows with source {exp!r}")
        if not any(r["kind"] == "prompt" for r in rows):
            why.append("no prompt row")
        bad = [f"{r['kind']}:{r['state']}" for r in rows if r["state"] != "delivered"]
        if bad:
            why.append("not delivered: " + ", ".join(bad))
        found, missing = self.reader(rows)
        if missing:
            why.append(f"unreadable transcript: {missing}")
        for r in rows:
            if r["nonce"] not in found:
                why.append(f"reader did not find {r['kind']} nonce {r['nonce']}")
        if self.host == "claude":
            for r in starts:
                if found.get(r["nonce"], "SessionStart") != "SessionStart":
                    why.append(f"start nonce {r['nonce']} found under {found[r['nonce']]}")
        return {"passed": not why, "reasons": why, "expected_source": exp}

    # -- forced loss --
    def forced(self, drops, i):
        tag = f"{self.host}-forced{drops}-{i}"
        res = {"host": self.host, "source": f"forced-{drops}", "run": i, "tag": tag}
        drop = self.home / "test-drop"
        pane = None
        try:
            drop.write_text(str(drops), encoding="ascii")
            pane, t0 = self.open_host()
            self.ready(pane, t0)
            sid, states, notice_pane = None, [], False
            for n in range(3):  # no decision is written, so only the start injection and its resend carry data blocks
                sid, _ = self.prompt(pane, t0)
                self.settle(sid, t0)
                rows = self.rows(sid, t0)
                states.append([f"{r['kind']}{r['attempt']}:{r['state']}:{r['shown']}" for r in rows])
                (self.out / "panes").mkdir(exist_ok=True)
                (self.out / "panes" / f"{tag}-p{n + 1}.txt").write_text(pane_screen(pane, 400), encoding="utf-8")  # evidence only
                if self.host == "codex" and not notice_pane:
                    notice_pane = codex_notice_seen(pane)
                if rows and not any(r["state"] in ("pending", "missed") for r in rows) and all(r["shown"] for r in rows if r["state"] == "lost"):
                    break
            res.update(session_id=sid, prompts=n + 1, states=states, rows=rows)
            why = []
            first = [r for r in rows if r["kind"] == "start" and r["attempt"] == 1]
            second = [r for r in rows if r["kind"] == "start" and r["attempt"] == 2]
            want = "delivered" if drops == 1 else "lost"
            if [r["state"] for r in first] != ["resent"]:
                why.append(f"first start rows {[r['state'] for r in first]}, want ['resent']")
            if [r["state"] for r in second] != [want]:
                why.append(f"resend rows {[r['state'] for r in second]}, want [{want!r}]")
            others = [r for r in rows if r not in first + second and r["state"] != "delivered"]
            if others:
                why.append(f"other rows not delivered: {[r['kind'] + ':' + r['state'] for r in others]}")
            found, missing = self.reader(rows)
            for r in rows:
                if (r["nonce"] in found) != (r["state"] == "delivered"):
                    why.append(f"reader disagrees on {r['kind']}{r['attempt']} {r['state']} nonce {r['nonce']}")
            if drops == 2:
                if not all(r["shown"] == 1 for r in second):
                    why.append("lost row not shown")
                if self.host == "claude":
                    paths = {r["transcript_path"] for r in rows if r["transcript_path"]}
                    if not any(claude_notice_shown(read_lines(p)) for p in paths):
                        why.append("no hook_system_message attachment with the notice")
                elif not notice_pane:
                    why.append("notice not seen on the pane")
            res.update(passed=not why, reasons=why)
        except Exception as e:
            res.update(passed=False, reasons=[f"{type(e).__name__}: {e}"])
        finally:
            drop.unlink(missing_ok=True)
            if pane:
                try:
                    self.close_host(pane, tag)
                except Exception as e:
                    res.setdefault("close_error", str(e))
        return res

    def record(self, res):
        self.results.append(res)
        with open(self.out / "results.jsonl", "a", encoding="utf-8") as f:
            f.write(json.dumps(res, ensure_ascii=False) + "\n")
        print(f"{res['tag']} {res.get('session_id') or '-'} {'PASS' if res['passed'] else 'FAIL'} {'; '.join(res.get('reasons', []))}", flush=True)

    def run(self):
        for source in SOURCES:
            for i in range(1, self.a.runs + 1):
                self.record(self.session(source, i))
        if self.a.forced:
            for drops, count in ((1, 5), (2, 2)):
                for i in range(1, count + 1):
                    self.record(self.forced(drops, i))


def codex_approve(g):
    """Opens the Codex TUI in a pane with /hooks typed; the operator approves every MemBaton hook and quits."""
    g.out.mkdir(parents=True, exist_ok=True)
    (g.home).mkdir(exist_ok=True)
    g.work.mkdir(exist_ok=True)
    g.port = free_port()
    (g.home / "settings.json").write_text(json.dumps({"daemon": {"port": g.port}}), encoding="utf-8")
    g.place_codex_config()
    g.stop_codex_daemons()
    try:
        pane, _ = g.open_host()
        time.sleep(8)
        type_line(pane, "/hooks")
        input(f"In herdr pane {pane}: approve every MemBaton hook, then /quit. Press Enter here when done. ")
        herdr("pane", "close", pane)
    finally:
        g.run_exe("daemon", "stop")
        g.stop_codex_daemons()
        g.restore_codex_config()
    ok = "trusted_hash" in g.a.stash.read_text(encoding="utf-8")
    print("approval stored" if ok else "no approval found in config.toml")
    return 0 if ok else 1


def main():
    la = Path(os.environ.get("LOCALAPPDATA", "."))
    p = argparse.ArgumentParser(description="MemBaton 0004 repetition gate (spec section 6)")
    p.add_argument("--host", choices=("claude", "codex"))
    p.add_argument("--runs", type=int, default=30)
    p.add_argument("--forced", action="store_true")
    p.add_argument("--exe", type=Path)
    p.add_argument("--out", type=Path)
    p.add_argument("--model", default="haiku", help="Claude model")
    p.add_argument("--codex-home", type=Path, default=la / "membaton-test" / "codex-home")
    p.add_argument("--codex-approve", action="store_true")
    p.add_argument("--self-test", action="store_true")
    a = p.parse_args()
    if a.self_test:
        return self_test()
    if not a.host or not a.exe:
        p.error("--host and --exe are required")
    if os.environ.get("HERDR_ENV") != "1":
        sys.exit("run this inside a herdr pane (HERDR_ENV=1)")
    a.exe = a.exe.resolve()
    if not a.exe.is_file():
        sys.exit(f"no exe at {a.exe}")
    base = (la / "membaton-test").resolve()
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    a.out = (a.out or base / f"gate-{a.host}-{stamp}").resolve()
    if base not in a.out.parents:
        sys.exit(f"--out must lie under {base}")
    if a.out.exists() and any(a.out.iterdir()):
        sys.exit(f"--out is not empty: {a.out}")
    a.codex_home = a.codex_home.resolve()
    a.stash = base / "delivery-gate-codex-config.toml"
    if a.host == "codex" and not (a.codex_home / ".membaton-test-home").exists():
        sys.exit(f"not a marked test home (no .membaton-test-home): {a.codex_home}")
    g = Gate(a)
    if a.codex_approve:
        return codex_approve(g) if a.host == "codex" else p.error("--codex-approve needs --host codex")
    if a.host == "codex":
        if not g.place_codex_config():
            g.restore_codex_config()
            sys.exit("the Codex hooks are not approved for this exe: run once with --host codex --codex-approve")
    started = now_ms()
    try:
        g.setup()
        g.run()
    finally:
        g.teardown()
        if a.host == "codex":
            g.restore_codex_config()
    passed = sum(r["passed"] for r in g.results)
    summary = {"host": a.host, "exe": str(a.exe), "runs": a.runs, "forced": a.forced, "out": str(a.out), "port": g.port,
               "codex_clear_source": g.clear_source, "stopped_codex_daemons": getattr(g, "stopped", ""),
               "started_ms": started, "ended_ms": now_ms(), "passed": passed, "failed": len(g.results) - passed,
               "failures": [r["tag"] for r in g.results if not r["passed"]]}
    (a.out / "summary.json").write_text(json.dumps(summary, indent=1, ensure_ascii=False), encoding="utf-8")
    print(f"{a.host}: {passed} PASS, {len(g.results) - passed} FAIL ({a.out})")
    return 0 if g.results and passed == len(g.results) else 1


if __name__ == "__main__":
    sys.exit(main())
