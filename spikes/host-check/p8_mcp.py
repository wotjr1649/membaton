"""0012 P8: one MCP tool call through the debug build's relay, as Codex's plugin entry would make it (mcp-relay --host codex
--home <test home>; Codex binds by _meta.sessionId). Usage: python -I p8_mcp.py <membaton.exe> <home> <session id> <tool> [key=value ...]
(digits become integers, except confirm: a token stays a string). Prints
{"error": bool, "result": ...} with every "title" and "preview" field dropped (ids, states, counts only)."""
import json, subprocess, sys

exe, home, sid, tool = sys.argv[1:5]
args = {k: int(v) if k != "confirm" and v.isdigit() else v for k, v in (a.split("=", 1) for a in sys.argv[5:])}

def strip(v):
    if isinstance(v, dict):
        return {k: strip(x) for k, x in v.items() if k not in ("title", "preview")}
    return [strip(x) for x in v] if isinstance(v, list) else v

p = subprocess.Popen([exe, "mcp-relay", "--host", "codex", "--home", home], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.DEVNULL, text=True, encoding="utf-8")
def send(m):
    p.stdin.write(json.dumps(m) + "\n")
    p.stdin.flush()
def answer(i):
    while True:
        m = json.loads(p.stdout.readline())
        if m.get("id") == i:
            return m
send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {},
      "clientInfo": {"name": "p8-check", "version": "1"}}})
answer(1)
send({"jsonrpc": "2.0", "method": "notifications/initialized"})
send({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": args, "_meta": {"sessionId": sid}}})
r = answer(2)
p.stdin.close()
p.wait(10)
if "error" in r:
    print(json.dumps({"error": True, "result": str(r["error"].get("code"))}))
else:
    text = r["result"]["content"][0]["text"]
    try:
        out = strip(json.loads(text))
    except ValueError:
        out = text[:120]  # a tool error's fixed message
    print(json.dumps({"error": bool(r["result"].get("isError")), "result": out}))
