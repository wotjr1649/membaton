# 0071 Three defects of the summarizer: Intent

The reviews of [0066](../0066-numbered-sentences/status.md) read ten defects out of the summarizer that is released. Three of them can cost the user something: a summary can go to another work on the word of a document that has changed since, a paid answer is lost and paid for again when the daemon stops, and a notice that the user's text went to another vendor can be missing. The owner has them corrected ([U337](../../specs/decisions.md#u337)).

The outcome: each of the three is shown by a test that fails today, and passes after the correction.

Not in this change: the other seven, whose effect is not seen or small; the instruction, the input and the answer's form; the schema; a paid call; a release.
