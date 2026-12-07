//! The daemon's state and the hook logic (spec sections 3, 4 and 8): one database connection behind
//! a mutex, scope identification, and session binding for MCP calls.
// reading: one connection behind a mutex, used from spawn_blocking. git runs without it held: MCP writes read
// git state first, one read per worktree at a time (M3: git under the lock queued 20 writers for up to 138 s,
// and 20 concurrent git runs passed the 2-second git limit and stored no HEAD), and hooks likewise (U25).

use crate::delivery::{self, Record};
use crate::hook::{HookRequest, HookResponse};
use crate::inject::{self, StartCtx};
use crate::scope::{self, BindError, GitState, Git, Host, HookCall, RegisterError, Scoper, Session};
use crate::settings::Settings;
use crate::{db, policy, proc, summarizer};
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// One worktree's last known git state and when its read started.
type GitSlot = Arc<Mutex<Option<(Instant, GitState)>>>;

pub struct Core {
    conn: Mutex<Connection>,
    pub scoper: Scoper,
    /// Loaded once at start (reading: a changed settings file needs a daemon restart); the summarizer
    /// re-reads its own keys (`summarizer.settings()`).
    pub settings: Settings,
    /// The daemon's own token, passed to the write-path redaction.
    pub token: String,
    /// Per worktree path; see `git_state`.
    git_states: Mutex<HashMap<String, GitSlot>>,
    pub summarizer: summarizer::State,
}

impl Core {
    /// Opens the database in `dir` (`membaton.db`), reindexing if the tokenizer version changed.
    pub fn open(dir: &Path, token: String, settings: Settings, git: Git, user_home: PathBuf) -> Result<Core, String> {
        let mut conn = db::open(&dir.join("membaton.db")).map_err(|e| format!("cannot open the database: {e}"))?;
        db::reindex_if_stale(&mut conn).map_err(|e| format!("cannot reindex the database: {e}"))?;
        let summarizer = summarizer::State::new(dir, &settings.summarizer);
        Ok(Core { conn: Mutex::new(conn), scoper: Scoper::new(git, user_home), settings, token, git_states: Mutex::default(), summarizer })
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Current branch and HEAD of a bound session's worktree, read without the connection held. One git
    /// read per worktree runs at a time; a caller reuses a read that started after it asked.
    pub fn git_state(&self, ses: &Session) -> rusqlite::Result<GitState> {
        self.worktree_git(&ses.worktree_id)
    }

    /// `git_state` of a worktree scope id.
    pub fn worktree_git(&self, worktree_id: &str) -> rusqlite::Result<GitState> {
        let asked = Instant::now();
        let Some(p) = scope::worktree_path(&self.conn(), worktree_id)? else {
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
        self.hook_at(host, r, policy::wall_ms())
    }

    /// `hook` at the wall clock `w` (tests inject it).
    pub fn hook_at(&self, host: Host, r: &HookRequest, w: i64) -> HookResponse {
        let none = |log: String| HookResponse { log: Some(log), ..Default::default() };
        if !scope::valid_session_id(&r.session_id) {
            return none("bad session_id (1 to 256 bytes without control characters); nothing done".into());
        }
        match self.hook_inner(host, r, w) {
            Ok(resp) => resp,
            Err(HookFail::Log(m)) => none(m),
            Err(HookFail::Db(e)) => none(format!("database error: {e}")),
        }
    }

    fn hook_inner(&self, host: Host, r: &HookRequest, w: i64) -> Result<HookResponse, HookFail> {
        if r.event == "ack" {
            // ack changes nothing but the cursor and the lost rows' `shown`
            if r.seq.is_none() && r.shown.is_empty() {
                return Err(HookFail::Log("ack without seq".into()));
            }
            delivery::mark_shown(&self.conn(), host, &r.session_id, &r.shown)?;
            return match r.seq.map(|a| inject::ack(&self.conn(), host, &r.session_id, a)).transpose()? {
                Some(None) => Err(HookFail::Log("ack for an unknown session".into())),
                _ => Ok(HookResponse::default()),
            };
        }
        let known = scope::load_session(&self.conn(), host, &r.session_id)?.is_some();
        if r.event == "stop" && !known {
            return Err(HookFail::Log("stop for an unknown session; not registered".into()));
        }
        // the host process: Claude's parent, Codex's nearest `codex` ancestor (section 4)
        let parent = r.host_pid.zip(r.host_ctime);
        let call = HookCall { host, session_id: &r.session_id, cwd: &r.cwd, claude_project_dir: r.claude_project_dir.as_deref(), parent, clear_host: r.shared_host };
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
        summarizer::on_hook(self, ses, reg.new, r, w)?;
        let mut notice = None;
        // section 3: scope and branch only; a new session reuses the branch read at registration
        let branch = || -> rusqlite::Result<GitState> {
            Ok(match reg.start_git.clone() {
                Some(g) => g,
                None => {
                    let wt = scope::worktree_path(&self.conn(), &ses.worktree_id)?;
                    wt.map_or_else(GitState::unknown, |p| self.scoper.branch(&p))
                }
            })
        };
        // the serving hook's record, read without the connection held (0004 section 2)
        let rec = Record::of(r.transcript_path.as_deref());
        let (output, seq, lost) = match r.event.as_str() {
            "session-start" => {
                let git = branch()?;
                let cx = StartCtx { session: ses, git: &git, settings: &self.settings };
                let lost = delivery::lost_unshown(&self.conn(), ses)?;
                let lost_notice = (!lost.is_empty()).then(|| delivery::LOST_NOTICE.to_string());
                notice = [summarizer::notices(self, host, w)?, lost_notice].into_iter().flatten().reduce(|a, b| format!("{a} {b}"));
                (inject::session_start(&mut self.conn(), &cx, rec, r.source.as_deref(), notice.as_deref(), w)?, None, lost)
            }
            "prompt" => {
                // no git in the prompt's 1.5 s: a new session's registration read, else injection.md's unknown-branch rule
                let git = delivery::needs_start(&self.conn(), ses)?.then(|| reg.start_git.clone().unwrap_or_else(GitState::unknown));
                let cx = inject::PromptCtx { session: ses, settings: &self.settings, git: git.as_ref(), record: rec };
                let a = inject::prompt_answer(&mut self.conn(), &cx, w)?;
                (a.output, a.seq, a.lost)
            }
            // Stop prints nothing and runs no git (sections 3 and 16); the daemon reads the branch afterwards
            _ => (String::new(), None, Vec::new()),
        };
        Ok(HookResponse { output, seq, log, notice, lost })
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
