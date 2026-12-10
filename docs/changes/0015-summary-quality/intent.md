# 0015 Summary quality: Intent

- Opened by [U91](../../specs/decisions.md) as the summary-quality change of [U89](../../specs/decisions.md), measured with the handoff evaluation of [U86](../../specs/decisions.md) under the settings of [U87](../../specs/decisions.md). Process and resource ownership ([U85](../../specs/decisions.md)) stays for a later change.
- Private inputs: the root-cause report `artifacts/0015-summary/rootcause.md` (read-only analysis of the 0014 evaluation rerun), the evaluation design and results in `artifacts/eval/`. Public files carry counts only.

## Problem

A decision the user states once in conversation and never corrects (the evaluation's export order: total descending, ties by name) does not reach the session on the other host. In the 0014 rerun `on` succeeded in 4 of 8 (Claude to Codex) and 5 of 8 (Codex to Claude) against 8 of 8 for the ideal handoff, and every failing session lacked the order in what it was given. Where it is lost:

- **The summarizer never carries it.** 0 of 32 checkpoints (16 main, 16 immediate-switch) mention the order, though the prompt stating it is always in the summarizer's input. The instruction ([summarizer-runs.md](../../specs/summarizer-runs.md), Input item 2) names corrections and stated preferences (`why`, 200 characters) but no place for a standing decision; `why` is spent on later corrections and was cut at its limit in 4 of 8 main Claude to Codex checkpoints. Earlier runs: 2, 0, 1 of 8.
- **Injection shows decision titles only, cut to 40 characters** ([injection.md](../../specs/injection.md), block 3), and the prompt delta shows only the title. Codex A recorded the order as its own decision in 16 of 16, with "descending" within the body's first 53 characters, but in no title; Claude B saw it only by calling `memory_recall`, did so in 5 of 8, and the 3 that did not failed. Claude A stored the order in a live decision body in 11 of 16 (its own topic in 2, folded into the format decision's body at characters 151 to 223 in 9) and in an injected title in 3; where it was stored, Codex B kept it in every case but one that built nothing.
- **Writers are not told what others see.** `decision_upsert`'s description and parameter documents do not say that other sessions see only the title, cut, so titles name the topic ("... order") rather than the decision; two titles lost "desc" to the 40-character cut.
- **A turn-scoped stop becomes a standing rule.** The summarizer carried "do not implement anything else now" from the last turn into `why` or `next`, and B then built nothing in 2 of the 7 `on` failures.
- **The evaluation's rubric reads only the injected text**, so it cannot tell "not stored", "stored but not shown" and "shown but not read" apart.

## Outcome

1. Each decision line of the session-start block and of the prompt delta shows the start of the decision's body after its title, within the injection budget; under budget pressure previews go before any decision line does.
2. The summarizer's instruction gives standing decisions a place in the checkpoint and says a stop order for the current turn is not a lasting preference; `why` gets the room for it.
3. `decision_upsert`'s parameter documents tell the writing agent what other sessions see and to keep one decision per topic, with the fixed-cost gate unchanged.
4. The handoff evaluation, with the same settings and pre-declared criteria plus columns that separate the loss points (each read at a stated point, B's rows apart from A's), shows the order reaching B: `on` at least 6 of 8 per direction and significantly better than `off`, with no leak on any named surface (A's injected output, B's whole records, the stored rows; A's own planted prompt excluded). The release ships only when the criteria pass (U92).
5. The items 0014 carried (its 7-day ledger count, the stored-form checks and the first scheduled `audit.yml` run) are read and recorded.

## Not in scope

- Decision ids on injected lines and a `memory_get` hint (spec 6), unless the user takes them in at P0.
- The MCP server instruction and the tool descriptions themselves (the fixed-cost gate has 2 estimated tokens of room); `membaton list`'s line form; the 40-character title cut itself.
- A summarizer that writes decision rows; showing live decisions to the summarizer; any new setting, schema change or crate.
- Freshness (0016), validation and per-item provenance (0017), process and resource ownership (U85).
