# 0001 MemBaton PoC: Review

- Status: cycle 4 ended with HOLD on revision 8 (pass 1 REVISE, pass 2 HOLD). No product code until a later revision records PASS; a new cycle needs the user's authorization.
- Earlier records: cycles 1-3 (revisions 1-6), with their briefs and diffs, are kept in Korean in commit `04625f3b2891` (`git show 04625f3b2891:docs/changes/0001-membaton-poc/review.md`).

## Cycles 1-3

An adversarial review and five audits by independent read-only reviewers. Blockers fell from 4 to 0 by revision 4. Revision 6 ended cycle 3 with HOLD: no blockers, one major and seven minor findings, listed below.

## Cycle 4

- Authorized by the user, together with decisions U7-U11 in [intent.md](intent.md). The design records were rewritten in English and reorganized: research.md and m0-spike.md became [evidence.md](evidence.md) and the Rationale section of intent.md; audit IDs, revision history and version numbers left the contract; product output became English.
- Revision 7 is that rewrite plus fixes for the revision-6 findings. Translation brief: [briefs/rewrite-rev7.md](briefs/rewrite-rev7.md).

### Revision-6 findings and their fixes

| ID | Severity | Problem | Evidence | Fix in revision 7 |
| --- | --- | --- | --- | --- |
| E1-01 | major (before M1 clock code) | While a jump is pending, `hw` is frozen, so `(w - hw) - jump_offset_ms` grows with elapsed time. "Re-record when it changes by more than 1 hour" and "accept after 1 hour" fire at the same moment. Re-recording first never accepts under continuous use (a -2-day jump freezes time); accepting first accepts a second jump at once | proven (Python model) | spec §6 clock rule (jump state recorded with `jump_last_w_ms`, order of checks, a gap of more than a day restarts the window) and §5 meta keys; plan M1 clock row |
| E1-02 | minor (before M5) | M5 expiry canary: after `membaton prune` accepts a jump, one 25-hour shift is a new forward jump, so the 24-hour deletion hold starts again | proven | plan M5 expiry canary (offset advanced in steps of at most 12 hours) |
| E1-03 | minor (before M1) | Copying the transitive closure collides with the `memory_source` primary key `(memory_id, source_id)` when sources overlap (`[D, C1]` with C1 sourced from D), so the write is rejected | proven (SQLite) | spec §6 sources (`INSERT OR IGNORE`); plan M1 lifetime 2 row |
| E1-04 | minor (before M5) | Random 24-character base64url or base62 tokens are masked only about 65% of the time, yet the plan requires 24-character tokens to be masked (99% at 32, about 100% at 43 or more) | proven (3,000 samples each) | spec §12 known limitation; plan M1 redaction row (43- and 44-character criterion, shorter tokens measured) |
| E1-05 | minor | Before a forward jump is accepted, a user-trust head can look expired, so an agent write could supersede it without the `trust='user'` rejection | unverified (reading) | spec §6 write step 2 (head expiry judged against `hw` while a forward jump is pending); plan M1 clock row |
| E2-01 | minor (before M4) | The pwsh form does not handle Unicode single quotes (U+2018-U+201B, as in O’Brien); the cmd form without `/s` fails for paths with `&`, `(`, `;` or `,`. The Codex `commandWindows` string has the same gap | proven (local shells) | spec §3 exe forms (pwsh doubles U+2018 to U+201B too; cmd refusal list) and Codex `commandWindows`; plan M4 |
| E2-02 | minor (before M2) | When the `LockFileEx` range covers the bytes holding the pid, other handles cannot read the pid that doctor and `ensure` must report | proven (ctypes) | spec §1 single instance (lock on one byte at offset 4096, pid at offset 0) |
| E2-03 | minor | Section 10 says a daemon started by `ensure` does not receive "this variable", which contradicts passing `MEMBATON_TEST_HOME` as `--home`; the spec does not say which executable `ensure` starts | text comparison | spec §1 `ensure` starts `current_exe`; spec §10 (release builds reject `--home`; the minimal-environment sentence names only the other two variables) |

### Pass 1 (revision 7): REVISE

Four reviewers: P1 (spec §1-7 against revision 6), P2 (spec §8-14 and plan), P3 (intent, evidence, AGENTS.md, README), F1 (the fixes, with a clock model, shells and LockFileEx). Brief: [briefs/audit-rev7.md](briefs/audit-rev7.md). One major and 22 minor findings, merged below where they overlap. The clock fix (E1-01), the M5 canary, the lock layout, the shell forms and the `--home` text were confirmed sound; no requirement was found missing apart from the rows below.

| ID | Severity | Problem | Fix in revision 8 |
| --- | --- | --- | --- |
| P3-01 | major | AGENTS.md and plan M0b told Codex test runs to pass `features.hooks=false` and add test hooks, but that flag turns off test hooks too (carried over from revision 6) | AGENTS.md, plan M0b and Commands: the flag only for runs without hooks; runs that need hooks are user-run scripts; intent Open judgments: the user decides how such runs keep their own hooks out |
| P1-02, F1-03, F1-05 | minor | The forward-jump `hw` rule covered only head expiry, left tombstones on `:now`, and did not say which write steps it applies to | spec §6 write step 2: only the user-trust and tombstone rejection checks use `hw`; the revision comparison and steps 5 and 7 use `:now` |
| P1-03, F1-04 | minor | `INSERT OR IGNORE` also hides NOT NULL and CHECK failures, and the insert order decides which title survives | spec §6 sources: direct sources first, then copies, with `ON CONFLICT(memory_id, source_id) DO NOTHING` |
| F1-01 | minor | A shorter pid written over a longer one leaves stale digits (proven) | spec §1: truncate the file to the pid length; trust the pid only while the lock test fails |
| F1-02 | minor | `=` breaks the cmd form without `/s` (proven) | spec §3: `=` added to the refusal list |
| F1-06 | minor | A machine off for more than a day before every session never physically deletes (unchanged from revision 6) | spec §6 clock: documented |
| P1-01 | minor | spec §7 cites the 7,686 claude-mem summaries, but their lengths were no longer recorded | evidence.md: claude-mem measurement basis with the length table; spec and intent link to it |
| P3-05 | minor | The other-tools survey, the claude-mem measurements and the claude-mem LLM findings lost what they were observed with | evidence.md: new section with "Observed with" lines; intent links to it |
| P2-01 | minor | Q10 lost the note that port 47821 was an earlier fixed-port check | plan Q10: note restored |
| P2-02 | minor | The redaction row dropped the 40-character base64 case | plan M1 redaction row: 40 and 44 (base64), 43 (base64url, base62) at 99%; spec §12 gives the base64 rate |
| P2-03 | minor | The M4 path cases did not cover the spec §3 lists | plan M4: U+2018 to U+201B and the cmd refusal list |
| P2-04 | minor | "reconfirmation" in the plan versus "reverify" in the spec | plan: "reverification" |
| P2-05 | minor | The plan status line lost "unrelated to devflow's execution modes" | plan status line: restored |
| P2-06 | minor | The `[expiring]` preface lost "decide whether" | spec §8: "decide whether to move" |
| P3-02 | minor | intent said M0 observed session identification for both hosts; Claude is still pending | intent Rationale: Claude pending (Q8, M0b B1) |
| P3-03 | minor | The English-only rule would make agents translate Korean test, search and redaction data | AGENTS.md: exception for that data; plan: the host check gets English messages |
| P3-04 | minor | README dropped `CLAUDE.local.md`, and the AGENTS.md version requirement was recorded nowhere | README: `CLAUDE.local.md`; evidence.md Claude documentation: the fact with its version |
| P3-06 | minor | evidence.md header had two bullets on one line | line break |
| P3-07 | minor | The AGENTS.md version bullet named some files only and did not allow MCP protocol dates | AGENTS.md: "only in evidence.md" and the protocol-date exception |
| P3-08 | minor | README said `eval/` arrives in M1 (plan: M5); evidence.md still said the hook shell was to be confirmed | README and evidence.md corrected |

### Pass 2 (revision 8): HOLD

Two reviewers: Q1 (spec and plan, with a clock and write-check model, SQLite and LockFileEx proofs) and Q2 (intent, evidence, AGENTS.md, README). Brief: [briefs/audit-rev8.md](briefs/audit-rev8.md), changes: [briefs/rev7-to-rev8.diff](briefs/rev7-to-rev8.diff). Every pass-1 finding is fixed except P3-01, which is partial because of Q1-02. No blockers or majors remain; three minor defects are confirmed, so the cycle ends with HOLD.

| ID | Severity | Problem | Smallest correction |
| --- | --- | --- | --- |
| Q1-01 | minor (before M1 clock code) | In the first hour after a real long gap, the `hw` rule rejects agent writes for a user-trust head or tombstone that really expired, and the agent cannot see why (the head is hidden). If sessions shorter than an hour keep starting more than a day apart, this lasts indefinitely (proven, model) | State that this is accepted and that `membaton prune` ends it at once; add plan clock cases for a tombstoned topic and for a write to an expired head after a real gap |
| Q1-02 | minor | spec §14 still says test Codex runs use `-c features.hooks=false`, without the "runs that need no hooks" limit used elsewhere | Reword to "Codex test runs that need no hooks" |
| Q1-03 | minor (before M2) | A pid reader whose request overlaps byte 4096 (an 8 KiB buffer) fails while the daemon holds the lock, although the file is 2 bytes long (proven, ctypes) | Add "readers request fewer than 4,096 bytes" |

Not counted as defects:
- Q2-01: AGENTS.md says Codex checks that need hooks go into user-run scripts but not that such scripts wait for the user's Open-judgments decision on keeping the user's hooks out.
- Q2-02: the evidence.md AGENTS.md fact omits that `.claude/CLAUDE.md` also counts and that `~/.claude/CLAUDE.md` does not; README is correct for this repository.
