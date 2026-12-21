//! Search (spec section 11): redacted text is indexed as bigram tokens in FTS5, with an instr
//! fallback. The scope, state and expiry filters and the LIMIT sit in the outer query.

pub mod bigram;

use rusqlite::functions::FunctionFlags;
use rusqlite::types::ValueRef;
use rusqlite::Connection;

/// Plain filter parameters; scope identification and the clock rule live elsewhere.
pub struct Params<'a> {
    pub project_id: &'a str,
    pub now_ms: i64,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub id: i64,
    pub seq: i64,
    pub title: String,
    pub kind: String,
    /// The stored body (a checkpoint's is JSON).
    pub body: String,
}

/// `memory_recall` filters (spec section 9). The default passes every live row of the project.
#[derive(Debug, Clone, Copy, Default)]
pub struct Filter<'a> {
    /// Empty: both kinds. Unknown kinds match nothing.
    pub kinds: &'a [&'a str],
    /// `scope = worktree`: the decisions of the project and the checkpoints of this worktree.
    pub worktree_id: Option<&'a str>,
    /// `occurred_ms >= since_ms`.
    pub since_ms: Option<i64>,
}

impl Filter<'_> {
    /// The SQL conditions after the common ones. Kinds are matched against fixed names, never inlined raw.
    fn sql(&self) -> String {
        let ks: Vec<String> = self
            .kinds
            .iter()
            .filter_map(|k| ["decision", "checkpoint"].iter().find(|n| *n == k))
            .map(|n| format!("'{n}'"))
            .collect();
        let kinds = match (self.kinds.is_empty(), ks.is_empty()) {
            (true, _) => String::new(),
            (false, true) => " AND 0".into(),
            (false, false) => format!(" AND m.kind IN ({})", ks.join(",")),
        };
        format!(
            "{OUTER} AND (:wt IS NULL OR m.kind = 'decision' OR m.worktree_id = :wt) AND (:since IS NULL OR m.occurred_ms >= :since){kinds}"
        )
    }
}

/// `(norm_text, fts_text)` for the (already sanitized and redacted) title and body.
pub fn index_row(title: &str, body: &str) -> (String, String) {
    let text = format!("{title}\n{body}");
    (bigram::normalize(&text), bigram::index_text(&text))
}

const OUTER: &str = "m.project_id = :project AND m.state = 'active' AND m.expires_ms > :now";
const COLS: &str = "m.id, m.seq, m.title, m.kind, m.body";
/// The rank of a row before the page is cut: the exact identifiers it holds, then a current correction; then (full text) relevance. `:ids` is NULL
/// without an identifier.
const CONTEXT: &str = "(m.kind = 'decision' AND m.revision > 1) DESC";
const EXACT: &str = "CASE WHEN :ids IS NULL THEN 0 ELSE membaton_exact(m.norm_text, :ids) END DESC";

const EXACT_ONLY: &str = " AND membaton_exact(m.norm_text, :ids) > 0";

fn fts_sql(f: &Filter, exact_only: bool) -> String {
    format!(
        // CROSS JOIN keeps the FTS match outside, run once; a plain JOIN let SQLite re-run it per memory row.
        "SELECT {COLS} FROM (SELECT rowid AS id, bm25(memory_fts) AS rank FROM memory_fts WHERE memory_fts MATCH :q) f
         CROSS JOIN memory m ON m.id = f.id
         WHERE {}{} ORDER BY {EXACT}, {CONTEXT}, f.rank, max(m.verified_ms, m.occurred_ms) DESC, m.seq DESC LIMIT :limit",
        f.sql(),
        if exact_only { EXACT_ONLY } else { "" }
    )
}

/// `membaton_exact(text, ids)`: how many of the identifiers hold in the text as whole tokens (`bigram::exact_hits`), evaluated inside the one query.
fn register(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function("membaton_exact", 2, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |c| {
        Ok(match (c.get_raw(0), c.get_raw(1)) {
            (ValueRef::Text(t), ValueRef::Text(i)) => bigram::exact_hits(&String::from_utf8_lossy(t), &String::from_utf8_lossy(i)),
            _ => 0,
        })
    })
}

/// What a ranked search is given besides the text: the exact identifiers of the query.
struct Rank<'a> {
    ids: Option<&'a str>,
    /// U185: only rows that hold the identifiers (a single clear identifier query), cut before the `LIMIT`.
    exact_only: bool,
}

fn run_fts(conn: &Connection, q: &str, p: &Params, f: &Filter, r: &Rank) -> rusqlite::Result<Vec<Hit>> {
    collect(conn, &fts_sql(f, r.exact_only), p, f, &[(":q", &q), (":ids", &r.ids)])
}

fn run_instr(conn: &Connection, q: &str, p: &Params, f: &Filter, r: &Rank) -> rusqlite::Result<Vec<Hit>> {
    let sql = format!(
        "SELECT {COLS} FROM memory m WHERE instr(m.norm_text, :q) > 0 AND {}{} ORDER BY {CONTEXT}, m.seq DESC LIMIT :limit",
        f.sql(),
        if r.exact_only { EXACT_ONLY } else { "" }
    );
    let args: [(&str, &dyn rusqlite::ToSql); 2] = [(":q", &q), (":ids", &r.ids)];
    collect(conn, &sql, p, f, &args[..if r.exact_only { 2 } else { 1 }])
}

fn collect(conn: &Connection, sql: &str, p: &Params, f: &Filter, more: &[(&str, &dyn rusqlite::ToSql)]) -> rusqlite::Result<Vec<Hit>> {
    let mut st = conn.prepare(sql)?;
    let mut args = vec![
        (":project", &p.project_id as &dyn rusqlite::ToSql),
        (":now", &p.now_ms),
        (":wt", &f.worktree_id),
        (":since", &f.since_ms),
    ];
    let limit = p.limit as i64;
    args.push((":limit", &limit));
    args.extend_from_slice(more);
    st.query_map(args.as_slice(), |r| Ok(Hit { id: r.get(0)?, seq: r.get(1)?, title: r.get(2)?, kind: r.get(3)?, body: r.get(4)? }))?
        .collect()
}

pub fn search(conn: &Connection, query: &str, p: &Params) -> rusqlite::Result<Vec<Hit>> {
    search_with(conn, query, p, &Filter::default())
}

/// `search` with the `memory_recall` filters.
/// The order is decided in one query before `LIMIT`, never by moving rows inside a page.
pub fn search_with(conn: &Connection, query: &str, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    ranked(conn, query, p, f, false)
}

/// `search_with` for `memory_recall` (U185): a query that is one clear code identifier returns only the rows that hold it as a whole token (the
/// same SQL exactness as the ranking, so a checkpoint's plain fields count), empty on a miss; any other query is `search_with`.
pub fn recall(conn: &Connection, query: &str, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    ranked(conn, query, p, f, bigram::single_identifier(query).is_some())
}

fn ranked(conn: &Connection, query: &str, p: &Params, f: &Filter, exact_only: bool) -> rusqlite::Result<Vec<Hit>> {
    let norm = bigram::normalize(query);
    let norm = norm.trim();
    if norm.is_empty() {
        return Ok(Vec::new());
    }
    register(conn)?;
    let ids = bigram::identifiers(query).join("\u{1f}");
    let r = Rank { ids: (!ids.is_empty()).then_some(ids.as_str()), exact_only };
    let Some(q) = bigram::fts_query(query) else {
        return run_instr(conn, norm, p, f, &r);
    };
    // A syntax error from FTS5 (not expected from our own grammar) falls back to instr.
    let hits = match run_fts(conn, &q.and, p, f, &r) {
        Ok(h) => h,
        Err(rusqlite::Error::SqliteFailure(..)) => return run_instr(conn, norm, p, f, &r),
        Err(e) => return Err(e),
    };
    match (hits.is_empty(), q.or) {
        (true, Some(or)) => run_fts(conn, &or, p, f, &r),
        _ => Ok(hits),
    }
}

/// `memory_recall` without a query: the live rows that pass the filters, newest (largest seq) first.
pub fn list(conn: &Connection, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    let sql = format!("SELECT {COLS} FROM memory m WHERE {} ORDER BY m.seq DESC LIMIT :limit", f.sql());
    collect(conn, &sql, p, f, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The FTS match must run once and drive the join: with `memory` outside, SQLite re-ran it per row
    /// (0005 evaluation: seconds at 10,000 rows).
    #[test]
    fn fts_match_drives_the_join() {
        let c = crate::db::open(std::path::Path::new(":memory:")).unwrap();
        register(&c).unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {}", fts_sql(&Filter::default(), false));
        let plan: Vec<String> = c
            .prepare(&sql)
            .unwrap()
            .query_map(rusqlite::named_params! {":q": "x", ":project": "p", ":now": 0, ":wt": None::<String>, ":since": None::<i64>, ":limit": 5, ":ids": None::<String>}, |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(plan[0].contains("memory_fts"), "{plan:?}");
    }
}
