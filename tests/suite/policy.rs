use crate::common;
use common::*;
use membaton::policy::{self, ForgetOutcome, Outcome, PruneOutcome, PurgeOutcome, RestoreOutcome, RetentionOutcome, RetentionPlan, Shift, Target, Trust};
use membaton::scope::GitState;
use membaton::settings::{Cap, Loaded, Settings};
use rusqlite::Connection;

fn st() -> Settings {
    Settings::default()
}

fn loaded(settings: Settings) -> Loaded {
    Loaded { settings, errors: vec![], warnings: vec![] }
}

fn agent_dec(c: &mut Connection, topic: &str, title: &str, git: &GitState, w: i64) -> Outcome {
    policy::write_decision(c, &origin(Trust::Agent, "s1", git), &dec(topic, title), &st(), w).unwrap()
}

/// A checkpoint row of the retired writer, as old data holds it: expiry `w + retention.checkpoint` of the settings it was written under.
fn agent_cp(c: &mut Connection, goal: &str, s: &Settings, w: i64) -> i64 {
    Legacy { expires_ms: Some(w + s.retention_checkpoint.as_millis() as i64), ..Legacy::new("s1", goal, &[]) }.seed(c, w)
}

fn forget(c: &mut Connection, t: Target, trust: Trust, w: i64) -> ForgetOutcome {
    forget_confirmed(c, "p", t, trust, &st(), w).unwrap()
}

fn state(c: &Connection, id: i64) -> String {
    row(c, id).state
}

// ---- Lifetime ----

#[test]
fn supersede_gives_revision_plus_one_and_a_new_seq() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (a, r1) = written(agent_dec(&mut d.conn, "auth", "use tokens", &g, T0));
    let (b, r2) = written(agent_dec(&mut d.conn, "auth", "use sessions", &g, T0 + H));
    assert_eq!((r1, r2), (1, 2));
    assert!(row(&d.conn, b).seq > row(&d.conn, a).seq);
    assert_eq!(state(&d.conn, a), "superseded");
    assert_eq!(row(&d.conn, a).state_changed_ms, Some(T0 + H));
    assert_eq!(state(&d.conn, b), "active");
}

#[test]
fn rewrite_without_reverification_keeps_expiry() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (a, _) = written(agent_dec(&mut d.conn, "auth", "v1", &g, T0));
    walk(&d.conn, T0 + 20 * D);
    let (b, _) = written(agent_dec(&mut d.conn, "auth", "v2", &g, T0 + 20 * D));
    let (ra, rb) = (row(&d.conn, a), row(&d.conn, b));
    assert_eq!(rb.verified_ms, ra.verified_ms);
    assert_eq!(rb.expires_ms, ra.expires_ms);
    assert_eq!(rb.expires_ms, T0 + 90 * D);
    // evidence from an agent does not extend expiry either
    let ev = serde_json::json!({"test": "cargo test passed"});
    let mut input = dec("auth", "v3");
    input.evidence = Some(&ev);
    let o = policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &input, &st(), T0 + 20 * D).unwrap();
    assert_eq!(row(&d.conn, written(o).0).expires_ms, T0 + 90 * D);
}

#[test]
fn decision_chain_has_a_365_day_absolute_limit() {
    let mut d = db();
    let mut last = 0;
    for (i, c) in ['a', 'b', 'c', 'd', 'e'].into_iter().enumerate() {
        let t = T0 + i as i64 * 80 * D;
        walk(&d.conn, t);
        // only a verified write renews, here the CLI's
        last = written(policy::write_decision(&mut d.conn, &origin(Trust::User, "cli", &gs("main", Some(c))), &dec("auth", "rule"), &st(), t).unwrap()).0;
    }
    let r = row(&d.conn, last);
    assert_eq!(r.chain_created_ms, T0);
    assert_eq!(r.verified_ms, T0 + 320 * D);
    assert_eq!(r.expires_ms, T0 + 365 * D); // not 320 + 90
}

#[test]
fn forget_by_topic_and_restore_recovers() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &g, T0));
    let unrelated = agent_cp(&mut d.conn, "unrelated", &st(), T0);
    let out = forget(&mut d.conn, Target::Topic("AUTH"), Trust::Agent, T0 + H);
    let ForgetOutcome::Done { root_id, forgotten, .. } = out else { panic!("{out:?}") };
    assert_eq!(root_id, dec_id);
    assert_eq!(forgotten, vec![dec_id]);
    assert!(!visible(&d.conn, dec_id, T0 + H));
    assert!(visible(&d.conn, unrelated, T0 + H));
    let r = row(&d.conn, dec_id);
    assert_eq!((r.forgotten_from.as_deref(), r.forget_root_id), (Some("active"), Some(dec_id)));
    // restore within the grace period: back to active, tombstone gone
    assert_eq!(policy::restore(&mut d.conn, "p", root_id, &st(), T0 + 2 * H).unwrap(), RestoreOutcome::Restored(vec![dec_id]));
    assert!(visible(&d.conn, dec_id, T0 + 2 * H));
    written(agent_dec(&mut d.conn, "auth", "rule 2", &g, T0 + 3 * H));
}

#[test]
fn restore_after_the_grace_period_is_refused() {
    let mut d = db();
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some('a')), T0));
    forget(&mut d.conn, Target::Id(dec_id), Trust::Agent, T0);
    walk(&d.conn, T0 + 8 * D);
    assert_eq!(policy::restore(&mut d.conn, "p", dec_id, &st(), T0 + 8 * D).unwrap(), RestoreOutcome::GraceOver);
}

/// 0017 F5: a forget-root restore judges each row by the helper `list` and prune use: a row that expired before its forget is
/// past its grace at its expiry plus the grace, not at its state change plus the grace.
#[test]
fn restore_judges_an_expired_forgotten_row_by_min_of_state_change_and_expiry() {
    let mut d = db();
    let short = Settings { retention_checkpoint: std::time::Duration::from_secs(3600), ..st() };
    let e = agent_cp(&mut d.conn, "expired, then forgotten", &short, T0);
    forget(&mut d.conn, Target::Id(e), Trust::User, T0 + 2 * H);
    let (_, all) = policy::list(&d.conn, "p", true, T0 + 2 * H).unwrap();
    let until = policy::restorable_until(all.iter().find(|r| r.id == e).unwrap(), &st()).unwrap();
    assert_eq!(until, T0 + H + 7 * D);
    walk(&d.conn, until + 60_000);
    assert_eq!(policy::restore(&mut d.conn, "p", e, &st(), until + 60_000).unwrap(), RestoreOutcome::GraceOver, "past min(state change, expiry) + grace");
    assert_eq!(state(&d.conn, e), "forgotten");
}

#[test]
fn tombstone_blocks_event_retransmission_and_agent_topic_writes() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let mut input = dec("auth", "rule");
    input.event_id = Some("evt-1");
    let (id, _) = written(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &input, &st(), T0).unwrap());
    forget(&mut d.conn, Target::Id(id), Trust::Agent, T0);
    // the row is purged so only the tombstone remains
    policy::purge(&mut d.conn, "p", Target::Id(id), &st(), T0).unwrap().unwrap();
    let mut again = dec("other-topic", "different");
    again.event_id = Some("evt-1");
    assert_eq!(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &again, &st(), T0 + H).unwrap(), Outcome::Forgotten);
    assert_eq!(agent_dec(&mut d.conn, "auth", "again", &g, T0 + H), Outcome::Rejected(policy::FORGOTTEN_TOPIC.into()));
    // a person (CLI) may write the topic; after the grace period the agent may too
    written(policy::write_decision(&mut d.conn, &origin(Trust::User, "cli", &g), &dec("auth", "by hand"), &st(), T0 + H).unwrap());
    walk(&d.conn, T0 + 8 * D);
    let o = policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &dec("other", "x"), &st(), T0 + 8 * D).unwrap();
    written(o);
}

#[test]
fn ids_and_seqs_are_not_reused_after_deletion() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (a, _) = written(agent_dec(&mut d.conn, "auth", "rule", &g, T0));
    let seq_a = row(&d.conn, a).seq;
    policy::purge(&mut d.conn, "p", Target::Id(a), &st(), T0).unwrap().unwrap();
    let (b, _) = written(agent_dec(&mut d.conn, "other", "rule", &g, T0));
    assert!(b > a && row(&d.conn, b).seq > seq_a);
    // after prune deletes the newest row as well
    let c = agent_cp(&mut d.conn, "cp", &st(), T0);
    walk(&d.conn, T0 + 400 * D);
    assert!(matches!(policy::prune(&mut d.conn, &loaded(st()), T0 + 400 * D, false).unwrap(), PruneOutcome::Done { deleted: 2, .. }));
    let e = agent_cp(&mut d.conn, "cp2", &st(), T0 + 400 * D);
    assert!(e > c && row(&d.conn, e).seq > seq_a + 2);
}

#[test]
fn an_agent_cannot_supersede_or_forget_a_user_decision() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (u, _) = written(policy::write_decision(&mut d.conn, &origin(Trust::User, "cli", &g), &dec("auth", "by hand"), &st(), T0).unwrap());
    assert_eq!(agent_dec(&mut d.conn, "auth", "agent", &g, T0), Outcome::Rejected(policy::USER_DECISION.into()));
    assert_eq!(forget(&mut d.conn, Target::Id(u), Trust::Agent, T0), ForgetOutcome::NotAllowed(policy::USER_DECISION.into()));
    assert_eq!(forget(&mut d.conn, Target::Topic("auth"), Trust::Agent, T0), ForgetOutcome::NotAllowed(policy::USER_DECISION.into()));
    // a chain with one user row is protected even when an agent wrote the head after expiry
    assert_eq!(state(&d.conn, u), "active");
    assert!(matches!(forget(&mut d.conn, Target::Id(u), Trust::User, T0), ForgetOutcome::Done { .. }));
}

// ---- Lifetime 2 ----

#[test]
fn a_write_after_an_expired_head_starts_a_new_chain() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (a, _) = written(agent_dec(&mut d.conn, "auth", "v1", &g, T0));
    walk(&d.conn, T0 + 100 * D);
    let mut input = dec("auth", "v2");
    input.expected_revision = Some(0); // the expired head counts as absent
    let o = policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &input, &st(), T0 + 100 * D).unwrap();
    let (b, rev) = written(o);
    assert_eq!(rev, 2); // only the revision number continues
    let r = row(&d.conn, b);
    assert_eq!((r.chain_created_ms, r.verified_ms, r.expires_ms), (T0 + 100 * D, T0 + 100 * D, T0 + 190 * D));
    assert_eq!(state(&d.conn, a), "superseded");
}

#[test]
fn verified_branch_and_head_come_from_git_at_write_time() {
    let t = TempDir::new("pol-git");
    let repo = t.path().join("r");
    new_repo(&repo);
    let g = membaton::scope::Git::new("git");
    let mut d = db();
    let s1 = g.state(&repo);
    let (a, _) = written(agent_dec(&mut d.conn, "auth", "v1", &s1, T0));
    let ra = row(&d.conn, a);
    assert_eq!(ra.verified_ms, ra.occurred_ms);
    assert_eq!((ra.branch.as_deref(), ra.head_sha.clone()), (Some("main"), s1.head_sha.clone()));
    // same HEAD later: expiry unchanged
    walk(&d.conn, T0 + 10 * D);
    let (b, _) = written(agent_dec(&mut d.conn, "auth", "v2", &g.state(&repo), T0 + 10 * D));
    assert_eq!(row(&d.conn, b).expires_ms, ra.expires_ms);
    // git switch -c and a commit within the turn
    git(&repo, &["switch", "-q", "-c", "feat"]);
    commit(&repo, "second");
    let s2 = g.state(&repo);
    let (c, _) = written(agent_dec(&mut d.conn, "auth", "v3", &s2, T0 + 10 * D));
    let rc = row(&d.conn, c);
    assert_eq!((rc.branch.as_deref(), rc.head_sha.clone()), (Some("feat"), s2.head_sha.clone()));
    assert_ne!(s2.head_sha, s1.head_sha);
    // a new HEAD alone renews nothing
    assert_eq!((rc.verified_ms, rc.expires_ms), (ra.verified_ms, ra.expires_ms));
}

#[test]
fn restore_follows_forgotten_from_and_refuses_over_a_new_active() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (v1, _) = written(agent_dec(&mut d.conn, "auth", "v1", &g, T0));
    let (v2, _) = written(agent_dec(&mut d.conn, "auth", "v2", &g, T0));
    let ForgetOutcome::Done { root_id, .. } = forget(&mut d.conn, Target::Topic("auth"), Trust::User, T0) else { panic!() };
    assert_eq!(root_id, v2);
    assert_eq!(row(&d.conn, v1).forgotten_from.as_deref(), Some("superseded"));
    assert!(matches!(policy::restore(&mut d.conn, "p", root_id, &st(), T0 + H).unwrap(), RestoreOutcome::Restored(_)));
    assert_eq!((state(&d.conn, v1), state(&d.conn, v2)), ("superseded".into(), "active".into()));
    // forget again; a person writes the topic anew during the grace period
    let ForgetOutcome::Done { root_id, .. } = forget(&mut d.conn, Target::Topic("auth"), Trust::User, T0 + H) else { panic!() };
    written(policy::write_decision(&mut d.conn, &origin(Trust::User, "cli", &g), &dec("auth", "new"), &st(), T0 + 2 * H).unwrap());
    assert!(matches!(policy::restore(&mut d.conn, "p", root_id, &st(), T0 + 3 * H).unwrap(), RestoreOutcome::ActiveExists(_)));
    assert_eq!(state(&d.conn, v2), "forgotten");
    // a limit eviction (root NULL) is never restored
    assert_eq!(policy::restore(&mut d.conn, "p", 424_242, &st(), T0 + 3 * H).unwrap(), RestoreOutcome::NotFound);
}

#[test]
fn a_tombstone_blocks_a_rewrite_even_after_purge() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let mut input = dec("auth", "secret-ish");
    input.event_id = Some("e:1");
    let (id, _) = written(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &input, &st(), T0).unwrap());
    policy::purge(&mut d.conn, "p", Target::Id(id), &st(), T0).unwrap().unwrap();
    assert!(!exists(&d.conn, id));
    assert_eq!(agent_dec(&mut d.conn, "auth", "again", &g, T0 + H), Outcome::Rejected(policy::FORGOTTEN_TOPIC.into()));
    assert_eq!(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &input, &st(), T0 + H).unwrap(), Outcome::Forgotten);
}

#[test]
fn a_second_forget_finishes_without_a_tombstone_conflict() {
    let mut d = db();
    let (id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some('a')), T0));
    assert!(matches!(forget(&mut d.conn, Target::Topic("auth"), Trust::User, T0), ForgetOutcome::Done { .. }));
    let o = forget(&mut d.conn, Target::Topic("auth"), Trust::User, T0 + D);
    assert_eq!(o, ForgetOutcome::Done { root_id: id, forgotten: vec![], cascade: vec![], superseded: vec![] });
    let until: i64 = d.conn.query_row("SELECT until_ms FROM tombstone WHERE key_type='topic'", [], |r| r.get(0)).unwrap();
    assert_eq!(until, T0 + 8 * D); // extended
}

#[test]
fn event_id_retransmission_is_checked_before_expected_revision() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = origin(Trust::Agent, "s1", &g);
    let mut input = dec("auth", "rule");
    input.event_id = Some("evt-7");
    input.expected_revision = Some(0);
    let first = policy::write_decision(&mut d.conn, &o, &input, &st(), T0).unwrap();
    let Outcome::Written { id, revision, seq, .. } = first else { panic!() };
    // the retransmission carries the now-stale expected_revision 0, yet gets the first result
    assert_eq!(policy::write_decision(&mut d.conn, &o, &input, &st(), T0 + H).unwrap(), Outcome::Written { id, revision, seq, replayed: true });
    // a fresh write with the stale revision is a conflict
    let mut stale = dec("auth", "other");
    stale.expected_revision = Some(0);
    assert_eq!(policy::write_decision(&mut d.conn, &o, &stale, &st(), T0 + H).unwrap(), Outcome::Conflict { current_revision: 1 });
    // the same event_id with different content
    let mut changed = dec("auth", "changed");
    changed.event_id = Some("evt-7");
    assert_eq!(policy::write_decision(&mut d.conn, &o, &changed, &st(), T0 + H).unwrap(), Outcome::EventConflict);
    // a forgotten event_id
    forget(&mut d.conn, Target::Id(id), Trust::Agent, T0 + H);
    assert_eq!(policy::write_decision(&mut d.conn, &o, &input, &st(), T0 + H).unwrap(), Outcome::Forgotten);
}

// ---- Redaction row: head_sha ----

#[test]
fn head_sha_null_on_one_side_only_is_not_reverification() {
    let t1 = T0 + 10 * D;
    for (first, second, moves) in [(Some('a'), None, false), (None, Some('b'), false), (None, None, false), (Some('a'), Some('a'), false), (Some('a'), Some('b'), false)] {
        let mut d = db();
        let (a, _) = written(agent_dec(&mut d.conn, "auth", "v1", &gs("main", first), T0));
        walk(&d.conn, t1);
        let (b, _) = written(agent_dec(&mut d.conn, "auth", "v2", &gs("main", second), t1));
        let (ra, rb) = (row(&d.conn, a), row(&d.conn, b));
        assert_eq!(rb.verified_ms != ra.verified_ms, moves, "{first:?} -> {second:?}");
        assert_eq!(rb.expires_ms != ra.expires_ms, moves);
    }
}

// ---- keys and inputs ----

#[test]
fn topic_key_and_event_id_rules() {
    let n = policy::normalize_topic_key;
    assert_eq!(n("  Auth_Token..Flow / v2 ").as_deref(), Some("auth-token-flow-v2"));
    assert_eq!(n("인증 흐름").as_deref(), Some("인증-흐름"));
    assert_eq!(n("-_./x").as_deref(), Some("x"));
    for bad in ["", " - ", "a:b", "a!b", &"x".repeat(65)] {
        assert_eq!(n(bad), None, "{bad}");
    }
    assert_eq!(n(&"x".repeat(64)).map(|s| s.len()), Some(64));
    assert!(policy::valid_event_id("a.b_c:d-1"));
    for bad in ["", "a b", "é", &"x".repeat(65)] {
        assert!(!policy::valid_event_id(bad), "{bad}");
    }
    let mut d = db();
    let mut input = dec("auth", "t");
    input.event_id = Some("bad id");
    assert!(matches!(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s", &gs("main", None)), &input, &st(), T0).unwrap(), Outcome::Rejected(_)));
}

#[test]
fn agent_decision_limit_counts_only_agent_rows() {
    let mut d = db();
    let g = gs("main", None);
    let s = Settings { decisions_per_project: Cap::Limit(2), ..st() };
    let w = |c: &mut Connection, t: Trust, topic: &str| policy::write_decision(c, &origin(t, "s", &g), &dec(topic, "x"), &s, T0).unwrap();
    written(w(&mut d.conn, Trust::Agent, "a"));
    written(w(&mut d.conn, Trust::Agent, "b"));
    written(w(&mut d.conn, Trust::User, "u"));
    assert!(matches!(w(&mut d.conn, Trust::Agent, "c"), Outcome::Rejected(_)));
    // an existing topic is not a new topic
    written(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s", &g), &dec("a", "y"), &s, T0).unwrap());
}

/// 0018 spec 2: "off" has no limit, a finite limit names its setting and never suggests forgetting another decision, and an
/// invalid limit is never unlimited: it refuses a new topic and leaves every row, tombstone and sequence number as it was.
/// (The off case runs no count statement: the count sits only in the finite arm of the write.)
#[test]
fn the_decision_limit_off_has_no_ceiling_finite_names_its_setting_and_invalid_refuses_new_topics_only() {
    let g = gs("main", None);
    let write = |c: &mut Connection, s: &Settings, topic: &str| policy::write_decision(c, &origin(Trust::Agent, "s", &g), &dec(topic, "x"), s, T0).unwrap();
    let mut d = db();
    let off = Settings { decisions_per_project: Cap::Off, ..st() };
    for i in 0..205 {
        written(write(&mut d.conn, &off, &format!("t{i}")));
    }
    let before = trace(&d.conn);
    let bad = Settings { decisions_per_project: Cap::Invalid, ..st() };
    let o = write(&mut d.conn, &bad, "new-topic");
    assert!(matches!(&o, Outcome::LimitInvalid(m) if m.contains("limits.decisions_per_project") && !m.to_lowercase().contains("forget")), "{o:?}");
    assert_eq!(trace(&d.conn), before, "a refusal leaves every row, tombstone and sequence number as it was");
    // an existing live topic is a replacement, not an increase: it still writes and supersedes its head
    let (id, rev) = written(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s", &g), &dec("t3", "y"), &bad, T0).unwrap());
    assert_eq!(rev, 2);
    assert_eq!(state(&d.conn, id), "active");
    let heads: i64 = d.conn.query_row("SELECT count(*) FROM memory WHERE topic_key='t3' AND state='active'", [], |r| r.get(0)).unwrap();
    assert_eq!(heads, 1);
    // a user's own decision is not counted, so it is not refused
    let user = policy::write_decision(&mut d.conn, &origin(Trust::User, "s", &g), &dec("mine", "x"), &bad, T0).unwrap();
    written(user);
    // a finite limit keeps its count and now names the setting, with no advice to forget or supersede anything
    let one = Settings { decisions_per_project: Cap::Limit(1), ..st() };
    let before = trace(&d.conn);
    let o = write(&mut d.conn, &one, "other");
    let Outcome::Rejected(m) = &o else { panic!("{o:?}") };
    assert!(m.contains("(1)") && m.contains("limits.decisions_per_project"), "{m}");
    assert!(!m.to_lowercase().contains("forget") && !m.to_lowercase().contains("supersede"), "never suggests removing another decision: {m}");
    assert_eq!(trace(&d.conn), before);
}

/// A snapshot of everything a refused write could leave behind: rows, tombstones and the sequence counter.
fn trace(c: &Connection) -> Vec<String> {
    let mut st = c.prepare("SELECT json_array(id, seq, kind, state, revision, forget_root_id, expires_ms) FROM memory ORDER BY id").unwrap();
    let mut v: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    v.push(c.query_row("SELECT json_array((SELECT count(*) FROM tombstone), (SELECT v FROM meta WHERE k='next_seq'))", [], |r| r.get(0)).unwrap());
    v
}

// ---- 0005 L1 ----

#[test]
fn restore_of_another_projects_root_is_not_found() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let other = policy::Origin { project_id: "q", ..origin(Trust::Agent, "s9", &g) };
    let (q, _) = written(policy::write_decision(&mut d.conn, &other, &dec("auth", "q rule"), &st(), T0).unwrap());
    assert!(matches!(forget_confirmed(&mut d.conn, "q", Target::Id(q), Trust::User, &st(), T0).unwrap(), ForgetOutcome::Done { .. }));
    assert_eq!(policy::restore(&mut d.conn, "p", q, &st(), T0 + H).unwrap(), RestoreOutcome::NotFound);
    assert!(matches!(policy::restore(&mut d.conn, "q", q, &st(), T0 + H).unwrap(), RestoreOutcome::Restored(_)));
}

#[test]
fn list_forms_and_restorable_until() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let short = Settings { retention_checkpoint: std::time::Duration::from_secs(3600), ..st() };
    let (a, _) = written(agent_dec(&mut d.conn, "a", "kept", &g, T0));
    let (b, _) = written(agent_dec(&mut d.conn, "b", "forgotten", &g, T0));
    let c = agent_cp(&mut d.conn, "evicted", &st(), T0);
    let e = agent_cp(&mut d.conn, "expired, then forgotten", &short, T0);
    forget(&mut d.conn, Target::Id(b), Trust::User, T0 + 2 * H);
    forget(&mut d.conn, Target::Id(e), Trust::User, T0 + 2 * H);
    d.conn
        .execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=NULL, state_changed_ms=?2 WHERE id=?1", rusqlite::params![c, T0 + 2 * H])
        .unwrap();
    let ids = |v: &[policy::Row]| v.iter().map(|r| r.id).collect::<Vec<_>>();
    let (_, live) = policy::list(&d.conn, "p", false, T0 + 3 * H).unwrap();
    assert_eq!(ids(&live), vec![a]);
    let (now, all) = policy::list(&d.conn, "p", true, T0 + 3 * H).unwrap();
    assert_eq!(now, T0 + 3 * H);
    assert_eq!(ids(&all), vec![e, c, b, a], "newest seq first");
    let until = |id: i64| policy::restorable_until(all.iter().find(|r| r.id == id).unwrap(), &st());
    assert_eq!(until(b), Some(T0 + 2 * H + 7 * D), "state change + grace");
    assert_eq!(until(e), Some(T0 + H + 7 * D), "expiry before the forget: expiry + grace");
    assert_eq!(until(c), None, "an eviction is not restorable");
    assert_eq!(until(a), None);
}

#[test]
fn purge_plan_rows_equal_the_deleted_rows_and_a_later_row_refuses_the_delete() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (v1, _) = written(agent_dec(&mut d.conn, "auth", "v1", &g, T0));
    let (v2, _) = written(agent_dec(&mut d.conn, "auth", "v2", &g, T0));
    let plan_ids = |d: &mut Db| {
        let p = policy::purge_plan(&mut d.conn, "p", Target::Topic("auth"), &st(), T0).unwrap().unwrap();
        let mut ids: Vec<i64> = p.rows.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        (ids, p.tombstone_until)
    };
    let (planned, until) = plan_ids(&mut d);
    assert_eq!(planned, vec![v1, v2]);
    assert_eq!(until, Some(T0 + 7 * D));
    assert!(exists(&d.conn, v1), "the plan deletes nothing");
    let (v3, _) = written(agent_dec(&mut d.conn, "auth", "v3", &g, T0));
    assert_eq!(policy::purge_planned(&mut d.conn, "p", Target::Topic("auth"), &planned, &[], &st(), T0).unwrap(), PurgeOutcome::Changed);
    assert!(exists(&d.conn, v1) && exists(&d.conn, v3), "a refused delete deletes nothing");
    let (planned, _) = plan_ids(&mut d);
    let PurgeOutcome::Done(p) = policy::purge_planned(&mut d.conn, "p", Target::Topic("auth"), &planned, &[], &st(), T0).unwrap() else { panic!() };
    let mut deleted = p.deleted.clone();
    deleted.sort_unstable();
    assert_eq!(deleted, planned);
    assert!(p.complete && planned.iter().all(|&id| !exists(&d.conn, id)));
    assert_eq!(policy::purge_planned(&mut d.conn, "p", Target::Id(v1), &[v1], &[], &st(), T0).unwrap(), PurgeOutcome::NotFound);
}

#[test]
fn accept_prune_completes_after_a_blocked_purge_on_the_done_held_and_stopped_paths() {
    for path in ["done", "held", "stopped"] {
        let mut d = db();
        let (a, _) = written(agent_dec(&mut d.conn, "a", "secret", &gs("main", Some('a')), T0));
        let file = d.conn.path().unwrap().to_string();
        let reader = Connection::open(&file).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
        let p = policy::purge(&mut d.conn, "p", Target::Id(a), &st(), T0).unwrap().unwrap();
        assert!(!p.complete, "{path}: an open read transaction blocks the cleanup");
        let busy: i64 = d.conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        assert_eq!(busy, 5000, "the busy timeout is back at 5 s after a failed cleanup");
        drop(reader);
        let o = match path {
            "done" => policy::prune(&mut d.conn, &loaded(st()), T0, true).unwrap(),
            "held" => {
                policy::clock(&d.conn, T0 + 3 * D).unwrap();
                policy::prune(&mut d.conn, &loaded(st()), T0 + 3 * D, true).unwrap()
            }
            _ => policy::prune(&mut d.conn, &Loaded { settings: st(), errors: vec!["broken".into()], warnings: vec![] }, T0, true).unwrap(),
        };
        let ok = match &o {
            PruneOutcome::Done { deleted: 0, complete } => path == "done" && *complete,
            PruneOutcome::Held { accepted: Some(j), complete, .. } => path == "held" && *j == 3 * D && *complete,
            PruneOutcome::Stopped { complete } => path == "stopped" && *complete,
            _ => false,
        };
        assert!(ok, "{path}: {o:?}");
        assert_eq!(std::fs::metadata(format!("{file}-wal")).map_or(0, |m| m.len()), 0, "{path}: the WAL is truncated");
    }
}

#[test]
fn retention_apply_lengthens_and_leaves_other_rows() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (a, _) = written(agent_dec(&mut d.conn, "a", "rule", &g, T0));
    let (v1, _) = written(agent_dec(&mut d.conn, "s", "v1", &g, T0));
    let (v2, _) = written(agent_dec(&mut d.conn, "s", "v2", &g, T0));
    let (f, _) = written(agent_dec(&mut d.conn, "f", "forgotten", &g, T0));
    forget(&mut d.conn, Target::Id(f), Trust::User, T0);
    let now = T0 + 10 * D;
    walk(&d.conn, now);
    let before: Vec<i64> = [v1, f].iter().map(|&id| row(&d.conn, id).expires_ms).collect();
    let s2 = Settings { retention_decision: std::time::Duration::from_secs(120 * 86_400), ..st() };
    let want = RetentionPlan { decision: Shift { earlier: 0, later: 2, hidden: 0 }, handoff: Shift::default() };
    assert_eq!(policy::retention_apply(&mut d.conn, &s2, now, None).unwrap(), RetentionOutcome::Plan(want));
    assert_eq!(row(&d.conn, a).expires_ms, T0 + 90 * D, "the plan changes nothing");
    let wrong = RetentionPlan { decision: Shift { hidden: 2, ..want.decision }, ..want };
    assert_eq!(policy::retention_apply(&mut d.conn, &s2, now, Some(&wrong)).unwrap(), RetentionOutcome::Changed);
    assert_eq!(row(&d.conn, v1).expires_ms, T0 + 90 * D, "a refused apply changes nothing");
    assert_eq!(policy::retention_apply(&mut d.conn, &s2, now, Some(&want)).unwrap(), RetentionOutcome::Applied(want));
    assert_eq!(row(&d.conn, a).expires_ms, T0 + 120 * D, "lengthened");
    assert_eq!(row(&d.conn, v2).expires_ms, T0 + 120 * D);
    let after: Vec<i64> = [v1, f].iter().map(|&id| row(&d.conn, id).expires_ms).collect();
    assert_eq!(after, before, "superseded, forgotten and expired rows are untouched");
    assert_eq!(policy::retention_apply(&mut d.conn, &s2, now, None).unwrap(), RetentionOutcome::Plan(RetentionPlan::default()));
}

#[test]
fn retention_apply_is_refused_during_a_jump_or_a_hold() {
    let mut d = db();
    let w = T0 + 3 * D;
    assert_eq!(policy::retention_apply(&mut d.conn, &st(), w, None).unwrap(), RetentionOutcome::ClockJump { until: w + D });
    policy::prune(&mut d.conn, &loaded(st()), w, true).unwrap();
    assert_eq!(policy::retention_apply(&mut d.conn, &st(), w + H, None).unwrap(), RetentionOutcome::ClockJump { until: w + D });
    walk(&d.conn, w + D);
    assert!(matches!(policy::retention_apply(&mut d.conn, &st(), w + D, None).unwrap(), RetentionOutcome::Plan(_)));
}

// ---- 0009 supersession of automatic checkpoints ----

/// A checkpoint row of the retired summarizer write, as the old data holds it: event id `eid` (also the goal), session `sess`, worktree `wt`,
/// and the rows in `supersede` left superseded at `w` (nothing writes such a row any more).
fn sum_cp(c: &mut Connection, sess: &str, wt: &str, _branch: &str, eid: &str, supersede: &[i64], w: i64) -> Outcome {
    let l = Legacy { event_id: Some(eid), worktree: wt, expires_ms: Some(w + st().retention_checkpoint.as_millis() as i64), ..Legacy::new(sess, eid, &[]) };
    let id = l.seed(c, w);
    for s in supersede.iter().filter(|s| **s != id) {
        c.execute("UPDATE memory SET state='superseded', state_changed_ms=?2 WHERE id=?1 AND state='active'", rusqlite::params![s, w]).unwrap();
    }
    let (revision, seq): (i64, i64) = c.query_row("SELECT revision, seq FROM memory WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    Outcome::Written { id, revision, seq, replayed: false }
}

fn sum_id(c: &mut Connection, sess: &str, wt: &str, branch: &str, eid: &str, supersede: &[i64], w: i64) -> i64 {
    written(sum_cp(c, sess, wt, branch, eid, supersede, w)).0
}

#[test]
fn forget_restore_and_prune_handle_a_superseded_checkpoint() {
    let mut d = db();
    let c = &mut d.conn;
    let a1 = sum_id(c, "s1", "w", "main", "sum-a1", &[], T0);
    let a2 = sum_id(c, "s1", "w", "main", "sum-a2", &[a1], T0 + 1);
    // an agent cannot reach it (not live); the CLI forgets it and restore returns it to superseded
    assert_eq!(forget(c, Target::Id(a1), Trust::Agent, T0 + 2), ForgetOutcome::NotFound);
    let ForgetOutcome::Done { root_id, .. } = forget(c, Target::Id(a1), Trust::User, T0 + 2) else { panic!("forgotten") };
    assert_eq!((state(c, a1), row(c, a1).forgotten_from.as_deref()), ("forgotten".into(), Some("superseded")));
    assert_eq!(policy::restore(c, "p", root_id, &st(), T0 + 3).unwrap(), RestoreOutcome::Restored(vec![a1]));
    assert_eq!(state(c, a1), "superseded");
    // prune deletes it after retention.grace from the supersession, and keeps the live row
    walk(&d.conn, T0 + 6 * D);
    policy::prune(&mut d.conn, &loaded(st()), T0 + 6 * D, false).unwrap();
    assert!(exists(&d.conn, a1) && exists(&d.conn, a2));
    walk(&d.conn, T0 + 8 * D);
    policy::prune(&mut d.conn, &loaded(st()), T0 + 8 * D, false).unwrap();
    assert!(!exists(&d.conn, a1) && exists(&d.conn, a2));
}

// ---- 0012 P4: retire and restore ----

// ---- 0012 P5: two-step forget ----

fn plan(c: &mut Connection, t: Target, trust: Trust, confirm: Option<&str>, w: i64) -> ForgetOutcome {
    policy::forget(c, "p", t, trust, confirm, &st(), w).unwrap()
}

#[test]
fn the_agent_refusals_hold_on_the_plan_and_on_the_confirming_call() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    // a user decision: not allowed, with a token or without
    let u = written(policy::write_decision(c, &origin(Trust::User, "cli", &g), &dec("u", "user rule"), &st(), T0).unwrap()).0;
    for confirm in [None, Some("0000000000000000")] {
        assert_eq!(plan(c, Target::Topic("u"), Trust::Agent, confirm, T0), ForgetOutcome::NotAllowed(policy::USER_DECISION.into()));
        assert_eq!(plan(c, Target::Id(u), Trust::Agent, confirm, T0), ForgetOutcome::NotAllowed(policy::USER_DECISION.into()));
    }
    assert_eq!(state(c, u), "active");
}

// ---- 0014 P2: event_id redaction and digest tombstones (spec 3.1) ----

const DTOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// A synthetic secret of a known prefix that the key redaction finds without the token.
const SYNTH: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyzAB";

fn with_token(g: &GitState) -> policy::Origin<'_> {
    policy::Origin { daemon_token: Some(DTOKEN), ..origin(Trust::Agent, "s1", g) }
}

fn dec_e<'a>(topic: &'a str, title: &'a str, e: &'a str) -> policy::DecisionInput<'a> {
    policy::DecisionInput { event_id: Some(e), ..dec(topic, title) }
}

fn memory_rows(c: &Connection) -> i64 {
    c.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap()
}

#[test]
fn event_ids_that_redaction_would_change_are_rejected() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = with_token(&g);
    let secret = Outcome::Rejected(policy::SECRET_EVENT_ID.into());
    // no prefix is exempt: a sum- id that holds a key is rejected too
    for (case, e) in [("daemon token", DTOKEN), ("synthetic secret", SYNTH), ("sum- with a key", "sum-sk-abcdefghijklmnopqrst0123456789")] {
        assert!(policy::write_decision(&mut d.conn, &o, &dec_e("t", "x", e), &st(), T0).unwrap() == secret, "{case}: decision rejected");
    }
    assert_eq!(memory_rows(&d.conn), 0, "nothing stored");
    // a plain id and the summarizer's own form pass
    let summarizer = membaton::summarizer::event_id(membaton::scope::Host::Codex, "s", "input");
    for (i, e) in ["evt-1", summarizer.as_str()].into_iter().enumerate() {
        written(policy::write_decision(&mut d.conn, &o, &dec_e(&format!("t{i}"), "x", e), &st(), T0).unwrap());
    }
    assert_eq!(memory_rows(&d.conn), 2);
}

fn keys(c: &Connection) -> Vec<(String, String)> {
    let mut s = c.prepare("SELECT key_type, key FROM tombstone ORDER BY key_type, key").unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

#[test]
fn event_tombstones_hold_digests_for_forget_replay_and_restore() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = with_token(&g);
    let (dec_id, _) = written(policy::write_decision(&mut d.conn, &o, &dec_e("auth", "rule", "d-1"), &st(), T0).unwrap());
    // a checkpoint of the retired writer, left in place with its event id
    let lone = Legacy { event_id: Some("c-1"), ..Legacy::new("s1", "alone", &[]) }.seed(&d.conn, T0);
    forget(&mut d.conn, Target::Id(dec_id), Trust::Agent, T0 + H);
    forget(&mut d.conn, Target::Id(lone), Trust::Agent, T0 + H);
    let mut want: Vec<(String, String)> = ["c-1", "d-1"].iter().map(|e| ("event".to_string(), policy::event_key(e))).collect();
    want.push(("topic".into(), "auth".into()));
    want.sort();
    assert!(keys(&d.conn) == want, "digests for both kinds; the topic tombstone unchanged");
    assert!(keys(&d.conn).iter().filter(|k| k.0 == "event").all(|k| policy::is_event_key(&k.1)));
    // the same ids replay forgotten
    let t = T0 + 2 * H;
    assert_eq!(policy::write_decision(&mut d.conn, &o, &dec_e("auth", "rule", "d-1"), &st(), t).unwrap(), Outcome::Forgotten);
    // restore removes the digests: the same payload replays the row, another payload is a conflict
    assert_eq!(policy::restore(&mut d.conn, "p", dec_id, &st(), t).unwrap(), RestoreOutcome::Restored(vec![dec_id]));
    assert_eq!(policy::restore(&mut d.conn, "p", lone, &st(), t).unwrap(), RestoreOutcome::Restored(vec![lone]));
    assert!(keys(&d.conn).is_empty(), "{} tombstones left after restore", keys(&d.conn).len());
    let replayed = |o: Outcome, id: i64| matches!(o, Outcome::Written { id: x, replayed: true, .. } if x == id);
    assert!(replayed(policy::write_decision(&mut d.conn, &o, &dec_e("auth", "rule", "d-1"), &st(), t).unwrap(), dec_id));
    assert_eq!(policy::write_decision(&mut d.conn, &o, &dec_e("auth", "other", "d-1"), &st(), t).unwrap(), Outcome::EventConflict);
}

#[test]
fn an_event_tombstone_past_its_grace_is_not_live() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = with_token(&g);
    let (id, _) = written(policy::write_decision(&mut d.conn, &o, &dec_e("auth", "rule", "g-1"), &st(), T0).unwrap());
    policy::purge(&mut d.conn, "p", Target::Id(id), &st(), T0).unwrap().unwrap();
    assert_eq!(policy::write_decision(&mut d.conn, &o, &dec_e("x", "y", "g-1"), &st(), T0 + H).unwrap(), Outcome::Forgotten);
    walk(&d.conn, T0 + 8 * D);
    written(policy::write_decision(&mut d.conn, &o, &dec_e("x", "y", "g-1"), &st(), T0 + 8 * D).unwrap());
}

#[test]
fn a_purged_event_id_leaves_no_trace_in_the_database_files() {
    let dir = TempDir::new("purge-e");
    let mut c = membaton::db::open(&dir.path().join("m.db")).unwrap();
    policy::clock(&c, T0).unwrap();
    let g = gs("main", Some('a'));
    let e = "purge-evt-7f3a9";
    let (id, _) = written(policy::write_decision(&mut c, &with_token(&g), &dec_e("auth", "rule", e), &st(), T0).unwrap());
    assert!(hits(dir.path(), "m.db", e) > 0, "the byte search finds the stored id");
    let p = policy::purge(&mut c, "p", Target::Id(id), &st(), T0 + H).unwrap().unwrap();
    assert!(p.complete);
    assert_eq!(hits(dir.path(), "m.db", e), 0, "the purged id remains in .db or -wal");
    assert!(keys(&c).contains(&("event".into(), policy::event_key(e))));
}

// ---- 0017 P8d4 U129: one selection of the due rows, reused by every step of a prune ----

struct Raw {
    state: &'static str,
    expires: i64,
    changed: Option<i64>,
    standing: i64,
    retired_decision: i64,
    retired: Option<i64>,
}

const CREATED_AT: i64 = 0;

/// Inserts one checkpoint row with exactly these lifecycle fields (the product writes them in many ways; the rule reads only these).
fn raw_row(c: &Connection, now: i64, g: i64, r: &Raw) -> i64 {
    let seq = policy::next_seq(c).unwrap();
    // only an item with a topic can be standing
    let (kind, worktree, topic) = if r.standing == 1 { ("decision", None, Some(format!("raw-{seq}"))) } else { ("checkpoint", Some("w"), None) };
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, state, revision, chain_created_ms, host, session_id,
           occurred_ms, verified_ms, created_ms, expires_ms, state_changed_ms, standing, decision_retired, retired_ms, topic_key)
         VALUES (?1, 'p', ?9, ?10, 'x', '{}', 'x', 'x', 'agent', ?2, 1, ?3, 'codex', 's1', ?3, ?3, ?3, ?4, ?5, ?6, ?7, ?8, ?11)",
        rusqlite::params![seq, r.state, now - g + CREATED_AT, r.expires, r.changed, r.standing, r.retired_decision, r.retired, worktree, kind, topic],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// The rule, read independently of the SQL: a row is due when its expiry plus the grace has passed, or it left active and the wait from its
/// retirement or state change (or creation) has passed.
fn due(now: i64, g: i64, sg: i64, created: i64, r: &Raw) -> bool {
    if r.expires + g <= now {
        return true;
    }
    if r.state == "active" {
        return false;
    }
    let from = if r.state == "superseded" && (r.standing == 1 || r.retired_decision == 1) { r.retired.or(r.changed).unwrap_or(created) } else { r.changed.unwrap_or(created) };
    from + if r.standing == 1 && r.state == "superseded" { sg } else { g } <= now
}

/// Every combination of state, standing, explicit retirement, expiry and the three clocks, each at both sides of its boundary and missing,
/// Returns (id, due by the independent reading) for every row.
fn mixed_history(c: &mut Connection, now: i64, g: i64, sg: i64) -> Vec<(i64, bool)> {
    let held = 253_402_300_799_999;
    let near = [None, Some(now - g - 1), Some(now - g), Some(now - g + 1), Some(now - sg - 1), Some(now - sg), Some(now - sg + 1)];
    let tx = c.transaction().unwrap();
    let mut out = vec![];
    for expires in [now - g - 1, now - g, now - g + 1, held] {
        for state in ["active", "superseded", "forgotten"] {
            for standing in [0, 1] {
                for retired_decision in [0, 1] {
                    for retired in near {
                        for changed in near {
                            let r = Raw { state, expires, changed, standing, retired_decision, retired };
                            let id = raw_row(&tx, now, g, &r);
                            out.push((id, due(now, g, sg, now - g + CREATED_AT, &r)));
                        }
                    }
                }
            }
        }
    }
    tx.commit().unwrap();
    out
}

/// The prune as it was before U129 (one scan of the table), kept as the independent reference for the rows it takes.
fn reference_prune(c: &mut Connection, now: i64, g: i64, sg: i64) {
    let gone = "(m.expires_ms + ?1 <= ?2 OR (m.state <> 'active' AND
        coalesce(CASE WHEN m.state = 'superseded' AND (m.standing = 1 OR m.decision_retired = 1) THEN m.retired_ms END, m.state_changed_ms, m.created_ms)
        + CASE WHEN m.standing = 1 AND m.state = 'superseded' THEN ?4 ELSE ?1 END <= ?2))";
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    tx.execute(&format!("DELETE FROM memory WHERE id IN (SELECT id FROM memory m WHERE {gone})"), rusqlite::params![g, now, 0, sg]).unwrap();
    tx.commit().unwrap();
}

fn dump(c: &Connection) -> Vec<i64> {
    c.prepare("SELECT id FROM memory ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn the_prune_takes_exactly_the_rows_the_rule_names_as_the_reference_does_at_every_boundary() {
    let now = T0 + 100 * D;
    let (g, sg) = (policy::ms(st().retention_grace), policy::ms(st().retention_standing_grace));
    let (mut real, mut reference) = (db(), db());
    let (a, b) = (mixed_history(&mut real.conn, now, g, sg), mixed_history(&mut reference.conn, now, g, sg));
    assert_eq!(a, b, "setup: the same history twice");
    let want: Vec<i64> = a.iter().filter(|(_, d)| *d).map(|(id, _)| *id).collect();
    assert!(want.len() > 400 && want.len() < a.len() - 400, "setup: both sides of every boundary are present");
    walk(&real.conn, now);
    walk(&reference.conn, now);
    let PruneOutcome::Done { deleted, .. } = policy::prune(&mut real.conn, &loaded(st()), now, false).unwrap() else { panic!() };
    reference_prune(&mut reference.conn, now, g, sg);
    assert_eq!(deleted, want.len(), "the count the independent reading gives");
    let kept: Vec<i64> = a.iter().filter(|(_, d)| !*d).map(|(id, _)| *id).collect();
    let (real_dump, ref_dump) = (dump(&real.conn), dump(&reference.conn));
    assert_eq!(real_dump, kept, "exactly the rows the rule leaves");
    assert_eq!(real_dump, ref_dump, "as the reference leaves them");
}

#[test]
fn a_prune_past_the_usual_parameter_count_deletes_and_leaves_the_rest_as_one_bound_list() {
    let now = T0 + 100 * D;
    let g = policy::ms(st().retention_grace);
    let mut d = db();
    let c = &mut d.conn;
    let old = Raw { state: "superseded", expires: now - 2 * g, changed: Some(now - 2 * g), standing: 0, retired_decision: 0, retired: None };
    let live = Raw { state: "active", expires: now + g, changed: None, standing: 0, retired_decision: 0, retired: None };
    let (parent, middle, child);
    {
        parent = raw_row(c, now, g, &live);
        middle = raw_row(c, now, g, &old);
        child = raw_row(c, now, g, &live);
    }
    let tx = c.transaction().unwrap();
    let many: Vec<i64> = (0..40_000).map(|_| raw_row(&tx, now, g, &old)).collect();
    tx.commit().unwrap();
    walk(c, now);
    let PruneOutcome::Done { deleted, .. } = policy::prune(c, &loaded(st()), now, false).unwrap() else { panic!() };
    assert_eq!(deleted, many.len() + 1, "every due row, however many");
    assert!(exists(c, parent) && exists(c, child) && !exists(c, middle) && !exists(c, many[0]) && !exists(c, many[39_999]));
    let left: i64 = c.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 2);
}

#[test]
fn a_prune_that_fails_after_the_deletes_changes_nothing_and_a_later_prune_does_the_whole_work() {
    let now = T0 + 100 * D;
    let (g, sg) = (policy::ms(st().retention_grace), policy::ms(st().retention_standing_grace));
    let (mut real, mut reference) = (db(), db());
    mixed_history(&mut real.conn, now, g, sg);
    mixed_history(&mut reference.conn, now, g, sg);
    for c in [&real.conn, &reference.conn] {
        c.execute("INSERT INTO tombstone(project_id, key_type, key, at_ms, until_ms) VALUES ('p', 'topic', 'k', 1, 2)", []).unwrap();
        walk(c, now);
    }
    let before = dump(&real.conn);
    // a real failure inside the transaction, after the rows were already deleted
    real.conn.execute_batch("CREATE TEMP TRIGGER stop_prune BEFORE DELETE ON tombstone BEGIN SELECT RAISE(ABORT, 'stop'); END").unwrap();
    assert!(policy::prune(&mut real.conn, &loaded(st()), now, false).is_err());
    assert_eq!(dump(&real.conn), before, "rolled back whole");
    real.conn.execute_batch("DROP TRIGGER stop_prune").unwrap();
    assert!(matches!(policy::prune(&mut real.conn, &loaded(st()), now, false).unwrap(), PruneOutcome::Done { .. }));
    reference_prune(&mut reference.conn, now, g, sg);
    assert_eq!(dump(&real.conn), dump(&reference.conn), "the later prune does exactly the work the reference does");
    let tombs: i64 = real.conn.query_row("SELECT count(*) FROM tombstone", [], |r| r.get(0)).unwrap();
    assert_eq!(tombs, 0);
}

// ---- 0048: the hourly prune leaves the index's segments alone ----

fn segments(c: &Connection) -> i64 {
    c.query_row("SELECT count(DISTINCT segid) FROM memory_fts_idx", [], |r| r.get(0)).unwrap()
}

/// Three decisions, each in a segment of its own; the first is long past its grace.
fn three_segments(c: &Connection) {
    for (seq, word) in [(1, "tickgoneword"), (2, "keptwordone"), (3, "keptwordtwo")] {
        insert_decision(c, "p", seq, word, word, "body", if seq == 1 { T0 - 400 * D } else { T0 + 400 * D });
    }
    assert!(segments(c) > 1);
}

fn scrub(c: &Connection) -> Option<String> {
    membaton::db::meta_get(c, "scrub_cleanup").unwrap()
}

#[test]
fn a_tick_that_deleted_a_row_leaves_the_segments_of_the_index_and_no_word_of_it_in_the_files() {
    let dir = TempDir::new("tickprune");
    let mut c = membaton::db::open(&dir.path().join("m.db")).unwrap();
    policy::clock(&c, T0).unwrap();
    three_segments(&c);
    let before = segments(&c);
    assert!(hits(dir.path(), "m.db", "tickgoneword") > 0);
    let o = policy::prune(&mut c, &loaded(st()), T0, false).unwrap();
    assert!(matches!(o, PruneOutcome::Done { deleted: 1, complete: true }), "{o:?}");
    assert_eq!(segments(&c), before, "no optimize at a tick");
    assert_eq!(hits(dir.path(), "m.db", "tickgoneword"), 0, "the deleted words remain in .db or -wal");
    // `membaton prune` rewrites the index
    assert!(matches!(policy::prune(&mut c, &loaded(st()), T0, true).unwrap(), PruneOutcome::Done { complete: true, .. }));
    assert_eq!(segments(&c), 1);
}

#[test]
fn a_blocked_tick_says_so_and_only_a_complete_checkpoint_clears_an_owed_cleanup() {
    let mut d = db();
    three_segments(&d.conn);
    d.conn.execute("INSERT INTO meta(k, v) VALUES ('scrub_cleanup', '1')", []).unwrap();
    let reader = Connection::open(d.conn.path().unwrap()).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
    let o = policy::prune(&mut d.conn, &loaded(st()), T0, false).unwrap();
    assert!(matches!(o, PruneOutcome::Done { deleted: 1, complete: false }), "{o:?}");
    assert_eq!(scrub(&d.conn), Some("1".into()));
    let busy: i64 = d.conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
    assert_eq!(busy, 5000);
    drop(reader);
    insert_decision(&d.conn, "p", 4, "gone", "gone", "body", T0 - 400 * D);
    let o = policy::prune(&mut d.conn, &loaded(st()), T0, false).unwrap();
    assert!(matches!(o, PruneOutcome::Done { deleted: 1, complete: true }), "{o:?}");
    assert_eq!(scrub(&d.conn), None, "any complete checkpoint clears it");
}
