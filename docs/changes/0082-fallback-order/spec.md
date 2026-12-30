# 0082 One order for every failure: Spec

Contracts: [states of a backend](../../specs/summarizer-backends.md#states-of-a-backend), [detect](../../specs/summarizer-backends.md#membaton-summarizer-detect), [backends of a run](../../specs/summarizer-runs.md#backends-of-a-run) and [limits](../../specs/summarizer-runs.md#limits-setup-errors-and-notices). They are changed first.

1. **Route.** A backend that rests after repeated failures is passed over like one that is stopped or limited.
   1. The route is the first listed backend without any hold.
   2. Without one, and with a backend whose only hold is its rest: summaries wait for the backend that is due first, by the later of its limit and its rest, among those that are not stopped; the first of the list at a tie. A run that finds this gives its session that time, as an open circuit does today.
   3. Otherwise no backend is available, as today.
2. **A run.**
   1. A single reached transient failure stays with its backend: the session is retried after 5, 15 and 60 minutes, as today.
   2. When a transient failure leaves its backend held (the third in a row, a failed try after a rest, or the third tool item in a day), the run sends the same input on to the next backend without a hold, as it does at a limit. The failed call keeps its row and its count; a usable answer of the next backend clears the session's retry like any other.
   3. With no such backend nothing more is sent and the session waits as today.
   4. The run ends as before where an outcome does not hold or could not be stored, and a failed correction or check call never moves on.
   5. A backend found held right before a call ends the run without a record; the next look takes the route anew.
3. **Words.**
   1. `summarizer status` and the start notices say for whom summaries wait and until when, without a cause, which the state of each backend gives: "The next summary waits for <backend> (<model>, <effort>) until <time>." and "Summaries wait for <backend> until <time>."
   2. The notice of another vendor says "because the <vendor> backends listed before it could not be used", since a rest is now a reason too.
   3. No start notice is added for a rest: it lasts 15 minutes as a rule, and status shows it.
4. **Detect** proposes one order for the ready backends, and changes nothing:
   1. "Suggested:" with the ready plans, `claude` before `codex` ([U298](../../specs/decisions.md#u298), [U335](../../specs/decisions.md#u335)), or without a ready plan the ready APIs, `anthropic` before `openai`. With two vendors in it the line holds `"cross_vendor": true` too, and the next line says that turns then go to both vendors and gives the list for each vendor alone.
   2. With a ready plan and a ready API: that the API can stand at the end of the list, for when no plan can be used, and that it needs `cross_vendor` when it is of another vendor than a backend before it.
   3. With a ready API, the sentence on money and the vendor's limit as today.
   4. A line on what the order does, and the closing line as today.
5. **Unchanged**: the three failures and the 15 minutes, the holds and when they end, the consent for two vendors, the settings and their defaults, the schema and the API level. An installed list with one backend behaves as before.
6. **Known limits**, told in the contract and the README: with an API in the list an outage of the backends before it costs money, and no start notice tells of a rest; a call that timed out can have been served and billed, and its input is then sent to the next backend too, at most once for each time the backend begins to rest.
7. **Tests**, written first and seen to fail where the behavior changes: the route over every pair of holds with the due times of 1.2; a run that opens the circuit and goes on, one that fails a try after a rest, one with nothing to go on to, one whose next backend fails too, and the return to the first backend after its rest; the words of 3; detect for no backend, one plan, two plans, plan and API of one vendor and of two, and APIs alone. The test that held an outage to its backend changes with [U350](../../specs/decisions.md#u350).
