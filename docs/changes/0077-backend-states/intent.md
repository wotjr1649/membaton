# 0077 One set of states for the summarizer's backends: Intent

The owner finds that switching between subscriptions, APIs and hosts, and going over at a usage limit, has no standard structure ([U341](../../specs/decisions.md#u341)), and has settled how it is to work ([U344](../../specs/decisions.md#u344)).

Today three mechanisms hold a backend back, each with a rule of its own for what comes next and each told in other words: a stop, a usage pause and a circuit. Nobody can ask who summarizes now, and a notice can say that summaries continue with a backend that is itself held back.

This change is the first of three steps. It names the states once, has every reader use the same reading of them, and adds a command that shows it. Which backend is called when does not change.

Next, each a change of its own: the monthly cap of an API, with what the plans themselves can spend beyond their quota; then the hold of Codex at 85 percent.

Not in this change: a new cause of a hold, a setting, a schema change, a paid call, a release.
