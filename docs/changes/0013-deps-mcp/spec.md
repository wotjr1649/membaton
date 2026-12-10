# 0013 Dependencies and MCP: Spec

- Status: revised after spec audit 1 (HOLD), for its re-check (U66). Section 8 lists the defaults taken without a user decision; the decisions it builds on are U82 to U84.
- Relies on: [network-auth.md](../../specs/network-auth.md) (MCP, MCP relay), [scope-session.md](../../specs/scope-session.md) (binding), [storage.md](../../specs/storage.md) (`meta`), [distribution.md](../../specs/distribution.md) (Release, Doctor), [decisions.md](../../specs/decisions.md) (U15, U24, U66, U82 to U84).
- Crate, tool and host version numbers stay in the private evidence (`artifacts/0013-deps/`: `analysis.md`, `dep-trial.md`, the spike records), as AGENTS.md requires; this spec names releases by their role ("the newest release").

## 1. What 0013 builds

Scope: [intent.md](intent.md); procedure: [plan.md](plan.md).

Four direct dependencies move, two GitHub files are added, the MCP server supports two protocol versions instead of five, and the daemon records which one each host used. No schema change (two `meta` keys), no new setting, no new CLI command, no new product dependency. Hook and relay messages are unchanged, so `api` stays and a relay of 0.6.0 keeps working with the new daemon. Version 0.7.0, released only when the user says so.

## 2. Dependencies

- **Rule.** Every direct dependency in `Cargo.toml` is at its newest non-pre-release version on crates.io, kept as an exact `=` pin. P1 checks each again (`cargo search`, `cargo info`) and records the versions and the date in private evidence; a release newer than the one recorded on 2026-12-10 is taken, and this spec changes first only if it brings an API change.
- **What moves.** `serde` (its pinned release is yanked, so `cargo update` fails until the pin moves), `serde_json`, `rmcp` and `windows-sys`. `axum`, `clap`, `dunce`, `hmac`, `schemars`, `rusqlite`, `sha2`, `tokio` and `unicode-normalization` are already at their newest. There are no dev- or build-dependencies.
- **Lock refresh.** After the pins move, one plain `cargo update` takes every transitive package to its newest compatible release; `Cargo.toml` and `Cargo.lock` change in one commit. The trial (below) moved 25 packages; `matchit` stays behind because `axum` bounds it. From now on: a dependency change made by hand ends with a full `cargo update`; a Dependabot pull request keeps its own lock change; release builds stay `--locked`.
- **windows-sys.** Its newest release is the windows-rs release in which all windows-rs crates share one version. Its notes: bindings regenerated on the same metadata baseline, Rust 2024, a newer minimum Rust (below the local toolchain); `windows-link` still links `raw-dylib`. For this codebase:
  - all 17 features listed in `Cargo.toml` exist under the same names;
  - every function, constant and structure `src/` and `tests/` import has the same signature and value; the generated text differs only in literal suffixes and spacing (`8u32` becomes `8`);
  - so no call site changes. A trial on a temporary copy of HEAD with the four pins moved and the lock refreshed passed `cargo check --all-targets` and `cargo clippy --all-targets` without an error or a warning (`dep-trial.md`).
  - `mio`, `socket2` and `tokio` keep the previous `windows-sys` line, so the lock holds both lines until they move (accepted; Dependabot shows when).
- **rmcp.** Its newest release holds fixes only. Those that reach MemBaton: a `tools/call` whose `arguments` is `null` is refused with -32602; `logging/setLevel` outside the legacy lifecycle and unissued list cursors are refused (MemBaton uses neither). The protocol-version API of section 4 (`ServerHandler::supported_protocol_versions`, `initialize` negotiation, `KNOWN_VERSIONS`, `ErrorData::unsupported_protocol_version`) is unchanged between the two releases.
- **Proof.** `windows-sys` reaches the start paths (`src/ensure.rs`, `src/setup.rs`, `src/upgrade.rs`, `src/proc.rs`) and section 4 changes `src/daemon.rs` and `src/mcp.rs`, so all of these must pass: full `cargo test` and `cargo clippy --all-targets` without warnings; the `#[ignore]`d load tests; `python -I scripts/run_breakaway_tests.py` and host-check set c8 from a plain terminal outside `jobrun` (U24); at release, the workflow's `--locked` build and tests.

## 3. Detection on GitHub

### 3.1 `.github/dependabot.yml`

```yaml
version: 2
updates:
  - package-ecosystem: cargo
    directory: "/"
    schedule:
      interval: weekly
      day: monday
    versioning-strategy: increase
    open-pull-requests-limit: 2
    groups:
      cargo:
        patterns: ["*"]
  - package-ecosystem: github-actions
    directory: "/"
    schedule:
      interval: weekly
      day: monday
    open-pull-requests-limit: 2
    groups:
      actions:
        patterns: ["*"]
```

- **Exact pins.** With `increase`, Dependabot's Cargo updater rewrites an exact requirement `=a` to `=b`, keeping the operator (dependabot-core's Cargo requirements updater), so pins stay exact and the lock moves with them.
- **Grouping.** One pull request per ecosystem per week, every update type (0.x and major bumps included); `github-actions` updates the SHA pins and their version comments in both workflows at once.
- **Limits.** At most 2 open version-update pull requests per ecosystem (one grouped, one room for a split when a group cannot be built). Security-update pull requests come from the repository setting the user turned on (U84) and have GitHub's own fixed limit; this file does not change them.
- **A pull request is a report, not a gate.** No workflow runs on pull requests; the user merges one only after section 2's proof passed locally on its branch (Cargo) or after reading the action's release notes and a manual run of `audit.yml` on the branch (Actions).

### 3.2 `.github/workflows/audit.yml`

```yaml
# Weekly RustSec and yanked-crate check of Cargo.lock (0013 spec section 3.2). Read-only: no build, cache, artifact or push.
name: audit

on:
  schedule:
    - cron: '23 1 * * 1'
  workflow_dispatch:

permissions: {}

concurrency:
  group: audit
  cancel-in-progress: false

jobs:
  audit:
    runs-on: windows-latest
    timeout-minutes: 30
    permissions:
      contents: read
    defaults:
      run:
        shell: pwsh
    steps:
      - uses: actions/checkout@<release.yml's SHA> # <its version comment>
        with:
          persist-credentials: false
      - name: Toolchain
        run: rustup toolchain install stable --profile minimal --no-self-update && rustup default stable
      - name: cargo-audit
        run: cargo install cargo-audit --version =<newest> --locked
      - name: Audit
        run: cargo audit --deny warnings
```

- **The release.yml rules it matches** ([distribution.md](../../specs/distribution.md), Release): GitHub-hosted Windows runner, `pwsh`, SHA-pinned actions with a version comment (the same checkout pin as `release.yml`, so one Dependabot pull request moves both), `permissions: {}` at the top and the least per job (`contents: read`), `persist-credentials: false`, the same toolchain step, no cache, no push, no secret. It differs only in its triggers (weekly, Monday 01:23 UTC, plus manual) and in building nothing.
- **Tool.** cargo-audit, RustSec's own checker: it reads only `Cargo.lock`, needs no configuration and checks every package of every target. It is installed from crates.io pinned with `=` and `--locked`; Dependabot cannot see that pin, so it moves by hand in a later change. (cargo-deny would need a `deny.toml` for checks not asked for.)
- **Fails on** a vulnerability, and with `--deny warnings` also on an unmaintained, unsound or yanked package. A finding is fixed by a normal change; ignoring one needs `.cargo/audit.toml` (`[advisories] ignore = ["RUSTSEC-…"]`, each with a one-line reason) and the user's decision. A failed run stays visible under the repository's Actions tab (workflow `audit`); an e-mail or web notice of a failed scheduled run depends on the account's Actions notification settings and goes to the account that last changed the schedule, so it is not guaranteed. No secret, permission or service is added for notices. In the trial the same command passed on the refreshed lock and failed on today's (the yanked `serde`), so the first scheduled run is green only after section 2 lands.

## 4. MCP protocol versions (U83)

- One list in `src/mcp.rs`: `SUPPORTED = [2025-06-18, 2026-07-28]` (oldest first, as rmcp orders). `impl ServerHandler for Mcp` overrides `supported_protocol_versions` to return it, and `discover_result` (the relay's local answer) is built from it instead of `ProtocolVersion::KNOWN_VERSIONS`. `StreamableHttpServerConfig` is unchanged (`with_legacy_session_mode(false)`, `with_json_response(true)`, `stateless_protocol_metadata_required` false, which Codex's 2025-06-18 calls without `_meta` need).

| What arrives at the relay or the daemon | Answer |
| --- | --- |
| `server/discover` | `supportedVersions`: `["2025-06-18", "2026-07-28"]` (today five, 2024-11-05 to 2026-07-28) |
| A request whose `_meta` version is 2026-07-28 or 2025-06-18 | Served as today |
| `server/discover` or a request whose `_meta` version is any other | JSON-RPC -32022 "Unsupported protocol version", `data`: `{"requested": v, "supported": ["2025-06-18", "2026-07-28"]}`: the 2026-07-28 rule that names the supported versions, so a client re-offers from the list. In the daemon it comes from rmcp's handler, after the HTTP checks: a request whose `_meta` version has no matching header is refused first by rmcp's transport (HTTP 400, -32020 header mismatch), and a matching header outside the two by the guard (next row); both checks stay. The relay's local path answers -32022 itself (below) |
| `initialize`, any `protocolVersion` (2025-06-18, 2025-11-25, 2024-11-05, 2026-07-28, unknown) | A result with `protocolVersion` 2025-06-18: rmcp echoes only a supported version with a handshake, else falls back from the server's default 2026-07-28 (no handshake) to the newest supported one with a handshake. This is the `initialize` rule (the server answers a version it supports; the client decides), not an error |
| `/mcp` with an `MCP-Protocol-Version` header naming any version but the two | A backstop for clients other than the relay: the daemon's guard answers HTTP 400 with the -32022 error above (`id` null) before rmcp, which alone would accept a 2024-11-05, 2025-03-26 or 2025-11-25 header on a request without `_meta` (it checks headers against every version it knows). A request without the header keeps rmcp's rule (the relay sends none before a version is known, and never on `initialize`) |

- **The relay's two paths.** Until a `/health` proof shows a daemon of another `version` (today's `forward_lists`), the relay is on its **local path**: it answers `server/discover` and `tools/list` itself, and a request whose `_meta` version is outside `SUPPORTED` gets the -32022 above from the relay, with no POST (for `server/discover` and `tools/list` at once; for any other request once its connection is proven to a daemon of the same version), and the relay keeps no such version. Once a proof shows a daemon of another version, it is on its **forwarding path** and applies no list of its own: `server/discover`, `tools/list`, `initialize` and every other message go to that daemon, which decides. The relay then keeps, as today, the version of a forwarded `initialize` result, and for a forwarded `server/discover` the request's `_meta` version only when the daemon answered with a result; later requests carry their own `_meta` version or that kept one, except `initialize`, which always omits `MCP-Protocol-Version` and negotiates from `params.protocolVersion` (on both paths; a kept header would contradict its body). So either release's relay works with the other's daemon.
- **Errors on the forwarding path.** A daemon's -32022 (rmcp's or the guard's) arrives as HTTP 400, which the relay shows, as for any HTTP error, as -32005 with the body's first 200 characters ([network-auth.md](../../specs/network-auth.md)). That is expected and unchanged in 0013; only the local path gives a bare -32022.
- Claude's 2025-11-25 claims go: tests and contracts no longer name it as a MemBaton version.
- Removing 2025-06-18 later (U83) is another change: `SUPPORTED` becomes `[2026-07-28]`, and rmcp then refuses `initialize` with -32022 naming 2026-07-28, the 2026-07-28 SHOULD for a server without `initialize`.

## 5. The era each host negotiated

- **Signal: the `MCP-Protocol-Version` header of a bound `tools/call`.** The relay sets it on every forwarded request but `initialize` (spec 4), from the request's `_meta` or from the version a forwarded `initialize` negotiated ([network-auth.md](../../specs/network-auth.md)). The `initialize` result cannot serve: Claude never sends `initialize` to MemBaton, the relay answers `server/discover` and `tools/list` itself, and a stateless `initialize` carries nothing that binds it to a session or host. A tool call is where host and version meet.
- **Store: `meta`**, keys `mcp_era_claude` and `mcp_era_codex`, value `<version> <ms>`; storage.md becomes their one owner at closing (names, format, the time's meaning). The time is that of the last successful write of the host's era; it may be older than the host's last observed call, since same-era calls within 24 hours write nothing and a failed write is retried only by the next call. `Mcp::run` hands the header and the bound session's host ([scope-session.md](../../specs/scope-session.md)) to one `Core` function, which writes when the version differs from the one the daemon last wrote for that host or 24 hours have passed since. The last write per host is kept in `Core`, daemon-wide (stateless HTTP builds a new `Mcp` for every request), empty at start, so the first call after a start writes; it changes only after a successful write, so a failed write is retried by the next call. It takes the wall clock `w`, so tests inject it. The upsert is its own statement on the daemon's one connection, after the tool's work released it; a failure is ignored and never changes the answer, as a failed metrics insert. An unbound call or one without the header writes nothing. The value is a sample, not the host's current settings. Not daemon memory alone, since doctor runs without the daemon.
- **Doctor** adds one line per host, item `mcp`, from its read-only database connection, after the database item; it speaks of the last observed tool call and gives causes only as possibilities; `<date>` is the stored time as a UTC date. It runs no host executable and reads no host file:

| Stored value | Line |
| --- | --- |
| 2026-07-28 | `[ok] mcp: <Claude Code\|Codex>'s last observed MemBaton tool call used MCP 2026-07-28 (recorded <date>)` |
| 2025-06-18, Codex | `` [warn] mcp: Codex's last observed MemBaton tool call used MCP 2025-06-18 (recorded <date>). Possible causes: Codex's mcp_connection_sharing feature is off (in your Codex config or by a Codex default), the session reused an older connection, or another Codex fallback condition (such as Windows process containment). MemBaton works on both. If sharing is off, you may run `codex features enable mcp_connection_sharing` and start a new Codex session; for the other causes that may not change the version. MemBaton changes no Codex setting. `` |
| 2025-06-18, Claude | `[warn] mcp: Claude Code's last observed MemBaton tool call used MCP 2025-06-18 (recorded <date>), a version Claude Code did not use with MemBaton in its checks; MemBaton works on both.` |
| None, or a value that is not one of the two versions and a time | `[ok] mcp: <Claude Code\|Codex>: no MemBaton tool call observed yet` (a stored value is never printed raw) |

## 6. Spikes kept for reruns

- `spikes/host-check/era-check.ps1` (Claude Code; a terminal where Claude is logged in, run by the user or in a herdr pane) and `spikes/host-check/flag-check.ps1` (Codex; default runs, `-Extra`, `-Matrix`; a marked test `CODEX_HOME` outside the repository; not under `jobrun`), with their helpers `relaylog.py`, `mcp2025.py`, `mcpstub.py`, `server.py` and `flag_query.py`.
- In 0013 they gain: `flag_query.py` prints the two `mcp_era_*` values; both scripts print the test home's `membaton doctor` `mcp` lines; `flag-check.ps1 -Matrix` gains one run with sharing off that then runs `codex features enable mcp_connection_sharing` in the test home (its `config.toml` removed afterwards, as the flag runs do) and calls again in a new session.
- Expected now: era1 sees `supportedVersions` of the two versions and no `initialize`, and records Claude at 2026-07-28; Codex runs with sharing on record 2026-07-28, with sharing off 2025-06-18; the enable run returns to 2026-07-28.
- Rerun: in this change (plan P6); after a Claude Code or Codex update shown by `--version`, before the next MemBaton release; when doctor on the user's PC shows a 2025-06-18 line; and before any change removes 2025-06-18, which needs the sharing-off runs to show `server/discover` (U83).

## 7. Measurement after release

Read only on the user's PC, reported once both hosts have a recorded era or 2 weeks have passed: doctor's two `mcp` lines; the first scheduled `audit.yml` run's outcome; the first Dependabot pull requests (number, grouping, pins still exact). Kept private.

## 8. Defaults (confirmed in U84)

Decided and not listed: no Codex feature offer, 2026-07-28 as the default, `initialize` only at 2025-06-18, the Claude 2025-11-25 claims removed, the era recorded and shown with the reason and the official command, the spikes rerun after host updates (U83); every dependency at its newest with exact pins, Dependabot for Cargo and GitHub Actions weekly, a weekly read-only advisory and yanked check (U82).

| Item | Default |
| --- | --- |
| Versions (2) | Newest non-pre-release on crates.io when P1 runs, numbers in private evidence; one full `cargo update`; two `windows-sys` lines in the lock accepted |
| Dependabot (3.1) | Monday, Dependabot's time; one group per ecosystem, every update type; `increase`; 2 open pull requests each; no pull-request workflow; the user merges after the local proof |
| Audit (3.2) | cargo-audit pinned; `--deny warnings` (unmaintained, unsound and yanked fail too); ignores only by user decision; Windows runner; Monday 01:23 UTC and manual |
| Other `initialize` versions (4) | Answered with 2025-06-18, not refused |
| Header guard (4) | HTTP 400 with -32022 for any other `MCP-Protocol-Version` |
| Era record (5) | The header of a bound `tools/call`; two `meta` keys; rewritten on change or after 24 hours, the last write kept daemon-wide in `Core` |
| Relay paths (4) | The relay's list only on its local path; on the forwarding path the other-version daemon decides, and its errors show as -32005 |
| Doctor (5) | `[warn]` for a 2025-06-18 era, `[ok]` otherwise; the Codex command named, never run (both confirmed by U84) |
| Version (1) | 0.7.0 |

## 9. Contracts changed at closing

storage.md (the one owner of `mcp_era_claude` and `mcp_era_codex`: names, value format, the time's meaning; no schema change), network-auth.md (MCP: the two supported versions, the `initialize` answer, the header guard, the era record, linking storage.md for the keys; MCP relay: the local and forwarding paths of section 4, Codex reaching 2026-07-28 through `mcp_connection_sharing` and falling back to 2025-06-18 `initialize` when it is off or a legacy connection is reused, the rerun rule of section 6), distribution.md (Release: the dependency rule, `dependabot.yml` and `audit.yml`, where a failed audit shows; Doctor: the `mcp` lines, linking storage.md), decisions.md (the defaults of section 8 the user confirms).
