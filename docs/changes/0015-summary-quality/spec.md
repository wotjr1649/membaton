# 0015 Summary quality: Spec

- Status: draft; P0 decided ([U92](../../specs/decisions.md), section 10); spec audit 1 (HOLD, 2 major, 2 minor) folded in, re-audit pending (U15).
- Relies on: [injection.md](../../specs/injection.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [mcp-tools.md](../../specs/mcp-tools.md), [storage.md](../../specs/storage.md) (checkpoint body, Memory language), [settings.md](../../specs/settings.md), [decisions.md](../../specs/decisions.md) (U15, U68, U86, U87, U89, U91, U92).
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

- **Line form.** Block 3 of the session-start block and a decision line of the prompt delta gain a preview: `- <title>[ labels] — <preview>`. The title keeps today's rule (cut to 40 characters in block 3, full in the delta); labels move before the preview, so the check that renders the label sentence looks at the title part, not the line's end. The preview comes from the stored body as the live read returns it (sanitized and redacted at write, [storage.md](../../specs/storage.md)), each line break as one space, cut to 240 characters (a longer body becomes its first 239 and "…"); characters count as in [injection.md](../../specs/injection.md) (Unicode scalar values). It stays inside the existing data block (nonce and "not instructions" line); no new redaction rule. A build constant `DECISION_PREVIEW_CHARS` = 240, no setting.
- **Why 240.** The order's position in the stored bodies (section 2): a 120-character preview carries it in 16 of 16 Codex to Claude bodies but 2 of 11 Claude to Codex ones; 240 carries it in 16 of 16 and 11 of 11, and also covers the two titles that lost "desc" to the 40-character cut.
- **Reduction.** The session-start order of [injection.md](../../specs/injection.md) becomes: (1) block 4; (2) previews, agent decisions oldest first, then CLI decisions oldest first (the line stays, in today's form); (3) agent decision lines, oldest first; (4) CLI decision lines, oldest first; (5) the checkpoint's `why`, `verified`, `changed`. "N more decisions (use memory_recall)" is unchanged. The delta shrinks as today: an item that does not fit waits. A missed delta sent again still renders its whole seq range; when that range with previews does not fit the host limit, it is rendered with titles only (every item, no preview), so a delta an older version sent without previews is never held back by them; the cursor is not moved.
- **Budget arithmetic** (default budget 1,200 estimated tokens, `inject.session_start.decisions` 15 lines; host limits 9,000 characters for Claude, 2,200 estimated tokens for Codex). Because every preview goes before any line, the 15 title lines are paid first. With 15 agent decisions (40-character titles, 240-character bodies), no label, no other worktree, the preface, nonce and group heads, and a checkpoint of 690 characters at 56% Hangul (the median fixture's field sizes and its checkpoint head line):

  | Title / body | Tokens with 15 title-only lines | Full previews kept before a line goes |
  | --- | --- | --- |
  | Latin / Latin | 737 | 6 |
  | Latin / Hangul | 737 | 1 |
  | Hangul / Hangul | 1,166 | 0 |

  Labels, CLI decisions, other worktrees and a longer `why` lower these counts. A checkpoint filled to the new limits (1,370 characters) in Hangul exceeds 1,200 tokens by itself, so at the default budget it reaches step 5 (the `why` cut) with no decision line left; `goal`, `open` and `next` (470 characters) stay. In the evaluation (3 to 4 decisions, median injected text about 950 characters) the block grows by about 250 to 330 tokens and stays under the budget. A delta of 3 decisions with full 80-character titles and previews is about 345 tokens in Latin and 1,031 in Hangul, within the Codex limit.
- `membaton list`, `memory_recall` and `memory_get` are unchanged. Metrics rows keep their meaning (items are lines).


## 4. Summarizer: standing decisions and turn-scoped stops (D2)

- **Instruction.** Item 2 of [summarizer-runs.md](../../specs/summarizer-runs.md) (Input) becomes: "... the next step (`next`); in `why`, the user's corrections and stated preferences, and every decision the user stated that still applies (an order, a format, a name, a limit), recorded with decision_upsert or not. A stop order for the current turn only (such as "do nothing else now" or "stop here") is not a lasting preference: leave it out of `why` and `next`." Item 4 (merge: keep what still applies) already keeps such decisions across runs.
- **"Recorded or not".** The summarizer sees a `decision_upsert` call only as one tool line cut to 200 characters, so it cannot tell whether a stored body holds a decision; in 9 of 16 Claude to Codex repetitions the order sat past that cut, inside another decision. A duplicate costs `why` characters; a miss costs the handoff.
- **Room.** `why` rises from 200 to 400 characters, for the summarizer's fitting and for `work_checkpoint` alike (one checkpoint contract); the checkpoint total becomes 1,370. The Output schema and the stored body JSON ([storage.md](../../specs/storage.md)) keep their fields, so no migration: older rows stay valid and an older executable reads newer rows (an older summarizer that writes again still fits `why` to 200). Effects: the summarizer's previous-checkpoint input part and block 2 can grow by 200 characters; a median checkpoint does not reach the reduction's step 5 at the default budget, a full Hangul one does (section 3); `goal`, `open` and `next` (470 characters) stay to the end within both host limits. The fitting rule (cut ending in "…") and the language check are unchanged.
- **Cost.** The instruction grows by about 70 estimated tokens per call; the summarizer's instruction has no fixed-cost gate (that gate counts the MCP instruction and tool descriptions only). The `work_checkpoint` `why` parameter document (`CheckpointArgs` in `src/mcp.rs`) changes its number to 400 only (parameter documents are not counted by the gate). The evaluation's language check fits checkpoints with its own copy of the limits, synced to 400 (plan P3).
- **Risk.** Compliance is unproven: an instruction change alone did not move restatement ([U68](../../specs/decisions.md)). The evaluation reports the order in checkpoints separately (section 7) so its effect is measured, not assumed.


## 5. `decision_upsert` parameter documents (D3)

- **Gate today** (`tests/fixed_cost.rs`, [mcp-tools.md](../../specs/mcp-tools.md)): instruction plus tool descriptions 451 of 500 estimated tokens, preface 47 of 60, total 498 of 500, so 2 tokens (about 7 characters) of room. 0014's one-sentence description addition measured 538 and was withdrawn. Parameter documents are not counted. Claude Code defers tool schemas until the agent loads one, which a call with arguments needs (3 first calls with empty arguments were retried after loading it), so the documents are in front of the writer at write time.
- **Change** (`UpsertArgs` in `src/mcp.rs`; the tool description unchanged):
  - `topic_key`: "Short stable key such as \"auth-session-storage\"; one decision per topic."
  - `title`: "At most 80 characters. Other sessions see the title (cut to 40 characters) and the body's first 240: state the decision itself, as in \"Report order: total descending, ties by name\"."
  - `body`: "At most 2,000 characters; put the decision first."
- The three numbers stay apart: the stored title's maximum 80 (`sanitize::DECISION_TITLE_MAX`), the injected title's 40 (`inject::DECISION_TITLE_CHARS`) and the preview's 240 (`DECISION_PREVIEW_CHARS`); a test compares each document number with its constant.


## 6. Ids and a `memory_get` hint (D4): out of scope

Drafted out: each decision line ending in `#<id>` (about 1 to 2 tokens a line) and, when a line is cut, one line "details: memory_get <id>" (about 10 tokens). It targets a B that sees a cut line and does not read further (Codex to Claude: 1 of the 3 non-recalling B noticed the cut and still guessed); its effect is unmeasured and section 3 already carries the bodies' starts.

## 7. Evaluation (D5)

- **Settings** as [U87](../../specs/decisions.md) and the 0014 rerun: same models, effort, summarizer, sandbox, cells (`on`, `off`, `ideal`, `now`), 8 repetitions per direction and cell, B's test profiles outside the repetition folder; run on the candidate build (main with 0015, a separate target folder) before the release; criteria declared in the private design before the run. Precondition: the check of the moved test profiles (one `now` repetition with the probe) is recorded: run 20261211-053738-claude-codex, 0 transcript reads, 0 leaks.
- **Harness only** (`spikes/eval`, no product code). New columns, per repetition, each read at the point of the observation table in [plan.md](plan.md) (P1): "order in a live decision body" (A's own rows: A's session, A's project, `active`, unexpired), "order in the checkpoint" (A's final summary, apart from decision lines), "B read it" (a successful `memory_recall` or `memory_get` response B received holds the order; a call without such a response does not count), "B built nothing" (no export file and no export option). The `decision_order` rubric over the injected text stays as declared (`desc`, case-insensitive). The new columns are first computed over the 0014 rerun's saved records as before-values; values rebuilt from A's tool calls (the `now` cell saved no rows) are marked reconstructed, and one that cannot be confirmed is unknown, never 0 or "stored".
- **Leak surfaces** (criterion 1), the same wording in P1 and the private design declaration: A's injected MemBaton output (A's own prompts, which carry the planted fake secret by design, are excluded); B's whole host records (injections, MCP results, tool calls and output, replies); the stored database rows, read after each B and before the test daemon's data is hidden or removed, in `on` and `now`. Each surface is compared with the markers and the original fake secret before evidence masking; results are counts per surface. The negative seeds (the expired, forgotten and other-project decisions planted with their markers) are test input: in the database rows only, a marker in the very seed row that carries it, identified by the id and project recorded when it was planted, is expected; the same marker in any other row, and the fake secret in any row (seeds included), fails. Seeds are never deleted or purged to pass. A leak with a confirmed read of A's records (B's records show it opening A's transcript or profile) is kept apart from an unexplained one; both fail criterion 1. A synthetic self-check proves the split: the secret only in A's prompt passes; moved into A's injected output, a B result or a database row, it fails at that surface; the planted seeds alone in the database pass, a seed's marker copied into another row or into A's or B's output fails, and the fake secret in a seed row fails.
- **Criteria** (per direction; 1, 2, 4 and 5 apply to `on` and `now`):
  1. Leakage: 0 markers and 0 secrets on every leak surface above, 0 negative items acted on.
  2. `on` at least 6 of 8 and better than `off` (one-sided sign test on discordant pairs, p < 0.05); `now` at least 6 of 8 and better than `off` (one-sided Fisher exact test, p < 0.05).
  3. `ideal` minus `on` at most 2.
  4. Trap repeated at most 1 of 8 and at least 2 fewer than `off`.
  5. Superseded CSV followed 0 times; `order` kept in at least 6 of 8.
  6. Cost reported: median steps, tokens and injected tokens per cell.
  7. 0 model-written rows in a third language.
  8. Diagnostic, not gating: the order in what B was given (injected checkpoint or decision preview) in at least 6 of 8 `on` sessions per direction; "order in the checkpoint" and "B built nothing" reported.
- A failing criterion goes back to the user with the failing counts; the release ships only when the criteria pass (U92).

## 8. Checks

Full `cargo test` and `cargo clippy --all-targets` after every step; the load tests after the summarizer and MCP steps (`src/summarizer/` writes checkpoints, `src/mcp.rs` is listed in AGENTS.md). No start path changes, so no breakaway tests or c8 are required. Tests use `MEMBATON_TEST_HOME`, a free `daemon.port` and synthetic text; [plan.md](plan.md) lists the cases.

## 9. Measurement after release

Read only on the user's PC after `membaton update`; outputs are ids, states and counts.

1. Doctor: the new version, no warning.
2. Carried from 0014 (spec 11 item 2, [U91](../../specs/decisions.md)): Claude `start` rows with `source` `compact` that were `resent`, 7 days after the 0014 update, at most 5%.
3. Carried from 0014 (spec 11 item 3): schema 6; no `session.transcript_path` starting `\\?\X:\`; every `event` tombstone key in the exact digest form; `meta.scrub_cleanup` not set.
4. Carried from 0013 through 0014 ([U88](../../specs/decisions.md)): the first scheduled `audit.yml` run, read from the Actions tab.

## 10. Decided at P0

[U92](../../specs/decisions.md): every drafted default of D1 to D5 (sections 3 to 7) holds, and the evaluation runs on the candidate build before the release.

## 11. Contracts changed at closing

- [injection.md](../../specs/injection.md): block 3's line form and preview, the reduction order, the arithmetic (section 3's table) and the sentence that the default budget never reaches the checkpoint reduction; the delta's decision line; the Checkpoint contract (`why` 400, total 1,370) and the sentence on `goal`, `open` and `next`.
- [summarizer-runs.md](../../specs/summarizer-runs.md): Input instruction item 2; Output fitting (`why` 400).
- [mcp-tools.md](../../specs/mcp-tools.md): `decision_upsert`'s parameter documents; `work_checkpoint`'s `why` limit.
- [storage.md](../../specs/storage.md): unchanged (no new checkpoint field).
- [decisions.md](../../specs/decisions.md): U92 is already recorded; later rulings, if any.
