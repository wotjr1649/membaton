# 0022 Turn digest: Status

- State: open on 2026-12-19 under [U226](../../specs/decisions.md#u226); scope: [intent](intent.md), [spec](spec.md), [plan](plan.md).
- P0: plan review ACCEPT after four REVISE rounds, with the owner's rulings folded into U226; the owner approved the plan. Independent [U15](../../specs/decisions.md#u15) spec audit PASS after two HOLDs (D3 legacy state and NULL position, per-turn Stop attribution, reached-call accounting, hook body limit, unknown labels, fixtures and c8 setup).
- P1 (capture, turns, schema 11 with the legacy flag): step review ACCEPT after five REVISE rounds (selection-to-capture order with a per-session barrier that survives consumption, stand-in attribution, control-only line removal, empty and re-seamed answers, late transcript files read only through the exclusion gate's binding, serialized environment budget, final NFC, digest Debug). Schema 11 adds `turn.anchor_path` and `session.turn_gen` beyond the spec's column list; P3 aligns spec section 2 and storage. Rule-level red evidence of the first P1 run stopped at a missing table; each fix round added assertion-level red tests.
- Next: P2 (sections 3, 4), red tests first.
