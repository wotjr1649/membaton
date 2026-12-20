# Settings

The contract for `~/.membaton/settings.json`: its format, validation, environment overrides, the test-only variables and the keys with their defaults.

- The location is the single file `~/.membaton/settings.json`. Only keys the user changed are stored. MemBaton writes the file only when `membaton summarizer test` stores an executable path ([summarizer-backends.md](summarizer-backends.md)) or setup stores `daemon.port` ([distribution.md](distribution.md), Setup): atomically (the temporary file `settings.json.<pid>.tmp`, then replace), as indented JSON without a BOM, and never over a file that cannot be parsed as a JSON object. The write holds an exclusive lock on the lock byte of `settings.json.lock` in the home, a file that is kept, never deleted, and opened without inheritance, taken as the daemon's lock is (`LockFileEx`, failing at once) and retried every 50 ms up to a monotonic 5-second deadline, then `settings.json is being changed by another MemBaton command; try again` with the file unchanged. The lock covers read, merge, write and replace and ends when its handle drops; only this write takes it, so older executables and hand edits are not serialized.
- Keys are stored nested by their dotted path (`{"retention": {"checkpoint": "30d"}}`); a top-level dotted key is read the same way. A UTF-8 BOM is allowed.
- File order ([U114](decisions.md#u114)): read members in source order, descending into groups in place. For an identical JSON name the last complete member counts, at its final position. When nested and dotted paths name the same leaf, only the last occurrence is validated and used. A winning `null` restores the default (an unlimited optional cap, the empty backend list); an invalid winner takes the usual error path and an earlier value is never recovered. Errors for a malformed parent group, hidden keys, environment precedence, reload boundaries and the prune guard are unchanged. Reading never reorders the file. A write keeps the relative order and values of unrelated members, unknown settings included, and updates the effective leaf even when its winning form is dotted.
- The daemon loads settings at startup. See [backend reloads](summarizer-backends.md#backends) for the live `summarizer.*` keys. Restart it to apply storage limits. An unknown key warns. A missing or null key uses its default. An invalid value falls back to its default except for the [backend list](summarizer-backends.md#backend-list), the three storage limits below and the [standing policy](storage.md#standing-decisions) (an error in any `limits.standing_*` value, a `limits` that is no object or a file that cannot be read as an object blocks promotions to standing and restores of retired standing decisions; it never enables an admission by a default, and edits of live standing decisions continue). Doctor reports errors. The [prune guard](storage.md#lifetime-rules) also checks startup errors and changes to retention.
- Counts are unsigned 32-bit integers unless a narrower range is given. Reject out-of-range values. The minimum is one for `inject.session_start.max_tokens` and `limits.*`, except two for `limits.standing_repeat_sessions`. Other counts allow zero where the table permits it. `limits.standing_window` is a duration of at most 30 days (the lifetime of the standing events it counts).
- [U104](decisions.md#u104) and [U105](decisions.md#u105) make `limits.decisions_per_project`, `limits.checkpoints_per_worktree` and `limits.standing_per_session` optional. Each defaults to the exact string `"off"` (unlimited). Explicit numbers survive an update. A malformed settings file invalidates all three limits. An invalid storage limit rejects increases in its live count and causes no eviction. See [storage limits](storage.md#lifetime-rules). The summarizer has no daily or per-session call limit ([U225](decisions.md#u225)); an empty or absent `summarizer.backends` pauses it, and a leftover `summarizer.daily_calls` is described in [limits](summarizer-runs.md#limits-setup-errors-and-notices).
- Each minute interval below accepts 1–525600.
- Duration syntax: `^[1-9][0-9]{0,3}(h|d)$`, from 1 hour to 365 days. There is no `off`. Decisions have a 365-day absolute limit, so a longer value has no meaning.
- Environment variables: the name is `MEMBATON_` plus the key in uppercase with `.` replaced by `__` (for example `MEMBATON_INJECT__PROMPT_DELTA__MAX_ITEMS`). In that process it takes precedence over the file. A key whose "Environment variable" column in the table below is "No" is read only from the file. The daemon started by `ensure` has the minimal environment ([daemon.md](daemon.md)), so an environment variable for a daemon-side key has an effect only when the user starts the daemon directly from a terminal with `membaton daemon run`. Environment booleans accept `true`, `false`, `1` and `0`.
- Test-only environment variables (debug builds only; release builds ignore them):
  - `MEMBATON_TEST_HOME`: the folder to use instead of `~/.membaton`. `--home` wins over it; both exist only in debug builds. The token, settings (including the port), DB and lock all go under it. Tests and spikes do not use the real `~/.membaton`.
    - When this variable is set, `ensure` passes `--home <folder>` (a debug-build-only argument; a release build rejects it) on the daemon command line. This is so that, because of the minimal environment, a test daemon does not leak into the real folder.
    - If the settings in that folder have no `daemon.port`, the daemon and `ensure` refuse to start and the MCP relay answers -32004. Otherwise they would use the default port 43851, which the real daemon holds.
  - `MEMBATON_TEST_NO_REDACT=1`: turns redaction off.
  - `MEMBATON_TEST_LOCALE`: a locale name (such as `ko-KR`) that the daemon uses at start instead of the user's, for the memory language rule ([storage.md](storage.md), Memory language); an empty value is ignored.
  - `MEMBATON_TEST_CLOCK_OFFSET_MS`: a value added to the wall clock. The expiry canary (`tests/suite/eval.rs`) restarts a directly started test daemon at growing offsets, in steps of at most 12 hours past each hold, to see expiry, the tick's skip of a clock more than a day off, `membaton prune`'s acceptance and physical deletion on real time rules.
  - A file `test-no-port-var` in the test home (not a variable) makes `MEMBATON_PORT` count as absent there; without it a test home counts the user variable as present, so setup's and `update`'s deletion step is printed. Release builds have no test home.
  - A file `test-drop` in the test home (not a variable) holds a count: that many of the hook's next outputs holding a data block are not written, one less each time, so the delivery gate can force a loss ([delivery.md](delivery.md)). Release builds ignore it.
  - A file `test-resume-skip` in the test home (not a variable) holds `on` or `off`: the daemon reads it from its home at each session-start answer and then forces the resume skip of [injection.md](injection.md) (A resumed session) on or off for both hosts. Any other content, or no file, leaves the build constants. Release builds ignore it.
  - A file `test-elevated` in the test home (not a variable) makes the daemon report `"elevated": true` in `/health` ([daemon.md](daemon.md), Version); with a test home the daemon does not read its token for this, so tests run the same from an elevated shell. Release builds ignore it.
  - Files in the test home that steer a test (not variables; release builds ignore them): `test-git-timeout-ms` and `test-version-timeout-ms` hold git's and the `--version` check's limit in milliseconds for tests that do not exercise those limits; the product's limits never change. Others hold or stall one step so a test can order events: the upgrader's handoff and rollback (`test-hold-handoff` until `test-go-handoff`, `test-free-first`, `test-free-after-health`, `test-free-before-rollback`, `test-refuse-open`, `test-kill-unsent`; each stage's time goes to `test-stages`), the daemon's shutdown (`test-shutdown-stall`, `test-finish-late`, `test-log-stall`, `test-log-write-stall`), `hook.log` rotation (`test-hooklog-hold-<stage>`), the relay (`test-relay-*`: holds of its logger, local thread, slots and watchdog, a forced panic, a trace and the watchdog's limit) and uninstall's deferred delete (`tasklist-stand-in`, `find-stand-in`, `rounds`). `MEMBATON_TEST_TICK_HOLD` names a file whose existence holds the tick. With a test home the product also appends each helper it starts with explicit breakaway to `procs.txt` in the temporary folder, for the breakaway script.
  - The daemon started by `ensure` has the minimal environment, so it does not receive `MEMBATON_TEST_NO_REDACT`, `MEMBATON_TEST_LOCALE` or `MEMBATON_TEST_CLOCK_OFFSET_MS` (`MEMBATON_TEST_HOME` reaches it as `--home`). Tests that need them start the daemon directly with `membaton daemon run`.

The "Yes" in the "Environment variable" column also has an effect only in the process that reads that key. `inject.*` is read by the daemon, so it has an effect only when the daemon is started directly.

| Key | Default | Environment variable |
| --- | --- | --- |
| `retention.checkpoint` / `.decision` / `.grace` | `30d` / `90d` / `7d` | No |
| `retention.standing_grace` | `90d` (a standing row leaving `active`, [storage.md](storage.md#standing-decisions)) | No |
| `retention.backup` | `30d` (migration backups, [storage.md](storage.md#backups-and-logs)) | No |
| `retention.task_idle` | `7d` (an open task nobody touched closes when its head has had no successor for this long, [idle closure](storage.md#tasks); a `retention.*` key, so the prune guard also stops it; 1h to 365d, no `off`, 365d turns it off in practice) | No |
| `inject.session_start.max_tokens` | 1200 | Yes |
| `inject.session_start.decisions` | 15 | Yes |
| `inject.session_start.other_worktrees` | 3 (accepted for compatibility, no effect) | Yes |
| `inject.prompt_delta.max_items` | 3 | Yes |
| `inject.stale.reverify_after` / `.promote_before_expiry` | `60d` / `14d` | Yes |
| `inject.stale.standing_review_after` / `.handoff_before_expiry` | `180d` / `7d` | No |
| `limits.decisions_per_project` | `"off"` (live agent decisions) | No |
| `limits.checkpoints_per_worktree` | `"off"` | No |
| `limits.standing_per_project` / `limits.standing_per_session` | 30 live standing decisions / `"off"` | No |
| `limits.standing_per_project_window` / `limits.standing_window` | 30 entries / `24h` | No |
| `limits.standing_quote_text_max` | 2000 input characters | No |
| `limits.standing_repeat_sessions` / `limits.standing_repeat_gap` | 2 distinct sessions / `24h` | No |
| `limits.warn_checkpoints_per_worktree` | 10000 | No |
| `limits.warn_decisions_per_project` | 1000 (live agent decisions) | No |
| `limits.warn_database_mib` | 512 (database and WAL) | No |
| `daemon.port` | 43851 until setup stores another ([network-auth.md](network-auth.md)) | No |
| `git.path` | none (looked up in the registry) | No |
| `metrics.enabled` | true | Yes |
| `summarizer.backends` | `[]` (no summarizer; an ordered list of `codex`, `claude`, `anthropic`, `openai`) | No |
| `summarizer.cross_vendor` | `false` | No |
| `summarizer.codex.model` / `.claude.model` / `.anthropic.model` / `.openai.model` | `gpt-6-luna` / `haiku` / `claude-haiku-5-5` / `gpt-6-luna` | No |
| `summarizer.anthropic.effort` / `.openai.effort` | `low` (or `none`) | No |
| `summarizer.idle_minutes` | 5 (1-1440) | No |
| `summarizer.stuck_retry_minutes` / `.limit_retry_minutes` | 360 / 60 | No |
| `summarizer.timeout_seconds` | 120 (10-600) | No |
| `summarizer.codex_path` / `.claude_path` | none (`summarizer test` fills them) | No |

The removed keys `summarizer.skip_after`, `summarizer.open_turn_chars`, `summarizer.open_turn_interval_minutes`, `summarizer.daily_calls`, `summarizer.session_calls_per_hour`, `summarizer.open_turn_cap_percent`, `summarizer.breaker_failures`, `summarizer.breaker_first_minutes`, `summarizer.breaker_second_minutes` and `summarizer.breaker_later_minutes` produce only the unknown-key warning, which names the key; their value is not read. The one exception is a leftover `summarizer.daily_calls` of 0 or an invalid value, which keeps automatic calls stopped ([U227](decisions.md#u227), [limits](summarizer-runs.md#limits-setup-errors-and-notices)). The circuit breaker uses fixed values ([breaker](summarizer-runs.md#limits-setup-errors-and-notices)). A pause is an empty or absent `summarizer.backends`. See [turn retention](summarizer-runs.md#turn-retention) for the startup value used to age turns.

[Summarizer backends](summarizer-backends.md) defines the ordered list, cross-vendor consent, models, effort, executable paths and timeouts. [Summarizer runs](summarizer-runs.md) defines scheduling, retries and limits. [Doctor](distribution.md#doctor) uses the warning thresholds without changing stored data.
