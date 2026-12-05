# MCP tools

The contract for the five MCP tools the daemon serves and how they are scoped.

| Tool | Arguments | Returns |
| --- | --- | --- |
| `memory_recall` | `query?`, `kinds?`, `scope?(worktree|project)`, `limit≤10`, `since?` | title, 200-character preview, id |
| `memory_get` | `id` | body, evidence, source titles |
| `decision_upsert` | `topic_key`, `title`, `body`, `expected_revision?`, `evidence?`, `event_id?` | id, revision or conflict |
| `work_checkpoint` | checkpoint fields ([injection.md](injection.md)), `source_ids?`, `event_id?` | id or per-field excess |
| `memory_forget` | `id` or `topic_key` | result and cascade list |

- The scope is decided by the session binding ([scope-session.md](scope-session.md)). No tool accepts `cwd` or a scope as an argument.
- Every write arriving through the agent path has `trust='agent'`. An agent decision is shared with the project immediately. The defenses are the sanitization, limits and blocking of expiry extension of [storage.md](storage.md), [injection.md](injection.md) and [network-auth.md](network-auth.md).
- Server instructions and tool descriptions together are kept at or below 500 tokens. For search, they tell the model to "search with Korean keywords and with English keywords separately".
- A period view is composed with `memory_recall(kinds=["checkpoint"], since=...)`.
