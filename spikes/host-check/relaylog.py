"""0013 flag spike: a logging pipe in front of a stdio MCP server. Usage: python -I relaylog.py <log.jsonl> <command...>
Writes one record per JSON-RPC line in each direction: method, id, protocol versions, _meta keys and sessionId, tool names,
result keys, counts and error codes. No arguments, results or other content are logged."""
import json, subprocess, sys, threading, time

LOG, CMD = sys.argv[1], sys.argv[2:]
lock = threading.Lock()


def note(direction, line):
    try:
        m = json.loads(line)
    except ValueError:
        rec = {"unparsed": True}
    else:
        p = m.get("params") if isinstance(m.get("params"), dict) else {}
        r = m.get("result") if isinstance(m.get("result"), dict) else {}
        meta = p.get("_meta") if isinstance(p.get("_meta"), dict) else {}
        rec = {"id": m.get("id"), "method": m.get("method"), "params_keys": sorted(p),
               "params_protocolVersion": p.get("protocolVersion"),
               "meta_keys": sorted(meta), "meta_protocolVersion": meta.get("io.modelcontextprotocol/protocolVersion"),
               "meta_sessionId": meta.get("sessionId"),
               "tool": p.get("name") if m.get("method") == "tools/call" else None,
               "result_keys": sorted(r), "result_protocolVersion": r.get("protocolVersion"),
               "supportedVersions": r.get("supportedVersions"),
               "tools": [t.get("name") for t in r["tools"]] if isinstance(r.get("tools"), list) else None,
               "isError": r.get("isError"), "error": (m.get("error") or {}).get("code") if isinstance(m.get("error"), dict) else None}
        rec = {k: v for k, v in rec.items() if v not in (None, [])}
    with lock, open(LOG, "a", encoding="utf-8") as f:
        f.write(json.dumps({"t": round(time.time(), 3), "dir": direction, **rec}) + "\n")


child = subprocess.Popen(CMD, stdin=subprocess.PIPE, stdout=subprocess.PIPE)


def pump_out():
    for line in child.stdout:
        note("out", line)
        sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()


t = threading.Thread(target=pump_out, daemon=True)
t.start()
for line in sys.stdin.buffer:
    note("in", line)
    child.stdin.write(line)
    child.stdin.flush()
child.stdin.close()
child.wait(10)
t.join(5)
