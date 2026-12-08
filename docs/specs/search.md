# Search

The contract for how stored text is normalized, indexed with Korean syllable bigrams and queried.

- The stored text is the text after redaction ([network-auth.md](network-auth.md)). `norm_text` and `fts_text` are also built only from the redacted text.
- Normalization: NFC, lowercasing (Unicode lowercasing), identifier splitting (CamelCase, snake_case, path separators).
- Index token (`bigram`): for each eojeol (space-delimited Korean word), emit the syllable bigrams in order, then one boundary token `zzsep` after the eojeol. A one-syllable eojeol emits that one syllable. English and digits are by word. A `zzsep` that appears in a query is dropped. Because of the boundary token, a phrase does not match across an eojeol boundary (`가나다` does not match `가나 나다`, proven).
- Query grammar
  - For each Hangul eojeol, build a bigram phrase of the original form. Strip a trailing particle (fixed list: 은, 는, 이, 가, 을, 를, 에, 에서, 으로, 로, 와, 과, 의, 도, 만, 까지, 부터, 에게, 한테, 처럼. Match longer ones first: `에서` before `에`, `으로` before `로`) at most twice while the remainder is 2 or more syllables (`인증에서는` → `인증에서` → `인증`). Build a phrase for each stripped form and join them with the original by OR; wrap the group of one eojeol in parentheses (since OR binds weakest in FTS5). If the remainder is 1 syllable, do not strip.
  - Hangul attached after Latin letters or digits gets the same stripping repeated; if nothing remains (`Redis를`, `v2에서`, `Redis에서는`), that Hangul is dropped and only the Latin part is searched.
  - Verb conjugation (`인증했다`) is not handled. This is a known limitation. So 2-syllable words ending in a particle-shaped syllable, such as `결과`, `경로`, `추가`, `속도`, `회의`, `평가`, are not broken.
  - Examples: `인증을` → `("인증 증을" OR "인증")` (→ finds `인증에서`). `인증서버` → `("인증 증서 서버")` (→ no false match on `서버 인증서`). `Redis를 캐시` → `(redis) AND ("캐시")`.
  - Eojeols are joined by AND. If there are 0 results, search once more with OR. A query uses at most its first 32 words.
  - A 1-syllable query and a query that cannot be expressed in FTS5 syntax are searched with `instr(norm_text, :q) > 0`. `LIKE` is not used.
- The scope, state and expiry filters and the `LIMIT` are placed in the outer query that receives the FTS5 results. The FTS5 match is a subquery that drives the join (`CROSS JOIN memory`), so it runs once; with a plain join the planner re-ran the match for each memory row (seconds per search at 10,000 rows). A test checks the query plan. Ordering is bm25; ties go to the newer seq. Only title and body are indexed (for a checkpoint, its goal and fields).
- There is no Korean-English alias table.
- Korean evaluation (criteria declared before measurement; fixtures in [eval/](../../eval/), test `tests/korean_eval.rs`): 105 agent-written Korean records and 80 Korean queries, each naming one record's topic. Bigram recall@5 was 0.90 against the criterion 0.85, so no morphological analyser (Lindera) is built; the `instr` baseline's was 0. p95 search latency in a release build with the set grown to 10,000 records was about 16 ms (target 50 ms or less). The records are agent-written, so real memory is measured separately (0006).
- If `meta.tokenizer_version` changes, reindex; the reindex rebuilds `norm_text` and `fts_text` exactly as a write does.
