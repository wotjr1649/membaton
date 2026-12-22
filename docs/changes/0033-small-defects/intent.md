# 0033 Small defects: Intent

## Problem

Three defects of 0.17.0 that the owner chose to fix before stage T1 ([U245](../../specs/decisions.md#u245)):

- **A document that claims the work is done.** The handoff document is headed "Finished work (nothing open):" whenever its `open` and `next` sections are empty. Empty sections show only that nothing was recorded there; 0030 saw start documents with that heading while work remained. The next session is told something nobody established.
- **Sessions that wait for a summary that cannot come.** A session can be marked as waiting for its summary while it holds no closed turn. Calls are chosen from closed turns only, so nothing ever serves or clears it: doctor counts it with an age that only grows. One such session was found on the owner's machine, left by the idle close of a session whose earlier work had been consumed.
- **An update failure that does not say what to do.** `membaton update` run inside a job that refuses breakaway puts the old exe back and prints only the system's "access denied", twice, then advises to run `membaton update` again, which fails the same way (0031, P4).

## Outcome

- The document says what is recorded and nothing about whether the work is done.
- A session waits for a summary only while it holds a closed turn, and a session already stuck is released when the daemon starts.
- The failure names the cause and where to run the command instead.

## Out of scope

- The three core defects of [U245](../../specs/decisions.md#u245) (T1 and T2), the task boundary (T4) and any change to what the summarizer writes into `open` and `next`.
- What prune keeps for other reasons: a session whose transcript is longer than the read position stays, waiting or not.
- Turns that stay open because no end of them was ever proved: they are not waiting for a summary, and their protection stays as it is.
- Running the update without breakaway, or testing for it before the swap.
- A release and the local upgrade: the owner's word, later.
