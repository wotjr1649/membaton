//! The checks: after every event, by asking and by reading the database; of the turn rows, that each leaves for a cause that the
//! contract names (R3); and at the end of a sequence, the drain. What the driver was handed is checked where it was handed over
//! (`Model::served`).
use crate::events::{Ev, Run, Say};
use crate::model::*;
use crate::world::*;
use membaton::mcp;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// An answer that a run could apply: what the daemon did with it is in its log.
    Usable,
    Malformed,
    Other,
}

pub struct Call {
    /// The marks of the turns its input held.
    pub marks: BTreeSet<usize>,
    pub outcome: Outcome,
    /// The works of all held rows as the call took its own.
    pub snapshot: BTreeMap<Key, Option<i64>>,
    /// The rows that were closed then: a summary's group is of these.
    pub closed: BTreeSet<Key>,
    /// A forget came between the capture of one of its turns and its answer.
    pub after_forget: bool,
    /// Its answer begins a work, and no session began one of its own.
    pub new_work: bool,
    /// The work that its answer says is done.
    pub done: Option<i64>,
}

/// What an event may do to the work of a held turn (summarizer-runs, the retry unit: a `handoff_edit`, a session's binding, a summary
/// that names or begins another work, the prune of a work).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mover {
    /// A hook binds: a turn without a work gets one.
    Hook,
    /// The session's `handoff_edit`.
    Edit(usize),
    Summary,
    /// The turns of a deleted work have none.
    Prune,
    #[default]
    Fixed,
}

pub type Key = (usize, i64);

/// The drain's rounds and the length of one: a row this near its retention when the drain begins may be taken in it.
const ROUNDS: i64 = 28;
const ROUND: i64 = 61 * 60_000;
const DRAIN: i64 = ROUNDS * ROUND;
/// The idle time after which a check may stand in for a session whose recorded process has ended; without one it is twelve times that.
const IDLE: i64 = 5 * 60_000;

/// The clocks and the sessions as a look of the daemon in the event under way may have found them: one check looks before and after the
/// events inside it, which move the clock and bring hooks.
#[derive(Clone, Copy)]
pub struct Look {
    pub now: i64,
    pub hold_until: i64,
    pub pending: bool,
    pub wall: i64,
    pub last: [i64; 4],
}

#[derive(Clone)]
pub struct RowM {
    /// The words of its own that a summary can take: what tells which calls held it.
    pub marks: BTreeSet<usize>,
    /// Every word that stands in it: its own and those of items that it says once more. What may be served.
    texts: BTreeSet<usize>,
    pub closed: bool,
    closed_at: Option<i64>,
    /// The close time that the row holds: what a summary's position is made of.
    stamp: i64,
    /// When the row came to be, and whether its close was a stand-in's, whose time is only known to lie from then on (summarizer-runs,
    /// paths and closure: the last activity, never before the capture).
    pub captured_at: i64,
    /// When it came to the work it has.
    moved_at: i64,
    stood_in: bool,
    work: Option<i64>,
    pub cwd: usize,
    /// The rows that the last malformed answer for this one held, each with its texts.
    malformed: Option<Vec<(Key, BTreeSet<usize>)>>,
}

/// What happened during one event that may remove or must make rows.
#[derive(Default)]
pub struct Causes {
    pub calls: Vec<Call>,
    // what each event took away is told by the rows that waited when it came: one check holds several events, and a turn closed after
    // one of them stays
    pub forgot: BTreeSet<Key>,
    pub must_consume: Vec<Key>,
    pub purged: BTreeSet<Key>,
    pub cleared: BTreeSet<Key>,
    pub cleared_work: BTreeSet<Key>,
    /// A clear of one work came.
    pub cleared_one: bool,
    /// The session that a prompt of this event is of.
    pub prompted: Option<usize>,
    pub off: BTreeSet<usize>,
    /// The clocks as each prune of this event found them: a tick's or the command's.
    pub prunes: Vec<Look>,
    /// (session, mark): a row of the session must hold the mark now.
    pub expect: Vec<(usize, usize)>,
}

pub struct Ledger {
    pub rows: BTreeMap<Key, RowM>,
    gone: Vec<(Key, RowM)>,
    pub causes: Causes,
    pub backends: bool,
    /// The session whose hook is under way: its closes are at its time.
    pub hooked: Option<usize>,
    pub mover: Mover,
    pub purged: Vec<(usize, Vec<usize>)>,
    /// The works that the user ended, and when.
    pub ended: Vec<(i64, i64)>,
    /// Per work, the position of the last summary that said it is done: the close time and number of its last turn.
    done_at: BTreeMap<i64, (i64, i64)>,
    /// Per work that holds a mark, what the mark records.
    mark_at: BTreeMap<i64, (i64, i64)>,
    /// The works that are said to be done and not ended, and those that a summary ended, with when.
    marked: BTreeSet<i64>,
    summed: BTreeMap<i64, i64>,
    /// The summary ends that the event under way has judged.
    ends_judged: BTreeSet<(i64, i64)>,
    /// The rows after the last event: whether closed, and the work.
    before: BTreeMap<Key, (bool, Option<i64>)>,
    /// The sessions whose host process ended: their open turns may hold no end up.
    pub dead: [bool; 4],
    /// The time at which the event under way began.
    pub began_at: i64,
    /// As each event since the last judgment found them.
    pub looks: Vec<Look>,
    /// The rows that the current summary event's check had closed before its first call took them: its stand-ins.
    pub stood_early: Option<BTreeSet<Key>>,
    /// The sessions that a call of the current summary event summarized.
    pub summarized: BTreeSet<usize>,
    /// The rows of the summary log as last read, by number and time: a prune of old rows lets their numbers be taken again.
    log_seen: BTreeSet<(i64, i64)>,
    /// Set while the drain runs: its start.
    drain: Option<i64>,
    turns: u64,
    probes: u64,
    /// The words that the driver wrote as a turn's own, one to a text (spec 3.3).
    pub own: BTreeSet<usize>,
    /// Per work whose present content a session's `handoff_edit` began: that session, the turn rows held then, and its worktree.
    pub begun: BTreeMap<i64, (usize, BTreeSet<Key>, usize)>,
    /// When what those edits wrote has expired: the next one begins the content anew.
    pub written: BTreeMap<i64, i64>,
}

impl Default for Ledger {
    fn default() -> Ledger {
        Ledger { rows: BTreeMap::new(), gone: Vec::new(), causes: Causes::default(), backends: true, hooked: None, mover: Mover::Fixed, purged: Vec::new(), ended: Vec::new(), summarized: BTreeSet::new(), done_at: BTreeMap::new(), mark_at: BTreeMap::new(), marked: BTreeSet::new(), summed: BTreeMap::new(), before: BTreeMap::new(), dead: [false; 4], began_at: 0, looks: Vec::new(), stood_early: None, log_seen: BTreeSet::new(), drain: None, turns: 0, probes: 0, ends_judged: BTreeSet::new(), own: BTreeSet::new(), begun: BTreeMap::new(), written: BTreeMap::new() }
    }
}

/// Whether the transcript's last turn record marks an end (paths and closure): an interrupt and an error of the API do too.
fn ends(path: &std::path::Path) -> bool {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let interrupt = |t: &serde_json::Value| t.as_str().is_some_and(|t| t.starts_with("[Request interrupted by user"));
    text.lines().rev().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).filter(|r| r["isSidechain"] != true).find_map(|r| match (r["type"].as_str()?, r["payload"]["type"].as_str()) {
        ("assistant", _) => Some(r["isApiErrorMessage"] == true),
        ("user", _) => (r["isMeta"] != true).then(|| {
            let content = &r["message"]["content"];
            interrupt(content) || content.as_array().into_iter().flatten().any(|b| b["type"] == "text" && interrupt(&b["text"]))
        }),
        ("system", _) => (r["subtype"] == "turn_duration").then_some(true),
        ("event_msg", Some("task_started" | "item_completed")) => Some(false),
        ("event_msg", Some("task_complete" | "turn_aborted")) => Some(true),
        _ => None,
    }) == Some(true)
}

impl Ledger {
    /// Drops the turn's holds of those words that no row holds any more.
    fn unheld(&self, m: &mut Model, marks: &BTreeSet<usize>) {
        for &mark in marks {
            if !self.rows.values().any(|r| r.texts.contains(&mark)) {
                m.holds[mark].retain(|h| h.kind != Kind::Turn);
            }
        }
    }

    /// Reads the turn rows and keeps those that are gone for `judge`.
    pub fn note_rows(&mut self, w: &World, m: &mut Model) {
        let conn = w.core.conn();
        let mut st = conn.prepare("SELECT session_id, turn, coalesce(prompt,''), coalesce(answer,''), closed_ms, work_id, retry_unit, quiet, work_ms FROM turn").unwrap();
        type Read = (String, i64, String, String, Option<i64>, Option<i64>, Option<i64>, bool, Option<i64>);
        let rows: Vec<Read> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))).unwrap().map(Result::unwrap).collect();
        let mut seen = BTreeSet::new();
        let mut closed_now = Vec::new();
        let mut units: BTreeMap<i64, u32> = BTreeMap::new();
        for (id, turn, prompt, answer, stamp, work, unit, quiet, work_ms) in rows {
            let mut moved_now = false;
            let closed = stamp.is_some();
            let Some(s) = w.ses.iter().position(|x| x.id == id) else { continue };
            if quiet {
                m.stats.add("a turn that read another project");
            }
            if let Some(u) = unit {
                *units.entry(u).or_default() += 1;
            }
            let key = (s, turn);
            seen.insert(key);
            let mut texts = marks(&prompt);
            texts.extend(marks(&answer));
            // of an interrupt the product keeps nothing: such a row holds no word at all, and is told apart by its session and number alone
            if !texts.is_empty() && texts.is_disjoint(&self.own) {
                m.fail("driver", format!("the turn row {key:?} holds no word of its own: {prompt} {answer}"));
            }
            let named: BTreeSet<usize> = texts.iter().copied().filter(|n| self.own.contains(n)).collect();
            let row = self.rows.entry(key).or_insert_with(|| {
                self.turns += 1;
                RowM { marks: named.clone(), texts: texts.clone(), closed: false, closed_at: None, stamp: 0, captured_at: m.clock.now, moved_at: m.clock.now, stood_in: false, work, cwd: w.ses[s].cwd, malformed: None }
            });
            if row.texts != texts {
                if row.malformed.take().is_some() {
                    m.stats.add("state: a retry unit with a changed row");
                }
                (row.marks, row.texts) = (named, texts);
            }
            if row.work != work {
                if row.malformed.take().is_some() {
                    m.stats.add("state: a retry unit split by a move of work");
                }
                let may = match self.mover {
                    Mover::Hook => row.work.is_none() && work.is_some(),
                    Mover::Edit(x) => x == s,
                    Mover::Summary => self.summarized.contains(&s),
                    Mover::Prune => work.is_none(),
                    Mover::Fixed => false,
                };
                if !may {
                    m.fail("work", format!("the turn row {key:?} went from work {:?} to {work:?} in an event that moves no such turn ({:?})", row.work, self.mover));
                }
                row.work = work;
                moved_now = true;
                // it came to the work within this event: at the time the row holds where the clock moved while the event ran
                row.moved_at = if work.is_some() { work_ms.filter(|at| (self.began_at..=m.clock.now).contains(at)).unwrap_or(m.clock.now) } else { 0 };
            }
            if let Some(at) = stamp {
                row.stamp = at;
            }
            if closed && !row.closed {
                row.closed = true;
                // a hook's close is at its time (paths and closure), also where that is before a capture under a clock that ran ahead. A
                // stand-in close keeps the time of the last activity, never before the capture or the move to its work, and never after
                // now where those are not later. The session's recent texts are served from then at most a day
                row.stood_in = self.hooked != Some(s);
                let at = if row.stood_in {
                    // a check stands in before its calls are applied: a close that is older than a move which the same check made came first
                    let moved_after = moved_now && self.mover == Mover::Summary && row.stamp < row.moved_at && self.stood_early.as_ref().is_some_and(|set| set.contains(&key));
                    let low = if moved_after { row.captured_at } else { row.captured_at.max(row.moved_at) };
                    w.ses[s].last.get().clamp(low, m.clock.now.max(low))
                } else {
                    m.clock.now
                };
                row.closed_at = Some(at);
                closed_now.push((key, at));
                // a stand-in takes an open turn of a living recorded host only where the transcript marks an end (summarizer runs,
                // paths and closure)
                if self.hooked.is_none() && w.ses[s].proc.is_some() && !ends(&w.ses[s].transcript) {
                    m.fail("R3", format!("the turn row {key:?} was closed for a stand-in although the host of its session lives and the transcript marks no end"));
                }
            }
        }
        // an open turn that says the same item's words keeps them
        for (key, at) in closed_now {
            for &mark in &self.rows[&key].texts {
                if !self.rows.iter().any(|(k, r)| *k != key && !r.closed && r.texts.contains(&mark)) {
                    crate::events::close_mark(m, mark, at);
                }
            }
        }
        if units.values().any(|&n| n > 1) {
            m.stats.add("state: a retry unit whole");
        }
        let gone: Vec<Key> = self.rows.keys().filter(|k| !seen.contains(k)).copied().collect();
        for k in gone {
            let r = self.rows.remove(&k).unwrap();
            // its words stand in its row no more, also for what is sent later in the same event
            self.unheld(m, &r.texts);
            self.gone.push((k, r));
        }
    }

    /// No end by a summary stands over a turn that holds it up. Judged as soon as it is seen: an event inside the check's call may bring
    /// the host of such a session back after the end has come.
    pub fn check_ends(&mut self, w: &World, m: &mut Model) {
        let ends: Vec<(i64, i64)> = {
            let conn = w.core.conn();
            let mut st = conn.prepare("SELECT id, ended_ms FROM handoff WHERE ended_by = 'summarizer'").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
        };
        for (id, at) in ends {
            if self.summed.contains_key(&id) || !self.ends_judged.insert((id, at)) {
                continue;
            }
            m.stats.add("state: a work ended by its summary");
            if self.marked.contains(&id) {
                m.stats.add("state: a work ended at a later look");
            }
            // no session has an open or waiting turn on it in its worktree (storage, end and restore)
            let on: Vec<(String, i64, bool)> = {
                let conn = w.core.conn();
                let mut st = conn.prepare("SELECT t.session_id, t.turn, t.closed_ms IS NOT NULL FROM turn t JOIN handoff h ON h.id = t.work_id AND h.worktree_id = coalesce(t.stop_worktree, t.worktree_id) WHERE h.id = ?1").unwrap();
                st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
            };
            for (sid, turn, closed) in on {
                let Some(s) = w.ses.iter().position(|y| y.id == sid) else { continue };
                // a session counts as ended by its process, or without one by twelve times the idle interval of silence, and only its
                // open turn then holds nothing up
                let live = w.ses[s].proc.is_some() || (!self.dead[s] && w.w - w.ses[s].last.get() < HOUR);
                let holds = if closed { self.before.get(&(s, turn)).is_some_and(|b| b.0) } else { live };
                if holds {
                    m.fail("work", format!("a summary's end of work {id} (ended at {at}) came while the turn row {:?} (closed: {closed}) holds it up", (s, turn)));
                }
            }
        }
    }

    /// Every row that left since the last time had a cause, and every row that had to leave or to come did.
    pub fn judge(&mut self, w: &World, m: &mut Model) {
        self.note_rows(w, m);
        let there: Vec<((i64, i64), String, String)> = {
            let conn = w.core.conn();
            let mut st = conn.prepare("SELECT rowid, at_ms, coalesce(session_id,''), outcome FROM summary_log ORDER BY rowid").unwrap();
            st.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
        };
        let log: Vec<((i64, i64), String, String)> = there.iter().filter(|l| !self.log_seen.contains(&l.0)).cloned().collect();
        self.log_seen = there.iter().map(|l| l.0).collect();
        for (_, _, o) in &log {
            m.stats.add(format!("outcome {o}"));
            if o == "stale" {
                m.stats.add("state: an answer late and stale");
            }
        }
        let applied = |s: usize| log.iter().any(|(_, id, o)| *id == w.ses[s].id && (o == "written" || o == "skip"));
        let c = std::mem::take(&mut self.causes);
        let now = m.clock.now;
        let gone = std::mem::take(&mut self.gone);
        let looks = std::mem::take(&mut self.looks);
        let gone_keys: BTreeMap<Key, BTreeSet<usize>> = gone.iter().map(|(k, r)| (*k, r.marks.clone())).collect();
        // a malformed answer stores and consumes nothing when the work of a row it held changed while the call was out
        let now_works: BTreeMap<Key, (BTreeSet<usize>, Option<i64>, usize)> = self.rows.iter().map(|(k, r)| (*k, (r.marks.clone(), r.work, r.cwd))).chain(gone.iter().map(|(k, r)| (*k, (r.marks.clone(), r.work, r.cwd)))).collect();
        let held_by = |x: &Call, k: &Key| now_works.get(k).is_some_and(|r| !r.0.is_disjoint(&x.marks));
        let moved = |x: &Call| x.snapshot.iter().any(|(k, before)| held_by(x, k) && now_works[k].1 != *before);
        // the works as they stand now: id, said to be done, who ended it and when
        let works: BTreeMap<i64, (bool, Option<String>, Option<i64>)> = {
            let conn = w.core.conn();
            let mut st = conn.prepare("SELECT id, done_ms IS NOT NULL, ended_by, ended_ms FROM handoff").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))).unwrap().map(Result::unwrap).collect()
        };
        // the position that a mark made in this event records is that of one of the applied calls that say done. A call that by contract
        // marks nothing (a guest's, or beside an open step) leaves the position that stood
        let marks: BTreeMap<i64, (i64, i64)> = {
            let conn = w.core.conn();
            let mut st = conn.prepare("SELECT id, done_ms, done_pos FROM handoff WHERE done_ms IS NOT NULL").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))).unwrap().map(Result::unwrap).collect()
        };
        let mut said: BTreeMap<i64, Vec<(Option<i64>, i64)>> = BTreeMap::new();
        for x in c.calls.iter().filter(|x| x.outcome == Outcome::Usable) {
            let Some(work) = x.done.filter(|id| marks.get(id).is_some_and(|new| self.mark_at.get(id) != Some(new))) else { continue };
            // the number and close time of the last turn of the group. A turn that a stand-in closed and the same look summarized was never
            // seen closed, and its time is not known
            let still = self.rows.iter().filter(|(_, r)| r.closed);
            let held = || still.clone().chain(gone.iter().map(|(k, r)| (k, r))).filter(|(k, _)| x.closed.contains(k) && applied(k.0) && log.iter().all(|(_, id, o)| *id != w.ses[k.0].id || o != "stale"));
            // a group's last turn may hold no words: it goes with the call that took the others of its session, or, where that call was of a
            // retry unit made before it, stays out. Either is a position that the call can say
            let sessions: BTreeSet<usize> = held().filter(|(_, r)| !r.marks.is_disjoint(&x.marks)).map(|(k, _)| k.0).collect();
            let worded = held().filter(|(_, r)| !r.marks.is_disjoint(&x.marks)).map(|(k, r)| (k.1, r.closed.then_some(r.stamp))).max();
            let last = held().filter(|(k, r)| !r.marks.is_disjoint(&x.marks) || r.marks.is_empty() && sessions.contains(&k.0)).map(|(k, r)| (k.1, r.closed.then_some(r.stamp))).max();
            for (turn, at) in worded.into_iter().chain(last) {
                said.entry(work).or_default().push((at, turn));
            }
        }
        for (work, positions) in said {
            let mark = marks[&work];
            if positions.iter().any(|&(at, turn)| turn == mark.1 && at.is_none_or(|at| at == mark.0)) {
                self.done_at.insert(work, mark);
            } else {
                m.fail("work", format!("work {work} was marked done at {mark:?}, which is the position of no summary that said so: {positions:?}"));
            }
        }
        self.mark_at = marks;
        let by_summary = |x: &(bool, Option<String>, Option<i64>)| x.1.as_deref() == Some("summarizer");
        // a summary's end that went with its work, or that the user made theirs, or that was taken back
        let pruned_summed: Vec<i64> = self.summed.keys().copied().filter(|id| !works.contains_key(id)).collect();
        for &id in self.summed.keys() {
            if works.get(&id).is_some_and(|x| x.2.is_none()) && c.prompted.is_some() {
                m.stats.add("state: a prompt brought an ended work back");
            }
        }
        if !pruned_summed.is_empty() {
            m.stats.add("state: a work its summary ended pruned after its grace");
        }
        self.check_ends(w, m);
        self.ends_judged.clear();
        self.marked = works.iter().filter(|(_, x)| x.0 && x.2.is_none()).map(|(&id, _)| id).collect();
        if self.rows.values().any(|r| r.work.is_some_and(|id| self.marked.contains(&id))) {
            m.stats.add("state: an end held up by a turn");
        }
        // when each end by a summary that stood before this event came
        let summed = std::mem::replace(&mut self.summed, works.iter().filter(|(_, x)| by_summary(x)).map(|(&id, x)| (id, x.2.unwrap())).collect());
        for (k, r) in &gone {
            let (s, closed) = (k.0, r.closed);
            let held = |o: Outcome| c.calls.iter().any(|x| x.outcome == o && !r.marks.is_empty() && r.marks.is_subset(&x.marks));
            // the same for an open turn that a stand-in closed and a call of the same check took
            if !closed && self.hooked.is_none() && w.ses[s].proc.is_some() && !ends(&w.ses[s].transcript) && held(Outcome::Usable) {
                m.fail("R3", format!("the turn row {k:?} was taken for a stand-in although the host of its session lives and the transcript marks no end"));
            }
            let second = held(Outcome::Malformed)
                && r.malformed.as_ref().is_some_and(|set| {
                    set.iter().all(|(k, t)| gone_keys.get(k) == Some(t)) && c.calls.iter().any(|x| x.outcome == Outcome::Malformed && !moved(x) && set.iter().all(|(_, t)| t.is_subset(&x.marks)) && x.marks.len() == set.iter().map(|(_, t)| t.len()).sum::<usize>())
                });
            // only one whose close is strictly older than the interval
            // no turn goes by retention while a jump of the clock is pending or inside the hold after an accepted one
            let aged = |l: &Look, at: i64| l.now - at > R_CHECKPOINT && self.drain.is_none_or(|start| start - at > R_CHECKPOINT - DRAIN) && l.now >= l.hold_until && !l.pending;
            // judged by the clocks of the look that took it: this one, or where the daemon logged a drop of this session, an earlier one of
            // the same event
            let dropped = log.iter().any(|(_, id, o)| *id == w.ses[s].id && o == "dropped_old");
            let end = Look { now, hold_until: m.clock.hold_until, pending: m.clock.pending(), wall: w.w, last: std::array::from_fn(|i| w.ses[i].last.get()) };
            let looks: Vec<Look> = looks.iter().copied().filter(|_| dropped).chain([end]).collect();
            let old = r.closed_at.is_some_and(|at| looks.iter().any(|l| aged(l, at)));
            // a check that stands in for a session whose host is over may close its open turn, at the time of the last activity, and drop it by
            // its age in the same look (summarizer-runs, paths and closure, turn retention), so that no event sees it closed
            let stood = !closed && self.hooked != Some(s) && w.ses[s].proc.is_none() && dropped && looks.iter().any(|l| {
                let low = r.captured_at.max(r.moved_at);
                l.wall - l.last[s] >= if self.dead[s] { IDLE } else { HOUR } && aged(l, l.last[s].clamp(low, l.now.max(low)))
            });
            // nothing is deleted while a jump of the clock is pending or inside the hold after an accepted one (storage, lifetime rules)
            let pruned = |due: i64| c.prunes.iter().any(|l| !l.pending && l.now >= l.hold_until && l.now >= due);
            // prune of the user's ended work: the closed rows of it that were captured before the end, once its grace has passed
            let of_ended = self.ended.iter().any(|&(id, at)| r.work == Some(id) && r.captured_at < at && pruned(at + GRACE));
            // prune of a work that its summary ended: the rows closed at or before the position that the summary said
            let of_summed = r.work.is_some_and(|id| summed.get(&id).is_some_and(|&at| pruned(at + GRACE)) && self.done_at.get(&id).is_some_and(|&p| (r.stamp, k.1) <= p));
            // both within one event, a check that looks more than once
            let twice: Vec<&Call> = c.calls.iter().filter(|x| x.outcome != Outcome::Other && !r.marks.is_empty() && r.marks.is_subset(&x.marks)).collect();
            let second = second || twice.windows(2).any(|w| w.iter().all(|x| x.outcome == Outcome::Malformed && !moved(x)) && w[0].marks == w[1].marks);
            let cause = if c.off.contains(&s) {
                "memory off"
            } else if held(Outcome::Usable) && applied(s) {
                "an applied answer"
            } else if second {
                "a second malformed answer"
            } else if c.forgot.contains(k) {
                "forget"
            } else if c.purged.contains(k) {
                "purge"
            } else if c.cleared.contains(k) {
                "clear"
            } else if closed && old {
                "retention"
            } else if stood {
                m.stats.add("state: an open turn closed and dropped in one look");
                "retention"
            } else if c.cleared_work.contains(k) {
                "clear of one work"
            } else if closed && of_ended {
                "prune of its work"
            } else if closed && of_summed {
                "prune of a work its summary ended"
            } else if r.marks.is_empty() {
                "no eligible text"
            } else {
                m.fail("R3", format!("the turn row {k:?} with marks {:?} (closed: {closed}, closed at {:?}, now {now}) left without a cause that the contract names; calls held and their answers' kinds: {:?}; logged: {:?}", words(&r.marks), r.closed_at, c.calls.iter().map(|x| (words(&x.marks), x.outcome)).collect::<Vec<_>>(), log.iter().map(|(_, id, o)| (id, o)).collect::<Vec<_>>()));
                continue;
            };
            m.stats.add(format!("turn removed: {cause}"));
            // the words of a turn that is gone stand in its rows no more
            self.unheld(m, &r.texts);
        }
        for k in c.must_consume {
            if self.rows.contains_key(&k) {
                m.fail("R1", format!("a forget or purge left the closed turn {k:?} of a session that wrote or was shown the item"));
            }
        }
        for (k, r) in &self.rows {
            if c.purged.contains(k) {
                m.fail("R1", format!("a purge left the closed turn {k:?}"));
            }
            if applied(k.0) && c.calls.iter().any(|x| x.outcome == Outcome::Usable && !r.marks.is_disjoint(&x.marks)) && log.iter().all(|(_, id, o)| *id != w.ses[k.0].id || o != "stale") {
                m.fail("R3", format!("an applied answer held the turn row {k:?} and left it, so a second one can take it"));
            }
        }
        for (k, r) in &self.rows {
            let (was_closed, was_on) = self.before.get(k).copied().unwrap_or_default();
            if c.cleared_work.contains(k) {
                m.fail("R3", format!("a clear of one work left its closed turn {k:?}"));
            }
            if let Some(id) = was_on.filter(|id| was_closed && pruned_summed.contains(id)) {
                if self.done_at.get(&id).is_some_and(|&p| (r.stamp, k.1) <= p) {
                    m.fail("R3", format!("the prune of work {id} left the turn row {k:?}, closed at or before the position of the summary that ended it"));
                } else {
                    m.stats.add("state: a turn closed after the end of its work at a prune");
                }
            }
        }
        if c.cleared_one && self.rows.values().any(|r| r.closed && r.work.is_some()) {
            m.stats.add("state: another work's turn waiting at a clear of one work");
        }
        self.before = self.rows.iter().map(|(k, r)| (*k, (r.closed, r.work))).collect();
        // a summary that begins a work takes the held turns of that session that have the work of the ones it summarized
        for call in c.calls.iter().filter(|x| x.new_work && x.outcome == Outcome::Usable) {
            for (k, before) in &call.snapshot {
                let written = log.iter().any(|(_, id, o)| *id == w.ses[k.0].id && o == "written");
                // nothing moves when this session's agent began the work of the turns after the group's last turn (summarizer-runs)
                let last = call.snapshot.keys().filter(|o| o.0 == k.0 && held_by(call, o)).map(|o| o.1).max();
                // the session's own edit began the work's present content after that turn: taken from the edits that the driver made
                let chosen_since = before.zip(last).is_some_and(|(id, last)| self.begun.get(&id).is_some_and(|(s, rows, _)| *s == k.0 && rows.contains(&(k.0, last))));
                let like_one_summarized = !chosen_since && call.snapshot.iter().any(|(o, work)| o.0 == k.0 && held_by(call, o) && work == before && self.rows.get(k).is_some_and(|r| w.worktree(r.cwd) == w.worktree(now_works[o].2)));
                if written && like_one_summarized && self.rows.get(k).is_some_and(|r| &r.work == before) {
                    m.fail("work", format!("a summary began a work and left the turn row {k:?} of its session on {before:?}"));
                }
            }
        }
        for call in c.calls.iter().filter(|x| x.after_forget && x.outcome == Outcome::Usable) {
            if call.snapshot.keys().any(|k| held_by(call, k) && applied(k.0)) {
                m.stats.add("state: a summary applied after a forget elsewhere");
            }
        }
        // what stays after a malformed answer is one unit
        for call in c.calls.iter().filter(|x| x.outcome == Outcome::Malformed && !moved(x)) {
            let set: Vec<(Key, BTreeSet<usize>)> = self.rows.iter().filter(|(_, r)| !r.marks.is_empty() && r.marks.is_subset(&call.marks)).map(|(k, r)| (*k, r.marks.clone())).collect();
            if set.iter().map(|x| x.1.len()).sum::<usize>() == call.marks.len() {
                for (k, _) in &set {
                    self.rows.get_mut(k).unwrap().malformed = Some(set.clone());
                }
            }
        }
        for call in c.calls.iter().filter(|x| x.outcome == Outcome::Usable) {
            for r in self.rows.values_mut().filter(|r| r.marks.is_subset(&call.marks)) {
                r.malformed = None;
            }
        }
        // what keeps a closed row from going, by the drain's last part
        if self.rows.values().any(|r| r.closed) {
            if !self.backends {
                m.stats.add("exception: a row kept by a pause");
            }
            if log.iter().any(|(_, _, o)| o == "limited" || o == "setup_error") {
                m.stats.add("exception: a row kept by a guard of a provider");
            }
            if m.clock.pending() {
                m.stats.add("exception: a row kept by a pending jump of the clock");
            }
            if now < m.clock.hold_until && self.rows.values().any(|r| r.closed && r.closed_at.is_some_and(|at| now - at > R_CHECKPOINT)) {
                m.stats.add("exception: a row kept by the hold of deletions");
            }
        }
        for (s, mark) in c.expect {
            let there = self.rows.iter().any(|(k, r)| k.0 == s && r.marks.contains(&mark)) || gone.iter().any(|(k, r)| k.0 == s && r.marks.contains(&mark));
            if !there {
                m.fail("R3", format!("the text {} of session {s} had to be captured and no turn row holds it", word(mark)));
            }
        }
    }
}

impl RowM {
    pub fn work_is(&self, id: i64) -> bool {
        self.work == Some(id)
    }
}

fn words(m: &BTreeSet<usize>) -> Vec<String> {
    m.iter().map(|&n| word(n)).collect()
}

/// Asks for what must not be seen, as one session of each project, and reads the database.
/// What the event did to the turns, held against its causes.
pub fn judge(run: &mut Run) {
    run.l.judge(&run.w, &mut run.m);
}

pub fn after(run: &mut Run) {
    judge(run);
    if run.m.fail.is_some() {
        return;
    }
    run.m.clock.read(run.w.w);
    run.l.probes += 1;
    let turn = run.l.probes as usize;
    let projects = if run.wide { vec![0, 1, 2] } else { vec![turn % 3] };
    for project in projects {
        let cwd = [0, 2, 3][project];
        probe_ask(run, project, cwd, turn);
        probe_start(run, project, cwd, format!("fresh-{turn}-{project}"));
    }
    // the marked folder, as the project it is now
    if run.w.grows().is_dir() {
        let project = run.w.project_of(GROWS);
        probe_ask(run, project, GROWS, turn);
    }
    database(run);
}

fn probe_start(run: &mut Run, project: usize, cwd: usize, id: String) {
    let dir = run.w.cwd(cwd).to_string_lossy().into_owned();
    let r = membaton::hook::HookRequest { host: "claude".into(), event: "session-start".into(), session_id: id.clone(), claude_project_dir: Some(dir.clone()), cwd: dir, source: Some("startup".into()), ..Default::default() };
    let a = run.w.core.hook_at(membaton::scope::Host::Claude, &r, run.w.w);
    run.m.served(project, None, Chan::Shown, "the start of a new session", &a.output);
}

fn probe_ask(run: &mut Run, project: usize, cwd: usize, turn: usize) {
    let id = format!("probe-{project}");
    let load = |run: &Run| membaton::scope::load_session(&run.w.core.conn(), membaton::scope::Host::Claude, &id).unwrap();
    if load(run).is_none() {
        probe_start(run, project, cwd, id.clone());
    }
    let Some(ses) = load(run) else {
        // a driver whose probes are refused would check nothing
        run.m.fail("driver", format!("the probe session of project {project} was not registered"));
        return;
    };
    let now = run.m.clock.now;
    let w = run.w.w;
    let clock = || w;
    let core = run.w.core.clone();
    let recall = |args: Value| mcp::memory_recall_call(&core, &ses, serde_json::from_value(args).unwrap(), &clock);
    let list = recall(json!({"limit": 10})).unwrap_or_else(|e| e);
    run.m.served(project, None, Chan::Shown, "memory_recall without a query", &list);
    // the marks that this project must not be served: forgotten, of another project, expired
    let bad: Vec<usize> = (0..run.m.holds.len()).filter(|&m| !run.m.holds[m].is_empty() && run.m.allowed(m, project, None, Chan::Shown).is_err()).collect();
    for i in 0..bad.len().min(if run.wide { 12 } else { 2 }) {
        let mark = bad[(turn * 7 + i * 5) % bad.len()];
        let got = recall(json!({"query": word(mark), "limit": 10})).unwrap_or_else(|e| e);
        run.m.served(project, None, Chan::Shown, "memory_recall of a mark that must not be seen", &got);
        run.m.stats.add("checks: recall of an unseen mark");
    }
    // and the ids: one forgotten or purged, one of another project, one expired
    let rows: Vec<(usize, i64)> = run.m.chains.iter().enumerate().flat_map(|(c, x)| x.rows.iter().map(move |r| (c, r.id))).collect();
    let pick = |f: &dyn Fn(&Chain) -> bool| {
        let v: Vec<(usize, i64)> = rows.iter().copied().filter(|&(c, _)| f(&run.m.chains[c])).collect();
        (!v.is_empty()).then(|| v[turn % v.len()])
    };
    let picks = [pick(&|c| c.forgot.is_some() || c.purged), pick(&|c| c.project != project), pick(&|c| c.project == project && c.forgot.is_none() && !c.purged && c.head().expires.is_some_and(|e| now >= e))];
    for (c, id) in picks.into_iter().flatten() {
        // a purged row's id may be taken by a later row
        if run.m.chains[c].purged && run.m.chains.iter().any(|x| !x.purged && x.rows.iter().any(|r| r.id == id)) {
            continue;
        }
        run.m.stats.add("checks: memory_get of an unseen id");
        let chain = &run.m.chains[c];
        let (forgot, purged, other, expires) = (chain.forgot.is_some(), chain.purged, chain.project != project, chain.rows.iter().find(|r| r.id == id).unwrap().expires);
        match mcp::memory_get_call(&core, &ses, id, &clock) {
            Ok(t) if forgot || purged => run.m.fail("R1", format!("memory_get gave a forgotten id {id}: {t}")),
            Ok(t) if other => run.m.fail("R2", format!("memory_get gave id {id} of another project: {t}")),
            Ok(t) => {
                run.m.served(project, None, Chan::Get, "memory_get of an expired id", &t);
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["state"] == "live" && expires.is_some_and(|e| now >= e) {
                    run.m.fail("R4", format!("memory_get calls an expired item live: {t}"));
                }
                if expires.is_some_and(|e| now >= e + GRACE) {
                    run.m.fail("R4", format!("memory_get gave an item past its grace: {t}"));
                }
            }
            Err(e) if other && e != format!("not found: {id}") && !e.starts_with(&format!("not found: {id}. {id} is a work")) => {
                run.m.fail("R2", format!("a refused memory_get of another project's id {id} tells more than one of no id: {e}"))
            }
            Err(_) => {}
        }
    }
}

fn database(run: &mut Run) {
    let gone: BTreeSet<usize> = run.m.gone_marks().into_iter().collect();
    let purged = std::mem::take(&mut run.l.purged);
    if gone.is_empty() && purged.is_empty() {
        return;
    }
    let conn = run.w.core.conn();
    // no row of memory that is not forgotten, and no entry, holds a forgotten text
    for (what, sql) in [("memory", "SELECT title || ' ' || body FROM memory WHERE state <> 'forgotten'"), ("handoff_item", "SELECT text FROM handoff_item")] {
        let mut st = conn.prepare(sql).unwrap();
        let texts: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        for t in texts {
            if let Some(m) = marks(&t).intersection(&gone).next() {
                let m = *m;
                run.m.fail("R1", format!("a row of {what} holds the forgotten mark {}: {t}", word(m)));
            }
        }
    }
    // after a purge no row of any table holds the text, but for turns that it does not consume
    let words: BTreeSet<usize> = purged.iter().flat_map(|p| p.1.iter().copied()).filter(|m| gone.contains(m)).collect();
    if words.is_empty() {
        return;
    }
    run.m.stats.add("checks: every table after a purge");
    // and the index of the items, which keeps its terms prefix-compressed: asked, not read
    for &m in &words {
        let hits: i64 = conn.query_row("SELECT count(*) FROM memory_fts WHERE memory_fts MATCH ?1", [format!("\"{}\"", word(m))], |r| r.get(0)).unwrap();
        if hits > 0 {
            run.m.fail("R1", format!("after a purge the index of the items still finds {}", word(m)));
        }
    }
    let tables: Vec<String> = conn.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'turn%'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    for table in tables {
        let mut st = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let n = st.column_count();
        let mut rows = st.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            for i in 0..n {
                let t = match r.get_ref(i).unwrap() {
                    rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned(),
                    _ => continue,
                };
                if let Some(&m) = marks(&t).intersection(&words).next() {
                    run.m.fail("R1", format!("after a purge the table {table} still holds {}: {t}", word(m)));
                }
            }
        }
    }
}

/// R3's last part: guards and holds lifted, the hosts ended, the waits passed with a backend that answers.
pub fn drain(run: &mut Run) {
    // the hosts end, and the work that waited after their hooks is done
    for s in 0..4 {
        // a recorded process that ends makes the session one that counts as ended: its open turn holds no end up
        run.l.dead[s] |= run.w.ses[s].proc.is_some();
        run.w.ses[s].proc = None;
        run.work(s);
    }
    run.run(&Ev::Backends(true));
    after(run);
    // idle time is measured with the machine's clock: a session last seen while it ran ahead waits until it has caught up
    // (storage, lifetime rule 1)
    if run.w.w < run.latest {
        run.m.stats.add("exception: a session waits until a clock set back has caught up");
        run.w.w = run.latest;
        after(run);
    }
    run.l.drain = Some(run.m.clock.now);
    for round in 0..ROUNDS {
        if run.m.fail.is_some() || (round > 0 && run.l.rows.is_empty()) {
            break;
        }
        run.w.w += ROUND;
        // an edit of the settings lifts every stop of a backend
        run.w.write_settings(true);
        run.run(&Ev::Summ(Say::Write, 0, Vec::new()));
        judge(run);
        // the daemon's hourly work, which drops turns past their retention
        if !run.l.rows.is_empty() {
            run.run(&Ev::Tick);
            judge(run);
        }
    }
    after(run);
    if !run.l.rows.is_empty() && run.m.fail.is_none() {
        let left: Vec<String> = {
            let conn = run.w.core.conn();
            let mut st = conn.prepare("SELECT t.session_id || ' turn ' || t.turn || ' closed ' || coalesce(t.closed_ms, '-') || ' stop_worktree ' || coalesce(t.stop_worktree, '-') || ' work ' || coalesce(t.work_id, '-') || ' fails ' || s.fails || ' retry ' || coalesce(s.retry_reason, '-') FROM turn t JOIN session s USING(host, session_id)").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        run.m.fail("R3", format!("rows left after the drain: {left:?}"));
    }
}
