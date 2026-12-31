# 0089 The rest of T4: Intent

Stage T4 of the [knowledge core](../0032-general-memory/plan.md#stages-after-this-change), a handoff for each work, was built in [0051](../0051-several-works/status.md) and has been in use since. Three things of the stage are left, and the owner ruled on them before this change ([U360](../../specs/decisions.md#u360)).

- **The checkpoints.** They were the memory of a session before the handoff document. None has been written since [U234](../../specs/decisions.md#u234), but the old rows are still searched and shown, and a good part of the code exists for them alone: their provenance, what a forget takes along, its confirmation in two steps, a kind and a scope in the search tool that every session pays for in its context.
- **E11**, the handoff scenarios of 0030, once more with today's instruction, with Haiku and with Luna.
- **Contracts that speak of T4 as something to come.**

The result: no checkpoint is stored, searched, shown or named in a tool; the tools cost a session a little less; T4 is closed or its open verdict is told. The owner chose that the rows are deleted at the update ([U371](../../specs/decisions.md#u371)).

Not in this change: the invariants' proof and T5 ([U357](../../specs/decisions.md#u357)), the flag of sessions from before 0022, which has nothing to do with checkpoints, the name of the setting `retention.checkpoint`, which sets how long a handoff lives, a release and the update of the owner's PC.
