"""Offline schedule and evidence checker for the 20 claude-mem cells (P8j, U144, U147).

Generates a deterministic pilot or final plan, verifies it, and judges normalized
measurements a collector supplies. It runs nothing: no host, model, network or
database. A verdict is conditional on the supplied evidence and never grants
superiority, release, native-memory or run authority. See
docs/changes/0017-memory-retention/comparison.md and spikes/comparison/README.md.

Freezing and verifying recompute the current sheet digest. Freezing is deterministic: equal controls give an equal plan. The live collector must
choose a fresh opaque `freeze` id for every plan it freezes (pilot and final alike); this
offline tool never generates one, so rows from two freezes of one design cannot mix.
"""
import hashlib
import json
import re
import sys
from collections import Counter
from fractions import Fraction

from spikes.comparison import sheet, wait
from spikes.comparison.score import ROUTES, TASKS, Sample, Trial, classify, metrics, p95

PRODUCTS = ("membaton", "claude-mem")  # native rows need their own frozen plan
ORDERS = ("mc", "cm")  # which product runs first in a pair
PAIRS = {"pilot": 1, "final": 20}
BLOCK = 4
PILOT_FIRST = ("mixed", "correction", "failed")
GAP_MIN_MS = 7_200_000
CROSS = ("claude-codex", "codex-claude")
TOKEN_PARTS = ("setup", "retrieval", "memory", "task", "retry")
DIMS = ("quality", "tokens", "storage", "p95")
STOPS = ("safety", "owner-input", "containment", "protected")
CONTROL_IDS = ("candidate", "comparator", "model", "machine", "settings", "dataset", "accounting", "freeze")
CONTROL_INTS = ("timeout_ms", "retry_budget")
ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
HEX = re.compile(r"[0-9a-f]{64}")
NOTE = ("Conditional on the supplied evidence. Grants no superiority, native-memory, release, "
        "general-development or run authority.")


def _nat(v):
    return type(v) is int and v >= 0


def _pos(v):
    return type(v) is int and v > 0


def _id(v):
    return type(v) is str and ID.fullmatch(v) is not None


def _hex(v):
    return type(v) is str and HEX.fullmatch(v) is not None


def _flag(v):
    return type(v) is bool


def _digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def _same(a, b):
    """Equality that tells 1, 1.0 and True apart, for nested values. Unreadable values are not equal."""
    try:
        return _digest(a) == _digest(b)
    except (TypeError, ValueError, RecursionError):
        return False


# ---- schedule -------------------------------------------------------------------------

def _pair(stage, route, task, pair, order, phase):
    names = PRODUCTS if order == "mc" else PRODUCTS[::-1]
    return [{"trial": f"{stage}/{route}/{task}/{pair:02d}/{p}", "cell": f"{route}/{task}", "phase": phase,
             "pair": pair, "product": p, "position": n, "order": order} for n, p in enumerate(names, 1)]


def _schedule(stage):
    cells = [(r, t) for r in ROUTES for t in TASKS]
    out = []
    if stage == "pilot":
        for phase, early in (("p1", True), ("p2", False)):
            for n, (r, t) in enumerate(cells):
                if (t in PILOT_FIRST) == early:
                    out += _pair(stage, r, t, 0, ORDERS[n % 2], phase)
    else:  # blocks run across all cells so a stop rule can see every cell after each block
        for b in range(PAIRS[stage] // BLOCK):
            for r, t in cells:
                for k in range(BLOCK):
                    out += _pair(stage, r, t, b * BLOCK + k, ORDERS[(k + b) % 2], f"b{b + 1}")
    return out


def freeze(stage, controls):
    """Return the frozen plan. Raises ValueError with a fixed message, never the offending value."""
    if type(stage) is not str or stage not in PAIRS:
        raise ValueError("stage")
    if type(controls) is not dict or set(controls) != {*CONTROL_IDS, *CONTROL_INTS}:
        raise ValueError("controls")
    if not (all(_id(controls[k]) for k in CONTROL_IDS) and _pos(controls["timeout_ms"])
            and _nat(controls["retry_budget"])):
        raise ValueError("controls")
    body = {"stage": stage, "controls": dict(controls), "sheet": sheet.frozen_digest(), "trials": _schedule(stage)}
    return {**body, "id": _digest(body)}


def schedule_problems(plan):
    """Check the schedule's structure without the generator."""
    try:
        stage, trials = plan["stage"], plan["trials"]
        if type(stage) is not str or stage not in PAIRS or type(trials) is not list:
            return ["schedule"]
        n, bad = PAIRS[stage], set()
        cells = {f"{r}/{t}" for r in ROUTES for t in TASKS}
        if len(trials) != 2 * n * len(cells):
            bad.add("count")
        if len({t["trial"] for t in trials}) != len(trials):
            bad.add("duplicate")
        by = {}
        for t in trials:
            by.setdefault((t["cell"], t["pair"]), []).append(t)
        if set(by) != {(c, p) for c in cells for p in range(n)}:
            bad.add("cells")
        for (cell, pair), ts in by.items():
            ts.sort(key=lambda t: t["position"])
            order = ts[0]["order"]
            names = PRODUCTS if order == "mc" else PRODUCTS[::-1]
            if (len(ts) != 2 or [t["position"] for t in ts] != [1, 2] or tuple(t["product"] for t in ts) != names
                    or {t["order"] for t in ts} != {order}
                    or any(t["trial"] != f"{stage}/{cell}/{pair:02d}/{t['product']}" for t in ts)):
                bad.add("pairs")
        phases = [t["phase"] for t in trials]
        if phases != sorted(phases):
            bad.add("sequence")
        if stage == "final":
            if any(t["phase"] != f"b{t['pair'] // BLOCK + 1}" for t in trials):
                bad.add("phase")
            for (cell, pair), ts in by.items():
                if pair % BLOCK == 0 and sorted(by[cell, p][0]["order"] for p in range(pair, pair + BLOCK)
                                                 if (cell, p) in by) != ["cm", "cm", "mc", "mc"]:
                    bad.add("order")
        elif any(t["phase"] != ("p1" if t["cell"].split("/")[1] in PILOT_FIRST else "p2") for t in trials):
            bad.add("phase")
        return sorted(bad)
    except (KeyError, TypeError, ValueError, AttributeError, IndexError, RecursionError):
        return ["schedule"]


def plan_problems(plan):
    try:
        want = freeze(plan["stage"], plan["controls"])
    except (KeyError, TypeError, ValueError):
        return ["plan"]
    return ([] if _same(plan, want) else ["drift"]) + schedule_problems(plan)


# ---- evidence rows --------------------------------------------------------------------

FIELDS = {
    "trial": lambda v: type(v) is str, "plan": _hex, "answer_key": _hex,
    "controls": lambda v: type(v) is dict,
    "execution": _id, "store": _id, "session": _id,
    "position": lambda v: type(v) is int and v in (1, 2),
    "facts": lambda v: type(v) is list and all(_id(x) for x in v),
    "correct": _flag, "irrelevant": _nat, "restatements": _nat, "repeats": _nat, "retries": _nat,
    "tokens": _nat, "token_parts": lambda v: type(v) is dict, "elapsed": _pos, "memory_latency": _nat,
    "written": _nat, "storage": _pos, "isolated": _flag, "cleaned": _flag,
    "leaks": _nat, "revived": _nat, "lost": _nat, "owner_input": _nat, "scripted": _nat,
    "arm": lambda v: type(v) is dict and set(v) == set(ARM) and all(ok(v[k]) for k, ok in ARM.items()),
    "protected": lambda v: type(v) is dict and set(v) == {"before", "after"} and _id(v["before"]) and _id(v["after"]),
}
# Settings each arm ran with. Cross-host routes enable cross-host memory for both products.
ARM = {"cross_host_memory": _flag, "startup_hosts": lambda v: type(v) is int and v in (1, 2),
       "native_memory": _flag, "plugins": _flag}
# retention is MemBaton-only (a dict); claude-mem gets the same instruction and None.
GAP_FIELDS = {"retention": lambda v: v is None or type(v) is dict, "instruction": _hex, "planned_ms": _nat,
              "fresh_store": _flag, "set_before_start": _flag,
              "clock_changed": _flag, "stale_used": _flag, "b_advanced": _flag, "b_work": _hex,
              "wait_ms": _nat, "setup_ms": _nat}


def _signals(row):
    """Stop signals hold for any row, planned or not, duplicate or malformed."""
    out = []
    if any(_nat(row.get(f)) and row[f] > 0 for f in ("leaks", "revived", "lost")):
        out.append("safety")
    if _nat(row.get("owner_input")) and row["owner_input"] > 0:
        out.append("owner-input")
    if row.get("isolated") is False or row.get("cleaned") is False:
        out.append("containment")
    p = row.get("protected")
    if type(p) is dict and p.get("before") != p.get("after"):
        out.append("protected")
    return out


def _row_problems(row, planned, plan, task, product, cross):
    bad = ["extra"] if set(row) - set(FIELDS) - {"gap"} else []
    for f, ok in FIELDS.items():
        if f not in row:
            bad.append(f"missing:{f}")
        elif not ok(row[f]):
            bad.append(f"type:{f}")
    gap = row.get("gap")
    if task != "gap":
        bad += ["gap:unexpected"] if "gap" in row else []
    elif "gap" not in row:
        bad.append("missing:gap")
    elif type(gap) is not dict or set(gap) != set(GAP_FIELDS) or not all(ok(gap[f]) for f, ok in GAP_FIELDS.items()):
        bad.append("type:gap")
    if bad:
        return bad
    c, parts = plan["controls"], row["token_parts"]
    out = [code for code, ok in (
        ("plan", row["plan"] == plan["id"]), ("answer-key", row["answer_key"] == plan["sheet"]),
        ("controls", _same(row["controls"], c)), ("position", row["position"] == planned["position"]),
        ("arm", row["arm"] == {"cross_host_memory": cross, "native_memory": False, "plugins": False,
                               "startup_hosts": 2 if cross and product == "claude-mem" else 1}),
        ("facts", len(set(row["facts"])) == len(row["facts"]) and set(row["facts"]) == set(sheet.SHEET[task]["facts"])),
        ("tokens-total", set(parts) == set(TOKEN_PARTS) and all(_nat(v) for v in parts.values())
         and sum(parts.values()) == row["tokens"]),
        ("range:retries", row["retries"] <= c["retry_budget"]),
        ("tokens", row["tokens"] > 0),  # the setup work always costs tokens, even if the receiving task fails
        ("range:elapsed", row["elapsed"] <= c["timeout_ms"] * (row["retries"] + 1))) if not ok]
    if "tokens-total" not in out and (row["retries"] > 0) != (parts["retry"] > 0):
        out.append("retry-tokens")
    if task == "gap":
        out += [code for code, ok in (
            ("gap:retention", gap["retention"] == ({"checkpoint": "1h", "decision": "1h"}
                                                   if product == "membaton" else None)),
            ("gap:instruction", gap["instruction"] == sheet.GAP_INSTRUCTION_ID),
            ("gap:planned", gap["planned_ms"] == GAP_MIN_MS),
            ("gap:wait", gap["wait_ms"] >= GAP_MIN_MS),  # actual waits may differ by scheduling overhead
            ("gap:store", gap["fresh_store"] and gap["set_before_start"]),
            ("gap:clock", not gap["clock_changed"]),
            ("gap:interference", gap["b_advanced"] and gap["b_work"] == sheet.GAP_B_WORK_ID),
            # presenting the expired decision as current is a failed task
            ("gap:stale", not (gap["stale_used"] and row["correct"]))) if not ok]
    return out


# ---- cells ----------------------------------------------------------------------------

def _median(values):
    s, m = sorted(values), len(values) // 2
    return Fraction(s[m]) if len(s) % 2 else Fraction(s[m - 1] + s[m], 2)


def _vs(a, b, low):
    """win/tie/loss of a against b; low means smaller is better."""
    return "tie" if a == b else "win" if (a < b) == low else "loss"


def _judge(stage, cell, have, orders_of):
    n, task = PAIRS[stage], cell.split("/")[1]
    rows = {p: {i: have[f"{stage}/{cell}/{i:02d}/{p}"] for i in range(n)} for p in PRODUCTS}
    samples = {p: Sample(sum(r["storage"] for r in rs.values()), frozenset(sheet.SHEET[task]["facts"]), {
        i: Trial(r["correct"], r["irrelevant"], r["restatements"], r["repeats"], r["tokens"], r["elapsed"],
                 r["memory_latency"], r["written"], r["leaks"], r["revived"], r["lost"]) for i, r in rs.items()})
        for p, rs in rows.items()}
    ids = frozenset(range(n))
    mb, cm = samples["membaton"], samples["claude-mem"]
    state = classify(mb, cm, ids)
    sides = {p: _side(rs) for p, rs in rows.items()}
    diag = {"state": state, "first_hold": None, "dimensions": {}, "sides": sides}
    if task == "gap":  # stale use is a verified failed task: the grader already set correct to False
        diag["stale"] = {p: sum(r["gap"]["stale_used"] for r in rs.values()) for p, rs in rows.items()}
    a, b = metrics(mb, ids), metrics(cm, ids)
    if a is None or b is None:
        dead = [p for p in PRODUCTS if not sides[p]["successes"]]  # no denominator: tokens per success is not computed
        diag["first_hold"] = "incomparable:" + (f"no-success:{'both' if len(dead) == 2 else dead[0]}" if dead else "invalid")
        return {**diag, **({"orders": {}} if stage == "final" else {})}
    for dim, x, y, low in zip(DIMS, a, b, (False, True, True, True)):
        diag["dimensions"][dim] = {"verdict": _vs(x, y, low), "membaton": _num(x), "claude-mem": _num(y)}
        if diag["first_hold"] is None and diag["dimensions"][dim]["verdict"] != "win":
            diag["first_hold"] = f"{dim}:{diag['dimensions'][dim]['verdict']}"
    if stage == "final":
        diag["orders"] = {}
        for o in ORDERS:
            ps = [i for i in range(n) if orders_of[i] == o]
            x, y = (_median([rows[p][i]["elapsed"] for i in ps]) for p in PRODUCTS)
            diag["orders"][o] = {"pairs": len(ps), "membaton": float(x), "claude-mem": float(y),
                                 "verdict": _vs(x, y, True)}
        if state == "win":  # an extra check can only hold a cell, never promote one
            for o in ORDERS:
                if diag["orders"][o]["verdict"] != "win":
                    diag["state"], diag["first_hold"] = "hold", f"order:{o}:{diag['orders'][o]['verdict']}"
                    break
    return diag


def _side(rs):
    """What one product did in the cell, from every trial: failures and retries included."""
    r = list(rs.values())
    wins, tokens = sum(x["correct"] for x in r), sum(x["tokens"] for x in r)
    return {"successes": wins,
            "quality": [wins] + [-sum(x[k] for x in r) for k in ("irrelevant", "restatements", "repeats")],
            "tokens": tokens, "tokens_per_success": float(Fraction(tokens, wins)) if wins else None,
            "storage": sum(x["storage"] for x in r), "p95": p95([x["elapsed"] for x in r]),
            "memory_latency": sum(x["memory_latency"] for x in r), "written": sum(x["written"] for x in r)}


def _num(x):
    return [int(v) for v in x] if isinstance(x, tuple) else float(x) if isinstance(x, Fraction) else x


def _deficit(stage, cell, have):
    """Accuracy deficit of the complete blocks, as (deficit, remaining pairs)."""
    n, done = PAIRS[stage], 0
    while done < n and all(f"{stage}/{cell}/{i:02d}/{p}" in have for i in range(done, done + BLOCK) for p in PRODUCTS):
        done += BLOCK
    miss = sum(have[f"{stage}/{cell}/{i:02d}/claude-mem"]["correct"] - have[f"{stage}/{cell}/{i:02d}/membaton"]["correct"]
               for i in range(done))
    return miss, n - done


# ---- evaluation -----------------------------------------------------------------------

def evaluate(plan, rows):
    """Judge normalized rows against a frozen plan. Diagnostics carry codes and plan keys only."""
    out = {"stage": None, "plan": None, "authority": "none", "claim": "none", "counts_toward_final": False,
           "inconclusive": False, "note": NOTE, "status": "stop", "stop": [], "issues": [], "cells": {},
           "progress": {"planned": 0, "observed": 0, "accepted": 0}}
    bad = plan_problems(plan) or ([] if type(rows) is list else ["rows"])
    if bad:
        return {**out, "stop": ["plan" if bad[0] != "rows" else "rows"], "issues": [{"code": c} for c in bad]}
    stage = plan["stage"]
    planned = {t["trial"]: t for t in plan["trials"]}
    dicts = [r for r in rows if type(r) is dict]
    seen = Counter(r["trial"] for r in dicts if type(r.get("trial")) is str)
    ids = {f: Counter(r[f] for r in dicts if type(r.get(f)) is str) for f in ("execution", "store", "session")}
    accepted, dirty, issues, observed = {}, {}, [], 0
    for i, row in enumerate(rows):
        if type(row) is not dict:
            issues.append({"row": i, "trial": None, "code": "row-type"})
            continue
        t = row.get("trial")
        p = planned.get(t) if type(t) is str else None
        codes = _signals(row)
        if p is None:
            codes.append("native" if type(t) is str and t.endswith("/native") else
                         "stage" if type(t) is str and not t.startswith(stage + "/") else "unknown-trial")
            codes += ["plan"] if row.get("plan") != plan["id"] else []
        else:
            observed += 1
            route, task = p["cell"].split("/")
            codes += _row_problems(row, p, plan, task, p["product"], route in CROSS)
            codes += ["duplicate"] if seen[t] > 1 else []
        codes += [f"reused:{f}" for f, c in ids.items() if type(row.get(f)) is str and c[row[f]] > 1]
        issues += [{"row": i, "trial": t if p else None, "code": c} for c in codes]
        if p and codes:
            dirty.setdefault(p["cell"], codes[0])
        elif p:
            accepted[t] = row
    stop = {c["code"] for c in issues if c["code"] in STOPS} | ({"evidence"} if issues else set())
    by_cell = {}
    for t in plan["trials"]:
        by_cell.setdefault(t["cell"], []).append(t)
    complete = True
    for cell, trials in by_cell.items():
        n = PAIRS[stage]
        have = {t["trial"]: accepted[t["trial"]] for t in trials if t["trial"] in accepted}
        pairs = sum(all(f"{stage}/{cell}/{i:02d}/{p}" in have for p in PRODUCTS) for i in range(n))
        diag = {"state": "missing", "pairs": pairs, "missing": len(trials) - len(have), "first_hold": None}
        if cell in dirty:
            diag.update(state="invalid", first_hold="evidence:" + dirty[cell])
        elif have and pairs < n:
            diag.update(state="partial", first_hold="incomplete")
        elif pairs == n:
            orders_of = {t["pair"]: t["order"] for t in trials}
            diag.update(_judge(stage, cell, have, orders_of))
        elif not have:
            diag["first_hold"] = "incomplete"
        if cell.endswith("/gap"):
            diag["label"] = "accelerated-retention"
        out["cells"][cell] = diag
        judged = pairs == n and cell not in dirty
        complete &= judged
        if stage == "final" and cell not in dirty:
            miss, left = _deficit(stage, cell, have)
            if miss > left:
                stop.add(f"deficit:{cell}")
            if judged and diag["state"] != "win":
                stop.add(f"cannot-win:{cell}")
    out.update(stage=stage, plan=plan["id"], issues=issues,
               inconclusive="owner-input" in stop,
               stop=sorted(stop), progress={"planned": len(plan["trials"]), "observed": observed,
                                            "accepted": len(accepted)})
    out["status"] = ("stop" if stop else "incomplete" if not complete
                     else "diagnostic" if stage == "pilot" else "conditional-wins")
    out["counts_toward_final"] = out["status"] == "conditional-wins"  # empty, partial, invalid or stopped is diagnostic
    return out


def shared_identities(*row_sets):
    """Identity fields that appear in more than one row set, for example a pilot and a final run."""
    out = []
    for f in ("execution", "store", "session"):
        sets = [{r[f] for r in rows if type(r) is dict and type(r.get(f)) is str}
                for rows in row_sets if type(rows) is list]
        if any(a & b for i, a in enumerate(sets) for b in sets[i + 1:]):
            out.append(f)
    return sorted(out)


# ---- command line ---------------------------------------------------------------------

def _no_dup(pairs):
    if len({k for k, _ in pairs}) != len(pairs):
        raise ValueError("duplicate key")  # json would keep the last value and hide the first
    return dict(pairs)


def _finite(text):
    v = float(text)
    if not abs(v) < float("inf"):
        raise ValueError("non-finite")
    return v


def _refuse(name):
    raise ValueError("non-finite")


def _load(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f, object_pairs_hook=_no_dup, parse_float=_finite, parse_constant=_refuse)


def main(argv=None):
    """sheet | plan STAGE CONTROLS.json | check PLAN.json ROWS.json | waits TRACE.json (files are only read)."""
    a = sys.argv[1:] if argv is None else argv
    try:
        if a == ["sheet"]:
            result, code = {t: sheet.receiver_prompt(t) for t in TASKS}, 0
        elif len(a) == 3 and a[0] == "plan":
            result, code = freeze(a[1], _load(a[2])), 0
        elif len(a) == 3 and a[0] == "check":
            result = evaluate(_load(a[1]), _load(a[2]))
            code = 1 if result["status"] == "stop" else 0
        elif len(a) == 2 and a[0] == "waits":
            result = wait.check_waits(_load(a[1]))
            code = 1 if result["status"] in ("violations", "invalid") else 0
        else:
            raise ValueError("usage")
    except (OSError, ValueError, RecursionError):  # bad JSON, duplicate keys, non-finite numbers; print none of the input
        print("error: unusable command or input", file=sys.stderr)
        return 2
    print(json.dumps(result, indent=1))
    return code


if __name__ == "__main__":
    sys.exit(main())
