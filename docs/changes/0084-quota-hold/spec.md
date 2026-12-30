# 0084 Both plans hold before their limit: Spec

The contracts are [the hold of a plan](../../specs/summarizer-backends.md#quota-hold), [Claude's quota](../../specs/summarizer-backends.md#claude-quota), [the pause](../../specs/summarizer-runs.md#limits-setup-errors-and-notices) and [settings](../../specs/settings.md). This spec names what changes and how it is checked.

1. **Setting.** `summarizer.quota_hold_percent`, a whole number from 10 to 100, default 95, read again like every `summarizer.*` key; a wrong value is a settings error and behaves as 95. It stands in `settings.example.json`. A share below 10 has no use that an empty list or another order does not serve.
2. **Codex** holds at that share in place of 85, with the same reading.
3. **Claude** runs with `--output-format stream-json --verbose`. The result is the same object as before, now the last `result` line; its classification does not change. The reading of the quota goes beside the result. A run stores the hold together with the outcome of its call:
   1. an answer is written and the hold begins, and no other backend is asked about these turns;
   2. a skip, a malformed answer and a voided result keep their own outcome and rule, and the hold begins;
   3. a transient failure goes on to the next backend at once, since its backend is held then ([U350](../../specs/decisions.md#u350));
   4. a stop and a reached limit are recorded as before, and a reached limit is no hold.
   5. The hold is stored at the end of the run, so its second calls (a cut answer, another work, a correction, the check call) still go to Claude.
4. **A changed share** ends a hold that was made at another one at the next look, before the route is read; `summarizer status` shows it so already. An update from 0.31.0 thereby ends a hold of Codex at 85 percent. 0.31.0 after a way back tells a hold as "85 percent", in words only, and rejects nothing: the setting is an unknown key there, a warning.
5. **Words.** Notices, wait notices, doctor, status and the log name the share of the hold. README and the contracts name both plans.
6. **Database and API level** stay: no key of `meta` is new, and the mark's value was never read.
7. **Tests**, each failing first:
   1. the setting: default, range, wrong values, the example;
   2. the windows of Claude: below, at and above the share for each window and both, the latest reset, a turned window, no valid time, the single window without `unifiedWindows`, another `rateLimitType`, malformed values, no event; fractions that are not exact in binary at their own share (0.29 at 29, 0.57 at 57);
   3. the output: a result among other lines, lines that are no JSON, two results, none;
   4. the command line; an explicit test that reads no hold;
   5. through the scheduler: an answer at the share is written once, the next run goes to the next backend, and after the reset Claude is used again; 3.2, 3.3 and 3.4; the words with the share; the answer of a run with a second call;
   6. a changed share ends the hold at the next look for both plans, the same share does not, the old mark `1` does; a reached limit stays;
   7. Codex at 94 and 95, and at a share that was set.
8. **Not checked**: a real call of the product in stream mode, which the owner makes with `membaton summarizer test --backend claude` after a release; the shape of the stream and of its result is that of the calls of [U352](../../specs/decisions.md#u352), made with the same flags. A real hold, a refused login and a reached limit in stream mode were not seen; the result line of an error is taken to be the object that JSON mode printed.
