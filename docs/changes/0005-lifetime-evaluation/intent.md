# 0005 Lifetime and evaluation: Intent

- Status: revision 1 (draft for audit cycle 1).
- Opened from [U45](../../specs/decisions.md) (0005 = lifetime and evaluation as handed on by [0001](../0001-membaton-poc/status.md), plus `retention apply`) and [U59](../../specs/decisions.md) (0005 before 0006; its first release carries the narrowed Codex `/hooks` wording and the leftover-exe sweep). Product code waits for the user after audit PASS (U59).

## Problem

The lifetime rules of [storage.md](../../specs/storage.md) are built as library functions (`src/policy.rs`: forget, restore, purge, prune) but a person cannot reach most of them, and one never runs:

- The CLI has no memory command. A user decision (`trust='user'`, [network-auth.md](../../specs/network-auth.md)) cannot be entered at all; a person can remove a memory only by asking an agent to call `memory_forget`, and nothing purges a secret stored by mistake.
- `policy::prune` is called only by tests, so expired and forgotten rows and the auxiliary rows of storage.md item 7 are never physically deleted (they stay hidden from recall). The real database already holds four forgotten test memories that wait for it.
- The purge message (`PURGE_INCOMPLETE`) and storage.md items 3, 6 and 7 tell the user to run `membaton prune`, which does not exist.
- Every session start says "Items marked [expiring] are candidates for a person to decide whether to move into AGENTS.md.", a report of promotion candidates that [U58](../../specs/decisions.md) put on hold.
- Update, setup and doctor say Codex asks for `/hooks` approval after each update; on the real PC Codex kept the hooks trusted across an update whose hook command text did not change. A leftover `membaton.old-*.exe` that was in use at the handoff stays until the next update or setup, and doctor names only those two.
- The Korean search criterion (Lindera only if bigram falls short) and the purge and redaction checks of 0001's M5 were never measured.

## Outcome

1. A person manages the project's memory from a terminal: `decision add`, `list [--forgotten]`, `forget [--purge]`, `restore`, `prune` and `retention apply [--dry-run]`, each through the running daemon with the CLI's `trust='user'`.
2. The daemon prunes at start and then hourly; `membaton prune` also accepts a pending clock jump and always finishes the file cleanup, so the purge message's advice works.
3. The session-start preface no longer calls `[expiring]` items AGENTS.md candidates; the Codex `/hooks` wording says "when Codex asks"; the daemon sweeps leftover exes hourly and doctor says so.
4. Evaluations with criteria declared before measurement: lifetime and purge on a real test daemon (expiry canary, purged fragments absent from the `.db` and `-wal`), redaction on stored files, and Korean search recall@5 of bigram against the `instr` baseline.

## Affected users and systems

Users of both hosts (session-start preface, the new CLI); the daemon (admin routes, a timer), `src/policy.rs`, `src/main.rs`, `src/doctor.rs`, `src/setup.rs`, `src/inject.rs`; the specs cli.md, storage.md, injection.md, distribution.md, daemon.md, search.md.

## Not in scope

Real-use measurement and the handoff evaluation (0006). A browsing UI for memory, `search`, `inspect` and `export` from the CLI (section 1 of the spec). Settings editing (`config get|set`). Lindera itself: if bigram falls short, 0005 records the result and the user decides. Promotion of memories to instruction files (on hold, U58). No schema change.

## Success criteria

- [ ] Spec audit PASS; code with tests; full `cargo test`, clippy, the M3 load tests, the breakaway script.
- [ ] The evaluations of spec section 7 run with their declared criteria, results in private evidence and summarized in `status.md`.
- [ ] A release carrying the change, made when the user asks; a real-PC check of the new commands recorded.
- [ ] Closing: proven contracts moved into `docs/specs/`, the U43 wording note into decisions.md.
