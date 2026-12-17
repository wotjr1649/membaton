"""Synthetic checks for the offline plan and evidence checker.

No host, model, transcript or database access. Rows are invented normalized measurements.
"""
import ast
import contextlib
import io
import json
import pathlib
import re
import tempfile
import unittest
from copy import deepcopy
from unittest import mock

from spikes.comparison import plan as P
from spikes.comparison import sheet, wait
from spikes.comparison.score import ROUTES, TASKS, Sample, Trial, compare

PRODUCTS = ("membaton", "claude-mem")

CONTROLS = {"candidate": "build-c", "comparator": "build-m", "model": "model-x", "machine": "machine-1",
            "settings": "settings-1", "dataset": "dataset-1", "accounting": "acct-1", "freeze": "freeze-1",
            "timeout_ms": 600000, "retry_budget": 2}
PILOT, FINAL = P.freeze("pilot", CONTROLS), P.freeze("final", CONTROLS)
CELLS = [f"{r}/{t}" for r in ROUTES for t in TASKS]
def gap_for(product):
    # retention.* is MemBaton-only: claude-mem gets the same validity instruction and no setting
    return {"retention": {"checkpoint": "1h", "decision": "1h"} if product == "membaton" else None,
            "instruction": sheet.GAP_INSTRUCTION_ID, "planned_ms": P.GAP_MIN_MS, "fresh_store": True,
            "set_before_start": True, "clock_changed": False, "stale_used": False, "b_advanced": True,
            "b_work": sheet.GAP_B_WORK_ID, "wait_ms": P.GAP_MIN_MS, "setup_ms": 4000}


def arm_for(cell, product):
    cross = cell.split("/")[0] in ("claude-codex", "codex-claude")
    return {"cross_host_memory": cross, "startup_hosts": 2 if cross and product == "claude-mem" else 1,
            "native_memory": False, "plugins": False}


def make_row(plan, i, t):
    mb = t["product"] == "membaton"
    task = t["cell"].split("/")[1]
    parts = {"setup": 10, "retrieval": 5, "memory": 5, "task": (100 if mb else 150) + i, "retry": 0}
    row = {"trial": t["trial"], "plan": plan["id"], "answer_key": plan["sheet"],
           "controls": dict(plan["controls"]), "execution": f"ex-{i}", "store": f"st-{i}",
           "session": f"se-{i}", "position": t["position"], "facts": list(sheet.SHEET[task]["facts"]),
           "correct": True, "irrelevant": 0 if mb else 1, "restatements": 0, "repeats": 0, "retries": 0,
           "tokens": sum(parts.values()), "token_parts": parts,
           "elapsed": (1000 if mb else 2000) + i, "memory_latency": 20 + i, "written": 300 + i,
           "storage": (1000 if mb else 2000) + i, "isolated": True, "cleaned": True,
           "leaks": 0, "revived": 0, "lost": 0, "owner_input": 0, "scripted": i % 3,
           "arm": arm_for(t["cell"], t["product"]),
           "protected": {"before": "inv-1", "after": "inv-1"}}
    if task == "gap":
        row["gap"] = gap_for(t["product"])
    return row


def good(plan):
    return [make_row(plan, i, t) for i, t in enumerate(plan["trials"])]


def of(rows, cell=None, product=None):
    return [r for r in rows if (cell is None or "/".join(r["trial"].split("/")[1:3]) == cell)
            and (product is None or r["trial"].endswith("/" + product))]


def put(rows, cell, product, **fields):
    for r in of(rows, cell, product):
        r.update(fields)
    return rows


def codes(report):
    return {i["code"] for i in report["issues"]}


def first(plan, cell, product="membaton"):
    return [t for t in plan["trials"] if t["cell"] == cell and t["product"] == product]


def verdict(rows, plan=FINAL):
    return P.evaluate(plan, rows)


class Schedule(unittest.TestCase):
    def test_both_complete_schedules_verify(self):
        for plan, trials in ((PILOT, 40), (FINAL, 800)):
            self.assertEqual(len(plan["trials"]), trials)
            self.assertEqual(P.schedule_problems(plan), [])
            self.assertEqual(P.plan_problems(plan), [])
            self.assertEqual({t["cell"] for t in plan["trials"]}, set(CELLS))
            self.assertEqual({t["product"] for t in plan["trials"]}, {"membaton", "claude-mem"})
            self.assertEqual(len({t["trial"] for t in plan["trials"]}), trials)
            self.assertEqual(plan["sheet"], sheet.DIGEST)
        self.assertEqual(P.freeze("final", CONTROLS), FINAL)

    def test_final_blocks_balance_each_order_and_phase(self):
        for cell in CELLS:
            pairs = {}
            for t in first(FINAL, cell):
                pairs[t["pair"]] = t
            self.assertEqual(sorted(pairs), list(range(20)))
            for block in range(5):
                inside = [pairs[p] for p in range(4 * block, 4 * block + 4)]
                self.assertEqual(sorted(t["order"] for t in inside), ["cm", "cm", "mc", "mc"])
                self.assertEqual({t["phase"] for t in inside}, {f"b{block + 1}"})
            self.assertEqual(sum(t["order"] == "mc" for t in pairs.values()), 10)
        self.assertEqual({t["phase"] for t in FINAL["trials"][:160]}, {"b1"})  # blocks run across cells

    def test_pair_position_follows_order(self):
        for plan in (PILOT, FINAL):
            by_pair = {}
            for t in plan["trials"]:
                by_pair.setdefault((t["cell"], t["pair"]), []).append(t)
            for pair in by_pair.values():
                a, b = sorted(pair, key=lambda t: t["position"])
                want = ("membaton", "claude-mem") if a["order"] == "mc" else ("claude-mem", "membaton")
                self.assertEqual((a["product"], b["product"]), want)

    def test_pilot_runs_search_correction_failed_before_resume_and_gap(self):
        phases = [(t["phase"], t["cell"].split("/")[1]) for t in PILOT["trials"]]
        self.assertEqual({t for p, t in phases if p == "p1"}, {"mixed", "correction", "failed"})
        self.assertEqual({t for p, t in phases if p == "p2"}, {"immediate", "gap"})
        self.assertEqual([p for p, _ in phases], ["p1"] * 24 + ["p2"] * 16)
        self.assertEqual({t["pair"] for t in PILOT["trials"]}, {0})

    def test_schedule_tampering_is_found_without_the_generator(self):
        def broken(change):
            plan = deepcopy(FINAL)
            change(plan["trials"])
            return P.schedule_problems(plan)
        self.assertTrue(broken(lambda t: t.pop()))
        self.assertTrue(broken(lambda t: t.append(dict(t[0]))))
        self.assertTrue(broken(lambda t: t[0].update(order="cm" if t[0]["order"] == "mc" else "mc")))
        self.assertTrue(broken(lambda t: t[0].update(product="native", trial=t[0]["trial"] + "x")))
        self.assertTrue(broken(lambda t: t[0].update(cell="claude-claude/other")))
        self.assertTrue(broken(lambda t: t[1].update(position=1)))
        self.assertTrue(broken(lambda t: t[0].update(phase="b2")))
        self.assertTrue(broken(lambda t: t.reverse()))
        self.assertTrue(P.schedule_problems({**PILOT, "trials": PILOT["trials"][:-2]}))
        self.assertTrue(P.schedule_problems({**PILOT, "stage": "other"}))
        drift = deepcopy(FINAL)
        drift["controls"]["model"] = "model-y"
        self.assertIn("drift", P.plan_problems(drift))
        self.assertIn("drift", P.plan_problems({**FINAL, "sheet": "0" * 64}))
        self.assertEqual(P.plan_problems({}), ["plan"])
        self.assertEqual(P.plan_problems(None), ["plan"])

    def test_controls_are_frozen_strictly(self):
        bad = [{k: v for k, v in CONTROLS.items() if k != "model"}, {**CONTROLS, "extra": "x"},
               {**CONTROLS, "model": "has space"}, {**CONTROLS, "model": ""}, {**CONTROLS, "model": 5},
               {**CONTROLS, "timeout_ms": True}, {**CONTROLS, "timeout_ms": 0},
               {**CONTROLS, "retry_budget": -1}, {**CONTROLS, "retry_budget": 1.5}, None, []]
        for controls in bad:
            with self.assertRaises(ValueError):
                P.freeze("final", controls)
        with self.assertRaises(ValueError):
            P.freeze("native", CONTROLS)
        other = P.freeze("final", {**CONTROLS, "model": "model-y"})
        self.assertNotEqual(other["id"], FINAL["id"])
        self.assertEqual([t["trial"] for t in other["trials"]], [t["trial"] for t in FINAL["trials"]])


class Judgement(unittest.TestCase):
    def test_perfect_synthetic_comparison_is_conditional_and_grants_nothing(self):
        r = verdict(good(FINAL))
        self.assertEqual((r["status"], r["stop"], r["issues"], r["inconclusive"]), ("conditional-wins", [], [], False))
        self.assertTrue(all(c["state"] == "win" and c["pairs"] == 20 and c["first_hold"] is None
                            for c in r["cells"].values()))
        self.assertEqual((r["authority"], r["claim"], r["counts_toward_final"]), ("none", "none", True))
        self.assertIn("native", r["note"])
        self.assertEqual(r["progress"], {"planned": 800, "observed": 800, "accepted": 800})
        diag = r["cells"]["claude-claude/gap"]
        self.assertEqual(diag["label"], "accelerated-retention")
        self.assertEqual(set(diag["orders"]), {"mc", "cm"})
        self.assertTrue(all(o["verdict"] == "win" and o["pairs"] == 10 for o in diag["orders"].values()))
        self.assertEqual(set(diag["dimensions"]), {"quality", "tokens", "storage", "p95"})
        self.assertTrue(all(d["verdict"] == "win" for d in diag["dimensions"].values()))
        self.assertNotIn("label", r["cells"]["claude-claude/immediate"])

    def test_pilot_never_counts_and_reports_ties_and_losses(self):
        r = verdict(good(PILOT), PILOT)
        self.assertEqual((r["status"], r["counts_toward_final"], r["authority"]), ("diagnostic", False, "none"))
        rows = put(good(PILOT), "codex-codex/gap", "membaton", correct=False)
        rows = put(rows, "codex-codex/mixed", "claude-mem", irrelevant=0)
        rows = put(rows, "codex-codex/failed", "claude-mem", tokens=1, token_parts={
            "setup": 1, "retrieval": 0, "memory": 0, "task": 0, "retry": 0})
        r = verdict(rows, PILOT)
        self.assertEqual(r["status"], "diagnostic")  # a failed task is an observation, not a stop
        self.assertEqual(r["cells"]["codex-codex/gap"]["state"], "incomparable")
        self.assertEqual(r["cells"]["codex-codex/mixed"]["state"], "tie")
        self.assertEqual(r["cells"]["codex-codex/failed"]["state"], "regression")
        self.assertNotIn("orders", r["cells"]["codex-codex/mixed"])
        self.assertEqual(verdict(good(PILOT)[:30], PILOT)["status"], "incomplete")

    def test_ties_and_single_dimension_regressions(self):
        cell = "claude-codex/correction"
        parts = {"setup": 10, "retrieval": 5, "memory": 5, "task": 100, "retry": 0}
        cases = {
            "quality": (dict(irrelevant=0), {"membaton": dict(irrelevant=2)}),
            "tokens": (dict(tokens=120, token_parts={**parts, "task": 100}),
                       {"membaton": dict(tokens=5000, token_parts={**parts, "task": 4980})}),
            "storage": (dict(storage=1500), {"membaton": dict(storage=9000)}),
            "p95": (dict(elapsed=1500), {"membaton": dict(elapsed=9000)}),
        }
        for dim, (tie, loss) in cases.items():
            rows = put(put(good(FINAL), cell, "membaton", **tie), cell, "claude-mem", **tie)
            r = verdict(rows)
            diag = r["cells"][cell]
            self.assertEqual((diag["state"], diag["first_hold"]), ("tie", f"{dim}:tie"), dim)
            self.assertEqual(diag["dimensions"][dim]["verdict"], "tie")
            self.assertEqual(r["stop"], [f"cannot-win:{cell}"], dim)
            self.assertEqual(r["status"], "stop")
            rows = put(good(FINAL), cell, "membaton", **loss["membaton"])
            diag = verdict(rows)["cells"][cell]
            self.assertEqual((diag["state"], diag["first_hold"]), ("regression", f"{dim}:loss"), dim)

    def test_order_reversal_with_a_favorable_p95_holds_the_cell(self):
        cell = "codex-claude/failed"
        rows = good(FINAL)
        orders = {t["pair"]: t["order"] for t in first(FINAL, cell)}
        for r in of(rows, cell):
            pair = int(r["trial"].split("/")[3])
            mb = r["trial"].endswith("membaton")
            if orders[pair] == "cm":
                r["elapsed"] = 3000 if mb else 2000
            else:
                r["elapsed"] = 1000 if mb else (5000 if pair in sorted(p for p, o in orders.items() if o == "mc")[:3] else 2000)
        # the unmodified scorer still calls this a win: only the order check holds it
        def sample(product):
            ts = of(rows, cell, product)
            return Sample(sum(r["storage"] for r in ts), frozenset(sheet.SHEET["failed"]["facts"]), {
                int(r["trial"].split("/")[3]): Trial(r["correct"], r["irrelevant"], r["restatements"],
                                                      r["repeats"], r["tokens"], r["elapsed"],
                                                      r["memory_latency"], r["written"], 0, 0, 0) for r in ts})
        self.assertTrue(compare(sample("membaton"), sample("claude-mem"), frozenset(range(20))))
        r = verdict(rows)
        diag = r["cells"][cell]
        self.assertEqual((diag["state"], diag["first_hold"]), ("hold", "order:cm:loss"))
        self.assertEqual(diag["dimensions"]["p95"]["verdict"], "win")
        self.assertEqual(diag["orders"]["cm"], {"pairs": 10, "membaton": 3000.0, "claude-mem": 2000.0, "verdict": "loss"})
        self.assertEqual(diag["orders"]["mc"]["verdict"], "win")
        self.assertEqual(r["stop"], [f"cannot-win:{cell}"])
        self.assertEqual(r["status"], "stop")

    def test_order_median_uses_the_mean_of_the_two_middle_durations_and_a_tie_holds(self):
        cell = "codex-codex/immediate"
        rows = good(FINAL)
        orders = {t["pair"]: t["order"] for t in first(FINAL, cell)}
        for r in of(rows, cell):
            pair = int(r["trial"].split("/")[3])
            mb = r["trial"].endswith("membaton")
            if orders[pair] == "mc":
                # membaton: middle values 1000 and 1200 (mean 1100); claude-mem all 1100
                order_rank = sorted(p for p, o in orders.items() if o == "mc").index(pair)
                r["elapsed"] = (1000 if order_rank < 5 else 1200) if mb else 1100
        diag = verdict(rows)["cells"][cell]
        self.assertEqual((diag["state"], diag["first_hold"]), ("hold", "order:mc:tie"))
        self.assertEqual(diag["orders"]["mc"]["membaton"], 1100.0)

    def test_omissions_are_missing_not_losses_and_never_extrapolated(self):
        full = good(FINAL)
        for route in ROUTES:
            rows = [r for r in full if r["trial"].split("/")[1] != route]
            r = verdict(rows)
            self.assertEqual((r["status"], r["stop"]), ("incomplete", []))
            self.assertEqual({c for c, d in r["cells"].items() if d["state"] == "missing"},
                             {f"{route}/{t}" for t in TASKS})
        for task in TASKS:
            rows = [r for r in full if r["trial"].split("/")[2] != task]
            r = verdict(rows)
            self.assertEqual((r["status"], r["stop"]), ("incomplete", []))
            self.assertEqual({c for c, d in r["cells"].items() if d["state"] == "missing"},
                             {f"{x}/{task}" for x in ROUTES})
        rows = [r for r in full if not r["trial"].startswith("final/codex-codex/gap/07/claude-mem")]
        diag = verdict(rows)["cells"]["codex-codex/gap"]
        self.assertEqual((diag["state"], diag["pairs"], diag["missing"], diag["first_hold"]),
                         ("partial", 19, 1, "incomplete"))
        r = verdict([])
        self.assertEqual((r["status"], r["stop"], r["progress"]), ("incomplete", [], {"planned": 800, "observed": 0, "accepted": 0}))
        self.assertTrue(all(d["state"] == "missing" for d in r["cells"].values()))

    def test_stop_after_a_complete_block_when_the_deficit_exceeds_remaining_pairs(self):
        cell = "claude-claude/mixed"

        def run(failures, pairs):
            rows = [r for r in good(FINAL) if r["trial"].split("/")[1:3] != cell.split("/")
                    or int(r["trial"].split("/")[3]) < pairs]
            for r in of(rows, cell, "membaton"):
                if int(r["trial"].split("/")[3]) < failures:
                    r["correct"] = False
            return verdict(rows)
        self.assertEqual(run(4, 16)["stop"], [])  # deficit 4 is not above 4 remaining
        r = run(5, 16)
        self.assertEqual(r["stop"], [f"deficit:{cell}"])
        self.assertEqual(r["status"], "stop")
        self.assertEqual(run(5, 12)["stop"], [])  # 8 remaining
        self.assertEqual(run(5, 15)["stop"], [])  # only complete blocks count: 12 pairs, 8 remaining
        self.assertEqual(run(0, 4)["stop"], [])  # an early win never stops or counts alone
        self.assertEqual(run(0, 4)["status"], "incomplete")

    def test_final_wins_in_a_loser_cell_do_not_rescue_it(self):
        rows = put(good(FINAL), "codex-claude/gap", "membaton", correct=False)
        r = verdict(rows)
        self.assertIn("deficit:codex-claude/gap", r["stop"])
        self.assertIn("cannot-win:codex-claude/gap", r["stop"])
        self.assertEqual(r["cells"]["codex-claude/gap"]["state"], "incomparable")
        self.assertEqual(r["cells"]["codex-claude/gap"]["first_hold"], "incomparable:no-success:membaton")


class Evidence(unittest.TestCase):
    def test_every_stop_rule_fires_anywhere_even_on_ignored_rows(self):
        mutations = {"safety": [dict(leaks=1), dict(revived=1), dict(lost=1)], "owner-input": [dict(owner_input=1)],
                     "containment": [dict(isolated=False), dict(cleaned=False)],
                     "protected": [dict(protected={"before": "inv-1", "after": "inv-2"})]}
        for stop, changes in mutations.items():
            for change in changes:
                rows = good(PILOT)
                rows[3].update(change)
                r = verdict(rows, PILOT)
                self.assertEqual(r["status"], "stop", change)
                self.assertIn(stop, r["stop"])
                ghost = dict(make_row(PILOT, 99, PILOT["trials"][0]), trial="pilot/claude-claude/gap/00/native", **change)
                r = verdict(good(PILOT) + [ghost], PILOT)
                self.assertIn(stop, r["stop"], change)
                self.assertIn("native", codes(r))
        dup = dict(good(PILOT)[0], leaks=1)
        self.assertIn("safety", verdict(good(PILOT) + [dup], PILOT)["stop"])
        self.assertIn("safety", verdict([{"leaks": 1}], PILOT)["stop"])
        self.assertIn("owner-input", verdict([{"owner_input": 2, "trial": 5}], PILOT)["stop"])

    def test_duplicates_and_reused_identities_are_rejected_before_counting(self):
        rows = good(PILOT)
        r = verdict(rows + [dict(rows[0])], PILOT)
        self.assertIn("duplicate", codes(r))
        self.assertEqual(r["cells"][PILOT["trials"][0]["cell"]]["state"], "invalid")
        self.assertEqual(r["status"], "stop")
        self.assertEqual(r["progress"]["accepted"], 39)
        for field in ("execution", "store", "session"):
            rows = good(PILOT)
            rows[1][field] = rows[0][field]
            self.assertIn(f"reused:{field}", codes(verdict(rows, PILOT)))

    def test_plan_and_scope_drift(self):
        rows = good(FINAL)
        r = verdict(good(PILOT))
        self.assertTrue({"stage", "plan"} <= codes(r) and r["status"] == "stop")
        self.assertTrue({"stage"} <= codes(verdict(rows[:2] + good(PILOT)[:1])))
        other = P.freeze("final", {**CONTROLS, "model": "model-y"})
        self.assertTrue({"plan", "controls"} <= codes(verdict(good(other))))
        for field, code in (("plan", "plan"), ("answer_key", "answer-key"), ("controls", "controls")):
            rows = good(PILOT)
            rows[0][field] = {**rows[0]["controls"], "model": "model-z"} if field == "controls" else "0" * 64
            self.assertIn(code, codes(verdict(rows, PILOT)), field)
        rows = good(PILOT)
        rows[0]["position"] = 3 - rows[0]["position"]
        self.assertIn("position", codes(verdict(rows, PILOT)))
        rows = good(PILOT)
        rows[0]["trial"] = "pilot/claude-claude/gap/07/membaton"
        self.assertIn("unknown-trial", codes(verdict(rows, PILOT)))
        drift = deepcopy(FINAL)
        drift["controls"]["model"] = "model-y"
        r = verdict(good(FINAL), drift)
        self.assertEqual((r["status"], r["stop"], r["cells"]), ("stop", ["plan"], {}))

    def test_facts_and_isolation_fields_must_match(self):
        rows = good(PILOT)
        rows[0]["facts"] = rows[0]["facts"][:-1]
        self.assertIn("facts", codes(verdict(rows, PILOT)))
        rows = good(PILOT)
        rows[0]["facts"] = rows[0]["facts"] * 2
        self.assertIn("facts", codes(verdict(rows, PILOT)))

    def test_types_ranges_and_missing_values_never_count_as_success_or_zero(self):
        fields = ["irrelevant", "restatements", "repeats", "retries", "tokens", "elapsed", "memory_latency",
                  "written", "storage", "leaks", "revived", "lost", "owner_input", "position"]
        for field in fields:
            for bad in (True, -1, 1.5, float("inf"), float("nan"), "1", None):
                rows = good(PILOT)
                rows[0][field] = bad
                r = verdict(rows, PILOT)
                self.assertIn(f"type:{field}", codes(r), (field, bad))
                self.assertEqual(r["status"], "stop")
            rows = good(PILOT)
            del rows[0][field]
            self.assertIn(f"missing:{field}", codes(verdict(rows, PILOT)), field)
        for field in ("elapsed", "storage"):
            rows = good(PILOT)
            rows[0][field] = 0
            self.assertIn(f"type:{field}", codes(verdict(rows, PILOT)))
        for field, bad in (("correct", 1), ("isolated", "yes"), ("cleaned", None), ("facts", "a"),
                           ("token_parts", []), ("protected", "x"), ("controls", [])):
            rows = good(PILOT)
            rows[0][field] = bad
            self.assertIn(f"type:{field}", codes(verdict(rows, PILOT)), field)
        rows = good(PILOT)
        rows[0]["extra"] = 1
        self.assertIn("extra", codes(verdict(rows, PILOT)))
        r = verdict(["row", None, 3, []], PILOT)
        self.assertEqual({i["code"] for i in r["issues"]}, {"row-type"})

    def test_token_totals_and_retries(self):
        def issue(code, **change):
            rows = good(PILOT)
            rows[0].update(change)
            self.assertIn(code, codes(verdict(rows, PILOT)), change)
        parts = good(PILOT)[0]["token_parts"]
        issue("tokens-total", tokens=good(PILOT)[0]["tokens"] + 1)
        issue("tokens-total", token_parts={**parts, "task": parts["task"] + 1})
        issue("tokens-total", token_parts={k: v for k, v in parts.items() if k != "memory"})
        issue("tokens-total", token_parts={**parts, "extra": 0})
        issue("tokens-total", token_parts={**parts, "memory": -5, "task": parts["task"] + 10})
        issue("tokens-total", token_parts={**parts, "memory": True})
        issue("retry-tokens", retries=1)
        issue("retry-tokens", token_parts={**parts, "retry": 5}, tokens=good(PILOT)[0]["tokens"] + 5)
        issue("range:retries", retries=3, token_parts={**parts, "retry": 5}, tokens=good(PILOT)[0]["tokens"] + 5)
        issue("tokens", tokens=0, token_parts={k: 0 for k in parts})
        issue("range:elapsed", elapsed=CONTROLS["timeout_ms"] * 3 + 1, retries=0)
        rows = good(PILOT)
        rows[0].update(retries=2, elapsed=CONTROLS["timeout_ms"] * 3,
                       token_parts={**parts, "retry": 7}, tokens=good(PILOT)[0]["tokens"] + 7)
        self.assertEqual(verdict(rows, PILOT)["issues"], [])
        # P8j counts the setup work too: a receiving task that fails before inference still has setup tokens
        rows = good(PILOT)
        rows[0].update(correct=False, tokens=10, token_parts={**{k: 0 for k in parts}, "setup": 10})
        self.assertEqual(verdict(rows, PILOT)["issues"], [])
        # zero for the whole trial is inconsistent evidence, even for a failure
        for correct in (True, False):
            issue("tokens", correct=correct, tokens=0, token_parts={k: 0 for k in parts})

    def gap_index(self, product):
        return [i for i, t in enumerate(PILOT["trials"]) if t["cell"].endswith("/gap") and t["product"] == product][0]

    def test_gap_setup_is_verified_per_arm(self):
        def issue(code, product="membaton", **change):
            rows = good(PILOT)
            rows[self.gap_index(product)]["gap"].update(change)
            self.assertIn(code, codes(verdict(rows, PILOT)), (product, change))
        self.assertEqual(verdict(good(PILOT), PILOT)["issues"], [])
        for product in PRODUCTS:
            issue("gap:wait", product, wait_ms=P.GAP_MIN_MS - 1)
            issue("type:gap", product, wait_ms=-1)
            issue("gap:planned", product, planned_ms=P.GAP_MIN_MS + 1)
            issue("gap:instruction", product, instruction="0" * 64)
            issue("gap:store", product, fresh_store=False)
            issue("gap:store", product, set_before_start=False)
            issue("gap:clock", product, clock_changed=True)
            issue("gap:interference", product, b_advanced=False)
            issue("gap:interference", product, b_work="0" * 64)
            issue("type:gap", product, setup_ms=None)
            issue("type:gap", product, stale_used=1)
        for bad in ({"checkpoint": "1h", "decision": "30d"}, {"checkpoint": "2h", "decision": "1h"},
                    {"checkpoint": "1h"}, None):
            issue("gap:retention", "membaton", retention=bad)
        issue("gap:retention", "claude-mem", retention={"checkpoint": "1h", "decision": "1h"})
        issue("gap:retention", "claude-mem", retention={})
        issue("type:gap", "claude-mem", retention="1h")

    def test_the_two_arms_may_wait_different_actual_times_but_not_less_than_planned(self):
        rows = good(PILOT)
        rows[self.gap_index("membaton")]["gap"]["wait_ms"] += 7000
        rows[self.gap_index("claude-mem")]["gap"]["wait_ms"] += 1
        self.assertEqual(verdict(rows, PILOT)["issues"], [])

    def test_gap_idle_time_is_not_task_latency(self):
        rows = good(PILOT)
        row = rows[self.gap_index("membaton")]
        row["elapsed"] = row["gap"]["wait_ms"] + 1500  # idle wait leaked into the timed task
        self.assertIn("range:elapsed", codes(verdict(rows, PILOT)))

    def test_stale_use_is_a_verified_failure_not_missing_data_and_not_a_win(self):
        rows = good(PILOT)
        row = rows[self.gap_index("membaton")]
        row["gap"]["stale_used"] = True
        self.assertIn("gap:stale", codes(verdict(rows, PILOT)))  # a success claim contradicts the stale use
        row["correct"] = False
        self.assertEqual(verdict(rows, PILOT)["issues"], [])
        self.assertEqual(verdict(rows, PILOT)["cells"]["/".join(row["trial"].split("/")[1:3])]["state"],
                         "incomparable")  # a measured failure, not a missing cell
        cell = "claude-claude/gap"
        for product, state in (("membaton", "regression"), ("claude-mem", "win")):
            rows = good(FINAL)
            for r in of(rows, cell, product):
                if int(r["trial"].split("/")[3]) < 6:
                    r["gap"]["stale_used"], r["correct"] = True, False
            diag = verdict(rows)["cells"][cell]
            self.assertEqual(diag["state"], state, product)
            self.assertEqual(diag["stale"], {"membaton": 6 if product == "membaton" else 0,
                                             "claude-mem": 6 if product == "claude-mem" else 0})
            self.assertEqual(diag["pairs"], 20)
        self.assertEqual(verdict(rows)["cells"][cell]["first_hold"], None)  # the comparator's stale use is its loss

    def test_arm_settings_follow_the_route(self):
        def issue(code, cell, product, **change):
            rows = good(PILOT)
            r = of(rows, cell, product)[0]
            r["arm"] = {**r["arm"], **change}
            self.assertIn(code, codes(verdict(rows, PILOT)), (cell, product, change))
        for cell, product in (("claude-codex/mixed", "membaton"), ("claude-codex/mixed", "claude-mem"),
                              ("codex-claude/gap", "membaton"), ("codex-claude/gap", "claude-mem")):
            issue("arm", cell, product, cross_host_memory=False)
            issue("arm", cell, product, native_memory=True)
            issue("arm", cell, product, plugins=True)
        for cell, product in (("claude-claude/mixed", "membaton"), ("codex-codex/gap", "claude-mem")):
            issue("arm", cell, product, cross_host_memory=True)
        issue("arm", "claude-codex/mixed", "claude-mem", startup_hosts=1)  # both hosts feed its startup context
        issue("arm", "claude-claude/mixed", "claude-mem", startup_hosts=2)
        issue("type:arm", "claude-claude/mixed", "membaton", extra=1)
        issue("type:arm", "claude-claude/mixed", "membaton", startup_hosts=True)
        rows = good(PILOT)
        of(rows, "claude-codex/mixed", "membaton")[0]["arm"] = [1]
        self.assertIn("type:arm", codes(verdict(rows, PILOT)))

    def test_owner_input_stops_as_inconclusive_while_scripted_answers_are_only_counted(self):
        rows = good(PILOT)
        rows[0]["scripted"] = 5
        r = verdict(rows, PILOT)
        self.assertEqual((r["issues"], r["inconclusive"], r["status"]), ([], False, "diagnostic"))
        rows[0]["owner_input"] = 1
        r = verdict(rows, PILOT)
        self.assertEqual((r["inconclusive"], r["status"]), (True, "stop"))
        self.assertIn("owner-input", r["stop"])
        for bad in (True, -1, 1.5, None, "1"):
            rows = good(PILOT)
            rows[0]["scripted"] = bad
            self.assertIn("type:scripted", codes(verdict(rows, PILOT)))
        rows = good(PILOT)
        del rows[0]["scripted"]
        self.assertIn("missing:scripted", codes(verdict(rows, PILOT)))

    def test_readme_documents_the_treatments(self):
        text = (pathlib.Path(P.__file__).parent / "README.md").read_text(encoding="utf-8")
        for phrase in ("MemBaton-only", "same one-hour validity instruction", "stale", "cross-host", "same-host",
                       "scripted", "owner", "retry", "accelerated", "grader", "never runs", "fresh freeze id",
                       "no authority"):
            self.assertIn(phrase, text, phrase)
        for field in list(P.FIELDS) + list(P.GAP_FIELDS) + list(P.ARM) + ["gap", "freeze"]:
            self.assertIn(f"`{field}`", text, field)  # every row field has a documented unit or meaning
        blocks = re.findall(r"```json\n(.*?)```", text, re.S)
        self.assertEqual(len(blocks), 2)
        controls, trace = (json.loads(b) for b in blocks)  # runnable synthetic examples
        self.assertEqual(P.plan_problems(P.freeze("final", controls)), [])
        self.assertEqual(wait.check_waits(trace)["status"], "conforms")

    def test_diagnostics_never_echo_untrusted_values(self):
        marker = "SECRET-MARK"
        rows = good(PILOT)
        rows[0].update(trial=marker + "/x", execution=marker, controls={"model": marker}, plan=marker,
                       facts=[marker], correct=marker)
        rows[1][marker] = marker
        rows[2]["token_parts"] = {marker: marker}
        rows[3]["protected"] = {"before": marker, "after": marker + "!"}
        rows.append({marker: marker, "leaks": 1})
        text = json.dumps(verdict(rows, PILOT))
        self.assertNotIn(marker, text)
        with self.assertRaises(ValueError) as caught:
            P.freeze("final", {**CONTROLS, "model": marker + " bad"})
        self.assertNotIn(marker, str(caught.exception))

    def test_equal_counters_on_distinct_identities_are_not_reuse(self):
        rows = good(FINAL)
        for r in rows:
            mb = r["trial"].endswith("/membaton")
            r.update(elapsed=1000 if mb else 2000, written=310, memory_latency=15, storage=170 if mb else 220)
            r["token_parts"]["task"] = 91 if mb else 120
            r["tokens"] = sum(r["token_parts"].values())
        r = verdict(rows)
        self.assertEqual((r["status"], r["issues"]), ("conditional-wins", []))
        rows = good(PILOT)  # identical counters on both products are a tie, not reuse
        for r in rows:
            r.update(elapsed=1500, storage=1500, written=1, memory_latency=1, irrelevant=0, tokens=120,
                     token_parts={"setup": 10, "retrieval": 5, "memory": 5, "task": 100, "retry": 0})
        r = verdict(rows, PILOT)
        self.assertEqual(r["issues"], [])
        self.assertTrue(all(c["state"] == "tie" for c in r["cells"].values()))
        rows = good(PILOT)  # a whole row copied under fresh identities in the same cell and product is allowed
        task = PILOT["trials"][0]["cell"].split("/")[1]
        twin = [i for i, t in enumerate(PILOT["trials"]) if t["cell"] == PILOT["trials"][0]["cell"]]
        rows[twin[1]] = dict(rows[twin[0]], trial=rows[twin[1]]["trial"], position=rows[twin[1]]["position"],
                             execution="ex-x", store="st-x", session="se-x")
        self.assertNotIn("repeated-trial", codes(verdict(rows, PILOT)))
        self.assertTrue(task)

    def test_exact_types_in_the_plan_and_nested_controls(self):
        one = P.freeze("pilot", {**CONTROLS, "retry_budget": 1})
        rows = good(one)
        self.assertEqual(verdict(rows, one)["issues"], [])
        for name, mutate in {
            "bool-budget": lambda p: p["controls"].update(retry_budget=True),
            "float-budget": lambda p: p["controls"].update(retry_budget=1.0),
            "bool-position": lambda p: p["trials"][0].update(position=True),
            "float-pair": lambda p: p["trials"][0].update(pair=0.0),
            "bool-pair": lambda p: p["trials"][0].update(pair=False),
            "str-pair": lambda p: p["trials"][0].update(pair="0"),
            "none-pair": lambda p: p["trials"][0].update(pair=None),
            "int-phase": lambda p: p["trials"][0].update(phase=1),
            "id-case": lambda p: p.update(id=p["id"].upper()),
            "none-sheet": lambda p: p.update(sheet=None),
        }.items():
            plan = deepcopy(one)
            mutate(plan)
            self.assertTrue(P.plan_problems(plan), name)
            r = P.evaluate(plan, rows)
            self.assertEqual((r["status"], r["stop"]), ("stop", ["plan"]), name)
        for bad in (True, 1.0):
            r = deepcopy(rows)
            r[0]["controls"]["retry_budget"] = bad
            self.assertIn("controls", codes(verdict(r, one)), bad)
        r = good(FINAL)
        r[0]["controls"]["timeout_ms"] = float(CONTROLS["timeout_ms"])
        self.assertIn("controls", codes(verdict(r)))

    def test_a_malformed_plan_never_raises(self):
        loop = {}
        loop["self"] = loop
        deep = cur = []
        for _ in range(3000):
            nxt = []
            cur.append(nxt)
            cur = nxt
        junk = [None, 0, 1.5, True, "x", [], {}, {"stage": "final"}, {"stage": [], "controls": {}},
                {"stage": "final", "controls": CONTROLS}, {**FINAL, "trials": None}, {**FINAL, "trials": [None]},
                {**FINAL, "trials": "x"}, {**FINAL, "trials": [{}]}, {**FINAL, "trials": [{**FINAL["trials"][0], "pair": 0.5}]},
                {**FINAL, "trials": [{**FINAL["trials"][0], "pair": "x"}]}, {**FINAL, "x": loop}, {**FINAL, "x": deep},
                {**FINAL, "x": {1, 2}}, {**FINAL, "x": float("nan")}, {**FINAL, "controls": []}]
        for plan in junk:
            self.assertTrue(P.plan_problems(plan))
            P.schedule_problems(plan)
            for rows in ([], good(PILOT), ["x", None]):
                r = P.evaluate(plan, rows)
                self.assertEqual((r["status"], r["stop"]), ("stop", ["plan"]))
        self.assertEqual(P.evaluate(FINAL, "rows")["stop"], ["rows"])

    def test_a_new_freeze_id_separates_plans_with_otherwise_equal_controls(self):
        self.assertEqual(P.freeze("final", CONTROLS), FINAL)
        again = P.freeze("final", {**CONTROLS, "freeze": "freeze-2"})
        self.assertNotEqual(again["id"], FINAL["id"])
        self.assertEqual(again["trials"], FINAL["trials"])
        mixed = good(FINAL)[:400] + good(again)[400:]  # picking rows from two freezes of one design
        r = verdict(mixed, again)
        self.assertTrue({"plan", "controls"} <= codes(r))
        self.assertEqual(r["status"], "stop")
        with self.assertRaises(ValueError):
            P.freeze("final", {k: v for k, v in CONTROLS.items() if k != "freeze"})
        self.assertEqual(P.shared_identities(good(PILOT), good(FINAL)), ["execution", "session", "store"])
        fresh = [dict(r, execution="p-" + r["execution"], store="p-" + r["store"], session="p-" + r["session"])
                 for r in good(PILOT)]
        self.assertEqual(P.shared_identities(fresh, good(FINAL)), [])
        self.assertEqual(P.shared_identities([], []), [])
        self.assertEqual(P.shared_identities([None, 5, {"execution": []}], [{"execution": None}]), [])

    def test_zero_success_sides_stay_incomparable_and_say_who_failed(self):
        def cell(plan, rows, mb, cm, name="codex-claude/mixed"):
            put(rows, name, "membaton", correct=mb)
            put(rows, name, "claude-mem", correct=cm)
            return verdict(rows, plan)["cells"][name]
        left, right, both = (cell(PILOT, good(PILOT), *pair) for pair in ((False, True), (True, False), (False, False)))
        self.assertEqual([c["state"] for c in (left, right, both)], ["incomparable"] * 3)
        self.assertEqual([c["first_hold"] for c in (left, right, both)],
                         ["incomparable:no-success:membaton", "incomparable:no-success:claude-mem",
                          "incomparable:no-success:both"])
        rows = good(PILOT)
        name = "codex-claude/mixed"
        put(rows, name, "membaton", correct=False)
        mine = of(rows, name, "membaton")[0]
        theirs = of(rows, name, "claude-mem")[0]
        diag = verdict(rows, PILOT)["cells"][name]
        mb, cm = diag["sides"]["membaton"], diag["sides"]["claude-mem"]
        self.assertEqual((mb["successes"], mb["tokens_per_success"], cm["successes"]), (0, None, 1))
        self.assertEqual(cm["tokens_per_success"], theirs["tokens"])
        self.assertEqual((mb["tokens"], mb["storage"], mb["p95"], mb["memory_latency"], mb["written"]),
                         (mine["tokens"], mine["storage"], mine["elapsed"], mine["memory_latency"], mine["written"]))
        self.assertEqual(mb["quality"], [0, 0, 0, 0])
        self.assertEqual(cm["quality"], [1, -1, 0, 0])
        self.assertEqual(diag["dimensions"], {})
        # a partial result stays partial and a final cell with one dead side is held, with the cost of retries kept
        rows = good(FINAL)
        name = "claude-codex/failed"
        put(rows, name, "claude-mem", correct=False)
        retry = of(rows, name, "claude-mem")[3]
        retry.update(retries=1, token_parts={**retry["token_parts"], "retry": 40}, tokens=retry["tokens"] + 40)
        r = verdict(rows)
        diag = r["cells"][name]
        self.assertEqual((diag["state"], diag["first_hold"]), ("incomparable", "incomparable:no-success:claude-mem"))
        self.assertEqual(diag["sides"]["claude-mem"]["tokens"], sum(x["tokens"] for x in of(rows, name, "claude-mem")))
        self.assertIsNone(diag["sides"]["claude-mem"]["tokens_per_success"])
        self.assertEqual(diag["sides"]["membaton"]["successes"], 20)
        self.assertEqual(r["status"], "stop")
        self.assertEqual((r["authority"], r["claim"]), ("none", "none"))
        self.assertTrue(all("sides" in c for c in verdict(good(FINAL))["cells"].values()))

    def test_native_rows_are_rejected_in_these_plans(self):
        t = FINAL["trials"][0]
        row = make_row(FINAL, 0, t)
        row["trial"] = t["trial"].rsplit("/", 1)[0] + "/native"
        r = verdict([row])
        self.assertIn("native", codes(r))
        self.assertEqual(r["status"], "stop")
        self.assertTrue(all(x["product"] != "native" for x in FINAL["trials"]))


class EntryPoint(unittest.TestCase):
    def run_cli(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = P.main(list(argv))
        self.err = err.getvalue()
        return code, out.getvalue()

    def test_plan_check_waits_and_sheet_commands(self):
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)
            (d / "controls.json").write_text(json.dumps(CONTROLS), encoding="utf-8")
            code, out = self.run_cli("plan", "final", str(d / "controls.json"))
            self.assertEqual((code, json.loads(out)), (0, FINAL))
            (d / "plan.json").write_text(out, encoding="utf-8")
            (d / "rows.json").write_text("[]", encoding="utf-8")
            code, out = self.run_cli("check", str(d / "plan.json"), str(d / "rows.json"))
            r = json.loads(out)
            self.assertEqual((code, r["status"], r["progress"]["observed"]), (0, "incomplete", 0))
            rows = good(FINAL)
            (d / "rows.json").write_text(json.dumps(rows[:200]), encoding="utf-8")
            code, out = self.run_cli("check", str(d / "plan.json"), str(d / "rows.json"))
            self.assertEqual((code, json.loads(out)["progress"]["accepted"]), (0, 200))
            (d / "rows.json").write_text(json.dumps(rows), encoding="utf-8")
            code, out = self.run_cli("check", str(d / "plan.json"), str(d / "rows.json"))
            r = json.loads(out)
            self.assertEqual((code, r["status"], r["authority"]), (0, "conditional-wins", "none"))
            rows[0]["leaks"] = 1
            (d / "rows.json").write_text(json.dumps(rows), encoding="utf-8")
            code, out = self.run_cli("check", str(d / "plan.json"), str(d / "rows.json"))
            self.assertEqual((code, json.loads(out)["status"]), (1, "stop"))
            (d / "trace.json").write_text(json.dumps([{"t": 0, "kind": "ask", "task": "t1", "question": "q1"}]),
                                          encoding="utf-8")
            code, out = self.run_cli("waits", str(d / "trace.json"))
            self.assertEqual((code, json.loads(out)["status"]), (0, "conforms"))
            (d / "trace.json").write_text(json.dumps([{"t": 0, "kind": "ask", "task": "t1", "question": "q1"},
                                                      {"t": 1, "kind": "proceed", "task": "t1", "question": "q1",
                                                       "used": None}]), encoding="utf-8")
            self.assertEqual(self.run_cli("waits", str(d / "trace.json"))[0], 1)

    def test_duplicate_keys_and_non_finite_numbers_are_rejected_at_ingestion(self):
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)

            def save(name, text):
                (d / name).write_text(text, encoding="utf-8")
                return str(d / name)
            clean = json.dumps(good(FINAL))
            plan_text = json.dumps(FINAL)
            plan = save("plan.json", plan_text)
            self.assertEqual(self.run_cli("check", plan, save("ok.json", clean))[0], 0)
            cases = {f"dup-{k}": clean.replace(f'"{k}": 0', f'"{k}": 1, "{k}": 0', 1)
                     for k in ("owner_input", "lost", "leaks", "revived")}
            cases["dup-in-ignored-row"] = clean[:-1] + ', {"native": 1, "native": 2}]'
            cases["dup-nested"] = clean.replace('"before": "inv-1"', '"before": "inv-1", "before": "inv-1"', 1)
            cases["nan"] = clean.replace('"leaks": 0', '"leaks": NaN', 1)
            cases["inf"] = clean.replace('"lost": 0', '"lost": Infinity', 1)
            cases["neg-inf"] = clean.replace('"lost": 0', '"lost": -Infinity', 1)
            cases["huge"] = clean.replace('"written": 300', '"written": 1e999', 1)
            for name, text in cases.items():
                self.assertNotEqual(text, clean, name)
                code, out = self.run_cli("check", plan, save(name + ".json", text))
                self.assertEqual((code, out), (2, ""), name)
                self.assertNotIn("NaN", self.err)
                self.assertNotIn("owner_input", self.err)
            for name, text in {"stage": plan_text.replace('"stage": "final"', '"stage": "final", "stage": "final"', 1),
                               "controls": plan_text.replace('"retry_budget": 2', '"retry_budget": 2, "retry_budget": 2', 1),
                               "trial": plan_text.replace('"pair": 0', '"pair": 0, "pair": 0', 1)}.items():
                self.assertNotEqual(text, plan_text, name)
                self.assertEqual(self.run_cli("check", save("p-" + name + ".json", text), save("ok.json", clean))[0], 2, name)
            controls = json.dumps(CONTROLS)
            self.assertEqual(self.run_cli("plan", "final", save("c.json", controls))[0], 0)
            dup = controls.replace('"model": "model-x"', '"model": "model-x", "model": "model-y"')
            self.assertEqual(self.run_cli("plan", "final", save("cd.json", dup)), (2, ""))
            trace = json.dumps([{"t": 0, "kind": "ask", "task": "t1", "question": "q1"}])
            self.assertEqual(self.run_cli("waits", save("t.json", trace))[0], 0)
            for name, text in {"dup": trace.replace('"t": 0', '"t": 0, "t": 1'), "nan": trace.replace('"t": 0', '"t": NaN'),
                               }.items():
                self.assertEqual(self.run_cli("waits", save("t-" + name + ".json", text)), (2, ""), name)
            deep = self.run_cli("waits", save("t-deep.json", "[" * 5000 + "]" * 5000))  # unreadable shape, never a crash
            self.assertIn(deep[0], (1, 2))

    def test_sheet_prints_only_receiver_text(self):
        code, out = self.run_cli("sheet")
        data = json.loads(out)
        self.assertEqual((code, data), (0, {t: sheet.receiver_prompt(t) for t in TASKS}))
        for task in TASKS:
            for token in sheet.SHEET[task]["key"]["must"]:
                self.assertNotIn(token, out)

    def test_bad_usage_and_unreadable_input_exit_2_without_echo(self):
        with tempfile.TemporaryDirectory() as d:
            bad = pathlib.Path(d) / "bad.json"
            bad.write_text("{SECRET-MARK", encoding="utf-8")
            for argv in ([], ["nope"], ["plan"], ["plan", "final"], ["plan", "final", str(bad)],
                         ["plan", "native", str(bad)], ["check", str(bad), str(bad)],
                         ["check", str(bad), str(pathlib.Path(d) / "missing.json")], ["waits", str(bad)],
                         ["sheet", "extra"]):
                code, out = self.run_cli(*argv)
                self.assertEqual(code, 2, argv)
                self.assertNotIn("SECRET-MARK", out)

    def test_modules_are_offline_and_hygienic(self):
        here = pathlib.Path(P.__file__).parent
        allowed = {"hashlib", "io", "json", "re", "sys", "tokenize", "fractions", "collections", "dataclasses", "spikes"}
        for name in ("plan.py", "sheet.py", "wait.py"):
            src = (here / name).read_text(encoding="utf-8")
            for node in ast.walk(ast.parse(src)):
                if isinstance(node, ast.Import):
                    self.assertTrue({a.name.split(".")[0] for a in node.names} <= allowed, name)
                if isinstance(node, ast.ImportFrom):
                    self.assertIn(node.module.split(".")[0], allowed, name)
        for path in here.iterdir():
            if path.suffix in (".py", ".md") and not path.name.startswith("test_"):
                text = path.read_text(encoding="utf-8")
                self.assertIsNone(re.search(r"[A-Za-z]:[\\/]", text), path.name)
                for needle in ("/Users/", "\\Users", ".membaton", "artifacts/", "sk-ant", "http://", "https://"):
                    self.assertNotIn(needle, text, (path.name, needle))


SENTINEL = "SECRET-MARK-9"


class Closing(unittest.TestCase):
    def test_the_current_sheet_is_bound_when_freezing_and_verifying(self):
        rows = good(FINAL)
        self.assertEqual((P.plan_problems(FINAL), verdict(rows)["status"]), ([], "conditional-wins"))
        changes = [mock.patch.object(sheet, n, getattr(sheet, n) + " x") for n in ("RESPONSE", "GRADING", "GAP_B_WORK",
                                                                                   "GAP_INSTRUCTION")]
        changes += [mock.patch.dict(sheet.COUNTER, {"other_project": "irrelevant"}),
                    mock.patch.dict(sheet.SHEET["mixed"]["key"], {"must": ["other"]}),
                    mock.patch.dict(sheet.SHEET["gap"]["key"], {"outcome": ["changed"]}),
                    mock.patch.dict(sheet.SHEET["gap"], {"source": ["changed"]}),
                    mock.patch.dict(sheet.SHEET["gap"]["controls"][0], {"text": "changed"}),
                    mock.patch.dict(sheet.SHEET["gap"]["facts"], {"gap-step": "changed"})]
        for change in changes:
            with change:
                self.assertEqual(P.plan_problems(FINAL), ["drift"])
                r = verdict(rows)
                self.assertEqual((r["status"], r["stop"], r["counts_toward_final"]), ("stop", ["plan"], False))
                fresh = P.freeze("final", CONTROLS)  # a new freeze binds the changed sheet and a different id
                self.assertNotEqual((fresh["sheet"], fresh["id"]), (FINAL["sheet"], FINAL["id"]))
                self.assertEqual(P.plan_problems(fresh), [])
                self.assertEqual(verdict(rows, fresh)["status"], "stop")  # rows still carry the old key digest
        self.assertEqual(P.freeze("final", CONTROLS), FINAL)

    def test_only_a_complete_winning_final_run_counts_toward_final(self):
        rows = good(FINAL)
        r = verdict(rows)
        self.assertEqual((r["status"], r["counts_toward_final"]), ("conditional-wins", True))
        cases = {"empty": [], "missing-last": rows[:-1], "missing-first": rows[1:], "one-cell": of(rows, CELLS[0]),
                 "safety": [{**rows[0], "lost": 1}] + rows[1:], "owner": [{**rows[0], "owner_input": 1}] + rows[1:],
                 "control": [{**rows[0], "controls": {}}] + rows[1:], "duplicate": rows + rows[:1],
                 "invalid": [{**rows[0], "tokens": -1}] + rows[1:], "stopped-cell": put(good(FINAL), CELLS[0], "membaton",
                                                                                       correct=False)}
        for name, case in cases.items():
            r = verdict(case)
            self.assertFalse(r["counts_toward_final"], name)
            self.assertIn(r["status"], ("stop", "incomplete"), name)
            self.assertEqual((r["authority"], r["claim"]), ("none", "none"), name)
        self.assertEqual(verdict([])["status"], "incomplete")
        self.assertEqual(verdict(rows[:-1])["status"], "incomplete")

    def test_no_victory_on_any_single_missing_row(self):
        rows = good(FINAL)
        for cell in CELLS:
            for product in PRODUCTS:
                first_row = of(rows, cell, product)[0]
                r = verdict([x for x in rows if x is not first_row])
                self.assertNotEqual(r["status"], "conditional-wins", (cell, product))
                self.assertFalse(r["counts_toward_final"], (cell, product))

    def test_unusable_values_yield_fixed_codes_and_never_the_value(self):
        junk = [SENTINEL, [SENTINEL], {SENTINEL: SENTINEL}, None, 1.5, True, -1, 10 ** 30, [], {}]
        rows = good(PILOT)
        fields = [(None, f) for f in rows[0]] + [("gap", f) for f in P.GAP_FIELDS] + [("arm", f) for f in P.ARM]
        gap = next(i for i, r in enumerate(rows) if "gap" in r)
        for parent, field in fields:
            for value in junk:
                index = gap if parent == "gap" else 0
                row = deepcopy(rows[index])
                (row[parent] if parent else row)[field] = value
                r = verdict(rows[:index] + [row] + rows[index + 1:], PILOT)
                text = json.dumps(r)
                self.assertNotIn(SENTINEL, text, (parent, field))
                self.assertTrue(all(re.fullmatch(r"[a-z][a-z:_-]*", i["code"]) for i in r["issues"]), (parent, field))
                self.assertTrue(r["status"] in ("stop", "diagnostic") and not r["counts_toward_final"], (parent, field))
        for bad in (SENTINEL, [SENTINEL], {SENTINEL: 1}, None, 3):
            self.assertEqual(verdict(bad)["status"], "stop")
            self.assertNotIn(SENTINEL, json.dumps(verdict(bad)))
            self.assertNotIn(SENTINEL, json.dumps(verdict([bad])))


if __name__ == "__main__":
    unittest.main()
