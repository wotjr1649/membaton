# 0026 Handoff diagnostics: Status

- State: open on 2026-12-20 under [U231](../../specs/decisions.md#u231); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- Before opening, the owner chose the hindsight ideas to adopt (freshness with injection diagnostics, and the living handoff document for 0027), the harness changes, and this change before the redesign.
- The owner chose to include the recent turns at a switch here and approved removing the empty 0017 temporary folders.
- P0: the owner approved the plan.
- P0: independent [U15](../../specs/decisions.md#u15) spec audit PASS on the second round, its three minor notes applied (the first round asked for a live window constant, the U122/U125 amendment in U231, defined eligible turns, block placement and resend, closed outcome codes only where a checkpoint was due, bounded reads, wider harness refusals, an exit for unexplained causes and owner escalation of an intended miss).
- P0: the owner asked for an adversarial review before implementation; round 1 REVISE (functional credential-scrub check instead of the version, nothing surviving between repetitions, the summarizer's own source judgment for recent turns, turn worktree scope, past-excerpt labels and head-and-tail cuts, a complete code table, proven read bounds, acceptance tests, an honest diagnosis exit); the spec was revised.
- P0: adversarial round 2 REVISE (session-boundary isolation, a canary that tells the full scrub from the earlier one on every prompt, eager source judgment with best-effort recent turns, lower-bound counts, two code-table gaps); revised.
- P0: adversarial round 3 REVISE, 4/5 (keep the resumed B's own data at `now`'s boundary, eligibility evidence in memory only and dropped at restart, a functional preflight proving a failed probe blocks the prompt); revised.
- P0: adversarial round 4 REVISE, 4/5 (a judgment after a restart must itself cover the source from its allowed start boundary through the turn's close); revised.
- P0: adversarial round 5 ACCEPT, 4/5. Because the text changed after the audit PASS, the auditor re-audited: round 3 HOLD (a preflight outside MemBaton's hooks, a silent probe reporting to a file and blocking on failure, source re-judgment after Stop and at the 30-second check as a stated Lineage scan change, the Bash-tool scrub basis in evidence, the content rule limited to keep boundaries); revised.
- P0: audit round 4 PASS on the final text.
- P0: adversarial round 6 REVISE (a failed-probe preflight writes no report, so it is judged by the host's blocked result, while a work prompt still needs its report); revised.
- P0: adversarial round 7 ACCEPT; audit round 5 PASS with one minor wording note, applied (a work-prompt probe exits successfully only after writing its report).
- Next: P1, the harness, housekeeping and the read-bounds feasibility proof.
