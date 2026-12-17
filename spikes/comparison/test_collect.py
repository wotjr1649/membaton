"""Synthetic checks for the pilot evidence collector (P8k).

Invented values only, in a throwaway folder. No host, model, network or database; file contents are never read.
"""
import builtins
import json
import os
import tempfile
import unittest
from copy import deepcopy
from unittest import mock

from spikes.comparison import collect as C
from spikes.comparison import plan as P
from spikes.comparison.test_plan import FINAL, PILOT, good, make_row

SECRET = "zz-private-marker"
NATIVE = {"claude": ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens"),
          "codex": ("input_tokens", "cached_input_tokens", "output_tokens")}
ASSESSED = ("answer_key", "facts", "correct", "irrelevant", "restatements", "repeats", "leaks", "revived", "lost",
            "owner_input", "scripted")
META = ("plan", "controls", "execution", "store", "session", "position", "arm", "isolated", "cleaned", "elapsed",
        "memory_latency", "written", "retries", "gap")


def usage_for(host, n):
    """Split n tokens over native counters; the checks read only the sums."""
    a, b = n // 2, n // 4
    return ({"input_tokens": a, "cache_read_input_tokens": b, "cache_creation_input_tokens": 0,
             "output_tokens": n - a - b} if host == "claude" else
            {"input_tokens": a, "cached_input_tokens": b, "output_tokens": n - a})


def mklink(target, link):
    """A directory link: a symlink, else a Windows junction (also a reparse point). False when neither works."""
    try:
        os.symlink(target, link, target_is_directory=True)
        return True
    except (OSError, NotImplementedError):
        pass
    try:
        import _winapi
        _winapi.CreateJunction(target, link)
        return True
    except (ImportError, OSError, AttributeError):
        return False


def unlink(link):
    try:
        os.rmdir(link)
    except OSError:
        os.unlink(link)


def idx(receiver, source=None, cross=None):
    """First pilot trial whose route receives on this host."""
    for i, t in enumerate(PILOT["trials"]):
        a, b = t["cell"].split("/")[0].split("-")
        if b == receiver and (source is None or a == source):
            return i


def write(path, size):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(b"x" * size)


class Case:
    """One trial's inputs derived from the plan test's row factory, plus a fresh store and protected tree."""

    def __init__(self, tmp, plan=PILOT, i=0, host=None):
        self.plan, self.t, self.row = plan, plan["trials"][i], make_row(plan, i, plan["trials"][i])
        # route "a-b": setup ran on the source host a, the rest on the receiving host b (host overrides b)
        source, receiver = self.t["cell"].split("/")[0].split("-")
        self.source, self.host = source, host or receiver
        self.root = tmp
        self.store = os.path.join(tmp, f"store{i}")
        self.prot = os.path.join(tmp, f"prot{i}")
        write(os.path.join(self.store, "a.db"), self.row["storage"] - 7)
        write(os.path.join(self.store, "idx", "a.db-wal"), 7)
        write(os.path.join(self.prot, "auth", "k"), 5)
        os.makedirs(os.path.join(self.prot, "empty"), exist_ok=True)
        self.before = C.snapshot(tmp, [self.prot])
        r = self.row
        self.args = dict(
            assessed={k: deepcopy(r[k]) for k in ASSESSED},
            calls=[{"id": f"call-{p}", "part": p, "host": self.of(p), "usage": usage_for(self.of(p), v)}
                   for p, v in r["token_parts"].items() if p != "retry"],
            expected={f"call-{p}": (p, self.of(p)) for p in r["token_parts"] if p != "retry"}, absent=("retry",),
            meta={k: deepcopy(r[k]) for k in META if k in r}, search=[], root=tmp, stores=[self.store],
            protected=[self.prot], before=self.before)

    def of(self, part):
        return self.source if part == "setup" else self.host

    def run(self, **change):
        a = {**deepcopy({k: v for k, v in self.args.items() if k != "before"}), "before": self.before}
        for k, v in change.items():
            if isinstance(v, dict) and k in ("assessed", "meta") and v.get("_update"):
                a[k] = {**a[k], **{x: y for x, y in v.items() if x != "_update"}}
            else:
                a[k] = v
        return C.collect(self.plan, self.t["trial"], **a)


class Base(unittest.TestCase):
    def setUp(self):
        self._d = tempfile.TemporaryDirectory()
        self.tmp = os.path.realpath(self._d.name)
        self.addCleanup(self._d.cleanup)

    def case(self, *a, **k):
        return Case(self.tmp, *a, **k)

    def stops(self, res):
        return set(res["stop"])

    def clean(self, res):
        self.assertEqual(res["stop"], [], res)
        self.assertIsNotNone(res["row"])


class RowShape(Base):
    def test_row_equals_the_checker_factory_row(self):
        for plan, i in ((PILOT, 0), (PILOT, 1), (PILOT, 38), (PILOT, 39)):  # last two are gap trials
            c = Case(os.path.join(self.tmp, f"{i}"), plan, i)
            res = c.run()
            self.clean(res)
            want = deepcopy(c.row)
            self.assertEqual(res["row"]["protected"]["before"], res["row"]["protected"]["after"])
            want["protected"] = res["row"]["protected"]
            self.assertEqual(res["row"], want)
            self.assertEqual(json.dumps(res["row"], sort_keys=True), json.dumps(want, sort_keys=True))
            self.assertEqual(P.evaluate(plan, [res["row"]])["issues"], [])

    def test_gap_row_carries_run_only_gap_metadata(self):
        c = self.case(i=38)
        self.assertIn("gap", c.row)
        self.clean(c.run())
        bad = c.args["meta"]["gap"] | {"wait_ms": 10}
        self.assertIn("gap:wait", self.stops(c.run(meta={"gap": bad, "_update": True})))

    def test_no_file_content_is_read(self):
        c = self.case()
        with mock.patch.object(builtins, "open", side_effect=AssertionError("read")):
            self.clean(c.run())


class Usage(Base):
    def task(self, c):
        return c.args["calls"][3]  # setup, retrieval, memory, task

    def test_claude_counts_input_cache_reads_cache_creation_and_output(self):
        c = self.case(i=idx("claude"))
        self.task(c)["usage"] = {"input_tokens": 1, "cache_read_input_tokens": 20,
                                 "cache_creation_input_tokens": 300, "output_tokens": 4000}
        res = c.run()
        self.assertEqual(res["row"]["token_parts"]["task"], 4321)
        self.assertEqual(res["row"]["tokens"], sum(res["row"]["token_parts"].values()))

    def test_codex_counts_input_and_output_once(self):
        c = self.case(i=idx("codex"))
        self.task(c)["usage"] = {"input_tokens": 1000, "cached_input_tokens": 900, "output_tokens": 50}
        self.assertEqual(c.run()["row"]["token_parts"]["task"], 1050)
        self.task(c)["usage"] = {"input_tokens": 1000, "output_tokens": 50}  # cached counter is optional
        self.assertEqual(c.run()["row"]["token_parts"]["task"], 1050)
        self.task(c)["usage"] = {"input_tokens": 10, "cached_input_tokens": 11, "output_tokens": 5}
        self.assertEqual(c.run()["stop"], ["usage:format"])

    def test_counter_format_must_match_the_host(self):
        c = self.case(i=idx("codex"))
        self.task(c)["usage"] = usage_for("claude", 10)
        self.assertEqual(c.run()["stop"], ["usage:format"])
        c = self.case(i=idx("claude"))
        self.task(c)["usage"] = usage_for("codex", 10)
        self.assertEqual(c.run()["stop"], ["usage:format"])  # codex-only counter on a claude call

    def test_partial_counter_slices_are_not_zero(self):
        c = self.case(i=idx("claude"))
        for drop in NATIVE["claude"]:
            self.task(c)["usage"] = {k: v for k, v in usage_for("claude", 10).items() if k != drop}
            self.assertEqual(c.run()["stop"], ["usage:unavailable"], drop)
        c = self.case(i=idx("codex"))
        for drop in ("input_tokens", "output_tokens"):
            self.task(c)["usage"] = {k: v for k, v in usage_for("codex", 10).items() if k != drop}
            self.assertEqual(c.run()["stop"], ["usage:unavailable"], drop)

    def test_proven_zero_is_distinct_from_unavailable(self):
        c = self.case(i=idx("claude", "claude"))
        c.args["calls"][1]["usage"] = {k: 0 for k in NATIVE["claude"]}
        self.assertEqual(c.run()["row"]["token_parts"]["retrieval"], 0)
        for bad in (None, {}, {**usage_for("claude", 10), "output_tokens": None}):
            c.args["calls"][1]["usage"] = bad
            res = c.run()
            self.assertEqual(res["stop"], ["usage:unavailable"])
            self.assertIsNone(res["row"])
        del c.args["calls"][1]["usage"]
        self.assertEqual(c.run()["stop"], ["usage:record"])

    def test_wrong_native_values_stop(self):
        c = self.case()
        for bad in (True, -1, 1.0, "5", float("inf")):
            self.task(c)["usage"] = {**usage_for(c.host, 10), "output_tokens": bad}
            self.assertEqual(c.run()["stop"], ["usage:format"], bad)

    def test_identity_coverage(self):
        c = self.case()
        n = c.args["calls"]
        res = c.run(calls=n + [deepcopy(n[0])])
        self.assertEqual(res["stop"], ["usage:duplicate"])
        self.assertEqual(c.run(calls=n[1:])["stop"], ["usage:missing"])
        self.assertEqual(c.run(calls=n + [{**n[0], "id": "call-extra"}])["stop"], ["usage:extra"])
        self.assertEqual(c.run(calls=[{**n[0], "part": "memory"}] + n[1:])["stop"], ["usage:part"])
        other = "codex" if n[0]["host"] == "claude" else "claude"
        self.assertEqual(c.run(calls=[{**n[0], "host": other}] + n[1:])["stop"], ["usage:host"])
        self.assertEqual(c.run(calls="x")["stop"], ["usage:record"])
        self.assertEqual(c.run(calls=n + [{**n[0], "id": ["unhashable"]}])["stop"], ["usage:extra"])

    def test_every_part_is_covered_or_declared_absent(self):
        c = self.case()
        self.assertEqual(c.run(absent=())["stop"], ["usage:part-unplanned"])
        self.assertEqual(c.run(absent=("retry", "task"))["stop"], ["usage:part-conflict"])
        self.assertEqual(c.run(absent=("retry", "bogus"))["stop"], ["usage:part-conflict"])

    def test_background_memory_and_retries_are_charged_once(self):
        c = self.case(i=idx("claude"))
        c.args["meta"]["retries"] = 1
        extra = [{"id": "call-r1", "part": "retry", "host": "claude", "usage": usage_for("claude", 40)},
                 {"id": "call-m2", "part": "memory", "host": "codex", "usage": usage_for("codex", 9)}]  # either host
        res = c.run(calls=c.args["calls"] + extra, expected={**c.args["expected"], "call-r1": ("retry", "claude"),
                                                             "call-m2": ("memory", "codex")}, absent=())
        self.assertEqual(res["row"]["token_parts"]["retry"], 40)
        self.assertEqual(res["row"]["token_parts"]["memory"], 5 + 9)
        self.assertNotIn("retry-tokens", res["stop"])
        self.assertEqual(c.run(meta={"retries": 1, "_update": True})["stop"], ["retry-tokens"])  # a retry costs tokens


class Receiver(Base):
    def test_every_pilot_route_uses_its_own_receiver_for_the_task(self):
        for i, t in enumerate(PILOT["trials"][:8]):
            c = self.case(i=i)
            a, b = t["cell"].split("/")[0].split("-")
            self.assertEqual([x["host"] for x in c.args["calls"]], [a, b, b, b])
            self.clean(c.run())
        cross = Case(os.path.join(self.tmp, "x"), i=idx("codex", "claude"))  # claude source, codex receiver
        self.assertEqual((cross.source, cross.host), ("claude", "codex"))
        self.clean(cross.run())

    def test_a_task_on_the_wrong_host_is_refused_even_when_calls_and_expected_agree(self):
        for i in (idx("claude"), idx("codex")):
            c = self.case(i=i)
            wrong = "codex" if c.host == "claude" else "claude"
            c.args["calls"][3].update(host=wrong, usage=usage_for(wrong, 101))
            c.args["expected"]["call-task"] = ("task", wrong)
            res = c.run()
            self.assertEqual((res["row"], res["stop"]), (None, ["usage:receiver"]))
        c = self.case(i=idx("claude"))  # the source host's setup call is not the receiver
        c.args["calls"][3].update(host="codex", usage=usage_for("codex", 5))
        c.args["expected"]["call-task"] = ("task", "codex")
        self.assertEqual(c.run()["stop"], ["usage:receiver"])

    def test_a_success_needs_receiving_usage_but_a_failed_attempt_need_not_have_it(self):
        c = self.case()
        n, exp = c.args["calls"][:3], {k: v for k, v in c.args["expected"].items() if k != "call-task"}
        res = c.run(calls=n, expected=exp, absent=("retry", "task"))  # setup-only success
        self.assertEqual((res["row"], res["stop"]), (None, ["usage:no-receiver"]))
        c.args["calls"][3]["usage"] = {k: 0 for k in NATIVE[c.host] if k != "cached_input_tokens"}  # zero is no session
        self.assertEqual(c.run()["stop"], ["usage:no-receiver"])
        failed = {"assessed": {"correct": False, "_update": True}}
        res = c.run(calls=n, expected=exp, absent=("retry", "task"), **failed)  # failed, no receiving call
        self.clean(res)
        self.assertEqual(res["row"]["token_parts"]["task"], 0)
        self.assertEqual(c.run(**failed)["row"]["correct"], False)
        wrong = "codex" if c.host == "claude" else "claude"  # still the receiver's task if there is one
        c.args["calls"][3].update(host=wrong, usage=usage_for(wrong, 5))
        c.args["expected"]["call-task"] = ("task", wrong)
        self.assertEqual(c.run(**failed)["stop"], ["usage:receiver"])


class Overrides(Base):
    def test_measurement_fields_cannot_enter_through_assessment_or_metadata(self):
        c = self.case()
        for f in ("tokens", "token_parts", "storage", "protected", "trial", "plan"):
            self.assertEqual(c.run(assessed={f: 1, "_update": True})["stop"], ["override:assessed"], f)
        for f in ("tokens", "token_parts", "storage", "protected", "trial", "facts"):
            self.assertEqual(c.run(meta={f: 1, "_update": True})["stop"], ["override:meta"], f)
        a = deepcopy(c.args["assessed"])
        del a["correct"]
        self.assertEqual(c.run(assessed=a)["stop"], ["missing:assessed"])
        m = deepcopy(c.args["meta"])
        del m["elapsed"]
        self.assertEqual(c.run(meta=m)["stop"], ["missing:meta"])

    def test_both_arms_and_routing_are_bound_by_the_plan(self):
        # claude-mem on a cross-host route needs startup context from both hosts; MemBaton does not
        for i, t in enumerate(PILOT["trials"]):
            if t["cell"].startswith("claude-codex/") and t["cell"].endswith("/mixed"):
                c = Case(os.path.join(self.tmp, str(i)), PILOT, i)
                self.clean(c.run())
                arm = c.args["meta"]["arm"]
                self.assertEqual(arm["cross_host_memory"], True)
                self.assertEqual(arm["startup_hosts"], 2 if t["product"] == "claude-mem" else 1)
                for change in ({"cross_host_memory": False}, {"startup_hosts": 3 - arm["startup_hosts"]},
                               {"native_memory": True}, {"plugins": True}):
                    self.assertEqual(c.run(meta={"arm": {**arm, **change}, "_update": True})["stop"], ["arm"], change)
                self.assertEqual(c.run(meta={"arm": {**arm, "x": 1}, "_update": True})["stop"], ["type:arm"])

    def test_observed_controls_and_binding_must_match_the_plan(self):
        c = self.case()
        for f, v, code in (("controls", {**c.row["controls"], "model": "model-y"}, "controls"),
                           ("plan", "0" * 64, "plan"), ("position", 3 - c.t["position"], "position")):
            self.assertEqual(c.run(meta={f: v, "_update": True})["stop"], [code], f)
        self.assertEqual(c.run(assessed={"answer_key": "1" * 64, "_update": True})["stop"], ["answer-key"])
        for trial in (c.t["trial"].replace("/membaton", "/native").replace("/claude-mem", "/native"), "nope", None):
            res = C.collect(c.plan, trial, **{**deepcopy({k: v for k, v in c.args.items() if k != "before"}),
                                              "before": c.before})
            self.assertEqual((res["row"], res["stop"]), (None, ["trial"]))

    def test_safety_and_owner_signals_stop_even_without_a_complete_row(self):
        c = self.case()
        for f, code in (("leaks", "safety"), ("revived", "safety"), ("lost", "safety"), ("owner_input", "owner-input")):
            res = c.run(assessed={f: 1, "_update": True})
            self.assertEqual(res["stop"], [code])
            self.assertIsNotNone(res["row"])
            res = c.run(assessed={f: 1, "_update": True}, calls=[])  # unusable usage must not hide it
            self.assertEqual(sorted(res["stop"]), sorted([code, "usage:missing"]))
            self.assertIsNone(res["row"])
        for f in ("isolated", "cleaned"):
            self.assertEqual(c.run(meta={f: False, "_update": True})["stop"], ["containment"])

    def test_unavailable_measurements_are_not_zero(self):
        c = self.case()
        for f in ("elapsed", "memory_latency", "written"):
            res = c.run(meta={f: None, "_update": True})
            self.assertEqual((res["row"], res["stop"]), (None, [f"unavailable:{f}"]))
        self.assertEqual(c.run(meta={"memory_latency": 0, "_update": True})["stop"], [])  # a measured zero is fine
        self.assertEqual(c.run(meta={"elapsed": 0, "_update": True})["stop"], ["type:elapsed"])


class Storage(Base):
    def test_every_file_is_counted_once_and_unrelated_files_are_excluded(self):
        c = self.case()
        write(os.path.join(self.tmp, "unrelated", "big.bin"), 9999)
        write(os.path.join(c.store, "nested", "inner.db"), 11)
        write(os.path.join(c.store, "nested", "inner.db-shm"), 13)
        res = c.run()
        self.assertEqual(res["row"]["storage"], c.row["storage"] + 24)
        self.assertEqual(res["diag"]["storage"], {"files": 4, "bytes": c.row["storage"] + 24})
        two = os.path.join(self.tmp, "second")
        write(os.path.join(two, "b.db"), 100)
        res = c.run(stores=[c.store, two, os.path.join(c.store, "nested")])  # nested and repeated: still once
        self.assertEqual(res["row"]["storage"], c.row["storage"] + 24 + 100)
        self.assertEqual(res["diag"]["storage"]["files"], 5)

    def test_hard_links_count_once(self):
        c = self.case()
        try:
            os.link(os.path.join(c.store, "a.db"), os.path.join(c.store, "copy.db"))
        except OSError:
            self.skipTest("no hard links")
        self.assertEqual(c.run()["row"]["storage"], c.row["storage"])

    def test_unverifiable_locations_stop_with_fixed_codes(self):
        c = self.case()
        outside = tempfile.mkdtemp()
        self.addCleanup(os.rmdir, outside)
        for stores, code in (([], "storage:none"), ([os.path.join(self.tmp, SECRET)], "storage:missing"),
                             ([outside], "storage:outside"), ([c.store + os.sep + ".." + os.sep + "x"], "storage:outside"),
                             ([c.prot], "storage:overlap"),
                             ([self.tmp], "storage:overlap"), ("x", "storage:none"), ([None], "storage:none")):
            res = c.run(stores=stores)
            self.assertEqual((res["row"], res["stop"]), (None, [code]), stores)
            self.assertNotIn(SECRET, json.dumps(res))
        with mock.patch.dict(os.environ):
            os.environ.pop("MEMBATON_TEST_HOME", None)
            self.assertEqual(c.run(root=None)["stop"], ["root"])
            os.environ["MEMBATON_TEST_HOME"] = self.tmp
            self.clean(c.run(root=None))

    def test_links_are_rejected(self):
        c = self.case()
        link = os.path.join(c.store, "ln")
        if not mklink(os.path.join(c.store, "idx"), link):
            self.skipTest("no links")
        self.assertEqual(c.run()["stop"], ["storage:link"])
        unlink(link)
        self.assertTrue(mklink(c.store, os.path.join(self.tmp, "via")))
        self.assertEqual(c.run(stores=[os.path.join(self.tmp, "via")])["stop"], ["storage:link"])
        self.assertEqual(c.run(stores=[os.path.join(self.tmp, "via", "idx")])["stop"], ["storage:link"])

    def test_changing_store_is_not_a_quiet_point(self):
        c = self.case()
        real = C._tree
        seen = []

        def drift(*a, **k):
            out = real(*a, **k)
            seen.append(1)
            if len(seen) == 1:
                write(os.path.join(c.store, "late.db"), 3)
            return out
        with mock.patch.object(C, "_tree", drift):
            self.assertEqual(c.run()["stop"], ["storage:unstable"])

    def test_empty_store_is_not_a_measurement(self):
        c = self.case()
        empty = os.path.join(self.tmp, "empty-store")
        os.makedirs(empty)
        self.assertEqual(c.run(stores=[empty])["stop"], ["type:storage"])


class StoreFiles(Base):
    def test_explicit_files_count_without_the_unrelated_siblings(self):
        c = self.case()
        write(os.path.join(c.store, "settings.json"), 1000)  # config next to the database, not provider storage
        write(os.path.join(c.store, "debug.log"), 2000)
        names = [os.path.join(c.store, n) for n in ("a.db", os.path.join("idx", "a.db-wal"))]
        res = c.run(stores=names)
        self.assertEqual(res["diag"]["storage"], {"files": 2, "bytes": c.row["storage"]})
        res = c.run(stores=names + [names[0], c.store + os.sep + "idx"])  # repeats and a parent folder: still once
        self.assertEqual(res["diag"]["storage"]["files"], 2)
        self.assertEqual(c.run(stores=[os.path.join(c.store, "settings.json")])["row"]["storage"], 1000)

    def test_real_sqlite_wal_database_with_index_and_unrelated_config(self):
        import sqlite3
        c = self.case()
        folder = os.path.join(self.tmp, "provider")
        os.makedirs(os.path.join(folder, "index"))
        db = os.path.join(folder, "synthetic.db")
        write(os.path.join(folder, "settings.json"), 40)
        write(os.path.join(folder, "index", "vector.bin"), 97)
        cn = sqlite3.connect(db)
        try:
            self.assertEqual(cn.execute("pragma journal_mode=wal").fetchone()[0], "wal")
            cn.execute("create table study(number integer)")
            cn.execute("insert into study values (5)")
            cn.commit()
            files = [db, db + "-wal", db + "-shm"]
            self.assertTrue(all(os.path.exists(p) for p in files))
            want = sum(os.path.getsize(p) for p in files) + 97
            res = c.run(stores=files + [os.path.join(folder, "index")])
            self.clean(res)
            self.assertEqual(res["row"]["storage"], want)
            self.assertEqual(res["diag"]["storage"]["files"], 4)
        finally:
            cn.close()

    def test_a_missing_or_special_store_file_stops_with_a_fixed_code(self):
        c = self.case()
        res = c.run(stores=[os.path.join(c.store, SECRET + ".db")])
        self.assertEqual((res["row"], res["stop"]), (None, ["storage:missing"]))
        self.assertNotIn(SECRET, json.dumps(res))

    def test_protection_is_checked_even_when_the_store_cannot_be_counted(self):
        for gone, code in ((True, "storage:missing"), (False, "storage:none")):
            c = Case(os.path.join(self.tmp, code.replace(":", "")))
            os.remove(os.path.join(c.prot, "auth", "k"))
            write(os.path.join(c.prot, "auth", "other"), 5)
            res = c.run(stores=[os.path.join(c.root, "gone")] if gone else [])
            self.assertEqual(res["stop"], sorted([code, "protected"]))
            self.assertEqual(res["diag"]["protected"], {"entries": 4, "lost": 1, "changed": 0, "added": 1})
            self.assertIsNone(res["row"])
        c = Case(os.path.join(self.tmp, "overlap"))
        os.remove(os.path.join(c.prot, "auth", "k"))
        res = c.run(stores=[c.prot])
        self.assertEqual(res["stop"], ["protected", "storage:overlap"])

    def test_invalid_baselines_are_a_code_never_a_native_error(self):
        c = self.case()
        good = c.before
        k = next(k for k, v in good.items() if v[0] == "f")
        for bad in (None, "x", [], {}, 5, {1: ("d", 0, 0, 0)}, {"a": ["d", 0, 0, 0]}, {"a": ("d", 0, 0)},
                    {"a": ("bad", 0, 0, None)}, {"a": ("d", 1, 0, 0)}, {"a": ("f", -1, 0, "k")},
                    {"a": ("f", True, 0, "k")}, {"a": ("f", 1.5, 0, "k")}, {"a": ("f", 1, "t", "k")},
                    {"a": ("f", 1, 0, [1, 2])}, {"a": ("f", 1, 0, (1,))}, {**good, k: ("f", None, None, None)},
                    {**good, "a": ({}, 0, 0, 0)}):
            res = c.run(before=bad)
            self.assertEqual((res["row"], res["stop"]), (None, ["unavailable:protected"]), bad)
            self.assertNotIn("protected", res["diag"])


class Protected(Base):
    def test_unchanged_tree_matches_and_directory_times_may_change_with_additions(self):
        c = self.case()
        res = c.run()
        self.assertEqual(res["diag"]["protected"], {"entries": 4, "lost": 0, "changed": 0, "added": 0})
        write(os.path.join(c.prot, "auth", "new.log"), 2)  # a valid addition also moves the directory time
        os.utime(os.path.join(c.prot, "auth"), ns=(1, 1))
        res = c.run()
        self.clean(res)
        self.assertEqual(res["diag"]["protected"], {"entries": 4, "lost": 0, "changed": 0, "added": 1})

    def test_loss_is_found_even_when_an_addition_keeps_counts_equal(self):
        c = self.case()
        os.remove(os.path.join(c.prot, "auth", "k"))
        write(os.path.join(c.prot, "auth", "other"), 5)
        res = c.run()
        self.assertEqual(res["stop"], ["protected"])
        self.assertEqual(res["diag"]["protected"], {"entries": 4, "lost": 1, "changed": 0, "added": 1})

    def test_size_time_and_directory_changes_stop(self):
        for name, change, counts in (
                ("size", lambda p: write(os.path.join(p, "auth", "k"), 6), (0, 1)),
                ("time", lambda p: os.utime(os.path.join(p, "auth", "k"), ns=(5, 5)), (0, 1)),
                ("dir", lambda p: os.rmdir(os.path.join(p, "empty")), (1, 0)),
                ("kind", lambda p: (os.rmdir(os.path.join(p, "empty")), write(os.path.join(p, "empty"), 1)), (1, 0))):
            with self.subTest(name):
                c = Case(os.path.join(self.tmp, name))
                change(c.prot)
                res = c.run()
                self.assertEqual(res["stop"], ["protected"])
                self.assertEqual((res["diag"]["protected"]["lost"], res["diag"]["protected"]["changed"]), counts)

    def test_a_vanished_protected_root_is_a_loss_not_missing_input(self):
        c = self.case()
        os.remove(os.path.join(c.prot, "auth", "k"))
        os.rmdir(os.path.join(c.prot, "auth"))
        os.rmdir(os.path.join(c.prot, "empty"))
        os.rmdir(c.prot)
        res = c.run()
        self.assertEqual(res["stop"], ["protected"])
        self.assertEqual(res["diag"]["protected"]["lost"], 4)

    def test_nested_protected_paths_count_once(self):
        c = self.case()
        both = [c.prot, os.path.join(c.prot, "auth"), c.prot]
        before = C.snapshot(self.tmp, both)
        self.assertEqual(before, c.before)
        res = c.run(protected=both, before=before)
        self.assertEqual(res["diag"]["protected"]["entries"], 4)
        self.clean(res)

    def test_missing_unverifiable_or_unsafe_protected_input_stops(self):
        c = self.case()
        for bad, code in (([os.path.join(self.tmp, SECRET)], "protected:missing"), ([], "protected:none"),
                          (["../x"], "protected:outside"), ([SECRET], "protected:outside")):
            with self.assertRaises(C.Stop) as e:
                C.snapshot(self.tmp, bad)
            self.assertEqual(e.exception.code, code)
            self.assertNotIn(SECRET, str(e.exception))
        self.assertEqual(c.run(before=None)["stop"], ["unavailable:protected"])
        self.assertEqual(c.run(before="x")["stop"], ["unavailable:protected"])
        self.assertEqual(c.run(protected=[os.path.join(self.tmp, "other")], before=c.before)["stop"], ["protected"])
        if mklink(os.path.join(c.prot, "auth"), os.path.join(c.prot, "ln")):
            self.assertEqual(c.run()["stop"], ["protected:link"])
            with self.assertRaises(C.Stop):
                C.snapshot(self.tmp, [c.prot])

    def test_a_protected_path_overlapping_a_store_stops(self):
        c = self.case()
        self.assertEqual(c.run(protected=[c.store], before=C.snapshot(self.tmp, [c.store]))["stop"],
                         ["storage:overlap"])


class Search(Base):
    def test_states_stay_distinct(self):
        c = self.case()
        want = {"state": "hit", "rank": 2, "results": 3, "identifier": True}
        for s, out in (
                ([], {"state": "none"}), (None, {"state": "unknown"}),
                ([{"state": "unobserved"}], {"state": "unknown"}),
                ([{"state": "observed", "results": ["r1", "t1", "r3"], "target": "t1", "identifier": True}], want),
                ([{"state": "observed", "results": ["r1", "r2"], "target": "t1", "identifier": False}],
                 {"state": "miss", "results": 2, "identifier": False}),
                ([{"state": "observed", "results": [], "target": "t1", "identifier": None}],
                 {"state": "miss", "results": 0, "identifier": None})):
            res = c.run(search=s)
            self.clean(res)
            self.assertEqual(res["diag"]["search"], [out], s)
        res = c.run(search=[{"state": "unobserved"}, {"state": "observed", "results": ["t1"], "target": "t1",
                                                        "identifier": True}])
        self.assertEqual([x["state"] for x in res["diag"]["search"]], ["unknown", "hit"])

    def test_search_never_changes_the_row_and_bad_search_stops(self):
        c = self.case()
        base = c.run()["row"]
        self.assertEqual(c.run(search=[{"state": "observed", "results": ["x"], "target": "t"}])["row"], base)
        for bad in ([{"state": "none", "results": ["a"]}], [{"state": "observed", "results": ["a", "a"], "target": "t"}],
                    [{"state": "observed", "results": "a", "target": "t"}], [{"state": "observed", "results": []}],
                    [{"state": "weird"}], ["x"], [{"state": "observed", "results": [SECRET + " raw text"], "target": "t"}],
                    [{"state": "observed", "results": ["a"], "target": "t", "identifier": 1}],
                    [{"state": "observed", "results": ["a"], "target": "t", "query": "raw"}]):
            res = c.run(search=bad)
            self.assertEqual(res["stop"], ["search"], bad)
            self.assertNotIn(SECRET, json.dumps(res))
        self.assertEqual(c.run(search={"state": "none"})["stop"], ["search"])
        hit = {"state": "observed", "results": ["t"], "target": "t"}
        for bad in ([{"state": "none"}, hit], [hit, {"state": "none"}], [{"state": "none"}, {"state": "none"}],
                    [{"state": "none"}, {"state": "unobserved"}]):
            res = c.run(search=bad)
            self.assertEqual((res["stop"], res["row"] is None), (["search"], True), bad)
            self.assertEqual(res["diag"].get("search"), None)


class Quiet(Base):
    def test_errors_and_diagnostics_never_echo_input(self):
        c = self.case()
        c.args["assessed"]["facts"] = [SECRET]
        c.args["meta"]["execution"] = SECRET + " /private/path"
        c.args["calls"][0]["id"] = SECRET
        res = c.run()
        text = json.dumps(res["diag"]) + json.dumps(res["stop"])
        self.assertNotIn(SECRET, text)
        self.assertNotIn(self.tmp, json.dumps(res["diag"]))
        for bad in ("../" + SECRET, SECRET, os.path.join(self.tmp, SECRET)):
            with self.assertRaises(C.Stop) as e:
                C.snapshot(self.tmp, [bad])
            self.assertNotIn(SECRET, repr(e.exception) + str(e.exception.args))

    def test_diagnostics_are_counts_only(self):
        c = self.case()
        self.assertEqual(set(c.run()["diag"]), {"storage", "protected", "search", "calls"})
        self.assertEqual(c.run()["diag"]["calls"], 4)


class EndToEnd(Base):
    def results(self, plan, count, changes=None):
        out = []
        for i, t in enumerate(plan["trials"][:count]):
            c = Case(os.path.join(self.tmp, str(i)), plan, i)
            out.append(c.run(**((changes or {}).get(i) or {})))
        return out

    def test_complete_pilot_is_a_diagnostic_run_through_the_existing_checker(self):
        res = self.results(PILOT, 40)
        self.assertTrue(all(r["stop"] == [] for r in res))
        report = C.evaluate(PILOT, res)
        self.assertEqual((report["status"], report["stop"], report["issues"]), ("diagnostic", [], []))
        self.assertEqual(report["progress"], {"planned": 40, "observed": 40, "accepted": 40})
        same = P.evaluate(PILOT, [r["row"] for r in res])  # the collector adds no verdict of its own
        self.assertEqual(report, same)
        self.assertFalse(report["counts_toward_final"])

    def test_incomplete_first_pair_and_empty_input_are_incomplete_not_success(self):
        report = C.evaluate(PILOT, self.results(PILOT, 1))
        self.assertEqual((report["status"], report["progress"]["accepted"]), ("incomplete", 1))
        self.assertEqual(C.evaluate(PILOT, [])["status"], "incomplete")

    def test_a_stop_without_any_row_stops_the_comparison(self):
        bad = {"row": None, "stop": ["usage:missing"], "diag": {}}
        report = C.evaluate(PILOT, [bad])
        self.assertEqual((report["status"], report["stop"]), ("stop", ["collect:usage:missing"]))
        self.assertFalse(report["counts_toward_final"])
        res = self.results(PILOT, 40, {3: {"assessed": {"leaks": 1, "_update": True}}})
        report = C.evaluate(PILOT, res)
        self.assertEqual((report["status"], report["stop"]), ("stop", ["collect:safety", "evidence", "safety"]))

    def test_unusable_results_stop(self):
        for results in ("x", [None], [{"row": None}], [{"row": None, "stop": "x"}], [{"row": None, "stop": ["Bad Code"]}],
                        [{"row": None, "stop": [SECRET + " raw"]}], [{"row": 3, "stop": []}]):
            report = C.evaluate(PILOT, results)
            self.assertEqual(report["status"], "stop", results)
            self.assertNotIn(SECRET, json.dumps(report))

    def test_an_empty_or_extraneous_result_is_never_a_pass(self):
        res = self.results(PILOT, 40)
        for extra in ({"row": None, "stop": []}, {"row": None, "stop": [], "diag": {}}, {"row": None},
                      {"row": None, "stop": ["usage:missing"], "other": 1}, {"stop": ["trial"]}, {}):
            report = C.evaluate(PILOT, res + [extra])
            self.assertEqual(report["status"], "stop", extra)
            self.assertIn("collect:results", report["stop"], extra)
            self.assertFalse(report["counts_toward_final"])
        self.assertEqual(C.evaluate(PILOT, [{"row": None, "stop": []}])["stop"], ["collect:results"])

    def test_only_known_reasons_are_named_and_others_are_never_echoed(self):
        for code in ("madeup-private-id", "missing:madeup-private-id", "usage:madeup-private-id", "x" * 40,
                     "type:" + SECRET, "Bad Code"):
            report = C.evaluate(PILOT, [{"row": None, "stop": [code]}])
            self.assertEqual((report["status"], report["stop"]), ("stop", ["collect:unknown-code"]))
            self.assertNotIn("madeup", json.dumps(report))
            self.assertNotIn(SECRET, json.dumps(report))
        report = C.evaluate(PILOT, [{"row": None, "stop": ["usage:missing", "storage:link", "madeup-private-id"]}])
        self.assertEqual(report["stop"], ["collect:storage:link", "collect:unknown-code", "collect:usage:missing"])
        self.assertFalse(report["inconclusive"])

    def test_every_reason_the_collector_and_checker_emit_is_known(self):
        c = self.case(i=idx("claude"))
        seen = set()
        for change in ({"calls": []}, {"stores": []}, {"search": 5}, {"before": None}, {"root": None},
                       {"assessed": {"x": 1, "_update": True}}, {"meta": {"x": 1, "_update": True}},
                       {"meta": {"elapsed": None, "_update": True}}, {"meta": {"arm": {}, "_update": True}},
                       {"meta": {"controls": {}, "plan": "0" * 64, "_update": True}},
                       {"assessed": {"leaks": 1, "owner_input": 1, "_update": True}},
                       {"meta": {"isolated": False, "retries": 9, "_update": True}}):
            with mock.patch.dict(os.environ):
                os.environ.pop("MEMBATON_TEST_HOME", None)
                seen |= set(c.run(**change)["stop"])
        self.assertGreater(len(seen), 10)
        self.assertLessEqual(seen, C.KNOWN)
        self.assertEqual(C.evaluate(PILOT, [c.run(trial="x")] if False else [{"row": None, "stop": ["trial"]}])["stop"],
                         ["collect:trial"])

    def test_owner_input_stays_inconclusive_without_any_row(self):
        report = C.evaluate(PILOT, [{"row": None, "stop": ["owner-input"]}])
        self.assertEqual((report["status"], report["inconclusive"]), ("stop", True))
        c = self.case()
        res = c.run(calls=[], assessed={"owner_input": 1, "_update": True})
        self.assertIsNone(res["row"])
        self.assertEqual(sorted(res["stop"]), ["owner-input", "usage:missing"])
        report = C.evaluate(PILOT, [res])
        self.assertEqual((report["status"], report["inconclusive"]), ("stop", True))
        self.assertTrue(C.evaluate(PILOT, self.results(PILOT, 40) + [res])["inconclusive"])
        other = self.case(i=1).run(calls=[], assessed={"leaks": 1, "_update": True})
        self.assertFalse(C.evaluate(PILOT, [other])["inconclusive"])

    def test_a_partial_first_pair_never_passes_the_checkpoint(self):
        res = self.results(PILOT, 2)
        for part in (res[:1], res, res[:1] + [{"row": None, "stop": ["usage:missing"]}]):
            report = C.evaluate(PILOT, part)
            self.assertNotEqual(report["status"], "diagnostic")
            self.assertFalse(report["counts_toward_final"])
        self.assertEqual(C.evaluate(PILOT, res)["status"], "incomplete")
        broken = self.case(i=1).run(calls=[])
        self.assertEqual(C.evaluate(PILOT, [res[0], broken])["status"], "stop")
        self.assertEqual(C.evaluate(PILOT, [res[0], {"row": None, "stop": []}])["status"], "stop")

    def test_duplicates_reuse_and_retries_are_found_by_the_existing_rules(self):
        res = self.results(PILOT, 2)
        dup = [res[0], res[0]]
        report = C.evaluate(PILOT, dup)
        self.assertEqual(report["status"], "stop")
        self.assertIn("duplicate", {i["code"] for i in report["issues"]})
        same_ids = deepcopy(res)
        same_ids[1]["row"]["execution"] = same_ids[0]["row"]["execution"]
        self.assertIn("reused:execution", {i["code"] for i in C.evaluate(PILOT, same_ids)["issues"]})
        c = self.case(i=5)
        c.args["meta"]["retries"] = 3  # above the plan's retry budget of 2
        c.args["calls"].append({"id": "call-r", "part": "retry", "host": c.host, "usage": usage_for(c.host, 4)})
        res = c.run(expected={**c.args["expected"], "call-r": ("retry", c.host)}, absent=(), calls=c.args["calls"])
        self.assertEqual(res["stop"], ["range:retries"])

    def test_the_documented_usage_example_runs(self):
        import re
        with open(os.path.join(os.path.dirname(C.__file__), "README.md"), encoding="utf-8") as f:
            text = f.read()
        block = re.search(r"\x60\x60\x60python\n(# collect example\n.*?)\x60\x60\x60", text, re.S).group(1)
        g = {"tmp": self.tmp}
        exec(compile(block, "README", "exec"), g)
        self.assertEqual(g["result"]["stop"], [])
        self.assertEqual(g["result"]["row"]["tokens"], 25)


if __name__ == "__main__":
    unittest.main()
