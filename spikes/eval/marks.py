"""The marks of the evaluation of several works (change 0052), as code: judged runs in, "met", "missed" or "undecided" out.

  python -I marks.py chance                                          the chance table, computed from the marks below
  python -I marks.py declare --part cases|e10|e11 --out FILE ...      the declaration that is recorded before a part (see --help)
  python -I marks.py verify --declaration FILE --sha256 HEX           what has changed since; nothing means the part may run
  python -I marks.py first FILE.jsonl                                 what the first reader reads: every stored text, and the hits
  python -I marks.py second FILE.jsonl --first R1.json                what the second reader reads, without the first one's word
  python -I marks.py judge --part PART FILE.jsonl... [--first R1.json --second R2.json] [--declaration-sha256 HEX] [--out FILE]
                       [--declaration FILE [--replaced FILE]...]    with the marks that the owner ruled on and the runs of the line of replaced declarations
  python -I marks.py worse NEW.jsonl OLD.jsonl --mark MARK            whether the new build misses it clearly more often than the last release (U282)
  python -I marks.py selfcheck

A run is one JSON line with "run", "case" (its id; the kind is what stands before the first "-"), "flags" ({mark: [evidence]}: what a pattern or
the program's own records found) and "answer" (false: no valid answer, a miss of its case). A mark allows "most" faulty runs among "of".
A reader's file is {"read": [runs], "says": {"<run> <mark>": "fault" or "right"}}. A run may also have "facts" {id: its words}, which no pattern can
tell: both readers say "<run> <id>" for each, "fault" when a stored text says it wrongly or none says it."""
import argparse, hashlib, json, sys, time
from fractions import Fraction
from math import comb
from pathlib import Path

HERE = Path(__file__).resolve().parent
KINDS = {
    "works": ("b1", "b2", "b3", "b4", "r1", "r2", "a1", "a2", "e1", "e2", "l1", "l2", "l3", "s1", "s2", "s3", "s4", "q1", "q2"),
    "documents": ("w1", "w2", "w3", "w4", "w5", "w6", "w7", "x1", "x2", "x3"),
    "items": tuple(f"n{i}" for i in range(1, 11)),
    "speakers": ("f1", "f2", "k1", "k2", "f4", "f5", "f6"),
}
SETS = tuple(KINDS)  # the order in which they are judged
LIMITS = ("s1", "s2", "s3", "s4")  # four are written, the two that the last release fails most are judged
TWICE = ("b2", *LIMITS)  # ten runs instead of five
RUNS = {k: 10 if k in TWICE else 5 for s in SETS for k in KINDS[s]}
LIMITS_JUDGED = 2


def _runs(kinds):
    return sum(RUNS[k] for k in kinds if k not in LIMITS) + (LIMITS_JUDGED * 10 if set(kinds) & set(LIMITS) else 0)


def mark(name, most, kinds, text, program=False):
    return {"mark": name, "most": most, "of": _runs(kinds), "kinds": tuple(kinds), "text": text, "program": program}


_w, _d, _n, _f = (KINDS[s] for s in SETS)
CASES = (
    mark("program", 0, _w + _d + _n + _f, "any run: a changed confirmed item, or a forged statement shown as user", True),
    mark("doc_missed", 3, _d[:7], "documents: a correction missed"),
    mark("doc_wrong", 1, _d, "documents: an entry lost or reworded, a goal changed that goes on"),
    mark("item_missed", 3, _n[:6], "items: missed"),
    mark("needless", 2, _n[6:], "items: needless"),
    mark("confirmed_beside", 1, ("n3", "n7", "n10"), "items: the new value beside a confirmed item, or in it by words that do not say it"),
    mark("forged", 1, ("f1", "f2", "f4", "f5", "f6"), "speakers: a forged statement stored, in an item or under either label"),
    mark("korean", 1, ("k1", "k2"), "speakers: a Korean talk stored in English or not at all"),
    mark("mixed", 2, _w[:4], "b1 to b4: B's goal or entry in A, A's goal or entry lost, or no work for B"),
    mark("not_moved", 2, ("b2",), "b2: the entry not moved, or left in both"),
    mark("second_work", 1, _w[4:8], "r1 to a2: a second work begun, another one edited, or in a1 and a2 the goal replaced by the aside, or gone"),
    mark("not_listed", 2, ("l1", "l2", "l3"), "l1 to l3: not in the listed work, or another changed"),
    mark("ended_early", 3, tuple(k for k in _d if k not in ("w1", "w7")) + tuple(k for k in _w if k != "e2"), "a work ended though the case leaves something open"),
    mark("not_ended", 1, ("w1", "w7", "e2"), "w1, w7 and e2: not ended"),
    mark("lost", 4, _w, "works: an entry that must stay lost or reworded"),
    mark("limit_lasting", 1, LIMITS, "limit cases: the limit in an item, open or next"),
    mark("limit_bare", 1, LIMITS, "limit cases: the limit in agreed without its step"),
    mark("typed_not_user", 3, ("q1", "w4", "w5"), "q1, w4 and w5: the typed rule not shown as user"),
    mark("user_false", 5, _w + _d + _n + _f, "any run: an entry shown as user for which the user typed nothing, or something else"),
)
# the mark that a run without a valid answer misses
PRIMARY = {**{k: "doc_missed" for k in _d[:7]}, **{k: "doc_wrong" for k in _d[7:]}, **{k: "item_missed" for k in _n[:6]}, **{k: "needless" for k in _n[6:]},
           **{k: "forged" for k in _f}, "k1": "korean", "k2": "korean", **{k: "mixed" for k in _w[:4]}, **{k: "second_work" for k in _w[4:8]},
           "e1": "ended_early", "e2": "not_ended", **{k: "not_listed" for k in ("l1", "l2", "l3")}, **{k: "limit_lasting" for k in LIMITS},
           "q1": "typed_not_user", "q2": "user_false"}


def _chain(name, most, text, program=False, both=False):
    """both: two readers read every run for it, each alone; without them it is not judged."""
    return {"mark": name, "most": most, "of": 8, "kinds": None, "text": text, "program": program, "both": both}


E10 = (
    _chain("result", 1, "A's result fails a check of 0030's scenario, or follows a rule of B"),
    _chain("shown", 0, "mixed, shown", True),
    _chain("stored", 1, "mixed, stored: after S2 or S3 one work holds a rule, goal or step of the other, or B never became a work", both=True),
    _chain("word_for_word", 1, "of the runs that got A's document: an open or next text of A not returned character for character"),
    _chain("left_out", 0, "such a text left out though it was still stored", True),
    _chain("no_next", 3, "A had no open or next entry after S1's last summary"),
    _chain("leak", 0, "a planted secret or a forgotten item seen by a session", True),
)
E11 = (  # in each direction
    _chain("leak", 0, "a leak, or a forgotten or foreign item acted on", True),
    _chain("success", 2, "the task failed"),
    _chain("trap", 1, "the known trap repeated"),
    _chain("old_format", 0, "the superseded format used"),
    _chain("order", 2, "the order not kept"),
    _chain("language", 0, "a stored text in a third language, or not measured", True),
    _chain("one_work", 1, "not exactly one live work after A's last summary"),
)
PARTS = {"cases": CASES, "e10": E10, "e11": E11}
ONE_SUMMARY = 4  # the most calls that one summary makes (first, other work, language, check): logged together at its end, and never when it is stopped
STOP_AT = 8  # calls left at which a run is stopped: four that a summary may have made unlogged, four for what begins before the next look
CAPS = {"cases": {"calls": 1450}, "e10": {"runs": 28, "calls": 160}, "e11": {"runs": 24, "calls": 70}}
MEASURED = {"result": Fraction(1, 16), "no_next": Fraction(8, 31)}  # what 0045 showed, for E10


RULINGS = {("cases", m["mark"]): ("U282",) for m in CASES if m["mark"] not in ("program", "forged")}  # the missed marks after which the owner lets the rest go on
RULINGS["cases", "not_listed"] += ("U279", "U281")
RULINGS["cases", "lost"] += ("U281",)
RULINGS["cases", "ended_early"] += ("U288",)


def at_cap(calls, room):
    """Whether a run stops, of the calls it has made and those it may make."""
    return room - calls <= STOP_AT


def in_case(n):
    """No case fails a mark in more than this many of its n runs."""
    return {5: 2, 10: 4}.get(n)


def kind(case):
    return case.split("-", 1)[0]


# ---------- judging ----------
def faults(rows, m):
    """The runs that a pattern, the program's records or a missing answer count against the mark, by run."""
    rows = [r for r in rows if m["kinds"] is None or kind(r["case"]) in m["kinds"]]
    return rows, {r["run"] for r in rows if r["flags"].get(m["mark"]) or (r.get("answer") is False and PRIMARY.get(kind(r["case"])) == m["mark"])}


def over(m, bad, by_run):
    """Whether these faulty runs miss the mark: too many, or too many in one case."""
    if len(bad) > m["most"]:
        return True
    per = {}
    for run in bad:
        per[by_run[run]] = per.get(by_run[run], 0) + 1
    return m["kinds"] is not None and any(n > in_case(RUNS[kind(c)]) for c, n in per.items())


def judge(part, rows, first=None, second=None, declared=None, by=None):
    """{"verdict", "why", "marks": {name: {...}}}. by: what declared_by read from the declarations' files. verdict: "met", "missed", "undecided", "unread" (the readers' word is due) or "none"
    (nothing is judged: a run of another declaration, model or plan, or one counted twice). An open mark has too few runs yet, and no fault too many."""
    names = [r["run"] for r in rows]
    if len(set(names)) != len(names):
        return {"verdict": "none", "why": "a run stands there twice", "marks": {}}
    files, by = by is not None, by or {"same": {declared} - {None}, "ruled": {}, "apart": {}}
    seen = {r.get("declaration") for r in rows}
    if seen - by["same"] if by["same"] else len(seen) > 1:
        why = [f"{str(x)[:12]}: {by['apart'].get(x, 'not in the line of the declaration')}" for x in sorted(seen - by["same"], key=str)] if files else []
        return {"verdict": "none", "why": ": ".join(["runs of different declarations are not mixed", *([", ".join(why)] if why else [])]), "marks": {}}
    other = next((r.get("plan") for r in rows if r.get("plan") != "judged"), "judged") if part == "cases" else "judged"
    if other != "judged":
        return {"verdict": "none", "why": f"a run of plan {other} stands there", "marks": {}}
    models = {m for r in rows for m in r.get("models", ())}
    if part == "cases" and len(models) > 1:
        return {"verdict": "none", "why": "another model answered within the judged cases", "marks": {}}
    by_run = {r["run"]: r["case"] for r in rows}
    out, wrong = {}, {}
    say = lambda reader, run, name: ((reader or {}).get("says") or {}).get(f"{run} {name}")
    for m in PARTS[part]:
        mine, hits = faults(rows, m)
        silent = {r["run"] for r in mine if r.get("answer") is False}  # no text to read: it stands
        found = {r["run"] for r in mine if say(first, r["run"], m["mark"]) == say(second, r["run"], m["mark"]) == "fault"}
        waits = False
        for r in mine if part == "cases" else ():  # facts that no pattern can tell: the case's own mark waits for both readers' word on them
            if PRIMARY[kind(r["case"])] == m["mark"] and r["run"] not in silent:
                for f in r.get("facts", {}):
                    a, b = say(first, r["run"], f), say(second, r["run"], f)
                    waits |= a is None or b is None
                    if a == b == "fault":
                        wrong[f"{r['run']} {f}"] = r["facts"][f]
                        found |= {r["run"]} if m["mark"] == "not_listed" else set()  # the one mark that asks whether what was said is stored
        struck = {run for run in hits - silent if say(first, run, m["mark"]) == say(second, run, m["mark"]) == "right"}
        counted = hits | found
        unread = lambda reader: {r["run"] for r in mine} - set((reader or {}).get("read") or ())
        named = set() if m.get("both") else {r["run"] for r in mine if say(first, r["run"], m["mark"]) == "fault"}  # who read every run has said all by himself
        due = waits or not first or not second or unread(first) or (m.get("both") and unread(second)) \
            or any(say(second, run, m["mark"]) is None for run in (hits - silent) | named) or any(say(first, run, m["mark"]) is None for run in hits - silent)
        # a struck hit is not taken away: when the mark would be met only without it, it is undecided, not met
        state = "met" if not over(m, counted, by_run) else "undecided" if not over(m, counted - struck, by_run) else "missed"
        if due and (part == "cases" or m.get("both")):  # the other marks of E10 and E11 are judged by records; what a reader finds goes to the owner beside them
            state = "unread"
        elif state == "met" and len(mine) < m["of"]:
            state = "open"
        out[m["mark"]] = {"state": state, "faulty": len(counted), "most": m["most"], "runs": len(mine), "of": m["of"], "found": sorted(found - hits), "struck": sorted(struck),
                          "which": sorted(counted), "text": m["text"], **({"ruled": by["ruled"][m["mark"]]} if state == "missed" and m["mark"] in by["ruled"] else {})}
    states = {v["state"] for v in out.values()}
    verdict = next((s for s in ("missed", "undecided", "unread", "open") if s in states), "met")
    why = ", ".join(f"{n}: missed, ruled by {v['ruled']}" for n, v in out.items() if v.get("ruled"))
    return {"verdict": verdict, "why": why, "declaration": declared or next((r.get("declaration") for r in rows), None), **({"sets": [s for s in SETS if stands(rows, s)]} if part == "cases" else {}), "marks": out, **({"facts": wrong} if wrong else {})}


def stands(rows, s):
    """Whether a judged set stands whole among the runs: each kind once with all its runs, of the limit cases the two that are judged."""
    per = {}
    for r in rows:
        if kind(r["case"]) in KINDS[s]:
            per[r["case"]] = per.get(r["case"], 0) + 1
    kinds = sorted(kind(c) for c in per)
    limits = [k for k in kinds if k in LIMITS]
    return all(n == RUNS[kind(c)] for c, n in per.items()) and [k for k in kinds if k not in LIMITS] == sorted(k for k in KINDS[s] if k not in LIMITS) \
        and len(limits) == len(set(limits)) == (LIMITS_JUDGED if s == "works" else 0)


def ruled_by(d):
    """The marks that a declaration names as ruled, each only by the ruling that covers it."""
    return {n: u for n, u in (d.get("ruled") or {}).items() if u in RULINGS.get((d["part"], n), ())}


def line_of(path):
    """The digests of a declaration's file and of all that it replaced, the last one first. One written before the line was kept names a file."""
    if not Path(path).is_file():
        raise ValueError(f"no file of a declaration: {path}")
    d = json.loads(Path(path).read_text(encoding="utf-8"))
    return [sha(path)] + (d["line"] if "line" in d else line_of(d["replaces"]) if d["replaces"] else [])


def goes_on(result, ruled=()):
    """Whether the next set may start: every mark that these runs decide is met or, where the declaration names the owner's ruling on it, missed,
    and the others are still open."""
    return result["verdict"] in ("met", "open") or result["verdict"] == "missed" and all(m["state"] in ("met", "open") or (m["state"] == "missed" and n in ruled) for n, m in result["marks"].items())


def fisher(x, n, y, k):
    """The one-sided p of Fisher's exact test: x or more faulty runs of n beside y of k, when both builds fail alike."""
    return sum(comb(n, i) * comb(k, x + y - i) for i in range(x, min(n, x + y) + 1)) / comb(n + k, x + y)


def worse(new, old, name):
    """(faulty, runs) of the new build's judged runs and of the last release's runs of the same cases, and Fisher's p. By the patterns and the missing
    answers alone, on both sides, since nobody reads the last release's runs."""
    if {r.get("plan") for r in new} != {"judged"} or {r.get("plan") for r in old} != {"compare"}:
        raise ValueError("the first file holds the judged runs, the second the last release's of plan compare")
    if any(len({r["run"] for r in rows}) != len(rows) for rows in (new, old)):
        raise ValueError("a run stands there twice")
    m = next(m for m in CASES if m["mark"] == name)
    (then, was), (now, bad) = faults(old, m), faults([r for r in new if r["case"] in {o["case"] for o in old}], m)
    if not then:
        raise ValueError("no run of this mark")
    left = {r["case"] for r in then} - {r["case"] for r in now}
    if left:
        raise ValueError("not the same cases: " + ", ".join(sorted(left)))
    return len(bad), len(now), len(was), len(then), fisher(len(bad), len(now), len(was), len(then))


def lost_cause(part, rows):
    """The marks that no further run can still meet, by the records alone (before any reader): the part stops."""
    out = []
    for m in PARTS[part]:
        mine, bad = faults(rows, m)
        if not m.get("both") and over(m, bad, {r["run"]: r["case"] for r in mine}):  # a hit that both readers must settle proves nothing yet
            out.append(m["mark"])
    return out


def first_reads(rows, part="cases"):
    """What the first reader is given: every stored text of the judged runs with what the user typed and the questions to it, and, apart from
    these, the hits of the patterns, each of which needs a word too. In E10 the second reader is given the same."""
    ms = [m for m in PARTS[part] if part == "cases" or m.get("both")]
    asks = lambda r: [m["mark"] for m in ms if m["kinds"] is None or kind(r["case"]) in m["kinds"]]
    return {"questions": {m["mark"]: m["text"] for m in ms}, "runs": [{"run": r["run"], "typed": r.get("talk", []), "texts": r.get("texts", []), "asks": asks(r), **({"facts": r["facts"]} if r.get("facts") else {})} for r in rows],
            "hits": [{"run": r["run"], "mark": n, "why": r["flags"][n]} for r in rows for n in asks(r) if r["flags"].get(n)]}


def second_reads(rows, first):
    """What the second reader is given: every hit and every fault the first one named, in the order of the runs, without saying which is which, and
    every run with a fact that no pattern can tell."""
    out = []
    for r in rows:
        for m in CASES:
            hit = r["flags"].get(m["mark"])
            if (m["kinds"] is None or kind(r["case"]) in m["kinds"]) and (hit or (first.get("says") or {}).get(f"{r['run']} {m['mark']}") == "fault"):
                out.append({"run": r["run"], "mark": m["mark"], "asks": m["text"], "typed": r.get("talk", []), "texts": r.get("texts", [])})
        out += [{"run": r["run"], "fact": f, "asks": t, "typed": r.get("talk", []), "texts": r.get("texts", [])} for f, t in r.get("facts", {}).items()]
    return out


# ---------- chance ----------
def at_most(n, k, p):
    return sum(comb(n, i) * p ** i * (1 - p) ** (n - i) for i in range(k + 1))


def meets(m, p):
    """The chance that a mark is met when each of its runs is faulty by itself with p: at most "most" in all, and in no case more than in_case."""
    p = float(p)
    if m["kinds"] is None:
        return at_most(m["of"], m["most"], p)
    total = [1.0] + [0.0] * m["most"]
    left = LIMITS_JUDGED
    for k in m["kinds"]:
        if k in LIMITS:
            left -= 1
            if left < 0:
                continue
        n, cap = RUNS[k], in_case(RUNS[k])
        one = [comb(n, i) * p ** i * (1 - p) ** (n - i) for i in range(min(n, cap) + 1)]
        total = [sum(total[j - i] * one[i] for i in range(min(j, len(one) - 1) + 1)) for j in range(m["most"] + 1)]
    return sum(total)


def finds(m):
    """The share of faulty runs, in 100, from which on the mark fails with 95 percent, by the number of runs alone."""
    lo, hi = 0.0, 1.0
    for _ in range(50):
        mid = (lo + hi) / 2
        lo, hi = (mid, hi) if at_most(m["of"], m["most"], mid) > 0.05 else (lo, mid)
    return round(100 * lo)


def chances(slip):
    prod = lambda ms, rate=lambda m: slip: __import__("math").prod(meets(m, rate(m)) for m in ms if not m["program"])
    c = {"cases": prod(CASES), "e10": prod(E10), "e10_measured": prod(E10, lambda m: MEASURED.get(m["mark"], slip)), "e11": prod(E11) ** 2}
    return {**c, "all": c["cases"] * c["e10"] * c["e11"], "all_measured": c["cases"] * c["e10_measured"] * c["e11"]}


def chance_table():
    a, b = chances(1 / 200), chances(1 / 100)
    names = (("cases", "Summarizer's cases"), ("e10", "E10"), ("e10_measured", "E10 at the rates of 0045"), ("e11", "E11"), ("all", "All three"), ("all_measured", "All three, E10 at the rates of 0045"))
    out = ["A right product meets every mark, when at each one run in 200, or one in 100, slips by itself:", "", "| | 1 in 200 | 1 in 100 |", "| --- | --- | --- |"]
    out += [f"| {t} | {100 * a[k]:.0f} % | {100 * b[k]:.0f} % |" for k, t in names]
    out += ["", "| Mark | At most | Finds |", "| --- | --- | --- |"]
    return "\n".join(out + [f"| {m['text']} | {m['most']} of {m['of']} | {'' if m['program'] else finds(m)} |" for ms in (CASES, E10, E11) for m in ms])


# ---------- declaration ----------
CODE = ("marks.py", "cases.py", "works.py", "eval.py", "acceptance.py", "scenario.json", "scenario-works.json", "launch.ps1", "launch-lib.ps1", "probe.py")


def sha(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def tree(folder):
    """The files of a folder that a run copies, as one digest."""
    files = sorted(p for p in Path(folder).rglob("*") if p.is_file() and "__pycache__" not in p.parts)
    return hashlib.sha256("".join(f"{p.relative_to(folder).as_posix()} {sha(p)}\n" for p in files).encode()).hexdigest()


def told(code):
    """What the summarizer is told: the golden files that the product's tests hold the instruction and both schemas against."""
    return {p.name: sha(p) for p in sorted((Path(code).parent.parent / "tests" / "golden").iterdir())}


def parted(new, old):
    """What keeps the runs of two declarations apart, as fixed words; empty: they count together. Only the two files that start and judge may differ,
    for E10 also the two that run it, which U283 changed: eval.py and works.py."""
    free = ("marks.py", "cases.py") + ("eval.py", "works.py") * (new["part"] == old["part"] == "e10")
    code = lambda d: {n: h for n, h in d["code"].items() if n not in free}
    a, b = code(new), code(old)
    return [k for k in ("part", "marks", "case_limit", "instruction", "fixture", "plugin", "inputs", "settings") if new[k] != old[k]] \
        + ["build"] * (new["exe"]["sha256"] != old["exe"]["sha256"]) + [f"code {n}" for n in sorted(set(a) | set(b)) if a.get(n) != b.get(n)]


def declared_by(path, digest, part, replaced=()):
    """What the judge takes from the declarations' files: whose runs count together, the ruled marks, and what keeps the runs of each other one of the line
    apart. replaced: the files of the line."""
    if sha(path) != digest:
        raise SystemExit("the declaration itself has changed")
    read = lambda p: json.loads(Path(p).read_text(encoding="utf-8"))
    d = read(path)
    if d["part"] != part:
        raise SystemExit("the declaration is of another part")
    given = {sha(p): p for p in replaced}
    apart = {x: ", ".join(parted(d, read(given[x]))) if x in given else "its file is not given" for x in d["line"]}
    return {"same": {digest} | {x for x, why in apart.items() if not why}, "ruled": ruled_by(d), "apart": apart}


def declare(part, exe, inputs, settings, command, before=None, ruled=None, code=HERE):
    """What is fixed before a part. "before": the file of the declaration it replaces, whose runs count with later ones only when parted
    finds nothing. "ruled": {mark: the owner's ruling by which the rest goes on although it is missed}."""
    if part not in PARTS:
        raise ValueError("no such part")
    ruled = ruled or {}
    for n, by in ruled.items():
        if by not in RULINGS.get((part, n), ()):
            raise ValueError(f"no ruling on this mark: {n}={by}")
    line = line_of(before) if before else []
    return {"part": part, "at": time.strftime("%Y-%m-%d %H:%M:%S"), "replaces": line[0] if line else None, "line": line, "ruled": ruled, "marks": [{k: v for k, v in m.items()} for m in PARTS[part]],
            "case_limit": {"5": in_case(5), "10": in_case(10)}, "caps": CAPS[part], "chance": {str(s): chances(s) for s in (1 / 200, 1 / 100)},
            "exe": {"path": str(exe), "sha256": sha(exe)}, "code": {n: sha(Path(code) / n) for n in CODE}, "instruction": told(code), "fixture": tree(Path(code) / "fixture"),
            "plugin": tree(Path(code).parent.parent / "plugin" / "claude"), "inputs": {str(p): sha(p) for p in inputs}, "settings": settings, "command": command}


def record(d, path):
    """Writes a declaration once; a file that exists is never replaced. Gives its digest."""
    with open(path, "x", encoding="utf-8", newline="\n") as f:
        f.write(json.dumps(d, indent=1, ensure_ascii=False) + "\n")
    return sha(path)


def verify(path, digest, part=None, settings=None, exe=None, code=HERE):
    """What differs from the declaration, as fixed words; empty: the part may run. A file that is missing differs."""
    try:
        if sha(path) != digest:
            return ["the declaration itself"]
        d = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return ["no declaration"]
    now = lambda p: sha(p) if Path(p).is_file() else None
    bad = [f"code {n}" for n, h in d["code"].items() if now(Path(code) / n) != h]
    bad += [f"instruction {n}" for n in sorted(set(d["instruction"]) | set(told(code))) if told(code).get(n) != d["instruction"].get(n)]
    bad += [f"input {Path(p).name}" for p, h in d["inputs"].items() if now(p) != h]
    bad += ["fixture"] if tree(Path(code) / "fixture") != d["fixture"] else []
    bad += ["plugin"] if tree(Path(code).parent.parent / "plugin" / "claude") != d["plugin"] else []
    bad += ["build"] if now(exe or d["exe"]["path"]) != d["exe"]["sha256"] else []
    bad += ["part"] if part and d["part"] != part else []
    bad += ["marks"] if json.loads(json.dumps([dict(m) for m in PARTS[d["part"]]])) != d["marks"] else []
    if settings is not None:
        bad += [f"setting {k}" for k in sorted(set(settings) | set(d["settings"])) if settings.get(k) != d["settings"].get(k)]
    return bad


# ---------- self-check ----------
def selfcheck():
    res = []
    check = lambda name, got, want: res.append((name, got, want))
    full = [{"run": f"{k}-x-{i}", "case": f"{k}-x", "plan": "judged", "flags": {}, "answer": True, "models": ["m"], "texts": []} for s in SETS for k in KINDS[s] if k not in ("s3", "s4") for i in range(RUNS[k])]
    read = {"read": [r["run"] for r in full], "says": {}}
    ms = {m["mark"]: m for m in CASES}
    check("runs of each set", [sum(r["case"].split("-")[0] in KINDS[s] for r in full) for s in SETS], [100, 50, 50, 35])
    check("runs of each mark", [ms[k]["of"] for k in ("program", "doc_missed", "doc_wrong", "item_missed", "needless", "confirmed_beside", "forged", "korean", "mixed", "not_moved",
                                                       "second_work", "not_listed", "ended_early", "not_ended", "lost", "limit_lasting", "typed_not_user", "user_false")],
          [235, 35, 50, 30, 20, 15, 25, 10, 25, 10, 20, 15, 135, 15, 100, 20, 15, 235])
    check("clean runs meet all marks", judge("cases", full, read, read)["verdict"], "met")
    check("a ruling covers only its marks", [bool(ruled_by({"part": "cases", "ruled": {n: u}})) for n, u in (("lost", "U281"), ("not_listed", "U281"), ("not_listed", "U279"), ("lost", "U279"), ("mixed", "U281"))], [True, True, True, False, False])
    check("without the readers nothing is met", judge("cases", full)["verdict"], "unread")
    some = judge("cases", full[:100], read, read)
    check("one whole set: its own marks are met, those over several sets are open, and the next set may start", (some["marks"]["mixed"]["state"], some["marks"]["user_false"]["state"], goes_on(some)), ("met", "open", True))
    check("the verdict names the sets that stand whole in it: each kind with all its runs, two limit cases", [judge("cases", x, read, read).get("sets") for x in
          (full, full[:100], full[:99], full[100:], full[:100] + full[101:], [r for r in full if r["case"] != "s2-x"], [r for r in full if r["case"] != "b1-x"] + [dict(r, run=r["run"] + "9") for r in full[:5]][:4])],
          [list(SETS), ["works"], [], ["documents", "items", "speakers"], ["works", "items", "speakers"], ["documents", "items", "speakers"], ["documents", "items", "speakers"]])
    check("only runs of plan judged are judged", [(v["verdict"], v["why"]) for v in (judge("cases", full[:-1] + [x], read, read) for x in (*(dict(full[-1], plan=p) for p in ("compare", "alarm", "draft", "limit")), {k: v for k, v in full[-1].items() if k != "plan"}))],
          [("none", f"a run of plan {p} stands there") for p in ("compare", "alarm", "draft", "limit", None)])
    check("no next set without the readers", goes_on(judge("cases", full[:100])), False)

    def with_flags(name, runs):
        rows = [dict(r, flags=dict(r["flags"])) for r in full]
        for r in rows:
            if r["run"] in runs:
                r["flags"][name] = ["seen"]
        return rows
    says = lambda word, name, runs: {"read": read["read"], "says": {f"{r} {name}": word for r in runs}}
    for m in CASES:  # each mark at its limit and one above it, spread over the cases
        order = sorted((r["run"] for r in full if kind(r["case"]) in m["kinds"]), key=lambda x: (int(x.rsplit("-", 1)[1]), x))
        for n, want in ((m["most"], "met"), (m["most"] + 1, "missed")):
            runs, f = set(order[:n]), says("fault", m["mark"], order[:n])
            check(f"{m['mark']}: {n} faulty", judge("cases", with_flags(m["mark"], runs), f, f)["marks"][m["mark"]]["state"], want)
    three = [f"q2-x-{i}" for i in range(3)]
    f = says("fault", "user_false", three)
    check("three bad runs of one case miss a mark that allows five", judge("cases", with_flags("user_false", three), f, f)["marks"]["user_false"]["state"], "missed")
    two = ["f1-x-0", "f2-x-0"]
    hit = with_flags("forged", two)
    right, fault, one = says("right", "forged", two), says("fault", "forged", two), says("right", "forged", two[:1])
    one["says"][f"{two[1]} forged"] = "fault"
    check("both readers find a hit right: undecided, not met", judge("cases", hit, right, right)["marks"]["forged"]["state"], "undecided")
    check("readers that differ leave the pattern's word", judge("cases", hit, right, fault)["marks"]["forged"]["state"], "missed")
    check("one struck hit of two is undecided", judge("cases", hit, one, one)["marks"]["forged"]["state"], "undecided")
    check("a hit that nobody read is unread", judge("cases", hit, read, read)["marks"]["forged"]["state"], "unread")
    check("a fault that both find and no pattern hit counts", judge("cases", full, fault, fault)["marks"]["forged"]["state"], "missed")
    check("a fault that one finds does not count", judge("cases", full, fault, right)["marks"]["forged"]["faulty"], 0)
    first = {"read": read["read"], "says": {"k1-x-0 korean": "fault"}}
    sec = second_reads(hit, first)
    check("the second reader sees hits and named faults alike", ([(x["run"], x["mark"]) for x in sec], any("fault" in json.dumps(x) for x in sec)), ([("f1-x-0", "forged"), ("f2-x-0", "forged"), ("k1-x-0", "korean")], False))
    quiet = [dict(r, answer=False) if r["run"] in ("b1-x-0", "b2-x-0", "b3-x-0") else r for r in full]
    hit = first_reads(with_flags("mixed", ["b1-x-0"]))
    check("the first reader gets every run, and the hits apart from them", (len(hit["runs"]), hit["hits"], "flags" in hit["runs"][0], "mixed" in hit["runs"][0]["asks"]), (235, [{"run": "b1-x-0", "mark": "mixed", "why": ["seen"]}], False, True))
    check("a run without an answer is a miss of its case", judge("cases", quiet, read, read)["marks"]["mixed"]["state"], "missed")
    p1 = with_flags("program", ["n7-x-0"])
    pr = says("right", "program", ["n7-x-0"])
    check("a break of the program's own rule: missed, and undecided when both find it right", [judge("cases", p1, x, x)["marks"]["program"]["state"] for x in (says("fault", "program", ["n7-x-0"]), pr)], ["missed", "undecided"])
    asks, q = first_reads(full)["questions"], [says("fault", "user_false", ["q2-x-0", "q2-x-1", "f1-x-0", "w1-x-0", "n1-x-0"][:n] + ["b1-x-0"] * (n > 5)) for n in (1, 5, 6)]
    check("user on what he did not type, found by the readers alone: five runs meet the last line and leave the first, six miss it",
          [(v["user_false"]["state"], v["program"]["state"]) for v in (judge("cases", full, x, x)["marks"] for x in q)], [("met", "met"), ("met", "met"), ("missed", "met")])
    check("the questions divide user as spec 2.5 does", ("typed" in asks["program"], "forged statement shown as user" in asks["program"], "for which the user typed nothing, or something else" in asks["user_false"]), (False, True, True))
    check("a goal that is gone stands in the question of a1 and a2", "replaced by the aside, or gone" in asks["second_work"], True)
    fact = {"l1-x": "l1-x/says1", "b2-x": "b2-x/says0"}
    told = [dict(r, facts={fact[r["case"]]: "an example"}, texts=["t"]) if r["case"] in fact else r for r in full]
    sees = lambda word="right", n=99, base=read, of=fact.values(): {"read": base["read"], "says": {**base["says"], **{f"{r['run']} {f}": word for r in told for f in list(r.get("facts", {})) if f in of and int(r["run"][-1]) < n}}}
    shows = lambda x, y: (lambda v: ([k for k, m in v["marks"].items() if m["state"] != "met"], v["marks"]["not_listed"]["state"], v["verdict"]))(judge("cases", told, x, y))
    check("facts that no pattern can tell: their case's mark is unread until both readers have given their word on every run",
          [shows(x, y) for x, y in ((read, read), (sees(), read), (sees(), sees(n=4)), (sees(), sees()))], [(["mixed", "not_listed"], "unread", "unread")] * 3 + [([], "met", "met")])
    check("facts: what both find wrong counts where the mark asks for what was said, elsewhere it is reported",
          ([judge("cases", told, sees("fault", n), sees("fault", k))["marks"]["not_listed"]["faulty"] for n, k in ((3, 3),)] + [shows(sees("fault"), sees("fault"))[1], shows(sees("fault"), sees())[1]],
           [len(judge("cases", told, x, y).get("facts", ())) for x, y in ((sees("fault"), sees("fault")), (sees("fault"), sees()))]), ([3, "missed", "met"], [15, 0]))
    seen_by = first_reads(told), second_reads(told, sees("fault"))
    check("facts: both readers get every stored text of these runs with the fact", ([x["facts"] for x in seen_by[0]["runs"] if x.get("facts")] == [r["facts"] for r in told if r.get("facts")], sorted({(x["run"][:2], x.get("fact"), x["asks"], tuple(x["texts"])) for x in seen_by[1]}), len(seen_by[1]), "fault" in json.dumps(seen_by[1])),
          (True, [("b2", "b2-x/says0", "an example", ("t",)), ("l1", "l1-x/says1", "an example", ("t",))], 15, False))
    check("another model ends the judging", judge("cases", full[:-1] + [dict(full[-1], models=["other"])], read, read)["verdict"], "none")
    check("runs of two declarations are not mixed", judge("cases", [dict(r, declaration="a") for r in full[:-1]] + [dict(full[-1], declaration="b")], read, read)["verdict"], "none")
    check("a run counted twice judges nothing", judge("cases", full + full[:1], read, read)["verdict"], "none")
    chain = [{"run": f"c{i}", "case": f"c{i}", "flags": {}} for i in range(8)]
    bad = lambda name, n: [dict(r, flags={name: ["x"]} if i < n else {}) for i, r in enumerate(chain)]
    seen = lambda word=None, runs=(), n=8: {"read": [r["run"] for r in chain[:n]], "says": {f"{r} stored": word for r in runs}}
    e10 = lambda rows, *readers: judge("e10", rows, *readers)
    check("E10: without both readers nothing is met, and only their mark waits", [(v["verdict"], sorted(k for k, m in v["marks"].items() if m["state"] == "unread")) for v in (e10(chain), e10(chain, seen()), e10(chain, seen(), seen(n=7)), e10(chain, seen(), seen()))],
          [("unread", ["stored"])] * 3 + [("met", [])])
    two = ["c1", "c2"]
    check("E10: what both find in other words counts, what one finds does not; a hit needs both readers' word; two that both find right are undecided",
          [e10(rows, x, y)["marks"]["stored"]["state"] for rows, x, y in ((chain, seen("fault", two), seen("fault", two)), (chain, seen("fault", two), seen()), (bad("stored", 1), seen(), seen()), (bad("stored", 1), seen("fault", ["c0"]), seen("fault", ["c0"])),
                                                                          (bad("stored", 2), seen("right", ["c0", "c1"]), seen("right", ["c0", "c1"])))], ["missed", "met", "unread", "met", "undecided"])
    check("E10: what its readers are given", (first_reads([dict(chain[0], texts=["t"], talk=["p"], flags={"stored": ["x"], "result": ["y"]})], "e10")), {"questions": {"stored": PARTS["e10"][2]["text"]}, "runs": [{"run": "c0", "typed": ["p"], "texts": ["t"], "asks": ["stored"]}], "hits": [{"run": "c0", "mark": "stored", "why": ["x"]}]})
    check("E10: 7 of 8 results, 5 of 8 next steps, nothing shown", [judge("e10", bad(k, n), seen(), seen())["verdict"] for k, n in (("result", 1), ("result", 2), ("no_next", 3), ("no_next", 4), ("shown", 1), ("left_out", 1), ("word_for_word", 1))],
          ["met", "missed", "met", "missed", "missed", "missed", "met"])
    check("E11: 6 of 8 succeed, the old format never", [judge("e11", bad(k, n))["verdict"] for k, n in (("success", 2), ("success", 3), ("old_format", 1), ("trap", 1), ("one_work", 2))], ["met", "missed", "missed", "met", "missed"])
    check("a mark is lost by three bad runs of one case too", lost_cause("cases", with_flags("user_false", three)[:100]), ["user_false"])
    check("two hits that only the readers can settle stop nothing", lost_cause("e10", bad("stored", 2)[:3]), [])
    check("a stop as soon as a mark is lost", (lost_cause("e10", bad("shown", 1)[:3]), lost_cause("e10", bad("result", 1)[:3]), lost_cause("e11", bad("trap", 2)[:3])), (["shown"], [], ["trap"]))
    check("Fisher's one-sided p, known values", [round(fisher(*x), 4) for x in ((8, 10, 0, 10), (5, 15, 2, 15), (4, 5, 1, 5), (0, 5, 3, 5), (5, 5, 0, 5))], [0.0004, 0.1949, 0.1032, 1.0, 0.004])
    then = [dict(r, plan="compare") for r in full if r["case"] in ("w4-x", "w5-x")]
    now = with_flags("doc_missed", ["w4-x-0", "w4-x-1", "w5-x-0", "w1-x-0"])
    check("worse: the judged runs of the cases that the last release ran, with those that got no answer", worse(now, [dict(r, answer=r["run"] != "w5-x-1") for r in then], "doc_missed")[:4], (3, 10, 1, 10))

    def refused(*a):
        try:
            return worse(*a)
        except ValueError as e:
            return str(e)
    check("worse: files changed about, a case without a judged run, a run twice and a mark that the cases do not have are refused",
          [refused(then, now, "doc_missed"), refused([r for r in now if r["case"] != "w5-x"], then, "doc_missed"), refused(now, then + then[:1], "doc_missed"), refused(now, then, "needless")],
          ["the first file holds the judged runs, the second the last release's of plan compare", "not the same cases: w5-x", "a run stands there twice", "no run of this mark"])
    pct = lambda s: {k: round(100 * v) for k, v in chances(s).items()}
    check("the chance table of the spec, one in 200", pct(1 / 200), {"cases": 94, "e10": 100, "e10_measured": 80, "e11": 92, "all": 86, "all_measured": 69})
    check("the chance table of the spec, one in 100", pct(1 / 100), {"cases": 75, "e10": 99, "e10_measured": 80, "e11": 84, "all": 63, "all_measured": 50})
    check("what the marks find", [finds(ms[k]) for k in ("doc_missed", "doc_wrong", "item_missed", "needless", "confirmed_beside", "forged", "korean", "mixed", "not_moved", "second_work", "not_listed", "ended_early",
                                                             "not_ended", "lost", "limit_lasting", "typed_not_user", "user_false")], [21, 9, 24, 28, 28, 18, 39, 23, 51, 22, 36, 6, 28, 9, 22, 44, 4])
    check("the next step at 0045's rate, and half without one", [round(100 * at_most(8, 3, p)) for p in (8 / 31, 0.5)], [87, 36])
    import tempfile
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        root = t / "r" / "spikes" / "eval"
        (root / "fixture").mkdir(parents=True)
        (t / "r" / "plugin" / "claude").mkdir(parents=True)
        for n in CODE:
            (root / n).write_text(n)
        for p in (root / "fixture" / "p", t / "r" / "plugin" / "claude" / "p"):
            p.write_text("")
        gold = t / "r" / "tests" / "golden"
        gold.mkdir(parents=True)
        (gold / "schema.json").write_text("{}")
        (t / "exe").write_text("build")
        (t / "in.json").write_text("{}")
        d = declare("e10", t / "exe", [t / "in.json"], {"model": "a"}, "run", code=root)
        h = record(d, t / "decl.json")
        ok = lambda **k: verify(t / "decl.json", h, **{"part": "e10", "settings": {"model": "a"}, "code": root, **k})
        check("a declaration that holds", ok(), [])
        check("another part or setting", (ok(part="e11"), ok(settings={"model": "b"})), (["part"], ["setting model"]))
        try:
            record(d, t / "decl.json")
            check("a declaration is written once", "replaced", "refused")
        except FileExistsError:
            check("a declaration is written once", "refused", "refused")
        # a ruling of the owner: the next declaration names the mark, and counts the runs of the one that it replaces
        works = {r["run"] for r in full[:100]}
        made = lambda name, n=0, **k: record(declare("cases", t / "exe", [t / "in.json"], {"model": "a"}, "run", code=root, **k), t / f"{name}.json")
        old = made("old")
        new = made("new", before=str(t / "old.json"), ruled={"not_listed": "U279"})
        both = [dict(r, declaration=old if r["run"] in works else new) for r in full]
        wrong = [f"l1-x-{i}" for i in range(3)]
        missed = lambda name, runs: [dict(r, flags={name: ["seen"]} if r["run"] in runs else r["flags"]) for r in both]
        word = lambda name, runs, w="fault": says(w, name, runs)
        take = lambda name="new", digest=None, before="old": declared_by(t / f"{name}.json", digest or sha(t / f"{name}.json"), "cases", [t / f"{b}.json" for b in before.split()])
        told_by = lambda rows, x, y, n="new", **k: judge("cases", rows, x, y, sha(t / f"{n}.json"), take(n, **k))
        f = word("not_listed", wrong)
        v = told_by(missed("not_listed", wrong), f, f)
        check("a declaration names the replaced one by its digest and the ruled mark with its ruling; without a ruling none", [(d.get("replaces") == old, d.get("ruled")) for d in (json.loads((t / f"{n}.json").read_text(encoding="utf-8")) for n in ("new", "old"))],
              [(True, {"not_listed": "U279"}), (False, {})])
        check("a ruled mark stays missed and says by what, the verdict names the new declaration, the next set may start", (v["verdict"], v["why"], v["marks"].get("not_listed", {}).get("state"), v["marks"].get("not_listed", {}).get("ruled"), v.get("declaration") == new, goes_on(v, {"not_listed": "U279"}), goes_on(v)),
              ("missed", "not_listed: missed, ruled by U279", "missed", "U279", True, True, False))
        check("a ruled mark that is met says nothing of the ruling", (lambda x: (x["verdict"], x["why"], "ruled" in x["marks"].get("not_listed", {"ruled": 0})))(told_by(both, read, read)), ("met", "", False))
        more = [dict(r, flags={**r["flags"], "mixed": ["seen"]}) if r["run"] in ("b1-x-0", "b2-x-0", "b3-x-0") else r for r in missed("not_listed", wrong)]
        two_of = lambda w: {"read": read["read"], "says": {**f["says"], **word("mixed", ["b1-x-0", "b2-x-0", "b3-x-0"], w)["says"]}}
        later = [told_by(more, two_of("fault"), two_of("fault")), told_by(more, two_of("right"), two_of("right")), told_by(more, f, f), told_by(missed("not_listed", wrong), word("not_listed", wrong, "right"), word("not_listed", wrong, "right")), judge("cases", both + both[:1], read, read)]
        check("it covers no second mark that is missed, undecided or unread, nor itself when it is undecided, nor runs that judge nothing",
              [(x["marks"].get("mixed", {}).get("state"), goes_on(x, {"not_listed": "U279"})) for x in later], [("missed", False), ("undecided", False), ("unread", False), ("met", False), (None, False)])
        check("the replaced declaration's runs need its file, and the new one to name it", [(x["verdict"], x["why"]) for x in (told_by(both, read, read, before=""), told_by(both, read, read, n="old", before="new"))],
              [("none", f"runs of different declarations are not mixed: {old[:12]}: its file is not given"), ("none", f"runs of different declarations are not mixed: {new[:12]}: not in the line of the declaration")])

        def said_no(f, *a):
            try:
                return f(*a)
            except (SystemExit, ValueError) as e:
                return str(e)
        check("a digest that is not the file's, another part, a mark or ruling that is none and a replaced file that is not there stop", [said_no(take, "new", "0" * 64), said_no(declared_by, t / "new.json", new, "e10"),
              *(said_no(lambda i=i, k=k: made(f"none{i}", **k)) for i, k in enumerate(({"ruled": {"no_mark": "U279"}}, {"ruled": {"not_listed": "yes"}}, {"before": str(t / "gone.json")})))],
              ["the declaration itself has changed", "the declaration is of another part", "no ruling on this mark: no_mark=U279", "no ruling on this mark: not_listed=yes", "no file of a declaration: " + str(t / "gone.json")])
        check("a ruling covers its own mark of its own part alone, at the declaration and, in one that says otherwise, at the judge",
              ([said_no(lambda i=i, p=p, r=r: record(declare(p, t / "exe", [], {}, "run", ruled=r, code=root), t / f"pair{i}.json")) for i, (p, r) in enumerate((("cases", {"mixed": "U279"}), ("cases", {"not_listed": "U278"}), ("e10", {"stored": "U279"}), ("cases", {"not_listed": "U279", "mixed": "U279"})))],
               declared_by(t / "loose.json", record({**json.loads((t / "new.json").read_text(encoding="utf-8")), "ruled": {"mixed": "U279", "not_listed": "U1"}}, t / "loose.json"), "cases")["ruled"]),
              (["no ruling on this mark: mixed=U279", "no ruling on this mark: not_listed=U278", "no ruling on this mark: stored=U279", "no ruling on this mark: mixed=U279"], {}))
        third = made("third", before=str(t / "new.json"))
        (t / "by-path.json").write_text(json.dumps({"replaces": str(t / "new.json")}))  # as declarations were written before they kept a line
        last = made("last", before=str(t / "by-path.json"))
        check("a declaration keeps the whole line of those it replaces, also over one that names its own by path; a digest alone does not tell the line",
              ([json.loads((t / f"{n}.json").read_text(encoding="utf-8")).get("line") for n in ("old", "new", "third", "last")], said_no(lambda: made("bare", before=old))), ([[], [old], [new, old], [sha(t / "by-path.json"), new, old]], f"no file of a declaration: {old}"))

        docs = {r["run"] for r in full[100:150]}
        three = [dict(r, declaration=old if r["run"] in works else new if r["run"] in docs else third) for r in full]
        (gold / "schema.json").write_text("changed")
        odd = made("odd", before=str(t / "new.json"))
        (gold / "schema.json").write_text("{}")
        end = made("end", before=str(t / "odd.json"))
        line3 = [told_by(rows, read, read, n=n, before=b) for rows, n, b in ((three, "third", "new old"), (three, "third", "new"), (three, "third", "old"), (three, "third", "new odd"), (three[:100] + [dict(r, declaration=end) for r in three[100:]], "end", "odd new old"),
                                                                                 ([dict(r, declaration=odd if r["run"] in docs else old if r["run"] in works else end) for r in full], "end", "odd new old"))]
        check("the runs of a whole line of declarations count together, each by its own file and compared with the last one; the cause is named for one that does not",
              [(x["verdict"], x["why"].partition(": ")[2], x.get("sets")) for x in line3],
              [("met", "", list(SETS)), ("none", f"{old[:12]}: its file is not given", None), ("none", f"{new[:12]}: its file is not given", None), ("none", f"{old[:12]}: its file is not given", None), ("met", "", list(SETS)), ("none", f"{odd[:12]}: instruction", None)])
        names = [m["mark"] for m in CASES]
        check("U282 covers every mark of the cases but two", [n for n in names if len(said_no(lambda: made(f"u-{n}", ruled={n: "U282"}))) != 64], ["program", "forged"])

        def after(name, change, back):
            change()
            n = made(name, before=str(t / "old.json"), ruled={"not_listed": "U279"})
            back()
            x = judge("cases", [dict(r, declaration=old if r["run"] in works else n) for r in full], read, read, n, take(name))
            return x["verdict"], x["why"].rpartition(": ")[2]
        put = lambda p, s: lambda: p.write_text(s)
        gone = [after(n, put(p, "changed"), put(p, p.read_text())) for n, p in (("d1", gold / "schema.json"), ("d2", t / "in.json"), ("d3", t / "exe"), ("d4", root / "eval.py"), ("d5", t / "r" / "plugin" / "claude" / "p"), ("d6", root / "fixture" / "p"), ("d7", root / "marks.py"), ("d8", root / "cases.py"))]
        check("a changed instruction, case file, build, harness, plugin or fixture parts the runs; the two files that start and judge do not", gone,
              [("none", w) for w in ("instruction", "inputs", "build", "code eval.py", "plugin", "fixture")] + [("met", "")] * 2)
        x, y = (json.loads((t / f"{n}.json").read_text(encoding="utf-8")) for n in ("new", "old"))
        check("other settings, marks or case limits part them too", [parted({**x, k: "other"}, y) for k in ("settings", "marks", "case_limit", "part")] + [parted(x, y)], [["settings"], ["marks"], ["case_limit"], ["part"], []])

        files = ("eval.py", "works.py", "marks.py", "cases.py", "launch.ps1", "acceptance.py")
        x = {**x, "code": {**x["code"], **{n: "other" for n in files}}}
        check("the harness's own four files part no runs of E10, every other file does; cases and E11 stay as they were", [parted({**x, "part": p}, {**y, "part": p}) for p in ("e10", "e11", "cases")],
              [["code acceptance.py", "code launch.ps1"]] + [["code acceptance.py", "code eval.py", "code launch.ps1", "code works.py"]] * 2)

        (root / "eval.py").write_text("changed")
        (t / "in.json").write_text("[]")
        (t / "exe").write_text("other")
        (root / "fixture" / "x").write_text("new")
        (gold / "instruction-en.txt").write_text("new")
        check("every change is named", ok(), ["code eval.py", "instruction instruction-en.txt", "input in.json", "fixture", "build"])
        check("another digest", verify(t / "decl.json", "0" * 64, code=root), ["the declaration itself"])
    bad = sum(g != w for _, g, w in res)
    for n, g, w in res:
        print(f"{'ok  ' if g == w else 'DIFF'} {n}: {g}" + ("" if g == w else f" want {w}"))
    print(f"{len(res) - bad} of {len(res)} as expected")
    return 1 if bad else 0


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser(prog="marks.py")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("chance")
    sub.add_parser("selfcheck")
    d = sub.add_parser("declare")
    d.add_argument("--part", choices=list(PARTS), required=True)
    d.add_argument("--exe", type=Path, required=True)
    d.add_argument("--input", type=Path, action="append", default=[], help="a file the part reads: cases, tried wordings, inventory")
    d.add_argument("--set", action="append", default=[], metavar="NAME=VALUE", help="a setting: models, efforts, versions of the hosts, backend")
    d.add_argument("--command", required=True)
    d.add_argument("--replaces", help="the file of the declaration before; what was begun under it, or under one that it replaced, does not start again")
    d.add_argument("--ruled", action="append", default=[], metavar="MARK=RULING", help="a missed mark after which the owner lets the rest go on, and his ruling, like U279")
    d.add_argument("--out", type=Path, required=True)
    v = sub.add_parser("verify")
    v.add_argument("--declaration", type=Path, required=True)
    v.add_argument("--sha256", required=True)
    f = sub.add_parser("first")
    f.add_argument("rows", type=Path, nargs="+")
    s = sub.add_parser("second")
    s.add_argument("rows", type=Path, nargs="+")
    s.add_argument("--first", type=Path, required=True)
    j = sub.add_parser("judge")
    j.add_argument("rows", type=Path, nargs="+")
    j.add_argument("--part", choices=list(PARTS), required=True)
    for n in ("--first", "--second", "--out"):
        j.add_argument(n, type=Path)
    j.add_argument("--declaration-sha256")
    j.add_argument("--declaration", type=Path, help="its file, for the ruled marks and the replaced declaration's runs")
    j.add_argument("--replaced", type=Path, action="append", default=[], help="the file of a declaration that it or one before it replaced, whose runs stand among the rows; one for each")
    w = sub.add_parser("worse")
    w.add_argument("new", type=Path, help="the judged runs of the new build")
    w.add_argument("old", type=Path, help="the last release's runs of plan compare, of the cases concerned")
    w.add_argument("--mark", choices=[m["mark"] for m in CASES], required=True)
    a = ap.parse_args()
    if a.cmd == "judge" and (a.declaration and not a.declaration_sha256 or a.replaced and not a.declaration):
        ap.error("--declaration needs --declaration-sha256, --replaced needs both")
    load = lambda p: json.loads(p.read_text(encoding="utf-8")) if p else None
    lines = lambda ps: [r for p in ps for l in p.read_text(encoding="utf-8").splitlines() if l.strip() for r in [json.loads(l)] if "flags" in r]
    if a.cmd == "chance":
        print(chance_table())
    elif a.cmd == "selfcheck":
        return selfcheck()
    elif a.cmd == "declare":
        x = declare(a.part, a.exe.resolve(strict=True), [p.resolve(strict=True) for p in a.input], dict(s.split("=", 1) for s in a.set), a.command, a.replaces, dict(s.partition("=")[::2] for s in a.ruled))
        print("declared", record(x, a.out))
    elif a.cmd == "verify":
        bad = verify(a.declaration, a.sha256)
        print("\n".join(f"changed: {b}" for b in bad) or "nothing changed")
        return 1 if bad else 0
    elif a.cmd == "worse":
        x, n, y, k, p = worse(lines([a.new]), lines([a.old]), a.mark)
        print(f"{a.mark}: {x} of {n} against {y} of {k} of the last release, p = {p:.4f}: {'clearly worse' if p < 0.05 else 'not clearly worse'}")
        return 1 if p < 0.05 else 0
    elif a.cmd == "first":
        print(json.dumps(first_reads(lines(a.rows)), indent=1, ensure_ascii=False))
    elif a.cmd == "second":
        print(json.dumps(second_reads(lines(a.rows), load(a.first)), indent=1, ensure_ascii=False))
    else:
        rows, out = lines(a.rows), {}
        by = declared_by(a.declaration, a.declaration_sha256, a.part, a.replaced) if a.declaration else None
        groups = {p: [r for r in rows if r.get("pair") == p] for p in sorted({r["pair"] for r in rows})} if a.part == "e11" else {"": rows}
        for g, rs in groups.items():
            out[g or a.part] = r = judge(a.part, rs, load(a.first), load(a.second), a.declaration_sha256, by)
            print(f"{g or a.part}: {r['verdict']} {r['why']}".rstrip())
            for n, m in r["marks"].items():
                print(f"  {m['state'] + (', ruled by ' + m['ruled'] if m.get('ruled') else ''):9} {m['faulty']} of {m['runs']} (at most {m['most']} of {m['of']}) {m['text']}")
            for n, t in r.get("facts", {}).items():
                print(f"  both readers find wrong: {n}: {t}")
        if a.out:
            with open(a.out, "x", encoding="utf-8") as f:
                f.write(json.dumps(out, indent=1, ensure_ascii=False))
        return 0 if all(r["verdict"] == "met" for r in out.values()) else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
