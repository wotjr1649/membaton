//! Session memory exclusion (0017 session-exclusion.md, U120): one place for the marker, the digest and the first-line command.
//! A session switched off stays off for the rest of its host/session lifetime; nothing here turns it back on.

use crate::core::Core;
use crate::evidence::{self, Origin};
use crate::scope::{self, Host};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::{Path, PathBuf};

/// Domain separation: the digest of a session is never the digest of anything else MemBaton hashes.
const DOMAIN: &str = "membaton-session-off-v1";
/// The first physical line of a prompt that switches the session off, after trimming (0017 session-exclusion.md).
pub const COMMANDS: [&str; 2] = ["이번에는 기억 없이", "memory off"];

/// The user-only notice of the first confirmed switch.
pub const ACK: &str = "MemBaton memory is off for the rest of this session: nothing is injected, read or written, and earlier work of this session that was not yet summarized is not saved. Start a new session to use memory again.";
/// The user-only notice while the daemon has not confirmed the switch; no memory is injected meanwhile.
pub const UNCONFIRMED: &str = "MemBaton could not confirm that memory is off for this session. It injects no memory and asks again at each hook. If this repeats, run `membaton daemon stop` and send the command again, or start a new session.";
/// The fixed, content-free refusal of every memory tool of an excluded session.
pub const DENIED: &str = "memory_off: MemBaton memory is off for this session; no memory tool is available in it.";

/// The full SHA-256 of host and session id under this decision's domain.
pub fn digest(host: Host, session_id: &str) -> String {
    digest_of(host.as_str(), session_id)
}

fn digest_of(host: &str, session_id: &str) -> String {
    scope::sha256_hex(format!("{DOMAIN}\0{host}\0{session_id}").as_bytes())
}

pub(crate) fn key(host: &str, session_id: &str) -> String {
    key_of(&digest_of(host, session_id))
}

fn key_of(digest: &str) -> String {
    format!("exclude_session_{digest}")
}

fn marked(conn: &Connection, digest: &str) -> rusqlite::Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM meta WHERE k=?1", [key_of(digest)], |_| Ok(())).optional()?.is_some())
}

/// The worktree default of a host for new sessions (CLI `memory <host> exclude|normal`).
pub fn default_key(host: &str, worktree_id: &str) -> String {
    format!("exclude_default_{host}_{worktree_id}")
}

/// Whether the first physical line of a prompt, trimmed (LF and CRLF alike), is exactly one of the commands.
pub fn is_command(prompt: &str) -> bool {
    let first = prompt.split('\n').next().unwrap_or("").trim();
    COMMANDS.contains(&first)
}

/// The local, content-free marker the hook writes before it contacts the daemon: only the digest names it.
pub fn marker_path(home: &Path, host: Host, session_id: &str) -> PathBuf {
    marker_of(home, host.as_str(), session_id)
}

fn marker_of(home: &Path, host: &str, session_id: &str) -> PathBuf {
    marker_at(home, &digest_of(host, session_id))
}

fn marker_at(home: &Path, digest: &str) -> PathBuf {
    home.join("state").join(format!("session-off-{digest}"))
}

/// The marker that records that the user was shown the acknowledgement.
pub fn ack_path(home: &Path, host: Host, session_id: &str) -> PathBuf {
    home.join("state").join(format!("session-off-{}.ack", digest(host, session_id)))
}

/// What the file system says about a marker: a lookup that fails for any reason but "not there" is `Unknown`, never `Absent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    Absent,
    Present,
    Unknown,
}

/// A marker is a regular, empty file (what the hook writes). Anything else at its path (content, a folder, a link) is no marker and is
/// never touched: the state is not known.
pub fn local(path: &Path) -> Local {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.len() == 0 => Local::Present,
        Ok(_) => Local::Unknown,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Local::Absent,
        Err(_) => Local::Unknown,
    }
}

/// The state of a session as the daemon finds it. `Unsure` (a marker that cannot be looked at) is treated as off by every gate, so
/// nothing is dispatched, served or read, but it is never recorded: a mistaken switch cannot be undone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Normal,
    Off,
    Unsure,
}

/// The daemon's own record (one primary-key lookup), else the marker the hook left on disk (one `stat`), which the daemon adopts at
/// once and atomically, at the clock `w` of whoever looks: it records the exclusion and cancels the session's work, so a request that failed after the marker was
/// written is honored by a running or restarted daemon before any next hook. Never a scan.
pub fn state(conn: &Connection, home: &Path, host: &str, session_id: &str, w: i64) -> rusqlite::Result<State> {
    if is_marked(conn, host, session_id)? {
        return Ok(State::Off);
    }
    match local(&marker_of(home, host, session_id)) {
        Local::Absent => Ok(State::Normal),
        Local::Unknown => Ok(State::Unsure),
        Local::Present => {
            // a savepoint works on a plain connection (it opens and commits its own transaction) and inside one: both statements or neither
            conn.execute_batch("SAVEPOINT exclusion_adopt")?;
            let done = mark(conn, host, session_id).and_then(|_| cancel(conn, host, session_id, w));
            match done {
                Ok(()) => conn.execute_batch("RELEASE exclusion_adopt")?,
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK TO exclusion_adopt; RELEASE exclusion_adopt");
                    return Err(e);
                }
            }
            Ok(State::Off)
        }
    }
}

/// Whether every gate must hold back: off, or not sure.
pub fn is_off(conn: &Connection, home: &Path, host: &str, session_id: &str, w: i64) -> rusqlite::Result<bool> {
    Ok(state(conn, home, host, session_id, w)? != State::Normal)
}

/// The daemon's own record alone (inside the serving transactions, after `is_off` has looked at the disk).
pub fn is_marked(conn: &Connection, host: &str, session_id: &str) -> rusqlite::Result<bool> {
    marked(conn, &digest_of(host, session_id))
}

/// The meta key of a session first seen inside a conversation (its position never restarts before the end of its file): a digest
/// under its own domain, so no raw session id is kept.
pub fn mid_key(host: &str, session_id: &str) -> String {
    format!("summary_mid_{}", scope::sha256_hex(format!("membaton-session-mid-v1\0{host}\0{session_id}").as_bytes()))
}

/// The meta key of the session's last Stop that matched no row (0091): the identity's digest and the Stop's sequence, under a digest of its own.
pub fn stop_key(host: &str, session_id: &str) -> String {
    format!("stop_miss_{}", scope::sha256_hex(format!("membaton-stop-miss-v1\0{host}\0{session_id}").as_bytes()))
}

/// How the session was first seen inside a conversation: `Some("fork")` for a host-identified fork, `Some("mid")` for any other (resume,
/// compaction, a late prompt), `None` for a conversation that began here (one primary-key lookup).
pub fn mid_kind(conn: &Connection, host: &str, session_id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT v FROM meta WHERE k=?1", [mid_key(host, session_id)], |r| r.get(0)).optional()
}

/// Whether a session is switched off, read-only: the direct digest, else its local marker (one `stat`); nothing is adopted or recorded for it.
/// The session a copy names, and doctor's count of documents withheld by an unknown state, use it.
pub fn peek(conn: &Connection, home: &Path, host: &str, original: &str) -> rusqlite::Result<State> {
    if is_marked(conn, host, original)? {
        return Ok(State::Off);
    }
    Ok(marker_state(home, &digest_of(host, original)))
}

/// What the local marker of another session says (one `stat`): never adopted, never recorded.
fn marker_state(home: &Path, digest: &str) -> State {
    match local(&marker_at(home, digest)) {
        Local::Present => State::Off,
        Local::Absent => State::Normal,
        Local::Unknown => State::Unsure,
    }
}

/// U218, U248: the judgment of a Claude session whose transcript holds a lineage record that gives `ids`. A listed session that is switched
/// off (its digest, else its local marker) switches this one off for good at once, whatever the `via`, and that is all that is recorded: the
/// ids are compared with markers only, never stored, logged or queried elsewhere. `Unsure` when a marker cannot be looked at and none of the
/// others is off: nothing is recorded. Each id costs one digest lookup under a short lock of its own and at most one `stat` outside it, so a very
/// long list is bounded and the connection is never held across the file system.
pub fn inherit(core: &Core, host: Host, session_id: &str, ids: &[String], w: i64) -> rusqlite::Result<State> {
    let state = inherit_state(core, host, ids)?;
    if state == State::Off {
        turn_off_bound(core, host.as_str(), session_id, None, w)?;
    }
    Ok(state)
}

/// What `inherit` concludes from the ids, recording nothing: a caller that read them from a file it may have to abandon records the exclusion
/// itself, over the binding it judged (`turn_off_if`).
pub fn inherit_state(core: &Core, host: Host, ids: &[String]) -> rusqlite::Result<State> {
    named_state(core, &ids.iter().map(|id| digest(host, id)).collect::<Vec<_>>())
}

/// `inherit_state` of sessions known only by the [digest]s that name their markers.
pub(crate) fn named_state(core: &Core, digests: &[String]) -> rusqlite::Result<State> {
    let mut unsure = false;
    for d in digests {
        let known = marked(&core.conn(), d)?;
        match if known { State::Off } else { marker_state(&core.summarizer.home, d) } {
            State::Off => return Ok(State::Off),
            State::Unsure => unsure = true,
            State::Normal => {}
        }
    }
    Ok(if unsure { State::Unsure } else { State::Normal })
}

/// The most distinct sessions a judgment keeps of its lineage records; with more it does not continue (summarizer-runs.md, Source judgment).
const NAMED_MAX: usize = 64;

/// The sessions a judgment's lineage records named, in daemon memory only and as the digests that name their markers, never as ids.
#[derive(Debug, Clone, Default)]
pub(crate) struct Named {
    pub(crate) digests: Vec<String>,
    /// More than [NAMED_MAX] distinct ones were named: the list is not whole.
    pub(crate) over: bool,
}

impl Named {
    pub(crate) fn add(&mut self, host: Host, ids: &[String]) {
        for d in ids.iter().map(|id| digest(host, id)) {
            if self.digests.contains(&d) {
                continue;
            }
            if self.digests.len() == NAMED_MAX {
                self.over = true;
                return;
            }
            self.digests.push(d);
        }
    }
}

/// What this process knows of a Codex session's first record: the file it read it from and, when it proved nothing yet, the length at which
/// it was read. Never stored: a restart, another file at the path or a changed binding judges the header afresh.
pub struct Seen {
    path: String,
    ident: (u32, u64),
    len: u64,
    resolved: bool,
}

/// The file a session's first header is read from: its stored path, or (nothing stored) the path its latest registration offered to the
/// quote check before the file existed (U116, `cand` = that registration's `hook_seq`), or else the path its open turn row was taken on.
#[derive(Clone)]
pub(crate) struct Binding {
    pub(crate) path: String,
    pub(crate) cand: Option<i64>,
}

fn binding_of(core: &Core, conn: &Connection, host: &'static str, session_id: &str) -> rusqlite::Result<Option<Binding>> {
    let row: Option<(Option<String>, i64)> = conn
        .query_row("SELECT transcript_path, hook_seq FROM session WHERE host=?1 AND session_id=?2", params![host, session_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(match row {
        Some((Some(path), _)) => Some(Binding { path, cand: None }),
        // as U116 allows a quote check to use it: this registration is the latest, offered exactly this path, and no other session offers or
        // stores it; a path another session claims is never opened for this one
        Some((None, seq)) => match core.summarizer.candidates.get(host, session_id, seq) {
            Some(path) if core.summarizer.candidates.holds(host, session_id, seq, &path) && !evidence::path_taken(conn, host, session_id, &path)? => Some(Binding { path, cand: Some(seq) }),
            Some(_) => None,
            // no offer (a restart forgot it): the one source the stand-in check reads too (0022), when it accepts one
            None => crate::summarizer::turn::null_source(conn, host, session_id)?.map(|path| Binding { path, cand: Some(seq) }),
        },
        None => None,
    })
}

/// Whether the session still stands bound as the conclusion was read (path stored, or the same registration's offer unchanged), judged on
/// `conn`: inside the write transaction that records the conclusion.
pub(crate) fn binding_holds(core: &Core, conn: &Connection, host: &'static str, session_id: &str, b: &Binding) -> rusqlite::Result<bool> {
    Ok(binding_of(core, conn, host, session_id)?.is_some_and(|n| n.path == b.path && n.cand == b.cand))
}

/// The session's state, judged before anything of it is served, read or sent (a hook, a pending run after a restart, a tool call): its
/// marker first (adopted when only the disk has it, uncertain held back), and only for a Codex session still normal its own first header.
/// U120: a copy of a session that is switched off (the direct digest or the original's marker, never anything else of the original) is
/// switched off at once, and a copy of any session is a fork for good (no read of what it inherited, no quote of its file). The header of
/// the stored, current path is one bounded read outside the lock, kept in this process only: read again after a restart, for another
/// file at the path, or when a header that proved nothing could have grown; the binding is looked at again after the read.
/// `Unsure`: the marker or the original's marker cannot be looked at, so nothing is served or sent now and nothing is recorded.
pub fn attribute(core: &Core, host: Host, session_id: &str, w: i64) -> rusqlite::Result<State> {
    Ok(judge(core, host, session_id, w)?.0)
}

/// `attribute`, and the binding it judged on (the path, and the registration it stood under): none when the session has no stored path and no
/// source for one, or when the binding did not hold after the file was read. A caller that goes on to read the same file of a session with no
/// stored path (the stand-in check of a turn, 0022) reads exactly this one, and asks `binding_holds` again where it writes.
pub(crate) fn judge(core: &Core, host: Host, session_id: &str, w: i64) -> rusqlite::Result<(State, Option<Binding>)> {
    judge_within(core, host, session_id, None, w)
}

/// Whether a gate must hold back this session, when its first header may be read only within `left` bytes (the catch-up of a start):
/// a header that does not fit decides nothing and holds the session back.
pub(crate) fn gate_within(core: &Core, host: Host, session_id: &str, left: &mut u64, w: i64) -> rusqlite::Result<bool> {
    Ok(judge_within(core, host, session_id, Some(left), w)?.0 != State::Normal)
}

fn judge_within(core: &Core, host: Host, session_id: &str, left: Option<&mut u64>, w: i64) -> rusqlite::Result<(State, Option<Binding>)> {
    let (h, home) = (host.as_str(), &core.summarizer.home);
    let bound = {
        let conn = core.conn();
        match state(&conn, home, h, session_id, w)? {
            State::Normal => {}
            s => return Ok((s, None)),
        }
        binding_of(core, &conn, h, session_id)?
    };
    if host != Host::Codex {
        return Ok((State::Normal, bound));
    }
    let memo = (h, session_id.to_string());
    let heads = || core.summarizer.heads.lock().unwrap_or_else(|e| e.into_inner());
    let Some(bound) = bound else { return Ok((State::Normal, None)) };
    let normal = |b: &Binding| Ok((State::Normal, Some(b.clone())));
    let path = bound.path.as_str();
    let Some((ident, len)) = evidence::file_state(Path::new(path)) else {
        heads().remove(&memo);
        return normal(&bound);
    };
    if heads().get(&memo).is_some_and(|s| s.path == path && s.ident == ident && (s.resolved || s.len == len)) {
        return normal(&bound);
    }
    core.summarizer.probe(&format!("header {session_id}"));
    let max = left.as_ref().map_or(evidence::HEADER_MAX, |l| evidence::HEADER_MAX.min(**l));
    let (origin, read, bytes) = evidence::codex_origin(Path::new(path), session_id, max);
    if let Some(l) = left {
        *l -= bytes.min(*l);
        // cut short by the budget: unproven would be a conclusion drawn from part of the line
        if origin == Origin::Unproven && max < evidence::HEADER_MAX && len > max {
            return Ok((State::Unsure, None));
        }
    }
    // the binding after the read: a path that moved, or a file that was not the one looked at, decides nothing
    if read.is_some_and(|r| r != ident) || !binding_holds(core, &core.conn(), h, session_id, &bound)? {
        return Ok((State::Normal, None));
    }
    let seen = |resolved| Seen { path: path.to_string(), ident, len, resolved };
    match origin {
        Origin::Unproven => {
            heads().insert(memo, seen(false));
            normal(&bound)
        }
        Origin::Own => {
            heads().insert(memo, seen(true));
            normal(&bound)
        }
        Origin::Copy(original) => {
            let known = match original {
                Some(o) => peek(&core.conn(), home, h, &o)?,
                None => State::Normal,
            };
            match known {
                State::Unsure => {
                    crate::summarizer::mark_copy(core, host, session_id, &bound)?;
                    Ok((State::Unsure, None))
                }
                State::Off => Ok(if turn_off_bound(core, h, session_id, Some(&bound), w)? { (State::Off, None) } else { (State::Normal, None) }),
                State::Normal => {
                    crate::summarizer::mark_copy(core, host, session_id, &bound)?;
                    heads().insert(memo, seen(true));
                    normal(&bound)
                }
            }
        }
    }
}

/// Whether a gate must hold back this session (off, or not sure).
pub fn gate(core: &Core, host: Host, session_id: &str, w: i64) -> rusqlite::Result<bool> {
    Ok(attribute(core, host, session_id, w)? != State::Normal)
}

/// Whether new sessions of `host` in this worktree start excluded.
pub fn default_on(conn: &Connection, host: &str, worktree_id: &str) -> rusqlite::Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM meta WHERE k=?1", [default_key(host, worktree_id)], |_| Ok(())).optional()?.is_some())
}

/// Records the exclusion; true when it is new. The caller's transaction also cancels the session's work (`turn_off`).
pub(crate) fn mark(conn: &Connection, host: &str, session_id: &str) -> rusqlite::Result<bool> {
    Ok(conn.execute("INSERT OR IGNORE INTO meta(k, v) VALUES (?1, '1')", params![key(host, session_id)])? == 1)
}

/// The durable switch, in one transaction (so serialized with every other storage operation): the marker, then the
/// session's unsummarized work, outstanding retries, open-turn state, receipts and unsent delivery rows are cancelled. Memory
/// already written stays. A call already dispatched cannot be recalled; its result is dropped by `finish`.
pub fn turn_off(core: &Core, host: &'static str, session_id: &str) -> rusqlite::Result<()> {
    turn_off_at(core, host, session_id, crate::policy::wall_ms())
}

#[doc(hidden)]
pub fn turn_off_at(core: &Core, host: &'static str, session_id: &str, w: i64) -> rusqlite::Result<()> {
    turn_off_bound(core, host, session_id, None, w).map(drop)
}

/// `turn_off` by a hook that carries the switch. `process`, a Claude hook's, is taken from every other session that holds it in the
/// same transaction, so that no tool call of the excluded session reaches an earlier session of its process (0046 spec 6); that
/// session's next hook records it again.
pub fn turn_off_by_hook(core: &Core, host: &'static str, session_id: &str, process: Option<(i64, i64)>, w: i64) -> rusqlite::Result<()> {
    turn_off_if(core, host, session_id, &|tx| {
        if let Some((pid, ctime)) = process {
            tx.execute("UPDATE session SET host_pid=NULL, host_ctime=NULL WHERE host=?1 AND host_pid=?2 AND host_ctime=?3 AND session_id<>?4", params![host, pid, ctime, session_id])?;
        }
        Ok(true)
    }, w)
    .map(drop)
}

/// `turn_off` for a conclusion drawn from the file of `bound` (a copy's first header): nothing is recorded, here under the write lock,
/// unless the session still stands bound to it. False when it does not.
fn turn_off_bound(core: &Core, host: &'static str, session_id: &str, bound: Option<&Binding>, w: i64) -> rusqlite::Result<bool> {
    turn_off_if(core, host, session_id, &|tx| bound.map_or(Ok(true), |b| binding_holds(core, tx, host, session_id, b)), w)
}

/// `turn_off` for a conclusion drawn from something that can have changed since it was read: nothing is recorded, here under the write lock,
/// unless `holds` says, on the transaction, that it still stands. False when it does not.
pub(crate) fn turn_off_if(core: &Core, host: &'static str, session_id: &str, holds: &dyn Fn(&Connection) -> rusqlite::Result<bool>, w: i64) -> rusqlite::Result<bool> {
    {
        let mut conn = core.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !holds(&tx)? {
            return Ok(false);
        }
        mark(&tx, host, session_id)?;
        cancel(&tx, host, session_id, w)?;
        tx.commit()?;
    }
    core.summarizer.forget(host, session_id);
    Ok(true)
}

/// Clears what the summarizer and the ledger hold for the session; the row itself stays (the Claude binding needs it).
fn cancel(tx: &Connection, host: &str, session_id: &str, w: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE session SET legacy=0, pending_ms=NULL, retry_ms=NULL, retry_reason=NULL, turn_open=0, handoff=0, fails=0,
           summary_item=0, hold_reason=NULL, hold_record_sha=NULL, hold_settings_sha=NULL,
           wait_id=NULL, wait_reason=NULL, wait_ack_id=NULL
         WHERE host=?1 AND session_id=?2",
        params![host, session_id],
    )?;
    tx.execute("DELETE FROM meta WHERE k IN (?1, ?2)", [format!("summary_open_{host}_{session_id}"), stop_key(host, session_id)])?;
    // the digest of its turns (0022) goes with the rest, in this transaction
    crate::summarizer::turn::forget(tx, host, session_id)?;
    // the goal and items it wrote leave every handoff document (0028 spec 1)
    crate::handoff::exclude(tx, host, session_id, w)?;
    // and the items its summaries stored (0041 spec 6)
    crate::policy::leave_summaries(tx, host, session_id, w)?;
    tx.execute("UPDATE delivery SET state='withdrawn' WHERE host=?1 AND session_id=?2 AND state IN ('pending', 'missed')", params![host, session_id])?;
    Ok(())
}
