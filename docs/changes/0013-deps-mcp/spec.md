# 0013 Dependencies and MCP: Spec

- Status: closed (U88). Sections 1 to 9 shipped first, section 10 (U85) in the follow-up release; the contracts moved into `docs/specs/` as section 9 lists. The decisions it builds on are U82 to U85.
- Relies on: [network-auth.md](../../specs/network-auth.md) (MCP, MCP relay), [scope-session.md](../../specs/scope-session.md) (binding), [storage.md](../../specs/storage.md) (`meta`), [distribution.md](../../specs/distribution.md) (Release, Doctor), [decisions.md](../../specs/decisions.md) (U15, U24, U66, U82 to U85).
- Crate, tool and host version numbers stay in the private evidence (`artifacts/0013-deps/`: `analysis.md`, `dep-trial.md`, the spike records), as AGENTS.md requires; this spec names releases by their role ("the newest release").

## 1. What 0013 builds

Scope: [intent.md](intent.md); procedure: [plan.md](plan.md).

Four direct dependencies move, two GitHub files are added, the MCP server supports two protocol versions instead of five, and the daemon records which one each host used. No schema change (two `meta` keys), no new setting, no new CLI command, no new product dependency. Hook and relay messages are unchanged, so `api` stays and a relay of 0.6.0 keeps working with the new daemon. Version 0.7.0 (released); section 10 is 0.7.1.

## 2. Dependencies

- **Rule.** Every direct dependency in `Cargo.toml` is at its newest non-pre-release version on crates.io, kept as an exact `=` pin; versions and dates in private evidence. 0013 moved `serde` (its pin was yanked), `serde_json`, `rmcp` and `windows-sys`; the other nine were newest; there are no dev- or build-dependencies.
- **Lock refresh.** One plain `cargo update` after the pins move, `Cargo.toml` and `Cargo.lock` in one commit (`matchit` stays behind, bounded by `axum`). Afterwards a hand change to dependencies ends with a full `cargo update`, a Dependabot pull request keeps its own lock change, and releases build `--locked`.
- **windows-sys.** The new release (all windows-rs crates share one version) regenerates the bindings on the same metadata baseline; every feature, function, constant and structure MemBaton imports keeps its name, signature and value, so no call site changes (`dep-trial.md`). `mio`, `socket2` and `tokio` keep the previous line, so the lock holds both (accepted).
- **Proof.** Full `cargo test` and `cargo clippy --all-targets` without warnings; the `#[ignore]`d load tests (`jobrun --timeout 3600 -- cargo test --test concurrency -- --ignored`), whenever `src/mcp.rs`, `src/daemon.rs` or another database-reaching module changes (section 10 included: `is_supported` gates `record_mcp_era`); `python -I scripts/run_breakaway_tests.py` and host-check set c8 outside `jobrun` (U24), since `windows-sys` reaches the start paths; at release, the workflow's `--locked` build and tests.

## 3. Detection on GitHub

- **`.github/dependabot.yml`**: `cargo` and `github-actions`, weekly on Monday, one group per ecosystem with every update type, at most 2 open version-update pull requests each, Cargo with `versioning-strategy: increase` (Dependabot's Cargo updater rewrites `=a` to `=b`, so pins stay exact). Security updates are the repository setting the user turned on (U84). No workflow runs on pull requests: the user merges after section 2's proof passed locally on the branch (Cargo), or after the action's notes and a manual `audit.yml` run on the branch (Actions).
- **`.github/workflows/audit.yml`**: weekly (Monday 01:23 UTC) and manual; `cargo install cargo-audit --version =<newest> --locked`, then `cargo audit --deny warnings`, which fails on a vulnerability and on an unmaintained, unsound or yanked package. It follows release.yml's rules ([distribution.md](../../specs/distribution.md), Release): GitHub-hosted Windows runner, `pwsh`, the same SHA-pinned checkout with its version comment and `persist-credentials: false`, `permissions: {}` at the top and `contents: read` on the job, the same toolchain step, no cache, artifact, push or secret. It builds nothing, runs in concurrency group `audit` without cancelling a running audit, and its job times out after 30 minutes. The cargo-audit pin moves by hand. Ignoring a finding needs `.cargo/audit.toml` (`[advisories] ignore`, each with a reason) and the user's decision.
- **Seeing a failure.** A failed run stays under the repository's Actions tab (workflow `audit`); a notice depends on the account's Actions notification settings and goes to the account that last changed the schedule, so it is not guaranteed. Nothing is added for notices.

## 4. MCP protocol versions (U83)

- One list in `src/mcp.rs`: 2025-06-18 and 2026-07-28 (oldest first, as rmcp orders; derived from rmcp since 0.7.1, section 10.1). `impl ServerHandler for Mcp` overrides `supported_protocol_versions` to return it, and `discover_result` (the relay's local answer) is built from it instead of `ProtocolVersion::KNOWN_VERSIONS`. `StreamableHttpServerConfig` is unchanged (`with_legacy_session_mode(false)`, `with_json_response(true)`, `stateless_protocol_metadata_required` false, which Codex's 2025-06-18 calls without `_meta` need).

| What arrives at the relay or the daemon | Answer |
| --- | --- |
| `server/discover` | `supportedVersions`: `["2025-06-18", "2026-07-28"]` (today five, 2024-11-05 to 2026-07-28) |
| A request whose `_meta` version is 2026-07-28 or 2025-06-18 | Served as today |
| `server/discover` or a request whose `_meta` version is any other | JSON-RPC -32022 "Unsupported protocol version", `data`: `{"requested": v, "supported": ["2025-06-18", "2026-07-28"]}`: the 2026-07-28 rule that names the supported versions, so a client re-offers from the list. In the daemon it comes from rmcp's handler, after the HTTP checks: a request whose `_meta` version has no matching header is refused first by rmcp's transport (HTTP 400, -32020 header mismatch), and a matching header outside the two by the guard (next row); both checks stay. The relay's local path answers -32022 itself (below) |
| `initialize`, any `protocolVersion` (2025-06-18, 2025-11-25, 2024-11-05, 2026-07-28, unknown) | A result with `protocolVersion` 2025-06-18: rmcp echoes only a supported version with a handshake, else falls back from the server's default 2026-07-28 (no handshake) to the newest supported one with a handshake. This is the `initialize` rule (the server answers a version it supports; the client decides), not an error |
| `/mcp` with an `MCP-Protocol-Version` header naming any version but the two | A backstop for clients other than the relay: the daemon's guard answers HTTP 400 with the -32022 error above (`id` null) before rmcp, which alone would accept a 2024-11-05, 2025-03-26 or 2025-11-25 header on a request without `_meta` (it checks headers against every version it knows). A request without the header keeps rmcp's rule (the relay sends none before a version is known, and never on `initialize`) |

- **The relay's two paths.** Until a `/health` proof shows a daemon of another `version` (today's `forward_lists`), the relay is on its **local path**: it answers `server/discover` and `tools/list` itself, and a request whose `_meta` version is outside `SUPPORTED` gets the -32022 above from the relay, with no POST (for `server/discover` and `tools/list` at once; for any other request once its connection is proven to a daemon of the same version), and the relay keeps no such version. Once a proof shows a daemon of another version, it is on its **forwarding path** and applies no list of its own: `server/discover`, `tools/list`, `initialize` and every other message go to that daemon, which decides. The relay then keeps, as today, the version of a forwarded `initialize` result, and for a forwarded `server/discover` the request's `_meta` version only when the daemon answered with a result; later requests carry their own `_meta` version or that kept one, except `initialize`, which always omits `MCP-Protocol-Version` and negotiates from `params.protocolVersion` (on both paths; a kept header would contradict its body). So either release's relay works with the other's daemon.
- **Errors on the forwarding path.** A daemon's -32022 (rmcp's or the guard's) arrives as HTTP 400; 0.7.0 showed it as -32005, and section 10.4 passes it through.
- Claude's 2025-11-25 claims go: tests and contracts no longer name it as a MemBaton version.
- Removing 2025-06-18 later (U83) is another change: `SUPPORTED` becomes `[2026-07-28]`, and rmcp then refuses `initialize` with -32022 naming 2026-07-28, the 2026-07-28 SHOULD for a server without `initialize`.

## 5. The era each host negotiated

- **Signal: the `MCP-Protocol-Version` header of a bound `tools/call`.** The relay sets it on every forwarded request but `initialize` (section 4). The `initialize` result cannot serve: Claude never sends it, and a stateless `initialize` binds to no session or host.
- **Store: `meta`**, keys `mcp_era_claude` and `mcp_era_codex`, value `<version> <ms>`; storage.md becomes their one owner at closing (names, format, the time's meaning). The time is that of the last successful write of the host's era; it may be older than the host's last observed call, since same-era calls within 24 hours write nothing and a failed write is retried only by the next call. `Mcp::run` hands the header and the bound session's host to one `Core` function, which writes when the version differs from the one the daemon last wrote for that host or 24 hours have passed. That last write is kept in `Core`, daemon-wide (stateless HTTP builds an `Mcp` per request), empty at start, and moves only after a successful write. It takes the wall clock `w`, so tests inject it. The upsert is its own statement on the daemon's one connection, after the tool's work released it; a failure is ignored and never changes the answer, as a failed metrics insert. An unbound call or one without the header writes nothing. It is a sample, not the host's settings.
- **Doctor** adds one line per host, item `mcp`, from its read-only database connection, after the database item; it speaks of the last observed tool call and gives causes only as possibilities; `<date>` is the stored time as a UTC date. It runs no host executable and reads no host file:

| Stored value | Line |
| --- | --- |
| 2026-07-28 | `[ok] mcp: <Claude Code\|Codex>'s last observed MemBaton tool call used MCP 2026-07-28 (recorded <date>)` |
| 2025-06-18, Codex | `` [warn] mcp: Codex's last observed MemBaton tool call used MCP 2025-06-18 (recorded <date>). Possible causes: Codex's mcp_connection_sharing feature is off (in your Codex config or by a Codex default), the session reused an older connection, or another Codex fallback condition (such as Windows process containment). MemBaton works on both. If sharing is off, you may run `codex features enable mcp_connection_sharing` and start a new Codex session; for the other causes that may not change the version. MemBaton changes no Codex setting. `` |
| 2025-06-18, Claude | `[warn] mcp: Claude Code's last observed MemBaton tool call used MCP 2025-06-18 (recorded <date>), a version Claude Code did not use with MemBaton in its checks; MemBaton works on both.` |
| None, or a value that is not one of the two versions and a time | `[ok] mcp: <Claude Code\|Codex>: no MemBaton tool call observed yet` (a stored value is never printed raw) |

## 6. Spikes kept for reruns

- `spikes/host-check/era-check.ps1` (Claude Code, a logged-in terminal: the user or a herdr pane) and `flag-check.ps1` (Codex; default, `-Extra`, `-Matrix`; a marked test `CODEX_HOME` outside the repository; not under `jobrun`), with `relaylog.py`, `mcp2025.py`, `mcpstub.py`, `server.py` and `flag_query.py`. 0013 adds: `flag_query.py` prints the `mcp_era_*` values, both print the test home's doctor `mcp` lines, and `-Matrix` gains a sharing-off run that enables `mcp_connection_sharing` in the test home (its `config.toml` removed afterwards) and calls again.
- Expected: Claude discovers the two versions, never `initialize`, recorded at 2026-07-28; Codex with sharing on 2026-07-28, off 2025-06-18, after the enable run 2026-07-28.
- Rerun in this change; after a Claude Code or Codex update shown by `--version`, before the next release; when doctor shows a 2025-06-18 line; and before a change removes 2025-06-18, which needs the sharing-off runs to show `server/discover` (U83).

## 7. Measurement after release

Read only on the user's PC, reported once both hosts have a recorded era or 2 weeks have passed: doctor's two `mcp` lines; the first scheduled `audit.yml` run's outcome; the first Dependabot pull requests (number, grouping, pins still exact). Kept private.

- **Measured at closing (2026-12-10)**, on the user's PC after updating to the release with section 10, read only: Claude Code's `mcp` line is `[ok]` at 2026-07-28; Codex has no MemBaton tool call observed yet; no `mcp-refused` line. `audit.yml`'s manual run passed and no scheduled run has happened yet; there is no Dependabot pull request and no alert yet. The user closed the change without the two-week wait ([U88](../../specs/decisions.md)): the Codex era line after a real Codex MemBaton tool call and the first scheduled audit run, read from the Actions tab, are checked in 0014. Details private.

## 8. Defaults (confirmed in U84)

Decided and not listed: U82, U83 and U85.

| Item | Default |
| --- | --- |
| Versions (2) | Newest non-pre-release on crates.io when P1 runs, numbers in private evidence; one full `cargo update`; two `windows-sys` lines in the lock accepted |
| Dependabot (3.1) | Monday, Dependabot's time; one group per ecosystem, every update type; `increase`; 2 open pull requests each; no pull-request workflow; the user merges after the local proof |
| Audit (3.2) | cargo-audit pinned; `--deny warnings` (unmaintained, unsound and yanked fail too); ignores only by user decision; Windows runner; Monday 01:23 UTC and manual |
| Other `initialize` versions (4) | Answered with 2025-06-18, not refused |
| Header guard (4) | HTTP 400 with -32022 for any other `MCP-Protocol-Version` |
| Era record (5) | The header of a bound `tools/call`; two `meta` keys; rewritten on change or after 24 hours, the last write kept daemon-wide in `Core` |
| Relay paths (4, 10.4) | The relay's list only on its local path; on the forwarding path the other-version daemon decides, and its JSON-RPC errors pass through |
| Doctor (5) | `[warn]` for a 2025-06-18 era, `[ok]` otherwise; the Codex command named, never run (both confirmed by U84) |
| Version (1) | 0.7.0; 0.7.1 for section 10 |

## 9. Contracts changed at closing

storage.md (the one owner of `mcp_era_claude` and `mcp_era_codex`: names, value format, the time's meaning; no schema change), network-auth.md (MCP: the two supported versions, the `initialize` answer, the header guard, the era record, linking storage.md for the keys; MCP relay: the local and forwarding paths of section 4, Codex reaching 2026-07-28 through `mcp_connection_sharing` and falling back to 2025-06-18 `initialize` when it is off or a legacy connection is reused, the rerun rule of section 6), distribution.md (Release: the dependency rule, `dependabot.yml` and `audit.yml`, where a failed audit shows; Doctor: the `mcp` lines, linking storage.md), decisions.md (the defaults of section 8 the user confirms). From section 10: network-auth.md (the derived list and its gate, the passthrough of 10.4, the `mcp-refused` record) and distribution.md (Doctor: the refused-version lines; Release: a Dependabot rmcp update merged only after the gate).

## 10. Follow-up before closing (U85, 0.7.1)

From the pre-0014 audit (private `artifacts/0014-pre/`: `audit-codex.md` items 5 and 17, `synthesis.md` G3). No schema change, no new `meta` key or setting; hook and relay messages are unchanged, so `api` stays.

### 10.1 One derived list

- `mcp::supported()`, oldest first: every version of rmcp's `ProtocolVersion::KNOWN_VERSIONS` whose `has_initialize()` is false, plus `ProtocolVersion::V_2025_06_18` (U83's one legacy exception), computed once (`LazyLock`) from the rmcp the executable was built with; nothing is learned at run time. With the current rmcp it is 2025-06-18 and 2026-07-28, so 0.7.1 serves what 0.7.0 does. `mcp::is_supported` checks against it.
- Its only users go through it: `supported_protocol_versions` (so rmcp's discover, `initialize` negotiation and per-request -32022), `discover_result`, the -32022 `data.supported`, the daemon guard, the relay's local path and doctor's check of a stored value.
- No date is written in MemBaton's code: the relay adds `Mcp-Method` and `Mcp-Name` from `ProtocolVersion::STANDARD_HEADERS` on (replacing `MODERN`); result shaping in `mcp.rs` and doctor's `[ok]`/`[warn]` choose by `has_initialize()` (without it: modern, `[ok]`; with it: legacy, `[warn]` worded as section 5, naming the version).
- A version rmcp adds or drops changes the list only in a release built with that rmcp, after 10.2 passed.

### 10.2 Conformance gate

- Tests iterate over `mcp::supported()`, never a written list, so an rmcp update that adds a version passes them for it before its Dependabot pull request is merged: the relay's local `server/discover` and `tools/list` equal the daemon's at the version; `tools/list` results carry cache hints exactly when it has no `initialize`, `server/discover` results always (rmcp sets them as required fields); a `tools/call` through the relay to the real daemon is bound, with `MCP-Protocol-Version` the version and `Mcp-Method` exactly from `STANDARD_HEADERS` on; `initialize` with a listed legacy version answers it, with a modern one 2025-06-18; the guard passes it.
- Tripwire (unit test): the list holds `ProtocolVersion::LATEST`, every `KNOWN_VERSIONS` member without `initialize`, and exactly one with it, 2025-06-18; every other `KNOWN_VERSIONS` member is refused by the relay's local path and the guard. A failure is answered by reviewing rmcp's notes and the relay and changing this spec first, never by relaxing the test.

### 10.3 Refused versions in doctor

- A refusal is the relay's local -32022 (host: its `--host`) or the guard's (host by [scope-session.md](../../specs/scope-session.md)'s rule: `X-MemBaton-Host-Process` present is Claude Code, else Codex).
- Record: one `hook.log` line, `what` `mcp-refused`, cause the requested version when it is `YYYY-MM-DD` in ASCII digits, else `not-a-date`; nothing else of the request. Not `meta`: the relay opens no database and refuses `server/discover` before any daemon answers; the log is bounded by rotation, carries time and host, and doctor already reads its recent end; so no database write is added.
- Doctor takes the newest `mcp-refused` line per host from what it reads (the last 256 KB, 7 days), item `mcp`, after that host's era line; the raw cause is never printed, and without a line there is none:
  - a date after every supported version: `` [warn] mcp: <Claude Code|Codex> asked for MCP <v> on <date>, which this MemBaton does not support (it serves <list>; the host may have retried with one); a MemBaton release built for it adds it, so run `membaton update` later. ``
  - another date: `[warn] mcp: <host> asked for MCP <v> on <date>, a version this MemBaton does not serve (it serves <list>).`
  - `not-a-date` or any other cause: `[warn] mcp: <host> asked for an MCP version that is not a date on <date>.`

### 10.4 Forwarded errors pass through

- Replaces section 4's "Errors on the forwarding path". A non-2xx answer passes through only when its body is one JSON-RPC error response: an object with `jsonrpc` "2.0", an `error` object (integer `code`, string `message`, optional `data`) and no top-level `result` or `method`; its `id` may be anything, `null` included (the guard's). The host gets that `code`, `message` and `data` unchanged under its own request id; a notification gets nothing. It is not logged as a relay failure. -32005 stays for transport failures, other bodies (with the status and 200 characters, as today) and a 200 answer that is not JSON. The relay never resends.
- So a host that a daemon of another version refuses gets -32022 with that daemon's `data.supported` and can retry.
