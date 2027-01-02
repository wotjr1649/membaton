//! 0091 spec 6, the killed process: a real daemon with a stub of a backend over HTTP takes hooks, writes, forgets and summaries from
//! several clients at once, is ended with TerminateProcess at least 20 times and started again on the same home, and at the end drains
//! under a clock moved past the idle interval. What was answered, what the stub saw and what the database holds are compared.
//!
//! The seed (`MEMBATON_TEST_SEED`, a number) fixes the plan: where each kill is placed, the run times before them and what the clients
//! and the stub choose. It cannot fix times: threads, processes and the daemon decide what is in flight when a kill comes, so two runs
//! of one seed are two different runs.
//!
//! The clients write in two projects. In the first nothing is forgotten, so every turn row, seen by a read or known by the mark that
//! consuming it leaves, must end in an applied summary or in two malformed answers, both as the stub answered. In the second forgets and
//! purges run, which consume waiting closed turns; there a row that is gone otherwise is excused only when it was closed and a forget or
//! purge that reaches its session can have committed while it went.
//!
//! A failed run keeps the home and the stub's record under the target folder and prints the path.
#![cfg(debug_assertions)]

use super::common::harness::*;
use super::common::m2c::{membaton as exe, run};
use super::common::*;
use membaton::daemon::{self, Home, LockState};
use membaton::{client, memcli, proc, setup, upgrade};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const SEED: u64 = 91;
/// A summary input that arrives this long after the answer of a forget was built after it: the daemon judges its rows once more right
/// before it starts curl, and a forget can commit between that look and the stub's read of the request.
const SENDING: Duration = Duration::from_secs(2);
/// The drain took up to 200 s beside a load, and under a minute without one: this limit is what finds a summarizer that stopped.
const DRAIN_LIMIT: Duration = Duration::from_secs(300);
/// The kills pause once, and the clients go on after the last one, for at most this long each, until the reached list holds what needs
/// no kill.
const WAIT_LIMIT: Duration = Duration::from_secs(90);
/// The whole run: 24 kills of about 20 s each at the slowest, the two waits, the drain, and half a minute for the start and the end checks.
const RUN_LIMIT: Duration = Duration::from_secs(24 * 20 + 2 * WAIT_LIMIT.as_secs() + DRAIN_LIMIT.as_secs() + 30);
/// How far the daemon's clock is moved for the drain: past the idle interval and every wait of the kill phase, short of a clock jump.
const AHEAD: i64 = 3 * 3_600_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
enum Place {
    Idle,
    Hook,
    Write,
    Out,
    Apply,
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
    fn sleep(&mut self, from: u64, to: u64) {
        std::thread::sleep(Duration::from_millis(from + self.below(to - from)));
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The words of the run in `text`: `qq`, five letters, `z`.
fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_lowercase()).filter(|w| w.len() == 8 && w.starts_with("qq") && w.ends_with('z')).map(String::from).collect()
}

static NEXT_WORD: AtomicUsize = AtomicUsize::new(1);

/// A word that no other text of the run holds (7919 is prime to 26, so the numbers do not meet again).
fn new_word() -> String {
    let mut n = NEXT_WORD.fetch_add(1, SeqCst) * 7919 % 11_881_376;
    let mut s = String::from("qq");
    for _ in 0..5 {
        s.push((b'a' + (n % 26) as u8) as char);
        n /= 26;
    }
    s.push('z');
    s
}

fn end_process(pid: u32) {
    let p = proc::Process::open_to_end(pid).expect("the daemon's process");
    assert!(p.end(), "the daemon's process could not be ended");
}

// ---- the stub ----

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
enum Answering {
    AtOnce,
    Late,
    Malformed,
    Never,
}

struct Got {
    at: Instant,
    answered: Option<Instant>,
    how: Answering,
    input: String,
}

#[derive(Default)]
struct StubState {
    /// Call `n` is `calls[n - 1]`; `n` is also the output token count of its answer, which the daemon's ledger keeps.
    calls: Mutex<Vec<Got>>,
    /// Calls that were read and are neither answered nor given up by the daemon.
    open: AtomicUsize,
    /// 1: end the daemon after the next request, 2: after the next answer.
    armed: AtomicU32,
    pid: AtomicU32,
    ok_only: AtomicBool,
    closed: AtomicBool,
    /// The database holds an applied summary.
    written: AtomicBool,
    /// By project: the database holds a run of it that ended in the second malformed answer.
    second: [AtomicBool; 2],
    /// The last kill is placed.
    last_kill: AtomicBool,
    /// By project: the drain has answered a first call of it malformed.
    drain_malformed: [AtomicBool; 2],
}

/// The stub's listener; dropped, it takes no more calls and waits for those it took.
struct Stub {
    addr: SocketAddr,
    state: Arc<StubState>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.state.closed.store(true, SeqCst);
        // wakes the listener
        let _ = TcpStream::connect(self.addr);
        let _ = self.thread.take().map(JoinHandle::join);
    }
}

impl StubState {
    fn fire(&self, which: u32, after: u64, done: &mpsc::Sender<()>) {
        if self.armed.compare_exchange(which, 0, SeqCst, SeqCst).is_ok() {
            std::thread::sleep(Duration::from_millis(after));
            end_process(self.pid.load(SeqCst));
            let _ = done.send(());
        }
    }
}

fn stub(seed: u64, state: Arc<StubState>, done: mpsc::Sender<()>) -> Stub {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (addr, kept) = (l.local_addr().unwrap(), state.clone());
    let thread = std::thread::spawn(move || {
        let mut calls = Vec::new();
        let mut rng = Rng::new(seed ^ 0x51);
        let mut was_never = false;
        for s in l.incoming() {
            if state.closed.load(SeqCst) {
                break;
            }
            let Ok(s) = s else { continue };
            // a connection that neither sends nor closes does not hold up the end of the run
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
            // never two in a row, so the circuit of the backend (three transient failures) stays closed
            let how = match rng.below(20) {
                0..=10 => Answering::AtOnce,
                11..=14 => Answering::Late,
                15..=17 => Answering::Malformed,
                _ if was_never => Answering::AtOnce,
                _ => Answering::Never,
            };
            was_never = how == Answering::Never;
            let how = if state.ok_only.load(SeqCst) { Answering::AtOnce } else { how };
            let (late, after_request, after_answer) = (300 + rng.below(1200), rng.below(30), rng.below(25));
            // for a call that sends the turns of an earlier malformed answer again: that answer a second time, in half of the cases
            let again = rng.below(2) == 0;
            let (state, done) = (state.clone(), done.clone());
            calls.push(std::thread::spawn(move || serve(s, (how, again), late, (after_request, after_answer), &state, &done)));
        }
        calls.into_iter().for_each(|c| drop(c.join()));
    });
    Stub { addr, state: kept, thread: Some(thread) }
}

fn read_request(s: &mut TcpStream) -> Option<Value> {
    let (mut all, mut buf) = (Vec::new(), [0u8; 8192]);
    let mut continued = false;
    loop {
        if let Some(at) = all.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&all[..at]).to_ascii_lowercase();
            let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())?;
            if all.len() >= at + 4 + len {
                return serde_json::from_slice(&all[at + 4..at + 4 + len]).ok();
            }
            if !continued && head.contains("expect: 100-continue") {
                continued = true;
                s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").ok()?;
            }
        }
        let n = s.read(&mut buf).ok().filter(|&n| n > 0)?;
        all.extend_from_slice(&buf[..n]);
    }
}

fn serve(mut s: TcpStream, (mut how, again): (Answering, bool), late: u64, delays: (u64, u64), state: &StubState, done: &mpsc::Sender<()>) {
    let Some(body) = read_request(&mut s) else { return };
    let input = body["messages"][0]["content"].as_str().unwrap_or_default().to_string();
    let n = {
        let mut calls = lock(&state.calls);
        // so that two malformed answers to the same turns, which consume them, are met in every run
        let turns = words(part(&input, "turns"));
        // while kills are placed, which are to meet usable answers, half of the calls that send the turns of an earlier malformed
        // answer again answer them so again. The drain sends every row that waits, again after a malformed answer, and no kill meets
        // it: there, a project that has no second one stored gets a first call, and the calls that send such turns again, malformed.
        // Beside a load that is its only sure way, as a unit is sent again only after every other session that waits.
        if !turns.is_empty() {
            let project = usize::from(part(&input, "turns").contains("vineyard"));
            let sent_before = calls.iter().any(|c| c.how == Answering::Malformed && words(part(&c.input, "turns")) == turns);
            let malformed = if state.ok_only.load(SeqCst) {
                !state.second[project].load(SeqCst) && (sent_before || !state.drain_malformed[project].swap(true, SeqCst))
            } else {
                again && sent_before
            };
            if malformed {
                how = Answering::Malformed;
            }
        }
        calls.push(Got { at: Instant::now(), answered: None, how, input });
        calls.len()
    };
    state.open.fetch_add(1, SeqCst);
    state.fire(1, delays.0, done);
    if how == Answering::Never {
        // until curl gives up or the daemon is gone
        let mut buf = [0u8; 64];
        while s.read(&mut buf).is_ok_and(|n| n > 0) {}
    } else {
        if how == Answering::Late {
            std::thread::sleep(Duration::from_millis(late));
        }
        let text = if how == Answering::Malformed {
            "not json".to_string()
        } else {
            json!({"_rules": [{"quote": "", "state": "turn"}], "skip": false, "goal": "", "goal_done": false, "add": {"changed": [format!("summary {}", new_word())], "agreed": [], "tried": [], "open": [], "next": []},
                   "remove": [], "conflicts": [], "items": [], "work": -1})
            .to_string()
        };
        let reply = json!({"type": "message", "content": [{"type": "text", "text": text}], "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": n}}).to_string();
        let sent = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes()).and_then(|_| s.flush());
        if sent.is_ok() {
            lock(&state.calls)[n - 1].answered = Some(Instant::now());
        }
        drop(s);
        state.fire(2, delays.1, done);
    }
    state.open.fetch_sub(1, SeqCst);
}

// ---- the ledger of the clients ----

struct Written {
    id: i64,
    word: String,
    project: usize,
}

struct Entry {
    word: String,
    sent: Instant,
    project: usize,
    /// The word of the item that the entry records.
    records: Option<String>,
    /// A later edit that names its id was sent.
    removed: bool,
}

/// A forget or a purge that was sent; `answered` once the client knows that it committed. It can have committed at any time between
/// `sent` and `ended`.
struct Taking {
    sent: Instant,
    ended: Instant,
    answered: Option<Instant>,
    purge: bool,
    words: Vec<String>,
}

#[derive(Default)]
struct Ledger {
    written: Vec<Written>,
    entries: Vec<Entry>,
    taking: Vec<Taking>,
    /// Words of items that a forget or purge was sent for, and of items that an edit is recording right now: neither is chosen again.
    targeted: HashSet<String>,
    recording: HashSet<String>,
    /// The revision that each answered `handoff_edit` made, with its session.
    revisions: Vec<(String, i64)>,
    refused: BTreeMap<String, usize>,
    unanswered: usize,
    answered: usize,
}

impl Ledger {
    /// The words that an answered forget or purge took before `at`.
    fn gone_before(&self, at: Instant) -> HashSet<&str> {
        self.taking.iter().filter(|t| t.answered.is_some_and(|a| a < at)).flat_map(|t| t.words.iter().map(String::as_str)).collect()
    }

    /// The entry is to be there: no later edit took it out, no purge came after it and the item it records was not forgotten.
    fn stands(&self, e: &Entry) -> bool {
        !e.removed && !(e.project == 1 && self.purged_since(e.sent)) && !e.records.as_ref().is_some_and(|r| self.taking.iter().any(|t| t.words.contains(r)))
    }

    /// A purge was answered after `at`, or, unanswered, ended after it.
    fn purged_since(&self, at: Instant) -> bool {
        self.taking.iter().any(|t| t.purge && t.answered.unwrap_or(t.ended) > at)
    }

    fn pick_item(&self, rng: &mut Rng) -> Option<(i64, String)> {
        let free: Vec<&Written> = self.written.iter().filter(|w| w.project == 1 && !self.targeted.contains(&w.word) && !self.recording.contains(&w.word)).collect();
        (!free.is_empty()).then(|| free[rng.below(free.len() as u64) as usize]).map(|w| (w.id, w.word.clone()))
    }
}

/// A turn row that was seen committed: the last read that held it, and the first that no longer did.
struct Seen {
    project: usize,
    session: String,
    /// At the last read that held it.
    closed: bool,
    answer: Option<String>,
    last: Instant,
    gone: Option<Instant>,
}

struct World {
    env: RwLock<Env>,
    port: u16,
    home: PathBuf,
    db: PathBuf,
    repos: [PathBuf; 2],
    transcripts: PathBuf,
    stop: AtomicBool,
    pause: AtomicBool,
    hooks: AtomicUsize,
    writes: AtomicUsize,
    sessions: AtomicU64,
    ledger: Mutex<Ledger>,
    stub: Arc<StubState>,
    /// Turn rows seen committed, by the word of their prompt.
    rows: Mutex<BTreeMap<String, Seen>>,
    /// The word of each turn's prompt, by session and the digest of the turn's identity, which the mark of a consumed turn keeps.
    rids: Mutex<HashMap<(String, String), String>>,
    /// When the Stop of a prompt was first on its way: from then on its turn can be closed.
    closing: Mutex<HashMap<String, Instant>>,
    /// The prompts whose Stop over HTTP was answered.
    stopped: Mutex<HashSet<String>>,
    /// `doctor` at the end of the drain.
    view: Mutex<String>,
    /// What broke a rule; the run goes on and fails at its end.
    bad: Mutex<Vec<String>>,
    /// By project and kind of call: answered, refused, no answer, and of the answered those that had an effect.
    tally: Mutex<BTreeMap<(usize, String), [usize; 4]>>,
    /// A purge is on its way.
    purging: AtomicBool,
}

struct Busy<'a>(&'a AtomicUsize);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

impl World {
    /// Marks an operation as in flight, once no idle kill is being placed.
    fn begin<'a>(&self, count: &'a AtomicUsize) -> Busy<'a> {
        loop {
            while self.pause.load(SeqCst) && !self.stop.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            count.fetch_add(1, SeqCst);
            if !self.pause.load(SeqCst) || self.stop.load(SeqCst) {
                return Busy(count);
            }
            count.fetch_sub(1, SeqCst);
        }
    }

    fn fail(&self, check: &str, what: String) {
        let mut bad = lock(&self.bad);
        if bad.iter().filter(|b| b.starts_with(check)).count() < 5 {
            bad.push(format!("{check}: {what}"));
        }
    }

    /// No word of a forget or purge that was answered before `sent` stands in `text`.
    fn check_gone(&self, surface: &str, sent: Instant, text: &str) {
        let found = words(text);
        let l = lock(&self.ledger);
        let gone = l.gone_before(sent);
        for w in found.iter().filter(|w| gone.contains(w.as_str())) {
            self.fail(&format!("forgotten in {surface}"), w.clone());
        }
    }

    /// A hook over HTTP, as the hook program sends it; None when no answer came.
    fn post_hook(&self, route: &str, body: &Value) -> Option<Value> {
        let auth = format!("Bearer {TOKEN}");
        let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
        let r = client::request(self.port, "POST", &format!("/hook/{route}"), &headers, body.to_string().as_bytes(), Duration::from_secs(10)).ok()?;
        if r.status != 200 {
            self.fail("hook refused", format!("{route}: {} {}", r.status, r.text()));
            return None;
        }
        Some(r.json())
    }

    fn call(&self, tool: &str, args: Value, sid: &str) -> Result<(bool, String), String> {
        let sent = Instant::now();
        let args_of = args.clone();
        let r = self.env.read().unwrap_or_else(|e| e.into_inner()).try_call(Duration::from_secs(15), Era::Init, tool, args, sid);
        if let Ok((_, text)) = &r {
            self.check_gone("a tool answer", sent, text);
        }
        let kind = match tool {
            "handoff_edit" if args_of.get("work").is_some() => "handoff_edit work 0",
            "handoff_edit" if args_of.get("add").is_some() => "handoff_edit add",
            "handoff_edit" => "handoff_edit read",
            other => other,
        };
        let (column, effect) = match &r {
            Ok((false, text)) => {
                let v: Value = serde_json::from_str(text).unwrap_or_default();
                let effect = match kind {
                    "memory_recall" => !words(text).is_empty(),
                    // an entry or a turn taken with the item
                    "memory_forget" => v["entries_removed"].as_u64().unwrap_or(0) + v["turns_consumed"].as_u64().unwrap_or(0) > 0,
                    "handoff_edit read" => v["document"].as_str().is_some_and(|d| d != "(empty)"),
                    "handoff_edit add" | "handoff_edit work 0" => v["applied"] == true,
                    _ => true,
                };
                (0, effect)
            }
            Ok((true, _)) => (1, false),
            Err(_) => (2, false),
        };
        self.count(usize::from(sid.starts_with('b')), kind, column, effect);
        r
    }

    fn count(&self, project: usize, kind: &str, column: usize, effect: bool) {
        let mut tally = lock(&self.tally);
        let row = tally.entry((project, kind.to_string())).or_default();
        row[column] += 1;
        row[3] += usize::from(effect);
    }

    fn query(&self) -> rusqlite::Result<Connection> {
        let c = Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        c.busy_timeout(Duration::from_secs(5))?;
        Ok(c)
    }

    /// Reads the committed rows without writing: the turn rows that stand, and the texts of the documents.
    fn look(&self) -> rusqlite::Result<()> {
        // one read at a time, so that an older one never marks a row as gone
        let mut seen = lock(&self.rows);
        let at = Instant::now();
        let c = self.query()?;
        let mut st = c.prepare("SELECT session_id, coalesce(prompt,''), coalesce(answer,''), closed_ms IS NOT NULL FROM turn")?;
        let rows: Vec<(String, String, String, bool)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
        for (sid, prompt, answer, closed) in rows {
            let Some(p) = words(&prompt).into_iter().next() else { continue };
            let row = seen.entry(p).or_insert(Seen { project: usize::from(sid.starts_with('b')), session: sid, closed, answer: None, last: at, gone: None });
            (row.last, row.gone, row.closed) = (at, None, closed);
            row.answer = words(&answer).into_iter().next().or(row.answer.take());
        }
        let read = Instant::now();
        seen.values_mut().filter(|r| r.last < at && r.gone.is_none()).for_each(|r| r.gone = Some(read));
        drop(seen);
        let documents: String = c.query_row("SELECT coalesce((SELECT group_concat(text, ' ') FROM handoff_item), '') || ' ' || coalesce((SELECT group_concat(goal, ' ') FROM handoff), '')", [], |r| r.get(0))?;
        self.check_gone("a document", at, &documents);
        let applied: i64 = c.query_row("SELECT count(*) FROM summary_log WHERE outcome IN ('written', 'skip')", [], |r| r.get(0))?;
        self.stub.written.fetch_or(applied > 0, SeqCst);
        for (p, sid) in ["a", "b"].into_iter().enumerate() {
            let second: i64 = c.query_row("SELECT count(*) FROM summary_log WHERE outcome='skipped_malformed' AND session_id LIKE ?1 || '-%'", [sid], |r| r.get(0))?;
            self.stub.second[p].fetch_or(second > 0, SeqCst);
        }
        Ok(())
    }
}

// ---- the clients ----

/// One host session after another, each with a few turns, over HTTP or through the real hook program.
fn turns(w: &World, seed: u64, project: usize, host: &str, program: bool) {
    let mut rng = Rng::new(seed);
    let repo = &w.repos[project];
    while !w.stop.load(SeqCst) {
        let sid = format!("{}-{host}-{}", ["a", "b"][project], w.sessions.fetch_add(1, SeqCst));
        let tp = w.transcripts.join(format!("{sid}.jsonl"));
        std::fs::write(&tp, "").unwrap();
        let record = |r: Value| {
            let mut f = std::fs::OpenOptions::new().append(true).open(&tp).unwrap();
            f.write_all(format!("{r}\n").as_bytes()).unwrap();
        };
        let id_field = if host == "claude" { "prompt_id" } else { "turn_id" };
        // (the output, whether an answer is known to have come)
        let hook = |event: &str, turn: Option<&str>, text: Option<&str>| {
            let _busy = w.begin(&w.hooks);
            let sent = Instant::now();
            let (output, answered, column) = if program {
                let mut input = json!({"session_id": sid, "cwd": repo.to_string_lossy(), "transcript_path": tp.to_string_lossy(), "source": "startup"});
                if let Some(t) = turn {
                    input[id_field] = json!(t);
                }
                if event == "prompt" {
                    input["prompt"] = json!(text);
                }
                if event == "stop" {
                    input["hook_event_name"] = json!("Stop");
                    input["last_assistant_message"] = json!(text);
                }
                let mut c = exe(&w.home);
                c.args(["hook", host, event]).env("CLAUDE_PROJECT_DIR", repo);
                let o = run(c, input.to_string().as_bytes(), Duration::from_secs(30));
                if o.code != Some(0) {
                    w.fail("hook refused", format!("{host} {event}: {:?} {}", o.code, o.stderr));
                }
                // the program says nothing of a Stop that reached no daemon: only its exit is counted
                (o.stdout, false, usize::from(o.code != Some(0)))
            } else {
                let mut body = hreq(host, event, &sid, repo);
                body["transcript_path"] = json!(tp.to_string_lossy());
                if host == "claude" {
                    body["claude_project_dir"] = json!(repo.to_string_lossy());
                }
                if event == "session-start" {
                    body["source"] = json!("startup");
                }
                if let Some(t) = turn {
                    let host = if host == "claude" { membaton::scope::Host::Claude } else { membaton::scope::Host::Codex };
                    body["rid"] = json!(turn_rid(host, t));
                    body[if event == "prompt" { "prompt" } else { "answer" }] = json!(text);
                }
                let r = w.post_hook(event, &body);
                let output = r.as_ref().and_then(|v| v["output"].as_str()).map(String::from).unwrap_or_default();
                (output, r.is_some(), if r.is_some() { 0 } else { 2 })
            };
            w.count(project, &format!("hook {event}{}", if program { " by the program (exit 0/other)" } else { "" }), column, !output.is_empty());
            w.check_gone("a hook's output", sent, &output);
            answered
        };
        hook("session-start", None, None);
        for turn in 0..1 + rng.below(4) {
            if w.stop.load(SeqCst) {
                break;
            }
            let (id, pw, aw) = (format!("{sid}-{turn}"), new_word(), new_word());
            // the word before tells the stub the project of the turns it is sent
            let prompt = format!("please look at the {} {pw}", ["orchard", "vineyard"][project]);
            let answer = format!("done with {aw}");
            record(match host {
                "claude" => json!({"type": "user", "message": {"content": prompt}}),
                _ => json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": prompt}]}}}),
            });
            let host_of = if host == "claude" { membaton::scope::Host::Claude } else { membaton::scope::Host::Codex };
            lock(&w.rids).insert((sid.clone(), turn_rid(host_of, &id).expect("a digest")), pw.clone());
            hook("prompt", Some(&id), Some(&prompt));
            // the daemon captures the prompt after its answer; the host works for a moment
            rng.sleep(60, 250);
            // some turns stay open long enough that a forget which takes an open one is seen to
            if rng.below(4) == 0 {
                rng.sleep(1000, 3000);
            }
            match host {
                "claude" => {
                    record(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": answer}]}}));
                    record(json!({"type": "system", "subtype": "turn_duration"}));
                }
                _ => {
                    record(json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "AgentMessage", "content": [{"type": "text", "text": answer}]}}}));
                    record(json!({"type": "event_msg", "payload": {"type": "task_complete"}}));
                }
            }
            lock(&w.closing).insert(pw.clone(), Instant::now());
            if hook("stop", Some(&id), Some(&answer)) {
                lock(&w.stopped).insert(pw.clone());
            }
            rng.sleep(200, 1000);
        }
    }
}

/// The (id, word) of each entry that an agent's tool wrote, in the document that a `handoff_edit` answered: a summary writes others,
/// in a section of its own.
fn entries_of(answer: &Value) -> Vec<(i64, String)> {
    let document = answer["document"].as_str().unwrap_or_default();
    document.lines().filter_map(|l| l.strip_prefix("- [")?.split_once("] (agent) ")).filter(|(_, t)| t.starts_with("next step ") || t.starts_with("orchard ")).filter_map(|(id, t)| Some((id.parse().ok()?, words(t).into_iter().next()?))).collect()
}

/// Whether the answered document holds the agent's entry `text`, with the label of a conflicted or drifted item or without.
fn holds(document: &str, text: &str) -> bool {
    let entries = document.lines().filter_map(|l| l.strip_prefix("- [")?.split_once("] (agent) "));
    entries.map(|(_, t)| t.trim_start_matches("(conflicted) ").trim_start_matches("(drifted) ")).any(|t| t == text)
}

/// An agent's tools of one project: upsert, recall, handoff_edit and, in the second, forget.
fn agent(w: &World, seed: u64, project: usize) {
    let mut rng = Rng::new(seed);
    let sid = format!("{}-agent", ["a", "b"][project]);
    // the entries of this agent that the last answered document held, oldest first: (id, word); no one else writes the section
    let mut mine: Vec<(i64, String)> = Vec::new();
    while !w.stop.load(SeqCst) {
        rng.sleep(60, 400);
        let _busy = w.begin(&w.writes);
        match rng.below(10) {
            0..=3 => {
                let word = new_word();
                let args = json!({"topic_key": format!("t-{word}"), "title": format!("orchard {word}"), "body": format!("the orchard note {word}"), "words": ""});
                let r = w.call("decision_upsert", args, &sid);
                let mut l = lock(&w.ledger);
                match r {
                    Ok((false, text)) => {
                        let id = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["id"].as_i64()).unwrap_or_else(|| panic!("{text}"));
                        l.written.push(Written { id, word, project });
                        l.answered += 1;
                    }
                    Ok((true, text)) => w.fail("write refused", text),
                    Err(_) => l.unanswered += 1,
                }
            }
            4 | 5 => {
                let query = {
                    let l = lock(&w.ledger);
                    let of: Vec<&Written> = l.written.iter().filter(|x| x.project == project).collect();
                    if of.is_empty() || rng.below(3) == 0 { "orchard".to_string() } else { of[rng.below(of.len() as u64) as usize].word.clone() }
                };
                let _ = w.call("memory_recall", json!({"query": query, "limit": 10}), &sid);
            }
            6..=8 => {
                // an entry of its own words, or one equal to the title of an item, which records it
                let item = if project == 1 && rng.below(2) == 0 {
                    let mut l = lock(&w.ledger);
                    let item = l.pick_item(&mut rng);
                    if let Some((_, word)) = &item {
                        l.recording.insert(word.clone());
                    }
                    item
                } else {
                    None
                };
                let word = item.as_ref().map_or_else(new_word, |(_, w)| w.clone());
                let text = if item.is_some() { format!("orchard {word}") } else { format!("next step {word}") };
                // two stay beside the new one: an edit whose answer did not come leaves an entry that the next answered document names
                let remove: Vec<(i64, String)> = mine.drain(..mine.len().saturating_sub(2)).collect();
                // the entries that this edit takes out, by place in the ledger: a refused edit takes none
                let taken: Vec<usize> = {
                    let mut l = lock(&w.ledger);
                    let named = l.entries.iter_mut().enumerate().filter(|(_, e)| !e.removed && e.project == project && remove.iter().any(|r| r.1 == e.word));
                    named.map(|(i, e)| (e.removed = true, i).1).collect()
                };
                let mut sent = Instant::now();
                let mut resent = false;
                let args = json!({"add": {"next": [text]}, "remove": remove.iter().map(|x| x.0).collect::<Vec<_>>()});
                let mut r = w.call("handoff_edit", args, &sid);
                // the refusal's first line; the list of works follows it
                let refuse = |said: &str| {
                    let mut l = lock(&w.ledger);
                    *l.refused.entry(said.lines().next().unwrap_or_default().to_string()).or_default() += 1;
                    taken.iter().for_each(|&i| l.entries[i].removed = false);
                };
                if let Ok((true, said)) = &r
                    && said.starts_with("this session is on no work and works are live here")
                {
                    refuse(said);
                    // the agent's task is its own, and its user names no work (mcp-tools, Which work): `work: 0` begins one, needs a
                    // goal, and takes a live work with that goal instead
                    sent = Instant::now();
                    resent = true;
                    r = w.call("handoff_edit", json!({"add": {"next": [text]}, "goal": format!("orchard work of {sid}"), "work": 0}), &sid);
                }
                match r {
                    Ok((false, answer)) => {
                        let mut l = lock(&w.ledger);
                        l.recording.remove(&word);
                        let v: Value = serde_json::from_str(&answer).unwrap_or_default();
                        // a text that an entry holds already is no edit, and the answer then names a revision that another made
                        if v["applied"] == true {
                            l.revisions.push((sid.clone(), v["revision"].as_i64().unwrap_or_else(|| panic!("{answer}"))));
                        }
                        let document = v["document"].as_str().unwrap_or_else(|| panic!("{answer}"));
                        mine = entries_of(&v);
                        // a word of its own was stored by this edit whatever the answered document holds
                        let shown = holds(document, &text);
                        if item.is_none() || shown {
                            l.entries.push(Entry { word: word.clone(), sent, project, records: item.map(|_| word), removed: false });
                        } else if !document.contains("the handoff document is withheld")
                            // the same edit took out the entry that held the text, so the add can be no edit
                            && (resent || !remove.iter().any(|r| r.1 == word))
                            // the document is read after the edit: a purge can have cleared it in between
                            && !(project == 1 && (w.purging.load(SeqCst) || l.purged_since(sent)))
                        {
                            w.fail("answered write missing", format!("handoff entry {word}, not in the answered document"));
                        }
                        l.answered += 1;
                    }
                    // a purge can have cleared the document since the ids were read
                    Ok((true, said)) => {
                        refuse(&said);
                        lock(&w.ledger).recording.remove(&word);
                        // an empty edit answers with the document, which names what stands
                        mine = w.call("handoff_edit", json!({}), &sid).ok().filter(|r| !r.0).map(|r| entries_of(&serde_json::from_str(&r.1).unwrap_or_default())).unwrap_or_default();
                    }
                    Err(_) => {
                        let mut l = lock(&w.ledger);
                        l.recording.remove(&word);
                        l.unanswered += 1;
                    }
                }
            }
            _ if project == 1 && !w.stub.last_kill.load(SeqCst) && rng.below(5) == 0 => {
                let Some((id, word)) = ({
                    let mut l = lock(&w.ledger);
                    let item = l.pick_item(&mut rng);
                    if let Some((_, word)) = &item {
                        l.targeted.insert(word.clone());
                    }
                    item
                }) else {
                    continue;
                };
                let sent = Instant::now();
                let r = w.call("memory_forget", json!({"id": id}), &sid);
                let mut l = lock(&w.ledger);
                let answered = match r {
                    Ok((false, _)) => Some(Instant::now()),
                    Ok((true, text)) => {
                        w.fail("write refused", text);
                        None
                    }
                    Err(_) => None,
                };
                if answered.is_some() {
                    l.answered += 1;
                } else {
                    l.unanswered += 1;
                }
                l.taking.push(Taking { sent, ended: Instant::now(), answered, purge: false, words: vec![word] });
            }
            _ => {}
        }
    }
}

struct Yes;

impl setup::Ui for Yes {
    fn say(&mut self, _: &str) {}
    fn console(&self) -> bool {
        true
    }
    fn read(&mut self, _: &str) -> Option<String> {
        Some("y".into())
    }
}

/// The user's command line in the second project: `forget` by the program, `forget --purge` by the program's own code with its question
/// answered (the program asks a console only).
fn command_line(w: &World, seed: u64) {
    let mut rng = Rng::new(seed);
    let cwd = w.repos[1].to_string_lossy().into_owned();
    while !w.stop.load(SeqCst) {
        rng.sleep(3000, 8000);
        let _busy = w.begin(&w.writes);
        let item = {
            let mut l = lock(&w.ledger);
            let item = l.pick_item(&mut rng);
            if let Some((_, word)) = &item {
                l.targeted.insert(word.clone());
            }
            item
        };
        let Some((id, word)) = item else { continue };
        // after the last kill neither, so that the entries and units of the second project stand; but one purge when none was
        // answered until then. The flag is up before the look at the last kill, so that no purge goes unseen by the wait.
        w.purging.store(true, SeqCst);
        let last = w.stub.last_kill.load(SeqCst);
        if last && lock(&w.ledger).taking.iter().any(|t| t.purge && t.answered.is_some()) {
            w.purging.store(false, SeqCst);
            lock(&w.ledger).targeted.remove(&word);
            continue;
        }
        let purge = last || rng.below(4) == 0;
        w.purging.store(purge, SeqCst);
        let sent = Instant::now();
        let (mut sent_purge, mut refused) = (false, false);
        let answered = if purge {
            let mut call = |op: &str, body: Value| {
                sent_purge |= op == "purge";
                let r = memcli::admin(w.port, TOKEN, "test", op, &body);
                refused |= r.as_ref().is_err_and(|e| e.contains("changed since the plan"));
                r
            };
            let mut ui = Yes;
            let r = memcli::purge(&mut call, &mut ui, memcli::target(&cwd, Some(id), None), &[]);
            // an incomplete file cleanup is told after the rows were deleted
            (matches!(r, Ok(true)) || r.as_ref().is_err_and(|e| e.contains("cleanup"))).then(Instant::now)
        } else {
            let mut c = exe(&w.home);
            c.args(["forget", &id.to_string()]).current_dir(&w.repos[1]);
            let o = run(c, b"", Duration::from_secs(30));
            if o.code != Some(0) {
                *lock(&w.ledger).refused.entry(format!("forget by the program: {}", o.stderr.lines().next().unwrap_or_default())).or_default() += 1;
            }
            (o.code == Some(0)).then(Instant::now)
        };
        let column = match answered {
            Some(_) => 0,
            None if refused || !purge => 1,
            None => 2,
        };
        w.count(1, if purge { "purge by the command line" } else { "forget by the program (exit 0/other)" }, column, answered.is_some());
        let mut l = lock(&w.ledger);
        if answered.is_some() {
            l.answered += 1;
        } else {
            l.unanswered += 1;
        }
        if answered.is_none() && (refused || (purge && !sent_purge)) {
            // nothing was deleted
            l.targeted.remove(&word);
        } else {
            l.taking.push(Taking { sent, ended: Instant::now(), answered, purge, words: vec![word] });
        }
        w.purging.store(false, SeqCst);
    }
}

// ---- the run ----

/// What the reached list holds that needs no kill and only the clients can still bring.
fn lacking(w: &World) -> Vec<&'static str> {
    let l = lock(&w.ledger);
    let met = [
        ("an answered purge of project B", l.taking.iter().any(|t| t.purge && t.answered.is_some())),
        ("a handoff entry to be there of project B", !w.purging.load(SeqCst) && l.entries.iter().any(|e| e.project == 1 && l.stands(e))),
    ];
    met.into_iter().filter(|m| !m.1).map(|m| m.0).collect()
}

/// The turn rows that stand: those that the rule wants gone, and the count by project of those that it leaves. The contract leaves one kind of row
/// (summarizer-runs, capture): a prompt captured after its turn ended, so that nothing of the transcript lies past its anchor, whose Stop
/// of its own was lost. Of a Stop through the hook program the client cannot tell that it was lost.
fn waiting(w: &World, c: &Connection) -> rusqlite::Result<(Vec<String>, [usize; 2])> {
    let mut st = c.prepare(
        "SELECT session_id, turn, coalesce(prompt,''), closed_ms IS NOT NULL, stop_worktree IS NOT NULL, coalesce(anchor, -1), coalesce(anchor_path,''),
           (SELECT fails FROM session s WHERE s.host=t.host AND s.session_id=t.session_id) FROM turn t",
    )?;
    let (mut bad, mut left) = (Vec::new(), [0; 2]);
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (sid, turn, prompt): (String, i64, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let (closed, attributed, anchor, path, fails): (bool, bool, i64, String, i64) = (r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?);
        let length = std::fs::metadata(&path).map_or(-1, |m| m.len() as i64);
        let stopped = words(&prompt).iter().any(|p| lock(&w.stopped).contains(p));
        if !closed && !stopped && length >= 0 && anchor >= length {
            left[usize::from(sid.starts_with('b'))] += 1;
        } else {
            bad.push(format!("{sid} {turn} closed={closed} attributed={attributed} fails={fails} anchor={anchor} of {length}, stop answered={stopped}"));
        }
    }
    Ok((bad, left))
}

fn integrity(w: &World, c: &Connection, when: &str) {
    let ic: Vec<String> = c.prepare("PRAGMA integrity_check").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    if ic != ["ok"] {
        w.fail("integrity_check", format!("{when}: {:?}", &ic[..ic.len().min(3)]));
    }
    let fk = c.prepare("PRAGMA foreign_key_check").unwrap().query_map([], |_| Ok(())).unwrap().count();
    if fk != 0 {
        w.fail("foreign_key_check", format!("{when}: {fk} rows"));
    }
}

/// What `membaton doctor` says in the test home: the daemon's own view, while it runs. The hosts' folders and `Path` are empty ones, so
/// it finds no host and reads none of the user's.
fn doctor(w: &World) -> String {
    let none = w.transcripts.with_file_name("no-host");
    let _ = std::fs::create_dir_all(&none);
    let mut c = exe(&w.home);
    c.arg("doctor");
    for var in ["PATH", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "LOCALAPPDATA"] {
        c.env(var, &none);
    }
    let o = run(c, b"", Duration::from_secs(60));
    format!("exit {:?}\n{}{}", o.code, o.stdout, o.stderr)
}

/// Dropped while the test fails, it copies what the run left, which goes with the temporary folders otherwise.
struct Keep<'a> {
    w: &'a World,
    t0: Instant,
    seed: u64,
}

impl Drop for Keep<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let to = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("killed-{}-{}", self.seed, membaton::auth::now_ms()));
        let _ = std::fs::create_dir_all(to.join("logs"));
        // the view of the daemon that the failure left, and the one before the run's own stop; then no daemon writes under the copy
        let _ = std::fs::write(to.join("doctor-at-failure.txt"), doctor(self.w));
        let _ = std::fs::write(to.join("doctor-before-stop.txt"), lock(&self.w.view).as_str());
        match self.w.env.try_write() {
            Ok(mut env) => env.stop(),
            Err(_) => eprintln!("0091 killed: the daemon was not stopped before the copy, its lock being held or poisoned"),
        }
        let logs = std::fs::read_dir(self.w.home.join("logs")).into_iter().flatten().flatten().map(|f| format!("logs/{}", f.file_name().to_string_lossy()));
        for f in ["membaton.db", "membaton.db-wal", "membaton.db-shm", "settings.json", "daemon.stderr"].map(String::from).into_iter().chain(logs) {
            let _ = std::fs::copy(self.w.home.join(&f), to.join(&f));
        }
        let at = |i: Instant| i.saturating_duration_since(self.t0).as_secs_f32();
        let calls: String = lock(&self.w.stub.calls).iter().enumerate().map(|(i, c)| format!("{} at {:.1} {:?} answered {:?} turns {:?}\n", i + 1, at(c.at), c.how, c.answered.map(at), words(part(&c.input, "turns")))).collect();
        let _ = std::fs::write(to.join("calls.txt"), calls);
        eprintln!("0091 killed: the evidence is kept in {}", to.display());
    }
}

/// What tells a summarizer that stopped from a drain that was too short: `during` calls came before the drain, which began at
/// `began` on the wall clock; the daemon's clock was `ahead` of it.
fn diagnose(w: &World, db: &Connection, calls: &[Got], during: usize, (drain, drained): (Instant, Duration), (began, ahead): (i64, i64)) {
    let texts = |sql: &str| -> Vec<String> { db.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect() };
    let mut per = vec![0; drained.as_secs() as usize / 10 + 1];
    calls[during..].iter().for_each(|c| {
        let i = (c.at.saturating_duration_since(drain).as_secs() / 10) as usize;
        per[i.min(drained.as_secs() as usize / 10)] += 1;
    });
    eprintln!("0091 killed: the drain's calls per 10 s {per:?}, {drained:?} long");
    let of_drain = format!("SELECT printf('%.1f %s', (at_ms - {}) / 1000.0, outcome) FROM summary_log WHERE at_ms >= {} ORDER BY at_ms", began + ahead, began + ahead);
    eprintln!("0091 killed: the drain's outcomes, seconds into it: {}", texts(&of_drain).join(", "));
    for n in texts("SELECT CAST(coalesce(out_tokens, 0) AS TEXT) FROM summary_log WHERE outcome='failed'") {
        let n: usize = n.parse().unwrap();
        // an answered call whose run is `failed` is a result that could not be stored; no answer is a timeout
        let call = n.checked_sub(1).and_then(|i| calls.get(i));
        eprintln!("0091 killed: a failed run: call {n}, {}", call.map_or("no reply".to_string(), |c| format!("{:?}, answered by the stub: {}", c.how, c.answered.is_some())));
    }
    let log = std::fs::read_to_string(w.home.join("logs").join("hook.log")).unwrap_or_default();
    for said in ["cannot store", "check failed", "database error"] {
        let lines: Vec<&str> = log.lines().filter(|l| l.contains(said)).collect();
        eprintln!("0091 killed: hook.log \"{said}\": {} lines, the first: {:?}", lines.len(), lines.first());
    }
    let stderr = std::fs::read_to_string(w.home.join("daemon.stderr")).unwrap_or_default();
    eprintln!("0091 killed: the daemon's stderr, {} lines: {:?}", stderr.lines().count(), stderr.lines().filter(|l| l.contains("panicked")).take(5).collect::<Vec<_>>());
    let meta = texts("SELECT k || '=' || v FROM meta WHERE k LIKE 'summary_breaker_%' OR k LIKE 'summary_stop_%' OR k LIKE 'summary_limit_until_%'");
    eprintln!("0091 killed: meta {meta:?}");
    // the daemon's clock, which the drain moved on
    let now = membaton::auth::now_ms() + ahead;
    let sessions = texts(&format!(
        "SELECT DISTINCT printf('%s fails=%d retry=%s reason=%s', s.session_id, s.fails, coalesce((s.retry_ms - {now}) / 1000 || ' s from the daemon''s clock', 'none'), coalesce(s.retry_reason, 'none'))
         FROM turn t JOIN session s ON s.host = t.host AND s.session_id = t.session_id"
    ));
    eprintln!("0091 killed: {} sessions hold rows: {sessions:#?}", sessions.len());
}

/// Waits until `ready` holds, at most `limit`.
fn until(limit: Duration, ready: impl Fn() -> bool) -> bool {
    let end = Instant::now() + limit;
    while !ready() {
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

/// Ends the daemon where the plan says; the place that the kill is counted in, and whether it came before the commit of an answered call.
fn kill_one(w: &World, want: Place, rng: &mut Rng, by_stub: &mpsc::Receiver<()>) -> (Place, Option<u32>) {
    let pid = w.stub.pid.load(SeqCst);
    let out = || w.stub.open.load(SeqCst) > 0;
    match want {
        Place::Out | Place::Apply => {
            w.stub.armed.store(if want == Place::Out { 1 } else { 2 }, SeqCst);
            if by_stub.recv_timeout(Duration::from_secs(15)).is_err() {
                if w.stub.armed.swap(0, SeqCst) != 0 {
                    end_process(pid);
                } else {
                    by_stub.recv_timeout(Duration::from_secs(15)).expect("the stub's kill");
                }
            }
        }
        Place::Hook | Place::Write => {
            let count = if want == Place::Hook { &w.hooks } else { &w.writes };
            until(Duration::from_secs(15), || count.load(SeqCst) > 0);
            std::thread::sleep(Duration::from_millis(rng.below(25)));
        }
        Place::Idle => {
            w.pause.store(true, SeqCst);
            until(Duration::from_secs(20), || w.hooks.load(SeqCst) == 0 && w.writes.load(SeqCst) == 0 && !out());
            std::thread::sleep(Duration::from_millis(100 + rng.below(400)));
        }
    }
    let (hooks, writes, open) = (w.hooks.load(SeqCst), w.writes.load(SeqCst), out());
    if !matches!(want, Place::Out | Place::Apply) {
        end_process(pid);
    }
    let killed = Instant::now();
    w.pause.store(false, SeqCst);
    // the last call that the stub answered just before the kill
    let answered = lock(&w.stub.calls).iter().enumerate().filter(|(_, c)| c.answered.is_some_and(|a| a <= killed && killed - a < Duration::from_millis(300))).map(|(i, _)| i as u32 + 1).next_back();
    super::reap_and_wait_free(&mut w.env.write().unwrap_or_else(|e| e.into_inner()));
    let c = w.query().expect("the database of a killed daemon");
    integrity(w, &c, "after a kill");
    let uncommitted = answered.filter(|n| super::common::harness::count(&c, &format!("SELECT count(*) FROM summary_log WHERE out_tokens={n}")) == 0);
    let holds = |p: Place| match p {
        Place::Apply => uncommitted.is_some(),
        Place::Out => open,
        Place::Write => writes > 0,
        Place::Hook => hooks > 0,
        Place::Idle => hooks == 0 && writes == 0 && !open,
    };
    let place = if holds(want) { want } else { [Place::Apply, Place::Out, Place::Write, Place::Hook, Place::Idle].into_iter().find(|&p| holds(p)).unwrap() };
    (place, uncommitted)
}

#[test]
#[ignore = "0091 load test, about 4 minutes in a debug build, 8 beside a load: cargo test --test concurrency a_killed_daemon -- --ignored --nocapture"]
fn a_killed_daemon_loses_nothing_it_answered() {
    let _g = super::serial();
    let t0 = Instant::now();
    let seed: u64 = std::env::var("MEMBATON_TEST_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(SEED);
    let mut rng = Rng::new(seed);

    let t = TempDir::new("killed");
    let repos = [t.path().join("one"), t.path().join("two")];
    repos.iter().for_each(|r| new_repo(r));
    let transcripts = t.path().join("transcripts");
    std::fs::create_dir_all(&transcripts).unwrap();
    let state = Arc::new(StubState::default());
    let (done, by_stub) = mpsc::channel();
    let stub = stub(seed, state.clone(), done);
    let url = format!("http://{}", stub.addr);
    let settings = json!({"summarizer": {"backends": ["anthropic"], "idle_minutes": 1, "timeout_seconds": 10}, "limits": {"decisions_per_project": 100000}});
    let env = Env::start_env(settings, &[("MEMBATON_TEST_SUMMARIZER_URL", std::ffi::OsStr::new(&url)), (STDERR_VAR, std::ffi::OsStr::new("1"))]);
    std::fs::write(env.dir.path().join(".env"), "ANTHROPIC_API_KEY=sk-ant-test-key\n").unwrap();
    let home = env.dir.path().to_path_buf();
    // a hook or a command that finds no daemon starts none while an update holds this lock: every daemon of the run is the test's own
    let _no_start = upgrade::hold_lock(&Home { dir: home.clone(), test: true }, Duration::from_secs(5)).unwrap().expect("upgrade.lock");
    state.pid.store(env.pid(), SeqCst);
    let w = World {
        port: env.port,
        db: env.db_path(),
        home,
        env: RwLock::new(env),
        repos,
        transcripts,
        stop: AtomicBool::new(false),
        pause: AtomicBool::new(false),
        hooks: AtomicUsize::new(0),
        writes: AtomicUsize::new(0),
        sessions: AtomicU64::new(0),
        ledger: Mutex::default(),
        stub: state,
        rows: Mutex::default(),
        rids: Mutex::default(),
        closing: Mutex::default(),
        stopped: Mutex::default(),
        view: Mutex::default(),
        bad: Mutex::default(),
        tally: Mutex::default(),
        purging: AtomicBool::new(false),
    };
    let _keep = Keep { w: &w, t0, seed };
    for (p, sid) in ["a-agent", "b-agent"].iter().enumerate() {
        w.post_hook("session-start", &hreq("codex", "session-start", sid, &w.repos[p])).expect("the daemon");
    }

    // 24 kills, five of each place but four of the idle one, in an order of the seed
    let mut plan: Vec<Place> = [Place::Hook, Place::Write, Place::Out, Place::Apply].into_iter().flat_map(|p| [p; 5]).chain([Place::Idle; 4]).collect();
    for i in (1..plan.len()).rev() {
        plan.swap(i, rng.below(i as u64 + 1) as usize);
    }
    let mut kills: BTreeMap<Place, usize> = BTreeMap::new();
    let mut before_commit = 0;
    let mut usable_apply = 0;
    let mut last_killed = t0;
    std::thread::scope(|s| {
        let _stop = super::SetOnDrop(&w.stop);
        let w = &w;
        let clients: [(usize, &str, bool); 6] = [(0, "claude", false), (0, "codex", true), (1, "claude", true), (1, "codex", false), (1, "codex", false), (0, "codex", false)];
        for (i, (project, host, program)) in clients.into_iter().enumerate() {
            s.spawn(move || turns(w, seed + 100 + i as u64, project, host, program));
        }
        s.spawn(move || agent(w, seed + 200, 0));
        s.spawn(move || agent(w, seed + 201, 1));
        s.spawn(move || command_line(w, seed + 300));
        s.spawn(move || {
            while !w.stop.load(SeqCst) {
                // a read that meets a dead daemon's files can fail; the next one reads them
                let _ = w.look();
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        for (i, &want) in plan.iter().enumerate() {
            // beside a load the calls are so few that each can meet an armed kill: halfway, with none armed, one is to be applied
            if i == plan.len() / 2 {
                let wait = Instant::now();
                until(WAIT_LIMIT, || w.stub.written.load(SeqCst));
                eprintln!("0091 killed: the wait for an applied summary halfway took {:?}", wait.elapsed());
            }
            rng.sleep(1000, 4000);
            let (place, uncommitted) = kill_one(w, want, &mut rng, &by_stub);
            last_killed = Instant::now();
            *kills.entry(place).or_default() += 1;
            let usable = uncommitted.is_some_and(|n| matches!(lock(&w.stub.calls)[n as usize - 1].how, Answering::AtOnce | Answering::Late));
            usable_apply += usize::from(place == Place::Apply && usable);
            before_commit += usize::from(uncommitted.is_some());
            w.look().expect("the rows between two lives");
            rng.sleep(0, 700);
            let mut env = w.env.write().unwrap_or_else(|e| e.into_inner());
            let up = env.restart().unwrap_or_else(|e| panic!("restart after a kill: {e}"));
            w.stub.pid.store(env.pid(), SeqCst);
            match daemon::read_lock(&w.home).unwrap() {
                LockState::Running { pid, .. } => assert_eq!(pid, env.pid(), "another daemon holds the home"),
                _ => panic!("the daemon holds no lock"),
            }
            eprintln!("0091 kill: planned {want:?}, counted {place:?}, {:?} in, restart {up:?}", t0.elapsed());
        }
        w.stub.last_kill.store(true, SeqCst);
        eprintln!("0091 killed: lacking at the last kill, to be reached only after it: {:?}", lacking(w));
        let wait = Instant::now();
        rng.sleep(2000, 3000);
        until(WAIT_LIMIT, || lacking(w).is_empty());
        eprintln!("0091 killed: the wait after the last kill took {:?}, still lacking {:?}", wait.elapsed(), lacking(w));
    });

    let second: Vec<bool> = w.stub.second.iter().map(|s| s.load(SeqCst)).collect();
    eprintln!("0091 killed: a second malformed answer stored before the drain, by project {second:?}");
    // the drain: idle time has passed and the stub answers
    w.stub.ok_only.store(true, SeqCst);
    {
        let mut env = w.env.write().unwrap_or_else(|e| e.into_inner());
        let offset = AHEAD.to_string();
        env.set_vars(&[("MEMBATON_TEST_SUMMARIZER_URL", &url), ("MEMBATON_TEST_CLOCK_OFFSET_MS", &offset), (STDERR_VAR, "1")]);
        env.restart().unwrap_or_else(|e| panic!("the last start: {e}"));
    }
    let during = lock(&w.stub.calls).len();
    let (drain, began) = (Instant::now(), membaton::auth::now_ms());
    let mut wakes = 0;
    let done = || w.query().and_then(|c| waiting(&w, &c)).is_ok_and(|(bad, _)| bad.is_empty());
    while !done() && drain.elapsed() < DRAIN_LIMIT {
        std::thread::sleep(Duration::from_millis(500));
        let _ = w.look();
        if drain.elapsed() > Duration::from_secs(3 * wakes) {
            wakes += 1;
            // a hook wakes the summarizer's check
            let sid = format!("z-{wakes}");
            w.post_hook("session-start", &hreq("codex", "session-start", &sid, &w.repos[0]));
        }
    }
    let drained = drain.elapsed();

    // what recall, a start, the command line and the documents give after it all
    let now = Instant::now();
    let gone: Vec<String> = lock(&w.ledger).gone_before(now).into_iter().map(String::from).collect();
    for word in &gone {
        let (err, text) = w.call("memory_recall", json!({"query": word, "limit": 10}), "b-agent").expect("recall at the end");
        assert!(!err, "{text}");
        w.check_gone("recall", Instant::now(), &text);
    }
    for (p, sid) in ["a-last", "b-last"].iter().enumerate() {
        let start = w.post_hook("session-start", &hreq("codex", "session-start", sid, &w.repos[p])).expect("a start at the end");
        let text = start["output"].as_str().unwrap_or_default();
        assert!(!words(text).is_empty(), "the start block of project {p} holds no item: {text}");
        w.check_gone("a start block", Instant::now(), text);
    }
    let mut show = exe(&w.home);
    show.args(["handoff", "show"]).current_dir(&w.repos[1]);
    let shown = run(show, b"", Duration::from_secs(30));
    assert_eq!(shown.code, Some(0), "{}", shown.stderr);
    w.check_gone("a document", Instant::now(), &shown.stdout);
    w.look().expect("the last rows");
    *lock(&w.view) = doctor(&w);
    w.env.write().unwrap_or_else(|e| e.into_inner()).stop();

    // the checks over the database, the ledger and the stub's record
    let db = w.env.read().unwrap_or_else(|e| e.into_inner()).db();
    integrity(&w, &db, "at the end");
    if let Err(e) = db.execute("INSERT INTO memory_fts(memory_fts, rank) VALUES('integrity-check', 1)", []) {
        w.fail("integrity_check", format!("the search index: {e}"));
    }
    let ledger = lock(&w.ledger);
    let calls = lock(&w.stub.calls);
    let rows = lock(&w.rows);

    // each answered write is there unless a later forget took it
    let sent: HashSet<&str> = ledger.taking.iter().flat_map(|t| t.words.iter().map(String::as_str)).collect();
    let answered = ledger.gone_before(Instant::now());
    for x in &ledger.written {
        let row: Option<(String, String)> = db.query_row("SELECT state, title FROM memory WHERE id=?1", [x.id], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        let live = row.as_ref().is_some_and(|(state, title)| state == "active" && title.contains(&x.word));
        if !live && !sent.contains(x.word.as_str()) {
            w.fail("answered write missing", format!("item {} {}: {row:?}", x.id, x.word));
        }
        if live && answered.contains(x.word.as_str()) {
            w.fail("answered forget undone", format!("item {} {}", x.id, x.word));
        }
        // a purge deletes its rows, not only marks them; by the text, as a later row may take the id
        let purged = ledger.taking.iter().any(|t| t.purge && t.answered.is_some() && t.words.contains(&x.word));
        if purged && super::common::harness::count(&db, &format!("SELECT count(*) FROM memory WHERE title LIKE '%{0}%' OR body LIKE '%{0}%'", x.word)) != 0 {
            w.fail("an answered purge left its row", format!("item {} {}", x.id, x.word));
        }
    }
    let mut entries = [0; 2];
    for e in &ledger.entries {
        if !ledger.stands(e) {
            continue;
        }
        entries[e.project] += 1;
        if super::common::harness::count(&db, &format!("SELECT count(*) FROM handoff_item WHERE text LIKE '%{}%'", e.word)) == 0 {
            w.fail("answered write missing", format!("handoff entry {}", e.word));
        }
    }

    for (sid, revision) in &ledger.revisions {
        let found: i64 = db.query_row("SELECT count(*) FROM handoff_rev WHERE actor='agent' AND session_id=?1 AND revision=?2", rusqlite::params![sid, revision], |r| r.get(0)).unwrap();
        if found == 0 {
            w.fail("answered write missing", format!("revision {revision} of {sid}"));
        }
    }

    // no summary that was sent after an answered forget or purge held its words; what a turn itself says is the turn's
    let mut held_before = 0;
    for c in calls.iter() {
        let turns = part(&c.input, "turns");
        let rest = if turns.is_empty() { c.input.clone() } else { c.input.replace(turns, "") };
        let found = words(&rest);
        let before = c.at.checked_sub(SENDING).map(|at| ledger.gone_before(at)).unwrap_or_default();
        for x in found.iter().filter(|x| before.contains(x.as_str())) {
            w.fail("forgotten in a summary input", x.clone());
        }
        held_before += usize::from(found.iter().any(|x| answered.contains(x.as_str())));
    }

    // the turns: which calls were applied, and what became of every row that was seen
    let mut log: Vec<(i64, String)> = Vec::new();
    {
        let mut st = db.prepare("SELECT coalesce(out_tokens, 0), outcome FROM summary_log").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().for_each(|r| log.push(r.unwrap()));
    }
    // by project, the runs that ended in a first and in a second malformed answer
    let malformed = |outcome: &str, project: &str| super::common::harness::count(&db, &format!("SELECT count(*) FROM summary_log WHERE outcome='{outcome}' AND session_id LIKE '{project}-%'"));
    let mut outcomes: BTreeMap<&str, usize> = BTreeMap::new();
    log.iter().for_each(|(_, o)| *outcomes.entry(o).or_default() += 1);
    for bad in ["setup_error", "limited", "rejected", "dropped_old"] {
        if outcomes.contains_key(bad) {
            w.fail("an outcome that the run has no cause for", format!("{bad}: {}", outcomes[bad]));
        }
    }
    let words_of = |n: i64| words(part(&calls[n as usize - 1].input, "turns"));
    let mut applied: HashMap<String, Vec<i64>> = HashMap::new();
    let mut twice_malformed: HashSet<String> = HashSet::new();
    // every call that consumed a word, of either kind: a consumed row is deleted, so no later call holds it
    let mut consumed: HashMap<String, Vec<i64>> = HashMap::new();
    // what the daemon says of a call, judged by what the stub did
    let call = |n: i64| usize::try_from(n - 1).ok().and_then(|i| calls.get(i));
    let as_said = |n: i64, good: bool| call(n).is_some_and(|c| c.answered.is_some() && if good { matches!(c.how, Answering::AtOnce | Answering::Late) } else { c.how == Answering::Malformed });
    for (n, outcome) in &log {
        if matches!(outcome.as_str(), "written" | "skip" | "skipped_malformed") && call(*n).is_some() {
            words_of(*n).into_iter().for_each(|x| consumed.entry(x).or_default().push(*n));
        }
        match outcome.as_str() {
            "written" | "skip" => {
                if !as_said(*n, true) {
                    w.fail("applied without a usable answer", format!("call {n}: {:?}", call(*n).map(|c| (c.how, c.answered.is_some()))));
                    continue;
                }
                let c = call(*n).unwrap();
                // a forget that was answered before the stub answered this call committed before the result could
                let turns = part(&c.input, "turns");
                let rest = if turns.is_empty() { c.input.clone() } else { c.input.replace(turns, "") };
                let gone = ledger.gone_before(c.answered.unwrap());
                for x in words(&rest).iter().filter(|x| gone.contains(x.as_str())) {
                    w.fail("applied after a forget", format!("call {n} held {x}"));
                }
                words_of(*n).into_iter().for_each(|x| applied.entry(x).or_default().push(*n));
            }
            "skipped_malformed" => {
                // the second of two malformed answers to the same rows
                let first = log.iter().any(|(m, o)| o == "malformed" && m < n && as_said(*m, false) && words_of(*m) == words_of(*n));
                if !as_said(*n, false) || !first {
                    w.fail("consumed without two malformed answers", format!("call {n}: {:?}, a first one: {first}", call(*n).map(|c| (c.how, c.answered.is_some()))));
                    continue;
                }
                twice_malformed.extend(words_of(*n));
            }
            _ => {}
        }
    }
    for (word, n) in consumed.iter().filter(|(_, n)| n.len() > 1) {
        w.fail("a turn consumed twice", format!("{word}: calls {n:?}"));
    }
    // by project
    let (mut by_summary, mut by_malformed, mut by_forget) = ([0; 2], [0; 2], [0; 2]);
    let closing = lock(&w.closing);
    // whether a forget of the item with `word` reaches the session: it was given the item (no session of turns writes one)
    let given = |session: &str, word: &str| {
        ledger.written.iter().filter(|x| x.word == word).any(|x| super::common::harness::count(&db, &format!("SELECT count(*) FROM item_shown WHERE session_id='{session}' AND memory_id={}", x.id)) > 0)
    };
    for (word, row) in rows.iter() {
        if let Some(n) = applied.get(word) {
            by_summary[row.project] += 1;
            if let Some(a) = row.answer.as_ref().filter(|a| !words_of(n[0]).contains(*a)) {
                w.fail("a turn lost", format!("the answer {a} of {word} is not in the applied call {}", n[0]));
            }
        } else if twice_malformed.contains(word) {
            by_malformed[row.project] += 1;
        } else if super::common::harness::count(&db, &format!("SELECT count(*) FROM turn WHERE prompt LIKE '%{word}%'")) > 0 {
            // counted below, as a row that waits
        } else if row.project == 1
            && row.gone.is_some_and(|gone| {
                // open turns go on, through a forget and through a purge
                (row.closed || closing.get(word).is_some_and(|&stop| stop < gone))
                    && ledger.taking.iter().any(|t| t.sent < gone && t.ended > row.last && (t.purge || t.words.iter().any(|x| given(&row.session, x))))
            })
        {
            // a forget or purge can have committed between the last read that held the row and the first that did not
            by_forget[1] += 1;
        } else {
            w.fail("a turn lost", format!("{word} of project {}", row.project));
        }
    }
    // the rows that no read saw: consuming one leaves its mark, and in the first project only a summary or two malformed answers may
    let rids = lock(&w.rids);
    let marks: Vec<(String, String)> = db.prepare("SELECT session_id, rid FROM turn_mark WHERE session_id LIKE 'a-%'").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    // every turn of these sessions is the run's own: a mark of another identity would pass by the check below
    for (sid, rid) in marks.iter().filter(|m| !rids.contains_key(*m)) {
        w.fail("a mark of no turn of the run", format!("{sid} {rid}"));
    }
    let marks: Vec<&String> = marks.iter().filter_map(|m| rids.get(m)).collect();
    for word in marks.iter().filter(|word| !applied.contains_key(**word) && !twice_malformed.contains(**word)) {
        w.fail("a turn consumed without a summary", format!("{word}, seen by a read: {}", rows.contains_key(*word)));
    }
    let (bad_rows, left_open) = waiting(&w, &db).unwrap();
    if !bad_rows.is_empty() {
        // whether the summaries had stopped or were still coming
        let last = calls.last().map_or(drained, |c| c.at.saturating_duration_since(drain));
        w.fail("a row left waiting", format!("{}, after {} calls in a drain of {drained:?}, the last {last:?} into it: {:?}", bad_rows.len(), calls.len() - during, &bad_rows[..bad_rows.len().min(5)]));
    }

    let mut how: BTreeMap<Answering, usize> = BTreeMap::new();
    calls.iter().for_each(|c| *how.entry(c.how).or_default() += 1);
    let total: usize = kills.values().sum();
    let purges = ledger.taking.iter().filter(|t| t.purge && t.answered.is_some()).count();
    eprintln!("0091 killed, seed {seed}: {total} kills {kills:?}, {before_commit} between an answer of the stub and its commit");
    eprintln!("0091 killed: {} answered, {} unanswered; {} items, {entries:?} entries by project and {} revisions to be there; {} forgotten words, {purges} purges", ledger.answered, ledger.unanswered, ledger.written.len(), ledger.revisions.len(), gone.len());
    eprintln!("0091 killed: refused {:?}", ledger.refused);
    for (p, name) in ["A", "B"].iter().enumerate() {
        let tally = lock(&w.tally);
        let of: Vec<String> = tally.iter().filter(|(k, _)| k.0 == p).map(|((_, kind), [a, r, n, e])| format!("{kind} {a}/{r}/{n} ({e})")).collect();
        eprintln!("0091 killed: calls of project {name}, answered/refused/no answer (answered with an effect): {}", of.join(", "));
    }
    eprintln!("0091 killed: {during} calls before the drain");
    eprintln!("0091 killed: calls {how:?}, outcomes {outcomes:?}; {held_before} inputs held a word forgotten later or before");
    eprintln!("0091 killed: {} rows seen: by project {by_summary:?} summarized, {by_malformed:?} by two malformed answers, {by_forget:?} excused by a forget, {left_open:?} left open by the capture's limit; {} marks of the first project; drain {drained:?}, {:?} in all", rows.len(), marks.len(), t0.elapsed());
    let bad = lock(&w.bad);
    if !bad.is_empty() {
        // before what follows, which reads the database and could fail itself
        eprintln!("0091 killed, seed {seed} failed:\n{}", bad.join("\n"));
        diagnose(&w, &db, &calls, during, (drain, drained), (began, AHEAD));
    }
    assert!(bad.is_empty(), "0091 killed, seed {seed}:\n{}", bad.join("\n"));
    // the run reached what its checks speak of
    assert!(total >= 20, "{kills:?}");
    for p in [Place::Idle, Place::Hook, Place::Write, Place::Out, Place::Apply] {
        assert!(kills.contains_key(&p), "no kill counted as {p:?}: {kills:?}");
    }
    // what each project is to have reached. The first has no forget and no purge: every turn of it must end in a summary or two
    // malformed answers.
    let forgets = ledger.taking.iter().filter(|t| !t.purge && t.answered.is_some()).count();
    let mut reached: Vec<(String, bool)> = [
        ("10 summaries written", outcomes.get("written").is_some_and(|&n| n >= 10)),
        ("10 rows seen and then summarized", by_summary.iter().sum::<usize>() >= 10),
        ("a mark of project A", !marks.is_empty()),
        ("5 forgotten words", gone.len() >= 5),
        ("an answered forget of project B", forgets >= 1),
        ("an answered purge of project B", purges >= 1),
        ("a call that held a word forgotten later or before", held_before >= 1),
        ("an Apply kill after a usable answer", usable_apply >= 1),
        ("a summary written from an answer that the stub gave before the last kill", log.iter().any(|(n, o)| {
            matches!(o.as_str(), "written" | "skip") && as_said(*n, true) && call(*n).is_some_and(|c| c.answered.is_some_and(|a| a < last_killed))
        })),
    ]
    .map(|(what, met)| (what.to_string(), met))
    .into();
    for (p, (name, sid)) in [("A", "a"), ("B", "b")].into_iter().enumerate() {
        let of = [
            ("an answered item", ledger.written.iter().any(|x| x.project == p)),
            ("a handoff entry to be there", entries[p] >= 1),
            ("an answered revision", ledger.revisions.iter().any(|r| r.0.starts_with(sid))),
            ("a first malformed answer", malformed("malformed", sid) >= 1),
            ("a second malformed answer", malformed("skipped_malformed", sid) >= 1),
        ];
        reached.extend(of.map(|(what, met)| (format!("{what} of project {name}"), met)));
    }
    let missed: Vec<String> = reached.into_iter().filter(|r| !r.1).map(|r| r.0).collect();
    assert!(missed.is_empty(), "0091 killed, seed {seed}: not reached: {}", missed.join("; "));
    assert!(t0.elapsed() < RUN_LIMIT, "{:?}", t0.elapsed());
}
