//! The living handoff document (0028 spec 1, 2, 6 and 8): a goal and items in five sections, edited by id.
//! A document is stored as a work, a row of `handoff` with an id (0050); a worktree has one that reads and edits find first.
//! This is the store: reads, edits, the deletions that exclusion, forget, purge and clear make, and expiry.
//! Work ids, revisions and item ids come from `meta.next_seq`, so none is reused. Nothing here injects, summarizes or answers a host.

use crate::exclusion::{self, State};
use crate::language::Language;
use crate::policy;
use crate::redact::{self, Opts};
use crate::scope::GitState;
use crate::sanitize::{self, Excess};
use crate::scope::sha256_hex;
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
                out.extend(it.map(|i| format!("- [{}]{} {}", i.id, i.label.map_or_else(String::new, |l| format!(" ({l})")), i.text)));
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

/// The work of a worktree (0050 spec 4.1): the one that is not ended; of several, one that holds something live comes first, then the one
/// with the greatest revision (`?1` the worktree, `?2` `:now`). Pinned so a test can read its plan.
pub const WORK_OF: &str = "SELECT h.id, h.project_id, h.goal, h.expires_ms, h.revision, h.base_rev FROM handoff h
  WHERE h.worktree_id = ?1 AND h.ended_ms IS NULL
  ORDER BY h.expires_ms > ?2 AND (h.goal <> '' AND coalesce(h.goal_expires_ms, h.expires_ms) > ?2
     OR EXISTS (SELECT 1 FROM handoff_item i WHERE i.work_id = h.id AND coalesce(i.expires_ms, h.expires_ms) > ?2)) DESC, h.revision DESC
  LIMIT 1";

/// The entries of a work, oldest first. Pinned so a test can read its plan.
pub const ITEMS_OF: &str = "SELECT id, section, text, host, session_id, written_ms, source_memory_id, expires_ms FROM handoff_item WHERE work_id=?1 ORDER BY id";

/// The head of the work a worktree's reads and edits go to.
pub(crate) struct Work {
    pub id: i64,
    pub project: String,
    pub goal: String,
    pub expires_ms: i64,
    pub revision: i64,
    pub base_rev: i64,
}

/// [`WORK_OF`], of whatever project: the caller judges that.
pub(crate) fn work_of(conn: &Connection, worktree: &str, now: i64) -> rusqlite::Result<Option<Work>> {
    conn.prepare_cached(WORK_OF)?
        .query_row(params![worktree, now], |r| {
            Ok(Work { id: r.get(0)?, project: r.get(1)?, goal: r.get(2)?, expires_ms: r.get(3)?, revision: r.get(4)?, base_rev: r.get(5)? })
        })
        .optional()
}

/// Tests only: the document of the worktree, checked against its project, expired or not. It is judged as of no moment, so of several works
/// one that holds anything comes first; the product reads with its `:now` ([`load_at`]).
#[doc(hidden)]
pub fn load(conn: &Connection, project: &str, worktree: &str) -> rusqlite::Result<Option<Document>> {
    load_at(conn, project, worktree, i64::MIN)
}

/// [`load`], the work chosen as of `now`.
pub(crate) fn load_at(conn: &Connection, project: &str, worktree: &str, now: i64) -> rusqlite::Result<Option<Document>> {
    let Some(work) = work_of(conn, worktree, now)?.filter(|w| w.project == project).map(|w| w.id) else { return Ok(None) };
    let head = conn
        .query_row(
            "SELECT goal, goal_host, goal_session, goal_ms, goal_source, revision, base_rev, updated_ms, expires_ms, host, goal_expires_ms, lapsed FROM handoff
              WHERE id=?1",
            [work],
            |r| {
                Ok((r.get::<_, String>(0)?, author(r, 1)?, r.get::<_, i64>(5)?, r.get::<_, i64>(6)?, r.get::<_, i64>(7)?, r.get::<_, i64>(8)?, r.get::<_, String>(9)?, r.get(10)?, r.get::<_, bool>(11)?))
            },
        )
        .optional()?;
    let Some((goal, goal_by, revision, base_rev, updated_ms, expires_ms, host, goal_expires_ms, lapsed)) = head else { return Ok(None) };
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
            })
        })?
        .collect::<Result<_, _>>()?;
    items.sort_by_key(|i| Section::ALL.iter().position(|s| *s == i.section));
    // an open or next row, expired ones too, and one prune has deleted since the last clear or restart keep the line away
    let none_open = !lapsed && !items.iter().any(|i| matches!(i.section, Section::Open | Section::Next));
    Ok(Some(Document { work, worktree: worktree.into(), project: project.into(), goal, goal_by, goal_expires_ms, revision, base_rev, updated_ms, expires_ms, host, items, none_open }))
}

/// Where the last writer of the worktree's document stopped (0044 spec 3): the branch and HEAD stored at the Stop of the last closed turn of
/// the session behind its newest edit by a summary or an agent, a cut by an item write included. None when that is not known: no such edit,
/// one of the receiver itself, a turn open, a turn closed by the idle check (its `stop_seq` is newer than every hook's), a Stop in another
/// worktree or with no branch and HEAD, or a writer whose memory state is not normal.
pub fn writer_stop(conn: &Connection, home: &Path, worktree: &str, receiver: (&str, &str), w: i64) -> rusqlite::Result<Option<GitState>> {
    let Some(work) = work_of(conn, worktree, policy::rule_now(conn, w)?)? else { return Ok(None) };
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

/// The items the entries of a document record.
pub fn sources(d: &Document) -> impl Iterator<Item = i64> + '_ {
    d.items.iter().filter_map(|i| i.by.source)
}

/// The live document (an expired one is hidden), empty or not, with what is live of it.
pub fn get(conn: &Connection, project: &str, worktree: &str, now: i64) -> rusqlite::Result<Option<Document>> {
    Ok(load_at(conn, project, worktree, now)?.filter(|d| d.live(now)).map(|mut d| {
        d.retain_live(now);
        d
    }))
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
    for _ in 0..=MAX_AUTHORS {
        let now = policy::clock(conn, w)?.now;
        let Some(doc) = get(conn, project, worktree, now)? else { return Ok(Read::Doc(None)) };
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
    match read(conn, home, &d.project, &d.worktree, w)? {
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
}

fn record(conn: &Connection, work: i64, who: &Who, rev: i64, f: &Flags, now: i64) -> rusqlite::Result<()> {
    let by = matches!(who.actor, Actor::Agent | Actor::Summarizer);
    conn.execute(
        "INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, removed, goal_changed, cleared, at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![work, rev, who.actor.name(), by.then_some(who.host), if by { who.session } else { None }, f.removed, f.goal_changed, f.cleared, now],
    )?;
    Ok(())
}

/// What an edit that passed every check writes.
struct Change {
    /// Delete the goal and every item first and start at this revision (an edit to an expired document).
    restart: bool,
    remove: Vec<i64>,
    goal: Option<(String, Author)>,
    end_goal: bool,
    add: Vec<(Section, String, Author)>,
}

/// Writes `ch` as one revision: the row of `work` (none: a new one is made), its items, its `handoff_rev` row and, when given, the event key.
fn apply(conn: &Connection, (project, worktree, work): (&str, &str, Option<&Work>), who: &Who, ch: &Change, now: i64, retention_ms: i64, event: Option<(&str, &str)>) -> rusqlite::Result<i64> {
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
    let mut f = Flags::default();
    if ch.restart {
        f.removed = conn.execute("DELETE FROM handoff_item WHERE work_id=?1", [id])? > 0;
        f.goal_changed = work.is_some_and(|h| !h.goal.is_empty());
        f.cleared = f.removed || f.goal_changed;
        conn.execute("UPDATE handoff SET goal='', goal_host=NULL, goal_session=NULL, goal_ms=NULL, goal_source=NULL, goal_expires_ms=NULL, lapsed=0, base_rev=?2 WHERE id=?1", params![id, rev])?;
    }
    let expires = now.saturating_add(retention_ms);
    for item in &ch.remove {
        f.removed |= conn.execute("DELETE FROM handoff_item WHERE id=?1 AND work_id=?2", params![item, id])? > 0;
    }
    if let Some((text, by)) = &ch.goal {
        conn.execute(
            "UPDATE handoff SET goal=?2, goal_host=?3, goal_session=?4, goal_ms=?5, goal_source=?6, goal_expires_ms=?7 WHERE id=?1",
            params![id, text, by.host, by.session, by.at_ms, by.source, expires],
        )?;
        f.goal_changed = true;
    }
    if ch.end_goal {
        conn.execute("UPDATE handoff SET goal='', goal_host=NULL, goal_session=NULL, goal_ms=NULL, goal_source=NULL, goal_expires_ms=NULL WHERE id=?1", [id])?;
        f.goal_changed = true;
    }
    for (section, text, by) in &ch.add {
        let item = policy::next_seq(conn)?;
        conn.execute(
            "INSERT INTO handoff_item(id, work_id, section, text, host, session_id, written_ms, source_memory_id, expires_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![item, id, section.name(), text, by.host, by.session, by.at_ms, by.source, expires],
        )?;
    }
    conn.execute("UPDATE handoff SET revision=?2, updated_ms=?3, host=?4 WHERE id=?1", params![id, rev, now, who.host])?;
    hold(conn, id, retention_ms)?;
    record(conn, id, who, rev, &f, now)?;
    if let Some((key, sha)) = event {
        conn.execute("INSERT INTO handoff_event(worktree_id, key, payload_sha, revision, at_ms, work_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![worktree, key, sha, rev, now, id])?;
    }
    Ok(rev)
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
    Ok(())
}

fn rejected(m: impl Into<String>) -> Edited {
    Edited { outcome: Outcome::Rejected(m.into()), doc: None }
}

/// The edit of spec 2, in one transaction on the current document (created when absent). Rejections and limit failures store nothing.
/// An edit with nothing in it returns the document.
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
    if let Some(id) = e.event_id {
        if let Some(m) = policy::event_id_problem(id, c.token) {
            return Ok(rejected(m));
        }
        if id.starts_with("sum-") && who.actor != Actor::Summarizer {
            return Ok(rejected("event_id may not begin with sum-; that prefix is the summarizer's"));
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
    let add: Vec<(Section, String, Option<i64>)> = e
        .add
        .iter()
        .filter_map(|(s, t)| {
            let (source, t) = if who.actor == Actor::Agent { named(t) } else { (None, *t) };
            piece(s.name(), s.limit().1, t).map(|t| (*s, t, source))
        })
        .collect();
    if !excess.is_empty() {
        return Ok(Edited { outcome: Outcome::TooLong(excess), doc: None });
    }
    if let Some(l) = c.language.filter(|_| who.actor == Actor::Agent)
        && let Some(s) = goal.iter().chain(add.iter().map(|(_, t, _)| t)).find_map(|t| l.violating(t).first().copied())
    {
        return Ok(rejected(l.rejection(s)));
    }
    let mut remove = e.remove.clone();
    remove.sort_unstable();
    remove.dedup();
    // a named item joins the digest only when given, so an earlier edit replays as before
    let said: Vec<serde_json::Value> = add.iter().map(|(s, t, id)| id.map_or_else(|| json!([s.name(), t]), |id| json!([s.name(), t, id]))).collect();
    // an end is an empty goal in the digest, distinct from none
    let payload = sha256_hex(json!(["handoff", if end { Some("") } else { goal.as_deref() }, said, remove]).to_string().as_bytes());
    let key = e.event_id.map(policy::event_key);

    let now = policy::clock(tx, w)?.now;
    let at = Author { host: who.host.into(), session: who.session.map(String::from), at_ms: now, source: None };
    // looked up in this write transaction, so two edits of an empty worktree make one work
    let present = work_of(tx, worktree, now)?;
    if present.as_ref().is_some_and(|h| h.project != project) {
        return Ok(rejected(FOREIGN));
    }
    let done = |tx: &Connection, outcome: Outcome| -> rusqlite::Result<Edited> { Ok(Edited { outcome, doc: get(tx, project, worktree, now)? }) };
    let content = goal.is_some() || !add.is_empty() || !remove.is_empty();
    if !content && !end && key.is_none() {
        return done(tx, Outcome::Unchanged);
    }
    if let Some(k) = &key
        && let Some(sha) = tx.query_row("SELECT payload_sha FROM handoff_event WHERE worktree_id=?1 AND key=?2", params![worktree, k], |r| r.get::<_, String>(0)).optional()?
    {
        // the refusal answers no document, so no item of one counts as given
        return if sha == payload { done(tx, Outcome::Replayed) } else { Ok(Edited { outcome: Outcome::Conflict, doc: None }) };
    }
    for id in add.iter().filter_map(|(.., id)| *id) {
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
    let mut doc = load_at(tx, project, worktree, now)?.unwrap_or_else(|| Document {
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
    let new_goal = goal.filter(|g| *g != doc.goal);
    // an end is no `content`: alone it never restarts an expired document
    let ends = end && !expired && !doc.goal.is_empty();
    let mut added: Vec<(Section, String, Author)> = Vec::new();
    // live entries the edit repeats with the name of their item: the record is kept, nothing else is written
    let mut names: Vec<(i64, i64)> = Vec::new();
    for (s, t, source) in add {
        if let Some(i) = doc.items.iter().find(|i| i.section == s && i.text == t) {
            names.extend(source.filter(|_| i.by.source.is_none()).map(|source| (i.id, source)));
        } else if !added.iter().any(|(a, x, _)| *a == s && *x == t) {
            removing.extend(gone.iter().filter(|i| i.section == s && i.text == t).map(|i| i.id));
            let source = match source {
                Some(id) => Some(id),
                None => equal_item(tx, project, &t, now)?,
            };
            added.push((s, t, Author { source, ..at.clone() }));
        }
    }
    let mut over = Vec::new();
    for s in Section::ALL {
        let (max_items, max_chars) = s.limit();
        let texts: Vec<usize> = doc.items.iter().filter(|i| i.section == s).map(|i| i.text.chars().count()).chain(added.iter().filter(|(a, ..)| *a == s).map(|(_, t, _)| t.chars().count())).collect();
        if texts.len() > max_items {
            over.push(Excess { field: s.name(), unit: "items", max: max_items, actual: texts.len() });
        }
        let chars: usize = texts.iter().sum();
        if chars > max_chars {
            over.push(Excess { field: s.name(), unit: "characters", max: max_chars, actual: chars });
        }
    }
    if !over.is_empty() {
        return Ok(Edited { outcome: Outcome::TooLong(over), doc: None });
    }
    for (entry, source) in names {
        tx.execute("UPDATE handoff_item SET source_memory_id = ?2 WHERE id = ?1", [entry, source])?;
    }
    let changed = wipes || !removing.is_empty() || new_goal.is_some() || ends || !added.is_empty();
    if !changed {
        if let Some(k) = &key {
            let work = present.as_ref().map(|h| h.id);
            tx.execute("INSERT INTO handoff_event(worktree_id, key, payload_sha, revision, at_ms, work_id) VALUES (?1, ?2, ?3, NULL, ?4, ?5)", params![worktree, k, payload, now, work])?;
        }
        return done(tx, Outcome::Unchanged);
    }
    let ch = Change { restart: expired && content, remove: removing, goal: new_goal.map(|g| (g, at.clone())), end_goal: ends, add: added };
    let revision = apply(tx, (project, worktree, present.as_ref()), who, &ch, now, c.retention_ms, key.as_deref().map(|k| (k, payload.as_str())))?;
    done(tx, Outcome::Applied { revision })
}

// ---- deletions ----

/// Which documents a deletion reaches, ended works included.
#[derive(Debug, Clone, Copy)]
pub enum Within<'a> {
    /// The works of a project in one worktree: (project, worktree).
    Worktree(&'a str, &'a str),
    Project(&'a str),
    Everywhere,
}

/// What a deletion removes: what one session wrote, what came from checkpoints, or the whole goal and every item.
#[derive(Debug, Clone, Copy)]
pub enum Cut<'a> {
    Author(&'a str, &'a str),
    Sources(&'a [i64]),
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
        Cut::Sources(ids) => (
            format!("{h}goal_source IN (SELECT value FROM json_each(?2))"),
            format!("{i}source_memory_id IN (SELECT value FROM json_each(?2))"),
            vec![Value::Text(json!(ids).to_string())],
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
        Cut::Sources(ids) => {
            let ids = t(&json!(ids).to_string());
            let mut v = collect("SELECT work_id FROM handoff_item WHERE source_memory_id IN (SELECT value FROM json_each(?1))", vec![ids.clone()])?;
            v.extend(match within {
                Within::Worktree(_, x) => collect("SELECT id FROM handoff WHERE worktree_id=?2 AND goal_source IN (SELECT value FROM json_each(?1))", vec![ids, t(x)])?,
                Within::Project(x) => collect("SELECT id FROM handoff WHERE project_id=?2 AND goal_source IN (SELECT value FROM json_each(?1))", vec![ids, t(x)])?,
                Within::Everywhere => collect("SELECT id FROM handoff WHERE goal_source IN (SELECT value FROM json_each(?1))", vec![ids])?,
            });
            v
        }
        Cut::All => match within {
            Within::Worktree(_, x) => collect("SELECT id FROM handoff WHERE worktree_id=?1", vec![t(x)])?,
            Within::Project(x) => collect("SELECT id FROM handoff WHERE project_id=?1", vec![t(x)])?,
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
            Within::Everywhere => true,
        };
        if !reached || !(goal_hit || item_hit) {
            continue;
        }
        let restart = expires <= now;
        let all = matches!(what, Cut::All);
        let (items, goal_gone) = if restart {
            let goal: bool = conn.query_row("SELECT goal<>'' FROM handoff WHERE id=?1", [work], |r| r.get(0))?;
            (conn.execute("DELETE FROM handoff_item WHERE work_id=?1", [work])?, goal)
        } else {
            (conn.execute(&format!("DELETE FROM handoff_item WHERE work_id=?1 AND {item_plain}"), params_from_iter(std::iter::once(Value::Integer(work)).chain(args.clone())))?, goal_hit)
        };
        if goal_gone {
            conn.execute("UPDATE handoff SET goal='', goal_host=NULL, goal_session=NULL, goal_ms=NULL, goal_source=NULL, goal_expires_ms=NULL WHERE id=?1", [work])?;
        }
        let rev = policy::next_seq(conn)?;
        conn.execute(
            "UPDATE handoff SET revision=?2, updated_ms=?3, host=?4, base_rev=CASE WHEN ?5 THEN ?2 ELSE base_rev END, lapsed=CASE WHEN ?5 THEN 0 ELSE lapsed END WHERE id=?1",
            params![work, rev, now, who.host, all || restart],
        )?;
        hold(conn, work, retention_ms)?;
        record(conn, work, who, rev, &Flags { removed: items > 0, goal_changed: goal_gone, cleared: all || (restart && (items > 0 || goal_gone)) }, now)?;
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

// ---- lifetime ----

/// Prune, in the caller's transaction under the clock rule and the hold: a document goes `grace` after its expiry, with its
/// items and `handoff_rev` rows; a goal or entry of a document that stays goes `grace` after its own, without a revision, and a deleted open or
/// next entry is remembered in `lapsed`; `handoff_rev` and `handoff_event` rows older than `keep` go whatever their document. Returns the documents deleted.
pub fn prune(conn: &Connection, now: i64, grace: i64, keep: i64) -> rusqlite::Result<usize> {
    let gone = "SELECT id FROM handoff WHERE expires_ms + ?1 <= ?2";
    conn.execute(&format!("DELETE FROM handoff_item WHERE work_id IN ({gone})"), params![grace, now])?;
    conn.execute(&format!("DELETE FROM handoff_rev WHERE work_id IN ({gone})"), params![grace, now])?;
    let n = conn.execute("DELETE FROM handoff WHERE expires_ms + ?1 <= ?2", params![grace, now])?;
    conn.execute(
        "UPDATE handoff SET lapsed = 1 WHERE id IN (SELECT work_id FROM handoff_item WHERE expires_ms + ?1 <= ?2 AND section IN ('open', 'next'))",
        params![grace, now],
    )?;
    conn.execute("DELETE FROM handoff_item WHERE expires_ms + ?1 <= ?2", params![grace, now])?;
    conn.execute(
        "UPDATE handoff SET goal='', goal_host=NULL, goal_session=NULL, goal_ms=NULL, goal_source=NULL, goal_expires_ms=NULL WHERE goal_expires_ms + ?1 <= ?2",
        params![grace, now],
    )?;
    conn.execute("DELETE FROM handoff_rev WHERE at_ms + ?1 <= ?2", params![keep, now])?;
    conn.execute("DELETE FROM handoff_event WHERE at_ms + ?1 <= ?2", params![keep, now])?;
    Ok(n)
}
