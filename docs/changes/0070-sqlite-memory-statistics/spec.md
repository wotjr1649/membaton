# 0070 SQLite without memory statistics: Spec

Contract: [storage](../../specs/storage.md#data-model), which gets one line under its pragmas: how the bundled SQLite is compiled, where that is set, and that MemBaton reads no memory statistics and sets no heap limit. No schema, pragma, file format, setting or message changes.

1. **The option.** The bundled SQLite is compiled with `SQLITE_DEFAULT_MEMSTATUS=0`. The build script of `libsqlite3-sys` takes further options from the variable `LIBSQLITE3_FLAGS`; `.cargo/config.toml` sets it under `[env]`, beside the static C runtime. So every Cargo command in the repository has it: debug, test and release builds, the release workflow included, which needs no change.
2. **What stops working.** `sqlite3_memory_used`, `sqlite3_memory_highwater`, the soft and hard heap limits and the memory part of `sqlite3_status64`. No code, test or contract of MemBaton uses one of them or their pragmas. The page cache has its limit from `PRAGMA cache_size`, which does not depend on them.
3. **A variable that is already set.** Cargo does not overrule a `LIBSQLITE3_FLAGS` of the caller's environment. Such a build can lack the option; the test of 4 then fails and names the variable.
4. **Tests.**
   1. New, written first and seen to fail without the option: a connection of the product says by `sqlite_compileoption_used` that SQLite was built with `DEFAULT_MEMSTATUS=0`.
   2. An existing `target` folder takes the option up without `cargo clean`: seen once, when the test of 1 passes after nothing but the change of the file.
   3. The release build holds it too: its exe, built once from this change, contains the text `DEFAULT_MEMSTATUS=0`, which SQLite keeps among its options. This is a look at one build, not a test in the repository.
5. **The effect.** The tests of `tests/suite/db.rs` (filter `db::`) run twice from a build with the option and twice from one of the same code without it, in turn and eight at once, each named in the log. The change stays when they take less time with the option. The time of the whole run is noted beside the one of the trial build; its gain is told to the owner and is no gate. The numbers stay in private evidence.
6. **Checks.** Every use of the database runs on the changed library, so by [process](../../specs/process.md#checks) the load tests run once after integration, beside the whole `cargo test` and Clippy. How processes start does not change: no breakaway test, no host check.
