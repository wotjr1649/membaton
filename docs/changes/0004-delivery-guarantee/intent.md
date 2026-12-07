# 0004 Delivery guarantee: Intent

- Status: revision 2; audit PASS (cycle 1 pass 2). Under [U49](../../specs/decisions.md) its code follows audit PASS without a separate approval.
- Opened from [U48](../../specs/decisions.md) and U45; 0003 is paused at its release step until this change closes.

## Problem

MemBaton prints its injection on a hook's standard output and never learns whether the host put it in front of the model. Several paths lose it with no trace: a hook the host cancels for time (Claude records `hook_cancelled` with `timedOut`), the prompt hook ending with no output after 1.5 s ([hosts.md](../../specs/hosts.md)), a session-start hook that ran before the daemon answered (the prompt hook then registers the session but injects only deltas), Codex hooks not yet approved, and host changes. D0 also showed that the model's answer is no delivery check: an approved Codex run whose answer quoted neither codeword had the same input tokens as one that did. And Codex's TUI runs hooks in one shared app-server daemon, so the "Codex host process" that [summarizer-runs.md](../../specs/summarizer-runs.md) watches is the same process for every TUI session and never ends with one.

## Outcome

1. Each injection MemBaton serves is checked against the host's own record of the session (Claude's transcript, Codex's rollout), never against the model's answer.
2. An injection the record does not show is sent again once at the next prompt; if that is missing too, the user is told in the session and `membaton doctor` shows it. A session whose start injection never came gets it at its next prompt.
3. Codex sessions run by the shared app-server daemon record no host process, and a long-idle open turn of such a session is closed, so no rule waits for that process to end.
4. A repetition gate passes: on each host, 30 sessions each of startup, resume, clear and compact, every injection confirmed delivered from the host record, run in a logged-in herdr pane with test homes only.

## Affected users and systems

Users of both hosts (every session start and prompt); the daemon's database (schema 3), hook CLI, doctor; the specs injection.md, hosts.md, scope-session.md, summarizer-runs.md, storage.md.

## Not in scope

Whether the model uses delivered context (0006). Delivery of MCP tool results. Hosts' own hook bugs beyond reporting them. Sessions without a host record (Codex `--ephemeral`, Claude `--no-session-persistence`): reported as unverifiable, not guaranteed.

## Success criteria

- [ ] Spec audit PASS; code with tests; full `cargo test`, clippy, the M3 load tests (schema and write paths change), the breakaway script and c8 pass.
- [ ] The repetition gate passes on both hosts (private evidence, summarized in status.md).
- [ ] Closing: proven contracts moved into `docs/specs/`, decisions into decisions.md.
