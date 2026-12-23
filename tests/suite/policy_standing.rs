//! 0017 P4 policy rules of standing decisions (tables B, C and F of the plan; spec 5.2 and 6) on a database with synthetic sessions and
//! proofs. The quote check itself is in tests/suite/evidence.rs; a proof is built by hand here, bound to a session row.
use crate::common;

use common::*;
use membaton::evidence::{Bound, Proof, Verified};
use membaton::policy::{self, DecisionRetire, ForgetOutcome, Guard, Intent, Origin, Outcome, RestoreOutcome, Target, Trust};
use membaton::scope::Host;
use membaton::settings::{Cap, Loaded, Settings};
use rusqlite::Connection;
use serde_json::json;

const END: i64 = policy::STANDING_EXPIRES;

fn sessions(c: &Connection) {
    for sid in ["s1", "s2", "s3", "s4"] {
        c.execute(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path)
             VALUES ('codex', ?1, 'w', 'p', 'x', 0, 0, 0, 0, ?2)",
            rusqlite::params![sid, format!("T-{sid}")],
        )
        .unwrap();
    }
}

fn proof(sid: &str, strong: bool, attest: char) -> Proof {
    Proof::Verified(Verified {
        chosen: false,
        strong,
        attest: attest.to_string().repeat(64),
        bound: Bound { host: Host::Codex, session: sid.into(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: format!("T-{sid}"), cand: None },
    })
}

fn strong(sid: &str) -> Proof {
    proof(sid, true, sid.chars().last().unwrap())
}

struct W<'a> {
    topic: &'a str,
    body: &'a str,
    rev: Option<i64>,
    state: Option<&'a str>,
    standing: Option<bool>,
    proof: Option<&'a Proof>,
    observed: Option<policy::Observed>,
    event: Option<&'a str>,
}

fn w<'a>(topic: &'a str) -> W<'a> {
    W { topic, body: "body", rev: None, state: None, standing: None, proof: None, observed: None, event: None }
}

fn put(c: &mut Connection, sid: &str, x: &W, at: i64, s: &Settings) -> Outcome {
    let g = gs("main", Some('a'));
    let o = origin(Trust::Agent, sid, &g);
    let d = DecisionInput_(x);
    let it = Intent { standing: x.standing, expected_state: x.state, proof: x.proof, observed: x.observed };
    policy::write_decision_as(c, &o, &d, &it, s, at).unwrap()
}

#[allow(non_snake_case)]
fn DecisionInput_<'a>(x: &'a W) -> policy::DecisionInput<'a> {
    let title: &'a str = Box::leak(format!("Rule {}", x.topic).into_boxed_str());
    policy::DecisionInput { topic_key: x.topic, title, body: x.body, evidence: None, expected_revision: x.rev, event_id: x.event }
}

fn n(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn kinds(c: &Connection) -> Vec<String> {
    c.prepare("SELECT kind FROM standing_event ORDER BY seq").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn reason(c: &Connection, id: i64, at: i64, s: &Settings) -> Option<String> {
    policy::decision_result(c, "p", id, at, s).unwrap().reason
}

/// A standing decision of the topic made by session s1 at wall clock T0 + 1.
fn stand(d: &mut Db, topic: &str, s: &Settings) -> i64 {
    let p = strong("s1");
    let out = put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w(topic) }, T0 + 1, s);
    let (id, _) = written(out);
    assert!(row(&d.conn, id).standing, "setup: {topic} is standing");
    id
}

fn guard<'a>(p: &'a Proof, rev: i64, state: &'a str) -> Guard<'a> {
    Guard { host: "codex", session: Some("s1"), revision: Some(rev), state: Some(state), proof: Some(p) }
}

use membaton::policy::DecisionInput;

#[test]
fn explicit_standing_needs_a_strong_quote_and_the_pair_else_an_ordinary_note() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    // each fallback keeps an ordinary decision with its fixed reason
    let weak = proof("s1", false, 'a');
    let failed = Proof::Failed("not_found");
    let other = strong("s2"); // s2's proof under s1's session: not the writer's
    let cases: [(&str, Option<&Proof>, &str); 4] = [("t-none", None, "no_quote"), ("t-weak", Some(&weak), "weak_source"), ("t-fail", Some(&failed), "not_found"), ("t-other", Some(&other), "unbound")];
    for (topic, p, code) in cases {
        let (id, rev) = written(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: p, ..w(topic) }, T0 + 1, &s));
        let r = row(&d.conn, id);
        assert_eq!((rev, r.standing, r.expires_ms < END, reason(&d.conn, id, T0 + 1, &s).as_deref()), (1, false, true, Some(code)), "{topic}");
    }
    // a strong quote without the pair is refused outright
    let p = strong("s1");
    match put(&mut d.conn, "s1", &W { standing: Some(true), proof: Some(&p), ..w("t-nopair") }, T0 + 1, &s) {
        Outcome::Rejected(m) => assert_eq!(m, policy::PROMOTE_NEEDS),
        o => panic!("{o:?}"),
    }
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE topic_key='t-nopair'"), 0);
    // with both it is standing: end of year 9999, writer origin kept, an attestation and an added event, one promotion counted
    let id = stand(&mut d, "t-ok", &s);
    let r = row(&d.conn, id);
    assert_eq!((r.expires_ms, r.trust.as_str(), r.revision, r.state.as_str()), (END, "agent", 1, "active"));
    assert_eq!(n(&d.conn, &format!("SELECT count(*) FROM memory WHERE id={id} AND attest_sha IS NOT NULL AND standing_note IS NULL")), 1);
    assert_eq!(kinds(&d.conn), vec!["added"]);
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'"), 1);
    assert_eq!(policy::decision_result(&d.conn, "p", id, T0 + 1, &s).unwrap().current_state, "active");
    // the binding is the whole row, not only the path: a changed worktree or host process, or another path, is unbound
    for sql in ["UPDATE session SET worktree_id='w2'", "UPDATE session SET host_pid=7", "UPDATE session SET host_ctime=7", "UPDATE session SET transcript_path='moved'"] {
        let mut e = db();
        sessions(&e.conn);
        let p = strong("s1");
        e.conn.execute(&format!("{sql} WHERE session_id='s1'"), []).unwrap();
        let (id, _) = written(put(&mut e.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w("t") }, T0 + 1, &s));
        assert_eq!((row(&e.conn, id).standing, reason(&e.conn, id, T0 + 1, &s).as_deref()), (false, Some("unbound")), "{sql}");
    }
}

#[test]
fn a_standing_topic_changes_only_with_a_verified_quote_and_the_pair() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    let weak = proof("s1", false, 'w');
    let failed = Proof::Failed("redacted");
    let edit = W { body: "changed body", ..w("rule") };
    // no quote, a failed quote, a quote without the pair: refused, nothing written
    let refused = |o: Outcome, text: &str| match o {
        Outcome::Rejected(m) => assert!(m.contains(text), "{m}"),
        o => panic!("{o:?}"),
    };
    refused(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), ..edit_(&edit) }, T0 + 2, &s), "user's own words");
    refused(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), proof: Some(&failed), ..edit_(&edit) }, T0 + 2, &s), "redacted");
    refused(put(&mut d.conn, "s1", &W { proof: Some(&p), ..edit_(&edit) }, T0 + 2, &s), "user's own words");
    refused(put(&mut d.conn, "s1", &W { rev: Some(1), proof: Some(&p), ..edit_(&edit) }, T0 + 2, &s), "user's own words");
    // a stale pair answers the current one and writes nothing
    assert_eq!(put(&mut d.conn, "s1", &W { rev: Some(2), state: Some("active"), proof: Some(&p), ..edit_(&edit) }, T0 + 2, &s), Outcome::Stale { current_revision: 1, current_state: "active" });
    assert_eq!(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("retired"), proof: Some(&p), ..edit_(&edit) }, T0 + 2, &s), Outcome::Stale { current_revision: 1, current_state: "active" });
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE topic_key='rule'"), 1);
    // the CLI never changes it
    let g = gs("main", Some('a'));
    let cli = origin(Trust::User, "x", &g);
    match policy::write_decision(&mut d.conn, &cli, &DecisionInput { topic_key: "rule", title: "t", body: "b", evidence: None, expected_revision: None, event_id: None }, &s, T0 + 2).unwrap() {
        Outcome::Rejected(m) => assert_eq!(m, policy::STANDING_CLI),
        o => panic!("{o:?}"),
    }
    // a verified weak quote is enough to change; standing stays, the old row leaves with a departure time, trust stays the writer's
    let (id2, rev) = written(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), proof: Some(&weak), ..edit_(&edit) }, T0 + 3, &s));
    assert_eq!(rev, 2);
    let (old, new) = (row(&d.conn, id), row(&d.conn, id2));
    assert_eq!((old.state.as_str(), old.retired_ms, old.decision_retired, old.standing), ("superseded", Some(T0 + 3), false, true));
    assert_eq!((new.standing, new.expires_ms, new.trust.as_str(), new.body.as_str()), (true, END, "agent", "changed body"));
    assert_eq!(kinds(&d.conn), vec!["added", "changed"]);
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'"), 1, "an edit is no promotion");
    // demotion: explicit false, with the quote and the pair, starts a new ordinary chain
    let (id3, rev) = written(put(&mut d.conn, "s1", &W { rev: Some(2), state: Some("active"), standing: Some(false), proof: Some(&weak), ..edit_(&edit) }, T0 + 4, &s));
    let r = row(&d.conn, id3);
    assert_eq!((rev, r.standing, r.expires_ms < END, r.chain_created_ms), (3, false, true, T0 + 4));
    assert_eq!(kinds(&d.conn), vec!["added", "changed", "demoted"]);
    assert_eq!(row(&d.conn, id2).retired_ms, Some(T0 + 4));
    // the topic is ordinary again: the CLI may write it, and no quote is needed
    assert!(matches!(policy::write_decision(&mut d.conn, &cli, &DecisionInput { topic_key: "rule", title: "t", body: "b", evidence: None, expected_revision: None, event_id: None }, &s, T0 + 5).unwrap(), Outcome::Written { .. }));
}

fn edit_<'a>(x: &W<'a>) -> W<'a> {
    W { topic: x.topic, body: x.body, rev: None, state: None, standing: None, proof: None, observed: None, event: None }
}

#[test]
fn retire_and_restore_follow_the_pair_and_the_limits() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { standing_per_project_window: 1, ..Settings::default() };
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    let weak = proof("s1", false, 'w');
    let retire = |d: &mut Db, g: &Guard, at: i64| policy::retire_decision(&mut d.conn, "p", Target::Topic("rule"), g, &s, at).unwrap();
    // needs the quote and the pair; a stale pair answers the current one
    assert!(matches!(retire(&mut d, &Guard { host: "codex", session: Some("s1"), ..Guard::default() }, T0 + 2), DecisionRetire::Refused(_)));
    assert!(matches!(retire(&mut d, &Guard { proof: Some(&p), host: "codex", session: Some("s1"), ..Guard::default() }, T0 + 2), DecisionRetire::Refused(_)));
    assert_eq!(retire(&mut d, &guard(&p, 5, "active"), T0 + 2), DecisionRetire::Stale { current_revision: 1, current_state: "active" });
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE state='active'"), 1);
    // a verified weak quote retires: superseded, retirement time, explicit marker, attestation gone, retired event
    let grace = policy::ms(s.retention_standing_grace);
    assert_eq!(retire(&mut d, &guard(&weak, 1, "active"), T0 + 3), DecisionRetire::Retired { id, restore_until: T0 + 3 + grace });
    let r = row(&d.conn, id);
    assert_eq!((r.state.as_str(), r.retired_ms, r.decision_retired, r.standing), ("superseded", Some(T0 + 3), true, true));
    assert_eq!(n(&d.conn, &format!("SELECT count(*) FROM decision_attest WHERE memory_id={id}")), 0);
    assert_eq!(kinds(&d.conn), vec!["added", "retired"]);
    assert_eq!(retire(&mut d, &guard(&weak, 1, "retired"), T0 + 4), DecisionRetire::NotFound, "only a live head retires");
    // the retired head is the topic's pair, and the view says so until the end of its grace
    let v = policy::get_view(&d.conn, "p", id, T0 + 5, &s).unwrap().unwrap().2.unwrap();
    assert_eq!((v.state, v.standing, v.until, v.current_revision, v.current_state), ("retired", true, Some(T0 + 3 + grace), 1, "retired"));
    // no silent demotion, no plain write: false never restores; a restoration needs the pair "retired" and the window slot
    let body = |x: W<'static>| W { rev: Some(1), state: Some("retired"), body: "again", ..x };
    match put(&mut d.conn, "s1", &W { standing: Some(false), proof: Some(&p), ..body(w("rule")) }, T0 + 6, &s) {
        Outcome::Rejected(m) => assert_eq!(m, policy::RESTORE_ONLY),
        o => panic!("{o:?}"),
    }
    assert_eq!(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), proof: Some(&p), body: "again", ..w("rule") }, T0 + 6, &s), Outcome::Stale { current_revision: 1, current_state: "retired" });
    // the one slot of the rolling window went to the promotion: a restoration is an entry and is refused unchanged, no refund
    match put(&mut d.conn, "s1", &W { proof: Some(&p), ..body(w("rule")) }, T0 + 6, &s) {
        Outcome::Rejected(m) => assert!(m.contains("limit_window"), "{m}"),
        o => panic!("{o:?}"),
    }
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE topic_key='rule'"), 1);
    // after the window (day boundary exact: an event at E counts while now - window < E) it restores
    let e = T0 + 1;
    walk(&d.conn, e + policy::DAY - 1);
    assert!(matches!(put(&mut d.conn, "s1", &W { proof: Some(&p), ..body(w("rule")) }, e + policy::DAY - 1, &s), Outcome::Rejected(_)), "one millisecond early");
    let (rid, rev) = written(put(&mut d.conn, "s1", &W { proof: Some(&p), ..body(w("rule")) }, e + policy::DAY, &s));
    let r = row(&d.conn, rid);
    assert_eq!((rev, r.standing, r.expires_ms), (2, true, END));
    assert_eq!(kinds(&d.conn), vec!["added", "retired", "restored"]);
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'"), 1, "a restoration is no promotion");
    assert!(!row(&d.conn, id).decision_retired, "the marker goes on replacement");
    assert_eq!(row(&d.conn, id).retired_ms, Some(T0 + 3), "and the departure time stays");
}

#[test]
fn a_retired_head_past_its_grace_is_not_current_but_numbers_keep_counting() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(id), &guard(&p, 1, "active"), &s, T0 + 2).unwrap(), DecisionRetire::Retired { .. }));
    let grace = policy::ms(s.retention_standing_grace);
    walk(&d.conn, T0 + 2 + grace - 1);
    assert_eq!(policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 2 + grace - 1, &s).unwrap(), Some((1, "retired", Some(id))));
    walk(&d.conn, T0 + 2 + grace);
    // gone from view at the deadline although the row is still stored
    assert_eq!(policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 2 + grace, &s).unwrap(), Some((0, "none", None)));
    assert!(policy::get_view(&d.conn, "p", id, T0 + 2 + grace, &s).unwrap().is_none());
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE id=1"), 1);
    // an ordinary write needs the pair of an empty topic, and it is revision 2: the number never repeats
    assert_eq!(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("retired"), ..w("rule") }, T0 + 2 + grace, &s), Outcome::Stale { current_revision: 0, current_state: "none" });
    let (nid, rev) = written(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), ..w("rule") }, T0 + 2 + grace, &s));
    assert_eq!(rev, 2);
    assert!(!row(&d.conn, nid).standing);
    // a pruned successor: the highest retained revision decides, and the old superseded row never becomes the head
    let (b1, _) = written(put(&mut d.conn, "s1", &w("other"), T0 + 2 + grace, &s));
    let (b2, r2) = written(put(&mut d.conn, "s1", &W { body: "two", ..w("other") }, T0 + 2 + grace, &s));
    assert_eq!(r2, 2);
    d.conn.execute("DELETE FROM memory WHERE id=?1", [b2]).unwrap();
    assert_eq!(policy::observed_item(&d.conn, "p", None, Some("other"), T0 + 2 + grace, &s).unwrap(), Some((0, "none", None)));
    let (_, r3) = written(put(&mut d.conn, "s1", &W { body: "three", ..w("other") }, T0 + 2 + grace, &s));
    assert_eq!(r3, 2, "retained revision 1 plus one");
    assert_eq!(row(&d.conn, b1).state, "superseded");
}

fn repeat_settings() -> Settings {
    Settings { standing_repeat_sessions: 2, ..Settings::default() }
}

fn vote(d: &mut Db, sid: &str, at: i64, s: &Settings) -> Outcome {
    walk(&d.conn, at);
    let p = strong(sid);
    put(&mut d.conn, sid, &W { proof: Some(&p), ..w("rule") }, at, s)
}

fn votes(c: &Connection) -> i64 {
    n(c, "SELECT count(*) FROM decision_attest")
}

#[test]
fn repeats_promote_on_distinct_interactive_sessions_apart_by_the_gap() {
    let mut d = db();
    sessions(&d.conn);
    let s = repeat_settings();
    let day = policy::DAY;
    let (a, _) = written(vote(&mut d, "s1", T0 + 1, &s));
    assert_eq!((row(&d.conn, a).standing, votes(&d.conn)), (false, 1));
    // the same session again adds no vote
    let (b, _) = written(vote(&mut d, "s1", T0 + 10, &s));
    assert_eq!((row(&d.conn, b).standing, votes(&d.conn)), (false, 1));
    // a second session one millisecond short of the gap since the first vote: counted, not promoted
    let (c, _) = written(vote(&mut d, "s2", T0 + 1 + day - 1, &s));
    assert_eq!((row(&d.conn, c).standing, votes(&d.conn)), (false, 2));
    // an old session repeating at the gap is no new attestation, so it promotes nothing
    let (e, _) = written(vote(&mut d, "s1", T0 + 1 + day, &s));
    assert_eq!((row(&d.conn, e).standing, votes(&d.conn)), (false, 2));
    // a third session at the gap is
    let (f, _) = written(vote(&mut d, "s3", T0 + 1 + day, &s));
    assert!(row(&d.conn, f).standing);
}

#[test]
fn a_third_session_is_needed_when_three_are_asked_and_a_b_a_never_counts_twice() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { standing_repeat_sessions: 3, ..Settings::default() };
    let day = policy::DAY;
    written(vote(&mut d, "s1", T0 + 1, &s));
    written(vote(&mut d, "s2", T0 + 2, &s));
    let (x, _) = written(vote(&mut d, "s1", T0 + 2 * day, &s));
    assert_eq!((row(&d.conn, x).standing, votes(&d.conn)), (false, 2), "A-B-A is two sessions");
    let (y, _) = written(vote(&mut d, "s3", T0 + 2 * day + 1, &s));
    assert!(row(&d.conn, y).standing);
}

#[test]
fn a_new_strong_attestation_at_the_gap_promotes_and_clears_the_set() {
    let mut d = db();
    sessions(&d.conn);
    let s = repeat_settings();
    let day = policy::DAY;
    written(vote(&mut d, "s1", T0 + 1, &s));
    let (id, _) = written(vote(&mut d, "s2", T0 + 1 + day, &s));
    let r = row(&d.conn, id);
    assert_eq!((r.standing, r.expires_ms, r.trust.as_str()), (true, END, "agent"), "exactly the gap");
    assert_eq!((votes(&d.conn), kinds(&d.conn)), (0, vec!["added".to_string()]));
    assert_eq!(n(&d.conn, &format!("SELECT count(*) FROM memory WHERE id={id} AND attest_sha IS NOT NULL")), 1);
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s2'"), 1);
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'"), 0);
}

#[test]
fn only_a_strong_quote_votes_and_a_changed_identity_starts_over() {
    let mut d = db();
    sessions(&d.conn);
    let s = repeat_settings();
    let day = policy::DAY;
    walk(&d.conn, T0 + 1);
    // no quote, a weak quote and a failed one add nothing
    let weak = proof("s1", false, 'w');
    let failed = Proof::Failed("not_found");
    for p in [None, Some(&weak), Some(&failed)] {
        // the same words again with nothing verified store nothing
        assert!(matches!(put(&mut d.conn, "s1", &W { proof: p, ..w("rule") }, T0 + 1, &s), Outcome::Written { .. } | Outcome::Unchanged { .. }));
    }
    assert_eq!(votes(&d.conn), 0);
    written(vote(&mut d, "s1", T0 + 2, &s));
    assert_eq!(votes(&d.conn), 1);
    // another body is another identity: the set restarts with the writer's vote only
    walk(&d.conn, T0 + 3 * day);
    let p = strong("s2");
    let (id, _) = written(put(&mut d.conn, "s2", &W { body: "another body", proof: Some(&p), ..w("rule") }, T0 + 3 * day, &s));
    assert_eq!((row(&d.conn, id).standing, votes(&d.conn)), (false, 1));
    assert_eq!(n(&d.conn, &format!("SELECT count(*) FROM decision_attest WHERE memory_id={id}")), 1);
    // the first identity's evidence is gone: the same old text by s1 now counts one vote again, not a promotion
    let p = strong("s1");
    let (id, _) = written(put(&mut d.conn, "s1", &W { proof: Some(&p), ..w("rule") }, T0 + 3 * day + 1, &s));
    assert_eq!((row(&d.conn, id).standing, votes(&d.conn)), (false, 1));
}

#[test]
fn a_past_expiry_and_a_retirement_also_reset_the_votes() {
    let mut d = db();
    sessions(&d.conn);
    let s = repeat_settings();
    let (id, _) = written(vote(&mut d, "s1", T0 + 1, &s));
    // a retirement of the ordinary decision clears its set
    let p = strong("s1");
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(id), &guard(&p, 1, "active"), &s, T0 + 2).unwrap(), DecisionRetire::Retired { .. }));
    assert_eq!(votes(&d.conn), 0);
    // expiry: the live head ends, the next identical write is a new chain with one vote only
    let (b, _) = written(vote(&mut d, "s1", T0 + 3, &s));
    let day = policy::DAY;
    let after = row(&d.conn, b).expires_ms + 1;
    let _ = day;
    walk(&d.conn, after);
    let (c, _) = written(vote(&mut d, "s2", after, &s));
    assert_eq!((row(&d.conn, c).standing, votes(&d.conn)), (false, 1));
}

#[test]
fn explicit_false_on_an_unchanged_ordinary_identity_adds_nothing_and_keeps_the_votes() {
    let mut d = db();
    sessions(&d.conn);
    let s = repeat_settings();
    let day = policy::DAY;
    written(vote(&mut d, "s1", T0 + 1, &s));
    walk(&d.conn, T0 + 1 + day);
    let p = strong("s2");
    // the gap is met, but this write is explicitly ordinary: no vote, no promotion, the one vote survives on the new revision
    let (id, rev) = written(put(&mut d.conn, "s2", &W { standing: Some(false), proof: Some(&p), ..w("rule") }, T0 + 1 + day, &s));
    assert_eq!((rev, row(&d.conn, id).standing, votes(&d.conn)), (2, false, 1));
    assert_eq!(n(&d.conn, &format!("SELECT count(*) FROM decision_attest WHERE memory_id={id}")), 1);
    // omitting it afterwards promotes on the new attestation
    let (id, _) = written(put(&mut d.conn, "s2", &W { proof: Some(&p), ..w("rule") }, T0 + 1 + day + 1, &s));
    assert!(row(&d.conn, id).standing);
}

#[test]
fn a_demotion_clears_the_set_and_a_standing_topic_collects_no_votes() {
    let mut d = db();
    sessions(&d.conn);
    let s = repeat_settings();
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    let q = strong("s2");
    let (id2, _) = written(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), standing: Some(false), proof: Some(&p), ..w("rule") }, T0 + 2, &s));
    assert_eq!((row(&d.conn, id2).standing, votes(&d.conn)), (false, 0));
    assert_eq!(row(&d.conn, id).retired_ms, Some(T0 + 2));
    // a vote is possible again on the new ordinary chain
    let (id3, _) = written(put(&mut d.conn, "s2", &W { proof: Some(&q), ..w("rule") }, T0 + 3, &s));
    assert_eq!((row(&d.conn, id3).standing, votes(&d.conn)), (false, 1));
}

#[test]
fn a_clock_that_went_back_makes_no_gap() {
    let mut d = db();
    sessions(&d.conn);
    let s = repeat_settings();
    let day = policy::DAY;
    walk(&d.conn, T0 + 5 * day);
    written(vote(&mut d, "s1", T0 + 5 * day, &s));
    // the wall clock reads three days earlier than the high-water mark: the vote of s2 must not look three days older
    let back = T0 + 2 * day;
    let p = strong("s2");
    let (id, _) = written(put(&mut d.conn, "s2", &W { proof: Some(&p), ..w("rule") }, back, &s));
    assert!(!row(&d.conn, id).standing, "no spurious first-to-last gap");
    let first: i64 = n(&d.conn, "SELECT min(first_ms) FROM decision_attest");
    let last: i64 = n(&d.conn, "SELECT max(first_ms) FROM decision_attest");
    assert!(last >= first && last - first < day, "{first} {last}");
}

#[test]
fn a_head_that_moved_since_the_quote_check_makes_the_write_stale() {
    let day = policy::DAY;
    let counts = |c: &Connection| (n(c, "SELECT count(*) FROM memory"), n(c, "SELECT count(*) FROM decision_attest"), n(c, "SELECT count(*) FROM standing_event"));
    let s = repeat_settings();
    // (a) the same identity moved on (votes carry over): the promotion attempt finds another pair than the one observed
    let mut d = db();
    sessions(&d.conn);
    written(vote(&mut d, "s1", T0 + 1, &s));
    walk(&d.conn, T0 + 1 + day);
    let obs1 = policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 1 + day, &s).unwrap();
    written(put(&mut d.conn, "s3", &W { proof: Some(&proof("s3", false, 'w')), ..w("rule") }, T0 + 1 + day, &s));
    let before = counts(&d.conn);
    let p = strong("s2");
    let out = put(&mut d.conn, "s2", &W { proof: Some(&p), observed: obs1, ..w("rule") }, T0 + 1 + day, &s);
    assert_eq!(out, Outcome::Stale { current_revision: 2, current_state: "active" });
    assert_eq!((counts(&d.conn), n(&d.conn, "SELECT count(*) FROM memory WHERE standing=1")), (before, 0), "no row, vote or event");
    // (b) the original counterexample: the intervening edit changed the text, which drops the votes, so no promotion is in sight; the
    // unflagged write must still not overwrite that head with the stale text it was prepared against
    let mut d = db();
    sessions(&d.conn);
    written(vote(&mut d, "s1", T0 + 1, &s));
    walk(&d.conn, T0 + 1 + day);
    let obs1 = policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 1 + day, &s).unwrap();
    // a verified edit: nothing unverified replaces a confirmed row
    written(put(&mut d.conn, "s3", &W { body: "moved on", proof: Some(&proof("s3", false, 'w')), ..w("rule") }, T0 + 1 + day, &s));
    assert_eq!(votes(&d.conn), 0, "the intervening edit dropped the votes");
    let before = counts(&d.conn);
    let out = put(&mut d.conn, "s2", &W { proof: Some(&p), observed: obs1, ..w("rule") }, T0 + 1 + day, &s);
    assert_eq!(out, Outcome::Stale { current_revision: 2, current_state: "active" });
    assert_eq!(counts(&d.conn), before);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE body='body' AND revision=3"), 0);
    let obs2 = policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 1 + day, &s).unwrap();
    // an observation that still holds, no observation, and a write without a quote (the legacy path) go through as before
    assert!(matches!(put(&mut d.conn, "s2", &W { proof: Some(&p), observed: obs2, ..w("rule") }, T0 + 1 + day, &s), Outcome::Written { .. }));
    assert!(matches!(put(&mut d.conn, "s2", &W { proof: Some(&p), ..w("rule") }, T0 + 1 + day, &s), Outcome::Written { .. }));
    assert!(matches!(put(&mut d.conn, "s2", &W { body: "unquoted", ..w("rule") }, T0 + 1 + day, &s), Outcome::Written { .. }));
}

#[test]
fn limits_live_count_window_session_cap_and_policy_validity() {
    let day = policy::DAY;
    // live count: the second topic stays ordinary with the fixed code, an edit of the live head still works, lowering never demotes
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { standing_per_project: 1, ..Settings::default() };
    let first = stand(&mut d, "a", &s);
    let p = strong("s1");
    let (b, _) = written(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w("b") }, T0 + 2, &s));
    assert_eq!((row(&d.conn, b).standing, reason(&d.conn, b, T0 + 2, &s).as_deref(), row(&d.conn, b).expires_ms < END), (false, Some("limit_project"), true));
    written(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), proof: Some(&p), body: "more", ..w("a") }, T0 + 3, &s));
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE standing=1 AND state='active'"), 1);
    assert_eq!(row(&d.conn, first).state, "superseded", "the edit replaced the first revision of a");
    // rolling window: retire frees the live slot but not the rate slot, then the boundary
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { standing_per_project_window: 1, ..Settings::default() };
    let a = stand(&mut d, "a", &s);
    let p = strong("s1");
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(a), &guard(&p, 1, "active"), &s, T0 + 2).unwrap(), DecisionRetire::Retired { .. }));
    let (b, _) = written(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w("b") }, T0 + 3, &s));
    assert_eq!((row(&d.conn, b).standing, reason(&d.conn, b, T0 + 3, &s).as_deref()), (false, Some("limit_window")));
    walk(&d.conn, T0 + 1 + day);
    let (c, _) = written(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w("c") }, T0 + 1 + day, &s));
    assert!(row(&d.conn, c).standing, "an event at E stops counting when now - window reaches E");
    // a window event in the future counts
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { standing_per_project_window: 1, ..Settings::default() };
    d.conn.execute("INSERT INTO standing_event(seq, project_id, memory_id, kind, at_ms) VALUES (900, 'p', 1, 'added', ?1)", [T0 + 400 * day]).unwrap();
    let (x, _) = written(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w("x") }, T0 + 4, &s));
    assert_eq!(reason(&d.conn, x, T0 + 4, &s).as_deref(), Some("limit_window"));
    // per-session cap: promotions only; unlimited still counts them
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { standing_per_session: Cap::Limit(1), ..Settings::default() };
    stand(&mut d, "a", &s);
    let (b, _) = written(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w("b") }, T0 + 2, &s));
    assert_eq!(reason(&d.conn, b, T0 + 2, &s).as_deref(), Some("limit_session"));
    let q = strong("s2");
    let (c, _) = written(put(&mut d.conn, "s2", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&q), ..w("c") }, T0 + 3, &s));
    assert!(row(&d.conn, c).standing, "another session has its own count");
    // an invalid policy admits nothing
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { standing_policy_invalid: true, ..Settings::default() };
    let (x, _) = written(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w("x") }, T0 + 2, &s));
    assert_eq!((row(&d.conn, x).standing, reason(&d.conn, x, T0 + 2, &s).as_deref()), (false, Some("policy_invalid")));
    // the agent's own live-count limit applies to a new standing topic, as to every increase
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { decisions_per_project: Cap::Limit(1), ..Settings::default() };
    stand(&mut d, "a", &s);
    match put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), ..w("b") }, T0 + 2, &s) {
        Outcome::Rejected(m) => assert!(m.contains("agent decision and preference limit"), "{m}"),
        o => panic!("{o:?}"),
    }
}

/// 0034 spec 9: `limits.decisions_per_project` counts decisions and preferences and refuses only those two kinds.
#[test]
fn the_live_count_limit_refuses_a_decision_or_a_preference_and_no_other_kind() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings { decisions_per_project: Cap::Limit(1), ..Settings::default() };
    stand(&mut d, "a", &s);
    let p = strong("s1");
    let g = gs("main", Some('a'));
    let mut add = |kind: &str, topic: &str| {
        let item = policy::ItemInput { kind: Some(kind), topic_key: Some(topic), title: topic, body: "body", expected_revision: Some(0), ..policy::ItemInput::default() };
        let it = Intent { expected_state: Some("none"), proof: Some(&p), ..Intent::default() };
        policy::write_item(&mut d.conn, &origin(Trust::Agent, "s1", &g), &item, &it, &s, T0 + 2).unwrap()
    };
    for kind in ["decision", "preference"] {
        match add(kind, kind) {
            Outcome::Rejected(m) => assert!(m.starts_with("agent decision and preference limit reached (1)"), "{kind}: {m}"),
            o => panic!("{kind}: {o:?}"),
        }
    }
    for kind in ["fact", "lesson", "reference"] {
        written(add(kind, kind));
    }
}

#[test]
fn a_replay_answers_before_every_guard_and_a_new_intent_conflicts() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let p = strong("s1");
    let first = put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&p), event: Some("ev-1"), ..w("rule") }, T0 + 1, &s);
    let (id, rev) = written(first);
    // later the topic changed, the session's proof is gone and the pair is stale: the same call still returns the first answer
    written(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), proof: Some(&p), body: "newer", ..w("rule") }, T0 + 2, &s));
    let again = put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(true), event: Some("ev-1"), ..w("rule") }, T0 + 3, &s);
    match again {
        Outcome::Written { id: i, revision, replayed, .. } => assert_eq!((i, revision, replayed), (id, rev, true)),
        o => panic!("{o:?}"),
    }
    // the pair of the topic as it is now comes with the answer
    let x = policy::decision_result(&d.conn, "p", id, T0 + 3, &s).unwrap();
    assert_eq!((x.current_revision, x.current_state), (2, "active"));
    // another standing intent under the same event id is a conflict
    assert_eq!(put(&mut d.conn, "s1", &W { rev: Some(0), state: Some("none"), standing: Some(false), proof: Some(&p), event: Some("ev-1"), ..w("rule") }, T0 + 4, &s), Outcome::EventConflict);
    // an omitted intent keeps the old hash: a write made before this change replays as before
    let (_, _) = written(put(&mut d.conn, "s1", &W { event: Some("ev-2"), ..w("plain") }, T0 + 5, &s));
    assert!(matches!(put(&mut d.conn, "s1", &W { event: Some("ev-2"), ..w("plain") }, T0 + 6, &s), Outcome::Written { replayed: true, .. }));
    assert_eq!(put(&mut d.conn, "s1", &W { event: Some("ev-2"), standing: Some(false), ..w("plain") }, T0 + 6, &s), Outcome::EventConflict);
}

#[test]
fn forget_restore_and_purge_of_a_standing_chain() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    // the CLI never forgets it; a purge is the CLI's way for a secret
    let r = common::forget_confirmed(&mut d.conn, "p", Target::Topic("rule"), Trust::User, &s, T0 + 2).unwrap();
    assert_eq!(r, ForgetOutcome::NotAllowed(policy::STANDING_FORGET_CLI.into()));
    // an agent needs the quote and the current pair
    let ask = |d: &mut Db, g: &Guard, confirm: Option<&str>, at: i64| policy::forget_as(&mut d.conn, "p", Target::Topic("rule"), Trust::Agent, confirm, g, &s, at).unwrap();
    assert!(matches!(ask(&mut d, &Guard::default(), None, T0 + 2), ForgetOutcome::NotAllowed(_)));
    assert_eq!(ask(&mut d, &guard(&p, 4, "active"), None, T0 + 2), ForgetOutcome::Stale { current_revision: 1, current_state: "active" });
    // with nothing depending on it there is no plan step at all
    let ForgetOutcome::Done { root_id, forgotten, .. } = ask(&mut d, &guard(&p, 1, "active"), None, T0 + 4) else { panic!("done") };
    assert_eq!(forgotten, vec![id]);
    assert_eq!(kinds(&d.conn), vec!["added", "retired"]);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM decision_attest"), 0);
    // restoring a standing chain is not a CLI act
    assert_eq!(policy::restore(&mut d.conn, "p", root_id, &s, T0 + 5).unwrap(), RestoreOutcome::Standing);
    assert_eq!(row(&d.conn, id).state, "forgotten");
    // purge removes it for good (also from the events' reach: rows are gone)
    let planned = policy::purge_plan(&mut d.conn, "p", Target::Id(id), &s, T0 + 6).unwrap();
    assert!(planned.is_some());
    assert!(policy::purge(&mut d.conn, "p", Target::Id(id), &s, T0 + 6).unwrap().is_some());
    assert!(policy::row_any(&d.conn, "p", id).unwrap().is_none());
}

#[test]
fn deadlines_prune_and_retention_treat_standing_rows_apart() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let day = policy::DAY;
    let loaded = Loaded { settings: s.clone(), errors: vec![], warnings: vec![] };
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    // a standing row never expires, never ages out by retention apply
    let s2 = Settings { retention_decision: std::time::Duration::from_secs(3600), ..s.clone() };
    assert_eq!(policy::retention_apply(&mut d.conn, &s2, T0 + 2, None).unwrap(), policy::RetentionOutcome::Plan(Default::default()));
    // changed: the old revision waits standing_grace from its departure, the ordinary kind waits retention.grace
    let (id2, _) = written(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), proof: Some(&p), body: "two", ..w("rule") }, T0 + 3, &s));
    let ord = written(put(&mut d.conn, "s1", &W { body: "o1", ..w("ord") }, T0 + 3, &s)).0;
    written(put(&mut d.conn, "s1", &W { body: "o2", ..w("ord") }, T0 + 3, &s));
    let g = policy::ms(s.retention_grace);
    let sg = policy::ms(s.retention_standing_grace);
    assert!(sg > g);
    let list = |d: &Db, at: i64| policy::list_page(&d.conn, "p", true, at, None, 50, &s).unwrap().1;
    let until = |d: &Db, i: i64, at: i64| list(d, at).into_iter().find(|r| r.id == i).and_then(|r| r.restorable_until);
    assert_eq!(until(&d, id, T0 + 4), Some(T0 + 3 + sg), "standing departure + standing grace");
    // prune: the ordinary superseded row goes at its grace, the standing one only at the standing grace, the head never
    walk(&d.conn, T0 + 3 + g);
    policy::prune(&mut d.conn, &loaded, T0 + 3 + g, false).unwrap();
    assert!(!exists(&d.conn, ord), "ordinary superseded row at grace");
    assert!(exists(&d.conn, id), "standing superseded row still waits");
    walk(&d.conn, T0 + 3 + sg - 1);
    policy::prune(&mut d.conn, &loaded, T0 + 3 + sg - 1, false).unwrap();
    assert!(exists(&d.conn, id));
    walk(&d.conn, T0 + 3 + sg);
    policy::prune(&mut d.conn, &loaded, T0 + 3 + sg, false).unwrap();
    assert!(!exists(&d.conn, id), "gone at retired_ms + standing grace");
    assert!(exists(&d.conn, id2), "the standing head never ages out");
    assert_eq!(row(&d.conn, id2).expires_ms, END);
    let _ = day;
}

#[test]
fn forgetting_a_standing_chain_with_dependents_is_a_true_two_step() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    let cpid = seed_cp(&d.conn, "s1", "depends on the rule", &[id], T0 + 2);
    let ask = |d: &mut Db, g: &Guard, confirm: Option<&str>, at: i64| policy::forget_as(&mut d.conn, "p", Target::Topic("rule"), Trust::Agent, confirm, g, &s, at).unwrap();
    assert!(matches!(ask(&mut d, &Guard::default(), None, T0 + 2), ForgetOutcome::NotAllowed(_)), "no plan without the words");
    assert_eq!(ask(&mut d, &guard(&p, 4, "active"), None, T0 + 2), ForgetOutcome::Stale { current_revision: 1, current_state: "active" });
    let ForgetOutcome::Plan { token, others, .. } = ask(&mut d, &guard(&p, 1, "active"), None, T0 + 2) else { panic!("a plan") };
    assert_eq!(others, vec![cpid]);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE state='active'"), 2, "a plan changes nothing");
    assert!(matches!(ask(&mut d, &Guard::default(), Some(&token), T0 + 3), ForgetOutcome::NotAllowed(_)), "the confirmation needs the words again");
    let ForgetOutcome::Done { cascade, .. } = ask(&mut d, &guard(&p, 1, "active"), Some(&token), T0 + 3) else { panic!("done") };
    assert_eq!(cascade.iter().map(|c| c.0).collect::<Vec<_>>(), vec![cpid]);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE state='active'"), 0);
}

fn claude_session(c: &Connection, sid: &str) {
    claude_session_at(c, sid, 1);
}

/// A Claude session of the one process (pid 100, created at 7); the highest hook sequence of the pair is the bound session.
fn claude_session_at(c: &Connection, sid: &str, hook_seq: i64) {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, host_pid, host_ctime, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path)
         VALUES ('claude', ?1, 'w', 'p', 'x', 100, 7, 0, 0, 0, ?2, ?3)",
        rusqlite::params![sid, hook_seq, format!("T-{sid}")],
    )
    .unwrap();
}

fn claude_proof(sid: &str, attest: char) -> Proof {
    Proof::Verified(Verified {
        chosen: false,
        strong: true,
        attest: attest.to_string().repeat(64),
        bound: Bound { host: Host::Claude, session: sid.into(), project: "p".into(), worktree: "w".into(), pid: Some(100), ctime: Some(7), path: format!("T-{sid}"), cand: None },
    })
}

fn put_claude(c: &mut Connection, sid: &str, x: &W, at: i64, s: &Settings) -> Outcome {
    let g = gs("main", Some('a'));
    let o = Origin { project_id: "p", worktree_id: "w", host: "claude", session_id: Some(sid), trust: Trust::Agent, git: &g, daemon_token: None, language: None };
    let it = Intent { standing: x.standing, expected_state: x.state, proof: x.proof, observed: x.observed };
    policy::write_decision_as(c, &o, &DecisionInput_(x), &it, s, at).unwrap()
}

fn promote(c: &mut Connection, sid: &str, topic: &str, p: &Proof, at: i64, s: &Settings) -> Outcome {
    put(c, sid, &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(p), ..w(topic) }, at, s)
}

#[test]
fn lowered_limits_never_demote_and_block_what_they_now_forbid() {
    let day = policy::DAY;
    let p = strong("s1");
    let (mut d, high) = (db(), Settings { standing_per_project: 5, standing_per_project_window: 5, ..Settings::default() });
    sessions(&d.conn);
    let (a, b) = (stand(&mut d, "a", &high), stand(&mut d, "b", &high));
    let low = Settings { standing_per_project: 1, standing_per_project_window: 1, standing_per_session: Cap::Limit(1), ..Settings::default() };
    // both stay live; a new topic cannot join (live count, window and session cap all say no: the live count answers first)
    let (c, _) = written(promote(&mut d.conn, "s1", "c", &p, T0 + 2, &low));
    assert_eq!((row(&d.conn, a).standing && row(&d.conn, b).standing, row(&d.conn, c).standing, reason(&d.conn, c, T0 + 2, &low).as_deref()), (true, false, Some("limit_project")));
    // edits of live heads are no entries: they still work above the lowered cap
    written(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), proof: Some(&p), body: "edited", ..w("a") }, T0 + 3, &low));
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE standing=1 AND state='active'"), 2);
    // retiring one leaves the count at the cap, still blocked; retiring both frees the live count, then the window decides
    let retire = |d: &mut Db, t: &str, rev: i64, at: i64| policy::retire_decision(&mut d.conn, "p", Target::Topic(t), &guard(&p, rev, "active"), &low, at).unwrap();
    assert!(matches!(retire(&mut d, "a", 2, T0 + 4), DecisionRetire::Retired { .. }));
    let (c2, _) = written(promote(&mut d.conn, "s1", "c2", &p, T0 + 5, &low));
    assert_eq!(reason(&d.conn, c2, T0 + 5, &low).as_deref(), Some("limit_project"));
    assert!(matches!(retire(&mut d, "b", 1, T0 + 6), DecisionRetire::Retired { .. }));
    let (c3, _) = written(promote(&mut d.conn, "s1", "c3", &p, T0 + 7, &low));
    assert_eq!(reason(&d.conn, c3, T0 + 7, &low).as_deref(), Some("limit_window"), "two earlier entries in the day");
    // a window of one day later and a session cap of one with two promotions already made: the session cap answers
    walk(&d.conn, T0 + 3 * day);
    let (c4, _) = written(promote(&mut d.conn, "s1", "c4", &p, T0 + 3 * day, &low));
    assert_eq!(reason(&d.conn, c4, T0 + 3 * day, &low).as_deref(), Some("limit_session"));
    let q = strong("s2");
    let (c5, _) = written(promote(&mut d.conn, "s2", "c5", &q, T0 + 3 * day + 1, &low));
    assert!(row(&d.conn, c5).standing, "another session, an empty window and a free live count");
}

#[test]
fn the_default_has_no_session_cap_and_a_finite_one_stops_the_fourth() {
    let p = strong("s1");
    let wide = Settings { standing_per_project_window: 100, ..Settings::default() };
    let mut d = db();
    sessions(&d.conn);
    for t in ["a", "b", "c", "d"] {
        let (id, _) = written(promote(&mut d.conn, "s1", t, &p, T0 + 1, &wide));
        assert!(row(&d.conn, id).standing, "default: {t}");
    }
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'"), 4, "counted although unlimited");
    let three = Settings { standing_per_session: Cap::Limit(3), ..wide };
    let mut d = db();
    sessions(&d.conn);
    let ids: Vec<i64> = ["a", "b", "c", "d"].iter().map(|t| written(promote(&mut d.conn, "s1", t, &p, T0 + 1, &three)).0).collect();
    assert_eq!(ids.iter().map(|i| row(&d.conn, *i).standing).collect::<Vec<_>>(), vec![true, true, true, false]);
    assert_eq!(reason(&d.conn, ids[3], T0 + 1, &three).as_deref(), Some("limit_session"));
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'"), 3, "a blocked promotion counts nothing");
    // restoring never counts against it
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(ids[0]), &guard(&p, 1, "active"), &three, T0 + 2).unwrap(), DecisionRetire::Retired { .. }));
    let (r, _) = written(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("retired"), proof: Some(&p), body: "again", ..w("a") }, T0 + 3, &three));
    assert!(row(&d.conn, r).standing);
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'"), 3);
}

#[test]
fn a_failed_transaction_leaves_rows_events_counters_and_the_old_head_alone() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    let snapshot = |c: &Connection| (n(c, "SELECT count(*) FROM memory"), n(c, "SELECT count(*) FROM standing_event"), n(c, "SELECT sum(standing_promotions) FROM session"), n(c, "SELECT count(*) FROM decision_attest"), n(c, "SELECT count(*) FROM memory WHERE state='active' AND standing=1"));
    let before = snapshot(&d.conn);
    // the event insert fails after the new row was written: everything of the call goes
    d.conn.execute_batch("CREATE TEMP TRIGGER boom BEFORE INSERT ON standing_event BEGIN SELECT RAISE(ABORT, 'forced'); END;").unwrap();
    let g = gs("main", Some('a'));
    let o = origin(Trust::Agent, "s1", &g);
    let change = DecisionInput { topic_key: "rule", title: "Rule rule", body: "changed", evidence: None, expected_revision: Some(1), event_id: None };
    let it = Intent { standing: None, expected_state: Some("active"), proof: Some(&p), observed: None };
    assert!(policy::write_decision_as(&mut d.conn, &o, &change, &it, &s, T0 + 2).is_err());
    let promo = DecisionInput { topic_key: "fresh", title: "t", body: "b", evidence: None, expected_revision: Some(0), event_id: None };
    let it = Intent { standing: Some(true), expected_state: Some("none"), proof: Some(&p), observed: None };
    assert!(policy::write_decision_as(&mut d.conn, &o, &promo, &it, &s, T0 + 2).is_err());
    assert!(policy::retire_decision(&mut d.conn, "p", Target::Id(id), &guard(&p, 1, "active"), &s, T0 + 2).is_err());
    assert_eq!(snapshot(&d.conn), before);
    let r = row(&d.conn, id);
    assert_eq!((r.state.as_str(), r.standing, r.retired_ms, r.decision_retired), ("active", true, None, false), "the old head is as it was");
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE topic_key='fresh'"), 0);
    // and with the trigger gone the same calls work
    d.conn.execute_batch("DROP TRIGGER boom").unwrap();
    assert!(matches!(policy::write_decision_as(&mut d.conn, &o, &change, &Intent { standing: None, expected_state: Some("active"), proof: Some(&p), observed: None }, &s, T0 + 3).unwrap(), Outcome::Written { revision: 2, .. }));
}

#[test]
fn repeats_across_hosts_survive_restart_and_session_prune_without_double_counting() {
    let dir = TempDir::new("xhost");
    let path = dir.path().join("m.db");
    let s = repeat_settings();
    let day = policy::DAY;
    let loaded = Loaded { settings: s.clone(), errors: vec![], warnings: vec![] };
    {
        let mut c = membaton::db::open(&path).unwrap();
        policy::clock(&c, T0).unwrap();
        sessions(&c);
        claude_session(&c, "s1");
        written(put(&mut c, "s1", &W { proof: Some(&strong("s1")), ..w("rule") }, T0 + 1, &s));
    }
    // a restart: the vote is in the database; the same session id on another host is another session
    let mut c = membaton::db::open(&path).unwrap();
    assert_eq!(votes(&c), 1);
    walk(&c, T0 + 1 + day);
    let g = gs("main", Some('a'));
    let claude = Origin { project_id: "p", worktree_id: "w", host: "claude", session_id: Some("s1"), trust: Trust::Agent, git: &g, daemon_token: None, language: None };
    let d = DecisionInput { topic_key: "rule", title: "Rule rule", body: "body", evidence: None, expected_revision: None, event_id: None };
    let p = claude_proof("s1", 'c');
    // pruning the idle session rows first: their hashes stay in the votes, and their promotion counters go with the rows
    assert!(matches!(policy::prune_sessions(&mut c, &loaded, T0 + 1 + day, false, None).unwrap(), policy::PruneOutcome::Done { .. }));
    assert_eq!(n(&c, "SELECT count(*) FROM session"), 0);
    assert_eq!(votes(&c), 1);
    sessions(&c);
    claude_session(&c, "s1");
    // the codex session s1 again (a re-created row) is still the same voter: no second vote, no promotion
    let (x, _) = written(put(&mut c, "s1", &W { proof: Some(&strong("s1")), ..w("rule") }, T0 + 1 + day, &s));
    assert_eq!((row(&c, x).standing, votes(&c)), (false, 1));
    // the claude session s1 is a different voter and the gap is met
    let it = Intent { standing: None, expected_state: None, proof: Some(&p), observed: None };
    let (y, _) = written(policy::write_decision_as(&mut c, &claude, &d, &it, &s, T0 + 1 + day).unwrap());
    assert!(row(&c, y).standing);
    assert_eq!(n(&c, "SELECT standing_promotions FROM session WHERE host='claude'"), 1);
    assert_eq!(n(&c, "SELECT standing_promotions FROM session WHERE host='codex' AND session_id='s1'"), 0);
}

#[test]
fn nothing_refunds_a_rate_slot_and_a_removed_last_standing_decision_keeps_the_counts() {
    let day = policy::DAY;
    let s = Settings { standing_per_project_window: 1, standing_per_session: Cap::Limit(1), ..Settings::default() };
    let p = strong("s1");
    let mut d = db();
    sessions(&d.conn);
    let id = stand(&mut d, "a", &s);
    let gone = policy::forget_as(&mut d.conn, "p", Target::Id(id), Trust::Agent, None, &guard(&p, 1, "active"), &s, T0 + 2).unwrap();
    assert!(matches!(gone, ForgetOutcome::Done { .. }));
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE standing=1 AND state='active'"), 0, "the last live standing decision is gone");
    // purge removes the rows for good; the entry events and the session's count are held
    assert!(policy::purge(&mut d.conn, "p", Target::Id(id), &s, T0 + 3).unwrap().is_some());
    assert_eq!(n(&d.conn, "SELECT count(*) FROM memory WHERE kind='decision'"), 0);
    assert_eq!((kinds(&d.conn), n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'")), (vec!["added".to_string(), "retired".to_string()], 1));
    // another topic from another session: the free live count does not help, the window still holds the day's entry
    let q = strong("s2");
    let (b, _) = written(promote(&mut d.conn, "s2", "b", &q, T0 + 4, &s));
    assert_eq!(reason(&d.conn, b, T0 + 4, &s).as_deref(), Some("limit_window"));
    // the same session, the day after: the window frees, the session cap (one promotion for life) still holds
    walk(&d.conn, T0 + 1 + day);
    let (c, _) = written(promote(&mut d.conn, "s1", "c", &p, T0 + 1 + day, &s));
    assert_eq!(reason(&d.conn, c, T0 + 1 + day, &s).as_deref(), Some("limit_session"));
    let (e, _) = written(promote(&mut d.conn, "s2", "e", &q, T0 + 1 + day, &s));
    assert!(row(&d.conn, e).standing);
    // a pruned session row resets only its own counter
    assert_eq!(n(&d.conn, "SELECT standing_promotions FROM session WHERE session_id='s1'"), 1);
}

/// Two writers, one topic, one shared database file: each iteration races an edit and a retire (or two retires) on the same pair.
#[test]
fn edit_and_retire_races_end_in_exactly_one_consistent_state() {
    const ROUNDS: usize = 12;
    let dir = TempDir::new("race");
    let path = dir.path().join("m.db");
    let s = Settings { standing_per_project: 100, standing_per_project_window: 1000, ..Settings::default() };
    {
        let c = membaton::db::open(&path).unwrap();
        policy::clock(&c, T0).unwrap();
        sessions(&c);
    }
    let p = strong("s1");
    let mut c = membaton::db::open(&path).unwrap();
    for r in 0..ROUNDS {
        written(promote(&mut c, "s1", &format!("t{r}"), &p, T0 + 1, &s));
    }
    let barrier = std::sync::Barrier::new(2);
    let results: Vec<(String, String)> = std::thread::scope(|sc| {
        let mut all = Vec::new();
        for r in 0..ROUNDS {
            let edit_vs_retire = r % 2 == 0;
            let (path, s, p, barrier) = (&path, &s, &p, &barrier);
            let topic = format!("t{r}");
            let hs: Vec<_> = (0..2)
                .map(|k| {
                    let topic = topic.clone();
                    sc.spawn(move || {
                        let mut c = membaton::db::open(path).unwrap();
                        barrier.wait();
                        let retire = !edit_vs_retire || k == 1;
                        loop {
                            let out = if retire {
                                match policy::retire_decision(&mut c, "p", Target::Topic(&topic), &guard(p, 1, "active"), s, T0 + 2) {
                                    Ok(o) => format!("{o:?}").split(['{', '(']).next().unwrap().trim().to_string(),
                                    Err(e) if e.to_string().contains("locked") => continue,
                                    Err(e) => panic!("{e}"),
                                }
                            } else {
                                match put(&mut c, "s1", &W { rev: Some(1), state: Some("active"), proof: Some(p), body: "edit", ..w(&topic) }, T0 + 2, s) {
                                    o @ (Outcome::Written { .. } | Outcome::Stale { .. }) => format!("{o:?}").split(['{', '(']).next().unwrap().trim().to_string(),
                                    o => panic!("{o:?}"),
                                }
                            };
                            return (topic.clone(), out);
                        }
                    })
                })
                .collect();
            all.extend(hs.into_iter().map(|h| h.join().unwrap()));
        }
        all
    });
    for r in 0..ROUNDS {
        let topic = format!("t{r}");
        let mine: Vec<&str> = results.iter().filter(|(t, _)| *t == topic).map(|(_, o)| o.as_str()).collect();
        let rows = n(&c, &format!("SELECT count(*) FROM memory WHERE topic_key='{topic}'"));
        let active = n(&c, &format!("SELECT count(*) FROM memory WHERE topic_key='{topic}' AND state='active'"));
        let retired = n(&c, &format!("SELECT count(*) FROM memory WHERE topic_key='{topic}' AND decision_retired=1"));
        let retire_events = n(&c, &format!("SELECT count(*) FROM standing_event e JOIN memory m ON m.id=e.memory_id WHERE m.topic_key='{topic}' AND e.kind='retired'"));
        if r % 2 == 1 {
            // two retires: one wins, the other finds nothing live
            assert_eq!(mine.iter().filter(|o| **o == "Retired").count(), 1, "{topic}: {mine:?}");
            assert_eq!(mine.iter().filter(|o| **o == "NotFound").count(), 1, "{topic}: {mine:?}");
            assert_eq!((rows, active, retired, retire_events), (1, 0, 1, 1), "{topic}");
        } else {
            // an edit and a retire: the second to commit sees the first's pair gone
            let edited = mine.contains(&"Written");
            let retired_ok = mine.contains(&"Retired");
            assert!(edited || retired_ok, "{topic}: {mine:?}");
            if edited && !retired_ok {
                assert_eq!((rows, active, retired), (2, 1, 0), "{topic}: the retire was refused as {mine:?}");
            } else if retired_ok && !edited {
                assert_eq!((rows, active, retired), (1, 0, 1), "{topic}");
            } else {
                // the retire came first and the edit then restored a retired head: it needed the pair "retired", so it cannot be both
                panic!("{topic}: both succeeded on one pair: {mine:?}");
            }
            assert!(mine.iter().all(|o| ["Written", "Stale", "Retired", "NotFound"].contains(o)), "{mine:?}");
            assert_eq!(retire_events as usize, usize::from(retired_ok));
        }
    }
}

#[test]
fn a_proof_of_a_claude_session_that_lost_the_binding_is_unbound() {
    let mut d = db();
    claude_session_at(&d.conn, "a", 10);
    let s = Settings::default();
    let pa = claude_proof("a", 'a');
    let (id, _) = written(put_claude(&mut d.conn, "a", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&pa), ..w("rule") }, T0 + 1, &s));
    assert!(row(&d.conn, id).standing, "the bound session of its process promotes");
    // /clear in the same process: session b registers with a later hook sequence; a's row, path and process pair stay as they were
    claude_session_at(&d.conn, "b", 11);
    let (x, _) = written(put_claude(&mut d.conn, "a", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&pa), ..w("fresh") }, T0 + 2, &s));
    assert_eq!((row(&d.conn, x).standing, reason(&d.conn, x, T0 + 2, &s).as_deref()), (false, Some("unbound")), "promotion");
    let edit = W { rev: Some(1), state: Some("active"), proof: Some(&pa), body: "changed", ..w("rule") };
    match put_claude(&mut d.conn, "a", &edit, T0 + 2, &s) {
        Outcome::Rejected(m) => assert!(m.contains("unbound"), "{m}"),
        o => panic!("change: {o:?}"),
    }
    let g = Guard { host: "claude", session: Some("a"), revision: Some(1), state: Some("active"), proof: Some(&pa) };
    match policy::retire_decision(&mut d.conn, "p", Target::Id(id), &g, &s, T0 + 2).unwrap() {
        DecisionRetire::Refused(m) => assert!(m.contains("unbound"), "{m}"),
        o => panic!("retire: {o:?}"),
    }
    match policy::forget_as(&mut d.conn, "p", Target::Id(id), Trust::Agent, None, &g, &s, T0 + 2).unwrap() {
        ForgetOutcome::NotAllowed(m) => assert!(m.contains("unbound"), "{m}"),
        o => panic!("forget: {o:?}"),
    }
    assert_eq!((row(&d.conn, id).state.as_str(), n(&d.conn, "SELECT count(*) FROM memory WHERE topic_key='rule'")), ("active", 1));
    // b itself is the bound session and may use its own proof
    let pb = claude_proof("b", 'b');
    assert!(matches!(put_claude(&mut d.conn, "b", &W { proof: Some(&pb), ..edit_(&edit) }, T0 + 3, &s), Outcome::Rejected(_)), "b has no pair: still refused, but not as unbound");
    let (ok, _) = written(put_claude(&mut d.conn, "b", &W { rev: Some(1), state: Some("active"), proof: Some(&pb), body: "by b", ..w("rule") }, T0 + 3, &s));
    assert!(row(&d.conn, ok).standing);
    // an ordinary follow-up hook of a refreshes only its hook sequence: it is the bound session again
    d.conn.execute("UPDATE session SET hook_seq=12 WHERE session_id='a'", []).unwrap();
    assert!(matches!(put_claude(&mut d.conn, "a", &W { rev: Some(2), state: Some("active"), proof: Some(&pa), body: "by a again", ..w("rule") }, T0 + 4, &s), Outcome::Written { .. }));
    // a Claude proof without the process pair cannot name a winner: unbound
    let nopid = Proof::Verified(Verified { chosen: false, strong: true, attest: "c".repeat(64), bound: Bound { host: Host::Claude, session: "a".into(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: "T-a".into(), cand: None } });
    let (y, _) = written(put_claude(&mut d.conn, "a", &W { rev: Some(0), state: Some("none"), standing: Some(true), proof: Some(&nopid), ..w("other") }, T0 + 5, &s));
    assert_eq!(reason(&d.conn, y, T0 + 5, &s).as_deref(), Some("unbound"));
}

#[test]
fn an_ordinary_retirement_keeps_its_deadline_through_forget_and_restore() {
    let hour = policy::HOUR;
    let s = Settings { retention_grace: std::time::Duration::from_secs(3600), ..Settings::default() };
    let loaded = Loaded { settings: s.clone(), errors: vec![], warnings: vec![] };
    let p = strong("s1");
    let t = T0 + 1;
    // retire at t, forget at t + 10 min, restore at t + 20 min: the deadline is still t + 1 h in every reader
    let mut d = db();
    sessions(&d.conn);
    let (id, _) = written(put(&mut d.conn, "s1", &w("rule"), t, &s));
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(id), &guard(&p, 1, "active"), &s, t).unwrap(), DecisionRetire::Retired { restore_until, .. } if restore_until == t + hour));
    walk(&d.conn, t + hour / 6);
    let ForgetOutcome::Done { root_id, .. } = common::forget_confirmed(&mut d.conn, "p", Target::Id(id), Trust::User, &s, t + hour / 6).unwrap() else { panic!("forgotten") };
    walk(&d.conn, t + hour / 3);
    assert!(matches!(policy::restore(&mut d.conn, "p", root_id, &s, t + hour / 3).unwrap(), RestoreOutcome::Restored(_)));
    let r = row(&d.conn, id);
    assert_eq!((r.state.as_str(), r.retired_ms, r.decision_retired), ("superseded", Some(t), true), "the retirement time is not moved");
    let list = |d: &Db, at: i64| policy::list_page(&d.conn, "p", true, at, None, 50, &s).unwrap().1.into_iter().find(|r| r.id == id).and_then(|r| r.restorable_until);
    walk(&d.conn, t + hour - 1);
    assert_eq!(list(&d, t + hour - 1), Some(t + hour));
    let v = policy::get_view(&d.conn, "p", id, t + hour - 1, &s).unwrap().unwrap().2.unwrap();
    assert_eq!((v.state, v.until, v.current_state), ("retired", Some(t + hour), "retired"));
    policy::prune(&mut d.conn, &loaded, t + hour - 1, false).unwrap();
    assert!(exists(&d.conn, id), "one millisecond before the deadline");
    walk(&d.conn, t + hour);
    assert!(policy::get_view(&d.conn, "p", id, t + hour, &s).unwrap().is_none());
    assert_eq!(list(&d, t + hour), Some(t + hour), "the list still shows the row until prune, with the same deadline the view ended at");
    policy::prune(&mut d.conn, &loaded, t + hour, false).unwrap();
    assert!(!exists(&d.conn, id), "prune deletes at the same deadline");
    // a forgotten row waits for the forget grace, whatever its retirement time was
    let mut d = db();
    sessions(&d.conn);
    let (id, _) = written(put(&mut d.conn, "s1", &w("rule"), t, &s));
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(id), &guard(&p, 1, "active"), &s, t).unwrap(), DecisionRetire::Retired { .. }));
    walk(&d.conn, t + hour / 6);
    assert!(matches!(common::forget_confirmed(&mut d.conn, "p", Target::Id(id), Trust::User, &s, t + hour / 6).unwrap(), ForgetOutcome::Done { .. }));
    walk(&d.conn, t + hour);
    policy::prune(&mut d.conn, &loaded, t + hour, false).unwrap();
    assert!(exists(&d.conn, id), "forgotten: the forget grace (to t + 70 min) governs");
    walk(&d.conn, t + hour / 6 + hour);
    policy::prune(&mut d.conn, &loaded, t + hour / 6 + hour, false).unwrap();
    assert!(!exists(&d.conn, id));
}

#[test]
fn an_observed_head_is_bound_to_its_row_not_only_to_its_number() {
    let s = repeat_settings();
    let day = policy::DAY;
    let p = strong("s2");
    // (a) the observed head is pruned and another write takes its revision number: same pair, another row
    let mut d = db();
    sessions(&d.conn);
    written(vote(&mut d, "s1", T0 + 1, &s));
    walk(&d.conn, T0 + 1 + day);
    let (b, _) = written(put(&mut d.conn, "s3", &W { proof: Some(&proof("s3", false, 'w')), ..w("rule") }, T0 + 1 + day, &s));
    let observed = policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 1 + day, &s).unwrap();
    d.conn.execute("DELETE FROM memory WHERE id=?1", [b]).unwrap();
    let (c, rev) = written(put(&mut d.conn, "s3", &W { body: "taken over", ..w("rule") }, T0 + 1 + day, &s));
    assert_eq!(rev, 2, "the number is taken again");
    assert_ne!(b, c);
    let before = (n(&d.conn, "SELECT count(*) FROM memory"), n(&d.conn, "SELECT count(*) FROM decision_attest"), n(&d.conn, "SELECT count(*) FROM standing_event"));
    let out = put(&mut d.conn, "s2", &W { proof: Some(&p), observed, ..w("rule") }, T0 + 1 + day, &s);
    assert_eq!(out, Outcome::Stale { current_revision: 2, current_state: "active" }, "the head is not the row that was observed");
    assert_eq!(before, (n(&d.conn, "SELECT count(*) FROM memory"), n(&d.conn, "SELECT count(*) FROM decision_attest"), n(&d.conn, "SELECT count(*) FROM standing_event")));
    let fresh = policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 1 + day, &s).unwrap();
    assert!(matches!(put(&mut d.conn, "s2", &W { proof: Some(&p), observed: fresh, ..w("rule") }, T0 + 1 + day, &s), Outcome::Written { .. }));
    // (b) forget and restore bring the same row back: the observation still holds
    let mut d = db();
    sessions(&d.conn);
    written(vote(&mut d, "s1", T0 + 1, &s));
    walk(&d.conn, T0 + 1 + day);
    let (b, _) = written(put(&mut d.conn, "s3", &W { proof: Some(&proof("s3", false, 'w')), ..w("rule") }, T0 + 1 + day, &s));
    let observed = policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 1 + day, &s).unwrap();
    let ForgetOutcome::Done { root_id, .. } = common::forget_confirmed(&mut d.conn, "p", Target::Id(b), Trust::User, &s, T0 + 1 + day + 1).unwrap() else { panic!("forgotten") };
    assert!(matches!(policy::restore(&mut d.conn, "p", root_id, &s, T0 + 1 + day + 2).unwrap(), RestoreOutcome::Restored(_)));
    assert_eq!(policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 1 + day + 2, &s).unwrap(), observed, "the same head again");
    assert!(matches!(put(&mut d.conn, "s2", &W { proof: Some(&p), observed, ..w("rule") }, T0 + 1 + day + 3, &s), Outcome::Written { .. }));
    // (c) forget, and a new row for the topic after the tombstone is gone, is another row with the same number
    let mut d = db();
    sessions(&d.conn);
    written(vote(&mut d, "s1", T0 + 1, &s));
    walk(&d.conn, T0 + 1 + day);
    let (b, _) = written(put(&mut d.conn, "s3", &W { proof: Some(&proof("s3", false, 'w')), ..w("rule") }, T0 + 1 + day, &s));
    let observed = policy::observed_item(&d.conn, "p", None, Some("rule"), T0 + 1 + day, &s).unwrap();
    d.conn.execute("UPDATE memory SET state='forgotten', forgotten_from='active', state_changed_ms=?2 WHERE id=?1", rusqlite::params![b, T0 + 1 + day + 1]).unwrap();
    let (c, rev) = written(put(&mut d.conn, "s3", &W { body: "new row", ..w("rule") }, T0 + 1 + day + 2, &s));
    assert_eq!((rev, c == b), (2, false));
    let out = put(&mut d.conn, "s2", &W { proof: Some(&p), observed, ..w("rule") }, T0 + 1 + day + 3, &s);
    assert_eq!(out, Outcome::Stale { current_revision: 2, current_state: "active" });
}

#[test]
fn a_hidden_retirement_marker_is_cleared_when_the_topic_gets_a_new_row() {
    let hour = policy::HOUR;
    let short = Settings { retention_grace: std::time::Duration::from_secs(3600), ..Settings::default() };
    let long = Settings { retention_grace: std::time::Duration::from_secs(400 * 24 * 3600), ..Settings::default() };
    let p = strong("s1");
    let mut d = db();
    sessions(&d.conn);
    let t = T0 + 1;
    let (a, _) = written(put(&mut d.conn, "s1", &w("rule"), t, &short));
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(a), &guard(&p, 1, "active"), &short, t).unwrap(), DecisionRetire::Retired { .. }));
    // past its grace, before any prune: hidden, so the topic is empty and the next write is revision 2
    walk(&d.conn, t + 2 * hour);
    assert_eq!(policy::observed_item(&d.conn, "p", None, Some("rule"), t + 2 * hour, &short).unwrap(), Some((0, "none", None)));
    let (b, rev) = written(put(&mut d.conn, "s1", &W { body: "second", ..w("rule") }, t + 2 * hour, &short));
    assert_eq!(rev, 2);
    let markers = |d: &Db| n(&d.conn, "SELECT count(*) FROM memory WHERE topic_key='rule' AND decision_retired=1");
    assert_eq!(markers(&d), 0, "the hidden marker went with the replacement");
    assert_eq!(row(&d.conn, a).retired_ms, Some(t), "its departure time is as it was");
    // retire the replacement, then a longer grace or a pruned successor must not bring the first row back
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(b), &guard(&p, 2, "active"), &short, t + 2 * hour).unwrap(), DecisionRetire::Retired { .. }));
    assert_eq!(markers(&d), 1, "one retired head");
    assert_eq!(policy::observed_item(&d.conn, "p", None, Some("rule"), t + 2 * hour, &long).unwrap(), Some((2, "retired", Some(b))));
    assert!(policy::get_view(&d.conn, "p", a, t + 2 * hour, &long).unwrap().is_none(), "the old row is history, not a head");
    d.conn.execute("DELETE FROM memory WHERE id=?1", [b]).unwrap();
    assert_eq!(policy::observed_item(&d.conn, "p", None, Some("rule"), t + 2 * hour, &long).unwrap(), Some((0, "none", None)), "no old head comes back");
    assert!(policy::get_view(&d.conn, "p", a, t + 2 * hour, &long).unwrap().is_none());
    // and the next number still counts on from what is retained
    let (_, rev) = written(put(&mut d.conn, "s1", &W { body: "third", ..w("rule") }, t + 2 * hour, &long));
    assert_eq!(rev, 2);
}

/// Everything an agent's repeated forget could renew or change: every memory row's lifecycle fields, the tombstones with both times, the
/// standing events, attestations and the rate counters.
fn lifecycle(c: &Connection) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT json_array(id, kind, state, forgotten_from, forget_root_id, state_changed_ms, retired_ms, decision_retired, expires_ms, revision) FROM memory ORDER BY id",
        "SELECT json_array(key_type, key, at_ms, until_ms) FROM tombstone ORDER BY key_type, key",
        "SELECT json_array(seq, kind, at_ms, memory_id) FROM standing_event ORDER BY seq",
        "SELECT json_array(memory_id, session_sha, first_ms) FROM decision_attest ORDER BY memory_id, session_sha",
        "SELECT json_array(session_id, standing_promotions) FROM session ORDER BY session_id",
    ] {
        out.extend(c.prepare(sql).unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap));
    }
    out
}

/// F4-I01 (review p4-review.md): a forgotten row keeps its retirement marker and time so a restore can bring the original deadline back,
/// but that preserved marker is no basis for an agent to target the topic again. By id and by topic the repeated request is not found,
/// whatever the confirmation, and nothing is renewed: no row, tombstone, event, vote or counter changes, including after a restart.
#[test]
fn a_forgotten_retirement_is_no_agent_target_again_by_id_or_topic_and_renews_nothing() {
    let hour = policy::HOUR;
    let s = Settings { retention_grace: std::time::Duration::from_secs(3600), ..Settings::default() };
    let loaded = Loaded { settings: s.clone(), errors: vec![], warnings: vec![] };
    let p = strong("s1");
    let t = T0 + 1;
    let mut d = db();
    sessions(&d.conn);
    let forget = |c: &mut Connection, target: Target, confirm: Option<&str>, guard: &Guard, at: i64| policy::forget_as(c, "p", target, Trust::Agent, confirm, guard, &s, at).unwrap();
    // an ordinary decision with an event id, a dependent checkpoint written while it was live, and the retirement with the user's words
    let (id, _) = written(put(&mut d.conn, "s1", &W { event: Some("ev-d"), ..w("rule") }, t, &s));
    let c_id = seed_cp(&d.conn, "s1", "depends on the rule", &[id], t + 1);
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(id), &guard(&p, 1, "active"), &s, t + 2).unwrap(), DecisionRetire::Retired { restore_until, .. } if restore_until == t + 2 + hour));
    // the dependent is forgotten on its own first, so the decision's forget has nothing outside its chain and needs no plan
    let ForgetOutcome::Done { root_id: c_root, .. } = forget(&mut d.conn, Target::Id(c_id), None, &Guard::default(), t + 3) else { panic!("the dependent is forgotten") };
    // the first forget of a retired decision inside its grace is a success, by the topic
    walk(&d.conn, t + hour / 6);
    let forgot_at = t + hour / 6;
    let ForgetOutcome::Done { root_id, forgotten, .. } = forget(&mut d.conn, Target::Topic("rule"), None, &Guard::default(), forgot_at) else { panic!("the retired decision is forgotten once") };
    assert_eq!(forgotten, vec![id]);
    let after_first = lifecycle(&d.conn);
    let r = row(&d.conn, id);
    assert_eq!((r.state.as_str(), r.retired_ms, r.decision_retired, r.forget_root_id), ("forgotten", Some(t + 2), true, Some(root_id)), "the marker and the time stay for a restore");
    let tomb = |c: &Connection| -> Vec<(String, i64, i64)> {
        c.prepare("SELECT key_type, at_ms, until_ms FROM tombstone ORDER BY key_type, key").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    };
    let first_tombs = tomb(&d.conn);
    assert!(first_tombs.iter().any(|x| x.0 == "topic" && x.1 == forgot_at && x.2 == forgot_at + hour), "{first_tombs:?}");
    // the same request again, inside the original retirement grace (to t + 2 + 1 h) and the forget grace: by id and by topic, with and
    // without a token. The clock is walked step by step and the dependent's own grace (it was forgotten at t + 3, so it ends at t + 3 + 1 h)
    // is kept in mind: the high water never passes it before the dependent is restored.
    let repeat = |d: &mut Db, at: i64, expect: &[String]| {
        walk(&d.conn, at);
        for target in [Target::Id(id), Target::Topic("rule")] {
            assert_eq!(forget(&mut d.conn, target, None, &Guard::default(), at), ForgetOutcome::NotFound, "{target:?} at {at}");
            assert_eq!(forget(&mut d.conn, target, Some("0000000000000000"), &Guard::default(), at), ForgetOutcome::NotFound, "a token changes nothing: {target:?} at {at}");
        }
        assert_eq!(lifecycle(&d.conn), expect, "nothing was renewed at {at}");
    };
    repeat(&mut d, t + hour / 3, &after_first);
    repeat(&mut d, t + hour - 1, &after_first);
    // restart: the same file, a new connection
    let path = d.conn.path().map(std::path::PathBuf::from).unwrap();
    drop(d.conn);
    d.conn = membaton::db::open(&path).unwrap();
    repeat(&mut d, t + hour - 1, &after_first);
    // the dependent returns by its own root while the decision stays forgotten and the original retirement is still within its grace:
    // the topic is still no target, no plan, nothing hidden again
    assert!(matches!(policy::restore(&mut d.conn, "p", c_root, &s, t + hour - 1).unwrap(), RestoreOutcome::Restored(ids) if ids == vec![c_id]));
    let with_dependent = lifecycle(&d.conn);
    for confirm in [None, Some("0000000000000000")] {
        assert_eq!(forget(&mut d.conn, Target::Topic("rule"), confirm, &Guard::default(), t + hour - 1), ForgetOutcome::NotFound, "no plan for a forgotten chain");
    }
    assert_eq!(row(&d.conn, c_id).state, "active", "the dependent is not forgotten again");
    assert_eq!(lifecycle(&d.conn), with_dependent);
    assert_eq!(tomb(&d.conn), first_tombs, "no tombstone was extended");
    // after the original retirement deadline (t + 2 + 1 h) the forget grace still governs, and the answer is the same
    repeat(&mut d, t + 2 + hour + 1, &with_dependent);
    assert_eq!(tomb(&d.conn), first_tombs);
    // the forget grace governs the row: gone at its end, not before and not later
    walk(&d.conn, forgot_at + hour - 1);
    policy::prune(&mut d.conn, &loaded, forgot_at + hour - 1, false).unwrap();
    assert!(exists(&d.conn, id), "one millisecond before the forget grace ends");
    walk(&d.conn, forgot_at + hour);
    policy::prune(&mut d.conn, &loaded, forgot_at + hour, false).unwrap();
    assert!(!exists(&d.conn, id), "deleted when the forget grace ends");
    assert!(exists(&d.conn, c_id), "the restored dependent stays");
    // controls: a verified retired head that was never forgotten is still forgotten by an agent through its topic, once
    let mut e = db();
    sessions(&e.conn);
    let (e_id, _) = written(put(&mut e.conn, "s1", &w("other"), t, &s));
    assert!(matches!(policy::retire_decision(&mut e.conn, "p", Target::Id(e_id), &guard(&p, 1, "active"), &s, t).unwrap(), DecisionRetire::Retired { .. }));
    let e_forgot = t + hour / 6;
    walk(&e.conn, e_forgot);
    assert!(matches!(forget(&mut e.conn, Target::Topic("other"), None, &Guard::default(), e_forgot), ForgetOutcome::Done { .. }));
    assert_eq!(forget(&mut e.conn, Target::Topic("other"), None, &Guard::default(), e_forgot + 1), ForgetOutcome::NotFound);
    // a fresh agent write while the topic tombstone is live stays blocked: the guard is not what this fix touches
    match put(&mut e.conn, "s1", &w("other"), e_forgot + 2, &s) {
        Outcome::Rejected(m) => assert_eq!(m, policy::FORGOTTEN_TOPIC),
        o => panic!("{o:?}"),
    }
    // once the tombstone has expired a new head is written, and then the topic is a target as ever, whatever forgotten history sits under it
    walk(&e.conn, e_forgot + hour + 1);
    let (live, _) = written(put(&mut e.conn, "s1", &w("other"), e_forgot + hour + 1, &s));
    assert!(matches!(forget(&mut e.conn, Target::Topic("other"), None, &Guard::default(), e_forgot + hour + 2), ForgetOutcome::Done { forgotten, .. } if forgotten == vec![live]));
}

/// The same for a chain with standing history: the verified words and the pair do not reopen a forgotten chain either, and no standing
/// event, rate entry or held count follows.
#[test]
fn a_forgotten_standing_chain_is_no_target_again_even_with_the_words_and_the_current_pair() {
    let hour = policy::HOUR;
    let s = Settings { retention_standing_grace: std::time::Duration::from_secs(3600), ..Settings::default() };
    let p = strong("s1");
    let mut d = db();
    sessions(&d.conn);
    let id = stand(&mut d, "rule", &s);
    assert!(matches!(policy::retire_decision(&mut d.conn, "p", Target::Id(id), &guard(&p, 1, "active"), &s, T0 + 2).unwrap(), DecisionRetire::Retired { .. }));
    let ask = |d: &mut Db, target: Target, g: &Guard, at: i64| policy::forget_as(&mut d.conn, "p", target, Trust::Agent, None, g, &s, at).unwrap();
    assert!(matches!(ask(&mut d, Target::Topic("rule"), &guard(&p, 1, "retired"), T0 + 3), ForgetOutcome::Done { .. }), "the first forget, with the words and the pair of the retired head");
    let after_first = lifecycle(&d.conn);
    let kinds_first = kinds(&d.conn);
    walk(&d.conn, T0 + hour / 2);
    for g in [guard(&p, 1, "retired"), guard(&p, 0, "none"), Guard::default()] {
        for target in [Target::Id(id), Target::Topic("rule")] {
            assert_eq!(ask(&mut d, target, &g, T0 + hour / 2), ForgetOutcome::NotFound, "{target:?}");
        }
    }
    assert_eq!(lifecycle(&d.conn), after_first);
    assert_eq!(kinds(&d.conn), kinds_first, "no standing event followed");
}

// ---- the evidence-to-writer path with real synthetic transcripts (A5-01, renewal, repeats, replay) ----

const PHRASE: &str = "keep the report order stable";

/// A synthetic Codex rollout of one conversation (its first line names the session and originator), one completed user message per text.
/// The session row is bound to it; the returned path is what a proof must name.
fn typed_session(c: &Connection, dir: &std::path::Path, sid: &str, originator: &str, texts: &[&str]) -> String {
    use std::io::Write;
    let path = dir.join(format!("{sid}.jsonl"));
    let mut f = std::fs::File::create(&path).unwrap();
    writeln!(f, "{}", json!({"type": "session_meta", "payload": {"id": sid, "originator": originator}})).unwrap();
    for t in texts {
        let item = json!({"type": "UserMessage", "content": [{"type": "text", "text": t}]});
        writeln!(f, "{}", json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}})).unwrap();
    }
    let path = path.to_string_lossy().into_owned();
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path)
         VALUES ('codex', ?1, 'w', 'p', 'x', 0, 0, 0, 0, ?2)",
        rusqlite::params![sid, path],
    )
    .unwrap();
    path
}

/// The daemon's own check of a quote against a session's transcript.
fn checked(sid: &str, path: &str, quote: &str, max: usize) -> Proof {
    membaton::evidence::verify(Bound { host: Host::Codex, session: sid.into(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: path.into(), cand: None }, quote, max, None)
}

fn kind_of(p: &Proof) -> String {
    match p {
        Proof::Verified(v) if v.strong => "strong".into(),
        Proof::Verified(_) => "weak".into(),
        Proof::Failed(c) => (*c).into(),
    }
}

/// One decision write of the evidence-path tests; `pw` gives the plain case and struct update the rest.
struct Pw<'a> {
    sid: &'a str,
    topic: &'a str,
    body: &'a str,
    evidence: Option<&'a serde_json::Value>,
    event: Option<&'a str>,
    proof: Option<&'a Proof>,
    head: char,
    at: i64,
}

fn pw<'a>(sid: &'a str, topic: &'a str, body: &'a str, at: i64) -> Pw<'a> {
    Pw { sid, topic, body, evidence: None, event: None, proof: None, head: 'a', at }
}

fn put_with(c: &mut Connection, x: &Pw, s: &Settings) -> Outcome {
    let Pw { sid, topic, body, evidence, event, proof, head, at } = *x;
    let g = gs("main", Some(head));
    let o = origin(Trust::Agent, sid, &g);
    let d = DecisionInput { topic_key: topic, title: "Rule", body, evidence, expected_revision: None, event_id: event };
    policy::write_decision_as(c, &o, &d, &Intent { standing: None, expected_state: None, proof, observed: None }, s, at).unwrap()
}

/// Spec 4: a verified quote on a live ordinary decision renews its verification within the 365-day limit - whatever the source (an
/// input at the limit, one scalar over it, a non-interactive origin); a failed quote, no quote and an unchanged HEAD do not; a moved HEAD
/// does. Every proof here is made by the daemon's check of a transcript, not built by hand.
#[test]
fn ordinary_renewal_by_a_verified_quote_follows_the_365_day_ceiling_from_every_kind_of_source() {
    let day = policy::DAY;
    let limit = 100usize;
    let s = Settings { retention_decision: std::time::Duration::from_secs(100 * 86_400), standing_quote_text_max: limit as u32, ..Settings::default() };
    let mut d = db();
    let dir = TempDir::new("renew");
    let over = format!("{PHRASE}{}", "x".repeat(limit + 1 - PHRASE.chars().count()));
    let at_limit = format!("{PHRASE}{}", "x".repeat(limit - PHRASE.chars().count()));
    let (p1, p2, p3, p4) = (
        typed_session(&d.conn, dir.path(), "s1", "codex-tui", &[&at_limit]),
        typed_session(&d.conn, dir.path(), "s2", "codex-tui", &[&over]),
        typed_session(&d.conn, dir.path(), "s3", "codex_exec", &[PHRASE]),
        typed_session(&d.conn, dir.path(), "s4", "codex-tui", &["something else entirely"]),
    );
    let strong_p = checked("s1", &p1, PHRASE, limit);
    let over_p = checked("s2", &p2, PHRASE, limit);
    let exec_p = checked("s3", &p3, PHRASE, limit);
    let failed_p = checked("s4", &p4, PHRASE, limit);
    assert_eq!([kind_of(&strong_p), kind_of(&over_p), kind_of(&exec_p), kind_of(&failed_p)], ["strong", "weak", "weak", "not_found"], "the same words: at the limit, one scalar over, non-interactive, absent");
    let t0 = T0 + 1;
    let at = |days: i64| t0 + days * day;
    let state = |c: &Connection, id: i64| {
        let r = row(c, id);
        (r.verified_ms, r.expires_ms, r.chain_created_ms, r.state)
    };
    let (id, _) = written(put_with(&mut d.conn, &pw("s1", "rule", "body", t0), &s));
    assert_eq!(state(&d.conn, id), (t0, at(100), t0, "active".into()));
    let step = |d: &mut Db, who: &str, proof: Option<&Proof>, head: char, days: i64| -> i64 {
        walk(&d.conn, at(days));
        // the same words with nothing verified store nothing: the active row stays
        match put_with(&mut d.conn, &Pw { proof, head, ..pw(who, "rule", "body", at(days)) }, &s) {
            Outcome::Written { id, .. } | Outcome::Unchanged { id, .. } => id,
            other => panic!("expected a write, got {other:?}"),
        }
    };
    // no quote, and a quote that failed, leave the verification where it was (the same HEAD)
    let mut cur = step(&mut d, "s1", None, 'a', 10);
    assert_eq!(state(&d.conn, cur), (t0, at(100), t0, "active".into()), "no quote: not renewed");
    cur = step(&mut d, "s4", Some(&failed_p), 'a', 20);
    assert_eq!(state(&d.conn, cur), (t0, at(100), t0, "active".into()), "a failed quote: not renewed");
    // verified quotes renew, each by its own source kind
    cur = step(&mut d, "s2", Some(&over_p), 'a', 40);
    assert_eq!(state(&d.conn, cur), (at(40), at(140), t0, "active".into()), "one scalar over the limit still renews");
    cur = step(&mut d, "s3", Some(&exec_p), 'a', 90);
    assert_eq!(state(&d.conn, cur), (at(90), at(190), t0, "active".into()), "a non-interactive source still renews");
    cur = step(&mut d, "s1", Some(&strong_p), 'a', 180);
    assert_eq!(state(&d.conn, cur), (at(180), at(280), t0, "active".into()));
    // the ceiling: 365 days from the start of the chain, however late the renewal
    cur = step(&mut d, "s2", Some(&over_p), 'a', 270);
    assert_eq!(state(&d.conn, cur), (at(270), at(365), t0, "active".into()), "the 100 days would end at day 370: the ceiling holds");
    cur = step(&mut d, "s1", Some(&strong_p), 'a', 360);
    assert_eq!(state(&d.conn, cur), (at(360), at(365), t0, "active".into()), "renewed again, still the ceiling");
    // without a quote the verification stays, whether HEAD moved or not
    cur = step(&mut d, "s1", None, 'a', 362);
    assert_eq!(row(&d.conn, cur).verified_ms, at(360));
    cur = step(&mut d, "s1", None, 'b', 363);
    assert_eq!(state(&d.conn, cur), (at(360), at(365), t0, "active".into()), "a moved HEAD renews nothing");
    // at the ceiling the decision is gone; the next write starts a new chain
    walk(&d.conn, at(365));
    let (n, rev) = written(put_with(&mut d.conn, &Pw { proof: Some(&strong_p), ..pw("s1", "rule", "body", at(365)) }, &s));
    let r = row(&d.conn, n);
    assert_eq!((r.chain_created_ms, r.expires_ms, rev > 1), (at(365), at(465), true), "a new chain after the ceiling, the numbers go on");
}

/// Spec 5.2 (A5-01 / U105): repeat evidence follows the stored identity. An edit that changes only the evidence keeps the votes (and the
/// time each session first voted); a change of title or body resets them, and changing back does not bring them back.
#[test]
fn votes_survive_an_evidence_only_edit_and_a_content_change_resets_them_for_good() {
    let day = policy::DAY;
    let s = Settings { standing_repeat_sessions: 4, ..Settings::default() };
    let mut d = db();
    let dir = TempDir::new("votes");
    let proofs: Vec<(String, Proof)> = ["s1", "s2", "s3"]
        .iter()
        .map(|sid| {
            let path = typed_session(&d.conn, dir.path(), sid, "codex-tui", &[PHRASE]);
            (sid.to_string(), checked(sid, &path, PHRASE, 2000))
        })
        .collect();
    assert!(proofs.iter().all(|(_, p)| kind_of(p) == "strong"));
    let proof = |i: usize| &proofs[i].1;
    let votes = |c: &Connection| -> Vec<(i64, i64)> {
        c.prepare("SELECT a.memory_id, a.first_ms FROM decision_attest a ORDER BY a.first_ms, a.session_sha").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let (e1, e2) = (json!({"note": "first evidence"}), json!({"note": "second evidence"}));
    let t = T0 + 1;
    let (a, _) = written(put_with(&mut d.conn, &Pw { evidence: Some(&e1), proof: Some(proof(0)), ..pw("s1", "rule", "one body", t) }, &s));
    assert_eq!(votes(&d.conn), vec![(a, t)]);
    // another session, the same title and body, other evidence: identity is the same, so the first vote stays with its own time
    walk(&d.conn, t + day);
    let (b, _) = written(put_with(&mut d.conn, &Pw { evidence: Some(&e2), proof: Some(proof(1)), ..pw("s2", "rule", "one body", t + day) }, &s));
    assert_eq!(votes(&d.conn), vec![(b, t), (b, t + day)], "carried to the new revision with the first time, plus the new session");
    // the same session again with changed evidence adds nothing
    walk(&d.conn, t + 2 * day);
    let (c, _) = written(put_with(&mut d.conn, &Pw { evidence: Some(&e1), proof: Some(proof(1)), ..pw("s2", "rule", "one body", t + 2 * day) }, &s));
    assert_eq!(votes(&d.conn), vec![(c, t), (c, t + day)]);
    // a changed body: the set is reset, only the writer's own vote begins again
    walk(&d.conn, t + 3 * day);
    let (e, _) = written(put_with(&mut d.conn, &Pw { evidence: Some(&e1), proof: Some(proof(2)), ..pw("s3", "rule", "another body", t + 3 * day) }, &s));
    assert_eq!(votes(&d.conn), vec![(e, t + 3 * day)], "the earlier sessions are gone with the old text");
    // changing the text back does not recover them
    walk(&d.conn, t + 4 * day);
    let (f, _) = written(put_with(&mut d.conn, &Pw { evidence: Some(&e1), proof: Some(proof(0)), ..pw("s1", "rule", "one body", t + 4 * day) }, &s));
    assert_eq!(votes(&d.conn), vec![(f, t + 4 * day)], "reverting brings back nothing");
    assert_eq!(kinds(&d.conn), Vec::<String>::new(), "no promotion happened: three sessions of four");
}

/// A retransmission of a write that had no standing intent is answered from the first row: its stored hash is the one the released
/// contract computes (the sha256 of the JSON array decision, topic, title, body, evidence as text or null), checked here by computing
/// it again independently, not by two calls of the current code. A changed intent, either way, is another content.
#[test]
fn a_replay_with_an_omitted_intent_matches_the_baseline_payload_hash() {
    let s = Settings::default();
    let mut d = db();
    let dir = TempDir::new("replay");
    let path = typed_session(&d.conn, dir.path(), "s1", "codex-tui", &[PHRASE]);
    let strong_p = checked("s1", &path, PHRASE, 2000);
    for (event, evidence) in [("ev-plain", None), ("ev-evidence", Some(json!({"why": "because"})))] {
        let topic = if evidence.is_some() { "rule-e" } else { "rule" };
        let text = evidence.as_ref().map(|v| v.to_string());
        let (id, _) = written(put_with(&mut d.conn, &Pw { evidence: evidence.as_ref(), event: Some(event), ..pw("s1", topic, "body", T0 + 1) }, &s));
        let expected = membaton::scope::sha256_hex(json!(["decision", topic, "Rule", "body", text.as_deref()]).to_string().as_bytes());
        assert_eq!(row(&d.conn, id).payload_sha.as_deref(), Some(expected.as_str()), "{event}: the stored hash is the released contract's");
        // the retransmission: same content, no intent; with a quote and without; both are the first answer, nothing new is written
        let before = n(&d.conn, "SELECT count(*) FROM memory");
        for proof in [None, Some(&strong_p)] {
            match put_with(&mut d.conn, &Pw { evidence: evidence.as_ref(), event: Some(event), proof, ..pw("s1", topic, "body", T0 + 2) }, &s) {
                Outcome::Written { id: again, replayed, .. } => assert_eq!((again, replayed), (id, true), "{event}"),
                o => panic!("{o:?}"),
            }
        }
        assert_eq!(n(&d.conn, "SELECT count(*) FROM memory"), before);
        assert_eq!(n(&d.conn, "SELECT count(*) FROM decision_attest"), 0, "a replay is no vote");
        // an explicit intent is another content under the same event id
        let g = gs("main", Some('a'));
        let o = origin(Trust::Agent, "s1", &g);
        for standing in [true, false] {
            let dec = DecisionInput { topic_key: topic, title: "Rule", body: "body", evidence: evidence.as_ref(), expected_revision: None, event_id: Some(event) };
            let it = Intent { standing: Some(standing), expected_state: None, proof: None, observed: None };
            assert_eq!(policy::write_decision_as(&mut d.conn, &o, &dec, &it, &s, T0 + 3).unwrap(), Outcome::EventConflict, "{event} standing={standing}");
        }
    }
}

/// 0017 P5 display: the list and its restore flag for a genuinely demoted, then forgotten, chain with a cascaded checkpoint. The older standing
/// revision stays under the same forget root as the ordinary head, so \`restore\` refuses the whole root (any standing row under it); the flag
/// must follow the rows under the root, never the root's own row (which may be gone).
#[test]
fn the_list_flags_every_row_of_a_forget_root_that_holds_a_standing_row_even_after_a_demotion_and_a_pruned_root() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let id = stand(&mut d, "rule", &s);
    let p = strong("s1");
    // a genuine demotion with the verified quote and the pair: the standing revision departs, an ordinary head follows
    let (head, _) = written(put(&mut d.conn, "s1", &W { rev: Some(1), state: Some("active"), standing: Some(false), proof: Some(&p), body: "ordinary now", ..w("rule") }, T0 + 2, &s));
    assert!(!row(&d.conn, head).standing && row(&d.conn, id).standing, "setup: an ordinary head over an older standing revision");
    let child = seed_cp(&d.conn, "s1", "depends on the rule", &[head], T0 + 3);
    let other = written(put(&mut d.conn, "s1", &W { body: "x", ..w("plain") }, T0 + 3, &s)).0;
    // the topic has a standing past, so the CLI refuses it and an agent forgets it with the quote and the pair: the plan step, then the confirmation
    assert!(matches!(common::forget_confirmed(&mut d.conn, "p", Target::Topic("rule"), Trust::User, &s, T0 + 3), Ok(ForgetOutcome::NotAllowed(_))));
    let rev = row(&d.conn, head).revision;
    let ask = |d: &mut Db, confirm: Option<&str>, at: i64| policy::forget_as(&mut d.conn, "p", Target::Topic("rule"), Trust::Agent, confirm, &guard(&p, rev, "active"), &s, at).unwrap();
    let ForgetOutcome::Plan { token, others, .. } = ask(&mut d, None, T0 + 4) else { panic!("a plan") };
    assert_eq!(others, vec![child]);
    let out = ask(&mut d, Some(&token), T0 + 4);
    let ForgetOutcome::Done { root_id, forgotten, cascade, .. } = out else { panic!("{out:?}") };
    assert!(forgotten.contains(&head) && forgotten.contains(&id), "{forgotten:?}");
    assert_eq!(cascade.iter().map(|c| c.0).collect::<Vec<_>>(), vec![child]);
    let rows = |d: &Db, at: i64| policy::list_page(&d.conn, "p", true, at, None, 50, &s).unwrap().1;
    let by = |rs: &[policy::ListRow], i: i64| rs.iter().find(|r| r.id == i).map(|r| (r.state.clone(), r.root_standing));
    let before = rows(&d, T0 + 5);
    let under: i64 = d.conn.query_row("SELECT count(*) FROM memory WHERE forget_root_id = ?1 AND standing = 1", [root_id], |r| r.get(0)).unwrap();
    assert!(under >= 1, "an older standing revision is under the same root");
    assert_eq!(policy::restore(&mut d.conn, "p", root_id, &s, T0 + 5).unwrap(), RestoreOutcome::Standing, "the policy refuses the whole root");
    for i in [head, child, id] {
        assert_eq!(by(&before, i), Some(("forgotten".to_string(), true)), "row {i}");
    }
    assert_eq!(by(&before, other), Some(("active".to_string(), false)));
    // the root's own row is pruned away: the standing revision under the root still decides
    d.conn.execute("DELETE FROM memory WHERE id = ?1", [root_id]).unwrap();
    let after = rows(&d, T0 + 6);
    assert!(after.iter().filter(|r| r.state == "forgotten" && r.id != id).all(|r| r.root_standing), "{:?}", after.iter().map(|r| (r.id, r.root_standing)).collect::<Vec<_>>());
    assert_eq!(by(&after, id), Some(("forgotten".to_string(), true)));
    // and a forgotten chain with no standing row stays restorable
    let plain = written(put(&mut d.conn, "s1", &W { body: "y", ..w("ordinary") }, T0 + 7, &s)).0;
    let ForgetOutcome::Done { root_id: r2, .. } = common::forget_confirmed(&mut d.conn, "p", Target::Id(plain), Trust::User, &s, T0 + 8).unwrap() else { panic!("done") };
    assert_eq!(by(&rows(&d, T0 + 9), plain), Some(("forgotten".to_string(), false)));
    assert!(matches!(policy::restore(&mut d.conn, "p", r2, &s, T0 + 9).unwrap(), RestoreOutcome::Restored { .. }));
}

/// 0017 P6: a decision that only a checkpoint relies on (a reference, no source link) is forgotten by an agent with a verified quote and the
/// expected pair (table B, `policy::forget_as` with `Trust::Agent`): no plan step, no cascade, the checkpoint and its why stay as they were.
/// The CLI path (`Trust::User`) is refused for a standing chain (`STANDING_FORGET_CLI`); retire and purge are covered in tests/suite/summarizer.rs.
/// SYNTHETIC: the reference is written to the checkpoint's body by this test; the product writes it only from a summary.
#[test]
fn p6_a_decision_only_referenced_by_a_checkpoint_is_forgotten_by_an_agent_without_a_cascade_and_the_checkpoint_stays() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let id = stand(&mut d, "rule", &s);
    let cp_id = Legacy { why: "the original why of this work", ..Legacy::new("s1", "a goal", &[]) }.seed(&d.conn, T0 + 2);
    d.conn.execute("UPDATE memory SET body = json_set(body, '$.decisions', json(?2)) WHERE id = ?1", rusqlite::params![cp_id, format!("[{id}]")]).unwrap();
    assert_eq!(n(&d.conn, &format!("SELECT count(*) FROM memory_source WHERE memory_id = {cp_id}")), 0, "a reference is no source link");
    let relies = |d: &Db, at: i64| policy::get_view(&d.conn, "p", cp_id, at, &s).unwrap().unwrap().1.relies;
    assert_eq!(relies(&d, T0 + 3), vec![format!("#{id} Rule rule")], "live while the decision is");
    // the CLI never forgets a standing chain
    assert_eq!(common::forget_confirmed(&mut d.conn, "p", Target::Id(id), Trust::User, &s, T0 + 4).unwrap(), ForgetOutcome::NotAllowed(policy::STANDING_FORGET_CLI.into()));
    assert_eq!((row(&d.conn, id).state.as_str(), row(&d.conn, cp_id).state.as_str()), ("active", "active"));
    // an agent with the verified quote and the current pair forgets it at once: nothing depends on it
    let p = strong("s1");
    let out = policy::forget_as(&mut d.conn, "p", Target::Topic("rule"), Trust::Agent, None, &guard(&p, 1, "active"), &s, T0 + 5).unwrap();
    let ForgetOutcome::Done { forgotten, cascade, superseded, .. } = out else { panic!("done: {out:?}") };
    assert_eq!((forgotten, cascade, superseded), (vec![id], vec![], vec![]));
    assert_eq!(row(&d.conn, id).state, "forgotten", "the target is really forgotten");
    let cp_row = row(&d.conn, cp_id);
    assert_eq!(cp_row.state, "active", "the checkpoint is untouched");
    assert!(cp_row.body.contains("the original why of this work"));
    assert!(relies(&d, T0 + 6).is_empty(), "the reference is gone from the live view");
    assert_eq!(kinds(&d.conn), vec!["added", "retired"]);
}

/// A restore is refused while any active row of the chain or topic stands, one stored aside included: with two chains on a topic, the prune
/// that settles the older one would break the topic's one active item.
#[test]
fn a_restore_is_refused_beside_a_row_stored_aside_and_prune_still_runs() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    let g = gs("main", Some('a'));
    let p = strong("s1");
    let loaded = Loaded { settings: s.clone(), errors: vec![], warnings: vec![] };
    let forget = |c: &mut Connection, at: i64| match policy::forget(c, "p", Target::Topic("t"), Trust::User, None, &s, at).unwrap() {
        ForgetOutcome::Done { root_id, .. } => root_id,
        o => panic!("{o:?}"),
    };
    // confirmed by the user's words, then forgotten
    let (a0, rev) = written(put(&mut d.conn, "s1", &W { body: "first", proof: Some(&p), ..w("t") }, T0 + 1, &s));
    let first = forget(&mut d.conn, T0 + 2);
    // the user writes the topic again, a chain of its own, and forgets that one too
    let item = policy::ItemInput { kind: Some("fact"), topic_key: Some("t"), title: "Rule t", body: "second", ..policy::ItemInput::default() };
    written(policy::write_item(&mut d.conn, &origin(Trust::User, "cli", &g), &item, &Intent::default(), &s, T0 + 3).unwrap());
    let second = forget(&mut d.conn, T0 + 4);
    assert_eq!(policy::restore(&mut d.conn, "p", first, &s, T0 + 5).unwrap(), RestoreOutcome::Restored(vec![a0]));
    // an unverified write is stored beside the confirmed item, which the user's words then retire
    let (aside, _) = written(put(&mut d.conn, "s2", &W { body: "third", ..w("t") }, T0 + 6, &s));
    let retired = policy::retire_decision(&mut d.conn, "p", Target::Id(a0), &guard(&p, rev, "active"), &s, T0 + 7).unwrap();
    assert!(matches!(retired, DecisionRetire::Retired { .. }), "{retired:?}");
    assert_eq!(n(&d.conn, &format!("SELECT aside FROM memory WHERE id={aside}")), 1, "setup: the only active row is one stored aside");
    let back = policy::restore(&mut d.conn, "p", second, &s, T0 + 8).unwrap();
    // the retired row's grace passes
    walk(&d.conn, T0 + 7 + policy::ms(s.retention_grace));
    policy::prune(&mut d.conn, &loaded, T0 + 7 + policy::ms(s.retention_grace), false).unwrap_or_else(|e| panic!("restore gave {back:?}; prune: {e}"));
    assert!(matches!(back, RestoreOutcome::ActiveExists(_)), "{back:?}");
    assert!(!exists(&d.conn, a0));
    assert_eq!(n(&d.conn, &format!("SELECT aside FROM memory WHERE id={aside}")), 0, "it takes the topic's place");
}

/// A chain forgotten while it was in conflict comes back whole: both rows active, each naming the other.
#[test]
fn a_chain_forgotten_in_conflict_comes_back_with_both_rows() {
    let mut d = db();
    sessions(&d.conn);
    let s = Settings::default();
    // neither verified, the second writer never given the first: each names the other
    let (a, _) = written(put(&mut d.conn, "s1", &W { body: "first", ..w("t") }, T0 + 1, &s));
    let (b, _) = written(put(&mut d.conn, "s2", &W { body: "second", ..w("t") }, T0 + 2, &s));
    let other = |d: &Db, id: i64, at: i64| policy::item_meta(&d.conn, id, at).unwrap().conflicts_with;
    assert_eq!((other(&d, a, T0 + 2), other(&d, b, T0 + 2)), (Some(b), Some(a)), "setup");
    let ForgetOutcome::Done { root_id, .. } = policy::forget(&mut d.conn, "p", Target::Id(b), Trust::User, None, &s, T0 + 3).unwrap() else { panic!("done") };
    let RestoreOutcome::Restored(mut back) = policy::restore(&mut d.conn, "p", root_id, &s, T0 + 4).unwrap() else { panic!("restored") };
    back.sort_unstable();
    assert_eq!(back, vec![a, b]);
    assert_eq!((other(&d, a, T0 + 4), other(&d, b, T0 + 4)), (Some(b), Some(a)));
}

// ---- 0036 (U247): a chosen answer is no repeat evidence ----

#[test]
fn w36_a_chosen_answer_is_no_repeat_evidence() {
    use crate::evidence::{answered, asked, question};
    let t = TempDir::new("w36r");
    let s = repeat_settings();
    const LABEL: &str = "Break ties by the name column";
    const OWN: &str = "Always break ties by the creation date";
    let questions = vec![question("How should ties break?", &[LABEL], false)];
    for (answer, promotes) in [(LABEL, false), (OWN, true)] {
        let mut d = db();
        let mut standing = false;
        for (n, sid) in ["a", "b"].into_iter().enumerate() {
            let path = t.path().join(format!("{promotes}-{sid}.jsonl"));
            let recs = [asked(sid, "toolu_1", &questions), answered(sid, "toolu_1", &questions, json!({"How should ties break?": answer}))];
            std::fs::write(&path, recs.map(|r| format!("{r}\n")).concat()).unwrap();
            let path = path.to_string_lossy().into_owned();
            // one process at a time is bound: the later session is its latest
            claude_session_at(&d.conn, sid, n as i64 + 1);
            d.conn.execute("UPDATE session SET transcript_path=?2 WHERE session_id=?1", rusqlite::params![sid, path]).unwrap();
            let bound = Bound { host: Host::Claude, session: sid.into(), project: "p".into(), worktree: "w".into(), pid: Some(100), ctime: Some(7), path, cand: None };
            let p = membaton::evidence::verify(bound, answer, 2000, None);
            assert!(matches!(p, Proof::Verified(_)), "{answer}: {p:?}");
            let at = T0 + 1 + n as i64 * 2 * policy::DAY;
            walk(&d.conn, at);
            let out = put_claude(&mut d.conn, sid, &W { proof: Some(&p), ..w("ties") }, at, &s);
            if let Outcome::Written { id, .. } | Outcome::Unchanged { id, .. } = out {
                standing = row(&d.conn, id).standing;
            }
        }
        // the control promotes by repetition, which clears the set; the chosen answer collected no vote at all
        assert_eq!((standing, votes(&d.conn), kinds(&d.conn).len()), (promotes, 0, usize::from(promotes)), "{answer}");
    }
}
