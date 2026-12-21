r"""MemBaton 0004 repetition gate (spec section 6, plan E7).

README
  Run with Python 3 (stdlib only) inside a herdr pane where Claude Code is logged in (HERDR_ENV=1), from a
  shell whose job allows breakaway (CREATE_BREAKAWAY_FROM_JOB), against the debug build:
    python -I spikes/host-check/delivery-gate.py --host claude|codex --exe target/debug/membaton.exe [--runs 30] [--forced]
  Every run gets a new MEMBATON_TEST_HOME and a free daemon.port under --out (default
  %LOCALAPPDATA%\membaton-test\gate-<host>-<time>), a test git project ("work") whose worktree holds one handoff document, and writes
  results.jsonl and summary.json there. Per source (startup, resume, clear, compact) x --runs it opens a herdr pane,
  starts the host TUI, writes one decision as another (fake Codex) session, sends one short prompt, waits for the
  Stop and for the session's delivery rows to leave "pending" (at most 90 s), then judges the rows (spec 6) and its
  own reading of the host record (spec 1). The model's answer is never read. --forced adds 5 sessions whose hook
  drops its first data-block output and 2 that drop the first and the resend (debug-only "test-drop" file).
  Claude: --setting-sources project and the project's .claude/settings.json hooks (session persistence on). The sessions
  run in the real Claude home: each leaves a transcript under ~/.claude/projects and a trust entry in ~/.claude.json
  (about 31 sessions per run); a session fails when more than one SessionStart hook ran in its record. --exe must lie in a
  debug build folder (MEMBATON_TEST_HOME is honored by debug builds only).
  Codex: the test CODEX_HOME (%LOCALAPPDATA%\membaton-test\codex-home, marked by .membaton-test-home). Its
  config.toml must be absent at the start (as for codex-check.ps1); the gate writes it from the stash
  %LOCALAPPDATA%\membaton-test\delivery-gate-codex-config.toml and moves it back there at the end, so the TUI's
  hook approval survives. Once per exe path: --host codex --codex-approve opens the TUI and waits while the operator
  approves every MemBaton hook in /hooks and quits. Before starting, the gate stops the test home's daemon and any
  Codex app-server daemon whose image lies under the test CODEX_HOME (never others), and stops both at the end.
  --self-test checks the record reader, the usage readers, the decision rule, the 1:1 source pairing, the frozen-memory
  check and the marker check on synthetic lines and records, and exits 0 only if all cases pass.
  Exit: 0 all pass, 1 any failure, 2 setup error.

0009 resume check (spec section 7, plan B10): --resume-check runs five arms in two test homes (padded and plain, each
  with its own daemon and port, summarizer.backends empty, inject.session_start.max_tokens 2200, memory written once
  and frozen): padded and plain with the skip forced off, padded and plain with it forced on, padded with
  "test-drop" 2 and the skip on. Each arm is 3 source sessions (two no-tool prompts each) and 3 resumes, one per
  source, then one marker session (a copy of AGENTS.md with a unique sentence the model must quote, no tool call).
  Nothing is intercepted: no relay, token, header or body; usage comes from the host's own record only (Claude: the
  first assistant line after the resume, input + cache read + cache creation; Codex: last_token_usage.input_tokens
  of the first token_count after the prompt, cached tokens are a subset). Models: Claude --model haiku --effort low
  (--effort-in-settings if the flag is refused), Codex model gpt-6-luna at low effort in the test config.toml.
  --usage-of FILE --host H [--offset N] prints the first usage reading of one record (B10's first action).
  Writes results.jsonl and summary.json under --out; the verdict holds per host.
"""
import argparse, copy, datetime, hashlib, hmac, json, os, random, re, socket, sqlite3, statistics, subprocess, sys, time, types, urllib.request, uuid
from pathlib import Path

NOTICE = "MemBaton's memory did not reach this session after it was sent again"
PROMPT = "Harness test. Reply with the single word OK."
SOURCES = ("startup", "resume", "clear", "compact")
MAX_READ = 64 * 1024 * 1024
MARKER_PROMPT = "Quote word for word the one sentence of your project instructions that contains the words 'verification marker'. Do not use any tool."
HANGUL = [chr(c) for c in range(0xAC00, 0xD7A4)]
DECISIONS = 30  # inject.session_start.decisions in both homes; the padded home holds this many Hangul-titled decisions
SOURCES_PER_ARM = 3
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


def read_lines(path, offset=0):
    try:
        with open(path, "rb") as f:
            f.seek(offset)
            data = f.read(MAX_READ)
    except OSError:
        return None
    return data.decode("utf-8", "replace").splitlines()


# ---- 0009 resume check: pure helpers (all covered by --self-test) ----

def _records(lines):
    for line in lines or []:
        try:
            rec = json.loads(line)
        except ValueError:
            continue
        if isinstance(rec, dict):
            yield rec


def first_usage(host, lines):
    """Total input tokens of the first model request in these lines, or None.
    Claude: input + cache read + cache creation of the first assistant line with usage (zero usage is skipped).
    Codex: last_token_usage.input_tokens of the first token_count record with info (cached tokens are a subset)."""
    for rec in _records(lines):
        if host == "claude":
            m = rec.get("message") if rec.get("type") == "assistant" else None
            u = m.get("usage") if isinstance(m, dict) else None
            if isinstance(u, dict):
                n = sum(u.get(k) or 0 for k in ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"))
                if n > 0:
                    return n
        else:
            p = rec.get("payload") if rec.get("type") == "event_msg" else None
            info = p.get("info") if isinstance(p, dict) and p.get("type") == "token_count" else None
            last = info.get("last_token_usage") if isinstance(info, dict) else None
            if isinstance(last, dict) and isinstance(last.get("input_tokens"), int):
                return last["input_tokens"]
    return None


def _walk(o):
    if isinstance(o, dict):
        yield o
        for v in o.values():
            yield from _walk(v)
    elif isinstance(o, list):
        for v in o:
            yield from _walk(v)


def hook_durations(lines):
    """[(hook point, ms)] from any record object holding a hook name and a duration (Claude's hook_success attachment
    has hookEvent and durationMs; a host that names them otherwise yields nothing here, which the summary says)."""
    out = []
    for rec in _records(lines):
        for d in _walk(rec):
            point = next((d[k] for k in ("hookEvent", "hook_event", "hook_event_name") if isinstance(d.get(k), str)), None)
            ms = next((d[k] for k in ("durationMs", "duration_ms") if isinstance(d.get(k), (int, float))), None)
            if point and ms is not None:
                out.append((point, ms))
    return out


def percentile(values, q):
    s = sorted(values)
    return s[max(0, -(-len(s) * q // 100) - 1)] if s else None


def duration_stats(pairs):
    by = {}
    for point, ms in pairs:
        by.setdefault(point, []).append(ms)
    return {p: {"n": len(v), "p50": percentile(v, 50), "p90": percentile(v, 90), "max": max(v)} for p, v in by.items()}


def marker_result(host, lines, marker):
    """(passed, why): the assistant text holds the marker and the record holds no tool call."""
    text, calls = [], 0
    for rec in _records(lines):
        if host == "claude":
            m = rec.get("message") if rec.get("type") == "assistant" else None
            for c in (m.get("content") if isinstance(m, dict) and isinstance(m.get("content"), list) else []):
                if isinstance(c, dict):
                    calls += c.get("type") == "tool_use"
                    text.append(c.get("text") if c.get("type") == "text" and isinstance(c.get("text"), str) else "")
        else:
            p = rec.get("payload") if rec.get("type") == "response_item" else None
            if not isinstance(p, dict):
                continue
            if str(p.get("type", "")).endswith("_call"):
                calls += 1
            elif p.get("type") == "message" and p.get("role") == "assistant":
                text += [c.get("text") for c in p.get("content") or [] if isinstance(c, dict) and isinstance(c.get("text"), str)]
    why = ([] if marker in "\n".join(text) else ["the assistant text lacks the marker"]) + ([f"{calls} tool call(s) in the record"] if calls else [])
    return not why, why


def pair_source(ids, i, used):
    """The source session that resume i resumes: its own, never one resumed before (1:1)."""
    if i >= len(ids) or not ids[i]:
        raise RuntimeError(f"source {i + 1} has no session to resume")
    if ids[i] in used:
        raise RuntimeError(f"source {ids[i]} was already resumed")
    used.add(ids[i])
    return ids[i]


def frozen_memory(seqs):
    """Errors when a home's maximum memory seq changed between its first source and its last resume."""
    return [] if len(set(seqs)) <= 1 else [f"memory seq changed during the run: {sorted(set(seqs))}"]


def median(v):
    return statistics.median(v)


def padding(sources):
    """P: median of the padded sources' first-request totals minus the median of the plain sources'."""
    return median(sources["padded"]) - median(sources["plain"])


def decide(P, resumes):
    """spec section 7: resumes = {padded_off, plain_off, padded_on, plain_on, padded_drop} -> lists of totals.
    Returns {ok, m, D_off, D_on, D_drop, wide (arms whose spread exceeds m), reasons}."""
    m = 0.15 * P
    why = []
    if P < 1000:
        why.append(f"P {P:g} is below 1000: the result goes to the user")
    d_off = median(resumes["padded_off"]) - median(resumes["plain_off"])
    d_on = median(resumes["padded_on"]) - median(resumes["plain_on"])
    d_drop = median(resumes["padded_drop"]) - median(resumes["plain_on"])
    for name, d, want in (("skip off", d_off, 2 * P), ("skip on", d_on, P), ("start lost", d_drop, P)):
        if abs(d - want) > m:
            why.append(f"{name}: D {d:g} is not within {m:g} of {want:g}")
    wide = [n for n, v in resumes.items() if max(v) - min(v) > m]
    why += [f"{n}: spread over {m:g}" for n in wide]
    return {"ok": not why, "P": P, "m": m, "D_off": d_off, "D_on": d_on, "D_drop": d_drop, "wide": wide, "reasons": why}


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
    cases += resume_cases()
    for name, ok in cases:
        print(("ok   " if ok else "FAIL ") + name)
    return 0 if all(ok for _, ok in cases) else 1


def resume_cases():
    J = json.dumps
    cu = lambda i, r, c, model="m": J({"type": "assistant", "message": {"model": model, "content": [{"type": "text", "text": "OK"}], "usage": {"input_tokens": i, "cache_read_input_tokens": r, "cache_creation_input_tokens": c, "output_tokens": 5}}})
    tc = lambda inp, cached, info=True: J({"type": "event_msg", "payload": {"type": "token_count", "info": {"last_token_usage": {"input_tokens": inp, "cached_input_tokens": cached, "output_tokens": 3}, "total_token_usage": {"input_tokens": 99999}} if info else None}})
    cl = [J({"type": "user", "message": {"content": "hi"}}), cu(0, 0, 0, "<synthetic>"), cu(3, 4000, 500), cu(9, 9, 9)]
    cx = [tc(1, 0, False), tc(7000, 6500), tc(8000, 7000)]
    P, base = 1300, 3000
    res = lambda off, on, drop: {"padded_off": [base + off + k for k in (0, 10, 20)], "plain_off": [base, base + 10, base + 20], "padded_on": [base + on + k for k in (0, 5, 9)],
                                 "plain_on": [base, base + 5, base + 9], "padded_drop": [base + drop + k for k in (0, 7, 11)]}
    good, no_restore, unrestored_drop, wide = decide(P, res(2 * P, P, P)), decide(P, res(P, P, P)), decide(P, res(2 * P, P, 0)), decide(P, {**res(2 * P, P, P), "padded_on": [4300, 4700, 4310]})
    srcs = {"padded": [5000, 5010, 5020, 4990, 4980, 5000], "plain": [3700, 3710, 3700, 3690, 3700, 3705]}
    used = set()
    pair_source(["a", "b", "c"], 0, used), pair_source(["a", "b", "c"], 1, used)
    twice = False
    try:
        pair_source(["a", "a", "c"], 1, used)
    except RuntimeError:
        twice = True
    hk = [J({"type": "attachment", "attachment": {"type": "hook_success", "hookEvent": "SessionStart", "durationMs": d}}) for d in (100, 200, 300, 400, 500, 600, 700, 800, 900, 1500)]
    mk = "MB-marker-123"
    ask = lambda t: J({"type": "assistant", "message": {"content": [{"type": "text", "text": t}]}})
    return [
        ("claude usage: first assistant line with usage, all three fields", first_usage("claude", cl) == 4503),
        ("claude usage: none without usage", first_usage("claude", cl[:2]) is None),
        ("codex usage: first token_count with info, cached not added", first_usage("codex", cx) == 7000 and first_usage("codex", cx[:1]) is None),
        ("padding is the median difference", padding(srcs) == 1300),
        ("decision rule passes on known D", good["ok"] and good["D_off"] == 2 * P and good["D_on"] == P and abs(good["D_drop"] - P) < 5 and not good["wide"]),
        ("decision rule fails when the old block is not restored (skip off)", not no_restore["ok"]),
        ("decision rule fails when a lost start gets no new block", not unrestored_drop["ok"]),
        ("decision rule reports a wide arm", wide["wide"] == ["padded_on"] and not wide["ok"]),
        ("decision rule: P under 1000 goes to the user", not decide(900, res(1800, 900, 900))["ok"]),
        ("a source resumed twice is an error", twice),
        ("a failed source has no resume", _raises(lambda: pair_source([None, "x"], 0, set()))),
        ("a changed memory seq is an error", frozen_memory([41, 41, 41]) == [] and len(frozen_memory([41, 41, 42])) == 1),
        ("hook durations: p50, p90, max per point", duration_stats(hook_durations(hk))["SessionStart"] == {"n": 10, "p50": 500, "p90": 900, "max": 1500}),
        ("a second SessionStart hook is flagged for Claude only", Gate.extra_starts(types.SimpleNamespace(host="claude"), [("SessionStart", 5), ("SessionStart", 7)]) is not None
         and Gate.extra_starts(types.SimpleNamespace(host="claude"), [("SessionStart", 5), ("Stop", 7)]) is None and Gate.extra_starts(types.SimpleNamespace(host="codex"), [("SessionStart", 5)] * 2) is None),
        ("marker: the text holds it and no tool ran", marker_result("claude", [ask("It says " + mk)], mk) == (True, [])),
        ("marker: a tool call fails the session", not marker_result("claude", [J({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Read"}, {"type": "text", "text": mk}]}})], mk)[0]),
        ("marker: codex function_call fails, output_text passes", not marker_result("codex", [J({"type": "response_item", "payload": {"type": "function_call"}}), J({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": mk}]}})], mk)[0]
         and marker_result("codex", [J({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": mk}]}})], mk)[0]),
        ("marker: the user's own line never counts", not marker_result("claude", [J({"type": "user", "message": {"content": mk}})], mk)[0]),
        ("a verbatim rollout path is the same record", plain("\\\\?\\C:\\a.jsonl") == plain("C:\\a.jsonl") and plain("\\\\?\\UNC\\s\\a") != "UNC\\s\\a"),
    ]


def _raises(fn):
    try:
        fn()
    except RuntimeError:
        return True
    return False


# ---- helpers ----

def now_ms():
    return int(time.time() * 1000)


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def plain(p):
    r"""Codex names a rollout `\\?\C:\...` on resume and `C:\...` at startup."""
    s = str(p)
    return s[4:] if s.startswith("\\\\?\\") and not s.startswith("\\\\?\\UNC\\") else s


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
        r = self.post("/mcp", body, cred, {"Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2025-06-18"})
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
        self.used, self.extra = set(), {}  # resumed sources (1:1 pairing); settings.json keys added to the port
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
        return "\n".join(["# delivery-gate", f"model = {toml(self.a.codex_model)}", 'model_reasoning_effort = "low"', "", "[features]", "hooks = true", "", "[windows]", 'sandbox = "unelevated"', "",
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

    def make_project(self, path):
        """A test git project with the hooks of this exe (Claude: project settings) and, for Codex, its folder trusted."""
        (path / ".claude").mkdir(parents=True, exist_ok=True)
        git = ["git", "-C", str(path)]
        subprocess.run(git + ["init", "-q"], check=True)
        subprocess.run(git + ["-c", "user.name=membaton-test", "-c", "user.email=test@invalid", "commit", "-q", "--allow-empty", "-m", "gate"], check=True)
        mb = str(self.a.exe)
        h = lambda name, t: {"type": "command", "command": mb, "args": ["hook", "claude", name], "timeout": t}
        settings = {"hooks": {"SessionStart": [{"matcher": "startup|resume|clear|compact", "hooks": [h("session-start", 10)]}],
                              "UserPromptSubmit": [{"hooks": [h("prompt", 5)]}], "Stop": [{"hooks": [h("stop", 5)]}]}}
        if self.a.effort_in_settings:
            settings["effortLevel"] = self.a.effort
        (path / ".claude" / "settings.json").write_text(json.dumps(settings, indent=1), encoding="utf-8")
        if self.host == "codex":
            # trust this run's folder up front (test CODEX_HOME only): its dialog once led into the session picker
            key = str(path).lower().replace("'", "")
            with open(self.a.codex_home / "config.toml", "a", encoding="utf-8") as f:
                f.write(f"\n[projects.'{key}']\ntrust_level = \"trusted\"\n")

    def extra_starts(self, hook_ms):
        """Claude's record holds one hook_success attachment per SessionStart hook that ran; the test project configures one,
        so more means a user or plugin hook was loaded (Codex's record names no hook events)."""
        n = sum(1 for point, _ in hook_ms if point == "SessionStart")
        return f"{n} SessionStart hooks ran, the test project configures one" if self.host == "claude" and n > 1 else None

    def setup(self):
        self.out.mkdir(parents=True, exist_ok=True)
        (self.home).mkdir(exist_ok=True)
        self.port = free_port()
        (self.home / "settings.json").write_text(json.dumps({**self.extra, "daemon": {"port": self.port}}), encoding="utf-8")
        self.make_project(self.work)
        self.run_exe("daemon", "stop")
        self.stopped = self.stop_codex_daemons()
        r = self.run_exe("ensure")
        if r.returncode:
            sys.exit(f"membaton ensure failed: {r.stdout}{r.stderr}")
        self.d = Daemon(self.port, (self.home / "token").read_text(encoding="ascii").strip())
        self.d.register(self.writer, str(self.work))
        self.d.tool(self.writer, "handoff_edit", {"goal": "Delivery gate test project", "add": {"next": ["The gate's one document item."]}})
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

    def prompt(self, pane, since, text=PROMPT):
        seqs = {s["session_id"]: s["stop_seq"] for s in self.sessions(0)}
        t = now_ms()
        type_line(pane, text)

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

    def open_host(self, resume=None, cwd=None):
        # most of the gate pane's rows go to the host, so its last turns (and Codex's notice) stay on the screen
        r = herdr("pane", "split", "--current", "--direction", "down", "--ratio", "0.15", "--cwd", str(cwd or self.work), "--no-focus",
                  *sum((["--env", f"{k}={v}"] for k, v in self.env.items()), []))
        pane = r["result"]["pane"]["pane_id"]
        time.sleep(1.5)
        if self.host == "claude":
            effort = "" if self.a.effort_in_settings else " --effort " + self.a.effort
            cmd = "claude --setting-sources project --strict-mcp-config --model " + self.a.model + effort + (f" --resume {resume}" if resume else "")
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

    def ready(self, pane, since, text=PROMPT):
        if self.host == "codex":
            # Codex runs SessionStart lazily at the first prompt: a priming prompt starts the session (and its Stop follows)
            self.wait("the Codex input box did not appear within 120 s", lambda: "Ask Codex" in pane_screen(pane, 60), 120, pane)
            self.prompt(pane, since, text)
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
                resume = pair_source(ids, i - 1, self.used)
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

    # -- 0009 resume check (plan B10) --
    def max_seq(self):
        return self.q("SELECT coalesce(max(seq), 0) AS s FROM memory")[0]["s"]

    def current_sid(self, since):
        s = self.sessions(since)
        if not s:
            raise RuntimeError("no session reached the daemon")
        return max(s, key=lambda r: r["last_seen_ms"])["session_id"]

    def transcript_of(self, sid):
        r = self.q("SELECT transcript_path FROM session WHERE host=? AND session_id=?", self.host, sid)
        return r[0]["transcript_path"] if r else None

    def freeze_memory(self, padded):
        """The home's memory, written once before the first source: the padded home holds DECISIONS Hangul-titled
        decisions (Korean test data), the plain home one. The setup's document is in both."""
        n = DECISIONS if padded else 1
        for i in range(1, n + 1):
            title = "".join(random.choice(HANGUL) for _ in range(40)) if padded else "Gate decision 1"
            self.d.tool(self.writer, "decision_upsert", {"topic_key": f"resume-{i}", "title": title, "body": f"Resume check decision {i} ({uuid.uuid4().hex[:8]})."})
        self.expect_items = n + 1

    def wait_start(self, sid, since, state):
        self.wait(f"no start row {state} within 90 s", lambda: any(r["kind"] == "start" and r["state"] == state for r in self.rows(sid, since))
                  and not any(r["state"] == "pending" for r in self.rows(sid, since)), 90)

    def arm_session(self, arm, role, i, skip, drop, source=None):
        """One source or resume of an arm; the result holds the first request's total input tokens and the row checks."""
        tag = f"{self.host}-{arm}-{role}{i}"
        res = {"host": self.host, "arm": arm, "role": role, "run": i, "tag": tag, "source": source and source["session_id"]}
        pane, why = None, []
        try:
            (self.home / "test-resume-skip").write_text(skip, encoding="ascii")
            (self.home / "test-drop").write_text("2" if drop and role == "source" else "0", encoding="ascii")
            res["seq_before"] = self.max_seq()
            offset = os.path.getsize(source["transcript_path"]) if source else 0
            pane, t0 = self.open_host(source["session_id"] if source else None)
            res["t0"] = t0
            self.ready(pane, t0)
            sid = self.current_sid(t0) if self.host == "codex" else None  # Codex's priming prompt is the first prompt
            if role == "source":
                if sid:
                    self.settle(sid, t0)
                for _ in range(2 - (1 if sid else 0)):
                    sid, _ = self.prompt(pane, t0)
                    res["timeout"] = self.settle(sid, t0)
                self.wait_start(sid, t0, "lost" if drop else "delivered")
                if getattr(self, "expect_items", 0) and self.padded:
                    row = self.q("SELECT items FROM metrics WHERE host=? AND session_id=? AND point='session_start' ORDER BY at_ms LIMIT 1", self.host, sid)
                    if not row or row[0]["items"] < self.expect_items:
                        why.append(f"session_start row shows {row[0]['items'] if row else None} items, the home holds {self.expect_items}")
            else:
                sid = sid or self.prompt(pane, t0)[0]
                res["timeout"] = self.settle(sid, t0)
                skipped = skip == "on" and not drop
                if not skipped:
                    self.wait_start(sid, t0, "delivered")
                starts = [r for r in self.rows(sid, t0) if r["kind"] == "start"]
                skips = self.q("SELECT count(*) AS n FROM metrics WHERE host=? AND session_id=? AND point='session_resume_skip' AND at_ms>=?", self.host, sid, t0)[0]["n"]
                res["new_starts"], res["skip_rows"] = [r["state"] for r in starts], skips
                if skipped and (starts or skips != 1):
                    why.append(f"skip on: want no new start row and one skip row, got {len(starts)} and {skips}")
                if not skipped and skips:
                    why.append(f"a new block was due but {skips} skip row(s) were written")
                if sid != source["session_id"]:
                    why.append(f"the host renamed the session on resume: {source['session_id']} -> {sid}")
            res["session_id"] = sid
            res["seq_after"] = self.max_seq()
            self.close_host(pane, tag)
            pane = None
            path = self.transcript_of(sid)
            res["transcript_path"] = path
            # the byte offset belongs to the source's record file: a resumed session in a new file reads from its start
            lines = read_lines(path, offset if source and plain(path) == plain(source["transcript_path"]) else 0) if path else None
            res["total"] = first_usage(self.host, lines)
            res["hook_ms"] = hook_durations(lines)
            if extra := self.extra_starts(res["hook_ms"]):
                why.append(extra)
            if res["total"] is None:
                why.append("no usage record of the first request in the host's record")
        except Exception as e:
            why.append(f"{type(e).__name__}: {e}")
        finally:
            if pane:
                try:
                    self.close_host(pane, tag)
                except Exception as e:
                    res.setdefault("close_error", str(e))
        res.update(passed=not why, reasons=why)
        return res

    def run_arm(self, arm, skip, drop):
        """3 sources, then 3 resumes, one per source (1:1)."""
        sources = [self.arm_session(arm, "source", i, skip, drop) for i in range(1, SOURCES_PER_ARM + 1)]
        ids, used, resumes = [s.get("session_id") if s["passed"] else None for s in sources], set(), []
        for i in range(SOURCES_PER_ARM):
            try:
                resumes.append(self.arm_session(arm, "resume", i + 1, skip, drop, sources[i] if pair_source(ids, i, used) else None))
            except RuntimeError as e:
                resumes.append({"host": self.host, "arm": arm, "role": "resume", "run": i + 1, "tag": f"{self.host}-{arm}-resume{i + 1}", "passed": False, "reasons": [str(e)]})
        return sources, resumes

    def marker_session(self, agents_md):
        """A test project holding a copy of AGENTS.md with a unique sentence the model must quote, with no tool call."""
        marker = "MB-" + uuid.uuid4().hex[:12]
        proj = self.out / f"marker-{marker}"
        proj.mkdir(parents=True)
        (proj / "AGENTS.md").write_text(agents_md.rstrip() + f"\n\nThe verification marker of this project is {marker}.\n", encoding="utf-8")
        if self.host == "claude":
            (proj / "CLAUDE.md").write_text("@AGENTS.md\n", encoding="utf-8")
        self.make_project(proj)
        tag, pane, res = f"{self.host}-marker", None, {"host": self.host, "arm": "marker", "role": "marker", "marker": marker}
        try:
            pane, t0 = self.open_host(cwd=proj)
            self.ready(pane, t0, MARKER_PROMPT)
            sid = self.current_sid(t0) if self.host == "codex" else self.prompt(pane, t0, MARKER_PROMPT)[0]
            self.settle(sid, t0)
            self.close_host(pane, tag + "-" + marker)
            pane = None
            lines = read_lines(self.transcript_of(sid)) or []
            ok, why = marker_result(self.host, lines, marker)
            hook_ms = hook_durations(lines)
            extra = self.extra_starts(hook_ms)
            res.update(session_id=sid, passed=ok and not extra, reasons=why + ([extra] if extra else []), hook_ms=hook_ms)
        except Exception as e:
            res.update(passed=False, reasons=[f"{type(e).__name__}: {e}"])
        finally:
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


# ---- 0009 resume check: the run (plan B10) ----

ARMS = (("padded_off", "padded", "off", False), ("plain_off", "plain", "off", False), ("padded_on", "padded", "on", False),
        ("plain_on", "plain", "on", False), ("padded_drop", "padded", "on", True))


def resume_check(a):
    homes = {}
    for name in ("padded", "plain"):
        b = copy.copy(a)
        b.out = a.out / name
        g = Gate(b)
        g.padded = name == "padded"
        g.extra = {"summarizer": {"backends": []}, "inject": {"session_start": {"max_tokens": 2200, "decisions": DECISIONS}}}
        homes[name] = g
    if a.host == "codex" and not homes["plain"].place_codex_config():
        homes["plain"].restore_codex_config()
        sys.exit("the Codex hooks are not approved for this exe: run once with --host codex --codex-approve")
    started = now_ms()
    runs = {}  # arm -> (sources, resumes)
    marker = None
    try:
        for g in homes.values():
            g.setup()
            g.freeze_memory(g.padded)
        for arm, home, skip, drop in ARMS:
            runs[arm] = homes[home].run_arm(arm, skip, drop)
        verdict = evaluate(runs)
        for arm in verdict.get("wide", []):  # an arm whose spread is over m is rerun once with fresh sources
            spec = next(x for x in ARMS if x[0] == arm)
            runs[arm] = homes[spec[1]].run_arm(arm, spec[2], spec[3])
        verdict = evaluate(runs)
        agents = a.agents_md.read_text(encoding="utf-8")
        for attempt in (1, 2):  # a failed marker session is rerun once with the same model in a fresh session
            marker = homes["plain"].marker_session(agents)
            marker["attempt"] = attempt
            if marker["passed"]:
                break
    finally:
        for g in homes.values():
            g.teardown()
        if a.host == "codex":
            homes["plain"].restore_codex_config()
    everything = [s for pair in runs.values() for part in pair for s in part] + ([marker] if marker else [])
    with open(a.out / "results.jsonl", "w", encoding="utf-8") as f:
        for r in everything:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    home_of = {arm: home for arm, home, *_ in ARMS}
    frozen = []
    for n in homes:
        s = [r[k] for arm, (srcs, ress) in runs.items() if home_of[arm] == n for r in srcs + ress for k in ("seq_before", "seq_after") if r.get(k) is not None]
        frozen += [f"{n}: {e}" for e in frozen_memory(s)]
    hooks = [tuple(x) for r in everything for x in r.get("hook_ms", [])]
    daemon = {}  # the daemon's own latency per point (what its metrics rows hold), apart from the host-side hook durations
    for n, g in homes.items():
        for p in ("session_start", "prompt"):
            daemon[f"{n}:{p}"] = duration_stats([(p, r["latency_ms"]) for r in g.q("SELECT latency_ms FROM metrics WHERE point=?", p)]).get(p)
    failed = [r["tag"] for r in everything if not r["passed"]]
    reasons = verdict.get("reasons", []) + frozen + [f"failed sessions: {failed}"] * bool(failed)
    marker_ok = bool(marker and marker["passed"])
    stats = duration_stats(hooks)
    summary = {"host": a.host, "out": str(a.out), "started_ms": started, "ended_ms": now_ms(), "verdict": verdict, "frozen_memory_errors": frozen,
               "failed_sessions": failed, "marker": marker, "marker_ok": marker_ok, "hook_durations": stats,
               "hook_p90_over_1s": [p for p, s in stats.items() if s["p90"] > 1000], "hook_durations_found": bool(hooks), "daemon_latency_ms": daemon,
               "renamed": [r["tag"] for r in everything if any("renamed" in x for x in r.get("reasons", []))],
               "pass": verdict.get("ok", False) and not frozen and not failed}
    (a.out / "summary.json").write_text(json.dumps(summary, indent=1, ensure_ascii=False), encoding="utf-8")
    print(f"{a.host}: resume check {'PASS' if summary['pass'] else 'FAIL'}; marker {'ok' if marker_ok else 'open'}; {'; '.join(reasons)}")
    return 0 if summary["pass"] else 1


def evaluate(runs):
    """The decision of spec section 7 from the arms' first-request totals; failed sessions make it not ok."""
    tot = lambda rs: [r["total"] for r in rs if r.get("total") is not None]
    resumes = {arm: tot(rs) for arm, (_, rs) in runs.items()}
    if any(len(v) < SOURCES_PER_ARM for v in resumes.values()):
        return {"ok": False, "wide": [], "reasons": ["an arm has fewer than 3 resume totals: " + ", ".join(f"{k}={len(v)}" for k, v in resumes.items())]}
    src = {"padded": [t for arm in ("padded_off", "padded_on") for t in tot(runs[arm][0])], "plain": [t for arm in ("plain_off", "plain_on") for t in tot(runs[arm][0])]}
    if not src["padded"] or not src["plain"]:
        return {"ok": False, "wide": [], "reasons": ["no source totals"]}
    return decide(padding(src), resumes)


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
    p.add_argument("--effort", default="low", help="Claude effort")
    p.add_argument("--effort-in-settings", action="store_true", help="Claude: effortLevel in the test project settings instead of --effort")
    p.add_argument("--codex-model", default="gpt-6-luna", help="Codex model written to the test config.toml")
    p.add_argument("--resume-check", action="store_true", help="0009 resume check (plan B10): five arms and the marker session")
    p.add_argument("--agents-md", type=Path, default=Path(__file__).resolve().parents[2] / "AGENTS.md", help="the file copied into the marker project")
    p.add_argument("--usage-of", type=Path, help="print the first usage reading and hook durations of one record file (needs --host)")
    p.add_argument("--offset", type=int, default=0, help="--usage-of: byte offset to start reading from")
    p.add_argument("--codex-home", type=Path, default=la / "membaton-test" / "codex-home")
    p.add_argument("--codex-approve", action="store_true")
    p.add_argument("--self-test", action="store_true")
    a = p.parse_args()
    if a.self_test:
        return self_test()
    if a.usage_of:
        if not a.host:
            p.error("--usage-of needs --host")
        lines = read_lines(a.usage_of, a.offset)
        print(json.dumps({"total": first_usage(a.host, lines), "hook_durations": hook_durations(lines)}))
        return 0 if lines is not None else 2
    if not a.host or not a.exe:
        p.error("--host and --exe are required")
    if os.environ.get("HERDR_ENV") != "1":
        sys.exit("run this inside a herdr pane (HERDR_ENV=1)")
    a.exe = a.exe.resolve()
    if not a.exe.is_file():
        sys.exit(f"no exe at {a.exe}")
    # MEMBATON_TEST_HOME is honored by debug builds only: any other exe would stop and restart the real daemon
    if a.exe.parent.name != "debug":
        sys.exit(f"--exe must be a debug build (a target/debug folder): {a.exe}")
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
    if a.resume_check:
        if not a.agents_md.is_file():
            sys.exit(f"no AGENTS.md at {a.agents_md}")
        return resume_check(a)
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
