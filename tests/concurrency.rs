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
    json!({"limits": {"decisions_per_project": 100000}})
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

/// A `handoff_edit` call (0028): the goal, the items to add as (section, text), the ids to remove and an event key. Nothing given is left out of the call.
fn doc(goal: Option<&str>, add: &[(&str, &str)], remove: &[i64], event: Option<&str>) -> Value {
    let mut a = json!({});
    if let Some(g) = goal {
        a["goal"] = json!(g);
    }
    if !add.is_empty() {
        let mut by_section = serde_json::Map::new();
        for (section, text) in add {
            by_section.entry(section.to_string()).or_insert_with(|| json!([])).as_array_mut().unwrap().push(json!(text));
        }
        a["add"] = Value::Object(by_section);
    }
    if !remove.is_empty() {
        a["remove"] = json!(remove);
    }
    if let Some(e) = event {
        a["event_id"] = json!(e);
    }
    a
}

/// Begins the worktree's work by `sid`: beside a live work a session on none edits only by naming one (0051 spec 4).
fn begun(env: &Env, sid: &str) -> i64 {
    call_ok(env, Era::Init, "handoff_edit", json!({"goal": "seed"}), sid)["work"].as_i64().unwrap()
}

/// The `handoff_edit` arguments that name work `id`.
fn on(id: i64, mut args: Value) -> Value {
    args["work"] = json!(id);
    args
}

/// The id of the item with exactly this text in a rendered document (`- [id] (basis) text`).
fn item_id(document: &str, text: &str) -> Option<i64> {
    document.lines().find_map(|l| l.strip_prefix("- [")?.split_once("] (agent) ").filter(|(_, t)| *t == text).and_then(|(id, _)| id.parse().ok()))
}

/// The section a client writes its one item to: 20 clients over 5 sections keep every section at 4 items, inside the limits of all five.
const SECTIONS: [&str; 5] = ["changed", "agreed", "tried", "open", "next"];

/// A unique lowercase word for `n`: digits become letters, so nothing in it looks like a secret.
fn word(n: usize) -> String {
    format!("zq{}", n.to_string().bytes().map(|d| (b'a' + (d - b'0')) as char).collect::<String>())
}

fn project_of(env: &Env, sid: &str) -> String {
    env.db().query_row("SELECT project_id FROM session WHERE session_id=?1", [sid], |r| r.get(0)).unwrap()
}

fn worktree_of(env: &Env, sid: &str) -> String {
    env.db().query_row("SELECT worktree_id FROM session WHERE session_id=?1", [sid], |r| r.get(0)).unwrap()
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
    let work = begun(&env, "a00");
    // (client, write, tool, id): a decision's memory id, or the revision a document edit made. Even writes are decisions; odd ones edit the
    // worktree's one document: a new goal and one item that replaces the client's own previous item (its id comes back in the answer), so the
    // 20 clients hold 20 items between them, 4 in each section, however many edits run.
    let acked: Vec<_> = clients(CLIENTS, |c| {
        let sid = format!("a{c:02}");
        let mut mine: Option<i64> = None;
        let mut out = Vec::new();
        for i in 0..200usize {
            let tag = format!("c{c:02} w{i:03}");
            let event = format!("a-c{c:02}-w{i:03}");
            if i.is_multiple_of(2) {
                let args = dec(&format!("a-c{c:02}-w{i:03}"), &format!("title {tag}"), &format!("body {tag} text"), Some(&event), None);
                let v = call_ok(&env, era(c), "decision_upsert", args, &sid);
                assert_eq!((v["replayed"].as_bool(), v["revision"].as_i64()), (Some(false), Some(1)), "decision_upsert {tag}: {v}");
                out.push((c, i, "decision_upsert", v["id"].as_i64().unwrap()));
            } else {
                let item = format!("item {tag}");
                let remove: Vec<i64> = mine.into_iter().collect();
                let args = on(work, doc(Some(&format!("goal {tag}")), &[(SECTIONS[c % 5], &item)], &remove, Some(&event)));
                let v = call_ok(&env, era(c), "handoff_edit", args, &sid);
                assert_eq!(v["applied"].as_bool(), Some(true), "handoff_edit {tag}: {v}");
                mine = Some(item_id(v["document"].as_str().unwrap(), &item).unwrap_or_else(|| panic!("{item} is not in the answered document: {v}")));
                out.push((c, i, "handoff_edit", v["revision"].as_i64().unwrap()));
            }
        }
        out
    })
    .into_iter()
    .flatten()
    .collect();
    let project = project_of(&env, "a00");
    let wt = worktree_of(&env, "a00");
    let rows = rows_of(&env, &project);
    // a document edit makes no memory row
    assert_eq!(rows.values().filter(|x| x.kind == "decision").count(), 2000);
    assert_eq!(rows.len(), 2000);
    assert_eq!(rows.values().map(|x| x.seq).collect::<BTreeSet<_>>().len(), 2000, "seq values are distinct");
    assert!(rows.values().all(|x| x.revision == 1 && x.state == "active"));
    let db = env.db();
    let (mut ids, mut revisions, mut by_revision) = (BTreeSet::new(), BTreeSet::new(), HashMap::new());
    for (c, i, tool, id) in &acked {
        let tag = format!("c{c:02} w{i:03}");
        if *tool == "decision_upsert" {
            assert!(ids.insert(*id), "id {id} answered twice");
            let row = rows.get(id).unwrap_or_else(|| panic!("row {id} missing"));
            assert_eq!(row.session, format!("a{c:02}"));
            assert_eq!((row.kind.as_str(), row.topic.as_deref()), ("decision", Some(format!("a-c{c:02}-w{i:03}").as_str())));
            assert_eq!((row.title.as_str(), row.body.as_str()), (format!("title {tag}").as_str(), format!("body {tag} text").as_str()));
        } else {
            // the revision is the edit's own: unique, recorded for this session as an agent edit, and its event key points at it
            assert!(revisions.insert(*id), "revision {id} answered twice");
            by_revision.insert(*id, tag.clone());
            let who: (String, String, String) = db
                .query_row("SELECT actor, host, session_id FROM handoff_rev WHERE work_id=(SELECT id FROM handoff WHERE worktree_id=?1) AND revision=?2", params![wt, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap_or_else(|e| panic!("acknowledged revision {id} is missing: {e}"));
            assert_eq!(who, ("agent".to_string(), "codex".to_string(), format!("a{c:02}")), "revision {id}");
            let key = membaton::policy::event_key(&format!("a-c{c:02}-w{i:03}"));
            let at: Option<i64> = db.query_row("SELECT revision FROM handoff_event WHERE worktree_id=?1 AND key=?2", params![wt, key], |r| r.get(0)).unwrap();
            assert_eq!(at, Some(*id), "the event key of {tag}");
        }
    }
    assert_eq!((ids.len(), revisions.len()), (2000, 2000));
    assert_eq!(count(&db, "SELECT count(*) FROM handoff_rev"), 2001, "one revision row per applied edit and the work's first, none lost");
    assert_eq!(count(&db, "SELECT count(*) FROM handoff_event"), 2000);
    // the document ends as the last applied edit left it: its goal, and each client's last item in the client's section
    let (rev, goal): (i64, String) = db.query_row("SELECT revision, goal FROM handoff WHERE worktree_id=?1", [&wt], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(rev, *revisions.last().unwrap());
    assert_eq!(goal, format!("goal {}", by_revision[&rev]));
    let items: BTreeSet<(String, String, String)> = {
        let mut st = db.prepare("SELECT section, text, session_id FROM handoff_item WHERE work_id=(SELECT id FROM handoff WHERE worktree_id=?1)").unwrap();
        st.query_map([&wt], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    };
    let want: BTreeSet<(String, String, String)> = (0..CLIENTS).map(|c| (SECTIONS[c % 5].to_string(), format!("item c{c:02} w199"), format!("a{c:02}"))).collect();
    assert_eq!(items, want, "one item per client, the newest");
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
    let work = begun(&env, "b00");
    const EVENTS: usize = 12;
    // even events are decisions, odd ones edits of the worktree's document (six items of `agreed` fill that section to its limit and no more);
    // every client sends every event with the same content
    let write = |e: usize, text: &str| {
        let event = format!("b-ev{e:02}");
        if e.is_multiple_of(2) {
            ("decision_upsert", dec(&format!("b-topic-{e:02}"), &format!("title {text} {e}"), &format!("body {text} {e}"), Some(&event), None))
        } else {
            ("handoff_edit", on(work, doc(Some(&format!("goal {text} {e}")), &[("agreed", &format!("agreed {text} {e}"))], &[], Some(&event))))
        }
    };
    // (event, key, replayed) per client: a decision's key is its memory id (revision 1 in every answer); an edit's key is the revision the answer
    // names, which is the edit's own only for the one client that applied it (a replay names the document's current one)
    let answers = clients(CLIENTS, |c| {
        let sid = format!("b{c:02}");
        (0..EVENTS)
            .map(|e| {
                let (tool, args) = write(e, "same");
                let v = call_ok(&env, era(c), tool, args, &sid);
                if tool == "decision_upsert" {
                    assert_eq!(v["revision"].as_i64(), Some(1));
                    (e, v["id"].as_i64().unwrap(), v["replayed"].as_bool().unwrap())
                } else {
                    (e, v["revision"].as_i64().unwrap(), !v["applied"].as_bool().unwrap())
                }
            })
            .collect::<Vec<_>>()
    });
    let project = project_of(&env, "b00");
    let wt = worktree_of(&env, "b00");
    let db = env.db();
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE project_id='{project}'")), (EVENTS / 2) as i64, "the decisions only");
    for e in 0..EVENTS {
        let got: Vec<_> = answers.iter().flatten().filter(|a| a.0 == e).collect();
        assert_eq!(got.len(), CLIENTS);
        let first: Vec<_> = got.iter().filter(|a| !a.2).collect();
        assert_eq!(first.len(), 1, "event {e}: exactly one original write");
        if e.is_multiple_of(2) {
            let id = got[0].1;
            assert!(got.iter().all(|a| a.1 == id), "event {e}: {got:?}");
            let n: i64 = db.query_row("SELECT count(*) FROM memory WHERE project_id=?1 AND event_id=?2", [&project, &format!("b-ev{e:02}")], |r| r.get(0)).unwrap();
            assert_eq!(n, 1);
            let rid: i64 = db.query_row("SELECT id FROM memory WHERE project_id=?1 AND event_id=?2", [&project, &format!("b-ev{e:02}")], |r| r.get(0)).unwrap();
            assert_eq!(rid, id);
        } else {
            // the key of the event names the revision of the one client that applied it, and that revision is the edit of exactly this event's goal
            let key = membaton::policy::event_key(&format!("b-ev{e:02}"));
            let at: Option<i64> = db.query_row("SELECT revision FROM handoff_event WHERE worktree_id=?1 AND key=?2", params![wt, key], |r| r.get(0)).unwrap();
            assert_eq!(at, Some(first[0].1), "event {e}");
            let (actor, goal_changed): (String, bool) = db.query_row("SELECT actor, goal_changed FROM handoff_rev WHERE work_id=(SELECT id FROM handoff WHERE worktree_id=?1) AND revision=?2", params![wt, first[0].1], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            assert_eq!((actor.as_str(), goal_changed), ("agent", true));
        }
    }
    // six edits made six revisions, beside the work's first, and six items, once each, whatever the number of clients that sent them
    assert_eq!(count(&db, "SELECT count(*) FROM handoff_rev"), (EVENTS / 2) as i64 + 1);
    assert_eq!(count(&db, "SELECT count(*) FROM handoff_event"), (EVENTS / 2) as i64);
    assert_eq!(count(&db, "SELECT count(*) FROM handoff_item WHERE section='agreed'"), (EVENTS / 2) as i64);
    let rev_before: i64 = db.query_row("SELECT revision FROM handoff WHERE worktree_id=?1", [&wt], |r| r.get(0)).unwrap();
    // the same event_id with different content: a conflict, no new row, no new revision
    for e in [0, 1] {
        let (tool, args) = write(e, "other");
        let (err, text) = call(&env, Era::Init, tool, args, "b00");
        assert!(err);
        // a decision names the topic's pair after the old words (table F); an edit has none
        let expected = if e == 0 {
            r#"conflict: this event_id was already used with different content {"current_revision":1,"current_state":"active"}"#.to_string()
        } else {
            "event_id was used with another edit; nothing changed".to_string()
        };
        assert_eq!(text, expected);
    }
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE project_id='{project}'")), (EVENTS / 2) as i64);
    assert_eq!(count(&db, "SELECT count(*) FROM handoff_rev"), (EVENTS / 2) as i64 + 1);
    assert_eq!(db.query_row("SELECT revision FROM handoff WHERE worktree_id=?1", [&wt], |r| r.get::<_, i64>(0)).unwrap(), rev_before);
    // the same event_id in another project writes a new row (a new revision of that project's worktree) there
    let (_t2, r2) = repo("c2b");
    codex(&env, "b-other", &r2);
    let other = project_of(&env, "b-other");
    let other_wt = worktree_of(&env, "b-other");
    assert_ne!(other, project);
    for e in [0, 1] {
        let (tool, mut args) = write(e, "same");
        // the other project has no work yet: the edit begins its own
        args.as_object_mut().unwrap().remove("work");
        let v = call_ok(&env, Era::Discover, tool, args, "b-other");
        if e == 0 {
            assert_eq!((v["replayed"].as_bool(), v["revision"].as_i64()), (Some(false), Some(1)));
        } else {
            assert_eq!(v["applied"].as_bool(), Some(true), "{v}");
        }
    }
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE project_id='{other}'")), 1);
    assert_eq!(count(&db, &format!("SELECT count(*) FROM handoff_rev WHERE work_id=(SELECT id FROM handoff WHERE worktree_id='{other_wt}')")), 1);
    assert_eq!(count(&db, &format!("SELECT count(*) FROM memory WHERE project_id='{project}'")), (EVENTS / 2) as i64);
    assert_eq!(count(&db, "SELECT count(*) FROM handoff_rev"), (EVENTS / 2) as i64 + 2);
    done("event_id", t0);
}

const STALE: &str = "conflict: the current revision is ";

/// N of "conflict: the current revision is N; read it and write again {"current_id":I,"current_revision":N,"current_state":"active"}":
/// the old words exactly, then exactly the current id, revision and state (0034 spec 2; these topics always have a live head). Anything else
/// is not a conflict here.
fn conflict_revision(text: &str) -> Option<i64> {
    let (n, pair) = text.strip_prefix(STALE)?.split_once("; read it and write again ")?;
    let n: i64 = n.parse().ok()?;
    let id = serde_json::from_str::<Value>(pair).ok()?["current_id"].as_i64()?;
    (pair == format!(r#"{{"current_id":{id},"current_revision":{n},"current_state":"active"}}"#)).then_some(n)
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
        assert_eq!(text, format!(r#"conflict: the current revision is 3; read it and write again {{"current_id":{},"current_revision":3,"current_state":"active"}}"#, before.0));
        assert_eq!(chain(&env, &project, "shared-det").len(), 3);
        assert_eq!(head(&env), before);
    }

    // (ii) without expected_revision. Every session began before the topic had an item and none was given one, so the first writer alone
    // replaces its own item; the first write of another session is stored beside it, and from then on every unverified write is refused
    let runs = clients(CLIENTS, |c| {
        let sid = format!("s{c:02}");
        (0..10).map(|k| (sid.clone(), call(&env, era(c), "decision_upsert", dec("shared-b", &format!("title c{c:02} k{k}"), &format!("body c{c:02} k{k}"), None, None), &sid))).collect::<Vec<_>>()
    });
    // the two live rows: (id, aside, revision, session, the row it names)
    let pair: Vec<(i64, i64, i64, String, i64)> = env
        .db()
        .prepare("SELECT id, aside, revision, session_id, conflict_id FROM memory WHERE project_id=?1 AND topic_key='shared-b' AND state='active' ORDER BY aside")
        .unwrap()
        .query_map([&project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let [(head, 0, m1, first, c1), (beside, 1, m2, second, c2)] = pair.as_slice() else { panic!("one active item and one beside it: {pair:?}") };
    assert_eq!((c1, c2), (beside, head), "each names the other");
    assert!(first != second && *m2 == m1 + 1, "{pair:?}");
    let refusal = format!("conflict: ids {head} and {beside} disagree; only a write with the user's words or the CLI replaces both");
    let (mut revs, mut refused) = (Vec::new(), 0);
    for (sid, (err, text)) in runs.iter().flatten() {
        if *err {
            assert_eq!(text, &refusal, "{sid}");
            refused += 1;
        } else {
            let v: Value = serde_json::from_str(text).unwrap();
            let (id, revision) = (v["id"].as_i64().unwrap(), v["revision"].as_i64().unwrap());
            if id == *beside {
                assert_eq!((sid, v["conflicts_with"].as_i64()), (second, Some(*head)), "{v}");
            } else {
                assert_eq!(sid, first, "only the first writer replaces: {v}");
            }
            revs.push(revision);
        }
    }
    revs.sort_unstable();
    assert_eq!(revs, (1..=*m2).collect::<Vec<_>>());
    assert_eq!(refused + revs.len(), 200);
    let ch = chain(&env, &project, "shared-b");
    assert_eq!(ch.iter().map(|c| c.0).collect::<Vec<_>>(), revs);
    assert_eq!(ch.iter().filter(|c| c.1 == "active").count(), 2);
    eprintln!("M3 same-topic (ii): {} stored, {refused} refused with both ids", revs.len());
    done("same-topic", t0);
}

/// 0034 spec 11: the reads that gained work, at 10,000 items of one project, beside writing clients. The items are stored as rows: 10,000
/// tool calls would measure the seeding.
#[cfg(debug_assertions)]
#[test]
#[ignore = "0034 load test: cargo test --test concurrency ten_thousand_items -- --ignored --nocapture"]
fn ten_thousand_items_answer_four_wordings_and_record_handoff_entries_beside_writing_clients() {
    const ITEMS: usize = 10_000;
    const ROUNDS: usize = 5;
    let _g = serial();
    let t0 = Instant::now();
    let env = Env::start_with(limits());
    let (_t, r) = repo("c-items");
    for c in 0..CLIENTS {
        codex(&env, &format!("w{c:02}"), &r);
    }
    codex(&env, "reader", &r);
    let (project, wt) = (project_of(&env, "reader"), worktree_of(&env, "reader"));
    let now = membaton::policy::wall_ms();
    let title = |i: usize| format!("report order {}", word(i));
    let mut db = env.db();
    let tx = db.transaction().unwrap();
    let base: i64 = tx.query_row("SELECT CAST(v AS INTEGER) FROM meta WHERE k='next_seq'", [], |r| r.get(0)).unwrap();
    {
        let mut insert = tx
            .prepare(
                "INSERT INTO memory(seq, project_id, kind, topic_key, title, body, words, norm_text, fts_text, trust, revision, chain_created_ms,
                   host, occurred_ms, verified_ms, created_ms, expires_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'agent', 1, ?10, 'codex', ?10, ?10, ?10, ?11)",
            )
            .unwrap();
        for i in 0..ITEMS {
            let kind = ["decision", "fact", "lesson", "reference"][i % 4];
            let topic = (kind == "decision").then(|| format!("seed-{i}"));
            let (title, body, words) = (title(i), format!("the report order stays total descending in run {}", word(i)), "보고 순서 sorting");
            let (norm, fts) = membaton::search::index_row(&title, &format!("{body}\n{words}"));
            insert.execute(params![base + i as i64, project, kind, topic, title, body, words, norm, fts, now, now + 90 * membaton::policy::DAY]).unwrap();
        }
    }
    tx.execute("UPDATE meta SET v = ?1 WHERE k='next_seq'", [base + ITEMS as i64]).unwrap();
    tx.commit().unwrap();
    eprintln!("0034 load: {ITEMS} items stored in {:?}", t0.elapsed());
    let id_of = |i: usize| -> i64 { db.query_row("SELECT id FROM memory WHERE project_id=?1 AND title=?2", params![project, title(i)], |r| r.get(0)).unwrap() };

    let work = begun(&env, "reader");
    let (stop, written) = (AtomicBool::new(false), AtomicUsize::new(0));
    std::thread::scope(|sc| {
        let _stop = SetOnDrop(&stop);
        for c in 0..CLIENTS {
            let (env, stop, written) = (&env, &stop, &written);
            sc.spawn(move || {
                let _stop = OnPanic(stop);
                let sid = format!("w{c:02}");
                let mut i = 0;
                while !stop.load(Ordering::SeqCst) {
                    let tag = format!("c{c:02} i{i:05}");
                    if i % 2 == 0 {
                        call_ok(env, era(c), "decision_upsert", dec(&format!("w-{c:02}-{i:05}"), &format!("title {tag}"), &format!("body {tag}"), None, None), &sid);
                    } else {
                        call_ok(env, era(c), "handoff_edit", on(work, doc(Some(&format!("goal {tag}")), &[], &[], None)), &sid);
                    }
                    written.fetch_add(1, Ordering::SeqCst);
                    i += 1;
                }
            });
        }
        let until = Instant::now() + CALL_TIMEOUT;
        while written.load(Ordering::SeqCst) < CLIENTS {
            assert!(Instant::now() < until && !stop.load(Ordering::SeqCst), "the writers did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        eprintln!("0034 load: every writer answered once by {:?}", t0.elapsed());
        let mut mine: Vec<i64> = Vec::new();
        for k in 0..ROUNDS {
            let before = written.load(Ordering::SeqCst);
            let t = Instant::now();
            let hits = call_ok(&env, Era::Init, "memory_recall", json!({"query": "report order", "also": ["total descending", "보고 순서", word(4321 + k)], "limit": 10}), "reader");
            let recall = t.elapsed();
            let hits = hits.as_array().unwrap();
            assert_eq!((hits.len(), hits.last().unwrap()["more"].as_bool()), (10, Some(true)), "{hits:?}");
            // one entry equal to an item's title, one that names an item by its mark
            let (equal, marked) = (id_of(1000 + k), id_of(2000 + k));
            let (text, note) = (title(1000 + k), format!("check run {} again", word(2000 + k)));
            let mark = format!("mem:{marked} {note}");
            let t = Instant::now();
            let v = call_ok(&env, Era::Init, "handoff_edit", doc(None, &[("open", &text), ("next", &mark)], &mine, None), "reader");
            let edit = t.elapsed();
            let document = v["document"].as_str().unwrap_or_else(|| panic!("{v}"));
            mine = [&text, &note].map(|t| item_id(document, t).unwrap_or_else(|| panic!("{t} is not in the answered document: {v}"))).to_vec();
            let db = env.db();
            for (entry, item) in mine.iter().zip([equal, marked]) {
                let recorded: Option<i64> = db.query_row("SELECT source_memory_id FROM handoff_item WHERE work_id=(SELECT id FROM handoff WHERE worktree_id=?1) AND id=?2", params![wt, entry], |r| r.get(0)).unwrap();
                assert_eq!(recorded, Some(item), "round {k}: entry {entry}");
            }
            // 0088: an entry that a summary wrote with an item goes with its correction, for which every live item is compared with it
            let copied = id_of(3000 + k);
            let body = |day: &str| format!("overdue parcels are fetched by the courier on {day}, round {k}");
            let said = format!("the courier fetches overdue parcels on monday, round {k}: parcels overdue are fetched");
            {
                let mut db = env.db();
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
                let n: i64 = tx.query_row("SELECT CAST(v AS INTEGER) FROM meta WHERE k='next_seq'", [], |r| r.get(0)).unwrap();
                tx.execute("UPDATE meta SET v=?1 WHERE k='next_seq'", [n + 2]).unwrap();
                tx.execute("UPDATE memory SET by_summary=1, session_id='sum', body=?2 WHERE id=?1", params![copied, body("monday")]).unwrap();
                tx.execute("INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, at_ms) SELECT id, ?2, 'summarizer', 'codex', 'sum', ?3 FROM handoff WHERE worktree_id=?1", params![wt, n, now]).unwrap();
                tx.execute(
                    "INSERT INTO handoff_item(id, work_id, section, text, host, session_id, written_ms, basis) SELECT ?2, id, 'agreed', ?3, 'codex', 'sum', ?4, 'agent' FROM handoff WHERE worktree_id=?1",
                    params![wt, n + 1, said, now],
                )
                .unwrap();
                tx.commit().unwrap();
            }
            let count = || -> i64 { env.db().query_row("SELECT count(*) FROM handoff_item WHERE text=?1", [&said], |r| r.get(0)).unwrap() };
            assert_eq!(count(), 1);
            let t = Instant::now();
            call_ok(&env, Era::Init, "decision_upsert", json!({"id": copied, "title": title(3000 + k), "body": body("tuesday"), "words": ""}), "reader");
            let correction = t.elapsed();
            assert_eq!(count(), 0, "round {k}: the copy stayed");
            eprintln!("0088 load, round {k}: a correction with a copy among {ITEMS} items {correction:?}");
            eprintln!("0034 load, round {k}: recall of four wordings {recall:?}, handoff_edit {edit:?}, {} writes meanwhile", written.load(Ordering::SeqCst) - before);
        }
    });
    eprintln!("0034 load: {} writes in all", written.load(Ordering::SeqCst));
    done("10000 items", t0);
}

/// An acknowledged write: `id` is a decision's memory id, or the revision a `handoff_edit` made.
struct Acked {
    tool: &'static str,
    args: Value,
    id: i64,
    session: String,
}

fn kill(env: &Env) {
    // Env holds the daemon's Child, so its pid is not reused while this handle opens and ends it
    let p = membaton::proc::Process::open_to_end(env.pid()).expect("the daemon's process");
    assert!(p.end(), "the daemon's process could not be ended");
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
    let work = begun(&env, "k00");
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
                                ("handoff_edit", on(work, doc(Some(&format!("goal {tag}")), &[], &[], Some(&event))))
                            };
                            let t = Instant::now();
                            inflight_n.fetch_add(1, Ordering::SeqCst);
                            let res = env.try_call(CALL_TIMEOUT, era(c), tool, args.clone(), &sid);
                            SLOWEST_MS.fetch_max(t.elapsed().as_millis() as u64, Ordering::SeqCst);
                            inflight_n.fetch_sub(1, Ordering::SeqCst);
                            match res {
                                Ok((false, text)) => {
                                    let v = serde_json::from_str::<Value>(&text).unwrap();
                                    let id = if tool == "decision_upsert" { v["id"].as_i64().unwrap() } else { v["revision"].as_i64().unwrap() };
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
            let wt = worktree_of(&env, "k00");
            for a in &all {
                if a.tool == "decision_upsert" {
                    let (sid, kind, title, event): (String, String, String, String) =
                        st.query_row([a.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap_or_else(|e| panic!("acknowledged write {} is missing: {e}", a.id));
                    assert_eq!((sid.as_str(), kind.as_str(), title.as_str(), event.as_str()), (a.session.as_str(), "decision", a.args["title"].as_str().unwrap(), a.args["event_id"].as_str().unwrap()));
                } else {
                    // an acknowledged edit is a revision row of its session and its event key names it: both committed before the answer
                    let who: (String, String) = db
                        .query_row("SELECT actor, session_id FROM handoff_rev WHERE work_id=(SELECT id FROM handoff WHERE worktree_id=?1) AND revision=?2", params![wt, a.id], |r| Ok((r.get(0)?, r.get(1)?)))
                        .unwrap_or_else(|e| panic!("acknowledged revision {} is missing: {e}", a.id));
                    assert_eq!((who.0.as_str(), who.1.as_str()), ("agent", a.session.as_str()));
                    let key = membaton::policy::event_key(a.args["event_id"].as_str().unwrap());
                    let at: Option<i64> = db.query_row("SELECT revision FROM handoff_event WHERE worktree_id=?1 AND key=?2", params![wt, key], |r| r.get(0)).unwrap();
                    assert_eq!(at, Some(a.id), "the event key of revision {}", a.id);
                }
            }
            // the document row and its newest revision row were committed together
            let (doc_rev, newest): (i64, i64) = db.query_row("SELECT (SELECT revision FROM handoff WHERE worktree_id=?1), (SELECT max(revision) FROM handoff_rev WHERE work_id=(SELECT id FROM handoff WHERE worktree_id=?1))", [&wt], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            assert_eq!(doc_rev, newest);
            assert!(all.iter().filter(|a| a.tool == "handoff_edit").all(|a| a.id <= doc_rev));
        }

        // restart on the same home and port
        let up = match env.restart() {
            Ok(d) => d,
            Err(e) => panic!("M3 restart after kill round {round} failed: {e}"),
        };
        eprintln!("M3 restart round {round}: {up:?}");
        // recall finds a decision by a word unique to it (the last acknowledged), a retransmission replays it
        let a = all.iter().rev().find(|a| a.tool == "decision_upsert").unwrap();
        let w = a.args["title"].as_str().unwrap().split(' ').next_back().unwrap();
        let hits = call_ok(&env, Era::Init, "memory_recall", json!({"query": w, "limit": 10}), "k00");
        assert!(hits.as_array().unwrap().iter().any(|h| h["id"] == a.id), "recall {w}: {hits}");
        let v = call_ok(&env, Era::Discover, a.tool, a.args.clone(), &a.session);
        assert_eq!((v["id"].as_i64(), v["replayed"].as_bool()), (Some(a.id), Some(true)), "{v}");
        // a retransmitted edit changes nothing: its event key is known, so the answer is a replay of the document as it stands
        let a = all.iter().rev().find(|a| a.tool == "handoff_edit").unwrap();
        let revision_before = count(&env.db(), "SELECT revision FROM handoff");
        let v = call_ok(&env, Era::Discover, a.tool, a.args.clone(), &a.session);
        assert_eq!((v["applied"].as_bool(), v["revision"].as_i64()), (Some(false), Some(revision_before)), "{v}");
        assert_eq!(count(&env.db(), "SELECT revision FROM handoff"), revision_before);
        // an edit after the restart applies
        let v = call_ok(&env, Era::Init, "handoff_edit", on(work, doc(Some(&format!("goal after restart {round}")), &[], &[], Some(&format!("d{round}-post")))), "k01");
        assert_eq!(v["applied"].as_bool(), Some(true), "{v}");
    }
    done("taskkill", t0);
}

// ---- 0005 L7: the tick on a shared in-process Core beside 20 clients ----

use membaton::core::Core;
use membaton::hook::HookRequest;
use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
use membaton::policy::{self, Origin, Outcome, PruneOutcome, Trust};
use membaton::scope::Host;
use membaton::search::{self as msearch, Params};
use membaton::settings::{Cap, Settings};
use std::sync::Arc;

/// The in-process fake still scripts its answers in the retired checkpoint shape (changed, why, verified, open, next); the summarizer now reads the edit of the
/// handoff document (skip, goal, goal_done, add{changed, agreed, tried, open, next}, remove, conflicts). This puts a scripted answer of the old shape into the new one (why
/// becomes one agreed item, verified the tried items) and leaves any other text as it is (the same adapter as tests/suite/digest.rs).
#[cfg(debug_assertions)]
fn reshape(text: &str) -> String {
    let Ok(Value::Object(mut o)) = serde_json::from_str::<Value>(text) else { return text.to_string() };
    if o.contains_key("add") || !o.contains_key("changed") {
        return text.to_string();
    }
    let why = o.remove("why").and_then(|w| w.as_str().map(str::to_string)).filter(|w| !w.is_empty());
    let take = |o: &mut serde_json::Map<String, Value>, k: &str| o.remove(k).unwrap_or(json!([]));
    let add = json!({"changed": take(&mut o, "changed"), "agreed": why.map_or_else(Vec::new, |w| vec![w]), "tried": take(&mut o, "verified"), "open": take(&mut o, "open"), "next": take(&mut o, "next")});
    o.remove("decisions");
    o.insert("add".into(), add);
    o.insert("goal_done".into(), json!(false));
    o.insert("remove".into(), json!([]));
    Value::Object(o).to_string()
}

/// The fake backend as the summarizer's backend, answering in the shape of the document edit.
#[cfg(debug_assertions)]
struct Doc(Arc<membaton::summarizer::backend::fake::Fake>);

#[cfg(debug_assertions)]
impl membaton::summarizer::backend::Backend for Doc {
    fn call(&self, req: &membaton::summarizer::backend::Request) -> membaton::summarizer::backend::Reply {
        let mut r = membaton::summarizer::backend::Backend::call(&*self.0, req);
        if let Ok(a) = &mut r.result {
            a.text = common::current_shape(&reshape(&a.text), req.input);
        }
        r
    }
}

/// A shared `Core` on a test home (no daemon), 20 registered Codex sessions in a real repository, and `seed` live
/// rows of old checkpoints (the retired kind that stays in a database until it expires) in another project that a test makes due.
struct L7 {
    core: Arc<Core>,
    mh: daemon::Home,
    s: Settings,
    r: PathBuf,
    seeds: Vec<i64>,
    /// The revisions the clients' document edits made.
    revisions: Mutex<Vec<i64>>,
    /// Client iterations finished.
    progress: AtomicUsize,
    _dirs: (TempDir, TempDir),
}

impl L7 {
    fn new(tag: &str, seed: usize) -> L7 {
        let s = Settings { decisions_per_project: Cap::Limit(100_000), ..Settings::default() };
        L7::with(tag, seed, s)
    }

    fn with(tag: &str, seed: usize, s: Settings) -> L7 {
        let home = TempDir::new(tag);
        let (t, r) = repo(tag);
        // git's 20-s test limit: these runs do not exercise it, and each tick clears the scope cache (0016 P0 row 7), so the
        // next hooks of all 20 clients look their folder up again at once
        // shared, as the daemon holds it: a start then runs its catch-up
        let core = Core::open(home.path(), "t".repeat(64), s.clone(), common::loaded_git("git"), home.path().join("user")).unwrap().shared();
        let mh = daemon::Home { dir: home.path().to_path_buf(), test: true };
        let mut l = L7 { core, mh, s, r, seeds: Vec::new(), revisions: Mutex::new(Vec::new()), progress: AtomicUsize::new(0), _dirs: (home, t) };
        for c in 0..CLIENTS {
            l.hook(&format!("t{c:02}"), "session-start", &|| {});
        }
        let now = policy::wall_ms();
        // old checkpoint rows as a migrated database holds them; nothing writes one any more
        l.seeds = (0..seed)
            .map(|i| {
                let goal = format!("seed {}", word(i));
                Legacy { project: "seed-p", worktree: "seed-w", ..Legacy::new("seed", &goal, &[]) }.seed(&l.core.conn(), now)
            })
            .collect();
        l
    }

    /// One hook call that must answer without a log line: its start, the call's start and its end. `started` runs right
    /// after the start is taken (a test's sync wait there is not the hook's latency, which runs from the call's start).
    fn hook(&self, sid: &str, event: &str, started: &(dyn Fn() + Sync)) -> (Instant, Instant, Instant) {
        let req = HookRequest { host: "codex".into(), event: event.into(), session_id: sid.into(), cwd: self.r.to_string_lossy().into(), ..HookRequest::default() };
        let t = Instant::now();
        started();
        let call = Instant::now();
        let resp = self.core.hook(Host::Codex, &req);
        assert!(resp.log.is_none(), "{event} by {sid}: {:?}", resp.log);
        (t, call, Instant::now())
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
    /// a decision write and a recall that finds it, or an edit of the worktree's document). Every prompt hook's start and end. `gate` runs before each
    /// prompt hook, `started` right after its start is taken.
    fn clients(&self, gate: &(dyn Fn() + Sync), started: &(dyn Fn() + Sync)) -> Vec<(Instant, Instant, Instant)> {
        clients(CLIENTS, |c| {
            let sid = format!("t{c:02}");
            let mut hooks = Vec::new();
            for i in 0..100usize {
                gate();
                hooks.push(self.hook(&sid, "prompt", started));
                let t = Instant::now();
                let core = &self.core;
                let ses = core.bind(None, Some(&sid)).unwrap();
                let git = core.git_state(&ses).unwrap();
                let o = Origin { project_id: &ses.project_id, worktree_id: &ses.worktree_id, host: "codex", session_id: Some(&sid), trust: Trust::Agent, git: &git, daemon_token: Some(&core.token), language: None };
                let tag = format!("c{c:02} i{i:03} {}", word(c * 1000 + i));
                if i.is_multiple_of(2) {
                    let d = policy::DecisionInput { topic_key: &format!("l7-{c:02}-{i:03}"), title: &format!("title {tag}"), body: "body", evidence: None, expected_revision: None, event_id: None };
                    let out = policy::write_decision(&mut core.conn(), &o, &d, &self.s, policy::wall_ms()).unwrap();
                    let Outcome::Written { id, .. } = out else { panic!("{tag}: {out:?}") };
                    let conn = core.conn();
                    let n = policy::clock(&conn, policy::wall_ms()).unwrap().now;
                    let hits = msearch::search(&conn, &word(c * 1000 + i), &Params { project_id: &ses.project_id, now_ms: n, limit: 5 }).unwrap();
                    drop(conn);
                    assert!(hits.iter().any(|h| h.id == id), "recall {tag}");
                } else {
                    // the clients share one worktree: every edit changes the goal, so each applies as a revision of its own
                    let who = Who { actor: Actor::Agent, host: "codex", session: Some(&sid) };
                    let goal = format!("goal {tag}");
                    let e = Edit { goal: Some(&goal), add: vec![], remove: vec![], event_id: None };
                    let ctx = Ctx { token: Some(&core.token), language: None, retention_ms: policy::ms(self.s.retention_checkpoint) };
                    match handoff::edit(&mut core.conn(), &ses.project_id, &ses.worktree_id, &who, &e, &ctx, policy::wall_ms()).unwrap().outcome {
                        handoff::Outcome::Applied { revision } => self.revisions.lock().unwrap().push(revision),
                        o => panic!("{tag}: {o:?}"),
                    }
                }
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
        assert_eq!(n("SELECT count(*) FROM memory WHERE project_id<>'seed-p'"), (CLIENTS * 50) as i64, "every client decision is kept");
        // and every client edit: a revision row each, all different, and the document stands at the newest
        let revisions = self.revisions.lock().unwrap().clone();
        assert_eq!(revisions.len(), CLIENTS * 50);
        assert_eq!(revisions.iter().collect::<BTreeSet<_>>().len(), CLIENTS * 50, "no revision twice");
        assert_eq!(n("SELECT count(*) FROM handoff_rev"), (CLIENTS * 50) as i64, "every client edit is kept");
        assert_eq!(n("SELECT revision FROM handoff"), *revisions.iter().max().unwrap());
        let ic: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(ic, "ok");
        let log = std::fs::read_to_string(self.mh.dir.join("logs").join("hook.log")).unwrap_or_default();
        assert!(!log.contains("failed") && !log.contains("incomplete"), "{log}");
    }
}

/// Sets its flag when dropped, so a ticker ends also when the clients panic (else the scope waits for it forever).
struct SetOnDrop<'a>(&'a AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Sets its flag only when its thread is unwinding from a panic: the other loops then end at once instead of waiting out their bounds.
struct OnPanic<'a>(&'a AtomicBool);

impl Drop for OnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, Ordering::SeqCst);
        }
    }
}

/// The longest hook call (from the call's start, so no test sync wait counts).
fn slowest(hooks: &[(Instant, Instant, Instant)]) -> Duration {
    hooks.iter().map(|(_, call, end)| *end - *call).max().unwrap_or_default()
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
        let hooks = {
            let _stop = SetOnDrop(&stop);
            l.clients(&|| {}, &|| {})
        };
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
    // reading: "partway" is once the clients have finished half their iterations
    const HALF: usize = CLIENTS * 50;
    // stop: the clients ended (set on any end); open: clients may pass the mark; ticking: the tick begins (open and
    // ticking are also set on the ticker's end, so no client waits for a dead ticker); entered: hooks started once open
    let (stop, open, ticking) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false));
    let entered = AtomicUsize::new(0);
    let (hooks, ticked) = std::thread::scope(|sc| {
        let ticker = sc.spawn(|| {
            let (_open, _ticking) = (SetOnDrop(&open), SetOnDrop(&ticking));
            while l.progress.load(Ordering::SeqCst) < HALF {
                // the clients ended: a panic, unless they reached the mark after the check above
                if stop.load(Ordering::SeqCst) && l.progress.load(Ordering::SeqCst) < HALF {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            l.expire(&l.seeds[..DUE]);
            open.store(true, Ordering::SeqCst);
            // the tick begins only once a hook has started; that hook waits for the tick, so it spans the tick's start
            while entered.load(Ordering::SeqCst) == 0 {
                // the clients ended: a panic, unless a hook entered after the check above
                if stop.load(Ordering::SeqCst) && entered.load(Ordering::SeqCst) == 0 {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let from = Instant::now();
            ticking.store(true, Ordering::SeqCst);
            let deleted = l.tick();
            Some((from, Instant::now(), deleted))
        });
        // past the mark, clients wait at the gate until the window opens (or the ticker ended)
        let gate = || {
            if l.progress.load(Ordering::SeqCst) >= HALF {
                while !open.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        };
        // the first hook started once open stays running (its start taken) until the tick begins, within 60 s
        let started = || {
            if open.load(Ordering::SeqCst) && entered.fetch_add(1, Ordering::SeqCst) == 0 {
                let until = Instant::now() + Duration::from_secs(60);
                while !ticking.load(Ordering::SeqCst) {
                    assert!(Instant::now() < until, "the tick did not begin within 60 s");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        };
        let hooks = {
            let _stop = SetOnDrop(&stop);
            l.clients(&gate, &started)
        };
        (hooks, ticker.join().unwrap())
    });
    let (from, to, deleted) = ticked.expect("the tick ran");
    l.check(DUE, deleted);
    let overlap: Vec<_> = hooks.iter().copied().filter(|(a, _, b)| *a < to && *b > from).collect();
    let hs = slowest(&hooks);
    eprintln!(
        "M3 L7b: slowest prompt hook {hs:?}; slowest overlapping the tick {:?} ({} overlapped); tick {:?}, {deleted} rows deleted; {} prompt hooks",
        slowest(&overlap),
        overlap.len(),
        to - from,
        hooks.len()
    );
    assert!(!overlap.is_empty(), "a prompt hook ran inside the tick window");
    assert!(hs < Duration::from_secs(30), "a hook waited {hs:?}");
    done("L7b tick", t0);
}


// ---- 0012 P7: the lineage load tests (0012 spec 8, the load bounds of spec 9) ----

use membaton::policy::{DecisionInput, ForgetOutcome, RestoreOutcome, Target};
use membaton::settings::Loaded;
use rusqlite::{Connection, named_params, params};

const MAIN: usize = 2000;
const MERGED: usize = MAIN / 10;
const DECISIONS: usize = MAIN / 50;
/// Spec 9: per forget, restore or purge call, and per eligibility check, in a debug build.
const OP_MS: f64 = 2000.0;
const ELIGIBLE_MS: f64 = 100.0;

/// One row of the P7 lineage, in write order: main row i, merged row k, or the decision of topic j.
enum Node<'a> {
    Main(usize, &'a [i64]),
    Merged(usize, &'a [i64]),
    Decision(usize),
}

/// Ids by number: main[i - 1] is main row i, merged[k - 1] merged row k, decisions[j - 1] the decision of topic j.
struct Lineage {
    main: Vec<i64>,
    merged: Vec<i64>,
    decisions: Vec<i64>,
}

impl Lineage {
    /// Main rows a to b.
    fn main(&self, a: usize, b: usize) -> Vec<i64> {
        self.main[a - 1..b].to_vec()
    }
}

/// Plan P7(a): each main row has the previous as direct source; every 10th also merged row i/10 (a lineage of 200,
/// each with the previous), every 50th also the decision of a topic of its own. Merged row k and decision j are written
/// just before the main row that takes them.
fn lineage(mut put: impl FnMut(Node) -> i64) -> Lineage {
    let mut l = Lineage { main: vec![], merged: vec![], decisions: vec![] };
    for i in 1..=MAIN {
        let mut src: Vec<i64> = l.main.last().copied().into_iter().collect();
        if i % 10 == 0 {
            let prev: Vec<i64> = l.merged.last().copied().into_iter().collect();
            l.merged.push(put(Node::Merged(i / 10, &prev)));
            src.push(*l.merged.last().unwrap());
        }
        if i % 50 == 0 {
            l.decisions.push(put(Node::Decision(i / 50)));
            src.push(*l.decisions.last().unwrap());
        }
        l.main.push(put(Node::Main(i, &src)));
    }
    l
}

fn topic(j: usize) -> String {
    format!("lt-{j:02}")
}

/// Two sessions, one per host, take turns.
fn host_of(n: usize) -> (&'static str, &'static str) {
    if n % 2 == 1 { ("claude", "sa") } else { ("codex", "sb") }
}

fn wide() -> Settings {
    Settings { decisions_per_project: Cap::Limit(100_000), ..Settings::default() }
}

/// An old checkpoint row (the retired kind, which stays in a database) of worktree `wt`, written by the session of `host_of(k)` at T0, with exactly these
/// direct sources (the retired write path stored direct sources only: reach is recursive). The shared fixture `Legacy` also copies each source's own rows,
/// which is the schema 4 closure shape that `cp4` builds; the lineage here is the one after 0012, so the rows are added by hand.
fn old_checkpoint(c: &Connection, wt: &str, name: &str, k: usize, src: &[i64]) -> i64 {
    let (host, sid) = host_of(k);
    let goal = format!("{name} {k}");
    let id = Legacy { worktree: wt, host, ..Legacy::new(sid, &goal, &[]) }.seed(c, T0);
    for s in src {
        c.execute("INSERT INTO memory_source SELECT ?1, id, topic_key, title FROM memory WHERE id=?2 ON CONFLICT DO NOTHING", [id, *s]).unwrap();
    }
    id
}

/// A database with the lineage in place at T0 (the decisions through the policy's write path, the checkpoints as old rows); the connection closes first.
struct Fx {
    c: Connection,
    l: Lineage,
    _dir: TempDir,
}

fn written_lineage(tag: &str) -> Fx {
    let dir = TempDir::new(tag);
    let mut c = membaton::db::open(&dir.path().join("m.db")).unwrap();
    policy::clock(&c, T0).unwrap();
    let (s, g) = (wide(), gs("main", Some('a')));
    let t = Instant::now();
    let l = lineage(|n| {
        let (wt, name, k, src) = match n {
            Node::Main(i, src) => ("w", "main", i, src),
            Node::Merged(k, src) => ("w2", "merged", k, src),
            Node::Decision(j) => {
                let (host, sid) = host_of(j);
                let o = Origin { project_id: "p", worktree_id: "w", host, session_id: Some(sid), trust: Trust::Agent, git: &g, daemon_token: None, language: None };
                let d = DecisionInput { topic_key: &topic(j), title: &format!("decision {j}"), body: "body", evidence: None, expected_revision: None, event_id: None };
                return written(policy::write_decision(&mut c, &o, &d, &s, T0).unwrap()).0;
            }
        };
        old_checkpoint(&c, wt, name, k, src)
    });
    let rows = count(&c, "SELECT count(*) FROM memory_source");
    eprintln!("0012 P7 {tag}: lineage written in {:.1} s: {} memory rows, {rows} memory_source rows", t.elapsed().as_secs_f64(), count(&c, "SELECT count(*) FROM memory"));
    assert_eq!(rows as usize, (MAIN - 1) + MERGED + DECISIONS + (MERGED - 1), "one row per direct source");
    Fx { c, l, _dir: dir }
}

/// Runs f, prints its time and asserts the bound.
fn timed<T>(what: &str, limit_ms: f64, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let v = f();
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    eprintln!("0012 P7 {what}: {ms:.1} ms");
    assert!(ms <= limit_ms, "{what} took {ms:.1} ms, over {limit_ms} ms");
    v
}

/// A two-step forget by the CLI: the plan, then the confirmed forget, each timed. Returns the others and the root.
fn forget_two_step(c: &mut Connection, t: Target, w: i64, what: &str) -> (Vec<i64>, i64) {
    let s = wide();
    let (others, token) = match timed(&format!("forget {what}, plan"), OP_MS, || policy::forget(c, "p", t, Trust::User, None, &s, w).unwrap()) {
        ForgetOutcome::Plan { others, token, changed: false } => (others, token),
        o => panic!("forget {what}: {o:?}"),
    };
    match timed(&format!("forget {what}, confirmed"), OP_MS, || policy::forget(c, "p", t, Trust::User, Some(&token), &s, w).unwrap()) {
        ForgetOutcome::Done { root_id, cascade, superseded, .. } => {
            assert!(superseded.is_empty());
            assert_eq!(cascade.iter().map(|x| x.0).collect::<Vec<_>>(), others, "forget {what} marks what its plan listed");
            (others, root_id)
        }
        o => panic!("forget {what}: {o:?}"),
    }
}

/// A timed restore by root; the restored ids, ascending.
fn restore_root(c: &mut Connection, root: i64, w: i64, what: &str) -> Vec<i64> {
    match timed(&format!("restore {what}"), OP_MS, || policy::restore(c, "p", root, &wide(), w).unwrap()) {
        RestoreOutcome::Restored(mut ids) => {
            ids.sort_unstable();
            ids
        }
        o => panic!("restore {what}: {o:?}"),
    }
}

fn eligible(c: &Connection, id: i64, what: &str) -> bool {
    timed(&format!("eligibility of {what}"), ELIGIBLE_MS, || policy::eligible_source(c, "p", id).unwrap().is_some())
}

fn id_set(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

/// Rows of ids that meet cond.
fn rows_where(c: &Connection, ids: &[i64], cond: &str) -> usize {
    count(c, &format!("SELECT count(*) FROM memory WHERE id IN ({}) AND {cond}", id_set(ids))) as usize
}

fn sorted(mut v: Vec<i64>) -> Vec<i64> {
    v.sort_unstable();
    v
}

fn up(c: &Connection, x: i64) -> BTreeSet<i64> {
    let mut st = c.prepare_cached(&format!("{} SELECT up.id FROM up JOIN memory m ON m.id = up.id", membaton::db::ANCESTORS)).unwrap();
    st.query_map(named_params! {":id": x}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn topic_down(c: &Connection, t: &str) -> BTreeSet<i64> {
    let mut st = c.prepare_cached(&format!("{} SELECT id FROM down", membaton::db::DESCENDANTS)).unwrap();
    st.query_map(named_params! {":ids": "[]", ":topic": t}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn held(c: &Connection, x: i64) -> Vec<i64> {
    let mut st = c.prepare_cached("SELECT source_id FROM memory_source WHERE memory_id=?1 ORDER BY source_id").unwrap();
    st.query_map([x], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// The ids of x's ghosts (rows naming a missing source, without a topic), ascending.
fn ghosts(c: &Connection, x: i64) -> Vec<i64> {
    let mut st = c
        .prepare_cached(
            "SELECT source_id FROM memory_source s WHERE memory_id=?1 AND source_topic IS NULL
               AND NOT EXISTS(SELECT 1 FROM memory m WHERE m.id = s.source_id) ORDER BY source_id",
        )
        .unwrap();
    st.query_map([x], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// The bound of spec 3 and spec 9 over every checkpoint: at most 3 rows naming an existing source without a topic
/// (rows with a topic are its anchors, existing decision or not), at most 10 ghosts, one missing-source anchor per topic.
/// The maxima per checkpoint: [plain rows, ghosts, missing anchors, rows naming existing decisions, all rows].
fn bound(c: &Connection) -> [i64; 5] {
    let mut st = c
        .prepare_cached(
            "SELECT s.memory_id, sum(m.id IS NOT NULL AND s.source_topic IS NULL), sum(m.id IS NULL AND s.source_topic IS NULL),
               sum(m.id IS NULL AND s.source_topic IS NOT NULL), count(DISTINCT CASE WHEN m.id IS NULL THEN s.source_topic END),
               sum(m.id IS NOT NULL AND s.source_topic IS NOT NULL), count(*)
             FROM memory_source s LEFT JOIN memory m ON m.id = s.source_id GROUP BY s.memory_id",
        )
        .unwrap();
    let mut max = [0i64; 5];
    for r in st.query_map([], |r| Ok([r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?])).unwrap() {
        let [x, plain, ghosts, anchors, anchor_topics, decisions, all] = r.unwrap();
        assert!(plain <= 3, "checkpoint {x} holds {plain} rows besides its ghosts and anchors");
        assert!(ghosts <= 10, "checkpoint {x} holds {ghosts} ghosts");
        assert_eq!(anchors, anchor_topics, "checkpoint {x}: one missing-source anchor per topic");
        for (m, v) in max.iter_mut().zip([plain, ghosts, anchors, decisions, all]) {
            *m = (*m).max(v);
        }
    }
    max
}

fn loaded() -> Loaded {
    Loaded { settings: wide(), errors: vec![], warnings: vec![] }
}

fn prune_at(c: &mut Connection, w: i64) -> usize {
    walk(c, w);
    match policy::prune(c, &loaded(), w, false).unwrap() {
        PruneOutcome::Done { deleted, .. } => deleted,
        o => panic!("prune: {o:?}"),
    }
}

/// Plan P7(a): forget, restore, an overlapping root, topic forget and purge on the unpruned lineage, with exact sets.
#[test]
#[ignore = "0012 P7 load test: cargo test --test concurrency -- --ignored --nocapture"]
fn lineage_a_forget_restore_overlap_topic_and_purge_of_2000_checkpoints() {
    let _g = serial();
    let t0 = Instant::now();
    let Fx { _dir, l, mut c } = written_lineage("p7a");
    let c = &mut c;
    let w = T0 + H;
    walk(c, w);
    let all = l.main.clone();

    // forget row 1 hides every main row; restore returns them
    let (others, root) = forget_two_step(c, Target::Id(l.main[0]), w, "row 1");
    assert_eq!((others, root), (l.main(2, MAIN), l.main[0]));
    assert_eq!(rows_where(c, &all, &format!("state='forgotten' AND forgotten_from='active' AND forget_root_id={root}")), MAIN);
    assert_eq!(rows_where(c, &[l.merged.clone(), l.decisions.clone()].concat(), "state='active'"), MERGED + DECISIONS, "nothing else");
    assert_eq!(restore_root(c, root, w, "row 1"), all);
    assert_eq!(rows_where(c, &all, "state='active' AND forget_root_id IS NULL"), MAIN);

    // overlapping roots: forget row 500, then row 1; restoring row 500's root leaves its descendants active, not eligible
    let (others, r500) = forget_two_step(c, Target::Id(l.main[499]), w, "row 500");
    assert_eq!(others, l.main(501, MAIN));
    let (others, r1) = forget_two_step(c, Target::Id(l.main[0]), w, "row 1 over row 500's root");
    assert_eq!(others, l.main(2, 499), "rows already forgotten under row 500 are not others");
    assert_eq!(rows_where(c, &l.main(500, MAIN), &format!("forget_root_id={r500}")), MAIN - 499);
    assert_eq!(restore_root(c, r500, w, "row 500's root"), l.main(500, MAIN));
    assert_eq!(rows_where(c, &l.main(500, MAIN), "state='active'"), MAIN - 499);
    assert_eq!(rows_where(c, &l.main(1, 499), &format!("state='forgotten' AND forget_root_id={r1}")), 499);
    assert!(!eligible(c, l.main[MAIN - 1], "row 2000 under row 1's root"));
    assert!(!eligible(c, l.main[499], "row 500 under row 1's root"));
    assert!(eligible(c, l.merged[MERGED - 1], "merged row 200"));
    assert!(eligible(c, l.decisions[DECISIONS - 1], "decision 40"));
    assert_eq!(restore_root(c, r1, w, "row 1 after row 500"), l.main(1, 499));
    assert!(eligible(c, l.main[MAIN - 1], "row 2000, all restored"));

    // forget of decision 20's topic reaches main rows 1000 to 2000
    let (others, rt) = forget_two_step(c, Target::Topic(&topic(20)), w, "topic lt-20");
    assert_eq!((others, rt), (l.main(1000, MAIN), l.decisions[19]));
    assert_eq!(rows_where(c, &l.main(1, 999), "state='active'"), 999);
    assert_eq!(restore_root(c, rt, w, "topic lt-20"), sorted([vec![l.decisions[19]], l.main(1000, MAIN)].concat()));
    assert!(eligible(c, l.main[MAIN - 1], "row 2000 after the topic restore"));

    // purge of row 1 deletes every main row and every row naming one
    let rows_before = count(c, "SELECT count(*) FROM memory_source");
    let p = timed("purge row 1", OP_MS, || policy::purge(c, "p", Target::Id(l.main[0]), &wide(), w).unwrap().unwrap());
    assert_eq!(sorted(p.deleted), all);
    assert!(p.complete);
    assert_eq!(count(c, &format!("SELECT count(*) FROM memory_source WHERE source_id IN ({0}) OR memory_id IN ({0})", id_set(&all))), 0);
    assert_eq!(count(c, "SELECT count(*) FROM memory") as usize, MERGED + DECISIONS);
    let rows_after = count(c, "SELECT count(*) FROM memory_source");
    assert_eq!(rows_after as usize, MERGED - 1, "the merged lineage's rows alone");
    eprintln!("0012 P7 (a): memory_source rows {rows_before} before the purge, {rows_after} after; whole test {:.1} s", t0.elapsed().as_secs_f64());
}

/// The rows plan P7(b) and (c) prune: main rows 2 to 1,900 and merged rows 1 to 190.
fn pruned(l: &Lineage) -> Vec<i64> {
    sorted([l.main(2, 1900), l.merged[..190].to_vec()].concat())
}

/// What must survive a prune of pruned(l): every survivor's existing ancestors and the survivors each topic reaches.
type Reach = (Vec<(i64, BTreeSet<i64>)>, Vec<BTreeSet<i64>>);

fn reach_before(c: &Connection, l: &Lineage) -> Reach {
    let gone: BTreeSet<i64> = pruned(l).into_iter().collect();
    let survivors: Vec<i64> = [l.main.clone(), l.merged.clone()].concat().into_iter().filter(|x| !gone.contains(x)).collect();
    let up_kept = survivors.iter().map(|&x| (x, up(c, x).into_iter().filter(|a| !gone.contains(a)).collect())).collect();
    let topics = (1..=DECISIONS).map(|j| topic_down(c, &topic(j)).into_iter().filter(|a| !gone.contains(a)).collect()).collect();
    (up_kept, topics)
}

/// After the prune: the same existing ancestors and topic reach, row 1,901's existing rows, and forget of row 1 and of
/// topic lt-01 reach exactly main rows 1,901 to 2,000.
fn check_after_prune(c: &mut Connection, l: &Lineage, before: &Reach, w: i64, tag: &str) {
    for (x, want) in &before.0 {
        assert_eq!(&up(c, *x), want, "{tag}: the existing ancestors of {x}");
    }
    for (j, want) in before.1.iter().enumerate() {
        assert_eq!(&topic_down(c, &topic(j + 1)), want, "{tag}: the reach of topic {}", topic(j + 1));
    }
    let existing: Vec<i64> = held(c, l.main[1900]).into_iter().filter(|s| rows_where(c, &[*s], "1=1") == 1).collect();
    assert_eq!(existing, sorted([vec![l.main[0]], l.decisions[..38].to_vec()].concat()), "{tag}: row 1,901 holds row 1 and the decisions of pruned rows");
    assert!(eligible(c, l.main[MAIN - 1], &format!("row 2000 after {tag}")));
    let (others, root) = forget_two_step(c, Target::Id(l.main[0]), w, &format!("row 1 after {tag}"));
    assert_eq!(others, l.main(1901, MAIN));
    restore_root(c, root, w, &format!("row 1 after {tag}"));
    let (others, root) = forget_two_step(c, Target::Topic(&topic(1)), w, &format!("topic lt-01 after {tag}"));
    assert_eq!(others, l.main(1901, MAIN));
    restore_root(c, root, w, &format!("topic lt-01 after {tag}"));
}

/// Plan P7(b): main rows 2 to 1,900 and merged rows 1 to 190 pruned in one pass, row 1 active.
#[test]
#[ignore = "0012 P7 load test: cargo test --test concurrency -- --ignored --nocapture"]
fn lineage_b_one_pass_prune_relinks_within_the_bound() {
    let _g = serial();
    let t0 = Instant::now();
    let Fx { _dir, l, mut c } = written_lineage("p7b");
    let c = &mut c;
    let before = reach_before(c, &l);
    let gone = pruned(&l);
    c.execute(&format!("UPDATE memory SET state='superseded', state_changed_ms=?1 WHERE id IN ({})", id_set(&gone)), [T0]).unwrap();
    let w = T0 + 8 * D;
    let t = Instant::now();
    let deleted = prune_at(c, w);
    eprintln!("0012 P7 (b): one prune deleted {deleted} rows in {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
    assert_eq!(deleted, gone.len());
    assert_eq!(deleted, 1899 + 190);
    assert_eq!(held(c, l.main[1900]), sorted([vec![l.main[0], l.main[1899]], l.decisions[..38].to_vec()].concat()), "row 1,901: the rows naming 1,900 and 1, and the topic anchors");
    let max = bound(c);
    eprintln!(
        "0012 P7 (b): {} memory_source rows; per checkpoint at most {} plain rows, {} ghosts, {} missing anchors, {} rows naming existing decisions, {} rows",
        count(c, "SELECT count(*) FROM memory_source"),
        max[0], max[1], max[2], max[3], max[4]
    );
    check_after_prune(c, &l, &before, w, "the one-pass prune");
    eprintln!("0012 P7 (b): whole test {:.1} s", t0.elapsed().as_secs_f64());
}

/// Plan P7(c): the same rows pruned newest first, one per pass, with the bound of spec 3 after every pass.
#[test]
#[ignore = "0012 P7 load test: cargo test --test concurrency -- --ignored --nocapture"]
fn lineage_c_newest_first_separate_prunes_keep_the_bound_after_every_pass() {
    let _g = serial();
    let t0 = Instant::now();
    let Fx { _dir, l, mut c } = written_lineage("p7c");
    let c = &mut c;
    let before = reach_before(c, &l);
    let gone = pruned(&l);
    let (mut slowest, mut max) = (0f64, [0i64; 5]);
    let mut w = T0 + 8 * D;
    // newest first, every pruned row is an ancestor of row 1,901, so its ghosts are the greatest ids pruned so far
    let mut processed = vec![];
    for &id in gone.iter().rev() {
        c.execute("UPDATE memory SET state='superseded', state_changed_ms=?2 WHERE id=?1", [id, T0]).unwrap();
        w += 60_000;
        let t = Instant::now();
        assert_eq!(prune_at(c, w), 1, "row {id}");
        slowest = slowest.max(t.elapsed().as_secs_f64() * 1000.0);
        for (m, v) in max.iter_mut().zip(bound(c)) {
            *m = (*m).max(v);
        }
        processed.push(id);
        assert_eq!(ghosts(c, l.main[1900]), sorted(processed[..processed.len().min(10)].to_vec()), "row 1,901 keeps the newest ghosts after pruning {id}");
    }
    eprintln!(
        "0012 P7 (c): {} passes, slowest prune {slowest:.1} ms; {} memory_source rows; over all passes per checkpoint at most {} plain rows, {} ghosts, {} missing anchors, {} rows naming existing decisions, {} rows",
        gone.len(),
        count(c, "SELECT count(*) FROM memory_source"),
        max[0], max[1], max[2], max[3], max[4]
    );
    assert_eq!(ghosts(c, l.main[1900]), gone[gone.len() - 10..], "row 1,901 keeps the 10 newest ghosts");
    check_after_prune(c, &l, &before, w, "the separate prunes");
    eprintln!("0012 P7 (c): whole test {:.1} s", t0.elapsed().as_secs_f64());
}

/// A schema 4 checkpoint as 0011 wrote it (tests/db.rs cp4): its direct sources, then each source's own rows.
fn cp4(c: &Connection, seq: i64, wt: &str, name: &str, n: usize, sources: &[i64]) -> i64 {
    let (host, sid) = host_of(n);
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms,
           host, session_id, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, 'p', ?2, 'checkpoint', ?3, '{}', '', '', 'agent', 1, 0, ?4, ?5, 0, 0, 0, ?6)",
        params![seq, wt, format!("{name} {n}"), host, sid, i64::MAX],
    )
    .unwrap();
    let id = c.last_insert_rowid();
    for s in sources {
        c.execute("INSERT INTO memory_source SELECT ?1, id, topic_key, title FROM memory WHERE id=?2 ON CONFLICT DO NOTHING", [id, *s]).unwrap();
    }
    for s in sources {
        c.execute(
            "INSERT INTO memory_source SELECT ?1, source_id, source_topic, source_title FROM memory_source WHERE memory_id=?2 ON CONFLICT DO NOTHING",
            [id, *s],
        )
        .unwrap();
    }
    id
}

fn query_plan(c: &Connection, sql: &str, p: &[&dyn rusqlite::ToSql]) -> String {
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    st.query_map(p, |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join("; ")
}

/// Plan P7(d): the lineage of (a) as a schema 4 closure, migrated by a timed open, backup included.
#[test]
#[ignore = "0012 P7 load test: cargo test --test concurrency -- --ignored --nocapture"]
fn lineage_d_schema_4_closure_migrates_within_120_seconds() {
    let _g = serial();
    let dir = TempDir::new("p7d");
    let p = dir.path().join("m.db");
    let t = Instant::now();
    let (l, generated) = {
        let mut c = membaton::db::open(&p).unwrap();
        // the task objects schema 13 dropped come back first: the chain down to schema 4 drops what an older schema added from them
        add_task_objects(&c);
        to_schema_4(&c);
        let tx = c.transaction().unwrap();
        let mut seq = 0;
        let l = lineage(|n| {
            seq += 1;
            match n {
                Node::Main(i, src) => cp4(&tx, seq, "w", "main", i, src),
                Node::Merged(k, src) => cp4(&tx, seq, "w2", "merged", k, src),
                Node::Decision(j) => insert_decision(&tx, "p", seq, &topic(j), &format!("decision {j}"), "body", i64::MAX),
            }
        });
        tx.execute("UPDATE meta SET v=?1 WHERE k='next_seq'", [seq + 1]).unwrap();
        tx.commit().unwrap();
        (l, count(&c, "SELECT count(*) FROM memory_source"))
    };
    // main row i holds i - 1 main rows, i/10 merged rows and i/50 decisions; merged row k holds k - 1 rows
    let want: usize = (1..=MAIN).map(|i| i - 1 + i / 10 + i / 50).sum::<usize>() + (1..=MERGED).map(|k| k - 1).sum::<usize>();
    assert_eq!((1..=MAIN).map(|i| i - 1).sum::<usize>(), 1_999_000, "the main chain alone");
    assert_eq!(generated as usize, want);
    let size = std::fs::metadata(&p).unwrap().len();
    eprintln!("0012 P7 (d): schema 4 fixture of {generated} memory_source rows ({} MB) written in {:.1} s", size / 1_000_000, t.elapsed().as_secs_f64());

    let t = Instant::now();
    let c = membaton::db::open(&p).unwrap();
    let open = t.elapsed();
    eprintln!("0012 P7 (d): the migrating open, backup included: {:.1} s", open.as_secs_f64());
    assert!(open <= Duration::from_secs(120), "the migrating open took {open:?}");
    assert_eq!(membaton::db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));

    // exactly the direct sources remain
    let mut want = BTreeSet::new();
    for i in 1..=MAIN {
        let x = l.main[i - 1];
        if i > 1 {
            want.insert((x, l.main[i - 2], None));
        }
        if i % 10 == 0 {
            want.insert((x, l.merged[i / 10 - 1], None));
        }
        if i % 50 == 0 {
            want.insert((x, l.decisions[i / 50 - 1], Some(topic(i / 50))));
        }
    }
    for k in 2..=MERGED {
        want.insert((l.merged[k - 1], l.merged[k - 2], None));
    }
    let got: BTreeSet<(i64, i64, Option<String>)> = {
        let mut st = c.prepare("SELECT memory_id, source_id, source_topic FROM memory_source").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(got.len(), (MAIN - 1) + MERGED + DECISIONS + (MERGED - 1));
    assert_eq!(got, want, "the reduction keeps exactly the direct sources");
    eprintln!("0012 P7 (d): {} memory_source rows after the migration", got.len());

    // the migration's lookups (db::reduce_closures and db::trim_missing_sources) use the indexes
    let rows_of = query_plan(&c, "SELECT source_id FROM memory_source WHERE memory_id=?1 ORDER BY source_id DESC", &[&1]);
    let exists = query_plan(&c, "SELECT EXISTS(SELECT 1 FROM memory WHERE id=?1)", &[&1]);
    let delete = query_plan(&c, "DELETE FROM memory_source WHERE memory_id=?1 AND source_id=?2", &[&1, &2]);
    // shortcut: the cleanup's statement copied from db::trim_missing_sources (with no filter); update it with that code
    let trim = query_plan(
        &c,
        "DELETE FROM memory_source WHERE rowid IN (SELECT r FROM (SELECT s.rowid AS r, s.source_topic AS t,
           row_number() OVER (PARTITION BY s.memory_id, s.source_topic ORDER BY s.source_id DESC) AS n
           FROM memory_source s WHERE NOT EXISTS (SELECT 1 FROM memory m WHERE m.id = s.source_id))
         WHERE n > CASE WHEN t IS NULL THEN 10 ELSE 1 END)",
        &[],
    );
    for (name, plan) in [("rows of a checkpoint", &rows_of), ("source exists", &exists), ("row delete", &delete), ("missing-source cleanup", &trim)] {
        eprintln!("0012 P7 (d) EXPLAIN QUERY PLAN {name}: {plan}");
    }
    for plan in [&rows_of, &delete] {
        assert!(plan.contains("sqlite_autoindex_memory_source_1") && !plan.contains("SCAN memory_source") && !plan.contains("TEMP B-TREE"), "{plan}");
    }
    assert!(exists.contains("USING INTEGER PRIMARY KEY"), "{exists}");
    assert!(trim.contains("SEARCH m USING INTEGER PRIMARY KEY"), "{trim}");
    drop(c);

    // one backup, holding the closures
    let baks: Vec<PathBuf> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().ends_with(".bak")).collect();
    assert_eq!(baks.len(), 1, "{baks:?}");
    assert!(baks[0].file_name().unwrap().to_string_lossy().starts_with("m.db.v4-"), "{baks:?}");
    let bak = Connection::open(&baks[0]).unwrap();
    assert_eq!(count(&bak, "SELECT count(*) FROM memory_source"), generated);
    eprintln!("0012 P7 (d): backup {} MB", std::fs::metadata(&baks[0]).unwrap().len() / 1_000_000);
}

// ---- 0018 P4: the scheduler's rounds and the session prune beside hook clients ----

/// The hooks of one digest turn of a Codex session (0022): its prompt and, when `stop`, the Stop that closes it with an answer, the identity being the
/// synthetic turn id `id`. Call `summarizer::turn::attribute` once the Stops are in, so the closed rows carry their attribution and are eligible.
fn turn_hooks(core: &Core, repo: &Path, sid: &str, tp: &Path, id: &str, stop: bool, w: i64) {
    let rid = membaton::hookcli::request_digest(Host::Codex, &json!({"turn_id": id}));
    let req = |ev: &str| HookRequest {
        host: "codex".into(),
        event: ev.into(),
        session_id: sid.into(),
        cwd: repo.to_string_lossy().into(),
        transcript_path: Some(tp.to_string_lossy().into_owned()),
        source: (ev == "session-start").then(|| "startup".into()),
        rid: rid.clone(),
        ..HookRequest::default()
    };
    let mut prompt = req("prompt");
    prompt.prompt = Some(format!("synthetic prompt of {sid}").into());
    core.hook_at(Host::Codex, &req("session-start"), w);
    core.hook_at(Host::Codex, &prompt, w);
    if stop {
        let mut stop = req("stop");
        stop.answer = Some(format!("synthetic answer of {sid}").into());
        core.hook_at(Host::Codex, &stop, w);
    }
}

/// 300 pending, 100 open-turn and 150 long-idle sessions, 6 hook clients and a pruner at once: every pending session gets its
/// piece within a few checks (the round carries past the 100-run bound), the open turns below the size are left alone, the
/// idle sessions go and nothing with summary work does, and no hook waits unreasonably.
#[cfg(debug_assertions)]
#[test]
#[ignore = "0018 P4 load run, a few minutes in a debug build: cargo test --test concurrency scheduler_ -- --ignored"]
fn scheduler_rounds_and_session_prune_beside_hook_clients() {
    use membaton::summarizer::{self, backend::fake::Fake};
    let _g = serial();
    let t0 = Instant::now();
    let home = TempDir::new("p4l");
    let (_repo_dir, r) = repo("p4l");
    // the list sits in the file as well, so no reload of the settings turns the fake backend off
    let mut file_json = limits();
    file_json["summarizer"] = json!({"backends": ["anthropic"]});
    std::fs::write(home.path().join("settings.json"), file_json.to_string()).unwrap();
    let core = Core::open(home.path(), "t".repeat(64), membaton::settings::load_from_env(home.path()).settings, common::loaded_git("git"), home.path().join("user")).unwrap().shared();
    let fake = Fake::new([]);
    core.summarizer.set_test_backend("anthropic", Arc::new(Doc(fake.clone())));
    let mh = daemon::Home { dir: home.path().to_path_buf(), test: true };
    let rec = |text: &str| json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}});
    let req = |ev: &str, sid: &str, tp: Option<&Path>| HookRequest {
        host: "codex".into(),
        event: ev.into(),
        session_id: sid.into(),
        cwd: r.to_string_lossy().into(),
        transcript_path: tp.map(|p| p.to_string_lossy().into_owned()),
        source: (ev == "session-start").then(|| "startup".into()),
        ..HookRequest::default()
    };
    let file = |name: &str| {
        let p = home.path().join(format!("{name}.jsonl"));
        std::fs::write(&p, format!("{}\n", rec(&format!("work of {name}")))).unwrap();
        p
    };
    let w = policy::wall_ms();
    let old = 40 * policy::DAY;
    const PENDING: usize = 300;
    // closed, attributed turns: eligible work that the Stop's handoff marks due
    for n in 0..PENDING {
        let (sid, tp) = (format!("P{n:03}"), file(&format!("P{n:03}")));
        turn_hooks(&core, &r, &sid, &tp, &format!("turn-P{n:03}"), true, w);
    }
    summarizer::turn::attribute(&core).unwrap();
    // open turns: no Stop, never called
    for n in 0..100 {
        let (sid, tp) = (format!("O{n:03}"), file(&format!("O{n:03}")));
        turn_hooks(&core, &r, &sid, &tp, &format!("turn-O{n:03}"), false, w);
    }
    for n in 0..150 {
        let (sid, tp) = (format!("I{n:03}"), file(&format!("I{n:03}")));
        core.hook_at(Host::Codex, &req("session-start", &sid, Some(&tp)), w);
        core.conn().execute("UPDATE session SET last_seen_ms=?2, summary_offset=?3 WHERE session_id=?1", rusqlite::params![sid, w - old, std::fs::metadata(&tp).unwrap().len() as i64]).unwrap();
        std::fs::File::options().write(true).open(&tp).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(40 * 86_400)).unwrap();
    }
    // a source of its own, judged, whose turn no run takes (it waits for a retry): it grows between starts, and each start catches it up (0048)
    let grown = file("G");
    turn_hooks(&core, &r, "G", &grown, "turn-G", true, w);
    summarizer::turn::attribute(&core).unwrap();
    core.conn().execute("UPDATE session SET retry_ms=?1, retry_reason='transient' WHERE session_id='G'", [w + 365 * policy::DAY]).unwrap();
    summarizer::judge_session(&core, Host::Codex, "G").unwrap();
    let judged_end = || core.summarizer.judged.judgment("codex", "G").expect("judged").end;
    let grow_then_start = |n: usize| {
        use std::io::Write;
        writeln!(std::fs::OpenOptions::new().append(true).open(&grown).unwrap(), "{}", rec(&format!("more {n}"))).unwrap();
        core.hook_at(Host::Codex, &req("session-start", &format!("g{n}"), None), policy::wall_ms());
    };
    let stop = AtomicBool::new(false);
    let slowest_hook = AtomicU64::new(0);
    std::thread::scope(|sc| {
        let starter = sc.spawn(|| {
            let mut n = 0;
            while !stop.load(Ordering::SeqCst) {
                grow_then_start(n);
                n += 1;
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        for c in 0..6 {
            let (core, req, stop, slowest_hook) = (&core, &req, &stop, &slowest_hook);
            sc.spawn(move || {
                let mut i = 0;
                while !stop.load(Ordering::SeqCst) && i < 400 {
                    let t = Instant::now();
                    core.hook_at(Host::Codex, &req("prompt", &format!("c{c}"), None), policy::wall_ms());
                    slowest_hook.fetch_max(t.elapsed().as_millis() as u64, Ordering::SeqCst);
                    i += 1;
                }
            });
        }
        let pruner = sc.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                core.tick(&mh, policy::wall_ms());
                core.admin_memory("prune", &json!({}), policy::wall_ms()).unwrap();
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        for _ in 0..8 {
            summarizer::check(&core, &policy::wall_ms);
        }
        stop.store(true, Ordering::SeqCst);
        pruner.join().unwrap();
        starter.join().unwrap();
    });
    // one more, with nothing else running: the start itself takes the judgment to the end of the file
    core.summarizer.set_catch_up_wait(Duration::from_secs(60));
    grow_then_start(1_000_000);
    assert_eq!(judged_end(), std::fs::metadata(&grown).unwrap().len(), "the catch-up of the last start");
    let n = |sql: &str| -> i64 { core.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM session WHERE session_id LIKE 'I%'"), 0, "the long-idle sessions are pruned");
    assert_eq!(n("SELECT count(*) FROM session WHERE session_id LIKE 'P%'"), PENDING as i64, "no pending session is pruned");
    assert_eq!(n("SELECT count(*) FROM session WHERE session_id LIKE 'O%'"), 100);
    assert_eq!(n("SELECT count(*) FROM session WHERE session_id LIKE 'P%' AND pending_ms IS NOT NULL"), 0, "every pending session had its turn");
    assert_eq!(n("SELECT count(*) FROM turn WHERE session_id LIKE 'P%'"), 0, "their closed turns are consumed");
    assert_eq!(n("SELECT count(*) FROM turn WHERE session_id LIKE 'O%' AND closed_ms IS NULL"), 100, "the open turns are left alone");
    assert_eq!(n("SELECT count(*) FROM turn WHERE session_id LIKE 'O%' AND closed_ms IS NOT NULL"), 0);
    assert_eq!(fake.inputs().len(), PENDING, "one call each");
    let ic: String = core.conn().query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(ic, "ok");
    let hs = Duration::from_millis(slowest_hook.load(Ordering::SeqCst));
    eprintln!("P4 scheduler load: slowest hook {hs:?}");
    assert!(hs < Duration::from_secs(30), "a hook waited {hs:?}");
    done("P4 scheduler", t0);
}


// ---- 0018 P5: the capacity run (spec 6): a project of over 50,000 live rows, over 512 MiB, read and written beside prune ----

const CAP_MIB: u64 = 512;

fn file_mib(dir: &Path) -> (u64, u64) {
    let len = |n: &str| std::fs::metadata(dir.join(n)).map(|m| m.len()).unwrap_or(0);
    (len("membaton.db") >> 20, len("membaton.db-wal") >> 20)
}

/// Counts the SQLite virtual-machine steps (in units of 100) of a connection while it lives; the handler stays on the
/// connection after its guard is released, so a call that locks the Core's connection itself is counted too.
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

/// 0018 P5: 10,000 live checkpoints in each of three worktrees and 20,000 in a fourth (skew: 97% of a worktree's rows on one
/// branch, a NULL and an unknown group, expired-within-grace and superseded rows among them, the newest row of each worktree
/// not live), written by the product's own write path with every checkpoint field at its limit; 1,000 live agent decisions;
/// linked sources; another project; and 600 seed rows for prune. The database and its WAL are over 512 MiB. A reader walks the
/// paged list and starts sessions while 20 clients write, and a tick that prunes overlaps a client hook. Each bounded read is
/// checked against a full scan of the same data, by its plan, by what it builds and by the steps SQLite takes.
#[test]
#[ignore = "0018 P5 capacity run, several minutes in a debug build: cargo test --test concurrency p5_capacity -- --ignored --nocapture"]
fn p5_capacity_project_of_a_hundred_thousand_rows_beside_clients_a_reader_and_prune() {
    use membaton::inject::{self, StartCtx};
    use membaton::policy::DecisionInput;
    let _g = serial();
    let t0 = Instant::now();
    const SEED: usize = 600;
    const EARLY: usize = 100;
    // the storage defaults are off: nothing here is evicted or refused by count
    let l = L7::with("p5cap", SEED, Settings::default());
    let dir = l.mh.dir.clone();
    let (project, mine): (String, String) = l.core.conn().query_row("SELECT project_id, worktree_id FROM session WHERE session_id='t00'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let now = policy::wall_ms();
    let wts: Vec<(String, usize)> = vec![(mine.clone(), 10_000), ("cap-w1".into(), 10_000), ("cap-w2".into(), 10_000), ("cap-w3".into(), 20_000)];
    // ---- the fixture: old checkpoint rows as a migrated database holds them (nothing writes one any more), fields at their old limits (goal 120,
    // why 400, changed 5x60, verified 3x66, open 3x50, next 3x66); the seeded row has no verified list, so those lines join the changed ones and the
    // row is as large as the one the write path made ----
    let (changed, verified, open, next): (Vec<String>, Vec<String>, Vec<String>, Vec<String>) = (
        (0..5).map(|i| format!("{i}{}", "변".repeat(59))).collect(),
        (0..3).map(|i| format!("{i}{}", "검".repeat(65))).collect(),
        (0..3).map(|i| format!("{i}{}", "열".repeat(49))).collect(),
        (0..3).map(|i| format!("{i}{}", "다".repeat(65))).collect(),
    );
    let why = "이".repeat(400);
    let chr: Vec<&str> = changed.iter().chain(&verified).map(String::as_str).collect();
    let opr: Vec<&str> = open.iter().map(String::as_str).collect();
    let ner: Vec<&str> = next.iter().map(String::as_str).collect();
    let s = Settings::default();
    let tl = Instant::now();
    let mut fixture_rows = 0i64;
    {
        let mut c = l.core.conn();
        let tx = c.transaction().unwrap();
        let mut put = |tx: &rusqlite::Transaction, project: &str, wt: &str, branch: Option<&str>, goal: &str| -> i64 {
            let l = Legacy { changed: &chr, why: &why, open: &opr, next: &ner, worktree: wt, project, branch: branch.unwrap_or("main"), ..Legacy::new("fx", goal, &[]) };
            let id = l.seed(tx, now);
            if branch.is_none() {
                tx.execute("UPDATE memory SET branch = NULL WHERE id = ?1", [id]).unwrap();
            }
            fixture_rows += 1;
            id
        };
        let in_grace = |tx: &rusqlite::Transaction, id: i64| tx.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![id, now - policy::DAY]).unwrap();
        for (wi, (wt, live)) in wts.iter().enumerate() {
            for i in 0..*live {
                // 97% on main, the rest over a NULL group, an unknown group and two named branches (b19 and b39 by the numbers)
                let branch = match i % 100 {
                    0..=96 => Some("main".to_string()),
                    97 => None,
                    98 => Some("(unknown)".to_string()),
                    _ => Some(format!("b{}", i % 40)),
                };
                put(&tx, &project, wt, branch.as_deref(), &format!("w{wi} {i:05} {}", word(i)));
                if i % 20 == 0 {
                    let id = put(&tx, &project, wt, Some("main"), &format!("grace w{wi} {i:05}"));
                    in_grace(&tx, id);
                }
                if i % 25 == 0 {
                    let id = put(&tx, &project, wt, Some("main"), &format!("sup w{wi} {i:05}"));
                    tx.execute("UPDATE memory SET state='superseded', state_changed_ms=?2 WHERE id=?1", params![id, now]).unwrap();
                }
            }
            // the newest row of the worktree is not live, so a read by seq alone would pick it
            let id = put(&tx, &project, wt, Some("b19"), "newest but expired");
            in_grace(&tx, id);
        }
        // the other project, 3,000 rows
        for i in 0..3_000 {
            put(&tx, "elsewhere", "cap-other", Some("main"), &format!("other {i:05}"));
        }
        tx.commit().unwrap();
        // 1,000 live agent decisions with tied verification times, 20 user decisions and 300 expired within grace
        let git = gs("main", Some('a'));
        for i in 0..1_320 {
            let trust = if i < 20 { Trust::User } else { Trust::Agent };
            let o = Origin { project_id: &project, worktree_id: &mine, host: "codex", session_id: Some("fx"), trust, git: &git, daemon_token: None, language: None };
            let (topic, title) = (format!("cap-{i:04}"), format!("decision {i:04} {}", "결".repeat(30)));
            let d = DecisionInput { topic_key: &topic, title: &title, body: "body", evidence: None, expected_revision: None, event_id: None };
            let Outcome::Written { id, .. } = policy::write_decision(&mut c, &o, &d, &s, now).unwrap() else { panic!("decision {i}") };
            c.execute("UPDATE memory SET verified_ms=?2 WHERE id=?1", params![id, now - (i as i64 % 50) * policy::DAY]).unwrap();
            if i >= 1_020 {
                c.execute("UPDATE memory SET expires_ms=?2 WHERE id=?1", params![id, now - policy::DAY]).unwrap();
            }
            fixture_rows += 1;
        }
        // unrelated sources: each of 5,000 checkpoints links three earlier rows of the project, titles copied as the write path does
        c.execute(
            "INSERT INTO memory_source(memory_id, source_id, source_topic, source_title)
             SELECT m.id, s.id, s.topic_key, s.title FROM (SELECT id FROM memory WHERE project_id=?1 AND kind='checkpoint' ORDER BY id LIMIT 5000 OFFSET 100) m,
                  (SELECT 1 AS n UNION SELECT 2 UNION SELECT 3) k JOIN memory s ON s.id = m.id - k.n AND s.project_id = ?1 WHERE true ON CONFLICT DO NOTHING",
            [&project],
        )
        .unwrap();
    }
    membaton::db::refresh_stats(&l.core.conn()).unwrap();
    let (db_mib, wal_mib) = file_mib(&dir);
    eprintln!("P5 capacity: fixture {:?}, {fixture_rows} rows; database {db_mib} MiB + WAL {wal_mib} MiB", tl.elapsed());
    assert!(db_mib + wal_mib >= CAP_MIB, "the synthetic database and WAL are {} MiB", db_mib + wal_mib);
    let count = |sql: &str| -> i64 { l.core.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    let live_where = format!("project_id='{project}' AND state='active' AND expires_ms > {now}");
    for (wt, n) in &wts {
        assert_eq!(count(&format!("SELECT count(*) FROM memory WHERE {live_where} AND kind='checkpoint' AND worktree_id='{wt}'")), (*n) as i64, "live checkpoints of {wt}");
    }
    assert_eq!(count(&format!("SELECT count(*) FROM memory WHERE {live_where} AND kind='decision' AND trust='agent'")), 1_000);
    let live_rows = count(&format!("SELECT count(*) FROM memory WHERE {live_where}"));
    assert_eq!(live_rows, 50_000 + 1_020);
    // the shape the renderer reads: a stored body parses to the fields that went in
    let (title, body): (String, String) = l.core.conn().query_row(&format!("SELECT title, body FROM memory WHERE {live_where} AND kind='checkpoint' ORDER BY seq DESC LIMIT 1"), [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let newest_id = count(&format!("SELECT id FROM memory WHERE {live_where} AND kind='checkpoint' ORDER BY seq DESC LIMIT 1"));
    let stored = policy::Checkpoint::from_row(&policy::row_any(&l.core.conn(), &project, newest_id).unwrap().unwrap());
    assert_eq!((stored.goal.as_str(), stored.changed.len(), stored.why.chars().count(), stored.verified.len(), stored.open.len(), stored.next.len()), (title.as_str(), 8, 400, 0, 3, 3), "{}", body.chars().take(80).collect::<String>());
    // the worktree's live document, written by another session: what the start carries as its second block, read next to the old rows
    {
        let who = Who { actor: Actor::Agent, host: "codex", session: Some("fx") };
        let e = Edit {
            goal: Some("the capacity run goal"),
            add: vec![(Section::Changed, "changed item of the capacity run"), (Section::Agreed, "agreed item of the capacity run"), (Section::Open, "open item of the capacity run"), (Section::Next, "next item of the capacity run")],
            remove: vec![],
            event_id: None,
        };
        let ctx = Ctx { token: None, language: None, retention_ms: 30 * policy::DAY };
        let out = handoff::edit(&mut l.core.conn(), &project, &mine, &who, &e, &ctx, now).unwrap();
        assert!(matches!(out.outcome, handoff::Outcome::Applied { .. }), "{:?}", out.outcome);
    }

    // ---- the plans, with statistics, of the statements the reads send ----
    {
        let c = l.core.conn();
        let live = "m.state = 'active' AND m.expires_ms > ?1 AND m.project_id = ?2";
        // the checkpoint reads of the start (by worktree, branch and session) are retired with the injection of a checkpoint: the start reads
        // the document by its primary key and the decisions by their index, so the decision read is the one plan left to pin here
        {
            let (index, tail, extra) = ("memory_dec_trust", "m.kind = 'decision' AND m.trust = ?3 ORDER BY m.verified_ms DESC, m.seq DESC LIMIT 15", vec![&"agent" as &dyn rusqlite::ToSql]);
            let mut args: Vec<&dyn rusqlite::ToSql> = vec![&now, &project];
            args.extend(extra);
            let p = query_plan(&c, &format!("SELECT m.id FROM memory m INDEXED BY {index} WHERE {live} AND {tail}"), &args);
            assert!(p.contains(index) && !p.contains("TEMP B-TREE"), "{index}: {p}");
        }
        // the prompt delta of a session far behind the range: the production page walks seq in the range of the one delta index (the selected head is
        // retired, so no second branch reads a row by its key) and the production count reads index entries only
        let (zero, top) = (0i64, i64::MAX);
        let dargs: Vec<&dyn rusqlite::ToSql> = vec![&now, &project, &zero, &"codex", &"t00", &top];
        let page = query_plan(&c, &membaton::inject::delta_page_sql(30), &dargs);
        assert!(page.contains("memory_delta (project_id=? AND seq>? AND seq<?)") && !page.contains("TEMP B-TREE") && !page.contains("SCAN m"), "delta page: {page}");
        let sql = membaton::inject::delta_count_sql();
        let cplan = query_plan(&c, &sql, &dargs);
        assert!(cplan.contains("COVERING INDEX memory_delta") && !cplan.contains("SCAN m"), "delta count: {cplan}");
        let (steps, tq) = (Steps::on(&c), Instant::now());
        let n: i64 = c.query_row(&sql, dargs.as_slice(), |r| r.get(0)).unwrap();
        eprintln!("P5 capacity: delta count over the whole range {n} rows: {:?}, {} step units; plan: {cplan}", tq.elapsed(), steps.read());
        for all in [false, true] {
            let sql = policy::list_page_sql(all);
            let big = i64::MAX;
            let args: Vec<&dyn rusqlite::ToSql> = if all { vec![&project, &big, &501i64] } else { vec![&project, &big, &501i64, &now] };
            let p = query_plan(&c, &sql, &args);
            assert!(!p.contains("TEMP B-TREE") && !p.contains("memory_live"), "list page (all={all}) must walk the seq index, not sort the project: {p}");
            eprintln!("P5 capacity: list page plan (all={all}): {p}");
        }
    }

    // ---- exact parity of the session start with a full scan, what it builds and the steps it takes ----
    let ses = l.core.bind(None, Some("t00")).unwrap();
    let seeded = "b19";
    // step and build budgets are collected and asserted together after the run, so one slow read does not hide the others
    let mut problems: Vec<String> = Vec::new();
    {
        let mut c = l.core.conn();
        let git = gs(seeded, Some('a'));
        let before = policy::rows_built();
        let steps = Steps::on(&c);
        let tq = Instant::now();
        let a = inject::assemble(&c, &StartCtx { session: &ses, git: &git, settings: &s }, now).unwrap().expect("a start block");
        // the start's second block is the worktree's document, which `assemble` leaves to the start (0028 P2): its read is part of what the start costs
        let read = handoff::read(&c, membaton::delivery::Record::default().home(), &project, &mine, now).unwrap();
        let (took, units, built) = (tq.elapsed(), steps.read(), policy::rows_built() - before);
        eprintln!("P5 capacity: session start {took:?}, {units} step units, {built} rows built");
        // the 15 decisions shown; the document is read by its key and builds no memory row
        if built > 15 + 3 {
            problems.push(format!("start built {built} rows for a project of {live_rows} live rows"));
        }
        if units >= 3_000 {
            problems.push(format!("start took {units} step units: it walks indexes, not the project"));
        }
        // no old checkpoint is ever a start part: the second block is the worktree's document and nothing else carries a goal
        assert!(!a.render().contains("w0 09999") && !a.render().contains("zqjjjj"), "an old checkpoint reached the start");
        let handoff::Read::Doc(Some(doc)) = read else { panic!("the worktree's document is the second block of the start") };
        // the document read by a plain query, not through the read under test: its revision, goal and items
        let (rev, goal): (i64, String) = c.query_row("SELECT revision, goal FROM handoff WHERE worktree_id = ?1 AND project_id = ?2", [&mine, &project], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let items: BTreeSet<String> = {
            let mut st = c.prepare("SELECT text FROM handoff_item WHERE work_id = (SELECT id FROM handoff WHERE worktree_id = ?1)").unwrap();
            st.query_map([&mine], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        assert_eq!((doc.revision, doc.goal.as_str()), (rev, goal.as_str()));
        assert_eq!(doc.items.iter().map(|i| i.text.clone()).collect::<BTreeSet<_>>(), items, "the items of the document are the stored ones");
        assert_eq!(items.len(), 4);
        // 15 decisions in all (the 20 user ones first), the rest counted
        assert_eq!((a.cli.len(), a.agent.len(), a.omitted), (15, 0, 1_020 - 15));
        // the retention plan and the doctor's list read no row into memory
        let before = policy::rows_built();
        let tq = Instant::now();
        let plan = policy::retention_apply(&mut c, &s, now, None).unwrap();
        eprintln!("P5 capacity: retention plan {plan:?} in {:?}", tq.elapsed());
        assert_eq!(policy::rows_built(), before);
        let mut rep = membaton::doctor::Report::default();
        let tq = Instant::now();
        membaton::doctor::decisions(&c, now, &s, &mut rep);
        eprintln!("P5 capacity: doctor decisions item in {:?}", tq.elapsed());
        assert!(tq.elapsed() < Duration::from_secs(10));
    }
    // ---- 0017 P2: the labelled-first selection, the expired read and the doctor visibility lines at the warning size ----
    {
        let c = l.core.conn();
        let (soon, old) = (policy::ms(s.stale_promote_before_expiry), policy::ms(s.stale_reverify_after));
        // a third of the live agent decisions become labelled: half expire within the window (day by day), half are stale; undone below
        let marked: Vec<(i64, i64, i64)> = c
            .prepare("SELECT id, verified_ms, expires_ms FROM memory WHERE project_id = ?1 AND kind = 'decision' AND trust = 'agent' AND state = 'active' AND expires_ms > ?2 AND id % 3 = 0")
            .unwrap()
            .query_map(params![project, now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(marked.len() > 300, "{}", marked.len());
        for (n, (id, ..)) in marked.iter().enumerate() {
            if n % 2 == 0 {
                c.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![id, now + (n as i64 % 13 + 1) * policy::DAY]).unwrap();
            } else {
                c.execute("UPDATE memory SET verified_ms = ?2 WHERE id = ?1", params![id, now - 70 * policy::DAY]).unwrap();
            }
        }
        let reference = |trust: &str, n: i64| -> Vec<i64> {
            let label = format!("(expires_ms - {now} <= {soon} OR {now} - verified_ms >= {old})");
            c.prepare(&format!(
                "SELECT id FROM memory NOT INDEXED WHERE project_id = '{project}' AND kind = 'decision' AND trust = '{trust}' AND state = 'active' AND expires_ms > {now}
                 ORDER BY CASE WHEN {label} THEN 0 ELSE 1 END, CASE WHEN {label} THEN expires_ms ELSE 0 END, verified_ms DESC, seq DESC LIMIT {n}"
            ))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
        };
        for n in [15usize, 40, 400, 1_100, u32::MAX as usize] {
            let (before, steps, tq) = (policy::rows_built(), Steps::on(&c), Instant::now());
            let got: Vec<i64> = policy::ordinary_first(&c, &project, "agent", now, &s, n).unwrap().iter().map(|r| r.id).collect();
            let (took, units, built) = (tq.elapsed(), steps.read(), policy::rows_built() - before);
            assert_eq!(got, reference("agent", n.min(1_100) as i64), "limit {n}");
            eprintln!("P2 capacity: labelled-first agent group, limit {n}: {} rows in {took:?}, {units} step units, {built} rows built", got.len());
            if built != got.len() as u64 || (n <= 40 && units >= 3_000) || took > Duration::from_secs(10) {
                problems.push(format!("labelled-first read at limit {n}: {units} step units, {built} rows built for {} rows, {took:?}", got.len()));
            }
        }
        // the start block takes 20 user and then 20 agent decisions this way, with the rest counted
        let wide = Settings { session_start_decisions: 40, ..s.clone() };
        let git = gs(seeded, Some('a'));
        let a = inject::assemble(&c, &StartCtx { session: &ses, git: &git, settings: &wide }, now).unwrap().expect("a start block");
        assert_eq!((a.cli.len(), a.agent.len(), a.omitted), (20, 20, 1_020 - 40));
        assert!(a.agent.iter().take(10).all(|l| l.ends_with(" [expiring]") || l.ends_with(" [reverify]")), "{:?}", a.agent);
        // an expired decision within grace reads with its state and deadline from one snapshot; one past the grace is gone
        let expired: i64 = c.query_row(&format!("SELECT id FROM memory WHERE project_id = '{project}' AND kind = 'decision' AND state = 'active' AND expires_ms <= {now} LIMIT 1"), [], |r| r.get(0)).unwrap();
        let (_, _, view) = policy::get_view(&c, &project, expired, now, &s).unwrap().expect("expired within grace");
        let view = view.unwrap();
        assert_eq!((view.state, view.current_state), ("expired", "active"));
        assert_eq!(view.until, Some(now - policy::DAY + policy::ms(s.retention_grace)));
        assert!(policy::get_view(&c, &project, expired, now + 7 * policy::DAY, &s).unwrap().is_none());
        // the doctor's line: the expired decisions (its line for a worktree's newest checkpoint expiring soon is retired with the checkpoint handoff)
        let (before, steps, tq) = (policy::rows_built(), Steps::on(&c), Instant::now());
        let mut rep = membaton::doctor::Report::default();
        membaton::doctor::decisions(&c, now, &s, &mut rep);
        let (took, units, built) = (tq.elapsed(), steps.read(), policy::rows_built() - before);
        let text = rep.text();
        eprintln!("P2 capacity: doctor decisions {took:?}, {units} step units, {built} rows built");
        assert!(text.contains("300 expired within the grace period"), "{text}");
        assert!(!text.contains("decision 0"), "ids, dates and paths only, never a title");
        if built != 0 || took > Duration::from_secs(20) {
            problems.push(format!("doctor lines: {built} rows built, {took:?}"));
        }
        // undo
        for (id, verified, expires) in marked {
            c.execute("UPDATE memory SET verified_ms = ?2, expires_ms = ?3 WHERE id = ?1", params![id, verified, expires]).unwrap();
        }
    }
    // a list page at the top and one in the middle of the table, and the delta of a fresh session after 30 other rows
    {
        let cwd = l.r.to_string_lossy().to_string();
        let mid: i64 = count(&format!("SELECT seq FROM memory WHERE {live_where} ORDER BY seq LIMIT 1 OFFSET {}", live_rows / 2));
        for (what, cursor) in [("top", None), ("middle", Some(mid))] {
            let steps = Steps::on(&l.core.conn());
            let mut body = json!({"cwd": cwd, "all": false, "paged": true});
            if let Some(m) = cursor {
                body["cursor"] = json!({"project": project, "all": false, "before": m});
            }
            let before = policy::rows_built();
            let tq = Instant::now();
            let v = l.core.admin_memory("list", &body, policy::wall_ms()).unwrap();
            let (took, units, built) = (tq.elapsed(), steps.read(), policy::rows_built() - before);
            assert_eq!(v["rows"].as_array().unwrap().len(), 500);
            eprintln!("P5 capacity: list page {what}: {took:?}, {units} step units, {built} rows built");
            if built > 501 || units >= 40_000 {
                problems.push(format!("list page {what}: {units} step units, {built} rows built"));
            }
        }
        l.hook("dl00", "session-start", &|| {});
        let ses2 = l.core.bind(None, Some("dl00")).unwrap();
        {
            let mut c = l.core.conn();
            let git = gs("main", Some('a'));
            for i in 0..30 {
                let o = Origin { project_id: &project, worktree_id: &mine, host: "codex", session_id: Some("fx2"), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
                let d = DecisionInput { topic_key: &format!("backlog-{i}"), title: &format!("backlog {i}"), body: "body", evidence: None, expected_revision: None, event_id: None };
                policy::write_decision(&mut c, &o, &d, &s, policy::wall_ms()).unwrap();
            }
        }
        let steps = Steps::on(&l.core.conn());
        let before = policy::rows_built();
        let tq = Instant::now();
        l.hook("dl00", "prompt", &|| {});
        let (took, units, built) = (tq.elapsed(), steps.read(), policy::rows_built() - before);
        eprintln!("P5 capacity: prompt delta of 30 rows {took:?}, {units} step units, {built} rows built");
        if built > 3 + 2 || units >= 5_000 {
            problems.push(format!("delta of {}: {units} step units, {built} rows built", ses2.session_id));
        }
    }

    // ---- the run: 20 clients, a reader walking the list and starting sessions, a ticker that prunes; one tick overlaps a hook ----
    let due_all = count("SELECT count(*) FROM memory WHERE project_id='seed-p'");
    assert_eq!(due_all, SEED as i64);
    let fixture_before = count("SELECT count(*) FROM memory WHERE session_id IN ('fx')");
    l.expire(&l.seeds[..EARLY]);
    // reading: the overlap window opens once the clients finished half of their iterations, as in L7b
    const HALF: usize = CLIENTS * 50;
    let (stop, open, ticking) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false));
    let (entered, walks, pages, starts) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let (hooks, ticked, (slowest_page, reader_hooks)) = std::thread::scope(|sc| {
        let ticker = sc.spawn(|| {
            let (_open, _ticking) = (SetOnDrop(&open), SetOnDrop(&ticking));
            // early ticks prune the first seed rows beside the clients
            let mut deleted = l.tick();
            while l.progress.load(Ordering::SeqCst) < HALF {
                if stop.load(Ordering::SeqCst) && l.progress.load(Ordering::SeqCst) < HALF {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            l.expire(&l.seeds[EARLY..]);
            open.store(true, Ordering::SeqCst);
            // the tick begins only once a hook has started; that hook waits for the tick, so it spans the tick's start
            while entered.load(Ordering::SeqCst) == 0 {
                if stop.load(Ordering::SeqCst) && entered.load(Ordering::SeqCst) == 0 {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let from = Instant::now();
            ticking.store(true, Ordering::SeqCst);
            deleted += l.tick();
            Some((from, Instant::now(), deleted))
        });
        let reader = sc.spawn(|| {
            let (mut slowest_page, mut hooks, mut n) = (Duration::ZERO, Vec::new(), 0usize);
            let cwd = l.r.to_string_lossy().to_string();
            while !stop.load(Ordering::SeqCst) {
                let (mut cursor, mut last) = (Value::Null, i64::MAX);
                loop {
                    let mut body = json!({"cwd": cwd, "all": false, "paged": true});
                    if !cursor.is_null() {
                        body["cursor"] = cursor.clone();
                    }
                    let t = Instant::now();
                    let v = l.core.admin_memory("list", &body, policy::wall_ms()).unwrap();
                    slowest_page = slowest_page.max(t.elapsed());
                    pages.fetch_add(1, Ordering::SeqCst);
                    for r in v["rows"].as_array().unwrap() {
                        let seq = r["seq"].as_i64().unwrap();
                        assert!(seq < last, "strictly descending, no row twice");
                        last = seq;
                    }
                    cursor = v["next"].clone();
                    if cursor.is_null() || stop.load(Ordering::SeqCst) {
                        break;
                    }
                }
                walks.fetch_add(1, Ordering::SeqCst);
                hooks.push(l.hook(&format!("rd{n:03}"), "session-start", &|| {}));
                starts.fetch_add(1, Ordering::SeqCst);
                n += 1;
            }
            (slowest_page, hooks)
        });
        // past the mark, clients wait at the gate until the window opens (or the ticker ended)
        let gate = || {
            if l.progress.load(Ordering::SeqCst) >= HALF {
                while !open.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        };
        // the first hook started once open stays running (its start taken) until the tick begins, within 60 s
        let started = || {
            if open.load(Ordering::SeqCst) && entered.fetch_add(1, Ordering::SeqCst) == 0 {
                let until = Instant::now() + Duration::from_secs(60);
                while !ticking.load(Ordering::SeqCst) {
                    assert!(Instant::now() < until, "the tick did not begin within 60 s");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        };
        let hooks = {
            let _stop = SetOnDrop(&stop);
            l.clients(&gate, &started)
        };
        stop.store(true, Ordering::SeqCst);
        (hooks, ticker.join().unwrap(), reader.join().unwrap())
    });
    let (from, to, deleted) = ticked.expect("the overlapping tick ran");
    let mut all = hooks;
    let client_hooks = all.clone();
    all.extend(reader_hooks);
    let overlap: Vec<_> = client_hooks.iter().copied().filter(|(a, _, b)| *a < to && *b > from).collect();
    let hs = slowest(&all);
    eprintln!(
        "P5 capacity: slowest hook {hs:?}, slowest overlapping the tick {:?} ({} overlapped, tick {:?}), slowest list page {slowest_page:?}; {} walks of {} pages, {} session starts; {} hooks",
        slowest(&overlap),
        overlap.len(),
        to - from,
        walks.load(Ordering::SeqCst),
        pages.load(Ordering::SeqCst),
        starts.load(Ordering::SeqCst),
        all.len()
    );
    // one search of a rare and of a common word over the index the tick left unmerged (0048 spec 5.6)
    for q in [word(0), "title".to_string()] {
        let conn = l.core.conn();
        let t = Instant::now();
        let hits = msearch::search(&conn, &q, &Params { project_id: &project, now_ms: policy::wall_ms(), limit: 5 }).unwrap();
        eprintln!("P5 capacity: search {q} {:?}, {} hits", t.elapsed(), hits.len());
    }
    assert!(problems.is_empty(), "{problems:#?}");
    assert!(!overlap.is_empty(), "a prompt hook ran inside the tick window");
    assert!(hs < Duration::from_secs(30), "a hook waited {hs:?}");
    assert!(slowest(&overlap) < Duration::from_millis(1500), "a hook that overlapped the tick waited {:?}", slowest(&overlap));
    assert!(slowest_page < Duration::from_secs(30), "a list page took {slowest_page:?}");
    assert!(walks.load(Ordering::SeqCst) >= 1, "the reader finished a walk beside the clients");
    // exactly the due seed rows were pruned: none of the fixture's grace-period rows and none of the client rows
    assert_eq!(deleted, SEED, "every due seed row was pruned");
    assert_eq!(count("SELECT count(*) FROM memory WHERE project_id='seed-p'"), 0);
    assert_eq!(count("SELECT count(*) FROM memory WHERE session_id IN ('fx')"), fixture_before, "no fixture row was pruned");
    assert_eq!(count(&format!("SELECT count(*) FROM memory WHERE project_id='{project}' AND session_id LIKE 't__'")), (CLIENTS * 50) as i64, "every client decision is kept");
    // and every client edit of the worktree's document: a revision row each (the fixture's own edit is the 21st session's)
    let revisions = l.revisions.lock().unwrap().clone();
    assert_eq!((revisions.len(), revisions.iter().collect::<BTreeSet<_>>().len()), (CLIENTS * 50, CLIENTS * 50));
    assert_eq!(count(&format!("SELECT count(*) FROM handoff_rev WHERE work_id=(SELECT id FROM handoff WHERE worktree_id='{mine}') AND session_id LIKE 't__'")), (CLIENTS * 50) as i64, "every client edit is kept");
    let (db_mib, wal_mib) = file_mib(&dir);
    assert!(db_mib + wal_mib >= CAP_MIB, "{} MiB at the end", db_mib + wal_mib);
    let ic: String = l.core.conn().query_row("PRAGMA quick_check", [], |r| r.get(0)).unwrap();
    assert_eq!(ic, "ok");
    let log = std::fs::read_to_string(dir.join("logs").join("hook.log")).unwrap_or_default();
    assert!(!log.contains("failed") && !log.contains("incomplete"), "{log}");
    eprintln!("P5 capacity: database {db_mib} MiB + WAL {wal_mib} MiB at the end");
    // ---- 0017 P4: the decision lookup, retained revision, attestation transfer and admission at the warning size ----
    // The project holds about 52,000 live and superseded old checkpoint rows and 1,350 decisions beside the topic these writes touch: each
    // statement must walk an index by its topic or by the standing and rate keys, never the project's old checkpoint rows.
    {
        use membaton::evidence::{Bound, Proof, Verified};
        use membaton::policy::Intent;
        use membaton::scope::Host;
        let mut c = l.core.conn();
        c.execute(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path)
             VALUES ('codex', 'p4load', ?1, ?2, 'x', 0, 0, 0, 0, 'T-p4load')",
            params![mine, project],
        )
        .unwrap();
        let w = policy::wall_ms();
        let (soon, project_s) = (w + policy::DAY, project.as_str());
        // the plans of the new statements, with statistics
        let (t, one, zero) = ("cap-0500".to_string(), 1i64, 0i64);
        // The topic reads are the product's own statements (the active head's full row, policy::TOPIC_NEWEST_SQL, the narrow row of a
        // retired head by id), not look-alikes: a plan is evidence only for the text that runs. Each must SEARCH by the project AND the
        // topic (the active head by its unique index, the history by decision_history); a plan by the project's state range
        // (memory_live), a scan or a sort of the topic is a failure.
        let active_sql = policy::active_head_sql();
        let head_sql = format!("SELECT {} FROM memory m WHERE m.id = ?1 ORDER BY m.seq", policy::META);
        let shapes: [(&str, &str, &str, Vec<&dyn rusqlite::ToSql>); 8] = [
            ("active head", "one_active_decision (project_id=? AND topic_key=?)", active_sql.as_str(), vec![&project_s, &t]),
            ("newest older row of a topic without an active head", "decision_history (project_id=? AND topic_key=?)", policy::TOPIC_NEWEST_SQL, vec![&project_s, &t]),
            ("retired head row by id", "INTEGER PRIMARY KEY", head_sql.as_str(), vec![&one]),
            ("live standing count", "standing_order (project_id=?)", policy::STANDING_LIVE_SQL, vec![&project_s]),
            ("rolling window count", "standing_rate (project_id=? AND kind=? AND at_ms>?)", "SELECT count(*) FROM standing_event WHERE project_id=?1 AND kind IN ('added', 'restored') AND at_ms > ?2", vec![&project_s, &zero]),
            ("votes of a head", "(memory_id=?)", "SELECT session_sha, first_ms, attest_sha FROM decision_attest WHERE memory_id=?1", vec![&one]),
            ("agent live decisions", "memory_dec_trust (project_id=? AND trust=?)", policy::AGENT_DECISIONS_LIVE_SQL, vec![&project_s, &soon]),
            ("agent live preferences", "standing_order (project_id=?)", policy::AGENT_PREFERENCES_LIVE_SQL, vec![&project_s, &soon]),
        ];
        for (what, key, sql, args) in &shapes {
            let p = query_plan(&c, sql, args);
            eprintln!("P4 capacity: plan of {what}: {p}");
            // an index search by the topic (or the standing, rate and vote keys): never a scan, never the project's state range
            if p.contains("SCAN") || p.contains("memory_live") || p.contains("TEMP B-TREE") || !p.contains(key) {
                problems.push(format!("P4 {what} does not search by {key}: {p}"));
            }
        }
        // the calls, with the steps SQLite takes and the rows the product builds
        let proof = |strong: bool| Proof::Verified(Verified { chosen: false, strong, attest: "a".repeat(64), bound: Bound { host: Host::Codex, session: "p4load".into(), project: project.clone(), worktree: mine.clone(), pid: None, ctime: None, path: "T-p4load".into(), cand: None } });
        let git = gs("main", Some('a'));
        let o = Origin { project_id: &project, worktree_id: &mine, host: "codex", session_id: Some("p4load"), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
        let mut measured = |what: &str, c: &mut Connection, f: &mut dyn FnMut(&mut Connection) -> String| {
            let (before, steps, tq) = (policy::rows_built(), Steps::on(c), Instant::now());
            let note = f(c);
            let (took, units, built) = (tq.elapsed(), steps.read(), policy::rows_built() - before);
            eprintln!("P4 capacity: {what}: {took:?}, {units} step units, {built} rows built ({note})");
            if units >= 3_000 || built > 8 {
                problems.push(format!("P4 {what}: {units} step units, {built} rows built"));
            }
            note
        };
        // a measured action must also reach its intended outcome: a fast refusal would be cheap and wrong
        let q = |c: &Connection, sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
        let end_of_9999 = policy::STANDING_EXPIRES;
        let (strong, weak) = (proof(true), proof(false));
        let write = |c: &mut Connection, topic: &str, title: &str, rev: Option<i64>, state: Option<&str>, standing: Option<bool>, p: Option<&Proof>| {
            let d = DecisionInput { topic_key: topic, title, body: "body", evidence: None, expected_revision: rev, event_id: None };
            let observed = policy::observed_item(c, &project, None, Some(topic), w, &s).unwrap();
            let it = Intent { standing, expected_state: state, proof: p, observed };
            format!("{:?}", policy::write_decision_as(c, &o, &d, &it, &s, w).unwrap()).split(',').next().unwrap().to_string()
        };
        measured("observed pair of an existing topic", &mut c, &mut |c| format!("{:?}", policy::observed_item(c, &project, None, Some("cap-0500"), w, &s).unwrap()));
        measured("observed pair of a new topic", &mut c, &mut |c| format!("{:?}", policy::observed_item(c, &project, None, Some("p4-absent"), w, &s).unwrap()));
        let r = measured("ordinary write of a new topic", &mut c, &mut |c| write(c, "p4-new-ordinary", "ordinary", None, None, None, None));
        assert!(r.starts_with("Written"), "{r}");
        assert_eq!(q(&c, "SELECT count(*) FROM memory WHERE topic_key='p4-new-ordinary' AND state='active' AND standing=0 AND revision=1"), 1);
        let r = measured("explicit standing promotion of a new topic", &mut c, &mut |c| write(c, "p4-new-standing", "standing", Some(0), Some("none"), Some(true), Some(&strong)));
        assert!(r.starts_with("Written"), "{r}");
        assert_eq!(q(&c, &format!("SELECT count(*) FROM memory WHERE topic_key='p4-new-standing' AND state='active' AND standing=1 AND revision=1 AND expires_ms={end_of_9999}")), 1);
        assert_eq!(q(&c, "SELECT count(*) FROM standing_event e JOIN memory m ON m.id=e.memory_id WHERE m.topic_key='p4-new-standing' AND e.kind='added'"), 1);
        let title = format!("decision 0500 {}", "결".repeat(30));
        let votes_of = |c: &Connection| q(c, "SELECT count(*) FROM decision_attest a JOIN memory m ON m.id=a.memory_id WHERE m.topic_key='cap-0500' AND m.state='active'");
        assert_eq!(votes_of(&c), 0);
        let r = measured("first vote on an existing ordinary decision (same text)", &mut c, &mut |c| write(c, "cap-0500", &title, None, None, None, Some(&strong)));
        assert!(r.starts_with("Written"), "{r}");
        assert_eq!((votes_of(&c), q(&c, "SELECT revision FROM memory WHERE topic_key='cap-0500' AND state='active'")), (1, 2), "the vote is on the new head");
        let r = measured("revision carrying the votes", &mut c, &mut |c| write(c, "cap-0500", &title, None, None, None, Some(&strong)));
        assert!(r.starts_with("Written"), "{r}");
        assert_eq!((votes_of(&c), q(&c, "SELECT revision FROM memory WHERE topic_key='cap-0500' AND state='active'"), q(&c, "SELECT count(*) FROM decision_attest a JOIN memory m ON m.id=a.memory_id WHERE m.topic_key='cap-0500' AND m.state='superseded'")), (1, 3, 0), "carried to revision 3, none left behind");
        let r = measured("change of a standing decision", &mut c, &mut |c| write(c, "p4-new-standing", "standing changed", Some(1), Some("active"), None, Some(&weak)));
        assert!(r.starts_with("Written"), "{r}");
        assert_eq!(q(&c, "SELECT count(*) FROM memory WHERE topic_key='p4-new-standing' AND ((state='active' AND revision=2 AND standing=1) OR (state='superseded' AND revision=1 AND standing=1 AND retired_ms IS NOT NULL))"), 2);
        let g = membaton::policy::Guard { host: "codex", session: Some("p4load"), revision: Some(2), state: Some("active"), proof: Some(&strong) };
        let r = measured("retirement of a standing decision", &mut c, &mut |c| format!("{:?}", policy::retire_decision(c, &project, Target::Topic("p4-new-standing"), &g, &s, w).unwrap()).split(' ').next().unwrap().to_string());
        assert_eq!(r, "Retired");
        assert_eq!(q(&c, "SELECT count(*) FROM memory WHERE topic_key='p4-new-standing' AND state='superseded' AND decision_retired=1 AND revision=2"), 1);
        let r = measured("restoration of a retired standing decision", &mut c, &mut |c| write(c, "p4-new-standing", "standing restored", Some(2), Some("retired"), None, Some(&strong)));
        assert!(r.starts_with("Written"), "{r}");
        assert_eq!(q(&c, "SELECT count(*) FROM memory WHERE topic_key='p4-new-standing' AND state='active' AND revision=3 AND standing=1"), 1);
        assert_eq!(q(&c, "SELECT count(*) FROM memory WHERE topic_key='p4-new-standing' AND decision_retired=1"), 0, "the marker went with the restoration");
        assert_eq!(q(&c, "SELECT count(*) FROM standing_event e JOIN memory m ON m.id=e.memory_id WHERE m.topic_key='p4-new-standing' AND e.kind IN ('added','changed','retired','restored')"), 4);
        let id: i64 = c.query_row("SELECT id FROM memory WHERE topic_key='p4-new-standing' AND state='active'", [], |r| r.get(0)).unwrap();
        let r = measured("memory_get view of the standing decision", &mut c, &mut |c| format!("{}", policy::get_view(c, &project, id, w, &s).unwrap().is_some()));
        assert_eq!(r, "true");
        // a long history of one topic beside the warning-size project: 2,000 retained older revisions of two topics, one of them
        // explicitly retired. Reading the head, the next revision and writing must not load the history (rows built stay under the
        // ceiling above) and must reach the intended rows.
        {
            let tx = c.transaction().unwrap();
            for topic in ["p4-long-old", "p4-long-retired"] {
                // one chain, as its revisions were written: the first row names it
                let mut chain: Option<i64> = None;
                for rev in 1..=2_000i64 {
                    let seq = policy::next_seq(&tx).unwrap();
                    let marked = topic == "p4-long-retired" && rev == 2_000;
                    tx.execute(
                        "INSERT INTO memory(seq, project_id, kind, topic_key, title, body, norm_text, fts_text, trust, state, revision, chain_created_ms, host,
                           occurred_ms, verified_ms, created_ms, expires_ms, state_changed_ms, retired_ms, decision_retired, thread)
                         VALUES (?1, ?2, 'decision', ?3, 'older', ?4, '', '', 'agent', 'superseded', ?5, ?6, 'codex', ?6, ?6, ?6, ?7, ?6, ?8, ?9, ?10)",
                        params![seq, project, topic, "an older body ".repeat(20), rev, w - 3_000 + rev, w + 100 * policy::DAY, if marked { Some(w) } else { None }, marked, chain],
                    )
                    .unwrap();
                    chain = chain.or_else(|| Some(tx.last_insert_rowid()));
                }
            }
            tx.commit().unwrap();
        }
        assert_eq!(q(&c, "SELECT count(DISTINCT thread) FROM memory WHERE topic_key IN ('p4-long-old', 'p4-long-retired')"), 2, "each topic is one chain");
        let older = |c: &Connection, topic: &str| q(c, &format!("SELECT count(*) FROM memory WHERE topic_key='{topic}' AND state='superseded'"));
        let r = measured("observed pair of a topic with a long retired history", &mut c, &mut |c| format!("{:?}", policy::observed_item(c, &project, None, Some("p4-long-retired"), w, &s).unwrap()));
        assert!(r.starts_with("Some((2000, \"retired\""), "{r}");
        let r = measured("ordinary write of a topic with 2,000 older revisions", &mut c, &mut |c| write(c, "p4-long-old", "newest", None, None, None, None));
        assert!(r.starts_with("Written"), "{r}");
        assert_eq!(
            (older(&c, "p4-long-old"), q(&c, "SELECT count(*) FROM memory WHERE topic_key='p4-long-old' AND state='active' AND revision=2001 AND standing=0")),
            (2_000, 1),
            "the next revision follows the newest retained one and nothing else changed"
        );
    }
    assert!(problems.is_empty(), "{problems:#?}");
    done("P5 capacity", t0);
}

/// 0017 P4: the last standing slot under contention. Many connections to one database promote different topics at once while
/// the live count allows one: exactly one wins, the others keep an ordinary decision, and no event or counter is lost.
#[test]
#[ignore = "P4 load test: cargo test --test concurrency -- --ignored"]
fn the_last_standing_slot_goes_to_exactly_one_writer() {
    use membaton::evidence::{Bound, Proof, Verified};
    use membaton::policy::{Intent, Outcome};
    use membaton::scope::Host;
    const N: usize = 16;
    let _serial = serial();
    let dir = TempDir::new("slot");
    let path = dir.path().join("m.db");
    {
        let c = membaton::db::open(&path).unwrap();
        policy::clock(&c, T0).unwrap();
        for i in 0..N {
            c.execute(
                "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path)
                 VALUES ('codex', ?1, 'w', 'p', 'x', 0, 0, 0, 0, ?2)",
                rusqlite::params![format!("s{i}"), format!("T-s{i}")],
            )
            .unwrap();
        }
    }
    let s = membaton::settings::Settings { standing_per_project: 1, standing_per_project_window: 1000, ..Default::default() };
    let barrier = Barrier::new(N);
    let outcomes: Vec<(i64, i64)> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..N)
            .map(|i| {
                let (path, s, barrier) = (&path, &s, &barrier);
                sc.spawn(move || {
                    let mut c = membaton::db::open(path).unwrap();
                    let sid = format!("s{i}");
                    let g = gs("main", Some('a'));
                    let o = Origin { project_id: "p", worktree_id: "w", host: "codex", session_id: Some(&sid), trust: Trust::Agent, git: &g, daemon_token: None, language: None };
                    let topic = format!("topic-{i}");
                    let d = DecisionInput { topic_key: &topic, title: "rule", body: "body", evidence: None, expected_revision: Some(0), event_id: None };
                    let proof = Proof::Verified(Verified {
                        chosen: false,
                        strong: true,
                        attest: "a".repeat(64),
                        bound: Bound { host: Host::Codex, session: sid.clone(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: format!("T-{sid}"), cand: None },
                    });
                    let it = Intent { standing: Some(true), expected_state: Some("none"), proof: Some(&proof), observed: None };
                    barrier.wait();
                    loop {
                        match policy::write_decision_as(&mut c, &o, &d, &it, s, T0) {
                            Ok(Outcome::Written { id, .. }) => return (id, 1),
                            Ok(other) => panic!("{other:?}"),
                            Err(e) if e.to_string().contains("locked") || e.to_string().contains("busy") => std::thread::sleep(Duration::from_millis(5)),
                            Err(e) => panic!("{e}"),
                        }
                    }
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(outcomes.len(), N);
    let c = membaton::db::open(&path).unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM memory"), N as i64);
    assert_eq!(count(&c, "SELECT count(*) FROM memory WHERE standing=1"), 1, "exactly one live standing decision");
    assert_eq!(count(&c, "SELECT count(*) FROM standing_event WHERE kind='added'"), 1);
    assert_eq!(count(&c, "SELECT count(*) FROM memory WHERE standing=0 AND standing_note='limit_project'"), N as i64 - 1);
    assert_eq!(count(&c, "SELECT sum(standing_promotions) FROM session"), 1);
}

/// 0017 P4: quote reads of large transcripts run outside the database lock. Several sessions verify quotes in rollouts of more than
/// the 8 MiB window at once (their own items name their thread, with no record of the session in the window) while ordinary writes
/// and reads on the same daemon keep being answered.
#[test]
#[ignore = "P4 load test: cargo test --test concurrency -- --ignored"]
fn quote_reads_of_large_transcripts_leave_the_database_available() {
    use std::io::Write;
    const SESSIONS: usize = 6;
    let _serial = serial();
    let env = Env::start();
    let (t, r) = repo("quote-load");
    let said = "Please keep the report order stable, always.";
    for i in 0..SESSIONS {
        let sid = format!("q{i}");
        let tp = t.path().join(format!("{sid}.jsonl"));
        let mut f = std::io::BufWriter::new(std::fs::File::create(&tp).unwrap());
        writeln!(f, "{}", json!({"type": "session_meta", "payload": {"id": sid, "originator": "codex-tui"}})).unwrap();
        let pad = json!({"type": "turn_context", "payload": {"x": "p".repeat(100_000)}}).to_string();
        for _ in 0..100 {
            writeln!(f, "{pad}").unwrap();
        }
        let item = json!({"type": "UserMessage", "content": [{"type": "text", "text": said}]});
        writeln!(f, "{}", json!({"type": "event_msg", "payload": {"type": "item_completed", "thread_id": sid, "item": item}})).unwrap();
        f.flush().unwrap();
        let mut b = hreq("codex", "session-start", &sid, &r);
        b["transcript_path"] = json!(tp.to_string_lossy());
        env.hook_ok("session-start", &b);
    }
    env.hook_ok("session-start", &hreq("codex", "session-start", "plain", &r));
    let done = AtomicBool::new(false);
    let slowest = AtomicU64::new(0);
    std::thread::scope(|sc| {
        let workers: Vec<_> = (0..SESSIONS)
            .map(|i| {
                let env = &env;
                sc.spawn(move || {
                    let sid = format!("q{i}");
                    let args = json!({"topic_key": format!("rule-{i}"), "title": "Rule", "body": "Keep it stable.", "standing": true, "user_quote": "keep the report order stable", "expected_revision": 0, "expected_state": "none"});
                    let a = env.call_ok(Era::Init, "decision_upsert", args, None, Some(&sid));
                    assert_eq!(a["standing"], json!(true), "{a}");
                })
            })
            .collect();
        let env = &env;
        let (done, slowest) = (&done, &slowest);
        let ordinary = sc.spawn(move || {
            let mut calls = 0;
            while !done.load(Ordering::SeqCst) || calls < 20 {
                let t = Instant::now();
                let a = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": format!("plain-{calls}"), "title": "Note", "body": "b"}), None, Some("plain"));
                env.call_ok(Era::Init, "memory_get", json!({"id": a["id"]}), None, Some("plain"));
                slowest.fetch_max(t.elapsed().as_millis() as u64, Ordering::SeqCst);
                calls += 1;
            }
            calls
        });
        for w in workers {
            w.join().unwrap();
        }
        done.store(true, Ordering::SeqCst);
        let calls = ordinary.join().unwrap();
        eprintln!("0017 P4 quote load: {calls} ordinary write+read pairs meanwhile, slowest {} ms", slowest.load(Ordering::SeqCst));
    });
    assert_eq!(count(&env.db(), "SELECT count(*) FROM memory WHERE standing=1"), SESSIONS as i64);
}


/// 0017 P5 load run at the warning sizes (1000 decisions in the project, 20 projects of that size on the machine, tens of thousands of standing events):
/// the production text of the standing reads is checked by plan and by time, then hooks, ticks (age and drift review) and real commits overlap.
#[test]
#[ignore = "0017 P5 load run: cargo test --test concurrency p5_standing -- --ignored --nocapture"]
fn p5_standing_reads_notices_and_review_at_warning_size_beside_hooks_ticks_and_commits() {
    use membaton::{notice, review};
    let _serial = serial();
    let t0 = Instant::now();
    let home = TempDir::new("p5load");
    let (_rt, repo) = repo("p5load-repo");
    let core = Core::open(home.path(), "t".repeat(64), Settings::default(), common::loaded_git("git"), home.path().join("user")).unwrap().shared();
    let mh = daemon::Home { dir: home.path().to_path_buf(), test: true };
    let req = |sid: &str, ev: &str| HookRequest {
        host: "codex".into(),
        event: ev.into(),
        session_id: sid.into(),
        cwd: repo.to_string_lossy().into_owned(),
        source: (ev == "session-start").then(|| "startup".into()),
        ..Default::default()
    };
    let now = policy::wall_ms();
    for c in 0..CLIENTS {
        let a = core.hook_at(Host::Codex, &req(&format!("c{c:02}"), "session-start"), now);
        assert!(a.log.is_none(), "{a:?}");
    }
    let project: String = core.conn().query_row("SELECT project_id FROM session LIMIT 1", [], |r| r.get(0)).unwrap();
    // seed: the real project (970 ordinary, 30 standing: 10 aged, 19 naming a missing path, 1 naming src/late.rs), 20 other projects of 1000
    let late_id;
    {
        let c = core.conn();
        let tx = c.unchecked_transaction().unwrap();
        let put = |proj: &str, i: usize, body: &str, standing: bool, verified: i64| {
            let id = insert_decision(&tx, proj, policy::next_seq(&tx).unwrap(), &format!("t{i}"), &format!("Rule {i}"), body, if standing { policy::STANDING_EXPIRES } else { now + 300 * D });
            if standing {
                tx.execute("UPDATE memory SET standing = 1, trust = 'user', verified_ms = ?2 WHERE id = ?1", rusqlite::params![id, verified]).unwrap();
            }
            id
        };
        for i in 0..970 {
            put(&project, i, "b", false, now);
        }
        for i in 0..10 {
            put(&project, 970 + i, "aged", true, now - 200 * D);
        }
        for i in 0..19 {
            put(&project, 980 + i, &format!("Keep src/missing{i}.rs in step."), true, now - D);
        }
        late_id = put(&project, 999, "Keep src/late.rs in step.", true, now - D);
        // 20 000 forgotten rows of the real project, each its own root, a hundred of them standing: the list's root read must stay a range of its index
        for i in 0..20_000usize {
            let id = put(&project, 2000 + i, "gone", i % 200 == 0, now - 100 * D);
            tx.execute("UPDATE memory SET state = 'forgotten', forgotten_from = 'active', forget_root_id = ?1, state_changed_ms = ?2 WHERE id = ?1", rusqlite::params![id, now]).unwrap();
        }
        for p in 0..20 {
            let name = format!("noise-{p:02}");
            tx.execute("INSERT INTO scope(id, kind, project_id, display_path, last_seen_ms) VALUES (?1, 'project', ?1, ?2, 0)", rusqlite::params![name, format!("D:/noise/{p}")]).unwrap();
            for i in 0..995 {
                put(&name, i, "b", false, now);
            }
            for i in 0..5 {
                put(&name, 995 + i, "aged", true, now - 200 * D);
            }
            for i in 0..1500 {
                let seq = policy::next_seq(&tx).unwrap();
                tx.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, ?2, 0, 'added', ?3)", rusqlite::params![seq, name, now]).unwrap();
                let _ = i;
            }
        }
        for i in 0..3000 {
            let seq = policy::next_seq(&tx).unwrap();
            let kind = ["added", "changed", "flagged"][i % 3];
            tx.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, ?2, ?3, ?4, ?5)", rusqlite::params![seq, project, late_id, kind, now]).unwrap();
        }
        tx.commit().unwrap();
    }
    // the plans of the production text: a range of its index, never a scan of the table (the page's root list is a bounded input, not memory)
    {
        let c = core.conn();
        // this page's 500 distinct roots out of the project's 20 000 forgotten rows: the first 500, of which ids 0, 200 and 400 of the batch are standing
        let roots: Vec<i64> = c.prepare("SELECT id FROM memory WHERE project_id = ?1 AND state = 'forgotten' ORDER BY id LIMIT 500").unwrap().query_map([&project], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(roots.len(), 500);
        let roots_json = format!("[{}]", roots.iter().map(i64::to_string).collect::<Vec<_>>().join(","));
        let p: &dyn rusqlite::ToSql = &project;
        let (n, one, big): (&dyn rusqlite::ToSql, &dyn rusqlite::ToSql, &dyn rusqlite::ToSql) = (&now, &1i64, &30i64);
        let kind: &dyn rusqlite::ToSql = &"added";
        let cutoff: &dyn rusqlite::ToSql = &(now - 180 * D);
        // (name, production text, arguments, the index its plan must search, the rows it must return)
        type Case<'a> = (&'a str, &'a str, Vec<&'a dyn rusqlite::ToSql>, &'a str, usize);
        let cases: Vec<Case> = vec![
            ("standing_first", policy::STANDING_FIRST_SQL, vec![p, n, big], "standing_order", 30),
            ("standing_ids", policy::STANDING_IDS_SQL, vec![p, n], "standing_order", 30),
            ("age_due", review::AGE_DUE_SQL, vec![p, cutoff, big], "standing_order", 10),
            ("standing_roots", policy::STANDING_ROOTS_SQL, vec![p, &roots_json], "memory_live", 3),
            ("notice_counts", notice::STANDING_COUNTS_SQL, vec![p, &0i64], "standing_notice", 3),
            ("notice_titles", notice::STANDING_TITLES_SQL, vec![p, &0i64, kind, one], "standing_notice", 1),
        ];
        for (name, sql, args, index, expected) in cases {
            let plan = query_plan(&c, sql, &args);
            // the table-valued json_each of the page's roots is the one bounded input that may be listed as a scan
            assert!(plan.contains("SEARCH") && plan.contains(index) && !plan.split("; ").any(|l| l.starts_with("SCAN") && !l.starts_with("SCAN json_each")), "{name}: {plan}");
            let t = Instant::now();
            let mut st = c.prepare(sql).unwrap();
            let rows = st.query_map(args.as_slice(), |_| Ok(())).unwrap().collect::<Result<Vec<_>, _>>().unwrap().len();
            let took = t.elapsed();
            eprintln!("P5 plan {name}: {plan}; {rows} rows in {took:?}");
            assert_eq!(rows, expected, "{name}: the rows it returns");
            assert!(took < Duration::from_secs(2), "{name} took {took:?}");
        }
    }
    // overlap, first deterministically: the drift review reads the files with no connection held; while it waits there, hooks of the other
    // sessions must complete (at least a dozen of them), and a real commit moves the HEAD so its result is discarded and read again later
    let late_dir = repo.join("src");
    std::fs::create_dir_all(&late_dir).unwrap();
    let in_probe = AtomicBool::new(false);
    let during = AtomicUsize::new(0);
    let probe_wait = Duration::from_secs(60);
    std::thread::scope(|sc| {
        let probe = sc.spawn(|| {
            review::run_with(&core, policy::wall_ms(), &|| {
                in_probe.store(true, Ordering::SeqCst);
                let until = Instant::now() + probe_wait;
                while during.load(Ordering::SeqCst) < 12 {
                    assert!(Instant::now() < until, "no hook finished while the review was probing: {} done", during.load(Ordering::SeqCst));
                    std::thread::sleep(Duration::from_millis(10));
                }
                commit(&repo, "during-probe");
            })
            .unwrap();
        });
        let until = Instant::now() + probe_wait;
        while !in_probe.load(Ordering::SeqCst) {
            assert!(!probe.is_finished() || in_probe.load(Ordering::SeqCst), "the review ended without probing");
            assert!(Instant::now() < until, "the review never reached its probe");
            std::thread::sleep(Duration::from_millis(5));
        }
        for i in 0..16 {
            let a = core.hook_at(Host::Codex, &req(&format!("c{:02}", i % CLIENTS), "prompt"), policy::wall_ms());
            assert!(a.log.is_none(), "{a:?}");
            during.fetch_add(1, Ordering::SeqCst);
        }
        probe.join().unwrap();
    });
    assert_eq!(count(&core.conn(), "SELECT count(*) FROM decision_flag WHERE kind = 'drift'"), 0, "the HEAD moved while probing: nothing was applied");
    // then hooks (new sessions and prompts), ticks with the review, and commits run free, each wait bounded and the loops stopped on a panic
    let stop = AtomicBool::new(false);
    let ticks = AtomicUsize::new(0);
    let slowest_hook = Mutex::new(Duration::ZERO);
    let waited = |what: &str, ok: &dyn Fn() -> bool| {
        let until = Instant::now() + Duration::from_secs(120);
        while !ok() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    std::thread::scope(|sc| {
        let _stop = SetOnDrop(&stop);
        let ticker = sc.spawn(|| {
            let _stop = OnPanic(&stop);
            while !stop.load(Ordering::SeqCst) {
                core.tick(&mh, policy::wall_ms());
                ticks.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let committer = sc.spawn(|| {
            let _stop = OnPanic(&stop);
            waited("two ticks", &|| ticks.load(Ordering::SeqCst) >= 2 || stop.load(Ordering::SeqCst));
            for i in 0..6 {
                if i == 2 {
                    std::fs::write(late_dir.join("late.rs"), "x").unwrap();
                    git(&repo, &["add", "src/late.rs"]);
                    git(&repo, &["commit", "-q", "-m", "late"]);
                } else {
                    commit(&repo, &format!("file{i}"));
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        let hooks: Vec<_> = (0..8)
            .map(|c| {
                let (core, req, slowest_hook, stop) = (&core, &req, &slowest_hook, &stop);
                sc.spawn(move || {
                    let _stop = OnPanic(stop);
                    for i in 0..25 {
                        let sid = format!("c{:02}", (c * 2 + i) % CLIENTS);
                        let (ev, sid) = if i % 5 == 0 { ("session-start", format!("n{c}-{i}")) } else { ("prompt", sid) };
                        let t = Instant::now();
                        let a = core.hook_at(Host::Codex, &req(&sid, ev), policy::wall_ms());
                        assert!(a.log.is_none(), "{a:?}");
                        let took = t.elapsed();
                        let mut s = slowest_hook.lock().unwrap();
                        *s = (*s).max(took);
                    }
                })
            })
            .collect();
        let mut failed = Vec::new();
        for h in hooks {
            failed.extend(h.join().err());
        }
        // the hooks are done: a hook thread that stopped the others by panicking must not hide behind the settled ticks below
        let committed = committer.join();
        let seen = ticks.load(Ordering::SeqCst);
        if failed.is_empty() && committed.is_ok() {
            // a few more ticks after the last commit settle the final HEAD
            waited("the final ticks", &|| ticks.load(Ordering::SeqCst) >= seen + 3);
        }
        stop.store(true, Ordering::SeqCst);
        let ticked = ticker.join();
        assert!(failed.is_empty() && committed.is_ok() && ticked.is_ok(), "a hook, the committer or the ticker panicked");
    });
    let c = core.conn();
    let n = |sql: &str| count(&c, sql);
    assert_eq!(n("SELECT count(*) FROM decision_flag WHERE kind = 'age'"), 110, "10 in the project and 5 in each of 20 others, each once");
    assert_eq!(n("SELECT count(*) FROM decision_flag WHERE kind = 'drift'"), 19, "the 19 missing paths; the late file was committed");
    assert_eq!(n("SELECT count(*) FROM (SELECT memory_id FROM standing_event WHERE kind = 'flagged' AND memory_id <> ?1 GROUP BY memory_id HAVING count(*) > 1)".replace("?1", &late_id.to_string()).as_str()), 0, "never a second flagged event for a row");
    let late: Vec<String> = c.prepare("SELECT kind FROM standing_event WHERE memory_id = ?1 AND at_ms >= ?2 AND seq > (SELECT max(seq) - 200 FROM standing_event) ORDER BY seq").unwrap().query_map(rusqlite::params![late_id, now], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(late.iter().filter(|k| *k == "unflagged").count() == 1 && n(&format!("SELECT count(*) FROM decision_flag WHERE memory_id = {late_id}")) == 0, "{late:?}");
    let hs = *slowest_hook.lock().unwrap();
    eprintln!("P5 load: {} ticks, slowest hook {hs:?}", ticks.load(Ordering::SeqCst));
    assert!(hs < Duration::from_secs(30), "a hook waited {hs:?}");
    assert_eq!(n("SELECT count(*) FROM pragma_integrity_check WHERE integrity_check <> 'ok'"), 0);
    done("P5 standing load", t0);
}


// ---- 0020 P8 whole-change review, finding 4: one check beside a few thousand pending sessions ----

/// A few thousand pending sessions of one worktree, each with one closed, attributed turn and an owed handoff as the hooks leave them: most of them
/// closed past the startup retention (dropped without a call, one `dropped_old` row each), a tenth recent (called). Checks run until none is pending while prompt hooks of the same worktree come in
/// (each marks every pending session of it): the duration of each check and the longest wait of a hook are the evidence, printed for the
/// private log, never asserted tightly.
#[cfg(debug_assertions)]
#[test]
#[ignore = "0020 P8 load run, a few minutes in a debug build: cargo test --test concurrency p8_a_few_thousand -- --ignored --nocapture"]
fn p8_a_few_thousand_pending_sessions_are_checked_beside_hook_clients() {
    use membaton::summarizer::{self, backend::fake::Fake};
    let _g = serial();
    let t0 = Instant::now();
    const N: usize = 3000;
    let home = TempDir::new("p8big");
    let (_repo_dir, r) = repo("p8big");
    let file = json!({"summarizer": {"backends": ["anthropic"]}, "limits": {"decisions_per_project": 100000}});
    std::fs::write(home.path().join("settings.json"), file.to_string()).unwrap();
    let core = Core::open(home.path(), "t".repeat(64), membaton::settings::load_from_env(home.path()).settings, common::loaded_git("git"), home.path().join("user")).unwrap().shared();
    let fake = Fake::new([]);
    core.summarizer.set_test_backend("anthropic", Arc::new(Doc(fake.clone())));
    let req = |ev: &str, sid: &str, tp: Option<&Path>| HookRequest {
        host: "codex".into(),
        event: ev.into(),
        session_id: sid.into(),
        cwd: r.to_string_lossy().into(),
        transcript_path: tp.map(|p| p.to_string_lossy().into_owned()),
        source: (ev == "session-start").then(|| "startup".into()),
        ..HookRequest::default()
    };
    // a hook client's active prompt is the host's redelivery of one turn: a stable synthetic identity per client, so each stays inside one open turn
    let client_prompt = |c: usize| HookRequest { rid: membaton::hookcli::request_digest(Host::Codex, &json!({"turn_id": format!("turn-client-{c}")})), ..req("prompt", &format!("c{c}"), None) };
    let now = policy::wall_ms();
    // one real pending session, then its row and file cloned: every hook and git read of a real session is not repeated thousands of times
    let template = home.path().join("t0.jsonl");
    std::fs::write(&template, format!("{}\n", json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": "work of the template"}]}}}))).unwrap();
    turn_hooks(&core, &r, "T0000", &template, "turn-T0000", true, now);
    summarizer::turn::attribute(&core).unwrap();
    let cols: Vec<String> = core.conn().prepare("PRAGMA table_info(session)").unwrap().query_map([], |r| r.get::<_, String>(1)).unwrap().map(Result::unwrap).collect();
    let select: Vec<String> = cols
        .iter()
        .map(|c| match c.as_str() {
            "session_id" => "?1".into(),
            "transcript_path" => "?2".into(),
            "stop_seq" => "?3".into(),
            "last_seen_ms" => "?4".into(),
            "pending_ms" => "?5".into(),
            "handoff" => "1".into(),
            c => c.to_string(),
        })
        .collect();
    // the template's closed, attributed turn is copied for each clone with its own session key and close time (identity, text and attribution as they are)
    let tcols: Vec<String> = core.conn().prepare("PRAGMA table_info(turn)").unwrap().query_map([], |r| r.get::<_, String>(1)).unwrap().map(Result::unwrap).collect();
    let tselect: Vec<String> = tcols
        .iter()
        .map(|c| match c.as_str() {
            "session_id" => "?1".into(),
            "captured_ms" => "?2".into(),
            "closed_ms" => "?2 + 1000".into(),
            c => c.to_string(),
        })
        .collect();
    let fresh_every = 10;
    let mut fresh = 0;
    {
        let c = core.conn();
        let tx = c.unchecked_transaction().unwrap();
        let mut st = tx.prepare(&format!("INSERT INTO session({}) SELECT {} FROM session WHERE session_id = 'T0000'", cols.join(", "), select.join(", "))).unwrap();
        let mut tt = tx.prepare(&format!("INSERT INTO turn({}) SELECT {} FROM turn WHERE session_id = 'T0000'", tcols.join(", "), tselect.join(", "))).unwrap();
        for i in 1..N {
            let (sid, tp) = (format!("T{i:04}"), home.path().join(format!("t{i}.jsonl")));
            std::fs::copy(&template, &tp).unwrap();
            let recent = i % fresh_every == 0;
            let at = if recent { now - 20 * 60_000 } else { now - 40 * policy::DAY };
            let age = std::time::SystemTime::now() - Duration::from_millis((now - at) as u64);
            std::fs::File::options().write(true).open(&tp).unwrap().set_modified(age).unwrap();
            st.execute(rusqlite::params![sid, tp.to_string_lossy(), i as i64 + 10, at, now - 30 * 60_000]).unwrap();
            // an old turn closed 40 days ago (past the 30 days of the daemon's startup retention), a recent one 20 minutes ago
            tt.execute(rusqlite::params![sid, at - 1000]).unwrap();
            fresh += usize::from(recent);
        }
        drop((st, tt));
        tx.commit().unwrap();
    }
    let pending = |c: &Connection| -> i64 { c.query_row("SELECT count(*) FROM session WHERE pending_ms IS NOT NULL", [], |r| r.get(0)).unwrap() };
    assert_eq!(pending(&core.conn()), N as i64);
    assert_eq!(core.conn().query_row("SELECT count(*) FROM turn WHERE closed_ms IS NOT NULL AND stop_worktree IS NOT NULL", [], |r| r.get::<_, i64>(0)).unwrap(), N as i64, "every session holds one closed, attributed turn");
    // a valid high-water mark, so the age of the old turns can be judged
    policy::clock(&core.conn(), now).unwrap();
    let stop = AtomicBool::new(false);
    let slowest_hook = AtomicU64::new(0);
    let mut checks: Vec<Duration> = Vec::new();
    std::thread::scope(|sc| {
        for c in 0..4 {
            let (core, client_prompt, stop, slowest_hook) = (&core, &client_prompt, &stop, &slowest_hook);
            sc.spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let t = Instant::now();
                    core.hook_at(Host::Codex, &client_prompt(c), policy::wall_ms());
                    slowest_hook.fetch_max(t.elapsed().as_millis() as u64, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
        }
        let _stop = SetOnDrop(&stop);
        for _ in 0..80 {
            let t = Instant::now();
            summarizer::check(&core, &policy::wall_ms);
            checks.push(t.elapsed());
            if pending(&core.conn()) == 0 {
                break;
            }
        }
    });
    let n = |sql: &str| -> i64 { core.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM session WHERE pending_ms IS NOT NULL"), 0, "the backlog is drained");
    // the template and the recent clones are called; the old turns are dropped for age, one row for each session, without a call
    let old = (N - 1 - fresh) as i64;
    assert_eq!(fake.inputs().len(), fresh + 1);
    assert_eq!(n("SELECT count(*) FROM summary_log WHERE outcome = 'dropped_old'"), old, "one dropped_old row for each old session");
    assert_eq!(n("SELECT count(*) FROM summary_log WHERE outcome = 'dropped_old' AND dropped_turns = 1"), old);
    assert_eq!(n("SELECT sum(dropped_turns) FROM summary_log WHERE outcome = 'dropped_old'"), old, "the old turns, exactly");
    // the hook clients' own sessions (c0 to c3) redeliver one open turn each and never get a Stop: no closed work, so never pending or due; the backlog is the T sessions
    assert_eq!(n("SELECT count(*) FROM turn WHERE session_id LIKE 'c%' AND closed_ms IS NULL"), 4, "each client holds its one open turn");
    assert_eq!(n("SELECT count(*) FROM turn WHERE session_id LIKE 'c%' AND closed_ms IS NOT NULL"), 0, "and no closed predecessor");
    assert_eq!(n("SELECT count(*) FROM turn WHERE session_id LIKE 'T%'"), 0, "no turn of the backlog is left unreconciled");
    assert_eq!(n("SELECT count(*) FROM session WHERE session_id LIKE 'T%' AND (pending_ms IS NOT NULL OR handoff <> 0)"), 0);
    let ic: String = core.conn().query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(ic, "ok");
    let (total, longest) = (checks.iter().sum::<Duration>(), checks.iter().max().copied().unwrap_or_default());
    let hs = Duration::from_millis(slowest_hook.load(Ordering::SeqCst));
    eprintln!("P8 big backlog: {N} pending sessions, {} calls, {} dropped, {} checks, total {total:?}, longest check {longest:?}, longest hook wait {hs:?}", fake.inputs().len(), N - 1 - fresh, checks.len());
    assert!(longest < Duration::from_secs(120), "a check took {longest:?}");
    assert!(hs < Duration::from_secs(30), "a hook waited {hs:?}");
    done("P8 big backlog", t0);
}

// ---- 0041 spec 9: the items of summaries under load ----

/// A project's ordinary items inserted as rows, their search rows with them: `n` live ones of the four kinds.
fn seed_items(c: &Connection, project: &str, n: usize) {
    let now = policy::wall_ms();
    let tx = c.unchecked_transaction().unwrap();
    let base: i64 = tx.query_row("SELECT CAST(v AS INTEGER) FROM meta WHERE k='next_seq'", [], |r| r.get(0)).unwrap();
    {
        let mut insert = tx
            .prepare(
                "INSERT INTO memory(seq, project_id, kind, topic_key, title, body, words, norm_text, fts_text, trust, revision, chain_created_ms,
                   host, occurred_ms, verified_ms, created_ms, expires_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'agent', 1, ?10, 'codex', ?10, ?10, ?10, ?11)",
            )
            .unwrap();
        for i in 0..n {
            let kind = ["decision", "fact", "lesson", "reference"][i % 4];
            let topic = (kind == "decision").then(|| format!("seed-{i}"));
            let (title, body, words) = (format!("report order {}", word(i)), format!("the report order stays total descending in run {}", word(i)), "보고 순서 sorting");
            let (norm, fts) = msearch::index_row(&title, &format!("{body}\n{words}"));
            insert.execute(params![base + i as i64, project, kind, topic, title, body, words, norm, fts, now, now + 90 * policy::DAY]).unwrap();
        }
    }
    tx.execute("UPDATE meta SET v = ?1 WHERE k='next_seq'", [base + n as i64]).unwrap();
    tx.commit().unwrap();
}

/// The fake behind a clock: when the call was dispatched.
#[cfg(debug_assertions)]
struct Dispatched(Arc<membaton::summarizer::backend::fake::Fake>, Mutex<Option<Instant>>);

#[cfg(debug_assertions)]
impl membaton::summarizer::backend::Backend for Dispatched {
    fn call(&self, req: &membaton::summarizer::backend::Request) -> membaton::summarizer::backend::Reply {
        *self.1.lock().unwrap() = Some(Instant::now());
        membaton::summarizer::backend::Backend::call(&*self.0, req)
    }
}

/// The known items of an input in a project of 10,000: the time from the check to the dispatch holds all of the input's assembly, the
/// document, the git facts and the part, so the part alone is within it.
#[cfg(debug_assertions)]
#[test]
#[ignore = "0041 load test: cargo test --test concurrency known_items -- --ignored --nocapture"]
fn known_items_of_ten_thousand_are_listed_within_a_second() {
    use membaton::summarizer::{self, backend::fake::Fake};
    let _g = serial();
    let t0 = Instant::now();
    let home = TempDir::new("k10");
    let (_repo_dir, r) = repo("k10");
    let mut file_json = limits();
    file_json["summarizer"] = json!({"backends": ["anthropic"]});
    std::fs::write(home.path().join("settings.json"), file_json.to_string()).unwrap();
    let core = Core::open(home.path(), "t".repeat(64), membaton::settings::load_from_env(home.path()).settings, common::loaded_git("git"), home.path().join("user")).unwrap();
    let fake = Fake::new([]);
    let backend = Arc::new(Dispatched(fake.clone(), Mutex::new(None)));
    core.summarizer.set_test_backend("anthropic", backend.clone());
    let tp = home.path().join("k.jsonl");
    std::fs::write(&tp, "").unwrap();
    let w = policy::wall_ms();
    let req = |sid: &str, ev: &str, text: &str, id: usize| HookRequest {
        host: "codex".into(),
        event: ev.into(),
        session_id: sid.into(),
        cwd: r.to_string_lossy().into(),
        transcript_path: Some(tp.to_string_lossy().into_owned()),
        source: (ev == "session-start").then(|| "startup".into()),
        rid: membaton::hookcli::request_digest(Host::Codex, &json!({"turn_id": format!("{sid}-{id}")})),
        prompt: (ev == "prompt").then(|| text.to_string().into()),
        answer: (ev == "stop").then(|| "done".to_string().into()),
        ..HookRequest::default()
    };
    core.hook_at(Host::Codex, &req("S", "session-start", "", 0), w);
    let project = core.bind(None, Some("S")).unwrap().project_id.clone();
    seed_items(&core.conn(), &project, 10_000);
    for (i, text) in ["the report order total descending", "보고 순서 sorting in the report", "which run keeps the order", "report order again"].iter().enumerate() {
        core.hook_at(Host::Codex, &req("S", "prompt", text, i), w);
        core.hook_at(Host::Codex, &req("S", "stop", "", i), w);
    }
    // another session of the worktree: the pending work of S is due
    core.hook_at(Host::Codex, &req("M", "session-start", "", 0), w);
    core.hook_at(Host::Codex, &req("M", "prompt", "next", 0), w);
    summarizer::turn::attribute(&core).unwrap();
    let start = Instant::now();
    summarizer::check(&core, &policy::wall_ms);
    let took = backend.1.lock().unwrap().expect("one call") - start;
    let input = fake.inputs()[0].clone();
    let part = part(&input, "known_items");
    eprintln!("0041 load: input assembled with {} known items in {took:?}", part.lines().count());
    assert!((10..=20).contains(&part.lines().count()), "{part}");
    assert!(took < Duration::from_secs(1), "{took:?}");
    done("known items", t0);
}

/// Memory off of a session whose summaries stored 1,000 items, half of them over an agent's row that comes back, beside hook clients.
#[test]
#[ignore = "0041 load test: cargo test --test concurrency memory_off_of -- --ignored --nocapture"]
fn memory_off_of_a_thousand_summary_items_ends_within_a_second_beside_hook_clients() {
    const ITEMS: usize = 1000;
    let _g = serial();
    let t0 = Instant::now();
    let home = TempDir::new("off");
    let (_repo_dir, r) = repo("off");
    let core = Core::open(home.path(), "t".repeat(64), Settings::default(), common::loaded_git("git"), home.path().join("user")).unwrap();
    let req = |sid: &str, ev: &str| HookRequest { host: "codex".into(), event: ev.into(), session_id: sid.into(), cwd: r.to_string_lossy().into(), ..HookRequest::default() };
    let hook = |sid: &str, ev: &str| {
        let t = Instant::now();
        let resp = core.hook(Host::Codex, &req(sid, ev));
        assert!(resp.log.is_none(), "{ev} by {sid}: {:?}", resp.log);
        t.elapsed()
    };
    hook("X", "session-start");
    for c in 0..CLIENTS {
        hook(&format!("t{c:02}"), "session-start");
    }
    let project = core.bind(None, Some("X")).unwrap().project_id.clone();
    // the older half: agent rows that the summary items superseded
    seed_items(&core.conn(), &project, ITEMS / 2);
    {
        let c = core.conn();
        let now = policy::wall_ms();
        let tx = c.unchecked_transaction().unwrap();
        tx.execute("UPDATE memory SET state = 'superseded', state_changed_ms = ?1", [now]).unwrap();
        let base: i64 = tx.query_row("SELECT CAST(v AS INTEGER) FROM meta WHERE k='next_seq'", [], |r| r.get(0)).unwrap();
        let older: Vec<i64> = tx.prepare("SELECT id FROM memory ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        for i in 0..ITEMS {
            let (title, body) = (format!("summary item {}", word(i)), format!("stored by a summary in run {}", word(i)));
            let (norm, fts) = msearch::index_row(&title, &body);
            let thread = older.get(i);
            tx.execute(
                "INSERT INTO memory(seq, project_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id, occurred_ms,
                   verified_ms, created_ms, expires_ms, thread, by_summary, source_turn, source_ms)
                 VALUES (?1, ?2, 'fact', ?3, ?4, ?5, ?6, 'agent', ?7, ?8, 'codex', 'X', ?8, ?8, ?8, ?9, ?10, 1, ?1, ?8)",
                params![base + i as i64, project, title, body, norm, fts, if thread.is_some() { 2 } else { 1 }, now, now + 90 * policy::DAY, thread],
            )
            .unwrap();
        }
        tx.execute("UPDATE meta SET v = ?1 WHERE k='next_seq'", [base + ITEMS as i64]).unwrap();
        tx.commit().unwrap();
    }
    let n = |sql: &str| -> i64 { core.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM memory WHERE by_summary=1 AND state='active'"), ITEMS as i64);
    let (stop, hooks) = (AtomicBool::new(false), AtomicUsize::new(0));
    let (off, slowest_hook) = std::thread::scope(|sc| {
        let workers: Vec<_> = (0..CLIENTS)
            .map(|c| {
                let (hook, stop, hooks) = (&hook, &stop, &hooks);
                sc.spawn(move || {
                    let _stop = OnPanic(stop);
                    let (sid, mut slowest) = (format!("t{c:02}"), Duration::ZERO);
                    while !stop.load(Ordering::SeqCst) {
                        slowest = slowest.max(hook(&sid, "prompt"));
                        hooks.fetch_add(1, Ordering::SeqCst);
                    }
                    slowest
                })
            })
            .collect();
        let _stop = SetOnDrop(&stop);
        let until = Instant::now() + Duration::from_secs(60);
        while hooks.load(Ordering::SeqCst) < CLIENTS {
            assert!(Instant::now() < until && !stop.load(Ordering::SeqCst), "the clients did not start");
            std::thread::sleep(Duration::from_millis(1));
        }
        let t = Instant::now();
        membaton::exclusion::turn_off(&core, "codex", "X").unwrap();
        let off = t.elapsed();
        stop.store(true, Ordering::SeqCst);
        (off, workers.into_iter().map(|h| h.join().unwrap()).max().unwrap())
    });
    assert_eq!(n("SELECT count(*) FROM memory WHERE by_summary=1"), 0, "every summary item is gone");
    assert_eq!(n("SELECT count(*) FROM memory WHERE state='active' AND aside=0"), (ITEMS / 2) as i64, "and what they replaced is back");
    let ic: String = core.conn().query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(ic, "ok");
    eprintln!("0041 load: memory off of {ITEMS} items {off:?}, slowest of {} hooks {slowest_hook:?}", hooks.load(Ordering::SeqCst));
    assert!(off < Duration::from_secs(1), "{off:?}");
    // the shortest limit the plugins give a prompt hook
    assert!(slowest_hook < Duration::from_secs(5), "a hook waited {slowest_hook:?}");
    done("memory off", t0);
}

/// 0061: what the choice for a new session reads, in a worktree of 200 live works with five entries each, 10,000 turns, a fifth of them or all
/// waiting, one a minute or all within three hours, and 2,000 edits of agents. One work was last touched before all others, so that the moments of the
/// worktree are read to the limit.
#[test]
#[ignore = "0061 load test: cargo test --release --test concurrency the_work_that_counts -- --ignored --nocapture"]
fn the_work_that_counts_is_found_among_two_hundred_within_50_ms() {
    let _g = serial();
    for waiting in ["i % 5 = 0", "1"] {
        for apart_ms in [60_000, 1_000] {
            choice_among_two_hundred(waiting, apart_ms);
        }
    }
}

fn choice_among_two_hundred(waiting: &str, apart_ms: i64) {
    let home = TempDir::new("counts");
    let c = membaton::db::open(&home.path().join("m.db")).unwrap();
    let now = 1_800_000_000_000i64;
    c.execute_batch(&format!(
        "BEGIN;
         INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex', 'S', 'w', 'p', 'c', 1, 1, 0, 1);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
         INSERT INTO handoff(id, worktree_id, project_id, goal, goal_ms, revision, base_rev, updated_ms, expires_ms, host) SELECT i, 'w', 'p', 'goal ' || i, 1, i, i, 1, {now} + 9000000, 'codex' FROM n;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 999)
         INSERT INTO handoff_item(id, work_id, section, text, host, written_ms) SELECT i + 1, i / 5 + 1, 'next', 'entry ' || i, 'codex', 1 FROM n;
         CREATE TEMP TABLE m AS WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 9999)
           SELECT i, CASE WHEN i = 0 THEN 1 WHEN i >= 9870 THEN 200 ELSE 2 + i % 198 END AS work, {now} - (10000 - i) * {apart_ms} AS at FROM n;
         INSERT INTO work_turn(work_id, host, session_id, turn, came_ms, closed_ms) SELECT work, 'codex', 'S', i, at, at FROM m WHERE NOT ({waiting}) OR i = 0;
         INSERT INTO turn(host, session_id, turn, captured_ms, closed_ms, worktree_id, work_id) SELECT 'codex', 'S', i, at, at, 'w', work FROM m WHERE {waiting} AND i > 0;
         INSERT INTO handoff_rev(work_id, revision, actor, host, session_id, at_ms) SELECT work, 1000 + i, 'agent', 'codex', 'S', at FROM m WHERE i % 5 = 1;
         COMMIT;"
    ))
    .unwrap();
    membaton::db::refresh_stats(&c).unwrap();
    let mut took = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        // within three hours all but the first are within two hours of work, and several count
        assert_eq!(membaton::handoff::counting_work(&c, "p", "w", now).unwrap(), (apart_ms == 60_000).then_some(200));
        took.push(t.elapsed());
    }
    eprintln!("0061 load: the choice among 200 works and 10,000 turns, waiting where {waiting}, {apart_ms} ms apart, took {:?} first and {:?} at most", took[0], took.iter().max().unwrap());
    assert!(cfg!(debug_assertions) || took.iter().all(|t| *t <= Duration::from_millis(50)), "{took:?}");
}
