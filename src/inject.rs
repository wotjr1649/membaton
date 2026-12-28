//! Injection assembly and the cursor (spec section 8).

use crate::anchor::Anchor;
use crate::delivery::{self, Entry, Missed, Record};
use crate::exclusion::{self, State};
use crate::handoff::{self, Document, Section};
use crate::policy::{self, Checkpoint, Row};
use crate::sanitize;
use crate::scope::{GitState, Host, Session, UNKNOWN_BRANCH};
use crate::settings::Settings;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::json;
use std::collections::HashSet;
use std::time::Instant;

/// Claude: at most 9,000 characters of output (below the host's 10,000).
pub const CLAUDE_MAX_CHARS: usize = 9000;
/// Codex: at most an estimated 2,200 tokens (below the default 2,500).
pub const CODEX_MAX_TOKENS: usize = 2200;
pub const DECISION_TITLE_CHARS: usize = 40;
/// A decision line shows its body's start after the title (0015 spec 3).
pub const DECISION_PREVIEW_CHARS: usize = 240;

/// The sentence on the labels, rendered only when a decision line carries one (0009 spec section 7).
pub const PREFACE: &str = "Labels: [reverify] check code; [expiring] expires soon.";

/// The line above the document a prompt carries when another session changed it (0028 spec 4).
pub const CHANGED_LINE: &str = "Handoff document changed by another session:";
/// The one line a prompt carries when another session emptied the document.
pub const CLEARED_LINE: &str = "Handoff document cleared by another session.";
/// The ledger source of a prompt block that carries the document, the cleared line or the line of an end.
pub const DOC_SOURCE: &str = "handoff";
/// The ledger source of a prompt block that carries the list of the live works (0051 spec 3).
pub const WORKS_SOURCE: &str = "works";

/// Resume rule per host (0009 spec section 7): false until that host's real-host check passes (plan B10, both hosts: D_off = 2P, D_on = D_drop = P).
pub const RESUME_SKIP_CLAUDE: bool = true;
pub const RESUME_SKIP_CODEX: bool = true;

/// The resume switch of `host`: the build constant; debug builds let `<home>/test-resume-skip` (`on` or `off`) force it.
pub fn resume_switch(host: Host, home: &std::path::Path) -> bool {
    if cfg!(debug_assertions) {
        match std::fs::read_to_string(home.join("test-resume-skip")).as_deref().map(str::trim) {
            Ok("on") => return true,
            Ok("off") => return false,
            _ => {}
        }
    }
    match host {
        Host::Claude => RESUME_SKIP_CLAUDE,
        Host::Codex => RESUME_SKIP_CODEX,
    }
}

/// A `resume` start whose newest `start` ledger row is `delivered` in this same transcript needs no new block.
fn resume_skips(conn: &Connection, ses: &Session, rec: Record, source: Option<&str>, on: bool) -> rusqlite::Result<bool> {
    let (true, Some("resume"), Some(path)) = (on, source, rec.path) else { return Ok(false) };
    let newest: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT state, transcript_path FROM delivery WHERE host=?1 AND session_id=?2 AND kind='start' ORDER BY served_ms DESC, rowid DESC LIMIT 1",
            params![ses.host.as_str(), ses.session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(newest.is_some_and(|(state, p)| state == "delivered" && p.as_deref() == Some(path)))
}

/// One Hangul syllable is 1 token; 3.5 other characters are 1 token (rounded up).
pub fn est_tokens(s: &str) -> usize {
    let (mut hangul, mut other) = (0usize, 0usize);
    for c in s.chars() {
        if ('\u{AC00}'..='\u{D7A3}').contains(&c) {
            hangul += 1;
        } else {
            other += 1;
        }
    }
    hangul + (other * 2).div_ceil(7)
}

/// The actual budget: `min(inject.session_start.max_tokens, host limit)`.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub host: Host,
    pub max_tokens: usize,
}

impl Budget {
    pub fn fits(&self, text: &str) -> bool {
        let t = est_tokens(text);
        t <= self.max_tokens
            && match self.host {
                Host::Claude => text.chars().count() <= CLAUDE_MAX_CHARS,
                Host::Codex => t <= CODEX_MAX_TOKENS,
            }
    }
}

/// The host limit alone, counted on the whole printed output.
pub fn host_fits(host: Host, out: &str) -> bool {
    Budget { host, max_tokens: usize::MAX }.fits(out)
}

/// What the prompt hook prints: the injection, or with a notice the JSON form (`additionalContext` only with text).
pub fn prompt_output(notice: Option<&str>, text: &str) -> String {
    let Some(n) = notice else { return text.to_string() };
    let mut h = json!({"hookEventName": "UserPromptSubmit"});
    if !text.is_empty() {
        h["additionalContext"] = json!(text);
    }
    json!({"systemMessage": n, "hookSpecificOutput": h}).to_string()
}

pub fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max.saturating_sub(1)).chain(['…']).collect()
    }
}

/// A decision body as one line, cut to `DECISION_PREVIEW_CHARS`.
fn preview(body: &str) -> String {
    cut(&body.replace('\n', " "), DECISION_PREVIEW_CHARS)
}

/// A decision line with its preview, if any: `- <title>[ labels] — <preview>`.
fn with_preview(line: &str, preview: Option<&String>) -> String {
    match preview.filter(|p| !p.is_empty()) {
        Some(p) => format!("{line} — {p}"),
        None => line.to_string(),
    }
}

pub fn ymd(ms: i64) -> String {
    // civil date from days since 1970-01-01 (UTC)
    let z = ms.div_euclid(policy::DAY) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

// ---- legacy checkpoint rows (read by `memory show` only: no checkpoint is written any more) ----

/// The head line `[host · date · branch@sha7]` of a checkpoint row.
pub fn head_line(r: &Row) -> String {
    let sha7 = r.head_sha.as_deref().map_or("-", |s| &s[..7]);
    format!("[{} · {} · {}@{}]", r.host, ymd(r.occurred_ms), r.branch.as_deref().unwrap_or(UNKNOWN_BRANCH), sha7)
}

fn checkpoint_lines(line: &mut dyn FnMut(&str), head: &str, c: &Checkpoint, relies: &[String]) {
    // continuation lines of a multi-line field are indented so they cannot pose as a heading
    let list = |line: &mut dyn FnMut(&str), name: &str, items: &[String]| {
        if !items.is_empty() {
            line(&format!("{name}:"));
            for it in items {
                line(&format!("- {}", it.replace('\n', "\n  ")));
            }
        }
    };
    line(head);
    line(&format!("Goal: {}", c.goal));
    list(line, "Changed", &c.changed);
    if !c.why.is_empty() {
        line(&format!("Why: {}", c.why.replace('\n', "\n  ")));
    }
    if !relies.is_empty() {
        line(&format!("Relies on: {}", relies.join("; ")));
    }
    list(line, "Tried", &c.verified);
    list(line, "Open", &c.open);
    list(line, "Next", &c.next);
}

/// The references of the `Relies on` line of a legacy checkpoint (0017 spec 7, table D): the standing decisions its body refers to that are
/// live in the row's project now, each with its id and as `#id title` with the title cut to 40; empty when none is left.
pub fn relies_items(conn: &Connection, r: &Row, now: i64) -> rusqlite::Result<Vec<(i64, String)>> {
    if r.kind != "checkpoint" {
        return Ok(Vec::new());
    }
    let found = policy::live_standing_titles(conn, &r.project_id, now, &policy::decisions_of(&r.body))?;
    Ok(found.iter().map(|(id, t)| (*id, format!("#{id} {}", cut(&t.replace('\n', " "), DECISION_TITLE_CHARS)))).collect())
}

/// A legacy checkpoint row in its old format, nothing cut, with its `Relies on` line resolved at `now` (`membaton show`).
pub fn checkpoint_block(conn: &Connection, r: &Row, now: i64) -> rusqlite::Result<String> {
    let mut out = Vec::new();
    let relies: Vec<String> = relies_items(conn, r, now)?.into_iter().map(|(_, line)| line).collect();
    checkpoint_lines(&mut |l| out.push(l.to_string()), &head_line(r), &Checkpoint::from_row(r), &relies);
    Ok(out.join("\n"))
}

// ---- the document in an injection ----

/// The most characters of a branch in a position of the head line.
const POSITION_BRANCH_CHARS: usize = 40;

/// Where a branch and HEAD stand, as the head line shows it (0044 spec 3). A detached HEAD's branch already names its commit. A long name
/// shows its beginning, or with `end` its end.
fn position(g: &GitState, end: bool) -> String {
    if g.branch == format!("(detached@{})", g.sha7()) {
        return g.branch.clone();
    }
    let over = g.branch.chars().count().saturating_sub(POSITION_BRANCH_CHARS);
    let name = if end && over > 0 { format!("…{}", g.branch.chars().skip(over + 1).collect::<String>()) } else { cut(&g.branch, POSITION_BRANCH_CHARS) };
    format!("{name}@{}", g.sha7())
}

/// The document of a block as it is sent: the head line with the count of other sessions' turns, and the items the reduction has kept.
#[derive(Debug, Clone)]
pub struct DocView {
    pub doc: Document,
    pub mark: Option<String>,
}

impl DocView {
    pub fn render(&self) -> String {
        self.doc.render_marked(self.mark.as_deref())
    }

    /// One step of the reduction: the last `changed` item, then the last `tried` item. False when neither is left; the goal, `agreed`, `open` and
    /// `next` are never taken.
    pub fn reduce(&mut self) -> bool {
        for s in [Section::Changed, Section::Tried] {
            if let Some(p) = self.doc.items.iter().rposition(|i| i.section == s) {
                self.doc.items.remove(p);
                return true;
            }
        }
        false
    }
}

/// Blocks 2-4 of the session-start injection, before and during truncation.
#[derive(Debug, Clone, Default)]
pub struct Assembly {
    /// Block 2: the worktree's handoff document.
    pub document: Option<DocView>,
    /// The other works that are live beside the document (0061 spec 3): the first thing the reduction takes, down to their count.
    pub others: handoff::Listing,
    /// In the document's place: the line of a work the summarizer ended and the list of the live works (spec 2.2, 2.3).
    pub ended: Option<String>,
    pub list: Option<handoff::Listing>,
    /// Block 3, the standing group first (0017 spec 8): newest `verified_ms`, a tie by the greater `seq`.
    pub standing: Vec<String>,
    pub standing_previews: Vec<String>,
    /// Block 3 lines, latest `verified_ms` first.
    pub cli: Vec<String>,
    pub agent: Vec<String>,
    /// The previews of the first lines of `cli` and `agent`, one per line; the reduction drops the last (oldest) first.
    pub cli_previews: Vec<String>,
    pub agent_previews: Vec<String>,
    /// The items of the lines of `standing`, `cli` and `agent`, in their order (the reduction takes lines from the end).
    pub standing_ids: Vec<i64>,
    pub cli_ids: Vec<i64>,
    pub agent_ids: Vec<i64>,
    /// Decisions left out (line limit and budget): "N more decisions (use memory_recall)".
    pub omitted: usize,
    /// The titles of facts and lessons of a session's first start, one line each, and the live facts, lessons and references that are not
    /// among them (0059 spec 2). No reduction takes them: they are added to what the reduction left.
    pub titles: Vec<String>,
    pub unlisted: usize,
    /// The recent turns of other sessions of a normal or late start ([crate::recent], 0026 item 4): after the decisions, and the first thing the
    /// reduction takes.
    pub recent: Option<crate::recent::Section>,
}

impl Assembly {
    pub fn is_empty(&self) -> bool {
        self.document.is_none() && self.ended.is_none() && self.list.is_none() && self.standing.is_empty() && self.cli.is_empty() && self.agent.is_empty() && self.omitted == 0 && self.titles.is_empty() && self.recent.is_none()
    }

    pub fn items(&self) -> usize {
        usize::from(self.document.is_some()) + usize::from(self.list.is_some()) + self.standing.len() + self.cli.len() + self.agent.len() + self.titles.len() + self.recent.as_ref().map_or(0, |r| r.items())
    }

    pub fn render(&self) -> String {
        let labelled = self.standing.iter().chain(&self.cli).chain(&self.agent).any(|l| l.ends_with(" [reverify]") || l.ends_with(" [expiring]"));
        let mut b = String::new();
        let mut line = |s: &str| {
            if !b.is_empty() {
                b.push('\n');
            }
            b.push_str(s);
        };
        if labelled {
            line(PREFACE);
        }
        if let Some(d) = &self.document {
            line(&d.render());
            if !self.others.is_empty() {
                line(&self.others.render_beside());
            }
        }
        if let Some(l) = &self.ended {
            line(l);
        }
        if let Some(l) = &self.list {
            line(&l.render());
        }
        for (name, lines, previews) in [
            ("Standing decisions (quoted from the user):", &self.standing, &self.standing_previews),
            ("Decisions entered through the CLI:", &self.cli, &self.cli_previews),
            ("Decisions written by agents:", &self.agent, &self.agent_previews),
        ] {
            if !lines.is_empty() {
                line(name);
                lines.iter().enumerate().for_each(|(i, l)| line(&with_preview(l, previews.get(i))));
            }
        }
        if self.omitted > 0 {
            line(&format!("{} more decisions (use memory_recall)", self.omitted));
        }
        if !self.titles.is_empty() {
            line("Facts and lessons (memory_get opens one by id):");
            self.titles.iter().for_each(|t| line(t));
            if self.unlisted > 0 {
                line(&format!("{} more facts, lessons and references (memory_recall searches them)", self.unlisted));
            }
        }
        if let Some(r) = &self.recent {
            line(&r.render());
        }
        sanitize::data_block(&b)
    }

    /// Truncation order: (0) the lines of the other works from the last, (1) the recent turns, (2) previews, agent, CLI then standing, oldest first, (3) agent decisions oldest first, (4) CLI
    /// decisions oldest first, (4b) standing decisions oldest first, (5) the document's `changed` items from the last, then its `tried` items
    /// from the last. The goal, `agreed`, `open` and `next` stay: when they alone exceed the budget the result stays over it (the caller
    /// judges the host limit).
    pub fn fit(&mut self, b: &Budget) {
        self.fit_to(&|t| b.fits(t));
    }

    /// The oldest of the recent turns goes, then the answers get shorter, then the section goes.
    fn cut_recent(&mut self) {
        if !self.recent.as_mut().is_some_and(|r| r.reduce()) {
            self.recent = None;
        }
    }

    /// `fit` against any test of the rendered text that is monotone in its length.
    pub fn fit_to(&mut self, fits: &dyn Fn(&str) -> bool) {
        let ok = |a: &Assembly| fits(&a.render());
        // the recent turns are held to their own 2,700 characters whatever the budget leaves
        while self.recent.as_ref().is_some_and(|r| !r.fits_own_limit()) {
            self.cut_recent();
        }
        while !ok(self) && self.others.reduce() {}
        while self.recent.is_some() && !ok(self) {
            self.cut_recent();
        }
        while !ok(self) && self.agent_previews.pop().is_some() {}
        while !ok(self) && self.cli_previews.pop().is_some() {}
        while !ok(self) && self.standing_previews.pop().is_some() {}
        while !ok(self) && self.agent.pop().is_some() {
            self.omitted += 1;
        }
        while !ok(self) && self.cli.pop().is_some() {
            self.omitted += 1;
        }
        while !ok(self) && self.standing.pop().is_some() {
            self.omitted += 1;
        }
        while !ok(self) && self.document.as_mut().is_some_and(DocView::reduce) {}
        // the list stands in the document's place: its lines go from the last, one stays
        while !ok(self)
            && let Some(l) = self.list.as_mut().filter(|l| l.lines.len() > 1)
        {
            l.lines.pop();
            l.more += 1;
        }
    }
}

/// What a session-start injection needs besides the database.
pub struct StartCtx<'a> {
    pub session: &'a Session,
    /// Current branch of the session's worktree, obtained with git before the call.
    pub git: &'a GitState,
    pub settings: &'a Settings,
}

/// The decisions of blocks 3 and 4 from the live rows (no truncation yet, no document, no recent turns). None when there is nothing.
pub fn assemble(conn: &Connection, cx: &StartCtx, now: i64) -> rusqlite::Result<Option<Assembly>> {
    let (ses, s) = (cx.session, cx.settings);
    let mut a = Assembly::default();

    // the decisions: of each trust group the labelled ones first by earliest expiry, then the newest by verified time and sequence
    // (the CLI group first, the agent group in what is left of the limit; 0017 spec 4) and a separate count for the omitted ones,
    // never the whole list (0018 spec 6)
    let line = |r: &Row| {
        let stale = now - r.verified_ms >= policy::ms(s.stale_reverify_after);
        let expiring = r.expires_ms - now <= policy::ms(s.stale_promote_before_expiry);
        format!(
            "- {}{}{}",
            cut(&r.title, DECISION_TITLE_CHARS),
            if stale { " [reverify]" } else { "" },
            if expiring { " [expiring]" } else { "" }
        )
    };
    let limit = s.session_start_decisions as usize;
    // a standing decision is only ever reverify-labelled: a flag (conflict, drift or age) or the review age reached; it never expires
    let standing = policy::standing_first(conn, &ses.project_id, now, limit)?;
    let stale_for = |r: &Row| now - r.verified_ms >= policy::ms(s.stale_standing_review_after);
    (a.standing, a.standing_previews) = (
        standing.iter().map(|(r, flagged)| format!("- {}{}", cut(&r.title, DECISION_TITLE_CHARS), if *flagged || stale_for(r) { " [reverify]" } else { "" })).collect(),
        standing.iter().map(|(r, _)| preview(&r.body)).collect(),
    );
    let of = |trust: &str, n: usize| policy::ordinary_first(conn, &ses.project_id, trust, now, s, n);
    let cli = of("user", limit - standing.len())?;
    let agent = of("agent", limit - standing.len() - cli.len())?;
    a.standing_ids = standing.iter().map(|(r, _)| r.id).collect();
    (a.cli_ids, a.agent_ids) = (cli.iter().map(|r| r.id).collect(), agent.iter().map(|r| r.id).collect());
    (a.cli, a.cli_previews) = (cli.iter().map(line).collect(), cli.iter().map(|r| preview(&r.body)).collect());
    (a.agent, a.agent_previews) = (agent.iter().map(line).collect(), agent.iter().map(|r| preview(&r.body)).collect());
    // counted per trust group, so each count walks the decision index and not the project's checkpoints
    let count = |trust: &str| policy::live_count(conn, "INDEXED BY memory_dec_trust", &ses.project_id, now, "m.kind = 'decision' AND m.trust = ?3 AND m.standing = 0", &[&trust]);
    let live_standing = policy::live_count(conn, "INDEXED BY standing_order", &ses.project_id, now, "m.standing = 1", &[])?;
    a.omitted = (live_standing + count("user")? + count("agent")?) as usize - a.standing.len() - a.cli.len() - a.agent.len();

    Ok((!a.is_empty()).then_some(a))
}

/// The codes of a start that carried no document ([injection](../docs/specs/injection.md)): `absent` (none or empty), `expired`, `unsure` (an
/// author's state could not be read) and `budget` (the always-kept parts did not fit the host limit). A `metrics` row `handoff_none:<code>` records one.
pub const NONE_CODES: [&str; 5] = ["absent", "expired", "unsure", "budget", "choose"];

/// The `metrics` point of a code.
pub const NONE_POINT: &str = "handoff_none:";

/// One `metrics` row; not shown in the injection.
fn record(tx: &Transaction, s: &Settings, ses: &Session, at: i64, point: &str, (items, text): (usize, &str), t0: Instant) -> rusqlite::Result<()> {
    if s.metrics_enabled {
        tx.execute(
            "INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                at,
                ses.host.as_str(),
                ses.session_id,
                point,
                items as i64,
                text.chars().count() as i64,
                est_tokens(text) as i64,
                t0.elapsed().as_millis() as i64
            ],
        )?;
    }
    Ok(())
}

/// The `metrics` row of a start that had to withhold recent turns (`recent_withheld:<code>`, zero items, no text), beside its usual row.
fn withheld_row(tx: &Transaction, s: &Settings, ses: &Session, at: i64, code: Option<&'static str>, t0: Instant) -> rusqlite::Result<()> {
    match code {
        Some(c) => record(tx, s, ses, at, &format!("{}{c}", crate::recent::WITHHELD_POINT), (0, ""), t0),
        None => Ok(()),
    }
}

/// The anchored items an answer to this session could carry, each with its anchors: read before the serving transaction, so that their files
/// are read without the connection. With `start` the decisions a start block would choose are among them. An item an answer carries beside
/// these is shown as stored.
pub fn cited(conn: &Connection, ses: &Session, s: &Settings, w: i64, start: bool) -> rusqlite::Result<Vec<(i64, Vec<Anchor>)>> {
    if !conn.query_row("SELECT EXISTS(SELECT 1 FROM item_anchor)", [], |r| r.get::<_, bool>(0))? {
        return Ok(Vec::new());
    }
    let mut ids: Vec<i64> = Vec::new();
    if start {
        for trust in ["user", "agent"] {
            ids.extend(policy::ordinary_first(conn, &ses.project_id, trust, w, s, s.session_start_decisions as usize)?.iter().map(|r| r.id));
        }
    }
    let max = s.prompt_delta_max_items as usize;
    if max > 0 {
        ids.extend(delta_rows(conn, ses, w, (cursor(conn, ses)?, i64::MAX), max)?.iter().map(|r| r.id));
        for m in delivery::missed(conn, ses)? {
            if let Some(range) = m.from_seq.zip(m.upto_seq) {
                ids.extend(delta_rows(conn, ses, w, range, 100)?.iter().map(|r| r.id));
            }
        }
    }
    ids.extend(handoff::work_sources(conn, &ses.worktree_id)?);
    ids.sort_unstable();
    ids.dedup();
    policy::cited(conn, &ids)
}

/// A session-start answer was served: the cursor moves to the current maximum seq.
fn started(tx: &Transaction, ses: &Session) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE session SET cursor_seq = max(cursor_seq, ?3), start_served = 1 WHERE host=?1 AND session_id=?2",
        params![ses.host.as_str(), ses.session_id, policy::max_seq(tx)?],
    )?;
    Ok(())
}

// ---- reading the document for an answer ----

/// The document of the session's work as an answer finds it.
#[derive(Debug, Clone)]
pub enum Doc {
    /// Live and not empty.
    Live(Box<Document>),
    /// Live and empty (never carried; the cleared line may be).
    Empty(Box<Document>),
    Absent,
    Expired,
    /// An author's state cannot be established: nothing of it is sent, nothing recorded as delivered.
    Withheld,
}

/// The document of `own`, the session's work. A session without one has no document; what stands in the worktree then only names the code of
/// its start. A work the summarizer ended is not sent.
fn read_doc(conn: &Connection, home: &std::path::Path, ses: &Session, own: Option<&handoff::Work>, w: i64) -> rusqlite::Result<Doc> {
    let Some(own) = own else {
        let now = policy::clock(conn, w)?.now;
        let expired = handoff::load_at(conn, &ses.project_id, &ses.worktree_id, now)?.is_some_and(|d| !d.live(now));
        return Ok(if expired { Doc::Expired } else { Doc::Absent });
    };
    if own.ended_by_summarizer() {
        return Ok(Doc::Absent);
    }
    Ok(match handoff::read_work(conn, home, own.id, w)? {
        handoff::Read::Withheld => Doc::Withheld,
        handoff::Read::Doc(Some(d)) if d.is_empty() => Doc::Empty(d),
        handoff::Read::Doc(Some(d)) => Doc::Live(d),
        handoff::Read::Doc(None) => Doc::Expired,
    })
}

/// The session's work in this worktree, when it is bound to one (0051 spec 1.2).
fn own_work(conn: &Connection, ses: &Session) -> rusqlite::Result<Option<handoff::Work>> {
    Ok(handoff::bound(conn, ses.host.as_str(), &ses.session_id)?.filter(|h| h.worktree == ses.worktree_id && h.project == ses.project_id))
}

/// The line of a session whose work the summarizer ended (0051 spec 2.3), with the author of its text and the item that records; None when
/// no text of the work may be shown.
fn ended_line(conn: &Connection, home: &std::path::Path, s: &Settings, h: &handoff::Work, drifted: Option<&HashSet<i64>>, w: i64) -> rusqlite::Result<Option<handoff::Headline>> {
    let Some((goal, by, source)) = handoff::headline(conn, home, h.id, drifted, w)? else { return Ok(None) };
    let last = handoff::last_day(h, policy::ms(s.retention_grace));
    Ok(Some((format!("Work {} \"{goal}\" was ended by its summary. Until {} the next prompt or edit brings it back.", h.id, ymd(last)), by, source)))
}

/// What an answer reads before it places the document: the recent turns, the count of other sessions' turns for the head line and the document,
/// and what stands beside it or in its place (0051 spec 2).
pub struct Judged {
    pub recent: crate::recent::Start,
    pub mark: Option<String>,
    pub doc: Doc,
    /// The other works beside a live document: with their lines for a start that is not one after compaction, else how many.
    pub others: handoff::Listing,
    /// The line of an end and the item its text records.
    pub ended: Option<(String, Option<i64>)>,
    pub list: Option<handoff::Listing>,
}

/// Reads in the order recent turns, count, document, then judges the receiver and every session the reads named once more: each read can
/// adopt a marker, and an answer is checked after the last one, whatever the fit. A session found excluded by that look sends the reads again
/// (the marker is recorded now); the receiver excluded, or reads that never settle, serve nothing (None).
#[allow(clippy::too_many_arguments)]
fn judged(conn: &Connection, ses: &Session, s: &Settings, rec: Record, w: i64, now: i64, with_recent: bool, branch: Option<&str>) -> rusqlite::Result<Option<Judged>> {
    let home = rec.home();
    for _ in 0..4 {
        let fresh = crate::recent::Fresh::new(rec.recent, ses, s);
        let recent = if with_recent { crate::recent::start(conn, &fresh, now)? } else { crate::recent::Start::default() };
        let mark = fresh.mark(conn, now)?;
        let own = own_work(conn, ses)?;
        let mut doc = read_doc(conn, home, ses, own.as_ref(), w)?;
        if exclusion::state(conn, home, ses.host.as_str(), &ses.session_id)? != State::Normal {
            return Ok(None);
        }
        let mut named = fresh.sources();
        if let Doc::Live(d) | Doc::Empty(d) = &doc {
            named.extend(d.authors());
        }
        // entries of conflicted or drifted items are in no injected document; one that then holds nothing is not carried
        if let Doc::Live(d) | Doc::Empty(d) = &mut doc
            && handoff::leave_out(conn, d, now, rec.drifted)?
            && d.is_empty()
        {
            doc = Doc::Absent;
        }
        let (mut others, mut ended, mut list) = (handoff::Listing::default(), None, None);
        match &doc {
            Doc::Live(d) if with_recent => {
                others = handoff::listing(conn, home, &ses.project_id, &ses.worktree_id, Some(d.work), branch, rec.drifted, w)?;
                named.extend(others.authors.iter().cloned());
            }
            Doc::Live(d) => others.more = handoff::live_works(conn, &ses.project_id, &ses.worktree_id, now, -1)?.iter().filter(|h| h.id != d.work).count(),
            Doc::Withheld => {}
            _ => {
                if let Some(h) = own.as_ref().filter(|h| h.ended_by_summarizer())
                    && let Some((line, by, source)) = ended_line(conn, home, s, h, rec.drifted, w)?
                {
                    ended = Some((line, source));
                    named.push(by);
                }
                let l = handoff::listing(conn, home, &ses.project_id, &ses.worktree_id, own.as_ref().map(|h| h.id), branch, rec.drifted, w)?;
                if !l.is_empty() {
                    named.extend(l.authors.iter().cloned());
                    list = Some(l);
                }
            }
        }
        let mut settled = true;
        for (h, sid) in named.into_iter().filter(|(_, sid)| !sid.is_empty()) {
            settled &= exclusion::state(conn, home, &h, &sid)? == State::Normal;
        }
        if settled {
            return Ok(Some(Judged { recent, mark, doc, others, ended, list }));
        }
    }
    Ok(None)
}

/// The start text of an answer from what was judged: the decisions, the recent turns (not after compaction) and the live non-empty document, fitted
/// as `full` (the configured budget with the host limit) says; the always-kept parts of the document stay above the configured budget while they fit
/// `host_only`, and when they do not the document is left out (`budget`) and the rest is fitted alone.
#[derive(Default)]
struct Built {
    /// What `text` renders; empty with an empty text.
    a: Assembly,
    /// The items the text gives: those of its lines and those its document entries record.
    shown: Vec<i64>,
    items: usize,
    text: String,
    /// The revision of the document the text carries.
    doc_rev: Option<i64>,
    /// Why a document is not in it.
    none: Option<&'static str>,
}

/// `with_doc` false leaves a document out whatever was read (a copy this answer already carries).
#[allow(clippy::too_many_arguments)]
fn build_start(conn: &Connection, cx: &StartCtx, now: i64, j: &Judged, drifted: Option<&HashSet<i64>>, (compact, with_doc): (bool, bool), full: &dyn Fn(&str) -> bool, host_only: &dyn Fn(&str) -> bool) -> rusqlite::Result<Option<Built>> {
    let mut a = assemble(conn, cx, now)?.unwrap_or_default();
    // an ordinary decision that is conflicted or drifted here is left out and counted with the others not shown
    for (lines, previews, ids) in [(&mut a.cli, &mut a.cli_previews, &mut a.cli_ids), (&mut a.agent, &mut a.agent_previews, &mut a.agent_ids)] {
        for k in (0..ids.len()).rev() {
            if policy::left_out(conn, ids[k], now, drifted)? {
                lines.remove(k);
                previews.remove(k);
                ids.remove(k);
                a.omitted += 1;
            }
        }
    }
    if !compact {
        a.recent = j.recent.section.clone();
    }
    let mut none = match &j.doc {
        Doc::Live(d) if with_doc => {
            a.document = Some(DocView { doc: (**d).clone(), mark: j.mark.clone() });
            a.others = j.others.clone();
            while compact && a.others.reduce() {}
            None
        }
        Doc::Live(_) => None,
        Doc::Empty(_) | Doc::Absent => Some("absent"),
        Doc::Expired => Some("expired"),
        Doc::Withheld => Some("unsure"),
    };
    // one copy to an answer: what stands in the document's place goes where the document would
    if with_doc {
        a.ended = j.ended.as_ref().map(|(line, _)| line.clone());
        a.list = j.list.clone();
        if a.list.is_some() {
            none = Some("choose");
        }
    }
    if a.is_empty() {
        return Ok(None);
    }
    a.fit_to(full);
    let mut text = a.render();
    if !full(&text) && !((a.document.is_some() || a.list.is_some() || a.ended.is_some()) && host_only(&text)) {
        let taken = [a.document.take().is_some(), a.list.take().is_some(), a.ended.take().is_some()];
        if taken.contains(&true) {
            none = Some("budget");
            if a.is_empty() {
                return Ok(Some(Built { none, ..Default::default() }));
            }
            a.fit_to(full);
            text = a.render();
        }
        // the least the start can say is over the configured budget: nothing is injected (never a block past the configured budget)
        if !full(&text) {
            return Ok(Some(Built { none, ..Default::default() }));
        }
    }
    // a list takes a new number of the sequence, so that the marks of the document hold for it (0051 spec 2.2)
    let doc_rev = match (&a.document, &a.list) {
        (Some(d), _) => Some(d.doc.revision),
        (None, Some(_)) => Some(policy::next_seq(conn)?),
        (None, None) => None,
    };
    let mut shown: Vec<i64> =
        a.standing_ids.iter().take(a.standing.len()).chain(a.cli_ids.iter().take(a.cli.len())).chain(a.agent_ids.iter().take(a.agent.len())).copied().collect();
    if let Some(d) = &a.document {
        shown.extend(handoff::sources(&d.doc).chain(a.others.sources()));
    }
    if a.ended.is_some() {
        shown.extend(j.ended.as_ref().and_then(|(_, source)| *source));
    }
    shown.extend(a.list.iter().flat_map(|l| l.sources()));
    Ok(Some(Built { shown, items: a.items(), text, doc_rev, none, a }))
}

/// The titles a list has at most, their characters, and the estimated tokens a list makes a block longer by at most (0059 spec 2).
const TITLES: usize = 20;
const TITLE_CHARS: usize = 60;
const TITLES_TOKENS: usize = 300;

/// Adds the list of titles to a built start: as many lines from the newest as fit `host_only` and the list's own room, which is beside the
/// configured budget and never taken from the rest. Without room for one line the start stays as it is. An item in conflict is
/// passed; whether one drifted is not asked, so that no file is read for the list. Returns the items listed.
fn add_titles(conn: &Connection, cx: &StartCtx, now: i64, x: &mut Built, host_only: &dyn Fn(&str) -> bool) -> rusqlite::Result<Vec<i64>> {
    let project = &cx.session.project_id;
    let (mut ids, mut lines) = (Vec::new(), Vec::new());
    for (id, title) in policy::newest_titles(conn, project, now)? {
        if ids.len() == TITLES {
            break;
        }
        if !policy::left_out(conn, id, now, None)? {
            ids.push(id);
            lines.push(format!("- [{id}] {}", cut(&title, TITLE_CHARS)));
        }
    }
    if ids.is_empty() {
        return Ok(ids);
    }
    let live = policy::titles_live(conn, project, now)?;
    let room = est_tokens(&x.text) + TITLES_TOKENS.min(cx.settings.session_start_max_tokens as usize / 4);
    let mut a = std::mem::take(&mut x.a);
    a.titles = lines;
    while !a.titles.is_empty() {
        a.unlisted = live.saturating_sub(a.titles.len());
        let text = a.render();
        if est_tokens(&text) <= room && host_only(&text) {
            (x.items, x.text) = (a.items(), text);
            break;
        }
        a.titles.pop();
    }
    ids.truncate(a.titles.len());
    Ok(ids)
}

/// A start served the document: `doc_seen` moves to its revision at serve (as `cursor_seq` does), `doc_served` records it and nothing is owed.
fn serve_at_start(tx: &Transaction, ses: &Session, rev: i64) -> rusqlite::Result<()> {
    tx.execute("UPDATE session SET doc_seen = max(doc_seen, ?3), doc_served = ?3, doc_owed = 0 WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id, rev])?;
    Ok(())
}

/// A prompt or a resend carried the document (or the cleared line): `doc_served` records the revision; the hook's ack moves `doc_seen`.
fn serve_copy(tx: &Transaction, ses: &Session, rev: i64) -> rusqlite::Result<()> {
    tx.execute("UPDATE session SET doc_served = ?3 WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id, rev])?;
    Ok(())
}

/// The document was withheld from an answer: an ack of an earlier serve no longer matches, and the document is owed.
fn owe(tx: &Transaction, ses: &Session) -> rusqlite::Result<()> {
    tx.execute("UPDATE session SET doc_served = 0, doc_owed = 1 WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id])?;
    Ok(())
}

/// Session start and right after compaction: the injection text (empty when there is nothing),
/// then `cursor_seq` moves to the current maximum seq and the metrics row is written. A data block gets its
/// ledger row (0004 section 2) with the hook's `source` and the revision of the document it carries; the session is marked `start_served`
/// and, with a document, `doc_seen` moves to its revision.
/// With `skip_on` a resume start the ledger shows delivered is answered with nothing (no block, ledger row or cursor
/// move) and one `session_resume_skip` metrics row.
/// `notice` is the daemon's notice for this answer: the host limit counts the whole printed output with it
/// (shortcut: the hook's own rare notices, proxy, start failure and update, are not counted; they are short).
pub fn session_start(conn: &mut Connection, cx: &StartCtx, rec: Record, source: Option<&str>, notice: Option<&str>, skip_on: bool, w: i64) -> rusqlite::Result<String> {
    let t0 = Instant::now();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // U120: judged again under the write lock, so a switch made since the hook looked is never served past
    if exclusion::is_marked(&tx, cx.session.host.as_str(), &cx.session.session_id)? {
        return Ok(String::new());
    }
    let now = policy::clock(&tx, w)?.now;
    // every start decides which work the session belongs to (0051 spec 1.1)
    handoff::bind_session(&tx, rec.home(), cx.session, source == Some("clear"), rec.visit, w)?;
    if resume_skips(&tx, cx.session, rec, source, skip_on)? {
        record(&tx, cx.settings, cx.session, now, "session_resume_skip", (0, ""), t0)?;
        tx.commit()?;
        return Ok(String::new());
    }
    // 0026 item 4: a normal or late start (never the one after compaction) adds the recent turns of other sessions, best effort
    let compact = source == Some("compact");
    let Some(mut j) = judged(&tx, cx.session, cx.settings, rec, w, now, !compact, Some(&cx.git.branch))? else {
        tx.commit()?;
        return Ok(String::new());
    };
    // 0044 spec 3: a take-over says that git is elsewhere than where the document's last writer stopped, after the count of turns
    let mut moved = false;
    if let Some(here) = rec.here.filter(|_| !compact)
        && let Some(was) = handoff::writer_stop(&tx, rec.home(), &cx.session.worktree_id, (cx.session.host.as_str(), &cx.session.session_id))?
        && was != *here
    {
        let alike = was.branch != here.branch && cut(&was.branch, POSITION_BRANCH_CHARS) == cut(&here.branch, POSITION_BRANCH_CHARS);
        let (then, at) = (position(&was, alike), position(here, alike));
        // two places that read the same are not shown
        if then != at {
            let clause = format!("its last writer stopped at {then}, now {at}");
            j.mark = Some(j.mark.take().map_or_else(|| clause.clone(), |m| format!("{m} · {clause}")));
            moved = true;
        }
    }
    let b = Budget { host: cx.session.host, max_tokens: cx.settings.session_start_max_tokens as usize };
    let full = |t: &str| b.fits(t) && host_fits(b.host, &crate::hookcli::session_start_output(notice, t));
    let host_only = |t: &str| host_fits(b.host, &crate::hookcli::session_start_output(notice, t));
    let mut built = build_start(&tx, cx, now, &j, rec.drifted, (compact, true), &full, &host_only)?.unwrap_or_else(|| Built { none: doc_none(&j.doc), ..Default::default() });
    // the list of titles comes with the first start of a session alone
    let listed = if delivery::start_served(&tx, cx.session)? { Vec::new() } else { add_titles(&tx, cx, now, &mut built, &host_only)? };
    let Built { items, text, doc_rev, none, shown, .. } = built;
    // recorded before the answer leaves: a failure is that of any database error, and nothing of the block is sent
    policy::record_shown(&tx, cx.session.host.as_str(), &cx.session.session_id, &shown)?;
    policy::record_listed(&tx, cx.session.host.as_str(), &cx.session.session_id, &listed)?;
    delivery::insert(&tx, cx.session, &text, &Entry { kind: "start", source, attempt: 1, due: false, seqs: None, doc_rev }, rec, w)?;
    started(&tx, cx.session)?;
    match (doc_rev, &j.doc) {
        (Some(rev), _) => serve_at_start(&tx, cx.session, rev)?,
        (None, Doc::Withheld) => owe(&tx, cx.session)?,
        _ => {}
    }
    record(&tx, cx.settings, cx.session, now, "session_start", (items, &text), t0)?;
    if moved && matches!(j.doc, Doc::Live(_)) && doc_rev.is_some() {
        record(&tx, cx.settings, cx.session, now, "git_moved", (0, ""), t0)?;
    }
    if let Some(code) = none {
        record(&tx, cx.settings, cx.session, now, &format!("{NONE_POINT}{code}"), (0, ""), t0)?;
    }
    withheld_row(&tx, cx.settings, cx.session, now, if compact { None } else { j.recent.withheld }, t0)?;
    tx.commit()?;
    Ok(text)
}

/// The code of a start that has no text and so no `Built`: what the document read said.
fn doc_none(d: &Doc) -> Option<&'static str> {
    match d {
        Doc::Live(_) => None,
        Doc::Empty(_) | Doc::Absent => Some("absent"),
        Doc::Expired => Some("expired"),
        Doc::Withheld => Some("unsure"),
    }
}

// ---- the prompt ----

/// A prompt delta: the text and the largest seq it served (the value the hook acks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta {
    pub text: String,
    pub served_seq: i64,
}

fn cursor(conn: &Connection, ses: &Session) -> rusqlite::Result<i64> {
    conn.query_row("SELECT cursor_seq FROM session WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id], |r| r.get(0))
}

/// The delta targets (section 8, U133) of `from < seq <= upto`: the project's live decisions and preferences of other sessions through the one
/// partial index of those. Parameters: `?1` now, `?2` project, `?3` from, `?4` host and `?5` session of the reader, `?6` upto.
/// `what` selects the columns, or `count(*) AS n`.
const DELTA_LIVE: &str = "m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND m.seq > ?3 AND m.seq <= ?6 AND NOT (m.host = ?4 AND m.session_id IS ?5)";

fn delta_branches(what: &str) -> String {
    format!("SELECT {what} FROM memory m INDEXED BY memory_delta WHERE {DELTA_LIVE} AND m.kind IN ('decision','preference')")
}

/// The first `limit` delta rows in ascending `seq` (production text, so the load tests can check its plan).
pub fn delta_page_sql(limit: usize) -> String {
    format!("{} ORDER BY m.seq LIMIT {limit}", delta_branches(policy::COLS))
}

/// How many delta rows a range holds (U135): counted from index entries, never a row's body.
pub fn delta_count_sql() -> String {
    format!("SELECT sum(n) FROM ({})", delta_branches("count(*) AS n"))
}

fn delta_rows(conn: &Connection, ses: &Session, now: i64, (from, upto): (i64, i64), limit: usize) -> rusqlite::Result<Vec<Row>> {
    policy::rows_of(conn, &delta_page_sql(limit), params![now, ses.project_id, from, ses.host.as_str(), ses.session_id, upto])
}

fn delta_count(conn: &Connection, ses: &Session, now: i64, (from, upto): (i64, i64)) -> rusqlite::Result<usize> {
    let n: Option<i64> = conn.prepare_cached(&delta_count_sql())?.query_row(params![now, ses.project_id, from, ses.host.as_str(), ses.session_id, upto], |r| r.get(0))?;
    Ok(n.unwrap_or(0) as usize)
}

/// Every prompt: titles (a decision with its preview) left by other sessions since the cursor, ascending seq, at most
/// `inject.prompt_delta.max_items` (0 turns it off), without writing: the items shown, the text with its served seq and the ids of the rows in
/// it, None when it does not fit. An ordinary decision that is conflicted or drifted here is passed over; when that leaves nothing of the page,
/// the text is empty and the served seq is what the cursor passes. Alone in the answer it shrinks to the most items that fit, so a delta too large for the
/// host limit never stalls the session. Only the first `max` rows are read; the rest is a count (0018 spec 6).
fn delta(conn: &Connection, ses: &Session, s: &Settings, now: i64, drifted: Option<&HashSet<i64>>, fits: &dyn Fn(&str) -> bool, alone: bool) -> rusqlite::Result<Option<(usize, Delta, Vec<i64>)>> {
    let max = s.prompt_delta_max_items as usize;
    if max == 0 {
        return Ok(None);
    }
    let range = (cursor(conn, ses)?, i64::MAX);
    let rows = delta_rows(conn, ses, now, range, max)?;
    // a full read means there may be more; fewer rows than the limit are all of them
    let total = if rows.len() < max { rows.len() } else { delta_count(conn, ses, now, range)? };
    let most = rows.len();
    let least = if alone { 1 } else { most };
    let out: Vec<bool> = rows.iter().map(|r| Ok(!r.standing && policy::left_out(conn, r.id, now, drifted)?)).collect::<rusqlite::Result<_>>()?;
    if let Some(last) = rows.last().filter(|_| out.iter().all(|x| *x)) {
        return Ok(Some((0, Delta { text: String::new(), served_seq: last.seq }, Vec::new())));
    }
    for k in (least..=most).rev() {
        let shown: Vec<&Row> = rows[..k].iter().zip(&out).filter(|(_, out)| !**out).map(|(r, _)| r).collect();
        if let Some((mut d, ids)) = render_delta(&shown, total - (k - shown.len()), true).filter(|(d, _)| fits(&d.text)) {
            d.served_seq = rows[k - 1].seq;
            return Ok(Some((ids.len(), d, ids)));
        }
    }
    Ok(None)
}

/// The delta text being built: the heading and one entry per row.
struct Block<'a> {
    text: String,
    ids: Vec<i64>,
    served: i64,
    /// The host fitting of the completed block (monotone in its length): once the text so far does not fit, no row is added
    /// and the block is not sent, so a range that grew never builds more text than the limit allows.
    fits: Option<&'a dyn Fn(&str) -> bool>,
    over: bool,
}

impl<'a> Block<'a> {
    fn new(fits: Option<&'a dyn Fn(&str) -> bool>) -> Block<'a> {
        Block { text: String::from("Changes from other sessions:"), ids: Vec::new(), served: 0, fits, over: false }
    }

    fn add(&mut self, r: &Row, previews: bool) {
        if self.over {
            return;
        }
        // the standing group is marked in a delta line (0017 spec 8)
        let line = if r.standing { format!("- [standing {} · {}] {}", r.kind, r.host, r.title) } else { format!("- [{} · {}] {}", r.kind, r.host, r.title) };
        self.text.push_str(&format!("\n{}", if previews { with_preview(&line, Some(&preview(&r.body))) } else { line }));
        self.ids.push(r.id);
        self.served = r.seq;
        self.over = self.fits.is_some_and(|f| !f(&sanitize::data_block(&self.text)));
    }

    /// The block with `more` rows left for the next prompt, None when no row was added or the text passed the host limit.
    fn finish(mut self, more: usize) -> Option<Listed> {
        if self.ids.is_empty() || self.over {
            return None;
        }
        if more > 0 {
            self.text.push_str(&format!("\n{more} more at the next prompt"));
        }
        Some((Delta { text: sanitize::data_block(&self.text), served_seq: self.served }, self.ids))
    }
}

/// A delta block and the items it lists.
type Listed = (Delta, Vec<i64>);

/// The delta block of `shown` (ascending seq, the first rows of a range of `total`), None when there is none.
fn render_delta(shown: &[&Row], total: usize, previews: bool) -> Option<Listed> {
    let mut b = Block::new(None);
    for r in shown {
        b.add(r, previews);
    }
    b.finish(total.saturating_sub(shown.len()))
}

/// A whole range again (a missed prompt sent anew), read in pages of 100 rows so only a page is held at a time, and rendered only until the
/// text stops fitting (`fits`, on the completed block's text). None: it did not fit, or no live row is left (the flag tells which).
fn range_delta(conn: &Connection, ses: &Session, now: i64, (from, upto): (i64, i64), previews: bool, drifted: Option<&HashSet<i64>>, fits: &dyn Fn(&str) -> bool) -> rusqlite::Result<(Option<Listed>, bool)> {
    const PAGE: usize = 100;
    let (mut block, mut after) = (Block::new(Some(fits)), from);
    loop {
        let page = delta_rows(conn, ses, now, (after, upto), PAGE)?;
        for r in &page {
            if !r.standing && policy::left_out(conn, r.id, now, drifted)? {
                continue;
            }
            block.add(r, previews);
            if block.over {
                return Ok((None, true));
            }
        }
        match page.last() {
            Some(r) if page.len() == PAGE => after = r.seq,
            _ => return Ok((block.finish(0), false)),
        }
    }
}

/// The prompt hook's answer (0004 section 3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    /// What the hook prints.
    pub output: String,
    /// The last seq of a delta, for `/hook/ack`.
    pub seq: Option<i64>,
    /// The revision of the document (or of the cleared line) the answer carries, for `/hook/ack`.
    pub doc: Option<i64>,
    /// The `lost` rows the notice reports; the hook's ack marks them shown.
    pub lost: Vec<String>,
    /// The session was served: registered in this project and worktree, and not switched off. Only then is the prompt captured as a turn.
    pub served: bool,
    /// The answer carries the line on another project.
    pub lined: bool,
}

/// What a prompt answer needs besides the database.
pub struct PromptCtx<'a> {
    pub session: &'a Session,
    pub settings: &'a Settings,
    /// The branch for a start part (`delivery::needs_start`), never read with git in the prompt's path.
    pub git: Option<&'a GitState>,
    pub record: Record<'a>,
}

/// Every prompt, in one transaction, all within the host limit counted on the whole printed output: the notice
/// of unshown `lost` rows, (1) a late start injection when `start_served = 0`, (2) each `missed` row rendered
/// again from live memory under a new nonce, (3) the document when another session changed it, (4) the decision delta, only if it fits, (5) the line on
/// another project that the prompt names. A part that does not fit waits.
pub fn prompt_answer(conn: &mut Connection, cx: &PromptCtx, w: i64) -> rusqlite::Result<Answer> {
    prompt_answer_with(conn, cx, w, None)
}

/// Whether a `handoff_rev` row of `work` in the range `seen < revision <= rev` names an actor other than the session (rows read by primary key, at most
/// 64; more, or a range that starts below the oldest kept row, counts as found). The summarizer's and an agent's row name the session they
/// were made for; `user` and `migration` name none, so they are always another's.
fn found_in_range(conn: &Connection, ses: &Session, work: i64, seen: i64, rev: i64) -> rusqlite::Result<bool> {
    type R = (String, Option<String>, Option<String>);
    let rows: Vec<R> = conn
        .prepare_cached("SELECT actor, host, session_id FROM handoff_rev WHERE work_id=?1 AND revision > ?2 AND revision <= ?3 ORDER BY revision LIMIT 65")?
        .query_map(params![work, seen, rev], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    if rows.len() > 64 {
        return Ok(true);
    }
    if seen > 0 {
        let oldest: Option<i64> = conn.query_row("SELECT min(revision) FROM handoff_rev WHERE work_id=?1", [work], |r| r.get(0))?;
        if oldest.is_none_or(|o| seen < o) {
            return Ok(true);
        }
    }
    Ok(rows.iter().any(|(actor, host, sid)| !(matches!(actor.as_str(), "agent" | "summarizer") && host.as_deref() == Some(ses.host.as_str()) && sid.as_deref() == Some(ses.session_id.as_str()))))
}

/// Whether the edit that made `rev` the revision of `work` was this session's own.
fn own_edit(conn: &Connection, ses: &Session, work: i64, rev: i64) -> rusqlite::Result<bool> {
    let row: Option<(String, Option<String>, Option<String>)> = conn
        .query_row("SELECT actor, host, session_id FROM handoff_rev WHERE work_id=?1 AND revision=?2", params![work, rev], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    Ok(row.is_some_and(|(actor, host, sid)| matches!(actor.as_str(), "agent" | "summarizer") && host.as_deref() == Some(ses.host.as_str()) && sid.as_deref() == Some(ses.session_id.as_str())))
}

/// The document as a prompt carries it, under `CHANGED_LINE` (`heading`) or alone, in a block of its own: the items reduced from the last
/// `changed`, then the last `tried`, until the whole answer fits the host limit. None when the goal, `agreed`, `open` and `next` do not fit.
fn doc_block(view: &mut DocView, heading: bool, fits: &dyn Fn(&str) -> bool) -> Option<String> {
    loop {
        let body = if heading { format!("{CHANGED_LINE}\n{}", view.render()) } else { view.render() };
        let t = sanitize::data_block(&body);
        if fits(&t) {
            return Some(t);
        }
        if !view.reduce() {
            return None;
        }
    }
}

/// `prompt_answer` with the wait notice (0018 spec 7) the daemon issued for this session: it shares the user-only
/// `systemMessage` with the lost-row notice, and the host limit counts both before any part is fitted.
pub fn prompt_answer_with(conn: &mut Connection, cx: &PromptCtx, w: i64, wait: Option<&str>) -> rusqlite::Result<Answer> {
    let t0 = Instant::now();
    let (ses, s) = (cx.session, cx.settings);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if exclusion::is_marked(&tx, ses.host.as_str(), &ses.session_id)? {
        return Ok(Answer::default());
    }
    // judged again where it is served: a session that is no longer registered, or is registered in another project or worktree than the
    // one this hook was read under, is served nothing
    type Cur = (String, String, i64, bool, bool);
    let current: Option<Cur> = tx
        .query_row("SELECT project_id, worktree_id, doc_seen, doc_owed, start_served FROM session WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .optional()?;
    let Some((_, _, seen, owed, start_served)) = current.filter(|(p, wt, ..)| *p == ses.project_id && *wt == ses.worktree_id) else { return Ok(Answer::default()) };
    let now = policy::clock(&tx, w)?.now;
    delivery::prompt_arrived(&tx, ses, w)?;
    // one that a summary ended is live again for a prompt of a session on it
    let back = handoff::come_back(&tx, cx.record.home(), ses, now)?;
    // 0051 spec 3: what the session's work was before this answer, and an unbound session follows the one live work, whose document it is owed
    let here = |h: &&handoff::Work| h.worktree == ses.worktree_id && h.project == ses.project_id;
    let was = handoff::session_work(&tx, ses.host.as_str(), &ses.session_id)?;
    let had = was.as_ref().filter(here);
    let ended_before = had.filter(|h| h.ended_ms.is_some());
    let ended_by_other = match ended_before {
        Some(h) if seen > 0 && h.revision > seen => !own_edit(&tx, ses, h.id, h.revision)?,
        _ => false,
    };
    let newly = handoff::bind_session(&tx, cx.record.home(), ses, false, cx.record.visit, w)?;
    let owed = owed || newly || back;
    let seen_then = seen;
    let seen = if newly { 0 } else { seen };
    let lost = delivery::lost_unshown(&tx, ses)?;
    let joined = [(!lost.is_empty()).then_some(delivery::LOST_NOTICE), wait].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let notice = (!joined.is_empty()).then_some(joined.as_str());
    let mut parts: Vec<String> = Vec::new();
    let fits = |parts: &[String], t: &str| {
        let all: Vec<&str> = parts.iter().map(String::as_str).chain([t]).collect();
        host_fits(ses.host, &prompt_output(notice, &all.join("\n")))
    };
    let missed = delivery::missed(&tx, ses)?;
    let late = !start_served && cx.git.is_some();
    let starts: Vec<&Missed> = missed.iter().filter(|m| m.kind == "start" && cx.git.is_some()).collect();
    let docs = missed.iter().any(|m| m.kind == "prompt" && matches!(m.source.as_deref(), Some(DOC_SOURCE | WORKS_SOURCE)));
    let with_recent = late || starts.iter().any(|m| m.source.as_deref() != Some("compact"));
    // the document item is looked at only when it can matter: a newer live revision, or the document is owed
    let rebound = if newly { handoff::session_work(&tx, ses.host.as_str(), &ses.session_id)? } else { None };
    let on = if newly { rebound.as_ref() } else { was.as_ref() };
    let own = on.filter(here).filter(|h| !h.ended_by_user());
    let live_rev = own.filter(|h| h.expires_ms > now && !h.ended_by_summarizer()).map(|h| h.revision);
    let watching = owed || live_rev.is_some_and(|r| r > seen);
    // the list is due once to a session without a live work: a work is live that began after what the session has seen, or the work it had
    // is no newer than that (0051 spec 3)
    let live = handoff::live_works(&tx, &ses.project_id, &ses.worktree_id, now, -1)?;
    let without = match own {
        Some(h) => !live.iter().any(|l| l.id == h.id),
        // bound to none here: there are several, or one that is said to be done
        None => live.len() > 1 || live.iter().any(|l| l.done),
    };
    let mut others = live.iter().filter(|l| own.is_none_or(|h| h.id != l.id)).peekable();
    let list_due = !late
        && without
        && others.peek().is_some()
        && (others.any(|l| seen_then < l.base_rev) || had.is_some_and(|h| seen_then <= h.revision));
    let branch = cx.git.map(|g| g.branch.as_str()).filter(|b| *b != UNKNOWN_BRANCH);
    let j = if late || !starts.is_empty() || docs || watching || list_due {
        match judged(&tx, ses, s, cx.record, w, now, with_recent, branch)? {
            Some(j) => Some(j),
            None => {
                // the receiver was found excluded (or the reads never settled): nothing is served, what the look recorded stays
                tx.commit()?;
                return Ok(Answer::default());
            }
        }
    } else {
        None
    };
    // the revision of the document (or the cleared line) a part of this answer carries: one copy to an answer
    let mut doc_carried: Option<i64> = None;
    // what `doc_served` holds after this answer, which the hook's ack names: the line of an end or a list besides the document
    let mut echoed: Option<i64> = None;
    // the answer carries the list of the live works already
    let mut listed = false;
    // the items the answer gives, recorded as shown before it leaves
    let mut given: Vec<i64> = Vec::new();
    // the budgets of a start part: the configured one beside the earlier parts, and the host limit alone
    let b = Budget { host: ses.host, max_tokens: s.session_start_max_tokens as usize };
    // (1) a late start
    if late && let Some(git) = cx.git && let Some(j) = &j {
        let cs = StartCtx { session: ses, git, settings: s };
        let built = build_start(&tx, &cs, now, j, cx.record.drifted, (false, true), &|t| b.fits(t) && fits(&parts, t), &|t| fits(&parts, t))?;
        match built {
            Some(x) if !x.text.is_empty() && fits(&parts, &x.text) => {
                delivery::insert(&tx, ses, &x.text, &Entry { kind: "start", source: None, attempt: 1, due: true, seqs: None, doc_rev: x.doc_rev }, cx.record, w)?;
                started(&tx, ses)?;
                record(&tx, s, ses, now, "session_start", (x.items, &x.text), t0)?;
                match (x.doc_rev, &j.doc) {
                    (Some(rev), _) => {
                        serve_at_start(&tx, ses, rev)?;
                        doc_carried = Some(rev);
                        listed = x.none == Some("choose");
                    }
                    (None, Doc::Withheld) => owe(&tx, ses)?,
                    _ => {}
                }
                if let Some(code) = x.none {
                    record(&tx, s, ses, now, &format!("{NONE_POINT}{code}"), (0, ""), t0)?;
                }
                withheld_row(&tx, s, ses, now, j.recent.withheld, t0)?;
                given.extend(x.shown);
                parts.push(x.text);
            }
            // nothing to inject, or even its least is over the configured budget: there is nothing to send, now or later
            Some(x) if x.text.is_empty() => {
                started(&tx, ses)?;
                record(&tx, s, ses, now, "session_start", (0, ""), t0)?;
                if let Some(code) = x.none {
                    record(&tx, s, ses, now, &format!("{NONE_POINT}{code}"), (0, ""), t0)?;
                }
                if matches!(j.doc, Doc::Withheld) {
                    owe(&tx, ses)?;
                }
                withheld_row(&tx, s, ses, now, j.recent.withheld, t0)?;
            }
            None => {
                started(&tx, ses)?;
                record(&tx, s, ses, now, "session_start", (0, ""), t0)?;
                if let Some(code) = doc_none(&j.doc) {
                    record(&tx, s, ses, now, &format!("{NONE_POINT}{code}"), (0, ""), t0)?;
                }
                if matches!(j.doc, Doc::Withheld) {
                    owe(&tx, ses)?;
                }
                withheld_row(&tx, s, ses, now, j.recent.withheld, t0)?;
            }
            Some(_) => {}
        }
    }
    // the line of an end comes before the document or the list (0051 spec 3): once, by the way of the cleared line
    let end_line = match ended_before {
        Some(h) => handoff::headline(&tx, cx.record.home(), h.id, cx.record.drifted, w)?.map(|(goal, _, source)| (h.id, h.revision, sanitize::data_block(&format!("Work {} \"{goal}\" was ended.", h.id)), source)),
        None => None,
    };
    let mut end_sent = false;
    let now_on = on.map(|h| h.id);
    // whether a revision is of the session's work, by which a missed row is sent again
    let of_now = |rev: Option<i64>| -> rusqlite::Result<bool> {
        tx.query_row("SELECT EXISTS(SELECT 1 FROM handoff_rev WHERE work_id = ?1 AND revision = ?2)", params![now_on, rev], |r| r.get(0))
    };
    let mut missed_end = false;
    for m in missed.iter().filter(|m| m.kind == "prompt" && m.source.as_deref() == Some(DOC_SOURCE)) {
        missed_end |= end_line.as_ref().is_some_and(|(id, ..)| Some(*id) == now_on) && of_now(m.doc_rev)?;
    }
    if let Some((_, rev, t, source)) = end_line.as_ref().filter(|_| ended_by_other && !missed_end)
        && fits(&parts, t)
    {
        delivery::insert(&tx, ses, t, &Entry { kind: "prompt", source: Some(DOC_SOURCE), attempt: 1, due: true, seqs: None, doc_rev: Some(*rev) }, cx.record, w)?;
        serve_copy(&tx, ses, *rev)?;
        echoed = Some(*rev);
        given.extend(*source);
        parts.push(t.clone());
    }
    // (2) each missed row, rendered again from live memory
    let mut resent_doc: Option<i64> = None;
    let mut resent: Vec<i64> = Vec::new();
    for m in &missed {
        let text: Option<String> = match (m.kind.as_str(), m.source.as_deref()) {
            ("start", _) => match (cx.git, &j) {
                (Some(git), Some(j)) => {
                    // a withheld document is not sent: the row stays missed
                    if matches!(j.doc, Doc::Withheld) {
                        continue;
                    }
                    let cs = StartCtx { session: ses, git, settings: s };
                    // one copy to an answer: a document already carried stays out of this start
                    let compact = m.source.as_deref() == Some("compact");
                    match build_start(&tx, &cs, now, j, cx.record.drifted, (compact, doc_carried.is_none()), &|t| b.fits(t) && fits(&parts, t), &|t| fits(&parts, t))? {
                        Some(x) => {
                            // a live document the budget cut out of this copy is no document that is gone: it is owed, and comes with a later prompt
                            if x.none == Some("budget") {
                                owe(&tx, ses)?;
                            }
                            if x.text.is_empty() {
                                None
                            } else {
                                resent_doc = x.doc_rev;
                                listed |= x.none == Some("choose");
                                resent = x.shown;
                                Some(x.text)
                            }
                        }
                        None => None,
                    }
                }
                _ => continue,
            },
            // only a row of the session's work is sent again; of a work that was ended, its line
            ("prompt", Some(DOC_SOURCE)) if m.doc_rev.is_some() && !of_now(m.doc_rev)? => None,
            ("prompt", Some(DOC_SOURCE)) if end_line.as_ref().is_some_and(|(id, ..)| Some(*id) == now_on) => match &end_line {
                Some((_, rev, t, source)) if !end_sent => {
                    resent_doc = Some(*rev);
                    resent = source.iter().copied().collect();
                    end_sent = true;
                    Some(t.clone())
                }
                _ => None,
            },
            // the list as it is now, while the session has no live work of its own
            ("prompt", Some(WORKS_SOURCE)) => {
                let Some(j) = &j else { continue };
                match j.list.as_ref().filter(|_| without && !listed) {
                    Some(l) => {
                        resent_doc = Some(policy::next_seq(&tx)?);
                        listed = true;
                        resent = l.sources().collect();
                        Some(sanitize::data_block(&l.render()))
                    }
                    None => None,
                }
            }
            ("prompt", Some(DOC_SOURCE)) => {
                let Some(j) = &j else { continue };
                match &j.doc {
                    Doc::Withheld => continue,
                    Doc::Live(d) if doc_carried.is_none() => {
                        let mut view = DocView { doc: (**d).clone(), mark: j.mark.clone() };
                        match doc_block(&mut view, true, &|t| fits(&parts, t)) {
                            Some(t) => {
                                resent_doc = Some(d.revision);
                                resent = handoff::sources(&view.doc).collect();
                                Some(t)
                            }
                            None => continue,
                        }
                    }
                    Doc::Empty(d) if doc_carried.is_none() && !own_edit(&tx, ses, d.work, d.revision)? => {
                        let t = sanitize::data_block(CLEARED_LINE);
                        if !fits(&parts, &t) {
                            continue;
                        }
                        resent_doc = Some(d.revision);
                        Some(t)
                    }
                    // a copy already placed in this answer carries it; nothing of the document is left to say, or none is there
                    _ => None,
                }
            }
            // a decision range again (a prompt row with its seqs): titles only when its previews do not fit (a range an older version sent without them)
            ("prompt", _) => match m.from_seq.zip(m.upto_seq) {
                Some((from, upto)) => {
                    let (mut d, mut over) = range_delta(&tx, ses, now, (from, upto), true, cx.record.drifted, &|t| fits(&parts, t))?;
                    if d.is_none() && over {
                        (d, over) = range_delta(&tx, ses, now, (from, upto), false, cx.record.drifted, &|t| fits(&parts, t))?;
                    }
                    if d.is_none() && over {
                        // still over the limit: the row waits as it does for any part that does not fit
                        continue;
                    }
                    d.map(|(d, ids)| {
                        resent = ids;
                        d.text
                    })
                }
                None => None,
            },
            _ => None,
        };
        let carried_doc = resent_doc.take();
        let carried = std::mem::take(&mut resent);
        match text {
            None => delivery::set_state(&tx, ses, &m.nonce, "withdrawn")?,
            Some(t) if fits(&parts, &t) => {
                let e = Entry { kind: &m.kind, source: m.source.as_deref(), attempt: 2, due: true, seqs: m.from_seq.zip(m.upto_seq), doc_rev: carried_doc };
                delivery::insert(&tx, ses, &t, &e, cx.record, w)?;
                delivery::set_state(&tx, ses, &m.nonce, "resent")?;
                if let Some(rev) = carried_doc {
                    serve_copy(&tx, ses, rev)?;
                    echoed = Some(rev);
                    // the line of an end and a list are no copy of the document
                    if m.source.as_deref() != Some(WORKS_SOURCE) && !end_sent {
                        doc_carried = Some(rev);
                    }
                }
                given.extend(carried);
                parts.push(t);
            }
            Some(_) => {}
        }
    }
    // (3) the document item: placed before the decisions, one to an answer; a new one (no resend) counts in the answer's prompt metrics
    let mut fresh_doc: Option<String> = None;
    if let Some(j) = &j {
        match &j.doc {
            Doc::Withheld => owe(&tx, ses)?,
            Doc::Absent | Doc::Expired => {
                if owed {
                    tx.execute("UPDATE session SET doc_owed = 0 WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id])?;
                }
            }
            Doc::Live(d) if doc_carried.is_none() && (owed || (d.revision > seen && found_in_range(&tx, ses, d.work, seen, d.revision)?)) => {
                let mut view = DocView { doc: (**d).clone(), mark: j.mark.clone() };
                if let Some(t) = doc_block(&mut view, true, &|t| fits(&parts, t)) {
                    delivery::insert(&tx, ses, &t, &Entry { kind: "prompt", source: Some(DOC_SOURCE), attempt: 1, due: true, seqs: None, doc_rev: Some(d.revision) }, cx.record, w)?;
                    serve_copy(&tx, ses, d.revision)?;
                    doc_carried = Some(d.revision);
                    fresh_doc = Some(t.clone());
                    given.extend(handoff::sources(&view.doc));
                    parts.push(t);
                }
            }
            Doc::Empty(d) if doc_carried.is_none() && (d.revision > seen || owed) => {
                let other = d.revision > seen && found_in_range(&tx, ses, d.work, seen, d.revision)? && !own_edit(&tx, ses, d.work, d.revision)?;
                if other && seen > 0 {
                    let t = sanitize::data_block(CLEARED_LINE);
                    if fits(&parts, &t) {
                        delivery::insert(&tx, ses, &t, &Entry { kind: "prompt", source: Some(DOC_SOURCE), attempt: 1, due: true, seqs: None, doc_rev: Some(d.revision) }, cx.record, w)?;
                        serve_copy(&tx, ses, d.revision)?;
                        doc_carried = Some(d.revision);
                        fresh_doc = Some(t.clone());
                        parts.push(t);
                    }
                } else {
                    // nothing to announce: the session has seen no document of this worktree since its last move, or the edit was its own
                    tx.execute(
                        "UPDATE session SET doc_seen = max(doc_seen, ?3), doc_owed = 0 WHERE host=?1 AND session_id=?2",
                        params![ses.host.as_str(), ses.session_id, d.revision],
                    )?;
                }
            }
            _ => {}
        }
    }
    // bound at this prompt and not sent: the document stays owed
    if newly && doc_carried.is_none() && matches!(j.as_ref().map(|j| &j.doc), Some(Doc::Live(_))) {
        owe(&tx, ses)?;
    }
    // the list, after the line of an end or a clearing (0051 spec 3): it binds nothing
    if let Some(l) = j.as_ref().and_then(|j| j.list.as_ref()).filter(|_| list_due && !listed) {
        let t = sanitize::data_block(&l.render());
        if fits(&parts, &t) {
            let rev = policy::next_seq(&tx)?;
            delivery::insert(&tx, ses, &t, &Entry { kind: "prompt", source: Some(WORKS_SOURCE), attempt: 1, due: true, seqs: None, doc_rev: Some(rev) }, cx.record, w)?;
            serve_copy(&tx, ses, rev)?;
            echoed = Some(rev);
            given.extend(l.sources());
            fresh_doc.get_or_insert_with(|| t.clone());
            parts.push(t);
        }
    }
    // (4) the decision delta
    let mut seq = None;
    let mut found = delta(&tx, ses, s, now, cx.record.drifted, &|t| fits(&parts, t), parts.is_empty())?;
    // a page that was wholly passed over sends nothing: the cursor moves past it with no ack to wait for
    if let Some((_, d, _)) = found.take_if(|(_, d, _)| d.text.is_empty()) {
        tx.execute("UPDATE session SET cursor_seq = max(cursor_seq, ?3) WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id, d.served_seq])?;
    }
    if let Some((items, d, ids)) = found {
        given.extend(ids);
        let from = cursor(&tx, ses)?;
        tx.execute("UPDATE session SET served_seq=?3 WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id, d.served_seq])?;
        delivery::insert(&tx, ses, &d.text, &Entry { kind: "prompt", source: None, attempt: 1, due: true, seqs: Some((from, d.served_seq)), doc_rev: None }, cx.record, w)?;
        // one `prompt` row for what the answer newly injects: the decisions and a new document, which counts as one item with its block
        let (n, text) = match &fresh_doc {
            Some(t) => (items + 1, format!("{t}\n{}", d.text)),
            None => (items, d.text.clone()),
        };
        record(&tx, s, ses, now, "prompt", (n, &text), t0)?;
        seq = Some(d.served_seq);
        parts.push(d.text);
    } else if let Some(t) = &fresh_doc {
        record(&tx, s, ses, now, "prompt", (1, t), t0)?;
    }
    policy::record_shown(&tx, ses.host.as_str(), &ses.session_id, &given)?;
    // (5) holds no stored text, so it stands outside a data block and has no ledger row
    let line = cx.record.line.filter(|l| fits(&parts, l));
    if let Some(l) = line {
        record(&tx, s, ses, now, "project_line", (0, l), t0)?;
        parts.push(l.to_string());
    }
    let output = prompt_output(notice, &parts.join("\n"));
    let tx_doc: i64 = tx.query_row("SELECT doc_served FROM session WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id], |r| r.get(0))?;
    tx.commit()?;
    // `doc_served` is the last revision served: the document's, when it came after a line, or the list's
    let doc = echoed.or(doc_carried).map(|_| tx_doc);
    Ok(Answer { output, seq, doc, lost, served: true, lined: line.is_some() })
}

/// `/hook/ack`: `cursor_seq = max(cursor_seq, min(ack, served_seq))` for a delta, and for a document revision `doc_seen = max(doc_seen, doc_served)`
/// and nothing owed, only when the revision equals `doc_served` (an ack from another worktree, or of a serve before a withheld one, never matches).
/// Returns the cursor, or None for an unknown session. Only the hook path calls this.
pub fn ack(conn: &Connection, host: Host, session_id: &str, seq: Option<i64>, doc: Option<i64>) -> rusqlite::Result<Option<i64>> {
    if let Some(a) = seq {
        conn.execute("UPDATE session SET cursor_seq = max(cursor_seq, min(?3, served_seq)) WHERE host=?1 AND session_id=?2", params![host.as_str(), session_id, a])?;
    }
    if let Some(d) = doc.filter(|d| *d > 0) {
        conn.execute("UPDATE session SET doc_seen = max(doc_seen, doc_served), doc_owed = 0 WHERE host=?1 AND session_id=?2 AND doc_served = ?3", params![host.as_str(), session_id, d])?;
    }
    conn.query_row("SELECT cursor_seq FROM session WHERE host=?1 AND session_id=?2", params![host.as_str(), session_id], |r| r.get(0)).optional()
}
