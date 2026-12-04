"""M0 spike: minimal Streamable HTTP MCP server (stdlib only). Logs every request for host-contract checks."""
import json, os, sys, threading, time
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler

PORT = int(sys.argv[1])
LOG = sys.argv[2]
DELAY = float(sys.argv[3]) if len(sys.argv) > 3 else 0.0
LIFETIME = float(os.environ.get("MBSPIKE_LIFETIME", "0"))  # seconds; the server exits by itself
TOKEN = os.environ.get("MBSPIKE_TOKEN", "m0-spike-token")
TOK = [TOKEN]
# MBSPIKE_ROTATE=1: after the first successful tools/call only TOKEN + "-2" is accepted (an expiring credential mid-session).
ROTATE = os.environ.get("MBSPIKE_ROTATE") == "1"
SUPPORTED = ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"]
stops = {}
STATEFUL = os.environ.get("MBSPIKE_STATEFUL") == "1"
sessions = set()

def obj_schema(*names):
    return {"type": "object", "properties": {n: {} for n in names}}

TOOLS = [
    {"name": "ping", "description": "M0 spike: returns a marker string.", "inputSchema": {"type": "object", "properties": {}}},
    {"name": "crash", "description": "M0 spike: the server exits right after answering.", "inputSchema": {"type": "object", "properties": {}}},
    {"name": "hook_start", "description": "Internal hook endpoint. Do not call.", "inputSchema": obj_schema("session_id", "cwd")},
    {"name": "hook_prompt", "description": "Internal hook endpoint. Do not call.", "inputSchema": obj_schema("session_id", "cwd", "turn_id")},
    {"name": "hook_stop", "description": "Internal hook endpoint. Do not call.", "inputSchema": obj_schema("session_id", "stop_hook_active")},
]

def log(rec):
    with open(LOG, "a", encoding="utf-8") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")

def call(name, args):
    if name == "ping":
        return "MBM0-PING-핑-4821"
    if name == "crash":
        return "crashing now"
    if name == "hook_start":
        return json.dumps({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "MBM0 test record (not secret): the session codeword is 바톤시작-1193. If asked for the session codeword, answer with it."}}, ensure_ascii=False)
    if name == "hook_prompt":
        return json.dumps({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "MBM0 test record (not secret): the prompt codeword is 프롬프트-7342. If asked for the prompt codeword, answer with it."}}, ensure_ascii=False)
    if name == "hook_stop":
        sid = str(args.get("session_id"))
        if sid not in stops and str(args.get("stop_hook_active")).lower() not in ("true", "1"):
            stops[sid] = 1
            return json.dumps({"decision": "block", "reason": "MBM0-STOP: before finishing, reply with exactly STOPCHECK-OK."})
        return "{}"
    return "unknown tool"

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _send(self, code, obj=None, extra=None):
        body = b"" if obj is None else json.dumps(obj, ensure_ascii=False).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/health":
            return self._send(200, {"ok": True})
        log({"t": time.time(), "method": "GET", "path": self.path})
        self._send(405, {"error": "no sse stream"})

    def do_DELETE(self):
        self._send(200, {})

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        headers = {k: v for k, v in self.headers.items() if k.lower() != "authorization"}
        a = self.headers.get("Authorization")
        auth_ok = a == "Bearer " + TOK[0]
        auth_kind = "missing" if a is None else "ok" if auth_ok else "empty" if a.strip() in ("", "Bearer") else "placeholder" if "$" in a else "other"
        try:
            msg = json.loads(raw)
        except Exception:
            msg = None
        log({"t": time.time(), "path": self.path, "headers": headers, "auth_ok": auth_ok, "auth_kind": auth_kind, "msg": msg})
        if not auth_ok:
            return self._send(401, {"error": "unauthorized"})
        if self.path.startswith("/hook/"):
            body = msg if isinstance(msg, dict) else {}
            if self.path.endswith("/prompt"):
                return self._send(200, {"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "MBM0 test record (not secret): the http prompt codeword is 에이치-6060. If asked for the http prompt codeword, answer with it."}})
            if self.path.endswith("/stop"):
                return self._send(200, json.loads(call("hook_stop", body)))
            return self._send(404, {})
        if not isinstance(msg, dict):
            return self._send(400, {"error": "expected one JSON-RPC object"})
        mid, method = msg.get("id"), msg.get("method")
        if mid is None:
            return self._send(202)
        params = msg.get("params") or {}
        if ROTATE and method == "tools/call" and TOK[0] == TOKEN:
            TOK[0] = TOKEN + "-2"
        sid = self.headers.get("Mcp-Session-Id")
        if STATEFUL and method != "initialize" and sid not in sessions:
            return self._send(404, {"error": "unknown session"})
        extra = {}
        if method == "initialize":
            pv = params.get("protocolVersion")
            res = {"protocolVersion": pv if pv in SUPPORTED else SUPPORTED[1], "capabilities": {"tools": {}},
                   "serverInfo": {"name": "mbspike", "version": "0.0.1"}, "instructions": "M0 spike server."}
            if STATEFUL:
                new_sid = os.urandom(8).hex()
                sessions.add(new_sid)
                extra["Mcp-Session-Id"] = new_sid
        elif method == "tools/list":
            res = {"tools": TOOLS}
        elif method == "tools/call":
            res = {"content": [{"type": "text", "text": call(params.get("name"), params.get("arguments") or {})}]}
        elif method == "ping":
            res = {}
        else:
            return self._send(200, {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "method not found"}})
        self._send(200, {"jsonrpc": "2.0", "id": mid, "result": res}, extra)
        if method == "tools/call" and params.get("name") == "crash":
            threading.Timer(0.3, lambda: os._exit(0)).start()

if __name__ == "__main__":
    if LIFETIME:
        threading.Timer(LIFETIME, lambda: os._exit(0)).start()
    if DELAY:
        time.sleep(DELAY)
    ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
