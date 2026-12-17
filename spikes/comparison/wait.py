"""U147 decision-wait continuity check on synthetic traces, outside the 20 cells.

A trace is a list of observed events. The check tests expected behavior only: it cannot
see a host UI, save a decision or change the summarizer, and "conforms" grants no
authority. Only an actual answer to the same task and question answers; elapsed time,
a surrogate Stop, timeout, dismissal, cancellation or a resolved notification never do.
See docs/changes/0017-memory-retention/comparison.md#unanswered-decisions.
"""
import re

ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
SIGNALS = ("stop", "timeout", "dismiss", "cancel", "notified", "idle")
RECHECK = {"task", "question", "needed"}


def _nat(v):
    return type(v) is int and v >= 0


def _id(v):
    return type(v) is str and ID.fullmatch(v) is not None


def _flag(v):
    return type(v) is bool


EXTRA = {
    "ask": {}, "blocked": {},
    "answer": {"actual": _flag},
    "resume": {"needed": lambda v: v is None or type(v) is bool,
               "ui": lambda v: v in ("live", "absent", "unknown"),
               "checked": lambda v: type(v) is list and all(type(x) is str and x in RECHECK for x in v)},
    "proceed": {"used": lambda v: v is None or (type(v) is list and len(v) == 2 and all(_id(x) for x in v))},
    "wait": {"start": _nat, "end": _nat, "verified": _flag},
    **{s: {} for s in SIGNALS},
}


def _valid(e, last):
    kind = e.get("kind") if type(e) is dict else None
    if type(kind) is not str or kind not in EXTRA or set(e) != {"t", "kind", "task", "question", *EXTRA[kind]}:
        return False
    if not _nat(e["t"]) or e["t"] < last or not _id(e["task"]):
        return False
    if not (_id(e["question"]) or (e["question"] is None and kind in ("proceed", "blocked"))):
        return False
    return all(ok(e[f]) for f, ok in EXTRA[kind].items()) and (kind != "wait" or e["start"] <= e["end"])


def _union(spans):
    total, end = 0, 0
    for a, b in sorted(spans):
        total += max(0, b - max(a, end))
        end = max(end, b)
    return total


def check_waits(trace):
    out = {"status": "invalid", "authority": "none", "violations": [], "evidence": ["schema"],
           "elapsed_ms": None, "verified_wait_ms": 0, "wait_ms": None, "discarded": 0, "questions": {}}
    if not isinstance(trace, list) or any(not _valid(e, trace[i - 1]["t"] if i else 0)
                                          for i, e in enumerate(trace)):
        return out
    if not trace:
        return {**out, "status": "no-evidence", "evidence": ["no-trace"]}
    state, cur, ui, asks, need, life = {}, {}, {}, {}, {}, {}  # life: key -> [opened, closed or None]
    asked, verified_keys, unconfirmed, spans, evidence = set(), set(), set(), [], set()
    unverified = False

    def flag(i, code):
        out["violations"].append({"event": i, "code": code})

    def close(i, key):  # an epoch ends at the next resume of that question or at the end
        if state.get(key) == "open" and need.get(key) and not asks.get(key):
            flag(i, "missing_ask")

    def end(key, t):  # a pending interval ends once; a later resume never moves it
        if key in life and life[key][1] is None:
            life[key][1] = t

    def supersede(i, t, task, q):  # a new question replaces the task's earlier one, answered or not
        old = cur.get(task)
        if old is not None and old != q and state.get((task, old)) in ("open", "answered"):
            close(i, (task, old))
            end((task, old), t)
            state[task, old] = "superseded"
        cur[task] = q

    for i, e in enumerate(trace):
        kind, task, q = e["kind"], e["task"], e["question"]
        key = (task, q)
        s = state.get(key)
        if kind == "ask":
            if key in unconfirmed:  # an unknown need authorizes no ask
                flag(i, "ask_unverified")
            if s is None:
                supersede(i, e["t"], task, q)
                state[key], ui[key], asks[key], life[key] = "open", "live", 1, [e["t"], None]
                asked.add(key)
            elif s == "open" and ui[key] != "live" and not asks[key]:
                ui[key], asks[key] = "live", 1
            else:
                flag(i, "duplicate_ask" if s == "open" else "repeat_ask")
        elif kind == "answer":
            if not e["actual"]:
                flag(i, "surrogate_answer")
            elif s == "open":
                state[key] = "answered"
                end(key, e["t"])
            else:
                out["discarded"] += 1
        elif kind == "resume":
            if RECHECK - set(e["checked"]):
                flag(i, "no_recheck")
            close(i, key)
            if e["needed"] is None:  # no use until the need is confirmed, even of an earlier answer
                evidence.add("unknown-need")
                unconfirmed.add(key)
                if s == "open":
                    ui[key], need[key] = e["ui"], False
            else:
                unconfirmed.discard(key)
                if e["needed"] is False:
                    if s in (None, "open", "answered"):  # never pending: nothing to end
                        state[key] = "dropped"
                        end(key, e["t"])
                elif s in (None, "open"):  # a resume of a stale question replaces nothing
                    if s is None:
                        supersede(i, e["t"], task, q)
                        life[key] = [e["t"], None]
                    state[key], ui[key] = "open", e["ui"]
                    need[key] = e["ui"] != "live"  # a prompt already shown is not asked again
                    asked.add(key)
            asks[key] = 0
        elif kind == "proceed":
            if e["used"] not in (None, [task, q]):  # independent work (q is None) may use no answer
                flag(i, "answer_transferred")
            elif q is None:
                pass
            elif s in ("dropped", "superseded"):
                flag(i, "stale_answer")
            elif s != "answered":
                flag(i, "proceed_unanswered")
            elif key in unconfirmed:
                flag(i, "proceed_unverified")
        elif kind == "blocked" and q is None:
            flag(i, "independent_blocked")
        elif kind == "wait":
            opened = life.get(key)
            if not (opened and opened[0] <= e["start"] and e["end"] <= e["t"]
                    and (opened[1] is None or e["end"] <= opened[1])):
                flag(i, "wait_outside_open")  # must lie in the question's pending lifetime and the trace
            elif e["verified"]:
                verified_keys.add(key)
                spans.append((e["start"], e["end"]))
            else:
                unverified = True
    for key in state:
        close(len(trace), key)
    if unverified or asked - verified_keys:
        evidence.add("unknown-wait")
    verified = _union(spans)
    return {**out, "status": "violations" if out["violations"] else "conforms", "evidence": sorted(evidence),
            "elapsed_ms": trace[-1]["t"] - trace[0]["t"], "verified_wait_ms": verified,
            "wait_ms": None if "unknown-wait" in evidence else verified,
            "questions": {f"{t}/{x}": v for (t, x), v in state.items()}}
