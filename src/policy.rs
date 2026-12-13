//! Lifetime rules (spec sections 5-7): the clock rule, decision and checkpoint writes,
//! supersede, `event_id` retransmission, forget and restore, purge, tombstones, prune and eviction.
//! Every time is integer UTC milliseconds; the caller passes the wall clock `w`, so tests inject it.

use crate::language::Language;
use crate::redact::{self, Opts};
use crate::sanitize::{self, CheckpointFields, Excess};
use crate::scope::{GitState, sha256_hex};
use crate::settings::{Cap, Loaded, Settings};
use crate::{db, search};
use rusqlite::{Connection, OptionalExtension, ToSql, Transaction, TransactionBehavior, named_params, params};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 24 * HOUR;
/// The fixed absolute limit of a decision chain.
pub const DECISION_ABS_LIMIT: i64 = 365 * DAY;
/// `metrics`, `summary_log` and `session` rows older than this are pruned.
pub const AUX_RETENTION: i64 = 30 * DAY;
pub const USER_DECISION: &str = "This decision was entered through the CLI; change it with the CLI.";
pub const FORGOTTEN_TOPIC: &str = "forgotten topic";
/// `source_ids` of a checkpoint holds at most this many ids (section 15).
pub const MAX_SOURCES: usize = 50;

pub fn ms(d: Duration) -> i64 {
    d.as_millis() as i64
}

/// The real wall clock (`w` of the clock rule). Debug builds add `MEMBATON_TEST_CLOCK_OFFSET_MS` (section 10).
pub fn wall_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64) + test_offset()
}

fn test_offset() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        if !cfg!(debug_assertions) {
            return 0;
        }
        std::env::var("MEMBATON_TEST_CLOCK_OFFSET_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
    })
}

// ---- seq ----

/// Issues the next value of `meta.next_seq` (memory rows and `session.hook_seq`). Never decreases.
pub fn next_seq(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "UPDATE meta SET v = CAST(v AS INTEGER) + 1 WHERE k='next_seq' RETURNING CAST(v AS INTEGER) - 1",
        [],
        |r| r.get(0),
    )
}

/// The largest seq issued so far.
pub fn max_seq(conn: &Connection) -> rusqlite::Result<i64> {
    Ok(meta_i64(conn, "next_seq")?.unwrap_or(1) - 1)
}

// ---- clock rule (section 6 item 7) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    /// The `:now` of reads and writes.
    pub now: i64,
    /// `high_water_ms` after this call. While a forward jump is pending it stays behind `now`, and
    /// the rejection checks judge user heads and tombstones against it.
    pub hw: i64,
    /// A jump is pending (not accepted yet): physical deletion waits.
    pub jump: bool,
}

fn meta_i64(conn: &Connection, k: &str) -> rusqlite::Result<Option<i64>> {
    Ok(db::meta_get(conn, k)?.and_then(|v| v.parse().ok()))
}

fn meta_put(conn: &Connection, k: &str, v: Option<i64>) -> rusqlite::Result<()> {
    match v {
        Some(v) => conn.execute(
            "INSERT INTO meta(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            params![k, v.to_string()],
        )?,
        None => conn.execute("DELETE FROM meta WHERE k=?1", [k])?,
    };
    Ok(())
}

/// Obtains `:now` from the wall clock `w` and records the clock state. Called on every read,
/// write and prune.
pub fn clock(conn: &Connection, w: i64) -> rusqlite::Result<Now> {
    clock_rule(conn, w, false)
}

/// `membaton prune`: like `clock`, but a pending jump is accepted at once (with the same hold).
pub fn accept_jump(conn: &Connection, w: i64) -> rusqlite::Result<Now> {
    clock_rule(conn, w, true)
}

fn clock_rule(conn: &Connection, w: i64, force: bool) -> rusqlite::Result<Now> {
    let mut hw = meta_i64(conn, "high_water_ms")?.unwrap_or(w);
    let mut since = meta_i64(conn, "jump_since_ms")?;
    let mut last = meta_i64(conn, "jump_last_w_ms")?;
    let mut now;
    if (w - hw).abs() <= DAY {
        // normal: a small backward step does not revive expired items; a jump state clears
        hw = hw.max(w);
        now = hw;
        (since, last) = (None, None);
    } else {
        now = w.max(hw); // forward: w; backward: hw
        let restart = match (since, last) {
            (Some(_), Some(l)) => w - l > DAY || w < l - HOUR,
            _ => true,
        };
        if restart {
            since = Some(w);
        }
        last = Some(w);
        if force || since.is_some_and(|s| w - s >= HOUR) {
            hw = w;
            now = w;
            (since, last) = (None, None);
            meta_put(conn, "prune_hold_until_ms", Some(w + DAY))?;
        }
    }
    meta_put(conn, "high_water_ms", Some(hw))?;
    meta_put(conn, "jump_since_ms", since)?;
    meta_put(conn, "jump_last_w_ms", last)?;
    Ok(Now { now, hw, jump: since.is_some() })
}

// ---- rows and the one recall path ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Entered through the CLI.
    User,
    /// Arrived through MCP.
    Agent,
}

impl Trust {
    pub fn as_str(self) -> &'static str {
        match self {
            Trust::User => "user",
            Trust::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: i64,
    pub seq: i64,
    pub project_id: String,
    pub worktree_id: Option<String>,
    pub kind: String,
    pub topic_key: Option<String>,
    pub title: String,
    pub body: String,
    pub trust: String,
    pub state: String,
    pub forgotten_from: Option<String>,
    pub forget_root_id: Option<i64>,
    pub revision: i64,
    pub chain_created_ms: i64,
    pub host: String,
    pub session_id: Option<String>,
    pub event_id: Option<String>,
    pub payload_sha: Option<String>,
    pub branch: Option<String>,
    pub head_sha: Option<String>,
    pub evidence: Option<String>,
    pub occurred_ms: i64,
    pub verified_ms: i64,
    pub created_ms: i64,
    pub expires_ms: i64,
    pub state_changed_ms: Option<i64>,
    /// Set by a retire (0012 spec 4): the row is `superseded` without a cascade.
    pub retired_ms: Option<i64>,
}

const COLS: &str = "m.id, m.seq, m.project_id, m.worktree_id, m.kind, m.topic_key, m.title, m.body, m.trust, m.state,
  m.forgotten_from, m.forget_root_id, m.revision, m.chain_created_ms, m.host, m.session_id, m.event_id, m.payload_sha,
  m.branch, m.head_sha, m.evidence, m.occurred_ms, m.verified_ms, m.created_ms, m.expires_ms, m.state_changed_ms, m.retired_ms";

/// `COLS` without the body: the management paths (forget, purge, restore) read a whole chain or cascade, so they take
/// what they decide on and never collect the bodies of a range (0018 spec 6). `Row.body` is empty in these rows.
const META: &str = "m.id, m.seq, m.project_id, m.worktree_id, m.kind, m.topic_key, m.title, '' AS body, m.trust, m.state,
  m.forgotten_from, m.forget_root_id, m.revision, m.chain_created_ms, m.host, m.session_id, m.event_id, m.payload_sha,
  m.branch, m.head_sha, m.evidence, m.occurred_ms, m.verified_ms, m.created_ms, m.expires_ms, m.state_changed_ms, m.retired_ms";

#[cfg(debug_assertions)]
thread_local! {
    static BUILT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Debug builds count the rows (and list lines) this thread has built from the database, so a test can assert how many
/// a read held (0018 P5). Release builds count nothing and return 0.
pub fn rows_built() -> u64 {
    #[cfg(debug_assertions)]
    return BUILT.with(std::cell::Cell::get);
    #[cfg(not(debug_assertions))]
    0
}

pub(crate) fn built(n: u64) {
    #[cfg(debug_assertions)]
    BUILT.with(|c| c.set(c.get() + n));
    #[cfg(not(debug_assertions))]
    let _ = n;
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    built(1);
    Ok(Row {
        id: r.get(0)?,
        seq: r.get(1)?,
        project_id: r.get(2)?,
        worktree_id: r.get(3)?,
        kind: r.get(4)?,
        topic_key: r.get(5)?,
        title: r.get(6)?,
        body: r.get(7)?,
        trust: r.get(8)?,
        state: r.get(9)?,
        forgotten_from: r.get(10)?,
        forget_root_id: r.get(11)?,
        revision: r.get(12)?,
        chain_created_ms: r.get(13)?,
        host: r.get(14)?,
        session_id: r.get(15)?,
        event_id: r.get(16)?,
        payload_sha: r.get(17)?,
        branch: r.get(18)?,
        head_sha: r.get(19)?,
        evidence: r.get(20)?,
        occurred_ms: r.get(21)?,
        verified_ms: r.get(22)?,
        created_ms: r.get(23)?,
        expires_ms: r.get(24)?,
        state_changed_ms: r.get(25)?,
        retired_ms: r.get(26)?,
    })
}

fn rows(conn: &Connection, where_: &str, args: &[&dyn ToSql]) -> rusqlite::Result<Vec<Row>> {
    rows_by(conn, "", where_, args, "ORDER BY m.seq")
}

/// `rows` without the bodies (`META`), for a chain or cascade of unbounded size.
fn meta_rows(conn: &Connection, where_: &str, args: &[&dyn ToSql]) -> rusqlite::Result<Vec<Row>> {
    let mut st = conn.prepare_cached(&format!("SELECT {META} FROM memory m WHERE {where_} ORDER BY m.seq"))?;
    st.query_map(args, row)?.collect()
}

/// `rows` with its own tail (ORDER BY and LIMIT), for the bounded reads.
fn rows_by(conn: &Connection, via: &str, where_: &str, args: &[&dyn ToSql], tail: &str) -> rusqlite::Result<Vec<Row>> {
    let mut st = conn.prepare_cached(&format!("SELECT {COLS} FROM memory m {via} WHERE {where_} {tail}"))?;
    st.query_map(args, row)?.collect()
}

/// The one recall path (section 6 item 1): id lookup, injection, delta and the checkpoint source
/// check all read through here. `cond` adds conditions with parameters from `?3`. Ascending `seq`.
pub fn live(conn: &Connection, project: &str, now: i64, cond: &str, args: &[&dyn ToSql]) -> rusqlite::Result<Vec<Row>> {
    let mut all: Vec<&dyn ToSql> = vec![&now, &project];
    all.extend_from_slice(args);
    rows(conn, &format!("m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND ({cond})"), &all)
}

/// `live` with its own ORDER BY and LIMIT (`tail`, for example `ORDER BY m.seq DESC LIMIT 1`), so a read that needs a few rows
/// of a large scope never builds the rest (0018 spec 6). The same predicate and the same parameter numbers as `live`.
/// `via` is `INDEXED BY <partial index>` or empty: a bounded read names the ordered index its order needs, so its work does not
/// depend on the planner's statistics of the day (a skewed project made the planner sort the live rows of the whole project).
pub fn live_by(conn: &Connection, via: &str, project: &str, now: i64, cond: &str, args: &[&dyn ToSql], tail: &str) -> rusqlite::Result<Vec<Row>> {
    let mut all: Vec<&dyn ToSql> = vec![&now, &project];
    all.extend_from_slice(args);
    rows_by(conn, via, &format!("m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND ({cond})"), &all, tail)
}

/// How many rows `live` would return, without building them.
pub fn live_count(conn: &Connection, via: &str, project: &str, now: i64, cond: &str, args: &[&dyn ToSql]) -> rusqlite::Result<i64> {
    let mut all: Vec<&dyn ToSql> = vec![&now, &project];
    all.extend_from_slice(args);
    conn.prepare_cached(&format!("SELECT count(*) FROM memory m {via} WHERE m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND ({cond})"))?
        .query_row(all.as_slice(), |r| r.get(0))
}

/// Any row of the project regardless of state: CLI management paths only.
pub fn row_any(conn: &Connection, project: &str, id: i64) -> rusqlite::Result<Option<Row>> {
    Ok(rows(conn, "m.project_id = ?1 AND m.id = ?2", &[&project, &id])?.pop())
}

/// `membaton list` (0005 spec section 2): the project's rows newest `seq` first, with `:now`. Without `all` the
/// rows recall sees; with it every row still in the database.
pub fn list(conn: &Connection, project: &str, all: bool, w: i64) -> rusqlite::Result<(i64, Vec<Row>)> {
    let now = clock(conn, w)?.now;
    let mut v = if all { rows(conn, "m.project_id = ?1", &[&project])? } else { live(conn, project, now, "1", &[])? };
    v.reverse();
    Ok((now, v))
}

/// One line of `membaton list`: the columns the listing shows, never the body (0018 spec 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    pub id: i64,
    pub seq: i64,
    pub kind: String,
    pub state: String,
    pub title: String,
    pub trust: String,
    pub revision: i64,
    pub expires_ms: i64,
    pub forget_root_id: Option<i64>,
    pub retired: bool,
    /// `restorable_until` of a forgotten or retired row, before the comparison with `now`.
    pub restorable_until: Option<i64>,
}

/// The statement of one list page. The unary plus keeps the planner off `memory_live`, which would sort every live row of the
/// project below the cursor for each page; the walk goes down the unique `seq` index from the cursor and stops at the page, so
/// a whole walk reads each row of the table once, and a page costs the rows it passes, not the project's rows.
pub fn list_page_sql(all: bool) -> String {
    let live = if all { "" } else { " AND +m.state = 'active' AND +m.expires_ms > ?4" };
    format!(
        "SELECT m.id, m.seq, m.kind, m.state, m.title, m.trust, m.revision, m.expires_ms, m.forget_root_id, m.retired_ms, m.state_changed_ms, m.created_ms
         FROM memory m WHERE +m.project_id = ?1 AND m.seq < ?2{live} ORDER BY m.seq DESC LIMIT ?3"
    )
}

/// One page of the list: at most `limit` rows with `seq < before` (all of them when None) in descending `seq`, and whether
/// more follow. The read takes one extra projected row to know, never the full list, and without `all` only the rows
/// recall sees. Returns `now` too.
pub fn list_page(conn: &Connection, project: &str, all: bool, w: i64, before: Option<i64>, limit: usize, s: &Settings) -> rusqlite::Result<(i64, Vec<ListRow>, bool)> {
    let now = clock(conn, w)?.now;
    let mut st = conn.prepare_cached(&list_page_sql(all))?;
    let (before, take) = (before.unwrap_or(i64::MAX), limit as i64 + 1);
    let args: &[&dyn ToSql] = if all { &[&project, &before, &take] } else { &[&project, &before, &take, &now] };
    let mut rows: Vec<ListRow> = st
        .query_map(args, |r| {
            built(1);
            let (state, retired_ms, root): (String, Option<i64>, Option<i64>) = (r.get(3)?, r.get(9)?, r.get(8)?);
            let (changed, created, expires): (Option<i64>, i64, i64) = (r.get(10)?, r.get(11)?, r.get(7)?);
            Ok(ListRow {
                id: r.get(0)?,
                seq: r.get(1)?,
                kind: r.get(2)?,
                title: r.get(4)?,
                trust: r.get(5)?,
                revision: r.get(6)?,
                expires_ms: expires,
                forget_root_id: root,
                retired: state == "superseded" && retired_ms.is_some(),
                restorable_until: restore_deadline(&state, retired_ms, root, changed, created, expires, s),
                state,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok((now, rows, more))
}

/// When prune may delete a forgotten or retired row and restore stops: `min(state_changed_ms, expires_ms) + retention.grace`;
/// None for a limit eviction (no root), which is never restored, and for a row neither forgotten by a root nor retired.
pub fn restorable_until(r: &Row, s: &Settings) -> Option<i64> {
    restore_deadline(&r.state, r.retired_ms, r.forget_root_id, r.state_changed_ms, r.created_ms, r.expires_ms, s)
}

fn restore_deadline(state: &str, retired_ms: Option<i64>, root: Option<i64>, changed: Option<i64>, created: i64, expires: i64, s: &Settings) -> Option<i64> {
    let retired = state == "superseded" && retired_ms.is_some();
    // reading: a row without state_changed_ms counts from created_ms, as prune does
    (root.is_some() || retired).then(|| changed.unwrap_or(created).min(expires) + ms(s.retention_grace))
}

/// `memory_get`: a live row of the bound project and its copied source titles.
pub fn get(conn: &Connection, project: &str, id: i64, w: i64) -> rusqlite::Result<Option<(Row, Sources)>> {
    let now = clock(conn, w)?.now;
    let Some(r) = live(conn, project, now, "m.id = ?3", &[&id])?.pop() else { return Ok(None) };
    let titles = source_titles(conn, id)?;
    Ok(Some((r, titles)))
}

/// The visibility selections of 0017 spec 4 as narrow relations of (id, project_id, worktree_id, expires_ms), so doctor and the
/// session-start notices use one definition. Named parameters: `:now`, `:grace` (`retention.grace`), for expiring decisions `:soon`
/// (`inject.stale.promote_before_expiry`) and for handoffs `:before` (`inject.stale.handoff_before_expiry`). A row is expired from
/// `expires_ms <= :now`, as recall stops, and is gone from `expires_ms + :grace <= :now`, as prune deletes it. Each has an `_IN`
/// form with the same text limited by `:project` (and for handoffs `:worktree`), the pruned path of the session-start hook,
/// which must not enumerate every project in a latency-sensitive call.
macro_rules! expiring_decisions {
    ($via:literal, $also:literal, $scope:literal) => {
        concat!(
            "SELECT m.id, m.project_id, NULL AS worktree_id, m.expires_ms FROM memory m",
            $via,
            "
    WHERE m.kind = 'decision' AND m.state = 'active' AND m.expires_ms > :now AND (m.expires_ms <= :now + :soon",
            $also,
            ")",
            $scope
        )
    };
}

macro_rules! expired_decisions {
    ($via:literal, $scope:literal) => {
        concat!(
            "SELECT m.id, m.project_id, NULL AS worktree_id, m.expires_ms FROM memory m",
            $via,
            "
    WHERE m.kind = 'decision' AND m.state = 'active' AND m.expires_ms <= :now AND m.expires_ms + :grace > :now",
            $scope
        )
    };
}

/// Per worktree the newest live checkpoint by `seq`, or only if none is live the newest active one that expired within grace,
/// kept when it expires within `:before` or has expired. The candidates are the worktrees with a row in that window; one ordered
/// lookup each finds the head, so a newer live handoff hides an older expiring one.
macro_rules! handoffs {
    ($via:literal, $scope:literal) => {
        concat!(
            "WITH cand(p, w) AS (
      SELECT DISTINCT m.project_id, m.worktree_id FROM memory m",
            $via,
            "
      WHERE m.kind = 'checkpoint' AND m.state = 'active' AND m.expires_ms <= :now + :before AND m.expires_ms + :grace > :now",
            $scope,
            "),
    head(s) AS (
      SELECT coalesce(
        (SELECT m.seq FROM memory m INDEXED BY memory_ckpt_worktree
         WHERE m.project_id = cand.p AND m.worktree_id = cand.w AND m.kind = 'checkpoint' AND m.state = 'active' AND m.expires_ms > :now
         ORDER BY m.seq DESC LIMIT 1),
        (SELECT m.seq FROM memory m INDEXED BY memory_ckpt_worktree
         WHERE m.project_id = cand.p AND m.worktree_id = cand.w AND m.kind = 'checkpoint' AND m.state = 'active' AND m.expires_ms <= :now AND m.expires_ms + :grace > :now
         ORDER BY m.seq DESC LIMIT 1))
      FROM cand)
    SELECT m.id, m.project_id, m.worktree_id, m.expires_ms FROM head JOIN memory m ON m.seq = head.s WHERE m.expires_ms <= :now + :before"
        )
    };
}

/// The doctor's near-expiry selection: expiring within `:soon` or, with `:old`, verified that long ago (0011 spec 8); the notices use the
/// same text without the verification clause.
pub const EXPIRING_OR_OLD_DECISIONS: &str = expiring_decisions!("", " OR :now - m.verified_ms >= :old", "");
/// The scoped forms read the project's active decisions through the partial decision index (`memory_dec_trust`), so the project's
/// checkpoints, other worktrees and other projects are never crossed.
pub const EXPIRING_DECISIONS_IN: &str = expiring_decisions!(" INDEXED BY memory_dec_trust", "", " AND m.project_id = :project");
pub const EXPIRED_DECISIONS: &str = expired_decisions!("", "");
pub const EXPIRED_DECISIONS_IN: &str = expired_decisions!(" INDEXED BY memory_dec_trust", " AND m.project_id = :project");
pub const HANDOFFS: &str = handoffs!("", "");
/// The scoped candidates read only that worktree's active checkpoints (its index), not every expiring row of the project.
pub const HANDOFFS_IN: &str = handoffs!(" INDEXED BY memory_ckpt_worktree", " AND m.project_id = :project AND m.worktree_id = :worktree");

/// What `memory_get` adds for an ordinary decision (0017 spec 4, table F): the displayed row's state and its topic's head,
/// read in the snapshot of the row. `standing` is false until schema 8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionView {
    /// `live`, or `expired` (active, past `expires_ms`, before `expires_ms + retention.grace`).
    pub state: &'static str,
    /// The deletion time of an expired row; None while live.
    pub until: Option<i64>,
    /// The revision of the topic's active head, 0 without one; `current_state` is `active` or `none`.
    pub current_revision: i64,
    pub current_state: &'static str,
}

/// `memory_get` (0017 spec 4): `get`, and for an ordinary decision also its expired state until its grace ends, with the topic's
/// head read in one snapshot. A checkpoint stays live only; no forgotten, superseded or other project's row is ever returned.
pub fn get_view(conn: &Connection, project: &str, id: i64, w: i64, s: &Settings) -> rusqlite::Result<Option<(Row, Sources, Option<DecisionView>)>> {
    let now = clock(conn, w)?.now;
    let tx = conn.unchecked_transaction()?; // read only: it ends with the snapshot
    let Some(r) = row_any(&tx, project, id)?.filter(|r| r.state == "active") else { return Ok(None) };
    let view = if r.kind == "decision" {
        let until = r.expires_ms.saturating_add(ms(s.retention_grace));
        let state = if r.expires_ms > now {
            "live"
        } else if until > now {
            "expired"
        } else {
            return Ok(None);
        };
        let head: Option<i64> =
            tx.query_row("SELECT revision FROM memory WHERE project_id = ?1 AND kind = 'decision' AND topic_key = ?2 AND state = 'active'", params![project, r.topic_key], |x| x.get(0)).optional()?;
        Some(DecisionView { state, until: (state == "expired").then_some(until), current_revision: head.unwrap_or(0), current_state: if head.is_some() { "active" } else { "none" } })
    } else if r.expires_ms > now {
        None
    } else {
        return Ok(None);
    };
    let titles = source_titles(&tx, id)?;
    Ok(Some((r, titles, view)))
}

/// The live decisions of one trust group for the start block (0017 spec 4): up to `n` rows, the labelled ones first (expiring
/// within `inject.stale.promote_before_expiry` or verified `inject.stale.reverify_after` ago, both inclusive as the lines label
/// them) by earliest expiry, then newest `verified_ms`, then greatest `seq`; the rest by newest `verified_ms`, then `seq`. The order
/// is chosen on narrow reads (one `seq` per row, at most `n` of them) and only the chosen rows are built.
// shortcut: no index holds `expires_ms` beside the trust order, so the label test visits every live row of the group (its
// `expires_ms` column, not its body); add an expiry-ordered partial decision index with a later schema if a group grows far past
// the warning size.
pub fn ordinary_first(conn: &Connection, project: &str, trust: &str, now: i64, s: &Settings, n: usize) -> rusqlite::Result<Vec<Row>> {
    if n == 0 {
        return Ok(Vec::new());
    }
    let labelled = "(m.expires_ms - ?1 <= ?4 OR ?1 - m.verified_ms >= ?5)";
    let seqs = |extra: &str, order: &str, limit: usize| -> rusqlite::Result<Vec<i64>> {
        let mut st = conn.prepare_cached(&format!(
            "SELECT m.seq FROM memory m INDEXED BY memory_dec_trust
             WHERE m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND m.kind = 'decision' AND m.trust = ?3 AND {extra}
             ORDER BY {order} LIMIT {limit}"
        ))?;
        st.query_map(params![now, project, trust, ms(s.stale_promote_before_expiry), ms(s.stale_reverify_after)], |r| r.get(0))?.collect()
    };
    let mut chosen = seqs(labelled, "m.expires_ms, m.verified_ms DESC, m.seq DESC", n)?;
    if chosen.len() < n {
        chosen.extend(seqs(&format!("NOT {labelled}"), "m.verified_ms DESC, m.seq DESC", n - chosen.len())?);
    }
    // one lookup by the unique `seq` per chosen row, in the chosen order: no sort, no mapping and no SQL list that grows with the limit
    let mut rows = Vec::with_capacity(chosen.len());
    for seq in chosen {
        rows.extend(live_by(conn, "", project, now, "m.seq = ?3", &[&seq], "")?);
    }
    Ok(rows)
}

/// `membaton show` (0009 spec section 8): any row of the project still in the database, in any state, and its source titles.
pub fn show(conn: &Connection, project: &str, id: i64) -> rusqlite::Result<Option<(Row, Sources)>> {
    let Some(r) = row_any(conn, project, id)? else { return Ok(None) };
    let titles = source_titles(conn, id)?;
    Ok(Some((r, titles)))
}

/// The source titles shown for a checkpoint (0011 spec 3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources {
    /// Distinct titles of the closure: the 10 whose newest `source_id` is greatest, oldest first.
    pub titles: Vec<String>,
    /// Distinct titles beyond those.
    pub more: usize,
}

const SOURCE_TITLES: usize = 10;

/// The one helper behind `memory_get` and `membaton show`; a title is the copy in `memory_source`, so a pruned source still shows.
fn source_titles(conn: &Connection, id: i64) -> rusqlite::Result<Sources> {
    // the newest 10 distinct titles and a separate count of all of them, never the whole list
    let mut st = conn.prepare_cached("SELECT source_title FROM memory_source WHERE memory_id=?1 GROUP BY source_title ORDER BY max(source_id) DESC LIMIT ?2")?;
    let mut titles: Vec<String> = st.query_map(params![id, SOURCE_TITLES as i64], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let all: i64 = conn.query_row("SELECT count(DISTINCT source_title) FROM memory_source WHERE memory_id=?1", [id], |r| r.get(0))?;
    titles.reverse();
    Ok(Sources { titles, more: (all as usize).saturating_sub(SOURCE_TITLES) })
}

/// An eligible source (0012 spec 3): a row of the project that is `active` or `superseded` (expired or not) and has no
/// ancestor that still exists `forgotten` with a root. A limit eviction (no root) does not count, and a missing
/// ancestor ends its path.
pub fn eligible_source(conn: &Connection, project: &str, id: i64) -> rusqlite::Result<Option<Row>> {
    let Some(r) = row_any(conn, project, id)? else { return Ok(None) };
    if !matches!(r.state.as_str(), "active" | "superseded") {
        return Ok(None);
    }
    // an existence query over the recursive reach: no ancestor is read as a row, and a missing one ends its path
    let blocked: bool = conn.prepare_cached(&format!(
        "{} SELECT EXISTS(SELECT 1 FROM up JOIN memory a ON a.id = up.id WHERE a.state = 'forgotten' AND a.forget_root_id IS NOT NULL)",
        db::ANCESTORS
    ))?
    .query_row(named_params! {":id": id}, |r| r.get(0))?;
    Ok((!blocked).then_some(r))
}

/// The ids of the rows descending from the rows `ids` and, unless None, from topic `topic` (0012 spec 3), in any state.
fn descendants(conn: &Connection, ids: &[i64], topic: Option<&str>) -> rusqlite::Result<Vec<i64>> {
    let mut st = conn.prepare_cached(&format!("{} SELECT id FROM down", db::DESCENDANTS))?;
    st.query_map(named_params! {":ids": format!("[{}]", id_list(ids)), ":topic": topic}, |r| r.get(0))?.collect()
}

// ---- keys ----

/// `topic_key` normalization (section 5): sanitization, NFC, lowercase, each run of whitespace,
/// `_`, `-`, `.`, `/` becomes one `-`, outer `-` removed, at most 64 characters, starting with a
/// letter or digit. None means rejected.
/// Reading: "anything else is rejected" also rejects characters other than letters, digits and `-`.
pub fn normalize_topic_key(s: &str) -> Option<String> {
    let s = search::bigram::normalize(&sanitize::sanitize(s, false));
    let (mut out, mut sep) = (String::new(), false);
    for c in s.chars() {
        if c.is_whitespace() || matches!(c, '_' | '-' | '.' | '/') {
            sep = true;
            continue;
        }
        if sep && !out.is_empty() {
            out.push('-');
        }
        sep = false;
        out.push(c);
    }
    let ok = out.chars().next().is_some_and(char::is_alphanumeric)
        && out.chars().count() <= 64
        && out.chars().all(|c| c.is_alphanumeric() || c == '-');
    ok.then_some(out)
}

/// `^[A-Za-z0-9._:-]{1,64}$`
pub fn valid_event_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

pub const SECRET_EVENT_ID: &str = "event_id looks like a secret; use a non-secret id";

/// The `event_id` check of both write paths and of the scrub at open (0014 spec 3): the form, and no change by the
/// topic key's redaction (entropy off, with the daemon token). No prefix is exempt.
pub fn event_id_problem(e: &str, token: Option<&str>) -> Option<&'static str> {
    if !valid_event_id(e) {
        return Some("event_id must match ^[A-Za-z0-9._:-]{1,64}$");
    }
    (redact::redact(e, &Opts { entropy: false, daemon_token: token }) != e).then_some(SECRET_EVENT_ID)
}

/// The tombstone key of an event id (0014 spec 3.1): `sha256:` and the 64 lowercase hex digits of its SHA-256.
pub fn event_key(event_id: &str) -> String {
    format!("sha256:{}", sha256_hex(event_id.as_bytes()))
}

/// Whether a tombstone key is a digest: exactly `sha256:` and 64 lowercase hex digits, 71 characters, which no valid
/// event id (at most 64) can be.
pub fn is_event_key(k: &str) -> bool {
    k.len() == 71 && k.strip_prefix("sha256:").is_some_and(|h| h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

fn stored_topic(s: &str, token: Option<&str>) -> Option<String> {
    normalize_topic_key(s).map(|t| redact::redact(&t, &Opts { entropy: false, daemon_token: token }))
}

fn map_strings(v: &Value, f: &dyn Fn(&str) -> String) -> Value {
    match v {
        Value::String(s) => Value::String(f(s)),
        Value::Array(a) => Value::Array(a.iter().map(|x| map_strings(x, f)).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (f(k), map_strings(x, f))).collect()),
        other => other.clone(),
    }
}

fn red(s: &str, token: Option<&str>) -> String {
    redact::redact(s, &Opts { entropy: true, daemon_token: token })
}

// ---- writes ----

/// Where a write comes from. `trust` is decided by the path (CLI or MCP), never by the model.
pub struct Origin<'a> {
    pub project_id: &'a str,
    /// The bound worktree: the target of a checkpoint.
    pub worktree_id: &'a str,
    /// "claude", "codex" or "cli".
    pub host: &'a str,
    pub session_id: Option<&'a str>,
    pub trust: Trust,
    /// Branch and HEAD of the bound worktree, obtained with git before the transaction.
    pub git: &'a GitState,
    /// The daemon's own token, so that a stored write never keeps it (section 12); None for the CLI.
    pub daemon_token: Option<&'a str>,
    /// The user's language: an agent write in another one is rejected (0014 spec 7); None checks nothing (the CLI).
    pub language: Option<&'a Language>,
}

/// An agent write whose stored text uses a script outside the allowed ones (0014 spec 7); no text echoed.
fn language_rejection(o: &Origin, text: &str) -> Option<Outcome> {
    let l = o.language.filter(|_| o.trust == Trust::Agent)?;
    l.violating(text).first().map(|s| Outcome::Rejected(l.rejection(s)))
}

/// A decision's title and body as stored (sanitized, then redacted), as one text: the unit of the language check.
pub fn decision_stored_text(title: &str, body: &str, token: Option<&str>) -> String {
    format!("{}
{}", red(&sanitize::sanitize(title, false), token), red(&sanitize::sanitize(body, true), token))
}

/// A checkpoint's goal and JSON body as stored, as one text; None when the input would be rejected for another reason.
pub fn checkpoint_stored_text(c: &CheckpointInput, token: Option<&str>) -> Option<String> {
    prepare_checkpoint(token, c).ok().map(|p| p.stored_text())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// `replayed`: the same `event_id` with the same content; the first result is returned.
    Written { id: i64, revision: i64, seq: i64, replayed: bool },
    /// `expected_revision` differs from the head (0 when there is no live head).
    Conflict { current_revision: i64 },
    /// The same `event_id` with different content.
    EventConflict,
    /// The `event_id` is tombstoned or its row is forgotten.
    Forgotten,
    Rejected(String),
    /// A storage limit in `settings.json` is invalid (0018 spec 2): a write that would raise the live count is refused, with
    /// nothing stored and nothing evicted. The text names the setting.
    LimitInvalid(String),
    /// Fields over their limits; nothing was stored.
    TooLong(Vec<Excess>),
}

/// The refusal text of an invalid storage limit: it names the setting and never suggests removing another memory.
pub fn limit_invalid(setting: &str) -> String {
    format!("`{setting}` in settings.json is invalid, so this write that adds to the stored count is refused; fix it, then write again")
}

pub struct DecisionInput<'a> {
    pub topic_key: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub evidence: Option<&'a Value>,
    pub expected_revision: Option<i64>,
    pub event_id: Option<&'a str>,
}

/// The checkpoint fields of section 7, as given by the caller.
pub struct CheckpointInput<'a> {
    pub goal: &'a str,
    pub changed: &'a [&'a str],
    pub why: &'a str,
    pub verified: &'a [&'a str],
    pub open: &'a [&'a str],
    pub next: &'a [&'a str],
    pub source_ids: &'a [i64],
    pub event_id: Option<&'a str>,
}

/// A stored checkpoint: `title` is the goal, `body` holds the other fields as JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checkpoint {
    pub goal: String,
    pub changed: Vec<String>,
    pub why: String,
    pub verified: Vec<String>,
    pub open: Vec<String>,
    pub next: Vec<String>,
}

impl Checkpoint {
    pub fn from_row(r: &Row) -> Checkpoint {
        Checkpoint::from_parts(&r.title, &r.body)
    }
    /// From the stored `title` (the goal) and the JSON `body`.
    pub fn from_parts(title: &str, body: &str) -> Checkpoint {
        let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let list = |k: &str| -> Vec<String> {
            v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
        };
        Checkpoint {
            goal: title.to_string(),
            changed: list("changed"),
            why: v["why"].as_str().unwrap_or("").to_string(),
            verified: list("verified"),
            open: list("open"),
            next: list("next"),
        }
    }
    fn body(&self) -> String {
        json!({"changed": self.changed, "why": self.why, "verified": self.verified, "open": self.open, "next": self.next})
            .to_string()
    }
    /// Plain text of the fields other than the goal, for the search index.
    pub fn text(&self) -> String {
        [self.changed.join("\n"), self.why.clone(), self.verified.join("\n"), self.open.join("\n"), self.next.join("\n")]
            .join("\n")
    }
}

struct NewRow<'a> {
    kind: &'a str,
    worktree_id: Option<&'a str>,
    topic: Option<&'a str>,
    title: &'a str,
    body: &'a str,
    index_body: &'a str,
    evidence: Option<&'a str>,
    revision: i64,
    chain_created_ms: i64,
    verified_ms: i64,
    expires_ms: i64,
    event_id: Option<&'a str>,
    payload_sha: &'a str,
}

fn insert(tx: &Transaction, o: &Origin, r: &NewRow, now: i64) -> rusqlite::Result<(i64, i64)> {
    let seq = next_seq(tx)?;
    let (norm, fts) = search::index_row(r.title, r.index_body);
    tx.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust,
           revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence,
           occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?20, ?22)",
        params![
            seq,
            o.project_id,
            r.worktree_id,
            r.kind,
            r.topic,
            r.title,
            r.body,
            norm,
            fts,
            o.trust.as_str(),
            r.revision,
            r.chain_created_ms,
            o.host,
            o.session_id,
            r.event_id,
            r.payload_sha,
            o.git.branch,
            o.git.head_sha,
            r.evidence,
            now,
            r.verified_ms,
            r.expires_ms
        ],
    )?;
    Ok((tx.last_insert_rowid(), seq))
}

fn tombstone_live(tx: &Connection, project: &str, key_type: &str, key: &str, at: i64) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM tombstone WHERE project_id=?1 AND key_type=?2 AND key=?3 AND until_ms > ?4)",
        params![project, key_type, key, at],
        |r| r.get(0),
    )
}

/// The retransmission check, done before every other check. `guard` is `hw` (section 6 item 3.2).
fn replay(tx: &Transaction, project: &str, event_id: Option<&str>, payload: &str, guard: i64) -> rusqlite::Result<Option<Outcome>> {
    let Some(e) = event_id else { return Ok(None) };
    if tombstone_live(tx, project, "event", &event_key(e), guard)? {
        return Ok(Some(Outcome::Forgotten));
    }
    let found = tx
        .query_row(
            "SELECT id, revision, seq, state, payload_sha FROM memory WHERE project_id=?1 AND event_id=?2",
            params![project, e],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?)),
        )
        .optional()?;
    // Reading: a superseded or expired row with the same event_id follows the section 5 rule too,
    // since UNIQUE(project_id, event_id) forbids a second row.
    Ok(found.map(|(id, revision, seq, state, sha)| {
        if state == "forgotten" {
            Outcome::Forgotten
        } else if sha.as_deref() == Some(payload) {
            Outcome::Written { id, revision, seq, replayed: true }
        } else {
            Outcome::EventConflict
        }
    }))
}

/// Whether the write path refuses `event_id` as forgotten: a live event tombstone or a forgotten row (0018 spec 3: checked
/// before any call, so forgotten input is never sent again).
pub fn event_forgotten(conn: &Connection, project: &str, event_id: &str, w: i64) -> rusqlite::Result<bool> {
    if tombstone_live(conn, project, "event", &event_key(event_id), clock(conn, w)?.hw)? {
        return Ok(true);
    }
    let state: Option<String> = conn.query_row("SELECT state FROM memory WHERE project_id=?1 AND event_id=?2", params![project, event_id], |r| r.get(0)).optional()?;
    Ok(state.as_deref() == Some("forgotten"))
}

/// An explicit restoration resolved the refusal: the event's row exists, is not forgotten and no tombstone is live. An
/// expired tombstone or a purged row is not a restoration.
pub fn event_restored(conn: &Connection, project: &str, event_id: &str, w: i64) -> rusqlite::Result<bool> {
    let state: Option<String> = conn.query_row("SELECT state FROM memory WHERE project_id=?1 AND event_id=?2", params![project, event_id], |r| r.get(0)).optional()?;
    Ok(state.is_some_and(|s| s != "forgotten") && !event_forgotten(conn, project, event_id, w)?)
}

fn bad_event_id(e: Option<&str>, token: Option<&str>) -> Option<Outcome> {
    e.and_then(|e| event_id_problem(e, token)).map(|m| Outcome::Rejected(m.into()))
}

/// Section 6 item 3: decision write (supersede) in one transaction, after git ran.
pub fn write_decision(conn: &mut Connection, o: &Origin, d: &DecisionInput, s: &Settings, w: i64) -> rusqlite::Result<Outcome> {
    let Some(topic) = stored_topic(d.topic_key, o.daemon_token) else {
        return Ok(Outcome::Rejected("invalid topic_key".into()));
    };
    if let Some(r) = bad_event_id(d.event_id, o.daemon_token) {
        return Ok(r);
    }
    let title = sanitize::sanitize(d.title, false);
    let body = sanitize::sanitize(d.body, true);
    let evidence = d.evidence.map(|v| map_strings(v, &|x| sanitize::sanitize(x, true)));
    let ev_text = evidence.as_ref().map(Value::to_string);
    let excess: Vec<Excess> = [
        sanitize::check_len("title", &title, sanitize::DECISION_TITLE_MAX),
        sanitize::check_len("body", &body, sanitize::DECISION_BODY_MAX),
        ev_text.as_deref().map_or(Ok(()), |e| sanitize::check_len("evidence", e, sanitize::EVIDENCE_MAX)),
    ]
    .into_iter()
    .filter_map(Result::err)
    .collect();
    if !excess.is_empty() {
        return Ok(Outcome::TooLong(excess));
    }
    let tok = o.daemon_token;
    let (title, body) = (red(&title, tok), red(&body, tok));
    if let Some(r) = language_rejection(o, &format!("{title}\n{body}")) {
        return Ok(r);
    }
    let evidence = evidence.map(|v| map_strings(&v, &|x| red(x, tok)).to_string());
    // Reading: payload_sha hashes the stored (sanitized, then redacted) content, so no secret is hashed.
    let payload = sha256_hex(json!(["decision", topic, title, body, evidence]).to_string().as_bytes());

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = clock(&tx, w)?;
    let out = (|| -> rusqlite::Result<Outcome> {
        if let Some(r) = replay(&tx, o.project_id, d.event_id, &payload, n.hw)? {
            return Ok(r);
        }
        let head = rows(
            &tx,
            "m.project_id = ?1 AND m.topic_key = ?2 AND m.kind = 'decision' AND m.state = 'active'",
            &[&o.project_id, &topic],
        )?
        .pop();
        let live_head = head.as_ref().filter(|h| h.expires_ms > n.now);
        if o.trust == Trust::Agent {
            if head.as_ref().is_some_and(|h| h.trust == "user" && h.expires_ms > n.hw) {
                return Ok(Outcome::Rejected(USER_DECISION.into()));
            }
            if tombstone_live(&tx, o.project_id, "topic", &topic, n.hw)? {
                return Ok(Outcome::Rejected(FORGOTTEN_TOPIC.into()));
            }
        }
        let current = live_head.map_or(0, |h| h.revision);
        // Reading: without expected_revision there is no revision check (plain upsert).
        if d.expected_revision.is_some_and(|e| e != current) {
            return Ok(Outcome::Conflict { current_revision: current });
        }
        if o.trust == Trust::Agent && live_head.is_none() {
            // off: no count at all. An invalid limit is never unlimited: a new topic waits until it is fixed. Both checks come
            // before the first write of this transaction, so a refusal leaves every row, tombstone and chain as it was.
            match s.decisions_per_project {
                Cap::Off => {}
                Cap::Invalid => return Ok(Outcome::LimitInvalid(limit_invalid("limits.decisions_per_project"))),
                Cap::Limit(limit) => {
                    // Reading: "active" counts live rows; an expired row awaiting prune no longer counts.
                    let count: i64 = tx.query_row(
                        "SELECT count(*) FROM memory WHERE project_id=?1 AND kind='decision' AND trust='agent'
                           AND state='active' AND expires_ms > ?2",
                        params![o.project_id, n.now],
                        |r| r.get(0),
                    )?;
                    if count >= i64::from(limit) {
                        return Ok(Outcome::Rejected(format!("agent decision limit reached ({limit}); raise or turn off `limits.decisions_per_project` in settings.json")));
                    }
                }
            }
        }
        if let Some(h) = &head {
            tx.execute("UPDATE memory SET state='superseded', state_changed_ms=?2 WHERE id=?1", params![h.id, n.now])?;
        }
        let revision = head.as_ref().map_or(1, |h| h.revision + 1);
        let chain = live_head.map_or(n.now, |h| h.chain_created_ms);
        let verified = match live_head {
            None => n.now, // first row of a chain: occurred_ms
            Some(h) => {
                // NULL on either side is unknown, not a reverification
                let moved = matches!((&o.git.head_sha, &h.head_sha), (Some(a), Some(b)) if a != b);
                if o.trust == Trust::User || moved { n.now } else { h.verified_ms }
            }
        };
        let expires = (verified + ms(s.retention_decision)).min(chain + DECISION_ABS_LIMIT);
        let new = NewRow {
            kind: "decision",
            worktree_id: None,
            topic: Some(&topic),
            title: &title,
            body: &body,
            index_body: &body,
            evidence: evidence.as_deref(),
            revision,
            chain_created_ms: chain,
            verified_ms: verified,
            expires_ms: expires,
            event_id: d.event_id,
            payload_sha: &payload,
        };
        let (id, seq) = insert(&tx, o, &new, n.now)?;
        Ok(Outcome::Written { id, revision, seq, replayed: false })
    })()?;
    tx.commit()?; // also keeps the clock state of a rejected call
    Ok(out)
}

/// Section 6 item 4 and section 7: checkpoint write, with the source closure and the limit eviction.
pub fn write_checkpoint(conn: &mut Connection, o: &Origin, c: &CheckpointInput, s: &Settings, w: i64) -> rusqlite::Result<Outcome> {
    let p = match prepare_checkpoint(o.daemon_token, c) {
        Ok(p) => p,
        Err(r) => return Ok(r),
    };
    if let Some(r) = language_rejection(o, &p.stored_text()) {
        return Ok(r);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let out = store_checkpoint(&tx, o, &p, c.event_id, s, w, None)?;
    if let Outcome::Written { replayed: false, .. } = out {
        evict(&tx, o, s, clock(&tx, w)?.now)?;
    }
    tx.commit()?;
    Ok(out)
}

/// `write_checkpoint` inside the caller's transaction (the summarizer writes and moves its offset in one), with the
/// provenance check of its sources (`eligible_source`) instead of the MCP's live check. `supersede`: the rows of the project
/// this write supersedes (0012 spec 2), each only while still `active`, in the same transaction; the limit eviction runs after
/// it, so a superseded row is not evicted and counts no more toward the limit. Empty supersedes nothing (the eviction still
/// runs); a replay supersedes and evicts nothing.
pub fn write_checkpoint_in(tx: &Transaction, o: &Origin, c: &CheckpointInput, s: &Settings, w: i64, supersede: &[i64]) -> rusqlite::Result<Outcome> {
    let p = match prepare_checkpoint(o.daemon_token, c) {
        Ok(p) => p,
        Err(r) => return Ok(r),
    };
    if let Some(r) = language_rejection(o, &p.stored_text()) {
        return Ok(r);
    }
    let out = store_checkpoint(tx, o, &p, c.event_id, s, w, Some(supersede))?;
    if !supersede.is_empty()
        && let Outcome::Written { id, replayed: false, .. } = out
    {
        tx.execute(
            &format!("UPDATE memory SET state='superseded', state_changed_ms=?3 WHERE project_id=?1 AND id IN ({}) AND state='active' AND id <> ?2", id_list(supersede)),
            params![o.project_id, id, clock(tx, w)?.now],
        )?;
    }
    if let Outcome::Written { replayed: false, .. } = out {
        evict(tx, o, s, clock(tx, w)?.now)?;
    }
    Ok(out)
}

/// A checkpoint that passed its checks: sanitized, redacted, with its body and payload hash.
struct PreparedCheckpoint {
    cp: Checkpoint,
    body: String,
    payload: String,
    sources: Vec<i64>,
}

impl PreparedCheckpoint {
    fn stored_text(&self) -> String {
        format!("{}\n{}", self.cp.goal, self.body)
    }
}

fn prepare_checkpoint(tok: Option<&str>, c: &CheckpointInput) -> Result<PreparedCheckpoint, Outcome> {
    if let Some(r) = bad_event_id(c.event_id, tok) {
        return Err(r);
    }
    let multi = |v: &[&str]| -> Vec<String> { v.iter().map(|x| sanitize::sanitize(x, true)).collect() };
    let mut cp = Checkpoint {
        goal: sanitize::sanitize(c.goal, false),
        changed: multi(c.changed),
        why: sanitize::sanitize(c.why, true),
        verified: multi(c.verified),
        open: multi(c.open),
        next: multi(c.next),
    };
    fn refs(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }
    let (ch, ve, op, ne) = (refs(&cp.changed), refs(&cp.verified), refs(&cp.open), refs(&cp.next));
    let excess = sanitize::check_checkpoint(&CheckpointFields {
        goal: &cp.goal,
        changed: &ch,
        why: &cp.why,
        verified: &ve,
        open: &op,
        next: &ne,
    });
    if !excess.is_empty() {
        return Err(Outcome::TooLong(excess));
    }
    let redl = |v: &mut Vec<String>| v.iter_mut().for_each(|x| *x = red(x, tok));
    cp.goal = red(&cp.goal, tok);
    cp.why = red(&cp.why, tok);
    redl(&mut cp.changed);
    redl(&mut cp.verified);
    redl(&mut cp.open);
    redl(&mut cp.next);
    let mut sources = c.source_ids.to_vec();
    sources.sort_unstable();
    sources.dedup();
    if sources.len() > MAX_SOURCES {
        return Err(Outcome::Rejected(format!("source_ids holds at most {MAX_SOURCES} ids (got {})", sources.len())));
    }
    let body = cp.body();
    let payload = sha256_hex(json!(["checkpoint", cp.goal, body, sources]).to_string().as_bytes());
    Ok(PreparedCheckpoint { cp, body, payload, sources })
}

/// `supersede`: None for an agent write (sources must be live); Some for the summarizer's write, whose sources are checked by
/// provenance and which supersedes these rows (possibly none) in the same transaction once the write succeeds.
fn store_checkpoint(tx: &Transaction, o: &Origin, p: &PreparedCheckpoint, event_id: Option<&str>, s: &Settings, w: i64, supersede: Option<&[i64]>) -> rusqlite::Result<Outcome> {
    let provenance = supersede.is_some();
    let n = clock(tx, w)?;
    let (cp, body, payload) = (&p.cp, &p.body, &p.payload);
    if let Some(r) = replay(tx, o.project_id, event_id, payload, n.hw)? {
        return Ok(r);
    }
    let mut src = Vec::new();
    for id in &p.sources {
        let found = if provenance { eligible_source(tx, o.project_id, *id)? } else { live(tx, o.project_id, n.now, "m.id = ?3", &[id])?.pop() };
        match found {
            Some(r) => src.push(r),
            None => return Ok(Outcome::Rejected(format!("source {id} is not {} item of this project", if provenance { "an eligible" } else { "a live" }))),
        }
    }
    // An invalid checkpoint limit refuses a write that raises the worktree's live count (never evicts, never unlimited). A write
    // that supersedes a live checkpoint of this worktree in the same transaction is not an increase. Nothing is written yet.
    if s.checkpoints_per_worktree == Cap::Invalid {
        let freed: i64 = match supersede {
            Some(ids) if !ids.is_empty() => tx.query_row(
                &format!(
                    "SELECT count(*) FROM memory WHERE project_id=?1 AND worktree_id=?2 AND kind='checkpoint' AND state='active' AND expires_ms > ?3 AND id IN ({})",
                    id_list(ids)
                ),
                params![o.project_id, o.worktree_id, n.now],
                |r| r.get(0),
            )?,
            _ => 0,
        };
        if freed < 1 {
            return Ok(Outcome::LimitInvalid(limit_invalid("limits.checkpoints_per_worktree")));
        }
    }
    let new = NewRow {
        kind: "checkpoint",
        worktree_id: Some(o.worktree_id),
        topic: None,
        title: &cp.goal,
        body,
        index_body: &cp.text(),
        evidence: None,
        revision: 1,
        chain_created_ms: n.now,
        verified_ms: n.now,
        expires_ms: n.now + ms(s.retention_checkpoint),
        event_id,
        payload_sha: payload,
    };
    let (id, seq) = insert(tx, o, &new, n.now)?;
    // direct sources only (0012 spec 3); reach is recursive
    for r in &src {
        tx.execute(
            "INSERT INTO memory_source(memory_id, source_id, source_topic, source_title) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(memory_id, source_id) DO NOTHING",
            params![id, r.id, r.topic_key, r.title],
        )?;
    }
    Ok(Outcome::Written { id, revision: 1, seq, replayed: false })
}

/// Section 6 item 8: over the limit, the oldest (smallest seq) live checkpoints of the worktree
/// become forgotten with `forget_root_id` NULL. The new checkpoint is never rejected.
fn evict(tx: &Transaction, o: &Origin, s: &Settings, now: i64) -> rusqlite::Result<()> {
    // off: no count eviction; invalid: none either, until the setting is fixed
    let Cap::Limit(limit) = s.checkpoints_per_worktree else { return Ok(()) };
    // the live rows, grouped by branch (NULL and `(unknown)` are one group): each group's newest row (greatest seq) is protected
    // (0018 spec 6), so the count may stay above the limit by the number of groups beyond it
    let live = "project_id=?1 AND worktree_id=?2 AND kind='checkpoint' AND state='active' AND expires_ms > ?3";
    let group = format!("coalesce(branch, '{}')", crate::scope::UNKNOWN_BRANCH);
    let (count, groups): (i64, i64) = tx.query_row(
        &format!("SELECT count(*), count(DISTINCT {group}) FROM memory WHERE {live}"),
        params![o.project_id, o.worktree_id, now],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let over = count - i64::from(limit).max(groups);
    if over <= 0 {
        return Ok(());
    }
    // the oldest unprotected rows, in this transaction: the selection and the marking cannot interleave with another write
    tx.execute(
        &format!(
            "UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=NULL, state_changed_ms=?4
             WHERE id IN (SELECT id FROM memory WHERE {live}
               AND seq NOT IN (SELECT max(seq) FROM memory WHERE {live} GROUP BY {group}) ORDER BY seq LIMIT ?5)"
        ),
        params![o.project_id, o.worktree_id, now, now, over],
    )?;
    Ok(())
}

// ---- retire, forget, restore, purge ----

pub const RETIRE_DECISION: &str = "retire takes a checkpoint; give a decision a new revision or forget it";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetireOutcome {
    /// `restore_until`: the end of the grace period in which `restore <id>` undoes it.
    Retired { restore_until: i64 },
    NotFound,
    /// The id names a decision.
    Decision,
    /// A checkpoint in another state (CLI only; the agent path sees live rows only, so it gets NotFound).
    NotActive,
}

/// Retire (0012 spec 4): one `active` checkpoint of the project becomes `superseded` with `retired_ms`, without a
/// cascade, tombstone or `memory_source` change. The agent path sees live rows only; the CLI also an expired one.
pub fn retire(conn: &mut Connection, project: &str, id: i64, trust: Trust, s: &Settings, w: i64) -> rusqlite::Result<RetireOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let r = match trust {
        Trust::Agent => live(&tx, project, now, "m.id = ?3", &[&id])?.pop(),
        Trust::User => row_any(&tx, project, id)?,
    };
    let out = match r {
        None => RetireOutcome::NotFound,
        Some(r) if r.kind != "checkpoint" => RetireOutcome::Decision,
        Some(r) if r.state != "active" => RetireOutcome::NotActive,
        Some(r) => {
            tx.execute("UPDATE memory SET state='superseded', state_changed_ms=?2, retired_ms=?2 WHERE id=?1", params![id, now])?;
            RetireOutcome::Retired { restore_until: now.min(r.expires_ms) + ms(s.retention_grace) }
        }
    };
    tx.commit()?;
    Ok(out)
}

#[derive(Debug, Clone, Copy)]
pub enum Target<'a> {
    Id(i64),
    Topic(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgetOutcome {
    /// `forgotten`: chain rows changed now; `cascade`: dependent checkpoints forgotten (id, title).
    /// `superseded`: superseded dependents forgotten with them (0011 spec 3); the MCP result lists live rows only.
    Done { root_id: i64, forgotten: Vec<i64>, cascade: Vec<(i64, String)>, superseded: Vec<i64> },
    /// Two-step forget (0012 spec 5): nothing was marked. `others`: the affected rows outside the chain, ascending;
    /// `token`: the precondition of the confirming call; `changed`: a given token differed.
    Plan { others: Vec<i64>, token: String, changed: bool },
    NotFound,
    NotAllowed(String),
}

struct Found {
    root: i64,
    chain: Vec<Row>,
    topic: Option<String>,
}

/// The target and its chain (for a decision, every row of the topic). The agent path sees only
/// live rows (id lookup goes through `live`); the CLI sees every row of the project.
fn resolve(tx: &Transaction, project: &str, target: &Target, trust: Trust, now: i64) -> rusqlite::Result<Option<Found>> {
    let (topic, root) = match target {
        Target::Id(id) => {
            let r = match trust {
                Trust::Agent => live(tx, project, now, "m.id = ?3", &[id])?.pop(),
                Trust::User => row_any(tx, project, *id)?,
            };
            let Some(r) = r else { return Ok(None) };
            match r.topic_key.clone() {
                Some(t) => (t, Some(r.id)),
                None => return Ok(Some(Found { root: r.id, chain: vec![r], topic: None })),
            }
        }
        Target::Topic(t) => match stored_topic(t, None) {
            Some(t) => (t, None),
            None => return Ok(None),
        },
    };
    let chain = meta_rows(tx, "m.project_id = ?1 AND m.kind = 'decision' AND m.topic_key = ?2", &[&project, &topic])?;
    if chain.is_empty() || (trust == Trust::Agent && !chain.iter().any(|r| r.state == "active" && r.expires_ms > now)) {
        return Ok(None);
    }
    let root = root.unwrap_or(chain.last().unwrap().id);
    Ok(Some(Found { root, chain, topic: Some(topic) }))
}

fn id_list(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

/// The project's checkpoints descending from the chain (by id) or its topic, in any state.
fn dependents(tx: &Transaction, project: &str, f: &Found) -> rusqlite::Result<Vec<Row>> {
    let ids: Vec<i64> = f.chain.iter().map(|r| r.id).collect();
    let down = descendants(tx, &ids, f.topic.as_deref())?;
    meta_rows(tx, &format!("m.project_id = ?1 AND m.kind = 'checkpoint' AND m.id IN ({})", id_list(&down)), &[&project])
}

fn tombstones(tx: &Transaction, project: &str, f: &Found, deps: &[Row], now: i64, until: i64) -> rusqlite::Result<()> {
    let put = |kind: &str, key: &str| {
        tx.execute(
            "INSERT INTO tombstone(project_id, key_type, key, at_ms, until_ms) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(project_id, key_type, key) DO UPDATE SET until_ms = max(until_ms, excluded.until_ms)",
            params![project, kind, key, now, until],
        )
    };
    if let Some(t) = &f.topic {
        put("topic", t)?;
    }
    for e in f.chain.iter().chain(deps).filter_map(|r| r.event_id.as_deref()) {
        put("event", &event_key(e))?;
    }
    Ok(())
}

/// The ids a plan lists (0012 spec 5); the rest are counted.
pub const PLAN_IDS: usize = 20;

/// A forget plan's fields, shared by the CLI route and MCP: n, at most `PLAN_IDS` ids ascending, the rest's count,
/// the token and `changed`.
pub fn plan_fields(others: &[i64], token: &str, changed: bool) -> Value {
    let shown = &others[..others.len().min(PLAN_IDS)];
    json!({"would_hide": others.len(), "ids": shown, "more": others.len() - shown.len(), "confirm": token, "changed": changed})
}

/// Section 6 item 5. An agent may forget only a chain whose every row has `trust='agent'`. Two-step (0012 spec 5): in
/// the one transaction, after the trust checks, the affected set (chain rows not yet forgotten and descendants
/// `active` or `superseded`) and its token are computed; a given token that differs, or no token while the set holds
/// rows outside the chain, returns the plan and changes nothing; otherwise the rows are marked as before.
pub fn forget(conn: &mut Connection, project: &str, target: Target, trust: Trust, confirm: Option<&str>, s: &Settings, w: i64) -> rusqlite::Result<ForgetOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let out = (|| -> rusqlite::Result<ForgetOutcome> {
        let Some(f) = resolve(&tx, project, &target, trust, now)? else { return Ok(ForgetOutcome::NotFound) };
        if trust == Trust::Agent && f.chain.iter().any(|r| r.trust == "user") {
            return Ok(ForgetOutcome::NotAllowed(USER_DECISION.into()));
        }
        let deps = dependents(&tx, project, &f)?;
        let mut affected: Vec<&Row> = f.chain.iter().chain(&deps).filter(|r| r.state != "forgotten").collect();
        affected.sort_by_key(|r| r.id);
        let target_text = match target {
            Target::Id(id) => format!("id:{id}"),
            Target::Topic(_) => format!("topic:{}", f.topic.as_deref().unwrap_or_default()),
        };
        let list: Vec<String> = affected.iter().map(|r| format!("{}:{}", r.id, r.state)).collect();
        let token = sha256_hex(format!("forget|{project}|{target_text}|{}", list.join(",")).as_bytes())[..16].to_string();
        let mut others: Vec<i64> = deps.iter().filter(|r| r.state != "forgotten").map(|r| r.id).collect();
        others.sort_unstable();
        match confirm {
            Some(t) if t != token => return Ok(ForgetOutcome::Plan { others, token, changed: true }),
            None if !others.is_empty() => return Ok(ForgetOutcome::Plan { others, token, changed: false }),
            _ => {}
        }
        let mark = |r: &Row| {
            tx.execute(
                "UPDATE memory SET forgotten_from=state, state='forgotten', forget_root_id=?2, state_changed_ms=?3 WHERE id=?1",
                params![r.id, f.root, now],
            )
        };
        let mut forgotten = Vec::new();
        for r in f.chain.iter().filter(|r| r.state != "forgotten") {
            mark(r)?;
            forgotten.push(r.id);
        }
        let (mut cascade, mut superseded) = (Vec::new(), Vec::new());
        for r in deps.iter().filter(|r| r.state != "forgotten") {
            mark(r)?;
            if r.state == "active" {
                cascade.push((r.id, r.title.clone()));
            } else {
                superseded.push(r.id);
            }
        }
        tombstones(&tx, project, &f, &deps, now, now + ms(s.retention_grace))?;
        Ok(ForgetOutcome::Done { root_id: f.root, forgotten, cascade, superseded })
    })()?;
    tx.commit()?;
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreOutcome {
    Restored(Vec<i64>),
    /// A retired checkpoint (no forget root of that id) returned to `active`.
    Unretired(i64),
    /// No forgotten rows with this root (a limit eviction has root NULL and is never restored).
    NotFound,
    GraceOver,
    /// A new active decision exists for this topic; nothing was restored.
    ActiveExists(String),
}

/// `membaton restore <forget_root_id>` (CLI, within the grace period), limited to the project: a root of
/// another project is not found. Without forgotten rows of that root, `restore <id>` of a retired checkpoint.
pub fn restore(conn: &mut Connection, project: &str, root_id: i64, s: &Settings, w: i64) -> rusqlite::Result<RestoreOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let out = (|| -> rusqlite::Result<RestoreOutcome> {
        let rs = meta_rows(&tx, "m.forget_root_id = ?1 AND m.state = 'forgotten' AND m.project_id = ?2", &[&root_id, &project])?;
        if rs.is_empty() {
            // no forget root: a retired checkpoint of that id (0012 spec 4) returns to active within its grace period
            let Some(r) = row_any(&tx, project, root_id)?.filter(|r| r.kind == "checkpoint" && r.state == "superseded" && r.retired_ms.is_some()) else {
                return Ok(RestoreOutcome::NotFound);
            };
            let Some(until) = restorable_until(&r, s) else { return Ok(RestoreOutcome::NotFound) };
            if until <= now {
                return Ok(RestoreOutcome::GraceOver);
            }
            tx.execute("UPDATE memory SET state='active', retired_ms=NULL, state_changed_ms=?2 WHERE id=?1", params![root_id, now])?;
            return Ok(RestoreOutcome::Unretired(root_id));
        }
        // 0017 F5: each row by the helper `list` and prune use
        if rs.iter().any(|r| restorable_until(r, s).is_none_or(|u| u <= now)) {
            return Ok(RestoreOutcome::GraceOver);
        }
        for r in rs.iter().filter(|r| r.kind == "decision" && r.forgotten_from.as_deref() == Some("active")) {
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory WHERE project_id=?1 AND topic_key=?2 AND kind='decision' AND state='active')",
                params![r.project_id, r.topic_key],
                |x| x.get(0),
            )?;
            if taken {
                return Ok(RestoreOutcome::ActiveExists(format!(
                    "a new decision was written to topic {} during the grace period; not restored",
                    r.topic_key.as_deref().unwrap_or("")
                )));
            }
        }
        for r in &rs {
            tx.execute(
                "UPDATE memory SET state=forgotten_from, forgotten_from=NULL, forget_root_id=NULL, state_changed_ms=?2 WHERE id=?1",
                params![r.id, now],
            )?;
            let mut keys: Vec<(&str, String)> = r.event_id.as_deref().map(|e| ("event", event_key(e))).into_iter().collect();
            keys.extend(r.topic_key.clone().map(|t| ("topic", t)));
            for (kind, key) in keys {
                tx.execute(
                    "DELETE FROM tombstone WHERE project_id=?1 AND key_type=?2 AND key=?3",
                    params![r.project_id, kind, key],
                )?;
            }
        }
        Ok(RestoreOutcome::Restored(rs.iter().map(|r| r.id).collect()))
    })()?;
    tx.commit()?;
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Purged {
    pub deleted: Vec<i64>,
    /// False: FTS optimize or `wal_checkpoint(TRUNCATE)` could not finish (another program has the
    /// DB open), so data may remain in the .db and -wal files.
    pub complete: bool,
}

pub const PURGE_INCOMPLETE: &str = "Data may remain in the DB files (.db, -wal). Close other programs that have the DB open and run `membaton prune`.";

/// What `forget --purge` would delete (0005 spec section 2), deleting nothing: the chain and every dependent
/// checkpoint in any state; `tombstone_until` when the target leaves a topic or event tombstone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgePlan {
    pub rows: Vec<Row>,
    pub tombstone_until: Option<i64>,
}

pub fn purge_plan(conn: &mut Connection, project: &str, target: Target, s: &Settings, w: i64) -> rusqlite::Result<Option<PurgePlan>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let plan = match resolve(&tx, project, &target, Trust::User, now)? {
        None => None,
        Some(f) => {
            let deps = dependents(&tx, project, &f)?;
            let keys = f.topic.is_some() || f.chain.iter().chain(&deps).any(|r| r.event_id.is_some());
            let mut rows = f.chain;
            rows.extend(deps);
            Some(PurgePlan { rows, tombstone_until: keys.then(|| now + ms(s.retention_grace)) })
        }
    };
    tx.commit()?;
    Ok(plan)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurgeOutcome {
    NotFound,
    /// The rows to delete differ from the planned ids; nothing was deleted.
    Changed,
    Done(Purged),
}

/// Section 6 item 6, `forget --purge` (CLI only): physically deletes the chain and every dependent
/// checkpoint regardless of state, and the `memory_source` rows pointing at them; leaves tombstones.
pub fn purge(conn: &mut Connection, project: &str, target: Target, s: &Settings, w: i64) -> rusqlite::Result<Option<Purged>> {
    Ok(match purge_inner(conn, project, target, None, s, w)? {
        PurgeOutcome::Done(p) => Some(p),
        _ => None,
    })
}

/// `purge` bound to a plan: deletes only when the set computed in the delete transaction equals `planned`.
pub fn purge_planned(conn: &mut Connection, project: &str, target: Target, planned: &[i64], s: &Settings, w: i64) -> rusqlite::Result<PurgeOutcome> {
    purge_inner(conn, project, target, Some(planned), s, w)
}

fn purge_inner(conn: &mut Connection, project: &str, target: Target, planned: Option<&[i64]>, s: &Settings, w: i64) -> rusqlite::Result<PurgeOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let Some(f) = resolve(&tx, project, &target, Trust::User, now)? else {
        tx.commit()?;
        return Ok(PurgeOutcome::NotFound);
    };
    let deps = dependents(&tx, project, &f)?;
    let ids: Vec<i64> = f.chain.iter().chain(&deps).map(|r| r.id).collect();
    let sorted = |v: &[i64]| {
        let mut v = v.to_vec();
        v.sort_unstable();
        v.dedup();
        v
    };
    if planned.is_some_and(|p| sorted(p) != sorted(&ids)) {
        tx.commit()?; // keeps the clock state
        return Ok(PurgeOutcome::Changed);
    }
    tombstones(&tx, project, &f, &deps, now, now + ms(s.retention_grace))?;
    tx.execute(
        &format!(
            "DELETE FROM memory_source WHERE memory_id IN (SELECT id FROM memory WHERE project_id = ?1)
               AND (source_id IN ({0}) OR (?2 IS NOT NULL AND source_topic = ?2))",
            id_list(&ids)
        ),
        params![project, f.topic],
    )?;
    tx.execute(&format!("DELETE FROM memory WHERE id IN ({})", id_list(&ids)), [])?;
    tx.commit()?;
    Ok(PurgeOutcome::Done(Purged { deleted: ids, complete: finish_delete(conn)? }))
}

/// The busy timeout of the file cleanup, so a reader in another program blocks hooks at most this long.
pub const CLEANUP_BUSY: Duration = Duration::from_millis(200);

/// FTS5 `optimize` and `wal_checkpoint(TRUNCATE)` after a physical deletion, with the busy timeout at
/// `CLEANUP_BUSY` and back at 5 s on every path; false when the cleanup was blocked or failed, so the caller's
/// incomplete message (run `membaton prune`) follows a deletion that already committed. A complete cleanup also
/// clears `meta.scrub_cleanup` (0014 spec 3.2), whichever path ran it.
pub fn finish_delete(conn: &Connection) -> rusqlite::Result<bool> {
    conn.busy_timeout(CLEANUP_BUSY)?;
    let done = (|| -> rusqlite::Result<bool> {
        conn.execute("INSERT INTO memory_fts(memory_fts) VALUES('optimize')", [])?;
        let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy == 0 && db::meta_get(conn, "scrub_cleanup")?.is_some() {
            conn.execute("DELETE FROM meta WHERE k='scrub_cleanup'", [])?;
        }
        Ok(busy == 0)
    })();
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(done.unwrap_or(false))
}

// ---- prune ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PruneOutcome {
    /// The settings file is broken or has a wrong value (section 10). `complete`: the cleanup `accept` runs.
    Stopped { complete: bool },
    /// A jump is pending, or the hold after an accepted jump has not passed: nothing is deleted. `until`:
    /// `prune_hold_until_ms` while the hold runs; `accepted`: the size (`w - hw`) of a jump accepted now.
    Held { now: Now, until: Option<i64>, accepted: Option<i64>, complete: bool },
    /// `deleted`: memory rows.
    Done { deleted: usize, complete: bool },
}

/// Section 6 item 7. `accept` is `membaton prune` from the CLI: a pending jump is accepted first, and the file
/// cleanup runs on every path, so it finishes what an earlier incomplete purge left (0005 spec section 4).
pub fn prune(conn: &mut Connection, loaded: &Loaded, w: i64, accept: bool) -> rusqlite::Result<PruneOutcome> {
    prune_sessions(conn, loaded, w, accept, None)
}

/// A session row the summarizer's state keeps (0018 spec 4): input or a retry waits, a hold or fault is recorded, or the unknown
/// format of its transcript is waiting, or an open turn's first piece was read under a worktree (`summary_open_*`, written in the
/// transaction that starts the run, so a prune cannot take a row between the daemon's read and that start). No prune takes it,
/// however long ago its last hook was.
const UNSENT: &str = "pending_ms IS NULL AND summary_more = 0 AND retry_ms IS NULL AND hold_reason IS NULL AND fault_end_offset IS NULL
    AND fault_phase IS NULL AND block_len IS NULL
    AND NOT EXISTS (SELECT 1 FROM meta WHERE meta.k = 'summary_open_' || session.host || '_' || session.session_id)";

/// A session a prune may take: its host, session id, `hook_seq` and `summary_offset` when the daemon read its process and file state
/// (outside the write lock).
pub type Idle = (String, String, i64, Option<i64>);

/// The sessions the 30-day prune could take, as far as the database tells: old enough and holding no unsent state. The daemon
/// reads process and file state of these outside the write lock and hands back the ones that are neither live nor running.
pub fn stale_sessions(conn: &Connection, w: i64) -> rusqlite::Result<Vec<Idle>> {
    let mut st = conn.prepare(&format!("SELECT host, session_id, hook_seq, summary_offset FROM session WHERE last_seen_ms < ?1 AND {UNSENT}"))?;
    st.query_map([w - AUX_RETENTION], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
}

/// `prune` with the sessions the daemon found idle: `Some` names the only session rows the prune may delete, each still the
/// same session (its `hook_seq` unchanged), old and without unsent state inside the write lock; `None` (no daemon, tests) any session old
/// and without unsent state.
pub fn prune_sessions(conn: &mut Connection, loaded: &Loaded, w: i64, accept: bool, idle: Option<&[Idle]>) -> rusqlite::Result<PruneOutcome> {
    let cleanup = |conn: &Connection, ran: bool| if accept || ran { finish_delete(conn) } else { Ok(true) };
    // reading: a settings stop comes before the clock rule, so it accepts no jump
    if !loaded.prune_allowed() {
        return Ok(PruneOutcome::Stopped { complete: cleanup(conn, false)? });
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let hw = meta_i64(&tx, "high_water_ms")?;
    let n = if accept { accept_jump(&tx, w)? } else { clock(&tx, w)? };
    let hold = meta_i64(&tx, "prune_hold_until_ms")?.filter(|&h| n.now < h);
    if n.jump || hold.is_some() {
        tx.commit()?;
        // accept_jump accepts whenever the wall clock is more than a day from the high-water mark
        let accepted = hw.filter(|&h| accept && (w - h).abs() > DAY).map(|h| w - h);
        return Ok(PruneOutcome::Held { now: n, until: hold, accepted, complete: cleanup(conn, false)? });
    }
    let grace = ms(loaded.settings.retention_grace);
    // the rows this prune deletes, as a condition on alias `a` with ?1 grace and ?2 now
    let gone = |a: &str| format!("({a}.expires_ms + ?1 <= ?2 OR ({a}.state <> 'active' AND coalesce({a}.state_changed_ms, {a}.created_ms) + ?1 <= ?2))");
    let children = relink(&tx, &gone, grace, n.now)?;
    let deleted = tx.execute(&format!("DELETE FROM memory WHERE {}", gone("memory")), params![grace, n.now])?;
    db::trim_missing_sources(&tx, Some(&children))?;
    tx.execute("DELETE FROM metrics WHERE at_ms < ?1", [n.now - AUX_RETENTION])?;
    tx.execute("DELETE FROM summary_log WHERE at_ms < ?1", [n.now - AUX_RETENTION])?;
    let old = n.now - AUX_RETENTION;
    match idle {
        None => tx.execute(&format!("DELETE FROM session WHERE last_seen_ms < ?1 AND {UNSENT}"), [old])?,
        Some(list) => {
            let mut gone = 0;
            for (h, s, seq, offset) in list {
                gone += tx.execute(
                    &format!("DELETE FROM session WHERE host=?1 AND session_id=?2 AND hook_seq=?3 AND summary_offset IS ?4 AND last_seen_ms < ?5 AND (turn_open=0 OR host_pid IS NOT NULL) AND {UNSENT}"),
                    params![h, s, seq, offset, old],
                )?;
            }
            gone
        }
    };
    // what the summarizer kept for a session that is gone
    tx.execute("DELETE FROM meta WHERE k LIKE 'summary_open_%' AND NOT EXISTS (SELECT 1 FROM session s WHERE 'summary_open_' || s.host || '_' || s.session_id = meta.k)", [])?;
    tx.execute("DELETE FROM delivery WHERE served_ms < ?1", [n.now - crate::delivery::KEEP])?;
    // reading: `deleted` counts memory rows; deleted tombstones (purged topic keys, event ids) also start the cleanup
    let tombs = tx.execute("DELETE FROM tombstone WHERE until_ms <= ?1", [n.now])?;
    crate::notice::prune(&tx, n.now)?;
    tx.execute(
        "DELETE FROM scope WHERE id NOT IN (SELECT project_id FROM memory UNION SELECT worktree_id FROM memory
           WHERE worktree_id IS NOT NULL UNION SELECT project_id FROM session UNION SELECT worktree_id FROM session)",
        [],
    )?;
    meta_put(&tx, "last_prune_ms", Some(n.now))?;
    tx.commit()?;
    Ok(PruneOutcome::Done { deleted, complete: cleanup(conn, deleted + tombs > 0)? })
}

/// Prune relink (0012 spec 3): each row the prune deletes, in ascending `seq`, gives each child (a row naming it) every
/// parent of its own that exists and survives this prune, and every parent row with a topic (an anchor). A parent this
/// prune deletes is older, so its own parents already reached the row. The child keeps its row naming the deleted one.
/// Returns the children: the checkpoints the missing-source cleanup then trims.
fn relink(tx: &Transaction, gone: &dyn Fn(&str) -> String, grace: i64, now: i64) -> rusqlite::Result<Vec<i64>> {
    let ids: Vec<i64> = tx
        .prepare(&format!("SELECT m.id FROM memory m WHERE {} ORDER BY m.seq", gone("m")))?
        .query_map(params![grace, now], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut link = tx.prepare(&format!(
        "INSERT INTO memory_source(memory_id, source_id, source_topic, source_title)
         SELECT c.memory_id, p.source_id, p.source_topic, p.source_title
         FROM memory_source c JOIN memory_source p ON p.memory_id = c.source_id
         WHERE c.source_id = ?3 AND (p.source_topic IS NOT NULL OR EXISTS(SELECT 1 FROM memory e WHERE e.id = p.source_id AND NOT {}))
         ON CONFLICT(memory_id, source_id) DO NOTHING",
        gone("e")
    ))?;
    for m in &ids {
        link.execute(params![grace, now, m])?;
    }
    tx.prepare(&format!("SELECT DISTINCT memory_id FROM memory_source WHERE source_id IN ({})", id_list(&ids)))?
        .query_map([], |r| r.get(0))?
        .collect()
}

// ---- retention apply ----

/// Rows of one kind whose expiry `retention apply` moves: earlier (still live), later, or hidden at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Shift {
    pub earlier: usize,
    pub later: usize,
    pub hidden: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetentionPlan {
    pub decision: Shift,
    pub checkpoint: Shift,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetentionOutcome {
    /// A pending jump or an active hold; `until`: when to try again.
    ClockJump { until: i64 },
    /// The recount differs from the plan; nothing was changed.
    Changed,
    Plan(RetentionPlan),
    Applied(RetentionPlan),
}

/// `membaton retention apply` (0005 spec section 5): recomputes `expires_ms` of every active row whose
/// `expires_ms > :now` by the write rules with `s`; a result at or before `:now` is stored as `:now`. Without
/// `apply` it only counts; with it, it applies in one transaction only when the recount equals `apply`.
pub fn retention_apply(conn: &mut Connection, s: &Settings, w: i64, apply: Option<&RetentionPlan>) -> rusqlite::Result<RetentionOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = clock(&tx, w)?;
    let hold = meta_i64(&tx, "prune_hold_until_ms")?.filter(|&h| n.now < h);
    if n.jump || hold.is_some() {
        tx.commit()?;
        // reading: for a pending jump, "after" names the end of the hold `membaton prune` would start now
        return Ok(RetentionOutcome::ClockJump { until: hold.unwrap_or(w + DAY) });
    }
    // the new expiry of every live row by the write rules, computed in SQL: the plan is three counts per kind and the apply one
    // UPDATE, so no row is read into memory. A row hidden at once (new == now) is not also counted as earlier.
    let new = "max(CASE WHEN kind = 'decision' THEN min(verified_ms + ?2, chain_created_ms + ?3) ELSE occurred_ms + ?4 END, ?1)";
    let args = params![n.now, ms(s.retention_decision), DECISION_ABS_LIMIT, ms(s.retention_checkpoint)];
    let mut plan = RetentionPlan::default();
    {
        let mut st = tx.prepare(&format!(
            "SELECT kind = 'decision', CASE WHEN new = ?1 THEN 0 WHEN new < expires_ms THEN 1 ELSE 2 END, count(*)
             FROM (SELECT kind, expires_ms, {new} AS new FROM memory WHERE state = 'active' AND expires_ms > ?1) WHERE new <> expires_ms GROUP BY 1, 2"
        ))?;
        let mut counts = st.query(args)?;
        while let Some(r) = counts.next()? {
            let (decision, how, n): (bool, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let k = if decision { &mut plan.decision } else { &mut plan.checkpoint };
            match how {
                0 => k.hidden += n as usize,
                1 => k.earlier += n as usize,
                _ => k.later += n as usize,
            }
        }
    }
    let out = match apply {
        None => RetentionOutcome::Plan(plan),
        Some(p) if *p != plan => RetentionOutcome::Changed,
        Some(_) => {
            tx.execute(&format!("UPDATE memory SET expires_ms = {new} WHERE state = 'active' AND expires_ms > ?1 AND {new} <> expires_ms"), args)?;
            RetentionOutcome::Applied(plan)
        }
    };
    tx.commit()?;
    Ok(out)
}
