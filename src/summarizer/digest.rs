//! The digest path of a run (0022 spec sections 3 and 4): the turns of one attribution group are the input, a call is guarded by a
//! snapshot of (row, version), a malformed answer is retried once on its unit and then skipped, a policy hold binds to its rows, and the
//! transcript is read only for lineage (the scan) and, through `legacy`, to consume what was pending before 0022 without a call.
// reading: no prompt or answer text reaches a log, an error or a Debug output here; every log line is fixed or names a label of a safe form.

use super::*;
use crate::settings::Cap;

/// The session part of an input: its labels, separators, marker and turns (Unicode scalar values).
const TURNS_MAX: usize = 24_000;
/// What a look found to do.
pub(super) enum Work {
    /// A session whose pending state is that of before 0022: consumed without a call (D3).
    Legacy(Host, String),
    Call(Box<Call>),
}

/// The first session, in the order of a round, that the round has not examined: the flagged legacy sessions first (the flag alone selects them),
/// then, when `calls` (a call may be made now), the sessions with closed rows, handoffs first, each group newest Stop first. Only the name is
/// taken; it is judged at its turn.
pub(super) fn next_key(core: &Core, seen: &HashSet<Key>, calls: bool) -> rusqlite::Result<Option<Key>> {
    let conn = core.conn();
    let queries = [
        "SELECT host, session_id FROM session WHERE legacy=1 ORDER BY stop_seq DESC",
        "SELECT s.host, s.session_id FROM session s
          WHERE s.legacy=0
            AND EXISTS(SELECT 1 FROM turn t WHERE t.host=s.host AND t.session_id=s.session_id AND t.closed_ms IS NOT NULL)
          ORDER BY s.handoff DESC, s.stop_seq DESC",
    ];
    // while no call may be made (no backend, a stop or pause, the cap, a list error) only the flagged sessions are candidates: they need no provider
    for q in &queries[..if calls { 2 } else { 1 }] {
        let mut st = conn.prepare(q)?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let key: Key = (Host::parse(&r.get::<_, String>(0)?).unwrap_or(Host::Claude).as_str(), r.get(1)?);
            if !seen.contains(&key) {
                return Ok(Some(key));
            }
        }
    }
    Ok(None)
}

/// The next session of the round that is due, with its turn taken: each one looked at is marked examined for the round, due or not. The check
/// looks at `looks` candidates in all; it ends, the examined set kept, when they are used up, when the daemon stops or when a `summarizer test`
/// waits, which is read between candidates.
pub(super) fn next_due(core: &Core, s: &SummarizerSettings, w: i64, round: &mut HashSet<Key>, looks: &mut usize, calls: bool) -> rusqlite::Result<Option<Work>> {
    while *looks > 0 {
        if core.summarizer.stopping() || core.summarizer.tests.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            return Ok(None);
        }
        let Some((host, sid)) = next_key(core, round, calls)? else { break };
        round.insert((host, sid.clone()));
        *looks -= 1;
        core.summarizer.probe("examine");
        let host = Host::parse(host).unwrap_or(Host::Claude);
        // U120: the marker, then a Codex copy's own first header, before any row or file of the session is looked at
        if exclusion::gate(core, host, &sid)? {
            continue;
        }
        // no call is dispatched for a flagged session before its completion (its path and position may be NULL)
        let legacy: Option<bool> = core.conn().query_row("SELECT legacy=1 FROM session WHERE host=?1 AND session_id=?2", params![host.as_str(), sid], |r| r.get(0)).optional()?;
        match legacy {
            None => continue,
            Some(true) => return Ok(Some(Work::Legacy(host, sid))),
            Some(false) if !calls => continue,
            Some(false) => {}
        }
        let row = core
            .conn()
            .query_row(&format!("SELECT {PENDING_COLUMNS} FROM session WHERE host=?1 AND session_id=?2"), params![host.as_str(), sid], pending_of)
            .optional()?;
        let Some(mut p) = row else { continue };
        // a shorter source restarts its position first, whatever else decides whether the session is called now
        if !rebase_seen(core, &mut p)? {
            continue;
        }
        if held(core, &mut p, w)? || p.retry.is_some_and(|r| r > w) {
            continue;
        }
        p.bind = bind_of(&core.conn(), host.as_str(), &sid)?;
        let Some(mut call) = pick(core, s, &mut p, w)? else { continue };
        if !scanned(core, &mut call)? {
            continue;
        }
        return Ok(Some(Work::Call(Box::new(call))));
    }
    Ok(None)
}

/// A closed turn as a look reads it: its identity and version, its group keys, its attribution and the lengths of its texts (never the texts).
#[derive(Clone)]
struct Row {
    turn: i64,
    version: i64,
    captured_ms: i64,
    closed_ms: i64,
    task: Option<i64>,
    epoch: i64,
    worktree: String,
    stop: Option<(String, String, Option<String>)>,
    unit: Option<i64>,
    prompt: Option<usize>,
    answer: Option<usize>,
}

fn closed_rows(conn: &Connection, host: &str, sid: &str) -> rusqlite::Result<Vec<Row>> {
    let mut st = conn.prepare_cached(
        "SELECT turn, version, closed_ms, task_id, task_epoch, worktree_id, stop_worktree, stop_branch, stop_head, retry_unit, length(prompt), length(answer), captured_ms
           FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NOT NULL ORDER BY turn",
    )?;
    let rows = st.query_map(params![host, sid], |r| {
        let stop: Option<String> = r.get(6)?;
        Ok(Row {
            turn: r.get(0)?,
            version: r.get(1)?,
            closed_ms: r.get(2)?,
            task: r.get(3)?,
            epoch: r.get(4)?,
            worktree: r.get(5)?,
            stop: stop.map(|w| Ok::<_, rusqlite::Error>((w, r.get::<_, Option<String>>(7)?.unwrap_or_else(|| UNKNOWN_BRANCH.into()), r.get(8)?))).transpose()?,
            unit: r.get(9)?,
            prompt: r.get::<_, Option<i64>>(10)?.map(|n| n as usize),
            answer: r.get::<_, Option<i64>>(11)?.map(|n| n as usize),
            captured_ms: r.get(12)?,
        })
    })?;
    rows.collect()
}

/// One call to make: the session as the look read it with the group's own task, worktree and Stop attribution, and the snapshot.
pub(super) struct Call {
    pub(super) p: Pending,
    rows: Vec<Row>,
    /// The snapshot is a retry unit: a malformed answer for it was seen once.
    unit: bool,
    /// What the scan judged and the call stands on until an attempt uses it (`scanned` sets it).
    src: std::cell::RefCell<Src>,
}

/// The first attribution group of a session, as a call: closed rows cut at a change of task, epoch or worktree, oldest group first; the
/// exact retry unit while one exists. None: nothing is due (no closed row, the session in use, no Stop attribution stored yet).
pub(super) fn pick(core: &Core, s: &SummarizerSettings, p: &mut Pending, w: i64) -> rusqlite::Result<Option<Call>> {
    let (rows, open) = {
        let conn = core.conn();
        let open: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NULL)", params![p.host.as_str(), p.session_id], |r| r.get(0))?;
        (closed_rows(&conn, p.host.as_str(), &p.session_id)?, open)
    };
    let Some(head) = rows.first() else { return Ok(None) };
    let key = |r: &Row| (r.task, r.epoch, r.worktree.clone());
    let group: Vec<Row> = rows.iter().take_while(|r| key(r) == key(head)).cloned().collect();
    let unit = group.iter().find_map(|r| r.unit);
    let snap: Vec<Row> = match unit {
        Some(u) => group.into_iter().filter(|r| r.unit == Some(u)).collect(),
        None => group,
    };
    // known expired input is not sent, whatever keeps it from being deleted yet (a physical deletion hold): no progress until the drop removes it
    if turn::expired_known(core, &core.conn(), w, snap.iter().map(|r| r.closed_ms))? {
        return Ok(None);
    }
    // the idle and handoff triggers stay; the size trigger is gone
    let idle = w - p.last_seen_ms.max(mtime_ms(Path::new(&p.path)).unwrap_or(0)) >= i64::from(s.idle_minutes) * MINUTE;
    if !(p.handoff || (!open && idle)) {
        return Ok(None);
    }
    // a group whose last row has no stored attribution is not due
    let Some((worktree, branch, head_sha)) = snap.last().and_then(|r| r.stop.clone()) else { return Ok(None) };
    (p.stop_worktree, p.stop_branch, p.stop_head) = (worktree, branch, head_sha);
    p.task_sel = (snap[0].task, snap[0].epoch);
    Ok(Some(Call { p: p.clone(), rows: snap, unit: unit.is_some(), src: std::cell::RefCell::new(Src::Null) }))
}

/// Whether the session is still bound as the look read it: the same stored path, project and current worktree (`p.worktree`, the live value at
/// selection), no pending state of before 0022, no rebase since the selection (the binding fact) and not switched off. A move of the worktree before the look is legitimate (the older group
/// keeps its own `stop_worktree`); one between selection and an attempt or the finish invalidates the look. The group's task selection is no
/// part of it, and a hook that only appended (`hook_seq`) leaves it.
fn bound_ok(core: &Core, conn: &Connection, p: &Pending) -> rusqlite::Result<bool> {
    let (h, sid) = (p.host.as_str(), p.session_id.as_str());
    let path = (!p.path.is_empty()).then_some(p.path.as_str());
    let same: bool = conn
        .query_row("SELECT transcript_path IS ?3 AND project_id=?4 AND worktree_id=?5 AND legacy=0 FROM session WHERE host=?1 AND session_id=?2", params![h, sid, path, p.project_id, p.worktree], |r| r.get(0))
        .optional()?
        .unwrap_or(false);
    Ok(same && bind_of(conn, h, sid)? == p.bind && !exclusion::is_off(conn, &core.summarizer.home, h, sid)?)
}

/// The first switch of the session's selection after the group of `c`: the epoch of the next waiting group of another selection, or of the live
/// selection when it moved on; `i64::MAX` when none did.
pub(super) fn next_switch(conn: &Connection, p: &Pending, last: i64) -> rusqlite::Result<i64> {
    let (h, sid) = (p.host.as_str(), p.session_id.as_str());
    let epoch = p.task_sel.1;
    let later: Option<i64> = conn.query_row(
        "SELECT min(task_epoch) FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NOT NULL AND turn > ?3 AND task_epoch > ?4",
        params![h, sid, last, epoch],
        |r| r.get(0),
    )?;
    let live: Option<i64> = conn.query_row("SELECT task_epoch FROM session WHERE host=?1 AND session_id=?2 AND task_epoch > ?3", params![h, sid, epoch], |r| r.get(0)).optional()?;
    Ok(later.into_iter().chain(live).min().unwrap_or(i64::MAX))
}

/// Whether every row of the snapshot still exists, closed, with the version it had.
fn snapshot_ok(conn: &Connection, host: &str, sid: &str, rows: &[Row]) -> rusqlite::Result<bool> {
    let mut st = conn.prepare_cached("SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4 AND closed_ms IS NOT NULL")?;
    for r in rows {
        if !st.exists(params![host, sid, r.turn, r.version])? {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---- the policy hold of a digest call ----

/// Whether the session waits at a policy hold. The hold names the rows of the refused snapshot (turn number and capture time, so a number used
/// again later is another row): appends and restarts leave it,
/// the restoration of its event releases it, and it ends with the rows (all of them deleted).
fn held(core: &Core, p: &mut Pending, w: i64) -> rusqlite::Result<bool> {
    let Some(h) = &p.hold else { return Ok(false) };
    let ids: Vec<(i64, i64)> = h.record_sha.as_deref().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
    let conn = core.conn();
    let mut alive = false;
    for (t, at) in &ids {
        alive |= conn.query_row("SELECT EXISTS(SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND captured_ms=?4)", params![p.host.as_str(), p.session_id, t, at], |r| r.get::<_, bool>(0))?;
    }
    let restored = h.settings_sha.as_deref().is_some_and(|e| policy::event_restored(&conn, &p.project_id, e, w).unwrap_or(false));
    if alive && !restored {
        return Ok(true);
    }
    conn.execute(&format!("UPDATE session SET {RESET_HOLD} WHERE host=?1 AND session_id=?2 AND hold_reason IS NOT NULL"), params![p.host.as_str(), p.session_id])?;
    drop(conn);
    p.hold = None;
    Ok(false)
}

// ---- the lineage-only scan ----

pub(super) enum Judged {
    /// The range up to this end was judged on the file in this state: nothing in it excludes the session.
    Done(u64, FileAt, Noted),
    /// Not finished at this look (a scan under way, a change, a marker that cannot be looked at, a database that said no).
    Wait,
    /// The lineage excludes the session, or a marker of a listed session cannot be looked at.
    Off,
}

/// The labels a scan newly saw in the records it consumed. They are stored with the move of the position that completes the scan, in its own
/// transaction (a scan that is abandoned, excludes the session or does not land stores and logs nothing), never one write per line.
#[derive(Debug, Clone, Default)]
pub(super) struct Noted {
    new: Vec<String>,
    seen: HashSet<String>,
}

/// The meta key prefix of a session's logged labels: a digest of the session under its own domain, so no raw session id is kept.
fn label_prefix(host: &str, sid: &str) -> String {
    format!("summary_label_{}_", &scope::sha256_hex(format!("membaton-session-label-v1\0{host}\0{sid}").as_bytes())[..32])
}

/// The binding fact of a session: the hook (or rebase) that last restarted its position, a digest key of its own that goes with the
/// labels (`forget_labels`: prune, opt-out). A call records it when its session is selected; the same value later is the same binding, whatever hooks came since (a prompt
/// or a Stop), and another one is an actual rebase (a path that went away and came back included).
fn bind_key(host: &str, sid: &str) -> String {
    format!("summary_bind_{}", &scope::sha256_hex(format!("membaton-session-label-v1\0{host}\0{sid}").as_bytes())[..32])
}

pub(crate) fn note_rebase(tx: &Connection, host: &str, sid: &str, seq: i64) -> rusqlite::Result<()> {
    tx.execute("INSERT INTO meta(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![bind_key(host, sid), seq.to_string()])?;
    Ok(())
}

pub(super) fn bind_of(conn: &Connection, host: &str, sid: &str) -> rusqlite::Result<i64> {
    Ok(db::meta_get(conn, &bind_key(host, sid))?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// What the summarizer remembered of a session's logged labels goes with the session (prune, opt-out).
pub(crate) fn forget_labels(conn: &Connection, host: &str, sid: &str) -> rusqlite::Result<()> {
    let p = label_prefix(host, sid);
    conn.execute("DELETE FROM meta WHERE k >= ?1 AND k < ?2", params![p, format!("{p}~")])?;
    conn.execute("DELETE FROM meta WHERE k=?1", [bind_key(host, sid)])?;
    Ok(())
}

/// Notes an unknown record's label for the end of the scan, unless it is logged already: the record of a logged label is a digest of the label
/// under the session's own prefix (never the label), so a restart or an emptied cache does not write the line again.
fn note_label(core: &Core, host: Host, sid: &str, label: String, noted: &mut Noted) {
    if noted.seen.contains(&label) || core.summarizer.labels.lock().unwrap_or_else(|e| e.into_inner()).contains(&(host.as_str(), sid.to_string(), label.clone())) {
        return;
    }
    noted.seen.insert(label.clone());
    noted.new.push(label);
}

/// Stores the labels of a completed scan inside the transaction that moves the position (an error leaves both undone); the labels that were
/// not stored before are returned for `announce` once it commits.
fn store_labels(tx: &Connection, host: Host, sid: &str, noted: &Noted) -> rusqlite::Result<Vec<String>> {
    let prefix = label_prefix(host.as_str(), sid);
    let mut fresh = vec![];
    for l in &noted.new {
        let key = format!("{prefix}{}", scope::sha256_hex(format!("membaton-label-v1\0{l}").as_bytes()));
        if tx.execute("INSERT OR IGNORE INTO meta(k, v) VALUES (?1, '1')", [key])? == 1 {
            fresh.push(l.clone());
        }
    }
    Ok(fresh)
}

/// After the commit: the labels are remembered in memory, and each newly stored one is logged once (fixed text, never a payload, a path or an id).
fn announce(core: &Core, host: Host, sid: &str, noted: &Noted, fresh: Vec<String>) {
    core.summarizer.labels.lock().unwrap_or_else(|e| e.into_inner()).extend(noted.new.iter().map(|l| (host.as_str(), sid.to_string(), l.clone())));
    for l in fresh {
        log(core, host.as_str(), &format!("{CONSUMED_UNKNOWN}{l} was consumed"));
    }
}

/// What one look of the lineage scan may still read: the windows it may begin (the scan before a call and the flagged legacy one are bounded by
/// these, as ever) and the bytes it may read in all (the background judgment of 0026 is bounded by these across every source of a check). A
/// scan that reaches either keeps its place and goes on at the next look.
#[derive(Debug, Clone, Copy)]
pub(super) struct Left {
    pub(super) windows: usize,
    pub(super) bytes: u64,
}

impl Left {
    /// The look of a call's scan or of the legacy one: `WINDOWS_PER_LOOK` windows, no limit of bytes beyond them.
    pub(super) fn look() -> Left {
        Left { windows: WINDOWS_PER_LOOK, bytes: u64::MAX }
    }

    /// The background judgment: no limit of windows, `bytes` in all.
    pub(super) fn background(bytes: u64) -> Left {
        Left { windows: usize::MAX, bytes }
    }
}

/// The chunk in which the end of a file and the rest of an over-long line are looked for.
const CHUNK: u64 = 64 * 1024;

/// Exactly `n` bytes of the file at `from` (the one place the judgment reads a transcript from: a debug build reports each read to the test probe).
fn read_at(core: &Core, p: &Path, from: u64, n: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    core.summarizer.probe(&format!("read {n}"));
    let mut f = std::fs::File::open(p)?;
    f.seek(SeekFrom::Start(from))?;
    let mut buf = vec![0u8; n as usize];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Reads `[from, E)` of the transcript, E the end of the last complete line when the look began, and judges every line: a whole lineage record
/// of this session that lists an excluded session excludes it, a marker that cannot be looked at moves nothing, and any other record (unknown ones
/// included, each noted by its label) is consumed. Every read is charged to `left` before it is made (a read that fails partway has been paid for): the search of E (backwards from the end of the file, in
/// chunks), each window of at most 8 MiB and the rest of an over-long line, which is left out, as a run does. A scan that has no more to spend
/// keeps where it stands (what it located, how far it judged, whether it is inside an over-long line) and resumes there at the next look while the
/// file is the same one; an unfinished line is never taken as judged, and neither the boundary nor a lineage record is passed over to save reads.
pub(super) fn judge_lineage(core: &Core, host: Host, sid: &str, b: &Basis, from: u64, left: &mut Left) -> rusqlite::Result<Judged> {
    let (key, path): (Key, &str) = ((host.as_str(), sid.to_string()), &b.path);
    let scans = || core.summarizer.stale.lock().unwrap_or_else(|e| e.into_inner());
    let abandon = |r: Judged| {
        scans().remove(&key);
        Ok(r)
    };
    let p = Path::new(path);
    // the session's own gate comes first: while it cannot be looked at (or is shut) nothing of its file is read or concluded
    let gate = || exclusion::state(&core.conn(), &core.summarizer.home, host.as_str(), sid).map(|s| s == exclusion::State::Normal);
    if !gate()? {
        return abandon(Judged::Wait);
    }
    let Ok(Some(file)) = file_at(p) else { return abandon(Judged::Wait) };
    // a scan under way stands only on the very file it began on: any change of identity, length or time (an append, a rewrite of the same
    // length, a larger replacement) makes what was judged no evidence, and the range is judged again from its start
    let kept = scans().get(&key).filter(|c| c.from == from && c.file == file).cloned();
    // a file that cannot be opened (a folder, a file the host holds locked) waits, whatever its length says
    if kept.is_none() && std::fs::File::open(p).is_err() {
        return abandon(Judged::Wait);
    }
    let mut c = kept.unwrap_or(StaleScan { from, end: 0, file, next: from, locate: Some(file.1), skipping: false, noted: Noted::default() });
    let stop = || core.summarizer.stopping() || core.summarizer.tests.load(std::sync::atomic::Ordering::SeqCst) > 0;
    // E: the end of the last complete line (0 when there is none), searched backwards from where the search stands
    while let Some(at) = c.locate {
        if at == 0 {
            (c.end, c.locate) = (0, None);
            break;
        }
        if left.bytes == 0 || stop() {
            scans().insert(key, c);
            return Ok(Judged::Wait);
        }
        let n = at.min(CHUNK).min(left.bytes);
        // the bytes are reserved before the read, so a read that fails partway has been charged all the same
        left.bytes -= n;
        let Ok(buf) = read_at(core, p, at - n, n) else { return abandon(Judged::Wait) };
        match buf.iter().rposition(|&x| x == b'\n') {
            Some(i) => (c.end, c.locate) = (at - n + i as u64 + 1, None),
            None => c.locate = Some(at - n),
        }
    }
    c.next = c.next.min(c.end);
    let unchanged = |n: &str| redact::redact(n, &Opts { entropy: true, daemon_token: Some(&core.token) }) == n;
    while c.next < c.end {
        // the rest of an over-long line belongs to the window that began it
        if (left.windows == 0 && !c.skipping) || left.bytes == 0 || stop() {
            scans().insert(key, c);
            return Ok(Judged::Wait);
        }
        if c.skipping {
            // inside an over-long line: on to its LF (it is a complete line, so E lies beyond it), the line left out
            let n = (c.end - c.next).min(CHUNK).min(left.bytes);
            left.bytes -= n;
            let Ok(buf) = read_at(core, p, c.next, n) else { return abandon(Judged::Wait) };
            match buf.iter().position(|&x| x == b'\n') {
                Some(i) => (c.next, c.skipping) = (c.next + i as u64 + 1, false),
                None => c.next += n,
            }
            continue;
        }
        left.windows -= 1;
        core.summarizer.probe("skip-window");
        if !gate()? {
            return abandon(Judged::Wait);
        }
        let n = (c.end - c.next).min(transcript::WINDOW).min(left.bytes);
        left.bytes -= n;
        let Ok(text) = read_at(core, p, c.next, n) else { return abandon(Judged::Wait) };
        let Some(last) = text.iter().rposition(|&x| x == b'\n') else {
            if n == transcript::WINDOW {
                // 8 MiB without an LF: an over-long line, left out as a run does, up to its LF
                (c.next, c.skipping) = (c.next + n, true);
                continue;
            }
            if n < c.end - c.next {
                // the budget cut this window inside a line: nothing of it is judged, the next look reads it whole
                continue;
            }
            // no complete line where the judgment saw one: the file changed
            return abandon(Judged::Wait);
        };
        // every complete line is a record, a blank one included; the LF that ends the last one starts no further record
        let body = &text[..=last];
        for line in body.strip_suffix(b"\n").unwrap_or(body).split(|&x| x == b'\n') {
            match transcript::scan_class(host, sid, line, &|t: &str| t.to_string()) {
                // the ordinary rules: only a whole lineage record of this session proves anything
                Class::Derived(ids) => match exclusion::inherit_state(core, host, &ids.0)? {
                    exclusion::State::Normal => {}
                    exclusion::State::Unsure => return abandon(Judged::Wait),
                    // the exclusion is irreversible: it lands only over the binding and the file this judgment stands on
                    exclusion::State::Off => {
                        let file = c.file;
                        let landed = exclusion::turn_off_if(core, host.as_str(), sid, &|tx| judgment_stands(core, tx, host, sid, b, &file))?;
                        return abandon(if landed { Judged::Off } else { Judged::Wait });
                    }
                },
                Class::Unknown(_) => note_label(core, host, sid, transcript::label(host, line, &unchanged), &mut c.noted),
                Class::Items(_) | Class::Left => {}
            }
        }
        c.next += last as u64 + 1;
    }
    // the file the judgment stood on is still the one there: otherwise nothing was judged
    if !matches!(file_at(p), Ok(Some(f)) if f == c.file) {
        return abandon(Judged::Wait);
    }
    scans().remove(&key);
    Ok(Judged::Done(c.end, c.file, c.noted))
}

/// The session as a judgment read it: what its conclusions and its position move stand on (spec section 4).
#[derive(Debug, Clone)]
pub(super) struct Basis {
    path: String,
    hook_seq: i64,
    project: String,
    /// The stored position (None: not established).
    pos: Option<i64>,
    legacy: bool,
}

/// What a scan judged about the source, kept until an attempt uses it: no stored path, no file at the path, or the file in the state judged,
/// with the position before the scan and the one it moved to (`from`, `to`).
#[derive(Debug, Clone)]
pub(super) enum Src {
    Null,
    Absent,
    At { file: FileAt, from: Option<i64>, to: Option<i64> },
}

/// Whether the session is still bound as a judgment read it (the path, hook generation, project, position and legacy state) and not switched
/// off or uncertain: the one guard of every update a judgment makes (its conclusion, its position, taking its position back). Checked on the
/// transaction that writes.
fn binding_stands(core: &Core, tx: &Connection, host: Host, sid: &str, b: &Basis) -> rusqlite::Result<bool> {
    let same: bool = tx
        .query_row(
            "SELECT transcript_path=?3 AND hook_seq=?4 AND project_id=?5 AND summary_offset IS ?6 AND legacy=?7 FROM session WHERE host=?1 AND session_id=?2",
            params![host.as_str(), sid, b.path, b.hook_seq, b.project, b.pos, b.legacy],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false);
    Ok(same && !exclusion::is_off(tx, &core.summarizer.home, host.as_str(), sid)?)
}

/// `binding_stands`, and its file is the one judged: checked on the transaction that records a conclusion that cannot be taken back.
fn judgment_stands(core: &Core, tx: &Connection, host: Host, sid: &str, b: &Basis, file: &FileAt) -> rusqlite::Result<bool> {
    Ok(binding_stands(core, tx, host, sid, b)? && matches!(file_at(Path::new(&b.path)), Ok(Some(f)) if f == *file))
}

fn basis_of(p: &Pending) -> Basis {
    Basis { path: p.path.clone(), hook_seq: p.hook_seq, project: p.project_id.clone(), pos: (!p.pos_null).then_some(p.offset as i64), legacy: false }
}

/// The scan before a digest call (spec section 4): the range from the session's position (byte 0 while none is established) to the end of
/// the last complete line seen at this look is judged, then the position moves there (guarded). None: the call waits. A stored path with no
/// file at it (NotFound only) or no stored path is an empty scan; a source that is there and cannot be looked at waits, whatever the position.
fn scan_source(core: &Core, host: Host, sid: &str, b: &Basis) -> rusqlite::Result<Option<Src>> {
    // the check's own scan is this session's judgment for now (0026): the background one leaves it to the next check
    core.summarizer.examined.lock().unwrap_or_else(|e| e.into_inner()).insert((host.as_str(), sid.to_string()));
    if b.path.is_empty() {
        return Ok(Some(Src::Null));
    }
    match file_at(Path::new(&b.path)) {
        Ok(None) => return absent(core, host, sid, b),
        Err(_) => return Ok(None),
        Ok(Some(_)) => {}
    }
    let from = b.pos.map_or(0, |o| o.max(0) as u64);
    let mut left = Left::look();
    let Judged::Done(end, file, noted) = judge_lineage(core, host, sid, b, from, &mut left)? else { return Ok(None) };
    if end <= from && (b.pos.is_some() || end == 0) {
        return Ok(Some(Src::At { file, from: b.pos, to: b.pos }));
    }
    core.summarizer.probe("scan-commit");
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // the judgment moves the position only while the file is the one judged and the session is the one read
    if !judgment_stands(core, &tx, host, sid, b, &file)? {
        return Ok(None);
    }
    let n = tx.execute(
        "UPDATE session SET summary_offset=?4, summary_item=0 WHERE host=?1 AND session_id=?2 AND transcript_path=?3 AND summary_offset IS ?5 AND legacy=0
           AND hook_seq=?6 AND project_id=?7",
        params![host.as_str(), sid, b.path, end as i64, b.pos, b.hook_seq, b.project],
    )?;
    if n != 1 {
        return Ok(None);
    }
    // the labels of the scan land with the position, or neither does
    let fresh = store_labels(&tx, host, sid, &noted)?;
    tx.commit()?;
    announce(core, host, sid, &noted, fresh);
    Ok(Some(Src::At { file, from: b.pos, to: Some(end as i64) }))
}

/// A source observed absent: the cursor it leaves proves nothing of a file that may come back at a later look (a longer one included), so a
/// conversation that began here has its cursor taken back to byte 0 now (the ranges older checkpoints refer to are withdrawn as at a rewind) and
/// the next look judges whatever returns from its start; a file that stays absent is an empty scan every time. A session first seen inside a
/// conversation keeps its start (it never reads the history it inherited). Guarded by the binding that saw the absence, so it never moves
/// the position of another one; a binding that changed gives no call at this look.
fn absent(core: &Core, host: Host, sid: &str, b: &Basis) -> rusqlite::Result<Option<Src>> {
    let at = b.pos.unwrap_or(0);
    core.summarizer.probe("scan-absent");
    if at <= 0 {
        return Ok(Some(Src::Absent));
    }
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !binding_stands(core, &tx, host, sid, b)? {
        return Ok(None);
    }
    if exclusion::mid_kind(&tx, host.as_str(), sid)?.is_none() {
        tx.execute("UPDATE session SET summary_offset=0, summary_item=0 WHERE host=?1 AND session_id=?2", params![host.as_str(), sid])?;
        excerpt::note_rewind(&tx, host.as_str(), sid, at as u64, false)?;
    }
    tx.commit()?;
    Ok(Some(Src::Absent))
}

/// The look's scan for a call: false, the call waits.
pub(super) fn scanned(core: &Core, c: &mut Call) -> rusqlite::Result<bool> {
    let p = &c.p;
    let Some(src) = scan_source(core, p.host, &p.session_id, &basis_of(p))? else { return Ok(false) };
    if let Src::At { to: Some(to), .. } = &src {
        c.p.offset = *to as u64;
        c.p.pos_null = false;
    }
    *c.src.borrow_mut() = src;
    Ok(true)
}

/// Takes the position back to where the changed source is judged again from, for the binding that was selected: the same path and project, no
/// rebase since (`p.bind`) and, for a judgment that moved it, the position it left, under whatever hook generation the session has now (a
/// prompt or a Stop is not a rebase); not switched off (`binding_stands`). A conversation that began here goes back to byte 0 (what a changed
/// file held before the old position is not proven by that position or by a longer file, and a position set over a file that was not there
/// proves nothing of the one that came); one first seen inside a conversation stays where its scan began, never going into the history it
/// inherited. Moving a consumed position away from a file that was replaced or shortened is a real rewind: the ranges older checkpoints refer
/// to are withdrawn as at a shrink. False: the session is bound otherwise now and nothing moved.
fn rewind(core: &Core, p: &Pending, src: &Src, now: &std::io::Result<Option<FileAt>>) -> rusqlite::Result<bool> {
    // the position the judgment left (None: it moved nothing, whatever the position is now) and where a mid-conversation session goes back to
    let (left, from, file) = match src {
        Src::At { file, from, to, .. } => (*to, *from, Some(file)),
        Src::Absent => (None, None, None),
        Src::Null => return Ok(true),
    };
    let (host, sid) = (p.host, p.session_id.as_str());
    core.summarizer.probe("rewind");
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mid = exclusion::mid_kind(&tx, host.as_str(), sid)?.is_some();
    let live: Option<Basis> = tx
        .query_row(
            "SELECT hook_seq, summary_offset FROM session WHERE host=?1 AND session_id=?2 AND transcript_path=?3 AND project_id=?4 AND legacy=0",
            params![host.as_str(), sid, p.path, p.project_id],
            |r| Ok(Basis { path: p.path.clone(), hook_seq: r.get(0)?, project: p.project_id.clone(), pos: r.get(1)?, legacy: false }),
        )
        .optional()?;
    let Some(b) = live else { return Ok(false) };
    // the binding generation of the look, read inside this transaction: a rebase since the check that passed (a path that went away and came back
    // included) leaves the new binding's position alone, whatever the path, project and position now say
    if bind_of(&tx, host.as_str(), sid)? != p.bind {
        return Ok(false);
    }
    if matches!(src, Src::At { .. }) && b.pos != left {
        return Ok(false);
    }
    let at = b.pos.unwrap_or(0);
    let target = if mid { from.filter(|_| left.is_some()) } else { Some(0) };
    if (mid && left.is_none()) || target == b.pos || (b.pos.is_none() && target == Some(0)) {
        return Ok(true);
    }
    if !binding_stands(core, &tx, host, sid, &b)? {
        return Ok(false);
    }
    tx.execute("UPDATE session SET summary_offset=?3, summary_item=0 WHERE host=?1 AND session_id=?2", params![host.as_str(), sid, target])?;
    let real = match (now, file) {
        (Ok(Some(f)), Some(file)) => f.0 != file.0 || f.1 < at as u64,
        (Err(_), _) => false,
        _ => true,
    };
    if target == Some(0) && at > 0 && real {
        excerpt::note_rewind(&tx, host.as_str(), sid, at as u64, false)?;
    }
    tx.commit()?;
    Ok(true)
}

/// Whether the source is as the scan left it, right before an attempt uses the judgment. When it changed (a rewrite, a replacement, a file
/// that appeared or went, an append), the position the scan moved is taken back and the range is judged anew by the rules of a look, a few
/// times at most; false (no attempt, nothing charged, the position where the next look judges it) when it does not settle or cannot be judged.
pub(super) fn source_holds(core: &Core, c: &Call) -> rusqlite::Result<bool> {
    let p = &c.p;
    for round in 0..3 {
        let src = c.src.borrow().clone();
        if matches!(src, Src::Null) {
            return Ok(true);
        }
        // an excluded or abandoned session, or a snapshot that is gone, is never read again or has its position moved by an old judgment
        {
            let conn = core.conn();
            if !bound_ok(core, &conn, p)? || !snapshot_ok(&conn, p.host.as_str(), &p.session_id, &c.rows)? {
                return Ok(false);
            }
        }
        let now = file_at(Path::new(&p.path));
        if match (&src, &now) {
            (Src::Absent, Ok(None)) => true,
            (Src::At { file, .. }, Ok(Some(f))) => f == file,
            _ => false,
        } {
            return Ok(true);
        }
        // the evidence no longer holds (a rebase since the selection, which ends the look, was ruled out by `bound_ok` above): the position goes
        // back first (also when the file cannot be looked at now), then the range is judged again
        if !rewind(core, p, &src, &now)? {
            return Ok(false);
        }
        if round == 2 || now.is_err() {
            return Ok(false);
        }
        let live: Option<Basis> = core
            .conn()
            .query_row(
                "SELECT hook_seq, project_id, summary_offset FROM session WHERE host=?1 AND session_id=?2 AND transcript_path=?3 AND legacy=0",
                params![p.host.as_str(), p.session_id, p.path],
                |r| Ok(Basis { path: p.path.clone(), hook_seq: r.get(0)?, project: r.get(1)?, pos: r.get(2)?, legacy: false }),
            )
            .optional()?
            .filter(|b| b.project == p.project_id);
        let Some(b) = live else { return Ok(false) };
        match scan_source(core, p.host, &p.session_id, &b)? {
            Some(s) => *c.src.borrow_mut() = s,
            None => return Ok(false),
        }
    }
    Ok(false)
}

// ---- 0026 item 4: the judgment of a source for the recent turns ----

/// The background judgment of one session's source, with no provider and no call: the exclusion gate (marker and Codex copy header), then the
/// lineage scan of the range from the source's allowed start boundary through the end of the last complete line, by the very rules a call's scan
/// applies. What it established (the stored path it stood on, the session's rebase generation, the file's identity, length and modification time,
/// the judged range) is kept in this process's memory for the hook to recheck; a restart drops it, so a cursor an earlier daemon left proves
/// nothing. It commits the cursor as a scan does but only forward, never moves the summarizer's progress back, and stands aside while the
/// session has a run in progress. A source whose boundary cannot be recovered stays withheld. A file that changed in any way (an append
/// included) is judged again from the boundary, never from where an earlier judgment ended: a cursor is no proof of the bytes before it. `left`
/// is the windows the caller's look still may read; a judgment the budget cuts off resumes at the next look.
pub(super) fn judge_recent(core: &Core, host: Host, sid: &str, left: &mut Left) -> rusqlite::Result<()> {
    let (h, ev) = (host.as_str(), &core.summarizer.judged);
    let _one = core.summarizer.judge.lock().unwrap_or_else(|e| e.into_inner());
    if core.summarizer.running.lock().unwrap_or_else(|e| e.into_inner()).contains(&(h, sid.to_string())) {
        return Ok(());
    }
    type Row = (Option<String>, Option<i64>, i64, String, bool, bool);
    let row: Option<Row> = core
        .conn()
        .query_row(
            "SELECT transcript_path, summary_offset, hook_seq, project_id, hold_reason IS NOT NULL, legacy=1 FROM session s
              WHERE host=?1 AND session_id=?2 AND EXISTS(SELECT 1 FROM turn t WHERE t.host=s.host AND t.session_id=s.session_id AND t.closed_ms IS NOT NULL)",
            params![h, sid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((path, pos, hook_seq, project, held, legacy)) = row else {
        ev.forget(h, sid);
        return Ok(());
    };
    // a held session has no eligible turn, and a flagged one is consumed by its own look
    if held || legacy {
        return Ok(());
    }
    // U120: the marker, then a Codex copy's own first header, before the file of the session is read for anything
    if exclusion::gate(core, host, sid)? {
        ev.forget(h, sid);
        return Ok(());
    }
    let (bind, mid) = {
        let conn = core.conn();
        (bind_of(&conn, h, sid)?, exclusion::mid_kind(&conn, h, sid)?)
    };
    let boundary = path.as_deref().and_then(|p| ev.start(h, sid, p)).or_else(|| (mid.is_none() && bind == 0).then_some(0));
    let (Some(path), Some(pos), Some(boundary)) = (path, pos, boundary) else {
        ev.forget(h, sid);
        return Ok(());
    };
    let Ok(Some(now)) = file_at(Path::new(&path)) else {
        ev.forget(h, sid);
        return Ok(());
    };
    // any change of the file (identity, length or time, an append included) leaves the earlier judgment no proof of the bytes before its end:
    // the range is judged again from the allowed start boundary, and the source is withheld until that judgment is whole
    if ev.judgment(h, sid).is_some_and(|j| j.path == path && j.bind == bind && j.from <= boundary && j.file == now) {
        return Ok(());
    }
    let b = Basis { path: path.clone(), hook_seq, project, pos: Some(pos), legacy: false };
    let (end, file, noted) = match judge_lineage(core, host, sid, &b, boundary, left)? {
        Judged::Done(end, file, noted) => (end, file, noted),
        Judged::Off => {
            ev.forget(h, sid);
            return Ok(());
        }
        Judged::Wait => return Ok(()),
    };
    core.summarizer.probe("judge-commit");
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // the judgment stands only while the file is the one judged, the session is the one read and the binding generation is the one it stood on
    if !judgment_stands(core, &tx, host, sid, &b, &file)? || bind_of(&tx, h, sid)? != bind {
        return Ok(());
    }
    if (pos as u64) < end {
        let n = tx.execute(
            "UPDATE session SET summary_offset=?4, summary_item=0 WHERE host=?1 AND session_id=?2 AND transcript_path=?3 AND summary_offset IS ?5 AND legacy=0
               AND hook_seq=?6 AND project_id=?7",
            params![h, sid, b.path, end as i64, b.pos, b.hook_seq, b.project],
        )?;
        if n != 1 {
            return Ok(());
        }
    }
    let fresh = store_labels(&tx, host, sid, &noted)?;
    tx.commit()?;
    drop(conn);
    announce(core, host, sid, &noted, fresh);
    ev.record(h, sid, crate::recent::Judgment { path, bind, file, from: boundary, end });
    Ok(())
}

// ---- D3: what was pending before 0022 ----

/// The first look at a session whose pending state is that of before 0022 (spec section 4, D3): its range from the position (byte 0 for a NULL
/// one) to the end of the last complete line is judged for lineage as the scan does, then, with no call, the legacy columns, the flag and one
/// `skipped_legacy` row are written in one guarded transaction. No handoff mark, flow mark, turn, `turn_open` or `stop_seq` is touched. A missing or
/// NULL path, or a position at the end, has nothing to scan. A marker that cannot be looked at, a change and an unreadable file move nothing.
pub(super) fn legacy(core: &Core, host: Host, sid: &str, w: i64) -> rusqlite::Result<()> {
    let h = host.as_str();
    type Row = (Option<String>, Option<i64>, i64, i64, String);
    let row: Option<Row> = core
        .conn()
        .query_row("SELECT transcript_path, summary_offset, summary_item, hook_seq, project_id FROM session WHERE host=?1 AND session_id=?2 AND legacy=1", params![h, sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .optional()?;
    let Some((path, offset, item, hook_seq, project)) = row else { return Ok(()) };
    // the end of the source, measured outside the write lock
    core.summarizer.probe(&format!("transcript {sid}"));
    let mut to = None;
    // what the completion stands on: nothing (no stored path), no file at the path, or the file in the state judged
    let mut pinned: Option<Option<FileAt>> = None;
    let mut noted = Noted::default();
    if let Some(p) = path.as_deref() {
        match file_at(Path::new(p)) {
            Ok(None) => pinned = Some(None),
            Ok(Some(f0)) => {
                let Ok(end) = transcript::last_lf_end(Path::new(p)) else { return Ok(()) };
                let from = offset.map_or(0, |o| o.max(0) as u64);
                let basis = Basis { path: p.to_string(), hook_seq, project: project.clone(), pos: offset, legacy: true };
                (to, pinned) = if from < end {
                    match judge_lineage(core, host, sid, &basis, from, &mut Left::look())? {
                        Judged::Done(e, f, n) => {
                            noted = n;
                            (Some(e), Some(Some(f)))
                        }
                        Judged::Wait | Judged::Off => return Ok(()),
                    }
                } else {
                    (Some(end), Some(Some(f0)))
                };
            }
            Err(_) => return Ok(()),
        }
    }
    core.summarizer.probe("legacy-commit");
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if exclusion::is_off(&tx, &core.summarizer.home, h, sid)? {
        return Ok(());
    }
    // the completion lands only over the file as it was judged, or still not there
    let now = path.as_deref().map(|p| file_at(Path::new(p)));
    let stands = match (pinned, &now) {
        (Some(want), Some(now)) => match (want, now) {
            (None, Ok(None)) => true,
            (Some(f), Ok(Some(now))) => *now == f,
            _ => false,
        },
        _ => true,
    };
    // a source seen missing, at the measurement or at this commit, proves nothing of the file that may come back: a conversation that began here is
    // judged from byte 0 next time, as after a digest look's observed absence (a session first seen inside a conversation keeps its start)
    let seen_missing = matches!(pinned, Some(None)) || matches!(now, Some(Ok(None)));
    let restart = seen_missing && exclusion::mid_kind(&tx, h, sid)?.is_none();
    if !stands {
        // nothing is completed and the flag stays; only the start of the next judgment is made safe, over the very state this look read
        if let Some(at) = offset.filter(|a| restart && (*a > 0 || item > 0)) {
            let n = tx.execute(
                "UPDATE session SET summary_offset=0, summary_item=0 WHERE host=?1 AND session_id=?2 AND legacy=1 AND transcript_path IS ?3 AND summary_offset IS ?4
                   AND summary_item=?5 AND hook_seq=?6 AND project_id=?7",
                params![h, sid, path, offset, item, hook_seq, project],
            )?;
            if n == 1 {
                excerpt::note_rewind(&tx, h, sid, at as u64, item > 0)?;
                tx.commit()?;
            }
        }
        return Ok(());
    }
    let to = if restart && matches!(pinned, Some(None)) { Some(0) } else { to.map(|e| e as i64) };
    let n = tx.execute(
        &format!(
            "UPDATE session SET legacy=0, summary_offset=coalesce(?3, summary_offset), {RESET}, fails=0,
               pending_ms=CASE WHEN EXISTS(SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NOT NULL) THEN pending_ms ELSE NULL END
             WHERE host=?1 AND session_id=?2 AND legacy=1 AND transcript_path IS ?4 AND summary_offset IS ?5 AND summary_item=?6
                AND hook_seq=?7 AND project_id=?8"
        ),
        params![h, sid, to, path, offset, item, hook_seq, project],
    )?;
    if n == 1 {
        if let Some(at) = offset.filter(|a| restart && (*a > 0 || item > 0)) {
            excerpt::note_rewind(&tx, h, sid, at as u64, item > 0)?;
        }
        tx.execute("INSERT INTO summary_log(at_ms, host, session_id, outcome) VALUES (?1, ?2, ?3, 'skipped_legacy')", params![w, h, sid])?;
        let fresh = store_labels(&tx, host, sid, &noted)?;
        tx.commit()?;
        announce(core, host, sid, &noted, fresh);
        core.summarizer.stale.lock().unwrap_or_else(|e| e.into_inner()).remove(&(h, sid.to_string()));
        log(core, h, &format!("the work pending before the turn digest was consumed without a call: session {sid}"));
    }
    Ok(())
}

// ---- the input ----

/// The turns of a snapshot as the input shows them, the typed evidence of the prompts it sends and the work time of the group.
struct Rendered {
    text: String,
    sent: Vec<SentLine>,
    work: Option<i64>,
}

fn marker(answers: usize, prompts: usize) -> String {
    format!("[{answers} earlier answers and {prompts} earlier prompts left out]")
}

/// Which pieces fit `TURNS_MAX`: the oldest answers leave first, then the oldest prompts, with one marker that counts both. Only lengths are
/// used, so the database is never read whole.
fn plan(rows: &[Row]) -> (Vec<bool>, Vec<bool>, usize, usize) {
    let mut keep_p: Vec<bool> = rows.iter().map(|r| r.prompt.is_some()).collect();
    let mut keep_a: Vec<bool> = rows.iter().map(|r| r.answer.is_some()).collect();
    let mut sum: usize = rows.iter().map(|r| r.prompt.map_or(0, |n| n + 6) + r.answer.map_or(0, |n| n + 11)).sum();
    let mut pieces = keep_p.iter().chain(&keep_a).filter(|k| **k).count();
    let (mut na, mut np) = (0, 0);
    let size = |sum: usize, pieces: usize, na: usize, np: usize| {
        let (m, extra) = if na + np > 0 { (marker(na, np).chars().count(), 1) } else { (0, 0) };
        sum + m + (pieces + extra).saturating_sub(1)
    };
    for i in 0..rows.len() {
        if size(sum, pieces, na, np) <= TURNS_MAX {
            break;
        }
        if let Some(n) = rows[i].answer {
            keep_a[i] = false;
            (sum, pieces, na) = (sum - (n + 11), pieces - 1, na + 1);
        }
    }
    for i in 0..rows.len() {
        if size(sum, pieces, na, np) <= TURNS_MAX {
            break;
        }
        if let Some(n) = rows[i].prompt {
            keep_p[i] = false;
            (sum, pieces, np) = (sum - (n + 6), pieces - 1, np + 1);
        }
    }
    (keep_p, keep_a, na, np)
}

/// The turns text of a call. None: a row of the snapshot changed or is gone (the next look builds a new snapshot).
fn render(core: &Core, c: &Call) -> rusqlite::Result<Option<Rendered>> {
    let (keep_p, keep_a, na, np) = plan(&c.rows);
    let mut lines: Vec<String> = Vec::new();
    if na + np > 0 {
        lines.push(marker(na, np));
    }
    let mut sent = Vec::new();
    let conn = core.conn();
    let mut st = conn.prepare_cached("SELECT prompt, answer, prompt_spans FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4 AND closed_ms IS NOT NULL")?;
    for (i, r) in c.rows.iter().enumerate() {
        if !keep_p[i] && !keep_a[i] {
            continue;
        }
        let Some((prompt, answer, spans)) = st
            .query_row(params![c.p.host.as_str(), c.p.session_id, r.turn, r.version], |x| Ok((x.get::<_, Option<String>>(0)?, x.get::<_, Option<String>>(1)?, x.get::<_, Option<String>>(2)?)))
            .optional()?
        else {
            return Ok(None);
        };
        if let Some(text) = prompt.filter(|_| keep_p[i]) {
            lines.push(format!("User: {text}"));
            // a quote counts only inside one preserved span of a prompt that is sent (never across a seam or an omission)
            let spans: Vec<(usize, usize)> = spans.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            let runs: Vec<String> = spans.iter().filter_map(|&(a, b)| text.get(a..b)).map(evidence::normalize).filter(|r| !r.is_empty()).collect();
            if !runs.is_empty() {
                sent.push(SentLine { runs });
            }
        }
        if let Some(text) = answer.filter(|_| keep_a[i]) {
            lines.push(format!("Assistant: {text}"));
        }
    }
    Ok(Some(Rendered { text: lines.join("\n"), sent, work: c.rows.iter().map(|r| r.closed_ms).max() }))
}

// ---- the run ----

/// What the outcome does to the snapshot's rows.
#[derive(Clone)]
pub(super) enum Take {
    /// Nothing: a failure, a stop, a limit, a guard or a stale result.
    Keep,
    /// A checkpoint, a skip or a clean-skip: the rows are consumed with the call.
    Consume,
    /// A malformed answer: the first one makes the snapshot a retry unit, the second consumes it (`skipped_malformed`).
    Malformed,
    /// The write path refused the input, or its event is forgotten: a policy hold on the rows (the forgotten event id, if any).
    Hold(Option<String>),
}

/// What stands between a call and its attempt.
enum Rev {
    Ok,
    /// An inherited source is gone: the call is not made, the next one chooses its inputs anew.
    Gone,
    Forgotten(String),
    /// A row of the snapshot changed or is gone, or the session moved: no call, nothing written.
    Snapshot,
    /// The source is not as the scan judged it and could not be judged anew now: no attempt, nothing charged.
    Source,
}

/// What is logged when the source could not be judged again after a call was made (a fixed text: no data).
const RECHECK_FAILED: &str = "the source could not be judged again after the call; its result is not applied";

pub(super) fn run(core: &Core, s: &SummarizerSettings, list: &[String], c: &Call, now: &dyn Fn() -> i64) -> rusqlite::Result<()> {
    let (w, p) = (now(), &c.p);
    let host = p.host.as_str();
    if exclusion::gate(core, p.host, &p.session_id)? {
        return Ok(());
    }
    let first = first_available(&core.conn(), list, w)?.unwrap_or(&list[0]).to_string();
    core.summarizer.probe("snapshot");
    // before dispatch every row must exist with the version it had: otherwise this is no call and nothing is written
    if !snapshot_ok(&core.conn(), host, &p.session_id, &c.rows)? {
        return Ok(());
    }
    // a group with no prompt and no answer to send (controls and analyses keep neither): consumed with its marks, no call, checkpoint, receipt or metrics
    if c.rows.iter().all(|r| r.prompt.unwrap_or(0) == 0 && r.answer.unwrap_or(0) == 0) {
        if !source_holds(core, c)? {
            return Ok(());
        }
        return finish(core, s, &first, c, Fin { take: Take::Consume, ..Fin::new(vec![], Fails::Keep) }, w);
    }
    let Some(turns) = render(core, c)? else { return Ok(()) };
    let prev = previous(core, p, w, false, c.rows.last().map_or(0, |r| r.turn))?;
    let sel_head = match p.task_sel.0 {
        Some(t) if t > 0 => policy::task_head(&core.conn(), &p.project_id, &p.stop_worktree, t)?,
        _ => None,
    };
    let (listed, listing) = standing_listing(core, p, w)?;
    let t0 = Instant::now();
    let wt = scope::worktree_path(&core.conn(), &p.stop_worktree)?;
    let facts = git_facts(core, p, wt.as_deref().map(Path::new), prev.head_sha.as_deref());
    let facts_text = facts.render();
    let inherit = |text: &str, agents: &[String], received: &Option<String>| {
        let mut s = format!("Previous checkpoint:\n{text}");
        for x in agents {
            s.push_str(&format!("\n\nAgent checkpoint (this session, not yet merged):\n{x}"));
        }
        if let Some(r) = received {
            s.push_str(&format!("\n\nHandoff received from another session:\n{r}"));
        }
        s
    };
    let inherited = inherit(&prev.text, &prev.agents, &prev.received);
    let standing = if listing.is_empty() { String::new() } else { format!("\n\nStanding decisions:\n{listing}") };
    let input = format!("{inherited}\n\nSession turns since then:\n{}{standing}\n\nGit facts:\n{facts_text}", turns.text);
    let eid = event_id(p.host, &p.session_id, &input);
    // the forgotten event holds the input before any call (0018 spec 3)
    if policy::event_forgotten(&core.conn(), &p.project_id, &eid, w)? {
        return finish(core, s, &first, c, Fin { take: Take::Hold(Some(eid)), ..Fin::new(vec![], Fails::Keep) }, w);
    }
    // the rule skip's verdict, once per run: a digest holds none of its observations, so it records "no" and the switch stays off
    let failed = rule_failed(core, p, wt.as_deref(), &Part::default(), &facts, w)?;
    let metrics: Vec<MetricRow> = if core.settings.metrics_enabled {
        let rule = rule_row(failed, now(), t0);
        let mut v = vec![(prev.point.to_string(), rule.1, rule.2, 0)];
        if !prev.agents.is_empty() {
            v.push(("prev:agent".into(), rule.1, rule.2, prev.agents.len() as i64));
        }
        if prev.received.is_some() {
            v.push(("prev:received_new".into(), rule.1, rule.2, 1));
        }
        v.push(rule);
        v
    } else {
        vec![]
    };
    let consumed = |rows: Vec<LogRow>| Fin { take: Take::Consume, sources: prev.sources.clone(), recv: prev.recv, metrics: metrics.clone(), ..Fin::new(rows, Fails::Reset) };
    if rule_skip(core.summarizer.rule_on(), failed) {
        return finish(core, s, &first, c, consumed(vec![LogRow::none("skipped_clean")]), w);
    }
    // a malformed checkpoint limit refuses a write that raises the worktree's count: no call; nothing is consumed; it waits an hour
    if core.settings.checkpoints_per_worktree == Cap::Invalid && !may_replace(core, p, &prev)? {
        return finish(core, s, &first, c, Fin { defer: Some((now() + 60 * MINUTE, "cap_invalid")), ..Fin::new(vec![LogRow::none("cap_invalid")], Fails::Keep) }, now());
    }
    let paths = wt.as_deref().filter(|_| facts.whole()).map(|wt| PathCheck {
        root: PathBuf::from(wt),
        known: facts.known.clone(),
        seen: format!("{}\n{inherited}\n{facts_text}", turns.text).replace('\\', "/"),
    });
    let keys = backend::read_env(&core.summarizer.home);
    // right before every attempt (after the backend's preparation, before a fallback and a correction): the rows, the inherited sources and
    // the event are as they were. The connection is never held while a provider is called.
    let revalidate = || -> rusqlite::Result<Rev> {
        // the scan's judgment of the source is used only while it holds (judged anew when it changed); no file is read under the connection
        if !source_holds(core, c)? {
            return Ok(Rev::Source);
        }
        let conn = core.conn();
        let w = now();
        if !snapshot_ok(&conn, host, &p.session_id, &c.rows)? || !bound_ok(core, &conn, p)? {
            return Ok(Rev::Snapshot);
        }
        for id in &prev.sources {
            if policy::eligible_source(&conn, &p.project_id, *id)?.is_none() {
                return Ok(Rev::Gone);
            }
        }
        if policy::event_forgotten(&conn, &p.project_id, &eid, w)? {
            return Ok(Rev::Forgotten(eid.clone()));
        }
        Ok(Rev::Ok)
    };
    let halt = |why: Rev, b: &str| -> rusqlite::Result<()> {
        match why {
            Rev::Gone => {
                core.summarizer.probe("gone");
                finish(core, s, b, c, Fin { gone: true, ..Fin::new(vec![LogRow::none("source_gone")], Fails::Keep) }, now())
            }
            Rev::Forgotten(e) => finish(core, s, b, c, Fin { take: Take::Hold(Some(e)), ..Fin::new(vec![], Fails::Keep) }, now()),
            Rev::Snapshot | Rev::Source | Rev::Ok => Ok(()),
        }
    };
    for b in list {
        if !available(&core.conn(), b, now())? {
            continue;
        }
        let Some(backend) = backend_for(core, s, b) else { continue };
        match revalidate()? {
            Rev::Ok => {}
            why => return halt(why, b),
        }
        match recheck(core, s, b, p, now())? {
            Gate::Go => {}
            Gate::Wait(until, why) => {
                // the switch of the session's lineage may land between the gate's decision and its record: the record judges it again
                core.summarizer.probe("defer");
                return finish(core, s, b, c, Fin { defer: Some((until, why)), ..Fin::new(vec![], Fails::Keep) }, now());
            }
            Gate::No => {
                if !core.summarizer.stopping() && core.summarizer.settings() != *s {
                    log(core, host, "the settings changed during the run; it ends before its next call");
                    core.summarizer.wake();
                }
                return Ok(());
            }
        }
        let after = std::cell::Cell::new(None);
        let seen = std::cell::RefCell::new(Vec::<Seen>::new());
        // the last gate before the provider (the first call, a fallback, a correction): the age of the group at the very time this attempt is stamped,
        // the startup retention and the clock rule's value; none is sent for a group known to be past the interval, and nothing is charged. No
        // connection is held into the call
        let call = |input: &str| -> rusqlite::Result<Option<_>> {
            core.summarizer.probe("attempt");
            let at = now();
            if turn::expired_known(core, &core.conn(), at, c.rows.iter().map(|r| r.closed_ms))? {
                return Ok(None);
            }
            let (r, latency, a) = attempt(core, s, b, &*backend, host, input, &keys);
            if a.is_some() {
                after.set(a);
            }
            seen.borrow_mut().extend(saw(&r));
            Ok(Some((r, latency, at)))
        };
        let Some((reply, latency, at1)) = call(&input)? else { return Ok(()) };
        if core.summarizer.stopping() {
            return Ok(());
        }
        let row = |outcome| LogRow::of(core, outcome, Some(&input), &reply, latency).at(at1);
        let failed = |m: &str| log(core, host, &format!("call to {b} failed ({m}); retried later"));
        let gate_now = || recheck(core, s, b, p, now());
        let mut fin = match judge(&reply) {
            Ok(x) if x.skip => consumed(vec![row("skip")]),
            Ok(x) => {
                let checked = |x: Answer| paths.as_ref().map_or(x.clone(), |c| c.check(x));
                // the language rule (0014 spec 7): one corrective call when the existing before-call checks allow it; it is no malformed answer
                let (mut rows, mut fin_row, mut stop, mut limit, mut corr_hint) = (vec![row("written")], 0, None, None, None::<i64>);
                let mut applied = x;
                let mut void = false;
                if let Some(&script) = violating(core, &fit(&checked(applied.clone())).0).first()
                    && {
                        // a source that is no longer as judged ends the call here: the reached reply is no result, one stale row
                        // a recheck that fails after the provider was reached is no early exit: the reply is a stale row and nothing more
                        let rev = revalidate().unwrap_or_else(|_| {
                            log(core, host, RECHECK_FAILED);
                            Rev::Source
                        });
                        void = matches!(rev, Rev::Source);
                        matches!(rev, Rev::Ok)
                    }
                    // a failing gate is no early exit either; a valid refusal (Gate::No) stays what it was: no correction
                    && match gate_now() {
                        Ok(g) => g == Gate::Go,
                        Err(_) => {
                            log(core, host, RECHECK_FAILED);
                            void = true;
                            false
                        }
                    }
                {
                    let again = format!("{input}\n\n{}", core.language.note(script));
                    // a correction for a group that expired meanwhile, or whose last gate could not be read, is not made: the reached first reply is
                    // recorded once and nothing of it is applied
                    let second = call(&again).unwrap_or_else(|_| {
                        log(core, host, RECHECK_FAILED);
                        None
                    });
                    void |= second.is_none();
                    if let Some((r2, l2, at2)) = second {
                        let row2 = |outcome| LogRow::of(core, outcome, Some(&again), &r2, l2).at(at2);
                        match judge(&r2) {
                            Ok(a2) if !a2.skip => {
                                (rows, fin_row, applied) = (vec![row("language"), row2("written")], 1, a2);
                            }
                            Ok(_) | Err(Failure::Unusable | Failure::InputFault) => rows.push(row2("language")),
                            Err(Failure::Setup(c)) => {
                                rows.push(row2("setup_error"));
                                stop = Some(c);
                            }
                            Err(Failure::Limit(r)) => {
                                rows.push(row2("limited"));
                                limit = Some(r);
                            }
                            Err(f) => {
                                failed(f.transient().map_or("", |t| t.0));
                                corr_hint = f.transient().and_then(|t| t.1);
                                rows.push(row2("failed"));
                            }
                        }
                    }
                }
                let (mut answer, loss) = fit(&checked(applied));
                let bad = violating(core, &answer);
                let left_out = bad.first().map(|&script| (script, leave_out(core, &mut answer, &bad)));
                let refs = refs_of(core, p, &answer, &listed, &turns.sent);
                let write = Write { answer, loss, event_id: eid.clone(), own: prev.own.clone(), s_seq: prev.s_seq, left_out, refs, sel_head, work: (turns.work, p.pending_ms.unwrap_or(w)) };
                Fin { write: Some(write), fin_row, stop, limit, hint: corr_hint, void, ..consumed(rows) }
            }
            // a malformed answer: retried once on exactly the same turns, then skipped and counted. It is no failure of the provider
            Err(Failure::InputFault | Failure::Unusable) => {
                if c.unit {
                    Fin { take: Take::Malformed, ..Fin::new(vec![row("skipped_malformed")], Fails::Reset) }
                } else {
                    Fin { take: Take::Malformed, ..Fin::new(vec![row("malformed")], Fails::Reset) }
                }
            }
            Err(Failure::Setup(c)) => Fin::stopped(c, vec![row("setup_error")]),
            Err(Failure::Limit(r)) => Fin::limited(r, vec![row("limited")]),
            // a transient failure stays on this backend (U32) and never counts as malformed
            Err(f) => {
                let (m, hint) = f.transient().unwrap_or_default();
                failed(m);
                Fin { hint, ..Fin::new(vec![row("failed")], Fails::Bump) }
            }
        };
        fin.seen = seen.take();
        // the source can have changed while the call was out: a newly observable excluding or uncertain lineage record voids the result (one stale
        // row, nothing of it applied); a plain append is judged and the result applies. A judgment that cannot finish voids it too; the reached
        // call's accounting is recorded exactly once either way
        if !fin.void
            && !source_holds(core, c).unwrap_or_else(|_| {
                log(core, host, RECHECK_FAILED);
                false
            })
        {
            fin.void = true;
        }
        let mut next = (fin.stop.is_some() || fin.limit.is_some()) && fin.write.is_none();
        let after = after.get().filter(|_| fin.stop.is_none());
        if core.summarizer.stopping() {
            return Ok(());
        }
        let (rows, seen_all, hint_all) = (fin.rows.clone(), fin.seen.clone(), fin.hint);
        let r = match finish(core, s, b, c, fin, now()) {
            // a call that reached the backend still counts toward the cap and backs off, so a repeating database error cannot resend paid calls
            Err(e) if rows.iter().any(|r| r.latency_ms.is_some()) => {
                log(core, host, &format!("cannot store the run's result (database error: {e}); retried later"));
                next = false;
                let rows = rows.into_iter().map(|r| LogRow { outcome: "failed", ..r }).collect();
                finish(core, s, b, c, Fin { seen: seen_all, hint: hint_all, ..Fin::new(rows, Fails::Bump) }, now())
            }
            r => r,
        };
        if let Some(c) = after {
            set_stop(core, &core.conn(), host, b, c, now())?;
        }
        if !next {
            return r;
        }
        r?;
    }
    Ok(())
}

// ---- the outcome ----

/// What a run changes, applied in one transaction.
pub(super) struct Fin {
    pub(super) take: Take,
    pub(super) fails: Fails,
    pub(super) rows: Vec<LogRow>,
    /// The inherited inputs of a write: each read again before the rows are consumed.
    pub(super) sources: Vec<i64>,
    /// R's receipt number when R was in the input: stored on `written` and `skip` only.
    pub(super) recv: Option<i64>,
    pub(super) write: Option<Write>,
    pub(super) metrics: Vec<MetricRow>,
    pub(super) stop: Option<&'static str>,
    pub(super) limit: Option<Option<i64>>,
    pub(super) fin_row: usize,
    pub(super) seen: Vec<Seen>,
    pub(super) hint: Option<i64>,
    pub(super) defer: Option<(i64, &'static str)>,
    /// An inherited source was confirmed gone before an attempt: the outcome is `source_gone` whatever the sources are at the finish.
    pub(super) gone: bool,
    /// The result is of a call whose source was no longer as judged: applied like a lost snapshot, nothing but the ledger and the backend's state.
    pub(super) void: bool,
}

impl Fin {
    pub(super) fn new(rows: Vec<LogRow>, fails: Fails) -> Fin {
        Fin { take: Take::Keep, fails, rows, sources: vec![], recv: None, write: None, metrics: vec![], stop: None, limit: None, fin_row: 0, seen: vec![], hint: None, defer: None, gone: false, void: false }
    }
    fn stopped(cause: &'static str, rows: Vec<LogRow>) -> Fin {
        Fin { stop: Some(cause), ..Fin::new(rows, Fails::Keep) }
    }
    fn limited(reset: Option<i64>, rows: Vec<LogRow>) -> Fin {
        Fin { limit: Some(reset), ..Fin::new(rows, Fails::Keep) }
    }
}

/// Deletes exactly the snapshot's (row, version) pairs and keeps each identity as a mark until the checkpoint retention of its turn ends.
fn consume(core: &Core, tx: &Connection, c: &Call) -> rusqlite::Result<()> {
    let (h, sid) = (c.p.host.as_str(), c.p.session_id.as_str());
    let keep = i64::try_from(core.settings.retention_checkpoint.as_millis()).unwrap_or(i64::MAX / 4);
    for r in &c.rows {
        tx.execute(
            "INSERT OR REPLACE INTO turn_mark(host, session_id, rid, expires_ms) SELECT host, session_id, rid, closed_ms + ?5 FROM turn
              WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4 AND rid IS NOT NULL",
            params![h, sid, r.turn, r.version, keep],
        )?;
        tx.execute("DELETE FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4", params![h, sid, r.turn, r.version])?;
    }
    Ok(())
}

/// Applies the outcome of a call to backend `b` in one transaction: the write, the rows' fate, `fails` and `retry_ms`, `handoff`, the
/// backend's stop or pause, the vendor episode and the `summary_log` rows. A snapshot that is no longer as it was, or a session that moved on,
/// changes nothing of the session and the rows: only the call's ledger and the backend's own state are recorded, its rows marked `stale`.
pub(super) fn finish(core: &Core, s: &SummarizerSettings, b: &str, c: &Call, f: Fin, w: i64) -> rusqlite::Result<()> {
    let p = &c.p;
    let (h, sid) = (p.host.as_str(), p.session_id.as_str());
    core.summarizer.probe("apply");
    let held = exclusion::gate(core, p.host, sid)?;
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    type Cur = (i64, Option<String>, i64, String, bool, String);
    let cur: Option<Cur> = tx
        .query_row("SELECT stop_seq, transcript_path, fails, project_id, legacy, worktree_id FROM session WHERE host=?1 AND session_id=?2", params![h, sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .optional()?;
    let mut rows = f.rows;
    let off = held || exclusion::is_off(&tx, &core.summarizer.home, h, sid)?;
    let rebased = bind_of(&tx, h, sid)? != p.bind;
    let cur = cur.filter(|(_, path_now, _, project_now, legacy, worktree_now)| {
        !off && !rebased && !legacy && path_now.as_deref() == (!p.path.is_empty()).then_some(p.path.as_str()) && *project_now == p.project_id && *worktree_now == p.worktree
    });
    let cur = match cur {
        // the age at the apply too: the outcome's own time and the high-water mark this transaction sees; a read that fails here cannot discard the
        // accounting of a reached call: nothing is applied (the safe side) and a fixed line says so
        Some(x)
            if !f.void
                && snapshot_ok(&tx, h, sid, &c.rows)?
                && !turn::expired_known(core, &tx, w, c.rows.iter().map(|r| r.closed_ms)).unwrap_or_else(|_| {
                    log(core, h, RECHECK_FAILED);
                    true
                }) =>
        {
            Some(x)
        }
        _ => None,
    };
    if cur.is_none() {
        // not applied: the call still counts (its latency and tokens stay), but no row claims an effect it did not have. Every attempt that
        // reached a backend is one `stale` row, a failure or a stop included
        for r in rows.iter_mut().filter(|r| r.prompt_sha.is_some() || matches!(r.outcome, "source_gone" | "cap_invalid")) {
            r.outcome = "stale";
        }
    }
    if let Some((seq_now, fails, ..)) = cur.as_ref().map(|(a, _, c, d, ..)| (*a, *c, d)) {
        let mut gone = false;
        let mut capped = false;
        let mut refused: Option<Option<String>> = None;
        let mut written: Option<i64> = None;
        if f.gone {
            gone = true;
        } else if matches!(f.take, Take::Consume) {
            for id in &f.sources {
                if policy::eligible_source(&tx, &p.project_id, *id)?.is_none() {
                    gone = true;
                    break;
                }
            }
        }
        if gone {
            rows[f.fin_row].outcome = "source_gone";
            let n: i64 = tx.query_row(
                "SELECT count(*) FROM summary_log WHERE host=?1 AND session_id=?2 AND outcome='source_gone'
                   AND rowid > coalesce((SELECT max(rowid) FROM summary_log WHERE host=?1 AND session_id=?2
                     AND outcome IN ('written', 'skip', 'skipped_clean', 'rejected')), 0)",
                params![h, sid],
                |r| r.get(0),
            )?;
            tx.execute("UPDATE session SET retry_ms=?3, retry_reason='source_gone' WHERE host=?1 AND session_id=?2", params![h, sid, w + retry_after(n + 1, s).min(60 * MINUTE)])?;
        } else if let Some(Write { answer: a, loss, event_id: eid, own, s_seq, left_out, refs: links, sel_head, work }) = &f.write {
            // a result of a run whose selection is no longer the one it began with is kept apart: no later input takes it for work of the
            // current selection, and no waiting handoff look resolves to it
            let seg = !policy::selection_is(&tx, h, sid, p.task_sel)?;
            let git = GitState { branch: p.stop_branch.clone(), head_sha: p.stop_head.clone() };
            let o = Origin { project_id: &p.project_id, worktree_id: &p.stop_worktree, host: h, session_id: Some(sid), trust: Trust::Agent, git: &git, daemon_token: Some(&core.token), language: Some(&core.language) };
            fn refs(v: &[String]) -> Vec<&str> {
                v.iter().map(String::as_str).collect()
            }
            let (ch, ve, op, ne) = (refs(&a.changed), refs(&a.verified), refs(&a.open), refs(&a.next));
            let mut ck = CheckpointInput { goal: &a.goal, changed: &ch, why: &a.why, verified: &ve, open: &op, next: &ne, source_ids: &f.sources, event_id: Some(eid), work_ms: None };
            let mut supersede = own.clone();
            if let Some(sq) = s_seq {
                let mut st = tx.prepare(
                    "SELECT id FROM memory WHERE project_id=?1 AND worktree_id=?2 AND host=?3 AND session_id=?4 AND kind='checkpoint'
                       AND state='active' AND substr(event_id, 1, 4)='sum-' AND seq <= ?5",
                )?;
                supersede.extend(st.query_map(params![p.project_id, p.stop_worktree, h, sid, sq], |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?);
            }
            let forgotten_id = policy::event_forgotten(&tx, &p.project_id, eid, w)?.then(|| eid.clone());
            let now = policy::clock(&tx, w)?.now;
            ck.work_ms = Some(work_time(&tx, p, work.0.unwrap_or(work.1), now)?);
            let live = |id: i64| -> rusqlite::Result<bool> { Ok(!policy::live_standing_titles(&tx, &p.project_id, now, &[id])?.is_empty()) };
            let mut decisions = Vec::new();
            for id in &links.decisions {
                if decisions.len() < policy::MAX_REFERENCES && live(*id)? {
                    decisions.push(*id);
                }
            }
            let cont = policy::continuation(&tx, &p.project_id, &p.stop_worktree, (h, sid), p.task_sel, *sel_head, &f.sources, &a.goal)?;
            let outcome = if forgotten_id.is_some() { Outcome::Forgotten } else { policy::write_summary_in(&tx, &o, &ck, &core.settings, w, &supersede, &decisions, cont)? };
            match outcome {
                Outcome::Written { replayed, id, .. } => {
                    written = Some(id);
                    if seg && !replayed {
                        policy::segregate(&tx, id)?;
                    }
                    // a digest checkpoint records no `memory_range`: it has no whole-record range of the transcript
                    if !replayed {
                        let mut flagged = 0;
                        for (id, digest) in &links.conflicts {
                            if flagged < MAX_CONFLICTS && live(*id)? {
                                flagged += 1;
                                if tx.execute("INSERT OR IGNORE INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'conflict', '', ?2, ?3)", params![id, now, digest])? == 1 {
                                    policy::standing_event(&tx, &p.project_id, *id, "flagged", now)?;
                                }
                            }
                        }
                    }
                    if let Some((script, n)) = left_out
                        && !replayed
                    {
                        log(core, h, &format!("language: {script}, {n} items left out"));
                    }
                    if core.settings.metrics_enabled && !replayed {
                        for (point, (items, chars)) in [("fit:dropped", loss.dropped), ("fit:cut", loss.cut), ("fit:language", (left_out.map_or(0, |l| l.1), 0))] {
                            if items > 0 {
                                tx.execute("INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, NULL)", params![w, h, sid, point, items, chars])?;
                            }
                        }
                    }
                }
                Outcome::LimitInvalid(_) => {
                    capped = true;
                    rows[f.fin_row].outcome = "cap_invalid";
                    tx.execute("UPDATE session SET retry_ms=?3, retry_reason='cap_invalid' WHERE host=?1 AND session_id=?2", params![h, sid, w + 60 * MINUTE])?;
                }
                // the write path refused it (forgotten, a conflicting event, a rejected input): a durable hold on these rows
                _ => {
                    rows[f.fin_row].outcome = "rejected";
                    refused = Some(forgotten_id);
                }
            }
        }
        let take = match (&f.take, gone || capped, refused) {
            (_, true, _) => Take::Keep,
            (_, _, Some(e)) => Take::Hold(e),
            (t, _, None) => t.clone(),
        };
        let progress = matches!(take, Take::Consume) || matches!(take, Take::Malformed) && c.unit;
        match if gone || capped { Fails::Keep } else { f.fails } {
            Fails::Reset => {
                tx.execute("UPDATE session SET fails=0, retry_ms=NULL, retry_reason=NULL WHERE host=?1 AND session_id=?2", params![h, sid])?;
            }
            Fails::Bump => {
                tx.execute(
                    "UPDATE session SET fails=fails+1, retry_ms=?3, retry_reason='transient' WHERE host=?1 AND session_id=?2",
                    params![h, sid, (w + retry_after(fails + 1, s)).max(f.hint.unwrap_or(0))],
                )?;
            }
            Fails::Keep => {}
        }
        match &take {
            Take::Consume => {}
            Take::Malformed if c.unit => {}
            Take::Malformed => {
                // the snapshot becomes a retry unit: its next call is exactly these rows
                let unit = policy::next_seq(&tx)?;
                for r in &c.rows {
                    tx.execute("UPDATE turn SET malformed=1, retry_unit=?5 WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4", params![h, sid, r.turn, r.version, unit])?;
                }
            }
            Take::Hold(event) => {
                let ids = serde_json::to_string(&c.rows.iter().map(|r| (r.turn, r.captured_ms)).collect::<Vec<_>>()).unwrap_or_default();
                tx.execute(
                    "UPDATE session SET hold_reason='policy', hold_record_sha=?3, hold_settings_sha=?4 WHERE host=?1 AND session_id=?2",
                    params![h, sid, ids, event],
                )?;
                log(core, h, "hold: the write path refused this input; it is not sent again until the refusal is restored or its rows are gone");
            }
            Take::Keep => {}
        }
        if progress {
            consume(core, &tx, c)?;
            // progress is a recovery: a later wait is a new episode
            tx.execute(&format!("UPDATE session SET {} WHERE host=?1 AND session_id=?2", wait::END), params![h, sid])?;
            if matches!(take, Take::Consume) {
                for (point, at, latency, items) in &f.metrics {
                    tx.execute(
                        "INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, ?6)",
                        params![at, h, sid, point, items, latency],
                    )?;
                }
            }
        }
        if let Some((until, reason)) = f.defer
            && !gone
        {
            tx.execute(
                "UPDATE session SET retry_ms=?3, retry_reason=?4 WHERE host=?1 AND session_id=?2 AND (retry_ms IS NULL OR retry_ms < ?3)",
                params![h, sid, until, reason],
            )?;
        }
        if progress {
            // the session's pending work ends with its last closed row, when no Stop came meanwhile
            let rest: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NOT NULL)", params![h, sid], |r| r.get(0))?;
            if !rest && seq_now == p.stop_seq {
                tx.execute("UPDATE session SET pending_ms=NULL WHERE host=?1 AND session_id=?2", params![h, sid])?;
            }
            if let Some(head) = written
                && !rest
                && seq_now == p.stop_seq
            {
                crate::taskctl::resolve_intents(&tx, h, sid, p.stop_seq, head)?;
            }
            // the handoff ends with the last closed row: a later group of the same wait is still due by it
            if !rest {
                tx.execute("UPDATE session SET handoff=0 WHERE host=?1 AND session_id=?2", params![h, sid])?;
            }
            if let Some(n) = f.recv
                && matches!(rows[f.fin_row].outcome, "written" | "skip")
            {
                tx.execute("UPDATE session SET recv_rowid=?3 WHERE host=?1 AND session_id=?2", params![h, sid, n])?;
            }
        }
    }
    if let Some(cause) = f.stop {
        set_stop(core, &tx, h, b, cause, w)?;
    }
    match f.limit {
        Some(reset) => {
            set_pause(core, &tx, h, b, reset, s, w)?;
        }
        None if rows.iter().any(|r| r.latency_ms.is_some()) => end_pause(&tx, b)?,
        None => {}
    }
    if let (Some(head), Some(r)) = (s.list().first(), rows.get(f.fin_row))
        && r.latency_ms.is_some()
    {
        if vendor(b) != vendor(head) {
            if db::meta_get(&tx, "summary_vendor_open")?.is_none() {
                meta_put(&tx, "summary_vendor_since", &w.to_string())?;
                meta_put(&tx, "summary_vendor_backend", b)?;
                meta_put(&tx, "summary_vendor_open", "1")?;
            }
        } else if matches!(r.outcome, "written" | "skip" | "rejected") {
            tx.execute("DELETE FROM meta WHERE k='summary_vendor_open'", [])?;
        }
    }
    breaker_apply(&tx, b, &f.seen, w)?;
    for r in &rows {
        tx.execute(
            "INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms, prompt_sha)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![r.at_ms.unwrap_or(w), h, sid, b, s.model(b), r.outcome, r.in_chars, r.in_tokens, r.out_tokens, r.latency_ms, r.prompt_sha],
        )?;
    }
    tx.commit()
}
