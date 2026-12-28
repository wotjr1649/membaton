# 0064 Read another project: Intent

What was decided or learned in one project cannot be used in another: an ordinary search and every injection cover the session's own project only. Stage T3 of the [knowledge core](../../specs/knowledge.md#scope) lets a session look, read-only, into one other project whose name the user typed ([U239](../../specs/decisions.md#u239)). Without a typed name nothing of another project appears.

The owner chose this as the next change ([U311](../../specs/decisions.md#u311)). It begins with an investigation that costs nothing:

- What of the contract ([scope](../../specs/knowledge.md#scope), [search](../../specs/knowledge.md#search), the T3 row of [moving](../../specs/knowledge.md#moving-to-the-core)) is built and what is not.
- Where the typed name is read from, and which other contracts the change meets: the [fixed cost](../../specs/mcp-tools.md) of the tools, the [threat model](../../specs/network-auth.md), what a turn that read another project may leave behind.
- Which checks it needs, and whether any of them is paid.

Its scope is the owner's choice, made on the results. The spec, its audit and the code follow that choice. The end is that the T3 scenarios of [evaluation](../../specs/evaluation.md#scenarios) (E1, E2, E3 and E6) pass and [network-auth](../../specs/network-auth.md) is revised.

Not in this change without the owner's word: a paid run, a release, the update of the owner's PC, a deletion, a new instruction for the summarizer, personal items (T5).
