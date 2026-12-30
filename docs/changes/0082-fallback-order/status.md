# 0082 One order for every failure: Status

- State: open since 2026-12-30 on the owner's word ([U350](../../specs/decisions.md#u350)); see the [intent](intent.md), [spec](spec.md) and [plan](plan.md).
- P0: the spec audit is PASS at `a78929d` after one HOLD (detect did not give the API's order as a line to paste, and three changes of behavior had no test).
- Apart from the code: the check of [U352](../../specs/decisions.md#u352) is a script that the owner runs, since it needs the plan's token, which no agent reads. It keeps the shape of the stream and the rate-limit event only. The owner is asked again with its result.
