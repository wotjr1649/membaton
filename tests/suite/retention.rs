//! 0022 P3 (spec sections 5 and 6): the retention drop of closed, unconsumed turns, its marks, retry units, holds and log, and its place in the
//! scheduler check and the daemon tick. Synthetic hook inputs only; a test home per test and the in-process fake backend. The startup
//! retention is 2 hours in these tests so that every age fits inside the one-day window of the clock rule.
#![cfg(debug_assertions)]
use crate::common;

use common::*;
use membaton::core::Core;
use membaton::daemon::Home;
use membaton::hook::HookRequest;
use membaton::scope::{Git, Host};
use membaton::summarizer::backend::fake::{Fake, Step, checkpoint};
use membaton::summarizer::backend::{Backend, Reply, Request};
use membaton::summarizer::{self};
use membaton::{exclusion, git as mgit, hookcli, policy, settings};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

const MIN: i64 = 60_000;
const HR: i64 = 60 * MIN;
/// retention.checkpoint of every lab at its start.
const R: i64 = 2 * HR;
const HOSTS: [Host; 2] = [Host::Claude, Host::Codex];
const DTOKEN: &str = "5f1c0e9a7b3d2c4e6f8a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";

fn real_git() -> Git {
    let reg = mgit::registry_install_path().expect("Git for Windows is registered");
    loaded_git(mgit::choose_git(Some(&reg), None).expect("git.exe"))
}

/// The in-process fake still scripts its answers in the retired checkpoint shape (changed, why, verified, open, next); the summarizer now reads the edit of the
/// handoff document (skip, goal, goal_done, add{changed, agreed, tried, open, next}, remove, conflicts). This puts a scripted answer of the old shape into the new one
/// (why becomes one agreed item, verified the tried items) and leaves any other text as it is, so a malformed script stays malformed.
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
struct Doc(Arc<Fake>);

impl Backend for Doc {
    fn call(&self, req: &Request) -> Reply {
        let mut r = self.0.call(req);
        if let Ok(a) = &mut r.result {
            a.text = crate::common::current_shape(&reshape(&a.text), req.input);
        }
        r
    }
}

/// A backend that runs one closure when its next call arrives (the call is then answered by the fake).
struct Tap {
    inner: Arc<Fake>,
    once: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Backend for Tap {
    fn call(&self, req: &Request) -> Reply {
        let f = self.once.lock().unwrap().take();
        if let Some(f) = f {
            f();
        }
        Doc(self.inner.clone()).call(req)
    }
}

struct Lab {
    core: Arc<Core>,
    fake: Arc<Fake>,
    repo: PathBuf,
    t: i64,
    dir: TempDir,
}

fn open(dir: &Path, fake: &Arc<Fake>) -> Arc<Core> {
    let home = dir.join("home");
    let s = settings::load(&home, &|_| None).settings;
    let mut core = Core::open(&home, DTOKEN.into(), s, real_git(), dir.join("userhome")).unwrap();
    // the language rule runs as on a Korean system, whatever this machine's locale
    core.language = membaton::language::Language::of(Some(("ko-KR", "Korean")));
    let core = Arc::new(core);
    for b in settings::BACKENDS {
        core.summarizer.set_test_backend(b, Arc::new(Doc(fake.clone())));
    }
    core
}

impl Lab {
    /// `extra` overrides summarizer keys. No session is due by idle time unless the test says so (idle_minutes 1440).
    fn new(extra: Value) -> Lab {
        let dir = TempDir::new("retention");
        let repo = dir.path().join("repo");
        new_repo(&repo);
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        let mut sum = json!({"backends": ["anthropic"], "idle_minutes": 1440});
        for (k, v) in extra.as_object().unwrap() {
            sum[k] = v.clone();
        }
        std::fs::write(dir.path().join("home").join("settings.json"), json!({"summarizer": sum, "retention": {"checkpoint": "2h"}}).to_string()).unwrap();
        let fake = Fake::new([]);
        let core = open(dir.path(), &fake);
        Lab { core, fake, repo, t: policy::wall_ms(), dir }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn reopen(&mut self) {
        self.core = open(self.dir.path(), &self.fake);
    }

    fn settings_file(&self, v: Value) {
        let path = self.home().join("settings.json");
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap() + std::time::Duration::from_secs(1);
        std::fs::write(&path, v.to_string()).unwrap();
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(modified.max(std::time::SystemTime::now() + std::time::Duration::from_secs(5))).unwrap();
        self.core.summarizer.reload();
    }

    fn transcript(&self, name: &str) -> PathBuf {
        let p = self.dir.path().join(format!("{name}.jsonl"));
        if !p.exists() {
            std::fs::write(&p, "").unwrap();
        }
        p
    }

    fn req(&self, host: Host, ev: &str, sid: &str, tp: &Path) -> HookRequest {
        HookRequest {
            host: host.as_str().into(),
            event: ev.into(),
            session_id: sid.into(),
            cwd: self.repo.to_string_lossy().into_owned(),
            claude_project_dir: (host == Host::Claude).then(|| self.repo.to_string_lossy().into_owned()),
            transcript_path: Some(tp.to_string_lossy().into_owned()),
            source: (ev == "session-start").then(|| "startup".into()),
            ..Default::default()
        }
    }

    fn start(&self, host: Host, sid: &str, tp: &Path, w: i64) {
        self.core.hook_at(host, &self.req(host, "session-start", sid, tp), w);
    }

    fn prompt(&self, host: Host, sid: &str, tp: &Path, id: &str, text: &str, w: i64) {
        let mut r = self.req(host, "prompt", sid, tp);
        r.rid = rid(host, id);
        r.prompt = Some(text.into());
        self.core.hook_at(host, &r, w);
    }

    fn stop(&self, host: Host, sid: &str, tp: &Path, id: &str, answer: Option<&str>, w: i64) {
        let mut r = self.req(host, "stop", sid, tp);
        r.rid = rid(host, id);
        r.answer = answer.map(Into::into);
        self.core.hook_at(host, &r, w);
        summarizer::turn::attribute(&self.core).unwrap();
    }

    /// One session start (once), then one closed, attributed turn per entry of `rows`: its id, capture time and close time, set exactly (the hooks run
    /// near the real clock; the stored times are then overwritten). The handoff mark the later sessions set is cleared again, so nothing is due.
    fn seed(&self, host: Host, sid: &str, rows: &[(&str, i64, i64)]) -> PathBuf {
        let tp = self.transcript(sid);
        self.start(host, sid, &tp, self.t);
        for (i, (id, captured, closed)) in rows.iter().enumerate() {
            let w = self.t + (i as i64 + 1) * 10_000;
            self.prompt(host, sid, &tp, id, &format!("MARK-P-{id}"), w);
            self.stop(host, sid, &tp, id, Some(&format!("MARK-A-{id}")), w + 1000);
            self.core.conn().execute("UPDATE turn SET captured_ms=?3, closed_ms=?4 WHERE session_id=?1 AND rid=?2", rusqlite::params![sid, rid(host, id), captured, closed]).unwrap();
        }
        self.sql("UPDATE session SET handoff=0");
        tp
    }

    /// The clock rule has seen `w` (so that the high-water mark is there and near it).
    fn clock(&self, w: i64) {
        policy::clock(&self.core.conn(), w).unwrap();
    }

    fn check(&self, w: i64) {
        summarizer::check(&self.core, &|| w);
    }

    fn drop(&self, w: i64) -> usize {
        summarizer::turn::drop_old(&self.core, w).unwrap()
    }

    fn n(&self, sql: &str) -> i64 {
        self.core.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn sql(&self, q: &str) {
        self.core.conn().execute_batch(q).unwrap();
    }

    fn col(&self, sid: &str, col: &str) -> Option<String> {
        self.core.conn().query_row(&format!("SELECT CAST({col} AS TEXT) FROM session WHERE session_id=?1"), [sid], |r| r.get(0)).unwrap()
    }

    /// The turn ids still held for the session, by their identity digest, in turn order.
    fn kept(&self, host: Host, sid: &str, ids: &[&str]) -> Vec<String> {
        let conn = self.core.conn();
        let mut st = conn.prepare("SELECT rid FROM turn WHERE session_id=?1 ORDER BY turn").unwrap();
        let rids: Vec<Option<String>> = st.query_map([sid], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        ids.iter().filter(|id| rids.contains(&rid(host, id))).map(|s| s.to_string()).collect()
    }

    fn rows(&self, sid: &str) -> i64 {
        self.core.conn().query_row("SELECT count(*) FROM turn WHERE session_id=?1", [sid], |r| r.get(0)).unwrap()
    }

    /// (session, turns dropped) of every dropped_old row, in order.
    fn drops(&self) -> Vec<(String, Option<i64>)> {
        let conn = self.core.conn();
        let mut st = conn.prepare("SELECT session_id, dropped_turns FROM summary_log WHERE outcome='dropped_old' ORDER BY rowid").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    fn outcomes(&self) -> Vec<String> {
        let conn = self.core.conn();
        let mut st = conn.prepare("SELECT outcome FROM summary_log ORDER BY rowid").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    fn marks(&self) -> Vec<(String, i64)> {
        let conn = self.core.conn();
        let mut st = conn.prepare("SELECT session_id || ':' || rid, expires_ms FROM turn_mark ORDER BY session_id, expires_ms, rid").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    fn clock_state(&self) -> Vec<(String, String)> {
        let conn = self.core.conn();
        let mut st = conn.prepare("SELECT k, v FROM meta WHERE k IN ('high_water_ms', 'jump_since_ms', 'jump_last_w_ms', 'prune_hold_until_ms') ORDER BY k").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    /// The handoff documents the summarizer made (a run that applies writes one for a worktree without a document).
    fn documents(&self) -> i64 {
        self.n("SELECT count(*) FROM handoff")
    }

    fn tap(&self, f: impl FnOnce() + Send + 'static) {
        let t = Arc::new(Tap { inner: self.fake.clone(), once: Mutex::new(Some(Box::new(f))) });
        self.core.summarizer.set_test_backend("anthropic", t);
    }

    fn log_text(&self) -> String {
        let mut out = String::new();
        if let Ok(rd) = std::fs::read_dir(self.home().join("logs")) {
            for e in rd.flatten() {
                out.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
            }
        }
        out
    }
}

fn rid(host: Host, id: &str) -> Option<String> {
    let v = if host == Host::Claude { json!({"prompt_id": id}) } else { json!({"turn_id": id}) };
    hookcli::request_digest(host, &v)
}

// ---- section 5: the drop by close time ----

#[test]
fn a_closed_turn_is_dropped_only_when_its_close_time_is_strictly_older_than_the_startup_retention() {
    for host in HOSTS {
        let lab = Lab::new(json!({}));
        let n = lab.t + 10 * HR;
        lab.seed(
            host,
            "A",
            &[
                ("over", n - 40 * R, n - R - 1),     // one millisecond over: dropped
                ("equal", n - 40 * R, n - R),        // exactly the interval: stays
                ("recent", n - 40 * R, n - HR),      // captured long ago, closed recently: stays
                ("older", n - 50 * R, n - 3 * R),    // far over: dropped
                ("fresh", n - 5 * MIN, n - 4 * MIN), // new: stays
            ],
        );
        // an open turn captured long ago is never judged
        let tp = lab.transcript("A");
        lab.prompt(host, "A", &tp, "open", "MARK-P-open", lab.t + 100_000);
        lab.sql(&format!("UPDATE turn SET captured_ms={} WHERE closed_ms IS NULL", n - 50 * R));
        lab.clock(n);
        lab.check(n);
        assert_eq!(lab.kept(host, "A", &["over", "equal", "recent", "older", "fresh", "open"]), ["equal", "recent", "fresh", "open"], "{host:?}");
        assert_eq!(lab.drops(), [("A".to_string(), Some(2))], "{host:?}: one row, two turns");
        assert!(lab.fake.inputs().is_empty(), "{host:?}: no call");
        assert_eq!(lab.documents(), 0);
    }
}

#[test]
fn each_session_gets_one_row_per_look_with_its_own_count_and_an_unaffected_one_none() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("a1", n - 9 * HR, n - 8 * HR), ("a2", n - 9 * HR, n - 7 * HR), ("a3", n - HR, n - 30 * MIN)]);
    lab.seed(Host::Codex, "B", &[("b1", n - 9 * HR, n - 8 * HR)]);
    lab.seed(Host::Claude, "C", &[("c1", n - HR, n - 30 * MIN)]);
    lab.clock(n);
    lab.check(n);
    let mut drops = lab.drops();
    drops.sort();
    assert_eq!(drops, [("A".to_string(), Some(2)), ("B".to_string(), Some(1))], "{drops:?}");
    assert_eq!((lab.rows("A"), lab.rows("B"), lab.rows("C")), (1, 0, 1));
    // the log row holds no call field
    let conn = lab.core.conn();
    let call_fields: i64 = conn
        .query_row("SELECT count(*) FROM summary_log WHERE outcome='dropped_old' AND (backend IS NOT NULL OR model IS NOT NULL OR in_chars IS NOT NULL OR in_tokens IS NOT NULL OR out_tokens IS NOT NULL OR latency_ms IS NOT NULL OR prompt_sha IS NOT NULL)", [], |r| r.get(0))
        .unwrap();
    assert_eq!(call_fields, 0);
    drop(conn);
    // a second look with newer old work: a new row for that session only, and nothing without any
    lab.check(n + MIN);
    assert_eq!(lab.drops().len(), 2, "a look with nothing to drop writes nothing");
    lab.sql(&format!("UPDATE turn SET closed_ms={} WHERE session_id='A'", n - 8 * HR));
    lab.check(n + 2 * MIN);
    let again = lab.drops();
    assert_eq!(again.len(), 3);
    assert_eq!(again[2], ("A".to_string(), Some(1)));
}

#[test]
fn the_age_is_judged_against_the_retention_of_the_daemon_start_whatever_the_file_says_later() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 3 * HR), ("mid", n - 9 * HR, n - 90 * MIN)]);
    lab.clock(n);
    // a longer value in the file does not keep the old turn, a shorter one does not drop the middle one
    lab.settings_file(json!({"summarizer": {"backends": ["anthropic"], "idle_minutes": 1440}, "retention": {"checkpoint": "100d"}}));
    assert_eq!(lab.drop(n), 1);
    assert_eq!(lab.kept(Host::Claude, "A", &["old", "mid"]), ["mid"]);
    lab.settings_file(json!({"summarizer": {"backends": ["anthropic"], "idle_minutes": 1440}, "retention": {"checkpoint": "1h"}}));
    assert_eq!(lab.drop(n + MIN), 0);
    assert_eq!(lab.kept(Host::Claude, "A", &["mid"]), ["mid"], "90 minutes is inside the 2 hours the daemon started with");
}

// ---- the clock rule and the deletion hold ----

#[test]
fn no_safe_clock_value_drops_nothing_and_the_drop_changes_no_clock_state() {
    type Setup = (&'static str, fn(i64) -> String);
    let setups: [Setup; 6] = [
        ("no high-water mark", |_| "DELETE FROM meta WHERE k='high_water_ms'".into()),
        ("a pending jump", |n| format!("INSERT OR REPLACE INTO meta(k, v) VALUES ('jump_since_ms', '{}'), ('jump_last_w_ms', '{}')", n - 30 * MIN, n - MIN)),
        ("the wall clock more than a day ahead", |n| format!("UPDATE meta SET v='{}' WHERE k='high_water_ms'", n - policy::DAY - 1)),
        ("the wall clock more than a day behind", |n| format!("UPDATE meta SET v='{}' WHERE k='high_water_ms'", n + policy::DAY + 1)),
        ("the physical deletion hold after an accepted jump", |n| format!("INSERT OR REPLACE INTO meta(k, v) VALUES ('prune_hold_until_ms', '{}')", n + 1)),
        ("a hold that ends exactly now", |n| format!("INSERT OR REPLACE INTO meta(k, v) VALUES ('prune_hold_until_ms', '{n}')")),
    ];
    for (what, setup) in setups {
        let lab = Lab::new(json!({}));
        let n = lab.t + 10 * HR;
        lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR)]);
        lab.clock(n);
        lab.sql(&setup(n));
        let before = lab.clock_state();
        let dropped = lab.drop(n);
        assert_eq!(lab.clock_state(), before, "{what}: no clock key is written, so no jump is started, extended or accepted");
        if what == "a hold that ends exactly now" {
            assert_eq!(dropped, 1, "{what}: the hold has ended");
            continue;
        }
        assert_eq!((dropped, lab.rows("A"), lab.marks().len(), lab.drops().len()), (0, 1, 0, 0), "{what}: nothing is dropped, marked or counted");
        // the same through a scheduler check
        lab.check(n);
        assert_eq!((lab.rows("A"), lab.drops().len()), (1, 0), "{what}: a check drops nothing either");
    }
}

#[test]
fn a_small_backward_step_of_the_wall_clock_judges_by_the_high_water_mark_and_leaves_it() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    let hw = n + 30 * MIN;
    // by the wall clock "over" is 20 minutes short of the interval, by the high-water mark it is 10 minutes over; "equal" is exactly at it
    lab.seed(Host::Claude, "A", &[("over", n - 9 * HR, hw - R - 10 * MIN), ("equal", n - 9 * HR, hw - R)]);
    lab.clock(hw);
    assert_eq!(lab.drop(n), 1);
    assert_eq!(lab.kept(Host::Claude, "A", &["over", "equal"]), ["equal"]);
    assert_eq!(lab.n("SELECT CAST(v AS INTEGER) FROM meta WHERE k='high_water_ms'"), hw, "the mark stays where it was");
}

// ---- the check and the guards ----

#[test]
fn the_drop_runs_before_every_call_guard_and_leaves_the_recent_work_for_the_guard() {
    let guards = [
        "leftover daily stop zero",
        "leftover daily stop invalid",
        "list error",
        "backend usage wait",
        "backend stopped",
        "open circuit",
    ];
    for guard in guards {
        let lab = Lab::new(json!({"idle_minutes": 5}));
        let n = lab.t + 10 * HR;
        lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR), ("fresh", n - 5 * MIN, n - 4 * MIN)]);
        lab.sql("UPDATE session SET handoff=1");
        lab.clock(n);
        match guard {
            "leftover daily stop zero" => lab.settings_file(json!({"summarizer": {"backends": ["anthropic"], "idle_minutes": 5, "daily_calls": 0}, "retention": {"checkpoint": "2h"}})),
            "leftover daily stop invalid" => lab.settings_file(json!({"summarizer": {"backends": ["anthropic"], "idle_minutes": 5, "daily_calls": "bad"}, "retention": {"checkpoint": "2h"}})),
            "list error" => lab.settings_file(json!({"summarizer": {"backends": "anthropic", "idle_minutes": 5}, "retention": {"checkpoint": "2h"}})),
            "backend usage wait" => lab.sql(&format!("INSERT INTO meta(k, v) VALUES ('summary_limit_until_anthropic', '{}')", n + 60 * MIN)),
            "backend stopped" => lab.sql("INSERT INTO meta(k, v) VALUES ('summary_stop_cause_anthropic', 'setup'), ('summary_stop_ms_anthropic', '9999999999999')"),
            "open circuit" => lab.sql(&format!("INSERT INTO meta(k, v) VALUES ('summary_breaker_anthropic', '{}')", json!({"streak": 3, "until": n + 30 * MIN, "reason": "transient"}))),
            _ => unreachable!(),
        }
        lab.check(n);
        assert!(lab.fake.inputs().is_empty(), "{guard}: the guard held the call");
        assert_eq!(lab.kept(Host::Claude, "A", &["old", "fresh"]), ["fresh"], "{guard}: the old turn went, the recent one waits");
        assert_eq!(lab.drops(), [("A".to_string(), Some(1))], "{guard}");
    }
}

/// 0023 section 1: an empty or absent list is a pause. It deletes nothing held (turns, marks, pending work), but the retention drop of turns
/// past `retention.checkpoint` still runs at every check and every tick.
#[test]
fn an_empty_or_absent_list_keeps_what_is_held_and_the_retention_drop_still_runs() {
    for (name, paused) in [("empty", json!({"backends": []})), ("absent", json!({}))] {
        let lab = Lab::new(json!({}));
        let n = lab.t + 10 * HR;
        lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR), ("fresh", n - 5 * MIN, n - 4 * MIN)]);
        lab.sql(&format!("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('claude', 'A', 'older', {})", n + HR));
        lab.clock(n);
        lab.settings_file(json!({"summarizer": paused, "retention": {"checkpoint": "2h"}}));
        lab.check(n);
        assert_eq!(lab.kept(Host::Claude, "A", &["old", "fresh"]), ["fresh"], "{name}: only the expired turn goes");
        assert_eq!(lab.drops(), [("A".to_string(), Some(1))], "{name}: the drop is logged as always");
        assert!(lab.marks().iter().any(|m| m.0 == "A:older"), "{name}: a mark that has not expired stays");
        assert!(lab.col("A", "pending_ms").is_some(), "{name}: the pending work of the surviving turn stays");
        assert!(lab.fake.inputs().is_empty(), "{name}: no call");
        // a tick runs the same drop
        let lab = Lab::new(json!({}));
        lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR)]);
        lab.clock(n);
        lab.settings_file(json!({"summarizer": {"backends": []}, "retention": {"checkpoint": "2h"}}));
        lab.core.tick(&Home { dir: lab.home(), test: true }, n);
        assert_eq!((lab.rows("A"), lab.drops()), (0, vec![("A".to_string(), Some(1))]), "{name}");
    }
}

/// 0023 sections 1 and 4: a pause keeps the wait episodes (id, reason, acknowledgement) through a hook, a sweep and a restart, and prints no
/// notice; an episode of a reason that no longer exists ends even then. A restored list continues the same episode.
#[test]
fn a_pause_keeps_the_wait_episodes_and_their_acknowledgements_but_ends_those_of_removed_reasons() {
    for (name, paused) in [("empty", json!({"backends": []})), ("absent", json!({}))] {
        let mut lab = Lab::new(json!({}));
        let n = lab.t + 10 * HR;
        for sid in ["A", "B", "C"] {
            lab.seed(Host::Claude, sid, &[("new", n - 5 * MIN, n - 4 * MIN)]);
        }
        lab.clock(n);
        lab.sql(&format!("UPDATE session SET retry_ms={}, retry_reason='transient' WHERE session_id='A'", n + HR));
        let (id, token) = acknowledged_wait(&lab, n);
        let kept = wait_cols(&lab, "A");
        assert_eq!(kept[1].as_deref(), Some("transient"), "{name}");
        // episodes of reasons the new version has no longer: one still running, one acknowledged
        lab.sql("UPDATE session SET wait_id=71, wait_reason='daily', wait_ack_id=71 WHERE session_id='B'");
        lab.sql("UPDATE session SET wait_id=72, wait_reason='pause' WHERE session_id='C'");
        lab.settings_file(json!({"summarizer": paused, "retention": {"checkpoint": "2h"}}));
        assert!(issue_at(&lab, "A", n + 1000).is_none(), "{name}: a pause prints nothing");
        lab.check(n + 2000);
        lab.reopen();
        lab.check(n + 3000);
        assert_eq!(wait_cols(&lab, "A"), kept, "{name}: the episode and its acknowledgement are kept");
        assert_eq!(lab.col("A", "wait_id").as_deref(), Some(id.as_str()), "{name}");
        assert_eq!((lab.col("B", "wait_id"), lab.col("B", "wait_reason"), lab.col("C", "wait_id")), (None, None, None), "{name}: an episode of a removed reason ends even under a pause");
        assert_eq!(lab.rows("A"), 1, "{name}");
        // the list returns: the same episode goes on, acknowledged, so nothing is told again; the old receipt still belongs to it
        lab.settings_file(json!({"summarizer": {"backends": ["anthropic"]}, "retention": {"checkpoint": "2h"}}));
        assert!(issue_at(&lab, "A", n + 4000).is_none(), "{name}: acknowledged, so not told again");
        assert_eq!(lab.col("A", "wait_id").as_deref(), Some(id.as_str()), "{name}: the same episode");
        assert!(token.starts_with("wait1:"), "{name}");
    }
}

/// 0023 section 4: the first look clears the future `hourly` retry the removed guard wrote (and the episode that named it) of a session that is not
/// flagged legacy, and keeps every live retry; the session is called again. Also under an empty list, where the call itself waits.
#[test]
fn the_first_look_clears_a_future_hourly_retry_and_ends_its_episode_and_keeps_every_other_retry() {
    for (name, list) in [("listed", json!({"backends": ["anthropic"]})), ("empty", json!({"backends": []}))] {
        let lab = Lab::new(json!({}));
        let n = lab.t + 10 * HR;
        for sid in ["A", "B"] {
            lab.seed(Host::Claude, sid, &[("new", n - 5 * MIN, n - 4 * MIN)]);
        }
        lab.sql(&format!("UPDATE session SET retry_ms={}, retry_reason='hourly', fails=2, handoff=1, wait_id=5, wait_reason='hourly', wait_ack_id=5 WHERE session_id='A'", n + HR));
        lab.sql(&format!("UPDATE session SET retry_ms={}, retry_reason='transient', fails=1, wait_id=6, wait_reason='transient', wait_ack_id=6 WHERE session_id='B'", n + HR));
        lab.clock(n);
        lab.settings_file(json!({"summarizer": list, "retention": {"checkpoint": "2h"}}));
        lab.check(n);
        let a = ["retry_ms", "retry_reason", "wait_id", "wait_reason"].map(|c| lab.col("A", c));
        assert_eq!((a[0].clone(), a[1].clone(), a[2].clone(), a[3].clone()), (None, None, None, None), "{name}: the hourly retry and its episode are gone");
        if name == "empty" {
            assert_eq!((lab.rows("A"), lab.col("A", "pending_ms").is_some(), lab.col("A", "fails").as_deref(), lab.col("A", "handoff").as_deref()), (1, true, Some("2"), Some("1")), "{name}: nothing else of the paused session changes");
        } else {
            assert_eq!((lab.rows("A"), lab.col("A", "pending_ms")), (0, None), "{name}: the session was called and its work consumed");
        }
        let b = ["retry_ms", "retry_reason", "wait_id", "wait_reason"].map(|c| lab.col("B", c));
        assert_eq!((b[0].clone(), b[1].as_deref(), b[2].as_deref(), b[3].as_deref()), (Some((n + HR).to_string()), Some("transient"), Some("6"), Some("transient")), "{name}: a live retry stays");
        assert_eq!(lab.fake.inputs().len(), usize::from(name == "listed"), "{name}: the session is selected again unless the list is empty");
    }
}

#[test]
fn the_daemon_tick_runs_the_same_drop_without_any_scheduler_check() {
    let lab = Lab::new(json!({"backends": "anthropic"}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR), ("fresh", n - 5 * MIN, n - 4 * MIN)]);
    lab.clock(n);
    lab.core.tick(&Home { dir: lab.home(), test: true }, n);
    assert_eq!(lab.kept(Host::Claude, "A", &["old", "fresh"]), ["fresh"]);
    assert_eq!(lab.drops(), [("A".to_string(), Some(1))]);
}

#[test]
fn a_drop_during_an_outstanding_call_makes_the_reached_call_stale_with_no_checkpoint_and_no_other_deletion() {
    let lab = Lab::new(json!({"idle_minutes": 5}));
    let n = lab.t + 10 * HR;
    // "edge" is just inside the interval when the look starts and just over it when the tick runs a moment later
    lab.seed(Host::Claude, "A", &[("edge", n - 9 * HR, n - R + 1000), ("fresh", n - 5 * MIN, n - 4 * MIN)]);
    lab.sql("UPDATE session SET handoff=1");
    let version = lab.n("SELECT version FROM turn WHERE session_id='A' ORDER BY turn DESC LIMIT 1");
    lab.clock(n);
    let core = lab.core.clone();
    let home = Home { dir: lab.home(), test: true };
    let seen: Arc<Mutex<Option<Vec<String>>>> = Arc::new(Mutex::new(None));
    let inside = seen.clone();
    let (edge_rid, fresh_rid) = (rid(Host::Claude, "edge").unwrap(), rid(Host::Claude, "fresh").unwrap());
    lab.tap(move || {
        // the call is out: the independent tick runs the drop with no lock of the scheduler held
        core.tick(&home, n + 2000);
        // the mark of the dropped turn is there at once, though it expired when it was made (before any look of the scheduler could clean it)
        let conn = core.conn();
        let mut st = conn.prepare("SELECT rid FROM turn_mark WHERE session_id='A'").unwrap();
        let marks: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        *inside.lock().unwrap() = Some(marks);
    });
    lab.check(n);
    let marks = seen.lock().unwrap().take().expect("the tap ran");
    assert_eq!(marks, std::slice::from_ref(&edge_rid), "inside the call: the dropped turn's mark, and none for the survivor ({fresh_rid})");
    assert_eq!(lab.fake.inputs().len(), 1, "the call was reached");
    assert_eq!(lab.outcomes(), ["dropped_old", "stale"], "the drop is logged once, the reached call once as stale");
    assert_eq!(lab.drops(), [("A".to_string(), Some(1))]);
    let latency: Option<i64> = lab.core.conn().query_row("SELECT latency_ms FROM summary_log WHERE outcome='stale'", [], |r| r.get(0)).unwrap();
    assert!(latency.is_some(), "the reached call keeps its latency");
    assert_eq!(lab.documents(), 0, "no checkpoint is written for a snapshot that lost a row");
    assert_eq!(lab.kept(Host::Claude, "A", &["edge", "fresh"]), ["fresh"], "only the dropped row went: the recent one is neither consumed nor changed");
    assert_eq!(lab.n("SELECT version FROM turn WHERE session_id='A'"), version);
    // the look after the tick cleans the mark that was born expired; the survivor never had one
    assert!(lab.marks().iter().all(|m| !m.0.contains(&fresh_rid) && !m.0.contains(&edge_rid)), "{:?}", lab.marks());
}

// ---- marks ----

#[test]
fn identity_marks_expire_at_close_plus_the_startup_retention_and_expired_ones_go_before_new_ones_come() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    let host = Host::Claude;
    lab.seed(host, "A", &[("gone", n - 9 * HR, n - 8 * HR), ("kept", n - 3 * HR, n - HR)]);
    lab.sql(&format!(
        "INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('claude', 'A', 'long-expired', {}), ('claude', 'A', 'expires-now', {n}), ('claude', 'A', 'live', {}), ('claude', 'A', 'live-by-a-ms', {})",
        n - 5 * HR,
        n + HR,
        n + 1
    ));
    lab.clock(n);
    assert_eq!(lab.drop(n), 1);
    let marks: Vec<String> = lab.marks().into_iter().map(|m| m.0.replace("A:", "")).collect();
    let new = rid(host, "gone").unwrap();
    assert_eq!(marks.iter().filter(|m| **m == new).count(), 1, "the dropped identity is shown at once, though its expiry (close + retention) is already past: {marks:?}");
    assert!(marks.contains(&"live".to_string()) && marks.contains(&"live-by-a-ms".to_string()), "unexpired marks survive: {marks:?}");
    assert!(!marks.contains(&"long-expired".to_string()) && !marks.contains(&"expires-now".to_string()), "marks at or before the clock are cleaned: {marks:?}");
    let expiry: i64 = lab.core.conn().query_row("SELECT expires_ms FROM turn_mark WHERE rid=?1", [&new], |r| r.get(0)).unwrap();
    assert_eq!(expiry, n - 8 * HR + R, "closed_ms plus the startup retention");
    // the next look cleans the newly dropped one, which is expired by then
    assert_eq!(lab.drop(n + MIN), 0);
    let later: Vec<String> = lab.marks().into_iter().map(|m| m.0.replace("A:", "")).collect();
    assert!(!later.contains(&new), "{later:?}");
    assert!(later.contains(&"live".to_string()));
}

// ---- retry units, holds, pending state ----

#[test]
fn a_retry_unit_that_loses_a_row_is_dissolved_and_a_whole_one_stays() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("a1", n - 9 * HR, n - 8 * HR), ("a2", n - 5 * MIN, n - 4 * MIN), ("a3", n - 4 * MIN, n - 3 * MIN)]);
    lab.seed(Host::Codex, "B", &[("b1", n - 5 * MIN, n - 4 * MIN), ("b2", n - 4 * MIN, n - 3 * MIN)]);
    // A's unit holds an old row and a new one; B's unit is entirely new; A's third row is no member
    lab.sql("UPDATE turn SET malformed=1, retry_unit=7 WHERE session_id='A' AND turn IN (SELECT turn FROM turn WHERE session_id='A' ORDER BY turn LIMIT 2)");
    lab.sql("UPDATE turn SET malformed=1, retry_unit=7 WHERE session_id='B'");
    lab.clock(n);
    assert_eq!(lab.drop(n), 1);
    let units = |sid: &str| -> Vec<(i64, Option<i64>)> {
        let conn = lab.core.conn();
        let mut st = conn.prepare("SELECT malformed, retry_unit FROM turn WHERE session_id=?1 ORDER BY turn").unwrap();
        st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(units("A"), [(0, None), (0, None)], "the survivor of a partly dropped unit counts from zero again");
    assert_eq!(units("B"), [(1, Some(7)), (1, Some(7))], "the same unit number in another session is another unit");
}

#[test]
fn a_policy_hold_ends_with_its_rows_and_stands_while_one_of_them_remains() {
    let host = Host::Claude;
    for (what, held, released) in [("all held rows dropped", &["h1", "h2"][..], true), ("one held row left", &["h1", "keep"][..], false)] {
        let lab = Lab::new(json!({}));
        let n = lab.t + 10 * HR;
        lab.seed(host, "A", &[("h1", n - 9 * HR, n - 8 * HR), ("h2", n - 9 * HR, n - 7 * HR), ("keep", n - 5 * MIN, n - 4 * MIN)]);
        let pairs: Vec<(i64, i64)> = held
            .iter()
            .map(|id| lab.core.conn().query_row("SELECT turn, captured_ms FROM turn WHERE rid=?1", [rid(host, id)], |r| Ok((r.get(0)?, r.get(1)?))).unwrap())
            .collect();
        lab.sql(&format!("UPDATE session SET hold_reason='policy', hold_record_sha='{}', hold_settings_sha='evt-1', handoff=1", serde_json::to_string(&pairs).unwrap()));
        lab.clock(n);
        lab.drop(n);
        let hold = (lab.col("A", "hold_reason"), lab.col("A", "hold_record_sha"), lab.col("A", "hold_settings_sha"));
        if released {
            assert_eq!(hold, (None, None, None), "{what}");
        } else {
            assert!(hold.0.as_deref() == Some("policy") && hold.1.is_some() && hold.2.as_deref() == Some("evt-1"), "{what}: {hold:?}");
        }
    }
    // a hold of another form is not this routine's to release
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(host, "A", &[("h1", n - 9 * HR, n - 8 * HR)]);
    lab.sql("UPDATE session SET hold_reason='input', hold_record_sha='abc', hold_settings_sha='def'");
    lab.clock(n);
    lab.drop(n);
    assert_eq!((lab.col("A", "hold_reason").as_deref(), lab.col("A", "hold_record_sha").as_deref()), (Some("input"), Some("abc")));
}

#[test]
fn pending_retry_and_handoff_state_ends_with_the_last_closed_row_and_newer_or_legacy_work_keeps_it() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "GONE", &[("g1", n - 9 * HR, n - 8 * HR)]);
    lab.seed(Host::Claude, "NEWER", &[("n1", n - 9 * HR, n - 8 * HR), ("n2", n - 5 * MIN, n - 4 * MIN)]);
    lab.seed(Host::Codex, "LEGACY", &[("l1", n - 9 * HR, n - 8 * HR)]);
    lab.sql("UPDATE session SET handoff=1, retry_ms=999999, retry_reason='transient', fails=2");
    lab.sql("UPDATE session SET legacy=1 WHERE session_id='LEGACY'");
    let pending = |sid: &str| lab.col(sid, "pending_ms");
    let (g_before, n_before, l_before) = (pending("GONE"), pending("NEWER"), pending("LEGACY"));
    assert!(g_before.is_some() && n_before.is_some() && l_before.is_some());
    lab.clock(n);
    assert_eq!(lab.drop(n), 3);
    let state = |sid: &str| (lab.col(sid, "pending_ms"), lab.col(sid, "handoff"), lab.col(sid, "retry_ms"), lab.col(sid, "retry_reason"));
    assert_eq!(state("GONE"), (None, Some("0".into()), None, None), "its work is gone");
    assert_eq!(state("NEWER"), (n_before, Some("1".into()), Some("999999".into()), Some("transient".into())), "a newer closed row keeps all of it");
    assert_eq!(state("LEGACY"), (l_before, Some("1".into()), Some("999999".into()), Some("transient".into())), "legacy state is left to its own completion");
    assert_eq!(lab.rows("LEGACY"), 0, "the row of a flagged session is dropped like any other");
}

#[test]
fn a_drop_never_writes_a_document_or_moves_a_served_revision() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("a1", n - 9 * HR, n - 8 * HR)]);
    lab.sql("UPDATE session SET doc_seen=5, doc_served=6, doc_owed=1");
    let rows = |lab: &Lab| {
        ["memory", "delivery", "handoff", "handoff_item", "handoff_rev", "handoff_event"].iter().map(|t| lab.n(&format!("SELECT count(*) FROM {t}"))).collect::<Vec<_>>()
    };
    let before = rows(&lab);
    lab.clock(n);
    assert_eq!(lab.drop(n), 1);
    assert_eq!(
        (lab.col("A", "doc_seen").as_deref(), lab.col("A", "doc_served").as_deref(), lab.col("A", "doc_owed").as_deref()),
        (Some("5"), Some("6"), Some("1")),
        "the revisions seen and served and the owed flag stay as they were"
    );
    assert_eq!(rows(&lab), before, "no document, edit, event, ledger row or memory row was written");
    assert_eq!(lab.outcomes(), ["dropped_old"], "no call row, no written, no skip");
}

// ---- atomic, exclusion, diagnostics ----

#[test]
fn a_failure_inside_the_drop_leaves_rows_marks_units_holds_pending_state_and_log_as_they_were() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    let host = Host::Claude;
    lab.seed(host, "A", &[("o1", n - 9 * HR, n - 8 * HR), ("k1", n - 5 * MIN, n - 4 * MIN)]);
    lab.sql("UPDATE turn SET malformed=1, retry_unit=4");
    let pairs: Vec<(i64, i64)> = lab.core.conn().query_row("SELECT turn, captured_ms FROM turn ORDER BY turn LIMIT 1", [], |r| Ok(vec![(r.get(0)?, r.get(1)?)])).unwrap();
    lab.sql(&format!("UPDATE session SET hold_reason='policy', hold_record_sha='{}', hold_settings_sha='evt', handoff=1, retry_ms=77, retry_reason='transient'", serde_json::to_string(&pairs).unwrap()));
    lab.sql(&format!("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('claude', 'A', 'stale-mark', {})", n - HR));
    // the last write of the transaction fails
    lab.sql("CREATE TRIGGER fail_drop BEFORE INSERT ON summary_log WHEN NEW.outcome='dropped_old' BEGIN SELECT RAISE(ABORT, 'stop'); END");
    lab.clock(n);
    let snapshot = |lab: &Lab| {
        (
            lab.n("SELECT count(*) FROM turn"),
            lab.marks(),
            lab.n("SELECT count(*) FROM turn WHERE retry_unit=4"),
            lab.col("A", "hold_reason"),
            (lab.col("A", "pending_ms"), lab.col("A", "handoff"), lab.col("A", "retry_ms")),
            lab.n("SELECT count(*) FROM summary_log"),
        )
    };
    let before = snapshot(&lab);
    assert!(summarizer::turn::drop_old(&lab.core, n).is_err());
    assert_eq!(snapshot(&lab), before, "a rollback leaves everything");
    assert_eq!(before.0, 2);
    lab.sql("DROP TRIGGER fail_drop");
    assert_eq!(lab.drop(n), 1);
    assert_eq!(lab.rows("A"), 1);
}

#[test]
fn a_session_under_exclusion_is_left_to_its_own_deletion_no_mark_no_row_no_count() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "X", &[("x1", n - 9 * HR, n - 8 * HR)]);
    lab.seed(Host::Claude, "A", &[("a1", n - 9 * HR, n - 8 * HR)]);
    exclusion::turn_off(&lab.core, "claude", "X").unwrap();
    // the exclusion removed X's turns; a row that is still there (a late write) is not this routine's to mark or count
    lab.sql(&format!(
        "INSERT INTO turn(host, session_id, turn, rid, captured_ms, closed_ms, worktree_id) SELECT 'claude', 'X', 999, 'late-x', {}, {}, worktree_id FROM session WHERE session_id='X'",
        n - 9 * HR,
        n - 8 * HR
    ));
    lab.clock(n);
    assert_eq!(lab.drop(n), 1, "only A's turn");
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE session_id='X'"), 1);
    assert!(lab.marks().iter().all(|m| !m.0.starts_with("X:")), "{:?}", lab.marks());
    assert_eq!(lab.drops(), [("A".to_string(), Some(1))]);
}

#[test]
fn the_drop_logs_no_text_identity_or_session_id() {
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "PAYLOAD-session-A", &[("PAYLOAD-turn-id", n - 9 * HR, n - 8 * HR)]);
    lab.clock(n);
    lab.check(n);
    assert_eq!(lab.drops().len(), 1);
    let log = lab.log_text();
    assert!(!log.contains("PAYLOAD") && !log.contains("MARK-"), "{log}");
}

// ---- retention failure and memory bound ----

/// A due session with an expired turn and a recent one, a real SQLite trigger that aborts the log insert of the drop, then the scheduler.
#[test]
fn a_failed_drop_sends_no_expired_input_leaves_everything_and_after_recovery_only_recent_input_goes_out() {
    let lab = Lab::new(json!({"idle_minutes": 5}));
    let n = lab.t + 10 * HR;
    let host = Host::Claude;
    lab.seed(host, "A", &[("old", n - 9 * HR, n - 8 * HR), ("new", n - 20 * MIN, n - 19 * MIN)]);
    lab.sql("UPDATE session SET handoff=1");
    lab.sql(&format!("INSERT INTO turn_mark(host, session_id, rid, expires_ms) VALUES ('claude', 'A', 'cleanable', {})", n - HR));
    lab.clock(n);
    lab.sql("CREATE TRIGGER fail_drop BEFORE INSERT ON summary_log WHEN NEW.outcome='dropped_old' BEGIN SELECT RAISE(ABORT, 'stop'); END");
    let before = (lab.n("SELECT count(*) FROM turn"), lab.marks(), lab.n("SELECT count(*) FROM summary_log"));
    lab.check(n);
    assert!(lab.fake.inputs().is_empty(), "no digest reaches a provider while the expired input could not be deleted");
    assert_eq!((lab.n("SELECT count(*) FROM turn"), lab.marks(), lab.n("SELECT count(*) FROM summary_log")), before, "the rollback left rows, marks and log");
    assert_eq!(lab.documents(), 0);
    // recovery: the next look drops the expired turn and only the recent one is sent
    lab.sql("DROP TRIGGER fail_drop");
    lab.check(n + 1000);
    assert_eq!(lab.drops(), [("A".to_string(), Some(1))]);
    let inputs = lab.fake.inputs();
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    let sent = format!("{:?}", inputs[0]);
    assert!(sent.contains("MARK-P-new") && !sent.contains("MARK-P-old") && !sent.contains("MARK-A-old"), "only the recent turn is sent");
}

/// A guard that cannot judge the age (no safe clock value) deletes nothing and keeps the ordinary calls, as before.
#[test]
fn an_unjudgeable_clock_keeps_the_ordinary_calls() {
    let lab = Lab::new(json!({"idle_minutes": 5}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("new", n - 20 * MIN, n - 19 * MIN)]);
    lab.sql("UPDATE session SET handoff=1");
    lab.clock(n);
    lab.sql(&format!("INSERT INTO meta(k, v) VALUES ('jump_since_ms', '{}') ON CONFLICT(k) DO UPDATE SET v=excluded.v", n - MIN));
    lab.check(n);
    assert_eq!(lab.fake.inputs().len(), 1, "a clock that cannot be judged suppresses the deletion, not the call");
    assert_eq!(lab.drops(), []);
}

/// The control of the failed drop: the flag-only work of before 0022 is no call, so a drop that rolls back stops neither it nor its single record,
/// and no provider receives the expired data meanwhile.
#[test]
fn a_failed_drop_stops_no_flag_only_work_which_clears_and_records_once_while_no_provider_gets_expired_data() {
    let lab = Lab::new(json!({"idle_minutes": 5}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR), ("new", n - 20 * MIN, n - 19 * MIN)]);
    lab.sql("UPDATE session SET handoff=1 WHERE session_id='A'");
    lab.seed(Host::Codex, "L", &[]);
    lab.sql(&format!("UPDATE session SET legacy=1, pending_ms={}, handoff=1, summary_offset=0 WHERE session_id='L'", n - HR));
    lab.clock(n);
    lab.sql("CREATE TRIGGER fail_drop BEFORE INSERT ON summary_log WHEN NEW.outcome='dropped_old' BEGIN SELECT RAISE(ABORT, 'stop'); END");
    lab.check(n);
    lab.check(n + 1000);
    assert!(lab.fake.inputs().is_empty(), "no provider call while the drop fails");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE outcome='skipped_legacy' AND session_id='L'"), 1, "the flagged work is recorded once");
    assert_eq!((lab.col("L", "legacy").as_deref(), lab.col("L", "pending_ms")), (Some("0"), None), "and cleared");
    assert_eq!(lab.rows("A"), 2, "the rolled-back drop left the rows");
    assert_eq!(lab.drops(), []);
}

// ---- the physical deletion hold (storage item 7): a known age, deletion postponed ----

/// A due session whose group holds a turn past the interval and a recent one, a valid high-water mark and a physical deletion hold ahead: its
/// provider call waits (the expired turn is hidden, though not yet deleted); a session with only recent turns is called; once the hold ends, the
/// expired row goes and only the recent one is sent.
#[test]
fn a_known_expired_group_is_not_sent_during_the_physical_deletion_hold_and_only_recent_input_goes_out_after_it() {
    let lab = Lab::new(json!({"idle_minutes": 5}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR), ("new", n - 20 * MIN, n - 19 * MIN)]);
    lab.seed(Host::Codex, "B", &[("fresh", n - 20 * MIN, n - 19 * MIN)]);
    lab.sql("UPDATE session SET handoff=1");
    lab.clock(n);
    lab.sql(&format!("INSERT INTO meta(k, v) VALUES ('prune_hold_until_ms', '{}') ON CONFLICT(k) DO UPDATE SET v=excluded.v", n + HR));
    let pending = lab.col("A", "pending_ms");
    lab.check(n);
    let sent: Vec<String> = lab.fake.inputs().iter().map(|i| format!("{i:?}")).collect();
    assert_eq!(sent.len(), 1, "only the session with recent turns is called: {sent:?}");
    assert!(sent[0].contains("MARK-P-fresh") && !sent[0].contains("MARK-P-old") && !sent[0].contains("MARK-P-new"), "{sent:?}");
    assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM turn_mark WHERE session_id='A'"), lab.drops()), (2, 0, vec![]), "nothing is deleted, marked or logged during the hold");
    assert_eq!((lab.col("A", "pending_ms"), lab.col("A", "handoff").as_deref()), (pending, Some("1")), "and the session makes no progress");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE session_id='A'"), 0);
    // the hold ends (exactly at its end it has ended): the expired row goes, the recent one is sent
    lab.check(n + HR);
    assert_eq!(lab.drops(), [("A".to_string(), Some(1))]);
    let sent: Vec<String> = lab.fake.inputs().iter().map(|i| format!("{i:?}")).collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].contains("MARK-P-new") && !sent[1].contains("MARK-P-old") && !sent[1].contains("MARK-A-old"), "{sent:?}");
}

#[test]
fn the_drop_reads_fixed_pages_and_keeps_exact_totals_dissolution_exclusion_and_one_log_per_session_across_a_page_boundary() {
    use membaton::summarizer::turn::DROP_PAGE;
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    let host = Host::Claude;
    lab.seed(host, "BIG", &[("seed", n - 9 * HR, n - 8 * HR)]);
    lab.seed(host, "SMALL", &[("s1", n - 9 * HR, n - 8 * HR), ("s2", n - 5 * MIN, n - 4 * MIN)]);
    lab.seed(host, "EXCL", &[("x1", n - 9 * HR, n - 8 * HR)]);
    lab.seed(Host::Codex, "OTHER", &[("o1", n - 9 * HR, n - 8 * HR)]);
    // BIG has more than two pages of old turns (a few of them closed exactly on the age, which stay), made by copying its seeded row
    let big = 2 * DROP_PAGE as i64 + 37;
    let kept_edge: i64 = 5;
    lab.sql(&format!(
        "WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM k WHERE i < {big})
         INSERT INTO turn(host, session_id, turn, rid, captured_ms, closed_ms, worktree_id, malformed, retry_unit)
         SELECT host, session_id, 1000+i, 'bulk-' || i, captured_ms, CASE WHEN i <= {kept_edge} THEN {} ELSE closed_ms END, worktree_id, 1, 9 FROM k, turn WHERE session_id='BIG' AND turn < 1000",
        n - R
    ));
    lab.sql("UPDATE turn SET malformed=1, retry_unit=9 WHERE session_id='BIG'");
    // the unit spans the pages and the boundary survivors; SMALL's unit holds one old and one new row
    lab.sql("UPDATE turn SET malformed=1, retry_unit=9 WHERE session_id='SMALL'");
    exclusion::turn_off(&lab.core, "claude", "EXCL").unwrap();
    lab.sql(&format!(
        "INSERT INTO turn(host, session_id, turn, rid, captured_ms, closed_ms, worktree_id) SELECT host, session_id, 500, 'late', captured_ms, {}, worktree_id FROM turn WHERE session_id='BIG' LIMIT 1",
        n - 8 * HR
    ));
    lab.sql("UPDATE turn SET session_id='EXCL' WHERE rid='late'");
    lab.clock(n);
    let old_total = big - kept_edge + 1; // the bulk rows older than the age, plus BIG's seeded row
    assert_eq!(lab.drop(n), old_total as usize + 2, "BIG's old rows, SMALL's one and OTHER's one");
    assert_eq!(lab.rows("BIG"), kept_edge, "only the rows closed exactly on the age stay");
    assert_eq!(lab.rows("SMALL"), 1);
    assert_eq!(lab.rows("EXCL"), 1, "an excluded session is left to its own deletion");
    assert_eq!(lab.drops(), [("BIG".to_string(), Some(old_total)), ("SMALL".to_string(), Some(1)), ("OTHER".to_string(), Some(1))], "one row per session, the total across pages in BIG's");
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE session_id='BIG' AND (malformed != 0 OR retry_unit IS NOT NULL)"), 0, "the unit that lost rows is dissolved for the survivors");
    assert_eq!(lab.n("SELECT count(*) FROM turn WHERE session_id='SMALL' AND (malformed != 0 OR retry_unit IS NOT NULL)"), 0);
    assert_eq!(lab.n("SELECT count(*) FROM turn_mark WHERE session_id='BIG'"), old_total, "a mark for each dropped identity");
    assert_eq!(lab.n("SELECT count(*) FROM turn_mark WHERE session_id='EXCL'"), 0);
    // nothing is left to do: the next look drops nothing and writes no row
    assert_eq!(lab.drop(n), 0);
    assert_eq!(lab.drops().len(), 3);
}

#[test]
fn a_failure_after_the_first_page_rolls_back_every_page() {
    use membaton::summarizer::turn::DROP_PAGE;
    let lab = Lab::new(json!({}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "BIG", &[("seed", n - 9 * HR, n - 8 * HR)]);
    lab.sql(&format!(
        "WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM k WHERE i < {})
         INSERT INTO turn(host, session_id, turn, rid, captured_ms, closed_ms, worktree_id) SELECT host, session_id, 1000+i, 'bulk-' || i, captured_ms, closed_ms, worktree_id FROM k, turn WHERE session_id='BIG' AND turn < 1000",
        DROP_PAGE + 10
    ));
    lab.sql("CREATE TRIGGER fail_drop BEFORE INSERT ON summary_log WHEN NEW.outcome='dropped_old' BEGIN SELECT RAISE(ABORT, 'stop'); END");
    lab.clock(n);
    let before = lab.n("SELECT count(*) FROM turn");
    assert!(summarizer::turn::drop_old(&lab.core, n).is_err());
    assert_eq!((lab.n("SELECT count(*) FROM turn"), lab.n("SELECT count(*) FROM turn_mark WHERE session_id='BIG'")), (before, 0));
}

// ---- fix round 1: the age is judged again before every real attempt (R1), and a drop ends the wait of the work it removed (R2) ----

/// A test clock that the scheduler reads and a probe or a backend tap moves.
fn clock_at(n: i64) -> Arc<AtomicI64> {
    Arc::new(AtomicI64::new(n))
}

fn check_on(lab: &Lab, c: &Arc<AtomicI64>) {
    let c = c.clone();
    summarizer::check(&lab.core, &move || c.load(Ordering::SeqCst));
}

/// A physical deletion hold until \`until\` (storage: the hold after an accepted jump defers deletion, never the unsent protection).
fn hold_until(lab: &Lab, until: i64) {
    lab.sql(&format!("INSERT INTO meta(k, v) VALUES ('prune_hold_until_ms', '{until}') ON CONFLICT(k) DO UPDATE SET v=excluded.v"));
}

/// The test clock moves to \`to\` when the run reaches its snapshot check (after the look chose the group, before any attempt).
fn move_at_snapshot(lab: &Lab, c: &Arc<AtomicI64>, to: i64) {
    let c = c.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |at| {
        if at == "snapshot" {
            c.store(to, Ordering::SeqCst);
        }
    }));
}

/// The test clock moves to \`to\` while the first call is out.
fn move_during_call(lab: &Lab, c: &Arc<AtomicI64>, to: i64) {
    let c = c.clone();
    lab.tap(move || c.store(to, Ordering::SeqCst));
}

/// One due session A (handoff set) with a single closed turn at \`closed\`, a valid high-water mark at \`n\` and a hold until \`hold\`.
fn held_lab(extra: Value, n_after_start: i64, closed: impl Fn(i64) -> i64, hold: impl Fn(i64) -> i64) -> (Lab, i64) {
    let lab = Lab::new(extra);
    let n = lab.t + n_after_start;
    lab.seed(Host::Claude, "A", &[("edge", n - 3 * HR, closed(n))]);
    lab.sql("UPDATE session SET handoff=1");
    lab.clock(n);
    hold_until(&lab, hold(n));
    (lab, n)
}

#[test]
fn a_group_that_expires_between_the_look_and_its_first_attempt_is_not_sent_under_the_hold_and_goes_when_the_hold_ends() {
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R + 1000, |n| n + HR);
    let pending = lab.col("A", "pending_ms");
    let c = clock_at(n);
    move_at_snapshot(&lab, &c, n + 2000);
    check_on(&lab, &c);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!(lab.fake.inputs().len(), 0, "known expired under the hold: nothing is sent");
    assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM summary_log"), lab.col("A", "pending_ms")), (1, 0, pending), "held row stays, no row of the ledger, no charge, no progress");
    assert_eq!(lab.documents(), 0);
    // the hold ends (exactly at its end it has ended): the normal drop removes it and nothing was ever sent
    check_on(&lab, &clock_at(n + HR));
    assert_eq!(lab.drops(), [("A".to_string(), Some(1))]);
    assert_eq!(lab.fake.inputs().len(), 0);
}

#[test]
fn a_hold_that_ends_while_the_group_is_prepared_does_not_authorize_sending_the_expired_group() {
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R + 1000, |n| n + 1000);
    let c = clock_at(n);
    // while the run prepares, the clock passes both the age and the end of the hold
    move_at_snapshot(&lab, &c, n + HR);
    check_on(&lab, &c);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!(lab.fake.inputs().len(), 0, "a known expired group is never sent");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE outcome <> 'dropped_old'"), 0, "no charge");
    check_on(&lab, &c);
    assert_eq!((lab.rows("A"), lab.fake.inputs().len()), (0, 0));
    assert_eq!(lab.drops(), [("A".to_string(), Some(1))]);
}

#[test]
fn a_fallback_does_not_send_a_group_that_expired_during_the_first_call_and_the_reached_call_is_kept_once() {
    let (lab, n) = held_lab(json!({"idle_minutes": 5, "backends": ["anthropic", "openai"], "cross_vendor": true}), 10 * HR, |n| n - R + 1000, |n| n + HR);
    lab.fake.push(Step::Setup("test setup failure"));
    let c = clock_at(n);
    move_during_call(&lab, &c, n + 2000);
    check_on(&lab, &c);
    assert_eq!(lab.fake.inputs().len(), 1, "only the call made before expiry is reached");
    assert_eq!(lab.rows("A"), 1, "the expired group stays pending during the hold: not consumed");
    assert_eq!(lab.outcomes(), ["stale"], "the reached call is recorded once, applying nothing");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "its latency stays");
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k='summary_stop_cause_anthropic'"), 1, "the backend's stop of that call is kept");
    assert_eq!(lab.documents(), 0);
}

#[test]
fn a_recent_group_still_falls_back_during_the_hold() {
    let (lab, n) = held_lab(json!({"idle_minutes": 5, "backends": ["anthropic", "openai"], "cross_vendor": true}), 10 * HR, |n| n - 30 * MIN, |n| n + HR);
    lab.fake.push(Step::Setup("test setup failure"));
    let c = clock_at(n);
    move_during_call(&lab, &c, n + 2000);
    check_on(&lab, &c);
    assert_eq!(lab.fake.inputs().len(), 2, "the control: a recent group keeps its legitimate fallback");
    assert_eq!((lab.rows("A"), lab.documents()), (0, 1));
}

/// A first answer in a script the language rule refuses (three Katakana letters for a Korean system), then a good one.
fn jp_then_good(lab: &Lab) {
    lab.fake.push(checkpoint("\u{30C6}\u{30B9}\u{30C8} goal"));
    lab.fake.push(checkpoint("english goal"));
}

#[test]
fn a_language_correction_is_not_sent_for_a_group_that_expired_during_the_first_call() {
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R + 1000, |n| n + HR);
    jp_then_good(&lab);
    let c = clock_at(n);
    move_during_call(&lab, &c, n + 2000);
    check_on(&lab, &c);
    assert_eq!(lab.fake.inputs().len(), 1, "no corrective call for an expired group");
    assert_eq!(lab.outcomes(), ["stale"], "the reached reply is recorded once and consumes or writes nothing");
    assert_eq!((lab.rows("A"), lab.documents()), (1, 0));
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1);
    // the control: a recent group gets its correction
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - 30 * MIN, |n| n + HR);
    jp_then_good(&lab);
    let c = clock_at(n);
    move_during_call(&lab, &c, n + 2000);
    check_on(&lab, &c);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes()), (2, vec!["language".to_string(), "written".to_string()]));
    assert_eq!((lab.rows("A"), lab.documents()), (0, 1));
}

#[test]
fn a_valid_reply_that_crosses_expiry_while_held_writes_and_consumes_nothing_and_stays_accounted() {
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R + 1000, |n| n + HR);
    let c = clock_at(n);
    move_during_call(&lab, &c, n + 2000);
    check_on(&lab, &c);
    assert_eq!(lab.fake.inputs().len(), 1);
    assert_eq!(lab.outcomes(), ["stale"]);
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "the reached call is accounted once");
    assert_eq!((lab.documents(), lab.rows("A")), (0, 1), "no checkpoint, nothing consumed");
    // after the hold the normal drop removes it
    check_on(&lab, &clock_at(n + HR));
    assert_eq!((lab.rows("A"), lab.fake.inputs().len(), lab.drops()), (0, 1, vec![("A".to_string(), Some(1))]));
}

#[test]
fn a_recently_closed_group_during_the_hold_and_one_exactly_on_the_age_are_sent_and_consumed() {
    // the control: recent, the clock moving during the call
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - 30 * MIN, |n| n + HR);
    let c = clock_at(n);
    move_during_call(&lab, &c, n + 2000);
    check_on(&lab, &c);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.rows("A"), lab.documents()), (1, vec!["written".to_string()], 0, 1));
    // equality: closed exactly one interval before the clock of the attempt (the strict rule: not older)
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n + 2000 - R, |n| n + HR);
    let c = clock_at(n);
    move_at_snapshot(&lab, &c, n + 2000);
    check_on(&lab, &c);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!((lab.fake.inputs().len(), lab.outcomes(), lab.rows("A")), (1, vec!["written".to_string()], 0), "equal to the boundary is still eligible");
}

// ---- R2: the wait of dropped work ends with it ----

/// A pending wait issued and acknowledged for session A; the id of its episode.
fn acknowledged_wait(lab: &Lab, n: i64) -> (String, String) {
    let ses = membaton::scope::load_session(&lab.core.conn(), Host::Claude, "A").unwrap().unwrap();
    let issued = summarizer::wait::issue(&lab.core, &ses, &membaton::localtime::Zone::Unavailable, n, &|_| true).unwrap().expect("a pause is told");
    summarizer::wait::acknowledge(&lab.core.conn(), Host::Claude, "A", std::slice::from_ref(&issued.token)).unwrap();
    (lab.col("A", "wait_id").expect("an open episode"), issued.token)
}

fn wait_cols(lab: &Lab, sid: &str) -> Vec<Option<String>> {
    ["wait_id", "wait_reason", "wait_ack_id"].iter().map(|c| lab.col(sid, c)).collect()
}

fn issue_at(lab: &Lab, sid: &str, w: i64) -> Option<summarizer::wait::Wait> {
    let ses = membaton::scope::load_session(&lab.core.conn(), Host::Claude, sid).unwrap().unwrap();
    summarizer::wait::issue(&lab.core, &ses, &membaton::localtime::Zone::Unavailable, w, &|_| true).unwrap()
}

#[test]
fn a_drop_that_removes_the_last_closed_work_ends_its_acknowledged_wait_in_the_scheduler_check_and_the_tick() {
    for via in ["check", "tick"] {
        let lab = Lab::new(json!({"daily_calls": 0}));
        let n = lab.t + 10 * HR;
        lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR)]);
        lab.clock(n);
        let (previous, _) = acknowledged_wait(&lab, n);
        match via {
            "check" => lab.check(n),
            _ => {
                lab.core.tick(&Home { dir: lab.home(), test: true }, n);
            }
        }
        assert_eq!((lab.rows("A"), lab.col("A", "pending_ms")), (0, None), "{via}");
        assert_eq!(wait_cols(&lab, "A")[..2], [None, None], "{via}: the episode ended in the same cleanup (previous {previous})");
        // the next look and a hook without work leave it ended, and there is nothing to tell
        lab.check(n + 1000);
        assert_eq!(lab.col("A", "wait_id"), None, "{via}");
        assert!(issue_at(&lab, "A", n + 2000).is_none(), "{via}");
    }
}

#[test]
fn a_still_open_row_that_closes_before_any_new_prompt_or_sweep_gets_a_fresh_episode_and_the_old_receipt_acks_nothing() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let n = lab.t + 10 * HR;
    let tp = lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR)]);
    lab.prompt(Host::Claude, "A", &tp, "open", "newer open work", n - MIN);
    lab.clock(n);
    let (previous, old_token) = acknowledged_wait(&lab, n);
    lab.check(n);
    assert_eq!((lab.rows("A"), lab.col("A", "pending_ms")), (1, None), "only the open survivor");
    lab.stop(Host::Claude, "A", &tp, "open", Some("new answer"), n + 1000);
    assert!(lab.col("A", "pending_ms").is_some());
    let notice = issue_at(&lab, "A", n + 2000).expect("the new pending interval is told about its pause");
    let fresh = lab.col("A", "wait_id").unwrap();
    assert_ne!(fresh, previous, "a fresh episode");
    assert_eq!(notice.token, format!("wait1:{fresh}"));
    // the old receipt belongs to the old episode: it acknowledges nothing now
    summarizer::wait::acknowledge(&lab.core.conn(), Host::Claude, "A", &[old_token]).unwrap();
    assert_ne!(lab.col("A", "wait_ack_id"), Some(fresh.clone()));
    // the new one does
    summarizer::wait::acknowledge(&lab.core.conn(), Host::Claude, "A", &[notice.token]).unwrap();
    assert_eq!(lab.col("A", "wait_ack_id"), Some(fresh));
    assert!(issue_at(&lab, "A", n + 3000).is_none(), "acknowledged: not told again");
}

#[test]
fn new_work_after_a_drop_through_a_prompt_is_told_again_as_before() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let n = lab.t + 10 * HR;
    let tp = lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR)]);
    lab.clock(n);
    let (previous, _) = acknowledged_wait(&lab, n);
    lab.check(n);
    lab.prompt(Host::Claude, "A", &tp, "new", "new work", n + 1000);
    lab.stop(Host::Claude, "A", &tp, "new", Some("new answer"), n + 2000);
    assert!(issue_at(&lab, "A", n + 3000).is_some());
    assert_ne!(lab.col("A", "wait_id"), Some(previous));
}

#[test]
fn a_surviving_wait_for_the_same_pending_work_keeps_its_episode_and_receipt() {
    for via in ["check", "tick"] {
        let lab = Lab::new(json!({"daily_calls": 0}));
        let n = lab.t + 10 * HR;
        lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR), ("new", n - 5 * MIN, n - 4 * MIN)]);
        lab.clock(n);
        let (previous, _) = acknowledged_wait(&lab, n);
        let before = wait_cols(&lab, "A");
        let pending = lab.col("A", "pending_ms");
        match via {
            "check" => lab.check(n),
            _ => {
                lab.core.tick(&Home { dir: lab.home(), test: true }, n);
            }
        }
        assert_eq!(lab.rows("A"), 1, "{via}: the old turn went");
        assert_eq!((wait_cols(&lab, "A"), lab.col("A", "pending_ms")), (before, pending), "{via}: the pause for the work that stays keeps its episode ({previous})");
        assert!(issue_at(&lab, "A", n + 1000).is_none(), "{via}: acknowledged, so not told again");
    }
}

#[test]
fn a_failed_drop_keeps_the_wait_and_other_sessions_and_flagged_legacy_state_are_not_touched() {
    let lab = Lab::new(json!({"daily_calls": 0}));
    let n = lab.t + 10 * HR;
    lab.seed(Host::Claude, "A", &[("old", n - 9 * HR, n - 8 * HR)]);
    lab.seed(Host::Claude, "B", &[("recent", n - 5 * MIN, n - 4 * MIN)]);
    lab.seed(Host::Codex, "L", &[("l-old", n - 9 * HR, n - 8 * HR)]);
    lab.sql("UPDATE session SET legacy=1, wait_id=77, wait_reason='pause', wait_ack_id=77 WHERE session_id='L'");
    lab.clock(n);
    let (previous, _) = acknowledged_wait(&lab, n);
    let ses_b = membaton::scope::load_session(&lab.core.conn(), Host::Claude, "B").unwrap().unwrap();
    let issued_b = summarizer::wait::issue(&lab.core, &ses_b, &membaton::localtime::Zone::Unavailable, n, &|_| true).unwrap().expect("B's pause");
    summarizer::wait::acknowledge(&lab.core.conn(), Host::Claude, "B", &[issued_b.token]).unwrap();
    let (a_before, b_before, l_before) = (wait_cols(&lab, "A"), wait_cols(&lab, "B"), wait_cols(&lab, "L"));
    // the drop fails: nothing changes, the wait included
    lab.sql("CREATE TRIGGER fail_drop BEFORE INSERT ON summary_log WHEN NEW.outcome='dropped_old' BEGIN SELECT RAISE(ABORT, 'stop'); END");
    assert!(summarizer::turn::drop_old(&lab.core, n).is_err());
    assert_eq!((wait_cols(&lab, "A"), lab.rows("A")), (a_before, 1), "a rollback keeps the episode of the work it kept");
    lab.sql("DROP TRIGGER fail_drop");
    lab.drop(n);
    assert_eq!(wait_cols(&lab, "A")[..2], [None, None], "the drop ended A's (previous {previous})");
    assert_eq!(wait_cols(&lab, "B"), b_before, "another session's episode and receipt stay");
    assert_eq!(wait_cols(&lab, "L"), l_before, "a flagged legacy session's state is its own completion's");
    assert_eq!(lab.rows("L"), 0, "its old row was dropped like any other");
}

// ---- fix round 1, the boundaries between the checks: equality at the previous check, expired at the attempt or at the apply ----

/// The clock reads \`start\` until the \`k\`-th time the run reaches \`point\` ("attempt": just before an attempt reads its time and calls; "apply": just
/// before an outcome takes its transaction), then \`after\`. The probe counts the boundary itself, not clock reads.
fn move_at_boundary(lab: &Lab, c: &Arc<AtomicI64>, point: &'static str, k: usize, after: i64) {
    let (c, seen) = (c.clone(), Arc::new(AtomicI64::new(0)));
    lab.core.summarizer.set_test_probe(Arc::new(move |at| {
        if at == point && seen.fetch_add(1, Ordering::SeqCst) + 1 == k as i64 {
            c.store(after, Ordering::SeqCst);
        }
    }));
}

#[test]
fn equality_at_the_previous_check_and_expired_at_the_attempt_sends_nothing_and_charges_nothing() {
    // closed exactly one interval before the clock of every check: still eligible; the attempt's own time is one millisecond later
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R, |n| n + HR);
    let c = clock_at(n);
    move_at_boundary(&lab, &c, "attempt", 1, n + 1);
    check_on(&lab, &c);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!(lab.fake.inputs().len(), 0, "expired at the time the attempt would be stamped: nothing is sent");
    assert_eq!((lab.rows("A"), lab.n("SELECT count(*) FROM summary_log"), lab.documents()), (1, 0, 0), "no charge, nothing consumed");
    // the control: the same boundary one millisecond earlier sends
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R, |n| n + HR);
    let c = clock_at(n);
    move_at_boundary(&lab, &c, "attempt", 1, n);
    check_on(&lab, &c);
    assert_eq!((lab.fake.inputs().len(), lab.outcomes()), (1, vec!["written".to_string()]));
}

#[test]
fn a_fallback_and_a_correction_judge_the_age_at_their_own_attempt_time() {
    // fallback: the second attempt is stamped over the interval
    let (lab, n) = held_lab(json!({"idle_minutes": 5, "backends": ["anthropic", "openai"], "cross_vendor": true}), 10 * HR, |n| n - R, |n| n + HR);
    lab.fake.push(Step::Setup("test setup failure"));
    let c = clock_at(n);
    move_at_boundary(&lab, &c, "attempt", 2, n + 1);
    check_on(&lab, &c);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!(lab.fake.inputs().len(), 1, "the fallback is not sent");
    // the first call ended before the interval: its own row (the setup error) and its backend stop stand, once; nothing of the group is consumed
    assert_eq!((lab.outcomes(), lab.rows("A"), lab.documents()), (vec!["setup_error".to_string()], 1, 0));
    assert_eq!(lab.n("SELECT count(*) FROM meta WHERE k='summary_stop_cause_anthropic'"), 1, "the backend's stop is kept");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "the completed setup_error row keeps its own latency and is not rewritten");
    // correction: the first reply was reached and valid; it stays unapplied as exactly one stale row
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R, |n| n + HR);
    jp_then_good(&lab);
    let c = clock_at(n);
    move_at_boundary(&lab, &c, "attempt", 2, n + 1);
    check_on(&lab, &c);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!(lab.fake.inputs().len(), 1, "the correction is not sent");
    assert_eq!((lab.outcomes(), lab.rows("A"), lab.documents()), (vec!["stale".to_string()], 1, 0));
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1);
}

#[test]
fn a_result_is_judged_at_its_apply_with_the_high_water_mark_the_transaction_sees_and_stays_accounted() {
    // the call was made at equality; before the outcome's transaction a newer high-water mark is recorded (another writer)
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R, |n| n + HR);
    let c = clock_at(n);
    let core = lab.core.clone();
    lab.core.summarizer.set_test_probe(Arc::new(move |at| {
        if at == "apply" {
            policy::clock(&core.conn(), n + 1).unwrap();
        }
    }));
    check_on(&lab, &c);
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!(lab.fake.inputs().len(), 1);
    assert_eq!(lab.outcomes(), ["stale"], "judged at the apply: nothing of the reply is applied");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1, "the reached call is accounted once");
    assert_eq!((lab.documents(), lab.rows("A")), (0, 1));
    // the control: the mark did not move, so the result applies at equality
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - R, |n| n + HR);
    check_on(&lab, &clock_at(n));
    assert_eq!((lab.outcomes(), lab.rows("A"), lab.documents()), (vec!["written".to_string()], 0, 1));
}

#[test]
fn a_read_that_fails_at_the_correction_gate_voids_the_reached_first_reply_with_one_stale_row_and_a_fixed_diagnostic() {
    let (lab, n) = held_lab(json!({"idle_minutes": 5}), 10 * HR, |n| n - 30 * MIN, |n| n + HR);
    jp_then_good(&lab);
    let core = lab.core.clone();
    let seen = Arc::new(AtomicI64::new(0));
    // the clock rule's table cannot be read exactly when the second attempt takes its last gate; it is back before the outcome's transaction
    lab.core.summarizer.set_test_probe(Arc::new(move |at| {
        let conn = core.conn();
        match at {
            "attempt" if seen.fetch_add(1, Ordering::SeqCst) == 1 => conn.execute_batch("ALTER TABLE meta RENAME TO meta_away").unwrap(),
            "apply" if seen.load(Ordering::SeqCst) == 2 => conn.execute_batch("ALTER TABLE meta_away RENAME TO meta").unwrap(),
            _ => {}
        }
    }));
    check_on(&lab, &clock_at(n));
    lab.core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!(lab.fake.inputs().len(), 1, "no corrective call when the last gate could not be read");
    assert_eq!(lab.outcomes(), ["stale"], "the reached first reply is recorded once and nothing of it is applied");
    assert_eq!(lab.n("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL"), 1);
    assert_eq!((lab.documents(), lab.rows("A")), (0, 1));
    let log = lab.log_text();
    assert!(log.contains("the source could not be judged again after the call; its result is not applied"), "{log}");
    assert!(!log.contains("no such table") && !log.contains("meta"), "a fixed diagnostic: no database text");
}
