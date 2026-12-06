# 0002 Summarizer fallback: Specification

- Status: draft for audit cycle 1; not approved.
- Relies on [summarizer-backends.md](../../specs/summarizer-backends.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [settings.md](../../specs/settings.md), [storage.md](../../specs/storage.md), [cli.md](../../specs/cli.md) and decisions U27, U30 and U32 to U37. This file states only what changes; at closing each section replaces the named text of those files, and everything not named stays as it is.

## 1. Settings

| Key | Default | Replaces |
| --- | --- | --- |
| `summarizer.backends` | `[]` (no summarizer) | `summarizer.backend` |
| `summarizer.cross_vendor` | `false` | (new) |
| `summarizer.<backend>.model` for `codex`, `claude`, `anthropic`, `openai` | `gpt-6-luna`, `haiku`, `claude-haiku-5-5`, `gpt-6-luna` | `summarizer.model` |
| `summarizer.anthropic.effort`, `summarizer.openai.effort` | `low` (or `none`) | `summarizer.effort` |

- None of these keys has an environment variable, and the daemon re-reads them as it re-reads the other `summarizer.*` keys.
- `summarizer.backends` is an ordered list of distinct backend names. `[]` means what `none` meant: Stop sets no pending and the scheduler moves offsets ([summarizer-runs.md](../../specs/summarizer-runs.md), Session state).
- Vendors: `codex` and `openai` are OpenAI's; `claude` and `anthropic` are Anthropic's.
- The list is invalid when it is not an array of strings, names something other than the four backends, names one twice, or names backends of both vendors while `summarizer.cross_vendor` is not `true`. Unlike other keys, an invalid list does not behave as its default: it is the list error of section 3. A wrong value of the other keys of this table behaves as its default ([settings.md](../../specs/settings.md)), so a wrong `cross_vendor` makes a two-vendor list invalid.
- The plan backends always run at effort `low` (neither CLI offers less), so the rule that `none` with a plan backend is a settings error goes away. The codex catalog entry ([summarizer-backends.md](../../specs/summarizer-backends.md), Catalog) and `summary_catalog_src` use `summarizer.codex.model`.
- `summarizer.backend`, `summarizer.model` and `summarizer.effort` are removed without an alias (U37); a file that still holds them gets the unknown-key warning, and the no-backend notice names the new key.

## 2. Runs over the list

- A listed backend is available when it has no stop and no pause whose time is still ahead (section 3).
- A due run assembles its input once, as today, and calls the first available backend in list order. Its result is handled as in [summarizer-runs.md](../../specs/summarizer-runs.md) (What a run changes), except:
  - A setup error of that backend, including its checks before the call (a missing executable or key, a login link check, the catalog) and an input fault whose fixed sample fails, stops that backend, and the same run calls the next available backend with the same input.
  - A usage limit pauses that backend (section 3), and the same run calls the next available backend.
  - A transient failure does not move to another backend ([U32](../../specs/decisions.md)); the session's `fails` and `retry_ms` change as today.
  - The fixed sample of an input fault or unusable answer goes to the backend that had it.
  - A Claude login link replaced by a run stops `claude` after that run's own outcome is applied, as today.
- Before each call after the first, the run checks the daily cap; if it is reached, the run ends with the session pending and the cap notice applies. The fixed sample is still sent when the cap is reached, as today. Every call writes its own `summary_log` row with its backend and counts toward the cap as today.
- When no listed backend is left available, the run ends like a setup error row: offset, pending and `fails` unchanged.
- A pending session is due only while the list is valid and not empty, at least one listed backend is available and the cap is not reached; this replaces the rule that no session is due during a stop or a pause.
- Each run starts again at the head of the list, so a backend is used again as soon as its pause ends or its stop is lifted.

## 3. Stops, pauses and the list error

- A setup error stops one backend: `meta` keeps `summary_stop_cause_<backend>` and `summary_stop_ms_<backend>`. A usage limit pauses one backend until `summary_limit_until_<backend>`, with the time rules of [summarizer-runs.md](../../specs/summarizer-runs.md) (Limits) applied per backend. Both survive a restart.
- A change of `settings.json` or `.env` (by modification time) lifts every stop and pause; a successful `summarizer test` of a backend lifts that backend's stop and pause; a test that meets a usage limit sets that backend's pause. A stop or pause of a backend that is no longer listed has no effect and is lifted the same way.
- The list error is not stored: it holds while the settings read shows an invalid list, and it stops all runs. Pending sessions keep their state, as in a stop.
- At start the daemon deletes the 0001 keys `summary_stop_cause`, `summary_stop_ms`, `summary_limit_until`, `summary_limit_backend`, `summary_notice_setup_error_<host>` and `summary_notice_limit_<host>`; nothing was released, so they are not converted (U37).

## 4. Notices

These replace the setup-error, usage-limit and no-backend texts of [summarizer-runs.md](../../specs/summarizer-runs.md) (Limits, setup errors and notices); the cap notice stays. `<b>` and `<c>` are backend names; `<rest>` is "Summaries continue with <c>." when listed backend `<c>` is available (the first one in list order), otherwise "No other backend is available, so summaries wait."

- No backend, once per host: "MemBaton writes no checkpoints by itself: no summarizer is set. Set `summarizer.backends` in `~/.membaton/settings.json` (`membaton summarizer detect` suggests a value), then run `membaton summarizer test`."
- List error, once per host for each modification time of `settings.json`: "MemBaton's summarizer is stopped: `summarizer.backends` in settings.json <reason>." The reason is one of the fixed texts "is not a list of backend names", "names an unknown backend", "names a backend twice" and "names backends of both vendors; set `summarizer.cross_vendor` to true to allow that"; no value from the file is printed.
- Backend stopped, once per host for each stop of that backend, then at most once per UTC day while it lasts: "MemBaton's summarizer backend <b> is stopped: <cause>. Run `membaton summarizer test --backend <b>`. <rest>" The causes are the fixed texts of today.
- Usage limit, once per host for each pause of that backend: "MemBaton's summarizer reached the <b> usage limit; <b> is used again after <HH:MM> UTC. <rest>" The time is written `<YYYY-MM-DD HH:MM>` when it is not on the current UTC day.
- Vendor, once per host for each fallback episode: "MemBaton's summarizer is using <c>, an <OpenAI|Anthropic> backend, because the listed <Anthropic|OpenAI> backends are unavailable; transcript excerpts now go to <OpenAI|Anthropic>." An episode starts with the first call to a backend whose vendor differs from that of the list's first entry (`meta` `summary_vendor_since`, the call time) and ends with the next call to a backend of the first entry's vendor (the key is deleted).
- Stops, pauses and notices of a backend that is not listed are not shown.
- `meta` keys for what was shown: `summary_notice_<none|list|cap|vendor>_<host>` and `summary_notice_<stop|limit>_<backend>_<host>`.

## 5. `membaton summarizer test`

- Without options it tests each listed backend in list order; `--backend <b>` tests only `<b>`, listed or not, so a backend can be tried before it is listed. With no list (or an invalid one) and no `--backend`, it prints the problem and exits 1 without contacting the daemon.
- For each tested backend it does what the single-backend test does today (fills an unset executable path, makes the login link, the elevated-terminal rule, one fixed sample through `/admin/summarizer/test`, which now names the backend) and prints that backend's result. The exit code is 0 only when every tested backend succeeded.
- The test call counts toward the cap and runs while the cap is reached or the backend is stopped or paused, as today.

## 6. `membaton summarizer detect`

- Reports, changes nothing: it writes no file, setting, `meta` row or link, starts no process (no backend executable, no `curl`) and needs no daemon. In the user's Claude and Codex homes it only asks whether a file exists, without opening it, as the login link checks do (U37). From MemBaton's own home it reads `settings.json` and the key names in `.env`; values are never printed or kept.
- For each backend it prints:
  - `codex`: the executable (`summarizer.codex_path`, or the `summarizer test` lookup on `PATH`); whether `auth.json` exists in the user's Codex home (`CODEX_HOME` of this terminal, otherwise `%USERPROFILE%\.codex`), and without it that the backend would run in the user's Codex home if Codex is logged in another way; the state of MemBaton's `auth.json` link (a link to that file, missing, or something else).
  - `claude`: the executable; whether `.env` names `CLAUDE_CODE_OAUTH_TOKEN`; whether `.credentials.json` exists in the user's Claude folder (`CLAUDE_CONFIG_DIR` of this terminal, otherwise `%USERPROFILE%\.claude`); the state of MemBaton's `.credentials.json` link.
  - `anthropic`, `openai`: whether `.env` names its key.
  - Whether this terminal can create symbolic links: elevated, or Developer Mode on (the registry value `AllowDevelopmentWithoutDevLicense` under `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock`, read only).
  - The current `summarizer.backends` and, when invalid, the list-error reason.
- A backend is ready when `codex` has an executable, `claude` has an executable and a token or a `.credentials.json`, and an API backend has its key; detect cannot see a Codex login held outside `auth.json`, so it says that the test confirms it. It then suggests, for each vendor with a ready backend, a list of its ready backends with the plan backend first (`["claude", "anthropic"]`, `["codex", "openai"]`, cut to the ready ones), and, when both vendors have one, notes that a combined list also needs `summarizer.cross_vendor`; it ends with "then run `membaton summarizer test`". Exit code 0.

## 7. Design choices

- Consent is checked when the list is read (chosen), not when a run would fall back: a two-vendor list without consent fails at once with a notice, instead of a listed backend that is silently never used.
- The fallback happens within the same run (chosen), not at the next scheduler check: the input is already assembled and the checkpoint is not delayed; the cost is that one run can make several calls, each counted by the cap.
- Per-backend keys (chosen), not a list of objects: they fit the dotted settings paths and the per-key validation of [settings.md](../../specs/settings.md).
- A transient failure stays on its backend ([U32](../../specs/decisions.md)): a short outage would otherwise send content to another backend, possibly of the other vendor.

## 8. Proof this change needs

0001 evidence is reference only. 0002 records, in its private evidence: S1e-1b (a run through the `.credentials.json` link at least 8 hours after a login, with no other session using the stored login: whether a refresh happened, whether the link stayed a link and whether the user's file was written through it); a real fallback run (section 2) and its vendor notice; and `summarizer detect` on this PC.
