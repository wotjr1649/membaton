"""0012 P8 (kept for legacy rows, 0028): read-only ids, states and counts from a test home's membaton.db, schema 4 or later (no memory or document text).
Usage: python -I p8_query.py <db> [desc <id>]; 'desc' prints the recursive descendants of one row (spec 3's query)."""
import json, sqlite3, sys
from pathlib import Path

db = sqlite3.connect(Path(sys.argv[1]).resolve().as_uri() + "?mode=ro", uri=True)
if len(sys.argv) > 2 and sys.argv[2] == "desc":
    q = ("WITH RECURSIVE down(id) AS (SELECT memory_id FROM memory_source WHERE source_id = ?1 "
         "UNION SELECT s.memory_id FROM memory_source s JOIN down ON s.source_id = down.id) SELECT id FROM down ORDER BY id")
    print(json.dumps([r[0] for r in db.execute(q, (int(sys.argv[3]),))]))
    sys.exit(0)

def cols(t):
    return {r[1] for r in db.execute(f"PRAGMA table_info({t})")}

def rows(sql):
    cur = db.execute(sql)
    names = [d[0] for d in cur.description]
    return [dict(zip(names, r)) for r in cur.fetchall()]

retired = "retired_ms IS NOT NULL" if "retired_ms" in cols("memory") else "NULL"
entries_of = "i.work_id = h.id" if "work_id" in cols("handoff_item") else "i.worktree_id = h.worktree_id"  # by work since schema 16
meta = dict(db.execute("SELECT k, v FROM meta WHERE k IN ('schema_version', 'next_seq')").fetchall())
has_doc = "handoff" in {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
print(json.dumps({
    "schema_version": meta.get("schema_version"),
    "next_seq": meta.get("next_seq"),
    "memory": rows("SELECT id, seq, kind, state, forgotten_from, forget_root_id, " + retired + " AS retired, host, session_id FROM memory ORDER BY id"),
    "sources": rows("SELECT memory_id, source_id, source_topic IS NOT NULL AS anchor FROM memory_source ORDER BY memory_id, source_id"),
    "documents": (rows("SELECT h.worktree_id, h.revision, length(h.goal) AS goal_chars, (SELECT count(*) FROM handoff_item i WHERE " + entries_of + ") AS items "
                       "FROM handoff h ORDER BY h.worktree_id") if has_doc else []),
    "summary_log": rows("SELECT session_id, outcome FROM summary_log ORDER BY at_ms"),
    "tombstones": db.execute("SELECT count(*) FROM tombstone").fetchone()[0],
}))
