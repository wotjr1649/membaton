//! The turn digest (0022 spec sections 1 and 2): one row per main prompt, built from hook fields, redacted before it is stored, held
//! only until it is summarized. A message typed while a turn runs is a prompt of its own under that turn's identity, so several rows may
//! share one. This file captures and maintains the rows; `digest.rs` reads them as the summarizer's input.
// reading: no text of a prompt or an answer is ever logged, returned in an error or shown by a Debug impl here; the log lines are fixed.

use super::{gone_since, mtime_ms, transcript};
use crate::core::Core;
use crate::{evidence, exclusion};
use crate::hook::HookRequest;
use crate::redact::{self, Opts};
use crate::scope::{Host, Session};
use crate::settings::SummarizerSettings;
use crate::{policy, proc, sanitize};
use rusqlite::{Connection, OptionalExtension, ToSql, TransactionBehavior, params};
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use unicode_normalization::{IsNormalized, UnicodeNormalization, char::canonical_combining_class, is_nfc_quick};

const MINUTE: i64 = 60_000;

/// One field as it is stored: its text (None when nothing is left of it) and the byte ranges of its preserved spans, as JSON. A removed
/// block, a redaction and the cut marker are seams: no span crosses one, and none holds a marker's own text.
#[derive(Default, PartialEq, Eq)]
pub struct Digest {
    pub text: Option<String>,
    pub spans: Option<String>,
}

impl std::fmt::Debug for Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = self.text.as_ref().map(|t| format!("<{} bytes withheld>", t.len()));
        f.debug_struct("Digest").field("text", &text).field("spans", &self.spans).finish()
    }
}

type Spans = Vec<(usize, usize)>;

/// The parts of `spans` inside `[lo, hi)`, moved to start at `to`.
fn clip(spans: &[(usize, usize)], lo: usize, hi: usize, to: usize) -> Spans {
    spans.iter().filter(|&&(a, b)| a.max(lo) < b.min(hi)).map(|&(a, b)| (a.max(lo) - lo + to, b.min(hi) - lo + to)).collect()
}

/// The preserved spans of a text after a redaction: each kept part of the redaction's input (output offset, input offset, length) crossed with
/// the spans of the input, so what a marker replaced belongs to no span.
fn through(spans: &[(usize, usize)], parts: &redact::Kept) -> Spans {
    let mut out = Vec::new();
    for &(o, i, n) in parts {
        let from = spans.partition_point(|s| s.1 <= i);
        for &(a, b) in spans[from..].iter().take_while(|s| s.0 < i + n) {
            let (x, y) = (a.max(i), b.min(i + n));
            if x < y {
                out.push((o + (x - i), o + (y - i)));
            }
        }
    }
    out
}

/// A character that composes with none before it: a text can be split in front of it without the split changing under NFC.
fn stable(c: char) -> bool {
    canonical_combining_class(c) == 0 && is_nfc_quick(std::iter::once(c)) == IsNormalized::Yes
}

/// The pieces joined at `seams` under the NFC of the whole (each piece was normalized alone): what composes across a seam is rewritten, and
/// the rewritten run, between the stable characters around the seam, belongs to no span.
fn compose(text: String, spans: Spans, seams: &[usize]) -> (String, Spans) {
    if text.nfc().eq(text.chars()) {
        return (text, spans);
    }
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &s in seams {
        let a = text[..s].char_indices().rev().find(|&(_, c)| stable(c)).map_or(0, |(i, _)| i);
        let b = text[s..].char_indices().find(|&(_, c)| stable(c)).map_or(text.len(), |(i, _)| s + i);
        if text[a..b].nfc().eq(text[a..b].chars()) {
            continue;
        }
        match runs.last_mut() {
            Some(r) if a < r.1 => r.1 = r.1.max(b),
            _ => runs.push((a, b)),
        }
    }
    let (mut out, mut kept, mut at) = (String::new(), Spans::new(), 0);
    for (a, b) in runs {
        kept.extend(clip(&spans, at, a, out.len()));
        out.push_str(&text[at..a]);
        out.extend(text[a..b].nfc());
        at = b;
    }
    kept.extend(clip(&spans, at, text.len(), out.len()));
    out.push_str(&text[at..]);
    (out, kept)
}

/// The text of one hook field as it is stored (spec section 1), in this order: the embedded data blocks go, then the sanitization of
/// [injection] and the redaction of [network-auth] with the daemon token, then the trim and the cut (first 60% and last 30% around the
/// existing marker, at most 2,000 scalar values). The sanitization is applied to each piece between blocks and the NFC to the whole, so a
/// removed block never joins two characters of the text into one preserved span.
pub fn digest(core: &Core, raw: &str) -> Digest {
    digest_of(core, raw, transcript::block_free(raw))
}

/// The same of the ranges of `raw` that are kept.
fn digest_of(core: &Core, raw: &str, kept: Vec<(usize, usize)>) -> Digest {
    let (mut text, mut spans, mut seams) = (String::new(), Spans::new(), Vec::new());
    for (a, b) in kept {
        let piece = sanitize::sanitize(&raw[a..b], true);
        if !piece.is_empty() {
            if !text.is_empty() {
                seams.push(text.len());
            }
            spans.push((text.len(), text.len() + piece.len()));
            text.push_str(&piece);
        }
    }
    let (text, spans) = compose(text, spans, &seams);
    let opts = Opts { entropy: true, daemon_token: Some(&core.token) };
    // a result that is no rewriting of the text (the NFKC copy matched) has no provenance: it keeps no span
    let (text, spans) = match redact::trace(&text, &opts) {
        Some((out, parts)) => {
            let spans = through(&spans, &parts);
            (out, spans)
        }
        None => (redact::redact(&text, &opts), Spans::new()),
    };
    let trimmed = text.trim();
    let lo = text.len() - text.trim_start().len();
    let spans = clip(&spans, lo, lo + trimmed.len(), 0);
    let n = trimmed.chars().count();
    let (text, spans) = if n > transcript::TEXT_MAX {
        let parts = transcript::limit_parts(n, transcript::TEXT_MAX);
        let at: Vec<usize> = trimmed.char_indices().map(|(i, _)| i).chain([trimmed.len()]).collect();
        let (head, tail) = (at[parts[0].end], at[parts[1].start]);
        let cut = transcript::limit_item(trimmed, transcript::TEXT_MAX);
        let marker = cut.len() - head - (trimmed.len() - tail);
        let mut kept = clip(&spans, 0, head, 0);
        kept.extend(clip(&spans, tail, trimmed.len(), head + marker));
        (cut, kept)
    } else {
        (trimmed.to_string(), spans)
    };
    if text.is_empty() {
        return Digest::default();
    }
    let spans = serde_json::to_string(&spans).ok();
    Digest { text: Some(text), spans }
}

/// Leaves in `work_turn` when a turn that an outcome consumes, or that ages out, came to its work and closed (0057 spec 1.2), before its row
/// goes. `put`: the work that only the outcome puts it on, and the time of that.
pub(super) fn leave(tx: &Connection, host: &str, sid: &str, turn: i64, put: Option<(i64, i64)>) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO work_turn(work_id, host, session_id, turn, came_ms, closed_ms)
         SELECT h.id, t.host, t.session_id, t.turn, coalesce(?5, t.work_ms, t.captured_ms), t.closed_ms
           FROM turn t JOIN handoff h ON h.id = coalesce(?4, t.work_id) AND h.worktree_id = coalesce(t.stop_worktree, t.worktree_id)
          WHERE t.host=?1 AND t.session_id=?2 AND t.turn=?3 AND t.closed_ms IS NOT NULL",
        params![host, sid, turn, put.map(|p| p.0), put.map(|p| p.1)],
    )?;
    Ok(())
}

/// The turns on work ?1: those that left and the open and waiting ones of the worktree of the work, each with when it came to it. That can be
/// after its close, at which it is on the work then.
const STAYS: &str = "WITH stay(host, session_id, turn, came, over) AS (
       SELECT host, session_id, turn, came_ms, closed_ms FROM work_turn WHERE work_id=?1
       UNION ALL
       SELECT t.host, t.session_id, t.turn, coalesce(t.work_ms, t.captured_ms), t.closed_ms
         FROM turn t INDEXED BY turn_work JOIN handoff h ON h.id = t.work_id AND h.worktree_id = coalesce(t.stop_worktree, t.worktree_id) WHERE t.work_id=?1)";

/// What a session does on `work` between `since` and `until`, for who was there beside it.
#[derive(Clone, Copy)]
pub(crate) struct Stretch {
    pub(crate) work: i64,
    pub(crate) since: i64,
    pub(crate) until: i64,
    /// Who was before is told by when the first turns on record came to the work; else every other session was there before.
    pub(crate) stood: bool,
}

/// A turn of another session beside a stretch, with the row of its session.
struct Near {
    key: (String, String),
    over: Option<i64>,
    last_seen: Option<i64>,
    path: Option<String>,
    pid: Option<i64>,
    ctime: Option<i64>,
}

/// The turns of the sessions that were on the work before the session `who` that begin before the stretch ends and are over after it began (0057
/// spec 3.2), as the rows have it: an open one is not over. Without a turn of `who` there every other session was before.
fn near(conn: &Connection, who: (&str, &str), s: Stretch) -> rusqlite::Result<Vec<Near>> {
    conn.prepare_cached(&format!(
        "{STAYS}, mine AS (SELECT came, turn FROM stay WHERE ?6 AND host=?2 AND session_id=?3 ORDER BY came, turn LIMIT 1)
         SELECT o.host, o.session_id, o.over, s.last_seen_ms, s.transcript_path, s.host_pid, s.host_ctime
           FROM stay o LEFT JOIN session s ON s.host = o.host AND s.session_id = o.session_id
          WHERE NOT (o.host=?2 AND o.session_id=?3) AND min(o.came, coalesce(o.over, o.came)) < ?5 AND (o.over IS NULL OR o.over > ?4)
            AND (NOT EXISTS (SELECT 1 FROM mine)
                 OR EXISTS (SELECT 1 FROM stay e, mine m WHERE e.host = o.host AND e.session_id = o.session_id AND (e.came, e.turn) < (m.came, m.turn)))"
    ))?
    .query_map(params![s.work, who.0, who.1, s.since, s.until, s.stood], |r| {
        Ok(Near { key: (r.get(0)?, r.get(1)?), over: r.get(2)?, last_seen: r.get(3)?, path: r.get(4)?, pid: r.get(5)?, ctime: r.get(6)? })
    })?
    .collect()
}

/// What the disk and the process table say of the other sessions beside a stretch. A summary looks before its write transaction.
#[derive(Default)]
pub(crate) struct Others(HashMap<(String, String), Other>);

enum Other {
    /// Switched off, by a marker on the disk alone too: it is beside nobody, was there before nobody and holds nothing up.
    Off,
    Live,
    /// Gone and last seen at `seen`, by a row that then said `row`.
    Gone { seen: i64, row: i64 },
}

/// Looks at the sessions beside the `stretches` of `who`: at the marker of each, and at the process or transcript of those with an open turn there,
/// since a closed one is over whether its session lives or not. A marker that cannot be read says nothing: the session counts as there, so that
/// nothing of it is lost.
pub(crate) fn others(core: &Core, conn: &Connection, who: (&str, &str), stretches: &[Stretch], w: i64) -> rusqlite::Result<Others> {
    Ok(asked(core, conn, who, stretches)?.look(core, w))
}

/// The sessions to look at, their markers read: what is left needs no connection, so that a file system that does not answer holds up no hook.
#[derive(Default)]
pub(crate) struct Asked(HashMap<(String, String), (bool, Near)>);

pub(crate) fn asked(core: &Core, conn: &Connection, who: (&str, &str), stretches: &[Stretch]) -> rusqlite::Result<Asked> {
    let mut asked: HashMap<(String, String), Near> = HashMap::new();
    for s in stretches {
        for n in near(conn, who, *s)? {
            if n.over.is_none() || !asked.contains_key(&n.key) {
                asked.insert(n.key.clone(), n);
            }
        }
    }
    let mut found = HashMap::new();
    for (key, n) in asked {
        core.summarizer.probe(&format!("beside {}", key.1));
        let off = exclusion::peek(conn, &core.summarizer.home, &key.0, &key.1)? == exclusion::State::Off;
        found.insert(key, (off, n));
    }
    Ok(Asked(found))
}

impl Asked {
    /// With the other sessions than `who` that have an open turn on `work`, which holds its end up while they live ([`held_up`]). Their markers are not
    /// read: one that only the disk has is adopted by the session's next hook or the next check, and its turns go then.
    pub(crate) fn and_open_on(mut self, conn: &Connection, who: (&str, &str), work: i64) -> rusqlite::Result<Asked> {
        let open: Vec<Near> = conn
            .prepare_cached(
                "SELECT t.host, t.session_id, s.last_seen_ms, s.transcript_path, s.host_pid, s.host_ctime
                   FROM turn t INDEXED BY turn_work JOIN session s ON s.host = t.host AND s.session_id = t.session_id
                  WHERE t.work_id=?1 AND t.closed_ms IS NULL AND NOT (t.host=?2 AND t.session_id=?3)",
            )?
            .query_map(params![work, who.0, who.1], |r| Ok(Near { key: (r.get(0)?, r.get(1)?), over: None, last_seen: r.get(2)?, path: r.get(3)?, pid: r.get(4)?, ctime: r.get(5)? }))?
            .collect::<rusqlite::Result<_>>()?;
        for n in open {
            let off = self.0.get(&n.key).is_some_and(|a| a.0);
            self.0.insert(n.key.clone(), (off, n));
        }
        Ok(self)
    }

    pub(crate) fn look(self, core: &Core, w: i64) -> Others {
        let quiet = super::quiet_ms(core);
        let mut found = HashMap::new();
        for (off, n) in self.0.into_values() {
            let other = if off {
                Other::Off
            } else if let (None, Some(row)) = (n.over, n.last_seen) {
                core.summarizer.probe(&format!("beside-live {}", n.key.1));
                gone_since(quiet, w, row, n.path, n.pid, n.ctime).map_or(Other::Live, |seen| Other::Gone { seen, row })
            } else {
                Other::Live
            };
            found.insert(n.key, other);
        }
        Others(found)
    }
}

/// Whether another session was there before `who` and beside its stretch (0057 spec 3.2). An open turn of a live session is not over; one of a
/// session that is gone was over when that was last seen. One that `others` did not look at counts as there and live, and so does one that was gone
/// and of which a hook came since. What else changes on the disk or in the process table between the look and here is accepted: no file is read
/// under the write lock of a summary for it.
pub(crate) fn beside(conn: &Connection, who: (&str, &str), s: Stretch, others: &Others) -> rusqlite::Result<bool> {
    Ok(near(conn, who, s)?.iter().any(|n| match (others.0.get(&n.key), n.over) {
        (Some(Other::Off), _) => false,
        (Some(Other::Gone { seen, row }), None) => *seen > s.since || n.last_seen.is_some_and(|now| now > *row),
        _ => true,
    }))
}

/// Who holds up the end of work ?1 (0057 spec 4.2): the sessions with an open or waiting turn on it, but for the open one of a session of ?2 (each
/// as host, session and, when that is known to be gone, the `last_seen_ms` it was looked at by), and those of ?3, whose prompt is under way, that
/// are on it.
const HOLDS: &str = "SELECT t.host AS host, t.session_id AS sid
      FROM turn t INDEXED BY turn_work JOIN handoff h ON h.id = t.work_id AND h.worktree_id = coalesce(t.stop_worktree, t.worktree_id)
      JOIN session s ON s.host = t.host AND s.session_id = t.session_id
     WHERE t.work_id = ?1 AND (t.closed_ms IS NOT NULL OR NOT EXISTS (SELECT 1 FROM json_each(?2) g
             WHERE json_extract(g.value, '$[0]') = t.host AND json_extract(g.value, '$[1]') = t.session_id AND coalesce(json_extract(g.value, '$[2]') = s.last_seen_ms, 1)))
    UNION ALL
    SELECT s.host, s.session_id FROM json_each(?3) p
      JOIN session s ON s.host = json_extract(p.value, '$[0]') AND s.session_id = json_extract(p.value, '$[1]') WHERE s.work_id = ?1";

/// The sessions with a turn on a work that is said to be done and not ended.
pub(crate) fn on_done(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare_cached(
        "SELECT DISTINCT t.host, t.session_id FROM handoff h JOIN turn t INDEXED BY turn_work ON t.work_id = h.id
          WHERE h.done_ms IS NOT NULL AND h.ended_ms IS NULL",
    )?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
    .collect()
}

/// Whether a turn, or a prompt whose turn is not captured yet, holds up the end of `work` ([`HOLDS`]), one of another session than `but` when that is
/// given. A session that `others` did not look at counts as live, and so does one of which a hook came since.
pub(crate) fn held_up(core: &Core, conn: &Connection, work: i64, but: Option<(&str, &str)>, others: &Others) -> rusqlite::Result<bool> {
    let over: Vec<_> = others
        .0
        .iter()
        .filter_map(|((host, sid), o)| match o {
            Other::Off => Some((host, sid, None)),
            Other::Gone { row, .. } => Some((host, sid, Some(*row))),
            Other::Live => None,
        })
        .collect();
    conn.prepare_cached(&format!("SELECT EXISTS(SELECT 1 FROM ({HOLDS}) WHERE NOT (host IS ?4 AND sid IS ?5))"))?
        .query_row(params![work, json!(over).to_string(), json!(core.summarizer.prompts()).to_string(), but.map(|b| b.0), but.map(|b| b.1)], |r| r.get(0))
}

/// Forgets a session's turns, identity marks and place in the works (an exclusion that became final).
pub(crate) fn forget(conn: &Connection, host: &str, session_id: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM turn WHERE host=?1 AND session_id=?2", params![host, session_id])?;
    conn.execute("DELETE FROM turn_mark WHERE host=?1 AND session_id=?2", params![host, session_id])?;
    conn.execute("DELETE FROM work_turn WHERE host=?1 AND session_id=?2", params![host, session_id])?;
    super::forget_labels(conn, host, session_id)?;
    Ok(())
}

/// Ends the retry unit that holds a turn (spec section 3): every row of the unit counts from zero again. A unit made invalid by a version
/// change, a drop or an exclusion is dissolved this way; a drop of retention (section 5) calls it for each row it deletes.
pub(crate) fn dissolve(conn: &Connection, host: &str, session_id: &str, turn: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE turn SET malformed=0, retry_unit=NULL WHERE host=?1 AND session_id=?2 AND retry_unit IS NOT NULL
           AND retry_unit=(SELECT retry_unit FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3)",
        params![host, session_id, turn],
    )?;
    Ok(())
}

/// Every change of the work of held turns, of the rows that `cond` gives (its parameters are `args`, from `?1`): a retry unit that holds one of
/// them ends, and they get `work`, to which they come at `at` (`None`: their time stays). Their versions stay.
pub(crate) fn set_work(conn: &Connection, work: Option<i64>, at: Option<Option<i64>>, cond: &str, args: &[&dyn ToSql]) -> rusqlite::Result<()> {
    conn.execute(
        &format!("UPDATE turn SET malformed=0, retry_unit=NULL WHERE (host, session_id, retry_unit) IN (SELECT host, session_id, retry_unit FROM turn WHERE {cond})"),
        args,
    )?;
    let n = args.len();
    let mut all: Vec<&dyn ToSql> = args.iter().copied().chain([&work as &dyn ToSql]).collect();
    let mut time = String::new();
    if let Some(at) = &at {
        all.push(at);
        time = format!(", work_ms=?{}", n + 2);
    }
    conn.execute(&format!("UPDATE turn SET work_id=?{}{time} WHERE {cond}", n + 1), all.as_slice())?;
    Ok(())
}

/// Rows read at a time by [`drop_old`]; its memory is bounded by this, not by the number of old turns.
pub const DROP_PAGE: usize = 256;

/// The retention drop (spec section 5, [U226]): every closed turn whose close time is strictly older than `retention.checkpoint` as the daemon
/// started with it goes, its identity kept as a content-free mark, whatever the guards, the pause or the circuit say; an open turn never goes.
/// The age is judged on `policy::peek_now` alone, so a clock jump is never started, extended or accepted, and nothing goes while that
/// clock has no safe value or the physical deletion hold after an accepted jump runs. The expired marks go first, then the rows, each with its mark,
/// its retry unit's dissolution and, per session, the release of a policy hold whose rows are all gone, the end of the pending state
/// that no closed row holds any more and one `dropped_old` row of the log, all in one transaction. A session under exclusion is left to the
/// exclusion's own deletion. It runs under the pause (an empty list) too. Returns the turns removed.
///
/// Called at every scheduler look and by the daemon's tick, which also runs while a call is out: no lock of the scheduler is held, and a
/// snapshot that lost a row is a stale call at its outcome. Only fixed columns are read, never the digest text.
pub fn drop_old(core: &Core, w: i64) -> rusqlite::Result<usize> {
    let keep = i64::try_from(core.settings.retention_checkpoint.as_millis()).unwrap_or(i64::MAX / 4);
    let mut conn = core.conn();
    // the clock and the hold are read first, and a look with nothing to do takes no write lock
    let Some(now) = clock_for_drop(&conn, w)? else { return Ok(0) };
    let cutoff = now - keep;
    let due: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM turn WHERE closed_ms IS NOT NULL AND closed_ms < ?1) OR EXISTS(SELECT 1 FROM turn_mark WHERE expires_ms <= ?2)",
        params![cutoff, now],
        |r| r.get(0),
    )?;
    if !due {
        return Ok(0);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // judged again under the write lock
    let Some(now) = clock_for_drop(&tx, w)? else { return Ok(0) };
    let cutoff = now - keep;
    tx.execute("DELETE FROM turn_mark WHERE expires_ms <= ?1", [now])?;
    // pages of fixed size by the stable key (host, session, turn), read before anything is changed, so memory does not grow with the number of old rows and
    // no read is open while its table is written; a row an exclusion keeps stays behind the cursor and is not read again. A session is contiguous in
    // that order, so its count, hold, pending state and log row are settled once, where the next session begins (its rows may span pages).
    type Old = (String, String, i64, Option<String>, i64, Option<i64>);
    let mut after: (String, String, i64) = (String::new(), String::new(), i64::MIN);
    // the session being dropped from: its keys, whether an exclusion keeps it, and the turns removed so far
    let mut at: Option<(String, String, bool, i64)> = None;
    let mut total = 0;
    loop {
        let page: Vec<Old> = {
            let mut st = tx.prepare(
                "SELECT host, session_id, turn, rid, closed_ms, retry_unit FROM turn
                  WHERE (host, session_id, turn) > (?1, ?2, ?3) AND closed_ms IS NOT NULL AND closed_ms < ?4 ORDER BY host, session_id, turn LIMIT ?5",
            )?;
            st.query_map(params![after.0, after.1, after.2, cutoff, DROP_PAGE as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
                .collect::<Result<_, _>>()?
        };
        let Some((h, s, t, ..)) = page.last() else { break };
        after = (h.clone(), s.clone(), *t);
        for (host, sid, turn, rid, closed, unit) in page {
            if at.as_ref().is_none_or(|a| a.0 != host || a.1 != sid) {
                settle(&tx, at.take(), w)?;
                let off = exclusion::is_off(&tx, &core.summarizer.home, &host, &sid, w)?;
                at = Some((host.clone(), sid.clone(), off, 0));
            }
            let Some(cur) = at.as_mut().filter(|a| !a.2) else { continue };
            // the rest of a unit that loses a row counts from zero again, before the row goes
            if unit.is_some() {
                dissolve(&tx, &host, &sid, turn)?;
            }
            leave(&tx, &host, &sid, turn, None)?;
            let gone = tx.execute("DELETE FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3", params![host, sid, turn])?;
            if let (1, Some(rid)) = (gone, rid) {
                tx.execute("INSERT OR REPLACE INTO turn_mark(host, session_id, rid, expires_ms) VALUES (?1, ?2, ?3, ?4)", params![host, sid, rid, closed + keep])?;
            }
            cur.3 += gone as i64;
            total += gone;
        }
    }
    settle(&tx, at, w)?;
    tx.commit()?;
    Ok(total)
}

/// Consumes without a summary every unconsumed closed turn attributed to the scope (a worktree, a project or everywhere; the Stop attribution
/// when it was read, else the worktree bound at the prompt), as the "no eligible text" outcome consumes turns: each identity stays as a
/// content-free mark until `keep` after its close, its retry unit dissolves, and a session with no closed turn left ends its pending state,
/// wait and policy hold. Open turns and turns that close later are untouched, so a run in flight loses its snapshot and nothing is written
/// back (0028 spec 8: `handoff clear` and purge). Returns the turns consumed.
pub(crate) fn consume_closed(tx: &Connection, within: &crate::handoff::Within, keep: i64) -> rusqlite::Result<usize> {
    use crate::handoff::Within;
    const WHERE: &str = "coalesce(stop_worktree, worktree_id)";
    let (cond, arg) = match within {
        Within::Worktree(_, w) => (format!("{WHERE} = ?1"), *w),
        Within::Project(p) => (format!("{WHERE} IN (SELECT id FROM scope WHERE project_id = ?1)"), *p),
        Within::Everywhere => ("?1 IS NOT NULL".to_string(), ""),
        Within::Work(id) => (format!("work_id = {id} AND ?1 IS NOT NULL"), ""),
    };
    consume(tx, &cond, arg, keep)
}

/// The same for the closed turns a condition on `turn` names (a prune of works, 0051 spec 5.9).
pub(crate) fn consume_where(tx: &Connection, cond: &str, keep: i64) -> rusqlite::Result<usize> {
    consume(tx, &format!("({cond}) AND ?1 IS NOT NULL"), "", keep)
}

/// The same for every session that wrote one of `items` or was given it (a forget, 0034 spec 6), wherever its turns are.
pub(crate) fn consume_reached(tx: &Connection, items: &[i64], keep: i64) -> rusqlite::Result<usize> {
    let ids = policy::id_list(items);
    let cond = format!("(host, session_id) IN (SELECT host, session_id FROM memory WHERE id IN ({ids}) UNION SELECT host, session_id FROM item_shown WHERE memory_id IN ({ids})) AND ?1 IS NOT NULL");
    consume(tx, &cond, "", keep)
}

// no outcome of a run takes these turns, so none leaves a row in `work_turn` (0057 spec 1.2)
fn consume(tx: &Connection, cond: &str, arg: &str, keep: i64) -> rusqlite::Result<usize> {
    type Row = (String, String, i64, Option<String>, i64, Option<i64>);
    let rows: Vec<Row> = tx
        .prepare(&format!("SELECT host, session_id, turn, rid, closed_ms, retry_unit FROM turn WHERE closed_ms IS NOT NULL AND {cond} ORDER BY host, session_id, turn"))?
        .query_map([arg], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<Result<_, _>>()?;
    let mut sessions: Vec<(String, String)> = Vec::new();
    for (host, sid, turn, rid, closed, unit) in &rows {
        if unit.is_some() {
            dissolve(tx, host, sid, *turn)?;
        }
        tx.execute("DELETE FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3", params![host, sid, turn])?;
        if let Some(rid) = rid {
            tx.execute("INSERT OR REPLACE INTO turn_mark(host, session_id, rid, expires_ms) VALUES (?1, ?2, ?3, ?4)", params![host, sid, rid, closed.saturating_add(keep)])?;
        }
        if sessions.last() != Some(&(host.clone(), sid.clone())) {
            sessions.push((host.clone(), sid.clone()));
        }
    }
    for (host, sid) in sessions {
        release(tx, &host, &sid)?;
    }
    Ok(rows.len())
}

/// Ends the pending state of a session that holds no closed turn any more: a policy hold whose rows are all gone, the mark, the handoff mark, the
/// retry and the wait episode (a legacy session's own state is its completion's). The wait of that work ends with it, so a later Stop of a surviving
/// open turn starts a fresh one.
fn release(tx: &Connection, host: &str, sid: &str) -> rusqlite::Result<()> {
    release_hold(tx, host, sid)?;
    tx.execute(
        &format!(
            "UPDATE session SET pending_ms=NULL, handoff=0, retry_ms=NULL, retry_reason=NULL, {}
              WHERE host=?1 AND session_id=?2 AND legacy=0 AND NOT EXISTS (SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NOT NULL)",
            super::wait::END
        ),
        params![host, sid],
    )?;
    Ok(())
}

/// At daemon start: releases every session that waits and holds no closed turn. A database can hold such a mark, set for a Stop that closed
/// nothing; no run can clear it, and it keeps the session from prune.
pub(super) fn release_stuck(core: &Core) -> rusqlite::Result<()> {
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let stuck: Vec<(String, String)> = tx
        .prepare(
            "SELECT host, session_id FROM session s WHERE legacy=0 AND pending_ms IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM turn WHERE host=s.host AND session_id=s.session_id AND closed_ms IS NOT NULL)",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (host, sid) in &stuck {
        release(&tx, host, sid)?;
    }
    tx.commit()
}

/// Ends the drop from one session: a policy hold whose rows are all gone ends, the pending state of work that no closed row holds any more goes (a
/// legacy session's own state is its completion's), and one `dropped_old` row of the log says how many turns went.
fn settle(tx: &Connection, at: Option<(String, String, bool, i64)>, w: i64) -> rusqlite::Result<()> {
    let Some((host, sid, false, n @ 1..)) = at else { return Ok(()) };
    release(tx, &host, &sid)?;
    tx.execute("INSERT INTO summary_log(at_ms, host, session_id, outcome, dropped_turns) VALUES (?1, ?2, ?3, 'dropped_old', ?4)", params![w, host, sid, n])?;
    Ok(())
}

/// Whether a group holds a turn known to be past the interval: a safe clock value exists (`policy::peek_now`) and a close time is strictly older than
/// it by the startup retention (equal is still eligible). The age alone decides: a physical deletion hold defers the deletion (storage item 7), never
/// this protection, and a hold that ends meanwhile does not authorize sending the group either. No safe value means an unknown age and does not hold
/// the call back. The caller passes the connection it holds, so no lock is taken here.
pub(super) fn expired_known(core: &Core, conn: &Connection, w: i64, closed: impl IntoIterator<Item = i64>) -> rusqlite::Result<bool> {
    let keep = i64::try_from(core.settings.retention_checkpoint.as_millis()).unwrap_or(i64::MAX / 4);
    let Some(now) = policy::peek_now(conn, w)? else { return Ok(false) };
    Ok(closed.into_iter().any(|c| c < now - keep))
}

/// The `:now` the drop is judged on, or None while no safe value exists or the physical deletion hold after an accepted jump runs.
fn clock_for_drop(conn: &Connection, w: i64) -> rusqlite::Result<Option<i64>> {
    let Some(now) = policy::peek_now(conn, w)? else { return Ok(None) };
    let hold = crate::db::meta_get(conn, "prune_hold_until_ms")?.and_then(|v| v.parse::<i64>().ok());
    Ok(hold.is_none_or(|h| now >= h).then_some(now))
}

/// A policy hold names its rows by (turn, capture time): it ends when none of them is left, and stands while one is.
fn release_hold(tx: &Connection, host: &str, sid: &str) -> rusqlite::Result<()> {
    let hold: Option<(Option<String>, Option<String>)> = tx
        .query_row("SELECT hold_reason, hold_record_sha FROM session WHERE host=?1 AND session_id=?2", params![host, sid], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((Some(reason), Some(sha))) = hold else { return Ok(()) };
    let Some(rows) = (reason == "policy").then(|| serde_json::from_str::<Vec<(i64, i64)>>(&sha).ok()).flatten().filter(|r| !r.is_empty()) else { return Ok(()) };
    for (turn, at) in rows {
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND captured_ms=?4)", params![host, sid, turn, at], |r| r.get::<_, bool>(0))? {
            return Ok(());
        }
    }
    tx.execute(&format!("UPDATE session SET {} WHERE host=?1 AND session_id=?2 AND hold_reason='policy'", super::RESET_HOLD), params![host, sid])?;
    Ok(())
}

/// The session's transcript (the hook's own path, else the stored one) and the end of its last complete line, when it can be read. A file the
/// host has not created yet ends at 0: all it will hold is newer than this hook, and the position holds for that path alone.
fn transcript_end(core: &Core, host: Host, sid: &str, r: &HookRequest) -> Option<(String, i64)> {
    let given = r.transcript_path.as_deref().and_then(transcript::path_form).map(String::from);
    let path = given.or_else(|| {
        core.conn().query_row("SELECT transcript_path FROM session WHERE host=?1 AND session_id=?2", params![host.as_str(), sid], |x| x.get::<_, Option<String>>(0)).ok().flatten()
    })?;
    match transcript::last_lf_end(Path::new(&path)) {
        Ok(e) => Some((path, e as i64)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some((path, 0)),
        Err(_) => None,
    }
}

/// While `summarizer.backends` is `[]` or absent (the pause, 0023 section 1) nothing is captured and nothing held is deleted.
fn paused(core: &Core) -> bool {
    core.summarizer.reload();
    core.summarizer.settings().backends.is_ok_and(|l| l.is_empty())
}

/// Whether a turn of this identity was consumed or dropped and its mark is still here.
fn marked(conn: &Connection, host: &str, sid: &str, rid: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM turn_mark WHERE host=?1 AND session_id=?2 AND rid=?3)", params![host, sid, rid], |x| x.get(0))
}

/// What a row is opened for: a main prompt, with the session as its hook registered it, or an answer of the question tool (0039 spec 3),
/// which registered nothing and brings only the order generation it took when it arrived.
enum Opened<'a> {
    Prompt(&'a Session),
    Answer(i64),
}

/// A main prompt's row, in the worktree and at the hook generation its hook registered.
pub fn on_prompt(core: &Core, ses: &Session, r: &HookRequest, w: i64) -> rusqlite::Result<()> {
    open_row(core, ses.host, &ses.session_id, r, Opened::Prompt(ses), w).map(drop)
}

/// An answer of the question tool: the row of a message typed while the agent works, without preserved spans. A row or a mark of the session
/// must have its identity. False: the session is not known.
pub fn on_answer(core: &Core, host: Host, r: &HookRequest, arrived: i64, w: i64) -> rusqlite::Result<bool> {
    open_row(core, host, &r.session_id, r, Opened::Answer(arrived), w)
}

/// A main prompt (spec sections 1 and 2) or an answer: closes the turn that is still open as a stand-in, then opens its own row. For a prompt the
/// caller has judged the exclusion gate and the copy judgment; the exclusion is judged again under the write lock. A prompt or answer older than the
/// newest row of its session (its generation is before that row's) opens nothing and closes nothing. In a turn that read another project's memory
/// (`quiet`) a further message is quiet too and an answer opens nothing: its question may hold what was read (0064 spec 6). A prompt whose identity is already known
/// is the same one again (nothing is left of its text, no row of it is held, or a held row of it has this text), and otherwise a further
/// message of its turn, which takes the same path as a new one. False only for an answer of a session that is not known.
fn open_row(core: &Core, host: Host, sid: &str, r: &HookRequest, of: Opened, w: i64) -> rusqlite::Result<bool> {
    let answer = matches!(of, Opened::Answer(_));
    if r.sub || r.off || (answer && r.rid.is_none()) || paused(core) {
        return Ok(true);
    }
    // a harness record is no typed prompt; every other line, a former first-line control included, is ordinary prompt text (0028 spec 5)
    let raw = r.prompt.as_ref().map(|t| t.0.as_str());
    let mut d = match raw {
        Some(p) if transcript::is_host_record(p) => Digest::default(),
        // what the question tool brings holds nothing that the host set beside a prompt (0065 spec 1)
        Some(p) if answer => digest(core, p),
        Some(p) => digest_of(core, p, evidence::own_ranges(host, p)),
        _ => Digest::default(),
    };
    // a chosen label is the agent's wording: no conflict quote may rest on an answer
    if answer {
        d.spans = None;
    }
    let mut quiet = false;
    let (path, end) = transcript_end(core, host, sid, r).unzip();
    let host = host.as_str();
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if exclusion::is_off(&tx, &core.summarizer.home, host, sid, w)? {
        return Ok(true);
    }
    let (worktree, generation) = match of {
        Opened::Prompt(ses) => (ses.worktree_id.clone(), ses.hook_seq),
        Opened::Answer(arrived) => {
            let stored: Option<String> = tx.query_row("SELECT worktree_id FROM session WHERE host=?1 AND session_id=?2", params![host, sid], |x| x.get(0)).optional()?;
            let Some(worktree) = stored else { return Ok(false) };
            (worktree, arrived)
        }
    };
    if let Some(rid) = r.rid.as_deref() {
        let held: bool;
        let same: bool;
        (held, same, quiet) = tx.query_row(
            "SELECT count(*)>0, coalesce(max(prompt IS ?4), 0), coalesce(max(quiet), 0) FROM turn WHERE host=?1 AND session_id=?2 AND rid=?3",
            params![host, sid, rid, d.text],
            |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
        )?;
        // nothing left of the text is a host record inside the running turn, not a message; a mark alone holds no text to tell one by,
        // and is all an answer needs where no row is held
        let known = if held {
            d.text.is_none() || same
        } else if answer {
            !marked(&tx, host, sid, rid)?
        } else {
            marked(&tx, host, sid, rid)?
        };
        // a mark does not tell whether its turn was quiet, so there the session decides
        if known || (answer && (quiet || (!held && crate::elsewhere::was_given(&tx, host, sid)?))) {
            return Ok(true);
        }
    }
    // a prompt whose hook registered before the hook that opened the session's newest row was overtaken: it neither opens a row out of order nor
    // closes the newer one, and the barrier outlives that row (consumed or dropped)
    if tx.query_row("SELECT turn_gen >= ?3 FROM session WHERE host=?1 AND session_id=?2", params![host, sid, generation], |x| x.get::<_, bool>(0))? {
        return Ok(true);
    }
    tx.execute("UPDATE session SET turn_gen=?3 WHERE host=?1 AND session_id=?2", params![host, sid, generation])?;
    // its turn's Stop can have come first (0091): it left the identity and its sequence where it matched no row, and else closed an earlier row
    // of the identity. A row that a later message or answer closed holds that one's generation, which is below this one
    // `stopped` is that Stop's sequence, which the close takes; `left`, the key without the entry that says so and the older ones of its identity
    let (mut stopped, mut left) = (None, None);
    if let Some(rid) = r.rid.as_deref() {
        let key = stop_misses(&tx, host, sid)?;
        let of = |e: &str| e.split_once(' ').filter(|x| x.0 == rid).and_then(|x| x.1.parse::<i64>().ok());
        stopped = key.lines().filter_map(of).find(|s| *s > generation);
        if let Some(used) = stopped {
            // the older ones of the identity are spent with it; a newer one can still close a message that registered between the two
            left = Some(key.lines().filter(|e| of(e).is_none_or(|s| s > used)).collect::<Vec<_>>().join("\n"));
        } else {
            stopped = tx.query_row("SELECT max(close_gen) FROM turn WHERE host=?1 AND session_id=?2 AND rid=?3 AND close_gen>?4", params![host, sid, rid, generation], |x| x.get(0))?;
        }
    }
    // the turn's times are compared with items' and expiries, which run on the clock rule's time (0046 spec 3)
    let now = policy::clock(&tx, w)?.now;
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NULL)", params![host, sid], |x| x.get::<_, bool>(0))? {
        // the close generation is this capture's own: an answer captured late is no Stop to a message registered since it arrived (0091)
        tx.execute(
            "UPDATE turn SET closed_ms=max(?3, captured_ms), close_gen=?4, close_end=?5, version=version+1 WHERE host=?1 AND session_id=?2 AND closed_ms IS NULL",
            params![host, sid, now, generation, end],
        )?;
        // the older turn is unsent work now; the session stays open for the new prompt (no Stop is made for it)
        tx.execute("UPDATE session SET pending_ms=coalesce(pending_ms, ?3) WHERE host=?1 AND session_id=?2", params![host, sid, w])?;
    }
    // the anchor of the turn-end check: the earlier of the transcript's end when the previous turn closed and when this prompt was handled
    let before: Option<i64> = tx
        .query_row("SELECT close_end FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NOT NULL ORDER BY turn DESC LIMIT 1", params![host, sid], |x| x.get(0))
        .optional()?
        .flatten();
    let anchor = end.map(|e| before.map_or(e, |b| b.min(e)));
    let turn = policy::next_seq(&tx)?;
    tx.execute(
        // the work the session is bound to, read with the capture (0051 spec 1.6)
        "INSERT INTO turn(host, session_id, turn, rid, prompt, prompt_spans, quiet, captured_ms, worktree_id, anchor, anchor_path, work_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
           (SELECT s.work_id FROM session s JOIN handoff h ON h.id = s.work_id
             WHERE s.host = ?1 AND s.session_id = ?2 AND h.worktree_id = ?9 AND h.ended_by IS NOT 'user'))",
        params![host, sid, turn, r.rid, d.text, d.spans, quiet, now, worktree, anchor, anchor.and(path)],
    )?;
    if let Some(cg) = stopped {
        tx.execute("UPDATE turn SET closed_ms=?4, close_gen=?5, close_end=?6, version=version+1 WHERE host=?1 AND session_id=?2 AND turn=?3", params![host, sid, turn, now, cg, end])?;
        tx.execute("UPDATE session SET pending_ms=coalesce(pending_ms, ?3) WHERE host=?1 AND session_id=?2", params![host, sid, w])?;
        match left.as_deref() {
            Some("") => drop(tx.execute("DELETE FROM meta WHERE k=?1", [exclusion::stop_key(host, sid)])?),
            Some(v) => drop(tx.execute("UPDATE meta SET v=?2 WHERE k=?1", params![exclusion::stop_key(host, sid), v])?),
            None => {}
        }
    }
    tx.commit()?;
    Ok(true)
}

/// The Stops that matched no row which a session keeps (0091).
const STOP_MISSES: usize = 8;

/// Them, the oldest first, each `identity sequence` on a line.
fn stop_misses(conn: &Connection, host: &str, sid: &str) -> rusqlite::Result<String> {
    Ok(conn.query_row("SELECT v FROM meta WHERE k=?1", [exclusion::stop_key(host, sid)], |x| x.get(0)).optional()?.unwrap_or_default())
}

/// A closing event (Stop, Claude StopFailure, Codex Interrupt; the hook process sends one as `stop`): it applies to the newest held row of its
/// identity, closes it if it is open (once) and, for a Stop that carries an answer, sets the answer. Claude answers a message it took up after an
/// answer under an identity no prompt announced: such a Stop applies to the newest row if that is a further message. Without an identity, or
/// matching no row otherwise, it does nothing; it never creates a row. One that matches no row by its identity is remembered for its capture.
pub fn on_stop(core: &Core, ses: &Session, r: &HookRequest, w: i64) -> rusqlite::Result<()> {
    let (host, sid) = (ses.host.as_str(), ses.session_id.as_str());
    if paused(core) {
        return Ok(());
    }
    let Some(rid) = r.rid.as_deref() else { return Ok(()) };
    // an absent or null answer changes nothing; a string that is empty once digested replaces the answer with none
    let answer = r.answer.as_ref().map(|t| digest(core, &t.0));
    let end = transcript_end(core, ses.host, sid, r).map(|e| e.1);
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if exclusion::is_off(&tx, &core.summarizer.home, host, sid, w)? {
        return Ok(());
    }
    type Row = (i64, Option<i64>, bool, Option<String>, Option<String>);
    let read = |x: &rusqlite::Row| -> rusqlite::Result<Row> { Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?)) };
    let mut row = tx
        .query_row("SELECT turn, closed_ms, quiet, answer, answer_spans FROM turn WHERE host=?1 AND session_id=?2 AND rid=?3 ORDER BY turn DESC LIMIT 1", params![host, sid, rid], read)
        .optional()?;
    // its prompt or answer may be captured yet (0091): the capture closes its row by this
    if row.is_none() {
        let (key, new) = (stop_misses(&tx, host, sid)?, format!("{rid} {}", ses.hook_seq));
        let mut held: Vec<&str> = key.lines().chain([new.as_str()]).collect();
        held.drain(..held.len().saturating_sub(STOP_MISSES));
        tx.execute("INSERT OR REPLACE INTO meta(k, v) VALUES (?1, ?2)", params![exclusion::stop_key(host, sid), held.join("\n")])?;
    }
    let late = row.is_none() && ses.host == Host::Claude && answer.is_some() && !marked(&tx, host, sid, rid)?;
    if late {
        row = tx
            .query_row(
                "SELECT turn, closed_ms, quiet, answer, answer_spans
                   FROM (SELECT * FROM turn WHERE host=?1 AND session_id=?2 ORDER BY turn DESC LIMIT 1) t
                  WHERE EXISTS(SELECT 1 FROM turn o WHERE o.host=t.host AND o.session_id=t.session_id AND o.rid=t.rid AND o.turn<>t.turn)
                     OR EXISTS(SELECT 1 FROM turn_mark m WHERE m.host=t.host AND m.session_id=t.session_id AND m.rid=t.rid)",
                params![host, sid],
                read,
            )
            .optional()?;
    }
    let Some((turn, closed, quiet, had, had_spans)) = row else {
        return tx.commit();
    };
    let closing = closed.is_none();
    // a digest that differs in its text or in its preserved spans replaces both
    let setting = answer.as_ref().filter(|a| !quiet && (a.text != had || a.spans != had_spans));
    if !closing && setting.is_none() {
        return tx.commit();
    }
    if closing {
        let now = policy::clock(&tx, w)?.now;
        tx.execute("UPDATE turn SET closed_ms=?4, close_gen=?5, close_end=?6, version=version+1 WHERE host=?1 AND session_id=?2 AND turn=?3", params![host, sid, turn, now, ses.hook_seq, end])?;
        // a closed turn is unsent work whatever the session stores for a path
        tx.execute("UPDATE session SET pending_ms=coalesce(pending_ms, ?3) WHERE host=?1 AND session_id=?2", params![host, sid, w])?;
    }
    if let Some(a) = setting {
        // a changed answer is a changed input: the unit of an earlier malformed answer that held this row ends, its rows count from zero again
        if !closing {
            dissolve(&tx, host, sid, turn)?;
        }
        // the answer a late one displaces was given to the message before: it moves there if that row is held and has none
        if late && had.is_some() {
            let before: Option<i64> = tx
                .query_row(
                    "SELECT turn FROM (SELECT turn, answer FROM turn WHERE host=?1 AND session_id=?2 AND turn<?3
                        AND rid=(SELECT rid FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3) ORDER BY turn DESC LIMIT 1) WHERE answer IS NULL",
                    params![host, sid, turn],
                    |x| x.get(0),
                )
                .optional()?;
            if let Some(before) = before {
                dissolve(&tx, host, sid, before)?;
                tx.execute("UPDATE turn SET answer=?4, answer_spans=?5, version=version+1 WHERE host=?1 AND session_id=?2 AND turn=?3", params![host, sid, before, had, had_spans])?;
            }
        }
        tx.execute("UPDATE turn SET answer=?4, answer_spans=?5, version=version+?6 WHERE host=?1 AND session_id=?2 AND turn=?3", params![host, sid, turn, a.text, a.spans, i64::from(!closing)])?;
    }
    tx.commit()
}

/// A start after `/clear` proves that the session it replaces is over (0057 spec, "gone"): its open turn closes now, whether or not its transcript
/// is there or grew, and the session is left as a stand-in close leaves it. The turn has no answer until its own Stop, which can still come. The
/// caller has the branch read afterwards. `ses` is the new session as its first registration stored it: a later or repeated start proves nothing,
/// and a session with a hook or a turn after that registration is not the one it replaced.
pub fn on_clear(core: &Core, ses: &Session, w: i64) -> rusqlite::Result<()> {
    // the replaced session, its hook generation and its open turn, while the new session has had no other hook
    let read = |conn: &Connection| -> rusqlite::Result<Option<(String, i64, i64)>> {
        let Some((sid, _)) = crate::handoff::before_clear(conn, ses)? else { return Ok(None) };
        conn.query_row(
            "SELECT s.session_id, s.hook_seq, t.turn FROM session s JOIN turn t ON t.host=s.host AND t.session_id=s.session_id AND t.closed_ms IS NULL
              WHERE s.host=?1 AND s.session_id=?2 AND s.hook_seq < ?4 AND t.turn < ?4
                AND EXISTS(SELECT 1 FROM session n WHERE n.host=?1 AND n.session_id=?3 AND n.hook_seq=?4)",
            params![ses.host.as_str(), sid, ses.session_id, ses.hook_seq],
            |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
        )
        .optional()
    };
    let replaced = read(&core.conn())?;
    let Some((sid, _, turn)) = replaced.clone() else { return Ok(()) };
    // judged before its file is looked at
    if exclusion::gate(core, ses.host, &sid, w)? {
        return Ok(());
    }
    let end = transcript_end(core, ses.host, &sid, &HookRequest::default()).map(|e| e.1);
    core.summarizer.probe("replaced");
    let host = ses.host.as_str();
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if exclusion::is_off(&tx, &core.summarizer.home, host, &sid, w)? || read(&tx)? != replaced {
        return Ok(());
    }
    let (now, cg) = (policy::clock(&tx, w)?.now, policy::next_seq(&tx)?);
    let n = tx.execute(
        "UPDATE turn SET closed_ms=max(?3, captured_ms), close_gen=?4, close_end=?5, version=version+1 WHERE host=?1 AND session_id=?2 AND turn=?6 AND closed_ms IS NULL",
        params![host, sid, now, cg, end, turn],
    )?;
    if n > 0 {
        end_open(&tx, host, &sid, cg, w)?;
    }
    tx.commit()
}

/// A close without a Stop is one for the session: its closed work waits, and a turn it still shows as open ends with the close's own sequence
/// `cg`. True when it did.
fn end_open(tx: &Connection, host: &str, sid: &str, cg: i64, w: i64) -> rusqlite::Result<bool> {
    tx.execute("UPDATE session SET pending_ms=coalesce(pending_ms, ?3) WHERE host=?1 AND session_id=?2", params![host, sid, w])?;
    Ok(tx.execute(
        "UPDATE session SET turn_open=0, stop_seq=?3, stop_worktree=NULL, stop_branch=NULL, stop_head=NULL WHERE host=?1 AND session_id=?2 AND turn_open=1",
        params![host, sid, cg],
    )? > 0)
}

/// The branch and HEAD read for each closed turn that has none (spec section 2, Stop attribution): the worktree bound at its prompt, read
/// without the connection held and stored only while the row and its close generation are as they were read; a failed read stores the
/// unknown branch and no HEAD. A turn is read once, whatever closed after it; a later answer replacing its own keeps the first attribution.
pub fn attribute(core: &Core) -> rusqlite::Result<()> {
    attribute_at(core, policy::wall_ms())
}

/// `attribute` at the wall clock `w` of the look that calls it.
#[doc(hidden)]
pub fn attribute_at(core: &Core, w: i64) -> rusqlite::Result<()> {
    type Todo = (String, String, i64, String, Option<i64>);
    let rows: Vec<Todo> = {
        let conn = core.conn();
        let mut st = conn.prepare("SELECT host, session_id, turn, worktree_id, close_gen FROM turn WHERE closed_ms IS NOT NULL AND stop_worktree IS NULL ORDER BY turn")?;
        st.query_map([], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?)))?.collect::<Result<_, _>>()?
    };
    // one read per worktree in a pass
    let mut read = HashMap::new();
    for (host, sid, turn, worktree, cg) in rows {
        if exclusion::is_off(&core.conn(), &core.summarizer.home, &host, &sid, w)? {
            continue;
        }
        let g = match read.get(&worktree) {
            Some(g) => g,
            None => read.entry(worktree.clone()).or_insert(core.worktree_git(&worktree)?),
        };
        let head = g.head_sha.clone().filter(|h| !h.is_empty());
        core.conn().execute(
            "UPDATE turn SET stop_worktree=?4, stop_branch=?5, stop_head=?6
              WHERE host=?1 AND session_id=?2 AND turn=?3 AND close_gen IS ?7 AND closed_ms IS NOT NULL AND stop_worktree IS NULL
                AND NOT EXISTS (SELECT 1 FROM meta WHERE k=?8)",
            params![host, sid, turn, worktree, g.branch, head, cg, exclusion::key(&host, &sid)],
        )?;
    }
    Ok(())
}

/// The transcript path a session that has stored none is judged and checked on: the one its newest open turn was taken on, while the session is
/// still bound to the row's worktree. It is none, so nothing reads the file, when ownership is unclear: any row of another session (open or
/// closed, whatever is retained) was taken on the same path, or another session stores it. It is only the fallback of `exclusion::binding_of`
/// when no offer of a hook is alive; the stand-in check reads exactly the binding the exclusion judgment returns (`exclusion::judge`) and the
/// close asks `exclusion::binding_holds` again in its own transaction.
pub(crate) fn null_source(conn: &Connection, host: &str, session_id: &str) -> rusqlite::Result<Option<String>> {
    let path: Option<String> = conn
        .query_row(
            "SELECT t.anchor_path FROM turn t JOIN session s ON s.host = t.host AND s.session_id = t.session_id
              WHERE t.host=?1 AND t.session_id=?2 AND t.closed_ms IS NULL AND t.anchor_path IS NOT NULL AND s.worktree_id = t.worktree_id
              ORDER BY t.turn DESC LIMIT 1",
            params![host, session_id],
            |x| x.get(0),
        )
        .optional()?;
    let Some(path) = path else { return Ok(None) };
    let rival = conn.query_row("SELECT EXISTS(SELECT 1 FROM turn WHERE anchor_path=?3 AND NOT (host=?1 AND session_id=?2))", params![host, session_id, path], |x| x.get::<_, bool>(0))?;
    Ok((!rival && !crate::evidence::path_taken(conn, host, session_id, &path)?).then_some(path))
}

/// The stand-in close of an open row (spec section 2): the structure-only turn-end check of the transcript, from the row's anchor, once the
/// session has been idle for `summarizer.idle_minutes` and the host process has ended or the transcript's last turn record ends a turn. It
/// applies only while the row, its hook generation, the path and the file are as they were scanned, and only to the path its anchor was taken on.
/// A session that has stored no path yet (the host created the file after the hook) is judged by that path, while the session is still bound to
/// the row's worktree; the anchor is never moved. A turn closed this way has no answer. The close is the session's Stop too, whatever path the
/// session stores: in the same transaction its closed work is pending and, while the session still shows an open turn, that turn is ended with
/// the close's own sequence as `stop_seq`. Each session closed, with whether it was given that Stop; the caller reads its branch and checks its
/// deliveries outside the connection.
pub fn stand_ins(core: &Core, s: &SummarizerSettings, w: i64) -> rusqlite::Result<Vec<(Host, String, bool)>> {
    type Open = (String, String, i64, i64, String, Option<String>, String, i64, i64, i64, Option<i64>, Option<i64>);
    let rows: Vec<Open> = {
        let conn = core.conn();
        let mut st = conn.prepare(
            "SELECT t.host, t.session_id, t.turn, t.captured_ms, t.anchor_path, s.transcript_path, t.worktree_id, t.anchor, s.hook_seq, s.last_seen_ms, s.host_pid, s.host_ctime
               FROM turn t JOIN session s ON s.host = t.host AND s.session_id = t.session_id
              WHERE t.closed_ms IS NULL AND t.anchor IS NOT NULL AND t.anchor_path IS NOT NULL
                AND (s.transcript_path = t.anchor_path OR (s.transcript_path IS NULL AND s.worktree_id = t.worktree_id))",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?)))?.collect::<Result<_, _>>()?
    };
    let mut closed = Vec::new();
    for (h, sid, turn, captured, path, stored, worktree, anchor, hook_seq, last_seen, pid, ctime) in rows {
        let host = Host::parse(&h).unwrap_or(Host::Claude);
        // judged before the file is looked at: a marker only the disk has is adopted here, and its session is not read. A session with no stored
        // path is read only on the binding the judgment itself stood on, and only when that is the row's own path: no binding, no read
        let bound = if stored.is_none() {
            match exclusion::judge(core, host, &sid, w)? {
                (exclusion::State::Normal, Some(b)) if b.path == path => Some(b),
                _ => continue,
            }
        } else {
            if exclusion::gate(core, host, &sid, w)? {
                continue;
            }
            None
        };
        let p = Path::new(&path);
        let Ok(meta) = std::fs::metadata(p) else { continue };
        let active = last_seen.max(mtime_ms(p).unwrap_or(0));
        let (idle, idle_time) = (w - active, i64::from(s.idle_minutes) * MINUTE);
        if meta.len() <= anchor as u64 || idle < idle_time {
            continue;
        }
        let ended = match pid.zip(ctime) {
            Some((pid, ct)) => proc::has_ended(pid, ct),
            None => idle >= 12 * idle_time,
        };
        core.summarizer.probe(&format!("turn {sid}"));
        if !ended && !transcript::ends_turn(p, host, anchor as u64).unwrap_or(false) {
            continue;
        }
        let end = transcript::last_lf_end(p).ok().map(|e| e as i64);
        let scanned = (meta.len(), meta.modified().ok());
        let mut conn = core.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if exclusion::is_off(&tx, &core.summarizer.home, &h, &sid, w)? || bound.as_ref().is_some_and(|b| !exclusion::binding_holds(core, &tx, host.as_str(), &sid, b).unwrap_or(false)) {
            continue;
        }
        let cg = policy::next_seq(&tx)?;
        // the file as scanned: a host that wrote since has not been looked at
        let same = std::fs::metadata(p).is_ok_and(|m| (m.len(), m.modified().ok()) == scanned);
        // the close keeps the time of the last activity, never after the clock rule's time (read without recording a jump; while it gives none, the
        // machine's clock bounds it) and never before the capture or the move to its work, also where that is later than that bound
        let bound = policy::peek_now(&tx, w)?.unwrap_or(w).max(captured);
        let n = if same {
            tx.execute(
                "UPDATE turn SET closed_ms=max(?4, coalesce(work_ms, 0)), close_gen=?5, close_end=?6, version=version+1
                  WHERE host=?1 AND session_id=?2 AND turn=?3 AND closed_ms IS NULL
                    AND EXISTS (SELECT 1 FROM session WHERE host=?1 AND session_id=?2 AND hook_seq=?7 AND transcript_path IS ?8
                                AND (transcript_path IS NOT NULL OR worktree_id=?9))",
                params![h, sid, turn, active.clamp(captured, bound), cg, end, hook_seq, stored, worktree],
            )?
        } else {
            0
        };
        if n > 0 {
            // the close is a Stop for the session (its hook generation is the one scanned, so no newer prompt or Stop is overwritten here)
            let stop = end_open(&tx, &h, &sid, cg, w)?;
            tx.commit()?;
            closed.push((host, sid, stop));
        }
    }
    Ok(closed)
}
