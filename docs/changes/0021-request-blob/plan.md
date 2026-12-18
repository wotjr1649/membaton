# 0021 Request blob: Plan

Follow [process](../../specs/process.md) and [decisions](../../specs/decisions.md#u94). One Cargo command at a time under `tether` with a limit of about twice the expected time, isolated debug homes (`MEMBATON_TEST_HOME`) and free ports. Synthetic transcripts only, with inert marker strings in every opaque value. Machine evidence stays in ignored `artifacts/0021/`. The touched code (`src/summarizer/transcript.rs`, `src/summarizer/excerpt.rs`, `src/settings.rs`, `src/homefiles.rs`) is outside both widened-check lists, so no load, breakaway or c8 check; if a step touches a listed file, add them under [process](../../specs/process.md#checks).

| Step | Deliverable | Gate |
| --- | --- | --- |
| P0 | Rulings ([U224](../../specs/decisions.md#u224)); this spec; independent audit | Record the audit PASS in [status](status.md) before any product code |
| P1 | Sections 1 to 3, with the contract updates below | Red tests first, then green; `cargo test --no-fail-fast` and `cargo clippy --all-targets` with no warnings; whole-change review ACCEPT |
| P2 | Close and release 0.14.1 ([distribution](../../specs/distribution.md#release), `python -I scripts/release.py --check` first) | Owner's conditional approval; installed doctor shows the blocked sessions draining; the temporary local `skip_after` removed; status names 0022 |

## P1

- Contracts: [transcript](../../specs/transcript.md) (blob row replaced, the assistant request copy paragraph removed, the repeated-key sentence extended to the blob, "The parser version is 8" with U224); [storage](../../specs/storage.md) "Excerpt ranges" (section 2 invariant, ranges of 6 and 7 valid under 8); [summarizer runs](../../specs/summarizer-runs.md#stale-wait) and [settings](../../specs/settings.md) (default 30 days).
- Code: `message` as `FieldKind::Obj` and the dead validation removed; `api-request-blob` added to the new discriminators of the line scan and its doc comment; `PARSER` 8 with its doc line; the excerpt claim accepts 6 and 7 under 8; `skip_after` default and example 30d.
- Normal forms: both observed shapes (system with `output_config`, user), an array-content copy, other roles and extra message members, another session's `sessionId`, two and five consecutive records, each followed by real user and assistant text summarized exactly once.
- Rejections, each unknown at its own line with earlier input processed once: `sessionId` missing, empty or not a string; `hash` missing or not a string; `message` missing, a string, an array or null; an extra top-level member; a variant of the type string; a key repeated at the line level in either order and spelling, including a repeated `type` naming `user` (unknown in the run, no excerpt, no evidence); a partial line.
- Re-judging: a session blocked at parser 7 by a string-content blob, with an unchanged file and a far retry deadline, resumes after the bump, also after a restart, and processes what follows once.
- Excerpts: ranges stored under 6 and 7 are served under 8, a range under 5 is not, and a parser-7 range holding a blob with a repeated key gives none.
- Evidence: a string-content blob counts as known; an ambiguous blob gives no evidence and hides no neighbouring user record.
- Leakage: marker strings in `hash`, `message` content and `output_config` never appear in model input, quotes, logs, notices, session columns or doctor output, and no code reads either value (review checks that the only digests over such lines are the existing whole-record and range digests).
- Settings: default and example 30d; an invalid value still falls back to the default with an error; existing tests that relied on 24h updated.
