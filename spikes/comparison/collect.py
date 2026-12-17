"""Pilot evidence collector (P8k, U151): turns one observed trial into the row plan.evaluate consumes.

Read-only. It takes values the caller already holds (independent assessment, native final usage counters,
run metadata, observed search outcome) and file metadata (names, sizes, times; never contents) under one
approved root. It runs nothing, calls no host, model, network or database, and adds no verdict: a result is
{"row", "stop", "diag"} and evaluate() hands the rows to plan.evaluate. Errors and diagnostics carry fixed
codes and counts only, never a path, id, query or reply. See docs/changes/0017-memory-retention/comparison.md.
"""
import hashlib
import json
import os
import re
import stat
from copy import deepcopy

from spikes.comparison import plan as P

HOSTS = {"claude": ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens"),
         "codex": ("input_tokens", "output_tokens")}  # codex cached_input_tokens is a subset of input: optional, never added
ASSESSED = {"answer_key", "facts", "correct", "irrelevant", "restatements", "repeats", "leaks", "revived", "lost",
            "owner_input", "scripted"}
META = {"plan", "controls", "execution", "store", "session", "position", "arm", "isolated", "cleaned", "elapsed",
        "memory_latency", "written", "retries"}
MEASURED = ("elapsed", "memory_latency", "written")
# Every reason a result may carry. Anything else is reported as one fixed code and never echoed.
_USAGE = ("expected", "part-conflict", "part-unplanned", "record", "duplicate", "extra", "missing", "part", "host",
          "receiver", "no-receiver", "unavailable", "format")
_FILES = ("none", "outside", "missing", "inaccessible", "link", "special")
KNOWN = frozenset({"trial", "root", "search", "override:assessed", "override:meta", "missing:assessed", "missing:meta",
                   "unavailable:protected", "storage:unstable", "storage:overlap",
                   *(f"unavailable:{f}" for f in MEASURED), *(f"usage:{x}" for x in _USAGE),
                   *(f"{t}:{x}" for t in ("storage", "protected") for x in _FILES),
                   # reasons plan.evaluate gives for a row or a plan
                   *P.STOPS, "evidence", "extra", "plan", "drift", "answer-key", "controls", "position", "arm", "facts",
                   "tokens-total", "tokens", "retry-tokens", "duplicate", "native", "stage", "unknown-trial", "row-type",
                   "rows", "schedule", "count", "cells", "pairs", "sequence", "phase", "order",
                   *(f"{t}:{f}" for t in ("type", "missing") for f in (*P.FIELDS, "gap")),
                   *(f"reused:{f}" for f in ("execution", "store", "session")), "range:retries", "range:elapsed",
                   *(f"gap:{x}" for x in ("unexpected", "retention", "instruction", "planned", "wait", "store", "clock",
                                          "interference", "stale"))})


class Stop(Exception):
    """Carries one fixed code, never the offending value."""

    def __init__(self, code):
        super().__init__(code)
        self.code = code


# ---- files: metadata only -------------------------------------------------------------

def _abs(root, p, tag):
    if type(p) is not str or not os.path.isabs(p) or ".." in re.split(r"[\\/]", p):
        raise Stop(f"{tag}:outside")
    r, a = os.path.abspath(root), os.path.abspath(p)
    try:
        inside = os.path.normcase(os.path.commonpath([r, a])) == os.path.normcase(r)
    except ValueError:  # another drive
        inside = False
    if not inside:
        raise Stop(f"{tag}:outside")
    return a


def _link(st):
    return stat.S_ISLNK(st.st_mode) or bool(getattr(st, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def _lstat(p, tag):
    try:
        st = os.lstat(p)
    except FileNotFoundError:
        raise Stop(f"{tag}:missing") from None
    except OSError:
        raise Stop(f"{tag}:inaccessible") from None
    if _link(st):
        raise Stop(f"{tag}:link")
    return st


def _under(root, p, tag):
    """Absolute path of p inside root; no link or reparse point from the root down."""
    a = _abs(root, p, tag)
    cur = os.path.abspath(root)
    _lstat(cur, tag)
    for part in os.path.relpath(a, cur).split(os.sep):
        if part != ".":
            cur = os.path.join(cur, part)
            _lstat(cur, tag)
    return a


def _tree(root, path, out, tag):
    """Add every directory and file under path to out: key -> (kind, size, mtime_ns, file id)."""
    st, key = _lstat(path, tag), os.path.normcase(os.path.relpath(path, root))
    if stat.S_ISREG(st.st_mode):
        out[key] = ("f", st.st_size, st.st_mtime_ns, (st.st_dev, st.st_ino) if st.st_ino else key)
        return
    if not stat.S_ISDIR(st.st_mode):
        raise Stop(f"{tag}:special")
    out[key] = ("d", 0, 0, 0)
    try:
        names = sorted(os.listdir(path))
    except FileNotFoundError:
        raise Stop(f"{tag}:missing") from None
    except OSError:
        raise Stop(f"{tag}:inaccessible") from None
    for n in names:
        _tree(root, os.path.join(path, n), out, tag)


def _root(root):
    root = os.environ.get("MEMBATON_TEST_HOME") if root is None else root
    if type(root) is not str or not os.path.isabs(root):
        raise Stop("root")
    return root


def snapshot(root, paths, tolerate_missing=False):
    """Inventory of protected paths (names, sizes, times; no contents). Nested paths are counted once.
    The final inventory tolerates a vanished path so that it shows as a loss, not as missing input."""
    root = _root(root)
    if type(paths) is not list or not paths:
        raise Stop("protected:none")
    out = {}
    for p in paths:
        try:
            _tree(root, _under(root, p, "protected"), out, "protected")
        except Stop as e:
            if not (tolerate_missing and e.code == "protected:missing"):
                raise
    return out


def _digest(inv, keys):
    rows = sorted((k, inv[k][0]) + (inv[k][1:3] if inv[k][0] == "f" else ()) for k in keys if k in inv)
    return hashlib.sha256(json.dumps(rows).encode()).hexdigest()


def _protected(before, after):
    """Directory times are not compared: adding a file legitimately moves them. Loss and change of
    anything inventoried before is; additions are only counted."""
    lost = sum(k not in after or after[k][0] != v[0] for k, v in before.items())
    changed = sum(k in after and v[0] == "f" == after[k][0] and after[k][1:3] != v[1:3] for k, v in before.items())
    return ({"before": _digest(before, before), "after": _digest(after, before)},
            {"entries": len(before), "lost": lost, "changed": changed, "added": sum(k not in before for k in after)})


def _storage(root, stores):
    """Bytes of every file under the store folders and of the explicit store files, each once, at a quiet point."""
    if type(stores) is not list or not stores or not all(type(s) is str for s in stores):
        raise Stop("storage:none")
    paths = [_under(root, s, "storage") for s in stores]  # dedicated folders or explicit DB, WAL, SHM and index files
    scans = []
    for _ in range(2):
        out = {}
        for p in paths:
            _tree(root, p, out, "storage")
        scans.append(out)
    if scans[0] != scans[1]:
        raise Stop("storage:unstable")
    files = {v[3]: v[1] for v in scans[0].values() if v[0] == "f"}  # a hard link is one file
    return sum(files.values()), {"files": len(files), "bytes": sum(files.values())}


def _inventory(inv):
    """A snapshot() result and nothing else: strict shape so bad input is a code, never a native error."""
    def entry(k, v):
        if type(k) is not str or type(v) is not tuple or len(v) != 4:
            return False
        if v[0] == "d":
            return v[1:] == (0, 0, 0)
        return (v[0] == "f" and type(v[1]) is int and type(v[2]) is int and v[1] >= 0 and v[2] >= 0
                and (type(v[3]) is str or (type(v[3]) is tuple and len(v[3]) == 2 and all(type(x) is int for x in v[3]))))
    return type(inv) is dict and bool(inv) and all(entry(k, v) for k, v in inv.items())


def _nested(a, b):
    a, b = os.path.normcase(a), os.path.normcase(b)
    return a == b or a.startswith(b + os.sep) or b.startswith(a + os.sep)


# ---- native usage ---------------------------------------------------------------------

def _tokens(host, u):
    need = HOSTS[host]
    if type(u) is not dict:
        raise Stop("usage:unavailable")
    if set(u) - set(need) - ({"cached_input_tokens"} if host == "codex" else set()):
        raise Stop("usage:format")
    if any(u.get(k) is None for k in need):
        raise Stop("usage:unavailable")  # an absent counter is unknown; only a present 0 is a measured zero
    if not all(P._nat(u[k]) for k in need) or (u.get("cached_input_tokens") is not None and not (
            P._nat(u["cached_input_tokens"]) and u["cached_input_tokens"] <= u["input_tokens"])):
        raise Stop("usage:format")
    return sum(u[k] for k in need)


def _usage(calls, expected, absent, receiver, success):
    """Token parts from final counters, one record per independently expected call. The task part belongs to the
    route's receiving host; a successful receiving session must have task usage."""
    if type(expected) is not dict or not all(P._id(k) and type(v) is tuple and len(v) == 2
                                              and v[0] in P.TOKEN_PARTS and v[1] in HOSTS for k, v in expected.items()):
        raise Stop("usage:expected")
    if type(absent) not in (list, tuple):
        raise Stop("usage:expected")
    covered = {v[0] for v in expected.values()}
    if any(p == "task" and h != receiver for p, h in expected.values()):
        raise Stop("usage:receiver")
    if len(set(absent)) != len(absent) or any(a not in P.TOKEN_PARTS or a in covered for a in absent):
        raise Stop("usage:part-conflict")
    if set(P.TOKEN_PARTS) - covered - set(absent):
        raise Stop("usage:part-unplanned")  # no call and no declared absence: unknown, not zero
    if type(calls) is not list or not all(type(c) is dict and set(c) == {"id", "part", "host", "usage"} for c in calls):
        raise Stop("usage:record")
    ids = [c["id"] for c in calls]
    if len(set(map(repr, ids))) != len(ids):
        raise Stop("usage:duplicate")
    if any(type(i) is not str or i not in expected for i in ids):
        raise Stop("usage:extra")
    if set(expected) - set(ids):
        raise Stop("usage:missing")
    parts = dict.fromkeys(P.TOKEN_PARTS, 0)
    for c in calls:
        part, host = expected[c["id"]]
        if c["part"] != part:
            raise Stop("usage:part")
        if c["host"] != host:
            raise Stop("usage:host")
        parts[part] += _tokens(host, c["usage"])
    if success and not parts["task"]:
        raise Stop("usage:no-receiver")  # a success cannot rest on setup alone
    return parts


# ---- search ---------------------------------------------------------------------------

def _search(search):
    """Per search: none, unknown (unobserved), miss, or hit with its rank. Counts only."""
    if search is None:
        return [{"state": "unknown"}]
    if type(search) is not list:
        raise Stop("search")
    out = []
    if any(type(s) is dict and s.get("state") == "none" for s in search) and len(search) > 1:
        raise Stop("search")  # no search cannot sit beside another search
    for s in search or [{"state": "none"}]:
        if type(s) is not dict or s.get("state") not in ("none", "unobserved", "observed"):
            raise Stop("search")
        if s["state"] != "observed":
            if set(s) != {"state"}:
                raise Stop("search")
            out.append({"state": "unknown" if s["state"] == "unobserved" else "none"})
            continue
        r, ident = s.get("results"), s.get("identifier")
        if (not {"state", "results", "target"} <= set(s) <= {"state", "results", "target", "identifier"}
                or type(r) is not list or not all(P._id(x) for x in r) or len(set(r)) != len(r)
                or not P._id(s["target"]) or ident not in (None, True, False) or type(ident) not in (bool, type(None))):
            raise Stop("search")
        hit = s["target"] in r
        out.append({"state": "hit" if hit else "miss", **({"rank": r.index(s["target"]) + 1} if hit else {}),
                    "results": len(r), "identifier": ident})
    return out


# ---- one trial ------------------------------------------------------------------------

def _need(d, need, opt, tag):
    if type(d) is not dict or need - set(d):
        raise Stop(f"missing:{tag}")
    if set(d) - need - opt:
        raise Stop(f"override:{tag}")  # a measurement or binding the caller may not supply


def collect(plan, trial, *, assessed, calls, expected, absent, meta, search, root, stores, protected, before):
    """Build the row of one planned trial from independent evidence.

    assessed: the independent grader's fields (ASSESSED). meta: run-only fields (META, plus gap for gap trials),
    including what the run observed of its arms and controls; plan.evaluate checks them against the plan.
    calls, expected, absent: final native usage per call id against the independently expected ids, each mapped
    to (part, host); absent names parts with no calls. The task part must run on the route's receiving host and a
    successful trial needs it. Each usage is the complete counter slice only (see HOSTS): whoever holds the native
    final usage selects those fields from any extra metadata before calling; nothing else is read.
    search: list of observed searches, [] for none, None for unobserved. stores: dedicated store folders and/or
    explicit DB, WAL, SHM and index files. before: snapshot() taken before the trial.
    Returns {"row", "stop", "diag"}; row is None when any evidence is unusable. Protection is checked even when
    the store or usage cannot be counted. A non-empty stop must stop the comparison, even without a row.
    """
    try:
        t = next((x for x in plan["trials"] if x["trial"] == trial), None)
        receiver = t["cell"].split("/")[0].split("-")[1]
    except (TypeError, KeyError, IndexError, AttributeError):
        t = None
    if t is None:
        return {"row": None, "stop": ["trial"], "diag": {}}
    stop, diag, got = set(), {}, {}
    success = type(assessed) is dict and assessed.get("correct") is True
    for fn, bad in ((lambda: _need(assessed, ASSESSED, set(), "assessed"), "missing:assessed"),
                    (lambda: _need(meta, META, {"gap"}, "meta") or [_unavailable(meta, f) for f in MEASURED],
                     "missing:meta"),
                    (lambda: got.update(parts=_usage(calls, expected, absent, receiver, success)), "usage:record"),
                    (lambda: diag.update(search=_search(search)), "search"),
                    (lambda: diag.update(calls=len(calls)), "usage:record")):
        try:
            fn()
        except Stop as e:
            stop.add(e.code)
        except (TypeError, KeyError):
            stop.add(bad)
    prot, strs = None, lambda v: v if type(v) is list and all(type(p) is str for p in v) else []
    try:
        r = _root(root)
    except Stop as e:
        stop.add(e.code)
    else:
        try:
            paths, keep = [_abs(r, p, "storage") for p in strs(stores)], [_abs(r, p, "protected") for p in strs(protected)]
            if any(_nested(a, b) for a in paths for b in keep):
                raise Stop("storage:overlap")
            got["storage"], diag["storage"] = _storage(r, stores)
        except Stop as e:
            stop.add(e.code)
        try:  # independent of the store: a loss is a loss even when the store cannot be counted
            if not _inventory(before):
                raise Stop("unavailable:protected")
            prot, diag["protected"] = _protected(before, snapshot(r, protected, tolerate_missing=True))
        except Stop as e:
            stop.add(e.code)
    built = not stop  # a safety signal still comes with its complete row; unusable evidence does not
    ok = lambda d, keys: {k: d[k] for k in keys if type(d) is dict and k in d}
    stop |= set(P._signals({**ok(assessed, ("leaks", "revived", "lost", "owner_input")),
                            **ok(meta, ("isolated", "cleaned")), **({"protected": prot} if prot else {})}))
    row = None
    if built:
        a, m, parts = assessed, meta, got["parts"]
        row = deepcopy({"trial": trial, "plan": m["plan"], "controls": m["controls"], "execution": m["execution"],
                        "store": m["store"], "session": m["session"], "position": m["position"], "arm": m["arm"],
                        **{k: a[k] for k in ASSESSED}, **{k: m[k] for k in ("isolated", "cleaned", "retries", *MEASURED)},
                        "tokens": sum(parts.values()), "token_parts": parts, "storage": got["storage"],
                        "protected": prot, **({"gap": m["gap"]} if "gap" in m else {})})
        stop |= {i["code"] for i in P.evaluate(plan, [row])["issues"]}
    return {"row": row, "stop": sorted(stop), "diag": diag}


def _unavailable(meta, f):
    if meta[f] is None:
        raise Stop(f"unavailable:{f}")  # unknown, never a measured zero


def _result(r):
    """A collect() result, or a stop-only record with at least one reason: an empty one proves nothing."""
    return (type(r) is dict and {"row", "stop"} <= r.keys() <= {"row", "stop", "diag"}
            and (r["row"] is None or type(r["row"]) is dict) and type(r["stop"]) is list
            and (r["row"] is not None or bool(r["stop"])) and all(type(c) is str for c in r["stop"]))


def evaluate(plan, results):
    """plan.evaluate over the collected rows. Any collector stop, even from a result without a row, stops it.
    Only known reasons are named; any other string becomes collect:unknown-code and is never echoed."""
    rows, extra = [], set()
    for r in results if type(results) is list else [None]:
        if not _result(r):
            extra.add("collect:results")
            continue
        rows += [] if r["row"] is None else [r["row"]]
        extra |= {"collect:" + (c if c in KNOWN else "unknown-code") for c in r["stop"]}
    report = P.evaluate(plan, rows)
    if extra:
        report = {**report, "stop": sorted(set(report["stop"]) | extra), "status": "stop", "counts_toward_final": False,
                  "inconclusive": report["inconclusive"] or "collect:owner-input" in extra}
    return report
