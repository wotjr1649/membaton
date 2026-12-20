# 0024 Debug info: Spec

1. `Cargo.toml` gains `[profile.dev]` with `debug = "line-tables-only"`. The `test` profile inherits it; `release` (and so the release workflow's build and the shipped exe) is unchanged.
2. [process](../../specs/process.md#checks) states the setting, what it keeps (file and line in panics and backtraces) and loses (local variables in a debugger), and the one-session override `CARGO_PROFILE_DEV_DEBUG=full`.
3. [U228](../../specs/decisions.md#u228) records the owner's ruling.
4. Checks: the full suite and Clippy pass once with the change in `Cargo.toml` (one step, so that run is both the step and the integration run); the breakaway runner runs once because every test binary is rebuilt with the new setting. No module of the database, write paths, tick or start paths changes, and debug info does not change generated code, so the load suite and c8 are not required.
5. Evidence, private in `artifacts/0024/`: cold `cargo test --no-run` in a fresh target directory and both incremental cases (a touched test file, a touched source file), before and after, on the same machine; the full-suite pass counts and run time.
