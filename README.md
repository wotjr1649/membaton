# MemBaton

MemBaton is a Rust tool for native Windows 11 that lets Claude Code and Codex share the project work memory they need and retires memory that is stale or no longer valid. The memory is a small handoff buffer: it carries only the work state that the repository and git do not hold, such as uncommitted changes, failed attempts, running work and the next step. It grew out of a ChatGPT conversation and is a proof of concept.

Built: the core library (storage, scope, lifetime rules, redaction, Korean bigram search, injection), the per-user daemon with its MCP tools, the Claude Code and Codex plugins (hooks and a stdio MCP relay), the installer with `setup`, `update`, `uninstall`, `autostart` and `doctor`, and the checkpoint summarizer with the `codex`, `claude`, `anthropic` and `openai` backends. The memory commands `decision add`, `list`, `show`, `forget`, `restore`, `forget --purge`, `prune` and `retention apply`. Not built yet: real-use measurement.

Install in PowerShell; it checks the download and, when something would change, asks first:

```powershell
irm https://github.com/wotjr1649/membaton/releases/latest/download/install.ps1 | iex
```

- [Contracts](docs/specs/): [overview](docs/specs/overview.md), [decisions](docs/specs/decisions.md) and one file per topic
- [Change records](docs/changes/): one directory per change ID; each `status.md` says where it stands

## Repository layout

| Path | Contents |
| --- | --- |
| `docs/specs/` | Lasting contracts, one fact in one place |
| `docs/changes/` | Intent, spec, plan and status per change ID |
| `plugin/` | The Claude Code and Codex plugins (published through the marketplace) |
| `spikes/` | Host behaviour probes and re-runnable host checks, outside the product crate |
| `scripts/` | The installer template, the release script, the archive verifier and the runner for the breakaway tests |
| `.github/workflows/` | The release workflow, started by hand |
| `Cargo.toml`, `src/`, `tests/`, `examples/` | The single Rust crate |

Build and test with `cargo build` and `cargo test`; [AGENTS.md](AGENTS.md) lists the ignored tests and when to run them.

Agent instructions live in [AGENTS.md](AGENTS.md). Codex reads it; `CLAUDE.md` only imports it (`@AGENTS.md`), so Claude Code loads it also in sessions that cannot read `AGENTS.md` directly.

The verbatim conversation archive lives only in local checkouts under `docs/shared-chat/`, which Git ignores. It keeps the conversation as it was, including product details (stars, versions, licenses) as of that conversation; they are not current values. Where it exists, verify it without extra packages:

```powershell
python scripts/verify_archive.py
```
