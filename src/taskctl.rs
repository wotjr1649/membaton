//! Task controls and selective delivery of the daemon side (0017 task-continuity sections 2 and 3, U122 P8d2). One module, one transaction
//! of the prompt hook: it applies the typed control the hook CLI sent (never prompt text), answers with fixed notices that carry task
//! numbers only, and names the head to serve. Selection lives in `session.task_id` (a positive task; NULL none; a negative value is
//! "new work" and holds the highest sequence at the switch, so nothing older is an input of the new work) and `session.task_epoch` (the
//! hook generation of the last change). A request carrying the host's own identity is applied once (a digest in `meta`, kept until the session is removed); one without
//! it never changes a task by name. See `artifacts/0017/p8d2-storage-note.md`.

use crate::control::{Action, Control, Target};
use crate::policy::{self, Row};
use crate::scope::Session;
use rusqlite::{Connection, OptionalExtension, params};

pub const NOT_FOUND: &str = "MemBaton: no open task with that number or name in this worktree; nothing changed.";
pub const AMBIGUOUS: &str = "MemBaton: that name matches more than one open task; nothing changed. Use a task number.";
pub const NO_ROOM: &str = "MemBaton: the task state does not fit this message; nothing was selected. Ask again.";
pub const BAD_CONTROL: &str = "MemBaton: that task command is not complete; nothing changed.";
pub const NOTHING_OPEN: &str = "MemBaton: there is no open task in this worktree to continue.";
/// The recheck found the pending summary finished and no task open (it is carried as the worktree's finished work).
pub const FINISHED_ARRIVED: &str = "MemBaton: the pending summary arrived finished; there is no open task in this worktree.";
pub const PENDING: &str = "MemBaton: no finished handoff is available yet; one summary is still being written. It is checked once at your next message.";
pub const SEVERAL_PENDING: &str = "MemBaton: no finished handoff is available yet and more than one summary is pending; nothing was selected.";
pub const NEW_WORK: &str = "MemBaton: new work. No earlier task is carried into it.";
pub const NO_ROOM_ANSWER: &str = "MemBaton: the answer to that task command does not fit this message; nothing was shown. Ask again.";
pub const COUNT_OMITTED: &str = "The count of earlier versions did not fit.";
pub const NO_ENTRY: &str = "MemBaton: that is not an available checkpoint entry of this task; nothing was shown.";
pub const NO_PREVIOUS: &str = "MemBaton: there is no earlier session in this worktree to analyze.";
pub const BAD_NAME: &str = "MemBaton: that name cannot be used; nothing changed.";
pub const GROUP_FIRST: &str = "MemBaton: both tasks are already in different groups; ungroup one first. Nothing changed.";
pub const SAME_TASK: &str = "MemBaton: a task cannot be grouped with itself; nothing changed.";
pub const USE_NUMBER: &str = "MemBaton: without a request identity a task is changed only by its number (for example T3); nothing changed.";
pub const STAY: &str = "MemBaton: that task is neither grouped nor selected; nothing changed.";

/// Rows of a list page and of a question.
pub const PAGE: usize = 8;
pub const ASK: usize = 5;
const LABEL: usize = 40;
/// The related tasks a list line names.
const RELATED: i64 = 3;
/// Sources compared per page when the one pending summary is looked for; every source is compared, never a sample.
const SOURCES: i64 = 100;

/// An open task of this worktree and the exact head it holds.
#[derive(Debug, Clone)]
pub struct Open {
    pub task: i64,
    pub head: i64,
    pub head_seq: i64,
    /// The full label: the explicit name, else the head's goal.
    pub label: String,
    pub group: Option<i64>,
}

/// What a control or the next prompt asks the answer to carry.
#[derive(Debug, Default)]
pub struct Out {
    /// A fixed user-only text with task numbers at most.
    pub notice: Option<String>,
    /// Data for the model: a list or a question, stored text only inside the data envelope.
    pub lines: Vec<String>,
    /// What the data block is, for its delivery row: `list` (never sent again), `choose` (a generic question, asked again while it is
    /// still open) or `ambig` (the matches of one name; never asked again as a generic list).
    pub source: &'static str,
    /// The head whose state is served now.
    pub serve: Option<Serve>,
    /// A checkpoint was due: a valid resume or selection, a "continue", or the one look of a pending-handoff recheck (injection.md, Outcome codes).
    pub due: bool,
    /// Why the control itself left no checkpoint to serve, when the control knows (the closed codes of `inject::NONE_CODES`); the serving
    /// answer adds the budget and eligibility results it alone sees.
    pub code: Option<&'static str>,
    /// A continue with no open task found the worktree's newest eligible checkpoint finished and live and carries it as its own block (0026 item
    /// 11, U232): selects nothing and opens nothing. The serving answer reads it again and falls back to `code` when it cannot be placed whole.
    pub finished: bool,
    /// A pending-summary answer (or the one look at one) is this answer: it has precedence, so a finished block missed earlier waits for a later
    /// prompt and nothing of it is sent beside it (0026 item 11).
    pub pending: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Serve {
    pub task: i64,
    pub head: i64,
    /// An analysis: read-only, no selection and no receipt.
    pub read_only: bool,
}

fn note(s: impl Into<String>) -> Out {
    Out { notice: Some(s.into()), ..Out::default() }
}

/// `note` of a due request that has no checkpoint to serve, with the reason.
fn none(s: impl Into<String>, code: &'static str) -> Out {
    Out { notice: Some(s.into()), code: Some(code), ..Out::default() }
}

fn label_of(l: &str) -> String {
    crate::inject::cut(&l.replace('\n', " "), LABEL)
}

/// The most recorded items and the most characters of each that one entry detail shows.
const DETAIL_ITEMS: usize = 5;
const DETAIL_CHARS: usize = 200;

const OPEN_SQL: &str = "t.id, m.id, m.seq, coalesce(t.name, m.title), t.group_id";
/// An open task and its exact active protected head, judged by the head's own project and worktree (a task has none of its own).
/// The tables meet in `policy::TASK_HEAD_ON`.
const OPEN_WHERE: &str = "m.project_id = ?1 AND m.worktree_id = ?2 AND m.state = 'active' AND t.closed_ms IS NULL";
/// The protected rows of a worktree in their order, from the one index of its active checkpoints; each meets its task by primary key.
/// `CROSS JOIN` keeps the order, so the forced index is always the one in use.
fn held(tail: &str) -> String {
    // the index is partitioned by the expression `expires_ms = <held>`: naming it skips every ordinary row of the worktree
    format!(
        "FROM memory m INDEXED BY memory_ckpt_worktree CROSS JOIN task t ON {} WHERE {OPEN_WHERE} AND (m.expires_ms = {h}) = 1 AND m.expires_ms = {h}{tail}",
        policy::TASK_HEAD_ON,
        h = policy::HELD_SQL
    )
}
fn by_task(tail: &str) -> String {
    format!("FROM task t JOIN memory m ON {} WHERE {OPEN_WHERE} AND m.expires_ms = {}{tail}", policy::TASK_HEAD_ON, policy::HELD_SQL)
}

fn open_row(r: &rusqlite::Row) -> rusqlite::Result<Open> {
    Ok(Open { task: r.get(0)?, head: r.get(1)?, head_seq: r.get(2)?, label: r.get(3)?, group: r.get(4)? })
}

/// The open task `task` of this project and worktree, with its exact active head.
pub fn open_task(conn: &Connection, ses: &Session, task: i64) -> rusqlite::Result<Option<Open>> {
    conn.query_row(&format!("SELECT {OPEN_SQL} {}", by_task(" AND t.id = ?3")), params![ses.project_id, ses.worktree_id, task], open_row).optional()
}

/// The open tasks of this worktree by task number, highest first, `limit` of them below `before`: a stable order a list continues in.
fn open_page(conn: &Connection, ses: &Session, before: Option<i64>, limit: i64) -> rusqlite::Result<Vec<Open>> {
    let mut st = conn.prepare_cached(&format!("SELECT {OPEN_SQL} {}", held(" AND t.id < ?3 ORDER BY t.id DESC LIMIT ?4")))?;
    st.query_map(params![ses.project_id, ses.worktree_id, before.unwrap_or(i64::MAX), limit], open_row)?.collect()
}

/// The newest open tasks by their heads' work (`occurred_ms`, then `seq`), from the ordered index of protected rows.
fn open_newest(conn: &Connection, ses: &Session, limit: i64) -> rusqlite::Result<Vec<Open>> {
    let mut st = conn.prepare_cached(&format!("SELECT {OPEN_SQL} {}", held(" ORDER BY m.occurred_ms DESC, m.seq DESC LIMIT ?3")))?;
    st.query_map(params![ses.project_id, ses.worktree_id, limit], open_row)?.collect()
}

/// How many open tasks there are, below task number `before` when given (the index entries and the tasks' primary keys, no body).
pub fn open_count(conn: &Connection, ses: &Session, before: Option<i64>) -> rusqlite::Result<i64> {
    conn.query_row(
        &format!("SELECT count(*) {}", held(" AND t.id < ?3")),
        params![ses.project_id, ses.worktree_id, before.unwrap_or(i64::MAX)],
        |r| r.get(0),
    )
}

/// The other open tasks of a group: always from the store, never from a window of recent ones.
fn related(conn: &Connection, ses: &Session, group: i64, except: i64) -> rusqlite::Result<Vec<i64>> {
    let mut st = conn.prepare_cached(&format!("SELECT t.id {}", held(" AND t.group_id = ?3 AND t.id <> ?4 ORDER BY t.id DESC LIMIT ?5")))?;
    st.query_map(params![ses.project_id, ses.worktree_id, group, except, RELATED], |r| r.get(0))?.collect()
}

/// The start index: the newest open tasks (their short labels) and how many open tasks there are in all.
pub fn index(conn: &Connection, ses: &Session, n: usize) -> rusqlite::Result<(Vec<String>, usize)> {
    let rows = open_newest(conn, ses, n as i64)?;
    let total = if rows.len() < n { rows.len() as i64 } else { open_count(conn, ses, None)? };
    Ok((rows.iter().map(|o| format!("- T{} {}", o.task, label_of(&o.label))).collect(), total as usize))
}

enum Found {
    One(Open),
    None,
    /// Up to `ASK` of the matches and how many there are.
    Many(Vec<Open>, usize),
}

fn resolve(conn: &Connection, ses: &Session, t: &Target) -> rusqlite::Result<Found> {
    Ok(match t {
        Target::Task(n) => open_task(conn, ses, *n)?.map_or(Found::None, Found::One),
        Target::Name(name) => {
            // every open task is compared exactly (the same normalization as a goal, by word for an ASCII and Hangul label, U132), in one pass over the worktree's protected rows (each
            // read once, in index order); only the ASK highest-numbered matches a question shows are kept
            let want = policy::norm_goal(name);
            let (mut hits, mut count): (Vec<Open>, usize) = (Vec::new(), 0);
            let mut st = conn.prepare_cached(&format!("SELECT {OPEN_SQL} {}", held("")))?;
            let mut rows = st.query(params![ses.project_id, ses.worktree_id])?;
            while let Some(r) = rows.next()? {
                let o = open_row(r)?;
                if policy::same_name(&o.label, &want) {
                    count += 1;
                    hits.push(o);
                    hits.sort_by_key(|h| std::cmp::Reverse(h.task));
                    hits.truncate(ASK);
                }
            }
            match count {
                0 => Found::None,
                1 => Found::One(hits.remove(0)),
                n => Found::Many(hits, n),
            }
        }
    })
}

/// A single resolved open task, or the answer that says why not.
fn one(conn: &Connection, ses: &Session, t: &Target) -> rusqlite::Result<Result<Open, Out>> {
    Ok(match resolve(conn, ses, t)? {
        Found::One(o) => Ok(o),
        Found::None => Err(none(NOT_FOUND, "no_checkpoint")),
        Found::Many(m, n) => Err(Out { notice: Some(AMBIGUOUS.into()), lines: question(&m, n as i64), source: "ambig", code: Some("no_selection"), ..Out::default() }),
    })
}

/// The selection of a session: its task and the generation of the last change.
pub fn selection(conn: &Connection, ses: &Session) -> rusqlite::Result<(Option<i64>, i64)> {
    conn.query_row("SELECT task_id, task_epoch FROM session WHERE host = ?1 AND session_id = ?2", params![ses.host.as_str(), ses.session_id], |r| Ok((r.get(0)?, r.get(1)?)))
}

/// The task the session has selected, while it is still open and holds its exact active head.
pub fn current(conn: &Connection, ses: &Session) -> rusqlite::Result<Option<Open>> {
    match selection(conn, ses)?.0 {
        Some(t) if t > 0 => open_task(conn, ses, t),
        _ => Ok(None),
    }
}

const CLEAR_INTENT: &str = "recheck_host = NULL, recheck_session = NULL, recheck_epoch = NULL";

/// Records a selection and its generation (the hook generation of this change) and drops a waiting recheck intent. Only a real change
/// is written, so a repeated control changes nothing.
fn select(conn: &Connection, ses: &Session, to: Option<i64>) -> rusqlite::Result<()> {
    if selection(conn, ses)?.0 == to {
        return Ok(());
    }
    conn.execute(&format!("UPDATE session SET task_id = ?3, task_epoch = hook_seq, {CLEAR_INTENT} WHERE host = ?1 AND session_id = ?2"), params![ses.host.as_str(), ses.session_id, to])?;
    Ok(())
}

/// New work: nothing selected, and nothing written before this point is an input of what follows. Already new work with nothing written
/// since is the same state (a repeated control, a replay).
fn new_work(conn: &Connection, ses: &Session) -> rusqlite::Result<()> {
    // every question asked so far is obsolete, whether its block is still waiting for its receipt or was missed (a question asked later is a new row)
    conn.execute(
        "UPDATE delivery SET state = 'withdrawn' WHERE host = ?1 AND session_id = ?2 AND kind = 'prompt' AND source = 'choose' AND state IN ('pending', 'missed')",
        params![ses.host.as_str(), ses.session_id],
    )?;
    if let (Some(t), _) = selection(conn, ses)?
        && t < 0
    {
        let since: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM memory INDEXED BY memory_ckpt_session WHERE project_id = ?1 AND worktree_id = ?2 AND host = ?3 AND session_id = ?4
               AND kind = 'checkpoint' AND state = 'active' AND seq > ?5)",
            params![ses.project_id, ses.worktree_id, ses.host.as_str(), ses.session_id, -t - 1],
            |r| r.get(0),
        )?;
        if !since {
            return Ok(());
        }
    }
    let boundary = policy::max_seq(conn)?;
    select_forced(conn, ses, -(boundary + 1))
}

fn select_forced(conn: &Connection, ses: &Session, to: i64) -> rusqlite::Result<()> {
    conn.execute(&format!("UPDATE session SET task_id = ?3, task_epoch = hook_seq, {CLEAR_INTENT} WHERE host = ?1 AND session_id = ?2"), params![ses.host.as_str(), ses.session_id, to])?;
    Ok(())
}

/// A user touch of an open task (0020 spec 8): never cleared, so the tick never closes it for idleness.
pub fn touch(conn: &Connection, task: i64, now: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE task SET touched_ms = ?2 WHERE id = ?1", params![task, now])?;
    Ok(())
}

/// A request whose state could not be sent is not accepted: the selection it made is put back (only while it still is that selection).
pub fn revert(conn: &Connection, ses: &Session, before: (Option<i64>, i64), task: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE session SET task_id = ?3, task_epoch = ?4 WHERE host = ?1 AND session_id = ?2 AND task_id = ?5",
        params![ses.host.as_str(), ses.session_id, before.0, before.1, task],
    )?;
    Ok(())
}

fn question(rows: &[Open], total: i64) -> Vec<String> {
    let mut out = vec!["Open tasks to choose from (the user picks one by its number, for example \"continue T<number>\"):".to_string()];
    out.extend(rows.iter().take(ASK).map(|o| format!("- T{} {}", o.task, label_of(&o.label))));
    if total > ASK as i64 {
        out.push(format!("{} more: \"list tasks\" shows them.", total - ASK as i64));
    }
    out
}

/// The question of a generic request that has several open candidates (None when there are not several or a task is selected).
pub fn ask_again(conn: &Connection, ses: &Session) -> rusqlite::Result<Option<Vec<String>>> {
    if current(conn, ses)?.is_some() {
        return Ok(None);
    }
    let total = open_count(conn, ses, None)?;
    if total < 2 {
        return Ok(None);
    }
    Ok(Some(question(&open_newest(conn, ses, ASK as i64)?, total)))
}

fn serve(task: &Open, notice: String) -> Out {
    Out { notice: Some(notice), serve: Some(Serve { task: task.task, head: task.head, read_only: false }), ..Out::default() }
}

/// The answer of a control that is not applied at all, if it is one (reads only): a shape the parser never gives, a request identity that is
/// not a digest, a hook registered before a control this session already applied (out of order whatever that control changed: neither
/// applied nor answered, and nothing recorded), or the same request again (a retry the host made, an answer never acknowledged). The
/// daemon asks before it reads any file for an analysis.
pub fn refused(conn: &Connection, ses: &Session, c: &Control, rid: Option<&str>, record: bool) -> rusqlite::Result<Option<Out>> {
    if !c.valid() {
        return Ok(Some(note(BAD_CONTROL)));
    }
    // a supplied identity that is not a digest is refused before anything changes; none supplied is the host that gives none
    if let Some(id) = rid
        && !(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Ok(Some(note(BAD_CONTROL)));
    }
    let seen: i64 = aux_get(conn, ses.host.as_str(), &ses.session_id, 'g')?.and_then(|v| v.parse().ok()).unwrap_or(0);
    if seen > ses.hook_seq {
        return Ok(Some(Out::default()));
    }
    // only the application records a request as handled; the daemon's look before an unlocked read must change nothing
    if let Some(id) = rid
        && (if record { replay(conn, ses, id)? } else { conn.query_row("SELECT 1 FROM meta WHERE k = ?1", [format!("{}{}", rid_range(ses.host.as_str(), &ses.session_id).0, id.to_ascii_lowercase())], |_| Ok(())).optional()?.is_some() })
    {
        // a retransmission of a request already answered and counted: nothing is applied again and it is not a due point
        return Ok(Some(Out::default()));
    }
    Ok(None)
}

/// Applies one typed control of the main prompt, inside the prompt's transaction. `rid` is the host's own identity of the request
/// (prompt or turn id) when it gave one.
pub fn apply(conn: &Connection, ses: &Session, c: &Control, rid: Option<&str>, now: i64) -> rusqlite::Result<Out> {
    if let Some(out) = refused(conn, ses, c, rid, true)? {
        return Ok(out);
    }
    // without the host's own identity nothing can tell a repeated request from a new one: a change goes by task number, never by a name
    // (the new label of a rename is a value, not a target); nothing is applied or recorded
    let by_name = matches!(c.target, Some(Target::Name(_))) || matches!(c.second, Some(Target::Name(_)));
    if rid.is_none() && by_name && matches!(c.action, Action::Rename | Action::Close | Action::Split | Action::Group | Action::Ungroup) {
        return Ok(note(USE_NUMBER));
    }
    let seen: i64 = aux_get(conn, ses.host.as_str(), &ses.session_id, 'g')?.and_then(|v| v.parse().ok()).unwrap_or(0);
    if seen < ses.hook_seq {
        conn.execute("INSERT OR REPLACE INTO meta(k, v) VALUES (?1, ?2)", params![format!("{}g", aux_range(ses.host.as_str(), &ses.session_id).0), ses.hook_seq.to_string()])?;
    }
    let (t, s) = (c.target.as_ref(), c.second.as_ref());
    match (c.action, t, s) {
        (Action::New, ..) => {
            new_work(conn, ses)?;
            Ok(note(NEW_WORK))
        }
        (Action::Resume, t, _) => Ok(Out { due: true, ..resume(conn, ses, t, now)? }),
        (Action::List, t, _) => list(conn, ses, t),
        (Action::Analyze, t, _) => analyze(conn, ses, t, now),
        (Action::Timeline, Some(t), p) => timeline(conn, ses, t, p, now),
        (Action::Detail, Some(t), Some(Target::Task(n))) => detail(conn, ses, t, *n, now),
        (Action::Split, Some(t), _) => with_task(conn, ses, t, |o| {
            // a member leaves its group; a task on its own separates the work that follows from it (only the selected one has any)
            if o.group.is_some() {
                conn.execute("UPDATE task SET group_id = NULL WHERE id = ?1", [o.task])?;
                return Ok(note(format!("MemBaton: task T{} is no longer grouped.", o.task)));
            }
            if selection(conn, ses)?.0 != Some(o.task) {
                return Ok(note(STAY));
            }
            new_work(conn, ses)?;
            Ok(note(format!("MemBaton: new work starts; task T{} stays as it was.", o.task)))
        }),
        (Action::Rename, Some(t), _) => with_task(conn, ses, t, |o| {
            let name = crate::sanitize::sanitize(c.text.as_deref().unwrap_or(""), false);
            let name = name.trim();
            let clean = !name.is_empty() && name.chars().count() <= crate::control::NAME_MAX && crate::redact::redact(name, &crate::redact::Opts::TEXT) == name;
            if !clean {
                return Ok(note(BAD_NAME));
            }
            conn.execute("UPDATE task SET name = ?2, touched_ms = ?3 WHERE id = ?1", params![o.task, name, now])?;
            Ok(note(format!("MemBaton: task T{} renamed.", o.task)))
        }),
        (Action::Close, Some(t), _) => close(conn, ses, t, now),
        (Action::Group, Some(a), Some(b)) => group(conn, ses, a, b, now),
        (Action::Ungroup, Some(t), _) => with_task(conn, ses, t, |o| {
            conn.execute("UPDATE task SET group_id = NULL WHERE id = ?1", [o.task])?;
            Ok(note(format!("MemBaton: task T{} is no longer grouped.", o.task)))
        }),
        _ => Ok(note(BAD_CONTROL)),
    }
}

/// The key range of a session's request digests in `meta`: a fixed-length hash of host and session (so no other session's key, nor that of
/// a session whose id begins with this one's, lies in it) followed by one fixed-length digest, never a raw host or request identity.
pub fn rid_range(host: &str, session: &str) -> (String, String) {
    let lo = format!("ctlr_{}", set_hash(host, session));
    let hi = format!("{lo}~");
    (lo, hi)
}

fn set_hash(host: &str, session: &str) -> String {
    crate::scope::sha256_hex(format!("membaton-request-set-v1\0{host}\0{session}").as_bytes())
}

/// A session registered in another worktree: no selection (a new generation, so a run in flight is stale) and no waiting intent.
pub fn leave_worktree(conn: &Connection, host: &str, session: &str) -> rusqlite::Result<()> {
    conn.execute(
        &format!("UPDATE session SET task_id = NULL, task_epoch = hook_seq, {CLEAR_INTENT} WHERE host = ?1 AND session_id = ?2 AND (task_id IS NOT NULL OR recheck_epoch IS NOT NULL)"),
        params![host, session],
    )?;
    Ok(())
}

/// The session's other small facts in `meta`, under a second fixed-length hash prefix of the same session: `g` the newest registration
/// generation of a control it applied, `f` the transcript position at which its summary input is inside a read-only answer. Never a raw
/// identity, prompt or answer; removed with the digests.
pub fn aux_range(host: &str, session: &str) -> (String, String) {
    let lo = format!("ctlx_{}", set_hash(host, session));
    let hi = format!("{lo}~");
    (lo, hi)
}

fn aux_get(conn: &Connection, host: &str, session: &str, tag: char) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT v FROM meta WHERE k = ?1", [format!("{}{tag}", aux_range(host, session).0)], |r| r.get(0)).optional()
}

/// The summary input's mark of a read-only answer: the position where a read begins inside one (None when it does not).
pub fn flow_mark(conn: &Connection, host: &str, session: &str) -> rusqlite::Result<Option<String>> {
    aux_get(conn, host, session, 'f')
}

/// Keeps (`Some`) or drops (`None`) the mark for the position the summary input now stands at.
pub fn set_flow_mark(conn: &Connection, host: &str, session: &str, at: Option<&str>) -> rusqlite::Result<()> {
    let key = format!("{}f", aux_range(host, session).0);
    match at {
        Some(v) => conn.execute("INSERT OR REPLACE INTO meta(k, v) VALUES (?1, ?2)", params![key, v])?,
        None => conn.execute("DELETE FROM meta WHERE k = ?1", [key])?,
    };
    Ok(())
}

/// Whether `rid` (the digest of the host's identity of this prompt, computed by the hook) was already handled by this session; if not, it is
/// recorded now, in the transaction of the change it asks for: one indexed insert of a constant under the session's key range, the
/// affected-row count telling the two apart. It stays until the registration is removed or excluded (no cutoff, no ranking). Only controls come
/// here (an ordinary prompt writes nothing) and the rows hold digests only: no ledger of commands, no delivery row, so nothing here is a
/// delivered block, a whole proof or a cursor step. A retry of a handled request is a no-op whatever control came after it.
fn replay(conn: &Connection, ses: &Session, rid: &str) -> rusqlite::Result<bool> {
    let (lo, _) = rid_range(ses.host.as_str(), &ses.session_id);
    let key = format!("{lo}{}", rid.to_ascii_lowercase());
    Ok(conn.execute("INSERT OR IGNORE INTO meta(k, v) VALUES (?1, '1')", [&key])? == 0)
}

/// Removes exactly this session's request digests (its own key range, in bounded batches): with its row, or when it is excluded.
pub fn forget_requests(conn: &Connection, host: &str, session: &str) -> rusqlite::Result<()> {
    for (lo, hi) in [rid_range(host, session), aux_range(host, session)] {
        while conn.execute("DELETE FROM meta WHERE k IN (SELECT k FROM meta WHERE k >= ?1 AND k < ?2 LIMIT 64)", params![lo, hi])? == 64 {}
    }
    Ok(())
}

fn with_task(conn: &Connection, ses: &Session, t: &Target, f: impl FnOnce(Open) -> rusqlite::Result<Out>) -> rusqlite::Result<Out> {
    match one(conn, ses, t)? {
        Ok(o) => f(o),
        Err(out) => Ok(out),
    }
}

fn resume(conn: &Connection, ses: &Session, t: Option<&Target>, now: i64) -> rusqlite::Result<Out> {
    if let Some(t) = t {
        return Ok(match one(conn, ses, t)? {
            Ok(o) => {
                select(conn, ses, Some(o.task))?;
                serve(&o, format!("MemBaton: task T{} is selected.", o.task))
            }
            Err(out) => out,
        });
    }
    if let Some(o) = current(conn, ses)? {
        return Ok(serve(&o, format!("MemBaton: task T{} is selected.", o.task)));
    }
    let total = open_count(conn, ses, None)?;
    match total {
        1 => {
            let o = open_newest(conn, ses, 1)?.remove(0);
            select(conn, ses, Some(o.task))?;
            Ok(serve(&o, format!("MemBaton: task T{} is selected.", o.task)))
        }
        0 => pending(conn, ses, now),
        _ => Ok(Out { notice: Some(format!("MemBaton: {total} open tasks; choose one by its number.")), lines: question(&open_newest(conn, ses, ASK as i64)?, total), source: "choose", code: Some("no_selection"), ..Out::default() }),
    }
}

/// The sources that have a summary pending in this worktree and are not switched off: another session, a Stop reached, its turn closed.
/// Every one is compared, page by page, and the search stops at the second.
fn pending_sources(conn: &Connection, ses: &Session) -> rusqlite::Result<Vec<(String, String, i64)>> {
    let (mut live, mut after) = (Vec::new(), (String::new(), String::new()));
    loop {
        let page: Vec<(String, String, i64)> = conn
            .prepare_cached(
                "SELECT host, session_id, max(ifnull(stop_seq, 0), 1) FROM session WHERE project_id = ?1 AND worktree_id = ?2 AND pending_ms IS NOT NULL AND turn_open = 0
                   AND (host, session_id) > (?3, ?4) ORDER BY host, session_id LIMIT ?5",
            )?
            .query_map(params![ses.project_id, ses.worktree_id, after.0, after.1, SOURCES], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        for (h, s, g) in &page {
            if (h.as_str(), s.as_str()) != (ses.host.as_str(), ses.session_id.as_str()) && !crate::exclusion::is_marked(conn, h, s)? {
                live.push((h.clone(), s.clone(), *g));
                if live.len() > 1 {
                    return Ok(live);
                }
            }
        }
        match page.last() {
            Some((h, s, _)) if page.len() as i64 == SOURCES => after = (h.clone(), s.clone()),
            _ => return Ok(live),
        }
    }
}

/// No open task and a generic request: with exactly one pending summary in this worktree, the intent to look once at its result is
/// armed against that source and its pending generation (its Stop); anything else only says so.
fn pending(conn: &Connection, ses: &Session, now: i64) -> rusqlite::Result<Out> {
    let found = pending_sources(conn, ses)?;
    let [(host, source, generation)] = found.as_slice() else {
        // a pending summary's answer comes first; with none, the newest finished work of the worktree is carried (the code stands if it cannot be)
        if found.is_empty() && finished_head(conn, ses, now)?.is_some() {
            return Ok(Out { notice: Some(NOTHING_OPEN.into()), code: Some("finished_only"), finished: true, ..Out::default() });
        }
        let out = none(if found.is_empty() { NOTHING_OPEN } else { SEVERAL_PENDING }, worktree_code(conn, ses, now)?);
        return Ok(Out { pending: !found.is_empty(), ..out });
    };
    // the same source again is the same intent (resolved or not): a repeated control adds no attempt and consumes none
    let armed: (Option<String>, Option<String>, Option<i64>) = conn.query_row(
        "SELECT recheck_host, recheck_session, recheck_epoch FROM session WHERE host = ?1 AND session_id = ?2",
        params![ses.host.as_str(), ses.session_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let same = armed.0.as_deref() == Some(host.as_str()) && armed.1.as_deref() == Some(source.as_str()) && armed.2.is_some_and(|e| e == *generation || e < 0);
    if !same {
        conn.execute("UPDATE session SET recheck_host = ?3, recheck_session = ?4, recheck_epoch = ?5 WHERE host = ?1 AND session_id = ?2", params![ses.host.as_str(), ses.session_id, host, source, generation])?;
    }
    Ok(Out { pending: true, ..none(PENDING, worktree_code(conn, ses, now)?) })
}

/// The summary commit of `host`/`session` for its pending generation `generation` (its Stop) wrote the checkpoint `head`: an intent armed
/// against exactly that generation now names that exact row when it holds the protected position of an open task, and is dropped
/// otherwise (finished work, another generation, a session that moved on, a result kept apart). Inside the write's own transaction.
pub fn resolve_intents(conn: &Connection, host: &str, session: &str, generation: i64, head: i64) -> rusqlite::Result<()> {
    // a result kept apart (a mixed range, a run of another selection) is never the handoff of a single task: the intent is dropped
    let apart = policy::is_segregated(conn, head)?;
    let same: bool = !apart
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM session WHERE host = ?1 AND session_id = ?2 AND max(ifnull(stop_seq, 0), 1) = ?3 AND turn_open = 0)",
            params![host, session, generation],
            |r| r.get(0),
        )?;
    let open: bool = same
        && conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM task t JOIN memory m ON {} WHERE m.id = ?1 AND t.closed_ms IS NULL)", policy::TASK_HEAD_ON), [head], |r| r.get(0))?;
    // finished work belongs to no task: the intent stays for its one look, which carries it as the worktree's finished work (0026 item 11)
    let finished = same
        && !open
        && conn
            .query_row("SELECT body FROM memory WHERE id = ?1 AND kind = 'checkpoint' AND state = 'active'", [head], |r| r.get::<_, String>(0))
            .optional()?
            .is_some_and(|b| !policy::Checkpoint::from_parts("", &b).unfinished());
    let still = open || finished;
    if still {
        conn.execute("UPDATE session SET recheck_epoch = -?4 WHERE recheck_host = ?1 AND recheck_session = ?2 AND recheck_epoch = ?3", params![host, session, generation, head])?;
    } else {
        conn.execute(&format!("UPDATE session SET {CLEAR_INTENT} WHERE recheck_host = ?1 AND recheck_session = ?2 AND recheck_epoch = ?3"), params![host, session, generation])?;
    }
    Ok(())
}

/// The next ordinary main prompt: a waiting recheck intent gets its one look and is dropped, whatever the outcome.
pub fn recheck_prompt(conn: &Connection, ses: &Session, now: i64) -> rusqlite::Result<Out> {
    let intent: (Option<String>, Option<String>, Option<i64>) = conn.query_row(
        "SELECT recheck_host, recheck_session, recheck_epoch FROM session WHERE host = ?1 AND session_id = ?2",
        params![ses.host.as_str(), ses.session_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let (Some(h), Some(s), Some(epoch)) = intent else { return Ok(Out::default()) };
    conn.execute(&format!("UPDATE session SET {CLEAR_INTENT} WHERE host = ?1 AND session_id = ?2"), params![ses.host.as_str(), ses.session_id])?;
    // a positive value is a generation no commit named: nothing proves a result
    if epoch < 0 {
        if let Some(out) = recheck(conn, ses, &h, &s, -epoch)? {
            return Ok(Out { due: true, ..out });
        }
        // the exact result its commit named is finished work (the commit kept the intent), still written by that source, and with no task open
        // it is the worktree's newest live finished checkpoint: carried by the rule of a continue. Any other state of it (gone, unfinished,
        // not newest) consumes the look with its code and substitutes nothing.
        if selection(conn, ses)?.0.is_none()
            && !crate::exclusion::is_marked(conn, &h, &s)?
            && finished_now(conn, ses, now)?.is_some_and(|r| r.id == -epoch && r.host == h && r.session_id.as_deref() == Some(s.as_str()))
        {
            return Ok(Out { due: true, notice: Some(FINISHED_ARRIVED.into()), code: Some("finished_only"), finished: true, ..Out::default() });
        }
    }
    // the one look is a due point: it found nothing to serve, and the code is read from the worktree as it stands; a finished block missed
    // earlier waits one more prompt
    let code = if open_count(conn, ses, None)? > 0 { "no_selection" } else { worktree_code(conn, ses, now)? };
    Ok(Out { due: true, code: Some(code), pending: true, ..Out::default() })
}

/// The worktree's newest eligible checkpoint, as metadata: what `worktree_code` walks to, and what a recent turn is compared with.
pub struct Newest {
    pub id: i64,
    pub occurred_ms: i64,
    pub expires_ms: i64,
    pub task: Option<i64>,
}

/// The worktree's newest eligible checkpoint in work order (active, no result kept apart, written by a session that is not excluded, no forgotten
/// ancestor). The two groups of the worktree's checkpoint index (protected, then not) are walked newest first by keyset pages of `PAGE` rows,
/// merged by work order, until the first eligible row, judged from metadata (the session's exclusion and the existing forgotten-ancestor
/// existence query), past ineligible rows as U104 allows: small pages, a small projection, no body.
pub fn newest_eligible(conn: &Connection, ses: &Session) -> rusqlite::Result<Option<Newest>> {
    // (id, occurred_ms, seq, host, session_id, expires_ms, task_id)
    type Candidate = (i64, i64, i64, String, Option<String>, i64, Option<i64>);
    struct Group {
        held: i64,
        buf: std::collections::VecDeque<Candidate>,
        after: (i64, i64),
        done: bool,
    }
    let mut groups = [1, 0].map(|held| Group { held, buf: Default::default(), after: (i64::MAX, i64::MAX), done: false });
    loop {
        for g in groups.iter_mut().filter(|g| g.buf.is_empty() && !g.done) {
            let mut st = conn.prepare_cached(&format!(
                "SELECT m.id, m.occurred_ms, m.seq, m.host, m.session_id, m.expires_ms, m.task_id FROM memory m INDEXED BY memory_ckpt_worktree
                  WHERE m.project_id = ?1 AND m.worktree_id = ?2 AND m.kind = 'checkpoint' AND m.state = 'active' AND (m.expires_ms = {}) = ?3
                    AND (m.occurred_ms, m.seq) < (?4, ?5) AND {}
                  ORDER BY m.occurred_ms DESC, m.seq DESC LIMIT {PAGE}",
                policy::HELD_SQL,
                policy::NOT_SEGREGATED
            ))?;
            let page = st
                .query_map(params![ses.project_id, ses.worktree_id, g.held, g.after.0, g.after.1], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
                .collect::<Result<Vec<Candidate>, _>>()?;
            g.done = page.len() < PAGE;
            if let Some(last) = page.last() {
                g.after = (last.1, last.2);
            }
            g.buf.extend(page);
        }
        let Some(g) = groups.iter_mut().filter(|g| !g.buf.is_empty()).max_by_key(|g| g.buf.front().map(|c| (c.1, c.2))) else { return Ok(None) };
        let (id, occurred_ms, _, host, session, expires_ms, task) = g.buf.pop_front().expect("a non-empty buffer");
        let excluded = match &session {
            Some(s) => crate::exclusion::is_marked(conn, &host, s)?,
            None => false,
        };
        // eligibility from metadata only: the page already proves project, worktree, kind and state, so the one thing left is the
        // forgotten ancestor, an existence query that reads no row
        if excluded || conn.prepare_cached(&policy::forgotten_ancestor_sql())?.query_row(rusqlite::named_params! {":id": id}, |r| r.get::<_, bool>(0))? {
            continue;
        }
        return Ok(Some(Newest { id, occurred_ms, expires_ms, task }));
    }
}

/// The code of a due point with no open task in the worktree (injection.md, Outcome codes): by the worktree's newest eligible checkpoint
/// (`newest_eligible`); the body of the one chosen row is read once.
pub fn worktree_code(conn: &Connection, ses: &Session, now: i64) -> rusqlite::Result<&'static str> {
    let Some(Newest { id, expires_ms: expires, task, .. }) = newest_eligible(conn, ses)? else { return Ok("no_task") };
    let body: String = conn.query_row("SELECT body FROM memory WHERE id = ?1", [id], |r| r.get(0))?;
    if !policy::Checkpoint::from_parts("", &body).unfinished() {
        return Ok("finished_only");
    }
    let closed = match task {
        Some(t) => conn.query_row("SELECT closed_ms IS NOT NULL FROM task WHERE id = ?1", [t], |r| r.get::<_, bool>(0)).optional()?.unwrap_or(false) || expires <= now,
        None => false,
    };
    Ok(if closed { "closed_only" } else { "no_task" })
}

/// The worktree's newest eligible checkpoint when it is finished (empty `open` and `next`) and live (not past its deadline): the id a continue
/// with no open task carries. An expired one is left to `worktree_code` (`finished_only`).
pub fn finished_head(conn: &Connection, ses: &Session, now: i64) -> rusqlite::Result<Option<i64>> {
    let Some(Newest { id, expires_ms, .. }) = newest_eligible(conn, ses)? else { return Ok(None) };
    if expires_ms <= now {
        return Ok(None);
    }
    let body: String = conn.query_row("SELECT body FROM memory WHERE id = ?1", [id], |r| r.get(0))?;
    Ok((!policy::Checkpoint::from_parts("", &body).unfinished()).then_some(id))
}

/// The finished checkpoint a block of it may carry now, judged again where it is served or sent again: no open task, and the worktree's
/// newest eligible checkpoint is this live finished one.
pub fn finished_now(conn: &Connection, ses: &Session, now: i64) -> rusqlite::Result<Option<Row>> {
    if open_count(conn, ses, None)? > 0 {
        return Ok(None);
    }
    let Some(id) = finished_head(conn, ses, now)? else { return Ok(None) };
    Ok(policy::eligible_source(conn, &ses.project_id, id)?.filter(|r| r.kind == "checkpoint" && r.worktree_id.as_deref() == Some(ses.worktree_id.as_str()) && r.state == "active"))
}

/// The delta head of the selected task a prompt's delta may carry: not yet served to this session as a requested state (that block is the
/// delivery of this exact head). None without a valid selection.
pub fn delta_head(conn: &Connection, ses: &Session) -> rusqlite::Result<Option<i64>> {
    let Some(o) = current(conn, ses)? else { return Ok(None) };
    Ok((!served_head(conn, ses, o.head_seq)?).then_some(o.head))
}

/// Whether this session holds a receipt of the head at `head_seq` that is not withdrawn: served as a requested state, not proven delivered.
fn served_head(conn: &Connection, ses: &Session, head_seq: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery WHERE host = ?1 AND session_id = ?2 AND source = 'task' AND from_seq = ?3 AND state <> 'withdrawn')",
        params![ses.host.as_str(), ses.session_id, head_seq],
        |r| r.get(0),
    )
}

/// The code of a due point whose answer left no checkpoint and whose own path named no cause: a selected head no path could send is
/// `no_checkpoint`; with no selection, the worktree's state.
pub fn unserved_code(conn: &Connection, ses: &Session, now: i64) -> rusqlite::Result<&'static str> {
    if current(conn, ses)?.is_some() {
        return Ok("no_checkpoint");
    }
    Ok(if open_count(conn, ses, None)? > 0 { "no_selection" } else { worktree_code(conn, ses, now)? })
}

/// The one look at a pending source: the exact checkpoint its summary commit named, still the active head of an open task of this
/// worktree, written by that source, eligible, the session still without a selection and the source still normal.
fn recheck(conn: &Connection, ses: &Session, host: &str, source: &str, head: i64) -> rusqlite::Result<Option<Out>> {
    if selection(conn, ses)?.0.is_some() || crate::exclusion::is_marked(conn, host, source)? {
        return Ok(None);
    }
    let o: Option<Open> = conn
        .query_row(
            &format!("SELECT {OPEN_SQL} {}", by_task(&format!(" AND m.id = ?3 AND m.host = ?4 AND m.session_id = ?5 AND {}", policy::NOT_SEGREGATED))),
            params![ses.project_id, ses.worktree_id, head, host, source],
            open_row,
        )
        .optional()?;
    let Some(o) = o.filter(|o| policy::eligible_source(conn, &ses.project_id, o.head).ok().flatten().is_some()) else { return Ok(None) };
    select(conn, ses, Some(o.task))?;
    Ok(Some(serve(&o, format!("MemBaton: the finished handoff arrived; task T{} is selected.", o.task))))
}

fn list(conn: &Connection, ses: &Session, after: Option<&Target>) -> rusqlite::Result<Out> {
    // the page continues below a task number whatever became of that task: the order is the number, so no other task takes its place
    let before = match after {
        Some(Target::Task(n)) => Some(*n),
        _ => None,
    };
    let total = open_count(conn, ses, None)?;
    if total == 0 {
        return Ok(note(NOTHING_OPEN));
    }
    let page = open_page(conn, ses, before, PAGE as i64)?;
    let mut lines = vec![format!("Open tasks in this worktree ({total}):")];
    for o in &page {
        let rel = match o.group {
            Some(g) => related(conn, ses, g, o.task)?.iter().map(|t| format!("T{t}")).collect::<Vec<_>>(),
            None => Vec::new(),
        };
        let rel = if rel.is_empty() { String::new() } else { format!(" [related: {}]", rel.join(", ")) };
        lines.push(format!("- T{} {}{rel}", o.task, label_of(&o.label)));
    }
    match page.last() {
        Some(last) => {
            let left = open_count(conn, ses, Some(last.task))?;
            if left > 0 {
                lines.push(format!("{left} more: \"list tasks after T{}\" continues.", last.task));
            }
        }
        None => lines.push("(no more open tasks)".into()),
    }
    Ok(Out { notice: Some("MemBaton: open tasks listed.".into()), lines, source: "list", ..Out::default() })
}

fn close(conn: &Connection, ses: &Session, t: &Target, now: i64) -> rusqlite::Result<Out> {
    // a closed task named by number answers "already closed"; everything else needs an open one
    if let Target::Task(n) = t {
        let state: Option<Option<i64>> = conn
            .query_row(&format!("SELECT t.closed_ms FROM task t JOIN memory m ON {} WHERE t.id = ?1 AND m.project_id = ?2 AND m.worktree_id = ?3", policy::TASK_HEAD_ON), params![n, ses.project_id, ses.worktree_id], |r| r.get(0))
            .optional()?;
        if let Some(Some(_)) = state {
            return Ok(note(format!("MemBaton: task T{n} is already closed.")));
        }
    }
    with_task(conn, ses, t, |o| {
        policy::close_task_in(conn, &ses.project_id, &ses.worktree_id, o.task, now)?;
        Ok(note(format!("MemBaton: task T{} is closed.", o.task)))
    })
}

fn group(conn: &Connection, ses: &Session, a: &Target, b: &Target, now: i64) -> rusqlite::Result<Out> {
    let (a, b) = match (one(conn, ses, a)?, one(conn, ses, b)?) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(out), _) | (_, Err(out)) => return Ok(out),
    };
    if a.task == b.task {
        return Ok(note(SAME_TASK));
    }
    let g = match (a.group, b.group) {
        (Some(x), Some(y)) if x == y => return Ok(note(format!("MemBaton: T{} and T{} are already grouped.", a.task, b.task))),
        (Some(_), Some(_)) => return Ok(note(GROUP_FIRST)),
        (Some(g), None) | (None, Some(g)) => g,
        // a number nothing else ever had: the one the store never reuses
        (None, None) => policy::next_seq(conn)?,
    };
    conn.execute("UPDATE task SET group_id = ?3, touched_ms = ?4 WHERE id IN (?1, ?2)", params![a.task, b.task, g, now])?;
    Ok(note(format!("MemBaton: T{} and T{} are grouped.", a.task, b.task)))
}

/// Read-only analysis (the minimal routing P8d3 extends): the requested open task's state, else the newest eligible checkpoint of an
/// earlier session of this worktree. It selects nothing and no receipt credits it.
fn analyze(conn: &Connection, ses: &Session, t: Option<&Target>, now: i64) -> rusqlite::Result<Out> {
    Ok(match analysis_of(conn, ses, t, now)? {
        Ok(s) => {
            // the exact number of earlier versions of this open task, and the page that lists them (nothing for a task that is not open here)
            let earlier = match open_task(conn, ses, s.task)? {
                Some(o) => history(conn, ses, o.task, o.head, now, 0, 0)?.earlier,
                None => 0,
            };
            let lines = if earlier > 0 { vec![format!("History of task T{}: {earlier} earlier versions; \"task timeline T{}\" lists them.", s.task, s.task)] } else { Vec::new() };
            Out { notice: Some("MemBaton: the earlier session's saved state is shown for analysis only.".into()), serve: Some(s), lines, source: "list", ..Out::default() }
        }
        Err(out) => out,
    })
}

/// The candidates of a task's history, as (id, kind, revision, title, time, cited, via): its checkpoint versions by the task index (named, so
/// the plan never walks the project's live rows), and the decisions they cite. A cited decision is the row itself while it is live, or, once
/// a correction superseded it, the live revision of the same chain: same project, topic (the link's own), chain and a revision not below
/// the cited one (the link names the cited row's own topic), unexpired and not retired. Nothing is relinked; `cited` is the row the version names and `via` the version that names it. Parameters: ?1 project, ?2 worktree, ?3 task, ?4 now.
const HISTORY_BASE: &str = "SELECT m.id, 'checkpoint', m.revision, m.title, m.occurred_ms, m.id, m.id FROM memory m INDEXED BY memory_task
       WHERE m.task_id = ?3 AND m.project_id = ?1 AND m.worktree_id = ?2 AND m.kind = 'checkpoint' AND m.state IN ('active', 'superseded')
         AND m.retired_ms IS NULL AND m.expires_ms > ?4
     UNION
     SELECT c.id, 'decision', c.revision, c.title, c.occurred_ms, d.id, v.id
       FROM memory v INDEXED BY memory_task CROSS JOIN memory_source s ON s.memory_id = v.id CROSS JOIN memory d ON d.id = s.source_id
       CROSS JOIN memory c ON c.project_id = d.project_id AND c.topic_key = s.source_topic AND c.kind = 'decision'
       WHERE v.task_id = ?3 AND v.project_id = ?1 AND v.worktree_id = ?2 AND v.kind = 'checkpoint' AND v.state IN ('active', 'superseded')
         AND v.retired_ms IS NULL AND v.expires_ms > ?4
         AND d.project_id = ?1 AND d.kind = 'decision' AND d.state IN ('active', 'superseded') AND s.source_topic IS NOT NULL
         AND d.topic_key = s.source_topic AND c.chain_created_ms = d.chain_created_ms AND c.revision >= d.revision AND (c.id = d.id OR c.revision > d.revision)
         AND c.state = 'active' AND c.decision_retired = 0 AND c.expires_ms > ?4";

/// The history graph read once: the candidates, everything they reach through source links (a candidate, the row it cites and the version
/// that cites it), those reached rows that are forgotten with a root or descend from one, and the candidates none of that touches, ids
/// ascending. This is `policy::eligible_source` over the whole graph at once (state active or superseded, no forgotten-with-root
/// ancestor; a missing ancestor ends its path), without a lookup per entry and without keeping anything. The same reach names the rows
/// that relied on a decision which is not current now (superseded, expired, retired, or no longer there): their recorded text may repeat
/// what was withdrawn, so a detail withholds it (the last column).
fn history_sql() -> String {
    format!(
        "WITH RECURSIVE candidates(id, kind, rev, title, at, orig, via) AS ({HISTORY_BASE}),
           reach(id) AS (SELECT id FROM candidates UNION SELECT orig FROM candidates UNION SELECT via FROM candidates
                         UNION SELECT s.source_id FROM reach r CROSS JOIN memory_source s ON s.memory_id = r.id),
           blocked(id) AS (SELECT m.id FROM reach r CROSS JOIN memory m ON m.id = r.id WHERE m.state = 'forgotten' AND m.forget_root_id IS NOT NULL
                           UNION SELECT s.memory_id FROM blocked b CROSS JOIN memory_source s ON s.source_id = b.id WHERE s.memory_id IN (SELECT id FROM reach)),
           stale(id) AS (SELECT m.id FROM reach r CROSS JOIN memory m ON m.id = r.id
                           WHERE m.kind = 'decision' AND NOT (m.state = 'active' AND m.decision_retired = 0 AND m.expires_ms > ?4)
                         UNION SELECT s.memory_id FROM reach r CROSS JOIN memory_source s ON s.memory_id = r.id
                           WHERE s.source_topic IS NOT NULL AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.id = s.source_id)
                         UNION SELECT s.memory_id FROM stale b CROSS JOIN memory_source s ON s.source_id = b.id WHERE s.memory_id IN (SELECT id FROM reach))
         SELECT id, kind, rev, title, at, orig, id IN (SELECT id FROM stale) FROM candidates
           WHERE id NOT IN (SELECT id FROM blocked) AND orig NOT IN (SELECT id FROM blocked) AND via NOT IN (SELECT id FROM blocked) ORDER BY id"
    )
}

/// One entry of a task's history: a version of its checkpoint, or the live decision one of the versions cites (`corrected`: it is not the
/// row the version names, but its later revision).
struct Entry {
    id: i64,
    decision: bool,
    corrected: bool,
    /// it relied on a decision that is not current: its recorded text is not shown
    held: bool,
    title: String,
    at: i64,
}

/// What a history read found: the page (`limit` entries after `after`), the eligible entries in all, those after the page, and how many
/// of the entries are earlier checkpoint versions (not the head).
struct History {
    page: Vec<Entry>,
    total: usize,
    left: usize,
    earlier: usize,
}

/// The history of open task `task` (current head `head`) in id order, judged now: a forgotten, purged, retired, expired or withdrawn row
/// is not there, in the page or the counts. One read of one task's retained graph; only the page's labels are kept.
fn history(conn: &Connection, ses: &Session, task: i64, head: i64, now: i64, after: i64, limit: usize) -> rusqlite::Result<History> {
    let mut h = History { page: Vec::new(), total: 0, left: 0, earlier: 0 };
    let mut st = conn.prepare_cached(&history_sql())?;
    let mut rows = st.query(params![ses.project_id, ses.worktree_id, task, now])?;
    let mut last = 0;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        if id == last {
            continue; // one current decision cited through two of its revisions is one entry
        }
        last = id;
        let e = Entry { id, decision: r.get::<_, String>(1)? == "decision", corrected: r.get::<_, i64>(2)? > 1 || r.get::<_, i64>(5)? != id, held: r.get(6)?, title: r.get(3)?, at: r.get(4)? };
        h.total += 1;
        h.earlier += usize::from(!e.decision && e.id != head);
        if e.id <= after {
            continue;
        }
        if h.page.len() < limit {
            h.page.push(e);
        } else {
            h.left += 1;
        }
    }
    Ok(h)
}

/// `task timeline T3 [after 57]`: the compact index of one open task's history, oldest first, `PAGE` entries at a time, with the exact number
/// of entries left and the words that continue it. Labels only (one checkpoint entry's recorded attempts are `task timeline T3 #57`), read-only, and
/// judged again on every page.
fn timeline(conn: &Connection, ses: &Session, t: &Target, after: Option<&Target>, now: i64) -> rusqlite::Result<Out> {
    let o = match one(conn, ses, t)? {
        Ok(o) => o,
        Err(out) => return Ok(out),
    };
    let after = match after {
        Some(Target::Task(n)) => *n,
        _ => 0,
    };
    let h = history(conn, ses, o.task, o.head, now, after, PAGE)?;
    let mut lines = vec![format!("History of task T{} ({} entries, oldest first):", o.task, h.total)];
    for e in &h.page {
        let what = match (e.decision, e.corrected, e.id == o.head) {
            (true, true, _) => "decision, corrected; the earlier text is unavailable",
            (true, false, _) => "decision",
            (false, _, true) => "current",
            (false, ..) => "earlier",
        };
        lines.push(format!("- #{} {} {what}: {}", e.id, crate::inject::ymd(e.at), label_of(&e.title)));
    }
    if let (true, Some(last)) = (h.left > 0, h.page.last()) {
        lines.push(format!("{} more: \"task timeline T{} after {}\" continues.", h.left, o.task, last.id));
    }
    if h.page.iter().any(|e| !e.decision) {
        lines.push(format!("One checkpoint entry in detail: \"task timeline T{} #<id>\".", o.task));
    }
    Ok(Out { notice: Some("MemBaton: task history listed.".into()), lines, source: "list", ..Out::default() })
}

/// `task timeline T3 #57`: the recorded attempts and results (`verified`) of one checkpoint entry of that open task, with its origin and
/// date, and whether it is the current or an earlier version. Only entry `n` of this task's own history in this project and worktree qualifies (the same
/// read as the list, so a withdrawn, retired, expired, foreign or decision entry is the same fixed refusal); nothing else of the row is
/// shown, nothing is inferred, selected or recorded, and every call reads again.
fn detail(conn: &Connection, ses: &Session, t: &Target, n: i64, now: i64) -> rusqlite::Result<Out> {
    let o = match one(conn, ses, t)? {
        Ok(o) => o,
        Err(out) => return Ok(out),
    };
    let h = history(conn, ses, o.task, o.head, now, n - 1, 1)?;
    let Some(e) = h.page.first().filter(|e| e.id == n && !e.decision) else { return Ok(note(NO_ENTRY)) };
    let Some(r) = policy::row_any(conn, &ses.project_id, e.id)? else { return Ok(note(NO_ENTRY)) };
    let c = policy::Checkpoint::from_row(&r);
    let mut lines = vec![format!("Task T{} entry #{} ({}) {}:", o.task, e.id, if e.id == o.head { "current" } else { "earlier" }, crate::inject::head_line(&r))];
    if e.held {
        lines.push("The recorded attempts of this entry are withheld: it relied on a decision that is no longer current or can no longer be shown.".into());
        return Ok(Out { notice: Some("MemBaton: task entry shown.".into()), lines, source: "list", ..Out::default() });
    }
    if c.verified.is_empty() {
        lines.push("No attempts or results were recorded in this entry.".into());
    }
    for v in c.verified.iter().take(DETAIL_ITEMS) {
        lines.push(format!("- {}", crate::inject::cut(&v.replace('\n', " "), DETAIL_CHARS)));
    }
    if c.verified.len() > DETAIL_ITEMS {
        lines.push(format!("{} more recorded items are not shown.", c.verified.len() - DETAIL_ITEMS));
    }
    Ok(Out { notice: Some("MemBaton: task entry shown.".into()), lines, source: "list", ..Out::default() })
}

/// What an analysis would serve, or the answer that says why nothing: reads only, so P8d3 can look at the target before the prompt's
/// transaction and the same target is judged again inside it.
pub fn analysis_of(conn: &Connection, ses: &Session, t: Option<&Target>, now: i64) -> rusqlite::Result<Result<Serve, Out>> {
    let analysis = |head: i64, task: i64| Ok(Serve { task, head, read_only: true });
    if let Some(t) = t {
        return Ok(match one(conn, ses, t)? {
            // an explicit task of this very session is no earlier session: nothing else stands in for it
            Ok(o) if conn.query_row("SELECT host = ?2 AND session_id IS ?3 FROM memory WHERE id = ?1", params![o.head, ses.host.as_str(), ses.session_id], |r| r.get(0))? => Err(note(NO_PREVIOUS)),
            Ok(o) => analysis(o.head, o.task),
            Err(out) => Err(out),
        });
    }
    let rows = policy::newest_live_in_worktree(
        conn,
        &ses.project_id,
        now,
        "m.kind = 'checkpoint' AND m.worktree_id = ?3 AND NOT (m.host = ?4 AND m.session_id IS ?5)",
        &[&ses.worktree_id, &ses.host.as_str(), &ses.session_id],
        8,
    )?;
    for r in rows {
        if policy::eligible_source(conn, &ses.project_id, r.id)?.is_some() {
            return Ok(analysis(r.id, task_of(conn, ses, r.id)?));
        }
    }
    Ok(Err(note(NO_PREVIOUS)))
}

/// The task a checkpoint of this worktree is the head of, 0 when there is none: only a task and a row that name each other, in this
/// project and worktree, closed or not. A row's own `task_id` alone names nothing (a completed or older summary has none, a stale one
/// may point at another task's number).
pub fn task_of(conn: &Connection, ses: &Session, head: i64) -> rusqlite::Result<i64> {
    Ok(conn
        .query_row(
            &format!("SELECT t.id FROM task t JOIN memory m ON {} WHERE m.id = ?1 AND m.project_id = ?2 AND m.worktree_id = ?3", policy::TASK_HEAD_ON),
            params![head, ses.project_id, ses.worktree_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// The head row of a serve, judged again where it is served: this project and worktree, an active checkpoint that is live now (held or
/// not past its deadline), an eligible source, and (unless read-only) still the exact head of an open task.
pub fn head_row(conn: &Connection, ses: &Session, s: &Serve, now: i64) -> rusqlite::Result<Option<Row>> {
    let Some(r) = policy::eligible_source(conn, &ses.project_id, s.head)? else { return Ok(None) };
    let here = r.kind == "checkpoint" && r.worktree_id.as_deref() == Some(ses.worktree_id.as_str()) && r.state == "active" && r.expires_ms > now;
    if !here {
        return Ok(None);
    }
    if s.read_only {
        return Ok(Some(r));
    }
    Ok(open_task(conn, ses, s.task)?.filter(|o| o.head == s.head).map(|_| r))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A history read visits one task's rows by index and primary key, never the table: no step of the plan scans `memory`.
    #[test]
    fn the_history_read_scans_no_table() {
        let c = crate::db::open(std::path::Path::new(":memory:")).unwrap();
        let plan: Vec<String> = c
            .prepare(&format!("EXPLAIN QUERY PLAN {}", history_sql()))
            .unwrap()
            .query_map(params!["p", "w", 1, 0], |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // only the graph's own working sets (the candidates, the reached and blocked ids) are scanned; every table is reached by an index
        let scans: Vec<&String> = plan.iter().filter(|d| d.starts_with("SCAN")).collect();
        assert!(scans.iter().all(|d| ["SCAN candidates", "SCAN r", "SCAN b", "SCAN reach", "SCAN blocked", "SCAN stale", "SCAN CONSTANT"].iter().any(|ok| d.starts_with(ok))), "{plan:?}");
        assert!(plan.iter().all(|d| !d.contains("memory_live")), "{plan:?}");
        assert_eq!(plan.iter().filter(|d| d.contains("memory_task (task_id=?)")).count(), 2, "{plan:?}");
        assert!(plan.iter().any(|d| d.starts_with("SEARCH c USING INDEX") && d.contains("topic_key=?")), "a correction is found by the topic index: {plan:?}");
    }
}
