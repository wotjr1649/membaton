# 0042 One unexpected Codex item: Spec

1. **One item.** A turn item of any kind but a user message, reasoning, an agent message or a file change ends the call at once, its process tree with it, and no answer of it is used, as today. It is now a reached transient failure with the text `Codex produced an item MemBaton does not allow: <kind>`. So that summary waits and is retried by the [rules of `failed`](../../specs/summarizer-runs.md#what-a-run-changes), other sessions go on, a corrective call that ends so leaves the first answer to be applied, and the backend's circuit counts it like any transient failure. `<kind>` is the item's `type` when that is 1 to 40 ASCII letters or digits, otherwise `unknown`; nothing else of the item is read or recorded. A file change stays an input fault.
2. **Repeated items.** `meta` `summary_item_fails_<backend>` holds the times of such failures of run calls (first, fallback and corrective) in the last 24 hours. No other outcome clears it, since a tool that is offered again and again must stop the backend also when other calls succeed between. The third within 24 hours stops the backend in its outcome's transaction, with the cause of today, `Codex produced a tool item MemBaton does not allow`, and clears the times; notices, doctor, fallback and the ways to lift the stop stay as they are. For its own summary the third is still `failed`; the stop applies from the next run on. A successful `membaton summarizer test` clears the times too. The circuit may be open beside the stop: a settings edit lifts only the stop, a successful test both.
3. **Where the text is seen.** In the log line of a failed run or corrective call, which already gives a transient failure's text; the log line of a failed [check call](../../specs/summarizer-runs.md#check-call) now gives a transient failure's text as well. A check call and a test do not count. `membaton summarizer test` reports the text as for every transient failure and sets no stop.

A stop that an earlier version stored stays until it is lifted; an earlier version ignores the new key and stops at the first item, as it did.

## Tests

Each fails before its code; the app-server is scripted.

- Four kinds, one of them unknown to MemBaton, in `item/started`, `item/completed` and the items of the ended turn; a kind that is absent, too long or holds other characters.
- One such failure: that session waits 5 minutes, another session's summary is written by the same backend, no stop is stored, and the log holds the kind and nothing of the item's content.
- Two, a written summary, then a third within 24 hours: the third is `failed` with its wait, the stop has its cause, and the next backend in the list takes the next run. The third after 24 hours: no stop. A corrective call that ends in an item counts and its first answer is applied.
- After the stop, a settings edit lifts it and one more item does not stop again; a successful test lifts stop and circuit and clears the times.
- The check call: its log line has the kind; it counts nowhere and stops nothing.

The checks of [process](../../specs/process.md#checks) apply; no paid call and no load test is needed, since the write path stays.

## Contracts

summarizer-runs (setup errors, circuit), summarizer-backends (step 6), storage (the new `meta` key).
