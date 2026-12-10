#![allow(dead_code)]
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A temporary directory removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("membaton-test-{}-{}-{}", std::process::id(), tag, N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Inserts an active decision (already sanitized and redacted text) with `seq` taken from the caller.
pub fn insert_decision(conn: &Connection, project: &str, seq: i64, topic: &str, title: &str, body: &str, expires_ms: i64) -> i64 {
    let (norm, fts) = membaton::search::index_row(title, body);
    conn.execute(
        "INSERT INTO memory(seq, project_id, kind, topic_key, title, body, norm_text, fts_text, trust, revision,
           chain_created_ms, host, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, ?2, 'decision', ?3, ?4, ?5, ?6, ?7, 'agent', 1, 0, 'claude', 0, 0, 0, ?8)",
        params![seq, project, topic, title, body, norm, fts, expires_ms],
    )
    .unwrap();
    conn.last_insert_rowid()
}

/// Turns a fresh database back into schema 4 by dropping what schema 5 added, for migration fixtures.
pub fn to_schema_4(conn: &Connection) {
    conn.execute_batch(
        "DROP INDEX memory_source_by_source; DROP INDEX memory_source_by_topic;
         ALTER TABLE memory DROP COLUMN retired_ms; ALTER TABLE session DROP COLUMN recv_rowid;
         UPDATE meta SET v='4' WHERE k='schema_version';",
    )
    .unwrap();
}

pub mod harness;
pub mod m2c;

// ---- part 2 helpers ----

use membaton::policy::{self, CheckpointInput, DecisionInput, ForgetOutcome, Origin, Outcome, Row, Target, Trust};
use membaton::scope::GitState;
use membaton::settings::Settings;

pub const T0: i64 = 1_800_000_000_000;
pub const H: i64 = policy::HOUR;
pub const D: i64 = policy::DAY;

/// A database in a temporary directory; the connection closes before the directory is removed.
pub struct Db {
    pub conn: Connection,
    _dir: TempDir,
}

pub fn db() -> Db {
    let dir = TempDir::new("pol");
    let conn = membaton::db::open(&dir.path().join("m.db")).unwrap();
    policy::clock(&conn, T0).unwrap();
    Db { conn, _dir: dir }
}

/// Moves the wall clock from the current high water to `to` in 12-hour steps, so no jump occurs.
pub fn walk(conn: &Connection, to: i64) {
    let mut t: i64 = membaton::db::meta_get(conn, "high_water_ms").unwrap().map_or(to, |v| v.parse().unwrap());
    while t < to {
        t = (t + 12 * H).min(to);
        policy::clock(conn, t).unwrap();
    }
}

pub fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

pub fn gs(branch: &str, c: Option<char>) -> GitState {
    GitState::new(branch, c.map(sha))
}

pub fn origin<'a>(trust: Trust, session: &'a str, git: &'a GitState) -> Origin<'a> {
    let host = if trust == Trust::User { "cli" } else { "codex" };
    Origin { project_id: "p", worktree_id: "w", host, session_id: Some(session), trust, git, daemon_token: None }
}

pub fn dec<'a>(topic: &'a str, title: &'a str) -> DecisionInput<'a> {
    DecisionInput { topic_key: topic, title, body: "body", evidence: None, expected_revision: None, event_id: None }
}

pub fn cp<'a>(goal: &'a str, sources: &'a [i64]) -> CheckpointInput<'a> {
    CheckpointInput { goal, changed: &[], why: "", verified: &[], open: &[], next: &[], source_ids: sources, event_id: None }
}

/// A one-step forget as before 0012: a plan (0012 spec 5) is confirmed at once with its token.
pub fn forget_confirmed(conn: &mut Connection, project: &str, t: Target, trust: Trust, s: &Settings, w: i64) -> rusqlite::Result<ForgetOutcome> {
    match policy::forget(conn, project, t, trust, None, s, w)? {
        ForgetOutcome::Plan { token, .. } => policy::forget(conn, project, t, trust, Some(&token), s, w),
        o => Ok(o),
    }
}

/// (id, revision) of a successful write.
pub fn written(o: Outcome) -> (i64, i64) {
    match o {
        Outcome::Written { id, revision, .. } => (id, revision),
        other => panic!("expected a write, got {other:?}"),
    }
}

pub fn row(conn: &Connection, id: i64) -> Row {
    policy::row_any(conn, "p", id).unwrap().unwrap_or_else(|| panic!("row {id} missing"))
}

pub fn exists(conn: &Connection, id: i64) -> bool {
    policy::row_any(conn, "p", id).unwrap().is_some()
}

/// Whether the row is visible through the recall path at wall clock `w`.
pub fn visible(conn: &Connection, id: i64, w: i64) -> bool {
    policy::get(conn, "p", id, w).unwrap().is_some()
}

/// git for test fixtures: fixed identity, no hooks, no signing.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=MemBaton Test", "-c", "user.email=test@example.invalid", "-c", "init.defaultBranch=main"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath=NUL", "-c", "core.autocrlf=false", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A repository with one commit on `main`.
pub fn new_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    commit(dir, "first");
}

pub fn commit(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), name).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", name]);
}
