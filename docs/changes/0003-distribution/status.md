# 0003 Distribution, install and update: Status

- State: open; draft revision 3 of intent, spec and plan, revised after audit cycle 1 pass 1 (both reviewers REVISE; 7 major, 10 minor findings and the unverified items, all applied). Base 26c4b63.
- Revision 2 applied the user's answers to revision 1's open questions: U46 (fixed default port 43851, `MEMBATON_PORT`, Claude MCP entry in the plugin), U47 (PATH after consent), the two rules stated twice named by the 0002 closing review, and the repository already public with an Apache-2.0 license.
- Revision 3: the Codex MCP entry always from setup; one install-folder rule (`LOCALAPPDATA` for hooks and the bootstrap, Known Folder for Rust); no bootstrap during a swap; the handoff waits for a migrating daemon and names a taken port; the sweep only while `upgrade.lock` is free; the Claude helper always emits Authorization; the unverified host behaviour moved into host checks H1 to H5.
- Scope: U41 to U44, U46, U47 and the 0003 items of U45 (from 0001: setup, autostart, doctor, uninstall, the real breakaway start, Codex cold-start timing; from 0002: three leftovers).
- Open questions for the user: none.
- Next action: audit cycle 1 pass 2; then the user's approval; then host checks D0 before any code.
