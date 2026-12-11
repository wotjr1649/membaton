# 0016 Process and resource ownership: Spec

- Status: draft; P0 decided ([U97](../../specs/decisions.md#u97), section 12: every default holds); spec audit pending ([U15](../../specs/decisions.md#u15)).
- Relies on: [daemon.md](../../specs/daemon.md) (lifetime, Ensure, Shutdown, Process environment, Tick), [distribution.md](../../specs/distribution.md) (Update: Swap, Handoff, Rollback, `update`; Doctor), [network-auth.md](../../specs/network-auth.md) (MCP relay), [summarizer-backends.md](../../specs/summarizer-backends.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [scope-session.md](../../specs/scope-session.md) (git), [hosts.md](../../specs/hosts.md) (start-failure notice), [decisions.md](../../specs/decisions.md) (U15, U24, U62, U85, U93 to U97).
- Evidence is private (`artifacts/0016/`); finding ids (A#, B#, C#, Codex#) refer to the private pre-0014 audits.

## 1. What 0016 builds

Scope: [intent.md](intent.md). Sections 3 to 8 are U93's items, section 9 the P0 list with a recommended cut. No schema change, no new crate, no new setting; hook and relay messages keep their shape, so `api` stays 2. Released only when the user says so.

## 2. Findings on HEAD (0.9.0)

The four audits hold 51 ids. On HEAD: 12 were fixed by 0013 or 0014; 32 are in this draft (15) or its P0 list (17, sections 3 to 9); the other 7 belong to other owners (freshness, the 0012 close, budgets, maintenance) or are not defects, each with its reason in the private disposition table. No in-scope item changed since the audit: `backend.rs`, `codex.rs`, `upgrade.rs`, `port.rs`, `ensure.rs` and `hooklog.rs` are unchanged, `relay.rs` changed only for 0013's pass-through.

## 3. Child process trees (A#1, Codex#7, C#4, Codex#1)

- **One runner.** Every bounded child process goes through one function in `src/proc.rs`: git (`scope.rs`), the three backends (`claude`, `curl` for the API backends, the `codex app-server`), setup's and `update`'s host and `gh` commands, `netsh` (`port.rs`) and the exe version check (`upgrade.rs`). It spawns the child, assigns it at once to a new job object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, feeds stdin, and reads stdout and stderr on reader threads that send over channels. There is one deadline per call. At the deadline it terminates the job (the whole tree) and returns the time-limit outcome without joining the readers. Assignment failure (an API error) is logged to `hook.log` ("job: <error>") and the call goes on with today's direct-child kill.
- **After the direct child exits.** The readers get what is left of the deadline, at most 250 ms, to reach end-of-file; then the call returns with the output read so far and the child's exit status, and does not wait for a descendant that holds a pipe. For the daemon's children (git, backends) the runner then terminates the job, so no descendant outlives the call. Setup's and `update`'s host commands keep today's rule after a normal exit: their descendants are left running (a host may start its own long-lived helper), and the job handle is closed without killing; the tree is ended only at the deadline. A complete answer whose descendant held the pipe is not a time limit.
- **Output caps.** Backend output keeps its existing cap. Git stdout is capped at 256 KiB; a status or log read cut at the cap keeps what it read and is marked truncated, so a cut `status` is never read as clean (Codex#16, P0 item 4).
- **Start gap.** A child runs before it is assigned only for the microseconds between `CreateProcess` returning and the assignment; a launcher does not start its own child in that time. Code comment: "shortcut: assigned after spawn; use CREATE_SUSPENDED if a child is ever seen to escape".
- **Daemon-wide job.** At start, right after taking `daemon.lock`, the daemon assigns itself to a job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` whose only handle it holds; every process it starts is in that job (per-call jobs nest inside it), so a crash or any exit ends them. The daemon starts no process meant to outlive it (the upgrader and the daemon starts of `ensure` run in hook and CLI processes). Failure is logged and the daemon runs on. Hooks, the relay and the CLI do not do this.
- `codex.rs`'s shortcut comment about grandchildren goes.

## 4. Shutdown order (A#3, Codex#1)

`/admin/shutdown` (and any orderly end of `daemon run`) releases in the reverse order of acquisition:

1. A stop flag is set. The summarizer thread starts no new run; a backend call in flight is ended through its job. A run ended this way writes no outcome and counts as no failure; its window is run again by the next daemon. The Stop route's after-stop wait and other blocking tasks see the flag where they wait and return.
2. The HTTP server stops accepting and drains (as today); the listener closes.
3. The Tokio runtime shuts down with a 5-second cap; the summarizer thread is joined with the same cap.
4. `daemon.lock` is released, then the process exits.

So a free `daemon.lock` means the process has ended or is in its last instructions. `daemon stop` keeps its contract; the upgrader's `wait_free` and uninstall's stop wait for the lock to be free and then for the daemon's process (opened by the pid in the lock before the shutdown, its creation time checked) to end, within the same caps.

## 5. Summarizer children: environment and spawn errors (C#2, C#5)

- **Proxy (P0 D3).** `ensure` and the upgrader's daemon start put `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` from the starting process into the daemon's environment, as the upgrader already gets them (empty values left out); the daemon passes them only to the summarizer children, never to git or other children, and uses no proxy itself (loopback). A changed proxy applies from the next daemon start. Values are never logged or shown; doctor keeps no proxy item ([U56](../../specs/decisions.md#u56)), and the summarizer's last failure stays the signal. The [daemon.md](../../specs/daemon.md) Process environment row and [summarizer-backends.md](../../specs/summarizer-backends.md) say so.
- **Spawn errors.** At the three spawn sites only `io::ErrorKind::NotFound` is a setup stop ("missing"); every other spawn error is a transient failure, not reached (no cap count), logged with its kind (no path or value). An app-server that exits before answering `initialize` stays a setup stop (refused configuration) as today.

## 6. Start path (B#1, B#4)

- **Probe.** `ensure`'s `/health` probe connects with a 100 ms window and allows 1 s for the answer once connected, as the relay does; polling stays every 100 ms. A listener that accepts and never answers still costs at most 1 s.
- **One recorded start.** `ensure` takes `state/starts.lock` (waiting at most 1 s; still held: no start, outcome "no answer"), reads `daemon.lock` again, and only when it is still free records the start and spawns; it then keeps `starts.lock` until the spawned process holds `daemon.lock` or exits, at most 1 s. A caller that waited on `starts.lock` therefore finds the lock held and starts nothing. The guard's rule (5 starts in 10 minutes) is unchanged; a daemon that dies after taking its lock still counts. Test: N concurrent `ensure` on an empty test home record one start and leave one daemon.

## 7. Update handoff and the old image (B#3, B#2, B#11, Codex#15)

- **Old daemon without an answer (P0 D2).** when `daemon.lock` shows a pid and port and no correct `/health` proof arrives for 10 s, the upgrader ends that pid if its Win32 image path is the installed `membaton.exe` (checked before the swap, as rollback checks), then waits for the lock to be free and the process to end (10 s); a pid with another image is not ended: swap back, `failed`, "the running daemon (pid <pid>) does not answer; end it with `taskkill /PID <pid>`, then start a new session". `update`'s handoff does the same.
- **The started daemon.** `wait_started` accepts a running lock only when its pid is the started child's; a lock of another pid is not the new daemon.
- **Own image.** When the upgrader or `update` renamed the file it runs from, it hands that file to `setup::delete_after_exit` (uninstall's deferred delete) before it exits, so it goes once the process ends; a failure to arrange it is logged and the sweep stays the fallback.
- **Doctor's leftovers.** Each leftover is classified: an old exe that a running process maps (its image path, through `proc::image_path` over the process list) is `[ok]`, "in use by <n> MemBaton processes (sessions started before the update); removed after they end"; a download under 1 hour old or while `upgrade.lock` is held is `[ok]`, "an update is in progress"; only the rest keeps today's `[warn]`. The sweep is unchanged.

## 8. Relay (Codex#11, Codex#10)

- **Bounds.** At most 16 requests in flight; the stdin reader waits for a free slot (back-pressure to the host). At most 4 idle connections; pushing one drops expired ones first and drops the new one when 4 remain. Locally answered messages take no slot.
- **Cancellation.** The relay keeps the ids in flight. `notifications/cancelled` for an id in flight is not forwarded; the relay marks it, writes no answer for it, and closes that request's connection (never reused). An unknown id is ignored. The daemon may still finish the work; committed writes stay ([network-auth.md](../../specs/network-auth.md): nothing is ever resent).

## 9. P0 list

Taken in (same code paths, small) and left out, each with its reason, as ruled at P0 (D1, U97).

| # | Finding | Ruled | Fix shape |
| --- | --- | --- | --- |
| 1 | B#5: during an update a session-start shows the generic start-failure notice | in | while `upgrade.lock` is held and the caller waits, keep polling `/health` to its deadline; then the notice names "an update is running" ([hosts.md](../../specs/hosts.md) item 5) |
| 2 | B#9: a prompt or stop hook stops an older daemon and starts nothing | in | after its own shutdown request, wait at most 1 s for a free lock, then start |
| 3 | B#11b: doctor's "no Claude host process" counts 500 lines without a 7-day bound | in | the same 7-day bound as the relay line |
| 4 | Codex#16: git output read whole before 50 paths are used | in | the 256 KiB cap (section 3) and cleaning only rendered paths |
| 5 | Codex#8: the delivery 30-s check starved by a long summarizer pass | in | call the delivery check between runs when 30 s have passed |
| 6 | C#6: `summarizer test` blocks on the pass lock, then calls with no reader | in | wait for the pass lock only up to the CLI's wait less 5 s, else answer "busy, try again"; the pass returns between runs while a test waits |
| 7 | Codex#12, C#7a, A#11c: daemon-lifetime maps grow | in | the hourly tick keeps only live sessions' and worktrees' entries; the scope cache drops `None` entries no lookup waits on |
| 8 | C#7b: `restart_reads` stops at the first database error | in | log per session and go on |
| 9 | A#6 = B#6: `hook.log` rotation race between processes | in | rotate under `logs/hook.log.lock` (try once; busy: skip), size checked again under it |
| 10 | B#7: a token or `.env` temporary copy left when a hook dies mid-write | in | the daemon's start sweep deletes `*.tmp` copies of those files in the home older than 1 minute |
| 11 | B#13: the breakaway script accepts only `BREAKAWAY_OK` and loses its summary on a timeout | in (0016's own check) | accept `SILENT_BREAKAWAY_OK` too; a timed-out binary is a failure line, the summary always printed |
| 12 | `release.yml`: unpinned stable toolchain, no job timeout | out | a CI policy change (pinning conflicts with U82's newest-version rule); its own decision |
| 13 | A#9: no `/health` while the database migrates | out | changes the startup order and the handoff's waits; needs its own design |
| 14 | A#8: migration backups never expire | out | a retention decision (Goal 2) |
| 15 | A#5: clock `meta` writes on read paths | out | storage robustness, not ownership |
| 16 | A#7: restore's grace check differs from prune | out | forget/restore correctness, not ownership |
| 17 | B#10: `autostart enable` writes the Run value before the exe is known to run | out | matches today's contract order; low value |
| 18 | A#11e: `WSAStartup` without cleanup | out | reference-counted, a handful of calls per daemon |
| 19 | `state/codex-home` and `claude-home` growth | out | unmeasured; measure first |

## 10. Carried measurements

Read on the user's PC without asking ([U95](../../specs/decisions.md#u95)): the database opened read-only (SQLite `mode=ro`), output ids, states and counts only, never memory text.

1. The first scheduled `audit.yml` run (2026-12-14): a failure in checkout, toolchain or cargo-audit installation, a timeout, or an Audit step that did not complete (advisory database fetch or load, lockfile, network) is a run error, recorded and re-run with `gh workflow run audit.yml` on main; only a completed report listing a vulnerability or an unmaintained, unsound or yanked package is a finding, handled under U84.
2. 0014 spec 11 item 2, on or after 2026-12-17: Claude `start` rows with `source` `compact` that were `resent`, at most 5% over the 7 days after the 0014 update (before: about a third).
3. 0014 spec 11 item 3: schema 6; no `session.transcript_path` starting `\\?\X:\`; every `event` tombstone key in the exact digest form; `meta.scrub_cleanup` not set.
4. Beside this change: 0012's P10 ([0012 spec](../0012-lineage/spec.md) section 7, [plan](../0012-lineage/plan.md) P10), due at 20 summarizer checkpoints or 2026-12-24, then 0012's close.

## 11. Checks

- Tests first for each item, synthetic and on test homes: a git alias that sleeps past the limit through the real launcher leaves no survivor; a child whose grandchild holds stdout returns within 250 ms of its exit with its output; a backend child killed at the limit leaves no descendant; the daemon's job ends a child when the daemon is killed; after `/admin/shutdown` the lock is free only once the process has ended; spawn errors other than NotFound are transient; proxy variables reach the backend children only; N concurrent `ensure`, one start; the probe against a refused port returns in well under 1 s; a silent old daemon in the handoff (ended when its image is the installed exe, else `failed` with the cause); `wait_started` ignores another pid's lock; the upgrader's own old image is gone after it exits; doctor's three leftover classes; relay: 17 slow requests keep 16 in flight, idle connections capped at 4, a cancelled request writes no answer; each P0 item taken in.
- Full checks: `cargo test` and `cargo clippy --all-targets` without warnings. Start paths change (`ensure.rs`, `hookcli.rs`, `relay.rs`, `setup.rs`, `upgrade.rs`): `python -I scripts/run_breakaway_tests.py` and host-check set c8 for both hosts from a plain terminal that allows breakaway (U24). The daemon's tick and threads change: the load tests (`cargo test --test concurrency -- --ignored`).
- Handoff evaluation (P0 D4): default none, since 0016 changes no summary or injection content.

## 12. P0 decisions

Decided as [U97](../../specs/decisions.md#u97): every recommended default below holds.

| | Question | Recommended default |
| --- | --- | --- |
| D1 | Scope beyond U93's items | Section 9 rows 1 to 11 in, 12 to 19 out |
| D2 | An old daemon that holds its lock without answering, during an update | End it after 10 s when its image is the installed exe; otherwise swap back with the `taskkill` cause |
| D3 | Proxy for summarizer children | From the process that starts the daemon, passed only to summarizer children |
| D4 | Handoff evaluation | None for 0016 |

## 13. Contracts changed at closing

- [daemon.md](../../specs/daemon.md): Ensure (probe windows, the one recorded start), Shutdown (the release order), Process environment (the daemon's job, the proxy variables), Tick (map pruning, the home's temporary copies).
- [distribution.md](../../specs/distribution.md): Handoff and Rollback (the unanswering old daemon, the started pid, the process end after a free lock), Swap (the own image deleted after exit), Doctor (leftover classes, the 7-day host-process bound).
- [summarizer-backends.md](../../specs/summarizer-backends.md): the tree kill at the limit, spawn errors, proxy variables. [summarizer-runs.md](../../specs/summarizer-runs.md): a run ended by shutdown; the delivery check between runs; `summarizer test` busy.
- [scope-session.md](../../specs/scope-session.md): git's tree kill and output cap. [network-auth.md](../../specs/network-auth.md): relay bounds and cancellation. [hosts.md](../../specs/hosts.md) item 5: the update cause.
