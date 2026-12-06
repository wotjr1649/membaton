# MemBaton

MemBaton is a Rust tool for native Windows 11 that lets Claude Code and Codex share the project work memory they need and retires memory that is stale or no longer valid. It grew out of a ChatGPT conversation and is a proof of concept.

Built: the core library (storage, scope, lifetime rules, redaction, Korean bigram search, injection), the per-user daemon with its MCP tools, hooks and header helpers, and the checkpoint summarizer with the `codex`, `claude`, `anthropic` and `openai` backends. Not built yet: host setup (`setup`, `doctor`, autostart), forget and purge, and real-use measurement.

- [Contracts](docs/specs/): [overview](docs/specs/overview.md), [decisions](docs/specs/decisions.md) and one file per topic
- [Change records](docs/changes/): one directory per change ID; each `status.md` says where it stands

## Repository layout

| Path | Contents |
| --- | --- |
| `docs/specs/` | Lasting contracts, one fact in one place |
| `docs/changes/` | Intent, spec, plan and status per change ID |
| `spikes/` | Host behaviour probes and re-runnable host checks, outside the product crate |
| `scripts/` | The archive verifier and the runner for the breakaway tests |
| `Cargo.toml`, `src/`, `tests/`, `examples/` | The single Rust crate |

Build and test with `cargo build` and `cargo test`; [AGENTS.md](AGENTS.md) lists the ignored tests and when to run them.

Agent instructions live in [AGENTS.md](AGENTS.md). Codex reads it; `CLAUDE.md` only imports it (`@AGENTS.md`), so Claude Code loads it also in sessions that cannot read `AGENTS.md` directly.

The verbatim conversation archive lives only in local checkouts under `docs/shared-chat/`, which Git ignores. It keeps the conversation as it was, including product details (stars, versions, licenses) as of that conversation; they are not current values. Where it exists, verify it without extra packages:

```powershell
python scripts/verify_archive.py
```
