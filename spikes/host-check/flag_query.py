"""0013 flag spike: read-only ids and counts from a test daemon's database. Usage: python -I flag_query.py <membaton.db>
Prints the sessions (host, session_id), the mcp:* metrics rows (host, session_id, point, items) and the mcp_era_* meta values
("<version> <ms>", 0013 spec section 5)."""
import json, sqlite3, sys
from pathlib import Path

c = sqlite3.connect(Path(sys.argv[1]).as_uri() + "?mode=ro", uri=True)
print(json.dumps({
    "sessions": [dict(zip(("host", "session_id"), r)) for r in c.execute("SELECT host, session_id FROM session ORDER BY started_ms")],
    "mcp_metrics": [dict(zip(("host", "session_id", "point", "items"), r))
                    for r in c.execute("SELECT host, session_id, point, items FROM metrics WHERE point LIKE 'mcp:%' ORDER BY at_ms")],
    "mcp_era": dict(c.execute("SELECT k, v FROM meta WHERE k IN ('mcp_era_claude', 'mcp_era_codex') ORDER BY k")),
}))
