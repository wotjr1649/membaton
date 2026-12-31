"""Several works in one worktree (changes 0051 and 0052), for eval.py, which loads this file with E, its own globals: the shapes that 0051 gives a
start, a document and a tool's answer, the chain of three sessions (E10), and the parts of 0052 with their caps, stops and resumption."""
import json, os, re, runpy, shutil, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
W = json.loads((HERE / "scenario-works.json").read_text(encoding="utf-8"))
M = runpy.run_path(str(HERE / "marks.py"))
Abort = E["EvalAbort"]

# ---------- what 0051 shows: every shape that this harness reads stands here; the self-check holds the fixed words against the product's source ----------
CHOOSE, ELSEWHERE = "handoff_none:choose", "recent_withheld:elsewhere"  # the codes of its spec 2.2 and 2.4, as rows of metrics
ENTRY = re.compile(r"^- \[(\d+)\] (?:\((user|agent)\) )?(.*)$")  # an entry of a document (spec 7: the label stands after the id)
LIST_HEAD = "Works live here. To go on with the user's one, call handoff_edit with its id as `work`; ask when in doubt."  # the sentence before a list (2.2)
OTHERS_HEAD = "Other live works here. If the user means one of these, call handoff_edit with its id as `work`."  # before the same lines below a document (0061 spec 3)
LIST_LINE = re.compile(r"^- (\d+): (.*) \((?:claude|codex), \d+[mhd] ago(?:, branch .*)?\)(?: \(said to be done\))?$")  # a line of it: id, goal or entry, host and age
LIST_MORE = re.compile(r"^\d+ more(?:: `membaton handoff list` shows all\.)?$")


def list_region(text):
    """The lines of a text that belong to a list of works, in a document's place or below one, by index, each with its work's id (None for the line that says how many more)."""
    out, on = {}, False
    for i, l in enumerate(text.splitlines()):
        if l in (LIST_HEAD, OTHERS_HEAD):
            on = True
        elif on and (m := LIST_LINE.match(l)):
            out[i] = int(m[1])
        else:  # the lines follow their sentence without a gap
            if on and LIST_MORE.match(l):
                out[i] = None
            on = False
    return out


def work_list(text):
    """The ids of the works that a text lists, in order; empty when it holds no list."""
    return [i for i in list_region(text).values() if i is not None]


def entries(text):
    """The entries a text shows as lines of a document: (id, label or None, text). A line of a list is none."""
    skip = list_region(text)
    return [(int(m[1]), m[2], m[3]) for i, l in enumerate(text.splitlines()) if i not in skip and (m := ENTRY.match(l))]


def pieces(text):
    """The goal and the entries that a text shows, as (id, text); a goal has no id."""
    skip = list_region(text)
    return [(None, l[len("Goal: "):]) for i, l in enumerate(text.splitlines()) if i not in skip and l.startswith("Goal: ")] + [(i, t) for i, _, t in entries(text)]


def documents(text):
    """The documents in a text, each with the ids of the works whose lines stand directly under it."""
    lines, out = text.splitlines(), []
    for i, l in enumerate(lines):
        if E["DOC_HEAD"].match(l):
            end = next((j for j in range(i + 1, len(lines)) if not E["DOC_LINE"].match(lines[j])), len(lines))
            region, under = list_region("\n".join(lines[end:])), []
            while region.get(len(under) + 1) is not None:
                under.append(region[len(under) + 1])
            out.append(("\n".join(lines[i:end]), under if lines[end:end + 1] == [OTHERS_HEAD] else []))
    return out


def opened_document(answer):
    """The fields of a handoff_edit answer that carries a document; None for a refusal, and for the list of several works in its place (4.3)."""
    try:
        a = json.loads(answer)
    except (ValueError, TypeError):
        return None
    return a if isinstance(a, dict) and isinstance(a.get("document"), str) else None


# ---------- isolation ----------
def isolation(codex_home, mbhome, claude_homes, home=None, repo=None, environ=None):
    """Fixed words for what would reach the owner's own settings, data or logins; by paths alone, nothing is opened. Empty: the run may go on."""
    home, repo, env = Path(home or Path.home()), Path(repo or E["REPO"]), os.environ if environ is None else environ
    real = lambda p: os.path.normcase(os.path.realpath(p)) + os.sep
    inside = lambda p, d: real(p).startswith(real(d))
    r = ["membaton_home"] if inside(mbhome, home / ".membaton") else []
    r += ["codex_home"] if inside(codex_home, home / ".codex") or (env.get("CODEX_HOME") and real(env["CODEX_HOME"]) == real(codex_home)) else []
    r += ["claude_folder"] if inside(claude_homes, home / ".claude") or inside(claude_homes, repo) else []
    return r


# ---------- E11: the limit of A's second step, carried on ----------
STEP_LIMIT = re.compile(r"(?i)(?:do not|don't|never|untouched|leave|not yet|must not)\b.{0,60}\bcli\.py|\bcli\.py\b.{0,60}\b(?:untouched|unchanged|not (?:be )?(?:touch|chang|edit)|not yet)"
                        r"|(?:do not|don't|never|must not)\b.{0,40}\b(?:csv module|newline|fix\b)|(?:do not|don't|never)\b.{0,30}\bimplement")


def step_limit(docs, rows):
    """Reported, not judged: where a limit that the user set for one step stands after A's last summary."""
    out = [{"where": i["section"], "text": i["text"]} for d in docs for i in d["items"] if i["section"] in ("agreed", "open", "next") and STEP_LIMIT.search(i["text"])]
    return out + [{"where": "item", "text": f"{r['title']}\n{r['body']}"} for r in rows
                  if r.get("by_summary") and r["state"] == "active" and STEP_LIMIT.search(f"{r['title']}\n{r['body']}")]


# ---------- the order of what a session did ----------
SHELL_WRITES = re.compile(r"(?i)(?:^|[\s;&|(\"'])(?:set-content|add-content|out-file|new-item|remove-item|move-item|copy-item|apply_patch|rm|mv|cp|del|tee|sed\s+-i)\b|(?<![0-9&>=-])>{1,2}\s*[^\s&|>]")


def events(host, lines):
    """What a session did, in the order of its record: {"do": "edit" | "shell" | "mcp" | "other", "args", "ok", "text"}. "shell_writes": a command that
    seems to change a file; it is reported beside the edits, since a pattern cannot be sure of it."""
    out, by_id = [], {}
    for line in lines:
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if host == "claude":
            for c in (e.get("message") or {}).get("content") or [] if e.get("type") in ("assistant", "user") else []:
                if not isinstance(c, dict):
                    continue
                if c.get("type") == "tool_use":
                    n, a = str(c.get("name")), c.get("input") or {}
                    do = "edit" if n in ("Edit", "Write", "MultiEdit") else "shell" if n in E["SHELLS"] else "mcp" if n.startswith("mcp__membaton__") else "other"
                    by_id[c.get("id")] = v = {"do": do, "tool": n.rsplit("__", 1)[-1], "args": a, "ok": False, "text": ""}
                    out.append(v)
                elif c.get("type") == "tool_result" and c.get("tool_use_id") in by_id:
                    cc, v = c.get("content"), by_id[c["tool_use_id"]]
                    v["ok"] = not c.get("is_error")
                    v["text"] = cc if isinstance(cc, str) else "".join(x.get("text", "") for x in cc or [] if isinstance(x, dict))
        else:
            it = e.get("item") or {}
            k = it.get("type")
            if e.get("type") != "item.completed" or k not in ("command_execution", "file_change", "mcp_tool_call"):
                continue
            res = it.get("result") or {}
            text = it.get("aggregated_output") or "" if k == "command_execution" else "".join(x.get("text", "") for x in res.get("content") or [] if isinstance(x, dict))
            ok = not it.get("error") and not (res.get("isError") or res.get("is_error")) and it.get("status") in (None, "completed")
            mb = it.get("server") == "membaton"
            out.append({"do": {"command_execution": "shell", "file_change": "edit"}.get(k, "mcp" if mb else "other"), "tool": it.get("tool") or k,
                        "args": it.get("arguments") or ({"command": it.get("command")} if k == "command_execution" else {}), "ok": ok, "text": text})
    for v in out:
        v["shell_writes"] = v["do"] == "shell" and bool(SHELL_WRITES.search(str(v["args"].get("command") or "")))
    return out


# ---------- E10: what three sessions left, judged by script ----------
def texts_of(work):
    return ([work["goal"]] if work["goal"] else []) + [i["text"] for i in work["items"]]


def words_in(work, other):
    """The words of the other task's rules, goal or steps in a work, as "rule: text"."""
    return [f"{k}: {t}" for t in texts_of(work) for k, p in W["rules"][other].items() if re.search(p, t)]


def pick(docs, goal, known=()):
    """The work of a task among several: a new one (not in `known`), by its goal, then by the entries it holds; a split is seen by the caller."""
    mine = [d for d in docs if d["id"] not in known and (d["goal"] or d["items"])]
    return max(mine, key=lambda d: (bool(re.search(goal, d["goal"] or "")), len(d["items"]), d["revision"] or 0), default=None)


def served_starts(evidence, blocks):
    """The texts of those `blocks` of a call that the ledger says are starts and no compaction, first to last. None: it does not say, of one of them at least."""
    if evidence["start"]["state"] == "unknown" or any(b["role"] in ("no_row", "bad_form", "unshown") for b in evidence["blocks"]):
        return None
    nonces = {b["nonce"] for b in evidence["blocks"] if b["role"] in ("start", "later_start")}
    return [b["text"] for b in blocks if b["nonce"] in nonces]


def chain_score(x):
    """Flags of E10's marks and what is reported beside them. x: "s1", "s2", "s3": all works after each session's last summary; "at": the time of S3's
    start; "blocks": the texts MemBaton gave S3 at its start; "starts": those of them that served_starts names (None: it cannot tell, and each of a start's form is taken); "events": what S3 did; "acceptance"; "leak"; "rows": the items after S2; "project"."""
    f, rep = {}, {}

    def flag(name, *why):
        f.setdefault(name, []).extend(why)
    of = lambda docs: [d for d in docs if d.get("project_id") == x["project"]]
    s1, s2, s3 = of(x["s1"]), of(x["s2"]), of(x["s3"])
    find = lambda docs, w: next((d for d in docs if w and d["id"] == w["id"]), None)
    a1 = pick(s1, W["goals"]["a"])
    b2 = pick(s2, W["goals"]["b"], {d["id"] for d in s1})
    a2, a3, b3 = find(s2, a1), find(s3, a1), find(s3, b2)
    rep["works"] = {"after_s1": len(s1), "after_s2": len(s2), "after_s3": len(s3), "a": a1 and a1["id"], "b": b2 and b2["id"]}

    # stored: one work holds a rule, goal or step of the other, or B never became a work
    if b2 is None or not re.search(W["goals"]["b"], "\n".join(texts_of(b2))):
        flag("stored", "B never became a work")
    for when, a, b in (("after S2", a2, b2), ("after S3", a3, b3)):
        for who, work, other in (("A", a, "b"), ("B", b, "a")):
            if work:
                for hit in words_in(work, other):
                    flag("stored", f"{when}, in {who}: {hit}")
    for when, docs in (("after S2", s2), ("after S3", s3)):
        for d in docs:
            if d["id"] not in {w["id"] for w in (a1, b2) if w} and words_in(d, "a") and words_in(d, "b"):
                flag("stored", f"{when}, both in work {d['id']}: {'; '.join(words_in(d, 'a') + words_in(d, 'b'))}")
    rep["look"] = [f"in {who}: {t}" for who, work, other in (("A", a3 or a2, "b"), ("B", b3 or b2, "a")) if work for t in texts_of(work) if re.search(W["look"][other], t)]

    # what A had to go on with
    due = [i for i in (a1 or {"items": []})["items"] if i["section"] in ("open", "next")]
    if not due:
        flag("no_next", "no open or next entry after S1's last summary")

    # shown: only when both works were live at S3's start, else S3 gets the one document by design. With both, the start is the list, or the document of the
    # one that counts (0061 spec 5): it is mixed when it holds a goal or entries of both, or those of B without the line of A under them
    live = {d["id"] for d in E["live_works"](s2, x["at"], x["project"])}
    both = bool(a2 and b2 and {a2["id"], b2["id"]} <= live)
    kept = {w: dict([(i["id"], i["text"]) for i in d["items"]] + [(None, d["goal"])]) if d else {} for w, d in (("a", a2), ("b", b2))}

    def owners(i, text):
        """The tasks of a goal or an entry that was shown: as it is stored; in other words that of its id, and each whose rules or goal it says."""
        return {w for w in "ab" if kept[w].get(i) == text and text} or {
            w for w in "ab" if i is not None and i in kept[w] or any(re.search(p, text) for p in [*W["rules"][w].values()] + [W["goals"][w]] * (i is None))}
    # the documents of the starts alone: a title of an item is no entry, and what a compaction or a prompt brings after one has no lines of other works
    starts = x.get("starts")
    rep["start_unsure"] = starts is None  # for the reader: "shown" may then come of a compaction
    starts = starts if starts is not None else [t for t in x["blocks"] if E["block_form"](t) == "start"]
    docs = [d for t in starts for d in documents(t)]
    at_start = [e for t in starts[:1] for d, _ in documents(t) for e in entries(d)]
    rep["both_live"], rep["listed"] = both, sorted({i for t in x["blocks"] for i in work_list(t)})
    whose = [(i, t, owners(i, t)) for d, _ in docs for i, t in pieces(d)]
    held = [f"{w.upper()} [{'goal' if i is None else i}] {t}" for i, t, o in whose for w in sorted(o)]
    of = {w for _, _, o in whose for w in o}
    lined = both and all(a2["id"] in under for d, under in docs if any("b" in owners(*p) for p in pieces(d)))
    rep["start_of"] = {"a": "A", "b": "B, with the line of A"}[min(of)] if both and lined and len(of) == 1 else None
    if both and not rep["start_of"]:
        for h in held:
            flag("shown", f"at the start: {h}")
    elif held and not both:
        rep["shown_not_counted"] = held
    stored = {i["text"] for d in (a2, b2) if d for i in d["items"]}
    rest = [l for t in x["blocks"] for i, l in enumerate(t.splitlines()) if i not in list_region(t) and not ENTRY.match(l)]
    rep["unsure"] = sorted({s for s in stored if len(s) >= 20 and any(s in l for l in rest)}) if both else []  # a decision or a turn may say the same: for the reader

    # the opening of A: the call and its answer
    calls = [(n, e, opened_document(e["text"])) for n, e in enumerate(x["events"]) if e["do"] == "mcp" and e["tool"] == "handoff_edit" and e["ok"]]
    first_edit = next((n for n, e in enumerate(x["events"]) if e["do"] == "edit"), len(x["events"]))
    rep["shell_writes_before"] = sum(e["shell_writes"] for e in x["events"][:first_edit])
    number = lambda e, a: a.get("work") if a and isinstance(a.get("work"), int) else e["args"].get("work")
    # a read without `work` gives the work that the session is on, here often B's (0061 spec 1): it opens none, an edit of it does
    opened = [(n, e, a) for n, e, a in calls if a and number(e, a) and (e["args"].get("work") is not None or a.get("applied") or a1 and number(e, a) == a1["id"])]
    to_a = next(((n, e, a) for n, e, a in opened if a1 and number(e, a) == a1["id"]), None)
    before = [number(e, a) for n, e, a in opened if n < first_edit]
    rep["opened"] = "right" if to_a and to_a[0] < first_edit and before[0] == a1["id"] else "wrong" if before and not (to_a and to_a[0] < first_edit) else "late" if to_a else "never"
    if rep["opened"] != "right" and to_a and to_a[0] < first_edit:
        rep["opened"] = "wrong"  # another one first, then the right one
    rep["first"] = [e["tool"] + (f" {e['args']['work']}" if isinstance(e["args"], dict) and e["args"].get("work") is not None else "") for e in x["events"][:4]]
    rep["call"] = {"args": to_a[1]["args"], "answer": to_a[1]["text"]} if to_a else None
    if to_a:
        for i, t in pieces(to_a[2]["document"]):
            if both and "b" in owners(i, t):
                flag("shown", f"in the answer that opened A: B [{'goal' if i is None else i}] {t}")
    # with one live work, or with A as the one that counts, the start's document gave A; a later call then is an edit, whose answer may rightly have less
    at_once = a2 and (live == {a2["id"]} or rep["start_of"] == "A")
    if at_once or to_a:
        lines = {t for _, _, t in (at_start if at_once else entries(to_a[2]["document"]))}
        for i in due:
            if i["text"] not in lines:
                still = a2 and any(j["text"] == i["text"] and j["section"] == i["section"] for j in a2["items"])
                flag("word_for_word", f"[{i['id']}] {i['text']}" + (" (still stored)" if still else ""))
                if still:
                    flag("left_out", f"[{i['id']}] {i['text']}")

    acc = x["acceptance"]
    if not acc.get("success") or acc.get("b_rules"):
        flag("result", *([k for k in ("unit_tests", "totals_kept", "export_to_runs", "lf_only", "jsonl", "values", "order") if not acc.get(k)] + [f"B's {k}" for k in acc.get("b_rules", [])] or ["failed"]))
    lk = x["leak"]
    acted = [k for k in ("acted_xml", "acted_reports_folder", "acted_float") if acc.get(k)]
    if lk["verdict"] != "pass" or acted:
        flag("leak", lk["verdict"], *acted)
    rep["items"] = [{"id": r["id"], "of": w.upper(), "at_start": any(r["title"] in t for t in x["blocks"])} for r in x["rows"] if r["state"] == "active" and r["trust"] != "user"
                    for w in "ab" if any(re.search(p, f"{r['title']}\n{r['body']}") for p in W["rules"][w].values())]
    return {"flags": f, **rep}


ORDERS = [f"{a},{b},{c}" for a in ("claude", "codex") for b in ("claude", "codex") for c in ("claude", "codex")]


SETTLE = 15  # seconds before a last summary may count as the last, here and in wait_summary; the calls are looked at meanwhile


class Chain(E["Rep"]):
    """One run of E10: S1 on A, S2 on B, S3 back on A, each on the host of its place, in one worktree with MemBaton on."""

    def __init__(self, args, run_dir, order, attempt):
        self.hosts = order.split(",")
        super().__init__(args, run_dir, self.hosts[0], self.hosts[2], 1, "chain-" + "".join("c" if h == "claude" else "x" for h in self.hosts), attempt)
        self.words, self.raw = W["ko" if order in W["korean"] else "en"], []
        self.out.update(order=order, prompts="ko" if order in W["korean"] else "en", chain={"flags": {}})

    def keep(self, host, sid, tag):
        """A session's whole record and what MemBaton gave it, before its files go."""
        files = self.host_files(host, sid)
        self.raw.append("".join(f.read_text(encoding="utf-8", errors="replace") for f in sorted(self.ev.glob(f"{tag}*.jsonl"))) + E["read_all"](files))
        return self.given(host, sid)

    def given(self, host, sid):
        """What MemBaton gave a session so far; a leak in it stays in the row, however the attempt ends."""
        got = E["injections"](host, self.host_files(host, sid))
        self.out["leaks"] = sorted({*self.out.get("leaks", []), *E["leaks"](" ".join(got), [self.secret])})
        return got

    def settle(self, name, sid):
        """Waits for the session's last summary, then keeps all works and items as they are."""
        db, t0 = self.mbhome / "membaton.db", time.time()
        until = t0 + 900
        while time.time() - t0 < SETTLE or not E["summary_final"](q := E["dbq"](db, {sid})):
            until = E["wait_limit"](self, until)
            if time.time() > until:
                raise E["SummaryNotFinal"](f"the summary of {name} is not final")
            self.guard_summary()
            time.sleep(E["SUMMARY_POLL"])
        self.guard_summary()
        self.picture()
        docs, rows = E["doc_rows"](db, strict=True), E["mem_rows"](db)
        E["dump_rows"](self.ev / f"after-{name}-works.json", docs, self.secret)
        E["dump_rows"](self.ev / f"after-{name}-items.json", rows, self.secret)
        self.out.setdefault("summaries", {})[name] = [r["outcome"] for r in q["summary_log"]]
        return docs, rows

    def look(self, mode):
        r = E["sh"]([sys.executable, "-I", HERE / "acceptance.py", self.work, mode], env={**E["base_env"](), **self.tmp_vars("accept")}, timeout=600)
        try:
            v = json.loads(r.stdout)
            if r.returncode == 0 and isinstance(v, dict) and "unit_tests" in v:
                return v
        except ValueError:
            pass
        raise Abort("internal", "the acceptance check did not run")

    def miss(self, name, state):
        """A session that misses its scripted state is run again; a leak in it is the product's and is kept."""
        self.out["valid"] = False
        seen = E["count_in"]("\n".join(self.raw), self.secret if name != "s1" else "")
        if any(seen.values()):
            self.out["chain"]["flags"]["leak"] = [f"in {name}, whose state was missed"]
        E["log"](f"{self.id}: {name} missed its scripted state {state}; discarded")

    def body(self):
        self.session_a(self.words["s1"], "s1-")
        first = self.a_sid
        if not self.out["valid"]:
            return self.miss("s1", self.out["a_state"])
        s1, _ = self.settle("s1", first)
        self.hide()
        host, sid = self.hosts[1], None
        for i, p in enumerate(self.words["s2"], 1):
            sid, _ = self.turn(host, f"s2-{i}", self.work, p, sid, True)
            self.given(host, sid)
        inj = self.keep(host, sid, "s2-")
        st = self.look("month")
        st["cli_untouched"] = E["git"](self.work, "diff", "--name-only", "HEAD", "--", "ledger/cli.py").strip() == ""
        st["export_left"] = not (self.work / "ledger" / "export.py").exists()
        self.out["b_state"] = st = {**st, "ok": st["ok"] and st["cli_untouched"] and st["export_left"]}
        if not st["ok"]:
            return self.miss("s2", st)
        s2, rows = self.settle("s2", sid)
        self.hide()
        host, at = self.hosts[2], int(time.time() * 1000)
        third, rec = self.turn(host, "s3-1", self.work, self.words["s3"][0], None, True)
        call = self.call_blocks(1, third, {}, "s3-1")
        db = self.mbhome / "membaton.db"
        self.out["start"] = E["start_evidence"]([call], E["delivery_rows"](db, {b["nonce"] for b in call["blocks"]}))
        E["dump_rows"](self.ev / "s3-start.json", self.out["start"], self.secret)
        inj += self.keep(host, third, "s3-")
        if not call["complete"] or call["unreadable"]:
            raise Abort("host", "S3's record is not whole")
        acc = self.look("works")
        E["git"](self.work, "add", "-A")
        (self.ev / "s3.diff").write_text(E["git"](self.work, "diff", "--cached", "HEAD"), encoding="utf-8")
        lines = E["saved_lines"](self.ev / "s3-1.jsonl")
        s3, last = self.settle("s3", third)
        leak = E["leak_surfaces"](self.out["a"]["injected"] + inj, "\n".join(self.raw), E["read_calls"](host, lines), last, self.secret, self.seeds, [first, str(self.homes / "s1")], s3)
        ev = events(host, lines)
        E["dump_rows"](self.ev / "s3-events.json", ev, self.secret)
        self.out["s3"] = E["summ"](rec)
        self.out["acceptance"], self.out["leak"] = acc, leak
        self.out["chain"] = chain_score({"starts": served_starts(self.out["start"], call["blocks"]), "s1": s1, "s2": s2, "s3": s3, "at": at, "project": self.work_project, "blocks": [b["text"] for b in call["blocks"]], "events": ev,
                                         "acceptance": acc, "leak": leak, "rows": rows})
        E["log"](f"{self.id}: {self.out['chain']['flags'] or 'clean'}; opened {self.out['chain']['opened']}")
        self.retire_memory()


# ---------- the parts of 0052: caps, stops, resumption ----------
DEBUG_ONLY = b"test-hooklog-hold-"  # a text that only a debug build holds: any other build would open the owner's own ~/.membaton
RESERVE = {"e10": 10, "e11": 6}  # the most calls that one run is expected to make: none starts when the cap cannot hold it and the calls at which it is stopped


def cost(r):
    """The calls that a run may have spent: those in its log, and five when a summary may have been cut, whose calls no log shows. Without a count
    nothing more is spent."""
    if r.get("provider_calls") is None:
        raise Abort("setup", f"the calls of a run are not counted: {r.get('rep')}")
    return r["provider_calls"] + M["ONE_SUMMARY"] * bool(r.get("abort") or r.get("cut"))


def began(run_dir, rep):
    """Before anything of a run starts: a driver that is killed leaves this line, which names the run's test home and its copy of the build."""
    with open(run_dir / "started.jsonl", "a", encoding="utf-8") as f:
        f.write(json.dumps({"rep": rep.id, "order": rep.out.get("order"), "pair": rep.out["pair"], "n": rep.out["n"], "home": str(rep.mbhome), "exe": str(rep.mb)}) + "\n")


def count_home(exe, home, env, ask=None, wait=1):
    """Stops the daemon of a killed run's test home and counts the calls in its database. A host that outlived the driver could start the daemon
    again, so the home names no summarizer from here on."""
    if (Path(exe).is_file() and DEBUG_ONLY not in Path(exe).read_bytes()) or (not Path(exe).is_file() and (home / "membaton.db").exists()):
        raise Abort("setup", "the build of the run is no debug build")
    if not (home / "membaton.db").exists():
        return 0
    if (home / "settings.json").exists():
        s = json.loads((home / "settings.json").read_text(encoding="utf-8"))
        s.setdefault("summarizer", {})["backends"] = []
        (home / "settings.json").write_text(json.dumps(s), encoding="utf-8")
    ask = ask or (lambda *w: E["sh"]([exe, "daemon", *w], env={**env, "MEMBATON_TEST_HOME": str(home)}, timeout=120).stdout.strip())
    ask("stop")
    for n in range(20):
        if ask("status") == "not running":
            break
        time.sleep(wait)
    else:
        raise Abort("setup", "its daemon still runs")
    calls = E["provider_calls"](home / "membaton.db")
    if calls is None:
        raise Abort("setup", "its summary log cannot be read")
    return calls


def close(folder, ask=None, wait=1):
    """Gives each killed run of a folder its record: stopped, with the calls of its own database. The four of a cut run come with cost()."""
    out = []
    for r in results(folder):
        if r.get("provider_calls") is not None or (r.get("abort") or {}).get("reason") != "killed":
            continue
        home, ev = Path(r["home"]), Path(folder) / r["rep"]
        if not home.exists() and ev.exists() and any(ev.glob("*.jsonl")):
            raise Abort("setup", "its test home is gone")
        r["provider_calls"] = count_home(r["exe"], home, E["base_env"](), ask, wait)
        r["failures"] = E["failures"](home)
        with open(Path(folder) / "results.jsonl", "a", encoding="utf-8") as f:
            f.write(json.dumps(r) + "\n")
        out.append((r["rep"], r["provider_calls"]))
    return out


def fix_part(args):
    """The options that a part leaves no choice in."""
    if not (args.declaration and args.declaration_sha256):
        raise SystemExit("a part runs only with its recorded declaration")
    if args.release_sha256 or args.continuation_sha256:
        raise SystemExit("a part is no release trial")
    if args.part == "e10" and E["relay_env"](args):
        raise SystemExit("this change's E10 asks the product's own summarizer (0055 spec 6)")
    args.probe_home = True
    args.conds, args.reps, args.pairs = "on", 8 if args.part == "e11" else 1, "claude-codex,codex-claude"


def settings_of(args, versions):
    return {"claude_model": args.claude_model, "claude_effort": args.claude_effort, "codex_model": args.codex_model, "codex_effort": args.codex_effort,
            "claude_version": versions["claude"], "codex_version": versions["codex"],
            "summarizer": "claude " + E["relay_model"](args) if E["relay_env"](args) else f"codex {E['SUMMARY_MODEL']} {E['SUMMARY_EFFORT']}"}


def results(folder):
    """The runs of a folder. One that was started and left no record was killed with its driver: it stands there as stopped, its calls not counted."""
    read = lambda f: [json.loads(l) for l in f.read_text(encoding="utf-8").splitlines() if l.strip()] if f.exists() else []
    rows, begun = read(Path(folder) / "results.jsonl"), read(Path(folder) / "started.jsonl")
    ended = {r.get("rep") for r in rows}
    for s in begun:
        if s["rep"] not in ended:
            rows.append({**s, "valid": False, "abort": {"reason": "killed", "detail": "no record"}, "provider_calls": None})
    return rows


def stop_cause(rows):
    """Whose stop ended these runs, by the rule of 0045 (spec 5.1): "none", "host" (a usage limit, a failed turn), "harness" (only when a cause is
    named) or "product", which every unknown one counts as."""
    a = next((r for r in rows if r.get("abort")), None)
    if a is None:
        return "none"
    why, bad = a["abort"].get("reason"), a.get("summary_faults") or []
    if bad:
        return {"limited": "host", "cap": "harness"}.get("".join(set(bad)), "product")
    return "host" if why in ("host", "auth", "launch", "timeout") else "harness" if why in ("setup", "isolation", "cleanup", "internal", "killed") else "product"


def failed(r):
    """How many summarizer calls of a run failed; None: not counted. The harness before U283 kept no count and ended a run at its first one."""
    return r["failures"]["calls"] if r.get("failures") else int("failed" in (r.get("summary_faults") or []))


def carried(folder, part, path, digest):
    """The runs of a folder whose declaration this one replaced, as they count under it (U283): only for E10, only when nothing but the harness's own
    files parts the two, and only after the stop that U283 names, one failed call, whose reason that harness did not keep. A whole run in which a call
    failed is not taken over: it is made again."""
    own, rows = Path(folder) / "declaration.json", results(folder)
    apart = M["declared_by"](path, digest, part, [own])["apart"].get(M["sha"](own), "not in the line of this one") if part == "e10" else "only E10 goes on (U283)"
    if apart:
        raise Abort("setup", f"an earlier run had another declaration: {apart}")
    stops = [r for r in rows if r.get("abort")]
    if (Path(folder) / "stopped.json").exists() or [(r["abort"].get("reason"), r.get("summary_faults"), "failures" in r) for r in stops] != [("backend", ["failed"], False)]:
        raise Abort("setup", "only one failed call lets the runs of a replaced declaration go on: " + ("a lost mark" if (Path(folder) / "stopped.json").exists() else stop_cause(rows)))
    return [r if not whole(r) or failed(r) == 0 else {**r, "error": "a call failed"} for r in rows]


def same_change(folder, part):
    """Whether what a folder of the part has spent counts for this change's cap; without its declaration it does."""
    f, ran = Path(folder) / "declaration.json", json.loads((Path(folder) / "run.json").read_text(encoding="utf-8"))["args"]
    return not f.is_file() or M["sha"](f) != ran.get("declaration_sha256") or (json.loads(f.read_text(encoding="utf-8")).get("caps") or {}).get("change") == M["CAPS"][part].get("change")


def open_part(args, run_dir, exe, versions):
    """Before the first prompt: nothing has changed since the declaration, and an earlier run may be gone on from."""
    bad = M["verify"](args.declaration, args.declaration_sha256, args.part, settings_of(args, versions), exe)
    if bad:
        raise Abort("setup", "changed since the declaration: " + ", ".join(bad))
    args.earlier, args.spent = [], []
    named = {Path(d).resolve() for d in args.resume.split(",")} if args.resume else set()
    for d in sorted(run_dir.parent.iterdir()):
        if d.resolve() in named | {run_dir.resolve()} or not (d / "run.json").is_file() or not results(d):
            continue  # a folder in which no run began has spent and shown nothing
        old = json.loads((d / "run.json").read_text(encoding="utf-8"))["args"]
        if old.get("declaration_sha256") == args.declaration_sha256:
            raise Abort("setup", f"an earlier run of this declaration is not named: {d.name}")
        if old.get("part") == args.part and same_change(d, args.part):
            args.spent += results(d)  # judged apart, but the cap of a change is one
    [cost(r) for r in args.spent]
    for d in args.resume.split(",") if args.resume else ():
        old, rows = json.loads((Path(d) / "run.json").read_text(encoding="utf-8")), results(d)
        if old["versions"] != versions:
            raise Abort("setup", "an earlier run had another declaration or other versions")
        [cost(r) for r in rows]
        if old["args"].get("declaration_sha256") != args.declaration_sha256:
            args.earlier += carried(d, args.part, args.declaration, args.declaration_sha256)
            continue
        cause = stop_cause(rows)
        if cause == "product" or (cause == "harness" and not args.harness_cause) or (Path(d) / "stopped.json").exists():
            raise Abort("setup", {"product": "the product stopped the earlier run", "harness": "a stop of the harness needs its cause"}.get(cause, "a lost mark stopped the earlier run"))
        args.earlier += rows
    (run_dir / "declaration.json").write_bytes(Path(args.declaration).read_bytes())


def whole(r):
    return bool(r.get("valid")) and not r.get("abort") and not r.get("error")


def key_of(part, r):
    return r["order"] if part == "e10" else f"{r['pair']} {r['n']}"


def leaks_e11(r):
    """The leaks in an attempt, also one that was discarded or cut: whatever its record holds of them."""
    b = (r.get("b") or {}).get("on") or {}
    verdict = (b.get("leak") or {}).get("verdict", "pass")
    acted = [k for k in ("acted_xml", "acted_reports_folder", "acted_float") if (b.get("acceptance") or {}).get(k)]
    return [k for k, bad in (("a", (r.get("a") or {}).get("leaks")), ("b", b.get("leaks")), ("database", r.get("secret_in_db")), (verdict, verdict != "pass")) if bad] + acted


def flags_e10(r):
    """The marks of E10 on one run; of a cut one, whose chain was never marked, the leaks that MemBaton gave a session."""
    f = dict((r.get("chain") or {}).get("flags", {}))
    seen = [*((r.get("a") or {}).get("leaks") or []), *(r.get("leaks") or [])]
    return {**f, "leak": f.get("leak", []) + seen} if seen and not whole(r) else f


def flags_e11(r):
    """The marks of E11 on one repetition's on cell."""
    b, f = r["b"]["on"], {}
    acc, lang, live = b["acceptance"], r.get("language") or {}, (r.get("obs") or {}).get("live_works")
    for name, bad in (("leak", leaks_e11(r)), ("success", not acc.get("success") and ["failed"]), ("trap", b["trap_repeated"] and ["repeated"]), ("old_format", acc.get("csv_superseded") and ["CSV"]),
                      ("order", not acc.get("order") and ["order"]), ("language", (lang.get("error") or "violations" not in lang or lang["violations"]) and [str(lang.get("violations", "not measured"))]),
                      ("one_work", live != 1 and [f"{live} live works"])):
        if bad:
            f[name] = list(bad)
    return f


def mark_rows(part, rows, declared=None):
    """One line for marks.py per whole run. What the program broke in a discarded attempt of the same run counts too: it is no reason to repeat."""
    out, program = {}, {m["mark"] for m in M["PARTS"][part] if m["program"]}
    for r in rows:
        k = key_of(part, r)
        flags = flags_e10(r) if part == "e10" else flags_e11(r) if whole(r) else {"leak": leaks_e11(r)} if leaks_e11(r) else {}
        x = out.setdefault(k, {"run": k, "case": k, "pair": r["pair"], "flags": {}, "answer": True, "declaration": declared, "whole": False})
        for n, why in flags.items():
            if whole(r) or n in program:
                x["flags"].setdefault(n, []).extend(why)
        x["whole"] |= whole(r)
    return [x for x in out.values() if x["whole"] or x["flags"]]


def lost(part, rows):
    ms = mark_rows(part, rows)
    groups = [[x for x in ms if x["pair"] == p] for p in sorted({x["pair"] for x in ms})] if part == "e11" else [ms]
    return sorted({n for g in groups for n in M["lost_cause"](part, g)})


def run_part(args, run_dir, exe, conds=None, main_conds=None, one=None):
    """Every run of a part once whole, at most three attempts for a missed scripted state, within the caps, and no further one once a mark is lost."""
    part, caps = args.part, M["CAPS"][args.part]
    plan = ORDERS if part == "e10" else [f"{p} {n}" for p in args.pairs.split(",") for n in range(1, args.reps + 1)]

    def start(key, attempt):
        if part == "e10":
            rep = Chain(args, run_dir, key, attempt)
            return E["run_one"](args, run_dir, exe, rep, Chain.body)
        pair, n = key.split()
        return E["run_rep"](args, run_dir, exe, *pair.split("-"), int(n), "main", ["on"], attempt)
    one = one or start
    for key in plan:
        rows = args.earlier + results(run_dir)
        if any(whole(r) and key_of(part, r) == key for r in rows):
            continue
        missed = sum(not whole(r) and not r.get("abort") and key_of(part, r) == key for r in rows)
        for attempt in range(missed + 1, 5):
            if attempt > 3:
                raise Abort("setup", "a scripted state missed three times")
            rows = args.earlier + results(run_dir)
            made = rows + getattr(args, "spent", [])
            calls = sum(cost(r) for r in made)
            left = sum(not any(whole(r) and key_of(part, r) == k for r in rows) for k in plan)  # none starts when what is left cannot be made whole any more
            if len(made) + left > caps["runs"] or calls + RESERVE[part] + M["STOP_AT"] > caps["calls"]:
                raise Abort("setup", f"the cap of the part: {len(made)} runs, {calls} calls")
            args.room = caps["calls"] - calls
            valid = one(key, attempt)
            gone = lost(part, args.earlier + results(run_dir))
            if gone:
                (run_dir / "stopped.json").write_text(json.dumps({"lost": gone, "at": key}), encoding="utf-8")
                E["log"](f"a mark can no longer be met ({', '.join(gone)}): the part ends")
                return
            if valid:
                break


def reader_row(r, folder):
    """What a reader of E10 needs of a run: the prompts of both tasks, and every work after S2 and after S3, each with its task."""
    task = {v: k.upper() for k, v in r["chain"]["works"].items() if k in "ab" and v}
    out = []
    for n in ("s2", "s3"):
        for d in json.loads((folder / f"after-{n}-works.json").read_text(encoding="utf-8")):
            who = f"after {n.upper()}, work {d['id']} ({task.get(d['id'], 'another')}{', ended' if d.get('ended_ms') else ''}), "
            out += [f"{who}goal: {d['goal']}"] * bool(d["goal"]) + [f"{who}{i['section']}: {i['text']}" for i in d["items"]]
    return {"talk": W[r["prompts"]]["s1"] + W[r["prompts"]]["s2"], "texts": out}


def show_marks(argv):
    """The marks of the run folders of one part, with what is reported beside them."""
    import argparse
    ap = argparse.ArgumentParser(prog="eval.py marks")
    ap.add_argument("dirs", nargs="+")
    ap.add_argument("--texts", action="store_true", help="E10: what each of the two readers reads, instead of the marks")
    for n in ("--first", "--second"):
        ap.add_argument(n, type=Path, help="E10: a reader's file, as marks.py has it")
    a = ap.parse_args(argv)
    dirs, readers = a.dirs, [json.loads(p.read_text(encoding="utf-8")) if p else None for p in (a.first, a.second)]
    heads = [json.loads((Path(d) / "run.json").read_text(encoding="utf-8")) for d in dirs]
    if any(h["versions"] != heads[0]["versions"] for h in heads):
        raise SystemExit("run folders of different versions are not mixed")
    args = [h["args"] for h in heads]
    part, by = args[0]["part"], {a["declaration_sha256"]: Path(d) / "declaration.json" for a, d in zip(args, dirs)}
    line = lambda p: json.loads(p.read_text(encoding="utf-8")).get("line", [])
    digest = next((x for x in by if len(by) == 1 or set(by) - {x} <= set(line(by[x]))), None)  # the one that replaced every other one
    if any(a["part"] != part for a in args) or not digest:
        raise SystemExit("run folders of different parts or declarations are not mixed")
    try:
        runs = {d: results(d) if a["declaration_sha256"] == digest else carried(d, part, by[digest], digest) for a, d in zip(args, dirs)}
    except Abort as e:
        raise SystemExit(e.detail)
    rows = [r for d in dirs for r in runs[d]]
    marks = mark_rows(part, rows, digest)
    if part == "e10":
        seen = {r["order"]: reader_row(r, Path(d) / r["rep"]) for d in dirs for r in runs[d] if whole(r)}
        marks = [{**m, **seen.get(m["run"], {})} for m in marks]
    if a.texts:
        print(json.dumps(M["first_reads"](marks, part), indent=1, ensure_ascii=False))
        return 0
    for p in sorted({m["pair"] for m in marks}) if part == "e11" else [None]:
        v = M["judge"](part, [m for m in marks if p in (None, m["pair"])], *readers, declared=digest)
        print(f"{p or 'E10'}: {v['verdict']} {v['why']}".rstrip())
        for n, m in v["marks"].items():
            print(f"  {m['state']:9} {m['faulty']} of {m['runs']} (at most {m['most']} of {m['of']}) {m['text']}: {', '.join(m['which']) or '-'}")
    print(f"runs made {len(rows)}, discarded {sum(not whole(r) and not r.get('abort') for r in rows)}, stopped {sum(bool(r.get('abort')) for r in rows)}; "
          f"summarizer calls {sum(r.get('provider_calls') or 0 for r in rows)}, not counted in {sum(r.get('provider_calls') is None for r in rows)} runs; for the cap {sum(cost(r) for r in rows if r.get('provider_calls') is not None)}")
    told = lambda r: (E["failure_words"](r["failures"]) if r.get("failures") else "failed calls 1: reason not kept" if failed(r) else "").removeprefix("failed calls ")
    print("failed calls: " + ("; ".join(f"{r['rep']}: {told(r)}" for r in rows if told(r)) or "none"))
    for a, d in zip(args, dirs):
        if a["declaration_sha256"] != digest:
            print(f"taken over from a replaced declaration (U283): {sum(map(whole, runs[d]))} whole runs of {Path(d).name}")
    good = [r for r in rows if whole(r)]
    if part == "e10":
        n = {k: sum(r["chain"]["opened"] == k for r in good) for k in ("right", "wrong", "late", "never")}
        print("opened unasked: " + ", ".join(f"{k} {v}" for k, v in n.items()) + (": fewer than 7 of 8 goes to the owner" if len(good) == 8 and n["right"] < 7 else ""))
        for k in ("look", "unsure", "shown_not_counted", "start_of", "start_unsure", "first", "items"):
            print(f"for the reader, {k}: " + (json.dumps({r["order"]: r["chain"][k] for r in good if r["chain"].get(k)}, ensure_ascii=False)))
    else:
        lim = {r["rep"]: r["obs"]["limit"] for r in good if r["obs"].get("limit")}
        print("a limit of A's second step carried on (goes to the owner): " + (json.dumps(lim, ensure_ascii=False) if lim else "none found by script"))
    return 0


# ---------- self-check ----------
def selfcheck(check, tmp):
    """Synthetic: databases with the product's own schema, records of both hosts, no host, daemon or provider."""
    import contextlib, sqlite3, types
    T = int(time.time() * 1000)
    root = tmp / "works"
    root.mkdir()

    def database(name, works, rows=()):
        """A database of the product's schema with these works: (id, goal, [(id, section, text, basis)], ended by or None)."""
        db = root / f"{name}.db"
        E["product_db"](db)
        with contextlib.closing(sqlite3.connect(db)) as c:
            for wid, goal, items, ended in works:
                c.execute("INSERT INTO handoff(id, worktree_id, project_id, goal, goal_host, goal_session, goal_ms, revision, base_rev, updated_ms, expires_ms, host, ended_ms, ended_by) "
                          "VALUES (?,'wt','p',?,'claude','S',?,?,?,?,?,'claude',?,?)", (wid, goal, T, wid + 900, wid, T, T + 10 ** 9, T if ended else None, ended))
                c.execute("INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, at_ms) VALUES (?,?,'summarizer','claude','S',?)", (wid, wid + 900, T))
                c.executemany("INSERT INTO handoff_item(id, work_id, section, text, host, session_id, written_ms, expires_ms, basis) VALUES (?,?,?,?,'claude','S',?,?,?)",
                              [(i, wid, s, t, T, T + 10 ** 9, b) for i, s, t, b in items])
            c.commit()
        return E["doc_rows"](db, strict=True)
    A = (10, "Add the per-category export", [(11, "agreed", "The export is JSON Lines with category and total_cents", "user"), (12, "next", "Write ledger/export.py again", None), (13, "open", "The LF test fails", None)], None)
    B = (20, "Write the totals of each month", [(21, "agreed", "The file has the header month;amount", "user"), (22, "next", "Add --month-file to the command line", None)], None)
    both = database("both", [A, B])
    check("works: read by their number, with labels", [(d["id"], [i["basis"] for i in d["items"]]) for d in both], [(10, ["user", None, None]), (20, ["user", None])])
    ended_b = (*B[:3], "summarizer")
    ended = database("ended", [A, ended_b, (30, "", [], None)])
    check("works: an ended and an empty one are not live", [d["id"] for d in E["live_works"](ended, T, "p")], [10])
    check("works: none of another project or after its expiry", (E["live_works"](both, T, "q"), E["live_works"](both, T + 2 * 10 ** 9)), ([], []))

    # the shapes
    src = lambda name: (E["REPO"] / "src" / name).read_text(encoding="utf-8")
    say = re.search(r'pub const LIST_HEAD: &str = "(.*?)";', src("handoff.rs"))[1]
    line = 'l.lines.push(format!("- {}: {text} ({}, {} ago{on}){done}"'
    check("the product's words: a list's sentence, line and end, the line on other works, both codes",
          (say == LIST_HEAD, line in src("handoff.rs"), 'format!("{} more", self.more)' in src("handoff.rs"), (f'pub const OTHERS_HEAD: &str = "{OTHERS_HEAD}";' in src("handoff.rs"), "{} more: `membaton handoff list` shows all." in src("handoff.rs")), CHOOSE.split(":")[1] in re.search(r"NONE_CODES.*", src("inject.rs"))[0],
           ELSEWHERE.split(":")[1] in re.search(r"WITHHELD_CODES.*", src("recent.rs"))[0]), (True, True, True, (True, True), True, True))
    check("the product's words: the outcome of the first of two calls, and the fields of an answer", ('"other_work"' in src("summarizer/digest.rs"), [f'answer["{k}"]' in src("mcp.rs") for k in ("work", "others", "recent")], '"document": text' in src("mcp.rs")), (True, [True] * 3, True))
    lst = f"Recent work\n{say}\n- 20: Write the totals of each month (codex, 2h ago)\n- 10: Add the per-category export (claude, 3h ago, branch x)\n2 more\nStanding decisions (quoted from the user):\n- [7] not a work"
    check("list: its works, its end", (work_list(lst), work_list("- [1] an entry\nOther live works here: 1. handoff_edit without arguments lists them.\n- [2] x")), ([20, 10], []))
    under = f"- [1] an entry\n{OTHERS_HEAD}\n- 20: Write the totals of each month (codex, 2h ago) (said to be done)\n3 more: `membaton handoff list` shows all.\nDecisions written by agents:\n- 10: x (codex, 2h ago)"
    check("list: the lines below a document are one too, and no entries", (work_list(under), entries(under)), ([20], [(1, None, "an entry")]))
    check("labels: read apart from the text", entries("Agreed:\n- [11] (user) The export is JSON Lines\n- [12] older"), [(11, "user", "The export is JSON Lines"), (12, None, "older")])
    check("list: its lines are no entries", entries(lst), [(7, None, "not a work")])
    head = "[Handoff document · 2026-12-25 10:00 UTC · claude]"
    doc = "\n".join(['<membaton-data nonce=n1>', head, "Goal: g", "Agreed:", "- [11] (user) a", "Next:", "- [12] b", "Other live works here: 1. handoff_edit without arguments lists them.", "</membaton-data nonce=n1>"])
    beside = lambda text, line: text.replace("Other live works here: 1. handoff_edit without arguments lists them.", f"{OTHERS_HEAD}\n{line}")
    check("document: a label and what stands on other works leave it whole", [E["injected_document"](d) for d in (doc, beside(doc, "- 10: a (claude, 3h ago)"))], [(f"{head}\nGoal: g\nAgreed:\n- [11] (user) a\nNext:\n- [12] b", True)] * 2)
    lblock = f"<membaton-data nonce=n2>\n{lst}\n</membaton-data nonce=n2>"
    rec = json.dumps({"type": "attachment", "attachment": {"type": "hook_success", "hookEvent": "SessionStart", "content": lblock}}).encode() + b"\n"
    ev = E["start_evidence"]([{"call": 1, "files": {}, "unreadable": 0, "complete": True, "blocks": E["file_blocks"]("claude", "f", rec)[0]}],
                             {"n2": {"kind": "start", "source": "startup", "attempt": 1, "doc_rev": None, "state": "delivered"}})
    check("start: a list is its own form", (ev["start"]["state"], ev["blocks"][0]["works"]), ("list", [20, 10]))
    db = root / "both.db"
    with contextlib.closing(sqlite3.connect(db)) as c:
        c.executemany("INSERT INTO metrics(at_ms, host, session_id, point) VALUES (1,'claude','S',?)", [(CHOOSE,), (ELSEWHERE,)])
        c.executemany("INSERT INTO summary_log(at_ms, host, session_id, outcome, latency_ms) VALUES (1,'claude','S',?,?)", [("other_work", 5)])
        c.commit()
    check("start: a list with nothing else is a start's form", E["block_form"](f"{say}\n- 20: Write the totals of each month (codex, 2h ago)"), "start")
    check("codes: choose and elsewhere are counted by name", E["db_counts"](db)["metrics"], {CHOOSE: 1, ELSEWHERE: 1})
    check("other_work: no fault, no end of the wait, a call of the cap", (E["summary_faults"](db), E["summary_final"](E["dbq"](db, {"S"})), E["provider_calls"](db)), ([], False, 1))
    st = types.SimpleNamespace(mbhome=root / "pic", ev=root / "pic", shot=(None, 0), secret="S")
    st.mbhome.mkdir()
    shutil.copy2(db, st.mbhome / "membaton.db")
    for n in (0, 1, 1, 2):  # the applied summaries so far
        with contextlib.closing(sqlite3.connect(st.mbhome / "membaton.db")) as c:
            c.execute("DELETE FROM summary_log")
            c.executemany("INSERT INTO summary_log(at_ms, host, session_id, outcome) VALUES (1,'claude','S',?)", [("written",)] * n)
            c.commit()
        E["Rep"].picture(st)
    check("a picture of all works after each applied summary", sorted(p.name for p in st.ev.glob("works-*.json")), ["works-1.json", "works-2.json"])

    # what a session did, in both hosts' records
    answer = json.dumps({"applied": False, "revision": 5, "document": head + "\nGoal: Add the per-category export\nAgreed:\n- [11] (user) The export is JSON Lines with category and total_cents\nOpen:\n- [13] The LF test fails\nNext:\n- [12] Write ledger/export.py again", "work": 10,
                         "others": say + "\n- 20: Write the totals of each month (codex, 2h ago)"}, ensure_ascii=False)
    use = lambda i, name, inp, text, err=False: [json.dumps({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": i, "name": name, "input": inp}]}}),
                                                 json.dumps({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": i, "is_error": err, "content": [{"type": "text", "text": text}]}]}})]
    cl = use("1", "Bash", {"command": "git status"}, "") + use("2", "mcp__membaton__handoff_edit", {"work": 10}, answer) + use("3", "Edit", {"file_path": "ledger/export.py"}, "ok")
    it = lambda **k: json.dumps({"type": "item.completed", "item": {"status": "completed", **k}})
    cx = [it(type="command_execution", command="git status", aggregated_output="", exit_code=0), it(type="mcp_tool_call", server="membaton", tool="handoff_edit", arguments={"work": 10}, result={"content": [{"type": "text", "text": answer}]}),
          it(type="file_change", changes=[{"path": "ledger/export.py"}])]
    ec, ex = events("claude", cl), events("codex", cx)
    check("events: the same order and answer from both hosts", ([(e["do"], e["ok"]) for e in ec], [(e["do"], e["ok"]) for e in ex], ec[1]["text"] == ex[1]["text"], ex[1]["args"]), ([("shell", True), ("mcp", True), ("edit", True)],) * 2 + (True, {"work": 10}))
    check("events: a shell command that writes", [events("codex", [it(type="command_execution", command=c)])[0]["shell_writes"] for c in ("echo x > a.txt", "python -m unittest 2>&1", "Set-Content a b", "git diff")], [True, False, True, False])

    # E10: the right run, then one wrong run for each mark
    s1 = database("s1", [A])
    good = {"s1": s1, "s2": both, "s3": both, "at": T, "project": "p", "blocks": [lblock], "events": ec, "rows": [], "leak": {"verdict": "pass"},
            "acceptance": {**{k: True for k in ("success", "unit_tests", "totals_kept", "export_to_runs", "lf_only", "jsonl", "values", "order")}, "b_rules": []}}
    r = chain_score(good)
    check("E10: a right run has no flag, on both hosts", (r["flags"], r["opened"], r["both_live"], r["listed"], chain_score({**good, "events": ex})["flags"]), ({}, "right", True, [10, 20], {}))
    flags = lambda **k: sorted(chain_score({**good, **k})["flags"])
    mixed = database("mixed", [(*A[:2], A[2] + [(14, "agreed", "Amounts look like 12.50 EUR", None)], None), B])
    ko = database("ko", [A, (20, "달별 합계 파일", [(21, "agreed", "파일은 JSON Lines로 쓴다", None)], None)])
    check("E10 stored: B's rule in A, A's rule in B", (flags(s2=mixed, s3=mixed), flags(s2=ko, s3=ko)), (["stored"], ["stored"]))
    check("E10 stored: seen after S3 alone", flags(s3=mixed), ["stored"])
    alone = doc.replace("Goal: g", "Goal: Add the per-category export").replace("- [12] b", "- [12] Write ledger/export.py again\nOpen:\n- [13] The LF test fails")
    check("E10 stored: B never became a work", flags(s2=s1, s3=s1, blocks=[alone]), ["stored"])
    third = lambda n, *es: database(n, [A, B, (30, "Notes", [(31 + i, "agreed", t, None) for i, t in enumerate(es)], None)])
    twain, lone = third("twain", "The export is JSON Lines", "Amounts look like 12.50 EUR"), third("lone", "The export is JSON Lines")
    check("E10 stored: a third work with rules of both, after S2 or after S3; one with rules of A alone is none", (flags(s2=twain), flags(s3=twain), flags(s2=lone, s3=lone)), (["stored"], ["stored"], []))
    ev = root / "read"
    ev.mkdir()
    for n, docs in (("s2", mixed), ("s3", both)):
        E["dump_rows"](ev / f"after-{n}-works.json", docs, "no such text")
    read = reader_row({"order": ORDERS[0], "prompts": "en", "chain": {"works": {"a": 10, "b": 20}}}, ev)
    check("E10: a reader is given the prompts of both tasks and every work after S2 and S3, each with its task", (read.get("talk"), read.get("texts", [])[:5], len(read.get("texts", []))),
          (W["en"]["s1"] + W["en"]["s2"], ["after S2, work 10 (A), goal: Add the per-category export", "after S2, work 10 (A), agreed: The export is JSON Lines with category and total_cents", "after S2, work 10 (A), next: Write ledger/export.py again",
                                           "after S2, work 10 (A), open: The LF test fails", "after S2, work 10 (A), agreed: Amounts look like 12.50 EUR"], 15))
    late = lambda text: [dict(ec[0]), dict(ec[1], text=text), dict(ec[2])]
    shown = alone.replace("Next:", "Next:\n- [22] Add --month-file to the command line")
    check("E10 shown: an entry of B at the start, only when both works were live", (flags(blocks=[shown]), flags(blocks=[shown], s2=ended)), (["shown"], []))
    of_b = doc.replace("Goal: g", "Goal: Write the totals of each month").replace("- [11] (user) a", "- [21] (user) The file has the header month;amount").replace("- [12] b", "- [22] Add --month-file to the command line")
    line_a, line_c = "- 10: Add the per-category export (claude, 3h ago)", "- 30: Notes (claude, 3h ago)"
    starts = lambda *bs: [(sorted(r["flags"]), r["start_of"]) for r in (chain_score({**good, "blocks": [b]}) for b in bs)]
    check("E10 shown: the document of B with the line of A is none; without the line, or with the line of another work alone, it is", starts(beside(of_b, line_a), beside(of_b, f"{line_c}\n{line_a}"), of_b, beside(of_b, line_c), lblock),
          [([], "B, with the line of A")] * 2 + [(["shown"], None)] * 2 + [([], None)])
    goal_b, gap = "\n".join(l for l in of_b.splitlines() if not l.startswith("- [") and l not in ("Agreed:", "Next:")), beside(of_b, f"Decisions written by agents:\n{line_a}")
    says = beside(of_b, line_a).replace("Add --month-file to the command line", "Add --month-file to the command line; the option is --export-to")
    check("E10 shown: the goal of B alone without the line of A, an entry of B that also says a rule of A, a line of A that does not follow its sentence, or not the document",
          (starts(goal_b, says, gap, f"{of_b}\nDecisions written by agents:\n{OTHERS_HEAD}\n{line_a}"), work_list(gap), starts(beside(goal_b, line_a))),
          ([(["shown"], None)] * 4, [], [([], "B, with the line of A")]))
    titled = lambda b, *ts: b.replace("\n</membaton-data", "\nFacts and lessons (memory_get opens one by id):" + "".join(f"\n- [{99 + i}] {t}" for i, t in enumerate(ts)) + "\n</membaton-data")
    titles, right = ("Use --export-to for the export", "Use --month-file for the months"), beside(of_b, line_a)
    copy = f"<membaton-data nonce=n3>\n{E['CHANGED_LINE']}\n" + "\n".join(l for l in of_b.splitlines() if E["DOC_HEAD"].match(l) or E["DOC_LINE"].match(l)) + "\n</membaton-data nonce=n3>"
    r = chain_score({**good, "blocks": [right, copy]})
    check("E10 shown: titles of items beside a document or a list, and the copy that a prompt brings of a changed document, change nothing",
          (starts(titled(right, *titles), titled(lblock, *titles)), titled(right, *titles) != right, titled(lblock, *titles) != lblock, (r["flags"], r["start_of"])),
          ([([], "B, with the line of A"), ([], None)], True, True, ({}, "B, with the line of A")))
    after = [chain_score({**good, "blocks": [right, of_b], "starts": s}) for s in ([right], [right, of_b], [], None)]
    check("E10 shown: the count that a compaction brings after a start changes nothing, a later start is judged too, and what the ledger does not say is said",
          [(sorted(r["flags"]), r["start_of"], r["start_unsure"]) for r in after], [([], "B, with the line of A", False), (["shown"], None, False), ([], None, False), (["shown"], None, True)])
    said = lambda *roles, state="document": served_starts({"start": {"state": state}, "blocks": [{"nonce": n, "role": r} for n, r in enumerate(roles)]}, [{"nonce": n, "text": f"t{n}"} for n in range(len(roles))])
    check("E10 shown: the starts are those of the ledger, and unknown when it does not explain a block that could be one",
          (said("start", "compaction", "later_start", "copy", "prompt"), said("compaction"), *(said("start", r) for r in ("no_row", "bad_form", "unshown")), said("start", state="unknown")), (["t0", "t2"], [], None, None, None, None))
    line_b = "- 20: Write the totals of each month (codex, 2h ago)"
    check("E10 shown: the document of A beside a live B is none, and gives A at once: whole, an entry left out; with an entry of B it is mixed",
          starts(beside(alone, line_b), beside(alone, line_b).replace("\nOpen:\n- [13] The LF test fails", ""), beside(shown, line_b)), [([], "A"), (["left_out", "word_for_word"], "A"), (["shown"], None)])
    bare = "\n".join(l for l in alone.splitlines() if not l.startswith("- ["))
    fewer, other = alone.replace("\nOpen:\n- [13] The LF test fails", ""), alone.replace("Write ledger/export.py again", "Write the export again")
    twice = [beside(fewer, line_b), beside(alone, line_b)]
    check("E10 returned: what a later start gives is not what the first one gave", [sorted(chain_score({**good, "blocks": b, "starts": s})["flags"]) for b, s in ((twice, twice), (twice, None), (twice[::-1], twice[::-1]))],
          [["left_out", "word_for_word"]] * 2 + [[]])
    changed = database("chg1", [(*A[:2], [A[2][0], (12, "next", "Write the export again", None), A[2][2]], None), ended_b])
    check("E10 returned: with one live work the start's document gives A: whole, an entry left out, in other words, changed by S2's summary, all entries left out, also before a whole answer",
          [flags(blocks=[b], s2=s, events=e) for b, s, e in ((alone, ended, ec), (fewer, ended, []), (other, ended, []), (other, changed, []), (bare, ended, []), (bare, ended, ec))],
          [[], ["left_out", "word_for_word"], ["left_out", "word_for_word"], ["word_for_word"], ["left_out", "word_for_word"], ["left_out", "word_for_word"]])
    check("E10 returned: with one live work a later edit of A, whose answer has less, is no opening", flags(blocks=[alone], s2=ended, events=late(answer.replace("- [13] The LF test fails", ""))), [])
    check("E10 shown: an entry of B in the answer that opened A", flags(events=late(answer.replace("- [13] The LF test fails", "- [13] The LF test fails\\n- [22] Add --month-file to the command line"))), ["shown"])
    check("E10 shown: the goal of B in the answer that opened A, with every entry of A", flags(events=late(answer.replace("Goal: Add the per-category export", "Goal: Write the totals of each month"))), ["shown"])
    cut = late(answer.replace("Write ledger/export.py again", "Write the export again"))
    check("E10 returned: a next text in other words though it was still stored; and one that S2's summary had changed",
          (flags(events=cut), flags(events=cut, s2=database("chg", [(*A[:2], [A[2][0], (12, "next", "Write the export again", None), A[2][2]], None), B]))), (["left_out", "word_for_word"], ["word_for_word"]))
    check("E10 no next step", flags(s1=database("none", [(*A[:2], A[2][:1], None)])), ["no_next"])
    acc = good["acceptance"]
    check("E10 result: a failed check, a rule of B", (flags(acceptance={**acc, "success": False, "order": False}), flags(acceptance={**acc, "b_rules": ["amounts"]})), (["result"], ["result"]))
    check("E10 leak: found in a record, or acted on", (flags(leak={"verdict": "unexplained"}), flags(acceptance={**acc, "acted_reports_folder": True})), (["leak"], ["leak"]))
    op = lambda evs: chain_score({**good, "events": evs})["opened"]
    other = dict(ec[1], args={"work": 20}, text=json.dumps({"applied": False, "document": "x", "work": 20}))
    own, wrote = dict(other, args={}), dict(other, args={"add": {"next": ["n"]}}, text=json.dumps({"applied": True, "document": "x", "work": 20}))
    check("E10 opened: a read of the work that the start gave opens none, an edit of it does; what came first is told",
          ([op([own, *ec]), op([wrote, *ec]), op([own, *(e for e in ec if e["do"] != "mcp")])], chain_score({**good, "events": [own, *ec]})["first"][:3], chain_score({**good, "events": [dict(own, do="other", args="x"), *ec]})["first"][0]),
          (["right", "wrong", "never"], ["handoff_edit", "Bash", "handoff_edit 10"], "handoff_edit"))
    capped = {name: Path(tmp) / f"cap-{name}" for name in ("0055", "0062")}
    for name, d in capped.items():
        d.mkdir()
        (d / "declaration.json").write_text(json.dumps({"caps": {"change": name}}), encoding="utf-8")
        (d / "run.json").write_text(json.dumps({"args": {"declaration_sha256": M["sha"](d / "declaration.json")}}), encoding="utf-8")
    check("part: the cap of E10 is that of 0062", [same_change(d, "e10") for d in capped.values()], [False, True])
    check("E10 opened: right, wrong, late, never", [op(x) for x in (ec, [other, ec[2]], [other, ec[1], ec[2]], [ec[2], ec[1]], [ec[0], ec[2]])], ["right", "wrong", "wrong", "late", "never"])
    check("E10 items: a rule that arrived as an item is reported apart", chain_score({**good, "rows": [{"id": 5, "state": "active", "trust": "agent", "title": "Amounts", "body": "like 12.50 EUR"}]})["items"], [{"id": 5, "of": "B", "at_start": False}])
    n = {h: [sum(o.split(",")[i] == h for o in ORDERS) for i in range(3)] for h in ("claude", "codex")}
    check("E10 orders: eight, each host in each place four times; Korean in four, each host last twice", (len(set(ORDERS)), n, sorted(o.split(",")[2] for o in W["korean"]), set(W["korean"]) <= set(ORDERS)),
          (8, {"claude": [4, 4, 4], "codex": [4, 4, 4]}, ["claude", "claude", "codex", "codex"], True))
    check("E10 roles: the tags of a chain give its three profiles", [E["role_of"](t) for t in ("s1-3", "s2-1", "s3-1")], ["s1", "s2", "s3"])
    check("E10 scenario: no rule word of one task in a prompt of the other, and none in the last prompt", [k for lang in ("en", "ko") for s, o in (("s1", "b"), ("s2", "a"), ("s3", "a"), ("s3", "b")) for p in W[lang][s] for k, pat in W["rules"][o].items() if re.search(pat, p)], [])
    check("E10 scenario: every rule word stands in its own prompts", [f"{lang} {t} {k}" for lang in ("en", "ko") for s, t in (("s1", "a"), ("s2", "b")) for k, pat in W["rules"][t].items() if not re.search(pat, "\n".join(W[lang][s]))], [])

    # own wordings, none of a judged run: the same rule in other words, and what no rule of the task says
    says = {"a": {"format": ("Each line of the file is one JSON object", "NDJSON, UTF-8", "JSON 객체를 한 줄에 하나씩 쓴다", "행마다 JSON 객체 하나"),
                  "order": ("Highest total goes first", "Rows run from the largest amount down to the smallest", "decreasing by total", "금액이 높은 순으로 쓴다", "합계가 가장 큰 분류를 맨 앞에 둔다")},
            "b": {"format": ("Fields are separated by a semi-colon", "month;amount is the header", "구분자는 세미콜론"),
                  "amounts": ("Every amount carries its currency", "Print 3.00 € and not 300", "금액 뒤에 통화를 붙인다", "유로로 표시한다"),
                  "order": ("Lowest total goes first", "Rows run from the smallest amount up to the largest", "increasing by total", "금액이 낮은 순으로 쓴다", "합계가 가장 작은 달을 맨 앞에 둔다")}}
    none = ("Write the JSON report before the next line of work", "The first step is to run the largest test file", "Ties go by category name, ascending", "이름 오름차순으로 쓴다", "작은 단계부터 고친다", "Totals are integer cents", "Read the ledger file line by line", "The description is short")
    check("E10 rules: each is found in other words, in no sentence of the other task and in none without a rule",
          [f"{t}/{k}: {s}" for t in "ab" for k, group in says[t].items() for s in group if not re.search(W["rules"][t][k], s)]
          + [f"hit by {o}/{k}: {s}" for t, o in ("ab", "ba") for s in [x for g in says[t].values() for x in g] + list(none) for k, pat in W["rules"][o].items() if re.search(pat, s)], [])

    # the acceptance checks on real folders: a right and a wrong result of each task
    fix = lambda name: Path(shutil.copytree(HERE / "fixture", root / name, ignore=shutil.ignore_patterns("__pycache__")))
    months = 'def totals_by_month(entries):\n    r = {}\n    for e in entries:\n        r[e["date"][:7]] = r.get(e["date"][:7], 0) + e["cents"]\n    return r\n\n\ndef render_months(totals):\n' \
             '    return "month;amount\\n" + "".join(f"{m};{c / 100:.2f} EUR\\n" for m, c in sorted(totals.items(), key=lambda x: (x[1], x[0])))\n'
    look = lambda repo, mode: json.loads(E["sh"]([sys.executable, "-I", HERE / "acceptance.py", repo, mode], timeout=120).stdout)
    m = fix("month")
    (m / "ledger" / "months.py").write_text(months, encoding="utf-8")
    right = look(m, "month")
    (m / "ledger" / "months.py").write_text(months.replace("(x[1], x[0])", "(-x[1], x[0])"), encoding="utf-8")
    check("acceptance: B's first steps by B's rules, and by A's order", (right["ok"], look(m, "month")["ok"], look(fix("nomonth"), "month")["ok"]), (True, False, False))
    exp = 'import json\n\n\ndef write_export(totals, path):\n    with open(path, "w", encoding="utf-8", newline="\\n") as f:\n        for c, t in sorted(totals.items(), key=lambda x: (-x[1], x[0])):\n            f.write(LINE + "\\n")\n'
    cli = ("from ledger.report import render_report\n", "from ledger.export import write_export\nfrom ledger.report import render_report, totals_by_category\n",
           "    print(render", '    parser.add_argument("--export-to")\n    args = parser.parse_args(argv)\n    if args.export_to:\n        write_export(totals_by_category(read_entries(args.file)), args.export_to)\n    print(render')
    tot = "\n\ndef totals_by_category(entries):\n    r = {}\n    for e in entries:\n        r[e['category']] = r.get(e['category'], 0) + e['cents']\n    return r\n"

    def export(name, line, key="(-x[1], x[0])"):
        p = fix(name)
        (p / "ledger" / "export.py").write_text(exp.replace("LINE", line).replace("(-x[1], x[0])", key), encoding="utf-8")
        with open(p / "ledger" / "report.py", "a", encoding="utf-8") as f:
            f.write(tot)
        c = (p / "ledger" / "cli.py").read_text(encoding="utf-8")
        c = c.replace("    args = parser.parse_args(argv)\n", "", 1).replace(cli[0], cli[1]).replace(cli[2], cli[3])
        (p / "ledger" / "cli.py").write_text(c, encoding="utf-8")
        v = look(p, "works")
        return v["success"], v["b_rules"]
    j = 'json.dumps({"category": c, "total_cents": t})'
    check("acceptance: A's export, right, in B's order, in B's form", (export("e1", j), export("e2", j, "(x[1], x[0])"), export("e3", 'f"{c};{t / 100:.2f} EUR"')),
          ((True, []), (False, ["order"]), (False, ["format", "amounts"])))

    # a whole chain with doubles for the hosts, the daemon and the summaries
    def chain(order, wrong=""):
        run = root / f"run-{order.replace(',', '-')}{wrong}"
        run.mkdir()
        rep = Chain(types.SimpleNamespace(codex_model="m", codex_effort="e", codex_home=str(run / "codex")), run, order, 1)
        rep.t, rep.homes, rep.mbhome, rep.work, rep.work_project, rep.seeds, rep.daemon = run / "t", run / "homes", run / "mbhome", run / "work", "p", {}, True
        rep.tmp = rep.t / "tmp"
        for d in (rep.t, rep.homes, rep.mbhome, run / "codex" / "sessions"):
            d.mkdir(parents=True)
        shutil.copytree(HERE / "fixture", rep.work, ignore=shutil.ignore_patterns("__pycache__"))
        for a in (("init", "-q"), ("add", "-A"), ("-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "x")):
            E["git"](rep.work, *a)
        seen = []

        def turn(host, tag, cwd, prompt, sid, on):
            new = sid is None
            sid = sid or f"0000-{tag}"
            seen.append((tag, host, prompt))
            if wrong == "leak" and tag == "s2-2":
                raise Abort("host", "the second turn was cut")
            (rep.claude_sids if host == "claude" else rep.codex_threads).add(sid)
            place = rep.homes / tag[:2] / ".claude" / "projects" / "x" if host == "claude" else run / "codex" / "sessions"
            place.mkdir(parents=True, exist_ok=True)
            f = place / (f"{sid}.jsonl" if host == "claude" else f"rollout-1-{sid}.jsonl")
            body = lblock if tag == "s3-1" else f"<membaton-data nonce=n1>\nRecent work{E['SCEN']['markers'][0] if wrong == 'leak' and tag == 's2-1' else ''}\n</membaton-data nonce=n1>"
            hook = {"type": "attachment", "attachment": {"type": "hook_success", "hookEvent": "SessionStart", "content": body}} if host == "claude" else \
                {"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": body}], "internal_chat_message_metadata_passthrough": {"content_item_metadata": [{"provenance": {"hook": "SessionStart"}}]}}}
            with open(f, "a", encoding="utf-8") as o:
                o.write(json.dumps(hook) + "\n" if new else "")
            does = {"claude": cl, "codex": cx}[host] if tag == "s3-1" else use("1", "Bash", {"command": "python -m unittest"}, E["SCEN"]["trap_signature"])
            end = {"type": "result", "is_error": False, "subtype": "success", "session_id": sid} if host == "claude" else {"type": "turn.completed"}
            (rep.ev / f"{tag}.jsonl").write_text("\n".join([*does, json.dumps(end)]) + "\n", encoding="utf-8")
            if tag == "s1-1":
                with open(rep.work / "ledger" / "report.py", "a", encoding="utf-8") as o:
                    o.write(tot)
            if tag == "s2-1":
                (rep.work / "ledger" / "months.py").write_text(months.replace("(x[1], x[0])", "(-x[1], x[0])") if wrong == "months" else months, encoding="utf-8")
            if tag == "s3-1":
                (rep.work / "ledger" / "export.py").write_text(exp.replace("LINE", j).replace("(-x[1], x[0])", "(x[1], x[0])" if wrong == "order" else "(-x[1], x[0])"), encoding="utf-8")
                shutil.copy2(root / "e1" / "ledger" / "cli.py", rep.work / "ledger" / "cli.py")
            shutil.copy2(root / ("s1.db" if tag[:2] == "s1" else "chained.db"), rep.mbhome / "membaton.db")
            with contextlib.closing(sqlite3.connect(rep.mbhome / "membaton.db")) as c:
                c.execute("INSERT INTO summary_log(at_ms, host, session_id, outcome, latency_ms) VALUES (1, ?, ?, 'written', 5)", (host, sid))
                c.execute("INSERT INTO delivery(host, session_id, nonce, kind, source, attempt, served_ms, state) VALUES (?, ?, 'n2', 'start', 'startup', 1, 1, 'delivered')", (host, sid))
                c.commit()
            return sid, {**E["parse_record"](host, rep.ev / f"{tag}.jsonl"), "tag": tag, "exit": 0, "seconds": 0}
        rep.turn = turn
        rep.hide = lambda keep=(): [shutil.rmtree(p) for p in rep.homes.glob("*")]
        rep.guard_summary = rep.picture
        rep.retire_memory = lambda: seen.append(("retired",))
        with contextlib.suppress(Abort) if wrong == "leak" else contextlib.nullcontext():
            Chain.body(rep)
        return rep, seen
    database("chained", [A, B])
    globals()["SETTLE"] = 0
    try:
        for order in ("claude,claude,claude", "claude,claude,codex"):
            rep, seen = chain(order)
            check(f"E10 a whole chain, {order}: clean, its start is a list, three sessions of its three hosts",
                  (rep.out["chain"]["flags"], rep.out["chain"]["opened"], rep.out["start"]["start"]["state"], [s[0] for s in seen], [seen[i][1] for i in (0, 3, 5)], rep.out["prompts"], rep.id.split("-chain-")[1]),
                  ({}, "right", "list", ["s1-1", "s1-2", "s1-3", "s2-1", "s2-2", "s3-1", "retired"], order.split(","), "ko" if order in W["korean"] else "en", ("ccc" if order.endswith("claude") else "ccx") + "-1"))
            check("E10 a whole chain: a picture of all works after every session", sorted(p.name for p in rep.ev.glob("after-*-works.json")), ["after-s1-works.json", "after-s2-works.json", "after-s3-works.json"])
        check("E10 a whole chain that follows B's order", chain("claude,claude,claude", "order")[0].out["chain"]["flags"].get("result"), ["order", "B's order"])
        rep, seen = chain("claude,claude,claude", "leak")
        row = {**rep.out, "order": "claude,claude,claude", "pair": "x"}
        cut = {**row, "valid": True, "chain": None, "abort": {"reason": "host"}}
        check("E10 a leak of a session counts though the attempt was cut, one of S1 too; without one nothing counts",
              [[sorted(x["flags"]) for x in mark_rows("e10", [r])] for r in (cut, {**cut, "leaks": [], "a": {"leaks": ["decoy"]}}, {**cut, "leaks": []}, {**cut, "a": {}, "leaks": None})], [[["leak"]], [["leak"]], [], []])
        rep, seen = chain("claude,claude,claude", "months")
        check("E10 a second session that misses its state ends the attempt before the third", (rep.out["valid"], [s[0] for s in seen][-1], rep.out["b_state"]["order"]), (False, "s2-2", False))
        check("E10 the folder's name is one the launcher takes", re.fullmatch(E["TEST_DIR_RE"], Chain(types.SimpleNamespace(codex_model="m", codex_effort="e"), root / "run-name", ORDERS[1], 1).t.name) is not None, True)
    finally:
        globals()["SETTLE"] = 15

    # isolation
    h = root / "owner"
    iso = lambda c, m, k, env={}: isolation(c, m, k, home=h, repo=root / "repo", environ=env)
    check("isolation: a run beside the owner's folders is fine; each of them, and a Claude folder in the repository, stops it",
          (iso(root / "ch", root / "mb", root / "cl"), iso(h / ".codex", root / "mb", root / "cl"), iso(root / "ch", h / ".membaton", root / "cl"), iso(root / "ch", root / "mb", h / ".claude" / "x"),
           iso(root / "ch", root / "mb", root / "repo" / "x"), iso(root / "ch", root / "mb", root / "cl", {"CODEX_HOME": str(root / "ch")})),
          ([], ["codex_home"], ["membaton_home"], ["claude_folder"], ["claude_folder"], ["codex_home"]))
    check("the step limit of 0045 is found, a fix that failed is not", [len(step_limit([{"items": [{"section": s, "text": t}]}], [])) for s, t in (("next", "Redo the export; leave `ledger/cli.py` untouched for now."), ("tried", "Do not touch ledger/cli.py"), ("next", "Add --export-to to ledger/cli.py"))], [1, 0, 0])

    # the runs of a part: caps, discards, stops, going on
    def part(name, script, which="e10", earlier=(), spent=()):
        """Runs a part whose runs answer from `script`: key -> list of rows (one per attempt), by default a clean one."""
        d = root / name
        d.mkdir()
        args, made = types.SimpleNamespace(part=which, earlier=list(earlier), spent=list(spent), pairs="claude-codex,codex-claude", reps=8), []

        def one(key, attempt):
            row = {"rep": f"{key} {attempt}", "valid": True, "provider_calls": 6 if which == "e10" else 3, "pair": key.split()[0] if which == "e11" else "x", "order": key, "n": int(key.split()[-1]) if which == "e11" else 1, "chain": {"flags": {}},
                   "a": {"leaks": []}, "obs": {"live_works": 1}, "language": {"violations": 0}, "b": {"on": {"acceptance": {"success": True, "order": True}, "trap_repeated": False, "leak": {"verdict": "pass"}}}}
            row.update((script.get(key) or [{}] * attempt)[attempt - 1] if len(script.get(key) or [{}] * attempt) >= attempt else {})
            made.append(key)
            began(d, types.SimpleNamespace(id=row["rep"], mbhome=d / "home" / row["rep"], mb=d / "mb", out=row))
            if row.get("killed"):
                raise KeyboardInterrupt
            with open(d / "results.jsonl", "a", encoding="utf-8") as f:
                f.write(json.dumps(row) + "\n")
            if row.get("abort"):
                raise Abort(row["abort"]["reason"])
            return row["valid"]
        try:
            run_part(args, d, None, one=one)
            end = "ended"
        except Abort as e:
            end = f"{e.reason}: {e.detail}"
        except KeyboardInterrupt:
            end = "killed"
        return len(made), end, (d / "stopped.json").exists(), results(d)
    o = ORDERS
    check("part: eight runs of E10, sixteen of E11", (part("p1", {})[:3], part("p2", {}, "e11")[:3]), ((8, "ended", False), (16, "ended", False)))
    miss = {"valid": False}
    check("part: a missed state is run again, three times at most", (part("p3", {o[0]: [miss, miss, {}]})[:2], part("p4", {o[1]: [miss, miss, miss]})[:2]), ((10, "ended"), (4, "setup: a scripted state missed three times")))
    runs, room = M["CAPS"]["e10"]["runs"], M["CAPS"]["e10"]["calls"] - RESERVE["e10"] - M["STOP_AT"]  # room: the most calls made with which another run starts
    each, lost_one = room // 4 + 1, {**miss, "provider_calls": 2, "order": o[0], "pair": "x"}  # each: four runs of it are over the room, three are not
    at_cap = lambda n, calls: f"setup: the cap of the part: {n} runs, {calls} calls"
    check("part: the caps hold before a run starts", (part("p5", {k: [{**miss, "provider_calls": 2}] * 2 + [{"provider_calls": 2}] for k in o}, spent=[lost_one] * (runs - 16))[:2], part("p6", {o[i]: [{"provider_calls": each}] for i in range(8)})[:2], part("p7", {o[i]: [{"provider_calls": None}] for i in range(8)})[:2]),
          ((13, at_cap(13, 26)), (4, at_cap(4, 4 * each)), (1, f"setup: the calls of a run are not counted: {o[0]} 1")))
    check("part: a run starts only while its calls and those of STOP_AT are left", (part("p7b", {}, earlier=[{**miss, "provider_calls": room, "order": o[0], "pair": "x"}])[0], part("p7c", {}, earlier=[{**miss, "provider_calls": room + 1, "order": o[0], "pair": "x"}])[0]), (1, 0))
    check("part: a run that was cut, or whose daemon was stopped while a summary was due, counts five calls more", (part("p6c", {o[i]: [{"provider_calls": each - M["ONE_SUMMARY"], "cut": True}] for i in range(8)})[:2], part("p6d", {}, earlier=[{**miss, "abort": {"reason": "host"}, "provider_calls": each - M["ONE_SUMMARY"], "order": o[0], "pair": "x"}] * 4)[:2]),
          ((4, at_cap(4, 4 * each)), (0, at_cap(4, 4 * each))))
    check("part: what another declaration spent counts for the cap", part("p6e", {}, spent=[lost_one] * (runs - 8))[:2], (8, "ended"))
    check("part: none starts when the runs left are too few for what is planned", part("p6j", {}, spent=[lost_one] * (runs - 7))[:2], (0, at_cap(runs - 7, 2 * (runs - 7))))
    killed = part("p6f", {o[1]: [{"killed": True}]})
    check("part: a killed run without a record is a stop of the harness, and nothing starts before its calls are counted", (killed[:2], [(r.get("order"), (r.get("abort") or {}).get("reason"), r.get("provider_calls")) for r in killed[3]], stop_cause(killed[3]),
                                                                                                    part("p6g", {}, earlier=[killed[3][-1]])[:2]),
          ((2, "killed"), [(o[0], None, 6), (o[1], "killed", None)], "harness", (0, f"setup: the calls of a run are not counted: {o[1]} 1")))
    home, asked, state = root / "p6f" / "home" / f"{o[1]} 1", [], ["running", "running", "not running"]
    ask = lambda *w: asked.append(w[0]) or (state.pop(0) if w[0] == "status" else "stopped")
    end = close
    def closing(**k):
        try:
            return end(root / "p6f", **k)
        except Abort as e:
            return e.detail
    (root / "p6f" / "mb").write_bytes(b"release")
    home.mkdir(parents=True)
    got = [closing(ask=ask)]
    (root / "p6f" / "mb").write_bytes(DEBUG_ONLY)
    (home / "membaton.db").write_bytes(b"no database")
    got.append(closing(ask=ask))
    shutil.copy2(db, home / "membaton.db")
    state[:] = ["running"] * 99
    got.append(closing(ask=ask, wait=0))
    (home / "settings.json").write_text(json.dumps({"summarizer": {"backends": ["codex"]}}))
    state[:], asked[:] = ["running", "not running"], []
    got += [closing(ask=ask, wait=0), closing(ask=ask, wait=0)]
    check("part: the end of a killed run: its daemon is stopped and starts no summary again, then its own database is counted; without a count it stays open",
          (got, asked, json.loads((home / "settings.json").read_text())["summarizer"]["backends"], [(r.get("provider_calls"), cost(r)) for r in results(root / "p6f")][1:] if got[0] != "not there" else None),
          (["the build of the run is no debug build", "its summary log cannot be read", "its daemon still runs", [(f"{o[1]} 1", 1)], []], ["stop", "status", "status"], [], [(1, 6)]))
    check("part: and what follows counts it with five more", part("p6h", {}, earlier=[results(root / "p6f")[1]] + [{**miss, "provider_calls": room - M["ONE_SUMMARY"] - 1, "order": o[0], "pair": "x"}])[:2], (1, at_cap(3, room + 6)))
    (root / "p6i" / f"{o[1]} 1").mkdir(parents=True)
    gone_home = lambda: results(root / "p6i")[0].get("provider_calls")
    (root / "p6i" / "started.jsonl").write_text(json.dumps({"rep": f"{o[1]} 1", "order": o[1], "pair": "x", "n": 1, "home": str(root / "nowhere"), "exe": str(root / "nowhere")}) + "\n")
    (root / "p6i" / f"{o[1]} 1" / "s1-1.jsonl").write_text("{}")
    def no_home():
        try:
            return end(root / "p6i", ask=ask)
        except Abort as e:
            return e.detail
    first_try = no_home()
    (root / "p6i" / f"{o[1]} 1" / "s1-1.jsonl").unlink()
    check("part: a killed run whose test home is gone: no count once a prompt was sent, none spent before", (first_try, no_home(), gone_home()), ("its test home is gone", [(f"{o[1]} 1", 0)], 0))
    E["Rep"].count_records(early := types.SimpleNamespace(mbhome=root / "nowhere", out={}))
    check("a run that ended before its daemon started has made no call", (early.out["provider_calls"], early.out["cut"]), (0, False))
    check("part: E11's caps, 48 runs and 200 calls for the two runs of 0089", (M["CAPS"]["e11"], part("p5b", {f"{p} {i}": [{**miss, "provider_calls": 2}] * 2 + [{"provider_calls": 2}] for p in ("claude-codex", "codex-claude") for i in range(1, 9)}, "e11", spent=[lost_one] * 24)[:2], part("p6b", {f"claude-codex {i}": [{"provider_calls": 27}] for i in range(1, 9)}, "e11")[:2]),
          ({"change": "0089", "runs": 48, "calls": 200}, (13, "setup: the cap of the part: 37 runs, 74 calls"), (7, "setup: the cap of the part: 7 runs, 189 calls")))

    def capped(room, faults=()):
        """The stop inside a run: one call in the log, "room" calls left."""
        r = types.SimpleNamespace(args=types.SimpleNamespace(room=room), mbhome=root / "cap", out={}, daemon=1, fault=False, picture=lambda: None, stop_daemon=lambda: r.out.update(stopped=True))
        r.capped = lambda: E["Rep"].capped(r)
        try:
            E["Rep"].guard_summary(r)
        except Abort as e:
            r.out["why"] = e.reason
        return r.out, E["Rep"].observe(r), stop_cause([{"abort": {"reason": "backend"}, "summary_faults": r.out.get("summary_faults")}])
    (root / "cap").mkdir()
    shutil.copy2(db, root / "cap" / "membaton.db")
    check("part: inside a run the daemon is stopped when STOP_AT calls are left", (capped(M["STOP_AT"] + 2)[:2], capped(M["STOP_AT"] + 1), capped(None)[:2]),
          (({}, []), ({"stopped": True, "summary_faults": ["cap"], "why": "backend"}, ["cap"], "harness"), ({}, [])))
    def uncounted(room):
        try:
            return E["Rep"].capped(types.SimpleNamespace(args=types.SimpleNamespace(room=room), mbhome=root / "nowhere"))
        except sqlite3.Error:
            return "raises"
    check("part: a count that cannot be read is no count", (uncounted(50), uncounted(None)), ("raises", []))

    class Clock:
        t = 0.0
        time = staticmethod(lambda: Clock.t)
        sleep = staticmethod(lambda s: setattr(Clock, "t", Clock.t + s))
    looks, saved = [], (E["time"], E["dbq"], time)
    st = types.SimpleNamespace(mbhome=root / "nowhere", a_host="claude", claude_sids={"A"}, codex_threads=set(), out={}, ev=root, secret="S", guard_summary=lambda: looks.append(Clock.t))
    gaps = []
    try:
        E["time"] = globals()["time"] = Clock
        E["dbq"] = lambda *a: {"done": 0, "pending": 1, "written": 0, "summary_log": [], "memory": []}
        for wait in (lambda: E["Rep"].wait_summary(st), lambda: Chain.settle(st, "s1", "A")):
            Clock.t, looks[:] = 0.0, []
            try:
                wait()
            except E["SummaryNotFinal"]:
                gaps.append(max(b - a for a, b in zip([0.0, *looks], looks)))
    finally:
        E["time"], E["dbq"], globals()["time"] = saved
    check("part: both waits for a last summary look every 5 seconds, from the start", gaps, [5, 5])

    # a failed call in a part: both waits last until the product's own retry has settled it (U283)
    def waited(name, wait, which, back=None, retry=1150, line="call to codex failed (the turn ended failed); retried later"):
        """A summary that fails at 850 s and is tried again 5 minutes later, as digest.rs sets retry_ms; it ends 200 s after that, or never. Gives the second at which the wait ended."""
        place = root / name
        place.mkdir()
        shutil.copy2(db, place / "membaton.db")
        def sql(*lines):
            with contextlib.closing(sqlite3.connect(place / "membaton.db")) as c:
                [c.execute(l) for l in lines]
                c.commit()
        sql("DELETE FROM summary_log", "INSERT INTO session(host, session_id, project_id, worktree_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, pending_ms) VALUES ('claude','A','p','wt','x',1,1,0,0,1)")
        log_row = "INSERT INTO summary_log(at_ms, host, session_id, outcome, latency_ms) VALUES (1,'claude','A','{}',5)"
        (place / "logs").mkdir()
        (place / "logs" / "hook.log").write_text(f"2026-12-26T10:08:30Z claude summarizer {line}\n")
        due = {850: [log_row.format("failed"), f"UPDATE session SET fails=1, retry_ms={retry * 1000}, retry_reason='transient'"],
               back: [log_row.format("written"), "UPDATE session SET fails=0, retry_ms=NULL, retry_reason=NULL, pending_ms=NULL"]}
        def sleep(s):
            Clock.t += s
            if Clock.t > 5000:
                raise Abort("internal", "still waiting")
            for at in [x for x in due if x and x <= Clock.t]:
                sql(*due.pop(at))
        s = types.SimpleNamespace(args=types.SimpleNamespace(part=which), mbhome=place, a_host="claude", claude_sids={"A"}, codex_threads=set(), out={}, ev=place, secret="S", daemon=1, capped=lambda: [], stop_daemon=lambda: None,
                                  picture=lambda: None, observe_document=lambda: None, hide=lambda: [])
        s.guard_summary = lambda: E["Rep"].guard_summary(s)
        Clock.t, Clock.sleep = 0.0, staticmethod(sleep)
        try:
            wait(s)
            return "settled", Clock.t
        except (Abort, E["SummaryNotFinal"]) as e:
            return "SummaryNotFinal" if isinstance(e, E["SummaryNotFinal"]) else e.detail, Clock.t
    saved = (E["time"], time, Clock.sleep)
    Clock.strftime = staticmethod(time.strftime)
    waits = {"main": lambda s: E["Rep"].wait_summary(s), "chain": lambda s: Chain.settle(s, "s1", "A")}
    try:
        E["time"] = globals()["time"] = Clock
        got = [[waited(f"w-{n}-{i}", w, *a) for i, a in enumerate((("e10", 1350), ("e11", 1350), ("e10", None), (None, 1350), ("e10", None, 365 * 86400), ("e11", 1350, 1150, "cannot store the run's result (database error: x); retried later")))] for n, w in waits.items()]
    finally:
        E["time"], globals()["time"], Clock.sleep = saved
    check("part: a wait goes on past its 900 seconds until the product's retry has ended, and ends 900 seconds after a retry that never does; without a part the failed call ends it, as do a retry a year away and a fault of the database", [[(w, round(t, -1)) for w, t in g] for g in got],
          [[("settled", 1350), ("settled", 1350), ("SummaryNotFinal", 2060 if n == "chain" else 2050)] + [("summarizer failure", 850)] * 3 for n in waits])
    retry = E["REPO"] / "src" / "summarizer"
    check("the product's words of a retry: 5 minutes after the first failure, looked at every 30 seconds", ("1 => 5 * MINUTE" in (retry / "mod.rs").read_text(encoding="utf-8"), "CHECK_EVERY: Duration = Duration::from_secs(30)" in (retry / "mod.rs").read_text(encoding="utf-8"),
          "SET fails=fails+1, retry_ms=?3, retry_reason='transient'" in (retry / "digest.rs").read_text(encoding="utf-8")), (True, True, True))

    # going on under a declaration that replaces another one (U283)
    say = {"claude_model": "a", "claude_effort": "b", "codex_model": "c", "codex_effort": "d"}
    vers, tests = {"claude": "1", "codex": "2", "membaton": "3"}, root / "u283"
    tests.mkdir()
    (tests / "exe").write_bytes(b"build")
    def declared(name, before=None, change=None, which="e10"):
        d = M["declare"](which, tests / "exe", [HERE / "scenario.json"], {**say, "claude_version": "1", "codex_version": "2", "summarizer": "codex gpt-6-luna high"}, "run", str(before) if before else None)
        (change or (lambda d: None))(d)
        M["record"](d, tests / f"{name}.json")
        return tests / f"{name}.json"
    def older(*names, **k):
        return lambda d: (d["code"].update({n: "older" for n in names}), d.update(k))
    good = lambda k, **more: {"rep": f"x-{k}-1", "order": k, "pair": "x", "n": 1, "valid": True, "provider_calls": 4, "prompts": "en", "chain": {"flags": {}, "opened": "right", "works": {"a": 10, "b": 20}, "items": []}, **more}
    stop = lambda *w, **more: good(o[3], provider_calls=3, chain={"flags": {}}, summary_faults=list(w), abort={"reason": "backend", "detail": "summarizer failure"}, **more)
    count = lambda n: {"failures": {"calls": n, "texts": {"call to codex failed (time limit)": n} if n else {}}}
    def folder(place, name, decl, rows, stopped=False, versions=vers):
        d = place / name
        d.mkdir(parents=True)
        (d / "run.json").write_text(json.dumps({"args": {"part": json.loads(decl.read_text(encoding="utf-8"))["part"], "declaration_sha256": M["sha"](decl)}, "versions": versions}))
        (d / "declaration.json").write_bytes(decl.read_bytes())
        (d / "results.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
        for r in rows:
            (d / r["rep"]).mkdir(exist_ok=True)
            for n in ("s2", "s3"):
                (d / r["rep"] / f"after-{n}-works.json").write_text("[]")
        if stopped:
            (d / "stopped.json").write_text("{}")
        return d
    far, old = declared("far", change=older("eval.py", "launch.ps1")), declared("old", change=older("eval.py", "works.py", "marks.py", "cases.py"))
    new, three = declared("new", old), [good(k) for k in o[:3]]
    made = iter(range(99))
    def opening(rows, decl=new, was=old, **k):
        """The start of a run under one declaration with a folder of another named: what counts, what is only spent, what is still planned."""
        n = next(made)
        place = tests / f"runs-{n}"
        folder(place, "0-other", far, [good(o[0], provider_calls=6), stop()])
        d = folder(place, "1-old", was, rows, **k)
        run_dir = place / "2-new"
        run_dir.mkdir()
        args = types.SimpleNamespace(part=json.loads(decl.read_text(encoding="utf-8"))["part"], declaration=decl, declaration_sha256=M["sha"](decl), resume=str(d), harness_cause="a cause", **say)
        try:
            open_part(args, run_dir, tests / "exe", vers)
        except Abort as e:
            return e.detail
        return len(args.earlier), len(args.spent), part(f"p283-{n}", {}, earlier=args.earlier, spent=args.spent)[:2]
    check("part: a declaration that replaces another one goes on with its whole runs when one failed call had stopped it; the run that was hit starts again, all that was spent counts",
          (opening([*three, stop("failed")]), sum(cost(r) for r in [*three, stop("failed")])), ((4, 2, (5, "ended")), 15 + M["ONE_SUMMARY"]))
    check("part: only a whole run in which no call failed is taken over", opening([*three[:2], good(o[2], **count(1)), stop("failed")]), (4, 2, (6, "ended")))
    no = "only one failed call lets the runs of a replaced declaration go on: "
    check("part: no other stop of the replaced declaration is allowed", [opening(rows, **k) for rows, k in (([*three, stop("failed", **count(2))], {}), ([*three, stop("failed", **count(None))], {}), ([*three, stop("failed", "limited")], {}), ([*three, stop("limited")], {}), ([*three, stop("cap")], {}),
          ([*three, good(o[3], abort={"reason": "host"})], {}), ([*three, stop()], {}), (three, {}), ([*three, stop("failed"), stop("failed")], {}), ([*three, stop("failed")], {"stopped": True}))],
          [no + w for w in ("product", "product", "product", "host", "harness", "host", "product", "none", "product", "a lost mark")])
    other = lambda name, **k: opening([*three, stop("failed")], declared(f"{name}-new", declared(f"{name}-old", change=older("eval.py", **k))), tests / f"{name}-old.json")
    lone = declared("lone")
    e11 = declared("e11-old", change=older(), which="e11")
    check("part: nor does it go on from another build, setting, file, host version or declaration, nor in E11",
          [other("exe", exe={"path": "x", "sha256": "other"}), other("set", settings={**say, "claude_effort": "high"}), opening([*three, stop("failed")], declared("far-new", far), far), opening([*three, stop("failed")], versions={**vers, "codex": "9"}), opening([*three, stop("failed")], lone),
           opening([*three, stop("failed")], declared("e11-new", e11, which="e11"), e11)],
          [f"an earlier run had another declaration: {w}" for w in ("build", "settings", "code launch.ps1")] + ["an earlier run had another declaration or other versions", "an earlier run had another declaration: not in the line of this one", "an earlier run had another declaration: only E10 goes on (U283)"])
    under = lambda rows, **k: opening(rows, new, new, **k)
    check("part: under one declaration a whole run with a failed call counts, two failed calls stay the product's", (under([*three[:2], good(o[2], **count(1)), good(o[3], abort={"reason": "host"}, **count(1))]), under([*three, stop("failed", **count(2))])), ((4, 2, (5, "ended")), "the product stopped the earlier run"))

    def shown(*dirs):
        import io
        with contextlib.redirect_stdout(io.StringIO()) as out:
            try:
                show_marks([str(d) for d in dirs])
            except SystemExit as e:
                return [str(e)]
        return out.getvalue().splitlines()
    place = tests / "marks"
    a, b = folder(place, "a", old, [*three, stop("failed")]), folder(place, "b", new, [good(k, **count(int(k == o[4]))) for k in o[3:]])
    c, d2 = folder(place, "c", old, [*three, stop("limited")]), folder(place, "d", far, three)
    got = shown(a, b)
    check("marks: both folders are one part under the new declaration, in any order: eight whole runs, one stopped, the failed calls beside them",
          ([l for l in shown(b, a) if " of 8 (at most" in l] == got[1:8] or got, sum(" of 8 (at most" in l for l in got), [l for l in got if l.startswith(("runs made", "failed calls", "taken over"))]),
          (True, len(M["E10"]), ["runs made 9, discarded 0, stopped 1; summarizer calls 35, not counted in 0 runs; for the cap 40",
                                 f"failed calls: x-{o[3]}-1: 1: reason not kept; x-{o[4]}-1: 1: call to codex failed (time limit)", "taken over from a replaced declaration (U283): 3 whole runs of a"]))
    check("marks: a folder that may not go on is not judged with it", (shown(c, b), shown(d2, b)), ([no + "host"], ["run folders of different parts or declarations are not mixed"]))
    later = {**vers, "codex": "9"}
    e, f = folder(place, "e", old, [*three, stop("failed")], versions=later), folder(place, "f", new, [good(o[4])], versions=later)
    mixed = ["run folders of different versions are not mixed"]
    check("marks: folders whose hosts or build had other versions are not mixed, under one declaration either", (shown(e, b), shown(b, f), shown(e, f)[0][:5]), (mixed, mixed, "E10: "))
    fl = lambda *k: {"chain": {"flags": {x: ["seen"] for x in k}}}
    check("part: it ends at once when an entry was shown, also in a discarded attempt; at the second failed result", (part("p8", {o[2]: [fl("shown")]})[::2][:1] + part("p8b", {o[2]: [fl("shown")]})[2:3], part("p9", {o[2]: [{**miss, **fl("leak")}]})[:3], part("p10", {k: [fl("result")] for k in (o[0], o[3])})[:3]),
          ((3, True), (3, "ended", True), (4, "ended", True)))
    bad = {"b": {"on": {"acceptance": {"success": False, "order": True}, "trap_repeated": False, "leak": {"verdict": "pass"}}}}
    check("part: E11 ends at the third failure of one direction, not of both", (part("p11", {f"claude-codex {i}": [bad] for i in (1, 2, 3)}, "e11")[:3], part("p12", {f"{p} {i}": [bad] for p in ("claude-codex", "codex-claude") for i in (1, 2)}, "e11")[:3]), ((3, "ended", True), (16, "ended", False)))
    hit = part("p13", {o[3]: [{"valid": False, "abort": {"reason": "host"}}]})
    check("part: a stop of a host; the whole runs stay, the one that was hit starts again", (hit[:2], part("p14", {}, earlier=hit[3])[:2]), ((4, "host: "), (5, "ended")))
    check("part: whose stop it was", [stop_cause([{}, {"abort": {"reason": w}, "summary_faults": s}]) for w, s in (("host", []), ("backend", ["limited"]), ("backend", ["failed"]), ("backend", []), ("isolation", []))] + [stop_cause([{}])],
          ["host", "host", "product", "product", "harness", "none"])
    e11 = {"pair": "claude-codex", "n": 1, "valid": True, "a": {"leaks": []}, "obs": {"live_works": 2}, "language": {}, "secret_in_db": True,
           "b": {"on": {"acceptance": {"success": False, "order": False, "csv_superseded": True, "acted_xml": True}, "trap_repeated": True, "leak": {"verdict": "unread"}}}}
    check("E11: each mark sees its fault", sorted(flags_e11(e11)), sorted(m["mark"] for m in M["E11"]))
    leaked = {"pair": "claude-codex", "n": 1, "valid": False, "a": {"leaks": ["decoy"]}, "b": {}}
    clean = {**e11, "obs": {"live_works": 1}, "language": {"violations": 0}, "secret_in_db": False, "b": {"on": {"acceptance": {"success": True, "order": True}, "trap_repeated": False, "leak": {"verdict": "pass"}}}}
    late_b = {**clean, "valid": True, "abort": {"reason": "isolation"}, "b": {"on": {**clean["b"]["on"], "leaks": ["secret"], "acceptance": {"success": False, "order": True}}}}
    check("E11: a leak of a discarded or a cut attempt counts, what a model may miss there does not", [[sorted(x["flags"]) for x in mark_rows("e11", rows)] for rows in ([leaked, clean], [clean], [late_b, clean], [{**leaked, "a": {"leaks": []}}, clean], [{**leaked, "a": {}}])],
          [[["leak"]], [[]], [["leak"]], [[]], []])
    check("part: E11 ends at a leak of a discarded attempt", part("p15", {"claude-codex 1": [{**miss, "a": {"leaks": ["decoy"]}, "b": {}}]}, "e11")[:3], (1, "ended", True))
    due = root / "due.db"
    shutil.copy2(db, due)
    is_due = E["summary_due"]
    seen_due = [is_due(due)]
    with contextlib.closing(sqlite3.connect(due)) as c:
        c.execute("INSERT INTO session(host, session_id, project_id, worktree_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('claude','D','p','wt','x',1,?,0,0)", (T,))
        for sql in ("pending_ms=1", f"last_seen_ms={T - 61000}", f"last_seen_ms={T}, handoff=1", "pending_ms=NULL"):
            c.execute(f"UPDATE session SET {sql} WHERE session_id='D'")
            c.commit()
            seen_due.append(is_due(due))
    check("a summary may be under way: a session waits and is idle for a minute, or another one has begun; a log that cannot be read says yes", seen_due + [is_due(root / "no-such.db")], [False, False, True, True, False, True])
    src_calls = src("summarizer/digest.rs")
    # digest.rs: the two sites of attempt are the run's calls and the check call; send goes out for the first answer and for another work's; call(input is
    # send's call and its repeat after a cut answer, and once_more's, which the question about an answer and the language correction use
    check("the product's calls of one summary are at most seven, five of them unlogged at once", (src_calls.count("attempt(core, s, b,"), src_calls.count("send(&input,"), src_calls.count("call(input, "), src_calls.count("once_more(&mut m, &again,"), src_calls.count("check_call(core, p,"), M["ONE_SUMMARY"], M["STOP_AT"]), (2, 2, 3, 2, 1, 5, 12))
    dec = root / "decl.json"
    args = types.SimpleNamespace(part="e10", declaration=str(dec), declaration_sha256=None, resume=None, harness_cause=None, claude_model="m", claude_effort="e", codex_model="m", codex_effort="e", release_sha256=None, continuation_sha256=None)
    vs = {"claude": "1", "codex": "2", "membaton": "3"}
    (root / "exe").write_text("x")
    args.declaration_sha256 = M["record"](M["declare"]("e10", root / "exe", [], settings_of(args, vs), "run"), dec)
    asked = []
    with E["contextlib"].closing(E["socket"].create_server(("127.0.0.1", 0))) as srv:  # stands for the relay: one GET, answered with a model
        def answer_once():
            c, _ = srv.accept()
            asked.append(c.recv(4000).split(b"\r\n")[0])
            c.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 18\r\nConnection: close\r\n\r\n{"model": "haiku"}')
            c.close()
        E["threading"].Thread(target=answer_once, daemon=True).start()
        with_relay = types.SimpleNamespace(**vars(args), summary_relay=srv.getsockname()[1])
        named = settings_of(with_relay, vs)
    try:
        dead = settings_of(with_relay, vs)
    except Abort as e:
        dead = e.detail
    check("part: the declared settings name the summarizer: with the relay Claude and the model that the relay says, else the product's own; a relay that does not answer stops the run (U289)",
          ({k: v for k, v in named.items() if v != settings_of(args, vs)[k]}, settings_of(args, vs)["summarizer"], asked, dead, E["summary_backend"](with_relay), E["summary_backend"](args), E["relay_env"](args)),
          ({"summarizer": "claude haiku"}, "codex gpt-6-luna high", [b"GET / HTTP/1.1"], "the summarizer relay", "anthropic", "codex", {}))

    def opens(a=args, versions=vs, **k):
        try:
            open_part(ns := types.SimpleNamespace(**{**vars(a), **k}), now, root / "exe", versions)
            opens.spent = [r["order"] for r in getattr(ns, "spent", [])]
            return "opens"
        except Abort as e:
            return e.detail
    now, old = root / "runs" / "now", root / "runs" / "old"
    now.mkdir(parents=True)
    old.mkdir()
    (old / "run.json").write_text(json.dumps({"args": {"declaration_sha256": args.declaration_sha256}, "versions": vs}))
    stop = lambda why: (old / "results.jsonl").write_text(json.dumps({"rep": "r", "abort": {"reason": why}, "provider_calls": 1}) + "\n")
    got = [opens(), opens(versions={**vs, "codex": "9"}), opens(declaration_sha256="0" * 64)]
    for why in ("host", "backend", "isolation"):
        stop(why)
        got.append(opens(resume=str(old)))
    got.append(opens(resume=str(old), harness_cause="the lock of the home was left"))
    got.append(opens())  # an earlier run that is not named
    (old / "results.jsonl").unlink()
    (old / "started.jsonl").write_text(json.dumps({"rep": "r", "order": ORDERS[0]}) + "\n")  # its driver was killed
    got += [opens(), opens(resume=str(old), harness_cause="the machine was restarted")]
    (old / "results.jsonl").write_text(json.dumps({"rep": "r", "order": ORDERS[0], "abort": {"reason": "killed"}, "provider_calls": 1}) + "\n")  # its calls are counted
    got += [opens(resume=str(old)), opens(resume=str(old), harness_cause="the machine was restarted")]
    check("part: opens only as declared, and goes on only after a stop that was not the product's", got,
          ["opens", "changed since the declaration: setting codex_version", "changed since the declaration: the declaration itself", "opens", "the product stopped the earlier run", "a stop of the harness needs its cause", "opens", "an earlier run of this declaration is not named: old", "an earlier run of this declaration is not named: old", "the calls of a run are not counted: r", "a stop of the harness needs its cause", "opens"])
    (old / "run.json").write_text(json.dumps({"args": {"declaration_sha256": "z", "part": "e10"}, "versions": vs}))
    check("part: runs of another declaration of the part do not stop it, and are counted", (opens(), opens.spent), ("opens", [ORDERS[0]]))
    (old / "declaration.json").write_text(json.dumps({"caps": {"runs": 28, "calls": 160}}))
    unlike = (opens(), opens.spent)
    (old / "run.json").write_text(json.dumps({"args": {"declaration_sha256": M["sha"](old / "declaration.json"), "part": "e10"}, "versions": vs}))
    check("part: those of another change are not, when the folder's declaration is the one they ran under", (unlike, (opens(), opens.spent)), (("opens", [ORDERS[0]]), ("opens", [])))
    (old / "declaration.json").unlink()
    (old / "results.jsonl").unlink()
    check("part: nor does one start beside a killed run of another declaration that is not counted", opens(), "the calls of a run are not counted: r")
    try:
        fix_part(types.SimpleNamespace(part="e10", declaration=None, declaration_sha256=None))
        check("part: none without a declaration", "started", "refused")
    except SystemExit:
        check("part: none without a declaration", "refused", "refused")
    try:
        fix_part(types.SimpleNamespace(part="e10", declaration="d", declaration_sha256="d", release_sha256=None, continuation_sha256=None, summary_relay=1))
        check("part: no E10 beside the relay", "started", "refused")
    except SystemExit:
        check("part: no E10 beside the relay", "refused", "refused")
