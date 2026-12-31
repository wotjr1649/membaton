#![allow(dead_code)]
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A temporary directory removed on drop.
pub struct TempDir(PathBuf);

/// The pid and creation time of this process, which name every folder it creates: a pid is reused once its process ends, a creation
/// time with it is not, so no later process can produce one of these names and a sweep can tell by the name alone whose folder it is.
fn me() -> (u32, i64) {
    static ME: std::sync::OnceLock<(u32, i64)> = std::sync::OnceLock::new();
    *ME.get_or_init(|| {
        let pid = std::process::id();
        (pid, membaton::proc::creation_time(i64::from(pid)).expect("the creation time of this process"))
    })
}

/// A new, empty folder `membaton-test-<pid>-<ctime>-<tag>-<n>` under `root`; a name that exists is skipped, never reused or removed.
pub fn create_dir_in(root: &Path, tag: &str, counter: &AtomicU32) -> PathBuf {
    let (pid, ctime) = me();
    loop {
        let p = root.join(format!("membaton-test-{pid}-{ctime}-{tag}-{}", counter.fetch_add(1, Ordering::SeqCst)));
        match std::fs::create_dir(&p) {
            Ok(()) => return p,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{}: {e}", p.display()),
        }
    }
}

impl TempDir {
    /// A new, empty folder named for this process (see `create_dir_in`); the first call also sweeps the folders of ended processes.
    pub fn new(tag: &str) -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        // Windows may supply TEMP as an 8.3 alias. Evidence fixtures need the same name as the open handle.
        let root = dunce::canonicalize(std::env::temp_dir()).expect("resolve the test temporary directory");
        sweep_once(&root);
        TempDir(create_dir_in(&root, tag, &N))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(e) = remove_dir(&self.0) {
            eprintln!("test folder not removed: {e}");
        }
    }
}

/// Removes `dir`: read-only attributes are cleared and a removal that fails (a file still held by another process, a scanner) is
/// tried again with growing pauses, up to about 1.3 s; the last error is returned, never a panic. A folder already gone is removed.
pub fn remove_dir(dir: &Path) -> Result<(), String> {
    remove_dir_tries(dir, 8)
}

pub fn remove_dir_tries(dir: &Path, tries: u32) -> Result<(), String> {
    for k in 0..tries {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) if k + 1 == tries => return Err(format!("{}: {e}", dir.display())),
            Err(_) => {}
        }
        clear_read_only(dir);
        std::thread::sleep(std::time::Duration::from_millis(10 << k));
    }
    Ok(())
}

// Windows only: clears the read-only attribute, which is all it means there.
#[allow(clippy::permissions_set_readonly_false)]
fn clear_read_only(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let (Ok(t), Ok(m)) = (e.file_type(), e.metadata()) else { continue };
        if m.permissions().readonly() {
            let mut p = m.permissions();
            p.set_readonly(false);
            let _ = std::fs::set_permissions(e.path(), p);
        }
        if t.is_dir() && !t.is_symlink() {
            clear_read_only(&e.path());
        }
    }
}

/// The owner (pid, creation time) a folder name states: exactly `membaton-test-<pid>-<ctime>-<tag>-<n>` in the notation `create_dir_in`
/// writes, with a creation time of the size of a FILETIME of this century (17 or more digits) and a tag. Every other name, the old ones with no
/// creation time included, is not ours to judge.
fn owner_of(name: &str) -> Option<(i64, i64)> {
    let rest = name.strip_prefix("membaton-test-")?;
    let (pid, rest) = rest.split_once('-')?;
    let (ctime, rest) = rest.split_once('-')?;
    let (tag, n) = rest.rsplit_once('-')?;
    // exactly what the creator writes: a nonzero u32 and a u32 counter, a positive i64, none with a sign or a leading zero
    fn canonical<T: std::str::FromStr + std::fmt::Display>(s: &str) -> Option<T> {
        s.parse::<T>().ok().filter(|v| v.to_string() == s)
    }
    let pid: u32 = canonical(pid).filter(|p| *p != 0)?;
    let ctime: i64 = canonical(ctime).filter(|c| *c > 0 && ctime.len() >= 17)?;
    canonical::<u32>(n)?;
    if tag.is_empty() {
        return None;
    }
    Some((i64::from(pid), ctime))
}

/// Removes the folders under `root` named for a process that is confirmed ended (`proc::has_ended`: no such pid, exited, or another
/// creation time; access denied keeps the folder), never this process's own; returns how many. Two sweepers racing on one dead folder
/// are harmless: a folder already gone counts as removed by the other.
pub fn sweep(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    let mut removed = 0;
    for e in entries.flatten() {
        let Some((pid, ctime)) = e.file_name().to_str().and_then(owner_of) else { continue };
        if pid == i64::from(me().0) || !e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) || !membaton::proc::has_ended(pid, ctime) {
            continue;
        }
        if remove_dir(&e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn sweep_once(root: &Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        sweep(root);
    });
}

/// The libtest name of a test of this binary, for a child process that runs itself by name: `module_path!()` of the call site gives
/// the module (the first segment is the crate), so the same call works in a merged binary and in one with the test at its root.
pub fn libtest_name(module_path: &str, test: &str) -> String {
    module_path.split_once("::").map_or_else(|| test.to_string(), |(_, m)| format!("{m}::{test}"))
}

/// The request digest of a synthetic turn identity (0022): what the hook process sends for the host's `prompt_id` or `turn_id`.
pub fn turn_rid(host: membaton::scope::Host, id: &str) -> Option<String> {
    let v = if host == membaton::scope::Host::Claude { serde_json::json!({"prompt_id": id}) } else { serde_json::json!({"turn_id": id}) };
    membaton::hookcli::request_digest(host, &v)
}

/// The prompt and answer a hook process would have sent for the turns written to a synthetic transcript (0022): what the old tests put in the
/// transcript is what the digest rows hold. The typed text of the user records since the last Stop becomes the prompt, that of the assistant
/// records the answer; other records say nothing. State per session: where the last turn ended and the identity counter.
#[derive(Default)]
pub struct Bridge {
    state: std::sync::Mutex<std::collections::HashMap<(String, String), (u64, u64)>>,
}

fn texts_of(content: &serde_json::Value) -> Vec<String> {
    // text the host injected (a system reminder) is not what the user typed: the hook never carries it
    let typed = |s: &str| !s.trim_start().starts_with("<system-reminder>");
    match content {
        serde_json::Value::String(s) => vec![s.clone()].into_iter().filter(|s| typed(s)).collect(),
        serde_json::Value::Array(a) => a.iter().filter_map(|b| b.get("text").and_then(|t| t.as_str()).filter(|s| typed(s)).map(String::from)).collect(),
        _ => vec![],
    }
}

/// (user text, assistant text, end of the last complete line) of the records from `from`.
pub fn typed_since(tp: &Path, from: u64) -> (String, String, u64) {
    let bytes = std::fs::read(tp).unwrap_or_default();
    let end = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i as u64 + 1);
    // a file shorter than the saved start was replaced: its records begin again
    let from = if from > bytes.len() as u64 { 0 } else { from };
    if from >= end {
        return (String::new(), String::new(), end.max(from));
    }
    let (mut user, mut asst) = (Vec::new(), Vec::new());
    for line in bytes[from as usize..end as usize].split(|&b| b == b'\n') {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else { continue };
        match v["type"].as_str() {
            Some("user") => user.extend(texts_of(&v["message"]["content"])),
            Some("assistant") => asst.extend(texts_of(&v["message"]["content"])),
            Some("event_msg") => match v["payload"]["item"]["type"].as_str() {
                Some("UserMessage") => user.extend(texts_of(&v["payload"]["item"]["content"])),
                Some("AgentMessage") => asst.extend(texts_of(&v["payload"]["item"]["content"])),
                _ => {}
            },
            _ => {}
        }
    }
    (user.join("\n"), asst.join("\n"), end)
}

impl Bridge {
    /// The turns of this session begin at `at`: what lies before it is history the session did not write.
    pub fn start_at(&self, host: membaton::scope::Host, session_id: &str, at: u64) {
        self.state.lock().unwrap().entry((host.as_str().to_string(), session_id.to_string())).or_default().0 = at;
    }

    /// Gives a prompt or Stop request the identity, text and answer of the turn its transcript holds. A request that carries its own is left as it is.
    /// `floor`: the session's saved position, before which the transcript is history the session did not write (a copy or a fork).
    pub fn fill(&self, host: membaton::scope::Host, r: &mut membaton::hook::HookRequest, floor: u64) {
        if r.rid.is_some() || !matches!(r.event.as_str(), "prompt" | "stop") {
            return;
        }
        let key = (r.host.clone(), r.session_id.clone());
        let tp = r.transcript_path.as_deref().map(Path::new);
        let mut st = self.state.lock().unwrap();
        let (from, n) = st.get(&key).copied().unwrap_or((0, 0));
        let from = from.max(floor);
        let (user, asst, end) = tp.map_or((String::new(), String::new(), from), |p| typed_since(p, from));
        if r.event == "prompt" {
            r.rid = turn_rid(host, &format!("bridge-{}-{}", r.session_id, n + 1));
            r.prompt = Some(if user.is_empty() { "work".to_string() } else { user }.into());
            st.insert(key, (from, n + 1));
        } else {
            r.rid = turn_rid(host, &format!("bridge-{}-{}", r.session_id, n));
            r.answer = Some(if asst.is_empty() { "done".to_string() } else { asst }.into());
            st.insert(key, (end, n));
        }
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

/// An unverified item of `kind` without a topic, written straight into the table with the next `seq` by codex session "writer".
pub fn insert_item(conn: &Connection, project: &str, kind: &str, title: &str, expires_ms: i64) -> i64 {
    let (norm, fts) = membaton::search::index_row(title, "body");
    conn.execute(
        "INSERT INTO memory(seq, project_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id, occurred_ms, verified_ms, created_ms, expires_ms)
         VALUES (?1, ?2, ?3, ?4, 'body', ?5, ?6, 'agent', 1, 0, 'codex', 'writer', 0, 0, 0, ?7)",
        params![policy::next_seq(conn).unwrap(), project, kind, title, norm, fts, expires_ms],
    )
    .unwrap();
    conn.last_insert_rowid()
}

pub const TITLES_HEADING: &str = "Facts and lessons (memory_get opens one by id):";
pub const TITLES_REST: &str = " more facts, lessons and references (memory_recall searches them)";

/// The list of titles in a start block (0059): its lines, and the number of its last line (0 without one). None without a list.
pub fn title_list(text: &str) -> Option<(Vec<String>, usize)> {
    let mut rest = text.lines().skip_while(|l| *l != TITLES_HEADING).skip(1).peekable();
    rest.peek()?;
    let mut lines = Vec::new();
    while let Some(l) = rest.next_if(|l| l.starts_with("- [")) {
        lines.push(l.to_string());
    }
    let more = rest.next().and_then(|l| l.strip_suffix(TITLES_REST)).map_or(0, |n| n.parse().unwrap());
    Some((lines, more))
}

/// The block without its list of titles.
pub fn without_titles(text: &str) -> String {
    let Some((lines, more)) = title_list(text) else { return text.to_string() };
    let mut list = format!("\n{TITLES_HEADING}\n{}", lines.join("\n"));
    if more > 0 {
        list.push_str(&format!("\n{more}{TITLES_REST}"));
    }
    assert!(text.contains(&list), "{text}");
    text.replacen(&list, "", 1)
}

/// The block with its nonces blanked, to compare two of them.
pub fn without_nonce(text: &str) -> String {
    text.lines().map(|l| if l.contains("membaton-data nonce=") { "" } else { l }).collect::<Vec<_>>().join("\n")
}

/// The columns schema 7 adds to `session`, in the order of the migration (0018 spec 3, 4, 7).
pub const SESSION_7: [&str; 21] = [
    "summary_item", "summary_record_sha", "summary_more", "retry_reason", "block_len", "block_parser",
    "fault_end_offset", "fault_end_item", "fault_prefix", "fault_backend", "fault_phase", "hold_reason", "hold_record_sha", "hold_settings_sha",
    "open_call_ms", "wait_id", "wait_reason", "wait_day", "wait_issued_day", "wait_ack_id", "wait_ack_day",
];

/// The indexes schema 7 adds.
pub const INDEXES_7: [&str; 7] = ["memory_ckpt_worktree", "memory_ckpt_branch", "memory_ckpt_session", "memory_dec_trust", "memory_delta", "summary_log_at", "summary_log_session"];

/// What schema 8 adds (0017 spec 5.3): the `memory` columns in the order of the migration, the tables, the indexes, and the
/// column of `session`.
pub const MEMORY_8: [&str; 4] = ["standing", "attest_sha", "standing_note", "decision_retired"];
pub const TABLES_8: [&str; 5] = ["decision_attest", "decision_flag", "standing_event", "notice_seen", "notice_issued"];
pub const INDEXES_8: [&str; 4] = ["standing_rate", "standing_notice", "standing_order", "decision_history"];

pub const SESSION_9: [&str; 5] = ["task_id", "task_epoch", "recheck_host", "recheck_session", "recheck_epoch"];

/// The `session` columns schema 12 drops (0023 spec 5) with the definitions schema 7 gave them, and the index it drops.
pub const DROPPED_12: [(&str, &str); 13] = [
    ("summary_record_sha", "TEXT"), ("summary_more", "INTEGER NOT NULL DEFAULT 0"), ("block_len", "INTEGER"), ("block_parser", "INTEGER"),
    ("fault_end_offset", "INTEGER"), ("fault_end_item", "INTEGER"), ("fault_prefix", "INTEGER"), ("fault_backend", "TEXT"), ("fault_phase", "TEXT"),
    ("open_call_ms", "INTEGER"), ("wait_day", "INTEGER"), ("wait_issued_day", "INTEGER"), ("wait_ack_day", "INTEGER"),
];

/// Gives a schema 21 database back what step 21 dropped (0089), empty, for migration fixtures on a database that the product itself created.
pub fn to_schema_20(conn: &Connection) {
    if membaton::db::meta_get(conn, "schema_version").unwrap().as_deref() != Some("21") {
        return;
    }
    conn.execute_batch(
        "CREATE TABLE memory_source(memory_id INTEGER NOT NULL REFERENCES memory(id) ON DELETE CASCADE, source_id INTEGER NOT NULL, source_topic TEXT,
           source_title TEXT NOT NULL, PRIMARY KEY(memory_id, source_id));
         CREATE INDEX memory_source_by_source ON memory_source(source_id);
         CREATE INDEX memory_source_by_topic ON memory_source(source_topic) WHERE source_topic IS NOT NULL;
         CREATE INDEX memory_ckpt_session ON memory(project_id, worktree_id, host, session_id, seq) WHERE kind='checkpoint' AND state='active';
         UPDATE meta SET v='20' WHERE k='schema_version';",
    )
    .unwrap();
}

/// Takes back what schema 20 added (0065 P2), for migration fixtures.
pub fn to_schema_19(conn: &Connection) {
    to_schema_20(conn);
    if membaton::db::meta_get(conn, "schema_version").unwrap().as_deref() != Some("20") {
        return;
    }
    conn.execute_batch("ALTER TABLE summary_log DROP COLUMN written_tokens; ALTER TABLE summary_log DROP COLUMN cached_tokens; ALTER TABLE summary_log DROP COLUMN reasoning_tokens; UPDATE meta SET v='19' WHERE k='schema_version';").unwrap();
}

/// Takes back what schema 19 added (0061 P1), for migration fixtures.
pub fn to_schema_18(conn: &Connection) {
    to_schema_19(conn);
    if membaton::db::meta_get(conn, "schema_version").unwrap().as_deref() != Some("19") {
        return;
    }
    conn.execute_batch("DROP INDEX turn_closed; DROP INDEX handoff_rev_edit; ALTER TABLE handoff_rev DROP COLUMN wrote; ALTER TABLE session DROP COLUMN chose_seq; ALTER TABLE session DROP COLUMN came_seq; ALTER TABLE handoff DROP COLUMN opened_ms; ALTER TABLE handoff DROP COLUMN left_ms; UPDATE meta SET v='18' WHERE k='schema_version';").unwrap();
}

/// Takes back what schema 18 added (0059 P1), for migration fixtures.
pub fn to_schema_17(conn: &Connection) {
    to_schema_18(conn);
    if membaton::db::meta_get(conn, "schema_version").unwrap().as_deref() != Some("18") {
        return;
    }
    conn.execute_batch("DROP INDEX memory_titles; ALTER TABLE item_shown DROP COLUMN title_only; UPDATE meta SET v='17' WHERE k='schema_version';").unwrap();
}

/// Takes back what schema 17 added (0057 P1), for migration fixtures.
pub fn to_schema_16(conn: &Connection) {
    to_schema_17(conn);
    if membaton::db::meta_get(conn, "schema_version").unwrap().as_deref() != Some("17") {
        return;
    }
    conn.execute_batch(
        "DROP TABLE work_turn; DROP INDEX turn_work; ALTER TABLE turn DROP COLUMN work_ms;
         ALTER TABLE handoff DROP COLUMN goal_pos_ms; ALTER TABLE handoff DROP COLUMN goal_pos; ALTER TABLE handoff DROP COLUMN applied_ms;
         ALTER TABLE handoff DROP COLUMN applied; ALTER TABLE handoff DROP COLUMN done_ms; ALTER TABLE handoff DROP COLUMN done_pos;
         ALTER TABLE handoff DROP COLUMN done_host; ALTER TABLE handoff DROP COLUMN done_session; ALTER TABLE handoff DROP COLUMN end_pos_ms;
         ALTER TABLE handoff DROP COLUMN end_pos; ALTER TABLE handoff_item DROP COLUMN pos_ms; ALTER TABLE handoff_item DROP COLUMN pos;
         UPDATE meta SET v='16' WHERE k='schema_version';",
    )
    .unwrap();
}

/// Turns a database holding one work per worktree back into schema 15 (0050 P1): the handoff tables keyed by the worktree again, and what
/// schema 16 added or dropped, for migration fixtures.
pub fn to_schema_15(conn: &Connection) {
    to_schema_16(conn);
    if membaton::db::meta_get(conn, "schema_version").unwrap().as_deref() != Some("16") {
        return;
    }
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF;
         DROP INDEX session_work; DROP INDEX session_process; DROP INDEX session_waiting; DROP INDEX memory_newest;
         ALTER TABLE session DROP COLUMN work_id; ALTER TABLE turn DROP COLUMN work_id; ALTER TABLE handoff_event DROP COLUMN work_id;
         CREATE TABLE handoff_15(worktree_id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
           goal TEXT NOT NULL DEFAULT '', goal_host TEXT, goal_session TEXT, goal_ms INTEGER, goal_source INTEGER,
           revision INTEGER NOT NULL, base_rev INTEGER NOT NULL, updated_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL, host TEXT NOT NULL,
           goal_expires_ms INTEGER, lapsed INTEGER NOT NULL DEFAULT 0);
         INSERT INTO handoff_15 SELECT worktree_id, project_id, goal, goal_host, goal_session, goal_ms, goal_source, revision, base_rev,
           updated_ms, expires_ms, host, goal_expires_ms, lapsed FROM handoff;
         CREATE TABLE handoff_item_15(id INTEGER PRIMARY KEY, worktree_id TEXT NOT NULL REFERENCES handoff(worktree_id) ON DELETE CASCADE,
           section TEXT NOT NULL CHECK(section IN ('changed','agreed','tried','open','next')),
           text TEXT NOT NULL, host TEXT NOT NULL, session_id TEXT, written_ms INTEGER NOT NULL, source_memory_id INTEGER, expires_ms INTEGER);
         INSERT INTO handoff_item_15 SELECT i.id, h.worktree_id, i.section, i.text, i.host, i.session_id, i.written_ms, i.source_memory_id, i.expires_ms
           FROM handoff_item i JOIN handoff h ON h.id = i.work_id;
         CREATE TABLE handoff_rev_15(worktree_id TEXT NOT NULL, revision INTEGER NOT NULL,
           actor TEXT NOT NULL CHECK(actor IN ('agent','summarizer','user','migration')), host TEXT, session_id TEXT,
           removed INTEGER NOT NULL DEFAULT 0, goal_changed INTEGER NOT NULL DEFAULT 0, cleared INTEGER NOT NULL DEFAULT 0, at_ms INTEGER NOT NULL,
           PRIMARY KEY(worktree_id, revision)) WITHOUT ROWID;
         INSERT INTO handoff_rev_15 SELECT h.worktree_id, r.revision, r.actor, r.host, r.session_id, r.removed, r.goal_changed, r.cleared, r.at_ms
           FROM handoff_rev r JOIN handoff h ON h.id = r.work_id;
         DROP TABLE handoff_item; DROP TABLE handoff_rev; DROP TABLE handoff;
         ALTER TABLE handoff_15 RENAME TO handoff; ALTER TABLE handoff_item_15 RENAME TO handoff_item; ALTER TABLE handoff_rev_15 RENAME TO handoff_rev;
         CREATE INDEX handoff_project ON handoff(project_id);
         CREATE INDEX handoff_goal_author ON handoff(goal_host, goal_session) WHERE goal_session IS NOT NULL;
         CREATE INDEX handoff_item_worktree ON handoff_item(worktree_id, id);
         CREATE INDEX handoff_item_author ON handoff_item(host, session_id) WHERE session_id IS NOT NULL;
         CREATE INDEX handoff_item_source ON handoff_item(source_memory_id) WHERE source_memory_id IS NOT NULL;
         CREATE INDEX handoff_rev_at ON handoff_rev(at_ms);
         CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, occurred_ms, seq, expires_ms) WHERE kind='checkpoint' AND state='active';
         CREATE INDEX memory_ckpt_branch ON memory(project_id, worktree_id, branch, seq) WHERE kind='checkpoint' AND state='active';
         UPDATE meta SET v='15' WHERE k='schema_version';
         PRAGMA foreign_keys=ON;",
    )
    .unwrap();
}

/// Turns a database whose new columns hold their defaults back into schema 14 (0041 P1), for migration fixtures.
pub fn to_schema_14(conn: &Connection) {
    to_schema_15(conn);
    if membaton::db::meta_get(conn, "schema_version").unwrap().as_deref() != Some("15") {
        return;
    }
    conn.execute_batch(
        "DROP INDEX memory_summary;
         ALTER TABLE memory DROP COLUMN by_summary; ALTER TABLE memory DROP COLUMN source_turn; ALTER TABLE memory DROP COLUMN source_ms;
         ALTER TABLE summary_log DROP COLUMN items_stored; ALTER TABLE summary_log DROP COLUMN items_corrected;
         ALTER TABLE summary_log DROP COLUMN items_unchanged; ALTER TABLE summary_log DROP COLUMN items_refused;
         UPDATE meta SET v='14' WHERE k='schema_version';",
    )
    .unwrap();
}

/// Turns a database holding only decisions and checkpoints back into schema 13: `memory` and `tombstone` built again as schema 13 had
/// them, and what schema 14 added dropped (0034 P1), for migration fixtures.
pub fn to_schema_13(conn: &Connection) {
    // the older steps call it again on a database that already is back
    if membaton::db::meta_get(conn, "schema_version").unwrap().as_deref() == Some("13") {
        return;
    }
    to_schema_14(conn);
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF;
         -- the id sequence is kept: a rebuild would otherwise bring it down to the highest id there is
         CREATE TEMP TABLE sequence_13 AS SELECT seq FROM sqlite_sequence WHERE name='memory';
         CREATE TABLE memory_13(
           id INTEGER PRIMARY KEY AUTOINCREMENT, seq INTEGER NOT NULL UNIQUE, project_id TEXT NOT NULL, worktree_id TEXT,
           kind TEXT NOT NULL CHECK(kind IN ('decision','checkpoint')), topic_key TEXT, title TEXT NOT NULL, body TEXT NOT NULL,
           norm_text TEXT NOT NULL, fts_text TEXT NOT NULL, trust TEXT NOT NULL CHECK(trust IN ('user','agent')),
           state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active','superseded','forgotten')),
           forgotten_from TEXT CHECK(forgotten_from IN ('active','superseded')), forget_root_id INTEGER, revision INTEGER NOT NULL,
           chain_created_ms INTEGER NOT NULL, host TEXT NOT NULL, session_id TEXT, event_id TEXT, payload_sha TEXT, branch TEXT, head_sha TEXT,
           evidence TEXT, occurred_ms INTEGER NOT NULL, verified_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL,
           state_changed_ms INTEGER, retired_ms INTEGER, standing INTEGER NOT NULL DEFAULT 0, attest_sha TEXT, standing_note TEXT,
           decision_retired INTEGER NOT NULL DEFAULT 0,
           CHECK((kind='decision' AND topic_key IS NOT NULL AND worktree_id IS NULL)
              OR (kind='checkpoint' AND topic_key IS NULL AND worktree_id IS NOT NULL)),
           UNIQUE(project_id, event_id));
         INSERT INTO memory_13 SELECT id, seq, project_id, worktree_id, kind, topic_key, title, body, norm_text, fts_text, trust, state,
           forgotten_from, forget_root_id, revision, chain_created_ms, host, session_id, event_id, payload_sha, branch, head_sha, evidence,
           occurred_ms, verified_ms, created_ms, expires_ms, state_changed_ms, retired_ms, standing, attest_sha, standing_note, decision_retired FROM memory;
         DROP TABLE memory;
         ALTER TABLE memory_13 RENAME TO memory;
         UPDATE sqlite_sequence SET seq = max(seq, coalesce((SELECT seq FROM sequence_13), 0)) WHERE name='memory';
         DROP TABLE sequence_13;
         CREATE UNIQUE INDEX one_active_decision ON memory(project_id, topic_key)
  WHERE kind='decision' AND state='active';
         CREATE INDEX memory_live ON memory(project_id, state, expires_ms);
         CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, occurred_ms, seq, expires_ms) WHERE kind='checkpoint' AND state='active';
         CREATE INDEX memory_ckpt_branch ON memory(project_id, worktree_id, branch, seq) WHERE kind='checkpoint' AND state='active';
         CREATE INDEX memory_ckpt_session ON memory(project_id, worktree_id, host, session_id, seq) WHERE kind='checkpoint' AND state='active';
         CREATE INDEX memory_dec_trust ON memory(project_id, trust, verified_ms, seq) WHERE kind='decision' AND state='active';
         CREATE INDEX memory_delta ON memory(project_id, seq, host, session_id, expires_ms) WHERE kind='decision' AND state='active';
         CREATE INDEX standing_order ON memory(project_id, verified_ms, seq) WHERE kind='decision' AND state='active' AND standing=1;
         CREATE INDEX decision_history ON memory(project_id, topic_key, revision) WHERE kind='decision';
         CREATE TRIGGER memory_ai AFTER INSERT ON memory BEGIN
           INSERT INTO memory_fts(rowid, fts_text) VALUES (new.id, new.fts_text);
         END;
         CREATE TRIGGER memory_ad AFTER DELETE ON memory BEGIN
           INSERT INTO memory_fts(memory_fts, rowid, fts_text) VALUES ('delete', old.id, old.fts_text);
         END;
         CREATE TRIGGER memory_au AFTER UPDATE OF fts_text ON memory BEGIN
           INSERT INTO memory_fts(memory_fts, rowid, fts_text) VALUES ('delete', old.id, old.fts_text);
           INSERT INTO memory_fts(rowid, fts_text) VALUES (new.id, new.fts_text);
         END;
         CREATE TABLE tombstone_13(project_id TEXT NOT NULL, key_type TEXT NOT NULL CHECK(key_type IN ('topic','event')), key TEXT NOT NULL,
           at_ms INTEGER NOT NULL, until_ms INTEGER NOT NULL, PRIMARY KEY(project_id, key_type, key));
         INSERT INTO tombstone_13 SELECT project_id, key_type, key, at_ms, until_ms FROM tombstone;
         DROP TABLE tombstone;
         ALTER TABLE tombstone_13 RENAME TO tombstone;
         DROP TABLE item_anchor; DROP TABLE item_shown;
         ALTER TABLE scope DROP COLUMN forget_gen;
         ALTER TABLE handoff DROP COLUMN goal_expires_ms; ALTER TABLE handoff DROP COLUMN lapsed;
         ALTER TABLE handoff_item DROP COLUMN expires_ms;
         UPDATE meta SET v='13' WHERE k='schema_version';
         PRAGMA foreign_keys=ON;",
    )
    .unwrap();
}

/// Turns a fresh database back into schema 12 by dropping what schema 13 added (0028 P1), for migration fixtures.
pub fn to_schema_12(conn: &Connection) {
    to_schema_13(conn);
    conn.execute_batch(
        "DROP TABLE handoff_event; DROP TABLE handoff_rev; DROP TABLE handoff_item; DROP TABLE handoff;
         ALTER TABLE session DROP COLUMN doc_seen; ALTER TABLE session DROP COLUMN doc_served; ALTER TABLE session DROP COLUMN doc_owed;
         ALTER TABLE delivery DROP COLUMN doc_rev;
         UPDATE meta SET v='12' WHERE k='schema_version';",
    )
    .unwrap();
}

/// Turns a fresh database back into schema 11 by adding what schema 12 dropped (after the other columns, which only a fixture sees), for
/// migration fixtures: the migration drops them again, so a migrated table equals a fresh one.
pub fn to_schema_11(conn: &Connection) {
    to_schema_12(conn);
    for (c, ty) in DROPPED_12 {
        conn.execute_batch(&format!("ALTER TABLE session ADD COLUMN {c} {ty};")).unwrap();
    }
    conn.execute_batch(
        "CREATE INDEX summary_log_session ON summary_log(host, session_id, at_ms) WHERE latency_ms IS NOT NULL;
         UPDATE meta SET v='11' WHERE k='schema_version';",
    )
    .unwrap();
}

/// Turns a fresh database back into schema 10 by dropping what schema 11 added (0022 P1), for migration fixtures.
pub fn to_schema_10(conn: &Connection) {
    to_schema_11(conn);
    conn.execute_batch("DROP TABLE turn_mark; DROP TABLE turn; ALTER TABLE session DROP COLUMN legacy; ALTER TABLE session DROP COLUMN turn_gen; ALTER TABLE summary_log DROP COLUMN dropped_turns; UPDATE meta SET v='10' WHERE k='schema_version';").unwrap();
}

/// Turns a fresh database back into schema 9 by dropping what schema 10 added (0020 P1), for migration fixtures.
pub fn to_schema_9(conn: &Connection) {
    to_schema_10(conn);
    // schema 9 had the checkpoint index with `seq` where schema 10 puts `occurred_ms, seq`: the migration must rebuild it, not skip it
    conn.execute_batch(
        "DROP INDEX memory_ckpt_worktree;
         CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, (expires_ms = 253402300799999), seq, expires_ms, task_id) WHERE kind='checkpoint' AND state='active';
         ALTER TABLE summary_log DROP COLUMN prompt_sha; ALTER TABLE task DROP COLUMN touched_ms;
         UPDATE meta SET v='9' WHERE k='schema_version';",
    )
    .unwrap();
}

/// Turns a fresh database back into schema 8 by dropping what schema 9 added, for migration fixtures.
pub fn to_schema_8(conn: &Connection) {
    to_schema_9(conn);
    // schema 8 had these two indexes as they were before schema 9 made them again: the migration must rebuild them, not skip them
    conn.execute_batch(
        "DROP INDEX memory_ckpt_worktree; CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, seq) WHERE kind='checkpoint' AND state='active';
         DROP INDEX standing_order; CREATE INDEX standing_order ON memory(project_id, standing, verified_ms, seq) WHERE kind='decision' AND state='active';
         DROP INDEX memory_delta; CREATE INDEX memory_delta ON memory(project_id, seq, host, session_id, kind, worktree_id, expires_ms) WHERE state='active';
         DROP INDEX memory_task; ALTER TABLE memory DROP COLUMN task_id; DROP INDEX task_head; DROP TABLE memory_range; DROP TABLE task; ALTER TABLE delivery DROP COLUMN task_id;",
    )
    .unwrap();
    for c in SESSION_9 {
        conn.execute_batch(&format!("ALTER TABLE session DROP COLUMN {c};")).unwrap();
    }
    conn.execute_batch("UPDATE meta SET v='8' WHERE k='schema_version';").unwrap();
}

/// Turns a fresh database back into schema 7 by dropping what schema 8 added, for migration fixtures.
pub fn to_schema_7(conn: &Connection) {
    to_schema_8(conn);
    for i in INDEXES_8 {
        conn.execute_batch(&format!("DROP INDEX {i};")).unwrap();
    }
    for t in TABLES_8 {
        conn.execute_batch(&format!("DROP TABLE {t};")).unwrap();
    }
    for c in MEMORY_8 {
        conn.execute_batch(&format!("ALTER TABLE memory DROP COLUMN {c};")).unwrap();
    }
    conn.execute_batch("ALTER TABLE session DROP COLUMN standing_promotions; UPDATE meta SET v='7' WHERE k='schema_version';").unwrap();
}

/// Turns a fresh database back into schema 6 by dropping what schema 7 added, for migration fixtures.
pub fn to_schema_6(conn: &Connection) {
    to_schema_7(conn);
    for i in INDEXES_7 {
        conn.execute_batch(&format!("DROP INDEX {i};")).unwrap();
    }
    for c in SESSION_7 {
        conn.execute_batch(&format!("ALTER TABLE session DROP COLUMN {c};")).unwrap();
    }
    conn.execute_batch("UPDATE meta SET v='6' WHERE k='schema_version';").unwrap();
}

/// Turns a fresh database back into schema 5: the ledger rebuilt as schema 5 had it (no `abandoned`), rows and rowids kept.
pub fn to_schema_5(conn: &Connection) {
    to_schema_6(conn);
    conn.execute_batch(
        "CREATE TABLE delivery_5(host TEXT NOT NULL, session_id TEXT NOT NULL, nonce TEXT NOT NULL,
           kind TEXT NOT NULL CHECK(kind IN ('start','prompt')), source TEXT, attempt INTEGER NOT NULL,
           served_ms INTEGER NOT NULL, due_ms INTEGER, transcript_path TEXT, from_offset INTEGER NOT NULL DEFAULT 0,
           from_seq INTEGER, upto_seq INTEGER,
           state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','delivered','missed','resent','lost','unverifiable','unchecked','withdrawn')),
           shown INTEGER NOT NULL DEFAULT 0,
           memory_id INTEGER,
           PRIMARY KEY(host, session_id, nonce));
         INSERT INTO delivery_5(rowid, host, session_id, nonce, kind, source, attempt, served_ms, due_ms, transcript_path, from_offset,
           from_seq, upto_seq, state, shown, memory_id) SELECT rowid, host, session_id, nonce, kind, source, attempt, served_ms, due_ms,
           transcript_path, from_offset, from_seq, upto_seq, state, shown, memory_id FROM delivery;
         DROP TABLE delivery;
         ALTER TABLE delivery_5 RENAME TO delivery;
         UPDATE meta SET v='5' WHERE k='schema_version';",
    )
    .unwrap();
}

/// Turns a fresh database back into schema 4 by dropping what schema 5 added, for migration fixtures.
pub fn to_schema_4(conn: &Connection) {
    to_schema_5(conn);
    conn.execute_batch(
        "DROP INDEX memory_source_by_source; DROP INDEX memory_source_by_topic;
         ALTER TABLE memory DROP COLUMN retired_ms; ALTER TABLE session DROP COLUMN recv_rowid;
         UPDATE meta SET v='4' WHERE k='schema_version';",
    )
    .unwrap();
}

/// The descendants of the rows `:ids` (a JSON array) and, unless `:topic` is NULL, of that topic (0012 spec 3), as a CTE `down(id)`: the
/// product's query until 0089, for the tests of the schema steps that made its index.
pub const DESCENDANTS: &str = "WITH RECURSIVE down(id) AS (SELECT memory_id FROM memory_source
  WHERE source_id IN (SELECT value FROM json_each(:ids)) OR (:topic IS NOT NULL AND source_topic = :topic)
  UNION SELECT s.memory_id FROM memory_source s JOIN down ON s.source_id = down.id)";

pub mod harness;
pub mod ident;
pub mod m2c;

// ---- part 2 helpers ----

use membaton::policy::{self, DecisionInput, ForgetOutcome, Origin, Outcome, Row, Target, Trust};
use membaton::scope::GitState;
use membaton::settings::Settings;

pub const T0: i64 = 1_800_000_000_000;
pub const H: i64 = policy::HOUR;
pub const D: i64 = policy::DAY;

/// How many times `needle` occurs in the files of `dir` whose name starts with `prefix` (the database, its `-wal` and its
/// backups); a count, so a failure never prints the value.
pub fn hits(dir: &Path, prefix: &str, needle: &str) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
        .map(|p| std::fs::read(&p).unwrap_or_default().windows(needle.len()).filter(|w| *w == needle.as_bytes()).count())
        .sum()
}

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
    Origin { project_id: "p", worktree_id: "w", host, session_id: Some(session), trust, git, daemon_token: None, language: None }
}

pub fn dec<'a>(topic: &'a str, title: &'a str) -> DecisionInput<'a> {
    DecisionInput { topic_key: topic, title, body: "body", evidence: None, expected_revision: None, event_id: None }
}

/// A checkpoint row of the retired writer (0028 left the old rows in place), written as the schema-13 data model holds it: the goal as title,
/// the other fields as JSON in the body, one `memory_source` row per direct source and then each source's own. Project `p`, worktree `w` unless given,
/// host `codex` unless given. Only for the tests of what stays with old rows (retention, forget, search, reads); nothing writes one any more.
pub struct Legacy<'a> {
    pub session: &'a str,
    pub goal: &'a str,
    pub changed: &'a [&'a str],
    pub why: &'a str,
    pub open: &'a [&'a str],
    pub next: &'a [&'a str],
    pub sources: &'a [i64],
    pub event_id: Option<&'a str>,
    pub worktree: &'a str,
    pub project: &'a str,
    pub host: &'a str,
    pub branch: &'a str,
    /// `None`: 90 days after `w`.
    pub expires_ms: Option<i64>,
}

impl<'a> Legacy<'a> {
    pub fn new(session: &'a str, goal: &'a str, sources: &'a [i64]) -> Legacy<'a> {
        Legacy { session, goal, changed: &[], why: "", open: &[], next: &[], sources, event_id: None, worktree: "w", project: "p", host: "codex", branch: "main", expires_ms: None }
    }
    pub fn seed(&self, conn: &Connection, w: i64) -> i64 {
        let body = serde_json::json!({"changed": self.changed, "why": self.why, "verified": [], "open": self.open, "next": self.next}).to_string();
        let text = [self.changed.join("\n"), self.why.to_string(), self.open.join("\n"), self.next.join("\n")].join("\n");
        let (norm, fts) = membaton::search::index_row(self.goal, &text);
        let seq = policy::next_seq(conn).unwrap();
        conn.execute(
            "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms,
               host, session_id, event_id, branch, occurred_ms, verified_ms, created_ms, expires_ms)
             VALUES (?1, ?11, ?2, 'checkpoint', ?3, ?4, ?5, ?6, 'agent', 1, ?7, ?12, ?8, ?9, ?13, ?7, ?7, ?7, ?10)",
            params![seq, self.worktree, self.goal, body, norm, fts, w, self.session, self.event_id, self.expires_ms.unwrap_or(w + 90 * D), self.project, self.host, self.branch],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        for s in self.sources {
            conn.execute("INSERT INTO memory_source SELECT ?1, id, topic_key, title FROM memory WHERE id=?2 ON CONFLICT DO NOTHING", [id, *s]).unwrap();
        }
        for s in self.sources {
            conn.execute("INSERT INTO memory_source SELECT ?1, source_id, source_topic, source_title FROM memory_source WHERE memory_id=?2 ON CONFLICT DO NOTHING", [id, *s]).unwrap();
        }
        id
    }
}

/// `Legacy::new(session, goal, sources).seed(conn, w)`.
pub fn seed_cp(conn: &Connection, session: &str, goal: &str, sources: &[i64], w: i64) -> i64 {
    Legacy::new(session, goal, sources).seed(conn, w)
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

/// git for an in-process core whose test does not exercise git's limit: the product's 2 s is for a hook on a quiet
/// machine, and a test run beside other builds can take longer, which would read as "git did not answer".
pub fn loaded_git(path: impl Into<PathBuf>) -> membaton::scope::Git {
    membaton::scope::Git { path: path.into(), timeout: std::time::Duration::from_secs(20) }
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
    assert!(out.status.success(), "git {args:?} in {}: {:?}, stdout {:?}, stderr {:?}", dir.display(), out.status, String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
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

/// For a time-specific fixture of the earlier UTC assertions: the zone this thread detects is unreadable, so dates and times are
/// UTC with their label and the daily accounting is UTC (explicit, not the PC's zone). Local-time tests use `tests/suite/localtime.rs`.
#[cfg(debug_assertions)]
pub fn utc_labels() -> membaton::localtime::TestZone {
    membaton::localtime::set_test_zone(membaton::localtime::Zone::Unavailable)
}

// ---- 0028 P2: the objects of schema 12 that schema 13 dropped (tasks), for the fixtures of the migration ----

/// Gives a schema-13 database back the task objects its migration drops (as schema 12 had them: the `task` table, `memory.task_id`, `memory_range`, the
/// session, turn and ledger task columns, `session.recv_rowid`, and the checkpoint index with its protected group), so the migration's release and drops
/// and the `to_schema_N` chain below schema 12 have something to read and drop. Nothing writes these objects any more.
pub fn add_task_objects(conn: &Connection) {
    to_schema_13(conn);
    conn.execute_batch(
        "DROP INDEX memory_ckpt_worktree;
         CREATE TABLE task(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, created_ms INTEGER NOT NULL, closed_ms INTEGER, head_id INTEGER, head_expires_ms INTEGER, group_id INTEGER, touched_ms INTEGER);
         CREATE INDEX task_head ON task(head_id) WHERE head_id IS NOT NULL;
         CREATE TABLE memory_range(memory_id INTEGER PRIMARY KEY REFERENCES memory(id) ON DELETE CASCADE,
           from_offset INTEGER NOT NULL, to_offset INTEGER NOT NULL, range_sha BLOB NOT NULL, path_sha BLOB NOT NULL, parser INTEGER NOT NULL);
         ALTER TABLE memory ADD COLUMN task_id INTEGER;
         CREATE INDEX memory_task ON memory(task_id, seq) WHERE task_id IS NOT NULL;
         ALTER TABLE session ADD COLUMN task_id INTEGER;
         ALTER TABLE session ADD COLUMN task_epoch INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE session ADD COLUMN recheck_host TEXT;
         ALTER TABLE session ADD COLUMN recheck_session TEXT;
         ALTER TABLE session ADD COLUMN recheck_epoch INTEGER;
         ALTER TABLE session ADD COLUMN recv_rowid INTEGER;
         ALTER TABLE turn ADD COLUMN task_id INTEGER;
         ALTER TABLE turn ADD COLUMN task_epoch INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE delivery ADD COLUMN task_id INTEGER;
         CREATE INDEX memory_ckpt_worktree ON memory(project_id, worktree_id, (expires_ms = 253402300799999), occurred_ms, seq, expires_ms, task_id) WHERE kind='checkpoint' AND state='active';",
    )
    .unwrap();
}

/// What the retired writer did to an unfinished checkpoint (one with open or next items), on a database that has the task objects: it heads its own open
/// task, whose `head_expires_ms` is the ordinary deadline the row had, and the row holds the protected sentinel instead.
pub fn hold_unfinished(conn: &Connection) {
    let rows: Vec<(i64, i64, i64)> = conn
        .prepare(
            "SELECT id, occurred_ms, expires_ms FROM memory WHERE kind='checkpoint' AND state='active' AND expires_ms <> 253402300799999
               AND (json_array_length(json_extract(body, '$.open')) > 0 OR json_array_length(json_extract(body, '$.next')) > 0) ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for (id, at, expires) in rows {
        conn.execute("INSERT INTO task(created_ms, head_id, head_expires_ms) VALUES (?1, ?2, ?3)", rusqlite::params![at, id, expires]).unwrap();
        let task = conn.last_insert_rowid();
        conn.execute("UPDATE memory SET task_id = ?2, expires_ms = 253402300799999 WHERE id = ?1", rusqlite::params![id, task]).unwrap();
    }
}

/// A scripted answer put into the schema of 0051 spec 5 and 7: `about` naming no listed work, so the edit is the one of before, and each
/// `agreed` string as an entry without a quote. `work` -1 stands for the shown work and becomes the id of the input's heading, as a model
/// answers when the turns stay on it (a number on no line counts as 0 beside another goal). Any other text is left as it is.
pub fn current_shape(text: &str, input: &str) -> String {
    let Ok(serde_json::Value::Object(mut o)) = serde_json::from_str::<serde_json::Value>(text) else { return text.to_string() };
    if !o.contains_key("add") {
        return text.to_string();
    }
    let mut changed = !o.contains_key("work");
    o.entry("work").or_insert(serde_json::json!(-1));
    let shown = input.strip_prefix("<document>\nHandoff document of work ").and_then(|r| r.split(':').next()?.parse::<i64>().ok());
    if let Some(id) = shown.filter(|_| o["work"] == -1) {
        o.insert("work".into(), serde_json::json!(id));
        changed = true;
    }
    for e in o.get_mut("add").and_then(|a| a.get_mut("agreed")).and_then(serde_json::Value::as_array_mut).into_iter().flatten() {
        if e.is_string() {
            *e = serde_json::json!({"quote": "", "step": "", "text": e});
            changed = true;
        }
    }
    if changed { serde_json::Value::Object(o).to_string() } else { text.to_string() }
}

/// The body of a part of a summarizer input, empty without it: a tag counts only at the start of a line (0065 spec 2.2).
pub fn part<'a>(input: &'a str, name: &str) -> &'a str {
    let open = format!("<{name}>\n");
    let Some(at) = input.match_indices(&open).map(|x| x.0).find(|&i| i == 0 || input[..i].ends_with('\n')) else { return "" };
    let body = &input[at + open.len()..];
    body.split_once(&format!("\n</{name}>")).expect("a part is closed").0
}
