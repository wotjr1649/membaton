# 0016 Process and resource ownership: Intent

- Opened as the process and resource change of [U85](../../specs/decisions.md#u85), numbered 0016 by [U93](../../specs/decisions.md#u93), which also set its drafting scope: U85's named items plus the defects on the same code paths, the other process and resource findings listed for P0. The user's P0 ruling sets the final scope.
- Private inputs: the pre-0014 audits (`artifacts/0014-pre/`: synthesis, audits A, B, C and Codex, reproductions) and their re-check on HEAD 243a3a1, release 0.9.0 (`artifacts/0016/recheck-*.md`, the disposition of every finding id in `artifacts/0016/dispositions.md`). Public files carry counts and outcomes only.

## Problem

MemBaton starts processes it does not own to their end, and lets some resources grow or wait without a bound. Every item below was re-checked on 0.9.0 and is still present; 0013 to 0015 did not touch these paths.

- **Child process trees.** A git call that reaches its 2-second limit kills only Git for Windows' launcher (`cmd\git.exe`); the real git and its children run on, holding the output pipes, so the reader threads wait past the limit. The summarizer's `claude`, `curl` and `codex app-server` children are in no job: a time limit kills only the direct child, and `daemon stop` or an update leaves a call running, paid for and never stored. Setup's host commands, `netsh` and the exe version check wait for pipe end-of-file with no deadline once the command has exited.
- **Shutdown order.** The daemon releases `daemon.lock` and its port about 2 seconds before its process ends, while blocking work and the summarizer thread still run; a hook can start a second daemon in that window, and the upgrader reads the free lock as "stopped".
- **Summarizer children's environment and errors.** The children get no proxy variables, so behind a proxy every call fails as transient; any spawn error of an existing executable (antivirus, access denied) is reported as "missing" and stops the backend.
- **Start path.** Concurrent first hooks each record a start, so the start-storm guard trips while a healthy daemon runs and then blocks every start for 10 minutes (reproduced). The first `/health` probe spends a whole second on a refused loopback connect.
- **Update handoff.** An old daemon that holds its lock but does not answer is neither stopped nor detected: the new daemon cannot start, the old lock is read as the new daemon's, and the outcome blames the new daemon and advises a command that cannot work (reproduced). The upgrader and `membaton update` rename their own running image and cannot delete it; the next sweep skips while the upgrader holds `upgrade.lock`, so doctor warns about leftovers for up to an hour after every update, and its leftovers line does not tell a file in use from a failed delete (the user's doctor shows this today).
- **Relay.** One thread per input line and an idle-connection list without a cap; a cancelled request's answer is still written.

## Outcome

1. Every child process MemBaton starts with a deadline is ended as a whole tree at that deadline, and the call stops waiting for its output by then; children of the daemon end when the daemon ends, however it ends.
2. `daemon.lock` is the last thing the daemon releases: a free lock means none of its threads is left to write, and callers that need the process gone wait for its handle.
3. Summarizer children get the proxy variables (P0 D3), and only a missing executable is reported as missing.
4. Concurrent cold starts record one start (only a daemon that takes the lock records); the first probe costs at most about 100 ms when nothing listens.
5. An update with an unresponsive old daemon ends in a correct state with a true cause (P0 D2); the upgrader's and `update`'s own old image goes when they exit; doctor tells "in use" and "in progress" apart from a failed delete.
6. The relay bounds its threads and idle connections and honours stdio cancellation.
7. The P0 items the user takes in (spec 9) are fixed with the same checks.
8. The measurements carried from 0014 and 0015 (spec 10) are read and recorded.

## Not in scope

- Freshness (0017), validation and per-item provenance (0018).
- Process and resource findings the user leaves out at P0 (spec 9 lists each with its reason); defects that are not process or resource ownership (`artifacts/0016/dispositions.md`).
- Any schema change, new crate or new setting; hook and relay messages keep their shape, so `api` stays 2.
- The paused 0012's P10 measurement and close run beside this change ([U94](../../specs/decisions.md#u94)) and do not reopen 0012.
