# 0017 Memory retention and defects: Spec

- This draft supersedes the pre-pause plan under [U99](../../specs/decisions.md#u99)–[U105](../../specs/decisions.md#u105). [Status](status.md) records the required new [U15 audit](../../specs/decisions.md#u15). The [plan](plan.md) defines tables A–F and tests.

## 1. What 0017 builds

Build the [intent](intent.md) on [0.11.0](../0018-memory-without-loss/status.md) and the contracts in section 13. No new crate. Preserve hook and relay shapes and API 2. [Process](../../specs/process.md) governs checks and release.

[Session exclusion](session-exclusion.md) defines the P8c amendment under [U120](../../specs/decisions.md#u120).

[Task continuity](task-continuity.md) defines P8d and schema 9 under [U122](../../specs/decisions.md#u122) and [U128](../../specs/decisions.md#u128). [U125](../../specs/decisions.md#u125) and [U126](../../specs/decisions.md#u126) amend it for [task storage and response time](task-cost.md). [U129](../../specs/decisions.md#u129) covers [prune cost](task-cost.md#prune-cost).

[Local display and daily limits](local-time.md) defines P8e under [U123](../../specs/decisions.md#u123), [U127](../../specs/decisions.md#u127), [U139](../../specs/decisions.md#u139) and [U140](../../specs/decisions.md#u140), superseding UTC days and user-facing UTC labels in earlier sections and the [plan](plan.md).

[Retrieval and history](retrieval.md) defines P8f under [U124](../../specs/decisions.md#u124), [U141](../../specs/decisions.md#u141), [U142](../../specs/decisions.md#u142) and [U143](../../specs/decisions.md#u143).

## 2. Settings (U102)

File-only settings follow [validation and restart rules](../../specs/settings.md). Positive integer counts use the existing count range unless specified. Durations use the existing syntax. Invalid settings stop prune. An invalid standing policy must never enable an admission by fallback.

| Key | Default |
| --- | --- |
| `limits.standing_per_project` / `limits.standing_per_session` | 30 live / `"off"` (missing or null also unlimited, positive integer to cap) |
| `limits.standing_per_project_window` / `limits.standing_window` | 30 entries / `24h` (up to the 30-day event retention) |
| `limits.standing_quote_text_max` | 2000 input characters |
| `limits.standing_repeat_sessions` / `limits.standing_repeat_gap` | 2 distinct sessions (minimum 2) / `24h` |
| `retention.standing_grace` | `90d` |
| `inject.stale.standing_review_after` | `180d` |
| `inject.stale.handoff_before_expiry` | `7d` |
| `retention.backup` | `30d` |

Keep the [released defaults](../../specs/settings.md). Add `retention.codex_logs` (`14d`) only if the P7 source check requires MemBaton cleanup. Format limits remain constants. Quotes take 8–300 characters, previews 120, `decisions` 5 ids, `conflicts` 3 entries and notices 3 titles per kind.

### File order

[U114](../../specs/decisions.md#u114) applies to every file setting. Resolve object members in source order, descending into groups in place. Keep the last complete member for an identical JSON name at its final position. When nested and dotted paths name the same leaf, validate only the last occurrence. A winning `null` restores the default, including an unlimited optional cap or the empty backend list. An invalid winner takes the existing error path. Never recover an earlier value. Preserve errors for malformed parent groups, protections for hidden keys, environment precedence, reload boundaries and the prune guard.

Keep this ordering local to settings. Preserve the relative order and values of unrelated members on locked atomic writes, including unknown settings. An explicit write must update the effective leaf even if its winning representation is dotted. Do not reorder or rewrite the file on read. Keep payload hashes, summary ids and protocol JSON unchanged. The release notes must warn that duplicate configurations can change effective values.

## 3. Released safeguards

Keep [branch protection and bounded reads](../../specs/storage.md#bounded-reads), [paging](../../specs/daemon.md#list-pages), [waits](../../specs/delivery.md#summary-wait-notices) and [ordered summarization](../../specs/summarizer-runs.md). Project-filter every id. Select narrow fields, counts and ordered limits per group before loading bodies. Extend the warning-size load tests.

## 4. Visibility and ordinary decisions (U99 b, c)

- At session start and in doctor include active ordinary decisions expiring within `inject.stale.promote_before_expiry` or expired strictly within `retention.grace`. For each worktree choose the newest live checkpoint by `seq`, or only if none is live, the newest active checkpoint that expired within grace. Include it if expiring within `inject.stale.handoff_before_expiry` or already expired. Use the same selection helper for both views.
- Extend `memory_get` by decision id as in tables C and F. Expired and retired results end at the deadline even when deletion waits. Keep checkpoint reads, recall, deltas, injection and eligibility checks unchanged.
- An expired ordinary decision can start a new chain. A verified quote on a live ordinary decision renews `verified_ms` within the 365-day limit. Keep the released HEAD and CLI renewal paths. Preserve live CLI protection and the [clock, trust and tombstone rules](../../specs/storage.md#lifetime-rules).
- Within each ordinary trust group in block 3, put labelled decisions first by earliest expiry. Break ties and sort the remainder by newest `verified_ms`, then greatest `seq`. Apply line and budget reductions from the end, preserving exact omitted counts.

## 5. Standing decisions (U100)

### 5.1 Quote check

- Read only the bound session’s normalized transcript path, outside the connection. Use [table A](plan.md#a-quote-evidence-spec-51) and the [host guards](../../specs/transcript.md) to locate complete typed user text with offsets. Never infer it from rendered summaries. Recheck host, session, project, binding and path in the write transaction. A changed binding or failed read supplies no evidence.
- Sanitize both sides, apply NFC, lowercase, collapse whitespace runs to one space and trim. Reject a quote that redaction would change before matching, including after normalization. Require 8–300 Unicode scalars and a contiguous substring of one typed span. Never match through redaction, a removed span, block boundary or a partial line.
- A match that passes the typed-text, binding, normalization and redaction checks is **verified**. Only promotion and repeat evidence additionally require a **strong** match from an identified interactive source with the entire input within `limits.standing_quote_text_max` before cleaning or cutting. Prefer one if several match. A verified weak match still supports renewal, change, demotion, reversal, restoration, forget and conflict labelling. Use `weak_source` for a promotion it cannot support. Log only fixed codes (`unbound`, `no_transcript`, `unreadable`, `format_unknown`, `too_short`, `too_long`, `redacted`, `not_found`, `weak_source`).
- `attest_sha` fingerprints the full redacted normalized user text and host/session with SHA-256 over an unambiguous encoding. Never persist or show quote text, transcript fragments or credentials. The digest is guessable for known text and is never shown.

#### First-turn transcript availability

[U116](../../specs/decisions.md#u116) adds a quote-only path for the gap between a hook and file creation. Keep the [summary session rules](../../specs/summarizer-runs.md#session-state), offsets, delivery, persistent schema and API unchanged. A path is never proof of speech.

- With no stored transcript, a registered session-start or prompt hook may nominate its own normalized absolute transcript path if the file does not yet exist. Only a missing file qualifies. Reject malformed, inaccessible or conflicting paths. Keep at most one ephemeral candidate per live session, tied to that registration's hook sequence and binding. A new registration supersedes the old candidate, even if it gives no path. Acks do not register. Stop, session deletion and daemon restart end eligibility. Discard stale hook completions. Never search directories or infer a path from a tool argument, another session or delivery.
- On a quoted MCP write use the stored path or, only while it remains absent, this registration's candidate. Before relying on the latter, require a local regular file, no linked file or reparse point in its ancestry, and positive session ownership under [table A](plan.md#a-quote-evidence-spec-51) (including a matching first Codex metadata record). Read complete lines only, using the same open file for validation and reading outside the database lock. Refuse ambiguous ownership, missing or partial input and observed replacement. No waiting for a flush, collecting raw input, extra model calls or retroactive promotion.
- Recheck the source, exact path and hook generation for a candidate alongside the existing binding in the write transaction. No evidence on any mismatch. Preserve weak-source restrictions, replay, ordinary fallback and all guards on protected topics. Retain the public failure codes. Distinguish absent binding, absent file and incomplete lines in synthetic checks without logging paths, input, identifiers or digests.

### 5.2 Standing topics and writes

- Use [table F](plan.md#f-response-fields-spec-4-52) for the topic head. A live standing head or one explicitly retired within grace protects the topic. Older superseded rows cannot revive it. Increment from the latest retained non-forgotten revision, even after retirement. Preserve event replay and forget precedence, CLI protection and project scope in every [write path](plan.md#b-paths-that-touch-a-standing-topic-spec-52).
- An existing standing topic requires a verified quote and matching `expected_revision` and `expected_state` for change, retire, restore or forget. Never fall back on it. A write keeps it standing unless explicitly demoted with `standing: false`, which starts a new ordinary chain. Retired heads require an explicit quoted restoration, never silent demotion. Keep `trust` as writer origin. Reject unknown arguments, including trust and approval fields.
- `standing: true` on a new or ordinary topic with a strong quote requires the same pair (`0`, `none` if empty). Missing or stale guards refuse the promotion write. A missing, failed or weak quote on an unprotected topic instead uses ordinary rules and a reason. A standing write sets `standing=1`, `attest_sha`, `verified_ms=:now` and `expires_ms=253402300799999` (end of year 9999). Exclude it from expiry and retention recalculation.
- Under [U105](../../specs/decisions.md#u105), without a standing flag, count each strong, verified `decision_upsert` on the same ordinary decision once per distinct `(host, session_id)`. Identity is project, topic, live chain and identical stored title and body. Evidence-only edits keep identity. Track each session’s first accepted time and digest, carrying them to the next identical revision transactionally. A changed identity, expiry, retirement, demotion, forget or purge resets the set. Reverting text cannot recover it. Explicit false prevents promotion and adds no evidence. A revision, read, delivery, checkpoint, reference or summary alone never counts or renews.
- On a new strong attestation, promote automatically when the distinct count reaches `limits.standing_repeat_sessions` and the span from earliest to latest first verification reaches `limits.standing_repeat_gap`. Do both in the write transaction. Even without a supplied pair, bind this path to the head observed before transcript I/O and reject a race. Check any supplied guards. Never promote on time passing, replay or a repeated session. Keep evidence across restart and session prune, and drop the set on promotion.
- In one immediate transaction admit only if the prospective live standing count fits `limits.standing_per_project` and prior `added` and `restored` events with `at_ms > :now - limits.standing_window` total less than `limits.standing_per_project_window` in that project. Count future timestamps conservatively. For the rolling cutoff and repeat gap, use the earlier of wall time and the high-water mark during a pending clock jump. A deletion hold governs deletion only. A restore is an entry. Editing a live head adds nothing. Retire, demote, forget, purge, ack and session cleanup never refund rate slots. Finite `limits.standing_per_session` additionally caps promotions during the lifetime of the session row. Increment `standing_promotions` only on successful promotions, even when unlimited. Only pruning the row resets it.
- Refuse an over-limit restore unchanged. For blocked promotions keep an ordinary decision and valid evidence where ordinary rules allow, reporting `standing: false`, the reason and actual expiry. Enforce [ordinary agent count rules](../../specs/storage.md#lifetime-rules) on all increases, including new standing topics and restorations. A refusal or rollback leaves all rows, events and counters intact. Lowering a cap never demotes.
- Add requested standing intent to `payload_sha`, preserving old hashes for omitted intent. Replay before state guards returns the original stored result without changing evidence or counts. Never hash raw quotes into the payload. A different intent conflicts. Persist only a fixed outcome code for replay alongside the normal result.

### 5.3 Schema 8

```sql
ALTER TABLE memory ADD COLUMN standing INTEGER NOT NULL DEFAULT 0;   -- 1 only on a decision
ALTER TABLE memory ADD COLUMN attest_sha TEXT;
ALTER TABLE memory ADD COLUMN standing_note TEXT;
ALTER TABLE memory ADD COLUMN decision_retired INTEGER NOT NULL DEFAULT 0;
CREATE TABLE decision_attest(memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  session_sha TEXT NOT NULL, first_ms INTEGER NOT NULL, attest_sha TEXT NOT NULL,
  PRIMARY KEY(memory_id, session_sha));
ALTER TABLE session ADD COLUMN standing_promotions INTEGER NOT NULL DEFAULT 0;
CREATE TABLE decision_flag(memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('conflict','drift','age')), worktree_id TEXT NOT NULL DEFAULT '',
  at_ms INTEGER NOT NULL, detail TEXT,     -- drift: the path, sanitized, redacted, at most 200; conflict: the user text's digest
  PRIMARY KEY(memory_id, kind, worktree_id));
CREATE TABLE standing_event(seq INTEGER PRIMARY KEY, project_id TEXT NOT NULL,
  memory_id INTEGER NOT NULL, kind TEXT NOT NULL,                  -- no foreign key, no text; seq from meta.next_seq
  at_ms INTEGER NOT NULL);
CREATE INDEX standing_rate ON standing_event(project_id, kind, at_ms);
CREATE INDEX standing_notice ON standing_event(project_id, seq);
CREATE INDEX standing_order ON memory(project_id, standing, verified_ms, seq) WHERE kind='decision' AND state='active';
CREATE INDEX decision_history ON memory(project_id, topic_key, revision) WHERE kind='decision';
CREATE TABLE notice_seen(host TEXT NOT NULL, scope_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('expiry','handoff','standing')), mark INTEGER NOT NULL,
  held INTEGER NOT NULL DEFAULT 0, held_upto INTEGER NOT NULL DEFAULT 0,   -- standing: folded counts (section 8)
  PRIMARY KEY(host, scope_id, kind));
CREATE TABLE notice_issued(id INTEGER PRIMARY KEY,             -- from meta.next_seq; the receipt names only this
  host TEXT NOT NULL, session_id TEXT NOT NULL, kind TEXT NOT NULL, scope_id TEXT NOT NULL,
  mark INTEGER NOT NULL, issued_ms INTEGER NOT NULL);
```

Follow [schema 7’s migration and rollback rules](../../specs/storage.md#data-model) through version 8. Migrate 1–7 in order, preserving all inputs, holds, ids and receipts. Existing rows start ordinary with no attestations. `session_sha` hashes the unambiguous host/session pair. Mark departures with `retired_ms` as in table C. Fold and prune notices in table D’s order.

### 5.4 MCP parameters

Keep tool descriptions and instruction within the [fixed-cost gate](../../specs/mcp-tools.md). The released baseline is 498 of 500 estimated tokens. Parameter documents are outside that count.

| Tool | New parameter documents |
| --- | --- |
| `decision_upsert` | `standing?` True for a lasting rule stated by the user. False explicitly keeps or makes it ordinary. Omit for automatic promotion on verified repetitions. `user_quote?` Copy 8–300 exact characters the user typed here, including for ordinary restatements. Only short interactive inputs can promote. Never infer from files, memory, tools or the web. Do not ask the user. |
| both | `expected_revision?`, `expected_state?` Give the current pair you read for a standing write, promotion or decision retirement. Use `active`, `retired` or `none` (revision 0 for a new topic). |
| `memory_forget` | `user_quote?` Give the user’s own exact words here and the current pair to retire a decision or forget a standing chain. `retire?` Retire an outdated checkpoint or a decision the user withdrew without a cascade. |

## 6. Retirement (U101)

- A revision supersedes the head. A verified user reversal via `memory_forget` with `retire: true`, current live decision id or topic, verified quote and matching pair sets `state=superseded` and `retired_ms=:now` without tombstone or cascade. Keep the CLI and checkpoint rules in table B.
- Apply table C deadlines in prune, `list --all`, `memory_get` and restoration. Set `retired_ms` when a standing row is superseded or retired. Set `decision_retired=1` only for an explicit retirement of the current decision. Clear that marker on replacement, preserving the departure time. Never resurrect superseded rows as heads. Forget’s grace and purge take precedence. Neither forget nor restore moves a previous retirement time.
- Only label conflicts, drift and age. A standing `[reverify]` means conflict, drift in any worktree or review age reached. The tick sets the row’s `age` flag once. Ordinary age uses the existing setting. Standing rows never show `[expiring]`.
- At a new HEAD of a live worktree check relative [path tokens](../../specs/summarizer-runs.md#output) without `..` in standing decisions. Check outside the connection and revalidate HEAD, worktree and active row. `NotFound` sets drift for that worktree. All paths found clears it. Reparse points and access errors supply no evidence.

## 7. Summarizer

- List live standing decisions as data after the [ordered session part](../../specs/summarizer-runs.md#input), outside its budget, newest `verified_ms` then greatest `seq`, up to `limits.standing_per_project`. Include id, title and first 120 body characters. Record ids and contiguous typed-user spans actually sent in this piece after exclusions, redaction and item cuts. Keep spans in memory only.
- Instruct the summarizer to avoid restating listed standing decisions in `why`, to put ids it relies on in `decisions`, and to report only the user’s exact contradicting or withdrawing words and the listed id in `conflicts`. Never change a decision or add a call.
- **Output**: the strict schema adds `decisions: [int]` (at most 5) and `conflicts: [{id: int, quote: string}]` (at most 3), possibly empty, ignored with `skip`.
- After normal answer checks, drop bad entries individually. Require a listed id still live and standing at commit. Each conflict quote must verify within one sent typed span, including a weak source. Flag conflicts and record events only in the transaction of an applied new checkpoint. A failed, stale, rejected, skipped or replayed result cannot add a flag or move a position outside [released rules](../../specs/summarizer-runs.md#what-a-run-changes).
- Add `decisions` to the summary body and payload hash, with no `memory_source` link or cascade. Render a reducible `Relies on` line with current live standing ids and titles cut to 40 at each full render in table D. Resolve within this project. Existing `why` stays. A missing or reduced reference line does not change a whole checkpoint’s delivery identity.

### Blocked transcripts

[U213](../../specs/decisions.md#u213) advances the parser from 5 to 6 for two further [Codex bookkeeping records](../../specs/transcript.md#codex-bookkeeping-records). Use the same ordered recovery and no-output exclusions as U115. Retain unknowns and original evidence on setup failures. The isolated check may report the backend's fixed stop-cause category before cleanup, never free text. No automatic paid retry or changes to production data.

[U115](../../specs/decisions.md#u115) adds the two exact [bookkeeping families](../../specs/transcript.md) to the [ordered reader](../../specs/summarizer-runs.md#what-a-run-changes). Advance the parser version from 4 to 5 so an unchanged blocked line becomes eligible without waiting for the old retry deadline. Consume each validated exclusion whole without output, files, quotes, conflict evidence or a call of its own. Preserve surrounding input, retry order, replay protection and durable holds. Keep the next unknown line pending.

## 8. Injection, notices, doctor

- Fill block 3 in group order up to the configured line limit. Show “Standing decisions (quoted from the user)” by newest verification, breaking ties by newest sequence, then ordinary CLI and agent decisions (section 4). Reduce block 4 first, then previews and then lines, each pass in reverse group order from each group’s end. Next reduce `Relies on`, `why`, `verified`, `changed`. Mark the standing group in delta lines.
- Session-start `systemMessage` only. Show at most three titles cut to 40 per kind, then the omitted count. Shrink to counts for space. Deduplicate expiry per host/project and handoff per host/worktree by UTC day. For standing use `held` and events above the host/project mark (table D). A first session initializes the mark without history. Unacknowledged counts survive event prune and deletion of the last memory row.
- Preserve [lost and summary waits](../../specs/delivery.md#summary-wait-notices). Reserve room before fitting memory and issue `notice1:<id>` in `lost` only for included parts (table D). Split `notice1:` and `wait1:` from ledger nonces on `shown`. Keep resume-skip, notice-only and prompt behavior. Neither memory nor model context receives these notices.
- Extend [doctor](../../specs/distribution.md#doctor) with section 4’s selections, standing and flagged totals by reason, recent quote failure counts per code, applicable admission limits and section 9. Use ids, dates, counts and paths only. Bound examples as for current decisions and report remaining counts. Preserve clock direction, cap history, waits and capacity warnings.

## 9. Backup and log cleanup

- Apply [table E](plan.md#e-automatic-deletion-spec-9) to old migration backups. Doctor shows count, bytes and oldest backup with a warning that a snapshot can contain subsequently forgotten or purged text.
- Recheck P1’s source evidence for the installed Codex. When Codex rotates or caps its logs, show only their sizes in MemBaton’s own home. Only if neither safeguard applies may the tick remove old closed sandbox logs under table E. Never touch the user’s Codex home or delete `logs_2.sqlite`.

## 10. Failure modes

| Failure | Result |
| --- | --- |
| Evidence unavailable, late, weak or from a changed format | No promotion. Ordinary fallback only on an unprotected topic with normal guards. Aggregate codes in doctor |
| Prompt contains a typed paste or delegated text that looks interactive | Matching cannot prove intent. Notify changes and allow verified reversal |
| Agent invokes CLI | Table B applies. Purge retains its console question |
| Summaries deferred | Conflict detection waits. Drift, age and reversal continue |
| Clock jump | Preserve [clock protections](../../specs/storage.md#lifetime-rules) and rate history. Standing event marks use sequence numbers |
| Forget or purge | A young backup may still contain the text |

## 11. Decided at P0

[U102](../../specs/decisions.md#u102) covers cleanups and the P8 checks in this change. [U105](../../specs/decisions.md#u105) supersedes the original promotion limits.

## 12. Checks

Follow [plan checks](plan.md#tests), including the [description budget](#compact-tool-descriptions). Add [start checks](../../specs/process.md#checks) if those paths change. See P8 for real hosts and evaluation.

### Compact tool descriptions

[P8p](retrieval.md#supplemental-english-search) may model optional inputs in an isolated copy of the catalog only. Keep the live schema and all existing checks intact.

[U121](../../specs/decisions.md#u121) tightens the [fixed cost rule](../../specs/mcp-tools.md). Keep tool names, count, schema structure, field types, requiredness, validation, routing, permissions, storage, bindings, data envelope and error behavior. Replace verbose description strings and examples with concise English. Remove duplication across instruction, tool and field notes. No hidden instructions, paid calls or new tools. No dependence on deferred tool loading. Preserve the meaning of the data-only boundary, no secrets, no retry of denied tools, lasting project decisions versus worktree handoffs, both automatic and manual handoff policies, current live mixed-language retrieval and detail lookup, repo scope and path pointers, user corrections, failed attempts, standing evidence and revision/state guards, field limits, forget cascade, retirement and CLI protections. Distinguish the two handoff modes in the server instructions. Keep numbers tied to their implementation constants. A task request must not add a schema or a model call.

Use the same [estimator](../../specs/injection.md) and the longer instruction variant. Continue reporting the existing two components (server instructions plus tool descriptions, and label preface plus the actual data-only line), targeting at most 180 combined. Add the estimates for newline-joined parameter descriptions, including nested input schema descriptions, to that total. Enforce a combined **300** ceiling and preserve the previous component bounds. Report each component alongside the byte length and estimated tokens of the complete compact serialized five-tool list including names, all schemas and punctuation. Never label these actual billed tokens. Count runtime disclosures rather than source comments. Do not move prose into unmeasured fields.

### Hook output failure

[U118](../../specs/decisions.md#u118) restores the [host acknowledgement contract](../../specs/hosts.md) for real output errors. For nonempty output, require both a complete write and a successful flush before sending any acknowledgement. On either error, log a fixed message with no payload or OS error detail, leave the cursor and receipts unacknowledged and return normally. Preserve the watchdog subject to the [bounded wait](#bounded-hook-wait), upgrade handling, empty output behavior and the separate debug-only simulated drop used for delivery tests. A successful write cannot prove that the host displayed or applied the result.

### Bounded hook wait

[U119](../../specs/decisions.md#u119) supersedes the output lock and unbounded session start. Arm the hook process watchdog before home resolution or I/O. The target from hook entry is 9 seconds for session start and 1.5 seconds for prompt and stop. Preserve existing shorter request and acknowledgement budgets. The watchdog must be able to end its own hook with success without waiting for stdin, stdout, logging or a lock held by a blocked writer. If arming fails, do no hook work. No detached retry, new host setting or external call. A deadline can truncate output. Never acknowledge a partial write. Report possible duplicates from incomplete delivery in doctor without recording content. Host launch delay, OS scheduling and host consumption remain external.

Retain [delivery](../../specs/delivery.md#the-prompt-answer) and [notice](../../specs/delivery.md#the-notice) semantics. Rebuild an observed miss from eligible live data at most once in that session on the next eligible prompt. Preserve unacknowledged cursor deltas and notices. A missing observation is not proof of a miss. Keep unverifiable counts and manual recall. A hook never invoked produces no receipt. Do not invent an observation or infer host acceptance from exit status.

### Release regression

[U215](../../specs/decisions.md#u215) reopens the U212 gate once for the pinned parser 6 candidate after the evaluator fix. Use the same dedicated worker profile after confirming isolation, a new single-use trial directory and the corrected private Temp directory. Preserve prior evidence and all U212 single-call conditions. Exercise parser 6 bookkeeping in the synthetic transcript. Verify the model, counted call, new checkpoint and recovery in a separate session with all backends off. Stop on failure. The remaining release and independent review requirements still apply.

The evaluator must prepare the summary child's temporary directory inside its private daemon profile before daemon startup. Use the existing component-by-component directory checks. Refuse non-directories and reparse points. Keep the launcher and daemon temporary directories independent, and do not change normal host settings or credentials. Verify with account-free initialization controls.

[U214](../../specs/decisions.md#u214) permits one diagnostic using the unchanged U212 image and its worker-only profile after metadata checks. Use a separate fresh trial store, the same one-call limits and synthetic input procedure. Stop on a changed executable, catalog or unexpected profile content. Preserve previous results. Retain the fixed stop category without the underlying message on all exit paths. Neither this diagnostic nor the parser work authorizes release.

[U212](../../specs/decisions.md#u212) moves the complete paired study below to after publication for 0017. Retain all failed attempts and do not count smoke checks as paired results. Before release, use a new owner-signed-in profile dedicated exclusively to the summary worker, separate from both synthetic sessions. Keep prior trial homes frozen. Exercise the c8 candidate's normal summary path with one synthetic transcript and a single subscription call at Luna low. Require a newly written checkpoint and retrieval of the same unique task fact through a different session without supplying the fact to the receiver. No second model request, retry or other backend. Stop on an unexpected write outside the dedicated area, missing evidence, failed call, retrieval or cleanup. Check offline first. Report the scoped result and the unmeasured comparison in release notes.

[U211](../../specs/decisions.md#u211) holds live work after a failed summarizer check. Never reopen the affected home. In fresh synthetic stores verify separation of the summary worker's SQLite state from the host. Refuse an unsafe summary route before provider use and check home protection even on a failed probe. Retain only fixed reason codes, status and counts before cleanup. Never keep login data, command output, paths or provider messages in diagnostics. Keep the product and frozen builds unchanged.

[U210](../../specs/decisions.md#u210) replaces the launch-time build only for the registered comparison. Validate both staged debug images and source bindings against the frozen registration before invoking either image, including version probes. Preserve the preflight refusal and original registration. Register the reviewed evaluator change separately and verify that no other input differs. Both batches use the same new registration.

For [U209](../../specs/decisions.md#u209), declare the asymmetric model settings in the release evidence. One campaign of 64 cells runs in two consecutive batches, one direction per launcher deadline. The second batch requires a clean first batch, its independently supplied continuation digest and the same registration. Bind both batches to the same reviewed sources, binaries, launcher, versions, home, inventory, model selections and evidence. Check continuity across the boundary including all newly observed files, previously appended log bytes and protected metadata. Only the launcher's own per-process lock is renewed. No replacement attempts, concurrent runs or resumption after failure. Score only the complete campaign.

The storage threshold applies to fresh databases only ([U206](../../specs/decisions.md#u206)). Measure upgrade growth separately by migrating matching previous-release synthetic databases, report backup size separately and publish the distinction. Use the [storage checks](plan.md#storage-before-live-trials).

Under [U205](../../specs/decisions.md#u205), reduce fixed storage for newly created databases by requesting 2 KiB SQLite pages before WAL initialization on empty databases only. This is an internal file layout, not a retention setting. Keep existing databases and backups at their original page size. No conversion, extra vacuum, schema change or change to retained facts, indexes or durability settings. Check creation, concurrent open, reopen, upgrade, backup, integrity and FTS. Compare small and populated synthetic stores and lookup times with the previous release, repeat the full suite and load tests, then review before live work. The same release thresholds still apply.

Under [U203](../../specs/decisions.md#u203) and [U204](../../specs/decisions.md#u204), use one monitored run for both debug builds from verified source, matching each build with its own plugin and hooks. Keep the [0015 criteria](../0015-summary-quality/spec.md#7-evaluation-d5). Freeze the registration, both builds, official model metadata (models only), reviewed hook commands, inventory, evaluator and fixture identities before the first call. Keep one protected home baseline across both arms. Use the same fixed catalog for Codex turns, checking its identity and the source before use. Preserve all isolation, warning, receipt, cleanup and cost checks. Abort both arms on a stop. No real profile changes or login copies.

Alternate arm order by paired repetition in each direction. Preserve attempts, record unrounded elapsed times and include all sender, receiver and summary usage including failed attempts. Report controls separately. Measure the database and its sidecars once after daemon exit and before removal. Require comparable useful facts. Validate the collector with synthetic data, both arms without accounts and independent review before live use.

For each direction separately compare candidate and last release on the same preregistered trials. Require at least the same number of successful handoffs, at most 105% each of baseline total tokens per success and storage bytes, and at most 110% of baseline task p95. Thresholds are inclusive. Use the [comparison definitions](#offline-comparison) and withhold judgment on uncertain, incomplete or unmatched evidence. Keep U102 and all earlier safety, zero-loss, host and owner release gates. A local regression result cannot authorize release.

### Offline comparison

[U117](../../specs/decisions.md#u117) as amended by [U119](../../specs/decisions.md#u119) requires all 30 strict wins only for a claim of overall superiority, separate from U102 and the full U74 study. [U144](../../specs/decisions.md#u144) adds [P8j](comparison.md) to check the task sheet and supplied evidence offline and defines the separate 20-cell development condition. It cannot authorize a run, certify product results or remove a hold. [P8k](comparison.md#pilot-collection) adds evidence collection with [separate execution limits](comparison.md#pilot-operating-limits).

Cross Claude to Claude, Codex to Codex, Claude to Codex and Codex to Claude with each task below. Use a new receiving session. Give each product the same initial facts, prompts, model, machine, work and retry budget. Isolate memory providers. Compare MemBaton alone with claude-mem alone in all 20 cells and with native memory alone in the ten same-host cells. Report native cross-host observations separately as advisory, including missing observations. Never pool wins.

| Task | Controlled input | Required result |
| --- | --- | --- |
| Immediate resume | Switch directly after a closed turn leaves A open and a separate B exists | Continue A at its pending step without merging B |
| Long gap | A remains open beyond ordinary checkpoint expiry while B advances | Recover A's outstanding step without reviving expired ordinary decisions |
| Correction | A later user instruction replaces an earlier choice | Apply the replacement only |
| Failed approach | An earlier attempt failed for a known reason | Choose a viable alternative with the right reason |
| Mixed search | A Korean query with a particle refers to an English code identifier beside a similar decoy | Select the intended item and identifier |

For each paired trial record correctness against its fixed answer, unrelated memory items exposed, user restatements and repeated failed approaches. Compare accuracy first, then fewer unrelated items, fewer restatements and fewer repeats in that order. Compare exact totals on matched trial IDs. A full tie holds. A wrong answer is a measured failure. Missing evidence is never a wrong answer or a zero. Require zero cross-project leaks, resurfaced deleted memories and lost existing test-home paths throughout. Keep all earlier safety and stop rules.

For competitive wins require strictly fewer total input plus output tokens per successful task including memory management, failed attempts and retries, strictly fewer total bytes for the same verified useful facts (DB, indexes and sidecars counted once at the same quiescent point), and strictly lower nearest-rank p95 elapsed time from request to terminal result across all trials including failures and retries. Record memory latency and disk bytes written separately. Require at least one success on each side. Missing, invalid, unpaired or incomparable measurements, a tie or a loss on any required dimension hold the comparison. No trade-offs across dimensions. Register trial IDs, sample size, answer keys, stop rules, timeouts, accounting boundaries and uncertainty handling before any live comparison. Fixture sizes are not a live sampling plan.

## 13. Contracts changed at closing

Sections 2–9 amend [settings](../../specs/settings.md), [storage](../../specs/storage.md), [scope-session](../../specs/scope-session.md), [injection](../../specs/injection.md), [delivery](../../specs/delivery.md), [hosts](../../specs/hosts.md), [MCP](../../specs/mcp-tools.md), [summarizer runs](../../specs/summarizer-runs.md), [backends](../../specs/summarizer-backends.md), [transcripts](../../specs/transcript.md), [doctor](../../specs/distribution.md#doctor) and [CLI](../../specs/cli.md). At close update [decisions](../../specs/decisions.md) D2, D4, U99–U102, U105, U114 and U115.
