# MemBaton

Rust tool that lets Claude Code and Codex share project work memory through one per-user daemon on native Windows 11.

## Design records

- Design records for each change live in `docs/changes/<NNNN-slug>/`; the active change is `0001-membaton-poc`, and its `review.md` holds the audit verdicts.
- `briefs/` holds only the current audit cycle's briefs and diffs. After the cycle's PASS, delete them and reduce `review.md` to the verdict, open risks and unverified items; git history keeps the rest.
- `spec.md` and `plan.md` govern implementation. When behavior, schema, dependencies or stages change, update them before the code, and record new user decisions in `intent.md`.
- Write no product code for a spec revision until `review.md` records PASS for that revision; each file's status line says where it stands.
- Host, tool and crate version numbers belong only in `evidence.md`, once per group of observations; check installed versions with `--version` when it matters. MCP protocol revision dates in the spec are contract values and stay.

## Fixed constraints

- No ChromaDB, vector store or embeddings, no OpenRouter, and no separate observer LLM by default.
- Native Windows 11, one Rust executable; no WSL-only or Unix-only dependencies.
- MemBaton never edits Claude Code or Codex configuration: `setup` prints snippets or writes only under MemBaton's own directory.

## Running hosts and tests

- Test and spike `codex exec` runs pass `-c features.hooks=false`, because `--ignore-user-config` alone still runs the user's hooks, which write into the user's claude-mem database. The flag also disables test hooks, so Codex checks that need hooks go into a user-run script, like Claude checks.
- Checks that need a real Claude Code session go into a `pwsh -File` script under `spikes/` for the user to run in their own terminal; record the results in the change's records.
- Tests and spikes never touch the real `~/.membaton`: set `MEMBATON_TEST_HOME` (debug builds only; spec section 10) and give the test daemon a free `daemon.port`, because the default port is per user and the real daemon holds it.

## Repository

- Write all repository content in English, except Korean test, search and redaction data. `docs/shared-chat/` is a verbatim ChatGPT conversation archive checked byte for byte by `python scripts/verify_archive.py`; do not edit or reformat it.
