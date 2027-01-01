//! The four rules of `docs/specs/evaluation.md`, "Rules shown by random orders" (0091): forgotten stays forgotten (R1), projects
//! stay apart (R2), no turn is lost or taken twice (R3), nothing expired is served (R4).
//!
//! `invariants/world.rs` drives one daemon core in this process with four sessions of both hosts over three projects, a clock of its
//! own and a scripted summarizer; `events.rs` is the events and what each does; `model.rs` is what the contract says is so;
//! `checks.rs` is what is asked and read after each event. A sequence is fixed by its seed, and a failing one is printed as the
//! shortest that deleting events finds. Beside the random sequences, every event of a list runs at every probe point of one call.
//!
//! `cargo test --test invariants` runs the fixed seeds. For longer runs:
//! - `MEMBATON_TEST_SEEDS=<from>..<to>`: these seeds (the reached states are then not required),
//! - `MEMBATON_TEST_LENGTH=<n>`: events of each random sequence (default 40).
//!
//! The counts of the run are printed at its end (`-- --nocapture`).
#![cfg(debug_assertions)]

mod common;
#[path = "invariants/checks.rs"]
mod checks;
#[path = "invariants/events.rs"]
mod events;
#[path = "invariants/model.rs"]
mod model;
#[path = "invariants/world.rs"]
mod world;

use events::{Ev, POINTS, Run, Say};
use model::{Fail, Stats};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u8 {
        (self.next() % n) as u8
    }
}

fn event(r: &mut Rng, nested: bool) -> Ev {
    let s = r.below(4);
    let x = r.below(250);
    match r.below(if nested { 60 } else { 110 }) {
        0..=5 => Ev::Prompt(s, r.below(6)),
        6..=9 => Ev::Stop(s, r.below(5) != 0),
        10..=13 => Ev::Upsert(s, r.below(5), x),
        14..=16 => Ev::Forget(s, x),
        17..=19 => Ev::CliForget(r.below(4), x),
        20..=21 => Ev::Purge(r.below(4), x),
        22..=23 => Ev::Off(s),
        24..=28 => Ev::Edit(s, r.below(6), x),
        29 => Ev::Clear(r.below(4)),
        30 => Ev::ClearWork(r.below(4), x),
        31..=32 => Ev::Tick,
        33..=35 => Ev::Later(r.below(4), x),
        36..=40 => Ev::Edge(r.below(6), r.below(3) as i8 - 1),
        41..=43 => Ev::CliWrite(r.below(4), x),
        44..=45 => Ev::HandoffEnd(r.below(4)),
        46..=47 => Ev::Get(s, x),
        48..=50 => Ev::Recall(s, x),
        51..=52 => Ev::More(s),
        53 => Ev::Write(s),
        54 => Ev::Answer(s),
        55..=56 => Ev::LateAnswer(s),
        57..=59 => Ev::Start(s, r.below(4)),
        60 => Ev::StopFirst(s),
        61 => Ev::Overtaken(s),
        62 => Ev::AnswerAfterStop(s),
        63 => Ev::Lost(s),
        64..=65 => Ev::ReadOther(s),
        66..=67 => Ev::Retire(s, x),
        68..=69 => Ev::Restore(x),
        70..=71 => Ev::Close(r.below(4), r.below(2) == 0),
        72 => Ev::HandoffRestore(r.below(4)),
        73..=75 => Ev::Check(s, r.below(2) == 0),
        76 => Ev::Ack(s),
        77 => Ev::Move(s),
        78 => Ev::Foreign(s),
        79 => Ev::Backends(r.below(3) != 0),
        80..=93 => {
            let say = [Say::Write, Say::Write, Say::Write, Say::Write, Say::Skip, Say::Fail, Say::Malformed, Say::Malformed, Say::Stale, Say::NewWork, Say::OtherWork, Say::Limit, Say::Setup, Say::Done, Say::Done, Say::Done][r.below(16) as usize];
            let during = (0..r.below(3)).map(|_| event(r, true)).collect();
            Ev::Summ(say, r.below(5), during)
        }
        94 => Ev::Back(r.below(2) == 0, x),
        95 => Ev::Prune,
        96 => Ev::Restart,
        97 => Ev::Kill(r.below(5)),
        98 => Ev::KillInHook(s),
        100..=103 => Ev::Defer(s),
        104..=106 => Ev::Work(s),
        107 => Ev::Host(s),
        108 => Ev::HostEnds(s),
        109 => Ev::ListAll(r.below(4)),
        99 => Ev::Inside(r.below(3)),
        _ => Ev::Later(1, x),
    }
}

fn sequence(seed: u64, length: usize) -> Vec<Ev> {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut out: Vec<Ev> = (0..4).map(|s| Ev::Start(s, 0)).collect();
    while out.len() < length {
        // memory expires, the host's clock is taken as it stands an hour later, and then steps back: random events alone rarely do that
        if r.below(100) == 0 {
            out.extend([Ev::Edge(0, 1), Ev::Later(1, 0), Ev::Back(r.below(2) == 0, r.below(250))]);
        }
        // a work is said to be done while another session may hold its end up: a session alone rarely gets that far
        if r.below(100) == 0 {
            let (s, t) = (r.below(4), r.below(4));
            out.extend([Ev::Edit(s, 0, 0), Ev::Prompt(s, 0), Ev::Stop(s, true), Ev::Prompt(t, 0), Ev::Later(0, 10)]);
            // silent for hours, the other session counts as ended
            if r.below(2) == 0 {
                out.push(Ev::Later(1, 1));
            }
            out.extend([Ev::Summ(Say::Done, 0, vec![]), Ev::Stop(t, true)]);
        }
        let e = event(&mut r, false);
        // a turn is often finished and summarized soon
        if let Ev::Prompt(s, _) = e {
            out.push(e);
            if r.below(3) != 0 {
                out.push(Ev::Stop(s, true));
                if r.below(2) == 0 {
                    out.push(Ev::Later(0, 10));
                }
            }
        } else {
            out.push(e);
        }
    }
    out
}

fn name(e: &Ev) -> String {
    let t = format!("{e:?}");
    t.split(['(', ' ']).next().unwrap().to_string()
}

/// Runs a sequence to its end and through the drain. A panic of the product or of the driver is a failure too.
fn run(events: &[Ev], git: bool, unasked: usize) -> (Option<Fail>, Stats) {
    let mut stats = Stats::default();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut run = Run::new(git);
        let mut last = String::new();
        for (i, e) in events.iter().enumerate() {
            run.run(e);
            if i < unasked {
                checks::judge(&mut run);
            } else {
                checks::after(&mut run);
            }
            let n = name(e);
            run.m.stats.add(format!("event {n}"));
            if !last.is_empty() {
                run.m.stats.add(format!("pair {last} {n}"));
            }
            last = n;
            if run.m.fail.is_some() {
                break;
            }
        }
        if run.m.fail.is_none() {
            checks::drain(&mut run);
        }
        (run.m.fail.clone(), run.m.stats.clone())
    }));
    match r {
        Ok((f, s)) => {
            stats = s;
            (f, stats)
        }
        Err(p) => {
            let what = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            (Some(Fail { check: "panic", what }), stats)
        }
    }
}

/// The shortest sequence that deletion finds which still fails the same check.
fn shortest(mut events: Vec<Ev>, git: bool, fail: &Fail) -> (Vec<Ev>, Fail) {
    let mut fail = fail.clone();
    let mut step = events.len() / 2;
    let mut budget = 400;
    while step > 0 && budget > 0 {
        let mut i = 0;
        while i < events.len() && budget > 0 {
            let mut less = events.clone();
            less.drain(i..(i + step).min(less.len()));
            budget -= 1;
            match run(&less, git, 0).0 {
                Some(f) if f.check == fail.check => {
                    events = less;
                    fail = f;
                }
                _ => i += step,
            }
        }
        step /= 2;
    }
    (events, fail)
}

/// What a run must have reached (spec 3.8): the named states, each counted where its effect is seen.
const STATES: &[&str] = &[
    "a forget during a call",
    "a forget with waiting turns of a session that was shown the item",
    "a restore within the grace",
    "a restore after the grace",
    "a purge with a turn open",
    "an expiry during a call",
    "memory off during a call",
    "a typed name with the project closed",
    "a typed name that two projects have",
    "one worktree id under two projects",
    "the session's own name typed",
    "an open turn closed and dropped in one look",
    "a work ended by its summary",
    "a work ended at a later look",
    "an end held up by a turn",
    "a prompt brought an ended work back",
    "a work its summary ended pruned after its grace",
    "a turn closed after the end of its work at a prune",
    "another work's turn waiting at a clear of one work",
    "a retry unit whole",
    "a retry unit split by a move of work",
    "a retry unit with a changed row",
    "a prompt captured after the Stop of its turn",
    "an answer captured after the Stop of its turn",
    "a block sent again after a forget",
    "a block sent again after an expiry",
    "a summary applied after a forget elsewhere",
    "an answer late",
    "an answer late and stale",
    "a restart between the transactions of a hook",
    "the clock forward by minutes",
    "the clock forward by days",
    "the clock forward by months",
    "the clock back under a day",
    "the clock back over a day",
    "the clock moved inside a call",
    "the clock forward by hours",
    "the clock to an expiry",
    "the clock to an expiry - 1 ms",
    "the clock to an expiry + 1 ms",
    "the clock to the end of a grace",
    "the clock to the end of a grace - 1 ms",
    "the clock to the end of a grace + 1 ms",
    "the clock to the deadline of a restore",
    "the clock to the deadline of a restore - 1 ms",
    "the clock to the deadline of a restore + 1 ms",
    "the clock to the 24 hours",
    "the clock to the 24 hours - 1 ms",
    "the clock to the 24 hours + 1 ms",
    "the clock to retention",
    "the clock to retention - 1 ms",
    "the clock to retention + 1 ms",
    "the clock to the day of the jump rule",
    "the clock to the day of the jump rule - 1 ms",
    "the clock to the day of the jump rule + 1 ms",
    "work after a hook run later",
];

/// The causes of R3 and the exceptions of the four rules, and that the checks did ask. Of the rules' exceptions, recovery copies and
/// the hosts' own files are not here: this test reads neither as output. Nor is a hold of policy, which no run of this build makes.
const CHECKS: &[&str] = &[
    "state: a prompt overtaken by the next one",
    "checks asked",
    "checks: recall of an unseen mark",
    "checks: memory_get of an unseen id",
    "checks: every table after a purge",
    "check calls judged",
    "calls of the summarizer",
    "outcome written",
    "outcome skip",
    "outcome limited",
    "retired",
    "user ended a work",
    "a work restored",
    "a host process ended",
    "turn removed: an applied answer",
    "turn removed: no eligible text",
    "turn removed: retention",
    "turn removed: memory off",
    "turn removed: forget",
    "turn removed: purge",
    "turn removed: clear",
    "turn removed: prune of its work",
    "turn removed: prune of a work its summary ended",
    "turn removed: clear of one work",
    "turn removed: a second malformed answer",
    "exception: restore within its grace",
    "exception: a purge whose cleanup is incomplete",
    "exception: the same words written anew after the tombstone's life",
    "exception: forgotten words in a text that records nothing",
    "exception: forgotten words in a turn that the forget did not consume",
    "exception: list --all gives a forgotten text to the user",
    "exception: memory_recall of another project",
    "exception: allowed read of another project",
    "exception: the line on another project",
    "exception: said or written after an allowed read",
    "exception: memory_get of an expired item within grace",
    "exception: expired item's words in a live entry",
    "exception: what an accepted step back makes live again",
    "exception: a row kept by a pause",
    "exception: a row kept by a guard of a provider",
    "exception: a row kept by a pending jump of the clock",
    "exception: a row kept by the hold of deletions",
    "exception: a session waits until a clock set back has caught up",
];

fn report(stats: &Stats, sequences: usize) {
    let count = |p: &str| stats.0.iter().filter(|(k, _)| k.starts_with(p)).count();
    let sum = |p: &str| stats.0.iter().filter(|(k, _)| k.starts_with(p)).map(|x| x.1).sum::<u64>();
    println!("sequences {sequences}, events {}, kinds of event {}, pairs of events {}", sum("event "), count("event "), count("pair "));
    for (k, v) in stats.0.iter().filter(|(k, _)| !k.starts_with("pair ")) {
        println!("  {k}: {v}");
    }
}

struct Case {
    label: String,
    events: Vec<Ev>,
    /// With git and two worktrees.
    git: bool,
    /// So many of the first events are only entered in the ledger, with no questions asked after them: another case with the same
    /// beginning asks them.
    unasked: usize,
}

/// Runs every case on eight threads; the first failure is shortened and reported.
fn all(cases: Vec<Case>) -> Stats {
    let next = AtomicUsize::new(0);
    let total = Mutex::new(Stats::default());
    let failed: Mutex<Vec<(&Case, Fail)>> = Mutex::new(Vec::new());
    std::thread::scope(|sc| {
        for _ in 0..8 {
            sc.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(case) = cases.get(i) else { break };
                    if !failed.lock().unwrap().is_empty() {
                        break;
                    }
                    let (fail, stats) = run(&case.events, case.git, case.unasked);
                    total.lock().unwrap().merge(&stats);
                    if let Some(f) = fail {
                        failed.lock().unwrap().push((case, f));
                    }
                }
            });
        }
    });
    if let Some((Case { label, events, git, .. }, fail)) = failed.into_inner().unwrap().into_iter().next() {
        // played again from the start before it is shortened
        eprintln!("{label} (git: {git}): check {} failed\n{}", fail.check, &fail.what[..fail.what.floor_char_boundary(2000)]);
        match run(events, *git, 0).0 {
            Some(again) => {
                let (short, f) = shortest(events.clone(), *git, &again);
                panic!("{label} (git: {git}): check {} failed\n{}\nshortest sequence ({} events):\n{short:?}", f.check, f.what, short.len());
            }
            None => panic!("{label} (git: {git}): check {} failed once and does not come back\n{}\n{events:?}", fail.check, fail.what),
        }
    }
    total.into_inner().unwrap()
}

/// One session with three closed turns, fresh or already a retry unit, and one call, with one event at one probe point.
fn windows() -> Vec<Case> {
    let events = [
        Ev::Prompt(0, 0),
        Ev::LateAnswer(0),
        Ev::Forget(0, 0),
        Ev::Purge(0, 0),
        Ev::Clear(0),
        Ev::Off(0),
        Ev::Edit(0, 4, 0),
        Ev::HandoffEnd(0),
        Ev::Tick,
        Ev::Restart,
        Ev::Prompt(1, 0),
        Ev::Edge(0, 0),
    ];
    let mut out = Vec::new();
    for unit in [false, true] {
        for (p, _) in POINTS.iter().enumerate() {
            for (e_at, e) in events.iter().enumerate() {
                for (say_at, say) in [Say::Write, Say::Malformed, Say::Fail, Say::Stale].into_iter().enumerate() {
                    let mut s = vec![Ev::Start(0, 0), Ev::Upsert(0, 0, 0)];
                    // half of the windows begin without a work, so that the entry written inside the call gives the held turns one
                    let work = !(p + e_at + say_at).is_multiple_of(2);
                    if work {
                        s.push(Ev::Edit(0, 0, 0));
                    }
                    for _ in 0..3 {
                        s.extend([Ev::Prompt(0, 0), Ev::Stop(0, true)]);
                    }
                    s.push(Ev::Later(0, 10));
                    if unit {
                        s.push(Ev::Summ(Say::Malformed, 0, Vec::new()));
                    }
                    // the beginning is the same in every window of its kind: one of them asks after its events
                    let before = s.len();
                    let unasked = if p == 0 && say_at <= 1 && e_at == 0 { 0 } else { before };
                    s.push(match e {
                        // a process that ends inside the call
                        Ev::Restart => Ev::Kill(p as u8),
                        e => Ev::Summ(say, p as u8, vec![e.clone()]),
                    });
                    out.push(Case { label: format!("window unit={unit} {} {e:?} {say:?}", POINTS[p]), events: s, git: false, unasked });
                }
            }
        }
    }
    out
}

#[test]
fn the_four_rules_hold_over_the_fixed_seeds_and_every_window() {
    let length: usize = std::env::var("MEMBATON_TEST_LENGTH").ok().map_or(40, |v| v.parse().expect("MEMBATON_TEST_LENGTH"));
    let seeds = std::env::var("MEMBATON_TEST_SEEDS").ok().map(|v| {
        let (a, b) = v.split_once("..").expect("MEMBATON_TEST_SEEDS=<from>..<to>");
        a.parse::<u64>().unwrap()..b.parse::<u64>().unwrap()
    });
    let fixed = seeds.is_none();
    // one sequence in eight runs with git
    let mut cases: Vec<Case> = seeds.unwrap_or(0..12).map(|s| Case { label: format!("seed {s}"), events: sequence(s, length), git: s % 8 == 0, unasked: 0 }).collect();
    cases.extend(directed::all().into_iter().map(|(n, git, events)| Case { label: format!("directed: {n}"), events, git, unasked: 0 }));
    let started = std::time::Instant::now();
    let n = cases.len();
    let mut stats = all(cases);
    println!("random and directed: {:.1} s", started.elapsed().as_secs_f32());
    let started = std::time::Instant::now();
    let w = windows();
    let m = w.len();
    stats.merge(&all(w));
    println!("windows: {m} in {:.1} s", started.elapsed().as_secs_f32());
    report(&stats, n + m);
    if fixed {
        let missing: Vec<&str> = STATES.iter().filter(|s| !stats.0.contains_key(&format!("state: {s}"))).chain(CHECKS.iter().filter(|c| !stats.0.contains_key(**c))).copied().collect();
        assert!(missing.is_empty(), "never reached: {missing:#?}");
    }
}

#[path = "invariants/directed.rs"]
mod directed;
