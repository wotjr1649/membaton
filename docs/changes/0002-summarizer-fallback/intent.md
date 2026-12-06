# 0002 Summarizer fallback: Intent

- Status: revision 2 (U38) for audit cycle 2; revision 1 was approved at 2a80a08 and built at 10ad632.
- Opened by the user on 2026-12-06 ([U37](#decisions)); successor of [0001](../0001-membaton-poc/status.md), which handed this outcome on as its former revision 18 and plan step M3s-d.

## Problem

MemBaton's summarizer uses one backend ([summarizer-backends.md](../../specs/summarizer-backends.md)). A usage limit, a credit or spend limit or a rejected login stops every checkpoint until that backend works again or the user changes the settings ([summarizer-runs.md](../../specs/summarizer-runs.md), Limits). The user has two plan logins (Claude Code, Codex) and may have API keys, so another backend could keep writing checkpoints. Picking backends today means reading the docs, and the token refresh through the Claude `.credentials.json` link of [U34](../../specs/decisions.md) has never been observed ([U35](../../specs/decisions.md)).

## Outcome

1. `summarizer.backends` is an ordered list. Each listed backend has its own stop, pause time, model and, for the API backends, effort. A run calls the first available backend; a setup error or usage limit of that backend moves the same run to the next one, a transient failure does not.
2. A list may name backends of both vendors only with the user's consent in settings, and a session-start notice says when content starts going to the other vendor.
3. An invalid list stops the summarizer with a notice instead of turning it off silently.
4. `membaton summarizer test` tests every listed backend, or one with `--backend`.
5. `membaton summarizer detect` reports what this PC offers and suggests settings, changing nothing.
6. A token refresh through the `.credentials.json` link is observed and recorded (plan check S1e-1b). It replaced the link (U38), so the claude backend logs in only by token, and MemBaton shares Codex's commit lock with the user's Codex.

## Affected users and systems

- The user's Claude and Codex homes: runs reach the logins through the links of U30 and U34, or for codex without a link run in the user's Codex home (U30 fallback), and read Codex's model cache, as today; `summarizer detect` only asks whether the login files exist.
- MemBaton's `settings.json` keys and `meta` rows, and the session-start notices.
- The backends' accounts: a fallback makes more calls; each counts toward `summarizer.daily_calls`.

## Constraints

- LLM calls only through the four backends, off until the user lists one ([U27](../../specs/decisions.md)); no OpenRouter.
- MemBaton never opens, reads or copies a credential file ([U30](../../specs/decisions.md), [U34](../../specs/decisions.md)) and never runs a backend in the user's Claude home (U38); it never edits Claude Code or Codex configuration.
- Dropped by U33 and still out of scope: a local spend budget, a Codex usage read before a call, an interactive setup wizard.
- Native Windows 11, one executable; tests and spikes follow AGENTS.md (test home, free port, `-c features.hooks=false`).

## Decisions

| ID | Decision |
| --- | --- |
| U37 | 2026-12-06. The user opened 0002 with these adjustments to the former revision 18 scope of U33: the token-refresh check S1e-1b belongs to 0002 and runs now; `summarizer detect` starts no Claude or Codex executable and opens no file in the user's homes, reading only whether files exist; the single-backend key and the global stop and pause `meta` keys are replaced by the list and per-backend state without a compatibility alias, since nothing is released; code comments citing 0001's `evidence.md` are updated. U33's "an invalid list is a setup error rather than `none`" is met by a list error that stops all runs and keeps pending content but is held by the settings read itself, not stored, and is lifted only by fixing `settings.json`. If S1e-1b shows the link replaced, U34 option C is reopened before 0002 closes |
| U38 | 2026-12-06, after S1e-1b showed Claude Code replacing the `.credentials.json` link with its own file on a token refresh and leaving the user's file unchanged (the logins split; public reports describe the same, and the installed `claude.exe` refuses symbolic links in its credential store). The claude backend logs in only with `CLAUDE_CODE_OAUTH_TOKEN` from `.env`; the link is dropped, U34 option B is withdrawn and option C is rejected (shared-home refresh races are reported publicly). Codex 0.174.0 keeps an `auth.json` link on refresh but takes its commit lock on `auth.lock` in its own home, so MemBaton's Codex home also links `auth.lock` to the user's, and the codex link is checked as before. Re-testing after a fresh login was declined: it would only pass until the next refresh |

## Acceptance criteria

- [ ] The spec's behaviour is covered by tests with fake backends: list order, fallback on setup error and usage limit, no fallback on transient failure, the cap across fallback calls, per-backend stops and pauses surviving a restart and lifted as specified, the list error, the vendor consent and notice, `summarizer test` with and without `--backend`.
- [ ] `summarizer detect` is shown by a test to write nothing, start no process and open no file in the homes it inspects.
- [ ] A real run from a normal terminal: a listed `claude` with a rejected token stops, and the same run writes the checkpoint with `codex`, with the vendor notice on the next session start.
- [x] S1e-1b run and recorded (link replaced, U38).
- [ ] U38 built: token-only claude with leftover `.credentials.json` removed from MemBaton's folder, the codex `auth.lock` link, both covered by tests.
- [ ] `summarizer detect` run by the user on this PC.
- [ ] At closing, the proven contracts are in `docs/specs/` and U37 is in `decisions.md`.

## Open questions

None blocking. S1e-1b may reopen U34 (above).
