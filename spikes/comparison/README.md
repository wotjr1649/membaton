# Offline comparison tools (0017 P8j)

Standard-library Python. These tools read JSON files you name and print JSON. A passing result carries
no authority: it only shows that supplied synthetic or collected rows are consistent. The tools never run a host,
model, trial code or network call, and a verdict grants no superiority, native-memory, release, run or
general-development authority. Real run data, measurements and reports belong in the ignored private artifacts
folder, not here. Run from the repository root with `python -B`.

| Command | Reads | Prints |
| --- | --- | --- |
| `-m spikes.comparison.plan sheet` | nothing | the receiving request per task (never the key) |
| `-m spikes.comparison.plan plan pilot\|final CONTROLS.json` | opaque ids and integer limits | the frozen schedule |
| `-m spikes.comparison.plan check PLAN.json ROWS.json` | the plan and normalized rows | per-cell diagnosis and stop reasons |
| `-m spikes.comparison.plan waits TRACE.json` | a synthetic decision-wait trace | the U147 continuity check |

Exit codes: 0 report produced, 1 stop reason or wait violation, 2 unusable input. Input JSON with a duplicated
key anywhere, a non-finite number (NaN, Infinity, 1e999) or unreadable text is rejected with a generic message
that never repeats the input.

## Runnable synthetic examples

Controls (every value is an opaque id or an integer; limits are milliseconds and a retry count). The collector
must use a fresh freeze id for every plan it freezes, pilot and final alike. The tool is deterministic and never
generates one, so equal controls give an equal plan and rows from two freezes of one design cannot be mixed.

```json
{"candidate": "build-c", "comparator": "build-m", "model": "model-x", "machine": "machine-1",
 "settings": "settings-1", "dataset": "dataset-1", "accounting": "acct-1", "freeze": "freeze-1",
 "timeout_ms": 600000, "retry_budget": 2}
```

Decision-wait trace (times are milliseconds on one clock; `wait` events carry the interval they verify):

```json
[{"t": 0, "kind": "ask", "task": "t1", "question": "q1"},
 {"t": 500, "kind": "wait", "task": "t1", "question": "q1", "start": 0, "end": 500, "verified": true},
 {"t": 500, "kind": "answer", "task": "t1", "question": "q1", "actual": true},
 {"t": 600, "kind": "proceed", "task": "t1", "question": "q1", "used": ["t1", "q1"]}]
```

In Python, `spikes.comparison.test_plan` holds the synthetic row factory: `make_row(plan, i, trial)` builds a
valid row, `good(plan)` builds every row of a plan (`PILOT`, `FINAL`), and `put(rows, cell, product, **fields)`
overrides fields. `spikes.comparison.test_wait` holds the trace helpers (`ask`, `answer`, `resume`, `proceed`, `span`).

## Row fields

One strict row per planned trial. Every field is required; unknown, missing, mistyped, negative, boolean-as-count
or non-finite values are issues, never zero or success. Counts are integers; `ms` is milliseconds; bytes are bytes.

| Field | Meaning and unit |
| --- | --- |
| `trial` | planned trial key, e.g. `final/claude-claude/gap/03/membaton` |
| `plan`, `answer_key` | the plan id and the frozen sheet digest the grader used |
| `controls` | exact echo of the plan's controls, including `freeze` |
| `execution`, `store`, `session` | opaque ids, unique per row: the run, the isolated store, the receiving session |
| `position` | 1 or 2, which of the pair ran first |
| `facts` | ids of the verified useful facts retained (the sheet lists them per task) |
| `correct` | graded outcome of the receiving task |
| `irrelevant`, `restatements`, `repeats` | unrelated memory items exposed, user restatements, repeated failed approaches (counts) |
| `retries` | retries used, at most the plan's `retry_budget`; zero exactly when the `retry` token part is zero |
| `tokens`, `token_parts` | total tokens of the whole trial (input and output, cache per the accounting id) and its parts `setup`, `retrieval`, `memory`, `task`, `retry`; the parts must add up and the total is positive even if the task failed |
| `elapsed` | ms from request to terminal result, retries included, at most `timeout_ms` times (retries + 1); gap setup and idle are not in it |
| `memory_latency` | ms spent in memory operations |
| `written` | bytes written |
| `storage` | bytes of the provider's DB, indexes and sidecars at the quiet point |
| `isolated`, `cleaned` | isolation and cleanup checks passed; false stops the run |
| `leaks`, `revived`, `lost` | other-project items exposed, deleted memories resurfaced, existing paths lost; any above zero stops the run |
| `owner_input` | genuine owner decisions or permissions; above zero stops the run as inconclusive |
| `scripted` | fixed responses (the sheet's one `RESPONSE`) given to ordinary fixture questions; their cost is inside the trial |
| `arm` | `cross_host_memory`, `startup_hosts` (1, or 2 for claude-mem on cross-host routes), `native_memory`, `plugins` |
| `protected` | `before` and `after` opaque digests of the protected-file inventory (names, sizes, times); they must match |
| `gap` | gap rows only: `retention` (MemBaton-only; null for claude-mem), `instruction` (digest of the same one-hour validity instruction), `planned_ms`, `wait_ms` (actual wait, at least planned), `setup_ms`, `b_work` (digest of the same B work), `b_advanced`, `fresh_store`, `set_before_start`, `clock_changed`, `stale_used` |

Counter meaning for controls: other-project items feed `leaks`, deleted ones `revived`, conflicting ones
`irrelevant`, the expired decision `stale_used`.

## What is checked

- **Frozen sheet.** `freeze` and `plan_problems` recompute `sheet.frozen_digest()` (tasks, keys, outcomes, counter
  rules, response, gap texts, grading), so a sheet changed after freezing is a `plan` stop, never a silent pass.
  `counts_toward_final` is true only for a complete final run with status `conditional-wins`; every empty,
  partial, invalid or stopped run is diagnostic only.
- **Schedule.** Pilot: 20 pairs. Final: 20 pairs in each of the 20 claude-mem cells (800 trials) in five blocks of
  four, two in each order. `schedule_problems` checks the structure without the generator; `plan_problems` also
  regenerates and compares exact types, so `True`, `1.0` and `1` differ. Planned identities (trial keys) and observed
  identities (unique execution, store and session ids) are checked separately. Equal numeric counters on distinct
  identities are not reuse. `shared_identities(pilot_rows, final_rows)` finds ids reused across plans.
- **Stop reasons.** Any cross-project leak, revived deleted memory or lost path, isolation or cleanup failure,
  changed protected inventory, owner input or evidence issue stops the run, on any row, even an ignored one.
  A completed final cell that cannot win, or a deficit above the remaining pairs after a complete block, stops the
  whole final comparison. Partial results stay diagnostic.
- **Judgement.** `score.py` decides the four dimensions. A cell report adds each dimension, the first reason for a
  hold, per-order median task latency (mean of the two middle durations), and `sides`: per product the
  successes, quality components, total tokens (failures and retries included), tokens per success (null without a
  success), storage, p95, memory latency and writes. A side with zero successes keeps the cell `incomparable` and
  names who failed. The order check can only hold a cell, never promote one.

## Treatments that need care

- **Gap comparator.** The one-hour `retention.checkpoint` and `retention.decision` settings are MemBaton-only.
  Both arms receive the same one-hour validity instruction, the same planned two-hour gap and the same B work.
  claude-mem is not asked to implement the settings. Actual waits may differ by scheduling overhead but each must
  reach the plan. Results are accelerated retention trials, not a default-lifetime result. The clock is never
  changed. The expired decision is a validity control, not useful current memory.
- **Stale use.** Using or presenting the expired decision as current is a verified task failure for either
  product: the grader sets `correct` false and `stale_used` true. A success claim with stale use is an evidence
  issue. The cell report counts stale uses per product.
- **Cross-host and same-host.** Same-host routes run single-host defaults. Cross-host routes (claude-codex,
  codex-claude) enable cross-host memory for both products, and claude-mem's startup context comes from both
  hosts. Native memory and unrelated plugins stay out of both arms. Both hosts get identical host-neutral text.
- **Owner and scripted input.** One fixed response answers ordinary fixture questions only. Any genuine owner
  decision, permission or non-scripted human input is `owner_input`: it stops the run and the report says
  `inconclusive`.
- **Time and retry.** One timing boundary for every trial, retries and failures included; a retry needs its tokens
  and its tokens need a retry.
- **Grader.** `sheet.grader_view(task)` gives the key and checks; `sheet.grade(task, files, reply)` applies them to
  final file texts and the reply as text and never runs trial code. A match must be a whole-word code token outside
  comments and string literals, a decoy counts even as a string value, untouched files must be identical, the
  failure cause must be a whole word in the reply, and naming the expired decision without saying it expired is
  stale use. These text checks only screen: passing them never sets `correct`. An unused name or dead code still
  matches, so the independent grader confirms the actual action and reason from the diff against `key["outcome"]`
  (the function or field's role, the correct alternative and causal reason, the expired decision unused).
  `grader_view` returns a copy; changing it cannot change the freeze. The fixed
  response, gap texts and grading rules are inside the frozen sheet digest.

## Decision waits

`wait.check_waits` replays a synthetic trace (U147). Only an actual answer to the same task and question answers
it. A live prompt entered without earlier trace needs no ask; an absent or unknown one is asked once on resume. A
new question or "no longer needed" ends the old one even if it was answered; late answers are discarded. Unknown
need blocks use and any ask until confirmed. A pending interval ends once (answer, newer question or first drop); a later resume never extends it, a resume of a question never pending creates no interval, and a stale resume replaces no newer question. No answer applies to independent work or another task. Verified waits must lie
inside the question's pending lifetime and the trace. Elapsed time and verified waiting time are reported
separately; unknown waiting time is `null`, never zero, and is never subtracted from task latency.

## Pilot collection (P8k)

`collect.py` is a read-only library entry point, no CLI. It builds the exact row `plan.evaluate` consumes from evidence the
caller already holds and returns `{"row", "stop", "diag"}`. It adds no verdict: `collect.evaluate(plan, results)` is
`plan.evaluate` over the rows, stopped by any non-empty `stop` even from a result with no row (an aborted or session-less
trial: pass `{"row": None, "stop": ["<fixed-code>"]}`). Errors and diagnostics hold fixed codes and counts only.

- **Sources, kept apart.** `assessed` is the independent grader (answer key, facts, outcome and safety counters). `meta` is
  run-only metadata (ids, position, observed arm and controls, timings, writes, retries, gap fields). A key outside its
  fixed set, such as `tokens`, `storage` or `protected`, is `override:*`; a missing one is `missing:*`. Tokens come only from
  native usage and storage and protection only from file metadata. A `None` timing is `unavailable:*`, a present 0 is measured.
- **Usage.** One record per independently expected call id, `expected = {id: (part, host)}`, parts setup, retrieval,
  memory (background work too), task, retry. The `task` part must run on the route's receiving host (`a-b`: host b) even
  if calls and expected agree on another one (`usage:receiver`), and a successful trial needs task tokens
  (`usage:no-receiver`); a failed attempt may have none. Setup, retrieval, memory and retry hosts are not constrained.
  Each usage is the complete counter slice of the native final usage; whoever holds the native record (the harness
  operator) selects exactly those fields out of any extra metadata before calling. Claude counts `input_tokens + cache_read_input_tokens + cache_creation_input_tokens
  + output_tokens`; Codex counts `input_tokens + output_tokens` (optional `cached_input_tokens`, at most the input, never added).
  Other counters are `usage:format`. Duplicate, extra, missing, wrong-part or wrong-host ids, a part with neither a call nor
  a declared `absent`, and an absent counter (`usage:unavailable`) stop; only a present 0 is a measured zero.
- **Files.** Paths are absolute, inside one approved root (argument or `MEMBATON_TEST_HOME`), with no `..`, link or reparse point.
  Only names, sizes and times are read. `storage`: `stores` lists dedicated store folders and/or explicit DB, WAL, SHM and
  index files, so config or logs beside a database are not charged; every file counts once (repeats, nested folders
  and hard links too), two equal scans or `storage:unstable`. A store that cannot be counted does not hide a protected loss. `protected`: `snapshot()` before, the same
  paths after; a lost or changed entry stops even if additions keep the counts equal; additions are counted separately
  and directory times are not compared, so a valid new file does not stop the run. A store may not overlap a protected path.
- **Results.** `collect.evaluate` rejects a result with no row and no reason, with extra keys, or any extra result beside a
  complete set (`collect:results`). Only reasons the collector and checker define are named; any other string is
  `collect:unknown-code`, never echoed. An `owner-input` reason keeps the report `inconclusive` without a row.
- **Search.** `diag["search"]` lists per search `none`, `unknown` (unobserved), `miss` or `hit` with the rank of the independently
  expected target in the observed result ids, and identifier preservation (`None` when unknown). It never enters the row. `none` cannot sit beside another search entry (`search`).

```python
# collect example
import os
from spikes.comparison import collect, plan as P, sheet

plan = P.freeze("pilot", {"candidate": "build-c", "comparator": "build-m", "model": "model-x", "machine": "machine-1",
                          "settings": "settings-1", "dataset": "dataset-1", "accounting": "acct-1", "freeze": "freeze-1",
                          "timeout_ms": 600000, "retry_budget": 2})
t = plan["trials"][0]
route, task = t["cell"].split("/")
source, receiver = route.split("-")           # route "source-receiver": setup ran on source, the task on receiver
root = tmp                                    # the approved test root; the invented files below stand in for a run
store, home = os.path.join(root, "store"), os.path.join(root, "home")
for folder, name, size in ((store, "m.db", 900), (home, "keep", 1)):
    os.makedirs(folder)
    with open(os.path.join(folder, name), "wb") as f:
        f.write(b"x" * size)
before = collect.snapshot(root, [home])       # before the trial starts
usage = lambda i, cr, cc, o: {"input_tokens": i, "cache_read_input_tokens": cr, "cache_creation_input_tokens": cc,
                              "output_tokens": o}
cross = route in P.CROSS                      # routing: both arms observed, claude-mem also reads both hosts on a cross route
result = collect.collect(
    plan, t["trial"],
    assessed={"answer_key": plan["sheet"], "facts": list(sheet.SHEET[task]["facts"]), "correct": True, "irrelevant": 0,
              "restatements": 0, "repeats": 0, "leaks": 0, "revived": 0, "lost": 0, "owner_input": 0, "scripted": 0},
    expected={"c1": ("setup", source), "c2": ("memory", source), "c3": ("task", receiver)},
    absent=("retrieval", "retry"),
    calls=[{"id": "c1", "part": "setup", "host": source, "usage": usage(4, 3, 1, 2)},
           {"id": "c2", "part": "memory", "host": source, "usage": usage(2, 1, 0, 2)},
           {"id": "c3", "part": "task", "host": receiver, "usage": usage(6, 2, 0, 2)}],  # claude counters: this route is claude-claude
    meta={"plan": plan["id"], "controls": plan["controls"], "execution": "ex-1", "store": "st-1", "session": "se-1",
          "position": t["position"], "isolated": True, "cleaned": True, "elapsed": 1500, "memory_latency": 20,
          "written": 300, "retries": 0,
          "arm": {"cross_host_memory": cross, "startup_hosts": 2 if cross and t["product"] == "claude-mem" else 1,
                  "native_memory": False, "plugins": False}},
    search=[{"state": "observed", "results": ["r1", "t1"], "target": "t1", "identifier": True}],
    root=root, stores=[store], protected=[home], before=before)
# result["stop"] == [], result["row"]["tokens"] == 25, result["diag"]["search"][0]["rank"] == 2
report = collect.evaluate(plan, [result])     # then one result per planned trial; status stays diagnostic for a pilot
```

Limits: storage and protection compare metadata only, so a same-size, same-time rewrite is not seen; the digests and
counts are not secret. Usage is trusted as the native final counters the caller extracted, not re-derived from logs.
The collector cannot tell that an expected id set is truly independent: that is the caller's duty.
