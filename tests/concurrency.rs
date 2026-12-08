//! Concurrency and failure tests (M3): many clients against one real daemon, event_id retransmission,
//! same-topic contention, and a hard kill during writes followed by an integrity check and a restart.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home, so the daemon
// tests are debug-only. The in-process tick runs (0005 L7) also run in release builds, for their timings.
#![cfg_attr(not(debug_assertions), allow(dead_code, unused_imports))]
mod common;

use common::harness::*;
use common::*;
use membaton::daemon::{self, LockState};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const CLIENTS: usize = 20;
// Only keeps a hung daemon from hanging the test; `done` bounds the slowest call.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// The longest call of the running test, in milliseconds.
static SLOWEST_MS: AtomicU64 = AtomicU64::new(0);

/// A plain "cargo test" runs the tests of this file one after the other: each starts a daemon that
/// is busy for minutes. A failed test must not poison the rest.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    let g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    SLOWEST_MS.store(0, Ordering::SeqCst); // a failed test may leave its value behind
    g
}

fn limits() -> Value {
    json!({"limits": {"decisions_per_project": 100000, "checkpoints_per_worktree": 100000}})
}

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

fn codex(env: &Env, sid: &str, r: &Path) {
    env.hook_ok("session-start", &hreq("codex", "session-start", sid, r));
}

/// Both protocol eras, spread over the clients.
fn era(c: usize) -> Era {
    if c.is_multiple_of(2) { Era::Init } else { Era::Discover }
}

/// Runs `f(client)` on `n` threads released together by a barrier.
fn clients<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let barrier = Barrier::new(n);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..n)
            .map(|c| {
                let (b, f) = (&barrier, &f);
                s.spawn(move || {
                    b.wait();
                    f(c)
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    })
}

fn call(env: &Env, era: Era, tool: &str, args: Value, sid: &str) -> (bool, String) {
    let t = Instant::now();
    let out = env.try_call(CALL_TIMEOUT, era, tool, args, sid).unwrap_or_else(|e| panic!("{tool} by {sid}: transport error after {:?}: {e}", t.elapsed()));
    SLOWEST_MS.fetch_max(t.elapsed().as_millis() as u64, Ordering::SeqCst);
    out
}

/// A call that must succeed; the result JSON.
fn call_ok(env: &Env, era: Era, tool: &str, args: Value, sid: &str) -> Value {
    let (err, text) = call(env, era, tool, args, sid);
    assert!(!err, "{tool} by {sid}: {text}");
    serde_json::from_str(&text).unwrap()
}

fn dec(topic: &str, title: &str, body: &str, event: Option<&str>, expected: Option<i64>) -> Value {
    let mut a = json!({"topic_key": topic, "title": title, "body": body});
    if let Some(e) = event {
        a["event_id"] = json!(e);
    }
    if let Some(e) = expected {
        a["expected_revision"] = json!(e);
    }
    a
}

fn cp(goal: &str, changed: &str, event: Option<&str>) -> Value {
    let mut a = json!({"goal": goal, "changed": [changed], "why": "plain reason"});
    if let Some(e) = event {
        a["event_id"] = json!(e);
    }
    a
}

/// A unique lowercase word for `n`: digits become letters, so nothing in it looks like a secret.
fn word(n: usize) -> String {
    format!("zq{}", n.to_string().bytes().map(|d| (b'a' + (d - b'0')) as char).collect::<String>())
}

fn project_of(env: &Env, sid: &str) -> String {
    env.db().query_row("SELECT project_id FROM session WHERE session_id=?1", [sid], |r| r.get(0)).unwrap()
}

struct Row {
    session: String,
    kind: String,
    topic: Option<String>,
    title: String,
    body: String,
    revision: i64,
    seq: i64,
    state: String,
}

fn rows_of(env: &Env, project: &str) -> HashMap<i64, Row> {
    let db = env.db();
    let mut st = db
        .prepare("SELECT id, session_id, kind, topic_key, title, body, revision, seq, state FROM memory WHERE project_id=?1")
        .unwrap();
    st.query_map([project], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            Row { session: r.get(1)?, kind: r.get(2)?, topic: r.get(3)?, title: r.get(4)?, body: r.get(5)?, revision: r.get(6)?, seq: r.get(7)?, state: r.get(8)? },
        ))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn done(name: &str, t0: Instant) {
    let slowest = SLOWEST_MS.swap(0, Ordering::SeqCst);
    eprintln!("M3 {name}: {:?}, slowest call {slowest} ms", t0.elapsed());
    // git under the connection mutex queued 20 writers for up to 138 s; with one git read per worktree
    // outside it, the slowest call took at most 6.9 s in two runs
    assert!(slowest < 30_000, "a call waited {slowest} ms");
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "M3 load test, about 4 minutes in a debug build: cargo test --test concurrency -- --ignored"]
fn twenty_clients_write_two_hundred_times_each() {
    let _g = serial();
    let t0 = Instant::now();
    let env = Env::start_with(limits());
    let (_t, r) = repo("c1");
    for c in 0..CLIENTS {
        codex(&env, &format!("a{c:02}"), &r);
    }
    // (client, write, tool, id)
    let acked = clients(CLIENTS, |c| {
        let sid = format!("a{c:02}");
        (0..200usize)
            .map(|i| {
                let tag = format!("c{c:02} w{i:03}");
                let event = format!("a-c{c:02}-w{i:03}");
                let (tool, args) = if i.is_multiple_of(2) {
                    ("decision_upsert", dec(&format!("a-c{c:02}-w{i:03}"), &format!("title {tag}"), &format!("body {tag} text"), Some(&event), None))
                } else {
                    ("work_checkpoint", cp(&format!("goal {tag}"), &format!("changed {tag}"), Some(&event)))
                };
                let v = call_ok(&env, era(c), tool, args, &sid);
                assert_eq!((v["replayed"].as_bool(), v["revision"].as_i64()), (Some(false), Some(1)), "{tool} {tag}: {v}");
                (c, i, tool, v["id"].as_i64().unwrap())
            })
            .collect::<Vec<_>>()
    });
    let project = project_of(&env, "a00");
    let rows = rows_of(&env, &project);
    assert_eq!(rows.values().filter(|x| x.kind == "decision").count(), 2000);
    assert_eq!(rows.values().filter(|x| x.kind == "checkpoint").count(), 2000);
    assert_eq!(rows.len(), 4000);
    assert_eq!(rows.values().map(|x| x.seq).collect::<BTreeSet<_>>().len(), 4000, "seq values are distinct");
    assert!(rows.values().all(|x| x.revision == 1 && x.state == "active"));
    let mut ids = BTreeSet::new();
    for (c, i, tool, id) in acked.into_iter().flatten() {
        assert!(ids.insert(id), "id {id} answered twice");
        let row = rows.get(&id).unwrap_or_else(|| panic!("row {id} missing"));
        let tag = format!("c{c:02} w{i:03}");
        assert_eq!(row.session, format!("a{c:02}"));
        if tool == "decision_upsert" {
            assert_eq!((row.kind.as_str(), row.topic.as_deref()), ("decision", Some(format!("a-c{c:02}-w{i:03}").as_str())));
            assert_eq!((row.title.as_str(), row.body.as_str()), (format!("title {tag}").as_str(), format!("body {tag} text").as_str()));
        } else {
            assert_eq!(row.kind, "checkpoint");
            assert_eq!(row.title, format!("goal {tag}"));
            assert!(row.body.contains(&format!("changed {tag}")), "{}", row.body);
        }
    }
    assert_eq!(ids.len(), 4000);
    // git now runs beside other writes; a git timeout would store an unknown HEAD
    let head = git(&r, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(count(&env.db(), &format!("SELECT count(*) FROM memory WHERE head_sha IS NOT '{head}'")), 0, "rows without the repository HEAD");
    done("20x200", t0);
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "M3 load test, about 4 minutes in a debug build: cargo test --test concurrency -- --ignored"]
fn event_id_retransmission_under_contention() {
    let _g = serial();
    let t0 = Instant::now();
    let env = Env::start_with(limits());
    let (_t, r) = repo("c2");
    for c in 0..CLIENTS {
        codex(&env, &format!("b{c:02}"), &r);
    }
    const EVENTS: usize = 12;
    let write = |e: usize, text: &str| {
        let event = format!("b-ev{e:02}");
        if e.is_multiple_of(2) {
            ("decision_upsert", dec(&format!("b-topic-{e:02}"), &format!("title {text} {e}"), &format!("body {text} {e}"), Some(&event), None))
        } else {
            ("work_checkpoint", cp(&format!("goal {text} {e}"), &format!("changed {text} {e}"), Some(&event)))
        }
    };
    // (event, id, replayed, revision) per client
    let answers = clients(CLIENTS, |c| {
        let sid = format!("b{c:02}");
        (0..EVENTS)
            .map(|e| {
                let (tool, args) = write(e, "same");
                let v = call_ok(&env, era(c), tool, args, &sid);
                (e, v["id"].as_i64().unwrap(), v["replayed"].as_bool().unwrap(), v["revision"].as_i64().unwrap())
            })
            .collect::<Vec<_>>()
    });
    let project = project_of(&env, "b00");
    let db = env.db();
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE project_id='{project}'")), EVENTS as i64);
    for e in 0..EVENTS {
        let got: Vec<_> = answers.iter().flatten().filter(|a| a.0 == e).collect();
        assert_eq!(got.len(), CLIENTS);
        let id = got[0].1;
        assert!(got.iter().all(|a| a.1 == id && a.3 == 1), "event {e}: {got:?}");
        assert_eq!(got.iter().filter(|a| !a.2).count(), 1, "event {e}: exactly one original write");
        let n: i64 = db.query_row("SELECT count(*) FROM memory WHERE project_id=?1 AND event_id=?2", [&project, &format!("b-ev{e:02}")], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let rid: i64 = db.query_row("SELECT id FROM memory WHERE project_id=?1 AND event_id=?2", [&project, &format!("b-ev{e:02}")], |r| r.get(0)).unwrap();
        assert_eq!(rid, id);
    }
    // the same event_id with different content: a conflict, no new row
    for e in [0, 1] {
        let (tool, args) = write(e, "other");
        let (err, text) = call(&env, Era::Init, tool, args, "b00");
        assert!(err);
        assert_eq!(text, "conflict: this event_id was already used with different content");
    }
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE project_id='{project}'")), EVENTS as i64);
    // the same event_id in another project writes a new row there
    let (_t2, r2) = repo("c2b");
    codex(&env, "b-other", &r2);
    let other = project_of(&env, "b-other");
    assert_ne!(other, project);
    let mut other_ids = BTreeSet::new();
    for e in [0, 1] {
        let (tool, args) = write(e, "same");
        let v = call_ok(&env, Era::Discover, tool, args, "b-other");
        assert_eq!((v["replayed"].as_bool(), v["revision"].as_i64()), (Some(false), Some(1)));
        other_ids.insert(v["id"].as_i64().unwrap());
    }
    assert_eq!(other_ids.len(), 2);
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE project_id='{other}'")), 2);
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE project_id='{project}'")), EVENTS as i64);
    done("event_id", t0);
}

const STALE: &str = "conflict: the current revision is ";

/// N of "conflict: the current revision is N; read it and write again".
fn conflict_revision(text: &str) -> Option<i64> {
    text.strip_prefix(STALE)?.strip_suffix("; read it and write again")?.parse().ok()
}

fn chain(env: &Env, project: &str, topic: &str) -> Vec<(i64, String)> {
    let db = env.db();
    let mut st = db.prepare("SELECT revision, state FROM memory WHERE project_id=?1 AND topic_key=?2 ORDER BY revision").unwrap();
    st.query_map([project, topic], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

fn assert_chain_of(env: &Env, project: &str, topic: &str, n: i64) {
    let ch = chain(env, project, topic);
    assert_eq!(ch.iter().map(|c| c.0).collect::<Vec<_>>(), (1..=n).collect::<Vec<_>>());
    assert_eq!(ch.iter().filter(|c| c.1 == "active").count(), 1);
    assert_eq!(ch.last().unwrap().1, "active", "the live head is revision {n}");
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "M3 load test, about 4 minutes in a debug build: cargo test --test concurrency -- --ignored"]
fn same_topic_contention() {
    let _g = serial();
    let t0 = Instant::now();
    let env = Env::start_with(limits());
    let (_t, r) = repo("c3");
    for c in 0..CLIENTS {
        codex(&env, &format!("s{c:02}"), &r);
    }
    let project = project_of(&env, "s00");

    // (i) with expected_revision; (successes (sent, got), conflicts N with the revision sent, other failures, calls)
    type Run = (Vec<(i64, i64)>, Vec<(i64, i64)>, Vec<String>, usize);
    let runs: Vec<Run> = clients(CLIENTS, |c| {
        let sid = format!("s{c:02}");
        let (mut known, mut ok, mut conflicts, mut other, mut calls) = (0, Vec::new(), Vec::new(), Vec::new(), 0usize);
        while ok.len() < 10 {
            assert!(calls < 5000, "client {c} does not progress");
            let k = ok.len();
            let args = dec("shared-a", &format!("title c{c:02} k{k}"), &format!("body c{c:02} k{k} after {known}"), None, Some(known));
            let (err, text) = call(&env, era(c), "decision_upsert", args, &sid);
            calls += 1;
            if !err {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(v["replayed"], false);
                let got = v["revision"].as_i64().unwrap();
                ok.push((known, got));
                known = got;
            } else if let Some(n) = conflict_revision(&text) {
                conflicts.push((known, n));
                known = n;
            } else {
                other.push(text);
                break;
            }
        }
        (ok, conflicts, other, calls)
    });
    let successes: Vec<_> = runs.iter().flat_map(|r| r.0.iter()).collect();
    let conflicts: Vec<_> = runs.iter().flat_map(|r| r.1.iter()).collect();
    assert!(runs.iter().all(|r| r.2.is_empty()), "other failures: {:?}", runs.iter().flat_map(|r| r.2.iter()).collect::<Vec<_>>());
    assert_eq!(successes.len(), 200);
    assert!(successes.iter().all(|(sent, got)| *got == sent + 1));
    let mut revs: Vec<i64> = successes.iter().map(|s| s.1).collect();
    revs.sort_unstable();
    assert_eq!(revs, (1..=200).collect::<Vec<_>>());
    assert!(conflicts.iter().all(|(sent, n)| n > sent && *n <= 200), "{conflicts:?}");
    assert_eq!(runs.iter().map(|r| r.3).sum::<usize>(), 200 + conflicts.len());
    assert_chain_of(&env, &project, "shared-a", 200);
    eprintln!("M3 same-topic (i): {} conflicts in {} calls", conflicts.len(), 200 + conflicts.len());
    assert!(conflicts.len() >= CLIENTS - 1, "all 20 clients start at revision 0, so at least 19 conflict");

    // a stale expected_revision against a head at revision 3, one client
    let det = |expected: Option<i64>, k: usize| dec("shared-det", &format!("title det {k}"), &format!("body det {k}"), None, expected);
    for k in 0..3 {
        call_ok(&env, Era::Init, "decision_upsert", det(Some(k as i64), k), "s00");
    }
    let head = |env: &Env| -> (i64, i64) {
        env.db().query_row("SELECT id, revision FROM memory WHERE project_id=?1 AND topic_key='shared-det' AND state='active'", [&project], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    let before = head(&env);
    assert_eq!(before.1, 3);
    for stale in [0, 1, 2, 4] {
        let (err, text) = call(&env, Era::Discover, "decision_upsert", det(Some(stale), 9), "s01");
        assert!(err);
        assert_eq!(text, "conflict: the current revision is 3; read it and write again");
        assert_eq!(chain(&env, &project, "shared-det").len(), 3);
        assert_eq!(head(&env), before);
    }

    // (ii) without expected_revision
    let runs = clients(CLIENTS, |c| {
        let sid = format!("s{c:02}");
        (0..10).map(|k| call_ok(&env, era(c), "decision_upsert", dec("shared-b", &format!("title c{c:02} k{k}"), &format!("body c{c:02} k{k}"), None, None), &sid)["revision"].as_i64().unwrap()).collect::<Vec<_>>()
    });
    let mut revs: Vec<i64> = runs.into_iter().flatten().collect();
    revs.sort_unstable();
    assert_eq!(revs, (1..=200).collect::<Vec<_>>());
    assert_chain_of(&env, &project, "shared-b", 200);
    done("same-topic", t0);
}

struct Acked {
    tool: &'static str,
    args: Value,
    id: i64,
    session: String,
}

fn kill(env: &Env) {
    let out = Command::new("taskkill").args(["/F", "/PID", &env.pid().to_string()]).output().unwrap();
    assert!(out.status.success(), "taskkill: {}", String::from_utf8_lossy(&out.stdout));
}

fn reap_and_wait_free(env: &mut Env) {
    env.wait_exit();
    // the lock is released before the process ends; the child is reaped, so this is only the lock
    let until = Instant::now() + Duration::from_secs(10);
    while daemon::read_lock(env.dir.path()).unwrap() != LockState::Free {
        assert!(Instant::now() < until, "the lock stayed held");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "M3 load test, about 4 minutes in a debug build: cargo test --test concurrency -- --ignored"]
fn taskkill_during_writes_leaves_a_sound_database() {
    let _g = serial();
    let t0 = Instant::now();
    let mut env = Env::start_with(limits());
    let (_t, r) = repo("c4");
    for c in 0..CLIENTS {
        codex(&env, &format!("k{c:02}"), &r);
    }
    let mut all: Vec<Acked> = Vec::new();
    for round in 0..3usize {
        let (acked_n, inflight_n, killed) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(false));
        let env_ref = &env;
        let (mut round_acked, at_kill) = std::thread::scope(|s| {
            let hs: Vec<_> = (0..CLIENTS)
                .map(|c| {
                    let (env, acked_n, inflight_n, killed) = (env_ref, &acked_n, &inflight_n, &killed);
                    s.spawn(move || {
                        let sid = format!("k{c:02}");
                        let mut mine = Vec::new();
                        for n in 0.. {
                            let tag = format!("r{round} c{c:02} n{n:05} {}", word(round * 10_000_000 + c * 100_000 + n));
                            let event = format!("d{round}-{c:02}-{n:05}");
                            let (tool, args) = if n.is_multiple_of(2) {
                                ("decision_upsert", dec(&format!("d-{round}-{c:02}-{n:05}"), &format!("title {tag}"), &format!("body {tag}"), Some(&event), None))
                            } else {
                                ("work_checkpoint", cp(&format!("goal {tag}"), &format!("changed {tag}"), Some(&event)))
                            };
                            let t = Instant::now();
                            inflight_n.fetch_add(1, Ordering::SeqCst);
                            let res = env.try_call(CALL_TIMEOUT, era(c), tool, args.clone(), &sid);
                            SLOWEST_MS.fetch_max(t.elapsed().as_millis() as u64, Ordering::SeqCst);
                            inflight_n.fetch_sub(1, Ordering::SeqCst);
                            match res {
                                Ok((false, text)) => {
                                    let id = serde_json::from_str::<Value>(&text).unwrap()["id"].as_i64().unwrap();
                                    mine.push(Acked { tool, args, id, session: sid.clone() });
                                    acked_n.fetch_add(1, Ordering::SeqCst);
                                }
                                Ok((true, text)) => panic!("a write failed: {text}"),
                                Err(e) => {
                                    assert!(killed.load(Ordering::SeqCst), "transport error before the kill: {e}");
                                    break;
                                }
                            }
                        }
                        mine
                    })
                })
                .collect();
            let until = Instant::now() + Duration::from_secs(300);
            while acked_n.load(Ordering::SeqCst) < 300 {
                if Instant::now() >= until {
                    // end the clients (they stop at their first transport error) so the scope can unwind
                    killed.store(true, Ordering::SeqCst);
                    kill(env_ref);
                    panic!("fewer than 300 writes in 5 minutes");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            killed.store(true, Ordering::SeqCst);
            let at_kill = (acked_n.load(Ordering::SeqCst), inflight_n.load(Ordering::SeqCst));
            kill(env_ref);
            (hs.into_iter().flat_map(|h| h.join().unwrap()).collect::<Vec<_>>(), at_kill)
        });
        reap_and_wait_free(&mut env);
        eprintln!("M3 kill round {round}: {} acked at the kill (in flight {}), {} acked in all", at_kill.0, at_kill.1, round_acked.len());

        // the database after the kill
        {
            let db = env.db();
            let ic: Vec<String> = db.prepare("PRAGMA integrity_check").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
            assert_eq!(ic, ["ok"]);
            db.execute("INSERT INTO memory_fts(memory_fts, rank) VALUES('integrity-check', 1)", []).unwrap();
            all.append(&mut round_acked);
            let mut st = db.prepare("SELECT session_id, kind, title, event_id FROM memory WHERE id=?1").unwrap();
            for a in &all {
                let (sid, kind, title, event): (String, String, String, String) =
                    st.query_row([a.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap_or_else(|e| panic!("acknowledged write {} is missing: {e}", a.id));
                let (want_kind, want_title) = if a.tool == "decision_upsert" { ("decision", a.args["title"].as_str()) } else { ("checkpoint", a.args["goal"].as_str()) };
                assert_eq!((sid.as_str(), kind.as_str(), title.as_str(), event.as_str()), (a.session.as_str(), want_kind, want_title.unwrap(), a.args["event_id"].as_str().unwrap()));
            }
        }

        // restart on the same home and port
        let up = match env.restart() {
            Ok(d) => d,
            Err(e) => panic!("M3 restart after kill round {round} failed: {e}"),
        };
        eprintln!("M3 restart round {round}: {up:?}");
        // recall finds a write by a word unique to it (the last acknowledged of each tool), a retransmission replays it
        for tool in ["decision_upsert", "work_checkpoint"] {
            let a = all.iter().rev().find(|a| a.tool == tool).unwrap();
            let text = a.args["title"].as_str().or(a.args["goal"].as_str()).unwrap();
            let w = text.split(' ').next_back().unwrap();
            let hits = call_ok(&env, Era::Init, "memory_recall", json!({"query": w, "limit": 10}), "k00");
            assert!(hits.as_array().unwrap().iter().any(|h| h["id"] == a.id), "recall {w}: {hits}");
            let v = call_ok(&env, Era::Discover, tool, a.args.clone(), &a.session);
            assert_eq!((v["id"].as_i64(), v["replayed"].as_bool()), (Some(a.id), Some(true)), "{v}");
        }
        let v = call_ok(&env, Era::Init, "work_checkpoint", cp(&format!("goal after restart {round}"), "changed after restart", Some(&format!("d{round}-post"))), "k01");
        assert_eq!(v["replayed"], false);
    }
    done("taskkill", t0);
}

// ---- 0005 L7: the tick on a shared in-process Core beside 20 clients ----

use membaton::core::Core;
use membaton::hook::HookRequest;
use membaton::policy::{self, CheckpointInput, Origin, Outcome, PruneOutcome, Trust};
use membaton::scope::{Git, GitState, Host};
use membaton::search::{self as msearch, Params};
use membaton::settings::Settings;
use std::sync::Arc;

/// A shared `Core` on a test home (no daemon), 20 registered Codex sessions in a real repository, and `seed` live
/// checkpoints in another project that a test makes due.
struct L7 {
    core: Arc<Core>,
    mh: daemon::Home,
    s: Settings,
    r: PathBuf,
    seeds: Vec<i64>,
    /// Client iterations finished.
    progress: AtomicUsize,
    _dirs: (TempDir, TempDir),
}

impl L7 {
    fn new(tag: &str, seed: usize) -> L7 {
        let home = TempDir::new(tag);
        let (t, r) = repo(tag);
        let s = Settings { decisions_per_project: 100_000, checkpoints_per_worktree: 100_000, ..Settings::default() };
        let core = Arc::new(Core::open(home.path(), "t".repeat(64), s.clone(), Git::new("git"), home.path().join("user")).unwrap());
        let mh = daemon::Home { dir: home.path().to_path_buf(), test: true };
        let mut l = L7 { core, mh, s, r, seeds: Vec::new(), progress: AtomicUsize::new(0), _dirs: (home, t) };
        for c in 0..CLIENTS {
            l.hook(&format!("t{c:02}"), "session-start");
        }
        let now = policy::wall_ms();
        let unknown = GitState::unknown();
        let o = Origin { project_id: "seed-p", worktree_id: "seed-w", host: "codex", session_id: None, trust: Trust::Agent, git: &unknown, daemon_token: None };
        l.seeds = (0..seed)
            .map(|i| {
                let goal = format!("seed {}", word(i));
                let input = CheckpointInput { goal: &goal, changed: &[], why: "", verified: &[], open: &[], next: &[], source_ids: &[], event_id: None };
                match policy::write_checkpoint(&mut l.core.conn(), &o, &input, &l.s, now).unwrap() {
                    Outcome::Written { id, .. } => id,
                    o => panic!("{o:?}"),
                }
            })
            .collect();
        l
    }

    /// One hook call that must answer without a log line; its start and end.
    fn hook(&self, sid: &str, event: &str) -> (Instant, Instant) {
        let req = HookRequest { host: "codex".into(), event: event.into(), session_id: sid.into(), cwd: self.r.to_string_lossy().into(), ..HookRequest::default() };
        let t = Instant::now();
        let resp = self.core.hook(Host::Codex, &req);
        assert!(resp.log.is_none(), "{event} by {sid}: {:?}", resp.log);
        (t, Instant::now())
    }

    /// Makes these seed rows due: expired past the grace period.
    fn expire(&self, ids: &[i64]) {
        let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        self.core.conn().execute(&format!("UPDATE memory SET expires_ms = ?1 WHERE id IN ({list})"), [policy::wall_ms() - 8 * policy::DAY]).unwrap();
    }

    /// One tick, which must prune and finish its cleanup; the rows it deleted.
    fn tick(&self) -> usize {
        match self.core.tick(&self.mh, policy::wall_ms()).prune {
            Some(PruneOutcome::Done { deleted, complete: true }) => deleted,
            other => panic!("tick: {other:?}"),
        }
    }

    /// 20 clients, 100 iterations each: a prompt hook, then what the MCP tools do (bind, git without the connection,
    /// a decision or checkpoint write, a recall that finds it). Every prompt hook's start and end.
    fn clients(&self) -> Vec<(Instant, Instant)> {
        clients(CLIENTS, |c| {
            let sid = format!("t{c:02}");
            let mut hooks = Vec::new();
            for i in 0..100usize {
                hooks.push(self.hook(&sid, "prompt"));
                let t = Instant::now();
                let core = &self.core;
                let ses = core.bind(None, Some(&sid)).unwrap();
                let git = core.git_state(&ses).unwrap();
                let o = Origin { project_id: &ses.project_id, worktree_id: &ses.worktree_id, host: "codex", session_id: Some(&sid), trust: Trust::Agent, git: &git, daemon_token: Some(&core.token) };
                let tag = format!("c{c:02} i{i:03} {}", word(c * 1000 + i));
                let out = if i.is_multiple_of(2) {
                    let d = policy::DecisionInput { topic_key: &format!("l7-{c:02}-{i:03}"), title: &format!("title {tag}"), body: "body", evidence: None, expected_revision: None, event_id: None };
                    policy::write_decision(&mut core.conn(), &o, &d, &self.s, policy::wall_ms()).unwrap()
                } else {
                    let goal = format!("goal {tag}");
                    let input = CheckpointInput { goal: &goal, changed: &[], why: "", verified: &[], open: &[], next: &[], source_ids: &[], event_id: None };
                    policy::write_checkpoint(&mut core.conn(), &o, &input, &self.s, policy::wall_ms()).unwrap()
                };
                let Outcome::Written { id, .. } = out else { panic!("{tag}: {out:?}") };
                let conn = core.conn();
                let n = policy::clock(&conn, policy::wall_ms()).unwrap().now;
                let hits = msearch::search(&conn, &word(c * 1000 + i), &Params { project_id: &ses.project_id, now_ms: n, limit: 5 }).unwrap();
                drop(conn);
                assert!(hits.iter().any(|h| h.id == id), "recall {tag}");
                SLOWEST_MS.fetch_max(t.elapsed().as_millis() as u64, Ordering::SeqCst);
                self.progress.fetch_add(1, Ordering::SeqCst);
            }
            hooks
        })
        .into_iter()
        .flatten()
        .collect()
    }

    /// The pass conditions: the due rows and nothing else deleted, every client write kept, integrity ok, no failed
    /// or incomplete tick in hook.log.
    fn check(&self, due: usize, deleted: usize) {
        let db = self.core.conn();
        let n = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(deleted, due, "the ticks deleted every due row");
        assert_eq!(n("SELECT count(*) FROM memory WHERE project_id='seed-p'"), (self.seeds.len() - due) as i64, "and nothing else of the seed");
        assert_eq!(n("SELECT count(*) FROM memory WHERE project_id<>'seed-p'"), (CLIENTS * 100) as i64, "every client write is kept");
        let ic: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(ic, "ok");
        let log = std::fs::read_to_string(self.mh.dir.join("logs").join("hook.log")).unwrap_or_default();
        assert!(!log.contains("failed") && !log.contains("incomplete"), "{log}");
    }
}

fn slowest(hooks: &[(Instant, Instant)]) -> Duration {
    hooks.iter().map(|(a, b)| *b - *a).max().unwrap_or_default()
}

/// 0005 plan L7: the tick in a loop (every 20 ms) beside the clients; due rows are added between ticks, so prune
/// really deletes and its file cleanup runs.
#[test]
#[ignore = "0005 L7 load run, about two minutes in a debug build: cargo test --test concurrency tick_ -- --ignored"]
fn tick_in_a_loop_beside_hook_and_mcp_clients() {
    let _g = serial();
    let t0 = Instant::now();
    const SEED: usize = 3000;
    let l = L7::new("l7", SEED);
    l.expire(&l.seeds[..1000]);
    let stop = AtomicBool::new(false);
    let (hooks, (due, deleted, ticks, slowest_tick)) = std::thread::scope(|sc| {
        let ticker = sc.spawn(|| {
            let (mut due, mut deleted, mut ticks, mut slowest) = (1000, 0usize, 0usize, Duration::ZERO);
            loop {
                let last = stop.load(Ordering::SeqCst);
                if !last && due < SEED {
                    let k = (due + 50).min(SEED);
                    l.expire(&l.seeds[due..k]);
                    due = k;
                }
                let t = Instant::now();
                deleted += l.tick();
                slowest = slowest.max(t.elapsed());
                ticks += 1;
                if last {
                    return (due, deleted, ticks, slowest);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let hooks = l.clients();
        stop.store(true, Ordering::SeqCst);
        (hooks, ticker.join().unwrap())
    });
    l.check(due, deleted);
    let hs = slowest(&hooks);
    eprintln!("M3 L7 tick: {ticks} ticks, {deleted} rows deleted, slowest tick {slowest_tick:?}, slowest hook {hs:?}");
    assert!(hs < Duration::from_secs(30), "a hook waited {hs:?}");
    done("L7 tick", t0);
}

/// 0005 L7b: one realistic tick (the daemon ticks hourly) partway through the clients' run, with 500 rows due then.
#[test]
#[ignore = "0005 L7b load run: cargo test --release --test concurrency one_tick -- --ignored --nocapture"]
fn one_tick_with_500_due_rows_beside_hook_and_mcp_clients() {
    let _g = serial();
    let t0 = Instant::now();
    const DUE: usize = 500;
    let l = L7::new("l7b", 2 * DUE);
    let (hooks, (from, to, deleted)) = std::thread::scope(|sc| {
        let ticker = sc.spawn(|| {
            // reading: "partway" is once the clients have finished half their iterations
            while l.progress.load(Ordering::SeqCst) < CLIENTS * 50 {
                std::thread::sleep(Duration::from_millis(5));
            }
            l.expire(&l.seeds[..DUE]);
            let from = Instant::now();
            let deleted = l.tick();
            (from, Instant::now(), deleted)
        });
        let hooks = l.clients();
        (hooks, ticker.join().unwrap())
    });
    l.check(DUE, deleted);
    let overlap: Vec<_> = hooks.iter().copied().filter(|(a, b)| *a < to && *b > from).collect();
    let hs = slowest(&hooks);
    eprintln!(
        "M3 L7b: slowest prompt hook {hs:?}; slowest overlapping the tick {:?} ({} overlapped); tick {:?}, {deleted} rows deleted; {} prompt hooks",
        slowest(&overlap),
        overlap.len(),
        to - from,
        hooks.len()
    );
    assert!(hs < Duration::from_secs(30), "a hook waited {hs:?}");
    done("L7b tick", t0);
}
