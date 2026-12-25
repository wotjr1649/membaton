# 0048 Two costs in the daemon: Plan

Follow [process](../../specs/process.md). One Cargo command at a time under `tether`; evidence in ignored `artifacts/0048/`.

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Intent, spec, plan; opened after 0047 is closed, with 0.21.0 released and installed ([U272](../../specs/decisions.md#u272)) | Independent [U15](../../specs/decisions.md#u15) audit PASS recorded in [status](status.md) before any product code |
| P1 | Spec 1 and 2 with their contracts | Tests seen failing first; affected tests |
| P2 | Spec 3 with its contracts | The same; `p5_capacity` three times before and after |
| P3 | Spec 5.6 and 5.7, all tests, Clippy, one review of the whole change | ACCEPT and the mark of 5.6; pushed and closed. Spec 5.8 follows an approved release; a missed mark is reported to the owner |
