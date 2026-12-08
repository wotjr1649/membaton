# 0005 Lifetime and evaluation: Plan

- Status: revision 1 (draft for audit cycle 1). No product code before audit PASS, and after it only when the user asks (U59).

| Step | Work | Check |
| --- | --- | --- |
| L1 | Library (spec 2, 4, 5): `restore` limited to a project; a purge plan without deleting; `prune` with `accept` always finishing the file cleanup; `retention apply` (plan and apply) in `src/policy.rs` | `tests/policy.rs`: restore of another project's root not found; plan rows equal the deleted rows; `accept` prune completes after a blocked purge; retention apply shortening, lengthening, clamping to now, leaving expired, superseded and forgotten rows |
| L2 | Daemon (spec 2, 3): `/admin/memory/<op>` routes (master token only, scope from the CLI's folder), the start and hourly prune and sweep tick, `hook.log` lines, in `src/daemon.rs` and `src/core.rs` | `tests/daemon.rs`: each route with and without the token, a derived MCP credential refused, no scope; prune at start deletes an expired row past grace; a broken settings file stops it |
| L3 | CLI (spec 2, 4, 5): the commands in `src/main.rs` and one new module; the 404 message; purge's and retention's question | Tests through the debug exe against a directly started daemon: outputs and exit codes, the question's `y`, `n`, end of input and `--yes` |
| L4 | Wording and doctor (spec 6): `src/inject.rs`, `src/setup.rs`, `src/doctor.rs` | `tests/inject.rs` (preface without the line), `tests/setup.rs`, `tests/doctor.rs` updated to the new texts; the prune line |
| L5 | Evaluation fixtures (spec 7): two read-only subagents write `eval/korean-records.json`, then `eval/korean-queries.json` from the labels only; committed before measuring | Counts and shapes checked; commit hash recorded in private evidence |
| L6 | Evaluations (spec 7): lifetime, expiry canary, purge with redaction off and on, Korean search; the long ones `#[ignore]`d | Each passes its declared criterion, or the Korean verdict is recorded for the user |
| L7 | Full `cargo test`, clippy, M3 load tests (`jobrun --timeout 3600 -- cargo test --test concurrency -- --ignored`; policy, core and daemon change), `python -I scripts/run_breakaway_tests.py` from a terminal that allows breakaway (the daemon start changes) | All pass |
| L8 | Release when the user asks (version, notes, marketplace as 0003 does); real-PC check by the user: `decision add`, `list`, `forget`, `restore` on a test topic, `membaton prune`, doctor's lines, the new preface and wording | Private evidence, summarized in `status.md` |
| L9 | Closing (spec 8): contracts into `docs/specs/`, the U43 note | Links checked |

## Risks

- The hourly prune is the first physical deletion on real databases: a wrong condition deletes memory. Mitigation: the existing library rules and holds are unchanged and tested; L2 tests the timer on a test home; the user's real database gets it only with a release.
- Admin routes are a new write path with `trust='user'`; any process of the user with the token can call them, as the CLI can (network-auth.md threat model: an agent with a shell is not blocked).
- `retention apply` hides rows at once when shortened; the plan, the `[y/N]` question and the grace before deletion limit the damage, and nothing revives.
- The Korean evaluation uses agent-written records; a pass here is no proof on real memory (0006).
