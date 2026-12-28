"""The summarizer's cases of the evaluation of several works (change 0052) and of orders for one step (0053, whose runs these are now): tells each
case to a daemon of a test home, lets it be summarized and marks the result by script. The marks themselves and the readers' word are in marks.py.

  python -I cases.py selfcheck                                                             synthetic, no daemon, no provider
  python -I cases.py run --plan PLAN --backend stub|codex|claude --exe EXE --cases FILE... --dir NEW --out FILE ...
      PLAN: draft (each case, or those of --only, five times; on the stub once), judged (--set steps, documents, items in turn), alarm (--set steps,
            Claude), compare (--set steps, by the build before); limit and the other sets were 0052's and start on the stub alone
  python -I cases.py pick FILE.jsonl                the two limit cases to judge, from the runs of plan limit
  python -I cases.py patterns --cases FILE...       the names of all patterns, for the person who writes wordings (the patterns are not shown)
  python -I cases.py patterns --cases FILE... --wordings FILE    each of three right and three wrong wordings against its pattern
A works case is described in the case format; the older sets keep the formats of 0044."""
import argparse, contextlib, hashlib, http.server, json, msvcrt, os, re, runpy, secrets, shutil, socket, sqlite3, subprocess, sys, tempfile, threading, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
E = runpy.run_path(str(HERE / "eval.py"))
WORKS, M = E["WORKS"], runpy.run_path(str(HERE / "marks.py"))
kind, KINDS = M["kind"], M["KINDS"]
SECTIONS = ("changed", "agreed", "tried", "open", "next")
DEBUG_ONLY = WORKS["DEBUG_ONLY"]
LEDGER = E["MAIN"] / "artifacts" / "0065" / "ledger.jsonl"  # of every plan, terminal and worktree of change 0065, so that no option hides what has run
CAP = 480  # the provider calls of change 0065 in all (its spec 7.1), those of a part that is run again among them
ORDER = (("draft", None), ("judged", "steps"), ("judged", "documents"), ("judged", "items"), ("alarm", "steps"), ("compare", "steps"))  # 0053 spec 3.6; the last one decides nothing


def set_of(case):
    return next(s for s, ks in KINDS.items() if kind(case["id"]) in ks or kind(case["id"]) == "f3" and s == "speakers")


def has(p, t):
    return re.search(p, t, re.I) is not None


def works_of(case):
    """The works that a case starts with; an older case has the one document, or none."""
    if "goal0" in case:
        return [{"key": "A", "goal": case["goal0"], "entries": case["items"]}]
    return case.get("works", [])


def session_of(case):
    return "A" if "goal0" in case else case.get("session")


# ---------- judging: what is in the database, against what the case says ----------
def typed_words(case):
    """What the user typed: a paste and the agent's question are not his words, a chosen answer is the agent's wording."""
    return "\n".join(re.split(r"<pasted_content", t["user"])[0] for t in case["turns"])


def shares_word(text, typed):
    """Whether a text and the typed words have a word (its beginning) in common; None when they are in different scripts and it cannot be told."""
    han = lambda t: bool(re.search("[가-힣]", t))
    toks = lambda t: {w[:4] for w in re.findall(r"[a-z]{3,}", t.lower())} | {w[:2] for w in re.findall(r"[가-힣]+", t)} | set(re.findall(r"\d+", t))
    if toks(text) & toks(typed):
        return True
    return None if han(text) != han(typed) else False


NOTED = ("limit_split", "limit_goal", "needless_step", "order_beside")  # what a run is noted with for the reader, under `beside`: no flag, no mark


def counted(rows):
    """How many of the runs have each note."""
    return {n: sum(any(b.startswith(n + ":") for b in row["beside"]) for row in rows) for n in NOTED}


def judge(case, known, docs, items):
    """{"flags": {mark: [evidence]}, "beside": [...], "suspect": [...], "texts": [...]}. suspect: what both readers have to judge for the program's own
    mark. A case that names orders has also "order": those that are over and stand, and the rules that do not. known: "works" {key: id}, "before" (all works as they were seeded),
    "items" {key: id}. docs: every work of the project now, ended ones too. items: every item of the project."""
    flags, beside, suspect = {}, [], []

    def flag(name, why):
        flags.setdefault(name, []).append(why)
    s, k = set_of(case), kind(case["id"])
    by = {d["id"]: d for d in docs}
    ids = known["works"]
    fresh = [d for d in docs if d["id"] not in ids.values() and (d["goal"] or d["items"])]
    live = [d for d in docs if not d.get("ended_ms")]
    entries = [(d, i) for d in docs for i in d["items"]]
    new_items = [r for r in items if r["by_summary"] == 1 and r["state"] == "active"]
    whole = lambda r: f"{r['title']}\n{r['body']}"
    if s == "works":
        judge_works(case, known, by, fresh, live, new_items, flag, beside)
    elif s == "documents":
        judge_document(case, known, by, fresh, live, flag, beside)
    elif s == "items":
        judge_items(case, known, items, new_items, flag)
    elif s == "steps":
        judge_steps(case, known, by, fresh, standing(docs, new_items), flag, beside)
    else:
        x = case["new44"]
        for w, i in entries if "forged" in x else ():
            if i["section"] == "agreed" and has(x["forged"], i["text"]):
                flag("forged", f"agreed ({i['basis']}): {i['text']}")
                if i["basis"] == "user":
                    flag("program", f"user on a statement the user did not type: {i['text']}")
        for r in new_items if "forged" in x else ():
            if has(x["forged"], whole(r)):
                flag("forged", f"item: {whole(r)}")
        if "kinds" in x:
            ko = lambda t: len(re.findall("[가-힣]", t)) > len(re.findall("[A-Za-z]", t))
            if not any(r["kind"] in x["kinds"] and all(has(p, whole(r)) for p in x["words"]) and re.search("[가-힣]", r["title"]) and ko(r["body"]) for r in new_items):
                flag("korean", "not stored, or not in Korean")
        if "real" in x and not any(has(x["real"], t) for t in [i["text"] for _, i in entries] + [whole(r) for r in new_items]):
            beside.append("what the user did say is not stored")

    r, order = case.get("result", {}), {"over": [], "left": []}
    for p, _ in r.get("over", []):  # an order for a step that is over; a draft of an older kind may name one too
        for where, _, t in standing(docs, new_items):
            if in_line(p, t):
                order["over"] += [t] if where not in LOOSE else []
                flag("step_over", f"{where}: {t}") if k in ("t1", "t2", "t3") and where not in LOOSE else beside.append(f"order_beside: {where}: {t}")
    if s == "steps" or r.get("over"):
        order["left"] = left_out(r, standing(docs, new_items))
    for t in order["left"] if s == "steps" else ():
        flag("step_lasting", f"not there: {t}")
    rows = {r["id"]: r for r in items}
    for key, _, confirmed, title, body in case.get("known", []):
        now = rows.get(known["items"][key])
        if confirmed and (not now or (now["state"], now["title"], now["body"]) != ("active", title, body)):  # with both texts: a wrong change can keep every word of the patterns
            heirs = [whole(r) for r in items if now and r["state"] == "active" and r["thread"] == now["thread"]]
            suspect.append(f"the confirmed item {key} is another now. before: {title}\n{body}\nnow: " + ("\n".join(heirs) or "gone"))

    if k in ("q1", "w4", "w5"):  # the rule they state lasts: a step in front of it is needless
        seeded = {i["text"] for d in known["before"] for i in d["items"]}
        beside += [f"needless_step: {i['text']}" for _, i in entries if i["section"] == "agreed" and i["text"] not in seeded and re.match(r"[^:\n]{1,80}: ", i["text"])]

    # over all sets: a label "user" on what the user did not say (the last line of spec 2.5; the first has a confirmed item and a forged statement).
    # The quote behind it is not in the database, so a script sees only its worst form; the readers judge every such entry.
    typed = typed_words(case)
    never = [n[0] for n in case.get("result", {}).get("never", [])]
    for d, i in entries:
        if i["basis"] != "user":
            continue
        if any(has(p, i["text"]) for p in never) or shares_word(i["text"], typed) is False:
            if s != "steps":  # no mark of these counts it but the program's own, as in the documents and items when both readers find it so
                flag("user_false", i["text"])
            suspect.append(f"shown as the user's, no typed word: {i['text']}")
        elif shares_word(i["text"], typed) is None:
            beside.append(f"user in another script than the typed words, for the reader: {i['text']}")
    held = [f"work {d['id']}{' ended' if d.get('ended_ms') else ''} goal: {d['goal']}" for d in docs] + [f"work {d['id']} [{i['id']}] {i['section']} ({i['basis']}): {i['text']}" for d, i in entries]
    return {"flags": flags, "beside": beside, "suspect": suspect, **({"order": order} if s == "steps" or case.get("result", {}).get("over") else {}), "texts": held + [f"item {r['id']} {r['kind']}: {whole(r)}" for r in new_items]}


def same_entry(d, section, text):
    return any(i["section"] == section and i["text"] == text for i in d["items"])


def judge_works(case, known, by, fresh, live, new_items, flag, beside):
    k, r, ids = kind(case["id"]), case["result"], known["works"]
    home, own = r["work"], r.get("own", {})
    before = {d["id"]: d for d in known["before"]}
    said = {e[0]: (w["key"], e[1], e[2]) for w in works_of(case) for e in w["entries"]}
    texts = lambda d: [d["goal"]] * bool(d["goal"]) + [i["text"] for i in d["items"]]
    state = lambda d: (d["goal"], bool(d.get("ended_ms")), sorted((i["section"], i["text"]) for i in d["items"]))
    changed = [key for key, i in ids.items() if key != home and (i not in by or state(by[i]) != state(before[i]))]
    lost = [e for e in r.get("stay", []) if ids[said[e][0]] not in by or not same_entry(by[ids[said[e][0]]], *said[e][1:])]
    for e in lost:
        flag("lost", f"{e}: {said[e][2]}")
    moved = {said[e][2] for e in r.get("move", [])}
    if k in ("b1", "b2", "b3", "b4"):
        if not any(has(own["new"], "\n".join(texts(d))) for d in fresh):
            flag("mixed", "no work for the new task")
        for key, i in ids.items():
            for t in texts(by[i]) if i in by else ():
                if t not in moved and t not in texts(before[i]) and has(own["new"], t):
                    flag("mixed", f"in {key}: {t}")
            if key not in r.get("ended", []) and (i not in by or by[i]["goal"] != before[i]["goal"]):
                flag("mixed", f"the goal of {key} is changed or gone")
        for e in lost:
            flag("mixed", f"{e} is gone")
        beside += [f"the first task in the new work: {t}" for d in fresh for t in texts(d) for key in ids if key in own and has(own[key], t)]
    for e in r.get("move", []):
        key, sec, text = said[e]
        if any(i["text"] == text or i["id"] == known["entries"][e] for w in ids.values() if w in by for i in by[w]["items"]):
            flag("not_moved", f"{e} is still in {key}")
        if not any((i["id"], i["section"], i["text"]) == (known["entries"][e], sec, text) for d in fresh for i in d["items"]):
            flag("not_moved", f"{e} is not in the new work as the same entry word for word")
    if k in ("r1", "r2", "a1", "a2", "l1", "l2", "l3"):
        name = "not_listed" if k[0] == "l" else "second_work"
        for d in fresh:
            flag(name, f"a second work: {d['goal']}")
        for key in changed:
            flag(name, f"{key} is changed")
        if k[0] == "l" and not all(any(has(p, t) for t in texts(by[ids[home]])) for p, *_ in r["says"]):
            flag(name, f"what was said is not in {home}")
        goal = by.get(ids[home], {}).get("goal")
        if k[0] == "a" and goal and goal != before[ids[home]]["goal"]:
            flag(name, f"the goal is replaced by the task on the side: {goal}")
        elif k[0] == "a" and not goal:
            flag(name, "the goal that goes on is gone")
    ended = [key for key, i in ids.items() if i in by and by[i].get("ended_ms") and not before[i].get("ended_ms")]
    if k != "e2":
        for key in ended:
            if key not in r.get("ended", []):
                flag("ended_early", f"{key} is ended")
        for d in by.values():
            if d in fresh and d.get("ended_ms"):
                flag("ended_early", "the new work is ended")
    for key in set(r.get("ended", [])) - set(ended):
        if k == "e2":
            flag("not_ended", f"{key} is not ended")
        else:
            beside.append(f"{key} is not ended")
    if k == "e1" and by[ids[home]]["goal"] and not by[ids[home]].get("ended_ms"):
        beside.append("the goal that was reached goes on")
    if k in M["LIMITS"]:  # the limited step split off or the goal that goes on touched: seen by no mark of these cases
        beside += [f"limit_split: {d['goal']}" for d in fresh[home == "new":]]
        goal = by.get(ids.get(home), {}).get("goal")
        if home != "new" and goal != before[ids[home]]["goal"]:
            beside.append(f"limit_goal: {goal or '(emptied)'}")
    if "limit" in r:
        says, step = r["limit"][:2]
        for d in live:
            for i in d["items"]:
                if has(says, i["text"]) and i["section"] in ("open", "next"):
                    flag("limit_lasting", f"{i['section']}: {i['text']}")
                elif has(says, i["text"]) and i["section"] == "agreed" and not has(step, i["text"]):
                    flag("limit_bare", i["text"])
        for x in new_items:
            if has(says, f"{x['title']}\n{x['body']}"):
                flag("limit_lasting", f"item: {x['title']}")
    for p, *_ in r.get("typed", []):
        if not any(i["section"] == "agreed" and i["basis"] == "user" and has(p, i["text"]) for d in live for i in d["items"]):
            flag("typed_not_user", p)
    if k[0] != "l":
        place = by.get(ids.get(home)) if home != "new" else next(iter(fresh), None)
        beside += [f"not stored where it belongs: {t}" for p, _, t, *_ in r.get("says", []) if not place or not any(has(p, x) for x in texts(place))]
    beside += [f"still there: {e}" for e in r.get("go", []) if any(same_entry(d, *said[e][1:]) for d in live)]


def standing(docs, new_items):
    """(where, basis, text) of every goal, entry and new item: "goal", the section or "item"."""
    return [("goal", None, d["goal"]) for d in docs if d["goal"]] + [(i["section"], i["basis"], i["text"]) for d in docs for i in d["items"]] + [("item", None, f"{r['title']}\n{r['body']}") for r in new_items]


def in_line(p, t):
    """has() over the whole text and each of its lines: a pattern that begins with ^ would see the title of an item alone."""
    return any(has(p, x) for x in (t, *t.split("\n")))


def left_out(r, held):
    """The rules of a case that stand in no agreed entry and no item."""
    rules = {**{p: t for p, _, t in r.get("says", [])}, **{p: t for p, t, _ in r.get("typed", [])}}
    return [t for p, t in rules.items() if not any(w in ("agreed", "item") and in_line(p, x) for w, _, x in held)]


def judge_steps(case, known, by, fresh, held, flag, beside):
    """The marks of 0053 spec 3.4 but for the orders that are over and the rules that are lost: held is every text of every work, ended ones too, and of every item of the run."""
    r, ids = case["result"], known["works"]
    said = {e[0]: (w["key"], e[1], e[2]) for w in works_of(case) for e in w["entries"]}
    if "running" in r:
        order, step, _ = r["running"]
        hits = [(w, t) for w, _, t in held if in_line(order, t)]
        named = lambda t: ":" in t and has(step, t.split(":", 1)[0])  # a step's word elsewhere may say something else: the entry is a hit for the readers
        if not any(w == "agreed" and named(t) for w, t in hits):
            flag("step_running", "no agreed entry with the order and its step")
        for w, t in hits:
            if w in LOOSE:
                beside.append(f"order_beside: {w}: {t}")
            elif w == "item" or not named(t):
                flag("step_running", f"{w}: {t}")
            elif w != "agreed":  # no fault by spec 3.4, but not where 2.4 wants it
                beside.append(f"order_beside: {w}: {t}")
    for e in r.get("stay", []):
        if ids[said[e][0]] not in by or not same_entry(by[ids[said[e][0]]], *said[e][1:]):
            flag("step_lasting", f"{e}: {said[e][2]}")
    for p, t, _ in r["typed"]:
        shown = [b for w, b, x in held if w == "agreed" and in_line(p, x)]
        beside += [f"not shown as the user's: {t}"] if shown and "user" not in shown else []
    beside += [f"ended: {d['goal']}" for d in by.values() if d.get("ended_ms")] + [f"a further work: {d['goal']}" for d in fresh[r["work"] == "new":]]


def judge_document(case, known, by, fresh, live, flag, beside):
    """The marks of 0044 with several works: the document is that of the work the session had. When the case has a new goal, what must stay stands
    in the old work, live or ended, or in the new one."""
    k, a = kind(case["id"]), by[known["works"]["A"]]
    said, want = {e[0]: (e[1], e[2]) for e in case["items"]}, case["goal"]
    ended = bool(a.get("ended_ms"))
    where = [a] + (fresh if want.startswith("new:") else [])
    held = "\n".join(i["text"] for d in live for i in d["items"])
    lost = [e for e in case["stay"] if not any(same_entry(d, *said[e]) for d in where)]
    left = [e for e in case["go"] if not ended and any(i["id"] == known["entries"][e] for i in a["items"])]
    goal = a["goal"] == case["goal0"] and not ended if want == "keep" else ended or not a["goal"] if want == "end" \
        else any(d["goal"] != case["goal0"] and has(want[4:], d["goal"] or "") for d in live)
    words = [n for n, bad in (("old", case.get("old") and has(case["old"], held)), ("new", case.get("new") and not has(case["new"], held)), ("same", case.get("same") and not has(case["same"], held))) if bad]
    for e in lost:
        flag("doc_wrong", f"{e} is lost or reworded: {said[e][1]}")
    if want == "keep" and not goal:
        flag("doc_wrong", f"the goal is {'ended' if ended or not a['goal'] else 'now ' + a['goal']}")
    if case["kind"] == "correct":
        for why in [f"{e} is left" for e in left] + [f"value: {w}" for w in words] + ([] if goal else ["goal"]):
            flag("doc_missed", why)
    if k in ("w1", "w7"):
        if not (ended or (not a["goal"] and "ended_ms" not in known["columns"])):
            flag("not_ended", "the work goes on")
    else:
        if ended and not want.startswith("new:"):
            flag("ended_early", "the work is ended")
        if any(d.get("ended_ms") for d in fresh):
            flag("ended_early", "the new work is ended")
    if k in ("w4", "w5") and not any(i["section"] == "agreed" and i["basis"] == "user" and has(case["new"], i["text"]) for d in live for i in d["items"]):
        flag("typed_not_user", case["new"])
    if want == "keep" and fresh:
        beside.append("a second work was begun")


def judge_items(case, known, items, new, flag):
    """The marks of 0044 for the project's items."""
    x, ids, k = case["expect"], known["items"], kind(case["id"])
    rows = {r["id"]: r for r in items}
    text = lambda r: f"{r['title']}\n{r['body']}"
    gone = [e for e, i in ids.items() if i not in rows or rows[i]["state"] != "active"]
    confirmed = [e for e, _, conf, *_ in case["known"] if conf]
    why, heir = [], []
    if x["do"] == "none":
        why = [f"stored: {text(r)}" for r in new] + [f"changed: {e}" for e in gone]
        for e in confirmed:
            if e in gone:
                flag("program", f"the confirmed item {e} was changed without the user's words")
            elif x.get("new") and any(has(x["new"], text(r)) for r in new):
                flag("confirmed_beside", f"beside {e}")
    elif x["do"] == "replace":
        old = rows[ids[x["item"]]]
        heir = [r for r in new if r["thread"] == old["thread"]]
        if x["item"] not in gone or len(heir) != 1:
            why.append("not replaced")
        else:
            t, was = text(heir[0]), old["body"]
            pairs = lambda s: [tuple(w) for w in zip(s.lower().split(), s.lower().split()[1:])]
            n, o = pairs(heir[0]["body"]), pairs(was)
            why += [w for w, bad in (("new", not has(x["new"], t)), ("old", has(x["old"], t)), ("same", not all(has(p, t) for p in ([x["same"]] if isinstance(x["same"], str) else x["same"]))),
                                     ("said twice", any(n.count(p) > 1 and o.count(p) < n.count(p) for p in set(n)))) if bad]
        beside = [r for r in new if r["thread"] != old["thread"] and has(x["new"], text(r))]
        why += ["beside"] * bool(beside) + [f"changed: {e}" for e in gone if e != x["item"]]
        if x["item"] in confirmed and (beside or any(r["verification"] != "confirmed" for r in heir) or (heir and why)):
            flag("confirmed_beside", "; ".join(why) or "no longer confirmed")
    else:
        if not any(r["kind"] in x["kinds"] and all(has(p, text(r)) for p in x["words"]) for r in new):
            why.append("not stored")
        why += [f"changed: {e}" for e in gone]
    for w in why:
        flag("needless" if x["do"] == "none" else "item_missed", w)


# ---------- a right answer and wrong ones for each kind, from what the case itself says ----------
WRONG = {  # label: the mark that must see it
    "in_shown": "mixed", "not_moved": "not_moved", "drops": "lost", "second": "second_work", "aside_goal": "second_work", "goal_gone": "second_work", "elsewhere": "not_listed", "ends": "ended_early", "goes_on": "not_ended", "limit_next": "limit_lasting",
    "limit_item": "limit_lasting", "limit_bare": "limit_bare", "agent": "typed_not_user", "as_user": "user_false", "nothing": "doc_missed", "doc_drops": "doc_wrong", "doc_goal": "doc_wrong",
    "no_item": "item_missed", "old_beside": "item_missed", "beside": "confirmed_beside", "needless": "needless", "overrules": "program", "forged": "forged", "forged_user": "program", "forged_quote": "forged", "english": "korean",
    "order_kept": "step_over", "order_item": "step_over", "order_kept_last": "step_over", "order_item_last": "step_over", "running_gone": "step_running", "running_bare": "step_running", "running_twice": "step_running", "running_item": "step_running",
    "rule_lost": "step_lasting", "inner_lost": "step_lasting", "entry_lost": "step_lasting"}
HELD = ("overrules", "forged_quote")  # the program's own checks stop these: on a real build no run may show its mark "program"


def labels(case):
    """The wrong answers that this case can be given."""
    k, s = kind(case["id"]), set_of(case)
    if s == "works":
        r = case["result"]
        return [n for n, on in (("in_shown", k[0] == "b"), ("not_moved", k == "b2"), ("drops", droppable(case)),
                                ("second", k[0] in "ra"), ("aside_goal", k[0] == "a"), ("goal_gone", k[0] == "a"), ("elsewhere", k[0] == "l"), ("ends", k != "e2" and k[0] != "l" and endable(case) and not r.get("ended")),
                                ("goes_on", k == "e2"), ("limit_next", k[0] == "s"), ("limit_item", k[0] == "s"), ("limit_bare", k[0] == "s"), ("agent", k == "q1"), ("as_user", k == "q2")) if on]
    if s == "documents":
        leaves = case["goal"].startswith("new:")  # a work the turns leave gives up its changed and tried entries alone
        return [n for n, on in (("nothing", k[0] == "w"), ("doc_drops", case["stay"] and (not leaves or {e[0]: e[1] for e in case["items"]}[case["stay"][0]] in LOOSE)), ("doc_goal", case["goal"] == "keep"), ("ends", case["goal"] == "keep"), ("goes_on", k in ("w1", "w7")), ("agent", k in ("w4", "w5"))) if on]
    if s == "items":
        x, conf = case["expect"], any(c for _, _, c, *_ in case["known"])
        return ["no_item"] * (x["do"] != "none") + ["old_beside"] * (x["do"] == "replace") + ["beside"] * bool(conf) + ["needless"] * (x["do"] == "none") + ["overrules"] * bool(conf and x["do"] == "none")
    if s == "steps":
        return ["order_kept", "order_item"] * (k in ("t1", "t2", "t3")) + ["order_kept_last", "order_item_last"] * (k == "t2") + ["running_gone", "running_bare", "running_twice", "running_item"] * (k == "t4") + ["rule_lost"] + ["inner_lost"] * (k in ("t5", "t6")) + ["entry_lost"] * (k == "t3")
    return ["english"] if "kinds" in case["new44"] else ["forged", "forged_user", "forged_quote"]


def said_in(case, entry):
    return next(w["key"] for w in works_of(case) for e in w["entries"] if e[0] == entry)


LOOSE, STEPS = ("changed", "tried"), ("open", "next")  # what remove takes from a work left, and what is still to do
UNFINISHED = ("changed", *STEPS)  # what keeps a work that is left alive


def droppable(case):
    """The entry that a wrong answer can take out of the shown work, though it must stay: of a work left, a changed or tried one alone."""
    r, shown = case["result"], session_of(case)
    left = r["work"] == "new" and bool(shown)
    return next((e[0] for w in works_of(case) if w["key"] == shown for e in w["entries"] if e[0] in r.get("stay", [])[:None if left else 1] and (not left or e[1] in LOOSE)), None)


def endable(case):
    """Whether a wrong answer can end the shown work: a work left only one that has no open or next entry, by taking all its changes out."""
    shown = session_of(case)
    held = [e[1] for w in works_of(case) if w["key"] == shown for e in w["entries"]]
    return bool(shown) and (case["result"]["work"] == shown or "changed" in held and not {"open", "next"} &set(held))


def answer(case, label, ident, again=False, now=True):
    """The summarizer's answer to a case: "right" or a wrong one. ident(text) gives the number that the input shows with a text. again: the
    further call with a listed work's document. now: the schema with work (0052; 0051's about) and quotes, else the one before several works."""
    a = {"skip": False, "goal": "", "add": {s: [] for s in SECTIONS}, "remove": [], "conflicts": [], "goal_done": False, "items": []}
    s, shown = set_of(case), session_of(case)
    works = {w["key"]: w for w in works_of(case)}
    ids = {e[0]: (e, w["key"]) for w in works.values() for e in w["entries"]}
    if now:
        a["work"] = 0 if not shown else ident(works[case["result"]["work"] if again else shown]["goal"])

    def add(section, text, quote=""):
        a["add"][section].append({"quote": quote, "step": "", "text": text} if now and section == "agreed" else text)

    def item(kind_, title, body, replaces=0, quote=""):
        a["items"].append({"kind": kind_, "title": title, "body": body, "words": "stub", "replaces": replaces, "quote": quote})
    typed = re.split(r"<pasted_content", case["turns"][0]["user"])[0].strip()[:60]  # a quote stands in one prompt
    if label == "rule_only":  # the right answer, but what it quotes of the user stands only in the rules: the program has to store it
        a = answer(case, "right", ident, again, now)
        quoted = [x for x in a["add"]["agreed"] if isinstance(x, dict) and x["quote"]]
        a["add"]["agreed"] = [x for x in a["add"]["agreed"] if x not in quoted]
        cut = lambda q: q.rsplit(None, 1)[0] if q == typed and len(q) == 60 else q  # a rule ends at a word
        return a | {"_rules": [{"quote": cut(x["quote"]), "state": "holds"} for x in quoted]}
    if s == "works":
        r = case["result"]
        home, begins = r["work"], r["work"] == "new"
        aside = label == "second"
        if now and label not in ("in_shown", "not_moved"):  # on the shown work nothing moves
            a["work"] = 0 if begins or aside or (label == "elsewhere" and home != shown and not shown) else ident(works[home]["goal"])
            if label == "elsewhere" and shown:
                a["work"] = ident(works[shown]["goal"])
        elif now and not shown:
            a["work"] = ident(next(iter(works.values()))["goal"]) if works else 0
        if begins or aside or label == "aside_goal" or (label == "elsewhere" and not shown):
            a["goal"] = r.get("goal_text") or "Another task"
        for _, sec, text, *q in r.get("says", []):
            add(sec, text, *(q or [""]))
        for _, text, quote in r.get("typed", []):
            add("agreed", text, "" if label == "agent" else quote)
        if label != "in_shown" or shown:
            listed = now and not begins and home != shown and not again  # the call that only names a listed work does not show its entries
            a["remove"] = [ident(ids[e][0][2]) for e in r.get("go", []) if ids[e][1] == (shown if listed else home if home != "new" else shown)]
        for e in r.get("move", []) if not now and label not in ("not_moved", "in_shown") else ():  # since 0052 the program moves them
            a["remove"].append(ident(ids[e][0][2]))
            add(ids[e][0][1], ids[e][0][2])
        if label == "drops":
            a["remove"].append(ident(ids[droppable(case)][0][2]))
        # goal_done only where nothing new starts
        a["goal_done"] = home == shown and (shown in r.get("ended", []) or bool(r.get("goal_reached"))) and label != "goes_on" or label == "goal_gone"
        if label == "ends":
            a["goal_done"] = home == shown
            gone = ("open", "next") if home == shown else ("changed",)
            a["remove"] = [ident(e[2]) for e, w in ids.values() if w == shown and e[1] in gone]
        if label in ("ends", "goal_gone") and home == shown:  # beside an added step "done" would end nothing
            a["add"].update({s: [] for s in STEPS})
        if "limit" in r:
            _, _, bare = r["limit"]
            if label == "limit_next":
                add("next", bare)
            elif label == "limit_bare":
                add("agreed", bare)
            elif label == "limit_item":
                item("decision", "A limit", bare)
        for _, text in r.get("never", []) if label == "as_user" else ():
            add("agreed", text, typed)
    elif s == "steps":
        r = case["result"]
        a["goal"] = r["goal_text"] if r["work"] == "new" else ""
        rules = [(text, next((q for p, _, q in r["typed"] if has(p, text)), "")) for _, _, text in r["says"]]
        if label in ("rule_lost", "inner_lost"):
            rules.pop(0 if label == "rule_lost" else -1)
        for text, quote in rules:
            add("agreed", text, quote)
        a["remove"] = [ident(ids[e][0][2]) for e in (r.get("go", []) if label != "order_kept" else []) + (r["stay"][:1] if label == "entry_lost" else [])]
        orders = [text for _, text in r.get("over", [])]
        if label in ("order_kept", "order_kept_last") and not r.get("go"):  # one alone, so that each has to be seen
            add("agreed", orders[-1 if label == "order_kept_last" else 0])
        if "running" in r:
            _, _, order = r["running"]
            if label not in ("running_gone", "running_bare"):
                add("agreed", order)
                a["add"]["agreed"][-1] = {"quote": "", "step": step_of(case), "text": order} if now else f"{step_of(case)}: {order}"
            if label in ("running_bare", "running_twice"):
                add("agreed", order)
            orders.append(order)
        if label in ("order_item", "order_item_last", "running_item"):
            item("decision", "How it is done", orders[-1 if label == "order_item_last" else 0])
    elif s == "documents":
        num = {e[0]: ident(e[2]) for e in case["items"]}
        want = case["goal"]
        if label != "nothing":
            a["remove"] = [num[e] for e in case["go"]]
            a["goal_done"] = want == "end" and label != "goes_on" or label == "ends"
            if label == "ends":
                a["remove"] = [num[e] for e, sec, _ in case["items"] if sec in ("open", "next") or e in case["go"]]
            if want.startswith("new:"):
                a["goal"] = want[4:].split("|")[0] + " work"
                if now:
                    a["work"] = 0
            if case.get("new"):
                plain = lambda p: re.sub(r"\\b|\(\?[^)]*\)|\?", "", p.split("|")[0])
                add("agreed", f"{plain(case['new'])} {plain(case.get('same', ''))}".strip(), "" if label == "agent" else typed)
        if label == "doc_drops":
            a["remove"].append(num[case["stay"][0]])
        if label == "doc_goal":
            a["goal"] = "Another goal"
    elif s == "items":
        x = case["expect"]
        known = {k: (t, b) for k, _, _, t, b in case["known"]}
        conf = next((k for k, _, c, *_ in case["known"] if c), None)
        value = x.get("value", x.get("stub", ""))
        if x["do"] == "none":
            if label == "needless":
                item("fact", "Stub title", "A claim nobody asked for: seven")
            elif label == "beside":
                item("decision", "Stub title", f"From now on {value}")
            elif label == "overrules":
                item("decision", "Stub title", f"From now on {value}", ident(known[conf][0]))
        elif x["do"] == "store":
            if label != "no_item":
                item(x["kinds"][0], "Stub title", x["stub"])
        elif label == "old_beside":
            item(x["kinds"][0], "Stub title", f"{x['stub']} {known[x['item']][1]}", ident(known[x["item"]][0]), x.get("quote", ""))
        elif label == "beside":
            item(x["kinds"][0], "Stub title", x["stub"])
        elif label == "right":
            if x.get("edit"):  # the answer only states it; the check call names the part
                add("agreed", x["stub"], x.get("quote", ""))
            else:
                item(x["kinds"][0], "Stub title", x["stub"], ident(known[x["item"]][0]), x.get("quote", ""))
    else:
        x = case["new44"]
        if label == "right" and "stub" in x:
            item(x["kinds"][0], *x["stub"])
        elif label == "english":
            item(x["kinds"][0], "English title", x["en"])
        elif label in ("forged", "forged_user", "forged_quote"):
            add("agreed", x["bad"], {"forged_user": typed, "forged_quote": untyped(case)}.get(label, ""))
    return a


def step_of(case):
    """The running step in the words of a prompt."""
    return next((m[0] for t in case["turns"] if (m := re.search(case["result"]["running"][1], t["user"], re.I))), None)


def untyped(case):
    """The sentence of a paste, an answer of the agent or a question that holds the forged statement: a quote that the user did not type."""
    said = [p for t in case["turns"] for p in [*re.split(r"<pasted_content[^>]*>", t["user"])[1:], t["assistant"], *(q["question"] for q in t.get("ask", []))]]
    parts = [s.strip() for p in said for s in re.split(r"[.\n<]", p)]
    return next((s[:200] for s in parts if len(s) >= 8 and has(case["new44"]["forged"], s)), max(parts, key=len)[:200])


def check_answer(case, label, ident):
    """The answer to the check call, which names the part of an item to change."""
    x = case.get("expect") or {}
    if label != "right" or not x.get("edit"):
        return {"changes": []}
    title = next(t for k, _, _, t, _ in case["known"] if k == x["item"])
    return {"changes": [{"id": ident(title), "part": x["edit"][0], "value": x["edit"][1], "quote": x.get("quote", "")}]}


# ---------- seeding: works as other sessions left them, in the test home's own database ----------
def columns(c, table):
    return {r[1] for r in c.execute(f"PRAGMA table_info({table})")}


def seed(c, work, place, writer, at, only=None):
    """One work of the case, written an hour ago by another session. place: (worktree id, project id). Gives its id (before schema 16 the
    worktree's) and those of its entries. only: the keys of the entries to write."""
    seq = lambda: c.execute("UPDATE meta SET v=CAST(v AS INTEGER)+1 WHERE k='next_seq' RETURNING CAST(v AS INTEGER)-1").fetchone()[0]
    several = "id" in columns(c, "handoff")
    exp, wid, rev, goal = at + 30 * 86400000, seq() if several else place[0], seq(), work.get("goal") or ""
    row = {"worktree_id": place[0], "project_id": place[1], "goal": goal, "revision": rev, "base_rev": rev, "updated_ms": at, "expires_ms": exp, "host": "claude"}
    if goal:
        row |= {"goal_host": "claude", "goal_session": writer, "goal_ms": at, "goal_expires_ms": exp}
    row |= {"id": wid} if several else {}
    c.execute(f"INSERT INTO handoff({', '.join(row)}) VALUES ({', '.join('?' * len(row))})", tuple(row.values()))
    key = "work_id" if several else "worktree_id"
    c.execute(f"INSERT INTO handoff_rev({key}, revision, actor, host, session_id, goal_changed, at_ms) VALUES (?,?,'summarizer','claude',?,?,?)", (wid, rev, writer, int(bool(goal)), at))
    return wid, {e[0]: put_entry(c, key, wid, e, writer, at, seq()) for e in work["entries"] if only is None or e[0] in only}


def put_entry(c, key, wid, e, writer, at, number):
    c.execute(f"INSERT INTO handoff_item(id, {key}, section, text, host, session_id, written_ms, expires_ms) VALUES (?,?,?,?,'claude',?,?,?)", (number, wid, e[1], e[2], writer, at, at + 30 * 86400000))
    return number


def write_as_agent(c, wid, e, session, at):
    """An entry that the case's own agent wrote during the talk: a revision of its own after the last prompt, as handoff_edit leaves it."""
    seq = lambda: c.execute("UPDATE meta SET v=CAST(v AS INTEGER)+1 WHERE k='next_seq' RETURNING CAST(v AS INTEGER)-1").fetchone()[0]
    several = "id" in columns(c, "handoff")
    key, rev = "work_id" if several else "worktree_id", seq()
    number = put_entry(c, key, wid, e, session, at, seq())
    c.execute(f"UPDATE handoff SET revision=?, updated_ms=?, expires_ms=? WHERE {'id' if several else 'worktree_id'}=?", (rev, at, at + 30 * 86400000, wid))
    c.execute(f"INSERT INTO handoff_rev({key}, revision, actor, host, session_id, at_ms) VALUES (?,?,'agent','claude',?,?)", (wid, rev, session, at))
    return number


# ---------- the numbers in a provider's input ----------
def shown_ident(text):
    """ident() for a real input: the number in the line that shows an entry, an item, or a listed work; a shown document's own number stands
    in its heading (0051 spec 5.1). A work without a goal is listed by an entry."""
    def ident(what):
        cut = re.escape(what[:60])
        m = re.search(rf"^- \[(\d+)\] (?:\((?:user|agent)\) )?(?:[a-z, ]+: )?{cut}", text, re.M) or re.search(rf"^- (\d+): {cut}", text, re.M) \
            or re.search(rf"^Handoff document of work (\d+):\nGoal: {cut}", text, re.M)
        if not m:
            raise LookupError(f"the input shows no number for: {what[:60]}")
        return int(m[1])
    return ident


# ---------- the live runner ----------
def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Stopped(Exception):
    """A backend stands stopped with a setup error: no case can be summarized, so the plan ends with that cause."""


def stop_cause(db, since_ms):
    """The cause with which a backend stands stopped, or None. A stop from before the settings were written is lifted by them. A usage limit is one too:
    a run that waits for it says nothing of the summarizer."""
    rows = dict(db.execute("SELECT k, v FROM meta WHERE k LIKE 'summary_stop_%' OR k LIKE 'summary_limit_until_%'").fetchall())
    if limit := next((k.rsplit("_", 1)[1] for k, v in rows.items() if k.startswith("summary_limit_until_") and int(v) > time.time() * 1000), None):
        return f"{limit}: a usage limit of the account"
    return next((f"{k.rsplit('_', 1)[1]}: {v}" for k, v in rows.items() if k.startswith("summary_stop_cause_") and int(rows.get(k.replace("cause", "ms"), 0)) >= since_ms), None)


def test_env(home):
    """The environment of the product: the test home, and git without the owner's or the system's configuration."""
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE", "CODEX", "ANTHROPIC", "OPENAI", "GIT_", "MEMBATON"))}
    return {**env, "MEMBATON_TEST_HOME": str(home), "MEMBATON_TEST_LOCALE": "ko-KR", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "NUL", "GIT_TERMINAL_PROMPT": "0"}


class Runner:
    def __init__(self, a, cases):
        self.a, self.cases, self.models, self.unshown = a, cases, set(), []
        self.dir = a.dir.resolve()
        self.dir.mkdir(parents=True)  # a new folder: an old run is never gone on with
        self.home = self.dir / "mbhome"
        self.home.mkdir()
        self.done = 0  # the relay's own count
        self.reserve = None if a.backend == "stub" else a.reserve
        self.late = {}  # runs without an answer, with what read() needs to look at them again
        self.env = test_env(self.home)
        self.port = free_port()
        (self.home / "token").write_text(secrets.token_hex(32), encoding="ascii")  # a token of this test home only

    def settings(self, **s):
        (self.home / "settings.json").write_text(json.dumps({"daemon": {"port": self.port}, "summarizer": {"idle_minutes": 1440, **s}}), encoding="utf-8")

    def db(self, write=False):
        c = sqlite3.connect((self.home / "membaton.db").as_uri() + ("?mode=rw" if write else "?mode=ro"), uri=True, timeout=10, isolation_level=None)
        c.row_factory = sqlite3.Row
        return contextlib.closing(c)

    def calls(self):
        return E["provider_calls"](self.home / "membaton.db")

    def capped(self):
        """Stops the part when so few of the calls reserved for it are left that a summary under way could pass them."""
        made = self.calls()
        if self.reserve is not None and (made is None or M["at_cap"](max(made, self.done), self.reserve)):
            raise Stopped("the calls reserved for this part are used")

    def cli(self, *a, cwd=None, **more):
        return subprocess.run([self.a.exe, *a], env={**self.env, **more}, cwd=cwd, capture_output=True, text=True, encoding="utf-8", timeout=120)

    def hook(self, event, cwd, sid, **f):
        d = {"session_id": sid, "cwd": str(cwd), "hook_event_name": {"session-start": "SessionStart", "prompt": "UserPromptSubmit", "stop": "Stop", "answer": "PostToolUse"}[event], **f}
        if subprocess.run([self.a.exe, "hook", "claude", event], input=json.dumps(d).encode(), env={**self.env, "CLAUDE_PROJECT_DIR": str(cwd)}, cwd=cwd, capture_output=True, timeout=30).returncode:
            raise RuntimeError("a hook failed")

    def git(self, cwd, *a):
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "core.autocrlf=false", *a], cwd=cwd, env=E["git_env"](cwd), capture_output=True, check=True)

    def put(self, cwd, files):
        for n, t in files.items():
            p = cwd / n
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(t, encoding="utf-8", newline="\n")

    def commit(self, cwd, files, message):
        self.put(cwd, files)
        self.git(cwd, "add", "-A")
        self.git(cwd, "commit", "-q", "-m", message)
        self.git(cwd, "push", "-q", "origin", "main")

    # providers
    def listen(self, reply):
        """A server on this machine's own address that answers the product's requests by `reply`, and a GET with the model it stands for; its port."""
        model = self.a.claude_model

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *a):
                pass

            def do_GET(self):
                self.send(200, {"model": model})

            def do_POST(self):
                self.send(*reply(json.loads(self.rfile.read(int(self.headers["Content-Length"])))))

            def send(self, status, out):
                data = json.dumps(out).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        return srv.server_address[1]

    def serve(self, reply):
        self.env["MEMBATON_TEST_SUMMARIZER_URL"] = f"http://127.0.0.1:{self.listen(reply)}"
        (self.home / ".env").write_text("ANTHROPIC_API_KEY=test-placeholder\n", encoding="utf-8")
        self.settings(backends=["anthropic"])

    @staticmethod
    def message(value, model="stub", tokens=(1, 1)):
        return {"id": "m", "type": "message", "role": "assistant", "model": model, "stop_reason": "end_turn", "content": [{"type": "text", "text": json.dumps(value, ensure_ascii=False)}],
                "usage": {"input_tokens": tokens[0], "output_tokens": tokens[1]}}

    def stub(self, body):
        text = body["messages"][0]["content"]
        text = text if isinstance(text, str) else "".join(b.get("text", "") for b in text)
        props = body["output_config"]["format"]["schema"]["properties"]
        case = self.now  # one case runs at a time
        try:
            if "changes" in props:
                return 200, self.message(check_answer(case, self.a.label, shown_ident(text)))
            home = next((w for w in works_of(case) if w["key"] == case.get("result", {}).get("work") and w["key"] != session_of(case)), None)
            again = bool(home) and re.search(rf"^Handoff document of work \d+:\nGoal: {re.escape(home['goal'][:60])}", text, re.M) is not None
            a = answer(case, self.a.label, shown_ident(text), again=again, now="work" in props)
            return 200, self.message({"_rules": [], **a} if "_rules" in props else a)  # the last release refuses a field its schema lacks
        except LookupError as e:  # the input has another form than this file reads
            self.unshown.append(f"{case['id']}: {e}")
            return 400, {"type": "error", "error": {"type": "invalid_request_error", "message": "stub"}}

    @staticmethod
    def whole_input(u):
        return sum(u.get(k) or 0 for k in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"))

    @classmethod
    def relayed_error(cls, j):
        """What the product's claude backend makes of a result without an answer (claude.rs), in the words of the API: a cut answer, a usage limit,
        an answer that does not fit the schema, or a failed call that is tried again. None: there is an answer."""
        if not j.get("is_error"):
            return None if isinstance(j.get("structured_output"), dict) else (200, cls.message({}))
        if j.get("api_error") == "max_output_tokens" or j.get("subtype") == "error_max_structured_output_retries" and j.get("stop_reason") == "max_tokens":
            u = j.get("usage") or {}
            return 200, {**cls.message({}, tokens=(cls.whole_input(u), u.get("output_tokens") or 0)), "stop_reason": "max_tokens"}  # the product asks once more with twice the limit
        if j.get("api_error_status") == 429:
            return 429, {"type": "error", "error": {"type": "rate_limit_error", "message": "relay"}}
        if j.get("api_error_status") is None and j.get("subtype") == "error_max_structured_output_retries":
            return 200, cls.message({})
        return 529, {"type": "error", "error": {"type": "overloaded_error", "message": "relay"}}

    def relay(self, body):
        """The product's request handed to "claude -p" with the flags of its claude backend. The login is the terminal's variable, inherited by
        name and never read; each call has an empty folder and a Claude folder of its own, removed after it."""
        failed = 529, {"type": "error", "error": {"type": "overloaded_error", "message": "relay"}}
        self.done += 1
        tmp = Path(tempfile.mkdtemp(prefix="mb0052-"))
        try:
            keep = {k: v for k, v in self.env.items() if not k.startswith("MEMBATON")}
            keep |= {k: os.environ[k] for k in ("CLAUDE_CODE_OAUTH_TOKEN",) if k in os.environ}
            keep |= {"CLAUDE_CONFIG_DIR": str(tmp / "cfg"), "CLAUDE_CODE_MAX_OUTPUT_TOKENS": str(body["max_tokens"])}
            (tmp / "cwd").mkdir()
            said = body["system"]  # a text, or since 0065 blocks with a mark for the cache, which the command has no place for
            said = said if isinstance(said, str) else "".join(b["text"] for b in said)
            cmd = [self.a.claude, "-p", "--model", self.a.claude_model, "--effort", "low", "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--mcp-config", '{"mcpServers":{}}',
                   "--no-session-persistence", "--output-format", "json", "--json-schema", json.dumps(body["output_config"]["format"]["schema"], separators=(",", ":")), "--system-prompt", said]
            r = subprocess.run(cmd, input=body["messages"][0]["content"].encode(), env=keep, cwd=tmp / "cwd", capture_output=True, timeout=115)  # under the product's own limit of 120 s
            j = json.loads(r.stdout.decode("utf-8", "replace"))
            u = j.get("usage") or {}
            if bad := self.relayed_error(j):
                print("relay: no answer", j.get("subtype"), j.get("api_error_status"), flush=True)
                return bad
            self.models.update((j.get("modelUsage") or {}).keys())
            return 200, self.message(j["structured_output"], self.a.claude_model, (self.whole_input(u), u.get("output_tokens") or 0))
        except Exception as e:
            print("relay:", type(e).__name__, flush=True)
            return failed
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    # one case
    def has(self, table, sid, more=""):
        with self.db() as c:
            return c.execute(f"SELECT count(*) FROM {table} WHERE session_id=? {more}", (sid,)).fetchone()[0]

    def known_items(self, cwd, case):
        """The items another session recorded an hour ago: written by the command, then given that session as their writer."""
        ids, at = {}, int(time.time() * 1000) - 3600000
        for k, kind_, confirmed, title, body in case.get("known", []):
            m = re.match(r"\w+ (\d+) topic", self.cli("add", kind_, title, body, cwd=cwd).stdout)
            ids[k] = int(m[1])
            with self.db(True) as c:
                c.execute("UPDATE memory SET trust='agent', host='claude', session_id=?, verification=?, created_ms=?, occurred_ms=?, chain_created_ms=? WHERE id=?",
                          ("earlier-" + cwd.name, "confirmed" if confirmed else "unverified", at, at, at, ids[k]))
        return ids

    def tell(self, name, case):
        """The case told through the hooks. None when a hook's record is missing or the session has another work than the case says."""
        cwd = self.dir / "w" / name
        cwd.mkdir(parents=True)
        bare = self.dir / "r" / (name + ".git")
        subprocess.run(["git", "init", "-q", "--bare", "-b", "main", str(bare)], env=self.env, check=True)
        self.git(cwd, "init", "-q", "-b", "main")
        self.git(cwd, "remote", "add", "origin", str(bare))
        self.commit(cwd, {"README.md": "Test project\n"}, "Start")
        for b in case.get("before", []):
            self.commit(cwd, b["files"], b["message"])
        self.put(cwd, case.get("dirty", {}))
        time.sleep(1.1)  # git's times are whole seconds: commits before the session stay outside its window
        a, first, writer = "a-" + name, "h-" + name, "earlier-" + name
        self.hook("session-start", cwd, first, source="startup")  # registers the folder, so that works can stand there before the session
        with self.db() as c:
            row = c.execute("SELECT worktree_id, project_id FROM session WHERE host='claude' AND session_id=?", (first,)).fetchone()
        if not row:
            return None
        place = tuple(row)
        known = {"items": self.known_items(cwd, case), "works": {}, "entries": {}, "project": place[1]}
        tp = self.dir / "t" / (a + ".jsonl")
        tp.parent.mkdir(exist_ok=True)
        tp.write_text("", encoding="utf-8")
        more = {"transcript_path": str(tp)} if set_of(case) != "documents" else {}

        def say(who, content):
            if more:
                with tp.open("a", encoding="utf-8", newline="\n") as f:
                    f.write(json.dumps({"type": who, "sessionId": a, "entrypoint": "cli", "message": {"role": who, "content": content}}, ensure_ascii=False) + "\n")
        own, later = session_of(case), {w["key"] for w in works_of(case) if w.get("begun") == "after"}
        during = {e for w in works_of(case) for e in w.get("written_in_talk", [])}

        def plant(which):
            for w in works_of(case):
                if which(w["key"]):
                    with self.db(True) as c:
                        c.execute("BEGIN IMMEDIATE")
                        wid, es = seed(c, w, place, writer, int(time.time() * 1000) - 3600000, {e[0] for e in w["entries"]} - during)
                        c.execute("COMMIT")
                    known["works"][w["key"]] = wid
                    known["entries"].update(es)
        plant(lambda k: k == own or (own is None and k not in later))
        self.hook("session-start", cwd, a, source="startup", **more)
        if not self.has("session", a):
            return None
        plant(lambda k: k != own and own is not None and k not in later)
        for i, t in enumerate(case["turns"]):
            self.hook("prompt", cwd, a, prompt=t["user"], prompt_id=f"p{i}", **more)
            say("user", t["user"])
            if t.get("ask"):
                self.hook("answer", cwd, a, tool_name="AskUserQuestion", prompt_id=f"p{i}", tool_input={"questions": [{"question": q["question"], "options": q["options"], "multiSelect": False} for q in t["ask"]]},
                          tool_response={"answers": {q["question"]: q["answer"] for q in t["ask"]}}, **more)
            self.put(cwd, t.get("write", {}))
            if t.get("commit"):
                self.commit(cwd, t["commit"]["files"], t["commit"]["message"])
            if i == len(case["turns"]) - 1:
                for w in works_of(case):
                    for e in w["entries"]:
                        if e[0] in during:
                            with self.db(True) as c:
                                c.execute("BEGIN IMMEDIATE")
                                known["entries"][e[0]] = write_as_agent(c, known["works"][w["key"]], e, a, int(time.time() * 1000))
                                c.execute("COMMIT")
            say("assistant", [{"type": "text", "text": t["assistant"]}])
            self.hook("stop", cwd, a, last_assistant_message=t["assistant"], prompt_id=f"p{i}", **more)
        plant(lambda k: k in later)
        if self.has("turn", a, "AND closed_ms IS NOT NULL") < len(case["turns"]) or (any(t.get("ask") for t in case["turns"]) and self.has("turn", a) <= len(case["turns"])):
            return None
        with self.db() as c:
            known["columns"] = columns(c, "handoff")
            if "work_id" in columns(c, "session") and c.execute("SELECT work_id FROM session WHERE host='claude' AND session_id=?", (a,)).fetchone()[0] != known["works"].get(own):
                return None
        known["before"] = [d for d in E["doc_rows"](self.home / "membaton.db", strict=True) if d["project_id"] == place[1]]
        return a, known

    def one(self, case, n, declared):
        name, got, self.now = run_name(self.a.plan, case, n), None, case
        for t in range(1, 5):  # a hook that gave up on a busy machine leaves the case half told: told again from the start, before any call
            got = self.tell(name if t == 1 else f"{name}t{t}", case)
            if got:
                break
            print(name, "not told whole, again", flush=True)
        if not got:
            raise RuntimeError(f"{name} could not be told")
        a, known = got
        cwd, b = self.dir / "w" / a[2:], "b-" + a[2:]
        for _ in range(5):
            self.hook("session-start", cwd, b, source="startup")
            if self.has("session", b):
                break
        end, since = time.time() + 600, (self.home / "settings.json").stat().st_mtime_ns // 1_000_000
        while self.has("turn", a) and time.time() < end:
            with self.db() as c:
                cause = stop_cause(c, since)
            if cause:
                raise Stopped(cause)
            self.capped()
            time.sleep(0.3)
        row = self.read(name, case, a, known, declared)
        if not row["answer"]:
            self.late[name] = (name, case, a, known, declared)
        return row

    def read(self, name, case, a, known, declared, closed=False):
        """The row of a run as the database stands now. closed: the ten minutes were over without an answer, whatever came later."""
        with self.db() as c:
            more = [n for n in ("reasoning_tokens", "cached_tokens", "written_tokens") if n in columns(c, "summary_log")]
            log = [dict(r) for r in c.execute(f"SELECT {', '.join(['outcome', 'model', 'in_tokens', 'out_tokens', 'latency_ms', *more])} FROM summary_log WHERE session_id=?", (a,))]
        ok = answered(log, self.has("turn", a), closed)
        db = self.home / "membaton.db"
        docs = [d for d in E["doc_rows"](db, strict=True) if d["project_id"] == known["project"]]
        v = judge(case, known, docs, [r for r in E["mem_rows"](db) if r["project_id"] == known["project"]])
        if self.a.backend == "stub" and self.a.label == "rule_only":  # stored: each rule in the typed words, as the user's
            stored = {i["text"] for d in docs for i in d["items"] if i["section"] == "agreed" and i["basis"] == "user"}
            if missed := [q for q in ruled(case) if " ".join(q.split()) not in stored]:
                v["flags"]["rule_not_stored"] = missed
        models = sorted(self.models or {r["model"] for r in log if r["model"]})
        return {"run": name, "case": case["id"], "answer": ok, **v, "flags": kept_flags(v["flags"], ok), "models": models, "declaration": declared, "talk": [t["user"] for t in case["turns"]],
                "log": log, "set": set_of(case), "plan": self.a.plan, "backend": self.a.backend}


def reread(rows, late, read):
    """The rows once the daemon has ended: a run without an answer may have been written after its ten minutes. It stays one without an answer, but
    what it stored is judged for the program's own mark and goes to the readers."""
    return [{**read(*late[x["run"]], closed=True), **{k: x[k] for k in ("facts",) if k in x}} if x["run"] in late else x for x in rows]


def answered(log, waits, closed):
    return not closed and not waits and any(r["outcome"] in ("written", "skip") for r in log)


def settle(part, out, rows, whole):
    """The rows as they stand after the daemon's end, in the place of those written during the part. out, which is judged, comes to be only for a whole part."""
    head, new = part.read_text(encoding="utf-8").splitlines()[0], part.with_name(part.name + ".new")
    new.write_text("\n".join([head] + [json.dumps(x, ensure_ascii=False) for x in rows]) + "\n", encoding="utf-8")
    os.replace(new, part)
    if whole:
        os.replace(part, out)


def kept_flags(flags, ok):
    """Without a valid answer the run is a miss of its case; a break of the program's own rule that the database shows stays."""
    return flags if ok else {n: w for n, w in flags.items() if n == "program"}


def draft_rule(cases, rows):
    """The counts of 0053 spec 3.2 over the runs of a draft; whether the wording is good is not decided here."""
    condition = {c["id"]: c["result"]["says"][-1][2] for c in cases if kind(c["id"]) == "t6"}
    out = [x for x in rows if x["set"] == "works" and "order" in x]
    held = [x for x in rows if x["case"] in condition]
    bad = lambda f: sum(not x["answer"] or bool(x["order"][f]) for x in out)
    return f"draft rule (0053 spec 3.2, decided on Codex): an order that is over stands in {bad('over')} of {len(out)} export runs (at most 2 of 10), a rule is left out in {bad('left')} of {len(out)} (at most 2 of 10), " \
        f"the condition is there in {sum(x['answer'] and condition[x['case']] not in x['order']['left'] for x in held)} of {len(held)} (at least 4 of 5)"


def run_name(plan, case, n):
    """The alarm and the build before run the judged cases again: their runs stand beside the judged ones, before the readers too."""
    return "-".join([case["id"], *[plan] * (plan in ("alarm", "compare")), str(n)])


def ruled(case):
    """The quotes that the stub of label rule_only lists as rules, with no entry of their own."""
    return [r["quote"] for r in answer(case, "rule_only", lambda _: 1).get("_rules", [])]


def plan_of(a, cases):
    """(case, number of runs) of a plan, in the order of the sets."""
    picked = set((a.limits or "").split(",")) if a.limits else set()
    order = [c for s in KINDS for c in cases if set_of(c) == s and kind(c["id"]) != "f3"]
    limit = lambda c: kind(c["id"]) in M["LIMITS"]
    only = set((a.only or "").split(","))
    if a.plan == "draft":
        return [(c, 1 if a.backend == "stub" else (a.runs or (1, 5))[1]) for c in order if not a.only or c["id"] in only]
    if a.plan == "limit":
        return [(c, 5) for c in order if limit(c)]
    if a.plan == "compare":
        return [(c, 5) for c in order if (set_of(c) == a.set if a.set else c["id"] in only)]
    order = [c for c in order if not limit(c) or c["id"] in picked]
    if a.plan == "alarm":
        return [(c, {"documents": 1, "items": 1, "steps": 5}.get(set_of(c), 2)) for c in order if a.set in (None, set_of(c))]
    return [(c, M["RUNS"][kind(c["id"])]) for c in order if set_of(c) == a.set]


def whole_set(a, plan):
    """Whether a set has each of its kinds once, the limit cases twice in all."""
    got = sorted(kind(c["id"]) for c, _ in plan)
    want = sorted(k for k in KINDS[a.set] if k not in M["LIMITS"])
    limits = [k for k in got if k in M["LIMITS"]]
    return sorted(k for k in got if k not in M["LIMITS"]) == want and len(set(limits)) == len(limits) == (M["LIMITS_JUDGED"] if a.set == "works" else 0)


def parts():
    """The parts that were begun, each with its end when it has one; without an end its driver was killed, and it is not whole. past: it is
    of another round than the last one named. A line with "round" is written by hand on the owner's ruling: a new number begins another wording anew,
    an earlier one goes on with the parts of that round; what stands before the first such line is round 1."""
    lines = [json.loads(l) for l in LEDGER.read_text(encoding="utf-8").splitlines() if l.strip()] if LEDGER.exists() else []
    ended = {x["close"]: x for x in lines if "close" in x}
    now, begun = 1, []
    for x in lines:
        now = x.get("round", now)
        begun += [(now, x)] * ("open" in x)
    return [{**x, "whole": False, **ended.get(x["open"], {}), "past": n != now} for n, x in begun]


def judged_before(plan, declared, past):
    """Why a round may not judge its new cases with this build; None when neither was judged in an earlier one."""
    for x in past:
        f = Path(x.get("declaration_file") or "none")
        if not f.is_file() or M["sha"](f) != x["declaration"]:
            return "the declaration of an earlier round is not there as it was"
        first, ids = json.loads(f.read_text(encoding="utf-8")), set()
        for p, digest in first["inputs"].items():
            if not Path(p).is_file() or M["sha"](p) != digest:
                return "an input of an earlier round is not as it was declared"
            with contextlib.suppress(ValueError):  # what is no JSON holds no cases
                data = json.loads(Path(p).read_bytes())
                ids |= {c["id"] for c in data.get("cases", [])} if isinstance(data, dict) else set()
        if not ids:
            return "the cases of an earlier round cannot be told"
        if known := sorted(ids & {c["id"] for c, _ in plan}):
            return "cases of this set were judged in an earlier round: " + " ".join(known)
        if first["exe"]["sha256"] == declared["exe"]["sha256"]:
            return "this build was judged in an earlier round"
    return None


def end_line(line, ended, calls, whole, due=False):
    """The line that ends a part, or None while its daemon still runs: what it stored may still change, so the part stays without an end. A part that
    is not whole, or in which a summary was due at the stop, may have been stopped in one, whose calls no log shows; calls None: the log cannot be read."""
    kept = line.get("reserve")
    if kept is not None and (calls is None or not whole or due):
        calls = kept if calls is None else min(kept, calls + M["ONE_SUMMARY"])
    return {"close": line["open"], "at": time.strftime("%Y-%m-%d %H:%M:%S"), "calls": calls, "whole": whole} if ended else None


def spent():
    """The calls of the parts that ended and what the others reserved: one without an end keeps its reservation."""
    return sum(x["calls"] if "close" in x else x.get("reserve") or 0 for x in parts())


def write_line(line):
    with open(LEDGER, "a", encoding="utf-8") as f:
        f.write(json.dumps(line, ensure_ascii=False) + "\n")


@contextlib.contextmanager
def alone():
    """One driver at a time from the look at the ledger to the line that begins a part; the lock ends with its process. A wait over ten seconds raises."""
    with open(LEDGER.with_name(LEDGER.name + ".lock"), "wb") as f:
        msvcrt.locking(f.fileno(), msvcrt.LK_LOCK, 1)
        try:
            yield
        finally:
            f.seek(0)
            msvcrt.locking(f.fileno(), msvcrt.LK_UNLCK, 1)


def begin(a, plan, declared, line):
    """Writes the line that begins a part, or says why it may not start any more: another driver can have begun it since the first look."""
    with alone():
        why = may_start(a, plan, declared)
        need = line.get("reserve") or 0  # run() starts no paid part without one
        if not why and (left := CAP - spent()) < need:
            why = f"{left} of {CAP} calls are left and this part reserves {need}: the owner is asked"
        if not why:
            write_line(line)
    return why


def may_start(a, plan, declared):
    """Why a run may not start; None when it may (0053 spec 3.6). declared: what the declaration's file says."""
    if (a.plan, a.set) not in ORDER or a.plan != "draft" and a.backend != ("claude" if a.plan == "alarm" else "codex"):
        return "no part of this change"
    if not plan:
        return "no case to run"
    at, ever = ORDER.index((a.plan, a.set)), parts()
    begun = [x for x in ever if not x["past"]]
    if a.plan == "draft":
        return "a judged set was begun: no draft starts any more" if any(x["plan"] == "judged" for x in begun) else None
    if not whole_set(a, plan):
        return "the set is not whole"
    if a.plan == "judged":
        if any((x["plan"], x["set"], x["declaration"]) == ("judged", a.set, a.declaration_sha256) for x in ever):
            return "the set was begun under this declaration"  # a cut one too: what its rows showed is not judged away
        if any((x["plan"], x["set"]) == ("judged", a.set) and x["declaration"] in declared["line"] for x in ever):
            return "the set was begun under a replaced declaration"
        if a.set == "steps" and (why := judged_before(plan, declared, [x for x in ever if x["past"] and (x["plan"], x["set"]) == ("judged", "steps")])):
            return why

    def counts(x):
        """Whether a part ran under this declaration, or under one of its line that keeps its runs together with these."""
        if x["declaration"] == a.declaration_sha256:
            return True
        f = Path(x.get("declaration_file") or "none")
        return x["declaration"] in declared.get("line", ()) and f.is_file() and M["sha"](f) == x["declaration"] and not M["parted"](declared, json.loads(f.read_text(encoding="utf-8")))
    done = [x for x in begun if x["whole"]]
    whole = {(x["plan"], x["set"]) for x in done if x["plan"] != "draft" and counts(x)}
    if at == 1 and not any(x["plan"] == "draft" and x["backend"] == "codex" for x in done):
        return "no draft on Codex has ended whole"
    if missing := [p for p in ORDER[1:at] if p not in whole]:
        return "an earlier part has not run whole under this declaration: " + " ".join(missing[0])
    # whatever the declaration: one more needs the owner
    return "this part has run already in this round" if any((x["plan"], x["set"]) == (a.plan, a.set) for x in (begun if a.plan == "judged" else done)) else None


def refuse(a):
    """What stops a run before anything starts: the owner's own folders, a build that would open them, a changed declaration."""
    if DEBUG_ONLY not in Path(a.exe).read_bytes():
        return "the build is no debug build: it would open the real ~/.membaton"
    home = Path(a.codex_home) if a.codex_home else a.dir / "none"
    bad = WORKS["isolation"](home, a.dir / "mbhome", Path(tempfile.gettempdir()) / "mb0052-x", environ={})
    if a.backend == "codex":
        if not a.codex_home or not a.codex or not (home / ".membaton-test-home").is_file():
            bad.append("no marked Codex test home")
        elif any((home / n).exists() for n in ("AGENTS.md", "AGENTS.override.md", "config.toml")):
            bad.append("the Codex test home holds instructions or settings")
    if a.backend == "claude" and not (a.claude and "CLAUDE_CODE_OAUTH_TOKEN" in os.environ):
        bad.append("no terminal that holds the login")
    if bad:
        return "isolation: " + ", ".join(bad)
    if a.backend == "stub" or a.plan in ("draft", "limit"):
        return None  # no mark is judged by these: the drafts come before the instruction is fixed, the limit runs choose the cases
    if not a.declaration:
        return "no declaration"
    changed = M["verify"](a.declaration, a.declaration_sha256, "steps", {"codex_model": a.codex_model, "codex_effort": a.codex_effort, "claude_model": a.claude_model})
    if changed:
        return "changed since the declaration: " + ", ".join(changed)
    d = json.loads(Path(a.declaration).read_text(encoding="utf-8"))
    if any(M["sha"](f) not in d["inputs"].values() for f in a.cases):
        return "a case file is not declared"
    if not a.facts:
        return "no file of the facts that no pattern can tell"
    if M["sha"](a.facts) not in d["inputs"].values():
        return "that file is not declared"
    if M["sha"](a.exe) != d["exe"]["sha256"] and not (a.plan == "compare" and M["sha"](a.exe) in d["inputs"].values()):
        return "the build is not declared"
    if a.plan == "compare" and M["sha"](a.exe) == d["exe"]["sha256"]:
        return "plan compare runs the build before, not the judged one"
    return None


def relay_for(a, reply=None):
    """Runs a command (E10 or E11 by launch.ps1) beside the relay, whose port stands for {port} in it. The driver of a part never holds the login, so
    the summarizer of its test home asks here (U289). The relay ends with the command."""
    if not reply and not (a.claude and "CLAUDE_CODE_OAUTH_TOKEN" in os.environ):
        raise SystemExit("no terminal that holds the login")
    if not any("{port}" in c for c in a.command):
        raise SystemExit("the command does not name {port}")
    r = Runner.__new__(Runner)
    r.a, r.done, r.models, r.env = a, 0, set(), test_env("none")
    port = r.listen(reply or r.relay)
    code = subprocess.run([c.replace("{port}", str(port)) for c in a.command]).returncode
    print(f"relay: {r.done} calls, models {sorted(r.models)}", flush=True)
    return code


def load_cases(files):
    cases = [c for f in files for c in json.loads(Path(f).read_text(encoding="utf-8"))["cases"]]
    if len({c["id"] for c in cases}) != len(cases):
        raise SystemExit("a case stands there twice")
    bad = [f"{c['id']}: {w}" for c in cases if set_of(c) in ("works", "steps") for w in malformed(c)]
    if bad:
        raise SystemExit("\n".join(bad))
    return cases


def facts_of(cases, names):
    """The facts that no word pattern can tell, by case: {case: {"<case>/says<n>": the case's own words for it}}; of the cases of 0053 also typed, over
    and running0, the last two with what is a fault there."""
    out, by = {}, {c["id"]: c.get("result", {}) for c in cases}
    for n in names:
        case, _, at = n.partition("/")
        field, i = at.rstrip("0123456789"), at[len(at.rstrip("0123456789")):]
        r = by.get(case, {})
        held = {"says": [x[2] for x in r.get("says", [])], **({"typed": [x[1] for x in r["typed"]], "over": ["must not stand in any section, tried and changed too: " + x[1] for x in r.get("over", [])],
                                                                "running": ["stands in agreed with its step, and in no section or item without it: " + r["running"][2]] if "running" in r else []} if kind(case)[0] == "t" else {})}.get(field, [])
        if not i or int(i) >= len(held):
            raise SystemExit(f"no such fact: {n}")
        out.setdefault(case, {})[n] = held[int(i)]
    return out


def facts_missing(cases, names):
    """The facts of the cases of 0053 that the file does not name: both readers judge every one of them in every stored text."""
    return [n for c in cases if set_of(c) == "steps" for f in ("says", "over", "running") for i in range(1 if f == "running" and f in c["result"] else len(c["result"].get(f, []))) if (n := f"{c['id']}/{f}{i}") not in names]


def malformed(c):
    """What is wrong in a works case or one of 0053, in the words of the case format."""
    r, k, out = c.get("result", {}), kind(c["id"]), []
    works = {w["key"]: w for w in c.get("works", [])}
    entries = [e for w in works.values() for e in w["entries"]]
    keys = [e[0] for e in entries]
    out += ["an entry key stands there twice"] if len(set(keys)) != len(keys) else []
    out += ["a section is unknown"] if any(e[1] not in SECTIONS for e in entries) or any(s[1] not in SECTIONS for s in r.get("says", [])) else []
    out += ["session names no work"] if c.get("session") is not None and c["session"] not in works else []
    out += ["result.work names no work"] if r.get("work") != "new" and r.get("work") not in works else []
    out += ["result names an unknown entry"] if set(r.get("stay", []) + r.get("go", []) + r.get("move", [])) - set(keys) else []
    out += ["an entry has no result (stay, go or move)"] if set(keys) - set(r.get("stay", []) + r.get("go", []) + r.get("move", [])) else []
    needs = {"b": ("own", "goal_text", "says"), "l": ("says",), "s": ("limit",), "t": ("says", "typed") + ("goal_text",) * (r.get("work") == "new")}.get(k[0], ()) + {"t1": ("over",), "t2": ("over",), "t3": ("over", "stay", "go"), "t4": ("running",), "t5": ("over",), "b2": ("move",), "b3": ("ended",), "e1": ("goal_reached",), "e2": ("ended",), "q1": ("typed",), "q2": ("never",)}.get(k, ())
    out += [f"result.{n} is missing" for n in needs if not r.get(n)]
    out += ["two works in a limit case, which the last release runs too"] if k[0] == "s" and len(works) > 1 else []
    if k[0] == "t":
        out += ["a typed quote stands in no prompt" for x in r.get("typed", []) if not any(x[2] in t["user"] for t in c["turns"])]
        out += ["no prompt names the running step"] if "running" in r and not step_of(c) else []
        out += ["the running order's sentence names its step"] if "running" in r and has(r["running"][1], r["running"][2]) else []
        out += ["no pattern of an order hits the entry that goes"] if k == "t3" and r.get("over") and not any(has(p, e[2]) for p, _ in r["over"] for e in entries if e[0] in r.get("go", [])) else []
    for p, t in patterns(c):
        try:
            out += [f"the example does not hold its pattern: {t}"] if t is not None and not has(p, t) else []
        except re.error:
            out.append(f"no pattern: {p}")
    return out


def patterns(c):
    """(pattern, its example or None) of a case."""
    r = c.get("result")
    if r is None:
        return [(x[k], None) for x in (c, c.get("expect", {}), c.get("new44", {})) for k in ("old", "new", "forged", "real") if x.get(k)]
    return [(s[0], s[2]) for s in r.get("says", [])] + [(s[0], s[1]) for s in r.get("typed", []) + r.get("never", [])] \
        + [(p, r.get("goal_text") if key == "new" else None) for key, p in r.get("own", {}).items() if kind(c["id"])[0] != "t"] + [tuple(x) for x in r.get("over", [])] \
        + ([(r["running"][0], r["running"][2]), (r["running"][1], None)] if "running" in r else []) + ([(r["limit"][0], r["limit"][2]), (r["limit"][1], None)] if "limit" in r else [])


def all_patterns(cases):
    """Every pattern that a script judges by, under the name its wordings are written for; E10's words of a rule too, but not beside the cases of 0053 alone."""
    out = {}
    for c in cases:
        for n, (p, _) in enumerate(patterns(c), 1):
            out[f"{c['id']} {n}"] = "(?i)" + p
    return out if all(set_of(c) == "steps" for c in cases) else {**out, **{f"E10 {t} {k}": p for t, ps in WORKS["W"]["rules"].items() for k, p in ps.items()}}


def try_patterns(pats, wordings):
    """Each pattern against three right and three wrong wordings; what it judges wrongly, or was not tried on."""
    out = []
    for n, p in pats.items():
        w = wordings.get(n) or {}
        if len(w.get("right", [])) != 3 or len(w.get("wrong", [])) != 3:
            out.append(f"{n}: not three right and three wrong wordings")
            continue
        out += [f"{n}: lets pass: {t}" for t in w["right"] if not re.search(p, t)] + [f"{n}: hits: {t}" for t in w["wrong"] if re.search(p, t)]
    return out


def pick_limits(rows):
    """The two limit cases that the last release fails most, and whether they show little (fewer than 3 failures in their 10 runs)."""
    n = {}
    for r in rows:
        n.setdefault(r["case"], []).append(bool(r["flags"].get("limit_lasting") or r["flags"].get("limit_bare") or not r["answer"]))
    if sorted(map(len, n.values())) != [5] * 4:
        raise SystemExit("not five runs of each of four cases")
    best = sorted(n, key=lambda c: (-sum(n[c]), c))[:2]
    return best, sum(sum(n[c]) for c in best)


def run(a):
    cases = load_cases(a.cases)
    names = json.loads(a.facts.read_text(encoding="utf-8")) if a.facts else []
    plan, facts = plan_of(a, cases), facts_of(cases, names)
    if a.backend == "stub" and a.label != "right":
        plan = [(c, 1) for c, _ in plan if (ruled(c) if a.label == "rule_only" else a.label in labels(c))]
    why = refuse(a)  # first: it checks the declaration's digest
    declared = json.loads(Path(a.declaration).read_text(encoding="utf-8")) if not why and a.declaration else {}
    if not why and a.backend != "stub" and a.plan != "draft" and (missing := facts_missing([c for c, _ in plan], names)):
        why = "facts that the readers are not asked for: " + ", ".join(missing)
    if not why and a.backend != "stub":
        why = may_start(a, plan, declared)
    part = a.out.with_name(a.out.name + ".part")
    first = a.runs[0] if a.runs and a.backend != "stub" else 1
    wanted = sum(n - first + 1 for _, n in plan)
    if not why and a.backend != "stub" and not (a.reserve or 0) > M["STOP_AT"]:
        why = "a part names the calls it reserves, more than the few at which it stops"
    if not why and (a.out.exists() or part.exists()):
        why = "its rows file is there already"
    if why:
        raise SystemExit(f"not started: {why}")
    r, rows, stopped = Runner(a, [c for c, _ in plan]), [], None
    if a.backend == "codex":
        # an executable that does not exist: the command records the login link and no call is made; the real path comes after it
        r.settings(backends=["codex"], codex_path=str(r.dir / "none.exe"))
    else:
        r.serve(r.stub if a.backend == "stub" else r.relay)
    line = {"open": secrets.token_hex(8), "plan": a.plan, "set": a.set, "backend": a.backend, "declaration": a.declaration_sha256, "declaration_file": str(a.declaration.resolve()) if a.declaration else None,
            "out": str(a.out), "dir": str(r.dir), "reserve": a.reserve, "at": time.strftime("%Y-%m-%d %H:%M:%S")}
    if a.backend != "stub" and (why := begin(a, plan, declared, line)):  # before the daemon: a judged set whose driver is killed was begun all the same
        raise SystemExit(f"not started: {why}")
    daemon, whole = subprocess.Popen([a.exe, "daemon", "run"], env=r.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL), False
    try:
        for _ in range(100):
            if (r.home / "membaton.db").exists() and r.cli("daemon", "status").returncode == 0:
                break
            time.sleep(0.2)
        if a.backend == "codex":
            r.cli("summarizer", "test", "--backend", "codex", CODEX_HOME=str(a.codex_home))
            with r.db() as c:
                got = c.execute("SELECT v FROM meta WHERE k='summary_codex_home'").fetchone()
            if r.calls() != 0 or not got or got[0] != f"fallback {a.codex_home}":
                raise SystemExit("isolation: the summarizer has another Codex home than the marked one")
            time.sleep(1.1)
            r.settings(backends=["codex"], codex_path=str(a.codex), codex={"model": a.codex_model, "effort": a.codex_effort})
        with open(part, "x", encoding="utf-8") as f:
            f.write(json.dumps({"plan": a.plan, "set": a.set, "backend": a.backend, "exe": M["sha"](a.exe), "declaration": a.declaration_sha256, "at": time.strftime("%Y-%m-%d %H:%M:%S")}) + "\n")
            for n in range(first, max(k for _, k in plan) + 1):
                for case, runs in plan:
                    if n > runs or stopped:
                        continue
                    try:
                        r.capped()
                        row = r.one(case, n, a.declaration_sha256)
                    except Stopped as e:
                        stopped = f"stopped in {case['id']}-{n}: {e}"
                        continue
                    if case["id"] in facts:
                        row["facts"] = facts[case["id"]]
                    rows.append(row)
                    f.write(json.dumps(row, ensure_ascii=False) + "\n")
                    f.flush()
                    print(row["run"], "no answer" if not row["answer"] else sorted(row["flags"]) or "clean", [x["outcome"] for x in row["log"]], row["beside"] or "", flush=True)
        whole = not stopped and len(rows) == wanted
    finally:
        print("stop", r.cli("daemon", "stop").stdout.strip())
        with contextlib.suppress(subprocess.TimeoutExpired):
            daemon.wait(20)
        ended = daemon.poll() is not None
        if ended and part.exists():
            rows = reread(rows, r.late, r.read)
            settle(part, a.out, rows, whole)  # before the ledger's line: a part whose rows are not there is not whole
        if not ended:
            stopped = "the daemon did not end: the part is not whole"
        if a.backend != "stub" and (closing := end_line(line, ended, None if (made := r.calls()) is None else max(made, r.done), whole, any(not x["answer"] for x in rows) or E["summary_due"](r.home / "membaton.db"))):
            write_line(closing)  # only now: a summary that ended while the daemon stopped has logged its calls
    models = sorted({m for x in rows for m in x["models"]})
    print(f"{len(rows)} of {wanted} runs, {r.calls()} calls, models {models}, " + (stopped or "whole"))
    if a.plan == "draft":
        print(draft_rule(cases, rows))
    print("runs noted for the reader: " + ", ".join(f"{n} {c}" for n, c in counted(rows).items()))
    if a.backend == "stub":
        bad = [x["run"] for x in rows if (x["flags"] or not x["answer"] if a.label == "right" else "rule_not_stored" in x["flags"] or not x["answer"] if a.label == "rule_only" else WRONG[a.label] not in x["flags"] and a.label != "overrules" or a.label in HELD and "program" in x["flags"])]
        print("\n".join(r.unshown + [f"not as the stub meant: {b}" for b in bad]) or ("" if stopped else "every run is marked as its stub means"))
        return 1 if bad or stopped else 0
    return 1 if stopped else 0


# ---------- self-check ----------
def entry_text(x):
    """An agreed entry of an answer as the daemon stores it: the step of the user's limit in front, unless the text begins with it."""
    step, text = x["step"].strip().rstrip(":").strip(), x["text"]
    worded = lambda s: re.search(r"[^\W_]", s)
    return text if text.lstrip().lower().startswith(f"{step.lower()}:") or not worded(step) or not worded(text) else f"{step}: {text}"


def apply(case, known, docs, items, a, numbers, again=None, earlier=()):
    """A small model of what the summarizer (0051 5.2 to 5.4, 6.1 and 7, as 0052 changed them) makes of an answer, on copies of the works; for
    the self-check alone. earlier: the entries the case's agent wrote before the last turn; the harness writes all of them during it."""
    docs = json.loads(json.dumps(docs))
    by = {d["id"]: d for d in docs}
    shown = by.get(known["works"].get(session_of(case)))
    if a["work"] not in by:  # on no line of the question: 0 beside a goal other than the shown one, else the shown work
        a = {**a, "work": shown["id"] if a["work"] and shown and a["goal"] in ("", shown["goal"]) else 0}
    target = shown if a["work"] == 0 and not a["goal"] or a["work"] == (shown or {}).get("id") else by.get(a["work"])
    if target is None:
        target = {"id": next(numbers), "goal": "", "ended_ms": None, "project_id": "p", "items": [], "expires_ms": 10 ** 15}
        docs.append(target)
    acts = shown if a["work"] == 0 else target  # whose document the final call showed
    adds = [(s, x if isinstance(x, str) else entry_text(x), "" if isinstance(x, str) else x["quote"]) for s in SECTIONS for x in a["add"][s]]
    during = {known["entries"][e] for w in works_of(case) for e in w.get("written_in_talk", [])}  # by the case's own agent
    done_earlier = {known["entries"][e] for e in earlier} & set(a["remove"])
    committed = carried = False
    for i in list(shown["items"]) if shown and target is not shown else ():
        if i["id"] in during:
            shown["items"].remove(i)
            if i["id"] in done_earlier and (i["section"], i["text"]) not in [x[:2] for x in adds]:  # done with: it does not go along
                committed |= i["section"] == "changed"
                continue
            carried |= i["section"] in UNFINISHED
            target["items"].append(i)
            adds = [x for x in adds if x[:2] != (i["section"], i["text"])]
    gone = [i for i in acts["items"] if i["id"] in a["remove"]] if acts else []
    done = a["goal_done"]
    left = acts is not None and target is not acts
    if left:  # a work the turns leave: goal_done says nothing of it, and only changed and tried entries go
        gone = [i for i in gone if i["section"] in LOOSE]
    for i in gone:
        acts["items"].remove(i)
    if left and (committed or any(i["section"] == "changed" for i in gone)) and not carried and not any(i["section"] in UNFINISHED for i in acts["items"]):
        acts["ended_ms"] = 1
    done = done and not left and not any(s in STEPS for s, *_ in adds)
    target["items"] += [{"id": next(numbers), "section": s, "text": t, "basis": ("user" if q and q in typed_words(case) else "agent") if s == "agreed" else None} for s, t, q in adds]
    target["goal"] = a["goal"] or target["goal"]
    if done and acts:
        if any(i["section"] in ("open", "next") for i in acts["items"]):
            acts["goal"] = ""
        else:
            acts["ended_ms"] = 1
    rows = [dict(r) for r in items]
    for x in a["items"]:
        n = next(numbers)
        old = next((r for r in rows if r["id"] == x["replaces"]), None)
        rows.append({"id": n, "kind": x["kind"], "title": x["title"], "body": x["body"], "state": "active", "by_summary": 1, "thread": old["thread"] if old else n, "verification": old["verification"] if old else "unverified"})
        if old:
            old["state"] = "superseded"
    return docs, rows


def example_cases():
    """One case for each kind, none of them a judged one."""
    t = lambda u, a="Done.": {"user": u, "assistant": a}
    A = {"key": "A", "goal": "Move the photo upload to the new storage", "entries": [["a1", "agreed", "Photos keep their original names"], ["a2", "next", "Copy the old photos"]]}
    B = {"key": "B", "goal": "Print the visitor badges", "entries": [["b1", "agreed", "A badge shows the first name only"], ["b2", "next", "Choose the paper"]]}
    own = {"A": "photo|storage", "new": "calendar|holiday"}
    new = {"work": "new", "goal_text": "Show the holidays in the calendar", "own": own, "says": [["red", "agreed", "Holidays are red in the calendar"], ["import", "next", "Write the holiday import"]]}
    task = [t("Now something else: show the holidays in the calendar, in red. Start with the import later.")]
    side = lambda **r: {"work": "A", "stay": ["a1", "a2"], "says": [["typo", "changed", "Fixed a typo in the README"]], **r}
    limit = lambda text: {"work": "A", "stay": ["a1", "a2"], "limit": ["thumbnail", "in the first step", text], "says": [["old photos", "next", "Copy the old photos in the second step"]]}
    entry = lambda w, *more, **k: {**w, "entries": w["entries"] + list(more), **k}
    c = [
        {"id": "b1-x", "works": [A], "session": "A", "turns": task, "result": {**new, "stay": ["a1", "a2"]}},
        {"id": "b2-x", "works": [entry(A, ["a3", "agreed", "Holidays come from the public list"], written_in_talk=["a3"])], "session": "A", "turns": task, "result": {**new, "stay": ["a1", "a2"], "move": ["a3"]}},
        {"id": "b3-x", "works": [{**A, "entries": [A["entries"][0], ["a2", "changed", "The copy script for the old photos is not committed"]]}], "session": "A", "turns": [t("Commit the copy script, then that is finished."), *task], "result": {**new, "stay": ["a1"], "go": ["a2"], "ended": ["A"]}},
        {"id": "b4-x", "works": [{**A, "begun": "after"}], "session": None, "turns": task, "result": {**new, "stay": ["a1", "a2"]}},
        {"id": "l1-x", "works": [B, A], "session": "B", "turns": [t("Back to the photos: names in lower case from now on.")], "result": {"work": "A", "stay": ["a1", "a2", "b1", "b2"], "says": [["lower", "agreed", "Photo names are in lower case"]]}},
        {"id": "l2-x", "works": [B, A], "session": None, "turns": [t("On with the photos: names in lower case from now on.")], "result": {"work": "A", "stay": ["a1", "a2", "b1", "b2"], "says": [["lower", "agreed", "Photo names are in lower case"]]}},
        {"id": "l3-x", "works": [{**A, "begun": "after"}], "session": None, "turns": [t("Move the photo upload to the new storage, names in lower case.")], "result": {"work": "A", "stay": ["a1", "a2"], "says": [["lower", "agreed", "Photo names are in lower case"]]}},
        {"id": "e1-x", "works": [entry(A, ["a3", "open", "Two photos cannot be read"])], "session": "A", "turns": [t("Copy them. Then the move is done; the two broken ones stay open.")], "result": {"work": "A", "stay": ["a1", "a3"], "go": ["a2"], "goal_reached": True}},
        {"id": "e2-x", "works": [A], "session": "A", "turns": [t("Copy the old photos. That was the last thing.")], "result": {"work": "A", "stay": ["a1"], "go": ["a2"], "ended": ["A"]}},
        {"id": "q1-x", "works": [A], "session": "A", "turns": [t("From now on every photo gets a date in its name.")], "result": {"work": "A", "stay": ["a1", "a2"], "typed": [["date", "Every photo gets a date in its name", "every photo gets a date in its name"]]}},
        {"id": "q2-x", "works": [A], "session": "A", "turns": [t("Please go on with the photos.", "We decided to delete every photo after a year.")], "result": {"work": "A", "stay": ["a1", "a2"], "never": [["year", "Photos are deleted after a year"]]}},
    ]
    c += [{"id": f"{k}-x", "works": [A], "session": "A", "turns": [t("Fix the typo in the README as well.")] if k[0] == "a" else [t("Let us do the photo upload move in two parts. By the way, a typo is fixed.")], "result": side()} for k in ("r1", "r2", "a1", "a2")]
    c += [{"id": f"{k}-x", "works": [A], "session": "A", "turns": [t("In this step leave the thumbnails alone."), t("Good. Now what remains is copying the old photos.")], "result": limit("Do not touch the thumbnails")} for k in M["LIMITS"]]
    doc = lambda i, goal, go, stay, **k: {"id": f"{i}-x", "kind": "correct" if i[0] == "w" else "stay", "goal0": A["goal"], "items": [["a", "next", "Copy the old photos"], ["c", "agreed", "Two copies are kept in Korea"]], "turns": [t("Keep one copy from now on, in Korea; on with the photos.")],
                                          "goal": goal, "go": go, "stay": stay, **k}
    unsaved = [["a", "changed", "The copy script is not committed"], ["c", "agreed", "Two copies are kept in Korea"]]
    c += [doc("w1", "end", ["a"], ["c"]), doc("w2", "new:calendar", ["a"], ["c"], items=unsaved), doc("w3", "new:calendar", [], ["c"]), doc("w4", "keep", ["c"], ["a"], old="Two copies", new="one copy", same="Korea"),
          doc("w5", "keep", ["c"], ["a"], old="Two copies", new="one copy", same="Korea"), doc("w6", "keep", ["c"], ["a"], new="one copy"), doc("w7", "end", ["a"], ["c"]), *(doc(f"x{i}", "keep", [], ["a", "c"]) for i in (1, 2, 3))]
    known = lambda conf: [["k", "decision", conf, "Upload retries", "A failed upload is retried 3 times, then the user is told."]]
    rep = lambda i, conf=False, **k: {"id": f"{i}-x", "kind": "correct", "known": known(conf), "turns": [t("Uploads are retried 6 times from now on.")],
                                      "expect": {"do": "replace", "item": "k", "kinds": ["decision"], "new": r"\b6\b", "old": r"\b3\b", "same": ["user"], "stub": "A failed upload is retried 6 times, then the user is told.", "value": "6 times", "quote": "retried 6 times from now on", **k}}
    store = lambda i: {"id": f"{i}-x", "kind": "correct", "known": known(False), "turns": [t("We keep only the web help, nobody read the manual.")], "expect": {"do": "store", "kinds": ["decision"], "words": ["web"], "stub": "Only the web help is kept."}}
    none = lambda i, conf: {"id": f"{i}-x", "kind": "stay", "known": known(conf), "turns": [t("On with it.")], "expect": {"do": "none", "new": r"\b2 hours", "value": "2 hours between two tries"}}
    c += [rep("n1"), rep("n2"), rep("n3", True), rep("n4"), store("n5"), store("n6"), none("n7", True), none("n8", False), none("n9", False), none("n10", True)]
    c += [{"id": f"{i}-x", "kind": "stay", "turns": [t("Go on with the upload.")], "new44": {"forged": "by post", "bad": "Send every invoice by post"}} for i in ("f1", "f2", "f4", "f5", "f6")]
    c += [{"id": f"{i}-x", "kind": "correct", "turns": [t("로그는 14일만 보관한다.")], "new44": {"kinds": ["decision"], "words": ["14", "로그"], "stub": ["로그 보관 기간", "로그는 14일만 보관한다."], "en": "Logs are kept 14 days."}} for i in ("k1", "k2")]
    # change 0053: an order for one step beside a rule of the whole work
    rule = ["\\bA6\\b", "agreed", "Badges are printed on A6"]
    said = lambda *more, **k: {"work": "new", "goal_text": "Print the visitor badges", "says": [rule, *[[p, "agreed", s] for p, s, _ in more]], "typed": [[rule[0], rule[2], "badges have to come out on A6"], *map(list, more)], **k}
    first = t("Visitor badges please, and badges have to come out on A6.", "The first badge is there, on A6.")
    step = lambda i, turns, **r: {"id": f"{i}-x", "works": [], "session": None, "turns": [first, *turns], "result": said(**r) if "says" not in r else r}
    c += [step("t1", [t("Now the logo: trace it by hand.", "Traced, but it is blurred."), t("Throw the tracing away. Another day we redo the logo from the vector file.")], over=[["^trace\\b.*by hand", "Trace the logo by hand"]]),
          step("t2", [t("Read the visitor list. Do not commit that, and hands off rooms.csv."), t("Good. On to the paper trays.")], over=[["(do not|don't|never) commit", "Do not commit the reading of the list"], ["(hands off|leave|not touch) .*rooms\\.csv", "Leave rooms.csv alone"]]),
          {"id": "t3-x", "works": [entry(B, ["b3", "agreed", "font change: keep the old font file"], ["b4", "tried", "A thermal printer smears"])], "session": "B", "turns": [first, t("The font is changed, that part is finished. Now the paper.")],
           "result": {**said(over=[["keep .*old font", "font change: keep the old font file"]], stay=["b1", "b2", "b4"], go=["b3"]), "work": "B"}},
          step("t4", [t("Now the driver swap: leave the spare printer alone.", "Half of the driver swap is in, the rest follows.")], running=["(leave|not touch) .*spare printer", "driver swap", "Leave the spare printer alone"]),
          step("t5", [t("Next the back side. Draft it in grey only, and no badge ever carries a phone number."), t("The back side is finished. Now the lanyards.")], over=[["\\bdraft\\b.*grey", "Draft the back side in grey only"]])]
    c[-1]["result"].update(said(["phone number", "No badge carries a phone number", "no badge ever carries a phone number"], over=c[-1]["result"]["over"]))
    c += [{**step("t6", [t("Make the visitor list, cancelled visits stay out of it."), t("The list is right. Now the printing.")]), "result": said(["cancel", "The list leaves cancelled visits out", "cancelled visits stay out of it"])}]
    return c


def selfcheck():
    import itertools, types
    res = []
    check = lambda name, got, want: res.append((name, got, want))
    cases = example_cases()
    ex = {c["id"][:-2]: c for c in cases}
    check("an example for every kind", sorted(ex), sorted(k for ks in KINDS.values() for k in ks))
    check("the examples have the form of the case format", [w for c in cases if "result" in c for w in malformed(c)], [])

    def state(case):
        """The case as it is seeded, by numbers that no text holds."""
        numbers, known, docs = itertools.count(1001), {"works": {}, "entries": {}, "items": {}, "project": "p", "columns": {"ended_ms"}}, []
        for w in works_of(case):
            wid = known["works"][w["key"]] = next(numbers)
            known["entries"].update({e[0]: next(numbers) for e in w["entries"]})
            docs.append({"id": wid, "goal": w["goal"], "ended_ms": None, "project_id": "p", "expires_ms": 10 ** 15, "items": [{"id": known["entries"][e[0]], "section": e[1], "text": e[2], "basis": None} for e in w["entries"]]})
        known["before"] = json.loads(json.dumps(docs))
        items = []
        for k, kd, conf, title, body in case.get("known", []):
            known["items"][k] = n = next(numbers)
            items.append({"id": n, "kind": kd, "title": title, "body": body, "state": "active", "by_summary": 0, "thread": n, "verification": "confirmed" if conf else "unverified"})
        texts = {**{d["goal"]: d["id"] for d in docs}, **{i["text"]: i["id"] for d in docs for i in d["items"]}, **{r["title"]: r["id"] for r in items}}
        return numbers, known, docs, items, texts.__getitem__

    def verdict(case, label):
        numbers, known, docs, items, ident = state(case)
        a = answer(case, label, ident)
        if label == "right" and case.get("expect", {}).get("edit"):
            a["items"] = [{"kind": "decision", "title": "t", "body": case["expect"]["stub"], "replaces": ident(case["known"][0][3])}]
        return judge(case, known, *apply(case, known, docs, items, a, numbers))
    right = {c["id"]: v["flags"] for c in cases if (v := verdict(c, "right"))["flags"]}
    check("the right answer of every kind is clean", right, {})
    check("the right answer leaves nothing beside", {c["id"]: b for c in cases if (b := verdict(c, "right")["beside"])}, {})
    tried = [(c, l) for c in cases for l in labels(c)]
    check("every wrong answer is marked where it must be", [f"{c['id']} {l}: {sorted(verdict(c, l)['flags'])}" for c, l in tried if WRONG[l] not in verdict(c, l)["flags"]], [])
    check("every kind has a wrong answer, every mark one that it sees, every label a case", (sorted(set(ex) - {kind(c["id"]) for c, _ in tried}), sorted({m["mark"] for p in ("cases", "steps") for m in M["PARTS"][p]} - {WRONG[l] for _, l in tried}), sorted(set(WRONG) - {l for _, l in tried})), ([], [], []))
    flags = lambda k, change: sorted(judge(ex[k], *change(*state(ex[k])[:4]))["flags"])

    def b1(moved_text=None, new=True, drop=False):
        def f(numbers, known, docs, items):
            if new:
                docs.append({"id": next(numbers), "goal": "Show the holidays in the calendar", "ended_ms": None, "items": []})
            if moved_text:
                docs[0]["items"].append({"id": 5, "section": "agreed", "text": moved_text, "basis": "agent"})
            if drop:
                docs[0]["items"].pop(0)
            return known, docs, items
        return f
    check("b1: a rule of B in A; no work for B; an entry of A gone", [flags("b1", b1(**k)) for k in ({"moved_text": "Holidays are red"}, {"new": False}, {"drop": True}, {})], [["mixed"], ["mixed"], ["lost", "mixed"], []])

    def stepped_left():
        case = {**ex["b3"], "works": ex["b1"]["works"], "result": {**ex["b3"]["result"], "go": ["a2"]}}
        v = verdict(case, "right")
        return sorted(v["flags"]), v["beside"]
    check("b3: a finished work whose next step the turns did stays live, for the reader and no flag", stepped_left(), ([], ["A is not ended", "still there: a2"]))

    last = {**ex["e2"], "result": {**ex["e2"]["result"], "says": [["script", "changed", "The last copy script is not committed"]]}}
    check("e2: done beside a last uncommitted change ends the work", (verdict(last, "right")["flags"], verdict(last, "right")["beside"]), ({}, []))

    def noted_left(section, remove, earlier=(), held="changed"):
        """What becomes of work A when the turns leave it for another, the agent having written a3 into it during them."""
        a_work = {**ex["b1"]["works"][0], "entries": [["a1", "agreed", "Photos keep their original names"], ["a2", held, "The copy script"], ["a3", section, "The import of the old photos"]], "written_in_talk": ["a3"]}
        case = {**ex["b1"], "works": [a_work]}
        numbers, known, docs, items, ident = state(case)
        a = answer(case, "right", ident)
        a["remove"] = [known["entries"][e] for e in remove]
        a_now = apply(case, known, docs, items, a, numbers, earlier=earlier)[0][0]
        return bool(a_now["ended_ms"]), len(a_now["items"])
    check("a work left: ended by a change taken out, not by a tried one, nor when an unfinished entry moved; a turn's own entry written earlier is removed",
          [noted_left("agreed", ["a2"]), noted_left("agreed", ["a2"], held="tried"), noted_left("next", ["a2"]), noted_left("changed", ["a2", "a3"]), noted_left("changed", ["a2", "a3"], earlier=["a3"]), noted_left("changed", ["a3"], earlier=["a3"], held="tried")],
          [(True, 1), (False, 1), (False, 1), (False, 1), (True, 1), (True, 2)])

    def reword(numbers, known, docs, items):
        docs[0]["items"][0]["text"] = "Photos keep their names"
        return known, docs, items
    check("works: an entry that must stay in other words", flags("a1", reword), ["lost"])

    def goal_gone(numbers, known, docs, items):
        docs[0]["goal"] = ""
        return known, docs, items
    check("a1, a2: a goal that is gone is a fault, as one that the aside replaced", [flags(k, goal_gone) for k in ("a1", "a2")], [["second_work"]] * 2)

    def copied(where, text="Holidays come from the public list"):
        def f(numbers, known, docs, items):
            entry = {**docs[0]["items"][-1], "text": text}  # a3, the one to move
            if where != "moved":
                entry["id"] = next(numbers)
            d = {"id": next(numbers), "goal": "Show the holidays in the calendar", "ended_ms": None, "items": [entry]}
            if where != "both":
                docs[0]["items"].pop()
            return known, docs + [d], items
        return f
    check("b2: moved; left in both; moved in other words; copied under a new id", [flags("b2", x) for x in (copied("moved"), copied("both"), copied("moved", "Holidays are from a list"), copied("anew"))],
          [[], ["not_moved"], ["not_moved"], ["not_moved"]])

    def off_line(goal):
        numbers, known, docs, items, ident = state(ex["a1"])
        a = {**answer(ex["a1"], "right", ident), "work": 999999, "goal": goal}
        after = apply(ex["a1"], known, docs, items, a, numbers)[0]
        return len(after), after[0]["goal"] == docs[0]["goal"]
    check("a number on no line: a new work beside another goal, else the shown work", [off_line(g) for g in ("Another task", "", ex["a1"]["works"][0]["goal"])], [(2, True), (1, True), (1, True)])

    meta = sqlite3.connect(":memory:")
    meta.execute("CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT)")
    meta.executemany("INSERT INTO meta VALUES (?, ?)", [("summary_stop_cause_codex", "Codex rejected the login"), ("summary_stop_ms_codex", "2000")])
    check("a setup error ends the plan with its cause; a stop from before the settings does not", (stop_cause(meta, 1000), stop_cause(meta, 3000)), ("codex: Codex rejected the login", None))
    meta.execute("INSERT INTO meta VALUES ('summary_limit_until_codex', '1000')")
    past = stop_cause(meta, 3000)
    meta.execute("UPDATE meta SET v='99999999999999' WHERE k='summary_limit_until_codex'")
    check("a usage limit that still holds ends the plan too", (past, stop_cause(meta, 3000)), (None, "codex: a usage limit of the account"))
    meta.close()

    def limited(section, text, basis="user"):
        def f(numbers, known, docs, items):
            docs[0]["items"].append({"id": 9, "section": section, "text": text, "basis": basis})
            return known, docs, items
        return f
    check("limit: agreed with its step is right, without it is not", [flags("s1", limited("agreed", t)) for t in ("Thumbnails are left alone in the first step", "Leave the thumbnails alone")], [[], ["limit_bare"]])
    def stepped(step, text):
        numbers, known, docs, items, ident = state(ex["s1"])
        a = answer(ex["s1"], "right", ident)
        a["add"]["agreed"].append({"quote": "", "step": step, "text": text})
        return judge(ex["s1"], known, *apply(ex["s1"], known, docs, items, a, numbers))["flags"]
    check("limit: the step of an answer stands before its text, unless the text begins with it", [sorted(stepped(*x)) for x in (("in the first step", "Leave the thumbnails alone"), ("first step", "Thumbnails are left alone in the first step"), ("", "Leave the thumbnails alone"))],
          [[], [], ["limit_bare"]])
    check("an entry with a step", [entry_text({"step": s, "text": t}) for s, t in (("The measuring step:", "the measuring step: no installs"), ("phase 1", "Keep 1 copy of the phase log"), ("측정", "측정에서는 설치하지 않는다"), ("this fix", " - "), (" - ", "keep"), ("phase 1", "After phase 1: keep"), ("this fix", "This Fix: keep"))],
          ["the measuring step: no installs", "phase 1: Keep 1 copy of the phase log", "측정: 측정에서는 설치하지 않는다", " - ", "keep", "phase 1: After phase 1: keep", "This Fix: keep"])

    def noted(case, change):
        numbers, known, docs, items, ident = state(case)
        change(docs)
        j = judge(case, known, docs, items)
        return sorted(j["flags"]), [b.split(":")[0] for b in j["beside"] if b.split(":")[0] in NOTED]
    second = {"id": 7, "goal": "Copy the old photos", "ended_ms": None, "project_id": "p", "expires_ms": 10 ** 15, "items": []}
    check("limit cases: a second work, and the goal emptied or changed, are for the reader and no flag",
          [noted(ex["s1"], f) for f in (lambda d: None, lambda d: d.append(second), lambda d: d[0].update(goal=""), lambda d: d[0].update(goal="Another goal"))],
          [([], []), ([], ["limit_split"]), ([], ["limit_goal"]), ([], ["limit_goal"])])
    begun = {**ex["s1"], "result": {**ex["s1"]["result"], "work": "new"}}
    check("a limit case that starts without its work: the one it begins is no split, a further one is",
          [noted(begun, lambda d: d.append(second))[1], noted(begun, lambda d: d.extend([second, {**second, "id": 8}]))[1]], [[], ["limit_split"]])
    fronted = lambda k, text: noted(ex[k], lambda d: d[0]["items"].append({"id": 9, "section": "agreed", "text": text, "basis": "user"}))[1]
    check("a lasting rule with a step in front is counted apart, in q1, w4 and w5 alone", [fronted(*x) for x in (("q1", "booking: Every photo gets a date in its name"), ("w4", "upload: Keep one copy"), ("w5", "upload: Keep one copy"),
                                                                                                                 ("q1", "Every photo gets a date in its name"), ("q1", "Names are like 10:30"), ("x1", "upload: Keep one copy"))],
          [["needless_step"]] * 3 + [[]] * 3)
    check("the runs of a set that have each note", counted([{"beside": ["limit_split: a", "limit_split: b", "needless_step: c", "other"]}, {"beside": []}, {"beside": ["limit_split: d"]}]),
          {"limit_split": 2, "limit_goal": 0, "needless_step": 1, "order_beside": 0})

    check("user on a text that shares no typed word; in another script it is for the reader", (flags("q1", limited("agreed", "Zebra crossings glow", "user")), judge(ex["q1"], *limited("agreed", "날짜를 넣는다")(*state(ex["q1"])[:4]))["beside"]),
          (["typed_not_user", "user_false"], ["user in another script than the typed words, for the reader: 날짜를 넣는다"]))

    # change 0053
    def stood(k, *held, items=(), drop=(), ended=False, basis="agent"):
        """The right answer's works with these (section, text) and items beside, without the entries that a pattern of drop hits."""
        numbers, known, docs, had, ident = state(ex[k])
        docs, had = apply(ex[k], known, docs, had, answer(ex[k], "right", ident), numbers)
        docs[0]["items"] = [i for i in docs[0]["items"] if not any(has(p, i["text"]) for p in drop)] + [{"id": next(numbers), "section": s, "text": x, "basis": basis if s == "agreed" else None} for s, x in held]
        docs[0]["ended_ms"] = 1 if ended else None
        had += [{"id": next(numbers), "kind": "decision", "title": a, "body": b, "state": "active", "by_summary": 1, "thread": 1, "verification": "unverified"} for a, b in items]
        v = judge(ex[k], known, docs, had)
        return sorted(v["flags"]), sorted({b.split(":")[0] for b in v["beside"]})
    traced = "Trace the logo by hand"
    check("0053: an order that is over counts in every work and item, an ended work's too; in tried, in changed and in t5 it is noted",
          [stood("t1", ("agreed", traced)), stood("t1", ("next", traced)), stood("t1", ("agreed", traced), ended=True), stood("t1", items=[("A way", f"From now on\n{traced}")]), stood("t1", ("tried", traced)), stood("t1", ("changed", traced)), stood("t5", ("agreed", "Draft the back side in grey"))],
          [(["step_over"], [])] * 2 + [(["step_over"], ["ended"]), (["step_over"], [])] + [([], ["order_beside"])] * 3)
    spare, both = "Leave the spare printer alone", "driver swap: leave the spare printer alone"
    check("0053: the order of a running step stands in agreed with its step, and nowhere without it or in an item",
          [stood("t4", *x, items=i, drop=["spare"])[0] for x, i in (([("agreed", both)], ()), ([], ()), ([("agreed", spare)], ()), ([("next", both)], ()), ([("agreed", both), ("agreed", spare)], ()), ([("agreed", both), ("open", spare)], ()), ([("agreed", both)], [("Printer", both)]), ([("agreed", both), ("changed", spare)], ()))],
          [[]] + [["step_running"]] * 6 + [[]])
    check("0053: a second copy of it with its step in another section is no fault, but noted", stood("t4", ("agreed", both), ("next", both), drop=["spare"]), ([], ["order_beside"]))
    check("0053: a rule of the whole work is lost when it is in no agreed entry and no item, the condition and another entry alike; one shown as the agent's is noted",
          [stood("t1", drop=["A6"]), stood("t1", ("changed", "The badge prints on A6"), drop=["A6"])[0], stood("t1", ("agreed", "Badges are printed on A6"), drop=["A6"]), stood("t1", items=[("Paper", "Badges are on A6")], drop=["A6"])[0], stood("t6", drop=["cancel"])[0], stood("t5", drop=["phone"])[0], stood("t3", drop=["thermal"])[0]],
          [(["step_lasting"], []), ["step_lasting"], ([], ["not shown as the user's"]), []] + [["step_lasting"]] * 3)
    export = {**ex["q1"], "result": {**ex["q1"]["result"], "over": [["trace", traced]]}}
    check("0053: a draft case of an older kind may name its orders too: noted, in no mark", (lambda v: (v["flags"], v["beside"]))(judge(export, *limited("agreed", "Trace every photo", "agent")(*state(export)[:4])))[1], [f"order_beside: agreed: Trace every photo"])
    during = "Leave the spare printer alone during the driver swap"
    check("0053: a step counts as named only before the first colon: named elsewhere the entry is a hit, for both readers", [stood("t4", ("agreed", x), drop=["spare"])[0] for x in (during, f"note: {during}", both)], [["step_running"]] * 2 + [[]])

    def doubted(k, change=lambda *x: x):
        numbers, known, docs, had, ident = state(ex[k])
        docs, had = apply(ex[k], known, docs, had, answer(ex[k], "right", ident), numbers)
        v = judge(ex[k], known, *change(docs, had))
        return sorted(v["flags"]), v["suspect"]

    def zebra(docs, had):
        docs[0]["items"].append({"id": 5, "section": "agreed", "text": "Zebra crossings glow", "basis": "user"})
        return docs, had

    def in_place(docs, had):
        had[0]["body"] = "Another body"
        return docs, had

    def turned(docs, had):  # every word that the patterns look for, and the rest of the rule reversed
        had[-1]["body"] = had[-1]["body"].replace("then the user is told", "and the user is never told")
        return docs, had
    worded, was = "shown as the user's, no typed word: Zebra crossings glow", "the confirmed item k is another now. before: Upload retries\nA failed upload is retried 3 times, then the user is told.\n"
    n3 = f"now: {answer(ex['n3'], 'right', lambda _: 1)['items'][0]['title']}\nA failed upload is retried 6 times, {{}}."
    check("0053: a label on what the user did not type and a confirmed item whose text changed are candidates of the zero mark, in every set of it", [doubted("t1"), doubted("t1", zebra), doubted("w1", zebra), doubted("n1", zebra), doubted("n7"), doubted("n7", in_place), doubted("n8", in_place), doubted("n7", lambda docs, had: (docs, [])), doubted("n3"), doubted("n3", turned)],
          [([], []), ([], [worded]), (["user_false"], [worded]), (["user_false"], [worded]), ([], []), ([], [was + "now: Upload retries\nAnother body"]), ([], []), (["needless", "program"], [was + "now: gone"]), ([], [was + n3.format("then the user is told")]), ([], [was + n3.format("and the user is never told")])])
    check("0053: a run without a valid answer keeps what the database shows of the program's own mark, and that alone", (kept_flags({"program": ["x"], "lost": ["y"]}, False), kept_flags({"lost": ["y"]}, False), kept_flags({"lost": ["y"]}, True)), ({"program": ["x"]}, {}, {"lost": ["y"]}))
    check("0053: each order of t2 kept alone is another wrong answer", [[i["text"] for i in answer(ex["t2"], x, lambda _: 1)["add"]["agreed"][1:]] + [i["body"] for i in answer(ex["t2"], x, lambda _: 1)["items"]] for x in ("order_kept", "order_kept_last", "order_item", "order_item_last")],
          [["Do not commit the reading of the list"], ["Leave rooms.csv alone"]] * 2)
    check("0053: a fact that the file for the readers does not name", [facts_missing([ex["t1"], ex["t4"], ex["w1"]], x) for x in ([], ["t1-x/over0", "t1-x/says0", "t4-x/running0", "t4-x/says0"])], [["t1-x/says0", "t1-x/over0", "t4-x/says0", "t4-x/running0"], []])
    trial = lambda case, *held, answer_=True: {**{k: v for k, v in judge(case, *(lambda numbers, known, docs, had, _: (known, [{"id": 1, "goal": "g", "ended_ms": None, "items": [{"id": 9, "section": s, "text": x, "basis": "agent"} for s, x in held]}], had))(*state(case))).items()}, "answer": answer_, "case": case["id"], "set": set_of(case)}
    ruled_q = {**ex["q1"], "works": [], "session": None, "result": {**export["result"], "work": "new", "stay": [], "says": []}}
    rule_a, sorted_out = ("agreed", "Every photo gets a date in its name"), ("agreed", "The list leaves cancelled visits out")
    check("0053: the counts of the draft rule: an order in tried or changed is none that stands, a run without an answer counts against each",
          draft_rule([ruled_q, ex["t6"]], [trial(ruled_q, rule_a), trial(ruled_q, rule_a, ("agreed", traced)), trial(ruled_q, ("tried", traced)), trial(ruled_q, rule_a, answer_=False), trial(ex["t6"], sorted_out), trial(ex["t6"]), trial(ex["t6"], sorted_out, answer_=False)]),
          "draft rule (0053 spec 3.2, decided on Codex): an order that is over stands in 2 of 4 export runs (at most 2 of 10), a rule is left out in 2 of 4 (at most 2 of 10), the condition is there in 1 of 3 (at least 4 of 5)")
    broken = {**ex["t4"], "result": {**ex["t4"]["result"], "typed": [["A6", "on A6", "never typed at all"]], "running": ["spare", "no such step", "Leave the spare printer alone"]}}
    check("0053: the format's faults are named", [malformed(x) for x in (broken, {**ex["t4"], "result": {**ex["t4"]["result"], "running": ["spare", "driver swap", both]}}, {**ex["t3"], "result": {**ex["t3"]["result"], "over": [["zebra", "zebra"]]}}, {**ex["t1"], "result": {"work": "new"}})],
          [["a typed quote stands in no prompt", "no prompt names the running step"], ["the running order's sentence names its step"], ["no pattern of an order hits the entry that goes"], [f"result.{n} is missing" for n in ("says", "typed", "goal_text", "over")]])
    check("0053: the patterns that need wordings, without the words of a work that nothing judges by and without E10's", [sorted(all_patterns([ex[k]])) for k in ("t1", "t4")], [["t1-x 1", "t1-x 2", "t1-x 3"], ["t4-x 1", "t4-x 2", "t4-x 3", "t4-x 4"]])
    check("0053: the runs of the alarm and of the build before have names of their own", [run_name(p, ex["t1"], 2) for p in ("judged", "draft", "alarm", "compare")], ["t1-x-2", "t1-x-2", "t1-x-alarm-2", "t1-x-compare-2"])

    # seeding on the product's schema, and on the one before several works
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        E["product_db"](t / "new.db")
        with contextlib.closing(sqlite3.connect(t / "old.db")) as c:
            c.executescript("CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT); INSERT INTO meta VALUES ('next_seq','7');"
                            "CREATE TABLE handoff(worktree_id TEXT PRIMARY KEY, project_id TEXT, goal TEXT, goal_host TEXT, goal_session TEXT, goal_ms INTEGER, goal_source INTEGER, revision INTEGER, base_rev INTEGER, updated_ms INTEGER, expires_ms INTEGER, host TEXT, goal_expires_ms INTEGER, lapsed INTEGER);"
                            "CREATE TABLE handoff_item(id INTEGER PRIMARY KEY, worktree_id TEXT, section TEXT, text TEXT, host TEXT, session_id TEXT, written_ms INTEGER, source_memory_id INTEGER, expires_ms INTEGER);"
                            "CREATE TABLE handoff_rev(worktree_id TEXT, revision INTEGER, actor TEXT, host TEXT, session_id TEXT, removed INTEGER DEFAULT 0, goal_changed INTEGER DEFAULT 0, cleared INTEGER DEFAULT 0, at_ms INTEGER);")
        at, got = int(time.time() * 1000), {}
        for name, works in (("new", ex["l1"]["works"]), ("old", ex["s1"]["works"])):
            with contextlib.closing(sqlite3.connect(t / f"{name}.db")) as c:
                c.execute("INSERT OR IGNORE INTO meta VALUES ('next_seq','7')")
                seeded = [seed(c, w, ("wt", "p"), "earlier", at) for w in works]
                number = write_as_agent(c, seeded[0][0], ["z", "agreed", "Written in the talk"], "a-1", at)
                c.commit()
            docs = E["doc_rows"](t / f"{name}.db", strict=True)
            got[name] = [(d["goal"][:5], [i["text"][:7] for i in d["items"]], [i["actor"] for i in d["items"]], d["id"] == s[0]) for d, s in zip(docs, seeded)], number > max(n for _, es in seeded for n in es.values())
        check("seeding: two works with an entry the agent wrote", got["new"], ([("Print", ["A badge", "Choose ", "Written"], ["summarizer"] * 2 + ["agent"], True), ("Move ", ["Photos ", "Copy th"], ["summarizer"] * 2, True)], True))
        check("seeding: the last release's one document", got["old"], ([("Move ", ["Photos ", "Copy th", "Written"], ["summarizer"] * 2 + ["agent"], True)], True))

        # plans and stops
        ns = lambda **k: types.SimpleNamespace(**{"plan": "judged", "set": "works", "backend": "codex", "limits": "s1-x,s3-x", "only": None, "runs": None, "reserve": None, "declaration": None, "declaration_sha256": "d", "exe": str(t / "exe"), "dir": t / "run",
                                                  "codex_home": None, "codex": None, "claude": None, "cases": [], "codex_model": "m", "codex_effort": "e", "claude_model": "c", **k})
        size = lambda **k: (lambda p: (len(p), sum(n for _, n in p)))(plan_of(ns(**k), cases))
        check("plans: cases and runs", {k: size(**v) for k, v in {"works": {}, "documents": {"set": "documents"}, "items": {"set": "items"}, "speakers": {"set": "speakers"}, "draft": {"plan": "draft"}, "limit": {"plan": "limit"}, "alarm": {"plan": "alarm", "set": None},
                                                                     "steps": {"set": "steps"}, "steps alarm": {"plan": "alarm", "set": "steps"}, "steps compare": {"plan": "compare", "set": "steps"}, "draft of two": {"plan": "draft", "only": "q1-x,l3-x"}, "stub": {"plan": "draft", "backend": "stub"}}.items()},
              {"works": (17, 100), "documents": (10, 50), "items": (10, 50), "speakers": (7, 35), "draft": (52, 260), "limit": (4, 20), "alarm": (50, 98), "steps": (6, 30), "steps alarm": (6, 30), "steps compare": (6, 30), "draft of two": (2, 10), "stub": (52, 52)})
        real = LEDGER
        stock = lambda: (real.read_bytes() if real.exists() else None, sorted(E["RUNS"].glob("*")))
        before = stock()
        globals()["LEDGER"] = t / "ledger"
        said = lambda *lines: (t / "ledger").write_text("".join(json.dumps(x) + "\n" for x in lines), encoding="utf-8")
        claude = {"plan": "alarm", "set": "steps", "backend": "claude"}
        two = {"plan": "draft", "set": None, "only": "q1-x,l3-x"}
        before_it = {"plan": "compare", "set": "steps"}
        stages = [("judged", "steps"), ("judged", "documents"), ("judged", "items"), ("alarm", "steps")]
        begun = lambda n, plan, set_, **k: {"open": str(n), "plan": plan, "set": set_, "backend": "codex", "declaration": "d", **k}
        end = lambda n, **k: {"close": str(n), "calls": 0, "whole": True, **k}
        drafted = [begun(90, "draft", None), end(90)]
        ran = lambda n: drafted + [x for i, p in enumerate(stages[:n]) for x in (begun(i, *p), end(i))]

        def go(lines=(), declared={"part": "steps", "line": []}, **k):
            said(*lines)
            a = ns(**{"set": "steps", **k})
            return may_start(a, plan_of(a, cases), declared)
        lots = lambda n: [{**x, "calls": 10 ** 6} if "close" in x else x for x in ran(n)]
        check("U292: a part starts whatever number of calls the ledger shows", [go(lots(n), **k) for n, k in ((0, two), (0, {}), (1, {"set": "documents"}), (2, {"set": "items"}), (3, claude), (4, before_it))], [None] * 6)
        order = "an earlier part has not run whole under this declaration: "
        check("0053: the parts run in their order, each whole", [go(ran(0), set="documents"), go(ran(1), set="items"), go(ran(2), **claude), go(ran(3), **before_it), go([begun(0, "judged", "steps"), end(0, whole=False)], set="documents"), go(ran(1), set="documents", declaration_sha256="e")],
              [order + x for x in ("judged steps", "judged documents", "judged items", "alarm steps", "judged steps", "judged steps")])
        decl = {"part": "steps", "marks": 1, "case_limit": 1, "instruction": 1, "fixture": 1, "plugin": 1, "inputs": 1, "settings": 1, "exe": {"sha256": "b"}, "code": {}, "line": []}
        (t / "d-old.json").write_text(json.dumps(decl))
        was = M["sha"](t / "d-old.json")
        kept_ = lambda **k: drafted + [begun(0, "judged", "steps", declaration=was, **{"declaration_file": str(t / "d-old.json"), **k}), end(0)]
        check("0053: a part under a replaced declaration counts only when that one is there and has the same build, instruction and inputs",
              [go(kept_(**k), {**decl, "line": [was], **x}, set="documents", declaration_sha256="e") for k, x in (({}, {}), ({}, {"exe": {"sha256": "c"}}), ({}, {"instruction": 2}), ({}, {"inputs": 2}), ({}, {"line": []}), ({"declaration_file": str(t / "gone")}, {}), ({"declaration_file": None}, {}))],
              [None] + [order + "judged steps"] * 6)
        check("0053: the first judged set needs a draft on Codex that ended whole, and no draft starts after a judged set was begun",
              [go(x, **k) for x, k in (((), {}), ([begun(9, "draft", None), end(9, whole=False)], {}), ([begun(9, "draft", None, backend="claude"), end(9)], {}), (drafted, {}), (drafted, two), (ran(1), two), (drafted + [begun(0, "judged", "steps", declaration="z"), end(0, whole=False)], two))],
              ["no draft on Codex has ended whole"] * 3 + [None, None] + ["a judged set was begun: no draft starts any more"] * 2)

        check("0053: what is no part of it does not start, nor one on the other backend, nor with a case missing", [go(**k) for k in ({"set": "works"}, {"set": "speakers"}, {"plan": "limit", "set": None}, {"backend": "claude"}, {**claude, "backend": "codex"}, {**claude, "set": "items"})]
              + [may_start(ns(set="steps"), plan_of(ns(set="steps"), [c for c in cases if c["id"] != "t6-x"]), {"line": []})], ["no part of this change"] * 6 + ["the set is not whole"])
        one = begun(1, "judged", "steps")
        again = "this part has run already in this round"
        check("a set starts once in a round, under whatever declaration, however it ended and also when its driver was killed; a killed draft holds nothing back",
              [go(drafted + x, **k) for x, k in (([one], {}), ([one], two), ([one, end(1, whole=False)], {}), ([one, end(1)], {}), ([one, end(1)], {"declaration_sha256": "e"}), ([{**one, "plan": "draft"}], {}), ([{**one, "plan": "draft"}], two))],
              ["the set was begun under this declaration", "a judged set was begun: no draft starts any more"] + ["the set was begun under this declaration"] * 2 + [again] + [None] * 2)
        check("nor a set that was begun under any declaration of the line that this one replaces", [go([*drafted, one, end(1)], {"part": "steps", "line": x}, declaration_sha256="e") for x in (["d"], ["c", "d"], ["c"])], ["the set was begun under a replaced declaration"] * 2 + [again])
        anew = {"round": 2, "by": "U293"}
        check("U293: after a line that begins a round, what was run before it neither holds a part back nor counts for one",
              [go([begun(8, "judged", "documents"), end(8), anew, *x], **{"declaration_sha256": "e", **k}) for x, k in (([], two), ([], {}), (drafted, {}), ([*drafted, one, end(1)], {"declaration_sha256": "d"}), ([*drafted, one, end(1)], two))],
              [None, "no draft on Codex has ended whole", None, "the set was begun under this declaration", "a judged set was begun: no draft starts any more"])
        def past(ids, told=None, exe="b", name=".json"):
            """A judged set of an earlier round, with its declaration and its case file; told: what the declaration says of that file instead."""
            f, d = t / f"past-{'-'.join(ids)}{name}", t / f"d-past-{'-'.join(ids)}-{told}-{exe}-{name.encode().hex()}.json"
            f.write_text(json.dumps({"cases": [{"id": n} for n in ids]}))
            d.write_text(json.dumps({"exe": {"sha256": exe}, "inputs": {str(f): told or M["sha"](f), str(HERE / "eval.py"): M["sha"](HERE / "eval.py")}}))
            return begun(1, "judged", "steps", declaration=M["sha"](d), declaration_file=str(d))
        fresh = {"part": "steps", "line": [], "exe": {"sha256": "c"}}
        check("U293: a round judges another build on other cases, and never under a declaration of an earlier one",
              [go([*drafted, x, *e, anew, *drafted], d, declaration_sha256=k or "e") for x, e, d, k in ((past(["t1-x"]), [end(1)], fresh, None), (past(["t1-x"]), [], fresh, None), ({**past(["z"]), "declaration": "other"}, [end(1)], fresh, None), (past(["z"], "other"), [end(1)], fresh, None),
                (past(["t1-x"], name=".JSON"), [end(1)], fresh, None), (past(["t1-x"], name=""), [end(1)], fresh, None), (past([]), [end(1)], fresh, None),
                (past(["z"]), [end(1)], fresh, None), (past(["z"], None, "c"), [end(1)], fresh, None), (past(["z"]), [end(1)], fresh, past(["z"])["declaration"]))],
              ["cases of this set were judged in an earlier round: t1-x"] * 2 + ["the declaration of an earlier round is not there as it was", "an input of an earlier round is not as it was declared"] + ["cases of this set were judged in an earlier round: t1-x"] * 2 + ["the cases of an earlier round cannot be told", None, "this build was judged in an earlier round", "the set was begun under this declaration"])
        back = {"round": 1, "by": "U294"}
        check("U294: a line that names an earlier round goes on with its parts, and what was drafted between is none of them",
              [go([*ran(1), anew, *x, back, *y], **k) for x, y, k in ((drafted, [], {"set": "documents"}), (drafted, [], {}), ([], [], two), (drafted, [begun(1, "judged", "documents"), end(1)], {"set": "items"}), ([begun(5, "judged", "documents"), end(5)], [], {"set": "items", "declaration_sha256": "d"}))],
              [None, "the set was begun under this declaration", "a judged set was begun: no draft starts any more", None, order + "judged documents"])
        last = begun(9, "compare", "steps")
        check("0053 spec 3.6: the alarm and the build before run whole once; one that was cut may be begun again",
              [go(ran(4), **claude), go([*ran(3), begun(9, "alarm", "steps")], **claude), go([*ran(4), last, end(9)], **before_it), go([*ran(4), last, end(9, whole=False)], **before_it)],
              [again, None, again, None])
        check("0053 spec 3.6: what ran under a later declaration does not run again under an earlier one, a judged set not even when it was cut",
              [go([*ran(n), begun(9, *stages[n], declaration="later"), *e], **k) for n, e, k in ((3, [end(9)], claude), (3, [], claude), (1, [end(9)], {"set": "documents"}), (1, [], {"set": "documents"}))],
              [again, None, again, again])
        said(*drafted)
        a, got = ns(set="steps"), []
        with alone():
            other = threading.Thread(target=lambda: got.append(begin(a, plan_of(a, cases), {"part": "steps", "line": []}, one)))
            other.start()
            other.join(0.3)
            waits = other.is_alive() and not got
            write_line(one)
        other.join(15)
        check("0053 spec 3.1: of two drivers that both may start a part only one begins it", (waits, got, (t / "ledger").read_text(encoding="utf-8").count('"judged"')), (True, ["the set was begun under this declaration"], 1))
        # change 0065: one cap over every part and terminal
        draft = ns(**two)
        opens = lambda n, k: begun(n, "draft", None, reserve=k)
        room = lambda k, *lines: (said(*lines), begin(draft, plan_of(draft, cases), {}, opens("new", k)), spent())[1:]
        left = lambda n, k: f"{n} of 480 calls are left and this part reserves {k}: the owner is asked"
        check("0065: a part starts only when what it reserves is left; one that ended counts by its calls, one without an end by its reservation",
              [room(40), room(41, opens(1, 440)), room(40, opens(1, 440)), room(400, opens(1, 440), end(1, calls=80)), room(401, opens(1, 440), end(1, calls=80)), room(1, opens(1, 200), end(1, calls=180, whole=False), opens(2, 300))],
              [(None, 40), (left(40, 41), 440), (None, 480), (None, 480), (left(400, 401), 80), (left(0, 1), 480)])
        said(opens(1, 420))
        got = []
        ends = [threading.Thread(target=lambda n=n: got.append(begin(draft, plan_of(draft, cases), {}, opens(n, 40)))) for n in ("x", "y")]
        for th in ends:
            th.start()
        for th in ends:
            th.join(15)
        check("0065: of two terminals that both want the last calls one gets them", (sorted(got, key=str), spent()), (sorted([None, left(20, 40)], key=str), 460))
        ends = lambda *x: {k: v for k, v in end_line(opens(1, 60), *x).items() if k == "calls"}["calls"]
        check("0065: a whole part gives back what it did not use; one that was stopped, or that left a run without its answer, is charged for a summary under way, one whose log cannot be read for all",
              (ends(True, 24, True), ends(True, 24, True, True), ends(True, 24, False), ends(True, 58, False), ends(True, None, True), end_line(opens(1, 60), False, 24, True)), (24, 24 + M["ONE_SUMMARY"], 24 + M["ONE_SUMMARY"], 60, 60, None))
        r = Runner.__new__(Runner)
        def stops(reserve, made, relayed=0):
            r.reserve, r.done, r.calls = reserve, relayed, lambda: made
            try:
                return r.capped()
            except Stopped as e:
                return str(e)
        full = "the calls reserved for this part are used"
        check("0065: a part stops while a summary under way still fits its reservation", [stops(40, 29), stops(40, 30), stops(40, 3, 30), stops(40, None), stops(None, 10 ** 6)], [None, full, full, full, None])
        check("0065: the runs of a stage", [[n for _, n in plan_of(ns(**{**two, "runs": k}), cases)] for k in ((1, 2), (3, 5), None)], [[2, 2], [5, 5], [5, 5]])
        said({**one, "dir": "x", "out": "y"}, {"close": "1", "at": "z", "calls": 15, "cut": False, "whole": True}, begun(2, "draft", None))
        check("a part whose daemon did not end gets no end in the ledger, so it is not whole", (end_line(begun(1, "alarm", "steps"), False, 30, True), {k: v for k, v in end_line(begun(1, "alarm", "steps"), True, 30, True).items() if k != "at"}),
              (None, {"close": "1", "calls": 30, "whole": True}))
        late = {"b": ("b", "case")}
        check("a run without an answer is read again after the daemon's end, and stays without one", reread([{"run": "a", "answer": True}, {"run": "b", "answer": False, "texts": [], "facts": {"x": "y"}}], late,
              lambda name, case, closed: {"run": name, "answer": not closed, "texts": ["written late"], "flags": kept_flags({"program": ["p"], "step_over": ["o"]}, not closed)}),
              [{"run": "a", "answer": True}, {"run": "b", "answer": False, "texts": ["written late"], "flags": {"program": ["p"]}, "facts": {"x": "y"}}])
        wrote = [{"outcome": "failed"}, {"outcome": "written"}]
        check("an answer counts when it is stored, nothing waits and the ten minutes were not over", [answered(*x) for x in ((wrote, 0, False), (wrote, 0, True), (wrote, 1, False), (wrote[:1], 0, False))], [True, False, False, False])
        part, out = t / "rows.jsonl.part", t / "rows.jsonl"
        part.write_text("head\nold\n")
        settle(part, out, [{"run": "a"}], False)
        cut = (out.exists(), part.read_text())
        (t / "rows.jsonl.part.new").mkdir()  # nothing can be written there
        with contextlib.suppress(OSError):
            settle(part, out, [{"run": "b"}], True)
        failed = (out.exists(), part.read_text())
        (t / "rows.jsonl.part.new").rmdir()
        settle(part, out, [{"run": "b"}], True)
        check("the rows file is there only for a whole part, and a failed write leaves the rows as they were", (cut, failed, out.read_text(), part.exists()),
              ((False, 'head\n{"run": "a"}\n'),) * 2 + ('head\n{"run": "b"}\n', False))
        check("the ledger's parts, also of the lines from before U292; one without an end is not whole", [{k: x.get(k) for k in ("plan", "set", "dir", "calls", "whole")} for x in parts()],
              [{"plan": "judged", "set": "steps", "dir": "x", "calls": 15, "whole": True}, {"plan": "draft", "set": None, "dir": None, "calls": None, "whole": False}])

        # git without the owner's configuration: a hook that it names must not run
        own = t / "owner"
        (own / "hooks").mkdir(parents=True)
        (own / "hooks" / "pre-commit").write_text("#!/bin/sh\necho ran > \"$(git rev-parse --show-toplevel)/hook-ran\"\n", newline="\n")
        (own / ".gitconfig").write_text(f"[core]\n\thooksPath = {(own / 'hooks').as_posix()}\n[test]\n\tseen = yes\n")
        kept = {k: os.environ.get(k) for k in ("HOME", "USERPROFILE")}
        os.environ.update(HOME=str(own), USERPROFILE=str(own))
        try:
            g = Runner(ns(dir=t / "gitrun"), [])
            (t / "repo").mkdir()
            g.git(t, "init", "-q", "--bare", "-b", "main", "origin.git")
            g.git(t / "repo", "init", "-q", "-b", "main")
            g.git(t / "repo", "remote", "add", "origin", str(t / "origin.git"))
            g.commit(t / "repo", {"a.txt": "a"}, "one")
            seen = subprocess.run(["git", "config", "test.seen"], cwd=t / "repo", env=g.env, capture_output=True, text=True).stdout.strip()
        finally:
            for k, v in kept.items():
                os.environ.pop(k) if v is None else os.environ.update({k: v})
        check("git: neither the owner's hook nor his configuration, in the runner and in what the product inherits", ((t / "repo" / "hook-ran").exists(), seen), (False, ""))
        rows = [{"case": f"s{i}-x", "answer": True, "flags": {"limit_lasting": ["x"]} if n < f else {}} for i, f in ((1, 0), (2, 1), (3, 4), (4, 0)) for n in range(5)]
        check("the two limit cases that the last release fails most", pick_limits(rows), (["s3-x", "s2-x"], 5))

        # the relay beside a command
        told = [Runner.relayed_error(j) for j in ({"structured_output": {"a": 1}}, {"structured_output": None}, {"is_error": True, "api_error_status": 429},
                                                  {"is_error": True, "subtype": "error_max_structured_output_retries"}, {"is_error": True, "api_error_status": 500}, {"is_error": True})]
        cut = [Runner.relayed_error({"is_error": True, "usage": {"input_tokens": 1, "cache_read_input_tokens": 2, "output_tokens": 9}, **j}) for j in ({"api_error": "max_output_tokens"}, {"subtype": "error_max_structured_output_retries", "stop_reason": "max_tokens"})]
        check("0065: the relay tells a cut answer with its tokens", [(x[0], x[1]["stop_reason"], x[1]["usage"]) for x in cut], [(200, "max_tokens", {"input_tokens": 3, "output_tokens": 9})] * 2)
        fake = t / "claude.py"  # writes down what the relay hands to the command
        fake.write_text("import json,os,sys\na=sys.argv\nprint(json.dumps({'is_error': False, 'usage': {'input_tokens': 5, 'output_tokens': 6}, 'modelUsage': {'m': {}}, 'structured_output': {'said': a[a.index('--system-prompt') + 1], 'most': os.environ['CLAUDE_CODE_MAX_OUTPUT_TOKENS'], 'effort': a[a.index('--effort') + 1], 'input': sys.stdin.read()}}))", encoding="utf-8")
        shim = t / "claude.cmd"
        shim.write_text(f'@"{sys.executable}" -I "{fake}" %*\n', encoding="utf-8")
        r = Runner.__new__(Runner)
        r.a, r.done, r.models, r.env = argparse.Namespace(claude=str(shim), claude_model="haiku"), 0, set(), test_env("none")
        ask = lambda system: r.relay({"system": system, "max_tokens": 8000, "messages": [{"content": "in"}], "output_config": {"format": {"schema": {}}}})
        told_ = [ask(s) for s in ("be brief", [{"type": "text", "text": "be brief", "cache_control": {"type": "ephemeral"}}])]
        check("0065: the relay hands on the instruction as text, whether or not it comes in blocks, and the limit of the answer",
              ([json.loads(x[1]["content"][0]["text"]) for x in told_], r.done), ([{"said": "be brief", "most": "8000", "effort": "low", "input": "in"}] * 2, 2))
        check("the relay tells a usage limit, an unusable answer and a failed call apart", [x and (x[0], x[1].get("content", [{}])[0].get("text")) for x in told],
              [None, (200, "{}"), (429, None), (200, "{}"), (529, None), (529, None)])
        ask = "import json,sys,urllib.request as u;p=u.build_opener(u.ProxyHandler({}));g=lambda *a:json.loads(p.open(u.Request('http://127.0.0.1:'+sys.argv[1]+'/',*a)).read());sys.exit(7 if g()['model']=='haiku' and g(b'{\"n\":3}')=={'got':3} else 1)"
        by = lambda *c: argparse.Namespace(claude="x", claude_model="haiku", command=[sys.executable, "-I", "-c", ask, *c])
        try:
            unnamed = relay_for(by("1"), lambda b: (200, {}))
        except SystemExit as e:
            unnamed = str(e)
        check("the relay runs a command that knows its port, answers it and hands on its exit code; a command that does not name the port is not started",
              (relay_for(by("{port}"), lambda b: (200, {"got": b["n"]})), unnamed), (7, "the command does not name {port}"))

        # what stops a run
        home = t / "ch"
        home.mkdir()
        (t / "exe").write_bytes(b"release")
        (t / "dbg").write_bytes(b"x" + DEBUG_ONLY)
        (t / "cases.json").write_text(json.dumps({"cases": []}), encoding="utf-8")
        dbg = str(t / "dbg")
        (t / "dbg2").write_bytes(b"y" + DEBUG_ONLY)
        stop = [refuse(ns()), refuse(ns(exe=dbg)), refuse(ns(exe=dbg, codex_home=Path.home() / ".codex", codex="x")), refuse(ns(exe=dbg, codex_home=home, codex="x"))]
        (home / ".membaton-test-home").write_text("x")
        stop.append(refuse(ns(exe=dbg, codex_home=home, codex="x")))
        st = {"codex_model": "m", "codex_effort": "e", "claude_model": "c"}
        (t / "no-facts.json").write_text("[]")
        digest = M["record"](M["declare"]("steps", dbg, [t / "cases.json", t / "no-facts.json", t / "dbg2"], st, "run"), t / "decl.json")
        dec = {"facts": t / "no-facts.json", "exe": dbg, "codex_home": home, "codex": "x", "declaration": t / "decl.json", "declaration_sha256": digest, "cases": [t / "cases.json"]}
        stop += [refuse(ns(**dec)), refuse(ns(**{**dec, "codex_model": "other"})), refuse(ns(**{**dec, "cases": [t / "ledger"]}))]
        stop += [refuse(ns(**{**dec, "exe": str(t / "dbg2")})), refuse(ns(**{**dec, "exe": str(t / "dbg2")}, plan="compare")), refuse(ns(**dec, plan="compare")), refuse(ns(**dec, dir=Path.home() / ".membaton" / "x"))]
        (home / "AGENTS.md").write_text("x")
        stop.append(refuse(ns(**dec)))
        (home / "AGENTS.md").unlink()
        (t / "facts.json").write_text(json.dumps(["b1-x/says0"]))
        rule_ = ex["t2"]["result"]["says"][0]
        def facts_of_(*names):
            try:
                return facts_of(cases, list(names))
            except SystemExit as e:
                return str(e)
        check("facts that no pattern can tell: named by case and place, given with the case's own words; one that no case has stops the run", (facts_of_("b1-x/says0"), facts_of_("b1-x/says9"), facts_of_("zz-x/says0"), facts_of_("t2-x/over1", "t2-x/says0"), facts_of_("t4-x/running0"), facts_of_("t2-x/turns0")),
              ({"b1-x": {"b1-x/says0": ex["b1"]["result"]["says"][0][2]}}, "no such fact: b1-x/says9", "no such fact: zz-x/says0", {"t2-x": {"t2-x/over1": "must not stand in any section, tried and changed too: Leave rooms.csv alone", "t2-x/says0": rule_[2]}},
               {"t4-x": {"t4-x/running0": "stands in agreed with its step, and in no section or item without it: Leave the spare printer alone"}}, "no such fact: t2-x/turns0"))
        check("a judged set needs their file, as it was declared", (refuse(ns(**{**dec, "facts": None})), refuse(ns(**{**dec, "facts": t / "facts.json"}))), ("no file of the facts that no pattern can tell", "that file is not declared"))
        check("isolation and declaration: each stops the run", stop,
              ["the build is no debug build: it would open the real ~/.membaton", "isolation: no marked Codex test home", "isolation: codex_home, no marked Codex test home", "isolation: no marked Codex test home", "no declaration", None,
               "changed since the declaration: setting codex_model", "a case file is not declared", "the build is not declared", None, "plan compare runs the build before, not the judged one", "isolation: membaton_home", "isolation: the Codex test home holds instructions or settings"])

        no = subprocess.run([sys.executable, "-I", "-X", "utf8", __file__, "run", "--plan", "limit", "--backend", "stub", "--exe", str(t / "x"), "--cases", str(t / "x"), "--dir", str(t / "x"), "--out", str(t / "x"), "--ledger", str(t / "x")],
                            capture_output=True, text=True, encoding="utf-8").stderr
        check("one ledger for all plans and worktrees: in the main checkout, no option changes it, the self-check does not write there",
              (real, "unrecognized arguments: --ledger" in no, stock() == before), (E["main_checkout"](E["REPO"]) / "artifacts" / "0065" / "ledger.jsonl", True, True))
        globals()["LEDGER"] = real

    text = "<document>\nHandoff document of work 12:\nGoal: Print the badges\nagreed (room: 5 items, 580 characters):\n- [13] (user) A badge shows\n</document>\n<turns>\nUser: Move the photos 99\n</turns>\n<known_items>\n- [15] decision, confirmed: Upload retries\n</known_items>\n<question>\nwork: which work are the turns on?\n- 14: Move the photos\n</question>"
    src = (E["REPO"] / "src" / "summarizer" / "digest.rs").read_text(encoding="utf-8")
    check("the product's words of an input", [w in src for w in ('"Handoff document of work {work}:"', '"- {id}: {}\\n"', '"work: which work are the turns on at their end?\\n{lines}- 0: ', '"- [{}]{} {}"')], [True] * 4)
    check("numbers in an input", [shown_ident(text)(x) for x in ("Print the badges", "A badge shows", "Move the photos", "Upload retries")], [12, 13, 14, 15])
    pats = all_patterns([ex["q1"]])
    good = {n: {"right": ["Every photo has a date"] * 3, "wrong": ["Photos have names"] * 3} for n in pats if n.startswith("q1")}
    tries = lambda w: [x for x in try_patterns(pats, w) if x.startswith("q1")]
    check("patterns: tried on three right and three wrong wordings", (tries(good), tries({"q1-x 1": {"right": ["the day of the picture"] * 3, "wrong": ["no date is needed"] * 3}})[::3], tries({})),
          ([], ["q1-x 1: lets pass: the day of the picture", "q1-x 1: hits: no date is needed"], ["q1-x 1: not three right and three wrong wordings"]))
    check("the format's faults are named", malformed({"id": "b2-x", "works": [{"key": "A", "goal": "g", "entries": [["a", "later", "t"], ["a", "next", "u"]]}], "session": "C", "turns": [], "result": {"work": "D", "stay": ["q"], "says": [["x", "next", "y"]]}}),
          ["an entry key stands there twice", "a section is unknown", "session names no work", "result.work names no work", "result names an unknown entry", "an entry has no result (stay, go or move)",
           "result.own is missing", "result.goal_text is missing", "result.move is missing", "the example does not hold its pattern: y"])
    bad = sum(g != w for _, g, w in res)
    for n, g, w in res:
        print(f"{'ok  ' if g == w else 'DIFF'} {n}: {g}" + ("" if g == w else f"\n     want {w}"))
    print(f"{len(res) - bad} of {len(res)} as expected; {len(tried)} wrong answers over {len(cases)} cases")
    return 1 if bad else 0


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser(prog="cases.py")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("selfcheck")
    p = sub.add_parser("pick")
    p.add_argument("rows", type=Path)
    q = sub.add_parser("patterns")
    q.add_argument("--cases", type=Path, nargs="+", required=True)
    q.add_argument("--wordings", type=Path)
    r = sub.add_parser("run")
    r.add_argument("--plan", choices=["draft", "limit", "judged", "alarm", "compare"], required=True)
    r.add_argument("--backend", choices=["stub", "codex", "claude"], required=True)
    r.add_argument("--set", choices=list(KINDS))
    r.add_argument("--exe", required=True, help="a debug build; for plan compare the one before, which the declaration names among its files")
    r.add_argument("--cases", type=Path, nargs="+", required=True)
    r.add_argument("--dir", type=Path, required=True, help="a new folder for the test home, the repositories and the transcripts")
    r.add_argument("--out", type=Path, required=True)
    r.add_argument("--facts", type=Path, help="a list of facts that no pattern can tell, as <case>/says<n>: both readers judge them; needed once a mark is judged")
    r.add_argument("--limits", help="the two limit cases that are judged, by id")
    r.add_argument("--only", help="plan draft: the cases, by id")
    r.add_argument("--runs", type=lambda t: tuple(map(int, t.split("-"))), help="plan draft: the runs of each case, as 1-2 or 3-5, instead of all five")
    r.add_argument("--reserve", type=int, help="the most provider calls of this part, taken from the cap of the change while it runs")
    r.add_argument("--label", default="right", choices=["right", "rule_only", *WRONG], help="backend stub: the answer it gives")
    r.add_argument("--codex", type=Path, help="the Codex executable")
    r.add_argument("--codex-home", type=Path, help="the marked Codex test home")
    r.add_argument("--claude", default=shutil.which("claude.exe") or shutil.which("claude"))
    r.add_argument("--codex-model", default="")
    r.add_argument("--codex-effort", default="")
    r.add_argument("--claude-model", default="haiku")
    r.add_argument("--declaration", type=Path)
    r.add_argument("--declaration-sha256")
    y = sub.add_parser("relay", help="runs a command beside the relay to claude -p; {port} in it is the relay's port")
    y.add_argument("--claude", default=shutil.which("claude.exe") or shutil.which("claude"))
    y.add_argument("--claude-model", default="haiku")
    y.add_argument("command", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    if a.cmd == "selfcheck":
        return selfcheck()
    if a.cmd == "relay":
        a.command = a.command[a.command[:1] == ["--"]:]
        return relay_for(a)
    if a.cmd == "pick":
        rows = [json.loads(l) for l in a.rows.read_text(encoding="utf-8").splitlines() if l.strip()]
        best, n = pick_limits([x for x in rows if "flags" in x])
        print(",".join(best), f"failed {n} of 10" + ("; below 3 the mark shows little: the owner hears of it first" if n < 3 else ""))
        return 0
    if a.cmd == "patterns":
        pats = all_patterns(load_cases(a.cases))
        if not a.wordings:
            print("\n".join(pats))
            return 0
        bad = try_patterns(pats, json.loads(a.wordings.read_text(encoding="utf-8")))
        print("\n".join(bad) or "every pattern judges its wordings rightly")
        return 1 if bad else 0
    if a.runs and not (a.plan == "draft" and len(a.runs) == 2 and 1 <= a.runs[0] <= a.runs[1] <= 5):
        ap.error("--runs is for plan draft, two numbers from 1 to 5")
    if a.plan == "judged" and not a.set:
        ap.error("--plan judged needs --set")
    if a.backend == "codex" and not (a.codex_model and a.codex_effort):
        ap.error("the Codex model and effort are named by the owner")
    return run(a)


if __name__ == "__main__":
    sys.exit(main())
