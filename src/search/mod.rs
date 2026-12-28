//! Search (spec section 11): redacted text is indexed as bigram tokens in FTS5, with an instr
//! fallback. The scope, state and expiry filters and the LIMIT sit in the outer query.

pub mod bigram;

use rusqlite::functions::FunctionFlags;
use rusqlite::types::ValueRef;
use rusqlite::Connection;
use std::collections::HashMap;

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
    /// The time `since` filters by.
    pub occurred_ms: i64,
}

/// `memory_recall` filters (spec section 9). The default passes every live row of the project.
#[derive(Debug, Clone, Copy, Default)]
pub struct Filter<'a> {
    /// Empty: every kind. Unknown kinds match nothing.
    pub kinds: &'a [&'a str],
    /// `scope = worktree`: the items of the project and the checkpoints of this worktree.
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
            .filter_map(|k| crate::policy::KINDS.iter().find(|n| *n == k))
            .map(|n| format!("'{n}'"))
            .collect();
        let kinds = match (self.kinds.is_empty(), ks.is_empty()) {
            (true, _) => String::new(),
            (false, true) => " AND 0".into(),
            (false, false) => format!(" AND m.kind IN ({})", ks.join(",")),
        };
        format!(
            "{OUTER} AND (:wt IS NULL OR m.kind <> 'checkpoint' OR m.worktree_id = :wt) AND (:since IS NULL OR m.occurred_ms >= :since){kinds}"
        )
    }
}

/// `(norm_text, fts_text)` for the (already sanitized and redacted) title and body.
pub fn index_row(title: &str, body: &str) -> (String, String) {
    let text = format!("{title}\n{body}");
    (bigram::normalize(&text), bigram::index_text(&text))
}

const OUTER: &str = "m.project_id = :project AND m.state = 'active' AND m.expires_ms > :now";
const COLS: &str = "m.id, m.seq, m.title, m.kind, m.body, m.occurred_ms";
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
    st.query_map(args.as_slice(), hit)?.collect()
}

/// A row of [`COLS`].
fn hit(r: &rusqlite::Row) -> rusqlite::Result<Hit> {
    Ok(Hit { id: r.get(0)?, seq: r.get(1)?, title: r.get(2)?, kind: r.get(3)?, body: r.get(4)?, occurred_ms: r.get(5)? })
}

pub fn search(conn: &Connection, query: &str, p: &Params) -> rusqlite::Result<Vec<Hit>> {
    search_with(conn, query, p, &Filter::default())
}

/// `search` with the `memory_recall` filters.
/// The order is decided in one query before `LIMIT`, never by moving rows inside a page.
pub fn search_with(conn: &Connection, query: &str, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    ranked(conn, query, p, f, false)
}

/// How many results of each wording are joined, and the constant of the reciprocal rank fusion.
const JOINED: usize = 10;
const RRF_K: f64 = 60.0;

/// The search of `memory_recall`: `query` and the further wordings `also` of the same question, at most `p.limit` rows and whether more
/// are left. Each wording is searched alone; the first [`JOINED`] of each are joined by the sum of 1 / (60 + rank), ties by the best rank,
/// then the newer. A wording that is one clear code identifier (U185) finds only the rows that hold it as a whole token (the same SQL
/// exactness as the ranking, so a checkpoint's plain fields count), and a `query` that is one ignores `also`.
pub fn recall(conn: &Connection, query: &str, also: &[String], p: &Params, f: &Filter) -> rusqlite::Result<(Vec<Hit>, bool)> {
    let exact = |q: &str| bigram::single_identifier(q).is_some();
    let also = if exact(query) { &[] } else { also };
    // one row past those joined tells that a wording has more
    let each = Params { limit: JOINED + 1, ..*p };
    let mut found: HashMap<i64, (Vec<usize>, Hit)> = HashMap::new();
    let mut more = false;
    for q in std::iter::once(query).chain(also.iter().map(String::as_str)) {
        let hits = ranked(conn, q, &each, f, exact(q))?;
        more |= hits.len() > JOINED;
        for (i, h) in hits.into_iter().take(JOINED).enumerate() {
            found.entry(h.id).or_insert_with(|| (Vec::new(), h)).0.push(i + 1);
        }
    }
    let mut joined: Vec<(f64, usize, Hit)> = found
        .into_values()
        .map(|(mut ranks, h)| {
            // the same ranks in any order of the wordings must give the same sum, bit for bit
            ranks.sort_unstable();
            (ranks.iter().map(|&r| 1.0 / (RRF_K + r as f64)).sum(), ranks[0], h)
        })
        .collect();
    joined.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(b.2.seq.cmp(&a.2.seq)));
    more |= joined.len() > p.limit;
    Ok((joined.into_iter().take(p.limit).map(|(_, _, h)| h).collect(), more))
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

/// The rows of a page read again by id, for an answer composed after the connection was released: those still live in the project, in the
/// order given.
pub fn reread(conn: &Connection, ids: &[i64], p: &Params) -> rusqlite::Result<Vec<Hit>> {
    let mut st = conn.prepare_cached(&format!("SELECT {COLS} FROM memory m WHERE m.id = :id AND {OUTER}"))?;
    let mut hits = Vec::with_capacity(ids.len());
    for id in ids {
        let mut rows = st.query_map(rusqlite::named_params! {":id": id, ":project": p.project_id, ":now": p.now_ms}, hit)?;
        hits.extend(rows.next().transpose()?);
    }
    Ok(hits)
}

/// `memory_recall` without a query: the live rows that pass the filters, newest (largest seq) first.
pub fn list(conn: &Connection, p: &Params, f: &Filter) -> rusqlite::Result<Vec<Hit>> {
    collect(conn, &list_sql(f), p, f, &[])
}

/// The statement of [`list`], pinned so a test can read its plan.
pub fn list_sql(f: &Filter) -> String {
    // without the name the planner takes the index by expiry and sorts the whole project
    format!("SELECT {COLS} FROM memory m INDEXED BY memory_newest WHERE {} AND m.seq > 0 ORDER BY m.seq DESC LIMIT :limit", f.sql())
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
