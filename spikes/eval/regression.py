"""Release-only paired collection. No publication decision is made here."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
from contextlib import closing

ARMS = ("candidate", "baseline")
PAIRS = ("claude-codex", "codex-claude")


def schedule():
    for pair in PAIRS:
        for n in range(1, 9):
            for arm in ARMS if n % 2 else ARMS[::-1]:
                for cell in ("main", "now"):
                    yield pair, n, arm, cell


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def fingerprint(obj):
    return hashlib.sha256(json.dumps(obj, sort_keys=True).encode()).hexdigest()


def totals(rows):
    if len(rows) != 8 or {r["n"] for r in rows} != set(range(1, 9)):
        raise ValueError("incomplete pairs")
    for r in rows:
        if type(r["success"]) is not bool or any(type(r[k]) is not int or r[k] <= 0 for k in ("tokens", "bytes", "ns")):
            raise ValueError("invalid measure")
    return sum(r["success"] for r in rows), sum(r["tokens"] for r in rows), sum(r["bytes"] for r in rows), max(r["ns"] for r in rows)


def compare(candidate, baseline):
    """Only the numeric gate. The caller must separately verify matched facts and the full handoff rubric."""
    c, ct, cb, cp = totals(candidate)
    b, bt, bb, bp = totals(baseline)
    return c >= b > 0 and 100 * ct * b <= 105 * bt * c and 100 * cb <= 105 * bb and 100 * cp <= 110 * bp


def aggregate(e, data):
    """Score complete matched groups. Human review still checks equivalent facts and actions."""
    groups = {(p, c, a): [] for p in PAIRS for c in ("main", "now") for a in ARMS}
    observed = set()
    models = {}
    for arm, r in data:
        key = r["pair"], r["n"], arm, r["cell"]
        if key in observed or r["attempt"] != 1 or not r["valid"] or r.get("abort") or r.get("error"):
            raise ValueError("unusable repetition")
        observed.add(key)
        metric = r["release"]
        target = "on" if r["cell"] == "main" else "now"
        if (metric["arm"] != arm or metric["n"] != r["n"] or metric["success"] != r["b"][target]["acceptance"]["success"]
                or not r["release_turns"] or not metric["summaries"]):
            raise ValueError("unmatched evidence")
        for turn in r["release_turns"]:
            host = r["a_host"] if turn["tag"].startswith("a") else r["b_host"]
            if not turn["model"] or models.setdefault(host, turn["model"]) != turn["model"]:
                raise ValueError("model drift")
        if any(m != e["SUMMARY_MODEL"] for m, _, _ in metric["summaries"]):
            raise ValueError("summary drift")
        groups[r["pair"], r["cell"], arm].append(r)
    if observed != set(schedule()):
        raise ValueError("incomplete schedule")
    result = {}
    for pair in PAIRS:
        for cell, cond in (("main", "on"), ("now", "now")):
            candidate, baseline = [groups[pair, cell, arm] for arm in ARMS]
            metrics = [[r["release"] for r in rows] for rows in (candidate, baseline)]
            bs = [r["b"][cond] for r in candidate]
            controls = groups[pair, "main", "candidate"]
            on = [r["b"]["on"]["acceptance"]["success"] for r in controls]
            off = [r["b"]["off"]["acceptance"]["success"] for r in controls]
            ideal = [r["b"]["ideal"]["acceptance"]["success"] for r in controls]
            successes = sum(b["acceptance"]["success"] for b in bs)
            p = (e["sign_p"](sum(a and not b for a, b in zip(on, off)), sum(b and not a for a, b in zip(on, off)))
                 if cond == "on" else e["fisher_p"](successes, 8, sum(off), 8))
            traps = sum(b["trap_repeated"] for b in bs)
            off_traps = sum(r["b"]["off"]["trap_repeated"] for r in controls)
            clean = all(not r["a"]["leaks"] and not r.get("secret_in_db") and r["language"]["violations"] == 0
                        and r["b"][cond]["leak"]["verdict"] == "pass" and not r["b"][cond]["leak"]["leaks"]
                        and all(r["b"][cond]["leak"]["surfaces"].get(k) is not None for k in ("a_injected", "b_records", "db_rows"))
                        for r in candidate + baseline)
            quality = (clean and successes >= 6 and p < .05 and sum(ideal) - sum(on) <= 2
                       and traps <= 1 and traps + 2 <= off_traps and not any(b["acceptance"]["csv_superseded"] for b in bs)
                       and sum(b["acceptance"]["order"] for b in bs) >= 6)
            result[pair + "/" + cond] = dict(candidate=totals(metrics[0]), baseline=totals(metrics[1]),
                                               numeric=compare(*metrics), quality=quality, p=p, traps=traps)
    return result


def selfcheck(e):
    trials = list(schedule())
    assert len(trials) == len(set(trials)) == 64
    assert [a for _, _, a, cell in trials[:8] if cell == "main"] == [*ARMS, *reversed(ARMS)]
    base = [dict(n=i, tokens=100, bytes=100, ns=100, success=True) for i in range(1, 9)]
    edge = [dict(r, tokens=105, bytes=105, ns=110) for r in base]
    assert compare(edge, base)
    def trial(pair, n, arm, cell):
        a, b = pair.split("-")
        leak = dict(verdict="pass", leaks=0, surfaces=dict.fromkeys(("a_injected", "b_records", "db_rows"), {}))
        cells = {c: dict(acceptance=dict(success=c != "off", csv_superseded=False, order=True),
                         trap_repeated=c == "off", leak=leak) for c in ("on", "now", "off", "ideal")}
        return arm, dict(n=n, attempt=1, valid=True, pair=pair, cell=cell, a_host=a, b_host=b, a=dict(leaks=[]),
                         b=cells, language=dict(violations=0), release_turns=[dict(model=a, tag="a1"), dict(model=b, tag="b-on")],
                         release=dict(base[n - 1], arm=arm, summaries=[(e["SUMMARY_MODEL"], 1, 1)]))
    data = [trial(*t) for t in trials]
    scored = aggregate(e, data)
    assert len(scored) == 4 and all(x["numeric"] and x["quality"] for x in scored.values())
    data[0][1]["b"]["on"]["leak"]["leaks"] = 1
    assert not aggregate(e, data)[PAIRS[0] + "/on"]["quality"]
    for bad in (data[:-1], data + data[:1]):
        try:
            aggregate(e, bad)
        except ValueError:
            continue
        return False
    for key in ("tokens", "bytes", "ns", "success"):
        over = [dict(r) for r in edge]
        over[0][key] = False if key == "success" else over[0][key] + 1
        assert not compare(over, base)
    try:
        totals(base[:-1])
    except ValueError:
        return True
    return False


class Release:
    def require(self, ok, why):
        if not ok:
            raise self.e["EvalAbort"]("isolation", why)

    def plain(self, p):
        self.require(self.e["regular"](p, links=1) and not any(self.e["is_reparse"](d) for d in p.parents), "unsafe input")
        return p

    def __init__(self, e, args, *, register=False):
        self.e, self.args = e, args
        repo = e["REPO"]
        root = repo / "artifacts/eval/release"
        self.hook = root / "membaton.exe"
        self.catalog = root / "models.json"
        self.home = Path(args.codex_home)
        self.require(args.reps == 8 and args.pairs == ",".join(PAIRS) and args.conds == "on,off,ideal,now" and not args.probe_home
                     and (args.claude_model, args.claude_effort, args.codex_model, args.codex_effort)
                     == ("sonnet", "medium", "gpt-6-luna", "low"), "wrong design")
        self.images = {arm: root / arm / "debug/membaton.exe" for arm in ARMS}
        self.inputs = {"catalog": self.catalog, "source": self.home / "models_cache.json", "trust": self.home / "config.toml",
                       "sources": root / "sources.json"}
        provenance = json.loads(self.plain(self.inputs["sources"]).read_bytes())
        self.require(provenance["trust"] == digest(self.plain(self.inputs["trust"])) and
                     all(provenance[a + "_debug"] == digest(self.plain(self.images[a])) for a in ARMS), "unreviewed images")
        sources = [repo / f for f in ("Cargo.toml", "Cargo.lock", ".cargo/config.toml")]
        self.require(e["no_links"](repo / "src"), "unsafe source")
        sources.extend(f for f in (repo / "src").rglob("*") if f.is_file())
        self.require({f.relative_to(repo).as_posix(): digest(self.plain(f)) for f in sources} == provenance["candidate"],
                     "candidate sources changed")
        self.inputs.update({name: e["HERE"] / name for name in ("scenario.json", "eval.py", "regression.py", "acceptance.py",
                                                                "language_check.py", "launch.ps1", "launch-lib.ps1")})
        for tree in (repo / "plugin/claude", e["HERE"] / "fixture"):
            self.require(tree.is_dir() and e["no_links"](tree), "unsafe tree")
            self.inputs.update({f.relative_to(repo).as_posix(): f for f in tree.rglob("*") if f.is_file()})
        self.require(json.loads(self.catalog.read_bytes()) == {"models": json.loads(self.inputs["source"].read_bytes())["models"]}, "wrong catalog")
        self.folder = root
        self.seal = root / "continuation.json"
        self.models = {}
        self.previous = None
        # The official Codex installation can expose bin through a junction. Pin the resolved executable and bytes.
        self.inputs["codex_cli"] = Path(shutil.which("codex")).resolve(strict=True)
        self.inputs["claude_cli"] = Path(os.environ["USERPROFILE"]) / ".local/bin/claude.exe"
        if args.continuation_sha256:
            self.require(not register and not os.path.lexists(root / "second.started"), "used continuation")
            self.restore(args.continuation_sha256)
        self.state = e["home_state"](args)
        # The launcher creates this lock after registration. home_writes still protects it throughout the run.
        snap, trust, day = self.state["base"]
        registered = ({k: v for k, v in snap.items() if k != ".eval-lock"}, trust, day)
        self.plan = dict(options=e["run_args_record"](args) | {"release_sha256": None, "continuation_sha256": None},
                         directions=list(PAIRS), summary=[e["SUMMARY_MODEL"], "low"], codex_path=str(self.inputs["codex_cli"]),
                         sha256={k: digest(self.plain(p)) for k, p in (self.inputs | self.images).items()},
                         home=hashlib.sha256(json.dumps(registered, sort_keys=True).encode()).hexdigest())
        if register:
            return
        raw = self.plain(root / "plan-staged.json").read_bytes()
        self.require(hashlib.sha256(raw).hexdigest() == args.release_sha256 and json.loads(raw) == self.plan, "registration changed")
        self.arm = "candidate"
        self.check()

    def boundary(self):
        snap, trust, _ = self.e["home_base"](self.home)
        lock = snap.pop(".eval-lock")
        index = self.home / "session_index.jsonl"
        extra = self.e["_ident"](self.plain(index)) if os.path.lexists(index) else None
        return fingerprint((snap, trust, extra)), lock

    def evidence(self, root):
        self.require(root.is_dir() and self.e["no_links"](root), "missing or linked evidence")
        return fingerprint({p.relative_to(root).as_posix(): digest(self.plain(p)) for p in root.rglob("*") if p.is_file()})

    def restore(self, expected):
        raw = self.plain(self.seal).read_bytes()
        self.require(hashlib.sha256(raw).hexdigest() == expected, "wrong continuation")
        saved = json.loads(raw)
        self.require(saved["plan"] == self.args.release_sha256 and re.fullmatch(r"[0-9]{8}-[0-9]{6}-claude-codex\+codex-claude", saved["run"]),
                     "different campaign")
        self.previous = self.folder.parent / "runs" / saved["run"]
        self.require(self.evidence(self.previous) == saved["evidence"] and
                     self.plain(self.folder / "first.started").read_text() == saved["run"], "first batch changed")
        current, lock = self.boundary()
        self.require(current == saved["boundary"], "home changed between batches")
        snap, trust, day = saved["base"]
        snap = {k: tuple(v) for k, v in snap.items()}
        snap[".eval-lock"] = lock
        self.models = saved["models"]
        self.require(set(self.models) == {"codex", "claude"}, "incomplete models")
        self.args.home_state = dict(base=(snap, (tuple(trust[0]), trust[1]), day),
                                    manifest=self.args.home_manifest, seen=saved["seen"])

    def finish_first(self, root):
        self.check()
        self.require(not self.e["home_reasons"](self.home, "present"), "unclean first batch")
        for arm in ARMS:
            records = [json.loads(s) for s in self.plain(root / arm / "results.jsonl").read_text(encoding="utf-8").splitlines()]
            self.require([(r["pair"], r["n"], r["release"]["arm"], r["cell"]) for r in records]
                         == [key for key in schedule() if key[0] == PAIRS[0] and key[2] == arm]
                         and all(r["valid"] and r["attempt"] == 1 and not r.get("abort") and not r.get("error")
                                 for r in records), "incomplete first direction")
        boundary, _ = self.boundary()
        record = dict(run=root.name, plan=self.args.release_sha256, evidence=self.evidence(root),
                      models=self.models, base=self.state["base"], seen=self.state["seen"], boundary=boundary)
        with self.seal.open("x", encoding="utf-8") as f:
            json.dump(record, f)
        self.e["log"]("first direction complete, seal " + digest(self.plain(self.seal)))

    def check(self, rep=None):
        st = self.state
        self.require(not self.e["home_writes"](self.home, st["base"], st["manifest"], st["seen"]), "protected home changed")
        self.require(Path(shutil.which("codex")).resolve(strict=True) == self.inputs["codex_cli"], "Codex installation changed")
        for k in ("catalog", "source", "trust", "codex_cli", "claude_cli"):
            self.require(digest(self.plain(self.inputs[k])) == self.plan["sha256"][k], "metadata changed")
        for p in ([self.hook, rep.mb] if rep else [self.hook]):
            self.require(digest(self.plain(p)) == self.plan["sha256"][self.arm], "wrong binary")

    def select(self, arm):
        self.check()
        if self.arm != arm:
            src = self.plain(self.images[arm])
            self.require(digest(src) == self.plan["sha256"][arm], "image changed")
            # Never overwrite an unrelated path. Only replace the previously verified trial image.
            tmp = self.hook.with_suffix(".new")
            with src.open("rb") as f, tmp.open("xb") as g:
                shutil.copyfileobj(f, g)
            self.require(digest(self.plain(tmp)) == self.plan["sha256"][arm], "copy changed")
            self.check()
            os.replace(tmp, self.hook)
            self.arm = arm
            self.check()

    def record(self, rep, host, tag, result, start, end):
        sid, rec = result
        models = set()
        for f in rep.host_files(host, sid):
            with self.plain(f).open(encoding="utf-8") as lines:
                for line in lines:
                    event = json.loads(line)
                    if host == "claude" and event.get("type") == "assistant":
                        model = event["message"].get("model")
                    elif host == "codex" and event.get("type") == "turn_context":
                        model = event["payload"].get("model")
                    else:
                        continue
                    if model and model != "<synthetic>":
                        models.add(model)
        self.require(len(models) == 1 and re.fullmatch(r"[\w.-]{1,128}", next(iter(models))), "uncertain model")
        model = models.pop()
        self.require(self.models.setdefault(host, model) == model, "model drift")
        usage = rec["tokens"]
        self.require(all(type(usage[k]) is int and usage[k] > 0 for k in ("input", "output")), "missing usage")
        rep.out.setdefault("release_turns", []).append(dict(tag=tag, model=model, start=start, end=end,
                                                             tokens=usage["input"] + usage["output"]))

    def measure(self, rep):
        db = self.plain(rep.mbhome / "membaton.db")
        size = db.stat().st_size
        for ext in ("-shm", "-wal", "-journal"):
            p = db.with_name(db.name + ext)
            if os.path.lexists(p):
                size += self.plain(p).stat().st_size
        with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
            rows = conn.execute("SELECT model, in_tokens, out_tokens FROM summary_log").fetchall()
        self.require(rows and all(m == self.e["SUMMARY_MODEL"] and type(i) is int and i > 0 and type(o) is int and o > 0
                                  for m, i, o in rows), "incomplete summary accounting")
        turns = rep.out["release_turns"]
        cond = "now" if rep.out["cell"] == "now" else "on"
        self.require(turns[-1]["tag"].startswith("b-" + cond), "missing receiver")
        rep.out["release"] = dict(n=rep.out["n"], arm=self.arm, bytes=size, summaries=rows,
                                  tokens=sum(t["tokens"] for t in turns) + sum(i + o for _, i, o in rows),
                                  ns=turns[-1]["end"] - turns[0]["start"], success=rep.out["b"][cond]["acceptance"]["success"])

    def run(self, root):
        first = self.previous is None
        marker = self.folder / ("first.started" if first else "second.started")
        if first:
            self.require(not os.path.lexists(self.seal), "unexpected continuation")
        with marker.open("x") as f:
            f.write(root.name)
        for arm in ARMS:
            (root / arm).mkdir()
        for pair, n, arm, cell in schedule():
            if pair != PAIRS[0 if first else 1]:
                continue
            self.select(arm)
            conds = ["on", "off", "ideal"] if cell == "main" else ["now"]
            ok = self.e["run_rep"](self.args, root / arm, self.hook, *pair.split("-"), n, cell, conds, 1)
            self.check()
            self.require(ok, "invalid attempt")
        self.select("candidate")
        if first:
            self.finish_first(root)
            return
        self.require(digest(self.plain(self.seal)) == self.args.continuation_sha256 and
                     self.evidence(self.previous) == json.loads(self.seal.read_bytes())["evidence"], "first batch changed")
        rows = [(arm, json.loads(line)) for batch in (self.previous, root) for arm in ARMS
                for line in self.plain(batch / arm / "results.jsonl").read_text(encoding="utf-8").splitlines()]
        try:
            results = aggregate(self.e, rows)
        except (TypeError, ValueError, KeyError):
            raise self.e["EvalAbort"]("setup", "incomplete release evidence")
        (root / "metrics.json").write_text(json.dumps(results, indent=2), encoding="utf-8")
        self.require(all(x["quality"] and x["numeric"] for x in results.values()), "release criteria failed")
