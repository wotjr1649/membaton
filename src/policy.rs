//! Lifetime rules (spec sections 5-7): the clock rule, decision and checkpoint writes,
//! supersede, `event_id` retransmission, forget and restore, purge, tombstones, prune and eviction.
//! Every time is integer UTC milliseconds; the caller passes the wall clock `w`, so tests inject it.

use crate::anchor::{Anchor, Cite};
use crate::evidence::{Proof, Verified};
use crate::language::Language;
use crate::redact::{self, Opts};
use crate::sanitize::{self, Excess};
use crate::scope::{GitState, Host, sha256_hex};
use crate::settings::{Cap, Loaded, Settings};
use crate::{db, search};
use rusqlite::{Connection, OptionalExtension, ToSql, Transaction, TransactionBehavior, named_params, params};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;

pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 24 * HOUR;
/// The fixed absolute limit of a decision chain.
pub const DECISION_ABS_LIMIT: i64 = 365 * DAY;
/// `metrics`, `summary_log` and `session` rows older than this are pruned.
pub const AUX_RETENTION: i64 = 30 * DAY;
pub const USER_DECISION: &str = "This decision was entered through the CLI; change it with the CLI.";
pub const FORGOTTEN_TOPIC: &str = "forgotten topic";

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

/// The kinds of an item; a row of any other kind is a `checkpoint`.
pub const ITEM_KINDS: [&str; 5] = ["decision", "fact", "lesson", "reference", "preference"];
/// Every kind a row can have.
pub const KINDS: [&str; 6] = ["decision", "fact", "lesson", "reference", "preference", "checkpoint"];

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
/// state (the schema migration's release of the held expiries). Unlike `peek_now` it answers in every state: a backward jump gives `high_water_ms`, a jump that the rule would accept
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
    /// An item whose chain is in conflict: the other row is live too.
    pub conflicted: bool,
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
                (m.standing = 1 AND EXISTS (SELECT 1 FROM decision_flag f WHERE f.memory_id = m.id)),
                (SELECT o.expires_ms FROM memory o WHERE o.id = m.conflict_id AND o.state = 'active')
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
                conflicted: state == "active" && expires > now && r.get::<_, Option<i64>>(15)?.is_some_and(|other| other > now),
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
/// (`inject.stale.promote_before_expiry`). A row is expired from `expires_ms <= :now`, as recall stops, and is gone from
/// `expires_ms + :grace <= :now`, as prune deletes it. Each has an `_IN` form with the same text limited by `:project`, the pruned
/// path of the session-start hook, which must not enumerate every project in a latency-sensitive call.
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

/// The doctor's near-expiry selection: expiring within `:soon` or, with `:old`, verified that long ago (0011 spec 8); the notices use the
/// same text without the verification clause.
pub const EXPIRING_OR_OLD_DECISIONS: &str = expiring_decisions!("", " OR :now - m.verified_ms >= :old", "");
/// The scoped forms read the project's active decisions through the partial decision index (`memory_dec_trust`), so the project's
/// checkpoints, other worktrees and other projects are never crossed.
pub const EXPIRING_DECISIONS_IN: &str = expiring_decisions!(" INDEXED BY memory_dec_trust", "", " AND m.project_id = :project");
pub const EXPIRED_DECISIONS: &str = expired_decisions!("", "");
pub const EXPIRED_DECISIONS_IN: &str = expired_decisions!(" INDEXED BY memory_dec_trust", " AND m.project_id = :project");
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

/// `memory_get` (0017 spec 4): `get`, and for an item also its expired, retired or superseded state until its deadline, with the
/// chain's head read in one snapshot. A checkpoint stays live only; no forgotten, ordinary superseded or other project's row is returned.
pub fn get_view(conn: &Connection, project: &str, id: i64, w: i64, s: &Settings) -> rusqlite::Result<Option<(Row, Sources, Option<DecisionView>)>> {
    let now = clock(conn, w)?.now;
    let tx = conn.unchecked_transaction()?; // read only: it ends with the snapshot
    let Some(r) = row_any(&tx, project, id)? else { return Ok(None) };
    let view = if r.kind != "checkpoint" {
        let (state, until) = match r.state.as_str() {
            "active" if r.expires_ms > now => ("live", None),
            "active" if !r.standing && r.expires_ms.saturating_add(ms(s.retention_grace)) > now => ("expired", Some(r.expires_ms.saturating_add(ms(s.retention_grace)))),
            "superseded" if r.decision_retired && retired_until(&r, s) > now => ("retired", Some(retired_until(&r, s))),
            "superseded" if r.standing && r.retired_ms.is_some() && retired_until(&r, s) > now => ("superseded", Some(retired_until(&r, s))),
            _ => return Ok(None),
        };
        let Some((t, _)) = chain_for(&tx, project, Some(id), None, now, s)? else { return Ok(None) };
        Some(DecisionView { state, standing: r.standing, until, current_revision: t.revision(), current_state: t.state() })
    } else if r.state == "active" && r.expires_ms > now {
        None
    } else {
        return Ok(None);
    };
    let mut titles = source_titles(&tx, id)?;
    // resolved in this snapshot with the same `now`, so the read advances the clock once
    (titles.relies_ids, titles.relies) = crate::inject::relies_items(&tx, &r, now)?.into_iter().unzip();
    Ok(Some((r, titles, view)))
}

/// What a read says of an item beside its text (0034 spec 5): how it was verified, the other row of its conflict and its anchors. Whether an
/// anchor holds is judged apart, outside the connection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemMeta {
    pub verification: String,
    pub conflicts_with: Option<i64>,
    pub anchors: Vec<Anchor>,
}

impl ItemMeta {
    /// The verification as shown: `conflicted` while the other row is live, else `drifted` for an anchored item with an anchor that does not
    /// hold (`holds`, one per anchor; unchecked and unreadable are no evidence), else what is stored.
    pub fn label(&self, holds: &[Option<bool>]) -> &str {
        match self.verification.as_str() {
            _ if self.conflicts_with.is_some() => "conflicted",
            "anchored" if holds.contains(&Some(false)) => "drifted",
            v => v,
        }
    }
}

/// [`ItemMeta`] of the item `id` at `now`.
/// An entry's record can name a row prune has deleted; [`left_out`] and the labels take that as nothing to say.
pub fn item_meta(conn: &Connection, id: i64, now: i64) -> rusqlite::Result<ItemMeta> {
    let (verification, other, state): (String, Option<i64>, String) =
        conn.query_row("SELECT verification, conflict_id, state FROM memory WHERE id = ?1", [id], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?;
    let conflicts_with = match other.filter(|_| state == "active") {
        Some(o) => conn.query_row("SELECT id FROM memory WHERE id = ?1 AND state = 'active' AND expires_ms > ?2", params![o, now], |x| x.get(0)).optional()?,
        None => None,
    };
    let anchors = conn
        .prepare_cached("SELECT path, lines, sha, first_sha FROM item_anchor WHERE memory_id = ?1 ORDER BY n")?
        .query_map([id], |x| Ok(Anchor { path: x.get(0)?, lines: x.get(1)?, sha: x.get(2)?, first_sha: x.get(3)? }))?
        .collect::<Result<_, _>>()?;
    Ok(ItemMeta { verification, conflicts_with, anchors })
}

/// Records the items a session is given (0034 spec 5): those of an answer and those its document entries record. A checkpoint is no
/// item, and a session that is not registered has nothing to record.
pub fn record_shown(conn: &Connection, host: &str, session: &str, ids: &[i64]) -> rusqlite::Result<()> {
    record_rows(conn, host, session, ids, "0", "DO UPDATE SET title_only = 0 WHERE title_only <> 0")
}

/// Records the items of which a session is given the title alone (0059 spec 3); one it was given before stays as it is.
pub fn record_listed(conn: &Connection, host: &str, session: &str, ids: &[i64]) -> rusqlite::Result<()> {
    record_rows(conn, host, session, ids, "1", "DO NOTHING")
}

fn record_rows(conn: &Connection, host: &str, session: &str, ids: &[i64], title_only: &str, there: &str) -> rusqlite::Result<()> {
    let mut st = conn.prepare_cached(&format!(
        "INSERT INTO item_shown(host, session_id, memory_id, title_only)
         SELECT ?1, ?2, id, {title_only} FROM memory WHERE id = ?3 AND kind <> 'checkpoint' AND EXISTS(SELECT 1 FROM session WHERE host = ?1 AND session_id = ?2)
         ON CONFLICT(host, session_id, memory_id) {there}"
    ))?;
    for id in ids {
        st.execute(params![host, session, id])?;
    }
    Ok(())
}

/// The two reads of the list of titles at a start (0059 spec 2), of `memory_titles` alone: the newest live facts and lessons, a merge of one
/// range of each kind, and how many live facts, lessons and references there are. The terms with literals are those of the partial index,
/// which a kind in a parameter would not match.
pub const TITLES_SQL: &str = "SELECT id, title, seq FROM memory INDEXED BY memory_titles
       WHERE project_id = ?1 AND kind = 'fact' AND kind IN ('fact','lesson','reference') AND state = 'active' AND expires_ms > ?2
     UNION ALL SELECT id, title, seq FROM memory INDEXED BY memory_titles
       WHERE project_id = ?1 AND kind = 'lesson' AND kind IN ('fact','lesson','reference') AND state = 'active' AND expires_ms > ?2
     ORDER BY seq DESC LIMIT 40";
pub const TITLES_LIVE_SQL: &str = "SELECT count(*) FROM memory INDEXED BY memory_titles
     WHERE project_id = ?1 AND kind IN ('fact','lesson','reference') AND state = 'active' AND expires_ms > ?2";

/// The id and title of the newest 40 live facts and lessons of a project, newest first.
pub fn newest_titles(conn: &Connection, project: &str, now: i64) -> rusqlite::Result<Vec<(i64, String)>> {
    conn.prepare_cached(TITLES_SQL)?.query_map(params![project, now], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
}

/// The live facts, lessons and references of a project.
pub fn titles_live(conn: &Connection, project: &str, now: i64) -> rusqlite::Result<usize> {
    conn.prepare_cached(TITLES_LIVE_SQL)?.query_row(params![project, now], |r| r.get::<_, i64>(0)).map(|n| n as usize)
}

/// The items among `ids` that stand by their anchors, each with them: their files are read without the connection.
pub fn cited(conn: &Connection, ids: &[i64]) -> rusqlite::Result<Vec<(i64, Vec<Anchor>)>> {
    let mut out = Vec::new();
    for id in ids {
        let anchored: bool = conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM memory WHERE id = ?1 AND verification = 'anchored')")?.query_row([id], |x| x.get(0))?;
        if anchored {
            out.push((*id, item_meta(conn, *id, 0)?.anchors));
        }
    }
    Ok(out)
}

/// Whether an answer that injects memory leaves the item out (0034 spec 5): it is in conflict, or it was found drifted in the reading
/// worktree (`drifted`, judged outside the connection from [`cited`]).
pub fn left_out(conn: &Connection, id: i64, now: i64, drifted: Option<&HashSet<i64>>) -> rusqlite::Result<bool> {
    Ok(drifted.is_some_and(|d| d.contains(&id)) || item_meta(conn, id, now).optional()?.is_some_and(|m| m.conflicts_with.is_some()))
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
     WHERE m.project_id = ?1 AND m.standing = 1 AND m.state = 'active' AND m.expires_ms > ?2
     ORDER BY m.verified_ms DESC, m.seq DESC LIMIT ?3";
pub const STANDING_IDS_SQL: &str = "SELECT m.id FROM memory m INDEXED BY standing_order
     WHERE m.project_id = ?1 AND m.standing = 1 AND m.state = 'active' AND m.expires_ms > ?2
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
    /// The ids of the decisions `relies` lists: a detail that shows the line gives them.
    pub relies_ids: Vec<i64>,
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
    Ok(Sources { relies: Vec::new(), relies_ids: Vec::new(), titles, more: (all as usize).saturating_sub(SOURCE_TITLES) })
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

pub const SECRET_TOPIC_KEY: &str = "topic_key looks like a secret; use a non-secret topic";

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

/// Whether a topic holds a secret, as written or in its normal form, by the topic key's redaction (entropy off).
fn topic_is_secret(t: &str, token: Option<&str>) -> bool {
    let holds = |s: &str| redact::redact(s, &Opts { entropy: false, daemon_token: token }) != s;
    holds(t) || normalize_topic_key(t).is_some_and(|n| holds(&n))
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

pub(crate) fn red(s: &str, token: Option<&str>) -> String {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// `replayed`: the same `event_id` with the same content; the first result is returned.
    Written { id: i64, revision: i64, seq: i64, replayed: bool },
    /// `expected_revision` differs from the head (0 when there is no live head).
    Conflict { current_revision: i64 },
    /// The guarded pair (`expected_revision`, `expected_state`) is not the topic's (0017 table F).
    Stale { current_revision: i64, current_state: &'static str },
    /// The write says what the active item says and verifies nothing, or the active item is confirmed and the write is not: nothing is
    /// stored (different search words replace the item's). `reason`: why a standing intent was not applied.
    Unchanged { id: i64, revision: i64, reason: Option<&'static str> },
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

/// A write of an item of any kind (0034 spec 2). A write that names neither `id` nor `topic_key` starts a new item.
#[derive(Default)]
pub struct ItemInput<'a> {
    /// None: the kind of the active item, else `decision`.
    pub kind: Option<&'a str>,
    /// The item this one replaces.
    pub id: Option<i64>,
    pub topic_key: Option<&'a str>,
    pub title: &'a str,
    pub body: &'a str,
    /// Search words: indexed, never shown.
    pub words: Option<&'a str>,
    /// The anchors as given (part of the retransmission digest) and as read from the worktree before the transaction.
    pub cites: &'a [Cite],
    pub anchors: &'a [Anchor],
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

/// The titles of the live standing decisions and preferences of `project` among `ids`, in the order given: each id is one primary-key probe.
/// A reference to one that is retired, expired, forgotten, purged, ordinary or of another project resolves to nothing.
pub fn live_standing_titles(conn: &Connection, project: &str, now: i64, ids: &[i64]) -> rusqlite::Result<Vec<(i64, String)>> {
    let mut st = conn.prepare_cached(
        "SELECT title FROM memory WHERE id = ?1 AND project_id = ?2 AND standing = 1 AND state = 'active' AND expires_ms > ?3",
    )?;
    let mut out = Vec::new();
    for id in ids.iter().take(MAX_REFERENCES) {
        if let Some(t) = st.query_row(params![id, project, now], |r| r.get::<_, String>(0)).optional()? {
            out.push((*id, t));
        }
    }
    Ok(out)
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
    words: Option<&'a str>,
    verification: &'static str,
    /// The chain the row joins (None: it starts one), and whether it is stored beside the active item, in conflict with it.
    thread: Option<i64>,
    conflict_id: Option<i64>,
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

fn insert(tx: &Connection, o: &Origin, r: &NewRow, now: i64) -> rusqlite::Result<(i64, i64)> {
    let seq = next_seq(tx)?;
    let (norm, fts) = search::index_row(r.title, &indexed_body(r.index_body, r.words));
    tx.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust,
           revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence,
           occurred_ms, verified_ms, created_ms, expires_ms, standing, attest_sha, standing_note, words, verification, thread, aside, conflict_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?26, ?21, ?20, ?22, ?23, ?24, ?25, ?27, ?28, ?29, ?30, ?31)",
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
            r.occurred_ms,
            r.words,
            r.verification,
            r.thread,
            r.conflict_id.is_some(),
            r.conflict_id
        ],
    )?;
    Ok((tx.last_insert_rowid(), seq))
}

/// The body as the search index takes it: the search words after it.
pub(crate) fn indexed_body(body: &str, words: Option<&str>) -> String {
    match words {
        Some(w) => format!("{body}\n{w}"),
        None => body.to_string(),
    }
}

/// The tombstone key of a forgotten item without a topic (0034 spec 6): the digest of its title and body after NFC, lowercasing and joining
/// runs of whitespace.
pub fn text_key(title: &str, body: &str) -> String {
    let norm = |s: &str| s.nfc().collect::<String>().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
    format!("sha256:{}", sha256_hex(json!([norm(title), norm(body)]).to_string().as_bytes()))
}

fn tombstone_live(tx: &Connection, project: &str, key_type: &str, key: &str, at: i64) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM tombstone WHERE project_id=?1 AND key_type=?2 AND key=?3 AND until_ms > ?4)",
        params![project, key_type, key, at],
        |r| r.get(0),
    )
}

/// The retransmission check, done before every other check. `guard` is `hw` (section 6 item 3.2).
fn replay(tx: &Connection, project: &str, event_id: Option<&str>, payload: &str, guard: i64) -> rusqlite::Result<Option<Outcome>> {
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

/// A chain in one snapshot (0017 table F; a topic's, or an item's without one): its active item (the live row, the one not aside first; else an
/// expired one) or else its explicitly retired row still within grace. Older superseded rows are never the head.
pub struct Topic {
    pub active: Option<Row>,
    /// The other live row while the chain is in conflict.
    pub beside: Option<Row>,
    /// The chain's number; None while the topic has no retained row.
    pub thread: Option<i64>,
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
    let first = conn.prepare_cached(&active_head_sql())?.query_map(params![project, topic], row)?.collect::<rusqlite::Result<Vec<_>>>()?.pop();
    let aside = conn.prepare_cached(&aside_head_sql())?.query_map(params![project, topic], row)?.collect::<rusqlite::Result<Vec<_>>>()?.pop();
    let newest = |conn: &Connection| conn.query_row(TOPIC_NEWEST_SQL, params![project, topic], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional();
    chain_head(conn, first, aside, &newest, now, s)
}

/// A chain without a topic, by its number.
fn thread_of(conn: &Connection, project: &str, thread: i64, now: i64, s: &Settings) -> rusqlite::Result<Topic> {
    let mut rows = conn
        .prepare_cached(&format!("SELECT {COLS} FROM memory m INDEXED BY one_active_chain WHERE m.thread = ?1 AND m.project_id = ?2 AND m.state = 'active' ORDER BY m.aside"))?
        .query_map(params![thread, project], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let second = (rows.len() > 1).then(|| rows.pop()).flatten();
    let newest = |conn: &Connection| {
        conn.query_row(
            "SELECT id, revision, decision_retired, thread FROM memory INDEXED BY chain_history WHERE thread = ?1 AND project_id = ?2 AND state = 'superseded' ORDER BY revision DESC LIMIT 1",
            params![thread, project],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
    };
    chain_head(conn, rows.pop(), second, &newest, now, s)
}

/// The number of a row's chain.
fn thread_at(conn: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row("SELECT thread FROM memory WHERE id = ?1", [id], |r| r.get(0))
}

/// (id, revision, explicitly retired, thread) of a chain's newest superseded row.
type Newest = Option<(i64, i64, bool, Option<i64>)>;

/// The head of a chain from its at most two active rows (the one not aside first) and, without any, its newest superseded one.
fn chain_head(conn: &Connection, first: Option<Row>, second: Option<Row>, newest: &dyn Fn(&Connection) -> rusqlite::Result<Newest>, now: i64, s: &Settings) -> rusqlite::Result<Topic> {
    let live = |r: &Option<Row>| r.as_ref().is_some_and(|r| r.expires_ms > now);
    let (active, beside) = match (first, second) {
        (Some(a), Some(b)) if a.expires_ms > now => (Some(a), Some(b).filter(|b| b.expires_ms > now)),
        (a, b) => {
            if live(&b) {
                (b, None)
            } else {
                (a.or(b), None)
            }
        }
    };
    if let Some(a) = &active {
        let thread = thread_at(conn, a.id)?;
        return Ok(Topic { active, beside, thread, retired: None, stale_marks: Vec::new(), old_revision: 0 });
    }
    // no active row: the newest retained older row is the only one that can matter (a retired head is always the newest; forgotten rows
    // never count, older ones are history), read by the index of the chain's history as one scalar row, then at most that one row in full
    let Some((id, old_revision, marked, thread)) = newest(conn)? else { return Ok(Topic { active, beside, thread: None, retired: None, stale_marks: Vec::new(), old_revision: 0 }) };
    let head = if marked { meta_rows(conn, "m.id = ?1", &[&id])?.pop().filter(|r| retired_until(r, s) > now) } else { None };
    let stale_marks = if marked && head.is_none() { vec![id] } else { Vec::new() };
    Ok(Topic { active, beside, thread, retired: head, stale_marks, old_revision })
}

/// The active head's read: at most one row by the unique `one_active_decision` index, named so the planner cannot take the topic's whole
/// history (`decision_history`) and sort it, and no ORDER BY since the index allows one row. The plan checks judge this very text.
pub fn active_head_sql() -> String {
    format!("SELECT {COLS} FROM memory m INDEXED BY one_active_decision WHERE m.project_id = ?1 AND m.topic_key = ?2 AND m.state = 'active' AND m.aside = 0")
}

/// The topic's row stored beside the active one, if any.
fn aside_head_sql() -> String {
    format!("SELECT {COLS} FROM memory m INDEXED BY one_aside_topic WHERE m.project_id = ?1 AND m.topic_key = ?2 AND m.state = 'active' AND m.aside = 1")
}

/// The newest retained older row of a topic that has no active one, as (id, revision, explicitly retired, chain): a scalar projection read
/// backwards along `decision_history` and stopped at the first superseded row. Per topic and per project, whatever the project holds
/// besides; `INDEXED BY` makes a missing index an error, never a silent scan.
pub const TOPIC_NEWEST_SQL: &str = "SELECT id, revision, decision_retired, thread FROM memory INDEXED BY decision_history
    WHERE project_id = ?1 AND topic_key = ?2 AND state = 'superseded' ORDER BY revision DESC LIMIT 1";

/// The chain a write, a read or a retirement is about: by `id` (the row's topic when it has one) or by topic; an unknown id is None.
/// With it, the row's own topic when it was named by id.
fn chain_for(conn: &Connection, project: &str, id: Option<i64>, topic: Option<&str>, now: i64, s: &Settings) -> rusqlite::Result<Option<(Topic, Option<String>)>> {
    let Some(id) = id else {
        let chain = match topic {
            Some(t) => topic_of(conn, project, t, now, s)?,
            None => Topic { active: None, beside: None, thread: None, retired: None, stale_marks: Vec::new(), old_revision: 0 },
        };
        return Ok(Some((chain, None)));
    };
    let found: Option<(Option<i64>, Option<String>)> = conn
        .query_row("SELECT thread, topic_key FROM memory WHERE id = ?1 AND project_id = ?2 AND kind <> 'checkpoint' AND state <> 'forgotten'", params![id, project], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((thread, own)) = found else { return Ok(None) };
    let chain = match (&own, thread) {
        (Some(t), _) => topic_of(conn, project, t, now, s)?,
        (None, t) => thread_of(conn, project, t.unwrap_or(id), now, s)?,
    };
    Ok(Some((chain, own)))
}

/// Settles a chain before a transaction writes on, retires or forgets rows of it, and after a prune deleted rows of it (0034 spec 2): expired
/// active rows become superseded, and when no row is left on the other side, the one stored aside takes its place.
fn settle(tx: &Connection, thread: i64, now: i64) -> rusqlite::Result<()> {
    tx.execute("UPDATE memory SET state = 'superseded', state_changed_ms = ?2 WHERE thread = ?1 AND state = 'active' AND expires_ms <= ?2", params![thread, now])?;
    tx.execute(
        "UPDATE memory SET aside = 0, conflict_id = NULL WHERE thread = ?1 AND state = 'active' AND aside = 1
           AND NOT EXISTS (SELECT 1 FROM memory WHERE thread = ?1 AND state = 'active' AND aside = 0)",
        [thread],
    )?;
    Ok(())
}

/// The one text that refuses a wrong id, revision or state (0034 spec 2.2): what is current now, so the caller can read it and write again.
pub fn stale_refusal(current_revision: i64, current_state: &str, current_id: Option<i64>) -> String {
    let current = json!({"current_id": current_id, "current_revision": current_revision, "current_state": current_state});
    format!("conflict: the current revision is {current_revision}; read it and write again {current}")
}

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

/// The pair of table F of the chain a write names, by id or by topic, read before a quote is checked: the base an automatic promotion must
/// still find. None for an unknown id or an invalid topic.
pub fn observed_item(conn: &Connection, project: &str, id: Option<i64>, topic_key: Option<&str>, w: i64, s: &Settings) -> rusqlite::Result<Option<Observed>> {
    let topic = match topic_key {
        Some(t) => match stored_topic(t, None) {
            Some(t) => Some(t),
            None => return Ok(None),
        },
        None => None,
    };
    let now = clock(conn, w)?.now;
    Ok(chain_for(conn, project, id, topic.as_deref(), now, s)?.map(|(t, _)| (t.revision(), t.state(), t.head().map(|h| h.id))))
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
    /// The active item a row stored beside it disagrees with, while both are live.
    pub conflicts_with: Option<i64>,
}

pub fn decision_result(conn: &Connection, project: &str, id: i64, w: i64, s: &Settings) -> rusqlite::Result<Written> {
    let now = clock(conn, w)?.now;
    let tx = conn.unchecked_transaction()?;
    let (standing, reason, expires_ms): (bool, Option<String>, i64) = tx.query_row(
        "SELECT standing, standing_note, expires_ms FROM memory WHERE project_id=?1 AND id=?2",
        params![project, id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let Some((t, _)) = chain_for(&tx, project, Some(id), None, now, s)? else { return Err(rusqlite::Error::QueryReturnedNoRows) };
    let conflicts_with = tx
        .query_row(
            "SELECT o.id FROM memory m JOIN memory o ON o.id = m.conflict_id WHERE m.id = ?1 AND m.aside = 1 AND m.state = 'active' AND o.state = 'active' AND o.expires_ms > ?2",
            params![id, now],
            |r| r.get(0),
        )
        .optional()?;
    Ok(Written { standing, reason, expires_ms, current_revision: t.revision(), current_state: t.state(), conflicts_with })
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
            if still_bound(tx, b)? && mine { Q::Ok(v) } else { Q::Failed("unbound") }
        }
    })
}

/// Whether the stored binding still is the one the transcript was read for.
pub(crate) fn still_bound(conn: &Connection, b: &crate::evidence::Bound) -> rusqlite::Result<bool> {
    // the binding of the call, not only the path: the same worktree and host process, and the path stored for them
    type Binding = (Option<String>, String, Option<i64>, Option<i64>, i64);
    let now: Option<Binding> = conn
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
    let taken = if b.cand.is_some() { crate::evidence::path_taken(conn, b.host.as_str(), &b.session, &b.path)? } else { false };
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
                let top: Option<String> = conn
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
    Ok(same && current)
}

/// The quote was verified, so this names what it cannot do, not a failed check (U247).
const CHOSEN_RESTORE: &str = "not restored (weak_source): a chosen option does not restore a retired standing decision; words the user typed do";

fn quote_refusal(code: &str) -> String {
    format!("the user's quote was not verified ({code}); give 8 to 300 exact characters the user typed or chose in this session")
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
pub const STANDING_LIVE_SQL: &str = "SELECT count(*) FROM memory INDEXED BY standing_order WHERE project_id=?1 AND state='active' AND standing=1";

/// The two halves of the live-count limit of agent decisions and preferences, the very text of the write and of its capacity plan check:
/// the decisions through the decision index, the preferences, standing every one, through `standing_order`. An agent's write counts the
/// decisions of agents; a summary's proposal counts those of summaries with them (0041 spec 5.4).
pub const AGENT_DECISIONS_LIVE_SQL: &str =
    "SELECT count(*) FROM memory INDEXED BY memory_dec_trust WHERE project_id=?1 AND kind='decision' AND trust='agent' AND state='active' AND expires_ms > ?2 AND by_summary=0";
const AGENT_AND_SUMMARY_DECISIONS_LIVE_SQL: &str =
    "SELECT count(*) FROM memory INDEXED BY memory_dec_trust WHERE project_id=?1 AND kind='decision' AND trust='agent' AND state='active' AND expires_ms > ?2";
pub const AGENT_PREFERENCES_LIVE_SQL: &str =
    "SELECT count(*) FROM memory INDEXED BY standing_order WHERE project_id=?1 AND kind='preference' AND trust='agent' AND state='active' AND standing=1 AND expires_ms > ?2";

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

/// Section 6 item 3 with the standing intent of 0017 spec 5.2: a decision written by its topic.
pub fn write_decision_as(conn: &mut Connection, o: &Origin, d: &DecisionInput, it: &Intent, s: &Settings, w: i64) -> rusqlite::Result<Outcome> {
    let item = ItemInput {
        kind: Some("decision"),
        topic_key: Some(d.topic_key),
        title: d.title,
        body: d.body,
        evidence: d.evidence,
        expected_revision: d.expected_revision,
        event_id: d.event_id,
        ..ItemInput::default()
    };
    write_item(conn, o, &item, it, s, w)
}

/// The refusal of a write on a chain in conflict that verifies nothing: it names both ids.
fn in_conflict(a: i64, b: i64) -> Outcome {
    Outcome::Rejected(format!("conflict: ids {a} and {b} disagree; only a write with the user's words or the CLI replaces both"))
}

/// An item that a summary writes (0041 spec 5): its source, and whether the run checked the user's words for it.
pub(crate) struct Summary<'a> {
    pub source_turn: i64,
    pub source_ms: i64,
    pub confirmed: bool,
    /// The typed spans of the prompts it was sent (0088 spec 1.5.6).
    pub typed: &'a [String],
}

/// The one write path of items (0034 spec 2): one transaction after git ran, the quote was checked and the anchors were read.
pub fn write_item(conn: &mut Connection, o: &Origin, d: &ItemInput, it: &Intent, s: &Settings, w: i64) -> rusqlite::Result<Outcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let out = write_in(&tx, o, d, it, s, w, None)?;
    tx.commit()?; // also keeps the clock state of a rejected call
    Ok(out)
}

/// [`write_item`] inside the caller's transaction, which a summary also writes through (0041 spec 5).
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_in(tx: &Connection, o: &Origin, d: &ItemInput, it: &Intent, s: &Settings, w: i64, by: Option<&Summary>) -> rusqlite::Result<Outcome> {
    let given_topic = match d.topic_key {
        // normalization turns `_` and `.` into `-`, so the key's redaction after it would pass the secret on (0046 spec 8)
        Some(t) if topic_is_secret(t, o.daemon_token) => return Ok(Outcome::Rejected(SECRET_TOPIC_KEY.into())),
        Some(t) => match stored_topic(t, o.daemon_token) {
            Some(t) => Some(t),
            None => return Ok(Outcome::Rejected("invalid topic_key".into())),
        },
        None => None,
    };
    if d.kind.is_some_and(|k| !ITEM_KINDS.contains(&k)) {
        return Ok(Outcome::Rejected("kind must be decision, fact, lesson, reference or preference".into()));
    }
    if let Some(r) = bad_event_id(d.event_id, o.daemon_token) {
        return Ok(r);
    }
    if let Some(m) = state_problem(it.expected_state, d.expected_revision) {
        return Ok(Outcome::Rejected(m.into()));
    }
    let title = sanitize::sanitize(d.title, false);
    let body = sanitize::sanitize(d.body, true);
    let words = d.words.map(|x| sanitize::sanitize(x, false));
    let evidence = d.evidence.map(|v| map_strings(v, &|x| sanitize::sanitize(x, true)));
    let ev_text = evidence.as_ref().map(Value::to_string);
    let excess: Vec<Excess> = [
        sanitize::check_len("title", &title, sanitize::DECISION_TITLE_MAX),
        sanitize::check_len("body", &body, sanitize::DECISION_BODY_MAX),
        words.as_deref().map_or(Ok(()), |x| sanitize::check_len("words", x, sanitize::WORDS_MAX)),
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
    let words = words.map(|x| red(&x, tok)).filter(|x| !x.trim().is_empty());
    if let Some(r) = language_rejection(o, &format!("{title}\n{body}\n{}", words.as_deref().unwrap_or(""))) {
        return Ok(r);
    }
    let evidence = evidence.map(|v| map_strings(&v, &|x| red(x, tok)).to_string());
    // Reading: payload_sha hashes the stored (sanitized, then redacted) content, so no secret is hashed. A standing intent joins
    // it, so a retransmission with another intent conflicts; an omitted intent keeps the hash of every earlier write. The quote
    // and the guards never enter it. What a decision written by its topic never had joins it only when given.
    let mut parts = vec![json!("decision"), json!(given_topic), json!(title), json!(body), json!(evidence)];
    if let Some(b) = it.standing {
        parts.push(json!({"standing": b}));
    }
    if let Some(k) = d.kind.filter(|k| *k != "decision") {
        parts.push(json!({"kind": k}));
    }
    if let Some(i) = d.id {
        parts.push(json!({"id": i}));
    }
    if let Some(x) = &words {
        parts.push(json!({"words": x}));
    }
    if !d.cites.is_empty() {
        parts.push(json!({"anchors": d.cites.iter().map(|c| json!([c.path, c.line, c.lines])).collect::<Vec<_>>()}));
    }
    let payload = sha256_hex(Value::Array(parts).to_string().as_bytes());

    let n = clock(tx, w)?;
    let out = (|| -> rusqlite::Result<Outcome> {
        if let Some(r) = replay(tx, o.project_id, d.event_id, &payload, n.hw)? {
            return Ok(r);
        }
        let Some((t, own_topic)) = chain_for(tx, o.project_id, d.id, given_topic.as_deref(), n.now, s)? else {
            return Ok(Outcome::Rejected("not found".into()));
        };
        // a write by id keeps the item's topic; an item without one takes only a topic no retained row holds
        let topic = match (d.id, &own_topic, &given_topic) {
            (Some(_), Some(own), Some(given)) if own != given => return Ok(Outcome::Rejected("topic_key is not that item's".into())),
            (Some(_), None, Some(given)) => {
                let taken: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM memory WHERE project_id = ?1 AND topic_key = ?2 AND state <> 'forgotten')",
                    params![o.project_id, given],
                    |r| r.get(0),
                )?;
                if taken {
                    return Ok(Outcome::Rejected("topic_key is already another item's".into()));
                }
                given_topic.clone()
            }
            (Some(_), own, _) => own.clone(),
            (None, ..) => given_topic.clone(),
        };
        let live_head = t.active.as_ref().filter(|h| h.expires_ms > n.now);
        let pair = (t.revision(), t.state());
        let head_now: Observed = (pair.0, pair.1, t.head().map(|h| h.id));
        // the rows the write may name: both sides while the chain is in conflict, else its head
        let current: Vec<&Row> = match &t.beside {
            Some(b) => live_head.into_iter().chain([b]).collect(),
            None => t.head().into_iter().collect(),
        };
        let wrong_id = d.id.is_some_and(|i| !current.iter().any(|r| r.id == i));
        let wrong_revision = |er: i64| er != pair.0 && !t.beside.as_ref().is_some_and(|b| b.revision == er);
        let stale = || Outcome::Stale { current_revision: pair.0, current_state: pair.1 };
        if o.trust == Trust::User && t.standing().is_some() {
            return Ok(Outcome::Rejected(STANDING_CLI.into()));
        }
        if o.trust == Trust::Agent {
            if t.active.iter().chain(&t.beside).any(|h| h.trust == "user" && h.expires_ms > n.hw) {
                return Ok(Outcome::Rejected(USER_DECISION.into()));
            }
            if let Some(topic) = &topic
                && tombstone_live(tx, o.project_id, "topic", topic, n.hw)?
            {
                return Ok(Outcome::Rejected(FORGOTTEN_TOPIC.into()));
            }
            if tombstone_live(tx, o.project_id, "text", &text_key(&title, &body), n.hw)? {
                return Ok(Outcome::Forgotten);
            }
        }
        let q = resolve_quote(tx, &who(o), it.proof)?;
        let confirmed = o.trust == Trust::User || matches!(q, Q::Ok(_)) || by.is_some_and(|b| b.confirmed);
        let anchored = !d.anchors.is_empty();
        // an omitted kind is that of the active item
        let kind = d.kind.unwrap_or_else(|| live_head.map_or("decision", |h| h.kind.as_str()));
        if t.standing().is_some() && !matches!(kind, "decision" | "preference") {
            return Ok(Outcome::Rejected("a standing topic takes only a decision or a preference".into()));
        }
        let wants = it.standing == Some(true) || kind == "preference";
        if wants && !matches!(kind, "decision" | "preference") {
            return Ok(Outcome::Rejected("only a decision or a preference can be standing".into()));
        }
        if wants && topic.is_none() {
            return Ok(Outcome::Rejected("a preference and standing: true need a topic_key".into()));
        }
        if kind == "preference" && it.standing == Some(false) {
            return Ok(Outcome::Rejected("a preference is standing or nothing; standing: false does not apply to it".into()));
        }
        // spec 5.2: a quote was checked against the topic as it stood before the transcript was read. When that head moved meanwhile, the
        // write it was meant for is stale however the intervening edit changed the votes: nothing is written, no vote and no event
        if t.standing().is_none() && it.expected_state.is_none() && matches!(q, Q::Ok(_)) && it.observed.is_some_and(|b| b != head_now) {
            return Ok(stale());
        }
        let g = rate_clock(&n, w);
        // The row to write: (chain, evidence digest, event).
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
            if wrong_id || (er, es) != pair {
                return Ok(stale());
            }
            let restore = t.active.is_none();
            if it.standing != Some(false) {
                // a restoration makes the decision standing again, which a chosen option never does
                if restore && v.chosen {
                    return Ok(Outcome::Rejected(CHOSEN_RESTORE.into()));
                }
                if restore && let Some(code) = admission(tx, o, s, &n, w, true)? {
                    return Ok(Outcome::Rejected(format!("standing limit reached ({code}); the decision stays retired")));
                }
                standing_row = Some((h.chain_created_ms, v.attest.clone(), if restore { "restored" } else { "changed" }));
            } else if restore {
                // never a way round the restoration limits: a retired head comes back only as an explicit quoted restoration
                return Ok(Outcome::Rejected(RESTORE_ONLY.into()));
            } else {
                note = Some("demoted");
            }
        } else if wrong_id {
            return Ok(stale());
        } else if let Some(es) = it.expected_state {
            if d.expected_revision.is_none_or(wrong_revision) || es != pair.1 {
                return Ok(stale());
            }
        } else if d.expected_revision.is_some_and(|e| if live_head.is_some() { wrong_revision(e) } else { e != 0 }) {
            // the legacy check (a live head's revision, else 0), answered with the pair of table F
            return Ok(stale());
        }
        // a chain in conflict is replaced only by a write the user verified
        if let (Some(a), Some(b)) = (live_head, &t.beside)
            && !confirmed
        {
            return Ok(in_conflict(a.id, b.id));
        }
        // repeat evidence of an ordinary live decision: the sessions that verified exactly this text (spec 5.2)
        let same = live_head.is_some_and(|h| !h.standing && h.title == title && h.body == body && h.kind == kind);
        let mut votes: Vec<(String, i64, String)> = Vec::new();
        if same && let Some(h) = live_head {
            let mut st = tx.prepare("SELECT session_sha, first_ms, attest_sha FROM decision_attest WHERE memory_id=?1")?;
            votes = st.query_map([h.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        }
        if standing_row.is_none() && t.standing().is_none() && o.trust == Trust::Agent {
            let strong = if let Q::Ok(v) = &q { v.strong.then_some(v) } else { None };
            let mut promote = None;
            if wants {
                match (&q, strong) {
                    (_, Some(v)) => {
                        let (Some(er), Some(es)) = (d.expected_revision, it.expected_state) else { return Ok(Outcome::Rejected(PROMOTE_NEEDS.into())) };
                        debug_assert_eq!(es, pair.1, "{er}");
                        match admission(tx, o, s, &n, w, false)? {
                            None => promote = Some(v),
                            Some(c) => note = Some(c),
                        }
                    }
                    (Q::Ok(_), None) => note = Some("weak_source"),
                    (Q::Failed(c), _) => note = Some(c),
                    (Q::Absent, _) => note = Some("no_quote"),
                }
            } else if it.standing.is_none() && kind == "decision" && topic.is_some() && let Some(v) = strong {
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
                        match admission(tx, o, s, &n, w, false)? {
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
        if kind == "preference" && standing_row.is_none() && t.standing().is_none() {
            return Ok(Outcome::Rejected(match &q {
                Q::Failed(c) => quote_refusal(c),
                _ => format!("not stored ({}): a preference is standing or nothing", note.unwrap_or("no_quote")),
            }));
        }
        if standing_row.is_some() {
            // a promotion drops the set; explicit false adds nothing and keeps what an unchanged identity holds
            votes.clear();
        }
        // a write that says what the active item says and earns nothing, or that would only put an unverified copy beside a confirmed one
        let mut aside = false;
        if let Some(h) = live_head.filter(|h| !confirmed && !h.standing) {
            let says = h.kind == kind && h.title == title && h.body == body;
            let sure = tx.query_row("SELECT verification = 'confirmed' FROM memory WHERE id = ?1", [h.id], |r| r.get::<_, bool>(0))?;
            if says && (sure || (!anchored && h.evidence == evidence)) {
                if let Some(words) = &words {
                    let (norm, fts) = search::index_row(&h.title, &indexed_body(&h.body, Some(words)));
                    tx.execute("UPDATE memory SET words = ?2, norm_text = ?3, fts_text = ?4 WHERE id = ?1 AND words IS NOT ?2", params![h.id, words, norm, fts])?;
                }
                return Ok(Outcome::Unchanged { id: h.id, revision: h.revision, reason: note });
            }
            aside = sure;
        }
        // neither named: a session that began before the active item was recorded and was never given it (its title alone is not the item) did not know it
        let mut both = false;
        if let Some(h) = live_head.filter(|h| !aside && !confirmed && d.id.is_none() && d.expected_revision.is_none() && !h.standing)
            && (h.host.as_str(), h.session_id.as_deref()) != (o.host, o.session_id)
        {
            both = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM session WHERE host = ?1 AND session_id = ?2 AND started_ms < ?3)
                   AND NOT EXISTS(SELECT 1 FROM item_shown WHERE host = ?1 AND session_id = ?2 AND memory_id = ?4 AND title_only = 0)",
                params![o.host, o.session_id, h.created_ms, h.id],
                |r| r.get(0),
            )?;
            aside = both;
        }
        // the live-count limit of agent decisions and preferences counts every new live row of the two, a restoration or a demotion from
        // retired included
        let counted = |k: &str| matches!(k, "decision" | "preference");
        if o.trust == Trust::Agent && counted(kind) && (aside || !live_head.is_some_and(|h| counted(&h.kind))) {
            match s.decisions_per_project {
                Cap::Off => {}
                Cap::Invalid => return Ok(Outcome::LimitInvalid(limit_invalid("limits.decisions_per_project"))),
                Cap::Limit(limit) => {
                    // Reading: "active" counts live rows; an expired row awaiting prune no longer counts.
                    let live = |sql: &str| tx.prepare_cached(sql)?.query_row(params![o.project_id, n.now], |r| r.get::<_, i64>(0));
                    // a summary's proposal counts those of agents and summaries together, an agent's write those of agents (0041 spec 5.4)
                    let decisions = if by.is_some() { AGENT_AND_SUMMARY_DECISIONS_LIVE_SQL } else { AGENT_DECISIONS_LIVE_SQL };
                    let count = live(decisions)? + live(AGENT_PREFERENCES_LIVE_SQL)?;
                    if count >= i64::from(limit) {
                        return Ok(Outcome::Rejected(format!("agent decision and preference limit reached ({limit}); raise or turn off `limits.decisions_per_project` in settings.json")));
                    }
                }
            }
        }
        if let Some(thread) = t.thread {
            settle(tx, thread, n.now)?;
        }
        // the next revision follows the highest retained one of the chain that was not forgotten: a head gone from view (a pruned successor, a
        // retired head past its grace) never becomes current, and never lets a number repeat
        let top: i64 = match t.thread {
            Some(thread) => tx.query_row("SELECT coalesce(max(revision), 0) FROM memory INDEXED BY chain_history WHERE thread = ?1 AND state <> 'forgotten'", [thread], |r| r.get(0))?,
            None => 0,
        };
        let revision = top.max(t.top_revision()) + 1;
        let verification = if confirmed { "confirmed" } else if anchored { "anchored" } else { "unverified" };
        let verifies = confirmed || anchored;
        let (chain, verified, expires, standing, digest, event) = match (&standing_row, t.standing()) {
            (Some((chain, digest, event)), _) => (*chain, n.now, STANDING_EXPIRES, true, Some(digest.as_str()), Some(*event)),
            (None, demoted) => {
                // an ordinary row: a retired or demoted topic starts its chain's time anew, a live head continues it
                let going_on = live_head.filter(|h| demoted.is_none() && !h.standing);
                let chain = going_on.map_or(n.now, |h| h.chain_created_ms);
                // only a verification moves the time; an unverified successor keeps its predecessor's time and at most its expiry
                let verified = going_on.filter(|_| !verifies).map_or(n.now, |h| h.verified_ms);
                let mut expires = (verified + ms(s.retention_decision)).min(chain + DECISION_ABS_LIMIT);
                if let Some(h) = going_on.filter(|_| !verifies) {
                    expires = expires.min(h.expires_ms);
                }
                (chain, verified, expires, false, None, demoted.map(|_| "demoted"))
            }
        };
        // the votes are the active item's: a row stored beside it takes none
        if aside {
            votes.clear();
        }
        // a new row replaces every live row of the chain and ends a retirement's marker
        if !aside {
            for h in t.head().into_iter().chain(&t.beside) {
                supersede(tx, h, n.now)?;
            }
            // a marker left on an older row (hidden past its grace, or older than the head) goes: only a current retirement is explicit
            if let Some(thread) = t.thread {
                tx.execute("UPDATE memory SET decision_retired=0 WHERE thread=?1 AND decision_retired=1", [thread])?;
            }
        }
        let new = NewRow {
            kind,
            worktree_id: None,
            words: words.as_deref(),
            verification,
            thread: t.thread,
            conflict_id: live_head.filter(|_| aside).map(|h| h.id),
            topic: topic.as_deref(),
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
        let (id, seq) = insert(tx, o, &new, n.now)?;
        if let Some(b) = by {
            tx.execute("UPDATE memory SET by_summary = 1, source_turn = ?2, source_ms = ?3 WHERE id = ?1", params![id, b.source_turn, b.source_ms])?;
        }
        if !aside && let Some(thread) = t.thread {
            let live: Vec<&Row> = t.active.iter().chain(&t.beside).filter(|h| h.expires_ms > n.now).collect();
            let by_whom = crate::copies::Correction { user: confirmed || matches!(o.trust, Trust::User), typed: by.map_or(&[], |b| b.typed), until: by.map(|b| (b.source_ms, b.source_turn)) };
            let copies = crate::copies::corrected(tx, o.project_id, thread, &live, (&title, &body), &by_whom, n.now)?;
            follow_entries(tx, o, by.is_some(), s, thread, (id, &title, &body), &copies, w)?;
        }
        crate::handoff::link_item(tx, o.project_id, id, &title, &body)?;
        for (i, a) in d.anchors.iter().enumerate() {
            tx.execute("INSERT INTO item_anchor(memory_id, n, path, lines, sha, first_sha) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![id, i as i64 + 1, a.path, a.lines, a.sha, a.first_sha])?;
        }
        if both && let Some(h) = live_head {
            tx.execute("UPDATE memory SET conflict_id = ?2 WHERE id = ?1", params![h.id, id])?;
        }
        if !aside && let Some(h) = t.head() {
            tx.execute("DELETE FROM decision_attest WHERE memory_id=?1", [h.id])?;
        }
        for (sha, first, attest) in &votes {
            tx.execute("INSERT INTO decision_attest(memory_id, session_sha, first_ms, attest_sha) VALUES (?1, ?2, ?3, ?4)", params![id, sha, first, attest])?;
        }
        if let Some(event) = event {
            standing_event(tx, o.project_id, id, event, n.now)?;
        }
        if event == Some("added") && it.standing != Some(false) && o.trust == Trust::Agent {
            tx.execute("UPDATE session SET standing_promotions = standing_promotions + 1 WHERE host=?1 AND session_id=?2", params![o.host, o.session_id])?;
        }
        Ok(Outcome::Written { id, revision, seq, replayed: false })
    })()?;
    Ok(out)
}

/// The item whose write superseded this one, with its source time: until when this one held (0088 spec 3). None for one that was retired, had
/// expired before, was restored, or whose successor is gone.
pub fn replaced_by(conn: &Connection, id: i64) -> rusqlite::Result<Option<(i64, i64)>> {
    conn.query_row(
        "SELECT r.id, coalesce(r.source_ms, r.created_ms) FROM memory m JOIN memory r ON r.thread = m.thread
          WHERE m.id = ?1 AND m.state = 'superseded' AND m.expires_ms > m.state_changed_ms AND r.revision > m.revision AND r.aside = 0
            AND r.state <> 'forgotten' AND r.created_ms = m.state_changed_ms ORDER BY r.revision LIMIT 1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// The handoff entries that record an earlier row of the chain follow the row that replaced it (0034 spec 7): the same title and body take
/// them over, other words remove them, and `copies` go with those (0088 spec 1.7), one revision to a document.
#[allow(clippy::too_many_arguments)]
fn follow_entries(tx: &Connection, o: &Origin, summary: bool, s: &Settings, thread: i64, (new, title, body): (i64, &str, &str), copies: &[i64], w: i64) -> rusqlite::Result<()> {
    let old: Vec<(i64, bool)> = tx
        .prepare_cached(
            "SELECT m.id, m.title = ?3 AND m.body = ?4 FROM memory m INDEXED BY chain_history
              WHERE m.thread = ?1 AND m.id <> ?2 AND EXISTS(SELECT 1 FROM handoff_item i WHERE i.source_memory_id = m.id)",
        )?
        .query_map(params![thread, new, title, body], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, _) in old.iter().filter(|(_, same)| *same) {
        tx.execute("UPDATE handoff_item SET source_memory_id = ?2 WHERE source_memory_id = ?1", [*id, new])?;
    }
    let gone: Vec<i64> = old.iter().filter(|(_, same)| !same).map(|(id, _)| *id).collect();
    if !gone.is_empty() || !copies.is_empty() {
        let who = match o.trust {
            Trust::User => crate::handoff::Who::USER,
            Trust::Agent => {
                let actor = if summary { crate::handoff::Actor::Summarizer } else { crate::handoff::Actor::Agent };
                crate::handoff::Who { actor, host: o.host, session: o.session_id }
            }
        };
        crate::handoff::cut(tx, &crate::handoff::Within::Project(o.project_id), &crate::handoff::Cut::Sources(&gone, copies), &who, ms(s.retention_checkpoint), w)?;
    }
    Ok(())
}

/// Memory off (0041 spec 6): every item that the session's summaries stored goes, in any state, with its index rows, and each project that
/// lost one gets a new `forget_gen`. An entry of another writer that recorded one stays, unlinked (the session's own entries are cut before
/// this). A chain left without a live row gets the row that came before it back (`come_back`), and only when none does, the one stored aside
/// takes the place. There is no restore and no tombstone.
pub(crate) fn leave_summaries(conn: &Connection, host: &str, session: &str, w: i64) -> rusqlite::Result<()> {
    let gone: Vec<(i64, String, Option<i64>)> = conn
        .prepare_cached("SELECT id, project_id, thread FROM memory INDEXED BY memory_summary WHERE host = ?1 AND session_id = ?2 AND by_summary = 1")?
        .query_map(params![host, session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if gone.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = gone.iter().map(|g| g.0).collect();
    let now = clock(conn, w)?.now;
    let list = id_list(&ids);
    conn.execute(&format!("UPDATE handoff_item SET source_memory_id = NULL WHERE source_memory_id IN ({list})"), [])?;
    conn.execute(&format!("UPDATE handoff SET goal_source = NULL WHERE goal_source IN ({list})"), [])?;
    conn.execute(&format!("DELETE FROM memory_source WHERE source_id IN ({list})"), [])?;
    conn.execute(&format!("UPDATE memory SET conflict_id = NULL WHERE aside = 0 AND conflict_id IN ({list})"), [])?;
    conn.execute(&format!("DELETE FROM memory WHERE id IN ({list})"), [])?;
    for thread in gone.iter().filter_map(|g| g.2).collect::<std::collections::BTreeSet<_>>() {
        come_back(conn, thread, now)?;
        settle(conn, thread, now)?;
    }
    for project in gone.iter().map(|g| g.1.as_str()).collect::<std::collections::BTreeSet<_>>() {
        forgotten_now(conn, project)?;
    }
    Ok(())
}

/// A chain without a live row that is not aside gets its newest remaining row that is not aside back (0041 spec 6): one that was superseded,
/// has not expired or been retired, and whose text and topic hold no live tombstone. One that was superseded and then forgotten with its chain
/// stays forgotten, and a restore brings it back as the live one. A row stored aside is then in conflict with it.
fn come_back(conn: &Connection, thread: i64, now: i64) -> rusqlite::Result<()> {
    let found: Option<(i64, String, String, String, Option<String>, String)> = conn
        .query_row(
            "SELECT id, state, title, body, topic_key, project_id FROM memory
              WHERE id = (SELECT id FROM memory WHERE thread = ?1 AND aside = 0 ORDER BY revision DESC, seq DESC LIMIT 1)
                AND (state = 'superseded' OR (state = 'forgotten' AND forgotten_from = 'superseded'))
                AND standing = 0 AND decision_retired = 0 AND expires_ms > ?2
                AND NOT EXISTS (SELECT 1 FROM memory WHERE thread = ?1 AND state = 'active' AND aside = 0 AND expires_ms > ?2)",
            params![thread, now],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((id, state, title, body, topic, project)) = found else { return Ok(()) };
    if state == "forgotten" {
        conn.execute("UPDATE memory SET forgotten_from = 'active', conflict_id = NULL WHERE id = ?1", [id])?;
    } else {
        let topic_forgotten = match &topic {
            Some(t) => tombstone_live(conn, &project, "topic", t, now)?,
            None => false,
        };
        if topic_forgotten || tombstone_live(conn, &project, "text", &text_key(&title, &body), now)? {
            return Ok(());
        }
        conn.execute("UPDATE memory SET state = 'active', conflict_id = NULL, state_changed_ms = ?2 WHERE id = ?1", params![id, now])?;
    }
    conn.execute("UPDATE memory SET conflict_id = ?2 WHERE thread = ?1 AND aside = 1 AND (state = 'active' OR forgotten_from = 'active')", params![thread, id])?;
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

/// A result kept apart (0017 P8d2): written by a run whose selection had changed by its commit, or over a range that spans a switch.
/// It is stored and protected like any other, under the input's own event id, but is never taken for work of the selection that follows it
/// however late it was stored. The mark is one `meta` row under the exact memory id (ids are never reused), removed with the row.
pub const NOT_SEGREGATED: &str = "NOT EXISTS (SELECT 1 FROM meta WHERE k = 'seg_' || m.id)";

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionRetire {
    /// `restore_until`: the end of the grace in which a rewrite with the user's words brings it back.
    Retired { id: i64, restore_until: i64 },
    NotFound,
    Refused(String),
    Stale { current_revision: i64, current_state: &'static str },
}

/// 0017 spec 6: a verified user reversal retires a live item (by its id that row, by the topic every active row of the chain) without
/// tombstone or cascade: `superseded`, `retired_ms` and the explicit marker. It needs the user's words and the current pair; a live CLI
/// item is never retired by an agent.
pub fn retire_decision(conn: &mut Connection, project: &str, target: Target, g: &Guard, s: &Settings, w: i64) -> rusqlite::Result<DecisionRetire> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = clock(&tx, w)?;
    let out = (|| -> rusqlite::Result<DecisionRetire> {
        let (id, topic) = match target {
            Target::Id(id) => (live(&tx, project, n.now, "m.id = ?3 AND m.kind <> 'checkpoint'", &[&id])?.pop().map(|r| r.id), None),
            Target::Topic(t) => (None, stored_topic(t, None)),
        };
        if id.is_none() && topic.is_none() {
            return Ok(DecisionRetire::NotFound);
        }
        let Some((t, _)) = chain_for(&tx, project, id, topic.as_deref(), n.now, s)? else { return Ok(DecisionRetire::NotFound) };
        if let Some(thread) = t.thread {
            settle(&tx, thread, n.now)?;
        }
        let rows: Vec<&Row> = t.active.iter().chain(&t.beside).filter(|h| h.expires_ms > n.now && id.is_none_or(|i| i == h.id)).collect();
        let Some(&h) = rows.first() else { return Ok(DecisionRetire::NotFound) };
        if rows.iter().any(|h| h.trust == "user" && h.expires_ms > n.hw) {
            return Ok(DecisionRetire::Refused(USER_DECISION.into()));
        }
        match guard_check(&tx, project, g, &t)? {
            Ok(()) => {}
            Err(ForgetOutcome::Stale { current_revision, current_state }) => return Ok(DecisionRetire::Stale { current_revision, current_state }),
            Err(ForgetOutcome::NotAllowed(m)) => return Ok(DecisionRetire::Refused(m)),
            Err(_) => return Ok(DecisionRetire::NotFound),
        }
        for r in &rows {
            tx.execute("UPDATE memory SET state='superseded', state_changed_ms=?2, retired_ms=?2, decision_retired=1 WHERE id=?1", params![r.id, n.now])?;
            tx.execute("DELETE FROM decision_attest WHERE memory_id=?1", [r.id])?;
            if r.standing {
                standing_event(&tx, project, r.id, "retired", n.now)?;
            }
        }
        // the handoff entries that record a retired row go with it, and those that say it in other words
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let all = t.active.iter().chain(&t.beside).filter(|h| h.expires_ms > n.now).count() == rows.len();
        let said: Vec<i64> = match t.thread {
            // those of its earlier rows too, unless a side of a conflict stays live: then only one value was withdrawn
            Some(thread) if all => tx
                .prepare_cached("SELECT id FROM memory INDEXED BY chain_history WHERE thread = ?1 AND state = 'superseded' AND kind <> 'checkpoint'")?
                .query_map([thread], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?,
            _ => ids.clone(),
        };
        let copies = crate::copies::withdrawn(&tx, project, &said, true, n.now)?;
        let who = crate::handoff::Who { actor: crate::handoff::Actor::Agent, host: g.host, session: g.session };
        crate::handoff::cut(&tx, &crate::handoff::Within::Project(project), &crate::handoff::Cut::Sources(&ids, &copies), &who, ms(s.retention_checkpoint), w)?;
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

/// The target and its chain (for an item, every row of its chain and of its topic). The agent path sees only
/// live rows (id lookup goes through `live`); the CLI sees every row of the project.
/// What an agent sees by id besides live rows: an item `memory_get` shows as retired or superseded (0017 table C).
fn agent_sees(r: &Row, now: i64, s: &Settings) -> bool {
    r.kind != "checkpoint" && r.state == "superseded" && (r.decision_retired || (r.standing && r.retired_ms.is_some())) && retired_until(r, s) > now
}

fn resolve(tx: &Transaction, project: &str, target: &Target, trust: Trust, now: i64, s: &Settings) -> rusqlite::Result<Option<Found>> {
    let (topic, thread, root) = match target {
        Target::Id(id) => {
            let r = match trust {
                Trust::Agent => live(tx, project, now, "m.id = ?3", &[id])?.pop().or(row_any(tx, project, *id)?.filter(|r| agent_sees(r, now, s))),
                Trust::User => row_any(tx, project, *id)?,
            };
            let Some(r) = r else { return Ok(None) };
            if r.kind == "checkpoint" {
                return Ok(Some(Found { root: r.id, chain: vec![r], topic: None }));
            }
            let thread = thread_at(tx, r.id)?;
            // a chain that got its topic from a later row is protected by it
            let topic = match r.topic_key.clone() {
                Some(t) => Some(t),
                None => tx
                    .query_row("SELECT topic_key FROM memory INDEXED BY chain_history WHERE thread = ?1 AND topic_key IS NOT NULL LIMIT 1", [thread], |x| x.get(0))
                    .optional()?,
            };
            (topic, thread, Some(r.id))
        }
        Target::Topic(t) => match stored_topic(t, None) {
            Some(t) => (Some(t), None, None),
            None => return Ok(None),
        },
    };
    let chain = meta_rows(
        tx,
        "m.project_id = ?1 AND m.kind <> 'checkpoint' AND (m.topic_key = ?2 OR m.thread = ?3
           OR m.thread IN (SELECT thread FROM memory WHERE project_id = ?1 AND topic_key = ?2 AND kind <> 'checkpoint'))",
        &[&project, &topic, &thread],
    )?;
    if chain.is_empty() || (trust == Trust::Agent && !chain.iter().any(|r| (r.state == "active" && r.expires_ms > now) || (r.state == "superseded" && r.decision_retired && retired_until(r, s) > now))) {
        return Ok(None);
    }
    let root = root.unwrap_or(chain.last().unwrap().id);
    Ok(Some(Found { root, chain, topic }))
}

pub(crate) fn id_list(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

/// The project's checkpoints descending from the chain (by id) or its topic, in any state.
fn dependents(tx: &Transaction, project: &str, f: &Found) -> rusqlite::Result<Vec<Row>> {
    let ids: Vec<i64> = f.chain.iter().map(|r| r.id).collect();
    let down = descendants(tx, &ids, f.topic.as_deref())?;
    meta_rows(tx, &format!("m.project_id = ?1 AND m.kind = 'checkpoint' AND m.id IN ({})", id_list(&down)), &[&project])
}

/// The `text` tombstone keys of the items without a topic among `ids`, one row's text at a time.
fn text_keys(tx: &Connection, ids: &[i64]) -> rusqlite::Result<std::collections::BTreeSet<String>> {
    tx.prepare(&format!("SELECT title, body FROM memory WHERE id IN ({}) AND topic_key IS NULL AND kind <> 'checkpoint'", id_list(ids)))?
        .query_map([], |r| Ok(text_key(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?)))?
        .collect()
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
    // a row without a topic is kept from coming back by the digest of its text (0034 spec 6)
    for key in text_keys(tx, &f.chain.iter().map(|r| r.id).collect::<Vec<_>>())? {
        put("text", &key)?;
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
    // while the chain is in conflict, the revision of either side is current
    let current = r == topic.revision() || topic.beside.as_ref().is_some_and(|b| b.revision == r);
    if !current || st != topic.state() {
        return Ok(Err(ForgetOutcome::Stale { current_revision: topic.revision(), current_state: topic.state() }));
    }
    Ok(Ok(()))
}

#[allow(clippy::too_many_arguments)]
pub fn forget_as(conn: &mut Connection, project: &str, target: Target, trust: Trust, confirm: Option<&str>, g: &Guard, s: &Settings, w: i64) -> rusqlite::Result<ForgetOutcome> {
    Ok(forget_reaching(conn, project, target, trust, confirm, g, s, w)?.0)
}

/// What a forget took besides the rows: handoff entries that recorded one, and closed turns left without a summary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reach {
    pub entries_removed: usize,
    pub turns_consumed: usize,
}

/// [`forget_as`], with its [`Reach`].
#[allow(clippy::too_many_arguments)]
pub fn forget_reaching(conn: &mut Connection, project: &str, target: Target, trust: Trust, confirm: Option<&str>, g: &Guard, s: &Settings, w: i64) -> rusqlite::Result<(ForgetOutcome, Reach)> {
    let mut reach = Reach::default();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let out = (|| -> rusqlite::Result<ForgetOutcome> {
        let Some(mut f) = resolve(&tx, project, &target, trust, now, s)? else { return Ok(ForgetOutcome::NotFound) };
        // settled first, and then read again: a row's state is part of the plan's token
        let mut threads = std::collections::BTreeSet::new();
        for r in f.chain.iter().filter(|r| r.kind != "checkpoint") {
            threads.extend(thread_at(&tx, r.id)?);
        }
        let before = tx.total_changes();
        for &thread in &threads {
            settle(&tx, thread, now)?;
        }
        if tx.total_changes() != before {
            let Some(again) = resolve(&tx, project, &target, trust, now, s)? else { return Ok(ForgetOutcome::NotFound) };
            f = again;
        }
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
        // the goal and items of a handoff document that carry a row of the set as their source go with it (0028 spec 8)
        let who = match trust {
            Trust::User => crate::handoff::Who::USER,
            Trust::Agent => crate::handoff::Who { actor: crate::handoff::Actor::Agent, host: g.host, session: g.session },
        };
        let set: Vec<i64> = affected.iter().map(|r| r.id).collect();
        if !set.is_empty() {
            // and those that say an item of it in other words
            let copies = crate::copies::withdrawn(&tx, project, &set, matches!(trust, Trust::User), now)?;
            reach.entries_removed = copies.len() + tx.query_row(
                &format!("SELECT count(*) FROM handoff_item i JOIN handoff h ON h.id = i.work_id WHERE h.project_id = ?1 AND i.source_memory_id IN ({})", id_list(&set)),
                [project],
                |r| r.get::<_, i64>(0),
            )? as usize;
            crate::handoff::cut(&tx, &crate::handoff::Within::Project(project), &crate::handoff::Cut::Sources(&set, &copies), &who, ms(s.retention_checkpoint), w)?;
            // a summary run in flight drops its result, and what waits in a session that knows the text is never summarized
            forgotten_now(&tx, project)?;
            reach.turns_consumed = crate::summarizer::turn::consume_reached(&tx, &set, ms(s.retention_checkpoint))?;
        }
        Ok(ForgetOutcome::Done { root_id: f.root, forgotten, cascade, superseded })
    })()?;
    tx.commit()?;
    Ok((out, reach))
}

/// Changes the project's `forget_gen`: a summary run that read the old one drops its result.
fn forgotten_now(tx: &Connection, project: &str) -> rusqlite::Result<()> {
    let generation = next_seq(tx)?;
    tx.execute("UPDATE scope SET forget_gen = ?2 WHERE id = ?1", params![project, generation])?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreOutcome {
    Restored(Vec<i64>),
    /// No forgotten rows with this root (a limit eviction has root NULL and is never restored).
    NotFound,
    GraceOver,
    /// A new active decision exists for this topic; nothing was restored.
    ActiveExists(String),
    /// The root's rows include a standing decision: it comes back only through an agent with the user's words.
    Standing,
}

/// `membaton restore <forget_root_id>` (CLI, within the grace period), limited to the project: a root of
/// another project is not found.
pub fn restore(conn: &mut Connection, project: &str, root_id: i64, s: &Settings, w: i64) -> rusqlite::Result<RestoreOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock(&tx, w)?.now;
    let out = (|| -> rusqlite::Result<RestoreOutcome> {
        let rs = meta_rows(&tx, "m.forget_root_id = ?1 AND m.state = 'forgotten' AND m.project_id = ?2", &[&root_id, &project])?;
        if rs.is_empty() {
            return Ok(RestoreOutcome::NotFound);
        }
        if rs.iter().any(|r| r.standing) {
            return Ok(RestoreOutcome::Standing);
        }
        // 0017 F5: each row by the helper `list` and prune use
        if rs.iter().any(|r| restorable_until(r, s).is_none_or(|u| u <= now)) {
            return Ok(RestoreOutcome::GraceOver);
        }
        // any active row of the chain or topic holds the place, one stored aside included: settling would give it that place for good
        for r in rs.iter().filter(|r| r.kind != "checkpoint" && r.forgotten_from.as_deref() == Some("active")) {
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory a JOIN memory r ON r.id = ?1
                   WHERE a.state = 'active' AND (a.thread = r.thread OR (a.project_id = r.project_id AND a.topic_key = r.topic_key)))",
                [r.id],
                |x| x.get(0),
            )?;
            if taken {
                return Ok(RestoreOutcome::ActiveExists(match &r.topic_key {
                    Some(t) => format!("a newer item was written to topic {t} during the grace period; not restored"),
                    None => "a newer row of this item was written during the grace period; not restored".into(),
                }));
            }
        }
        let texts = text_keys(&tx, &rs.iter().map(|r| r.id).collect::<Vec<_>>())?;
        for key in &texts {
            tx.execute("DELETE FROM tombstone WHERE project_id=?1 AND key_type='text' AND key=?2", params![project, key])?;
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
            let keys = f.chain.iter().any(|r| r.kind != "checkpoint") || f.chain.iter().chain(&deps).any(|r| r.event_id.is_some());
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
    // a document may hold a copy of the purged text: every document of the project is cleared, and the closed turns that could write
    // it back are consumed without a summary, in this transaction (0028 spec 8)
    let documents = crate::handoff::cut(&tx, &crate::handoff::Within::Project(project), &crate::handoff::Cut::All, &crate::handoff::Who::USER, ms(s.retention_checkpoint), w)?.len();
    forgotten_now(&tx, project)?;
    let turns = crate::summarizer::turn::consume_closed(&tx, &crate::handoff::Within::Project(project), ms(s.retention_checkpoint))?;
    tx.commit()?;
    Ok(PurgeOutcome::Done(Purged { deleted: ids, documents, turns, complete: finish_delete(conn)? }))
}

/// The busy timeout of the file cleanup, so a reader in another program blocks hooks at most this long.
pub const CLEANUP_BUSY: Duration = Duration::from_millis(200);

/// FTS5 `optimize` and `wal_checkpoint(TRUNCATE)` after a physical deletion, with the busy timeout at
/// `CLEANUP_BUSY` and back at 5 s on every path; false when the cleanup was blocked or failed, so the caller's
/// incomplete message (run `membaton prune`) follows a deletion that already committed. A complete checkpoint also
/// clears `meta.scrub_cleanup` (0014 spec 3.2), whichever path ran it.
pub fn finish_delete(conn: &Connection) -> rusqlite::Result<bool> {
    cleanup_files(conn, true)
}

/// `finish_delete`, or with `optimize` false the checkpoint alone: the hourly tick leaves the index's segments alone (0048).
fn cleanup_files(conn: &Connection, optimize: bool) -> rusqlite::Result<bool> {
    conn.busy_timeout(CLEANUP_BUSY)?;
    let done = (|| -> rusqlite::Result<bool> {
        if optimize {
            conn.execute("INSERT INTO memory_fts(memory_fts) VALUES('optimize')", [])?;
        }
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
    // `membaton prune` cleans all; a tick that deleted something empties the write-ahead log and leaves the index's segments
    let cleanup = |conn: &Connection, ran: bool| if accept || ran { cleanup_files(conn, accept) } else { Ok(true) };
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
    let threads: Vec<i64> = tx
        .prepare("SELECT DISTINCT thread FROM memory WHERE id IN (SELECT value FROM json_each(?1)) AND thread IS NOT NULL")?
        .query_map([&list], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let deleted = tx.execute("DELETE FROM memory WHERE id IN (SELECT value FROM json_each(?1))", [&list])?;
    for thread in threads {
        settle(&tx, thread, n.now)?;
    }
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
    /// The goals and entries of the handoff documents, each expiring `retention.checkpoint` after its own last edit; a document that holds
    /// neither counts itself.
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
    // items only: a legacy checkpoint expires and is pruned by the rule it was written under (0028 spec 7)
    let new = "max(min(verified_ms + ?2, chain_created_ms + ?3), ?1)";
    let args = params![n.now, ms(s.retention_decision), DECISION_ABS_LIMIT];
    let mut plan = RetentionPlan::default();
    {
        let mut st = tx.prepare(&format!(
            "SELECT CASE WHEN new = ?1 THEN 0 WHEN new < expires_ms THEN 1 ELSE 2 END, count(*)
             FROM (SELECT expires_ms, {new} AS new FROM memory WHERE kind <> 'checkpoint' AND state = 'active' AND standing = 0 AND expires_ms > ?1) WHERE new <> expires_ms GROUP BY 1"
        ))?;
        let mut counts = st.query(args)?;
        while let Some(r) = counts.next()? {
            let (how, n): (i64, i64) = (r.get(0)?, r.get(1)?);
            let k = &mut plan.decision;
            match how {
                0 => k.hidden += n as usize,
                1 => k.earlier += n as usize,
                _ => k.later += n as usize,
            }
        }
    }
    {
        let mut st = tx.prepare(
            "SELECT CASE WHEN new = ?1 THEN 0 WHEN new < old THEN 1 ELSE 2 END, count(*)
             FROM (SELECT coalesce(i.expires_ms, h.expires_ms) AS old, max(i.written_ms + ?2, ?1) AS new
                     FROM handoff_item i JOIN handoff h ON h.id = i.work_id WHERE h.expires_ms > ?1 AND coalesce(i.expires_ms, h.expires_ms) > ?1
                   UNION ALL SELECT coalesce(goal_expires_ms, expires_ms), max(coalesce(goal_ms, updated_ms) + ?2, ?1)
                     FROM handoff WHERE goal <> '' AND expires_ms > ?1 AND coalesce(goal_expires_ms, expires_ms) > ?1
                   UNION ALL SELECT expires_ms, max(updated_ms + ?2, ?1) FROM handoff h
                     WHERE expires_ms > ?1 AND (goal = '' OR coalesce(goal_expires_ms, expires_ms) <= ?1)
                       AND NOT EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND coalesce(i.expires_ms, h.expires_ms) > ?1))
             WHERE new <> old GROUP BY 1",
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
            tx.execute(&format!("UPDATE memory SET expires_ms = {new} WHERE kind <> 'checkpoint' AND state = 'active' AND standing = 0 AND expires_ms > ?1 AND {new} <> expires_ms"), args)?;
            // the entries and goals first, each from its own last edit; then every live document from what it holds
            let keep = params![n.now, ms(s.retention_checkpoint)];
            tx.execute(
                "UPDATE handoff_item SET expires_ms = max(written_ms + ?2, ?1)
                  WHERE EXISTS (SELECT 1 FROM handoff h WHERE h.id = handoff_item.work_id AND h.expires_ms > ?1 AND coalesce(handoff_item.expires_ms, h.expires_ms) > ?1)",
                keep,
            )?;
            tx.execute(
                "UPDATE handoff SET goal_expires_ms = max(coalesce(goal_ms, updated_ms) + ?2, ?1) WHERE goal <> '' AND expires_ms > ?1 AND coalesce(goal_expires_ms, expires_ms) > ?1",
                keep,
            )?;
            tx.execute(
                // what was just worked out is at or after now; a row that had expired before is not held
                "UPDATE handoff SET expires_ms = max(coalesce(nullif(max(CASE WHEN goal_expires_ms >= ?1 THEN goal_expires_ms ELSE 0 END,
                   coalesce((SELECT max(i.expires_ms) FROM handoff_item i WHERE i.work_id = handoff.id AND i.expires_ms >= ?1), 0)), 0), updated_ms + ?2), ?1)
                  WHERE expires_ms > ?1",
                keep,
            )?;
            RetentionOutcome::Applied(plan)
        }
    };
    tx.commit()?;
    Ok(out)
}
