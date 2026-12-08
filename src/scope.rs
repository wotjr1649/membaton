//! Work scope identification and session binding (spec section 4).
//! Inputs that come from the host or the OS (the hook's `CLAUDE_PROJECT_DIR`, the helper's process
//! list, process liveness, the home folder, the git path) are parameters.

use crate::{policy, redact, sanitize};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const GIT_TIMEOUT: Duration = Duration::from_secs(2);
pub const UNKNOWN_BRANCH: &str = "(unknown)";
pub const NO_GIT_BRANCH: &str = "(none)";
/// The non-Git scope marker, looked up in the path and its parents.
pub const MARKER: &str = ".membaton";
/// At most this many (pid, creation time) pairs are read from `X-MemBaton-Host-Process`.
pub const MAX_HOST_PROCESSES: usize = 8;

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// Display form of a path: dunce (no `\\?` prefix), `/` separators, uppercase drive letter, NFC.
pub fn display_path(path: &str) -> String {
    let p = dunce::canonicalize(path).unwrap_or_else(|_| dunce::simplified(Path::new(path)).to_path_buf());
    let mut s = p.to_string_lossy().replace('\\', "/");
    if s.len() > 3 && s.ends_with('/') {
        s.pop();
    }
    if s.as_bytes().get(1) == Some(&b':') && s.as_bytes()[0].is_ascii_alphabetic() {
        s[..1].make_ascii_uppercase();
    }
    use unicode_normalization::UnicodeNormalization;
    s.nfc().collect()
}

/// Scope ID: the first 16 bytes of SHA-256 (32 hex characters) of the case-folded display form.
/// shortcut: `to_lowercase` stands in for full Unicode case folding (differs for a few letters such as ß); upgrade if such paths matter.
pub fn scope_id(path: &str) -> String {
    let folded = crate::search::bigram::normalize(&display_path(path));
    sha256_hex(folded.as_bytes())[..32].to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub project_id: String,
    pub worktree_id: String,
    /// `--git-common-dir`, or `<marker folder>/.membaton` for a non-Git scope.
    pub project_path: String,
    /// `--show-toplevel`, or the folder holding the marker.
    pub worktree_path: String,
    pub git: bool,
}

/// Branch and HEAD of a worktree at one moment (section 4 item 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitState {
    pub branch: String,
    pub head_sha: Option<String>,
}

impl GitState {
    pub fn unknown() -> GitState {
        GitState { branch: UNKNOWN_BRANCH.into(), head_sha: None }
    }
    pub fn no_git() -> GitState {
        GitState { branch: NO_GIT_BRANCH.into(), head_sha: None }
    }
    /// A branch name as stored: one line, at most 100 characters, redacted without the entropy rule.
    pub fn new(branch: &str, head_sha: Option<String>) -> GitState {
        let b: String = sanitize::sanitize(branch, false).chars().take(sanitize::BRANCH_MAX).collect();
        GitState { branch: redact::redact(&b, &redact::Opts::KEY), head_sha: head_sha.filter(|s| sanitize::valid_head_sha(s)) }
    }
    pub fn sha7(&self) -> &str {
        self.head_sha.as_deref().map_or("-", |s| &s[..7])
    }
}

/// git at a fixed path, every call under a time limit (2 seconds by default).
#[derive(Debug, Clone)]
pub struct Git {
    pub path: PathBuf,
    pub timeout: Duration,
}

impl Git {
    pub fn new(path: impl Into<PathBuf>) -> Git {
        Git { path: path.into(), timeout: GIT_TIMEOUT }
    }

    /// `(exit code 0, stdout)`, or None when git could not start or ran past the limit (it is killed).
    pub fn run(&self, dir: &Path, args: &[&str]) -> Option<(bool, String)> {
        let mut cmd = Command::new(&self.path);
        cmd.args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=NUL", "--no-optional-locks", "-C"])
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().ok()?;
        let mut out = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut b = Vec::new();
            out.read_to_end(&mut b).map(|_| b)
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if start.elapsed() < self.timeout => std::thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None; // the reader thread ends when the pipe closes
                }
            }
        };
        let bytes = reader.join().ok()?.ok()?;
        Some((status.success(), String::from_utf8_lossy(&bytes).into_owned()))
    }

    fn ok(&self, dir: &Path, args: &[&str]) -> Option<String> {
        self.run(dir, args).filter(|r| r.0).map(|r| r.1)
    }

    /// `(--show-toplevel, --git-common-dir)` as absolute paths.
    pub fn locate(&self, path: &Path) -> Option<(String, String)> {
        let out = self.ok(path, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"])?;
        let mut l = out.lines();
        let (top, common) = (l.next()?.trim(), l.next()?.trim());
        (!top.is_empty() && !common.is_empty()).then(|| (top.to_string(), common.to_string()))
    }

    /// Branch and HEAD; `(unknown)` and NULL on any failure (timeout, empty repository, safe.directory).
    pub fn state(&self, worktree: &Path) -> GitState {
        let Some(head) = self.head(worktree) else {
            return GitState::unknown();
        };
        match self.run(worktree, &["symbolic-ref", "--short", "-q", "HEAD"]) {
            Some((true, b)) if !b.trim().is_empty() => GitState::new(b.trim(), Some(head)),
            Some((false, _)) => GitState::new(&format!("(detached@{})", &head[..7]), Some(head)),
            _ => GitState::unknown(),
        }
    }

    /// HEAD as a full hexadecimal sha; None on any failure.
    pub fn head(&self, worktree: &Path) -> Option<String> {
        self.ok(worktree, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()).filter(|h| sanitize::valid_head_sha(h))
    }

    /// The branch alone, as session-start needs it (section 3): HEAD is read only for a detached HEAD.
    /// `(unknown)` on any failure.
    // reading: an unborn branch (empty repository) gives its name; it matches no checkpoint, so the
    // selection is the same as for `(unknown)`.
    pub fn branch(&self, worktree: &Path) -> GitState {
        match self.run(worktree, &["symbolic-ref", "--short", "-q", "HEAD"]) {
            Some((true, b)) if !b.trim().is_empty() => GitState::new(b.trim(), None),
            Some((false, _)) => match self.head(worktree) {
                Some(h) => GitState::new(&format!("(detached@{})", &h[..7]), Some(h)),
                None => GitState::unknown(),
            },
            _ => GitState::unknown(),
        }
    }

    /// The paths of `git status --porcelain=v1 --untracked-files=all` (staged, unstaged, untracked; a rename gives its
    /// new path), unquoted (`-z`); None on any failure.
    pub fn status_paths(&self, wt: &Path) -> Option<Vec<String>> {
        let out = self.ok(wt, &["-c", "core.quotePath=false", "status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
        let mut entries = out.split('\0').filter(|e| !e.is_empty());
        let mut paths = Vec::new();
        while let Some(e) = entries.next() {
            let renamed = e.as_bytes().iter().take(2).any(|b| matches!(b, b'R' | b'C'));
            if let Some(p) = e.get(3..) {
                paths.push(p.to_string());
            }
            if renamed {
                entries.next(); // the old path
            }
        }
        Some(paths)
    }

    /// Subject and changed paths of the commits `git log` prints for `range` (newest first, at most `max`); None on failure.
    pub fn commits(&self, wt: &Path, max: usize, range: &[&str]) -> Option<Vec<(String, Vec<String>)>> {
        let n = max.to_string();
        let mut args = vec!["-c", "core.quotePath=false", "log", "--name-only", "--format=%x00%s", "-n", &n];
        args.extend(range);
        let out = self.ok(wt, &args)?;
        Some(
            out.split('\0')
                .filter(|c| !c.is_empty())
                .map(|c| {
                    let mut l = c.lines();
                    (l.next().unwrap_or("").to_string(), l.filter(|p| !p.is_empty()).map(String::from).collect())
                })
                .collect(),
        )
    }

    /// Whether `sha` is an ancestor of HEAD.
    pub fn is_ancestor(&self, wt: &Path, sha: &str) -> bool {
        self.run(wt, &["merge-base", "--is-ancestor", sha, "HEAD"]).is_some_and(|r| r.0)
    }

    /// The commits reachable from `sha` and from no remote-tracking branch; None on failure.
    pub fn unpushed(&self, wt: &Path, sha: &str) -> Option<u64> {
        self.ok(wt, &["rev-list", "--count", sha, "--not", "--remotes"])?.trim().parse().ok()
    }

    /// Whether the current branch has an upstream.
    pub fn has_upstream(&self, wt: &Path) -> bool {
        self.run(wt, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]).is_some_and(|r| r.0)
    }

    /// Whether `refs/stash` exists; None when git did not run.
    pub fn has_stash(&self, wt: &Path) -> Option<bool> {
        self.run(wt, &["rev-parse", "-q", "--verify", "refs/stash"]).map(|r| r.0)
    }

    /// Whether any of the (worktree-relative) paths is git-ignored; None on failure. `-v -n` prints one line per path, so
    /// an empty answer is an error (exit 128), and a line not starting with "::" has a matching ignore rule.
    pub fn any_ignored(&self, wt: &Path, paths: &[&str]) -> Option<bool> {
        let mut args = vec!["check-ignore", "-v", "-n", "--"];
        args.extend(paths);
        let (_, out) = self.run(wt, &args)?;
        (!out.is_empty()).then(|| out.lines().any(|l| !l.starts_with("::")))
    }
}

/// Scope identification with a per-path-string cache (section 4 items 1-4).
pub struct Scoper {
    pub git: Git,
    /// The user's home folder (Known Folder in production): no scope is created there.
    pub home: PathBuf,
    cache: Mutex<HashMap<String, Scope>>,
}

impl Scoper {
    pub fn new(git: Git, home: impl Into<PathBuf>) -> Scoper {
        Scoper { git, home: home.into(), cache: Mutex::new(HashMap::new()) }
    }

    /// No scope in the home folder or at a drive root.
    pub fn refused(&self, display: &str) -> bool {
        let fold = crate::search::bigram::normalize;
        Path::new(display).parent().is_none() || fold(display) == fold(&display_path(&self.home.to_string_lossy()))
    }

    /// The scope of a host-supplied path, or None (not Git and no marker, home folder, drive root).
    /// Only found scopes are cached, so a folder that becomes a repository later is picked up.
    pub fn identify(&self, path: &str) -> Option<Scope> {
        if path.is_empty() {
            return None;
        }
        if let Some(s) = self.cache.lock().unwrap().get(path) {
            return Some(s.clone());
        }
        let scope = match self.git.locate(Path::new(path)) {
            Some((top, common)) => {
                let (wt, pr) = (display_path(&top), display_path(&common));
                Scope { project_id: scope_id(&pr), worktree_id: scope_id(&wt), project_path: pr, worktree_path: wt, git: true }
            }
            None => {
                let start = dunce::canonicalize(path).ok()?;
                // a file only: a folder of that name, such as the home `~/.membaton`, is no marker (0003 D5d)
                let dir = start.ancestors().find(|d| d.join(MARKER).is_file())?;
                let wt = display_path(&dir.to_string_lossy());
                // Reading: the marker plays the role of the git common dir, so the two ids differ.
                let pr = format!("{}/{MARKER}", wt.trim_end_matches('/'));
                Scope { project_id: scope_id(&pr), worktree_id: scope_id(&wt), project_path: pr, worktree_path: wt, git: false }
            }
        };
        // Reading: the home/root refusal of item 3 applies to Git worktrees too.
        if self.refused(&scope.worktree_path) {
            return None;
        }
        // also under the worktree's display path, which later lookups (`state`, `branch`) use
        let mut c = self.cache.lock().unwrap();
        c.insert(scope.worktree_path.clone(), scope.clone());
        c.insert(path.to_string(), scope.clone());
        Some(scope)
    }

    /// Current branch and HEAD of a worktree path; `(none)` for a non-Git scope.
    pub fn state(&self, worktree_path: &str) -> GitState {
        self.read(worktree_path, Git::state)
    }

    /// Current branch of a worktree path (`Git::branch`); `(none)` for a non-Git scope.
    pub fn branch(&self, worktree_path: &str) -> GitState {
        self.read(worktree_path, Git::branch)
    }

    fn read(&self, worktree_path: &str, read: fn(&Git, &Path) -> GitState) -> GitState {
        match self.identify(worktree_path) {
            Some(s) if !s.git => GitState::no_git(),
            Some(_) => read(&self.git, Path::new(worktree_path)),
            None => GitState::unknown(),
        }
    }
}

// ---- sessions ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Claude,
    Codex,
}

impl Host {
    pub fn as_str(self) -> &'static str {
        match self {
            Host::Claude => "claude",
            Host::Codex => "codex",
        }
    }
    pub fn parse(s: &str) -> Option<Host> {
        match s {
            "claude" => Some(Host::Claude),
            "codex" => Some(Host::Codex),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub host: Host,
    pub session_id: String,
    pub worktree_id: String,
    pub project_id: String,
    pub cwd: String,
    pub host_pid: Option<i64>,
    pub host_ctime: Option<i64>,
    pub started_ms: i64,
    pub last_seen_ms: i64,
    pub cursor_seq: i64,
    pub served_seq: i64,
    pub hook_seq: i64,
}

const SESSION_COLS: &str = "host, session_id, worktree_id, project_id, cwd, host_pid, host_ctime,
  started_ms, last_seen_ms, cursor_seq, served_seq, hook_seq";

fn session_row(r: &rusqlite::Row) -> rusqlite::Result<Session> {
    let host: String = r.get(0)?;
    Ok(Session {
        host: Host::parse(&host).unwrap_or(Host::Claude),
        session_id: r.get(1)?,
        worktree_id: r.get(2)?,
        project_id: r.get(3)?,
        cwd: r.get(4)?,
        host_pid: r.get(5)?,
        host_ctime: r.get(6)?,
        started_ms: r.get(7)?,
        last_seen_ms: r.get(8)?,
        cursor_seq: r.get(9)?,
        served_seq: r.get(10)?,
        hook_seq: r.get(11)?,
    })
}

pub fn load_session(conn: &Connection, host: Host, session_id: &str) -> rusqlite::Result<Option<Session>> {
    conn.query_row(
        &format!("SELECT {SESSION_COLS} FROM session WHERE host=?1 AND session_id=?2"),
        params![host.as_str(), session_id],
        session_row,
    )
    .optional()
}

/// The display path of a worktree scope row, for running git in the bound worktree.
pub fn worktree_path(conn: &Connection, worktree_id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT display_path FROM scope WHERE id=?1 AND kind='worktree'", [worktree_id], |r| r.get(0))
        .optional()
}

/// A `session_id` is 1 to 256 bytes without control characters (section 15).
pub fn valid_session_id(s: &str) -> bool {
    (1..=256).contains(&s.len()) && !s.chars().any(char::is_control)
}

/// One hook call (section 3 "Common to hook processes"), as the hook process sees it.
pub struct HookCall<'a> {
    pub host: Host,
    pub session_id: &'a str,
    /// The `cwd` of the hook's standard input.
    pub cwd: &'a str,
    /// Claude only: the hook process's `CLAUDE_PROJECT_DIR`.
    pub claude_project_dir: Option<&'a str>,
    /// The host process (pid, creation time).
    pub parent: Option<(i64, i64)>,
    /// The host process is Codex's shared app-server daemon: a stored one is cleared (0004 section 5).
    pub clear_host: bool,
}

#[derive(Debug)]
pub enum RegisterError {
    /// Claude without `CLAUDE_PROJECT_DIR`: not registered; the hook logs it.
    NoProjectDir,
    /// No scope can be created for the anchor path.
    NoScope,
    BadSessionId,
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for RegisterError {
    fn from(e: rusqlite::Error) -> Self {
        RegisterError::Db(e)
    }
}

#[derive(Debug)]
pub struct Registered {
    pub session: Session,
    pub new: bool,
    /// A later hook's `cwd` that is in another project or has no scope: ignored, to be logged.
    pub ignored_cwd: Option<String>,
    /// A new session in a Git scope: the branch read at registration, for its session-start injection.
    pub start_git: Option<GitState>,
}

pub fn upsert_scope(conn: &Connection, s: &Scope, now: i64) -> rusqlite::Result<()> {
    for (id, kind, path) in [(&s.project_id, "project", &s.project_path), (&s.worktree_id, "worktree", &s.worktree_path)] {
        conn.execute(
            "INSERT INTO scope(id, kind, project_id, display_path, last_seen_ms) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET display_path=excluded.display_path, last_seen_ms=excluded.last_seen_ms",
            params![id, kind, s.project_id, path, now],
        )?;
    }
    Ok(())
}

/// Records a scope's rows without a session, as registration does: the memory CLI's folder (0005 spec section 2).
pub fn record_scope(conn: &mut Connection, s: &Scope, w: i64) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = policy::clock(&tx, w)?.now;
    upsert_scope(&tx, s, now)?;
    tx.commit()
}

/// Registers a session (session-start, or a prompt hook for an unknown session) or refreshes a
/// known one. `project_id` is fixed at registration; a later `cwd` in another worktree of the same
/// project moves only `worktree_id`. git runs before the transaction.
/// The registration anchor: `CLAUDE_PROJECT_DIR` for Claude, the hook's `cwd` for Codex.
fn anchor<'a>(call: &HookCall<'a>) -> Result<&'a str, RegisterError> {
    match call.host {
        Host::Claude => call.claude_project_dir.filter(|d| !d.is_empty()).ok_or(RegisterError::NoProjectDir),
        Host::Codex => Ok(call.cwd),
    }
}

/// What `register_prepared` needs from git, obtained without the connection.
pub struct Prepared {
    cwd_scope: Option<Scope>,
    /// For a new session: the anchor's scope, or why there is none.
    base: Option<Result<Scope, RegisterError>>,
    /// For a new session in a Git scope: the branch (`Git::branch`).
    start: Option<GitState>,
}

/// The scope lookups (cached per path) and, when `new`, the branch of the worktree the session will
/// take (section 3: scope and branch only).
pub fn prepare(scoper: &Scoper, call: &HookCall, new: bool) -> Prepared {
    let cwd_scope = scoper.identify(call.cwd);
    if !new {
        return Prepared { cwd_scope, base: None, start: None };
    }
    let base = anchor(call).and_then(|a| scoper.identify(a).ok_or(RegisterError::NoScope));
    let start = base.as_ref().ok().map(|b| cwd_scope.as_ref().filter(|c| c.project_id == b.project_id).unwrap_or(b)).filter(|s| s.git).map(|s| scoper.git.branch(Path::new(&s.worktree_path)));
    Prepared { cwd_scope, base: Some(base), start }
}

pub fn register(conn: &mut Connection, scoper: &Scoper, call: &HookCall, w: i64) -> Result<Registered, RegisterError> {
    register_prepared(conn, scoper, call, prepare(scoper, call, true), w)
}

/// `register` with the scope lookups and start branch from `prepare`, which runs before the
/// connection is taken. A session that was missing at `prepare` but registered meanwhile is updated;
/// one that disappeared meanwhile is prepared again here.
pub fn register_prepared(conn: &mut Connection, scoper: &Scoper, call: &HookCall, pre: Prepared, w: i64) -> Result<Registered, RegisterError> {
    if !valid_session_id(call.session_id) {
        return Err(RegisterError::BadSessionId);
    }
    let existing = load_session(conn, call.host, call.session_id)?;
    let pre = if existing.is_none() && pre.base.is_none() { prepare(scoper, call, true) } else { pre };
    let cwd_scope = pre.cwd_scope;
    match existing {
        Some(s) => {
            let moved = cwd_scope.as_ref().filter(|c| c.project_id == s.project_id);
            let ignored_cwd = moved.is_none().then(|| call.cwd.to_string());
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = policy::clock(&tx, w)?.now;
            let hook_seq = policy::next_seq(&tx)?;
            if let Some(c) = moved {
                upsert_scope(&tx, c, now)?;
            }
            tx.execute(
                "UPDATE session SET worktree_id=?3, cwd=?4, last_seen_ms=?5, hook_seq=?6,
                   host_pid=CASE WHEN ?9 THEN NULL ELSE coalesce(?7, host_pid) END,
                   host_ctime=CASE WHEN ?9 THEN NULL ELSE coalesce(?8, host_ctime) END
                 WHERE host=?1 AND session_id=?2",
                params![
                    call.host.as_str(),
                    call.session_id,
                    moved.map_or(&s.worktree_id, |c| &c.worktree_id),
                    if moved.is_some() { call.cwd } else { &s.cwd },
                    now,
                    hook_seq,
                    call.parent.map(|p| p.0),
                    call.parent.map(|p| p.1),
                    call.clear_host
                ],
            )?;
            let session = load_session(&tx, call.host, call.session_id)?.expect("session row");
            tx.commit()?;
            Ok(Registered { session, new: false, ignored_cwd, start_git: None })
        }
        None => {
            let anchor = anchor(call)?;
            let base = pre.base.expect("prepared for a new session")?;
            let same = cwd_scope.filter(|c| c.project_id == base.project_id);
            let ignored_cwd = same.is_none().then(|| call.cwd.to_string());
            let scope = same.unwrap_or(base);
            let git = pre.start.unwrap_or_else(GitState::no_git);
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = policy::clock(&tx, w)?.now;
            let cursor = policy::max_seq(&tx)?;
            let hook_seq = policy::next_seq(&tx)?;
            upsert_scope(&tx, &scope, now)?;
            tx.execute(
                &format!(
                    "INSERT INTO session({SESSION_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, 0, ?10)"
                ),
                params![
                    call.host.as_str(),
                    call.session_id,
                    scope.worktree_id,
                    scope.project_id,
                    if call.cwd.is_empty() { anchor } else { call.cwd },
                    call.parent.map(|p| p.0),
                    call.parent.map(|p| p.1),
                    now,
                    cursor,
                    hook_seq
                ],
            )?;
            let session = load_session(&tx, call.host, call.session_id)?.expect("session row");
            tx.commit()?;
            Ok(Registered { session, new: true, ignored_cwd, start_git: scope.git.then_some(git) })
        }
    }
}

// ---- binding of MCP calls ----

#[derive(Debug)]
pub enum BindError {
    /// The error value `session_not_registered`.
    SessionNotRegistered,
    /// Neither `X-MemBaton-Host-Process` nor `_meta.sessionId`: the call is rejected.
    NoIdentity,
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for BindError {
    fn from(e: rusqlite::Error) -> Self {
        BindError::Db(e)
    }
}

/// `<pid>.<creation time>;…`, nearest ancestor first, at most 8 pairs. None if malformed.
pub fn parse_host_process(v: &str) -> Option<Vec<(i64, i64)>> {
    let pairs: Vec<(i64, i64)> = v
        .split(';')
        .map(|p| {
            let (a, b) = p.trim().split_once('.')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .collect::<Option<_>>()?;
    (!pairs.is_empty() && pairs.len() <= MAX_HOST_PROCESSES).then_some(pairs)
}

/// Binds an MCP tool call to exactly one session. With the header the Claude rule applies (the
/// nearest live ancestor that a hook registered; among its sessions the largest `hook_seq`),
/// otherwise `_meta.sessionId` selects a Codex session. `alive` checks that a process with this pid
/// still runs and has this creation time.
pub fn bind(
    conn: &Connection,
    host_process: Option<&str>,
    meta_session_id: Option<&str>,
    alive: &dyn Fn(i64, i64) -> bool,
) -> Result<Session, BindError> {
    if let Some(h) = host_process {
        let pairs = parse_host_process(h).ok_or(BindError::SessionNotRegistered)?;
        for (pid, ctime) in pairs {
            let s = conn
                .query_row(
                    &format!(
                        "SELECT {SESSION_COLS} FROM session WHERE host='claude' AND host_pid=?1 AND host_ctime=?2
                         ORDER BY hook_seq DESC LIMIT 1"
                    ),
                    params![pid, ctime],
                    session_row,
                )
                .optional()?;
            if let Some(s) = s.filter(|_| alive(pid, ctime)) {
                return Ok(s);
            }
        }
        return Err(BindError::SessionNotRegistered);
    }
    let sid = meta_session_id.ok_or(BindError::NoIdentity)?;
    load_session(conn, Host::Codex, sid)?.ok_or(BindError::SessionNotRegistered)
}

