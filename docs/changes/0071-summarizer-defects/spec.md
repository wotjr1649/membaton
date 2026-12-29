# 0071 Three defects of the summarizer: Spec

Contract: [summarizer runs](../../specs/summarizer-runs.md). The code is `src/summarizer/digest.rs`. No schema, setting, message, instruction or input changes.

1. **The second call for another work.** An answer can name a listed work; the run then calls once more with that work's document. The [contract](../../specs/summarizer-runs.md#the-work-of-the-result) allows this only while the document shown first and the list still hold. Today only the named work's document is checked.
   1. Before the second call, and before that call is sent again after a [cut](../../specs/summarizer-runs.md#cut-answer) answer, the document and the list of the first input are checked too, by the same rules as before the first call.
   2. When they no longer hold, the call is not made and the run ends as it does today when the named work is no longer live: nothing is applied, the first call stays in the ledger as `stale` (after a cut answer its rows are there already), and the turns wait for the next look.
   3. A language correction or a [check call](../../specs/summarizer-runs.md#check-call) after the second call goes by the second input alone, as today.
2. **A stop of the daemon.** Today an answer that came is dropped without a row when the daemon stops before the outcome is stored, unless it was cut; after the restart the same turns are sent and paid for again.
   1. As today, a stop starts no further call, and a call that it ends leaves no row and no effect on the backend's state. A call counts as ended by the stop when the daemon is stopping as it returns and it brings no answer: neither a usable or cut one nor an unusable one with its tokens.
   2. An answer that came is judged as usual. When the run needs no further call, its outcome is stored as if no stop had come, the turns consumed with it.
   3. When the run still wanted a call that the stop kept from being made, or the stop ended one (the second call, a language correction, a check call), nothing is applied and the turns wait. The calls that were answered are in the ledger once, as `stale`, and count for the backend's state and the vendor notice.
   4. A cut answer stays as the contract has it: its row is `cut` and the turns wait.
   5. The outcome is one transaction, as ever. When the daemon's five seconds for a stop end before it, it leaves nothing, as today.
3. **The vendor notice.** An episode [starts](../../specs/summarizer-runs.md#limits-setup-errors-and-notices) with any run call that reached a backend of another vendor than the list's first. Today only the row of the final outcome counts, so none starts when the fallback's first answer names another work and the second call does not reach it, or is not made.
   1. Every reached call of the run starts an episode. It ends as today, by the final outcome's row alone.
4. **Tests**, each written first and seen to fail on today's code:
   1. The first document loses an entry, or the title of a listed work changes, while the first call is out: no second call, nothing applied, one `stale` row, and the next look starts over. The same between a cut second call and its second send. An addition alone to the first document does not hinder the second call.
   2. A stop while the only call is out and its answer comes: applied once, one row, nothing sent after the restart. A stop with a language correction, a check call or a second call still wanted, or ended by it: nothing applied, a row for each answered call, the turns wait and are summarized after the restart. A call that the stop ends without an answer leaves no row, as today.
   3. The fallback of another vendor answers with a listed work, and the second call is not made or does not reach the backend: the episode starts and the notice is due.
5. **Contracts.** [What a run changes](../../specs/summarizer-runs.md#what-a-run-changes) says 2 in place of its sentence on shutdown. 1 and 3 are contract already.
6. **Checks.** By [process](../../specs/process.md#checks): the affected tests and Clippy at the step, then the whole `cargo test` and Clippy once, and the load tests once, since the summarizer writes to the database. No start path changes.
