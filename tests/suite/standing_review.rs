//! 0017 P5: the tick's standing review (age and drift flags, spec 6) on real repositories and worktrees; its events and what it leaves alone.
#![cfg(debug_assertions)]
use crate::common;

use common::*;
use membaton::core::Core;
use membaton::daemon::Home;
use membaton::hook::HookRequest;
use membaton::policy;
use membaton::review::{self, Applied, Guard, Verdict};
use membaton::scope::{self, Host};
use membaton::settings::Settings;
use rusqlite::params;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const END: i64 = policy::STANDING_EXPIRES;
const W0: i64 = 1_800_000_000_000 - 1_800_000_000_000 % policy::DAY + 12 * policy::HOUR;

struct Rig {
    core: Arc<Core>,
    repo: PathBuf,
    home: PathBuf,
    dir: TempDir,
}

impl Rig {
    fn new() -> Rig {
        Rig::at("repo")
    }

    /// The repository sits at `rel` below the test folder (a deeper stored path has ancestors of its own).
    fn at(rel: &str) -> Rig {
        let dir = TempDir::new("rev");
        let repo = dir.path().join(rel);
        new_repo(&repo);
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let core = Arc::new(Core::open(&home, "t".repeat(64), Settings::default(), loaded_git("git"), dir.path().join("userhome")).unwrap());
        Rig { core, repo, home, dir }
    }

    fn start_in(&self, cwd: &Path, sid: &str, w: i64) -> String {
        let req = HookRequest { host: "codex".into(), event: "session-start".into(), session_id: sid.into(), cwd: cwd.to_string_lossy().into_owned(), source: Some("startup".into()), ..Default::default() };
        let a = self.core.hook_at(Host::Codex, &req, w);
        assert!(a.log.is_none(), "{a:?}");
        scope::load_session(&self.core.conn(), Host::Codex, sid).unwrap().unwrap().project_id
    }

    /// A tick at `w` with the sessions seen just now, so they count as live (the quiet window is short).
    fn tick(&self, w: i64) {
        self.core.conn().execute("UPDATE session SET last_seen_ms = ?1", [w]).unwrap();
        self.tick_quiet(w);
    }

    fn tick_quiet(&self, w: i64) {
        self.core.tick(&Home { dir: self.home.clone(), test: true }, w);
    }

    fn standing(&self, project: &str, topic: &str, body: &str, verified: i64) -> i64 {
        let c = self.core.conn();
        let id = insert_decision(&c, project, policy::next_seq(&c).unwrap(), topic, &format!("Rule {topic}"), body, END);
        c.execute("UPDATE memory SET standing = 1, verified_ms = ?2 WHERE id = ?1", params![id, verified]).unwrap();
        id
    }

    fn flags(&self, id: i64) -> Vec<(String, bool)> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT kind, worktree_id <> '' FROM decision_flag WHERE memory_id = ?1 ORDER BY kind, worktree_id").unwrap();
        st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    fn detail(&self, id: i64) -> Vec<Option<String>> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT detail FROM decision_flag WHERE memory_id = ?1 AND kind = 'drift' ORDER BY worktree_id").unwrap();
        st.query_map([id], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// Every meta row except the sequence counter (a written event moves that one), as text.
    fn meta(&self, with_seq: bool) -> Vec<(String, String)> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT k, v FROM meta WHERE (?1 OR k <> 'next_seq') ORDER BY k").unwrap();
        st.query_map([with_seq], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    /// The stored root of the worktree a session is in.
    fn root_of(&self, sid: &str) -> String {
        self.core.conn().query_row("SELECT c.display_path FROM session s JOIN scope c ON c.id = s.worktree_id WHERE s.session_id = ?1", [sid], |x| x.get(0)).unwrap()
    }

    /// Every standing event as (decision, kind), oldest first.
    fn events_of(&self) -> Vec<(i64, String)> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT memory_id, kind FROM standing_event ORDER BY seq").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    /// Every flag as (decision, kind) in a stable order.
    fn all_flags(&self) -> Vec<(i64, String, String)> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT memory_id, kind, worktree_id FROM decision_flag ORDER BY memory_id, kind, worktree_id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    }

    fn events(&self) -> Vec<String> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT kind FROM standing_event ORDER BY seq").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }
}

fn touch(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "x").unwrap();
}

/// A junction `link` to `target`, both task-owned paths below the test folder.
fn junction(link: &Path, target: &Path) {
    assert!(link.is_absolute() && target.is_absolute());
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
    assert!(made.status.success(), "a junction: {made:?}");
}

/// A new commit in a worktree: its real HEAD moves, the daemon is told nothing.
fn advance(dir: &Path, name: &str) {
    commit(dir, name);
}

#[test]
fn the_tick_flags_age_once_at_the_exact_review_age_and_never_an_ordinary_decision() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let (exact, young) = (r.standing(&p, "exact", "no paths", W0 - 180 * D), r.standing(&p, "young", "no paths", W0 - 180 * D + 1));
    let c = r.core.conn();
    let ordinary = insert_decision(&c, &p, policy::next_seq(&c).unwrap(), "old", "Old", "b", W0 + 100 * D);
    drop(c);
    r.tick(W0);
    assert_eq!(r.flags(exact), vec![("age".to_string(), false)]);
    assert!(r.flags(young).is_empty() && r.flags(ordinary).is_empty());
    assert_eq!(r.events(), vec!["flagged"]);
    // repeated ticks add nothing
    r.tick(W0);
    r.tick(W0);
    assert_eq!((r.flags(exact).len(), r.events()), (1, vec!["flagged".to_string()]));
    // the young one reaches the age a millisecond later
    r.tick(W0 + 1);
    assert_eq!(r.flags(young), vec![("age".to_string(), false)]);
    assert_eq!(r.events().len(), 2);
}

#[test]
fn every_due_row_is_flagged_in_one_tick_whatever_the_batch_size() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let ids: Vec<i64> = (0..450).map(|i| r.standing(&p, &format!("t{i}"), "no paths", W0 - 181 * D)).collect();
    r.tick(W0);
    let flagged: i64 = r.core.conn().query_row("SELECT count(*) FROM decision_flag WHERE kind = 'age'", [], |x| x.get(0)).unwrap();
    assert_eq!((flagged, r.events().len()), (ids.len() as i64, ids.len()), "no per-tick ceiling");
    r.tick(W0 + H);
    assert_eq!(r.events().len(), ids.len());
}

#[test]
fn drift_follows_the_real_head_with_no_stop_and_a_stale_stored_head() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    // the stored Stop head is stale and never updated: only the real HEAD decides
    r.core.conn().execute("UPDATE session SET stop_worktree = worktree_id, stop_head = ?1", [sha('a')]).unwrap();
    touch(&r.repo.join("docs").join("exists.md"));
    let id = r.standing(&p, "paths", "Keep docs/exists.md and src/gone/missing.rs in step.", W0);
    r.tick(W0);
    assert_eq!(r.flags(id), vec![("drift".to_string(), true)]);
    assert_eq!(r.detail(id), vec![Some("src/gone/missing.rs".to_string())]);
    assert_eq!(r.events(), vec!["flagged"]);
    // the same real HEAD again: no second check or event
    r.tick(W0 + H);
    assert_eq!(r.events(), vec!["flagged"]);
    // the file appears but the HEAD does not move: the flag stays
    touch(&r.repo.join("src").join("gone").join("missing.rs"));
    r.tick(W0 + 2 * H);
    assert_eq!(r.flags(id).len(), 1);
    // a real local commit is a new HEAD with every path found: it clears the flag, once
    advance(&r.repo, "second");
    r.tick(W0 + 3 * H);
    assert!(r.flags(id).is_empty());
    assert_eq!(r.events(), vec!["flagged", "unflagged"]);
    r.tick(W0 + 4 * H);
    assert_eq!(r.events().len(), 2);
    let c = r.core.conn();
    let cols: Vec<String> = c.prepare("SELECT name FROM pragma_table_info('standing_event')").unwrap().query_map([], |x| x.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(cols, ["seq", "project_id", "memory_id", "kind", "at_ms"]);
}

#[test]
fn a_branch_switch_is_a_new_head_and_both_directions_are_judged_on_the_files_there() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let id = r.standing(&p, "paths", "Keep src/feat/only.rs in step.", W0);
    r.tick(W0);
    assert_eq!(r.flags(id).len(), 1, "missing on main");
    git(&r.repo, &["checkout", "-q", "-b", "feat"]);
    touch(&r.repo.join("src").join("feat").join("only.rs"));
    git(&r.repo, &["add", "-A"]);
    git(&r.repo, &["commit", "-q", "-m", "feat file"]);
    r.tick(W0 + H);
    assert!(r.flags(id).is_empty(), "present on feat");
    git(&r.repo, &["checkout", "-q", "main"]);
    r.tick(W0 + 2 * H);
    assert_eq!(r.flags(id).len(), 1, "missing again after switching back");
    assert_eq!(r.events(), vec!["flagged", "unflagged", "flagged"]);
}

#[test]
fn one_flag_per_worktree_one_event_for_the_row_and_the_last_clearing_unflags() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let wt2 = r.dir.path().join("wt2");
    git(&r.repo, &["worktree", "add", "-q", "-b", "other", wt2.to_str().unwrap()]);
    assert_eq!(r.start_in(&wt2, "s1", W0), p);
    let id = r.standing(&p, "paths", "Keep src/gone/missing.rs in step.", W0);
    r.tick(W0);
    assert_eq!(r.flags(id), vec![("drift".to_string(), true), ("drift".to_string(), true)], "a flag per worktree");
    assert_eq!(r.events(), vec!["flagged"], "one event for the first flag of its kind on the row");
    // the file exists in the first worktree only: its flag clears, the other still drifts, so no unflagged event
    touch(&r.repo.join("src").join("gone").join("missing.rs"));
    advance(&r.repo, "a");
    r.tick(W0 + H);
    assert_eq!(r.flags(id), vec![("drift".to_string(), true)]);
    assert_eq!(r.events(), vec!["flagged"]);
    touch(&wt2.join("src").join("gone").join("missing.rs"));
    advance(&wt2, "b");
    r.tick(W0 + 2 * H);
    assert!(r.flags(id).is_empty());
    assert_eq!(r.events(), vec!["flagged", "unflagged"]);
}

#[test]
fn a_head_that_moves_while_the_files_are_read_applies_nothing_and_is_read_again_at_the_next_tick() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let id = r.standing(&p, "paths", "Keep src/gone/missing.rs in step.", W0);
    let repo = r.repo.clone();
    review::run_with(&r.core, W0, &|| advance(&repo, "mid")).unwrap();
    assert!(r.flags(id).is_empty() && r.events().is_empty(), "the result belonged to another HEAD");
    r.tick(W0 + H);
    assert_eq!(r.flags(id).len(), 1, "read again at the head that is there now");
}

#[test]
fn a_failed_git_read_or_a_missing_worktree_is_no_evidence_and_no_false_flag() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let wt2 = r.dir.path().join("wt2");
    git(&r.repo, &["worktree", "add", "-q", "-b", "other", wt2.to_str().unwrap()]);
    r.start_in(&wt2, "s1", W0);
    let id = r.standing(&p, "paths", "Keep src/gone/missing.rs in step.", W0);
    let flagged = r.standing(&p, "flagged", "Keep src/other/missing.rs in step.", W0);
    r.core.conn().execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) SELECT ?1, 'drift', worktree_id, 0, 'src/other/missing.rs' FROM session WHERE session_id = 's0'", [flagged]).unwrap();
    // git cannot read the first repository and the second worktree's folder is gone
    std::fs::write(r.repo.join(".git").join("HEAD"), "garbage\n").unwrap();
    std::fs::remove_dir_all(&wt2).unwrap();
    r.tick(W0 + H);
    assert!(r.flags(id).is_empty(), "no false missing");
    assert_eq!(r.flags(flagged).len(), 1, "an earlier flag is neither cleared nor moved");
    assert!(r.events().is_empty());
}

#[test]
fn only_relative_paths_inside_the_worktree_count_and_a_link_or_unreadable_part_is_no_evidence() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let outside = r.standing(&p, "outside", "See ../outside/a.rs, /etc/none/b.rs and C:/none/c.rs.", W0);
    let back = r.standing(&p, "back", "Run src\\gone\\d.rs now.", W0);
    let target = r.dir.path().join("elsewhere");
    touch(&target.join("e.rs"));
    std::fs::create_dir_all(r.repo.join("src")).unwrap();
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(r.repo.join("src").join("link")).arg(&target).output().unwrap();
    assert!(made.status.success(), "a junction: {made:?}");
    let linked = r.standing(&p, "linked", "Use src/link/e.rs and src/link/none.rs.", W0);
    r.core.conn().execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) SELECT ?1, 'drift', worktree_id, 0, 'src/link/none.rs' FROM session WHERE session_id = 's0'", [linked]).unwrap();
    r.tick(W0);
    assert!(r.flags(outside).is_empty(), "outside, absolute and drive tokens are never checked");
    assert_eq!(r.flags(back), vec![("drift".to_string(), true)], "a backslash reads as a separator");
    assert_eq!(r.flags(linked), vec![("drift".to_string(), true)], "no evidence through a reparse point: the flag neither moves nor clears");
    assert_eq!(r.events(), vec!["flagged"], "only the backslash row raised an event");
}

#[test]
fn a_missing_path_after_twenty_found_ones_is_still_seen_and_the_stored_path_is_bounded() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let mut body = String::new();
    for i in 0..25 {
        touch(&r.repo.join("src").join(format!("f{i}.rs")));
        body.push_str(&format!("src/f{i}.rs "));
    }
    let long = format!("src/{0}/{0}/{0}/z.rs", "d".repeat(100));
    body.push_str(&long);
    let id = r.standing(&p, "many", &body, W0);
    r.tick(W0);
    assert_eq!(r.flags(id).len(), 1, "the 26th token is checked too");
    let detail = r.detail(id).pop().unwrap().unwrap();
    assert_eq!(detail.chars().count(), 200, "the stored path is cut to 200 characters");
    let want = membaton::inject::cut(&membaton::redact::redact(&long, &membaton::redact::Opts { entropy: false, daemon_token: Some(&"t".repeat(64)) }), 200);
    assert_eq!(detail, want);
}

#[test]
fn a_row_changed_or_purged_during_the_work_or_another_worktree_takes_no_flag() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let (wt, root): (String, String) = r.core.conn().query_row("SELECT s.worktree_id, c.display_path FROM session s JOIN scope c ON c.id = s.worktree_id", [], |x| Ok((x.get(0)?, x.get(1)?))).unwrap();
    let (replaced, purged, kept) = (r.standing(&p, "a", "src/x.rs", W0), r.standing(&p, "b", "src/y.rs", W0), r.standing(&p, "c", "src/z.rs", W0));
    let miss = |id| (id, Verdict::Missing("src/gone.rs".into()));
    let g = Guard { project: &p, worktree: &wt, root: &root };
    // a revision (superseded), a purge (gone) and a worktree that is not the session's: nothing is applied for them
    r.core.conn().execute("UPDATE memory SET state = 'superseded' WHERE id = ?1", [replaced]).unwrap();
    r.core.conn().execute("DELETE FROM memory WHERE id = ?1", [purged]).unwrap();
    assert_eq!(review::apply(&r.core, &g, &[miss(replaced), miss(purged), miss(kept)], W0).unwrap(), Applied::Partial, "a row that is gone leaves the check incomplete, the live one is applied");
    assert!(r.flags(replaced).is_empty() && r.flags(purged).is_empty());
    assert_eq!(r.flags(kept).len(), 1);
    assert_eq!(r.events(), vec!["flagged"]);
    let other = Guard { project: &p, worktree: "no-such-worktree", root: &root };
    assert_eq!(review::apply(&r.core, &other, &[miss(kept)], W0).unwrap(), Applied::Refused);
    let moved = Guard { project: &p, worktree: &wt, root: "D:\\elsewhere" };
    assert_eq!(review::apply(&r.core, &moved, &[(kept, Verdict::Found)], W0).unwrap(), Applied::Refused);
    assert_eq!(review::apply(&r.core, &g, &[(kept, Verdict::Unknown)], W0).unwrap(), Applied::Partial, "no evidence is not a complete judgment");
    assert_eq!(review::apply(&r.core, &g, &[miss(kept)], W0).unwrap(), Applied::Complete);
    assert_eq!(r.flags(kept).len(), 1, "nothing was cleared");
}

#[test]
fn the_review_never_writes_clock_state_skipped_held_or_backwards() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let id = r.standing(&p, "paths", "Keep src/gone/missing.rs in step.", W0 - 200 * D);
    let before = r.meta(true);
    // far forward, far backward: the rule is not called, nothing is written
    for w in [W0 + 3 * D, W0 - 3 * D] {
        review::run(&r.core, w).unwrap();
        assert_eq!(r.meta(true), before, "w = {w}");
        assert!(r.flags(id).is_empty() && r.events().is_empty());
    }
    // a pending jump holds the review: no flag, no clock key moved
    r.core.conn().execute("INSERT INTO meta(k, v) VALUES ('jump_since_ms', ?1), ('jump_last_w_ms', ?1)", [(W0 + 3 * D).to_string()]).unwrap();
    let held = r.meta(true);
    review::run(&r.core, W0 + H).unwrap();
    assert_eq!(r.meta(true), held);
    assert!(r.flags(id).is_empty() && r.events().is_empty());
    r.core.conn().execute("DELETE FROM meta WHERE k IN ('jump_since_ms', 'jump_last_w_ms')", []).unwrap();
    // a small step back is the rule's normal case: it works at the high-water mark and only the event counter moves
    let clock_keys = |m: Vec<(String, String)>| m.into_iter().filter(|(k, _)| k != "next_seq").collect::<Vec<_>>();
    let steady = clock_keys(r.meta(false));
    review::run(&r.core, W0 - H).unwrap();
    assert_eq!(clock_keys(r.meta(false)), steady, "no clock key written");
    assert_eq!(r.flags(id), vec![("age".to_string(), false), ("drift".to_string(), true)], "age is due and the live worktree is checked at the clock of the high-water mark");
}

#[test]
fn a_worktree_with_no_live_session_is_not_checked() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let id = r.standing(&p, "paths", "Keep src/gone/missing.rs in step.", W0);
    r.tick_quiet(W0 + 3 * D);
    assert!(r.flags(id).is_empty(), "the session is long quiet");
}

#[test]
fn a_project_without_candidate_rows_costs_no_git_read_and_is_not_marked_reviewed() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let before = review::git_reads();
    // no standing row at all, then a standing row that names no path, then an ordinary decision that does
    let c = r.core.conn();
    insert_decision(&c, &p, policy::next_seq(&c).unwrap(), "plain", "Plain", "src/gone/missing.rs", W0 + 100 * D);
    drop(c);
    r.tick(W0);
    r.standing(&p, "nopath", "Prefer small functions.", W0);
    r.tick(W0 + 1);
    assert_eq!(review::git_reads(), before, "nothing to check: Git is not asked");
    // a row written later is checked at the HEAD that was already there: the empty scope was never marked reviewed
    let id = r.standing(&p, "paths", "Keep src/gone/missing.rs in step.", W0);
    r.tick(W0 + 2);
    assert_eq!(r.flags(id).len(), 1);
    assert!(review::git_reads() > before);
}

#[test]
fn a_database_error_in_the_review_is_an_error_and_the_head_is_not_marked_checked() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let id = r.standing(&p, "paths", "Keep src/gone/missing.rs in step.", W0);
    r.core.conn().execute("DROP INDEX standing_order", []).unwrap();
    assert!(review::run(&r.core, W0).is_err(), "the failed read is not a checked head");
    r.core.conn().execute("CREATE INDEX standing_order ON memory(project_id, verified_ms, seq) WHERE state='active' AND standing=1", []).unwrap();
    review::run(&r.core, W0).unwrap();
    assert_eq!(r.flags(id).len(), 1, "the same head is read again and checked once the database answers");
}

#[test]
fn the_daemon_marks_standing_rows_in_paged_list_and_show_and_never_needs_the_sentinel_date() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let std_id = r.standing(&p, "rule", "plain", W0);
    let c = r.core.conn();
    let plain = insert_decision(&c, &p, policy::next_seq(&c).unwrap(), "p", "Plain", "b", W0 + 100 * D);
    c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'drift', 'w', ?2, 'src/a.rs')", params![std_id, W0]).unwrap();
    // a conflict flag's detail is a digest of the user's words (0017 spec 5.3): no admin answer may carry it
    c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'conflict', '', ?2, 'DIGEST-SECRET-0123')", params![std_id, W0 + 1]).unwrap();
    drop(c);
    let cwd = r.repo.to_string_lossy().into_owned();
    let list = r.core.admin_memory("list", &serde_json::json!({"cwd": cwd, "all": true, "paged": true}), W0).unwrap();
    let rows = list["rows"].as_array().unwrap();
    let of = |id: i64| rows.iter().find(|x| x["id"] == id).unwrap().clone();
    assert_eq!((of(std_id)["standing"].clone(), of(std_id)["flagged"].clone()), (serde_json::json!(true), serde_json::json!(true)));
    assert!(of(plain).get("standing").is_none() && of(plain).get("flagged").is_none());
    let show = r.core.admin_memory("show", &serde_json::json!({"cwd": cwd, "id": std_id}), W0).unwrap();
    assert_eq!(show["standing"], true);
    assert_eq!(
        show["flags"],
        serde_json::json!([{"kind": "conflict", "at_ms": W0 + 1, "count": 1}, {"kind": "drift", "at_ms": W0, "count": 1, "paths": ["src/a.rs"], "paths_omitted": 0}])
    );
    assert!(!show.to_string().contains("DIGEST-SECRET") && !list.to_string().contains("DIGEST-SECRET"));
    assert!(r.core.admin_memory("show", &serde_json::json!({"cwd": cwd, "id": plain}), W0).unwrap().get("flags").is_none());
}

#[test]
fn show_names_every_flag_kind_and_counts_the_drift_paths_it_leaves_out_exactly() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let id = r.standing(&p, "rule", "plain", W0);
    let c = r.core.conn();
    for i in 0..9 {
        // later rows of another kind must not be dropped behind the drift rows
        c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'drift', ?2, ?3, ?4)", params![id, format!("w{i}"), W0 + i, format!("src/f{i}.rs")]).unwrap();
    }
    c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'age', '', ?2, 'AGE-DETAIL-SECRET'), (?1, 'conflict', '', ?2, 'DIGEST-SECRET-0123')", params![id, W0 + 20]).unwrap();
    drop(c);
    let cwd = r.repo.to_string_lossy().into_owned();
    let show = r.core.admin_memory("show", &serde_json::json!({"cwd": cwd, "id": id}), W0).unwrap();
    let flags = show["flags"].as_array().unwrap();
    let kinds: Vec<&str> = flags.iter().map(|f| f["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["age", "conflict", "drift"]);
    let drift = &flags[2];
    assert_eq!((drift["count"].clone(), drift["paths"].as_array().unwrap().len(), drift["paths_omitted"].clone()), (serde_json::json!(9), 5, serde_json::json!(4)));
    assert_eq!(drift["paths"][0], "src/f0.rs");
    assert!(flags[0].get("paths").is_none() && flags[1].get("paths").is_none());
    assert!(!show.to_string().contains("SECRET"), "{show}");
}

#[test]
fn the_list_never_promises_a_cli_restore_for_a_forgotten_standing_chain_or_a_retired_standing_head() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let head = r.standing(&p, "std", "plain", W0);
    let c = r.core.conn();
    let seq = || policy::next_seq(&c).unwrap();
    // a cascaded child of the forgotten standing root, an ordinary forgotten decision with its own root, a retired standing head and a retired ordinary checkpoint
    let child = insert_decision(&c, &p, seq(), "child", "Child", "b", W0 + 100 * D);
    let plain = insert_decision(&c, &p, seq(), "plain", "Plain", "b", W0 + 100 * D);
    let retired = insert_decision(&c, &p, seq(), "ret", "Retired head", "b", 253_402_300_799_999);
    c.execute("UPDATE memory SET standing = 1, trust = 'user' WHERE id = ?1", [retired]).unwrap();
    c.execute("UPDATE memory SET state = 'forgotten', forgotten_from = 'active', forget_root_id = ?1, state_changed_ms = ?2 WHERE id IN (?1, ?3)", params![head, W0, child]).unwrap();
    c.execute("UPDATE memory SET state = 'forgotten', forgotten_from = 'active', forget_root_id = ?1, state_changed_ms = ?2 WHERE id = ?1", params![plain, W0]).unwrap();
    c.execute("UPDATE memory SET state = 'superseded', retired_ms = ?2, decision_retired = 1 WHERE id = ?1", params![retired, W0]).unwrap();
    // the standing roots are one read of the project's forgotten rows by index, once per page, never a scan of the table or a read per row
    let plan: Vec<String> = c.prepare(&format!("EXPLAIN QUERY PLAN {}", policy::STANDING_ROOTS_SQL)).unwrap().query_map(params![p, "[1,2]"], |x| x.get(3)).unwrap().map(Result::unwrap).collect();
    assert!(plan.iter().any(|l| l.contains("SEARCH") && l.contains("memory_live")) && !plan.iter().any(|l| l.starts_with("SCAN memory")), "{plan:?}");
    drop(c);
    let cwd = r.repo.to_string_lossy().into_owned();
    let list = r.core.admin_memory("list", &serde_json::json!({"cwd": cwd, "all": true, "paged": true}), W0 + H).unwrap();
    let rows = list["rows"].as_array().unwrap();
    let of = |id: i64| rows.iter().find(|x| x["id"] == id).unwrap().clone();
    let no_cli = |id: i64| of(id).get("cli_restore") == Some(&serde_json::json!(false));
    assert!(no_cli(head) && no_cli(child) && no_cli(retired), "{rows:?}");
    assert!(!no_cli(plain), "an ordinary forgotten root keeps its date and the CLI restore");
    assert!(of(head)["restorable_until"].as_i64().is_some(), "table C's deletion date stays");
    // what the CLI prints for the same answer
    let mut call = |op: &str, body: serde_json::Value| r.core.admin_memory(op, &body, W0 + H);
    struct Out(Vec<String>);
    impl membaton::setup::Ui for Out {
        fn say(&mut self, l: &str) {
            self.0.push(l.to_string());
        }
        fn console(&self) -> bool {
            false
        }
        fn read(&mut self, _: &str) -> Option<String> {
            None
        }
    }
    let mut out = Out(Vec::new());
    assert!(membaton::memcli::list(&mut call, &mut out, &cwd, true).unwrap());
    let line = |id: i64| out.0.iter().find(|l| l.starts_with(&format!("{id} "))).unwrap().clone();
    for id in [head, child] {
        assert!(line(id).contains("deleted from") && line(id).contains("refuses a root with a standing decision") && !line(id).contains("restorable until") && !line(id).contains("agent restores"), "{}", line(id));
    }
    assert!(line(retired).contains("retired, deleted from") && line(retired).contains("an agent restores it only with a verified rewrite"), "{}", line(retired));
    assert!(line(plain).contains("restorable until") && !line(plain).contains("refuses"), "{}", line(plain));
    assert!(!out.0.iter().any(|l| l.contains("9999")), "{:?}", out.0);
    // and the policy refuses what the list does not promise
    let refused = r.core.admin_memory("restore", &serde_json::json!({"cwd": cwd, "root_id": head}), W0 + H);
    assert_eq!(refused, Err(membaton::policy::STANDING_CLI.to_string()), "the policy refuses what the list does not promise");
}

#[test]
fn an_unreadable_path_is_no_evidence_keeps_a_prior_flag_and_is_retried_on_the_same_head_until_it_can_be_read() {
    let r = Rig::new();
    touch(&r.repo.join("src").join("a.rs"));
    git(&r.repo, &["add", "-A"]);
    git(&r.repo, &["commit", "-q", "-m", "a"]);
    let p = r.start_in(&r.repo, "s0", W0);
    let wt2 = r.dir.path().join("wt2");
    git(&r.repo, &["worktree", "add", "-q", "-b", "other", wt2.to_str().unwrap()]);
    r.start_in(&wt2, "s1", W0);
    let root = r.root_of("s0");
    // R1 is flagged for drift in the first worktree, though its file is there, and also carries an age and a conflict flag; R2 names a file nobody has
    let r1 = r.standing(&p, "one", "Keep src/a.rs in step.", W0 - 200 * D);
    let r2 = r.standing(&p, "two", "Keep src/miss.rs in step.", W0);
    {
        let c = r.core.conn();
        c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) SELECT ?1, 'drift', worktree_id, 0, 'src/a.rs' FROM session WHERE session_id = 's0'", [r1]).unwrap();
        c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'conflict', '', 0, 'DIGEST-SECRET-0123')", [r1]).unwrap();
    }
    let wt1 = r.core.conn().query_row::<String, _, _>("SELECT worktree_id FROM session WHERE session_id = 's0'", [], |x| x.get(0)).unwrap();
    let kinds = |id: i64| r.flags(id).into_iter().map(|f| f.0).collect::<Vec<_>>();
    let deny = review::deny_metadata(&[&format!("{root}/src/a.rs"), &format!("{root}/src/miss.rs")]);
    r.tick(W0);
    // the first worktree could not be judged: its prior flag stays, no flag appears there; the second worktree was judged
    assert_eq!(kinds(r1), ["age", "conflict", "drift"], "{:?}", r.all_flags());
    let drift_of = |id: i64| -> Vec<String> { r.core.conn().prepare("SELECT worktree_id FROM decision_flag WHERE memory_id = ?1 AND kind = 'drift'").unwrap().query_map([id], |x| x.get(0)).unwrap().map(Result::unwrap).collect() };
    assert_eq!(drift_of(r1), std::slice::from_ref(&wt1), "R1's flag in the first worktree was neither cleared nor moved");
    assert_eq!(drift_of(r2).len(), 1, "R2 is missing in the second worktree only so far: {:?}", r.all_flags());
    assert!(!drift_of(r2).contains(&wt1), "no false flag from an unreadable path");
    assert_eq!(r.events_of(), vec![(r1, "flagged".to_string()), (r2, "flagged".to_string())]);
    // the same HEAD again, still unreadable: nothing repeats
    r.tick(W0 + H);
    assert_eq!(r.events_of().len(), 2);
    assert_eq!(drift_of(r1), std::slice::from_ref(&wt1));
    // the error is gone and the HEAD is the same one: the worktree is checked now, R1's flag clears and R2 is flagged there as well
    drop(deny);
    r.tick(W0 + 2 * H);
    assert!(drift_of(r1).is_empty(), "the same HEAD is checked again once the files can be read");
    assert_eq!(drift_of(r2).len(), 2);
    assert_eq!(kinds(r1), ["age", "conflict"], "age and conflict stay with the cleared drift");
    assert_eq!(r.events_of(), vec![(r1, "flagged".to_string()), (r2, "flagged".to_string()), (r1, "unflagged".to_string())], "one more event: the last drift flag of R1 cleared; R2's second flag is no new event");
    // a completed check at this HEAD is not repeated
    r.tick(W0 + 3 * H);
    r.tick(W0 + 4 * H);
    assert_eq!(r.events_of().len(), 3);
    assert_eq!(drift_of(r2).len(), 2);
}

#[test]
fn a_row_replaced_while_the_files_are_read_is_not_marked_checked_and_is_checked_at_the_next_tick_on_the_same_head() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let old = r.standing(&p, "rule", "Keep src/a_gone.rs in step.", W0);
    review::run_with(&r.core, W0, &|| {
        // a revision: the checked row is superseded and the new standing row, which names another missing file, is the active one
        r.core.conn().execute("UPDATE memory SET state = 'superseded' WHERE id = ?1", [old]).unwrap();
        r.standing(&p, "rule2", "Keep src/b_gone.rs in step.", W0);
    })
    .unwrap();
    assert!(r.all_flags().is_empty() && r.events().is_empty(), "nothing is written for the replaced row, and the new one was not looked at");
    let new: i64 = r.core.conn().query_row("SELECT id FROM memory WHERE topic_key = 'rule2'", [], |x| x.get(0)).unwrap();
    r.tick(W0 + H);
    assert_eq!(r.flags(new), vec![("drift".to_string(), true)], "the replacing row is checked at the HEAD that was already there");
    assert!(r.flags(old).is_empty());
    assert_eq!(r.events_of(), vec![(new, "flagged".to_string())]);
    r.tick(W0 + 2 * H);
    assert_eq!(r.events_of().len(), 1, "stable: no repeat");
}

#[test]
fn a_row_added_while_the_files_are_read_is_checked_on_the_same_head_and_the_checked_row_keeps_one_flag() {
    let r = Rig::new();
    let p = r.start_in(&r.repo, "s0", W0);
    let first = r.standing(&p, "one", "Keep src/a_gone.rs in step.", W0);
    review::run_with(&r.core, W0, &|| {
        r.standing(&p, "two", "Keep src/b_gone.rs in step.", W0);
    })
    .unwrap();
    assert_eq!(r.flags(first).len(), 1, "the row that was read was checked");
    let second: i64 = r.core.conn().query_row("SELECT id FROM memory WHERE topic_key = 'two'", [], |x| x.get(0)).unwrap();
    assert!(r.flags(second).is_empty());
    r.tick(W0 + H);
    assert_eq!(r.flags(second).len(), 1, "the added row is not skipped because its worktree has a checked HEAD");
    assert_eq!(r.flags(first).len(), 1);
    assert_eq!(r.events_of(), vec![(first, "flagged".to_string()), (second, "flagged".to_string())]);
    r.tick(W0 + 2 * H);
    assert_eq!(r.events_of().len(), 2);
}

#[test]
fn a_link_above_at_or_inside_the_stored_root_is_no_evidence_for_a_flag_a_clear_or_a_git_read() {
    let r = Rig::at("base/repo");
    touch(&r.repo.join("src").join("b.rs"));
    git(&r.repo, &["add", "-A"]);
    git(&r.repo, &["commit", "-q", "-m", "b"]);
    let p = r.start_in(&r.repo, "s0", W0);
    // A has a flag though its file is not in the real tree; B's file is there. The tree that gets put behind the path has the opposite files.
    let a = r.standing(&p, "a", "Keep src/a.rs in step.", W0);
    let b = r.standing(&p, "b", "Keep src/b.rs in step.", W0);
    r.core.conn().execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) SELECT ?1, 'drift', worktree_id, 0, 'src/a.rs' FROM session WHERE session_id = 's0'", [a]).unwrap();
    let other = r.dir.path().join("other");
    new_repo(&other.join("repo"));
    touch(&other.join("repo").join("src").join("a.rs"));
    git(&other.join("repo"), &["add", "-A"]);
    git(&other.join("repo"), &["commit", "-q", "-m", "a"]);
    let unchanged = |r: &Rig, w: i64, case: &str| {
        let reads = review::git_reads();
        r.tick(w);
        assert_eq!(r.all_flags().len(), 1, "{case}: {:?}", r.all_flags());
        assert_eq!(r.flags(a), vec![("drift".to_string(), true)], "{case}: the prior flag stays");
        assert!(r.flags(b).is_empty(), "{case}: no flag from the other tree");
        assert!(r.events_of().is_empty(), "{case}: {:?}", r.events_of());
        // the root is plain in case 3, where only a path below it is a link: Git is asked about that HEAD, as it is before every check
        let asked = if case == "link in a path" { 2 } else { 0 };
        assert_eq!(review::git_reads() - reads, asked, "{case}: a root that cannot be trusted is not given to Git");
    };
    // 1. an ancestor above the stored root became a link after the scope was stored
    let (base, moved) = (r.dir.path().join("base"), r.dir.path().join("base-real"));
    std::fs::rename(&base, &moved).unwrap();
    junction(&base, &other);
    unchanged(&r, W0, "link above the root");
    std::fs::remove_dir(&base).unwrap();
    std::fs::rename(&moved, &base).unwrap();
    // 2. the stored root itself became a link
    let (repo, repo_real) = (base.join("repo"), base.join("repo-real"));
    std::fs::rename(&repo, &repo_real).unwrap();
    junction(&repo, &other.join("repo"));
    unchanged(&r, W0 + H, "link at the root");
    std::fs::remove_dir(&repo).unwrap();
    std::fs::rename(&repo_real, &repo).unwrap();
    // 3. the first part of a named path became a link
    let (src, src_real) = (repo.join("src"), repo.join("src-real"));
    std::fs::rename(&src, &src_real).unwrap();
    junction(&src, &other.join("repo").join("src"));
    unchanged(&r, W0 + 2 * H, "link in a path");
    std::fs::remove_dir(&src).unwrap();
    std::fs::rename(&src_real, &src).unwrap();
    // control: the real tree is back at the same HEAD that was never marked checked; a row that names a missing file is flagged, B is found
    let c = r.standing(&p, "c", "Keep src/c.rs in step.", W0);
    r.tick(W0 + 3 * H);
    assert_eq!(r.flags(c), vec![("drift".to_string(), true)]);
    assert!(r.flags(b).is_empty());
    assert_eq!(r.events_of(), vec![(c, "flagged".to_string())]);
    assert_eq!(r.root_of("s0"), scope::display_path(repo.to_str().unwrap()), "the stored root is the real one");
}


#[test]
fn a_head_that_applied_part_of_its_work_drops_the_earlier_completion_so_returning_to_the_first_head_is_checked_again() {
    let r = Rig::new();
    touch(&r.repo.join("src").join("x.rs"));
    touch(&r.repo.join("src").join("u.rs"));
    git(&r.repo, &["add", "-A"]);
    git(&r.repo, &["commit", "-q", "-m", "files"]);
    let p = r.start_in(&r.repo, "s0", W0);
    let root = r.root_of("s0");
    let one = r.standing(&p, "one", "Keep src/x.rs in step.", W0);
    let _two = r.standing(&p, "two", "Keep src/u.rs in step.", W0);
    // HEAD A: every path is found, the check is complete
    r.tick(W0);
    assert!(r.all_flags().is_empty() && r.events().is_empty());
    // HEAD B drops x.rs; u.rs cannot be read there, so the work is partial, but the missing x.rs is applied
    git(&r.repo, &["checkout", "-q", "-b", "feat"]);
    git(&r.repo, &["rm", "-q", "src/x.rs"]);
    git(&r.repo, &["commit", "-q", "-m", "drop x"]);
    let deny = review::deny_metadata(&[&format!("{root}/src/u.rs")]);
    r.tick(W0 + H);
    assert_eq!(r.flags(one), vec![("drift".to_string(), true)]);
    // back at HEAD A, still with u.rs unreadable: the flag B wrote belongs to B and is judged again
    git(&r.repo, &["checkout", "-q", "main"]);
    r.tick(W0 + 2 * H);
    assert!(r.flags(one).is_empty(), "A's earlier completion must not hide the flag that B wrote");
    assert_eq!(r.events_of(), vec![(one, "flagged".to_string()), (one, "unflagged".to_string())]);
    drop(deny);
}

#[test]
fn the_root_is_walked_from_the_volume_down_and_a_link_above_it_stops_the_walk_before_any_nested_path() {
    let r = Rig::at("base/repo");
    let p = r.start_in(&r.repo, "s0", W0);
    r.standing(&p, "a", "Keep src/a.rs in step.", W0);
    let other = r.dir.path().join("other");
    new_repo(&other.join("repo"));
    let (base, moved) = (r.dir.path().join("base"), r.dir.path().join("base-real"));
    std::fs::rename(&base, &moved).unwrap();
    junction(&base, &other);
    review::trace_metadata();
    r.tick(W0);
    let seen = review::take_metadata_trace();
    let key = base.to_string_lossy().replace('\\', "/").to_lowercase();
    assert_eq!(seen.last(), Some(&key), "the walk ends at the link: {seen:?}");
    assert!(seen.windows(2).all(|w| w[0].len() < w[1].len() && w[1].starts_with(&w[0])), "volume first, then each folder below it: {seen:?}");
    assert!(seen.iter().all(|s| s.len() <= key.len()), "nothing below the link was touched: {seen:?}");
    std::fs::remove_dir(&base).unwrap();
    std::fs::rename(&moved, &base).unwrap();
}

#[test]
fn a_link_that_appears_above_the_root_while_the_files_are_read_is_not_given_to_git_again_and_applies_nothing() {
    let r = Rig::at("base/repo");
    let p = r.start_in(&r.repo, "s0", W0);
    let id = r.standing(&p, "a", "Keep src/gone.rs in step.", W0);
    let other = r.dir.path().join("other");
    new_repo(&other.join("repo"));
    let (base, moved) = (r.dir.path().join("base"), r.dir.path().join("base-real"));
    let reads = review::git_reads();
    review::run_with(&r.core, W0, &|| {
        std::fs::rename(&base, &moved).unwrap();
        junction(&base, &other);
    })
    .unwrap();
    assert_eq!(review::git_reads() - reads, 1, "the HEAD is not read a second time through the redirected root");
    assert!(r.all_flags().is_empty() && r.events().is_empty());
    std::fs::remove_dir(&base).unwrap();
    std::fs::rename(&moved, &base).unwrap();
    // nothing was marked checked: the real tree is judged at the HEAD that was there
    r.tick(W0 + H);
    assert_eq!(r.flags(id), vec![("drift".to_string(), true)]);
}

#[test]
fn a_known_missing_path_beside_an_unreadable_one_is_flagged_but_never_a_complete_check_and_the_same_head_is_retried_until_all_are_judged() {
    let r = Rig::new();
    touch(&r.repo.join("src").join("den.rs"));
    git(&r.repo, &["add", "-A"]);
    git(&r.repo, &["commit", "-q", "-m", "den"]);
    let p = r.start_in(&r.repo, "s0", W0);
    let wt2 = r.dir.path().join("wt2");
    git(&r.repo, &["worktree", "add", "-q", "-b", "other", wt2.to_str().unwrap()]);
    r.start_in(&wt2, "s1", W0);
    let root = r.root_of("s0");
    let wt1: String = r.core.conn().query_row("SELECT worktree_id FROM session WHERE session_id = 's0'", [], |x| x.get(0)).unwrap();
    // both names a missing file and a file that cannot be read in the first worktree, one in each order; the second row also has an
    // earlier drift flag there, an age flag and a conflict flag
    let ab = r.standing(&p, "ab", "Keep src/gone.rs and src/den.rs in step.", W0);
    let ba = r.standing(&p, "ba", "Keep src/den.rs and src/gone.rs in step.", W0 - 200 * D);
    {
        let c = r.core.conn();
        c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'drift', ?2, 0, 'src/gone.rs')", params![ba, wt1]).unwrap();
        c.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms, detail) VALUES (?1, 'conflict', '', 0, 'DIGEST-SECRET-0123')", [ba]).unwrap();
    }
    let drift = |id: i64| -> Vec<String> {
        let c = r.core.conn();
        let mut st = c.prepare("SELECT worktree_id FROM decision_flag WHERE memory_id = ?1 AND kind = 'drift' ORDER BY worktree_id").unwrap();
        let mut v: Vec<String> = st.query_map([id], |x| x.get(0)).unwrap().map(Result::unwrap).collect();
        v.sort();
        v
    };
    let kinds = |id: i64| r.flags(id).into_iter().map(|f| f.0).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    let both = |id: i64| {
        let mut v = vec![wt1.clone(), r.core.conn().query_row::<String, _, _>("SELECT worktree_id FROM session WHERE session_id = 's1'", [], |x| x.get(0)).unwrap()];
        v.sort();
        let _ = id;
        v
    };
    let deny = review::deny_metadata(&[&format!("{root}/src/den.rs")]);
    // 1. the first worktree: the missing path is evidence, the unreadable one is not, so the flag stands and the check is not complete;
    // the second worktree reads everything and completes
    r.tick(W0);
    assert_eq!(drift(ab), both(ab), "known missing is flagged in both worktrees");
    assert_eq!(drift(ba), both(ba));
    assert_eq!(kinds(ba), ["age", "conflict", "drift"]);
    let first_events = vec![(ba, "flagged".to_string()), (ab, "flagged".to_string())];
    assert_eq!(r.events_of(), first_events, "age of the second row, then the first drift flag of the first; the second row's drift flag was already there");
    // 2. the same HEAD again: the first worktree is read again (no completion was recorded), and nothing repeats
    r.tick(W0 + H);
    assert_eq!((drift(ab), drift(ba), r.events_of()), (both(ab), both(ba), first_events.clone()));
    // 3. the missing file appears in the first worktree and the other path is still unreadable: no evidence to clear, so no flag moves
    touch(&r.repo.join("src").join("gone.rs"));
    r.tick(W0 + 2 * H);
    assert_eq!((drift(ab), drift(ba), r.events_of()), (both(ab), both(ba), first_events.clone()), "never cleared on an unknown path");
    // 4. the path can be read: the same HEAD is judged again, the first worktree's flags clear; the second worktree's, the age and
    // the conflict flag are not touched and no row is unflagged while a drift flag remains
    drop(deny);
    r.tick(W0 + 3 * H);
    let second = both(ab).into_iter().find(|w| *w != wt1).unwrap();
    assert_eq!((drift(ab), drift(ba)), (vec![second.clone()], vec![second.clone()]), "{:?}", r.all_flags());
    assert_eq!(kinds(ba), ["age", "conflict", "drift"]);
    assert_eq!(r.events_of(), first_events);
    // 5. the second worktree gets the file at a new HEAD: the last drift flags clear, once each
    touch(&wt2.join("src").join("gone.rs"));
    advance(&wt2, "b");
    r.tick(W0 + 4 * H);
    assert!(drift(ab).is_empty() && drift(ba).is_empty());
    assert_eq!(kinds(ba), ["age", "conflict"]);
    let mut events = r.events_of();
    assert_eq!(events.len(), 4);
    events.sort();
    let mut want = vec![(ba, "flagged".to_string()), (ab, "flagged".to_string()), (ab, "unflagged".to_string()), (ba, "unflagged".to_string())];
    want.sort();
    assert_eq!(events, want);
    // 6. every path judged at every HEAD: nothing repeats
    r.tick(W0 + 5 * H);
    r.tick(W0 + 6 * H);
    assert_eq!(r.events_of().len(), 4);
    assert!(drift(ab).is_empty() && drift(ba).is_empty());
}


#[test]
fn a_real_same_topic_standing_revision_during_the_probe_supersedes_the_checked_row_and_the_new_row_is_judged_once_at_the_next_tick() {
    use membaton::evidence::{Bound, Proof, Verified};
    use membaton::policy::{DecisionInput, Intent, Origin, Outcome, Trust};
    let r = Rig::new();
    let s = Settings::default();
    let p = r.start_in(&r.repo, "s0", W0);
    let wt: String = r.core.conn().query_row("SELECT worktree_id FROM session WHERE session_id = 's0'", [], |x| x.get(0)).unwrap();
    r.core.conn().execute("UPDATE session SET transcript_path = 'T-s0' WHERE session_id = 's0'", []).unwrap();
    // a verified quote bound to this project's session, as the production writer takes it
    let proof = Proof::Verified(Verified {
        chosen: false,
        strong: true,
        attest: "a".repeat(64),
        bound: Bound { host: Host::Codex, session: "s0".into(), project: p.clone(), worktree: wt.clone(), pid: None, ctime: None, path: "T-s0".into(), cand: None },
    });
    let git = gs("main", Some('a'));
    let o = Origin { project_id: &p, worktree_id: &wt, host: "codex", session_id: Some("s0"), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
    let write = |d: &DecisionInput, it: &Intent, at: i64| policy::write_decision_as(&mut r.core.conn(), &o, d, it, &s, at).unwrap();
    let (t1, t2) = (W0 + H, W0 + 2 * H);
    // A: a true standing decision made through the writer, naming a file that is missing
    walk(&r.core.conn(), W0);
    let first = DecisionInput { topic_key: "rule", title: "Rule", body: "Keep src/a_gone.rs in step.", evidence: None, expected_revision: Some(0), event_id: None };
    let Outcome::Written { id: a, revision: 1, .. } = write(&first, &Intent { standing: Some(true), expected_state: Some("none"), proof: Some(&proof), observed: None }, W0) else { panic!("A is written") };
    assert_eq!(r.events_of(), vec![(a, "added".to_string())]);
    // the review reads A's paths; while it does, the same topic is rewritten through the writer (same HEAD), which supersedes A
    walk(&r.core.conn(), t1);
    let second = DecisionInput { topic_key: "rule", title: "Rule", body: "Keep src/b_gone.rs in step.", evidence: None, expected_revision: Some(1), event_id: None };
    let written = std::cell::Cell::new(None);
    r.core.conn().execute("UPDATE session SET last_seen_ms = ?1", [t1]).unwrap();
    review::run_with(&r.core, t1, &|| written.set(Some(write(&second, &Intent { standing: None, expected_state: Some("active"), proof: Some(&proof), observed: None }, t1)))).unwrap();
    let outcome = written.take();
    let Some(Outcome::Written { id: b, revision: 2, replayed: false, .. }) = outcome else { panic!("B is written at revision 2: {outcome:?}") };
    assert_ne!(a, b, "a revision is a new row");
    let row = |id: i64| -> (String, String, i64, bool, i64) {
        r.core.conn().query_row("SELECT state, topic_key, revision, standing, id FROM memory WHERE id = ?1", [id], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?))).unwrap()
    };
    assert_eq!(row(a).0, "superseded");
    assert_eq!(row(b), ("active".to_string(), "rule".to_string(), 2, true, b), "the same topic, the next revision, still standing");
    let active: Vec<i64> = r.core.conn().prepare("SELECT id FROM memory WHERE topic_key = 'rule' AND state = 'active'").unwrap().query_map([], |x| x.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(active, [b]);
    // the stale result of A's probe wrote nothing: no flag, no review event; only the writer's own events
    assert!(r.all_flags().is_empty(), "{:?}", r.all_flags());
    let writer_events = r.events_of();
    assert_eq!(writer_events.len(), 2, "{writer_events:?}");
    assert_eq!(writer_events[0], (a, "added".to_string()));
    assert_eq!(writer_events[1].1, "changed");
    assert!(writer_events.iter().all(|e| e.1 != "flagged"));
    // the next tick, at the HEAD that was already there, judges B's file: missing, flagged once; A never
    r.tick(t2);
    assert_eq!(r.flags(b), vec![("drift".to_string(), true)]);
    assert_eq!(r.detail(b), vec![Some("src/b_gone.rs".to_string())]);
    assert!(r.flags(a).is_empty());
    let mut want = writer_events.clone();
    want.push((b, "flagged".to_string()));
    assert_eq!(r.events_of(), want, "exactly the writer's two events and one review event");
    // judged: later ticks neither flag again nor add an event
    r.tick(t2 + H);
    r.tick(t2 + 2 * H);
    assert_eq!(r.events_of(), want);
    assert_eq!(r.flags(b).len(), 1);
}
