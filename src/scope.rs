//! Work scope identification and session binding (spec section 4).
//! Inputs that come from the host or the OS (the hook's `CLAUDE_PROJECT_DIR`, the helper's process
//! list, process liveness, the home folder, the git path) are parameters.

use crate::{policy, redact, sanitize};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

pub const GIT_TIMEOUT: Duration = Duration::from_secs(2);
pub const UNKNOWN_BRANCH: &str = "(unknown)";
pub const NO_GIT_BRANCH: &str = "(none)";
/// The non-Git scope marker, looked up in the path and its parents.
pub const MARKER: &str = ".membaton";
/// At most this many (pid, creation time) pairs are read from `X-MemBaton-Host-Process`.
pub const MAX_HOST_PROCESSES: usize = 8;

pub fn sha256_hex(data: &[u8]) -> String {
    sha256(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// The 32 raw bytes of a SHA-256 (what a range reference stores, P8d4).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Stored form of a path: dunce (no `\\?` prefix), `/` separators, uppercase drive letter. The characters stay as the file
/// system has them, so that the path opens; only `scope_id` composes them.
pub fn display_path(path: &str) -> String {
    let p = dunce::canonicalize(path).unwrap_or_else(|_| dunce::simplified(Path::new(path)).to_path_buf());
    let mut s = p.to_string_lossy().replace('\\', "/");
    if s.len() > 3 && s.ends_with('/') {
        s.pop();
    }
    if s.as_bytes().get(1) == Some(&b':') && s.as_bytes()[0].is_ascii_alphabetic() {
        s[..1].make_ascii_uppercase();
    }
    s
}

/// Scope ID: the first 16 bytes of SHA-256 (32 hex characters) of the NFC, case-folded stored form.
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

/// What `Git::locate` found for a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    /// `(--show-toplevel, --git-common-dir)` as absolute paths.
    Repo(String, String),
    /// git answered "not a git repository", or there is no git: the marker lookup decides.
    NotRepo,
    /// git did not answer (past its limit, `safe.directory` or any other error, malformed output).
    NoAnswer,
}

/// One finished git call.
struct Ran {
    code: Option<i32>,
    out: String,
    err: String,
    /// Read to its end (no cap, no descendant holding the pipe); otherwise `out` is its whole records and git printed more.
    complete: bool,
}

/// U131: whether the path may not be answered by `stop`: a `.git` (file or folder, readable or not) lies between `start` and `stop`
/// (`stop` excluded), which git skips when it cannot read it, or this cannot be told: a path that does not resolve, a `stop` that is not
/// proven to be an ancestor, a `.git` whose state cannot be read. Stat calls only; all of it is one no-answer, never leave to a parent.
fn skipped_git(start: &Path, stop: &Path) -> bool {
    let (Ok(start), Ok(stop)) = (dunce::canonicalize(start), dunce::canonicalize(stop)) else { return true };
    let held = |a: &Path| a.join(".git").symlink_metadata().map_or_else(|e| e.kind() != std::io::ErrorKind::NotFound, |_| true);
    !start.starts_with(&stop) || start.ancestors().take_while(|a| *a != stop).any(held)
}

/// The variables that point git at a repository, a working tree or its stores (U134); none is inherited by a git child.
const REPO_VARS: [&str; 6] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES"];

/// git's stdout cap (0016 spec 3).
pub const GIT_OUTPUT_CAP: usize = 256 * 1024;

/// Output cut short ends at its last whole record: the last NUL or newline, neither of which occurs inside a UTF-8 sequence.
pub fn whole_records(b: &[u8]) -> &[u8] {
    b.iter().rposition(|&c| c == 0 || c == b'\n').map_or(&[], |i| &b[..=i])
}

/// The paths of `git status --porcelain=v1 -z`: a rename or copy gives its new path, and only with its old path after it.
pub fn parse_status(out: &str) -> Vec<String> {
    let mut entries = out.split('\0').filter(|e| !e.is_empty());
    let mut paths = Vec::new();
    while let Some(e) = entries.next() {
        let renamed = e.as_bytes().iter().take(2).any(|b| matches!(b, b'R' | b'C'));
        // a pair cut after its new path is not a whole record
        if renamed && entries.next().is_none() {
            break;
        }
        if let Some(p) = e.get(3..) {
            paths.push(p.to_string());
        }
    }
    paths
}

/// Subject and changed paths of each commit.
pub type Commits = Vec<(String, Vec<String>)>;

/// Subject and paths of each commit of `git log --name-only --format=%x00%s`.
pub fn parse_log(out: &str) -> Commits {
    out.split('\0')
        .filter(|c| !c.is_empty())
        .map(|c| {
            let mut l = c.lines();
            (l.next().unwrap_or("").to_string(), l.filter(|p| !p.is_empty()).map(String::from).collect())
        })
        .collect()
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
        self.exec(dir, args, false).ok().flatten().map(|o| (o.code == Some(0), o.out))
    }

    /// One git call: Err when it did not start, None when it ran past the limit (its tree is ended) or its job could not
    /// be set up. `locate` runs it with `LC_ALL=C` and stderr captured (its first 4 KiB); every other call drops stderr.
    /// stdout is capped at 256 KiB; output not read to its end keeps only its whole records (0016 spec 3).
    fn exec(&self, dir: &Path, args: &[&str], locate: bool) -> std::io::Result<Option<Ran>> {
        use crate::proc::{self, Kind, Opts, Pipe};
        let started = std::time::Instant::now();
        let mut limit = self.timeout;
        let mut cmd = Command::new(&self.path);
        // U134: this child alone ignores a repository location it inherited; the folder it is given decides (ordinary configuration and trust stay)
        for var in REPO_VARS {
            cmd.env_remove(var);
        }
        cmd.args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=NUL", "--no-optional-locks", "-C"]).arg(dir);
        if locate {
            cmd.env("LC_ALL", "C");
        } else if let Some(parent) = dir.parent() {
            // U131: a read of a known worktree root stops at that folder: a damaged checkout never answers with an enclosing repository's
            // facts. Set on this child alone (replacing any inherited value). A root that is not absolute gets no answer.
            match parent.to_str() {
                Some(p) if dir.is_absolute() && !p.contains(';') => cmd.env("GIT_CEILING_DIRECTORIES", p),
                // a parent the variable cannot hold (`;` is its separator, and Windows' `join_paths` would quote it for nobody to read): git's own
                // discovery must first find this very folder as a top (its trust checks included), and the read is then fixed to its own `.git`;
                // the two share the one time allowance of the read
                _ if dir.is_absolute() && self.is_top(dir) => {
                    limit = self.timeout.saturating_sub(started.elapsed());
                    cmd.arg("--git-dir=.git")
                }
                _ => return Ok(None),
            };
        } else if !dir.has_root() {
            return Ok(None);
        }
        if limit.is_zero() {
            return Ok(None);
        }
        cmd.args(args);
        let o = Opts { stdout: Pipe::Read(GIT_OUTPUT_CAP), stderr: if locate { Pipe::Read(4096) } else { Pipe::Null }, ..Opts::new(Kind::Owned, limit) };
        let out = match proc::run(&mut cmd, o) {
            Ok(o) => o,
            Err(proc::Error::Spawn(e)) => return Err(e),
            Err(proc::Error::Job { .. }) => return Ok(None),
        };
        let Some(status) = out.status else { return Ok(None) };
        let text = if out.complete { &out.stdout[..] } else { whole_records(&out.stdout) };
        let lossy = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        Ok(Some(Ran { code: status.code(), out: lossy(text), err: lossy(&out.stderr), complete: out.complete }))
    }

    /// Whether git, by its own discovery and trust checks, finds `dir` itself as the top of a checkout, never an enclosing one.
    fn is_top(&self, dir: &Path) -> bool {
        let Located::Repo(top, _) = self.locate(dir) else { return false };
        matches!((dunce::canonicalize(top), dunce::canonicalize(dir)), (Ok(a), Ok(b)) if a == b)
    }

    /// A call that exited with 0.
    fn ok_ran(&self, dir: &Path, args: &[&str]) -> Option<Ran> {
        self.exec(dir, args, false).ok().flatten().filter(|r| r.code == Some(0))
    }

    fn ok(&self, dir: &Path, args: &[&str]) -> Option<String> {
        self.ok_ran(dir, args).map(|r| r.out)
    }

    /// Where `path` stands (spec 2.1): only git's own "not a git repository" answer, or no git at all (an empty
    /// path, or one naming no program), is `NotRepo`; a timeout, any other error and malformed output are `NoAnswer`.
    pub fn locate(&self, path: &Path) -> Located {
        self.locate_ran(path).0
    }

    /// `locate`, and whether git itself ran and answered (false: no git at all, so a `.git` found later was never judged by it).
    fn locate_ran(&self, path: &Path) -> (Located, bool) {
        if self.path.as_os_str().is_empty() {
            return (Located::NotRepo, false);
        }
        let ran = match self.exec(path, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"], true) {
            Ok(Some(r)) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Located::NotRepo, false),
            _ => return (Located::NoAnswer, true),
        };
        let found = match ran.code {
            Some(0) => {
                let mut l = ran.out.lines().map(str::trim);
                // exactly two non-empty lines: anything more is malformed output
                match (l.next(), l.next(), l.next()) {
                    (Some(top), Some(common), None) if !top.is_empty() && !common.is_empty() => Located::Repo(top.into(), common.into()),
                    _ => Located::NoAnswer,
                }
            }
            Some(128) if ran.err.starts_with("fatal: not a git repository") => Located::NotRepo,
            _ => Located::NoAnswer,
        };
        (found, true)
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
    /// new path), unquoted (`-z`), and whether git's output was read whole (false: it holds more than these); None on any failure.
    pub fn status_paths(&self, wt: &Path) -> Option<(Vec<String>, bool)> {
        let r = self.ok_ran(wt, &["-c", "core.quotePath=false", "status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
        Some((parse_status(&r.out), r.complete))
    }

    /// Subject and changed paths of the commits `git log` prints for `range` (newest first, at most `max`), and whether
    /// git's output was read whole; None on failure.
    pub fn commits(&self, wt: &Path, max: usize, range: &[&str]) -> Option<(Commits, bool)> {
        let n = max.to_string();
        let mut args = vec!["-c", "core.quotePath=false", "log", "--name-only", "--format=%x00%s", "-n", &n];
        args.extend(range);
        let r = self.ok_ran(wt, &args)?;
        Some((parse_log(&r.out), r.complete))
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
    /// Tests only: a lookup of this exact path string panics inside the lookup, as a failed thread spawn would.
    #[doc(hidden)]
    pub panic_at: Option<String>,
    cache: Mutex<Cache>,
}

/// git gave no answer for a path (spec 2.1): no scope for this call, nothing cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoAnswer;

/// Per path string: the generation of the last applied lookup and its scope (None after a removal). Every lookup
/// takes the next generation when it starts; a result older than the entry's is dropped (spec 2.2). A removal's entry
/// is kept only while a lookup is in flight: once none is, no older result can arrive, so those entries go.
#[derive(Default)]
struct Cache {
    generation: u64,
    in_flight: usize,
    /// The tick asked to clear the found entries while a lookup was in flight: the last one to end clears them.
    clear: bool,
    entries: HashMap<String, (u64, Option<Scope>)>,
}

/// One lookup in flight: dropping it, on return or unwind, ends the lookup and, for the last one, drops the removals.
struct InFlight<'a>(&'a Mutex<Cache>);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let mut c = self.0.lock().unwrap_or_else(|e| e.into_inner());
        c.in_flight -= 1;
        if c.in_flight == 0 {
            if std::mem::take(&mut c.clear) {
                c.entries.clear();
            } else {
                c.entries.retain(|_, e| e.1.is_some());
            }
        }
    }
}

impl Scoper {
    pub fn new(git: Git, home: impl Into<PathBuf>) -> Scoper {
        Scoper { git, home: home.into(), panic_at: None, cache: Mutex::default() }
    }

    /// No scope in the home folder or at a drive root.
    pub fn refused(&self, display: &str) -> bool {
        let fold = crate::search::bigram::normalize;
        Path::new(display).parent().is_none() || fold(display) == fold(&display_path(&self.home.to_string_lossy()))
    }

    /// The cached scope of a host-supplied path, looked up when none is cached; None when there is none (not Git and
    /// no marker, home folder, drive root) or git did not answer. Only found scopes are served from the cache.
    pub fn identify(&self, path: &str) -> Option<Scope> {
        self.lookup(path, false).ok().flatten()
    }

    /// A fresh lookup (spec 2.2: a new session's registration, a memory command): its result replaces the path's
    /// cache entry; "none" and no answer remove it.
    pub fn fresh(&self, path: &str) -> Result<Option<Scope>, NoAnswer> {
        self.lookup(path, true)
    }

    fn lookup(&self, path: &str, fresh: bool) -> Result<Option<Scope>, NoAnswer> {
        if path.is_empty() {
            return Ok(None);
        }
        let (generation, _in_flight) = {
            let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if !fresh && let Some((_, Some(s))) = c.entries.get(path) {
                return Ok(Some(s.clone()));
            }
            c.generation += 1;
            c.in_flight += 1;
            (c.generation, InFlight(&self.cache))
        };
        let found = self.find(path);
        {
            let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            let mut apply = |key: &str, v: Option<Scope>| {
                if c.entries.get(key).is_none_or(|e| e.0 < generation) {
                    c.entries.insert(key.to_string(), (generation, v));
                }
            };
            match &found {
                // also under the worktree's display path, which later lookups (`state`, `branch`) use
                Ok(Some(s)) => {
                    apply(&s.worktree_path, Some(s.clone()));
                    apply(path, Some(s.clone()));
                }
                _ => apply(path, None),
            }
        } // the lock ends here, before `_in_flight` drops and locks again
        found
    }

    /// Clears the found entries (0016 P0 row 7, the hourly tick): at once when no lookup is in flight, else when the last
    /// one ends, so in-flight lookups keep their generation rule.
    pub fn clear_found(&self) {
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if c.in_flight == 0 {
            c.entries.clear();
        } else {
            c.clear = true;
        }
    }

    /// The number of cache entries (tests: removals are not kept once no lookup is in flight).
    #[doc(hidden)]
    pub fn cache_len(&self) -> usize {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).entries.len()
    }

    fn find(&self, path: &str) -> Result<Option<Scope>, NoAnswer> {
        if self.panic_at.as_deref() == Some(path) {
            panic!("injected lookup panic");
        }
        let (located, git_ran) = self.git.locate_ran(Path::new(path));
        let scope = match located {
            // U131: a `.git` between the path and the found root is one git could not read, so the root is an enclosing repository's
            Located::Repo(top, _) if skipped_git(Path::new(path), Path::new(&top)) => return Err(NoAnswer),
            Located::Repo(top, common) => {
                let (wt, pr) = (display_path(&top), display_path(&common));
                Scope { project_id: scope_id(&pr), worktree_id: scope_id(&wt), project_path: pr, worktree_path: wt, git: true }
            }
            Located::NoAnswer => return Err(NoAnswer),
            Located::NotRepo => {
                let Ok(start) = dunce::canonicalize(path) else { return Ok(None) };
                // a file only: a folder of that name, such as the home `~/.membaton`, is no marker (0003 D5d)
                let Some(dir) = start.ancestors().find(|d| d.join(MARKER).is_file()) else { return Ok(None) };
                // U131: the same for an unreadable checkout between the path and the marker
                if git_ran && skipped_git(&start, dir) {
                    return Err(NoAnswer);
                }
                let wt = display_path(&dir.to_string_lossy());
                // Reading: the marker plays the role of the git common dir, so the two ids differ.
                let pr = format!("{}/{MARKER}", wt.trim_end_matches('/'));
                Scope { project_id: scope_id(&pr), worktree_id: scope_id(&wt), project_path: pr, worktree_path: wt, git: false }
            }
        };
        // Reading: the home/root refusal of item 3 applies to Git worktrees too.
        Ok((!self.refused(&scope.worktree_path)).then_some(scope))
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
    /// git did not answer for the anchor path (spec 2.1): not registered now; a later hook registers the session.
    NoAnswer,
    BadSessionId,
    /// `register_prepared`: the session disappeared after the caller's check, so it needs a new session's lookups,
    /// which run without the connection: prepare it as new and call again.
    Unprepared,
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
    /// The session moved to another worktree with this hook.
    pub moved: bool,
    /// A later hook's `cwd` that is in another project or has no scope: ignored, to be logged.
    pub ignored_cwd: Option<String>,
    /// A new session in a Git scope: the branch read at registration, for its session-start injection.
    pub start_git: Option<GitState>,
    /// A new session that the worktree's default (U120) switched off at its registration.
    pub defaulted: bool,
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

/// The scope lookups and, when `new`, the branch of the worktree the session will take (section 3: scope and
/// branch only). A known session's `cwd` uses the cache; a new session looks up afresh, once per distinct path
/// string (spec 2.2).
pub fn prepare(scoper: &Scoper, call: &HookCall, new: bool) -> Prepared {
    if !new {
        return Prepared { cwd_scope: scoper.identify(call.cwd), base: None, start: None };
    }
    let anchor = anchor(call);
    let found = anchor.as_ref().ok().map(|a| scoper.fresh(a));
    let cwd_scope = match (&anchor, &found) {
        (Ok(a), Some(f)) if *a == call.cwd => f.clone().ok().flatten(),
        _ => scoper.fresh(call.cwd).ok().flatten(),
    };
    let base = anchor.and_then(|_| match found {
        Some(Ok(Some(s))) => Ok(s),
        Some(Err(NoAnswer)) => Err(RegisterError::NoAnswer),
        _ => Err(RegisterError::NoScope),
    });
    let start = base.as_ref().ok().map(|b| cwd_scope.as_ref().filter(|c| c.project_id == b.project_id).unwrap_or(b)).filter(|s| s.git).map(|s| scoper.git.branch(Path::new(&s.worktree_path)));
    Prepared { cwd_scope, base: Some(base), start }
}

pub fn register(conn: &mut Connection, scoper: &Scoper, call: &HookCall, w: i64) -> Result<Registered, RegisterError> {
    register_prepared(conn, call, prepare(scoper, call, true), w)
}

/// `register` with the scope lookups and start branch from `prepare`, which runs before the
/// connection is taken. A session that was missing at `prepare` but registered meanwhile is updated;
/// one that disappeared meanwhile gives `Unprepared`: the caller releases the connection, prepares it as new and
/// calls again, so git never runs with the connection held (U25).
pub fn register_prepared(conn: &mut Connection, call: &HookCall, pre: Prepared, w: i64) -> Result<Registered, RegisterError> {
    if !valid_session_id(call.session_id) {
        return Err(RegisterError::BadSessionId);
    }
    let existing = load_session(conn, call.host, call.session_id)?;
    if existing.is_none() && pre.base.is_none() {
        return Err(RegisterError::Unprepared);
    }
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
                    // idle time is measured with the machine's clock (0046 spec 3)
                    w,
                    hook_seq,
                    call.parent.map(|p| p.0),
                    call.parent.map(|p| p.1),
                    call.clear_host
                ],
            )?;
            // a session that really moves to another worktree leaves its work behind (0051 spec 1.1) and has seen, been served and is owed nothing
            // of a handoff document there (0028 spec 4): the revisions it holds were another worktree's
            let left = moved.is_some_and(|c| c.worktree_id != s.worktree_id);
            if left {
                // and the choice of its work there is still to be made (0061 spec 1.6)
                tx.execute(
                    "UPDATE session SET work_id=NULL, doc_seen=0, doc_served=0, doc_owed=0, came_seq=?3, chose_seq=NULL WHERE host=?1 AND session_id=?2",
                    params![call.host.as_str(), call.session_id, hook_seq],
                )?;
            }
            let session = load_session(&tx, call.host, call.session_id)?.expect("session row");
            tx.commit()?;
            Ok(Registered { session, new: false, moved: left, ignored_cwd, start_git: None, defaulted: false })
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
                    "INSERT INTO session({SESSION_COLS}, came_seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?11, ?9, 0, ?10, ?10)"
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
                    hook_seq,
                    w
                ],
            )?;
            // U120: the host's default of this worktree applies at the first registration only, in the same transaction
            let defaulted = crate::exclusion::default_on(&tx, call.host.as_str(), &scope.worktree_id)? && crate::exclusion::mark(&tx, call.host.as_str(), call.session_id)?;
            let session = load_session(&tx, call.host, call.session_id)?.expect("session row");
            tx.commit()?;
            Ok(Registered { session, new: true, moved: false, ignored_cwd, start_git: scope.git.then_some(git), defaulted })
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

/// The statement of [`bind`] for a host process (`?1` pid, `?2` creation time), pinned so a test can read its plan.
pub fn bind_sql() -> String {
    format!("SELECT {SESSION_COLS} FROM session WHERE host='claude' AND host_pid=?1 AND host_ctime=?2 ORDER BY hook_seq DESC LIMIT 1")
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
            let s = conn.query_row(&bind_sql(), params![pid, ctime], session_row).optional()?;
            if let Some(s) = s.filter(|_| alive(pid, ctime)) {
                return Ok(s);
            }
        }
        return Err(BindError::SessionNotRegistered);
    }
    let sid = meta_session_id.ok_or(BindError::NoIdentity)?;
    load_session(conn, Host::Codex, sid)?.ok_or(BindError::SessionNotRegistered)
}

