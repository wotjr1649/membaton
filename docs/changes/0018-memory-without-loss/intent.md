# 0018 Memory without loss

## Why now

[U93](../../specs/decisions.md#u93) puts this change between 0017 P1 and the rest of 0017. [U103](../../specs/decisions.md#u103) and [U104](../../specs/decisions.md#u104) set the outcome. Evidence and comparisons are private in `artifacts/0017/limits-*.md` and `storage-limits-*.md`.

A busy day across several repositories can defer every summary on a machine. When work resumes, slicing the middle out of an accumulated transcript and marking the whole window consumed loses work. Eight transient failures can also clear the pending mark. An open turn can run for hours before its first Stop. Count limits can evict a branch's last checkpoint early or reject a new decision even while disk space is available. Removing the limits alone would leave unbounded reads on the hook path and uncontrolled retries during outages.

## Outcome

- A count can defer an automatic call. It cannot silently discard queued input. Send eligible session content in order, retain pending work across restarts, bound retries and surface waits in active sessions and doctor.
- Keep a user's explicit daily pause or numeric limit. With no setting, calls have no daily ceiling. Provider waits, backend outages and session loops have independent controls. Existing backend selection, consent and redaction still apply.
- By default, time and explicit state changes govern retention. Keep finite storage limits available and protect the newest checkpoint on each branch under an explicit cap. Give capacity warnings and preserve selection, scope and latency at the warning sizes.
- Ship the completed fixes of [0017 P1](../0017-memory-retention/plan.md) without enabling unfinished policies.

## Boundaries

This protects the processing position while the host retains the source. It cannot recover a deleted transcript, guarantee what a model retains, or protect against disk failure. No transcript spool, raw provider response archive, new vendor, automatic purchase or change to an installed settings file. Standing decisions, notices about expiry and handoffs, drift, and backup cleanup stay in 0017. Validation and per-item provenance follow that change.
