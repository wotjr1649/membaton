//! 0017 P2: settings, ordinary decision priority, memory_get of live and expired ordinary decisions, doctor visibility.
//! The first four tests were written before any product edit and failed on the released schema 7 code
//! (artifacts/0017/p2-red.log); they compile against the unchanged product.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::*;
use common::*;
use membaton::inject::{self, StartCtx};
use membaton::policy;
use membaton::scope::{self, Host};
use membaton::settings::{self, Settings};
use rusqlite::{Connection, params};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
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

fn dec(c: &Connection, topic: &str, trust: &str, verified: i64, expires: i64) -> i64 {
    let id = insert_decision(c, "p", policy::next_seq(c).unwrap(), topic, &format!("title {topic}"), "body", expires);
    c.execute("UPDATE memory SET trust=?2, verified_ms=?3 WHERE id=?1", params![id, trust, verified]).unwrap();
    id
}

fn load(body: &str) -> settings::Loaded {
    let d = TempDir::new("vis");
    std::fs::write(settings::settings_path(d.path()), body).unwrap();
    settings::load(d.path(), &|_| None)
}

/// Red 1 (settings): the audited standing keys are typed settings, so a wrong value is an error that stops prune and a
/// valid one is no unknown key.
#[test]
fn a_wrong_standing_cap_is_a_settings_error_and_a_valid_one_is_not_an_unknown_key() {
    let bad = load(r#"{"limits": {"standing_per_project": 0}}"#);
    assert!(bad.errors.iter().any(|e| e.starts_with("limits.standing_per_project")), "{:?} {:?}", bad.errors, bad.warnings);
    let good = load(r#"{"limits": {"standing_per_project": 12}, "retention": {"standing_grace": "30d", "backup": "10d"}}"#);
    assert!(good.warnings.is_empty() && good.errors.is_empty(), "{:?} {:?}", good.errors, good.warnings);
}

/// Red 2 (injection): with room for one decision, the agent decision that expires soonest is chosen before a newer one.
#[test]
fn a_labelled_ordinary_decision_comes_before_a_newer_unlabelled_one_in_its_trust_group() {
    let d = db();
    let (older, newer) = (dec(&d.conn, "soon", "agent", T0 - 5 * D, T0 + 5 * D), dec(&d.conn, "fresh", "agent", T0 - D, T0 + 80 * D));
    let _ = (older, newer);
    let ses = session(&d.conn, "me", "w");
    let s = Settings { session_start_decisions: 1, ..Settings::default() };
    let git = gs("main", Some('a'));
    let a = inject::assemble(&d.conn, &StartCtx { session: &ses, git: &git, settings: &s }, T0).unwrap().unwrap();
    assert_eq!(a.agent, ["- title soon [expiring]"]);
    assert_eq!(a.omitted, 1);
}

/// Red 3 (doctor): a decision that expired within the grace period is listed by id and date only.
#[test]
fn doctor_lists_an_ordinary_decision_that_expired_within_grace() {
    let d = db();
    let id = dec(&d.conn, "gone", "agent", T0 - 90 * D, T0 - D);
    let mut r = membaton::doctor::Report::default();
    membaton::doctor::decisions(&d.conn, T0, &Settings::default(), &mut r);
    let text = r.text();
    assert!(text.contains(&format!("{id} (expired ")) && !text.contains("title gone"), "{text}");
}

fn codex(env: &Env, sid: &str, r: &Path) {
    env.hook_ok("session-start", &hreq("codex", "session-start", sid, r));
}

/// Red 4 (memory_get): an ordinary decision that expired within the grace period is readable with its state.
#[test]
fn memory_get_reads_an_expired_ordinary_decision_until_its_grace_ends() {
    let env = Env::start();
    let (_t, r) = repo("vis-get");
    codex(&env, "g", &r);
    let d = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "old-rule", "title": "t", "body": "b"}), None, Some("g"));
    let now = policy::wall_ms();
    env.db().execute("UPDATE memory SET expires_ms=?2 WHERE id=?1", params![d["id"].as_i64().unwrap(), now - D]).unwrap();
    let g = env.call_ok(Era::Init, "memory_get", json!({"id": d["id"]}), None, Some("g"));
    assert_eq!((g["state"].as_str(), g["current_state"].as_str(), g["standing"].as_bool()), (Some("expired"), Some("active"), Some(false)), "{g}");
}

// ---- ordinary decision priority (spec 4) ----

struct Rng(u64);

impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

/// A simple independent reference: every live row of a trust group sorted by the rule of spec 4 in memory.
fn reference(c: &Connection, trust: &str, now: i64, s: &Settings, n: usize) -> Vec<i64> {
    let (soon, old) = (policy::ms(s.stale_promote_before_expiry), policy::ms(s.stale_reverify_after));
    let mut v: Vec<(i64, i64, i64, i64)> = c
        .prepare("SELECT id, seq, verified_ms, expires_ms FROM memory WHERE kind = 'decision' AND state = 'active' AND trust = ?1 AND expires_ms > ?2 AND project_id = 'p'")
        .unwrap()
        .query_map(params![trust, now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    v.sort_by_key(|&(_, seq, ver, exp)| {
        let labelled = exp - now <= soon || now - ver >= old;
        (u8::from(!labelled), if labelled { exp } else { 0 }, std::cmp::Reverse(ver), std::cmp::Reverse(seq))
    });
    v.into_iter().take(n).map(|x| x.0).collect()
}

fn ids(rows: &[policy::Row]) -> Vec<i64> {
    rows.iter().map(|r| r.id).collect()
}

/// Random projects with ties, both trusts, boundary values and rows that recall never shows.
fn random_decisions(seed: u64) -> Db {
    let d = db();
    let mut g = Rng(seed * 7919 + 3);
    let tx = d.conn.unchecked_transaction().unwrap();
    let edges = [T0 + 14 * D, T0 + 14 * D + 1, T0 + 14 * D - 1, T0, T0 + 1, T0 - D];
    for i in 0..(5 + g.next(120)) {
        let expires = if g.next(4) == 0 { edges[g.next(6) as usize] } else { T0 + g.next(40 * 24) as i64 * H };
        let verified = if g.next(4) == 0 { [T0 - 60 * D, T0 - 60 * D + 1, T0 - 60 * D - 1][g.next(3) as usize] } else { T0 - g.next(8) as i64 * 10 * D };
        let id = dec(&tx, &format!("t{i}"), if g.next(3) == 0 { "user" } else { "agent" }, verified, expires);
        match g.next(12) {
            0 => tx.execute("UPDATE memory SET state='superseded' WHERE id=?1", [id]).unwrap(),
            1 => tx.execute("UPDATE memory SET state='forgotten', forgotten_from='active' WHERE id=?1", [id]).unwrap(),
            _ => 0,
        };
    }
    tx.commit().unwrap();
    membaton::db::refresh_stats(&d.conn).unwrap();
    d
}

#[test]
fn ordinary_first_equals_a_simple_reference_on_random_projects_and_every_limit() {
    let custom = Settings { stale_promote_before_expiry: Duration::from_secs(3 * 86_400), stale_reverify_after: Duration::from_secs(10 * 86_400), ..Settings::default() };
    for seed in 0..40 {
        let d = random_decisions(seed);
        for s in [Settings::default(), custom.clone()] {
            for trust in ["user", "agent"] {
                for n in [0usize, 1, 2, 3, 15, 20, 64, 5000, u32::MAX as usize] {
                    let got = policy::ordinary_first(&d.conn, "p", trust, T0, &s, n).unwrap();
                    assert_eq!(ids(&got), reference(&d.conn, trust, T0, &s, n), "seed {seed} {trust} limit {n}");
                }
            }
        }
    }
}

#[test]
fn the_label_edges_the_order_of_ties_and_the_expired_rows_are_exact() {
    let d = db();
    let s = Settings::default();
    // labelled: expiring inclusive at 14 days, stale inclusive at 60 days; ties by expiry then newest verification then seq
    let soon_a = dec(&d.conn, "soon-a", "agent", T0 - D, T0 + 14 * D);
    let soon_b = dec(&d.conn, "soon-b", "agent", T0 - 2 * D, T0 + 14 * D); // same expiry, older verification
    let soon_c = dec(&d.conn, "soon-c", "agent", T0 - 2 * D, T0 + 14 * D); // same expiry and verification, newer seq
    let stale = dec(&d.conn, "stale", "agent", T0 - 60 * D, T0 + 30 * D);
    let early = dec(&d.conn, "early", "agent", T0 - D, T0 + D);
    let just_out_a = dec(&d.conn, "out-a", "agent", T0 - 59 * D - 23 * H, T0 + 80 * D); // 60 days minus one hour: not stale
    let just_out_b = dec(&d.conn, "out-b", "agent", T0, T0 + 14 * D + 1); // one millisecond past the window
    let gone = dec(&d.conn, "gone", "agent", T0, T0); // expired exactly now: never live
    let fresh = dec(&d.conn, "fresh", "agent", T0 - 3 * D, T0 + 90 * D);
    let got = ids(&policy::ordinary_first(&d.conn, "p", "agent", T0, &s, 100).unwrap());
    // labelled by earliest expiry, ties by newest verification then greatest seq; then the rest by newest verification
    assert_eq!(got, [early, soon_a, soon_c, soon_b, stale, just_out_b, fresh, just_out_a].to_vec(), "gone={gone}");
    // one millisecond either side of the stale edge
    d.conn.execute("UPDATE memory SET verified_ms = ?2 WHERE id = ?1", params![just_out_a, T0 - 60 * D]).unwrap();
    let got = ids(&policy::ordinary_first(&d.conn, "p", "agent", T0, &s, 100).unwrap());
    assert_eq!(&got[..6], &[early, soon_a, soon_c, soon_b, stale, just_out_a][..], "now labelled, sorted by its expiry of 80 days: {got:?}");
}

fn lines_of(a: &inject::Assembly) -> (Vec<String>, Vec<String>, usize) {
    (a.cli.clone(), a.agent.clone(), a.omitted)
}

#[test]
fn twenty_decisions_keep_labelled_first_in_each_trust_group_with_exact_omissions() {
    let d = db();
    for i in 0..20 {
        // the CLI group holds 8 (the two oldest are labelled), the agent group 12 (three labelled)
        let (trust, verified, expires) = if i < 8 { ("user", T0 - i * H, T0 + 85 * D) } else { ("agent", T0 - i * H, T0 + 85 * D) };
        let id = dec(&d.conn, &format!("t{i}"), trust, verified, expires);
        match i {
            6 => d.conn.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![id, T0 + 3 * D]).unwrap(),
            7 => d.conn.execute("UPDATE memory SET verified_ms = ?2 WHERE id = ?1", params![id, T0 - 70 * D]).unwrap(),
            17 => d.conn.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![id, T0 + 2 * D]).unwrap(),
            18 => d.conn.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![id, T0 + D]).unwrap(),
            19 => d.conn.execute("UPDATE memory SET verified_ms = ?2 WHERE id = ?1", params![id, T0 - 61 * D]).unwrap(),
            _ => 0,
        };
    }
    let ses = session(&d.conn, "me", "w");
    let git = gs("main", Some('a'));
    let at = |limit: u32| {
        let s = Settings { session_start_decisions: limit, ..Settings::default() };
        let a = inject::assemble(&d.conn, &StartCtx { session: &ses, git: &git, settings: &s }, T0).unwrap().unwrap();
        lines_of(&a)
    };
    // limit 10: the CLI group first (8 rows: the expiring one, the stale one, then the newest six), the agent group in what is left
    let (cli, agent, omitted) = at(10);
    assert_eq!(cli.len(), 8);
    assert_eq!((&cli[0][..], &cli[1][..], &cli[2][..]), ("- title t6 [expiring]", "- title t7 [reverify]", "- title t0"));
    assert_eq!(agent, ["- title t18 [expiring]", "- title t17 [expiring]"]);
    assert_eq!(omitted, 10);
    // limit 15: CLI 8, agent 7 with every labelled agent row first (t18, t17, then the stale t19, which expires last), then the newest
    let (cli, agent, omitted) = at(15);
    assert_eq!((cli.len(), agent.len(), omitted), (8, 7, 5));
    assert_eq!(&agent[..4], ["- title t18 [expiring]", "- title t17 [expiring]", "- title t19 [reverify]", "- title t8"]);
    // every row shown at once
    let (cli, agent, omitted) = at(20);
    assert_eq!((cli.len(), agent.len(), omitted), (8, 12, 0));
    let (cli, agent, omitted) = at(0);
    assert_eq!((cli.len(), agent.len(), omitted), (0, 0, 20));
}

#[test]
fn a_huge_limit_reads_each_row_once_without_a_quadratic_order_mapping() {
    let d = db();
    let mut g = Rng(5);
    let tx = d.conn.unchecked_transaction().unwrap();
    for i in 0..4000 {
        dec(&tx, &format!("t{i}"), "agent", T0 - g.next(100) as i64 * D, T0 + g.next(100) as i64 * D + 1);
    }
    tx.commit().unwrap();
    membaton::db::refresh_stats(&d.conn).unwrap();
    let s = Settings::default();
    let (before, t) = (policy::rows_built(), std::time::Instant::now());
    let got = policy::ordinary_first(&d.conn, "p", "agent", T0, &s, u32::MAX as usize).unwrap();
    let took = t.elapsed();
    assert_eq!(ids(&got), reference(&d.conn, "agent", T0, &s, usize::MAX));
    if cfg!(debug_assertions) {
        assert_eq!(policy::rows_built() - before, got.len() as u64, "every shown row is built once and nothing else");
    }
    // a small limit builds only its rows, however many decisions qualify
    let before = policy::rows_built();
    let few = policy::ordinary_first(&d.conn, "p", "agent", T0, &s, 15).unwrap();
    assert_eq!(few.len(), 15);
    if cfg!(debug_assertions) {
        assert_eq!(policy::rows_built() - before, 15);
    }
    assert!(took < std::time::Duration::from_secs(20), "4000 rows took {took:?}");
}

fn plan(c: &Connection, sql: &str, p: &[&dyn rusqlite::ToSql]) -> String {
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    st.query_map(p, |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(" | ")
}

#[test]
fn the_selection_statements_take_their_indexes_and_the_unlabelled_read_sorts_nothing() {
    let d = random_decisions(11);
    let live = "m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND m.kind = 'decision' AND m.trust = ?3";
    let label = "(m.expires_ms - ?1 <= ?4 OR ?1 - m.verified_ms >= ?5)";
    let args: Vec<&dyn rusqlite::ToSql> = vec![&T0, &"p", &"agent", &1_209_600_000i64, &5_184_000_000i64];
    let first = plan(&d.conn, &format!("SELECT m.seq FROM memory m INDEXED BY memory_dec_trust WHERE {live} AND {label} ORDER BY m.expires_ms, m.verified_ms DESC, m.seq DESC LIMIT 15"), &args);
    assert!(first.contains("memory_dec_trust"), "{first}");
    let rest = plan(&d.conn, &format!("SELECT m.seq FROM memory m INDEXED BY memory_dec_trust WHERE {live} AND NOT {label} ORDER BY m.verified_ms DESC, m.seq DESC LIMIT 15"), &args);
    assert!(rest.contains("memory_dec_trust") && !rest.contains("TEMP B-TREE"), "{rest}");
    // the row of a chosen seq: the unique index, never a scan of the project
    let row = plan(&d.conn, "SELECT m.id FROM memory m WHERE m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2 AND (m.seq = ?3)", &[&T0, &"p", &1i64]);
    assert!(row.contains("SEARCH") && row.contains("seq=?") && !row.contains("SCAN"), "{row}");
}

// ---- memory_get (spec 4, table F) ----

fn put_dec(c: &Connection, topic: &str, expires: i64) -> i64 {
    dec(c, topic, "agent", T0, expires)
}

#[test]
fn get_view_reads_live_and_expired_decisions_to_the_exact_millisecond_and_never_other_rows() {
    let d = db();
    let s = Settings::default();
    let grace = policy::ms(s.retention_grace);
    let id = put_dec(&d.conn, "rule", T0 + 5 * D);
    let at = |w: i64, id: i64, project: &str| {
        walk(&d.conn, w);
        policy::get_view(&d.conn, project, id, w, &s).unwrap()
    };
    // live up to the last millisecond, expired from expires_ms, readable until expires_ms + grace and not at it
    let (_, _, v) = at(T0 + 5 * D - 1, id, "p").unwrap();
    assert_eq!(v, Some(policy::DecisionView { state: "live", standing: false, until: None, current_revision: 1, current_state: "active" }));
    let (r, _, v) = at(T0 + 5 * D, id, "p").unwrap();
    assert_eq!((r.id, v.as_ref().map(|v| (v.state, v.until))), (id, Some(("expired", Some(T0 + 5 * D + grace)))));
    let last = T0 + 5 * D + grace - 1;
    walk(&d.conn, last);
    assert!(at(last, id, "p").is_some(), "one millisecond before the deadline");
    assert!(at(last + 1, id, "p").is_none(), "gone at the deadline although the row is still stored");
    assert_eq!(d.conn.query_row("SELECT count(*) FROM memory WHERE id = ?1", [id], |r| r.get::<_, i64>(0)).unwrap(), 1);
    // another project's id, a missing id, a superseded, a forgotten row and a checkpoint that expired are all just absent
    let live = put_dec(&d.conn, "live", T0 + 400 * D);
    assert!(at(last + 1, live, "other").is_none() && at(last + 1, live + 99, "p").is_none());
    for (state, extra) in [("superseded", ""), ("forgotten", ", forgotten_from='active'")] {
        let x = put_dec(&d.conn, &format!("x-{state}"), T0 + 400 * D);
        d.conn.execute(&format!("UPDATE memory SET state='{state}'{extra} WHERE id=?1"), [x]).unwrap();
        assert!(at(last + 1, x, "p").is_none(), "{state}");
    }
    let cp = put_cp(&d.conn, "p", "w", 1, T0 + 20 * D);
    assert!(at(last + 1, cp, "p").unwrap().2.is_none(), "a live checkpoint has no decision fields");
    d.conn.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![cp, last]).unwrap();
    assert!(at(last + 1, cp, "p").is_none(), "an expired checkpoint stays unreadable");
}

fn put_cp(c: &Connection, project: &str, wt: &str, tag: u64, expires: i64) -> i64 {
    let seq = policy::next_seq(c).unwrap();
    let (norm, fts) = membaton::search::index_row(&format!("goal {tag}"), "");
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
           branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, ?2, ?3, 'checkpoint', ?4, ?5, ?6, ?7, 'agent', 1, ?8, 'codex', 's', 'main', ?9, ?8, ?8, ?8, ?10)",
        params![seq, project, wt, format!("goal {tag}"), r#"{"changed":[],"why":"","verified":[],"open":[],"next":[]}"#, norm, fts, T0, sha('a'), expires],
    )
    .unwrap();
    c.last_insert_rowid()
}

#[test]
fn memory_get_over_http_tells_state_head_and_deadline_and_hides_what_recall_hides() {
    let env = Env::start();
    let (_t1, r1) = repo("vis-http-a");
    let (_t2, r2) = repo("vis-http-b");
    codex(&env, "one", &r1);
    codex(&env, "two", &r2);
    let d1 = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "rule", "title": "first", "body": "b1"}), None, Some("one"));
    let live = env.call_ok(Era::Init, "memory_get", json!({"id": d1["id"]}), None, Some("one"));
    assert_eq!((live["state"].as_str(), live["standing"].as_bool(), live["until"].is_null(), live["current_revision"].as_i64(), live["current_state"].as_str()), (Some("live"), Some(false), true, Some(1), Some("active")), "{live}");
    assert_eq!((live["title"].as_str(), live["body"].as_str(), live["revision"].as_i64()), (Some("first"), Some("b1"), Some(1)), "the old fields stay");
    // a new revision supersedes: the old id is gone, the head tells its own revision
    let d2 = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "rule", "title": "second", "body": "b2", "expected_revision": 1}), None, Some("one"));
    let (err, _) = env.call(Era::Init, "memory_get", json!({"id": d1["id"]}), None, Some("one"));
    assert!(err, "a superseded revision is not exposed");
    let head = env.call_ok(Era::Init, "memory_get", json!({"id": d2["id"]}), None, Some("one"));
    assert_eq!((head["current_revision"].as_i64(), head["revision"].as_i64()), (Some(2), Some(2)));
    // expired within grace: readable with its deadline, absent from recall; a day beyond the grace it is gone though stored
    let id = d2["id"].as_i64().unwrap();
    let (db, now) = (env.db(), policy::wall_ms());
    let grace = 7 * D;
    let set = |expires: i64| db.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![id, expires]).unwrap();
    set(now - D);
    let g = env.call_ok(Era::Init, "memory_get", json!({"id": id}), None, Some("one"));
    assert_eq!((g["state"].as_str(), g["until"].as_i64(), g["current_state"].as_str(), g["current_revision"].as_i64()), (Some("expired"), Some(now - D + grace), Some("active"), Some(2)), "{g}");
    assert_eq!(env.call_ok(Era::Init, "memory_recall", json!({}), None, Some("one")), json!([]), "recall never lists an expired decision");
    set(now - grace + 120_000);
    assert_eq!(env.call_ok(Era::Init, "memory_get", json!({"id": id}), None, Some("one"))["state"], "expired");
    set(now - grace - 120_000);
    let (err, text) = env.call(Era::Init, "memory_get", json!({"id": id}), None, Some("one"));
    assert!(err && text.starts_with("not found"), "{text}");
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE id = {id}")), 1, "the row is still stored");
    // another project sees none of it, with the answer of a missing id
    set(now - D);
    let (e_missing, t_missing) = env.call(Era::Init, "memory_get", json!({"id": 99999}), None, Some("two"));
    let (err, text) = env.call(Era::Init, "memory_get", json!({"id": id}), None, Some("two"));
    assert!(err && e_missing && text.replace(&id.to_string(), "N") == t_missing.replace("99999", "N"), "{text}");
    // a forgotten decision is not exposed, and a checkpoint keeps its answer
    let c = env.call_ok(Era::Init, "work_checkpoint", json!({"goal": "handoff"}), None, Some("one"));
    let got = env.call_ok(Era::Init, "memory_get", json!({"id": c["id"]}), None, Some("one"));
    assert!(got.get("state").is_none() && got.get("until").is_none() && got.get("current_state").is_none(), "{got}");
    db.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![c["id"].as_i64().unwrap(), now - D]).unwrap();
    assert!(env.call(Era::Init, "memory_get", json!({"id": c["id"]}), None, Some("one")).0, "an expired checkpoint is not readable");
}

// ---- doctor (spec 4, 8) ----

fn report(f: impl Fn(&mut membaton::doctor::Report)) -> String {
    let mut r = membaton::doctor::Report::default();
    f(&mut r);
    r.text()
}

#[test]
fn doctor_names_expired_decisions_to_the_millisecond_and_only_ids_dates_and_counts() {
    let d = db();
    let s = Settings::default();
    let grace = policy::ms(s.retention_grace);
    let just_gone = dec(&d.conn, "a", "agent", T0, T0 - grace); // exactly the grace ago: deleted by prune, so not listed
    let last = dec(&d.conn, "b", "agent", T0, T0 - grace + 1);
    let now_ = dec(&d.conn, "c", "agent", T0, T0); // expired exactly now
    let cli = dec(&d.conn, "d", "user", T0, T0 - D); // a CLI decision is ordinary too
    let live = dec(&d.conn, "e", "agent", T0, T0 + 1); // live and near expiry, never in the expired line
    let hidden: Vec<i64> = ["superseded", "forgotten"].iter().map(|st| {
        let x = dec(&d.conn, st, "agent", T0, T0 - D);
        d.conn.execute(&format!("UPDATE memory SET state='{st}' WHERE id=?1"), [x]).unwrap();
        x
    }).collect();
    let text = report(|r| membaton::doctor::decisions(&d.conn, T0, &s, r));
    let line = text.lines().find(|l| l.contains("expired within the grace period")).unwrap();
    assert!(line.starts_with("[warn] decisions: 3 expired within the grace period"), "{text}");
    for (id, shown) in [(just_gone, false), (last, true), (now_, true), (cli, true), (live, false), (hidden[0], false), (hidden[1], false)] {
        assert_eq!(line.contains(&format!("{id} (expired ")), shown, "{id}: {line}");
    }
    assert!(text.lines().any(|l| l.starts_with("[warn] decisions: 1 near expiry") && l.contains(&format!("{live} (expires "))), "the previous line is unchanged: {text}");
    assert!(!text.contains("title ") && !text.contains("body"), "{text}");
    // nothing to report: no line at all
    assert_eq!(report(|r| membaton::doctor::decisions(&db().conn, T0, &s, r)), "");
}

#[test]
fn doctor_names_each_worktrees_newest_handoff_when_it_expires_soon_or_expired_within_grace() {
    let d = db();
    let s = Settings::default();
    let (before, grace) = (policy::ms(s.stale_handoff_before_expiry), policy::ms(s.retention_grace));
    let a = put_cp(&d.conn, "p1", "wA", 1, T0 + 3 * D); // expires soon
    let old_b = put_cp(&d.conn, "p1", "wB", 2, T0 + 2 * D); // hidden by a newer live handoff
    let new_b = put_cp(&d.conn, "p1", "wB", 3, T0 + 20 * D);
    let c = put_cp(&d.conn, "p2", "wC", 4, T0 - D); // only an expired one
    let d_gone = put_cp(&d.conn, "p2", "wD", 5, T0 - grace); // exactly past the grace
    let d_last = put_cp(&d.conn, "p2", "wD2", 6, T0 - grace + 1);
    let e_in = put_cp(&d.conn, "p1", "wE", 7, T0 + before); // inclusive edge
    let e_out = put_cp(&d.conn, "p1", "wE2", 8, T0 + before + 1);
    let f_old = put_cp(&d.conn, "p1", "wF", 9, T0 - 6 * D); // two expired rows: only the newest by seq
    let f_new = put_cp(&d.conn, "p1", "wF", 10, T0 - 2 * D);
    let g_live = put_cp(&d.conn, "p2", "wG", 11, T0 + 25 * D); // a live row hides a newer expired one
    let g_exp = put_cp(&d.conn, "p2", "wG", 12, T0 - D);
    let i = put_cp(&d.conn, "p2", "wI", 13, T0 + D); // not active
    d.conn.execute("UPDATE memory SET state='superseded' WHERE id=?1", [i]).unwrap();
    let text = report(|r| membaton::doctor::handoffs(&d.conn, T0, &s, r));
    assert!(text.starts_with("[warn] handoffs: 5 worktree(s) whose newest handoff"), "{text}");
    for (id, wt, shown) in [(a, "wA", true), (old_b, "wB", false), (new_b, "wB", false), (c, "wC", true), (d_gone, "wD", false), (d_last, "wD2", true), (e_in, "wE", true), (e_out, "wE2", false), (f_old, "wF", false), (f_new, "wF", true), (g_live, "wG", false), (g_exp, "wG", false), (i, "wI", false)] {
        assert_eq!(text.contains(&format!("{id} ({wt}, ")), shown, "{id} {wt}: {text}");
    }
    assert!(text.contains(&format!("{c} (wC, expired ")) && text.contains(&format!("{a} (wA, expires ")), "{text}");
    assert!(!text.contains("goal "), "no title: {text}");
    // an expired-only worktree is no longer named once a newer live handoff exists
    put_cp(&d.conn, "p2", "wC", 14, T0 + 30 * D);
    let text = report(|r| membaton::doctor::handoffs(&d.conn, T0, &s, r));
    assert!(text.starts_with("[warn] handoffs: 4 worktree(s)") && !text.contains(&format!("{c} (")), "{text}");
}

#[test]
fn doctor_handoffs_equal_a_reference_on_random_projects_and_stay_bounded() {
    let s = Settings::default();
    let (before, grace) = (policy::ms(s.stale_handoff_before_expiry), policy::ms(s.retention_grace));
    for seed in 0..25 {
        let d = db();
        let mut g = Rng(seed * 31 + 7);
        let tx = d.conn.unchecked_transaction().unwrap();
        let mut rows: Vec<(String, String, i64, i64, bool)> = Vec::new(); // project, worktree, seq, expires, active
        for n in 0..(10 + g.next(150)) {
            let (p, w) = (format!("p{}", g.next(4)), format!("w{}", g.next(9)));
            let edges = [T0, T0 + 1, T0 - 1, T0 + before, T0 + before + 1, T0 - grace, T0 - grace + 1];
            let expires = if g.next(3) == 0 { edges[g.next(7) as usize] } else { T0 + g.next(60 * 24) as i64 * H - 20 * D };
            let id = put_cp(&tx, &p, &w, n, expires);
            let seq: i64 = tx.query_row("SELECT seq FROM memory WHERE id=?1", [id], |r| r.get(0)).unwrap();
            let active = g.next(8) != 0;
            if !active {
                tx.execute("UPDATE memory SET state='superseded' WHERE id=?1", [id]).unwrap();
            }
            rows.push((p, w, seq, expires, active));
        }
        tx.commit().unwrap();
        membaton::db::refresh_stats(&d.conn).unwrap();
        let mut want = 0;
        let mut seen = std::collections::BTreeSet::new();
        for (p, w, ..) in &rows {
            if !seen.insert((p.clone(), w.clone())) {
                continue;
            }
            let mine = rows.iter().filter(|r| &r.0 == p && &r.1 == w && r.4);
            let newest = |f: &dyn Fn(i64) -> bool| mine.clone().filter(|r| f(r.3)).max_by_key(|r| r.2).map(|r| r.3);
            let head = newest(&|e| e > T0).or_else(|| newest(&|e| e <= T0 && e + grace > T0));
            want += usize::from(head.is_some_and(|e| e <= T0 + before));
        }
        let text = report(|r| membaton::doctor::handoffs(&d.conn, T0, &s, r));
        let got: usize = text.strip_prefix("[warn] handoffs: ").and_then(|t| t.split(' ').next()).map_or(0, |n| n.parse().unwrap());
        assert_eq!(got, want, "seed {seed}: {text}");
        assert!(text.matches(" (w").count() <= 25, "at most five projects of five worktrees: {text}");
    }
}

#[test]
fn a_large_handoff_set_names_five_projects_of_five_and_counts_the_rest() {
    let d = db();
    for p in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        for w in 0..12 {
            put_cp(&d.conn, p, &format!("w{w:02}"), w, T0 + D);
        }
    }
    let text = report(|r| membaton::doctor::handoffs(&d.conn, T0, &Settings::default(), r));
    assert!(text.starts_with("[warn] handoffs: 96 worktree(s)"), "{text}");
    assert_eq!(text.matches(" (w").count(), 25, "{text}");
    assert!(text.contains("a: ") && text.contains("e: ") && !text.contains("f: ") && text.ends_with("; +71 more"), "{text}");
    // the selection looks each candidate worktree's head up through the ordered partial index, never by a scan of the table per row
    let (before, grace) = (policy::ms(Settings::default().stale_handoff_before_expiry), policy::ms(Settings::default().retention_grace));
    let p: [(&str, &dyn rusqlite::ToSql); 3] = [(":now", &T0), (":before", &before), (":grace", &grace)];
    let mut st = d.conn.prepare(&format!("EXPLAIN QUERY PLAN SELECT * FROM ({})", policy::HANDOFFS)).unwrap();
    let plan: String = st.query_map(&p[..], |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(" | ");
    assert!(plan.contains("memory_ckpt_worktree") && plan.contains("SEARCH"), "{plan}");
}
