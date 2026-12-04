# MemBaton

MemBaton is a planned Rust tool that lets Claude Code and Codex share the project work memory they need and retires memory that is stale or no longer valid.

The repository holds the full record of the shared conversation that started the project and the design records for the proof of concept. Implementation has not started.

- [Archive guide and scope](docs/shared-chat/README.md)
- [Readable version of the main conversation](docs/shared-chat/organized-conversation.md)
- [In-depth analysis and requirements](docs/shared-chat/analysis.md)
- [Full conversation as HTML, in original order](docs/shared-chat/archive.html)
- [Diagrams and comparisons](docs/shared-chat/visuals.md)
- [Completeness check](docs/shared-chat/verification.md)
- [MemBaton PoC design records: intent, spec, plan, evidence, review](docs/changes/0001-membaton-poc/)

## Repository layout

| Path | Contents |
| --- | --- |
| `docs/changes/` | Design records per change. Implementation follows the spec revision whose audit is PASS |
| `docs/shared-chat/` | Verbatim archive of the original conversation, checked by byte hashes; never edited |
| `spikes/` | Host behaviour probes outside the product crate; after M0b only re-runnable host checks remain |
| `scripts/` | Archive verification script |
| `Cargo.toml`, `src/`, `tests/`, `eval/` | The single Rust crate (from M1; `eval/` from M5) |

Agent instructions live in [AGENTS.md](AGENTS.md) only. Codex reads it, and Claude Code reads it when no `CLAUDE.md` or `CLAUDE.local.md` exists, so the repository has no `CLAUDE.md`.

The archive keeps the conversation as it was, including product details (stars, versions, licenses) as of that conversation; they are not current values. Verify it without extra packages:

```powershell
python scripts/verify_archive.py
```
