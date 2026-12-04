//! Search (spec section 11): redacted text is indexed as bigram tokens in FTS5, with an instr
//! fallback. The scope, state and expiry filters and the LIMIT sit in the outer query.

pub mod bigram;

use rusqlite::{Connection, params};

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
}

/// `(norm_text, fts_text)` for the (already sanitized and redacted) title and body.
pub fn index_row(title: &str, body: &str) -> (String, String) {
    let text = format!("{title}\n{body}");
    (bigram::normalize(&text), bigram::index_text(&text))
}

const OUTER: &str = "m.project_id = ?2 AND m.state = 'active' AND m.expires_ms > ?3";

fn run_fts(conn: &Connection, q: &str, p: &Params) -> rusqlite::Result<Vec<Hit>> {
    let sql = format!(
        "SELECT m.id, m.seq, m.title FROM memory m
         JOIN (SELECT rowid AS id, bm25(memory_fts) AS rank FROM memory_fts WHERE memory_fts MATCH ?1) f
           ON f.id = m.id
         WHERE {OUTER} ORDER BY f.rank, m.seq DESC LIMIT ?4"
    );
    collect(conn, &sql, params![q, p.project_id, p.now_ms, p.limit as i64])
}

fn run_instr(conn: &Connection, q: &str, p: &Params) -> rusqlite::Result<Vec<Hit>> {
    let sql = format!(
        "SELECT m.id, m.seq, m.title FROM memory m
         WHERE instr(m.norm_text, ?1) > 0 AND {OUTER} ORDER BY m.seq DESC LIMIT ?4"
    );
    collect(conn, &sql, params![q, p.project_id, p.now_ms, p.limit as i64])
}

fn collect(conn: &Connection, sql: &str, args: impl rusqlite::Params) -> rusqlite::Result<Vec<Hit>> {
    let mut st = conn.prepare(sql)?;
    st.query_map(args, |r| Ok(Hit { id: r.get(0)?, seq: r.get(1)?, title: r.get(2)? }))?
        .collect()
}

pub fn search(conn: &Connection, query: &str, p: &Params) -> rusqlite::Result<Vec<Hit>> {
    let norm = bigram::normalize(query);
    let norm = norm.trim();
    if norm.is_empty() {
        return Ok(Vec::new());
    }
    let Some(q) = bigram::fts_query(query) else {
        return run_instr(conn, norm, p);
    };
    // A syntax error from FTS5 (not expected from our own grammar) falls back to instr.
    let hits = match run_fts(conn, &q.and, p) {
        Ok(h) => h,
        Err(rusqlite::Error::SqliteFailure(..)) => return run_instr(conn, norm, p),
        Err(e) => return Err(e),
    };
    match (hits.is_empty(), q.or) {
        (true, Some(or)) => run_fts(conn, &or, p),
        _ => Ok(hits),
    }
}
