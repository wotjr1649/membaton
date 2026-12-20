//! Wait notices (0018 spec 7): what a running session is told, in the user-only `systemMessage`, while its summaries wait.
//!
//! The state sits in the session row (schema 7): the current episode (`wait_id` from `meta.next_seq` and its reason) and the last
//! acknowledged id. A notice is issued only when the answer has room for it, and only the hook's ack after it wrote its output (the
//! `lost`/`shown` path, receipts `wait1:<id>`) stops the resending; a wait is not repeated on a later day (0023 section 4). Nothing here reads or prints transcript text, provider output or a credential.
//! An episode ends when its wait does: at the next hook, at the scheduler's sweep and when a run moves the position.

use super::{first_available, meta_i64};
use crate::core::Core;
use crate::db;
use crate::localtime::Zone;
use crate::policy;
use crate::scope::{Host, Session};
use crate::settings::SummarizerSettings;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// The receipt namespace in the ledger's `lost`/`shown` list; split out before the ledger sees an ack.
const PREFIX: &str = "wait1:";

/// The session row's fields that clear an episode (also used by a run that moves the position).
pub const END: &str = "wait_id=NULL, wait_reason=NULL";

/// A notice to show and the receipt the hook acknowledges after writing it.
pub struct Wait {
    pub text: String,
    pub token: String,
}

/// What the session row says about its wait.
struct Row {
    work: bool,
    hold: Option<String>,
    retry: Option<(i64, String)>,
    id: Option<i64>,
    reason: Option<String>,
    ack_id: Option<i64>,
}

const COLS: &str = "pending_ms IS NOT NULL OR coalesce(hold_reason = 'policy', 0) OR retry_ms IS NOT NULL,
        hold_reason, retry_ms, retry_reason, wait_id, wait_reason, wait_ack_id";

fn row_of(r: &rusqlite::Row, at: usize) -> rusqlite::Result<Row> {
    Ok(Row {
        work: r.get(at)?,
        hold: r.get(at + 1)?,
        retry: r.get::<_, Option<i64>>(at + 2)?.zip(r.get(at + 3)?),
        id: r.get(at + 4)?,
        reason: r.get(at + 5)?,
        ack_id: r.get(at + 6)?,
    })
}

/// Which of the host's global session-start notices a wait notice already says, so a start leaves out only those.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Covers {
    /// The settings file or backend list cannot be used, or a leftover `summarizer.daily_calls` stops the calls.
    pub list: bool,
    /// Every listed backend's stop and usage limit.
    pub backends: bool,
}

/// One wait: its reason (the episode's identity), what it covers of the global notices, and the notice.
#[derive(Clone)]
struct Why {
    reason: String,
    covers: Covers,
    text: String,
}

/// What a leftover `summarizer.daily_calls` of 0 or an invalid value tells (the start notice, the wait notice and the doctor error say the same).
pub const LEFTOVER_TEXT: &str = "MemBaton's automatic summaries are stopped because the removed setting `summarizer.daily_calls` is still 0 or invalid in `~/.membaton/settings.json`. Pending work is kept. Delete `summarizer.daily_calls` to resume, or set `summarizer.backends` to an empty list to pause on purpose.";

/// The machine-wide gates, read once however many sessions are judged against them.
struct Machine {
    zone: Zone,
    /// An explicit empty backend list: the pause, nothing waits and nothing is told.
    off: bool,
    /// The settings cannot be used (malformed file, invalid backend list), or a leftover `summarizer.daily_calls` stops the calls.
    settings: Option<Why>,
    /// Every listed backend is stopped or at its usage limit.
    backend: Option<Why>,
}

fn global(reason: &str, covers: Covers, text: String) -> Why {
    Why { reason: reason.into(), covers, text }
}

/// The reasons 0023 removed: an episode of one ends even while the list is empty.
fn removed(reason: Option<&str>) -> bool {
    matches!(reason, Some("daily" | "hourly" | "pause"))
}

impl Machine {
    fn read(conn: &Connection, s: &SummarizerSettings, zone: &Zone, w: i64) -> rusqlite::Result<Machine> {
        let mut m = Machine { zone: zone.clone(), off: false, settings: None, backend: None };
        let list = match &s.backends {
            Err(_) => {
                m.settings = Some(global("setting", Covers { list: true, ..Covers::default() }, "MemBaton's automatic summaries are stopped: `~/.membaton/settings.json` cannot be read or has an invalid `summarizer.backends`. Pending work is kept and resumes once it is fixed.".into()));
                return Ok(m);
            }
            Ok(l) if l.is_empty() => {
                m.off = true;
                return Ok(m);
            }
            Ok(l) => l,
        };
        if s.leftover_daily_stop {
            m.settings = Some(global("setting", Covers { list: true, ..Covers::default() }, LEFTOVER_TEXT.into()));
            return Ok(m);
        }
        if first_available(conn, list, w)?.is_none() {
            // a stop and a usage pause are independent states of one backend (a failed explicit test stores a stop and leaves the
            // pause), so each is named; the set of causes is the reason, so a new cause is a new episode
            let (mut parts, mut causes, mut stopped) = (Vec::new(), Vec::new(), false);
            for b in list {
                if let Some(cause) = db::meta_get(conn, &format!("summary_stop_cause_{b}"))? {
                    stopped = true;
                    parts.push(format!("{b} is stopped: {cause}"));
                    causes.push(format!("{b}+stop"));
                }
                if let Some(until) = meta_i64(conn, &format!("summary_limit_until_{b}"))?.filter(|&u| u > w) {
                    parts.push(format!("{b} reached its usage limit and is used again after {}", zone.at(until)));
                    causes.push(format!("{b}+limit"));
                }
            }
            let then = if stopped { "Fix the cause in `~/.membaton/settings.json` or the host login; a successful summarizer test resumes them." } else { "They resume by themselves after the reset." };
            m.backend = Some(global(&format!("backend:{}", causes.join(",")), Covers { backends: true, ..Covers::default() }, format!("No summarizer backend is available, so this session's pending summaries wait: {}. {then}", parts.join("; "))));
        }
        Ok(m)
    }
}

/// What one session waits for, judged against the machine's gates without another read: the same answer for the notice and for
/// the sweep. Precedence (delivery.md, summary wait notices): the settings, a policy hold, a retry still ahead, the backends.
fn judge(row: &Row, m: &Machine, w: i64) -> Option<Why> {
    if m.off || !row.work {
        return None;
    }
    if let Some(s) = &m.settings {
        return Some(s.clone());
    }
    if row.hold.as_deref() == Some("policy") {
        let text = "MemBaton holds this session's summary of the turns whose memory write was refused (a forgotten item or a conflicting event). Restoring that event or removing those turns ends the hold. Other sessions go on.";
        return Some(Why { reason: "hold_policy".into(), covers: Covers::default(), text: text.into() });
    }
    // a retry reason 0023 removed (a future `hourly` of an older version) is no wait: it opens no episode and the flagged session keeps the retry itself
    if let Some((until, reason)) = row.retry.as_ref().filter(|(u, r)| *u > w && !removed(Some(r))) {
        let what = match reason.as_str() {
            "transient" => "a temporary backend failure",
            "circuit" => "repeated backend failures",
            "source_gone" => "a checkpoint it builds on being removed",
            "cap_invalid" => "an invalid storage limit in `~/.membaton/settings.json`",
            _ => "a temporary wait",
        };
        return Some(Why { reason: reason.clone(), covers: Covers::default(), text: format!("MemBaton's summary of this session is delayed by {what}. Pending work is kept; the next attempt is after {}.", m.zone.at(*until)) });
    }
    m.backend.clone()
}

/// Whether the notice is still owed to the host: a new episode, or one not yet acknowledged.
fn owed(row: &Row, f: &Why) -> bool {
    let same = row.id.is_some() && row.reason.as_deref() == Some(f.reason.as_str());
    !same || row.ack_id != row.id
}

/// What this session's own wait notice says of the host's global notices (nothing when it waits for nothing or for a cause of
/// its own), read without writing: a start leaves out exactly these before it combines the notices. A wait already acknowledged
/// still covers them, so the same session is never shown a cause again; a new cause is a new reason (an episode), told anew.
pub fn covers(core: &Core, ses: &Session, zone: &Zone, w: i64) -> rusqlite::Result<Covers> {
    let s = core.summarizer.settings();
    let conn = core.conn();
    let Some(row) = conn.query_row(&format!("SELECT {COLS} FROM session WHERE host=?1 AND session_id=?2"), params![ses.host.as_str(), ses.session_id], |r| row_of(r, 0)).optional()? else {
        return Ok(Covers::default());
    };
    let judged = if row.work { judge(&row, &Machine::read(&conn, &s, zone, w)?, w) } else { None };
    Ok(judged.map_or_else(Covers::default, |f| f.covers))
}

/// The notice this session is owed at a session start or prompt, if any, with its receipt. Keeps the session's episode: a new
/// reason starts one, no wait ends it. `fits` says whether the whole answer still fits with the text, so an omitted notice is
/// never issued (and never counts as delivered).
pub fn issue(core: &Core, ses: &Session, zone: &Zone, w: i64, fits: &dyn Fn(&str) -> bool) -> rusqlite::Result<Option<Wait>> {
    let s = core.summarizer.settings();
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (host, sid) = (ses.host.as_str(), ses.session_id.as_str());
    let Some(row) = tx.query_row(&format!("SELECT {COLS} FROM session WHERE host=?1 AND session_id=?2"), params![host, sid], |r| row_of(r, 0)).optional()? else {
        return Ok(None);
    };
    // under a pause nothing is told and the episodes of held work are kept; one of a reason 0023 removed, or of work that is gone, ends
    if s.backends.as_ref().is_ok_and(|l| l.is_empty()) {
        if removed(row.reason.as_deref()) || !row.work {
            tx.execute(&format!("UPDATE session SET {END} WHERE host=?1 AND session_id=?2"), params![host, sid])?;
        }
        tx.commit()?;
        return Ok(None);
    }
    // a session with nothing to wait for reads no gate at all
    let machine = if row.work { Some(Machine::read(&tx, &s, zone, w)?) } else { None };
    let judged = machine.as_ref().and_then(|m| judge(&row, m, w));
    let Some(f) = judged else {
        if row.id.is_some() {
            tx.execute(&format!("UPDATE session SET {END} WHERE host=?1 AND session_id=?2"), params![host, sid])?;
        }
        tx.commit()?;
        return Ok(None);
    };
    let id = match row.id {
        Some(id) if row.reason.as_deref() == Some(f.reason.as_str()) => id,
        _ => {
            let id = policy::next_seq(&tx)?;
            tx.execute("UPDATE session SET wait_id=?3, wait_reason=?4 WHERE host=?1 AND session_id=?2", params![host, sid, id, f.reason])?;
            id
        }
    };
    if !owed(&row, &f) || !fits(&f.text) {
        tx.commit()?;
        return Ok(None);
    }
    tx.commit()?;
    Ok(Some(Wait { text: f.text, token: format!("{PREFIX}{id}") }))
}

/// Ends the episode of every session whose wait is over or whose reason changed, so a later wait is a new one even when no hook
/// came between them. One read of the sessions that hold an episode, the machine's gates read once and judged in memory, and
/// a write only for the episodes that end (each ends once, so a pass with nothing to end writes nothing).
pub fn sweep(core: &Core, zone: &Zone, w: i64) -> rusqlite::Result<()> {
    let s = core.summarizer.settings();
    let mut conn = core.conn();
    let held = conn
        .prepare(&format!("SELECT host, session_id, {COLS} FROM session WHERE wait_id IS NOT NULL"))?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, row_of(r, 2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    if held.is_empty() {
        return Ok(());
    }
    let m = Machine::read(&conn, &s, zone, w)?;
    // under a pause the episodes of held work are kept; those of a reason 0023 removed or of work that is gone end
    let ended: Vec<_> = held.iter().filter(|(_, _, r)| if m.off { removed(r.reason.as_deref()) || !r.work } else { judge(r, &m, w).map(|f| f.reason) != r.reason }).collect();
    if ended.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (h, sid, r) in ended {
        tx.execute(&format!("UPDATE session SET {END} WHERE host=?1 AND session_id=?2 AND wait_id=?3"), params![h, sid, r.id])?;
    }
    tx.commit()
}

/// An ack's `shown` list: applies each wait receipt `wait1:<id>` that matches this session's episode (a stale, duplicate or malformed one, and
/// a receipt of the earlier form with a day, changes nothing; all are consumed), and returns the other entries for the ledger.
pub fn acknowledge(conn: &Connection, host: Host, session_id: &str, shown: &[String]) -> rusqlite::Result<Vec<String>> {
    let mut rest = Vec::new();
    for t in shown {
        let Some(body) = t.strip_prefix(PREFIX) else {
            rest.push(t.clone());
            continue;
        };
        if let Some(id) = body.parse::<i64>().ok().filter(|id| id.to_string() == body) {
            conn.execute(
                "UPDATE session SET wait_ack_id=?3 WHERE host=?1 AND session_id=?2 AND wait_id=?3 AND wait_ack_id IS NOT ?3",
                params![host.as_str(), session_id, id],
            )?;
        }
    }
    Ok(rest)
}
