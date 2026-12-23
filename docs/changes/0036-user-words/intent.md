# 0036 The user's words and Claude's new records: Intent

## Problem

Doctor shows two warnings on the owner's machine. The owner asked for their root causes before stage T2 of [0032's plan](../0032-general-memory/plan.md#stages-after-this-change). A read-only look at the transcripts, approved by the owner and printing no text, id or path, found them:

- **`format_unknown`.** Claude Code changed what it writes: `data-flow-records` has a new optional member, the elements of `derived-from` have a new member and a further `via`, and `session-owner` and `data-flow-incomplete` are new kinds. The log names only the kind, so none of this could be read from it.
- **A gap behind it.** A `derived-from` the parser does not know proves nothing, so a session that continues one with memory off stays on, and its later turns can be summarized and shown to other sessions. Such records do occur; nothing was exposed so far.
- **`not_found`.** Every failed quote whose call could be found was the user's own words, none a paraphrase. They stood where the check does not look: an answer in the host's question tool (written in or chosen), a message typed while the agent was working, which the host keeps as an attachment, and a message before the last 8 MiB of a long transcript. A logged failure without a recorded call stays unexplained.

So decisions the user did make stay unverified and expire. Besides, some lines of [decisions](../../specs/decisions.md) and three sentences of the contracts describe a state that is gone.

## Outcome

- The four record kinds are read, and a further change names its cause in the log.
- A session that continues one with memory off is off whatever shape its lineage record has, as long as the record holds that session's id.
- What the user typed or chose verifies an item, wherever it stands in the session's transcript. No other tool's output does. A chosen option never makes a decision standing.
- The contracts and decisions say what holds now.

## Out of scope

- Verifying items already stored: a later write with a quote does that.
- Slash-command arguments and words typed in another session: no failure came from them.
- A finer code for `not_found`: with these sources read, what is left is a misquote or words from elsewhere.
- Codex's own question tool, which was not observed.
- Whether a message typed while the agent works reaches the summarizer: looked at after this change, before T2.
- Accepting bookkeeping records by name alone, so that a host update raises no warning: a question of its own.
- A release and the local upgrade: the owner's word, at the close.
