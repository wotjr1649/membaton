# CLI

The contract for the `membaton` commands that are built. Commands not listed here are not yet part of the contract.

`daemon run|stop|status`, `hook <claude|codex> <session-start|prompt|stop>`, `ensure`, `setup [--yes] [--no-path] [--no-autostart]`, `update [--yes]`, `uninstall [--yes] [--purge]`, `autostart enable|disable`, `doctor`, `summarizer test [--backend <codex|claude|anthropic|openai>]`, `summarizer detect`; internal, started by the plugins and hooks: `mcp-relay --host <claude|codex>`, `upgrade <release.json path>`, and 0.1.x's `mcp-headers`, now a stub

- `daemon stop` and `daemon status`: [daemon.md](daemon.md). The other commands are described by the topic that owns them: [hosts.md](hosts.md) (hooks), [network-auth.md](network-auth.md) (`mcp-relay`), [daemon.md](daemon.md) (`ensure`), [distribution.md](distribution.md) (`setup`, `update`, `uninstall`, `autostart`, `doctor`, `upgrade`, `mcp-headers`) and [summarizer-backends.md](summarizer-backends.md) (`summarizer test`, `summarizer detect`).
- `--yes` or `MEMBATON_YES=1` is the user's consent to a printed plan; `MEMBATON_YES` is read, never set, by MemBaton ([distribution.md](distribution.md), Setup).
