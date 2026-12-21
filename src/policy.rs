//! Lifetime rules (spec sections 5-7): the clock rule, decision and checkpoint writes,
//! supersede, `event_id` retransmission, forget and restore, purge, tombstones, prune and eviction.
//! Every time is integer UTC milliseconds; the caller passes the wall clock `w`, so tests inject it.

use crate::evidence::{Proof, Verified};
use crate::language::Language;
use crate::redact::{self, Opts};
use crate::sanitize::{self, CheckpointFields, Excess};
use crate::scope::{GitState, Host, sha256_hex};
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

/// The `:now` of the clock rule without recording anything, for work that must never start, extend or accept a clock jump (the tick's
/// standing review): None while a jump is pending, when the wall clock `w` is more than a day from the high-water mark (the tick's own
/// prune skips then, without calling the rule) and before any clock was recorded. Otherwise the rule's normal-case value, `max(hw, w)`.
/// It reads `meta` only, so every clock key is unchanged afterwards.
pub fn peek_now(conn: &Connection, w: i64) -> rusqlite::Result<Option<i64>> {
    let (Some(hw), pending) = (meta_i64(conn, "high_water_ms")?, meta_i64(conn, "jump_since_ms")?.is_some()) else { return Ok(None) };
    Ok((!pending && (w - hw).abs() <= DAY).then(|| hw.max(w)))
}

/// The clock of the admission window as a read-only reader (the doctor) sees it, without recording anything: as `rate_clock` gives it, the
/// wall clock `w` near the high-water mark, else (a jump that is pending or not yet accepted) the earlier of the two.
pub fn rate_now(conn: &Connection, w: i64) -> rusqlite::Result<i64> {
    Ok(match meta_i64(conn, "high_water_ms")? {
        Some(hw) if (w - hw).abs() <= DAY => hw.max(w),
        Some(hw) => w.min(hw),
        None => w,
    })
}

/// `membaton prune`: like `clock`, but a pending jump is accepted at once (with the same hold).
pub fn accept_jump(conn: &Connection, w: i64) -> rusqlite::Result<Now> {
    clock_rule(conn, w, true)
}

/// The `:now` of the clock rule for the wall clock `w`, computed without recording anything: what `clock` would answer, for work that must not change the clock
/// state (the schema migration's seed). Unlike `peek_now` it answers in every state: a backward jump gives `high_water_ms`, a jump that the rule would accept
/// by now gives `w`, and before any clock was recorded `w`.
pub fn rule_now(conn: &Connection, w: i64) -> rusqlite::Result<i64> {
    Ok(judge(conn, w, false)?.0.now)
}

/// The rule itself: the answer, the state it leaves behind (`high water`, jump start, last wall clock of the jump) and whether it accepted a jump.
fn judge(conn: &Connection, w: i64, force: bool) -> rusqlite::Result<(Now, Option<i64>, Option<i64>, bool)> {
    let mut hw = meta_i64(conn, "high_water_ms")?.unwrap_or(w);
    let mut since = meta_i64(conn, "jump_since_ms")?;
    let mut last = meta_i64(conn, "jump_last_w_ms")?;
    let mut now;
    let mut accepted = false;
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
            accepted = true;
        }
    }
    Ok((Now { now, hw, jump: since.is_some() }, since, last, accepted))
}

fn clock_rule(conn: &Connection, w: i64, force: bool) -> rusqlite::Result<Now> {
    let (n, since, last, accepted) = judge(conn, w, force)?;
    if accepted {
        meta_put(conn, "prune_hold_until_ms", Some(w + DAY))?;
    }
    meta_put(conn, "high_water_ms", Some(n.hw))?;
    meta_put(conn, "jump_since_ms", since)?;
    meta_put(conn, "jump_last_w_ms", last)?;
    Ok(n)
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
    /// 0017 spec 5.2: a standing decision (never expires; its history keeps the flag).
    pub standing: bool,
    /// 0017 spec 6: the current decision was retired explicitly (a revision clears it, keeping `retired_ms`).
    pub decision_retired: bool,
}

pub const COLS: &str = "m.id, m.seq, m.project_id, m.worktree_id, m.kind, m.topic_key, m.title, m.body, m.trust, m.state,
  m.forgotten_from, m.forget_root_id, m.revision, m.chain_created_ms, m.host, m.session_id, m.event_id, m.payload_sha,
  m.branch, m.head_sha, m.evidence, m.occurred_ms, m.verified_ms, m.created_ms, m.expires_ms, m.state_changed_ms, m.retired_ms,
  m.standing, m.decision_retired";

/// `COLS` without the body: the management paths (forget, purge, restore) read a whole chain or cascade, so they take
/// what they decide on and never collect the bodies of a range (0018 spec 6). `Row.body` is empty in these rows.
pub const META: &str = "m.id, m.seq, m.project_id, m.worktree_id, m.kind, m.topic_key, m.title, '' AS body, m.trust, m.state,
  m.forgotten_from, m.forget_root_id, m.revision, m.chain_created_ms, m.host, m.session_id, m.event_id, m.payload_sha,
  m.branch, m.head_sha, m.evidence, m.occurred_ms, m.verified_ms, m.created_ms, m.expires_ms, m.state_changed_ms, m.retired_ms,
  m.standing, m.decision_retired";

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
        standing: r.get(27)?,
        decision_retired: r.get(28)?,
    })
}

fn rows(conn: &Connection, where_: &str, args: &[&dyn ToSql]) -> rusqlite::Result<Vec<Row>> {
    rows_by(conn, "", where_, args, "ORDER BY m.seq")
}

/// The rows of a whole statement that selects `COLS` of `memory m` (the prompt delta's merged read, U133).
pub(crate) fn rows_of(conn: &Connection, sql: &str, args: &[&dyn ToSql]) -> rusqlite::Result<Vec<Row>> {
    conn.prepare_cached(sql)?.query_map(args, row)?.collect()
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

/// The newest `limit` live checkpoint rows of one worktree that satisfy `cond` (parameters from `?3`), newest work first (`occurred_ms`, then `seq`), from the one
/// index of the worktree's active checkpoints: its two ordered groups (protected, then not) are each read newest first up to `limit` and
/// merged here, so no ordinary row is sorted behind a protected one and no protected one behind many ordinary ones.
pub fn newest_live_in_worktree(conn: &Connection, project: &str, now: i64, cond: &str, args: &[&dyn ToSql], limit: usize) -> rusqlite::Result<Vec<Row>> {
    let mut rows = Vec::new();
    for protected in [1, 0] {
        let part = format!("({cond}) AND (m.expires_ms = {HELD_SQL}) = {protected}");
        rows.extend(live_by(conn, "INDEXED BY memory_ckpt_worktree", project, now, &part, args, &format!("ORDER BY m.occurred_ms DESC, m.seq DESC LIMIT {limit}"))?);
    }
    rows.sort_by_key(|r| std::cmp::Reverse((r.occurred_ms, r.seq)));
    rows.truncate(limit);
    Ok(rows)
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
    /// A standing row: its stored expiry is the end-of-year-9999 sentinel and is never shown as a date (0017 spec 5.2).
    pub standing: bool,
    /// A standing row with a flag (conflict, drift or age) set.
    pub flagged: bool,
    /// A forgotten row whose forget root still holds a standing row: `restore` refuses it (table B), and nothing restores a forgotten standing chain.
    pub root_standing: bool,
    /// `restorable_until` of a forgotten or retired row, before the comparison with `now`.
    pub restorable_until: Option<i64>,
}

/// The statement of one list page. The unary plus keeps the planner off `memory_live`, which would sort every live row of the
/// project below the cursor for each page; the walk goes down the unique `seq` index from the cursor and stops at the page, so
/// a whole walk reads each row of the table once, and a page costs the rows it passes, not the project's rows.
pub fn list_page_sql(all: bool) -> String {
    let live = if all { "" } else { " AND +m.state = 'active' AND +m.expires_ms > ?4" };
    format!(
        "SELECT m.id, m.seq, m.kind, m.state, m.title, m.trust, m.revision, m.expires_ms, m.forget_root_id, m.retired_ms, m.state_changed_ms, m.created_ms, m.standing, m.decision_retired,
                (m.standing = 1 AND EXISTS (SELECT 1 FROM decision_flag f WHERE f.memory_id = m.id))
         FROM memory m WHERE +m.project_id = ?1 AND m.seq < ?2{live} ORDER BY m.seq DESC LIMIT ?3"
    )
}

/// Of the forget roots `?2` (a JSON array of this page's distinct root ids, at most the page size), those under which a standing row of the project still
/// stands in the forgotten state: `restore` refuses a root with any such row (table B), whichever row heads the root and whether the root's own row still
/// exists. At most the page's roots come back. There is no index on `forget_root_id`, so the project's forgotten rows are read once per page by
/// `memory_live` (never once per row); no schema is added for the display.
pub const STANDING_ROOTS_SQL: &str = "SELECT DISTINCT forget_root_id FROM memory INDEXED BY memory_live
     WHERE project_id = ?1 AND state = 'forgotten' AND standing = 1 AND forget_root_id IN (SELECT value FROM json_each(?2))";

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
            let kind: String = r.get(2)?;
            let left = Left { kind: &kind, state: &state, retired_ms, standing: r.get(12)?, explicit: r.get(13)? };
            Ok(ListRow {
                retired: left.retired(),
                standing: left.standing,
                flagged: r.get(14)?,
                root_standing: false,
                restorable_until: restore_deadline(&left, root, changed, created, expires, s),
                id: r.get(0)?,
                seq: r.get(1)?,
                title: r.get(4)?,
                trust: r.get(5)?,
                revision: r.get(6)?,
                expires_ms: expires,
                forget_root_id: root,
                kind,
                state,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let page_roots: std::collections::BTreeSet<i64> = rows.iter().filter(|r| r.state == "forgotten").filter_map(|r| r.forget_root_id).collect();
    if !page_roots.is_empty() {
        let json = format!("[{}]", page_roots.iter().map(i64::to_string).collect::<Vec<_>>().join(","));
        let standing: std::collections::HashSet<i64> =
            conn.prepare_cached(STANDING_ROOTS_SQL)?.query_map(params![project, json], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for r in rows.iter_mut().filter(|r| r.state == "forgotten") {
            r.root_standing = r.forget_root_id.is_some_and(|x| standing.contains(&x));
        }
    }
    Ok((now, rows, more))
}

/// When prune may delete a forgotten or retired row and restore stops: `min(state_changed_ms, expires_ms) + retention.grace`;
/// None for a limit eviction (no root), which is never restored, and for a row neither forgotten by a root nor retired.
pub fn restorable_until(r: &Row, s: &Settings) -> Option<i64> {
    restore_deadline(&Left { kind: &r.kind, state: &r.state, retired_ms: r.retired_ms, standing: r.standing, explicit: r.decision_retired }, r.forget_root_id, r.state_changed_ms, r.created_ms, r.expires_ms, s)
}

/// A retired decision or checkpoint, or a standing row replaced by a revision: it carries `retired_ms`.
struct Left<'a> {
    kind: &'a str,
    state: &'a str,
    retired_ms: Option<i64>,
    standing: bool,
    explicit: bool,
}

impl Left<'_> {
    /// An explicit retirement (a checkpoint's, or a decision's marked one): what `retired` labels.
    fn retired(&self) -> bool {
        self.state == "superseded" && self.retired_ms.is_some() && (self.kind == "checkpoint" || self.explicit)
    }
}

fn restore_deadline(l: &Left, root: Option<i64>, changed: Option<i64>, created: i64, expires: i64, s: &Settings) -> Option<i64> {
    // a standing row that left `active` waits `retention.standing_grace` from `retired_ms`
    if let (true, "superseded", Some(r)) = (l.standing, l.state, l.retired_ms) {
        return Some(r.saturating_add(ms(s.retention_standing_grace)));
    }
    // an explicitly retired decision waits `retention.grace` from its retirement, which neither forget nor restore moves
    if let (true, "superseded", Some(r)) = (l.explicit, l.state, l.retired_ms) {
        return Some(r.saturating_add(ms(s.retention_grace)));
    }
    // reading: a row without state_changed_ms counts from created_ms, as prune does
    (root.is_some() || l.retired()).then(|| changed.unwrap_or(created).min(expires) + ms(s.retention_grace))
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
    WHERE m.kind = 'decision' AND m.state = 'active' AND m.standing = 0 AND m.expires_ms > :now AND (m.expires_ms <= :now + :soon",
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
    WHERE m.kind = 'decision' AND m.state = 'active' AND m.standing = 0 AND m.expires_ms <= :now AND m.expires_ms + :grace > :now",
            $scope
        )
    };
}

/// Per worktree the newest live checkpoint in work order (`occurred_ms`, then `seq`: 0020 spec 2), or only if none is live the newest active one that expired within grace,
/// kept when it expires within `:before` or has expired. The candidates are the worktrees with a row in that window (the scoped form: the one pair it is given); an ordered
/// lookup in each of the index's two groups (protected `a`, not `b`, the literal of `HELD_SQL` written out) and one for the newest in grace
/// (`g`, never protected) find the head, the newer of `a` and `b` when both exist, so a newer live handoff hides an older expiring one.
macro_rules! handoffs {
    ($cand:literal) => {
        concat!(
            "WITH cand(p, w) AS (",
            $cand,
            "),
    head(a, b, g) AS (
      SELECT
        (SELECT m.id FROM memory m INDEXED BY memory_ckpt_worktree
         WHERE m.project_id = cand.p AND m.worktree_id = cand.w AND m.kind = 'checkpoint' AND m.state = 'active'
           AND (m.expires_ms = 253402300799999) = 1 AND m.expires_ms > :now
         ORDER BY m.occurred_ms DESC, m.seq DESC LIMIT 1),
        (SELECT m.id FROM memory m INDEXED BY memory_ckpt_worktree
         WHERE m.project_id = cand.p AND m.worktree_id = cand.w AND m.kind = 'checkpoint' AND m.state = 'active'
           AND (m.expires_ms = 253402300799999) = 0 AND m.expires_ms > :now
         ORDER BY m.occurred_ms DESC, m.seq DESC LIMIT 1),
        (SELECT m.id FROM memory m INDEXED BY memory_ckpt_worktree
         WHERE m.project_id = cand.p AND m.worktree_id = cand.w AND m.kind = 'checkpoint' AND m.state = 'active'
           AND (m.expires_ms = 253402300799999) = 0 AND m.expires_ms <= :now AND m.expires_ms + :grace > :now
         ORDER BY m.occurred_ms DESC, m.seq DESC LIMIT 1)
      FROM cand)
    SELECT m.id, m.project_id, m.worktree_id, m.expires_ms FROM head
      LEFT JOIN memory ma ON ma.id = head.a
      LEFT JOIN memory mb ON mb.id = head.b
      JOIN memory m ON m.id = CASE WHEN ma.id IS NOT NULL AND mb.id IS NOT NULL
                                   THEN (CASE WHEN (ma.occurred_ms, ma.seq) > (mb.occurred_ms, mb.seq) THEN ma.id ELSE mb.id END)
                                   ELSE coalesce(ma.id, mb.id, head.g) END
      WHERE m.expires_ms <= :now + :before"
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
pub const HANDOFFS: &str = handoffs!(
    "SELECT DISTINCT m.project_id, m.worktree_id FROM memory m
      WHERE m.kind = 'checkpoint' AND m.state = 'active' AND m.expires_ms <= :now + :before AND m.expires_ms + :grace > :now"
);
/// U130: the scoped form is given the session's own pair (`:project`, `:worktree`) as its only candidate and looks up that worktree's heads
/// directly, so it reads no row to find the pair again. A pair with no row in the window ends with no head, as in the global form.
pub const HANDOFFS_IN: &str = handoffs!("VALUES (:project, :worktree)");

/// What `memory_get` adds for a decision (0017 spec 4, tables C and F): the displayed row's state and its topic's pair, read in the
/// snapshot of the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionView {
    /// `live`, `expired` (active, past `expires_ms`, before `expires_ms + retention.grace`), `retired` (explicitly, within its grace) or
    /// `superseded` (a standing row a revision replaced, within `retention.standing_grace`).
    pub state: &'static str,
    pub standing: bool,
    /// The deletion time of a row that is not live; None while live.
    pub until: Option<i64>,
    /// The revision of the topic's head (an active row, else a retired one within grace), 0 without one; `current_state` is `active`,
    /// `retired` or `none`.
    pub current_revision: i64,
    pub current_state: &'static str,
}

/// `memory_get` (0017 spec 4): `get`, and for a decision also its expired, retired or superseded state until its deadline, with the
/// topic's head read in one snapshot. A checkpoint stays live only; no forgotten, ordinary superseded or other project's row is returned.
pub fn get_view(conn: &Connection, project: &str, id: i64, w: i64, s: &Settings) -> rusqlite::Result<Option<(Row, Sources, Option<DecisionView>)>> {
    let now = clock(conn, w)?.now;
    let tx = conn.unchecked_transaction()?; // read only: it ends with the snapshot
    let Some(r) = row_any(&tx, project, id)? else { return Ok(None) };
    let view = if r.kind == "decision" {
        let (state, until) = match r.state.as_str() {
            "active" if r.expires_ms > now => ("live", None),
            "active" if !r.standing && r.expires_ms.saturating_add(ms(s.retention_grace)) > now => ("expired", Some(r.expires_ms.saturating_add(ms(s.retention_grace)))),
            "superseded" if r.decision_retired && retired_until(&r, s) > now => ("retired", Some(retired_until(&r, s))),
            "superseded" if r.standing && r.retired_ms.is_some() && retired_until(&r, s) > now => ("superseded", Some(retired_until(&r, s))),
            _ => return Ok(None),
        };
        let t = topic_of(&tx, project, r.topic_key.as_deref().unwrap_or(""), now, s)?;
        Some(DecisionView { state, standing: r.standing, until, current_revision: t.revision(), current_state: t.state() })
    } else if r.state == "active" && r.expires_ms > now {
        None
    } else {
        return Ok(None);
    };
    let mut titles = source_titles(&tx, id)?;
    // resolved in this snapshot with the same `now`, so the read advances the clock once
    titles.relies = crate::inject::relies_items(&tx, &r, now)?;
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
             WHERE m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND m.kind = 'decision' AND m.trust = ?3 AND m.standing = 0 AND {extra}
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

/// The reads of the start block and of the review: one range of `standing_order` for the project, newest verification first (production text, so
/// the load tests can check the plans at the warning sizes).
pub const STANDING_FIRST_SQL: &str = "SELECT m.seq FROM memory m INDEXED BY standing_order
     WHERE m.project_id = ?1 AND m.standing = 1 AND m.kind = 'decision' AND m.state = 'active' AND m.expires_ms > ?2
     ORDER BY m.verified_ms DESC, m.seq DESC LIMIT ?3";
pub const STANDING_IDS_SQL: &str = "SELECT m.id FROM memory m INDEXED BY standing_order
     WHERE m.project_id = ?1 AND m.standing = 1 AND m.kind = 'decision' AND m.state = 'active' AND m.expires_ms > ?2
     ORDER BY m.verified_ms DESC, m.seq DESC";

/// The live standing decisions of a project for the start block (0017 spec 8): up to `n`, newest `verified_ms` first, then greatest `seq`, each with
/// whether a flag (conflict, drift or age) is set on it. The order is read from `standing_order` in one bounded range (one `seq` per row); only the
/// chosen rows are built, and the flag is one primary-key probe each.
pub fn standing_first(conn: &Connection, project: &str, now: i64, n: usize) -> rusqlite::Result<Vec<(Row, bool)>> {
    if n == 0 {
        return Ok(Vec::new());
    }
    let seqs: Vec<i64> = conn
        .prepare_cached(STANDING_FIRST_SQL)?
        .query_map(params![project, now, n as i64], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut rows = Vec::with_capacity(seqs.len());
    for seq in seqs {
        for r in live_by(conn, "", project, now, "m.seq = ?3 AND m.standing = 1", &[&seq], "")? {
            let flagged = conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM decision_flag WHERE memory_id = ?1)")?.query_row([r.id], |x| x.get(0))?;
            rows.push((r, flagged));
        }
    }
    Ok(rows)
}

/// The ids of a project's live standing decisions, newest verification first (one narrow range of `standing_order`, no bodies).
pub fn standing_ids(conn: &Connection, project: &str, now: i64) -> rusqlite::Result<Vec<i64>> {
    conn.prepare_cached(STANDING_IDS_SQL)?.query_map(params![project, now], |r| r.get(0))?.collect()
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
    /// A checkpoint's `Relies on` references (`#id title`), resolved from the live standing decisions in the snapshot that read it; empty for
    /// every other row and for a reference that is no longer live. Never part of `titles`: a reference is no source.
    pub relies: Vec<String>,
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
    Ok(Sources { relies: Vec::new(), titles, more: (all as usize).saturating_sub(SOURCE_TITLES) })
}

/// Whether a row `:id` has a forgotten ancestor with a root: the very text of the source check, so a test reads its plan. CROSS JOIN fixes
/// the order: each ancestor id looks up its row by primary key, never the table scanned for forgotten rows first (P8d4).
pub fn forgotten_ancestor_sql() -> String {
    format!("{} SELECT EXISTS(SELECT 1 FROM up CROSS JOIN memory a ON a.id = up.id WHERE a.state = 'forgotten' AND a.forget_root_id IS NOT NULL)", db::ANCESTORS)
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
    let blocked: bool = conn.prepare_cached(&forgotten_ancestor_sql())?.query_row(named_params! {":id": id}, |r| r.get(0))?;
    Ok((!blocked).then_some(r))
}

/// The stronger witness an excerpt of the earlier conversation needs (0017 P8d3), never `eligible_source` in disguise: the row is the
/// active checkpoint itself and every record it descends from still exists, is live (active or superseded) and was never retired. A
/// missing ancestor, a limit eviction, a forgotten or retired one is a link that cannot be verified, so no excerpt stands on it. A
/// decision among the ancestors must be a current one (active, unexpired at `now`): a replaced or expired decision is no witness, while
/// an earlier version of a checkpoint (superseded, expired) stays ordinary lineage.
pub fn excerpt_witness(conn: &Connection, project: &str, id: i64, now: i64) -> rusqlite::Result<Option<Row>> {
    let Some(r) = row_any(conn, project, id)?.filter(|r| r.kind == "checkpoint" && r.state == "active") else { return Ok(None) };
    // a summary of no task (a completed or ordinary record) stands on its own proofs, but only a genuinely ordinary one: not protected and
    // not the head some task still claims (a link missing on this side only). One that names a task stands only as that task's exact
    // current head, the task open: a closed task's summary, an older member and a stale or missing number have no excerpt (the saved state stays)
    let linked: bool = conn.query_row(
        &format!(
            "SELECT CASE WHEN m.task_id IS NULL
                         THEN m.expires_ms <> {HELD_SQL} AND NOT EXISTS (SELECT 1 FROM task t WHERE t.head_id = m.id)
                         ELSE EXISTS (SELECT 1 FROM task t WHERE t.id = m.task_id AND t.head_id = m.id AND t.closed_ms IS NULL) END
             FROM memory m WHERE m.id = ?1"
        ),
        [id],
        |r| r.get(0),
    )?;
    if !linked {
        return Ok(None);
    }
    let sound: bool = conn
        .prepare_cached(&format!(
            "{} SELECT NOT EXISTS(SELECT 1 FROM up LEFT JOIN memory a ON a.id = up.id WHERE a.id IS NULL OR a.state NOT IN ('active', 'superseded') OR a.retired_ms IS NOT NULL
               OR (a.kind = 'decision' AND (a.state <> 'active' OR a.expires_ms <= :now)))",
            db::ANCESTORS
        ))?
        .query_row(named_params! {":id": id, ":now": now}, |r| r.get(0))?;
    Ok(sound.then_some(r))
}

/// Whether every decision a stored checkpoint body names (its exact reference ids, at most 5, one primary-key probe each) is still a live
/// standing decision of the project: a replaced, retired, expired, forgotten or purged one makes the range of that summary unavailable for
/// good, since a restored decision is a new row with a new id.
pub fn references_live(conn: &Connection, project: &str, now: i64, body: &str) -> rusqlite::Result<bool> {
    let ids = decisions_of(body);
    Ok(live_standing_titles(conn, project, now, &ids)?.len() == ids.len())
}

/// The mark of an actual restore of row `id` (a retirement undone, a forget undone): the seq of the event, under the row's own key. Only
/// a restore writes one; it goes with the row at purge and prune.
fn restored_mark(tx: &Connection, ids: &[i64]) -> rusqlite::Result<()> {
    let seq = next_seq(tx)?;
    for id in ids {
        tx.execute("INSERT INTO meta(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v", params![format!("rst_{id}"), seq.to_string()])?;
    }
    Ok(())
}

/// Whether any of `sources`, or any record they descend from, was restored after seq `base` (read before they were chosen): a source
/// that was withdrawn and brought back while a run was out is no source of a range, however alike its state looks again and whatever the
/// clock says. One keyed probe per source and per ancestor; none for a row that never was restored.
pub fn restored_since(conn: &Connection, sources: &[i64], base: i64) -> rusqlite::Result<bool> {
    let mut direct = conn.prepare_cached("SELECT 1 FROM meta WHERE k = 'rst_' || ?1 AND CAST(v AS INTEGER) > ?2")?;
    let mut above = conn.prepare_cached(&format!(
        "{} SELECT EXISTS(SELECT 1 FROM up JOIN meta ON meta.k = 'rst_' || up.id WHERE CAST(meta.v AS INTEGER) > :base)",
        db::ANCESTORS
    ))?;
    for id in sources {
        if direct.exists(params![id, base])? || above.query_row(named_params! {":id": id, ":base": base}, |r| r.get::<_, bool>(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Withdraws the range references of `ids` and of every row that descends from them: a row that is forgotten or retired, or that stands
/// behind one, is no witness again, whatever a restore brings back. Called where a forget or a retirement happens, in its transaction.
fn withdraw(tx: &Connection, ids: &[i64]) -> rusqlite::Result<()> {
    let all: Vec<i64> = ids.iter().copied().chain(descendants(tx, ids, None)?).collect();
    tx.execute(&format!("DELETE FROM memory_range WHERE memory_id IN ({})", id_list(&all)), []).map(drop)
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
    prepare_checkpoint(token, c, &[]).ok().map(|p| p.stored_text())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// `replayed`: the same `event_id` with the same content; the first result is returned.
    Written { id: i64, revision: i64, seq: i64, replayed: bool },
    /// `expected_revision` differs from the head (0 when there is no live head).
    Conflict { current_revision: i64 },
    /// The guarded pair (`expected_revision`, `expected_state`) is not the topic's (0017 table F).
    Stale { current_revision: i64, current_state: &'static str },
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

/// The most standing decisions one summary can refer to (0017 spec 7).
pub const MAX_REFERENCES: usize = 5;

/// The reference ids of a stored checkpoint body: positive integers, no duplicates, at most `MAX_REFERENCES`; anything else in
/// the member (an older body has none) is ignored, so a changed or damaged body never supplies a reference.
pub fn decisions_of(body: &str) -> Vec<i64> {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let mut out: Vec<i64> = Vec::new();
    for id in v["decisions"].as_array().into_iter().flatten().filter_map(Value::as_i64).filter(|i| *i > 0) {
        if !out.contains(&id) && out.len() < MAX_REFERENCES {
            out.push(id);
        }
    }
    out
}

/// The titles of the live standing decisions of `project` among `ids`, in the order given: each id is one primary-key probe.
/// A reference to a decision that is retired, expired, forgotten, purged, ordinary or of another project resolves to nothing.
pub fn live_standing_titles(conn: &Connection, project: &str, now: i64, ids: &[i64]) -> rusqlite::Result<Vec<(i64, String)>> {
    let mut st = conn.prepare_cached(
        "SELECT title FROM memory WHERE id = ?1 AND project_id = ?2 AND kind = 'decision' AND standing = 1 AND state = 'active' AND expires_ms > ?3",
    )?;
    let mut out = Vec::new();
    for id in ids.iter().take(MAX_REFERENCES) {
        if let Some(t) = st.query_row(params![id, project, now], |r| r.get::<_, String>(0)).optional()? {
            out.push((*id, t));
        }
    }
    Ok(out)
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
    /// The time the work happened (0020 spec 1), already bounded by the summarizer; `None` is `:now`. Only a summarizer write supplies it.
    pub work_ms: Option<i64>,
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
    /// The body JSON. `decisions` (0017 P6) are the summarizer's references to standing decisions: ids only, and absent when
    /// there are none, so a checkpoint without references keeps its body and its payload hash.
    fn body(&self, decisions: &[i64]) -> String {
        let mut v = json!({"changed": self.changed, "why": self.why, "verified": self.verified, "open": self.open, "next": self.next});
        if !decisions.is_empty() {
            v["decisions"] = json!(decisions);
        }
        v.to_string()
    }
    /// Unfinished work (0017 task-continuity): an open item or a next action that is not empty once sanitized and trimmed.
    pub fn unfinished(&self) -> bool {
        self.open.iter().chain(&self.next).any(|x| !x.trim().is_empty())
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
    /// The work time (`occurred_ms`); a row of no work time (a decision) has the write time.
    occurred_ms: i64,
    verified_ms: i64,
    expires_ms: i64,
    event_id: Option<&'a str>,
    payload_sha: &'a str,
    /// 0017 schema 8: a standing decision, the digest of its attesting input and the fixed reason it is not standing.
    standing: bool,
    attest: Option<&'a str>,
    note: Option<&'a str>,
}

fn insert(tx: &Transaction, o: &Origin, r: &NewRow, now: i64) -> rusqlite::Result<(i64, i64)> {
    let seq = next_seq(tx)?;
    let (norm, fts) = search::index_row(r.title, r.index_body);
    tx.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust,
           revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence,
           occurred_ms, verified_ms, created_ms, expires_ms, standing, attest_sha, standing_note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?26, ?21, ?20, ?22, ?23, ?24, ?25)",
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
            r.expires_ms,
            r.standing,
            r.attest,
            r.note,
            r.occurred_ms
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

// ---- standing decisions (0017 spec 5 and 6) ----

/// `expires_ms` of a standing decision: the end of year 9999. Nothing expires, recalculates or renews it by time.
pub const STANDING_EXPIRES: i64 = 253_402_300_799_999;
pub const STANDING_CLI: &str = "this topic is a standing decision; it changes only through an agent with the user's words";
pub const STANDING_FORGET_CLI: &str = "this topic is a standing decision; it changes only through an agent with the user's words; for a secret use `forget --purge`";
pub const STANDING_NEEDS: &str = "a standing decision changes only with the user's own words in user_quote and the current expected_revision and expected_state";
pub const RESTORE_ONLY: &str = "a retired standing decision comes back only through an explicit quoted restoration within its grace; standing: false does not bring it back";
pub const PROMOTE_NEEDS: &str = "standing: true needs expected_revision and expected_state, the pair you read (0 and none for a new topic)";
pub const STATES: [&str; 3] = ["active", "retired", "none"];

/// The state words of table F: `active` (live or expired), `retired` (within grace), `none`.
pub fn state_problem(expected_state: Option<&str>, expected_revision: Option<i64>) -> Option<&'static str> {
    let es = expected_state?;
    if !STATES.contains(&es) {
        return Some("expected_state must be active, retired or none");
    }
    expected_revision.is_none().then_some("expected_state needs expected_revision (0 for none)")
}

/// A topic's head as it was observed: its revision and state (table F) and the row that held it, so a head that vanished and a
/// later row that took the same number are told apart.
pub type Observed = (i64, &'static str, Option<i64>);

/// What an agent adds to a decision write (0017 spec 5.2). The default is a plain write.
#[derive(Default)]
pub struct Intent<'a> {
    /// `standing`: Some(true) asks for or keeps standing, Some(false) is explicit ordinary, None is omitted.
    pub standing: Option<bool>,
    /// `expected_state`, beside `DecisionInput::expected_revision`: the pair of table F.
    pub expected_state: Option<&'a str>,
    /// The quote check made before the transaction; None when no quote was given.
    pub proof: Option<&'a Proof>,
    /// The topic's head read before that check: the base the write must still find.
    pub observed: Option<Observed>,
}

/// A topic's decisions in one snapshot (0017 table F): its active row (live or expired) or else its explicitly retired
/// row still within grace. Older superseded rows are never the head.
pub struct Topic {
    pub active: Option<Row>,
    pub retired: Option<Row>,
    /// Rows still marked as an explicit retirement that are not the head: past their grace (hidden before a prune) or older than the
    /// retired head. A new row of the topic clears the marker of each (transactionally, keeping `retired_ms`), so a longer grace or a
    /// pruned successor never brings one back as a head.
    pub stale_marks: Vec<i64>,
    /// The highest revision of the topic's older (superseded) rows when it has no active row; 0 otherwise.
    pub old_revision: i64,
}

impl Topic {
    pub fn head(&self) -> Option<&Row> {
        self.active.as_ref().or(self.retired.as_ref())
    }
    pub fn revision(&self) -> i64 {
        self.head().map_or(0, |h| h.revision)
    }
    /// The revision a new row follows: a head is the newest row of its topic; without one, the highest retained older row.
    pub fn top_revision(&self) -> i64 {
        self.head().map_or(self.old_revision, |h| h.revision)
    }
    pub fn state(&self) -> &'static str {
        match (&self.active, &self.retired) {
            (Some(_), _) => "active",
            (None, Some(_)) => "retired",
            _ => "none",
        }
    }
    /// The head when it is standing: it protects the topic.
    pub fn standing(&self) -> Option<&Row> {
        self.head().filter(|h| h.standing)
    }
}

/// When a retired decision leaves the database: `retired_ms` plus its grace (`retention.standing_grace` for a standing row).
pub fn retired_until(r: &Row, s: &Settings) -> i64 {
    r.retired_ms.or(r.state_changed_ms).unwrap_or(r.created_ms).saturating_add(ms(if r.standing { s.retention_standing_grace } else { s.retention_grace }))
}

pub fn topic_of(conn: &Connection, project: &str, topic: &str, now: i64, s: &Settings) -> rusqlite::Result<Topic> {
    let active = conn.prepare_cached(&active_head_sql())?.query_map(params![project, topic], row)?.collect::<rusqlite::Result<Vec<_>>>()?.pop();
    if active.is_some() {
        return Ok(Topic { active, retired: None, stale_marks: Vec::new(), old_revision: 0 });
    }
    // no active row: the newest retained older row of the topic is the only one that can matter (a retired head is always the newest;
    // forgotten rows never count, older ones are history), read by the index of the topic's history as one scalar row, then at most that
    // one row in full
    let newest: Option<(i64, i64, bool)> = conn
        .query_row(TOPIC_NEWEST_SQL, params![project, topic], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((id, old_revision, marked)) = newest else { return Ok(Topic { active, retired: None, stale_marks: Vec::new(), old_revision: 0 }) };
    if !marked {
        return Ok(Topic { active, retired: None, stale_marks: Vec::new(), old_revision });
    }
    let head = meta_rows(conn, "m.id = ?1", &[&id])?.pop().filter(|r| retired_until(r, s) > now);
    let stale_marks = if head.is_some() { Vec::new() } else { vec![id] };
    Ok(Topic { active, retired: head, stale_marks, old_revision })
}

/// The active head's read: at most one row by the unique `one_active_decision` index, named so the planner cannot take the topic's whole
/// history (`decision_history`) and sort it, and no ORDER BY since the index allows one row. The plan checks judge this very text.
pub fn active_head_sql() -> String {
    format!("SELECT {COLS} FROM memory m INDEXED BY one_active_decision WHERE m.project_id = ?1 AND m.topic_key = ?2 AND m.kind = 'decision' AND m.state = 'active'")
}

/// The newest retained older row of a topic that has no active one, as (id, revision, explicitly retired): a scalar projection read
/// backwards along `decision_history` and stopped at the first superseded row. Per topic and per project, whatever the project holds
/// besides; `INDEXED BY` makes a missing index an error, never a silent scan.
pub const TOPIC_NEWEST_SQL: &str = "SELECT id, revision, decision_retired FROM memory INDEXED BY decision_history
    WHERE project_id = ?1 AND topic_key = ?2 AND kind = 'decision' AND state = 'superseded' ORDER BY revision DESC LIMIT 1";

/// The writer a proof must belong to.
pub struct Who<'a> {
    pub host: &'a str,
    pub session: Option<&'a str>,
    pub project: &'a str,
    pub trust: Trust,
}

fn who<'a>(o: &'a Origin) -> Who<'a> {
    Who { host: o.host, session: o.session_id, project: o.project_id, trust: o.trust }
}

/// The pair of table F a topic has now, read before a quote is checked: the base an automatic promotion must still find.
pub fn observed_pair(conn: &Connection, project: &str, topic_key: &str, w: i64, s: &Settings) -> rusqlite::Result<Option<Observed>> {
    let Some(topic) = stored_topic(topic_key, None) else { return Ok(None) };
    let now = clock(conn, w)?.now;
    let t = topic_of(conn, project, &topic, now, s)?;
    Ok(Some((t.revision(), t.state(), t.head().map(|h| h.id))))
}

/// What a written decision row says: whether it is standing, the fixed reason it is not when a standing intent could not be applied,
/// its expiry (read by id, so a replay answers as the first write did) and the topic's pair as it is now, in the same snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub standing: bool,
    pub reason: Option<String>,
    pub expires_ms: i64,
    pub current_revision: i64,
    pub current_state: &'static str,
}

pub fn decision_result(conn: &Connection, project: &str, id: i64, w: i64, s: &Settings) -> rusqlite::Result<Written> {
    let now = clock(conn, w)?.now;
    let tx = conn.unchecked_transaction()?;
    let (standing, reason, expires_ms, topic): (bool, Option<String>, i64, Option<String>) = tx.query_row(
        "SELECT standing, standing_note, expires_ms, topic_key FROM memory WHERE project_id=?1 AND id=?2",
        params![project, id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let t = topic_of(&tx, project, topic.as_deref().unwrap_or(""), now, s)?;
    Ok(Written { standing, reason, expires_ms, current_revision: t.revision(), current_state: t.state() })
}

/// The fixed code of a refusal for an unverified quote (`quote_refusal`), for the log; None for any other text.
pub fn refusal_code(msg: &str) -> Option<&'static str> {
    let code = msg.strip_prefix("the user's quote was not verified (")?.split(')').next()?;
    crate::evidence::CODES.iter().find(|c| **c == code).copied()
}

/// The quote of a write as the transaction sees it.
enum Q<'a> {
    Absent,
    Failed(&'static str),
    Ok(&'a Verified),
}

/// The proof, if its session is the writer's and the stored binding still is the one the transcript was read for.
fn resolve_quote<'a>(tx: &Connection, who: &Who, p: Option<&'a Proof>) -> rusqlite::Result<Q<'a>> {
    Ok(match p {
        None => Q::Absent,
        Some(Proof::Failed(c)) => Q::Failed(c),
        Some(Proof::Verified(v)) => {
            let b = &v.bound;
            let mine = who.trust == Trust::Agent && b.host.as_str() == who.host && Some(b.session.as_str()) == who.session && b.project == who.project;
            // the binding of the call, not only the path: the same worktree and host process, and the path stored for them
            type Binding = (Option<String>, String, Option<i64>, Option<i64>, i64);
            let now: Option<Binding> = tx
                .query_row(
                    "SELECT transcript_path, worktree_id, host_pid, host_ctime, hook_seq FROM session WHERE host=?1 AND session_id=?2 AND project_id=?3",
                    params![b.host.as_str(), b.session, b.project],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            // a candidate path (U116) holds only while nothing is stored, its registration is still the session's latest, the registry still offers
            // exactly this path for that registration to this session alone, and no session stores it; a later hook, Stop, a stored path or a
            // second claim made during the transcript read ends it
            // (a database error is an error here, never "unbound": it must not turn into an ordinary fallback)
            let taken = if b.cand.is_some() { crate::evidence::path_taken(tx, b.host.as_str(), &b.session, &b.path)? } else { false };
            let source = |path: &Option<String>, seq: i64| match &b.cand {
                None => path.as_deref() == Some(b.path.as_str()),
                Some(c) => path.is_none() && seq == c.seq && c.reg.holds(b.host.as_str(), &b.session, c.seq, &b.path) && !taken,
            };
            let same = now.is_some_and(|(path, wt, pid, ctime, seq)| source(&path, seq) && wt == b.worktree && pid == b.pid && ctime == b.ctime);
            // a Claude session is the bound one only while it is the latest of its process (the rule of `scope::bind`): after a /clear
            // an older row of the same process, with its path and pair unchanged, no longer speaks for the caller
            let current = b.host != Host::Claude
                || match (b.pid, b.ctime) {
                    (Some(pid), Some(ctime)) => {
                        let top: Option<String> = tx
                            .query_row(
                                "SELECT session_id FROM session WHERE host='claude' AND host_pid=?1 AND host_ctime=?2 ORDER BY hook_seq DESC LIMIT 1",
                                params![pid, ctime],
                                |r| r.get(0),
                            )
                            .optional()?;
                        top.as_deref() == Some(b.session.as_str())
                    }
                    _ => false,
                };
            if mine && same && current { Q::Ok(v) } else { Q::Failed("unbound") }
        }
    })
}

fn quote_refusal(code: &str) -> String {
    format!("the user's quote was not verified ({code}); give 8 to 300 exact characters the user typed in this session")
}

/// The clock of the admission window and the repeat gap: the earlier of the wall clock and the high-water mark while a jump is pending.
fn rate_clock(n: &Now, w: i64) -> i64 {
    if n.jump { w.min(n.hw) } else { n.now }
}

pub(crate) fn standing_event(tx: &Connection, project: &str, id: i64, kind: &str, at: i64) -> rusqlite::Result<()> {
    let seq = next_seq(tx)?;
    tx.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, ?2, ?3, ?4, ?5)", params![seq, project, id, kind, at])?;
    Ok(())
}

/// The hash of an unambiguous host and session pair (`decision_attest.session_sha`).
fn session_sha(host: &str, session: &str) -> String {
    let mut b = b"membaton-session-1".to_vec();
    for s in [host, session] {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
    }
    sha256_hex(&b)
}

/// The live standing count of a project (`standing_order`), the very text of the admission and of its capacity plan check.
pub const STANDING_LIVE_SQL: &str = "SELECT count(*) FROM memory INDEXED BY standing_order WHERE project_id=?1 AND kind='decision' AND state='active' AND standing=1";

/// Whether one more standing entry fits (0017 spec 5.2): the live count, the rolling count of added and restored entries, and
/// for a promotion the optional per-session count. None: it fits; else the fixed code. An invalid policy admits nothing.
fn admission(tx: &Connection, o: &Origin, s: &Settings, n: &Now, w: i64, restore: bool) -> rusqlite::Result<Option<&'static str>> {
    if s.standing_policy_invalid {
        return Ok(Some("policy_invalid"));
    }
    let live: i64 = tx.query_row(STANDING_LIVE_SQL, [o.project_id], |r| r.get(0))?;
    if live >= i64::from(s.standing_per_project) {
        return Ok(Some("limit_project"));
    }
    // future timestamps count: the window has no upper bound
    let cutoff = rate_clock(n, w).saturating_sub(ms(s.standing_window));
    let recent: i64 = tx.query_row(
        "SELECT count(*) FROM standing_event WHERE project_id=?1 AND kind IN ('added', 'restored') AND at_ms > ?2",
        params![o.project_id, cutoff],
        |r| r.get(0),
    )?;
    if recent >= i64::from(s.standing_per_project_window) {
        return Ok(Some("limit_window"));
    }
    if !restore {
        match s.standing_per_session {
            Cap::Off => {}
            Cap::Invalid => return Ok(Some("policy_invalid")),
            Cap::Limit(l) => {
                let n: Option<i64> = tx
                    .query_row("SELECT standing_promotions FROM session WHERE host=?1 AND session_id=?2", params![o.host, o.session_id], |r| r.get(0))
                    .optional()?;
                match n {
                    Some(n) if n < i64::from(l) => {}
                    Some(_) => return Ok(Some("limit_session")),
                    None => return Ok(Some("unbound")),
                }
            }
        }
    }
    Ok(None)
}

/// A decision revision replaces its head (an active row, or a retired one whose marker it clears, keeping the departure time).
fn supersede(tx: &Connection, h: &Row, now: i64) -> rusqlite::Result<()> {
    if h.state == "active" {
        tx.execute("UPDATE memory SET state='superseded', state_changed_ms=?2, retired_ms=CASE WHEN standing=1 THEN ?2 ELSE retired_ms END WHERE id=?1", params![h.id, now])?;
    } else {
        tx.execute("UPDATE memory SET decision_retired=0 WHERE id=?1", [h.id])?;
    }
    Ok(())
}

/// Section 6 item 3: a decision write, as the CLI and the old callers make it (no standing intent).
pub fn write_decision(conn: &mut Connection, o: &Origin, d: &DecisionInput, s: &Settings, w: i64) -> rusqlite::Result<Outcome> {
    Ok(match write_decision_as(conn, o, d, &Intent::default(), s, w)? {
        Outcome::Stale { current_revision, .. } => Outcome::Conflict { current_revision },
        o => o,
    })
}

/// Section 6 item 3 with the standing intent of 0017 spec 5.2: one transaction after git ran and the quote was checked.
pub fn write_decision_as(conn: &mut Connection, o: &Origin, d: &DecisionInput, it: &Intent, s: &Settings, w: i64) -> rusqlite::Result<Outcome> {
    let Some(topic) = stored_topic(d.topic_key, o.daemon_token) else {
        return Ok(Outcome::Rejected("invalid topic_key".into()));
    };
    if let Some(r) = bad_event_id(d.event_id, o.daemon_token) {
        return Ok(r);
    }
    if let Some(m) = state_problem(it.expected_state, d.expected_revision) {
        return Ok(Outcome::Rejected(m.into()));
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
    // Reading: payload_sha hashes the stored (sanitized, then redacted) content, so no secret is hashed. A standing intent joins
    // it, so a retransmission with another intent conflicts; an omitted intent keeps the hash of every earlier write. The quote
    // and the guards never enter it.
    let mut parts = vec![json!("decision"), json!(topic), json!(title), json!(body), json!(evidence)];
    if let Some(b) = it.standing {
        parts.push(json!({"standing": b}));
    }
    let payload = sha256_hex(Value::Array(parts).to_string().as_bytes());

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = clock(&tx, w)?;
    let out = (|| -> rusqlite::Result<Outcome> {
        if let Some(r) = replay(&tx, o.project_id, d.event_id, &payload, n.hw)? {
            return Ok(r);
        }
        let t = topic_of(&tx, o.project_id, &topic, n.now, s)?;
        let live_head = t.active.as_ref().filter(|h| h.expires_ms > n.now);
        let pair = (t.revision(), t.state());
        let head_now: Observed = (pair.0, pair.1, t.head().map(|h| h.id));
        let stale = || Outcome::Stale { current_revision: pair.0, current_state: pair.1 };
        if o.trust == Trust::User && t.standing().is_some() {
            return Ok(Outcome::Rejected(STANDING_CLI.into()));
        }
        if o.trust == Trust::Agent {
            if t.active.as_ref().is_some_and(|h| h.trust == "user" && h.expires_ms > n.hw) {
                return Ok(Outcome::Rejected(USER_DECISION.into()));
            }
            if tombstone_live(&tx, o.project_id, "topic", &topic, n.hw)? {
                return Ok(Outcome::Rejected(FORGOTTEN_TOPIC.into()));
            }
        }
        let q = resolve_quote(&tx, &who(o), it.proof)?;
        // spec 5.2: a quote was checked against the topic as it stood before the transcript was read. When that head moved meanwhile, the
        // write it was meant for is stale however the intervening edit changed the votes: nothing is written, no vote and no event
        if t.standing().is_none() && it.expected_state.is_none() && matches!(q, Q::Ok(_)) && it.observed.is_some_and(|b| b != head_now) {
            return Ok(stale());
        }
        let g = rate_clock(&n, w);
        // The row to write: (revision, chain, verified, expires, standing, evidence digest, reason).
        let mut standing_row = None;
        let mut note: Option<&'static str> = None;
        if let Some(h) = t.standing() {
            // every write on a standing topic: the user's words and the current pair
            let v = match &q {
                Q::Ok(v) => *v,
                Q::Failed(c) => return Ok(Outcome::Rejected(quote_refusal(c))),
                Q::Absent => return Ok(Outcome::Rejected(STANDING_NEEDS.into())),
            };
            let (Some(er), Some(es)) = (d.expected_revision, it.expected_state) else { return Ok(Outcome::Rejected(STANDING_NEEDS.into())) };
            if (er, es) != pair {
                return Ok(stale());
            }
            let restore = t.active.is_none();
            if it.standing != Some(false) {
                if restore && let Some(code) = admission(&tx, o, s, &n, w, true)? {
                    return Ok(Outcome::Rejected(format!("standing limit reached ({code}); the decision stays retired")));
                }
                standing_row = Some((h.chain_created_ms, v.attest.clone(), if restore { "restored" } else { "changed" }));
            } else if restore {
                // never a way round the restoration limits: a retired head comes back only as an explicit quoted restoration
                return Ok(Outcome::Rejected(RESTORE_ONLY.into()));
            } else {
                note = Some("demoted");
            }
        } else if let Some(es) = it.expected_state {
            if d.expected_revision != Some(pair.0) || es != pair.1 {
                return Ok(stale());
            }
        } else if d.expected_revision.is_some_and(|e| e != live_head.map_or(0, |h| h.revision)) {
            // the legacy check (a live head's revision, else 0), answered with the pair of table F
            return Ok(stale());
        }
        // the agent's live-count limit counts every new live row, a restoration or a demotion from retired included
        if o.trust == Trust::Agent && live_head.is_none() {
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
        // repeat evidence of an ordinary live decision: the sessions that verified exactly this text (spec 5.2)
        let same = live_head.is_some_and(|h| !h.standing && h.title == title && h.body == body);
        let mut votes: Vec<(String, i64, String)> = Vec::new();
        if same && let Some(h) = live_head {
            let mut st = tx.prepare("SELECT session_sha, first_ms, attest_sha FROM decision_attest WHERE memory_id=?1")?;
            votes = st.query_map([h.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        }
        if standing_row.is_none() && t.standing().is_none() && o.trust == Trust::Agent {
            let strong = if let Q::Ok(v) = &q { v.strong.then_some(v) } else { None };
            let mut promote = None;
            if it.standing == Some(true) {
                match (&q, strong) {
                    (_, Some(v)) => {
                        let (Some(er), Some(es)) = (d.expected_revision, it.expected_state) else { return Ok(Outcome::Rejected(PROMOTE_NEEDS.into())) };
                        debug_assert_eq!((er, es), pair);
                        match admission(&tx, o, s, &n, w, false)? {
                            None => promote = Some(v),
                            Some(c) => note = Some(c),
                        }
                    }
                    (Q::Ok(_), None) => note = Some("weak_source"),
                    (Q::Failed(c), _) => note = Some(c),
                    (Q::Absent, _) => note = Some("no_quote"),
                }
            } else if it.standing.is_none() && let Some(v) = strong {
                let sha = session_sha(o.host, o.session_id.unwrap_or(""));
                if !votes.iter().any(|(x, ..)| *x == sha) {
                    // never earlier than a vote already held: a clock that went back cannot make a gap
                    let at = votes.iter().map(|x| x.1).max().map_or(g, |m| m.max(g));
                    votes.push((sha, at, v.attest.clone()));
                    let first = votes.iter().map(|x| x.1).min().unwrap_or(g);
                    let last = votes.iter().map(|x| x.1).max().unwrap_or(g);
                    if votes.len() >= s.standing_repeat_sessions as usize && last - first >= ms(s.standing_repeat_gap) {
                        // never on the strength of a head that changed since before the transcript was read
                        if it.observed.is_some_and(|b| b != head_now) {
                            return Ok(stale());
                        }
                        match admission(&tx, o, s, &n, w, false)? {
                            None => promote = Some(v),
                            Some(c) => note = Some(c),
                        }
                    }
                }
            }
            if let Some(v) = promote {
                standing_row = Some((live_head.map_or(n.now, |h| h.chain_created_ms), v.attest.clone(), "added"));
            }
        }
        if standing_row.is_some() {
            // a promotion drops the set; explicit false adds nothing and keeps what an unchanged identity holds
            votes.clear();
        }
        // the next revision follows the highest retained one that was not forgotten: a head gone from view (a pruned successor, a
        // retired head past its grace) never becomes current, and never lets a number repeat
        let top = t.top_revision();
        let (revision, moved) = (top + 1, live_head.is_some_and(|h| matches!((&o.git.head_sha, &h.head_sha), (Some(a), Some(b)) if a != b)));
        let renewed = matches!(q, Q::Ok(_));
        let (chain, verified, expires, standing, digest, kind) = match (&standing_row, t.standing()) {
            (Some((chain, digest, kind)), _) => (*chain, n.now, STANDING_EXPIRES, true, Some(digest.as_str()), Some(*kind)),
            (None, demoted) => {
                // an ordinary row: a retired or demoted topic starts a new chain, a live head continues its own
                let chain = live_head.filter(|h| demoted.is_none() && !h.standing).map_or(n.now, |h| h.chain_created_ms);
                let verified = match live_head.filter(|_| demoted.is_none()) {
                    None => n.now, // first row of a chain: occurred_ms
                    // NULL on either side is unknown, not a reverification; a verified quote renews
                    Some(h) => if o.trust == Trust::User || moved || renewed { n.now } else { h.verified_ms },
                };
                (chain, verified, (verified + ms(s.retention_decision)).min(chain + DECISION_ABS_LIMIT), false, None, demoted.map(|_| "demoted"))
            }
        };
        if let Some(h) = t.head() {
            supersede(&tx, h, n.now)?;
        }
        // a marker left on an older row (hidden past its grace, or older than the head) goes: only a current retirement is explicit
        for id in &t.stale_marks {
            tx.execute("UPDATE memory SET decision_retired=0 WHERE id=?1", [id])?;
        }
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
            occurred_ms: n.now,
            verified_ms: verified,
            expires_ms: expires,
            event_id: d.event_id,
            payload_sha: &payload,
            standing,
            attest: digest,
            note: note.filter(|c| *c != "demoted"),
        };
        let (id, seq) = insert(&tx, o, &new, n.now)?;
        if let Some(h) = t.head() {
            tx.execute("DELETE FROM decision_attest WHERE memory_id=?1", [h.id])?;
        }
        for (sha, first, attest) in &votes {
            tx.execute("INSERT INTO decision_attest(memory_id, session_sha, first_ms, attest_sha) VALUES (?1, ?2, ?3, ?4)", params![id, sha, first, attest])?;
        }
        if let Some(kind) = kind {
            standing_event(&tx, o.project_id, id, kind, n.now)?;
        }
        if kind == Some("added") && it.standing != Some(false) && o.trust == Trust::Agent {
            tx.execute("UPDATE session SET standing_promotions = standing_promotions + 1 WHERE host=?1 AND session_id=?2", params![o.host, o.session_id])?;
        }
        Ok(Outcome::Written { id, revision, seq, replayed: false })
    })()?;
    tx.commit()?; // also keeps the clock state of a rejected call
    Ok(out)
}

/// Section 6 item 4 and section 7: checkpoint write, with the source closure and the limit eviction.
pub fn write_checkpoint(conn: &mut Connection, o: &Origin, c: &CheckpointInput, s: &Settings, w: i64) -> rusqlite::Result<Outcome> {
    // an agent's checkpoint never carries references: only the summarizer's transaction supplies them
    let p = match prepare_checkpoint(o.daemon_token, c, &[]) {
        Ok(p) => p,
        Err(r) => return Ok(r),
    };
    if let Some(r) = language_rejection(o, &p.stored_text()) {
        return Ok(r);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let out = store_checkpoint(&tx, o, &p, c.event_id, s, w, None, None)?;
    if let Outcome::Written { id, replayed: false, .. } = out {
        evict(&tx, o, s, clock(&tx, w)?.now, id)?;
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
    write_summary_in(tx, o, c, s, w, supersede, &[], None)
}

/// `write_checkpoint_in` for the summarizer's answer, which also carries `decisions`: the ids of live standing decisions it relies on,
/// kept in the body and the payload hash (never as `memory_source` rows, so no cascade). The caller validated them in this transaction.
///
/// `cont` (0017 P8d1): the head of the open task this write proved it continues. An unfinished write takes over that head's position
/// in this transaction (the head becomes superseded, a direct source stays), if it is still the head; otherwise the write starts its own
/// task. A held head named only in `supersede` is never superseded: a position moves through `cont` alone.
#[allow(clippy::too_many_arguments)]
pub fn write_summary_in(tx: &Transaction, o: &Origin, c: &CheckpointInput, s: &Settings, w: i64, supersede: &[i64], decisions: &[i64], cont: Option<Cont>) -> rusqlite::Result<Outcome> {
    let p = match prepare_checkpoint(o.daemon_token, c, decisions) {
        Ok(p) => p,
        Err(r) => return Ok(r),
    };
    if let Some(r) = language_rejection(o, &p.stored_text()) {
        return Ok(r);
    }
    let out = store_checkpoint(tx, o, &p, c.event_id, s, w, Some(supersede), cont)?;
    if !supersede.is_empty()
        && let Outcome::Written { id, replayed: false, .. } = out
    {
        tx.execute(
            &format!(
                "UPDATE memory SET state='superseded', state_changed_ms=?3 WHERE project_id=?1 AND id IN ({}) AND state='active' AND id <> ?2
                   AND NOT (kind='checkpoint' AND expires_ms = {HELD_SQL})",
                id_list(supersede)
            ),
            params![o.project_id, id, clock(tx, w)?.now],
        )?;
    }
    if let Outcome::Written { id, replayed: false, .. } = out {
        evict(tx, o, s, clock(tx, w)?.now, id)?;
    }
    Ok(out)
}

/// A checkpoint that passed its checks: sanitized, redacted, with its body and payload hash.
struct PreparedCheckpoint {
    cp: Checkpoint,
    body: String,
    payload: String,
    sources: Vec<i64>,
    /// The work time the caller gave (never part of the payload hash or the event id).
    work_ms: Option<i64>,
}

impl PreparedCheckpoint {
    fn stored_text(&self) -> String {
        format!("{}\n{}", self.cp.goal, self.body)
    }
}

fn prepare_checkpoint(tok: Option<&str>, c: &CheckpointInput, decisions: &[i64]) -> Result<PreparedCheckpoint, Outcome> {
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
    let body = cp.body(decisions);
    let payload = sha256_hex(json!(["checkpoint", cp.goal, body, sources]).to_string().as_bytes());
    Ok(PreparedCheckpoint { cp, body, payload, sources, work_ms: c.work_ms })
}

/// `supersede`: None for an agent write (sources must be live); Some for the summarizer's write, whose sources are checked by
/// provenance and which supersedes these rows (possibly none) in the same transaction once the write succeeds.
#[allow(clippy::too_many_arguments)]
fn store_checkpoint(tx: &Transaction, o: &Origin, p: &PreparedCheckpoint, event_id: Option<&str>, s: &Settings, w: i64, supersede: Option<&[i64]>, cont: Option<Cont>) -> rusqlite::Result<Outcome> {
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
    // 0020 spec 1: the work time W (never after :now; :now for a write that gives none) stamps `occurred_ms` and `verified_ms`; the
    // deadline counts from W and is never before the write, so a work older than the retention is written already past expiry
    let work = p.work_ms.map_or(n.now, |x| x.min(n.now));
    // The position this write takes over: only an unfinished write, naming that head among its direct sources, and only while the head
    // is still the head (checked here, in the transaction, against the exact row the run saw). 0020 spec 2: and only when W is not before
    // the head's work time; a write that proves it continues a head with newer work is an ordinary row (not held, no task) and the head stays.
    let (cont, late) = match cont {
        Some(c) if cp.unfinished() && p.sources.contains(&c.head) => match cont_head_work(tx, o.project_id, o.worktree_id, &c)? {
            Some(head_work) if work >= head_work => (Some(c), false),
            Some(_) => (None, true),
            None => (None, false),
        },
        _ => (None, false),
    };
    if s.checkpoints_per_worktree == Cap::Invalid {
        // the live rows this transaction frees: the plain list without held heads (those move only through `cont`), and a taken-over head
        let listed: i64 = match supersede {
            Some(ids) if !ids.is_empty() => tx.query_row(
                &format!(
                    "SELECT count(*) FROM memory WHERE project_id=?1 AND worktree_id=?2 AND kind='checkpoint' AND state='active' AND expires_ms > ?3
                       AND expires_ms <> {HELD_SQL} AND id IN ({})",
                    id_list(ids)
                ),
                params![o.project_id, o.worktree_id, n.now],
                |r| r.get(0),
            )?,
            _ => 0,
        };
        let freed = listed + i64::from(cont.is_some());
        if freed < 1 {
            return Ok(Outcome::LimitInvalid(limit_invalid("limits.checkpoints_per_worktree")));
        }
    }
    let (deadline, unfinished) = ((work + ms(s.retention_checkpoint)).max(n.now), cp.unfinished() && !late);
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
        occurred_ms: work,
        verified_ms: work,
        // U136: unfinished work is inserted held; its ordinary deadline is kept once, in its task
        expires_ms: if unfinished { HELD_EXPIRES } else { deadline },
        event_id,
        payload_sha: payload,
        standing: false,
        attest: None,
        note: None,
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
    // unfinished work holds a protected position: it continues the task of a proven predecessor (still the head, judged here) or
    // starts its own. Completed work keeps its ordinary lifetime and never touches another record's position.
    if unfinished {
        let task = match cont {
            Some(c) => {
                advance(tx, &c, id, deadline, n.now)?;
                c.task
            }
            None => new_task(tx, id, deadline, n.now)?,
        };
        tx.execute("UPDATE memory SET task_id = ?2 WHERE id = ?1", params![id, task])?; // the expiry was written once, by the insert
    }
    Ok(Outcome::Written { id, revision: 1, seq, replayed: false })
}

/// Section 6 item 8, in work order (0020 spec 2): over the limit, the live checkpoints of the worktree with the oldest work (least
/// `occurred_ms`, then `seq`) become forgotten with `forget_root_id` NULL. The new checkpoint is never rejected, and `keep`, the row this
/// write inserted, is not evicted by it.
fn evict(tx: &Transaction, o: &Origin, s: &Settings, now: i64, keep: i64) -> rusqlite::Result<()> {
    // off: no count eviction; invalid: none either, until the setting is fixed
    let Cap::Limit(limit) = s.checkpoints_per_worktree else { return Ok(()) };
    // the live rows, grouped by branch (NULL and `(unknown)` are one group): each group's newest work (greatest `occurred_ms`, then `seq`) is
    // protected (0018 spec 6, 0020 spec 2), so the count may stay above the limit by the number of groups beyond it
    let live = "project_id=?1 AND worktree_id=?2 AND kind='checkpoint' AND state='active' AND expires_ms > ?3";
    let group = format!("coalesce(branch, '{}')", crate::scope::UNKNOWN_BRANCH);
    let count: i64 = tx.query_row(&format!("SELECT count(*) FROM memory WHERE {live}"), params![o.project_id, o.worktree_id, now], |r| r.get(0))?;
    // the protected rows are the union of each branch's newest work, the held heads of open tasks (0017 P8d1) and the row this write
    // inserted, a row in several counted once; they may exceed the limit and are never evicted (the doctor reports it)
    let newest = format!("SELECT id FROM (SELECT id, row_number() OVER (PARTITION BY {group} ORDER BY occurred_ms DESC, seq DESC) AS rn FROM memory WHERE {live}) WHERE rn = 1");
    let protected: i64 = tx.query_row(
        &format!("SELECT count(*) FROM memory WHERE {live} AND (expires_ms = {HELD_SQL} OR id = ?4 OR id IN ({newest}))"),
        params![o.project_id, o.worktree_id, now, keep],
        |r| r.get(0),
    )?;
    let over = count - i64::from(limit).max(protected);
    if over <= 0 {
        return Ok(());
    }
    // the unprotected rows with the oldest work, in this transaction: the selection and the marking cannot interleave with another write
    tx.execute(
        &format!(
            "UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=NULL, state_changed_ms=?4
             WHERE id IN (SELECT id FROM memory WHERE {live} AND expires_ms <> {HELD_SQL} AND id <> ?6
               AND id NOT IN ({newest}) ORDER BY occurred_ms, seq LIMIT ?5)"
        ),
        params![o.project_id, o.worktree_id, now, now, over, keep],
    )?;
    Ok(())
}

// ---- held checkpoints: the head of an open task (0017 P8d1) ----

/// The stored expiry of a checkpoint that holds the protected position of an open task: the sentinel a standing decision uses, so every
/// read that asks "live?" is right without a new condition. Never on a standing decision, and never a deadline: the head's own ordinary
/// deadline is `task.head_expires_ms`, and every way out of the position (a successor, a closure, a retirement, a forget, a restore
/// that is not the exact head) puts it back, raised to the time of the release when it has passed, so the grace is not a new lifetime.
pub const HELD_EXPIRES: i64 = STANDING_EXPIRES;
/// `HELD_EXPIRES` as the literal of the partial index `memory_held` (a test keeps the two equal).
pub const HELD_SQL: &str = "253402300799999";

/// Whether the checkpoint holds a protected position (its expiry is not a date).
pub fn is_held(r: &Row) -> bool {
    r.kind == "checkpoint" && r.expires_ms == HELD_EXPIRES
}

/// A goal compared for continuation: NFC, lower case, whitespace collapsed. An empty result never matches.
pub fn norm_goal(goal: &str) -> String {
    search::bigram::normalize(goal).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// U132: whether a task label is the requested name `want` (already `norm_goal`). A label made only of ASCII and precomposed Hangul
/// syllables is normalized by word (NFC and lowercasing change nothing else in it), every other label by the full `norm_goal`.
pub fn same_name(label: &str, want: &str) -> bool {
    if label.chars().all(|c| c.is_ascii() || ('\u{AC00}'..='\u{D7A3}').contains(&c)) {
        let mut words = want.split_whitespace();
        label.split_whitespace().all(|w| words.next().is_some_and(|x| w.eq_ignore_ascii_case(x))) && words.next().is_none()
    } else {
        norm_goal(label) == want
    }
}

/// The head of an open task that a write proved it continues (its inputs and goal, or an explicit selection), as the summarizer
/// judged it before the commit. It is judged again, inside the write's transaction, by `cont_head_work`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cont {
    pub task: i64,
    pub head: i64,
}

/// A result kept apart (0017 P8d2): written by a run whose selection had changed by its commit, or over a range that spans a switch.
/// It is stored and protected like any other, under the input's own event id, but is never taken for work of the selection that follows it
/// however late it was stored. The mark is one `meta` row under the exact memory id (ids are never reused), removed with the row.
pub const NOT_SEGREGATED: &str = "NOT EXISTS (SELECT 1 FROM meta WHERE k = 'seg_' || m.id)";

pub fn segregate(tx: &Connection, id: i64) -> rusqlite::Result<()> {
    tx.execute("INSERT OR IGNORE INTO meta(k, v) VALUES (?1, '1')", [format!("seg_{id}")])?;
    Ok(())
}

pub fn is_segregated(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE k = ?1)", [format!("seg_{id}")], |r| r.get(0))
}

/// Whether the session's selection and its generation are still exactly `sel`, as a run read them when it began.
pub fn selection_is(tx: &Connection, host: &str, session: &str, sel: (Option<i64>, i64)) -> rusqlite::Result<bool> {
    let now: Option<(Option<i64>, i64)> = tx
        .query_row("SELECT task_id, task_epoch FROM session WHERE host = ?1 AND session_id = ?2", [host, session], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(now == Some(sel))
}

/// The head the summary of a session continues, judged inside the commit of its write (0017 P8d1). `sel` is the session's selection and
/// switch epoch as the run read them when it started: if either changed meanwhile nothing is linked (a stale run never moves a position).
/// An explicit selection of an open task of this worktree is continued before any inference. Otherwise the summary continues the one
/// task whose head is among the inputs that reached the run (its own, or a handoff it received whole: `sources`) and has the same
/// nonempty normalized goal; two tasks, or none, mean separate work.
#[allow(clippy::too_many_arguments)]
pub fn continuation(tx: &Connection, project: &str, worktree: &str, who: (&str, &str), sel: (Option<i64>, i64), sel_head: Option<i64>, sources: &[i64], goal: &str) -> rusqlite::Result<Option<Cont>> {
    if !selection_is(tx, who.0, who.1, sel)? {
        return Ok(None);
    }
    // an explicit selection continues the exact head the input showed, never whatever the head is by now (another session may have
    // advanced it): the write still has to name it among its direct sources, and the commit checks it is still the head
    if let Some(task) = sel.0.filter(|t| *t > 0) {
        return Ok(sel_head.filter(|h| sources.contains(h)).map(|head| Cont { task, head }));
    }
    let want = norm_goal(goal);
    if want.is_empty() {
        return Ok(None);
    }
    let mut found: Vec<Cont> = Vec::new();
    for id in sources {
        let t: Option<(i64, String)> = tx
            .query_row(
                &format!("SELECT t.id, m.title FROM task t JOIN memory m ON {TASK_HEAD_ON}
                  WHERE t.head_id = ?1 AND m.project_id = ?2 AND m.worktree_id = ?3 AND t.closed_ms IS NULL"),
                params![id, project, worktree],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((task, title)) = t
            && norm_goal(&title) == want
            && !found.iter().any(|c| c.task == task)
        {
            found.push(Cont { task, head: *id });
        }
    }
    Ok(if found.len() == 1 { found.pop() } else { None })
}

/// Whether a write may replace a live checkpoint of this worktree: one of `own` is live and not held (a plain supersession frees it), or
/// one of `sources` is the active head of an open task of this worktree (a continuation frees it).
pub fn can_replace(conn: &Connection, project: &str, worktree: &str, own: &[i64], sources: &[i64]) -> rusqlite::Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM memory WHERE project_id = ?1 AND worktree_id = ?2 AND kind = 'checkpoint' AND state = 'active'
                              AND expires_ms <> {HELD_SQL} AND id IN ({own}))
                 OR EXISTS (SELECT 1 FROM task t JOIN memory m ON {TASK_HEAD_ON}
                            WHERE t.head_id IN ({src}) AND m.project_id = ?1 AND m.worktree_id = ?2 AND t.closed_ms IS NULL
                              AND m.state = 'active' AND m.expires_ms = {HELD_SQL})",
            own = id_list(own),
            src = id_list(sources)
        ),
        params![project, worktree],
        |r| r.get(0),
    )
}

/// How a task meets its head: the task names the row as its head, the row names the task back and is a checkpoint. A task has no project or
/// worktree of its own: the head's are its scope, so a missing or disagreeing head gives a task no standing anywhere (P8d4).
pub const TASK_HEAD_ON: &str = "t.head_id = m.id AND t.id = m.task_id AND m.kind = 'checkpoint'";

/// The head of an open task of this project and worktree, if any.
pub fn task_head(conn: &Connection, project: &str, worktree: &str, task: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        &format!("SELECT m.id FROM task t JOIN memory m ON {TASK_HEAD_ON} WHERE t.id = ?1 AND m.project_id = ?2 AND m.worktree_id = ?3 AND t.closed_ms IS NULL"),
        params![task, project, worktree],
        |r| r.get(0),
    )
    .optional()
}

/// A new task whose head is the checkpoint `id`, which keeps its ordinary `deadline` in the task. Returns the task; the row is linked by the caller.
fn new_task(tx: &Connection, id: i64, deadline: i64, now: i64) -> rusqlite::Result<i64> {
    tx.execute("INSERT INTO task(created_ms, head_id, head_expires_ms) VALUES (?1, ?2, ?3)", params![now, id, deadline])?;
    Ok(tx.last_insert_rowid())
}

/// A task for an existing checkpoint `id` (the migration of earlier rows): its stored deadline moves into the task and the row is held.
fn hold(tx: &Connection, id: i64, now: i64) -> rusqlite::Result<i64> {
    let deadline: i64 = tx.query_row("SELECT expires_ms FROM memory WHERE id = ?1", [id], |r| r.get(0))?;
    let task = new_task(tx, id, deadline, now)?;
    tx.execute("UPDATE memory SET expires_ms = ?2, task_id = ?3 WHERE id = ?1", params![id, HELD_EXPIRES, task])?;
    Ok(task)
}

/// The work time (`occurred_ms`) of the head `c` names when it still is the head of an open task of this project and worktree and
/// still the held active row; None when it is not (the write then starts its own task). A write continues it only for work not before this.
fn cont_head_work(tx: &Connection, project: &str, worktree: &str, c: &Cont) -> rusqlite::Result<Option<i64>> {
    tx.query_row(
        &format!("SELECT m.occurred_ms FROM task t JOIN memory m ON {TASK_HEAD_ON}
           WHERE t.id = ?1 AND t.head_id = ?2 AND t.closed_ms IS NULL
             AND m.project_id = ?3 AND m.worktree_id = ?4 AND m.state = 'active' AND m.expires_ms = ?5"),
        params![c.task, c.head, project, worktree, HELD_EXPIRES],
        |r| r.get(0),
    )
    .optional()
}

/// The position moves from the head `c.head` to the new checkpoint `id` in one step: the old head becomes superseded (a direct source
/// stays, the ordinary supersession grace counts from now) with its own deadline back, the task now names the new head (inserted held; the
/// caller links it) and keeps its ordinary `new` deadline.
fn advance(tx: &Connection, c: &Cont, new_head: i64, new: i64, now: i64) -> rusqlite::Result<()> {
    let old: i64 = tx.query_row("SELECT coalesce(head_expires_ms, 0) FROM task WHERE id = ?1", [c.task], |r| r.get(0))?;
    tx.execute("UPDATE memory SET state = 'superseded', state_changed_ms = ?2, expires_ms = max(?3, ?2) WHERE id = ?1", params![c.head, now, old])?;
    tx.execute("UPDATE task SET head_id = ?2, head_expires_ms = ?3 WHERE id = ?1", params![c.task, new_head, new])?;
    Ok(())
}

/// Puts back the own deadline (raised to `now` when it has passed) of those of `ids` that are held and no longer an active head of an
/// open task: after a retirement, a forget, an explicit closure. Only the rows named are looked at (the primary key, and
/// `task_head` for each), so a project with many open tasks costs nothing more. A held row without a task gets `now`: nothing stays
/// permanent by accident.
fn release(tx: &Connection, ids: &[i64], now: i64) -> rusqlite::Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    tx.execute(
        &format!(
            "UPDATE memory SET expires_ms = max(coalesce((SELECT t.head_expires_ms FROM task t WHERE t.head_id = memory.id AND t.id = memory.task_id), 0), ?1)
             WHERE id IN ({}) AND kind = 'checkpoint' AND expires_ms = {HELD_SQL}
               AND (state <> 'active' OR NOT EXISTS (SELECT 1 FROM task t WHERE t.head_id = memory.id AND t.id = memory.task_id AND t.closed_ms IS NULL))",
            id_list(ids)
        ),
        [now],
    )
}

/// A restore brings a row back to `active`: it holds its position again only when it is still, exactly, the head of its open task
/// (no successor took the position, no closure) and is an eligible source under the existing policy (no forgotten ancestor). The
/// earlier or newest other row of the worktree never takes it over.
fn rehold(tx: &Connection, project: &str, ids: &[i64]) -> rusqlite::Result<()> {
    for id in ids {
        let head: bool = tx.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM task t JOIN memory m ON {TASK_HEAD_ON} WHERE t.head_id = ?1 AND t.closed_ms IS NULL
               AND m.project_id = ?2 AND m.state = 'active')"),
            params![id, project],
            |r| r.get(0),
        )?;
        if head && eligible_source(tx, project, *id)?.is_some() {
            tx.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![id, HELD_EXPIRES])?;
        }
    }
    Ok(())
}

/// The head of a task of any state of closure.
fn task_head_any(tx: &Connection, task: i64) -> rusqlite::Result<Option<i64>> {
    Ok(tx.query_row("SELECT head_id FROM task WHERE id = ?1", [task], |r| r.get(0)).optional()?.flatten())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    Closed,
    /// No such task in this project and worktree.
    NotFound,
    AlreadyClosed,
}

/// Explicit closure of a task of this worktree: it leaves the open work at once and its head returns to the ordinary lifetime with its
/// own deadline (raised to now when it has passed, so the ordinary grace starts here). Nothing is deleted or forgotten.
pub fn close_task(conn: &mut Connection, project: &str, worktree: &str, task: i64, w: i64) -> rusqlite::Result<CloseOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let out = close_task_in(&tx, project, worktree, task, w)?;
    tx.commit()?;
    Ok(out)
}

/// `close_task` inside the caller's transaction (the prompt hook's control).
pub fn close_task_in(tx: &Connection, project: &str, worktree: &str, task: i64, w: i64) -> rusqlite::Result<CloseOutcome> {
    let now = clock(tx, w)?.now;
    let closed: Option<Option<i64>> = tx
        .query_row(&format!("SELECT t.closed_ms FROM task t JOIN memory m ON {TASK_HEAD_ON} WHERE t.id = ?1 AND m.project_id = ?2 AND m.worktree_id = ?3"), params![task, project, worktree], |r| r.get(0))
        .optional()?;
    let out = match closed {
        None => CloseOutcome::NotFound,
        Some(Some(_)) => CloseOutcome::AlreadyClosed,
        Some(None) => {
            tx.execute("UPDATE task SET closed_ms = ?2 WHERE id = ?1", params![task, now])?;
            if let Some(head) = task_head_any(tx, task)? {
                release(tx, &[head], now)?;
            }
            CloseOutcome::Closed
        }
    };
    Ok(out)
}

/// Tasks closed per transaction by `close_idle_tasks`.
const IDLE_PAGE: usize = 200;

/// 0020 spec 8: every open task nobody touched (`touched_ms` null) whose active held head has `occurred_ms + retention.task_idle <= now`
/// is closed as an explicit closure is (its head returns to ordinary retention with its own deadline, raised to now when it has passed).
/// Nothing is deleted or forgotten. Pages of 200 task ids, each its own short transaction, until none is left; returns how many closed.
pub fn close_idle_tasks(conn: &mut Connection, s: &Settings, w: i64) -> rusqlite::Result<usize> {
    let idle = ms(s.retention_task_idle);
    let (mut closed, mut after) = (0, 0_i64);
    loop {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = clock(&tx, w)?.now;
        let page: Vec<(i64, i64)> = tx
            .prepare(&format!(
                "SELECT t.id, m.id FROM task t JOIN memory m ON {TASK_HEAD_ON}
                  WHERE t.closed_ms IS NULL AND t.touched_ms IS NULL AND t.id > ?1 AND m.state = 'active' AND m.expires_ms = {HELD_SQL}
                    AND m.occurred_ms + ?2 <= ?3
                  ORDER BY t.id LIMIT {IDLE_PAGE}"
            ))?
            .query_map(params![after, idle, now], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (task, head) in &page {
            tx.execute("UPDATE task SET closed_ms = ?2 WHERE id = ?1", params![task, now])?;
            release(&tx, &[*head], now)?;
        }
        tx.commit()?;
        closed += page.len();
        match page.last() {
            Some((t, _)) if page.len() == IDLE_PAGE => after = *t,
            _ => return Ok(closed),
        }
    }
}

/// How many rows `protect_legacy` reads at once.
const LEGACY_PAGE: i64 = 200;

/// The migration to schema 9: each active, unexpired (by the guarded clock), eligible (no forgotten ancestor, like every source) and
/// unfinished checkpoint holds a position of its own, with its stored deadline kept as it is. Nothing is regrouped by name and no
/// expired, retired, superseded or forgotten row is touched. Read in pages by id, so a large store is never held in memory.
pub fn protect_legacy(tx: &Connection, w: i64) -> rusqlite::Result<usize> {
    if !tx.query_row("SELECT EXISTS (SELECT 1 FROM memory WHERE kind = 'checkpoint' AND state = 'active')", [], |r| r.get::<_, bool>(0))? {
        return Ok(0); // a fresh store: the clock is not even read
    }
    let now = clock(tx, w)?.now;
    let (mut last, mut held) = (0_i64, 0);
    loop {
        let page: Vec<(i64, String, String, String)> = tx
            .prepare_cached(
                "SELECT id, project_id, title, body FROM memory
                 WHERE id > ?1 AND kind = 'checkpoint' AND state = 'active' AND expires_ms > ?2 ORDER BY id LIMIT ?3",
            )?
            .query_map(params![last, now, LEGACY_PAGE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        let Some(&(end, ..)) = page.last() else { return Ok(held) };
        for (id, project, title, body) in &page {
            if Checkpoint::from_parts(title, body).unfinished() && eligible_source(tx, project, *id)?.is_some() {
                hold(tx, *id, now)?;
                held += 1;
            }
        }
        last = end;
    }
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
            release(&tx, &[id], now)?;
            withdraw(&tx, &[id])?;
            RetireOutcome::Retired { restore_until: now.min(r.expires_ms) + ms(s.retention_grace) }
        }
    };
    tx.commit()?;
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionRetire {
    /// `restore_until`: the end of the grace in which a rewrite with the user's words brings it back.
    Retired { id: i64, restore_until: i64 },
    NotFound,
    Refused(String),
    Stale { current_revision: i64, current_state: &'static str },
}

/// 0017 spec 6: a verified user reversal retires the live decision of a topic (by its id or the topic) without tombstone or
/// cascade: `superseded`, `retired_ms` and the explicit marker. It needs the user's words and the current pair; a live CLI
/// decision is never retired by an agent.
pub fn retire_decision(conn: &mut Connection, project: &str, target: Target, g: &Guard, s: &Settings, w: i64) -> rusqlite::Result<DecisionRetire> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = clock(&tx, w)?;
    let out = (|| -> rusqlite::Result<DecisionRetire> {
        let topic = match target {
            Target::Id(id) => live(&tx, project, n.now, "m.id = ?3 AND m.kind = 'decision'", &[&id])?.pop().and_then(|r| r.topic_key),
            Target::Topic(t) => stored_topic(t, None),
        };
        let Some(topic) = topic else { return Ok(DecisionRetire::NotFound) };
        let t = topic_of(&tx, project, &topic, n.now, s)?;
        let Some(h) = t.active.as_ref().filter(|h| h.expires_ms > n.now) else { return Ok(DecisionRetire::NotFound) };
        if matches!(target, Target::Id(id) if id != h.id) {
            return Ok(DecisionRetire::NotFound);
        }
        if h.trust == "user" && h.expires_ms > n.hw {
            return Ok(DecisionRetire::Refused(USER_DECISION.into()));
        }
        match guard_check(&tx, project, g, &t)? {
            Ok(()) => {}
            Err(ForgetOutcome::Stale { current_revision, current_state }) => return Ok(DecisionRetire::Stale { current_revision, current_state }),
            Err(ForgetOutcome::NotAllowed(m)) => return Ok(DecisionRetire::Refused(m)),
            Err(_) => return Ok(DecisionRetire::NotFound),
        }
        tx.execute("UPDATE memory SET state='superseded', state_changed_ms=?2, retired_ms=?2, decision_retired=1 WHERE id=?1", params![h.id, n.now])?;
        tx.execute("DELETE FROM decision_attest WHERE memory_id=?1", [h.id])?;
        if h.standing {
            standing_event(&tx, project, h.id, "retired", n.now)?;
        }
        Ok(DecisionRetire::Retired { id: h.id, restore_until: retired_until(&Row { retired_ms: Some(n.now), state_changed_ms: Some(n.now), ..h.clone() }, s) })
    })()?;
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
    /// The pair given is not the topic's (0017 table F).
    Stale { current_revision: i64, current_state: &'static str },
}

struct Found {
    root: i64,
    chain: Vec<Row>,
    topic: Option<String>,
}

/// The target and its chain (for a decision, every row of the topic). The agent path sees only
/// live rows (id lookup goes through `live`); the CLI sees every row of the project.
/// What an agent sees by id besides live rows: a decision `memory_get` shows as retired or superseded (0017 table C).
fn agent_sees(r: &Row, now: i64, s: &Settings) -> bool {
    r.kind == "decision" && r.state == "superseded" && (r.decision_retired || (r.standing && r.retired_ms.is_some())) && retired_until(r, s) > now
}

fn resolve(tx: &Transaction, project: &str, target: &Target, trust: Trust, now: i64, s: &Settings) -> rusqlite::Result<Option<Found>> {
    let (topic, root) = match target {
        Target::Id(id) => {
            let r = match trust {
                Trust::Agent => live(tx, project, now, "m.id = ?3", &[id])?.pop().or(row_any(tx, project, *id)?.filter(|r| agent_sees(r, now, s))),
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
    if chain.is_empty() || (trust == Trust::Agent && !chain.iter().any(|r| (r.state == "active" && r.expires_ms > now) || (r.state == "superseded" && r.decision_retired && retired_until(r, s) > now))) {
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
    forget_as(conn, project, target, trust, confirm, &Guard::default(), s, w)
}

/// The user's words and the pair of table F that an agent gives to retire a decision or forget a chain with standing history.
#[derive(Default)]
pub struct Guard<'a> {
    pub host: &'a str,
    pub session: Option<&'a str>,
    pub revision: Option<i64>,
    pub state: Option<&'a str>,
    pub proof: Option<&'a Proof>,
}

pub const RETIRE_NEEDS: &str = "retiring a decision, or forgetting a chain that was ever standing, needs the user's own words in user_quote and the current expected_revision and expected_state";

/// What the guard of an agent write on a decision's topic decides: the quote and the matching pair, or the refusal.
fn guard_check(tx: &Connection, project: &str, g: &Guard, topic: &Topic) -> rusqlite::Result<Result<(), ForgetOutcome>> {
    if let Some(m) = state_problem(g.state, g.revision) {
        return Ok(Err(ForgetOutcome::NotAllowed(m.into())));
    }
    let refuse = |m: String| Ok(Err(ForgetOutcome::NotAllowed(m)));
    match resolve_quote(tx, &Who { host: g.host, session: g.session, project, trust: Trust::Agent }, g.proof)? {
        Q::Ok(_) => {}
        Q::Failed(c) => return refuse(quote_refusal(c)),
        Q::Absent => return refuse(RETIRE_NEEDS.into()),
    }
    let (Some(r), Some(st)) = (g.revision, g.state) else { return refuse(RETIRE_NEEDS.into()) };
    if (r, st) != (topic.revision(), topic.state()) {
        return Ok(Err(ForgetOutcome::Stale { current_revision: topic.revision(), current_state: topic.state() }));
    }
    Ok(Ok(()))
}

#[allow(clippy::too_many_arguments)]
pub fn forget_as(conn: &mut Connection, project: &str, target: Target, trust: Trust, confirm: Option<&str>, g: &Guard, s: &Settings, w: i64) -> rusqlite::Result<ForgetOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let out = (|| -> rusqlite::Result<ForgetOutcome> {
        let Some(f) = resolve(&tx, project, &target, trust, now, s)? else { return Ok(ForgetOutcome::NotFound) };
        if trust == Trust::Agent && f.chain.iter().any(|r| r.trust == "user") {
            return Ok(ForgetOutcome::NotAllowed(USER_DECISION.into()));
        }
        // a chain that was ever standing changes through the user's words only (0017 table B)
        if f.chain.iter().any(|r| r.standing) {
            match (trust, &f.topic) {
                (Trust::User, _) | (_, None) => return Ok(ForgetOutcome::NotAllowed(STANDING_FORGET_CLI.into())),
                (Trust::Agent, Some(t)) => {
                    let topic = topic_of(&tx, project, t, now, s)?;
                    if let Err(refusal) = guard_check(&tx, project, g, &topic)? {
                        return Ok(refusal);
                    }
                }
            }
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
        // the evidence of a forgotten row never comes back with a restore
        tx.execute(&format!("DELETE FROM decision_attest WHERE memory_id IN ({})", id_list(&f.chain.iter().map(|r| r.id).collect::<Vec<_>>())), [])?;
        for r in f.chain.iter().filter(|r| r.standing && r.state == "active") {
            standing_event(&tx, project, r.id, "retired", now)?;
        }
        release(&tx, &affected.iter().map(|r| r.id).collect::<Vec<_>>(), now)?;
        withdraw(&tx, &f.chain.iter().chain(&deps).map(|r| r.id).collect::<Vec<_>>())?;
        // the goal and items of a handoff document that were migrated from a row of the set go with it (0028 spec 8)
        let who = match trust {
            Trust::User => crate::handoff::Who::USER,
            Trust::Agent => crate::handoff::Who { actor: crate::handoff::Actor::Agent, host: g.host, session: g.session },
        };
        let set: Vec<i64> = affected.iter().map(|r| r.id).collect();
        crate::handoff::cut(&tx, &crate::handoff::Within::Project(project), &crate::handoff::Cut::Sources(&set), &who, ms(s.retention_checkpoint), w)?;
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
    /// The root's rows include a standing decision: it comes back only through an agent with the user's words.
    Standing,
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
            restored_mark(&tx, &[root_id])?;
            rehold(&tx, project, &[root_id])?;
            return Ok(RestoreOutcome::Unretired(root_id));
        }
        if rs.iter().any(|r| r.standing) {
            return Ok(RestoreOutcome::Standing);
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
        let ids: Vec<i64> = rs.iter().map(|r| r.id).collect();
        restored_mark(&tx, &ids)?;
        rehold(&tx, project, &ids)?;
        Ok(RestoreOutcome::Restored(ids))
    })()?;
    tx.commit()?;
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Purged {
    pub deleted: Vec<i64>,
    /// The handoff documents of the project that lost their goal and items, and the closed turns consumed without a summary (0028 spec 8).
    pub documents: usize,
    pub turns: usize,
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
    /// The project's handoff documents that hold anything, as (worktree, revision): a purge clears them all and its confirmation covers each.
    pub documents: Vec<(String, i64)>,
}

pub fn purge_plan(conn: &mut Connection, project: &str, target: Target, s: &Settings, w: i64) -> rusqlite::Result<Option<PurgePlan>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let plan = match resolve(&tx, project, &target, Trust::User, now, s)? {
        None => None,
        Some(f) => {
            let deps = dependents(&tx, project, &f)?;
            let keys = f.topic.is_some() || f.chain.iter().chain(&deps).any(|r| r.event_id.is_some());
            let mut rows = f.chain;
            rows.extend(deps);
            Some(PurgePlan { rows, tombstone_until: keys.then(|| now + ms(s.retention_grace)), documents: crate::handoff::documents(&tx, project)? })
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
pub fn purge_planned(conn: &mut Connection, project: &str, target: Target, planned: &[i64], documents: &[(String, i64)], s: &Settings, w: i64) -> rusqlite::Result<PurgeOutcome> {
    purge_inner(conn, project, target, Some((planned, documents)), s, w)
}

/// What a confirmed purge was planned against: its row ids and its (worktree, revision) documents.
type Planned<'a> = (&'a [i64], &'a [(String, i64)]);

fn purge_inner(conn: &mut Connection, project: &str, target: Target, planned: Option<Planned>, s: &Settings, w: i64) -> rusqlite::Result<PurgeOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let Some(f) = resolve(&tx, project, &target, Trust::User, now, s)? else {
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
    // the documents are part of the plan: one created, deleted or edited since (a new revision) gives another plan and deletes nothing
    let docs = crate::handoff::documents(&tx, project)?;
    if planned.is_some_and(|(p, d)| sorted(p) != sorted(&ids) || d != docs.as_slice()) {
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
    tx.execute(&format!("DELETE FROM task WHERE head_id IN ({})", id_list(&ids)), [])?;
    // exactly the marks of the rows just deleted, by their ids: no other key is read or touched
    let marks: Vec<String> = ids.iter().flat_map(|id| [format!("'seg_{id}'"), format!("'rst_{id}'")]).collect();
    tx.execute(&format!("DELETE FROM meta WHERE k IN ({})", marks.join(", ")), [])?;
    // a document may hold a copy of the purged text: every document of the project is cleared, and the closed turns that could write
    // it back are consumed without a summary, in this transaction (0028 spec 8)
    let documents = crate::handoff::cut(&tx, &crate::handoff::Within::Project(project), &crate::handoff::Cut::All, &crate::handoff::Who::USER, ms(s.retention_checkpoint), w)?.len();
    let turns = crate::summarizer::turn::consume_closed(&tx, &crate::handoff::Within::Project(project), ms(s.retention_checkpoint))?;
    tx.commit()?;
    Ok(PurgeOutcome::Done(Purged { deleted: ids, documents, turns, complete: finish_delete(conn)? }))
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

/// A session row the summarizer's state keeps (0018 spec 4): input or a retry waits, a hold is recorded, or an open turn's first piece was read under a worktree (`summary_open_*`, written in the
/// transaction that starts the run, so a prune cannot take a row between the daemon's read and that start), or a turn row or a live identity
/// mark of the session (live at the clock the caller names) exists, or the flag of the pending state of before 0022 is still set (D3 or an
/// exclusion ends it). No prune takes it, however long ago its last hook was.
fn unsent(now: &str) -> String {
    format!(
        "pending_ms IS NULL AND retry_ms IS NULL AND hold_reason IS NULL
    AND NOT EXISTS (SELECT 1 FROM turn t WHERE t.host = session.host AND t.session_id = session.session_id)
    AND NOT EXISTS (SELECT 1 FROM turn_mark m WHERE m.host = session.host AND m.session_id = session.session_id AND m.expires_ms > {now})
    AND legacy = 0
    AND NOT EXISTS (SELECT 1 FROM meta WHERE meta.k = 'summary_open_' || session.host || '_' || session.session_id)"
    )
}

/// A session a prune may take: its host, session id, `hook_seq` and `summary_offset` when the daemon read its process and file state
/// (outside the write lock).
pub type Idle = (String, String, i64, Option<i64>);

/// The sessions the 30-day prune could take, as far as the database tells: old enough and holding no unsent state. The daemon
/// reads process and file state of these outside the write lock and hands back the ones that are neither live nor running.
pub fn stale_sessions(conn: &Connection, w: i64) -> rusqlite::Result<Vec<Idle>> {
    let mut st = conn.prepare(&format!("SELECT host, session_id, hook_seq, summary_offset FROM session WHERE last_seen_ms < ?1 AND {}", unsent("?2")))?;
    st.query_map(params![w - AUX_RETENTION, w], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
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
    let standing_grace = ms(loaded.settings.retention_standing_grace);
    // the rows this prune deletes, as a condition on alias `a` with ?1 grace, ?2 now and ?4 the standing grace: a standing row that
    // a revision or a retirement replaced, and a decision retired explicitly, wait from `retired_ms` (forget and restore move
    // `state_changed_ms`, never that); every other row that left `active` waits from its state change
    let gone = |a: &str| {
        format!(
            "({a}.expires_ms + ?1 <= ?2 OR ({a}.state <> 'active' AND
               coalesce(CASE WHEN {a}.state = 'superseded' AND ({a}.standing = 1 OR {a}.decision_retired = 1) THEN {a}.retired_ms END, {a}.state_changed_ms, {a}.created_ms)
               + CASE WHEN {a}.standing = 1 AND {a}.state = 'superseded' THEN ?4 ELSE ?1 END <= ?2))"
        )
    };
    // the due rows, selected once in ascending seq through the index of the live reads (its expiry and state columns settle most rows
    // before the table is read): every later step works on this set, and `gone` stays the one statement of the rule
    let ids: Vec<i64> = tx
        .prepare(&format!("SELECT m.id FROM memory m INDEXED BY memory_live WHERE {} ORDER BY m.seq", gone("m")))?
        .query_map(params![grace, n.now, 0, standing_grace], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    // one bound list for every step (never a growing statement)
    let list = serde_json::to_string(&ids).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let children = relink(&tx, &gone, &ids, &list, grace, standing_grace, n.now)?;
    // a task goes with its head (a held head is never in the set), never by a scan of every task
    tx.execute("DELETE FROM task WHERE head_id IN (SELECT value FROM json_each(?1))", [&list])?;
    // the marks of exactly the rows about to be deleted, by their ids: never a pattern over the other keys
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE k >= 'seg_' AND k < 'seg_~')", [], |r| r.get(0))? {
        tx.execute("DELETE FROM meta WHERE k IN (SELECT 'seg_' || value FROM json_each(?1))", [&list])?;
    }
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE k >= 'rst_' AND k < 'rst_~')", [], |r| r.get(0))? {
        tx.execute("DELETE FROM meta WHERE k IN (SELECT 'rst_' || value FROM json_each(?1))", [&list])?;
    }
    let deleted = tx.execute("DELETE FROM memory WHERE id IN (SELECT value FROM json_each(?1))", [&list])?;
    let documents = crate::handoff::prune(&tx, n.now, grace, ms(loaded.settings.retention_checkpoint))?;
    db::trim_missing_sources(&tx, Some(&children))?;
    tx.execute("DELETE FROM metrics WHERE at_ms < ?1", [n.now - AUX_RETENTION])?;
    tx.execute("DELETE FROM summary_log WHERE at_ms < ?1", [n.now - AUX_RETENTION])?;
    let old = n.now - AUX_RETENTION;
    match idle {
        None => {
            // the rows about to go, so that what is kept for each by exact key goes with it (U120)
            let rows: Vec<(String, String)> = {
                let mut st = tx.prepare(&format!("SELECT host, session_id FROM session WHERE last_seen_ms < ?1 AND {}", unsent("?2")))?;
                st.query_map(params![old, n.now], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?
            };
            let n = tx.execute(&format!("DELETE FROM session WHERE last_seen_ms < ?1 AND {}", unsent("?2")), params![old, n.now])?;
            for (h, s) in rows {
                tx.execute("DELETE FROM meta WHERE k=?1 AND NOT EXISTS (SELECT 1 FROM session WHERE host=?2 AND session_id=?3)", params![crate::exclusion::mid_key(&h, &s), h, s])?;
                if !tx.query_row("SELECT EXISTS(SELECT 1 FROM session WHERE host=?1 AND session_id=?2)", params![h, s], |r| r.get(0))? {
                    crate::taskctl::forget_requests(&tx, &h, &s)?;
                    crate::summarizer::excerpt::forget_rewind(&tx, &h, &s)?;
                    crate::summarizer::forget_labels(&tx, &h, &s)?;
                }
            }
            n
        }
        Some(list) => {
            let mut gone = 0;
            for (h, s, seq, offset) in list {
                let n = tx.execute(
                    &format!("DELETE FROM session WHERE host=?1 AND session_id=?2 AND hook_seq=?3 AND summary_offset IS ?4 AND last_seen_ms < ?5 AND (turn_open=0 OR host_pid IS NOT NULL) AND {}", unsent("?6")),
                    params![h, s, seq, offset, old, n.now],
                )?;
                if n > 0 {
                    tx.execute("DELETE FROM meta WHERE k=?1", [crate::exclusion::mid_key(h, s)])?;
                    crate::taskctl::forget_requests(&tx, h, s)?;
                    crate::summarizer::excerpt::forget_rewind(&tx, h, s)?;
                    crate::summarizer::forget_labels(&tx, h, s)?;
                }
                gone += n;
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
           WHERE worktree_id IS NOT NULL UNION SELECT project_id FROM session UNION SELECT worktree_id FROM session
           UNION SELECT project_id FROM handoff UNION SELECT worktree_id FROM handoff)",
        [],
    )?;
    meta_put(&tx, "last_prune_ms", Some(n.now))?;
    tx.commit()?;
    Ok(PruneOutcome::Done { deleted, complete: cleanup(conn, deleted + tombs + documents > 0)? })
}

/// Prune relink (0012 spec 3): each row the prune deletes, in ascending `seq`, gives each child (a row naming it) every
/// parent of its own that exists and survives this prune, and every parent row with a topic (an anchor). A parent this
/// prune deletes is older, so its own parents already reached the row. The child keeps its row naming the deleted one.
/// `ids` are the due rows (ascending `seq`) and `list` the same ids as one JSON array for the bound steps. Returns the children: the checkpoints the missing-source cleanup then trims.
fn relink(tx: &Transaction, gone: &dyn Fn(&str) -> String, ids: &[i64], list: &str, grace: i64, standing_grace: i64, now: i64) -> rusqlite::Result<Vec<i64>> {
    let mut link = tx.prepare(&format!(
        "INSERT INTO memory_source(memory_id, source_id, source_topic, source_title)
         SELECT c.memory_id, p.source_id, p.source_topic, p.source_title
         FROM memory_source c JOIN memory_source p ON p.memory_id = c.source_id
         WHERE c.source_id = ?3 AND (p.source_topic IS NOT NULL OR EXISTS(SELECT 1 FROM memory e WHERE e.id = p.source_id AND NOT {}))
         ON CONFLICT(memory_id, source_id) DO NOTHING",
        gone("e")
    ))?;
    for m in ids {
        link.execute(params![grace, now, m, standing_grace])?;
    }
    tx.prepare("SELECT DISTINCT memory_id FROM memory_source WHERE source_id IN (SELECT value FROM json_each(?1))")?
        .query_map([list], |r| r.get(0))?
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
    /// The handoff documents (0028): their expiry is `updated_ms + retention.checkpoint`.
    #[serde(default)]
    pub handoff: Shift,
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
             FROM (SELECT kind, expires_ms, {new} AS new FROM memory WHERE state = 'active' AND standing = 0 AND expires_ms > ?1 AND NOT (kind = 'checkpoint' AND expires_ms = {HELD_SQL})) WHERE new <> expires_ms GROUP BY 1, 2"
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
    {
        let mut st = tx.prepare(
            "SELECT CASE WHEN new = ?1 THEN 0 WHEN new < expires_ms THEN 1 ELSE 2 END, count(*)
             FROM (SELECT expires_ms, max(updated_ms + ?2, ?1) AS new FROM handoff WHERE expires_ms > ?1) WHERE new <> expires_ms GROUP BY 1",
        )?;
        let mut counts = st.query(params![n.now, ms(s.retention_checkpoint)])?;
        while let Some(r) = counts.next()? {
            let (how, n): (i64, i64) = (r.get(0)?, r.get(1)?);
            match how {
                0 => plan.handoff.hidden += n as usize,
                1 => plan.handoff.earlier += n as usize,
                _ => plan.handoff.later += n as usize,
            }
        }
    }
    let out = match apply {
        None => RetentionOutcome::Plan(plan),
        Some(p) if *p != plan => RetentionOutcome::Changed,
        Some(_) => {
            tx.execute(&format!("UPDATE memory SET expires_ms = {new} WHERE state = 'active' AND standing = 0 AND expires_ms > ?1 AND NOT (kind = 'checkpoint' AND expires_ms = {HELD_SQL}) AND {new} <> expires_ms"), args)?;
            tx.execute(
                "UPDATE handoff SET expires_ms = max(updated_ms + ?2, ?1) WHERE expires_ms > ?1 AND max(updated_ms + ?2, ?1) <> expires_ms",
                params![n.now, ms(s.retention_checkpoint)],
            )?;
            RetentionOutcome::Applied(plan)
        }
    };
    tx.commit()?;
    Ok(out)
}
