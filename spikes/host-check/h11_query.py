"""0011 H11: read-only ids, states and counts from a test home's membaton.db (no memory text).
Usage: python -I h11_query.py <db> [title <id>]; 'title' prints one row's title only, for an in-memory comparison."""
import json, sqlite3, sys
from pathlib import Path

db = sqlite3.connect(Path(sys.argv[1]).resolve().as_uri() + "?mode=ro", uri=True)
if len(sys.argv) > 2 and sys.argv[2] == "title":
    print(db.execute("SELECT title FROM memory WHERE id=?", (int(sys.argv[3]),)).fetchone()[0])
    sys.exit(0)

def rows(sql):
    cur = db.execute(sql)
    names = [d[0] for d in cur.description]
    return [dict(zip(names, r)) for r in cur.fetchall()]

print(json.dumps({
    "memory": rows("SELECT id, seq, kind, state, forgotten_from, forget_root_id, host, session_id, worktree_id FROM memory ORDER BY id"),
    "sources": rows("SELECT memory_id, source_id FROM memory_source ORDER BY memory_id, source_id"),
    "delivery": rows("SELECT session_id, kind, source, attempt, state, memory_id FROM delivery ORDER BY served_ms"),
    "summary_log": rows("SELECT session_id, backend, outcome FROM summary_log ORDER BY at_ms"),
    "metrics": rows("SELECT point, latency_ms FROM metrics WHERE point IN ('session_start', 'prompt', 'session_resume_skip')"),
    "sessions": rows("SELECT session_id, pending_ms IS NOT NULL AS pending, turn_open, fails FROM session"),
}))
