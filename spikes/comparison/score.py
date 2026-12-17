"""Offline U117 comparison only. Inputs must share pre-registered controls and units.

See docs/changes/0017-memory-retention/spec.md#offline-comparison. The collector
owns provenance, unique trial IDs, the answer key and safety stops, even for
advisory observations. Synthetic wins never certify a release.
"""
from dataclasses import dataclass
from fractions import Fraction

ROUTES = ("claude-claude", "codex-codex", "claude-codex", "codex-claude")
TASKS = ("immediate", "gap", "correction", "failed", "mixed")


@dataclass(frozen=True)
class Trial:
    correct: bool
    irrelevant: int
    restatements: int
    repeats: int
    tokens: int
    elapsed: int
    memory_latency: int
    written: int
    leaks: int
    revived: int
    lost: int

    def valid(self):
        return (type(self.correct) is bool
                and all(type(v) is int and v >= 0 for k, v in vars(self).items() if k != "correct")
                and (self.tokens > 0 or not self.correct) and self.elapsed > 0
                and not (self.leaks or self.revived or self.lost))


@dataclass(frozen=True)
class Sample:
    storage: int
    facts: frozenset[str]
    trials: dict[int, Trial]


def p95(values):
    return sorted(values)[(95 * len(values) - 1) // 100]


def metrics(sample, ids):
    if (not isinstance(sample, Sample) or type(sample.storage) is not int or sample.storage <= 0
            or not isinstance(sample.facts, frozenset) or not sample.facts
            or any(type(f) is not str or not f.strip() for f in sample.facts)
            or not isinstance(sample.trials, dict) or sample.trials.keys() != ids
            or not all(type(i) is int for i in sample.trials)):
        return None
    runs = sample.trials.values()
    if not all(isinstance(t, Trial) and t.valid() for t in runs):
        return None
    successes = sum(t.correct for t in runs)
    if not successes:
        return None
    # Identical trial sets give the same denominator for accuracy.
    quality = (successes, -sum(t.irrelevant for t in runs),
               -sum(t.restatements for t in runs), -sum(t.repeats for t in runs))
    cost = Fraction(sum(t.tokens for t in runs), successes)
    return quality, cost, sample.storage, p95([t.elapsed for t in runs])


def classify(candidate, baseline, ids):
    """Keep absence of evidence separate from a measured tie or regression."""
    a, b = metrics(candidate, ids), metrics(baseline, ids)
    if a is None or b is None or candidate.facts != baseline.facts:
        return "incomparable"
    if a[0] < b[0] or any(x > y for x, y in zip(a[1:], b[1:])):
        return "regression"
    if any(x == y for x, y in zip(a, b)):
        return "tie"
    return "win"


def compare(candidate, baseline, ids):
    return classify(candidate, baseline, ids) == "win"


def regression_check(candidate, baseline, ids, *, certain, u102):
    """Check both handoffs against the last release. Other release gates still apply."""
    if certain is not True or u102 is not True:
        return False
    for direction in ("claude-codex", "codex-claude"):
        new, old = candidate.get(direction), baseline.get(direction)
        a, b = metrics(new, ids), metrics(old, ids)
        if a is None or b is None or new.facts != old.facts:
            return False
        if a[0][0] < b[0][0] or any(100 * x > pct * y for x, y, pct in zip(a[1:], b[1:], (105, 105, 110))):
            return False
    return True


def matrix(rows, ids):
    """Return each required and advisory verdict. A missing advisory pair is None."""
    required, advisory = {}, {}
    for route in ROUTES:
        same_host = route in ("claude-claude", "codex-codex")
        for task in TASKS:
            candidate = rows.get((route, task, "membaton"))
            for provider in ("claude-mem", "native"):
                key = (route, task, provider)
                baseline = rows.get(key)
                won = compare(candidate, baseline, ids)
                if provider == "native" and not same_host:
                    advisory[key] = None if candidate is None or baseline is None else won
                else:
                    required[key] = won
    return required, advisory
