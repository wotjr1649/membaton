# 0014 Fixes: Intent

- Opened from [U89](../../specs/decisions.md) (scope) and [U90](../../specs/decisions.md) (P0 decisions, three more items), with [U85](../../specs/decisions.md) (defects before features), [U87](../../specs/decisions.md) (the memory-language rule) and [U88](../../specs/decisions.md) (the check carried over from 0013). Private inputs: `artifacts/0014-pre/` (the audit synthesis, the Claude and Codex audits, the root-cause notes, the compaction spike and their reproductions).
- One change with one spec audit and one release: every item is a reproduced defect with a small fix in code the daemon already has.

## Problem

- **Cross-project memory after a slow git.** When `git rev-parse` runs past its time limit in a repository below a `.membaton` marker, the folder gets the marker's project, the result is cached for the daemon's life and a session registered then is pinned to it: that repository's work is written to, and injected from, another project (reproduced).
- **A secret in `event_id` is stored as given.** `event_id` is checked for its form only, never redacted, and forget and purge copy it into the event tombstone, which outlives the purge (reproduced with a synthetic daemon token).
- **A Codex resume drops the last unsummarized turn.** Codex names the resumed rollout with a `\\?\` prefix; the summarizer reads that as another transcript and moves its offset to the end of the file, so the turn waiting for its run is never summarized (reproduced).
- **A transcript line completed after the run is never summarized.** A run that meets an unfinished last line consumes what is complete and clears `pending`; when the host finishes the line later, nothing brings a closed session back (reproduced).
- **False missed injections.** The Codex bundled with the VS Code extension writes hook output in the older record shape (`content_item_kinds` only), which the delivery check does not accept, so the row is `missed`, would be sent twice and then reported `lost`; a `missed` row of a session that never prompts again stays `missed` until it is deleted, and doctor warns for 7 days. A Claude subagent's automatic compaction runs the plugin's SessionStart with the parent's session and transcript (private spike): the row is checked against the main transcript, read as `missed`, and the block is sent again into the main session; a subagent's `StopFailure` is handled as the main session's Stop.
- **A boundary created later is hidden.** A marker or repository created in a folder already identified stays unseen by new sessions opened with the same path string for the daemon's life, while an alias of the path sees it (reproduced).
- **Concurrent settings writes lose keys.** `setup` and `summarizer test` merge into `settings.json` without a lock through one fixed temporary file, so one key (such as `daemon.port`) can be lost.
- **An empty `.env` key counts as present.** `KEY=` starts a backend with an empty token or key: a counted call that fails, and `detect` reports it ready.
- **No memory-language rule.** The summarizer writes "in the language the user wrote in"; nothing keeps model-written memory out of a third language (U87).

## Outcome

1. Only git's explicit "not a git repository" answer (or no git installed) leads to the marker lookup; a timeout or any other git failure gives no scope for that call and nothing is cached. New sessions and memory commands identify their folder afresh.
2. An `event_id` that redaction would change is rejected; event tombstones keep a digest, never the id; existing data is scrubbed at open, before schema 6's backup (schema 6 adds the new ledger state).
3. The summarizer compares and stores transcript paths in the ledger's form, so a resume keeps the pending turn.
4. A run that ends on an unfinished last line keeps the session pending while the transcript is still changing.
5. Delivery: the older Codex shape counts as hook provenance; a `missed` row of a session silent for 24 hours becomes `abandoned`; a Claude hook carrying `agent_id` (subagent SessionStart, Stop, `StopFailure`) is logged by the hook and never reaches the daemon, so no block is injected or sent again and no main-session Stop handling runs.
6. Model-written memory is in English or the user's language (the Windows user locale): an MCP write in a third language is rejected; a summarizer answer gets one corrective call, then only its offending items are left out and counted.
7. `settings::set` merges under a lock; an empty `.env` value counts as absent.
8. After the release, the handoff evaluation (U86, U87) is rerun as a regression check for leakage and memory language; it is also the re-measured baseline that opens the summary-quality change (U89).

## Not in scope

- Process and resource ownership (U85, next change): backend and git child processes, git timeout orphans, the start-storm race, the update handoff, relay bounds, delivery check starvation, the upgrader's own old image and doctor's leftovers line.
- Freshness (0016): the 24,000-character cut that consumes the middle, and content completed after an idle run (section 5 of the spec names this limit). Validation and per-item provenance (0017). Summary quality: its own change after 0014 (U89).
- Smaller audit findings: migration backups that never expire, restore's grace boundary, clock writes on read paths, `hook.log` rotation, `/health` during a migration.
