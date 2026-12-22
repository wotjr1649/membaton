# 0032 General long-term knowledge: Plan

Follow [process](../../specs/process.md). No change to `src/`, `tests/` or `Cargo.toml`. Evidence in ignored `artifacts/0032/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | This intent, spec and plan | The owner's approval |
| P1 | Spec 1, 3 to 12: `overview.md`, `knowledge.md`, `evaluation.md` | Every spec item has a place; links resolve |
| P2 | Spec 2: compressed decisions and their history, with this change's rulings added | The comparison script passes |
| P3 | Independent [U15](../../specs/decisions.md#u15) audit of the spec and all contracts | PASS recorded in [status](status.md) |
| P4 | Close: the one-off probe under `spikes/` deleted ([U9](../../specs/decisions.md#u9)), status, push to main | Clean tree |

## Stages after this change

Each stage is one or more changes the owner opens, usable on its own, with its own spec and audit. The small defect change comes first.

| Stage | Delivers | Done when |
| --- | --- | --- |
| T1 | The core beside the old memory: direct record, search with search words and several wordings, detail and forget through the existing tools and CLI; live decisions carried over; handoff entries expire one by one and go when the item they record is forgotten or corrected | Recalled from another session and the other host; old decisions still answer; forget, memory off and restart leave no trace that the core knows of; the T1 scenarios of [evaluation](../../specs/evaluation.md) pass |
| T2 | The summarizer proposes items: corrects instead of adding, in the handoff document too, links sources, stores no recalled memory | The T2 scenarios pass, the untouched parts of E4 included; 14 days of cost reported, cap asked; the condition of spec 9 judged |
| T3 | Index then detail, typed-name reads of another project | The T3 scenarios pass; `network-auth` revised |
| T4 | The handoff as a view of items; the old document writer and legacy readers removed | The T4 scenarios pass, the handoff scenarios of 0030 included; the task boundary decided on the switch scenario |
| T5 | Personal items by promotion, allow-listed sources, a paid evaluation of the whole, a release | The T5 scenarios pass; the owner approves the runs and the release |
