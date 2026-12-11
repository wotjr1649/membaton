# 0016 Process and resource ownership: Spec

- Status: draft; P0 decided ([U97](../../specs/decisions.md#u97), section 12: every default holds); spec audit pending ([U15](../../specs/decisions.md#u15)).
- Relies on: [daemon.md](../../specs/daemon.md) (lifetime, Ensure, Shutdown, Process environment, Tick), [distribution.md](../../specs/distribution.md) (Update: Swap, Handoff, Rollback, `update`; Doctor), [network-auth.md](../../specs/network-auth.md) (MCP relay), [summarizer-backends.md](../../specs/summarizer-backends.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [scope-session.md](../../specs/scope-session.md) (git), [hosts.md](../../specs/hosts.md) (start-failure notice), [decisions.md](../../specs/decisions.md) (U15, U24, U62, U85, U93 to U97).
- Evidence is private (`artifacts/0016/`); finding ids (A#, B#, C#, Codex#) refer to the private pre-0014 audits.

## 1. What 0016 builds

Scope: [intent.md](intent.md). Sections 3 to 8 are U93's items, section 9 the P0 list with a recommended cut. No schema change, no new crate, no new setting; hook and relay messages keep their shape, so `api` stays 2. Released only when the user says so.

## 2. Findings on HEAD (0.9.0)

The four audits hold 51 ids. On HEAD: 12 were fixed by 0013 or 0014; 32 are in this draft (15) or its P0 list (17, sections 3 to 9); the other 7 belong to other owners (freshness, the 0012 close, budgets, maintenance) or are not defects, each with its reason in the private disposition table. No draft item changed since the audit (one P0 detail did: since 0014 the scope cache drops a `None` entry when its last lookup ends, so only found entries grow, P0 row 7): `backend.rs`, `codex.rs`, `upgrade.rs`, `port.rs`, `ensure.rs` and `hooklog.rs` are unchanged, `relay.rs` changed only for 0013's pass-through.

## 3. Child process trees (A#1, Codex#7, C#4, Codex#1)

- **One runner.** Every child process MemBaton starts with a deadline goes through one function in `src/proc.rs`: git (`scope.rs`), the three backends (`claude`, `curl` for the API backends, the `codex app-server`), `netsh` (`port.rs`), the exe version check, the upgrader's download (`upgrade.rs`), and in setup and `update` the host and `gh` commands, the exe fetch and the catalog reads (`setup.rs`). It reads only the pipes the caller asked for (the exe fetch keeps curl's progress bar on the console), feeds stdin from its own writer thread as today, and has one deadline per call: the caller's limit, or for a curl with `--max-time` that time plus 30 s.
- **Membership before the first instruction.** The runner creates the child with `CREATE_SUSPENDED`, assigns it to a new job object, then resumes its one thread (found by a thread snapshot of that pid, `CreateToolhelp32Snapshot`, `OpenThread`, `ResumeThread`). No code of the child runs outside the job, so no descendant escapes it. Any failed step terminates the suspended process and fails the call: a daemon child's call fails as transient ("job: <step>", not reached, no cap count); a CLI or upgrader call fails with that cause.
- **Two job kinds.** A *daemon child* (git, backends, `netsh` in the daemon) gets `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; at the deadline the runner terminates the job, and after the direct child exits it terminates the job too, so no descendant outlives the call. A *CLI child* (setup's and `update`'s commands, the upgrader's download and version check, `netsh` in setup) gets a job without kill-on-close, as setup's job is today: terminated at the deadline, its handle simply closed after a normal exit, so a host's long-lived helper survives as now.
- **Output.** Reader threads send each chunk over a channel as it arrives, with a read error or the cap marked. After the direct child exits, the readers get what is left of the deadline, at most 250 ms, to reach end-of-file; then the call returns the bytes read, the exit status and a `complete` flag (end-of-file reached on every pipe, no cap hit). A backend answer that parses and fits its schema is used even when not `complete` (a descendant held the pipe), and is not a time limit. Git stdout is capped at 256 KiB: parsers use only whole records (up to the last NUL or newline), and git facts that are not `complete` are "more than shown": `status` never reads as clean, and a path check never treats a missing path as absent evidence (Codex#16, P0 row 4). Backend output keeps its existing cap.
- **Daemon-wide job.** At start, right after taking `daemon.lock`, the daemon assigns itself to a job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; the handle is kept in a static for the process's life and never closed by code, so only the process's end closes it and kills what remains. Per-call jobs nest inside it. The daemon starts no process meant to outlive it (the upgrader and the daemon starts of `ensure` run in hook and CLI processes). A failed assignment is logged and the daemon runs on (per-call jobs still own each call). Hooks, the relay and the CLI do not do this.
- `codex.rs`'s and `setup.rs`'s shortcut comments about escaping descendants go.

## 4. Shutdown order (A#3, Codex#1)

`/admin/shutdown` (and any orderly end of `daemon run`) starts one shutdown deadline of 5 s and releases in the reverse order of acquisition:

1. A stop flag is set. The summarizer thread starts no new run and no new call; a backend call in flight, the scheduler's or a test's, is ended through its job. A run ended this way writes no outcome and counts as no failure; its window is run again by the next daemon. A test ended this way answers "the daemon is stopping" and writes no stop, pause or `summary_log` row. The Stop route's after-stop wait, the tick and other blocking tasks check the flag where they wait and return.
2. The HTTP server stops accepting and drains in-flight requests; a hook arriving now gets no answer (as with any daemon that is down) and runs its usual failure path.
3. The Tokio runtime shuts down and the summarizer thread is joined, both within what is left of the deadline.
4. All done within the deadline: `daemon.lock` is released, then the process exits. Any step still running at the deadline: the daemon logs "shutdown: <step> did not end within 5 s; exiting" and ends its process at once without releasing the lock in code; Windows releases it when the process ends, and the daemon-wide job ends its children. SQLite's WAL keeps the database consistent either way.

So a free `daemon.lock` means the process has ended or is in its last instructions with no thread left to write. `daemon stop` keeps its contract. The upgrader's handoff, rollback and uninstall open the daemon's process (the pid in the lock, its creation time checked) with `SYNCHRONIZE` before they send the shutdown, and wait for that handle to be signalled, within their existing 10 s; a free lock alone is not taken as "stopped".

## 5. Summarizer children: environment and spawn errors (C#2, C#5)

- **Proxy (P0 D3).** `ensure` and the upgrader's daemon start put `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` from the starting process into the daemon's environment, as the upgrader already gets them (empty values left out); the daemon passes them only to the summarizer children, never to git or other children, and uses no proxy itself (loopback). A changed proxy applies from the next daemon start. Values are never logged or shown; doctor keeps no proxy item ([U56](../../specs/decisions.md#u56)), and the summarizer's last failure stays the signal. The [daemon.md](../../specs/daemon.md) Process environment row and [summarizer-backends.md](../../specs/summarizer-backends.md) say so.
- **Spawn errors.** At the three spawn sites only `io::ErrorKind::NotFound` is a setup stop ("missing"); every other spawn error is a transient failure, not reached (no cap count), logged with its kind (no path or value). An app-server that exits before answering `initialize` stays a setup stop (refused configuration) as today.

## 6. Start path (B#1, B#4)

- **One budget.** Every wait inside one `ensure` shares the caller's deadline: 3 s for session-start, 1 s for prompt and stop (under their 1.5 s watchdog), which still do not wait for a started daemon to answer. Nothing waits past it.
- **Probe.** `/health` probes connect with a 100 ms window and allow 1 s for the answer once connected (both capped by the deadline), as the relay does; polling stays every 100 ms. A listener that accepts and never answers costs at most 1 s.
- **Start reservation.** With no answer and `daemon.lock` free, `ensure` takes `state/starts.lock` (waiting within the deadline; still held: no start, outcome "no answer"), then under that one lock reads `daemon.lock` again and `state/starting` (the pid and creation time of the last spawned daemon, written atomically). It starts nothing when `daemon.lock` is held, or when `state/starting` names a process that is still alive and was created less than 30 s ago (a start in progress). Otherwise it applies the guard, records the start, spawns, writes `state/starting` and releases `starts.lock` at once; it never holds it while waiting for the child. `record_start` takes no lock of its own when called under `starts.lock`. So concurrent cold starts spawn and record one daemon, a child slow to take its lock keeps its reservation while it lives (up to 30 s), and a hook that ends early leaves the reservation to the child it started. The guard's rule (5 starts in 10 minutes) is unchanged; a daemon that dies after its start still counts.

## 7. Update handoff and the old image (B#3, B#2, B#11, Codex#15)

- **Old daemon without an answer (P0 D2).** when `daemon.lock` shows a pid and port and no correct `/health` proof arrives for 10 s, the upgrader ends that pid if its Win32 image path is the installed `membaton.exe` (checked before the swap, as rollback checks), then waits for the lock to be free and the process to end (10 s); a pid with another image is not ended: swap back, `failed`, "the running daemon (pid <pid>) does not answer; end it with `taskkill /PID <pid>`, then start a new session". `update`'s handoff does the same.
- **The started daemon.** `wait_started` accepts a running lock only when its pid is the started child's; a lock of another pid is not the new daemon.
- **Own image.** When the upgrader or `update` renamed the file it runs from, it hands that file to `setup::delete_after_exit` (uninstall's deferred delete) before it exits, so it goes once the process ends; a failure to arrange it is logged and the sweep stays the fallback.
- **Doctor's leftovers.** Each leftover is classified: an old exe that running processes use as their image (`proc::image_path` over the process list) is `[ok]`, "in use by <n> MemBaton processes; removed after they end"; any download while `upgrade.lock` is held is `[ok]`, "an update is in progress"; a download under 1 hour old with the lock free is `[ok]`, "removed once it is an hour old"; when some process image cannot be read, an unmatched old exe says "may be in use (<n> processes could not be checked)" as `[warn]`; the rest keeps today's `[warn]` text. Doctor does not call a file a failed delete; the sweep is unchanged.

## 8. Relay (Codex#11, Codex#10)

- **Bounds.** At most 16 forwarded requests in flight. The stdin reader never blocks on a slot: a request that finds 16 in flight gets at once -32006 "MemBaton's relay is busy (16 requests in flight); try again." (from the reserved range of [network-auth.md](../../specs/network-auth.md)), and a notification then is dropped and logged, as with no daemon; so cancellations and stdin EOF are always read. At most 4 idle connections; pushing one drops expired ones first and drops the new one when 4 remain. Locally answered messages take no slot.
- **Cancellation.** The relay registers each forwarded id in input order before its worker starts. `notifications/cancelled` for an id in flight is not forwarded; under the stdout lock the relay marks it cancelled and shuts down that request's socket (never reused); a worker checks the mark under the same lock before it writes, so an answer is either written before the cancellation was read or never. An unknown or finished id is ignored. The daemon may still finish the work; committed writes stay ([network-auth.md](../../specs/network-auth.md): nothing is ever resent).

## 9. P0 list

Taken in (same code paths, small) and left out, each with its reason, as ruled at P0 (D1, U97).

| # | Finding | Ruled | Fix shape |
| --- | --- | --- | --- |
| 1 | B#5: during an update a session-start shows the generic start-failure notice | in | while `upgrade.lock` is held and the caller waits, keep polling `/health` to its deadline; then the notice names "an update is running" ([hosts.md](../../specs/hosts.md) item 5) |
| 2 | B#9: a prompt or stop hook stops an older daemon and starts nothing | in | after its own shutdown request, wait at most 1 s for a free lock, then start |
| 3 | B#11b: doctor's "no Claude host process" counts 500 lines without a 7-day bound | in | the same 7-day bound as the relay line |
| 4 | Codex#16: git output read whole before 50 paths are used | in | the 256 KiB cap (section 3) and cleaning only rendered paths |
| 5 | Codex#8: the delivery 30-s check starved by a long summarizer pass | in | call the delivery check between runs when 30 s have passed |
| 6 | C#6: `summarizer test` blocks on the pass lock, then calls with no reader | in | the daemon reads the backend's limit `T` once per test; waits for the pass lock at most `T` + 10 s (the CLI waits 3`T` + 30 s), else answers "busy, try again" with no call; the pass returns between runs while a test waits; after the lock, the stop flag is checked before the call (section 4) |
| 7 | Codex#12, C#7a, A#11c: daemon-lifetime maps grow | in | the hourly tick keeps only live sessions' entries in `measured` and live worktrees' in `git_states`, and clears the scope cache's found entries when no lookup is in flight (in-flight lookups keep their generation rule); `None` entries already go when their last lookup ends |
| 8 | C#7b: `restart_reads` stops at the first database error | in | log per session and go on |
| 9 | A#6 = B#6: `hook.log` rotation race between processes | in | rotate under `logs/hook.log.lock` (try once; busy: skip), size checked again under it |
| 10 | B#7: a token or `.env` temporary copy left when a hook dies mid-write | in | the daemon's start sweep deletes `*.tmp` copies of those files in the home older than 1 minute |
| 11 | B#13: the breakaway script accepts only `BREAKAWAY_OK` and loses its summary on a timeout | in (0016's own check) | accept `SILENT_BREAKAWAY_OK` too; each run sets `TEMP` and `TMP` to its own new folder, so every test home lies under it; a binary over its time is ended, then every process whose image lies under the repository's `target` folder or that run folder is ended and its end confirmed before the next binary (the real daemon's image is under `%LOCALAPPDATA%\membaton\bin`, never touched); a timed-out binary is a failure line and the summary is always printed |

Left out, each for its own change: 12 `release.yml`'s unpinned toolchain and missing job timeout (a CI policy; pinning meets U82's newest-version rule); 13 A#9, no `/health` while the database migrates (a new startup order); 14 A#8, migration backups never expire (a retention decision); 15 A#5, clock `meta` writes on read paths, and 16 A#7, restore's grace against prune (storage and policy correctness); 17 B#10, `autostart enable`'s order (today's contract); 18 A#11e, `WSAStartup` without cleanup (a handful of reference-counted calls); 19 `state/codex-home` and `claude-home` growth (unmeasured).

## 10. Carried measurements

Read on the user's PC without asking ([U95](../../specs/decisions.md#u95)): the database opened read-only (SQLite `mode=ro`), output ids, states and counts only, never memory text.

1. The first scheduled `audit.yml` run (2026-12-14). A run that did not complete (checkout, toolchain or cargo-audit installation, a timeout, an advisory database or lockfile error) is a run error, recorded and re-run on main; only a completed report listing a vulnerability or an unmaintained, unsound or yanked package is a finding (U84).
2. 0014 spec 11 item 2, on or after 2026-12-17: Claude `start` rows with `source` `compact` that were `resent`, at most 5% over the 7 days after the 0014 update.
3. 0014 spec 11 item 3: schema 6; no `session.transcript_path` starting `\\?\X:\`; every `event` tombstone key in the exact digest form; `meta.scrub_cleanup` not set.
4. Beside this change: 0012's P10 ([0012 spec](../0012-lineage/spec.md) section 7, [plan](../0012-lineage/plan.md) P10), due at 20 summarizer checkpoints or 2026-12-24, then 0012's close.

## 11. Checks

- Tests first for each item, synthetic and on test homes. In ordinary `cargo test` (no breakaway needed): a synthetic launcher that starts a grandchild at once and a git alias that sleeps past the limit leave no survivor; a failed job step ends the suspended child; a grandchild holding stdout returns within 250 ms of its parent's exit with the output, `complete` false, and a schema-valid backend answer counts; cap boundaries in a NUL record, a UTF-8 sequence, a rename pair and a log record; backend kills for `claude`, `curl` and the app-server with synthetic executables; a CLI child's helper survives a normal exit and dies at the deadline; spawn errors other than NotFound are transient; proxy variables reach backend children only; the daemon's job ends a child when the daemon is killed; after `/admin/shutdown` with a hook, a test call and a tick in flight the process ends within 5 s and the lock is free only after the handle is signalled; a step over the deadline ends the process; `summarizer test`'s busy answer and its stop during a call; doctor's leftover classes; relay: 16 slow requests then a 17th gets -32006, a cancelled one writes no answer and its socket closes while the others stay, EOF read under load; each P0 row taken in.
- `#[ignore]`d start tests (`python -I scripts/run_breakaway_tests.py`, plain terminal, U24): N concurrent `ensure` (and several prompt hooks) record one start and leave one daemon, a child slow to take its lock keeps its reservation; the probe against a refused port; the update-in-progress notice; a silent old daemon in the handoff (ended when its image is the installed exe, else `failed` with the cause); `wait_started` ignores another pid's lock; the upgrader's own old image gone after it exits; the script's timeout path with a synthetic binary that hangs after starting a daemon (summary printed, no survivor).
- Full checks after every step: `cargo test` and `cargo clippy --all-targets` without warnings. Every step touching `ensure.rs`, `hookcli.rs`, `relay.rs`, `setup.rs` or `upgrade.rs` also runs the start checks: the breakaway script and host-check set c8 for both hosts (real hosts, apart from the synthetic tests). Steps touching the daemon's tick, threads or database access run the load tests.
- Handoff evaluation (P0 D4): none, since 0016 changes no summary or injection content.

## 12. P0 decisions

Decided as [U97](../../specs/decisions.md#u97): every recommended default below holds.

| | Question | Recommended default |
| --- | --- | --- |
| D1 | Scope beyond U93's items | Section 9 rows 1 to 11 in, 12 to 19 out |
| D2 | An old daemon that holds its lock without answering, during an update | End it after 10 s when its image is the installed exe; otherwise swap back with the `taskkill` cause |
| D3 | Proxy for summarizer children | From the process that starts the daemon, passed only to summarizer children |
| D4 | Handoff evaluation | None for 0016 |

## 13. Contracts changed at closing

- [daemon.md](../../specs/daemon.md): Ensure (one budget, probe windows, the start reservation), Shutdown (the order and its deadline), Process environment (the daemon's job, the proxy variables), Tick (map and cache pruning, the home's temporary copies).
- [distribution.md](../../specs/distribution.md): Upgrader (the download on the runner), Handoff and Rollback (the unanswering old daemon, the started pid, waiting on the process handle), Swap (the own image deleted after exit), `update` (its curl and host commands on the runner), Uninstall (waiting on the daemon's process), Doctor (leftover classes, the 7-day host-process bound).
- [summarizer-backends.md](../../specs/summarizer-backends.md): the job and tree kill at the limit, spawn errors, proxy variables, `membaton summarizer test` (busy, stopped by shutdown). [summarizer-runs.md](../../specs/summarizer-runs.md): a run ended by shutdown; the pass returning between runs. [delivery.md](../../specs/delivery.md): the 30-s check between runs.
- [scope-session.md](../../specs/scope-session.md): git's job, output cap and incomplete facts. [network-auth.md](../../specs/network-auth.md): relay bounds, -32006 and cancellation. [hosts.md](../../specs/hosts.md) item 5: the update cause.
