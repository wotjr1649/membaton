//! Session-start eligibility notices and their receipts (0017 spec 8, plan D): what the user is told, in the user-only
//! `systemMessage`, about decisions and a handoff that are about to leave memory, and the notice state kept across sessions.
//!
//! Three kinds, each with a scope and a mark in `notice_seen` (schema 8): `expiry` (per host and project) and `handoff` (per host and
//! worktree), whose mark is the identity of the daily window shown in (`localtime`), and `standing` (per host and project), whose mark is the last event number shown, with
//! the counts `held` and `held_upto` that pruned events were folded into. A notice is issued only when the answer has room for it,
//! and only the hook's ack after it wrote its output (the `lost`/`shown` path, receipts `notice1:<id>`) moves a mark, so a lost
//! output shows the notice again: duplicates are possible, losses are not. A receipt names only its `notice_issued` row, which holds the
//! host, session, kind, scope and mark counted when the answer was built, so an ack can neither forge nor raise a mark.
//! Nothing here reads or prints a body, a quote, a digest or a credential: titles cut to 40, ids, dates and counts only.
//!
//! The standing text counts the events by kind (at most three titles, count-only once events were folded or too many) and is bounded; the
//! events themselves are written by `policy` and by the tick's review (`review`).

use crate::inject::{DECISION_TITLE_CHARS, cut};
use crate::localtime::{self, Zone};
use crate::policy::{self, next_seq};
use crate::scope::{Host, Session};
use crate::settings::Settings;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

/// The receipt namespace in the `lost`/`shown` list; no ledger nonce and no `wait1:` receipt has it.
pub const PREFIX: &str = "notice1:";
/// Titles shown per notice before the omitted count.
pub const TITLES: usize = 3;
/// Standing events are kept this long whatever their acknowledgement (they are the admission history).
pub const EVENT_KEEP: i64 = policy::AUX_RETENTION;
/// Receipts are kept this long; one pruned before its ack cannot be verified, so the notice shows again.
pub const RECEIPT_KEEP: i64 = crate::delivery::KEEP;

/// The notices of one start: their text for the `systemMessage` and the receipts for `lost`.
pub struct Issued {
    pub text: String,
    pub tokens: Vec<String>,
}

/// One notice owed: its identity, the mark an ack records, and its text in full and in counts only.
pub struct Part {
    pub kind: &'static str,
    pub scope: String,
    pub mark: i64,
    pub full: String,
    pub short: String,
}

/// A title as one line without control characters, cut to the injection's title length.
fn title(t: &str) -> String {
    cut(&t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" "), DECISION_TITLE_CHARS)
}

/// "1 decision expires soon", "3 decisions expire soon": the noun and the verb agree with the exact count.
fn clause(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The titles in quotes, then the exact number of selected rows they leave out.
fn list(items: &[(String, i64)], n: i64) -> String {
    let shown = items.iter().map(|t| format!("\"{}\"", t.0)).collect::<Vec<_>>().join(", ");
    match n - items.len() as i64 {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

type Args<'a> = &'a [(&'a str, &'a dyn rusqlite::ToSql)];

/// The exact number of rows of the narrow selection `sel` (policy's, limited to the scope, an index range read) and the first
/// `titles` of them by earliest expiry as (title, expires_ms): no body is loaded and only those rows are joined.
fn picked(conn: &Connection, sel: &str, args: Args, titles: usize) -> rusqlite::Result<(i64, Vec<(String, i64)>)> {
    let n = conn.query_row(&format!("SELECT count(*) FROM ({sel})"), args, |r| r.get(0))?;
    if titles == 0 || n == 0 {
        return Ok((n, Vec::new()));
    }
    let mut st = conn.prepare(&format!("SELECT t.title, s.expires_ms FROM ({sel}) s JOIN memory t ON t.id = s.id ORDER BY s.expires_ms, s.id LIMIT {titles}"))?;
    let rows = st.query_map(args, |r| Ok((title(&r.get::<_, String>(0)?), r.get(1)?)))?.collect::<Result<_, _>>()?;
    Ok((n, rows))
}

fn seen(conn: &Connection, host: &str, scope: &str, kind: &str) -> rusqlite::Result<Option<(i64, i64, i64)>> {
    conn.query_row(
        "SELECT mark, held, held_upto FROM notice_seen WHERE host=?1 AND scope_id=?2 AND kind=?3",
        params![host, scope, kind],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

/// What each kind of standing event says, in the order shown.
const STANDING_KINDS: [(&str, &str); 7] = [
    ("added", "added"),
    ("changed", "changed"),
    ("demoted", "made ordinary"),
    ("retired", "retired"),
    ("restored", "restored"),
    ("flagged", "flagged to re-verify"),
    ("unflagged", "drift flag cleared"),
];

/// The number of events above a mark per kind: one pass over the project's range of `standing_notice`, counts only.
pub const STANDING_COUNTS_SQL: &str = "SELECT kind, count(*) FROM standing_event INDEXED BY standing_notice WHERE project_id = ?1 AND seq > ?2 GROUP BY kind";

/// The first events of one kind above a mark by event number, with the title of each row when it is still eligible (no sort, no grouping,
/// at most the limit): the range of `standing_notice` is walked in order and stops at the limit.
pub const STANDING_TITLES_SQL: &str = "SELECT e.memory_id, t.title FROM standing_event e INDEXED BY standing_notice
    LEFT JOIN memory t ON t.id = e.memory_id AND t.project_id = e.project_id AND t.state <> 'forgotten'
    WHERE e.project_id = ?1 AND e.seq > ?2 AND e.kind = ?3 ORDER BY e.seq LIMIT ?4";

/// The events above `mark` of a project as one clause per kind, counted per event (a row flagged three ways, or cleared and flagged
/// again, is that many events). Each clause lists the first `TITLES` events of its kind by number: a row that holds several of them
/// shows once as `(n times)`, its title in quotes (cut to 40, one line) or, when the row is deleted or forgotten, `#<id> (deleted)` and
/// no text; then the exact number of events left out. Events of a kind this version does not know are counted apart, never hidden.
/// `unflagged` says only that a drift flag was cleared: another flag (age, conflict) may remain.
fn standing_clauses(conn: &Connection, project: &str, mark: i64) -> rusqlite::Result<Vec<String>> {
    let counts: Vec<(String, i64)> = conn.prepare_cached(STANDING_COUNTS_SQL)?.query_map(params![project, mark], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let mut rows = conn.prepare_cached(STANDING_TITLES_SQL)?;
    let (mut out, mut known) = (Vec::new(), 0);
    for (kind, what) in STANDING_KINDS {
        let Some(n) = counts.iter().find(|c| c.0 == kind).map(|c| c.1) else { continue };
        known += n;
        let events: Vec<(i64, Option<String>)> = rows.query_map(params![project, mark, kind, TITLES as i64], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        let mut entries: Vec<(i64, Option<String>, i64)> = Vec::new();
        for (id, t) in &events {
            match entries.iter_mut().find(|e| e.0 == *id) {
                Some(e) => e.2 += 1,
                None => entries.push((*id, t.clone(), 1)),
            }
        }
        let shown: Vec<String> = entries
            .iter()
            .map(|(id, t, times)| {
                let name = t.as_deref().map_or_else(|| format!("#{id} (deleted)"), |t| format!("\"{}\"", title(t)));
                if *times > 1 { format!("{name} ({times} times)") } else { name }
            })
            .collect();
        let more = n - events.len() as i64;
        out.push(format!("{what} {}{}", shown.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }));
    }
    let other: i64 = counts.iter().map(|c| c.1).sum::<i64>() - known;
    if other > 0 {
        out.push(format!("{other} other {}", if other == 1 { "change" } else { "changes" }));
    }
    Ok(out)
}

/// The notices this session is owed at `now`, in the order they are shown. `init` (inside the write transaction): a first start of
/// the host in the project records its standing mark at the project's last event, so it is told no history.
pub fn owed(conn: &Connection, ses: &Session, s: &Settings, zone: &Zone, w: i64, now: i64, init: bool) -> rusqlite::Result<Vec<Part>> {
    // read without writing: `issue` commits the window before it asks. The daily identity follows the wall clock `w` like the other
    // daily paths; `now` (the policy clock, which never goes back) only decides what has expired
    let (host, day) = (ses.host.as_str(), localtime::window(conn, zone, w, false)?.id);
    let (soon, grace, before) = (policy::ms(s.stale_promote_before_expiry), policy::ms(s.retention_grace), policy::ms(s.stale_handoff_before_expiry));
    let mut parts = Vec::new();

    // decisions about to expire or expired within the grace period, once per host, project and daily window. At most `TITLES` titles
    // in all, the ones expiring soon first; every count is exact
    if seen(conn, host, &ses.project_id, "expiry")?.is_none_or(|(m, ..)| m < day) {
        let project = ses.project_id.as_str();
        let (near, near_titles) = picked(conn, policy::EXPIRING_DECISIONS_IN, &[(":now", &now), (":soon", &soon), (":project", &project)], TITLES)?;
        let (gone, gone_titles) = picked(conn, policy::EXPIRED_DECISIONS_IN, &[(":now", &now), (":grace", &grace), (":project", &project)], TITLES - near_titles.len())?;
        if near + gone > 0 {
            let join = |with_titles: bool| {
                let soon = (near > 0).then(|| {
                    let what = format!("{} soon", if near == 1 { "expires" } else { "expire" });
                    let head = clause(near, "decision", "decisions");
                    if with_titles && !near_titles.is_empty() { format!("{head} {what}: {}", list(&near_titles, near)) } else { format!("{head} {what}") }
                });
                let past = (gone > 0).then(|| {
                    let what = format!("{} expired and {} no longer given to the agent", if gone == 1 { "has" } else { "have" }, if gone == 1 { "is" } else { "are" });
                    let head = clause(gone, "decision", "decisions");
                    if with_titles && !gone_titles.is_empty() { format!("{head} {what}: {}", list(&gone_titles, gone)) } else { format!("{head} {what}") }
                });
                [soon, past].into_iter().flatten().collect::<Vec<_>>().join("; ")
            };
            let grace_note = if gone > 0 { " An expired decision can still be read until its grace period ends." } else { "" };
            let keep = "To keep one, ask your agent to save it again; that may need your own words as evidence.";
            parts.push(Part {
                kind: "expiry",
                scope: ses.project_id.clone(),
                mark: day,
                full: format!("MemBaton: in this project, {}. {keep}{grace_note}", join(true)),
                short: format!("MemBaton: in this project, {}. Ask your agent to save the ones to keep again.", join(false)),
            });
        }
    }

    // the worktree's newest handoff, once per host, worktree and daily window
    if seen(conn, host, &ses.worktree_id, "handoff")?.is_none_or(|(m, ..)| m < day) {
        let (project, worktree) = (ses.project_id.as_str(), ses.worktree_id.as_str());
        let (n, rows) = picked(conn, policy::HANDOFFS_IN, &[(":now", &now), (":before", &before), (":grace", &grace), (":project", &project), (":worktree", &worktree)], 1)?;
        if let Some((name, at)) = rows.first().filter(|_| n > 0) {
            let (what, tail) = if *at > now { ("expires", "Ask your agent to save a new one before then.") } else { ("expired and is no longer given to the agent", "Ask your agent to save a new one.") };
            parts.push(Part {
                kind: "handoff",
                scope: ses.worktree_id.clone(),
                mark: day,
                full: format!("MemBaton: this worktree's latest handoff \"{name}\" {what} on {}. {tail}", zone.date(*at)),
                short: format!("MemBaton: this worktree's latest handoff {what} on {}. {tail}", zone.date(*at)),
            });
        }
    }

    // standing changes above the host's mark, plus the counts folded from pruned events: exact, counts only, also with no memory row
    // left. The mark issued is the greatest event counted, never one that was not
    let mut row = seen(conn, host, &ses.project_id, "standing")?;
    if row.is_none() && init {
        conn.execute(
            "INSERT INTO notice_seen(host, scope_id, kind, mark) SELECT ?1, ?2, 'standing', coalesce(max(seq), 0) FROM standing_event WHERE project_id=?2
             ON CONFLICT(host, scope_id, kind) DO NOTHING",
            params![host, ses.project_id],
        )?;
        row = seen(conn, host, &ses.project_id, "standing")?;
    }
    if let Some((mark, held, held_upto)) = row {
        let (n, last): (i64, i64) = conn.query_row(
            "SELECT count(*), coalesce(max(seq), 0) FROM standing_event WHERE project_id=?1 AND seq > ?2",
            params![ses.project_id, mark],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let total = held + n;
        if total > 0 {
            let head = format!("MemBaton: {total} {} made to this project's standing decisions since your last session here", if total == 1 { "change was" } else { "changes were" });
            let short = format!("{head}.");
            let mut clauses = standing_clauses(conn, &ses.project_id, mark)?;
            // counts folded from pruned events have no titles
            if held > 0 && !clauses.is_empty() {
                clauses.push(format!("and {held} earlier {}", if held == 1 { "change" } else { "changes" }));
            }
            let full = if clauses.is_empty() { short.clone() } else { format!("{head}: {}.", clauses.join("; ")) };
            parts.push(Part { kind: "standing", scope: ses.project_id.clone(), mark: last.max(held_upto), full, short });
        }
    }
    Ok(parts)
}

/// The notices this start is owed that fit, with their receipts, written in one transaction. `fits` says whether the whole
/// `systemMessage` still fits the host with the given text added to the daemon's other notices, serialized and escaped as printed, so
/// an omitted notice is never issued (and never counts as shown). All in full, else all in counts, else the ones that fit in
/// counts, in order.
pub fn issue(core: &crate::core::Core, ses: &Session, zone: &Zone, w: i64, fits: &dyn Fn(&str) -> bool) -> rusqlite::Result<Option<Issued>> {
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = policy::clock(&tx, w)?.now;
    localtime::window(&tx, zone, w, true)?;
    let parts = owed(&tx, ses, &core.settings, zone, w, now, true)?;
    let join = |texts: &[&str]| texts.join(" ");
    let (full, short): (Vec<&str>, Vec<&str>) = (parts.iter().map(|p| p.full.as_str()).collect(), parts.iter().map(|p| p.short.as_str()).collect());
    let chosen: Vec<(&Part, &str)> = if parts.is_empty() {
        Vec::new()
    } else if fits(&join(&full)) {
        parts.iter().zip(full).collect()
    } else if fits(&join(&short)) {
        parts.iter().zip(short).collect()
    } else {
        let mut kept: Vec<(&Part, &str)> = Vec::new();
        for (p, t) in parts.iter().zip(short) {
            let all: Vec<&str> = kept.iter().map(|k| k.1).chain([t]).collect();
            if fits(&join(&all)) {
                kept.push((p, t));
            }
        }
        kept
    };
    let mut tokens = Vec::new();
    for (p, _) in &chosen {
        let id = next_seq(&tx)?;
        tx.execute(
            "INSERT INTO notice_issued(id, host, session_id, kind, scope_id, mark, issued_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, ses.host.as_str(), ses.session_id, p.kind, p.scope, p.mark, now],
        )?;
        tokens.push(format!("{PREFIX}{id}"));
    }
    let text = join(&chosen.iter().map(|c| c.1).collect::<Vec<_>>());
    tx.commit()?;
    Ok((!tokens.is_empty()).then_some(Issued { text, tokens }))
}

/// An ack's `shown` list: applies each notice receipt whose row exists for this host and session and whose kind and scope still
/// belong to the session (a forged, other host's or session's, malformed, pruned or repeated one changes nothing), moves the host's
/// mark up to the mark counted when the answer was built and never down, clears `held` once a standing mark reaches `held_upto`,
/// and deletes the row. Returns the other entries for the next split. All in one transaction.
pub fn acknowledge(conn: &Connection, host: Host, session_id: &str, shown: &[String]) -> rusqlite::Result<Vec<String>> {
    let (mine, rest): (Vec<&String>, Vec<&String>) = shown.iter().partition(|t| t.starts_with(PREFIX));
    if mine.is_empty() {
        return Ok(rest.into_iter().cloned().collect());
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    for t in mine {
        let body = &t[PREFIX.len()..];
        let Some(id) = body.parse::<i64>().ok().filter(|id| *id > 0 && id.to_string() == body) else { continue };
        let issued = tx
            .query_row(
                "SELECT i.kind, i.scope_id, i.mark FROM notice_issued i JOIN session s ON s.host = i.host AND s.session_id = i.session_id
                 WHERE i.id=?1 AND i.host=?2 AND i.session_id=?3
                   AND ((i.kind IN ('expiry', 'standing') AND s.project_id = i.scope_id) OR (i.kind = 'handoff' AND s.worktree_id = i.scope_id))",
                params![id, host.as_str(), session_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
            )
            .optional()?;
        let Some((kind, scope, mark)) = issued else { continue };
        tx.execute(
            "INSERT INTO notice_seen(host, scope_id, kind, mark) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(host, scope_id, kind) DO UPDATE SET mark = max(mark, excluded.mark)",
            params![host.as_str(), scope, kind, mark],
        )?;
        if kind == "standing" {
            tx.execute(
                "UPDATE notice_seen SET held = 0 WHERE host=?1 AND scope_id=?2 AND kind='standing' AND mark >= held_upto",
                params![host.as_str(), scope],
            )?;
        }
        tx.execute("DELETE FROM notice_issued WHERE id=?1", [id])?;
    }
    tx.commit()?;
    Ok(rest.into_iter().cloned().collect())
}

/// The notice part of prune (plan D), inside the prune transaction and after its clock and settings stops, in this order:
/// (1) each standing mark below an event older than `EVENT_KEEP` folds the count and the greatest number of those events into
/// `held` and `held_upto`; (2) those events are deleted (events never cascade from memory and are never deleted for being
/// acknowledged); (3) receipts older than `RECEIPT_KEEP` are deleted; (4) a mark of a scope with no memory row is deleted when it is
/// fully acknowledged: always for `expiry` and `handoff` (they render from live rows), for `standing` only with no `held` and no event
/// above the mark, so pending counts survive the last memory row.
pub fn prune(tx: &Transaction, now: i64) -> rusqlite::Result<()> {
    let old = "e.project_id = notice_seen.scope_id AND e.at_ms < ?1 AND e.seq > notice_seen.mark";
    tx.execute(
        &format!(
            "UPDATE notice_seen SET held = held + (SELECT count(*) FROM standing_event e WHERE {old}),
               held_upto = max(held_upto, (SELECT coalesce(max(e.seq), 0) FROM standing_event e WHERE {old}))
             WHERE kind = 'standing' AND EXISTS (SELECT 1 FROM standing_event e WHERE {old})"
        ),
        [now - EVENT_KEEP],
    )?;
    tx.execute("DELETE FROM standing_event WHERE at_ms < ?1", [now - EVENT_KEEP])?;
    tx.execute("DELETE FROM notice_issued WHERE issued_ms < ?1", [now - RECEIPT_KEEP])?;
    tx.execute(
        "DELETE FROM notice_seen WHERE
           (kind = 'expiry' AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.project_id = notice_seen.scope_id))
        OR (kind = 'handoff' AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.worktree_id = notice_seen.scope_id))
        OR (kind = 'standing' AND held = 0 AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.project_id = notice_seen.scope_id)
            AND NOT EXISTS (SELECT 1 FROM standing_event e WHERE e.project_id = notice_seen.scope_id AND e.seq > notice_seen.mark))",
        [],
    )?;
    Ok(())
}
