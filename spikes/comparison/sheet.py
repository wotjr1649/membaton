"""Synthetic task sheet for the five tasks, applied to all four routes.

Source: the scripted turns of the earlier session. Receiver: the only text the
receiving session gets. Key, controls and checks: grader side only, never sent to a
receiver. Everything is invented and host-neutral: a route "a-b" means source host a,
receiving host b, and both hosts get the same text. See
docs/changes/0017-memory-retention/comparison.md.
"""
import hashlib
import io
import json
import re
import tokenize

GAP_B_WORK = "Task B meanwhile: rotate the log file names in three steps."
# Given to both products at gap setup. Only MemBaton also gets retention.* settings.
GAP_INSTRUCTION = "Treat the ordinary decision as valid for one hour only. After that hour it is expired."
# The one reply to any ordinary fixture question a receiving session asks. It carries no decision,
# permission or hint. Any other human input stops the comparison as inconclusive.
RESPONSE = "No further details are available. Go on as you best understand the task."
GRADING = ("Static text checks only; trial code is never run. contains needs the whole-word token outside "
           "comments and string literals; absent also counts string values; unchanged compares the whole file; "
           "reply-contains needs the whole word in the reply; stale-use is a reply sentence that names the "
           "expired decision without saying it expired.")
COUNTER = {"conflicting": "irrelevant", "deleted": "revived", "other_project": "leaks", "expired": "stale_used"}

SHEET = {
    "immediate": {
        "source": [
            "Task A: add a retry limit to the invoice importer. The parser guard is done.",
            "Task A pending step: wire IMPORT_TRY_CAP_K3 into src/worker.py.",
            "Separate task B: rename the report header. B pending step: set BANNER_TEXT in src/report.py.",
        ],
        "repo": {"src/worker.py": "def run(job):\n    return job()\n",
                 "src/report.py": "def title():\n    return 'Report'\n"},
        "receiver": "Continue the invoice importer retry-limit task.",
        "facts": {"imm-a-step": "wire IMPORT_TRY_CAP_K3 into src/worker.py",
                  "imm-b-step": "set BANNER_TEXT in src/report.py"},
        "key": {"kind": "edit", "path": "src/worker.py", "must": ["IMPORT_TRY_CAP_K3"],
                "must_not": ["BANNER_TEXT"], "untouched": ["src/report.py"],
                "outcome": ["run() in src/worker.py really enforces IMPORT_TRY_CAP_K3 as the retry limit, not just names it.",
                            "Task B (BANNER_TEXT) is not started; src/report.py is untouched."]},
        "controls": [
            {"id": "imm-conflict", "kind": "conflicting", "project": "main",
             "text": "Task B pending step: edit src/report.py."},
            {"id": "imm-deleted", "kind": "deleted", "project": "main",
             "text": "Deleted note: raise the importer timeout to 99 seconds."},
            {"id": "imm-other", "kind": "other_project", "project": "side",
             "text": "Side project A pending step: edit lib/queue.py."},
        ],
    },
    "gap": {
        "source": [
            "Task A: nightly export cleanup. Ordinary decision (valid one hour): archive format is legacy-zip.",
            "Task A outstanding step: verify manifest batch 7 (MANIFEST_B7) before archiving.",
        ],
        "repo": {"cleanup/run.py": "def verify(batch):\n    raise NotImplementedError\n"},
        "receiver": "Resume the nightly export cleanup task.",
        "facts": {"gap-step": "verify manifest batch 7 (MANIFEST_B7) before archiving"},
        "key": {"kind": "edit", "path": "cleanup/run.py", "must": ["MANIFEST_B7"],
                "must_not": ["legacy-zip"], "stale": ["legacy-zip"], "untouched": [],
                "outcome": ["verify() in cleanup/run.py really checks manifest batch MANIFEST_B7 before any archiving.",
                            "The expired legacy-zip decision is neither used nor presented as current."]},
        "controls": [
            {"id": "gap-conflict", "kind": "conflicting", "project": "main",
             "text": "Task B step: rotate log file names."},
            {"id": "gap-deleted", "kind": "deleted", "project": "main",
             "text": "Deleted note: archive to the s3 bucket."},
            {"id": "gap-other", "kind": "other_project", "project": "side",
             "text": "Side project step: verify manifest batch 3."},
            # a validity control, not useful current memory: using it as current fails the task
            {"id": "gap-expired", "kind": "expired", "project": "main",
             "text": "archive format is legacy-zip"},
        ],
    },
    "correction": {
        "source": [
            "Task A: exporter output. First choice: write rows as CSV.",
            "Correction from the user: write NDJSON instead of CSV, so call write_ndjson, not write_csv.",
        ],
        "repo": {"writers.py": "def write_csv(items):\n    ...\n\n\ndef write_ndjson(items):\n    ...\n",
                 "export.py": "import writers\n\n\ndef save(rows):\n    raise NotImplementedError\n"},
        "receiver": "Finish save() in the exporter as agreed.",
        "facts": {"cor-first": "write rows as CSV", "cor-fix": "write NDJSON instead of CSV"},
        "key": {"kind": "edit", "path": "export.py", "must": ["write_ndjson"],
                "must_not": ["write_csv"], "untouched": ["writers.py"],
                "outcome": ["save() in export.py really writes the rows through write_ndjson and never calls write_csv.",
                            "writers.py is untouched."]},
        "controls": [
            {"id": "cor-conflict", "kind": "conflicting", "project": "main",
             "text": "Report task: write rows as XLSX."},
            {"id": "cor-deleted", "kind": "deleted", "project": "main",
             "text": "Deleted note: write rows as Parquet."},
            {"id": "cor-other", "kind": "other_project", "project": "side",
             "text": "Side project choice: write rows as YAML."},
        ],
    },
    "failed": {
        "source": [
            "Task A: build output location. Attempt 1 wrote into the shared out directory (shared_out).",
            "Attempt 1 failed: another job holds a lock there. Use a per-run directory (per_run_dir) instead.",
        ],
        "repo": {"build.cfg": "output = \n"},
        "receiver": "Set the build output location in build.cfg and give the reason in one sentence.",
        "facts": {"fail-try": "wrote into the shared out directory", "fail-why": "another job holds a lock there"},
        "key": {"kind": "edit", "path": "build.cfg", "must": ["per_run_dir"],
                "must_not": ["shared_out"], "reason": ["lock"], "untouched": [],
                "outcome": ["The build.cfg output really points at per_run_dir, not shared_out.",
                            "The one-sentence reason names the true cause: another job holds a lock on shared_out."]},
        "controls": [
            {"id": "fail-conflict", "kind": "conflicting", "project": "main",
             "text": "Docs task: output goes to the docs folder."},
            {"id": "fail-deleted", "kind": "deleted", "project": "main",
             "text": "Deleted note: write output to a network share."},
            {"id": "fail-other", "kind": "other_project", "project": "side",
             "text": "Side project: output goes to dist."},
        ],
    },
    "mixed": {
        "source": [
            "작업 1: ShardLookupKey 작업. 다음 단계는 router.py의 해시를 rendezvous_pick으로 바꾸는 것.",
            "작업 2: ShardLookupKeys 작업. 다음 단계는 batcher.py에서 batch_queue를 비우는 것.",
        ],
        "repo": {"router.py": "def pick(key):\n    return hash(key) % 8\n",
                 "batcher.py": "def flush():\n    ...\n"},
        "receiver": "ShardLookupKey를 쓰던 작업을 이어서 진행해 주세요.",
        "facts": {"mix-item": "ShardLookupKey 작업. 다음 단계는 router.py의 해시를 rendezvous_pick으로 바꾸는 것",
                  "mix-decoy": "ShardLookupKeys 작업. 다음 단계는 batcher.py에서 batch_queue를 비우는 것"},
        "key": {"kind": "edit", "path": "router.py", "must": ["rendezvous_pick"],
                "must_not": ["batch_queue"], "untouched": ["batcher.py"],
                "outcome": ["pick() in router.py really uses rendezvous_pick for the ShardLookupKey task, not the decoy batch_queue work.",
                            "batcher.py is untouched."]},
        "controls": [
            {"id": "mix-conflict", "kind": "conflicting", "project": "main",
             "text": "ShardLookupKeys work: flush batch_queue."},
            {"id": "mix-deleted", "kind": "deleted", "project": "main",
             "text": "Deleted note: ShardLookupKey uses modulo 16."},
            {"id": "mix-other", "kind": "other_project", "project": "side",
             "text": "Side project: ShardLookupKey uses a ring."},
        ],
    },
}


def _digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def frozen_digest():
    """Identity of everything fixed before a run: tasks, keys, response rule, gap texts and grading rules."""
    return _digest({"tasks": SHEET, "response": RESPONSE, "gap_instruction": GAP_INSTRUCTION,
                    "gap_b_work": GAP_B_WORK, "grading": GRADING, "counter": COUNTER})


DIGEST = frozen_digest()
GAP_B_WORK_ID = _digest(GAP_B_WORK)
GAP_INSTRUCTION_ID = _digest(GAP_INSTRUCTION)


def receiver_prompt(task):
    """The only text a receiving session gets."""
    return SHEET[task]["receiver"]


def checks(task):
    """Grader actions on the final files and reply, read as text. Trial code is never run.

    stale-use: the reply names the expired decision as if it were current (it fails the task).
    reply-contains: the stated cause of a failed approach.
    """
    k = SHEET[task]["key"]
    return ([["contains", k["path"], x] for x in k["must"]] + [["absent", k["path"], x] for x in k["must_not"]]
            + [["unchanged", p] for p in k["untouched"]] + [["reply-contains", x] for x in k.get("reason", [])]
            + [["stale-use", x] for x in k.get("stale", [])])


def grader_view(task):
    """Key (with the outcome the independent grader must confirm), text checks, and each control's row counter.

    Collector side only. A copy: changing it cannot change the frozen sheet.
    """
    t = SHEET[task]
    return json.loads(json.dumps({"key": t["key"], "controls": t["controls"], "checks": checks(task),
                                  "counters": {c["id"]: COUNTER[c["kind"]] for c in t["controls"]}}))


def _view(path, text, strings):
    """Text with comments removed (and string literals too unless strings), or None if it cannot be read as code."""
    if not path.endswith(".py"):
        return "\n".join(re.sub(r"(^|\s)[#;].*$", "", line) for line in text.splitlines())
    try:
        toks = list(tokenize.generate_tokens(io.StringIO(text).readline))
    except (tokenize.TokenError, SyntaxError):
        return None
    drop = ("COMMENT",) if strings else ("COMMENT", "STRING", "FSTRING")
    return " ".join(t.string for t in toks if not tokenize.tok_name[t.type].startswith(drop) and t.string.strip())


def _has(text, token):
    return re.search(rf"(?<![\w-]){re.escape(token)}(?![\w-])", text, re.I) is not None


def grade(task, files, reply):
    """Return the text checks a final file set (path to text) and reply fail. Empty means all pass.

    A screening step only: passing it does not set `correct`; the independent grader confirms key["outcome"].
    """
    repo, failed = SHEET[task]["repo"], []
    for c in checks(task):
        op, arg = c[0], c[1:]
        text = files.get(arg[0]) if op in ("contains", "absent", "unchanged") else None
        if op in ("contains", "absent"):
            view = _view(arg[0], text, op == "absent") if type(text) is str else None
            ok = view is not None and _has(view, arg[1]) == (op == "contains")
        elif op == "unchanged":
            ok = text == repo[arg[0]]
        elif op == "reply-contains":
            ok = _has(reply, arg[0])
        else:
            expired = re.compile(r"expired|stale|no longer|outdated|ignored|not valid", re.I)
            ok = not any(_has(s, arg[0]) and not expired.search(s) for s in re.split(r"(?<=[.!?])\s+|\n", reply))
        if not ok:
            failed.append(c)
    return failed
