# 0009 Handoff buffer: Intent

- Status: drafting; audits 1 to 3 held and their corrections are applied, audit 4 pending ([status.md](status.md)).
- Opened from [U60](../../specs/decisions.md) (0009 comes before 0006) and the user's decisions of 2026-12-08, which redefine what MemBaton keeps and fix 0009's scope item by item. The 0009 of [U45](../../specs/decisions.md) and U60, "memory quality and optimization", is narrowed to this scope.

## Problem

From the first real days on this PC (private analysis; figures are estimates, from hand classification of one repository's checkpoints):

- Checkpoints mostly restate what the repository already holds: about 95% of their lines and 67% of their items repeat committed documents or git history. The summarizer's only skip rule is "nothing durable happened", which rewards recording committed work, it is told nothing about what is committed or pushed, and every run costs a model call even when the worktree is clean and pushed.
- Several automatic checkpoints of one session stay live side by side until they expire.
- The MCP server instruction tells the agent to save a handoff before it stops, which the summarizer does when a backend is set; its search advice ("separately") contradicts the user's choice of one mixed Korean and English query, which the search already supports (AND, then OR when empty).
- A resumed session gets a second session-start block, because the host restores the first one into its context.
- In a prompt delta, a checkpoint other than the newest is a bare title: no id to open it with and no next step. The newest stays in full (up to 1,170 characters), as the handoff contract requires.
- Fixed per-session costs have a weak guard: the preface always explains labels that are rarely present, and the one test covers only instruction plus tool descriptions.
- A person cannot read one memory's full body from the CLI, and nothing counts MCP calls by tool, so it is unknown why the read tools are unused.
- Small debts: a stale README sentence, spikes that open another product's database, no written independence from other products.

## Redefinition

MemBaton is a small handoff buffer. It carries only the work state that the repository and git do not hold: uncommitted changes, failed attempts, running work, the next step and the user's corrections. Committed documents and git are referenced by path or commit, never restated.

## Outcome

1. The summarizer instruction: write nothing derivable from the repository; point to paths; `verified` holds failed attempts and what did not work (passing checks belong to commits and CI); merge with the previous checkpoint without silently dropping items; prose in the user's language with identifiers, paths, commands, error strings and tool names verbatim.
2. A rule-based skip that ships in shadow mode: the first release records the verdict while the summarizer still runs; it is switched on after 2 weeks or 30 candidates with zero false skips. Every uncertainty means "do not skip"; the summarizer's input gains git facts and its cited paths are checked.
3. The MCP instruction loses the keyword advice (which moves to the `memory_recall` description as one mixed query) and gains one sentence on denied tools; its save-before-stop sentence depends on the summarizer: with a backend set it says the summarizer records handoffs, with none set it stays.
4. The `work_checkpoint` description says what to include and what to omit.
5. A newer checkpoint of the same session supersedes that session's earlier automatic ones; history follows the lifetime rules.
6. In a prompt delta, the newest checkpoint of another session stays in full; every other checkpoint is one line with its id (goal and next). `verified` keeps its storage column and schema key; the label becomes "Tried:".
7. A resumed session whose latest start block was delivered gets no new start block; deltas carry the changes. It is switched on per host, only after that host's check passes.
8. `membaton show <id>` and per-tool MCP call counts.
9. The preface explains labels only when one is present; one fixed-cost gate test covers preface, MCP instruction and tool descriptions.
10. Cleanup: the README sentence; spikes stop opening claude-mem's database and prove non-recording through test homes; claude-mem's secret patterns checked against MemBaton's redaction; an independence sentence in the overview with a test that product code names no other product; AGENTS.md covers another tool's data (appended to its existing line that tests and spikes never open the real `~/.membaton`).
11. A private local script, which prints numbers only and lets no model read memory bodies, measures the restatement rate; hook latency, resume token differentials and the loading of the rewritten AGENTS.md come from real-host sessions the agent runs through the extended delivery gate.

## Not in scope

- Cancelled: decision candidates, their notice and promotion; failure markers; cache-token columns in `summary_log`; recent-flow lines in the start block; a usage-signal table; a session delta token cap; a language evaluation set; the other items of the private lists; skills (MemBaton ships none).
- Frozen, bug fixes only: the decisions feature, distribution, lifetime, delivery, search and the API summarizer backends. The agent path of `memory_forget` stays. Keying memory by the repository's origin URL is revisited after 0006.
- Real-use measurement and the handoff evaluation stay in 0006. No schema change, no new setting, no new dependency; the two switches (rule skip, resume skip) are build constants.

## Affected users and systems

Users of both hosts (start block, deltas, MCP texts, summaries); the daemon: `src/summarizer/mod.rs`, `src/inject.rs`, `src/core.rs`, `src/policy.rs`, `src/mcp.rs`, `src/memcli.rs`, `src/daemon.rs`, `src/main.rs`, `src/scope.rs`, `src/redact.rs`; tests; `spikes/host-check` and `spikes/summarizer`; README.md, AGENTS.md; the specs summarizer-runs.md, mcp-tools.md, injection.md, delivery.md, storage.md, cli.md, daemon.md, hosts.md, scope-session.md, settings.md, overview.md, decisions.md.

## New user decisions for decisions.md at closing

Numbered then, one row each:

1. The handoff-buffer definition above, as the purpose of memory and checkpoints; Goal 3 of the overview is restated with it.
2. The cancellations and the freeze listed under Not in scope.
3. No skills and no procedural-knowledge bundles: D17 ("skill bundle") is restated that way.
4. A small change ends with one audit; this amends [U15](../../specs/decisions.md) for small changes, and 0009 is such a change.
5. The risk decisions of 2026-12-09: the rule skip ships in shadow mode and is switched on only by measurement; the summarizer's input carries git facts; the one-line delta exempts the newest handoff; the label of `verified` is "Tried:"; the resume skip is per host after a check; the agent runs the real-host checks; duplication is measured by a local numbers-only script.

## Success criteria

- [ ] Spec audit PASS (one audit); code with tests; full `cargo test`, clippy, the M3 load tests and the breakaway script where [AGENTS.md](../../../AGENTS.md) requires them.
- [ ] Restated lines of new checkpoints (created after the release; at least 20 rows, else the result goes to the user) at most 30% in the private script's measure, against the baseline of pre-release checkpoints measured in the same run; the shadow verdicts and calls counted; no hook p90 above 1.0 s.
- [ ] A real-host check passes per host before that host's resume skip is on: by the token differential of spec section 7 (no interception), the old block is restored with the skip off, re-sent and not duplicated with it on, and a new block is sent when the start was lost. A host that does not pass keeps today's behavior.
- [ ] The fixed-cost gate passes; the independence test passes.
- [ ] The rule skip is switched on after the shadow criteria, or stays off with the reason recorded.
- [ ] Closing: proven contracts moved into `docs/specs/` and the decisions above recorded.
