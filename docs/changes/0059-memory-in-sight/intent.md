# 0059 Memory in sight: Intent

Sessions seldom look into memory. A free reading of the owner's database (counts only) and of the hosts' documentation showed why:

- The server instruction says to save and does not say to search. Where a host loads tools only on demand, as Claude Code does by default, a session sees the tools' names and that instruction and not the words on searching in the tool's own description. Codex can show the first part of the instruction with the tools' namespace.
- A start shows the handoff document and the decisions. Of facts, lessons and references it shows nothing, not even that there are any.
- Most of these items are a few days old, and many sessions last only a few minutes, so the share that doctor prints looks worse than it is.

The owner chose ([U304](../../specs/decisions.md#u304)) to say it in the instruction, to list the titles at a start, for about 300 estimated tokens at most, and to count long sessions apart.

Not in this change: relevant memory added to each prompt, a tool that Claude Code always loads, another ranking of search, a setting, T3.
