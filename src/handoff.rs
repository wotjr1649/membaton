//! The living handoff document (0028 spec 1, 2, 6 and 8): a goal and items in five sections, edited by id.
//! A document is stored as a work, a row of `handoff` with an id (0050); a worktree has one that reads and edits find first.
//! This is the store: reads, edits, the deletions that exclusion, forget, purge and clear make, and expiry.
//! Work ids, revisions and item ids come from `meta.next_seq`, so none is reused. Nothing here injects, summarizes or answers a host.

use crate::exclusion::{self, State};
use crate::language::Language;
use crate::policy;
use crate::redact::{self, Opts};
use crate::scope::{GitState, Host, Session, sha256_hex};
use crate::sanitize::{self, Excess};
use crate::core::Core;
use crate::summarizer::turn;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde_json::json;
use std::collections::HashSet;
use std::path::Path;

/// The goal's limit in characters.
pub const GOAL_CHARS: usize = 120;
/// The most distinct authors a document can have: its goal and every item (1 + 5 + 6 + 4 + 4 + 4 is 24 at most).
pub const MAX_AUTHORS: usize = 24;
/// The fixed answer where an author's memory state cannot be read and the document is withheld.
pub const WITHHELD: &str = "the handoff document is withheld: the memory state of one of its authors cannot be read now; try again";
const FOREIGN: &str = "the handoff document of this worktree belongs to another project";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Changed,
    Agreed,
    Tried,
    Open,
    Next,
}

impl Section {
    pub const ALL: [Section; 5] = [Section::Changed, Section::Agreed, Section::Tried, Section::Open, Section::Next];

    pub fn name(self) -> &'static str {
        match self {
            Section::Changed => "changed",
            Section::Agreed => "agreed",
            Section::Tried => "tried",
            Section::Open => "open",
            Section::Next => "next",
        }
    }

    pub fn parse(s: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|x| x.name() == s)
    }

    /// The rendered label of the section.
    pub fn label(self) -> &'static str {
        match self {
            Section::Changed => "Changed:",
            Section::Agreed => "Agreed:",
            Section::Tried => "Tried:",
            Section::Open => "Open:",
            Section::Next => "Next:",
        }
    }

    /// (items, characters): the characters are the limit of the sum and of one item.
    pub const fn limit(self) -> (usize, usize) {
        match self {
            Section::Changed => (5, 400),
            Section::Agreed => (6, 600),
            Section::Tried => (4, 300),
            Section::Open => (4, 240),
            Section::Next => (4, 300),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    Agent,
    Summarizer,
    User,
    Migration,
}

impl Actor {
    fn name(self) -> &'static str {
        match self {
            Actor::Agent => "agent",
            Actor::Summarizer => "summarizer",
            Actor::User => "user",
            Actor::Migration => "migration",
        }
    }
}

/// Who makes an edit: for an agent or a summary the host and the session; `user` carries its own name as the host (`migration` is the actor of a pre-0029 build's seed and is only read).
#[derive(Debug, Clone, Copy)]
pub struct Who<'a> {
    pub actor: Actor,
    pub host: &'a str,
    pub session: Option<&'a str>,
}

impl Who<'static> {
    pub const USER: Who<'static> = Who { actor: Actor::User, host: "user", session: None };}

/// The session behind a goal or an item, when it was written, and the checkpoint a pre-0029 build migrated it from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    pub host: String,
    pub session: Option<String>,
    pub at_ms: i64,
    pub source: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: i64,
    pub section: Section,
    pub text: String,
    pub by: Author,
    /// Its own expiry, `retention.checkpoint` after its last edit; None: it lasts as long as its document.
    pub expires_ms: Option<i64>,
    /// `conflicted` or `drifted` when the item it records is ([`label`]); set only for an answer that shows the entry so.
    pub label: Option<&'static str>,
    /// Who said it (0051 spec 7): `user` when a summary quoted the user's words for it, else `agent`; none for an older entry.
    pub basis: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The id of its work: entries and revisions hang on it.
    pub work: i64,
    pub worktree: String,
    pub project: String,
    pub goal: String,
    pub goal_by: Option<Author>,
    pub goal_expires_ms: Option<i64>,
    pub revision: i64,
    pub base_rev: i64,
    pub updated_ms: i64,
    pub expires_ms: i64,
    /// The host of the last edit; `user` for the user's, `migration` only on a document a pre-0029 build seeded.
    pub host: String,
    /// In section order, then oldest first.
    pub items: Vec<Item>,
    /// Neither `open` nor `next` holds a row: set when read, so an entry an answer leaves out still counts.
    pub none_open: bool,
}

impl Document {
    pub fn is_empty(&self) -> bool {
        self.goal.is_empty() && self.items.is_empty()
    }

    pub fn live(&self, now: i64) -> bool {
        self.expires_ms > now
    }

    /// Takes out what expired by `now`: an expired goal or entry is in no answer and counts toward no limit (0034 spec 7).
    pub fn retain_live(&mut self, now: i64) {
        self.items.retain(|i| i.expires_ms.is_none_or(|e| e > now));
        if self.goal_expires_ms.is_some_and(|e| e <= now) {
            self.goal.clear();
            self.goal_by = None;
        }
    }

    pub fn section(&self, s: Section) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(move |i| i.section == s)
    }

    /// What stands for the work in one line, with its author (0051 spec 2.2): the goal, without one the first `next`, else `open`, else
    /// other entry, cut to 80 characters. None: it holds nothing.
    pub(crate) fn line(&self) -> Option<(String, Option<&Author>)> {
        let entry = [Section::Next, Section::Open].into_iter().find_map(|s| self.section(s).next()).or_else(|| self.items.first());
        let (text, by) = match entry {
            _ if !self.goal.is_empty() => (self.goal.as_str(), self.goal_by.as_ref()),
            Some(i) => (i.text.as_str(), Some(&i.by)),
            None => return None,
        };
        Some((text.chars().take(80).collect(), by))
    }

    /// Empty `open` and `next`: what the document records, not that the work is done.
    pub fn nothing_open(&self) -> bool {
        self.none_open
    }

    /// The distinct (host, session) of the goal and the items that name a session.
    pub fn authors(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = Vec::new();
        for a in self.goal_by.iter().filter(|_| !self.goal.is_empty()).chain(self.items.iter().map(|i| &i.by)) {
            if let Some(s) = &a.session {
                let k = (a.host.clone(), s.clone());
                if !v.contains(&k) {
                    v.push(k);
                }
            }
        }
        v
    }

    /// The head line of the injected form, without the count of other sessions' turns (the injection adds it).
    pub fn head_line(&self) -> String {
        let secs = self.updated_ms.div_euclid(1000).rem_euclid(86_400);
        format!("[Handoff document · {} {:02}:{:02} UTC · {}]", crate::inject::ymd(self.updated_ms), secs / 3600, secs / 60 % 60, self.host)
    }

    /// [`Self::render`] with the injection's count of other sessions' turns at the end of the head line.
    pub fn render_marked(&self, mark: Option<&str>) -> String {
        let head = match (mark, self.head_line().strip_suffix(']')) {
            (Some(m), Some(h)) => format!("{h} · {m}]"),
            _ => self.head_line(),
        };
        let mut out = vec![head];
        if self.nothing_open() {
            out.push("No open or next items.".into());
        }
        if !self.goal.is_empty() {
            out.push(format!("Goal: {}", self.goal));
        }
        for s in Section::ALL {
            let mut it = self.section(s).peekable();
            if it.peek().is_some() {
                out.push(s.label().into());
                // the labels stand before the text: none of them is part of what a model copies
                let mark = |l: Option<&str>| l.map_or_else(String::new, |l| format!(" ({l})"));
                out.extend(it.map(|i| format!("- [{}]{}{} {}", i.id, mark(i.basis.as_deref()), mark(i.label), i.text)));
            }
        }
        out.join("\n")
    }

    /// The form `membaton handoff show` prints and the injection will carry: head line, the line that says nothing is open or next, the goal and the
    /// sections that hold items, each item as `- [id] text`.
    pub fn render(&self) -> String {
        self.render_marked(None)
    }
}

// ---- reads ----

fn author(r: &rusqlite::Row, at: usize) -> rusqlite::Result<Option<Author>> {
    let host: Option<String> = r.get(at)?;
    Ok(host.map(|host| Author { host, session: r.get(at + 1).ok().flatten(), at_ms: r.get(at + 2).unwrap_or(0), source: r.get(at + 3).ok().flatten() }))
}

/// The columns of [`Work::row`], of the table as `h`.
macro_rules! work_cols {
    () => {
        "h.id, h.project_id, h.goal, h.expires_ms, h.revision, h.base_rev, h.worktree_id, h.goal_expires_ms, h.ended_ms, h.ended_by, h.branch, h.host, h.updated_ms, h.done_ms IS NOT NULL"
    };
}

/// The work of a worktree (0050 spec 4.1): the one that is not ended; of several, one that holds something live comes first, then the one
/// with the greatest revision (`?1` the worktree, `?2` `:now`). Pinned so a test can read its plan.
pub const WORK_OF: &str = concat!("SELECT ", work_cols!(), " FROM handoff h
  WHERE h.worktree_id = ?1 AND h.ended_ms IS NULL
  ORDER BY h.expires_ms > ?2 AND (h.goal <> '' AND coalesce(h.goal_expires_ms, h.expires_ms) > ?2
     OR EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND coalesce(i.expires_ms, h.expires_ms) > ?2)) DESC, h.revision DESC
  LIMIT 1");

/// The entries of a work, oldest first. Pinned so a test can read its plan.
pub const ITEMS_OF: &str = "SELECT id, section, text, host, session_id, written_ms, source_memory_id, expires_ms, basis FROM handoff_item WHERE work_id=?1 ORDER BY id";

/// The head of a work: what decides whether it is live and what a list shows of it.
pub(crate) struct Work {
    pub id: i64,
    pub project: String,
    pub goal: String,
    pub expires_ms: i64,
    pub revision: i64,
    pub base_rev: i64,
    pub worktree: String,
    pub goal_expires_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub ended_by: Option<String>,
    pub branch: Option<String>,
    /// The host of the last edit and its time.
    pub host: String,
    pub updated_ms: i64,
    /// A summary said that it is done (0057 spec 4), and nothing has taken that back. It can be live or ended.
    pub done: bool,
}

impl Work {
    pub(crate) fn ended_by_user(&self) -> bool {
        self.ended_by.as_deref() == Some("user")
    }

    pub(crate) fn ended_by_summarizer(&self) -> bool {
        self.ended_by.as_deref() == Some("summarizer")
    }

    /// The goal as far as it has not expired.
    pub(crate) fn live_goal(&self, now: i64) -> &str {
        if self.goal_expires_ms.unwrap_or(self.expires_ms) > now { &self.goal } else { "" }
    }

    fn row(r: &rusqlite::Row) -> rusqlite::Result<Work> {
        Ok(Work {
            id: r.get(0)?,
            project: r.get(1)?,
            goal: r.get(2)?,
            expires_ms: r.get(3)?,
            revision: r.get(4)?,
            base_rev: r.get(5)?,
            worktree: r.get(6)?,
            goal_expires_ms: r.get(7)?,
            ended_ms: r.get(8)?,
            ended_by: r.get(9)?,
            branch: r.get(10)?,
            host: r.get(11)?,
            updated_ms: r.get(12)?,
            done: r.get(13)?,
        })
    }
}

/// [`WORK_OF`], of whatever project: the caller judges that.
pub(crate) fn work_of(conn: &Connection, worktree: &str, now: i64) -> rusqlite::Result<Option<Work>> {
    conn.prepare_cached(WORK_OF)?.query_row(params![worktree, now], Work::row).optional()
}

/// The work of an id, of whatever worktree.
pub(crate) fn head(conn: &Connection, id: i64) -> rusqlite::Result<Option<Work>> {
    conn.prepare_cached(concat!("SELECT ", work_cols!(), " FROM handoff h WHERE h.id = ?1"))?.query_row([id], Work::row).optional()
}

/// Whether `id` is a live work of the project and worktree whose document could be shown now (0055 spec 7): every author of what is live in it
/// is normal by the look that records nothing. No goal and no entry text is read.
pub(crate) fn names_work(conn: &Connection, home: &Path, (project, worktree): (&str, &str), id: i64, now: i64) -> rusqlite::Result<bool> {
    let authors = conn
        .prepare_cached(
            "SELECT h.goal_host, h.goal_session FROM handoff h
              WHERE h.id = ?1 AND h.project_id = ?2 AND h.worktree_id = ?3 AND h.ended_ms IS NULL AND h.expires_ms > ?4
                AND h.goal <> '' AND coalesce(h.goal_expires_ms, h.expires_ms) > ?4
             UNION
             SELECT i.host, i.session_id FROM handoff h JOIN handoff_item i ON i.work_id = h.id
              WHERE h.id = ?1 AND h.project_id = ?2 AND h.worktree_id = ?3 AND h.ended_ms IS NULL AND h.expires_ms > ?4
                AND coalesce(i.expires_ms, h.expires_ms) > ?4",
        )?
        .query_map(params![id, project, worktree, now], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(Option<String>, Option<String>)>>>()?;
    for (host, session) in &authors {
        if let (Some(host), Some(session)) = (host, session)
            && exclusion::peek(conn, home, host, session)? != State::Normal
        {
            return Ok(false);
        }
    }
    Ok(!authors.is_empty())
}

/// The live works of a worktree (0051): not ended, not expired, and holding a goal or an entry; the greatest revision first. At most
/// `limit` of them: 2 says whether none, one or several are live, -1 reads all.
pub(crate) fn live_works(conn: &Connection, project: &str, worktree: &str, now: i64, limit: i64) -> rusqlite::Result<Vec<Work>> {
    conn.prepare_cached(concat!(
        "SELECT ",
        work_cols!(),
        " FROM handoff h WHERE h.worktree_id = ?1 AND h.ended_ms IS NULL AND h.expires_ms > ?2 AND h.project_id = ?3
           AND (h.goal <> '' AND coalesce(h.goal_expires_ms, h.expires_ms) > ?2
             OR EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND coalesce(i.expires_ms, h.expires_ms) > ?2))
         ORDER BY h.revision DESC LIMIT ?4"
    ))?
    .query_map(params![worktree, now, project, limit], Work::row)?
    .collect()
}

/// Of the `live` works the one that a session without a work goes to: the only one, where one that is said to be done does not count (0057 spec 4.6).
pub(crate) fn the_one(live: &[Work]) -> Option<&Work> {
    let mut open = live.iter().filter(|h| !h.done);
    open.next().filter(|_| open.next().is_none())
}

// ---- which works count for a session that is new here (0061 spec 1) ----

/// A session that was looked at and is gone: its host, its id and its last hook then. One of which a hook came since is there again.
pub type Gone = (String, String, i64);

/// What a hook brings to the choice of its session's work (0061 spec 1.6): its own number (`hook_seq`), and the sessions with an open turn that do not
/// hold the work they are on.
#[derive(Debug)]
pub struct Visit {
    pub(crate) seq: i64,
    pub(crate) gone: Vec<Gone>,
}

enum Ask<'a> {
    /// The first answer of a visit: it makes the choice, whichever hook gives it.
    First(&'a [Gone]),
    Later,
    /// The hook is from before the visit, began it, or made its choice: it adds none.
    Made,
}

impl Visit {
    /// The row says since which hook the session is in its worktree and which one made the choice there. In the caller's transaction: a choice that is
    /// not written is still to be made.
    fn ask(&self, conn: &Connection, host: &str, session: &str) -> rusqlite::Result<Ask<'_>> {
        let row: Option<(Option<i64>, Option<i64>)> =
            conn.query_row("SELECT came_seq, chose_seq FROM session WHERE host=?1 AND session_id=?2", [host, session], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        Ok(match row {
            // from before schema 19
            None | Some((None, _)) => Ask::Later,
            Some((Some(came), _)) if self.seq < came => Ask::Made,
            Some((Some(_), None)) => {
                conn.execute("UPDATE session SET chose_seq=?3 WHERE host=?1 AND session_id=?2", params![host, session, self.seq])?;
                Ask::First(&self.gone)
            }
            Some((Some(came), Some(chose))) if self.seq == came || self.seq == chose => Ask::Made,
            Some(_) => Ask::Later,
        })
    }
}

/// Whether the choice of the session's visit is still to be made.
pub(crate) fn is_to_choose(conn: &Connection, host: &str, session: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM session WHERE host=?1 AND session_id=?2 AND came_seq IS NOT NULL AND chose_seq IS NULL)", [host, session], |r| r.get(0))
}

/// So much work on others since its last moment puts a work behind.
pub const BEHIND: i64 = 2 * 3_600_000;
/// The most that lies between two moments as worked: a longer time is a pause.
pub const PAUSE: i64 = 30 * 60_000;
/// The moments of a worktree that are read, from the newest back.
pub const MOMENTS: usize = 2_000;

/// When a work `h` was last written, which stands for its last moment when none is on record.
macro_rules! last_written {
    () => {
        "max(coalesce(h.goal_ms, 0), coalesce((SELECT max(written_ms) FROM handoff_item WHERE work_id = h.id), 0))"
    };
}

/// The last moment of work ?1, or what stands for it, and when it was left. Pinned so a test can read its plan.
pub const LAST_MOMENT: &str = concat!("SELECT coalesce(
      (SELECT max(at) FROM (
         SELECT max(closed_ms) AS at FROM work_turn WHERE work_id = h.id
         UNION ALL SELECT max(closed_ms) FROM turn INDEXED BY turn_closed WHERE work_id = h.id AND closed_ms IS NOT NULL AND coalesce(stop_worktree, worktree_id) = h.worktree_id
         UNION ALL SELECT max(at_ms) FROM handoff_rev INDEXED BY handoff_rev_edit WHERE work_id = h.id AND actor = 'agent' AND wrote = 1
         UNION ALL SELECT h.opened_ms)), ", last_written!(), "), h.left_ms
    FROM handoff h WHERE h.id = ?1");

/// The moments of the works of worktree ?1, ended ones too, from ?2 on, newest first, at most ?4; one after ?3 (`:now`) is at ?3. The joins are held to
/// that order: SQLite would else go through the times of every worktree's works. Pinned as above.
pub const MOMENTS_OF: &str = concat!("SELECT min(at, ?3) AS moment FROM (
      SELECT t.closed_ms AS at FROM handoff h CROSS JOIN work_turn t INDEXED BY work_turn_work WHERE h.worktree_id = ?1 AND t.work_id = h.id AND t.closed_ms >= ?2
      UNION ALL SELECT t.closed_ms FROM handoff h CROSS JOIN turn t INDEXED BY turn_closed
        WHERE h.worktree_id = ?1 AND t.work_id = h.id AND coalesce(t.stop_worktree, t.worktree_id) = h.worktree_id AND t.closed_ms >= ?2
      UNION ALL SELECT r.at_ms FROM handoff h CROSS JOIN handoff_rev r INDEXED BY handoff_rev_edit
        WHERE h.worktree_id = ?1 AND r.work_id = h.id AND r.actor = 'agent' AND r.wrote = 1 AND r.at_ms >= ?2
      UNION ALL SELECT h.opened_ms FROM handoff h WHERE h.worktree_id = ?1 AND h.opened_ms >= ?2
      UNION ALL SELECT ", last_written!(), " FROM handoff h WHERE h.worktree_id = ?1 AND h.opened_ms IS NULL
        AND NOT EXISTS (SELECT 1 FROM work_turn WHERE work_id = h.id)
        AND NOT EXISTS (SELECT 1 FROM turn INDEXED BY turn_closed WHERE work_id = h.id AND closed_ms IS NOT NULL AND coalesce(stop_worktree, worktree_id) = h.worktree_id)
        AND NOT EXISTS (SELECT 1 FROM handoff_rev INDEXED BY handoff_rev_edit WHERE work_id = h.id AND actor = 'agent' AND wrote = 1))
    WHERE at >= ?2 ORDER BY moment DESC LIMIT ?4");

/// Whether [`BEHIND`] was worked since `last`, by the `moments` of the worktree, newest first. One older than as many as are read is behind.
fn behind(moments: &[i64], last: i64) -> bool {
    let since: Vec<i64> = moments.iter().copied().take_while(|m| *m > last).collect();
    since.len() == MOMENTS || since.iter().zip(since.iter().skip(1).chain([&last])).map(|(a, b)| (a - b).min(PAUSE)).sum::<i64>() >= BEHIND
}

/// Which of the `open` works, those that live and are not said to be done, count for a session that is new to the worktree: the only one, and of several
/// each that was neither left nor is behind, or that a session has its turn open on, but for the `gone` ones.
fn those_that_count<'a>(conn: &Connection, worktree: &str, open: &[&'a Work], gone: &[Gone], now: i64) -> rusqlite::Result<Vec<&'a Work>> {
    if open.len() < 2 {
        return Ok(open.to_vec());
    }
    let in_turn: Vec<(Gone, i64)> = conn
        .prepare_cached("SELECT host, session_id, hook_seq, work_id FROM session WHERE worktree_id = ?1 AND turn_open = 1 AND work_id IS NOT NULL")?
        .query_map([worktree], |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let held = |h: &Work| in_turn.iter().any(|(session, work)| *work == h.id && !gone.contains(session));
    let last = open
        .iter()
        .map(|h| conn.prepare_cached(LAST_MOMENT)?.query_row([h.id], |r| Ok((r.get::<_, i64>(0)?.min(now), r.get::<_, Option<i64>>(1)?.map(|l| l.min(now))))))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // from the newest back in growing steps, until two hours were worked, the limit or the oldest candidate is reached
    let (oldest, newest) = last.iter().fold((now, 0), |(o, n), l| (o.min(l.0), n.max(l.0)));
    let mut back = 3 * BEHIND;
    let moments = loop {
        let from = (newest - back).max(oldest);
        let read: Vec<i64> = conn.prepare_cached(MOMENTS_OF)?.query_map(params![worktree, from, now, MOMENTS as i64], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        if from == oldest || read.len() == MOMENTS || behind(&read, from) {
            break read;
        }
        back *= 4;
    };
    let counts = |(h, (last, left)): &(&&Work, &(i64, Option<i64>))| held(h) || left.is_none_or(|l| l < *last) && !behind(&moments, *last);
    Ok(open.iter().zip(&last).filter(counts).map(|(h, _)| *h).collect())
}

/// The id of the work that counts alone, for the load test of what the choice reads.
#[doc(hidden)]
pub fn counting_work(conn: &Connection, project: &str, worktree: &str, now: i64) -> rusqlite::Result<Option<i64>> {
    let live = live_works(conn, project, worktree, now, -1)?;
    let found = those_that_count(conn, worktree, &live.iter().filter(|h| !h.done).collect::<Vec<_>>(), &[], now)?;
    Ok(found.first().filter(|_| found.len() == 1).map(|h| h.id))
}

/// A session went from `work` to another one at `at`: the latest stays. One that the user ended has nobody on it who could leave it.
pub(crate) fn note_left(conn: &Connection, work: i64, at: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE handoff SET left_ms = max(coalesce(left_ms, ?2), ?2) WHERE id = ?1 AND ended_by IS NOT 'user'", [work, at])?;
    Ok(())
}

/// `work` was opened by its number or restored: it counts again.
pub(crate) fn note_opened(conn: &Connection, work: i64, now: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE handoff SET opened_ms = ?2, left_ms = NULL WHERE id = ?1", [work, now])?;
    Ok(())
}

// ---- which work a session belongs to (0051 spec 1) ----

/// The work a session's row holds, also one the user ended.
pub(crate) fn session_work(conn: &Connection, host: &str, session: &str) -> rusqlite::Result<Option<Work>> {
    conn.prepare_cached(concat!("SELECT ", work_cols!(), " FROM session s JOIN handoff h ON h.id = s.work_id WHERE s.host = ?1 AND s.session_id = ?2"))?
        .query_row([host, session], Work::row)
        .optional()
}

/// The work a session is bound to; none: it is unbound (spec 1.2).
pub(crate) fn bound(conn: &Connection, host: &str, session: &str) -> rusqlite::Result<Option<Work>> {
    Ok(session_work(conn, host, session)?.filter(|w| !w.ended_by_user()))
}

/// Puts a session on a work; a change sets what it has seen of a document to nothing (spec 1.5).
pub(crate) fn set_work(conn: &Connection, host: &str, session: &str, work: Option<i64>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE session SET work_id=?3, doc_seen=0, doc_served=0, doc_owed=0 WHERE host=?1 AND session_id=?2 AND work_id IS NOT ?3",
        params![host, session, work],
    )?;
    Ok(())
}

/// The session's open and waiting turns of this worktree that have no work get this one (spec 1.1.3), to which they come now, a closed one
/// too (0057).
fn give_turns(conn: &Connection, ses: &Session, work: i64, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE turn SET work_id=?4, work_ms=?5 WHERE host=?1 AND session_id=?2 AND worktree_id=?3 AND work_id IS NULL",
        params![ses.host.as_str(), ses.session_id, ses.worktree_id, work, now],
    )?;
    Ok(())
}

/// The session that a Claude start after `/clear` follows, with its work: the newest other one of its process and worktree alone, so where it
/// gives nothing no older one takes its place.
pub(crate) fn before_clear(conn: &Connection, ses: &Session) -> rusqlite::Result<Option<(String, Option<i64>)>> {
    let (Host::Claude, Some(pid), Some(ct)) = (ses.host, ses.host_pid, ses.host_ctime) else { return Ok(None) };
    conn.query_row(
        "SELECT session_id, work_id FROM session WHERE host='claude' AND host_pid=?1 AND host_ctime=?2 AND session_id<>?3 AND worktree_id=?4
          ORDER BY hook_seq DESC LIMIT 1",
        params![pid, ct, ses.session_id, ses.worktree_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// Binds a session that has no work, by evidence only (spec 1.1): in Claude after `/clear` the work of the session before it in the same
/// process and worktree when that is live, else the one live work of the worktree when there is exactly one; by the first answer of a `visit` here, of
/// several the one that counts (0061 spec 1). A session with memory off or unreadable gets none and gives none, and so does one that a later hook
/// took to another worktree. True when the session got a work, whose document it is then owed, whoever wrote it. The caller's transaction.
pub(crate) fn bind_session(conn: &Connection, home: &Path, ses: &Session, after_clear: bool, visit: Option<&Visit>, w: i64) -> rusqlite::Result<bool> {
    let now = policy::rule_now(conn, w)?;
    let (host, sid) = (ses.host.as_str(), ses.session_id.as_str());
    let here: Option<bool> =
        conn.query_row("SELECT worktree_id=?3 AND project_id=?4 FROM session WHERE host=?1 AND session_id=?2", params![host, sid, ses.worktree_id, ses.project_id], |r| r.get(0)).optional()?;
    if here == Some(false) {
        return Ok(false);
    }
    let on = bound(conn, host, sid)?.is_some();
    if !on && exclusion::state(conn, home, host, sid)? != State::Normal {
        return Ok(false);
    }
    let new = match visit.map(|v| v.ask(conn, host, sid)).transpose()? {
        Some(Ask::First(gone)) => Some(gone),
        Some(Ask::Later) | None => None,
        Some(Ask::Made) => return Ok(false),
    };
    if on {
        return Ok(false);
    }
    let mut live = live_works(conn, &ses.project_id, &ses.worktree_id, now, -1)?;
    let put = |work: i64| -> rusqlite::Result<()> {
        set_work(conn, host, sid, Some(work))?;
        conn.execute("UPDATE session SET doc_owed=1 WHERE host=?1 AND session_id=?2", [host, sid])?;
        Ok(())
    };
    if after_clear
        && let Some((other, Some(work))) = before_clear(conn, ses)?
        && live.iter().any(|w| w.id == work)
        && exclusion::state(conn, home, host, &other)? == State::Normal
    {
        put(work)?;
        return Ok(true);
    }
    let (work, only) = loop {
        let open: Vec<&Work> = live.iter().filter(|h| !h.done).collect();
        let fit = match new {
            Some(gone) => those_that_count(conn, &ses.worktree_id, &open, gone, now)?,
            None if open.len() > 1 => return Ok(false),
            None => open.clone(),
        };
        // the look at its authors takes what a session wrote whose memory is off, also when only its marker says so: what lives and counts is then
        // judged anew. Two that stay are enough to know that none is alone
        for h in fit.iter().take(2) {
            read_work(conn, home, h.id, w)?;
        }
        let now_live = live_works(conn, &ses.project_id, &ses.worktree_id, now, -1)?;
        if now_live.iter().map(|h| (h.id, h.revision)).eq(live.iter().map(|h| (h.id, h.revision))) {
            let [one] = fit[..] else { return Ok(false) };
            break (one.id, open.len() == 1);
        }
        live = now_live;
    };
    put(work)?;
    // turns from an earlier time here are of the other works or of none (0061 spec 1.6)
    if only {
        give_turns(conn, ses, work, now)?;
    }
    Ok(true)
}

/// The `meta` key that says the sessions from before have been bound.
pub const BOUND_KEY: &str = "work_bound";

/// Sessions from before are bound once, before this build first serves (spec 1.3): a session, and each of its open and waiting turns, gets
/// the work of its worktree when that has the revision the session has seen or one that names the session. The marks stay.
pub fn bind_older(conn: &mut Connection, home: &Path) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if crate::db::meta_get(&tx, BOUND_KEY)?.is_some() {
        return Ok(());
    }
    let now = policy::rule_now(&tx, policy::wall_ms())?;
    type Row = (String, String, String, String, i64);
    let places: Vec<Row> = tx
        .prepare(
            "SELECT host, session_id, worktree_id, project_id, doc_seen FROM session
             UNION SELECT s.host, s.session_id, t.worktree_id, s.project_id, s.doc_seen FROM turn t JOIN session s ON s.host = t.host AND s.session_id = t.session_id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    for (host, sid, worktree, project, seen) in places {
        let Some(work) = work_of(&tx, &worktree, now)?.filter(|w| w.project == project) else { continue };
        let theirs: bool = tx.query_row(
            "SELECT (?2 > 0 AND (?2 = ?5 OR EXISTS(SELECT 1 FROM handoff_rev WHERE work_id=?1 AND revision=?2)))
                 OR EXISTS(SELECT 1 FROM handoff_rev WHERE work_id=?1 AND host=?3 AND session_id=?4)",
            params![work.id, seen, host, sid, work.revision],
            |r| r.get(0),
        )?;
        if !theirs || exclusion::state(&tx, home, &host, &sid)? != State::Normal {
            continue;
        }
        tx.execute("UPDATE session SET work_id=?4 WHERE host=?1 AND session_id=?2 AND worktree_id=?3", params![host, sid, worktree, work.id])?;
        tx.execute("UPDATE turn SET work_id=?4 WHERE host=?1 AND session_id=?2 AND worktree_id=?3 AND work_id IS NULL", params![host, sid, worktree, work.id])?;
    }
    tx.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [BOUND_KEY])?;
    tx.commit()
}

/// Tests only: the document of the worktree, checked against its project, expired or not. It is judged as of no moment, so of several works
/// one that holds anything comes first; the product reads with its `:now` ([`load_at`]).
#[doc(hidden)]
pub fn load(conn: &Connection, project: &str, worktree: &str) -> rusqlite::Result<Option<Document>> {
    load_at(conn, project, worktree, i64::MIN)
}

/// [`load`], the work chosen as of `now`.
pub(crate) fn load_at(conn: &Connection, project: &str, worktree: &str, now: i64) -> rusqlite::Result<Option<Document>> {
    let Some(work) = work_of(conn, worktree, now)?.filter(|w| w.project == project) else { return Ok(None) };
    load_work(conn, work.id)
}

/// The document of a work, expired or not; the caller has checked that the work is the one it means.
pub(crate) fn load_work(conn: &Connection, work: i64) -> rusqlite::Result<Option<Document>> {
    let head = conn
        .query_row(
            "SELECT goal, goal_host, goal_session, goal_ms, goal_source, revision, base_rev, updated_ms, expires_ms, host, goal_expires_ms, lapsed, worktree_id, project_id
               FROM handoff WHERE id=?1",
            [work],
            |r| {
                Ok((r.get::<_, String>(0)?, author(r, 1)?, r.get::<_, i64>(5)?, r.get::<_, i64>(6)?, r.get::<_, i64>(7)?, r.get::<_, i64>(8)?, r.get::<_, String>(9)?, r.get(10)?, r.get::<_, bool>(11)?, r.get::<_, String>(12)?, r.get::<_, String>(13)?))
            },
        )
        .optional()?;
    let Some((goal, goal_by, revision, base_rev, updated_ms, expires_ms, host, goal_expires_ms, lapsed, worktree, project)) = head else { return Ok(None) };
    let mut st = conn.prepare_cached(ITEMS_OF)?;
    let mut items: Vec<Item> = st
        .query_map([work], |r| {
            Ok(Item {
                id: r.get(0)?,
                section: Section::parse(&r.get::<_, String>(1)?).unwrap_or(Section::Changed),
                text: r.get(2)?,
                by: Author { host: r.get(3)?, session: r.get(4)?, at_ms: r.get(5)?, source: r.get(6)? },
                expires_ms: r.get(7)?,
                label: None,
                basis: r.get(8)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    items.sort_by_key(|i| Section::ALL.iter().position(|s| *s == i.section));
    // an open or next row, expired ones too, and one prune has deleted since the last clear or restart keep the line away
    let none_open = !lapsed && !items.iter().any(|i| matches!(i.section, Section::Open | Section::Next));
    Ok(Some(Document { work, worktree, project, goal, goal_by, goal_expires_ms, revision, base_rev, updated_ms, expires_ms, host, items, none_open }))
}

/// Where the last writer of the worktree's document stopped (0044 spec 3): the branch and HEAD stored at the Stop of the last closed turn of
/// the session behind its newest edit by a summary or an agent, a cut by an item write included. None when that is not known: no such edit,
/// one of the receiver itself, a turn open, a turn closed by the idle check (its `stop_seq` is newer than every hook's), a Stop in another
/// worktree or with no branch and HEAD, or a writer whose memory state is not normal.
pub fn writer_stop(conn: &Connection, home: &Path, worktree: &str, receiver: (&str, &str)) -> rusqlite::Result<Option<GitState>> {
    let Some(work) = bound(conn, receiver.0, receiver.1)? else { return Ok(None) };
    let found: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT s.host, s.session_id, s.stop_branch, s.stop_head
               FROM (SELECT host, session_id FROM handoff_rev WHERE work_id = ?2 AND actor IN ('agent', 'summarizer') ORDER BY revision DESC LIMIT 1) r
               JOIN session s ON s.host = r.host AND s.session_id = r.session_id
              WHERE s.turn_open = 0 AND s.stop_seq <= s.hook_seq AND s.stop_worktree = ?1 AND s.stop_branch IS NOT NULL AND s.stop_head IS NOT NULL",
            params![worktree, work.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((host, session, branch, head)) = found else { return Ok(None) };
    if (host.as_str(), session.as_str()) == receiver || exclusion::peek(conn, home, &host, &session)? != State::Normal {
        return Ok(None);
    }
    Ok(Some(GitState { branch, head_sha: Some(head) }))
}

/// Takes the entries of conflicted or drifted items out of a document an answer injects (0034 spec 7); true when any went. A left-out
/// entry still counts as an open or next one.
pub fn leave_out(conn: &Connection, d: &mut Document, now: i64, drifted: Option<&HashSet<i64>>) -> rusqlite::Result<bool> {
    let before = d.items.len();
    let mut kept = Vec::with_capacity(before);
    for i in std::mem::take(&mut d.items) {
        if !match i.by.source {
            Some(s) => policy::left_out(conn, s, now, drifted)?,
            None => false,
        } {
            kept.push(i);
        }
    }
    d.items = kept;
    Ok(d.items.len() < before)
}

/// Marks the entries of conflicted or drifted items, as `handoff_edit` and `handoff show` present them (0034 spec 7).
pub fn label(conn: &Connection, d: &mut Document, now: i64, drifted: &HashSet<i64>) -> rusqlite::Result<()> {
    for i in &mut d.items {
        let Some(s) = i.by.source else { continue };
        let conflicted = policy::item_meta(conn, s, now).optional()?.is_some_and(|m| m.conflicts_with.is_some());
        i.label = if conflicted { Some("conflicted") } else { drifted.contains(&s).then_some("drifted") };
    }
    Ok(())
}

/// Entries that say an item's title or body in its words record it (0034 spec 7): called where the item is written.
pub(crate) fn link_item(conn: &Connection, project: &str, id: i64, title: &str, body: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE handoff_item SET source_memory_id = ?1 WHERE source_memory_id IS NULL AND text IN (?3, ?4)
           AND work_id IN (SELECT id FROM handoff WHERE project_id = ?2)",
        params![id, project, title, body],
    )?;
    Ok(())
}

/// The live item whose title or body is `text`, through the two indexes made for it: what an entry written with those words records.
fn equal_item(conn: &Connection, project: &str, text: &str, now: i64) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached(
        "SELECT id FROM memory INDEXED BY item_title WHERE project_id = ?1 AND title = ?2 AND kind <> 'checkpoint' AND state = 'active' AND expires_ms > ?3
         UNION ALL
         SELECT id FROM memory INDEXED BY item_body WHERE project_id = ?1 AND substr(body, 1, 64) = substr(?2, 1, 64) AND body = ?2
           AND kind <> 'checkpoint' AND state = 'active' AND expires_ms > ?3
         LIMIT 1",
    )?
    .query_row(params![project, text, now], |r| r.get(0))
    .optional()
}

/// Whether a live item holds an entry (0044 spec 2.1): the item it records is live, or a live item says it in these words.
pub(crate) fn item_holds(conn: &Connection, project: &str, source: Option<i64>, text: &str, now: i64) -> rusqlite::Result<bool> {
    if let Some(id) = source
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM memory WHERE id = ?1 AND project_id = ?2 AND kind <> 'checkpoint' AND state = 'active' AND expires_ms > ?3)",
            params![id, project, now],
            |r| r.get(0),
        )?
    {
        return Ok(true);
    }
    Ok(equal_item(conn, project, text, now)?.is_some())
}

/// An agent's added text may name the item it restates: `mem:<id> ` before it. The mark is not part of the text. Digits too large for an
/// id name no item (-1), so the edit is refused rather than the mark stored.
fn named(text: &str) -> (Option<i64>, &str) {
    match text.strip_prefix("mem:").and_then(|r| r.split_once(' ')) {
        Some((id, rest)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => (Some(id.parse().unwrap_or(-1)), rest),
        _ => (None, text),
    }
}

/// An added text copied with its document line's label: one leading "(user) " or "(agent) " is no part of it (0051 spec 7). Each writer's
/// text passes here once.
pub(crate) fn unlabelled(text: &str) -> &str {
    text.strip_prefix("(user) ").or_else(|| text.strip_prefix("(agent) ")).unwrap_or(text)
}

/// The items the entries of a document record.
pub fn sources(d: &Document) -> impl Iterator<Item = i64> + '_ {
    d.items.iter().filter_map(|i| i.by.source)
}

/// The live document (an expired one is hidden), empty or not, with what is live of it.
pub fn get(conn: &Connection, project: &str, worktree: &str, now: i64) -> rusqlite::Result<Option<Document>> {
    Ok(shown(load_at(conn, project, worktree, now)?, now))
}

/// [`get`] of one work.
pub(crate) fn get_work(conn: &Connection, work: i64, now: i64) -> rusqlite::Result<Option<Document>> {
    Ok(shown(load_work(conn, work)?, now))
}

fn shown(d: Option<Document>, now: i64) -> Option<Document> {
    d.filter(|d| d.live(now)).map(|mut d| {
        d.retain_live(now);
        d
    })
}

/// What a read that judges the authors finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// The live document as it stands once every author is known to be normal (None: absent or expired).
    Doc(Option<Box<Document>>),
    /// An author's state cannot be established: the whole document is withheld, nothing is deleted and nothing counts as delivered.
    Withheld,
}

/// The author-state gate (0028 spec 1): the live document after the exclusion state of each distinct author is looked at (at most
/// `MAX_AUTHORS`). An author found excluded (its marker adopted by the look, or its durable record) has its goal and items deleted and the
/// document is read again from what remains; when any author's state cannot be established the whole document is withheld.
pub fn read(conn: &Connection, home: &Path, project: &str, worktree: &str, w: i64) -> rusqlite::Result<Read> {
    judged_read(conn, home, w, &|now| get(conn, project, worktree, now))
}

/// [`read`] of one work.
pub(crate) fn read_work(conn: &Connection, home: &Path, work: i64, w: i64) -> rusqlite::Result<Read> {
    judged_read(conn, home, w, &|now| get_work(conn, work, now))
}

fn judged_read(conn: &Connection, home: &Path, w: i64, get: &dyn Fn(i64) -> rusqlite::Result<Option<Document>>) -> rusqlite::Result<Read> {
    for _ in 0..=MAX_AUTHORS {
        let now = policy::clock(conn, w)?.now;
        let Some(doc) = get(now)? else { return Ok(Read::Doc(None)) };
        let (mut off, mut unsure) = (Vec::new(), false);
        for (host, session) in doc.authors() {
            match exclusion::state(conn, home, &host, &session)? {
                State::Normal => {}
                State::Off => off.push((host, session)),
                State::Unsure => unsure = true,
            }
        }
        if unsure {
            return Ok(Read::Withheld);
        }
        if off.is_empty() {
            return Ok(Read::Doc(Some(Box::new(doc))));
        }
        for (host, session) in off {
            cut(conn, &Within::Everywhere, &Cut::Author(&host, &session), &Who::USER, recorded_retention(conn)?, w)?;
        }
    }
    Ok(Read::Withheld)
}

/// [`read`] again, after the cited files were read without the connection (0034 spec 5): what a forget or a switched-off author cut meanwhile
/// is gone from `d`, and it keeps only entries the first read held, whose items are the ones recorded as shown. False: it is withheld now.
pub fn reread(conn: &Connection, home: &Path, d: &mut Document, w: i64) -> rusqlite::Result<bool> {
    let held: HashSet<i64> = d.items.iter().map(|i| i.id).collect();
    match read_work(conn, home, d.work, w)? {
        Read::Withheld => return Ok(false),
        Read::Doc(Some(mut now)) => {
            now.items.retain(|i| held.contains(&i.id));
            now.revision = d.revision;
            *d = *now;
        }
        Read::Doc(None) => {
            d.goal.clear();
            d.items.clear();
        }
    }
    Ok(true)
}

// ---- what is shown of a work outside its document (0051 spec 2.2, 2.3, 2.5, 3) ----

/// The most works a list names.
const LISTED: usize = 5;

/// A work's one text, its author (host, session) and the item it records.
pub(crate) type Headline = (String, (String, String), Option<i64>);

/// The one text that stands for a work: its goal, without one the first `next`, else `open`, else other entry, cut to 80 characters, with
/// its author. An entry of a conflicted or drifted item is not used, and the author passes the look at its memory state: an excluded one's
/// text is cut and the next one stands, an unknown one leaves the work without a text. With the text go its author and the item it records.
pub(crate) fn headline(conn: &Connection, home: &Path, work: i64, drifted: Option<&HashSet<i64>>, w: i64) -> rusqlite::Result<Option<Headline>> {
    for _ in 0..=MAX_AUTHORS {
        let now = policy::clock(conn, w)?.now;
        let Some(mut d) = load_work(conn, work)? else { return Ok(None) };
        d.retain_live(now);
        leave_out(conn, &mut d, now, drifted)?;
        let Some((text, by)) = d.line() else { return Ok(None) };
        let source = by.and_then(|a| a.source);
        let Some((host, Some(session))) = by.map(|a| (a.host.clone(), a.session.clone())) else { return Ok(Some((text, Default::default(), source))) };
        match exclusion::state(conn, home, &host, &session)? {
            State::Normal => return Ok(Some((text, (host, session), source))),
            State::Unsure => return Ok(None),
            State::Off => {
                cut(conn, &Within::Everywhere, &Cut::Author(&host, &session), &Who::USER, recorded_retention(conn)?, w)?;
            }
        }
    }
    Ok(None)
}

/// The items the entries of a worktree's works record: what a caller checks for drift before it makes a list.
pub(crate) fn work_sources(conn: &Connection, worktree: &str) -> rusqlite::Result<Vec<i64>> {
    conn.prepare_cached(
        "SELECT DISTINCT i.source_memory_id FROM handoff h JOIN handoff_item i ON i.work_id = h.id
          WHERE h.worktree_id = ?1 AND i.source_memory_id IS NOT NULL",
    )?
    .query_map([worktree], |r| r.get(0))?
    .collect()
}

/// The list of the live works of a worktree.
#[derive(Debug, Default, Clone)]
pub struct Listing {
    pub lines: Vec<String>,
    /// Live works without a line.
    pub more: usize,
    /// The authors of the texts in the lines, for the second look.
    pub authors: Vec<(String, String)>,
    /// The item each line's text records, in the order of the lines.
    pub items: Vec<Option<i64>>,
}

pub const LIST_HEAD: &str = "Works live here. To go on with the user's one, call handoff_edit with its id as `work`; ask when in doubt.";
/// Before the lines of the other works under a document (0061 spec 3).
pub const OTHERS_HEAD: &str = "Other live works here. If the user means one of these, call handoff_edit with its id as `work`.";

impl Listing {
    /// The items the list gives: those of the lines left, which a budget takes from the last.
    pub fn sources(&self) -> impl Iterator<Item = i64> + '_ {
        self.items.iter().take(self.lines.len()).filter_map(|i| *i)
    }

    pub fn render(&self) -> String {
        let mut out = vec![LIST_HEAD.to_string()];
        out.extend(self.lines.iter().cloned());
        if self.more > 0 {
            out.push(format!("{} more", self.more));
        }
        out.join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.more == 0
    }

    /// The works beside a document: their lines, or how many there are when none has a line or room, and what lists them all.
    pub fn render_beside(&self) -> String {
        if self.lines.is_empty() {
            let by = if self.more > LISTED { "`membaton handoff list` shows all" } else { "handoff_edit without arguments lists them" };
            return format!("Other live works here: {}. {by}.", self.more);
        }
        let more = (self.more > 0).then(|| format!("{} more: `membaton handoff list` shows all.", self.more));
        [OTHERS_HEAD.to_string()].into_iter().chain(self.lines.iter().cloned()).chain(more).collect::<Vec<_>>().join("\n")
    }

    /// The last line goes: its work is one more without a line. False when there is none.
    pub fn reduce(&mut self) -> bool {
        let gone = self.lines.pop().is_some();
        self.more += usize::from(gone);
        gone
    }
}

/// The list of spec 2.2, without the work `except`; `branch` is the present one, when known.
#[allow(clippy::too_many_arguments)]
pub(crate) fn listing(conn: &Connection, home: &Path, project: &str, worktree: &str, except: Option<i64>, branch: Option<&str>, drifted: Option<&HashSet<i64>>, w: i64) -> rusqlite::Result<Listing> {
    listing_of(conn, home, (project, worktree), except, branch, drifted, LISTED, w)
}

/// [`listing`] with at most `max` lines.
#[allow(clippy::too_many_arguments)]
fn listing_of(conn: &Connection, home: &Path, (project, worktree): (&str, &str), except: Option<i64>, branch: Option<&str>, drifted: Option<&HashSet<i64>>, max: usize, w: i64) -> rusqlite::Result<Listing> {
    let now = policy::clock(conn, w)?.now;
    let (live, shown) = headlines(conn, home, (project, worktree), except, drifted, max, w)?;
    let mut l = Listing::default();
    for (h, (text, author, source)) in shown {
        l.items.push(source);
        let other = h.branch.as_deref().filter(|b| branch.is_some_and(|now| now != *b));
        let on = other.map_or_else(String::new, |b| format!(", branch {}", b.chars().take(40).collect::<String>()));
        let done = if h.done { " (said to be done)" } else { "" };
        l.lines.push(format!("- {}: {text} ({}, {} ago{on}){done}", h.id, h.host, age(now - h.updated_ms)));
        if !author.1.is_empty() && !l.authors.contains(&author) {
            l.authors.push(author);
        }
    }
    l.more = live.saturating_sub(l.lines.len());
    Ok(l)
}

/// The live works of a worktree without `except`, greatest revision first: how many there are, and at most `max` of them with the text that
/// stands for each.
pub(crate) fn headlines(conn: &Connection, home: &Path, (project, worktree): (&str, &str), except: Option<i64>, drifted: Option<&HashSet<i64>>, max: usize, w: i64) -> rusqlite::Result<(usize, Vec<(Work, Headline)>)> {
    let now = policy::clock(conn, w)?.now;
    let read = || -> rusqlite::Result<Vec<Work>> { Ok(live_works(conn, project, worktree, now, -1)?.into_iter().filter(|h| Some(h.id) != except).collect()) };
    let mut shown = Vec::new();
    for h in read()? {
        if shown.len() == max {
            break;
        }
        if let Some(line) = headline(conn, home, h.id, drifted, w)? {
            shown.push((h, line));
        }
    }
    // counted after the looks: one at an author may have cut the last text of any work, which then lives no more
    Ok((read()?.len(), shown))
}

fn age(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    match minutes {
        0..60 => format!("{minutes}m"),
        60..2880 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

/// The day prune deletes an ended work (0051 spec 6.2): `grace` after its expiry or its end, whichever comes first.
pub(crate) fn last_day(h: &Work, grace: i64) -> i64 {
    h.ended_ms.unwrap_or(h.expires_ms).min(h.expires_ms).saturating_add(grace)
}

/// `membaton handoff list` (0051 spec 10.1): every live work of the worktree, then the ended ones with who ended them and their last day,
/// which `day` writes. Texts pass the gates of the list of spec 2.2; an ended work without one that may be shown is named by its id.
/// Their authors are looked at again after the last line (2.5), and the list is built again when one is no longer normal.
#[allow(clippy::too_many_arguments)]
pub(crate) fn command_list(conn: &Connection, home: &Path, (project, worktree): (&str, &str), branch: Option<&str>, drifted: &HashSet<i64>, grace: i64, day: &dyn Fn(i64) -> String, after: &dyn Fn(), w: i64) -> rusqlite::Result<String> {
    'built: loop {
        let live = listing_of(conn, home, (project, worktree), None, branch, Some(drifted), usize::MAX, w)?;
        let (mut lines, mut authors) = (live.lines, live.authors);
        if live.more > 0 {
            lines.push(format!("{} more", live.more));
        }
        let ended: Vec<i64> = conn
            .prepare("SELECT id FROM handoff WHERE worktree_id=?1 AND project_id=?2 AND ended_ms IS NOT NULL ORDER BY ended_ms DESC, id")?
            .query_map([worktree, project], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in ended {
            let (text, author) = headline(conn, home, id, Some(drifted), w)?.map_or_else(Default::default, |(text, author, _)| (format!(" {text}"), author));
            if !author.1.is_empty() {
                authors.push(author);
            }
            // read after the headline, which may have cut an excluded author's text
            let Some(h) = head(conn, id)? else { continue };
            lines.push(format!("- {id}:{text} ({}, last day {})", ended_by(&h), day(last_day(&h, grace))));
        }
        after();
        // an author found excluded or unreadable has no line in the next build, so this ends
        for (host, session) in &authors {
            if exclusion::state(conn, home, host, session)? != State::Normal {
                continue 'built;
            }
        }
        return Ok(if lines.is_empty() { "No work in this worktree.".into() } else { lines.join("\n") });
    }
}

/// Who ended an ended work, in the command's words.
pub(crate) fn ended_by(h: &Work) -> &'static str {
    if h.ended_by_user() { "ended by the user" } else { "ended by its summary" }
}

// ---- edits ----

/// What the caller asks for; `remove` first, then `goal` (empty keeps it; the summarizer's `Some("")` ends it), then `add` in order.
#[derive(Debug, Clone, Default)]
pub struct Edit<'a> {
    pub goal: Option<&'a str>,
    pub add: Vec<(Section, &'a str)>,
    pub remove: Vec<i64>,
    pub event_id: Option<&'a str>,
}

impl Edit<'_> {
    pub fn is_empty(&self) -> bool {
        self.goal.is_none_or(str::is_empty) && self.add.is_empty() && self.remove.is_empty()
    }
}

/// What every edit needs besides the request: the redaction token, the language rule (checked for an agent only) and the
/// retention of a document in milliseconds (`retention.checkpoint`).
#[derive(Debug, Clone, Copy)]
pub struct Ctx<'a> {
    pub token: Option<&'a str>,
    pub language: Option<&'a Language>,
    pub retention_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Applied as this revision.
    Applied { revision: i64 },
    /// The edit changed nothing (an event key, if any, is recorded), or asked for nothing.
    Unchanged,
    /// The same event key with the same payload: nothing applied, the current document returned.
    Replayed,
    /// The same event key with another payload: nothing changed.
    Conflict,
    Rejected(String),
    /// A goal, item or section over its limit; nothing was stored.
    TooLong(Vec<Excess>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edited {
    pub outcome: Outcome,
    /// The live document after the edit (None: absent or expired, or the edit was rejected).
    pub doc: Option<Document>,
    /// The work the edit went into or read (None: there is none, or the edit was refused).
    pub work: Option<i64>,
}

/// Keeps the `agreed` texts that leave a work, each with the sequence at the time, so that no summary adds one again (U285). Table and
/// trigger are temporary: the database file gets none of it, and a new daemon starts without.
pub(crate) fn watch_removed(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "PRAGMA temp_store=MEMORY;
         CREATE TEMP TABLE agreed_gone(work_id INTEGER NOT NULL, seq INTEGER NOT NULL, text TEXT NOT NULL);
         CREATE TEMP TRIGGER agreed_leaves AFTER DELETE ON main.handoff_item WHEN OLD.section = 'agreed' BEGIN
           INSERT INTO agreed_gone VALUES (OLD.work_id, (SELECT CAST(v AS INTEGER) FROM meta WHERE k = 'next_seq'), OLD.text);
           DELETE FROM agreed_gone WHERE rowid <= last_insert_rowid() - 200;
         END",
    )
}

/// The `agreed` texts that left `work` after the sequence `since`.
pub(crate) fn removed_agreed(conn: &Connection, work: i64, since: i64) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached("SELECT text FROM agreed_gone WHERE work_id = ?1 AND seq > ?2")?.query_map([work, since], |r| r.get(0))?.collect()
}

/// The stored form of a piece of text: sanitized to one line, then redacted (what `edit` compares and stores).
pub fn stored(s: &str, token: Option<&str>) -> String {
    red(&clean(s), token)
}

fn red(s: &str, token: Option<&str>) -> String {
    redact::redact(s, &Opts { entropy: true, daemon_token: token })
}

/// One line of stored text before redaction: LF becomes a space, then the characters section 8 removes go and the text is NFC.
fn clean(s: &str) -> String {
    sanitize::sanitize(&s.replace('\n', " "), false)
}

#[derive(Default)]
struct Flags {
    removed: bool,
    goal_changed: bool,
    cleared: bool,
    /// It put something in: without that a revision is no moment of the work (0061 spec 1.1).
    wrote: bool,
}

fn record(conn: &Connection, work: i64, who: &Who, rev: i64, f: &Flags, now: i64) -> rusqlite::Result<()> {
    let by = matches!(who.actor, Actor::Agent | Actor::Summarizer);
    conn.execute(
        "INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, removed, goal_changed, cleared, at_ms, wrote) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![work, rev, who.actor.name(), by.then_some(who.host), if by { who.session } else { None }, f.removed, f.goal_changed, f.cleared, now, f.wrote],
    )?;
    Ok(())
}

/// When what an edit says happened (0057 spec 1.1), as (time, number), compared in that order: of a summary the close time and number of the
/// group's last turn, of an edit of an agent or the user its time and revision.
pub(crate) type Position = (i64, i64);

/// The same words said again raise the position of the entries and, when `goal`, of the goal of `work` to `at`, never lower it. What has none
/// yet counts by its time and its id or the work's revision.
pub(crate) fn raise(conn: &Connection, work: i64, entries: &[i64], goal: bool, at: Position) -> rusqlite::Result<()> {
    for id in entries {
        conn.execute(
            "UPDATE handoff_item SET pos_ms=?3, pos=?4 WHERE id=?1 AND work_id=?2 AND (coalesce(pos_ms, written_ms), coalesce(pos, id)) < (?3, ?4)",
            params![id, work, at.0, at.1],
        )?;
    }
    if goal {
        conn.execute(
            "UPDATE handoff SET goal_pos_ms=?2, goal_pos=?3 WHERE id=?1 AND goal<>'' AND (coalesce(goal_pos_ms, goal_ms, 0), coalesce(goal_pos, revision)) < (?2, ?3)",
            params![work, at.0, at.1],
        )?;
    }
    Ok(())
}

/// A summary at `at` was applied to `work`: the latest one stays on record.
pub(crate) fn note_applied(conn: &Connection, work: i64, at: Position) -> rusqlite::Result<()> {
    conn.execute("UPDATE handoff SET applied_ms=?2, applied=?3 WHERE id=?1 AND (applied_ms IS NULL OR (applied_ms, applied) < (?2, ?3))", params![work, at.0, at.1])?;
    Ok(())
}

/// What a goal that is deleted leaves: the columns of its author, times and source empty, and its position, also the one that a goal without
/// one counted by (0057 spec 1.3). Read before the revision of the deletion is written.
macro_rules! no_goal {
    () => {
        "goal='', goal_host=NULL, goal_session=NULL, goal_ms=NULL, goal_source=NULL, goal_expires_ms=NULL,
         goal_pos_ms = CASE WHEN goal<>'' THEN coalesce(goal_pos_ms, goal_ms, 0) ELSE goal_pos_ms END,
         goal_pos = CASE WHEN goal<>'' THEN coalesce(goal_pos, revision) ELSE goal_pos END"
    };
}

/// The columns of a work that is not said to be done (0057 spec 4).
macro_rules! no_mark {
    () => {
        "done_ms=NULL, done_pos=NULL, done_host=NULL, done_session=NULL"
    };
}

/// What an edit that passed every check writes.
struct Change {
    /// None: the edit's own time and revision.
    at: Option<Position>,
    /// Delete the goal and every item first and start at this revision (an edit to an expired document).
    restart: bool,
    remove: Vec<i64>,
    goal: Option<(String, Author)>,
    end_goal: bool,
    /// The edit brings a work that a summary ended back.
    back: bool,
    add: Vec<(Section, String, Author, &'static str)>,
}

/// Writes `ch` as one revision: the row of `work` (none: a new one is made), its items, its `handoff_rev` row and, when given, the event key.
fn apply(conn: &Connection, (project, worktree, work): (&str, &str, Option<&Work>), who: &Who, ch: &Change, now: i64, retention_ms: i64, event: Option<(&str, &str)>) -> rusqlite::Result<(i64, i64)> {
    let rev = policy::next_seq(conn)?;
    let id = match work {
        Some(w) => w.id,
        None => {
            let id = policy::next_seq(conn)?;
            conn.execute(
                "INSERT INTO handoff(id, worktree_id, project_id, goal, revision, base_rev, updated_ms, expires_ms, host) VALUES (?1, ?2, ?3, '', ?4, ?4, ?5, ?6, ?7)",
                params![id, worktree, project, rev, now, now.saturating_add(retention_ms), who.host],
            )?;
            id
        }
    };
    let at = ch.at.unwrap_or((now, rev));
    let mut f = Flags { wrote: ch.goal.is_some() || !ch.add.is_empty(), ..Flags::default() };
    if ch.restart {
        f.removed = conn.execute("DELETE FROM handoff_item WHERE work_id=?1", [id])? > 0;
        f.goal_changed = work.is_some_and(|h| !h.goal.is_empty());
        f.cleared = f.removed || f.goal_changed;
        conn.execute(concat!("UPDATE handoff SET ", no_goal!(), ", lapsed=0, base_rev=?2 WHERE id=?1"), params![id, rev])?;
    }
    let expires = now.saturating_add(retention_ms);
    for item in &ch.remove {
        f.removed |= conn.execute("DELETE FROM handoff_item WHERE id=?1 AND work_id=?2", params![item, id])? > 0;
    }
    if let Some((text, by)) = &ch.goal {
        conn.execute(
            "UPDATE handoff SET goal=?2, goal_host=?3, goal_session=?4, goal_ms=?5, goal_source=?6, goal_expires_ms=?7, goal_pos_ms=?8, goal_pos=?9 WHERE id=?1",
            params![id, text, by.host, by.session, by.at_ms, by.source, expires, at.0, at.1],
        )?;
        f.goal_changed = true;
    }
    if ch.end_goal {
        // its position stays on record without it: a goal from before is not to come back over it
        conn.execute(
            "UPDATE handoff SET goal='', goal_host=NULL, goal_session=NULL, goal_ms=NULL, goal_source=NULL, goal_expires_ms=NULL, goal_pos_ms=?2, goal_pos=?3 WHERE id=?1",
            params![id, at.0, at.1],
        )?;
        f.goal_changed = true;
    }
    for (section, text, by, basis) in &ch.add {
        let item = policy::next_seq(conn)?;
        conn.execute(
            "INSERT INTO handoff_item(id, work_id, section, text, host, session_id, written_ms, source_memory_id, expires_ms, basis, pos_ms, pos) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![item, id, section.name(), text, by.host, by.session, by.at_ms, by.source, expires, basis, at.0, at.1],
        )?;
    }
    conn.execute("UPDATE handoff SET revision=?2, updated_ms=?3, host=?4 WHERE id=?1", params![id, rev, now, who.host])?;
    if ch.back {
        conn.execute(LIVE_AGAIN, [id])?;
    }
    hold(conn, id, retention_ms)?;
    if let Some(w) = work.filter(|_| !f.wrote) {
        keep_time(conn, id, w.expires_ms)?;
    }
    record(conn, id, who, rev, &f, now)?;
    if let Some((key, sha)) = event {
        conn.execute("INSERT INTO handoff_event(worktree_id, key, payload_sha, revision, at_ms, work_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![worktree, key, sha, rev, now, id])?;
    }
    Ok((id, rev))
}

/// A work that was ended is not any more, in the revision of whoever brings it back; what a summary said of it stays.
const LIVE_AGAIN: &str = "UPDATE handoff SET ended_ms=NULL, ended_by=NULL, end_pos_ms=NULL, end_pos=NULL WHERE id=?1";

/// Entries that a summary moves from one work of the worktree to another (0051 spec 5.4): each keeps all but its work, its position too, and both
/// works take a revision, the one they leave saying that it removed something. The edit before it has judged them as part of the work they come to
/// ([`Group::moving`]).
pub(crate) fn move_items(conn: &Connection, ids: &[i64], (from, to): (i64, i64), who: &Who, now: i64, retention_ms: i64) -> rusqlite::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let expires = conn.query_row("SELECT expires_ms FROM handoff WHERE id=?1", [from], |r| r.get(0))?;
    for id in ids {
        conn.execute("UPDATE handoff_item SET work_id=?2 WHERE id=?1 AND work_id=?3", params![id, to, from])?;
    }
    for (work, removed) in [(from, true), (to, false)] {
        let rev = policy::next_seq(conn)?;
        conn.execute("UPDATE handoff SET revision=?2, updated_ms=?3, host=?4 WHERE id=?1", params![work, rev, now, who.host])?;
        hold(conn, work, retention_ms)?;
        if removed {
            keep_time(conn, work, expires)?;
        }
        record(conn, work, who, rev, &Flags { removed, ..Default::default() }, now)?;
    }
    Ok(())
}

/// The branch of the last turn of an applied summary that wrote the work (0051 spec 5.6); a work that holds nothing keeps none.
pub(crate) fn set_branch(conn: &Connection, work: i64, branch: &str) -> rusqlite::Result<()> {
    conn.execute("UPDATE handoff SET branch=?2 WHERE id=?1", params![work, branch])?;
    unbranch(conn, Some(work))
}

/// `membaton handoff end` (0051 spec 6.4, 6.6): the user's end as of now, also over the summarizer's; no text and no expiry changes, one
/// revision and no flag.
pub(crate) fn end(conn: &Connection, work: i64, now: i64) -> rusqlite::Result<()> {
    let rev = policy::next_seq(conn)?;
    conn.execute("UPDATE handoff SET revision=?2, ended_ms=?3, ended_by='user', end_pos_ms=NULL, end_pos=NULL WHERE id=?1", params![work, rev, now])?;
    record(conn, work, &Who::USER, rev, &Flags::default(), now)
}

/// Whether anything of a work has stayed unexpired, which a restore needs (0051 spec 6.5).
pub(crate) fn unexpired(conn: &Connection, h: &Work, now: i64) -> rusqlite::Result<bool> {
    Ok(h.expires_ms > now && get_work(conn, h.id, now)?.is_some_and(|d| !d.is_empty()))
}

/// An ended work is live again (0051 spec 6.5, 6.6): no text and no expiry changes, one revision with its actor and no flag.
pub(crate) fn revive(conn: &Connection, work: i64, who: &Who, now: i64) -> rusqlite::Result<()> {
    let rev = policy::next_seq(conn)?;
    conn.execute("UPDATE handoff SET revision=?2 WHERE id=?1", params![work, rev])?;
    conn.execute(LIVE_AGAIN, [work])?;
    record(conn, work, who, rev, &Flags::default(), now)
}

/// A prompt of a session whose work a summary ended brings it back, when anything of it is unexpired, and owes the session its document (0057 spec
/// 4.3): the user goes on with it, so the revision is the user's. What the summary said stands, and ends the work again when the turn adds nothing.
/// True when it did. The caller's transaction.
pub(crate) fn come_back(conn: &Connection, home: &Path, ses: &Session, now: i64) -> rusqlite::Result<bool> {
    let (host, sid) = (ses.host.as_str(), ses.session_id.as_str());
    let Some(h) = session_work(conn, host, sid)?.filter(|h| h.ended_by_summarizer() && h.worktree == ses.worktree_id && h.project == ses.project_id) else { return Ok(false) };
    if !unexpired(conn, &h, now)? || exclusion::state(conn, home, host, sid)? != State::Normal {
        return Ok(false);
    }
    revive(conn, h.id, &Who::USER, now)?;
    conn.execute("UPDATE session SET doc_owed=1 WHERE host=?1 AND session_id=?2", [host, sid])?;
    Ok(true)
}

// ---- done, and the end that follows from it (0057 spec 4) ----

/// The mark goes: the work is not said to be done any more.
pub(crate) fn goes_on(conn: &Connection, work: i64) -> rusqlite::Result<()> {
    conn.execute(concat!("UPDATE handoff SET ", no_mark!(), " WHERE id=?1"), [work])?;
    Ok(())
}

/// The works that are said to be done and not ended.
pub(crate) fn said_done(conn: &Connection) -> rusqlite::Result<Vec<i64>> {
    conn.prepare_cached("SELECT id FROM handoff WHERE done_ms IS NOT NULL AND ended_ms IS NULL ORDER BY id")?.query_map([], |r| r.get(0))?.collect()
}

/// Ends what is done and free (0057 spec 4.2), the only place that does: each work that is said to be done and that no turn holds up, by a revision
/// of the summarizer in the name of the session that said it, at the position of that. One that has a step after all, or holds nothing unexpired,
/// loses the mark instead. `others`: who was looked at before this transaction. The caller's transaction.
pub(crate) fn end_done(core: &Core, conn: &Connection, others: &turn::Others, now: i64) -> rusqlite::Result<()> {
    for work in said_done(conn)? {
        if turn::held_up(core, conn, work, None, others)? {
            continue;
        }
        let Some(h) = head(conn, work)? else { continue };
        let (host, session, unfinished): (String, String, bool) = conn.query_row(
            "SELECT done_host, done_session, lapsed OR EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND i.section IN ('open', 'next')) FROM handoff h WHERE id=?1",
            [work],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if unfinished || !unexpired(conn, &h, now)? {
            goes_on(conn, work)?;
            continue;
        }
        let rev = policy::next_seq(conn)?;
        conn.execute("UPDATE handoff SET revision=?2, ended_ms=?3, ended_by='summarizer', end_pos_ms=done_ms, end_pos=done_pos WHERE id=?1", params![work, rev, now])?;
        record(conn, work, &Who { actor: Actor::Summarizer, host: &host, session: Some(&session) }, rev, &Flags::default(), now)?;
    }
    Ok(())
}

/// A document lasts as long as what it holds, the latest of the goal's and the entries' own expiries; holding nothing, `retention_ms` from its
/// last edit (a row that had expired by then, not yet pruned, is not held). Every edit and every cut works it out again, and neither renews
/// what it did not write.
fn hold(conn: &Connection, work: i64, retention_ms: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE handoff SET expires_ms = coalesce(nullif(max(CASE WHEN goal_expires_ms > updated_ms THEN goal_expires_ms ELSE 0 END,
           coalesce((SELECT max(i.expires_ms) FROM handoff_item i WHERE i.work_id = ?1 AND i.expires_ms > handoff.updated_ms), 0)), 0), updated_ms + ?2) WHERE id = ?1",
        params![work, retention_ms],
    )?;
    unbranch(conn, Some(work))
}

/// No deletion of text lengthens an ended work's time (0051 spec 9.1): after [`hold`], of a change that put nothing in, with the expiry of before.
fn keep_time(conn: &Connection, work: i64, expires: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE handoff SET expires_ms = min(expires_ms, ?2) WHERE id=?1 AND ended_ms IS NOT NULL", [work, expires])?;
    Ok(())
}

/// A work that is emptied loses its branch (0051 spec 9.2): one work, or every one (`None`, after a prune).
fn unbranch(conn: &Connection, work: Option<i64>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE handoff SET branch=NULL WHERE id = coalesce(?1, id) AND branch IS NOT NULL AND goal='' AND NOT EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = handoff.id)",
        [work],
    )?;
    Ok(())
}

fn rejected(m: impl Into<String>) -> Edited {
    refused(Outcome::Rejected(m.into()))
}

fn refused(outcome: Outcome) -> Edited {
    Edited { outcome, doc: None, work: None }
}

/// Tests only: an edit of the worktree's work in its own transaction. The edit of spec 2: rejections and limit failures store nothing, and
/// an edit with nothing in it returns the document.
#[doc(hidden)]
pub fn edit(conn: &mut Connection, project: &str, worktree: &str, who: &Who, e: &Edit, c: &Ctx, w: i64) -> rusqlite::Result<Edited> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let r = edit_in(&tx, project, worktree, who, e, c, w)?;
    // an agent is answered with the document: the items its entries record are recorded as shown, with the edit or not at all
    if let (Actor::Agent, Some(session), Some(d)) = (who.actor, who.session, &r.doc) {
        policy::record_shown(&tx, who.host, session, &sources(d).collect::<Vec<_>>())?;
    }
    tx.commit()?;
    Ok(r)
}

/// [`edit`] inside the caller's write transaction (the summarizer's outcome transaction); the caller commits.
pub fn edit_in(tx: &Connection, project: &str, worktree: &str, who: &Who, e: &Edit, c: &Ctx, w: i64) -> rusqlite::Result<Edited> {
    edit_at(tx, project, worktree, Target::Worktree, who, e, &[], None, c, w)
}

/// The work an edit goes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The work of the worktree ([`WORK_OF`]), begun when there is none.
    Worktree,
    /// This work of the worktree.
    Work(i64),
    /// A work that begins with the edit.
    New,
}

/// An edit as it would be stored.
struct Prepared {
    goal: Option<String>,
    /// The summarizer's end of a goal.
    end: bool,
    add: Vec<(Section, String, Option<i64>, &'static str)>,
    remove: Vec<i64>,
    key: Option<String>,
}

impl Prepared {
    fn content(&self) -> bool {
        self.goal.is_some() || !self.add.is_empty() || !self.remove.is_empty()
    }

    /// The digest of the payload an event key stands for. A work joins it only when the caller named one (spec 4.4).
    fn payload(&self, work: Option<i64>) -> String {
        // a named item joins the digest only when given, so an earlier edit replays as before
        let said: Vec<serde_json::Value> = self.add.iter().map(|(s, t, id, _)| id.map_or_else(|| json!([s.name(), t]), |id| json!([s.name(), t, id]))).collect();
        // an end is an empty goal in the digest, distinct from none
        let mut v = vec![json!("handoff"), json!(if self.end { Some("") } else { self.goal.as_deref() }), json!(said), json!(self.remove)];
        v.extend(work.map(|w| json!(w)));
        sha256_hex(serde_json::Value::Array(v).to_string().as_bytes())
    }
}

/// The stored form of an edit, or why it is refused before anything is looked up.
fn prepare(who: &Who, e: &Edit, said: &[String], c: &Ctx) -> Result<Prepared, Box<Edited>> {
    if let Some(id) = e.event_id {
        if let Some(m) = policy::event_id_problem(id, c.token) {
            return Err(Box::new(rejected(m)));
        }
        if id.starts_with("sum-") && who.actor != Actor::Summarizer {
            return Err(Box::new(rejected("event_id may not begin with sum-; that prefix is the summarizer's")));
        }
    }
    // the stored text of each piece: counted after sanitization and before redaction, then redacted
    let mut excess = Vec::new();
    let mut piece = |field: &'static str, max: usize, text: &str| -> Option<String> {
        let t = clean(text);
        let n = t.chars().count();
        if n > max {
            excess.push(Excess { field, unit: "characters", max, actual: n });
        }
        (!t.trim().is_empty()).then(|| red(&t, c.token))
    };
    let goal = e.goal.and_then(|g| piece("goal", GOAL_CHARS, g));
    // the summarizer alone ends a goal; an agent's empty goal changes nothing (0039 spec 1)
    let end = who.actor == Actor::Summarizer && e.goal == Some("");
    // the item an agent's entry names (0034 spec 7); the goal records none
    // and who said it (0051 spec 7): `said` holds the `agreed` entries of a summary whose quote of the user passed
    let add: Vec<(Section, String, Option<i64>, &'static str)> = e
        .add
        .iter()
        .filter_map(|(s, t)| {
            let basis = if *s == Section::Agreed && said.iter().any(|x| x == t) { "user" } else { "agent" };
            // a summary's texts lost their label where its answer was read
            let (source, t) = if who.actor == Actor::Agent { named(unlabelled(t)) } else { (None, *t) };
            piece(s.name(), s.limit().1, t).map(|t| (*s, t, source, basis))
        })
        .collect();
    if !excess.is_empty() {
        return Err(Box::new(refused(Outcome::TooLong(excess))));
    }
    if let Some(l) = c.language.filter(|_| who.actor == Actor::Agent)
        && let Some(s) = goal.iter().chain(add.iter().map(|(_, t, ..)| t)).find_map(|t| l.violating(t).first().copied())
    {
        return Err(Box::new(rejected(l.rejection(s))));
    }
    let mut remove = e.remove.clone();
    remove.sort_unstable();
    remove.dedup();
    Ok(Prepared { goal, end, add, remove, key: e.event_id.map(policy::event_key) })
}

/// What the edit of a summary brings besides itself.
#[derive(Clone, Copy)]
pub(crate) struct Group<'a> {
    pub at: Position,
    /// The entries that come into the work with this edit, by [`move_items`] after it: the work is judged as it stands then (0057 spec 4.1).
    pub moving: &'a [Item],
    /// Its end of a goal may end that alone, where the whole work cannot end (0057 spec 4.1).
    pub goal_alone: bool,
}

/// [`edit_in`] into a named work, at a summary's position (none: the edit's own).
#[allow(clippy::too_many_arguments)]
pub(crate) fn edit_at(tx: &Connection, project: &str, worktree: &str, target: Target, who: &Who, e: &Edit, said: &[String], at: Option<Group>, c: &Ctx, w: i64) -> rusqlite::Result<Edited> {
    match prepare(who, e, said, c) {
        Ok(p) => edit_prepared(tx, project, worktree, target, who, p, None, at, c, w),
        Err(refused) => Ok(*refused),
    }
}

/// [`edit_at`] of an edit already in its stored form; `named` is the work the caller named, which joins the digest of an event key.
#[allow(clippy::too_many_arguments)]
fn edit_prepared(tx: &Connection, project: &str, worktree: &str, target: Target, who: &Who, p: Prepared, named: Option<i64>, by: Option<Group>, c: &Ctx, w: i64) -> rusqlite::Result<Edited> {
    let pos = by.map(|g| g.at);
    let payload = p.payload(named);
    let content = p.content();
    let Prepared { goal, end, add, remove, key } = p;

    let now = policy::clock(tx, w)?.now;
    let at = Author { host: who.host.into(), session: who.session.map(String::from), at_ms: now, source: None };
    // looked up in this write transaction, so two edits of an empty worktree make one work
    let present = match target {
        Target::Worktree => work_of(tx, worktree, now)?,
        Target::Work(id) => head(tx, id)?.filter(|h| h.worktree == worktree),
        Target::New => None,
    };
    if present.as_ref().is_some_and(|h| h.project != project) {
        return Ok(rejected(FOREIGN));
    }
    if matches!(target, Target::Work(_)) && present.is_none() {
        return Ok(rejected("that work is gone"));
    }
    let id = present.as_ref().map(|h| h.id);
    let answered = |tx: &Connection, outcome: Outcome, work: Option<i64>| -> rusqlite::Result<Edited> { Ok(Edited { outcome, doc: work.map(|id| get_work(tx, id, now)).transpose()?.flatten(), work }) };
    let done = |tx: &Connection, outcome: Outcome| answered(tx, outcome, id);
    if !content && !end && key.is_none() {
        return done(tx, Outcome::Unchanged);
    }
    if let Some(k) = &key
        && let Some(sha) = tx.query_row("SELECT payload_sha FROM handoff_event WHERE worktree_id=?1 AND key=?2", params![worktree, k], |r| r.get::<_, String>(0)).optional()?
    {
        // the refusal answers no document, so no item of one counts as given
        return if sha == payload { done(tx, Outcome::Replayed) } else { Ok(refused(Outcome::Conflict)) };
    }
    for id in add.iter().filter_map(|(_, _, id, _)| *id) {
        let live: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM memory WHERE id = ?1 AND project_id = ?2 AND kind <> 'checkpoint' AND state = 'active' AND expires_ms > ?3)",
            params![id, project, now],
            |r| r.get(0),
        )?;
        if !live {
            return Ok(rejected("an added text names no live item of this project with mem:; nothing changed"));
        }
    }
    let expired = present.as_ref().is_some_and(|h| h.expires_ms <= now);
    let mut doc = id.map(|id| load_work(tx, id)).transpose()?.flatten().unwrap_or_else(|| Document {
        work: 0,
        worktree: worktree.into(),
        project: project.into(),
        goal: String::new(),
        goal_by: None,
        goal_expires_ms: None,
        revision: 0,
        base_rev: 0,
        updated_ms: 0,
        expires_ms: 0,
        host: String::new(),
        none_open: true,
        items: Vec::new(),
    });
    // an edit to an expired document starts from nothing
    let wipes = expired && !doc.is_empty() && content;
    if expired && content {
        doc.items.clear();
        doc.goal.clear();
    }
    // `remove` takes an expired entry's id too
    let mut removing: Vec<i64> = remove.iter().copied().filter(|id| doc.items.iter().any(|i| i.id == *id)).collect();
    doc.items.retain(|i| !removing.contains(&i.id));
    // what expired is not there for the rest of the edit: it counts toward no limit, and the same words are written anew
    let (live, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut doc.items).into_iter().partition(|i| i.expires_ms.is_none_or(|e| e > now));
    doc.items = live;
    doc.retain_live(now);
    let goal_again = goal.as_ref().is_some_and(|g| *g == doc.goal);
    let new_goal = goal.filter(|g| *g != doc.goal);
    // an end is no `content`: alone it never restarts an expired document
    let end = end && !expired;
    let mut added: Vec<(Section, String, Author, &'static str)> = Vec::new();
    // live entries the edit repeats with the name of their item: the record is kept, nothing else is written
    let mut names: Vec<(i64, i64)> = Vec::new();
    // and every live entry it repeats: its position rises (0057 spec 1.1), which is no change of the document
    let mut again: Vec<i64> = Vec::new();
    for (s, t, source, basis) in add {
        if let Some(i) = doc.items.iter().find(|i| i.section == s && i.text == t) {
            again.push(i.id);
            names.extend(source.filter(|_| i.by.source.is_none()).map(|source| (i.id, source)));
        } else if !added.iter().any(|(a, x, ..)| *a == s && *x == t) {
            removing.extend(gone.iter().filter(|i| i.section == s && i.text == t).map(|i| i.id));
            let source = match source {
                Some(id) => Some(id),
                None => equal_item(tx, project, &t, now)?,
            };
            added.push((s, t, Author { source, ..at.clone() }, basis));
        }
    }
    let mut over = Vec::new();
    for s in Section::ALL {
        let (max_items, max_chars) = s.limit();
        let texts: Vec<usize> = doc.items.iter().filter(|i| i.section == s).map(|i| i.text.chars().count()).chain(added.iter().filter(|(a, ..)| *a == s).map(|(_, t, ..)| t.chars().count())).collect();
        if texts.len() > max_items {
            over.push(Excess { field: s.name(), unit: "items", max: max_items, actual: texts.len() });
        }
        let chars: usize = texts.iter().sum();
        if chars > max_chars {
            over.push(Excess { field: s.name(), unit: "characters", max: max_chars, actual: chars });
        }
    }
    if !over.is_empty() {
        return Ok(refused(Outcome::TooLong(over)));
    }
    for (entry, source) in names {
        tx.execute("UPDATE handoff_item SET source_memory_id = ?2 WHERE id = ?1", [entry, source])?;
    }
    // the summarizer's end says that the whole work is done when no `open` or `next` row is left, none has lapsed (0051 spec 6.1) and no change was
    // noted after it, else that the goal is
    let mut finish = false;
    let moving = by.map_or(&[][..], |g| g.moving);
    if end && let Some(h) = &present && !(doc.items.is_empty() && added.is_empty() && moving.is_empty() && doc.goal.is_empty()) {
        let lapsed: bool = tx.query_row("SELECT lapsed FROM handoff WHERE id=?1", [h.id], |r| r.get(0))?;
        let rows: Vec<i64> = tx
            .prepare_cached(
                "SELECT id FROM handoff_item WHERE (work_id=?1 OR id IN (SELECT value FROM json_each(?4)))
                    AND (section IN ('open', 'next') OR section = 'changed' AND (coalesce(pos_ms, written_ms), coalesce(pos, id)) > (?2, ?3))",
            )?
            .query_map(params![h.id, pos.map(|p| p.0), pos.map(|p| p.1), json!(moving.iter().map(|m| m.id).collect::<Vec<_>>()).to_string()], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        finish = !lapsed && rows.iter().all(|id| removing.contains(id)) && !added.iter().any(|(s, ..)| matches!(s, Section::Open | Section::Next));
    }
    let ends_goal = end && !finish && !doc.goal.is_empty() && by.is_none_or(|g| g.goal_alone);
    let mark = |tx: &Connection, id: i64| -> rusqlite::Result<()> {
        if finish {
            let at = pos.map_or_else(|| Ok((now, policy::next_seq(tx)?)), Ok::<_, rusqlite::Error>)?;
            tx.execute(
                "UPDATE handoff SET done_ms=?2, done_pos=?3, done_host=?4, done_session=?5 WHERE id=?1 AND (done_ms IS NULL OR (done_ms, done_pos) < (?2, ?3))",
                params![id, at.0, at.1, who.host, who.session],
            )?;
        }
        Ok(())
    };
    let changed = wipes || !removing.is_empty() || new_goal.is_some() || ends_goal || !added.is_empty();
    // a step, a change or another goal goes on with the work, whatever its position: what was said before does not stand (0057 spec 4.4)
    let goes_on_now = expired && content || new_goal.is_some() || added.iter().map(|a| a.0).chain(moving.iter().map(|m| m.section)).any(|s| matches!(s, Section::Changed | Section::Open | Section::Next));
    // an edit brings a work that a summary ended back (0051 spec 6.3); a summary that does not go on with it does so only from after the end, and
    // not when it only takes out
    let stays = |h: &Work| -> rusqlite::Result<bool> {
        let Some(at) = pos.filter(|_| !goes_on_now) else { return Ok(false) };
        let before: bool = tx.query_row("SELECT (?2, ?3) <= (coalesce(end_pos_ms, ended_ms), coalesce(end_pos, revision)) FROM handoff WHERE id=?1", params![h.id, at.0, at.1], |r| r.get(0))?;
        Ok(before || added.is_empty())
    };
    let back = match present.as_ref().filter(|h| h.ended_by_summarizer()) {
        Some(h) => !stays(h)?,
        None => false,
    };
    if !changed {
        if let Some(id) = id {
            // here only what moves in goes on with the work, and that writes the revision
            if goes_on_now {
                goes_on(tx, id)?;
                if back {
                    tx.execute(LIVE_AGAIN, [id])?;
                }
            }
            // what is said of a work is no change of it
            mark(tx, id)?;
        }
        if let Some(id) = id.filter(|_| goal_again || !again.is_empty()) {
            // no revision is written: the number is the one it would have had
            let at = pos.map_or_else(|| Ok((now, policy::next_seq(tx)?)), Ok::<_, rusqlite::Error>)?;
            raise(tx, id, &again, goal_again, at)?;
        }
        if let Some(k) = &key {
            let work = present.as_ref().map(|h| h.id);
            tx.execute("INSERT INTO handoff_event(worktree_id, key, payload_sha, revision, at_ms, work_id) VALUES (?1, ?2, ?3, NULL, ?4, ?5)", params![worktree, k, payload, now, work])?;
        }
        return done(tx, Outcome::Unchanged);
    }
    let ch = Change { at: pos, restart: expired && content, remove: removing, goal: new_goal.map(|g| (g, at.clone())), end_goal: ends_goal, back, add: added };
    let (made, revision) = apply(tx, (project, worktree, present.as_ref()), who, &ch, now, c.retention_ms, key.as_deref().map(|k| (k, payload.as_str())))?;
    if goes_on_now {
        goes_on(tx, made)?;
    }
    mark(tx, made)?;
    raise(tx, made, &again, goal_again, pos.unwrap_or((now, revision)))?;
    answered(tx, Outcome::Applied { revision }, Some(made))
}

// ---- `handoff_edit` (0051 spec 4) ----

/// What a call of the tool comes to.
#[allow(clippy::large_enum_variant)] // one of these per tool call
pub(crate) enum Called {
    /// An edit or a read of one work (`work` none: there is no work, and the read answers that).
    One(Edited, Held),
    /// A read by an unbound session while several works are live: nothing is bound.
    Several,
    /// Nothing is stored and nothing bound.
    Refused(String),
}

/// What a call did to the session.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Held {
    /// The session is on the answered work, so its document state is about it.
    pub own: bool,
    /// The session got this work by this call.
    pub opened: bool,
}

pub(crate) const LIST_REFUSAL: &str = "this session is on no work and works are live here; nothing was stored. Pass `work`: the id of the one to edit, or 0 to begin another.";

/// The tool's edit: the work it goes into, the session's binding and the edit, in one transaction.
pub(crate) fn call((core, w): (&Core, i64), conn: &mut Connection, ses: &Session, who: &Who, named_work: Option<i64>, e: &Edit, c: &Ctx) -> rusqlite::Result<Called> {
    let p = match prepare(who, e, &[], c) {
        Ok(p) => p,
        Err(refused) => return Ok(Called::One(*refused, Held::default())),
    };
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = policy::clock(&tx, w)?.now;
    let (host, sid) = (ses.host.as_str(), ses.session_id.as_str());
    let (project, worktree) = (ses.project_id.as_str(), ses.worktree_id.as_str());
    let own = bound(&tx, host, sid)?;
    // a repeated event is looked up by its worktree before anything else, and moves nothing (4.4)
    if let Some(k) = &p.key
        && let Some((sha, work)) = tx
            .query_row("SELECT payload_sha, work_id FROM handoff_event WHERE worktree_id=?1 AND key=?2", params![worktree, k], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))
            .optional()?
    {
        if sha != p.payload(named_work) {
            return Ok(Called::One(refused(Outcome::Conflict), Held::default()));
        }
        if let Some(made) = work.map(|id| head(&tx, id)).transpose()?.flatten() {
            let held = Held { own: own.as_ref().is_some_and(|o| o.id == made.id), opened: false };
            let doc = get_work(&tx, made.id, now)?;
            record_given(&tx, ses, doc.as_ref())?;
            tx.commit()?;
            return Ok(Called::One(Edited { outcome: Outcome::Replayed, doc, work: Some(made.id) }, held));
        }
        // made in no work that is still there: answered as a read that binds nothing
        let read = match &own {
            Some(o) => Some(o.id),
            None => {
                let live = live_works(&tx, project, worktree, now, -1)?;
                match the_one(&live) {
                    None if !live.is_empty() => return Ok(Called::Several),
                    only => only.map(|h| h.id),
                }
            }
        };
        let doc = read.map(|id| get_work(&tx, id, now)).transpose()?.flatten();
        record_given(&tx, ses, doc.as_ref())?;
        tx.commit()?;
        return Ok(Called::One(Edited { outcome: Outcome::Replayed, doc, work: read }, Held { own: own.is_some(), opened: false }));
    }
    let live = live_works(&tx, project, worktree, now, -1)?;
    let same_goal = |goal: &str| live.iter().find(|h| h.live_goal(now) == goal).map_or(Target::New, |h| Target::Work(h.id));
    let content = p.content();
    let mut revived = None;
    let target = match (named_work, &own) {
        (Some(0), _) => match &p.goal {
            Some(goal) => same_goal(goal),
            None => return Ok(Called::Refused("`work: 0` begins another work and needs its `goal`".into())),
        },
        (Some(id), _) => {
            let found = head(&tx, id)?.filter(|h| h.worktree == worktree && h.project == project);
            match found {
                Some(h) if h.ended_by_user() => return Ok(Called::Refused(format!("work {id} was ended by the user; only `membaton handoff restore {id}` brings it back"))),
                // one in which nothing is live any more stays ended (6.5)
                Some(h) if h.ended_by_summarizer() && unexpired(&tx, &h, now)? => revived = Some(id),
                Some(_) if live.iter().any(|h| h.id == id) => {}
                _ => return Ok(Called::Refused(format!("work {id} is no live work of this worktree; omit `work`, or call without arguments to see the works"))),
            }
            Target::Work(id)
        }
        (None, Some(o)) => match &p.goal {
            Some(goal) if (o.ended_by_summarizer() || o.done) && goal != o.live_goal(now) => same_goal(goal),
            Some(goal) if live.iter().any(|h| h.id == o.id) && !o.live_goal(now).is_empty() && goal != o.live_goal(now) => {
                return Ok(Called::Refused(format!(
                    "this goal differs from the goal of work {0}; nothing was stored. To reword it pass `work: {0}`; to begin another work pass `work: 0`",
                    o.id
                )));
            }
            _ => Target::Work(o.id),
        },
        (None, None) => match live.as_slice() {
            // a read with a key is recorded as an event, so it goes the way of an edit
            [] if content || p.key.is_some() => Target::New,
            [] => return Ok(Called::One(Edited { outcome: Outcome::Unchanged, doc: None, work: None }, Held::default())),
            _ if content => return Ok(Called::Refused(LIST_REFUSAL.into())),
            _ => match the_one(&live) {
                Some(only) => Target::Work(only.id),
                None => return Ok(Called::Several),
            },
        },
    };
    // beside the open turn of a live session that was there before, another session's entry goes only for a call that names the work (0057 spec
    // 3.3). The sessions are looked at inside the transaction: only here is it known whether that decides anything, and the connection is held anyway
    if let (None, Target::Work(id)) = (named_work, target)
        && let Some(entry) = anothers(&tx, id, (host, sid), &p.remove, now)?
    {
        let open = turn::Stretch { work: id, since: i64::MAX, until: i64::MAX, stood: true };
        let others = turn::others(core, &tx, (host, sid), &[open], w)?;
        if turn::beside(&tx, (host, sid), open, &others)? {
            return Ok(Called::Refused(format!(
                "entry {entry} was written by another session, and one that was on this work before you is on it now; nothing was stored. To remove it all the same, pass `work`: {id}."
            )));
        }
    }
    if let Some(id) = revived {
        revive(&tx, id, who, now)?;
    }
    // an unbound session binds as at a start, and takes its turns, when it reads the one live work or begins a work while none is live (4.2)
    let binds_as_a_start = own.is_none() && (named_work.is_none() && !content || live.is_empty() && target == Target::New);
    let out = edit_prepared(&tx, project, worktree, target, who, p, named_work, None, c, w)?;
    let Some(work) = out.work.filter(|_| !matches!(out.outcome, Outcome::Conflict | Outcome::Rejected(_) | Outcome::TooLong(_))) else {
        // an event that changed nothing is kept where there is no work too
        if matches!(out.outcome, Outcome::Unchanged) {
            tx.commit()?;
        }
        return Ok(Called::One(out, Held::default()));
    };
    let left = own.as_ref().map(|o| o.id);
    let opened = left != Some(work);
    // who opens a work by its number, or brings it back so, means to go on with it (0057 spec 4.4)
    if named_work.is_some() && (opened || revived.is_some()) {
        goes_on(&tx, work)?;
        note_opened(&tx, work, now)?;
    }
    if opened {
        // one that works on beside an earlier session leaves nothing by going (0061 spec 2.1)
        if let Some(left) = own.as_ref().filter(|o| o.worktree == worktree) {
            let open = turn::Stretch { work: left.id, since: i64::MAX, until: i64::MAX, stood: true };
            if !turn::beside(&tx, (host, sid), open, &turn::others(core, &tx, (host, sid), &[open], w)?)? {
                note_left(&tx, left.id, now)?;
            }
        }
        set_work(&tx, host, sid, Some(work))?;
        if binds_as_a_start {
            give_turns(&tx, ses, work, now)?;
        }
        move_turns(&tx, ses, left, work, now)?;
    }
    // with the edit or not at all
    record_given(&tx, ses, out.doc.as_ref())?;
    tx.commit()?;
    Ok(Called::One(out, Held { own: true, opened }))
}

/// The first of `entries` that `work` holds from another session than `who`; one of the user or without a session is nobody's, and one that has
/// expired is not there.
fn anothers(conn: &Connection, work: i64, who: (&str, &str), entries: &[i64], now: i64) -> rusqlite::Result<Option<i64>> {
    for id in entries {
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM handoff_item WHERE id=?1 AND work_id=?2 AND session_id IS NOT NULL AND NOT (host=?3 AND session_id=?4) AND coalesce(expires_ms > ?5, 1))",
            params![id, work, who.0, who.1, now],
            |r| r.get(0),
        )? {
            return Ok(Some(*id));
        }
    }
    Ok(None)
}

/// An agent is answered with the document: the items its entries record are recorded as shown.
fn record_given(conn: &Connection, ses: &Session, doc: Option<&Document>) -> rusqlite::Result<()> {
    let Some(d) = doc else { return Ok(()) };
    policy::record_shown(conn, ses.host.as_str(), &ses.session_id, &sources(d).collect::<Vec<_>>())
}

/// A binding by the tool moves the open turn, which is on the work from then on; of the waiting turns of the work left, those captured before another session began it have no
/// work from then on (4.2).
fn move_turns(conn: &Connection, ses: &Session, left: Option<i64>, work: i64, now: i64) -> rusqlite::Result<()> {
    let (host, sid) = (ses.host.as_str(), ses.session_id.as_str());
    conn.execute(
        "UPDATE turn SET work_id=?4, work_ms=?5 WHERE host=?1 AND session_id=?2 AND worktree_id=?3 AND closed_ms IS NULL AND work_id IS NOT ?4",
        params![host, sid, ses.worktree_id, work, now],
    )?;
    if let Some(left) = left {
        conn.execute(
            "UPDATE turn SET work_id=NULL, work_ms=NULL WHERE host=?1 AND session_id=?2 AND work_id=?3 AND closed_ms IS NOT NULL
               AND turn < (SELECT h.base_rev FROM handoff h JOIN handoff_rev r ON r.work_id = h.id AND r.revision = h.base_rev
                             WHERE h.id = ?3 AND r.actor IN ('agent', 'summarizer') AND (r.host <> ?1 OR r.session_id <> ?2))",
            params![host, sid, left],
        )?;
    }
    Ok(())
}

// ---- deletions ----

/// Which documents a deletion reaches, ended works included.
#[derive(Debug, Clone, Copy)]
pub enum Within<'a> {
    /// The works of a project in one worktree: (project, worktree).
    Worktree(&'a str, &'a str),
    Project(&'a str),
    /// One work by its id.
    Work(i64),
    Everywhere,
}

/// What a deletion removes: what one session wrote, what records the first ids (of items or checkpoints) with the entries of the second, or
/// the whole goal and every item.
#[derive(Debug, Clone, Copy)]
pub enum Cut<'a> {
    Author(&'a str, &'a str),
    Sources(&'a [i64], &'a [i64]),
    All,
}

/// The conditions of a cut on the goal columns and on the item columns (each with its table alias, `""` for none) and their
/// arguments for `?2` and `?3`.
fn conds(c: &Cut, h: &str, i: &str) -> (String, String, Vec<Value>) {
    match c {
        Cut::Author(host, session) => (
            format!("{h}goal_host=?2 AND {h}goal_session=?3"),
            format!("{i}host=?2 AND {i}session_id=?3"),
            vec![Value::Text((*host).into()), Value::Text((*session).into())],
        ),
        Cut::Sources(ids, entries) => (
            format!("{h}goal_source IN (SELECT value FROM json_each(?2))"),
            format!("({i}source_memory_id IN (SELECT value FROM json_each(?2)) OR {i}id IN (SELECT value FROM json_each(?3)))"),
            vec![Value::Text(json!(ids).to_string()), Value::Text(json!(entries).to_string())],
        ),
        Cut::All => (format!("{h}goal<>''"), "1=1".into(), vec![]),
    }
}

/// The works that may hold what an author wrote, found through the goal-author and item-author indexes alone (never a scan of the documents):
/// the query of the exclusion hooks, pinned to its indexes so a test can read its plan.
pub const AUTHOR_DOCS: &str = "SELECT id FROM handoff INDEXED BY handoff_goal_author WHERE goal_host=?1 AND goal_session=?2
     UNION SELECT work_id FROM handoff_item INDEXED BY handoff_item_author WHERE host=?1 AND session_id=?2";

/// The works whose document may hold what `what` names inside `within`, from the narrowest key each case has: the author indexes, the source index (items) with the
/// project or worktree key (goals), the project index or the worktree index.
fn candidates(conn: &Connection, within: &Within, what: &Cut) -> rusqlite::Result<Vec<i64>> {
    let t = |s: &str| Value::Text(s.into());
    let collect = |sql: &str, args: Vec<Value>| -> rusqlite::Result<Vec<i64>> { conn.prepare_cached(sql)?.query_map(params_from_iter(args), |r| r.get(0))?.collect() };
    Ok(match what {
        Cut::Author(host, session) => collect(AUTHOR_DOCS, vec![t(host), t(session)])?,
        Cut::Sources(ids, entries) => {
            let ids = t(&json!(ids).to_string());
            let mut v = collect("SELECT work_id FROM handoff_item WHERE source_memory_id IN (SELECT value FROM json_each(?1))", vec![ids.clone()])?;
            v.extend(collect("SELECT work_id FROM handoff_item WHERE id IN (SELECT value FROM json_each(?1))", vec![t(&json!(entries).to_string())])?);
            v.extend(match within {
                Within::Worktree(_, x) => collect("SELECT id FROM handoff WHERE worktree_id=?2 AND goal_source IN (SELECT value FROM json_each(?1))", vec![ids, t(x)])?,
                Within::Project(x) => collect("SELECT id FROM handoff WHERE project_id=?2 AND goal_source IN (SELECT value FROM json_each(?1))", vec![ids, t(x)])?,
                Within::Work(_) | Within::Everywhere => collect("SELECT id FROM handoff WHERE goal_source IN (SELECT value FROM json_each(?1))", vec![ids])?,
            });
            v
        }
        Cut::All => match within {
            Within::Worktree(_, x) => collect("SELECT id FROM handoff WHERE worktree_id=?1", vec![t(x)])?,
            Within::Project(x) => collect("SELECT id FROM handoff WHERE project_id=?1", vec![t(x)])?,
            Within::Work(id) => vec![*id],
            Within::Everywhere => collect("SELECT id FROM handoff", vec![])?,
        },
    })
}

/// Deletes what `what` names from every document `within` reaches, in the caller's transaction (the writer of the durable exclusion, of forget, purge and clear):
/// each document that lost anything gets one revision by `who` and lasts as long as what it still holds (nothing: `retention_ms`, the current
/// `retention.checkpoint`, from now). A document that
/// had expired is hidden, so the edit restarts it as every edit does: all of its goal and items go, with a new `base_rev`, and nothing of it is exposed again.
/// A cut of everything also starts a new `base_rev`. Documents are found by key (see `candidates`). Returns the worktree of each work changed.
pub fn cut(conn: &Connection, within: &Within, what: &Cut, who: &Who, retention_ms: i64, w: i64) -> rusqlite::Result<Vec<String>> {
    // what an excluded session said of a work goes with what it wrote (0057 spec 4.4)
    if let Cut::Author(host, session) = what {
        conn.execute(concat!("UPDATE handoff SET ", no_mark!(), " WHERE done_host=?1 AND done_session=?2"), [host, session])?;
    }
    let cands = candidates(conn, within, what)?;
    if cands.is_empty() {
        return Ok(Vec::new());
    }
    let (goal_h, item_i, args) = conds(what, "h.", "i.");
    let (_, item_plain, _) = conds(what, "", "");
    let now = policy::clock(conn, w)?.now;
    let mut changed = Vec::new();
    for work in cands {
        let row: Option<(String, String, i64, bool, bool)> = conn
            .query_row(
                &format!(
                    "SELECT h.worktree_id, h.project_id, h.expires_ms, coalesce(({goal_h}), 0), EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND ({item_i})) FROM handoff h WHERE h.id=?1"
                ),
                params_from_iter(std::iter::once(Value::Integer(work)).chain(args.clone())),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((worktree, project, expires, goal_hit, item_hit)) = row else { continue };
        let reached = match within {
            Within::Worktree(p, x) => worktree == *x && project == *p,
            Within::Project(x) => project == *x,
            Within::Work(x) => work == *x,
            Within::Everywhere => true,
        };
        if !reached {
            continue;
        }
        let all = matches!(what, Cut::All);
        if all {
            // a clear also takes the record of who was on the work, of one that holds nothing too (0057 spec 1.2)
            conn.execute("DELETE FROM work_turn WHERE work_id=?1", [work])?;
            goes_on(conn, work)?;
        }
        if !(goal_hit || item_hit) {
            continue;
        }
        let restart = expires <= now;
        let (items, goal_gone) = if restart {
            let goal: bool = conn.query_row("SELECT goal<>'' FROM handoff WHERE id=?1", [work], |r| r.get(0))?;
            (conn.execute("DELETE FROM handoff_item WHERE work_id=?1", [work])?, goal)
        } else {
            (conn.execute(&format!("DELETE FROM handoff_item WHERE work_id=?1 AND {item_plain}"), params_from_iter(std::iter::once(Value::Integer(work)).chain(args.clone())))?, goal_hit)
        };
        if goal_gone {
            conn.execute(concat!("UPDATE handoff SET ", no_goal!(), " WHERE id=?1"), [work])?;
        }
        let rev = policy::next_seq(conn)?;
        if all && goal_gone {
            conn.execute("UPDATE handoff SET goal_pos_ms=?2, goal_pos=?3 WHERE id=?1", params![work, now, rev])?;
        }
        conn.execute(
            "UPDATE handoff SET revision=?2, updated_ms=?3, host=?4, base_rev=CASE WHEN ?5 THEN ?2 ELSE base_rev END, lapsed=CASE WHEN ?5 THEN 0 ELSE lapsed END WHERE id=?1",
            params![work, rev, now, who.host, all || restart],
        )?;
        hold(conn, work, retention_ms)?;
        keep_time(conn, work, expires)?;
        record(conn, work, who, rev, &Flags { removed: items > 0, goal_changed: goal_gone, cleared: all || (restart && (items > 0 || goal_gone)), wrote: false }, now)?;
        changed.push(worktree);
    }
    Ok(changed)
}

/// The `retention.checkpoint` the daemon loaded at its start, in milliseconds, for the deletions that have no settings in hand (an exclusion adopted inside
/// a hook): `Core::open` records it here; a database nobody recorded it in (a test, the CLI) gets the default of 30 days.
pub const RETENTION_KEY: &str = "handoff_retention_ms";

pub(crate) fn recorded_retention(conn: &Connection) -> rusqlite::Result<i64> {
    Ok(crate::db::meta_get(conn, RETENTION_KEY)?.and_then(|v| v.parse().ok()).unwrap_or(30 * policy::DAY))
}

/// An excluded session's goal and items leave every document (0028 spec 1): called where the exclusion is recorded, in its transaction.
pub fn exclude(conn: &Connection, host: &str, session: &str) -> rusqlite::Result<()> {
    cut(conn, &Within::Everywhere, &Cut::Author(host, session), &Who::USER, recorded_retention(conn)?, policy::wall_ms())?;
    Ok(())
}

/// Whether the project has a live document with what a forget cannot find a copy in: a goal, or an entry that records no item (what a
/// forget's answer warns about).
pub fn has_documents(conn: &Connection, project: &str, now: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM handoff h WHERE h.project_id=?1 AND h.expires_ms > ?2
           AND ((h.goal<>'' AND coalesce(h.goal_expires_ms, h.expires_ms) > ?2)
             OR EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND coalesce(i.expires_ms, h.expires_ms) > ?2
                          AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.id = i.source_memory_id AND m.kind <> 'checkpoint'))))",
        params![project, now],
        |r| r.get(0),
    )
}

/// The documents of a project that hold anything, as (worktree, revision) in that order: what a purge plan lists and its confirmation covers.
pub fn documents(conn: &Connection, project: &str) -> rusqlite::Result<Vec<(String, i64)>> {
    conn.prepare(
        "SELECT h.worktree_id, h.revision FROM handoff h WHERE h.project_id=?1 AND (h.goal<>'' OR EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id)) ORDER BY h.worktree_id, h.revision",
    )?
    .query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))?
    .collect()
}

/// What `membaton handoff clear` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleared {
    /// A document lost its goal and items.
    pub cleared: bool,
    /// The closed turns of the worktree that were consumed without a summary.
    pub turns: usize,
    /// False: the file cleanup could not finish (`policy::PURGE_INCOMPLETE`).
    pub complete: bool,
}

/// `membaton handoff clear`: the worktree's goal and items go (actor `user`, a new `base_rev`) and every unconsumed closed turn of the worktree is
/// consumed without a summary, in one transaction, so neither a run in flight nor a later look can write the cleared work back; then purge's file
/// cleanup. No author state is read.
pub fn clear(conn: &mut Connection, project: &str, worktree: &str, keep_ms: i64, w: i64) -> rusqlite::Result<Cleared> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // a document is the project's: one that belongs to another is not this worktree's to clear
    let cleared = !cut(&tx, &Within::Worktree(project, worktree), &Cut::All, &Who::USER, keep_ms, w)?.is_empty();
    // also of a document that holds nothing: what prune had deleted no longer keeps the "nothing open" line away
    tx.execute("UPDATE handoff SET lapsed=0 WHERE worktree_id=?1 AND project_id=?2", params![worktree, project])?;
    let turns = crate::summarizer::turn::consume_closed(&tx, &Within::Worktree(project, worktree), keep_ms)?;
    tx.commit()?;
    Ok(Cleared { cleared, turns, complete: policy::finish_delete(conn)? })
}

/// `membaton handoff clear --work` (0051 spec 10.4): one work's goal and entries go and its closed turns are consumed, as [`clear`] does.
pub fn clear_work(conn: &mut Connection, work: i64, keep_ms: i64, w: i64) -> rusqlite::Result<Cleared> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let cleared = !cut(&tx, &Within::Work(work), &Cut::All, &Who::USER, keep_ms, w)?.is_empty();
    tx.execute("UPDATE handoff SET lapsed=0 WHERE id=?1", [work])?;
    let turns = crate::summarizer::turn::consume_closed(&tx, &Within::Work(work), keep_ms)?;
    tx.commit()?;
    Ok(Cleared { cleared, turns, complete: policy::finish_delete(conn)? })
}

// ---- lifetime ----

/// Prune, in the caller's transaction under the clock rule and the hold: a document goes `grace` after its expiry, with its
/// items and `handoff_rev` rows; a goal or entry of a document that stays goes `grace` after its own, without a revision, and a deleted open or
/// next entry is remembered in `lapsed`; `handoff_rev`, `handoff_event` and `work_turn` rows older than `keep` go whatever their document. Returns the documents deleted.
pub fn prune(conn: &Connection, now: i64, grace: i64, keep: i64) -> rusqlite::Result<usize> {
    // an ended work goes `grace` after its expiry or its end, whichever comes first (0051 spec 6.2)
    let gone = "SELECT id FROM handoff WHERE min(expires_ms, coalesce(ended_ms, expires_ms)) + ?1 <= ?2";
    // its turns are settled with it (spec 5.9): those closed and captured before the user's end, or closed at or before the position of a summary's
    // (0057 spec 4.5), are consumed, the others have no work from then on
    let before_end = format!(
        "EXISTS (SELECT 1 FROM handoff h WHERE h.id = turn.work_id AND min(h.expires_ms, h.ended_ms) + {grace} <= {now}
           AND CASE h.ended_by WHEN 'summarizer' THEN (turn.closed_ms, turn.turn) <= (coalesce(h.end_pos_ms, h.ended_ms), coalesce(h.end_pos, h.revision)) ELSE turn.captured_ms < h.ended_ms END)"
    );
    crate::summarizer::turn::consume_where(conn, &before_end, keep)?;
    conn.execute(&format!("UPDATE turn SET work_id=NULL, work_ms=NULL WHERE work_id IN ({gone})"), params![grace, now])?;
    // a number without a row, as a build of 0050 leaves it
    crate::summarizer::turn::consume_where(conn, "work_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM handoff h WHERE h.id = turn.work_id)", keep)?;
    // the row's work goes with it (ON DELETE SET NULL); what the session has seen of it goes here (0051 spec 1.5)
    conn.execute(&format!("UPDATE session SET doc_seen=0, doc_served=0, doc_owed=0 WHERE work_id IN ({gone})"), params![grace, now])?;
    conn.execute(&format!("DELETE FROM handoff_item WHERE work_id IN ({gone})"), params![grace, now])?;
    conn.execute(&format!("DELETE FROM handoff_rev WHERE work_id IN ({gone})"), params![grace, now])?;
    let n = conn.execute(&format!("DELETE FROM handoff WHERE id IN ({gone})"), params![grace, now])?;
    conn.execute(
        "UPDATE handoff SET lapsed = 1 WHERE id IN (SELECT work_id FROM handoff_item WHERE expires_ms + ?1 <= ?2 AND section IN ('open', 'next'))",
        params![grace, now],
    )?;
    conn.execute("DELETE FROM handoff_item WHERE expires_ms + ?1 <= ?2", params![grace, now])?;
    conn.execute(
        concat!("UPDATE handoff SET ", no_goal!(), " WHERE goal_expires_ms + ?1 <= ?2"),
        params![grace, now],
    )?;
    unbranch(conn, None)?;
    conn.execute("DELETE FROM handoff_rev WHERE at_ms + ?1 <= ?2", params![keep, now])?;
    conn.execute("DELETE FROM handoff_event WHERE at_ms + ?1 <= ?2", params![keep, now])?;
    conn.execute("DELETE FROM work_turn WHERE closed_ms <= ?1", [now.saturating_sub(keep)])?;
    Ok(n)
}
