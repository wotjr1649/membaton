//! The digest path of a run (0022 spec sections 3 and 4): the turns of one attribution group are the input, a call is guarded by a
//! snapshot of (row, version), a malformed answer is retried once on its unit and then skipped, a policy hold binds to its rows, and the
//! transcript is read only for lineage (the scan) and, through `legacy`, to consume what was pending before 0022 without a call.
// reading: no prompt or answer text reaches a log, an error or a Debug output here; every log line is fixed or names a label of a safe form.

use super::*;
use crate::anchor;
use crate::handoff::Target;

/// The most characters of turns, labels and marker included, that are read for an input. It takes out nothing that the limit of the input would
/// keep: so many characters are at least 8,640 estimated tokens.
const TURNS_MAX: usize = 24_000;
/// The group's newest prompts that search the known items, and the characters of each.
const WORDINGS: usize = 4;
pub(super) const WORDING_CHARS: usize = 200;
/// The most other works an input lists (0051 spec 5.1).
const OTHER_WORKS: usize = 10;
/// What a look found to do.
pub(super) enum Work {
    /// A session whose pending state is that of before 0022: consumed without a call (D3).
    Legacy(Host, String),
    Call(Box<Call>),
}

/// The first session, in the order of a round, that the round has not examined: the flagged legacy sessions first (the flag alone selects them),
/// then, when `calls` (a call may be made now), the sessions with closed rows, handoffs first, each group newest Stop first. Only the name is
/// taken; it is judged at its turn.
pub(super) fn next_key(core: &Core, seen: impl Fn(&Key) -> bool, calls: bool) -> rusqlite::Result<Option<Key>> {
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
            if !seen(&key) {
                return Ok(Some(key));
            }
        }
    }
    Ok(None)
}

/// What one check knows of the order beside the round (0057 spec 2): nothing of it outlasts the check.
pub(super) struct Check {
    /// The looks left to it.
    looks: usize,
    /// It got on: a session was examined for the round, or a run got on.
    got_on: bool,
    /// The works with a result that did not hold: no group on them is sent until the next check.
    stale: HashSet<i64>,
    /// The sessions not looked at again: their group was held back before its call, or is on a stale work.
    passed: HashSet<Key>,
    /// What the searches since a run last got on found: by work and session, where the session's next group stands on the work, at the end of time when
    /// none can go ahead there. A search that begins again looks at nobody twice for nothing.
    known: HashMap<(i64, Key), handoff::Position>,
}

impl Check {
    pub(super) fn new(core: &Core) -> Check {
        Check { looks: core.summarizer.examine_limit(), got_on: false, stale: HashSet::new(), passed: HashSet::new(), known: HashMap::new() }
    }

    fn examined(&mut self, round: &mut HashSet<Key>, key: Key) {
        round.insert(key);
        self.got_on = true;
    }

    /// Takes in how a run ended, and whether a call of it reached a backend. True when it counts as one: such a call was made or a group consumed.
    pub(super) fn ran(&mut self, c: &Call, (ran, called): (Ran, bool)) -> bool {
        let key: Key = (c.p.host.as_str(), c.p.session_id.clone());
        let counts = match ran {
            Ran::Held => {
                self.passed.insert(key);
                called
            }
            Ran::Changed => {
                self.known.retain(|k, _| k.1 != key);
                called
            }
            Ran::Stale => {
                self.stale.extend(c.p.stop_work);
                true
            }
            Ran::Done => true,
        };
        if !counts {
            return false;
        }
        self.got_on = true;
        self.known.clear();
        true
    }
}

/// How a run ended for its group.
pub(super) enum Ran {
    /// The outcome of a call was applied, or the group was consumed without one.
    Done,
    /// The group was held back, before its call or before the next one: nothing of it was consumed.
    Held,
    /// The group is no longer as the look read it: no call, or none more, and the next look reads it anew.
    Changed,
    /// A call was made and its result did not hold.
    Stale,
}

impl Ran {
    fn without_call(applied: bool) -> Ran {
        if applied { Ran::Done } else { Ran::Changed }
    }
}

/// The other sessions with closed turns that wait on a work, each with the first of them, or where its group is `known` to stand when that is later,
/// oldest first. One step of the index per session, however many turns it has there.
fn waiting_on(core: &Core, work: i64, but: &Key, known: &HashMap<(i64, Key), handoff::Position>) -> rusqlite::Result<Vec<(handoff::Position, Key)>> {
    let conn = core.conn();
    let mut st = conn.prepare_cached(
        "SELECT host, session_id, closed_ms, turn FROM turn INDEXED BY turn_work
          WHERE work_id=?1 AND closed_ms IS NOT NULL AND (host, session_id) > (?2, ?3) ORDER BY host, session_id, closed_ms, turn LIMIT 1",
    )?;
    let (mut found, mut last) = (Vec::new(), (String::new(), String::new()));
    while let Some((next, at)) = st.query_row(params![work, last.0, last.1], |r| Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, r.get(3)?)))).optional()? {
        last = next;
        let on = (work, (Host::parse(&last.0).unwrap_or(Host::Claude).as_str(), last.1.clone()));
        if on.1 != *but {
            found.push((known.get(&on).copied().unwrap_or(at).max(at), on.1));
        }
    }
    found.sort();
    Ok(found)
}

/// The daemon stops or a `summarizer test` waits: read between candidates.
fn interrupted(core: &Core) -> bool {
    core.summarizer.stopping() || core.summarizer.tests.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// A look that may end in a run of the session, marked as running: taken back when the look ends any other way.
struct Mark<'a> {
    core: &'a Core,
    key: Key,
    run: bool,
}

impl<'a> Mark<'a> {
    fn set(core: &'a Core, key: Key) -> Mark<'a> {
        core.summarizer.running.lock().unwrap_or_else(|e| e.into_inner()).push(key.clone());
        Mark { core, key, run: false }
    }
}

impl Drop for Mark<'_> {
    fn drop(&mut self) {
        if !self.run {
            self.core.summarizer.running.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.key);
        }
    }
}

/// The next session of the round that is due, with its turn taken: each one the order comes to is marked examined for the round, due or not. When
/// its next group is on a work, the oldest group there that may run now goes in its place, and the session stays unexamined (0057 spec 2). Every
/// look counts against those of the check, which ends, the examined set kept, when they are used up, when the daemon stops or when a
/// `summarizer test` waits, which is read between candidates.
pub(super) fn next_due(core: &Core, s: &SummarizerSettings, w: i64, round: &mut HashSet<Key>, check: &mut Check, calls: bool) -> rusqlite::Result<Option<Work>> {
    while check.looks > 0 && !interrupted(core) {
        let Some(key) = next_key(core, |k| round.contains(k) || check.passed.contains(k), calls)? else { break };
        check.looks -= 1;
        let Some((mut work, mut mark)) = look(core, s, w, &key, calls)? else {
            check.examined(round, key);
            continue;
        };
        if let Work::Call(c) = &work
            && let Some(on) = c.p.stop_work
        {
            if check.stale.contains(&on) {
                check.passed.insert(key);
                continue;
            }
            let mut at = c.at();
            for (from, other) in waiting_on(core, on, &key, &check.known)? {
                // a group ends no earlier than its first turn, or than it did at the last look: nothing older is left
                if from >= at {
                    break;
                }
                if check.passed.contains(&other) {
                    continue;
                }
                if interrupted(core) {
                    return Ok(None);
                }
                // the last look of a check that only held groups back is not for one more of them, but for the run below
                if check.looks == 0 || check.looks == 1 && !check.got_on && !check.passed.is_empty() {
                    // the next check begins the search anew. Where this one's whole limit went into it, every next one would be cut at the same place and
                    // a work with more waiting sessions than that would never get to a call: the oldest group found by now runs, the session's own if none
                    if !check.got_on {
                        break;
                    }
                    return Ok(None);
                }
                check.looks -= 1;
                let found = look(core, s, w, &other, calls)?.filter(|(x, _)| matches!(x, Work::Call(o) if o.p.stop_work == Some(on)));
                let stands = if let Some((Work::Call(o), _)) = &found { o.at() } else { (i64::MAX, i64::MAX) };
                check.known.insert((on, other), stands);
                if let Some(older) = found.filter(|_| stands < at) {
                    at = stands;
                    (work, mark) = older;
                }
            }
        }
        if mark.key == key {
            check.examined(round, key);
        }
        mark.run = true;
        return Ok(Some(work));
    }
    Ok(None)
}

/// One look at a session: what it has to do now, with the mark that it may run.
fn look<'a>(core: &'a Core, s: &SummarizerSettings, w: i64, key: &Key, calls: bool) -> rusqlite::Result<Option<(Work, Mark<'a>)>> {
    core.summarizer.probe("examine");
    let (host, sid) = (Host::parse(key.0).unwrap_or(Host::Claude), key.1.as_str());
    // U120: the marker, then a Codex copy's own first header, before any row or file of the session is looked at
    if exclusion::gate(core, host, sid, w)? {
        return Ok(None);
    }
    // no call is dispatched for a flagged session before its completion (its path and position may be NULL)
    let legacy: Option<bool> = core.conn().query_row("SELECT legacy=1 FROM session WHERE host=?1 AND session_id=?2", params![host.as_str(), sid], |r| r.get(0)).optional()?;
    // from the row the run stands on: its scan moves the position, and the catch-up of a start must move it no more
    let mark = match legacy {
        Some(true) => return Ok(Some((Work::Legacy(host, sid.into()), Mark::set(core, key.clone())))),
        Some(false) if calls => Mark::set(core, key.clone()),
        _ => return Ok(None),
    };
    let row = core
        .conn()
        .query_row(&format!("SELECT {PENDING_COLUMNS} FROM session WHERE host=?1 AND session_id=?2"), params![host.as_str(), sid], pending_of)
        .optional()?;
    core.summarizer.probe("row-read");
    let Some(mut p) = row else { return Ok(None) };
    // a shorter source restarts its position first, whatever else decides whether the session is called now
    if !rebase_seen(core, &mut p)? {
        return Ok(None);
    }
    if held(core, &mut p, w)? || p.retry.is_some_and(|r| r > w) {
        return Ok(None);
    }
    p.bind = bind_of(&core.conn(), host.as_str(), sid)?;
    let Some(mut call) = pick(core, s, &mut p, w)? else { return Ok(None) };
    Ok(if scanned(core, &mut call, w)? { Some((Work::Call(Box::new(call)), mark)) } else { None })
}

/// A closed turn as a look reads it: its identity and version, its group keys, its attribution and the lengths of its texts (never the texts).
#[derive(Clone)]
struct Row {
    turn: i64,
    version: i64,
    closed_ms: i64,
    worktree: String,
    /// The turn's work, of the worktree of its Stop only (0051 spec 5.1).
    work: Option<i64>,
    /// The work as the row holds it, of whatever worktree.
    held: Option<i64>,
    stop: Option<(String, String, Option<String>)>,
    unit: Option<i64>,
    prompt: Option<usize>,
    answer: Option<usize>,
    /// The input may show less of the prompt than `prompt` says: it holds a tag of a paste, of which the capture's cut can have left the closing one,
    /// or it is a question tool's.
    folded: bool,
}

impl Row {
    fn at(&self) -> handoff::Position {
        (self.closed_ms, self.turn)
    }
}

fn closed_rows(conn: &Connection, host: &str, sid: &str) -> rusqlite::Result<Vec<Row>> {
    let mut st = conn.prepare_cached(
        // each text's length as the input shows it, at most: every line break adds the two characters of the indent. A question tool's row, the
        // one without spans, adds two more for each of its lines, for the quotation marks of its entries
        "SELECT turn, version, closed_ms, worktree_id, stop_worktree, stop_branch, stop_head, retry_unit,
                length(prompt) + 2 * (length(prompt) - length(replace(prompt, char(10), '')))
                  + 2 * (prompt_spans IS NULL AND prompt <> '') * (1 + length(prompt) - length(replace(prompt, char(10), ''))),
                length(answer) + 2 * (length(answer) - length(replace(answer, char(10), ''))),
                (SELECT h.id FROM handoff h WHERE h.id = turn.work_id AND h.worktree_id = coalesce(turn.stop_worktree, turn.worktree_id)),
                prompt_spans IS NULL OR instr(prompt, 'pasted_content') > 0, work_id
           FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NOT NULL
             AND (work_id IS NULL OR EXISTS(SELECT 1 FROM handoff h WHERE h.id = turn.work_id)) ORDER BY turn",
    )?;
    let rows = st.query_map(params![host, sid], |r| {
        let stop: Option<String> = r.get(4)?;
        Ok(Row {
            turn: r.get(0)?,
            version: r.get(1)?,
            closed_ms: r.get(2)?,
            worktree: r.get(3)?,
            work: r.get(10)?,
            held: r.get(12)?,
            stop: stop.map(|w| Ok::<_, rusqlite::Error>((w, r.get::<_, Option<String>>(5)?.unwrap_or_else(|| UNKNOWN_BRANCH.into()), r.get(6)?))).transpose()?,
            unit: r.get(7)?,
            prompt: r.get::<_, Option<i64>>(8)?.map(|n| n as usize),
            answer: r.get::<_, Option<i64>>(9)?.map(|n| n as usize),
            folded: r.get::<_, Option<bool>>(11)?.unwrap_or_default(),
        })
    })?;
    rows.collect()
}

/// One call to make: the session as the look read it with the group's own worktree and Stop attribution, and the snapshot.
pub(super) struct Call {
    pub(super) p: Pending,
    rows: Vec<Row>,
    /// The snapshot is a retry unit: a malformed answer for it was seen once.
    unit: bool,
    /// The project's `forget_gen` as read with the snapshot: a forget since then drops the result (0034 spec 6).
    forget_gen: i64,
    /// What the scan judged and the call stands on until an attempt uses it (`scanned` sets it).
    src: std::cell::RefCell<Src>,
}

impl Call {
    /// When what the call's answer says happened (0057 spec 1.1): the close of the group's last turn.
    fn at(&self) -> handoff::Position {
        self.rows.last().map_or((0, 0), Row::at)
    }
}

/// The first attribution group of a session, as a call: closed rows cut at a change of worktree or work, oldest group first; the
/// exact retry unit while one exists. None: nothing is due (no closed row, the session in use, no Stop attribution stored yet).
pub(super) fn pick(core: &Core, s: &SummarizerSettings, p: &mut Pending, w: i64) -> rusqlite::Result<Option<Call>> {
    let (rows, open, forget_gen) = {
        let conn = core.conn();
        let open: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NULL)", params![p.host.as_str(), p.session_id], |r| r.get(0))?;
        (closed_rows(&conn, p.host.as_str(), &p.session_id)?, open, forget_gen(&conn, &p.project_id)?)
    };
    let Some(head) = rows.first() else { return Ok(None) };
    let group: Vec<Row> = rows.iter().take_while(|r| r.worktree == head.worktree && r.work == head.work).cloned().collect();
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
    p.stop_work = snap.last().and_then(|r| r.work);
    Ok(Some(Call { p: p.clone(), rows: snap, unit: unit.is_some(), forget_gen, src: std::cell::RefCell::new(Src::Null) }))
}

/// Whether the session is still bound as the look read it: the same stored path, project and current worktree (`p.worktree`, the live value at
/// selection), no pending state of before 0022, no rebase since the selection (the binding fact) and not switched off. A move of the worktree before the look is legitimate (the older group
/// keeps its own `stop_worktree`); one between selection and an attempt or the finish invalidates the look. A hook that only appended (`hook_seq`) leaves it.
fn bound_ok(core: &Core, conn: &Connection, p: &Pending, w: i64) -> rusqlite::Result<bool> {
    let (h, sid) = (p.host.as_str(), p.session_id.as_str());
    let path = (!p.path.is_empty()).then_some(p.path.as_str());
    let same: bool = conn
        .query_row("SELECT transcript_path IS ?3 AND project_id=?4 AND worktree_id=?5 AND legacy=0 FROM session WHERE host=?1 AND session_id=?2", params![h, sid, path, p.project_id, p.worktree], |r| r.get(0))
        .optional()?
        .unwrap_or(false);
    Ok(same && bind_of(conn, h, sid)? == p.bind && !exclusion::is_off(conn, &core.summarizer.home, h, sid, w)?)
}

pub(super) fn forget_gen(conn: &Connection, project: &str) -> rusqlite::Result<i64> {
    Ok(conn.query_row("SELECT forget_gen FROM scope WHERE id=?1", [project], |r| r.get(0)).optional()?.unwrap_or(0))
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

/// Whether every row of the call still holds the work it had in the snapshot.
fn works_hold(conn: &Connection, host: &str, sid: &str, rows: &[Row]) -> rusqlite::Result<bool> {
    let mut st = conn.prepare_cached("SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND work_id IS ?4")?;
    for r in rows {
        if !st.exists(params![host, sid, r.turn, r.held])? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether every row of the call is still in the retry unit it had in the snapshot.
fn unit_stands(conn: &Connection, host: &str, sid: &str, rows: &[Row]) -> rusqlite::Result<bool> {
    let mut st = conn.prepare_cached("SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND retry_unit IS ?4")?;
    for r in rows {
        if !st.exists(params![host, sid, r.turn, r.unit])? {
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
    /// The range up to the scan's end was judged on the file in its state: nothing in it excludes the session.
    Done(Box<StaleScan>),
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
    /// The most bytes one read takes.
    piece: u64,
}

impl Left {
    /// The look of a call's scan or of the legacy one: `WINDOWS_PER_LOOK` windows, no limit of bytes beyond them.
    pub(super) fn look() -> Left {
        Left { windows: WINDOWS_PER_LOOK, bytes: u64::MAX, piece: u64::MAX }
    }

    /// The background judgment: no limit of windows, `bytes` in all.
    pub(super) fn background(bytes: u64) -> Left {
        Left { windows: usize::MAX, bytes, piece: u64::MAX }
    }

    /// The catch-up of a start: 1 MiB in all, in pieces of at most 64 KiB.
    pub(super) fn catch_up() -> Left {
        Left { windows: usize::MAX, bytes: CATCH_UP_BYTES, piece: CHUNK }
    }
}

/// The chunk in which the end of a file and the rest of an over-long line are looked for.
const CHUNK: u64 = 64 * 1024;
/// The bytes before the judged end whose digest must hold for a judgment to go on across growth.
const TAIL: u64 = CHUNK;
/// What one catch-up may read.
const CATCH_UP_BYTES: u64 = 1024 * 1024;

/// Exactly `n` bytes of the file at `from` (the one place the judgment reads a transcript from: a debug build reports each read to the test probe).
fn read_at(core: &Core, p: &Path, from: u64, n: u64, piece: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut buf = vec![0u8; n as usize];
    let mut f = None;
    for part in buf.chunks_mut(piece.min(n).max(1) as usize) {
        core.summarizer.probe(&format!("read {}", part.len()));
        let f = match &mut f {
            Some(f) => f,
            None => {
                let mut open = std::fs::File::open(p)?;
                open.seek(SeekFrom::Start(from))?;
                f.insert(open)
            }
        };
        f.read_exact(part)?;
    }
    Ok(buf)
}

/// Whether `new` is the very file `old` was (volume, file id and creation time, all readable), now longer.
pub(crate) fn grew(old: &FileAt, new: &FileAt) -> bool {
    old.0.is_some() && old.3.is_some() && old.0 == new.0 && old.3 == new.3 && new.1 > old.1
}

/// Keeps the last [TAIL] bytes of what was judged.
fn keep_tail(tail: &mut Vec<u8>, judged: &[u8]) {
    tail.extend_from_slice(&judged[judged.len().saturating_sub(TAIL as usize)..]);
    tail.drain(..tail.len().saturating_sub(TAIL as usize));
}

/// What a judgment for the recent turns may go on from across growth (summarizer-runs.md, Source judgment). The scans before a call and the
/// legacy one have none.
pub(super) struct Grow {
    /// The session's rebase generation now.
    pub(super) bind: i64,
    /// The finished judgment of this binding and boundary, when it holds what it takes to go on.
    pub(super) base: Option<crate::recent::Judgment>,
    /// The catch-up of a start: only the finished judgment (or a scan that goes on from one) is continued, never a whole one begun, and the
    /// finished judgment stays.
    pub(super) catch_up: bool,
}

/// Keeps `c` for the next look, its tail as a digest.
fn keep(core: &Core, key: Key, mut c: StaleScan) {
    c.sealed = (scope::sha256_hex(&c.tail), c.tail.len() as u64);
    c.tail = Vec::new();
    core.summarizer.stale.lock().unwrap_or_else(|e| e.into_inner()).insert(key, c);
}

/// `c` with its tail read again from `path`: the bytes before `next` that were judged, which must be what they were. Err(Some): the look
/// waits; Err(None): they differ.
fn restore(core: &Core, mut c: StaleScan, path: &str, left: &mut Left) -> Result<StaleScan, Option<()>> {
    let n = c.sealed.1;
    if left.bytes < n {
        return Err(Some(()));
    }
    left.bytes -= n;
    let Ok(buf) = read_at(core, Path::new(path), c.next - n, n, left.piece) else { return Err(Some(())) };
    if scope::sha256_hex(&buf) != c.sealed.0 {
        return Err(None);
    }
    c.tail = buf;
    Ok(c)
}

/// The scan that goes on where `c` (a scan cut off, or one made of a finished judgment) stood, on the grown file: its file is the same one,
/// now longer, and the bytes before the judged end are what they were.
fn go_on(core: &Core, c: StaleScan, path: &str, file: FileAt, left: &mut Left) -> Result<StaleScan, Option<()>> {
    let mut c = restore(core, c, path, left)?;
    (c.locate, c.file, c.grown) = (Some(file.1), file, true);
    Ok(c)
}

/// The scan of `key` this look goes on with, or a new one; Err: the look waits and nothing changes.
#[allow(clippy::too_many_arguments)]
fn scan_of(core: &Core, key: &Key, b: &Basis, from: u64, file: FileAt, left: &mut Left, grow: Option<&Grow>) -> Result<StaleScan, ()> {
    let kept = core.summarizer.stale.lock().unwrap_or_else(|e| e.into_inner()).get(key).filter(|c| c.from == from).cloned();
    let fresh = |grown| StaleScan {
        from,
        end: 0,
        file,
        next: from,
        locate: Some(file.1),
        skipping: false,
        noted: Noted::default(),
        path: b.path.clone(),
        bind: grow.map_or(0, |g| g.bind),
        pos: b.pos,
        tail: Vec::new(),
        sealed: Default::default(),
        named: exclusion::Named::default(),
        grown,
    };
    // a scan under way stands on the very file it began on; one that went on across growth is the recent turns' alone
    if let Some(c) = &kept
        && c.file == file
        && (grow.is_some() || !c.grown)
    {
        return match restore(core, c.clone(), &b.path, left) {
            Ok(c) => Ok(c),
            Err(Some(())) => Err(()),
            // the same file by its time and length, other bytes: judged whole, which a catch-up begins never
            Err(None) if grow.is_some_and(|g| g.catch_up) => Err(()),
            Err(None) => Ok(fresh(false)),
        };
    }
    let Some(g) = grow else { return Ok(fresh(false)) };
    // the file only grew: the scan under way first, else the finished judgment; the position, which moves only when a judgment is whole, must
    // not lie before where it stood
    if let Some(c) = kept.filter(|c| c.path == b.path && c.bind == g.bind && !c.named.over && b.pos >= c.pos && grew(&c.file, &file)) {
        match go_on(core, c, &b.path, file, left) {
            Ok(c) => return Ok(c),
            Err(Some(())) => return Err(()),
            Err(None) => {}
        }
    }
    if let Some(j) = &g.base
        && let Some(base) = &j.base
        && b.pos.is_some_and(|p| p >= j.end as i64)
        && grew(&j.file, &file)
    {
        let sealed = (base.tail.clone(), j.end.saturating_sub(j.from).min(TAIL));
        let c = StaleScan { end: j.end, next: j.end, sealed, named: base.named.clone(), ..fresh(true) };
        match go_on(core, c, &b.path, file, left) {
            Ok(c) => return Ok(c),
            Err(Some(())) => return Err(()),
            Err(None) => {}
        }
    }
    // a whole judgment: the finished one says nothing of this file any more
    if g.catch_up {
        return Err(());
    }
    core.summarizer.judged.drop_judgment(key.0, &key.1);
    Ok(fresh(false))
}

/// Reads `[from, E)` of the transcript, E the end of the last complete line when the look began, and judges every line: a lineage record of any
/// shape that holds an excluded session's id excludes this one (U248), a marker that cannot be looked at moves nothing, and any other record
/// (unknown ones and lineage records that are not whole included, each noted by its label and reason) is consumed. Every read is charged to `left` before it is made (a read that fails partway has been paid for): the search of E (backwards from the end of the file, in
/// chunks), each window of at most 8 MiB and the rest of an over-long line, which is left out, as a run does. A scan that has no more to spend
/// keeps where it stands (what it located, how far it judged, whether it is inside an over-long line) and resumes there at the next look while the
/// file is the same one; an unfinished line is never taken as judged, and neither the boundary nor a lineage record is passed over to save reads.
#[allow(clippy::too_many_arguments)]
pub(super) fn judge_lineage(core: &Core, host: Host, sid: &str, b: &Basis, from: u64, left: &mut Left, grow: Option<&Grow>, w: i64) -> rusqlite::Result<Judged> {
    let (key, path): (Key, &str) = ((host.as_str(), sid.to_string()), &b.path);
    let scans = || core.summarizer.stale.lock().unwrap_or_else(|e| e.into_inner());
    let abandon = |r: Judged| {
        scans().remove(&key);
        Ok(r)
    };
    let p = Path::new(path);
    // the session's own gate comes first: while it cannot be looked at (or is shut) nothing of its file is read or concluded
    let gate = || exclusion::state(&core.conn(), &core.summarizer.home, host.as_str(), sid, w).map(|s| s == exclusion::State::Normal);
    if !gate()? {
        return abandon(Judged::Wait);
    }
    let Ok(Some(file)) = file_at(p) else { return abandon(Judged::Wait) };
    // a file that cannot be opened (a folder, a file the host holds locked) waits, whatever its length says
    if std::fs::File::open(p).is_err() {
        return abandon(Judged::Wait);
    }
    // any other change of identity, length or time makes what was judged no evidence, and the range is judged again from its start
    let Ok(mut c) = scan_of(core, &key, b, from, file, left, grow) else { return Ok(Judged::Wait) };
    // the exclusion is irreversible: it lands only over the binding and the file this judgment stands on
    let exclude = |file: &FileAt| exclusion::turn_off_if(core, host.as_str(), sid, &|tx| judgment_stands(core, tx, host, sid, b, file, w), w);
    // the sessions earlier records named are looked at before the judgment goes on, and again after its last read
    let named = |c: &StaleScan| match grow {
        Some(_) => exclusion::named_state(core, &c.named.digests),
        None => Ok(exclusion::State::Normal),
    };
    match named(&c)? {
        exclusion::State::Normal => {}
        exclusion::State::Unsure => return abandon(Judged::Wait),
        exclusion::State::Off => return abandon(if exclude(&c.file)? { Judged::Off } else { Judged::Wait }),
    }
    let stop = || core.summarizer.stopping() || core.summarizer.tests.load(std::sync::atomic::Ordering::SeqCst) > 0;
    // E: the end of the last complete line (0 when there is none), searched backwards from where the search stands
    while let Some(at) = c.locate {
        if at == 0 {
            (c.end, c.locate) = (0, None);
            break;
        }
        if left.bytes == 0 || stop() {
            keep(core, key, c);
            return Ok(Judged::Wait);
        }
        let n = at.min(CHUNK).min(left.bytes);
        // the bytes are reserved before the read, so a read that fails partway has been charged all the same
        left.bytes -= n;
        let Ok(buf) = read_at(core, p, at - n, n, left.piece) else { return abandon(Judged::Wait) };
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
            keep(core, key, c);
            return Ok(Judged::Wait);
        }
        if c.skipping {
            // inside an over-long line: on to its LF (it is a complete line, so E lies beyond it), the line left out
            let n = (c.end - c.next).min(CHUNK).min(left.bytes);
            left.bytes -= n;
            let Ok(buf) = read_at(core, p, c.next, n, left.piece) else { return abandon(Judged::Wait) };
            let taken = match buf.iter().position(|&x| x == b'\n') {
                Some(i) => {
                    c.skipping = false;
                    i + 1
                }
                None => buf.len(),
            };
            keep_tail(&mut c.tail, &buf[..taken]);
            c.next += taken as u64;
            continue;
        }
        left.windows -= 1;
        core.summarizer.probe("skip-window");
        if !gate()? {
            return abandon(Judged::Wait);
        }
        let n = (c.end - c.next).min(transcript::WINDOW).min(left.bytes);
        left.bytes -= n;
        let Ok(text) = read_at(core, p, c.next, n, left.piece) else { return abandon(Judged::Wait) };
        let Some(last) = text.iter().rposition(|&x| x == b'\n') else {
            if n == transcript::WINDOW {
                // 8 MiB without an LF: an over-long line, left out as a run does, up to its LF
                keep_tail(&mut c.tail, &text);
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
            let unknown = match transcript::scan_class(host, sid, line, &|t: &str| t.to_string()) {
                Scanned::Lineage(record) => match exclusion::inherit_state(core, host, &record.ids.0)? {
                    exclusion::State::Normal => {
                        c.named.add(host, &record.ids.0);
                        !record.whole
                    }
                    exclusion::State::Unsure => return abandon(Judged::Wait),
                    exclusion::State::Off => return abandon(if exclude(&c.file)? { Judged::Off } else { Judged::Wait }),
                },
                Scanned::Other(class) => {
                    debug_assert!(!matches!(class, Class::Derived(_)), "a lineage record is judged above, never passed here");
                    matches!(class, Class::Unknown(_))
                }
            };
            if unknown {
                note_label(core, host, sid, transcript::unknown_label(host, sid, line, &unchanged), &mut c.noted);
            }
        }
        keep_tail(&mut c.tail, body);
        c.next += last as u64 + 1;
    }
    core.summarizer.probe("judge-end");
    match named(&c)? {
        exclusion::State::Normal => {}
        exclusion::State::Unsure => return abandon(Judged::Wait),
        exclusion::State::Off => return abandon(if exclude(&c.file)? { Judged::Off } else { Judged::Wait }),
    }
    // the file the judgment stood on is still the one there: otherwise nothing was judged. One that only grew meanwhile keeps the progress of
    // a judgment for the recent turns, which the next look goes on with
    match file_at(p) {
        Ok(Some(f)) if f == c.file => {}
        Ok(Some(f)) if grow.is_some() && grew(&c.file, &f) => {
            c.grown = true;
            keep(core, key, c);
            return Ok(Judged::Wait);
        }
        _ => return abandon(Judged::Wait),
    }
    scans().remove(&key);
    Ok(Judged::Done(Box::new(c)))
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
fn binding_stands(core: &Core, tx: &Connection, host: Host, sid: &str, b: &Basis, w: i64) -> rusqlite::Result<bool> {
    let same: bool = tx
        .query_row(
            "SELECT transcript_path=?3 AND hook_seq=?4 AND project_id=?5 AND summary_offset IS ?6 AND legacy=?7 FROM session WHERE host=?1 AND session_id=?2",
            params![host.as_str(), sid, b.path, b.hook_seq, b.project, b.pos, b.legacy],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false);
    Ok(same && !exclusion::is_off(tx, &core.summarizer.home, host.as_str(), sid, w)?)
}

/// `binding_stands`, and its file is the one judged: checked on the transaction that records a conclusion that cannot be taken back.
fn judgment_stands(core: &Core, tx: &Connection, host: Host, sid: &str, b: &Basis, file: &FileAt, w: i64) -> rusqlite::Result<bool> {
    Ok(binding_stands(core, tx, host, sid, b, w)? && matches!(file_at(Path::new(&b.path)), Ok(Some(f)) if f == *file))
}

fn basis_of(p: &Pending) -> Basis {
    Basis { path: p.path.clone(), hook_seq: p.hook_seq, project: p.project_id.clone(), pos: (!p.pos_null).then_some(p.offset as i64), legacy: false }
}

/// The scan before a digest call (spec section 4): the range from the session's position (byte 0 while none is established) to the end of
/// the last complete line seen at this look is judged, then the position moves there (guarded). None: the call waits. A stored path with no
/// file at it (NotFound only) or no stored path is an empty scan; a source that is there and cannot be looked at waits, whatever the position.
fn scan_source(core: &Core, host: Host, sid: &str, b: &Basis, w: i64) -> rusqlite::Result<Option<Src>> {
    // the check's own scan is this session's judgment for now (0026): the background one leaves it to the next check
    core.summarizer.examined.lock().unwrap_or_else(|e| e.into_inner()).insert((host.as_str(), sid.to_string()));
    if b.path.is_empty() {
        return Ok(Some(Src::Null));
    }
    match file_at(Path::new(&b.path)) {
        Ok(None) => return absent(core, host, sid, b, w),
        Err(_) => return Ok(None),
        Ok(Some(_)) => {}
    }
    let from = b.pos.map_or(0, |o| o.max(0) as u64);
    let mut left = Left::look();
    let Judged::Done(scan) = judge_lineage(core, host, sid, b, from, &mut left, None, w)? else { return Ok(None) };
    let StaleScan { end, file, noted, .. } = *scan;
    if end <= from && (b.pos.is_some() || end == 0) {
        return Ok(Some(Src::At { file, from: b.pos, to: b.pos }));
    }
    core.summarizer.probe("scan-commit");
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // the judgment moves the position only while the file is the one judged and the session is the one read
    if !judgment_stands(core, &tx, host, sid, b, &file, w)? {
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
fn absent(core: &Core, host: Host, sid: &str, b: &Basis, w: i64) -> rusqlite::Result<Option<Src>> {
    let at = b.pos.unwrap_or(0);
    core.summarizer.probe("scan-absent");
    if at <= 0 {
        return Ok(Some(Src::Absent));
    }
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !binding_stands(core, &tx, host, sid, b, w)? {
        return Ok(None);
    }
    if exclusion::mid_kind(&tx, host.as_str(), sid)?.is_none() {
        tx.execute("UPDATE session SET summary_offset=0, summary_item=0 WHERE host=?1 AND session_id=?2", params![host.as_str(), sid])?;
    }
    tx.commit()?;
    Ok(Some(Src::Absent))
}

/// The look's scan for a call: false, the call waits.
pub(super) fn scanned(core: &Core, c: &mut Call, w: i64) -> rusqlite::Result<bool> {
    let p = &c.p;
    let Some(src) = scan_source(core, p.host, &p.session_id, &basis_of(p), w)? else { return Ok(false) };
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
/// inherited. False: the session is bound otherwise now and nothing moved.
fn rewind(core: &Core, p: &Pending, src: &Src, w: i64) -> rusqlite::Result<bool> {
    // the position the judgment left (None: it moved nothing, whatever the position is now) and where a mid-conversation session goes back to
    let (left, from) = match src {
        Src::At { from, to, .. } => (*to, *from),
        Src::Absent => (None, None),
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
    let target = if mid { from.filter(|_| left.is_some()) } else { Some(0) };
    if (mid && left.is_none()) || target == b.pos || (b.pos.is_none() && target == Some(0)) {
        return Ok(true);
    }
    if !binding_stands(core, &tx, host, sid, &b, w)? {
        return Ok(false);
    }
    tx.execute("UPDATE session SET summary_offset=?3, summary_item=0 WHERE host=?1 AND session_id=?2", params![host.as_str(), sid, target])?;
    tx.commit()?;
    Ok(true)
}

/// Whether the source is as the scan left it, right before an attempt uses the judgment. When it changed (a rewrite, a replacement, a file
/// that appeared or went, an append), the position the scan moved is taken back and the range is judged anew by the rules of a look, a few
/// times at most; false (no attempt, nothing charged, the position where the next look judges it) when it does not settle or cannot be judged.
pub(super) fn source_holds(core: &Core, c: &Call, w: i64) -> rusqlite::Result<bool> {
    let p = &c.p;
    for round in 0..3 {
        let src = c.src.borrow().clone();
        if matches!(src, Src::Null) {
            return Ok(true);
        }
        // an excluded or abandoned session, or a snapshot that is gone, is never read again or has its position moved by an old judgment
        {
            let conn = core.conn();
            if !bound_ok(core, &conn, p, w)? || !snapshot_ok(&conn, p.host.as_str(), &p.session_id, &c.rows)? {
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
        if !rewind(core, p, &src, w)? {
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
        match scan_source(core, p.host, &p.session_id, &b, w)? {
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
/// included) is judged again from the boundary, never from where an earlier judgment ended, unless it only grew under the conditions of
/// summarizer-runs.md (Source judgment): a cursor alone is no proof of the bytes before it. `left`
/// is the windows the caller's look still may read; a judgment the budget cuts off resumes at the next look.
pub(super) fn judge_recent(core: &Core, host: Host, sid: &str, left: &mut Left, w: i64) -> rusqlite::Result<()> {
    let _one = core.summarizer.judge.lock().unwrap_or_else(|e| e.into_inner());
    judge_source(core, host, sid, left, false, w)
}

/// `judge_recent` under the judge's lock, which the caller holds. `catch_up`: the catch-up of a start, which only continues a finished
/// judgment of a file that only grew and on any failure drops no evidence, boundary or position.
pub(super) fn judge_source(core: &Core, host: Host, sid: &str, left: &mut Left, catch_up: bool, w: i64) -> rusqlite::Result<()> {
    let (h, ev) = (host.as_str(), &core.summarizer.judged);
    let forget = || {
        if !catch_up {
            ev.forget(h, sid);
        }
    };
    if core.summarizer.running.lock().unwrap_or_else(|e| e.into_inner()).contains(&(h, sid.to_string())) {
        return Ok(());
    }
    core.summarizer.probe("judge-source");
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
        forget();
        return Ok(());
    };
    // a held session has no eligible turn, and a flagged one is consumed by its own look
    if held || legacy {
        return Ok(());
    }
    // the catch-up continues only a finished judgment of this very file that has only grown since: looked at before anything is read
    if catch_up && !matches!((ev.judgment(h, sid), path.as_deref().map(|p| file_at(Path::new(p)))), (Some(j), Some(Ok(Some(f)))) if j.base.is_some() && grew(&j.file, &f)) {
        return Ok(());
    }
    // U120: the marker, then a Codex copy's own first header, before the file of the session is read for anything
    if if catch_up { exclusion::gate_within(core, host, sid, &mut left.bytes, w)? } else { exclusion::gate(core, host, sid, w)? } {
        forget();
        return Ok(());
    }
    let (bind, mid) = {
        let conn = core.conn();
        (bind_of(&conn, h, sid)?, exclusion::mid_kind(&conn, h, sid)?)
    };
    let boundary = path.as_deref().and_then(|p| ev.start(h, sid, p)).or_else(|| (mid.is_none() && bind == 0).then_some(0));
    let (Some(path), Some(pos), Some(boundary)) = (path, pos, boundary) else {
        forget();
        return Ok(());
    };
    let Ok(Some(now)) = file_at(Path::new(&path)) else {
        forget();
        return Ok(());
    };
    // a file that changed in any way is no longer the one judged, and the source is withheld until it is judged again: from where the judgment
    // ended when the file only grew, else whole, from the allowed start boundary
    let last = ev.judgment(h, sid).filter(|j| j.path == path && j.bind == bind);
    if last.as_ref().is_some_and(|j| j.from <= boundary && j.file == now) {
        return Ok(());
    }
    let grow = Grow { bind, base: last.filter(|j| j.from == boundary), catch_up };
    let b = Basis { path: path.clone(), hook_seq, project, pos: Some(pos), legacy: false };
    let scan = match judge_lineage(core, host, sid, &b, boundary, left, Some(&grow), w)? {
        Judged::Done(scan) => scan,
        Judged::Off => {
            ev.forget(h, sid);
            return Ok(());
        }
        Judged::Wait => return Ok(()),
    };
    core.summarizer.probe("judge-commit");
    let (end, file) = (scan.end, scan.file);
    let mut conn = core.conn();
    // the catch-up never waits for another writer while it holds the one connection, which the start is about to use
    if catch_up {
        conn.busy_timeout(std::time::Duration::ZERO)?;
    }
    let landed = (|| -> rusqlite::Result<Option<Vec<String>>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // the judgment stands only while the file is the one judged, the session is the one read and the binding generation is the one it stood on
    if !judgment_stands(core, &tx, host, sid, &b, &file, w)? || bind_of(&tx, h, sid)? != bind {
        return Ok(None);
    }
    if (pos as u64) < end {
        // a run may have begun since this judgment looked: the move would keep it from taking its own scan back, and its reply would be void.
        // (An exclusion this judgment concludes is meant to drop the run's result.)
        if core.summarizer.running.lock().unwrap_or_else(|e| e.into_inner()).contains(&(h, sid.to_string())) {
            return Ok(None);
        }
        let n = tx.execute(
            "UPDATE session SET summary_offset=?4, summary_item=0 WHERE host=?1 AND session_id=?2 AND transcript_path=?3 AND summary_offset IS ?5 AND legacy=0
               AND hook_seq=?6 AND project_id=?7",
            params![h, sid, b.path, end as i64, b.pos, b.hook_seq, b.project],
        )?;
        if n != 1 {
            return Ok(None);
        }
    }
    let fresh = store_labels(&tx, host, sid, &scan.noted)?;
    tx.commit()?;
    Ok(Some(fresh))
    })();
    if catch_up {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
    }
    drop(conn);
    let Some(fresh) = landed? else {
        // growth between the last read and here keeps the progress, as growth during the scan does
        if matches!(file_at(Path::new(&path)), Ok(Some(f)) if grew(&file, &f)) {
            let mut scan = *scan;
            scan.grown = true;
            keep(core, (h, sid.to_string()), scan);
        }
        return Ok(());
    };
    announce(core, host, sid, &scan.noted, fresh);
    // nothing to go on from where the file ends before the start boundary
    let base = (!scan.named.over && end >= boundary).then(|| crate::recent::Base { tail: scope::sha256_hex(&scan.tail), named: scan.named });
    ev.record(h, sid, crate::recent::Judgment { path, bind, file, from: boundary, end, base });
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
                    match judge_lineage(core, host, sid, &basis, from, &mut Left::look(), None, w)? {
                        Judged::Done(scan) => {
                            noted = scan.noted;
                            (Some(scan.end), Some(Some(scan.file)))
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
    if exclusion::is_off(&tx, &core.summarizer.home, h, sid, w)? {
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
        if offset.is_some_and(|a| restart && (a > 0 || item > 0)) {
            let n = tx.execute(
                "UPDATE session SET summary_offset=0, summary_item=0 WHERE host=?1 AND session_id=?2 AND legacy=1 AND transcript_path IS ?3 AND summary_offset IS ?4
                   AND summary_item=?5 AND hook_seq=?6 AND project_id=?7",
                params![h, sid, path, offset, item, hook_seq, project],
            )?;
            if n == 1 {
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

/// The turns of a snapshot as the input shows them and the typed evidence of the prompts it sends.
struct Rendered {
    text: String,
    sent: Vec<SentLine>,
    /// The `User:`, `Agent asks:` and `Choice means:` entries of `text`: what the check call gets (0041 spec 4.4).
    users: Vec<String>,
    /// The words the user typed in the sent entries: those of the user's own scripts, and all of them (0044 spec 5).
    words: (usize, usize),
}

/// The first `keep` lines of a list of `all`, with a marker for the others.
fn cut_list<'a>(lines: impl Iterator<Item = &'a str>, keep: usize, all: usize) -> String {
    let mut out: Vec<String> = lines.take(keep).map(String::from).collect();
    out.extend((all > keep).then(|| format!("[{} more left out]", all - keep)));
    out.join("\n")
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

/// What the input can show of one row: its prompt's part and its `Assistant:` entry.
struct Turn {
    prompt: Option<Asked>,
    answer: Option<String>,
}

/// A prompt as the input shows it, with what the run judges by it while it is sent.
struct Asked {
    lines: Vec<String>,
    /// Its `User:`, `Agent asks:` and `Choice means:` entries.
    users: Vec<String>,
    wording: Option<String>,
    words: (usize, usize),
    sent: Option<SentLine>,
}

/// Whether the input shows an entry of a prompt: of a turn that read another project's memory only what the user typed is a source (0064 spec 6.3).
fn shows(entry: &str, quiet: bool) -> bool {
    !quiet || !entry.starts_with("Pasted ")
}

/// The rows for `plan`: when their lengths are over `TURNS_MAX`, one with a paste or of the question tool counts what the input shows of it. One text is held at a time.
fn shown_rows(conn: &Connection, c: &Call) -> rusqlite::Result<Vec<Row>> {
    let mut rows = c.rows.clone();
    let (.., na, np) = plan(&rows);
    if na + np == 0 {
        return Ok(rows);
    }
    let mut st = conn.prepare_cached("SELECT prompt, prompt_spans, quiet FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4 AND prompt IS NOT NULL")?;
    for r in rows.iter_mut().filter(|r| r.folded) {
        let row = st.query_row(params![c.p.host.as_str(), c.p.session_id, r.turn, r.version], |x| Ok((x.get::<_, String>(0)?, x.get::<_, Option<String>>(1)?, x.get::<_, bool>(2)?))).optional()?;
        // a row that changed or is gone ends the run where its text is read
        let Some((text, spans, quiet)) = row else { continue };
        let spans: Option<Vec<(usize, usize)>> = spans.map(|t| serde_json::from_str(&t).unwrap_or_default());
        let entries = evidence::entries(&text, spans.as_deref()).0;
        let chars: usize = entries.iter().filter(|e| shows(e, quiet)).map(|e| e.chars().count() + 1).sum();
        // `plan` adds the label and the line break of the piece
        r.prompt = Some(chars.saturating_sub("User: ".len() + 1));
    }
    Ok(rows)
}

/// The turns of a call within `TURNS_MAX`, one for each row of the snapshot, with the answers and prompts that `plan` left out. None: a row of
/// the snapshot changed or is gone (the next look builds a new snapshot).
fn read_turns(core: &Core, c: &Call) -> rusqlite::Result<Option<Vec<Turn>>> {
    let conn = core.conn();
    let (keep_p, keep_a, ..) = plan(&shown_rows(&conn, c)?);
    let mut out = Vec::with_capacity(c.rows.len());
    let mut st = conn.prepare_cached("SELECT prompt, answer, prompt_spans, quiet FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4 AND closed_ms IS NOT NULL")?;
    for (i, r) in c.rows.iter().enumerate() {
        if !keep_p[i] && !keep_a[i] {
            out.push(Turn { prompt: None, answer: None });
            continue;
        }
        let Some((prompt, answer, spans, quiet)) = st
            .query_row(params![c.p.host.as_str(), c.p.session_id, r.turn, r.version], |x| {
                Ok((x.get::<_, Option<String>>(0)?, x.get::<_, Option<String>>(1)?, x.get::<_, Option<String>>(2)?, x.get::<_, bool>(3)?))
            })
            .optional()?
        else {
            return Ok(None);
        };
        let prompt = prompt.filter(|_| keep_p[i]).map(|text| {
            // only a question tool's row has no spans; spans that cannot be read preserve nothing
            let spans: Option<Vec<(usize, usize)>> = spans.map(|t| serde_json::from_str(&t).unwrap_or_default());
            let (entries, typed) = evidence::entries(&text, spans.as_deref());
            let (users, lines) = (entries.iter().filter(|e| shows(e, true)).cloned().collect(), entries.iter().filter(|e| shows(e, quiet)).cloned().collect());
            // a question tool's row, which has no spans, is one that was captured before the read
            let wording = if quiet && spans.is_some() { typed.iter().filter_map(|&(a, b)| text.get(a..b)).collect::<Vec<_>>().join(" ") } else { text.clone() };
            let wording = (!quiet || !wording.trim().is_empty()).then(|| wording.chars().take(WORDING_CHARS).collect());
            // a quote counts only inside one preserved span of the typed text of a prompt that is sent (never across a seam or an omission)
            let spans_typed = typed;
            let typed: Vec<&str> = spans_typed.iter().filter_map(|&(a, b)| text.get(a..b)).collect();
            let words = typed.iter().map(|t| core.language.words(t)).fold((0, 0), |sum, (theirs, all)| (sum.0 + theirs, sum.1 + all));
            let runs: Vec<String> = typed.into_iter().map(evidence::normalize).filter(|r| !r.is_empty()).collect();
            let sent = (!runs.is_empty()).then(|| {
                let cut = transcript::cut_marker(&text);
                let pieces = spans_typed.iter().filter(|&&(a, b)| text.get(a..b).is_some()).map(|&(a, b)| {
                    let at_cut = cut.as_ref().map_or((false, false), |c| (c.end == a, c.start == b));
                    Piece::new(&text, a..b, at_cut)
                });
                SentLine { runs, typed: pieces.collect() }
            });
            Asked { lines, users, wording, words, sent }
        });
        let answer = answer.filter(|_| keep_a[i]).map(|text| format!("Assistant: {}", sanitize::indent(&text)));
        out.push(Turn { prompt, answer });
    }
    Ok(Some(out))
}

/// The newest prompts, newest first, each cut to one search wording (0041 spec 3).
fn wordings<'a>(prompts: impl DoubleEndedIterator<Item = &'a Asked>) -> Vec<String> {
    prompts.rev().filter_map(|a| a.wording.clone()).take(WORDINGS).collect()
}

/// The turns that stay, as the input shows them.
fn render(rows: &[Row], turns: Vec<Turn>, k: &input::Kept) -> Rendered {
    let gone = left_out(rows, k);
    let mut lines: Vec<String> = (gone != (0, 0)).then(|| marker(gone.0, gone.1)).into_iter().collect();
    let mut out = Rendered { text: String::new(), sent: Vec::new(), users: Vec::new(), words: (0, 0) };
    for (i, t) in turns.into_iter().enumerate() {
        if let Some(a) = t.prompt.filter(|_| k.prompts[i]) {
            lines.extend(a.lines);
            out.users.extend(a.users);
            out.sent.extend(a.sent);
            out.words = (out.words.0 + a.words.0, out.words.1 + a.words.1);
        }
        lines.extend(t.answer.filter(|_| k.answers[i]));
    }
    out.text = lines.join("\n");
    out
}

/// Whether fewer than three words in ten that the user typed are in the user's language; else everything added is in it (0044 spec 5).
fn foreign((theirs, all): (usize, usize)) -> bool {
    theirs == 0 || theirs * 10 < all * 3
}

/// The answers and prompts of the snapshot that an input does not show.
fn left_out(rows: &[Row], k: &input::Kept) -> (usize, usize) {
    let gone = |has: &dyn Fn(&Row) -> bool, kept: &[bool]| rows.iter().zip(kept).filter(|(r, kept)| has(r) && !**kept).count();
    (gone(&|r| r.answer.is_some(), &k.answers), gone(&|r| r.prompt.is_some(), &k.prompts))
}

// ---- the run ----

/// What the outcome does to the snapshot's rows.
#[derive(Clone)]
pub(super) enum Take {
    /// Nothing: a failure, a stop, a limit, a guard or a stale result.
    Keep,
    /// An applied edit, a skip or a clean-skip: the rows are consumed with the call.
    Consume,
    /// A malformed answer: the first one makes the snapshot a retry unit, the second consumes it (`skipped_malformed`).
    Malformed,
}

/// What stands between a call and its attempt.
enum Rev {
    Ok,
    /// A row of the snapshot changed or is gone, or the session moved: no call, nothing written.
    Snapshot,
    /// The source is not as the scan judged it and could not be judged anew now: no attempt, nothing charged.
    Source,
}

/// How a call of the run itself ended, with the second send that a cut answer gets (0065 spec 4.4).
enum Sent {
    /// The last reply, its latency and its time.
    Got(Reply, Option<i64>, i64),
    /// No call was made: the group is past its interval.
    Past,
    /// The answer was cut and the run ends before the second send; what was paid is in the ledger, or the wait of an outcome that could not be stored holds.
    Ended(Ran),
}

/// The rows of a run's calls and what a call beside the answer to apply left behind.
struct More {
    rows: Vec<LogRow>,
    /// The row of the answer to apply.
    fin_row: usize,
    stop: Option<&'static str>,
    limit: Option<(Option<i64>, bool)>,
    hint: Option<i64>,
    void: bool,
}

impl More {
    /// The answer of `row`'s call is applied in the place of the one before, whose row keeps `outcome`.
    fn take(&mut self, row: LogRow, outcome: &'static str) {
        self.rows[self.fin_row].outcome = outcome;
        self.rows.push(row);
        self.fin_row = self.rows.len() - 1;
    }

    /// The result still stands and the backend may be called again.
    fn goes_on(&self) -> bool {
        !self.void && self.stop.is_none() && self.limit.is_none()
    }
}

/// What is logged when the source could not be judged again after a call was made (a fixed text: no data).
const RECHECK_FAILED: &str = "the source could not be judged again after the call; its result is not applied";

/// Whether every row of the call still has the version it had and no forget or purge ran in its project.
fn unchanged(core: &Core, c: &Call) -> rusqlite::Result<bool> {
    let conn = core.conn();
    Ok(snapshot_ok(&conn, c.p.host.as_str(), &c.p.session_id, &c.rows)? && forget_gen(&conn, &c.p.project_id)? == c.forget_gen)
}

/// How a run ended that a judgment stopped before its call: a source or a document counts as not to be judged also where the group itself
/// or what its session is bound to changed.
fn before_call(core: &Core, c: &Call, w: i64) -> rusqlite::Result<Ran> {
    let same = unchanged(core, c)? && bound_ok(core, &core.conn(), &c.p, w)?;
    Ok(if same { Ran::Held } else { Ran::Changed })
}

/// Runs the group of `c`. Beside how it ended: whether a call reached a backend, so that the run counts however it ended (0074 spec 1).
pub(super) fn run(core: &Core, s: &SummarizerSettings, list: &[String], c: &Call, now: &dyn Fn() -> i64) -> rusqlite::Result<(Ran, bool)> {
    let called = std::cell::Cell::new(false);
    run_group(core, s, list, c, now, &called).map(|ran| (ran, called.get()))
}

fn run_group(core: &Core, s: &SummarizerSettings, list: &[String], c: &Call, now: &dyn Fn() -> i64, called: &std::cell::Cell<bool>) -> rusqlite::Result<Ran> {
    let (w, p) = (now(), &c.p);
    let host = p.host.as_str();
    if exclusion::gate(core, p.host, &p.session_id, w)? {
        return Ok(Ran::Held);
    }
    let first = states::route(&core.conn(), list, s.quota_hold_percent, w)?.backend().unwrap_or(&list[0]).to_string();
    core.summarizer.probe("snapshot");
    // before dispatch every row must exist with the version it had, and no forget or purge may have run in the project (its text is not sent to
    // a model): otherwise this is no call and nothing is written
    if !unchanged(core, c)? {
        return Ok(Ran::Changed);
    }
    // a group with no prompt and no answer to send: consumed with its marks, no call, edit or metrics
    if c.rows.iter().all(|r| r.prompt.unwrap_or(0) == 0 && r.answer.unwrap_or(0) == 0) {
        if !source_holds(core, c, w)? {
            return before_call(core, c, w);
        }
        return finish(core, s, &first, c, Fin { take: Take::Consume, ..Fin::new(vec![], Fails::Keep) }, w).map(Ran::without_call);
    }
    let Some(turns) = read_turns(core, c)? else { return before_call(core, c, w) };
    // the document the input shows (0028 spec 3), read under the author-state gate once; an author whose state cannot be read waits like an
    // unjudged source: no call, nothing charged, the next look reads it again
    // the newest sequence before anything the input shows is read: a work with a later `base_rev` began since (0051 spec 5.7)
    let since = policy::max_seq(&core.conn())?;
    let Some((doc_text, first_shown)) = document_input(core, p, p.stop_work, w)? else { return before_call(core, c, w) };
    let others = listed_works(core, p, p.stop_work, w)?;
    let (listed, listing) = standing_listing(core, p, w)?;
    core.summarizer.probe("listed");
    let t0 = Instant::now();
    let wt = scope::worktree_path(&core.conn(), &p.stop_worktree)?;
    let facts = git_facts(core, p, wt.as_deref().map(Path::new));
    let mut known = items::known(core, p, &wordings(turns.iter().filter_map(|t| t.prompt.as_ref())), w)?;
    let first_asked = choice(core, &first_shown, &others.lines);
    let mut language = core.language.name.as_ref().map_or_else(String::new, |name| format!("Language of the user: {name}"));
    // what fits the limit of an input, chosen once for the run (0065 spec 3.2); a second call and a correction keep it
    let known_lines: Vec<&str> = known.iter().filter(|x| x.shown).map(|x| x.line.as_str()).collect();
    let lists = |k: &input::Kept| {
        let standing = cut_list(listing.iter().map(String::as_str), k.standing, listing.len());
        [standing, cut_list(known_lines.iter().copied(), k.known, known.len()), facts.render(k.uncommitted, k.commits, k.paths)]
    };
    let k = {
        let (uncommitted, commits, paths) = facts.counts();
        let whole = input::Kept {
            prompts: turns.iter().map(|t| t.prompt.is_some()).collect(),
            answers: turns.iter().map(|t| t.answer.is_some()).collect(),
            paths,
            commits,
            uncommitted,
            known: known_lines.len(),
            standing: listing.len(),
        };
        let line = |s: &String| input::weight(s) + input::weight("\n");
        let prompts: Vec<usize> = turns.iter().map(|t| t.prompt.iter().flat_map(|a| &a.lines).map(line).sum()).collect();
        let answers: Vec<usize> = turns.iter().map(|t| t.answer.iter().map(line).sum()).collect();
        let parts = |parts: &[(&str, &str)]| parts.iter().map(|(name, body)| input::weight(&input::part(name, body))).sum::<usize>();
        // the turns' part without its lines; the line break after the last part is not sent
        let stays = parts(&[("document", &doc_text), ("turns", "\n"), ("question", &first_asked)]) - 3 * input::weight("\n");
        let words: Vec<(usize, usize)> = turns.iter().map(|t| t.prompt.as_ref().map_or((0, 0), |a| a.words)).collect();
        let sum = |costs: &[usize], kept: &[bool]| costs.iter().zip(kept).filter(|x| *x.1).map(|x| x.0).sum::<usize>();
        input::fit(whole, |k| {
            let (answers_out, prompts_out) = left_out(&c.rows, k);
            let [standing, known, facts] = lists(k);
            let said = words.iter().zip(&k.prompts).filter(|x| *x.1).fold((0, 0), |s, (w, _)| (s.0 + w.0, s.1 + w.1));
            let gone = if answers_out + prompts_out > 0 { line(&marker(answers_out, prompts_out)) } else { 0 };
            let listed = parts(&[("standing_decisions", &standing), ("known_items", &known), ("git_facts", &facts), ("language", if foreign(said) { "" } else { &language })]);
            stays + sum(&prompts, &k.prompts) + sum(&answers, &k.answers) + gone + listed
        })
    };
    let [standing, known_part, facts_text] = lists(&k);
    drop(known_lines);
    known.iter_mut().filter(|x| x.shown).skip(k.known).for_each(|x| x.shown = false);
    let turns = render(&c.rows, turns, &k);
    if foreign(turns.words) {
        language.clear();
    }
    // the checks of an answer (0086 spec 8) read beside the answer what its call showed
    let (files, dirty) = facts.uncommitted.as_ref().map_or((None, false), |(u, whole)| ((*whole && k.uncommitted == u.len() && facts.beyond.0 == 0).then_some(u.as_slice()), k.uncommitted.min(u.len()) > 0));
    let users: Vec<String> = turns.users.iter().filter_map(|u| u.strip_prefix("User:")).map(evidence::normalize).collect();
    let korean = language.ends_with(": Korean");
    let settled = |shown: &Shown, list: &[Other], corrected: bool, before: Option<&Answer>, a: &Answer| {
        let listed: Vec<i64> = list.iter().map(|o| o.id).collect();
        let chars = |t: &str| handoff::stored(t, Some(&core.token)).chars().count();
        settle::settle(&settle::Seen { doc: shown.doc.as_ref(), listed: &listed, users: &users, uncommitted: files, dirty, korean, corrected, chars: &chars }, before, a)
    };
    let compose = |head: &str, asked: &str, note: &str| {
        input::whole(&[
            ("document", head),
            ("turns", &turns.text),
            ("standing_decisions", &standing),
            ("known_items", &known_part),
            ("git_facts", &facts_text),
            ("question", asked),
            ("correction", note),
            ("language", &language),
        ])
    };
    let first_input = compose(&doc_text, &first_asked, "");
    // the rule skip's verdict, once per run: a digest holds none of its observations, so it records "no" and the switch stays off
    let failed = rule_failed(core, p, wt.as_deref(), &Part::default(), &facts)?;
    let metrics: Vec<MetricRow> = if core.settings.metrics_enabled { vec![rule_row(failed, now(), t0)] } else { vec![] };
    let consumed = |rows: Vec<LogRow>| Fin { take: Take::Consume, metrics: metrics.clone(), ..Fin::new(rows, Fails::Reset) };
    if rule_skip(core.summarizer.rule_on(), failed) {
        return finish(core, s, &first, c, consumed(vec![LogRow::none("skipped_clean")]), w).map(Ran::without_call);
    }
    let keys = backend::read_env(&core.summarizer.home);
    // right before every attempt (after the backend's preparation, before a fallback and a correction): the rows and the authors of the
    // document are as they were. The connection is never held while a provider is called.
    let revalidate = |shown: &Shown, list: &[Other]| -> rusqlite::Result<Rev> {
        // the scan's judgment of the source is used only while it holds (judged anew when it changed); no file is read under the connection
        // what the read of memory off adopts here, and below, takes the time of this check (0091)
        let w = now();
        if !source_holds(core, c, w)? {
            return Ok(Rev::Source);
        }
        let conn = core.conn();
        if !snapshot_ok(&conn, host, &p.session_id, &c.rows)? || forget_gen(&conn, &p.project_id)? != c.forget_gen || !bound_ok(core, &conn, p, w)? {
            return Ok(Rev::Snapshot);
        }
        // the document the input showed holds as for the result (an author whose state cannot be read, a created, deleted, expired or rebased
        // document, a removal or a goal change since): nothing is sent from an input that shows what the document no longer is
        // and a list is sent only while each of its texts is stored as shown and its author's state is normal (0051 spec 5.7)
        if !document_holds(core, &conn, p, shown, w)? || !list_holds(core, &conn, &others.drifted, list, w)? {
            return Ok(Rev::Source);
        }
        // the read of the document's authors can adopt this session's own marker: judged once more after it, as the binding is
        if exclusion::is_off(&conn, &core.summarizer.home, host, &p.session_id, w)? {
            return Ok(Rev::Snapshot);
        }
        Ok(Rev::Ok)
    };
    for b in list {
        if states::holds(&core.conn(), b, s.quota_hold_percent, now())?.passed_over() {
            continue;
        }
        let Some(backend) = backend_for(core, s, b) else { continue };
        core.summarizer.probe("prepared");
        let (mut shown, mut list, mut input) = (first_shown.clone(), others.lines.as_slice(), first_input.clone());
        let (mut head, mut asked) = (doc_text.clone(), first_asked.clone());
        if !matches!(revalidate(&shown, list)?, Rev::Ok) {
            return before_call(core, c, now());
        }
        match recheck(core, s, b, p, now())? {
            Gate::Go => {}
            Gate::No => {
                settings_changed(core, s, host);
                return Ok(Ran::Held);
            }
        }
        // the daemon stopped and this call did not come to a reply of its own: a killed one returns at the time limit
        let ended = |r: &Reply| core.summarizer.stopping() && (!r.reached || matches!(&r.result, Err(Failure::Transient(m)) if m == backend::TIME_LIMIT));
        let seen = std::cell::RefCell::new(Vec::<Seen>::new());
        // the latest end of the holds that the calls of this run ask for (claude, 0084)
        let quota = std::cell::Cell::new(None::<Option<i64>>);
        let (instructions, schema) = (instructions(&core.language), schema());
        // the last gate before the provider (the first call, a fallback, a correction): the age of the group at the very time this attempt is stamped,
        // the startup retention and the clock rule's value; none is sent for a group known to be past the interval, and nothing is charged. No
        // connection is held into the call. None too for a call that the stop of the daemon ended: it leaves no record but the vendor's episode
        let call = |input: &str, again: bool| -> rusqlite::Result<Option<_>> {
            core.summarizer.probe("attempt");
            let at = now();
            if turn::expired_known(core, &core.conn(), at, c.rows.iter().map(|r| r.closed_ms))? {
                return Ok(None);
            }
            let limit = if again { s.max_output_tokens.saturating_mul(2).min(crate::settings::MAX_OUTPUT_TOKENS) } else { s.max_output_tokens };
            let (mut r, latency, a) = attempt(core, s, b, &*backend, host, (&instructions, &schema), input, limit, &keys);
            called.set(called.get() || r.reached);
            core.summarizer.probe("replied");
            if ended(&r) {
                if r.reached {
                    let mut conn = core.conn();
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    vendor_reached(&tx, s, b, "", now())?;
                    tx.commit()?;
                }
                return Ok(None);
            }
            quota.set(quota.get().max(r.quota));
            // a login that could not be deleted after the call stops the backend before anything else of the run is sent
            if let Some(cause) = a
                && let Err(e) = stop_now(core, host, b, cause, now())
            {
                log(core, host, &format!("cannot store the stop of {b} (database error: {e}); its folder is looked at again before the next call"));
            }
            // the answer is too long for the time limit too, or the model does not take the twofold limit: the input has no usable answer, and that is
            // neither a failure of the provider nor a wrong setting, with which the first send went through. `Cut` is only an answer that came
            let refused = [super::claude::REFUSED_LIMITS, super::api::Api::Anthropic.refused_limits(), super::api::Api::OpenAi.refused_limits()];
            if again && r.reached && matches!(&r.result, Err(Failure::Transient(m)) if m == backend::TIME_LIMIT) || again && matches!(&r.result, Err(Failure::Setup(c)) if refused.contains(c)) {
                r.result = Err(Failure::Unusable(backend::Usage::default()));
            }
            seen.borrow_mut().extend(saw(&r));
            Ok(Some((r, latency, at)))
        };
        let store_cut = |rows: &[LogRow]| {
            let stored = store_paid(core, s, b, c, rows, now());
            match &stored {
                Ok(()) => core.summarizer.note_stored(),
                Err(e) => {
                    log(core, host, &format!("cannot store a cut answer (database error: {e}); it is not asked for again now"));
                    core.summarizer.note_unstored(now(), None);
                }
            }
            stored.is_ok()
        };
        // a call of the run itself: an answer cut at the output limit is in the ledger, with an `other_work` row still `held`, before the same input
        // goes out once more with twice the limit
        let send = |input: &str, holds: &dyn Fn() -> rusqlite::Result<Rev>, held: &mut Option<LogRow>| -> rusqlite::Result<Sent> {
            let Some((r, latency, at)) = call(input, false)? else { return Ok(Sent::Past) };
            if !matches!(r.result, Err(Failure::Cut(_))) {
                return Ok(Sent::Got(r, latency, at));
            }
            let rows: Vec<LogRow> = held.take().into_iter().chain([LogRow::of(core, "cut", Some(input), &r, latency).at(at)]).collect();
            if !store_cut(&rows) {
                return Ok(Sent::Ended(Ran::Held));
            }
            core.summarizer.probe("cut");
            if core.summarizer.stopping() {
                return Ok(Sent::Ended(Ran::Held));
            }
            // the checks before every attempt; from here on nothing sends this paid input again at once
            let go = holds().and_then(|rev| if matches!(rev, Rev::Ok) { recheck(core, s, b, p, now()).map(Some) } else { Ok(None) });
            Ok(match go {
                Ok(Some(Gate::Go)) => match call(input, true) {
                    Ok(Some((r, latency, at))) => Sent::Got(r, latency, at),
                    Ok(None) => Sent::Past,
                    Err(_) => {
                        log(core, host, RECHECK_FAILED);
                        Sent::Ended(Ran::Stale)
                    }
                },
                Ok(Some(Gate::No)) => {
                    settings_changed(core, s, host);
                    Sent::Ended(Ran::Held)
                }
                Ok(None) => Sent::Ended(Ran::Stale),
                Err(_) => {
                    log(core, host, RECHECK_FAILED);
                    Sent::Ended(Ran::Stale)
                }
            })
        };
        let (mut reply, mut latency, mut at1) = match send(&input, &|| revalidate(&shown, list), &mut None)? {
            Sent::Got(r, l, at) => (r, l, at),
            Sent::Past => return Ok(Ran::Held),
            Sent::Ended(ran) => return Ok(ran),
        };
        // an answer about a listed work: nothing of it is applied yet; the run calls once more, with that document and without the list (0051
        // spec 5.2, 5.3). `early` ends the run without that call's answer
        let (mut before, mut first, mut early) = (None, None, None);
        if let Some(a) = judge(&reply).ok().filter(|a| !a.skip && list.iter().any(|o| o.id == a.work)) {
            before = Some(LogRow::of(core, "other_work", Some(&input), &reply, latency).at(at1));
            let void = || Fin { void: true, ..Fin::new(vec![], Fails::Keep) };
            // a database error from here on leaves the paid call to the ledger
            let mut gone = None;
            let mut ask = || -> rusqlite::Result<()> {
                let live = {
                    let conn = core.conn();
                    let now = policy::clock(&conn, now())?.now;
                    handoff::live_works(&conn, &p.project_id, &p.stop_worktree, now, -1)?.iter().any(|h| h.id == a.work)
                };
                match document_input(core, p, Some(a.work), now())? {
                    // one that cannot be shown: the run failed, with its wait
                    None => early = Some(Fin::new(vec![LogRow::none("failed")], Fails::Bump)),
                    Some((text, named)) => {
                        (shown, list) = (named, &[]);
                        (head, asked) = (text, choice(core, &shown, list));
                        input = compose(&head, &asked, "");
                        // that the turns are on this work was read from the first document and the list: they must still hold too
                        let holds = || match revalidate(&first_shown, &others.lines)? {
                            Rev::Ok => revalidate(&shown, list),
                            rev => Ok(rev),
                        };
                        let ready = live && matches!(holds()?, Rev::Ok) && matches!(recheck(core, s, b, p, now())?, Gate::Go);
                        match if ready { send(&input, &holds, &mut before)? } else { Sent::Past } {
                            Sent::Got(r, l, at) => (reply, latency, at1) = (r, l, at),
                            Sent::Past => early = Some(void()),
                            Sent::Ended(ran) => gone = Some(ran),
                        }
                    }
                }
                Ok(())
            };
            if ask().is_err() {
                log(core, host, RECHECK_FAILED);
                early = Some(void());
            }
            if let Some(ran) = gone {
                return Ok(ran);
            }
            // as the model wrote it, and mended: the one that the next answer is held against
            let mended = settled(&first_shown, &others.lines, false, None, &a).answer;
            first = Some((a, mended));
        }
        let named = first.as_ref().map(|f| f.0.work);
        let eid = event_id(p.host, &p.session_id, &input);
        // what the model was shown: a path in it is not made up
        let paths = wt.as_deref().filter(|_| facts.whole()).map(|wt| PathCheck {
            root: PathBuf::from(wt),
            known: facts.known.clone(),
            seen: format!("{}\n{doc_text}\n{first_asked}\n{head}\n{asked}\n{facts_text}", turns.text).replace('\\', "/"),
        });
        let row = |outcome| LogRow::of(core, outcome, Some(&input), &reply, latency).at(at1);
        let failed = |m: &str| log(core, host, &format!("call to {b} failed ({m}); retried later"));
        let gate_now = || recheck(core, s, b, p, now());
        let mut fin = if let Some(fin) = early { fin } else { match judge(&reply) {
            Ok(x) if x.skip => {
                // a skip adds nothing
                let rules = rules_of(core, &x, &turns.sent, paths.as_ref());
                let held: Vec<String> = match shown.work {
                    Some(id) => handoff::get_work(&core.conn(), id, now())?.map_or_else(Vec::new, |d| d.section(Section::Agreed).map(|i| i.text.clone()).collect()),
                    None => Vec::new(),
                };
                let new = rules.add.iter().chain(&rules.failed).filter(|r| !held.iter().any(|t| holds_words(t, r))).count();
                note_rules(core, host, 0, new);
                consumed(vec![row("skip")])
            }
            Ok(x) => {
                let checked = |x: Answer| paths.as_ref().map_or(x.clone(), |c| c.check(x));
                // a goal without a letter or a digit, such as two quotation marks, names no work: as the model wrote it, it is blank (0044 spec 11)
                let wordless = |g: &str| !g.chars().any(char::is_alphanumeric);
                let mut m = More { rows: vec![row("written")], fin_row: 0, stop: None, limit: None, hint: None, void: false };
                // the checks before one more call. A source that is no longer as judged ends the call here: the reached reply is no result, one stale
                // row. One that fails after the provider was reached is no early exit either: the reply is a stale row and nothing more. A valid
                // refusal of the gate (Gate::No) stays what it was: no call
                let may_ask = |m: &mut More| {
                    let rev = revalidate(&shown, list).unwrap_or_else(|_| {
                        log(core, host, RECHECK_FAILED);
                        Rev::Source
                    });
                    m.void = matches!(rev, Rev::Source);
                    matches!(rev, Rev::Ok)
                        && match gate_now() {
                            Ok(g) => g == Gate::Go,
                            Err(_) => {
                                log(core, host, RECHECK_FAILED);
                                m.void = true;
                                false
                            }
                        }
                };
                // that call: its answer when it is usable and does not skip, with its row; else its row stands beside the one of the answer to apply
                let once_more = |m: &mut More, input: &str, beside: &'static str| -> Option<(Answer, LogRow)> {
                    // one for a group that expired meanwhile, or whose last gate could not be read, is not made: the reached first reply is recorded once
                    // and nothing of it is applied
                    let second = call(input, false);
                    if second.is_err() {
                        log(core, host, RECHECK_FAILED);
                    }
                    // one that the stop of the daemon prevented or ended is no more than a call that was not made
                    m.void |= !matches!(second, Ok(Some(_))) && !core.summarizer.stopping();
                    let Ok(Some((r2, l2, at2))) = second else { return None };
                    let row2 = |outcome| LogRow::of(core, outcome, Some(input), &r2, l2).at(at2);
                    match judge(&r2) {
                        Ok(a2) if !a2.skip => return Some((a2, row2("written"))),
                        Ok(_) | Err(Failure::Unusable(_) | Failure::InputFault | Failure::Cut(_)) => m.rows.push(row2(beside)),
                        Err(Failure::Setup(c)) => {
                            m.rows.push(row2("setup_error"));
                            m.stop = Some(c);
                        }
                        Err(Failure::Limit(r)) => {
                            m.rows.push(row2("limited"));
                            m.limit = Some((r, false));
                        }
                        Err(Failure::Reserve(r)) => {
                            m.rows.push(row2("limited"));
                            m.limit = Some((r, true));
                        }
                        Err(f) => {
                            failed(f.transient().map_or("", |t| t.0));
                            m.hint = m.hint.max(f.transient().and_then(|t| t.1));
                            m.rows.push(row2("failed"));
                        }
                    }
                    None
                };
                // after a second call every number but 0 means the document it showed (5.2)
                let of_shown = |a: Answer| Answer { work: named.filter(|_| a.work != 0).unwrap_or(a.work), ..a };
                // the checks of the answer, and one question more where only the model can say what it meant (0086 spec 8)
                let x = of_shown(x);
                let judged = settled(&shown, list, false, first.as_ref().map(|f| &f.1), &x);
                let (mut applied, mut mended, mut said) = (judged.answer, judged.mended, "not made");
                if !judged.ask.is_empty() && may_ask(&mut m) {
                    let again = compose(&head, &asked, &settle::note(&judged.ask));
                    let had = m.rows.len();
                    if let Some((a2, row2)) = once_more(&mut m, &again, "asked_again") {
                        let a2 = of_shown(a2);
                        let next = settled(&shown, list, false, Some(&x), &a2);
                        if next.ask.is_empty() && !list.iter().any(|o| o.id == a2.work) {
                            m.take(row2, "asked_again");
                            (applied, mended, said) = (next.answer, next.mended, "taken");
                            // items are the project's, whatever the work was
                            if applied.items.is_empty() {
                                applied.items = x.items.clone();
                            }
                        } else {
                            m.rows.push(LogRow { outcome: "asked_again", ..row2 });
                        }
                    }
                    if m.rows.len() > had && said != "taken" {
                        said = "kept the first";
                    }
                }
                if wordless(&applied.goal) {
                    applied.goal.clear();
                }
                // a number on no line of the question is no choice: 0 beside a goal other than the shown one, else the shown work (5.2)
                if named.is_none() && applied.work != 0 && Some(applied.work) != shown.work {
                    let another = !applied.goal.is_empty() && handoff::stored(&applied.goal, Some(&core.token)) != shown.goal;
                    applied.work = shown.work.filter(|_| !another).unwrap_or(0);
                }
                // whether a work begins, and what goes along, is read from the answer before a correction of its words (5.2, 5.4)
                let uncorrected = applied.clone();
                // the language rule (0014 spec 7): one corrective call when the existing before-call checks allow it; it is no malformed answer
                if m.goes_on()
                    && let Some(&script) = violating(core, &fit(&checked(applied.clone())).0).first()
                    && may_ask(&mut m)
                {
                    let again = compose(&head, &asked, &core.language.note(script));
                    if let Some((a2, row2)) = once_more(&mut m, &again, "language") {
                        // the correction is of the words: it names no other work than the answer it corrects, and gives no goal to one without
                        let goal = if applied.goal.is_empty() { String::new() } else { a2.goal.clone() };
                        m.take(row2, "language");
                        let next = settled(&shown, list, true, Some(&applied), &Answer { work: applied.work, goal, ..a2 });
                        (applied, mended) = (next.answer, next.mended);
                    }
                }
                if !(mended.is_empty() && judged.ask.is_empty()) {
                    let names = if mended.is_empty() { String::new() } else { format!(" ({})", mended.join(", ")) };
                    let asked = if judged.ask.is_empty() { String::new() } else { format!(", asked again for {}: {said}", judged.ask.iter().map(|r| r.name()).collect::<Vec<_>>().join(", ")) };
                    log(core, host, &format!("answer checked: {} mended{names}{asked}", mended.len()));
                }
                let More { mut rows, fin_row, stop, limit, hint: corr_hint, void } = m;
                if wordless(&applied.goal) {
                    applied.goal.clear();
                }
                let blank = applied.goal.is_empty();
                // after a second call every number but 0 means the document it showed (5.2)
                if let Some(id) = named.filter(|_| applied.work != 0) {
                    applied.work = id;
                }
                // what the first answer takes out of the turns' own entries is read before the path check (5.4)
                let first = (first.as_ref().map_or_else(|| uncorrected.clone(), |f| f.0.clone()), first_shown.ids.clone());
                let (mut answer, loss) = fit(&checked(applied));
                let bad = violating(core, &answer);
                let (n, lost) = if bad.is_empty() { (0, Vec::new()) } else { leave_out(core, &mut answer, &bad) };
                let left_out = bad.first().map(|&script| (script, n));
                // only beside a goal the model left blank, or the one the input showed: a goal the checks emptied keeps the document's (0039 spec 1.1)
                answer.goal_done &= blank || handoff::stored(&answer.goal, Some(&core.token)) == shown.goal;
                let mut rules = rules_of(core, &answer, &turns.sent, paths.as_ref());
                // turns without a work, and works to choose from: with more than one turn nothing tells which work a rule was typed for
                if first_shown.work.is_none() && !others.lines.is_empty() && c.rows.len() > 1 {
                    rules.failed.append(&mut rules.add);
                }
                let refs = refs_of(core, p, &answer, &listed[..k.standing], &turns.sent);
                // the check call (0041 spec 4.4): corrections get a short call of their own, unless this backend may make no further call
                let mut changes = Vec::new();
                if !void && stop.is_none() && limit.is_none() {
                    let ready = || matches!(revalidate(&shown, list), Ok(Rev::Ok)) && matches!(gate_now(), Ok(Gate::Go));
                    let check = |input: &str| {
                        core.summarizer.probe("attempt");
                        let at = now();
                        if turn::expired_known(core, &core.conn(), at, c.rows.iter().map(|r| r.closed_ms)).unwrap_or(true) {
                            return None;
                        }
                        // its failure, stop and limit are its own: nothing of them reaches the session or the backend's state
                        let (r, latency, _) = attempt(core, s, b, &*backend, host, (CHECK_INSTRUCTIONS, &check_schema()), input, s.max_output_tokens, &keys);
                        (!ended(&r)).then_some((r, latency, at))
                    };
                    match items::check_input(core, p, &answer, &known, &turns.users, now()).and_then(|found| match found {
                        Some(asked) => check_call(core, p, &eid, &asked, &ready, &check),
                        None => Ok(None),
                    }) {
                        Ok(Some((proposed, row, why))) => {
                            if row.outcome == "items_failed" {
                                let why = why.map_or(String::new(), |m| format!(" ({m})"));
                                log(core, host, &format!("the check call to {b} failed{why}; the summary is applied without it"));
                            }
                            changes = proposed;
                            rows.push(row);
                        }
                        Ok(None) => {}
                        Err(e) => log(core, host, &format!("cannot prepare the check call (database error: {e}); the summary is applied without it")),
                    }
                }
                let group: Vec<(i64, i64)> = c.rows.iter().map(|r| (r.turn, r.closed_ms)).collect();
                let items = items::prepare(core, p, &answer.items, &changes, &known, &listed, &group, &turns.sent, paths.as_ref(), now());
                // by the goal as the model wrote it: one that a correction or the checks emptied still begins another work
                let begins = answer.work == 0 && !uncorrected.goal.is_empty();
                let write = Write { answer, loss, event_id: eid.clone(), shown: shown.clone(), begins, since, left_out, lost, refs, rules, items, first };
                Fin { write: Some(write), fin_row, stop, limit, hint: corr_hint, void, ..consumed(rows) }
            }
            // a malformed answer, one that was cut twice among them: retried once on exactly the same turns, then skipped and counted. It is no
            // failure of the provider
            Err(Failure::InputFault | Failure::Unusable(_) | Failure::Cut(_)) => {
                if c.unit {
                    Fin { take: Take::Malformed, ..Fin::new(vec![row("skipped_malformed")], Fails::Reset) }
                } else {
                    Fin { take: Take::Malformed, ..Fin::new(vec![row("malformed")], Fails::Reset) }
                }
            }
            Err(Failure::Setup(c)) => Fin::stopped(c, vec![row("setup_error")]),
            Err(Failure::Limit(r)) => Fin::limited((r, false), vec![row("limited")]),
            Err(Failure::Reserve(r)) => Fin::limited((r, true), vec![row("limited")]),
            // a transient failure is retried on this backend unless it is held by then (U350), and never counts as malformed
            Err(f) => {
                let (m, hint) = f.transient().unwrap_or_default();
                failed(m);
                Fin { hint, ..Fin::new(vec![row("failed")], Fails::Bump) }
            }
        } };
        // the first call of two, in the ledger (5.3)
        if let Some(before) = before {
            fin.fin_row += usize::from(!fin.rows.is_empty());
            fin.rows.insert(0, before);
        }
        (fin.listed, fin.named) = (others.lines.iter().map(|o| o.author.clone()).collect(), named);
        fin.seen = seen.take();
        // the shown document is the snapshot of the whole input: every outcome (a skip, a malformed answer, a failure) is judged against it
        fin.shown = Some(shown.clone());
        fin.before = named.is_some().then(|| first_shown.clone());
        // the source can have changed while the call was out: a newly observable excluding or uncertain lineage record voids the result (one stale
        // row, nothing of it applied); a plain append is judged and the result applies. A judgment that cannot finish voids it too; the reached
        // call's accounting is recorded exactly once either way
        if !fin.void
            && !source_holds(core, c, now()).unwrap_or_else(|_| {
                log(core, host, RECHECK_FAILED);
                false
            })
        {
            fin.void = true;
        }
        let mut next = (fin.stop.is_some() || fin.limit.is_some()) && fin.write.is_none();
        // the provider's deadline, which an unstored wait or pause would lose; not the end of a hold, which is read again: that wait stops every backend
        let given = fin.hint.max(fin.limit.and_then(|l| l.0));
        // a hold read with the calls begins with their outcome, whatever that is, and sends these turns nowhere; a limit that was reached stands for itself
        fin.limit = fin.limit.or(quota.get().map(|end| (end, true)));
        let mut end = Ran::Done;
        let mut failed = matches!(fin.fails, Fails::Bump);
        core.summarizer.probe("judged");
        let (rows, seen_all, hint_all, stop, limit) = (fin.rows.clone(), fin.seen.clone(), fin.hint, fin.stop, fin.limit);
        let void = fin.void;
        let reached = rows.iter().any(|r| r.latency_ms.is_some());
        let r = match finish(core, s, b, c, fin, now()) {
            // a call that reached the backend still backs off, so a repeating database error cannot resend paid calls; when that record
            // cannot be stored either, the wait is kept in memory. A row of no call is not one more failure
            Err(e) if reached => {
                log(core, host, &format!("cannot store the run's result (database error: {e}); retried later"));
                (next, failed) = (false, false);
                let rows = rows.into_iter().filter(LogRow::is_call).map(|r| LogRow { outcome: "failed", ..r }).collect();
                let r = finish(core, s, b, c, Fin { seen: seen_all, hint: hint_all, stop, limit, ..Fin::new(rows, Fails::Bump) }, now());
                if r.is_err() {
                    core.summarizer.note_unstored(now(), given);
                }
                r
            }
            // a setup error found before the call: the stop of its backend is not to be lost, and nothing is charged
            Err(e) if stop.is_some() => {
                log(core, host, &format!("cannot store a setup error (database error: {e}); it is stored once more"));
                (next, end) = (false, Ran::Held);
                finish(core, s, b, c, Fin { stop, void, ..Fin::new(rows, Fails::Keep) }, now())
            }
            r => r,
        };
        if reached && r.is_ok() {
            core.summarizer.note_stored();
        }
        // no other backend is asked at once about a group whose result did not hold
        if !r? {
            return if called.get() { Ok(Ran::Stale) } else { before_call(core, c, now()) };
        }
        // a failure that leaves its backend held goes on like a limit, when another one can take it (U350)
        if failed && !next {
            let conn = core.conn();
            next = states::holds(&conn, b, s.quota_hold_percent, now())?.passed_over() && matches!(states::route(&conn, s.list(), s.quota_hold_percent, now())?, Route::To(_));
        }
        if !next {
            return Ok(end);
        }
    }
    let route = states::route(&core.conn(), list, s.quota_hold_percent, now())?;
    let Route::Wait(b, until) = route else { return Ok(Ran::Held) };
    // the switch of the session's lineage may land between the route and its record: the record judges it again
    core.summarizer.probe("defer");
    let deferred = finish(core, s, b, c, Fin { defer: Some((until, "circuit")), ..Fin::new(vec![], Fails::Keep) }, now())?;
    Ok(if deferred { Ran::Held } else if called.get() { Ran::Stale } else { Ran::Changed })
}

/// Proposed changes, each with its new words, the ledger row of the call that gave them and the text of its transient failure.
type Checked = (Vec<(Proposal, String)>, LogRow, Option<String>);
/// A check call's reply, latency and time.
type CheckReply = (Reply, Option<i64>, i64);

/// The check call (0041 spec 4.4): none for a replay, or when the checks before a call or the snapshot no longer hold (`ready`, `call`). A
/// failed or unusable one proposes nothing.
fn check_call(
    core: &Core,
    p: &Pending,
    event_id: &str,
    asked: &items::Check,
    ready: &dyn Fn() -> bool,
    call: &dyn Fn(&str) -> Option<CheckReply>,
) -> rusqlite::Result<Option<Checked>> {
    core.summarizer.probe("check");
    let replay: bool = core.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM handoff_event WHERE worktree_id = ?1 AND key = ?2)",
        params![p.stop_worktree, policy::event_key(event_id)],
        |r| r.get(0),
    )?;
    if replay || !ready() {
        return Ok(None);
    }
    let Some((reply, latency, at)) = call(&asked.input) else { return Ok(None) };
    let changes = reply.result.as_ref().ok().and_then(|a| items::parse_changes(&a.text));
    let outcome = if changes.is_some() { "items" } else { "items_failed" };
    let row = LogRow { prompt_sha: Some(prompt_sha(CHECK_INSTRUCTIONS, &check_schema())), ..LogRow::of(core, outcome, Some(&asked.input), &reply, latency).at(at) };
    let why = reply.result.as_ref().err().and_then(Failure::transient).map(|t| t.0.to_string());
    Ok(Some((items::changed(asked, &changes.unwrap_or_default()), row, why)))
}

// ---- the outcome ----

/// What a run changes, applied in one transaction.
pub(super) struct Fin {
    pub(super) take: Take,
    pub(super) fails: Fails,
    pub(super) rows: Vec<LogRow>,
    pub(super) write: Option<Write>,
    pub(super) metrics: Vec<MetricRow>,
    pub(super) stop: Option<&'static str>,
    /// The end that a usage limit, or the hold at the share of codex's quota (true), named.
    pub(super) limit: Option<(Option<i64>, bool)>,
    pub(super) fin_row: usize,
    pub(super) seen: Vec<Seen>,
    pub(super) hint: Option<i64>,
    pub(super) defer: Option<(i64, &'static str)>,
    /// The result is of a call whose source was no longer as judged: applied like a lost snapshot, nothing but the ledger and the backend's state.
    pub(super) void: bool,
    /// The document the input showed (0028 spec 3): the outcome is stale when it no longer holds, whatever the outcome is.
    pub(super) shown: Option<Shown>,
    /// The document of the first input when a second call showed another: the outcome is stale when it no longer holds either.
    before: Option<Shown>,
    /// The authors of the texts in the input's list and the listed work a second call showed (0051 spec 5.7): the outcome is stale when one of
    /// them is no longer normal, or that work no longer live.
    listed: Vec<(String, String)>,
    named: Option<i64>,
}

impl Fin {
    pub(super) fn new(rows: Vec<LogRow>, fails: Fails) -> Fin {
        Fin { take: Take::Keep, fails, rows, write: None, metrics: vec![], stop: None, limit: None, fin_row: 0, seen: vec![], hint: None, defer: None, void: false, shown: None, before: None, listed: vec![], named: None }
    }
    fn stopped(cause: &'static str, rows: Vec<LogRow>) -> Fin {
        Fin { stop: Some(cause), ..Fin::new(rows, Fails::Keep) }
    }
    fn limited(limit: (Option<i64>, bool), rows: Vec<LogRow>) -> Fin {
        Fin { limit: Some(limit), ..Fin::new(rows, Fails::Keep) }
    }
}

/// Deletes exactly the snapshot's (row, version) pairs and keeps each identity as a mark until the retention of its turn ends, and when each
/// was on its work (`put`: as [`turn::leave`] has it).
fn consume(core: &Core, tx: &Connection, c: &Call, put: Option<(i64, i64)>) -> rusqlite::Result<()> {
    let (h, sid) = (c.p.host.as_str(), c.p.session_id.as_str());
    let keep = i64::try_from(core.settings.retention_checkpoint.as_millis()).unwrap_or(i64::MAX / 4);
    for r in &c.rows {
        turn::leave(tx, h, sid, r.turn, put)?;
        tx.execute(
            "INSERT OR REPLACE INTO turn_mark(host, session_id, rid, expires_ms) SELECT host, session_id, rid, closed_ms + ?5 FROM turn
              WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4 AND rid IS NOT NULL",
            params![h, sid, r.turn, r.version, keep],
        )?;
        tx.execute("DELETE FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4", params![h, sid, r.turn, r.version])?;
    }
    Ok(())
}

/// Applies the outcome of a call to backend `b` in one transaction: the edit, the rows' fate, `fails` and `retry_ms`, `handoff`, the
/// backend's stop or pause, the vendor episode and the `summary_log` rows. A snapshot that is no longer as it was, or a session that moved on,
/// changes nothing of the session and the rows: only the call's ledger and the backend's own state are recorded, its rows marked `stale`. True when the outcome was applied.
pub(super) fn finish(core: &Core, s: &SummarizerSettings, b: &str, c: &Call, f: Fin, w: i64) -> rusqlite::Result<bool> {
    let p = &c.p;
    let (h, sid) = (p.host.as_str(), p.session_id.as_str());
    core.summarizer.probe("apply");
    let held = exclusion::gate(core, p.host, sid, w)?;
    let others = match &f.write {
        Some(wr) if !held && !f.void => look_beside(core, c, wr, w)?,
        _ => turn::Others::default(),
    };
    core.summarizer.probe("looked");
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    type Cur = (Option<String>, i64, String, bool, String);
    let cur: Option<Cur> = tx
        .query_row("SELECT transcript_path, fails, project_id, legacy, worktree_id FROM session WHERE host=?1 AND session_id=?2", params![h, sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .optional()?;
    let mut rows = f.rows;
    let off = held || exclusion::is_off(&tx, &core.summarizer.home, h, sid, w)?;
    let rebased = bind_of(&tx, h, sid)? != p.bind;
    let cur = cur.filter(|(path_now, _, project_now, legacy, worktree_now)| {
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
                })
                && f.shown.as_ref().or(f.write.as_ref().map(|wr| &wr.shown)).map_or(Ok(true), |sh| document_holds(core, &tx, p, sh, w))?
                && f.before.as_ref().map_or(Ok(true), |sh| document_holds(core, &tx, p, sh, w))?
                && authors_normal(core, &tx, &f.listed, w)?
                // a work that the turns did not have must be live
                && f.named.map_or(Ok(true), |id| -> rusqlite::Result<bool> {
                    let now = policy::clock(&tx, w)?.now;
                    Ok(handoff::live_works(&tx, &p.project_id, &p.stop_worktree, now, -1)?.iter().any(|h| h.id == id) || turns_work(&tx, c)? == Some(id))
                })?
                // the input showed no document: nothing begins beside a work that began since it was built
                && f.write.as_ref().map_or(Ok(false), |wr| begins_beside(core, &tx, p, wr, w)).map(|beside| !beside)?
                // the read of the document's authors can adopt this session's own marker: judged once more after it
                && !exclusion::is_off(&tx, &core.summarizer.home, h, sid, w)?
                // and after it too: an adopted exclusion that deletes items moves it, as a forget does (0041 spec 6). The order is defensive: the
                // adopted session authored the document the input showed, so `document_holds` drops that run already.
                && forget_gen(&tx, &p.project_id)? == c.forget_gen =>
        {
            Some(x)
        }
        _ => None,
    };
    if cur.is_none() {
        // not applied: the call still counts (its latency and tokens stay), but no row claims an effect it did not have. Every attempt that
        // reached a backend is one `stale` row, a failure or a stop included
        // A row of no call tells of an outcome that did not come
        rows.retain(LogRow::is_call);
        for r in &mut rows {
            r.outcome = "stale";
        }
    }
    if let Some(fails) = cur.as_ref().map(|c| c.1) {
        // a refusal of the edit path (a conflicting event key or a limit the fitting should have kept: no real run reaches it): the rows are
        // kept and the call backs off like a failed one
        let edited = match &f.write {
            Some(wr) => Some((wr, apply_edit(core, &tx, c, wr, &others, w)?)),
            None => None,
        };
        let refused = matches!(edited, Some((_, Edited::Refused)));
        if refused {
            rows[f.fin_row].outcome = "rejected";
        }
        // the items apply only with an edit that applied or changed nothing (0041 spec 5)
        if let Some((wr, Edited::Applied { .. })) = edited
            && let Some(all) = &wr.items
        {
            rows[f.fin_row].items = Some(items::apply(core, &tx, p, all, &wr.event_id, w)?).filter(|n| *n != [0; 4]);
        }
        let take = if refused { Take::Keep } else { f.take.clone() };
        // a unit that a move of work ended while its call was out consumes nothing (0091)
        let second = matches!(take, Take::Malformed) && c.unit && unit_stands(&tx, h, sid, &c.rows)?;
        if matches!(take, Take::Malformed) && c.unit && !second {
            rows[f.fin_row].outcome = "malformed";
        }
        let progress = matches!(take, Take::Consume) || second;
        match if refused { Fails::Bump } else { f.fails } {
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
            // a row that got another work while the call was out parts the snapshot: no unit (0091)
            Take::Malformed if works_hold(&tx, h, sid, &c.rows)? => {
                // the snapshot becomes a retry unit: its next call is exactly these rows
                let unit = policy::next_seq(&tx)?;
                for r in &c.rows {
                    tx.execute("UPDATE turn SET malformed=1, retry_unit=?5 WHERE host=?1 AND session_id=?2 AND turn=?3 AND version=?4", params![h, sid, r.turn, r.version, unit])?;
                }
            }
            Take::Malformed => {}
            Take::Keep => {}
        }
        if progress {
            let put = match edited {
                Some((_, Edited::Applied { put })) => put,
                _ => None,
            };
            consume(core, &tx, c, put)?;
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
        // what this said to be done, and what these turns alone held up
        handoff::end_done(core, &tx, &others, policy::clock(&tx, w)?.now)?;
        if let Some((until, reason)) = f.defer {
            tx.execute(
                "UPDATE session SET retry_ms=?3, retry_reason=?4 WHERE host=?1 AND session_id=?2 AND (retry_ms IS NULL OR retry_ms < ?3)",
                params![h, sid, until, reason],
            )?;
        }
        if progress {
            // the session's pending work and its handoff end with its last closed row, whatever Stop came meanwhile (the capture of a Stop that closes
            // a turn marks the session itself); while a row is left, a later group of the same wait is still due by the handoff
            tx.execute(
                "UPDATE session SET pending_ms=NULL, handoff=0
                  WHERE host=?1 AND session_id=?2 AND NOT EXISTS (SELECT 1 FROM turn WHERE host=?1 AND session_id=?2 AND closed_ms IS NOT NULL)",
                params![h, sid],
            )?;
        }
    }
    if let Some(cause) = f.stop {
        set_stop(core, &tx, h, b, cause, w)?;
    }
    match f.limit {
        Some((reset, reserve)) => {
            set_pause(core, &tx, h, b, reset, reserve, s, w)?;
        }
        None if rows.iter().any(|r| r.latency_ms.is_some()) => end_pause(&tx, b)?,
        None => {}
    }
    // any reached call starts the vendor's episode; only the final outcome, when it is one of a reached call, ends it
    let reached = |r: &&LogRow| r.latency_ms.is_some();
    if rows.iter().any(|r| reached(&r)) {
        vendor_reached(&tx, s, b, rows.get(f.fin_row).filter(reached).map_or("", |r| r.outcome), w)?;
    }
    breaker_apply(&tx, b, &f.seen, w)?;
    items_apply(core, &tx, h, b, &f.seen, w)?;
    ledger(&tx, s, b, c, &rows, w)?;
    tx.commit()?;
    Ok(cur.is_some())
}

/// The vendor episode after a reached call to `b` with this outcome.
fn vendor_reached(tx: &Connection, s: &SummarizerSettings, b: &str, outcome: &str, w: i64) -> rusqlite::Result<()> {
    let Some(head) = s.list().first() else { return Ok(()) };
    if vendor(b) != vendor(head) {
        if db::meta_get(tx, "summary_vendor_open")?.is_none() {
            meta_put(tx, "summary_vendor_since", &w.to_string())?;
            meta_put(tx, "summary_vendor_backend", b)?;
            meta_put(tx, "summary_vendor_open", "1")?;
        }
    } else if matches!(outcome, "written" | "skip" | "rejected") {
        tx.execute("DELETE FROM meta WHERE k='summary_vendor_open'", [])?;
    }
    Ok(())
}

fn ledger(tx: &Connection, s: &SummarizerSettings, b: &str, c: &Call, rows: &[LogRow], w: i64) -> rusqlite::Result<()> {
    for r in rows {
        tx.execute(
            "INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms, prompt_sha,
                                     items_stored, items_corrected, items_unchanged, items_refused, reasoning_tokens, cached_tokens, written_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![r.at_ms.unwrap_or(w), c.p.host.as_str(), c.p.session_id, b, s.model(b), r.outcome, r.in_chars, r.usage.input, r.usage.output, r.latency_ms, r.prompt_sha,
                    r.items.map(|i| i[0]), r.items.map(|i| i[1]), r.items.map(|i| i[2]), r.items.map(|i| i[3]), r.usage.reasoning, r.usage.cached, r.usage.written],
        )?;
    }
    Ok(())
}

/// The rows of calls that were paid while their run goes on: nothing of the snapshot changes, and a stop of the daemon loses none of them.
fn store_paid(core: &Core, s: &SummarizerSettings, b: &str, c: &Call, rows: &[LogRow], w: i64) -> rusqlite::Result<()> {
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if rows.iter().any(|r| r.latency_ms.is_some()) {
        vendor_reached(&tx, s, b, "cut", w)?;
    }
    // a cut answer is a reply: it ends the backend's failures in a row, also when the run ends here
    breaker_reset(&tx, b)?;
    ledger(&tx, s, b, c, rows, w)?;
    tx.commit()
}

/// The stop of backend `b` in a transaction of its own.
fn stop_now(core: &Core, host: &str, b: &str, cause: &str, w: i64) -> rusqlite::Result<()> {
    let mut conn = core.conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    set_stop(core, &tx, host, b, cause, w)?;
    tx.commit()
}

/// A run that ends before a call because the settings are no longer those it began with is told in the log, and the next check comes at once.
fn settings_changed(core: &Core, s: &SummarizerSettings, host: &str) {
    if !core.summarizer.stopping() && core.summarizer.settings() != *s {
        log(core, host, "the settings changed during the run; it ends before its next call");
        core.summarizer.wake();
    }
}

// ---- the document ----

/// One line of an input's list of other works: the work, the text that stands for it as stored, and that text's author.
struct Other {
    id: i64,
    text: String,
    author: (String, String),
}

/// The list of an input, with the items whose entries the files have drifted from: what its texts are judged by again.
struct Others {
    lines: Vec<Other>,
    drifted: HashSet<i64>,
}

/// The other works an input lists (0051 spec 5.1): the newest live ones without the shown one.
fn listed_works(core: &Core, p: &Pending, shown: Option<i64>, w: i64) -> rusqlite::Result<Others> {
    let cited = {
        let conn = core.conn();
        policy::cited(&conn, &handoff::work_sources(&conn, &p.stop_worktree)?)?
    };
    let drifted = if cited.is_empty() {
        HashSet::new()
    } else {
        let root = scope::worktree_path(&core.conn(), &p.stop_worktree)?;
        anchor::drifted(root.as_deref().map(Path::new), &cited)
    };
    let (_, found) = handoff::headlines(&core.conn(), &core.summarizer.home, (&p.project_id, &p.stop_worktree), shown, Some(&drifted), OTHER_WORKS, w)?;
    Ok(Others { lines: found.into_iter().map(|(h, (text, author, _))| Other { id: h.id, text, author }).collect(), drifted })
}

/// Whether each text of the list is still stored as shown and its author's state is normal (0051 spec 5.7).
fn list_holds(core: &Core, conn: &Connection, drifted: &HashSet<i64>, list: &[Other], w: i64) -> rusqlite::Result<bool> {
    for o in list {
        let now = handoff::headline(conn, &core.summarizer.home, o.id, Some(drifted), w)?;
        if now.is_none_or(|(text, author, _)| text != o.text || author != o.author) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn authors_normal(core: &Core, conn: &Connection, authors: &[(String, String)], w: i64) -> rusqlite::Result<bool> {
    for (host, session) in authors.iter().filter(|a| !a.1.is_empty()) {
        if exclusion::state(conn, &core.summarizer.home, host, session, w)? != exclusion::State::Normal {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The choice `work` answers, at an input's end: a question, then one line for the shown work, one for each listed work (0051 spec 5.1)
/// and 0. Empty when there is no work to choose.
fn choice(core: &Core, shown: &Shown, list: &[Other]) -> String {
    let own = shown.work.map(|id| (id, shown.line.as_str()));
    let works = own.into_iter().chain(list.iter().map(|o| (o.id, o.text.as_str())));
    let lines: String = works.map(|(id, text)| format!("- {id}: {}\n", clean(core, &sanitize::one_line(text)))).collect();
    if lines.is_empty() {
        return lines;
    }
    format!("work: which work are the turns on at their end?\n{lines}- 0: another task, not listed, that the turns moved on to")
}

/// The work the group's turns have now (0051 spec 5.4): one bound during the run has given them one.
fn turns_work(conn: &Connection, c: &Call) -> rusqlite::Result<Option<i64>> {
    let p = &c.p;
    Ok(conn
        .query_row(
            "SELECT (SELECT h.id FROM handoff h WHERE h.id = t.work_id AND h.worktree_id = ?4) FROM turn t WHERE host=?1 AND session_id=?2 AND turn=?3",
            params![p.host.as_str(), p.session_id, c.rows.first().map(|r| r.turn), p.stop_worktree],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

/// The part of an input that shows the handoff document of `work` (0028 spec 3, 0051 spec 5.1): its id, goal, each section's free room and
/// every item as `- [id] (basis) text`, or "(empty)" for an empty or expired document, with the state the run keeps. Without a work: "(empty)".
/// None: an author's state cannot be established, the document is withheld and the run waits.
fn document_input(core: &Core, p: &Pending, work: Option<i64>, w: i64) -> rusqlite::Result<Option<(String, Shown)>> {
    let Some(work) = work else { return Ok(Some(("Handoff document:\n(empty)".into(), Shown::default()))) };
    let conn = core.conn();
    let doc = match handoff::read_work(&conn, &core.summarizer.home, work, w)? {
        handoff::Read::Withheld => return Ok(None),
        handoff::Read::Doc(d) => d,
    };
    let now = policy::clock(&conn, w)?.now;
    let state = head_of(&conn, p, work)?.map(|h| (h.base_rev, h.revision, h.expires_ms <= now));
    let mut out = vec![format!("Handoff document of work {work}:")];
    let shown = |goal, ids, line, doc| Shown { work: Some(work), state, goal, ids, line, doc };
    let Some(doc) = doc.filter(|d| !d.is_empty()) else {
        out.push("(empty)".into());
        return Ok(Some((out.join("\n"), shown(String::new(), vec![], "(empty)".into(), None))));
    };
    out.push(format!("Goal: {}", if doc.goal.is_empty() { "(none)".into() } else { clean(core, &doc.goal) }));
    for s in Section::ALL {
        let items: Vec<&handoff::Item> = doc.section(s).collect();
        let (max_items, max_chars) = s.limit();
        let used: usize = items.iter().map(|i| i.text.chars().count()).sum();
        out.push(format!("{} (room: {} items, {} characters):", s.name(), max_items.saturating_sub(items.len()), max_chars.saturating_sub(used)));
        out.extend(items.iter().map(|i| format!("- [{}]{} {}", i.id, i.basis.as_ref().map_or_else(String::new, |b| format!(" ({b})")), clean(core, &i.text))));
    }
    let ids = doc.items.iter().map(|i| i.id).collect();
    let line = doc.line().map(|(text, _)| text).unwrap_or_default();
    let seen = settle::Doc { work, goal: doc.goal.clone(), entries: doc.items.iter().map(|i| (i.id, i.section, i.text.clone())).collect() };
    Ok(Some((out.join("\n"), shown(doc.goal, ids, line, Some(seen)))))
}

/// The head of a work of the session's project, expired or not.
fn head_of(conn: &Connection, p: &Pending, work: i64) -> rusqlite::Result<Option<handoff::Work>> {
    Ok(handoff::head(conn, work)?.filter(|h| h.project == p.project_id))
}

/// Whether the document is still the one the input showed, read inside the outcome transaction (0028 spec 3): the authors' states can be
/// established, and the document was not deleted, expired or given a new `base_rev` since, and no edit since removed an item or changed the
/// goal (`handoff_rev` flags); edits that only added items leave it valid. An input without a document has none to hold.
fn document_holds(core: &Core, tx: &Connection, p: &Pending, shown: &Shown, w: i64) -> rusqlite::Result<bool> {
    let Some(work) = shown.work else { return Ok(true) };
    if matches!(handoff::read_work(tx, &core.summarizer.home, work, w)?, handoff::Read::Withheld) {
        return Ok(false);
    }
    let now = policy::clock(tx, w)?.now;
    let head = head_of(tx, p, work)?;
    match (shown.state, head.map(|h| (h.base_rev, h.revision, h.expires_ms))) {
        (None, None) => Ok(true),
        (Some((base, rev, expired)), Some((b, r, exp))) => {
            if b != base || (exp <= now) != expired {
                return Ok(false);
            }
            if r == rev {
                return Ok(true);
            }
            // the edits since must be readable (a revision's row can be gone) and only additions
            let (known, flagged): (bool, bool) = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM handoff_rev WHERE work_id=?1 AND revision=?3),
                        EXISTS(SELECT 1 FROM handoff_rev WHERE work_id=?1 AND revision>?2 AND (removed=1 OR goal_changed=1 OR cleared=1))",
                params![work, rev, r],
                |x| Ok((x.get(0)?, x.get(1)?)),
            )?;
            Ok(known && !flagged)
        }
        _ => Ok(false),
    }
}

/// What the edit path did with a summary's edit.
#[derive(Clone, Copy)]
enum Edited {
    /// `put`: the work it went into, when the turns were not on it before, and the time.
    Applied { put: Option<(i64, i64)> },
    /// The same event: nothing applies again.
    Replayed,
    Refused,
}

/// The work a summary's edit goes into (0051 spec 5.2): the shown one, or, when another work begins or none was shown, a live one with the
/// same stored goal, else a new one.
fn target_of(core: &Core, tx: &Connection, p: &Pending, wr: &Write, now: i64) -> rusqlite::Result<Target> {
    if let Some(id) = wr.shown.work.filter(|_| !wr.begins) {
        return Ok(Target::Work(id));
    }
    let goal = handoff::stored(&wr.answer.goal, Some(&core.token));
    let namesake = handoff::live_works(tx, &p.project_id, &p.stop_worktree, now, -1)?.into_iter().find(|h| !goal.is_empty() && h.live_goal(now) == goal);
    Ok(namesake.map_or(Target::New, |h| Target::Work(h.id)))
}

/// Whether the edit of a run that showed no document would begin a work beside one that began since its input was built (0051 spec 5.7).
fn begins_beside(core: &Core, tx: &Connection, p: &Pending, wr: &Write, w: i64) -> rusqlite::Result<bool> {
    let writes = !wr.answer.goal.trim().is_empty() || !wr.rules.add.is_empty() || Section::ALL.iter().any(|s| !wr.answer.add.of(*s).is_empty());
    if wr.shown.work.is_some() || !writes {
        return Ok(false);
    }
    let now = policy::clock(tx, w)?.now;
    Ok(target_of(core, tx, p, wr, now)? == Target::New && handoff::live_works(tx, &p.project_id, &p.stop_worktree, now, -1)?.iter().any(|h| h.base_rev > wr.since))
}

/// The group's stretch on `work`. `had`: the work the turns are on now, since the first of them came to it; on another one only this outcome puts them,
/// and the whole group is compared.
fn stretch(conn: &Connection, c: &Call, had: Option<i64>, work: i64) -> rusqlite::Result<turn::Stretch> {
    let (stood, until) = (had == Some(work), c.at().0);
    // read again: a binding during the run can have given the turns their work
    let since: Option<i64> = conn
        .query_row(
            "SELECT coalesce(CASE WHEN ?4 THEN min(work_ms, closed_ms) END, captured_ms) FROM turn WHERE host=?1 AND session_id=?2 AND turn=?3",
            params![c.p.host.as_str(), c.p.session_id, c.rows.first().map(|r| r.turn), stood],
            |r| r.get(0),
        )
        .optional()?;
    Ok(turn::Stretch { work, since: since.unwrap_or(until), until, stood })
}

/// The look at the other sessions beside the group, before the outcome transaction, on the works whose [`Rights`] the edit will ask about them: the
/// one it goes into, for an end also at those who came to it later, and the one the session leaves. A rule needs none, as it takes free room only. The works are those of this moment; when the transaction finds another one, a session that was not looked at here counts as there.
fn look_beside(core: &Core, c: &Call, wr: &Write, w: i64) -> rusqlite::Result<turn::Others> {
    let (p, a) = (&c.p, &wr.answer);
    let removes = !a.remove.is_empty() || !wr.first.0.remove.is_empty();
    let conn = core.conn();
    let onto = match target_of(core, &conn, p, wr, policy::clock(&conn, w)?.now)? {
        Target::Work(id) => Some(id),
        _ => None,
    };
    let had = turns_work(&conn, c)?;
    // the one the session leaves, which a hook during the run can have given its turns
    let left = [p.stop_work, had.filter(|had| Some(*had) != p.stop_work)].into_iter().flatten().filter(|old| onto != Some(*old)).collect::<Vec<_>>();
    if left.is_empty() && !(removes || a.goal_done || !a.goal.trim().is_empty() || Section::ALL.iter().any(|s| !a.add.of(*s).is_empty())) {
        return Ok(turn::Others::default());
    }
    let on = onto.into_iter().chain(left).map(|work| stretch(&conn, c, had, work)).collect::<rusqlite::Result<Vec<_>>>()?;
    let me = (p.host.as_str(), p.session_id.as_str());
    let mut asked = turn::asked(core, &conn, me, &on)?;
    // whether the goal alone may end, and the work at once, is a matter of every open turn there
    if let Some(work) = onto.filter(|_| a.goal_done) {
        asked = asked.and_open_on(&conn, me, work)?;
    }
    drop(conn);
    Ok(asked.look(core, w))
}

/// What a summary may do to one work (0057 spec 3), judged once in its outcome transaction, before anything is written.
struct Rights<'a> {
    me: (&'a str, &'a str),
    /// Another session was on the work before this one and beside the group's turns.
    guest: bool,
    /// The entries with a later position than the group's.
    later: HashSet<i64>,
    /// Its goal may be set and ended, and the work too.
    goal: bool,
    /// No later summary was applied.
    newest: bool,
}

impl<'a> Rights<'a> {
    /// `had`: as [`stretch`] has it. Without a `work` there is nothing to spare.
    fn of(tx: &Connection, c: &'a Call, had: Option<i64>, work: Option<i64>, others: &turn::Others) -> rusqlite::Result<Rights<'a>> {
        let me = (c.p.host.as_str(), c.p.session_id.as_str());
        let Some(id) = work else { return Ok(Rights { me, guest: false, later: HashSet::new(), goal: true, newest: true }) };
        let at = c.at();
        let guest = turn::beside(tx, me, stretch(tx, c, had, id)?, others)?;
        let later = tx
            .prepare_cached("SELECT id FROM handoff_item WHERE work_id=?1 AND (coalesce(pos_ms, written_ms), coalesce(pos, id)) > (?2, ?3)")?
            .query_map(params![id, at.0, at.1], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        // a work can be gone by now: that is told where the edit goes into it
        let found: Option<(bool, bool)> = tx
            .query_row(
                "SELECT coalesce((coalesce(goal_pos_ms, goal_ms), coalesce(goal_pos, revision)) <= (?2, ?3), 1), coalesce((applied_ms, applied) <= (?2, ?3), 1) FROM handoff WHERE id=?1",
                params![id, at.0, at.1],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (goal, newest) = found.unwrap_or((true, true));
        Ok(Rights { me, guest, later, goal: goal && !guest, newest })
    }

    fn removes(&self, i: &handoff::Item) -> bool {
        !self.later.contains(&i.id) && (!self.guest || self.wrote(i))
    }

    fn wrote(&self, i: &handoff::Item) -> bool {
        (i.by.host.as_str(), i.by.session.as_deref()) == (self.me.0, Some(self.me.1))
    }
}

/// Applies a summary's edit inside the outcome transaction (0051 spec 5). It goes into the shown work, or, with `work` 0 and a goal or
/// without a shown work, into a new one (a live one with the same stored goal instead). `remove` and `goal_done` act on the shown work only
/// (on one the edit does not go into, `goal_done` says nothing and `remove` takes `changed` and `tried` alone, nothing from one the turns did
/// not have), on the ids the input showed (any other is ignored and counted
/// `fit:unknown_id`), and no edit does more than its [`Rights`] (what they hold back: `fit:fresh`); an added item equal to one of its section is
/// not added (`fit:duplicate`). A section over its count or characters after the edit drops its oldest, `agreed` first those that a live item
/// holds (`fit:dropped`, and `fit:dropped:<section>`); into a work whose document was not shown, as a guest and beside a later entry, entries
/// take free room only. When the edit goes into another work than the turns have, the session, its turns and what this session's agent wrote into that work
/// during them go along, but for what the first answer removes of it.
/// Conflicts are verified and flagged as ever.
fn apply_edit(core: &Core, tx: &Connection, c: &Call, wr: &Write, others: &turn::Others, w: i64) -> rusqlite::Result<Edited> {
    let p = &c.p;
    let (h, sid) = (p.host.as_str(), p.session_id.as_str());
    let now = policy::clock(tx, w)?.now;
    let tok = Some(core.token.as_str());
    let a = &wr.answer;
    let at = c.at();
    let had = turns_work(tx, c)?;
    let into = target_of(core, tx, p, wr, now)?;
    // whether the call showed the document the edit goes into; `closed`: it goes into a work that stood before and was not shown (5.5)
    let shown = matches!(into, Target::Work(id) if Some(id) == wr.shown.work);
    let closed = !shown && into != Target::New;
    let doc_of = |work: Option<i64>| -> rusqlite::Result<Option<handoff::Document>> { Ok(work.map(|id| handoff::get_work(tx, id, now)).transpose()?.flatten()) };
    let onto = match into {
        Target::Work(id) => Some(id),
        _ => None,
    };
    let doc = doc_of(onto)?;
    let there = Rights::of(tx, c, had, onto, others)?;
    // Turn numbers, entry ids and revisions are of one sequence, so no time is compared: the revision that added an entry is the greatest
    // below its id, among all works of the worktree, so a moved entry keeps who added it
    let added_by_agent = |id: i64| -> rusqlite::Result<bool> {
        let by: Option<String> = tx
            .query_row(
                "SELECT r.actor FROM handoff_rev r JOIN handoff h ON h.id = r.work_id WHERE h.worktree_id=?1 AND r.revision<?2 ORDER BY r.revision DESC LIMIT 1",
                params![p.stop_worktree, id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(by.as_deref() == Some("agent"))
    };
    // what this session's agent wrote into the work of the turns during them, which no summary has covered, goes along to another work, and
    // a copy of one that the answer adds is dropped. Counted from the group's first turn after the work's content began: what a work held
    // when it began, also one begun inside the group, is its own. One that the first answer removes and does not add again in the same
    // words is done with or replaced: it leaves instead, unless it is later
    let old = p.stop_work.filter(|old| into != Target::Work(*old));
    let old_doc = doc_of(old)?;
    let left = Rights::of(tx, c, had, old, others)?;
    let from = old_doc.as_ref().and_then(|d| c.rows.iter().map(|r| r.turn).filter(|&t| t > d.base_rev).min());
    let (first, first_ids) = &wr.first;
    let mut moving: Vec<handoff::Item> = Vec::new();
    let mut taken: Vec<i64> = Vec::new();
    // what the rights held back: the removals and the goal, and the characters of the entries
    let mut spared = (0i64, 0i64);
    // a `changed` entry is taken out of the work the turns leave: what can end it
    let mut committed = false;
    for i in old_doc.into_iter().flat_map(|d| d.items) {
        if !(left.wrote(&i) && from.is_some_and(|from| i.id > from) && added_by_agent(i.id)?) {
            continue;
        }
        let removed = first_ids.contains(&i.id) && first.remove.contains(&i.id) && !first.add.of(i.section).iter().any(|t| handoff::stored(t, tok) == i.text);
        // not for a new text that is then not stored
        let unstored = wr.lost.contains(&i.section) || !first.add.of(i.section).is_empty() && a.add.of(i.section).is_empty();
        if removed && !unstored && left.removes(&i) {
            committed |= old == wr.shown.work && i.section == Section::Changed;
            taken.push(i.id);
        } else {
            if removed && !unstored {
                spared = (spared.0 + 1, spared.1 + i.text.chars().count() as i64);
            }
            moving.push(i)
        }
    }
    let named: Vec<(i64, Section, String)> = moving.iter().map(|i| (i.id, i.section, i.text.clone())).collect();
    // one the target already holds in the same words stays
    if let Some(d) = &doc {
        moving.retain(|m| !d.items.iter().any(|i| i.section == m.section && i.text == m.text));
    }
    // into a work that stood before, what moves takes only the room that the additions leave (5.5)
    let stood = into != Target::New;
    // the shown work's removals
    let mut remove: Vec<i64> = Vec::new();
    let mut unknown = 0i64;
    for id in &a.remove {
        if remove.contains(id) || named.iter().any(|m| m.0 == *id) {
            continue;
        }
        if wr.shown.ids.contains(id) { remove.push(*id) } else { unknown += 1 }
    }
    let other = if shown { None } else { doc_of(wr.shown.work)? };
    // a work that the turns leave keeps what is agreed and what is still to do; one that they did not have, which a second call showed,
    // keeps everything
    if !shown {
        let had_it = old == wr.shown.work;
        remove.retain(|id| had_it && other.iter().flat_map(|d| &d.items).any(|i| i.id == *id && matches!(i.section, Section::Changed | Section::Tried)));
    }
    let seen = if shown { &doc } else { &other };
    // an item removed and added again in the same words was meant to stay: it keeps its id, writer and age, and the added one is a duplicate
    if let Some(d) = seen.as_ref().filter(|_| shown) {
        remove.retain(|id| !d.items.iter().any(|i| i.id == *id && a.add.of(i.section).iter().any(|t| handoff::stored(t, tok) == i.text)));
    }
    // the sections with a removal that is not applied: none is from a section whose new text the language rule left out. A work left is the one
    // the turns had, or nothing is taken out of it
    let mut blocked: Vec<Section> = Vec::new();
    let rights = if shown { &there } else { &left };
    for i in seen.iter().flat_map(|d| &d.items) {
        let lost = wr.lost.contains(&i.section);
        if remove.contains(&i.id) && (lost || !rights.removes(i)) {
            remove.retain(|id| *id != i.id);
            if !lost {
                spared = (spared.0 + 1, spared.1 + i.text.chars().count() as i64);
            }
            if shown {
                blocked.push(i.section);
            }
        }
    }
    // the items and characters that left each section for space
    let mut dropped = [(0i64, 0i64); Section::ALL.len()];
    let mut duplicates = 0i64;
    // the entries that the answer says again in the same words: their position rises
    let mut again: Vec<i64> = Vec::new();
    let mut add: Vec<(Section, String)> = Vec::new();
    // "done" beside an added step contradicts itself: it ends nothing. A last uncommitted change beside it does not
    let says_done = a.goal_done && [Section::Open, Section::Next].iter().all(|s| a.add.of(*s).is_empty() && !wr.lost.contains(s));
    let done = says_done && there.goal;
    // the rules the program adds (U285): none beside an end, and none into another work than the turns were on, but into one that this answer begins
    // (0086 spec 8.3.2)
    let begun = wr.begins && into == Target::New;
    let rules_go = !done && (begun || had.is_none_or(|had| into == Target::Work(had)));
    // what left `agreed`: what the answer does take out, and what left the work since the group's first turn
    let mut left_agreed: Vec<String> = doc.iter().flat_map(|d| d.section(Section::Agreed)).filter(|i| remove.contains(&i.id)).map(|i| i.text.clone()).collect();
    if let Target::Work(id) = into {
        left_agreed.extend(handoff::removed_agreed(tx, id, c.rows.iter().map(|r| r.turn).min().unwrap_or(0))?);
    } else if let Some(id) = wr.shown.work.filter(|_| begun) {
        // what the answer takes out of the shown work, though it stays there, and what left it since
        left_agreed.extend(other.iter().flat_map(|d| d.section(Section::Agreed)).filter(|i| a.remove.contains(&i.id)).map(|i| i.text.clone()));
        left_agreed.extend(handoff::removed_agreed(tx, id, c.rows.iter().map(|r| r.turn).min().unwrap_or(0))?);
    }
    let (mut ruled, mut unruled) = (Vec::<String>::new(), 0usize);
    // the removals of the edit of the target: the shown work's when it is that one, and what leaves for space
    let mut leave: Vec<i64> = if shown { remove.clone() } else { Vec::new() };
    for (s, lost) in Section::ALL.into_iter().zip(&mut dropped) {
        let (max_items, max_chars) = s.limit();
        // the section as it will stand, oldest first: what is left of the document, what moves into a new work, then the new items. Each is its
        // id, the item it records, its stored text and the text to add
        let mut list: Vec<(Option<i64>, Option<i64>, String, String)> = doc
            .iter()
            .flat_map(|d| d.section(s))
            .filter(|i| !leave.contains(&i.id))
            .chain(moving.iter().filter(|m| m.section == s && !stood))
            .map(|i| (Some(i.id), i.by.source, i.text.clone(), i.text.clone()))
            .collect();
        for t in a.add.of(s) {
            let st = handoff::stored(t, tok);
            if st.trim().is_empty() {
                continue;
            }
            if let Some(m) = named.iter().find(|m| m.1 == s && m.2 == st) {
                again.push(doc.iter().flat_map(|d| d.section(s)).find(|i| i.text == st).map_or(m.0, |i| i.id));
                continue;
            }
            if let Some(x) = list.iter().find(|x| x.2 == st) {
                duplicates += 1;
                again.extend(x.0);
            } else {
                list.push((None, None, st, t.clone()));
            }
        }
        let mut items = list.len();
        let mut chars: usize = list.iter().map(|x| x.2.chars().count()).sum();
        let mut order: Vec<usize> = (0..list.len()).collect();
        if items > max_items || chars > max_chars {
            let later = |id: &i64| there.later.contains(id) || left.later.contains(id);
            if closed || there.guest || blocked.contains(&s) || list.iter().any(|x| x.0.as_ref().is_some_and(later)) {
                // only the free room is left: the added items take it in their own order, each if it still fits
                let (mut n, mut used) = list.iter().filter(|x| x.0.is_some()).fold((0, 0), |a, x| (a.0 + 1, a.1 + x.2.chars().count()));
                order.retain(|&i| {
                    let chars = list[i].2.chars().count();
                    let fits = list[i].0.is_some() || n < max_items && used + chars <= max_chars;
                    if fits && list[i].0.is_none() {
                        (n, used) = (n + 1, used + chars);
                    }
                    !fits
                });
            } else {
                // first an added item that has no room even alone, then oldest first; in `agreed` those that a live item holds before the others
                // (0044 spec 2.1)
                let mut held = vec![false; list.len()];
                for (i, x) in list.iter().enumerate().filter(|_| s == Section::Agreed) {
                    held[i] = handoff::item_holds(tx, &p.project_id, x.1, &x.2, now)?;
                }
                order.sort_by_key(|&i| (list[i].2.chars().count() <= max_chars, s != Section::Agreed || !held[i]));
            }
        }
        let mut gone = vec![false; list.len()];
        for i in order {
            if items <= max_items && chars <= max_chars {
                break;
            }
            let n = list[i].2.chars().count();
            (items, chars, gone[i]) = (items - 1, chars - n, true);
            *lost = (lost.0 + 1, lost.1 + n as i64);
            leave.extend(list[i].0);
        }
        // a rule that no entry of the section as it will stand holds takes free room only, so it costs no entry (U285)
        let stands = |r: &str| list.iter().zip(&gone).any(|(x, gone)| !gone && holds_words(&x.2, r));
        if s == Section::Agreed {
            unruled += wr.rules.failed.iter().filter(|r| !stands(r)).count();
        }
        for r in wr.rules.add.iter().filter(|r| s == Section::Agreed && !stands(r)) {
            let taken_back = left_agreed.iter().any(|t| (holds_words(t, r) || holds_words(r, t)) && !negates(t, r) && !negates(r, t));
            let text = r.replace('\n', " ");
            let n = handoff::stored(&text, tok).chars().count();
            if rules_go && !taken_back && ruled.len() < MAX_RULE_ENTRIES && items < max_items && chars + n <= max_chars {
                (items, chars) = (items + 1, chars + n);
                ruled.push(text);
            } else {
                unruled += 1;
            }
        }
        add.extend(list.into_iter().zip(gone).filter(|((id, ..), gone)| id.is_none() && !gone).map(|((.., t), _)| (s, t)));
        if stood {
            moving.retain(|m| {
                let n = m.text.chars().count();
                let fits = m.section != s || items < max_items && chars + n <= max_chars;
                if m.section == s && fits {
                    (items, chars) = (items + 1, chars + n);
                }
                fits
            });
        }
    }
    // one that leaves for space before it came stays where it was
    moving.retain(|m| !leave.contains(&m.id));
    add.extend(ruled.iter().map(|t| (Section::Agreed, t.clone())));
    // the empty goal is the summarizer's end of one ([`handoff::Edit::goal`])
    let goal = if done && shown { Some("") } else { (!a.goal.trim().is_empty() && there.goal).then_some(a.goal.as_str()) };
    let goal_again = doc.as_ref().is_some_and(|d| !d.goal.is_empty() && handoff::stored(&a.goal, tok) == d.goal);
    if !there.goal && (says_done && shown && doc.as_ref().is_some_and(|d| !d.goal.is_empty()) || !a.goal.trim().is_empty() && !goal_again) {
        spared.0 += 1;
    }
    let e = handoff::Edit { goal, add: add.iter().map(|(s, t)| (*s, t.as_str())).collect(), remove: leave, event_id: Some(&wr.event_id) };
    let who = handoff::Who { actor: handoff::Actor::Summarizer, host: h, session: Some(sid) };
    let keep = i64::try_from(core.settings.retention_checkpoint.as_millis()).unwrap_or(i64::MAX / 4);
    let ctx = handoff::Ctx { token: Some(&core.token), language: None, retention_ms: keep };
    let said = [wr.refs.said.as_slice(), &ruled].concat();
    // an end of the goal alone waits for nobody and is not made up for, so another session's turn on the work keeps it (0057 spec 4.1)
    let goal_alone = match onto.filter(|_| goal == Some("")) {
        Some(id) => !turn::held_up(core, tx, id, Some((h, sid)), others)?,
        None => false,
    };
    let into_work = Some(handoff::Group { at, moving: &moving, goal_alone });
    let out = handoff::edit_at(tx, &p.project_id, &p.stop_worktree, into, &who, &e, &said, into_work, &ctx, w)?;
    let of_left = Some(handoff::Group { at, moving: &[], goal_alone: false });
    match out.outcome {
        handoff::Outcome::Replayed => return Ok(Edited::Replayed),
        handoff::Outcome::Applied { .. } | handoff::Outcome::Unchanged => {}
        _ => return Ok(Edited::Refused),
    }
    let target = out.work;
    if let (Some(old), Some(target)) = (old, target) {
        handoff::move_items(tx, &moving.iter().map(|m| m.id).collect::<Vec<_>>(), (old, target), &who, now, keep)?;
    }
    if let Some(target) = target {
        handoff::raise(tx, target, &again, goal_again, at)?;
        handoff::note_applied(tx, target, at)?;
    }
    // the works left that this summary takes something out of
    if let Some(old) = old.filter(|_| !moving.is_empty() && target.is_some()) {
        handoff::note_applied(tx, old, at)?;
    }
    // what the answer takes out of the turns' own entries of the work left
    if let Some(id) = old.filter(|_| !taken.is_empty()) {
        let e = handoff::Edit { goal: None, add: vec![], remove: taken, event_id: None };
        let out = handoff::edit_at(tx, &p.project_id, &p.stop_worktree, Target::Work(id), &who, &e, &[], of_left, &ctx, w)?;
        match out.outcome {
            handoff::Outcome::Applied { .. } => handoff::note_applied(tx, id, at)?,
            handoff::Outcome::Unchanged => {}
            _ => return Ok(Edited::Refused),
        }
    }
    // what the call showed of a work the edit does not go into: its removals, and its end when a `changed` entry was taken out, nothing
    // unfinished moved along, and no changed, open or next entry is left, expired rows and a pruned step included; else its goal stays
    committed |= other.iter().flat_map(|d| &d.items).any(|i| i.section == Section::Changed && remove.contains(&i.id));
    let carried = moving.iter().any(|m| matches!(m.section, Section::Changed | Section::Open | Section::Next));
    if let Some(id) = wr.shown.work.filter(|_| !shown && (committed || !remove.is_empty())) {
        let (lapsed, unfinished): (bool, Vec<i64>) = (
            tx.query_row("SELECT lapsed FROM handoff WHERE id=?1", [id], |r| r.get(0))?,
            tx.prepare("SELECT id FROM handoff_item WHERE work_id=?1 AND section IN ('changed', 'open', 'next')")?.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?,
        );
        let ends = left.goal && committed && !carried && !lapsed && unfinished.iter().all(|i| remove.contains(i));
        let e = handoff::Edit { goal: ends.then_some(""), add: vec![], remove, event_id: None };
        let out = handoff::edit_at(tx, &p.project_id, &p.stop_worktree, Target::Work(id), &who, &e, &[], of_left, &ctx, w)?;
        match out.outcome {
            handoff::Outcome::Applied { .. } => handoff::note_applied(tx, id, at)?,
            handoff::Outcome::Unchanged => {}
            _ => return Ok(Edited::Refused),
        }
    }
    if let Some(target) = target {
        if there.newest && ![UNKNOWN_BRANCH, NO_GIT_BRANCH].contains(&p.stop_branch.as_str()) {
            handoff::set_branch(tx, target, &p.stop_branch)?;
        }
        // another work than the turns have: the session goes with them, if it is still on their work, and its open and waiting turns (5.4).
        // A new work counts as seen; an existing one is owed at the next prompt (5.6). Neither moves when this session's agent began the
        // work of the turns after the group's last turn: these turns are from before that choice (5.4)
        let chosen_since: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM handoff h JOIN handoff_rev r ON r.work_id = h.id AND r.revision = h.base_rev
              WHERE h.id=?1 AND h.base_rev > ?2 AND r.actor = 'agent' AND r.host=?3 AND r.session_id=?4)",
            params![had, at.1, h, sid],
            |r| r.get(0),
        )?;
        if had != Some(target) && !chosen_since {
            let new = into == Target::New;
            // one that works on beside an earlier session leaves nothing by going (0061 spec 2.1); judged before the turns go
            let guest = match had {
                Some(work) if old != had => turn::beside(tx, (h, sid), stretch(tx, c, had, work)?, others)?,
                _ => left.guest,
            };
            let went = tx.execute(
                "UPDATE session SET work_id=?4, doc_seen=CASE WHEN ?6 THEN (SELECT revision FROM handoff WHERE id=?4) ELSE 0 END, doc_served=0, doc_owed=NOT ?6
                  WHERE host=?1 AND session_id=?2 AND worktree_id=?3
                    AND (work_id IS ?5 OR ?5 IS NULL AND work_id IN (SELECT id FROM handoff WHERE ended_by = 'user'))",
                params![h, sid, p.stop_worktree, target, had, new],
            )?;
            if let Some(work) = had.filter(|_| went > 0 && !guest) {
                handoff::note_left(tx, work, at.0)?;
            }
            // only this outcome puts them there: they come to that work now, a waiting one too (0057 spec 1.2)
            let theirs = "host=?1 AND session_id=?2 AND coalesce(stop_worktree, worktree_id)=?3 AND work_id IS ?4";
            turn::set_work(tx, Some(target), Some(Some(now)), theirs, params![h, sid, p.stop_worktree, had])?;
        }
    }
    let live = |id: i64| -> rusqlite::Result<bool> { Ok(!policy::live_standing_titles(tx, &p.project_id, now, &[id])?.is_empty()) };
    let mut flagged = 0;
    for (id, digest) in &wr.refs.conflicts {
        if flagged < MAX_CONFLICTS && live(*id)? {
            flagged += 1;
            if tx.execute("INSERT OR IGNORE INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'conflict', '', ?2, ?3)", params![id, now, digest])? == 1 {
                policy::standing_event(tx, &p.project_id, *id, "flagged", now)?;
            }
        }
    }
    if let Some((script, n)) = wr.left_out {
        log(core, h, &format!("language: {script}, {n} items left out"));
    }
    note_rules(core, h, ruled.len(), unruled);
    if core.settings.metrics_enabled {
        let all = dropped.iter().fold((0, 0), |a, d| (a.0 + d.0, a.1 + d.1));
        let by_section = Section::ALL.iter().zip(dropped).map(|(s, d)| (format!("fit:dropped:{}", s.name()), d.0, d.1));
        let points = [("fit:dropped".to_string(), all.0, all.1)].into_iter().chain(by_section).chain([
            ("fit:cut".to_string(), wr.loss.cut.0, wr.loss.cut.1),
            ("fit:language".to_string(), wr.left_out.map_or(0, |l| l.1), 0),
            ("fit:duplicate".to_string(), duplicates, 0),
            ("fit:unknown_id".to_string(), unknown, 0),
            ("fit:fresh".to_string(), spared.0, spared.1),
        ]);
        for (point, items, chars) in points {
            if items > 0 {
                tx.execute("INSERT INTO metrics(at_ms, host, session_id, point, items, chars, est_tokens, latency_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, NULL)", params![w, h, sid, point, items, chars])?;
            }
        }
    }
    Ok(Edited::Applied { put: target.filter(|t| had != Some(*t)).map(|t| (t, now)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    /// 0065 spec 3: the cut before the read counts what the input shows of a row, its indents and quotation marks too, so no more is ever read.
    #[test]
    fn the_cut_by_lengths_counts_every_indent_and_quotation_mark() {
        let lines = "x\n".repeat(990) + "x";
        let asked = ["Question: q\nAnswer: a\nOption: d"; 50].join("\n");
        let short = "go on".to_string();
        for (prompt, spans) in [(&lines, Some(vec![(0, lines.len())])), (&asked, None), (&short, Some(vec![(0, short.len())]))] {
            let c = Connection::open_in_memory().unwrap();
            c.execute_batch(
                "CREATE TABLE handoff(id, worktree_id);
                 CREATE TABLE turn(host, session_id, turn, version, closed_ms, worktree_id, stop_worktree, stop_branch, stop_head, retry_unit, work_id, prompt, prompt_spans, answer)",
            )
            .unwrap();
            for turn in 0..30 {
                let spans = spans.as_ref().map(|s| serde_json::to_string(s).unwrap());
                c.execute("INSERT INTO turn(host, session_id, turn, version, closed_ms, worktree_id, prompt, prompt_spans, answer) VALUES ('claude', 's', ?1, 1, 1, 'w', ?2, ?3, ?4)", params![turn, prompt, spans, lines]).unwrap();
            }
            let rows = closed_rows(&c, "claude", "s").unwrap();
            let (keep_p, keep_a, na, np) = plan(&rows);
            let one = evidence::entries(prompt, spans.as_deref()).0.join("\n");
            assert!(rows.iter().all(|r| one.chars().count() <= r.prompt.unwrap() + 6), "a row counts at least what it shows");
            let mut shown = vec![marker(na, np)];
            shown.extend(keep_p.iter().filter(|k| **k).map(|_| one.clone()));
            shown.extend(keep_a.iter().filter(|k| **k).map(|_| format!("Assistant: {}", sanitize::indent(&lines))));
            let size = shown.join("\n").chars().count();
            assert!(size <= TURNS_MAX && size > TURNS_MAX - 5000 && na > 0 && (np > 0) == (prompt != &short), "{size} characters, {na} and {np} left out");
        }
    }

    #[test]
    fn only_the_same_file_now_longer_has_grown_and_an_unreadable_id_or_creation_time_is_never_the_same() {
        let (id, at) = (Some((1, 2)), Some(SystemTime::UNIX_EPOCH));
        assert!(grew(&(id, 1, None, at), &(id, 2, None, at)));
        assert!(!grew(&(None, 1, None, at), &(None, 2, None, at)));
        assert!(!grew(&(id, 1, None, None), &(id, 2, None, None)));
        assert!(!grew(&(id, 2, None, at), &(id, 2, None, at)));
    }
}
