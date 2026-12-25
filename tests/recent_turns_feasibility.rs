//! 0026 P1: feasibility proof of item 5 (read bounds of items 3 and 4), first on schema 12 and, since the 0028 cutover, on the product schema
//! (13: no task columns, the handoff document in place of the checkpoint the count was read for), with no schema change of its own.
//!
//! Run (seconds in a debug build; it prints its plans, timings and page counts with --nocapture; its numbers belong in
//! git-ignored artifacts/, never in a tracked file):
//!
//! ```text
//! tether --timeout 1800 --log artifacts/0026/p1-feas-run.log -- cargo test --test recent_turns_feasibility -- --ignored --nocapture
//! ```
//!
//! What it builds: a product-schema database (`Core::open` and `db::open` on test homes under the temporary folder, no daemon, no
//! network, never the real home) seeded to the size of the 0020 P8 load run (3,000 pending sessions of one worktree) and of the
//! 0018 P5 capacity run (old checkpoint rows, a handoff document per worktree and decisions of the project), plus a ten-times-larger session table. It then models
//! the four bounded reads of item 5, prints EXPLAIN QUERY PLAN, timings, SQLite step units and page-cache misses, checks the results
//! against an independent unbounded reference, and compares the sum with the hook budgets of docs/specs/hosts.md and with the start
//! and prompt work the daemon already does (`Core::hook`, git included).
//!
//! The four reads: (a) candidate sources: at most 16 sessions of the project with unfolded closed turns, newest activity first;
//! (b) per source, at most 20 turn rows through `turn_newest` (never a 21st; 20 rows back mean the bound was reached), with scalar
//! columns and the byte length of the text only; (c) the final at most 3 turns, and only then their text, by primary key;
//! (d) the judged-cursor check: the DB side by primary key (`session` cursor columns and the exclusion mark in `meta`), and the
//! daemon-memory judgment evidence of spec item 4 modelled in the fixture only (no product behaviour): per source a record of the
//! judged file's identity, length and modification time, the source binding and the judged byte range, in a plain in-memory map, rechecked
//! against a real tiny synthetic file in the test folder (one open and one `GetFileInformationByHandle`) inside the measured read path.
//! A stored cursor without current evidence (empty map as after a restart, changed length, modification time or identity, a missing
//! file, a changed binding, a range that does not start at the allowed boundary or does not reach the turn's close, an unrecoverable
//! boundary) withholds the text and the count, and the count becomes a lower bound. The reference applies the same rules through
//! another implementation (std metadata and creation time, a fixture case table) and the evidence cases are asserted one by one.
#![cfg(debug_assertions)]
mod common;

use common::*;
use membaton::core::Core;
use membaton::hook::HookRequest;
use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
use membaton::policy;
use membaton::scope::Host;
use membaton::settings::Settings;
use rusqlite::{Connection, Transaction, params};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::os::windows::fs::{FileTimesExt, MetadataExt};
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};

const WINDOW_MS: i64 = 24 * 3_600_000;
const CANDIDATES: usize = 16;
const PER_SOURCE: usize = 20;
const SELECTED: usize = 3;
const WARM_RUNS: usize = 15;

// ---- the statements of item 5 ----

/// (a) The sessions of the project, newest activity first, kept in a sorter that streams them to the existence probe; the probe stops
/// the walk at the 17th hit (16 candidates and one more to know that the bound was reached).
const SQL_A: &str = "SELECT s.host, s.session_id FROM
    (SELECT host, session_id, last_seen_ms FROM session WHERE project_id = ?1 ORDER BY last_seen_ms DESC, host, session_id LIMIT -1) s
  WHERE EXISTS (SELECT 1 FROM turn INDEXED BY turn_newest WHERE turn.host = s.host AND turn.session_id = s.session_id AND turn.closed_ms IS NOT NULL)
  LIMIT ?2";
/// (a) as one flat statement (probe every session of the project, then sort): the comparison form.
const SQL_A_FLAT: &str = "SELECT s.host, s.session_id FROM session s WHERE s.project_id = ?1
  AND EXISTS (SELECT 1 FROM turn INDEXED BY turn_newest WHERE turn.host = s.host AND turn.session_id = s.session_id AND turn.closed_ms IS NOT NULL)
  ORDER BY s.last_seen_ms DESC, s.host, s.session_id LIMIT ?2";
/// (a) restricted to the receiving worktree inside the probe: NOT used, kept to show that this form is not bounded.
const SQL_A_WT: &str = "SELECT s.host, s.session_id FROM
    (SELECT host, session_id, last_seen_ms FROM session WHERE project_id = ?1 ORDER BY last_seen_ms DESC, host, session_id LIMIT -1) s
  WHERE EXISTS (SELECT 1 FROM turn INDEXED BY turn_newest WHERE turn.host = s.host AND turn.session_id = s.session_id AND turn.closed_ms IS NOT NULL AND turn.worktree_id = ?3)
  LIMIT ?2";
/// (b) One source: its newest closed turns by the index, scalar columns and the text length only (octet_length of a TEXT value needs no
/// decoding), at most the bound of 20 rows. 20 rows back mean the bound was reached; a 21st row is never read.
const SQL_B: &str = "SELECT turn, closed_ms, worktree_id, quiet, malformed, close_end,
    COALESCE(octet_length(prompt), 0) + COALESCE(octet_length(answer), 0)
  FROM turn INDEXED BY turn_newest WHERE host = ?1 AND session_id = ?2 AND closed_ms IS NOT NULL ORDER BY turn DESC LIMIT 20";
/// (c) The text of one chosen turn, by primary key.
const SQL_C: &str = "SELECT prompt, answer FROM turn WHERE host = ?1 AND session_id = ?2 AND turn = ?3";
/// (d) The cursor columns of one source, by primary key (the stored path is the source binding the evidence is compared with); the
/// exclusion mark is `exclusion::is_marked` (one `meta` primary-key lookup).
const SQL_D: &str = "SELECT transcript_path, summary_offset, hold_reason IS NOT NULL FROM session WHERE host = ?1 AND session_id = ?2";
const SQL_D_META: &str = "SELECT 1 FROM meta WHERE k = ?1";

// ---- seeding ----

#[derive(Clone, Copy)]
enum Prof {
    Small,
    Typical,
    Max,
}

fn ascii(n: usize, seed: usize) -> String {
    const W: [&str; 12] = ["plan", "table", "index", "check", "scope", "write", "bound", "read", "delta", "turn", "start", "hook"];
    let (mut s, mut i) = (String::with_capacity(n + 8), seed);
    while s.len() < n {
        s.push_str(W[i % 12]);
        s.push(' ');
        i += 7 + seed % 5;
    }
    s.truncate(n);
    s
}

fn hangul(n: usize, seed: usize) -> String {
    (0..n).map(|i| char::from_u32(0xAC00 + ((i * 31 + seed * 17) % 2000) as u32).unwrap()).collect()
}

/// Prompt and answer: small (a few words), typical (300 ASCII characters and 800 Hangul characters) or at the capture limit of
/// 2,000 characters each, in Hangul (three bytes each, the worst row size).
fn texts(p: Prof, seed: usize) -> (String, String) {
    match p {
        Prof::Small => (ascii(60, seed), ascii(100, seed + 1)),
        Prof::Typical => (ascii(300, seed), hangul(800, seed)),
        Prof::Max => (hangul(2000, seed), hangul(2000, seed + 1)),
    }
}

struct Seed<'t> {
    s: rusqlite::Statement<'t>,
    t: rusqlite::Statement<'t>,
    next: i64,
    sessions: usize,
    turns: usize,
    src: PathBuf,
}

/// The synthetic transcript path of a session: one tiny file per source that the hook can reach is created under the test folder.
fn src_path(src: &Path, sid: &str) -> String {
    src.join(format!("{sid}.jsonl")).to_string_lossy().into_owned()
}

impl<'t> Seed<'t> {
    fn new(tx: &'t Transaction, first_turn: i64, src: &Path) -> Seed<'t> {
        let s = tx
            .prepare(
                "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path, summary_offset, hold_reason)
                 VALUES ('codex', ?1, ?2, ?3, 'x', ?4, ?4, 0, 1, ?7, ?5, ?6)",
            )
            .unwrap();
        let t = tx
            .prepare(
                "INSERT INTO turn(host, session_id, turn, rid, prompt, prompt_spans, answer, answer_spans, quiet, captured_ms, closed_ms, version,
                   worktree_id, close_gen, close_end, stop_worktree, malformed)
                 VALUES ('codex', ?1, ?2, NULL, ?3, '[[0,1]]', ?4, '[[0,1]]', ?9, ?5, ?6, 1, ?7, 1, ?8, ?7, 0)",
            )
            .unwrap();
        Seed { s, t, next: first_turn, sessions: 0, turns: 0, src: src.to_path_buf() }
    }

    /// `judged`: the stored cursor covers every turn of the source (the evidence is a separate matter, see `Judged`); `held`: a policy hold is recorded.
    fn session(&mut self, project: &str, wt: &str, sid: &str, last_seen: i64, judged: bool, held: bool) {
        self.sessions += 1;
        let off: i64 = if judged { 1_000_000_000_000 } else { 0 };
        self.s.execute(params![sid, wt, project, last_seen, off, held.then_some("held"), src_path(&self.src, sid)]).unwrap();
    }

    fn turn(&mut self, sid: &str, wt: &str, closed: i64, p: Prof, quiet: bool) {
        let n = self.next;
        self.next += 1;
        self.turns += 1;
        let (pr, an) = texts(p, n as usize);
        self.t.execute(params![sid, n, pr, an, closed - 1000, closed, wt, 1000 + n * 10, quiet]).unwrap();
    }
}

struct Shape {
    name: &'static str,
    project: String,
    wt: String,
}

fn shape(name: &'static str, project: &str, wt: &str) -> Shape {
    Shape { name, project: project.into(), wt: wt.into() }
}

/// The shapes. `base` is the receiving project: `n` sessions over two worktrees (a third, then two thirds of them in the other one),
/// 1 to 8 closed unfolded turns each, a seventh unjudged, an eleventh held, a tenth at the largest row size when `heavy`.
/// `sparse` is the steady state in which nearly every session is folded: `n` sessions of one project and unfolded turns only in the
/// 10 oldest (the candidate read walks every session). `full` adds the other worst shapes at their fixed size.
fn seed_shapes(tx: &Transaction, now: i64, n: usize, heavy: bool, full: bool, base: (&str, &str, &str), src: &Path) -> Vec<Shape> {
    let first: i64 = policy::next_seq(tx).unwrap() + 1_000_000;
    let mut sd = Seed::new(tx, first, src);
    let mut shapes = vec![shape("base", base.0, base.1), shape("sparse", "sparse", "wsp")];
    for i in 0..n {
        let sid = format!("b{i:05}");
        let wt = if i % 3 == 2 { base.2 } else { base.1 };
        let last = now - (i as i64 + 1) * 60_000;
        sd.session(base.0, wt, &sid, last, i % 7 != 3, i % 11 == 5);
        let k = if heavy { i % 8 + 1 } else { i % 4 + 1 };
        let p = match (heavy, i % 10) {
            (true, 0) => Prof::Max,
            (true, _) => Prof::Typical,
            _ => Prof::Small,
        };
        for j in 0..k {
            sd.turn(&sid, wt, last - (k - 1 - j) as i64 * 5_000, p, (i + j) % 13 == 0);
        }
    }
    // the other project of the same size, so the session table holds twice the sessions of the receiving project
    for i in 0..n {
        let sid = format!("n{i:05}");
        let last = now - (i as i64 + 1) * 30_000;
        sd.session("noise", "wn", &sid, last, true, false);
        for j in 0..3 {
            sd.turn(&sid, "wn", last - (2 - j) * 5_000, Prof::Small, false);
        }
    }
    for i in 0..n {
        let sid = format!("s{i:05}");
        let last = now - (i as i64 + 1) * 60_000;
        sd.session("sparse", "wsp", &sid, last, true, false);
        if i + 10 >= n {
            for j in 0..2 {
                sd.turn(&sid, "wsp", last - (1 - j) * 5_000, Prof::Small, false);
            }
        }
    }
    if full {
        // many sessions with many unfolded turns: a paused summarizer leaves every closed turn in place
        shapes.push(shape("many", "many", "wm"));
        for i in 0..60 {
            let sid = format!("m{i:02}");
            let last = now - (i as i64 + 1) * 60_000;
            sd.session("many", "wm", &sid, last, true, false);
            for j in 0..1200 {
                sd.turn(&sid, "wm", last - (1199 - j) * 1_000, Prof::Small, false);
            }
        }
        // the receiving worktree's one older source behind 30 newer sources of another worktree
        shapes.push(shape("cross", "cross", "wa"));
        sd.session("cross", "wa", "cA", now - 10 * policy::DAY, true, false);
        for j in 0..5 {
            sd.turn("cA", "wa", now - 2 * 3_600_000 - (4 - j) * 1_000, Prof::Typical, false);
        }
        for i in 0..30 {
            let sid = format!("cB{i:02}");
            let last = now - (i as i64 + 1) * 60_000;
            sd.session("cross", "wb", &sid, last, true, false);
            for j in 0..25 {
                sd.turn(&sid, "wb", last - (24 - j) * 1_000, Prof::Typical, false);
            }
        }
        // 16 and 17 sources
        for (name, project, wt, count) in [("p16", "p16", "w16", 16), ("p17", "p17", "w17", 17)] {
            shapes.push(shape(name, project, wt));
            for i in 0..count {
                let sid = format!("{project}-q{i:02}");
                let last = now - (i as i64 + 1) * 60_000;
                sd.session(project, wt, &sid, last, true, false);
                for j in 0..3 {
                    sd.turn(&sid, wt, last - (2 - j) * 1_000, Prof::Typical, false);
                }
            }
        }
        // 20 and 21 turns of one source; and 20 newer turns of another worktree over one older turn of the receiving worktree
        for (name, project, wt, count) in [("p20", "p20", "w20", 20), ("p21", "p21", "w21", 21)] {
            shapes.push(shape(name, project, wt));
            let sid = format!("{project}-one");
            sd.session(project, wt, &sid, now - 60_000, true, false);
            for j in 0..count {
                sd.turn(&sid, wt, now - 120_000 - (count - 1 - j) * 1_000, Prof::Typical, false);
            }
        }
        shapes.push(shape("p21x", "p21x", "wa21"));
        sd.session("p21x", "wb21", "p21x-one", now - 60_000, true, false);
        for j in 0..21 {
            sd.turn("p21x-one", if j == 0 { "wa21" } else { "wb21" }, now - 120_000 - (20 - j) * 1_000, Prof::Typical, false);
        }
        // the evidence cases: eleven sources, each judged by the stored cursor, three turns each (the cases are made by `setup_evid`)
        shapes.push(shape("evid", "evid", "we"));
        for i in 0..11 {
            let sid = format!("e{i:02}");
            let last = now - (i as i64 + 1) * 60_000;
            sd.session("evid", "we", &sid, last, true, false);
            for j in 0..3 {
                sd.turn(&sid, "we", last - (2 - j) * 1_000, Prof::Typical, false);
            }
        }
        // the largest rows: 20 sources of 21 turns of 2,000 Hangul characters in each field
        shapes.push(shape("maxtext", "maxtext", "wx"));
        for i in 0..20 {
            let sid = format!("x{i:02}");
            let last = now - (i as i64 + 1) * 60_000;
            sd.session("maxtext", "wx", &sid, last, true, false);
            for j in 0..21 {
                sd.turn(&sid, "wx", last - (20 - j) * 1_000, Prof::Max, false);
            }
        }
    }
    let (sessions, turns, next) = (sd.sessions, sd.turns, sd.next);
    drop(sd);
    tx.execute("UPDATE meta SET v = ?1 WHERE k = 'next_seq'", [next.to_string()]).unwrap();
    eprintln!("P1F seeded: {sessions} sessions and {turns} turns in the shapes ({n} sessions per scaled project)");
    shapes
}

// ---- measuring ----

/// Counts the SQLite virtual-machine steps (in units of 100) of a connection while it lives.
struct Steps(Box<AtomicU64>, *mut rusqlite::ffi::sqlite3);

impl Steps {
    fn on(c: &Connection) -> Steps {
        unsafe extern "C" fn tick(arg: *mut std::ffi::c_void) -> std::ffi::c_int {
            unsafe { &*(arg as *const AtomicU64) }.fetch_add(1, Ordering::Relaxed);
            0
        }
        let n = Box::new(AtomicU64::new(0));
        let h = unsafe { c.handle() };
        unsafe { rusqlite::ffi::sqlite3_progress_handler(h, 100, Some(tick), &*n as *const AtomicU64 as *mut _) };
        Steps(n, h)
    }
    fn read(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

impl Drop for Steps {
    fn drop(&mut self) {
        unsafe { rusqlite::ffi::sqlite3_progress_handler(self.1, 0, None, std::ptr::null_mut()) };
    }
}

/// Pages this connection had to read into its cache so far.
fn misses(c: &Connection) -> i64 {
    let (mut cur, mut hi) = (0, 0);
    unsafe { rusqlite::ffi::sqlite3_db_status(c.handle(), rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS, &mut cur, &mut hi, 0) };
    i64::from(cur)
}

fn plan(c: &Connection, sql: &str, p: impl rusqlite::Params) -> String {
    let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    st.query_map(p, |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(" | ")
}

fn ms(d: Duration) -> String {
    format!("{:.2}", d.as_secs_f64() * 1000.0)
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

#[derive(Clone, Debug)]
struct T {
    host: String,
    sid: String,
    turn: i64,
    closed: i64,
    wt: String,
    quiet: bool,
    malformed: bool,
    close_end: i64,
    bytes: i64,
}

#[derive(Default, Clone)]
struct Out {
    cands: Vec<(String, String)>,
    cand_more: bool,
    /// Sources whose turns are not read: no cursor, a hold, an exclusion mark, or no current judgment evidence.
    withheld: usize,
    /// Rows of a read source that the judgment does not cover (withheld one by one, never counted or shown).
    withheld_turns: usize,
    rows: usize,
    /// Sources that returned 20 rows: the per-source bound was reached (a 21st row is never read).
    src_full: usize,
    eligible: usize,
    count: usize,
    selected: Vec<(String, i64)>,
    text_chars: usize,
    time: [Duration; 4],
    /// Of the time of (d): the memory lookup and the file recheck of the evidence.
    recheck: Duration,
    steps: [u64; 4],
    miss: [i64; 4],
}

impl Out {
    /// The count and the section are lower bounds (item 3's "N+", item 4's `recent_withheld:bound` or `:unjudged`).
    fn bound(&self) -> bool {
        self.cand_more || self.src_full > 0 || self.withheld > 0 || self.withheld_turns > 0
    }
    fn shown(&self) -> String {
        if self.count > 9 { "9+".to_string() } else { format!("{}{}", self.count, if self.bound() { "+" } else { "" }) }
    }
}

// ---- the judgment evidence of spec item 4, modelled in the fixture only ----

/// What one open and one `GetFileInformationByHandle` of a source file give: identity (volume serial and file index), length and
/// modification time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FileStat {
    id: (u32, u64),
    len: u64,
    mtime: u64,
}

fn stat(path: &str) -> Option<FileStat> {
    let f = std::fs::File::open(path).ok()?;
    let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid handle and a writable structure
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) } == 0 {
        return None;
    }
    Some(FileStat {
        id: (i.dwVolumeSerialNumber, u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow)),
        len: u64::from(i.nFileSizeHigh) << 32 | u64::from(i.nFileSizeLow),
        mtime: u64::from(i.ftLastWriteTime.dwHighDateTime) << 32 | u64::from(i.ftLastWriteTime.dwLowDateTime),
    })
}

/// The same facts read another way (std metadata: creation time as the identity, length, modification time), for the reference.
fn std_sig(path: &str) -> Option<(u64, u64, SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.creation_time(), m.len(), m.modified().ok()?))
}

#[derive(Clone)]
struct Evidence {
    /// The source binding the judgment ran on (the stored transcript path of the session).
    binding: String,
    stat: FileStat,
    sig: (u64, u64, SystemTime),
    /// The judged byte range, from the allowed start boundary on.
    judged: (u64, u64),
}

/// The daemon's memory: a plain map per source. A restart is an empty map. The allowed start boundary is kept beside it (`None`: it
/// cannot be recovered).
#[derive(Default)]
struct Judged {
    map: HashMap<(String, String), Evidence>,
    boundary: HashMap<(String, String), Option<u64>>,
}

/// The recheck of the hook: the evidence of the source exists, names the stored binding, the file still has its identity, length and
/// modification time, and the judged range starts at the allowed boundary. Gives the end of the judged range.
fn recheck(jd: &Judged, h: &str, sid: &str, path: &str) -> Option<u64> {
    let key = (h.to_string(), sid.to_string());
    let ev = jd.map.get(&key)?;
    if ev.binding != path || stat(path)? != ev.stat {
        return None;
    }
    let boundary = (*jd.boundary.get(&key)?)?;
    (ev.judged.0 <= boundary).then_some(ev.judged.1)
}

fn make_file(path: &str, sid: &str) {
    std::fs::write(path, format!("{{\"synthetic\":\"{sid}\"}}\n").repeat(3 + sid.len() % 4)).unwrap();
}

/// A current judgment of one source: from the allowed boundary 0 through far past every turn close.
fn judge(jd: &mut Judged, h: &str, sid: &str, path: &str) {
    let key = (h.to_string(), sid.to_string());
    jd.map.insert(key.clone(), Evidence { binding: path.into(), stat: stat(path).expect("the synthetic source file"), sig: std_sig(path).unwrap(), judged: (0, u64::MAX / 2) });
    jd.boundary.insert(key, Some(0));
}

/// The sources of a project that the hook can reach (its 17 newest sessions with closed turns, found by plain reads) get a synthetic
/// file and a current judgment, as the scheduler would have left them. Not part of the measured path.
fn prime(c: &Connection, with_turns: &HashSet<(String, String)>, jd: &mut Judged, project: &str) {
    let rows: Vec<(String, String, Option<String>)> = c
        .prepare("SELECT host, session_id, transcript_path FROM session WHERE project_id = ?1 ORDER BY last_seen_ms DESC, host, session_id")
        .unwrap()
        .query_map([project], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .filter(|s| with_turns.contains(&(s.0.clone(), s.1.clone())))
        .take(CANDIDATES + 1)
        .collect();
    for (h, sid, path) in rows {
        let path = path.expect("a seeded source has a stored path");
        make_file(&path, &sid);
        judge(jd, &h, &sid, &path);
    }
}

/// The evidence cases, one source each (e00 to e10, three turns each, every stored cursor covering): 0 and 10 current; 1 no evidence (a
/// restart); 2 length changed (modification time put back); 3 modification time changed; 4 identity changed (a replacement of the same
/// length and time); 5 file missing; 6 judged range starts after the allowed boundary; 7 judged range ends between the second and the
/// third turn's close; 8 binding changed; 9 allowed boundary unrecoverable.
fn setup_evid(c: &Connection, jd: &mut Judged) {
    let path_of = |sid: &str| -> String { c.query_row("SELECT transcript_path FROM session WHERE session_id = ?1", [sid], |r| r.get(0)).unwrap() };
    let sids: Vec<String> = (0..11).map(|i| format!("e{i:02}")).collect();
    for sid in &sids {
        let p = path_of(sid);
        make_file(&p, sid);
        judge(jd, "codex", sid, &p);
    }
    let key = |i: usize| ("codex".to_string(), sids[i].clone());
    jd.map.remove(&key(1));
    {
        let p = path_of(&sids[2]);
        let old = std::fs::metadata(&p).unwrap().modified().unwrap();
        let f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        std::io::Write::write_all(&mut &f, b"{\"more\":1}\n").unwrap();
        f.set_modified(old).unwrap();
    }
    {
        let p = path_of(&sids[3]);
        let old = std::fs::metadata(&p).unwrap().modified().unwrap();
        std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(old + Duration::from_secs(7)).unwrap();
    }
    {
        // the replacement is made beside the original (so its file index differs), given the original's length and modification time
        // and a later creation time, and renamed over it
        let p = path_of(&sids[4]);
        let before = stat(&p).unwrap();
        let meta = std::fs::metadata(&p).unwrap();
        let (om, oc) = (meta.modified().unwrap(), meta.created().unwrap());
        let tmp = format!("{p}.new");
        std::fs::copy(&p, &tmp).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&tmp).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(om).set_created(oc + Duration::from_secs(86_400))).unwrap();
        drop(f);
        std::fs::rename(&tmp, &p).unwrap();
        let after = stat(&p).unwrap();
        assert!(after.id != before.id && (after.len, after.mtime) == (before.len, before.mtime), "the replacement changes the identity alone: {before:?} {after:?}");
    }
    std::fs::remove_file(path_of(&sids[5])).unwrap();
    jd.map.get_mut(&key(6)).unwrap().judged.0 = 100;
    let closes: Vec<i64> = c
        .prepare("SELECT close_end FROM turn WHERE host = 'codex' AND session_id = ?1 ORDER BY turn")
        .unwrap()
        .query_map([&sids[7]], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(closes.len(), 3);
    jd.map.get_mut(&key(7)).unwrap().judged.1 = closes[1] as u64;
    jd.map.get_mut(&key(8)).unwrap().binding = "C:\\elsewhere\\other.jsonl".into();
    jd.boundary.insert(key(9), None);
}

fn shape_ok(t: &T, wt: &str, now: i64) -> bool {
    t.wt == wt && !t.quiet && !t.malformed && t.bytes > 0 && t.closed >= now - WINDOW_MS
}

/// The four reads in the order the hook runs them: (a) candidates, (d) the stored cursor and the evidence recheck of each, (b) the turn
/// rows of each source that is not withheld, then the selection in memory and (c) the text of the final turns.
fn pipeline(c: &Connection, jd: &Judged, project: &str, wt: &str, now: i64, with_steps: bool) -> Out {
    let mut o = Out::default();
    let steps = with_steps.then(|| Steps::on(c));
    let (mut t, mut m, mut s) = (Instant::now(), misses(c), 0u64);
    let end = |o: &mut Out, i: usize, t: &mut Instant, m: &mut i64, s: &mut u64| {
        o.time[i] = t.elapsed();
        let now_m = misses(c);
        o.miss[i] = now_m - *m;
        *m = now_m;
        if let Some(st) = &steps {
            o.steps[i] = st.read() - *s;
            *s = st.read();
        }
        *t = Instant::now();
    };
    // (a)
    let mut cands: Vec<(String, String)> = c
        .prepare_cached(SQL_A)
        .unwrap()
        .query_map(params![project, (CANDIDATES + 1) as i64], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    o.cand_more = cands.len() > CANDIDATES;
    cands.truncate(CANDIDATES);
    o.cands = cands.clone();
    end(&mut o, 0, &mut t, &mut m, &mut s);
    // (d): the stored cursor, then the evidence of the daemon's memory rechecked against the file
    let mut cursors: HashMap<(String, String), (i64, u64)> = HashMap::new();
    for (h, sid) in &cands {
        let (path, off, held): (Option<String>, Option<i64>, bool) =
            c.prepare_cached(SQL_D).unwrap().query_row(params![h, sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        let marked = membaton::exclusion::is_marked(c, h, sid).unwrap();
        let tr = Instant::now();
        let ev_end = path.as_deref().filter(|_| !held && !marked).and_then(|p| recheck(jd, h, sid, p));
        o.recheck += tr.elapsed();
        match ev_end {
            Some(e) => {
                cursors.insert((h.clone(), sid.clone()), (off.unwrap_or(0), e));
            }
            None => o.withheld += 1,
        }
    }
    end(&mut o, 1, &mut t, &mut m, &mut s);
    // (b): at most 20 rows of each source that is not withheld
    let mut all: Vec<T> = Vec::new();
    for (h, sid) in &cands {
        let Some(&(off, ev_end)) = cursors.get(&(h.clone(), sid.clone())) else { continue };
        let rows: Vec<T> = c
            .prepare_cached(SQL_B)
            .unwrap()
            .query_map(params![h, sid], |r| {
                Ok(T { host: h.clone(), sid: sid.clone(), turn: r.get(0)?, closed: r.get(1)?, wt: r.get(2)?, quiet: r.get(3)?, malformed: r.get(4)?, close_end: r.get(5)?, bytes: r.get(6)? })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        o.rows += rows.len();
        if rows.len() >= PER_SOURCE {
            o.src_full += 1;
        }
        for t in rows {
            if !shape_ok(&t, wt, now) {
                continue;
            }
            // judged: the stored cursor and the evidence both reach this turn's close
            if t.close_end > off || t.close_end as u64 > ev_end {
                o.withheld_turns += 1;
                continue;
            }
            all.push(t);
        }
    }
    end(&mut o, 2, &mut t, &mut m, &mut s);
    o.eligible = all.len();
    // the count of the document's head line compares no times (0028 spec 4): every eligible turn counts
    o.count = all.len();
    all.sort_by(|a, b| b.closed.cmp(&a.closed).then_with(|| a.host.cmp(&b.host)).then_with(|| a.sid.cmp(&b.sid)).then_with(|| a.turn.cmp(&b.turn)));
    all.truncate(SELECTED);
    // (c)
    for t in &all {
        let (p, a): (Option<String>, Option<String>) =
            c.prepare_cached(SQL_C).unwrap().query_row(params![t.host, t.sid, t.turn], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        o.text_chars += p.map_or(0, |s| s.chars().count()) + a.map_or(0, |s| s.chars().count());
        o.selected.push((t.sid.clone(), t.turn));
    }
    end(&mut o, 3, &mut t, &mut m, &mut s);
    o
}

/// A session as the reference reads it: host, id, stored path, hold, stored cursor.
type RefSession = (String, String, Option<String>, bool, Option<i64>);

/// What the unbounded reference finds.
struct Ref {
    selected: Vec<(String, i64)>,
    eligible: usize,
    count: usize,
    bound: bool,
}

/// The same result by reads written differently: the sessions with any closed turn found by one scan of the turn table, each source's
/// closed turns by its primary key (all of them, no `INDEXED BY`, the bound of 20 applied in memory and reached when 20 or more exist),
/// and the judgment by its own rules: the evidence compared with std metadata (creation time, length, modification time) and the
/// boundary map, not the handle information and not `recheck`.
fn reference(c: &Connection, jd: &Judged, with_turns: &HashSet<(String, String)>, project: &str, wt: &str, now: i64) -> Ref {
    let mut sessions: Vec<RefSession> = c
        .prepare("SELECT host, session_id, transcript_path, hold_reason IS NOT NULL, summary_offset FROM session WHERE project_id = ?1 ORDER BY last_seen_ms DESC, host, session_id")
        .unwrap()
        .query_map([project], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, bool>(3)?, r.get::<_, Option<i64>>(4)?)))
        .unwrap()
        .map(Result::unwrap)
        .filter(|s| with_turns.contains(&(s.0.clone(), s.1.clone())))
        .collect();
    let mut bound = sessions.len() > CANDIDATES;
    sessions.truncate(CANDIDATES);
    let current = |h: &str, sid: &str, path: &str| -> Option<u64> {
        let ev = jd.map.get(&(h.to_string(), sid.to_string()))?;
        if ev.binding != path || std_sig(path)? != ev.sig {
            return None;
        }
        match jd.boundary.get(&(h.to_string(), sid.to_string())) {
            Some(Some(b)) if ev.judged.0 <= *b => Some(ev.judged.1),
            _ => None,
        }
    };
    let mut all: Vec<T> = Vec::new();
    for (h, sid, path, held, off) in sessions {
        let marked = membaton::exclusion::is_marked(c, &h, &sid).unwrap();
        let end = match (&path, held || marked) {
            (Some(p), false) => current(&h, &sid, p),
            _ => None,
        };
        let Some(end) = end else {
            bound = true;
            continue;
        };
        let rows: Vec<T> = c
            .prepare("SELECT turn, closed_ms, worktree_id, quiet, malformed, close_end, length(CAST(prompt AS BLOB)) + length(CAST(answer AS BLOB)) FROM turn WHERE host = ?1 AND session_id = ?2 AND closed_ms IS NOT NULL ORDER BY turn DESC")
            .unwrap()
            .query_map(params![h, sid], |r| {
                Ok(T { host: h.clone(), sid: sid.clone(), turn: r.get(0)?, closed: r.get(1)?, wt: r.get(2)?, quiet: r.get(3)?, malformed: r.get(4)?, close_end: r.get(5)?, bytes: r.get::<_, Option<i64>>(6)?.unwrap_or(0) })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        bound |= rows.len() >= PER_SOURCE;
        for t in rows.into_iter().take(PER_SOURCE) {
            let usable = t.wt == wt && !t.quiet && !t.malformed && t.bytes != 0 && t.closed + WINDOW_MS >= now;
            if !usable {
                continue;
            }
            if t.close_end <= off.unwrap_or(0) && (t.close_end as u64) <= end {
                all.push(t);
            } else {
                bound = true;
            }
        }
    }
    let eligible = all.len();
    let count = all.len();
    all.sort_by(|a, b| b.closed.cmp(&a.closed).then_with(|| a.host.cmp(&b.host)).then_with(|| a.sid.cmp(&b.sid)).then_with(|| a.turn.cmp(&b.turn)));
    Ref { selected: all.into_iter().take(SELECTED).map(|t| (t.sid, t.turn)).collect(), eligible, count, bound }
}

fn print_plans(label: &str, c: &Connection, project: &str, wt: &str) {
    let cands: Vec<(String, String)> = c
        .prepare(SQL_A)
        .unwrap()
        .query_map(params![project, 17i64], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let (h, sid) = cands.first().cloned().unwrap_or(("codex".into(), "none".into()));
    let key = "summary_excl_example";
    let ps: [(&str, String); 7] = [
        ("a  sorted sessions then probe", plan(c, SQL_A, params![project, 17i64])),
        ("a' flat probe then sort", plan(c, SQL_A_FLAT, params![project, 17i64])),
        ("a'' worktree inside the probe (not used)", plan(c, SQL_A_WT, params![project, 17i64, wt])),
        ("b  turn rows of one source", plan(c, SQL_B, params![h, sid])),
        ("c  text by primary key", plan(c, SQL_C, params![h, sid, 1i64])),
        ("d  cursor columns by primary key", plan(c, SQL_D, params![h, sid])),
        ("d  exclusion mark by primary key", plan(c, SQL_D_META, params![key])),
    ];
    for (name, p) in &ps {
        eprintln!("P1F plan [{label}] {name}: {p}");
    }
}

fn run_shape(label: &str, c: &Connection, jd: &Judged, path: &Path, sh: &Shape, now: i64, with_turns: &HashSet<(String, String)>) -> Out {
    let first = pipeline(c, jd, &sh.project, &sh.wt, now, false);
    let mut runs: Vec<Out> = (0..WARM_RUNS).map(|_| pipeline(c, jd, &sh.project, &sh.wt, now, false)).collect();
    let steps = pipeline(c, jd, &sh.project, &sh.wt, now, true);
    // a connection that has read nothing: pages read from the file for each phase
    let cold = {
        let cc = Connection::open(path).unwrap();
        pipeline(&cc, jd, &sh.project, &sh.wt, now, false)
    };
    let med: Vec<Duration> = (0..4).map(|i| median(runs.iter().map(|r| r.time[i]).collect())).collect();
    let recheck_med = median(runs.iter().map(|r| r.recheck).collect());
    let total = median(runs.iter().map(|r| r.time.iter().sum::<Duration>()).collect());
    runs.sort_by_key(|r| r.time.iter().sum::<Duration>());
    let worst = runs.last().unwrap().time.iter().sum::<Duration>();
    let o = &first;
    eprintln!(
        "P1F [{label}] {:8} cands={} more={} withheld={} withheld_turns={} rows={} src20={} eligible={} count={} selected={} text_chars={} | warm median ms a={} d={} (evidence recheck {}) b={} c={} total={} (worst {}) first={} | steps/100 a={} d={} b={} c={} | cold pages a={} d={} b={} c={}",
        sh.name,
        o.cands.len(),
        o.cand_more,
        o.withheld,
        o.withheld_turns,
        o.rows,
        o.src_full,
        o.eligible,
        o.shown(),
        o.selected.len(),
        o.text_chars,
        ms(med[0]),
        ms(med[1]),
        ms(recheck_med),
        ms(med[2]),
        ms(med[3]),
        ms(total),
        ms(worst),
        ms(first.time.iter().sum()),
        steps.steps[0],
        steps.steps[1],
        steps.steps[2],
        steps.steps[3],
        cold.miss[0],
        cold.miss[1],
        cold.miss[2],
        cold.miss[3],
    );
    assert!(o.rows <= o.cands.len() * PER_SOURCE, "{}: {} rows read for {} sources (at most 20 each)", sh.name, o.rows, o.cands.len());
    assert_eq!((cold.selected.clone(), cold.rows), (o.selected.clone(), o.rows), "{} cold and warm agree", sh.name);
    let r = reference(c, jd, with_turns, &sh.project, &sh.wt, now);
    assert_eq!(o.selected, r.selected, "{}: the bounded reads choose what the unbounded reference chooses", sh.name);
    assert_eq!((o.eligible, o.count, o.bound()), (r.eligible, r.count, r.bound), "{}: eligible turns, count and bound agree with the reference", sh.name);
    let mut o = first;
    o.time = [med[0], med[1], med[2], med[3]];
    o.recheck = recheck_med;
    o.steps = steps.steps;
    o.miss = cold.miss;
    o
}

/// What every prompt and session-start hook already runs in the capture transaction (src/summarizer/mod.rs, the handoff mark): an
/// UPDATE by `worktree_id` over the session table, which had no index for it before schema 16. Its plan and time are the existing cost that the candidate
/// read (a) is compared with. It changes no row here (no session of this database is pending).
fn precedent(label: &str, c: &Connection, wt: &str) {
    const SQL: &str = "UPDATE session SET handoff=1 WHERE worktree_id=?3 AND NOT (host=?1 AND session_id=?2) AND turn_open=0 AND pending_ms IS NOT NULL";
    let p = plan(c, SQL, params!["codex", "none", wt]);
    let mut ds = Vec::new();
    let mut changed = 0;
    for _ in 0..WARM_RUNS {
        let t = Instant::now();
        changed = c.execute(SQL, params!["codex", "none", wt]).unwrap();
        ds.push(t.elapsed());
    }
    eprintln!("P1F existing hook statement [{label}] handoff mark: plan {p}; median {} ms, {changed} rows changed", ms(median(ds)));
}

fn all_with_turns(c: &Connection) -> HashSet<(String, String)> {
    c.prepare("SELECT DISTINCT host, session_id FROM turn WHERE closed_ms IS NOT NULL NOT INDEXED")
        .or_else(|_| c.prepare("SELECT DISTINCT host, session_id FROM turn WHERE closed_ms IS NOT NULL"))
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Whether reading only the scalar columns pages in the text of the rows: the same 16 sources of the largest rows on a connection that
/// has read nothing, with the statements below.
fn text_proof(path: &Path, project: &str) {
    let cands: Vec<(String, String)> = {
        let c = Connection::open(path).unwrap();
        c.prepare(SQL_A).unwrap().query_map(params![project, 16i64], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let variants: [(&str, &str); 5] = [
        ("index entries only (covering)", "SELECT turn FROM turn INDEXED BY turn_newest WHERE host = ?1 AND session_id = ?2 AND closed_ms IS NOT NULL ORDER BY turn DESC LIMIT 20"),
        ("b as designed (octet_length, scalar columns)", SQL_B),
        ("b with the scalar columns alone", "SELECT turn, closed_ms, worktree_id, quiet, malformed, close_end FROM turn INDEXED BY turn_newest WHERE host = ?1 AND session_id = ?2 AND closed_ms IS NOT NULL ORDER BY turn DESC LIMIT 20"),
        ("b with length() of the text", "SELECT turn, closed_ms, worktree_id, quiet, malformed, close_end, length(prompt) + length(answer) FROM turn INDEXED BY turn_newest WHERE host = ?1 AND session_id = ?2 AND closed_ms IS NOT NULL ORDER BY turn DESC LIMIT 20"),
        ("b with the text itself", "SELECT turn, closed_ms, worktree_id, quiet, malformed, close_end, prompt, answer FROM turn INDEXED BY turn_newest WHERE host = ?1 AND session_id = ?2 AND closed_ms IS NOT NULL ORDER BY turn DESC LIMIT 20"),
    ];
    for (name, sql) in variants {
        let c = Connection::open(path).unwrap();
        let (t, mut rows) = (Instant::now(), 0usize);
        for (h, sid) in &cands {
            let mut st = c.prepare(sql).unwrap();
            let mut q = st.query(params![h, sid]).unwrap();
            while let Some(r) = q.next().unwrap() {
                rows += 1;
                // touch every column so a lazy read is not skipped
                for i in 0..r.as_ref().column_count() {
                    let _ = r.get_ref(i).unwrap();
                }
            }
        }
        eprintln!("P1F text proof [{project}] {name}: {rows} rows, {} pages read, {} ms on a connection with an empty cache", misses(&c), ms(t.elapsed()));
    }
}

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

fn session_row(c: &Connection, sid: &str) -> (String, String) {
    c.query_row("SELECT project_id, worktree_id FROM session WHERE session_id = ?1", [sid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

#[test]
#[ignore = "0026 P1 feasibility run, minutes in a debug build: cargo test --test recent_turns_feasibility -- --ignored --nocapture"]
fn item_5_reads_are_bounded_on_the_product_schema_and_fit_the_hook_budgets() {
    let t_all = Instant::now();
    let home = TempDir::new("p1feas");
    let (_repo_dir, r) = repo("p1feas");
    let s = Settings::default();
    let core = Core::open(home.path(), "t".repeat(64), s.clone(), loaded_git("git"), home.path().join("user")).unwrap();
    let db_path = home.path().join("membaton.db");
    let cwd = r.to_string_lossy().to_string();
    let req = |sid: &str, ev: &str| HookRequest {
        host: "codex".into(),
        event: ev.into(),
        session_id: sid.into(),
        cwd: cwd.clone(),
        source: (ev == "session-start").then(|| "startup".into()),
        ..HookRequest::default()
    };
    let hook = |sid: &str, ev: &str| -> (Duration, usize) {
        let t = Instant::now();
        let resp = core.hook(Host::Codex, &req(sid, ev));
        let d = t.elapsed();
        assert!(resp.log.is_none(), "{ev} by {sid}: {:?}", resp.log);
        (d, resp.output.chars().count())
    };

    // ---- the receiving project: ten sessions registered before the memory rows exist (their prompt then has a delta) ----
    for i in 0..10 {
        hook(&format!("ma{i:02}"), "session-start");
    }
    let (project, w1) = session_row(&core.conn(), "ma00");
    let w2 = "w2-base".to_string();
    let now = policy::wall_ms();

    // memory of the project: the old checkpoint rows that stay in a migrated database (1,500 per worktree, seeded as rows: nothing writes one any
    // more), one live handoff document per worktree written by another session (so a prompt of the receiving sessions has a document delta and
    // a start reads the document), and 1,000 decisions
    {
        let mut c = core.conn();
        let tx = c.transaction().unwrap();
        for (wi, wt) in [&w1, &w2].into_iter().enumerate() {
            for i in 0..1_500 {
                let goal = format!("w{wi} {i:05} feasibility goal");
                let (changed, open, next) = (["changed a file"], ["open work item"], ["next step"]);
                let l = Legacy { changed: &changed, why: "a plain reason", open: &open, next: &next, worktree: wt, project: &project, ..Legacy::new("fx", &goal, &[]) };
                l.seed(&tx, now - 1_000 * (3_000 - i as i64));
            }
            let who = Who { actor: Actor::Agent, host: "codex", session: Some("fx") };
            let goal = format!("w{wi} feasibility document goal");
            let e = Edit { goal: Some(&goal), add: vec![(Section::Changed, "changed a file"), (Section::Open, "open work item"), (Section::Next, "next step")], remove: vec![], event_id: None };
            let ctx = Ctx { token: None, language: None, retention_ms: 30 * policy::DAY };
            let out = handoff::edit_in(&tx, &project, wt, &who, &e, &ctx, now).unwrap();
            assert!(matches!(out.outcome, handoff::Outcome::Applied { .. }), "{goal}: {:?}", out.outcome);
        }
        for i in 0..1_000 {
            let seq = policy::next_seq(&tx).unwrap();
            insert_decision(&tx, &project, seq, &format!("feas-{i:04}"), &format!("decision {i:04} of the feasibility run"), "body", now + 30 * policy::DAY);
        }
        tx.commit().unwrap();
    }

    // ---- the shapes at the load-test size (3,000 sessions of the receiving project, as 0020 P8) ----
    let src = home.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let shapes = {
        let mut c = core.conn();
        let tx = c.transaction().unwrap();
        let sh = seed_shapes(&tx, now, 3_000, true, true, (&project, &w1, &w2), &src);
        tx.commit().unwrap();
        sh
    };
    let sizes = {
        let c = core.conn();
        let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
        format!(
            "{} sessions, {} turns, {} memory rows, {} documents, page size {}, {} pages",
            n("SELECT count(*) FROM session"),
            n("SELECT count(*) FROM turn"),
            n("SELECT count(*) FROM memory"),
            n("SELECT count(*) FROM handoff"),
            n("PRAGMA page_size"),
            n("PRAGMA page_count")
        )
    };
    eprintln!("P1F load database: {sizes}; schema {}", membaton::db::SCHEMA_VERSION);
    assert_eq!(membaton::db::SCHEMA_VERSION, "16", "the proof read bounds hold on schema 16: the columns it adds to the tables the reads use are read by none of them");
    {
        let c = core.conn();
        print_plans("load, statistics as left by the open", &c, &project, &w1);
        membaton::db::refresh_stats(&c).unwrap();
        c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").ok();
        print_plans("load, after ANALYZE (the tick's refresh)", &c, &project, &w1);
        // the structure the bounds rest on
        let (h, sid) = ("codex".to_string(), "b00000".to_string());
        let pa = plan(&c, SQL_A, params![&project, 17i64]);
        assert!(pa.contains("turn_newest") && !pa.contains("SCAN turn"), "a: {pa}");
        let pb = plan(&c, SQL_B, params![h, sid]);
        assert!(pb.contains("SEARCH turn USING INDEX turn_newest (host=? AND session_id=?)") && !pb.contains("TEMP B-TREE") && !pb.contains("SCAN"), "b: {pb}");
        let pc = plan(&c, SQL_C, params![h, sid, 1i64]);
        assert!(pc.contains("SEARCH turn USING INDEX sqlite_autoindex_turn_1"), "c: {pc}");
        let pd = plan(&c, SQL_D, params![h, sid]);
        assert!(pd.contains("SEARCH session USING INDEX sqlite_autoindex_session_1"), "d: {pd}");
        let pm = plan(&c, SQL_D_META, params!["x"]);
        assert!(pm.contains("SEARCH meta USING COVERING INDEX sqlite_autoindex_meta_1"), "d meta: {pm}");
        eprintln!("P1F candidate read scans the session table: {}", pa.contains("SCAN"));
    }

    // ---- every shape: results against the reference, timings, steps, pages ----
    let conn = core.conn();
    let with_turns = all_with_turns(&conn);
    // the daemon's memory as the scheduler leaves it: a current judgment of every source the hook can reach, and the evidence cases
    let mut jd = Judged::default();
    for sh in shapes.iter().filter(|s| s.name != "evid") {
        prime(&conn, &with_turns, &mut jd, &sh.project);
    }
    setup_evid(&conn, &mut jd);
    let mut outs: HashMap<&str, Out> = HashMap::new();
    for sh in &shapes {
        let o = run_shape("load", &conn, &jd, &db_path, sh, now, &with_turns);
        outs.insert(sh.name, o);
    }
    let get = |n: &str| outs.get(n).unwrap();
    // 16 against 17 sources: both read 16, only the second knows the bound left one out
    assert_eq!((get("p16").cands.len(), get("p16").cand_more), (16, false));
    assert_eq!((get("p17").cands.len(), get("p17").cand_more), (16, true));
    // 20 against 21 turns of one source: never more than 20 rows read; 20 rows back flag the bound (so 20 and 21 turns look the same,
    // by design: a 21st row is not read to tell them apart)
    assert_eq!((get("p20").rows, get("p20").src_full, get("p20").eligible, get("p20").bound()), (20, 1, 20, true));
    assert_eq!((get("p21").rows, get("p21").src_full, get("p21").eligible, get("p21").bound()), (20, 1, 20, true));
    // 20 newer turns of another worktree over one older turn of the receiving one: the older turn is not read, nothing is eligible, and
    // the count is marked as a lower bound
    assert_eq!((get("p21x").rows, get("p21x").src_full, get("p21x").eligible, get("p21x").bound()), (20, 1, 0, true));
    assert_eq!(get("p21x").shown(), "0+");
    // candidates filled by another worktree's sources: the bound never widens the scope, it only reports itself
    assert_eq!((get("cross").cands.len(), get("cross").cand_more, get("cross").eligible, get("cross").selected.len()), (16, true, 0, 0));
    assert!(get("cross").cands.iter().all(|c| c.1.starts_with("cB")));
    // many unfolded turns: 16 sources, 20 rows each, never the 1,200
    assert_eq!((get("many").cands.len(), get("many").rows, get("many").src_full), (16, 16 * 20, 16));
    // the sparse steady state: the 10 sources with turns are found among every session of the project
    assert_eq!((get("sparse").cands.len(), get("sparse").cand_more), (10, false));
    assert_eq!(get("base").cands.len(), 16);
    assert_eq!(get("base").selected.len(), 3);
    assert_eq!((get("maxtext").rows, get("maxtext").src_full), (16 * 20, 16));
    for sh in &shapes {
        assert!(get(sh.name).rows <= get(sh.name).cands.len() * 20, "{}: at most 20 rows per source", sh.name);
    }
    // the evidence cases (the stored cursor of every source covers its turns; only the evidence differs)
    {
        let ev = get("evid");
        // current: e00 and e10 whole, e07 for its first two turns; withheld sources: no evidence (restart), length, modification time,
        // identity, missing file, range start after the boundary, binding, unrecoverable boundary
        assert_eq!((ev.cands.len(), ev.withheld), (11, 8), "e01 to e06, e08 and e09 withheld");
        assert_eq!(ev.rows, 9, "the turn rows of a withheld source are not read: e00, e07 and e10 only");
        assert_eq!((ev.withheld_turns, ev.eligible, ev.count), (1, 8, 8), "e07's third turn is beyond the judged range and is neither counted nor shown");
        assert!(ev.bound() && ev.shown() == "8+", "the count is a lower bound: {}", ev.shown());
        let last_e07: i64 = conn.query_row("SELECT max(turn) FROM turn WHERE session_id = 'e07'", [], |r| r.get(0)).unwrap();
        assert!(ev.selected.iter().all(|(s, n)| ["e00", "e07", "e10"].contains(&s.as_str()) && !(s == "e07" && *n == last_e07)), "{:?}", ev.selected);
        assert_eq!(ev.selected.len(), 3);
        // the text read is the text of the three selected turns and nothing else
        assert_eq!(ev.text_chars, 3 * (300 + 800));
        // the same source before and after each damage: the case alone decides
        let only = |ids: &[&str]| -> Vec<String> { ids.iter().map(|s| s.to_string()).collect() };
        let mut saw: Vec<String> = ev.cands.iter().map(|c| c.1.clone()).collect();
        saw.sort();
        assert_eq!(saw, only(&["e00", "e01", "e02", "e03", "e04", "e05", "e06", "e07", "e08", "e09", "e10"]));
    }
    // a daemon restart: the map is empty, every stored cursor stands without evidence, so every source is withheld, with no turn row read,
    // no text and a count of zero that is marked as a lower bound; judged again, the same selection returns
    for name in ["base", "evid", "p16"] {
        let sh = shapes.iter().find(|s| s.name == name).unwrap();
        let before = get(name);
        let empty = Judged::default();
        let after = pipeline(&conn, &empty, &sh.project, &sh.wt, now, false);
        assert_eq!((after.rows, after.eligible, after.count, after.selected.len(), after.text_chars), (0, 0, 0, 0, 0), "{name}: restart");
        assert_eq!(after.withheld, after.cands.len(), "{name}: every candidate withheld");
        assert!(after.bound() && after.shown() == "0+", "{name}: {}", after.shown());
        let mut again = Judged::default();
        prime(&conn, &with_turns, &mut again, &sh.project);
        if name == "evid" {
            setup_evid(&conn, &mut again);
        }
        let back = pipeline(&conn, &again, &sh.project, &sh.wt, now, false);
        assert_eq!(back.selected, before.selected, "{name}: judged again, the same turns");
    }
    // the worktree-restricted form of (a), for comparison: the receiving worktree's one source is found, at the cost of walking the rows
    for (name, wt) in [("cross", "wa"), ("many", "wZ")] {
        let sh = shapes.iter().find(|s| s.name == name).unwrap();
        let mut ds = Vec::new();
        let mut found = 0;
        let st = Steps::on(&conn);
        for _ in 0..5 {
            let t = Instant::now();
            found = conn
                .prepare_cached(SQL_A_WT)
                .unwrap()
                .query_map(params![sh.project, 17i64, wt], |r| r.get::<_, String>(1))
                .unwrap()
                .count();
            ds.push(t.elapsed());
        }
        eprintln!("P1F alternative a'' (worktree inside the probe) on {name}: found {found} sources, median {} ms, {} step units per run (the bounded form reads at most 16 x 20 rows)", ms(median(ds)), st.read() / 5);
    }
    for sh in shapes.iter().filter(|s| s.name == "base" || s.name == "sparse") {
        let mut flat = Vec::new();
        let mut cnt = 0;
        for _ in 0..5 {
            let t = Instant::now();
            cnt = conn.prepare_cached(SQL_A_FLAT).unwrap().query_map(params![sh.project, 17i64], |r| r.get::<_, String>(1)).unwrap().count();
            flat.push(t.elapsed());
        }
        eprintln!("P1F alternative a' (flat probe then sort) on {}: {cnt} sources, median {} ms", sh.name, ms(median(flat)));
    }
    precedent("load", &conn, &w1);
    drop(conn);

    // ---- no text before the final three ----
    text_proof(&db_path, "maxtext");
    text_proof(&db_path, "cross");

    // ---- the start and prompt work that exists today, on the same database (daemon side, git included) ----
    let mut start = Vec::new();
    let mut start_len = 0;
    for i in 0..10 {
        let (d, n) = hook(&format!("mb{i:02}"), "session-start");
        start.push(d);
        start_len = start_len.max(n);
    }
    let (mut delta, mut delta_len) = (Vec::new(), 0);
    for i in 0..10 {
        let (d, n) = hook(&format!("ma{i:02}"), "prompt");
        delta.push(d);
        delta_len = delta_len.max(n);
    }
    let mut plain = Vec::new();
    for i in 0..10 {
        plain.push(hook(&format!("mb{i:02}"), "prompt").0);
    }
    let (start_med, delta_med, plain_med) = (median(start.clone()), median(delta.clone()), median(plain.clone()));
    let (start_max, delta_max) = (start.iter().max().copied().unwrap(), delta.iter().max().copied().unwrap());
    eprintln!(
        "P1F existing work on the load database (Core::hook, in process, git included): session-start median {} ms (max {}, output {start_len} chars), prompt with a delta median {} ms (max {}, output {delta_len} chars), prompt without median {} ms",
        ms(start_med),
        ms(start_max),
        ms(delta_med),
        ms(delta_max),
        ms(plain_med)
    );
    let base = get("base");
    let item5_start: Duration = base.time.iter().sum();
    let item5_prompt: Duration = base.time[..3].iter().sum();
    eprintln!(
        "P1F budgets: session-start 9000 ms, prompt 1500 ms (300 ms of it reserved for the ack): existing start {} ms + item 5 reads {} ms = {} ms; existing prompt {} ms + item 3 count {} ms = {} ms",
        ms(start_med),
        ms(item5_start),
        ms(start_med + item5_start),
        ms(delta_med),
        ms(item5_prompt),
        ms(delta_med + item5_prompt)
    );
    // the worst of the shapes, warm, against the prompt budget that is left once the ack is reserved
    let worst_shape = shapes.iter().map(|s| (s.name, get(s.name).time.iter().sum::<Duration>())).max_by_key(|x| x.1).unwrap();
    eprintln!("P1F slowest shape at the load size: {} {} ms", worst_shape.0, ms(worst_shape.1));
    assert!(worst_shape.1 < Duration::from_millis(1_200), "the reads of item 5 alone must leave room in the prompt budget (1,500 ms less the 300 ms ack)");
    assert!(start_med + item5_start < Duration::from_millis(9_000));

    // ---- ten times the sessions: the candidate read grows with the session table, the others do not ----
    {
        let big_home = TempDir::new("p1feasx");
        let big_path = big_home.path().join("big.db");
        let big_src = big_home.path().join("src");
        std::fs::create_dir_all(&big_src).unwrap();
        let mut c = membaton::db::open(&big_path).unwrap();
        let now = policy::wall_ms();
        policy::clock(&c, now).unwrap();
        let shapes = {
            let tx = c.transaction().unwrap();
            let sh = seed_shapes(&tx, now, 30_000, false, false, ("pbase", "w1", "w2"), &big_src);
            tx.commit().unwrap();
            sh
        };
        membaton::db::refresh_stats(&c).unwrap();
        c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").ok();
        let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
        eprintln!("P1F x10 database: {} sessions, {} turns, page size {}", n("SELECT count(*) FROM session"), n("SELECT count(*) FROM turn"), n("PRAGMA page_size"));
        print_plans("x10, after ANALYZE", &c, "pbase", "w1");
        precedent("x10", &c, "w1");
        let with_turns = all_with_turns(&c);
        let mut jd = Judged::default();
        for sh in &shapes {
            prime(&c, &with_turns, &mut jd, &sh.project);
        }
        for sh in &shapes {
            let o = run_shape("x10", &c, &jd, &big_path, sh, now, &with_turns);
            let total: Duration = o.time.iter().sum();
            assert!(total < Duration::from_millis(1_200), "{}: {} ms", sh.name, ms(total));
        }
    }
    eprintln!("P1F done in {:.1} s", t_all.elapsed().as_secs_f64());
}
