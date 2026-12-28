//! 0018 P5: bounded reads, finite branch-protecting eviction, storage defaults and the paged list (spec section 6).
//! The first six tests were written before the implementation and failed on the previous code (artifacts/0018/p5-red.log);
//! the rest was added with it.
use crate::common;
use common::*;
use membaton::core::Core;
use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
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
        Steps::every(c, 100)
    }
    /// Counted in units of `n` steps.
    fn every(c: &Connection, n: i32) -> Steps {
        let unit = n;
        unsafe extern "C" fn tick(arg: *mut std::ffi::c_void) -> std::ffi::c_int {
            unsafe { &*(arg as *const AtomicU64) }.fetch_add(1, Ordering::Relaxed);
            0
        }
        let n = Box::new(AtomicU64::new(0));
        let h = unsafe { c.handle() };
        unsafe { rusqlite::ffi::sqlite3_progress_handler(h, unit, Some(tick), &*n as *const AtomicU64 as *mut _) };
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

/// An agent session's edit of the document of worktree `wt` of project 'p' (a session with no row: its memory state is normal).
fn edit_doc(c: &mut Connection, wt: &str, sid: &str, goal: Option<&str>, add: &[(Section, &str)], at: i64) -> i64 {
    let who = Who { actor: Actor::Agent, host: "codex", session: Some(sid) };
    let e = Edit { goal, add: add.to_vec(), remove: vec![], event_id: None };
    let ctx = Ctx { token: None, language: None, retention_ms: 30 * D };
    handoff::edit(c, "p", wt, &who, &e, &ctx, at).unwrap().doc.map_or(0, |d| d.revision)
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
fn the_decision_cap_defaults_to_off() {
    // the checkpoint cap is a retired setting (no checkpoint is written, so none is counted or evicted); it leaves with the settings in P3
    assert_eq!(Settings::default().decisions_per_project, Cap::Off);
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
        // the worktree's document, read by its key whatever else the database holds: n/10 revisions of its own, a document in each of the five
        // other worktrees and n legacy checkpoints (world) beside it
        let rev = edit_doc(&mut d.conn, "w", "writer", Some("the goal of w"), &[(Section::Open, "work still open")], T0);
        for i in 0..n / 10 {
            edit_doc(&mut d.conn, "w", "writer", Some(&format!("the goal of w {i}")), &[], T0 + 1 + i as i64);
        }
        for w in 0..5 {
            edit_doc(&mut d.conn, &format!("other{w}"), "o", Some("another worktree's goal"), &[(Section::Next, "elsewhere")], T0);
        }
        assert!(rev > 0);
        let ses = session(&d.conn, "me", "w");
        let (s, git) = (Settings::default(), gs("main", Some('a')));
        let cx = StartCtx { session: &ses, git: &git, settings: &s };
        let k = Steps::on(&d.conn);
        let text = inject::session_start(&mut d.conn, &cx, Default::default(), None, None, false, T0 + n as i64).unwrap();
        assert!(text.contains("decision ") && text.contains("work still open") && text.contains("the goal of w "), "the start block carries the decisions and the document");
        assert!(!text.contains("mine") && !text.contains("another worktree") && !text.contains("elsewhere"), "and no checkpoint and no other worktree's document");
        k.read()
    };
    let (small, large) = (measure(300), measure(3000));
    println!("session start steps: {small} at 300 rows, {large} at 3000 rows");
    assert!(large < small * 2, "work grew from {small} to {large} for ten times the rows");
}

#[test]
fn a_prompt_reads_at_most_65_revision_rows_of_a_long_range_and_its_work_does_not_grow_with_the_revisions() {
    // another session edited the document n times since this one last saw it: the check for an edit that is not its own stops at the first row
    // that names another actor, and after 64 rows counts the range as found
    let measure = |n: usize| {
        let mut d = db();
        let ses = session(&d.conn, "me", "w");
        d.conn.execute("UPDATE session SET start_served = 1 WHERE session_id = 'me'", []).unwrap();
        // the session's own edits first (they name the session itself), so the first rows of the range are not another's
        for i in 0..n {
            let who = Who { actor: Actor::Agent, host: "claude", session: Some("me") };
            let e = Edit { goal: Some(&format!("goal {i}")), add: vec![], remove: vec![], event_id: None };
            handoff::edit(&mut d.conn, "p", "w", &who, &e, &Ctx { token: None, language: None, retention_ms: 30 * D }, T0 + i as i64).unwrap();
        }
        edit_doc(&mut d.conn, "w", "other", Some("the last word"), &[], T0 + n as i64);
        let s = Settings::default();
        let k = Steps::on(&d.conn);
        let a = prompt(&mut d.conn, &ses, &s, T0 + n as i64 + 1);
        // more than 64 rows in the range count as found, so the document is carried whatever the rows say
        assert!(a.output.contains("Handoff document changed by another session:") && a.output.contains("the last word"), "{}", a.output);
        k.read()
    };
    let (small, large) = (measure(120), measure(1200));
    println!("prompt steps: {small} beside 120 revisions, {large} beside 1200");
    assert!(large < small.max(8) * 2, "the prompt's work grew from {small} to {large} for ten times the revisions");
}

#[test]
fn the_prompt_delta_work_per_backlog_row_stays_small() {
    // another session left n decisions in this project: the delta shows the first 3 and counts the rest
    let measure = |n: usize| {
        let mut d = db();
        let tx = d.conn.unchecked_transaction().unwrap();
        for i in 0..n {
            put_dec(&tx, &format!("backlog{i}"), "agent", T0, FAR);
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

#[derive(Debug, PartialEq, Eq)]
struct Parts {
    cli: Vec<String>,
    agent: Vec<String>,
    cli_previews: Vec<String>,
    agent_previews: Vec<String>,
    omitted: usize,
}

fn old_parts(c: &Connection, ses: &scope::Session, s: &Settings, now: i64) -> Parts {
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
    Parts {
        cli: cli.iter().map(|r| line(r)).collect(),
        agent: agent.iter().map(|r| line(r)).collect(),
        cli_previews: cli.iter().map(|r| preview(r)).collect(),
        agent_previews: agent.iter().map(|r| preview(r)).collect(),
        omitted: ds.len() - cli.len() - agent.len(),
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
            for (decisions, quiet) in [(15, false), (0, false), (1, false), (3, false), (15, true), (1, true), (3, true)] {
                let mut s = Settings { session_start_decisions: decisions, ..Settings::default() };
                if quiet {
                    (s.stale_reverify_after, s.stale_promote_before_expiry) = (Duration::from_secs(365 * 86_400), Duration::from_secs(3600));
                }
                let git = gs(branch, Some('a'));
                let cx = StartCtx { session: &ses, git: &git, settings: &s };
                let before = policy::rows_built();
                let a = inject::assemble(&d.conn, &cx, T0).unwrap();
                let built = policy::rows_built() - before;
                let old = old_parts(&d.conn, &ses, &s, T0);
                let new = match &a {
                    Some(a) => Parts {
                        cli: a.cli.clone(),
                        agent: a.agent.clone(),
                        cli_previews: a.cli_previews.clone(),
                        agent_previews: a.agent_previews.clone(),
                        omitted: a.omitted,
                    },
                    None => Parts { cli: vec![], agent: vec![], cli_previews: vec![], agent_previews: vec![], omitted: 0 },
                };
                assert_eq!(new, old, "seed {seed} branch {branch} limit {decisions}");
                if cfg!(debug_assertions) {
                    // the start builds at most the decision limit: no checkpoint row of the project's legacy ones is built
                    assert!(built <= u64::from(decisions), "seed {seed}: {built} rows built");
                }
                assert!(a.as_ref().is_none_or(|a| a.document.is_none() && a.recent.is_none()), "the assembly of the decisions holds no document and no turn, whatever legacy checkpoints the project holds");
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

/// An agent decision with the given title, from nobody in particular.
fn titled_dec(c: &Connection, topic: &str, title: &str) -> i64 {
    insert_decision(c, "p", policy::next_seq(c).unwrap(), topic, title, "b", FAR)
}

#[test]
fn a_backlog_beyond_the_limit_is_served_in_order_counted_and_carries_the_document_once_beside_the_first_page() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let s = Settings::default(); // three items
    // ten decisions of other sessions, and a document another session edited: the document is a delta item of its own beside the three
    let ids: Vec<i64> = (0..10).map(|i| if i == 4 { put_dec(&d.conn, "mid", "agent", T0, FAR) } else { put_dec(&d.conn, &format!("b{i}"), "agent", T0, FAR) }).collect();
    let rev = edit_doc(&mut d.conn, "w", "other", Some("backlog document"), &[(Section::Open, "x")], T0);
    let mut shown = Vec::new();
    for (round, more) in [7, 4, 1, 0].into_iter().enumerate() {
        let before = policy::rows_built();
        let a = prompt(&mut d.conn, &ses, &s, T0 + round as i64);
        if cfg!(debug_assertions) {
            assert!(policy::rows_built() - before <= 3 + 1, "round {round}: at most the page was built");
        }
        let seq = a.seq.expect("a delta");
        assert_eq!(a.output.contains(&format!("{more} more at the next prompt")), more > 0, "round {round}: {}", a.output);
        // the document comes with the first answer only, and the hook's ack of its revision ends it
        assert_eq!(a.output.contains("Goal: backlog document"), round == 0, "round {round}: {}", a.output);
        assert_eq!(a.doc, (round == 0).then_some(rev), "round {round}");
        shown.push((seq, a.output));
        let c = inject::ack(&d.conn, Host::Claude, "me", Some(seq), a.doc).unwrap();
        assert_eq!(c, Some(seq));
    }
    let seqs: Vec<i64> = ids.iter().map(|&i| d.conn.query_row("SELECT seq FROM memory WHERE id=?1", [i], |r| r.get(0)).unwrap()).collect();
    assert_eq!(shown.iter().map(|s| s.0).collect::<Vec<_>>(), [seqs[2], seqs[5], seqs[8], seqs[9]], "each prompt serves the next three rows, never skipping one");
    assert!(shown[1].1.contains("[decision · claude] decision mid"), "{}", shown[1].1);
    assert!(prompt(&mut d.conn, &ses, &s, T0 + 9).seq.is_none(), "nothing is left");
}

#[test]
fn a_legacy_checkpoint_of_the_worktree_is_no_delta_row_and_no_part_of_the_answer() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let _first = other_cp(&d.conn, "older one");
    let _dec = put_dec(&d.conn, "t", "agent", T0, FAR);
    let _second = other_cp(&d.conn, "newer one");
    let a = prompt(&mut d.conn, &ses, &Settings::default(), T0);
    assert!(a.output.contains("decision t"), "{}", a.output);
    assert!(!a.output.contains("older one") && !a.output.contains("newer one") && !a.output.contains("Goal:") && !a.output.contains("[checkpoint ·"), "{}", a.output);
    assert!(!a.output.contains("more at the next prompt"));
    assert_eq!(a.doc, None);
}

#[test]
fn a_range_sent_again_is_read_in_pages_and_equals_what_was_sent() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let s = Settings { prompt_delta_max_items: 250, ..Settings::default() };
    for i in 0..150 {
        titled_dec(&d.conn, &format!("d{i}"), &format!("r{i}"));
    }
    let first = prompt(&mut d.conn, &ses, &s, T0);
    let seq = first.seq.unwrap();
    inject::ack(&d.conn, Host::Claude, "me", Some(seq), None).unwrap();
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
    let again = policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s", &git), &dec("one", "other words"), &s, T0 + 1).unwrap();
    assert!(matches!(again, policy::Outcome::Written { revision: 2, .. }), "a new revision does not raise the count");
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
        // the objects schema 13 dropped come back first, so the fixture chain below can drop them again as the older schemas had them
        add_task_objects(&c);
        to_schema_6(&c);
    }
    let stats = |c: &Connection| c.query_row::<i64, _, _>("SELECT count(*) FROM sqlite_stat1 WHERE idx LIKE 'memory_ckpt_%'", [], |r| r.get(0)).unwrap_or(0);
    let c = membaton::db::open(&path).unwrap();
    assert_eq!(stats(&c), 1, "the migration that creates the indexes analyzes them");
    drop(c);
    let home = TempDir::new("statshome");
    let core = Core::open(home.path(), TOKEN.into(), Settings::default(), loaded_git("git"), home.path().join("user")).unwrap();
    for i in 0..50 {
        put_cp(&core.conn(), "p", "w", "s", Some("main"), &format!("g{i}"), FAR);
    }
    assert_eq!(stats(&core.conn()), 0);
    core.tick(&membaton::daemon::Home { dir: home.path().to_path_buf(), test: true }, policy::wall_ms());
    assert_eq!(stats(&core.conn()), 1, "the tick refreshes them, outside any hook request");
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
        ("memory_dec_trust", "(m.kind = 'decision' AND m.trust = ?3) ORDER BY m.verified_ms DESC, m.seq DESC LIMIT 5", vec![&"agent" as &dyn rusqlite::ToSql]),
        ("memory_ckpt_session", "(m.kind = 'checkpoint' AND m.worktree_id = ?3 AND m.host = ?4 AND m.session_id = ?5) ORDER BY m.seq DESC LIMIT 1", vec![&"w", &"codex", &"old"]),
    ];
    for (index, tail, extra) in cases {
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&T0, &"p"];
        args.extend(extra);
        let p = plan(&d.conn, &format!("SELECT m.id FROM memory m WHERE {live} AND {tail}"), &args);
        assert!(p.contains(index) && !p.contains("TEMP B-TREE"), "{index}: {p}");
    }
    // the prompt delta (U133): the production page reads the decisions in seq order (nothing else: the selected head went with the tasks), and the
    // production count of a long range reads index entries only
    let (zero, top) = (0i64, i64::MAX);
    let args: Vec<&dyn rusqlite::ToSql> = vec![&T0, &"p", &zero, &"codex", &"s", &top];
    let page = plan(&d.conn, &inject::delta_page_sql(30), &args);
    assert!(page.contains("memory_delta") && !page.contains("TEMP B-TREE") && !page.contains("SCAN m"), "{page}");
    let count = plan(&d.conn, &inject::delta_count_sql(), &args);
    assert!(count.contains("COVERING INDEX memory_delta") && !count.contains("SCAN m"), "{count}");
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
fn retention_counts_and_applies_by_the_write_rules_without_reading_a_row_and_leaves_legacy_checkpoints_alone() {
    let mut d = skewed(5);
    let s = Settings::default();
    // documents of several worktrees, edited at different times: those whose expiry is not `updated_ms + retention.checkpoint` are what a changed setting moves
    let keep = policy::ms(s.retention_checkpoint);
    for wt in ["d0", "d1", "d2", "d3"] {
        edit_doc(&mut d.conn, wt, "s", Some("goal"), &[(Section::Open, "x")], T0);
    }
    // one stored under an earlier, longer setting (its expiry is later than the rule gives now), one under a shorter (earlier), one equal to the rule,
    // and one far beyond it; each last edit at a time of its own
    for (wt, age, expires) in [("d0", 10 * D, T0 - 10 * D + keep + 5 * D), ("d1", 5 * D, T0 - 5 * D + keep - 5 * D), ("d2", 2 * D, T0 - 2 * D + keep), ("d3", D, T0 + 400 * D)] {
        d.conn.execute("UPDATE handoff SET updated_ms = ?2, expires_ms = ?3, goal_ms = ?2, goal_expires_ms = ?3 WHERE worktree_id = ?1", params![wt, T0 - age, expires]).unwrap();
        d.conn.execute("UPDATE handoff_item SET written_ms = ?2, expires_ms = ?3 WHERE work_id = (SELECT id FROM handoff WHERE worktree_id = ?1)", params![wt, T0 - age, expires]).unwrap();
    }
    let docs_before: Vec<(String, i64)> = d.conn.prepare("SELECT worktree_id, expires_ms FROM handoff ORDER BY worktree_id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    let cps_before: Vec<(i64, i64)> = d.conn.prepare("SELECT id, expires_ms FROM memory WHERE kind = 'checkpoint' ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    assert!(cps_before.len() > 50, "the fixture holds legacy checkpoints");
    // the rule, from the columns: decisions by their verification, documents by their last edit
    let mut c = d.conn.prepare("SELECT expires_ms, verified_ms, chain_created_ms, id FROM memory WHERE kind = 'decision' AND state='active' AND standing = 0 AND expires_ms > ?1").unwrap();
    let rows: Vec<(i64, i64, i64, i64)> = c.query_map([T0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect();
    drop(c);
    let (mut want, mut new_at) = (policy::RetentionPlan::default(), Vec::new());
    for (expires, verified, chain, id) in &rows {
        let new = (verified + policy::ms(s.retention_decision)).min(chain + policy::DECISION_ABS_LIMIT).max(T0);
        if new == *expires {
            continue;
        }
        match new {
            x if x == T0 => want.decision.hidden += 1,
            x if x < *expires => want.decision.earlier += 1,
            _ => want.decision.later += 1,
        }
        new_at.push((*id, new));
    }
    assert!(want.decision.earlier + want.decision.later + want.decision.hidden > 0, "the fixture moves a decision");
    // documents, a goal and an entry each: those of d0 and d3 earlier (their stored expiry is later than the rule gives), of d1 later; d2 is
    // already what the rule gives
    want.handoff = policy::Shift { earlier: 4, later: 2, hidden: 0 };
    let before = policy::rows_built();
    assert_eq!(policy::retention_apply(&mut d.conn, &s, T0, None).unwrap(), policy::RetentionOutcome::Plan(want));
    assert_eq!(policy::rows_built(), before, "no row is built for a count");
    let wrong = policy::RetentionPlan::default();
    assert_eq!(policy::retention_apply(&mut d.conn, &s, T0, Some(&wrong)).unwrap(), policy::RetentionOutcome::Changed);
    assert_eq!(policy::retention_apply(&mut d.conn, &s, T0, Some(&want)).unwrap(), policy::RetentionOutcome::Applied(want));
    for (id, new) in new_at {
        assert_eq!(d.conn.query_row::<i64, _, _>("SELECT expires_ms FROM memory WHERE id=?1", [id], |r| r.get(0)).unwrap(), new, "row {id}");
    }
    for (wt, was) in &docs_before {
        let (updated, now): (i64, i64) = d.conn.query_row("SELECT updated_ms, expires_ms FROM handoff WHERE worktree_id = ?1", [wt], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(now, updated + keep, "document {wt}: the rule's expiry after the apply (it was {was})");
    }
    let cps_after: Vec<(i64, i64)> = d.conn.prepare("SELECT id, expires_ms FROM memory WHERE kind = 'checkpoint' ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    assert_eq!(cps_after, cps_before, "a legacy checkpoint expires by the rule it was written under: retention apply leaves it alone");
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
    // 1,000 decisions with long titles; all but the newest five are forgotten while the first block is built
    let ids: Vec<i64> = (0..1_000).map(|i| titled_dec(&d.conn, &format!("t{i}"), &format!("{i} {}", "가".repeat(110)))).collect();
    let hide = |c: &Connection, ids: &[i64], state: &str| {
        for id in ids {
            c.execute("UPDATE memory SET state=?2 WHERE id=?1", params![id, state]).unwrap();
        }
    };
    hide(&d.conn, &ids[..995], "forgotten");
    let first = prompt(&mut d.conn, &ses, &s, T0);
    let seq = first.seq.expect("the five live rows");
    inject::ack(&d.conn, Host::Claude, "me", Some(seq), None).unwrap();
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
    let done = policy::purge_planned(c, "p", policy::Target::Topic("auth"), &want, &[], &s, T0).unwrap();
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

// ---- 0017 P8d4 U129: a prune selects its due rows once, through the index of the live reads ----

/// A project of `live` ordinary checkpoints and `due` superseded ones whose grace is long over.
fn prune_fixture(live: usize, due: usize) -> (Db, i64) {
    let d = db();
    let now = T0 + 100 * D;
    let tx = d.conn.unchecked_transaction().unwrap();
    for i in 0..live {
        put_cp(&tx, "p", &format!("w{}", i % 7), "s", None, &format!("live {i}"), now + D);
    }
    for i in 0..due {
        let id = put_cp(&tx, "p", "w0", "s", None, &format!("due {i}"), now - 30 * D);
        tx.execute("UPDATE memory SET state = 'superseded', state_changed_ms = ?2 WHERE id = ?1", params![id, now - 30 * D]).unwrap();
    }
    tx.commit().unwrap();
    common::walk(&d.conn, now);
    (d, now)
}

/// The VM steps (units of 100) of the prune of that fixture, and of one pass of the rule's scan over the whole table as every step used to make.
fn prune_and_one_scan(live: usize, due: usize) -> (u64, u64) {
    let (mut d, now) = prune_fixture(live, due);
    let g = membaton::policy::ms(Settings::default().retention_grace);
    let gone = "(m.expires_ms + ?1 <= ?2 OR (m.state <> 'active' AND coalesce(CASE WHEN m.state = 'superseded' AND (m.standing = 1 OR m.decision_retired = 1) THEN m.retired_ms END, m.state_changed_ms, m.created_ms)
        + CASE WHEN m.standing = 1 AND m.state = 'superseded' THEN ?4 ELSE ?1 END <= ?2))";
    let s = Steps::on(&d.conn);
    let ids: Vec<i64> = d.conn.prepare(&format!("SELECT m.id FROM memory m NOT INDEXED WHERE {gone} ORDER BY m.seq")).unwrap().query_map(params![g, now, 0, g], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let one = s.read();
    assert_eq!(ids.len(), due);
    let out = policy::prune(&mut d.conn, &membaton::settings::Loaded { settings: Settings::default(), errors: vec![], warnings: vec![] }, now, false).unwrap();
    assert!(matches!(out, policy::PruneOutcome::Done { deleted, .. } if deleted == due), "{out:?}");
    (s.read() - one, one)
}

#[test]
fn a_prune_makes_one_selection_of_its_due_rows_so_the_work_on_rows_that_stay_is_at_most_a_pass_or_two() {
    let (small, scan_small) = prune_and_one_scan(1000, 100);
    let (large, scan_large) = prune_and_one_scan(8000, 100);
    let (grow, one_pass) = (large - small, scan_large - scan_small);
    // the earlier steps each made a pass of their own (the due rows, the marks, the deletion): well over twice one pass
    assert!(grow < 2 * one_pass, "the prune's growth with the rows that stay is below two passes of the rule's scan");
    // every step after the selection works on the bound list through a key
    let d = db();
    let plan = |sql: &str| -> String {
        let mut st = d.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let args = vec!["[1]"; st.parameter_count()];
        st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(" | ")
    };
    for (sql, index) in [
        ("DELETE FROM memory WHERE id IN (SELECT value FROM json_each(?1))", "INTEGER PRIMARY KEY"),
        ("SELECT DISTINCT memory_id FROM memory_source WHERE source_id IN (SELECT value FROM json_each(?1))", "memory_source_by_source"),
    ] {
        let p = plan(sql);
        assert!(p.contains(index) && !p.contains("SCAN memory") && !p.contains("SCAN memory_source"), "{sql}: {p}");
    }
    let p = plan("SELECT m.id FROM memory m INDEXED BY memory_live WHERE m.expires_ms + 1 <= 2 ORDER BY m.seq");
    assert!(p.contains("memory_live"), "{p}");
}

/// U133: the prompt's delta reads the project's decisions and at most the selected head, so the checkpoints of the project (of any
/// worktree, never selected) behind the cursor cost it nothing, with and without statistics.
#[test]
fn the_prompt_delta_work_does_not_grow_with_the_checkpoints_of_the_project() {
    for stats in [false, true] {
        let measure = |checkpoints: usize| -> u64 {
            let mut d = db();
            let ses = session(&d.conn, "me", "w");
            d.conn.execute("UPDATE session SET start_served = 1 WHERE session_id = 'me'", []).unwrap();
            let tx = d.conn.unchecked_transaction().unwrap();
            for i in 0..checkpoints {
                put_cp(&tx, "p", if i % 3 == 0 { "w" } else { "other" }, "old", Some("main"), &format!("c{i}"), FAR);
            }
            for i in 0..3 {
                put_dec(&tx, &format!("d{i}"), "agent", T0, FAR);
            }
            tx.commit().unwrap();
            if stats {
                membaton::db::refresh_stats(&d.conn).unwrap();
            }
            let k = Steps::on(&d.conn);
            let a = prompt(&mut d.conn, &ses, &Settings::default(), T0);
            let steps = k.read();
            // exactly the three decisions in order, as lines of the block; no checkpoint line, goal or head (a substring test would meet a nonce)
            let lines: Vec<&str> = a.output.lines().filter(|l| l.starts_with("- [")).collect();
            assert!(a.seq.is_some() && lines.len() == 3, "stats {stats}: {}", a.output);
            for (i, l) in lines.iter().enumerate() {
                assert!(l.starts_with(&format!("- [decision · claude] decision d{i} ")), "stats {stats}: {l}");
            }
            assert!(!a.output.lines().any(|l| l.starts_with("Goal: ") || l.starts_with("- [checkpoint")), "stats {stats}: {}", a.output);
            steps
        };
        let (small, large) = (measure(300), measure(3000));
        println!("stats {stats}: prompt delta steps {small} beside 300 checkpoints, {large} beside 3000");
        assert!(large < small.max(8) * 2, "stats {stats}: the delta's work grew from {small} to {large} for ten times the checkpoints");
    }
}

fn bind(v: &[Box<dyn rusqlite::ToSql>]) -> Vec<&dyn rusqlite::ToSql> {
    v.iter().map(|b| b.as_ref()).collect()
}

/// U133: the prompt delta's two production statements (page and count) against an independent scan without any index: every mix of
/// hosts, sessions (a null one too), states, expiry and projects, with legacy checkpoint rows among them that no statement may return (the
/// selected head went with the tasks: the delta is decisions only); both bounds; with and without statistics.
#[test]
fn the_production_delta_statements_equal_an_independent_scan_and_never_return_a_checkpoint() {
    const PAD: &str = "aabbccddeeff00112233445566778899";
    let (cps, decs) = (300i64, 300i64);
    let len = cps + decs;
    let mut d = db();
    let tx = d.conn.transaction().unwrap();
    tx.execute(
        "WITH RECURSIVE vals(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM vals WHERE i<?1)
         INSERT INTO memory(seq,project_id,worktree_id,kind,topic_key,title,body,norm_text,fts_text,trust,revision,chain_created_ms,host,session_id,occurred_ms,verified_ms,created_ms,expires_ms)
         SELECT i, CASE WHEN i%217=0 THEN 'other' ELSE ?2 END, CASE WHEN i<=?3 THEN printf('%032d',i%4) END,
           CASE WHEN i<=?3 THEN 'checkpoint' ELSE 'decision' END, CASE WHEN i>?3 THEN 'd'||i END, 'Test '||i, 'Body', '', '', 'agent', 1, ?4,
           CASE WHEN i%2=0 THEN 'codex' ELSE 'claude' END,
           CASE WHEN i%41=0 THEN NULL WHEN i%43=0 THEN 'same' ELSE 'fx' END, ?4, ?4, ?4,
           CASE WHEN i%107=0 THEN ?4 ELSE ?4+999 END FROM vals",
        params![len, PAD, cps, T0],
    )
    .unwrap();
    tx.execute("UPDATE memory SET state='superseded' WHERE seq%97=0", []).unwrap();
    tx.execute("UPDATE memory SET state='forgotten' WHERE seq%103=0", []).unwrap();
    tx.commit().unwrap();
    let args = |from: i64, upto: i64| -> Vec<Box<dyn rusqlite::ToSql>> { vec![Box::new(T0 + 1), Box::new(PAD), Box::new(from), Box::new("codex"), Box::new("same"), Box::new(upto)] };
    let scan = "m.state='active' AND m.expires_ms>?1 AND m.project_id=?2 AND m.seq>?3 AND m.seq<=?6 AND NOT (m.host=?4 AND m.session_id IS ?5) AND m.kind='decision'";
    let mut compared = 0;
    for refreshed in [false, true] {
        if refreshed {
            membaton::db::refresh_stats(&d.conn).unwrap();
        }
        let ids = |sql: &str, a: &[&dyn rusqlite::ToSql]| -> Vec<i64> { d.conn.prepare(sql).unwrap().query_map(a, |r| r.get(0)).unwrap().map(Result::unwrap).collect() };
        let probe = args(0, len);
        let (page_plan, count_plan) = (plan(&d.conn, &inject::delta_page_sql(30), &bind(&probe)), plan(&d.conn, &inject::delta_count_sql(), &bind(&probe)));
        assert!(page_plan.contains("memory_delta") && !page_plan.contains("TEMP B-TREE") && !page_plan.contains("SCAN m"), "statistics {refreshed}: {page_plan}");
        assert!(count_plan.contains("COVERING INDEX memory_delta") && !count_plan.contains("SCAN m"), "statistics {refreshed}: {count_plan}");
        for (from, upto, n) in [(0, len, 30), (1, 2, 1), (0, cps, 100), (cps - 1, len, 3), (len - 2, len, 5), (3, 3, 10), (0, i64::MAX, 7), (0, i64::MAX, 1000)] {
            let a = args(from, upto);
            let a = bind(&a);
            let want = ids(&format!("SELECT m.id FROM memory m NOT INDEXED WHERE {scan} ORDER BY m.seq LIMIT {n}"), &a);
            let want_total: i64 = d.conn.query_row(&format!("SELECT count(*) FROM memory m NOT INDEXED WHERE {scan}"), a.as_slice(), |r| r.get(0)).unwrap();
            let got = ids(&inject::delta_page_sql(n), &a);
            let got_total: Option<i64> = d.conn.query_row(&inject::delta_count_sql(), a.as_slice(), |r| r.get(0)).unwrap();
            assert_eq!((&got, got_total.unwrap_or(0)), (&want, want_total), "statistics {refreshed}, range ({from}, {upto}], limit {n}");
            for id in &got {
                let kind: String = d.conn.query_row("SELECT kind FROM memory WHERE id = ?1", [id], |r| r.get(0)).unwrap();
                assert_eq!(kind, "decision", "a checkpoint reached the page");
            }
            compared += 1;
        }
    }
    assert_eq!(compared, 2 * 8);
}

/// U135: the delta total is one statement counting decisions. Every filter of the page applies to it (a legacy checkpoint, an expired row, another
/// project's and the reader's own session never count), and a long backlog costs its index entries, not the rows built from them.
#[test]
fn the_delta_count_is_the_decision_count_and_stays_a_covering_scan() {
    let d = db();
    let put = |seq: i64, kind: &str, wt: Option<&str>, host: &str, expires: i64| {
        d.conn
            .execute(
                "INSERT INTO memory(seq,project_id,worktree_id,kind,topic_key,title,body,norm_text,fts_text,trust,revision,chain_created_ms,host,session_id,occurred_ms,verified_ms,created_ms,expires_ms)
                 VALUES (?1,'p',?2,?3,?4,'t','b','','','agent',1,?5,?6,'other',?5,?5,?5,?7)",
                params![seq, wt, kind, (kind == "decision").then(|| format!("d{seq}")), T0, host, expires],
            )
            .unwrap();
        d.conn.last_insert_rowid()
    };
    let _dec = put(1, "decision", None, "claude", FAR);
    let _legacy = put(2, "checkpoint", Some("w"), "claude", FAR);
    let _stale = put(3, "decision", None, "claude", T0);
    let _foreign_cp = put(4, "checkpoint", Some("other"), "claude", FAR);
    let own = put(5, "decision", None, "codex", FAR); // the reader's own session is excluded from the delta
    d.conn.execute("UPDATE memory SET session_id = 's' WHERE id = ?1", [own]).unwrap();
    let args = |from: i64, upto: i64| -> Vec<Box<dyn rusqlite::ToSql>> { vec![Box::new(T0 + 1), Box::new("p"), Box::new(from), Box::new("codex"), Box::new("s"), Box::new(upto)] };
    for refreshed in [false, true] {
        if refreshed {
            membaton::db::refresh_stats(&d.conn).unwrap();
        }
        // (from, upto, decisions)
        for (from, upto, want) in [(2, 2, 0), (0, 1, 1), (1, 2, 0), (0, 2, 1), (0, 5, 1), (1, 5, 0), (0, 0, 0)] {
            let a = args(from, upto);
            let a = bind(&a);
            let total: Option<i64> = d.conn.query_row(&inject::delta_count_sql(), a.as_slice(), |r| r.get(0)).unwrap();
            let listed = d.conn.prepare(&inject::delta_page_sql(50)).unwrap().query_map(a.as_slice(), |r| r.get::<_, i64>(0)).unwrap().count() as i64;
            assert_eq!((total.unwrap_or(0), listed), (want, want), "statistics {refreshed}, range ({from}, {upto}]");
        }
    }
    // a long backlog: the count walks the covering index entries (about a step per entry), never the rows
    let n = 3000;
    d.conn
        .execute(
            "WITH RECURSIVE v(i) AS (VALUES(6) UNION ALL SELECT i+1 FROM v WHERE i < ?1)
             INSERT INTO memory(seq,project_id,kind,topic_key,title,body,norm_text,fts_text,trust,revision,chain_created_ms,host,session_id,occurred_ms,verified_ms,created_ms,expires_ms)
             SELECT i,'p','decision','d'||i,'t','b','','','agent',1,?2,'claude','other',?2,?2,?2,?3 FROM v",
            params![n + 5, T0, FAR],
        )
        .unwrap();
    for refreshed in [false, true] {
        if refreshed {
            membaton::db::refresh_stats(&d.conn).unwrap();
        }
        let a = args(0, n + 5);
        let a = bind(&a);
        let steps = Steps::on(&d.conn);
        let total: i64 = d.conn.query_row(&inject::delta_count_sql(), a.as_slice(), |r| r.get(0)).unwrap();
        let used = steps.read();
        eprintln!("U135 count steps {used} (units of 100) for {total} targets, statistics {refreshed}");
        assert_eq!(total, n + 1); // the decision of seq 1 and 6..=3005
        assert!(used <= 250, "statistics {refreshed}: the delta count took {used} units");
    }
}

// ---- 0061: the work that counts for a new session ----

/// The choice stops where it is settled: turns, waiting ones too, and edits from before the last hours cost it nothing, though a work that nobody
/// touched since stays live, and so does the work of another worktree, however new, also beside many ended works, where the statistics would have
/// SQLite read by time first.
#[test]
fn the_choice_of_a_work_does_the_same_steps_beside_any_number_of_older_turns_and_edits() {
    let measure = |older: usize| {
        let d = db();
        let at = |minutes: usize| T0 - minutes as i64 * 60_000;
        let tx = d.conn.unchecked_transaction().unwrap();
        for id in 1..=4 {
            tx.execute(
                "INSERT INTO handoff(id, worktree_id, project_id, goal, goal_ms, revision, base_rev, updated_ms, expires_ms, host) VALUES (?1, 'w', 'p', 'goal ' || ?1, 1, ?1, ?1, 1, ?2, 'codex')",
                params![id, FAR],
            )
            .unwrap();
        }
        tx.execute("UPDATE handoff SET ended_ms=1, ended_by='user' WHERE id=4", []).unwrap();
        tx.execute(
            "INSERT OR IGNORE INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex', 's', 'w', 'p', 'c', 1, 1, 0, 1)",
            [],
        )
        .unwrap();
        let mut n = 0;
        let mut turn = |work: i64, minutes: usize| {
            n += 1;
            tx.execute("INSERT INTO work_turn(work_id, host, session_id, turn, came_ms, closed_ms) VALUES (?1, 'codex', 's', ?2, ?3, ?3)", params![work, n, at(minutes)]).unwrap();
        };
        for i in 0..older {
            tx.execute("INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, at_ms) VALUES (1, ?1, 'agent', 'codex', 's', ?2)", params![i as i64 + 10, at(500 + older - i)]).unwrap();
        }
        tx.execute(
            "INSERT INTO handoff(id, worktree_id, project_id, goal, goal_ms, revision, base_rev, updated_ms, expires_ms, host) VALUES (5, 'elsewhere', 'p', 'goal 5', 1, 5, 5, 1, ?1, 'codex')",
            [FAR],
        )
        .unwrap();
        tx.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 1200)
             INSERT INTO handoff(id, worktree_id, project_id, goal, goal_ms, revision, base_rev, updated_ms, expires_ms, host, ended_ms, ended_by) SELECT i, 'w', 'p', 'goal ' || i, 1, i, i, 1, ?1, 'codex', 1, 'user' FROM n",
            [FAR],
        )
        .unwrap();
        for i in 0..older {
            let i = i as i64;
            tx.execute("INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, at_ms) VALUES (5, ?1, 'agent', 'codex', 's', ?2)", params![i + 100_000, at(300) + i * 100]).unwrap();
            let waiting = |turn: i64, when: i64, worktree: &str, work: i64| {
                tx.execute(
                    "INSERT INTO turn(host, session_id, turn, captured_ms, closed_ms, worktree_id, work_id) VALUES ('codex', 's', ?1, ?2, ?2, ?3, ?4)",
                    params![turn, when, worktree, work],
                )
                .unwrap()
            };
            waiting(i + 1, at(500 + older - i as usize), "w", [1, 4][i as usize % 2]);
            waiting(i + 200_001, at(300) + i * 100, "elsewhere", 5);
            tx.execute("INSERT INTO work_turn(work_id, host, session_id, turn, came_ms, closed_ms) VALUES (5, 'codex', 's', ?1, ?2, ?2)", params![i + 400_001, at(300) + i * 100]).unwrap();
        }
        turn(1, 500 + older);
        (0..older).for_each(|i| turn(4, 499 + older - i));
        (0..200).for_each(|i| turn(2, 499 - i));
        (0..299).for_each(|i| turn(3, 299 - i));
        tx.commit().unwrap();
        membaton::db::refresh_stats(&d.conn).unwrap();
        assert_eq!(handoff::counting_work(&d.conn, "p", "w", T0).unwrap(), Some(3), "{older}");
        let k = Steps::every(&d.conn, 1);
        handoff::counting_work(&d.conn, "p", "w", T0).unwrap();
        k.read()
    };
    let (few, many) = (measure(100), measure(20_000));
    println!("steps of the choice: {few} beside 100 older turns and edits, {many} beside 20000");
    assert!(few > 0 && few == many, "{few}, {many}");
}

// ---- 0059: the list of titles at a start ----

#[test]
fn the_two_reads_of_the_list_of_titles_take_their_index_and_do_the_same_steps_beside_any_number_of_decisions() {
    let measure = |decisions: usize| {
        let d = db();
        let tx = d.conn.unchecked_transaction().unwrap();
        // the ids of the newest 40 of the two listed kinds
        let mut want = Vec::new();
        for i in 0..60 {
            let id = insert_item(&tx, "p", ["fact", "lesson", "reference"][i % 3], &format!("item {i}"), FAR);
            if i % 3 < 2 {
                want.insert(0, id);
            }
            insert_item(&tx, "q", "fact", &format!("elsewhere {i}"), FAR);
        }
        for i in 0..decisions {
            insert_decision(&tx, "p", policy::next_seq(&tx).unwrap(), &format!("topic-{i}"), &format!("decision {i}"), "body", FAR);
        }
        tx.commit().unwrap();
        membaton::db::refresh_stats(&d.conn).unwrap();
        for sql in [policy::TITLES_SQL, policy::TITLES_LIVE_SQL] {
            let p = plan(&d.conn, sql, &[&"p", &T0]);
            assert!(p.contains("memory_titles") && !p.contains("TEMP B-TREE") && !p.contains("SCAN"), "{p}");
        }
        let run = |sql: &str| {
            let mut st = d.conn.prepare(sql).unwrap();
            let k = Steps::every(&d.conn, 1);
            let n = st.query_map(params!["p", T0], |r| r.get::<_, i64>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>();
            (k.read(), n)
        };
        let (listed, live) = (run(policy::TITLES_SQL), run(policy::TITLES_LIVE_SQL));
        assert_eq!((want.len(), listed.1, live.1), (40, want, vec![60]));
        (listed.0, live.0)
    };
    let (few, many) = (measure(100), measure(10_000));
    println!("titles steps (list, count): {few:?} beside 100 decisions, {many:?} beside 10000");
    assert!(few.0 > 0 && few.1 > 0);
    assert_eq!(few, many);
}
