# 0077 One set of states for the summarizer's backends: Spec

1. **The states.** [Summarizer backends](../../specs/summarizer-backends.md) gets the section "States of a backend", the one place that says what holds a listed backend back:

   | State | Cause | The next summary | Ends |
   | --- | --- | --- | --- |
   | ready | nothing recorded | goes to it | |
   | stopped | a setup error | goes to the next backend | a changed `settings.json` or `.env`, or a successful test |
   | limited until a time | a usage limit | goes to the next backend | at that time, or by a successful test |
   | resting until a time | three transient failures in a row | waits for it | at that time with one try, or by a successful test |

   More than one can be recorded. The first in the order stopped, limited, resting is the state; the others stay recorded and are shown beside it. The details stay where they are, in [Limits](../../specs/summarizer-runs.md#limits-setup-errors-and-notices), and link here.
2. **The route** is the first backend of the list that is neither stopped nor limited: the next summary goes to it when it is ready and waits for it when it is resting. Without one, summaries wait until a hold ends. This is today's rule ([U32](../../specs/decisions.md#u32)), said once; calls, order and records stay as they are. That a new input can wait for reasons of its session is no matter of the route.
3. **One reading.** One function reads the three records of a backend, and one gives the route. The choice of a backend, the check before each call, the start notices, the wait notices, doctor and the command below use them. A record that cannot be read as what it should be counts as today.
4. **`membaton summarizer status`** reads `settings.json` and the database, read-only, as doctor does: no daemon, process, connection or write. Times are [local](../../specs/cli.md#local-time). It prints
   - the route: "The next summary goes to <b> (<model>, <effort>).", "The next summary waits for <b> (<model>, <effort>) until <time>." or "Summaries wait: no listed backend is available."; in place of it, when the list is empty, broken or held by a leftover `summarizer.daily_calls`, the text that says so today;
   - each listed backend in order, with its model and effort, its state, with the cause of a stop and the command that tests it, the other holds, and the time and model of its last reached call in the ledger, or that there is none in 30 days;
   - how many sessions wait, for how long the oldest has, and the next retry of a delayed one, counted as doctor counts them.

   A stop that a later change of `settings.json` or `.env` lifts at the next look is shown as "stopped, tried again at the next summary", and the route passes over it no more. Exit 0; 1 with the cause on one line when the settings folder or an existing database cannot be read. Without a database every listed backend is ready and nothing waits. It prints no key, path, session id or text of a session.
5. **Notices.** `<rest>` of the start notices says the route: "Summaries continue with <c> (<model>, <effort>).", new for a resting one "Summaries wait for <c> until <time>, after repeated failures.", else as today. The usage-limit and the stop notice end with "See `membaton summarizer status`." When each is shown, and the wait and vendor notices, stay.
6. **Doctor** keeps its lines; those of a stopped or limited backend come from the same reading.
7. **Tests**, each seen to fail or missing before: the state for every combination of the three records; the route with a stopped, limited, resting and ready first backend, and that the backend called in a run is the one the route names; the notice that today names a resting backend as the one that continues; the command on each kind of list, each state, an overlap, a lifted stop, no database, an unreadable one, that it writes, starts and connects nothing, and that no planted key, path or session id is printed.
8. **Contracts**: [backends](../../specs/summarizer-backends.md) (states, route, the command), [runs](../../specs/summarizer-runs.md) (links, notice texts), [cli](../../specs/cli.md) (the command), [README](../../../README.md) (one sentence).
