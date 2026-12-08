//! Search (spec section 11): redacted text is indexed as bigram tokens in FTS5, with an instr
//! fallback. The scope, state and expiry filters and the LIMIT sit in the outer query.

pub mod bigram;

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

fn fts_sql(f: &Filter) -> String {
    format!(
        // CROSS JOIN keeps the FTS match outside, run once; a plain JOIN let SQLite re-run it per memory row.
        "SELECT {COLS} FROM (SELECT rowid AS id, bm25(memory_fts) AS rank FROM memory_fts WHERE memory_fts MATCH :q) f
         CROSS JOIN memory m ON m.id = f.id
         WHERE {} ORDER BY f.rank, m.seq DESC LIMIT :limit",
        f.sql()
    )
}

fn run_fts(conn: &Connection, q: &str, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    collect(conn, &fts_sql(f), p, f, Some(q))
}

fn run_instr(conn: &Connection, q: &str, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    let sql = format!(
        "SELECT {COLS} FROM memory m WHERE instr(m.norm_text, :q) > 0 AND {} ORDER BY m.seq DESC LIMIT :limit",
        f.sql()
    );
    collect(conn, &sql, p, f, Some(q))
}

fn collect(conn: &Connection, sql: &str, p: &Params, f: &Filter, q: Option<&str>) -> rusqlite::Result<Vec<Hit>> {
    let mut st = conn.prepare(sql)?;
    let mut args = vec![
        (":project", &p.project_id as &dyn rusqlite::ToSql),
        (":now", &p.now_ms),
        (":wt", &f.worktree_id),
        (":since", &f.since_ms),
    ];
    let limit = p.limit as i64;
    args.push((":limit", &limit));
    if let Some(q) = &q {
        args.push((":q", q));
    }
    st.query_map(args.as_slice(), |r| Ok(Hit { id: r.get(0)?, seq: r.get(1)?, title: r.get(2)?, kind: r.get(3)?, body: r.get(4)? }))?
        .collect()
}

pub fn search(conn: &Connection, query: &str, p: &Params) -> rusqlite::Result<Vec<Hit>> {
    search_with(conn, query, p, &Filter::default())
}

/// `search` with the `memory_recall` filters.
pub fn search_with(conn: &Connection, query: &str, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    let norm = bigram::normalize(query);
    let norm = norm.trim();
    if norm.is_empty() {
        return Ok(Vec::new());
    }
    let Some(q) = bigram::fts_query(query) else {
        return run_instr(conn, norm, p, f);
    };
    // A syntax error from FTS5 (not expected from our own grammar) falls back to instr.
    let hits = match run_fts(conn, &q.and, p, f) {
        Ok(h) => h,
        Err(rusqlite::Error::SqliteFailure(..)) => return run_instr(conn, norm, p, f),
        Err(e) => return Err(e),
    };
    match (hits.is_empty(), q.or) {
        (true, Some(or)) => run_fts(conn, &or, p, f),
        _ => Ok(hits),
    }
}

/// `memory_recall` without a query: the live rows that pass the filters, newest (largest seq) first.
pub fn list(conn: &Connection, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    let sql = format!("SELECT {COLS} FROM memory m WHERE {} ORDER BY m.seq DESC LIMIT :limit", f.sql());
    collect(conn, &sql, p, f, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The FTS match must run once and drive the join: with `memory` outside, SQLite re-ran it per row
    /// (0005 evaluation: seconds at 10,000 rows).
    #[test]
    fn fts_match_drives_the_join() {
        let c = crate::db::open(std::path::Path::new(":memory:")).unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {}", fts_sql(&Filter::default()));
        let plan: Vec<String> = c
            .prepare(&sql)
            .unwrap()
            .query_map(rusqlite::named_params! {":q": "x", ":project": "p", ":now": 0, ":wt": None::<String>, ":since": None::<i64>, ":limit": 5}, |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(plan[0].contains("memory_fts"), "{plan:?}");
    }
}
