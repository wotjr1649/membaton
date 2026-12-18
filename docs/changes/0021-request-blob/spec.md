# 0021 Request blob: Spec

This amends [transcript](../../specs/transcript.md) (Claude bookkeeping records, parser version), [storage](../../specs/storage.md) (excerpt ranges), [summarizer runs](../../specs/summarizer-runs.md#stale-wait) (stale wait default) and [settings](../../specs/settings.md) (`summarizer.skip_after`), under [U115](../../specs/decisions.md#u115), [U217](../../specs/decisions.md#u217), [U220](../../specs/decisions.md#u220), [U223](../../specs/decisions.md#u223) and [U224](../../specs/decisions.md#u224). Earlier rules hold unless replaced here. [Plan](plan.md) names the verification for each section.

## 1. Claude `api-request-blob` (parser 8)

| Field | Rule |
| --- | --- |
| `type` | `api-request-blob` |
| `sessionId` | Nonempty string, as for the other request and state records. Not compared with the session being read: the record is consumed without being read, and a copied or forked history may carry another session's record |
| `hash` | String |
| `message` | Object. Its members (`role`, `content`, `output_config` or any other) are not validated and never read |

- Exactly these four members at the line level; a missing, extra or ill-typed one makes the record unknown.
- A key repeated at the line level makes the record unknown, whatever the spelling or order: the line scan treats `api-request-blob` as a new discriminator, like the three records of parser 7. This also covers a line that repeats `type` with another record's name.
- The record is consumed whole: no text, files, quote, conflict evidence, call or output. The values of `hash` and `message` are never extracted, logged, rendered, injected, stored, hashed on their own or used as identifiers; an error path reports a fixed code only. The existing integrity digests over whole raw bytes (the record digest of a blocked or held record, the range digest of an excerpt range) keep covering such lines as their contracts require ([summarizer runs](../../specs/summarizer-runs.md#eligible-again), [storage](../../specs/storage.md)); they store no value of the record.
- Relaxation: parser 7 validated `message` (role allow-list, content array, block guards, `output_config` as an object, a `tool_use` in an assistant copy). Parser 8 drops those checks, so a record parser 7 rejected only for its message is now left out. The transcript contract's blob row and its paragraph on assistant request copies are replaced, and the validation code (`blob_message_ok`, `reasoning_ok`, `FieldKind::Msg`) is deleted; tests that expected such records to be unknown now expect them left out.
- The [quote evidence reader](../../specs/transcript.md#typed-user-text) keeps counting the type as a known non-user record (no code change); an ambiguous blob line gives no evidence, as for the other records whose repeated keys are ambiguous.

## 2. Parser version and excerpt ranges

- `PARSER` becomes 8. Sessions blocked at parser 7 become [eligible again](../../specs/summarizer-runs.md#eligible-again) at once.
- An excerpt range stored under parser 6, 7 or 8 is served under parser 8; a range of an earlier parser is not. The invariant, restated in [storage](../../specs/storage.md) in place of "only consumes records the earlier parser never consumed": every line of a range stored under 6 or 7 gives under 8 the same items or none. The only changed record yields no text in any version, a line that is now unknown yields nothing, and a line that is now ambiguous voids the range.

## 3. Stale wait default

- `summarizer.skip_after` defaults to `30d` (was `24h`); the range 1h to 365d and live reading are unchanged. The default equals `retention.checkpoint`'s default; changing retention does not move it. The settings example shows `30d`.
- Consequences, stated in the release notes: an installation resuming after a pause, or after a time without a usable backend, now calls sessions idle between 1 and 30 days instead of skipping them (more calls; `summarizer.daily_calls` limits them); near the limit a call can write a checkpoint whose work time is close to expiry, so it is hidden almost at once (accepted until 0022 replaces the setting); doctor counts a blocked session that is not eligible again as delayed for up to 30 days.

## 4. Not changed

Every other unknown record kind keeps blocking; the stale-wait mechanics, the prune guard, the database schema, the start path and the evidence code are unchanged; sessions skipped before this change are not repaired.
