# 0084 Both plans hold before their limit: Intent

- **Why.** Summaries with `codex` leave the last 15 percent of its quota to the user's own work, those with `claude` use theirs to the end, and nobody can change either. The check of [U352](../../specs/decisions.md#u352) showed that Claude tells what is used, with the login that MemBaton has and at no further call.
- **What.** One setting for both plans, 95 percent by default, at which summaries go to the next backend of the list ([U355](../../specs/decisions.md#u355)).
- **Not in it.** A share for each plan, a hold of an API, a real reset time in place of the 60 minutes at a limit of Claude that was reached, and showing the share used. The release is asked for apart.
