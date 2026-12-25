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

/// A checkpoint row of the retired writer, as old data holds it: expiry `w + retention.checkpoint` of the settings it was written under, and direct
/// sources only (the writer stored one `memory_source` row per direct source; `Legacy::seed` also copies each source's own, which would hide the
/// relink and cascade cases these tests pin).
fn legacy_direct(c: &Connection, l: Legacy, w: i64) -> i64 {
    let id = l.seed(c, w);
    let direct = serde_json::to_string(l.sources).unwrap();
    c.execute("DELETE FROM memory_source WHERE memory_id=?1 AND source_id NOT IN (SELECT value FROM json_each(?2))", rusqlite::params![id, direct]).unwrap();
    id
}

fn agent_cp(c: &mut Connection, goal: &str, src: &[i64], s: &Settings, w: i64) -> i64 {
    let l = Legacy { expires_ms: Some(w + s.retention_checkpoint.as_millis() as i64), ..Legacy::new("s1", goal, src) };
    legacy_direct(c, l, w)
}

/// What the retired count eviction left on a row: forgotten from active with no root, so the cascade and the purge treat it as an ordinary forgotten row.
fn evict_row(c: &Connection, id: i64, w: i64) {
    c.execute("UPDATE memory SET state='forgotten', forgotten_from='active', forget_root_id=NULL, state_changed_ms=?2 WHERE id=?1", rusqlite::params![id, w]).unwrap();
}

fn forget(c: &mut Connection, t: Target, trust: Trust, w: i64) -> ForgetOutcome {
    forget_confirmed(c, "p", t, trust, &st(), w).unwrap()
}

fn state(c: &Connection, id: i64) -> String {
    row(c, id).state
}

fn sources(c: &Connection, id: i64) -> Vec<(i64, String)> {
    let mut s = c.prepare("SELECT source_id, source_title FROM memory_source WHERE memory_id=?1 ORDER BY source_id").unwrap();
    s.query_map([id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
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
fn checkpoint_expiry_is_independent_of_its_sources() {
    let mut d = db();
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some('a')), T0));
    walk(&d.conn, T0 + 80 * D);
    let c = agent_cp(&mut d.conn, "handoff", &[dec_id], &st(), T0 + 80 * D);
    assert_eq!(row(&d.conn, c).expires_ms, T0 + 110 * D);
    walk(&d.conn, T0 + 100 * D);
    assert!(!visible(&d.conn, dec_id, T0 + 100 * D));
    assert!(visible(&d.conn, c, T0 + 100 * D));
}


#[test]
fn forget_cascades_and_restore_recovers() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &g, T0));
    let c1 = agent_cp(&mut d.conn, "used the rule", &[dec_id], &st(), T0);
    let unrelated = agent_cp(&mut d.conn, "unrelated", &[], &st(), T0);
    let out = forget(&mut d.conn, Target::Topic("AUTH"), Trust::Agent, T0 + H);
    let ForgetOutcome::Done { root_id, forgotten, cascade, .. } = out else { panic!("{out:?}") };
    assert_eq!(root_id, dec_id);
    assert_eq!(forgotten, vec![dec_id]);
    assert_eq!(cascade, vec![(c1, "used the rule".to_string())]);
    assert!(!visible(&d.conn, dec_id, T0 + H) && !visible(&d.conn, c1, T0 + H));
    assert!(visible(&d.conn, unrelated, T0 + H));
    let r = row(&d.conn, c1);
    assert_eq!((r.forgotten_from.as_deref(), r.forget_root_id), (Some("active"), Some(dec_id)));
    // restore within the grace period: back to active, tombstone gone
    assert_eq!(policy::restore(&mut d.conn, "p", root_id, &st(), T0 + 2 * H).unwrap(), RestoreOutcome::Restored(vec![dec_id, c1]));
    assert!(visible(&d.conn, dec_id, T0 + 2 * H) && visible(&d.conn, c1, T0 + 2 * H));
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
    let e = agent_cp(&mut d.conn, "expired, then forgotten", &[], &short, T0);
    forget(&mut d.conn, Target::Id(e), Trust::User, T0 + 2 * H);
    let (_, all) = policy::list(&d.conn, "p", true, T0 + 2 * H).unwrap();
    let until = policy::restorable_until(all.iter().find(|r| r.id == e).unwrap(), &st()).unwrap();
    assert_eq!(until, T0 + H + 7 * D);
    walk(&d.conn, until + 60_000);
    assert_eq!(policy::restore(&mut d.conn, "p", e, &st(), until + 60_000).unwrap(), RestoreOutcome::GraceOver, "past min(state change, expiry) + grace");
    assert_eq!(state(&d.conn, e), "forgotten");
}

#[test]
fn supersede_does_not_cascade() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let (v1, _) = written(agent_dec(&mut d.conn, "auth", "v1", &g, T0));
    let c = agent_cp(&mut d.conn, "based on v1", &[v1], &st(), T0);
    written(agent_dec(&mut d.conn, "auth", "v2", &g, T0 + H));
    assert_eq!(state(&d.conn, c), "active");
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
    let c = agent_cp(&mut d.conn, "cp", &[], &st(), T0);
    walk(&d.conn, T0 + 400 * D);
    assert!(matches!(policy::prune(&mut d.conn, &loaded(st()), T0 + 400 * D, false).unwrap(), PruneOutcome::Done { deleted: 2, .. }));
    let e = agent_cp(&mut d.conn, "cp2", &[], &st(), T0 + 400 * D);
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
fn a_pruned_intermediate_checkpoint_passes_its_parent_to_its_child_and_the_cascade_holds() {
    for purge in [false, true] {
        let mut d = db();
        let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some('a')), T0));
        let c1 = agent_cp(&mut d.conn, "c1", &[dec_id], &st(), T0);
        walk(&d.conn, T0 + 29 * D);
        let c2 = agent_cp(&mut d.conn, "c2", &[c1], &st(), T0 + 29 * D);
        assert_eq!(sources(&d.conn, c2), vec![(c1, "c1".to_string())], "direct sources only");
        walk(&d.conn, T0 + 38 * D);
        policy::prune(&mut d.conn, &loaded(st()), T0 + 38 * D, false).unwrap();
        assert!(!exists(&d.conn, c1), "c1 expired at day 30 and its grace ended at day 37");
        assert!(exists(&d.conn, c2) && exists(&d.conn, dec_id));
        assert_eq!(sources(&d.conn, c2), vec![(dec_id, "rule".to_string()), (c1, "c1".to_string())], "c1's parent relinked, c1's title kept");
        if purge {
            let p = policy::purge(&mut d.conn, "p", Target::Topic("auth"), &st(), T0 + 38 * D).unwrap().unwrap();
            assert_eq!(p.deleted, vec![dec_id, c2]);
            assert!(!exists(&d.conn, c2));
        } else {
            let o = forget(&mut d.conn, Target::Topic("auth"), Trust::Agent, T0 + 38 * D);
            assert!(matches!(&o, ForgetOutcome::Done { cascade, .. } if cascade == &vec![(c2, "c2".to_string())]), "{o:?}");
        }
    }
}

#[test]
fn overlapping_sources_are_accepted() {
    let mut d = db();
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some('a')), T0));
    let c1 = agent_cp(&mut d.conn, "c1", &[dec_id], &st(), T0);
    let c2 = agent_cp(&mut d.conn, "c2", &[dec_id, c1, dec_id], &st(), T0);
    assert_eq!(sources(&d.conn, c2), vec![(dec_id, "rule".to_string()), (c1, "c1".to_string())]);
}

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
fn copied_source_title_remains_after_the_source_is_pruned() {
    let mut d = db();
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "the rule", &gs("main", Some('a')), T0));
    walk(&d.conn, T0 + 80 * D);
    let c = agent_cp(&mut d.conn, "cp", &[dec_id], &st(), T0 + 80 * D);
    walk(&d.conn, T0 + 98 * D);
    policy::prune(&mut d.conn, &loaded(st()), T0 + 98 * D, false).unwrap();
    assert!(!exists(&d.conn, dec_id));
    let (_, titles) = policy::get(&d.conn, "p", c, T0 + 98 * D).unwrap().unwrap();
    assert_eq!(titles.titles, vec!["the rule".to_string()]);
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
fn purge_removes_forgotten_and_evicted_dependents_with_their_copied_titles() {
    let mut d = db();
    let s = st();
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "zebrasecret rule", &gs("main", Some('a')), T0));
    let c1 = agent_cp(&mut d.conn, "c1", &[dec_id], &s, T0);
    let c2 = agent_cp(&mut d.conn, "c2", &[dec_id], &s, T0);
    forget(&mut d.conn, Target::Id(c1), Trust::Agent, T0);
    let c3 = agent_cp(&mut d.conn, "c3", &[], &s, T0);
    let c4 = agent_cp(&mut d.conn, "c4", &[], &s, T0);
    // the retired count eviction no longer runs: the row is put in the state it left (forgotten, no root), as an old database holds it
    evict_row(&d.conn, c2, T0);
    let r2 = row(&d.conn, c2);
    assert_eq!((r2.state.as_str(), r2.forget_root_id), ("forgotten", None), "c2 evicted by the limit");
    let p = policy::purge(&mut d.conn, "p", Target::Topic("auth"), &st(), T0).unwrap().unwrap();
    assert_eq!(p.deleted, vec![dec_id, c1, c2]);
    assert!(p.complete);
    assert!(exists(&d.conn, c3) && exists(&d.conn, c4));
    let n: i64 = d.conn.query_row("SELECT count(*) FROM memory_source WHERE source_title LIKE '%zebrasecret%'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    let hits: i64 = d.conn.query_row("SELECT count(*) FROM memory_fts WHERE memory_fts MATCH 'zebrasecret'", [], |r| r.get(0)).unwrap();
    assert_eq!(hits, 0);
}

#[test]
fn forget_cascade_passes_through_an_evicted_intermediate_row() {
    let mut d = db();
    let s = st();
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some('a')), T0));
    let c1 = agent_cp(&mut d.conn, "c1", &[dec_id], &s, T0);
    let c2 = agent_cp(&mut d.conn, "c2", &[c1], &s, T0);
    // the state the retired count eviction left on the older row
    evict_row(&d.conn, c1, T0);
    assert_eq!(row(&d.conn, c1).state, "forgotten");
    let o = forget(&mut d.conn, Target::Id(dec_id), Trust::Agent, T0);
    assert!(matches!(&o, ForgetOutcome::Done { cascade, .. } if cascade == &vec![(c2, "c2".to_string())]), "{o:?}");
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
    assert_eq!(trace(&d.conn), before, "a refusal leaves every row, tombstone, source and sequence number as it was");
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

/// A snapshot of everything a refused write could leave behind: rows, source links, tombstones and the sequence counter.
fn trace(c: &Connection) -> Vec<String> {
    let mut st = c.prepare("SELECT json_array(id, seq, kind, state, revision, forget_root_id, expires_ms) FROM memory ORDER BY id").unwrap();
    let mut v: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    v.push(c.query_row("SELECT json_array((SELECT count(*) FROM memory_source), (SELECT count(*) FROM tombstone), (SELECT v FROM meta WHERE k='next_seq'))", [], |r| r.get(0)).unwrap());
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
    let c = agent_cp(&mut d.conn, "evicted", &[], &st(), T0);
    let e = agent_cp(&mut d.conn, "expired, then forgotten", &[], &short, T0);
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
    let c1 = agent_cp(&mut d.conn, "cites v2", &[v2], &st(), T0);
    let plan_ids = |d: &mut Db| {
        let p = policy::purge_plan(&mut d.conn, "p", Target::Topic("auth"), &st(), T0).unwrap().unwrap();
        let mut ids: Vec<i64> = p.rows.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        (ids, p.tombstone_until)
    };
    let (planned, until) = plan_ids(&mut d);
    assert_eq!(planned, vec![v1, v2, c1]);
    assert_eq!(until, Some(T0 + 7 * D));
    assert!(exists(&d.conn, v1), "the plan deletes nothing");
    let c2 = agent_cp(&mut d.conn, "also cites v2", &[v2], &st(), T0);
    assert_eq!(policy::purge_planned(&mut d.conn, "p", Target::Topic("auth"), &planned, &[], &st(), T0).unwrap(), PurgeOutcome::Changed);
    assert!(exists(&d.conn, v1) && exists(&d.conn, c2), "a refused delete deletes nothing");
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
/// `sources` as its direct sources, and the rows in `supersede` left superseded at `w` (nothing writes such a row any more).
fn sum_from(c: &mut Connection, sess: &str, wt: &str, _branch: &str, eid: &str, (sources, supersede): (&[i64], &[i64]), w: i64) -> Outcome {
    let l = Legacy { event_id: Some(eid), worktree: wt, expires_ms: Some(w + st().retention_checkpoint.as_millis() as i64), ..Legacy::new(sess, eid, sources) };
    let id = legacy_direct(c, l, w);
    for s in supersede.iter().filter(|s| **s != id) {
        c.execute("UPDATE memory SET state='superseded', state_changed_ms=?2 WHERE id=?1 AND state='active'", rusqlite::params![s, w]).unwrap();
    }
    let (revision, seq): (i64, i64) = c.query_row("SELECT revision, seq FROM memory WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    Outcome::Written { id, revision, seq, replayed: false }
}

fn sum_cp(c: &mut Connection, sess: &str, wt: &str, branch: &str, eid: &str, supersede: &[i64], w: i64) -> Outcome {
    sum_from(c, sess, wt, branch, eid, (&[], supersede), w)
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

// ---- 0011: cascade to superseded dependents, eligibility, source titles ----

/// A -> B -> C: A a decision, B a summary built on A, C a summary of the same session built on B that supersedes it; C
/// holds B and reaches A through it.
fn chain(c: &mut Connection) -> (i64, i64, i64) {
    let a = written(agent_dec(c, "auth", "rule", &gs("main", Some('a')), T0)).0;
    let b = written(sum_from(c, "s1", "w", "main", "sum-b", (&[a], &[]), T0)).0;
    let cc = written(sum_from(c, "s1", "w", "main", "sum-c", (&[b], &[b]), T0 + 1)).0;
    (a, b, cc)
}

#[test]
fn forgetting_an_ancestor_forgets_a_superseded_dependent_and_restore_and_purge_follow() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, b, cc) = chain(c);
    assert_eq!(state(c, b), "superseded");
    assert_eq!(sources(c, cc).iter().map(|s| s.0).collect::<Vec<_>>(), [b]);
    let out = forget(c, Target::Id(a), Trust::User, T0 + H);
    assert_eq!(out, ForgetOutcome::Done { root_id: a, forgotten: vec![a], cascade: vec![(cc, "sum-c".into())], superseded: vec![b] });
    let rb = row(c, b);
    assert_eq!((rb.state.as_str(), rb.forgotten_from.as_deref(), rb.forget_root_id), ("forgotten", Some("superseded"), Some(a)));
    assert_eq!((row(c, cc).forgotten_from.as_deref(), row(c, cc).forget_root_id), (Some("active"), Some(a)));
    assert_eq!(policy::restore(c, "p", a, &st(), T0 + 2 * H).unwrap(), RestoreOutcome::Restored(vec![a, b, cc]));
    assert_eq!([a, b, cc].map(|i| state(c, i)), ["active", "superseded", "active"]);
    // purge of A deletes B, C and the memory_source rows of both
    let p = policy::purge(c, "p", Target::Id(a), &st(), T0 + 3 * H).unwrap().unwrap();
    assert_eq!(p.deleted, vec![a, b, cc]);
    assert!(![a, b, cc].iter().any(|&i| exists(c, i)), "a purged ancestor leaves no dependent");
    let n: i64 = c.query_row("SELECT count(*) FROM memory_source WHERE memory_id IN (?1, ?2) OR source_id IN (?1, ?2, ?3)", [b, cc, a], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn a_dependent_already_forgotten_keeps_its_root() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, b, cc) = chain(c);
    forget(c, Target::Id(cc), Trust::User, T0 + H);
    let out = forget(c, Target::Id(a), Trust::User, T0 + 2 * H);
    assert_eq!(out, ForgetOutcome::Done { root_id: a, forgotten: vec![a], cascade: vec![], superseded: vec![b] });
    assert_eq!((row(c, cc).forget_root_id, row(c, b).forget_root_id), (Some(cc), Some(a)));
    assert_eq!(policy::restore(c, "p", a, &st(), T0 + 3 * H).unwrap(), RestoreOutcome::Restored(vec![a, b]));
    assert_eq!(state(c, cc), "forgotten");
}

#[test]
fn a_restored_row_with_a_still_forgotten_ancestor_shows_but_is_not_eligible_until_its_ancestor_returns() {
    let mut d = db();
    let c = &mut d.conn;
    let a = written(agent_dec(c, "auth", "rule", &gs("main", Some('a')), T0)).0;
    let b = agent_cp(c, "b", &[a], &st(), T0);
    // C holds B alone, so A is two edges away
    let cc = agent_cp(c, "c", &[b], &st(), T0);
    assert_eq!(sources(c, cc), [(b, "b".to_string())]);
    let ForgetOutcome::Done { root_id: rb, .. } = forget(c, Target::Id(b), Trust::User, T0 + H) else { panic!() };
    let ForgetOutcome::Done { root_id: ra, cascade, .. } = forget(c, Target::Id(a), Trust::User, T0 + H) else { panic!() };
    assert!(cascade.is_empty(), "b and c were already forgotten");
    assert_eq!(policy::restore(c, "p", rb, &st(), T0 + 2 * H).unwrap(), RestoreOutcome::Restored(vec![b, cc]));
    assert_eq!(state(c, b), "active");
    assert_eq!((state(c, cc), state(c, a)), ("active".to_string(), "forgotten".to_string()));
    assert!(visible(c, b, T0 + 2 * H), "recall shows it as today");
    assert!(policy::eligible_source(c, "p", b).unwrap().is_none());
    assert!(policy::eligible_source(c, "p", cc).unwrap().is_none(), "a forgotten ancestor two edges away blocks C");
    assert!(matches!(policy::restore(c, "p", ra, &st(), T0 + 2 * H).unwrap(), RestoreOutcome::Restored(_)));
    assert!(policy::eligible_source(c, "p", b).unwrap().is_some());
    assert!(policy::eligible_source(c, "p", cc).unwrap().is_some());
}

#[test]
fn eviction_and_prune_of_an_ancestor_do_not_block_and_an_expired_active_row_is_forgotten_in_the_cascade() {
    let mut d = db();
    // a limit-evicted ancestor (no root) does not block
    let s = st();
    let c1 = agent_cp(&mut d.conn, "c1", &[], &s, T0);
    let c2 = agent_cp(&mut d.conn, "c2", &[c1], &s, T0);
    evict_row(&d.conn, c1, T0);
    assert_eq!((row(&d.conn, c1).state.as_str(), row(&d.conn, c1).forget_root_id), ("forgotten", None));
    assert!(policy::eligible_source(&d.conn, "p", c2).unwrap().is_some());
    // a pruned ancestor does not block
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some('a')), T0));
    walk(&d.conn, T0 + 80 * D);
    let c3 = agent_cp(&mut d.conn, "c3", &[dec_id], &st(), T0 + 80 * D);
    walk(&d.conn, T0 + 98 * D);
    policy::prune(&mut d.conn, &loaded(st()), T0 + 98 * D, false).unwrap();
    assert!(!exists(&d.conn, dec_id));
    assert!(policy::eligible_source(&d.conn, "p", c3).unwrap().is_some());
    // an expired row whose state is still active is forgotten and listed in the cascade
    let e = written(agent_dec(&mut d.conn, "other", "other rule", &gs("main", Some('a')), T0 + 98 * D)).0;
    let c4 = agent_cp(&mut d.conn, "c4", &[e], &st(), T0 + 98 * D);
    walk(&d.conn, T0 + 129 * D);
    assert!(!visible(&d.conn, c4, T0 + 129 * D) && state(&d.conn, c4) == "active");
    let out = forget(&mut d.conn, Target::Id(e), Trust::User, T0 + 129 * D);
    assert!(matches!(&out, ForgetOutcome::Done { cascade, superseded, .. } if cascade == &vec![(c4, "c4".to_string())] && superseded.is_empty()), "{out:?}");
}


#[test]
fn source_titles_are_distinct_the_newest_ten_oldest_first_with_a_count_of_the_rest() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    let ids: Vec<i64> = (1..=12).map(|i| written(agent_dec(c, &format!("t{i}"), &format!("title {i}"), &g, T0)).0).collect();
    let titles = |c: &Connection, id: i64| {
        let (_, s) = policy::show(c, "p", id).unwrap().unwrap();
        let w = membaton::db::meta_get(c, "high_water_ms").unwrap().unwrap().parse().unwrap();
        assert_eq!(policy::get(c, "p", id, w).unwrap().unwrap().1, s, "memory_get and show share the helper");
        (s.titles, s.more)
    };
    let few = agent_cp(c, "few", &ids[..10], &st(), T0);
    assert_eq!(titles(c, few), ((1..=10).map(|i| format!("title {i}")).collect::<Vec<_>>(), 0), "none when 10 or fewer");
    let cp12 = agent_cp(c, "cp12", &ids, &st(), T0);
    assert_eq!(titles(c, cp12), ((3..=12).map(|i| format!("title {i}")).collect::<Vec<_>>(), 2));
    // a checkpoint built on cp12 holds cp12 alone; once cp12 is pruned it holds cp12's 12 relinked sources and cp12's title
    walk(c, T0 + 29 * D);
    let top = agent_cp(c, "top", &[cp12], &st(), T0 + 29 * D);
    assert_eq!(titles(c, top), (vec!["cp12".to_string()], 0));
    walk(c, T0 + 38 * D);
    policy::prune(c, &loaded(st()), T0 + 38 * D, false).unwrap();
    assert!(!exists(c, cp12));
    assert_eq!(titles(c, top), ((4..=12).map(|i| format!("title {i}")).chain(["cp12".to_string()]).collect::<Vec<_>>(), 3));
    // a title shared by two sources is listed once, placed by its newest source
    let w = T0 + 38 * D;
    let d1 = written(agent_dec(c, "d1", "dup", &g, w)).0;
    let o = written(agent_dec(c, "d3", "other", &g, w)).0;
    let d2 = written(agent_dec(c, "d2", "dup", &g, w)).0;
    let dup = agent_cp(c, "dups", &[d1, o, d2], &st(), w);
    assert_eq!(titles(c, dup), (vec!["other".to_string(), "dup".to_string()], 0));
}


// ---- 0012: direct provenance, prune relink ----

fn ancestors(c: &Connection, id: i64) -> Vec<i64> {
    let mut s = c.prepare(&format!("{} SELECT id FROM up ORDER BY id", membaton::db::ANCESTORS)).unwrap();
    s.query_map(rusqlite::named_params! {":id": id}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

fn topic_of(c: &Connection, memory_id: i64, source_id: i64) -> Option<String> {
    c.query_row("SELECT source_topic FROM memory_source WHERE memory_id=?1 AND source_id=?2", [memory_id, source_id], |r| r.get(0)).unwrap()
}

/// Rows naming any of `ids` by `source_id`, or naming `topic`.
fn naming(c: &Connection, ids: &[i64], topic: &str) -> i64 {
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    c.query_row(&format!("SELECT count(*) FROM memory_source WHERE source_id IN ({list}) OR source_topic = ?1"), [topic], |r| r.get(0)).unwrap()
}

/// Marks `id` superseded at `at`, as a summary's supersession does, so prune deletes it after the grace period.
fn supersede_at(c: &Connection, id: i64, at: i64) {
    c.execute("UPDATE memory SET state='superseded', state_changed_ms=?2 WHERE id=?1", [id, at]).unwrap();
}

fn prune_at(c: &mut Connection, w: i64) -> usize {
    walk(c, w);
    match policy::prune(c, &loaded(st()), w, false).unwrap() {
        PruneOutcome::Done { deleted, .. } => deleted,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_checkpoint_stores_one_row_per_direct_source_and_reach_is_recursive() {
    let mut d = db();
    let c = &mut d.conn;
    let a = written(agent_dec(c, "auth", "rule", &gs("main", Some('a')), T0)).0;
    let b = agent_cp(c, "b", &[a], &st(), T0);
    let cc = agent_cp(c, "c", &[b], &st(), T0);
    let s = written(sum_from(c, "s1", "w", "main", "sum-s", (&[cc, a], &[]), T0)).0;
    assert_eq!(sources(c, b), [(a, "rule".to_string())]);
    assert_eq!(sources(c, cc), [(b, "b".to_string())]);
    assert_eq!(sources(c, s), [(a, "rule".to_string()), (cc, "c".to_string())]);
    assert_eq!(ancestors(c, s), [a, b, cc]);
    let o = forget(c, Target::Id(a), Trust::User, T0 + H);
    assert_eq!(o, ForgetOutcome::Done { root_id: a, forgotten: vec![a], cascade: vec![(b, "b".into()), (cc, "c".into()), (s, "sum-s".into())], superseded: vec![] });
}

#[test]
fn prune_links_a_pruned_rows_existing_parents_to_its_children_also_for_two_adjacent_rows() {
    let mut d = db();
    let c = &mut d.conn;
    let mut chain = |n: usize, tag: &str| {
        let mut ids: Vec<i64> = vec![];
        for i in 0..n {
            let src: Vec<i64> = ids.last().copied().into_iter().collect();
            ids.push(agent_cp(c, &format!("{tag}{i}"), &src, &st(), T0));
        }
        ids
    };
    let y = chain(3, "y");
    let x = chain(4, "x");
    for id in [y[1], x[1], x[2]] {
        supersede_at(c, id, T0);
    }
    assert_eq!(prune_at(c, T0 + 8 * D), 3, "y1, and x1 with x2 in one pass");
    assert_eq!(sources(c, y[2]), [(y[0], "y0".to_string()), (y[1], "y1".to_string())], "the middle row's parent linked, the child's row naming it kept");
    assert_eq!(sources(c, x[3]), [(x[0], "x0".to_string()), (x[2], "x2".to_string())], "x1's parent reached x3 through x2");
    assert_eq!(ancestors(c, x[3]), [x[0], x[2]]);
    let o = forget(c, Target::Id(x[0]), Trust::User, T0 + 8 * D);
    assert!(matches!(&o, ForgetOutcome::Done { cascade, .. } if cascade == &vec![(x[3], "x3".to_string())]), "{o:?}");
    let o = forget(c, Target::Id(y[0]), Trust::User, T0 + 8 * D);
    assert!(matches!(&o, ForgetOutcome::Done { cascade, .. } if cascade == &vec![(y[2], "y2".to_string())]), "{o:?}");
}

/// A1: D (topic auth) -> B -> C with D pruned first and B later, both in one prune, and the schema 4 migration between
/// the two prunes; then a new revision D2 of auth: forget and purge of the topic reach C as the 0011 closure did.
#[test]
fn a_pruned_decision_keeps_its_topic_reach_across_separate_prunes_one_prune_and_the_migration() {
    let g = gs("main", Some('a'));
    for way in ["separate", "one pass", "migrated"] {
        let dir = TempDir::new("pol-a1");
        let path = dir.path().join("m.db");
        let mut c = membaton::db::open(&path).unwrap();
        policy::clock(&c, T0).unwrap();
        let dd = written(agent_dec(&mut c, "auth", "d", &g, T0)).0;
        let (b_at, c_at) = if way == "one pass" { (T0 + 60 * D, T0 + 89 * D) } else { (T0 + 80 * D, T0 + 100 * D) };
        walk(&c, b_at);
        let b = agent_cp(&mut c, "b", &[dd], &st(), b_at);
        match way {
            "separate" => assert_eq!(prune_at(&mut c, T0 + 98 * D), 1, "D first"),
            "migrated" => {
                // the 0011 prune deleted D without a relink
                walk(&c, T0 + 98 * D);
                c.execute("DELETE FROM memory WHERE id=?1", [dd]).unwrap();
            }
            _ => {}
        }
        walk(&c, c_at);
        let cc = agent_cp(&mut c, "c", &[b], &st(), c_at);
        match way {
            "one pass" => assert_eq!(prune_at(&mut c, T0 + 98 * D), 2, "D and B in one pass"),
            "separate" => {
                assert!(!exists(&c, dd) && exists(&c, b));
                assert_eq!(prune_at(&mut c, T0 + 118 * D), 1, "B later");
            }
            _ => {
                // 0011 copied B's rows into C's closure; then the schema 4 database is migrated before B's prune
                c.execute("INSERT INTO memory_source SELECT ?1, source_id, source_topic, source_title FROM memory_source WHERE memory_id=?2", [cc, b]).unwrap();
                assert_eq!(sources(&c, cc), [(dd, "d".to_string()), (b, "b".to_string())]);
                // the chain down to schema 4 passes through schema 9, which has the task objects the current schema dropped
                add_task_objects(&c);
                to_schema_4(&c);
                drop(c);
                c = membaton::db::open(&path).unwrap();
                assert_eq!(sources(&c, cc), [(b, "b".to_string())], "the migration reduced C's closure");
                assert_eq!(prune_at(&mut c, T0 + 118 * D), 1, "B after the migration");
            }
        }
        assert!(!exists(&c, dd) && !exists(&c, b) && exists(&c, cc), "{way}");
        assert_eq!(sources(&c, cc), [(dd, "d".to_string()), (b, "b".to_string())], "{way}: a topic anchor and B's title");
        assert_eq!(topic_of(&c, cc, dd).as_deref(), Some("auth"));
        let w = T0 + 118 * D;
        walk(&c, w);
        let d2 = written(agent_dec(&mut c, "auth", "d2", &g, w)).0;
        let o = forget(&mut c, Target::Topic("auth"), Trust::User, w);
        assert_eq!(o, ForgetOutcome::Done { root_id: d2, forgotten: vec![d2], cascade: vec![(cc, "c".into())], superseded: vec![] }, "{way}");
        assert_eq!(policy::restore(&mut c, "p", d2, &st(), w).unwrap(), RestoreOutcome::Restored(vec![cc, d2]), "{way}");
        assert_eq!([d2, cc].map(|i| state(&c, i)), ["active", "active"]);
        let p = policy::purge(&mut c, "p", Target::Topic("auth"), &st(), w).unwrap().unwrap();
        assert_eq!(p.deleted, vec![d2, cc], "{way}");
        assert_eq!(naming(&c, &[dd, b, cc, d2], "auth"), 0, "{way}: no row names a deleted row or the topic");
    }
}

/// A2: R0 -> R1 ... R12 -> C pruned newest first, one row per pass.
#[test]
fn a_chain_pruned_newest_first_keeps_its_frontier_parent_and_reach_after_every_pass() {
    let mut d = db();
    let c = &mut d.conn;
    let mut r = vec![agent_cp(c, "r0", &[], &st(), T0)];
    for i in 1..=12 {
        let p = *r.last().unwrap();
        r.push(agent_cp(c, &format!("r{i}"), &[p], &st(), T0));
    }
    let top = agent_cp(c, "c", &[r[12]], &st(), T0);
    for k in (1..=12).rev() {
        let w = T0 + 8 * D + (13 - k as i64) * H;
        supersede_at(c, r[k], T0);
        assert_eq!(prune_at(c, w), 1);
        let held: Vec<i64> = sources(c, top).iter().map(|s| s.0).collect();
        let (live, ghosts): (Vec<i64>, Vec<i64>) = held.iter().partition(|&&i| exists(c, i));
        assert_eq!(live, [r[k - 1]], "after pruning r{k} C holds its surviving frontier parent");
        assert_eq!(ghosts.len(), (13 - k).min(10), "at most 10 ghosts");
        assert_eq!(held.contains(&r[0]), k == 1, "a row naming R0 only after the last pass");
        assert!(ancestors(c, top).contains(&r[0]), "C reaches R0");
        assert!(policy::eligible_source(c, "p", top).unwrap().is_some() && policy::eligible_source(c, "p", r[0]).unwrap().is_some());
        let mut reach: Vec<i64> = r[1..k].to_vec();
        reach.push(top);
        let ForgetOutcome::Done { root_id, cascade, .. } = forget(c, Target::Id(r[0]), Trust::User, w) else { panic!() };
        assert_eq!(cascade.iter().map(|x| x.0).collect::<Vec<_>>(), reach);
        assert!(policy::eligible_source(c, "p", top).unwrap().is_none());
        assert!(matches!(policy::restore(c, "p", root_id, &st(), w).unwrap(), RestoreOutcome::Restored(_)));
        let plan = policy::purge_plan(c, "p", Target::Id(r[0]), &st(), w).unwrap().unwrap();
        assert_eq!(plan.rows.iter().map(|x| x.id).collect::<Vec<_>>(), [vec![r[0]], reach].concat());
    }
    let p = policy::purge(c, "p", Target::Id(r[0]), &st(), T0 + 9 * D).unwrap().unwrap();
    assert_eq!(p.deleted, vec![r[0], top]);
    assert_eq!(naming(c, &r, ""), 0, "no row names a deleted row");
}

/// B1: C relinked over several pruned revisions of topic auth and an existing forgotten one.
#[test]
fn a_child_relinked_over_pruned_revisions_keeps_one_anchor_and_the_existing_forgotten_revision() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    let user = |c: &mut Connection, title: &str, w: i64| written(policy::write_decision(c, &origin(Trust::User, "cli", &g), &dec("auth", title), &st(), w).unwrap()).0;
    let a1 = user(c, "a1", T0);
    let a2 = user(c, "a2", T0);
    walk(c, T0 + 50 * D);
    let a3 = user(c, "a3", T0 + 50 * D); // expires at day 140; a1 and a2 at day 90
    walk(c, T0 + 60 * D);
    let b = written(sum_from(c, "s1", "w", "main", "sum-b", (&[a1, a2, a3], &[]), T0 + 60 * D)).0;
    walk(c, T0 + 89 * D);
    let cc = written(sum_from(c, "s1", "w", "main", "sum-c", (&[b], &[]), T0 + 89 * D)).0;
    // C forgotten under its own root, then the topic (a1 to a3, and B in the cascade), then C restored alone
    let w = T0 + 91 * D;
    walk(c, w);
    forget(c, Target::Id(cc), Trust::User, w);
    let o = forget(c, Target::Topic("auth"), Trust::User, w);
    assert_eq!(o, ForgetOutcome::Done { root_id: a3, forgotten: vec![a1, a2, a3], cascade: vec![(b, "sum-b".into())], superseded: vec![] });
    assert_eq!(policy::restore(c, "p", cc, &st(), w).unwrap(), RestoreOutcome::Restored(vec![cc]));
    // a1, a2 and B expired at day 90; a3, forgotten at day 91, stays until day 98
    let w = T0 + 97 * D + 12 * H;
    assert_eq!(prune_at(c, w), 3);
    assert!(exists(c, a3) && state(c, a3) == "forgotten");
    assert_eq!(sources(c, cc), [(a2, "a2".to_string()), (a3, "a3".to_string()), (b, "sum-b".to_string())], "one anchor, the existing forgotten revision and B");
    assert_eq!([a2, a3].map(|s| topic_of(c, cc, s)), [Some("auth".to_string()), Some("auth".to_string())]);
    let (_, titles) = policy::show(c, "p", cc).unwrap().unwrap();
    assert_eq!((titles.titles, titles.more), (vec!["a2".to_string(), "a3".to_string(), "sum-b".to_string()], 0));
    assert!(policy::eligible_source(c, "p", cc).unwrap().is_none(), "its forgotten ancestor still blocks it");
    assert_eq!(policy::restore(c, "p", a3, &st(), w).unwrap(), RestoreOutcome::Restored(vec![a3]));
    assert!(policy::eligible_source(c, "p", cc).unwrap().is_some());
    // a new revision, then forget and purge of the topic reach C
    let a4 = user(c, "a4", w);
    let o = forget(c, Target::Topic("auth"), Trust::User, w);
    assert_eq!(o, ForgetOutcome::Done { root_id: a4, forgotten: vec![a3, a4], cascade: vec![(cc, "sum-c".into())], superseded: vec![] });
    assert_eq!(policy::restore(c, "p", a4, &st(), w).unwrap(), RestoreOutcome::Restored(vec![a3, cc, a4]));
    assert_eq!([a3, a4, cc].map(|i| state(c, i)), ["superseded", "active", "active"]);
    let p = policy::purge(c, "p", Target::Topic("auth"), &st(), w).unwrap().unwrap();
    assert_eq!(p.deleted, vec![a3, a4, cc]);
    assert_eq!(naming(c, &[a1, a2, a3, a4, b, cc], "auth"), 0, "no row names a deleted row or the topic");
}

// ---- 0012 P4: retire and restore ----

/// A decision a (topic auth), checkpoint b built on a, checkpoint cc built on b; in a fresh database ids 1, 2 and 3.
fn lineage(c: &mut Connection) -> (i64, i64, i64) {
    let a = written(agent_dec(c, "auth", "rule", &gs("main", Some('a')), T0)).0;
    let b = agent_cp(c, "b", &[a], &st(), T0);
    let cc = agent_cp(c, "cc", &[b], &st(), T0);
    (a, b, cc)
}

/// A row that left active by an operation that no longer exists (a retirement of the old checkpoints): the state changes, the set of the others does not.
fn leave_active(c: &mut Connection, id: i64, w: i64) {
    c.execute("UPDATE memory SET state='superseded', state_changed_ms=?2, retired_ms=?2 WHERE id=?1", rusqlite::params![id, w]).unwrap();
}

type Tomb = (String, String, i64, i64);

fn tombstones(c: &Connection) -> Vec<Tomb> {
    let mut s = c.prepare("SELECT key_type, key, at_ms, until_ms FROM tombstone ORDER BY key_type, key").unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
}


/// Every memory row and tombstone: what a plan must leave unchanged.
fn snapshot(c: &Connection) -> (Vec<policy::Row>, Vec<Tomb>) {
    let mut s = c.prepare("SELECT project_id, id FROM memory ORDER BY id").unwrap();
    let ids: Vec<(String, i64)> = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    (ids.iter().map(|(p, id)| policy::row_any(c, p, *id).unwrap().unwrap()).collect(), tombstones(c))
}





// ---- 0012 P5: two-step forget ----

fn plan(c: &mut Connection, t: Target, trust: Trust, confirm: Option<&str>, w: i64) -> ForgetOutcome {
    policy::forget(c, "p", t, trust, confirm, &st(), w).unwrap()
}

fn token_of(o: &ForgetOutcome) -> String {
    match o {
        ForgetOutcome::Plan { token, .. } => token.clone(),
        other => panic!("expected a plan, got {other:?}"),
    }
}

#[test]
fn the_forget_token_is_a_sha256_prefix_of_the_affected_set_and_follows_only_that_set() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, b, cc) = lineage(c);
    assert_eq!([a, b, cc], [1, 2, 3]);
    // sha256("forget|p|id:1|1:active,2:active,3:active") and sha256("forget|p|topic:auth|1:active,2:active,3:active"), first 16
    let o = plan(c, Target::Id(a), Trust::User, None, T0);
    assert_eq!(o, ForgetOutcome::Plan { others: vec![b, cc], token: "328f767dfb7d142e".into(), changed: false });
    assert_eq!(token_of(&plan(c, Target::Topic("AUTH"), Trust::User, None, T0)), "7a3e6a9dfa6c9384");
    let t0 = token_of(&o);
    let tok = |c: &mut Connection| token_of(&plan(c, Target::Id(a), Trust::User, None, T0));
    // an unrelated row changes nothing
    let u = agent_cp(c, "unrelated", &[], &st(), T0);
    leave_active(c, u, T0);
    assert_eq!(tok(c), t0);
    // a descendant changes state
    leave_active(c, cc, T0);
    let t1 = tok(c);
    assert_ne!(t1, t0);
    // a descendant is added, then removed (forgotten under its own root)
    let dd = agent_cp(c, "dd", &[b], &st(), T0);
    let t2 = tok(c);
    assert_ne!(t2, t1);
    assert!(matches!(forget(c, Target::Id(dd), Trust::User, T0), ForgetOutcome::Done { .. }));
    assert_eq!(tok(c), t1, "the same set gives the same token");
}

#[test]
fn a_forget_plan_marks_nothing_and_a_matching_token_marks() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, b, cc) = lineage(c);
    // no token and no others: marks at once
    let solo = agent_cp(c, "solo", &[], &st(), T0);
    assert_eq!(plan(c, Target::Id(solo), Trust::User, None, T0), ForgetOutcome::Done { root_id: solo, forgotten: vec![solo], cascade: vec![], superseded: vec![] });
    let before = snapshot(c);
    let token = token_of(&plan(c, Target::Id(a), Trust::User, None, T0 + H));
    assert_eq!(snapshot(c), before, "a plan changes no memory row and writes no tombstone");
    // the unchanged-set control: the token marks as today
    let out = plan(c, Target::Id(a), Trust::User, Some(&token), T0 + H);
    assert_eq!(out, ForgetOutcome::Done { root_id: a, forgotten: vec![a], cascade: vec![(b, "b".into()), (cc, "cc".into())], superseded: vec![] });
    assert!(tombstones(c).iter().any(|t| t.0 == "topic" && t.1 == "auth"), "the confirmed forget writes its tombstone");
}

/// A4: plan forget(A) with descendant B; B then leaves the set (forgotten under its own root, pruned or purged); the old
/// token gives a changed plan with no others and marks nothing; the new token marks.
#[test]
fn an_old_token_after_its_descendant_left_gives_a_changed_plan_with_no_others() {
    for way in ["forgotten", "pruned", "purged"] {
        let mut d = db();
        let c = &mut d.conn;
        let a = written(agent_dec(c, "auth", "rule", &gs("main", Some('a')), T0)).0;
        let b = agent_cp(c, "b", &[a], &st(), T0);
        let ForgetOutcome::Plan { others, token, changed: false } = plan(c, Target::Id(a), Trust::User, None, T0) else { panic!("{way}") };
        assert_eq!(others, [b]);
        let w = match way {
            "forgotten" => {
                assert!(matches!(forget(c, Target::Id(b), Trust::User, T0), ForgetOutcome::Done { root_id, .. } if root_id == b));
                T0
            }
            "pruned" => {
                prune_at(c, T0 + 38 * D);
                T0 + 38 * D
            }
            _ => {
                policy::purge(c, "p", Target::Id(b), &st(), T0).unwrap().unwrap();
                T0
            }
        };
        assert_eq!(exists(c, b), way == "forgotten", "{way}");
        let before = snapshot(c);
        let o = plan(c, Target::Id(a), Trust::User, Some(&token), w);
        assert!(matches!(&o, ForgetOutcome::Plan { others, token: t, changed: true } if others.is_empty() && *t != token), "{way}: {o:?}");
        assert_eq!(snapshot(c), before, "{way}: nothing marked");
        assert!(matches!(plan(c, Target::Id(a), Trust::User, Some(&token_of(&o)), w), ForgetOutcome::Done { .. }), "{way}");
        assert_eq!(state(c, a), "forgotten");
    }
}

#[test]
fn a_descendant_written_between_plan_and_confirm_gives_a_changed_plan() {
    let mut d = db();
    let c = &mut d.conn;
    let a = written(agent_dec(c, "auth", "rule", &gs("main", Some('a')), T0)).0;
    let b = agent_cp(c, "b", &[a], &st(), T0);
    let token = token_of(&plan(c, Target::Topic("auth"), Trust::User, None, T0));
    let late = agent_cp(c, "late", &[b], &st(), T0);
    let o = plan(c, Target::Topic("auth"), Trust::User, Some(&token), T0);
    assert!(matches!(&o, ForgetOutcome::Plan { others, changed: true, .. } if others == &vec![b, late]), "{o:?}");
    assert_eq!([a, b, late].map(|i| state(c, i)), ["active", "active", "active"]);
}

#[test]
fn the_agent_refusals_hold_on_the_plan_and_on_the_confirming_call() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    // a target that is not live: the user gets a plan, the agent not found with or without that token
    let x1 = sum_id(c, "s1", "w", "main", "sum-x1", &[], T0);
    let x2 = written(sum_from(c, "s1", "w", "main", "sum-x2", (&[x1], &[x1]), T0)).0;
    let ForgetOutcome::Plan { others, token, .. } = plan(c, Target::Id(x1), Trust::User, None, T0) else { panic!() };
    assert_eq!(others, [x2]);
    for confirm in [None, Some(token.as_str())] {
        assert_eq!(plan(c, Target::Id(x1), Trust::Agent, confirm, T0), ForgetOutcome::NotFound, "{confirm:?}");
    }
    // a user decision with an agent descendant: not allowed on both calls
    let u = written(policy::write_decision(c, &origin(Trust::User, "cli", &g), &dec("u", "user rule"), &st(), T0).unwrap()).0;
    agent_cp(c, "on u", &[u], &st(), T0);
    let token = token_of(&plan(c, Target::Id(u), Trust::User, None, T0));
    for confirm in [None, Some(token.as_str())] {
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
    let src = [dec_id];
    // the checkpoints of the retired writer, left in place with their event ids
    let cascaded = Legacy { event_id: Some("c-2"), ..Legacy::new("s1", "built on the rule", &src) }.seed(&d.conn, T0);
    let lone = Legacy { event_id: Some("c-1"), ..Legacy::new("s1", "alone", &[]) }.seed(&d.conn, T0);
    forget(&mut d.conn, Target::Id(dec_id), Trust::Agent, T0 + H);
    forget(&mut d.conn, Target::Id(lone), Trust::Agent, T0 + H);
    let mut want: Vec<(String, String)> = ["c-1", "c-2", "d-1"].iter().map(|e| ("event".to_string(), policy::event_key(e))).collect();
    want.push(("topic".into(), "auth".into()));
    want.sort();
    assert!(keys(&d.conn) == want, "digests for both kinds and the cascaded checkpoint; the topic tombstone unchanged");
    assert!(keys(&d.conn).iter().filter(|k| k.0 == "event").all(|k| policy::is_event_key(&k.1)));
    // the same ids replay forgotten
    let t = T0 + 2 * H;
    assert_eq!(policy::write_decision(&mut d.conn, &o, &dec_e("auth", "rule", "d-1"), &st(), t).unwrap(), Outcome::Forgotten);
    // restore removes the digests: the same payload replays the row, another payload is a conflict
    assert_eq!(policy::restore(&mut d.conn, "p", dec_id, &st(), t).unwrap(), RestoreOutcome::Restored(vec![dec_id, cascaded]));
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
/// with sources between rows. Returns (id, due by the independent reading) for every row.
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
    for (i, (id, _)) in out.iter().enumerate() {
        if i % 7 == 0 && i >= 3 {
            for (k, parent) in [out[i - 1].0, out[i - 3].0].into_iter().enumerate() {
                tx.execute("INSERT INTO memory_source(memory_id, source_id, source_topic, source_title) VALUES (?1, ?2, ?3, 'p')", rusqlite::params![id, parent, (k == 1).then_some("topic")]).unwrap();
            }
        }
    }
    tx.commit().unwrap();
    out
}

/// The prune as it was before U129 (one scan of the table for each step), kept as the independent reference for the rows and links (the segregation and restoration marks it also deleted went with the retired summarizer, and the migration drops every one).
fn reference_prune(c: &mut Connection, now: i64, g: i64, sg: i64) {
    let gone = "(m.expires_ms + ?1 <= ?2 OR (m.state <> 'active' AND
        coalesce(CASE WHEN m.state = 'superseded' AND (m.standing = 1 OR m.decision_retired = 1) THEN m.retired_ms END, m.state_changed_ms, m.created_ms)
        + CASE WHEN m.standing = 1 AND m.state = 'superseded' THEN ?4 ELSE ?1 END <= ?2))";
    let gone_e = gone.replace("m.", "e.");
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let args = rusqlite::params![g, now, 0, sg];
    let ids: Vec<i64> = tx.prepare(&format!("SELECT m.id FROM memory m NOT INDEXED WHERE {gone} ORDER BY m.seq")).unwrap().query_map(args, |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let mut link = tx
        .prepare(&format!(
            "INSERT INTO memory_source(memory_id, source_id, source_topic, source_title)
             SELECT c.memory_id, p.source_id, p.source_topic, p.source_title FROM memory_source c JOIN memory_source p ON p.memory_id = c.source_id
             WHERE c.source_id = ?3 AND (p.source_topic IS NOT NULL OR EXISTS(SELECT 1 FROM memory e WHERE e.id = p.source_id AND NOT {gone_e}))
             ON CONFLICT(memory_id, source_id) DO NOTHING"
        ))
        .unwrap();
    for m in &ids {
        link.execute(rusqlite::params![g, now, m, sg]).unwrap();
    }
    drop(link);
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let children: Vec<i64> = tx.prepare(&format!("SELECT DISTINCT memory_id FROM memory_source WHERE source_id IN ({list})")).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    tx.execute(&format!("DELETE FROM memory WHERE id IN (SELECT id FROM memory m WHERE {gone})"), args).unwrap();
    membaton::db::trim_missing_sources(&tx, Some(&children)).unwrap();
    tx.commit().unwrap();
}

type Dump = (Vec<i64>, Vec<(i64, i64, Option<String>, String)>);

fn dump(c: &Connection) -> Dump {
    let q = |sql: &str| c.prepare(sql).unwrap();
    let ids = q("SELECT id FROM memory ORDER BY id").query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let src = q("SELECT memory_id, source_id, source_topic, source_title FROM memory_source ORDER BY 1, 2").query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect();
    (ids, src)
}

#[test]
fn the_prune_takes_exactly_the_rows_the_rule_names_and_links_and_trims_as_the_reference_does_at_every_boundary() {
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
    assert_eq!(real_dump.0, kept, "exactly the rows the rule leaves");
    assert_eq!(real_dump, ref_dump, "links as the reference leaves them");
    assert!(real_dump.1.iter().any(|s| s.2.is_none()), "setup: links survive for the rows kept");
}

#[test]
fn a_prune_past_the_usual_parameter_count_relinks_deletes_and_leaves_the_rest_as_one_bound_list() {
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
        c.execute("INSERT INTO memory_source(memory_id, source_id, source_topic, source_title) VALUES (?1, ?2, NULL, 'parent'), (?3, ?1, NULL, 'middle')", [middle, parent, child]).unwrap();
    }
    let tx = c.transaction().unwrap();
    let many: Vec<i64> = (0..40_000).map(|_| raw_row(&tx, now, g, &old)).collect();
    tx.commit().unwrap();
    walk(c, now);
    let PruneOutcome::Done { deleted, .. } = policy::prune(c, &loaded(st()), now, false).unwrap() else { panic!() };
    assert_eq!(deleted, many.len() + 1, "every due row, however many");
    assert!(exists(c, parent) && exists(c, child) && !exists(c, middle) && !exists(c, many[0]) && !exists(c, many[39_999]));
    assert_eq!(sources(c, child), [(parent, "parent".to_string()), (middle, "middle".to_string())], "the middle row's parent reaches its child, and the child keeps its row naming the deleted one");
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
    // a real failure inside the transaction, after the rows and links were already changed
    real.conn.execute_batch("CREATE TEMP TRIGGER stop_prune BEFORE DELETE ON tombstone BEGIN SELECT RAISE(ABORT, 'stop'); END").unwrap();
    assert!(policy::prune(&mut real.conn, &loaded(st()), now, false).is_err());
    assert_eq!(dump(&real.conn), before, "rolled back whole: rows and links");
    real.conn.execute_batch("DROP TRIGGER stop_prune").unwrap();
    assert!(matches!(policy::prune(&mut real.conn, &loaded(st()), now, false).unwrap(), PruneOutcome::Done { .. }));
    reference_prune(&mut reference.conn, now, g, sg);
    assert_eq!(dump(&real.conn), dump(&reference.conn), "the later prune does exactly the work the reference does");
    let tombs: i64 = real.conn.query_row("SELECT count(*) FROM tombstone", [], |r| r.get(0)).unwrap();
    assert_eq!(tombs, 0);
}

#[test]
fn the_due_rows_are_relinked_in_ascending_seq_even_when_their_ids_run_the_other_way() {
    let now = T0 + 100 * D;
    let (g, sg) = (policy::ms(st().retention_grace), policy::ms(st().retention_standing_grace));
    let build = |c: &Connection| -> (i64, i64, i64, i64) {
        let old = Raw { state: "superseded", expires: now - 2 * g, changed: Some(now - 2 * g), standing: 0, retired_decision: 0, retired: None };
        let live = Raw { state: "active", expires: now + g, changed: None, standing: 0, retired_decision: 0, retired: None };
        // ids: child, newer due row, older due row, parent; seqs run the other way for the two due rows
        let (child, newer, older, parent) = (raw_row(c, now, g, &live), raw_row(c, now, g, &old), raw_row(c, now, g, &old), raw_row(c, now, g, &live));
        c.execute("UPDATE memory SET seq = seq + 100000 WHERE id = ?1", [newer]).unwrap();
        let (sn, so): (i64, i64) = (c.query_row("SELECT seq FROM memory WHERE id = ?1", [newer], |r| r.get(0)).unwrap(), c.query_row("SELECT seq FROM memory WHERE id = ?1", [older], |r| r.get(0)).unwrap());
        assert!(sn > so && newer < older, "setup: the id order and the seq order of the two due rows differ");
        for (m, s, t) in [(child, newer, "newer"), (newer, older, "older"), (older, parent, "parent")] {
            c.execute("INSERT INTO memory_source(memory_id, source_id, source_topic, source_title) VALUES (?1, ?2, NULL, ?3)", rusqlite::params![m, s, t]).unwrap();
        }
        (child, newer, older, parent)
    };
    let (mut real, mut reference) = (db(), db());
    let (child, newer, older, parent) = build(&real.conn);
    assert_eq!((child, newer, older, parent), build(&reference.conn));
    walk(&real.conn, now);
    walk(&reference.conn, now);
    assert!(matches!(policy::prune(&mut real.conn, &loaded(st()), now, false).unwrap(), PruneOutcome::Done { deleted: 2, .. }));
    reference_prune(&mut reference.conn, now, g, sg);
    assert_eq!(dump(&real.conn), dump(&reference.conn));
    // the older due row first: its parent reaches the newer one, which then passes it on to the child (the other order would lose it)
    let child_sources: Vec<i64> = dump(&real.conn).1.iter().filter(|s| s.0 == child).map(|s| s.1).collect();
    assert_eq!(child_sources, [newer, parent], "the child keeps its row naming the deleted one and gains exactly the surviving ancestor");
    assert!(!child_sources.contains(&older));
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
