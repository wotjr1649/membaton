//! The delivery guarantee (0004 spec sections 1 to 3): the ledger of served data blocks, the readers of
//! both hosts' records, and the background check that finds each block in the session's transcript.

use crate::core::Core;
use crate::policy::DAY;
use crate::scope::{Host, Session};
use rusqlite::{Connection, ToSql, params};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

pub const LOST_NOTICE: &str = "MemBaton's memory did not reach this session after it was sent again (checked in the host's record). Run `membaton doctor`.";
/// Ledger rows older than this are deleted with the auxiliary rows.
pub const KEEP: i64 = 7 * DAY;
/// The check reads at most this much of a transcript from a row's offset.
pub const READ_MAX: u64 = 64 * 1024 * 1024;
/// After a Stop or stand-in Stop, the check waits this long for the host to write the turn's records.
pub const AFTER_STOP: Duration = Duration::from_secs(2);
/// The scheduler checks rows due at least this long ago.
pub const SCHEDULER_LAG: i64 = 60_000;
/// A start row not due this long after it was served (no prompt came) becomes `unchecked`.
pub const UNCHECKED_AFTER: i64 = DAY;

/// The nonce of the data block that opens `text`.
pub fn nonce_of(text: &str) -> Option<&str> {
    text.strip_prefix("<membaton-data nonce=")?.split_once('>').map(|(n, _)| n)
}

/// Where the serving hook's host records the answer: its `transcript_path` and that file's length when served.
#[derive(Debug, Clone, Copy, Default)]
pub struct Record<'a> {
    pub path: Option<&'a str>,
    pub offset: i64,
}

impl<'a> Record<'a> {
    /// Read before the connection is taken: an absolute path and its length (0 when the file is absent).
    pub fn of(path: Option<&'a str>) -> Record<'a> {
        // Codex names the same rollout `\\?\C:\...` on resume and `C:\...` at startup: one form for comparison
        // shortcut: a verbatim UNC path (`\\?\UNC\...`) keeps its prefix; strip it too if a host ever sends one.
        let path = path.map(|p| p.strip_prefix(r"\\?\").filter(|q| !q.starts_with("UNC\\")).unwrap_or(p)).filter(|p| Path::new(p).is_absolute());
        Record { path, offset: path.and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len() as i64) }
    }
}

/// One served data block.
pub struct Entry<'a> {
    pub kind: &'a str,
    pub source: Option<&'a str>,
    pub attempt: i64,
    /// Served by a prompt hook: due at once (its record is written at that turn's start).
    pub due: bool,
    /// `prompt`: the cursor when served and `served_seq`.
    pub seqs: Option<(i64, i64)>,
    /// The checkpoint the block carried whole (0011 spec 2); None for any other block.
    pub memory_id: Option<i64>,
}

/// One `pending` row for the data block that opens `text`, inside the transaction that serves it. Its `rowid` is its
/// receipt number (0012 spec 2), from `meta.next_seq`, so it is never reused, even after prune.
pub fn insert(conn: &Connection, ses: &Session, text: &str, e: &Entry, rec: Record, w: i64) -> rusqlite::Result<()> {
    let Some(nonce) = nonce_of(text) else { return Ok(()) };
    conn.execute(
        "INSERT INTO delivery(host, session_id, nonce, kind, source, attempt, served_ms, due_ms, transcript_path, from_offset, from_seq, upto_seq, memory_id, rowid)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            ses.host.as_str(),
            ses.session_id,
            nonce,
            e.kind,
            e.source,
            e.attempt,
            w,
            e.due.then_some(w),
            rec.path,
            rec.offset,
            e.seqs.map(|s| s.0),
            e.seqs.map(|s| s.1),
            e.memory_id,
            crate::policy::next_seq(conn)?
        ],
    )?;
    Ok(())
}

/// A prompt hook arrived: the session's start rows become due.
pub fn prompt_arrived(conn: &Connection, ses: &Session, w: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE delivery SET due_ms=?3 WHERE host=?1 AND session_id=?2 AND kind='start' AND due_ms IS NULL AND state='pending'",
        params![ses.host.as_str(), ses.session_id, w],
    )?;
    Ok(())
}

/// The nonces of the session's `lost` rows whose notice was not shown yet, oldest first.
pub fn lost_unshown(conn: &Connection, ses: &Session) -> rusqlite::Result<Vec<String>> {
    let mut st = conn.prepare("SELECT nonce FROM delivery WHERE host=?1 AND session_id=?2 AND state='lost' AND shown=0 ORDER BY served_ms, rowid")?;
    st.query_map(params![ses.host.as_str(), ses.session_id], |r| r.get(0))?.collect()
}

/// The hook's ack after writing the notice: only this sets `shown`.
pub fn mark_shown(conn: &Connection, host: Host, session_id: &str, nonces: &[String]) -> rusqlite::Result<()> {
    for n in nonces {
        conn.execute(
            "UPDATE delivery SET shown=1 WHERE host=?1 AND session_id=?2 AND nonce=?3 AND state='lost'",
            params![host.as_str(), session_id, n],
        )?;
    }
    Ok(())
}

/// A `missed` row to send again.
pub struct Missed {
    pub nonce: String,
    pub kind: String,
    pub source: Option<String>,
    pub from_seq: Option<i64>,
    pub upto_seq: Option<i64>,
}

/// The session's `missed` rows, oldest first.
pub fn missed(conn: &Connection, ses: &Session) -> rusqlite::Result<Vec<Missed>> {
    let mut st = conn.prepare(
        "SELECT nonce, kind, source, from_seq, upto_seq FROM delivery WHERE host=?1 AND session_id=?2 AND state='missed' ORDER BY served_ms, rowid",
    )?;
    st.query_map(params![ses.host.as_str(), ses.session_id], |r| {
        Ok(Missed { nonce: r.get(0)?, kind: r.get(1)?, source: r.get(2)?, from_seq: r.get(3)?, upto_seq: r.get(4)? })
    })?
    .collect()
}

pub fn set_state(conn: &Connection, ses: &Session, nonce: &str, state: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE delivery SET state=?4 WHERE host=?1 AND session_id=?2 AND nonce=?3",
        params![ses.host.as_str(), ses.session_id, nonce, state],
    )?;
    Ok(())
}

/// A prompt answer needs the branch: a late start (`start_served = 0`) or a `missed` start row to render again.
pub fn needs_start(conn: &Connection, ses: &Session) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT start_served = 0 OR EXISTS(SELECT 1 FROM delivery WHERE host=?1 AND session_id=?2 AND kind='start' AND state='missed')
         FROM session WHERE host=?1 AND session_id=?2",
        params![ses.host.as_str(), ses.session_id],
        |r| r.get(0),
    )
}

// ---- the host records (section 1) ----

/// The strings of one transcript record that may carry an injection; none for any other record.
pub fn record_strings(host: Host, v: &Value) -> Vec<&str> {
    match host {
        Host::Claude => {
            let a = &v["attachment"];
            let kind = a["type"].as_str();
            if v["type"] != "attachment" || !matches!(kind, Some("hook_additional_context" | "hook_success")) || !matches!(a["hookEvent"].as_str(), Some("SessionStart" | "UserPromptSubmit")) {
                return Vec::new();
            }
            let strings: Vec<&str> = match &a["content"] {
                Value::String(s) => vec![s.as_str()],
                c => c.as_array().into_iter().flatten().filter_map(Value::as_str).collect(),
            };
            // plain-text output only: a JSON answer counts through `hook_additional_context` alone (spec 1)
            let json_object = |s: &&str| serde_json::from_str::<Value>(s).is_ok_and(|v| v.is_object());
            strings.into_iter().filter(|s| kind == Some("hook_additional_context") || !json_object(s)).collect()
        }
        Host::Codex => {
            let p = &v["payload"];
            if v["type"] != "response_item" || p["type"] != "message" || p["role"] != "developer" {
                return Vec::new();
            }
            let meta = &p["internal_chat_message_metadata_passthrough"]["content_item_metadata"];
            let items = p["content"].as_array().into_iter().flatten().enumerate();
            items.filter(|(i, _)| meta[*i]["provenance"]["hook"] == true).filter_map(|(_, c)| c["text"].as_str()).collect()
        }
    }
}

/// One transcript line is a host record holding both tags of `nonce` in one string.
pub fn line_delivers(host: Host, line: &str, nonce: &str) -> bool {
    if !line.contains(nonce) {
        return false;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else { return false };
    let (open, close) = (format!("<membaton-data nonce={nonce}>"), format!("</membaton-data nonce={nonce}>"));
    record_strings(host, &v).iter().any(|s| s.contains(&open) && s.contains(&close))
}

/// Reads `path` from `offset` (from 0 when the file is shorter) to its end, at most 64 MiB.
pub fn found(host: Host, path: &Path, offset: u64, nonce: &str) -> std::io::Result<bool> {
    let mut f = std::fs::File::open(path)?;
    let start = if f.metadata()?.len() < offset { 0 } else { offset };
    f.seek(SeekFrom::Start(start))?;
    use std::io::BufRead;
    let mut r = std::io::BufReader::new(f.take(READ_MAX));
    let mut line = Vec::new();
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            return Ok(false);
        }
        if line_delivers(host, &String::from_utf8_lossy(&line), nonce) {
            return Ok(true);
        }
    }
}

// ---- the check (section 3) ----

/// Checks the `pending` rows matching `cond`: the rows are read with the connection, the files without it.
fn check(core: &Core, cond: &str, args: &[&dyn ToSql]) -> rusqlite::Result<()> {
    type Due = (String, String, String, i64, Option<String>, i64);
    let rows: Vec<Due> = {
        let conn = core.conn();
        let mut st = conn.prepare(&format!(
            "SELECT host, session_id, nonce, attempt, transcript_path, from_offset FROM delivery WHERE state='pending' AND {cond}"
        ))?;
        st.query_map(args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<Result<_, _>>()?
    };
    if rows.is_empty() {
        return Ok(());
    }
    let states: Vec<&str> = rows
        .iter()
        .map(|(h, _, nonce, attempt, path, offset)| match path {
            None => "unverifiable",
            Some(p) => match found(Host::parse(h).unwrap_or(Host::Claude), Path::new(p), (*offset).max(0) as u64, nonce) {
                // a missing or unreadable file: doctor counts these apart (a path is stored)
                Err(_) => "unverifiable",
                Ok(true) => "delivered",
                Ok(false) if *attempt >= 2 => "lost",
                Ok(false) => "missed",
            },
        })
        .collect();
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for ((h, sid, nonce, ..), state) in rows.iter().zip(states) {
        tx.execute(
            "UPDATE delivery SET state=?4 WHERE host=?1 AND session_id=?2 AND nonce=?3 AND state='pending'",
            params![h, sid, nonce, state],
        )?;
    }
    tx.commit()
}

/// After a Stop or stand-in Stop at `stop_ms` (and `AFTER_STOP`): the session's due rows served before it.
pub fn check_session(core: &Core, host: Host, session_id: &str, stop_ms: i64) -> rusqlite::Result<()> {
    check(core, "host=?1 AND session_id=?2 AND due_ms IS NOT NULL AND served_ms <= ?3", &[&host.as_str(), &session_id, &stop_ms])
}

/// The scheduler's part at wall clock `w`: start rows never due within 24 hours become `unchecked`, and rows
/// due at least 60 seconds ago are checked.
pub fn scheduler(core: &Core, w: i64) -> rusqlite::Result<()> {
    core.conn().execute(
        "UPDATE delivery SET state='unchecked' WHERE state='pending' AND due_ms IS NULL AND served_ms <= ?1",
        [w - UNCHECKED_AFTER],
    )?;
    check(core, "due_ms <= ?1", &[&(w - SCHEDULER_LAG)])
}
