"""U119 design examples with the one-way session control of U120.

Replay already classified requests against synthetic IDs. Never open host files.
"""
import sqlite3
import unittest
from contextlib import closing
from dataclasses import dataclass, replace


@dataclass(frozen=True)
class Item:
    seq: int
    task: str
    subject: str
    source: str
    project: str = "p"
    tree: str = "w"
    deleted: bool = False
    verified: bool = True


def select(items, action, *, task=None, subject=None, excluded=False, limit=2):
    """Return the proposed behavior, ordered evidence IDs and further visible count."""
    if excluded:
        return "off", [], 0
    if action == "new":
        return "new", [], 0
    visible = sorted((x for x in items if x.project == "p" and x.tree == "w"
                      and not x.deleted and x.verified and x.source), key=lambda x: x.seq)
    if task is None:
        matches = {x.task for x in visible if subject is None or x.subject == subject}
        if len(matches) > 1:
            return "ask", [], 0
        task = next(iter(matches), None)
    evidence = [x.seq for x in visible if x.task == task]
    if not evidence:
        return "unavailable", [], 0
    if action == "resume":
        return "continue", evidence[-1:], 0
    if action == "analyze":
        return "read-only", evidence[:limit], max(0, len(evidence) - limit)
    return "ask", [], 0


def replay(events, *, excluded=False):
    """Replay one session. Preserve prior commits and cancel unsummarized work."""
    visible, queue = [], []
    for event in events:
        if event == "off":
            queue.clear()
            excluded = True
        elif event == "on":
            continue
        elif event == "summarize":
            if not excluded:
                visible.extend(queue)
                queue.clear()
        elif not excluded:
            queue.append(event)
    return visible, excluded


class Intent(unittest.TestCase):
    a = Item(1, "A", "CacheKey", "session1")
    b = Item(2, "B", "CacheKey", "session2")
    rows = [a, b, replace(a, seq=3, source="correction"), replace(b, seq=4)]

    def test_new_parallel_and_explicit_resume(self):
        # 새 작업 / 이어서 / A를 계속
        self.assertEqual(select(self.rows, "new"), ("new", [], 0))
        self.assertEqual(select(self.rows, "resume"), ("ask", [], 0))
        self.assertEqual(select(self.rows, "resume", task="A"), ("continue", [3], 0))
        self.assertEqual(select(self.rows, "resume", task="missing"), ("unavailable", [], 0))

    def test_corrected_current_state_and_history_are_distinct(self):
        # 이전 세션을 분석만 해 / 정정한 내용으로 이어서
        rows = self.rows + [replace(self.a, seq=5, source="failed-attempt")]
        self.assertEqual(select(rows[::-1], "analyze", task="A"), ("read-only", [1, 3], 1))
        self.assertEqual(select(self.rows, "resume", task="A"), ("continue", [3], 0))

    def test_filter_before_ranking_and_counting(self):
        # CacheKey를 찾아줘. The existing tokenizer supplies the identifier.
        hidden = [replace(self.b, project="q"), replace(self.b, tree="other"),
                  replace(self.b, deleted=True), replace(self.b, verified=False),
                  replace(self.b, source="")]
        for x in hidden:
            self.assertEqual(select([self.a, x], "resume", subject="CacheKey"), ("continue", [1], 0))
            self.assertEqual(select([self.a, x], "analyze", task="B"), ("unavailable", [], 0))
            self.assertEqual(select([self.a, replace(x, task="A")], "analyze", task="A", limit=1),
                             ("read-only", [1], 0))

    def test_mixed_fts_hits_do_not_decide_which_task_to_resume(self):
        # Use the post-tokenization example from docs/specs/search.md.
        with closing(sqlite3.connect(":memory:")) as conn:
            conn.execute("CREATE VIRTUAL TABLE hit USING fts5(terms)")
            conn.executemany("INSERT INTO hit(rowid, terms) VALUES(?, ?)", [
                (1, "redis 캐시"), (2, "redis 캐시"), (3, "redis 캐시"),
                (4, "redis history"), (5, "redis 캐시"), (6, "redis 캐시")])
            hits = {r[0] for r in conn.execute("SELECT rowid FROM hit WHERE hit MATCH ?", ('(redis) AND ("캐시")',))}
        self.assertEqual(hits, {1, 2, 3, 5, 6})
        rows = self.rows + [replace(self.a, seq=5, deleted=True), replace(self.a, seq=6, project="q")]
        candidates = [replace(x, subject="redis") for x in rows if x.seq in hits]
        self.assertEqual(select(candidates, "resume", subject="redis"), ("ask", [], 0))
        self.assertEqual(select(candidates, "resume", task="A"), ("continue", [3], 0))
        self.assertEqual(select(candidates, "analyze", task="A", limit=1), ("read-only", [1], 1))

    def test_excluded_session_cannot_resume_or_replay_pending_work(self):
        # 이번에는 기억 없이 / 다시 기억해. Only a new session can use memory again.
        a, b, c, d = self.rows
        pending = [a, "off", b, "summarize", c]
        for start_excluded in (False, True):
            self.assertEqual(replay(pending, excluded=start_excluded), ([], True))
            for action in ("new", "resume", "analyze"):
                self.assertEqual(select(self.rows, action, excluded=True), ("off", [], 0))
            self.assertEqual(replay(pending + ["on", d, "summarize"], excluded=start_excluded),
                             ([], True))
        self.assertEqual(replay([a, "summarize", b, "off", c, "on", "summarize"]), ([a], True))
        kept, off = replay([d, "summarize"])
        self.assertFalse(off)
        self.assertEqual(select(kept, "analyze", task="B"), ("read-only", [4], 0))


if __name__ == "__main__":
    unittest.main()
