//! The daemon's state and the hook logic (spec sections 3, 4 and 8): one database connection behind
//! a mutex, scope identification, the merge-base cache, and session binding for MCP calls.
// reading: one connection behind a mutex, used from spawn_blocking. git runs without it held: MCP writes read
// git state first, one read per worktree at a time (M3: git under the lock queued 20 writers for up to 138 s,
// and 20 concurrent git runs passed the 2-second git limit and stored no HEAD), and hooks likewise (U25).

use crate::git::MergeBaseCache;
use crate::hook::{HookRequest, HookResponse};
use crate::inject::{self, StartCtx};
use crate::scope::{self, BindError, GitState, Git, Host, HookCall, RegisterError, Scoper, Session};
use crate::settings::Settings;
use crate::{db, policy, proc};
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// One worktree's last known git state and when its read started.
type GitSlot = Arc<Mutex<Option<(Instant, GitState)>>>;

pub struct Core {
    conn: Mutex<Connection>,
    pub scoper: Scoper,
    /// Loaded once at start (reading: a changed settings file needs a daemon restart).
    pub settings: Settings,
    pub merge: MergeBaseCache,
    /// The daemon's own token, passed to the write-path redaction.
    pub token: String,
    /// Per worktree path; see `git_state`.
    git_states: Mutex<HashMap<String, GitSlot>>,
}

const NUDGE: &str = "Before you stop: this session changed the repository (HEAD or the working tree) but saved no handoff. \
Call work_checkpoint once with the goal, what changed, what is open and what comes next, then finish.";

impl Core {
    /// Opens the database in `dir` (`membaton.db`), reindexing if the tokenizer version changed.
    pub fn open(dir: &Path, token: String, settings: Settings, git: Git, user_home: PathBuf) -> Result<Core, String> {
        let mut conn = db::open(&dir.join("membaton.db")).map_err(|e| format!("cannot open the database: {e}"))?;
        db::reindex_if_stale(&mut conn).map_err(|e| format!("cannot reindex the database: {e}"))?;
        Ok(Core { conn: Mutex::new(conn), scoper: Scoper::new(git, user_home), settings, merge: MergeBaseCache::default(), token, git_states: Mutex::default() })
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Current branch and HEAD of a bound session's worktree, read without the connection held. One git
    /// read per worktree runs at a time; a caller reuses a read that started after it asked.
    pub fn git_state(&self, ses: &Session) -> rusqlite::Result<GitState> {
        let asked = Instant::now();
        let Some(p) = scope::worktree_path(&self.conn(), &ses.worktree_id)? else {
            return Ok(GitState::unknown());
        };
        let slot = self.git_states.lock().unwrap_or_else(|e| e.into_inner()).entry(p.clone()).or_default().clone();
        let mut last = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, s)) = last.as_ref().filter(|(t, _)| *t >= asked) {
            return Ok(s.clone());
        }
        let t = Instant::now();
        let s = self.scoper.state(&p);
        // a failed read is shared only with callers already waiting; later callers read again
        *last = Some((t, s.clone()));
        Ok(s)
    }

    // ---- hooks ----

    /// One `/hook/<event>` call whose host, event and `seq` have been validated.
    pub fn hook(&self, host: Host, r: &HookRequest) -> HookResponse {
        let none = |log: String| HookResponse { output: String::new(), seq: None, log: Some(log) };
        if !scope::valid_session_id(&r.session_id) {
            return none("bad session_id (1 to 256 bytes without control characters); nothing done".into());
        }
        match self.hook_inner(host, r) {
            Ok(resp) => resp,
            Err(HookFail::Log(m)) => none(m),
            Err(HookFail::Db(e)) => none(format!("database error: {e}")),
        }
    }

    fn hook_inner(&self, host: Host, r: &HookRequest) -> Result<HookResponse, HookFail> {
        let w = policy::wall_ms();
        if r.event == "ack" {
            // ack changes nothing but the cursor
            let ack = r.seq.ok_or_else(|| HookFail::Log("ack without seq".into()))?;
            return match inject::ack(&self.conn(), host, &r.session_id, ack)? {
                Some(_) => Ok(HookResponse::default()),
                None => Err(HookFail::Log("ack for an unknown session".into())),
            };
        }
        let known = scope::load_session(&self.conn(), host, &r.session_id)?.is_some();
        if r.event == "stop" && !known {
            return Err(HookFail::Log("stop for an unknown session; not registered".into()));
        }
        let parent = (host == Host::Claude).then(|| r.host_pid.zip(r.host_ctime)).flatten();
        let call = HookCall { host, session_id: &r.session_id, cwd: &r.cwd, claude_project_dir: r.claude_project_dir.as_deref(), parent };
        // reading (U25): every hook git runs without the connection held, as for MCP writes
        let pre = scope::prepare(&self.scoper, &call, !known);
        let reg = scope::register_prepared(&mut self.conn(), &self.scoper, &call, pre, w).map_err(|e| match e {
            RegisterError::NoProjectDir => HookFail::Log("CLAUDE_PROJECT_DIR is not set; session not registered".into()),
            RegisterError::NoScope => HookFail::Log("no scope for the project path (no Git repository, no .membaton marker, or the home folder); session not registered".into()),
            RegisterError::BadSessionId => HookFail::Log("bad session_id".into()),
            RegisterError::Db(e) => HookFail::Db(e),
        })?;
        let log = reg.ignored_cwd.as_ref().map(|c| format!("cwd ignored (another project or no scope): {c}"));
        let ses = &reg.session;
        let (output, seq) = match r.event.as_str() {
            "session-start" => {
                // a new session reuses the branch and HEAD read for its start values
                let git = match reg.start_git.clone() {
                    Some(g) => g,
                    None => self.git_state(ses)?,
                };
                (self.session_start(ses, &git, w)?, None)
            }
            "prompt" => match inject::prompt_delta(&mut self.conn(), ses, &self.settings, w)? {
                Some(d) => (d.text, Some(d.served_seq)),
                None => (String::new(), None),
            },
            _ => (self.nudge(ses, r.stop_hook_active.unwrap_or(false))?.unwrap_or_default(), None),
        };
        Ok(HookResponse { output, seq, log })
    }

    /// The session-start injection. The ancestor checks its decision lines need run first, without the
    /// connection: a dry assembly lists the (sha, HEAD) pairs not yet cached, git answers them, and the
    /// real injection then finds them all in the cache.
    fn session_start(&self, ses: &Session, git: &GitState, w: i64) -> rusqlite::Result<String> {
        let wt = scope::worktree_path(&self.conn(), &ses.worktree_id)?;
        if let (Some(p), Some(head)) = (wt.as_deref(), git.head_sha.as_deref()) {
            let missing = std::cell::RefCell::new(Vec::new());
            let probe = |sha: &str, h: &str| {
                self.merge.cached(sha, h).unwrap_or_else(|| {
                    missing.borrow_mut().push(sha.to_string());
                    true
                })
            };
            let cx = StartCtx { session: ses, git, settings: &self.settings, is_ancestor: &probe };
            inject::assemble(&self.conn(), &cx, w)?;
            for sha in missing.into_inner() {
                self.merge.is_ancestor(&self.scoper.git, Path::new(p), &sha, head);
            }
        }
        // cache only: a pair git did not answer counts as not an ancestor ([reverify]), as before
        let anc = |sha: &str, head: &str| self.merge.cached(sha, head).unwrap_or(false);
        let cx = StartCtx { session: ses, git, settings: &self.settings, is_ancestor: &anc };
        inject::session_start(&mut self.conn(), &cx, w)
    }

    /// The Stop nudge (section 8): at most once per session, only while `stop_hook_active` is false,
    /// HEAD or the working-tree hash differs from the start, and this session wrote no checkpoint.
    /// git runs between two short holds of the connection.
    fn nudge(&self, ses: &Session, stop_hook_active: bool) -> rusqlite::Result<Option<String>> {
        if ses.nudged || stop_hook_active {
            return Ok(None);
        }
        let path = {
            let conn = self.conn();
            let wrote: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory WHERE kind='checkpoint' AND host=?1 AND session_id=?2)",
                params![ses.host.as_str(), ses.session_id],
                |r| r.get(0),
            )?;
            scope::worktree_path(&conn, &ses.worktree_id)?.filter(|_| !wrote)
        };
        let Some(path) = path else { return Ok(None) };
        if !self.scoper.identify(&path).is_some_and(|s| s.git) {
            return Ok(None);
        }
        let p = Path::new(&path);
        let head = self.scoper.git.head(p);
        let status = self.scoper.git.status_hash(p);
        // reading: a HEAD unknown at either end (git failed, or an empty repository: both NULL, section 5
        // item 6) is no change; the status hash still sees work.
        let moved = match (&ses.start_head, &head) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        let dirty = matches!((&ses.start_status_hash, &status), (Some(a), Some(b)) if a != b);
        if !(moved || dirty) {
            return Ok(None);
        }
        // the conditional update makes "once" hold even for two Stop hooks at the same time
        let n = self.conn().execute(
            "UPDATE session SET nudged=1 WHERE host=?1 AND session_id=?2 AND nudged=0",
            params![ses.host.as_str(), ses.session_id],
        )?;
        Ok((n == 1).then(|| serde_json::json!({"decision": "block", "reason": NUDGE}).to_string()))
    }

    // ---- MCP binding ----

    /// Binds an MCP call to one session (section 4). The error text begins `session_not_registered`.
    pub fn bind(&self, host_process: Option<&str>, meta_session_id: Option<&str>) -> Result<Session, String> {
        let conn = self.conn();
        match scope::bind(&conn, host_process, meta_session_id, &proc::is_alive) {
            Ok(s) => Ok(s),
            Err(BindError::NoIdentity) => Err(
                "session_not_registered: the call carries neither X-MemBaton-Host-Process nor _meta.sessionId, so it cannot be bound to a session".into(),
            ),
            Err(BindError::SessionNotRegistered) if host_process.is_some() => Err(
                "session_not_registered: no registered, running Claude session matches this process; start a new session so that the SessionStart hook registers it".into(),
            ),
            Err(BindError::SessionNotRegistered) => Err(
                "session_not_registered: this Codex session is not registered; the Codex hooks must be approved in /hooks so that the SessionStart hook registers it".into(),
            ),
            Err(BindError::Db(e)) => Err(format!("database error: {e}")),
        }
    }
}

enum HookFail {
    Log(String),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for HookFail {
    fn from(e: rusqlite::Error) -> Self {
        HookFail::Db(e)
    }
}
