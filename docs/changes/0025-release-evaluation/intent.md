# 0025 Release evaluation: Intent

## Problem

- The last complete cross-host handoff evaluation ([U86](../../specs/decisions.md#u86)) measured 0.8.0. Retention (0017), the turn digest (0022) and the limit changes (0023) have shipped since, and the paired study deferred by 0017 never ran, so how well 0.16.0 hands work across hosts is unmeasured.
- The evaluation harness has drifted from the product: its outcome classification still names summary outcomes the product no longer logs, so its self-check fails.
- 0016 is still paused although its last carried measurements are due.
- `scripts/release.py` leaves its downloaded release files in a temporary folder after every release.

## Outcome

- 0016 is closed with its measurements recorded.
- `release.py` removes its temporary folder itself.
- The harness matches the product and passes its self-check.
- One evaluation of 0.16.0's behavior with the owner's chosen models, against criteria declared before the run, with its results and limits reported to the owner.

## Out of scope

Product behavior changes, whatever the evaluation shows (a later change takes them up); the comparison with claude-mem ([U12](../../specs/decisions.md#u12)); a release.
