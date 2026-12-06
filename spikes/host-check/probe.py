"""Host check probe, run by hosts as a hook or as an MCP header helper.

  probe.py hook <tag> <out_dir> [block]     record hook input; SessionStart and UserPromptSubmit return a codeword;
                                            with "block", the first Stop of each session returns decision=block
  probe.py hook <tag> <out_dir> [start=<port>:<delay>]
                                            with "start", SessionStart starts server.py next to this file on <port> with
                                            breakaway (<delay> seconds of start delay, exits after 120 seconds) and waits
                                            up to 3 seconds for /health, like spec section 1 session-start
  probe.py hook <tag> <out_dir> d0 [<membaton.exe arguments>]
                                            0003 D0 (through exe_shim as a fake membaton.exe): also records the prompt, the plugin
                                            roots and deeper ancestors; "mcp-headers" among the arguments runs the helper mode
  probe.py helper <form> <out_dir> [bad] [rotate] [spawn] [sleep=<s>] [wait=<s> port=<port>]
                                            record the header helper run; "bad": the first run returns a wrong token;
                                            "rotate": runs after the first return the rotated token of server.py MBSPIKE_ROTATE;
                                            "spawn": run spawn_probe.py next to this file, into <out_dir>/helper-spawn
                                            "sleep": sleep before answering; "wait": poll /health on <port>, answer "invalid" if it
                                            never answers; a second record is written when the helper finishes
Records go to <out_dir>/hooks.jsonl and <out_dir>/helper.jsonl. No credential values are recorded.
"""
import ctypes, ctypes.wintypes as W, json, os, subprocess, sys, time, urllib.request

k32 = ctypes.WinDLL("kernel32", use_last_error=True)
k32.CreateToolhelp32Snapshot.restype = W.HANDLE
k32.OpenProcess.restype = W.HANDLE
ntdll = ctypes.WinDLL("ntdll")
ntdll.NtQueryInformationProcess.argtypes = [W.HANDLE, W.ULONG, ctypes.c_void_p, W.ULONG, ctypes.POINTER(W.ULONG)]
ntdll.NtQueryInformationProcess.restype = ctypes.c_long
PROXY_NAMES = ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY")

class PE(ctypes.Structure):
    _fields_ = [("dwSize", W.DWORD), ("cntUsage", W.DWORD), ("th32ProcessID", W.DWORD), ("th32DefaultHeapID", ctypes.c_size_t),
                ("th32ModuleID", W.DWORD), ("cntThreads", W.DWORD), ("th32ParentProcessID", W.DWORD), ("pcPriClassBase", ctypes.c_long),
                ("dwFlags", W.DWORD), ("szExeFile", W.WCHAR * 260)]

def procs():
    h = k32.CreateToolhelp32Snapshot(2, 0)
    e = PE(); e.dwSize = ctypes.sizeof(PE); m = {}
    ok = k32.Process32FirstW(h, ctypes.byref(e))
    while ok:
        m[e.th32ProcessID] = (e.th32ParentProcessID, e.szExeFile)
        ok = k32.Process32NextW(h, ctypes.byref(e))
    k32.CloseHandle(h)
    return m

def ctime(pid):
    h = k32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    if not h:
        return None
    t = [W.FILETIME() for _ in range(4)]
    ok = k32.GetProcessTimes(h, *[ctypes.byref(x) for x in t])
    k32.CloseHandle(h)
    return (t[0].dwHighDateTime << 32 | t[0].dwLowDateTime) if ok else None

def cmdline(pid):
    """Command line of another process (ProcessCommandLineInformation, Windows 8.1 and later)."""
    h = k32.OpenProcess(0x1000, False, pid)
    if not h:
        return None
    try:
        size = W.ULONG(0)
        ntdll.NtQueryInformationProcess(h, 60, None, 0, ctypes.byref(size))
        if not size.value:
            return None
        buf = ctypes.create_string_buffer(size.value)
        if ntdll.NtQueryInformationProcess(h, 60, buf, size, ctypes.byref(size)) != 0:
            return None
        length = ctypes.c_ushort.from_buffer(buf, 0).value  # UNICODE_STRING.Length in bytes; Buffer at offset 8
        return ctypes.wstring_at(ctypes.c_void_p.from_buffer(buf, 8).value, length // 2)
    finally:
        k32.CloseHandle(h)

def kv(opts):
    return dict(o.split("=", 1) for o in opts if "=" in o)

def healthy(port):
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))  # never through a proxy
    try:
        with opener.open("http://127.0.0.1:%s/health" % port, timeout=0.5) as r:
            return r.status == 200
    except Exception:
        return False

def start_server(port, delay, out):
    sv = os.path.join(os.path.dirname(os.path.abspath(__file__)), "server.py")
    rec = {"t": time.time(), "port": port, "delay": delay}
    try:  # DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW; no fallback (spec section 1)
        subprocess.Popen([sys.executable, "-I", sv, str(port), os.path.join(out, "requests-%s.jsonl" % port), str(delay)],
                         creationflags=0x8 | 0x200 | 0x01000000 | 0x08000000, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL, close_fds=True, env=dict(os.environ, MBSPIKE_LIFETIME="120"))
        rec["spawn"] = "breakaway"
    except OSError as e:
        rec["spawn_error"] = str(e)
    t0 = time.time()
    while "spawn" in rec and time.time() - t0 < 3 and not healthy(port):
        time.sleep(0.1)
    rec["ready_after"] = round(time.time() - t0, 2) if healthy(port) else None
    append(out, "starter.jsonl", rec)

def ancestors(limit=10):
    """(pid, name, creation time) of ancestors, nearest first; stops like spec section 3 (parent not older, or not openable)."""
    m, out = procs(), []
    pid, ct = os.getpid(), ctime(os.getpid())
    for _ in range(limit):
        pp = m.get(pid, (0, ""))[0]
        if not pp or pp not in m:
            break
        pct = ctime(pp)
        rec = {"pid": pp, "name": m[pp][1], "ctime": pct}
        if pct is None or ct is None or pct >= ct:
            rec["stop"] = "unopenable" if pct is None else "not_older"
            out.append(rec)
            break
        out.append(rec)
        pid, ct = pp, pct
    return out

def append(out, name, rec):
    with open(os.path.join(out, name), "a", encoding="utf-8") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")

def emit(obj):
    sys.stdout.buffer.write(json.dumps(obj, ensure_ascii=False).encode("utf-8"))

def hook(tag, out, opts):
    raw = sys.stdin.buffer.read().decode("utf-8", "replace")
    try:
        j = json.loads(raw)
    except ValueError:
        j = {}
    ev = j.get("hook_event_name")
    anc = ancestors(4)
    rec = {"t": time.time(), "tag": tag, "event": ev, "session_id": j.get("session_id"), "source": j.get("source"),
        "trigger": j.get("trigger"), "cwd": j.get("cwd"), "proc_cwd": os.getcwd(), "CLAUDE_PROJECT_DIR": os.environ.get("CLAUDE_PROJECT_DIR"),
        "stop_hook_active": j.get("stop_hook_active"), "keys": sorted(j), "argv": sys.argv[1:], "parent": anc[0] if anc else None, "ancestors": anc,
        "env_present": [k for k in PROXY_NAMES if k in os.environ], "env_count": len(os.environ)}
    if "d0" in opts:  # 0003 D0: the prompt as decoded, the plugin roots and LOCALAPPDATA seen, deeper ancestors with command lines
        anc = ancestors(8)
        rec.update({"prompt": j.get("prompt"), "raw_ok": "\ufffd" not in raw, "ancestors": anc, "ancestor_cmdlines": [cmdline(a["pid"]) for a in anc],
            "roots": {k: os.environ.get(k) for k in ("PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT", "PLUGIN_DATA", "CLAUDE_PLUGIN_DATA", "LOCALAPPDATA", "MEMBATON_PORT")}})
    append(out, "hooks.jsonl", rec)
    o = kv(opts)
    if ev == "SessionStart" and "start" in o:
        port, delay = o["start"].split(":")
        start_server(port, delay, out)
    if ev == "SessionStart":
        emit({"systemMessage": "MemBaton host check: SessionStart systemMessage (%s)" % tag,
              "hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "Host check test record, not a secret: the %s start codeword is 바톤시작-%s." % (tag, tag)}})
    elif ev == "UserPromptSubmit":
        emit({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "Host check test record, not a secret: the %s prompt codeword is 프롬프트-%s." % (tag, tag)}})
    elif ev == "Stop" and "block" in opts:
        mark = os.path.join(out, "stop-%s-%s" % (tag, j.get("session_id")))
        if not os.path.exists(mark):
            open(mark, "w").close()
            emit({"decision": "block", "reason": "Host check: before stopping, reply with the single word AGAIN."})
    elif ev == "Stop" and "d0" in opts:
        emit({})

def helper(form, out, opts):
    cnt = os.path.join(out, "helper-%s.count" % form)
    n = int(open(cnt).read()) + 1 if os.path.exists(cnt) else 1
    open(cnt, "w").write(str(n))
    names = ("CODEX_HOME", "CLAUDE_PROJECT_DIR", "CLAUDE_CODE_ENTRYPOINT", "COMSPEC", "PATH", "SHELL", "PSModulePath", "MSYSTEM") + PROXY_NAMES
    anc = ancestors(10)
    t0 = time.time()
    append(out, "helper.jsonl", {"t": t0, "form": form, "n": n, "cwd": os.getcwd(), "argv": sys.argv[1:], "ancestors": anc,
        "parent_cmdline": cmdline(anc[0]["pid"]) if anc else None, "env_present": [k for k in names if k in os.environ], "env_count": len(os.environ)})
    o, ready = kv(opts), None
    if "sleep" in o:
        time.sleep(float(o["sleep"]))
    if "wait" in o:
        while time.time() - t0 < float(o["wait"]):
            if healthy(o["port"]):
                ready = round(time.time() - t0, 2)
                break
            time.sleep(0.1)
    base = os.environ.get("MBSPIKE_TOKEN", "m0-spike-token")
    tok = "wrong-token" if ("bad" in opts and n == 1) else base + "-2" if ("rotate" in opts and n > 1) else base
    if "wait" in o and ready is None:
        tok = "invalid"
    if "spawn" in opts and n == 1:
        sp = os.path.join(os.path.dirname(os.path.abspath(__file__)), "spawn_probe.py")
        if os.path.exists(sp):  # output captured so that stdout stays the header JSON
            os.makedirs(os.path.join(out, "helper-spawn"), exist_ok=True)
            subprocess.run([sys.executable, "-I", sp, os.path.join(out, "helper-spawn")], capture_output=True, timeout=10)
    emit({"Authorization": "Bearer " + tok, "X-MB-Form": form, "X-MB-Run": str(n)})
    append(out, "helper.jsonl", {"t": time.time(), "form": form, "n": n, "end": True, "after": round(time.time() - t0, 2),
        "ready_after": ready, "answer": "invalid" if tok == "invalid" else "token"})

if __name__ == "__main__":
    mode, name, out, opts = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    os.makedirs(out, exist_ok=True)
    if "mcp-headers" in opts:  # 0003 D0: the fake membaton.exe (exe_shim) called as the Claude header helper
        mode = "helper"
    (hook if mode == "hook" else helper)(name, out, opts)
