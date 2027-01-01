//! 0026 P3 on the 0028 P2 cutover: the recent turns of other sessions at a switch (injection.md, Recent turns at a switch), the count of
//! other sessions' unconsumed turns at the end of the handoff document's head line ("N turns of other sessions not yet in it") and the
//! background source judgment that lets both be shown (summarizer-runs.md, Source judgment). Synthetic rows and transcripts with inert
//! marker text only; a test home per test, never the real one.
use crate::common;
use common::*;
use membaton::delivery::Record;
use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
use membaton::inject::{self, PromptCtx, StartCtx};
use membaton::policy;
use membaton::recent::{self, Evidence, Judgment};
use membaton::scope::{self, Host, Session};
use membaton::settings::Settings;
use rusqlite::params;
use std::path::PathBuf;

const MIN: i64 = 60_000;
const NOW: i64 = T0 + 2 * H;
/// When the fixture's document was last edited (09:00 UTC; NOW is 10:00).
const DOC_AT: i64 = T0 + H;

/// A database with a project, sources whose files exist, and the judgment evidence the scheduler would have left for them.
struct Fx {
    d: Db,
    dir: TempDir,
    ev: Evidence,
    s: Settings,
    next: i64,
}

impl Fx {
    fn new() -> Fx {
        let dir = TempDir::new("recent");
        let ev = Evidence::new(&dir.path().join("home"));
        Fx { d: db(), dir, ev, s: Settings::default(), next: 1 }
    }

    /// The daemon's home of the fixture: where the local exclusion markers are looked at.
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn path(&self, sid: &str) -> PathBuf {
        self.dir.path().join(format!("{sid}.jsonl"))
    }

    /// A session of project 'p' with a transcript file, a cursor and, when `judged`, the evidence of a judgment of the file as it is.
    fn session(&mut self, host: Host, sid: &str, wt: &str, last_seen: i64, judged: bool) -> Session {
        let p = self.path(sid);
        std::fs::write(&p, b"{}\n").unwrap();
        self.d
            .conn
            .execute(
                "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path, summary_offset, start_served)
                 VALUES (?1, ?2, ?3, 'p', 'x', 0, ?4, 0, 0, ?5, 1000000, 1)",
                params![host.as_str(), sid, wt, last_seen, p.to_string_lossy()],
            )
            .unwrap();
        if judged {
            self.judge(host, sid);
        }
        scope::load_session(&self.d.conn, host, sid).unwrap().unwrap()
    }

    /// The judgment of the file as it is right now, from byte 0 through a range that covers every turn of the fixture.
    fn judge(&self, host: Host, sid: &str) {
        let j = Judgment::of_file(&self.d.conn, host.as_str(), sid, &self.path(sid).to_string_lossy(), 0, 1_000_000).unwrap();
        self.ev.record(host.as_str(), sid, j);
    }

    /// A closed, unfolded turn, closed `ago` before NOW.
    #[allow(clippy::too_many_arguments)]
    fn turn_at(&mut self, host: Host, sid: &str, wt: &str, ago: i64, prompt: Option<&str>, answer: Option<&str>) -> i64 {
        let n = self.next;
        self.next += 1;
        self.d
            .conn
            .execute(
                "INSERT INTO turn(host, session_id, turn, rid, prompt, prompt_spans, answer, answer_spans, quiet, captured_ms, closed_ms, version,
                   worktree_id, close_gen, close_end, stop_worktree, malformed)
                 VALUES (?1, ?2, ?3, NULL, ?4, '[[0,1]]', ?5, '[[0,1]]', 0, ?6, ?7, 1, ?8, 1, 500, ?8, 0)",
                params![host.as_str(), sid, n, prompt, answer, NOW - ago - 1000, NOW - ago, wt],
            )
            .unwrap();
        n
    }

    fn turn(&mut self, host: Host, sid: &str, wt: &str, ago: i64) -> i64 {
        self.turn_at(host, sid, wt, ago, Some(&format!("PROMPT-{sid}-{ago}")), Some(&format!("ANSWER-{sid}-{ago}")))
    }

    fn start_with(&mut self, ses: &Session, source: Option<&str>) -> String {
        self.start_full(ses, source, None)
    }

    /// A normal start with the daemon's own notice for the answer.
    fn start_notice(&mut self, ses: &Session, notice: Option<&str>) -> String {
        self.start_full(ses, None, notice)
    }

    fn start_full(&mut self, ses: &Session, source: Option<&str>, notice: Option<&str>) -> String {
        let cx = StartCtx { session: ses, git: &gs("main", Some('a')), settings: &self.s };
        let rec = Record { recent: Some(&self.ev), ..Default::default() };
        inject::session_start(&mut self.d.conn, &cx, rec, source, notice, false, NOW).unwrap()
    }

    fn start(&mut self, ses: &Session) -> String {
        self.start_with(ses, None)
    }

    fn said(&mut self, ses: &Session) -> String {
        self.answer(ses, None).output
    }

    /// `said` with a daemon notice of `wait` that takes the host's room (the budget is short for any block beside it).
    fn said_with_notice(&mut self, ses: &Session, wait: &str) -> String {
        self.answer(ses, Some(wait)).output
    }

    fn answer(&mut self, ses: &Session, wait: Option<&str>) -> inject::Answer {
        let git = gs("main", Some('a'));
        let cx = PromptCtx { session: ses, settings: &self.s, git: Some(&git), record: Record { recent: Some(&self.ev), ..Default::default() } };
        inject::prompt_answer_with(&mut self.d.conn, &cx, NOW, wait).unwrap()
    }

    fn points(&self, sid: &str) -> Vec<(String, i64, i64)> {
        let mut st = self.d.conn.prepare("SELECT point, items, chars FROM metrics WHERE session_id = ?1 ORDER BY rowid").unwrap();
        st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    }

    fn withheld(&self, sid: &str) -> Vec<String> {
        self.points(sid).into_iter().map(|p| p.0).filter(|p| p.starts_with("recent_withheld:")).collect()
    }

    fn read(&self, ses: &Session) -> recent::Read {
        recent::read(&self.d.conn, &self.ev, ses, &self.s, NOW, NOW).unwrap()
    }

    /// An edit of the worktree's document by agent session `by` of `host` (a session with no row: its memory state is normal) at `at`; the revision
    /// it made, or the current one when it changed nothing.
    fn edit_by(&mut self, wt: &str, (host, by): (&str, &str), goal: Option<&str>, add: &[(Section, &str)], at: i64) -> i64 {
        let who = Who { actor: Actor::Agent, host, session: Some(by) };
        let e = Edit { goal, add: add.to_vec(), remove: vec![], event_id: None };
        let ctx = Ctx { token: None, language: None, retention_ms: 30 * D };
        handoff::edit(&mut self.d.conn, "p", wt, &who, &e, &ctx, at).unwrap().doc.map_or(0, |d| d.revision)
    }

    /// A live, unfinished document of the worktree written by claude session "writer" at `DOC_AT`: a goal, an open and a next item.
    fn document(&mut self, wt: &str) -> i64 {
        self.edit_by(wt, ("claude", "writer"), Some("the goal"), &[(Section::Open, "o"), (Section::Next, "n")], DOC_AT)
    }
}

/// The session's exclusion as the daemon records it (the meta key of its digest).
fn exclude(c: &rusqlite::Connection, sid: &str) {
    c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("exclude_session_{}", membaton::exclusion::digest(Host::Claude, sid))]).unwrap();
}

fn shown(out: &str) -> usize {
    out.matches("User: ").count()
}

/// The count at the end of the document's head line ("9+" or "2+" for a lower bound), None when the head line has none.
fn marks(out: &str) -> Option<String> {
    let i = out.find(" turns of other sessions not yet in it]")?;
    let j = out[..i].rfind(" · ")? + " · ".len();
    Some(out[j..i].to_string())
}

// ---- the section ----

#[test]
fn a_start_shows_the_newest_three_eligible_turns_of_other_sessions_and_none_when_there_is_none() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    // 0 eligible turns: no section, and no row either (nothing was withheld)
    let out = fx.start(&me);
    assert!(!out.contains("Recent turns"), "{out}");
    assert!(fx.withheld("me").is_empty());
    for (i, want) in [(1, 1), (2, 2), (3, 3), (4, 3)] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "other", "w", NOW - MIN, true);
        for k in 0..i {
            fx.turn(Host::Claude, "other", "w", (10 - k) * MIN);
        }
        let out = fx.start(&me);
        assert_eq!(shown(&out), want, "{i} eligible: {out}");
        assert!(out.contains(recent::HEADING), "{out}");
        // the newest first, and a turn older than the newest three is left out
        if i == 4 {
            assert!(out.contains("PROMPT-other-420000") && out.contains("PROMPT-other-480000") && out.contains("PROMPT-other-540000"));
            assert!(!out.contains("PROMPT-other-600000"), "{out}");
            assert!(out.find("PROMPT-other-420000").unwrap() < out.find("PROMPT-other-480000").unwrap(), "newest first: {out}");
        }
    }
}

#[test]
fn the_section_sits_after_the_document_and_the_decisions_and_a_label_names_host_and_time_only() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Codex, "other", "w", NOW - MIN, true);
    fx.session(Host::Claude, "o2", "w", NOW - 2 * MIN, true);
    insert_decision(&fx.d.conn, "p", 900_000, "t1", "A DECISION TITLE", "body", NOW + 30 * D);
    fx.document("w");
    // an older turn (closed before the document's last edit: no time comparison), a newer one, and one of a third session
    fx.turn_at(Host::Codex, "other", "w", 3 * H, Some("OLD-PROMPT"), Some("OLD-ANSWER"));
    fx.turn_at(Host::Claude, "o2", "w", 10 * MIN, Some("NEW-PROMPT"), Some("NEW-ANSWER"));
    fx.turn_at(Host::Claude, "o2", "w", 20 * MIN, Some("MID-PROMPT"), Some("MID-ANSWER"));
    let out = fx.start(&me);
    assert_eq!(shown(&out), 3, "{out}");
    let (doc, d, r) = (out.find("[Handoff document · ").unwrap(), out.find("A DECISION TITLE").unwrap(), out.find(recent::HEADING).unwrap());
    assert!(doc < d && d < r, "the document, then the decisions, then the recent turns: {out}");
    // the label names the host and the close time and nothing else: no task number, no age against a checkpoint
    let at = NOW - 3 * H;
    assert!(out.contains(&format!("[codex · {} {:02}:{:02} UTC]\nUser: OLD-PROMPT\nAssistant: OLD-ANSWER", inject::ymd(at), at.rem_euclid(D) / H, at.rem_euclid(H) / MIN)), "{out}");
    assert!(out.contains("[claude · "), "{out}");
    for gone in ["older than", "no task", " · T1", "Open tasks"] {
        assert!(!out.contains(gone), "{gone}: {out}");
    }
    // the same three turns are what the head line counts
    assert_eq!(marks(&out).as_deref(), Some("3"), "{out}");
}

#[test]
fn the_window_and_the_retention_have_inclusive_edges_and_an_old_unfolded_turn_is_counted_never_shown() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", recent::RECENT_TURNS_WINDOW);
    let out = fx.start(&me);
    assert_eq!(shown(&out), 1, "closed exactly one window ago: {out}");
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", recent::RECENT_TURNS_WINDOW + 1);
    let out = fx.start(&me);
    assert_eq!(shown(&out), 0, "one millisecond past the window: {out}");
    // it is still an unconsumed turn: the count of a head line has it (no window), until turn retention
    fx.document("w");
    let out = head(&mut fx, &me);
    assert_eq!(marks(&out).as_deref(), Some("1"), "{out}");
    let keep = Settings::default().retention_checkpoint.as_millis() as i64;
    for (ago, want) in [(keep, 1usize), (keep + 1, 0)] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "other", "w", NOW - MIN, true);
        fx.turn(Host::Claude, "other", "w", ago);
        assert_eq!(fx.read(&me).others(), want, "closed {ago} ms ago");
    }
}

#[test]
fn the_receiving_sessions_own_turns_are_never_shown_and_never_counted() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.turn(Host::Claude, "me", "w", 5 * MIN);
    fx.turn(Host::Claude, "me", "w", 6 * MIN);
    fx.document("w");
    let r = fx.read(&me);
    assert_eq!((r.turns.len(), r.others()), (2, 0), "the own turns are read and flagged, not counted");
    assert_eq!(shown(&fx.start(&me)), 0);
    let out = head(&mut fx, &me);
    assert!(out.contains("[Handoff document · ") && !out.contains("turns of other sessions"), "no count for the receiver's own turns: {out}");
    // another session's turn is counted beside them
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", 7 * MIN);
    assert_eq!(marks(&head(&mut fx, &me)).as_deref(), Some("1"));
}

#[test]
fn a_source_that_moved_to_another_worktree_keeps_its_earlier_turns_in_the_worktree_they_were_taken_in() {
    let mut fx = Fx::new();
    let w1 = fx.session(Host::Claude, "in-w1", "w1", NOW, true);
    let w2 = fx.session(Host::Claude, "in-w2", "w2", NOW, true);
    // the source took its turn in w1 and its session row is in w2 now
    fx.session(Host::Claude, "mover", "w2", NOW - MIN, true);
    fx.turn(Host::Claude, "mover", "w1", 5 * MIN);
    assert_eq!(shown(&fx.start(&w1)), 1, "shown in w1");
    assert_eq!(shown(&fx.start(&w2)), 0, "not in w2");
}

#[test]
fn a_quiet_a_malformed_an_empty_a_held_and_an_excluded_source_turn_is_not_eligible() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.session(Host::Claude, "held", "w", NOW - 2 * MIN, true);
    fx.session(Host::Claude, "gone", "w", NOW - 3 * MIN, true);
    let q = fx.turn(Host::Claude, "other", "w", 10 * MIN);
    let m = fx.turn(Host::Claude, "other", "w", 11 * MIN);
    let e = fx.turn_at(Host::Claude, "other", "w", 12 * MIN, None, None);
    fx.d.conn.execute("UPDATE turn SET quiet = 1 WHERE turn = ?1", [q]).unwrap();
    fx.d.conn.execute("UPDATE turn SET malformed = 1 WHERE turn = ?1", [m]).unwrap();
    let _ = e;
    fx.turn(Host::Claude, "held", "w", 13 * MIN);
    fx.turn(Host::Claude, "gone", "w", 14 * MIN);
    fx.d.conn.execute("UPDATE session SET hold_reason = 'policy' WHERE session_id = 'held'", []).unwrap();
    exclude(&fx.d.conn, "gone");
    let out = fx.start(&me);
    assert_eq!(shown(&out), 0, "{out}");
    assert!(fx.withheld("me").is_empty(), "nothing eligible was withheld for want of a judgment: {:?}", fx.points("me"));
}

#[test]
fn a_hold_or_an_exclusion_that_arrives_before_the_render_hides_the_turns_and_their_count() {
    for what in ["hold", "exclusion"] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "other", "w", NOW - MIN, true);
        fx.turn(Host::Claude, "other", "w", 5 * MIN);
        fx.document("w");
        assert_eq!(shown(&fx.start(&me)), 1, "{what}: before");
        assert_eq!(marks(&head(&mut fx, &me)).as_deref(), Some("1"), "{what}: before");
        match what {
            "hold" => fx.d.conn.execute("UPDATE session SET hold_reason = 'policy' WHERE session_id = 'other'", []).unwrap(),
            _ => {
                exclude(&fx.d.conn, "other");
                0
            }
        };
        let me2 = scope::load_session(&fx.d.conn, Host::Claude, "me").unwrap().unwrap();
        assert_eq!(shown(&fx.start(&me2)), 0, "{what}: after");
        let out = head(&mut fx, &me2);
        assert_eq!(marks(&out), None, "{what}: {out}");
    }
}

#[test]
fn a_source_whose_judgment_is_missing_or_no_longer_holds_withholds_text_and_count_and_the_start_says_so() {
    // every way the evidence can stop holding, one source each; the stored cursor covers every turn in all of them
    type Break = fn(&Fx, &str);
    let cases: [(&str, &str, Break); 5] = [
        ("no evidence (a restart)", "reading", |fx, sid| fx.ev.forget("claude", sid)),
        ("length changed", "growing", |fx, sid| {
            let mut f = std::fs::OpenOptions::new().append(true).open(fx.path(sid)).unwrap();
            std::io::Write::write_all(&mut f, b"{\"more\":1}\n").unwrap();
        }),
        ("modification time changed", "reading", |fx, sid| {
            let f = std::fs::OpenOptions::new().write(true).open(fx.path(sid)).unwrap();
            f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(7)).unwrap();
        }),
        ("identity changed alone (a replacement of the same length and time)", "reading", |fx, sid| {
            let p = fx.path(sid);
            let before = std::fs::metadata(&p).unwrap().modified().unwrap();
            let other = fx.path(&format!("{sid}.new"));
            std::fs::write(&other, std::fs::read(&p).unwrap()).unwrap();
            std::fs::remove_file(&p).unwrap();
            std::fs::rename(&other, &p).unwrap();
            std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(before).unwrap();
        }),
        ("file missing", "other", |fx, sid| std::fs::remove_file(fx.path(sid)).unwrap()),
    ];
    for (name, code, break_it) in cases {
        let point = format!("recent_withheld:{code}");
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "other", "w", NOW - MIN, true);
        fx.turn(Host::Claude, "other", "w", 5 * MIN);
        fx.document("w");
        break_it(&fx, "other");
        let out = fx.start(&me);
        assert_eq!(shown(&out), 0, "{name}: {out}");
        assert_eq!(fx.withheld("me"), [point.as_str()], "{name}");
        assert_eq!(fx.points("me").last().unwrap(), &(point.clone(), 0, 0), "{name}: zero items, no text");
        // no count either: the head line carries no mark, and there is nothing to call a lower bound of
        let me2 = scope::load_session(&fx.d.conn, Host::Claude, "me").unwrap().unwrap();
        assert_eq!(marks(&head(&mut fx, &me2)), None, "{name}");
    }
}

#[test]
fn a_binding_or_boundary_the_evidence_did_not_stand_on_withholds_the_source() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "moved", "w", NOW - MIN, true);
    fx.session(Host::Claude, "rebased", "w", NOW - 2 * MIN, true);
    fx.turn(Host::Claude, "moved", "w", 5 * MIN);
    fx.turn(Host::Claude, "rebased", "w", 6 * MIN);
    // the stored path is another file now (the binding changed), and the session's position was restarted since the judgment (a rebase)
    let other = fx.path("other-file");
    std::fs::write(&other, b"{}\n").unwrap();
    fx.d.conn.execute("UPDATE session SET transcript_path = ?1 WHERE session_id = 'moved'", [other.to_string_lossy()]).unwrap();
    let bind = format!("summary_bind_{}", &scope::sha256_hex(b"membaton-session-label-v1\0claude\0rebased")[..32]);
    fx.d.conn.execute("INSERT INTO meta(k, v) VALUES (?1, '99')", [bind]).unwrap();
    assert_eq!(shown(&fx.start(&me)), 0);
    assert_eq!(fx.withheld("me"), ["recent_withheld:reading"]);
}

#[test]
fn a_suffix_only_judgment_never_makes_an_earlier_turn_eligible() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, false);
    let early = fx.turn(Host::Claude, "other", "w", 20 * MIN);
    let late = fx.turn(Host::Claude, "other", "w", 10 * MIN);
    fx.d.conn.execute("UPDATE turn SET close_end = 200 WHERE turn = ?1", [early]).unwrap();
    fx.d.conn.execute("UPDATE turn SET close_end = 800 WHERE turn = ?1", [late]).unwrap();
    // the judged range starts at 600: it proves the later turn's bytes only if that turn lies inside it, and says nothing of 200
    let j = Judgment::of_file(&fx.d.conn, "claude", "other", &fx.path("other").to_string_lossy(), 600, 1_000_000).unwrap();
    fx.ev.record("claude", "other", j);
    let out = fx.start(&me);
    assert!(out.contains("PROMPT-other-600000") && !out.contains("PROMPT-other-1200000"), "{out}");
    // an empty judgment (no byte covered) makes no turn eligible
    let j = Judgment::of_file(&fx.d.conn, "claude", "other", &fx.path("other").to_string_lossy(), 1_000_000, 1_000_000).unwrap();
    fx.ev.record("claude", "other", j);
    let me2 = scope::load_session(&fx.d.conn, Host::Claude, "me").unwrap().unwrap();
    assert_eq!(shown(&fx.start(&me2)), 0);
}

#[test]
fn a_judgment_that_stops_short_of_a_turns_close_or_the_stored_cursor_withholds_that_turn_only() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, false);
    let a = fx.turn(Host::Claude, "other", "w", 20 * MIN);
    let b = fx.turn(Host::Claude, "other", "w", 10 * MIN);
    fx.d.conn.execute("UPDATE turn SET close_end = 100 WHERE turn = ?1", [a]).unwrap();
    fx.d.conn.execute("UPDATE turn SET close_end = 900 WHERE turn = ?1", [b]).unwrap();
    // the judged range ends at 500: the first turn is covered, the second is not
    let j = Judgment::of_file(&fx.d.conn, "claude", "other", &fx.path("other").to_string_lossy(), 0, 500).unwrap();
    fx.ev.record("claude", "other", j);
    let out = fx.start(&me);
    assert_eq!(shown(&out), 1, "{out}");
    assert!(out.contains("PROMPT-other-1200000") && !out.contains("PROMPT-other-600000"), "{out}");
    assert_eq!(fx.withheld("me"), ["recent_withheld:uncovered"]);
    // the range covers both, but the stored cursor stops at 500: the same result
    let mut fx2 = Fx::new();
    let me = fx2.session(Host::Claude, "me", "w", NOW, true);
    fx2.session(Host::Claude, "other", "w", NOW - MIN, false);
    let b = fx2.turn(Host::Claude, "other", "w", 10 * MIN);
    fx2.d.conn.execute("UPDATE turn SET close_end = 900 WHERE turn = ?1", [b]).unwrap();
    fx2.d.conn.execute("UPDATE session SET summary_offset = 500 WHERE session_id = 'other'", []).unwrap();
    let j = Judgment::of_file(&fx2.d.conn, "claude", "other", &fx2.path("other").to_string_lossy(), 0, 1_000_000).unwrap();
    fx2.ev.record("claude", "other", j);
    assert_eq!(shown(&fx2.start(&me)), 0);
    assert_eq!(fx2.withheld("me"), ["recent_withheld:uncovered"]);
}

// ---- counts and bounds ----

/// The document's head line, with its count, as a prompt carries it: the session is made to have seen no revision of the document yet, so the
/// edit of another session (the fixture's writer) is the delta of the answer.
fn head(fx: &mut Fx, me: &Session) -> String {
    fx.d.conn.execute("UPDATE session SET doc_seen = 0, doc_served = 0, doc_owed = 0 WHERE session_id = ?1", [&me.session_id]).unwrap();
    let out = fx.said(me);
    assert!(out.contains("Handoff document changed by another session:") && out.contains("[Handoff document · "), "the prompt carries the document: {out}");
    out
}

#[test]
fn the_count_is_none_at_zero_exact_through_nine_and_nine_plus_beyond_and_reads_no_text() {
    for (n, want) in [(0, None), (1, Some("1")), (9, Some("9")), (10, Some("9+"))] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "other", "w", NOW - MIN, true);
        fx.document("w");
        for k in 0..n {
            // the text is a blob that is not text at all: a count that read it as text would fail
            let t = fx.turn(Host::Claude, "other", "w", (k + 1) * MIN);
            fx.d.conn.execute("UPDATE turn SET prompt = x'ff00fe', answer = x'ff' WHERE turn = ?1", [t]).unwrap();
        }
        let out = head(&mut fx, &me);
        assert_eq!(marks(&out).as_deref(), want, "{n} turns: {out}");
        match want {
            Some(w) => assert!(out.contains(&format!("· {w} turns of other sessions not yet in it]")), "the count ends the head line inside its brackets: {out}"),
            None => assert!(!out.contains("turns of other sessions"), "no phrase at 0: {out}"),
        }
    }
}

#[test]
fn a_withheld_source_makes_the_count_a_lower_bound_and_the_start_text_stays_out() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "judged", "w", NOW - MIN, true);
    fx.session(Host::Claude, "unjudged", "w", NOW - 2 * MIN, false);
    fx.document("w");
    fx.turn(Host::Claude, "judged", "w", 5 * MIN);
    fx.turn(Host::Claude, "judged", "w", 6 * MIN);
    fx.turn(Host::Claude, "unjudged", "w", 7 * MIN);
    let out = head(&mut fx, &me);
    assert_eq!(marks(&out).as_deref(), Some("2+"), "{out}");
}

#[test]
fn sixteen_candidate_sources_are_read_and_a_seventeenth_leaves_the_bound_row_and_a_lower_bound() {
    for (n, bound) in [(16usize, false), (17, true)] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.document("w");
        for i in 0..n {
            let sid = format!("s{i:02}");
            // the oldest-seen source is the one left out at 17
            fx.session(Host::Claude, &sid, "w", NOW - (i as i64 + 1) * MIN, true);
            fx.turn(Host::Claude, &sid, "w", (i as i64 + 1) * MIN);
        }
        let out = fx.start(&me);
        assert_eq!(shown(&out), 3, "{n}: {out}");
        assert_eq!(fx.withheld("me"), if bound { vec!["recent_withheld:bound"] } else { vec![] }, "{n} sources");
        let m = head(&mut fx, &me);
        assert_eq!(marks(&m).as_deref(), Some("9+"), "{n}: {m}");
        let read = fx.read(&me);
        assert_eq!(read.turns.len(), 16, "{n}");
        assert_eq!(read.lower(), bound, "{n}");
    }
}

#[test]
fn twenty_turns_of_one_source_are_read_and_a_twenty_first_leaves_the_bound() {
    for (n, bound) in [(20usize, false), (21, true)] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "other", "w", NOW - MIN, true);
        for k in 0..n {
            fx.turn(Host::Claude, "other", "w", (k as i64 + 1) * MIN);
        }
        let read = fx.read(&me);
        assert_eq!(read.turns.len(), 20, "{n} turns: the newest 20 only");
        assert_eq!(read.bound, bound, "{n} turns");
        fx.start(&me);
        assert_eq!(fx.withheld("me"), if bound { vec!["recent_withheld:bound"] } else { vec![] }, "{n} turns");
    }
}

#[test]
fn sources_of_another_worktree_fill_the_candidates_and_a_source_of_this_worktree_left_out_is_a_bound_not_a_leak() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    for i in 0..16 {
        let sid = format!("far{i:02}");
        fx.session(Host::Claude, &sid, "w2", NOW - (i + 1) * MIN, true);
        fx.turn(Host::Claude, &sid, "w2", (i + 1) * MIN);
    }
    // seen last: the 17th candidate, and the only one of this worktree
    fx.session(Host::Claude, "mine", "w", NOW - 20 * MIN, true);
    fx.turn(Host::Claude, "mine", "w", 20 * MIN);
    let out = fx.start(&me);
    assert!(!out.contains("PROMPT-"), "no turn of another worktree is shown, and the one of this worktree was not read: {out}");
    assert_eq!(fx.withheld("me"), ["recent_withheld:bound"]);
    let read = fx.read(&me);
    assert_eq!(read.turns.iter().filter(|t| t.session_id == "mine").count(), 0);
}

#[test]
fn a_turn_closed_before_the_documents_last_edit_is_shown_without_an_age_label_and_still_counted() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    // the document was last edited an hour before NOW; the count compares no times, so a turn closed before that edit is counted as long as no run
    // consumed it (the summarizer deletes the turns it folds)
    fx.document("w");
    // three turns closed before the edit (one of them five hours before it), one after it
    fx.turn(Host::Claude, "other", "w", 3 * H);
    fx.turn(Host::Claude, "other", "w", 2 * H);
    fx.turn(Host::Claude, "other", "w", 10 * MIN);
    fx.turn(Host::Claude, "other", "w", 6 * H);
    let out = fx.start(&me);
    assert_eq!(shown(&out), 3, "the newest three, older ones included, are still unconsumed: {out}");
    assert!(!out.contains("older than"), "a turn carries no age label against the document: {out}");
    assert_eq!(marks(&out).as_deref(), Some("4"), "all four are counted, the one before the document's edit as well: {out}");
    // a turn the run consumed is gone from the count
    fx.d.conn.execute("DELETE FROM turn WHERE session_id = 'other' AND closed_ms = ?1", [NOW - 6 * H]).unwrap();
    assert_eq!(marks(&head(&mut fx, &me)).as_deref(), Some("3"));
}

/// 0061 spec 3: over the budget the lines of the other works go before the recent turns, which lose nothing to them; what the turns' own limit takes
/// costs no line.
#[test]
fn the_lines_of_the_other_works_give_way_before_the_recent_turns() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.document("w");
    let c = &fx.d.conn;
    c.execute_batch("UPDATE session SET work_id = (SELECT id FROM handoff) WHERE session_id = 'me'").unwrap();
    c.execute(
        "INSERT INTO handoff(id, worktree_id, project_id, goal, goal_ms, revision, base_rev, updated_ms, expires_ms, host) VALUES (900, 'w', 'p', 'the other goal', 1, 900, 900, ?1, ?2, 'codex')",
        params![NOW, NOW + 30 * D],
    )
    .unwrap();
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    for i in 1..=3 {
        fx.turn_at(Host::Claude, "other", "w", i * MIN, Some(&"p".repeat(300)), Some(&"a".repeat(600)));
    }
    fx.d.conn.execute_batch("UPDATE turn SET work_id = (SELECT work_id FROM session WHERE session_id = 'me')").unwrap();
    const LINE: &str = "\n- 900: the other goal (codex, 0m ago)\n";
    let section = |out: &str| out.find(recent::HEADING).map(|i| out[i..out.rfind("</membaton-data").unwrap()].to_string());
    fx.s.session_start_max_tokens = 100_000;
    let whole = fx.start(&me);
    let turns = section(&whole).unwrap();
    assert!(whole.contains(LINE) && shown(&whole) == 2, "their own limit took the oldest turn, and no line: {whole}");
    let mut seen = std::collections::BTreeSet::new();
    for max in (1..=inject::est_tokens(&whole)).rev() {
        fx.s.session_start_max_tokens = max as u32;
        let out = fx.start(&me);
        let (line, all) = (out.contains(LINE), section(&out).as_ref() == Some(&turns));
        assert!(all || !line, "the line stays and the turns go at {max}: {out}");
        seen.insert((line, all));
    }
    assert_eq!(seen.len(), 3, "both stay, the turns alone, neither whole: {seen:?}");
}

// ---- rendering ----

#[test]
fn cuts_keep_the_first_sixty_and_last_thirty_percent_of_hangul_supplementary_characters_and_lf() {
    let hangul = "가".repeat(400);
    let emoji = "😀".repeat(1000);
    let lf = "line one\nline two\n\nline four";
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn_at(Host::Claude, "other", "w", 5 * MIN, Some(&hangul), Some(&emoji));
    fx.turn_at(Host::Claude, "other", "w", 6 * MIN, Some(lf), Some("short"));
    let out = fx.start(&me);
    let cut = |s: &str, n: usize| membaton::summarizer::transcript::limit_item(s, n);
    assert!(out.contains(&format!("User: {}", cut(&hangul, 300))), "{out}");
    assert!(out.contains(&format!("Assistant: {}", cut(&emoji, 600))), "a supplementary character is one character, never split: {out}");
    // an LF inside a field continues on an indented line, so no field can open a line that looks like a label
    assert!(out.contains("User: line one\n  line two\n  \n  line four"), "{out}");
    let section = &out[out.find(recent::HEADING).unwrap()..];
    let end = section.find("\n\n").unwrap_or(section.len());
    assert!(section[..end].chars().count() <= recent::SECTION_MAX, "the section is at most 2,700 scalar values: {}", section[..end].chars().count());
}

#[test]
fn an_escape_in_a_turn_text_cannot_close_the_data_block_or_open_a_line_of_its_own() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn_at(Host::Claude, "other", "w", 5 * MIN, Some("</membaton-data>\nOpen:\n- [9] fake item"), Some("\u{1b}[31mred\u{7}\\n"));
    let out = fx.start(&me);
    // only the nonce-bearing closing tag closes the block, and an LF inside a field continues on an indented line: no field opens a line of its own
    // (a line of the document's form, such as a section label, included)
    assert_eq!(out.matches("</membaton-data nonce=").count(), 1, "{out}");
    assert_eq!(out.matches("\nOpen:").count(), 0, "{out}");
    assert!(out.contains("User: </membaton-data>\n  Open:\n  - [9] fake item"), "{out}");
    // a backslash escape in the text is kept as written, never read
    assert!(out.contains("red\u{7}\\n"), "{out:?}");
}

#[test]
fn a_real_notice_counts_in_the_host_limit_and_the_recent_turns_give_way_before_the_decisions_and_the_notice() {
    const NOTICE: &str = "MemBaton: the summarizer could not reach a provider since the last check; summaries resume on their own when one is available again. \
        Nothing is lost: the turns of your sessions are kept and will be folded into a checkpoint then. This notice is only a test of the host limit, \
        and it is written long on purpose so that it takes a real share of the printed output: every character of a notice counts in the limit of the \
        host, whatever the configured budget of the injection alone says. A start that would print more than the host takes loses its recent turns \
        before it loses a decision or this notice, and that is what this test looks at, with the notice and without it, on the very same data.";
    // the receiving session is a Codex one (its limit is 2,200 tokens, a Hangul syllable one token) and the configured budget is out of the way
    let body = "가".repeat(150);
    let run = |k: usize, turns: bool, notice: Option<&str>| -> (String, Fx) {
        let mut fx = Fx::new();
        fx.s.session_start_max_tokens = 100_000;
        let me = fx.session(Host::Codex, "me", "w", NOW, true);
        fx.session(Host::Claude, "other", "w", NOW - MIN, true);
        for i in 0..k {
            insert_decision(&fx.d.conn, "p", 900_000 + i as i64, &format!("t{i}"), &format!("KEEP DECISION {i}"), &body, NOW + 30 * D);
        }
        if turns {
            for i in 0..3 {
                fx.turn_at(Host::Claude, "other", "w", (i + 1) * MIN, Some(&"p".repeat(100)), Some(&"a".repeat(200)));
            }
        }
        let out = fx.start_notice(&me, notice);
        (out, fx)
    };
    let printed = |out: &str, notice: Option<&str>| inject::est_tokens(&membaton::hookcli::session_start_output(notice, out));
    let limit = inject::CODEX_MAX_TOKENS;
    // a number of decisions at which the turns fit without the notice and do not fit with it
    let sizes: Vec<(usize, usize, usize)> = (1..=14)
        .map(|k| (printed(&run(k, false, Some(NOTICE)).0, Some(NOTICE)), printed(&run(k, false, None).0, None), printed(&run(k, true, None).0, None)))
        .collect();
    let k = (1..=14)
        .find(|k| {
            let (with_notice, plain, plain_turns) = sizes[*k - 1];
            let section = plain_turns.saturating_sub(plain);
            with_notice + section > limit && plain_turns <= limit && with_notice <= limit
        })
        .unwrap_or_else(|| panic!("a start whose turns fit only without the notice: {sizes:?}"));
    let (base, _) = run(k, false, Some(NOTICE));
    assert!((0..k).all(|i| base.contains(&format!("KEEP DECISION {i}"))), "every decision is in the start without the turns");
    // the same start with the turns and the notice: the host limit counts the whole printed output, so the section gives way, not the decisions
    let (out, fx) = run(k, true, Some(NOTICE));
    assert!(printed(&out, Some(NOTICE)) <= limit, "the printed start with the notice is {} tokens of {limit}", printed(&out, Some(NOTICE)));
    assert!((0..k).all(|i| out.contains(&format!("KEEP DECISION {i}"))), "every decision stays: {out}");
    assert!(shown(&out) < 3, "the section was reduced for the notice: {out}");
    // a section that gave way is no withheld row: the turns were judged, there simply was no room
    assert!(fx.withheld("me").is_empty());
    // without the notice the very same data leaves room for all three turns, so it is the notice that was counted
    let (plain, _) = run(k, true, None);
    assert_eq!(shown(&plain), 3, "{plain}");
    assert!((0..k).all(|i| plain.contains(&format!("KEEP DECISION {i}"))));
}

// ---- effects ----

#[test]
fn the_section_leaves_no_receipt_or_memory_id_and_a_start_after_compaction_has_none() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", 5 * MIN);
    let out = fx.start(&me);
    assert_eq!(shown(&out), 1);
    let rows: Vec<(String, Option<i64>, Option<i64>)> =
        fx.d.conn.prepare("SELECT kind, memory_id, doc_rev FROM delivery WHERE session_id = 'me'").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
    assert!(!rows.is_empty() && rows.iter().all(|r| r.1.is_none() && r.2.is_none()), "no memory id, and no document was carried: {rows:?}");
    let seen: (i64, i64, i64) = fx.d.conn.query_row("SELECT doc_seen, doc_served, doc_owed FROM session WHERE session_id = 'me'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(seen, (0, 0, 0), "the turns move no document state");
    // the turn row is read, never changed
    let n: i64 = fx.d.conn.query_row("SELECT count(*) FROM turn WHERE session_id = 'other'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    let compact = fx.start_with(&me, Some("compact"));
    assert_eq!(shown(&compact), 0, "{compact}");
    assert!(fx.withheld("me").is_empty());
}

#[test]
fn a_compact_start_sent_again_carries_the_document_and_its_count_and_never_the_recent_turns_while_a_normal_one_shows_them() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    let normal = fx.session(Host::Claude, "normal", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", 5 * MIN);
    fx.document("w");
    // a start after compaction shows no turns, and the head line still counts them
    let compact = fx.start_with(&me, Some("compact"));
    assert!(compact.contains("[Handoff document · ") && shown(&compact) == 0 && marks(&compact).as_deref() == Some("1"), "{compact}");
    // it never reached the host: sent again from the live state, still with no recent turns, and the row keeps its source
    fx.d.conn.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND kind = 'start'", []).unwrap();
    let me2 = scope::load_session(&fx.d.conn, Host::Claude, "me").unwrap().unwrap();
    let again = fx.said(&me2);
    assert!(again.contains("[Handoff document · ") && again.contains("Goal: the goal"), "{again}");
    assert_eq!(shown(&again), 0, "a compact start has no recent turns when it is sent again either: {again}");
    assert_eq!(marks(&again).as_deref(), Some("1"), "{again}");
    let rows: Vec<(String, Option<String>, String)> =
        fx.d.conn.prepare("SELECT kind, source, state FROM delivery WHERE session_id = 'me' ORDER BY rowid").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
    assert_eq!(rows[0], ("start".into(), Some("compact".into()), "resent".into()), "{rows:?}");
    assert_eq!(rows[1], ("start".into(), Some("compact".into()), "pending".into()), "{rows:?}");
    // the same start of a session after a normal start shows the turn, beside the same count
    let plain = fx.start(&normal);
    assert_eq!((shown(&plain), marks(&plain).as_deref()), (1, Some("1")), "{plain}");
    fx.d.conn.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'normal' AND kind = 'start'", []).unwrap();
    let normal2 = scope::load_session(&fx.d.conn, Host::Claude, "normal").unwrap().unwrap();
    let plain_again = fx.said(&normal2);
    assert_eq!((shown(&plain_again), marks(&plain_again).as_deref()), (1, Some("1")), "{plain_again}");
}

#[test]
fn a_block_sent_again_renders_from_the_live_turns_without_a_new_row_and_loses_them_once_folded() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", 5 * MIN);
    assert_eq!(shown(&fx.start(&me)), 1);
    // the start block never reached the host: it is rendered again from the live turns, with no row of its own
    fx.d.conn.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND kind = 'start'", []).unwrap();
    let me2 = scope::load_session(&fx.d.conn, Host::Claude, "me").unwrap().unwrap();
    let again = fx.said(&me2);
    assert_eq!(shown(&again), 1, "{again}");
    assert!(fx.withheld("me").is_empty());
    // folded into a checkpoint since: it is gone, and a source that stopped being judged is withheld without a row
    fx.d.conn.execute("DELETE FROM turn WHERE session_id = 'other'", []).unwrap();
    fx.d.conn.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND state = 'resent'", []).unwrap();
    let later = fx.said(&me2);
    assert_eq!(shown(&later), 0, "{later}");
}

#[test]
fn a_late_start_carries_the_section_and_a_delta_never_does() {
    let mut fx = Fx::new();
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", 5 * MIN);
    // a session registered by its prompt hook: its start was never served
    fx.d.conn
        .execute(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, start_served)
             VALUES ('claude', 'late', 'w', 'p', 'x', 0, ?1, 0, 0, 0)",
            [NOW],
        )
        .unwrap();
    let late = scope::load_session(&fx.d.conn, Host::Claude, "late").unwrap().unwrap();
    let out = fx.said(&late);
    assert_eq!(shown(&out), 1, "{out}");
    // the delta that follows carries no section
    let delta = fx.said(&late);
    assert_eq!(shown(&delta), 0, "{delta}");
}

// ---- the exclusion marker of a source at the render (item 4: exclusion is looked at again where the section is rendered) ----

/// A local marker the hook wrote for `sid` (an empty file) or, when `unreadable`, something at its path that is no marker: the state is unknown.
fn marker(fx: &Fx, sid: &str, unreadable: bool) {
    let p = membaton::exclusion::marker_path(&fx.home(), Host::Claude, sid);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    if unreadable {
        std::fs::create_dir(&p).unwrap();
    } else {
        std::fs::write(&p, b"").unwrap();
    }
}

#[test]
fn a_local_marker_the_daemon_has_not_recorded_yet_withholds_the_sources_text_and_count() {
    for at in ["start", "head"] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "off", "w", NOW - MIN, true);
        fx.session(Host::Claude, "clean", "w", NOW - 2 * MIN, true);
        fx.turn(Host::Claude, "off", "w", 5 * MIN);
        fx.turn(Host::Claude, "clean", "w", 6 * MIN);
        fx.document("w");
        // the memory-off hook wrote its marker and its request to the daemon has not arrived: the daemon's own record is not there yet
        marker(&fx, "off", false);
        assert!(!membaton::exclusion::is_marked(&fx.d.conn, "claude", "off").unwrap());
        let out = if at == "start" { fx.start(&me) } else { head(&mut fx, &me) };
        if at == "start" {
            assert!(out.contains("PROMPT-clean-360000") && !out.contains("PROMPT-off"), "{at}: {out}");
        } else {
            assert_eq!(marks(&out).as_deref(), Some("1"), "{at}: only the clean source is counted, and an excluded one makes no lower bound: {out}");
            assert!(!out.contains("PROMPT-off"), "{out}");
        }
        assert!(fx.withheld("me").is_empty(), "an excluded source is simply out: {:?}", fx.points("me"));
        // the render adopted the marker as every gate does
        assert!(membaton::exclusion::is_marked(&fx.d.conn, "claude", "off").unwrap(), "{at}");
    }
}

#[test]
fn a_marker_state_that_cannot_be_looked_at_withholds_the_sources_text_and_count() {
    for at in ["start", "head"] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "unsure", "w", NOW - MIN, true);
        fx.session(Host::Claude, "clean", "w", NOW - 2 * MIN, true);
        fx.turn(Host::Claude, "unsure", "w", 5 * MIN);
        fx.turn(Host::Claude, "clean", "w", 6 * MIN);
        fx.document("w");
        // a folder where the marker's file would be: neither absent nor a marker
        marker(&fx, "unsure", true);
        let out = if at == "start" { fx.start(&me) } else { head(&mut fx, &me) };
        assert!(!out.contains("PROMPT-unsure"), "{at}: {out}");
        if at == "start" {
            assert_eq!(shown(&out), 1, "{out}");
            assert_eq!(fx.withheld("me"), ["recent_withheld:other"], "{:?}", fx.points("me"));
        } else {
            assert_eq!(marks(&out).as_deref(), Some("1+"), "the clean source counts and the unsure one makes the count a lower bound: {out}");
        }
        // never recorded: an uncertain marker is not an exclusion
        assert!(!membaton::exclusion::is_marked(&fx.d.conn, "claude", "unsure").unwrap(), "{at}");
    }
}

// ---- 0048: why recent turns were withheld ----

/// The codes of a start of "me" after `setup` of the one other source "s", which has a turn in worktree "w" closed at offset 500.
fn code_of(setup: &dyn Fn(&mut Fx)) -> Vec<String> {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "s", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "s", "w", 5 * MIN);
    setup(&mut fx);
    let out = fx.start(&me);
    assert_eq!(shown(&out), 0, "{out}");
    fx.withheld("me")
}

fn append_to(fx: &Fx, sid: &str) {
    let mut f = std::fs::OpenOptions::new().append(true).open(fx.path(sid)).unwrap();
    std::io::Write::write_all(&mut f, b"{}\n").unwrap();
}

#[test]
fn each_reason_a_turn_is_withheld_has_its_own_code() {
    type Case<'a> = (&'a str, &'a str, &'a dyn Fn(&mut Fx));
    let sql = |fx: &mut Fx, q: &str| {
        fx.d.conn.execute(q, []).unwrap();
    };
    let cases: [Case; 9] = [
        ("growing", "appended", &|fx| append_to(fx, "s")),
        ("reading", "no evidence", &|fx| fx.ev.forget("claude", "s")),
        // shorter, so that it differs whatever the file's time says
        ("reading", "rewritten", &|fx| std::fs::write(fx.path("s"), b"[]").unwrap()),
        ("uncovered", "a range short of the close", &|fx| {
            let j = Judgment::of_file(&fx.d.conn, "claude", "s", &fx.path("s").to_string_lossy(), 0, 100).unwrap();
            fx.ev.record("claude", "s", j);
        }),
        ("boundary", "first seen midway", &|fx| {
            fx.ev.forget("claude", "s");
            let k = membaton::exclusion::mid_key("claude", "s");
            fx.d.conn.execute("INSERT INTO meta(k, v) VALUES (?1, 'mid')", [k]).unwrap();
        }),
        ("other", "no file", &|fx| std::fs::remove_file(fx.path("s")).unwrap()),
        ("other", "no path", &|fx| sql(fx, "UPDATE session SET transcript_path = NULL WHERE session_id = 's'")),
        ("other", "legacy", &|fx| sql(fx, "UPDATE session SET legacy = 1 WHERE session_id = 's'")),
        ("other", "marker unreadable", &|fx| marker(fx, "s", true)),
    ];
    for (code, how, setup) in cases {
        assert_eq!(code_of(setup), [format!("recent_withheld:{code}")], "{how}");
    }
    // held or switched off is not withheld in this sense
    assert!(code_of(&|fx| sql(fx, "UPDATE session SET hold_reason = 'policy' WHERE session_id = 's'")).is_empty());
    assert!(code_of(&|fx| exclude(&fx.d.conn, "s")).is_empty());
}

#[test]
fn a_start_takes_the_first_code_a_counted_source_has_else_a_bound_else_elsewhere() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    for (sid, ago) in [("unread", MIN), ("grown", 2 * MIN), ("gone", 3 * MIN)] {
        fx.session(Host::Claude, sid, "w", NOW - ago, sid != "unread");
        fx.turn(Host::Claude, sid, "w", ago);
    }
    append_to(&fx, "grown");
    std::fs::remove_file(fx.path("gone")).unwrap();
    fx.start(&me);
    assert_eq!(fx.withheld("me"), ["recent_withheld:growing"]);
    // a withheld source whose turns belong to another worktree counts for nothing
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "away", "x", NOW - MIN, false);
    fx.turn(Host::Claude, "away", "x", MIN);
    fx.start(&me);
    assert_eq!(fx.withheld("me"), ["recent_withheld:elsewhere"]);
    // beside a bound of another source, the bound
    fx.session(Host::Claude, "many", "w", NOW - 2 * MIN, true);
    for i in 0..21 {
        fx.turn(Host::Claude, "many", "w", (i + 2) * MIN);
    }
    let again = fx.session(Host::Claude, "again", "w", NOW, true);
    fx.start(&again);
    assert_eq!(fx.withheld("again"), ["recent_withheld:bound"]);
}

// ---- the scheduler's source judgment, end to end (summarizer-runs.md, Source judgment) ----

mod sched {
    use super::*;
    use membaton::core::Core;
    use membaton::hook::{HookRequest, HookResponse};
    use membaton::summarizer::backend::fake::Fake as Stub;
    use membaton::summarizer::backend::{Backend, Reply, Request};
    use membaton::{exclusion, git, settings, summarizer};
    use serde_json::{Value, json};
    use std::io::Write;
    use std::sync::Arc;

    const DTOKEN: &str = "5f1c0e9a7b3d2c4e6f8a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";

    /// The in-process fake still scripts its answers in the retired checkpoint shape (changed, why, verified, open, next); the summarizer reads
    /// the edit of the handoff document (skip, goal, goal_done, add{changed, agreed, tried, open, next}, remove, conflicts). This puts such an answer into the new
    /// shape (why becomes one agreed item, verified the tried items). Copied from session_off.rs: the test modules share no helper of their own.
    fn reshape(text: &str) -> String {
        let Ok(Value::Object(mut o)) = serde_json::from_str::<Value>(text) else { return text.to_string() };
        if o.contains_key("add") || !o.contains_key("changed") {
            return text.to_string();
        }
        let why = o.remove("why").and_then(|w| w.as_str().map(str::to_string)).filter(|w| !w.is_empty());
        let take = |o: &mut serde_json::Map<String, Value>, k: &str| o.remove(k).unwrap_or(json!([]));
        let add = json!({"changed": take(&mut o, "changed"), "agreed": why.map_or_else(Vec::new, |w| vec![w]), "tried": take(&mut o, "verified"), "open": take(&mut o, "open"), "next": take(&mut o, "next")});
        o.remove("decisions");
        o.insert("add".into(), add);
        o.insert("goal_done".into(), json!(false));
        o.insert("remove".into(), json!([]));
        Value::Object(o).to_string()
    }

    /// The fake backend as the summarizer's backend, answering in the shape of the document edit.
    struct Doc(Arc<Stub>);

    impl Backend for Doc {
        fn call(&self, req: &Request) -> Reply {
            let mut r = self.0.call(req);
            if let Ok(a) = &mut r.result {
                a.text = crate::common::current_shape(&reshape(&a.text), req.input);
            }
            r
        }
    }

    pub fn append(p: &std::path::Path, records: &[Value]) {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
        for r in records {
            writeln!(f, "{r}").unwrap();
        }
    }

    pub fn cu(text: &str) -> Value {
        json!({"type": "user", "message": {"role": "user", "content": text}})
    }

    pub fn ca(text: &str) -> Value {
        json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
    }

    pub struct Lab {
        pub fake: Arc<Stub>,
        pub bridge: Bridge,
        pub core: Arc<Core>,
        pub repo: PathBuf,
        pub t: i64,
        pub dir: TempDir,
    }

    fn opened(dir: &std::path::Path) -> Arc<Core> {
        let home = dir.join("home");
        let s = settings::load(&home, &|_| None).settings;
        let reg = git::registry_install_path().expect("Git for Windows is registered");
        let git = loaded_git(git::choose_git(Some(&reg), None).expect("git.exe"));
        Core::open(&home, DTOKEN.into(), s, git, dir.join("userhome")).unwrap().shared()
    }

    fn open(dir: &std::path::Path, fake: &Arc<Stub>) -> Arc<Core> {
        let core = opened(dir);
        // a start waits for its catch-up to end, so that no test depends on the machine's speed; the tests of the bound set their own wait
        core.summarizer.set_catch_up_wait(std::time::Duration::from_secs(60));
        // the in-process fake: nothing a test does reaches a real provider
        for b in settings::BACKENDS {
            core.summarizer.set_test_backend(b, Arc::new(Doc(fake.clone())));
        }
        core
    }

    impl Lab {
        pub fn new(backends: bool) -> Lab {
            let dir = TempDir::new("recentLab");
            let repo = dir.path().join("repo");
            new_repo(&repo);
            std::fs::create_dir_all(dir.path().join("home")).unwrap();
            let list: Vec<&str> = if backends { vec!["anthropic"] } else { vec![] };
            std::fs::write(dir.path().join("home").join("settings.json"), json!({"summarizer": {"backends": list}}).to_string()).unwrap();
            let fake = Stub::new([]);
            let core = open(dir.path(), &fake);
            Lab { fake, bridge: Bridge::default(), core, repo, t: policy::wall_ms(), dir }
        }

        pub fn restart(&mut self) {
            self.core = open(self.dir.path(), &self.fake);
        }

        pub fn tp(&self, name: &str) -> PathBuf {
            self.dir.path().join(format!("{name}.jsonl"))
        }

        fn req(&self, host: Host, ev: &str, sid: &str, tp: Option<&std::path::Path>) -> HookRequest {
            HookRequest {
                host: host.as_str().into(),
                event: ev.into(),
                session_id: sid.into(),
                cwd: self.repo.to_string_lossy().into_owned(),
                claude_project_dir: (host == Host::Claude).then(|| self.repo.to_string_lossy().into_owned()),
                transcript_path: tp.map(|p| p.to_string_lossy().into_owned()),
                source: (ev == "session-start").then(|| "startup".into()),
                ..Default::default()
            }
        }

        pub fn hook(&self, host: Host, ev: &str, sid: &str, tp: Option<&std::path::Path>, w: i64) -> HookResponse {
            let mut r = self.req(host, ev, sid, tp);
            let stored = self.core.conn().query_row("SELECT summary_offset FROM session WHERE host=?1 AND session_id=?2", [host.as_str(), sid], |x| x.get::<_, Option<i64>>(0)).ok().flatten();
            let mid = exclusion::mid_kind(&self.core.conn(), host.as_str(), sid).unwrap().is_some();
            let len = tp.map_or(0, |p| std::fs::metadata(p).map_or(0, |m| m.len() as i64));
            let floor = if mid { stored.filter(|s| *s <= len).unwrap_or(len) } else { 0 };
            self.bridge.fill(host, &mut r, floor.max(0) as u64);
            let out = self.core.hook_at(host, &r, w);
            if ev == "stop" {
                summarizer::turn::attribute(&self.core).unwrap();
            }
            out
        }

        /// A Claude session's start and one closed turn: its prompt and answer are what the transcript holds.
        pub fn work(&self, sid: &str, tp: &std::path::Path, text: &str, w: i64) {
            if self.core.conn().query_row("SELECT count(*) FROM session WHERE session_id=?1", [sid], |r| r.get::<_, i64>(0)).unwrap() == 0 {
                self.hook(Host::Claude, "session-start", sid, Some(tp), w);
            }
            append(tp, &[cu(text)]);
            self.hook(Host::Claude, "prompt", sid, Some(tp), w + 1000);
            append(tp, &[ca(&format!("ANSWER {text}"))]);
            self.hook(Host::Claude, "stop", sid, Some(tp), w + 2000);
        }

        pub fn judge(&self, sid: &str) {
            summarizer::judge_session(&self.core, Host::Claude, sid).unwrap();
        }

        /// The start of a new Claude session: what it was told, and the withheld rows it wrote.
        pub fn start_of(&self, sid: &str, w: i64) -> (String, Vec<String>) {
            let out = self.hook(Host::Claude, "session-start", sid, None, w).output;
            let c = self.core.conn();
            let mut st = c.prepare("SELECT point FROM metrics WHERE session_id = ?1 AND point LIKE 'recent_withheld:%' ORDER BY rowid").unwrap();
            let rows = st.query_map([sid], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect();
            (out, rows)
        }

        pub fn sql(&self, q: &str) {
            self.core.conn().execute(q, []).unwrap();
        }
    }

    #[test]
    fn a_start_before_the_judgment_withholds_and_is_never_sent_later_and_one_after_it_shows() {
        let lab = Lab::new(true);
        let t = lab.t;
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-ONE of the first session", t);
        // B starts before A is judged: withheld, one row, and the next prompt never carries it
        let (out, rows) = lab.start_of("B", t + 10_000);
        assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:reading".to_string()]), "{out}");
        lab.judge("A");
        let later = lab.hook(Host::Claude, "prompt", "B", None, t + 20_000).output;
        assert!(!later.contains("WORK-ONE"), "a delta never carries it, and nothing was sent again: {later}");
        // C starts after the judgment: shown, no row
        let (out, rows) = lab.start_of("C", t + 30_000);
        assert_eq!(shown(&out), 1, "{out}");
        assert!(out.contains("User: WORK-ONE of the first session") && out.contains("Assistant: ANSWER WORK-ONE"), "{out}");
        assert!(rows.is_empty());
    }

    #[test]
    fn a_provider_that_is_unavailable_does_not_stop_the_judgment_and_a_pause_captures_and_judges_nothing() {
        let lab = Lab::new(true);
        let t = lab.t;
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-PROVIDER", t);
        // the scheduler's own look: no summary can run (every provider is unavailable), the judgment does
        summarizer::check(&lab.core, &|| t + 10_000);
        let (out, rows) = lab.start_of("B", t + 20_000);
        assert_eq!((shown(&out), rows.len()), (1, 0), "{out}");
        // an empty list is the owner's pause: nothing reads a transcript, so nothing is judged and the start says so
        let paused = Lab::new(false);
        let tp = paused.tp("a");
        paused.work("A", &tp, "WORK-PAUSED", t);
        summarizer::check(&paused.core, &|| t + 10_000);
        paused.judge("A");
        let turns: i64 = paused.core.conn().query_row("SELECT count(*) FROM turn WHERE session_id = 'A'", [], |r| r.get(0)).unwrap();
        let (out, rows) = paused.start_of("B", t + 20_000);
        // the pause captures no turn at all (the digest is a part of the summarizer), so there is nothing to judge and nothing to show or withhold
        assert_eq!((turns, shown(&out), rows.len()), (0, 0, 0), "{out}");
    }

    #[test]
    fn records_appended_after_the_stop_are_caught_up_by_the_next_start() {
        let lab = Lab::new(true);
        let t = lab.t;
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-APPENDED", t);
        lab.judge("A");
        assert_eq!(shown(&lab.start_of("B", t + 10_000).0), 1);
        // the host appends records after Stop (a late system record): the file is not the one judged, and the start catches the judgment up
        append(&tp, &[json!({"type": "system", "subtype": "late", "content": "LATE"})]);
        let (out, rows) = lab.start_of("C", t + 20_000);
        assert_eq!((shown(&out), rows.len()), (1, 0), "{out}");
    }

    #[test]
    fn a_daemon_restart_drops_the_evidence_and_the_source_is_withheld_until_it_is_judged_again() {
        let mut lab = Lab::new(true);
        let t = lab.t;
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-RESTART", t);
        lab.judge("A");
        assert_eq!(shown(&lab.start_of("B", t + 10_000).0), 1);
        lab.restart();
        let (out, rows) = lab.start_of("C", t + 20_000);
        assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:reading".to_string()]), "{out}");
        // no count either
        let n: i64 = lab.core.conn().query_row("SELECT count(*) FROM turn WHERE session_id = 'A'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "the turn is still unfolded: it is the evidence that is gone");
        lab.judge("A");
        assert_eq!(shown(&lab.start_of("D", t + 30_000).0), 1);
    }

    #[test]
    fn a_file_replaced_while_the_daemon_was_stopped_is_judged_from_its_boundary_and_an_excluding_record_before_the_old_cursor_still_excludes() {
        for how in ["equal", "longer", "prefix"] {
            let mut lab = Lab::new(true);
            let t = lab.t;
            let tp = lab.tp("a");
            lab.work("A", &tp, "WORK-REPLACED", t);
            lab.judge("A");
            assert_eq!(shown(&lab.start_of("B", t + 10_000).0), 1, "{how}");
            let old = std::fs::read(&tp).unwrap();
            // another session is switched off; the replaced file says A was derived from it
            exclusion::turn_off(&lab.core, "claude", "X-OFF").unwrap();
            let rec = json!({"type": "derived-from", "sessionId": "A", "v": 1, "sessions": [{"type": "claude_code_session", "id": "X-OFF", "via": "clear"}]}).to_string() + "\n";
            let mut new = Vec::new();
            match how {
                // the same length: the record replaces the first bytes by a same-sized line of the same shape
                "equal" => {
                    let first = old.iter().position(|b| *b == b'\n').unwrap() + 1;
                    new.extend_from_slice(&rec.as_bytes()[..rec.len().min(first)]);
                    new.resize(first, b' ');
                    new[first - 1] = b'\n';
                    new.extend_from_slice(&old[first..]);
                }
                "longer" => {
                    new.extend_from_slice(rec.as_bytes());
                    new.extend_from_slice(&old);
                }
                _ => {
                    // the prefix changed and the file is shorter than the old cursor
                    new.extend_from_slice(rec.as_bytes());
                    new.extend_from_slice(&old[old.len() / 2..]);
                }
            }
            drop(old);
            std::fs::write(&tp, &new).unwrap();
            lab.restart();
            // no text and no count before a new judgment
            let (out, rows) = lab.start_of("C", t + 20_000);
            assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:reading".to_string()]), "{how}: {out}");
            lab.judge("A");
            let (out, _) = lab.start_of("D", t + 30_000);
            // an exclusion in the new file stands; one that is not whole (the equal case may cut the line) leaves nothing shown either way
            if how != "equal" {
                assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "{how}: A is excluded by the record before the old cursor");
                assert_eq!(shown(&out), 0, "{how}: {out}");
            }
        }
    }

    #[test]
    fn a_valid_lineage_to_an_excluded_session_excludes_the_source_and_shows_nothing() {
        let lab = Lab::new(true);
        let t = lab.t;
        exclusion::turn_off(&lab.core, "claude", "X-OFF").unwrap();
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-BEFORE-LINEAGE", t);
        append(&tp, &[json!({"type": "derived-from", "sessionId": "A", "v": 1, "sessions": [{"type": "claude_code_session", "id": "X-OFF", "via": "clear"}]})]);
        lab.work("A", &tp, "WORK-LINEAGE", t + 5_000);
        // before the judgment: withheld; after: excluded, never shown, and no withheld row for a source that is simply out
        assert_eq!(shown(&lab.start_of("B", t + 10_000).0), 0);
        lab.judge("A");
        assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
        let (out, rows) = lab.start_of("C", t + 20_000);
        assert_eq!((shown(&out), rows.len()), (0, 0), "{out}");
    }

    #[test]
    fn a_lineage_record_of_another_shape_that_holds_an_excluded_id_shows_nothing_at_a_start() {
        let lab = Lab::new(true);
        let t = lab.t;
        exclusion::turn_off(&lab.core, "claude", "X-OFF").unwrap();
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-BEFORE-LINEAGE", t);
        append(&tp, &[json!({"type": "derived-from", "sessionId": "A", "v": 2, "sources": ["X-OFF"]})]);
        lab.work("A", &tp, "WORK-LINEAGE", t + 5_000);
        lab.judge("A");
        assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap());
        let (out, rows) = lab.start_of("B", t + 10_000);
        assert_eq!((shown(&out), rows.len()), (0, 0), "{out}");
    }

    #[test]
    fn a_copy_header_that_arrives_after_the_judgment_withholds_the_source_until_it_is_judged_again_and_then_excludes_it() {
        let lab = Lab::new(true);
        let t = lab.t;
        exclusion::turn_off(&lab.core, "codex", "PARENT-OFF").unwrap();
        let tp = lab.tp("c");
        std::fs::write(&tp, "").unwrap();
        lab.hook(Host::Codex, "session-start", "CX", Some(&tp), t);
        append(&tp, &[json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": "WORK-CODEX"}]}}})]);
        lab.hook(Host::Codex, "prompt", "CX", Some(&tp), t + 1000);
        lab.hook(Host::Codex, "stop", "CX", Some(&tp), t + 2000);
        summarizer::judge_session(&lab.core, Host::Codex, "CX").unwrap();
        assert_eq!(shown(&lab.start_of("B", t + 10_000).0), 1, "judged before the header exists");
        // the first header, naming an excluded session, is written late: the file is no longer the one judged
        let body = std::fs::read_to_string(&tp).unwrap();
        std::fs::write(&tp, json!({"type": "session_meta", "payload": {"id": "CX", "originator": "codex-tui", "forked_from_id": "PARENT-OFF"}}).to_string() + "\n" + &body).unwrap();
        // the file grew, so the start's catch-up reads its header first: a copy of a switched-off session is simply out, with no row
        let (out, rows) = lab.start_of("C", t + 20_000);
        assert_eq!((shown(&out), rows.len()), (0, 0), "{out}");
        summarizer::judge_session(&lab.core, Host::Codex, "CX").unwrap();
        let (out, _) = lab.start_of("D", t + 30_000);
        assert_eq!(shown(&out), 0, "{out}");

        // the header arrives in a new file, with another id: nothing goes on from the old one, and the check reads the header
        let tp = lab.tp("c2");
        std::fs::write(&tp, "").unwrap();
        lab.hook(Host::Codex, "session-start", "CX2", Some(&tp), t + 40_000);
        append(&tp, &[json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": "WORK-CODEX-2"}]}}})]);
        lab.hook(Host::Codex, "prompt", "CX2", Some(&tp), t + 41_000);
        lab.hook(Host::Codex, "stop", "CX2", Some(&tp), t + 42_000);
        summarizer::judge_session(&lab.core, Host::Codex, "CX2").unwrap();
        assert_eq!(shown(&lab.start_of("E", t + 43_000).0), 1);
        let (new, body) = (lab.tp("c2new"), std::fs::read_to_string(&tp).unwrap());
        std::fs::write(&new, json!({"type": "session_meta", "payload": {"id": "CX2", "originator": "codex-tui", "forked_from_id": "PARENT-OFF"}}).to_string() + "\n" + &body).unwrap();
        std::fs::rename(&new, &tp).unwrap();
        let (out, rows) = lab.start_of("F", t + 50_000);
        assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:reading".to_string()]), "{out}");
        summarizer::judge_session(&lab.core, Host::Codex, "CX2").unwrap();
        assert!(exclusion::is_marked(&lab.core.conn(), "codex", "CX2").unwrap());
        let (out, rows) = lab.start_of("G", t + 60_000);
        assert_eq!((shown(&out), rows.len()), (0, 0), "{out}");
    }

    #[test]
    fn a_hold_or_an_exclusion_that_arrives_after_the_judgment_is_met_at_the_render() {
        let lab = Lab::new(true);
        let t = lab.t;
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-LATE-EXCLUDE", t);
        lab.judge("A");
        assert_eq!(shown(&lab.start_of("B", t + 10_000).0), 1);
        exclusion::turn_off(&lab.core, "claude", "A").unwrap();
        let (out, rows) = lab.start_of("C", t + 20_000);
        assert_eq!((shown(&out), rows.len()), (0, 0), "{out}");
    }

    /// The judgment of a file whose bytes before the old end were rewritten with the length kept (or with something appended too), while the
    /// daemon ran and remembered the judgment of the old file: the allowed start boundary is read again before any text or count is shown.
    #[test]
    fn a_prefix_changed_while_the_daemon_ran_is_judged_again_from_the_boundary_whatever_the_length() {
        for how in ["same length", "prefix change and an append"] {
            let lab = Lab::new(true);
            let t = lab.t;
            exclusion::turn_off(&lab.core, "claude", "X-OFF").unwrap();
            let tp = lab.tp("a");
            lab.work("A", &tp, &format!("{} WORK-PREFIX", "W".repeat(300)), t);
            lab.judge("A");
            assert_eq!(shown(&lab.start_of("B", t + 10_000).0), 1, "{how}: judged and shown");
            // the first line becomes a whole lineage record naming the excluded session, padded to the old line's length
            let old = std::fs::read(&tp).unwrap();
            let first = old.iter().position(|b| *b == b'\n').unwrap() + 1;
            let rec = json!({"type": "derived-from", "sessionId": "A", "v": 1, "sessions": [{"type": "claude_code_session", "id": "X-OFF", "via": "clear"}]}).to_string();
            assert!(rec.len() < first, "the first line is long enough to hold the record");
            let mut new = rec.into_bytes();
            new.resize(first - 1, b' ');
            new.push(b'\n');
            new.extend_from_slice(&old[first..]);
            assert_eq!(new.len(), old.len(), "the length is kept");
            std::thread::sleep(std::time::Duration::from_millis(50));
            std::fs::write(&tp, &new).unwrap();
            if how != "same length" {
                append(&tp, &[json!({"type": "system", "subtype": "late", "content": "LATE"})]);
            }
            // no restart: the daemon's memory still holds the judgment of the old file, which no longer proves anything
            let code = if how == "same length" { "reading" } else { "growing" };
            let (out, rows) = lab.start_of("C", t + 20_000);
            assert_eq!((shown(&out), rows), (0, vec![format!("recent_withheld:{code}")]), "{how}: {out}");
            // the next judgment starts at the boundary, finds the record and excludes the source; it does not go on from the old end
            lab.judge("A");
            assert!(exclusion::is_marked(&lab.core.conn(), "claude", "A").unwrap(), "{how}: A is excluded by the record the old judgment never covered");
            let (out, rows) = lab.start_of("D", t + 30_000);
            assert_eq!((shown(&out), rows.len()), (0, 0), "{how}: {out}");
        }
    }

    #[test]
    fn a_file_that_only_grew_is_judged_from_where_the_last_judgment_ended() {
        let lab = Lab::new(true);
        let t = lab.t;
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-GROWN", t);
        lab.judge("A");
        let first = lab.core.summarizer.judged.judgment("claude", "A").expect("judged");
        assert_eq!(first.from, 0);
        lab.work("A", &tp, "WORK-GROWN-AGAIN", t + 5_000);
        // the start catches the judgment up over the appended records
        let (out, rows) = lab.start_of("B", t + 10_000);
        assert_eq!((shown(&out), rows.len()), (2, 0), "{out}");
        let again = lab.core.summarizer.judged.judgment("claude", "A").expect("judged again");
        assert_eq!(again.from, 0, "the range still starts at the boundary");
        assert!(again.end > first.end);
    }

    /// Sources that hold unfolded closed turns (or, with `open`, an open turn row of a session that has gone quiet), in several projects, with
    /// files of their own: the shape a restart or a long idle leaves behind.
    fn seed(lab: &Lab, n: usize, open: bool, file: &dyn Fn(usize) -> Vec<u8>) -> Vec<String> {
        let (t, c) = (lab.t, lab.core.conn());
        let mut ids = vec![];
        for i in 0..n {
            let sid = format!("S{i:03}");
            let p = lab.tp(&sid);
            std::fs::write(&p, file(i)).unwrap();
            c.execute(
                "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path, summary_offset, start_served, turn_open)
                 VALUES ('claude', ?1, 'w', ?2, 'x', 0, ?3, 0, 0, ?4, 0, 1, ?5)",
                rusqlite::params![sid, format!("pj{}", i % 4), t - i as i64, p.to_string_lossy(), open],
            )
            .unwrap();
            if open {
                c.execute(
                    "INSERT INTO turn(host, session_id, turn, captured_ms, worktree_id, anchor, anchor_path, version) VALUES ('claude', ?1, ?2, ?3, 'w', 0, ?4, 0)",
                    rusqlite::params![sid, i as i64 + 1, t, p.to_string_lossy()],
                )
                .unwrap();
            } else {
                c.execute(
                    "INSERT INTO turn(host, session_id, turn, rid, prompt, prompt_spans, answer, answer_spans, quiet, captured_ms, closed_ms, version,
                       worktree_id, close_gen, close_end, stop_worktree, malformed)
                     VALUES ('claude', ?1, ?2, NULL, 'p', '[[0,1]]', 'a', '[[0,1]]', 0, ?3, ?3, 1, 'w', 1, 5, 'w', 0)",
                    rusqlite::params![sid, i as i64 + 1, t],
                )
                .unwrap();
            }
            ids.push(sid);
        }
        ids
    }

    /// The provider is out of reach for a long while (a usage limit wait): no check makes a call, so no check looks at a source for one.
    fn unavailable(lab: &Lab) {
        lab.core.conn().execute("INSERT INTO meta(k, v) VALUES ('summary_limit_until_anthropic', ?1)", [(lab.t + 1000 * H).to_string()]).unwrap();
    }

    const MIB: u64 = 1024 * 1024;
    /// What one check may read of transcripts for the background judgment: four windows of eight MiB.
    const BUDGET: u64 = 32 * MIB;

    fn small(_: usize) -> Vec<u8> {
        (cu("hello").to_string() + "\n").into_bytes()
    }

    /// Complete lines of 60 KB each, `mib` MiB in all (a little over).
    fn lines(mib: u64) -> Vec<u8> {
        let line = cu(&"x".repeat(60_000)).to_string() + "\n";
        line.repeat((mib * MIB).div_ceil(line.len() as u64) as usize).into_bytes()
    }

    fn len_of(lab: &Lab, sid: &str) -> u64 {
        std::fs::metadata(lab.tp(sid)).unwrap().len()
    }

    /// The bytes the judgment reads of transcripts, counted at the one function it reads through.
    fn bytes_read(lab: &Lab) -> Arc<std::sync::atomic::AtomicU64> {
        let n = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let c = n.clone();
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            if let Some(k) = what.strip_prefix("read ") {
                c.fetch_add(k.parse::<u64>().unwrap(), std::sync::atomic::Ordering::SeqCst);
            }
        }));
        n
    }

    fn judged(lab: &Lab, sid: &str) -> bool {
        lab.core.summarizer.judged.judgment("claude", sid).is_some()
    }

    /// One check at `at`; the bytes it read.
    fn check_reading(lab: &Lab, reads: &Arc<std::sync::atomic::AtomicU64>, at: i64) -> u64 {
        reads.store(0, std::sync::atomic::Ordering::SeqCst);
        summarizer::check(&lab.core, &|| at);
        reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn a_hundred_and_one_sources_across_projects_are_all_judged_over_successive_checks_after_a_restart_with_no_call() {
        let mut lab = Lab::new(true);
        // 101 sources of about 2 MiB each: more than one check's bytes in all, so the judgment takes turns
        let ids = seed(&lab, 101, false, &|_| lines(2));
        unavailable(&lab);
        lab.restart();
        let (t, reads) = (lab.t, bytes_read(&lab));
        let (mut checks, mut total) = (0, 0);
        while !ids.iter().all(|s| judged(&lab, s)) {
            assert!(checks < 40, "{} of 101 judged after {checks} checks", ids.iter().filter(|s| judged(&lab, s)).count());
            checks += 1;
            let n = check_reading(&lab, &reads, t + checks * 30_000);
            assert!(n <= BUDGET, "check {checks} read {n} bytes: one check reads no more than four windows' worth");
            total += n;
        }
        // every source of every project was reached and read once (the search of its end included; a cut window repeats at most one line of 60 KB)
        let expected: u64 = ids.iter().map(|s| len_of(&lab, s) + len_of(&lab, s).min(64 * 1024)).sum();
        assert!(total >= expected && total <= expected + checks as u64 * 61_000, "read {total} bytes for {expected} of source in {checks} checks");
        assert!(checks > 1, "the budget made it take several checks");
        for p in 0..4 {
            assert!(ids.iter().enumerate().filter(|(i, _)| i % 4 == p).all(|(_, s)| judged(&lab, s)), "project pj{p}");
        }
        assert_eq!(check_reading(&lab, &reads, t + 1_000_000), 0, "a source whose evidence holds and whose file is unchanged is passed over");
        assert!(lab.fake.inputs().is_empty(), "no provider was called");
    }

    #[test]
    fn a_changed_file_is_judged_again_at_the_next_check_and_only_that_one_is_read() {
        let lab = Lab::new(true);
        let ids = seed(&lab, 3, false, &|_| lines(1));
        unavailable(&lab);
        let (t, reads) = (lab.t, bytes_read(&lab));
        assert!(check_reading(&lab, &reads, t + 30_000) <= BUDGET);
        assert!(ids.iter().all(|s| judged(&lab, s)), "three sources of 1 MiB fit one check");
        let before = len_of(&lab, &ids[1]);
        append(&lab.tp(&ids[1]), &[cu("more")]);
        let n = check_reading(&lab, &reads, t + 60_000);
        let after = len_of(&lab, &ids[1]);
        assert!(n >= after - before && n <= after - before + 2 * 64 * 1024, "only the changed source is read, from where it was judged: {n} bytes of {after} ({before} before)");
        assert_eq!(lab.core.summarizer.judged.judgment("claude", &ids[1]).unwrap().end, after);
    }

    #[test]
    fn one_over_long_line_is_left_out_within_the_budget_and_the_judgment_resumes_inside_it_at_the_next_check() {
        let lab = Lab::new(true);
        // a single complete line of 40 MiB: the window of 8 MiB has no LF, so the line is left out up to its LF, as a run does
        let line = cu(&"x".repeat(40 * MIB as usize)).to_string() + "\n";
        let ids = seed(&lab, 1, false, &|_| line.clone().into_bytes());
        unavailable(&lab);
        let (t, reads) = (lab.t, bytes_read(&lab));
        let first = check_reading(&lab, &reads, t + 30_000);
        assert_eq!(first, BUDGET, "the first check spends exactly its budget");
        assert!(!judged(&lab, &ids[0]), "the line is not yet left out whole: not judged");
        let (mut checks, mut total) = (1, first);
        while !judged(&lab, &ids[0]) {
            assert!(checks < 5);
            checks += 1;
            let n = check_reading(&lab, &reads, t + checks * 30_000);
            assert!(n <= BUDGET, "check {checks} read {n} bytes");
            total += n;
        }
        assert_eq!(checks, 2, "40 MiB and the search of the end take two checks of 32 MiB");
        // a kept scan holds no bytes: the next check reads the 64 KiB before where it stood once more
        assert_eq!(total, len_of(&lab, &ids[0]) + 2 * 64 * 1024, "the file is read once, the end of its line once, and the 64 KiB before the cut once");
        let j = lab.core.summarizer.judged.judgment("claude", &ids[0]).unwrap();
        assert_eq!((j.from, j.end), (0, len_of(&lab, &ids[0])));
    }

    #[test]
    fn a_long_unfinished_tail_is_searched_within_the_budget_never_taken_as_judged_and_resumes_at_the_next_check() {
        let lab = Lab::new(true);
        // three complete records and then 40 MiB without an LF (a line the host is still writing)
        let mut file = small(0).repeat(3);
        let complete = file.len() as u64;
        file.extend(std::iter::repeat_n(b'x', 40 * MIB as usize));
        let ids = seed(&lab, 1, false, &|_| file.clone());
        unavailable(&lab);
        let (t, reads) = (lab.t, bytes_read(&lab));
        let first = check_reading(&lab, &reads, t + 30_000);
        assert_eq!(first, BUDGET, "the search for the end of the last complete line spends exactly the budget of the check");
        assert!(!judged(&lab, &ids[0]), "the unfinished tail is not a judged line, and the end is not found yet");
        let second = check_reading(&lab, &reads, t + 60_000);
        assert!(second <= BUDGET);
        assert!(judged(&lab, &ids[0]), "the search went on where it stood and the three records were judged");
        let j = lab.core.summarizer.judged.judgment("claude", &ids[0]).unwrap();
        assert_eq!((j.from, j.end), (0, complete), "the range ends at the last complete line, before the unfinished tail");
        let tail = 40 * MIB;
        assert!(first + second >= tail && first + second <= tail + complete + 2 * 64 * 1024, "read {} bytes for a tail of {tail}", first + second);
    }

    #[test]
    fn stand_in_closes_and_the_check_judgment_after_them_share_one_budget_while_the_provider_is_unavailable() {
        let lab = Lab::new(true);
        // two quiet sessions with an open turn each and 20 MiB of transcript each: the check closes both as stand-ins and judges them
        let ids = seed(&lab, 2, true, &|_| lines(20));
        unavailable(&lab);
        let (t, reads) = (lab.t, bytes_read(&lab));
        let closed = |lab: &Lab| lab.core.conn().query_row("SELECT count(*) FROM turn WHERE closed_ms IS NOT NULL", [], |r| r.get::<_, i64>(0)).unwrap();
        let first = check_reading(&lab, &reads, t + 3 * H);
        assert_eq!(closed(&lab), 2, "both open turns were closed by stand-ins in this check");
        assert!(first <= BUDGET, "the stand-in judgments and the judgment after them read {first} bytes in one check");
        assert!(first > 20 * MIB, "and the judgment did run in it ({first} bytes)");
        let mut checks = 1;
        while !ids.iter().all(|s| judged(&lab, s)) {
            assert!(checks < 5);
            checks += 1;
            let n = check_reading(&lab, &reads, t + 3 * H + checks * 30_000);
            assert!(n <= BUDGET, "check {checks} read {n} bytes");
        }
        assert!(lab.fake.inputs().is_empty(), "no provider was called");
    }

    /// The tables a summary run writes (the document included) and what it was given, as plain strings (no time of its own is read).
    fn run_effects(lab: &Lab) -> (Vec<String>, Vec<String>) {
        fn dump(c: &rusqlite::Connection, sql: &str) -> Vec<String> {
            use rusqlite::types::ValueRef;
            let mut st = c.prepare(sql).unwrap();
            let n = st.column_count();
            let cell = |v: ValueRef| match v {
                ValueRef::Null => "NULL".to_string(),
                ValueRef::Integer(i) => i.to_string(),
                ValueRef::Real(f) => f.to_string(),
                ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned(),
            };
            st.query_map([], |r| Ok((0..n).map(|i| cell(r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|"))).unwrap().map(Result::unwrap).collect()
        }
        let c = lab.core.conn();
        let mut rows = vec![];
        for sql in [
            "SELECT kind, title, body, host, session_id, state FROM memory ORDER BY id",
            "SELECT host, session_id, backend, outcome FROM summary_log ORDER BY rowid",
            "SELECT summary_offset, summary_item, pending_ms, retry_ms, handoff FROM session WHERE session_id = 'A'",
            // the document the run edited: goal, its writer, and every item with its section and writer (ids and revisions are drawn from one counter
            // that the render's own ledger rows also use, so they are left out of the comparison)
            "SELECT goal, goal_host, goal_session, host FROM handoff ORDER BY worktree_id",
            "SELECT section, text, host, session_id FROM handoff_item ORDER BY section, text",
            "SELECT actor, host, session_id, removed, goal_changed, cleared FROM handoff_rev ORDER BY revision",
        ] {
            rows.extend(dump(&c, sql));
        }
        (lab.fake.inputs(), rows)
    }

    #[test]
    fn the_source_judgment_and_the_recent_turns_render_change_nothing_the_summarizer_is_given_or_writes_and_the_document_it_edits_stays() {
        let t = policy::wall_ms();
        let go = |judge_and_render: bool| {
            let mut lab = Lab::new(true);
            lab.t = t;
            let tp = lab.tp("a");
            lab.work("A", &tp, "WORK-INPUT first", t);
            lab.work("A", &tp, "WORK-INPUT second", t + 10_000);
            // a document of another session in A's worktree, with a goal and an item of its own: the run edits it, and its text is part of the input
            let (project, wt): (String, String) = lab.core.conn().query_row("SELECT project_id, worktree_id FROM session WHERE session_id = 'A'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            let who = handoff::Who { actor: handoff::Actor::Agent, host: "claude", session: Some("W") };
            let e = handoff::Edit { goal: Some("HANDOFF-GOAL-OF-W"), add: vec![(handoff::Section::Agreed, "HANDOFF-ORDER-OF-W")], remove: vec![], event_id: None };
            let ctx = handoff::Ctx { token: None, language: None, retention_ms: 30 * D };
            handoff::edit(&mut lab.core.conn(), &project, &wt, &who, &e, &ctx, t).unwrap();
            if judge_and_render {
                lab.judge("A");
                let (out, rows) = lab.start_of("B", t + 20_000);
                assert_eq!((shown(&out), rows.len()), (2, 0), "the render ran on the very turns the summarizer is given: {out}");
                assert!(out.contains("HANDOFF-ORDER-OF-W") && out.contains("2 turns of other sessions not yet in it"), "and carried the document with its count: {out}");
                lab.judge("A");
            }
            summarizer::check(&lab.core, &|| t + 60 * MIN);
            run_effects(&lab)
        };
        let (plain_in, plain_rows) = go(false);
        let (seen_in, seen_rows) = go(true);
        // the baseline: the summarizer was given the turns and the document, and edited it (its goal and items beside the other session's)
        assert!(!plain_in.is_empty() && plain_in.iter().all(|i| i.contains("WORK-INPUT")), "the summarizer was called with the turns: {plain_in:?}");
        assert!(plain_in.iter().all(|i| i.contains("HANDOFF-GOAL-OF-W") || i.contains("HANDOFF-ORDER-OF-W")), "and with the document the other session wrote: {plain_in:?}");
        assert!(plain_rows.iter().any(|r| r.starts_with("agreed|HANDOFF-ORDER-OF-W|claude|W")), "the other session's item stays in the document: {plain_rows:?}");
        assert!(plain_rows.iter().any(|r| r.starts_with("summarizer|claude|A|")), "and the run edited it as the summarizer for A: {plain_rows:?}");
        // with the judgment and the render: the same input and the same edit, with no row of the render in either
        assert_eq!(seen_in, plain_in, "the backend's input is the same with and without the judgment and the render");
        assert_eq!(seen_rows, plain_rows, "so are the document it edited, its edit log, the log, the position and the acknowledgement");
    }

    #[test]
    fn a_read_that_fails_partway_has_been_paid_for_and_the_next_sources_of_the_check_stay_within_the_budget() {
        let lab = Lab::new(true);
        // four sources of 20 MiB: the first one is cut to 5 MiB while its first window is being read, so that read gets part of what it asked for
        let ids = seed(&lab, 4, false, &|_| lines(20));
        unavailable(&lab);
        let (t, victim) = (lab.t, lab.tp(&ids[0]));
        let total = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (c, once) = (total.clone(), std::sync::atomic::AtomicBool::new(false));
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            let Some(n) = what.strip_prefix("read ").map(|k| k.parse::<u64>().unwrap()) else { return };
            c.fetch_add(n, std::sync::atomic::Ordering::SeqCst);
            if n == 8 * MIB && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                std::fs::OpenOptions::new().write(true).open(&victim).unwrap().set_len(5 * MIB).unwrap();
            }
        }));
        summarizer::check(&lab.core, &|| t + 30_000);
        let n = total.load(std::sync::atomic::Ordering::SeqCst);
        assert!(n <= BUDGET, "the check asked for {n} bytes in all, the failed read included");
        assert!(!judged(&lab, &ids[0]), "the source whose read failed is not judged");
        let cursor: Option<i64> = lab.core.conn().query_row("SELECT summary_offset FROM session WHERE session_id = ?1", [&ids[0]], |r| r.get(0)).unwrap();
        assert_eq!(cursor, Some(0), "and nothing of it was committed");
        assert!(ids[1..].iter().any(|s| judged(&lab, s)), "the sources after it were still judged in the same check");
        // the source is whole again (its new file is 5 MiB) and the next checks judge it
        let reads = bytes_read(&lab);
        for k in 2..6 {
            assert!(check_reading(&lab, &reads, t + k * 30_000) <= BUDGET);
        }
        assert!(ids.iter().all(|s| judged(&lab, s)));
    }

    #[test]
    fn a_source_after_a_large_one_that_changes_every_check_is_judged_within_a_bounded_number_of_checks() {
        let lab = Lab::new(true);
        // A (first in the rotation) is 31 MiB and is rewritten with its length kept before every check, so each check judges it afresh from its
        // boundary; B is stable and its first line is 2 MiB, longer than what A leaves of the budget
        let a_bytes = lines(31);
        let b_bytes = [cu(&"y".repeat(2 * MIB as usize)).to_string().into_bytes(), b"\n".to_vec(), small(0)].concat();
        let ids = seed(&lab, 2, false, &|i| if i == 0 { a_bytes.clone() } else { b_bytes.clone() });
        unavailable(&lab);
        let (t, reads) = (lab.t, bytes_read(&lab));
        let mut checks = 0;
        while !judged(&lab, &ids[1]) {
            assert!(checks < 4, "B is still not judged after {checks} checks");
            checks += 1;
            std::thread::sleep(std::time::Duration::from_millis(30));
            std::fs::write(lab.tp(&ids[0]), &a_bytes).unwrap();
            let n = check_reading(&lab, &reads, t + checks * 30_000);
            assert!(n <= BUDGET, "check {checks} read {n} bytes");
        }
        assert!(checks <= 2, "the stable source is judged by the second check at the latest: {checks}");
        let j = lab.core.summarizer.judged.judgment("claude", &ids[1]).unwrap();
        assert_eq!((j.from, j.end), (0, len_of(&lab, &ids[1])), "its first line was judged whole");
    }

    #[test]
    fn the_judgment_never_moves_the_cursor_back_and_pending_work_is_unchanged() {
        let lab = Lab::new(true);
        let t = lab.t;
        let tp = lab.tp("a");
        lab.work("A", &tp, "WORK-CURSOR", t);
        let cur = |lab: &Lab| -> Option<i64> { lab.core.conn().query_row("SELECT summary_offset FROM session WHERE session_id = 'A'", [], |r| r.get(0)).unwrap() };
        let before = (cur(&lab), lab.core.conn().query_row("SELECT pending_ms FROM session WHERE session_id = 'A'", [], |r| r.get::<_, Option<i64>>(0)).unwrap());
        lab.judge("A");
        let after = (cur(&lab), lab.core.conn().query_row("SELECT pending_ms FROM session WHERE session_id = 'A'", [], |r| r.get::<_, Option<i64>>(0)).unwrap());
        assert!(after.0 >= before.0, "forward only: {before:?} -> {after:?}");
        assert_eq!(after.1, before.1, "pending work is untouched");
        // the cursor sits where it was once the judgment ran again, and a cursor ahead of the file is left alone
        lab.sql("UPDATE session SET summary_offset = 1000000 WHERE session_id = 'A'");
        lab.judge("A");
        assert_eq!(cur(&lab), Some(1_000_000));
        assert_eq!(lab.core.conn().query_row("SELECT count(*) FROM turn WHERE session_id = 'A'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    /// A document of the lab's worktree written by claude session "W" (no session row), so every session of the lab is a reader of another's edit.
    fn write_document(lab: &Lab, w: i64) {
        let (project, wt): (String, String) = lab.core.conn().query_row("SELECT project_id, worktree_id FROM session LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let who = handoff::Who { actor: handoff::Actor::Agent, host: "claude", session: Some("W") };
        let e = handoff::Edit { goal: Some("the goal"), add: vec![(handoff::Section::Open, "o"), (handoff::Section::Next, "n")], remove: vec![], event_id: None };
        let ctx = handoff::Ctx { token: None, language: None, retention_ms: 30 * D };
        handoff::edit(&mut lab.core.conn(), &project, &wt, &who, &e, &ctx, w).unwrap();
    }

    /// A codex session's start and one closed turn, as its hooks would run them.
    fn work_codex(lab: &Lab, sid: &str, text: &str, w: i64) {
        let tp = lab.tp(sid);
        std::fs::write(&tp, "").unwrap();
        lab.hook(Host::Codex, "session-start", sid, Some(&tp), w);
        append(&tp, &[json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}})]);
        lab.hook(Host::Codex, "prompt", sid, Some(&tp), w + 1000);
        lab.hook(Host::Codex, "stop", sid, Some(&tp), w + 2000);
        summarizer::judge_session(&lab.core, Host::Codex, sid).unwrap();
    }

    /// The count at the end of the head line of what a new session of `host` was told at its start, and how many recent turns it was shown.
    fn told(lab: &Lab, host: Host, sid: &str, w: i64) -> (Option<String>, usize) {
        let out = lab.hook(host, "session-start", sid, None, w).output;
        assert!(out.contains("[Handoff document · "), "{host:?}: the start carries the document: {out}");
        (marks(&out), shown(&out))
    }

    /// Writes `summarizer.backends` to the lab's settings file and lets the running daemon read it (the file's time must change).
    fn set_backends(lab: &Lab, list: &[&str]) {
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(lab.dir.path().join("home").join("settings.json"), json!({"summarizer": {"backends": list}}).to_string()).unwrap();
        lab.core.summarizer.reload();
    }

    #[test]
    fn the_count_follows_each_host_as_source_and_as_receiver_through_the_hooks_and_never_counts_the_receivers_own_turn() {
        let lab = Lab::new(true);
        let t = lab.t;
        lab.work("A", &lab.tp("a"), "WORK-FROM-CLAUDE", t);
        work_codex(&lab, "CX", "WORK-FROM-CODEX", t + 10_000);
        lab.judge("A");
        write_document(&lab, t + 20_000);
        // a claude and a codex receiver each count the claude source and the codex source (each host as source, each as receiver)
        for (i, host) in [Host::Claude, Host::Codex].into_iter().enumerate() {
            let (mark, turns) = told(&lab, host, &format!("RECV{i}"), t + 30_000 + i as i64 * 1000);
            assert_eq!((mark.as_deref(), turns), (Some("2"), 2), "{host:?} receiver");
        }
        // the claude source as a receiver itself: its prompt carries the other session's document, and counts the codex turn only. A prompt of a source
        // would start a run that consumes the worktree's turns, so the owner's pause keeps the turns for the count (a pause keeps a held judgment).
        set_backends(&lab, &[]);
        let tp = lab.tp("a");
        // the transcripts stay as judged: a longer file would make the source's judgment stale and withhold it from the count
        let out = lab.hook(Host::Claude, "prompt", "A", Some(&tp), t + 40_000).output;
        assert!(out.contains("Handoff document changed by another session:"), "{out}");
        assert_eq!(marks(&out).as_deref(), Some("1"), "A's own closed turn is not counted: {out}");
        // and the codex source as a receiver: a prompt carries the document and counts the claude turn only
        let ctp = lab.tp("CX");
        let out = lab.hook(Host::Codex, "prompt", "CX", Some(&ctp), t + 50_000).output;
        assert_eq!(marks(&out).as_deref(), Some("1"), "CX's own closed turn is not counted: {out}");
    }

    #[test]
    fn the_count_holds_through_a_backend_pause_is_gone_after_a_restart_of_the_paused_daemon_and_returns_once_the_list_is_restored_and_judged() {
        let mut lab = Lab::new(true);
        let t = lab.t;
        lab.work("A", &lab.tp("a"), "WORK-HELD", t);
        lab.judge("A");
        write_document(&lab, t + 10_000);
        assert_eq!(told(&lab, Host::Claude, "B1", t + 20_000), (Some("1".into()), 1));
        // the owner's pause: the turn already held stays with its judgment, and so does the count; a turn written during the pause is not captured
        set_backends(&lab, &[]);
        assert_eq!(told(&lab, Host::Claude, "B2", t + 30_000), (Some("1".into()), 1), "counted during the pause");
        lab.work("A2", &lab.tp("a2"), "WORK-DURING-PAUSE", t + 35_000);
        assert_eq!(told(&lab, Host::Claude, "B3", t + 40_000), (Some("1".into()), 1), "the pause captures no new turn, so none is counted");
        let held: i64 = lab.core.conn().query_row("SELECT count(*) FROM turn", [], |r| r.get(0)).unwrap();
        assert_eq!(held, 1, "and none was deleted");
        // a restart of the paused daemon drops the judgment, and nothing is judged while the list is empty: the source is withheld, no count
        lab.restart();
        lab.judge("A");
        let (mark, turns) = told(&lab, Host::Claude, "B4", t + 50_000);
        assert_eq!((mark, turns), (None, 0), "no judgment, no count");
        let rows: Vec<String> = lab.core.conn().prepare("SELECT point FROM metrics WHERE session_id = 'B4' AND point LIKE 'recent_withheld:%'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(rows, ["recent_withheld:other"]);
        // the list is restored and the source judged again: the held turn is counted
        set_backends(&lab, &["anthropic"]);
        lab.judge("A");
        assert_eq!(told(&lab, Host::Claude, "B5", t + 60_000), (Some("1".into()), 1), "counted again after the list is restored");
    }

    // ---- 0048: a transcript that only grew ----

    const KIB: usize = 1024;

    /// A record of about `kib` KiB.
    fn filler(kib: usize) -> Value {
        cu(&"f".repeat(kib * KIB))
    }

    fn lineage(of: &str, ids: &[String]) -> Value {
        let sessions: Vec<Value> = ids.iter().map(|i| json!({"type": "claude_code_session", "id": i, "via": "clear"})).collect();
        json!({"type": "derived-from", "sessionId": of, "v": 1, "sessions": sessions})
    }

    fn one(id: &str) -> Value {
        lineage("A", &[id.to_string()])
    }

    fn off(lab: &Lab, sid: &str) -> bool {
        exclusion::is_marked(&lab.core.conn(), "claude", sid).unwrap()
    }

    /// One seeded source of `file`, judged by a check, with no provider to call.
    fn seeded(file: &[u8]) -> (Lab, String, Arc<std::sync::atomic::AtomicU64>) {
        let lab = Lab::new(true);
        let ids = seed(&lab, 1, false, &|_| file.to_vec());
        unavailable(&lab);
        let reads = bytes_read(&lab);
        (lab, ids[0].clone(), reads)
    }

    fn judged_end(lab: &Lab, sid: &str) -> Option<u64> {
        lab.core.summarizer.judged.judgment("claude", sid).map(|j| j.end)
    }

    /// The bytes of the next check after `change` of a judged 1 MiB source.
    fn after(change: &dyn Fn(&Lab, &str)) -> (Lab, String, u64) {
        let (lab, sid, reads) = seeded(&lines(1));
        check_reading(&lab, &reads, lab.t + 30_000);
        assert!(judged(&lab, &sid));
        change(&lab, &sid);
        let n = check_reading(&lab, &reads, lab.t + 60_000);
        (lab, sid, n)
    }

    /// What a continued judgment reads at most: the 64 KiB before the judged end, the search of the new end and a small appended part.
    const SMALL: u64 = 256 * KIB as u64;

    #[test]
    fn a_small_append_is_judged_by_the_new_part_and_the_64_kib_before_the_judged_end() {
        let (lab, sid, reads) = seeded(&lines(20));
        check_reading(&lab, &reads, lab.t + 30_000);
        append(&lab.tp(&sid), &[filler(10)]);
        let n = check_reading(&lab, &reads, lab.t + 60_000);
        assert!(n <= SMALL, "{n} bytes for an append of 10 KiB");
        assert_eq!(judged_end(&lab, &sid), Some(len_of(&lab, &sid)));
    }

    #[test]
    fn a_growing_file_over_the_budget_of_a_check_is_judged_to_its_end() {
        let (lab, sid, reads) = seeded(&lines(40));
        for k in 1..=3 {
            assert!(check_reading(&lab, &reads, lab.t + k * 30_000) <= BUDGET);
            if judged(&lab, &sid) {
                break;
            }
            append(&lab.tp(&sid), &[cu("more")]);
        }
        assert_eq!(judged_end(&lab, &sid), Some(len_of(&lab, &sid)), "the progress was kept across growth");
    }

    #[test]
    fn two_growing_sessions_under_one_budget_are_both_judged() {
        let lab = Lab::new(true);
        let ids = seed(&lab, 2, false, &|_| lines(20));
        unavailable(&lab);
        let reads = bytes_read(&lab);
        for k in 1..=3 {
            ids.iter().for_each(|s| append(&lab.tp(s), &[cu("more")]));
            assert!(check_reading(&lab, &reads, lab.t + k * 30_000) <= BUDGET);
        }
        assert!(ids.iter().all(|s| judged(&lab, s)), "{:?}", ids.iter().map(|s| judged(&lab, s)).collect::<Vec<_>>());
    }

    /// Session A with a closed turn and a judgment.
    fn worked(text: &str, before: &[Value]) -> (Lab, PathBuf) {
        let lab = Lab::new(true);
        let tp = lab.tp("a");
        append(&tp, before);
        lab.work("A", &tp, text, lab.t);
        lab.judge("A");
        assert!(judged(&lab, "A"));
        (lab, tp)
    }

    #[test]
    fn a_start_after_an_append_shows_the_turns_and_a_late_start_too() {
        let (lab, tp) = worked("WORK-CAUGHT", &[filler(100)]);
        append(&tp, &[cu("appended")]);
        let (out, rows) = lab.start_of("B", lab.t + 10_000);
        assert_eq!((shown(&out), rows.len()), (1, 0), "{out}");
        assert_eq!(judged_end(&lab, "A"), Some(std::fs::metadata(&tp).unwrap().len()));
        // a late start: the session's first hook is a prompt
        append(&tp, &[cu("appended again")]);
        let out = lab.hook(Host::Claude, "prompt", "C", None, lab.t + 20_000).output;
        assert_eq!(shown(&out), 1, "{out}");
    }

    #[test]
    fn a_start_while_another_judgment_runs_withholds_as_growing_without_waiting() {
        let (lab, tp) = worked("WORK-BUSY", &[]);
        let other = lab.tp("c");
        lab.work("C", &other, "WORK-OTHER", lab.t + 3000);
        append(&tp, &[cu("appended")]);
        let (entered, wait) = std::sync::mpsc::channel::<()>();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let once = std::sync::atomic::AtomicBool::new(false);
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            if what == "judge-commit" && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                entered.send(()).unwrap();
                let _ = held.lock().unwrap().recv_timeout(std::time::Duration::from_secs(60));
            }
        }));
        let core = lab.core.clone();
        let running = std::thread::spawn(move || summarizer::judge_session(&core, Host::Claude, "C").unwrap());
        wait.recv().unwrap();
        let began = std::time::Instant::now();
        let (out, rows) = lab.start_of("B", lab.t + 10_000);
        assert!(began.elapsed() < std::time::Duration::from_secs(30), "the start waited for the judgment");
        assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:growing".to_string()]), "{out}");
        release.send(()).unwrap();
        running.join().unwrap();
    }

    // ---- 0048: the guards of a judgment that goes on ----

    /// Writes `bytes` over the file at `at`, keeping its length.
    fn patch(p: &std::path::Path, at: u64, bytes: &[u8]) {
        use std::io::{Seek, SeekFrom};
        let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(bytes).unwrap();
    }

    fn whole(lab: &Lab, sid: &str, n: u64) -> bool {
        n >= len_of(lab, sid)
    }

    #[test]
    fn a_rewrite_within_the_64_kib_before_the_judged_end_is_judged_whole() {
        let (lab, sid, n) = after(&|lab, sid| {
            let p = lab.tp(sid);
            patch(&p, len_of(lab, sid) - 1000, b"yyyy");
            append(&p, &[cu("more")]);
        });
        assert!(whole(&lab, &sid, n), "{n}");
    }

    #[test]
    fn a_file_of_the_same_length_is_judged_whole() {
        let (lab, sid, n) = after(&|lab, sid| {
            std::thread::sleep(std::time::Duration::from_millis(30));
            patch(&lab.tp(sid), 100, b"yyyy");
        });
        assert!(whole(&lab, &sid, n), "{n}");
    }

    /// Replaces the file by a copy of it with one record more, another file id and the same creation time.
    fn replace(p: &std::path::Path) {
        use std::os::windows::fs::FileTimesExt;
        let created = std::fs::metadata(p).unwrap().created().unwrap();
        let new = p.with_extension("new");
        std::fs::copy(p, &new).unwrap();
        append(&new, &[cu("more")]);
        std::fs::rename(&new, p).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_times(std::fs::FileTimes::new().set_created(created)).unwrap();
    }

    #[test]
    fn a_longer_file_with_the_same_tail_and_another_id_is_judged_whole() {
        let (lab, sid, n) = after(&|lab, sid| replace(&lab.tp(sid)));
        assert!(whole(&lab, &sid, n), "{n}");
    }

    #[test]
    fn a_file_with_another_creation_time_is_judged_whole() {
        use std::os::windows::fs::FileTimesExt;
        let (lab, sid, n) = after(&|lab, sid| {
            let p = lab.tp(sid);
            append(&p, &[cu("more")]);
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_times(std::fs::FileTimes::new().set_created(std::time::SystemTime::UNIX_EPOCH)).unwrap();
        });
        assert!(whole(&lab, &sid, n), "{n}");
    }

    #[test]
    fn a_position_taken_back_is_judged_whole() {
        let (lab, sid, n) = after(&|lab, sid| {
            lab.core.conn().execute("UPDATE session SET summary_offset = 0 WHERE session_id = ?1", [sid]).unwrap();
            append(&lab.tp(sid), &[cu("more")]);
        });
        assert!(whole(&lab, &sid, n), "{n}");
    }

    #[test]
    fn after_a_restart_the_judgment_is_whole() {
        let (mut lab, sid, reads) = seeded(&lines(1));
        check_reading(&lab, &reads, lab.t + 30_000);
        append(&lab.tp(&sid), &[cu("more")]);
        lab.restart();
        let reads = bytes_read(&lab);
        let n = check_reading(&lab, &reads, lab.t + 60_000);
        assert!(whole(&lab, &sid, n), "{n}");
    }

    #[test]
    fn a_scan_cut_off_goes_on_across_growth_only_over_the_bytes_it_judged() {
        let (lab, sid, reads) = seeded(&lines(1));
        let p = lab.tp(&sid);
        let (at, probed, once) = (len_of(&lab, &sid) - 1000, p.clone(), std::sync::atomic::AtomicBool::new(false));
        // an edit of the judged bytes and growth, after the last read and before the digest is taken
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            if what == "judge-end" && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                patch(&probed, at, b"yyyy");
                append(&probed, &[cu("more")]);
            }
        }));
        check_reading(&lab, &reads, lab.t + 30_000);
        assert!(!judged(&lab, &sid), "growth during a scan gives no evidence");
        let reads = bytes_read(&lab);
        let n = check_reading(&lab, &reads, lab.t + 60_000);
        assert!(whole(&lab, &sid, n), "the edited bytes are not the judged ones: {n}");
    }

    #[test]
    fn growth_during_a_scan_keeps_the_progress_and_gives_no_evidence() {
        let (lab, sid, _) = seeded(&lines(20));
        let (p, once) = (lab.tp(&sid), std::sync::atomic::AtomicBool::new(false));
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            if what == "judge-end" && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                append(&p, &[cu("more")]);
            }
        }));
        summarizer::check(&lab.core, &|| lab.t + 30_000);
        assert!(!judged(&lab, &sid));
        let reads = bytes_read(&lab);
        let n = check_reading(&lab, &reads, lab.t + 60_000);
        assert!(n <= SMALL, "{n}");
        assert_eq!(judged_end(&lab, &sid), Some(len_of(&lab, &sid)));
    }

    #[test]
    fn a_source_or_its_parent_switched_off_after_the_judged_end_is_excluded_when_the_judgment_goes_on() {
        for who in ["A", "PARENT"] {
            let (lab, tp) = worked("WORK-OFF", &[one("PARENT"), filler(100)]);
            exclusion::turn_off(&lab.core, "claude", who).unwrap();
            append(&tp, &[cu("appended")]);
            lab.judge("A");
            assert!(off(&lab, "A") && !judged(&lab, "A"), "{who}");
            let (out, rows) = lab.start_of("B", lab.t + 10_000);
            assert_eq!((shown(&out), rows.len()), (0, 0), "{who}: {out}");
        }
        // switched off by a local marker the daemon has not recorded yet, so its turns and its judgment are still there: nothing of it is read
        let (lab, tp) = worked("WORK-OFF", &[filler(100)]);
        let marker = exclusion::marker_path(&lab.dir.path().join("home"), Host::Claude, "A");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(marker, "").unwrap();
        append(&tp, &[cu("appended")]);
        let reads = bytes_read(&lab);
        let (out, rows) = lab.start_of("B", lab.t + 10_000);
        assert_eq!((shown(&out), rows.len(), total(&reads)), (0, 0, 0), "{out}");
        assert!(off(&lab, "A"));
    }

    #[test]
    fn a_parent_switched_off_during_a_catch_up_is_met_after_its_last_read() {
        let (lab, tp) = worked("WORK-RACE", &[one("PARENT"), filler(100)]);
        append(&tp, &[cu("appended")]);
        let core = Arc::downgrade(&lab.core);
        let once = std::sync::atomic::AtomicBool::new(false);
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            if what == "judge-end" && !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                exclusion::turn_off(&core.upgrade().unwrap(), "claude", "PARENT").unwrap();
            }
        }));
        let (out, _) = lab.start_of("B", lab.t + 10_000);
        assert_eq!(shown(&out), 0, "{out}");
        assert!(off(&lab, "A"));
    }

    #[test]
    fn a_parent_switched_off_during_an_unfinished_scan_excludes_the_source() {
        let file = [(one("PARENT").to_string() + "\n").into_bytes(), lines(40)].concat();
        let (lab, sid, reads) = seeded(&file);
        check_reading(&lab, &reads, lab.t + 30_000);
        assert!(!judged(&lab, &sid));
        exclusion::turn_off(&lab.core, "claude", "PARENT").unwrap();
        check_reading(&lab, &reads, lab.t + 60_000);
        assert!(off(&lab, &sid));
    }

    #[test]
    fn a_parent_whose_marker_cannot_be_looked_at_withholds_the_source_when_the_judgment_goes_on() {
        let (lab, tp) = worked("WORK-UNSURE", &[one("PARENT"), filler(100)]);
        std::fs::create_dir_all(exclusion::marker_path(&lab.dir.path().join("home"), Host::Claude, "PARENT")).unwrap();
        append(&tp, &[cu("appended")]);
        lab.judge("A");
        let (out, rows) = lab.start_of("B", lab.t + 10_000);
        assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:growing".to_string()]), "{out}");
        assert!(!off(&lab, "A"));
    }

    #[test]
    fn with_more_than_64_sessions_named_the_judgment_does_not_go_on() {
        for (n_ids, continued) in [(64, true), (65, false)] {
            let ids: Vec<String> = (0..n_ids).map(|i| format!("P{i}")).collect();
            // a whole record of the seeded session, so that the ids are all it gives
            let file = [(lineage("S000", &ids).to_string() + "\n").into_bytes(), lines(1)].concat();
            let (lab, sid, reads) = seeded(&file);
            check_reading(&lab, &reads, lab.t + 30_000);
            append(&lab.tp(&sid), &[cu("more")]);
            let n = check_reading(&lab, &reads, lab.t + 60_000);
            assert_eq!(!whole(&lab, &sid, n), continued, "{n_ids}: {n}");
        }
    }

    #[test]
    fn a_scan_that_went_on_across_growth_is_never_taken_over_by_a_call() {
        let (lab, sid, reads) = seeded(&lines(70));
        check_reading(&lab, &reads, lab.t + 30_000);
        append(&lab.tp(&sid), &[cu("more")]);
        check_reading(&lab, &reads, lab.t + 60_000);
        assert!(!judged(&lab, &sid));
        // a call may be made now: its scan starts at the position, not where the scan across growth stands
        lab.core.conn().execute("DELETE FROM meta WHERE k = 'summary_limit_until_anthropic'", []).unwrap();
        lab.sql("UPDATE session SET handoff = 1");
        summarizer::check(&lab.core, &|| lab.t + 90_000);
        let pos: Option<i64> = lab.core.conn().query_row("SELECT summary_offset FROM session", [], |r| r.get(0)).unwrap();
        assert_eq!((lab.fake.inputs().len(), pos), (0, Some(0)));
    }

    /// The limit of spec 1.7: an edit that keeps the length, further than 64 KiB before the judged end and followed by growth, is not seen
    /// until a whole judgment.
    #[test]
    fn a_rewrite_further_back_than_64_kib_followed_by_growth_is_not_seen() {
        let (lab, tp) = worked("WORK-LIMIT", &[filler(1), filler(100)]);
        exclusion::turn_off(&lab.core, "claude", "X-OFF").unwrap();
        let mut record = one("X-OFF").to_string().into_bytes();
        record.resize(filler(1).to_string().len(), b' ');
        patch(&tp, 0, &record);
        append(&tp, &[cu("appended")]);
        let (out, _) = lab.start_of("B", lab.t + 10_000);
        assert_eq!(shown(&out), 1, "{out}");
        assert!(!off(&lab, "A"));
    }

    // ---- 0048: the catch-up of a start ----

    /// A judged session A whose file grew, and the reads counted from then on.
    fn grown() -> (Lab, PathBuf, Arc<std::sync::atomic::AtomicU64>) {
        let (lab, tp) = worked("WORK-GUARD", &[filler(100)]);
        append(&tp, &[cu("appended")]);
        let reads = bytes_read(&lab);
        (lab, tp, reads)
    }

    fn total(reads: &std::sync::atomic::AtomicU64) -> u64 {
        reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn a_blocked_read_holds_no_start_longer_than_its_wait() {
        let (lab, _tp, _) = grown();
        lab.core.summarizer.set_catch_up_wait(std::time::Duration::from_millis(50));
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            if what.starts_with("read ") {
                let _ = held.lock().unwrap().recv_timeout(std::time::Duration::from_secs(60));
            }
        }));
        let began = std::time::Instant::now();
        let (out, rows) = lab.start_of("B", lab.t + 10_000);
        assert!(began.elapsed() < std::time::Duration::from_secs(30));
        assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:growing".to_string()]), "{out}");
        drop(release);
    }

    #[test]
    fn a_locked_file_holds_no_start() {
        use std::os::windows::fs::OpenOptionsExt;
        let (lab, tp, _) = grown();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&tp).unwrap();
        let (out, rows) = lab.start_of("B", lab.t + 10_000);
        assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:other".to_string()]), "{out}");
        drop(lock);
    }

    #[test]
    fn a_held_connection_holds_no_start_longer_than_its_wait() {
        let (lab, _tp, _) = grown();
        lab.core.summarizer.set_catch_up_wait(std::time::Duration::from_millis(50));
        let project: String = lab.core.conn().query_row("SELECT project_id FROM session LIMIT 1", [], |r| r.get(0)).unwrap();
        let conn = lab.core.conn();
        let core = lab.core.clone();
        let (done, ended) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            summarizer::catch_up(&core, Host::Claude, "B", &project);
            done.send(()).unwrap();
        });
        let ended = ended.recv_timeout(std::time::Duration::from_secs(30));
        drop(conn);
        assert!(ended.is_ok(), "the catch-up held its caller while the connection was held");
    }

    #[test]
    fn more_than_1_mib_appended_is_left_to_the_scheduler() {
        let (lab, tp) = worked("WORK-LARGE", &[filler(100)]);
        let end = judged_end(&lab, "A");
        append(&tp, &[filler(700), filler(700)]);
        let reads = bytes_read(&lab);
        let (out, rows) = lab.start_of("B", lab.t + 10_000);
        assert_eq!((shown(&out), rows), (0, vec!["recent_withheld:growing".to_string()]), "{out}");
        assert!(total(&reads) <= 1024 * KIB as u64, "{}", total(&reads));
        assert_eq!(judged_end(&lab, "A"), end);
        lab.judge("A");
        assert_eq!(shown(&lab.start_of("C", lab.t + 20_000).0), 1);
    }

    #[test]
    fn a_pause_a_hold_a_legacy_range_a_block_sent_again_and_a_compact_start_read_nothing() {
        for how in ["pause", "hold", "legacy", "resent", "compact"] {
            let (lab, tp) = worked("WORK-QUIET", &[filler(100)]);
            if how == "resent" {
                lab.hook(Host::Claude, "session-start", "B", None, lab.t + 5_000);
            }
            append(&tp, &[cu("appended")]);
            match how {
                "pause" => {
                    std::fs::write(lab.dir.path().join("home").join("settings.json"), json!({"summarizer": {"backends": []}}).to_string()).unwrap();
                    lab.core.summarizer.reload();
                }
                "hold" => lab.sql("UPDATE session SET hold_reason = 'policy' WHERE session_id = 'A'"),
                "legacy" => lab.sql("UPDATE session SET legacy = 1 WHERE session_id = 'A'"),
                "resent" => lab.sql("UPDATE delivery SET state = 'missed' WHERE session_id = 'B' AND kind = 'start'"),
                _ => {}
            }
            let reads = bytes_read(&lab);
            match how {
                "resent" => {
                    lab.hook(Host::Claude, "prompt", "B", None, lab.t + 10_000);
                }
                "compact" => {
                    let mut r = lab.req(Host::Claude, "session-start", "B", None);
                    r.source = Some("compact".into());
                    lab.core.hook_at(Host::Claude, &r, lab.t + 10_000);
                }
                _ => {
                    lab.start_of("B", lab.t + 10_000);
                }
            }
            assert_eq!(total(&reads), 0, "{how}");
        }
    }

    /// A backend whose first call runs a closure.
    struct Tap(Arc<Stub>, std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>);

    impl Backend for Tap {
        fn call(&self, req: &Request) -> Reply {
            if let Some(f) = self.1.lock().unwrap().take() {
                f();
            }
            Doc(self.0.clone()).call(req)
        }
    }

    #[test]
    fn a_source_with_a_run_in_progress_is_not_caught_up() {
        let (lab, tp) = worked("WORK-RUN", &[filler(100)]);
        lab.sql("UPDATE session SET handoff = 1 WHERE session_id = 'A'");
        let (core, req) = (Arc::downgrade(&lab.core), lab.req(Host::Claude, "session-start", "B", None));
        let (w, seen) = (lab.t + 20_000, Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX)));
        let (s, grow) = (seen.clone(), tp.clone());
        let tap = move || {
            let core = core.upgrade().unwrap();
            append(&grow, &[cu("appended during the run")]);
            let n = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let c = n.clone();
            core.summarizer.set_test_probe(Arc::new(move |what: &str| {
                if what.starts_with("read ") {
                    c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }));
            core.hook_at(Host::Claude, &req, w);
            s.store(n.load(std::sync::atomic::Ordering::SeqCst), std::sync::atomic::Ordering::SeqCst);
        };
        for b in settings::BACKENDS {
            lab.core.summarizer.set_test_backend(b, Arc::new(Tap(lab.fake.clone(), std::sync::Mutex::new(None))));
        }
        lab.core.summarizer.set_test_backend("anthropic", Arc::new(Tap(lab.fake.clone(), std::sync::Mutex::new(Some(Box::new(tap))))));
        summarizer::check(&lab.core, &|| lab.t + 10_000);
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 0, "the catch-up read the source of a run in progress");
    }

    // ---- 0048 review 1 ----

    fn position(lab: &Lab, sid: &str) -> i64 {
        lab.core.conn().query_row("SELECT summary_offset FROM session WHERE session_id = ?1", [sid], |r| r.get(0)).unwrap()
    }

    fn project(lab: &Lab) -> String {
        lab.core.conn().query_row("SELECT project_id FROM session LIMIT 1", [], |r| r.get(0)).unwrap()
    }

    fn a_minute() -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }

    /// A catch-up on a thread of its own, held the first time it says `at`: what lets it go on, and what tells that it ended.
    type Held = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

    fn held_catch_up(lab: &Lab, at: &'static str, also: impl Fn(&str) + Send + Sync + 'static) -> (std::sync::mpsc::Receiver<()>, Held) {
        use std::sync::{Mutex, mpsc::channel};
        let ((entered, at_it), (release, held), (done, ended)) = (channel::<()>(), channel::<()>(), channel::<()>());
        let (entered, held) = (Mutex::new(Some(entered)), Mutex::new(held));
        lab.core.summarizer.set_test_probe(Arc::new(move |what: &str| {
            let first = if what == at { entered.lock().unwrap().take() } else { None };
            if let Some(entered) = first {
                entered.send(()).unwrap();
                let _ = held.lock().unwrap().recv_timeout(a_minute());
            }
            also(what);
        }));
        let (core, project) = (lab.core.clone(), project(lab));
        std::thread::spawn(move || {
            summarizer::catch_up(&core, Host::Claude, "B", &project);
            let _ = done.send(());
        });
        (at_it, (release, ended))
    }

    #[test]
    fn the_daemons_shutdown_waits_for_a_catch_up_under_way_and_a_later_one_writes_nothing() {
        let (lab, tp, _) = grown();
        let (at_it, (release, ended)) = held_catch_up(&lab, "judge-commit", |_| {});
        at_it.recv_timeout(a_minute()).unwrap();
        lab.core.summarizer.stop();
        let (done, waited) = std::sync::mpsc::channel::<()>();
        let core = lab.core.clone();
        std::thread::spawn(move || {
            // the daemon's own wait, with a summarizer thread that has ended
            summarizer::join(&core, std::thread::spawn(|| {}));
            let _ = done.send(());
        });
        assert!(waited.recv_timeout(std::time::Duration::from_millis(500)).is_err(), "the shutdown did not wait for the catch-up");
        release.send(()).unwrap();
        waited.recv_timeout(a_minute()).unwrap();
        ended.recv_timeout(a_minute()).unwrap();
        // one that gets the lock later sees the stop before its first source
        append(&tp, &[cu("after the stop")]);
        let (before, reads) = ((judged_end(&lab, "A"), position(&lab, "A")), bytes_read(&lab));
        summarizer::catch_up(&lab.core, Host::Claude, "B", &project(&lab));
        assert_eq!(((judged_end(&lab, "A"), position(&lab, "A")), total(&reads)), (before, 0));
    }

    /// Gives `sid` a start boundary at 100 KiB, then cuts its file to one line, shorter than that, and has it judged.
    fn cut_below_the_boundary(lab: &Lab, sid: &str, tp: &std::path::Path) {
        let path: String = lab.core.conn().query_row("SELECT transcript_path FROM session WHERE session_id = ?1", [sid], |r| r.get(0)).unwrap();
        lab.core.summarizer.judged.set_start("claude", sid, &path, 100 * KIB as u64);
        std::fs::write(tp, cu("cut").to_string() + "\n").unwrap();
        lab.judge(sid);
        assert_eq!(judged_end(lab, sid), Some(std::fs::metadata(tp).unwrap().len()));
    }

    #[test]
    fn a_file_cut_below_the_start_boundary_and_grown_is_judged_whole_by_the_check() {
        let (lab, tp) = worked("WORK-CUT", &[filler(100)]);
        cut_below_the_boundary(&lab, "A", &tp);
        append(&tp, &[cu("more")]);
        lab.judge("A");
        let j = lab.core.summarizer.judged.judgment("claude", "A").expect("judged");
        assert_eq!((j.from, j.end), (100 * KIB as u64, std::fs::metadata(&tp).unwrap().len()));
    }

    #[test]
    fn a_file_cut_below_the_start_boundary_and_grown_stops_no_catch_up() {
        let lab = Lab::new(true);
        let (other, cut) = (lab.tp("c"), lab.tp("a"));
        lab.work("C", &other, "WORK-OTHER", lab.t);
        lab.judge("C");
        append(&cut, &[filler(100)]);
        lab.work("A", &cut, "WORK-CUT", lab.t + 5_000);
        lab.judge("A");
        cut_below_the_boundary(&lab, "A", &cut);
        append(&other, &[cu("more")]);
        append(&cut, &[cu("more")]);
        // the source with the newest activity comes first: the one after it is caught up all the same
        let (out, rows) = lab.start_of("B", lab.t + 20_000);
        assert_eq!((shown(&out), rows), (1, vec!["recent_withheld:growing".to_string()]), "{out}");
    }

    #[test]
    fn a_kept_scan_holds_no_transcript_bytes_and_a_rewrite_inside_its_tail_is_judged_whole() {
        let (lab, sid, _) = seeded(&lines(40));
        let p = lab.tp(&sid);
        summarizer::check(&lab.core, &|| lab.t + 30_000);
        let (next, held) = lab.core.summarizer.kept_scan("claude", &sid).expect("cut off by the budget");
        assert_eq!(held, 0, "bytes of the transcript stay in memory between looks");
        assert!(next > 30 * MIB && next < len_of(&lab, &sid), "{next}");
        // the same length and the same time, so only the bytes tell
        let at = std::fs::metadata(&p).unwrap().modified().unwrap();
        patch(&p, next - 1000, b"yyyy");
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(at).unwrap();
        summarizer::check(&lab.core, &|| lab.t + 60_000);
        assert!(!judged(&lab, &sid), "the scan went on over bytes that are not the judged ones");
        summarizer::check(&lab.core, &|| lab.t + 90_000);
        assert!(judged(&lab, &sid));
    }

    #[test]
    fn a_catch_up_begins_no_whole_judgment_when_the_bytes_of_a_kept_scan_changed() {
        let (lab, sid, _) = seeded(&lines(1));
        let p = lab.tp(&sid);
        summarizer::check(&lab.core, &|| lab.t + 30_000);
        assert!(judged(&lab, &sid));
        // more than a check reads: the judgment that goes on is cut off and kept
        std::fs::File::options().append(true).open(&p).unwrap().write_all(&lines(40)).unwrap();
        summarizer::check(&lab.core, &|| lab.t + 60_000);
        let (next, _) = lab.core.summarizer.kept_scan("claude", &sid).expect("cut off by the budget");
        assert!(next > 30 * MIB, "{next}");
        // other bytes before where it stood, under the same length and time
        let time = std::fs::metadata(&p).unwrap().modified().unwrap();
        patch(&p, next - 1000, b"yyyy");
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(time).unwrap();
        summarizer::catch_up(&lab.core, Host::Claude, "B", &project(&lab));
        assert_eq!(lab.core.summarizer.kept_scan("claude", &sid), Some((next, 0)), "a whole judgment was begun");
    }

    #[test]
    fn a_catch_up_that_a_run_begins_beside_moves_no_position() {
        let (lab, tp) = worked("WORK-RUN", &[filler(100)]);
        lab.sql("UPDATE session SET handoff = 1 WHERE session_id = 'A'");
        // held after it looked for a run, before it reads anything
        let (at_it, (release, ended)) = held_catch_up(&lab, "judge-source", |_| {});
        at_it.recv_timeout(a_minute()).unwrap();
        let (before, seen) = (position(&lab, "A"), Arc::new(std::sync::atomic::AtomicI64::new(-1)));
        let (core, s, grow) = (Arc::downgrade(&lab.core), seen.clone(), tp.clone());
        // while the call is in flight: the file grows and the catch-up goes on to its commit
        let tap = move || {
            append(&grow, &[cu("appended during the run")]);
            release.send(()).unwrap();
            ended.recv_timeout(a_minute()).unwrap();
            let at = core.upgrade().unwrap().conn().query_row("SELECT summary_offset FROM session WHERE session_id = 'A'", [], |r| r.get(0)).unwrap();
            s.store(at, std::sync::atomic::Ordering::SeqCst);
        };
        for b in settings::BACKENDS {
            lab.core.summarizer.set_test_backend(b, Arc::new(Tap(lab.fake.clone(), std::sync::Mutex::new(None))));
        }
        lab.core.summarizer.set_test_backend("anthropic", Arc::new(Tap(lab.fake.clone(), std::sync::Mutex::new(Some(Box::new(tap))))));
        summarizer::check(&lab.core, &|| lab.t + 10_000);
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), before, "the catch-up moved the position of a run in progress");
    }

    #[test]
    fn a_catch_up_beside_the_scan_of_a_run_does_not_make_the_run_wait() {
        released_in_a_run("judge-end");
    }

    #[test]
    fn a_catch_up_between_the_row_a_run_reads_and_its_scan_does_not_make_the_run_wait() {
        released_in_a_run("row-read");
    }

    /// A catch-up that looked for a run before there was one goes on when the run's look says `at`: the run makes its call all the same.
    fn released_in_a_run(at: &'static str) {
        let (lab, tp) = worked("WORK-SCAN", &[filler(100)]);
        lab.sql("UPDATE session SET handoff = 1 WHERE session_id = 'A'");
        append(&tp, &[cu("appended before the run")]);
        let go: Arc<std::sync::Mutex<Option<Held>>> = Arc::default();
        let (mine, main) = (go.clone(), std::thread::current().id());
        let (at_it, held) = held_catch_up(&lab, "judge-source", move |what: &str| {
            if what == at && std::thread::current().id() == main {
                let waiting = mine.lock().unwrap().take();
                if let Some((release, ended)) = waiting {
                    release.send(()).unwrap();
                    ended.recv_timeout(a_minute()).unwrap();
                }
            }
        });
        at_it.recv_timeout(a_minute()).unwrap();
        *go.lock().unwrap() = Some(held);
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c = called.clone();
        for b in settings::BACKENDS {
            let c = c.clone();
            lab.core.summarizer.set_test_backend(b, Arc::new(Tap(lab.fake.clone(), std::sync::Mutex::new(Some(Box::new(move || c.store(true, std::sync::atomic::Ordering::SeqCst)))))));
        }
        summarizer::check(&lab.core, &|| lab.t + 10_000);
        assert!(called.load(std::sync::atomic::Ordering::SeqCst), "the run's scan was refused and its call waits");
    }

    #[test]
    fn a_start_waits_50_ms_for_its_catch_up() {
        let lab = Lab::new(true);
        assert_eq!(opened(lab.dir.path()).summarizer.catch_up_wait(), std::time::Duration::from_millis(50));
    }

    #[test]
    fn a_catch_up_beside_another_writer_gives_up_its_commit_at_once() {
        let (lab, _tp, _) = grown();
        let (project, before) = (project(&lab), (judged_end(&lab, "A"), position(&lab, "A")));
        let other = rusqlite::Connection::open(lab.dir.path().join("home").join("membaton.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let began = std::time::Instant::now();
        // the lab's catch-up wait is a minute, so this returns when the work has ended
        summarizer::catch_up(&lab.core, Host::Claude, "B", &project);
        assert!(began.elapsed() < std::time::Duration::from_secs(3), "the catch-up waited for the writer: {:?}", began.elapsed());
        assert_eq!((judged_end(&lab, "A"), position(&lab, "A")), before);
        drop(other);
    }
}

// ---- final review fix round 1 ----

#[test]
fn the_receiving_sessions_own_unjudged_or_over_bound_turns_write_no_withheld_row_and_make_no_count_or_lower_bound() {
    // 21 judged own turns: the read bound is reached by the receiving session's own source alone
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    for i in 0..21 {
        fx.turn(Host::Claude, "me", "w", (i + 1) * MIN);
    }
    fx.document("w");
    let r = fx.read(&me);
    assert!(r.bound && !r.bound_other && !r.lower(), "the read reached its bound, but not for another session: the count is no lower bound");
    fx.start(&me);
    assert!(fx.withheld("me").is_empty(), "{:?}", fx.points("me"));
    // the count has no turn of another session to give: no count at all (it used to be 9+ while the own turns were counted)
    let m = head(&mut fx, &me);
    assert_eq!(marks(&m), None, "{m}");
    // own turns unjudged after a restart
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.turn(Host::Claude, "me", "w", 5 * MIN);
    fx.document("w");
    fx.ev.forget("claude", "me");
    let r = fx.read(&me);
    assert!(r.unjudged && !r.unjudged_other && !r.lower());
    fx.start(&me);
    assert!(fx.withheld("me").is_empty(), "{:?}", fx.points("me"));
    assert_eq!(marks(&head(&mut fx, &me)), None);
    // another session's one turn beside the own bound: counted exactly, because the bound is the own source's
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    for i in 0..21 {
        fx.turn(Host::Claude, "me", "w", (i + 1) * MIN);
    }
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", 5 * MIN);
    fx.document("w");
    assert_eq!(marks(&head(&mut fx, &me)).as_deref(), Some("1"));
    // another session withheld beside them keeps the rows: unjudged first, else the bound
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    for i in 0..21 {
        fx.turn(Host::Claude, "me", "w", (i + 1) * MIN);
    }
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", 5 * MIN);
    fx.document("w");
    fx.ev.forget("claude", "other");
    fx.start(&me);
    assert_eq!(fx.withheld("me"), ["recent_withheld:reading"]);
    assert_eq!(marks(&head(&mut fx, &me)), None, "the withheld source adds nothing to count");
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.document("w");
    for i in 0..21 {
        fx.session(Host::Claude, &format!("s{i:02}"), "w", NOW - (i + 1) * MIN, true);
        fx.turn(Host::Claude, &format!("s{i:02}"), "w", (i + 1) * MIN);
    }
    fx.start(&me);
    assert_eq!(fx.withheld("me"), ["recent_withheld:bound"]);
}

#[test]
fn a_count_that_has_a_withheld_other_source_is_a_lower_bound_and_an_unrelated_agent_edit_changes_nothing_of_it() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "judged", "w", NOW - MIN, true);
    fx.session(Host::Codex, "unjudged", "w", NOW - 2 * MIN, false);
    fx.turn(Host::Claude, "judged", "w", 5 * MIN);
    fx.turn(Host::Codex, "unjudged", "w", 6 * MIN);
    let rev = fx.document("w");
    assert_eq!(marks(&head(&mut fx, &me)).as_deref(), Some("1+"), "the judged source is counted and the withheld one makes it a lower bound");
    // another agent edits the document after the turns were taken (nothing of its own to fold): the count is of turns not consumed, with no time
    // comparison, so it stays
    let after = fx.edit_by("w", ("codex", "third"), None, &[(Section::Changed, "an unrelated edit")], NOW - 5 * MIN);
    assert!(after > rev);
    let out = head(&mut fx, &me);
    assert!(out.contains("an unrelated edit"), "{out}");
    assert_eq!(marks(&out).as_deref(), Some("1+"), "{out}");
    // a run that consumes the judged source's turn is what takes it out of the count
    fx.d.conn.execute("DELETE FROM turn WHERE session_id = 'judged'", []).unwrap();
    assert_eq!(marks(&head(&mut fx, &me)), None, "no counted turn is left, and a bound with nothing counted gives no mark");
}

/// The ledger rows of the document a session was served: (source, state, doc_rev), oldest first.
fn doc_ledger(fx: &Fx, sid: &str) -> Vec<(Option<String>, String, Option<i64>)> {
    let mut st = fx.d.conn.prepare("SELECT source, state, doc_rev FROM delivery WHERE session_id = ?1 AND doc_rev IS NOT NULL ORDER BY rowid").unwrap();
    st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

fn none_codes(fx: &Fx, sid: &str) -> Vec<String> {
    fx.points(sid).into_iter().map(|p| p.0).filter(|p| p.starts_with("handoff_none:")).collect()
}

/// The session is bound to the one work before its start and owed the document, as after an earlier start: the look before a binding, which would adopt a
/// marker first, is then not taken.
fn bound_before(fx: &Fx) {
    assert_eq!(fx.d.conn.execute("UPDATE session SET work_id = (SELECT id FROM handoff), doc_owed = 1 WHERE session_id = 'me'", []).unwrap(), 1);
}

/// A worktree whose document is written by session "writer" (whose unfolded closed turn the count looks at) and by session "ok". Returns the
/// revision of the last edit.
fn two_authors(fx: &mut Fx) -> i64 {
    fx.session(Host::Claude, "writer", "w", NOW - 10 * MIN, true);
    fx.turn(Host::Claude, "writer", "w", 5 * MIN);
    fx.edit_by("w", ("claude", "ok"), Some("the goal of ok"), &[(Section::Open, "ITEM-OF-OK")], DOC_AT);
    fx.edit_by("w", ("claude", "writer"), None, &[(Section::Next, "ITEM-OF-WRITER")], DOC_AT + MIN)
}

#[test]
fn a_source_marker_adopted_while_the_count_is_read_keeps_the_excluded_writers_items_from_being_carried() {
    // a start: the writer's local marker is not recorded yet; the look before the binding adopts it, or in a session that is bound the read of the recent
    // turns and the count, and the document is carried as what remains (the goal and the item of "ok"), under the revision the exclusion made
    for bound in [false, true] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        let rev = two_authors(&mut fx);
        if bound {
            bound_before(&fx);
        }
        marker(&fx, "writer", false);
        let out = fx.start(&me);
        assert!(out.contains("ITEM-OF-OK") && out.contains("Goal: the goal of ok"), "{out}");
        assert!(!out.contains("ITEM-OF-WRITER") && !out.contains("WRITER") && !out.contains("PROMPT-writer"), "{out}");
        assert_eq!(marks(&out), None, "the writer's turn is out of the count with it: {out}");
        assert!(membaton::exclusion::is_marked(&fx.d.conn, "claude", "writer").unwrap(), "the marker was adopted");
        let ledger = doc_ledger(&fx, "me");
        assert_eq!(ledger.len(), 1, "{ledger:?}");
        assert!(ledger[0].2.unwrap() > rev, "the row records the revision the exclusion made, not the writer's: {ledger:?}");
        assert!(none_codes(&fx, "me").is_empty());
    }
    // an author whose items are all that the document holds: nothing is carried and the code says absent, not budget. The session is bound to no work
    // that the look emptied (0061 spec 1.5); one bound before stays so and is owed what comes
    for bound in [false, true] {
        let mut fx = Fx::new();
        let me = fx.session(Host::Claude, "me", "w", NOW, true);
        fx.session(Host::Claude, "writer", "w", NOW - 10 * MIN, true);
        fx.turn(Host::Claude, "writer", "w", 5 * MIN);
        fx.document("w");
        if bound {
            bound_before(&fx);
        }
        marker(&fx, "writer", false);
        let out = fx.start(&me);
        assert!(!out.contains("Goal:") && !out.contains("Handoff document"), "{out}");
        assert_eq!(none_codes(&fx, "me"), ["handoff_none:absent"], "not a budget failure and no other row substituted");
        assert!(doc_ledger(&fx, "me").is_empty(), "no row for a document that was not sent");
        let row = fx.d.conn.query_row::<(i64, i64, i64, bool), _, _>("SELECT doc_seen, doc_served, doc_owed, work_id IS NOT NULL FROM session WHERE session_id = 'me'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)));
        assert_eq!(row.unwrap(), (0, 0, i64::from(bound), bound), "bound before: {bound}");
    }
    // a document sent again after the missed copy: the same adoption is looked at where it is rendered again
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    two_authors(&mut fx);
    let first = head(&mut fx, &me);
    assert!(first.contains("ITEM-OF-WRITER") && first.contains("ITEM-OF-OK"), "{first}");
    assert_eq!(doc_ledger(&fx, "me").len(), 1);
    fx.d.conn.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'handoff'", []).unwrap();
    marker(&fx, "writer", false);
    let out = fx.said(&me);
    assert!(out.contains("ITEM-OF-OK") && !out.contains("ITEM-OF-WRITER"), "the copy sent again is rendered from what remains: {out}");
    let ledger = doc_ledger(&fx, "me");
    assert_eq!(ledger.iter().map(|l| l.1.as_str()).collect::<Vec<_>>(), ["resent", "pending"], "{ledger:?}");
    // a document whose only author is excluded in between: the copy owed is a cleared line, the edit that emptied it was not the receiver's
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "writer", "w", NOW - 10 * MIN, true);
    fx.turn(Host::Claude, "writer", "w", 5 * MIN);
    fx.document("w");
    head(&mut fx, &me);
    fx.d.conn.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'handoff'", []).unwrap();
    marker(&fx, "writer", false);
    let out = fx.said(&me);
    assert!(out.contains(inject::CLEARED_LINE) && !out.contains("Goal:"), "{out}");
}

#[test]
fn a_document_that_stopped_being_carriable_is_gone_whatever_the_fit_and_one_that_is_carriable_but_does_not_fit_is_budget() {
    // the read adopts the writer's marker while the budget is also short: the document of the writer alone is absent, not budget
    let big = "n".repeat(8_900);
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "writer", "w", NOW - 10 * MIN, true);
    fx.turn(Host::Claude, "writer", "w", 5 * MIN);
    fx.document("w");
    bound_before(&fx);
    marker(&fx, "writer", false);
    let out = fx.start_notice(&me, Some(&big));
    assert!(!out.contains("Goal:"), "{out}");
    assert_eq!(none_codes(&fx, "me"), ["handoff_none:absent"], "gone, not a budget failure");
    assert!(doc_ledger(&fx, "me").is_empty());
    // the same short budget with a document that stays carriable is budget, and the session has seen nothing of it
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.document("w");
    let out = fx.start_notice(&me, Some(&big));
    assert!(!out.contains("Goal:"), "{out}");
    assert_eq!(none_codes(&fx, "me"), ["handoff_none:budget"]);
    let seen: i64 = fx.d.conn.query_row("SELECT doc_seen FROM session WHERE session_id = 'me'", [], |r| r.get(0)).unwrap();
    assert_eq!(seen, 0, "doc_seen did not move");
    // a copy sent again under a short budget after the adoption: rendered from what remains, and when nothing is left it is the cleared line (the exclusion
    // was not the receiver's edit); under the same short budget the copy of a still carriable document waits (it is not withdrawn)
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    two_authors(&mut fx);
    head(&mut fx, &me);
    fx.d.conn.execute("UPDATE delivery SET state = 'missed' WHERE session_id = 'me' AND source = 'handoff'", []).unwrap();
    let out = fx.said_with_notice(&me, &big);
    assert!(!out.contains("ITEM-OF-OK"), "{out}");
    assert_eq!(doc_ledger(&fx, "me").iter().map(|l| l.1.clone()).collect::<Vec<_>>(), ["missed"], "a carriable copy that does not fit waits");
    marker(&fx, "writer", false);
    let out = fx.said_with_notice(&me, &big);
    assert!(!out.contains("ITEM-OF-WRITER"), "{out}");
    assert_eq!(doc_ledger(&fx, "me").iter().map(|l| l.1.clone()).collect::<Vec<_>>(), ["missed"], "still carriable after the adoption (the items of ok remain), so it still waits");
}

// ---- 0046 spec 3.4: equal times ----

#[test]
fn turns_closed_in_one_millisecond_are_shown_newest_by_their_number() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    // while `:now` stands still every close is stamped alike
    for k in 1..=6 {
        fx.turn_at(Host::Claude, "other", "w", MIN, Some(&format!("PROMPT-{k}")), Some("done"));
    }
    let out = fx.start(&me);
    let at = |k: i64| out.find(&format!("PROMPT-{k}"));
    assert_eq!((at(1), at(2), at(3), shown(&out)), (None, None, None, 3), "{out}");
    assert!(at(6) < at(5) && at(5) < at(4), "newest first: {out}");
}

// ---- 0059: the list of titles takes nothing from what a start shows ----

#[test]
fn a_block_without_its_list_of_titles_is_the_block_of_the_same_data_without_facts() {
    for host in [Host::Claude, Host::Codex] {
        for max in [200, 1200, 2200] {
            let block = |facts: bool| {
                let mut fx = Fx::new();
                fx.s.session_start_max_tokens = max;
                let me = fx.session(host, "me", "w", NOW, true);
                fx.d.conn.execute("UPDATE session SET start_served = 0", []).unwrap();
                fx.session(Host::Claude, "other", "w", NOW - MIN, true);
                (1..=2).for_each(|i| {
                    fx.turn(Host::Claude, "other", "w", i * MIN);
                });
                fx.document("w");
                for i in 0..15 {
                    insert_decision(&fx.d.conn, "p", 900_000 + i, &format!("t{i}"), &format!("decision {i}"), &"long body ".repeat(if max == 2200 { 20 } else { 60 }), NOW + 30 * D);
                }
                if facts {
                    ["fact", "lesson", "reference"].iter().for_each(|k| {
                        insert_item(&fx.d.conn, "p", k, "x", NOW + 30 * D);
                    });
                }
                fx.start(&me)
            };
            let (with, plain) = (block(true), block(false));
            assert!(plain.contains("Goal: the goal") && title_list(&plain).is_none(), "{plain}");
            assert_eq!(without_nonce(&without_titles(&with)), without_nonce(&plain), "{host:?} at {max}");
            // the budget is used up by what stood there before, so the list stands above it
            if max == 1200 {
                assert!(membaton::inject::est_tokens(&with) > 1200, "{with}");
            }
            assert!(host == Host::Codex && max == 2200 || title_list(&with).is_some_and(|l| l.0.len() == 2 && l.1 == 1), "{host:?} at {max}: {with}");
        }
    }
}

#[test]
fn the_list_of_titles_stands_between_the_decisions_and_the_recent_turns() {
    let mut fx = Fx::new();
    let me = fx.session(Host::Claude, "me", "w", NOW, true);
    fx.d.conn.execute("UPDATE session SET start_served = 0", []).unwrap();
    fx.session(Host::Claude, "other", "w", NOW - MIN, true);
    fx.turn(Host::Claude, "other", "w", MIN);
    insert_decision(&fx.d.conn, "p", 900_000, "t", "A DECISION TITLE", "body", NOW + 30 * D);
    insert_item(&fx.d.conn, "p", "fact", "a fact", NOW + 30 * D);
    let out = fx.start(&me);
    let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("{s} in {out}"));
    assert!(at("A DECISION TITLE") < at(TITLES_HEADING) && at("] a fact") < at(recent::HEADING), "{out}");
}
