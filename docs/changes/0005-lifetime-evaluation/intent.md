# 0005 Lifetime and evaluation: Intent

- Status: closed on 2026-12-08 (plan step L9); revision 5 had audit PASS and an adversarial review applied ([status.md](status.md)). Its contracts are in [docs/specs/](../../specs/), and U43 is marked narrowed by U59 in [decisions.md](../../specs/decisions.md).
- Opened from [U45](../../specs/decisions.md) (0005 = lifetime and evaluation as handed on by [0001](../0001-membaton-poc/status.md), plus `retention apply`) and [U59](../../specs/decisions.md) (0005 before 0006; its first release carries the narrowed Codex `/hooks` wording and the leftover-exe sweep). Product code waits for the user after audit PASS (U59).

## Problem

The lifetime rules of [storage.md](../../specs/storage.md) are built as library functions (`src/policy.rs`: forget, restore, purge, prune) but a person cannot reach most of them, and one never runs:

- The CLI has no memory command. A user decision (`trust='user'`, [network-auth.md](../../specs/network-auth.md)) cannot be entered at all; a person can remove a memory only by asking an agent to call `memory_forget`, and nothing purges a secret stored by mistake.
- `policy::prune` is called only by tests, so expired and forgotten rows and the auxiliary rows of storage.md item 7 are never physically deleted (they stay hidden from recall). The real database already holds four forgotten test memories that wait for it.
- The purge message (`PURGE_INCOMPLETE`) and storage.md items 3, 6 and 7 tell the user to run `membaton prune`, which does not exist.
- Every injection that has items opens with "Items marked [expiring] are candidates for a person to decide whether to move into AGENTS.md.", a report of promotion candidates that [U58](../../specs/decisions.md) put on hold.
- Update, setup and doctor say Codex asks for `/hooks` approval after each update; on the real PC Codex kept the hooks trusted across one update. A leftover `membaton.old-*.exe` that was still in use at the daemon's start after an update stays until the next daemon start, setup, update, uninstall or upgrader run, and doctor names only update and setup.
- The Korean search criterion (Lindera only if bigram falls short) and the purge and redaction checks of 0001's M5 were never measured.

## Outcome

1. A person manages the project's memory from a terminal: `decision add`, `list [--all]`, `forget [--purge]`, `restore`, `prune` and `retention apply [--dry-run]`, each through the running daemon with the CLI's `trust='user'`; purge and retention apply show their plan and ask their own question.
2. The daemon prunes at start and then hourly; `membaton prune` also accepts a pending clock jump and runs the file cleanup on every path, so the purge message's advice works.
3. The session-start preface no longer calls `[expiring]` items AGENTS.md candidates; the Codex `/hooks` wording says "when Codex asks"; the daemon also sweeps leftover exes hourly and doctor says so.
4. Evaluations with criteria declared before measurement: lifetime and purge on a real test daemon (expiry canary, purged fragments absent from the `.db` and `-wal`), redaction on stored files, and Korean search recall@5 of bigram against the `instr` baseline.

## Affected users and systems

Users of both hosts (injection preface, the new CLI); the daemon (admin routes, an hourly tick), `src/policy.rs`, `src/scope.rs`, `src/core.rs`, `src/daemon.rs`, `src/main.rs`, `src/doctor.rs`, `src/setup.rs`, `src/inject.rs`; new public fixtures `eval/korean-records.json` and `eval/korean-queries.json` (Korean test data); the specs cli.md, storage.md, scope-session.md, injection.md, distribution.md, daemon.md, search.md, settings.md.

## Not in scope

Real-use measurement and the handoff evaluation (0006). A browsing UI for memory, `search`, `inspect` and `export` from the CLI (deferred to 0009). Settings editing (`config get|set`, dropped). Spec section 1 gives each reason. Lindera itself: it goes to the user only if recall@5, counting lexical misses as hits, is below 0.85 (spec 7). Promotion of memories to instruction files (on hold, U58). No schema change.

## Success criteria

- [x] Spec audit PASS; code with tests; full `cargo test`, clippy, the M3 load tests, the breakaway script.
- [x] The evaluations of spec section 7 run with their declared criteria, results in private evidence and summarized in `status.md`.
- [x] A release carrying the change, made when the user asks; a real-PC check of the new commands recorded.
- [x] Closing: proven contracts moved into `docs/specs/`; decisions.md marks U43 narrowed by U59 and records the observation.
