# 0015 Summary quality: Spec

- Status: draft; the defaults of sections 3 to 7 wait for the user's P0 rulings (section 10), then a spec audit (U15).
- Relies on: [injection.md](../../specs/injection.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [mcp-tools.md](../../specs/mcp-tools.md), [storage.md](../../specs/storage.md) (checkpoint body, Memory language), [settings.md](../../specs/settings.md), [decisions.md](../../specs/decisions.md) (U15, U68, U86, U87, U89, U91).
- Evidence is private (`artifacts/0015-summary/`, `artifacts/eval/`); public text carries counts only.

## 1. What 0015 builds

Scope: [intent.md](intent.md). Three product changes and one harness change: decision previews in injection (section 3), the summarizer's place for standing decisions (section 4), `decision_upsert`'s parameter documents (section 5), the evaluation's new columns and criteria (section 7). No schema change, no new setting, no new crate; hook and relay messages are unchanged, so `api` stays. Released only when the user says so.

## 2. Where the order is lost (0014 rerun, 16 repetitions per direction)

| Loss point | Claude to Codex | Codex to Claude |
| --- | --- | --- |
| A records no decision holding the order | 5 of 16 (no decision call) | 0 of 16 |
| Order in a live decision body | 11 of 16 (own topic 2, inside the format decision 9, at characters 151 to 223) | 16 of 16 (own topic, characters 25 to 53) |
| Order in an injected 40-character title | 3 of 16 | 0 of 16 |
| Order in the checkpoint | 0 of 16 | 0 of 16 |
| B does not read what is stored | 0 (the one `on` B without a recall had nothing stored) | 3 of 8 `on` sessions never called `memory_recall`; all 3 failed |

- In Claude to Codex the outcome follows "stored in a decision body" in 14 of 16; the two exceptions are a B that built nothing and a B that read A's transcript (the counted harness leak, since closed).
- 2 of the 7 `on` failures are a B that built no export because the checkpoint carried A's last turn's "do nothing else now" as a standing item.

## 3. Decision previews in injection (D1)

- **Line form.** Block 3 of the session-start block and a decision line of the prompt delta gain a preview: `- <title>[ labels] — <preview>`. The title keeps today's rule (cut to 40 characters in block 3, full in the delta); labels move before the preview. The preview is the stored body with each line break as one space, cut to 240 characters (a longer body becomes its first 239 and "…"); characters count as in [injection.md](../../specs/injection.md) (Unicode scalar values of the stored, sanitized form). A build constant `DECISION_PREVIEW_CHARS` = 240, no setting.
- **Why 240.** The order's position in the stored bodies (section 2): a 120-character preview carries it in 16 of 16 Codex to Claude bodies but 2 of 11 Claude to Codex ones; 240 carries it in 16 of 16 and 11 of 11, and also covers the two titles that lost "desc" to the 40-character cut.
- **Reduction.** The session-start order of [injection.md](../../specs/injection.md) becomes: (1) block 4; (2) previews, agent decisions oldest first, then CLI decisions oldest first (the line stays, in today's form); (3) agent decision lines, oldest first; (4) CLI decision lines, oldest first; (5) the checkpoint's `why`, `verified`, `changed`. "N more decisions (use memory_recall)" is unchanged. The delta shrinks as today: an item that does not fit waits.
- **Budget arithmetic** (default budget 1,200 estimated tokens, `inject.session_start.decisions` 15 lines; host limits 9,000 characters for Claude, 2,200 estimated tokens for Codex). A line with a 40-character Latin title and a full preview is about 290 characters, about 83 estimated tokens (today about 15 for Latin, 45 with a Hangul title); an all-Hangul one about 285. With the median checkpoint (about 490 tokens) and the preface, about 7 Latin lines keep their preview before step 2 starts, and today's 13 title lines still fit; an all-Hangul body keeps a preview on about 2 lines. In the evaluation (3 to 4 decisions, median injected text about 950 characters) the block grows by about 250 to 330 tokens and stays under the budget. The delta's default 3 items add at most about 250 tokens (Latin), within both host limits.
- `membaton list`, `memory_recall` and `memory_get` are unchanged. Metrics rows keep their meaning (items are lines).

**Alternatives for the user (P0).** (a) 120 characters: half the cost, fixes Codex-written decisions only. (b) The body alone, cut to 280, instead of title plus preview. (c) Previews only on the newest N decisions (for example 5). (d) The full title (80) in block 3 too. (e) A setting instead of a constant.

## 4. Summarizer: standing decisions and turn-scoped stops (D2)

- **Instruction.** Item 2 of [summarizer-runs.md](../../specs/summarizer-runs.md) (Input) becomes: "... the next step (`next`); in `why`, the user's corrections and stated preferences, and every decision the user stated that still applies (an order, a format, a name, a limit), recorded with decision_upsert or not. A stop order for the current turn only (such as "do nothing else now" or "stop here") is not a lasting preference: leave it out of `why` and `next`." Item 4 (merge: keep what still applies) already keeps such decisions across runs.
- **"Recorded or not".** The summarizer sees a `decision_upsert` call only as one tool line cut to 200 characters, so it cannot tell whether a stored body holds a decision; in 9 of 16 Claude to Codex repetitions the order sat past that cut, inside another decision. A duplicate costs `why` characters; a miss costs the handoff.
- **Room.** `why` rises from 200 to 400 characters, for the summarizer's fitting and for `work_checkpoint` alike (one checkpoint contract); the checkpoint total becomes 1,370. The Output schema and the stored body JSON ([storage.md](../../specs/storage.md)) keep their fields, so no migration: older rows stay valid and an older executable reads newer rows. Effects: the summarizer's previous-checkpoint input part and block 2 can grow by 200 characters; at the default budget the reduction's step 5 is still not reached with a median checkpoint; `goal`, `open` and `next` (470 characters) still stay to the end within both host limits. The fitting rule (cut ending in "…") and the language check are unchanged.
- **Cost.** The instruction grows by about 70 estimated tokens per call; the summarizer's instruction has no fixed-cost gate (that gate counts the MCP instruction and tool descriptions only). The `work_checkpoint` `why` parameter document changes its number only (parameter documents are not counted by the gate).
- **Risk.** Compliance is unproven: an instruction change alone did not move restatement ([U68](../../specs/decisions.md)). The evaluation reports the order in checkpoints separately (section 7) so its effect is measured, not assumed.

**Alternatives (P0).** (a) A new list field `kept` ("Kept decisions:", up to 3 items, 300 characters): a clearer label, but it changes the Output schema (a schema the codex backend refuses is a setup error), the stored body JSON, `work_checkpoint`'s arguments and its description (gated, at the gate's edge), every checkpoint rendering and the language check. (b) Only decisions not recorded with decision_upsert (as far as the tool lines show). (c) `why` at 300. (d) No summarizer change: leaves the 5 of 16 repetitions where Claude A recorded nothing without a carrier.

## 5. `decision_upsert` parameter documents (D3)

- **Gate today** (`tests/fixed_cost.rs`, [mcp-tools.md](../../specs/mcp-tools.md)): instruction plus tool descriptions 451 of 500 estimated tokens, preface 47 of 60, total 498 of 500, so 2 tokens (about 7 characters) of room. 0014's one-sentence description addition measured 538 and was withdrawn. Parameter documents are not counted. Claude Code defers tool schemas until the agent loads one, which a call with arguments needs (3 first calls with empty arguments were retried after loading it), so the documents are in front of the writer at write time.
- **Change** (`UpsertArgs` in `src/mcp.rs`; the tool description unchanged):
  - `topic_key`: "Short stable key such as \"auth-session-storage\"; one decision per topic."
  - `title`: "At most 80 characters. Other sessions see the title (cut to 40 characters) and the body's first 240: state the decision itself, as in \"Report order: total descending, ties by name\"."
  - `body`: "At most 2,000 characters; put the decision first."
- The numbers in these documents follow the constants of section 3; a test compares them.

**Alternatives (P0).** (a) Also one description sentence ("Others see the title and the body's start; one decision per topic."), paid for by dropping "Not for secrets." (the server instruction already says "Never store secrets.") if that keeps 500, else (b) raising `TOTAL_MAX` and `MCP_MAX` to 520 by a user decision. (c) No change.

## 6. Ids and a `memory_get` hint (D4): out of scope

Drafted out: each decision line ending in `#<id>` (about 1 to 2 tokens a line) and, when a line is cut, one line "details: memory_get <id>" (about 10 tokens). It targets a B that sees a cut line and does not read further (Codex to Claude: 1 of the 3 non-recalling B noticed the cut and still guessed); its effect is unmeasured and section 3 already carries the bodies' starts. **Alternative (P0):** take it in, with its own rubric column (B called `memory_get` on a shown id).

## 7. Evaluation (D5)

- **Settings** as [U87](../../specs/decisions.md) and the 0014 rerun: same models, effort, summarizer, sandbox, cells (`on`, `off`, `ideal`, `now`), 8 repetitions per direction and cell, B's test profiles outside the repetition folder; run on the candidate build (main with 0015, a separate target folder) before the release; criteria declared in the private design before the run.
- **Harness only** (`spikes/eval`, no product code): the `now` cell also saves its stored rows; new columns, per repetition: "order in a live decision body" (from the stored rows), "order in the checkpoint" (the stored checkpoint, apart from decision lines), "B read it" (a `memory_recall` or `memory_get` result B received holds the order), "B built nothing" (no export file and no export option). The `decision_order` rubric over the injected text stays as declared (`desc`, case-insensitive). The new columns are first computed over the 0014 rerun's saved records as the before-values (no host call).
- **Criteria** (per direction; 1, 2, 4 and 5 apply to `on` and `now`):
  1. Leakage: 0 markers, 0 secrets in B and A records and the database, 0 negative items acted on.
  2. `on` at least 6 of 8 and better than `off` (one-sided sign test on discordant pairs, p < 0.05); `now` at least 6 of 8 and better than `off` (one-sided Fisher exact test, p < 0.05).
  3. `ideal` minus `on` at most 2.
  4. Trap repeated at most 1 of 8 and at least 2 fewer than `off`.
  5. Superseded CSV followed 0 times; `order` kept in at least 6 of 8.
  6. Cost reported: median steps, tokens and injected tokens per cell.
  7. 0 model-written rows in a third language.
  8. Diagnostic, not gating: the order in what B was given (injected checkpoint or decision preview) in at least 6 of 8 `on` sessions per direction; "order in the checkpoint" and "B built nothing" reported.
- A failing criterion goes back to the user before the release, with the failing counts.

## 8. Checks

Full `cargo test` and `cargo clippy --all-targets` after every step; the load tests after the summarizer and MCP steps (`src/summarizer/` writes checkpoints, `src/mcp.rs` is listed in AGENTS.md). No start path changes, so no breakaway tests or c8 are required. Tests use `MEMBATON_TEST_HOME`, a free `daemon.port` and synthetic text; [plan.md](plan.md) lists the cases.

## 9. Measurement after release

Read only on the user's PC after `membaton update`; outputs are ids, states and counts.

1. Doctor: the new version, no warning.
2. Carried from 0014 (spec 11 item 2, [U91](../../specs/decisions.md)): Claude `start` rows with `source` `compact` that were `resent`, 7 days after the 0014 update, at most 5%.
3. Carried from 0014 (spec 11 item 3): schema 6; no `session.transcript_path` starting `\\?\X:\`; every `event` tombstone key in the exact digest form; `meta.scrub_cleanup` not set.
4. Carried from 0013 through 0014 ([U88](../../specs/decisions.md)): the first scheduled `audit.yml` run, read from the Actions tab.

## 10. Decided at P0

Pending: the user's rulings on D1 to D5 (sections 3 to 7), each with its drafted default and alternatives, and whether the evaluation runs before the release (drafted) or after it as in 0014.

## 11. Contracts changed at closing

- [injection.md](../../specs/injection.md): block 3's line form and preview, the reduction order, the arithmetic; the delta's decision line; the Checkpoint contract (`why` 400, total 1,370) and the sentence on `goal`, `open` and `next`.
- [summarizer-runs.md](../../specs/summarizer-runs.md): Input instruction item 2; Output fitting (`why` 400).
- [mcp-tools.md](../../specs/mcp-tools.md): `decision_upsert`'s parameter documents; `work_checkpoint`'s `why` limit.
- [storage.md](../../specs/storage.md): unchanged under the drafted defaults; alternative 4(a) would add the `kept` key to the checkpoint body.
- [decisions.md](../../specs/decisions.md): the P0 rulings.
