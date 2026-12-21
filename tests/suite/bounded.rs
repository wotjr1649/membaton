//! 0018 P5: bounded reads, finite branch-protecting eviction, storage defaults and the paged list (spec section 6).
//! The first six tests were written before the implementation and failed on the previous code (artifacts/0018/p5-red.log);
//! the rest was added with it.
use crate::common;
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
        assert!(text.contains("decision ") && !text.contains("mine"), "the start block carries decisions and no checkpoint");
        k.read()
    };
    let (small, large) = (measure(300), measure(3000));
    println!("session start steps: {small} at 300 rows, {large} at 3000 rows");
    assert!(large < small * 2, "work grew from {small} to {large} for ten times the rows");
}

/// Protects the checkpoint `head` as the head of a new open task (the two-way link and the protected expiry).
fn protect(c: &Connection, head: i64) -> i64 {
    c.execute("INSERT INTO task(created_ms, head_id, head_expires_ms) VALUES (?1, ?2, ?3)", params![T0, head, FAR]).unwrap();
    let task = c.last_insert_rowid();
    c.execute("UPDATE memory SET task_id = ?2, expires_ms = ?3 WHERE id = ?1", params![head, task, policy::HELD_EXPIRES]).unwrap();
    task
}

/// A worktree whose few open tasks are its oldest rows beneath `ordinary` newer active checkpoints, beside `foreign` protected tasks of
/// other worktrees and of another project, and expired and not-yet-live rows of its own. Returns the open task numbers, oldest first.
fn buried(ordinary: usize, foreign: usize) -> (Db, Vec<i64>) {
    let d = db();
    let tx = d.conn.unchecked_transaction().unwrap();
    let mine: Vec<i64> = (0..3).map(|i| protect(&tx, put_cp(&tx, "p", "w", "old", Some("main"), &format!("buried {i}"), FAR))).collect();
    for i in 0..foreign {
        protect(&tx, put_cp(&tx, "p", &format!("other{}", i % 7), "o", Some("main"), &format!("foreign {i}"), FAR));
    }
    protect(&tx, put_cp(&tx, "q", "w", "o", Some("main"), "another project", FAR));
    for i in 0..ordinary {
        // a few already expired (within grace), the rest live
        put_cp(&tx, "p", "w", "new", Some(if i % 2 == 0 { "main" } else { "dev" }), &format!("ordinary {i}"), if i % 50 == 7 { T0 - 1 } else { FAR });
    }
    tx.commit().unwrap();
    (d, mine)
}

/// The three reads of the start and an analysis, each as (steps, the answer), over the worktree: the open index, the open count, the newest eight
/// live checkpoints of both classes and the handoff head.
fn mixed_reads(d: &Db, ses: &scope::Session) -> [(u64, String); 4] {
    let c = &d.conn;
    let count = |f: &dyn Fn() -> String| {
        let k = Steps::on(c);
        let a = f();
        (k.read(), a)
    };
    [
        count(&|| format!("{:?}", membaton::taskctl::index(c, ses, 3).unwrap())),
        count(&|| format!("{:?}", membaton::taskctl::open_count(c, ses, None).unwrap())),
        count(&|| {
            let rows = policy::newest_live_in_worktree(c, "p", T0, "m.kind = 'checkpoint' AND m.worktree_id = ?3", &[&"w"], 8).unwrap();
            format!("{:?}", rows.iter().map(|r| r.id).collect::<Vec<_>>())
        }),
        count(&|| {
            let mut st = c.prepare(policy::HANDOFFS_IN).unwrap();
            let rows: Vec<i64> = st
                .query_map(rusqlite::named_params! {":now": T0, ":before": 3 * D, ":grace": 7 * D, ":project": "p", ":worktree": "w"}, |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            format!("{rows:?}")
        }),
    ]
}

#[test]
fn few_buried_protected_tasks_beneath_many_ordinary_heads_cost_the_same_with_and_without_statistics() {
    for stats in [false, true] {
        let measure = |n: usize, foreign: usize| {
            let (d, mine) = buried(n, foreign);
            if stats {
                membaton::db::refresh_stats(&d.conn).unwrap();
            }
            let ses = session(&d.conn, "me", "w");
            // an independent answer: the table scanned without any index
            let reference = |sql: &str| -> Vec<i64> { d.conn.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect() };
            let live = "project_id = 'p' AND worktree_id = 'w' AND kind = 'checkpoint' AND state = 'active' AND expires_ms > 0";
            let newest = reference(&format!("SELECT id FROM memory NOT INDEXED WHERE {live} ORDER BY seq DESC LIMIT 8"));
            let tasks: Vec<String> = mine.iter().rev().map(|t| format!("- T{t} buried {}", mine.iter().position(|m| m == t).unwrap())).collect();
            let reads = mixed_reads(&d, &ses);
            // the work of the handoff selection's candidate pass alone (every active row of the worktree is looked at, as the selection always
            // did), measured apart from the production query: the heads it then looks up add a bounded amount to it
            let cand = {
                let k = Steps::on(&d.conn);
                d.conn
                    .query_row(
                        "SELECT count(*) FROM (SELECT DISTINCT m.project_id, m.worktree_id FROM memory m INDEXED BY memory_ckpt_worktree
                           WHERE m.project_id = 'p' AND m.worktree_id = 'w' AND m.kind = 'checkpoint' AND m.state = 'active'
                             AND m.expires_ms <= ?1 + ?2 AND m.expires_ms + ?3 > ?1)",
                        params![T0, 3 * D, 7 * D],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap();
                k.read()
            };
            assert!(reads[3].0 <= cand + 8, "stats {stats}, {n} rows: the handoff selection took {} steps, its candidate pass alone {cand}", reads[3].0);
            assert_eq!(reads[0].1, format!("({tasks:?}, 3)"), "stats {stats}, {n} rows: the three open tasks and their count");
            assert_eq!(reads[1].1, "3", "stats {stats}");
            assert_eq!(reads[2].1, format!("{newest:?}"), "stats {stats}: the newest eight of both classes");
            reads.map(|r| r.0)
        };
        let (small, large) = (measure(300, 300), measure(3000, 3000));
        println!("stats {stats}: start index, count, newest eight, handoff steps {small:?} at 300 rows, {large:?} at 3000 rows");
        // U130: the handoff selection is given the session's own pair and looks up its heads directly, so with the three reads of the start
        // and an analysis it does not grow with the ordinary rows (it never costs more than the old candidate pass measured apart above)
        for (what, (s, l)) in ["index", "count", "newest eight", "handoff"].iter().zip(small.iter().zip(large.iter())) {
            assert!(*l < (*s).max(8) * 2, "stats {stats}: {what} work grew from {s} to {l} for ten times the ordinary rows");
        }
    }
}

#[test]
fn the_newest_live_heads_of_both_classes_keep_their_order_expiry_and_grace_precedence() {
    // a worktree with protected and ordinary heads interleaved by seq: the merged newest-first list equals the one list, and a live head of
    // either class hides an older one in grace, in both orders
    for protected_newer in [false, true] {
        let d = db();
        let c = &d.conn;
        let rows: Vec<i64> = (0..12)
            .map(|i| {
                let id = put_cp(c, "p", "w", "s", Some("main"), &format!("h{i}"), FAR);
                if (i % 3 == 0) == protected_newer { protect(c, id); }
                id
            })
            .collect();
        let want: Vec<i64> = rows.iter().rev().take(8).copied().collect();
        let got: Vec<i64> = policy::newest_live_in_worktree(c, "p", T0, "m.kind = 'checkpoint' AND m.worktree_id = ?3", &[&"w"], 8).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(got, want, "protected_newer {protected_newer}");
        let handoff = |c: &Connection| -> Vec<i64> {
            let mut st = c.prepare(policy::HANDOFFS_IN).unwrap();
            st.query_map(rusqlite::named_params! {":now": T0 + 29 * D + D / 2, ":before": 3 * D, ":grace": 7 * D, ":project": "p", ":worktree": "w"}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        // the ordinary rows are about to expire (within :before), the protected ones never do: the newest live head decides whether one shows
        let newest_protected = rows.iter().rev().copied().find(|id| c.query_row("SELECT expires_ms = ?2 FROM memory WHERE id = ?1", params![id, policy::HELD_EXPIRES], |r| r.get(0)).unwrap());
        let newest_ordinary = rows.iter().rev().copied().find(|id| Some(*id) != newest_protected && c.query_row("SELECT expires_ms <> ?2 FROM memory WHERE id = ?1", params![id, policy::HELD_EXPIRES], |r| r.get(0)).unwrap());
        let head = rows.iter().rev().copied().next().unwrap();
        let shown = handoff(c);
        let head_is_protected = Some(head) == newest_protected;
        assert_eq!(shown.is_empty(), head_is_protected, "protected_newer {protected_newer}: a protected newest head hides the older expiring ones, an ordinary newest one shows");
        let _ = newest_ordinary;
    }
}

#[test]
fn the_handoff_head_equals_an_independent_scan_for_every_mix_of_four_heads_in_either_order() {
    // classes: protected, live and expiring soon, live far away, expired within grace, expired for good (still active until prune)
    let expires = [policy::HELD_EXPIRES, T0 + D, T0 + 30 * D, T0 - D, T0 - 20 * D];
    let (before, grace) = (3 * D, 7 * D);
    let mut mixes = 0;
    for code in 0..expires.len().pow(4) {
        let d = db();
        let c = &d.conn;
        let classes: Vec<usize> = (0..4).map(|i| code / expires.len().pow(i as u32) % expires.len()).collect();
        for (i, class) in classes.iter().enumerate() {
            let id = put_cp(c, "p", "w", "s", Some("main"), &format!("h{i}"), if *class == 0 { FAR } else { expires[*class] });
            if *class == 0 {
                protect(c, id);
            }
            // a foreign scope that must never matter
            put_cp(c, "p", "elsewhere", "s", Some("main"), "foreign", T0 + D);
        }
        let seek = |sql: &str| -> Option<i64> { c.query_row(sql, [], |r| r.get(0)).ok() };
        let scope = "project_id = 'p' AND worktree_id = 'w' AND kind = 'checkpoint' AND state = 'active'";
        let live = seek(&format!("SELECT seq FROM memory NOT INDEXED WHERE {scope} AND expires_ms > {T0} ORDER BY seq DESC LIMIT 1"));
        let grace_head = seek(&format!("SELECT seq FROM memory NOT INDEXED WHERE {scope} AND expires_ms <= {T0} AND expires_ms + {grace} > {T0} ORDER BY seq DESC LIMIT 1"));
        let want: Vec<i64> = live
            .or(grace_head)
            .and_then(|s| c.query_row(&format!("SELECT id FROM memory WHERE seq = {s} AND expires_ms <= {T0} + {before}"), [], |r| r.get(0)).ok())
            .into_iter()
            .collect();
        for refreshed in [false, true] {
            if refreshed {
                membaton::db::refresh_stats(c).unwrap();
            }
            let mut st = c.prepare(policy::HANDOFFS_IN).unwrap();
            let got: Vec<i64> = st
                .query_map(rusqlite::named_params! {":now": T0, ":before": before, ":grace": grace, ":project": "p", ":worktree": "w"}, |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(got, want, "classes {classes:?}, statistics {refreshed}");
        }
        mixes += 1;
    }
    assert_eq!(mixes, 625);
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
                assert_eq!(new, old, "seed {seed} branch {branch} limits {decisions}/{others}");
                if cfg!(debug_assertions) {
                    // the start builds at most the decision limit: no checkpoint row, and the task index builds none
                    assert!(built <= u64::from(decisions), "seed {seed}: {built} rows built");
                }
                assert!(a.as_ref().is_none_or(|a| a.checkpoint.is_none() && a.index.is_empty()), "the skewed project holds no open task and the start no body");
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
fn a_backlog_beyond_the_limit_is_served_in_order_counted_and_shows_the_selected_head_whole_only_when_it_is_in_the_page() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let s = Settings::default(); // three items
    // nine decisions and, newest, the head of the task this session selected
    let ids: Vec<i64> = (0..10)
        .map(|i| match i {
            9 => {
                let head = other_cp(&d.conn, "backlog head");
                select_head(&d.conn, "claude", "me", head);
                head
            }
            4 => put_dec(&d.conn, "mid", "agent", T0, FAR),
            _ => put_dec(&d.conn, &format!("b{i}"), "agent", T0, FAR),
        })
        .collect();
    let mut shown = Vec::new();
    for (round, more) in [7, 4, 1, 0].into_iter().enumerate() {
        let before = policy::rows_built();
        let a = prompt(&mut d.conn, &ses, &s, T0 + round as i64);
        if cfg!(debug_assertions) {
            assert!(policy::rows_built() - before <= 3 + 1, "round {round}: at most the page and the newest checkpoint were built");
        }
        let seq = a.seq.expect("a delta");
        assert_eq!(a.output.contains(&format!("{more} more at the next prompt")), more > 0, "round {round}: {}", a.output);
        // the full block (a head line and a Goal line) only for the selected head, once it is in the page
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
fn the_selected_head_is_whole_when_it_is_within_the_page_and_an_unselected_checkpoint_is_no_row() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    let _first = other_cp(&d.conn, "older one");
    let _dec = put_dec(&d.conn, "t", "agent", T0, FAR);
    let second = other_cp(&d.conn, "newer one");
    select_head(&d.conn, "claude", "me", second);
    let a = prompt(&mut d.conn, &ses, &Settings::default(), T0);
    assert!(a.output.contains("decision t") && a.output.contains("\nGoal: newer one"), "{}", a.output);
    assert!(!a.output.contains("older one") && !a.output.contains("[checkpoint ·"), "{}", a.output);
    assert!(!a.output.contains("more at the next prompt"));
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
        // the index holds the worktree's rows in two ordered groups: each is read newest first with no sort (the product merges the two)
        ("memory_ckpt_worktree", "(m.kind = 'checkpoint' AND m.worktree_id = ?3) AND (m.expires_ms = 253402300799999) = 1 ORDER BY m.occurred_ms DESC, m.seq DESC LIMIT 1", vec![&"w" as &dyn rusqlite::ToSql]),
        ("memory_ckpt_worktree", "(m.kind = 'checkpoint' AND m.worktree_id = ?3) AND (m.expires_ms = 253402300799999) = 0 ORDER BY m.occurred_ms DESC, m.seq DESC LIMIT 1", vec![&"w" as &dyn rusqlite::ToSql]),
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
    // the prompt delta (U133): the production page reads the decisions in seq order and the selected head by its key, and the production
    // count of a long range reads index entries only
    let (zero, top, head) = (0i64, i64::MAX, Some(1i64));
    let args: Vec<&dyn rusqlite::ToSql> = vec![&T0, &"p", &zero, &"codex", &"s", &head, &top, &"w"];
    let page = plan(&d.conn, &inject::delta_page_sql(30), &args);
    assert!(page.contains("memory_delta") && page.contains("INTEGER PRIMARY KEY") && !page.contains("TEMP B-TREE") && !page.contains("SCAN m"), "{page}");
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
    // the earlier steps each made a pass of their own (the due rows, the tasks, the marks, the deletion): well over twice one pass
    assert!(grow < 2 * one_pass, "the prune's growth with the rows that stay is below two passes of the rule's scan");
    // every step after the selection works on the bound list through a key
    let d = db();
    let plan = |sql: &str| -> String {
        let mut st = d.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let args = vec!["[1]"; st.parameter_count()];
        st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(" | ")
    };
    for (sql, index) in [
        ("DELETE FROM task WHERE head_id IN (SELECT value FROM json_each(?1))", "task_head"),
        ("DELETE FROM memory WHERE id IN (SELECT value FROM json_each(?1))", "INTEGER PRIMARY KEY"),
        ("SELECT DISTINCT memory_id FROM memory_source WHERE source_id IN (SELECT value FROM json_each(?1))", "memory_source_by_source"),
        ("DELETE FROM meta WHERE k IN (SELECT 'seg_' || value FROM json_each(?1))", "meta"),
    ] {
        let p = plan(sql);
        assert!(p.contains(index) && !p.contains("SCAN memory") && !p.contains("SCAN task") && !p.contains("SCAN memory_source"), "{sql}: {p}");
    }
    let p = plan("SELECT m.id FROM memory m INDEXED BY memory_live WHERE m.expires_ms + 1 <= 2 ORDER BY m.seq");
    assert!(p.contains("memory_live"), "{p}");
}

/// U130: the scoped handoff head is the global doctor selection restricted to the one pair, for every mix of two worktrees' heads, at every
/// time boundary, with and without statistics, and for a pair with no row, another project's pair and a pair nobody holds.
#[test]
fn the_scoped_handoff_head_is_the_global_selection_of_its_pair_at_every_boundary() {
    let expires = [policy::HELD_EXPIRES, T0 + D, T0 + 30 * D, T0 - D, T0 - 20 * D];
    let (before, grace) = (3 * D, 7 * D);
    let global = format!("SELECT id FROM ({}) WHERE project_id = :p AND worktree_id = :w ORDER BY id", policy::HANDOFFS);
    let (mut compared, mut nonempty) = (0, 0);
    for code in 0..expires.len().pow(3) {
        let d = db();
        let c = &d.conn;
        let class = |i: usize| code / expires.len().pow(i as u32) % expires.len();
        for (i, (project, wt)) in [("p", "w"), ("p", "v"), ("q", "w")].iter().enumerate() {
            for j in 0..2 {
                let id = put_cp(c, project, wt, "s", Some("main"), &format!("h{i}{j}"), if class(i) == 0 { FAR } else { expires[class(i)] });
                if class(i) == 0 {
                    protect(c, id);
                }
            }
        }
        let mut times = vec![T0];
        for e in expires.iter().filter(|e| **e != policy::HELD_EXPIRES) {
            for edge in [*e, *e - before, *e + grace] {
                times.extend([edge - 1, edge, edge + 1]);
            }
        }
        for refreshed in [false, true] {
            if refreshed {
                membaton::db::refresh_stats(c).unwrap();
            }
            // prepared once per statistics state: the plan is chosen when a statement is prepared, and the loop only binds
            let (mut global_st, mut scoped_st) = (c.prepare(&global).unwrap(), c.prepare(policy::HANDOFFS_IN).unwrap());
            for now in &times {
                for (p, w) in [("p", "w"), ("p", "v"), ("q", "w"), ("q", "v"), ("p", "nobody"), ("nobody", "w")] {
                    let ids = |st: &mut rusqlite::Statement, args: &[(&str, &dyn rusqlite::ToSql)]| -> Vec<i64> {
                        st.query_map(args, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
                    };
                    let want = ids(&mut global_st, &[(":now", now), (":before", &before), (":grace", &grace), (":p", &p), (":w", &w)]);
                    let got = ids(&mut scoped_st, &[(":now", now), (":before", &before), (":grace", &grace), (":project", &p), (":worktree", &w)]);
                    assert_eq!(got, want, "classes {} {} {}, now {now}, pair ({p}, {w}), statistics {refreshed}", class(0), class(1), class(2));
                    compared += 1;
                    nonempty += usize::from(!want.is_empty());
                }
            }
        }
    }
    assert!(compared == 125 * 2 * 37 * 6 && nonempty > 5_000, "{compared} comparisons, {nonempty} with a head");
}

/// U130: a worktree whose every active checkpoint is past its grace has no head. That read has to look at the rows the removed candidate
/// pass used to look at (the approved cost of reading the pair directly); it stays an index range read of that one worktree, never
/// another worktree's or project's rows, and its answer stays empty.
#[test]
fn an_all_past_worktree_has_no_head_and_costs_one_index_range_read_of_its_own_rows() {
    for stats in [false, true] {
        let measure = |n: usize, foreign: usize| -> u64 {
            let d = db();
            let tx = d.conn.unchecked_transaction().unwrap();
            for i in 0..n {
                put_cp(&tx, "p", "w", "old", Some("main"), &format!("past {i}"), T0 - 8 * D - i as i64);
            }
            for i in 0..foreign {
                put_cp(&tx, "p", &format!("other{}", i % 9), "o", Some("main"), &format!("foreign {i}"), T0 + D);
            }
            tx.commit().unwrap();
            if stats {
                membaton::db::refresh_stats(&d.conn).unwrap();
            }
            let k = Steps::on(&d.conn);
            let mut st = d.conn.prepare(policy::HANDOFFS_IN).unwrap();
            let rows: Vec<i64> = st
                .query_map(rusqlite::named_params! {":now": T0, ":before": 3 * D, ":grace": 7 * D, ":project": "p", ":worktree": "w"}, |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert!(rows.is_empty(), "stats {stats}: nothing in grace");
            k.read()
        };
        let (small, large, noisy) = (measure(300, 0), measure(3000, 0), measure(3000, 3000));
        println!("stats {stats}: all-past handoff steps {small} at 300 rows, {large} at 3000 rows, {noisy} at 3000 beside 3000 foreign rows");
        assert!(noisy <= large + 8, "stats {stats}: other worktrees' rows are never read ({large} -> {noisy})");
    }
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
/// hosts, sessions (a null one too), states, expiry, projects and worktrees; heads that are in the worktree, in another one, a decision,
/// missing or none; both bounds; with and without statistics. The head is merged only when it is a checkpoint of the session's worktree.
#[test]
fn the_production_delta_statements_equal_an_independent_scan_and_merge_only_the_exact_head() {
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
    let mine = format!("{:032}", 1);
    let args = |from: i64, upto: i64, head: Option<i64>| -> Vec<Box<dyn rusqlite::ToSql>> {
        vec![Box::new(T0 + 1), Box::new(PAD), Box::new(from), Box::new("codex"), Box::new("same"), Box::new(head), Box::new(upto), Box::new(mine.clone())]
    };
    let scan = "m.state='active' AND m.expires_ms>?1 AND m.project_id=?2 AND m.seq>?3 AND m.seq<=?7 AND NOT (m.host=?4 AND m.session_id IS ?5)
        AND (m.kind='decision' OR (m.id=?6 AND m.kind='checkpoint' AND m.worktree_id=?8))";
    let mut compared = 0;
    for refreshed in [false, true] {
        if refreshed {
            membaton::db::refresh_stats(&d.conn).unwrap();
        }
        let ids = |sql: &str, a: &[&dyn rusqlite::ToSql]| -> Vec<i64> { d.conn.prepare(sql).unwrap().query_map(a, |r| r.get(0)).unwrap().map(Result::unwrap).collect() };
        let probe = args(0, len, Some(1));
        let (page_plan, count_plan) = (plan(&d.conn, &inject::delta_page_sql(30), &bind(&probe)), plan(&d.conn, &inject::delta_count_sql(), &bind(&probe)));
        assert!(page_plan.contains("memory_delta") && page_plan.contains("INTEGER PRIMARY KEY") && !page_plan.contains("TEMP B-TREE") && !page_plan.contains("SCAN m"), "statistics {refreshed}: {page_plan}");
        assert!(count_plan.contains("COVERING INDEX memory_delta") && count_plan.contains("INTEGER PRIMARY KEY") && !count_plan.contains("SCAN m"), "statistics {refreshed}: {count_plan}");
        for head in [None, Some(1), Some(2), Some(5), Some(41), Some(86), Some(97), Some(103), Some(107), Some(217), Some(cps), Some(cps + 1), Some(len), Some(999_999)] {
            for (from, upto, n) in [(0, len, 30), (1, 2, 1), (0, cps, 100), (cps - 1, len, 3), (len - 2, len, 5), (3, 3, 10), (0, i64::MAX, 7)] {
                let a = args(from, upto, head);
                let a = bind(&a);
                let want = ids(&format!("SELECT m.id FROM memory m NOT INDEXED WHERE {scan} ORDER BY m.seq LIMIT {n}"), &a);
                let want_total: i64 = d.conn.query_row(&format!("SELECT count(*) FROM memory m NOT INDEXED WHERE {scan}"), a.as_slice(), |r| r.get(0)).unwrap();
                let got = ids(&inject::delta_page_sql(n), &a);
                let got_total: i64 = d.conn.query_row(&inject::delta_count_sql(), a.as_slice(), |r| r.get(0)).unwrap();
                assert_eq!((&got, got_total), (&want, want_total), "statistics {refreshed}, head {head:?}, range ({from}, {upto}], limit {n}");
                // the head is a delta row only as a checkpoint of the session's worktree (the scan above encodes the rest)
                if let Some(h) = head.filter(|h| got.contains(h)) {
                    let (kind, wt): (String, Option<String>) = d.conn.query_row("SELECT kind, worktree_id FROM memory WHERE id = ?1", [h], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
                    assert!(kind == "decision" || wt.as_deref() == Some(mine.as_str()), "head {h} of {kind} in {wt:?} reached the page");
                }
                compared += 1;
            }
        }
    }
    assert_eq!(compared, 2 * 14 * 7);
}

/// U133: a selected head of another worktree or of a closed task is never a delta row (the head is validated before the merge).
#[test]
fn a_selected_head_of_another_worktree_or_a_closed_task_is_never_a_delta_row() {
    let mut d = db();
    let ses = session(&d.conn, "me", "w");
    d.conn.execute("UPDATE session SET start_served = 1 WHERE session_id = 'me'", []).unwrap();
    let dec = put_dec(&d.conn, "d", "agent", T0, FAR);
    let foreign = put_cp(&d.conn, "p", "elsewhere", "other", Some("main"), "foreign head", FAR);
    select_head(&d.conn, "claude", "me", foreign);
    let a = prompt(&mut d.conn, &ses, &Settings::default(), T0);
    assert!(a.output.contains("decision d") && !a.output.contains("foreign head"), "{}", a.output);
    inject::ack(&d.conn, Host::Claude, "me", a.seq.unwrap()).unwrap();
    let own = put_cp(&d.conn, "p", "w", "other", Some("main"), "own head", FAR);
    let task = select_head(&d.conn, "claude", "me", own);
    d.conn.execute("UPDATE task SET closed_ms = 1 WHERE id = ?1", [task]).unwrap();
    let a = prompt(&mut d.conn, &ses, &Settings::default(), T0 + 1);
    assert!(a.seq.is_none() && !a.output.contains("own head"), "{}", a.output);
    let _ = dec;
}

/// U135: the delta total is one statement adding a decision count and a head count (each empty branch is zero; one of each is two).
/// Every filter of the page applies to both, and a long backlog costs its index entries, not the rows built from them.
#[test]
fn the_delta_count_adds_the_decision_count_and_the_head_count_and_stays_a_covering_scan() {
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
    let (dec, head) = (put(1, "decision", None, "claude", FAR), put(2, "checkpoint", Some("w"), "claude", FAR));
    let (stale, foreign) = (put(3, "checkpoint", Some("w"), "claude", T0), put(4, "checkpoint", Some("other"), "claude", FAR));
    let own = put(5, "checkpoint", Some("w"), "codex", FAR); // the reader's own session is excluded from the delta
    d.conn.execute("UPDATE memory SET session_id = 's' WHERE id = ?1", [own]).unwrap();
    let args = |from: i64, upto: i64, head: Option<i64>| -> Vec<Box<dyn rusqlite::ToSql>> {
        vec![Box::new(T0 + 1), Box::new("p"), Box::new(from), Box::new("codex"), Box::new("s"), Box::new(head), Box::new(upto), Box::new("w")]
    };
    for refreshed in [false, true] {
        if refreshed {
            membaton::db::refresh_stats(&d.conn).unwrap();
        }
        // (from, upto, head, decisions + head)
        for (from, upto, h, want) in [
            (2, 2, Some(head), 0),        // 0 + 0: an empty range
            (0, 1, Some(head), 1),        // 1 + 0: the head is above the range
            (1, 2, Some(head), 1),        // 0 + 1
            (0, 2, Some(head), 2),        // 1 + 1 is two, not one
            (0, 2, None, 1),              // no selection
            (0, 2, Some(dec), 1),         // a decision id as head is no checkpoint branch row
            (0, 5, Some(stale), 1),       // expired
            (0, 5, Some(foreign), 1),     // another worktree
            (0, 5, Some(own), 1),         // the reader's own session
            (0, 5, Some(999), 1),         // missing
        ] {
            let a = args(from, upto, h);
            let a = bind(&a);
            let total: i64 = d.conn.query_row(&inject::delta_count_sql(), a.as_slice(), |r| r.get(0)).unwrap();
            let listed = d.conn.prepare(&inject::delta_page_sql(50)).unwrap().query_map(a.as_slice(), |r| r.get::<_, i64>(0)).unwrap().count() as i64;
            assert_eq!((total, listed), (want, want), "statistics {refreshed}, range ({from}, {upto}], head {h:?}");
        }
    }
    // a long backlog: the count walks the covering index entries (about a step per entry), never the rows or the head more than once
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
        let a = args(0, n + 5, Some(head));
        let a = bind(&a);
        let steps = Steps::on(&d.conn);
        let total: i64 = d.conn.query_row(&inject::delta_count_sql(), a.as_slice(), |r| r.get(0)).unwrap();
        let used = steps.read();
        eprintln!("U135 count steps {used} (units of 100) for {total} targets, statistics {refreshed}");
        assert_eq!(total, n + 2); // the decisions of seqs 1 and 6..=3005 and the head once
        // one count per branch cost about 7 steps an entry; counting the rows of the union cost about 11 (330 units here)
        assert!(used <= 250, "statistics {refreshed}: the delta count took {used} units");
    }
}
