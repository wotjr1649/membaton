# 0033 Small defects: Spec

Rulings: [U245](../../specs/decisions.md#u245). No schema, setting, dependency or tool change.

## 1. The document states what is recorded

1. When `open` and `next` are both empty, the line after the head line is `No open or next items.` in place of `Finished work (nothing open):`. Nothing else of the form changes. It is one renderer, so the start block, the changed-document delta, the `handoff_edit` answer and `membaton handoff show` agree. The line is shorter than the old one, so no block grows, and it is never stored.
2. "Finished" is no longer a state of a document, in the code's names or in the contracts. Doctor's line reads `<project>: <n> live (<m> with no open or next items), <k> expired`.
3. The evaluation harness (`spikes/eval/eval.py`) reads both lines as part of a document, since a run may compare builds; its self-check covers both.

## 2. Pending means a closed turn waits

**Rule.** A session whose `legacy` flag is clear has `pending_ms` set exactly while it holds a closed turn row. Its value stays the time the first of them became pending. A flagged session keeps [its own rules](../../specs/summarizer-runs.md#legacy-pending-work).

| Writer | Now | After |
| --- | --- | --- |
| The Stop hook (`summarizer::on_hook`) | Marks any session with a stored path; the capture after it (`turn::on_stop`) takes the mark back when the session holds no turn at all, but not when it holds only an open one | Marks a flagged session as now (with a stored path, outside the pause), or one that holds a closed turn. The capture marks the session in the transaction that closes the turn, as it does now. The taking back (`orphan_stop`) goes |
| The idle close of a session with no open turn row (the cursor-only stand-in) | Marks it, except under the pause | Marks a flagged session, or one that holds a closed turn, pause or not. The Stop it stands for (`turn_open`, `stop_seq`, the branch read, the delivery follow-up) is unchanged |
| The outcome of a call (`digest::finish`) | Keeps the mark when a Stop came during the call, even with no closed turn left | Clears the mark, with the handoff mark, when no closed turn is left, whatever Stop came |

- **Why the last one is safe.** A Stop that closed a turn during the call left a closed row, so the mark stays. A Stop whose turn is still open at that moment marks the session when its capture closes the turn, a moment later and in one transaction.
- **A narrow delay is accepted.** A prompt or start of another session that falls between a Stop's hook and its capture no longer marks a handoff for that Stop's turn, which is not closed yet; the next one does, or the idle time.
- **Release at daemon start.** In `summarizer::at_start`, before any hook is served and in one immediate transaction whose update itself tests the rule, every session with `legacy` clear, `pending_ms` set and no closed turn row ends its pending state exactly as [turn retention](../../specs/summarizer-runs.md#turn-retention) ends one when its last closed turn goes: the mark, the handoff mark, the retry time and reason and the wait episode, and a policy hold whose rows are all gone. It runs whatever the backend list says, deletes no turn or session, writes no `summary_log` row and leaves a session that holds a closed turn untouched. A failure has its own log line ("releasing pending state without a closed turn failed: database error: <error>"), and neither it nor a failure of the other start work there skips the other.
- **What follows without its own change.** Doctor's count and age, the wait notices and the handoff marks read `pending_ms`. Prune does too, but keeps for its own reason a session whose transcript is longer than its position ([storage](../../specs/storage.md#lifetime-rules), item 7), as every one of the idle close's is while its transcript exists, and one with an open turn; this change leaves that as it is.

## 3. The update says why it could not start the daemon

1. One function starts the new daemon for `update`, `setup` and the background upgrader. When the system refuses that start with "access denied" (error 5), the start asked for breakaway, and this process's own job kills on close and allows neither breakaway nor silent breakaway, the cause is:

   ```text
   cannot start <exe>: the job this process runs in refuses breakaway (<system error>), so the daemon could not outlive it; run `membaton update` (or `membaton setup`) from a terminal window you opened yourself
   ```

   Any other failure keeps its present text, an "access denied" outside such a job included: the message states a cause only when the job itself shows it. The background upgrader, which left its hook's own job, meets the condition only under a further job above it; the words fit its notice too.
2. When the old daemon then fails to start with the same cause, the cause is not printed twice; the outcome's cause ends with `; the previous version is back, and the next session start tries its daemon again`. With another cause both are given, as now.
3. The line `update` and `setup` print after a failure still ends "Next: run `membaton doctor`, then `membaton update` [or `membaton setup`] again.": the cause before it now says where.
4. The outcomes (`rolled_back`), the order of the steps, what is swapped back, exit codes, the guard and the log are unchanged.

## 4. Contracts

| File | Edit |
| --- | --- |
| `storage.md` (Handoff documents), `injection.md` (session start, part 2), `cli.md` (`handoff show`), `README.md` | The new line; no "finished" document. Storage says that the line states only what is recorded, never that the work is done |
| `distribution.md` | Doctor's line of item 1; the cause and ending of item 3 in Rollback |
| `summarizer-runs.md` | The rule of item 2 in Session state, with the pause sentence and the list-error sentence made to agree; the release at daemon start; "Clear pending work and the handoff mark when the last closed rows have gone" loses "preserving a later Stop" |
| `knowledge.md` (T1, renewal) | An expired entry "never makes the document look finished" becomes "never makes the document say that nothing is open". The rest already asks for item 1 |

## 5. Tests

Written first, each through the path a user or host takes. Those that show a defect are seen to fail on the old code; those that guard what must stay (marked "stays") pass on both:

- Item 1: the start text, the delta after an edit that empties `open` and `next`, `handoff show` and doctor's line, for a document with and without open items; no text MemBaton prints holds "Finished work".
- Item 2: (a) a flagged session with `turn_open` set is consumed, then closed by the idle check: no mark, and doctor counts nothing (the case found); (b) the idle close with no turn row, with a backend listed, on both hosts; (c) a Stop with no matching turn while an open turn exists: no mark, and the turn's own Stop then marks it; (d) a second Stop during the call of the last closed turn, with no identity, or for the same turn with no answer or the same one: no mark after the call; stays: one with another answer keeps the turn, pending; (e) stays: a Stop whose hook and capture lie on either side of the end of the older turn's call: the turn it closes is pending and is summarized; (f) at daemon start a stuck session is released with its handoff mark, retry and wait, while a session with a closed turn, a flagged one and one with only an open turn and no mark stay as they were, also under an empty backend list; (g) a released session old enough is taken by the daemon's prune when its transcript is gone or no longer than its position, and kept while it is longer.
- Item 3: in Cargo's own test job, which refuses breakaway, a handoff that asks for breakaway ends `rolled_back` with the old exe back and the cause of item 3 printed once with its ending; the job test is a pure function of the limit flags, checked over its cases; stays: "access denied" outside such a job keeps the old text.

Existing assertions change only where they state the old rule: the label and doctor's `finished` count, the mark after the idle close of a session with no turn row (in `tests/suite/digest.rs`), and the mark a Stop without a turn left during a call (`an_unfinished_last_line_…_still_keeps_it` in `tests/suite/summarizer.rs`). A test that seeds a mark without a turn to exercise something else seeds a closed turn as well. The step report names each changed assertion with its reason.

## 6. Checks

`cargo test` and `cargo clippy --all-targets` without warnings; `python -I spikes/eval/eval.py selfcheck`. Write paths change, so the load tests run once; `src/ensure.rs` and `src/upgrade.rs` change, so the breakaway tests and host-check c8 for both hosts run once ([process](../../specs/process.md#checks)).
