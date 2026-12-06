# 0002 Summarizer fallback: Specification

- Status: revision 2 (U38: sections 9 and 10) for audit cycle 2; revision 1 was approved at 2a80a08.
- Relies on [summarizer-backends.md](../../specs/summarizer-backends.md), [summarizer-runs.md](../../specs/summarizer-runs.md), [settings.md](../../specs/settings.md), [storage.md](../../specs/storage.md), [cli.md](../../specs/cli.md) and decisions U27, U30 and U32 to U37. This file states only what changes; each section names the text it replaces at closing, and everything not named stays as it is.

## 1. Settings

Replaces: in summarizer-backends.md "`summarizer.backend` picks one", `summarizer.model` in codex step 6, the catalog and the claude `--model`, and the `summarizer.effort` bullet; in summarizer-runs.md (Session state) "While `summarizer.backend` is `none`"; in settings.md the rows of the replaced keys, and for `summarizer.backends` the rule that a broken file makes a key behave as its default.

| Key | Default | Replaces |
| --- | --- | --- |
| `summarizer.backends` | `[]` (no summarizer) | `summarizer.backend` |
| `summarizer.cross_vendor` | `false` | (new) |
| `summarizer.<backend>.model` for `codex`, `claude`, `anthropic`, `openai` | `gpt-6-luna`, `haiku`, `claude-haiku-5-5`, `gpt-6-luna` | `summarizer.model` |
| `summarizer.anthropic.effort`, `summarizer.openai.effort` | `low` (or `none`) | `summarizer.effort` |

- None of these keys has an environment variable, and the daemon re-reads them as it re-reads the other `summarizer.*` keys.
- `summarizer.backends` is an ordered list of distinct backend names. `[]`, also when `settings.json` does not exist, means what `none` meant: Stop sets no pending and the scheduler moves offsets ([summarizer-runs.md](../../specs/summarizer-runs.md), Session state).
- Vendors: `codex` and `openai` are OpenAI's; `claude` and `anthropic` are Anthropic's.
- The list error holds when `settings.json` exists but cannot be read or parsed, or its top level is not an object, or the list is not an array of strings, names something other than the four backends, names one twice, or names backends of both vendors while `summarizer.cross_vendor` is not `true`. Unlike other keys, the list then does not behave as its default `[]`; section 3 says what happens. As for any wrong value, prune stops and doctor reports it ([settings.md](../../specs/settings.md)). A wrong value of the other keys of this table behaves as its default, so a wrong `cross_vendor` makes a two-vendor list invalid.
- The plan backends always run at effort `low` (neither CLI offers less), so the rule that `none` with a plan backend is a settings error goes away. The codex catalog entry and `summary_catalog_src` use `summarizer.codex.model`; each `summary_log` row names the model of its backend.
- `summarizer.backend`, `summarizer.model` and `summarizer.effort` are removed without an alias (U37); a file that still holds them gets the unknown-key warning, and the no-backend notice names the new key.

## 2. Runs over the list

Replaces: in summarizer-runs.md the rule that no session is due during a stop or a pause; in summarizer-backends.md the times at which the `summarizer.*` keys are re-read.

- A listed backend is available when it has no stop and no pause whose time is still ahead (section 3).
- A due run assembles its input once, as today, and calls the first available backend in list order. Its result is handled as in [summarizer-runs.md](../../specs/summarizer-runs.md) (What a run changes), except:
  - A setup error of that backend, including its checks before the call (a missing executable or key, a login link check, the catalog) and an input fault whose fixed sample fails, stops that backend, and the same run calls the next available backend with the same input.
  - A usage limit pauses that backend (section 3), and the same run calls the next available backend.
  - A transient failure does not move to another backend ([U32](../../specs/decisions.md)); the session's `fails` and `retry_ms` change as today.
  - The fixed sample of an input fault or unusable answer goes to the backend that had it.
  - A Claude login link replaced by a run stops `claude` after that run's own outcome is applied, as today.
- Before each call after the first, the run checks the daily cap; if it is reached, the run ends with the session pending and the cap notice applies. The fixed sample is still sent when the cap is reached, as today. Every call writes its own `summary_log` row with its backend and counts toward the cap as today.
- Before each run and before each call after the first, the daemon re-reads the `summarizer.*` keys when `settings.json` changed, as the scheduler does before a check. A run whose settings changed after it started ends before its next call, with offset, pending and `fails` unchanged; the calls it already made keep their rows and the stops or pauses they set, and only the ending writes no row. The next run uses the new settings. While the list error holds, the daemon re-reads `settings.json` at each check even when its modification time is unchanged, so a read that failed once is retried. So a withdrawn consent or a removed backend takes effect at the next call.
- When no listed backend is left available, the run ends like a setup error row: offset, pending and `fails` unchanged.
- A pending session is due only while the list is valid and not empty, at least one listed backend is available and the cap is not reached.
- Each run starts again at the head of the list, so a backend is used again as soon as its pause ends or its stop is lifted.

## 3. Stops, pauses and the list error

Replaces: in summarizer-runs.md (Limits) "It stops all runs" and the lifting of a setup error, and "pauses all runs" with the lifting and continuation of a pause; in summarizer-backends.md "runs stop with the setup error" of the codex and claude link checks, which now stop that backend; in storage.md the `meta` comment's stop, pause and notice keys.

- A setup error stops one backend: `meta` keeps `summary_stop_cause_<backend>` and `summary_stop_ms_<backend>`. A usage limit pauses one backend until `summary_limit_until_<backend>`, with the time rules of [summarizer-runs.md](../../specs/summarizer-runs.md) (Limits) applied per backend. A pause starts at that backend's newest `limited` row; a later limit of the same backend continues it with a new time, a call of that backend that reaches it without a limit ends it, and a call to another backend neither continues nor ends it. Both survive a restart.
- A change of `settings.json` or `.env` (by modification time, newer than `summary_stop_ms_<backend>` or the pause's start) lifts that stop or pause, so an edit lifts all of them. `summarizer test` writing an unset executable path is such a change too; this is accepted, as a test is the user's request to retry. A successful `summarizer test` of a backend lifts that backend's stop and pause; a test that meets a usage limit sets that backend's pause. A stop or pause of a backend that is not listed has no effect, is not shown, and is lifted the same way.
- The list error is not stored and writes no row: it holds while the settings read shows it, a test does not lift it, and it stops all runs. Stop still sets pending and pending sessions keep their state, as in a stop. This is how U33's "an invalid list is a setup error rather than `none`" is met (U37).
- At start the daemon deletes the 0001 keys `summary_stop_cause`, `summary_stop_ms`, `summary_limit_until`, `summary_limit_backend`, `summary_notice_setup_error_<host>`, `summary_notice_limit_<host>` and `summary_notice_none_<host>` (so a host that saw the 0001 no-backend notice sees the new text); nothing was released, so they are not converted (U37). A stop or pause they held is dropped; the checks before each call find a missing key or link again, at the cost of at most two calls per backend.

## 4. Notices

Replaces: the no-backend, setup-error and usage-limit texts of [summarizer-runs.md](../../specs/summarizer-runs.md) (Limits, setup errors and notices) and the last sentence of the cap text. `<b>` and `<c>` are backend names; `<rest>` is "Summaries continue with <c>." when listed backend `<c>` is available (the first one in list order), otherwise "No other backend is available, so summaries wait."

- No backend, once per host: "MemBaton writes no checkpoints by itself: no summarizer is set. Set `summarizer.backends` in `~/.membaton/settings.json` (`membaton summarizer detect` suggests a value), then run `membaton summarizer test`."
- List error, once per host for each modification time of `settings.json`: "MemBaton's summarizer is stopped: <reason>." The reason is one of the fixed texts "settings.json cannot be read as a JSON object", "`summarizer.backends` is not a list of backend names", "`summarizer.backends` names an unknown backend", "`summarizer.backends` names a backend twice" and "`summarizer.backends` names backends of both vendors; set `summarizer.cross_vendor` to true to allow that"; no value from the file is printed.
- Backend stopped, once per host for each stop of that backend, then at most once per UTC day while it lasts: "MemBaton's summarizer backend <b> is stopped: <cause>. Run `membaton summarizer test --backend <b>`. <rest>" The causes are the fixed texts of today.
- Usage limit, once per host for each pause of that backend: "MemBaton's summarizer reached the <b> usage limit; <b> is used again after <HH:MM> UTC. <rest>" The time is written `<YYYY-MM-DD HH:MM>` when it is not on the current UTC day.
- Cap: its last sentence becomes "Change `summarizer.daily_calls` in `~/.membaton/settings.json`." (there is no `config` command).
- Vendor, once per host for each episode, also after the episode ended: "MemBaton's summarizer sent transcript excerpts to <OpenAI|Anthropic> through <c>, because the <Anthropic|OpenAI> backends listed before it were stopped or paused." Only run calls that reached a backend (a process started or a request sent, as the cap counts) count; `summarizer test` calls and fixed samples do not. An episode starts, while `summary_vendor_open` is absent, with such a call to a backend whose vendor differs from that of the list's first entry (`meta` `summary_vendor_since`, the call time, `summary_vendor_backend` and `summary_vendor_open`) and ends with a run call to a backend of the first entry's vendor whose outcome is `written`, `skip` or `rejected` (`summary_vendor_open` is deleted; the other two keys stay until the next episode replaces them). When the list no longer names both vendors, only `summary_vendor_open` is deleted, so an episode not yet shown is still shown.
- Stops, pauses and notices of a backend that is not listed are not shown.
- `meta` keys for what was shown: `summary_notice_<none|list|cap|vendor>_<host>` and `summary_notice_<stop|limit>_<backend>_<host>`.

## 5. `membaton summarizer test`

Replaces: the single-backend test in the `summarizer.codex_path` bullet of summarizer-backends.md, and the elevated-CLI rule of the codex and claude login bullets, where they differ.

- Without options it tests each listed backend in list order; `--backend <b>` tests only `<b>`, listed or not, so a backend can be tried before it is listed. With no list (or the list error) and no `--backend`, it prints the problem and exits 1 without contacting the daemon.
- For each tested backend it does what the single-backend test does today (fills an unset executable path, makes the login link, one fixed sample through `/admin/summarizer/test`, which now names the backend) and prints that backend's result. The exit code is 0 only when every tested backend succeeded.
- From an elevated terminal it makes the links of every tested plan backend, contacts no daemon, calls no backend, asks for a rerun from a normal terminal and exits 0 when every link was made, otherwise 1.
- The test call counts toward the cap and runs while the cap is reached or the backend is stopped or paused, as today.

## 6. `membaton summarizer detect`

Replaces: the command list of cli.md gains `summarizer detect` and `summarizer test [--backend <b>]`.

- Reports, changes nothing: it writes no file, setting, `meta` row or link, starts no process (no backend executable, no `curl`), makes no network connection and needs no daemon. In the user's Claude and Codex homes it only asks whether a file exists, without opening it, as the login link checks do (U37). From MemBaton's own home it reads `settings.json` and the key names in `.env`. `.env` values are never printed or kept; from `settings.json` it prints the executable paths and a valid list, and an invalid list only by its reason.
- For each backend it prints:
  - `codex`: the executable (`summarizer.codex_path`, or the `summarizer test` lookup on `PATH`); whether `auth.json` exists in the user's Codex home (`CODEX_HOME` of this terminal, otherwise `%USERPROFILE%\.codex`), and without it that the backend would run in the user's Codex home if Codex is logged in another way; the state of MemBaton's `auth.json` link (a link to that file, missing, or something else).
  - `claude`: the executable; whether `.env` names `CLAUDE_CODE_OAUTH_TOKEN`; whether `.credentials.json` exists in the user's Claude folder (`CLAUDE_CONFIG_DIR` of this terminal, otherwise `%USERPROFILE%\.claude`); the state of MemBaton's `.credentials.json` link.
  - `anthropic`, `openai`: whether `.env` names its key.
  - Whether this terminal can create symbolic links: elevated, or Developer Mode on (the registry value `AllowDevelopmentWithoutDevLicense` under `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock`, read only).
  - The current `summarizer.backends`, or the list-error reason.
- A backend is ready when `codex` has an executable; `claude` has an executable and either a token, or a `.credentials.json` together with MemBaton's link to it or a terminal that can make that link; an API backend has its key. Detect cannot see a Codex login held outside `auth.json`, so it says that the test confirms it. It then suggests, for each vendor with a ready backend, a list of its ready backends with the plan backend first (`["claude", "anthropic"]`, `["codex", "openai"]`, cut to the ready ones), and, when both vendors have one, notes that a combined list also needs `summarizer.cross_vendor`; it ends with "then run `membaton summarizer test`". Exit code 0.

## 7. Design choices

- Consent is checked when the list is read (chosen), not when a run would fall back: a two-vendor list without consent fails at once with a notice, instead of a listed backend that is silently never used. Consent is per vendor: `claude` and `anthropic` (or `codex` and `openai`) count as one vendor although a plan and an API account may have different data terms; listing both is the user's choice.
- The fallback happens within the same run (chosen), not at the next scheduler check: the input is already assembled and the checkpoint is not delayed. The cost: a run makes at most two calls per listed backend (the input and the fixed sample), so eight with four backends, and the day's count can pass `summarizer.daily_calls` by one fixed sample; every call has its `summary_log` row.
- Per-backend keys (chosen), not a list of objects: they fit the dotted settings paths and the per-key validation of [settings.md](../../specs/settings.md).
- A transient failure stays on its backend ([U32](../../specs/decisions.md)): a short outage would otherwise send content to another backend, possibly of the other vendor.

## 8. Proof this change needs

0001 evidence is reference only. 0002 records, in its private evidence: S1e-1b (done: the link was replaced, U38); a real fallback run (section 2) with its notices and both codex links still links afterwards; `summarizer detect` on this PC; and, when it happens, a Codex token refresh through the links (`auth.json` target modified, both links intact).

## 9. Claude login by token only (U38)

Replaces: in summarizer-backends.md the claude login steps 2 and 3, the link checks and the refresh-lock bullet of `claude`, the setup errors of a Claude login link, `summary_claude_cred`, and what `summarizer test` does for `claude`; in section 6 the claude lines of `summarizer detect`.

- The claude backend runs only with `CLAUDE_CODE_OAUTH_TOKEN` from `.env`. Without it the call is the setup error "Claude needs CLAUDE_CODE_OAUTH_TOKEN in .env: run `claude setup-token` and add the token".
- MemBaton's Claude folder holds no `.credentials.json`: before and after each claude call, and in `summarizer test`, MemBaton deletes one there without opening it, whether a symbolic link (only the link goes) or a regular file (a login Claude saved over an old link). A stale file there can take precedence over the token, and a copy of a login must not stay.
- `summarizer test` makes no Claude link, so the elevated rule of section 5 concerns `codex` only. `summary_claude_cred` is not written and is deleted at start with the keys of section 3.
- `summarizer detect` prints for `claude` the executable and whether `.env` names `CLAUDE_CODE_OAUTH_TOKEN`, adding "run `claude setup-token` and add CLAUDE_CODE_OAUTH_TOKEN to .env" without it; `claude` is ready with both. It no longer looks into the user's Claude folder.

## 10. Codex commit lock (U38)

Replaces: in summarizer-backends.md "takes its commit lock `auth.json.lock` next to the target, so both homes share one login" and the `codex` link checks, where they differ.

- Codex 0.174.0 follows the `auth.json` link and replaces the target file atomically, so the link stays; it takes its cross-process commit lock on `auth.lock` in its `CODEX_HOME`. So MemBaton's Codex home also holds `auth.lock` as a symbolic link to `auth.lock` in the folder of the `auth.json` target, made by `summarizer test` together with the `auth.json` link (same function and rules; the target need not exist, as Codex creates it through the link). MemBaton never opens either target.
- Before and after each codex run the daemon checks both links as it checks `auth.json` today; a missing or changed `auth.lock` link is the setup error "the Codex login link is missing or changed". In fallback (no `auth.json` link) Codex runs in the user's home and uses its lock there.
- `summarizer detect` also prints the state of MemBaton's `auth.lock` link.
