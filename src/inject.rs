//! Injection assembly and the cursor (spec section 8).

use crate::delivery::{self, Entry, Record};
use crate::policy::{self, Checkpoint, Row};
use crate::sanitize;
use crate::scope::{GitState, Host, Session, UNKNOWN_BRANCH};
use crate::settings::Settings;
use rusqlite::{Connection, OptionalExtension, ToSql, Transaction, TransactionBehavior, params};
use serde_json::json;
use std::time::Instant;

/// Claude: at most 9,000 characters of output (below the host's 10,000).
pub const CLAUDE_MAX_CHARS: usize = 9000;
/// Codex: at most an estimated 2,200 tokens (below the default 2,500).
pub const CODEX_MAX_TOKENS: usize = 2200;
pub const DECISION_TITLE_CHARS: usize = 40;
/// A decision line shows its body's start after the title (0015 spec 3).
pub const DECISION_PREVIEW_CHARS: usize = 240;

/// The sentence on the labels, rendered only when a decision line carries one (0009 spec section 7).
pub const PREFACE: &str = "Labels: [reverify] = check against the current code before relying on it; [expiring] = expires soon.";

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
    /// The id of block 2's checkpoint.
    pub checkpoint_id: Option<i64>,
    /// `[other branch: name] goal`, appended to block 2 and never truncated.
    pub other_branch: Option<String>,
    /// Block 3, the standing group first (0017 spec 8): newest `verified_ms`, a tie by the greater `seq`.
    pub standing: Vec<String>,
    pub standing_previews: Vec<String>,
    /// Block 3 lines, latest `verified_ms` first.
    pub cli: Vec<String>,
    pub agent: Vec<String>,
    /// The previews of the first lines of `cli` and `agent`, one per line; the reduction drops the last (oldest) first.
    pub cli_previews: Vec<String>,
    pub agent_previews: Vec<String>,
    /// Block 4 lines, latest first.
    pub other_worktrees: Vec<String>,
    /// Decisions left out (line limit and budget): "N more decisions (use memory_recall)".
    pub omitted: usize,
    /// Character caps of why, verified and changed (truncation step 4).
    pub caps: [Option<usize>; 3],
}

impl Assembly {
    pub fn is_empty(&self) -> bool {
        self.checkpoint.is_none() && self.standing.is_empty() && self.cli.is_empty() && self.agent.is_empty() && self.other_worktrees.is_empty() && self.omitted == 0
    }

    /// The checkpoint's id when no cap shortened why, verified or changed: the block carries it whole (0011 spec 2).
    pub fn whole_id(&self) -> Option<i64> {
        let (_, c) = self.checkpoint.as_ref()?;
        let uncut = self.caps.iter().zip(field_chars(c)).all(|(cap, n)| cap.is_none_or(|k| k >= n));
        uncut.then_some(self.checkpoint_id).flatten()
    }

    pub fn items(&self) -> usize {
        usize::from(self.checkpoint.is_some()) + self.standing.len() + self.cli.len() + self.agent.len() + self.other_worktrees.len()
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
            let kept = &self.relies[..self.relies_keep.unwrap_or(self.relies.len()).min(self.relies.len())];
            checkpoint_lines(&mut line, head, c, &self.caps, kept);
            if let Some(o) = &self.other_branch {
                line(o);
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
        self.other_worktrees.iter().for_each(|l| line(l));
        sanitize::data_block(&b)
    }

    /// Truncation order: (1) block 4, (2) previews, agent, CLI then standing, oldest first, (3) agent decisions oldest first,
    /// (4) CLI decisions oldest first, (4b) standing decisions oldest first, (5) the checkpoint's `Relies on` references, last first and each whole
    /// (the line goes when none is left), then its why, verified, changed. Goal, open and next stay; if they alone exceed a very low budget,
    /// the result stays over it.
    pub fn fit(&mut self, b: &Budget) {
        self.fit_to(&|t| b.fits(t));
    }

    /// `fit` against any test of the rendered text that is monotone in its length.
    pub fn fit_to(&mut self, fits: &dyn Fn(&str) -> bool) {
        let ok = |a: &Assembly| fits(&a.render());
        while !ok(self) && self.other_worktrees.pop().is_some() {}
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

    let (chosen, newer) = pick_checkpoint(conn, &ses.project_id, &ses.worktree_id, &cx.git.branch, now)?;
    if let Some(c) = &chosen {
        a.checkpoint = Some((head_line(c), Checkpoint::from_row(c)));
        a.checkpoint_id = Some(c.id);
        a.relies = relies_items(conn, c, now)?;
    }
    if let Some(l) = newer {
        a.other_branch = Some(format!("[other branch: {}] {}", l.branch.as_deref().unwrap_or(UNKNOWN_BRANCH), l.title));
    }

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

    a.other_worktrees = other_worktrees(conn, &ses.project_id, &ses.worktree_id, now, s.session_start_other_worktrees as usize)?.into_iter().map(|t| format!("[other worktree] {t}")).collect();
    Ok((!a.is_empty()).then_some(a))
}

/// The checkpoint selection of section 8 in one worktree: the latest live checkpoint of `branch` (unless
/// it is `(unknown)`), else the worktree's latest; and the worktree's latest when it is newer than a
/// branch match (the `[other branch]` line). The summarizer uses the same rule for the previous checkpoint.
pub fn pick_checkpoint(conn: &Connection, project: &str, worktree: &str, branch: &str, now: i64) -> rusqlite::Result<(Option<Row>, Option<Row>)> {
    // the newest live checkpoint of the worktree and the newest of the branch, two ordered lookups of one row each
    let newest = |via: &str, cond: &str, args: &[&dyn ToSql]| -> rusqlite::Result<Option<Row>> {
        Ok(policy::live_by(conn, via, project, now, cond, args, "ORDER BY m.seq DESC LIMIT 1")?.pop())
    };
    let latest = newest("INDEXED BY memory_ckpt_worktree", "m.kind = 'checkpoint' AND m.worktree_id = ?3", &[&worktree])?;
    let on_branch = match branch == UNKNOWN_BRANCH {
        true => None,
        false => newest("INDEXED BY memory_ckpt_branch", "m.kind = 'checkpoint' AND m.worktree_id = ?3 AND m.branch = ?4", &[&worktree, &branch])?,
    };
    Ok(match (on_branch, latest) {
        (Some(b), Some(l)) if b.id != l.id => (Some(b), Some(l)),
        (_, latest) => (latest, None),
    })
}

/// The titles of the newest live checkpoint of each other worktree of the project, newest first, at most `n`, in one
/// statement: a recursive skip scan hops over the worktrees of the partial index (one lookup each), a correlated lookup takes each
/// worktree's newest live `seq`, and the global ordered limit keeps only `n` titles. The work grows with the number of worktrees,
/// never with their rows, and nothing but the answer is held.
fn other_worktrees(conn: &Connection, project: &str, mine: &str, now: i64, n: usize) -> rusqlite::Result<Vec<String>> {
    let mut st = conn.prepare_cached(
        "WITH RECURSIVE wt(w) AS (
           SELECT min(worktree_id) FROM memory INDEXED BY memory_ckpt_worktree WHERE project_id = ?1 AND kind = 'checkpoint' AND state = 'active'
           UNION ALL
           SELECT (SELECT min(worktree_id) FROM memory INDEXED BY memory_ckpt_worktree WHERE project_id = ?1 AND kind = 'checkpoint' AND state = 'active' AND worktree_id > wt.w)
           FROM wt WHERE w IS NOT NULL)
         SELECT m.title FROM (
           SELECT (SELECT seq FROM memory INDEXED BY memory_ckpt_worktree WHERE project_id = ?1 AND worktree_id = wt.w AND kind = 'checkpoint' AND state = 'active' AND expires_ms > ?2
                   ORDER BY seq DESC LIMIT 1) AS s
           FROM wt WHERE w IS NOT NULL AND w <> ?3) h
         JOIN memory m ON m.seq = h.s ORDER BY h.s DESC LIMIT ?4",
    )?;
    let rows = st.query_map(params![project, now, mine, n as i64], |r| {
        policy::built(1);
        r.get(0)
    })?;
    rows.collect()
}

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
    let now = policy::clock(&tx, w)?.now;
    if resume_skips(&tx, cx.session, rec, source, skip_on)? {
        record(&tx, cx.settings, cx.session, now, "session_resume_skip", (0, ""), t0)?;
        tx.commit()?;
        return Ok(String::new());
    }
    let (items, text, memory_id) = match assemble(&tx, cx, now)? {
        Some(mut a) => {
            let b = Budget { host: cx.session.host, max_tokens: cx.settings.session_start_max_tokens as usize };
            a.fit_to(&|t| b.fits(t) && host_fits(b.host, &crate::hookcli::session_start_output(notice, t)));
            (a.items(), a.render(), a.whole_id())
        }
        None => (0, String::new(), None),
    };
    delivery::insert(&tx, cx.session, &text, &Entry { kind: "start", source, attempt: 1, due: false, seqs: None, memory_id }, rec, w)?;
    started(&tx, cx.session)?;
    record(&tx, cx.settings, cx.session, now, "session_start", (items, &text), t0)?;
    tx.commit()?;
    Ok(text)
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

/// The delta targets with `from < seq <= upto` (section 8): same project, not this session, a decision or a
/// checkpoint of this worktree. `tail` is the ORDER BY and LIMIT of the bounded read; `extra` narrows the predicate.
fn delta_rows(conn: &Connection, ses: &Session, now: i64, (from, upto): (i64, i64), extra: &str, tail: &str) -> rusqlite::Result<Vec<Row>> {
    policy::live_by(conn, DELTA_VIA, &ses.project_id, now, &format!("{DELTA_COND}{extra}"), &[&from, &ses.host.as_str(), &ses.session_id, &ses.worktree_id, &upto], tail)
}

/// The covering partial index of the range's predicate: the count of a long range reads index entries, not rows and bodies.
const DELTA_VIA: &str = "INDEXED BY memory_delta";

const DELTA_COND: &str = "m.seq > ?3 AND m.seq <= ?7 AND NOT (m.host = ?4 AND m.session_id IS ?5) AND (m.kind = 'decision' OR m.worktree_id = ?6)";

/// How many targets the range holds, counted without building them.
fn delta_count(conn: &Connection, ses: &Session, now: i64, (from, upto): (i64, i64)) -> rusqlite::Result<usize> {
    Ok(policy::live_count(conn, DELTA_VIA, &ses.project_id, now, DELTA_COND, &[&from, &ses.host.as_str(), &ses.session_id, &ses.worktree_id, &upto])? as usize)
}

/// The id of the newest checkpoint of the whole range: the one block 2 may show in full, whichever rows a limited read holds.
fn delta_whole_candidate(conn: &Connection, ses: &Session, now: i64, range: (i64, i64)) -> rusqlite::Result<Option<i64>> {
    Ok(delta_rows(conn, ses, now, range, " AND m.kind = 'checkpoint'", "ORDER BY m.seq DESC LIMIT 1")?.pop().map(|r| r.id))
}

/// Every prompt: titles (a decision with its preview) left by other sessions since the cursor, ascending seq, at most
/// `inject.prompt_delta.max_items` (0 turns it off), without writing: the items shown and the text with its served seq,
/// None when it does not fit. Alone in the answer it shrinks to the most items that fit, so a delta too large for the
/// host limit never stalls the session. Only the first `max` rows are read; the rest is a count (0018 spec 6).
fn delta(conn: &Connection, ses: &Session, s: &Settings, now: i64, fits: &dyn Fn(&str) -> bool, alone: bool) -> rusqlite::Result<Option<(usize, Delta, Option<i64>)>> {
    let max = s.prompt_delta_max_items as usize;
    if max == 0 {
        return Ok(None);
    }
    let range = (cursor(conn, ses)?, i64::MAX);
    let rows = delta_rows(conn, ses, now, range, "", &format!("ORDER BY m.seq LIMIT {max}"))?;
    // a full read means there may be more; fewer rows than the limit are all of them
    let total = if rows.len() < max { rows.len() } else { delta_count(conn, ses, now, range)? };
    let whole = if total > rows.len() { delta_whole_candidate(conn, ses, now, range)? } else { rows.iter().rev().find(|r| r.kind == "checkpoint").map(|r| r.id) };
    let most = rows.len();
    let least = if alone { 1 } else { most };
    for k in (least..=most).rev() {
        // the whole checkpoint's references go first: a row given up would change the range and the checkpoint this delta carries
        let mut cap = usize::MAX;
        loop {
            let (out, refs) = render_delta(conn, now, &View { shown: &rows[..k], total, whole, previews: true }, cap, fits)?;
            if let Some((d, id)) = out.filter(|(d, _)| fits(&d.text)) {
                return Ok(Some((k, d, id)));
            }
            match fewer(cap, refs) {
                Some(c) => cap = c,
                None => break,
            }
        }
    }
    Ok(None)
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
}

impl<'a> Block<'a> {
    fn new(conn: &'a Connection, now: i64, cap: usize, fits: &'a dyn Fn(&str) -> bool) -> Block<'a> {
        Block { text: String::from("Changes from other sessions:"), shown: 0, served: 0, whole: None, fits, over: false, conn, now, cap, refs: 0 }
    }

    /// One row. The newest checkpoint of the range (`whole_id`) is shown in full (block 2 with its head line): a handoff summary;
    /// when it is past the rows shown, none here is (it comes in full at a later prompt).
    fn add(&mut self, r: &Row, whole_id: Option<i64>, previews: bool) -> rusqlite::Result<()> {
        if self.over {
            return Ok(());
        }
        if r.kind == "checkpoint" && Some(r.id) == whole_id {
            let mut relies = relies_items(self.conn, r, self.now)?;
            self.refs = relies.len();
            relies.truncate(self.cap);
            checkpoint_lines(&mut |l| self.text.push_str(&format!("\n{l}")), &head_line(r), &Checkpoint::from_row(r), &[None; 3], &relies);
            self.whole = Some(r.id);
        } else if r.kind == "checkpoint" {
            // one line: the goal and the first next step; the id opens the rest (memory_get, membaton show)
            let next = Checkpoint::from_row(r).next.first().map(|n| format!(" | next: {}", n.replace('\n', " "))).unwrap_or_default();
            self.text.push_str(&format!("\n- [checkpoint · {} · #{}] {}{next}", r.host, r.id, r.title));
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
/// of the checkpoint it shows whole. `whole_id` is the newest checkpoint of the whole range.
type Rendered = Option<(Delta, Option<i64>)>;

/// With the references the whole checkpoint has before `cap` cut them, so a caller can tell whether reducing them can help.
fn render_delta(conn: &Connection, now: i64, view: &View, cap: usize, fits: &dyn Fn(&str) -> bool) -> rusqlite::Result<(Rendered, usize)> {
    let mut b = Block::new(conn, now, cap, fits);
    for r in view.shown {
        b.add(r, view.whole, view.previews)?;
    }
    let refs = b.refs;
    Ok((b.finish(view.total.saturating_sub(view.shown.len())), refs))
}

/// What a delta block shows: the first rows of a range of `total`, the newest checkpoint of the whole range (shown in full when it is
/// among them) and whether the decision lines carry previews.
struct View<'a> {
    shown: &'a [Row],
    total: usize,
    whole: Option<i64>,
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
fn range_delta(conn: &Connection, ses: &Session, now: i64, (from, upto): (i64, i64), previews: bool, cap: usize, fits: &dyn Fn(&str) -> bool) -> rusqlite::Result<Range> {
    const PAGE: usize = 100;
    let whole_id = delta_whole_candidate(conn, ses, now, (from, upto))?;
    let (mut block, mut after) = (Block::new(conn, now, cap, fits), from);
    loop {
        let page = delta_rows(conn, ses, now, (after, upto), "", &format!("ORDER BY m.seq LIMIT {PAGE}"))?;
        for r in &page {
            block.add(r, whole_id, previews)?;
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
    prompt_answer_with(conn, cx, w, None)
}

/// `prompt_answer` with the wait notice (0018 spec 7) the daemon issued for this session: it shares the user-only
/// `systemMessage` with the lost-row notice, and the host limit counts both before any part is fitted.
pub fn prompt_answer_with(conn: &mut Connection, cx: &PromptCtx, w: i64, wait: Option<&str>) -> rusqlite::Result<Answer> {
    let t0 = Instant::now();
    let (ses, s) = (cx.session, cx.settings);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = policy::clock(&tx, w)?.now;
    delivery::prompt_arrived(&tx, ses, w)?;
    let lost = delivery::lost_unshown(&tx, ses)?;
    let joined = [(!lost.is_empty()).then_some(delivery::LOST_NOTICE), wait].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let notice = (!joined.is_empty()).then_some(joined.as_str());
    let mut parts: Vec<String> = Vec::new();
    let fits = |parts: &[String], t: &str| {
        let all: Vec<&str> = parts.iter().map(String::as_str).chain([t]).collect();
        host_fits(ses.host, &prompt_output(notice, &all.join("\n")))
    };
    // injection.md's session-start injection, with the budget left after the earlier parts
    let start_part = |parts: &[String], git: &GitState| -> rusqlite::Result<Option<(usize, String, Option<i64>)>> {
        let Some(mut a) = assemble(&tx, &StartCtx { session: ses, git, settings: s }, now)? else { return Ok(None) };
        a.fit_to(&|t| est_tokens(t) <= s.session_start_max_tokens as usize && fits(parts, t));
        Ok(Some((a.items(), a.render(), a.whole_id())))
    };
    let start_served: bool = tx.query_row(
        "SELECT start_served FROM session WHERE host=?1 AND session_id=?2",
        params![ses.host.as_str(), ses.session_id],
        |r| r.get(0),
    )?;
    if !start_served && let Some(git) = cx.git {
        match start_part(&parts, git)? {
            None => {
                started(&tx, ses)?;
                record(&tx, s, ses, now, "session_start", (0, ""), t0)?;
            }
            Some((items, t, memory_id)) if fits(&parts, &t) => {
                delivery::insert(&tx, ses, &t, &Entry { kind: "start", source: None, attempt: 1, due: true, seqs: None, memory_id }, cx.record, w)?;
                started(&tx, ses)?;
                record(&tx, s, ses, now, "session_start", (items, &t), t0)?;
                parts.push(t);
            }
            Some(_) => {}
        }
    }
    for m in delivery::missed(&tx, ses)? {
        let text = match (m.kind.as_str(), m.from_seq.zip(m.upto_seq)) {
            ("start", _) => match cx.git {
                Some(git) => start_part(&parts, git)?.map(|(_, t, id)| (t, id)),
                None => continue,
            },
            (_, Some((from, upto))) => {
                // the whole range again; titles only when its previews do not fit (a range an older version sent without them)
                // then the whole checkpoint's references one by one, from the last, while its range stays as it was
                let (mut cap, mut previews) = (usize::MAX, true);
                let range = loop {
                    match range_delta(&tx, ses, now, (from, upto), previews, cap, &|t| fits(&parts, t))? {
                        Range::TooBig(_) if previews => previews = false,
                        Range::TooBig(refs) if fewer(cap, refs).is_some() => cap = fewer(cap, refs).unwrap_or(0),
                        r => break r,
                    }
                };
                match range {
                    Range::Empty => None,
                    Range::Fits(d, id) => Some((d.text, id)),
                    // still over the limit: the row waits as it does for any part that does not fit
                    Range::TooBig(_) => continue,
                }
            }
            _ => None,
        };
        match text {
            None => delivery::set_state(&tx, ses, &m.nonce, "withdrawn")?,
            Some((t, memory_id)) if fits(&parts, &t) => {
                let e = Entry { kind: &m.kind, source: m.source.as_deref(), attempt: 2, due: true, seqs: m.from_seq.zip(m.upto_seq), memory_id };
                delivery::insert(&tx, ses, &t, &e, cx.record, w)?;
                delivery::set_state(&tx, ses, &m.nonce, "resent")?;
                parts.push(t);
            }
            Some(_) => {}
        }
    }
    let mut seq = None;
    if let Some((items, d, memory_id)) = delta(&tx, ses, s, now, &|t| fits(&parts, t), parts.is_empty())? {
        let from = cursor(&tx, ses)?;
        tx.execute(
            "UPDATE session SET served_seq=?3 WHERE host=?1 AND session_id=?2",
            params![ses.host.as_str(), ses.session_id, d.served_seq],
        )?;
        delivery::insert(&tx, ses, &d.text, &Entry { kind: "prompt", source: None, attempt: 1, due: true, seqs: Some((from, d.served_seq)), memory_id }, cx.record, w)?;
        record(&tx, s, ses, now, "prompt", (items, &d.text), t0)?;
        seq = Some(d.served_seq);
        parts.push(d.text);
    }
    let output = prompt_output(notice, &parts.join("\n"));
    tx.commit()?;
    Ok(Answer { output, seq, lost })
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
