# 0001 MemBaton PoC: Status

- State: closed on 2026-12-05 by re-baselining; spec revision 17 (audit PASS) was its last approved revision.
- Delivered: M1 core library; M2 daemon, MCP tools, hooks, header helpers and `ensure`; M3 concurrency and failure tests; M3s summarizer with the `codex`, `claude`, `anthropic` and `openai` backends, each run for real.
- Contracts: the proven ones moved to [docs/specs/](../../specs/); [spec.md](spec.md) keeps the unproven ones as history.
- Handed on; the user opens each as a new ID whose spec restates the contracts it will prove, and reruns its checks (0001 evidence is reference only):
  - 0002 summarizer fallback: the ordered backend list, `summarizer detect`, and a token refresh through the `.credentials.json` link.
  - 0003 host integration: setup, autostart, doctor, uninstall, `retention apply`, the real breakaway start, Codex cold-start timing, three manual handoffs.
  - 0004 lifetime and evaluation: forget and purge, redaction and Korean search evaluation.
  - 0005 real-use measurement.
- History: intent, plan, evidence and audit history are in Git at commit 983e70e (`git show 983e70e:docs/changes/0001-membaton-poc/<file>`).
- Next action: the user decides when to open 0002.
