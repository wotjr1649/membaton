use crate::common;
use common::*;
use membaton::policy::{self, ForgetOutcome, Origin, Outcome, PruneOutcome, PurgeOutcome, RestoreOutcome, RetentionOutcome, RetireOutcome, RetentionPlan, Shift, Target, Trust};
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

fn agent_cp(c: &mut Connection, goal: &str, src: &[i64], s: &Settings, w: i64) -> i64 {
    written(policy::write_checkpoint(c, &origin(Trust::Agent, "s1", &gs("main", Some('a'))), &cp(goal, src), s, w).unwrap()).0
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
        last = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some(c)), t)).0;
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
fn a_source_that_is_not_live_or_from_another_project_is_rejected() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let other = policy::Origin { project_id: "q", ..origin(Trust::Agent, "s9", &g) };
    let (foreign, _) = written(policy::write_decision(&mut d.conn, &other, &dec("auth", "q rule"), &st(), T0).unwrap());
    let (gone, _) = written(agent_dec(&mut d.conn, "old", "forgotten", &g, T0));
    forget(&mut d.conn, Target::Id(gone), Trust::Agent, T0);
    let (old, _) = written(agent_dec(&mut d.conn, "exp", "expires", &g, T0));
    walk(&d.conn, T0 + 91 * D);
    let (ok, _) = written(agent_dec(&mut d.conn, "new", "fine", &g, T0 + 91 * D));
    for bad in [foreign, gone, old, 999_999] {
        let o = policy::write_checkpoint(&mut d.conn, &origin(Trust::Agent, "s1", &g), &cp("x", &[ok, bad]), &st(), T0 + 91 * D).unwrap();
        assert!(matches!(&o, Outcome::Rejected(m) if m.contains(&bad.to_string())), "{bad}: {o:?}");
    }
    agent_cp(&mut d.conn, "x", &[ok], &st(), T0 + 91 * D);
    // a foreign id is "not found" for lookups too
    assert!(policy::get(&d.conn, "p", foreign, T0 + 91 * D).unwrap().is_none());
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
    assert_eq!((rc.verified_ms, rc.expires_ms), (T0 + 10 * D, T0 + 100 * D));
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
    let s = Settings { checkpoints_per_worktree: Cap::Limit(2), ..st() };
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "zebrasecret rule", &gs("main", Some('a')), T0));
    let c1 = agent_cp(&mut d.conn, "c1", &[dec_id], &s, T0);
    let c2 = agent_cp(&mut d.conn, "c2", &[dec_id], &s, T0);
    forget(&mut d.conn, Target::Id(c1), Trust::Agent, T0);
    let c3 = agent_cp(&mut d.conn, "c3", &[], &s, T0);
    let c4 = agent_cp(&mut d.conn, "c4", &[], &s, T0);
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
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..st() };
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &gs("main", Some('a')), T0));
    let c1 = agent_cp(&mut d.conn, "c1", &[dec_id], &s, T0);
    let c2 = agent_cp(&mut d.conn, "c2", &[c1], &s, T0);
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
    for (first, second, moves) in [(Some('a'), None, false), (None, Some('b'), false), (None, None, false), (Some('a'), Some('a'), false), (Some('a'), Some('b'), true)] {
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
fn over_limit_fields_are_rejected_with_the_excess() {
    let mut d = db();
    let g = gs("main", None);
    let long = "가".repeat(81);
    let o = agent_dec(&mut d.conn, "auth", &long, &g, T0);
    assert!(matches!(&o, Outcome::TooLong(e) if e[0].field == "title" && e[0].actual == 81), "{o:?}");
    let goal = "x".repeat(121);
    let o = policy::write_checkpoint(&mut d.conn, &origin(Trust::Agent, "s", &g), &cp(&goal, &[]), &st(), T0).unwrap();
    assert!(matches!(&o, Outcome::TooLong(e) if e[0].field == "goal"), "{o:?}");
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
    written(w(&mut d.conn, Trust::Agent, "a")); // an existing topic is not a new topic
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
    let (id, rev) = written(write(&mut d.conn, &bad, "t3"));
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

fn live_checkpoints(c: &Connection) -> i64 {
    c.query_row("SELECT count(*) FROM memory WHERE kind='checkpoint' AND state='active'", [], |r| r.get(0)).unwrap()
}

/// An invalid checkpoint limit never evicts and refuses a write that would raise the worktree's live count, atomically:
/// nothing is stored, no sequence number or source link is left, existing rows stay. A replay is not an increase. Off
/// evicts nothing and refuses nothing.
#[test]
fn the_checkpoint_limit_off_evicts_nothing_and_invalid_refuses_net_increases_atomically() {
    // off: more than the old default of 300, none forgotten, none refused
    let mut d = db();
    let off = Settings { checkpoints_per_worktree: Cap::Off, ..st() };
    for i in 0..320 {
        agent_cp(&mut d.conn, &format!("c{i}"), &[], &off, T0);
    }
    assert_eq!(live_checkpoints(&d.conn), 320);
    // invalid: the same 320 stay (no count eviction), and nothing more is added, from the agent path
    let bad = Settings { checkpoints_per_worktree: Cap::Invalid, ..st() };
    let g = gs("main", Some('a'));
    let write = |c: &mut Connection, goal: &str, src: &[i64], event: Option<&str>| {
        policy::write_checkpoint(c, &origin(Trust::Agent, "s1", &g), &policy::CheckpointInput { event_id: event, ..cp(goal, src) }, &bad, T0).unwrap()
    };
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "rule", &g, T0));
    let before = trace(&d.conn);
    let o = write(&mut d.conn, "more", &[dec_id], None);
    assert!(matches!(&o, Outcome::LimitInvalid(m) if m.contains("limits.checkpoints_per_worktree") && !m.to_lowercase().contains("forget")), "{o:?}");
    assert_eq!(trace(&d.conn), before, "no row, source link, tombstone or sequence number from the refused write");
    assert_eq!(live_checkpoints(&d.conn), 320, "and nothing evicted");
    // a write with the same event id that already exists is a replay, not an increase
    let mut e = db();
    let ev = policy::CheckpointInput { event_id: Some("ev-1"), ..cp("kept", &[]) };
    let (first, _) = written(policy::write_checkpoint(&mut e.conn, &origin(Trust::Agent, "s1", &g), &ev, &st(), T0).unwrap());
    let again = policy::write_checkpoint(&mut e.conn, &origin(Trust::Agent, "s1", &g), &ev, &bad, T0 + H).unwrap();
    assert!(matches!(again, Outcome::Written { id, replayed: true, .. } if id == first), "{again:?}");
    // another worktree has its own count: an increase there is refused as well
    let o = policy::write_checkpoint(&mut e.conn, &policy::Origin { worktree_id: "w2", ..origin(Trust::Agent, "s1", &g) }, &cp("elsewhere", &[]), &bad, T0).unwrap();
    assert!(matches!(o, Outcome::LimitInvalid(_)), "{o:?}");
    assert_eq!(live_checkpoints(&e.conn), 1);
}

/// The summarizer's write is in the caller's transaction and supersedes rows in it: under an invalid limit it is refused
/// unless it supersedes a live checkpoint of the same worktree (then the count does not rise).
#[test]
fn an_invalid_checkpoint_limit_refuses_a_summary_write_unless_it_supersedes_a_live_checkpoint_of_its_worktree() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let bad = Settings { checkpoints_per_worktree: Cap::Invalid, ..st() };
    let o = origin(Trust::Agent, "s1", &g);
    let other = policy::Origin { worktree_id: "w2", ..origin(Trust::Agent, "s2", &g) };
    let live = agent_cp(&mut d.conn, "live", &[], &st(), T0);
    let elsewhere = written(policy::write_checkpoint(&mut d.conn, &other, &cp("elsewhere", &[]), &st(), T0).unwrap()).0;
    let gone = agent_cp(&mut d.conn, "to-supersede", &[], &st(), T0);
    d.conn.execute("UPDATE memory SET state='superseded' WHERE id=?1", [gone]).unwrap();
    let expired = agent_cp(&mut d.conn, "to-expire", &[], &st(), T0);
    d.conn.execute("UPDATE memory SET expires_ms=?2 WHERE id=?1", [expired, T0 + 5]).unwrap();
    let write = |c: &mut Connection, goal: &str, supersede: &[i64]| {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let out = policy::write_checkpoint_in(&tx, &o, &cp(goal, &[]), &bad, T0 + H, supersede).unwrap();
        tx.commit().unwrap();
        out
    };
    let before = trace(&d.conn);
    // nothing to supersede, a row of another worktree, an already superseded row and an expired one free no room
    for (name, ids) in [("none", vec![]), ("other worktree", vec![elsewhere]), ("superseded", vec![gone]), ("expired", vec![expired]), ("unknown id", vec![9999])] {
        let out = write(&mut d.conn, name, &ids);
        assert!(matches!(&out, Outcome::LimitInvalid(m) if m.contains("limits.checkpoints_per_worktree")), "{name}: {out:?}");
        assert_eq!(trace(&d.conn), before, "{name}: atomic");
    }
    // one live checkpoint of this worktree superseded in the same transaction: the count stays, the old row is superseded
    let live_before = live_checkpoints(&d.conn);
    let (id, _) = written(write(&mut d.conn, "replacement", &[live]));
    assert_eq!(state(&d.conn, live), "superseded");
    assert_eq!(state(&d.conn, id), "active");
    assert_eq!(live_checkpoints(&d.conn), live_before, "net zero");
    assert_eq!(state(&d.conn, elsewhere), "active", "other worktrees untouched");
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
fn retention_apply_shortens_lengthens_clamps_and_leaves_other_rows() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let short = Settings { retention_checkpoint: std::time::Duration::from_secs(3600), ..st() };
    let (a, _) = written(agent_dec(&mut d.conn, "a", "rule", &g, T0));
    let (v1, _) = written(agent_dec(&mut d.conn, "s", "v1", &g, T0));
    let (v2, _) = written(agent_dec(&mut d.conn, "s", "v2", &g, T0));
    let (f, _) = written(agent_dec(&mut d.conn, "f", "forgotten", &g, T0));
    forget(&mut d.conn, Target::Id(f), Trust::User, T0);
    let c1 = agent_cp(&mut d.conn, "old", &[], &st(), T0);
    let e = agent_cp(&mut d.conn, "expired", &[], &short, T0);
    let now = T0 + 10 * D;
    walk(&d.conn, now);
    let c2 = agent_cp(&mut d.conn, "new", &[], &st(), now);
    let before: Vec<i64> = [v1, f, e].iter().map(|&id| row(&d.conn, id).expires_ms).collect();
    let s2 = Settings { retention_decision: std::time::Duration::from_secs(120 * 86_400), retention_checkpoint: std::time::Duration::from_secs(7 * 86_400), ..st() };
    let want = RetentionPlan { decision: Shift { earlier: 0, later: 2, hidden: 0 }, checkpoint: Shift { earlier: 1, later: 0, hidden: 1 }, handoff: Shift::default() };
    assert_eq!(policy::retention_apply(&mut d.conn, &s2, now, None).unwrap(), RetentionOutcome::Plan(want));
    assert_eq!(row(&d.conn, a).expires_ms, T0 + 90 * D, "the plan changes nothing");
    let wrong = RetentionPlan { checkpoint: Shift { hidden: 2, ..want.checkpoint }, ..want };
    assert_eq!(policy::retention_apply(&mut d.conn, &s2, now, Some(&wrong)).unwrap(), RetentionOutcome::Changed);
    assert_eq!(row(&d.conn, c1).expires_ms, T0 + 30 * D, "a refused apply changes nothing");
    assert_eq!(policy::retention_apply(&mut d.conn, &s2, now, Some(&want)).unwrap(), RetentionOutcome::Applied(want));
    assert_eq!(row(&d.conn, a).expires_ms, T0 + 120 * D, "lengthened");
    assert_eq!(row(&d.conn, v2).expires_ms, T0 + 120 * D);
    assert_eq!(row(&d.conn, c1).expires_ms, now, "clamped to now: hidden at once");
    assert!(!visible(&d.conn, c1, now));
    assert_eq!(row(&d.conn, c2).expires_ms, now + 7 * D, "shortened");
    let after: Vec<i64> = [v1, f, e].iter().map(|&id| row(&d.conn, id).expires_ms).collect();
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

/// A summarizer-style write in its own transaction: event id `eid` (also the goal), session `sess`, worktree `wt`, `sources` as
/// its direct sources (provenance check) and `supersede` the rows it supersedes (empty: rule 2 or 3).
fn sum_from(c: &mut Connection, sess: &str, wt: &str, branch: &str, eid: &str, (sources, supersede): (&[i64], &[i64]), w: i64) -> Outcome {
    let g = gs(branch, Some('a'));
    let mut o = origin(Trust::Agent, sess, &g);
    o.worktree_id = wt;
    let input = policy::CheckpointInput { event_id: Some(eid), ..cp(eid, sources) };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_checkpoint_in(&tx, &o, &input, &st(), w, supersede).unwrap();
    tx.commit().unwrap();
    out
}

fn sum_cp(c: &mut Connection, sess: &str, wt: &str, branch: &str, eid: &str, supersede: &[i64], w: i64) -> Outcome {
    sum_from(c, sess, wt, branch, eid, (&[], supersede), w)
}

fn sum_id(c: &mut Connection, sess: &str, wt: &str, branch: &str, eid: &str, supersede: &[i64], w: i64) -> i64 {
    written(sum_cp(c, sess, wt, branch, eid, supersede, w)).0
}

#[test]
fn a_summarizer_write_supersedes_exactly_the_rows_it_is_given_while_still_active() {
    let mut d = db();
    let c = &mut d.conn;
    let agent = agent_cp(c, "agent row", &[], &st(), T0);
    let (b1, c1) = (sum_id(c, "s2", "w", "main", "sum-b1", &[], T0), sum_id(c, "s1", "w2", "main", "sum-c1", &[], T0));
    let a1 = sum_id(c, "s1", "w", "main", "sum-a1", &[], T0);
    // a row of the session written after the inputs were read (during the run) is not in the set
    let during = agent_cp(c, "written during the run", &[], &st(), T0);
    let a2 = sum_id(c, "s1", "w", "main", "sum-a2", &[agent, a1], T0 + 1);
    assert_eq!((state(c, agent), state(c, a1), state(c, a2)), ("superseded".into(), "superseded".into(), "active".into()), "the agent and summary rows of the set");
    assert_eq!(row(c, a1).state_changed_ms, Some(T0 + 1));
    for id in [b1, c1, during] {
        assert_eq!(state(c, id), "active", "another session's, another worktree's and a later row stay");
    }
    // rules 2 and 3 (an empty set) supersede nothing
    let a3 = sum_id(c, "s1", "w", "main", "sum-a3", &[], T0 + 2);
    assert_eq!((state(c, a2), state(c, a3)), ("active".into(), "active".into()));
    let late = agent_cp(c, "late agent row", &[], &st(), T0);
    // a row of the set that is no longer active (here a1, already superseded) keeps its state and timestamp
    let a4 = sum_id(c, "s1", "w", "main", "sum-a4", &[a1, a2, a3, during], T0 + 3);
    assert_eq!([a2, a3, during, a4, late].map(|id| state(c, id)), ["superseded", "superseded", "superseded", "active", "active"], "the later agent row is not in the set and stays");
    assert_eq!(row(c, a1).state_changed_ms, Some(T0 + 1));
    // a retransmitted event id is a replay: it supersedes nothing, whatever the set
    assert!(matches!(sum_cp(c, "s1", "w", "main", "sum-a1", &[a4, late], T0 + 4), Outcome::Written { replayed: true, id, .. } if id == a1));
    assert_eq!((state(c, a4), state(c, late)), ("active".into(), "active".into()));
    // the superseded rows leave recall, id lookup and injection; the live ones stay
    let live: Vec<String> = policy::live(c, "p", T0 + 5, "m.kind = 'checkpoint'", &[]).unwrap().into_iter().map(|r| r.title).collect();
    assert_eq!(live, ["sum-b1", "sum-c1", "late agent row", "sum-a4"]);
    assert!(!visible(c, a1, T0 + 5) && !visible(c, a2, T0 + 5) && visible(c, a4, T0 + 5));
    assert_eq!(membaton::search::list(c, &membaton::search::Params { project_id: "p", now_ms: T0 + 5, limit: 10 }, &membaton::search::Filter { kinds: &[], worktree_id: None, since_ms: None }).unwrap().len(), 4);
}

#[test]
fn a_superseded_checkpoint_is_not_served_as_a_selected_head_or_a_delta() {
    use membaton::inject::{self, StartCtx};
    use membaton::scope::Host;
    let mut d = db();
    let c = &mut d.conn;
    let old = sum_id(c, "s1", "w", "feat", "sum-old", &[], T0);
    let new = sum_id(c, "s1", "w", "main", "sum-new", &[old], T0 + 1);
    for sid in ["viewer", "stale"] {
        c.execute(
            "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq)
             VALUES ('claude', ?1, 'w', 'p', 'x', 0, 0, 0, 0)",
            [sid],
        )
        .unwrap();
    }
    // a decision, so a successful start is told from an empty one
    insert_decision(c, "p", policy::next_seq(c).unwrap(), "t", "a decision", "body", T0 + 30 * D);
    let ses = membaton::scope::load_session(c, Host::Claude, "viewer").unwrap().unwrap();
    let git = gs("feat", Some('a'));
    let text = inject::session_start(c, &StartCtx { session: &ses, git: &git, settings: &st() }, Default::default(), None, None, false, T0 + 2).unwrap();
    assert!(text.contains("a decision") && !text.contains("Goal:") && !text.contains("sum-old") && !text.contains("sum-new"), "a start carries the decision and no checkpoint: {text}");
    // the delta of a session that selected the live head carries it, and never the superseded one
    select_head(c, "claude", "viewer", new);
    c.execute("UPDATE session SET cursor_seq=0 WHERE session_id='viewer'", []).unwrap();
    let ses = membaton::scope::load_session(c, Host::Claude, "viewer").unwrap().unwrap();
    let ans = inject::prompt_answer(c, &inject::PromptCtx { session: &ses, settings: &st(), git: None, record: Default::default() }, T0 + 3).unwrap();
    assert!(ans.output.contains("sum-new") && !ans.output.contains("sum-old"), "{}", ans.output);
    // a session whose selection is the superseded row gets nothing of it
    select_head(c, "claude", "stale", old);
    let ses = membaton::scope::load_session(c, Host::Claude, "stale").unwrap().unwrap();
    let ans = inject::prompt_answer(c, &inject::PromptCtx { session: &ses, settings: &st(), git: None, record: Default::default() }, T0 + 4).unwrap();
    assert!(!ans.output.contains("sum-old"), "{}", ans.output);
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
    let refused = sum_from(c, "s1", "w", "main", "sum-g1", (&[cc], &[]), T0 + 2 * H);
    assert!(matches!(&refused, Outcome::Rejected(m) if m.contains(&cc.to_string())), "{refused:?}");
    assert!(matches!(policy::restore(c, "p", ra, &st(), T0 + 2 * H).unwrap(), RestoreOutcome::Restored(_)));
    assert!(policy::eligible_source(c, "p", b).unwrap().is_some());
    assert!(policy::eligible_source(c, "p", cc).unwrap().is_some());
    let accepted = sum_from(c, "s1", "w", "main", "sum-g2", (&[cc], &[]), T0 + 2 * H);
    assert!(matches!(accepted, Outcome::Written { .. }), "{accepted:?}");
}

#[test]
fn eviction_and_prune_of_an_ancestor_do_not_block_and_an_expired_active_row_is_forgotten_in_the_cascade() {
    let mut d = db();
    // a limit-evicted ancestor (no root) does not block
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..st() };
    let c1 = agent_cp(&mut d.conn, "c1", &[], &s, T0);
    let c2 = agent_cp(&mut d.conn, "c2", &[c1], &s, T0);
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
fn the_provenance_check_accepts_superseded_and_refuses_forgotten_ineligible_and_missing_sources() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    let x1 = sum_id(c, "s1", "w", "main", "sum-x1", &[], T0);
    sum_id(c, "s1", "w", "main", "sum-x2", &[x1], T0);
    assert_eq!(state(c, x1), "superseded");
    assert!(matches!(sum_from(c, "s1", "w", "main", "sum-y", (&[x1], &[]), T0 + 1), Outcome::Written { .. }), "superseded is accepted");
    // the MCP check is unchanged: live sources only
    let o = policy::write_checkpoint(c, &origin(Trust::Agent, "s1", &g), &cp("z", &[x1]), &st(), T0 + 1).unwrap();
    assert!(matches!(&o, Outcome::Rejected(m) if m.contains(&x1.to_string())), "{o:?}");
    // forgotten, ineligible (a forgotten ancestor, its own row restored) and missing
    let a = written(agent_dec(c, "auth", "rule", &g, T0)).0;
    let b = agent_cp(c, "b", &[a], &st(), T0);
    let ForgetOutcome::Done { root_id: rb, .. } = forget(c, Target::Id(b), Trust::User, T0 + H) else { panic!() };
    let ForgetOutcome::Done { root_id: ra, .. } = forget(c, Target::Id(a), Trust::User, T0 + H) else { panic!() };
    let refused = |c: &mut Connection, id: i64, eid: &str| matches!(sum_from(c, "s1", "w", "main", eid, (&[id], &[]), T0 + 2 * H), Outcome::Rejected(_));
    assert!(refused(c, b, "sum-f1"), "forgotten");
    policy::restore(c, "p", rb, &st(), T0 + 2 * H).unwrap();
    assert!(refused(c, b, "sum-f2"), "active but its ancestor is forgotten");
    assert!(refused(c, 999_999, "sum-f3"), "missing");
    policy::restore(c, "p", ra, &st(), T0 + 2 * H).unwrap();
    let w = sum_from(c, "s1", "w", "main", "sum-f4", (&[b], &[]), T0 + 2 * H);
    assert!(matches!(w, Outcome::Written { .. }), "{w:?}");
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

#[test]
fn a_summarizer_write_retires_its_previous_row_before_the_limit_eviction() {
    // the limit-1 worktree: the agent's own previous row A is superseded (and stays eligible), not evicted
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..st() };
    let write = |c: &mut Connection, eid: &str, sources: &[i64], supersede: &[i64], w: i64| {
        let g = gs("main", Some('a'));
        let o = origin(Trust::Agent, "s1", &g);
        let input = policy::CheckpointInput { event_id: Some(eid), ..cp(eid, sources) };
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let out = policy::write_checkpoint_in(&tx, &o, &input, &s, w, supersede).unwrap();
        tx.commit().unwrap();
        out
    };
    let mut d = db();
    let c = &mut d.conn;
    let a = agent_cp(c, "A", &[], &s, T0);
    // a rejected write changes nothing
    assert!(matches!(write(c, "sum-bad", &[999_999], &[a], T0 + 1), Outcome::Rejected(_)));
    assert_eq!(state(c, a), "active");
    let b = written(write(c, "sum-b", &[a], &[a], T0 + 2)).0;
    let ra = row(c, a);
    assert_eq!((ra.state.as_str(), ra.forget_root_id), ("superseded", None));
    assert!(policy::eligible_source(c, "p", a).unwrap().is_some());
    assert_eq!(sources(c, b), vec![(a, "A".to_string())]);
    // a replay changes neither row
    assert!(matches!(write(c, "sum-b", &[a], &[a, b], T0 + 3), Outcome::Written { replayed: true, id, .. } if id == b));
    assert_eq!((state(c, a), state(c, b)), ("superseded".into(), "active".into()));

    // a full worktree: another session's older row survives once the writer's own previous row retires
    let s2 = Settings { checkpoints_per_worktree: Cap::Limit(2), ..st() };
    let mut d = db();
    let c = &mut d.conn;
    let other = written(policy::write_checkpoint(c, &origin(Trust::Agent, "s2", &gs("main", Some('a'))), &cp("other", &[]), &s2, T0).unwrap()).0;
    let a = agent_cp(c, "A", &[], &s2, T0);
    let g = gs("main", Some('a'));
    let write2 = |c: &mut Connection, eid: &str, supersede: &[i64]| {
        let input = policy::CheckpointInput { event_id: Some(eid), ..cp(eid, &[]) };
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        let out = policy::write_checkpoint_in(&tx, &origin(Trust::Agent, "s1", &g), &input, &s2, T0 + 1, supersede).unwrap();
        tx.commit().unwrap();
        written(out).0
    };
    let b = write2(c, "sum-b", &[a]);
    assert_eq!([other, a, b].map(|i| state(c, i)), ["active", "superseded", "active"]);
    // without a retired row the limit still evicts the oldest
    write2(c, "sum-c", &[]);
    assert_eq!(row(c, other).state, "forgotten");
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

fn wide() -> Settings {
    Settings { checkpoints_per_worktree: Cap::Limit(100), ..st() }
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
            ids.push(agent_cp(c, &format!("{tag}{i}"), &src, &wide(), T0));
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
    let mut r = vec![agent_cp(c, "r0", &[], &wide(), T0)];
    for i in 1..=12 {
        let p = *r.last().unwrap();
        r.push(agent_cp(c, &format!("r{i}"), &[p], &wide(), T0));
    }
    let top = agent_cp(c, "c", &[r[12]], &wide(), T0);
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
    let b = agent_cp(c, "b", &[a], &wide(), T0);
    let cc = agent_cp(c, "cc", &[b], &wide(), T0);
    (a, b, cc)
}

fn retire(c: &mut Connection, id: i64, trust: Trust, w: i64) -> RetireOutcome {
    policy::retire(c, "p", id, trust, &st(), w).unwrap()
}

type Tomb = (String, String, i64, i64);

fn tombstones(c: &Connection) -> Vec<Tomb> {
    let mut s = c.prepare("SELECT key_type, key, at_ms, until_ms FROM tombstone ORDER BY key_type, key").unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
}

fn all_sources(c: &Connection) -> Vec<(i64, i64, Option<String>, String)> {
    let mut s = c.prepare("SELECT memory_id, source_id, source_topic, source_title FROM memory_source ORDER BY memory_id, source_id").unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
}

/// Every memory row and tombstone: what a plan must leave unchanged.
fn snapshot(c: &Connection) -> (Vec<policy::Row>, Vec<Tomb>) {
    let mut s = c.prepare("SELECT project_id, id FROM memory ORDER BY id").unwrap();
    let ids: Vec<(String, i64)> = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    (ids.iter().map(|(p, id)| policy::row_any(c, p, *id).unwrap().unwrap()).collect(), tombstones(c))
}

#[test]
fn retire_touches_only_its_row_and_leaves_it_an_eligible_source() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, b, cc) = lineage(c);
    let gone = written(agent_dec(c, "gone", "x", &gs("main", Some('a')), T0)).0;
    forget(c, Target::Id(gone), Trust::User, T0);
    let (rows_before, tombs_before) = snapshot(c);
    let sources_before = all_sources(c);
    assert_eq!(retire(c, b, Trust::User, T0 + H), RetireOutcome::Retired { restore_until: T0 + H + 7 * D });
    let rb = row(c, b);
    assert_eq!((rb.state.as_str(), rb.state_changed_ms, rb.retired_ms, rb.forget_root_id), ("superseded", Some(T0 + H), Some(T0 + H), None));
    let (rows_after, tombs_after) = snapshot(c);
    let others = |v: &[policy::Row]| v.iter().filter(|r| r.id != b).cloned().collect::<Vec<_>>();
    assert_eq!(others(&rows_after), others(&rows_before), "no other row changed: the descendant cc stays active");
    assert_eq!((tombs_after, all_sources(c)), (tombs_before, sources_before), "no tombstone and no memory_source change");
    assert_eq!(state(c, cc), "active");
    assert!(policy::eligible_source(c, "p", b).unwrap().is_some() && policy::eligible_source(c, "p", cc).unwrap().is_some());
    assert!(matches!(sum_from(c, "s1", "w", "main", "sum-r", (&[b, cc], &[]), T0 + H), Outcome::Written { .. }), "still a source");
    assert!(!visible(c, b, T0 + H) && visible(c, a, T0 + H));
    // the agent path retires a live checkpoint as well
    let x = agent_cp(c, "x", &[], &wide(), T0);
    assert!(matches!(retire(c, x, Trust::Agent, T0 + H), RetireOutcome::Retired { .. }));
}

#[test]
fn retire_refuses_a_decision_another_state_and_another_projects_row() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    let (a, _, _) = lineage(c);
    let x1 = sum_id(c, "s1", "w", "main", "sum-x1", &[], T0);
    sum_id(c, "s1", "w", "main", "sum-x2", &[x1], T0);
    let f = agent_cp(c, "f", &[], &wide(), T0);
    forget(c, Target::Id(f), Trust::User, T0);
    let other = policy::Origin { project_id: "q", ..origin(Trust::Agent, "s9", &g) };
    let q = written(policy::write_checkpoint(c, &other, &cp("q", &[]), &st(), T0).unwrap()).0;
    let short = Settings { retention_checkpoint: std::time::Duration::from_secs(3600), ..wide() };
    let (e1, e2) = (agent_cp(c, "e1", &[], &short, T0), agent_cp(c, "e2", &[], &short, T0));
    let before = snapshot(c);
    for trust in [Trust::User, Trust::Agent] {
        assert_eq!(retire(c, a, trust, T0 + 2 * H), RetireOutcome::Decision, "{trust:?}");
        assert_eq!(retire(c, q, trust, T0 + 2 * H), RetireOutcome::NotFound, "{trust:?}: another project's row");
        assert_eq!(retire(c, 999_999, trust, T0 + 2 * H), RetireOutcome::NotFound);
    }
    // the CLI names the state; the agent path sees live rows only
    for id in [x1, f] {
        assert_eq!(retire(c, id, Trust::User, T0 + 2 * H), RetireOutcome::NotActive);
        assert_eq!(retire(c, id, Trust::Agent, T0 + 2 * H), RetireOutcome::NotFound);
    }
    assert_eq!(retire(c, e2, Trust::Agent, T0 + 2 * H), RetireOutcome::NotFound, "expired");
    assert_eq!(snapshot(c).0.iter().map(|r| (r.id, r.state.clone())).collect::<Vec<_>>(), before.0.iter().map(|r| (r.id, r.state.clone())).collect::<Vec<_>>());
    // the CLI retires an expired active row
    assert_eq!(retire(c, e1, Trust::User, T0 + 2 * H), RetireOutcome::Retired { restore_until: T0 + H + 7 * D });
}

#[test]
fn restore_returns_a_retired_row_within_grace_and_refuses_after() {
    let mut d = db();
    let c = &mut d.conn;
    let x = agent_cp(c, "x", &[], &wide(), T0);
    let y = agent_cp(c, "y", &[], &wide(), T0);
    retire(c, x, Trust::User, T0);
    retire(c, y, Trust::User, T0);
    assert_eq!(policy::restorable_until(&row(c, x), &st()), Some(T0 + 7 * D));
    assert_eq!(policy::restore(c, "p", x, &st(), T0 + H).unwrap(), RestoreOutcome::Unretired(x));
    let rx = row(c, x);
    assert_eq!((rx.state.as_str(), rx.retired_ms, rx.state_changed_ms), ("active", None, Some(T0 + H)));
    assert_eq!(policy::restore(c, "p", x, &st(), T0 + H).unwrap(), RestoreOutcome::NotFound, "no longer retired");
    walk(c, T0 + 7 * D);
    assert_eq!(policy::restore(c, "p", y, &st(), T0 + 7 * D).unwrap(), RestoreOutcome::GraceOver);
    assert_eq!((state(c, y), row(c, y).retired_ms), ("superseded".to_string(), Some(T0)));
    // a superseded row that was not retired is not found
    let s1 = sum_id(c, "s1", "w", "main", "sum-1", &[], T0 + 7 * D);
    sum_id(c, "s1", "w", "main", "sum-2", &[s1], T0 + 7 * D);
    assert_eq!(policy::restore(c, "p", s1, &st(), T0 + 7 * D).unwrap(), RestoreOutcome::NotFound);
}

#[test]
fn a_retired_row_forgotten_then_restored_by_root_stays_retired_until_restore_by_id() {
    let mut d = db();
    let c = &mut d.conn;
    let (a, b, cc) = lineage(c);
    retire(c, b, Trust::User, T0);
    let out = forget(c, Target::Id(a), Trust::User, T0 + H);
    assert_eq!(out, ForgetOutcome::Done { root_id: a, forgotten: vec![a], cascade: vec![(cc, "cc".into())], superseded: vec![b] });
    let rb = row(c, b);
    assert_eq!((rb.state.as_str(), rb.forgotten_from.as_deref(), rb.retired_ms), ("forgotten", Some("superseded"), Some(T0)));
    assert_eq!(policy::restore(c, "p", b, &st(), T0 + 2 * H).unwrap(), RestoreOutcome::NotFound, "forgotten under another root: not by its id");
    assert_eq!(state(c, b), "forgotten");
    assert_eq!(policy::restore(c, "p", a, &st(), T0 + 2 * H).unwrap(), RestoreOutcome::Restored(vec![a, b, cc]));
    let rb = row(c, b);
    assert_eq!((rb.state.as_str(), rb.retired_ms), ("superseded", Some(T0)));
    assert_eq!(policy::restore(c, "p", b, &st(), T0 + 3 * H).unwrap(), RestoreOutcome::Unretired(b));
    assert_eq!(state(c, b), "active");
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
    let u = agent_cp(c, "unrelated", &[], &wide(), T0);
    retire(c, u, Trust::User, T0);
    assert_eq!(tok(c), t0);
    // a descendant changes state
    retire(c, cc, Trust::User, T0);
    let t1 = tok(c);
    assert_ne!(t1, t0);
    // a descendant is added, then removed (forgotten under its own root)
    let dd = agent_cp(c, "dd", &[b], &wide(), T0);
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
    let solo = agent_cp(c, "solo", &[], &wide(), T0);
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
        let b = agent_cp(c, "b", &[a], &wide(), T0);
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
    let b = agent_cp(c, "b", &[a], &wide(), T0);
    let token = token_of(&plan(c, Target::Topic("auth"), Trust::User, None, T0));
    let late = agent_cp(c, "late", &[b], &wide(), T0);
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
    agent_cp(c, "on u", &[u], &wide(), T0);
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

fn cp_e<'a>(goal: &'a str, src: &'a [i64], e: &'a str) -> policy::CheckpointInput<'a> {
    policy::CheckpointInput { event_id: Some(e), ..cp(goal, src) }
}

fn memory_rows(c: &Connection) -> i64 {
    c.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap()
}

#[test]
fn event_ids_that_redaction_would_change_are_rejected_on_both_paths() {
    let mut d = db();
    let g = gs("main", Some('a'));
    let o = with_token(&g);
    let secret = Outcome::Rejected(policy::SECRET_EVENT_ID.into());
    // no prefix is exempt: a sum- id that holds a key is rejected too
    for (case, e) in [("daemon token", DTOKEN), ("synthetic secret", SYNTH), ("sum- with a key", "sum-sk-abcdefghijklmnopqrst0123456789")] {
        assert!(policy::write_decision(&mut d.conn, &o, &dec_e("t", "x", e), &st(), T0).unwrap() == secret, "{case}: decision rejected");
        assert!(policy::write_checkpoint(&mut d.conn, &o, &cp_e("x", &[], e), &st(), T0).unwrap() == secret, "{case}: checkpoint rejected");
    }
    assert_eq!(memory_rows(&d.conn), 0, "nothing stored");
    // a plain id and the summarizer's own form pass
    let summarizer = membaton::summarizer::event_id(membaton::scope::Host::Codex, "s", "input");
    for (i, e) in ["evt-1", summarizer.as_str()].into_iter().enumerate() {
        written(policy::write_decision(&mut d.conn, &o, &dec_e(&format!("t{i}"), "x", e), &st(), T0).unwrap());
        written(policy::write_checkpoint(&mut d.conn, &o, &cp_e(&format!("goal {i}"), &[], &format!("{e}c")), &st(), T0).unwrap());
    }
    assert_eq!(memory_rows(&d.conn), 4);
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
    let (cascaded, _) = written(policy::write_checkpoint(&mut d.conn, &o, &cp_e("built on the rule", &src, "c-2"), &st(), T0).unwrap());
    let (lone, _) = written(policy::write_checkpoint(&mut d.conn, &o, &cp_e("alone", &[], "c-1"), &st(), T0).unwrap());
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
    assert_eq!(policy::write_checkpoint(&mut d.conn, &o, &cp_e("built on the rule", &src, "c-2"), &st(), t).unwrap(), Outcome::Forgotten);
    assert_eq!(policy::write_checkpoint(&mut d.conn, &o, &cp_e("alone", &[], "c-1"), &st(), t).unwrap(), Outcome::Forgotten);
    // restore removes the digests: the same payload replays the row, another payload is a conflict
    assert_eq!(policy::restore(&mut d.conn, "p", dec_id, &st(), t).unwrap(), RestoreOutcome::Restored(vec![dec_id, cascaded]));
    assert_eq!(policy::restore(&mut d.conn, "p", lone, &st(), t).unwrap(), RestoreOutcome::Restored(vec![lone]));
    assert!(keys(&d.conn).is_empty(), "{} tombstones left after restore", keys(&d.conn).len());
    let replayed = |o: Outcome, id: i64| matches!(o, Outcome::Written { id: x, replayed: true, .. } if x == id);
    assert!(replayed(policy::write_decision(&mut d.conn, &o, &dec_e("auth", "rule", "d-1"), &st(), t).unwrap(), dec_id));
    assert!(replayed(policy::write_checkpoint(&mut d.conn, &o, &cp_e("built on the rule", &src, "c-2"), &st(), t).unwrap(), cascaded));
    assert!(replayed(policy::write_checkpoint(&mut d.conn, &o, &cp_e("alone", &[], "c-1"), &st(), t).unwrap(), lone));
    assert_eq!(policy::write_decision(&mut d.conn, &o, &dec_e("auth", "other", "d-1"), &st(), t).unwrap(), Outcome::EventConflict);
    assert_eq!(policy::write_checkpoint(&mut d.conn, &o, &cp_e("other", &src, "c-2"), &st(), t).unwrap(), Outcome::EventConflict);
    assert_eq!(policy::write_checkpoint(&mut d.conn, &o, &cp_e("other", &[], "c-1"), &st(), t).unwrap(), Outcome::EventConflict);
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

// ---- 0017 P8d1: protection of unfinished work (task-continuity 1) ----

/// A checkpoint of sess on branch through the agent path; open and next decide whether it is unfinished.
#[allow(clippy::too_many_arguments)]
fn ck(c: &mut Connection, sess: &str, branch: &str, goal: &str, open: &[&str], next: &[&str], s: &Settings, w: i64) -> i64 {
    let g = gs(branch, Some('a'));
    let input = policy::CheckpointInput { open, next, ..cp(goal, &[]) };
    written(policy::write_checkpoint(c, &origin(Trust::Agent, sess, &g), &input, s, w).unwrap()).0
}

/// The summarizer's write: event id eid, direct sources, the rows it supersedes; unfinished through open.
#[allow(clippy::too_many_arguments)]
fn sum_open(c: &mut Connection, sess: &str, eid: &str, goal: &str, open: &[&str], sources: &[i64], supersede: &[i64], s: &Settings, w: i64) -> i64 {
    let g = gs("main", Some('a'));
    let input = policy::CheckpointInput { event_id: Some(eid), open, ..cp(goal, sources) };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_checkpoint_in(&tx, &origin(Trust::Agent, sess, &g), &input, s, w, supersede).unwrap();
    tx.commit().unwrap();
    written(out).0
}

#[test]
fn only_an_unfinished_head_outlives_the_retention_and_the_grace() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    // (goal, open, next, protected): nonempty sanitized open work or a next action makes a checkpoint unfinished
    let cases: [(&str, &[&str], &[&str], bool); 7] = [
        ("open only", &["fix the parser"], &[], true),
        ("next only", &[], &["run the suite"], true),
        ("open and next", &["fix the parser"], &["run the suite"], true),
        ("neither", &[], &[], false),
        ("only text that sanitizing removes", &["\u{200b}"], &[], false),
        ("only whitespace", &["   ", " "], &["\t"], false),
        ("one empty item and one real item", &[" ", "step"], &[], true),
    ];
    let ids: Vec<i64> = cases.iter().enumerate().map(|(i, (goal, open, next, _))| ck(c, &format!("s{i}"), "main", goal, open, next, &s, T0)).collect();
    walk(c, T0 + 31 * D); // past retention.checkpoint, inside the grace
    for ((goal, .., protected), id) in cases.iter().zip(&ids) {
        assert_eq!(visible(c, *id, T0 + 31 * D), *protected, "{goal}: readable after the retention");
    }
    // past retention and grace (37 days): the prune deletes exactly the rows without open work
    assert_eq!(prune_at(c, T0 + 45 * D), 3);
    for ((goal, .., protected), id) in cases.iter().zip(&ids) {
        assert_eq!(exists(c, *id), *protected, "{goal}: kept by the prune");
    }
    // nothing about time ends the protection
    assert_eq!(prune_at(c, T0 + 120 * D), 0);
    for ((goal, .., protected), id) in cases.iter().zip(&ids) {
        assert_eq!(visible(c, *id, T0 + 120 * D), *protected, "{goal}: still readable at 120 days");
    }
}

#[test]
fn a_protected_head_is_never_a_count_eviction_candidate_and_the_protections_form_a_union() {
    let s = Settings { checkpoints_per_worktree: Cap::Limit(2), ..st() };
    let mut d = db();
    let c = &mut d.conn;
    let u1 = ck(c, "s1", "main", "first task", &["a"], &[], &s, T0);
    let u2 = ck(c, "s2", "main", "second task", &[], &["b"], &s, T0);
    let f1 = ck(c, "s3", "main", "chore one", &[], &[], &s, T0);
    // two heads and the newest of the branch: three protected rows exceed the limit, nothing is evicted
    assert_eq!([u1, u2, f1].map(|i| state(c, i)), ["active"; 3]);
    let f2 = ck(c, "s4", "main", "chore two", &[], &[], &s, T0);
    // the newest of the branch moved on: the oldest unprotected row goes, never a head
    assert_eq!([u1, u2, f1, f2].map(|i| state(c, i)), ["active", "active", "forgotten", "active"]);
    let u3 = ck(c, "s5", "main", "third task", &["c"], &[], &s, T0);
    // u3 is a head and the newest of the branch: counted once, so the protected union is 3 and only f2 is over
    assert_eq!([u1, u2, f2, u3].map(|i| state(c, i)), ["active", "active", "forgotten", "active"]);
    // an independent save is never blocked by the protected rows
    let f3 = ck(c, "s6", "other", "chore three", &[], &[], &s, T0);
    assert_eq!(state(c, f3), "active");
}

#[test]
fn two_sessions_with_the_same_title_are_independent_protected_tasks() {
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..st() };
    let mut d = db();
    let c = &mut d.conn;
    let a = ck(c, "sA", "main", "same title", &["x"], &[], &s, T0);
    let b = ck(c, "sB", "main", "same title", &["x"], &[], &s, T0);
    assert_eq!([a, b].map(|i| state(c, i)), ["active", "active"]);
    walk(c, T0 + 31 * D);
    assert!(visible(c, a, T0 + 31 * D) && visible(c, b, T0 + 31 * D));
}

#[test]
fn retention_apply_cannot_expire_a_protected_head() {
    let mut d = db();
    let c = &mut d.conn;
    let u = ck(c, "s1", "main", "open work", &["x"], &[], &st(), T0);
    let f = ck(c, "s2", "main", "finished", &[], &[], &st(), T0);
    let now = T0 + 10 * D;
    walk(c, now);
    let short = Settings { retention_checkpoint: std::time::Duration::from_secs(3600), ..st() };
    let want = RetentionPlan { checkpoint: Shift { hidden: 1, ..Shift::default() }, ..RetentionPlan::default() };
    assert_eq!(policy::retention_apply(c, &short, now, None).unwrap(), RetentionOutcome::Plan(want));
    assert_eq!(policy::retention_apply(c, &short, now, Some(&want)).unwrap(), RetentionOutcome::Applied(want));
    assert!(visible(c, u, now) && !visible(c, f, now));
    // a policy recomputation never touched it: it is still readable when the shortened retention is long over
    walk(c, T0 + 40 * D);
    assert!(visible(c, u, T0 + 40 * D));
}

#[test]
fn a_supersede_list_alone_never_ends_an_unfinished_head() {
    // a completed (no open work, no next action) summary, and an unfinished one without the proof of a continuation
    for (name, open) in [("completed", &[][..]), ("unfinished, no proof", &["step two"][..])] {
        let mut d = db();
        let c = &mut d.conn;
        let s = st();
        let a = ck(c, "s1", "main", "the task", &["step one"], &[], &s, T0);
        let b = sum_open(c, "s1", "sum-b", "the task", open, &[a], &[a], &s, T0 + H);
        assert_eq!([a, b].map(|i| state(c, i)), ["active", "active"], "{name}: the head stays active");
        walk(c, T0 + 31 * D);
        assert!(visible(c, a, T0 + 31 * D), "{name}: and protected");
        assert_eq!(visible(c, b, T0 + 31 * D), !open.is_empty(), "{name}: the new record follows its own rule");
    }
}

#[test]
fn retiring_or_forgetting_a_protected_head_ends_its_protection_and_the_ordinary_grace_applies() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let u1 = ck(c, "s1", "main", "one", &["x"], &[], &s, T0);
    let u2 = ck(c, "s2", "main", "two", &["x"], &[], &s, T0);
    let u3 = ck(c, "s3", "main", "three", &["x"], &[], &s, T0);
    let t1 = T0 + 5 * D;
    walk(c, t1);
    assert!(matches!(policy::retire(c, "p", u1, Trust::Agent, &s, t1).unwrap(), RetireOutcome::Retired { .. }));
    assert!(matches!(forget(c, Target::Id(u2), Trust::User, t1), ForgetOutcome::Done { .. }));
    assert!(!visible(c, u1, t1) && !visible(c, u2, t1) && visible(c, u3, t1));
    assert_eq!(prune_at(c, t1 + 8 * D), 2, "both leave 7 days after their change");
    walk(c, T0 + 31 * D);
    assert!(visible(c, u3, T0 + 31 * D), "the unrelated head is still protected");
}

#[test]
fn a_restored_head_is_protected_again_and_no_older_row_takes_its_place() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let older = ck(c, "s0", "main", "an older finished checkpoint", &[], &[], &s, T0);
    let head = ck(c, "s1", "main", "the task", &["step one"], &[], &s, T0 + H);
    let t1 = T0 + 5 * D;
    walk(c, t1);
    assert!(matches!(forget(c, Target::Id(head), Trust::User, t1), ForgetOutcome::Done { .. }));
    walk(c, T0 + 6 * D);
    assert_eq!(policy::restore(c, "p", head, &s, T0 + 6 * D).unwrap(), RestoreOutcome::Restored(vec![head]));
    walk(c, T0 + 31 * D);
    assert!(visible(c, head, T0 + 31 * D), "the exact last head is protected again");
    assert!(!visible(c, older, T0 + 31 * D), "the older row follows its ordinary lifetime");
}

// ---- 0017 P8d1: the position of a task through its API ----

/// A summary write with an explicit continuation (the summarizer's path), unfinished through open.
#[allow(clippy::too_many_arguments)]
fn sum_cont(c: &mut Connection, sess: &str, eid: &str, goal: &str, sources: &[i64], supersede: &[i64], cont: Option<policy::Cont>, s: &Settings, w: i64) -> Outcome {
    let g = gs("main", Some('a'));
    let input = policy::CheckpointInput { event_id: Some(eid), open: &["more"], ..cp(goal, sources) };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_summary_in(&tx, &origin(Trust::Agent, sess, &g), &input, s, w, supersede, &[], cont).unwrap();
    tx.commit().unwrap();
    out
}

fn task_of(c: &Connection, head: i64) -> i64 {
    c.query_row("SELECT id FROM task WHERE head_id = ?1", [head], |r| r.get(0)).unwrap()
}

fn expiry(c: &Connection, id: i64) -> i64 {
    row(c, id).expires_ms
}

#[test]
fn a_continuation_moves_the_position_and_the_membership_of_a_task_is_exactly_its_heads() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let other = agent_cp(c, "an unrelated finished input", &[], &s, T0);
    let u1 = ck(c, "s1", "main", "the task", &["a"], &[], &s, T0 + H);
    let task = task_of(c, u1);
    let u2 = written(sum_cont(c, "s2", "sum-b", "the task", &[u1, other], &[], Some(policy::Cont { task, head: u1 }), &s, T0 + 2 * H)).0;
    let u3 = written(sum_cont(c, "s2", "sum-c", "the task", &[u2, other], &[], Some(policy::Cont { task, head: u2 }), &s, T0 + 3 * H)).0;
    assert_eq!([u1, u2, u3].map(|i| state(c, i)), ["superseded", "superseded", "active"]);
    assert_eq!(expiry(c, u3), policy::HELD_EXPIRES);
    assert_eq!(task_of(c, u3), task, "one task, its head moved");
    let members: Vec<i64> = c.prepare("SELECT id FROM memory WHERE task_id = ?1 ORDER BY seq").unwrap().query_map([task], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(members, [u1, u2, u3], "the history of a task: its heads, not what they cite");
    assert_eq!(c.query_row::<Option<i64>, _, _>("SELECT task_id FROM memory WHERE id = ?1", [other], |r| r.get(0)).unwrap(), None);
    // the earlier heads wait out the ordinary grace from their own deadlines, the new head holds the position
    assert_eq!([u1, u2].map(|i| expiry(c, i) < policy::HELD_EXPIRES), [true, true]);
    assert_eq!(prune_at(c, T0 + 31 * D + 2 * H + 8 * D), 3, "u1, u2 and the finished input are deleted after their grace; the head stays");
    assert!(exists(c, u3) && visible(c, u3, T0 + 100 * D));
}

#[test]
fn a_write_names_its_predecessor_among_its_direct_sources_or_stands_alone() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let u1 = ck(c, "s1", "main", "the task", &["a"], &[], &s, T0);
    let task = task_of(c, u1);
    // a continuation whose sources do not contain the head: no provenance, no takeover
    let u2 = written(sum_cont(c, "s2", "sum-b", "the task", &[], &[], Some(policy::Cont { task, head: u1 }), &s, T0 + H)).0;
    assert_eq!([u1, u2].map(|i| state(c, i)), ["active", "active"]);
    assert_ne!(task_of(c, u2), task);
}

#[test]
fn a_stale_continuation_cannot_replace_an_advanced_head() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let u1 = ck(c, "s1", "main", "the task", &["a"], &[], &s, T0);
    let task = task_of(c, u1);
    let u2 = written(sum_cont(c, "s2", "sum-b", "the task", &[u1], &[], Some(policy::Cont { task, head: u1 }), &s, T0 + H)).0;
    // a result that was assembled from u1 and commits later
    let u3 = written(sum_cont(c, "s3", "sum-c", "the task", &[u1], &[u1], Some(policy::Cont { task, head: u1 }), &s, T0 + 2 * H)).0;
    assert_eq!([u1, u2, u3].map(|i| state(c, i)), ["superseded", "active", "active"], "the newer head is untouched");
    assert_eq!(c.query_row::<i64, _, _>("SELECT head_id FROM task WHERE id = ?1", [task], |r| r.get(0)).unwrap(), u2);
    assert_eq!(expiry(c, u2), policy::HELD_EXPIRES);
    // a continuation naming a head of another worktree or a closed task is refused the same way
    assert_eq!(policy::close_task(c, "p", "w", task, T0 + 3 * H).unwrap(), policy::CloseOutcome::Closed);
    let u4 = written(sum_cont(c, "s4", "sum-d", "the task", &[u2], &[], Some(policy::Cont { task, head: u2 }), &s, T0 + 4 * H)).0;
    assert_eq!([u2, u4].map(|i| state(c, i)), ["active", "active"]);
}

#[test]
fn an_invalid_limit_counts_only_the_rows_a_write_really_frees() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let u1 = ck(c, "s1", "main", "the task", &["a"], &[], &s, T0);
    let task = task_of(c, u1);
    let bad = Settings { checkpoints_per_worktree: Cap::Invalid, ..st() };
    let limit_invalid = |o: &Outcome| matches!(o, Outcome::LimitInvalid(_));
    // listing a held head in the supersede list frees nothing: it moves only through a continuation
    assert!(limit_invalid(&sum_cont(c, "s2", "sum-b", "another", &[u1], &[u1], None, &bad, T0 + H)));
    assert_eq!(state(c, u1), "active");
    // a continuation frees the head it takes over, whether or not the list names it
    let u2 = written(sum_cont(c, "s2", "sum-c", "the task", &[u1], &[], Some(policy::Cont { task, head: u1 }), &bad, T0 + 2 * H)).0;
    assert_eq!([u1, u2].map(|i| state(c, i)), ["superseded", "active"]);
    // an ordinary live row in the list still counts
    let f = agent_cp(c, "chore", &[], &st(), T0 + 3 * H);
    let g = gs("main", Some('a'));
    let input = policy::CheckpointInput { event_id: Some("sum-d"), ..cp("finished", &[]) };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_checkpoint_in(&tx, &origin(Trust::Agent, "s5", &g), &input, &bad, T0 + 4 * H, &[f]).unwrap();
    tx.commit().unwrap();
    written(out);
    assert_eq!(state(c, f), "superseded");
}

#[test]
fn closing_a_task_returns_its_head_to_its_own_deadline_never_a_renewed_lifetime() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let a = ck(c, "s1", "main", "closed in time", &["a"], &[], &s, T0);
    let b = ck(c, "s2", "main", "closed late", &["b"], &[], &s, T0);
    let keep = ck(c, "s3", "main", "stays open", &["c"], &[], &s, T0);
    let (ta, tb, tk) = (task_of(c, a), task_of(c, b), task_of(c, keep));
    assert_eq!(policy::close_task(c, "p", "w", ta, T0 + 10 * D).unwrap(), policy::CloseOutcome::Closed);
    assert_eq!(expiry(c, a), T0 + 30 * D, "the deadline the checkpoint had when written");
    assert_eq!(policy::close_task(c, "p", "w", ta, T0 + 11 * D).unwrap(), policy::CloseOutcome::AlreadyClosed);
    assert_eq!(policy::close_task(c, "p", "other-worktree", tb, T0 + 11 * D).unwrap(), policy::CloseOutcome::NotFound, "another worktree's task");
    assert_eq!(policy::close_task(c, "q", "w", tb, T0 + 11 * D).unwrap(), policy::CloseOutcome::NotFound, "another project's task");
    assert_eq!(policy::close_task(c, "p", "w", 9999, T0 + 11 * D).unwrap(), policy::CloseOutcome::NotFound);
    assert_eq!(expiry(c, b), policy::HELD_EXPIRES, "nothing else moved");
    // closed after its own deadline: the ordinary grace runs from the closure, not a lifetime
    let late = T0 + 50 * D;
    assert_eq!(policy::close_task(c, "p", "w", tb, late).unwrap(), policy::CloseOutcome::Closed);
    assert_eq!(expiry(c, b), late);
    assert!(!visible(c, b, late + 1));
    assert_eq!(prune_at(c, late + 6 * D), 1, "only a (expired long ago and past its grace)");
    assert!(exists(c, b));
    assert_eq!(prune_at(c, late + 8 * D), 1);
    assert!(!exists(c, b));
    assert_eq!(expiry(c, keep), policy::HELD_EXPIRES);
    assert!(visible(c, keep, late + 100 * D));
    assert!(c.query_row::<i64, _, _>("SELECT count(*) FROM task WHERE id IN (?1, ?2)", [tb, tk], |r| r.get(0)).unwrap() == 1, "a task goes with its deleted head, the open one stays");
}

#[test]
fn a_restore_protects_again_only_the_exact_open_head_and_never_after_a_closure() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let u1 = ck(c, "s1", "main", "retired then restored", &["a"], &[], &s, T0);
    let u2 = ck(c, "s2", "main", "closed then restored", &["b"], &[], &s, T0);
    let t2 = task_of(c, u2);
    assert!(matches!(policy::retire(c, "p", u1, Trust::User, &s, T0 + D).unwrap(), RetireOutcome::Retired { .. }));
    assert_eq!(expiry(c, u1), T0 + 30 * D, "the position is given up with the own deadline");
    assert!(matches!(policy::retire(c, "p", u2, Trust::User, &s, T0 + D).unwrap(), RetireOutcome::Retired { .. }));
    assert_eq!(policy::close_task(c, "p", "w", t2, T0 + 2 * D).unwrap(), policy::CloseOutcome::Closed);
    for id in [u1, u2] {
        assert_eq!(policy::restore(c, "p", id, &s, T0 + 3 * D).unwrap(), RestoreOutcome::Unretired(id));
    }
    assert_eq!([u1, u2].map(|i| expiry(c, i)), [policy::HELD_EXPIRES, T0 + 30 * D], "the open head is held again, the closed task's head is ordinary");
    assert!(visible(c, u1, T0 + 200 * D));
    assert!(!visible(c, u2, T0 + 31 * D));
}

#[test]
fn a_purged_head_leaves_no_task_and_its_number_is_never_reused() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let u1 = ck(c, "s1", "main", "the task", &["a"], &[], &s, T0);
    let task = task_of(c, u1);
    let u2 = written(sum_cont(c, "s2", "sum-b", "the task", &[u1], &[], Some(policy::Cont { task, head: u1 }), &s, T0 + H)).0;
    assert!(policy::purge(c, "p", Target::Id(u2), &s, T0 + 2 * H).unwrap().is_some());
    assert!(!exists(c, u2));
    assert_eq!(c.query_row::<i64, _, _>("SELECT count(*) FROM task WHERE id = ?1", [task], |r| r.get(0)).unwrap(), 0);
    assert_eq!(state(c, u1), "superseded", "no older record takes the place of the purged head");
    assert!(!visible(c, u1, T0 + 31 * D));
    let n = ck(c, "s3", "main", "new work", &["x"], &[], &s, T0 + 3 * H);
    assert!(task_of(c, n) > task, "a number is never given out again");
}

#[test]
fn many_open_tasks_make_no_operation_touch_more_than_its_own_rows() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let heads: Vec<i64> = (0..300).map(|i| ck(c, &format!("s{i}"), "main", &format!("task {i}"), &["x"], &[], &s, T0)).collect();
    assert!(heads.iter().all(|h| expiry(c, *h) == policy::HELD_EXPIRES));
    let t0 = task_of(c, heads[0]);
    assert_eq!(policy::close_task(c, "p", "w", t0, T0 + D).unwrap(), policy::CloseOutcome::Closed);
    assert_eq!(expiry(c, heads[0]), T0 + 30 * D);
    let held: i64 = c.query_row("SELECT count(*) FROM memory WHERE expires_ms = ?1", [policy::HELD_EXPIRES], |r| r.get(0)).unwrap();
    assert_eq!(held, 299, "closing one task touched one row");
    assert!(matches!(policy::retire(c, "p", heads[1], Trust::User, &s, T0 + 2 * D).unwrap(), RetireOutcome::Retired { .. }));
    assert_eq!(prune_at(c, T0 + 60 * D), 2, "the closed head and the retired head went; 298 open heads and their 298 tasks stay");
    assert_eq!(c.query_row::<i64, _, _>("SELECT count(*) FROM task", [], |r| r.get(0)).unwrap(), 298);
    assert_eq!(prune_at(c, T0 + 400 * D), 0);
    assert!(heads[2..].iter().all(|h| visible(c, *h, T0 + 400 * D)));
}

/// 0017 P8d1 (extra): the protected head of a task whose ancestor is still forgotten when the head itself is restored.
#[test]
fn a_restored_protected_head_with_a_still_forgotten_ancestor_regains_neither_protection_nor_eligibility() {
    let mut d = db();
    let c = &mut d.conn;
    let s = st();
    let a = written(agent_dec(c, "auth", "rule", &gs("main", Some('a')), T0)).0;
    let b = agent_cp(c, "b", &[a], &s, T0);
    // C is an unfinished summary holding B alone, so A is two edges away; C holds the protected position of its task
    let cc = sum_open(c, "s1", "sum-c", "c", &["more"], &[b], &[], &s, T0);
    assert_eq!(expiry(c, cc), policy::HELD_EXPIRES);
    let task = task_of(c, cc);
    // actual operations: B's root goes first (C is forgotten with it), then A's, so restoring B's root leaves A forgotten
    let ForgetOutcome::Done { root_id: rb, .. } = forget(c, Target::Id(b), Trust::User, T0 + H) else { panic!() };
    assert_eq!((state(c, cc), expiry(c, cc)), ("forgotten".to_string(), T0 + 30 * D), "the forget gave the position up with its own deadline");
    let ForgetOutcome::Done { root_id: ra, cascade, .. } = forget(c, Target::Id(a), Trust::User, T0 + H) else { panic!() };
    assert!(cascade.is_empty(), "b and c were already forgotten");
    assert_eq!(policy::restore(c, "p", rb, &s, T0 + 2 * H).unwrap(), RestoreOutcome::Restored(vec![b, cc]));
    assert_eq!(state(c, cc), "active");
    assert!(visible(c, cc, T0 + 2 * H), "recall shows it as it does today");
    assert!(policy::eligible_source(c, "p", cc).unwrap().is_none(), "a forgotten ancestor two edges away blocks it");
    assert_eq!(expiry(c, cc), T0 + 30 * D, "an ineligible head is not held again: its own deadline stands");
    let refused = sum_from(c, "s2", "w", "main", "sum-g1", (&[cc], &[]), T0 + 2 * H);
    assert!(matches!(&refused, Outcome::Rejected(m) if m.contains(&cc.to_string())), "{refused:?}");
    // a re-read and a restart grant nothing
    let held = |c: &Connection| c.query_row::<i64, _, _>("SELECT count(*) FROM memory WHERE expires_ms = ?1", [policy::HELD_EXPIRES], |r| r.get(0)).unwrap();
    assert_eq!(held(c), 0);
    let reopened = membaton::db::open(std::path::Path::new(c.path().unwrap())).unwrap();
    assert_eq!((held(&reopened), expiry(&reopened, cc)), (0, T0 + 30 * D));
    assert!(policy::eligible_source(&reopened, "p", cc).unwrap().is_none());
    // the task still names it (the number and the exact head are not moved by a restore)
    assert_eq!(c.query_row::<i64, _, _>("SELECT head_id FROM task WHERE id = ?1", [task], |r| r.get(0)).unwrap(), cc);
    // the ancestor's return makes it a usable source again
    assert!(matches!(policy::restore(c, "p", ra, &s, T0 + 3 * H).unwrap(), RestoreOutcome::Restored(_)));
    assert!(policy::eligible_source(c, "p", cc).unwrap().is_some());
    let accepted = sum_from(c, "s2", "w", "main", "sum-g2", (&[cc], &[]), T0 + 3 * H);
    assert!(matches!(accepted, Outcome::Written { .. }), "{accepted:?}");
}


// ---- the mark of a result kept apart (0017 P8d2) leaves with exactly its row ----

fn meta_keys(c: &Connection) -> Vec<String> {
    let mut st = c.prepare("SELECT k FROM meta WHERE k LIKE 'seg%' OR k LIKE 'ctl%' OR k LIKE 'keep%' ORDER BY k").unwrap();
    st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// Keys that look like a mark but are not one of a deleted row's, and the marks of rows that stay: none may be touched.
fn neighbours(c: &Connection, ids: &[i64], live: i64) -> Vec<String> {
    let mut keys: Vec<String> = ["seg_notes", "seg_0", "seg_-5", "seg_ 7", "segx_7", "seg", "seg_", "keep_seg_7", "ctlx_seg_7"].iter().map(|s| s.to_string()).collect();
    for id in ids {
        keys.extend([format!("seg_{id}_notes"), format!("seg_{id}x"), format!("seg_0{id}"), format!("seg_+{id}")]);
    }
    keys.push(format!("seg_{}", live + 5000)); // a positive id of no row at all
    for k in &keys {
        c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [k]).unwrap();
    }
    policy::segregate(c, live).unwrap();
    keys.push(format!("seg_{live}"));
    keys.sort();
    keys
}

#[test]
fn a_purge_removes_exactly_the_mark_of_each_row_it_deletes_and_no_other_key() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    let (a, _) = written(agent_dec(c, "t1", "one", &g, T0));
    let (live, _) = written(agent_dec(c, "t2", "two", &g, T0));
    policy::segregate(c, a).unwrap();
    let mut expect = neighbours(c, &[a], live);
    policy::purge(c, "p", Target::Id(a), &st(), T0).unwrap().unwrap();
    expect.retain(|k| *k != format!("seg_{a}"));
    assert_eq!(meta_keys(c), { let mut e: Vec<String> = expect.iter().filter(|k| k.starts_with("seg") || k.starts_with("ctl") || k.starts_with("keep")).cloned().collect(); e.sort(); e });
    assert!(!policy::is_segregated(c, a).unwrap() && policy::is_segregated(c, live).unwrap());
}

#[test]
fn a_prune_removes_exactly_the_marks_of_the_rows_it_deletes_and_no_other_key() {
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    let (a, _) = written(agent_dec(c, "t1", "one", &g, T0));
    walk(c, T0 + 400 * D);
    let (live, _) = written(agent_dec(c, "t2", "two", &g, T0 + 400 * D));
    policy::segregate(c, a).unwrap();
    let mut expect = neighbours(c, &[a], live);
    assert_eq!(prune_at(c, T0 + 400 * D), 1, "only the old row goes");
    expect.retain(|k| *k != format!("seg_{a}"));
    let mut e: Vec<String> = expect.into_iter().filter(|k| k.starts_with("seg") || k.starts_with("ctl") || k.starts_with("keep")).collect();
    e.sort();
    assert_eq!(meta_keys(c), e);
    assert!(!policy::is_segregated(c, a).unwrap() && policy::is_segregated(c, live).unwrap());
}

// ---- 0017 P8d4 H: a rewind that spares the ranges of rows that are not active leaves nothing servable that the broad one removes ----

fn give_range(c: &Connection, id: i64) {
    c.execute("INSERT INTO memory_range(memory_id, from_offset, to_offset, range_sha, path_sha, parser) VALUES (?1, 0, 10, zeroblob(32), zeroblob(32), 1)", [id]).unwrap();
}

fn ranged(c: &Connection, id: i64) -> bool {
    c.query_row("SELECT count(*) FROM memory_range WHERE memory_id = ?1", [id], |r| r.get::<_, i64>(0)).unwrap() == 1
}

/// What an excerpt needs of the stored side: a range and a witness (the rest stands on the file, which no row state can supply).
fn servable(c: &Connection, id: i64, now: i64) -> bool {
    ranged(c, id) && policy::excerpt_witness(c, "p", id, now).unwrap().is_some()
}

/// A checkpoint of the session (host, session id, worktree) written as the product writes it, with the range it gets at that moment.
fn ranged_cp(c: &mut Connection, (host, ses, wt): (&str, &str, &str), goal: &str, replaces: &[i64], s: &Settings, w: i64) -> i64 {
    let git = gs("main", Some('a'));
    let o = Origin { project_id: "p", worktree_id: wt, host, session_id: Some(ses), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
    let tx = c.transaction().unwrap();
    let id = written(policy::write_checkpoint_in(&tx, &o, &cp(goal, &[]), s, w, replaces).unwrap()).0;
    tx.commit().unwrap();
    give_range(c, id);
    id
}

/// Rows of every class that can hold a range after a rewind, built only by the product's own operations (the range is added where the
/// product adds it: on the row it has just written). Named by what they are: active, plain successor, limit eviction, forget and retire
/// (both later restored), and the same session's row in another worktree plus the other session's and the other host's rows.
struct World {
    active: i64,
    newest: i64,
    successor: i64,
    replaced: i64,
    evicted: i64,
    forgotten: i64,
    retired: i64,
    elsewhere: i64,
    other_session: i64,
    other_host: i64,
}

impl World {
    fn all(&self) -> [i64; 10] {
        [self.active, self.newest, self.successor, self.replaced, self.evicted, self.forgotten, self.retired, self.elsewhere, self.other_session, self.other_host]
    }
    /// The rows of the rewound session (host codex, session s1) in any state or worktree.
    fn own(&self) -> [i64; 8] {
        [self.active, self.newest, self.successor, self.replaced, self.evicted, self.forgotten, self.retired, self.elsewhere]
    }
}

fn world(c: &mut Connection) -> World {
    let s = Settings { checkpoints_per_worktree: Cap::Limit(5), ..st() };
    let evicted = ranged_cp(c, ("codex", "s1", "w"), "evicted", &[], &s, T0);
    let replaced = ranged_cp(c, ("codex", "s1", "w"), "replaced", &[], &s, T0 + 1);
    let active = ranged_cp(c, ("codex", "s1", "w"), "active", &[], &s, T0 + 2);
    let forgotten = ranged_cp(c, ("codex", "s1", "w"), "forgotten", &[], &s, T0 + 3);
    let retired = ranged_cp(c, ("codex", "s1", "w"), "retired", &[], &s, T0 + 4);
    let successor = ranged_cp(c, ("codex", "s1", "w"), "successor", &[replaced], &s, T0 + 5);
    let newest = ranged_cp(c, ("codex", "s1", "w"), "newest", &[], &s, T0 + 6);
    let elsewhere = ranged_cp(c, ("codex", "s1", "w2"), "elsewhere", &[], &s, T0 + 6);
    let other_session = ranged_cp(c, ("codex", "s2", "w3"), "other session", &[], &s, T0 + 7);
    let other_host = ranged_cp(c, ("claude", "s1", "w4"), "other host", &[], &s, T0 + 8);
    let w = World { active, newest, successor, replaced, evicted, forgotten, retired, elsewhere, other_session, other_host };
    let st_of = |c: &Connection, id: i64| {
        let r = row(c, id);
        (r.state, r.forget_root_id)
    };
    assert_eq!(st_of(c, replaced).0, "superseded", "setup: a plain successor replaced it");
    assert_eq!(st_of(c, evicted), ("forgotten".into(), None), "setup: the limit evicted the oldest active row");
    // the product withdraws the range of a forget root and of a retirement; a plain replacement and a limit eviction keep it
    assert!(matches!(forget(c, Target::Id(forgotten), Trust::Agent, T0 + 10), ForgetOutcome::Done { .. }));
    assert!(matches!(policy::retire(c, "p", retired, Trust::Agent, &s, T0 + 11).unwrap(), RetireOutcome::Retired { .. }));
    for (id, kept) in [(active, true), (newest, true), (successor, true), (replaced, true), (evicted, true), (forgotten, false), (retired, false), (elsewhere, true), (other_session, true), (other_host, true)] {
        assert_eq!(ranged(c, id), kept, "setup: the range of row {id}");
    }
    w
}

/// The independent reference: the broad rewind as it was before (every range of any row of the host and session), with the same boundary.
fn broad_rewind(c: &Connection, at: u64) {
    c.execute("DELETE FROM memory_range WHERE EXISTS (SELECT 1 FROM memory m WHERE m.id = memory_range.memory_id AND m.host = 'codex' AND m.session_id = 's1')", []).unwrap();
    c.execute("INSERT INTO meta(k, v) VALUES (?1, ?2)", rusqlite::params![membaton::summarizer::excerpt::rewind_key("codex", "s1"), at.to_string()]).unwrap();
}

/// The production rewind.
fn real_rewind(c: &Connection, at: u64) {
    membaton::summarizer::excerpt::note_rewind(c, "codex", "s1", at, false).unwrap();
}

#[test]
fn a_rewind_that_removes_only_the_active_ranges_leaves_nothing_servable_that_the_broad_one_removes_through_every_supported_transition() {
    let (mut broad, mut narrow) = (db(), db());
    let (wb, wn) = (world(&mut broad.conn), world(&mut narrow.conn));
    assert_eq!(wb.all(), wn.all(), "setup: the same rows in both");
    let now = T0 + H;
    let check = |label: &str, broad: &Connection, narrow: &Connection| {
        for id in wb.all() {
            // the claim: the same rows can be served, whatever physical metadata the narrower rewind leaves
            assert_eq!(servable(broad, id, now), servable(narrow, id, now), "{label}: row {id} servable");
            // a range only the narrower one keeps belongs to a row that is not active
            if ranged(narrow, id) && !ranged(broad, id) {
                assert_ne!(row(narrow, id).state, "active", "{label}: row {id} keeps a range while active");
            }
        }
        if label != "before" {
            // after the rewind nothing of the session is servable, whichever way a row came back
            for id in wb.own() {
                assert!(!servable(broad, id, now) && !servable(narrow, id, now), "{label}: row {id} of the rewound session is servable");
            }
        }
    };
    check("before", &broad.conn, &narrow.conn);
    // the rewind itself
    broad_rewind(&broad.conn, 5);
    real_rewind(&narrow.conn, 5);
    for c in [&broad.conn, &narrow.conn] {
        assert_eq!(membaton::summarizer::excerpt::rewound(c, "codex", "s1").unwrap(), 5, "the same boundary");
    }
    check("rewound", &broad.conn, &narrow.conn);
    // the physical residue, separate from what can be served: only the metadata of rows that are not active
    let left: Vec<i64> = wn.all().into_iter().filter(|id| ranged(&narrow.conn, *id) && !ranged(&broad.conn, *id)).collect();
    assert_eq!(left, [wn.replaced, wn.evicted], "only the plain successor's and the evicted row's ranges are left, neither of them active");
    for id in [wb.active, wb.newest, wb.successor, wb.elsewhere] {
        assert!(!ranged(&narrow.conn, id) && !ranged(&broad.conn, id), "every active range of the session goes, in every worktree");
    }
    for id in [wb.other_session, wb.other_host] {
        assert!(ranged(&narrow.conn, id) && ranged(&broad.conn, id) && servable(&narrow.conn, id, now), "another session's and another host's rows are untouched");
    }
    // the control, on fresh copies of the same rows: only a database edit, which no supported operation makes, could serve the range the
    // rewind left on an evicted row, and the broad rewind leaves nothing for the same edit to serve
    let (mut cb, mut cn) = (db(), db());
    let (xb, xn) = (world(&mut cb.conn), world(&mut cn.conn));
    broad_rewind(&cb.conn, 5);
    real_rewind(&cn.conn, 5);
    for (c, x) in [(&cb.conn, xb.evicted), (&cn.conn, xn.evicted)] {
        c.execute("UPDATE memory SET state = 'active' WHERE id = ?1", [x]).unwrap();
    }
    assert!(servable(&cn.conn, xn.evicted, now) && !servable(&cb.conn, xb.evicted, now), "the check is sensitive to exactly that edit");
    // every supported route back to active, and the ones that must refuse, in both orders against the rewind
    for (c1, c2) in [(&mut broad.conn, &mut narrow.conn)] {
        for (label, op, want) in [
            ("restore of the forget root", wb.forgotten, RestoreOutcome::Restored(vec![wb.forgotten])),
            ("restore of the retirement", wb.retired, RestoreOutcome::Unretired(wb.retired)),
        ] {
            for c in [&mut *c1, &mut *c2] {
                assert_eq!(policy::restore(c, "p", op, &st(), T0 + 20).unwrap(), want, "{label}");
                assert_eq!(row(c, op).state, "active", "{label}");
            }
            check(label, c1, c2);
        }
        // a plain successor and an evicted row are no restore target: refused, unchanged, still unservable
        for id in [wb.replaced, wb.evicted] {
            for c in [&mut *c1, &mut *c2] {
                let before = row(c, id).state;
                assert_eq!(policy::restore(c, "p", id, &st(), T0 + 21).unwrap(), RestoreOutcome::NotFound, "row {id}: no route back to active");
                assert_eq!(row(c, id).state, before);
            }
        }
        check("refused restores", c1, c2);
        // forgetting the replaced row and restoring it returns it to superseded, never to active; the evicted one is skipped by a forget
        for c in [&mut *c1, &mut *c2] {
            let ForgetOutcome::Done { root_id, .. } = forget(c, Target::Id(wb.replaced), Trust::User, T0 + 22) else { panic!("the user can forget a replaced row") };
            assert!(!ranged(c, wb.replaced), "the forget withdraws the range of the replaced row");
            assert_eq!(policy::restore(c, "p", root_id, &st(), T0 + 23).unwrap(), RestoreOutcome::Restored(vec![wb.replaced]));
            assert_eq!(row(c, wb.replaced).state, "superseded");
            forget(c, Target::Id(wb.evicted), Trust::User, T0 + 24);
            assert_eq!(row(c, wb.evicted).state, "forgotten");
            assert_eq!(row(c, wb.evicted).forget_root_id, None, "an eviction stays an eviction");
            assert_eq!(policy::restore(c, "p", wb.evicted, &st(), T0 + 25).unwrap(), RestoreOutcome::NotFound);
        }
        check("forget and restore", c1, c2);
        // an active row forgotten and restored has no range in either world, and positive work written after the rewind is served in both
        for c in [&mut *c1, &mut *c2] {
            let ForgetOutcome::Done { root_id, .. } = forget(c, Target::Id(wb.active), Trust::Agent, T0 + 26) else { panic!() };
            assert_eq!(policy::restore(c, "p", root_id, &st(), T0 + 27).unwrap(), RestoreOutcome::Restored(vec![wb.active]));
            assert!(!ranged(c, wb.active) && !servable(c, wb.active, now));
            let fresh = ranged_cp(c, ("codex", "s1", "w"), "after the rewind", &[], &st(), T0 + 30);
            assert!(servable(c, fresh, now), "new work after the rewind stays available");
        }
        check("after", c1, c2);
        // purge removes what is left
        for c in [&mut *c1, &mut *c2] {
            policy::purge(c, "p", Target::Id(wb.replaced), &st(), T0 + 40).unwrap().unwrap();
            assert!(!ranged(c, wb.replaced) && !exists(c, wb.replaced));
        }
    }
}

#[test]
fn the_rewind_reads_the_active_session_index_and_probes_the_range_table_by_key() {
    let d = db();
    let plan: String = d
        .conn
        .prepare("EXPLAIN QUERY PLAN DELETE FROM memory_range WHERE memory_id IN (SELECT id FROM memory INDEXED BY memory_ckpt_session WHERE kind = 'checkpoint' AND state = 'active' AND host = ?1 AND session_id = ?2)")
        .unwrap()
        .query_map(["codex", "s1"], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(plan.contains("memory_ckpt_session") && !plan.contains("SCAN memory_range"), "{plan}");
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
    c.execute(
        "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, state, revision, chain_created_ms, host, session_id,
           occurred_ms, verified_ms, created_ms, expires_ms, state_changed_ms, standing, decision_retired, retired_ms)
         VALUES (?1, 'p', 'w', 'checkpoint', 'x', '{}', 'x', 'x', 'agent', ?2, 1, ?3, 'codex', 's1', ?3, ?3, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![seq, r.state, now - g + CREATED_AT, r.expires, r.changed, r.standing, r.retired_decision, r.retired],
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
/// with sources between rows, tasks, and segment and restore marks. Returns (id, due by the independent reading) for every row.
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
        if i % 11 == 0 {
            tx.execute("INSERT INTO task(name, created_ms, head_id, head_expires_ms) VALUES ('t', 1, ?1, 1)", [id]).unwrap();
        }
        if i % 5 == 0 {
            tx.execute("INSERT INTO meta(k, v) VALUES ('seg_' || ?1, '1'), ('rst_' || ?1, '1')", [id]).unwrap();
        }
    }
    tx.commit().unwrap();
    out
}

/// The prune as it was before U129 (one scan of the table for each step), kept as the independent reference for the rows, links, tasks and marks.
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
    for sql in [
        format!("DELETE FROM task WHERE head_id IN (SELECT id FROM memory m WHERE {gone})"),
        format!("DELETE FROM meta WHERE k IN (SELECT 'seg_' || id FROM memory m WHERE {gone})"),
        format!("DELETE FROM meta WHERE k IN (SELECT 'rst_' || id FROM memory m WHERE {gone})"),
        format!("DELETE FROM memory WHERE id IN (SELECT id FROM memory m WHERE {gone})"),
    ] {
        tx.execute(&sql, args).unwrap();
    }
    membaton::db::trim_missing_sources(&tx, Some(&children)).unwrap();
    tx.commit().unwrap();
}

type Dump = (Vec<i64>, Vec<(i64, i64, Option<String>, String)>, Vec<(i64, Option<i64>)>, Vec<String>);

fn dump(c: &Connection) -> Dump {
    let q = |sql: &str| c.prepare(sql).unwrap();
    let ids = q("SELECT id FROM memory ORDER BY id").query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let src = q("SELECT memory_id, source_id, source_topic, source_title FROM memory_source ORDER BY 1, 2").query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect();
    let tasks = q("SELECT id, head_id FROM task ORDER BY id").query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    let marks = q("SELECT k FROM meta WHERE k LIKE 'seg\\_%' ESCAPE '\\' OR k LIKE 'rst\\_%' ESCAPE '\\' ORDER BY k").query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    (ids, src, tasks, marks)
}

#[test]
fn the_prune_takes_exactly_the_rows_the_rule_names_and_links_trims_and_marks_as_the_reference_does_at_every_boundary() {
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
    assert_eq!(real_dump, ref_dump, "links, tasks and marks as the reference leaves them");
    assert!(real_dump.1.iter().any(|s| s.2.is_none()) && !real_dump.2.is_empty() && !real_dump.3.is_empty(), "setup: links, tasks and marks survive for the rows kept");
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
    // a real failure inside the transaction, after the rows, links, tasks and marks were already changed
    real.conn.execute_batch("CREATE TEMP TRIGGER stop_prune BEFORE DELETE ON tombstone BEGIN SELECT RAISE(ABORT, 'stop'); END").unwrap();
    assert!(policy::prune(&mut real.conn, &loaded(st()), now, false).is_err());
    assert_eq!(dump(&real.conn), before, "rolled back whole: rows, links, tasks and marks");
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

// ---- 0017 P8d4 U136: a new unfinished checkpoint is stored held from its first write ----

/// Test-only observations on this connection: every checkpoint insert and every later write of a checkpoint's expiry, with the value written.
fn observe_expiry(c: &Connection) {
    c.execute_batch(
        "CREATE TEMP TABLE obs(what TEXT, id INTEGER, expires INTEGER);
         CREATE TEMP TRIGGER obs_insert AFTER INSERT ON main.memory WHEN NEW.kind = 'checkpoint' BEGIN INSERT INTO obs VALUES ('insert', NEW.id, NEW.expires_ms); END;
         CREATE TEMP TRIGGER obs_expiry AFTER UPDATE OF expires_ms ON main.memory WHEN NEW.kind = 'checkpoint' BEGIN INSERT INTO obs VALUES ('expiry', NEW.id, NEW.expires_ms); END;",
    )
    .unwrap();
}

fn writes_of(c: &Connection, id: i64) -> Vec<(String, i64)> {
    c.prepare("SELECT what, expires FROM obs WHERE id = ?1 ORDER BY rowid").unwrap().query_map([id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

fn count(c: &Connection, table: &str) -> i64 {
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

/// (task, created_ms, head_expires_ms, closed) of the task whose head is `head`, and the task the row names back.
fn task_at(c: &Connection, head: i64) -> (i64, i64, i64, Option<i64>, Option<i64>) {
    c.query_row(
        "SELECT t.id, t.created_ms, t.head_expires_ms, t.closed_ms, m.task_id FROM task t JOIN memory m ON m.id = t.head_id WHERE t.head_id = ?1",
        [head],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
    .unwrap()
}

fn sequence(c: &Connection, table: &str) -> i64 {
    c.query_row("SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name = ?1), 0)", [table], |r| r.get(0)).unwrap()
}

#[test]
fn a_new_unfinished_checkpoint_is_inserted_held_with_its_ordinary_deadline_in_the_task_and_never_given_a_second_expiry() {
    let s = st();
    let ordinary = |w: i64| w + s.retention_checkpoint.as_millis() as i64;
    let mut d = db();
    let c = &mut d.conn;
    observe_expiry(c);
    // a new task: the first write already holds the position; the task keeps the ordinary deadline; the row is linked without an expiry write
    let w1 = T0 + H;
    let new = ck(c, "s1", "main", "new task", &["a"], &[], &s, w1);
    assert_eq!(writes_of(c, new), [("insert".to_string(), policy::HELD_EXPIRES)]);
    let (task, created, deadline, closed, linked) = task_at(c, new);
    assert_eq!((created, deadline, closed, linked), (w1, ordinary(w1), None, Some(task)));
    assert_eq!(expiry(c, new), policy::HELD_EXPIRES);
    // a next action alone is unfinished too; ordinary, empty and sanitized-empty work keep the ordinary expiry at once and take no task
    let next = ck(c, "s2", "main", "next only", &[], &["run it"], &s, w1 + 1);
    assert_eq!(writes_of(c, next), [("insert".to_string(), policy::HELD_EXPIRES)]);
    for (i, (goal, open, nxt)) in [("ordinary", vec![], vec![]), ("blank", vec!["   "], vec!["\t"]), ("removed by sanitizing", vec!["\u{200b}"], vec![])].into_iter().enumerate() {
        let w = w1 + 10 + i as i64;
        let id = ck(c, &format!("f{i}"), "main", goal, &open, &nxt, &s, w);
        assert_eq!(writes_of(c, id), [("insert".to_string(), ordinary(w))], "{goal}");
        assert_eq!(c.query_row::<i64, _, _>("SELECT count(*) FROM task WHERE head_id = ?1", [id], |r| r.get(0)).unwrap(), 0, "{goal}");
    }
    // a rejected write and a replay leave no row, no task and no write behind
    let (memories, tasks, seen) = (count(c, "memory"), count(c, "task"), count(c, "obs"));
    let bad = policy::CheckpointInput { open: &["x"], ..cp("rejected", &[999_999]) };
    assert!(matches!(policy::write_checkpoint(c, &origin(Trust::Agent, "s9", &gs("main", Some('a'))), &bad, &s, w1 + 100).unwrap(), Outcome::Rejected(_)));
    assert_eq!((count(c, "memory"), count(c, "task"), count(c, "obs")), (memories, tasks, seen));
    let first = sum_open(c, "s3", "evt-1", "replayed", &["x"], &[], &[], &s, w1 + 200);
    let (memories, tasks, seen) = (count(c, "memory"), count(c, "task"), count(c, "obs"));
    let again = sum_open(c, "s3", "evt-1", "replayed", &["x"], &[], &[], &s, w1 + 300);
    assert_eq!(again, first);
    assert_eq!((count(c, "memory"), count(c, "task"), count(c, "obs")), (memories, tasks, seen), "a replay writes nothing");
    assert_eq!(writes_of(c, first), [("insert".to_string(), policy::HELD_EXPIRES)]);
    // a proven continuation: the new head is inserted held, takes over the task (no new one) with its own ordinary deadline, and the
    // predecessor gets its own deadline back with one write of its own
    let (t0, before) = (task, count(c, "task"));
    let w2 = w1 + 2 * H;
    let next_head = written(sum_cont(c, "s4", "sum-b", "new task", &[new], &[], Some(policy::Cont { task: t0, head: new }), &s, w2)).0;
    assert_eq!(writes_of(c, next_head), [("insert".to_string(), policy::HELD_EXPIRES)]);
    assert_eq!(count(c, "task"), before);
    assert_eq!(task_at(c, next_head), (t0, created, ordinary(w2), None, Some(t0)));
    assert_eq!(writes_of(c, new), [("insert".to_string(), policy::HELD_EXPIRES), ("expiry".to_string(), ordinary(w1).max(w2))]);
    assert_eq!((state(c, new), expiry(c, new)), ("superseded".to_string(), ordinary(w1)));
}

#[test]
fn a_failure_while_linking_or_at_the_end_leaves_no_task_no_row_and_no_used_number() {
    let s = st();
    let mut d = db();
    let c = &mut d.conn;
    let g = gs("main", Some('a'));
    let base = ck(c, "s0", "main", "committed head", &["a"], &[], &s, T0 + H);
    let done = ck(c, "f0", "main", "finished work", &[], &[], &s, T0 + H);
    let state_of = |c: &Connection| (count(c, "memory"), count(c, "task"), count(c, "memory_source"), sequence(c, "memory"), sequence(c, "task"));
    let before = state_of(c);
    let srcs = [done];
    let input = || policy::CheckpointInput { open: &["more"], ..cp("failing write", &srcs) };
    let w = T0 + 2 * H;
    // each failing statement of the write, in turn: no partial source row, task or memory row survives, the sequences are not advanced
    for (name, ddl) in [
        ("the task insert", "CREATE TEMP TRIGGER stop BEFORE INSERT ON main.task BEGIN SELECT RAISE(ABORT, 'stop'); END"),
        ("the link", "CREATE TEMP TRIGGER stop BEFORE UPDATE OF task_id ON main.memory BEGIN SELECT RAISE(ABORT, 'stop'); END"),
    ] {
        c.execute_batch(ddl).unwrap();
        assert!(policy::write_checkpoint(c, &origin(Trust::Agent, "s1", &g), &input(), &s, w).is_err(), "{name}");
        c.execute_batch("DROP TRIGGER stop").unwrap();
        assert_eq!(state_of(c), before, "{name}");
    }
    // a failure after the whole write, at the end of the transaction
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    assert!(matches!(policy::write_checkpoint_in(&tx, &origin(Trust::Agent, "s1", &g), &input(), &s, w, &[]).unwrap(), Outcome::Written { .. }));
    drop(tx);
    assert_eq!(state_of(c), before, "rolled back at the end");
    // the same write then succeeds with the next numbers, and a committed removal never gives its number back
    let (id, _) = written(policy::write_checkpoint(c, &origin(Trust::Agent, "s1", &g), &input(), &s, w).unwrap());
    assert_eq!((id, task_at(c, id).0), (before.3 + 1, before.4 + 1));
    assert_eq!(prune_at(c, T0 + 45 * D), 1, "the finished checkpoint goes, the heads stay");
    let (next, _) = written(policy::write_checkpoint(c, &origin(Trust::Agent, "s2", &g), &policy::CheckpointInput { open: &["again"], ..cp("after the removal", &[]) }, &s, T0 + 46 * D).unwrap());
    assert_eq!((next > id, task_at(c, next).0 > task_at(c, id).0, exists(c, done), exists(c, base)), (true, true, false, true));
    // a failure while a continuation moves the position leaves the old head holding it
    let held = task_at(c, id).0;
    c.execute_batch("CREATE TEMP TRIGGER stop BEFORE UPDATE OF head_id ON main.task BEGIN SELECT RAISE(ABORT, 'stop'); END").unwrap();
    let again = (count(c, "memory"), count(c, "task"));
    let cont = Some(policy::Cont { task: held, head: id });
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let srcs2 = [id];
    let input2 = policy::CheckpointInput { open: &["more"], ..cp("failing write", &srcs2) };
    assert!(policy::write_summary_in(&tx, &origin(Trust::Agent, "s3", &g), &input2, &s, T0 + 47 * D, &[], &[], cont).is_err());
    drop(tx);
    c.execute_batch("DROP TRIGGER stop").unwrap();
    assert_eq!(((count(c, "memory"), count(c, "task")), expiry(c, id), state(c, id)), (again, policy::HELD_EXPIRES, "active".to_string()));
}

// ---- 0020 P1: work time (spec 1) ----

/// The summarizer's write (an event id, `work` as it bounded the record time), finished or unfinished through `open`.
#[allow(clippy::too_many_arguments)]
fn sum_work(c: &mut Connection, sess: &str, eid: &str, goal: &str, open: bool, work: Option<i64>, s: &Settings, w: i64) -> Outcome {
    let g = gs("main", Some('a'));
    let input = policy::CheckpointInput { event_id: Some(eid), open: if open { &["more"] } else { &[] }, work_ms: work, ..cp(goal, &[]) };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_summary_in(&tx, &origin(Trust::Agent, sess, &g), &input, s, w, &[], &[], None).unwrap();
    tx.commit().unwrap();
    out
}

#[test]
fn a_summary_write_keeps_the_work_time_apart_from_the_write_time_and_expires_from_the_work() {
    let mut d = db();
    let s = st();
    let id = written(sum_work(&mut d.conn, "s1", "sum-a", "finished work", false, Some(T0 - 2 * D), &s, T0)).0;
    let r = row(&d.conn, id);
    assert_eq!((r.occurred_ms, r.verified_ms), (T0 - 2 * D, T0 - 2 * D), "a checkpoint's verified time is its work time");
    assert_eq!((r.created_ms, r.chain_created_ms), (T0, T0), "the write times stay write times");
    assert_eq!(r.expires_ms, T0 - 2 * D + 30 * D, "retention counts from the work");
    assert!(visible(&d.conn, id, T0));
}

#[test]
fn a_summary_without_a_work_time_and_an_agent_checkpoint_have_the_write_time_as_work_time() {
    let mut d = db();
    let s = st();
    let a = written(sum_work(&mut d.conn, "s1", "sum-a", "summary", false, None, &s, T0)).0;
    let b = agent_cp(&mut d.conn, "agent goal", &[], &s, T0 + H);
    for (id, t) in [(a, T0), (b, T0 + H)] {
        let r = row(&d.conn, id);
        assert_eq!((r.occurred_ms, r.verified_ms, r.created_ms, r.expires_ms), (t, t, t, t + 30 * D));
    }
}

#[test]
fn a_work_time_after_the_clock_counts_as_now_and_a_decision_is_unchanged() {
    let mut d = db();
    let s = st();
    let id = written(sum_work(&mut d.conn, "s1", "sum-a", "future work", false, Some(T0 + 3 * D), &s, T0)).0;
    let r = row(&d.conn, id);
    assert_eq!((r.occurred_ms, r.verified_ms, r.created_ms, r.expires_ms), (T0, T0, T0, T0 + 30 * D), "never after the write");
    let (dec_id, _) = written(agent_dec(&mut d.conn, "auth", "use tokens", &gs("main", Some('a')), T0 + H));
    let r = row(&d.conn, dec_id);
    assert_eq!((r.occurred_ms, r.verified_ms, r.created_ms), (T0 + H, T0 + H, T0 + H));
}

#[test]
fn a_work_older_than_the_retention_is_written_already_past_expiry_hidden_and_pruned_after_the_grace() {
    let mut d = db();
    let s = st();
    let id = written(sum_work(&mut d.conn, "s1", "sum-old", "old work", false, Some(T0 - 40 * D), &s, T0)).0;
    let r = row(&d.conn, id);
    assert_eq!((r.occurred_ms, r.created_ms, r.expires_ms), (T0 - 40 * D, T0, T0), "the deadline is no later than the write");
    assert_eq!(r.state, "active");
    assert!(!visible(&d.conn, id, T0), "hidden at once");
    assert!(exists(&d.conn, id));
    walk(&d.conn, T0 + 400 * D);
    assert!(matches!(policy::prune(&mut d.conn, &loaded(st()), T0 + 400 * D, false).unwrap(), PruneOutcome::Done { deleted: 1, .. }));
    assert!(!exists(&d.conn, id), "deleted by the prune after the grace");
}

#[test]
fn a_held_checkpoint_keeps_the_protected_expiry_and_stores_the_work_based_deadline_in_its_task() {
    let mut d = db();
    let s = st();
    let fresh = written(sum_work(&mut d.conn, "s1", "sum-a", "unfinished", true, Some(T0 - 2 * D), &s, T0)).0;
    let r = row(&d.conn, fresh);
    assert_eq!((r.expires_ms, r.occurred_ms, r.created_ms), (policy::HELD_EXPIRES, T0 - 2 * D, T0));
    let deadline = |c: &Connection, id: i64| -> i64 { c.query_row("SELECT head_expires_ms FROM task WHERE head_id = ?1", [id], |r| r.get(0)).unwrap() };
    assert_eq!(deadline(&d.conn, fresh), T0 + 28 * D);
    let old = written(sum_work(&mut d.conn, "s2", "sum-b", "unfinished and old", true, Some(T0 - 40 * D), &s, T0)).0;
    assert_eq!(row(&d.conn, old).expires_ms, policy::HELD_EXPIRES, "still protected");
    assert_eq!(deadline(&d.conn, old), T0, "a passed work deadline is raised to the write");
}

#[test]
fn the_event_id_and_the_replay_do_not_depend_on_the_work_time() {
    let mut d = db();
    let s = st();
    let first = written(sum_work(&mut d.conn, "s1", "sum-r", "same input", false, Some(T0 - 2 * D), &s, T0)).0;
    let again = sum_work(&mut d.conn, "s1", "sum-r", "same input", false, Some(T0 - D), &s, T0 + H);
    assert!(matches!(again, Outcome::Written { id, replayed: true, .. } if id == first), "{again:?}");
    assert_eq!(row(&d.conn, first).occurred_ms, T0 - 2 * D, "the stored row is as first written");
    let n: i64 = d.conn.query_row("SELECT count(*) FROM memory WHERE kind = 'checkpoint'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

#[test]
fn retention_apply_after_the_change_keeps_each_checkpoint_deadline_on_its_work_time() {
    let mut d = db();
    let s = st();
    let id = written(sum_work(&mut d.conn, "s1", "sum-a", "finished work", false, Some(T0 - 2 * D), &s, T0)).0;
    let mut shorter = st();
    shorter.retention_checkpoint = std::time::Duration::from_secs(10 * 86_400);
    let plan = match policy::retention_apply(&mut d.conn, &shorter, T0, None).unwrap() {
        RetentionOutcome::Plan(p) => p,
        other => panic!("{other:?}"),
    };
    assert!(matches!(policy::retention_apply(&mut d.conn, &shorter, T0, Some(&plan)).unwrap(), RetentionOutcome::Applied(_)));
    assert_eq!(row(&d.conn, id).expires_ms, T0 - 2 * D + 10 * D, "computed from occurred_ms");
}

/// The readers on the checkpoint index of a worktree answer in work order (the index's order, so their reads stay bounded): a row written
/// later for earlier work does not outrank the newest work.
#[test]
fn the_worktree_readers_of_the_checkpoint_index_answer_in_work_order() {
    let mut d = db();
    let s = st();
    // written first: the newest work; written later: older work (a drain of late summaries), finished and unfinished
    let newest = written(sum_work(&mut d.conn, "s1", "sum-a", "newest work", false, Some(T0 - H), &s, T0)).0;
    let late = written(sum_work(&mut d.conn, "s2", "sum-b", "late finished", false, Some(T0 - 5 * H), &s, T0 + H)).0;
    let late_held = written(sum_work(&mut d.conn, "s3", "sum-c", "late unfinished", true, Some(T0 - 6 * H), &s, T0 + 2 * H)).0;
    let rows = policy::newest_live_in_worktree(&d.conn, "p", T0 + 3 * H, "m.kind = 'checkpoint' AND m.worktree_id = ?3", &[&"w"], 8).unwrap();
    assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [newest, late, late_held], "newest work first, not newest write first");
    let rows = policy::newest_live_in_worktree(&d.conn, "p", T0 + 3 * H, "m.kind = 'checkpoint' AND m.worktree_id = ?3", &[&"w"], 1).unwrap();
    assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [newest], "a bounded read keeps the newest work");
    // the handoff head of the worktree: the newer work of its protected and ordinary rows, whichever was written last
    let heads = |c: &Connection, now: i64| -> Vec<i64> {
        let mut st = c.prepare(policy::HANDOFFS_IN).unwrap();
        st.query_map(rusqlite::named_params! {":now": now, ":before": 40 * D, ":grace": 7 * D, ":project": "p", ":worktree": "w"}, |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(heads(&d.conn, T0 + 3 * H), [newest]);
    // a protected row of newer work is the head and hides the older ordinary rows, even those written after it (it is no handoff)
    written(sum_work(&mut d.conn, "s4", "sum-d", "newest unfinished", true, Some(T0), &s, T0 + 4 * H));
    written(sum_work(&mut d.conn, "s5", "sum-e", "older and finished", false, Some(T0 - 2 * H), &s, T0 + 5 * H));
    assert_eq!(heads(&d.conn, T0 + 6 * H), Vec::<i64>::new());
}


// ---- 0020 P2: the continuation guard and count eviction in work order (spec 2) ----

/// An unfinished summary that names the head it continues, with its work time.
#[allow(clippy::too_many_arguments)]
fn sum_cont_work(c: &mut Connection, sess: &str, eid: &str, goal: &str, sources: &[i64], cont: Option<policy::Cont>, work: i64, s: &Settings, w: i64) -> Outcome {
    let g = gs("main", Some('a'));
    let input = policy::CheckpointInput { event_id: Some(eid), open: &["more"], work_ms: Some(work), ..cp(goal, sources) };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_summary_in(&tx, &origin(Trust::Agent, sess, &g), &input, s, w, &[], &[], cont).unwrap();
    tx.commit().unwrap();
    out
}

fn head_of_task(c: &Connection, task: i64) -> (i64, i64) {
    c.query_row("SELECT head_id, head_expires_ms FROM task WHERE id = ?1", [task], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

#[test]
fn work_order_a_write_for_older_work_than_the_head_is_an_ordinary_row_and_the_head_stays() {
    let mut d = db();
    let s = st();
    let head = written(sum_work(&mut d.conn, "s1", "sum-a", "the task", true, Some(T0), &s, T0)).0;
    let task = task_of(&d.conn, head);
    let (_, head_deadline) = head_of_task(&d.conn, task);
    // a late summary of the same task: it names the head and is unfinished, but its work is before the head's
    let late = written(sum_cont_work(&mut d.conn, "s2", "sum-b", "the task", &[head], Some(policy::Cont { task, head }), T0 - H, &s, T0 + H)).0;
    let r = row(&d.conn, late);
    assert_eq!((r.occurred_ms, r.created_ms), (T0 - H, T0 + H));
    assert_eq!(r.expires_ms, T0 - H + 30 * D, "an ordinary row: not held, its deadline counts from its work");
    let late_task: Option<i64> = d.conn.query_row("SELECT task_id FROM memory WHERE id = ?1", [late], |x| x.get(0)).unwrap();
    assert_eq!(late_task, None, "no task");
    assert_eq!(sources(&d.conn, late).iter().map(|x| x.0).collect::<Vec<_>>(), [head], "its source link is kept");
    assert_eq!(head_of_task(&d.conn, task), (head, head_deadline), "the task still names its head, with its own deadline");
    let h = row(&d.conn, head);
    assert_eq!((h.state.as_str(), h.expires_ms), ("active", policy::HELD_EXPIRES), "the head is untouched");
    let tasks: i64 = d.conn.query_row("SELECT count(*) FROM task", [], |x| x.get(0)).unwrap();
    assert_eq!(tasks, 1);
}

#[test]
fn work_order_a_write_for_work_equal_to_or_after_the_head_takes_the_position_over() {
    let mut d = db();
    let s = st();
    let head = written(sum_work(&mut d.conn, "s1", "sum-a", "the task", true, Some(T0), &s, T0)).0;
    let task = task_of(&d.conn, head);
    // a late summary first leaves the position alone; the next write, for work not before the head's, takes it
    written(sum_cont_work(&mut d.conn, "s2", "sum-b", "the task", &[head], Some(policy::Cont { task, head }), T0 - H, &s, T0 + H));
    let equal = written(sum_cont_work(&mut d.conn, "s3", "sum-c", "the task", &[head], Some(policy::Cont { task, head }), T0, &s, T0 + 2 * H)).0;
    assert_eq!(head_of_task(&d.conn, task).0, equal, "an equal work time continues");
    assert_eq!((state(&d.conn, head).as_str(), row(&d.conn, equal).expires_ms), ("superseded", policy::HELD_EXPIRES));
    let after = written(sum_cont_work(&mut d.conn, "s4", "sum-d", "the task", &[equal], Some(policy::Cont { task, head: equal }), T0 + H, &s, T0 + 3 * H)).0;
    assert_eq!(head_of_task(&d.conn, task).0, after, "later work continues");
    assert_eq!(task_of(&d.conn, after), task);
}

/// A finished summary of the branch `branch` for the work time `work`, written at `w`.
#[allow(clippy::too_many_arguments)]
fn sum_branch(c: &mut Connection, branch: &str, goal: &str, open: bool, work: i64, s: &Settings, w: i64) -> i64 {
    let g = gs(branch, Some('a'));
    let eid = format!("sum-{goal}");
    let input = policy::CheckpointInput { event_id: Some(&eid), open: if open { &["more"] } else { &[] }, work_ms: Some(work), ..cp(goal, &[]) };
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let out = policy::write_summary_in(&tx, &origin(Trust::Agent, "s1", &g), &input, s, w, &[], &[], None).unwrap();
    tx.commit().unwrap();
    written(out).0
}

fn live_cps(c: &Connection) -> Vec<i64> {
    c.prepare("SELECT id FROM memory WHERE kind='checkpoint' AND state='active' ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn work_order_a_drain_of_late_rows_evicts_the_oldest_work_and_never_the_newest_work_or_the_new_row() {
    let mut d = db();
    let s = Settings { checkpoints_per_worktree: Cap::Limit(3), ..st() };
    let newest = sum_branch(&mut d.conn, "main", "newest", false, T0 + 5 * H, &s, T0 + 5 * H);
    // twelve late rows, each written after the one before for older work (more than any read window)
    let late: Vec<i64> = (1..=12).map(|i| sum_branch(&mut d.conn, "main", &format!("late-{i}"), false, T0 + 4 * H - i * 10 * 60_000, &s, T0 + 6 * H + i * 60_000)).collect();
    // the newest work is the branch's protected head, the first late row has the newest work of the rest, the last one is the new row
    assert_eq!(live_cps(&d.conn), [newest, late[0], late[11]]);
    let r = row(&d.conn, late[1]);
    assert_eq!((r.state.as_str(), r.forgotten_from.as_deref(), r.forget_root_id), ("forgotten", Some("active"), None), "a limit eviction is never restorable");
}

#[test]
fn work_order_each_branch_keeps_its_newest_work_and_a_late_row_survives_its_own_write() {
    let mut d = db();
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..st() };
    let a1 = sum_branch(&mut d.conn, "a", "a-newest", false, T0 + 5 * H, &s, T0 + 5 * H);
    let b1 = sum_branch(&mut d.conn, "b", "b-newest", false, T0 + 4 * H, &s, T0 + 5 * H + 60_000);
    let a2 = sum_branch(&mut d.conn, "a", "a-late-1", false, T0 + H, &s, T0 + 6 * H);
    assert_eq!(live_cps(&d.conn), [a1, b1, a2], "the late row is kept by its own write, above the limit by one branch");
    let a3 = sum_branch(&mut d.conn, "a", "a-late-2", false, T0, &s, T0 + 6 * H + 60_000);
    assert_eq!(live_cps(&d.conn), [a1, b1, a3], "the next write evicts the oldest work that is not a branch head");
}

#[test]
fn work_order_a_held_head_is_never_evicted_however_old_its_work() {
    let mut d = db();
    let s = Settings { checkpoints_per_worktree: Cap::Limit(1), ..st() };
    let held = sum_branch(&mut d.conn, "main", "held-old", true, T0 - 5 * H, &s, T0);
    assert_eq!(row(&d.conn, held).expires_ms, policy::HELD_EXPIRES);
    let f1 = sum_branch(&mut d.conn, "main", "f-newest", false, T0 + 5 * H, &s, T0 + 5 * H);
    let f2 = sum_branch(&mut d.conn, "main", "f-late-1", false, T0 + H, &s, T0 + 6 * H);
    assert_eq!(live_cps(&d.conn), [held, f1, f2]);
    let f3 = sum_branch(&mut d.conn, "main", "f-late-2", false, T0, &s, T0 + 6 * H + 60_000);
    assert_eq!(live_cps(&d.conn), [held, f1, f3]);
}


/// 0020 P8 (owed from P2): under an invalid checkpoint limit a write that raises the worktree's live count is refused as a whole. A late
/// write, for work older than the head it continues, is an ordinary row and frees nothing, so it counts as an increase; a write for work
/// not before the head's takes the head over in the same transaction and replaces it, so it is no increase.
#[test]
fn work_order_a_late_write_under_an_invalid_checkpoint_limit_counts_as_an_increase_and_a_continuing_one_does_not() {
    let mut d = db();
    let s = st();
    let head = written(sum_work(&mut d.conn, "s1", "sum-a", "the task", true, Some(T0), &s, T0)).0;
    let task = task_of(&d.conn, head);
    let bad = Settings { checkpoints_per_worktree: Cap::Invalid, ..st() };
    let count = |c: &Connection| -> (i64, i64) { c.query_row("SELECT count(*), (SELECT count(*) FROM task) FROM memory", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap() };
    let before = count(&d.conn);
    // late: its work is before the head's, so it would be an ordinary row on top of the head
    let o = sum_cont_work(&mut d.conn, "s2", "sum-b", "the task", &[head], Some(policy::Cont { task, head }), T0 - H, &bad, T0 + H);
    assert!(matches!(&o, Outcome::LimitInvalid(m) if m.contains("limits.checkpoints_per_worktree")), "{o:?}");
    assert_eq!(count(&d.conn), before, "nothing is stored: no row, no task");
    assert_eq!(head_of_task(&d.conn, task).0, head);
    assert_eq!(state(&d.conn, head), "active");
    // the same write for work equal to the head's continues it: the head is freed in the same transaction
    let cont = written(sum_cont_work(&mut d.conn, "s2", "sum-b", "the task", &[head], Some(policy::Cont { task, head }), T0, &bad, T0 + 2 * H)).0;
    assert_eq!(head_of_task(&d.conn, task).0, cont);
    assert_eq!(state(&d.conn, head), "superseded");
    assert_eq!(live_cps(&d.conn), [cont], "the count did not rise");
    // and a late one against the new head refuses again
    let o = sum_cont_work(&mut d.conn, "s3", "sum-c", "the task", &[cont], Some(policy::Cont { task, head: cont }), T0 - H, &bad, T0 + 3 * H);
    assert!(matches!(o, Outcome::LimitInvalid(_)), "{o:?}");
    assert_eq!(live_cps(&d.conn), [cont]);
}
