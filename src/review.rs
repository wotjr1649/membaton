//! 0017 P5: the tick's review of standing decisions (spec 6): the once-set `age` flag and the per-worktree `drift` flag.
//!
//! Both only label: nothing is retired, changed or deleted here. File and process state is read without the database connection held
//! (the rows are read first, the files checked, and a short write transaction then revalidates the HEAD, the worktree and every row
//! before it applies anything). Git runs only here in the tick, once or twice per live worktree and never in a hook.

use crate::core::Core;
use crate::inject::cut;
use crate::policy::{self, ms, standing_event};
use crate::redact::{self, Opts};
use crate::scope;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::HashMap;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

/// Rows given an age flag in one write transaction, so it stays short; batches repeat until none is due.
const AGE_BATCH: usize = 200;
/// Standing rows read, checked and applied together.
const CHUNK: usize = 50;
/// The stored path of a drift flag.
const DETAIL_CHARS: usize = 200;
const REPARSE_POINT: u32 = 0x400;

/// What the files say about one standing row's paths in one worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Every checked path exists.
    Found,
    /// A path was not found (the first one), and every other path could be judged.
    Missing(String),
    /// A path was not found (the first one), which is evidence, but another path could not be judged: the review of the row is not complete.
    MissingIncomplete(String),
    /// No path was missing, but one could not be judged (a link, an unreadable part): no evidence either way.
    Unknown,
}

/// The age and drift review of one tick, after a prune that ran.
pub fn run(core: &Core, w: i64) -> rusqlite::Result<()> {
    run_with(core, w, &|| {})
}

/// `run` with a call between the files read and the HEAD read again, so a test can move the HEAD while the files are being checked.
pub fn run_with(core: &Core, w: i64, between: &dyn Fn()) -> rusqlite::Result<()> {
    age(core, w)?;
    drift(core, w, between)
}

/// A project's live standing rows whose last verification is `:cutoff` or older and that have no `age` flag: one range of `standing_order` (project,
/// standing, verified), so what is read is bounded by the rows due, never by the project's other decisions or by the other projects.
pub const AGE_DUE_SQL: &str = "SELECT m.id FROM memory m INDEXED BY standing_order
     WHERE m.project_id = ?1 AND m.standing = 1 AND m.kind = 'decision' AND m.state = 'active' AND m.verified_ms <= ?2
       AND NOT EXISTS (SELECT 1 FROM decision_flag f WHERE f.memory_id = m.id AND f.kind = 'age') ORDER BY m.verified_ms, m.seq LIMIT ?3";

/// The projects after `after`, one page of `PROJECT_PAGE` (the `scope` rows are few: one per project).
const PROJECTS_SQL: &str = "SELECT id FROM scope WHERE kind = 'project' AND id > ?1 ORDER BY id LIMIT ?2";
const PROJECT_PAGE: i64 = 200;

/// Sets each live standing row's `age` flag once when its last verification is `inject.stale.standing_review_after` old, with one
/// `flagged` event: project by project (a read finds the due rows, a short write transaction of at most `AGE_BATCH` rows sets them,
/// repeated until none is due), so there is no ceiling per tick and no scan of other projects' decisions. Nothing is set, and no clock
/// state is written, while a jump is pending or the clock is far from the high-water mark. A revision is a new row without the flag.
fn age(core: &Core, w: i64) -> rusqlite::Result<()> {
    let mut after = String::new();
    loop {
        let (page, cutoff) = {
            let conn = core.conn();
            let Some(now) = policy::peek_now(&conn, w)? else { return Ok(()) };
            let page: Vec<String> = conn.prepare_cached(PROJECTS_SQL)?.query_map(params![after, PROJECT_PAGE], |r| r.get(0))?.collect::<Result<_, _>>()?;
            (page, now.saturating_sub(ms(core.settings.stale_standing_review_after)))
        };
        let Some(last) = page.last().cloned() else { return Ok(()) };
        for project in &page {
            while due(core, project, cutoff)? && age_batch(core, w, project)? == AGE_BATCH {}
        }
        after = last;
    }
}

fn due(core: &Core, project: &str, cutoff: i64) -> rusqlite::Result<bool> {
    let conn = core.conn();
    let found = conn.prepare_cached(AGE_DUE_SQL)?.query_map(params![project, cutoff, 1], |r| r.get::<_, i64>(0))?.next().transpose()?;
    Ok(found.is_some())
}

fn age_batch(core: &Core, w: i64, project: &str) -> rusqlite::Result<usize> {
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(now) = policy::peek_now(&tx, w)? else { return Ok(0) };
    let cutoff = now.saturating_sub(ms(core.settings.stale_standing_review_after));
    let ids: Vec<i64> = tx.prepare_cached(AGE_DUE_SQL)?.query_map(params![project, cutoff, AGE_BATCH as i64], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for id in &ids {
        tx.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms) VALUES (?1, 'age', '', ?2)", params![id, now])?;
        standing_event(&tx, project, *id, "flagged", now)?;
    }
    tx.commit()?;
    Ok(ids.len())
}

#[cfg(debug_assertions)]
thread_local! {
    static GIT_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Debug builds count the Git reads this thread's drift review made, so a test can assert that a project without candidate rows costs none.
pub fn git_reads() -> u64 {
    #[cfg(debug_assertions)]
    return GIT_READS.with(std::cell::Cell::get);
    #[cfg(not(debug_assertions))]
    0
}

/// The worktree's real HEAD now, read with Git outside the database; None when it cannot be read (no evidence).
fn head_of(core: &Core, worktree: &str) -> rusqlite::Result<Option<String>> {
    #[cfg(debug_assertions)]
    GIT_READS.with(|c| c.set(c.get() + 1));
    Ok(core.worktree_git(worktree)?.head_sha)
}

/// A live standing row that names paths: its id and its path tokens.
type Candidate = (i64, Vec<String>);

/// The project's live standing rows that name relative paths, read once per tick whatever the number of worktrees. A database error is
/// an error, never an empty answer; a row that a revision, retirement or purge took meanwhile is simply not a candidate. None while the
/// clock rule forbids the review.
fn candidates(core: &Core, project: &str, w: i64) -> rusqlite::Result<Option<Vec<Candidate>>> {
    let conn = core.conn();
    // no clock rule is run here: a pending jump or a far clock skips the review and writes nothing
    let Some(now) = policy::peek_now(&conn, w)? else { return Ok(None) };
    let mut one = conn.prepare_cached("SELECT title || ' ' || body FROM memory WHERE id = ?1 AND project_id = ?2 AND standing = 1 AND state = 'active'")?;
    let mut out = Vec::new();
    for id in policy::standing_ids(&conn, project, now)? {
        if let Some(text) = one.query_row(params![id, project], |r| r.get::<_, String>(0)).optional()? {
            let tokens = path_tokens(&text);
            if !tokens.is_empty() {
                out.push((id, tokens));
            }
        }
    }
    Ok(Some(out))
}

/// At a new HEAD of a live worktree checks the relative paths named by the project's live standing decisions in that worktree. The
/// HEAD is the worktree's real one, read with Git at tick time outside the database (never the value a Stop stored, which lags with no
/// Stop, with summaries off or across sessions). A project with no candidate row costs no Git read and its worktrees are not marked
/// reviewed, so a row written later is checked at the HEAD already there. A failed read is no evidence: the worktree waits for the
/// next tick. The stored root must be a plain folder under plain ancestors before Git or the files are read, and again before the
/// second Git read. The files are checked, the HEAD is read again and the worktree's sessions are judged live again, and only then is
/// the result applied. A completed check is remembered with its HEAD and rows; the memory is dropped before anything is applied and
/// written back only when every row was judged.
fn drift(core: &Core, w: i64, between: &dyn Fn()) -> rusqlite::Result<()> {
    let mut per_project: HashMap<String, Vec<Candidate>> = HashMap::new();
    for (project, worktree) in crate::summarizer::live_worktrees(core, w)? {
        if !per_project.contains_key(&project) {
            let Some(c) = candidates(core, &project, w)? else { return Ok(()) };
            per_project.insert(project.clone(), c);
        }
        let cands = &per_project[&project];
        if cands.is_empty() {
            continue;
        }
        let Some(root) = scope::worktree_path(&core.conn(), &worktree)? else { continue };
        // a stored root that a link now redirects, or that cannot be judged, is given to neither Git nor the file checks
        if !plain_root(Path::new(&root)) {
            continue;
        }
        let Some(head) = head_of(core, &worktree)? else { continue };
        let seen = Seen { head: head.clone(), rows: cands.iter().map(|c| c.0).collect() };
        if core.drift_seen.lock().unwrap_or_else(|e| e.into_inner()).get(&worktree) == Some(&seen) {
            continue;
        }
        // from here a flag may change for another HEAD, so the earlier completion no longer describes the flags: it is dropped first
        core.drift_seen.lock().unwrap_or_else(|e| e.into_inner()).remove(&worktree);
        // the files, with no connection held
        let verdicts: Vec<(i64, Verdict)> = cands.iter().map(|(id, tokens)| (*id, check(Path::new(&root), tokens))).collect();
        between();
        // the root again before the second Git read: a link put in while the files were read must not hand Git another tree
        if !plain_root(Path::new(&root)) {
            continue;
        }
        let unchanged = head_of(core, &worktree)?.as_deref() == Some(head.as_str());
        if !unchanged || !crate::summarizer::worktree_is_live(core, &project, &worktree, w)? {
            continue;
        }
        let guard = Guard { project: &project, worktree: &worktree, root: &root };
        let mut whole = true;
        for chunk in verdicts.chunks(CHUNK) {
            match apply(core, &guard, chunk, w)? {
                Applied::Complete => {}
                Applied::Partial => whole = false,
                Applied::Refused => {
                    whole = false;
                    break;
                }
            }
        }
        // only a complete check ends the work at this HEAD, and only for the rows it covered: a row that was replaced, added or
        // judged without evidence is checked again at the next tick, on the same HEAD
        if whole {
            core.drift_seen.lock().unwrap_or_else(|e| e.into_inner()).insert(worktree, seen);
        }
    }
    Ok(())
}

/// What a completed drift check of a worktree covered: its HEAD and the standing rows it checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub head: String,
    pub rows: Vec<i64>,
}

/// How far `apply` got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// Every verdict was a judgment of a row that is still live: nothing is left to check at this HEAD.
    Complete,
    /// Written for what could be, but a row was replaced or purged meanwhile or a path could not be judged.
    Partial,
    /// The worktree, its scope or the clock did not allow it: nothing was written.
    Refused,
}

/// What a drift result must still match in the database when it is applied.
pub struct Guard<'a> {
    pub project: &'a str,
    pub worktree: &'a str,
    pub root: &'a str,
}

/// Applies verdicts in one immediate transaction after revalidating that a session of the project is still registered in the worktree,
/// the worktree's path and each row (still the project's active standing row, which a revision, retirement or purge ends).
/// `Refused` when the worktree changed or a jump is pending: nothing is applied and it is checked again at the next tick. A drift flag
/// is set (and the row's first one raises a `flagged` event) by a missing path, cleared (the last one raising `unflagged`) when every
/// path is found; no evidence changes nothing. Only `Complete` means every row was judged: a row that is gone, a verdict without
/// evidence or a missing path beside a path that could not be judged (the flag stands, the review is not done) leaves the check `Partial`.
pub fn apply(core: &Core, g: &Guard, verdicts: &[(i64, Verdict)], w: i64) -> rusqlite::Result<Applied> {
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(now) = policy::peek_now(&tx, w)? else { return tx.commit().map(|()| Applied::Refused) };
    let current: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM session WHERE project_id = ?1 AND worktree_id = ?2)
            AND EXISTS(SELECT 1 FROM scope WHERE id = ?2 AND kind = 'worktree' AND display_path = ?3)",
        params![g.project, g.worktree, g.root],
        |r| r.get(0),
    )?;
    if !current {
        return tx.commit().map(|()| Applied::Refused);
    }
    let mut complete = true;
    for (id, v) in verdicts {
        let live: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM memory WHERE id = ?1 AND project_id = ?2 AND kind = 'decision' AND standing = 1 AND state = 'active' AND expires_ms > ?3)",
            params![id, g.project, now],
            |r| r.get(0),
        )?;
        if !live {
            complete = false;
            continue;
        }
        match v {
            Verdict::Missing(path) | Verdict::MissingIncomplete(path) => {
                if matches!(v, Verdict::MissingIncomplete(_)) {
                    complete = false;
                }
                let detail = cut(&redact::redact(path, &Opts { entropy: false, daemon_token: Some(&core.token) }), DETAIL_CHARS);
                let set = tx.execute(
                    "INSERT OR IGNORE INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'drift', ?2, ?3, ?4)",
                    params![id, g.worktree, now, detail],
                )?;
                if set > 0 && drift_flags(&tx, *id)? == 1 {
                    standing_event(&tx, g.project, *id, "flagged", now)?;
                }
            }
            Verdict::Found => {
                let cleared = tx.execute("DELETE FROM decision_flag WHERE memory_id = ?1 AND kind = 'drift' AND worktree_id = ?2", params![id, g.worktree])?;
                if cleared > 0 && drift_flags(&tx, *id)? == 0 {
                    standing_event(&tx, g.project, *id, "unflagged", now)?;
                }
            }
            Verdict::Unknown => complete = false,
        }
    }
    tx.commit().map(|()| if complete { Applied::Complete } else { Applied::Partial })
}

fn drift_flags(conn: &Connection, id: i64) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM decision_flag WHERE memory_id = ?1 AND kind = 'drift'", [id], |r| r.get(0))
}

/// The relative path tokens of a text (the summarizer's path form: a separator, an extension, no `://`), without `..` segments, absolute
/// or drive forms and characters Windows reads specially; each as its `/` form, each once. Every eligible token is kept: the text is a stored
/// decision, already bounded by the write limits, so none is cut off and a missing later path can never be hidden by earlier found ones.
pub fn path_tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tok in text.split_whitespace() {
        let Some((_, path)) = crate::summarizer::path_form(tok) else { continue };
        let ok = !path.starts_with('/')
            && path.split('/').all(|seg| {
                seg != ".."
                    && !seg.ends_with(['.', ' '])
                    || seg == "."
            })
            && !path.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c));
        if ok && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

#[cfg(debug_assertions)]
thread_local! {
    static DENIED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Debug builds, tests only: on this thread the metadata read of each of these paths (`/` form, any case) fails with `PermissionDenied`
/// until the returned guard drops, so the error branch of the review is exercised with no change to any real permission.
#[cfg(debug_assertions)]
pub fn deny_metadata(paths: &[&str]) -> DenyGuard {
    DENIED.with(|d| *d.borrow_mut() = paths.iter().map(|p| p.replace('\\', "/").to_lowercase()).collect());
    DenyGuard
}

#[cfg(debug_assertions)]
pub struct DenyGuard;

#[cfg(debug_assertions)]
impl Drop for DenyGuard {
    fn drop(&mut self) {
        DENIED.with(|d| d.borrow_mut().clear());
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static TRACE: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// Debug builds, tests only: starts recording, on this thread, the paths whose metadata the review reads (`/` form, lower case).
#[cfg(debug_assertions)]
pub fn trace_metadata() {
    TRACE.with(|t| *t.borrow_mut() = Some(Vec::new()));
}

/// Debug builds, tests only: the paths recorded since `trace_metadata`, in the order they were read; recording stops.
#[cfg(debug_assertions)]
pub fn take_metadata_trace() -> Vec<String> {
    TRACE.with(|t| t.borrow_mut().take().unwrap_or_default())
}

/// The metadata of a path itself, never of what a link points to.
fn meta(p: &Path) -> std::io::Result<std::fs::Metadata> {
    #[cfg(debug_assertions)]
    TRACE.with(|t| {
        if let Some(v) = t.borrow_mut().as_mut() {
            v.push(p.to_string_lossy().replace('\\', "/").to_lowercase());
        }
    });
    #[cfg(debug_assertions)]
    if DENIED.with(|d| d.borrow().contains(&p.to_string_lossy().replace('\\', "/").to_lowercase())) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    std::fs::symlink_metadata(p)
}

fn is_link(m: &std::fs::Metadata) -> bool {
    m.file_type().is_symlink() || m.file_attributes() & REPARSE_POINT != 0
}

/// Whether the stored worktree root is the folder it was stored as: every ancestor from the drive root down and the root itself is a plain
/// folder, no reparse point (a link put in above it after the scope was stored would hand the checks, and Git, another tree) and
/// each can be judged. The scope's path was canonical when it was stored, so a link anywhere above is a later change.
pub fn plain_root(root: &Path) -> bool {
    // in filesystem order, from the volume down to the root: nothing nested is touched through a link found above it
    let mut path: Vec<&Path> = root.ancestors().filter(|a| !a.as_os_str().is_empty()).collect();
    path.reverse();
    path.into_iter().all(|a| matches!(meta(a), Ok(m) if m.is_dir() && !is_link(&m)))
}

/// Checks each path below `root` one segment at a time without following a link: a missing segment (or a file where a folder must be) is
/// `Missing`; a reparse point, a root that cannot be judged, or any other error is no evidence.
pub fn check(root: &Path, tokens: &[String]) -> Verdict {
    if !plain_root(root) {
        return Verdict::Unknown;
    }
    let (mut missing, mut unknown) = (None, false);
    'token: for t in tokens {
        let parts: Vec<&str> = t.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
        let mut cur = root.to_path_buf();
        for (i, seg) in parts.iter().enumerate() {
            cur.push(seg);
            match meta(&cur) {
                Ok(m) if is_link(&m) => {
                    unknown = true;
                    continue 'token;
                }
                Ok(m) if i + 1 < parts.len() && !m.is_dir() => {
                    missing.get_or_insert_with(|| t.clone());
                    continue 'token;
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    missing.get_or_insert_with(|| t.clone());
                    continue 'token;
                }
                Err(_) => {
                    unknown = true;
                    continue 'token;
                }
            }
        }
    }
    match (missing, unknown) {
        (Some(p), false) => Verdict::Missing(p),
        (Some(p), true) => Verdict::MissingIncomplete(p),
        (None, true) => Verdict::Unknown,
        (None, false) => Verdict::Found,
    }
}
