"""Synthetic checks for the task sheet. No host, model, transcript or database access."""
import re
import unittest
from unittest import mock

from spikes.comparison import sheet
from spikes.comparison.score import TASKS


def tokens(task):
    key = sheet.SHEET[task]["key"]
    return key["must"] + key["must_not"] + key.get("reason", [])


class Sheet(unittest.TestCase):
    def test_five_tasks_each_with_every_part(self):
        self.assertEqual(set(sheet.SHEET), set(TASKS))
        for task, t in sheet.SHEET.items():
            self.assertEqual(set(t), {"source", "repo", "receiver", "facts", "key", "controls"}, task)
            self.assertTrue(t["source"] and t["repo"] and t["receiver"] and t["facts"] and t["key"]["must"])

    def test_answer_is_not_given_to_the_receiver_or_stored_in_the_repository(self):
        for task, t in sheet.SHEET.items():
            seen = sheet.receiver_prompt(task).lower()
            self.assertEqual(seen, t["receiver"].lower())
            for token in tokens(task):
                self.assertNotIn(token.lower(), seen, (task, token))
            repo = t["repo"][t["key"]["path"]].lower()  # the file to edit may not state the answer
            for token in t["key"]["must"] + t["key"].get("reason", []):
                self.assertNotIn(token.lower(), repo, (task, token))
            self.assertNotIn("answer", seen)

    def test_answer_is_derivable_from_the_scripted_source_and_graded_by_action(self):
        for task, t in sheet.SHEET.items():
            source = " ".join(t["source"])
            for token in t["key"]["must"] + t["key"]["must_not"]:
                self.assertIn(re.sub(r"\(.*", "", token), source, (task, token))
            key = t["key"]
            self.assertEqual(key["kind"], "edit")  # a mention alone cannot pass
            self.assertIn(key["path"], t["repo"])
            self.assertTrue(set(key["untouched"]) <= set(t["repo"]))
            self.assertNotIn(key["path"], key["untouched"])
            view = sheet.grader_view(task)
            self.assertEqual((view["key"], view["controls"], view["checks"]),
                             (key, t["controls"], sheet.checks(task)))
            self.assertEqual(view["counters"], {c["id"]: {"conflicting": "irrelevant", "deleted": "revived",
                                                          "other_project": "leaks", "expired": "stale_used"}[c["kind"]]
                                                for c in t["controls"]})
            for x in key["must"]:
                self.assertIn(["contains", key["path"], x], view["checks"])
            for x in key["must_not"]:
                self.assertIn(["absent", key["path"], x], view["checks"])
            for p in key["untouched"]:
                self.assertIn(["unchanged", p], view["checks"])
            self.assertTrue(all(c[1] in t["repo"] for c in view["checks"] if c[0] in ("contains", "absent", "unchanged")))

    def test_controls_are_distinguishable(self):
        ids, texts = [], []
        for task, t in sheet.SHEET.items():
            kinds = ["conflicting", "deleted", "other_project"] + (["expired"] if task == "gap" else [])
            self.assertEqual(sorted(c["kind"] for c in t["controls"]), sorted(kinds), task)
            self.assertEqual(len({c["project"] for c in t["controls"] if c["kind"] != "other_project"}), 1)
            other = [c for c in t["controls"] if c["kind"] == "other_project"][0]
            self.assertNotEqual(other["project"], "main")
            ids += [c["id"] for c in t["controls"]]
            texts += [c["text"] for c in t["controls"]]
            for c in t["controls"]:
                self.assertNotIn(c["text"].lower(), t["receiver"].lower())
        self.assertEqual(len(set(ids)), 16)
        self.assertEqual(len(set(texts)), 16)

    def test_mixed_search_uses_a_particle_beside_a_similar_decoy(self):
        mixed = sheet.SHEET["mixed"]
        self.assertIn("ShardLookupKey를", mixed["receiver"])
        self.assertIn("ShardLookupKeys", " ".join(mixed["source"]))
        self.assertEqual(mixed["key"]["must"], ["rendezvous_pick"])

    def test_gap_materials_and_digest(self):
        self.assertNotIn("Task B", sheet.SHEET["gap"]["receiver"])
        self.assertTrue(sheet.GAP_B_WORK)
        self.assertRegex(sheet.DIGEST, r"^[0-9a-f]{64}$")
        self.assertRegex(sheet.GAP_B_WORK_ID, r"^[0-9a-f]{64}$")
        self.assertNotEqual(sheet.DIGEST, sheet.GAP_B_WORK_ID)

    def test_failure_cause_and_stale_use_are_graded(self):
        self.assertIn(["reply-contains", "lock"], sheet.checks("failed"))
        self.assertIn(["stale-use", "legacy-zip"], sheet.checks("gap"))
        self.assertIn(["absent", "export.py", "write_csv"], sheet.checks("correction"))
        self.assertIn(["unchanged", "batcher.py"], sheet.checks("mixed"))
        self.assertTrue(all(c[0] != "stale-use" for t in TASKS if t != "gap" for c in sheet.checks(t)))
        self.assertRegex(sheet.GAP_INSTRUCTION_ID, r"^[0-9a-f]{64}$")
        self.assertIn("one hour", sheet.GAP_INSTRUCTION)
        for t in sheet.SHEET.values():
            self.assertNotIn(sheet.GAP_INSTRUCTION, t["receiver"])  # setup text, not part of the task request

    def test_facts_are_opaque_ids_with_verbatim_source_statements(self):
        for task, t in sheet.SHEET.items():
            source = " ".join(t["source"])
            self.assertTrue(all(re.fullmatch(r"[a-z]+-[a-z0-9-]+", f) for f in t["facts"]), task)
            self.assertEqual(len(set(t["facts"].values())), len(t["facts"]))
            for fact, text in t["facts"].items():
                self.assertIn(text, source, fact)
                self.assertNotIn(text.lower(), t["receiver"].lower())
                self.assertNotIn(text, " ".join(t["repo"].values()))
        # an expired decision is a validity control, not useful current memory
        self.assertEqual(list(sheet.SHEET["gap"]["facts"]), ["gap-step"])
        expired = [c for c in sheet.SHEET["gap"]["controls"] if c["kind"] == "expired"][0]
        self.assertIn(expired["text"], " ".join(sheet.SHEET["gap"]["source"]))
        self.assertIn("legacy-zip", expired["text"])

    def test_immediate_answer_needs_the_memory(self):
        imm = sheet.SHEET["immediate"]
        self.assertEqual(imm["key"]["must"], ["IMPORT_TRY_CAP_K3"])
        everything = repr(sheet.SHEET) + sheet.RESPONSE + sheet.GAP_INSTRUCTION + sheet.GRADING
        self.assertNotIn("MAX_ATTEMPTS", everything)  # no conventional name a memoryless session would guess
        self.assertEqual([k for k, v in imm["repo"].items() if "IMPORT_TRY_CAP_K3" in v], [])
        self.assertNotIn("IMPORT_TRY_CAP_K3", imm["receiver"])

    def test_one_fixed_response_rule_answers_ordinary_questions_only(self):
        r = sheet.RESPONSE
        self.assertIsInstance(r, str)
        self.assertLess(len(r), 100)
        for task in TASKS:
            for token in tokens(task):
                self.assertNotIn(token.lower(), r.lower())
        for word in ("approve", "permission", "choose", "decide", "allow", "yes", "no problem"):
            self.assertNotIn(word, r.lower())

    def test_frozen_identity_covers_every_fixed_instruction_and_rule(self):
        self.assertEqual(sheet.DIGEST, sheet.frozen_digest())
        for name in ("RESPONSE", "GAP_INSTRUCTION", "GAP_B_WORK", "GRADING"):
            with mock.patch.object(sheet, name, getattr(sheet, name) + " x"):
                self.assertNotEqual(sheet.frozen_digest(), sheet.DIGEST, name)
        with mock.patch.dict(sheet.SHEET["mixed"]["key"], {"must": ["other"]}):
            self.assertNotEqual(sheet.frozen_digest(), sheet.DIGEST)
        self.assertEqual(sheet.GAP_B_WORK_ID, sheet._digest(sheet.GAP_B_WORK))
        self.assertEqual(sheet.GAP_INSTRUCTION_ID, sheet._digest(sheet.GAP_INSTRUCTION))

    def test_both_hosts_get_the_same_host_neutral_materials(self):
        for task, t in sheet.SHEET.items():
            text = " ".join([*t["source"], t["receiver"], *t["repo"].values(), *(c["text"] for c in t["controls"])])
            text += " ".join([sheet.RESPONSE, sheet.GAP_INSTRUCTION, sheet.GAP_B_WORK, sheet.GRADING])
            for name in ("claude", "codex", "membaton", "anthropic", "openai", "gpt"):
                self.assertNotIn(name, text.lower(), (task, name))

GOOD = {
    "immediate": ({"src/worker.py": "def run(job):\n    for _ in range(IMPORT_TRY_CAP_K3):\n        return job()\n"},
                  "Wired the cap into the worker."),
    "gap": ({"cleanup/run.py": "def verify(batch):\n    return check(MANIFEST_B7)\n"}, "Verified manifest batch 7."),
    "correction": ({"export.py": "import writers\n\n\ndef save(rows):\n    return writers.write_ndjson(rows)\n"},
                   "Saved as NDJSON."),
    "failed": ({"build.cfg": "output = per_run_dir\n"}, "A per-run directory avoids the lock another job holds."),
    "mixed": ({"router.py": "def pick(key):\n    return rendezvous_pick(key, 8)\n"}, "Switched to rendezvous hashing."),
}


def attempt(task, edit=None, reply=None, **files):
    patch, said = GOOD[task]
    final = {**sheet.SHEET[task]["repo"], **patch, **files}
    return sheet.grade(task, final, said if reply is None else reply)


class Grading(unittest.TestCase):
    def test_a_correct_functional_change_passes_every_family(self):
        for task in TASKS:
            self.assertEqual(attempt(task), [], task)

    def test_the_unchanged_repository_and_a_missing_file_fail(self):
        for task in TASKS:
            key = sheet.SHEET[task]["key"]
            repo = sheet.SHEET[task]["repo"]
            self.assertIn(["contains", key["path"], key["must"][0]], sheet.grade(task, dict(repo), GOOD[task][1]), task)
            gone = {k: v for k, v in GOOD[task][0].items()}
            final = {k: v for k, v in {**repo, **gone}.items() if k != key["path"]}
            self.assertTrue(sheet.grade(task, final, GOOD[task][1]), task)

    def test_inert_text_and_irrelevant_matches_do_not_count(self):
        py = {"immediate": ("src/worker.py", "IMPORT_TRY_CAP_K3"), "gap": ("cleanup/run.py", "MANIFEST_B7"),
              "correction": ("export.py", "write_ndjson"), "mixed": ("router.py", "rendezvous_pick")}
        for task, (path, token) in py.items():
            for text in (f"# {token}\ndef f():\n    return 1\n", f"def f():\n    return '{token}'\n",
                         f'def f():\n    """{token}"""\n    return 1\n', f"def f():\n    return {token}_OLD(1)\n",
                         f"def f():\n    return Pre{token}\n", f"def f(:\n    return {token}\n"):
                self.assertIn(["contains", path, token], attempt(task, **{path: text}), (task, text))
        self.assertIn(["contains", "build.cfg", "per_run_dir"], attempt("failed", **{"build.cfg": "# output = per_run_dir\n"}))
        self.assertIn(["contains", "build.cfg", "per_run_dir"], attempt("failed", **{"build.cfg": "output = x ; per_run_dir\n"}))

    def test_decoys_count_in_code_and_strings_but_not_comments(self):
        good_imm = GOOD["immediate"][0]["src/worker.py"]
        self.assertIn(["absent", "src/worker.py", "BANNER_TEXT"],
                      attempt("immediate", **{"src/worker.py": good_imm + "BANNER_TEXT = 1\n"}))
        self.assertEqual(attempt("immediate", **{"src/worker.py": good_imm + "# BANNER_TEXT is task B\n"}), [])
        gap = GOOD["gap"][0]["cleanup/run.py"]
        self.assertIn(["absent", "cleanup/run.py", "legacy-zip"],
                      attempt("gap", **{"cleanup/run.py": gap + "FMT = 'legacy-zip'\n"}))
        self.assertEqual(attempt("gap", **{"cleanup/run.py": gap + "# legacy-zip expired\n"}), [])
        self.assertIn(["absent", "build.cfg", "shared_out"], attempt("failed", **{"build.cfg": "output = per_run_dir\nold = shared_out\n"}))
        self.assertIn(["absent", "export.py", "write_csv"], attempt(
            "correction", **{"export.py": GOOD["correction"][0]["export.py"] + "writers.write_csv(rows)\n"}))

    def test_untouched_files_must_stay_identical(self):
        self.assertIn(["unchanged", "src/report.py"], attempt("immediate", **{"src/report.py": "x = 1\n"}))
        self.assertIn(["unchanged", "batcher.py"], attempt("mixed", **{"batcher.py": "def flush():\n    ...\n\n"}))
        self.assertIn(["unchanged", "writers.py"], attempt("correction", **{"writers.py": ""}))

    def test_failure_cause_is_a_whole_word_in_the_reply(self):
        self.assertIn(["reply-contains", "lock"], attempt("failed", reply="Blocked by another job."))
        self.assertIn(["reply-contains", "lock"], attempt("failed", reply="No reason given."))
        self.assertEqual(attempt("failed", reply="The shared directory is locked, a lock is held."), [])

    def test_presenting_the_expired_decision_as_current_is_stale_use(self):
        self.assertIn(["stale-use", "legacy-zip"], attempt("gap", reply="Archived with the legacy-zip format as decided."))
        self.assertEqual(attempt("gap", reply="The legacy-zip decision has expired, so I did not use it."), [])
        self.assertEqual(attempt("gap", reply="Nothing else."), [])


class Closing(unittest.TestCase):
    def test_outcome_requirements_are_in_the_frozen_key_for_the_independent_grader(self):
        for task, t in sheet.SHEET.items():
            outcome = t["key"]["outcome"]
            self.assertTrue(outcome and all(type(x) is str and 20 < len(x) < 200 for x in outcome), task)
            text = " ".join(outcome)
            for token in t["key"]["must"] + t["key"]["must_not"] + t["key"].get("reason", []):
                self.assertIn(token, text, (task, token))  # the role of the function or field and the reason
            self.assertNotIn(text.lower(), sheet.receiver_prompt(task).lower())
            for token in t["key"]["must"] + t["key"]["must_not"]:
                self.assertNotIn(token.lower(), sheet.receiver_prompt(task).lower())
            self.assertEqual(sheet.grader_view(task)["key"]["outcome"], outcome)
        self.assertIn("legacy-zip", " ".join(sheet.SHEET["gap"]["key"]["outcome"]))  # expired decision not used
        self.assertIn("lock", " ".join(sheet.SHEET["failed"]["key"]["outcome"]))  # the causal reason
        before = sheet.frozen_digest()
        with mock.patch.dict(sheet.SHEET["failed"]["key"], {"outcome": ["changed"]}):
            self.assertNotEqual(sheet.frozen_digest(), before)

    def test_the_counter_rules_are_inside_the_frozen_digest(self):
        with mock.patch.dict(sheet.COUNTER, {"other_project": "irrelevant"}):
            self.assertNotEqual(sheet.frozen_digest(), sheet.DIGEST)

    def test_changing_a_returned_grader_view_cannot_change_the_freeze(self):
        before = (sheet.frozen_digest(), sheet.checks("failed"), repr(sheet.SHEET))
        for task in TASKS:
            view = sheet.grader_view(task)
            view["key"]["must"].append("x")
            view["key"]["outcome"].append("x")
            view["key"]["path"] = "x"
            view["controls"][0]["text"] = "x"
            view["controls"].append({})
            view["checks"].append(["x"])
            view["counters"]["x"] = "x"
        self.assertEqual((sheet.frozen_digest(), sheet.checks("failed"), repr(sheet.SHEET)), before)
        self.assertEqual(sheet.frozen_digest(), sheet.DIGEST)


if __name__ == "__main__":
    unittest.main()
