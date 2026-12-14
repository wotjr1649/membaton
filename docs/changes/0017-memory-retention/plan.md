# 0017 Memory retention and defects: Plan

- Resume after [0018](../0018-memory-without-loss/status.md) under [U103](../../specs/decisions.md#u103)–[U105](../../specs/decisions.md#u105). Audit 4 covered the earlier scope only. No P2 code until [status](status.md) records a fresh full [U15](../../specs/decisions.md#u15) PASS.
- Follow [process](../../specs/process.md). Update changed contracts before code. Start each step with a failing regression, then implement, check and obtain independent ACCEPT on the final diff before committing and pushing to main under [U94](../../specs/decisions.md#u94). Evidence, versions and machine measurements stay in ignored `artifacts/0017/`.
- Run a single attached Cargo command at a time across panes, checking `tether --list` before each. Use `tether --timeout SEC --log artifacts/0017/<name>.log -- <command>`. Full checks are `cargo test --no-fail-fast` (3600 s) and `cargo clippy --all-targets` (1800 s) with no warnings. Load tests are `cargo test --test concurrency -- --ignored` (3600 s). [Start changes](../../specs/process.md#checks) add `tether --allow-breakaway --timeout 1800 -- python -I scripts/run_breakaway_tests.py` and c8 for both hosts in a plain terminal allowing breakaway outside `jobrun`. Edits confined to breakaway tests add just the script.
- Before P8 use synthetic transcripts, fake clocks, local stubs, real PE fixtures, debug `MEMBATON_TEST_HOME` and free ports. Check Application event 1109 (Wow64 Emulation Layer) before and after test edits. No real data or credentials. Reserve real-host and paid work for its approved scope.

| Step | Work | Check |
| --- | --- | --- |
| P0 | Full independent audit of the revised intent, spec, plan and status | Record PASS before P2 |
| P1 | Complete. See [status](status.md) and [released safeguards](spec.md#3-released-safeguards) | Keep regressions |
| P2 | Revised settings and examples, priority within ordinary groups, `memory_get` for active and expired decisions, doctor decisions and handoffs (spec 2–4, C and F) on schema 7 | Full and load, including the released warning sizes |
| P3 | Schema 8 and migration, expiry and handoff notices, receipts and prune including event folding (spec 5.3, 8 and D) | Full and load |
| P3a | Common [file-order correction](spec.md#file-order) under [U114](../../specs/decisions.md#u114) after independent amendment PASS in status | Full and load. Include the duplicate-setting compatibility note at release |
| P4 | Quotes, standing writes, repeat evidence, guards, caps, renewal, retirement, grace and events (spec 5–6, A–C, F) | Full and load, fixed-cost gate |
| P5 | Standing in injection and deltas; labels, `age` and drift flags; the standing notice (table D); doctor's standing lines; `list`, `show` | Tests; full checks, load tests |
| P6 | Summarizer (spec 7) in every backend, fixed sample and stubs; `Relies on` in every place of table D | Tests; full checks, load tests |
| P7 | Backup cleanup and doctor line; the Codex-log path P1 found (table E) | Tests; full checks, load tests |
| P8 | Notify the user before [U102](../../specs/decisions.md#u102) spikes and paid evaluation. A few short isolated sessions per host check same-turn quote availability at MCP time, interactive vs non-interactive metadata, user-only `systemMessage`, and absence of injected text in Codex user items. Then evaluate the candidate under [U86](../../specs/decisions.md#u86) and [U87](../../specs/decisions.md#u87), 0015 design and scoring, eight pairs each way | Declare criteria before measurement. Record private reports and a public status summary |
| P9 | Whole-change Codex review to ACCEPT; the release on the user's word; `membaton update` and doctor read | Review; CI build; doctor |
| P10 | Contracts moved (spec 13), decisions updated, State closed with the next action | `status.md` |

Use isolated profiles, existing logins only, no copied credentials, and the [evaluation harness](../../../spikes/eval/) with the isolation and cleanup checks verified for [0018](../0018-memory-without-loss/plan.md#p7-handoff-evaluation). Test Codex exec with `-c features.hooks=false`. Use test-only `CODEX_HOME` outside the repo for hooks. Stop on authentication, containment, host, summary or cleanup failures. A new paid run needs separate approval.

## A. Quote evidence (spec 5.1)

| Host | User text | Never |
| --- | --- | --- |
| Claude | `user` with string content or user text blocks, validated flags and block shapes. Strong evidence requires `entrypoint` exactly `cli` on the matching record | Metadata, compact summaries, side chains, attachments, host envelopes (even incomplete), tool results, images, non-user messages and request copies. SDK and print runs cannot promote |
| Codex | Completed `UserMessage` of `event_msg.item_completed`, typed text entries. Strong evidence requires first complete `session_meta` with matching `payload.id` and interactive `payload.originator` (`codex-tui` or `Codex Desktop`) | Preambles, `response_item`, compaction, `HookPrompt`, ordinary message echoes, other items or block types. `codex_exec` cannot promote |

- Read complete UTF-8 lines through the last LF in the final 8 MiB, discarding a partial first line. Check Codex’s first line separately up to the [read window](../../specs/summarizer-runs.md#what-a-run-changes). Treat missing, conflicting or unknown origin as weak. Validate the allowlist at P8. Reject mismatched session ids and copied history belonging to another session. A record with malformed siblings provides no evidence. Report `format_unknown` for unrecognized input.
- Validate typed spans independently of summary rendering. Exclude pasted wrappers, host markers, injected memory and ambiguous or incomplete tags on both hosts. Remove well-formed injected blocks while keeping the separated spans distinct. Count all user text blocks in the original input together before cutting. Use the same strict helper for summary conflict evidence, limited to eligible spans actually sent.

## B. Paths that touch a standing topic (spec 5.2)

| Path | Effect |
| --- | --- |
| MCP `decision_upsert` | Require the current pair and a strong quote for explicit promotion, the pair and a verified quote for standing changes or restoration. Automatic promotion follows [5.2](spec.md#52-standing-topics-and-writes) with no standing flag. Only ordinary writes can fall back. A live CLI head always retains CLI protection |
| MCP `memory_forget` | Require a verified quote and expected pair to retire a decision or forget a chain containing standing history, including after demotion. Keep cascade, two-step plan and tombstone checks. Refuse live CLI retirement and any agent forget of a CLI chain. Checkpoint rules stay |
| `work_checkpoint`, summarizer | Never; references and conflict flags only |
| CLI `decision add` | Refused on a standing topic: "this topic is a standing decision; it changes only through an agent with the user's words"; never writes standing |
| CLI `forget` (not purge) | Refused for a standing chain: "… for a secret use `forget --purge`" |
| CLI `forget --purge` | As today, with its console question; precedes everything |
| CLI `restore <root>` | Refused as a whole when the root's rows include a standing row |
| CLI `retire`, `retention apply` | CLI retire remains checkpoint-only. Retention apply adjusts ordinary live rows only |

The admin routes behind these commands call the same policy function, so calling them directly gives the same result.

## C. Decision rows after they leave `active`

| Row | Recall, injection | `memory_get` | Deleted at | Back by |
| --- | --- | --- | --- | --- |
| Ordinary active, expired within grace | No | `expired` | `expires_ms + retention.grace` | Rewrite as a new chain |
| Standing, retired (the head) | No | `retired` | `retired_ms + retention.standing_grace` | Restore: rewrite with quote and the current pair (`expected_state` `retired`), within the project cap |
| Standing, superseded | No | `superseded` | `retired_ms + retention.standing_grace` | Head active: its text as a verified new revision (`expected_state` `active`), live count unchanged; head retired: restore as above |
| Ordinary, retired | No | `retired` | `retired_ms + retention.grace` | Plain rewrite |
| Ordinary, superseded | No | No | As today | - |
| Forgotten | No | No | Forget's grace | `membaton restore` (table B) |

## D. Standing events and rendering

- Each `standing_event` takes a sequence from `meta.next_seq` in the write transaction. Kinds are `added` (manual or repeat promotion), `changed`, `demoted`, `retired`, `restored`, `flagged` (first flag of its kind on the row), `unflagged` (last drift flag cleared). Keep admission events through their 30-day lifetime regardless of acknowledgement and memory deletion.
- The standing notice counts `held` and the project's events above the host's mark by kind and renders 3 titles each from the rows. Expiry and handoff marks hold the UTC day shown.
- Folding: before prune deletes events, each `notice_seen` row of their project whose mark is below them adds their count to `held` and their greatest seq to `held_upto`; the notice then says "and <n> earlier changes" without titles. Events never cascade, so a deleted row shows as "#<id> (deleted)" and no title, quote or digest survives a purge.
- Prune, one transaction, this order: (1) fold events older than 30 days as above; (2) delete them; (3) delete `notice_issued` rows older than 7 days; (4) delete a `notice_seen` row of a scope with no memory row only when fully acknowledged: an `expiry` or `handoff` row always (those notices render from live rows), a `standing` row only when `held` is 0 and no event of its project lies above its mark. The standing notice is built even for a project with no memory row, so pending counts show at its next start (counts and ids only).
- Receipt: in the transaction that builds the answer, the daemon writes one `notice_issued` row per notice part (issuing host and session, kind, scope, and the exact mark counted: the UTC day shown, or the greatest seq counted with `held`), its id from `meta.next_seq`, and appends `notice1:<id>` to the answer's `lost` list (a namespace no delivery nonce has; no new secret). The hook, unchanged, acks the list in `shown` only after writing its output; nothing prints it. On ack the daemon applies a receipt only when its row exists with the acking host and session; it sets that host's `notice_seen` `mark = max(mark, row mark)` for the row's kind and scope, clears `held` when the row mark reaches `held_upto`, and deletes the row. A malformed, unknown, other host's or other session's receipt changes nothing; a duplicate finds no row. Rows survive a restart; one pruned or missing cannot be verified, so the notice shows again: duplicates possible, losses not.

- `Relies on` renders in: the start block, a late start, a start or delta sent again, a delta's full checkpoint, the summarizer's previous, agent and received parts, `memory_get` and `membaton show`.

## E. Automatic deletion (spec 9)

1. Only exact names directly beside the database, `membaton.db.v<N>-<ms>.bak` or the collision suffix `-<i>.bak`. Only if P7 confirms no rotation or cap, include `sandbox.<YYYY-MM-DD>.log` in `<home>/state/codex-home/.sandbox` while using that home. Never follow fallback or the user’s `CODEX_HOME`.
2. Age: the time in the name and the modification time both older than the setting; a future name time is skipped.
3. Neither the folder nor the file may be a reparse point.
4. Open with delete access, no sharing and `FILE_FLAG_OPEN_REPARSE_POINT`; any failure (in use, access) skips it; on that handle confirm a regular file, then delete through the same handle (`FILE_DISPOSITION_INFO`), so nothing opens it between check and delete.
5. Never the live database, `-wal`, `-shm`, `logs_2.sqlite` or anything else. Runs in the tick after prune and only when prune ran (its settings stop, hold and clock skip apply); a `hook.log` line names each deleted file.

## F. Response fields (spec 4, 5.2)

| Field | Of | Values | In |
| --- | --- | --- | --- |
| `state` | The requested row | `live`, `expired`, `retired`, `superseded` (display only) | `memory_get` |
| `revision`, `standing`, `until` | The requested row | Its revision; true or false; its deletion time or null | `memory_get` |
| `current_revision` | Topic | Revision of the newest non-forgotten head, or 0 when absent | `memory_get` and decision write answers including conflicts |
| `current_state` | Topic | `active` (live or expired), `retired` (within grace), `none` (absent) | Same |

Read row and head in one snapshot. A superseded non-head never becomes current by pruning its successor. Compare a supplied pair to the topic, never to the displayed row. Reject unknown `expected_state`. Keep the legacy revision-only live-head check for ordinary upserts without `expected_state`.

## Tests

- **P1.** Retain released regressions for size, clock direction, restore, queue, cap history, executable fixtures and Git timeouts.
- **P2.** Test all settings, units and bounds, omission, null, explicit `"off"` for session only, explicit positive limits, invalid values, retention reload guard, preserved legacy numbers and ignored environment overrides. Keep U103–U104 behavior and unknown-key warnings. Verify labelled priority among 20 decisions, trust order, ties, omissions and reductions. Check `memory_get` row and topic fields for live and expired ordinary decisions, project isolation, grace boundary, recall exclusions and unchanged checkpoint behavior. Compare doctor selections with multiple projects and worktrees, active expiry, expired-only, expiry hidden by a newer live handoff, exact boundaries, bounded projections and still-readable previous output.
- **P3.** Migration from schemas 1–7 and fresh, two openers migrate once, rollback, older executable refuses. Preserve split positions, pending sample, provider deadlines, held input, historical ids, issued wait receipts and acknowledgements. Receipts: mixed with lost nonces and summary waits in one ack; two starts acked in reverse order or twice (the mark never goes back); receipts acked crosswise between two sessions of one project, two hosts of one project and two worktrees; a forged id, a mark above the one issued, a kind or scope that does not match, a malformed or pruned receipt (shows again); an event written after the answer is not marked seen; a daemon restart between answer and ack; prune between them. Cleanup: the last standing retired and every memory row deleted after grace and event pruning, and the last memory purged, each with unacknowledged `held`: the count-only notice shows at the next start, also after a lost output or ack, a prune or a restart in between; after its ack the row is cleaned; an acknowledged empty project is cleaned. Notices: test-drop, a failed ack and an output-less hook show again; two starts racing; a notice-only answer; with a resume skip and other notices; escaping and the host limit; two worktrees of one project on one UTC day each get their handoff notice; both hosts; the day boundary.
- **P3a.** First reproduce reversed precedence and an ignored final null on the shared loader. Test both orders, deeper groups, repeated names, invalid and null winners, overridden bad values, hidden caps, opt-out vs pause, consent, malformed file and parents, BOM, environment overrides, reload and prune. Round-trip an unrelated setting and update a dotted winner under the writer lock. Preserve unknown fields, effective values and order after write and restart. Exercise legacy daily and storage limits, standing admissions, backups, port and host paths. Verify no change to unrelated JSON or replay identities.
- **P4 evidence.** Exercise both hosts, each allowed and excluded context, SDK, print and exec sources, missing or changed metadata, wrong session, forks, malformed siblings, 2000/2001 scalars across multiple blocks, NFC, case and whitespace, 7/8/300/301, embedded memory, truncated and nested envelopes, synthetic secrets redacting to the same marker, partial UTF-8/JSON, window edges, unflushed input, path and binding changes during I/O. No quote or secret in rows, logs or answers.
- **P4 repeats.** Different interactive sessions at one millisecond below, at and above the gap, two hosts, same host, one session reused, A–B–A with threshold three, a later distinct C, clock reversal, restart, pruning older revisions and sessions, different projects and topics, content changed and reverted, expiry, retire, demote, forget, restore, purge and replay. Exercise identical sanitized content, changed evidence, no flag, explicit true/false and weak renewal. No count from recall, injection, references, unquoted revisions, summaries or other tool output.
- **P4 limits.** Default-off and explicit session cap, including the fourth promotion, replay and rollback. Check live and rolling project limits independently, all admission paths, inclusive and exclusive endpoints, UTC midnight, lowered settings, clock jumps, event cleanup and concurrent requests for the last slot. No refund on retire, forget, purge, ack, prune or restart. Blocked restoration leaves state unchanged. Ordinary fallback reports actual expiry and respects the separate agent limit.
- **P4 load.** In schema 8, index decision history by project, topic and revision. Check retired-head and highest retained revision lookups, new writes, promotion, attestation transfer, retirement and restoration at the warning sizes. Verify matching access plans and bounded work with unrelated checkpoints. Keep all existing limits.
- **P4 policy.** Cover tables B, C and F. Compare the same valid quote at the configured input limit and one scalar above. Check explicit creation, manual and repeated promotion separately from existing operations. Verified non-interactive and overlong sources can change, demote, retire, restore or forget with the current pair, while the same sources cannot promote or count toward repetition. An explicit restoration still needs grace and live/rolling capacity. Unverified quotes fail every protected operation. Every CLI, MCP and admin route, no escalation by argument, unknown fields, protected CLI heads through expiry, mixed-chain forget and restore, cascade, purge, renewed chain limits. Exercise replay with changed intent, stale or missing pair, races between edit, retire, restore and auto-promotion, two retires, both id and topic, current pair vs displayed row, retirement continuing revision, demotion and conflicts with intervening writes. Check retired and superseded roots and history, including after pruning a successor and forget/restore round trips.
- **P5.** Grace from `retired_ms` through a forget and restore round trip; the 90-day boundary and a clock hold; labels at 59, 60, 179 and 180 days for standing and ordinary, early conflict or drift; drift per worktree with differing branches, a reparse point or access error unchanged, set and clear give one event each; events of the same millisecond, a clock jump, more than 3 per kind, a restart, a first session without history; unacknowledged events pruned after 30 days while another project is used, then a count-only notice and no repeat after its ack; a purge before the ack leaves no title, quote or digest in the notice path; reduction order; the delta's standing line.
- **P6.** Every backend schema, stub and sample. Invalid entries, changed or purged decisions, unsupported ids, `skip`, conflicts in retained user head and tail spans including the same verified quote at the input limit and one scalar above it, and verified non-interactive sources, across omissions, adjacent or later pieces, outside a retry range, repeated in an assistant/tool block, and after redaction. Stale, failed, refused and replayed writes never flag. Assert atomic flags and progress, no extra call, identical event retry, old tombstones and no reference cascade. `Relies on` in every table D location before and after retirement, forget and purge. Adding or reducing it preserves the delivery id.
- **P7.** Test exact names, collisions, age, future times, reparse points in the path, in-use files, clock guards, failed prune, Codex ownership and rotation, fallback home and all exclusions in E. Doctor reports sizes without changing files.
- **Every step.** Full checks and concurrency including the 0018 warning-size workload, ordinary and standing priority and expiry selection, simultaneous quote checks outside the connection, drift during hooks, notice fit and bounded projections where applicable. Run `tests/fixed_cost.rs` after any injected or MCP text change. Report the new estimate against 498 at release and require at most 500. Never raise the ceiling.
