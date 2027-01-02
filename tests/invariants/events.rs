//! The events: one enum, and one function that runs an event on the product and notes in the model what it did. Numbers in an
//! event choose among what is there when it runs, so that a sequence with events taken out still runs.
use crate::checks::{Call, Ledger, Mover, Outcome};
use crate::model::*;
use crate::world::*;
use membaton::hook::HookRequest;
use membaton::summarizer::backend::Failure;
use membaton::{delivery, mcp, summarizer};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// What the scripted summarizer does with a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Say {
    Write,
    Skip,
    Fail,
    Malformed,
    /// Writes, after an agent forgot something while the call was out.
    Stale,
    /// Writes into a new work.
    NewWork,
    /// Names another listed work.
    OtherWork,
    Limit,
    Setup,
    /// Writes, and says of its item that it replaces the first Known item: the one way that a candidate of the check call is not
    /// searched for anew. For the directed sequences, whose forget leaves the answer unapplied.
    Correct,
    /// Writes, takes out every open and next entry that it was shown, and says that the work is done.
    Done,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ev {
    Start(u8, u8),
    /// session, what the text holds: 0 plain, 1 the name "beta", 2 the name "alpha", 3 an item's title again, 4 words read elsewhere.
    Prompt(u8, u8),
    More(u8),
    Answer(u8),
    /// The host writes a record of the open turn to its transcript, and no hook runs.
    Write(u8),
    Stop(u8, bool),
    /// A prompt whose Stop is handled before it is captured.
    StopFirst(u8),
    /// A prompt whose capture comes after the next prompt of the session was captured.
    Overtaken(u8),
    /// An answer of the question tool that is captured after the Stop of its turn.
    AnswerAfterStop(u8),
    /// A prompt that no hook captured.
    Lost(u8),
    Recall(u8, u8),
    ReadOther(u8),
    Get(u8, u8),
    /// 0 new, 1 by id, 2 the same words again, 3 standing, 4 by topic.
    Upsert(u8, u8, u8),
    Retire(u8, u8),
    Forget(u8, u8),
    CliWrite(u8, u8),
    CliForget(u8, u8),
    Restore(u8),
    Purge(u8, u8),
    Close(u8, bool),
    HandoffEnd(u8),
    HandoffRestore(u8),
    Clear(u8),
    /// The clear of one work: the folder, and which.
    ClearWork(u8, u8),
    /// 0 an entry, 1 one that names an item, 2 an item's title, 3 an item's title in other words, 4 a new work, 5 another work.
    Edit(u8, u8, u8),
    /// The delivery check, with the block in the transcript or not.
    Check(u8, bool),
    Ack(u8),
    Move(u8),
    Foreign(u8),
    Off(u8),
    Backends(bool),
    /// One check of the summarizer: what it says, and events that run at the `n`th probe point of the call.
    Summ(Say, u8, Vec<Ev>),
    /// Minutes, hours, days, months forward.
    Later(u8, u8),
    /// Back under or over a day.
    Back(bool, u8),
    /// To an edge, and -1, 0 or 1 ms beside it.
    Edge(u8, i8),
    Tick,
    Prune,
    Restart,
    /// A check of the summarizer that the process does not survive: it dies at this probe point.
    Kill(u8),
    /// A hook after whose answer the process dies, before the capture.
    KillInHook(u8),
    /// The Stop of the last stopped turn once more, with another answer.
    LateAnswer(u8),
    /// The clock moves while the next tool call is under way.
    Inside(u8),
    /// A session that has had no hook yet works in this folder.
    Folder(u8, u8),
    /// The marked folder gets a repository.
    Grow,
    /// From now on the work that the daemon does after the session's hooks waits.
    Defer(u8),
    /// That work now.
    Work(u8),
    /// The session's hook tells its host process, which is recorded.
    Host(u8),
    /// That process ends; one is recorded first where none was.
    HostEnds(u8),
    /// The command line lists and shows everything.
    ListAll(u8),
    /// A purge while another program reads the database.
    PurgeBusy(u8, u8),
}

/// The fixed refusals of a recall of another project (mcp-tools, Another project), in the contract's order.
const REFUSALS: [&str; 5] = [
    "not read: what the user typed in this session cannot be checked now. Do not retry; tell the user.",
    "not read: the user has not typed that project name in this session. Ask the user to type it if they want that project searched; a name in a paste, a tool result or a chosen option does not count.",
    "that is this session's own project: leave `project` out",
    "not read: several open projects with memory have that name. Ask the user which one; `membaton project close` in the folders of the others leaves one.",
    "not read: no other open project of that name holds memory",
];

pub const POINTS: [&str; 5] = ["snapshot", "prepared", "attempt", "replied", "apply"];

pub struct Run {
    pub w: World,
    pub m: Model,
    pub l: Ledger,
    /// The clock moves inside the next stepped tool call.
    pub inside: Option<i64>,
    /// The latest wall clock of the sequence.
    pub latest: i64,
    forgets: u64,
    /// Per project, the count of forgets at the last one.
    forgot_at: [u64; 5],
    /// Calls that are out: the marks of their inputs and of their answers.
    out: Vec<(std::collections::BTreeSet<usize>, Vec<usize>)>,
    captured: std::collections::HashMap<usize, u64>,
    sent: Option<Vec<Vec<Hold>>>,
    stopped: [Option<u32>; 4],
    /// A block that its host did not get: the count of forgets then, and its marks.
    lost: [Option<(u64, std::collections::BTreeSet<usize>)>; 4],
    /// The texts of the turn under way that went to the daemon as prompts.
    of_turn: [std::collections::BTreeSet<usize>; 4],
    /// The holds that the replies of a run under way added: (mark, place, lifetime).
    stored: Vec<(usize, usize, i64)>,
    /// The sessions whose after-hook work waits, and what of it waits: the attribution, the Stop's work.
    defer: [bool; 4],
    waiting: [(bool, bool); 4],
    /// The rows' works as the call under way took them.
    /// The rows that were closed at the last snapshot.
    taken: std::collections::BTreeSet<(usize, i64)>,
    snapshot: BTreeMap<(usize, i64), Option<i64>>,
    /// The project of the last call.
    last_project: usize,
    /// The sessions that began a work by `handoff_edit`.
    began: [bool; 4],
    /// Another program reads the database.
    reading: bool,
    /// The last event stepped the clock back or to the end of something: the probes read every project.
    pub wide: bool,
    /// The hold of the words that the last answer copied.
    copy: Option<usize>,
}

impl Run {
    pub fn new(git: bool) -> Run {
        Run { w: World::new(git), m: Model::default(), l: Ledger::default(), inside: None, latest: EPOCH, forgets: 0, forgot_at: [0; 5], out: Vec::new(), captured: Default::default(), stopped: [None; 4], sent: None, lost: Default::default(), of_turn: Default::default(), stored: Vec::new(), defer: [false; 4], waiting: [(false, false); 4], snapshot: BTreeMap::new(), taken: Default::default(), last_project: 0, began: [false; 4], reading: false, wide: false, copy: None }
    }

    /// An event that was refused or found nothing to do: counted, so that one which never takes effect is seen.
    fn no(&mut self, why: impl std::fmt::Display) {
        // numbers differ from sequence to sequence
        let why: String = why.to_string().chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).take(70).collect();
        self.m.stats.add(format!("nothing: {why}"));
    }

    fn admin(&mut self, op: &str, cwd: usize, body: Value) -> Option<Value> {
        match self.w.admin(op, cwd, body) {
            Ok(v) => Some(v),
            Err(e) => {
                self.no(format!("{op} refused: {e}"));
                None
            }
        }
    }

    fn project(&self, s: usize) -> usize {
        self.w.project_of(self.w.ses[s].cwd)
    }

    /// The session's project: the one of its first registration.
    pub fn of(&self, s: usize) -> usize {
        self.m.sessions[s].project.unwrap_or(self.project(s))
    }

    fn read_clock(&mut self) -> i64 {
        self.latest = self.latest.max(self.w.w);
        self.m.clock.read(self.w.w)
    }

    fn text(&mut self, place: &str) -> (usize, String) {
        let n = self.m.new_mark();
        (n, format!("{} {place}", word(n)))
    }

    /// Notes what a hook printed, and does what the daemon does after it.
    fn after_hook(&mut self, s: usize, r: membaton::hook::HookResponse) {
        let p = self.of(s);
        self.shown(s, p, None, Chan::Shown, "a hook's output", &r.output);
        self.resent(s);
        if !r.output.is_empty() {
            self.w.ses[s].block = Some(r.output.clone());
            self.w.ses[s].ack = Some((r.seq, r.doc));
        }
        if self.defer[s] {
            self.waiting[s].0 = true;
        } else {
            summarizer::turn::attribute_at(&self.w.core, self.w.w).unwrap();
        }
    }

    /// The work after the hooks of `s` that waited.
    pub fn work(&mut self, s: usize) {
        let (attribute, stop) = std::mem::take(&mut self.waiting[s]);
        self.defer[s] = false;
        if attribute {
            summarizer::turn::attribute_at(&self.w.core, self.w.w).unwrap();
        }
        if stop {
            self.stop_work(s);
        }
        if attribute || stop {
            self.m.stats.add("state: work after a hook run later");
        }
    }

    /// A Stop, which prints nothing.
    fn check_silent(&mut self, output: &str) {
        if !output.is_empty() {
            self.m.fail("stop", format!("a Stop printed: {output}"));
        }
    }

    /// Notes that a hook of `s` gave a lost block once more.
    fn resent(&mut self, s: usize) {
        let Some((forgets, block)) = &self.lost[s] else { return };
        let again: i64 = self.w.core.conn().query_row("SELECT count(*) FROM delivery WHERE session_id=?1 AND attempt>1 AND served_ms=?2", (&self.w.ses[s].id, self.w.w), |r| r.get(0)).unwrap();
        if again == 0 {
            return;
        }
        if self.forgets > *forgets && block.iter().any(|&m| self.m.holds[m].iter().any(|h| h.kind == Kind::Item && h.gone)) {
            self.m.stats.add("state: a block sent again after a forget");
        }
        let now = self.m.clock.now;
        if block.iter().any(|&m| self.m.holds[m].iter().any(|h| h.kind == Kind::Item && h.until.is_some_and(|u| u <= now))) {
            self.m.stats.add("state: a block sent again after an expiry");
        }
        self.lost[s] = None;
    }

    /// A text given to session `s`: checked, and the items in it are shown to it from now on.
    pub fn shown(&mut self, s: usize, project: usize, other: Option<usize>, chan: Chan, what: &str, text: &str) {
        self.m.served(project, other, chan, what, text);
        if text.contains("\" is another project with stored memory") {
            self.m.stats.add("exception: the line on another project");
        }
        // a session is given an item where the item itself stands, not where a document's entry or a turn says its words (storage,
        // forget: the sessions that wrote a row or have an `item_shown` row)
        // and where a document's entry records it (injection, what a session is given)
        // and where a line of another work quotes such an entry (injection, works beside the document)
        let work_line = |l: &str| l.strip_prefix("- ").and_then(|l| l.split_once(": ")).is_some_and(|(id, _)| id.parse::<i64>().is_ok());
        for line in text.split("\\n").flat_map(|l| l.split('\n')).filter(|l| (work_line(l) || ["] (agent) ", "] (user) ", "] (summary) "].iter().any(|t| l.contains(t))) && !l.contains(" in other words")) {
            let recorded: Vec<usize> = marks(line).into_iter().flat_map(|m| self.m.holds[m].iter().filter(|h| h.kind == Kind::Entry && !h.gone).filter_map(|h| h.chain).collect::<Vec<_>>()).collect();
            for c in recorded {
                self.m.chains[c].seen_by.insert(s);
            }
        }
        let given: std::collections::BTreeSet<usize> = text
            .split("\\n")
            .flat_map(|l| l.split('\n'))
            .filter(|l| !["] (agent) ", "] (user) ", "] (summary) "].iter().any(|t| l.contains(t)))
            .flat_map(|l| marks(l).into_iter().filter(move |&m| ["title", "body", "learned"].iter().any(|p| l.split(&format!("{} {p}", word(m))).skip(1).any(|after| !after.starts_with(" in other words") && !after.starts_with(" once more")))))
            .collect();
        for mark in marks(text) {
            if !given.contains(&mark) {
                continue;
            }
            let chains: Vec<usize> = self.m.holds[mark].iter().filter_map(|h| h.chain).collect();
            for c in chains {
                self.m.chains[c].seen_by.insert(s);
            }
            if other.is_some() && self.m.holds[mark].iter().any(|h| Some(h.project) == other) {
                self.m.sessions[s].read.insert(mark);
            }
        }
    }

    fn register(&mut self, s: usize) {
        if self.m.sessions[s].project.is_none() && self.w.session(s).is_some() {
            self.m.sessions[s].project = Some(self.project(s));
            if [3, 4].iter().all(|&p| self.m.sessions.iter().any(|x| x.project == Some(p))) {
                self.m.stats.add("state: one worktree id under two projects");
            }
        }
    }

    fn registered(&self, s: usize) -> bool {
        self.m.sessions[s].project.is_some() && !self.m.sessions[s].off && self.w.session(s).is_some()
    }

    fn pick_chain(&self, n: u8, f: impl Fn(&Chain) -> bool) -> Option<usize> {
        let c: Vec<usize> = (0..self.m.chains.len()).filter(|&i| f(&self.m.chains[i])).collect();
        (!c.is_empty()).then(|| c[n as usize % c.len()])
    }

    fn forgot(&mut self, c: usize, root: i64) {
        let project = self.m.chains[c].project;
        self.forgets += 1;
        self.forgot_at[project] = self.forgets;
        let words: Vec<usize> = self.m.chains[c].rows.iter().map(|r| r.word).collect();
        // no result of a summary sent before the forget, with such text in its input, is applied (R1)
        if !self.out.is_empty() {
            self.m.stats.add("state: a forget during a call");
        }
        for (input, answer) in self.out.clone() {
            if words.iter().any(|w| input.contains(w)) {
                self.m.stats.add("a forget of a text that a call holds");
                for a in answer {
                    self.m.holds[a] = Vec::new();
                    self.m.hold(a, project, Kind::Barred, None, None);
                }
            }
        }
        self.m.forgot(c, root);
    }

    /// The closed turns that a forget of chain `c` consumes: those of the sessions that wrote or were shown it.
    fn forget_consumes(&mut self, c: usize) {
        let seen = self.m.chains[c].seen_by.clone();
        if self.l.rows.iter().any(|(k, r)| seen.contains(&k.0) && r.closed) {
            self.m.stats.add("state: a forget with waiting turns of a session that was shown the item");
        }
        let reach: std::collections::BTreeSet<usize> = seen.iter().chain(&self.m.chains[c].maybe).copied().collect();
        self.l.causes.forgot.extend(self.l.rows.iter().filter(|(k, r)| reach.contains(&k.0) && r.closed).map(|(k, _)| *k));
        self.l.causes.must_consume.extend(self.l.rows.iter().filter(|(k, r)| seen.contains(&k.0) && r.closed).map(|(k, _)| *k));
    }

    fn call_tool(&mut self, s: usize, what: &str, other: Option<usize>, chan: Chan, call: impl FnOnce(&membaton::core::Core, &membaton::scope::Session, &dyn Fn() -> i64) -> Result<String, String> + Send) -> Option<Result<String, String>> {
        let ses = self.w.session(s)?;
        let clock = std::sync::atomic::AtomicI64::new(self.w.w);
        let jump = self.inside.take().map(|by| self.w.w + by);
        let at = &clock;
        let (core, port) = self.w.wires();
        let r = stepped(
            core,
            port,
            move |core| call(core, &ses, &|| at.load(std::sync::atomic::Ordering::SeqCst)),
            |_| {
                if let Some(j) = jump {
                    at.store(j, std::sync::atomic::Ordering::SeqCst);
                }
                Rep::Go
            },
        )?;
        let text = match &r {
            Ok(t) | Err(t) => t.clone(),
        };
        if let Err(e) = &r {
            self.no(format!("{what} refused: {e}"));
        }
        let p = self.of(s);
        let moved = jump.filter(|&j| clock.load(std::sync::atomic::Ordering::SeqCst) == j);
        // a step back of the clock that is accepted while the call runs sets `:now` back for what the call still reads (storage, lifetime
        // rule 7): what it gave is then judged there, else at the time it began with
        let back = moved.is_some_and(|j| self.m.clock.clone().read(j) < self.m.clock.now);
        if !back {
            self.shown(s, p, other, chan, what, &text);
        }
        if let Some(j) = moved {
            self.w.w = j;
            self.read_clock();
            self.m.stats.add("state: the clock moved inside a call");
        }
        if back {
            self.shown(s, p, other, chan, what, &text);
            self.m.stats.add("state: a step back accepted inside a call");
        }
        Some(r)
    }

    /// A prune ran: the clocks that it could go by.
    fn pruned(&mut self) {
        let look = self.look();
        self.l.causes.prunes.push(look);
    }

    fn look(&self) -> crate::checks::Look {
        crate::checks::Look { now: self.m.clock.now, hold_until: self.m.clock.hold_until, pending: self.m.clock.pending(), wall: self.w.w, last: std::array::from_fn(|i| self.w.ses[i].last.get()) }
    }

    pub fn run(&mut self, ev: &Ev) {
        // a session whose host ended goes on in a new process with its next hook, and only with one that the event sends
        let back = match ev {
            Ev::Start(s, _) | Ev::Prompt(s, _) | Ev::More(s) | Ev::Stop(s, _) | Ev::StopFirst(s) | Ev::Overtaken(s) | Ev::AnswerAfterStop(s) | Ev::Move(s) | Ev::Foreign(s) | Ev::LateAnswer(s) | Ev::Off(s) | Ev::KillInHook(s) | Ev::Host(s) | Ev::HostEnds(s) if self.w.ses[*s as usize].ended => Some(*s as usize),
            _ => None,
        };
        let revived = back.map(|s| {
            self.w.ses[s].ended = false;
            self.w.start_host(s);
            let dead = std::mem::replace(&mut self.l.dead[s], false);
            (s, dead, self.w.ses[s].registered.get())
        });
        self.event(ev);
        if let Some((s, dead, before)) = revived
            && self.w.ses[s].registered.get() == before
        {
            (self.w.ses[s].proc, self.w.ses[s].ended, self.l.dead[s]) = (None, true, dead);
        }
    }

    fn event(&mut self, ev: &Ev) {
        self.read_clock();
        self.l.began_at = self.m.clock.now;
        let look = self.look();
        self.l.looks.push(look);
        // the session whose hook this is, if a hook: its closes are at this time
        let hooked = match ev {
            Ev::Start(s, _) | Ev::Prompt(s, _) | Ev::More(s) | Ev::Answer(s) | Ev::Stop(s, _) | Ev::StopFirst(s) | Ev::Overtaken(s) | Ev::AnswerAfterStop(s) | Ev::Move(s) | Ev::Foreign(s) | Ev::LateAnswer(s) | Ev::Off(s) | Ev::KillInHook(s) | Ev::Host(s) | Ev::HostEnds(s) => Some(*s as usize),
            _ => None,
        };
        if let Ev::Prompt(s, _) = ev {
            self.l.causes.prompted = Some(*s as usize);
        }
        if let Ev::HostEnds(s) = ev {
            self.l.dead[*s as usize] = true;
        }
        if matches!(ev, Ev::Summ(..) | Ev::Kill(_)) {
            self.l.summarized.clear();
            self.l.stood_early = None;
        }
        self.l.mover = match ev {
            Ev::Edit(s, ..) => Mover::Edit(*s as usize),
            Ev::Summ(..) | Ev::Kill(_) => Mover::Summary,
            Ev::Tick | Ev::Prune => Mover::Prune,
            _ if hooked.is_some() => Mover::Hook,
            _ => Mover::Fixed,
        };
        self.l.hooked = hooked.filter(|_| !matches!(ev, Ev::Host(_) | Ev::HostEnds(_)));
        let unbound: Option<usize> = hooked.filter(|&s| self.w.session(s).is_none_or(|x| self.w.work_of(x.host, &x.session_id).is_none()));
        // a step of the clock back, or to the very end of something: every project is read then
        self.wide = matches!(ev, Ev::Edge(_, 0) | Ev::Back(..));
        match ev {
            Ev::Start(s, source) => {
                let s = *s as usize;
                let mut r = self.w.req(s, "session-start");
                r.source = Some(["startup", "resume", "clear", "compact"][*source as usize % 4].into());
                // the host has made its record by then, so that the path is stored
                self.w.record(s, &[]);
                let a = self.w.hook(s, &r);
                // a driver whose sessions are refused would check nothing
                if !a.excluded && !self.m.sessions[s].off && self.w.session(s).is_none() {
                    self.m.fail("driver", format!("the start of s{s} registered no session: {:?}", a.log));
                }
                self.register(s);
                self.after_hook(s, a);
            }
            Ev::Prompt(s, flavor) => self.prompt(*s as usize, *flavor, None),
            Ev::StopFirst(s) => {
                let s = *s as usize;
                if self.w.ses[s].turn.is_none() {
                    self.prompt(s, 0, Some("capture"));
                }
            }
            Ev::Overtaken(s) => self.overtaken(*s as usize),
            Ev::Lost(s) => {
                let s = *s as usize;
                self.w.ses[s].prompts += 1;
                let (_, t) = self.text("prompt");
                self.w.ses[s].turn = None;
                self.w.typed(s, &t);
            }
            Ev::KillInHook(s) => {
                let s = *s as usize;
                self.w.ses[s].prompts += 1;
                let (mark, t) = self.text("prompt");
                self.turn_mark(mark, self.of(s));
                let mut r = self.w.req(s, "prompt");
                r.rid = self.w.rid(s, self.w.ses[s].prompts);
                r.prompt = Some(t.clone().into());
                let host = self.w.ses[s].host;
                let at = self.w.w;
                let (core, port) = self.w.wires();
                let died = stepped(core, port, move |c| drop(c.hook_at(host, &r, at)), |m| match m {
                    Msg::Probe(p) if p == "capture" => Rep::Die,
                    _ => Rep::Go,
                });
                if died.is_none() {
                    self.m.stats.add("state: a restart between the transactions of a hook");
                    self.w.restart();
                }
                // what the answer would have held is not seen
                let p = self.of(s);
                for c in self.m.chains.iter_mut().filter(|c| c.project == p) {
                    c.maybe.insert(s);
                }
                self.w.ses[s].turn = None;
                self.w.typed(s, &t);
                self.register(s);
            }
            Ev::More(s) => {
                let s = *s as usize;
                let Some(n) = self.w.ses[s].turn else { return self.no("more: no open turn") };
                let (mark, t) = self.text("further");
                self.turn_mark(mark, self.of(s));
                let mut r = self.w.req(s, "prompt");
                r.rid = self.w.rid(s, n);
                r.prompt = Some(t.clone().into());
                let a = self.w.hook(s, &r);
                self.w.typed(s, &t);
                // a further message is taken only while a row of its turn is held (summarizer-runs, capture)
                if self.l.rows.iter().any(|(k, r)| k.0 == s && !r.marks.is_disjoint(&self.of_turn[s])) {
                    self.of_turn[s].insert(mark);
                    self.expect_row(s, mark);
                }
                self.after_hook(s, a);
            }
            Ev::Answer(s) => {
                let s = *s as usize;
                let Some(n) = self.w.ses[s].turn else { return self.no("answer: no open turn") };
                if self.w.ses[s].host != membaton::scope::Host::Claude {
                    return self.no("answer: not Claude");
                }
                let (mark, r) = self.answer_req(s, n);
                let a = self.w.hook(s, &r);
                // the host records what was chosen, after the hook
                self.w.typed(s, &format!("{} chosen", word(mark)));
                self.after_hook(s, a);
            }
            Ev::Write(s) => {
                let s = *s as usize;
                if self.w.ses[s].turn.is_none() {
                    return self.no("write: no open turn");
                }
                self.w.working(s);
            }
            Ev::AnswerAfterStop(s) => {
                let s = *s as usize;
                let Some(n) = self.w.ses[s].turn else { return self.no("answer after stop: no open turn") };
                if self.w.ses[s].host != membaton::scope::Host::Claude || !self.registered(s) {
                    return self.no("answer after stop: not Claude or not registered");
                }
                let (_, r) = self.answer_req(s, n);
                let (stop, said) = self.stop_req(s, n, true);
                // the host has written the end of the turn by the time its Stop is handled
                if let Some(a) = &said {
                    self.w.said(s, a);
                }
                let host = self.w.ses[s].host;
                let at = self.w.w;
                let mut done = false;
                let mut printed = String::new();
                let (core, port) = self.w.wires();
                let out = stepped(core, port, move |c| c.hook_at(host, &r, at), |m| {
                    if matches!(&m, Msg::Probe(p) if p == "capture") && !done {
                        done = true;
                        printed = self.w.hook(s, &stop).output;
                    }
                    Rep::Go
                });
                self.check_silent(&printed);
                if done {
                    self.m.stats.add("state: an answer captured after the Stop of its turn");
                    self.closes(s);
                    self.closed_by_its_stop(s);
                }
                self.w.ses[s].turn = None;
                if let Some(a) = out {
                    self.after_hook(s, a);
                }
            }
            Ev::Stop(s, answer) => {
                let s = *s as usize;
                let Some(n) = self.w.ses[s].turn.take() else { return self.no("stop: no open turn") };
                self.stopped[s] = Some(n);
                let (r, said) = self.stop_req(s, n, *answer);
                if let Some(a) = &said {
                    self.w.said(s, a);
                }
                let a = self.w.hook(s, &r);
                self.check_silent(&a.output);
                self.closes(s);
                self.closed_by_its_stop(s);
                self.after_hook(s, a);
                self.after_stop(s);
            }
            Ev::Recall(s, pick) => {
                let s = *s as usize;
                if !self.registered(s) {
                    return;
                }
                let mark = (!self.m.holds.is_empty() && *pick % 4 != 0).then(|| word(*pick as usize * 7 % self.m.holds.len()));
                let args = json!({"query": mark, "limit": 10});
                self.call_tool(s, "memory_recall", None, Chan::Shown, move |c, ses, clock| mcp::memory_recall_call(c, ses, serde_json::from_value(args).unwrap(), clock));
            }
            Ev::ReadOther(s) => self.read_other(*s as usize),
            Ev::Get(s, pick) => {
                let s = *s as usize;
                if !self.registered(s) {
                    return;
                }
                let p = self.of(s);
                let Some(c) = self.pick_chain(*pick, |c| c.project == p) else { return };
                let id = self.m.chains[c].rows[*pick as usize % self.m.chains[c].rows.len()].id;
                self.get(s, id);
            }
            Ev::Upsert(s, mode, pick) => self.upsert(*s as usize, *mode % 5, *pick),
            Ev::Retire(s, pick) => self.retire(*s as usize, *pick),
            Ev::Forget(s, pick) => {
                let s = *s as usize;
                if !self.registered(s) {
                    return;
                }
                let (p, now) = (self.of(s), self.m.clock.now);
                let Some(c) = self.pick_chain(*pick, |c| c.project == p && !c.user && !c.standing && c.live(now)) else { return self.no("forget: no live agent item") };
                let id = self.m.chains[c].head().id;
                let r = self.call_tool(s, "memory_forget", None, Chan::Shown, move |core, ses, clock| mcp::memory_forget_call(core, ses, serde_json::from_value(json!({"id": id})).unwrap(), clock));
                if let Some(Ok(t)) = r {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    self.forget_consumes(c);
                    // the root is the row that the forget named
                    assert!(v["forgotten"].is_array(), "{t}");
                    self.forgot(c, id);
                }
            }
            Ev::CliWrite(cwd, pick) => {
                let cwd = *cwd as usize % 4;
                let p = self.w.project_of(cwd);
                let now = self.m.clock.now;
                let replace = (*pick % 3 == 0).then(|| self.pick_chain(*pick, |c| c.project == p && c.live(now) && !c.standing)).flatten();
                let mark = self.m.new_mark();
                let topic = format!("t-{mark}");
                let mut body = json!({"kind": (["fact", "decision", "lesson"][*pick as usize % 3]), "topic": topic, "title": format!("{} title", word(mark)), "body": format!("{} body", word(mark))});
                if let Some(c) = replace {
                    body["replace"] = json!(self.m.chains[c].head().id);
                    body["topic"] = json!(self.m.chains[c].topic);
                    body["kind"] = json!(self.m.chains[c].kind);
                }
                if let Some(v) = self.admin("item-add", cwd, body) {
                    let id = v["id"].as_i64().unwrap();
                    let topic = v["topic"].as_str().map(str::to_string);
                    self.m.wrote(replace, p, id, mark, ["fact", "decision", "lesson"][*pick as usize % 3], topic, true, false, None);
                }
            }
            Ev::CliForget(cwd, pick) => {
                let cwd = *cwd as usize % 4;
                let p = self.w.project_of(cwd);
                let Some(c) = self.pick_chain(*pick, |c| c.project == p && c.forgot.is_none() && !c.purged) else { return self.no("cli forget: no item") };
                let id = self.m.chains[c].head().id;
                if let Some(v) = self.admin("forget", cwd, json!({"id": id})) {
                    self.forget_consumes(c);
                    self.forgot(c, v["root_id"].as_i64().unwrap());
                }
            }
            Ev::Restore(pick) => {
                let Some(c) = self.pick_chain(*pick, |c| c.forgot.is_some() && !c.purged) else { return self.no("restore: nothing forgotten") };
                let (p, root, end) = (self.m.chains[c].project, self.m.chains[c].root, self.m.chains[c].forgot.unwrap().1);
                let cwd = [0, 2, 3][p];
                let late = self.m.clock.now >= end;
                match self.w.admin("restore", cwd, json!({"root_id": root})) {
                    Ok(_) if late => self.m.fail("R1", format!("a restore succeeded {} ms after its grace", self.m.clock.now - end)),
                    Ok(_) => {
                        self.m.stats.add("state: a restore within the grace");
                        self.m.stats.add("exception: restore within its grace");
                        self.m.restored(c);
                    }
                    Err(_) if late => self.m.stats.add("state: a restore after the grace"),
                    Err(e) => self.no(format!("restore refused: {e}"))
                }
            }
            Ev::Purge(cwd, pick) => self.purge(*cwd as usize % 4, *pick),
            Ev::Close(cwd, close) => {
                let cwd = *cwd as usize % 4;
                if self.admin("project-reads", cwd, json!({"action": if *close { "close" } else { "open" }})).is_some() {
                    self.m.closed[self.w.project_of(cwd)] = *close;
                }
            }
            Ev::HandoffEnd(cwd) => {
                let cwd = *cwd as usize % 4;
                // the user ends a work that `handoff list` names in this folder: the first that the command takes
                let ids = self.w.works();
                for id in ids {
                    if self.l.ended.iter().any(|e| e.0 == id) {
                        continue;
                    }
                    if self.w.admin("handoff-work", cwd, json!({"action": "end", "work": id})).is_ok() {
                        self.m.stats.add("user ended a work");
                        self.l.ended.push((id, self.m.clock.now));
                        return;
                    }
                }
                self.no("handoff end: no work of this project");
            }
            Ev::HandoffRestore(cwd) => {
                let cwd = *cwd as usize % 4;
                for i in 0..self.l.ended.len() {
                    let id = self.l.ended[i].0;
                    if self.w.admin("handoff-work", cwd, json!({"action": "restore", "work": id})).is_ok() {
                        self.l.ended.remove(i);
                        self.m.stats.add("a work restored");
                        return;
                    }
                }
                self.no("handoff restore: no ended work of this project");
            }
            Ev::Clear(cwd) => {
                let cwd = *cwd as usize % 4;
                if self.admin("handoff-clear", cwd, json!({})).is_some() {
                    let worktree = self.w.worktree(cwd);
                    let waiting: Vec<(usize, i64)> = self.l.rows.iter().filter(|(_, r)| r.closed && self.w.worktree(r.cwd) == worktree).map(|(k, _)| *k).collect();
                    self.l.causes.cleared.extend(waiting);
                    // the user begins the content anew
                    self.l.begun.retain(|_, x| x.2 != worktree);
                }
            }
            Ev::ClearWork(cwd, pick) => {
                let cwd = *cwd as usize % 4;
                let mut ids = self.w.works();
                if !ids.is_empty() {
                    let by = *pick as usize % ids.len();
                    ids.rotate_left(by);
                }
                for id in ids {
                    if self.w.admin("handoff-work", cwd, json!({"action": "clear", "work": id})).is_ok() {
                        let waiting: Vec<(usize, i64)> = self.l.rows.iter().filter(|(_, r)| r.closed && r.work_is(id)).map(|(k, _)| *k).collect();
                        self.l.causes.cleared_work.extend(waiting);
                        self.l.causes.cleared_one = true;
                        self.l.begun.remove(&id);
                        return;
                    }
                }
                self.no("handoff clear --work: no work of this project");
            }
            Ev::Edit(s, mode, pick) => self.edit(*s as usize, *mode % 6, *pick),
            Ev::Check(s, there) => {
                let s = *s as usize;
                let Some(block) = self.w.ses[s].block.clone() else { return self.no("check: no block") };
                if *there {
                    self.w.delivered(s, &block);
                } else {
                    self.lost[s] = Some((self.forgets, marks(&block)));
                }
                delivery::check_session(&self.w.core, self.w.ses[s].host, &self.w.ses[s].id, self.w.w, self.w.w).unwrap();
            }
            Ev::Ack(s) => {
                let s = *s as usize;
                let Some((seq, doc)) = self.w.ses[s].ack.take() else { return self.no("ack: nothing to acknowledge") };
                if seq.is_none() && doc.is_none() {
                    return self.no("ack: nothing to acknowledge");
                }
                let mut r = self.w.req(s, "ack");
                (r.seq, r.doc) = (seq, doc);
                let a = self.w.hook(s, &r);
                self.shown(s, self.of(s), None, Chan::Shown, "the answer to an ack", &a.output);
            }
            Ev::Move(s) => {
                let s = *s as usize;
                // between the two worktrees of the one project
                if self.w.ses[s].cwd < 2 {
                    self.w.ses[s].cwd = 1 - self.w.ses[s].cwd;
                    self.prompt(s, 0, None);
                    self.m.stats.add("state: a hook from another worktree");
                } else {
                    self.no("move: a project with one worktree");
                }
            }
            Ev::Foreign(s) => {
                let s = *s as usize;
                if !self.registered(s) {
                    return;
                }
                let keep = self.w.ses[s].cwd;
                self.w.ses[s].cwd = if self.of(s) == 0 { 2 } else { 0 };
                let r = self.w.req(s, "session-start");
                let a = self.w.hook(s, &r);
                self.w.ses[s].cwd = keep;
                self.after_hook(s, a);
                self.m.stats.add("state: a hook from another project");
            }
            Ev::Off(s) => {
                let s = *s as usize;
                let mut r = self.w.req(s, "prompt");
                r.off = true;
                let a = self.w.hook(s, &r);
                if a.excluded {
                    if !self.out.is_empty() {
                        self.m.stats.add("state: memory off during a call");
                    }
                    self.switched_off(s);
                } else {
                    self.no("memory off: not confirmed");
                }
                self.after_hook(s, a);
            }
            Ev::Backends(on) => {
                self.w.write_settings(*on);
                self.l.backends = *on;
                summarizer::check(&self.w.core, &|| self.w.w);
            }
            Ev::Summ(say, point, during) => self.summarize(*say, *point, during),
            Ev::Later(unit, n) => {
                let (step, name) = [(60_000, "minutes"), (HOUR, "hours"), (DAY, "days"), (30 * DAY, "months")][*unit as usize % 4];
                self.w.w += step * (1 + *n as i64 % if *unit % 4 == 3 { 3 } else { 20 });
                self.m.stats.add(format!("state: the clock forward by {name}"));
                self.read_clock();
            }
            Ev::Back(over, n) => {
                let by = if *over { 2 * DAY + *n as i64 % 8 * DAY } else { HOUR + *n as i64 % 20 * HOUR };
                self.w.w -= by;
                self.m.stats.add(if *over { "state: the clock back over a day" } else { "state: the clock back under a day" });
                self.read_clock();
            }
            Ev::Edge(pick, delta) => self.edge(*pick, *delta),
            Ev::Tick => {
                let home = membaton::daemon::Home { dir: self.w.home.clone(), test: true };
                self.w.core.tick(&home, self.w.w);
                self.pruned();
            }
            Ev::Prune => {
                // the command accepts a pending jump
                if self.m.clock.pending() {
                    self.m.clock.accept(self.w.w);
                }
                self.admin("prune", 0, json!({}));
                self.pruned();
            }
            Ev::Restart => self.w.restart(),
            Ev::Kill(point) => {
                let at = POINTS[*point as usize % 5];
                let clock = self.w.w;
                let (core, port) = self.w.wires();
                let died = stepped(core, port, move |c| summarizer::check(c, &|| clock), move |m| match m {
                    Msg::Probe(p) if p == at => Rep::Die,
                    Msg::Call(..) => Rep::Answer(Err(Failure::Transient("killed".into()))),
                    _ => Rep::Go,
                });
                if died.is_none() {
                    self.w.restart();
                }
            }
            Ev::Inside(unit) => self.inside = Some([HOUR, DAY, 40 * DAY][*unit as usize % 3]),
            Ev::Folder(s, cwd) => {
                let s = *s as usize;
                // before its first hook: a session's project is that of its registration
                if self.m.sessions[s].project.is_some() {
                    self.no("folder: the session is registered");
                } else {
                    let cwd = *cwd as usize % 5;
                    if cwd == GROWS {
                        std::fs::create_dir_all(self.w.grows()).unwrap();
                        std::fs::write(self.w.grows().join(".membaton"), "").unwrap();
                    }
                    self.w.ses[s].cwd = cwd;
                }
            }
            Ev::Grow => {
                if self.w.git && !self.w.grown && self.w.grows().is_dir() {
                    crate::common::new_repo(&self.w.grows());
                    self.w.grown = true;
                } else {
                    self.no("grow: no marked folder, or grown");
                }
            }
            Ev::LateAnswer(s) => {
                let s = *s as usize;
                let Some(n) = self.stopped[s] else { return self.no("late answer: no stopped turn") };
                let (r, said) = self.stop_req(s, n, true);
                let a = self.w.hook(s, &r);
                self.check_silent(&a.output);
                self.after_hook(s, a);
                // counted where the held row took it
                let word = said.map(|t| word(*marks(&t).iter().next().unwrap())).unwrap_or_default();
                let took: i64 = self.w.core.conn().query_row("SELECT count(*) FROM turn WHERE instr(coalesce(answer,''), ?1)", [&word], |r| r.get(0)).unwrap();
                if took > 0 {
                    self.m.stats.add("state: an answer late");
                }
            }
            Ev::Defer(s) => self.defer[*s as usize] = true,
            Ev::Work(s) => self.work(*s as usize),
            Ev::Host(s) => self.host(*s as usize),
            Ev::HostEnds(s) => {
                let s = *s as usize;
                if self.w.ses[s].proc.is_none() {
                    self.host(s);
                }
                self.w.ses[s].proc = None;
                self.w.ses[s].ended = true;
                self.w.ses[s].turn = None;
                self.m.stats.add("a host process ended");
            }
            Ev::ListAll(cwd) => {
                let cwd = *cwd as usize % 4;
                let list = self.admin("list", cwd, json!({"all": true})).map(|v| v.to_string()).unwrap_or_default();
                // user output, which the rules do not speak of
                if self.m.gone_marks().iter().any(|&m| list.contains(&crate::model::word(m))) {
                    self.m.stats.add("exception: list --all gives a forgotten text to the user");
                }
            }
            Ev::PurgeBusy(cwd, pick) => {
                let other = rusqlite::Connection::open(self.w.db()).unwrap();
                other.execute_batch("BEGIN; SELECT count(*) FROM memory;").unwrap();
                self.reading = true;
                self.purge(*cwd as usize % 4, *pick);
                self.reading = false;
                other.execute_batch("COMMIT").unwrap();
            }
        }
        if let Some(s) = unbound {
            self.bound_by_a_hook(s);
        }
    }

    fn host(&mut self, s: usize) {
        self.w.start_host(s);
        let mut r = self.w.req(s, "session-start");
        r.source = Some("resume".into());
        self.w.record(s, &[]);
        let a = self.w.hook(s, &r);
        self.register(s);
        self.after_hook(s, a);
    }

    /// A hook that bound the session to the only work of its worktree gave its turns without a work that work (scope-session, which
    /// work, 3).
    fn bound_by_a_hook(&mut self, s: usize) {
        let Some(ses) = self.w.session(s) else { return };
        let Some(work) = self.w.work_of(ses.host, &ses.session_id) else { return };
        let conn = self.w.core.conn();
        let only: bool = conn.query_row("SELECT count(*)=1 AND max(id)=?2 AND max(coalesce(ended_ms, done_ms)) IS NULL FROM handoff WHERE worktree_id=?1", (&ses.worktree_id, work), |r| r.get(0)).unwrap();
        let left: i64 = conn.query_row("SELECT count(*) FROM turn WHERE host=?1 AND session_id=?2 AND worktree_id=?3 AND work_id IS NULL", (ses.host.as_str(), &ses.session_id, &ses.worktree_id), |r| r.get(0)).unwrap();
        drop(conn);
        if only && left > 0 && !self.m.sessions[s].off {
            self.m.fail("work", format!("s{s} was bound to the only work {work} of its worktree and {left} of its turns still have none"));
        }
    }

    fn expect_row(&mut self, s: usize, mark: usize) {
        if self.registered(s) && self.l.backends {
            self.l.causes.expect.push((s, mark));
        }
    }

    pub fn switched_off(&mut self, s: usize) {
        self.m.sessions[s].off = true;
        self.l.causes.off.insert(s);
        self.w.ses[s].turn = None;
        self.waiting[s] = (false, false);
        self.register(s);
    }

    fn prompt(&mut self, s: usize, flavor: u8, stop_at: Option<&str>) {
        self.w.ses[s].prompts += 1;
        let n = self.w.ses[s].prompts;
        let (mark, mut text) = self.text("prompt");
        self.of_turn[s] = [mark].into();
        let p = self.of(s);
        self.turn_mark(mark, p);
        // an item's words that the prompt says: they stand in its row, where one is made
        let mut said = None;
        match flavor % 6 {
            // nothing that a summary could take: the row that it makes has no eligible text
            5 => {
                // the word stands behind what makes the host's record an interrupt
                text = format!("[Request interrupted by user] {text}");
            }
            1 => {
                text.push_str(" about beta today");
                self.m.sessions[s].typed.insert("beta");
            }
            2 => {
                text.push_str(" about alpha today");
                self.m.sessions[s].typed.insert("alpha");
            }
            3 => {
                if let Some(c) = self.pick_chain(n as u8, |c| c.project == p) {
                    let w = self.m.chains[c].head().word;
                    text.push_str(&format!(" and {} title once more", word(w)));
                    said = Some(w);
                }
            }
            4 => {
                if let Some(&w) = self.m.sessions[s].read.iter().next() {
                    text.push_str(&format!(" and {} as read", word(w)));
                    said = Some(w);
                }
            }
            _ => {}
        }
        let mut r = self.w.req(s, "prompt");
        r.rid = self.w.rid(s, n);
        r.prompt = Some(text.clone().into());
        // the predecessor closes with this prompt
        self.closes(s);
        let a = match stop_at {
            None => {
                let a = self.w.hook(s, &r);
                if flavor % 6 != 5 {
                    self.expect_row(s, mark);
                }
                if let Some(w) = said
                    && self.registered(s)
                    && self.l.backends
                {
                    self.m.hold(w, p, Kind::Turn, None, None);
                }
                a
            }
            Some(point) => {
                let (stop, _) = self.stop_req(s, n, true);
                let mut printed = String::new();
                let host = self.w.ses[s].host;
                let at = self.w.w;
                let mut done = false;
                let point = point.to_string();
                let (core, port) = self.w.wires();
                let a = stepped(core, port, move |c| c.hook_at(host, &r, at), |m| {
                    if matches!(&m, Msg::Probe(p) if *p == point) && !done {
                        done = true;
                        printed = self.w.hook(s, &stop).output;
                    }
                    Rep::Go
                });
                self.check_silent(&printed);
                if done && self.registered(s) {
                    self.m.stats.add("state: a prompt captured after the Stop of its turn");
                    self.expect_row(s, mark);
                    self.closes(s);
                    self.closed_by_its_stop(s);
                }
                a.unwrap_or_default()
            }
        };
        self.w.typed(s, &text);
        self.w.ses[s].turn = stop_at.is_none().then_some(n);
        self.register(s);
        self.after_hook(s, a);
    }

    fn overtaken(&mut self, s: usize) {
        if !self.registered(s) {
            return self.no("overtaken: not registered");
        }
        let p = self.of(s);
        let req = |run: &mut Self| {
            run.w.ses[s].prompts += 1;
            let n = run.w.ses[s].prompts;
            let (mark, t) = run.text("prompt");
            run.turn_mark(mark, p);
            let mut r = run.w.req(s, "prompt");
            r.rid = run.w.rid(s, n);
            r.prompt = Some(t.clone().into());
            (n, mark, t, r)
        };
        let (_, first, early, r) = req(self);
        let (n, second, late, next) = req(self);
        // the newer prompt closes the open turn
        self.closes(s);
        let host = self.w.ses[s].host;
        let at = self.w.w;
        let mut done = false;
        let (core, port) = self.w.wires();
        let mut newer = None;
        let a = stepped(core, port, move |c| c.hook_at(host, &r, at), |m| {
            if matches!(&m, Msg::Probe(q) if q == "capture") && !done {
                done = true;
                newer = Some(self.w.hook(s, &next));
            }
            Rep::Go
        });
        self.w.typed(s, &early);
        self.w.typed(s, &late);
        self.of_turn[s] = [second].into();
        self.w.ses[s].turn = Some(n);
        if let Some(newer) = newer {
            self.m.stats.add("state: a prompt overtaken by the next one");
            self.expect_row(s, second);
            // an overtaken prompt neither opens a row nor closes the newer one (summarizer-runs, capture)
            let rows: Vec<(String, bool)> = {
                let conn = self.w.core.conn();
                let mut st = conn.prepare("SELECT coalesce(prompt,''), closed_ms IS NOT NULL FROM turn WHERE session_id=?1").unwrap();
                st.query_map([&self.w.ses[s].id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
            };
            if rows.iter().any(|r| marks(&r.0).contains(&first)) {
                self.m.fail("R3", format!("an overtaken prompt opened a row: {rows:?}"));
            }
            if rows.iter().any(|r| marks(&r.0).contains(&second) && r.1) {
                self.m.fail("R3", format!("an overtaken prompt closed the newer turn: {rows:?}"));
            }
            self.after_hook(s, newer);
        }
        if let Some(a) = a {
            self.after_hook(s, a);
        }
    }

    /// No row that holds the turn which its Stop ended is open (summarizer-runs: a Stop closes its turn, also one that came first).
    fn closed_by_its_stop(&mut self, s: usize) {
        // under a pause a Stop captures nothing and touches no row: a held open turn closes by the idle check (summarizer-runs, capture)
        if !self.l.backends {
            return;
        }
        let open: Vec<String> = {
            let conn = self.w.core.conn();
            let mut st = conn.prepare("SELECT coalesce(prompt,'') || ' ' || coalesce(answer,'') FROM turn WHERE session_id=?1 AND closed_ms IS NULL").unwrap();
            st.query_map([&self.w.ses[s].id], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        if let Some(t) = open.iter().find(|t| !marks(t).is_disjoint(&self.of_turn[s])) {
            self.m.fail("R3", format!("the turn that a Stop ended is left open: {t}"));
        }
    }

    /// The session's open turns close now at the latest.
    fn closes(&mut self, s: usize) {
        // under a pause no hook touches a row
        if !self.l.backends {
            return;
        }
        let now = self.m.clock.now;
        for (k, r) in self.l.rows.iter() {
            if k.0 == s && !r.closed {
                for &mark in &r.marks {
                    // an open turn of another session with the same words keeps them
                    if !self.l.rows.iter().any(|(o, x)| o.0 != s && !x.closed && x.marks.contains(&mark)) {
                        close_mark(&mut self.m, mark, now);
                    }
                }
            }
        }
    }

    fn answer_req(&mut self, s: usize, n: u32) -> (usize, HookRequest) {
        let (mark, t) = self.text("chosen");
        self.turn_mark(mark, self.of(s));
        let questions = json!([{"question": "Which one?", "answer": t}]);
        let answers = json!({"Which one?": t});
        let mut r = self.w.req(s, "answer");
        r.rid = self.w.rid(s, n);
        r.prompt = Some(membaton::hookcli::answer_text(&json!({"tool_input": {"questions": questions}, "tool_response": {"answers": answers}})).unwrap().into());
        (mark, r)
    }

    fn stop_req(&mut self, s: usize, n: u32, answer: bool) -> (HookRequest, Option<String>) {
        let mut said = None;
        let mut r = self.w.req(s, "stop");
        r.rid = self.w.rid(s, n);
        if answer {
            let (mark, t) = self.text("reply");
            let p = self.of(s);
            self.turn_mark(mark, p);
            r.answer = Some(t.clone().into());
            said = Some(t);
        }
        (r, said)
    }

    fn after_stop(&mut self, s: usize) {
        if self.defer[s] {
            self.waiting[s].1 = true;
        } else {
            self.stop_work(s);
        }
    }

    fn stop_work(&mut self, s: usize) {
        let (host, id) = (self.w.ses[s].host, self.w.ses[s].id.clone());
        summarizer::stop_read_at(&self.w.core, host, &id, self.w.w).unwrap();
        summarizer::judge_session_at(&self.w.core, host, &id, self.w.w).unwrap();
    }

    pub fn get(&mut self, s: usize, id: i64) {
        let p = self.of(s);
        let chain = self.m.chain_of(id);
        // another project's item, which only an allowed read gives
        let other = chain.map(|c| self.m.chains[c].project).filter(|&q| q != p && self.may_read(s, q));
        let r = self.call_tool(s, "memory_get", other, Chan::Get, move |c, ses, clock| mcp::memory_get_call(c, ses, id, clock));
        let (Some(r), Some(c)) = (r, chain) else { return };
        let c = &self.m.chains[c];
        match r {
            Ok(t) if c.forgot.is_some() => {
                let t = t.clone();
                self.m.fail("R1", format!("memory_get gave a forgotten id {id}: {t}"));
            }
            Ok(t) if c.project != p && other.is_none() => self.m.fail("R2", format!("memory_get gave id {id} of another project: {t}")),
            Err(e) if c.project != p && other.is_none() && e != format!("not found: {id}") && !e.starts_with(&format!("not found: {id}. {id} is a work")) => {
                self.m.fail("R2", format!("a refused memory_get of another project's id {id} tells more than one of no id: {e}"))
            }
            _ => {}
        }
    }

    /// Whether project `x` holds a live item: one the driver wrote, or one a summary stored. That a summary's item was stored (its
    /// outcome may have been stale) is all that is asked of the product; whose it is, the model says.
    fn holds_an_item(&self, x: usize) -> bool {
        let now = self.m.clock.now;
        let stored = |m: usize| self.w.core.conn().query_row("SELECT EXISTS(SELECT 1 FROM memory WHERE instr(title, ?1) AND state='active')", [word(m)], |r| r.get::<_, bool>(0)).unwrap();
        let summed = |m: usize| self.m.holds[m].iter().any(|h| h.project == x && h.kind == Kind::Item && h.chain.is_none() && !h.gone && h.until.is_none_or(|u| now < u));
        self.m.chains.iter().any(|c| c.project == x && c.live(now)) || (0..self.m.holds.len()).any(|m| summed(m) && stored(m))
    }

    /// The conditions of knowledge, Another project.
    fn may_read(&self, s: usize, q: usize) -> bool {
        let p = self.of(s);
        let name = NAMES[q];
        let holds = |x: usize| self.holds_an_item(x);
        let open: Vec<usize> = (0..3).filter(|&x| NAMES[x] == name && !self.m.closed[x] && holds(x)).collect();
        !self.m.sessions[s].off && name != NAMES[p] && self.m.sessions[s].typed.contains(name) && open == [q]
    }

    fn read_other(&mut self, s: usize) {
        if !self.registered(s) {
            return self.no("read other: not registered");
        }
        let p = self.of(s);
        let name = if NAMES[p] == "alpha" { "beta" } else { "alpha" };
        let typed = self.m.sessions[s].typed.contains(name);
        let named: Vec<usize> = (0..3).filter(|&x| NAMES[x] == name).collect();
        let holding: Vec<usize> = named.iter().copied().filter(|&x| self.holds_an_item(x)).collect();
        if typed && holding.iter().any(|&x| self.m.closed[x]) {
            self.m.stats.add("state: a typed name with the project closed");
        }
        if typed && holding.len() == 2 {
            self.m.stats.add("state: a typed name that two projects have");
        }
        if self.m.sessions[s].typed.contains(NAMES[p]) {
            self.m.stats.add("state: the session's own name typed");
            let own = NAMES[p];
            let r = self.call_tool(s, "memory_recall of the own name", None, Chan::Shown, move |c, ses, clock| mcp::memory_recall_call(c, ses, serde_json::from_value(json!({"project": own})).unwrap(), clock));
            self.refused_in_fixed_words(r.as_ref());
        }
        let other = named.iter().copied().find(|&q| self.may_read(s, q));
        let r = self.call_tool(s, "memory_recall of another project", other, Chan::Shown, move |c, ses, clock| mcp::memory_recall_call(c, ses, serde_json::from_value(json!({"project": name, "limit": 10})).unwrap(), clock));
        if other.is_some() && matches!(r, Some(Ok(_))) {
            self.m.stats.add("exception: memory_recall of another project");
        }
        if other.is_none() {
            if let Some(Ok(t)) = &r {
                self.m.fail("R2", format!("a recall of project {name} was answered without its conditions: {t}"));
            }
            self.refused_in_fixed_words(r.as_ref());
        }
        // and one of its ids
        if let Some(q) = other
            && let Some(c) = self.pick_chain(s as u8, |c| c.project == q)
        {
            let id = self.m.chains[c].head().id;
            self.get(s, id);
        }
    }

    /// A refused recall of another project is one of the fixed refusals (R2).
    fn refused_in_fixed_words(&mut self, r: Option<&Result<String, String>>) {
        if let Some(Err(e)) = r
            && !REFUSALS.contains(&e.as_str())
        {
            self.m.fail("R2", format!("a recall of another project was refused in other words than the fixed ones: {e}"));
        }
    }

    fn upsert(&mut self, s: usize, mode: u8, pick: u8) {
        if !self.registered(s) {
            return self.no("upsert: not registered");
        }
        let (p, now) = (self.of(s), self.m.clock.now);
        let mut mark = self.m.new_mark();
        let mut kind = ["decision", "fact", "lesson", "reference"][pick as usize % 4];
        let mut topic = pick.is_multiple_of(2).then(|| format!("t-{mark}"));
        let mut args = json!({});
        let mut on = None;
        match mode {
            1 => {
                let Some(c) = self.pick_chain(pick, |c| c.project == p && c.live(now) && !c.standing) else { return self.no("upsert by id: no live item") };
                args["id"] = json!(self.m.chains[c].head().id);
                kind = self.m.chains[c].kind;
                topic = self.m.chains[c].topic.clone();
                on = Some(c);
            }
            2 => {
                // the words of a forgotten item once more
                let Some(c) = self.pick_chain(pick, |c| c.project == p && c.forgot.is_some()) else { return self.no("upsert the same words: nothing forgotten") };
                mark = self.m.chains[c].head().word;
                kind = self.m.chains[c].kind;
                topic = self.m.chains[c].topic.clone();
            }
            4 => {
                let Some(c) = self.pick_chain(pick, |c| c.project == p && c.live(now) && c.topic.is_some() && !c.standing) else { return self.no("upsert by topic: no topic") };
                kind = self.m.chains[c].kind;
                topic = self.m.chains[c].topic.clone();
                on = Some(c);
            }
            _ => {}
        }
        if mode == 3 {
            kind = "preference";
            topic = Some(format!("t-{mark}"));
            // the words reach the product only as the quote of the call
            let quote = format!("{} always stays so", word(mark));
            self.w.typed(s, &quote);
            args["standing"] = json!(true);
            args["user_quote"] = json!(quote);
            args["expected_revision"] = json!(0);
            args["expected_state"] = json!("none");
        }
        args["kind"] = json!(kind);
        args["title"] = json!(format!("{} title", word(mark)));
        args["body"] = json!(format!("{} body", word(mark)));
        args["words"] = json!("");
        if let Some(t) = &topic {
            args["topic_key"] = json!(t);
        }
        let tomb = self.m.chains.iter().filter(|c| c.project == p && c.rows.iter().any(|r| r.word == mark)).filter_map(|c| c.forgot).map(|(at, _)| at + GRACE).max();
        let r = self.call_tool(s, "decision_upsert", None, Chan::Shown, move |c, ses, clock| mcp::decision_upsert_call(c, ses, serde_json::from_value(args).unwrap(), clock));
        let Some(Ok(t)) = r else {
            if mode == 2 {
                self.m.stats.add("state: the same words refused after a forget");
            }
            return;
        };
        let v: Value = serde_json::from_str(&t).unwrap();
        let Some(id) = v["id"].as_i64() else { return };
        if mode == 2 {
            let until = tomb.unwrap();
            if self.m.clock.now < until {
                self.m.fail("R1", format!("the words of a forgotten item were written again {} ms before the tombstone ends: {t}", until - self.m.clock.now));
                return;
            }
            self.m.stats.add("exception: the same words written anew after the tombstone's life");
        }
        if v["unchanged"] == true {
            // only a live item with the same words can stay as it is; all but the words of a forgotten item, which may be written again, are new
            if !self.m.chains.iter().any(|c| c.live(self.m.clock.now) && c.head().word == mark) {
                self.m.fail("driver", format!("a write of words that no live item holds changed nothing: {t}"));
            }
            return;
        }
        // only the call that asks for it can store a standing preference, and that one only with its quote verified
        if mode != 3 && v["standing"] == true {
            self.m.fail("R4", format!("a write that did not ask for a standing preference stored one: {t}"));
        }
        let standing = mode == 3 && v["standing"] == true;
        if mode == 3 {
            self.m.stats.add(if standing { "a standing write" } else { "a standing write stored as ordinary" });
        }
        let c = self.m.wrote(on, p, id, mark, kind, topic, false, standing, Some(s));
        // the answer's expiry may not outlast the contract's
        if let (Some(e), Some(mine), None) = (v["expires_ms"].as_i64(), self.m.chains[c].head().expires, v.get("conflicts_with"))
            && e > mine
        {
            self.m.fail("R4", format!("decision_upsert gave an expiry {} ms later than the contract's: {t}", e - mine));
        }
    }

    fn retire(&mut self, s: usize, pick: u8) {
        if !self.registered(s) {
            return self.no("retire: not registered");
        }
        let (p, now) = (self.of(s), self.m.clock.now);
        let Some(c) = self.pick_chain(pick, |c| c.project == p && c.kind == "decision" && !c.user && !c.standing && c.live(now)) else { return self.no("retire: no live agent decision") };
        let (id, w) = (self.m.chains[c].head().id, self.m.chains[c].head().word);
        let quote = format!("{} retire it now", word(w));
        self.w.typed(s, &quote);
        // the pair is read by an id of the chain, as an agent does before it retires
        let head = self.w.session(s).and_then(|ses| mcp::memory_get_call(&self.w.core, &ses, id, &|| self.w.w).ok());
        let Some(text) = head else { return self.no("retire: the read was refused") };
        self.shown(s, p, None, Chan::Get, "memory_get before a retire", &text);
        let Ok(head) = serde_json::from_str::<Value>(&text) else { return self.no("retire: the read is no item") };
        let args = json!({"id": id, "retire": true, "user_quote": quote, "expected_revision": head["current_revision"], "expected_state": head["current_state"]});
        self.m.chains[c].seen_by.insert(s);
        if let Some(Ok(_)) = self.call_tool(s, "memory_forget retire", None, Chan::Shown, move |core, ses, clock| mcp::memory_forget_call(core, ses, serde_json::from_value(args).unwrap(), clock)) {
            self.m.retired(c);
            self.m.stats.add("retired");
        }
    }

    fn purge(&mut self, cwd: usize, pick: u8) {
        let p = self.w.project_of(cwd);
        let Some(c) = self.pick_chain(pick, |c| c.project == p && !c.purged) else { return self.no("purge: no item") };
        let id = self.m.chains[c].head().id;
        let Some(plan) = self.admin("purge-plan", cwd, json!({"id": id})) else { return };
        let planned: Vec<&Value> = plan["rows"].as_array().unwrap().iter().map(|r| &r["id"]).collect();
        let Some(v) = self.admin("purge", cwd, json!({"id": id, "planned": planned, "planned_documents": plan["documents"]})) else { return };
        if self.l.rows.iter().any(|(k, r)| self.of(k.0) == p && !r.closed) {
            self.m.stats.add("state: a purge with a turn open");
        }
        self.forgot(c, id);
        self.m.chains[c].purged = true;
        let waiting: Vec<(usize, i64)> = self.l.rows.iter().filter(|(k, r)| self.of(k.0) == p && r.closed).map(|(k, _)| *k).collect();
        self.l.causes.purged.extend(waiting);
        // no document of the project is left, whatever words it held (storage, forget, purge, clear)
        for h in self.m.holds.iter_mut().flatten().filter(|h| h.project == p && matches!(h.kind, Kind::Entry | Kind::Copy)) {
            h.gone = true;
        }
        if v["complete"] == false {
            self.m.stats.add("exception: a purge whose cleanup is incomplete");
        }
        let complete = v["complete"] != false;
        // the rules except a cleanup that says it is incomplete, which only another program's read can make it: else every purge is checked
        if !complete && !self.reading {
            self.m.fail("R1", format!("a purge says that its cleanup is incomplete with no other reader: {v}"));
        }
        let words: Vec<usize> = self.m.chains[c].rows.iter().map(|r| r.word).collect();
        // the rules speak of a purge whose cleanup is done
        if complete {
            self.l.purged.push((p, words));
        }
    }

    fn edit(&mut self, s: usize, mode: u8, pick: u8) {
        if !self.registered(s) {
            return self.no("edit: not registered");
        }
        let (p, now) = (self.of(s), self.m.clock.now);
        let section = ["changed", "agreed", "tried", "open", "next"][pick as usize % 5];
        let mut args = json!({});
        // (mark, kind, the chain it records)
        let (mark, kind, chain, text) = match mode {
            1 => {
                let Some(c) = self.pick_chain(pick, |c| c.project == p && c.live(now)) else { return self.no("edit naming an item: no live item") };
                let (mark, t) = self.text("noted");
                (mark, Kind::Entry, Some(c), format!("mem:{} {t}", self.m.chains[c].head().id))
            }
            2 => {
                let Some(c) = self.pick_chain(pick, |c| c.project == p && c.live(now)) else { return self.no("edit with a title: no live item") };
                let w = self.m.chains[c].head().word;
                (w, Kind::Entry, Some(c), format!("{} title", word(w)))
            }
            3 => {
                // an item's words, also a forgotten or an expired one, in an entry that records nothing
                let read = self.m.sessions[s].read.iter().next().copied();
                let w = match (pick % 2, read) {
                    (0, Some(w)) => w,
                    _ => {
                        let Some(c) = self.pick_chain(pick, |c| c.project == p) else { return self.no("edit with other words: no item") };
                        self.m.chains[c].head().word
                    }
                };
                (w, Kind::Copy, None, format!("{} title in other words", word(w)))
            }
            _ => {
                let (mark, t) = self.text(section);
                (mark, Kind::Entry, None, t)
            }
        };
        args["add"] = json!({section: [text]});
        if mode == 4 {
            let (g, t) = self.text("goal");
            args["work"] = json!(0);
            args["goal"] = json!(t);
            self.m.hold(g, p, Kind::Entry, Some(now + R_CHECKPOINT), None);
        }
        let mut named = None;
        if mode == 5 {
            let ids = self.w.works();
            let Some(&id) = ids.get(pick as usize % 3) else { return self.no("edit of another work: no such work") };
            args["work"] = json!(id);
            named = Some(id);
        }
        // the open turns of the session before, with their works
        let open = self.open_turns(s);
        let there = self.w.works();
        // the answer holds the entry it just stored: held before it is judged
        self.m.hold(mark, p, if kind == Kind::Entry { Kind::Entry } else { Kind::Copy }, Some(now + R_CHECKPOINT), chain);
        let r = self.call_tool(s, "handoff_edit", None, Chan::Shown, move |c, ses, clock| mcp::handoff_edit_call(c, ses, serde_json::from_value(args).unwrap(), clock));
        match r {
            Some(Ok(t)) => {
                // its content begins with the edit that makes the work, or with one that finds all of it expired
                if let Some(work) = serde_json::from_str::<Value>(&t).ok().and_then(|v| v["work"].as_i64()) {
                    if !there.contains(&work) || self.l.written.get(&work).is_some_and(|&until| until <= now) {
                        let worktree = self.w.worktree(self.w.ses[s].cwd);
                        self.l.begun.insert(work, (s, self.l.rows.keys().copied().collect(), worktree));
                    }
                    self.l.written.insert(work, now + R_CHECKPOINT);
                } else {
                    self.m.fail("driver", format!("handoff_edit names no work: {t}"));
                }
                if let Some(c) = chain {
                    self.m.chains[c].seen_by.insert(s);
                }
                // a binding moves the session's open turn (mcp-tools, Which work)
                if mode == 4 {
                    self.began[s] = true;
                }
                if mode == 4 || mode == 5 {
                    let after = self.open_turns(s);
                    for (turn, work) in after {
                        let before = open.iter().find(|x| x.0 == turn).and_then(|x| x.1);
                        let moved = match named {
                            Some(id) => work == Some(id),
                            None => work.is_some() && work != before,
                        };
                        if !moved && open.iter().any(|x| x.0 == turn) {
                            self.m.fail("work", format!("handoff_edit of s{s} with work {named:?} left its open turn {turn} on work {work:?}, as before {before:?}"));
                        }
                    }
                }
            }
            _ => {
                self.m.holds[mark].pop();
            }
        }
    }

    fn edge(&mut self, pick: u8, delta: i8) {
        let now = self.m.clock.now;
        let mut edges: Vec<(i64, &str)> = Vec::new();
        for holds in &self.m.holds {
            for h in holds {
                if let Some(u) = h.until {
                    edges.push((u, "an expiry"));
                    if h.kind == Kind::Item {
                        edges.push((u + GRACE, "the end of a grace"));
                    }
                    if h.kind == Kind::Turn {
                        edges.push((u - 1, "the 24 hours"));
                        edges.push((u - 1 - RECENT + R_CHECKPOINT, "retention"));
                    }
                }
            }
        }
        for c in &self.m.chains {
            if let Some((at, end)) = c.forgot {
                edges.push((end, "the deadline of a restore"));
                edges.push((at + GRACE, "the end of a grace"));
            }
        }
        edges.push((self.w.w + DAY, "the day of the jump rule"));
        edges.retain(|e| e.0 + delta as i64 > now);
        edges.sort();
        edges.dedup();
        let kinds = ["an expiry", "the end of a grace", "the deadline of a restore", "the 24 hours", "retention", "the day of the jump rule"];
        let want = kinds[pick as usize % 6];
        let Some(&(at, name)) = edges.iter().find(|e| e.1 == want) else { return };
        self.w.w = at + delta as i64;
        self.read_clock();
        self.m.stats.add(format!("state: the clock to {name}{}", ["", " - 1 ms", " + 1 ms"][match delta {
            0 => 0,
            d if d < 0 => 1,
            _ => 2,
        }]));
    }

    /// The open turns of `s` in the worktree it is in: number and work.
    fn open_turns(&self, s: usize) -> Vec<(i64, Option<i64>)> {
        let Some(ses) = self.w.session(s) else { return Vec::new() };
        let conn = self.w.core.conn();
        let mut st = conn.prepare("SELECT turn, work_id FROM turn WHERE host=?1 AND session_id=?2 AND worktree_id=?3 AND closed_ms IS NULL").unwrap();
        st.query_map((ses.host.as_str(), &ses.session_id, &ses.worktree_id), |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    fn summarize(&mut self, say: Say, point: u8, during: &[Ev]) {
        let clock = std::sync::atomic::AtomicI64::new(self.w.w);
        let at = &clock;
        let target = POINTS[point as usize % 5];
        let mut pending = during.to_vec();
        if say == Say::Stale {
            pending.push(Ev::Forget(0, point));
            pending.push(Ev::Forget(2, point));
        }
        let (core, port) = self.w.wires();
        stepped(core, port, move |c| summarizer::check(c, &|| at.load(std::sync::atomic::Ordering::SeqCst)), |m| match m {
            Msg::Probe(p) => {
                // the rows as the call under way takes them
                if p == "snapshot" {
                    self.snapshot = self.row_works();
                    self.taken = self.closed_rows();
                }
                // the last check before the dispatch is behind: what the call holds is judged as it stood now
                if p == "attempt" {
                    self.sent = Some(self.m.holds.clone());
                }
                if p == "snapshot" && self.l.stood_early.is_none() {
                    self.l.stood_early = Some(self.closed_rows());
                }
                if p == target {
                    for e in std::mem::take(&mut pending) {
                        self.nested(&e);
                    }
                    // the run reads the clock as it goes on
                    clock.store(self.w.w, std::sync::atomic::Ordering::SeqCst);
                }
                Rep::Go
            }
            Msg::Call(input, check) => self.reply(say, &input, check),
        });
        // what the run stored, it stored after the events inside it: its times count from then
        for (mark, hold, life) in std::mem::take(&mut self.stored) {
            if let Some(h) = self.m.holds[mark].get_mut(hold) {
                h.until = h.until.map(|u| u.max(self.m.clock.now + life));
            }
        }
        self.out.clear();
    }

    fn row_works(&self) -> BTreeMap<(usize, i64), Option<i64>> {
        let conn = self.w.core.conn();
        let mut st = conn.prepare("SELECT session_id, turn, work_id FROM turn").unwrap();
        let rows: Vec<(String, i64, Option<i64>)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
        rows.into_iter().filter_map(|(id, turn, work)| Some(((self.w.ses.iter().position(|x| x.id == id)?, turn), work))).collect()
    }

    /// An event inside a call: the model's clock and the ledger go on as between events.
    /// The rows that are closed now, asked of the database.
    fn closed_rows(&self) -> std::collections::BTreeSet<(usize, i64)> {
        let conn = self.w.core.conn();
        let mut st = conn.prepare("SELECT session_id, turn FROM turn WHERE closed_ms IS NOT NULL").unwrap();
        let rows: Vec<(String, i64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        rows.into_iter().filter_map(|(id, turn)| Some((self.w.ses.iter().position(|x| x.id == id)?, turn))).collect()
    }

    fn nested(&mut self, e: &Ev) {
        // what the check did before this window is entered as its own
        self.l.note_rows(&self.w, &mut self.m);
        self.l.check_ends(&self.w, &mut self.m);
        let (before, began) = (self.m.clock.now, self.l.began_at);
        let wide = self.wide;
        self.run(e);
        self.wide |= wide;
        let now = self.m.clock.now;
        if !self.out.is_empty() && self.m.holds.iter().flatten().any(|h| h.until.is_some_and(|u| before < u && u <= now)) {
            self.m.stats.add("state: an expiry during a call");
        }
        self.l.note_rows(&self.w, &mut self.m);
        self.l.hooked = None;
        self.l.mover = Mover::Summary;
        self.l.began_at = began;
    }

    fn reply(&mut self, say: Say, input: &str, check: bool) -> Rep {
        let part = |name: &str| crate::common::part(input, name).to_string();
        let seen = marks(input);
        // the input's session and project, from the turns it holds
        // the check call has no turns: its `User:` entries are theirs
        let turns = if check { input.lines().filter(|l| l.contains("User: ")).collect::<Vec<_>>().join("\n") } else { part("turns") };
        // as the call was dispatched: a turn may be gone since
        let then = self.sent.as_ref().unwrap_or(&self.m.holds);
        // a turn's own words alone say which turns the call holds: an item's words that a turn says once more stand in several
        let held: std::collections::BTreeSet<usize> = marks(&turns).into_iter().filter(|m| self.l.own.contains(m)).collect();
        let project = held.iter().find_map(|&m| then.get(m).and_then(|h| h.iter().find(|h| h.kind == Kind::Turn)).map(|h| h.project)).unwrap_or(self.last_project);
        self.last_project = project;
        // the check call sends the answer's own statements once more, which are not applied yet: only what the turns and the items gave it
        // is judged of those
        let own: Vec<usize> = if check { self.out.last().map(|o| o.1.clone()).unwrap_or_default() } else { Vec::new() };
        let input = &own.iter().fold(input.to_string(), |text, &m| text.replace(&word(m), "the-answer's-own"));
        match self.sent.take() {
            Some(mut then) => {
                // the answer's copy is no entry yet: it lets nothing through here
                if let (true, Some(w)) = (check, self.copy)
                    && let Some(i) = then.get(w).and_then(|h| h.iter().rposition(|h| h.kind == Kind::Copy))
                {
                    then[w].remove(i);
                }
                let now = std::mem::replace(&mut self.m.holds, then);
                // marks made since (the events of this window) are in no input
                self.m.served(project, None, Chan::Input, "a summary's input", input);
                self.m.holds = now;
            }
            None => self.m.served(project, None, Chan::Input, "a summary's input", input),
        }
        self.m.stats.add("calls of the summarizer");
        if check {
            self.m.stats.add("check calls judged");
            return Rep::Answer(Ok(json!({"changes": []}).to_string()));
        }
        let shown: i64 = part("document").strip_prefix("Handoff document of work ").and_then(|r| r.split(':').next()?.parse().ok()).unwrap_or(0);
        let mut outcome = Outcome::Other;
        let mut answer = Vec::new();
        let mut after_forget = false;
        let rep = match say {
            Say::Fail => Rep::Answer(Err(Failure::Transient("scripted".into()))),
            Say::Limit => Rep::Answer(Err(Failure::Limit(Some(self.w.w + HOUR)))),
            Say::Setup => Rep::Answer(Err(Failure::Setup("scripted"))),
            Say::Malformed => {
                outcome = Outcome::Malformed;
                Rep::Answer(Ok("not an object".into()))
            }
            Say::Skip => {
                outcome = Outcome::Usable;
                Rep::Answer(Ok(json!({"work": shown, "_rules": [{"quote": "", "state": "turn"}], "skip": true, "goal": "", "goal_done": false, "add": {"changed": [], "agreed": [], "tried": [], "open": [], "next": []}, "remove": [], "conflicts": [], "items": []}).to_string()))
            }
            _ => {
                outcome = Outcome::Usable;
                let (entry, entry_text) = self.text("summed");
                let (item, item_text) = self.text("learned");
                let mut agreed = vec![];
                let mut copied = None;
                // copies one text of the input, in other words: now and then a Known item's title, which the check call asks about
                let known = marks(&part("known_items")).into_iter().next();
                if let Some(w) = known.or_else(|| seen.iter().next_back().copied().filter(|_| entry % 2 == 0)) {
                    // a Known item's own words are what the search for the candidates of the check call finds it by
                    let text = if known.is_some() { format!("{0} title {0} body", word(w)) } else { format!("{} was said {entry_text}", word(w)) };
                    agreed.push(json!({"quote": "", "step": "", "text": text}));
                    copied = Some(w);
                }
                let (mut work, mut goal) = (shown, String::new());
                if say == Say::NewWork {
                    let (g, t) = self.text("goal");
                    work = 0;
                    goal = t;
                    answer.push(g);
                }
                if say == Say::OtherWork {
                    let other = part("question").lines().filter_map(|l| l.split(':').next()?.parse::<i64>().ok()).find(|&i| i != shown);
                    work = other.unwrap_or(shown);
                }
                answer.extend([entry, item]);
                let until = Some(self.m.clock.now + R_CHECKPOINT);
                for &a in &answer {
                    self.m.hold(a, project, Kind::Entry, until, None);
                    self.stored.push((a, self.m.holds[a].len() - 1, R_CHECKPOINT));
                }
                self.copy = None;
                if let Some(w) = copied {
                    self.copy = Some(w);
                    self.m.hold(w, project, Kind::Copy, until, None);
                    self.stored.push((w, self.m.holds[w].len() - 1, R_CHECKPOINT));
                }
                // no item of a summary of a turn captured before a forget is stored (R1)
                let before = marks(&turns).iter().any(|&t| self.captured.get(&t).is_some_and(|&c| c < self.forgot_at[project]));
                after_forget = before;
                if before {
                    self.m.holds[item] = Vec::new();
                    self.m.hold(item, project, Kind::Barred, None, None);
                } else {
                    self.m.holds[item] = Vec::new();
                    self.m.hold(item, project, Kind::Item, Some(self.m.clock.now + R_DECISION), None);
                    self.stored.push((item, self.m.holds[item].len() - 1, R_DECISION));
                }
                let replaces = if say == Say::Correct { part("known_items").split_once("- [").and_then(|x| x.1.split([']', ',']).next()?.parse::<i64>().ok()).unwrap_or(0) } else { 0 };
                let (mut remove, mut done) = (Vec::new(), false);
                if say == Say::Done {
                    let mut section = "";
                    for line in part("document").lines() {
                        match line.strip_prefix("- [") {
                            Some(entry) if matches!(section, "open" | "next") => remove.extend(entry.split([']', ',']).next().and_then(|id| id.parse::<i64>().ok())),
                            Some(_) => {}
                            None => section = line.split(' ').next().unwrap_or_default(),
                        }
                    }
                    done = true;
                }
                let items = json!([{"kind": "fact", "title": item_text.clone(), "body": item_text, "words": "", "replaces": replaces, "quote": ""}]);
                Rep::Answer(Ok(json!({"work": work, "_rules": [{"quote": "", "state": "turn"}], "skip": false, "goal": goal, "goal_done": done, "add": {"changed": [entry_text], "agreed": agreed, "tried": [], "open": [], "next": []}, "remove": remove, "conflicts": [], "items": items}).to_string()))
            }
        };
        // forgotten while the call was on its way: its result is not applied
        if seen.iter().any(|&w| self.m.holds[w].iter().any(|h| h.gone) && self.m.holds[w].iter().all(|h| h.gone)) {
            for &a in &answer {
                self.m.holds[a].clear();
                self.m.hold(a, project, Kind::Barred, None, None);
            }
        }
        self.out.push((seen.clone(), answer));
        let rows = self.l.rows.iter().filter(|(_, r)| !r.marks.is_empty() && r.marks.is_subset(&held));
        self.l.summarized.extend(rows.map(|(k, _)| k.0));
        let done = (say == Say::Done && shown != 0).then_some(shown);
        self.l.causes.calls.push(Call { done, marks: held, outcome, snapshot: self.snapshot.clone(), closed: self.taken.clone(), after_forget, new_work: say == Say::NewWork && !self.began.iter().any(|&b| b) });
        rep
    }

    /// A turn's text: where it may stand, and how many forgets came before it was typed.
    pub fn turn_mark(&mut self, mark: usize, project: usize) {
        self.m.hold(mark, project, Kind::Turn, None, None);
        self.captured.insert(mark, self.forgets);
        self.l.own.insert(mark);
    }
}

pub fn close_mark(m: &mut Model, mark: usize, at: i64) {
    // the words of two turns may be the same: the age counts from the later close
    for h in m.holds[mark].iter_mut().filter(|h| h.kind == Kind::Turn) {
        h.until = h.until.max(Some(at + RECENT + 1));
    }
}
