# CLI

The contract for the `membaton` commands that are built. Commands not listed here are not yet part of the contract.

`daemon run|stop|status`, `hook <claude|codex> <session-start|prompt|stop>`, `mcp-headers --host <claude|codex> --port <port>`, `ensure`, `summarizer test`

- `daemon stop` and `daemon status`: [daemon.md](daemon.md). The other commands are described by the topic that owns them: [hosts.md](hosts.md) (hooks), [network-auth.md](network-auth.md) (header helpers), [daemon.md](daemon.md) (`ensure`) and [summarizer-backends.md](summarizer-backends.md) (`summarizer test`).
