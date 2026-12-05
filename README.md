# MemBaton

MemBaton is a planned Rust tool that lets Claude Code and Codex share the project work memory they need and retires memory that is stale or no longer valid.

The repository holds the design records for the proof of concept that grew out of the ChatGPT conversation that started the project. Implementation has not started.

- [MemBaton PoC design records: intent, spec, plan, evidence, review](docs/changes/0001-membaton-poc/)

## Repository layout

| Path | Contents |
| --- | --- |
| `docs/changes/` | Design records per change. Implementation follows the spec revision whose audit is PASS |
| `spikes/` | Host behaviour probes outside the product crate; after M0b only re-runnable host checks remain |
| `scripts/` | Verification script for the local-only conversation archive |
| `Cargo.toml`, `src/`, `tests/`, `eval/` | The single Rust crate (from M1; `eval/` from M5) |

Agent instructions live in [AGENTS.md](AGENTS.md) only. Codex reads it, and Claude Code reads it when no `CLAUDE.md` or `CLAUDE.local.md` exists, so the repository has no `CLAUDE.md`.

The verbatim conversation archive lives only in local checkouts under `docs/shared-chat/`, which Git ignores. It keeps the conversation as it was, including product details (stars, versions, licenses) as of that conversation; they are not current values. Where it exists, verify it without extra packages:

```powershell
python scripts/verify_archive.py
```
