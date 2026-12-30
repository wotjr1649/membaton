# 0084 Both plans hold before their limit: Spec

The contracts are [the hold of a plan](../../specs/summarizer-backends.md#quota-hold), [Claude's quota](../../specs/summarizer-backends.md#claude-quota), [the pause](../../specs/summarizer-runs.md#limits-setup-errors-and-notices) and [settings](../../specs/settings.md). This spec names what changes and how it is checked.

1. **Setting.** `summarizer.quota_hold_percent`, a whole number from 10 to 100, default 95, read again like every `summarizer.*` key; a wrong value is a settings error and behaves as 95. It stands in `settings.example.json`. A share below 10 has no use that an empty list or another order does not serve.
2. **Codex** holds at that share in place of 85, with the same reading.
3. **Claude** runs with `--output-format stream-json --verbose`. The result is the same object as before, now the last `result` line; its classification does not change. The reading of the quota goes beside the result. A run stores the hold together with the outcome of its call:
   1. an answer is written and the hold begins, and no other backend is asked about these turns;
   2. a skip, a malformed answer and a voided result keep their own outcome and rule, and the hold begins;
   3. a transient failure goes on to the next backend at once, since its backend is held then ([U350](../../specs/decisions.md#u350));
   4. a stop is recorded with the hold beside it; a usage limit that the run reached is recorded as before and takes the hold's place, so its end is that of the limit.
   5. The hold is stored at the end of the run, so its second calls (a cut answer, another work, a correction, the check call) still go to Claude. Each reading of the run but the check call's counts, and the latest end stands. A run that ends without an outcome of its own keeps none. A reading without a valid end holds for `summarizer.limit_retry_minutes`, as for `codex`.
   6. When the outcome cannot be stored, the hold goes with the failed rows into the second write, as a limit does. When that fails too, it is lost and read again by the next call: the wait that is kept in memory holds every backend, so it takes no end that can be days away. Neither sends the turns to another backend.
4. **A changed share** ends a hold that was made at another one: the one reading of the holds takes the share and finds none, for the route, the notices, doctor and `summarizer status` alike, and the next look removes the keys. An update from 0.31.0 thereby ends a hold of Codex at 85 percent. 0.31.0 after a way back tells a hold as "85 percent", in words only, and rejects nothing: the setting is an unknown key there, a warning.
5. **Words.** Notices, wait notices, doctor, status and the log name the share of the hold. README and the contracts name both plans.
6. **Database and API level** stay: no key of `meta` is new, and the mark's value was never read.
7. **Tests**, each failing first:
   1. the setting: default, range, wrong values, the example;
   2. the windows of Claude: below, at and above the share for each window and both, the latest reset, a turned window, no valid time (a hold without an end), a `utilization` that is no number, a window that is no object, another window, no `unifiedWindows`, no event, two events of which the last counts; fractions that are not exact in binary at their own share (0.29 at 29, 0.57 at 57);
   3. the output: a result among other lines, lines that are no JSON, two results, none;
   4. the command line; an explicit test that reads no hold;
   5. through the scheduler: an answer at the share is written once, the next run goes to the next backend, and after the reset Claude is used again; 3.2 to 3.4; the words with the share; a run with a second call, whose readings differ; a reading of the check call, which holds nothing; an outcome that cannot be stored once, and twice (3.6);
   6. a changed share ends the hold at the next look for both plans, the same share does not, the old mark `1` does; a reached limit stays; status and doctor before that look show no hold;
   7. Codex at 94 and 95, and at a share that was set.
8. **Not checked**: a real call of the product in stream mode, which the owner makes with `membaton summarizer test --backend claude` after a release; the shape of the stream and of its result is that of the calls of [U352](../../specs/decisions.md#u352), made with the same flags. They named the weekly window alone, at a `utilization` that reads as a fraction; `five_hour` beside it, and 1 as the whole, are taken from the code of claude-mem, which reads the same event, and were not seen. A real hold, a refused login and a reached limit in stream mode were not seen; the result line of an error is taken to be the object that JSON mode printed.
