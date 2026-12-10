"""0013 era spike: a stdio MCP server of one protocol era. Usage: python -I mcpstub.py <legacy|modern>
legacy: server/discover gets -32601, initialize answers 2025-11-25. modern: server/discover answers 2026-07-28 only,
initialize gets -32601. One tool, ping_era, answers "pong-<mode>". Logging is relaylog.py's job."""
import json, sys

MODE = sys.argv[1]
assert MODE in ("legacy", "modern"), MODE
MODERN = MODE == "modern"
DONE = {"resultType": "complete"} if MODERN else {}  # 2026-07-28 result fields, shaped as rmcp shapes them
TOOL = {"name": "ping_era", "description": "Returns pong-" + MODE + ".", "inputSchema": {"type": "object", "properties": {}}}
INFO = {"name": "era-" + MODE, "version": "0.0.1"}

for line in sys.stdin:
    m = json.loads(line)
    method, i = m.get("method"), m.get("id")
    if i is None:
        continue  # notifications
    p = m.get("params") if isinstance(m.get("params"), dict) else {}
    r = None
    if method == "server/discover" and MODERN:
        r = {"_meta": {"io.modelcontextprotocol/serverInfo": INFO}, "capabilities": {"tools": {}}, "supportedVersions": ["2026-07-28"],
             "cacheScope": "private", "ttlMs": 0, **DONE}
    elif method == "initialize" and not MODERN:
        r = {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}}, "serverInfo": INFO}
    elif method == "tools/list":
        r = {"tools": [TOOL], **({"cacheScope": "public", "ttlMs": 0} if MODERN else {}), **DONE}
    elif method == "tools/call" and p.get("name") == "ping_era":
        r = {"content": [{"type": "text", "text": "pong-" + MODE}], "isError": False, **DONE}
    elif method == "ping":
        r = {}
    msg = {"jsonrpc": "2.0", "id": i, "result": r} if r is not None else {"jsonrpc": "2.0", "id": i, "error": {"code": -32601, "message": "Method not found"}}
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()
