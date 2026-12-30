# 0082 One order for every failure: Intent

- **Why.** `summarizer.backends` is an order with fallback already, but not for an outage: after three failures in a row the first backend rests, and every summary waits for it although the next one could take it ([U32](../../specs/decisions.md#u32)). And `summarizer detect` proposes lists for one vendor at a time, so a user with two plans is never shown the order that costs nothing.
- **What.** Every hold of a backend passes the summary on to the next one of the list, and `detect` proposes one order, the plans first, for the user to set ([U350](../../specs/decisions.md#u350), [U351](../../specs/decisions.md#u351)).
- **Not in it.** A command that writes the list, another order for a host, a wait before going over, and a hold of Claude below its limit, which waits for what a check of its login shows ([U352](../../specs/decisions.md#u352)). The list on the owner's PC is the owner's to set.
