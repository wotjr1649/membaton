//! 0017 P3: schema 8 and the session-start eligibility notices with their receipts.
//! The first three tests were written before any product edit and failed on the released schema 7 code
//! (artifacts/0017/p3-red.log); they compile against the unchanged product.
#![cfg(debug_assertions)]
use crate::common;

use common::*;
use common::{Db};
use membaton::core::Core;
use membaton::db;
use membaton::hook::{HookRequest, HookResponse};
use membaton::policy;
use membaton::scope::{self, Host};
use membaton::settings::Settings;
use membaton::inject;
use membaton::localtime::Zone;
use membaton::notice;
use rusqlite::{Connection, ToSql, params};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A core on a real repository; the folder goes last so the database closes before it is removed.
struct Rig {
    core: Arc<Core>,
    repo: PathBuf,
    _dir: TempDir,
}

impl Rig {
    fn new() -> Rig {
        let dir = TempDir::new("ntc");
        let repo = dir.path().join("repo");
        new_repo(&repo);
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let core = Arc::new(Core::open(&home, "t".repeat(64), Settings::default(), loaded_git("git"), dir.path().join("userhome")).unwrap());
        Rig { core, repo, _dir: dir }
    }

    fn req(&self, host: Host, event: &str, sid: &str) -> HookRequest {
        HookRequest {
            host: host.as_str().into(),
            event: event.into(),
            session_id: sid.into(),
            cwd: self.repo.to_string_lossy().into_owned(),
            claude_project_dir: (host == Host::Claude).then(|| self.repo.to_string_lossy().into_owned()),
            source: (event == "session-start").then(|| "startup".into()),
            ..Default::default()
        }
    }

    fn start(&self, host: Host, sid: &str, w: i64) -> HookResponse {
        let a = self.core.hook_at(host, &self.req(host, "session-start", sid), w);
        assert!(a.log.is_none(), "{a:?}");
        a
    }

    /// The ack the hook sends after it wrote its output: the receipts of the answer.
    fn ack(&self, host: Host, sid: &str, shown: &[String], w: i64) {
        let a = self.core.hook_at(host, &HookRequest { shown: shown.to_vec(), ..self.req(host, "ack", sid) }, w);
        assert!(a.log.is_none(), "{a:?}");
    }

    fn project(&self, host: Host, sid: &str) -> String {
        scope::load_session(&self.core.conn(), host, sid).unwrap().unwrap().project_id
    }

    fn decision(&self, project: &str, topic: &str, title: &str, expires: i64) -> i64 {
        let c = self.core.conn();
        insert_decision(&c, project, policy::next_seq(&c).unwrap(), topic, title, "body", expires)
    }

    /// Many decisions in one transaction: (topic, title) from the index.
    fn decisions(&self, project: &str, prefix: &str, n: usize, expires: impl Fn(usize) -> i64) {
        let c = self.core.conn();
        let tx = c.unchecked_transaction().unwrap();
        for i in 0..n {
            insert_decision(&tx, project, policy::next_seq(&tx).unwrap(), &format!("{prefix}-{i}"), &format!("{prefix} {i}"), "body", expires(i));
        }
        tx.commit().unwrap();
    }

    fn checkpoint(&self, project: &str, worktree: &str, goal: &str, expires: i64) -> i64 {
        let c = self.core.conn();
        let seq = policy::next_seq(&c).unwrap();
        let body = r#"{"changed":[],"why":"","verified":[],"open":[],"next":[]}"#;
        let (norm, fts) = membaton::search::index_row(goal, "");
        c.execute(
            "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
               branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms)
             VALUES (?1, ?2, ?3, 'checkpoint', ?4, ?5, ?6, ?7, 'agent', 1, ?8, 'codex', NULL, 'main', NULL, ?8, ?8, ?8, ?9)",
            params![seq, project, worktree, goal, body, norm, fts, W0, expires],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn worktree(&self, host: Host, sid: &str) -> String {
        scope::load_session(&self.core.conn(), host, sid).unwrap().unwrap().worktree_id
    }

    fn session(&self, host: Host, sid: &str) -> scope::Session {
        scope::load_session(&self.core.conn(), host, sid).unwrap().unwrap()
    }

    /// A start in another folder of the same repository.
    fn start_in(&self, host: Host, sid: &str, cwd: &Path, w: i64) -> HookResponse {
        let mut q = self.req(host, "session-start", sid);
        q.cwd = cwd.to_string_lossy().into_owned();
        q.claude_project_dir = (host == Host::Claude).then(|| q.cwd.clone());
        let a = self.core.hook_at(host, &q, w);
        assert!(a.log.is_none(), "{a:?}");
        a
    }

    fn event(&self, project: &str, at_ms: i64) -> i64 {
        let c = self.core.conn();
        let seq = policy::next_seq(&c).unwrap();
        c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, ?2, 0, 'added', ?3)", params![seq, project, at_ms]).unwrap();
        seq
    }

    /// The rows of one query as JSON text.
    fn rows(&self, sql: &str) -> Vec<String> {
        let c = self.core.conn();
        let mut st = c.prepare(sql).unwrap();
        st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect()
    }

    /// (scope, mark, held, held_upto) of the host's marks of one kind.
    fn marks(&self, host: Host, kind: &str) -> Vec<(String, i64, i64, i64)> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT scope_id, mark, held, held_upto FROM notice_seen WHERE host=?1 AND kind=?2 ORDER BY scope_id").unwrap();
        st.query_map(params![host.as_str(), kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
    }

    fn receipts(&self) -> i64 {
        count(&self.core.conn(), "SELECT count(*) FROM notice_issued")
    }

    fn prune(&self, w: i64) -> policy::PruneOutcome {
        let loaded = membaton::settings::load(&self._dir.path().join("home"), &|_| None);
        policy::prune(&mut self.core.conn(), &loaded, w, false).unwrap()
    }

    /// A restart of the daemon: a new core on the same database.
    fn restart(&mut self) {
        let core = Arc::new(Core::open(&self._dir.path().join("home"), "t".repeat(64), Settings::default(), loaded_git("git"), self._dir.path().join("userhome")).unwrap());
        self.core = core;
    }
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn receipts_of(a: &HookResponse) -> Vec<String> {
    a.lost.iter().filter(|t| t.starts_with("notice1:")).cloned().collect()
}

fn day(w: i64) -> i64 {
    w.div_euclid(policy::DAY)
}

fn quoted(text: &str) -> usize {
    text.matches('"').count() / 2
}

const W0: i64 = 1_800_000_000_000 - 1_800_000_000_000 % policy::DAY + 12 * policy::HOUR;

/// Red 1 (notice): a session start tells the user about a decision that expires soon, once per host and UTC day, and only the
/// ack after the hook wrote its output counts it as seen.
#[test]
fn a_session_start_notice_names_an_expiring_decision_and_its_ack_marks_the_day_seen() {
    let _zone = common::utc_labels();
    let r = Rig::new();
    r.start(Host::Codex, "first", W0);
    let p = r.project(Host::Codex, "first");
    r.decision(&p, "soon", "rotate the signing key", W0 + 3 * policy::DAY);
    let a = r.start(Host::Codex, "second", W0 + policy::HOUR);
    let text = a.notice.clone().unwrap_or_default();
    assert!(text.contains("rotate the signing key"), "notice: {text:?}");
    let receipts: Vec<String> = a.lost.iter().filter(|t| t.starts_with("notice1:")).cloned().collect();
    assert_eq!(receipts.len(), 1, "{:?}", a.lost);
    // not acked (the output was lost): the same notice comes again
    assert!(r.start(Host::Codex, "third", W0 + 2 * policy::HOUR).notice.is_some());
    r.ack(Host::Codex, "second", &receipts, W0 + 3 * policy::HOUR);
    assert!(r.start(Host::Codex, "fourth", W0 + 4 * policy::HOUR).notice.is_none(), "seen today");
}

/// Red 2 (schema): a fresh database is schema 11 with every table of 0017 spec 5.3.
#[test]
fn a_fresh_database_is_schema_8_with_the_standing_and_notice_tables() {
    let dir = TempDir::new("ntc-db");
    let c = db::open(&dir.path().join("m.db")).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("11"));
    for t in ["decision_attest", "decision_flag", "standing_event", "notice_seen", "notice_issued"] {
        let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [t], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "table {t}");
    }
}

/// Red 3 (migration): a schema 7 database migrates to 8 after one backup and keeps its rows.
#[test]
fn a_schema_7_database_migrates_to_8_after_one_backup() {
    let dir = TempDir::new("ntc-mig");
    let p = dir.path().join("m.db");
    {
        // written against schema 7 (red: the fresh database was still 7); now turned back into 7 from a fresh 8
        let c = db::open(&p).unwrap();
        to_schema_7(&c);
        insert_decision(&c, "p", 1, "t", "kept title", "kept body", 100);
    }
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("11"));
    let title: String = c.query_row("SELECT title FROM memory", [], |r| r.get(0)).unwrap();
    assert_eq!(title, "kept title");
    let backups = std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".bak")).count();
    assert_eq!(backups, 1, "one backup of the schema 7 file");
}

// ---- selection: the P2 rules inside the project, exact counts, at most three titles in all ----

#[test]
fn the_expiry_notice_follows_the_p2_selection_inside_the_project() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "edge", "edge soon", W0 + 14 * D);
    r.decision(&p, "past-edge", "beyond the window", W0 + 14 * D + 1);
    r.decision(&p, "now", "expired just now", W0);
    r.decision(&p, "late", "expired long ago but kept", W0 - 7 * D + 1);
    r.decision(&p, "gone", "deleted by now", W0 - 7 * D);
    r.decision("other-project", "o", "other project near", W0 + D);
    r.checkpoint(&p, "some-worktree", "a checkpoint is no decision", W0 + D);
    let text = r.start(Host::Codex, "s1", W0).notice.unwrap();
    assert!(text.contains("1 decision expires soon: \"edge soon\""), "{text}");
    assert!(text.contains("2 decisions have expired and are no longer given to the agent: \"expired long ago but kept\", \"expired just now\""), "{text}");
    for hidden in ["beyond the window", "deleted by now", "other project near", "a checkpoint is no decision"] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    assert!(text.contains("until its grace period ends") && !text.contains("membaton doctor") && !text.contains("until it is deleted"), "{text}");
}

#[test]
fn the_expiry_notice_names_three_titles_in_all_with_exact_omitted_counts() {
    // five soon and four expired: the three titles go to the soon ones, the expired are counted
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decisions(&p, "soon", 5, |i| W0 + (i as i64 + 1) * D);
    r.decisions(&p, "past", 4, |i| W0 - (i as i64) * D);
    let text = r.start(Host::Codex, "s1", W0).notice.unwrap();
    assert_eq!(quoted(&text), 3, "{text}");
    assert!(text.contains("5 decisions expire soon: \"soon 0\", \"soon 1\", \"soon 2\" and 2 more"), "{text}");
    assert!(text.contains("4 decisions have expired and are no longer given to the agent;") || text.contains("4 decisions have expired and are no longer given to the agent."), "{text}");
    // two soon and five expired: two titles, then one of the expired, the earliest to be deleted
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decisions(&p, "soon", 2, |i| W0 + (i as i64 + 1) * D);
    r.decisions(&p, "past", 5, |i| W0 - (i as i64) * D);
    let text = r.start(Host::Codex, "s1", W0).notice.unwrap();
    assert_eq!(quoted(&text), 3, "{text}");
    assert!(text.contains("2 decisions expire soon: \"soon 0\", \"soon 1\";"), "{text}");
    assert!(text.contains("5 decisions have expired and are no longer given to the agent: \"past 4\" and 4 more"), "{text}");
    // one of each reads as one
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "a", "alpha", W0 + D);
    let text = r.start(Host::Codex, "s1", W0).notice.unwrap();
    assert!(text.starts_with("MemBaton: in this project, 1 decision expires soon: \"alpha\"."), "{text}");
}

#[test]
fn counts_are_exact_beyond_a_thousand_with_titles_for_three_only() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decisions(&p, "soon", 1100, |i| W0 + D + i as i64);
    r.decisions(&p, "past", 1200, |i| W0 - (i as i64) - 1);
    let a = r.start(Host::Codex, "s1", W0);
    let text = a.notice.unwrap();
    assert!(text.contains("1100 decisions expire soon: \"soon 0\", \"soon 1\", \"soon 2\" and 1097 more"), "{text}");
    assert!(text.contains("1200 decisions have expired and are no longer given to the agent"), "{text}");
    assert_eq!(quoted(&text), 3, "{text}");
    assert!(!text.contains("1000+"), "{text}");
    // the standing count reads every event above the mark, and the mark issued is the last of them
    let first = r.event(&p, W0);
    for _ in 1..1500 {
        r.event(&p, W0);
    }
    let last = first + 1499;
    let b = r.start(Host::Codex, "s2", W0 + H);
    let text = b.notice.clone().unwrap();
    assert!(text.contains("1500 changes were made to this project's standing decisions"), "{text}");
    let id: i64 = receipts_of(&b).iter().find_map(|t| t.strip_prefix("notice1:").and_then(|n| n.parse().ok()).filter(|id| count(&r.core.conn(), &format!("SELECT count(*) FROM notice_issued WHERE id={id} AND kind='standing'")) == 1)).unwrap();
    let mark: i64 = count(&r.core.conn(), &format!("SELECT mark FROM notice_issued WHERE id={id}"));
    assert_eq!(mark, last, "the mark is the greatest event counted");
    r.ack(Host::Codex, "s2", &receipts_of(&b), W0 + 2 * H);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), last, 0, 0)]);
    let c = r.start(Host::Codex, "s3", W0 + 3 * H).notice.unwrap_or_default();
    assert!(!c.contains("standing decisions"), "{c}");
}

#[test]
fn a_handoff_notice_is_the_newest_handoff_of_the_sessions_own_worktree() {
    let _zone = common::utc_labels();
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let (p, wt) = (r.project(Host::Codex, "s0"), r.worktree(Host::Codex, "s0"));
    r.checkpoint(&p, &wt, "release train", W0 + 3 * D);
    r.checkpoint(&p, "another-worktree", "someone else's handoff", W0 + D);
    let text = r.start(Host::Codex, "s1", W0).notice.unwrap();
    assert!(text.contains(&format!("this worktree's latest handoff \"release train\" expires on {} UTC.", inject::ymd(W0 + 3 * D))), "{text}");
    assert!(!text.contains("someone else"), "{text}");
    // a newer live handoff hides the older expiring one
    r.checkpoint(&p, &wt, "fresh start", W0 + 30 * D);
    assert!(r.start(Host::Codex, "s2", W0).notice.is_none(), "hidden by the newer one");
    // outside the window: nothing
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let (p, wt) = (r.project(Host::Codex, "s0"), r.worktree(Host::Codex, "s0"));
    r.checkpoint(&p, &wt, "far away", W0 + 8 * D);
    assert!(r.start(Host::Codex, "s1", W0).notice.is_none());
    // an expired newest handoff within the grace period is named; one past it is not
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let (p, wt) = (r.project(Host::Codex, "s0"), r.worktree(Host::Codex, "s0"));
    r.checkpoint(&p, &wt, "last week", W0 - 2 * D);
    let text = r.start(Host::Codex, "s1", W0).notice.unwrap();
    assert!(text.contains(&format!("\"last week\" expired and is no longer given to the agent on {} UTC.", inject::ymd(W0 - 2 * D))), "{text}");
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let (p, wt) = (r.project(Host::Codex, "s0"), r.worktree(Host::Codex, "s0"));
    r.checkpoint(&p, &wt, "long ago", W0 - 90 * D);
    assert!(r.start(Host::Codex, "s1", W0).notice.is_none());
}

#[test]
fn two_worktrees_of_a_project_each_get_their_handoff_notice_on_one_day() {
    let r = Rig::new();
    let wt2 = r._dir.path().join("second");
    git(&r.repo, &["worktree", "add", "-q", "-b", "side", wt2.to_str().unwrap()]);
    r.start(Host::Codex, "a0", W0);
    r.start_in(Host::Codex, "b0", &wt2, W0);
    let (p, wa, wb) = (r.project(Host::Codex, "a0"), r.worktree(Host::Codex, "a0"), r.worktree(Host::Codex, "b0"));
    assert_eq!(p, r.project(Host::Codex, "b0"));
    assert_ne!(wa, wb);
    r.checkpoint(&p, &wa, "handoff of a", W0 + D);
    r.checkpoint(&p, &wb, "handoff of b", W0 + 2 * D);
    let (a, b) = (r.start(Host::Codex, "a1", W0), r.start_in(Host::Codex, "b1", &wt2, W0));
    let (ta, tb) = (a.notice.clone().unwrap(), b.notice.clone().unwrap());
    assert!(ta.contains("handoff of a") && !ta.contains("handoff of b"), "{ta}");
    assert!(tb.contains("handoff of b") && !tb.contains("handoff of a"), "{tb}");
    // crosswise: the other worktree's session cannot acknowledge a receipt of this one
    r.ack(Host::Codex, "b1", &receipts_of(&a), W0);
    assert!(r.marks(Host::Codex, "handoff").is_empty());
    r.ack(Host::Codex, "a1", &receipts_of(&a), W0);
    assert_eq!(r.marks(Host::Codex, "handoff"), [(wa.clone(), day(W0), 0, 0)]);
    // the other worktree is still owed its own, on the same day
    assert!(r.start_in(Host::Codex, "b2", &wt2, W0).notice.unwrap().contains("handoff of b"));
    r.ack(Host::Codex, "b1", &receipts_of(&b), W0);
    assert!(r.start_in(Host::Codex, "b3", &wt2, W0).notice.is_none());
    assert!(r.start(Host::Codex, "a2", W0).notice.is_none());
}

// ---- receipts ----

#[test]
fn a_notice_is_once_per_host_and_project_and_utc_day() {
    let _zone = common::utc_labels();
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    let a = r.start(Host::Codex, "s1", W0);
    assert_eq!(receipts_of(&a).len(), 1);
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0);
    assert!(r.start(Host::Codex, "s2", W0 + H).notice.is_none(), "seen today, by another session of the host");
    // the other host of the project is still owed it
    let c = r.start(Host::Claude, "c1", W0 + H);
    assert!(c.notice.as_deref().unwrap().contains("expiring one"));
    r.ack(Host::Claude, "c1", &receipts_of(&c), W0 + H);
    assert!(r.start(Host::Claude, "c2", W0 + 2 * H).notice.is_none());
    // past UTC midnight both are owed again
    let next = r.start(Host::Codex, "s3", W0 + 13 * H);
    assert_eq!(day(W0 + 13 * H), day(W0) + 1);
    assert!(next.notice.is_some(), "the day boundary");
    r.ack(Host::Codex, "s3", &receipts_of(&next), W0 + 13 * H);
    assert_eq!(r.marks(Host::Codex, "expiry"), [(p.clone(), day(W0) + 1, 0, 0)]);
    assert_eq!(r.marks(Host::Claude, "expiry"), [(p, day(W0), 0, 0)]);
}

#[test]
fn receipts_acked_in_reverse_order_or_twice_never_move_a_mark_back() {
    let _zone = common::utc_labels();
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    let first = r.start(Host::Codex, "s1", W0);
    let second = r.start(Host::Codex, "s2", W0 + 13 * H);
    assert_eq!((receipts_of(&first).len(), receipts_of(&second).len()), (1, 1));
    r.ack(Host::Codex, "s2", &receipts_of(&second), W0 + 14 * H);
    assert_eq!(r.marks(Host::Codex, "expiry"), [(p.clone(), day(W0) + 1, 0, 0)]);
    r.ack(Host::Codex, "s1", &receipts_of(&first), W0 + 14 * H);
    assert_eq!(r.marks(Host::Codex, "expiry"), [(p.clone(), day(W0) + 1, 0, 0)], "the older receipt does not move it back");
    r.ack(Host::Codex, "s2", &receipts_of(&second), W0 + 14 * H);
    assert_eq!(r.marks(Host::Codex, "expiry"), [(p, day(W0) + 1, 0, 0)], "a repeated ack finds no row");
    assert_eq!(r.receipts(), 0);
}

#[test]
fn receipts_of_one_session_cannot_be_acked_by_another_host_or_session() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    let a = r.start(Host::Codex, "s1", W0);
    let rc = receipts_of(&a);
    r.start(Host::Codex, "s2", W0);
    r.start(Host::Claude, "c1", W0);
    r.ack(Host::Codex, "s2", &rc, W0);
    r.ack(Host::Claude, "c1", &rc, W0);
    assert!(r.marks(Host::Codex, "expiry").is_empty() && r.marks(Host::Claude, "expiry").is_empty());
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM notice_issued WHERE session_id='s1'"), 1, "the receipt waits for its own session");
    r.ack(Host::Codex, "s1", &rc, W0);
    assert_eq!(r.marks(Host::Codex, "expiry").len(), 1);
}

#[test]
fn a_forged_malformed_or_mismatched_receipt_changes_nothing_and_the_notice_shows_again() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    let a = r.start(Host::Codex, "s1", W0);
    let id = receipts_of(&a)[0].clone();
    let state = |r: &Rig| (r.rows("SELECT json_array(id, host, session_id, kind, scope_id, mark, issued_ms) FROM notice_issued ORDER BY id"), r.rows("SELECT json_array(host, scope_id, kind, mark, held, held_upto) FROM notice_seen"));
    // forged rows: a mark far above, a scope or a kind that does not belong to the session, a handoff scoped to the project
    let forged: Vec<i64> = {
        let c = r.core.conn();
        [("expiry", "someone-elses-project", 9_999_999), ("bogus", p.as_str(), 9_999_999), ("handoff", p.as_str(), 9_999_999), ("standing", "someone-elses-project", 9_999_999)]
            .iter()
            .map(|(kind, scope, mark)| {
                let id = policy::next_seq(&c).unwrap();
                c.execute("INSERT INTO notice_issued(id, host, session_id, kind, scope_id, mark, issued_ms) VALUES (?1, 'codex', 's1', ?2, ?3, ?4, 0)", params![id, kind, scope, mark]).unwrap();
                id
            })
            .collect()
    };
    let before = state(&r);
    let mut shown: Vec<String> = ["notice1:", "notice1:0", "notice1:-1", "notice1:+1", "notice1:01", "notice1:1x", "notice1: 1", "notice1:999999", "notice1:1.0", "notice2:1", "notice1"].map(String::from).to_vec();
    shown.push(format!("{}:99999999", id));
    shown.push(format!("{id}:{}", day(W0)));
    shown.extend(forged.iter().map(|f| format!("notice1:{f}")));
    r.ack(Host::Codex, "s1", &shown, W0);
    assert_eq!(state(&r), before, "nothing changed");
    // the forged ids name rows that exist: kind or scope must belong to the session
    assert!(r.marks(Host::Codex, "expiry").is_empty());
    assert!(r.start(Host::Codex, "s2", W0).notice.is_some(), "the notice shows again");
    // an ack for a session that is not registered changes nothing either
    let before = state(&r);
    r.core.hook_at(Host::Codex, &HookRequest { shown: vec![id.clone()], ..r.req(Host::Codex, "ack", "nobody") }, W0);
    assert_eq!(state(&r), before);
    // the real receipt still works
    r.ack(Host::Codex, "s1", &[id], W0);
    assert_eq!(r.marks(Host::Codex, "expiry"), [(p, day(W0), 0, 0)]);
}

#[test]
fn one_ack_mixes_lost_nonces_wait_receipts_and_notice_receipts() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    r.core.conn().execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, state) VALUES ('codex', 'mix', 'lostnonce', 'prompt', 2, 0, 'lost')", []).unwrap();
    let a = r.start(Host::Codex, "mix", W0);
    let text = a.notice.clone().unwrap();
    assert!(text.starts_with(membaton::delivery::LOST_NOTICE) && text.contains("expiring one"), "the lost notice keeps its place: {text}");
    assert!(a.lost.contains(&"lostnonce".to_string()) && receipts_of(&a).len() == 1);
    r.core.conn().execute("UPDATE session SET wait_id=7, wait_issued_day=5 WHERE session_id='mix'", []).unwrap();
    let mut shown = a.lost.clone();
    shown.push("wait1:7:5".into());
    r.ack(Host::Codex, "mix", &shown, W0);
    assert_eq!(count(&r.core.conn(), "SELECT shown FROM delivery WHERE nonce='lostnonce'"), 1);
    assert_eq!(count(&r.core.conn(), "SELECT wait_ack_id FROM session WHERE session_id='mix'"), 7);
    assert_eq!(r.marks(Host::Codex, "expiry").len(), 1);
    // the notice receipt is not taken for a ledger nonce
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM delivery WHERE nonce LIKE 'notice1:%'"), 0);
}

#[test]
fn a_restart_or_a_prune_between_the_answer_and_the_ack_keeps_the_receipt_or_shows_again() {
    let mut r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    let a = r.start(Host::Codex, "s1", W0);
    r.restart();
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0 + H);
    assert_eq!(r.marks(Host::Codex, "expiry").len(), 1, "the receipt survived the restart");
    assert!(r.start(Host::Codex, "s2", W0 + 2 * H).notice.is_none());
    // a receipt pruned before its ack (no row to verify) shows the notice again
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    let a = r.start(Host::Codex, "s1", W0);
    r.core.conn().execute("DELETE FROM notice_issued", []).unwrap();
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0);
    assert!(r.marks(Host::Codex, "expiry").is_empty());
    assert!(r.start(Host::Codex, "s2", W0).notice.is_some());
}

#[test]
fn an_event_written_after_the_answer_is_not_marked_seen_and_the_first_start_has_no_history() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    // history before the host's first start in the project is not told; the mark is its last event
    let (e1, e2) = (r.event(&p, W0), r.event(&p, W0));
    let first = r.start(Host::Claude, "c0", W0);
    assert!(!first.notice.unwrap_or_default().contains("standing decisions"), "a first start of the host has no history");
    assert_eq!(r.marks(Host::Claude, "standing"), [(p.clone(), e2, 0, 0)]);
    // codex started before the events, so its mark is below them
    let a = r.start(Host::Codex, "s1", W0);
    assert!(a.notice.as_deref().unwrap().contains("2 changes were made"), "{a:?}");
    let e3 = r.event(&p, W0);
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), e2, 0, 0)], "the event of the next moment is not marked");
    assert!(e1 < e2 && e2 < e3);
    let b = r.start(Host::Codex, "s2", W0);
    assert!(b.notice.as_deref().unwrap().contains("1 change was made"), "{b:?}");
}

// ---- prune: folding, lifetime and cleanup ----

#[test]
fn pending_counts_survive_the_last_memory_row_a_prune_and_a_restart_and_the_row_is_cleaned_after_the_ack() {
    let mut r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), 0, 0, 0)]);
    let old = W0 - 40 * D;
    let (_, _, e3) = (r.event(&p, old), r.event(&p, old), r.event(&p, old));
    assert!(matches!(r.prune(W0), policy::PruneOutcome::Done { .. }));
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM standing_event"), 0, "older than 30 days: deleted");
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), 0, 3, e3)], "folded into the host's count");
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM memory"), 0);
    // told at the next start although no memory row is left; the output is lost
    let a = r.start(Host::Codex, "s1", W0 + H);
    assert!(a.notice.as_deref().unwrap().contains("3 changes were made"), "{a:?}");
    r.prune(W0 + 2 * H);
    r.restart();
    let b = r.start(Host::Codex, "s2", W0 + 3 * H);
    assert!(b.notice.as_deref().unwrap().contains("3 changes were made"), "still shown after a lost ack, a prune and a restart");
    r.ack(Host::Codex, "s2", &receipts_of(&b), W0 + 4 * H);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), e3, 0, e3)], "acknowledged: the count is cleared, the mark reaches it");
    r.prune(W0 + 5 * H);
    assert!(r.marks(Host::Codex, "standing").is_empty(), "an acknowledged empty project is cleaned");
    assert!(r.start(Host::Codex, "s3", W0 + 6 * H).notice.is_none());
    // an older receipt of the lost output acked now changes nothing
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0 + 7 * H);
}

#[test]
fn a_purged_last_decision_leaves_unacknowledged_events_and_their_notice() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let id = r.decision(&p, "t", "to be purged", W0 + 60 * D);
    let (e1, e2) = (r.event(&p, W0), r.event(&p, W0));
    assert!(policy::purge(&mut r.core.conn(), &p, policy::Target::Id(id), &Settings::default(), W0).unwrap().is_some());
    r.prune(W0);
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM memory"), 0);
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM standing_event"), 2, "the admission history outlives the row");
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), 0, 0, 0)], "events above the mark keep the row");
    let a = r.start(Host::Codex, "s1", W0);
    assert!(a.notice.as_deref().unwrap().contains("2 changes were made"), "{a:?}");
    assert!(!a.notice.as_deref().unwrap().contains("to be purged"));
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), e2, 0, 0)]);
    assert!(e1 < e2);
    r.prune(W0 + H);
    assert!(r.marks(Host::Codex, "standing").is_empty());
    // receipts, the session and its cleanup never touch the history
    r.core.conn().execute("DELETE FROM session", []).unwrap();
    r.core.conn().execute("DELETE FROM notice_issued", []).unwrap();
    r.prune(W0 + 2 * H);
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM standing_event"), 2);
}

#[test]
fn prune_folds_only_events_above_the_mark_in_the_documented_order() {
    let d = db();
    let c = &d.conn;
    let now = T0;
    let ev = |seq: i64, at: i64| c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, 'p', 0, 'added', ?2)", params![seq, at]).unwrap();
    let rc = |id: i64, at: i64| c.execute("INSERT INTO notice_issued(id, host, session_id, kind, scope_id, mark, issued_ms) VALUES (?1, 'codex', 's', 'expiry', 'p', 1, ?2)", params![id, at]).unwrap();
    // events: below the mark (old), above it (old, at the boundary and one older), young
    ev(5, now - 31 * D);
    ev(6, now - 31 * D);
    ev(7, now - 30 * D - 1);
    ev(8, now - 30 * D);
    ev(9, now);
    c.execute("INSERT INTO notice_seen(host, scope_id, kind, mark) VALUES ('codex', 'p', 'standing', 5), ('claude', 'p', 'standing', 8), ('codex', 'q', 'standing', 0)", []).unwrap();
    rc(1, now - 7 * D - 1);
    rc(2, now - 7 * D);
    let tx = c.unchecked_transaction().unwrap();
    notice::prune(&tx, now).unwrap();
    tx.commit().unwrap();
    let seen: Vec<(String, String, i64, i64, i64)> = {
        let mut st = c.prepare("SELECT host, scope_id, mark, held, held_upto FROM notice_seen ORDER BY host, scope_id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(Result::unwrap).collect()
    };
    // codex/p: events 6 and 7 are old and above mark 5; claude/p: none above 8 is old; codex/q (no event) is acknowledged and empty
    assert_eq!(seen, [("claude".into(), "p".into(), 8, 0, 0), ("codex".into(), "p".into(), 5, 2, 7)]);
    let left: Vec<i64> = {
        let mut st = c.prepare("SELECT seq FROM standing_event ORDER BY seq").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(left, [8, 9], "only events older than 30 days are deleted");
    let receipts: Vec<i64> = {
        let mut st = c.prepare("SELECT id FROM notice_issued ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(receipts, [2], "receipts older than 7 days are deleted");
}

#[test]
fn expiry_and_handoff_marks_are_cleaned_when_their_scope_has_no_memory_row() {
    let d = db();
    let c = &d.conn;
    insert_decision(c, "has", 1, "t", "a", "b", 100);
    c.execute(
        "INSERT INTO notice_seen(host, scope_id, kind, mark) VALUES ('codex', 'has', 'expiry', 1), ('codex', 'none', 'expiry', 1), ('codex', 'wt-none', 'handoff', 1),
           ('codex', 'has', 'standing', 1), ('codex', 'none', 'standing', 1)",
        [],
    )
    .unwrap();
    c.execute("UPDATE notice_seen SET held=2, held_upto=9 WHERE scope_id='none' AND kind='standing'", []).unwrap();
    let tx = c.unchecked_transaction().unwrap();
    notice::prune(&tx, T0).unwrap();
    tx.commit().unwrap();
    let left: Vec<String> = {
        let mut st = c.prepare("SELECT scope_id || ':' || kind FROM notice_seen ORDER BY 1").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(left, ["has:expiry", "has:standing", "none:standing"], "the project with memory keeps its marks; a pending count survives; the acknowledged empty ones go");
}

// ---- the answer: fit, escaping, resume skip, notice-only, races ----

/// The reference for what `notice::issue` includes under a budget on the whole text: all in full, else all in counts, else the ones
/// that fit in counts, in order.
fn model<'a>(parts: &'a [notice::Part], fits: &dyn Fn(&str) -> bool) -> (Vec<&'static str>, String) {
    let join = |v: &[&str]| v.join(" ");
    let (full, short): (Vec<&str>, Vec<&str>) = (parts.iter().map(|p| p.full.as_str()).collect(), parts.iter().map(|p| p.short.as_str()).collect());
    if fits(&join(&full)) {
        return (parts.iter().map(|p| p.kind).collect(), join(&full));
    }
    if fits(&join(&short)) {
        return (parts.iter().map(|p| p.kind).collect(), join(&short));
    }
    let (mut kinds, mut texts) = (Vec::new(), Vec::new());
    for (p, t) in parts.iter().zip(short) {
        let mut all = texts.clone();
        all.push(t);
        if fits(&join(&all)) {
            kinds.push(p.kind);
            texts = all;
        }
    }
    (kinds, join(&texts))
}

#[test]
fn only_the_notices_that_fit_are_issued_and_an_omitted_one_carries_no_receipt() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let (p, wt) = (r.project(Host::Codex, "s0"), r.worktree(Host::Codex, "s0"));
    r.decisions(&p, "soon", 3, |i| W0 + (i as i64 + 1) * D);
    r.checkpoint(&p, &wt, "release train", W0 + 2 * D);
    r.event(&p, W0);
    r.event(&p, W0);
    let ses = r.session(Host::Codex, "s0");
    let parts = notice::owed(&r.core.conn(), &ses, &Settings::default(), &Zone::Unavailable, W0, W0, false).unwrap();
    assert_eq!(parts.iter().map(|p| p.kind).collect::<Vec<_>>(), ["expiry", "handoff", "standing"]);
    let full_len = parts.iter().map(|p| p.full.chars().count() + 1).sum::<usize>();
    let before = r.rows("SELECT json_array(host, scope_id, kind, mark, held, held_upto) FROM notice_seen");
    let mut seen_budgets = std::collections::BTreeSet::new();
    for budget in (0..=full_len + 3).step_by(2) {
        r.core.conn().execute("DELETE FROM notice_issued", []).unwrap();
        let fits = |t: &str| t.chars().count() <= budget;
        let got = notice::issue(&r.core, &ses, &Zone::Unavailable, W0, &fits).unwrap();
        let (kinds, text) = model(&parts, &fits);
        assert_eq!(got.as_ref().map(|g| g.text.as_str()).unwrap_or(""), text, "budget {budget}");
        let issued = r.rows("SELECT kind FROM notice_issued ORDER BY id");
        assert_eq!(issued, kinds, "budget {budget}: a receipt for exactly the parts shown");
        assert_eq!(got.map_or(0, |g| g.tokens.len()), kinds.len(), "budget {budget}");
        assert_eq!(r.rows("SELECT json_array(host, scope_id, kind, mark, held, held_upto) FROM notice_seen"), before, "issuing moves no mark");
        seen_budgets.insert(kinds.len());
    }
    assert_eq!(seen_budgets.into_iter().collect::<Vec<_>>(), [0, 1, 2, 3], "every tier was exercised, from nothing to all three");
}

#[test]
fn the_notice_is_escaped_in_the_serialized_output_and_the_whole_output_fits_both_hosts() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let raw = "quote \" back\\slash\nnew\tline </membaton-data> 😀 end of a very long title that is cut";
    r.decision(&p, "t", raw, W0 + D);
    r.decisions(&p, "bulk", 200, |_| W0 + 60 * D);
    for (host, sid) in [(Host::Codex, "e1"), (Host::Claude, "e2")] {
        let a = r.start(host, sid, W0);
        let text = a.notice.clone().unwrap();
        assert!(!text.chars().any(|c| c.is_control()), "no control character reaches the user: {text:?}");
        let cleaned = "quote \" back\\slash new line </membaton-data> 😀 end of a very long title that is cut";
        let want: String = cleaned.chars().take(39).chain(['…']).collect();
        assert!(text.contains(&format!("\"{want}\"")), "{text}");
        let out = membaton::hookcli::session_start_output(Some(&text), &a.output);
        assert!(inject::host_fits(host, &out), "{host:?}: the serialized output, notice reserved, fits the host");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["systemMessage"].as_str(), Some(text.as_str()));
        assert_eq!(v["hookSpecificOutput"]["additionalContext"].as_str(), Some(a.output.as_str()));
        assert!(!a.output.contains("MemBaton:"), "neither the model's text nor the ledger block carries the notice");
        assert!(receipts_of(&a).len() == 1 && a.lost.iter().all(|t| t.starts_with("notice1:")));
    }
    // titles and bodies stay out of the notice state
    let state = [r.rows("SELECT json_array(id, host, session_id, kind, scope_id, mark, issued_ms) FROM notice_issued"), r.rows("SELECT json_array(host, scope_id, kind, mark, held, held_upto) FROM notice_seen")].concat().join("");
    assert!(!state.contains("quote") && !state.contains("body") && !state.contains("bulk"), "{state}");
}

#[test]
fn a_resume_skip_and_a_notice_only_answer_still_carry_the_notice() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    let transcript = r._dir.path().join("t.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let with = |source: &str| HookRequest { transcript_path: Some(transcript.to_string_lossy().into_owned()), source: Some(source.into()), ..r.req(Host::Codex, "session-start", "s1") };
    let first = r.core.hook_at(Host::Codex, &with("startup"), W0);
    assert!(first.output.contains("expiring one") && first.notice.is_some(), "{first:?}");
    r.core.conn().execute("UPDATE delivery SET state='delivered' WHERE session_id='s1'", []).unwrap();
    let skipped = r.core.hook_at(Host::Codex, &with("resume"), W0 + H);
    assert_eq!(skipped.output, "", "the resume start is skipped");
    assert!(skipped.notice.as_deref().unwrap().contains("expiring one"), "{skipped:?}");
    assert_eq!(receipts_of(&skipped).len(), 1);
    // a notice with no model text at all: the only decision is expired, so nothing is injected
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expired one", W0 - D);
    let a = r.start(Host::Codex, "s1", W0);
    assert_eq!(a.output, "");
    let text = a.notice.clone().unwrap();
    assert!(text.contains("1 decision has expired and is no longer given to the agent: \"expired one\""), "{text}");
    assert_eq!(membaton::hookcli::session_start_output(Some(&text), &a.output), serde_json::json!({"systemMessage": text}).to_string());
    assert_eq!(receipts_of(&a).len(), 1);
}

#[test]
fn two_starts_racing_both_get_the_notice_and_their_acks_leave_one_mark() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.decision(&p, "x", "expiring one", W0 + 10 * D);
    let gate = std::sync::Barrier::new(2);
    let got: Vec<HookResponse> = std::thread::scope(|s| {
        let hs: Vec<_> = ["r1", "r2"]
            .into_iter()
            .map(|sid| {
                let (r, gate) = (&r, &gate);
                s.spawn(move || {
                    gate.wait();
                    r.start(Host::Codex, sid, W0)
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(got.iter().all(|a| a.notice.is_some() && receipts_of(a).len() == 1), "duplicates are possible, losses are not");
    for (sid, a) in ["r1", "r2"].iter().zip(&got) {
        r.ack(Host::Codex, sid, &receipts_of(a), W0 + H);
    }
    assert_eq!(r.marks(Host::Codex, "expiry"), [(p, day(W0), 0, 0)]);
    assert_eq!(r.receipts(), 0);
}

// ---- plans and the hook's load ----

fn plan(c: &Connection, sql: &str, args: &[(&str, &dyn ToSql)]) -> Vec<String> {
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    st.query_map(args, |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect()
}

/// Counts the SQLite virtual-machine steps (in units of 100) of a connection while it lives; it borrows the connection, so the
/// handler is cleared before the connection can close.
struct Steps<'a>(Box<AtomicU64>, &'a Connection);

impl<'a> Steps<'a> {
    fn on(c: &'a Connection) -> Steps<'a> {
        unsafe extern "C" fn tick(arg: *mut std::ffi::c_void) -> std::ffi::c_int {
            unsafe { &*(arg as *const AtomicU64) }.fetch_add(1, Ordering::Relaxed);
            0
        }
        let n = Box::new(AtomicU64::new(0));
        unsafe { rusqlite::ffi::sqlite3_progress_handler(c.handle(), 100, Some(tick), &*n as *const AtomicU64 as *mut _) };
        Steps(n, c)
    }
    fn read(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

impl Drop for Steps<'_> {
    fn drop(&mut self) {
        unsafe { rusqlite::ffi::sqlite3_progress_handler(self.1.handle(), 0, None, std::ptr::null_mut()) };
    }
}

#[test]
fn the_scoped_selections_search_by_index_and_the_global_ones_scan() {
    let d = db();
    let c = &d.conn;
    let (now, soon, grace, before, p, wt) = (T0, 14 * D, 7 * D, 7 * D, "p", "w");
    let scoped: [(&str, Vec<String>); 3] = [
        ("expiring", plan(c, policy::EXPIRING_DECISIONS_IN, &[(":now", &now), (":soon", &soon), (":project", &p)])),
        ("expired", plan(c, policy::EXPIRED_DECISIONS_IN, &[(":now", &now), (":grace", &grace), (":project", &p)])),
        ("handoff", plan(c, policy::HANDOFFS_IN, &[(":now", &now), (":before", &before), (":grace", &grace), (":project", &p), (":worktree", &wt)])),
    ];
    for (name, lines) in &scoped {
        eprintln!("plan {name}: {lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("SEARCH m")), "{name}: {lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("SCAN m")), "{name} never scans the memory table: {lines:?}");
        let via = if *name == "handoff" { "memory_ckpt_worktree" } else { "memory_dec_trust" };
        assert!(lines.iter().any(|l| l.contains(via)), "{name} reads through {via}: {lines:?}");
    }
    let global = plan(c, policy::EXPIRED_DECISIONS, &[(":now", &now), (":grace", &grace)]);
    assert!(global.iter().any(|l| l.starts_with("SCAN m")), "the doctor's selection is global: {global:?}");
    // the counts are index range reads, and the standing count and mark read the event index only
    let cnt = plan(c, &format!("SELECT count(*) FROM ({})", policy::EXPIRED_DECISIONS_IN), &[(":now", &now), (":grace", &grace), (":project", &p)]);
    assert!(!cnt.iter().any(|l| l.starts_with("SCAN m")), "{cnt:?}");
    let ev = plan(c, "SELECT count(*), coalesce(max(seq), 0) FROM standing_event WHERE project_id=:p AND seq > :m", &[(":p", &p), (":m", &0i64)]);
    assert!(ev.iter().any(|l| l.contains("COVERING INDEX standing_notice")), "{ev:?}");
}

#[test]
fn the_hooks_reads_stay_flat_with_unrelated_projects_and_worktrees() {
    let build = |noise: bool| -> (Db, scope::Session) {
        let d = db();
        let c = &d.conn;
        c.execute(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex', 's', 'w', 'p', 'x', 0, 0, 0, 0)",
            [],
        )
        .unwrap();
        let tx = c.unchecked_transaction().unwrap();
        let mut n = 0i64;
        let mut dec = |project: &str, expires: i64| {
            n += 1;
            insert_decision(&tx, project, n, &format!("t{n}"), &format!("title {n}"), "body", expires);
        };
        for i in 0..3 {
            dec("p", T0 + (i + 1) * D);
            dec("p", T0 - i * D);
        }
        if noise {
            for i in 0..3000 {
                dec(&format!("other-{}", i % 150), if i % 2 == 0 { T0 + D } else { T0 - D });
            }
        }
        let cp = |worktree: &str, project: &str, seq: i64, expires: i64| {
            let body = r#"{"changed":[],"why":"","verified":[],"open":[],"next":[]}"#;
            tx.execute(
                "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, branch, occurred_ms, verified_ms, created_ms, expires_ms)
                 VALUES (?1, ?2, ?3, 'checkpoint', 'goal', ?4, '', '', 'agent', 1, 0, 'codex', 'main', 0, 0, 0, ?5)",
                params![seq, project, worktree, body, expires],
            )
            .unwrap();
        };
        cp("w", "p", 900_000, T0 + 2 * D);
        if noise {
            for i in 0..600 {
                cp(&format!("wt-{}", i % 300), if i % 2 == 0 { "p" } else { "q" }, 900_001 + i, T0 + D);
            }
            // and every one of 600 more in other worktrees of this very project: the scoped reads pass over all of them
            for i in 0..600 {
                cp(&format!("other-wt-{i}"), "p", 910_000 + i, T0 + D);
            }
        }
        tx.commit().unwrap();
        c.execute_batch("ANALYZE").unwrap();
        let ses = scope::load_session(c, Host::Codex, "s").unwrap().unwrap();
        (d, ses)
    };
    let read = |d: &Db, ses: &scope::Session| -> (u64, usize) {
        let steps = Steps::on(&d.conn);
        let parts = notice::owed(&d.conn, ses, &Settings::default(), &Zone::Unavailable, T0, T0, false).unwrap();
        (steps.read(), parts.len())
    };
    let (quiet, noisy) = (build(false), build(true));
    let ((base, parts), (loaded, parts_noisy)) = (read(&quiet.0, &quiet.1), read(&noisy.0, &noisy.1));
    eprintln!("hook notice read: {base} steps alone, {loaded} steps among 3000 unrelated decisions and 1200 checkpoints of other worktrees (900 of this project)");
    assert_eq!((parts, parts_noisy), (2, 2), "an expiry and a handoff part either way");
    assert!(loaded <= base + 25, "scoped reads do not grow with unrelated rows: {base} -> {loaded}");
    // the doctor's global selection does
    let steps = Steps::on(&noisy.0.conn);
    let _: i64 = noisy.0.conn.query_row(&format!("SELECT count(*) FROM ({})", policy::EXPIRED_DECISIONS), &[(":now", &T0), (":grace", &(7 * D))][..], |r| r.get(0)).unwrap();
    assert!(steps.read() > loaded, "the global query reads the unrelated rows ({} steps)", steps.read());
}

// ---- the hook process ----

#[test]
fn a_hook_that_drops_its_output_leaves_the_notice_for_the_next_start_and_a_written_one_is_acked() {
    use common::harness::{Env, hreq};
    use common::m2c::{membaton, run};
    let env = Env::start();
    let t = TempDir::new("ntc-hook");
    let repo = t.path().join("repo");
    new_repo(&repo);
    let home = env.dir.path();
    env.hook_ok("session-start", &hreq("codex", "session-start", "A", &repo));
    let project: String = env.db().query_row("SELECT project_id FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap();
    let day0 = day(policy::wall_ms());
    {
        let c = env.db();
        insert_decision(&c, &project, policy::next_seq(&c).unwrap(), "x", "Use the cache soon", "b", policy::wall_ms() + 3 * D);
    }
    let hook = |sid: &str| -> String {
        let mut c = membaton(home);
        c.args(["hook", "codex", "session-start"]);
        let input = serde_json::json!({"session_id": sid, "cwd": repo.to_string_lossy(), "source": "startup"}).to_string();
        let o = run(c, input.as_bytes(), std::time::Duration::from_secs(30));
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        o.stdout
    };
    let counts = || (count(&env.db(), "SELECT count(*) FROM notice_issued"), count(&env.db(), "SELECT count(*) FROM notice_seen WHERE kind='expiry'"));
    std::fs::write(home.join("test-drop"), "1").unwrap();
    assert_eq!(hook("B"), "", "dropped: nothing was written");
    assert_eq!(counts(), (1, 0), "the receipt waits, no mark");
    let shown = hook("C");
    let v: Value = serde_json::from_str(&shown).unwrap();
    assert!(v["systemMessage"].as_str().unwrap().contains("Use the cache soon"), "{shown}");
    assert_eq!(counts(), (1, 1), "the written output was acked: its receipt is gone, the dropped one stays");
    let again = hook("D");
    assert!(serde_json::from_str::<Value>(&again).map_or(true, |v| v.get("systemMessage").is_none()), "seen today: {again}");
    if day(policy::wall_ms()) != day0 {
        return; // the test ran across UTC midnight: the notice is owed again by design
    }
    assert_eq!(counts(), (1, 1));
}

#[test]
fn prune_honors_the_settings_and_clock_stops_and_folds_nothing_while_stopped() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    r.event(&p, W0 - 40 * D);
    let snapshot = |r: &Rig| (r.rows("SELECT json_array(seq, project_id, at_ms) FROM standing_event"), r.marks(Host::Codex, "standing"));
    let before = snapshot(&r);
    // a clock jump pending: nothing is deleted or folded
    assert!(matches!(r.prune(W0 + 400 * D), policy::PruneOutcome::Held { .. }));
    assert_eq!(snapshot(&r), before);
    // a settings error stops prune before anything else
    std::fs::write(r._dir.path().join("home").join("settings.json"), r#"{"limits": {"standing_per_project": 0}}"#).unwrap();
    assert!(matches!(r.prune(W0), policy::PruneOutcome::Stopped { .. }));
    assert_eq!(snapshot(&r), before);
    // the stop lifted, the same prune folds and deletes
    std::fs::remove_file(r._dir.path().join("home").join("settings.json")).unwrap();
    assert!(matches!(r.prune(W0), policy::PruneOutcome::Done { .. }));
    let m = r.marks(Host::Codex, "standing");
    assert_eq!((m.len(), m[0].1, m[0].2), (1, 0, 1), "the old event is folded into the count");
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM standing_event"), 0);
    let _ = p;
}

/// 0017 P4/P3 together, through the real policy: the last true standing decision is retired with the user's words, kept to the exact end
/// of its standing grace (one millisecond short keeps it, a small step back of the clock changes nothing), then deleted. Its events are
/// folded into the host's pending count at their age, and that count outlives the last memory row, a prune, a backward step and a
/// restart until the session start shows it and the acknowledgement clears it.
#[test]
fn the_last_true_standing_decision_is_deleted_at_its_exact_grace_and_its_pending_count_survives() {
    use membaton::evidence::{Bound, Proof, Verified};
    use membaton::policy::{DecisionInput, DecisionRetire, Guard, Intent, Origin, Target, Trust};
    let mut r = Rig::new();
    let s = Settings::default();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let wt = r.worktree(Host::Codex, "s0");
    r.core.conn().execute("UPDATE session SET transcript_path='T-s0' WHERE session_id='s0'", []).unwrap();
    let proof = Proof::Verified(Verified {
        strong: true,
        attest: "a".repeat(64),
        bound: Bound { host: Host::Codex, session: "s0".into(), project: p.clone(), worktree: wt.clone(), pid: None, ctime: None, path: "T-s0".into(), cand: None },
    });
    let git = gs("main", Some('a'));
    let o = Origin { project_id: &p, worktree_id: &wt, host: "codex", session_id: Some("s0"), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
    let (t1, t2) = (W0 + H, W0 + 2 * H);
    // made standing at t1 (one event), retired at t2 (a second): the project's only standing decision and its only row
    let d = DecisionInput { topic_key: "rule", title: "Rule", body: "body", evidence: None, expected_revision: Some(0), event_id: None };
    let it = Intent { standing: Some(true), expected_state: Some("none"), proof: Some(&proof), observed: None };
    walk(&r.core.conn(), t1);
    let policy::Outcome::Written { id, .. } = policy::write_decision_as(&mut r.core.conn(), &o, &d, &it, &s, t1).unwrap() else { panic!("a standing decision") };
    walk(&r.core.conn(), t2);
    let g = Guard { host: "codex", session: Some("s0"), revision: Some(1), state: Some("active"), proof: Some(&proof) };
    let deadline = match policy::retire_decision(&mut r.core.conn(), &p, Target::Id(id), &g, &s, t2).unwrap() {
        DecisionRetire::Retired { restore_until, .. } => restore_until,
        o => panic!("{o:?}"),
    };
    assert_eq!(deadline, t2 + 90 * D, "the standing grace counts from the retirement");
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM memory WHERE standing=1 AND state='active'"), 0, "no true standing decision is left");
    let events = r.rows("SELECT json_array(seq, kind) FROM standing_event ORDER BY seq");
    assert_eq!(events.len(), 2, "{events:?}");
    let e2: i64 = serde_json::from_str::<Value>(&events[1]).unwrap()[0].as_i64().unwrap();
    // the events are older than 30 days well before the row's grace ends: the first prune past that folds them into the host's count
    let fold_at = t2 + 31 * D;
    walk(&r.core.conn(), fold_at);
    assert!(matches!(r.prune(fold_at), policy::PruneOutcome::Done { .. }));
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM standing_event"), 0);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), 0, 2, e2)], "folded: two pending changes");
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM memory"), 1, "the retired row waits for its grace");
    // one millisecond short of the deadline the row stays, and a small step back of the clock (it uses the high water) changes nothing
    walk(&r.core.conn(), deadline - 1);
    r.prune(deadline - 1);
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM memory"), 1, "one millisecond short");
    policy::clock(&r.core.conn(), deadline - 1 - H).unwrap();
    r.prune(deadline - 1 - H);
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM memory"), 1, "a backward step does not delete early");
    // exactly at the deadline it is deleted, and the pending count stays though no memory row is left
    walk(&r.core.conn(), deadline);
    assert!(matches!(r.prune(deadline), policy::PruneOutcome::Done { .. }));
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM memory"), 0, "deleted at the exact standing grace");
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), 0, 2, e2)], "the pending count survives the last row");
    // a backward step, a second prune and a restart: no change
    policy::clock(&r.core.conn(), deadline - H).unwrap();
    r.prune(deadline - H);
    r.prune(deadline + H);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), 0, 2, e2)]);
    r.restart();
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), 0, 2, e2)], "and after a restart");
    // the next start says so (the output is lost once), then the acknowledgement clears it and a prune cleans the mark
    let lost = r.start(Host::Codex, "s1", deadline + 2 * H);
    assert!(lost.notice.as_deref().unwrap_or_default().contains("2 changes were made"), "{lost:?}");
    let shown = r.start(Host::Codex, "s2", deadline + 3 * H);
    assert!(shown.notice.as_deref().unwrap_or_default().contains("2 changes were made"), "still pending after an unacknowledged start");
    r.ack(Host::Codex, "s2", &receipts_of(&shown), deadline + 4 * H);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), e2, 0, e2)], "acknowledged: cleared, the mark at the count");
    r.prune(deadline + 5 * H);
    assert!(r.marks(Host::Codex, "standing").is_empty(), "an acknowledged empty project is cleaned");
    assert!(r.start(Host::Codex, "s3", deadline + 6 * H).notice.is_none());
}


// ---- P5: the standing notice names kinds and titles ----

impl Rig {
    /// A standing event of `kind` for the row `id`.
    fn event_of(&self, project: &str, id: i64, kind: &str, at_ms: i64) -> i64 {
        let c = self.core.conn();
        let seq = policy::next_seq(&c).unwrap();
        c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, ?2, ?3, ?4, ?5)", params![seq, project, id, kind, at_ms]).unwrap();
        seq
    }
}

#[test]
fn the_standing_notice_names_each_kind_with_three_titles_and_exact_counts() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let ids: Vec<i64> = ["Rule A", "Rule B", "Rule C", "Rule D", "Rule E"].iter().enumerate().map(|(i, t)| r.decision(&p, &format!("t{i}"), t, W0 + 300 * D)).collect();
    for id in &ids {
        r.event_of(&p, *id, "added", W0);
    }
    let long = r.decision(&p, "long", &format!("Retired {}\n\"quoted\" title that is much longer than forty characters", "x".repeat(10)), W0 + 300 * D);
    r.event_of(&p, long, "retired", W0);
    // a purged row and a forgotten one carry no title: the first is "(deleted)", the second never shows its text
    let gone = r.decision(&p, "gone", "Secret title", W0 + 300 * D);
    r.core.conn().execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=?1, state_changed_ms=0 WHERE id=?1", [gone]).unwrap();
    r.event_of(&p, gone, "changed", W0);
    r.event_of(&p, 987_654, "changed", W0);
    let a = r.start(Host::Codex, "s1", W0 + H);
    let text = a.notice.clone().unwrap();
    assert!(text.contains("8 changes were made to this project's standing decisions"), "{text}");
    assert!(text.contains("added \"Rule A\", \"Rule B\", \"Rule C\" and 2 more"), "{text}");
    assert!(text.contains("retired \"Retired xxxxxxxxxx \"quoted\" title that …\""), "one line, cut to 40: {text}");
    assert!(text.contains("changed #") && text.contains("(deleted)") && text.contains("#987654 (deleted)"), "{text}");
    assert!(!text.contains("Secret title") && !text.contains("Rule D"), "{text}");
    assert!(!text.contains('\n'), "{text}");
    // acknowledged exactly: the mark is the greatest event counted
    let last = count(&r.core.conn(), "SELECT max(seq) FROM standing_event");
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0 + H);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), last, 0, 0)]);
    assert!(r.start(Host::Codex, "s2", W0 + 2 * H).notice.is_none());
}

#[test]
fn folded_counts_follow_the_titles_as_earlier_changes_and_a_count_only_notice_names_none() {
    let mut r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let id = r.decision(&p, "t", "Kept rule", W0 + 300 * D);
    // two old events fold into the host's count on prune; a young one keeps its title
    r.event_of(&p, id, "added", W0 - 40 * D);
    r.event_of(&p, id, "changed", W0 - 40 * D);
    assert!(matches!(r.prune(W0), policy::PruneOutcome::Done { .. }));
    let only = r.start(Host::Codex, "s1", W0 + H).notice.unwrap();
    assert!(only.contains("2 changes were made to this project's standing decisions since your last session here."), "count only, no titles: {only}");
    assert!(!only.contains("Kept rule"), "{only}");
    r.event_of(&p, id, "retired", W0 + 2 * H);
    r.restart();
    let both = r.start(Host::Codex, "s2", W0 + 3 * H).notice.unwrap();
    assert!(both.contains("3 changes were made") && both.contains("retired \"Kept rule\"") && both.contains("and 2 earlier changes"), "{both}");
}


// ---- P5: the notice counts events, not rows ----

fn standing_text(a: &HookResponse) -> String {
    a.notice.clone().unwrap_or_default()
}

#[test]
fn the_standing_notice_reconciles_with_exact_event_counts_for_repeated_same_kind_events_on_one_row() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let a = r.decision(&p, "a", "Rule A", W0 + 300 * D);
    let b = r.decision(&p, "b", "Rule B", W0 + 300 * D);
    // four 'added' events, three of them on one row, in this order: A B A A
    for id in [a, b, a, a] {
        r.event_of(&p, id, "added", W0);
    }
    let first = standing_text(&r.start(Host::Codex, "s1", W0 + H));
    assert!(first.contains("4 changes were made to this project's standing decisions"), "{first}");
    // the first three events, one entry per row in the order of its first event, with how many events it holds in that window
    assert!(first.contains("added \"Rule A\" (2 times), \"Rule B\" and 1 more"), "events, not rows, are counted and left out: {first}");
}

#[test]
fn flags_of_one_row_count_per_event_and_a_cleared_drift_never_says_the_row_is_clear() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let a = r.decision(&p, "a", "Rule A", W0 + 300 * D);
    // age, drift and conflict each flagged the row once; the drift was cleared, set again and cleared again
    for kind in ["flagged", "flagged", "flagged", "unflagged", "flagged", "unflagged"] {
        r.event_of(&p, a, kind, W0);
    }
    let text = standing_text(&r.start(Host::Codex, "s1", W0 + H));
    assert!(text.contains("6 changes were made"), "{text}");
    assert!(text.contains("flagged to re-verify \"Rule A\" (3 times)"), "{text}");
    assert!(text.contains("drift flag cleared \"Rule A\" (2 times)"), "{text}");
    assert!(!text.contains("no longer flagged") && !text.contains("unflagged"), "a cleared drift flag says nothing about age or conflict: {text}");
}

#[test]
fn held_and_recent_events_add_up_and_an_unknown_kind_is_counted_not_hidden() {
    let mut r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let a = r.decision(&p, "a", "Rule A", W0 + 300 * D);
    r.event_of(&p, a, "added", W0 - 40 * D);
    r.event_of(&p, a, "changed", W0 - 40 * D);
    assert!(matches!(r.prune(W0), policy::PruneOutcome::Done { .. }));
    r.event_of(&p, a, "flagged", W0 + H);
    r.event_of(&p, a, "flagged", W0 + H);
    r.event_of(&p, a, "unflagged", W0 + H);
    r.event_of(&p, a, "from_a_later_version", W0 + H);
    r.restart();
    let text = standing_text(&r.start(Host::Codex, "s1", W0 + 2 * H));
    assert!(text.contains("6 changes were made"), "2 held and 4 recent: {text}");
    assert!(text.contains("flagged to re-verify \"Rule A\" (2 times)") && text.contains("drift flag cleared \"Rule A\""), "{text}");
    assert!(text.contains("1 other change") && text.contains("and 2 earlier changes"), "every counted event is told: {text}");
}

#[test]
fn the_titles_of_a_notice_are_one_bounded_ordered_read_with_no_grouping_of_the_project() {
    let r = Rig::new();
    let c = r.core.conn();
    let plan = |sql: &str, args: &[&dyn ToSql]| -> String {
        c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap().query_map(args, |row| row.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(" | ")
    };
    let counts = plan(notice::STANDING_COUNTS_SQL, &[&"p", &0]);
    assert!(counts.contains("standing_notice"), "the project's events above the mark by their index: {counts}");
    let titles = plan(notice::STANDING_TITLES_SQL, &[&"p", &0, &"added", &3]);
    assert!(titles.contains("standing_notice"), "{titles}");
    assert!(!titles.contains("TEMP B-TREE"), "no sort and no grouping to take three titles: {titles}");
}


// ---- P5: interactions of the standing notice with folding, the clock and the answer in flight ----

#[test]
fn a_prune_between_an_answer_and_its_ack_folds_old_events_and_the_ack_still_settles_exactly() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let id = r.decision(&p, "t", "Rule", W0 + 300 * D);
    r.event_of(&p, id, "added", W0 - 40 * D);
    let e2 = r.event_of(&p, id, "changed", W0 - 40 * D);
    let e3 = r.event_of(&p, id, "retired", W0 - D);
    let a = r.start(Host::Codex, "s1", W0);
    assert!(standing_text(&a).contains("3 changes were made"), "{a:?}");
    // the answer is out, its ack not yet in: the old events fold into the count above the mark
    assert!(matches!(r.prune(W0), policy::PruneOutcome::Done { .. }));
    assert_eq!(r.marks(Host::Codex, "standing").iter().map(|m| (m.1, m.2)).collect::<Vec<_>>(), [(0, 2)]);
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0 + H);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), e3, 0, e2)], "settled at the greatest event the answer counted, nothing held (the fold bound stays)");
    assert!(r.start(Host::Codex, "s2", W0 + 2 * H).notice.is_none());
    // a later event is one change, with no stale earlier count
    r.event_of(&p, id, "restored", W0 + 3 * H);
    let next = standing_text(&r.start(Host::Codex, "s3", W0 + 4 * H));
    assert!(next.contains("1 change was made") && !next.contains("earlier"), "{next}");
}

#[test]
fn a_backward_clock_neither_repeats_nor_folds_nor_hides_a_standing_notice() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    r.start(Host::Claude, "c0", W0);
    let p = r.project(Host::Codex, "s0");
    let id = r.decision(&p, "t", "Rule", W0 + 300 * D);
    // the event is dated later than the clock of the next starts: sequence numbers, not times, decide what is new
    let e = r.event_of(&p, id, "added", W0 + 10 * D);
    let a = r.start(Host::Codex, "s1", W0);
    assert!(standing_text(&a).contains("1 change was made") && standing_text(&a).contains("added \"Rule\""), "{a:?}");
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), e, 0, 0)]);
    // a prune with the clock days behind the event, and one far behind, folds and deletes nothing
    for w in [W0 - 2 * H, W0 - 3 * D] {
        let _ = r.prune(w);
    }
    assert_eq!(count(&r.core.conn(), "SELECT count(*) FROM standing_event"), 1);
    assert!(r.start(Host::Codex, "s2", W0 - H).notice.is_none(), "acknowledged once, however the clock turns");
    // another host has its own mark and still sees it
    assert!(standing_text(&r.start(Host::Claude, "c1", W0 - H)).contains("1 change was made"));
}

#[test]
fn a_new_event_folded_before_an_old_ack_stays_owed_and_is_counted_once() {
    let r = Rig::new();
    r.start(Host::Codex, "s0", W0);
    let p = r.project(Host::Codex, "s0");
    let id = r.decision(&p, "t", "Rule", W0 + 300 * D);
    let e1 = r.event_of(&p, id, "added", W0 - D);
    let e2 = r.event_of(&p, id, "changed", W0 - D);
    let a = r.start(Host::Codex, "s1", W0);
    assert!(standing_text(&a).contains("2 changes were made"), "{a:?}");
    // an event the answer did not count arrives already old enough to fold, and a prune folds it before the old answer is acknowledged
    let e3 = r.event_of(&p, id, "retired", W0 - 40 * D);
    assert!(matches!(r.prune(W0 + H), policy::PruneOutcome::Done { .. }));
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), 0, 1, e3)], "e3 above the mark folds into the count; the answer's own events stay");
    r.ack(Host::Codex, "s1", &receipts_of(&a), W0 + 2 * H);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), e2, 1, e3)], "the ack reaches e2, below the fold bound: the folded change is still owed ({e1})");
    // owed once, as a count: the next start names it as one change with no title, and its ack clears it
    let next = r.start(Host::Codex, "s2", W0 + 3 * H);
    let text = standing_text(&next);
    assert!(text.contains("1 change was made") && !text.contains("Rule") && !text.contains("2 changes"), "{text}");
    r.ack(Host::Codex, "s2", &receipts_of(&next), W0 + 4 * H);
    assert_eq!(r.marks(Host::Codex, "standing"), [(p.clone(), e3, 0, e3)]);
    assert!(r.start(Host::Codex, "s3", W0 + 5 * H).notice.is_none());
}

#[test]
fn a_standing_notice_whose_hook_wrote_nothing_waits_with_its_receipt_and_the_written_one_is_acked() {
    use common::harness::{Env, hreq};
    use common::m2c::{membaton, run};
    let env = Env::start();
    let t = TempDir::new("ntc-standing-hook");
    let repo = t.path().join("repo");
    new_repo(&repo);
    let home = env.dir.path();
    env.hook_ok("session-start", &hreq("codex", "session-start", "A", &repo));
    let project: String = env.db().query_row("SELECT project_id FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap();
    {
        let c = env.db();
        let id = insert_decision(&c, &project, policy::next_seq(&c).unwrap(), "x", "Standing hook rule", "b", 253_402_300_799_999);
        let seq = policy::next_seq(&c).unwrap();
        c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, ?2, ?3, 'added', ?4)", params![seq, project, id, policy::wall_ms()]).unwrap();
    }
    let hook = |sid: &str| -> String {
        let mut c = membaton(home);
        c.args(["hook", "codex", "session-start"]);
        let input = serde_json::json!({"session_id": sid, "cwd": repo.to_string_lossy(), "source": "startup"}).to_string();
        let o = run(c, input.as_bytes(), std::time::Duration::from_secs(30));
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        o.stdout
    };
    let counts = || (count(&env.db(), "SELECT count(*) FROM notice_issued"), count(&env.db(), "SELECT count(*) FROM notice_seen WHERE kind='standing' AND mark > 0"));
    std::fs::write(home.join("test-drop"), "1").unwrap();
    assert_eq!(hook("B"), "", "dropped: nothing was written");
    assert_eq!(counts(), (1, 0), "the receipt waits, no mark moved");
    let shown = hook("C");
    let v: Value = serde_json::from_str(&shown).unwrap();
    assert!(v["systemMessage"].as_str().unwrap().contains("added \"Standing hook rule\""), "{shown}");
    assert!(v["hookSpecificOutput"]["additionalContext"].as_str().is_none_or(|c| !c.contains("Standing hook rule changed") && !c.contains("standing decisions since")), "no model-context notice: {shown}");
    assert_eq!(counts(), (1, 1), "the written output was acked, the dropped answer's receipt is still there");
    let again = hook("D");
    assert!(serde_json::from_str::<Value>(&again).map_or(true, |v| v.get("systemMessage").is_none()), "seen: {again}");
    assert_eq!(counts(), (1, 1));
}

/// A loopback relay between a real hook process and the real daemon. It forwards everything, and fails the ack request as a test asks:
/// `DROP_REQUEST` closes the connection before the daemon has seen the request, `DROP_ANSWER` delivers it and closes without the answer.
struct AckFault {
    port: u16,
    mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
    sent: std::sync::Arc<AtomicU64>,
    delivered: std::sync::Arc<AtomicU64>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

const PASS: u8 = 0;
const DROP_REQUEST: u8 = 1;
const DROP_ANSWER: u8 = 2;

impl AckFault {
    fn start(daemon: u16) -> AckFault {
        use std::sync::atomic::{AtomicBool, AtomicU8};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (mode, sent, delivered, stop) = (Arc::new(AtomicU8::new(PASS)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (m, s, d, st) = (mode.clone(), sent.clone(), delivered.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            while !st.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((c, _)) => {
                        let (m, s, d) = (m.clone(), s.clone(), d.clone());
                        handlers.push(std::thread::spawn(move || {
                            let _ = relay(c, daemon, &m, &s, &d);
                        }));
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
            for h in handlers {
                let _ = h.join();
            }
        });
        AckFault { port, mode, sent, delivered, stop, thread: Some(thread) }
    }

    fn mode(&self, m: u8) {
        self.mode.store(m, Ordering::SeqCst);
    }

    /// (ack requests the hook sent, ack requests the daemon received)
    fn acks(&self) -> (u64, u64) {
        (self.sent.load(Ordering::SeqCst), self.delivered.load(Ordering::SeqCst))
    }
}

impl Drop for AckFault {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One connection: each request is read whole, and forwarded to the daemon, whose answer is written back as it came.
fn relay(c: std::net::TcpStream, daemon: u16, mode: &std::sync::atomic::AtomicU8, sent: &AtomicU64, delivered: &AtomicU64) -> std::io::Result<()> {
    use std::io::{BufRead, Read, Write};
    let limit = std::time::Duration::from_secs(3);
    c.set_nonblocking(false)?;
    c.set_read_timeout(Some(limit))?;
    c.set_write_timeout(Some(limit))?;
    let mut reader = std::io::BufReader::new(c.try_clone()?);
    let mut out = c;
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line)? == 0 {
            return Ok(());
        }
        let (mut headers, mut len) = (Vec::new(), 0usize);
        loop {
            let mut l = String::new();
            reader.read_line(&mut l)?;
            let l = l.trim_end().to_string();
            if l.is_empty() {
                break;
            }
            let (n, v) = l.split_once(':').unwrap();
            if n.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap();
            } else if !n.eq_ignore_ascii_case("host") {
                headers.push((n.trim().to_string(), v.trim().to_string()));
            }
        }
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body)?;
        let mut parts = request_line.split(' ');
        let (method, path) = (parts.next().unwrap().to_string(), parts.next().unwrap().to_string());
        let ack = method == "POST" && path == "/hook/ack";
        if ack {
            sent.fetch_add(1, Ordering::SeqCst);
            if mode.load(Ordering::SeqCst) == DROP_REQUEST {
                return Ok(());
            }
        }
        let until = std::time::Instant::now() + limit;
        let s = membaton::client::connect(daemon, until)?;
        let h: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        let r = membaton::client::exchange(&s, daemon, &method, &path, &h, &body, until)?;
        if ack {
            delivered.fetch_add(1, Ordering::SeqCst);
            if mode.load(Ordering::SeqCst) == DROP_ANSWER {
                return Ok(());
            }
        }
        let mut head = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\n", r.status, r.body.len());
        if let Some(t) = r.header("content-type") {
            head += &format!("Content-Type: {t}\r\n");
        }
        out.write_all(format!("{head}\r\n").as_bytes())?;
        out.write_all(&r.body)?;
    }
}

/// A real hook process through `fault`, a standing notice waiting for the second session, and what the daemon holds for it.
struct AckRig {
    env: common::harness::Env,
    _t: TempDir,
    repo: PathBuf,
    project: String,
    fault: AckFault,
}

impl AckRig {
    fn new() -> AckRig {
        use common::harness::{Env, hreq};
        let env = Env::start();
        let t = TempDir::new("ntc-ack");
        let repo = t.path().join("repo");
        new_repo(&repo);
        env.hook_ok("session-start", &hreq("codex", "session-start", "A", &repo));
        let project: String = env.db().query_row("SELECT project_id FROM session WHERE session_id='A'", [], |r| r.get(0)).unwrap();
        {
            let c = env.db();
            let id = insert_decision(&c, &project, policy::next_seq(&c).unwrap(), "x", "Standing ack rule", "b", 253_402_300_799_999);
            let seq = policy::next_seq(&c).unwrap();
            c.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (?1, ?2, ?3, 'added', ?4)", params![seq, project, id, policy::wall_ms()]).unwrap();
        }
        // from here the hook finds the daemon through the relay: the daemon keeps its own port, the settings the hook reads name the relay's
        let fault = AckFault::start(env.port);
        std::fs::write(env.dir.path().join("settings.json"), serde_json::json!({"daemon": {"port": fault.port}}).to_string()).unwrap();
        AckRig { env, _t: t, repo, project, fault }
    }

    /// A session start by a real hook process; its standard output and how long it ran.
    fn hook(&self, sid: &str) -> (String, std::time::Duration) {
        use common::m2c::{membaton, run};
        let mut c = membaton(self.env.dir.path());
        c.args(["hook", "codex", "session-start"]);
        let input = serde_json::json!({"session_id": sid, "cwd": self.repo.to_string_lossy(), "source": "startup"}).to_string();
        let o = run(c, input.as_bytes(), std::time::Duration::from_secs(30));
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        (o.stdout, o.elapsed)
    }

    fn shows(&self, out: &str) -> bool {
        serde_json::from_str::<Value>(out).is_ok_and(|v| v["systemMessage"].as_str().is_some_and(|m| m.contains("added \"Standing ack rule\"")))
    }

    /// (receipts issued, standing marks above 0)
    fn counts(&self) -> (i64, i64) {
        (count(&self.env.db(), "SELECT count(*) FROM notice_issued"), count(&self.env.db(), "SELECT count(*) FROM notice_seen WHERE kind='standing' AND mark > 0"))
    }

    fn mark(&self) -> (i64, i64, i64) {
        self.env.db().query_row("SELECT mark, held, held_upto FROM notice_seen WHERE kind='standing' AND scope_id = ?1", [&self.project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap_or((0, 0, 0))
    }

    fn log(&self) -> String {
        common::m2c::read_log(self.env.dir.path())
    }
}

#[test]
fn a_notice_written_by_a_hook_whose_ack_request_fails_stays_owed_through_later_starts_and_is_acked_exactly_once() {
    let r = AckRig::new();
    r.fault.mode(DROP_REQUEST);
    let (b, took) = r.hook("B");
    assert!(r.shows(&b), "the notice was written: {b}");
    assert!(took < std::time::Duration::from_secs(10), "bounded: {took:?}");
    assert_eq!(r.fault.acks(), (1, 0), "the hook did send the ack request and the daemon never received it");
    assert!(r.log().contains("ack failed:"), "the failure is logged: {}", r.log());
    assert_eq!((r.counts(), r.mark()), ((1, 0), (0, 0, 0)), "the receipt waits, no mark moved");
    // a later start shows it again, and its ack fails the same way
    let (c, _) = r.hook("C");
    assert!(r.shows(&c), "shown again: {c}");
    assert_eq!((r.fault.acks(), r.counts(), r.mark()), ((2, 0), (2, 0), (0, 0, 0)), "still owed");
    // the request reaches the daemon at the next start: acknowledged once, the mark is the event
    r.fault.mode(PASS);
    let event: i64 = r.env.db().query_row("SELECT seq FROM standing_event", [], |x| x.get(0)).unwrap();
    let (d, _) = r.hook("D");
    assert!(r.shows(&d), "shown a third time: {d}");
    assert_eq!((r.fault.acks(), r.counts(), r.mark()), ((3, 1), (2, 1), (event, 0, 0)), "exactly one ack settled it");
    // settled: nothing is shown and no ack is sent
    let (e, _) = r.hook("E");
    assert!(!r.shows(&e), "{e}");
    assert_eq!((r.fault.acks(), r.counts(), r.mark()), ((3, 1), (2, 1), (event, 0, 0)));
}

#[test]
fn an_ack_the_daemon_applied_but_whose_answer_was_lost_is_settled_and_not_shown_again() {
    let r = AckRig::new();
    r.fault.mode(DROP_ANSWER);
    let (b, took) = r.hook("B");
    assert!(r.shows(&b), "{b}");
    assert!(took < std::time::Duration::from_secs(10), "bounded: {took:?}");
    assert_eq!(r.fault.acks(), (1, 1), "the daemon received the request and its answer never reached the hook");
    assert!(r.log().contains("ack failed:"), "the hook saw a failure: {}", r.log());
    let event: i64 = r.env.db().query_row("SELECT seq FROM standing_event", [], |x| x.get(0)).unwrap();
    assert_eq!(r.mark(), (event, 0, 0), "applied at the daemon all the same");
    let (c, _) = r.hook("C");
    assert!(!r.shows(&c), "{c}");
}

#[test]
fn a_closed_output_pipe_leaves_the_notice_owed_until_a_successful_write() {
    let r = AckRig::new();
    r.fault.mode(PASS);
    let mut cmd = common::m2c::membaton(r.env.dir.path());
    cmd.args(["hook", "codex", "session-start"]);
    let input = serde_json::json!({"session_id":"B", "cwd":r.repo.to_string_lossy(), "source":"startup"});
    common::m2c::closed_stdout(cmd, input.to_string().as_bytes());
    assert_eq!(r.fault.acks(), (0, 0), "a failed output must not acknowledge a notice");
    assert!(r.log().contains("cannot write standard output"));
    assert!(!r.log().contains("Standing ack rule"));
    assert_eq!(r.counts().0, 1, "one unacknowledged notice");
    assert_eq!(r.mark(), (0, 0, 0));
    let (out, _) = r.hook("C");
    assert!(r.shows(&out));
    assert_eq!(r.fault.acks(), (1, 1));
    assert!(!r.shows(&r.hook("D").0));
}

/// The daily identity of the notices is the wall clock's window like every other daily path, never the policy clock's high water:
/// a memory operation two minutes across midnight, then the PC clock adjusted back three minutes, is still inside the first window.
#[test]
fn the_daily_identity_follows_the_wall_clock_not_a_high_water_mark_across_midnight() {
    let _zone = membaton::localtime::set_test_zone(Zone::Unavailable);
    let r = Rig::new();
    let day = W0.div_euclid(policy::DAY);
    let midnight = (day + 1) * policy::DAY;
    r.start(Host::Codex, "s0", W0);
    let id = |r: &Rig| -> i64 { serde_json::from_str::<serde_json::Value>(&db::meta_get(&r.core.conn(), "day_window").unwrap().unwrap()).unwrap()["id"].as_i64().unwrap() };
    assert_eq!(id(&r), day);
    // the policy clock saw two minutes past midnight, the wall clock is back at three minutes before it
    assert_eq!(policy::clock(&r.core.conn(), midnight + 2 * 60_000).unwrap().now, midnight + 2 * 60_000);
    r.start(Host::Codex, "s1", midnight - 3 * 60_000);
    assert_eq!(id(&r), day, "the window did not advance on the high water");
    // the wall clock itself passing midnight does
    r.start(Host::Codex, "s2", midnight + 3 * 60_000);
    assert_eq!(id(&r), day + 1);
}


/// A finished summary of the worktree written now (at W0) for the work time `work`: the summarizer's path, so the row's expiry counts from its work.
fn late_summary(r: &Rig, project: &str, worktree: &str, goal: &str, work: i64) -> i64 {
    let mut c = r.core.conn();
    let g = common::gs("main", Some('a'));
    let eid = format!("sum-{goal}");
    let input = policy::CheckpointInput { event_id: Some(&eid), work_ms: Some(work), ..common::cp(goal, &[]) };
    let o = policy::Origin { project_id: project, worktree_id: worktree, host: "codex", session_id: Some("writer"), trust: policy::Trust::Agent, git: &g, daemon_token: None, language: None };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_summary_in(&tx, &o, &input, &Settings::default(), W0, &[], &[], None).unwrap();
    tx.commit().unwrap();
    common::written(out).0
}

fn doctor_handoffs(r: &Rig, now: i64) -> String {
    let mut rep = membaton::doctor::Report::default();
    membaton::doctor::handoffs(&r.core.conn(), now, &Settings::default(), &mut rep);
    rep.lines.join("\n")
}

/// 0020 spec 2: the handoff notice and its doctor line judge the newest live checkpoint of the worktree by work, not by write.
/// Twelve late summaries written after it, for older work, never take its place.
#[test]
fn work_order_the_handoff_notice_and_its_doctor_line_follow_the_newest_work_not_the_last_write() {
    let _zone = common::utc_labels();
    for newest_expires_soon in [true, false] {
        let r = Rig::new();
        r.start(Host::Codex, "s0", W0);
        let (p, wt) = (r.project(Host::Codex, "s0"), r.worktree(Host::Codex, "s0"));
        // a work time of 24 days ago expires in 6 days (inside the notice window, retention.checkpoint is 30 days); 5 days ago, in 25
        let newest = late_summary(&r, &p, &wt, "newest-work", W0 - if newest_expires_soon { 24 * D } else { 5 * D });
        let late: Vec<i64> = (1..=12).map(|i| late_summary(&r, &p, &wt, &format!("late-{i}"), W0 - 26 * D - i * H)).collect();
        assert!(late.iter().all(|id| *id > newest));
        let notice = r.start(Host::Codex, "s1", W0 + H).notice.unwrap_or_default();
        let doctor = doctor_handoffs(&r, W0 + H);
        if newest_expires_soon {
            assert!(notice.contains("newest-work") && !notice.contains("late-"), "{notice}");
            assert!(doctor.contains(&format!(" {newest} (")) && late.iter().all(|id| !doctor.contains(&format!(" {id} ("))), "{doctor}");
        } else {
            assert!(!notice.contains("late-") && !notice.contains("newest-work"), "hidden by the newer work: {notice}");
            assert!(doctor.is_empty(), "{doctor}");
        }
    }
}
