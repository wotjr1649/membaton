# 0014 Fixes: Status

- State: released; measurement pending.
- Scope: [intent.md](intent.md), [spec.md](spec.md), [plan.md](plan.md) (U89, U90, with U85, U87 and U88).
- Inputs: the pre-0014 audits, root-cause notes, compaction spike and reproductions (private, `artifacts/0014-pre/`); the handoff evaluation baseline (private, `artifacts/eval/`).
- P0 decisions recorded as U90: drafted defaults confirmed, except that a summarizer answer still in a third language after one corrective call has only its offending items left out; the stale scope boundary, `settings.json` write races and empty `.env` keys joined the scope; the VS Code-bundled Codex shape is verified with fixtures only; the version is chosen at release.
- Spec audit 1 (Codex): HOLD, 6 major and 6 minor (private `artifacts/0014-fixes/audit-1.md`); all folded into spec.md and plan.md with the user's rulings within U90 (spec 12): schema 6 for `abandoned`, only git's "not a git repository" answer reaches the marker, a dropped goal stays empty, the language unit is one memory.
- Spec audit 2 (Codex): HOLD, 3 major and 2 minor (private `artifacts/0014-fixes/audit-2.md`); folded in with the user's rulings within U90: the exact digest form; the Unicode Script property table as the canonical language rule, the evaluation moved to it at P10; a final-outcome row per run, with `language` rows no rule keys off.
- Spec audit 3 (Codex): no major; minor 18 (no backend fallback after a failed corrective call) corrected and its diff checked: PASS (private `artifacts/0014-fixes/audit-3.md`).
- Built P1-P7 (scope, event_id and schema 6, resume path and unfinished tail, legacy Codex shape and abandoned, subagent hooks, memory language, settings lock and empty .env); each step Codex-reviewed, findings fixed, whole-change review ACCEPT (upgrade from the released database checked). Full tests, clippy, load tests; breakaway, c8 both hosts and the compaction spike PASS. Evidence private (`artifacts/0014-fixes/`).
- Released (the release build's test run caught a CI-only git config case in one test; fixed in the test). 
- Next action: the user's update and doctor read; the evaluation rerun (P10, with the shared Script table and B's home redirected); measure and close (P11).
