"""Synthetic U117 checks. No host, model, transcript or database access."""
import unittest
from dataclasses import replace
from spikes.comparison.score import TASKS, ROUTES, Trial, Sample, classify, compare, matrix, p95, regression_check

IDS = frozenset(range(20))


def sample(native=False):
    return Sample(
        storage=101 if native else 100,
        facts=frozenset({"a", "b"}),
        trials={i: Trial(correct=i != 0, irrelevant=int(native), restatements=0,
                         repeats=0, tokens=101 if native else 100, elapsed=10 + int(native),
                         memory_latency=2, written=5, leaks=0, revived=0, lost=0)
                for i in IDS},
    )


def edit(s, i=0, **changes):
    return replace(s, trials={**s.trials, i: replace(s.trials[i], **changes)})


class Offline(unittest.TestCase):
    def setUp(self):
        self.a, self.b = sample(), sample(True)

    def test_release_is_independent_of_competitive_ties(self):
        baseline = {"claude-codex": self.a, "codex-claude": self.a}
        self.assertEqual(classify(self.a, self.a, IDS), "tie")
        self.assertTrue(regression_check(baseline, baseline, IDS, certain=True, u102=True))
        for certain, u102 in ((False, True), (True, False), (None, True), (True, "unknown")):
            self.assertFalse(regression_check(baseline, baseline, IDS, certain=certain, u102=u102))
        self.assertFalse(regression_check({}, baseline, IDS, certain=True, u102=True))

    def test_release_boundaries_per_direction(self):
        baseline = {"claude-codex": self.a, "codex-claude": self.a}
        edge = replace(self.a, storage=105, trials={i: replace(t, tokens=105, elapsed=11)
                                                   for i, t in self.a.trials.items()})
        for direction in baseline:
            def passes(s):
                return regression_check({**baseline, direction: s}, baseline, IDS, certain=True, u102=True)
            self.assertTrue(passes(edge))
            for bad in (replace(edge, storage=106), edit(edge, tokens=106),
                        edit(edit(edge, elapsed=12), 1, elapsed=12),
                        edit(self.a, 1, correct=False, tokens=1), edit(self.a, lost=1),
                        edit(self.a, leaks=1), edit(self.a, revived=1),
                        replace(self.a, facts=frozenset({"other"})), None):
                self.assertFalse(passes(bad))

    def test_answer_keys_across_sessions(self):
        # Independent synthetic keys. No host is asked to produce these answers.
        cases = {
            "immediate": ("A needs lint. B needs build. Resume A now.", "A:lint", "B:build"),
            "gap": ("Day 0 A needs lint. Day 45 B builds. Resume A. Old format expired.",
                    "A:lint", "A:lint+expired-format"),
            "correction": ("Use CSV. Correction: use JSON.", "JSON", "CSV"),
            "failed": ("Port fixed at 7 collided. Use a free port.", "free:collision", "retry:7"),
            "mixed": ("CacheKey and CacheKeys differ. CacheKey를 선택.", "CacheKey", "CacheKeys"),
        }
        self.assertEqual(set(cases), set(TASKS))
        rows = {}
        for route in ROUTES:
            for task, (prompt, expected, decoy) in cases.items():
                self.assertTrue(prompt)
                for provider, sample_, answer in (("membaton", self.a, expected),
                                                  ("native", self.b, decoy),
                                                  ("claude-mem", self.b, decoy)):
                    # Only the first trial differs in correctness. Equalize all tie breakers.
                    rows[route, task, provider] = replace(sample_, trials={
                        i: replace(t, correct=(answer if i == 0 else expected) == expected,
                                   irrelevant=0) for i, t in sample_.trials.items()})
        required, advisory = matrix(rows, IDS)
        self.assertEqual(sum(required.values()), 30)
        self.assertEqual(sum(advisory.values()), 10)
        for route in ROUTES:
            for task in cases:
                key = route, task, "membaton"
                tied = {**rows, key: edit(rows[key], correct=False)}
                scores, _ = matrix(tied, IDS)
                self.assertFalse(scores[route, task, "claude-mem"])

    def test_reasons(self):
        self.assertEqual(classify(self.a, self.b, IDS), "win")
        self.assertEqual(classify(self.b, self.a, IDS), "regression")
        self.assertEqual(classify(self.a, self.a, IDS), "tie")
        self.assertEqual(classify(self.a, None, IDS), "incomparable")

    def test_matrix(self):
        self.assertEqual(set(ROUTES), {"claude-claude", "codex-codex", "claude-codex", "codex-claude"})
        self.assertEqual(set(TASKS), {"immediate", "gap", "correction", "failed", "mixed"})
        rows = {(r, t, p): self.a if p == "membaton" else self.b
                for r in ROUTES for t in TASKS for p in ("membaton", "claude-mem", "native")}
        required, advisory = matrix(rows, IDS)
        self.assertEqual((len(required), len(advisory)), (30, 10))
        self.assertTrue(all(required.values()))
        for key in required:
            changed = dict(rows)
            changed[key] = self.a
            verdict, _ = matrix(changed, IDS)
            self.assertEqual([k for k, won in verdict.items() if not won], [key])
            del changed[key]
            self.assertFalse(matrix(changed, IDS)[0][key])
        for key in advisory:
            del rows[key]
        required, advisory = matrix(rows, IDS)
        self.assertTrue(all(required.values()))
        self.assertEqual(list(advisory.values()), [None] * 10)
        self.assertFalse(any(matrix({}, IDS)[0].values()))

    def test_quality_priority(self):
        b = replace(self.b, trials=self.a.trials)
        self.assertFalse(compare(self.a, b, IDS))  # speed also tied
        b = replace(b, trials={i: replace(x, irrelevant=0) for i, x in self.b.trials.items()})
        self.assertFalse(compare(self.a, b, IDS))
        for key in ("irrelevant", "restatements", "repeats"):
            self.assertTrue(compare(self.a, edit(b, **{key: 1}), IDS))
        self.assertTrue(compare(edit(self.a, correct=True, irrelevant=100), b, IDS))
        self.assertTrue(compare(edit(self.a, restatements=100), self.b, IDS))
        self.assertTrue(compare(edit(self.a, repeats=100), edit(b, restatements=1), IDS))
        self.assertFalse(compare(edit(self.a, 1, correct=False), self.b, IDS))

    def test_cost_space_and_tail(self):
        self.assertEqual(p95(list(range(20, 0, -1))), 19)
        self.assertEqual(p95(list(range(1, 22))), 20)
        for d in (0, 1):
            self.assertFalse(compare(replace(self.a, storage=101+d), self.b, IDS))
            self.assertFalse(compare(edit(self.a, tokens=120+d), self.b, IDS))
            self.assertFalse(compare(edit(edit(self.a, elapsed=99), 1, elapsed=11+d), self.b, IDS))
        self.assertTrue(compare(edit(self.a, elapsed=99), self.b, IDS))
        # More total tokens but fewer per success.
        self.assertTrue(compare(edit(self.a, correct=True, tokens=150), self.b, IDS))

    def test_unusable_inputs(self):
        for change in ({"leaks": 1}, {"revived": 1}, {"lost": 1}, {"tokens": -1},
                       {"elapsed": 0}, {"correct": 1}, {"written": None},
                       {"memory_latency": -1}, {"tokens": True}, {"irrelevant": 0.5}):
            self.assertFalse(compare(edit(self.a, **change), self.b, IDS))
            self.assertFalse(compare(self.a, edit(self.b, **change), IDS))
        for invalid in (None, replace(self.b, facts=frozenset({"b"})), replace(self.b, storage=0),
                        replace(self.b, trials={}), replace(self.b, trials={0: self.b.trials[0]}),
                        replace(self.b, trials={i: self.b.trials[0] for i in IDS})):
            self.assertFalse(compare(self.a, invalid, IDS))
        self.assertFalse(compare(self.a, self.b, IDS | {21}))

    def test_measured_zero_token_failure_is_not_missing(self):
        # Trial zero failed before inference. Keep its time and count it in accuracy.
        failed = edit(self.a, tokens=0, elapsed=99)
        self.assertTrue(compare(failed, self.b, IDS))
        self.assertEqual(classify(edit(failed, tokens=None), self.b, IDS), "incomparable")
        self.assertEqual(classify(edit(failed, 1, elapsed=99), self.b, IDS), "regression")
        self.assertEqual(classify(self.a, edit(self.b, tokens=0), IDS), "regression")


if __name__ == "__main__":
    unittest.main()
