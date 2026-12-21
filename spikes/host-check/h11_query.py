"""H11: read-only ids, states and counts from a test home's membaton.db (no memory or document text).
Usage: python -I h11_query.py <db>"""
import json, sqlite3, sys
from pathlib import Path

db = sqlite3.connect(Path(sys.argv[1]).resolve().as_uri() + "?mode=ro", uri=True)


def rows(sql):
    cur = db.execute(sql)
    names = [d[0] for d in cur.description]
    return [dict(zip(names, r)) for r in cur.fetchall()]


print(json.dumps({
    "handoff": rows("SELECT h.worktree_id, h.revision, length(h.goal) AS goal_chars, (SELECT count(*) FROM handoff_item i WHERE i.worktree_id = h.worktree_id) AS items FROM handoff h ORDER BY h.worktree_id"),
    "delivery": rows("SELECT session_id, kind, source, attempt, state, doc_rev FROM delivery ORDER BY served_ms"),
    "summary_log": rows("SELECT session_id, backend, outcome FROM summary_log ORDER BY at_ms"),
    "metrics": rows("SELECT point, latency_ms FROM metrics WHERE point IN ('session_start', 'prompt', 'session_resume_skip')"),
    "sessions": rows("SELECT session_id, pending_ms IS NOT NULL AS pending, turn_open, fails, doc_seen, doc_served, doc_owed FROM session"),
}))
