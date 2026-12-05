//! Injection assembly and the cursor (spec section 8).

use crate::policy::{self, Checkpoint, Row};
use crate::sanitize;
use crate::scope::{GitState, Host, Session, UNKNOWN_BRANCH};
use crate::settings::Settings;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::cmp::Reverse;
use std::time::Instant;

/// Claude: at most 9,000 characters of output (below the host's 10,000).
pub const CLAUDE_MAX_CHARS: usize = 9000;
/// Codex: at most an estimated 2,200 tokens (below the default 2,500).
pub const CODEX_MAX_TOKENS: usize = 2200;
pub const DECISION_TITLE_CHARS: usize = 40;

const PREFACE: &str = "Labels: [reverify] = check against the current code before relying on it; [expiring] = expires soon.
Items marked [expiring] are candidates for a person to decide whether to move into AGENTS.md.";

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

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max.saturating_sub(1)).chain(['…']).collect()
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
fn checkpoint_lines(line: &mut dyn FnMut(&str), head: &str, c: &Checkpoint, caps: &[Option<usize>; 3]) {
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
    list(line, "Verified", &capped(&c.verified, caps[1]));
    list(line, "Open", &c.open);
    list(line, "Next", &c.next);
}

/// Blocks 1-4 of the session-start injection, before and during truncation.
#[derive(Debug, Clone, Default)]
pub struct Assembly {
    /// Block 2: head line and fields.
    pub checkpoint: Option<(String, Checkpoint)>,
    /// `[other branch: name] goal`, appended to block 2 and never truncated.
    pub other_branch: Option<String>,
    /// Block 3 lines, latest `verified_ms` first.
    pub cli: Vec<String>,
    pub agent: Vec<String>,
    /// Block 4 lines, latest first.
    pub other_worktrees: Vec<String>,
    /// Decisions left out (line limit and budget): "N more decisions (use memory_recall)".
    pub omitted: usize,
    /// Character caps of why, verified and changed (truncation step 4).
    pub caps: [Option<usize>; 3],
}

impl Assembly {
    pub fn is_empty(&self) -> bool {
        self.checkpoint.is_none() && self.cli.is_empty() && self.agent.is_empty() && self.other_worktrees.is_empty() && self.omitted == 0
    }

    pub fn items(&self) -> usize {
        usize::from(self.checkpoint.is_some()) + self.cli.len() + self.agent.len() + self.other_worktrees.len()
    }

    pub fn render(&self) -> String {
        let mut b = String::from(PREFACE);
        let mut line = |s: &str| {
            b.push('\n');
            b.push_str(s);
        };
        if let Some((head, c)) = &self.checkpoint {
            checkpoint_lines(&mut line, head, c, &self.caps);
            if let Some(o) = &self.other_branch {
                line(o);
            }
        }
        for (name, lines) in [("Decisions entered through the CLI:", &self.cli), ("Decisions written by agents:", &self.agent)] {
            if !lines.is_empty() {
                line(name);
                lines.iter().for_each(|l| line(l));
            }
        }
        if self.omitted > 0 {
            line(&format!("{} more decisions (use memory_recall)", self.omitted));
        }
        self.other_worktrees.iter().for_each(|l| line(l));
        sanitize::data_block(&b)
    }

    /// Truncation order: (1) block 4, (2) agent decisions oldest first, (3) CLI decisions oldest
    /// first, (4) the checkpoint's why, verified, changed. Goal, open and next stay; if they alone
    /// exceed a very low budget, the result stays over it.
    pub fn fit(&mut self, b: &Budget) {
        let ok = |a: &Assembly| b.fits(&a.render());
        while !ok(self) && self.other_worktrees.pop().is_some() {}
        while !ok(self) && self.agent.pop().is_some() {
            self.omitted += 1;
        }
        while !ok(self) && self.cli.pop().is_some() {
            self.omitted += 1;
        }
        for i in 0..3 {
            if ok(self) {
                return;
            }
            let Some((_, c)) = &self.checkpoint else { return };
            let chars = |v: &[String]| v.iter().map(|s| s.chars().count()).sum::<usize>();
            let full = match i {
                0 => c.why.chars().count(),
                1 => chars(&c.verified),
                _ => chars(&c.changed),
            };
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
    }
    if let Some(l) = newer {
        a.other_branch = Some(format!("[other branch: {}] {}", l.branch.as_deref().unwrap_or(UNKNOWN_BRANCH), l.title));
    }

    let mut ds = policy::live(conn, &ses.project_id, now, "m.kind = 'decision'", &[])?;
    ds.sort_by_key(|r| Reverse((r.verified_ms, r.seq)));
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
    a.cli = ds.iter().filter(|r| r.trust == "user").take(limit).map(line).collect();
    a.agent = ds.iter().filter(|r| r.trust == "agent").take(limit - a.cli.len()).map(line).collect();
    a.omitted = ds.len() - a.cli.len() - a.agent.len();

    let others = policy::live(conn, &ses.project_id, now, "m.kind = 'checkpoint' AND m.worktree_id <> ?3", &[&ses.worktree_id])?;
    let mut seen = Vec::new();
    for r in others.iter().rev() {
        if seen.len() < s.session_start_other_worktrees as usize && !seen.contains(&r.worktree_id) {
            seen.push(r.worktree_id.clone());
            a.other_worktrees.push(format!("[other worktree] {}", r.title));
        }
    }
    Ok((!a.is_empty()).then_some(a))
}

/// The checkpoint selection of section 8 in one worktree: the latest live checkpoint of `branch` (unless
/// it is `(unknown)`), else the worktree's latest; and the worktree's latest when it is newer than a
/// branch match (the `[other branch]` line). The summarizer uses the same rule for the previous checkpoint.
pub fn pick_checkpoint(conn: &Connection, project: &str, worktree: &str, branch: &str, now: i64) -> rusqlite::Result<(Option<Row>, Option<Row>)> {
    let mut cps = policy::live(conn, project, now, "m.kind = 'checkpoint' AND m.worktree_id = ?3", &[&worktree])?;
    let on_branch = if branch == UNKNOWN_BRANCH { None } else { cps.iter().rposition(|r| r.branch.as_deref() == Some(branch)) };
    let latest = cps.pop();
    Ok(match on_branch {
        Some(i) if i < cps.len() => (Some(cps.swap_remove(i)), latest),
        _ => (latest, None),
    })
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
/// then `cursor_seq` moves to the current maximum seq and the metrics row is written.
pub fn session_start(conn: &mut Connection, cx: &StartCtx, w: i64) -> rusqlite::Result<String> {
    let t0 = Instant::now();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = policy::clock(&tx, w)?.now;
    let (items, text) = match assemble(&tx, cx, now)? {
        Some(mut a) => {
            a.fit(&Budget { host: cx.session.host, max_tokens: cx.settings.session_start_max_tokens as usize });
            (a.items(), a.render())
        }
        None => (0, String::new()),
    };
    tx.execute(
        "UPDATE session SET cursor_seq = max(cursor_seq, ?3) WHERE host=?1 AND session_id=?2",
        params![cx.session.host.as_str(), cx.session.session_id, policy::max_seq(&tx)?],
    )?;
    record(&tx, cx.settings, cx.session, now, "session_start", (items, &text), t0)?;
    tx.commit()?;
    Ok(text)
}

/// A prompt delta: the text and the largest seq it served (the value the hook acks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta {
    pub text: String,
    pub served_seq: i64,
}

/// Every prompt: titles left by other sessions since the cursor, ascending seq, at most
/// `inject.prompt_delta.max_items` (0 turns it off). Records `served_seq`; the cursor does not move.
pub fn prompt_delta(conn: &mut Connection, ses: &Session, s: &Settings, w: i64) -> rusqlite::Result<Option<Delta>> {
    let t0 = Instant::now();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = policy::clock(&tx, w)?.now;
    let max = s.prompt_delta_max_items as usize;
    let cursor: i64 = tx.query_row(
        "SELECT cursor_seq FROM session WHERE host=?1 AND session_id=?2",
        params![ses.host.as_str(), ses.session_id],
        |r| r.get(0),
    )?;
    let rows = if max == 0 {
        Vec::new()
    } else {
        policy::live(
            &tx,
            &ses.project_id,
            now,
            "m.seq > ?3 AND NOT (m.host = ?4 AND m.session_id IS ?5) AND (m.kind = 'decision' OR m.worktree_id = ?6)",
            &[&cursor, &ses.host.as_str(), &ses.session_id, &ses.worktree_id],
        )?
    };
    let Some(last) = rows[..rows.len().min(max)].last() else {
        tx.commit()?;
        return Ok(None);
    };
    let served = last.seq;
    let shown = &rows[..rows.len().min(max)];
    // the newest checkpoint of this worktree is shown in full (block 2 with its head line): a handoff summary;
    // when it is past `max`, none here is (it comes in full at a later prompt)
    let full = rows.iter().rposition(|r| r.kind == "checkpoint").filter(|&i| i < shown.len());
    let mut b = String::from("Changes from other sessions:");
    for (i, r) in shown.iter().enumerate() {
        if Some(i) == full {
            checkpoint_lines(&mut |l| b.push_str(&format!("\n{l}")), &head_line(r), &Checkpoint::from_row(r), &[None; 3]);
        } else {
            b.push_str(&format!("\n- [{} · {}] {}", r.kind, r.host, r.title));
        }
    }
    if rows.len() > max {
        b.push_str(&format!("\n{} more at the next prompt", rows.len() - max));
    }
    let text = sanitize::data_block(&b);
    tx.execute(
        "UPDATE session SET served_seq=?3 WHERE host=?1 AND session_id=?2",
        params![ses.host.as_str(), ses.session_id, served],
    )?;
    record(&tx, s, ses, now, "prompt", (rows.len().min(max), &text), t0)?;
    tx.commit()?;
    Ok(Some(Delta { text, served_seq: served }))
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
