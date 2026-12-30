# 0079 The vendors' own spend limits: Intent

Told that an ordinary API key can read neither what was spent nor what is left, and that MemBaton would have to estimate it from tokens and a price table, the owner leaves the monthly cap to the vendors: a limit that the user sets in the console of OpenAI or Anthropic. MemBaton stops the backend when the vendor says that the limit is reached, and goes to the next one ([U347](../../specs/decisions.md#u347)).

Two things in MemBaton do not fit that yet. Anthropic reports the limit that a user set as HTTP 400, which MemBaton takes for a fault of the input: it goes on calling, and turns can be dropped. And a stop for a spend limit stays after the month has turned, until the user runs a test, though the vendor would answer again.

Not in this change: a count of dollars, a price table, a setting, an admin key, a schema change, a paid call, a release, the hold of Codex at 85 percent (the next change).
