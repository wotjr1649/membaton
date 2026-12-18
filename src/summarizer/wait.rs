//! Wait notices (0018 spec 7): what a running session is told, in the user-only `systemMessage`, while its summaries wait.
//!
//! The state sits in the session row (schema 7): the current episode (`wait_id` from `meta.next_seq`, its reason and start
//! daily window), the window last issued to the host and the last acknowledged id and window (the window identities of
//! [`crate::localtime`], which continue the earlier UTC day numbers). A notice is issued only when the
//! answer has room for it, and only the hook's ack after it wrote its output (the `lost`/`shown` path, receipts
//! `wait1:<id>:<window>`) stops the resending. Nothing here reads or prints transcript text, provider output or a credential.
//! An episode ends when its wait does: at the next hook, at the scheduler's sweep and when a run moves the position.

use super::{cap_hit, first_available, meta_i64};
use crate::core::Core;
use crate::db;
use crate::localtime::{self, Zone};
use crate::policy;
use crate::scope::{Host, Session};
use crate::settings::{Cap, SummarizerSettings};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::Path;

/// The receipt namespace in the ledger's `lost`/`shown` list; split out before the ledger sees an ack.
const PREFIX: &str = "wait1:";

/// The session row's fields that clear an episode (also used by a run that moves the position).
pub const END: &str = "wait_id=NULL, wait_reason=NULL, wait_day=NULL, wait_issued_day=NULL";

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
    issued: Option<i64>,
    ack_id: Option<i64>,
    ack_day: Option<i64>,
    /// Length and parser at the block and the source path of a blocked session (spec 5), judged only when its retry is ahead.
    block: Option<(i64, i64, String)>,
}

const COLS: &str = "pending_ms IS NOT NULL OR hold_reason IS NOT NULL OR fault_end_offset IS NOT NULL OR summary_more <> 0 OR retry_ms IS NOT NULL,
        hold_reason, retry_ms, retry_reason, wait_id, wait_reason, wait_issued_day, wait_ack_id, wait_ack_day,
        block_len, block_parser, transcript_path";

fn row_of(r: &rusqlite::Row, at: usize) -> rusqlite::Result<Row> {
    Ok(Row {
        work: r.get(at)?,
        hold: r.get(at + 1)?,
        retry: r.get::<_, Option<i64>>(at + 2)?.zip(r.get(at + 3)?),
        id: r.get(at + 4)?,
        reason: r.get(at + 5)?,
        issued: r.get(at + 6)?,
        ack_id: r.get(at + 7)?,
        ack_day: r.get(at + 8)?,
        block: match (r.get::<_, Option<i64>>(at + 9)?, r.get::<_, Option<i64>>(at + 10)?, r.get::<_, Option<String>>(at + 11)?) {
            (Some(len), Some(parser), Some(path)) => Some((len, parser, path)),
            _ => None,
        },
    })
}

/// Which of the host's global session-start notices a wait notice already says, so a start leaves out only those.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Covers {
    /// The settings file or backend list cannot be used.
    pub list: bool,
    /// The daily limit (a pause, an invalid value or a reached cap).
    pub daily: bool,
    /// Every listed backend's stop and usage limit.
    pub backends: bool,
}

/// One wait: its reason (the episode's identity), whether it repeats on each UTC day, what it covers of the global notices, and
/// the notice.
#[derive(Clone)]
struct Why {
    reason: String,
    daily: bool,
    covers: Covers,
    text: String,
    /// Keeps an open episode of this reason and tells nothing (a blocked session that is eligible again, spec 5).
    silent: bool,
}

/// The machine-wide gates, read once however many sessions are judged against them.
struct Machine {
    zone: Zone,
    /// The daily accounting window (U123) this judgment is made in.
    day: localtime::Window,
    /// An explicit empty backend list: the opt-out, nothing waits.
    off: bool,
    /// The settings cannot be used (malformed file, invalid backend list), or the daily limit is invalid, 0 or reached.
    settings: Option<Why>,
    daily: Option<Why>,
    /// Every listed backend is stopped or at its usage limit.
    backend: Option<Why>,
}

const DAILY: Covers = Covers { list: false, daily: true, backends: false };

fn global(reason: &str, daily: bool, covers: Covers, text: String) -> Why {
    Why { reason: reason.into(), daily, covers, text, silent: false }
}

impl Machine {
    fn read(conn: &Connection, s: &SummarizerSettings, zone: &Zone, w: i64, write: bool) -> rusqlite::Result<Machine> {
        let day = localtime::window(conn, zone, w, write)?;
        let mut m = Machine { zone: zone.clone(), day, off: false, settings: None, daily: None, backend: None };
        let list = match &s.backends {
            Err(_) => {
                m.settings = Some(global("setting", false, Covers { list: true, ..Covers::default() }, "MemBaton's automatic summaries are stopped: `~/.membaton/settings.json` cannot be read or has an invalid `summarizer.backends` or `summarizer.daily_calls`. Pending work is kept and resumes once it is fixed.".into()));
                return Ok(m);
            }
            Ok(l) if l.is_empty() => {
                m.off = true;
                return Ok(m);
            }
            Ok(l) => l,
        };
        m.daily = match s.daily_calls {
            Cap::Invalid => Some(global("setting", false, DAILY, "MemBaton's automatic summaries are stopped: `summarizer.daily_calls` in `~/.membaton/settings.json` is invalid. Pending work is kept and resumes once the value is fixed.".into())),
            Cap::Limit(0) => Some(global("pause", true, DAILY, "MemBaton's automatic summaries are paused (`summarizer.daily_calls` is 0). Pending work is kept and resumes when the setting is raised or removed.".into())),
            // a clock set back before the window's start (or a record that cannot be matched) says so and reads no usage. It keeps the
            // reason "daily", so a limit already told and acknowledged in this window is not told again after the clock catches up
            Cap::Limit(_) if m.day.broken || m.day.outside => Some(global("daily", true, DAILY, format!("MemBaton's automatic summaries wait because {} Pending work is kept.", super::pause_detail(zone, &m.day, w)))),
            Cap::Limit(n) if cap_hit(s.daily_calls, &m.day, m.day.calls(conn)?) => {
                Some(global("daily", true, DAILY, format!("MemBaton reached its daily limit of {n} calls, so this session's pending summaries wait until {}. Change `summarizer.daily_calls` in `~/.membaton/settings.json`.", zone.at(m.day.end))))
            }
            _ => None,
        };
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
            m.backend = Some(global(&format!("backend:{}", causes.join(",")), false, Covers { backends: true, ..Covers::default() }, format!("No summarizer backend is available, so this session's pending summaries wait: {}. {then}", parts.join("; "))));
        }
        Ok(m)
    }
}

/// What one session waits for, judged against the machine's gates without another read: the same answer for the notice and for
/// the sweep. Precedence: the settings, a hold of its own input, the daily gate, its stored retry, the backends.
fn judge(row: &Row, m: &Machine, w: i64) -> Option<Why> {
    if m.off || !row.work {
        return None;
    }
    if let Some(s) = &m.settings {
        return Some(s.clone());
    }
    if let Some(h) = &row.hold {
        let own = |reason: &str, text: &str| Why { reason: reason.into(), daily: false, covers: Covers::default(), text: text.into(), silent: false };
        return Some(if h == "policy" {
            own("hold_policy", "MemBaton holds this session's summary input because a memory write from it was refused (a forgotten item or a conflicting event). It is summarized again only after that item is restored or the source record changes. Other sessions go on.")
        } else {
            own("hold_input", "MemBaton cannot summarize one part of this session: the backend refused it as input. It is held until that part of the transcript changes or the model or backend in `~/.membaton/settings.json` changes. Other sessions go on.")
        });
    }
    if let Some(d) = &m.daily {
        return Some(d.clone());
    }
    if let Some((until, reason)) = row.retry.as_ref().filter(|(u, _)| *u > w) {
        // eligible again: the retry is no cause (a later cause, the backends, is judged instead); the stored reason only keeps an
        // open episode, as a recheck without progress does not end it
        if row.block.as_ref().is_some_and(|(len, parser, path)| super::eligible_again(Path::new(path), *len, *parser)) {
            return m.backend.clone().or_else(|| Some(Why { reason: reason.clone(), daily: false, covers: Covers::default(), text: String::new(), silent: true }));
        }
        let what = match reason.as_str() {
            "transient" => "a temporary backend failure",
            "hourly" => "this session's hourly call limit (`summarizer.session_calls_per_hour`)",
            "circuit" => "repeated backend failures",
            "source_gone" | "source_missing" => "its transcript source being missing",
            "format_unknown" => "transcript records MemBaton does not recognize",
            "cap_invalid" => "an invalid storage limit in `~/.membaton/settings.json`",
            _ => "a temporary wait",
        };
        return Some(Why { reason: reason.clone(), daily: false, covers: Covers::default(), text: format!("MemBaton's summary of this session is delayed by {what}. Pending work is kept; the next attempt is after {}.", m.zone.at(*until)), silent: false });
    }
    m.backend.clone()
}

/// Whether the notice is still owed to the host: a new episode, one not yet acknowledged, or a daily one in a new daily window.
fn owed(row: &Row, f: &Why, day: i64) -> bool {
    let same = row.id.is_some() && row.reason.as_deref() == Some(f.reason.as_str());
    !same || row.ack_id != row.id || f.daily && row.ack_day.is_none_or(|d| d < day)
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
    let judged = if row.work { judge(&row, &Machine::read(&conn, &s, zone, w, false)?, w) } else { None };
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
    // a session with nothing to wait for reads no gate at all
    let machine = if row.work { Some(Machine::read(&tx, &s, zone, w, true)?) } else { None };
    let judged = machine.as_ref().and_then(|m| judge(&row, m, w));
    let (Some(f), Some(machine)) = (judged, machine) else {
        if row.id.is_some() {
            tx.execute(&format!("UPDATE session SET {END} WHERE host=?1 AND session_id=?2"), params![host, sid])?;
        }
        tx.commit()?;
        return Ok(None);
    };
    if f.silent {
        // no episode starts for it, and one of another reason ends
        if row.id.is_some() && row.reason.as_deref() != Some(f.reason.as_str()) {
            tx.execute(&format!("UPDATE session SET {END} WHERE host=?1 AND session_id=?2"), params![host, sid])?;
        }
        tx.commit()?;
        return Ok(None);
    }
    let day = machine.day.id;
    let id = match row.id {
        Some(id) if row.reason.as_deref() == Some(f.reason.as_str()) => id,
        _ => {
            let id = policy::next_seq(&tx)?;
            tx.execute(
                "UPDATE session SET wait_id=?3, wait_reason=?4, wait_day=?5, wait_issued_day=NULL WHERE host=?1 AND session_id=?2",
                params![host, sid, id, f.reason, day],
            )?;
            id
        }
    };
    if !owed(&row, &f, day) || !fits(&f.text) {
        tx.commit()?;
        return Ok(None);
    }
    // a receipt's day never goes back (a clock set back keeps the day last issued)
    let receipt = day.max(row.issued.filter(|_| row.id == Some(id)).unwrap_or(day));
    tx.execute("UPDATE session SET wait_issued_day=?3 WHERE host=?1 AND session_id=?2", params![host, sid, receipt])?;
    tx.commit()?;
    Ok(Some(Wait { text: f.text, token: format!("{PREFIX}{id}:{receipt}") }))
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
    let m = Machine::read(&conn, &s, zone, w, false)?;
    let ended: Vec<_> = held.iter().filter(|(_, _, r)| judge(r, &m, w).map(|f| f.reason) != r.reason).collect();
    if ended.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (h, sid, r) in ended {
        tx.execute(&format!("UPDATE session SET {END} WHERE host=?1 AND session_id=?2 AND wait_id=?3"), params![h, sid, r.id])?;
    }
    tx.commit()
}

/// An ack's `shown` list: applies each wait receipt that matches the id and day issued to this host and session (a stale,
/// duplicate or malformed one changes nothing, and the acknowledged day only grows), and returns the other entries for the ledger.
pub fn acknowledge(conn: &Connection, host: Host, session_id: &str, shown: &[String]) -> rusqlite::Result<Vec<String>> {
    let mut rest = Vec::new();
    for t in shown {
        let Some(body) = t.strip_prefix(PREFIX) else {
            rest.push(t.clone());
            continue;
        };
        let parsed = body.split_once(':').and_then(|(a, b)| Some((a.parse::<i64>().ok()?, b.parse::<i64>().ok()?))).filter(|(id, day)| format!("{id}:{day}") == body);
        if let Some((id, day)) = parsed {
            conn.execute(
                "UPDATE session SET wait_ack_id=?3, wait_ack_day=?4
                 WHERE host=?1 AND session_id=?2 AND wait_id=?3 AND wait_issued_day=?4 AND (wait_ack_id IS NOT ?3 OR wait_ack_day IS NULL OR wait_ack_day < ?4)",
                params![host.as_str(), session_id, id, day],
            )?;
        }
    }
    Ok(rest)
}
