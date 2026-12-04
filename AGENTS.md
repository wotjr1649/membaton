# MemBaton

Rust tool that lets Claude Code and Codex share project work memory through one per-user daemon on native Windows 11.

## Design records

- Design records for each change live in `docs/changes/<NNNN-slug>/`; the active change is `0001-membaton-poc`, and its `review.md` holds the audit verdicts.
- `spec.md` and `plan.md` govern implementation. When behavior, schema, dependencies or stages change, update them before the code, and record new user decisions in `intent.md`.
- Write no product code for a spec revision until `review.md` records PASS for that revision; each file's status line says where it stands.

## Fixed constraints

- No ChromaDB, vector store or embeddings, no OpenRouter, and no separate observer LLM by default.
- Native Windows 11, one Rust executable; no WSL-only or Unix-only dependencies.
- MemBaton never edits Claude Code or Codex configuration: `setup` prints snippets or writes only under MemBaton's own directory.

## Running hosts and tests

- Test and spike `codex exec` runs pass `-c features.hooks=false` and add only the test hooks; `--ignore-user-config` alone still runs the user's hooks, which write into the user's claude-mem database.
- Checks that need a real Claude Code session go into a `pwsh -File` script under `spikes/` for the user to run in their own terminal; record the results in the change's records.
- Tests and spikes never touch the real `~/.membaton`: set `MEMBATON_TEST_HOME` (debug builds only; spec section 10) and give the test daemon a free `daemon.port`, because the default port is per user and the real daemon holds it.

## Repository

- `docs/shared-chat/` is a byte-exact archive checked by `python scripts/verify_archive.py`; do not edit or reformat it.
- Write `docs/` and `README.md` in Korean; write code, comments, identifiers and commit messages in English.
