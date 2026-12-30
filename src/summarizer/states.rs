//! What holds a listed backend back and where the next summary goes (docs/specs/summarizer-backends.md, States of a backend): the one reading of the
//! stop, the usage limit and the circuit in `meta`, the one route over the list, and `membaton summarizer status`, which shows both.

use super::api::Api;
use super::{NO_BACKEND, breaker, codex, files_changed, meta_i64, wait};
use crate::db;
use crate::inject;
use crate::localtime::Zone;
use crate::policy::DAY;
use crate::settings::{self, SummarizerSettings};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::Path;

/// What holds one backend back at a time; a limit or circuit whose time is not ahead is no hold.
#[derive(Debug, Clone, Default)]
pub struct Holds {
    /// The cause of a stop.
    pub stop: Option<String>,
    /// The end of a usage limit.
    pub limit: Option<i64>,
    /// The limit is the hold at this percentage of a plan's quota, so that the rest is left to the user's own work, not one that was reached.
    pub reserve: Option<u32>,
    /// The end of an open circuit.
    pub rest: Option<i64>,
}

impl Holds {
    /// The next summary goes to the next backend.
    pub fn passed_over(&self) -> bool {
        self.stop.is_some() || self.limit.is_some() || self.rest.is_some()
    }
}

/// The percentage that the mark of a hold names. Before the share could be set the mark was `1` and the share 85.
fn marked(conn: &Connection, b: &str) -> rusqlite::Result<Option<u32>> {
    Ok(db::meta_get(conn, &format!("summary_limit_reserve_{b}"))?.map(|v| v.parse().ok().filter(|&n| n > 1).unwrap_or(85)))
}

/// Whether `b` is held at another share than the one that is set: no hold any more, and the daemon's next look removes it.
pub fn outdated(conn: &Connection, b: &str, share: u32) -> rusqlite::Result<bool> {
    Ok(marked(conn, b)?.is_some_and(|n| n != share))
}

/// The holds of backend `b` at `w` as they are stored, with the `share` that is set.
pub fn holds(conn: &Connection, b: &str, share: u32, w: i64) -> rusqlite::Result<Holds> {
    let reserve = marked(conn, b)?;
    let ended = reserve.is_some_and(|n| n != share);
    Ok(Holds {
        stop: db::meta_get(conn, &format!("summary_stop_cause_{b}"))?,
        limit: meta_i64(conn, &format!("summary_limit_until_{b}"))?.filter(|&u| u > w && !ended),
        reserve: reserve.filter(|_| !ended),
        rest: breaker(conn, b)?.map(|c| c.until).filter(|&u| u > w),
    })
}

/// When a stop for a credit or spend limit, recorded at `since`, is tried again without a changed file or a test; None for any other cause. The
/// vendors' limits turn with the month: the first 00:00 UTC on a 1st later than the record, or on a 2nd, which gives a refused try of the 1st one
/// more, since OpenAI does not name the hour. A record ahead of the clock is no reason to wait.
pub fn tried_again(cause: &str, since: i64, w: i64) -> Option<i64> {
    if ![Api::Anthropic.spend(), Api::OpenAi.spend(), codex::SPEND].contains(&cause) {
        return None;
    }
    if since > w {
        return Some(w);
    }
    let day = since.div_euclid(DAY);
    (day + 1..=day + 31).map(|d| d * DAY).find(|&t| matches!(&inject::ymd(t)[8..], "01" | "02"))
}

/// Whether the daemon's next look lifts this stop: a changed file, or its time has come.
pub fn lifted(home: &Path, cause: Option<&str>, since: i64, w: i64) -> bool {
    files_changed(home, since) || cause.and_then(|c| tried_again(c, since, w)).is_some_and(|t| t <= w)
}

/// Where the next summary goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route<'a> {
    To(&'a str),
    /// It waits for this backend until that time.
    Wait(&'a str, i64),
    /// Every listed backend is held, and none of them only rests.
    Closed,
}

impl<'a> Route<'a> {
    pub fn backend(self) -> Option<&'a str> {
        match self {
            Route::To(b) | Route::Wait(b, _) => Some(b),
            Route::Closed => None,
        }
    }
}

/// The route over the list, from the holds as they are stored.
pub fn route<'a>(conn: &Connection, list: &'a [String], share: u32, w: i64) -> rusqlite::Result<Route<'a>> {
    over(list.iter().map(|b| holds(conn, b, share, w).map(|h| (b.as_str(), h))))
}

/// The first backend without a hold; else, when one of them only rests, the one that is due first of those that are not stopped.
fn over<'a>(held: impl IntoIterator<Item = rusqlite::Result<(&'a str, Holds)>>) -> rusqlite::Result<Route<'a>> {
    let (mut due, mut rests) = (None::<(&str, i64)>, false);
    for x in held {
        let (b, h) = x?;
        if !h.passed_over() {
            return Ok(Route::To(b));
        }
        if h.stop.is_none()
            && let Some(at) = h.limit.max(h.rest)
        {
            rests |= h.limit.is_none();
            if due.is_none_or(|(_, first)| at < first) {
                due = Some((b, at));
            }
        }
    }
    Ok(due.filter(|_| rests).map_or(Route::Closed, |(b, at)| Route::Wait(b, at)))
}

/// A backend with its model and effort, as the user is told them.
pub fn named(s: &SummarizerSettings, b: &str) -> String {
    let or = |v: &str, what: &str| if v.is_empty() { format!("no valid {what}") } else { v.to_string() };
    format!("{b} ({}, {})", or(s.model(b), "model"), or(s.effort(b), "effort"))
}

/// `membaton summarizer status`: reads the settings, the time of `.env` and the database, and changes nothing.
pub fn report(home: &Path, zone: &Zone, now: i64) -> Result<String, String> {
    let s = settings::load_from_env(home).settings.summarizer;
    let path = home.join("membaton.db");
    let unread = |e: rusqlite::Error| format!("the database cannot be read: {e}");
    let conn = if path.is_file() { Some(Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(unread)?) } else { None };
    let mut lines = Vec::new();
    // the holds as the daemon's next look finds them: a stop that it lifts is gone
    let mut next = Vec::new();
    for (i, b) in s.list().iter().enumerate() {
        let (h, since, last) = match &conn {
            None => (Holds::default(), None, None),
            Some(c) => {
                let since = meta_i64(c, &format!("summary_stop_ms_{b}")).map_err(unread)?;
                (holds(c, b, s.quota_hold_percent, now).map_err(unread)?, since, last_call(c, b, now).map_err(unread)?)
            }
        };
        let lifted = since.is_some_and(|t| lifted(home, h.stop.as_deref(), t, now));
        let again = h.stop.as_deref().zip(since).and_then(|(c, t)| tried_again(c, t, now));
        next.push(Ok((b.as_str(), Holds { stop: h.stop.clone().filter(|_| !lifted), ..h })));
        let mut held = Vec::new();
        match &h.stop {
            Some(cause) if lifted => held.push(format!("stopped, tried again at the next look: {cause}")),
            Some(cause) => held.push(format!("stopped: {cause}{}", again.map_or_else(String::new, |t| format!("; tried again after {}", zone.at(t))))),
            None => {}
        }
        let at = h.reserve.map_or_else(|| "at its usage limit".to_string(), |n| format!("holding at {n} percent of its quota"));
        held.extend(h.limit.map(|u| format!("{at} until {}", zone.at(u))));
        held.extend(h.rest.map(|u| format!("resting until {}, after repeated failures", zone.at(u))));
        let state = if held.is_empty() { "ready".to_string() } else { held.join("; also ") };
        let test = if h.stop.is_some() && !lifted { format!(" Run `membaton summarizer test --backend {b}` once it is fixed.") } else { String::new() };
        let last = last.map_or_else(|| "No summary call in the last 30 days.".to_string(), |(at, model)| format!("Last summary call {}{}.", zone.at(at), model.map_or_else(String::new, |m| format!(" with {m}"))));
        lines.push(format!("{}. {}: {state}.{test} {last}", i + 1, named(&s, b)));
    }
    let head = match &s.backends {
        Err(reason) => format!("MemBaton's summarizer is stopped: {reason}."),
        Ok(l) if l.is_empty() => NO_BACKEND.to_string(),
        Ok(_) if s.leftover_daily_stop => wait::LEFTOVER_TEXT.to_string(),
        Ok(_) => match over(next).map_err(unread)? {
            Route::To(b) => format!("The next summary goes to {}.", named(&s, b)),
            Route::Wait(b, u) => format!("The next summary waits for {} until {}.", named(&s, b), zone.at(u)),
            Route::Closed => "Summaries wait: no listed backend is available.".to_string(),
        },
    };
    lines.insert(0, head);
    lines.push(match &conn {
        None => "No session has work waiting.".to_string(),
        Some(c) => waiting(c, zone, now).map_err(unread)?,
    });
    Ok(lines.join("\n"))
}

/// The time and model of the last run call that reached `b`, in the days the ledger is kept.
fn last_call(conn: &Connection, b: &str, now: i64) -> rusqlite::Result<Option<(i64, Option<String>)>> {
    conn.query_row(
        "SELECT at_ms, model FROM summary_log WHERE backend=?1 AND latency_ms IS NOT NULL AND at_ms >= ?2 ORDER BY at_ms DESC LIMIT 1",
        rusqlite::params![b, now - 30 * DAY],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

fn waiting(conn: &Connection, zone: &Zone, now: i64) -> rusqlite::Result<String> {
    let (pending, oldest, delayed, next, ..) = crate::doctor::wait_counts(conn, now)?;
    let mut out = match (pending, oldest) {
        (0, _) | (_, None) => "No session has work waiting".to_string(),
        (n, Some(t)) => format!("Waiting: {n} session{}, the oldest for {} min", if n == 1 { "" } else { "s" }, (now - t).max(0) / 60_000),
    };
    let open: i64 = conn.query_row("SELECT count(*) FROM session WHERE pending_ms IS NOT NULL AND turn_open=1", [], |r| r.get(0))?;
    if open > 0 {
        out += &format!("; {open} of them with an open turn");
    }
    if let Some(t) = next {
        out += &format!("; {delayed} delayed, the next retry at {}", zone.at(t));
    }
    Ok(out + ".")
}
