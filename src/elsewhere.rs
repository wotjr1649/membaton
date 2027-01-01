//! Another project, on request (0064): what a project is called, which project a name names, whether the user typed that name, and what a turn that
//! was given an item of another project leaves.

use crate::core::Core;
use crate::evidence::{self, Bound};
use crate::scope::Session;
use crate::{mcp, policy, sanitize};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::sync::MutexGuard;

/// The `meta` key whose row closes a project to the sessions of every other one.
pub fn closed_key(project: &str) -> String {
    format!("project_closed_{project}")
}

/// Whether the project is closed.
pub fn is_closed(conn: &Connection, project: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE k = ?1)", [closed_key(project)], |r| r.get(0))
}

/// What a project is called, from the path of its `scope` row: the folder that holds `.git` or the marker, else the last part of the path (a bare
/// repository, a submodule, a separate git folder) without a trailing `.git`.
pub fn name_of(path: &str) -> String {
    let path = path.trim_end_matches('/');
    let folder = path.strip_suffix("/.git").or_else(|| path.strip_suffix("/.membaton"));
    let last = |p: &str| p.rsplit('/').next().unwrap_or("").to_string();
    let name = folder.map_or_else(|| last(path.strip_suffix(".git").unwrap_or(path)), last);
    // the root of a drive has no folder name, and its letter stands in every path on it
    if name.ends_with(':') {
        return String::new();
    }
    sanitize::one_line(&sanitize::sanitize(&name, true)).trim().to_string()
}

fn hangul(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

/// Where the normalized `text` holds the normalized `name` as a word of its own: no letter, digit, `_` or `-` stands beside it, except Hangul after
/// a name that does not end in Hangul, as a particle does. A name of one character stands nowhere.
pub fn stands_at(text: &str, name: &str) -> Option<usize> {
    let last = name.chars().last().filter(|_| name.chars().nth(1).is_some())?;
    let joins = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let free = |at: usize| {
        let after = text[at + name.len()..].chars().next();
        !text[..at].chars().next_back().is_some_and(joins) && after.is_none_or(|c| !joins(c) || (hangul(c) && !hangul(last)))
    };
    text.char_indices().map(|(at, _)| at).find(|&at| text[at..].starts_with(name) && free(at))
}

/// A project a session does not belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Other {
    pub id: String,
    /// As its folder has it.
    pub name: String,
}

/// What a name names for a session of one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    One(Other),
    Own,
    Several,
    None,
}

/// Every other project that is open, with its name.
fn open(conn: &Connection, own: &str) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare_cached(
        "SELECT id, display_path FROM scope s WHERE kind = 'project' AND id <> ?1 AND NOT EXISTS (SELECT 1 FROM meta WHERE k = 'project_closed_' || s.id) ORDER BY id",
    )?
    .query_map([own], |r| Ok((r.get(0)?, name_of(&r.get::<_, String>(1)?))))?
    .collect()
}

fn own_name(conn: &Connection, own: &str) -> rusqlite::Result<Option<String>> {
    let path: Option<String> = conn.query_row("SELECT display_path FROM scope WHERE id = ?1 AND kind = 'project'", [own], |r| r.get(0)).optional()?;
    Ok(path.map(|p| evidence::normalize(&name_of(&p))))
}

/// The project that the normalized `name` names for a session of `own` (0064 spec 1.1): the only open one of that name that holds a live item, and
/// none when the session's own project has the name.
pub fn named(conn: &Connection, own: &str, name: &str, now: i64) -> rusqlite::Result<Named> {
    if own_name(conn, own)?.as_deref() == Some(name) {
        return Ok(Named::Own);
    }
    let mut found = Vec::new();
    for (id, called) in open(conn, own)? {
        if evidence::normalize(&called) == name {
            // the first one is enough: every recall and detail asks this, also of a project with thousands
            let any: bool = conn
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM memory INDEXED BY item_title WHERE project_id = ?1 AND kind <> 'checkpoint' AND state = 'active' AND expires_ms > ?2)")?
                .query_row(params![id, now], |r| r.get(0))?;
            if any {
                found.push(Other { id, name: called });
            }
        }
    }
    Ok(match found.len() {
        0 => Named::None,
        1 => Named::One(found.remove(0)),
        _ => Named::Several,
    })
}

/// Why a session is not given another project. The words are fixed and name nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Unread,
    NotTyped,
    Own,
    Several,
    None,
}

impl Refused {
    pub fn text(self) -> &'static str {
        match self {
            Refused::Unread => "not read: what the user typed in this session cannot be checked now. Do not retry; tell the user.",
            Refused::NotTyped => "not read: the user has not typed that project name in this session. Ask the user to type it if they want that project searched; a name in a paste, a tool result or a chosen option does not count.",
            Refused::Own => "that is this session's own project: leave `project` out",
            Refused::Several => "not read: several open projects with memory have that name. Ask the user which one; `membaton project close` in the folders of the others leaves one.",
            Refused::None => "not read: no other open project of that name holds memory",
        }
    }
}

/// The project that `name` (as called) names, when the user typed it in the bound session (0064 spec 2, 3.1 and 3.3), with the connection under which
/// everything but the transcript was judged: memory off, the binding the transcript was read for, closing and the name. The transcript is read
/// without the database.
pub fn reach<'a>(core: &'a Core, ses: &Session, name: &str, clock: &dyn Fn() -> i64) -> Result<Result<(MutexGuard<'a, Connection>, Other), Refused>, String> {
    let db = |e: rusqlite::Error| format!("database error: {e}");
    let name = evidence::normalize(name);
    let source: Bound = match mcp::transcript_of(core, ses, clock())? {
        Ok(b) => b,
        Err(_) => return Ok(Err(Refused::Unread)),
    };
    let max = core.settings.standing_quote_text_max as usize;
    match evidence::typed_name(&source, &|text| stands_at(text, &name).is_some(), max, Some(&core.token), &mcp::lineage_judge(core, ses, clock)) {
        Ok(true) => {}
        Ok(false) => return Ok(Err(Refused::NotTyped)),
        Err(_) => return Ok(Err(Refused::Unread)),
    }
    core.summarizer.probe("elsewhere");
    let conn = mcp::live(core, ses, clock())?;
    if !policy::still_bound(&conn, &source).map_err(db)? {
        return Ok(Err(Refused::Unread));
    }
    let now = policy::clock(&conn, clock()).map_err(db)?.now;
    Ok(match named(&conn, &ses.project_id, &name, now).map_err(db)? {
        Named::One(other) => Ok((conn, other)),
        Named::Own => Err(Refused::Own),
        Named::Several => Err(Refused::Several),
        Named::None => Err(Refused::None),
    })
}

/// The name of the project that holds the live item `id`, when that name names it for a session of `own`: only then is the transcript worth a read.
pub fn holder(conn: &Connection, own: &str, id: i64, now: i64) -> rusqlite::Result<Option<String>> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT s.id, s.display_path FROM memory m JOIN scope s ON s.id = m.project_id AND s.kind = 'project'
              WHERE m.id = ?1 AND m.project_id <> ?2 AND m.state = 'active' AND m.expires_ms > ?3",
            params![id, own, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((project, path)) = row else { return Ok(None) };
    let name = name_of(&path);
    Ok(match named(conn, own, &evidence::normalize(&name), now)? {
        Named::One(o) if o.id == project => Some(name),
        _ => None,
    })
}

/// The line at a prompt that names another project (0064 spec 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub project: String,
    pub text: String,
}

/// The line on the first project that a name in the prompt's typed `pieces` names for a session of `own`, of those that have not `had` theirs.
pub fn line(conn: &Connection, own: &str, pieces: &[String], had: &dyn Fn(&str) -> bool, now: i64) -> rusqlite::Result<Option<Line>> {
    let mut found: Vec<((usize, usize), String)> = open(conn, own)?
        .into_iter()
        .filter_map(|(_, called)| {
            let name = evidence::normalize(&called);
            let at = pieces.iter().enumerate().find_map(|(n, p)| stands_at(p, &name).map(|at| (n, at)))?;
            Some((at, name))
        })
        .collect();
    found.sort();
    for (_, name) in found {
        if let Named::One(o) = named(conn, own, &name, now)?
            && !had(&o.id)
        {
            let items: i64 = conn
                .prepare_cached("SELECT count(*) FROM memory INDEXED BY item_title WHERE project_id = ?1 AND kind <> 'checkpoint' AND state = 'active' AND expires_ms > ?2")?
                .query_row(params![o.id, now], |r| r.get(0))?;
            let text = format!("MemBaton: \"{0}\" is another project with stored memory ({items}); memory_recall with project \"{0}\" searches it.", o.name);
            return Ok(Some(Line { project: o.id, text }));
        }
    }
    Ok(None)
}

/// Records the items of another project that an answer gives, and marks the session's newest held turn: its answer is not stored (0064 spec 6).
pub fn given(conn: &mut Connection, ses: &Session, ids: &[i64]) -> rusqlite::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (host, sid) = (ses.host.as_str(), ses.session_id.as_str());
    policy::record_shown(&tx, host, sid, ids)?;
    tx.execute("UPDATE turn SET quiet = 1 WHERE host = ?1 AND session_id = ?2 AND turn = (SELECT max(turn) FROM turn WHERE host = ?1 AND session_id = ?2)", params![host, sid])?;
    tx.commit()
}

/// Whether the session was given an item of a project that is not its own.
pub fn was_given(conn: &Connection, host: &str, sid: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM item_shown i JOIN memory m ON m.id = i.memory_id JOIN session s ON s.host = i.host AND s.session_id = i.session_id
          WHERE i.host = ?1 AND i.session_id = ?2 AND m.project_id <> s.project_id)",
        params![host, sid],
        |r| r.get(0),
    )
}
