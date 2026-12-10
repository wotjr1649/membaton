"""0013 flag spike: a 2025-only stdio MCP server. Usage: python -I mcp2025.py <log.jsonl>
initialize answers 2025-06-18; one tool, ping2025, answers "pong-2025"; every other request, server/discover included,
gets -32601. Logs each message's method, id and protocol versions (no content)."""
import json, sys, time

LOG = sys.argv[1]


def out(m):
    sys.stdout.write(json.dumps(m) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    m = json.loads(line)
    method, i = m.get("method"), m.get("id")
    p = m.get("params") if isinstance(m.get("params"), dict) else {}
    meta = p.get("_meta") if isinstance(p.get("_meta"), dict) else {}
    answer = None
    if i is not None:
        if method == "initialize":
            answer = {"result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                                 "serverInfo": {"name": "old2025", "version": "0.0.1"}}}
        elif method == "tools/list":
            answer = {"result": {"tools": [{"name": "ping2025", "description": "Returns pong-2025.",
                                            "inputSchema": {"type": "object", "properties": {}}}]}}
        elif method == "tools/call" and p.get("name") == "ping2025":
            answer = {"result": {"content": [{"type": "text", "text": "pong-2025"}], "isError": False}}
        elif method == "ping":
            answer = {"result": {}}
        else:
            answer = {"error": {"code": -32601, "message": "Method not found"}}
        out({"jsonrpc": "2.0", "id": i, **answer})
    with open(LOG, "a", encoding="utf-8") as f:
        f.write(json.dumps({"t": round(time.time(), 3), "id": i, "method": method,
                            "params_protocolVersion": p.get("protocolVersion"),
                            "meta_protocolVersion": meta.get("io.modelcontextprotocol/protocolVersion"),
                            "answered": None if answer is None else ("error" if "error" in answer else "result")}) + "\n")
