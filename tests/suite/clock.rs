use crate::common;
use common::*;
use membaton::policy::{self, ForgetOutcome, Now, Outcome, PruneOutcome, Target, Trust};
use membaton::settings::{Cap, Loaded, Settings};
use rusqlite::Connection;
use std::time::Duration;

const M: i64 = 60_000;

fn clock(c: &Connection, w: i64) -> Now {
    policy::clock(c, w).unwrap()
}

fn prune(c: &mut Connection, w: i64) -> PruneOutcome {
    policy::prune(c, &Loaded { settings: Settings::default(), errors: vec![], warnings: vec![] }, w, false).unwrap()
}

fn held(o: &PruneOutcome) -> bool {
    matches!(o, PruneOutcome::Held { .. })
}

fn cp_at(c: &mut Connection, goal: &str, s: &Settings, w: i64) -> i64 {
    written(policy::write_checkpoint(c, &origin(Trust::Agent, "s1", &gs("main", Some('a'))), &cp(goal, &[]), s, w).unwrap()).0
}

fn count(c: &Connection) -> i64 {
    c.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap()
}

#[test]
fn every_write_is_stamped_with_now() {
    let mut d = db();
    walk(&d.conn, T0 + 5 * H);
    let g = gs("main", Some('a'));
    // the wall clock stepped back two hours: :now stays at the high water
    let (a, _) = written(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &dec("t", "v1"), &Settings::default(), T0 + 3 * H).unwrap());
    let r = row(&d.conn, a);
    assert_eq!((r.occurred_ms, r.created_ms, r.verified_ms, r.chain_created_ms), (T0 + 5 * H, T0 + 5 * H, T0 + 5 * H, T0 + 5 * H));
    let (b, _) = written(policy::write_decision(&mut d.conn, &origin(Trust::User, "cli", &g), &dec("t", "v2"), &Settings::default(), T0 + 4 * H).unwrap());
    assert_eq!(row(&d.conn, a).state_changed_ms, Some(T0 + 5 * H));
    assert_eq!(row(&d.conn, b).verified_ms, T0 + 5 * H);
    forget_confirmed(&mut d.conn, "p", Target::Id(b), Trust::User, &Settings::default(), T0 + 4 * H).unwrap();
    assert_eq!(row(&d.conn, b).state_changed_ms, Some(T0 + 5 * H));
    let at: i64 = d.conn.query_row("SELECT at_ms FROM tombstone", [], |r| r.get(0)).unwrap();
    assert_eq!(at, T0 + 5 * H);
}

#[test]
fn after_35_days_off_expired_items_hide_at_once_and_new_ones_get_full_lifetime() {
    let mut d = db();
    let s = Settings::default();
    let old = cp_at(&mut d.conn, "before", &s, T0);
    let w = T0 + 35 * D;
    assert!(!visible(&d.conn, old, w));
    assert!(clock(&d.conn, w + M).jump);
    let new = cp_at(&mut d.conn, "after", &s, w + 2 * M);
    assert_eq!(row(&d.conn, new).expires_ms, w + 2 * M + 30 * D);
    assert!(held(&prune(&mut d.conn, w + 3 * M)), "physical deletion waits for the jump");
    assert!(exists(&d.conn, old));
}

#[test]
fn a_ten_minute_plus_30_day_glitch_clears_and_its_rows_live_longer() {
    let mut d = db();
    let s = Settings::default();
    let g = T0 + 30 * D;
    assert!(clock(&d.conn, g).jump);
    let id = cp_at(&mut d.conn, "during glitch", &s, g + 5 * M);
    assert!(clock(&d.conn, g + 10 * M).jump);
    let n = clock(&d.conn, T0 + 11 * M);
    assert_eq!(n, Now { now: T0 + 11 * M, hw: T0 + 11 * M, jump: false });
    assert_eq!(membaton::db::meta_get(&d.conn, "jump_since_ms").unwrap(), None);
    assert_eq!(row(&d.conn, id).expires_ms, g + 5 * M + 30 * D);
    assert!(matches!(prune(&mut d.conn, T0 + 12 * M), PruneOutcome::Done { .. }));
    walk(&d.conn, T0 + 40 * D);
    prune(&mut d.conn, T0 + 40 * D);
    assert!(exists(&d.conn, id) && visible(&d.conn, id, T0 + 40 * D));
}

#[test]
fn a_second_jump_while_pending_restarts_the_accept_window() {
    // more than a day ahead of the last reading
    let d = db();
    let x = T0 + 5 * D;
    clock(&d.conn, x);
    clock(&d.conn, x + 30 * M);
    let y = x + 30 * M + 2 * D;
    clock(&d.conn, y);
    assert!(clock(&d.conn, y + 50 * M).jump);
    assert!(!clock(&d.conn, y + 61 * M).jump);
    assert_eq!(clock(&d.conn, y + 62 * M).hw, y + 62 * M);
    // more than an hour behind the last reading
    let d = db();
    clock(&d.conn, x);
    clock(&d.conn, x + 30 * M);
    let z = x - 90 * M;
    clock(&d.conn, z);
    assert!(clock(&d.conn, z + 59 * M).jump);
    assert!(!clock(&d.conn, z + 60 * M).jump);
    // continuous use with irregular call intervals accepts after one hour
    let d = db();
    for t in [0, 7, 19, 33, 58] {
        assert!(clock(&d.conn, x + t * M).jump, "{t}");
    }
    let n = clock(&d.conn, x + 61 * M);
    assert!(!n.jump && n.hw == x + 61 * M);
    let hold = membaton::db::meta_get(&d.conn, "prune_hold_until_ms").unwrap();
    assert_eq!(hold, Some((x + 61 * M + D).to_string()));
}

#[test]
fn during_a_forward_jump_an_agent_cannot_take_over_a_user_head_that_only_looks_expired() {
    let mut d = db();
    let g = gs("main", None);
    written(policy::write_decision(&mut d.conn, &origin(Trust::User, "cli", &g), &dec("t", "by hand"), &Settings::default(), T0).unwrap());
    let w = T0 + 100 * D; // the user head expires at T0 + 90 days, but hw is still T0
    let o = policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &dec("t", "agent"), &Settings::default(), w).unwrap();
    assert_eq!(o, Outcome::Rejected(policy::USER_DECISION.into()));
}

#[test]
fn work_order_eviction_at_the_limit_follows_the_work_time_not_the_write_order() {
    let mut d = db();
    let s = Settings { checkpoints_per_worktree: Cap::Limit(2), ..Default::default() };
    let first = cp_at(&mut d.conn, "first, stamped in the future", &s, T0 + 30 * D);
    clock(&d.conn, T0 + M); // back to normal
    let second = cp_at(&mut d.conn, "second", &s, T0 + 2 * M);
    assert!(row(&d.conn, first).occurred_ms > row(&d.conn, second).occurred_ms);
    let third = cp_at(&mut d.conn, "third", &s, T0 + 3 * M);
    // 0020 spec 2: the branch protects its greatest work time, so the row stamped by the wrong clock stays until later work passes it
    assert_eq!(row(&d.conn, second).state, "forgotten");
    assert_eq!((row(&d.conn, first).state.as_str(), row(&d.conn, third).state.as_str()), ("active", "active"));
}

#[test]
fn five_days_off_then_45_minutes_then_two_days_off_restarts_the_window() {
    let mut d = db();
    let s = Settings { retention_checkpoint: Duration::from_secs(2 * 86_400), ..Default::default() };
    let short = cp_at(&mut d.conn, "short", &s, T0);
    let x = T0 + 5 * D;
    for t in [0, 15, 30, 45] {
        assert!(clock(&d.conn, x + t * M).jump);
    }
    assert!(!visible(&d.conn, short, x + 45 * M), "really expired: hidden at once");
    assert!(held(&prune(&mut d.conn, x + 45 * M)));
    let y = x + 45 * M + 2 * D;
    assert!(clock(&d.conn, y).jump);
    assert!(clock(&d.conn, y + 45 * M).jump, "the window restarted at y");
    assert!(held(&prune(&mut d.conn, y + 50 * M)));
    assert!(!clock(&d.conn, y + 60 * M).jump);
    assert!(held(&prune(&mut d.conn, y + 61 * M)), "24-hour hold");
    assert!(exists(&d.conn, short));
    walk(&d.conn, y + 60 * M + D);
    assert!(matches!(prune(&mut d.conn, y + 60 * M + D), PruneOutcome::Done { deleted: 0, .. }), "hold over; grace not yet");
    walk(&d.conn, T0 + 10 * D);
    assert!(matches!(prune(&mut d.conn, T0 + 10 * D), PruneOutcome::Done { deleted: 1, .. }), "expiry + 7-day grace passed");
    assert!(!exists(&d.conn, short));
}

#[test]
fn a_two_day_backward_jump_is_accepted_after_an_hour_and_lifts_the_wrong_expiry() {
    let d = db();
    let mut c = d.conn;
    let s = Settings { retention_checkpoint: Duration::from_secs(2 * 86_400), ..Default::default() };
    let id = cp_at(&mut c, "two days", &s, T0);
    walk(&c, T0 + 3 * D);
    assert!(!visible(&c, id, T0 + 3 * D));
    let w = T0 + D;
    assert!(!visible(&c, id, w), "backward: :now stays at hw");
    assert!(clock(&c, w + 30 * M).jump);
    assert!(!clock(&c, w + 60 * M).jump);
    assert!(visible(&c, id, w + 61 * M), "documented: items that expired in that interval reappear");
}

#[test]
fn a_wrong_clock_for_90_minutes_loses_nothing() {
    let mut d = db();
    let s = Settings::default();
    let c = cp_at(&mut d.conn, "checkpoint", &s, T0);
    let (dec_id, _) = written(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &gs("main", None)), &dec("t", "x"), &s, T0).unwrap());
    let wrong = T0 + 60 * D;
    for t in (0..=90).step_by(10) {
        assert!(held(&prune(&mut d.conn, wrong + t * M)), "{t}");
    }
    assert!(!visible(&d.conn, c, wrong + 90 * M));
    // corrected: a backward jump against the accepted high water
    let back = T0 + 90 * M;
    for t in (0..=60).step_by(10) {
        assert!(held(&prune(&mut d.conn, back + t * M)), "{t}");
    }
    assert_eq!(count(&d.conn), 2);
    walk(&d.conn, back + 61 * M + D);
    assert!(matches!(prune(&mut d.conn, back + 61 * M + D), PruneOutcome::Done { deleted: 0, .. }));
    assert_eq!(count(&d.conn), 2);
    assert!(visible(&d.conn, c, back + 61 * M + D) && visible(&d.conn, dec_id, back + 61 * M + D));
}

#[test]
fn repeated_small_backward_steps_resurrect_nothing() {
    let mut d = db();
    let s = Settings { retention_checkpoint: Duration::from_secs(3600), ..Default::default() };
    let id = cp_at(&mut d.conn, "one hour", &s, T0);
    walk(&d.conn, T0 + 2 * H);
    let mut w = T0 + 2 * H;
    for _ in 0..100 {
        w -= 5 * M;
        assert!(!visible(&d.conn, id, w));
        w += M;
        assert!(!visible(&d.conn, id, w));
    }
    assert!(!clock(&d.conn, w).jump);
}

#[test]
fn after_a_real_35_day_gap_rejections_hold_until_membaton_prune() {
    let mut d = db();
    let s = Settings { retention_decision: Duration::from_secs(30 * 86_400), ..Default::default() };
    let g = gs("main", None);
    written(policy::write_decision(&mut d.conn, &origin(Trust::User, "cli", &g), &dec("user-topic", "by hand"), &s, T0).unwrap());
    let (f, _) = written(policy::write_decision(&mut d.conn, &origin(Trust::Agent, "s1", &g), &dec("gone", "x"), &s, T0).unwrap());
    assert!(matches!(forget_confirmed(&mut d.conn, "p", Target::Id(f), Trust::Agent, &s, T0).unwrap(), ForgetOutcome::Done { .. }));
    let w = T0 + 35 * D;
    let agent = |c: &mut Connection, topic: &str, t: i64| policy::write_decision(c, &origin(Trust::Agent, "s1", &g), &dec(topic, "agent"), &s, t).unwrap();
    for t in [w, w + 30 * M] {
        assert_eq!(agent(&mut d.conn, "user-topic", t), Outcome::Rejected(policy::USER_DECISION.into()));
        assert_eq!(agent(&mut d.conn, "gone", t), Outcome::Rejected(policy::FORGOTTEN_TOPIC.into()));
    }
    let l = Loaded { settings: s.clone(), errors: vec![], warnings: vec![] };
    assert!(held(&policy::prune(&mut d.conn, &l, w + 31 * M, true).unwrap()), "accepted, then held for 24 hours");
    let (id, rev) = written(agent(&mut d.conn, "user-topic", w + 32 * M));
    assert_eq!((rev, row(&d.conn, id).chain_created_ms), (2, w + 32 * M));
    written(agent(&mut d.conn, "gone", w + 32 * M));
}

#[test]
fn prune_stops_on_broken_settings() {
    let mut d = db();
    let l = Loaded { settings: Settings::default(), errors: vec!["settings.json: invalid JSON".into()], warnings: vec![] };
    assert_eq!(policy::prune(&mut d.conn, &l, T0, false).unwrap(), PruneOutcome::Stopped { complete: true });
}

#[test]
fn prune_drops_summary_log_rows_older_than_30_days() {
    let mut d = db();
    for (at, outcome) in [(T0 - 31 * D, "old"), (T0 - 29 * D, "kept")] {
        d.conn.execute("INSERT INTO summary_log(at_ms, outcome) VALUES (?1, ?2)", rusqlite::params![at, outcome]).unwrap();
    }
    assert!(matches!(prune(&mut d.conn, T0), PruneOutcome::Done { .. }));
    let left: String = d.conn.query_row("SELECT group_concat(outcome) FROM summary_log", [], |r| r.get(0)).unwrap();
    assert_eq!(left, "kept");
}
