//! Injection assembly and the cursor (spec section 8).

use crate::delivery::{self, Entry, Record};
use crate::policy::{self, Checkpoint, Row};
use crate::sanitize;
use crate::scope::{GitState, Host, Session, UNKNOWN_BRANCH};
use crate::settings::Settings;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::json;
use std::time::Instant;

/// Claude: at most 9,000 characters of output (below the host's 10,000).
pub const CLAUDE_MAX_CHARS: usize = 9000;
/// Codex: at most an estimated 2,200 tokens (below the default 2,500).
pub const CODEX_MAX_TOKENS: usize = 2200;
pub const DECISION_TITLE_CHARS: usize = 40;
/// The open tasks the start index names.
const INDEX_ROWS: usize = 3;
/// A decision line shows its body's start after the title (0015 spec 3).
pub const DECISION_PREVIEW_CHARS: usize = 240;

/// The sentence on the labels, rendered only when a decision line carries one (0009 spec section 7).
pub const PREFACE: &str = "Labels: [reverify] check code; [expiring] expires soon.";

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

/// Items limited to `cap` characters in total; the item that reaches the cap ends with "…".
fn capped(items: &[String], cap: Option<usize>) -> Vec<String> {
    let Some(mut left) = cap else { return items.to_vec() };
    let mut out = Vec::new();
    for it in items {
        if left == 0 {
            break;
        }
        let n = it.chars().count();
        if n <= left {
            out.push(it.clone());
            left -= n;
        } else {
            out.push(it.chars().take(left).chain(['…']).collect());
            left = 0;
        }
    }
    out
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

/// The head line `[host · date · branch@sha7]` of a checkpoint.
pub fn head_line(r: &Row) -> String {
    let sha7 = r.head_sha.as_deref().map_or("-", |s| &s[..7]);
    format!("[{} · {} · {}@{}]", r.host, ymd(r.occurred_ms), r.branch.as_deref().unwrap_or(UNKNOWN_BRANCH), sha7)
}

/// Block 2: the head line and the fields, why, verified and changed limited by `caps` (truncation step 4).
fn checkpoint_lines(line: &mut dyn FnMut(&str), head: &str, c: &Checkpoint, caps: &[Option<usize>; 3], relies: &[String]) {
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
    list(line, "Changed", &capped(&c.changed, caps[2]));
    if let Some(why) = capped(std::slice::from_ref(&c.why), caps[0]).first().filter(|w| !w.is_empty()) {
        line(&format!("Why: {}", why.replace('\n', "\n  ")));
    }
    if !relies.is_empty() {
        line(&format!("Relies on: {}", relies.join("; ")));
    }
    list(line, "Tried", &capped(&c.verified, caps[1]));
    list(line, "Open", &c.open);
    list(line, "Next", &c.next);
}

/// The references of the `Relies on` line of a checkpoint (0017 spec 7, table D): the standing decisions its body refers to that are live
/// in the row's project now, each `#id title` with the title cut to 40, in the order stored; empty when none is left. Resolved at every
/// full render, never stored, so a retired, forgotten or purged target is gone from it and a reference supplies no source and no
/// delivery identity. The reduction drops whole references from the end, never part of one.
pub fn relies_items(conn: &Connection, r: &Row, now: i64) -> rusqlite::Result<Vec<String>> {
    if r.kind != "checkpoint" {
        return Ok(Vec::new());
    }
    let found = policy::live_standing_titles(conn, &r.project_id, now, &policy::decisions_of(&r.body))?;
    Ok(found.iter().map(|(id, t)| format!("#{id} {}", cut(&t.replace('\n', " "), DECISION_TITLE_CHARS))).collect())
}

/// A checkpoint row in the start block's format, nothing cut, with its `Relies on` line resolved at `now` (`membaton show`).
pub fn checkpoint_block(conn: &Connection, r: &Row, now: i64) -> rusqlite::Result<String> {
    let mut out = Vec::new();
    checkpoint_lines(&mut |l| out.push(l.to_string()), &head_line(r), &Checkpoint::from_row(r), &[None; 3], &relies_items(conn, r, now)?);
    Ok(out.join("\n"))
}

/// The characters of why, verified and changed, the fields the caps limit.
fn field_chars(c: &Checkpoint) -> [usize; 3] {
    let chars = |v: &[String]| v.iter().map(|s| s.chars().count()).sum::<usize>();
    [c.why.chars().count(), chars(&c.verified), chars(&c.changed)]
}

/// Blocks 1-4 of the session-start injection, before and during truncation.
#[derive(Debug, Clone, Default)]
pub struct Assembly {
    /// Block 2: head line and fields.
    pub checkpoint: Option<(String, Checkpoint)>,
    /// Block 2's `Relies on` references and how many of them the reduction kept (None: all), the first thing it shortens, one whole
    /// reference at a time (0017 spec 8). They never count toward `whole_id`: a reduced or missing line leaves the delivery identity as it was.
    pub relies: Vec<String>,
    pub relies_keep: Option<usize>,
    /// The verified excerpts of an analysed session's conversation (0017 P8d3), after block 2; the first thing the reduction drops.
    pub excerpts: Vec<String>,
    /// The id of block 2's checkpoint.
    pub checkpoint_id: Option<i64>,
    /// A first line above block 2 (the requested task: `Task T3`).
    pub heading: Option<String>,
    /// Block 3, the standing group first (0017 spec 8): newest `verified_ms`, a tie by the greater `seq`.
    pub standing: Vec<String>,
    pub standing_previews: Vec<String>,
    /// Block 3 lines, latest `verified_ms` first.
    pub cli: Vec<String>,
    pub agent: Vec<String>,
    /// The previews of the first lines of `cli` and `agent`, one per line; the reduction drops the last (oldest) first.
    pub cli_previews: Vec<String>,
    pub agent_previews: Vec<String>,
    /// The start index (0017 P8d2): at most 3 open tasks of this worktree, newest first, `- T<n> <short name>`; `index_more` counts the
    /// open tasks not shown (a dropped label is one of them). Never a body, never an implied selection.
    pub index: Vec<String>,
    pub index_more: usize,
    /// Decisions left out (line limit and budget): "N more decisions (use memory_recall)".
    pub omitted: usize,
    /// The recent turns of other sessions of a normal or late start ([crate::recent], 0026 item 4): after the decisions, before the task index,
    /// and the first thing the reduction takes.
    pub recent: Option<crate::recent::Section>,
    /// Character caps of why, verified and changed (truncation step 4).
    pub caps: [Option<usize>; 3],
}

impl Assembly {
    pub fn is_empty(&self) -> bool {
        self.checkpoint.is_none() && self.standing.is_empty() && self.cli.is_empty() && self.agent.is_empty() && self.index.is_empty() && self.index_more == 0 && self.omitted == 0 && self.recent.is_none()
    }

    /// The checkpoint's id when no cap shortened why, verified or changed: the block carries it whole (0011 spec 2).
    pub fn whole_id(&self) -> Option<i64> {
        let (_, c) = self.checkpoint.as_ref()?;
        let uncut = self.caps.iter().zip(field_chars(c)).all(|(cap, n)| cap.is_none_or(|k| k >= n));
        uncut.then_some(self.checkpoint_id).flatten()
    }

    pub fn items(&self) -> usize {
        usize::from(self.checkpoint.is_some()) + self.standing.len() + self.cli.len() + self.agent.len() + self.index.len() + self.recent.as_ref().map_or(0, |r| r.items())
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
        if let Some((head, c)) = &self.checkpoint {
            if let Some(h) = &self.heading {
                line(h);
            }
            let kept = &self.relies[..self.relies_keep.unwrap_or(self.relies.len()).min(self.relies.len())];
            checkpoint_lines(&mut line, head, c, &self.caps, kept);
            if !self.excerpts.is_empty() {
                line(crate::summarizer::excerpt::LABEL);
                self.excerpts.iter().for_each(|e| line(&format!("- {e}")));
            }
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
        if let Some(r) = &self.recent {
            line(&r.render());
        }
        if !self.index.is_empty() || self.index_more > 0 {
            line("Open tasks (user picks):");
            self.index.iter().for_each(|l| line(l));
            if self.index_more > 0 {
                line(&format!("{} more open tasks (\"list tasks\" shows them)", self.index_more));
            }
        }
        sanitize::data_block(&b)
    }

    /// Truncation order: (1) the task index labels (each dropped one is counted as more), (2) previews, agent, CLI then standing, oldest first, (3) agent decisions oldest first,
    /// (4) CLI decisions oldest first, (4b) standing decisions oldest first, (5) the checkpoint's `Relies on` references, last first and each whole
    /// (the line goes when none is left), then its why, verified, changed. Goal, open and next stay; if they alone exceed a very low budget,
    /// the result stays over it.
    pub fn fit(&mut self, b: &Budget) {
        self.fit_to(&|t| b.fits(t));
    }

    /// `fit` against any test of the rendered text that is monotone in its length.
    pub fn fit_to(&mut self, fits: &dyn Fn(&str) -> bool) {
        let ok = |a: &Assembly| fits(&a.render());
        // (0) the recent turns go first: the oldest turn, then the answers cut shorter, then the section; and it is held to its own 2,700
        // characters whatever the budget leaves
        while self.recent.as_ref().is_some_and(|r| !r.fits_own_limit() || !ok(self)) {
            if !self.recent.as_mut().is_some_and(|r| r.reduce()) {
                self.recent = None;
            }
        }
        while !ok(self) && self.excerpts.pop().is_some() {}
        while !ok(self) && self.index.pop().is_some() {
            self.index_more += 1;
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
        // the reference line goes first: it is derived, and the fields below it are the checkpoint itself
        let mut keep = self.relies.len();
        while !ok(self) && keep > 0 {
            keep -= 1;
            self.relies_keep = Some(keep);
        }
        for i in 0..3 {
            if ok(self) {
                return;
            }
            let Some((_, c)) = &self.checkpoint else { return };
            let full = field_chars(c)[i];
            // the largest cap that fits (fits is monotone in the cap)
            let (mut lo, mut hi) = (0, full);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                self.caps[i] = Some(mid);
                if ok(self) { lo = mid } else { hi = mid - 1 }
            }
            self.caps[i] = Some(lo);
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

/// Blocks 2-4 from the live rows (no truncation yet). None when there is nothing to inject.
pub fn assemble(conn: &Connection, cx: &StartCtx, now: i64) -> rusqlite::Result<Option<Assembly>> {
    let (ses, s) = (cx.session, cx.settings);
    let mut a = Assembly::default();

    // no body, no other worktree's or branch's goal: only the common decisions and the short index of this worktree's open tasks
    let (lines, total) = crate::taskctl::index(conn, ses, INDEX_ROWS)?;
    (a.index_more, a.index) = (total - lines.len(), lines);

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
    (a.cli, a.cli_previews) = (cli.iter().map(line).collect(), cli.iter().map(|r| preview(&r.body)).collect());
    (a.agent, a.agent_previews) = (agent.iter().map(line).collect(), agent.iter().map(|r| preview(&r.body)).collect());
    // counted per trust group, so each count walks the decision index and not the project's checkpoints
    let count = |trust: &str| policy::live_count(conn, "INDEXED BY memory_dec_trust", &ses.project_id, now, "m.kind = 'decision' AND m.trust = ?3 AND m.standing = 0", &[&trust]);
    let live_standing = policy::live_count(conn, "INDEXED BY standing_order", &ses.project_id, now, "m.kind = 'decision' AND m.standing = 1", &[])?;
    a.omitted = (live_standing + count("user")? + count("agent")?) as usize - a.standing.len() - a.cli.len() - a.agent.len();

    Ok((!a.is_empty()).then_some(a))
}

/// The closed codes of an injection that was due a checkpoint and carried none, in the order the contract applies them
/// ([injection.md](../docs/specs/injection.md), Outcome codes). A `metrics` row `inject_none:<code>` records one.
pub const NONE_CODES: [&str; 6] = ["budget", "no_checkpoint", "no_selection", "finished_only", "closed_only", "no_task"];

/// The `metrics` point of an outcome code.
pub const NONE_POINT: &str = "inject_none:";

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

/// Session start and right after compaction: the injection text (empty when there is nothing),
/// then `cursor_seq` moves to the current maximum seq and the metrics row is written. A data block gets its
/// ledger row (0004 section 2) with the hook's `source`; the session is marked `start_served`.
/// With `skip_on` a resume start the ledger shows delivered is answered with nothing (no block, ledger row or cursor
/// move) and one `session_resume_skip` metrics row.
/// `notice` is the daemon's notice for this answer: the host limit counts the whole printed output with it
/// (shortcut: the hook's own rare notices, proxy, start failure and update, are not counted; they are short).
pub fn session_start(conn: &mut Connection, cx: &StartCtx, rec: Record, source: Option<&str>, notice: Option<&str>, skip_on: bool, w: i64) -> rusqlite::Result<String> {
    let t0 = Instant::now();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // U120: judged again under the write lock, so a switch made since the hook looked is never served past
    if crate::exclusion::is_marked(&tx, cx.session.host.as_str(), &cx.session.session_id)? {
        return Ok(String::new());
    }
    let now = policy::clock(&tx, w)?.now;
    if resume_skips(&tx, cx.session, rec, source, skip_on)? {
        record(&tx, cx.settings, cx.session, now, "session_resume_skip", (0, ""), t0)?;
        tx.commit()?;
        return Ok(String::new());
    }
    // 0026 item 4: a normal or late start (never the one after compaction) adds the recent turns of other sessions, best effort
    let recent = if source == Some("compact") { crate::recent::Start::default() } else { crate::recent::start(&tx, rec.recent, cx.session, cx.settings, now)? };
    let withheld = recent.withheld;
    let mut asm = assemble(&tx, cx, now)?;
    if let Some(sec) = recent.section {
        asm.get_or_insert_with(Assembly::default).recent = Some(sec);
    }
    let (items, text) = match asm {
        Some(mut a) => {
            let b = Budget { host: cx.session.host, max_tokens: cx.settings.session_start_max_tokens as usize };
            a.fit_to(&|t| b.fits(t) && host_fits(b.host, &crate::hookcli::session_start_output(notice, t)));
            let text = a.render();
            // the least the start can say, still over a legal low budget: nothing is injected (never a block past the configured budget)
            if b.fits(&text) && host_fits(b.host, &crate::hookcli::session_start_output(notice, &text)) { (a.items(), text) } else { (0, String::new()) }
        }
        None => (0, String::new()),
    };
    delivery::insert(&tx, cx.session, &text, &Entry { kind: "start", source, attempt: 1, due: false, seqs: None, memory_id: None, task: None }, rec, w)?;
    started(&tx, cx.session)?;
    record(&tx, cx.settings, cx.session, now, "session_start", (items, &text), t0)?;
    withheld_row(&tx, cx.settings, cx.session, now, withheld, t0)?;
    tx.commit()?;
    Ok(text)
}

/// The `metrics` row of a start that had to withhold recent turns (`recent_withheld:unjudged` or `:bound`, zero items, no text), beside its usual row.
fn withheld_row(tx: &Transaction, s: &Settings, ses: &Session, at: i64, code: Option<&'static str>, t0: Instant) -> rusqlite::Result<()> {
    match code {
        Some(c) => record(tx, s, ses, at, &format!("{}{c}", crate::recent::WITHHELD_POINT), (0, ""), t0),
        None => Ok(()),
    }
}

/// A session-start answer was served: the cursor moves to the current maximum seq.
fn started(tx: &Transaction, ses: &Session) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE session SET cursor_seq = max(cursor_seq, ?3), start_served = 1 WHERE host=?1 AND session_id=?2",
        params![ses.host.as_str(), ses.session_id, policy::max_seq(tx)?],
    )?;
    Ok(())
}

/// A prompt delta: the text and the largest seq it served (the value the hook acks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta {
    pub text: String,
    pub served_seq: i64,
}

fn cursor(conn: &Connection, ses: &Session) -> rusqlite::Result<i64> {
    conn.query_row("SELECT cursor_seq FROM session WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id], |r| r.get(0))
}

/// The delta targets (section 8, U133) of `from < seq <= upto`: the project's live decisions of other sessions through the one partial index
/// of active decisions, merged by `seq` with at most the one checkpoint `?6`, read by its key, which is the selected task's head and
/// must be a live checkpoint of this session's worktree `?8`. No other checkpoint is a delta row, so none is charged to the cursor, listed or
/// counted. Parameters: `?1` now, `?2` project, `?3` from, `?4` host and `?5` session of the reader, `?6` head, `?7` upto, `?8` worktree.
/// The two branches select `what` (columns, or `count(*) AS n`), the decisions and then the head.
const DELTA_LIVE: &str = "m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND m.seq > ?3 AND m.seq <= ?7 AND NOT (m.host = ?4 AND m.session_id IS ?5)";

fn delta_branches(what: &str) -> String {
    const LIVE: &str = DELTA_LIVE;
    format!(
        "SELECT {what} FROM memory m INDEXED BY memory_delta WHERE {LIVE} AND m.kind = 'decision'
         UNION ALL SELECT {what} FROM memory m WHERE m.id = ?6 AND m.kind = 'checkpoint' AND m.worktree_id = ?8 AND {LIVE}"
    )
}

/// The first `limit` delta rows in ascending `seq` (production text, so the load tests can check its plan).
pub fn delta_page_sql(limit: usize) -> String {
    format!("{} ORDER BY m.seq LIMIT {limit}", delta_branches(policy::COLS))
}

/// How many delta rows a range holds (U135): the two branches each count their rows from index entries and the key of the head, never a
/// row's body, and the two integers are added in the one statement (an empty branch counts 0, one row each is 2).
pub fn delta_count_sql() -> String {
    format!("SELECT sum(n) FROM ({})", delta_branches("count(*) AS n"))
}

fn delta_rows(conn: &Connection, ses: &Session, head: Option<i64>, now: i64, (from, upto): (i64, i64), limit: usize) -> rusqlite::Result<Vec<Row>> {
    policy::rows_of(conn, &delta_page_sql(limit), params![now, ses.project_id, from, ses.host.as_str(), ses.session_id, head, upto, ses.worktree_id])
}

/// Whether the selected head `h` is a delta row of `from < seq <= upto`: the range would carry that checkpoint (the very second branch of
/// `delta_branches`, read by its key).
fn head_in_range(conn: &Connection, ses: &Session, h: i64, now: i64, (from, upto): (i64, i64)) -> rusqlite::Result<bool> {
    conn.prepare_cached(&format!("SELECT EXISTS(SELECT 1 FROM memory m WHERE m.id = ?6 AND m.kind = 'checkpoint' AND m.worktree_id = ?8 AND {DELTA_LIVE})"))?
        .query_row(params![now, ses.project_id, from, ses.host.as_str(), ses.session_id, h, upto, ses.worktree_id], |r| r.get(0))
}

fn delta_count(conn: &Connection, ses: &Session, head: Option<i64>, now: i64, (from, upto): (i64, i64)) -> rusqlite::Result<usize> {
    let n: i64 = conn.prepare_cached(&delta_count_sql())?.query_row(params![now, ses.project_id, from, ses.host.as_str(), ses.session_id, head, upto, ses.worktree_id], |r| r.get(0))?;
    Ok(n as usize)
}

/// What `delta` found: the delta that fitted (items, text, whole checkpoint id), and whether the page it read held the selected head while
/// the delta sent (or none) did not carry that checkpoint whole.
type Fitted = (Option<(usize, Delta, Option<i64>)>, bool);

/// Every prompt: titles (a decision with its preview) left by other sessions since the cursor, ascending seq, at most
/// `inject.prompt_delta.max_items` (0 turns it off), without writing: the items shown and the text with its served seq,
/// None when it does not fit. Alone in the answer it shrinks to the most items that fit, so a delta too large for the
/// host limit never stalls the session. Only the first `max` rows are read; the rest is a count (0018 spec 6). The flag is true when the page
/// read held the selected `head` and the delta sent (or none) left it out.
#[allow(clippy::too_many_arguments)]
fn delta(conn: &Connection, ses: &Session, head: Option<i64>, s: &Settings, now: i64, fits: &dyn Fn(&str) -> bool, alone: bool, fresh: &crate::recent::Fresh) -> rusqlite::Result<Fitted> {
    let max = s.prompt_delta_max_items as usize;
    if max == 0 {
        return Ok((None, false));
    }
    let range = (cursor(conn, ses)?, i64::MAX);
    let rows = delta_rows(conn, ses, head, now, range, max)?;
    // the page it read holds the selected head: a delta that leaves it out (nothing fitted, or only a prefix of the rows) failed its fitting
    let head_in_page = head.is_some_and(|h| rows.iter().any(|r| r.id == h));
    // a full read means there may be more; fewer rows than the limit are all of them
    let total = if rows.len() < max { rows.len() } else { delta_count(conn, ses, head, now, range)? };
    let most = rows.len();
    let least = if alone { 1 } else { most };
    for k in (least..=most).rev() {
        // the whole checkpoint's references go first: a row given up would change the range and the checkpoint this delta carries
        let mut cap = usize::MAX;
        loop {
            let (out, refs) = render_delta(conn, now, &View { shown: &rows[..k], total, previews: true }, cap, fits, fresh)?;
            if let Some((d, id)) = out.filter(|(d, _)| fits(&d.text)) {
                return Ok((Some((k, d, id)), head_in_page && id.is_none()));
            }
            match fewer(cap, refs) {
                Some(c) => cap = c,
                None => break,
            }
        }
    }
    Ok((None, head_in_page))
}

/// The delta text being built: the heading and one entry per row.
struct Block<'a> {
    text: String,
    shown: usize,
    served: i64,
    whole: Option<i64>,
    /// The host fitting of the finished block (monotone in its length): once the text so far does not fit, no row is added
    /// and the block is not sent, so a range that grew never builds more text than the limit allows.
    fits: &'a dyn Fn(&str) -> bool,
    over: bool,
    /// Where a full checkpoint's `Relies on` line is resolved: now, from the live rows.
    conn: &'a Connection,
    now: i64,
    /// The most references the whole checkpoint's `Relies on` line shows, and how many it has live (before this cap): the reduction
    /// of that optional line, by whole references from the end, before a row is given up or a range is called too big.
    cap: usize,
    refs: usize,
    /// The freshness mark of a whole checkpoint's head line, live at every render (0026 item 3).
    fresh: &'a crate::recent::Fresh<'a>,
}

impl<'a> Block<'a> {
    fn new(conn: &'a Connection, now: i64, cap: usize, fits: &'a dyn Fn(&str) -> bool, fresh: &'a crate::recent::Fresh<'a>) -> Block<'a> {
        Block { text: String::from("Changes from other sessions:"), shown: 0, served: 0, whole: None, fits, over: false, conn, now, cap, refs: 0, fresh }
    }

    /// One row. The only checkpoint a range can hold is the selected head (see `delta_union`): it is shown in full (block 2 with its head
    /// line), a handoff summary; when it is past the rows shown it comes in full at a later prompt.
    fn add(&mut self, r: &Row, previews: bool) -> rusqlite::Result<()> {
        if self.over {
            return Ok(());
        }
        if r.kind == "checkpoint" {
            let mut relies = relies_items(self.conn, r, self.now)?;
            self.refs = relies.len();
            relies.truncate(self.cap);
            let head = crate::recent::marked(head_line(r), self.fresh.mark(self.conn, r.occurred_ms, self.now)?);
            checkpoint_lines(&mut |l| self.text.push_str(&format!("\n{l}")), &head, &Checkpoint::from_row(r), &[None; 3], &relies);
            self.whole = Some(r.id);
        } else {
            // the standing group is marked in a delta line (0017 spec 8)
            let line = if r.standing { format!("- [standing {} · {}] {}", r.kind, r.host, r.title) } else { format!("- [{} · {}] {}", r.kind, r.host, r.title) };
            self.text.push_str(&format!("\n{}", if previews { with_preview(&line, Some(&preview(&r.body))) } else { line }));
        }
        (self.shown, self.served) = (self.shown + 1, r.seq);
        self.over = !(self.fits)(&sanitize::data_block(&self.text));
        Ok(())
    }

    /// The block with `more` rows left for the next prompt, None when no row was added or the text passed the host limit.
    fn finish(mut self, more: usize) -> Option<(Delta, Option<i64>)> {
        if self.shown == 0 || self.over {
            return None;
        }
        if more > 0 {
            self.text.push_str(&format!("\n{more} more at the next prompt"));
        }
        Some((Delta { text: sanitize::data_block(&self.text), served_seq: self.served }, self.whole))
    }
}

/// The delta block of `shown` (ascending seq, the first rows of a range of `total`), None when there is none, and the id
/// of the checkpoint it shows whole (the selected head, when its row is among `shown`).
type Rendered = Option<(Delta, Option<i64>)>;

/// With the references the whole checkpoint has before `cap` cut them, so a caller can tell whether reducing them can help.
fn render_delta(conn: &Connection, now: i64, view: &View, cap: usize, fits: &dyn Fn(&str) -> bool, fresh: &crate::recent::Fresh) -> rusqlite::Result<(Rendered, usize)> {
    let mut b = Block::new(conn, now, cap, fits, fresh);
    for r in view.shown {
        b.add(r, view.previews)?;
    }
    let refs = b.refs;
    Ok((b.finish(view.total.saturating_sub(view.shown.len())), refs))
}

/// What a delta block shows: the first rows of a range of `total` (the selected head in full, when it is
/// among them) and whether the decision lines carry previews.
struct View<'a> {
    shown: &'a [Row],
    total: usize,
    previews: bool,
}

/// The next cap of a whole checkpoint's references after one that did not fit: one fewer, never below none; None when nothing is left
/// to reduce.
fn fewer(cap: usize, refs: usize) -> Option<usize> {
    (refs > 0 && cap > 0).then(|| cap.min(refs) - 1)
}

/// What a whole range again comes to.
enum Range {
    /// No live row is left in it.
    Empty,
    Fits(Delta, Option<i64>),
    /// Its text passed the host limit; reading stopped there and nothing partial is sent. The count is the references its whole
    /// checkpoint has live, for the reduction of its `Relies on` line.
    TooBig(usize),
}

/// A whole range again (a missed prompt sent anew), read in pages of 100 rows so only a page is held at a time, and rendered
/// only until the text stops fitting (`fits`, on the finished block's text).
#[allow(clippy::too_many_arguments)]
fn range_delta(conn: &Connection, ses: &Session, head: Option<i64>, now: i64, (from, upto): (i64, i64), (previews, cap): (bool, usize), fits: &dyn Fn(&str) -> bool, fresh: &crate::recent::Fresh) -> rusqlite::Result<Range> {
    const PAGE: usize = 100;
    let (mut block, mut after) = (Block::new(conn, now, cap, fits, fresh), from);
    loop {
        let page = delta_rows(conn, ses, head, now, (after, upto), PAGE)?;
        for r in &page {
            block.add(r, previews)?;
            if block.over {
                return Ok(Range::TooBig(block.refs));
            }
        }
        match page.last() {
            Some(r) if page.len() == PAGE => after = r.seq,
            _ => return Ok(block.finish(0).map_or(Range::Empty, |(d, id)| Range::Fits(d, id))),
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
    /// The `lost` rows the notice reports; the hook's ack marks them shown.
    pub lost: Vec<String>,
    /// The task and epoch the session's selection holds as this hook's transaction commits (a selection that was not applied or was put back
    /// leaves the earlier values); None when the hook was served nothing, so it committed no selection.
    pub chosen: Option<(Option<i64>, i64)>,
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
/// again from live memory under a new nonce, (3) the delta, only if it fits. A part that does not fit waits.
pub fn prompt_answer(conn: &mut Connection, cx: &PromptCtx, w: i64) -> rusqlite::Result<Answer> {
    prompt_answer_with(conn, cx, w, None, &Ask::default())
}

/// What the prompt hook said about the prompt itself, never its text: the typed control of its first line, and whether a subagent wrote it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Ask<'a> {
    pub ctl: Option<&'a crate::control::Control>,
    /// The host's own identity of this prompt, when it gave one.
    pub rid: Option<&'a str>,
    pub sub: bool,
    /// The verified excerpts an explicit analysis read before the transaction (P8d3); judged again inside it.
    pub ev: Option<&'a crate::summarizer::excerpt::Evidence>,
    /// Set for an attempted analysis, whose unlocked read left room for the session's own marker (the file alone) to appear: the serving
    /// transaction looks at it too, as the daemon does for a session it serves.
    pub home: Option<&'a std::path::Path>,
}

/// A start part with the point of its withheld row (see `start_part`).
type Started = (Option<(usize, String)>, Option<&'static str>);

/// `prompt_answer` with the wait notice (0018 spec 7) the daemon issued for this session: it shares the user-only
/// `systemMessage` with the lost-row notice, and the host limit counts both before any part is fitted.
pub fn prompt_answer_with(conn: &mut Connection, cx: &PromptCtx, w: i64, wait: Option<&str>, ask: &Ask) -> rusqlite::Result<Answer> {
    let t0 = Instant::now();
    let (ses, s) = (cx.session, cx.settings);
    let fresh = crate::recent::Fresh::new(cx.record.recent, ses, s);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if crate::exclusion::is_marked(&tx, ses.host.as_str(), &ses.session_id)? || ask.home.is_some_and(|h| crate::exclusion::is_off(&tx, h, ses.host.as_str(), &ses.session_id).unwrap_or(true)) {
        return Ok(Answer::default());
    }
    // judged again where it is served: a session that is no longer registered, or is registered in another project or worktree than the
    // one this hook was read under, is served nothing; and a control of an older generation than the session's newest selection is not applied
    let current: Option<(String, String, i64)> = tx
        .query_row("SELECT project_id, worktree_id, task_epoch FROM session WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    match current {
        Some((p, wt, epoch)) if p == ses.project_id && wt == ses.worktree_id && !(ask.ctl.is_some() && epoch > ses.hook_seq) => {}
        _ => return Ok(Answer::default()),
    }
    let now = policy::clock(&tx, w)?.now;
    delivery::prompt_arrived(&tx, ses, w)?;
    let lost = delivery::lost_unshown(&tx, ses)?;
    // U122: a typed control of the main prompt is applied here (fixed notice, numbers only); an ordinary main prompt gives a waiting
    // recheck its one look; a subagent's prompt does neither
    let before = crate::taskctl::selection(&tx, ses)?;
    let task = match (ask.ctl, ask.sub) {
        (Some(c), false) => crate::taskctl::apply(&tx, ses, c, ask.rid, now)?,
        (None, false) => crate::taskctl::recheck_prompt(&tx, ses, now)?,
        (_, true) => crate::taskctl::Out::default(),
    };
    // a due point that carries no checkpoint records why; the cause is what the selection and fitting path itself found, taken before any
    // rollback of the selection
    let due = task.due;
    let mut cause: Option<&'static str> = task.code;
    // whether this answer carries the checkpoint in any way: a requested block, a block or delta sent again, the delta itself
    let mut carried = false;
    let join = |last: Option<&str>| [(!lost.is_empty()).then_some(delivery::LOST_NOTICE), wait, last].into_iter().flatten().collect::<Vec<_>>().join(" ");
    // what the user asked for comes first and has the whole room: the requested state (or an analysis) is fitted before any other part, in
    // this transaction, so earlier parts of the answer never use up its room. A request whose state cannot be sent at all is not accepted:
    // the selection it made is put back and the user is told; nothing is recorded as delivered
    let mut first = join(task.notice.as_deref());
    // P8d3: an analysis shows verified excerpts only when what they stand on holds right here; otherwise it says so once, in fixed words
    let analysis = task.serve.is_some_and(|s| s.read_only);
    // the answer to the control (a list, a question, the count of an analysis) is a block of its own and is the user's request too: the
    // state, then this block, are fitted before any other part, and every later part is fitted around it
    let mut lines_text = (!task.lines.is_empty()).then(|| sanitize::data_block(&task.lines.join("\n")));
    let lines: &[String] = match (task.serve, ask.ev) {
        (Some(sv), Some(ev)) if sv.read_only => crate::summarizer::excerpt::recheck(&tx, ses, ev, sv.head, now).unwrap_or(&[]),
        _ => &[],
    };
    let mut state: Option<(String, Entry)> = None;
    let mut swapped = None;
    // an analysis that is not there is said so, in place of the words that it is
    let mut unavailable = None;
    if let Some(sv) = task.serve {
        // the room is reserved for the longest notice this answer can carry: only an analysis ends up with the longer ones
        let reserve = if analysis {
            let omitted = if lines_text.is_some() { format!(" {}", crate::taskctl::COUNT_OMITTED) } else { String::new() };
            join(Some(&format!("{} {}{omitted}", task.notice.as_deref().unwrap_or_default(), crate::summarizer::excerpt::LIMITED)))
        } else {
            first.clone()
        };
        let fit = |t: &str, beside: Option<&str>| {
            let all = beside.map_or(t.to_string(), |b| format!("{t}\n{b}"));
            host_fits(ses.host, &prompt_output((!reserve.is_empty()).then_some(reserve.as_str()), &all))
        };
        let row = crate::taskctl::head_row(&tx, ses, &sv, now)?;
        let eligible = row.is_some();
        let mut shown = lines.to_vec();
        let mut count_dropped = false;
        let block = match row {
            // the number shown is the one the task and the row name each other by, judged here (an analysis gets none otherwise)
            Some(o) => {
                let label = if sv.read_only { crate::taskctl::task_of(&tx, ses, o.id)? } else { sv.task };
                // with the room of its own block beside it; only when the state cannot be sent with it does the block give way, and the notice says so
                let saved = shown.clone();
                let mut b = task_block(&tx, label, &o, now, &mut shown, &|t| fit(t, lines_text.as_deref()), &fresh)?;
                if b.is_none() && lines_text.is_some() {
                    shown = saved;
                    b = task_block(&tx, label, &o, now, &mut shown, &|t| fit(t, None), &fresh)?;
                    count_dropped = b.is_some();
                }
                b.map(|b| (o.seq, b))
            }
            None => None,
        };
        // told from the fitted block itself, never from a phrase of the saved state: no excerpt survived the fit, so the limitation is said
        if analysis && block.is_some() && (shown.is_empty() || count_dropped) {
            let mut n = task.notice.clone().unwrap_or_default();
            if shown.is_empty() {
                n = format!("{n} {}", crate::summarizer::excerpt::LIMITED);
            }
            if count_dropped {
                n = format!("{n} {}", crate::taskctl::COUNT_OMITTED);
                lines_text = None;
            }
            first = join(Some(&n));
        }
        match block {
            Some((seq, (t, memory_id))) => {
                // the selection is served: a user touch of the task, written past the point where `revert` could undo it (0020 spec 8)
                if !sv.read_only {
                    crate::taskctl::touch(&tx, sv.task, now)?;
                }
                let e = if sv.read_only { Entry { kind: "prompt", source: Some("analysis"), attempt: 1, due: true, seqs: None, memory_id: None, task: None } } else { Entry { kind: "prompt", source: Some("task"), attempt: 1, due: true, seqs: Some((seq, seq)), memory_id, task: Some(sv.task) } };
                state = Some((t, e));
            }
            None if !sv.read_only => {
                cause = Some(if eligible { "budget" } else { "no_checkpoint" });
                crate::taskctl::revert(&tx, ses, before, sv.task)?;
                swapped = Some(join(Some(if eligible { crate::taskctl::NO_ROOM } else { crate::taskctl::NOT_FOUND })));
            }
            None => {
                // nothing of the analysis is sent, so nothing of it is claimed, and its count has no block to belong to
                unavailable = Some(join(Some(if eligible { crate::taskctl::NO_ROOM_ANSWER } else { crate::taskctl::NO_PREVIOUS })));
                lines_text = None;
            }
        }
    }
    // a continue with no open task carries the worktree's finished work as a block of its own, whole or not at all (0026 item 11, U232): it
    // selects and opens nothing, so there is nothing to put back when it does not fit, only the budget to record
    if state.is_none() && task.finished {
        let block = match crate::taskctl::finished_now(&tx, ses, now)? {
            Some(r) => finished_block(&tx, ses, &r, now, &|t| host_fits(ses.host, &prompt_output((!first.is_empty()).then_some(first.as_str()), t)), &fresh)?,
            None => Fin::Gone,
        };
        match block {
            Fin::Block(t, memory_id) => state = Some((t, Entry { kind: "prompt", source: Some("finished"), attempt: 1, due: true, seqs: None, memory_id: Some(memory_id), task: None })),
            Fin::NoRoom => cause = Some("budget"),
            // no longer the worktree's eligible finished work: nothing is sent and the control's own code stands
            Fin::Gone => {}
        }
    }
    let reverted = swapped.is_some();
    let mut joined = swapped.or(unavailable).unwrap_or(first);
    // the answer to the control goes beside the state when it fits there; when it cannot, the status says that and does not claim it
    if let Some(l) = &lines_text {
        let all = state.as_ref().map_or(l.clone(), |(t, _)| format!("{t}\n{l}"));
        if !host_fits(ses.host, &prompt_output((!joined.is_empty()).then_some(joined.as_str()), &all)) {
            lines_text = None;
            joined = join(Some(crate::taskctl::NO_ROOM_ANSWER));
        }
    }
    let notice = (!joined.is_empty()).then_some(joined.as_str());
    let mut parts: Vec<String> = Vec::new();
    let mut served_task = false;
    let placed = state.as_ref().is_some_and(|(_, e)| e.source == Some("task")).then(|| task.serve.map(|s| s.head)).flatten();
    // the finished checkpoint this answer placed: a block of it that was missed is not sent again beside it
    let placed_finished = state.as_ref().filter(|(_, e)| e.source == Some("finished")).and_then(|(_, e)| e.memory_id);
    if let Some((t, e)) = state {
        delivery::insert(&tx, ses, &t, &e, cx.record, w)?;
        served_task = e.source == Some("task");
        carried = served_task || e.source == Some("finished");
        parts.push(t);
    }
    // the parts so far, `t`, and the answer to the control still to be placed (its room is kept until it is)
    let fit_beside = |beside: Option<&str>, parts: &[String], t: &str| {
        let all: Vec<&str> = parts.iter().map(String::as_str).chain([t]).chain(beside).collect();
        host_fits(ses.host, &prompt_output(notice, &all.join("\n")))
    };
    let fits = |parts: &[String], t: &str| fit_beside(lines_text.as_deref(), parts, t);
    // injection.md's session-start injection, with the budget left after the earlier parts
    // (a start after compaction, which a block sent again may be, carries no recent turns; the second value is the point of the withheld row)
    let start_part = |parts: &[String], git: &GitState, with_recent: bool| -> rusqlite::Result<Started> {
        let recent = if with_recent { crate::recent::start(&tx, cx.record.recent, ses, s, now)? } else { crate::recent::Start::default() };
        let mut asm = assemble(&tx, &StartCtx { session: ses, git, settings: s }, now)?;
        if let Some(sec) = recent.section {
            asm.get_or_insert_with(Assembly::default).recent = Some(sec);
        }
        let Some(mut a) = asm else { return Ok((None, recent.withheld)) };
        a.fit_to(&|t| est_tokens(t) <= s.session_start_max_tokens as usize && fits(parts, t));
        let text = a.render();
        // over the configured budget even at its least: there is nothing to send, now or later
        Ok(((est_tokens(&text) <= s.session_start_max_tokens as usize).then(|| (a.items(), text)), recent.withheld))
    };
    let start_served: bool = tx.query_row(
        "SELECT start_served FROM session WHERE host=?1 AND session_id=?2",
        params![ses.host.as_str(), ses.session_id],
        |r| r.get(0),
    )?;
    if !start_served && let Some(git) = cx.git {
        match start_part(&parts, git, true)? {
            (None, withheld) => {
                started(&tx, ses)?;
                record(&tx, s, ses, now, "session_start", (0, ""), t0)?;
                withheld_row(&tx, s, ses, now, withheld, t0)?;
            }
            (Some((items, t)), withheld) if fits(&parts, &t) => {
                delivery::insert(&tx, ses, &t, &Entry { kind: "start", source: None, attempt: 1, due: true, seqs: None, memory_id: None, task: None }, cx.record, w)?;
                started(&tx, ses)?;
                record(&tx, s, ses, now, "session_start", (items, &t), t0)?;
                withheld_row(&tx, s, ses, now, withheld, t0)?;
                parts.push(t);
            }
            (Some(_), _) => {}
        }
    }
    // the head this prompt serves as a requested state is never also a delta row (nor is the older selection a request put back), and a
    // request repeated after a miss is one block
    let head = if task.serve.is_some_and(|s| !s.read_only) || reverted { None } else { crate::taskctl::delta_head(&tx, ses)? };
    let mut asked = false;
    for m in delivery::missed(&tx, ses)? {
        let text = match (m.kind.as_str(), m.from_seq.zip(m.upto_seq)) {
            ("start", _) => match cx.git {
                Some(git) => start_part(&parts, git, m.source.as_deref() != Some("compact"))?.0.map(|(_, t)| (t, None)),
                None => continue,
            },
            // the finished work of a continue is sent again while it still is the worktree's newest eligible finished checkpoint and no task is
            // open, judged here; when it is but does not fit this answer it waits, and any other state of the world withdraws it
            // a pending-summary answer has precedence: the row waits (it is still valid, so it is not withdrawn) and nothing is sent beside it
            ("prompt", _) if m.source.as_deref() == Some("finished") && task.pending => continue,
            ("prompt", _) if m.source.as_deref() == Some("finished") => match (m.memory_id, crate::taskctl::finished_now(&tx, ses, now)?) {
                (Some(id), Some(r)) if r.id == id => {
                    if placed_finished == Some(id) {
                        delivery::set_state(&tx, ses, &m.nonce, "withdrawn")?;
                        continue;
                    }
                    match finished_block(&tx, ses, &r, now, &|t| fits(&parts, t), &fresh)? {
                        Fin::Block(t, id) => Some((t, Some(id))),
                        Fin::NoRoom => {
                            cause = Some("budget");
                            continue;
                        }
                        Fin::Gone => None,
                    }
                }
                _ => None,
            },
            // a requested state is sent again while it still is the exact head of the still selected open task, judged here; when it
            // is but does not fit this answer it waits for the next prompt, and only a task that is no longer so is withdrawn
            ("prompt", Some(_)) if m.source.as_deref() == Some("task") => match (m.task_id, crate::taskctl::current(&tx, ses)?) {
                (Some(t), Some(o)) if o.task == t && Some(o.head_seq) == m.from_seq => match crate::taskctl::head_row(&tx, ses, &crate::taskctl::Serve { task: t, head: o.head, read_only: false }, now)? {
                    Some(_) if placed == Some(o.head) => {
                        // the new request, placed in this answer, carries it; one that could not be placed leaves this one waiting
                        delivery::set_state(&tx, ses, &m.nonce, "withdrawn")?;
                        continue;
                    }
                    Some(r) => match task_block(&tx, t, &r, now, &mut Vec::new(), &|t| fits(&parts, t), &fresh)? {
                        Some((t, id)) => {
                            served_task = true;
                            Some((t, id))
                        }
                        // the selected head's block did not fit this answer: the fitting of a resend is a fitting too
                        None => {
                            cause = Some("budget");
                            continue;
                        }
                    },
                    None => None,
                },
                _ => None,
            },
            // an unresolved question is asked again while it still is one; any other note of the controls is not
            ("prompt", None) if m.source.as_deref() == Some("choose") => {
                let asks_now = matches!(task.source, "choose" | "ambig") && !task.lines.is_empty();
                if asked || (asks_now && lines_text.is_some()) {
                    // one question to a reply: this prompt's own (or one already sent again) stands for it
                    None
                } else if asks_now {
                    // the new question could not be placed: this one waits, and is not set beside a status that says nothing was shown
                    continue;
                } else {
                    match crate::taskctl::ask_again(&tx, ses)? {
                        Some(l) => {
                            let t = sanitize::data_block(&l.join("\n"));
                            if !fits(&parts, &t) {
                                continue;
                            }
                            asked = true;
                            Some((t, None))
                        }
                        None => None,
                    }
                }
            }
            (_, Some((from, upto))) => {
                // the whole range again; titles only when its previews do not fit (a range an older version sent without them)
                // then the whole checkpoint's references one by one, from the last, while its range stays as it was
                let (mut cap, mut previews) = (usize::MAX, true);
                let range = loop {
                    match range_delta(&tx, ses, head, now, (from, upto), (previews, cap), &|t| fits(&parts, t), &fresh)? {
                        Range::TooBig(_) if previews => previews = false,
                        Range::TooBig(refs) if fewer(cap, refs).is_some() => cap = fewer(cap, refs).unwrap_or(0),
                        r => break r,
                    }
                };
                match range {
                    Range::Empty => None,
                    Range::Fits(d, id) => Some((d.text, id)),
                    // still over the limit: the row waits as it does for any part that does not fit
                    Range::TooBig(_) => {
                        // budget only when this range tried to carry the checkpoint selected now, not on an old receipt's memory id
                        if let Some(h) = head
                            && head_in_range(&tx, ses, h, now, (from, upto))?
                        {
                            cause = Some("budget");
                        }
                        continue;
                    }
                }
            }
            _ => None,
        };
        match text {
            None => delivery::set_state(&tx, ses, &m.nonce, "withdrawn")?,
            Some((t, memory_id)) if fits(&parts, &t) => {
                let e = Entry { kind: &m.kind, source: m.source.as_deref(), attempt: 2, due: true, seqs: m.from_seq.zip(m.upto_seq), memory_id, task: m.task_id.filter(|_| m.source.as_deref() == Some("task")) };
                delivery::insert(&tx, ses, &t, &e, cx.record, w)?;
                delivery::set_state(&tx, ses, &m.nonce, "resent")?;
                carried |= m.source.as_deref() == Some("task") || memory_id.is_some();
                parts.push(t);
            }
            Some(_) => {
                if matches!(m.source.as_deref(), Some("task" | "finished")) {
                    cause = Some("budget");
                }
            }
        }
    }
    // the answer to a control: a list or a question (the requested state is already placed); its room was kept, so it is there
    if let Some(t) = lines_text {
        let source = task.source;
        delivery::insert(&tx, ses, &t, &Entry { kind: "prompt", source: Some(source), attempt: 1, due: true, seqs: None, memory_id: None, task: None }, cx.record, w)?;
        parts.push(t);
    }
    // the head this prompt carried as a state block (or sent again) is not a delta row too; one that was not sent stays a delta row
    let head = if served_task { None } else { head };
    let mut seq = None;
    let (sent, head_dropped) = delta(&tx, ses, head, s, now, &|t| fit_beside(None, &parts, t), parts.is_empty(), &fresh)?;
    if let Some((items, d, memory_id)) = sent {
        let from = cursor(&tx, ses)?;
        tx.execute(
            "UPDATE session SET served_seq=?3 WHERE host=?1 AND session_id=?2",
            params![ses.host.as_str(), ses.session_id, d.served_seq],
        )?;
        delivery::insert(&tx, ses, &d.text, &Entry { kind: "prompt", source: None, attempt: 1, due: true, seqs: Some((from, d.served_seq)), memory_id, task: None }, cx.record, w)?;
        record(&tx, s, ses, now, "prompt", (items, &d.text), t0)?;
        seq = Some(d.served_seq);
        carried |= memory_id.is_some();
        parts.push(d.text);
    }
    if head_dropped {
        // the page this delta read held the selected head and what it sent (or nothing) left it out: a fitting failure of that checkpoint
        cause = Some("budget");
    }
    if due && !carried {
        let code = match cause {
            Some(c) => c,
            None => crate::taskctl::unserved_code(&tx, ses, now)?,
        };
        record(&tx, s, ses, now, &format!("{NONE_POINT}{code}"), (0, ""), t0)?;
    }
    let output = prompt_output(notice, &parts.join("\n"));
    let chosen = tx.query_row("SELECT task_id, task_epoch FROM session WHERE host=?1 AND session_id=?2", params![ses.host.as_str(), ses.session_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    tx.commit()?;
    Ok(Answer { output, seq, lost, chosen: Some(chosen) })
}

/// The requested state of a task: its head in the checkpoint format under a `Task T<n>` line, fitted to what the answer has left. The text,
/// the checkpoint id it carries whole (None when a cap cut it); None when it does not fit at all.
fn task_block(conn: &Connection, task: i64, r: &Row, now: i64, excerpts: &mut Vec<String>, fits: &dyn Fn(&str) -> bool, fresh: &crate::recent::Fresh) -> rusqlite::Result<Option<(String, Option<i64>)>> {
    requested_block(conn, (task > 0).then(|| format!("Task T{task}")), r, now, excerpts, fits, fresh)
}

/// The line above the finished checkpoint a continue with no open task carries (0026 item 11, U232).
pub const FINISHED_LINE: &str = "Last finished work in this worktree (no open task):";

/// What the finished block of a row came to.
enum Fin {
    /// The text and the id of the checkpoint it carries whole.
    Block(String, i64),
    /// It does not fit whole.
    NoRoom,
    /// The row is no longer the worktree's newest eligible finished work.
    Gone,
}

/// The worktree's finished checkpoint as its own block: the requested-state form under [`FINISHED_LINE`], carried whole or not at all, so the
/// text and the id come back only when no cap cut a stored field. Rendering reads the freshness count, which looks at the sources' own markers
/// and records an exclusion it finds, so the row is judged again afterwards: a block of a row that has just stopped being eligible is not sent.
fn finished_block(conn: &Connection, ses: &Session, r: &Row, now: i64, fits: &dyn Fn(&str) -> bool, fresh: &crate::recent::Fresh) -> rusqlite::Result<Fin> {
    let rendered = requested_block(conn, Some(FINISHED_LINE.to_string()), r, now, &mut Vec::new(), fits, fresh)?;
    // eligibility first, whatever the fit: a row that stopped being eligible is gone (no budget failure, a missed receipt of it is withdrawn)
    if !crate::taskctl::finished_now(conn, ses, now)?.is_some_and(|n| n.id == r.id) {
        return Ok(Fin::Gone);
    }
    Ok(match rendered {
        Some((text, Some(id))) => Fin::Block(text, id),
        _ => Fin::NoRoom,
    })
}

fn requested_block(conn: &Connection, heading: Option<String>, r: &Row, now: i64, excerpts: &mut Vec<String>, fits: &dyn Fn(&str) -> bool, fresh: &crate::recent::Fresh) -> rusqlite::Result<Option<(String, Option<i64>)>> {
    let mut a = Assembly {
        heading,
        excerpts: std::mem::take(excerpts),
        checkpoint: Some((crate::recent::marked(head_line(r), fresh.mark(conn, r.occurred_ms, now)?), Checkpoint::from_row(r))),
        checkpoint_id: Some(r.id),
        relies: relies_items(conn, r, now)?,
        ..Assembly::default()
    };
    a.fit_to(fits);
    let text = a.render();
    // the excerpts the fit kept: what the caller may tell the user was shown
    *excerpts = std::mem::take(&mut a.excerpts);
    Ok(fits(&text).then(|| (text, a.whole_id())))
}

/// `/hook/ack`: `cursor_seq = max(cursor_seq, min(ack, served_seq))`. Returns the new cursor, or
/// None for an unknown session. Only the hook path calls this.
pub fn ack(conn: &Connection, host: Host, session_id: &str, ack: i64) -> rusqlite::Result<Option<i64>> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        "UPDATE session SET cursor_seq = max(cursor_seq, min(?3, served_seq)) WHERE host=?1 AND session_id=?2 RETURNING cursor_seq",
        params![host.as_str(), session_id, ack],
        |r| r.get(0),
    )
    .optional()
}
