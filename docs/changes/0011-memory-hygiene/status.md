# 0011 Memory hygiene: Status

- State: spec audit PASS (U15) on 2026-12-09, after audit 1 (HOLD: 6 major, 4 minor), audit 2 (HOLD: 1 major, 2 minor) and two pass checks (artifacts/0011/audit-1.md to audit-3.md); implementation (H1) next.
- Opened 2026-12-09 in the order of U68, U74 and U75 (after 0010, before 0012 and 0006). The write-time restatement filter moved to 0012 (U75).
- Scope: U72's inheritance and supersession with sources, forget and purge reaching superseded descendants, U69's harness records, decision criterion, the doctor warning and dropped-item counts, the Codex fallback note.
- One schema change, justified in spec 2: `delivery.memory_id` (schema 4), set only when a block carried the whole checkpoint.
- Defaults: forget's reach with its guidance line, schema 4 and the task line confirmed by the user (U76, pass-checked after the audit); the others of spec 11 stay as audited defaults.
- Roles: Claude implements; Codex reviews each step's diff.
- Evidence (private): `artifacts/research/memory-review/`, `artifacts/0011/`.
- Next action: H1, then H2 to H10; release 0.5.2 only when the user says so.
