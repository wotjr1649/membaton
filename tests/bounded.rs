//! 0018 P5: bounded reads, finite branch-protecting eviction, storage defaults and the paged list (spec section 6).
//! The first six tests were written before the implementation and failed on the previous code (artifacts/0018/p5-red.log);
//! the rest was added with it.
mod common;
use common::*;
use membaton::core::Core;
use membaton::inject::{self, StartCtx};
use membaton::policy::{self, Trust};
use membaton::scope::{self, Host};
use membaton::settings::{Cap, Settings};
use rusqlite::{Connection, params};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const FAR: i64 = T0 + 30 * D;

// ---- seeding and measuring ----

/// An active checkpoint written straight into the table (already clean text), with the next seq.
fn put_cp(c: &Connection, project: &str, wt: &str, session: &str, branch: Option<&str>, goal: &str, expires: i64) -> i64 {
    let seq = policy::next_seq(c).unwrap();
    let body = r#"{"changed":[],"why":"","verified":[],"open":[],"next":[]}"#;
    let (norm, fts) = membaton::search::index_row(goal, "");
    c.prepare_cached(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
           branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, ?2, ?3, 'checkpoint', ?4, ?5, ?6, ?7, 'agent', 1, ?8, 'codex', ?9, ?10, ?11, ?8, ?8, ?8, ?12)",
    )
    .unwrap()
    .execute(params![seq, project, wt, goal, body, norm, fts, T0, session, branch, sha('a'), expires])
    .unwrap();
    c.last_insert_rowid()
}

/// Counts the SQLite virtual-machine steps (in units of 100) of a connection while it lives.
struct Steps(Box<AtomicU64>, *mut rusqlite::ffi::sqlite3);

impl Steps {
    fn on(c: &Connection) -> Steps {
        unsafe extern "C" fn tick(arg: *mut std::ffi::c_void) -> std::ffi::c_int {
            unsafe { &*(arg as *const AtomicU64) }.fetch_add(1, Ordering::Relaxed);
            0
        }
        let n = Box::new(AtomicU64::new(0));
        let h = unsafe { c.handle() };
        unsafe { rusqlite::ffi::sqlite3_progress_handler(h, 100, Some(tick), &*n as *const AtomicU64 as *mut _) };
        Steps(n, h)
    }
    fn read(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

impl Drop for Steps {
    fn drop(&mut self) {
        unsafe { rusqlite::ffi::sqlite3_progress_handler(self.1, 0, None, std::ptr::null_mut()) };
    }
}

fn session(c: &Connection, sid: &str, wt: &str) -> scope::Session {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq)
         VALUES ('claude', ?1, ?2, 'p', 'x', 0, 0, 0, 0)",
        params![sid, wt],
    )
    .unwrap();
    scope::load_session(c, Host::Claude, sid).unwrap().unwrap()
}

// ---- storage defaults and eviction ----

#[test]
fn the_storage_caps_default_to_off() {
    let s = Settings::default();
    assert_eq!((s.decisions_per_project, s.checkpoints_per_worktree), (Cap::Off, Cap::Off));
}

#[test]
fn a_finite_limit_keeps_the_newest_checkpoint_of_every_branch() {
    let mut d = db();
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..Settings::default() };
    let mut write = |branch: &str, goal: &str, at: i64| {
        let git = gs(branch, Some('a'));
        let o = origin(Trust::Agent, "s1", &git);
        written(policy::write_checkpoint(&mut d.conn, &o, &cp(goal, &[]), &s, T0 + at).unwrap()).0
    };
    let (a1, b1, a2) = (write("a", "first on a", 1), write("b", "only on b", 2), write("a", "second on a", 3));
    let live = |id| visible(&d.conn, id, T0 + 4);
    assert!(live(b1), "the newest checkpoint of branch b is protected, though the count 2 exceeds the limit 1");
    assert!(live(a2) && !live(a1), "the older checkpoint of branch a goes");
}

// ---- the paged list ----

/// A core in its own home and a project folder whose scope the rows below belong to.
struct Lab {
    // the core is declared first so it closes its database before the folders are removed
    core: Core,
    _home: TempDir,
    _proj: TempDir,
    cwd: String,
    project: String,
    worktree: String,
}

fn lab() -> Lab {
    let home = TempDir::new("p5home");
    let proj = TempDir::new("p5proj");
    std::fs::write(proj.path().join(".membaton"), "").unwrap();
    let core = Core::open(home.path(), TOKEN.into(), Settings::default(), loaded_git("git"), home.path().join("user")).unwrap();
    let cwd = proj.path().to_string_lossy().to_string();
    let sc = core.scoper.identify(&cwd).unwrap();
    Lab { _home: home, _proj: proj, core, cwd, project: sc.project_id.clone(), worktree: sc.worktree_id.clone() }
}

/// A goal of the longest size (120 characters) in Korean, unique by its number.
fn korean_goal(n: usize) -> String {
    format!("{n:05}{}", "가".repeat(115))
}

#[test]
fn a_paged_list_names_its_next_page() {
    let l = lab();
    for i in 0..3 {
        put_cp(&l.core.conn(), &l.project, &l.worktree, "s", Some("main"), &korean_goal(i), FAR + policy::wall_ms());
    }
    let v = l.core.admin_memory("list", &json!({"cwd": l.cwd, "paged": true}), policy::wall_ms()).unwrap();
    assert!(v.get("next").is_some(), "a paged answer always has a next key, null on the last page: {}", v.to_string().chars().take(200).collect::<String>());
}

#[test]
fn a_list_too_large_for_an_unpaged_client_is_an_error_not_a_huge_answer() {
    let l = lab();
    {
        let mut c = l.core.conn();
        let tx = c.transaction().unwrap();
        for i in 0..9_600 {
            put_cp(&tx, &l.project, &l.worktree, "s", Some("main"), &korean_goal(i), FAR + policy::wall_ms());
        }
        tx.commit().unwrap();
    }
    for all in [false, true] {
        match l.core.admin_memory("list", &json!({"cwd": l.cwd, "all": all}), policy::wall_ms()) {
            Ok(v) => assert!(v.to_string().len() <= 4 * 1024 * 1024, "all={all}: an answer of {} bytes cannot be read by the client (4 MiB cap)", v.to_string().len()),
            Err(e) => assert!(e.contains("update"), "all={all}: {e}"),
        }
    }
}

// ---- work independent of the stored rows ----

/// A project with n checkpoints in worktree "w" (two branches), n/5 in each of five other worktrees and a few decisions.
fn world(n: usize) -> Db {
    let d = db();
    let tx = d.conn.unchecked_transaction().unwrap();
    for i in 0..n {
        put_cp(&tx, "p", "w", "old", Some(if i % 2 == 0 { "main" } else { "dev" }), &format!("mine {i}"), FAR);
    }
    for w in 0..5 {
        for i in 0..n / 5 {
            put_cp(&tx, "p", &format!("other{w}"), "o", Some("main"), &format!("other {w} {i}"), FAR);
        }
    }
    for i in 0..20 {
        insert_decision(&tx, "p", policy::next_seq(&tx).unwrap(), &format!("topic-{i}"), &format!("decision {i}"), "body", FAR);
    }
    tx.commit().unwrap();
    // what the migration and the daemon's tick do: the planner needs statistics to take the ordered partial indexes
    membaton::db::refresh_stats(&d.conn).unwrap();
    d
}

#[test]
fn session_start_work_does_not_grow_with_the_rows_of_the_project() {
    let measure = |n: usize| {
        let mut d = world(n);
        let ses = session(&d.conn, "me", "w");
        let (s, git) = (Settings::default(), gs("main", Some('a')));
        let cx = StartCtx { session: &ses, git: &git, settings: &s };
        let k = Steps::on(&d.conn);
        let text = inject::session_start(&mut d.conn, &cx, Default::default(), None, None, false, T0).unwrap();
        assert!(text.contains("mine"), "the start block carries the checkpoint");
        k.read()
    };
    let (small, large) = (measure(300), measure(3000));
    println!("session start steps: {small} at 300 rows, {large} at 3000 rows");
    assert!(large < small * 2, "work grew from {small} to {large} for ten times the rows");
}

#[test]
fn the_prompt_delta_work_per_backlog_row_stays_small() {
    // another session left n checkpoints in this worktree: the delta shows the first 3 and counts the rest
    let measure = |n: usize| {
        let mut d = db();
        let tx = d.conn.unchecked_transaction().unwrap();
        for i in 0..n {
            put_cp(&tx, "p", "w", "other", Some("main"), &format!("backlog {i}"), FAR);
        }
        tx.commit().unwrap();
        membaton::db::refresh_stats(&d.conn).unwrap();
        let ses = session(&d.conn, "me", "w");
        let s = Settings::default();
        let cx = inject::PromptCtx { session: &ses, settings: &s, git: None, record: Default::default() };
        let k = Steps::on(&d.conn);
        let a = inject::prompt_answer(&mut d.conn, &cx, T0).unwrap();
        assert!(a.output.contains(&format!("{} more at the next prompt", n - 3)), "{}", a.output);
        k.read()
    };
    let (small, large) = (measure(300), measure(3000));
    let per_row = large as f64 * 100.0 / 3000.0;
    println!("prompt delta steps: {small} at 300 rows, {large} at 3000 rows, {per_row:.1} per row");
    assert!(per_row < 40.0, "{per_row:.1} virtual-machine steps per backlog row means every row is read");
}

// ---- the previous algorithms, kept as the reference the bounded reads must equal ----

fn old_pick(c: &Connection, project: &str, wt: &str, branch: &str, now: i64) -> (Option<i64>, Option<i64>) {
    let mut cps = policy::live(c, project, now, "m.kind = 'checkpoint' AND m.worktree_id = ?3", &[&wt]).unwrap();
    let on_branch = if branch == scope::UNKNOWN_BRANCH { None } else { cps.iter().rposition(|r| r.branch.as_deref() == Some(branch)) };
    let latest = cps.pop();
    match on_branch {
        Some(i) if i < cps.len() => (Some(cps.swap_remove(i).id), latest.map(|r| r.id)),
        _ => (latest.map(|r| r.id), None),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Parts {
    checkpoint: Option<i64>,
    other_branch: Option<String>,
    cli: Vec<String>,
    agent: Vec<String>,
    cli_previews: Vec<String>,
    agent_previews: Vec<String>,
    omitted: usize,
    others: Vec<String>,
}

fn old_parts(c: &Connection, ses: &scope::Session, s: &Settings, branch: &str, now: i64) -> Parts {
    let (chosen, newer) = {
        let mut cps = policy::live(c, &ses.project_id, now, "m.kind = 'checkpoint' AND m.worktree_id = ?3", &[&ses.worktree_id]).unwrap();
        let on_branch = if branch == scope::UNKNOWN_BRANCH { None } else { cps.iter().rposition(|r| r.branch.as_deref() == Some(branch)) };
        let latest = cps.pop();
        match on_branch {
            Some(i) if i < cps.len() => (Some(cps.swap_remove(i)), latest),
            _ => (latest, None),
        }
    };
    // 0017 spec 4: labelled decisions first by earliest expiry, the rest and the ties by newest verification and sequence; without a
    // labelled row this is the previous order, which the quiet settings of the parity test check
    let mut ds = policy::live(c, &ses.project_id, now, "m.kind = 'decision'", &[]).unwrap();
    let labelled = |r: &policy::Row| now - r.verified_ms >= policy::ms(s.stale_reverify_after) || r.expires_ms - now <= policy::ms(s.stale_promote_before_expiry);
    ds.sort_by_key(|r| (!labelled(r), if labelled(r) { r.expires_ms } else { 0 }, std::cmp::Reverse((r.verified_ms, r.seq))));
    let line = |r: &policy::Row| {
        let stale = now - r.verified_ms >= policy::ms(s.stale_reverify_after);
        let expiring = r.expires_ms - now <= policy::ms(s.stale_promote_before_expiry);
        format!("- {}{}{}", inject::cut(&r.title, inject::DECISION_TITLE_CHARS), if stale { " [reverify]" } else { "" }, if expiring { " [expiring]" } else { "" })
    };
    let preview = |r: &policy::Row| inject::cut(&r.body.replace('\n', " "), inject::DECISION_PREVIEW_CHARS);
    let limit = s.session_start_decisions as usize;
    let cli: Vec<&policy::Row> = ds.iter().filter(|r| r.trust == "user").take(limit).collect();
    let agent: Vec<&policy::Row> = ds.iter().filter(|r| r.trust == "agent").take(limit - cli.len()).collect();
    let others = policy::live(c, &ses.project_id, now, "m.kind = 'checkpoint' AND m.worktree_id <> ?3", &[&ses.worktree_id]).unwrap();
    let mut seen = Vec::new();
    let mut titles = Vec::new();
    for r in others.iter().rev() {
        if seen.len() < s.session_start_other_worktrees as usize && !seen.contains(&r.worktree_id) {
            seen.push(r.worktree_id.clone());
            titles.push(format!("[other worktree] {}", r.title));
        }
    }
    Parts {
        checkpoint: chosen.map(|r| r.id),
        other_branch: newer.map(|l| format!("[other branch: {}] {}", l.branch.as_deref().unwrap_or(scope::UNKNOWN_BRANCH), l.title)),
        cli: cli.iter().map(|r| line(r)).collect(),
        agent: agent.iter().map(|r| line(r)).collect(),
        cli_previews: cli.iter().map(|r| preview(r)).collect(),
        agent_previews: agent.iter().map(|r| preview(r)).collect(),
        omitted: ds.len() - cli.len() - agent.len(),
        others: titles,
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

fn put_dec(c: &Connection, topic: &str, trust: &str, verified: i64, expires: i64) -> i64 {
    let id = insert_decision(c, "p", policy::next_seq(c).unwrap(), topic, &format!("decision {topic} {}", "é".repeat(60)), "line one\nline two", expires);
    c.execute("UPDATE memory SET trust=?2, verified_ms=?3 WHERE id=?1", params![id, trust, verified]).unwrap();
    id
}

/// A project of four worktrees with every awkward row: both trusts with tied verification times, NULL, unknown and named
/// branches, expired, superseded and forgotten rows.
fn skewed(seed: u64) -> Db {
    let d = db();
    let mut g = Rng(seed * 7919 + 1);
    let tx = d.conn.unchecked_transaction().unwrap();
    // every third project is wide: 150 worktrees, so the other-worktree titles come from many heads, some expired
    let (wts, n) = if seed % 3 == 2 { (150, 500) } else { (4, 80 + g.next(120)) };
    for i in 0..n {
        let branch = [Some("main"), Some("dev"), Some("(unknown)"), None][g.next(4) as usize];
        let expires = if g.next(7) == 0 { T0 - D } else { FAR };
        let id = put_cp(&tx, "p", &format!("w{}", g.next(wts)), &format!("s{}", g.next(3)), branch, &format!("goal {i} {}", "가".repeat(g.next(30) as usize)), expires);
        match g.next(10) {
            0 => tx.execute("UPDATE memory SET state='superseded' WHERE id=?1", [id]).unwrap(),
            1 => tx.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=NULL WHERE id=?1", [id]).unwrap(),
            _ => 0,
        };
    }
    for i in 0..40 {
        // 0017: some decisions are stale or expire within the window, so the labelled-first order is exercised
        let verified = if g.next(6) == 0 { T0 - (55 + g.next(15)) as i64 * D } else { T0 - g.next(6) as i64 * D };
        let expires = match (g.next(9), g.next(5)) {
            (0, _) => T0 - 1,
            (_, 0) => T0 + (1 + g.next(13)) as i64 * D,
            _ => FAR,
        };
        let id = put_dec(&tx, &format!("t{i}"), if g.next(3) == 0 { "user" } else { "agent" }, verified, expires);
        if g.next(10) == 0 {
            tx.execute("UPDATE memory SET state='superseded' WHERE id=?1", [id]).unwrap();
        }
    }
    tx.commit().unwrap();
    membaton::db::refresh_stats(&d.conn).unwrap();
    d
}

#[test]
fn the_bounded_start_selection_equals_the_previous_one_on_skewed_projects() {
    for seed in 0..30 {
        let d = skewed(seed);
        let ses = session(&d.conn, "me", "w0");
        let mut g = Rng(seed + 99);
        for branch in ["main", "dev", "(unknown)", "elsewhere"] {
            // quiet: no row is labelled (a 365-day review, a one-hour window), so the previous order must come out unchanged
            for (decisions, others, quiet) in [(15, 3, false), (0, 0, false), (1, 1, false), (3, 2, false), (15, 3, true), (1, 1, true), (3, 2, true)] {
                let mut s = Settings { session_start_decisions: decisions, session_start_other_worktrees: others, ..Settings::default() };
                if quiet {
                    (s.stale_reverify_after, s.stale_promote_before_expiry) = (Duration::from_secs(365 * 86_400), Duration::from_secs(3600));
                }
                let git = gs(branch, Some('a'));
                let cx = StartCtx { session: &ses, git: &git, settings: &s };
                let before = policy::rows_built();
                let a = inject::assemble(&d.conn, &cx, T0).unwrap();
                let built = policy::rows_built() - before;
                let old = old_parts(&d.conn, &ses, &s, branch, T0);
                let new = match &a {
                    Some(a) => Parts {
                        checkpoint: a.checkpoint_id,
                        other_branch: a.other_branch.clone(),
                        cli: a.cli.clone(),
                        agent: a.agent.clone(),
                        cli_previews: a.cli_previews.clone(),
                        agent_previews: a.agent_previews.clone(),
                        omitted: a.omitted,
                        others: a.other_worktrees.clone(),
                    },
                    None => Parts { checkpoint: None, other_branch: None, cli: vec![], agent: vec![], cli_previews: vec![], agent_previews: vec![], omitted: 0, others: vec![] },
                };
                assert_eq!(new, old, "seed {seed} branch {branch} limits {decisions}/{others}");
                if cfg!(debug_assertions) {
                    // two checkpoint lookups, at most the decision limit, and one lookup per other worktree
                    assert!(built <= 2 + u64::from(decisions) + 3, "seed {seed}: {built} rows built");
                }
                let (pick, expect) = (inject::pick_checkpoint(&d.conn, "p", "w0", branch, T0).unwrap(), old_pick(&d.conn, "p", "w0", branch, T0));
                assert_eq!((pick.0.map(|r| r.id), pick.1.map(|r| r.id)), expect, "seed {seed} {branch}");
                let _ = g.next(2);
            }
        }
    }
}

// ---- the prompt delta and the resend ----

fn prompt(c: &mut Connection, ses: &scope::Session, s: &Settings, w: i64) -> inject::Answer {
    let cx = inject::PromptCtx { session: ses, settings: s, git: None, record: Default::default() };
    inject::prompt_answer(c, &cx, w).unwrap()
}

fn other_cp(c: &Connection, goal: &str) -> i64 {
    put_cp(c, "p", "w", "other", Some("main"), goal, FAR)
}

#[test]
fn a_backlog_beyond_the_limit_is_served_in_order_counted_and_shows_the_newest_checkpoint_whole_only_when_it_is_in_the_page() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let s = Settings::default(); // three items
    let ids: Vec<i64> = (0..10).map(|i| if i == 4 { put_dec(&d.conn, "mid", "agent", T0, FAR) } else { other_cp(&d.conn, &format!("backlog {i}")) }).collect();
    let mut shown = Vec::new();
    for (round, more) in [7, 4, 1, 0].into_iter().enumerate() {
        let before = policy::rows_built();
        let a = prompt(&mut d.conn, &ses, &s, T0 + round as i64);
        if cfg!(debug_assertions) {
            assert!(policy::rows_built() - before <= 3 + 1, "round {round}: at most the page and the newest checkpoint were built");
        }
        let seq = a.seq.expect("a delta");
        assert_eq!(a.output.contains(&format!("{more} more at the next prompt")), more > 0, "round {round}: {}", a.output);
        // the full block (a head line and a Goal line) only for the newest checkpoint of the whole range, once it is the page
        assert_eq!(a.output.contains("\nGoal: "), round == 3, "round {round}: {}", a.output);
        shown.push((seq, a.output));
        let c = inject::ack(&d.conn, Host::Claude, "me", seq).unwrap();
        assert_eq!(c, Some(seq));
    }
    let seqs: Vec<i64> = ids.iter().map(|&i| d.conn.query_row("SELECT seq FROM memory WHERE id=?1", [i], |r| r.get(0)).unwrap()).collect();
    assert_eq!(shown.iter().map(|s| s.0).collect::<Vec<_>>(), [seqs[2], seqs[5], seqs[8], seqs[9]], "each prompt serves the next three rows, never skipping one");
    assert!(shown[1].1.contains("[decision · claude] decision mid"), "{}", shown[1].1);
    assert!(prompt(&mut d.conn, &ses, &s, T0 + 9).seq.is_none(), "nothing is left");
}

#[test]
fn the_newest_checkpoint_of_the_range_is_whole_when_it_is_within_the_page() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let _first = other_cp(&d.conn, "older one");
    let _dec = put_dec(&d.conn, "t", "agent", T0, FAR);
    let _second = other_cp(&d.conn, "newer one");
    let a = prompt(&mut d.conn, &ses, &Settings::default(), T0);
    assert!(a.output.contains("- [checkpoint · codex · #") && a.output.contains("] older one"), "{}", a.output);
    assert!(a.output.contains("\nGoal: newer one"), "{}", a.output);
    assert!(!a.output.contains("more at the next prompt"));
}

#[test]
fn a_range_sent_again_is_read_in_pages_and_equals_what_was_sent() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let s = Settings { prompt_delta_max_items: 250, ..Settings::default() };
    for i in 0..150 {
        if i % 50 == 3 {
            put_dec(&d.conn, &format!("d{i}"), "agent", T0, FAR);
        } else {
            other_cp(&d.conn, "r");
        }
    }
    let first = prompt(&mut d.conn, &ses, &s, T0);
    let seq = first.seq.unwrap();
    inject::ack(&d.conn, Host::Claude, "me", seq).unwrap();
    // the host's record lacked the block: the row is missed, and the next prompt sends the same range again
    assert_eq!(d.conn.execute("UPDATE delivery SET state='missed' WHERE kind='prompt'", []).unwrap(), 1);
    let before = policy::rows_built();
    let again = prompt(&mut d.conn, &ses, &s, T0 + 1);
    let built = policy::rows_built() - before;
    let nonce = |t: &str| membaton::delivery::nonce_of(t).unwrap().to_string();
    assert_eq!(again.output.replace(&nonce(&again.output), "N"), first.output.replace(&nonce(&first.output), "N"), "the same text, a new nonce");
    assert!(again.seq.is_none());
    if cfg!(debug_assertions) {
        assert!(built <= 150 + 1, "{built} rows built for a range of 150");
    }
    assert_eq!(d.conn.query_row::<String, _, _>("SELECT state FROM delivery WHERE kind='prompt' ORDER BY rowid LIMIT 1", [], |r| r.get(0)).unwrap(), "resent");
}

// ---- eviction ----

fn write_on(c: &mut Connection, s: &Settings, session: &str, branch: &str, goal: &str, at: i64) -> i64 {
    let git = gs(branch, Some('a'));
    written(policy::write_checkpoint(c, &origin(Trust::Agent, session, &git), &cp(goal, &[]), s, T0 + at).unwrap()).0
}

fn live_ids(c: &Connection) -> Vec<i64> {
    c.prepare("SELECT id FROM memory WHERE kind='checkpoint' AND state='active' ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn finite_eviction_removes_the_oldest_unprotected_rows_and_leaves_no_restore_root() {
    let mut d = db();
    let s = Settings { checkpoints_per_worktree: Cap::Limit(3), ..Settings::default() };
    let ids: Vec<i64> = (0..6).map(|i| write_on(&mut d.conn, &s, "s", if i % 2 == 0 { "a" } else { "b" }, &format!("g{i}"), i)).collect();
    // heads: a = ids[4], b = ids[5]; the count is held to the limit 3 by evicting the oldest others
    assert_eq!(live_ids(&d.conn), [ids[3], ids[4], ids[5]]);
    let r = row(&d.conn, ids[0]);
    assert_eq!((r.state.as_str(), r.forgotten_from.as_deref(), r.forget_root_id), ("forgotten", Some("active"), None), "a limit eviction is never restorable");
    // a lower limit changes nothing until the next write
    let s1 = Settings { checkpoints_per_worktree: Cap::Limit(1), ..Settings::default() };
    assert_eq!(live_ids(&d.conn).len(), 3);
    write_on(&mut d.conn, &s1, "s", "a", "g6", 7);
    assert_eq!(live_ids(&d.conn).len(), 2, "the heads of a and b are protected beyond the limit 1");
    // off: no eviction at all
    let off = Settings::default();
    for i in 0..5 {
        write_on(&mut d.conn, &off, "s", "c", &format!("h{i}"), 10 + i);
    }
    assert_eq!(live_ids(&d.conn).len(), 7);
}

#[test]
fn unknown_and_missing_branches_are_one_group_and_a_repeated_branch_is_one_head() {
    let mut d = db();
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..Settings::default() };
    let null = put_cp(&d.conn, "p", "w", "s", None, "null branch", FAR);
    let unknown = write_on(&mut d.conn, &s, "s", "(unknown)", "unknown branch", 1);
    assert_eq!(live_ids(&d.conn), [unknown], "NULL and (unknown) are one group: the newer is the head");
    assert!(!visible(&d.conn, null, T0 + 2));
    let a: Vec<i64> = (0..4).map(|i| write_on(&mut d.conn, &s, "s", "a", &format!("a{i}"), 2 + i)).collect();
    assert_eq!(live_ids(&d.conn), [unknown, a[3]], "a repeated branch keeps its newest one only");
}

#[test]
fn concurrent_writes_under_a_finite_limit_keep_every_branch_head() {
    let dir = TempDir::new("evict");
    let path = dir.path().join("m.db");
    policy::clock(&membaton::db::open(&path).unwrap(), T0).unwrap();
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..Settings::default() };
    let heads: Vec<(String, i64)> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..6)
            .map(|t| {
                let (path, s) = (&path, &s);
                sc.spawn(move || {
                    let mut c = membaton::db::open(path).unwrap();
                    let branch = format!("b{}", t % 3);
                    let last = (0..8).map(|i| write_on(&mut c, s, &format!("s{t}"), &branch, &format!("t{t} {i}"), 1)).next_back().unwrap();
                    (branch, last)
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let c = membaton::db::open(&path).unwrap();
    // each branch's newest (greatest seq) row is live, and nothing else beyond them
    let newest: Vec<i64> = (0..3)
        .map(|b| c.query_row("SELECT id FROM memory WHERE branch=?1 AND kind='checkpoint' ORDER BY seq DESC LIMIT 1", [format!("b{b}")], |r| r.get(0)).unwrap())
        .collect();
    assert_eq!(live_ids(&c), { let mut n = newest.clone(); n.sort_unstable(); n });
    assert!(heads.iter().all(|(_, id)| *id > 0));
}

#[test]
fn a_finite_decision_limit_counts_live_agent_decisions_only_and_leaves_state_intact_when_it_refuses() {
    let mut d = db();
    let s = Settings { decisions_per_project: Cap::Limit(2), ..Settings::default() };
    let git = gs("main", Some('a'));
    let agent = |c: &mut Connection, topic: &str, s: &Settings| policy::write_decision(c, &origin(Trust::Agent, "s", &git), &dec(topic, topic), s, T0 + 1).unwrap();
    for t in ["one", "two"] {
        assert!(matches!(agent(&mut d.conn, t, &s), policy::Outcome::Written { .. }));
    }
    let count = |c: &Connection| c.query_row::<i64, _, _>("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
    let before = count(&d.conn);
    match agent(&mut d.conn, "three", &s) {
        policy::Outcome::Rejected(m) => assert!(m.contains("limits.decisions_per_project") && !m.to_lowercase().contains("forget"), "{m}"),
        o => panic!("{o:?}"),
    }
    assert_eq!(count(&d.conn), before, "a refusal changes nothing");
    assert!(matches!(agent(&mut d.conn, "one", &s), policy::Outcome::Written { revision: 2, .. }), "a new revision does not raise the count");
    let user = policy::write_decision(&mut d.conn, &origin(Trust::User, "s", &git), &dec("user-one", "u"), &s, T0 + 2).unwrap();
    assert!(matches!(user, policy::Outcome::Written { .. }), "a CLI decision is not counted");
    for i in 0..5 {
        assert!(matches!(agent(&mut d.conn, &format!("free-{i}"), &Settings::default()), policy::Outcome::Written { .. }), "off: no count at all");
    }
}

// ---- the list ----

/// Every row of the lab's project: checkpoints of every state, expired rows and long-titled decisions.
fn mixed_list(l: &Lab, n: usize) {
    let mut c = l.core.conn();
    let tx = c.transaction().unwrap();
    let far = policy::wall_ms() + 30 * D;
    for i in 0..n {
        let id = put_cp(&tx, &l.project, &l.worktree, "s", Some("main"), &korean_goal(i), far);
        match i % 9 {
            1 => tx.execute("UPDATE memory SET expires_ms=1 WHERE id=?1", [id]).unwrap(),
            2 => tx.execute("UPDATE memory SET state='superseded', state_changed_ms=5 WHERE id=?1", [id]).unwrap(),
            3 => tx.execute("UPDATE memory SET state='superseded', retired_ms=5, state_changed_ms=5 WHERE id=?1", [id]).unwrap(),
            4 => tx.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=?1 WHERE id=?1", [id]).unwrap(),
            5 => tx.execute("UPDATE memory SET state='forgotten', forgotten_from='active' WHERE id=?1", [id]).unwrap(),
            _ => 0,
        };
        if i % 11 == 0 {
            let d = insert_decision(&tx, &l.project, policy::next_seq(&tx).unwrap(), &format!("topic-{i}"), &"결".repeat(80), "body", far);
            tx.execute("UPDATE memory SET trust='user' WHERE id=?1", [d]).unwrap();
        }
    }
    tx.commit().unwrap();
}

/// Walks the pages of a list; the rows in order and the number of requests.
fn walk(l: &Lab, all: bool) -> (Vec<serde_json::Value>, usize) {
    walk_with(l, all, |_| {})
}

/// `walk`, calling `after_page(requests so far)` once a page was read and before the next one is asked for.
fn walk_with(l: &Lab, all: bool, mut after_page: impl FnMut(usize)) -> (Vec<serde_json::Value>, usize) {
    let (mut rows, mut cursor, mut requests) = (Vec::new(), serde_json::Value::Null, 0);
    loop {
        let mut body = json!({"cwd": l.cwd, "all": all, "paged": true});
        if !cursor.is_null() {
            body["cursor"] = cursor.clone();
        }
        let before = policy::rows_built();
        let v = l.core.admin_memory("list", &body, policy::wall_ms()).unwrap();
        if cfg!(debug_assertions) {
            assert!(policy::rows_built() - before <= 501, "a page holds at most 500 rows and one more to know whether another follows");
        }
        assert!(v.to_string().len() < 4 * 1024 * 1024, "a page fits the client's body cap");
        let page = v["rows"].as_array().unwrap();
        assert!(page.len() <= 500);
        rows.extend(page.iter().cloned());
        requests += 1;
        cursor = v["next"].clone();
        after_page(requests);
        if cursor.is_null() {
            return (rows, requests);
        }
        assert_eq!((cursor["project"].as_str(), cursor["all"].as_bool(), cursor["before"].as_i64()), (Some(l.project.as_str()), Some(all), page.last().unwrap()["seq"].as_i64()));
    }
}

#[test]
fn pages_of_the_list_are_the_whole_list_in_both_modes() {
    let l = lab();
    mixed_list(&l, 1_300);
    for all in [false, true] {
        let (rows, requests) = walk(&l, all);
        let (_, whole) = policy::list(&l.core.conn(), &l.project, all, policy::wall_ms()).unwrap();
        assert_eq!(rows.iter().map(|r| r["id"].as_i64().unwrap()).collect::<Vec<_>>(), whole.iter().map(|r| r.id).collect::<Vec<_>>(), "all={all}");
        assert!(requests >= if all { 3 } else { 2 }, "all={all}: {requests} requests");
        let seqs: Vec<i64> = rows.iter().map(|r| r["seq"].as_i64().unwrap()).collect();
        assert!(seqs.windows(2).all(|w| w[0] > w[1]), "strictly descending, so no row twice");
        // the restore deadline and the flags of a retired and a forgotten row are those of the whole list
        if all {
            let r = rows.iter().find(|r| r["retired"] == true).expect("a retired row");
            assert_eq!(r["state"], "superseded");
            assert!(rows.iter().any(|r| r["state"] == "forgotten" && r["forget_root_id"].is_i64()) && rows.iter().any(|r| r["state"] == "forgotten" && r["forget_root_id"].is_null()));
        }
        // a decision's title is cut for the list as before
        assert!(rows.iter().filter(|r| r["kind"] == "decision").all(|r| r["title"].as_str().unwrap().chars().count() <= inject::DECISION_TITLE_CHARS));
    }
}

#[test]
fn an_unpaged_list_that_fits_is_the_old_answer_and_one_that_does_not_is_an_error() {
    let l = lab();
    mixed_list(&l, 60);
    for all in [false, true] {
        let old = l.core.admin_memory("list", &json!({"cwd": l.cwd, "all": all}), policy::wall_ms()).unwrap();
        assert!(old.get("next").is_none(), "no cursor for a client that does not page");
        let (paged, _) = walk(&l, all);
        let strip = |v: &serde_json::Value| { let mut v = v.clone(); v.as_object_mut().unwrap().remove("seq"); v };
        assert_eq!(old["rows"], json!(paged.iter().map(strip).collect::<Vec<_>>()), "all={all}");
    }
}

#[test]
fn a_bad_cursor_is_refused_and_so_is_a_row_that_cannot_fit() {
    let l = lab();
    mixed_list(&l, 40);
    let ask = |extra: serde_json::Value| {
        let mut body = json!({"cwd": l.cwd, "all": true, "paged": true});
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        l.core.admin_memory("list", &body, policy::wall_ms())
    };
    let good = |before: serde_json::Value| json!({"cursor": {"project": l.project, "all": true, "before": before}});
    assert!(ask(good(json!(1_000_000))).is_ok());
    for (what, extra) in [
        ("another project", json!({"cursor": {"project": "elsewhere", "all": true, "before": 5}})),
        ("another filter", json!({"cursor": {"project": l.project, "all": false, "before": 5}})),
        ("a missing position", json!({"cursor": {"project": l.project, "all": true}})),
        ("a position of zero", good(json!(0))),
        ("a negative position", good(json!(-3))),
        ("a text position", good(json!("9"))),
        ("a cursor that is not an object", json!({"cursor": 7})),
    ] {
        let e = ask(extra).unwrap_err();
        assert!(e.starts_with("invalid list cursor"), "{what}: {e}");
    }
    let e = l.core.admin_memory("list", &json!({"cwd": l.cwd, "cursor": {"project": l.project, "all": false, "before": 5}}), policy::wall_ms()).unwrap_err();
    assert!(e.starts_with("invalid list cursor"), "an older client sends no cursor: {e}");
    // a row whose title alone is over the page: an error that names it, not a silent gap
    let big = put_cp(&l.core.conn(), &l.project, &l.worktree, "s", Some("main"), &"x".repeat(3 * 1024 * 1024), FAR + policy::wall_ms());
    let e = ask(json!({})).unwrap_err();
    assert_eq!(e, format!("row {big} is too large to list"));
}

#[test]
fn a_page_ends_at_its_byte_budget_and_the_walk_goes_on() {
    let l = lab();
    let far = FAR + policy::wall_ms();
    let ids: Vec<i64> = (0..30).map(|_| put_cp(&l.core.conn(), &l.project, &l.worktree, "s", Some("main"), &"y".repeat(100_000), far)).collect();
    let (rows, requests) = walk(&l, false);
    assert_eq!(rows.iter().map(|r| r["id"].as_i64().unwrap()).collect::<Vec<_>>(), ids.iter().rev().copied().collect::<Vec<_>>());
    assert!(requests >= 2, "3 MB of titles do not fit one 2 MiB page: {requests}");
    // an older client is told to update rather than sent a partial list
    let e = l.core.admin_memory("list", &json!({"cwd": l.cwd}), policy::wall_ms());
    assert!(e.is_ok(), "3 MB still fits the client's 4 MiB");
    for _ in 0..20 {
        put_cp(&l.core.conn(), &l.project, &l.worktree, "s", Some("main"), &"z".repeat(100_000), far);
    }
    let e = l.core.admin_memory("list", &json!({"cwd": l.cwd}), policy::wall_ms()).unwrap_err();
    assert!(e.contains("update membaton"), "{e}");
}

#[test]
fn a_walk_beside_inserts_and_deletions_has_no_duplicate_and_no_newer_row() {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    let l = lab();
    mixed_list(&l, 1_200);
    // every row the list shows before the walk: the only rows the walk may ever show
    let before: HashSet<i64> = policy::list(&l.core.conn(), &l.project, true, policy::wall_ms()).unwrap().1.iter().map(|r| r.id).collect();
    let (go, stop) = (AtomicBool::new(false), AtomicBool::new(false));
    let (inserted, deleted) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let (rows, _) = std::thread::scope(|sc| {
        // set on every way out of this scope, a failed or panicking walk included, or the scope would wait for the writer
        let _stop = StopOnDrop(&stop);
        let writer = sc.spawn(|| {
            let end = Instant::now() + Duration::from_secs(60);
            // the writer starts only after page one was read: a head start would only add rows to the list that the cursor does not exclude
            while !go.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut i = 0;
            while !stop.load(Ordering::Relaxed) && i < 5_000 && Instant::now() < end {
                let c = l.core.conn();
                put_cp(&c, &l.project, &l.worktree, "w", Some("dev"), &format!("late {i}"), FAR + policy::wall_ms());
                inserted.fetch_add(1, Ordering::Relaxed);
                // deletion of an old row mid-walk is allowed to show or not
                let n = c.execute("DELETE FROM memory WHERE id = (SELECT min(id) FROM memory WHERE project_id=?1 AND session_id='s' AND id % 13 = 0)", [&l.project]).unwrap();
                deleted.fetch_add(n, Ordering::Relaxed);
                i += 1;
            }
        });
        let out = walk_with(&l, true, |requests| {
            if requests == 1 {
                go.store(true, Ordering::Relaxed);
                // page two is asked for only after a real insertion and a real deletion happened beside the walk
                let end = Instant::now() + Duration::from_secs(30);
                while inserted.load(Ordering::Relaxed) == 0 || deleted.load(Ordering::Relaxed) == 0 {
                    assert!(Instant::now() < end, "the writer made no insertion and deletion within 30 s of page one");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        out
    });
    assert!(inserted.load(Ordering::Relaxed) > 0 && deleted.load(Ordering::Relaxed) > 0);
    let ids: Vec<i64> = rows.iter().map(|r| r["id"].as_i64().unwrap()).collect();
    let seqs: Vec<i64> = rows.iter().map(|r| r["seq"].as_i64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[0] > w[1]), "no duplicate and no disorder");
    let listed: HashSet<i64> = ids.iter().copied().collect();
    assert_eq!(listed.len(), ids.len(), "no row twice");
    assert!(listed.is_subset(&before), "a row inserted after page one never appears");
    // a row that was shown before the walk and was never deleted must be in the walk
    let kept: HashSet<i64> = {
        let c = l.core.conn();
        let mut st = c.prepare("SELECT id FROM memory WHERE project_id=?1").unwrap();
        st.query_map([&l.project], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    let missing = before.iter().filter(|id| kept.contains(id) && !listed.contains(id)).count();
    assert_eq!(missing, 0, "every original row that survived is listed");
    assert!(seqs.len() < 1_300 + 1_200, "bounded");
}

/// Stops a background writer however its scope ends, unwinding included.
struct StopOnDrop<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

// ---- statistics and plans ----

#[test]
fn the_migration_and_the_tick_refresh_the_planner_statistics() {
    let dir = TempDir::new("stats");
    let path = dir.path().join("membaton.db");
    {
        let c = membaton::db::open(&path).unwrap();
        for i in 0..50 {
            put_cp(&c, "p", "w", "s", Some("main"), &format!("g{i}"), FAR);
        }
        to_schema_6(&c);
    }
    let stats = |c: &Connection| c.query_row::<i64, _, _>("SELECT count(*) FROM sqlite_stat1 WHERE idx LIKE 'memory_ckpt_%'", [], |r| r.get(0)).unwrap_or(0);
    let c = membaton::db::open(&path).unwrap();
    assert_eq!(stats(&c), 3, "the migration that creates the indexes analyzes them");
    drop(c);
    let home = TempDir::new("statshome");
    let core = Core::open(home.path(), TOKEN.into(), Settings::default(), loaded_git("git"), home.path().join("user")).unwrap();
    for i in 0..50 {
        put_cp(&core.conn(), "p", "w", "s", Some("main"), &format!("g{i}"), FAR);
    }
    assert_eq!(stats(&core.conn()), 0);
    core.tick(&membaton::daemon::Home { dir: home.path().to_path_buf(), test: true }, policy::wall_ms());
    assert_eq!(stats(&core.conn()), 3, "the tick refreshes them, outside any hook request");
}

fn plan(c: &Connection, sql: &str, p: &[&dyn rusqlite::ToSql]) -> String {
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let rows: Vec<String> = st.query_map(p, |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect();
    rows.join(" | ")
}

#[test]
fn with_statistics_each_bounded_read_takes_its_ordered_partial_index_and_sorts_nothing() {
    let d = world(600);
    let live = "m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2";
    let cases = [
        ("memory_ckpt_worktree", "(m.kind = 'checkpoint' AND m.worktree_id = ?3) ORDER BY m.seq DESC LIMIT 1", vec![&"w" as &dyn rusqlite::ToSql]),
        ("memory_ckpt_branch", "(m.kind = 'checkpoint' AND m.worktree_id = ?3 AND m.branch = ?4) ORDER BY m.seq DESC LIMIT 1", vec![&"w", &"main"]),
        ("memory_dec_trust", "(m.kind = 'decision' AND m.trust = ?3) ORDER BY m.verified_ms DESC, m.seq DESC LIMIT 5", vec![&"agent"]),
        ("memory_ckpt_session", "(m.kind = 'checkpoint' AND m.worktree_id = ?3 AND m.host = ?4 AND m.session_id = ?5) ORDER BY m.seq DESC LIMIT 1", vec![&"w", &"codex", &"old"]),
    ];
    for (index, tail, extra) in cases {
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&T0, &"p"];
        args.extend(extra);
        let p = plan(&d.conn, &format!("SELECT m.id FROM memory m WHERE {live} AND {tail}"), &args);
        assert!(p.contains(index) && !p.contains("TEMP B-TREE"), "{index}: {p}");
    }
    // the prompt delta: the page reads in seq order, and the count of a long range reads index entries only
    let cond = "m.seq > ?3 AND m.seq <= ?7 AND NOT (m.host = ?4 AND m.session_id IS ?5) AND (m.kind = 'decision' OR m.worktree_id = ?6)";
    let args: Vec<&dyn rusqlite::ToSql> = vec![&T0, &"p", &0i64, &"codex", &"s", &"w", &i64::MAX];
    let page = plan(&d.conn, &format!("SELECT m.id FROM memory m INDEXED BY memory_delta WHERE {live} AND ({cond}) ORDER BY m.seq LIMIT 30"), &args);
    assert!(page.contains("memory_delta") && !page.contains("TEMP B-TREE"), "{page}");
    let count = plan(&d.conn, &format!("SELECT count(*) FROM memory m INDEXED BY memory_delta WHERE {live} AND ({cond})"), &args);
    assert!(count.contains("COVERING INDEX memory_delta"), "{count}");
}

// ---- review R2: the source reach and the titles of a source ----

fn link(c: &Connection, memory: i64, source: i64, title: &str) {
    c.execute("INSERT INTO memory_source(memory_id, source_id, source_topic, source_title) VALUES (?1, ?2, NULL, ?3)", params![memory, source, title]).unwrap();
}

#[test]
fn an_eligible_source_is_decided_by_an_existence_query_over_its_whole_reach() {
    let d = db();
    let c = &d.conn;
    // a chain of 60 checkpoints, each with a 200 KB title, so reading the ancestors as rows would be seen
    let chain: Vec<i64> = (0..60).map(|i| put_cp(c, "p", "w", "s", Some("main"), &format!("{i} {}", "x".repeat(100_000)), FAR)).collect();
    for w in chain.windows(2) {
        link(c, w[1], w[0], "t");
    }
    let tip = *chain.last().unwrap();
    let before = policy::rows_built();
    assert_eq!(policy::eligible_source(c, "p", tip).unwrap().map(|r| r.id), Some(tip));
    if cfg!(debug_assertions) {
        assert_eq!(policy::rows_built() - before, 1, "only the candidate is built, never an ancestor");
    }
    // an ancestor forgotten by a root hides everything below it; one forgotten by a limit eviction does not
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=NULL WHERE id=?1", [chain[7]]).unwrap();
    assert!(policy::eligible_source(c, "p", tip).unwrap().is_some(), "a limit eviction is not a block");
    c.execute("UPDATE memory SET forget_root_id=?1 WHERE id=?1", [chain[7]]).unwrap();
    assert!(policy::eligible_source(c, "p", tip).unwrap().is_none());
    assert!(policy::eligible_source(c, "p", chain[6]).unwrap().is_some(), "the ancestors of the forgotten one are not below it");
    assert!(policy::eligible_source(c, "p", chain[8]).unwrap().is_none());
    // a missing ancestor ends its path and blocks nothing; another project or a forgotten candidate is not eligible
    c.execute("DELETE FROM memory WHERE id=?1", [chain[7]]).unwrap();
    assert!(policy::eligible_source(c, "p", tip).unwrap().is_some());
    assert!(policy::eligible_source(c, "q", tip).unwrap().is_none());
    c.execute("UPDATE memory SET state='forgotten' WHERE id=?1", [tip]).unwrap();
    assert!(policy::eligible_source(c, "p", tip).unwrap().is_none());
    // a cycle in the copied links ends too
    link(c, chain[0], chain[3], "loop");
    assert!(policy::eligible_source(c, "p", chain[2]).unwrap().is_some());
}

#[test]
fn the_source_titles_are_the_newest_ten_distinct_and_the_rest_is_a_count() {
    let d = db();
    let c = &d.conn;
    let cp = put_cp(c, "p", "w", "s", Some("main"), "target", FAR);
    for i in 0..40 {
        let src = put_cp(c, "p", "w", "s", Some("main"), &format!("source {i}"), FAR);
        link(c, cp, src, &format!("title {}", i % 31)); // 31 distinct, the first nine titles seen twice
    }
    let (_, s) = policy::show(c, "p", cp).unwrap().unwrap();
    // the newest sources carry titles 8..0 (i = 39..31) and then 30: the ten newest, oldest first
    let want: Vec<String> = std::iter::once(30).chain(0..9).map(|k| format!("title {k}")).collect();
    assert_eq!(s.titles, want);
    assert_eq!(s.more, 21);
    let bare = put_cp(c, "p", "w", "s", Some("main"), "none", FAR);
    assert_eq!(policy::show(c, "p", bare).unwrap().unwrap().1, policy::Sources::default());
}

// ---- review R4: retention counts and the doctor list without reading the rows ----

#[test]
fn retention_counts_and_applies_by_the_write_rules_without_reading_a_row() {
    let mut d = skewed(5);
    let s = Settings::default();
    // the previous algorithm, from the columns
    let mut c = d.conn.prepare("SELECT kind, expires_ms, verified_ms, chain_created_ms, occurred_ms, id FROM memory WHERE state='active' AND expires_ms > ?1").unwrap();
    let rows: Vec<(String, i64, i64, i64, i64, i64)> = c.query_map([T0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).unwrap().map(Result::unwrap).collect();
    drop(c);
    let (mut want, mut new_at) = (policy::RetentionPlan::default(), Vec::new());
    for (kind, expires, verified, chain, occurred, id) in &rows {
        let dec = kind == "decision";
        let new = if dec { (verified + policy::ms(s.retention_decision)).min(chain + policy::DECISION_ABS_LIMIT) } else { occurred + policy::ms(s.retention_checkpoint) }.max(T0);
        if new == *expires {
            continue;
        }
        let k = if dec { &mut want.decision } else { &mut want.checkpoint };
        match new {
            x if x == T0 => k.hidden += 1,
            x if x < *expires => k.earlier += 1,
            _ => k.later += 1,
        }
        new_at.push((*id, new));
    }
    assert!(want.decision.earlier + want.decision.later + want.decision.hidden + want.checkpoint.earlier + want.checkpoint.later + want.checkpoint.hidden > 0, "the fixture moves something");
    let before = policy::rows_built();
    assert_eq!(policy::retention_apply(&mut d.conn, &s, T0, None).unwrap(), policy::RetentionOutcome::Plan(want));
    assert_eq!(policy::rows_built(), before, "no row is built for a count");
    let wrong = policy::RetentionPlan::default();
    assert_eq!(policy::retention_apply(&mut d.conn, &s, T0, Some(&wrong)).unwrap(), policy::RetentionOutcome::Changed);
    assert_eq!(policy::retention_apply(&mut d.conn, &s, T0, Some(&want)).unwrap(), policy::RetentionOutcome::Applied(want));
    for (id, new) in new_at {
        assert_eq!(d.conn.query_row::<i64, _, _>("SELECT expires_ms FROM memory WHERE id=?1", [id], |r| r.get(0)).unwrap(), new, "row {id}");
    }
    assert_eq!(policy::retention_apply(&mut d.conn, &s, T0, None).unwrap(), policy::RetentionOutcome::Plan(Default::default()), "a second run changes nothing");
}

#[test]
fn the_doctor_decisions_item_keeps_its_groups_and_counts_over_a_large_set() {
    let d = db();
    let s = Settings::default();
    // 8 projects named a..h, 12 decisions each near expiry, plus decisions that are not
    for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        for i in 0..12 {
            let id = insert_decision(&d.conn, name, policy::next_seq(&d.conn).unwrap(), &format!("t{i}"), "title", "body", T0 + D);
            d.conn.execute("UPDATE memory SET verified_ms=?2 WHERE id=?1", params![id, T0]).unwrap();
        }
    }
    let z = insert_decision(&d.conn, "z", policy::next_seq(&d.conn).unwrap(), "far", "title", "body", T0 + 900 * D);
    d.conn.execute("UPDATE memory SET verified_ms=?2 WHERE id=?1", params![z, T0]).unwrap();
    let mut r = membaton::doctor::Report::default();
    membaton::doctor::decisions(&d.conn, T0 + 1, &s, &mut r);
    let text = r.text();
    assert!(text.starts_with("[warn] decisions: 96 near expiry"), "{text}");
    assert_eq!(text.matches(" (expires ").count(), 25, "five projects of five ids");
    assert!(text.contains("a: ") && text.contains("e: ") && !text.contains("f: "), "{text}");
    assert!(text.ends_with("; +71 more"), "{text}");
}

// ---- review R5: a resend renders only while the text fits ----

#[test]
fn a_range_that_no_longer_fits_stops_rendering_is_not_sent_in_part_and_goes_out_once_it_fits() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let s = Settings { prompt_delta_max_items: 2000, ..Settings::default() };
    // 1,000 checkpoints with long titles; all but the newest five are forgotten while the first block is built
    let ids: Vec<i64> = (0..1_000).map(|i| other_cp(&d.conn, &format!("{i} {}", "가".repeat(110)))).collect();
    let hide = |c: &Connection, ids: &[i64], state: &str| {
        for id in ids {
            c.execute("UPDATE memory SET state=?2 WHERE id=?1", params![id, state]).unwrap();
        }
    };
    hide(&d.conn, &ids[..995], "forgotten");
    let first = prompt(&mut d.conn, &ses, &s, T0);
    let seq = first.seq.expect("the five live rows");
    inject::ack(&d.conn, Host::Claude, "me", seq).unwrap();
    d.conn.execute("UPDATE delivery SET state='missed' WHERE kind='prompt'", []).unwrap();
    // restored since: the range now holds a thousand rows, far more text than the host takes
    hide(&d.conn, &ids[..995], "active");
    let rows = |c: &Connection| c.query_row::<i64, _, _>("SELECT count(*) FROM delivery WHERE kind='prompt'", [], |r| r.get(0)).unwrap();
    let before = (policy::rows_built(), rows(&d.conn));
    let again = prompt(&mut d.conn, &ses, &s, T0 + 1);
    if cfg!(debug_assertions) {
        // two attempts (with and without previews), each stopping inside its first page of 100 rows
        assert!(policy::rows_built() - before.0 <= 200 + 5, "rendering stopped at the limit: {} rows built", policy::rows_built() - before.0);
    }
    assert_eq!(rows(&d.conn), before.1, "no part of the range was sent as the whole");
    assert!(!again.output.contains(&"가".repeat(110)) || again.seq.is_some(), "only a new delta may carry these rows");
    let state: String = d.conn.query_row("SELECT state FROM delivery WHERE kind='prompt' ORDER BY rowid LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "missed", "the row waits");
    // once the range fits again, it is sent as it was: the same five rows
    hide(&d.conn, &ids[..995], "forgotten");
    let sent = prompt(&mut d.conn, &ses, &s, T0 + 2);
    let nonce = |t: &str| membaton::delivery::nonce_of(t).unwrap().to_string();
    assert_eq!(sent.output.replace(&nonce(&sent.output), "N"), first.output.replace(&nonce(&first.output), "N"));
    let state: String = d.conn.query_row("SELECT state FROM delivery WHERE kind='prompt' ORDER BY rowid LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "resent");
}

// ---- review R9: forget, purge and restore read a chain or cascade without its bodies ----

#[test]
fn forget_purge_and_restore_of_a_large_cascade_take_no_bodies_and_keep_their_plan_token_and_effect() {
    let mut d = db();
    let c = &mut d.conn;
    let big = "b".repeat(150_000);
    let old = insert_decision(c, "p", policy::next_seq(c).unwrap(), "auth", "old", "line", FAR);
    c.execute("UPDATE memory SET state='superseded' WHERE id=?1", [old]).unwrap();
    let cur = insert_decision(c, "p", policy::next_seq(c).unwrap(), "auth", "current", "line", FAR);
    let first: Vec<i64> = (0..60).map(|i| put_cp(c, "p", "w", "s", Some("main"), &format!("first {i}"), FAR)).collect();
    first.iter().for_each(|&i| link(c, i, cur, "current"));
    let second: Vec<i64> = (0..20).map(|i| put_cp(c, "p", "w", "s", Some("main"), &format!("second {i}"), FAR)).collect();
    second.iter().enumerate().for_each(|(k, &i)| link(c, i, first[k], "first"));
    let outside = put_cp(c, "p", "w", "s", Some("main"), "outside", FAR);
    let deps: Vec<i64> = first.iter().chain(&second).copied().collect();
    for &i in deps.iter().chain(&[outside]) {
        c.execute("UPDATE memory SET body=?2 WHERE id=?1", params![i, big]).unwrap();
    }
    c.execute("UPDATE memory SET state='superseded' WHERE id IN (?1, ?2, ?3, ?4, ?5)", params![first[1], first[2], first[3], second[4], second[5]]).unwrap();
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active' WHERE id IN (?1, ?2, ?3)", params![first[10], first[11], second[12]]).unwrap();
    let state = |c: &Connection, id: i64| c.query_row("SELECT state FROM memory WHERE id=?1", [id], |r| r.get::<_, String>(0)).unwrap();
    let bytes = |c: &Connection| c.query_row("SELECT sum(length(body)) FROM memory", [], |r| r.get::<_, i64>(0)).unwrap();
    let snapshot = |c: &Connection| -> Vec<(i64, String)> {
        c.prepare("SELECT id, state FROM memory ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let before_bytes = bytes(c);
    let s = Settings::default();

    // the plan: the ids not forgotten, the token a reference computes from the table, nothing changed by a plan
    let affected: Vec<(i64, String)> = [old, cur].iter().chain(&deps).map(|&i| (i, state(c, i))).filter(|x| x.1 != "forgotten").collect();
    let mut sorted = affected.clone();
    sorted.sort();
    let token = membaton::scope::sha256_hex(format!("forget|p|topic:auth|{}", sorted.iter().map(|(i, s)| format!("{i}:{s}")).collect::<Vec<_>>().join(",")).as_bytes())[..16].to_string();
    let others: Vec<i64> = deps.iter().copied().filter(|&i| state(c, i) != "forgotten").collect();
    let snap = snapshot(c);
    let built = policy::rows_built();
    let plan = policy::forget(c, "p", policy::Target::Topic("auth"), Trust::User, None, &s, T0).unwrap();
    if cfg!(debug_assertions) {
        assert_eq!(policy::rows_built() - built, (2 + deps.len()) as u64, "the chain and the cascade, one row each");
    }
    assert_eq!(plan, policy::ForgetOutcome::Plan { others: others.clone(), token: token.clone(), changed: false });
    let shown = policy::plan_fields(&others, &token, false);
    assert_eq!((shown["would_hide"].as_u64(), shown["ids"].as_array().map(Vec::len), shown["more"].as_u64()), (Some(77), Some(20), Some(57)));
    assert_eq!(snapshot(c), snap, "a plan changes nothing");
    let wrong = policy::forget(c, "p", policy::Target::Topic("auth"), Trust::User, Some("0000000000000000"), &s, T0).unwrap();
    assert_eq!(wrong, policy::ForgetOutcome::Plan { others: others.clone(), token: token.clone(), changed: true });
    assert_eq!(snapshot(c), snap, "a rejected token changes nothing");

    // the purge plan lists the same rows without any body
    let p = policy::purge_plan(c, "p", policy::Target::Topic("auth"), &s, T0).unwrap().unwrap();
    let mut want: Vec<i64> = [old, cur].iter().chain(&deps).copied().collect();
    want.sort_unstable();
    assert_eq!(p.rows.iter().map(|r| r.id).collect::<Vec<_>>(), want);
    assert!(p.rows.iter().all(|r| r.body.is_empty()), "no body was read");
    assert!(p.rows.iter().all(|r| r.state == state(c, r.id)));

    // the confirmed forget marks exactly the affected rows; the restore returns them and every body is intact
    let policy::ForgetOutcome::Done { root_id, forgotten, cascade, superseded } = policy::forget(c, "p", policy::Target::Topic("auth"), Trust::User, Some(&token), &s, T0).unwrap() else { panic!() };
    assert_eq!((forgotten.len(), cascade.len() + superseded.len()), (2, 77));
    assert_eq!(superseded.len(), 5);
    assert!(affected.iter().all(|(i, _)| state(c, *i) == "forgotten") && state(c, outside) == "active");
    assert_eq!(bytes(c), before_bytes);
    let policy::RestoreOutcome::Restored(back) = policy::restore(c, "p", root_id, &s, T0).unwrap() else { panic!() };
    assert_eq!(back.len(), 2 + 77);
    assert_eq!(snapshot(c).into_iter().map(|x| x.1).collect::<Vec<_>>(), snap.into_iter().map(|x| x.1).collect::<Vec<_>>(), "every state is as before");
    assert_eq!(bytes(c), before_bytes);

    // the purge deletes what its plan listed, and leaves the row outside
    let done = policy::purge_planned(c, "p", policy::Target::Topic("auth"), &want, &s, T0).unwrap();
    let policy::PurgeOutcome::Done(done) = done else { panic!("{done:?}") };
    let mut gone = done.deleted.clone();
    gone.sort_unstable();
    assert_eq!(gone, want);
    assert_eq!(c.query_row("SELECT count(*) FROM memory", [], |r| r.get::<_, i64>(0)).unwrap(), 1, "only the row outside the cascade remains");
}

// ---- 0017 P4: a decision topic's history, read by its own index ----

fn put_decision(c: &Connection, project: &str, topic: &str, rev: i64, state: &str, marked: bool, retired_ms: Option<i64>) -> i64 {
    let seq = policy::next_seq(c).unwrap();
    c.execute(
        "INSERT INTO memory(seq, project_id, kind, topic_key, title, body, norm_text, fts_text, trust, state, revision, chain_created_ms, host,
           occurred_ms, verified_ms, created_ms, expires_ms, state_changed_ms, retired_ms, decision_retired, forgotten_from)
         VALUES (?1, ?2, 'decision', ?3, 'title', 'a body that the lookup must not load', '', '', 'agent', ?4, ?5, ?6, 'codex', ?6, ?6, ?6, ?7, ?6, ?8, ?9,
           CASE WHEN ?4 = 'forgotten' THEN 'superseded' END)",
        params![seq, project, topic, state, rev, T0, T0 + 400 * D, retired_ms, marked],
    )
    .unwrap();
    c.last_insert_rowid()
}

#[test]
fn a_topics_history_is_read_by_its_own_index_with_a_scalar_projection_whatever_else_the_project_holds() {
    let s = Settings::default();
    let d = db();
    let c = &d.conn;
    // unrelated: 3,000 live checkpoints of the project, and the same topic names in another project
    for i in 0..3_000 {
        put_cp(c, "p", "w", "s", Some("main"), &format!("cp {i}"), FAR);
    }
    for r in 1..=40 {
        put_decision(c, "other", "long", r + 5_000, "superseded", false, None);
    }
    // a long topic: 1,500 superseded revisions, then 40 forgotten ones above them
    for r in 1..=1_500 {
        put_decision(c, "p", "long", r, "superseded", false, None);
    }
    for r in 1_501..=1_540 {
        put_decision(c, "p", "long", r, "forgotten", false, None);
    }
    for r in 1..=20 {
        put_decision(c, "p", "short", r, "superseded", false, None);
    }
    let retired = put_decision(c, "p", "retired", 7, "superseded", true, Some(T0));
    put_decision(c, "p", "hidden", 3, "superseded", true, Some(T0 - 400 * D));
    let active = put_decision(c, "p", "live", 9, "active", false, None);
    membaton::db::refresh_stats(c).unwrap();
    let now = T0 + D;
    let measure = |topic: &str| {
        let (before, steps) = (policy::rows_built(), Steps::on(c));
        let t = policy::topic_of(c, "p", topic, now, &s).unwrap();
        (t, steps.read(), policy::rows_built() - before)
    };
    // the long history: the newest retained revision, no row built, steps independent of the 1,500 older rows
    let (t, long_steps, built) = measure("long");
    assert_eq!((t.active.is_none(), t.retired.is_none(), t.old_revision, t.top_revision(), built), (true, true, 1_500, 1_500, 0));
    let (t, short_steps, _) = measure("short");
    assert_eq!(t.top_revision(), 20);
    eprintln!("0017 P4 history: long topic (1,500 + 40 forgotten) {long_steps} step units, short topic {short_steps}");
    assert!(long_steps <= short_steps + 5, "the 1,500 older rows are not walked: {long_steps} against {short_steps}");
    // a retired head: one row, without its body; a hidden marker: no head and the marker named; absent and live topics
    let (t, _, built) = measure("retired");
    let h = t.retired.as_ref().expect("a retired head");
    assert_eq!((h.id, h.revision, built, h.body.as_str(), t.stale_marks.is_empty(), t.state()), (retired, 7, 1, "", true, "retired"));
    let (t, _, built) = measure("hidden");
    assert_eq!((t.head().is_none(), t.stale_marks.len(), t.old_revision, built), (true, 1, 3, 1), "one narrow row, read only to see that its grace is over");
    let (t, _, built) = measure("absent");
    assert_eq!((t.head().is_none(), t.top_revision(), t.stale_marks.len(), built), (true, 0, 0, 0));
    let (t, live_steps, built) = measure("live");
    assert_eq!((t.active.as_ref().map(|a| a.id), built), (Some(active), 1));
    assert!(live_steps <= 5);
    // another project's rows of the same topic never count
    let seen = policy::topic_of(c, "p", "long", now, &s).unwrap();
    assert_eq!(seen.old_revision, 1_500);
    assert_eq!(policy::topic_of(c, "other", "long", now, &s).unwrap().old_revision, 5_040);
    // the active head's read, as the product sends it: the unique one-active index by project and topic, never the history index and no sort
    let active_sql = policy::active_head_sql();
    let p = plan(c, &active_sql, &[&"p", &"live"]);
    assert!(p.contains("USING INDEX one_active_decision (project_id=? AND topic_key=?)") && !p.contains("decision_history") && !p.contains("TEMP B-TREE") && !p.contains("SCAN"), "{p}");
    // the statement itself, as the product sends it: the topic's index, a search by project and topic, no sort
    for topic in ["long", "retired", "absent"] {
        let p = plan(c, policy::TOPIC_NEWEST_SQL, &[&"p", &topic]);
        assert!(p.contains("USING INDEX decision_history (project_id=? AND topic_key=?)") && !p.contains("TEMP B-TREE") && !p.contains("SCAN"), "{topic}: {p}");
    }
}
