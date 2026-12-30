# 0074 Seven more defects of the summarizer: Intent

The reviews of [0066](../0066-numbered-sentences/status.md) read ten defects out of the released summarizer. [0071](../0071-summarizer-defects/spec.md) corrected the three that can cost the user something. The other seven are small: a run that is not counted, a stop of a backend that is lost or comes late, a failure count or a failure row that is wrong, an ended work whose stored expiry is later than the contract allows. The owner has them corrected too ([U339](../../specs/decisions.md#u339)).

The outcome: each of the seven is shown by a test that fails today and passes after the correction.

Not in this change: the instruction, the input and the answer's form; the schema; how backends are chosen or switched at a limit ([U341](../../specs/decisions.md#u341)); a paid call; a release.
