# 0017 Memory retention and defects: Plan

- Status: P0 decided (U99 to U102); spec audit PASS (audit 4). Built on `main`; checked and reviewed commits are pushed ([U94](../../specs/decisions.md#u94)); the release only on the user's word.
- Each step changes the spec first when a contract moves, then the code (a failing test first), then its checks, then a Codex review of the step's diff until ACCEPT, then the push. Private evidence in git-ignored `artifacts/0017/`; host, tool and crate versions only there. Contracts move into [docs/specs/](../../specs/) at P10 (spec 13).
- Run one Cargo command at a time. Full checks run `tether --timeout 3600 -- cargo test --no-fail-fast` and `tether --timeout 1800 -- cargo clippy --all-targets` without warnings. Load tests run `tether --timeout 3600 -- cargo test --test concurrency -- --ignored`. A start-path change adds `tether --allow-breakaway --timeout 1800 -- python -I scripts/run_breakaway_tests.py` and c8 for both hosts under attached `tether --allow-breakaway` from a plain terminal, never under `jobrun` ([U24](../../specs/decisions.md#u24)). An edit confined to breakaway tests adds just the script. For long runs add `--log artifacts/0017/<name>.log` before `--`.
- Tests use `MEMBATON_TEST_HOME`, a free `daemon.port`, the policy functions' wall-clock argument or `MEMBATON_TEST_CLOCK_OFFSET_MS`, synthetic transcripts of both hosts and stub backends; no host or paid call, no real secret.

| Step | Work | Check |
| --- | --- | --- |
| P0 | Codex audit of [spec.md](spec.md) and this plan to PASS | `status.md` records PASS |
| P1 | Settings of spec 2; defects D2, D3, F5; the R4 test and its outcome; the doctor's cap count; Codex's own sources on rotating or capping `logs_2.sqlite` and `.sandbox` logs, read and recorded privately; fix test-only unrunnable-backend fixtures that open Windows 16-bit dialogs, keeping the start-failure assertions; diagnose and fix the intermittent Git lookup failure in daemon tests while preserving production limits and timeout coverage | Tests; no new WOW64 event 1109 from the changed tests; full checks, load tests |
| P2 | Eviction (spec 3); block 3 order; `memory_get` states and fields (tables C, F); the doctor's decisions and handoffs lines | Tests; full checks, load tests |
| P3 | Schema 7 and migration; `notice_seen`, `notice_issued`; expiry and handoff notices with receipts (spec 8) | Tests; full checks, load tests |
| P4 | Quote check (table A); standing topics, writes, guards, caps, renewal (spec 5.2, table B); decision retire and grace (spec 6, table C); `standing_event` | Tests; `tests/fixed_cost.rs` 498; full checks, load tests |
| P5 | Standing in injection and deltas; labels, `age` and drift flags; the standing notice (table D); doctor's standing lines; `list`, `show` | Tests; full checks, load tests |
| P6 | Summarizer (spec 7) in every backend, fixed sample and stubs; `Relies on` in every place of table D | Tests; full checks, load tests |
| P7 | Backup cleanup and doctor line; the Codex-log path P1 found (table E) | Tests; full checks, load tests |
| P8 | Host spikes (U102): at an MCP call in the same turn the user's prompt is already in the transcript; the session-start `systemMessage` reaches the user and not the model; Codex `UserMessage` items hold no hook or injected text; a few short sessions per host, test homes, test-only `CODEX_HOME` with `-c features.hooks=false` where hooks are not needed. Then the paid evaluation (U102): 0015's design and criteria on the candidate build, 8 per direction, criteria declared first | Spike and evaluation reports (private); summary in `status.md` |
| P9 | Whole-change Codex review to ACCEPT; the release on the user's word; `membaton update` and doctor read | Review; CI build; doctor |
| P10 | Contracts moved (spec 13), decisions updated, State closed with the next action | `status.md` |

## A. Quote evidence (spec 5.1)

| Host | User text | Never |
| --- | --- | --- |
| Claude | A `user` record without `isMeta`, `isCompactSummary` or `isSidechain`; `message.content` as a string or its `text` blocks; a text the Harness records table types as typed | `tool_result` and image blocks; `attachment` (hook context, notices), `system`, `assistant` records; a text opening with any tag of that table even when incomplete; a text holding `<pasted_content>` or a `membaton-data` tag left after removing well-formed blocks |
| Codex | `event_msg` with `payload.type` `item_completed` and `item.type` `UserMessage`, its `text` content entries | `response_item` (preambles, developer text), `compacted`, `HookPrompt`, every other type; other content entry types |

The window starts at the first LF after the file's length minus 8 MB (the whole file when smaller) and ends at its last LF; unparsable or non-UTF-8 lines are skipped; a non-empty window with no record of the host is `format_unknown`. One helper, shared by both hosts, removes well-formed `membaton-data` blocks and then excludes a text with any tag left or incomplete; its fixtures run for both hosts. The summary's parser keeps its own lenient rules, and quote evidence never uses them.

## B. Paths that touch a standing topic (spec 5.2)

| Path | Effect |
| --- | --- |
| MCP `decision_upsert` | With quote, `expected_revision` and `expected_state`: create, promote, change, demote, restore (only after reading `retired`). Without: refused on a standing topic; an ordinary write elsewhere. A live CLI head: refused with the CLI message, quote or not |
| MCP `memory_forget` | `retire` of a decision, or forget of a standing chain, with quote, `expected_revision` and `expected_state`; forget then runs as today (cascade, tombstone, two-step plan). A live CLI decision: retire refused with the CLI message, forget keeps its chain-trust check |
| `work_checkpoint`, summarizer | Never; references and conflict flags only |
| CLI `decision add` | Refused on a standing topic: "this topic is a standing decision; it changes only through an agent with the user's words"; never writes standing |
| CLI `forget` (not purge) | Refused for a standing chain: "… for a secret use `forget --purge`" |
| CLI `forget --purge` | As today, with its console question; precedes everything |
| CLI `restore <root>` | Refused as a whole when the root's rows include a standing row |
| CLI `retire`, `retention apply` | Checkpoints only; `retention apply` skips standing rows |

The admin routes behind these commands call the same policy function, so calling them directly gives the same result.

## C. Decision rows after they leave `active`

| Row | Recall, injection | `memory_get` | Deleted at | Back by |
| --- | --- | --- | --- | --- |
| Active, expired within grace | No | `expired` | `expires_ms + retention.grace` | Rewrite (new chain) |
| Standing, retired (the head) | No | `retired` | `retired_ms + retention.standing_grace` | Restore: rewrite with quote and the current pair (`expected_state` `retired`), within the project cap |
| Standing, superseded | No | `superseded` | `retired_ms + retention.standing_grace` | Head active: its text as a verified new revision (`expected_state` `active`), live count unchanged; head retired: restore as above |
| Ordinary, retired | No | `retired` | `retired_ms + retention.grace` | Plain rewrite |
| Ordinary, superseded | No | No | As today | - |
| Forgotten | No | No | Forget's grace | `membaton restore` (table B) |

## D. Standing events and rendering

- `standing_event` kinds, each written in its change's transaction with a seq from `meta.next_seq`: `added` (a promotion), `changed`, `demoted`, `retired`, `restored`, `flagged` (the first flag of a kind on the row), `unflagged` (the last drift flag cleared).
- The standing notice counts `held` and the project's events above the host's mark by kind and renders 3 titles each from the rows. Expiry and handoff marks hold the UTC day shown.
- Folding: before prune deletes events, each `notice_seen` row of their project whose mark is below them adds their count to `held` and their greatest seq to `held_upto`; the notice then says "and <n> earlier changes" without titles. Events never cascade, so a deleted row shows as "#<id> (deleted)" and no title, quote or digest survives a purge.
- Prune, one transaction, this order: (1) fold events older than 30 days as above; (2) delete them; (3) delete `notice_issued` rows older than 7 days; (4) delete a `notice_seen` row of a scope with no memory row only when fully acknowledged: an `expiry` or `handoff` row always (those notices render from live rows), a `standing` row only when `held` is 0 and no event of its project lies above its mark. The standing notice is built even for a project with no memory row, so pending counts show at its next start (counts and ids only).
- Receipt: in the transaction that builds the answer, the daemon writes one `notice_issued` row per notice part (issuing host and session, kind, scope, and the exact mark counted: the UTC day shown, or the greatest seq counted with `held`), its id from `meta.next_seq`, and appends `notice1:<id>` to the answer's `lost` list (a namespace no delivery nonce has; no new secret). The hook, unchanged, acks the list in `shown` only after writing its output; nothing prints it. On ack the daemon applies a receipt only when its row exists with the acking host and session; it sets that host's `notice_seen` `mark = max(mark, row mark)` for the row's kind and scope, clears `held` when the row mark reaches `held_upto`, and deletes the row. A malformed, unknown, other host's or other session's receipt changes nothing; a duplicate finds no row. Rows survive a restart; one pruned or missing cannot be verified, so the notice shows again: duplicates possible, losses not.

- `Relies on` renders in: the start block, a late start, a start or delta sent again, a delta's full checkpoint, the summarizer's previous, agent and received parts, `memory_get` and `membaton show`.

## E. Automatic deletion (spec 9)

1. Candidates only by exact name in one folder, no recursion: `membaton.db.v<N>-<ms>.bak` and `-<i>.bak` beside the database; `sandbox.<YYYY-MM-DD>.log` in `<home>/state/codex-home/.sandbox` only while the codex backend uses that home (never the fallback, the user's `CODEX_HOME`).
2. Age: the time in the name and the modification time both older than the setting; a future name time is skipped.
3. Neither the folder nor the file may be a reparse point.
4. Open with delete access, no sharing and `FILE_FLAG_OPEN_REPARSE_POINT`; any failure (in use, access) skips it; on that handle confirm a regular file, then delete through the same handle (`FILE_DISPOSITION_INFO`), so nothing opens it between check and delete.
5. Never the live database, `-wal`, `-shm`, `logs_2.sqlite` or anything else. Runs in the tick after prune and only when prune ran (its settings stop, hold and clock skip apply); a `hook.log` line names each deleted file.

## F. Response fields (spec 4, 5.2)

| Field | Of | Values | In |
| --- | --- | --- | --- |
| `state` | The requested row | `live`, `expired`, `retired`, `superseded` (display only) | `memory_get` |
| `revision`, `standing`, `until` | The requested row | Its revision; true or false; its deletion time or null | `memory_get` |
| `current_revision` | The row's topic | Revision of its newest non-forgotten row; 0 when none | `memory_get`; `decision_upsert` and `memory_forget` answers, conflicts included |
| `current_state` | The row's topic | `active` (that row shown `live` or `expired`), `retired`; `none` when no row | The same |

One read transaction computes all fields, so both pairs come from one snapshot. `expected_revision` and `expected_state` take the current pair as read; an `expected_state` outside `active`, `retired`, `none` is refused as unknown. A conflict arises only when the topic's current pair changed since that read.

## Tests

- **P1.** Each setting: default, valid value, invalid value (error, prune stops), env ignored. Size trigger: a changed path to a smaller file with over 24,000 new characters fires; a same-path shrink then growth fires; an unchanged length does not read. Clock line: pending forward, pending backward, right after automatic and `prune` acceptance, at the hold's end. Restore of a root with an expired forgotten row past `min(state_changed_ms, expires_ms) + grace` is "the grace period is over". R4: 64 MiB of small notifications, then 16 MiB lines, with a slowed reader; a timeout and a daemon stop while full; the reader ends when the receiver drops; peak bytes recorded; a byte bound if over 64 MiB.
- **P2.** Limit 1 with two branches keeps both newest; several rows per branch evict the oldest non-newest; the NULL/`(unknown)` group; concurrent summarizer writes; the new row never refused. An `[expiring]` decision among 20 is listed and dropped last. `memory_get` for each row of table C, nothing past grace or of another project; recall and injection still hide them. Doctor's decisions and handoffs lines.
- **P3.** Migration from schemas 1 to 6 and fresh, two openers migrate once, rollback, older executable refuses. Receipts: mixed with lost nonces in one ack; two starts acked in reverse order or twice (the mark never goes back); receipts acked crosswise between two sessions of one project, two hosts of one project and two worktrees; a forged id, a mark above the one issued, a kind or scope that does not match, a malformed or pruned receipt (shows again); an event written after the answer is not marked seen; a daemon restart between answer and ack; prune between them. Cleanup: the last standing retired and every memory row deleted after grace and event pruning, and the last memory purged, each with unacknowledged `held`: the count-only notice shows at the next start, also after a lost output or ack, a prune or a restart in between; after its ack the row is cleaned; an acknowledged empty project is cleaned. Notices: test-drop, a failed ack and an output-less hook show again; two starts racing; a notice-only answer; with a resume skip and other notices; escaping and the host limit; two worktrees of one project on one UTC day each get their handoff notice; both hosts; the day boundary.
- **P4.** Table A rows each way; NFC, case and whitespace differences verify; two synthetic secrets redacted to one marker never match (`redacted`); 7 and 301 characters; truncated and nested envelopes; a non-user item containing "User:"; partial JSON and UTF-8; the window's start; a path change during the check; a line outside 8 MB; no quote or secret in the database, `hook.log` or answers. Writes: promotion with and without quote, revision and state; A reads active rN, B retires, A's edit conflicts, a request that read `retired` restores; the reverse order; two retires; by id and by topic; a replay; stale and missing revision; two sessions racing; retire then unquoted upsert refused, quoted restore, a new head in between conflicts, rN → retire → rN+1; with a synthetic project cap of 2: two live and one retired, the restore refused and unchanged, allowed after a slot frees, a live replacement allowed, two sessions racing for the last slot by restore, a cap lowered below the live count blocks only increases; the session's fourth promotion ordinary, also after forgetting, purging and pruning the earlier ones, pruning their events and restarting the daemon; a replay or rolled-back write never counts; `standing: false`; replay with a different `standing`; unknown arguments; table B for every CLI and admin path, a mixed root restore refused whole, purge unchanged; renewal within the 365-day limit; a live CLI decision: quoted upsert refused, quoted retire by id and by topic refused with state and tombstones unchanged, forget's chain-trust check, after expiry a new agent chain; agent ordinary and standing retires as specified. Table F: JSON and the next write for an active head, an expired ordinary row promoted, a retired head, a superseded row beside an active head (new revision) and beside a retired head (restore), and an empty topic; a changed current pair conflicts, an unchanged one never; a display value as `expected_state` refused as unknown.
- **P5.** Grace from `retired_ms` through a forget and restore round trip; the 90-day boundary and a clock hold; labels at 59, 60, 179 and 180 days for standing and ordinary, early conflict or drift; drift per worktree with differing branches, a reparse point or access error unchanged, set and clear give one event each; events of the same millisecond, a clock jump, more than 3 per kind, a restart, a first session without history; unacknowledged events pruned after 30 days while another project is used, then a count-only notice and no repeat after its ack; a purge before the ack leaves no title, quote or digest in the notice path; reduction order; the delta's standing line.
- **P6.** Ids outside the run's listed set or no longer standing dropped. Conflict quotes, by item cut and total cut: inside a kept head or tail span accepted; inside the cut middle, across a cut boundary, or the same sentence from assistant text or a tool line rejected. A `Relies on` line that appears or vanishes leaves the ledger's `memory_id` as the checkpoint served whole. one bad entry keeps the checkpoint; flags and offset in one transaction; a replay adds no flag; `skip` ignores both; no extra call; `Relies on` in each place of table D, a decision retired, forgotten or purged during the run; forget of a referenced decision hides no checkpoint; every backend's strict schema and the fixed sample.
- **P7.** Table E: name, age, future time, reparse point, an open file, the fallback home, the live database and `logs_2.sqlite` untouched; doctor's backup line.
- **Load tests**: the existing set after every step; P2 eviction over many branches with concurrent writes; P4 parallel quoted writes (the transcript read stays outside the connection); P5 drift over standing decisions in several worktrees during hooks.
