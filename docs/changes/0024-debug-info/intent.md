# 0024 Debug info: Intent

## Problem

0023 merged the integration tests into one binary ([U227](../../specs/decisions.md#u227)). Test runs got shorter, but a cold test build and a rebuild after editing a test file got longer, mostly in generating and linking full debug info for the large test crate.

## Outcome

- Debug and test builds carry line tables only: panic messages and backtraces keep file and line, a debugger shows no local variables unless the developer asks for full debug info for that session.
- Release builds do not change.
- Measured before and after: cold test build and both incremental cases are shorter, test results and run time are the same.

## Out of scope

Any other build or test change; release profile; tooling such as cargo-nextest.
