//! 0028 P1 (U234): the living handoff document's store, its schema-13 migration and seed, its deletions (exclusion, forget, purge, clear)
//! and the commands that show and clear it. No MCP tool or injection exists yet (P2). Synthetic homes and ports only.
use crate::common;

use common::*;
use membaton::core::Core;
use membaton::db;
use membaton::exclusion;
use membaton::git;
use membaton::handoff::{self, Actor, Ctx, Document, Edit, Outcome, Read, Section, Who};
use membaton::language::Language;
use membaton::memcli;
use membaton::policy::{self, PruneOutcome, PurgeOutcome, RetentionOutcome, Shift, Target, Trust};
use membaton::scope::Host;
use membaton::settings::{Loaded, Settings};
use membaton::setup::Ui;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const A: Who<'static> = Who { actor: Actor::Agent, host: "codex", session: Some("S1") };
const B: Who<'static> = Who { actor: Actor::Agent, host: "claude", session: Some("S2") };
const SUM: Who<'static> = Who { actor: Actor::Summarizer, host: "codex", session: Some("S1") };
const MONTH: i64 = 30 * D;
/// A generous bound for one read or write by key: the hooks' own budget is seconds, and a debug build beside other test processes is slow.
const BUDGET: Duration = Duration::from_millis(1500);

fn st() -> Settings {
    Settings::default()
}

fn loaded() -> Loaded {
    Loaded { settings: st(), errors: vec![], warnings: vec![] }
}

fn ctx() -> Ctx<'static> {
    Ctx { token: None, language: None, retention_ms: MONTH }
}

fn add(s: Section, t: &str) -> Edit<'_> {
    Edit { add: vec![(s, t)], ..Edit::default() }
}

fn put(c: &mut Connection, who: &Who, e: Edit, w: i64) -> handoff::Edited {
    handoff::edit(c, "p", "w", who, &e, &ctx(), w).unwrap()
}

fn applied(e: &handoff::Edited) -> i64 {
    match e.outcome {
        Outcome::Applied { revision } => revision,
        ref o => panic!("expected an applied edit, got {o:?}"),
    }
}

fn doc(c: &Connection) -> Document {
    handoff::load(c, "p", "w").unwrap().expect("a document")
}

fn texts(c: &Connection, s: Section) -> Vec<String> {
    doc(c).section(s).map(|i| i.text.clone()).collect()
}

fn n(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn tmp_home(tag: &str) -> TempDir {
    TempDir::new(tag)
}

fn real_git() -> PathBuf {
    let reg = git::registry_install_path().expect("Git for Windows is registered");
    git::choose_git(Some(&reg), None).expect("cmd\\git.exe exists")
}

/// A checkpoint by an agent of the session in the worktree of project "p".
#[allow(clippy::too_many_arguments)]
fn ckpt(c: &mut Connection, host: &str, sid: &str, wt: &str, goal: &str, changed: &[&str], open: &[&str], next: &[&str], sources: &[i64], w: i64) -> i64 {
    // the retired writer gave a checkpoint 30 days (retention.checkpoint); an unfinished one also held a protected position (hold_unfinished, for the fixtures that need it)
    let id = Legacy { changed, why: "Because the old one was slow", open, next, worktree: wt, host, expires_ms: Some(w + MONTH), ..Legacy::new(sid, goal, sources) }.seed(c, w);
    // the retired writer also kept the verified list in the body
    c.execute("UPDATE memory SET body = json_set(body, '$.verified', json('[\"cargo test is green\"]')) WHERE id = ?1", [id]).unwrap();
    id
}

fn texts_of(d: &Document, s: Section) -> Vec<String> {
    d.section(s).map(|i| i.text.clone()).collect()
}

// ---- the store: edits ----

#[test]
fn an_edit_adds_skips_exact_duplicates_keeps_case_removes_sets_the_goal_and_a_no_op_writes_nothing() {
    let mut d = db();
    let r1 = applied(&put(&mut d.conn, &A, add(Section::Changed, "Parser rewritten"), T0));
    let revs = |c: &Connection| n(c, "SELECT count(*) FROM handoff_rev");
    // an exact duplicate (even from another session) writes no revision
    let dup = put(&mut d.conn, &B, add(Section::Changed, "Parser rewritten"), T0 + 1000);
    assert_eq!(dup.outcome, Outcome::Unchanged);
    assert_eq!((doc(&d.conn).revision, revs(&d.conn)), (r1, 1));
    // two texts that differ only in case are both kept; the same text in another section is another item; one edit adds an item once
    let e = Edit { add: vec![(Section::Changed, "parser rewritten"), (Section::Agreed, "Parser rewritten"), (Section::Agreed, "Parser rewritten")], ..Edit::default() };
    let r2 = applied(&put(&mut d.conn, &B, e, T0 + 2000));
    assert!(r2 > r1);
    assert_eq!(texts(&d.conn, Section::Changed), ["Parser rewritten", "parser rewritten"]);
    assert_eq!(texts(&d.conn, Section::Agreed), ["Parser rewritten"]);
    // an id that is not in the document is ignored, so the edit changes nothing
    assert_eq!(put(&mut d.conn, &A, Edit { remove: vec![987_654_321], ..Edit::default() }, T0 + 3000).outcome, Outcome::Unchanged);
    // a removal is one revision with its flag; the other items stay
    let first = doc(&d.conn).section(Section::Changed).next().unwrap().id;
    let r3 = applied(&put(&mut d.conn, &A, Edit { remove: vec![first], ..Edit::default() }, T0 + 4000));
    assert_eq!(texts(&d.conn, Section::Changed), ["parser rewritten"]);
    assert_eq!(n(&d.conn, &format!("SELECT removed FROM handoff_rev WHERE worktree_id='w' AND revision={r3}")), 1);
    // the goal: set once, the same goal and an empty one change nothing
    let r4 = applied(&put(&mut d.conn, &A, Edit { goal: Some("Ship the parser"), ..Edit::default() }, T0 + 5000));
    assert_eq!(n(&d.conn, &format!("SELECT goal_changed FROM handoff_rev WHERE worktree_id='w' AND revision={r4}")), 1);
    for g in ["Ship the parser", ""] {
        assert_eq!(put(&mut d.conn, &A, Edit { goal: Some(g), ..Edit::default() }, T0 + 6000).outcome, Outcome::Unchanged);
    }
    assert_eq!(doc(&d.conn).goal, "Ship the parser");
    // an edit with nothing in it returns the document and writes nothing
    let none = put(&mut d.conn, &A, Edit::default(), T0 + 7000);
    assert_eq!(none.outcome, Outcome::Unchanged);
    assert_eq!(none.doc.unwrap().revision, r4);
    assert_eq!(revs(&d.conn), 4, "one row per applied edit and no other");
    // a removal and an add in one edit: remove first, so the same text comes back as a new item
    let again = doc(&d.conn).section(Section::Agreed).next().unwrap().id;
    let r5 = applied(&put(&mut d.conn, &A, Edit { remove: vec![again], add: vec![(Section::Agreed, "Parser rewritten")], ..Edit::default() }, T0 + 8000));
    let now = doc(&d.conn);
    assert!(now.section(Section::Agreed).next().unwrap().id > again && now.revision == r5);
}

#[test]
fn limits_are_rejected_with_amounts_and_store_nothing() {
    let mut d = db();
    let seq = |c: &Connection| db::meta_get(c, "next_seq").unwrap();
    let excess = |e: &handoff::Edited| -> Vec<(String, String, usize, usize)> {
        match &e.outcome {
            Outcome::TooLong(v) => v.iter().map(|x| (x.field.to_string(), x.unit.to_string(), x.max, x.actual)).collect(),
            o => panic!("expected a limit failure, got {o:?}"),
        }
    };
    let before = seq(&d.conn);
    let goal = "g".repeat(121);
    assert_eq!(excess(&put(&mut d.conn, &A, Edit { goal: Some(goal.as_str()), ..Edit::default() }, T0)), [("goal".to_string(), "characters".to_string(), 120, 121)]);
    let long = "x".repeat(241);
    assert_eq!(excess(&put(&mut d.conn, &A, add(Section::Open, &long), T0)), [("open".to_string(), "characters".to_string(), 240, 241)]);
    let five: Vec<String> = (1..=5).map(|i| format!("item {i}")).collect();
    let e = Edit { add: five.iter().map(|t| (Section::Open, t.as_str())).collect(), ..Edit::default() };
    assert_eq!(excess(&put(&mut d.conn, &A, e, T0)), [("open".to_string(), "items".to_string(), 4, 5)]);
    let wide: Vec<String> = (1..=4).map(|i| format!("{i}{}", "y".repeat(75))).collect();
    let e = Edit { add: wide.iter().map(|t| (Section::Next, t.as_str())).collect(), ..Edit::default() };
    assert_eq!(excess(&put(&mut d.conn, &A, e, T0)), [("next".to_string(), "characters".to_string(), 300, 304)]);
    assert_eq!((n(&d.conn, "SELECT count(*) FROM handoff"), seq(&d.conn)), (0, before), "nothing stored, no revision or id drawn");
    // the amounts count what the document holds already
    let held = ["1".repeat(60), "2".repeat(60), "3".repeat(60)];
    let e = Edit { add: held.iter().map(|t| (Section::Open, t.as_str())).collect(), ..Edit::default() };
    let r = applied(&put(&mut d.conn, &A, e, T0 + 1000));
    let (four, one) = ("4".repeat(61), "5");
    assert_eq!(excess(&put(&mut d.conn, &A, add(Section::Open, &four), T0 + 2000)), [("open".to_string(), "characters".to_string(), 240, 241)]);
    let e = Edit { add: vec![(Section::Open, four.as_str()), (Section::Open, one)], ..Edit::default() };
    assert_eq!(excess(&put(&mut d.conn, &A, e, T0 + 3000)), [("open".to_string(), "items".to_string(), 4, 5), ("open".to_string(), "characters".to_string(), 240, 242)]);
    assert_eq!(doc(&d.conn).revision, r, "a refused edit changes nothing");
}

#[test]
fn language_redaction_and_the_event_id_rules_apply_to_stored_text() {
    let mut d = db();
    let en = Language::english();
    let c = Ctx { language: Some(&en), ..ctx() };
    let korean = "안녕하세요 결정";
    let e = handoff::edit(&mut d.conn, "p", "w", &A, &add(Section::Agreed, korean), &c, T0).unwrap();
    assert!(matches!(e.outcome, Outcome::Rejected(_)), "{:?}", e.outcome);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff"), 0);
    // the rule is the agents': the summarizer and the user store the same text
    for (who, at) in [(&SUM, T0 + 1000), (&Who::USER, T0 + 2000)] {
        let e = handoff::edit(&mut d.conn, "p", "w", who, &add(Section::Agreed, korean), &c, at).unwrap();
        assert!(matches!(e.outcome, Outcome::Applied { .. } | Outcome::Unchanged), "{:?}", e.outcome);
    }
    assert_eq!(texts(&d.conn, Section::Agreed), [korean]);
    // the daemon's own token never reaches a stored text, and a key that redaction would change is refused
    let token = "t".repeat(64);
    let c = Ctx { token: Some(&token), ..ctx() };
    let text = format!("the key {token} is in use");
    let e = handoff::edit(&mut d.conn, "p", "w", &A, &add(Section::Tried, &text), &c, T0 + 3000).unwrap();
    assert!(matches!(e.outcome, Outcome::Applied { .. }), "{:?}", e.outcome);
    let stored = texts(&d.conn, Section::Tried).remove(0);
    assert!(!stored.contains(&token) && stored.starts_with("the key "), "{stored}");
    let key = format!("e-{token}");
    let e = handoff::edit(&mut d.conn, "p", "w", &A, &Edit { event_id: Some(&key), ..add(Section::Tried, "more") }, &c, T0 + 4000).unwrap();
    assert!(matches!(e.outcome, Outcome::Rejected(_)), "{:?}", e.outcome);
    // the sum- prefix is the summarizer's
    let mut sum = |who: &Who, at| put(&mut d.conn, who, Edit { event_id: Some("sum-1"), ..add(Section::Tried, "ran it") }, at);
    assert!(matches!(sum(&A, T0 + 5000).outcome, Outcome::Rejected(_)));
    assert!(matches!(sum(&SUM, T0 + 6000).outcome, Outcome::Applied { .. }));
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff_event"), 1, "only the applied edit recorded its key");
}

#[test]
fn another_worktree_or_project_never_sees_or_changes_the_document() {
    let mut d = db();
    applied(&put(&mut d.conn, &A, Edit { goal: Some("Mine"), ..add(Section::Open, "secret open item") }, T0));
    assert!(handoff::load(&d.conn, "p", "w2").unwrap().is_none());
    assert!(handoff::load(&d.conn, "q", "w").unwrap().is_none());
    assert!(handoff::get(&d.conn, "q", "w", T0).unwrap().is_none());
    let e = handoff::edit(&mut d.conn, "q", "w", &A, &add(Section::Open, "intruder"), &ctx(), T0 + 1000).unwrap();
    assert!(matches!(e.outcome, Outcome::Rejected(_)) && e.doc.is_none(), "{:?}", e.outcome);
    let home = tmp_home("hoff-iso");
    assert!(matches!(handoff::read(&d.conn, home.path(), "q", "w", T0).unwrap(), Read::Doc(None)));
    assert_eq!(texts(&d.conn, Section::Open), ["secret open item"]);
    // a worktree of the project has its own document
    let other = handoff::edit(&mut d.conn, "p", "w2", &A, &add(Section::Open, "elsewhere"), &ctx(), T0 + 2000).unwrap();
    assert!(matches!(other.outcome, Outcome::Applied { .. }));
    assert_eq!(texts(&d.conn, Section::Open), ["secret open item"]);
    assert_eq!(handoff::documents(&d.conn, "p").unwrap().len(), 2);
}

#[test]
fn an_event_key_replays_conflicts_and_is_recorded_even_when_nothing_changed() {
    let mut d = db();
    let keyed = |id: &'static str, t: &'static str| Edit { event_id: Some(id), ..add(Section::Changed, t) };
    let r1 = applied(&put(&mut d.conn, &A, keyed("e1", "one"), T0));
    // the same key and payload applies nothing, whoever sends it and whatever happened since
    let removed = doc(&d.conn).items[0].id;
    applied(&put(&mut d.conn, &B, Edit { remove: vec![removed], ..Edit::default() }, T0 + 1000));
    let rev = doc(&d.conn).revision;
    let replay = put(&mut d.conn, &A, keyed("e1", "one"), T0 + 2000);
    assert_eq!(replay.outcome, Outcome::Replayed);
    assert!(texts(&d.conn, Section::Changed).is_empty() && doc(&d.conn).revision == rev && rev > r1, "a replay does not write the removed item back");
    // another payload under the key is a conflict and changes nothing
    assert_eq!(put(&mut d.conn, &A, keyed("e1", "two"), T0 + 3000).outcome, Outcome::Conflict);
    assert_eq!(doc(&d.conn).revision, rev);
    // a no-op is recorded: the same payload after another session's edit applies nothing, another payload conflicts
    let noop = || Edit { event_id: Some("e2"), remove: vec![987_654_321], ..Edit::default() };
    assert_eq!(put(&mut d.conn, &A, noop(), T0 + 4000).outcome, Outcome::Unchanged);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff_event WHERE revision IS NULL"), 1);
    applied(&put(&mut d.conn, &B, add(Section::Agreed, "other session"), T0 + 5000));
    let rev = doc(&d.conn).revision;
    assert_eq!(put(&mut d.conn, &A, noop(), T0 + 6000).outcome, Outcome::Replayed);
    assert_eq!(put(&mut d.conn, &A, Edit { event_id: Some("e2"), ..add(Section::Changed, "x") }, T0 + 7000).outcome, Outcome::Conflict);
    assert_eq!(doc(&d.conn).revision, rev);
    // the key is the worktree's: the same key in another worktree is a new edit
    let other = handoff::edit(&mut d.conn, "p", "w2", &A, &keyed("e1", "one"), &ctx(), T0 + 8000).unwrap();
    assert!(matches!(other.outcome, Outcome::Applied { .. }));
}

#[test]
fn revisions_and_item_ids_are_never_reused_after_a_clear_or_a_deletion() {
    let mut d = db();
    let r1 = applied(&put(&mut d.conn, &A, add(Section::Changed, "one"), T0));
    let id1 = doc(&d.conn).items[0].id;
    let cleared = handoff::clear(&mut d.conn, "p", "w", MONTH, T0 + 1000).unwrap();
    assert!(cleared.cleared && cleared.complete);
    assert!(doc(&d.conn).is_empty());
    let r2 = applied(&put(&mut d.conn, &A, add(Section::Changed, "two"), T0 + 2000));
    let id2 = doc(&d.conn).items[0].id;
    assert!(r2 > r1 && id2 > id1, "{r1} {r2} {id1} {id2}");
    // a document pruned after its grace and created again
    let late = T0 + 400 * D;
    walk(&d.conn, late);
    assert!(matches!(policy::prune(&mut d.conn, &loaded(), late, false).unwrap(), PruneOutcome::Done { .. }));
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff"), 0);
    let r3 = applied(&put(&mut d.conn, &A, add(Section::Changed, "three"), late));
    let id3 = doc(&d.conn).items[0].id;
    assert!(r3 > r2 && id3 > id2);
    assert!(r3 < db::meta_get(&d.conn, "next_seq").unwrap().unwrap().parse::<i64>().unwrap() + 1);
}

#[test]
fn an_edit_to_an_expired_document_starts_from_nothing() {
    let mut d = db();
    applied(&put(&mut d.conn, &A, Edit { goal: Some("Old goal"), ..add(Section::Open, "old open") }, T0));
    let old = doc(&d.conn);
    assert_eq!(old.expires_ms, T0 + MONTH);
    let late = T0 + 31 * D;
    walk(&d.conn, late);
    assert!(handoff::get(&d.conn, "p", "w", late).unwrap().is_none(), "an expired document is hidden");
    let r = applied(&put(&mut d.conn, &B, add(Section::Agreed, "fresh"), late));
    let now = doc(&d.conn);
    assert_eq!((now.goal.as_str(), texts_of(&now, Section::Open), texts_of(&now, Section::Agreed)), ("", vec![], vec!["fresh".to_string()]));
    assert_eq!((now.base_rev, now.revision), (r, r), "the content began again here");
    assert!(now.base_rev > old.base_rev && now.expires_ms == late + MONTH);
    // an edit that only removes from an expired document wipes it too
    let mut d = db();
    applied(&put(&mut d.conn, &A, add(Section::Open, "old open"), T0));
    walk(&d.conn, late);
    let id = doc(&d.conn).items[0].id;
    let e = put(&mut d.conn, &A, Edit { remove: vec![id], ..Edit::default() }, late);
    assert!(matches!(e.outcome, Outcome::Applied { .. }), "{:?}", e.outcome);
    assert!(doc(&d.conn).is_empty());
}

// ---- lifetime ----

#[test]
fn a_document_expires_retention_apply_recomputes_it_and_prune_deletes_it_after_the_grace_under_the_hold() {
    let mut d = db();
    applied(&put(&mut d.conn, &A, Edit { goal: Some("Ship"), ..add(Section::Open, "x") }, T0));
    assert_eq!(doc(&d.conn).expires_ms, T0 + MONTH);
    assert!(handoff::get(&d.conn, "p", "w", T0 + MONTH - 1).unwrap().is_some());
    assert!(handoff::get(&d.conn, "p", "w", T0 + MONTH).unwrap().is_none());
    // retention apply: a longer retention moves the expiry later, a shorter one that is already past hides it at once
    let at = T0 + 10 * D;
    walk(&d.conn, at);
    let days = |x: u64| Settings { retention_checkpoint: Duration::from_secs(x * 86_400), ..st() };
    let RetentionOutcome::Plan(plan) = policy::retention_apply(&mut d.conn, &days(20), at, None).unwrap() else { panic!("a plan") };
    assert_eq!(plan.handoff, Shift { earlier: 1, later: 0, hidden: 0 });
    assert_eq!(doc(&d.conn).expires_ms, T0 + MONTH, "the plan changes nothing");
    assert_eq!(policy::retention_apply(&mut d.conn, &days(20), at, Some(&plan)).unwrap(), RetentionOutcome::Applied(plan));
    assert_eq!(doc(&d.conn).expires_ms, T0 + 20 * D);
    let RetentionOutcome::Plan(plan) = policy::retention_apply(&mut d.conn, &days(7), at, None).unwrap() else { panic!("a plan") };
    assert_eq!(plan.handoff, Shift { earlier: 0, later: 0, hidden: 1 });
    assert!(matches!(policy::retention_apply(&mut d.conn, &days(7), at, Some(&plan)).unwrap(), RetentionOutcome::Applied(_)));
    assert_eq!(doc(&d.conn).expires_ms, at, "a result at or before now is stored as now");
    assert!(handoff::get(&d.conn, "p", "w", at).unwrap().is_none());
    // prune: nothing before the grace has passed, nothing under the hold, everything after
    let grace = policy::ms(st().retention_grace);
    let rows = |c: &Connection| (n(c, "SELECT count(*) FROM handoff"), n(c, "SELECT count(*) FROM handoff_item"), n(c, "SELECT count(*) FROM handoff_rev"));
    walk(&d.conn, at + grace - H);
    policy::prune(&mut d.conn, &loaded(), at + grace - H, false).unwrap();
    assert_eq!(rows(&d.conn), (1, 1, 1));
    walk(&d.conn, at + grace + H);
    d.conn.execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('prune_hold_until_ms', ?1)", [(at + grace + 2 * H).to_string()]).unwrap();
    assert!(matches!(policy::prune(&mut d.conn, &loaded(), at + grace + H, false).unwrap(), PruneOutcome::Held { .. }));
    assert_eq!(rows(&d.conn), (1, 1, 1), "nothing is deleted before the hold ends");
    d.conn.execute("DELETE FROM meta WHERE k='prune_hold_until_ms'", []).unwrap();
    assert!(matches!(policy::prune(&mut d.conn, &loaded(), at + grace + H, false).unwrap(), PruneOutcome::Done { .. }));
    assert_eq!(rows(&d.conn).0 + rows(&d.conn).1, 0);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff_rev WHERE worktree_id='w'"), 0, "the revision rows went with the document");
}

#[test]
fn old_revision_and_event_rows_go_after_the_retention_whatever_their_document() {
    let mut d = db();
    applied(&put(&mut d.conn, &A, Edit { event_id: Some("e1"), ..add(Section::Changed, "early") }, T0));
    walk(&d.conn, T0 + 20 * D);
    applied(&put(&mut d.conn, &A, Edit { event_id: Some("e2"), ..add(Section::Changed, "later") }, T0 + 20 * D));
    let live = T0 + 35 * D;
    walk(&d.conn, live);
    policy::prune(&mut d.conn, &loaded(), live, false).unwrap();
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff"), 1, "the document itself is live");
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff_rev"), 1);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff_event"), 1);
}

// ---- a core over a real repository: exclusion, the author-state gate, show and clear ----

struct Rig {
    core: Core,
    repo: PathBuf,
    home: PathBuf,
    project: String,
    worktree: String,
    /// Last: the core's database must be closed before the folder is removed.
    _dir: TempDir,
}

impl Rig {
    fn new() -> Rig {
        Rig::with(st())
    }

    fn with(settings: Settings) -> Rig {
        let dir = TempDir::new("hoff");
        let repo = dir.path().join("repo");
        new_repo(&repo);
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let core = Core::open(&home, "t".repeat(64), settings, common::loaded_git(real_git()), dir.path().join("userhome")).unwrap();
        core.admin_memory("list", &json!({"cwd": repo}), policy::wall_ms()).unwrap();
        let id = |k: &str| -> String { core.conn().query_row("SELECT id FROM scope WHERE kind=?1", [k], |r| r.get(0)).unwrap() };
        let (project, worktree) = (id("project"), id("worktree"));
        Rig { core, repo, home, project, worktree, _dir: dir }
    }

    fn put(&self, who: &Who, e: Edit, w: i64) -> handoff::Edited {
        handoff::edit(&mut self.core.conn(), &self.project, &self.worktree, who, &e, &ctx(), w).unwrap()
    }

    fn doc(&self) -> Document {
        handoff::load(&self.core.conn(), &self.project, &self.worktree).unwrap().expect("a document")
    }

    fn call(&self, op: &str, body: Value) -> Result<Value, String> {
        let mut b = json!({"cwd": self.repo});
        for (k, v) in body.as_object().unwrap() {
            b[k] = v.clone();
        }
        self.core.admin_memory(op, &b, policy::wall_ms())
    }

    fn marker(&self, sid: &str) -> PathBuf {
        // S1 is a Codex session and S2 a Claude one (the authors A and B)
        exclusion::marker_path(&self.home, if sid == "S2" { Host::Claude } else { Host::Codex }, sid)
    }

    /// A marker the hook wrote: an empty regular file.
    fn mark(&self, sid: &str) {
        std::fs::create_dir_all(self.home.join("state")).unwrap();
        std::fs::File::create(self.marker(sid)).unwrap();
    }

    /// A marker that cannot be told from "present": a folder at its path, the state is unknown.
    fn unknown(&self, sid: &str) {
        std::fs::create_dir_all(self.marker(sid)).unwrap();
    }

    fn count(&self, sql: &str) -> i64 {
        n(&self.core.conn(), sql)
    }

    /// The first two authors' work: S1 wrote the goal and two items, S2 one.
    fn two_authors(&self) -> i64 {
        let w = policy::wall_ms();
        applied(&self.put(&A, Edit { goal: Some("Goal by S1"), add: vec![(Section::Open, "S1 open"), (Section::Changed, "S1 changed")], ..Edit::default() }, w));
        applied(&self.put(&B, add(Section::Agreed, "S2 agreed"), w + 1))
    }

    fn last_rev(&self) -> (String, i64, i64, i64) {
        self.core
            .conn()
            .query_row("SELECT actor, removed, goal_changed, cleared FROM handoff_rev WHERE worktree_id=?1 ORDER BY revision DESC LIMIT 1", [&self.worktree], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
    }
}

#[test]
fn a_durable_switch_deletes_the_goal_and_items_the_excluded_session_wrote_and_no_others() {
    let rig = Rig::new();
    rig.two_authors();
    // a document that holds only a goal of that session, in another worktree of the project
    let w = policy::wall_ms();
    let goal_only = handoff::edit(&mut rig.core.conn(), &rig.project, "goal-only", &A, &Edit { goal: Some("Only a goal"), ..Edit::default() }, &ctx(), w + 2).unwrap();
    applied(&goal_only);
    let before = rig.doc();
    exclusion::turn_off(&rig.core, "codex", "S1").unwrap();
    let after = rig.doc();
    assert_eq!((after.goal.as_str(), texts_of(&after, Section::Open), texts_of(&after, Section::Changed), texts_of(&after, Section::Agreed)), ("", vec![], vec![], vec!["S2 agreed".to_string()]));
    assert!(after.revision > before.revision && after.base_rev == before.base_rev);
    assert_eq!(rig.last_rev(), ("user".to_string(), 1, 1, 0));
    let only = handoff::load(&rig.core.conn(), &rig.project, "goal-only").unwrap().unwrap();
    assert!(only.is_empty(), "a goal-only document loses its goal");
    assert_eq!(handoff::documents(&rig.core.conn(), &rig.project).unwrap().len(), 1);
    // the second switch of the same session finds nothing more
    let again = rig.doc().revision;
    exclusion::turn_off(&rig.core, "codex", "S1").unwrap();
    assert_eq!(rig.doc().revision, again);
}

#[test]
fn a_marker_found_at_render_is_adopted_and_its_authors_items_go_before_the_document_is_returned() {
    let rig = Rig::new();
    rig.two_authors();
    // S1 has no session row and no pending turn: only its local marker says it is excluded
    assert_eq!(rig.count("SELECT count(*) FROM session WHERE session_id='S1'"), 0);
    rig.mark("S1");
    let v = rig.call("handoff-show", json!({})).unwrap();
    let text = v["text"].as_str().unwrap();
    assert!(text.contains("S2 agreed") && !text.contains("S1 open") && !text.contains("S1 changed") && !text.contains("Goal by S1"), "{text}");
    assert!(exclusion::is_marked(&rig.core.conn(), "codex", "S1").unwrap(), "the daemon recorded the exclusion it adopted");
    assert_eq!(rig.last_rev(), ("user".to_string(), 1, 1, 0));
    // the store-level read does the same for another marker, and judges the rows already chosen again
    rig.mark("S2");
    let r = handoff::read(&rig.core.conn(), &rig.home, &rig.project, &rig.worktree, policy::wall_ms()).unwrap();
    let Read::Doc(Some(d)) = r else { panic!("a document") };
    assert!(d.is_empty(), "{d:?}");
}

#[test]
fn a_state_that_cannot_be_read_withholds_the_whole_document_without_deleting_and_it_reads_again_once_normal() {
    let rig = Rig::new();
    rig.two_authors();
    rig.unknown("S2");
    let snap = |r: &Rig| (r.doc().revision, r.count("SELECT count(*) FROM handoff_item"), r.count("SELECT count(*) FROM handoff_rev"));
    let before = snap(&rig);
    let r = handoff::read(&rig.core.conn(), &rig.home, &rig.project, &rig.worktree, policy::wall_ms()).unwrap();
    assert!(matches!(r, Read::Withheld), "the store withholds the whole document, S1's normal items too");
    assert_eq!(rig.call("handoff-show", json!({})), Err(handoff::WITHHELD.to_string()));
    assert_eq!(snap(&rig), before, "nothing was deleted or written");
    assert!(rig.marker("S2").is_dir(), "the folder is never touched");
    // a normal author's state is established: readable again, within the hook budget
    std::fs::remove_dir(rig.marker("S2")).unwrap();
    let t = Instant::now();
    let v = rig.call("handoff-show", json!({})).unwrap();
    assert!(t.elapsed() < BUDGET, "{:?}", t.elapsed());
    let text = v["text"].as_str().unwrap();
    assert!(text.contains("S1 open") && text.contains("S2 agreed") && text.contains("Goal by S1"), "{text}");
    assert_eq!(snap(&rig), before);
}

#[test]
fn handoff_clear_works_while_an_authors_state_is_unknown_and_reads_no_author_state() {
    let rig = Rig::new();
    rig.two_authors();
    rig.unknown("S1");
    assert_eq!(rig.call("handoff-show", json!({})), Err(handoff::WITHHELD.to_string()));
    let v = rig.call("handoff-clear", json!({})).unwrap();
    assert_eq!((v["cleared"].as_bool(), v["complete"].as_bool()), (Some(true), Some(true)), "{v}");
    assert!(rig.doc().is_empty());
    assert_eq!(rig.last_rev(), ("user".to_string(), 1, 1, 1), "a clear starts a new base_rev");
    assert!(rig.marker("S1").is_dir(), "no marker was looked at or touched");
    let d = rig.doc();
    assert_eq!(d.base_rev, d.revision);
    assert_eq!(rig.call("handoff-show", json!({})).unwrap()["text"], Value::Null, "an empty document is none");
    assert_eq!(rig.call("handoff-clear", json!({})).unwrap()["cleared"], json!(false), "nothing left to clear");
}

#[test]
fn show_and_clear_are_the_current_worktrees_and_a_purge_route_lists_and_binds_the_documents() {
    let rig = Rig::new();
    rig.two_authors();
    let shown = rig.call("handoff-show", json!({})).unwrap();
    let text = shown["text"].as_str().unwrap();
    assert!(text.starts_with("[Handoff document · ") && text.contains("Goal: Goal by S1") && text.contains("S2 agreed"), "{text}");
    let id = rig.call("decision-add", json!({"topic": "t", "title": "Use X", "body": "b"})).unwrap()["id"].as_i64().unwrap();
    let rev = rig.doc().revision;
    let plan = rig.call("purge-plan", json!({"topic": "t"})).unwrap();
    assert_eq!(plan["documents"][0]["worktree"], json!(rig.worktree));
    assert_eq!((plan["documents"].as_array().unwrap().len(), plan["documents"][0]["revision"].as_i64()), (1, Some(rev)));
    assert!(plan["documents"][0]["path"].is_string());
    let go = |docs: Value| rig.call("purge", json!({"topic": "t", "planned": [id], "planned_documents": docs}));
    assert_eq!(go(json!([{"worktree": rig.worktree, "revision": rev + 1}])), Err(membaton::core::CHANGED.to_string()));
    assert_eq!(go(json!([])), Err(membaton::core::CHANGED.to_string()), "a document the plan did not list changes it");
    assert_eq!(rig.doc().revision, rev, "nothing was cleared");
    let done = go(json!([{"worktree": rig.worktree, "revision": rev}])).unwrap();
    assert_eq!((done["documents"].as_i64(), done["turns"].as_i64(), done["complete"].as_bool()), (Some(1), Some(0), Some(true)), "{done}");
    assert!(rig.doc().is_empty());
}

#[test]
fn a_forget_answer_says_a_document_may_hold_a_copy_whenever_the_bound_project_has_one() {
    let rig = Rig::new();
    let decide = |topic: &str| rig.call("decision-add", json!({"topic": topic, "title": "Use X", "body": "b"})).unwrap()["id"].as_i64().unwrap();
    let may = |id: i64| rig.call("forget", json!({"id": id})).unwrap()["documents_may_hold_copies"].clone();
    // no document in the project
    assert_eq!(may(decide("none")), json!(false));
    // a document of another project only
    applied(&handoff::edit(&mut rig.core.conn(), "another-project", "another-wt", &A, &add(Section::Agreed, "elsewhere"), &ctx(), policy::wall_ms()).unwrap());
    assert_eq!(may(decide("other")), json!(false));
    // a cleared (empty) document of this project holds nothing
    rig.two_authors();
    rig.call("handoff-clear", json!({})).unwrap();
    assert_eq!(may(decide("empty")), json!(false));
    // a document that holds something: a decision-only forget (no checkpoint anywhere) says so, and so does a checkpoint's
    rig.two_authors();
    assert_eq!(may(decide("with-document")), json!(true));
    let (project, worktree) = (rig.project.clone(), rig.worktree.clone());
    let cp = Legacy { changed: &["c"], worktree: &worktree, project: &project, ..Legacy::new("S1", "G", &[]) }.seed(&rig.core.conn(), policy::wall_ms());
    assert_eq!(may(cp), json!(true));
}

#[test]
fn reads_and_writes_by_key_stay_within_the_hook_budget_for_a_full_document_of_24_authors() {
    let mut d = db();
    let home = tmp_home("hoff-budget");
    let ids: Vec<String> = (0..24).map(|i| format!("s{i}")).collect();
    let who = |i: usize| Who { actor: Actor::Agent, host: "codex", session: Some(&ids[i]) };
    applied(&put(&mut d.conn, &who(0), Edit { goal: Some("Goal"), ..Edit::default() }, T0));
    let mut k = 1;
    for (s, items) in [(Section::Changed, 5), (Section::Agreed, 6), (Section::Tried, 4), (Section::Open, 4), (Section::Next, 4)] {
        for j in 0..items {
            applied(&put(&mut d.conn, &who(k), add(s, &format!("{} {j}", s.name())), T0 + 1000 * k as i64));
            k += 1;
        }
    }
    assert_eq!(k, 24);
    let t = Instant::now();
    let r = handoff::read(&d.conn, home.path(), "p", "w", T0 + 60_000).unwrap();
    let read = t.elapsed();
    let Read::Doc(Some(full)) = r else { panic!("a document") };
    assert_eq!((full.authors().len(), full.items.len()), (24, 23));
    let t = Instant::now();
    let e = put(&mut d.conn, &who(1), add(Section::Changed, "changed 0"), T0 + 61_000);
    let write = t.elapsed();
    assert_eq!(e.outcome, Outcome::Unchanged);
    assert!(read < BUDGET && write < BUDGET, "read {read:?}, write {write:?}");
}

// ---- forget, purge, clear against documents; the consumption of closed turns ----

#[test]
fn a_forget_removes_the_seeded_goal_and_items_of_its_checkpoint_and_nothing_else() {
    // seeded by the real migration (the seed reads task objects that only a schema-12 database has)
    let mut id = 0;
    let (_dir, _home, mut c, at) = migrate(|c, n| id = ckpt(c, "codex", "S1", "w", "Goal X", &["Changed X"], &["Open X"], &["Next X"], &[], n));
    let seeded = doc(&c);
    assert_eq!(seeded.goal, "Goal X");
    assert!(seeded.goal_by.as_ref().unwrap().source == Some(id) && seeded.items.iter().all(|i| i.by.source == Some(id)), "{seeded:?}");
    applied(&put(&mut c, &B, add(Section::Agreed, "Manual note"), at + 1000));
    forget_confirmed(&mut c, "p", Target::Id(id), Trust::User, &st(), at + 2000).unwrap();
    let after = doc(&c);
    assert_eq!((after.goal.as_str(), after.items.len(), texts_of(&after, Section::Agreed)), ("", 1, vec!["Manual note".to_string()]));
    assert_eq!(after.base_rev, seeded.base_rev, "a cut keeps the content's beginning");
    let last: (String, i64, i64) = c.query_row("SELECT actor, removed, goal_changed FROM handoff_rev WHERE worktree_id='w' ORDER BY revision DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(last, ("user".to_string(), 1, 1));
}

#[test]
fn a_purge_clears_every_document_of_the_project_and_nothing_of_another_project() {
    let mut id = 0;
    let (_dir, _home, mut c, at) = migrate(|c, n| id = ckpt(c, "codex", "S1", "w", "Goal X", &["Changed X"], &["Open X"], &[], &[], n));
    applied(&put(&mut c, &B, add(Section::Agreed, "Manual note"), at + 1000));
    applied(&handoff::edit(&mut c, "p", "w2", &A, &add(Section::Open, "elsewhere"), &ctx(), at + 2000).unwrap());
    applied(&handoff::edit(&mut c, "q", "wq", &A, &add(Section::Open, "another project"), &ctx(), at + 3000).unwrap());
    let plan = policy::purge_plan(&mut c, "p", Target::Id(id), &st(), at + 4000).unwrap().unwrap();
    assert_eq!(plan.documents, [("w".to_string(), doc(&c).revision), ("w2".to_string(), handoff::load(&c, "p", "w2").unwrap().unwrap().revision)]);
    let PurgeOutcome::Done(p) = policy::purge_planned(&mut c, "p", Target::Id(id), &[id], &plan.documents, &st(), at + 5000).unwrap() else { panic!("done") };
    assert_eq!(p.documents, 2);
    assert!(doc(&c).is_empty() && handoff::load(&c, "p", "w2").unwrap().unwrap().is_empty());
    assert!(handoff::documents(&c, "p").unwrap().is_empty());
    assert_eq!(handoff::load(&c, "q", "wq").unwrap().unwrap().items.len(), 1, "another project's document stays");
    assert!(!exists(&c, id));
}

#[test]
fn a_purge_plan_is_refused_after_a_same_count_other_document_or_a_new_revision() {
    let mut d = db();
    let id = ckpt(&mut d.conn, "codex", "S1", "w", "Goal X", &[], &[], &[], &[], T0);
    applied(&put(&mut d.conn, &A, add(Section::Open, "first"), T0 + 1000));
    let plan = policy::purge_plan(&mut d.conn, "p", Target::Id(id), &st(), T0 + 2000).unwrap().unwrap();
    assert_eq!(plan.documents.len(), 1);
    let go = |c: &mut Connection, docs: &[(String, i64)], at: i64| policy::purge_planned(c, "p", Target::Id(id), &[id], docs, &st(), at).unwrap();
    // one document before and one after, another worktree's: the count is the same, the pair is not
    assert!(handoff::clear(&mut d.conn, "p", "w", MONTH, T0 + 3000).unwrap().cleared);
    applied(&handoff::edit(&mut d.conn, "p", "w2", &A, &add(Section::Open, "second"), &ctx(), T0 + 4000).unwrap());
    assert_eq!(handoff::documents(&d.conn, "p").unwrap().len(), plan.documents.len());
    assert_eq!(go(&mut d.conn, &plan.documents, T0 + 5000), PurgeOutcome::Changed);
    assert!(exists(&d.conn, id) && handoff::load(&d.conn, "p", "w2").unwrap().unwrap().items.len() == 1, "nothing was deleted");
    // the same document with a new revision
    let plan = policy::purge_plan(&mut d.conn, "p", Target::Id(id), &st(), T0 + 6000).unwrap().unwrap();
    applied(&handoff::edit(&mut d.conn, "p", "w2", &B, &add(Section::Open, "third"), &ctx(), T0 + 7000).unwrap());
    assert_eq!(go(&mut d.conn, &plan.documents, T0 + 8000), PurgeOutcome::Changed);
    assert!(exists(&d.conn, id));
    // a plan taken now goes through
    let plan = policy::purge_plan(&mut d.conn, "p", Target::Id(id), &st(), T0 + 9000).unwrap().unwrap();
    assert!(matches!(go(&mut d.conn, &plan.documents, T0 + 10_000), PurgeOutcome::Done(_)));
    assert!(handoff::documents(&d.conn, "p").unwrap().is_empty());
}

fn scope_row(c: &Connection, id: &str, project: &str) {
    c.execute("INSERT INTO scope(id, kind, project_id, display_path, last_seen_ms) VALUES (?1, 'worktree', ?2, ?3, ?4)", params![id, project, format!("/{id}"), T0]).unwrap();
}

fn session_row(c: &Connection, sid: &str, wt: &str, project: &str) {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, start_served, pending_ms, handoff) VALUES ('codex', ?1, ?2, ?3, 'x', 0, ?4, 0, 0, 1, ?4, 1)",
        params![sid, wt, project, T0],
    )
    .unwrap();
}

fn closed_turn(c: &Connection, sid: &str, turn: i64, rid: &str, wt: &str) {
    c.execute(
        "INSERT INTO turn(host, session_id, turn, rid, prompt, prompt_spans, answer, answer_spans, quiet, captured_ms, closed_ms, version, worktree_id, close_gen, close_end, stop_worktree, malformed)
         VALUES ('codex', ?1, ?2, ?3, 'p', '[[0,1]]', 'a', '[[0,1]]', 0, ?4, ?5, 1, ?6, 1, 500, ?6, 0)",
        params![sid, turn, rid, T0 - 2000, T0 - 1000, wt],
    )
    .unwrap();
}

#[test]
fn a_clear_and_a_purge_consume_the_scopes_earlier_closed_turns_and_no_others() {
    let mut d = db();
    for (wt, p) in [("w", "p"), ("w2", "p"), ("wq", "q")] {
        scope_row(&d.conn, wt, p);
    }
    for (s, wt, p) in [("S1", "w", "p"), ("S2", "w2", "p"), ("S3", "wq", "q")] {
        session_row(&d.conn, s, wt, p);
    }
    closed_turn(&d.conn, "S1", 1, "r1", "w");
    d.conn.execute("INSERT INTO turn(host, session_id, turn, captured_ms, worktree_id, anchor, anchor_path, version) VALUES ('codex', 'S1', 2, ?1, 'w', 0, 'a', 0)", [T0]).unwrap();
    closed_turn(&d.conn, "S2", 1, "r2", "w2");
    closed_turn(&d.conn, "S3", 1, "r3", "wq");
    applied(&put(&mut d.conn, &A, add(Section::Open, "x"), T0));
    let turns = |c: &Connection, s: &str| n(c, &format!("SELECT count(*) FROM turn WHERE session_id='{s}'"));
    let mark = |c: &Connection, rid: &str| -> Option<i64> { c.query_row("SELECT expires_ms FROM turn_mark WHERE rid=?1", [rid], |r| r.get(0)).ok() };
    let pending = |c: &Connection, s: &str| -> Option<i64> { c.query_row("SELECT pending_ms FROM session WHERE session_id=?1", [s], |r| r.get(0)).unwrap() };
    // clear: the worktree's closed turn goes, with a content-free mark; its open turn, the other worktree and the other project stay
    let c = handoff::clear(&mut d.conn, "p", "w", MONTH, T0 + 10).unwrap();
    assert_eq!((c.cleared, c.turns, c.complete), (true, 1, true));
    assert_eq!((turns(&d.conn, "S1"), turns(&d.conn, "S2"), turns(&d.conn, "S3")), (1, 1, 1));
    assert_eq!(n(&d.conn, "SELECT count(*) FROM turn WHERE session_id='S1' AND closed_ms IS NULL"), 1);
    assert_eq!(mark(&d.conn, "r1"), Some(T0 - 1000 + MONTH));
    assert_eq!((pending(&d.conn, "S1"), pending(&d.conn, "S2").is_some(), pending(&d.conn, "S3").is_some()), (None, true, true), "only a session left with no closed turn ends its pending state");
    // a clear of a worktree with nothing to clear still consumes its turns
    closed_turn(&d.conn, "S1", 3, "r1b", "w");
    let again = handoff::clear(&mut d.conn, "p", "w", MONTH, T0 + 20).unwrap();
    assert_eq!((again.cleared, again.turns), (false, 1));
    // purge: every closed turn of the project, none of another project's
    let id = ckpt(&mut d.conn, "codex", "S1", "w", "G", &[], &[], &[], &[], T0 + 30);
    let plan = policy::purge_plan(&mut d.conn, "p", Target::Id(id), &st(), T0 + 40).unwrap().unwrap();
    let PurgeOutcome::Done(p) = policy::purge_planned(&mut d.conn, "p", Target::Id(id), &[id], &plan.documents, &st(), T0 + 50).unwrap() else { panic!("done") };
    assert_eq!(p.turns, 1);
    assert_eq!((turns(&d.conn, "S2"), turns(&d.conn, "S3")), (0, 1));
    assert!(mark(&d.conn, "r2").is_some() && mark(&d.conn, "r3").is_none());
    assert_eq!((pending(&d.conn, "S2"), pending(&d.conn, "S3").is_some()), (None, true));
}

// ---- fix round 1 ----

fn days(x: u64) -> Settings {
    Settings { retention_checkpoint: Duration::from_secs(x * 86_400), ..st() }
}

#[test]
fn a_deleting_edit_on_an_expired_document_restarts_it_and_uses_the_current_retention() {
    // the cut itself, with the retention given
    let mut d = db();
    applied(&put(&mut d.conn, &A, Edit { goal: Some("S1 goal"), ..add(Section::Open, "S1 open") }, T0));
    applied(&put(&mut d.conn, &B, add(Section::Agreed, "S2 agreed"), T0 + 1000));
    let old = doc(&d.conn);
    let late = T0 + 31 * D;
    walk(&d.conn, late);
    assert!(handoff::get(&d.conn, "p", "w", late).unwrap().is_none(), "the document expired, its S2 item hidden");
    let changed = handoff::cut(&d.conn, &handoff::Within::Everywhere, &handoff::Cut::Author("codex", "S1"), &Who::USER, 7 * D, late).unwrap();
    assert_eq!(changed, ["w"]);
    let now = doc(&d.conn);
    assert!(now.is_empty(), "the rest of an expired document is not exposed again: {now:?}");
    assert_eq!((now.base_rev, now.expires_ms - now.updated_ms), (now.revision, 7 * D), "a new base_rev and the current retention, not the old length");
    assert!(now.base_rev > old.base_rev && handoff::get(&d.conn, "p", "w", late).unwrap().is_some_and(|d| d.is_empty()));
    let rev: (String, i64, i64, i64) = d.conn.query_row("SELECT actor, removed, goal_changed, cleared FROM handoff_rev WHERE worktree_id='w' ORDER BY revision DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
    assert_eq!(rev, ("user".to_string(), 1, 1, 1));
    // a live document keeps its base_rev and takes the current retention too
    let mut d = db();
    applied(&put(&mut d.conn, &A, Edit { goal: Some("S1 goal"), ..add(Section::Open, "S1 open") }, T0));
    applied(&put(&mut d.conn, &B, add(Section::Agreed, "S2 agreed"), T0 + 1000));
    let live = doc(&d.conn);
    handoff::cut(&d.conn, &handoff::Within::Everywhere, &handoff::Cut::Author("codex", "S1"), &Who::USER, 7 * D, T0 + 2000).unwrap();
    let now = doc(&d.conn);
    assert_eq!((texts_of(&now, Section::Agreed), now.base_rev, now.expires_ms - now.updated_ms), (vec!["S2 agreed".to_string()], live.base_rev, 7 * D));
}

#[test]
fn a_forget_on_an_expired_document_wipes_it_with_the_settings_retention() {
    let mut id = 0;
    let (_dir, _home, mut c, at) = migrate(|c, n| id = ckpt(c, "codex", "S1", "w", "Goal X", &["Changed X"], &["Open X"], &[], &[], n));
    applied(&put(&mut c, &B, add(Section::Agreed, "Manual note"), at + 1000));
    let late = at + 31 * D;
    walk(&c, late);
    forget_confirmed(&mut c, "p", Target::Id(id), Trust::User, &days(7), late).unwrap();
    let now = doc(&c);
    assert!(now.is_empty(), "the note of another author is not revived: {now:?}");
    assert_eq!((now.base_rev, now.expires_ms - now.updated_ms), (now.revision, 7 * D));
}

#[test]
fn an_exclusion_on_an_expired_document_wipes_it_and_uses_the_retention_the_daemon_loaded() {
    let rig = Rig::with(days(7));
    rig.two_authors();
    let before = rig.doc();
    rig.core.conn().execute("UPDATE handoff SET expires_ms = ?1 WHERE worktree_id = ?2", params![before.updated_ms - 1, rig.worktree]).unwrap();
    exclusion::turn_off(&rig.core, "codex", "S1").unwrap();
    let now = rig.doc();
    assert!(now.is_empty(), "the S2 item of the expired document is not exposed again: {now:?}");
    assert_eq!((now.base_rev, now.expires_ms - now.updated_ms), (now.revision, 7 * D), "{now:?}");
    // the same for a marker adopted at render
    let rig = Rig::with(days(7));
    rig.two_authors();
    let updated = rig.doc().updated_ms;
    rig.core.conn().execute("UPDATE handoff SET expires_ms = ?1 WHERE worktree_id = ?2", params![updated - 1, rig.worktree]).unwrap();
    rig.mark("S1");
    assert_eq!(exclusion::state(&rig.core.conn(), &rig.home, "codex", "S1").unwrap(), exclusion::State::Off);
    assert!(rig.doc().is_empty(), "adopting the marker restarts the expired document too");
}

#[test]
fn an_exclusion_finds_documents_through_the_author_indexes_among_many_unrelated_ones() {
    let rig = Rig::new();
    rig.two_authors();
    {
        let c = rig.core.conn();
        c.execute_batch("BEGIN").unwrap();
        for i in 0..3000 {
            c.execute("INSERT INTO handoff(worktree_id, project_id, goal, goal_host, goal_session, goal_ms, revision, base_rev, updated_ms, expires_ms, host) VALUES (?1, ?2, 'g', 'codex', ?3, 1, 1, 1, 1, 9999999999999, 'codex')", params![format!("u{i}"), format!("proj{}", i % 50), format!("other{i}")]).unwrap();
            c.execute("INSERT INTO handoff_item(id, worktree_id, section, text, host, session_id, written_ms) VALUES (?1, ?2, 'open', 'x', 'codex', ?3, 1)", params![10_000_000 + i, format!("u{i}"), format!("other{i}")]).unwrap();
        }
        c.execute_batch("COMMIT").unwrap();
        // the plan of the query that finds the author's documents: both indexes, no scan of the documents
        let plan: Vec<String> = c
            .prepare(&format!("EXPLAIN QUERY PLAN {}", handoff::AUTHOR_DOCS))
            .unwrap()
            .query_map(["codex", "S1"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let plan = plan.join(" | ");
        assert!(plan.contains("handoff_goal_author") && plan.contains("handoff_item_author") && !plan.contains("SCAN handoff") && !plan.contains("SCAN h"), "{plan}");
        assert_eq!(c.prepare(handoff::AUTHOR_DOCS).unwrap().query_map(["codex", "S1"], |r| r.get::<_, String>(0)).unwrap().count(), 1, "only the author's document is a candidate");
    }
    // the adoption of a marker at render is within the budget and touches only the author's document
    rig.mark("S1");
    let t = Instant::now();
    rig.call("handoff-show", json!({})).unwrap();
    assert!(t.elapsed() < BUDGET, "{:?}", t.elapsed());
    assert_eq!(rig.count("SELECT count(*) FROM handoff WHERE worktree_id LIKE 'u%' AND revision = 1"), 3000, "no unrelated document was written");
    assert!(texts_of(&rig.doc(), Section::Agreed) == ["S2 agreed"]);
}

/// Checkpoints of one worktree, finished, newest last: ids oldest first.
/// The seed on a schema-13 database made to look like schema 12 for it: the task objects, with each unfinished checkpoint heading its own open task.
fn seed_with_tasks(c: &Connection, now: i64) -> handoff::Seeded {
    add_task_objects(c);
    hold_unfinished(c);
    handoff::seed(c, now, MONTH).unwrap()
}

fn history(c: &mut Connection, n: usize, at: i64) -> Vec<i64> {
    (0..n).map(|i| ckpt(c, "codex", "S1", "w", &format!("Goal {i}"), &[&format!("changed {i}")], &[], &[], &[], at + i as i64)).collect()
}

#[test]
fn the_seed_walks_the_work_order_in_pages_and_reads_bodies_only_for_what_it_takes() {
    let mut d = db();
    // two open task heads written first (the oldest), then a large ordinary history above them
    let h1 = ckpt(&mut d.conn, "codex", "S5", "w", "Head one", &[], &["Head one open"], &[], &[], T0);
    let h2 = ckpt(&mut d.conn, "claude", "S6", "w", "Head two", &[], &["Head two open"], &["Head two next"], &[], T0 + 1);
    let ids = history(&mut d.conn, 400, T0 + 100);
    // the newest 70 cannot seed (kept apart): the walk crosses a page and goes on
    for id in &ids[ids.len() - 70..] {
        d.conn.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("seg_{id}")]).unwrap();
    }
    let s = seed_with_tasks(&d.conn, T0 + 1000);
    let doc = doc(&d.conn);
    assert_eq!(doc.goal, format!("Goal {}", 400 - 71), "the newest eligible one, after the 70 skipped");
    assert_eq!(texts_of(&doc, Section::Open), ["Head two open", "Head one open"], "newest head first");
    assert_eq!(texts_of(&doc, Section::Next), ["Head two next"]);
    assert_eq!((s.worktrees, s.documents, s.from_heads), (1, 1, 3), "three items from the two heads");
    assert_eq!(s.bodies, 3, "the chosen checkpoint and the two heads, no other body of the 402 live ones");
    assert_eq!(s.scanned, 71 + 2, "70 skipped, the chosen one and the two heads judged on metadata: the other ordinary rows are never read");
    let _ = (h1, h2);
}

#[test]
fn the_seed_stops_reading_heads_once_open_and_next_are_full() {
    let mut d = db();
    for i in 0..10 {
        ckpt(&mut d.conn, "codex", &format!("H{i}"), "w", &format!("Head {i}"), &[], &[&format!("open {i}")], &[&format!("next {i}")], &[], T0 + i);
    }
    ckpt(&mut d.conn, "codex", "S1", "w", "Newest", &["done"], &[], &[], &[], T0 + 100);
    let s = seed_with_tasks(&d.conn, T0 + 1000);
    assert_eq!(texts_of(&doc(&d.conn), Section::Open).len(), 4);
    assert_eq!(s.bodies, 1 + 4, "four heads fill open and next; the other six are not read");
}

/// A schema 12 database whose clock state is set after the checkpoints were written: the newer checkpoint expires at \`soon\`, the older one at \`later\`
/// (both relative to the wall clock \`n\` of the write), the clock keys as given.
fn clocked(hw: i64, since: Option<i64>, last: Option<i64>, soon: i64, later: i64) -> (TempDir, PathBuf, Connection, i64, String) {
    let mut keys = String::new();
    let (dir, home, c, n) = migrate(|c, n| {
        ckpt(c, "codex", "S1", "w", "Older live", &["older"], &[], &[], &[], n);
        let newer = ckpt(c, "codex", "S1", "w", "Newer expiring", &["newer"], &[], &[], &[], n + 1000);
        c.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![newer, n + soon]).unwrap();
        c.execute("UPDATE memory SET expires_ms = ?1 WHERE title = 'Older live'", [n + later]).unwrap();
        c.execute("UPDATE meta SET v = ?1 WHERE k = 'high_water_ms'", [(n + hw).to_string()]).unwrap();
        for (k, v) in [("jump_since_ms", since), ("jump_last_w_ms", last)] {
            if let Some(v) = v {
                c.execute("INSERT OR REPLACE INTO meta(k, v) VALUES (?1, ?2)", params![k, (n + v).to_string()]).unwrap();
            }
        }
        keys = format!("{hw} {since:?} {last:?}");
    });
    (dir, home, c, n, keys)
}

fn clock_keys(c: &Connection) -> Vec<Option<String>> {
    ["high_water_ms", "jump_since_ms", "jump_last_w_ms", "prune_hold_until_ms"].iter().map(|k| db::meta_get(c, k).unwrap()).collect()
}

#[test]
fn the_seed_judges_and_stamps_with_the_clock_rule_through_a_backward_or_pending_jump_and_records_no_clock_state() {
    // a backward jump: high water 10 days ahead of the wall clock, the newer checkpoint expired at it, the older one live at it
    let (_d, _h, c, n, _) = clocked(10 * D, None, None, 5 * D, 15 * D);
    let doc = at(&c, "w").expect("a document");
    assert_eq!(doc.goal, "Older live", "the row expired at the rule's :now is not seeded, whatever the wall clock says");
    assert_eq!((doc.updated_ms, doc.expires_ms), (n + 10 * D, n + 10 * D + MONTH), "stamped at high_water_ms");
    assert_eq!(clock_keys(&c), [Some((n + 10 * D).to_string()), None, None, None], "the migration changed no clock key");
    // the same while a pending jump is not yet an hour old: the rule still answers high_water_ms
    let (_d, _h, c, n, _) = clocked(10 * D, Some(-60_000), Some(-30_000), 5 * D, 15 * D);
    assert_eq!(at(&c, "w").unwrap().goal, "Older live");
    assert_eq!(at(&c, "w").unwrap().updated_ms, n + 10 * D);
    assert_eq!(clock_keys(&c)[1..3], [Some((n - 60_000).to_string()), Some((n - 30_000).to_string())], "the pending jump is left as it was");
    // a pending jump that the rule accepts by now (an hour of use) answers the wall clock: the newer checkpoint is live again
    let (_d, _h, c, n, _) = clocked(10 * D, Some(-2 * H), Some(-60_000), 5 * D, 15 * D);
    let doc = at(&c, "w").unwrap();
    assert_eq!(doc.goal, "Newer expiring");
    assert!(doc.updated_ms >= n && doc.updated_ms < n + H, "stamped at the wall clock the rule accepted, {}", doc.updated_ms - n);
    assert_eq!(clock_keys(&c)[0], Some((n + 10 * D).to_string()), "high water is left to the clock rule's own next call");
    // a forward jump not yet accepted: the wall clock
    let (_d, _h, c, _, _) = clocked(-10 * D, None, None, 5 * D, 15 * D);
    assert_eq!(at(&c, "w").unwrap().goal, "Newer expiring");
}

#[test]
fn an_empty_edit_with_an_event_key_is_recorded_replayed_and_conflicts() {
    let mut d = db();
    let keyed = |id: &'static str| Edit { event_id: Some(id), ..Edit::default() };
    let events = |c: &Connection| n(c, "SELECT count(*) FROM handoff_event");
    // first: recorded, nothing written, no document made
    assert_eq!(put(&mut d.conn, &A, keyed("z1"), T0).outcome, Outcome::Unchanged);
    assert_eq!((events(&d.conn), n(&d.conn, "SELECT count(*) FROM handoff_event WHERE revision IS NULL"), n(&d.conn, "SELECT count(*) FROM handoff")), (1, 1, 0));
    // the same payload again: a replay
    assert_eq!(put(&mut d.conn, &A, keyed("z1"), T0 + 1000).outcome, Outcome::Replayed);
    // blank goal and blank text normalise to the same empty payload
    let blank = Edit { event_id: Some("z1"), goal: Some("  "), add: vec![(Section::Open, " ")], ..Edit::default() };
    assert_eq!(put(&mut d.conn, &B, blank, T0 + 2000).outcome, Outcome::Replayed);
    // another payload under the key: a conflict, nothing written
    assert_eq!(put(&mut d.conn, &A, Edit { event_id: Some("z1"), ..add(Section::Open, "late") }, T0 + 3000).outcome, Outcome::Conflict);
    assert_eq!(n(&d.conn, "SELECT count(*) FROM handoff"), 0);
    // a key first used with content: an empty request under it is a conflict, not a read
    applied(&put(&mut d.conn, &A, Edit { event_id: Some("z2"), ..add(Section::Open, "x") }, T0 + 4000));
    let rev = doc(&d.conn).revision;
    assert_eq!(put(&mut d.conn, &A, keyed("z2"), T0 + 5000).outcome, Outcome::Conflict);
    assert_eq!(doc(&d.conn).revision, rev);
    // without a key an empty request is the plain read it was: nothing recorded
    let before = events(&d.conn);
    let e = put(&mut d.conn, &A, Edit::default(), T0 + 6000);
    assert_eq!((e.outcome, events(&d.conn)), (Outcome::Unchanged, before));
    // an empty keyed request does not restart an expired document
    walk(&d.conn, T0 + 31 * D);
    assert_eq!(put(&mut d.conn, &A, keyed("z3"), T0 + 31 * D).outcome, Outcome::Unchanged);
    assert_eq!((doc(&d.conn).revision, doc(&d.conn).items.len()), (rev, 1), "the expired document is untouched by a request with nothing in it");
}

// ---- the migration to schema 13 and its seed ----

/// A database at schema 12 built by build (which writes legacy checkpoint rows on a fresh database, written at n, the wall clock), given the task
/// objects schema 12 had (an unfinished checkpoint heads its own open task, as the retired writer made it), changed by tweak (a task closed, a deadline
/// moved), then migrated by opening it: (folder, home, the migrated connection, n).
fn migrate_with(build: impl FnOnce(&mut Connection, i64), tweak: impl FnOnce(&Connection, i64)) -> (TempDir, PathBuf, Connection, i64) {
    let dir = TempDir::new("hmig");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let path = home.join("membaton.db");
    let at = policy::wall_ms();
    {
        let mut c = db::open(&path).unwrap();
        policy::clock(&c, at).unwrap();
        build(&mut c, at);
        add_task_objects(&c);
        hold_unfinished(&c);
        tweak(&c, at);
        to_schema_12(&c);
    }
    let c = db::open(&path).unwrap();
    (dir, home, c, at)
}

fn migrate(build: impl FnOnce(&mut Connection, i64)) -> (TempDir, PathBuf, Connection, i64) {
    migrate_with(build, |_, _| {})
}

fn at(c: &Connection, wt: &str) -> Option<Document> {
    handoff::load(c, "p", wt).unwrap()
}

fn hook_log(home: &Path) -> String {
    std::fs::read_to_string(home.join("logs").join("hook.log")).unwrap_or_default()
}

/// The checkpoint rows as the migration must leave them (identity, state and order; the expiry is judged apart) and the marker rows.
fn snapshot(c: &Connection) -> String {
    let q = |sql: &str| -> String { c.prepare(sql).unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join(";") };
    format!(
        "{} | {}",
        q("SELECT id||':'||kind||':'||state||':'||seq FROM memory ORDER BY id"),
        q("SELECT k||'='||v FROM meta WHERE k NOT IN ('schema_version', 'next_seq', 'high_water_ms') AND k NOT LIKE 'handoff%' ORDER BY k")
    )
}

#[test]
fn finished_work_seeds_a_finished_document_from_its_checkpoint() {
    let mut id = 0;
    let (_d, home, c, at_ms) = migrate(|c, n| id = ckpt(c, "codex", "S1", "w", "Ship the parser", &["Rewrote the parser"], &[], &[], &[], n));
    let doc = at(&c, "w").expect("a document");
    assert_eq!(doc.goal, "Ship the parser");
    assert_eq!((texts_of(&doc, Section::Changed), texts_of(&doc, Section::Tried), texts_of(&doc, Section::Agreed)), (vec!["Rewrote the parser".to_string()], vec!["cargo test is green".to_string()], vec!["Because the old one was slow".to_string()]));
    assert!(doc.finished() && !doc.is_empty());
    let by = doc.goal_by.as_ref().unwrap();
    assert_eq!((by.host.as_str(), by.session.as_deref(), by.source), ("codex", Some("S1"), Some(id)));
    assert!(doc.items.iter().all(|i| i.by.host == "codex" && i.by.session.as_deref() == Some("S1") && i.by.source == Some(id)));
    assert_eq!((doc.host.as_str(), doc.base_rev == doc.revision), ("migration", true));
    assert!(doc.updated_ms >= at_ms && doc.expires_ms == doc.updated_ms + MONTH, "the document lives retention.checkpoint from the migration");
    let rev: (String, Option<String>, i64) = c.query_row("SELECT actor, host, count(*) FROM handoff_rev", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(rev, ("migration".to_string(), None, 1));
    assert!(hook_log(&home).contains("schema 13 seed: 1 documents from 1 worktrees"), "{}", hook_log(&home));
}

#[test]
fn unfinished_work_seeds_its_open_and_next_items() {
    let (_d, _h, c, _) = migrate(|c, n| {
        ckpt(c, "codex", "S1", "w", "Fix the flake", &[], &["Find the race"], &["Run the suite twice"], &[], n);
    });
    let doc = at(&c, "w").unwrap();
    assert!(!doc.finished());
    assert_eq!((texts_of(&doc, Section::Open), texts_of(&doc, Section::Next)), (vec!["Find the race".to_string()], vec!["Run the suite twice".to_string()]));
}

#[test]
fn several_open_tasks_add_only_their_open_and_next_items_to_the_first_checkpoints_document() {
    let (_d, _h, c, _) = migrate_with(|c, n| {
        ckpt(c, "codex", "S1", "w", "Task one", &["one changed"], &["Task one open"], &["Task one next"], &[], n);
        ckpt(c, "codex", "S4", "w", "Task closed", &[], &["Closed task open"], &[], &[], n + 500);
        ckpt(c, "claude", "S2", "w", "Task two", &["two changed"], &["Task two open"], &["Task two next"], &[], n + 1000);
        ckpt(c, "codex", "S3", "w", "Newest finished", &["done"], &[], &[], &[], n + 2000);
    }, |c, n| {
        assert_eq!(crate::handoff::n(c, "SELECT count(*) FROM task"), 3, "each unfinished checkpoint heads its own task");
        c.execute("UPDATE task SET closed_ms = ?1 WHERE head_id = (SELECT id FROM memory WHERE title = 'Task closed')", [n + 600]).unwrap();
    });
    let doc = at(&c, "w").unwrap();
    assert_eq!(doc.goal, "Newest finished");
    assert_eq!(texts_of(&doc, Section::Changed), ["done"], "the other tasks' changed items are not taken");
    assert_eq!(texts_of(&doc, Section::Open), ["Task two open", "Task one open"], "newest work first; a closed task's items are not taken");
    assert_eq!(texts_of(&doc, Section::Next), ["Task two next", "Task one next"]);
    assert!(!doc.finished());
}

#[test]
fn no_checkpoint_seeds_nothing_and_logs_nothing() {
    let (_d, home, c, _) = migrate(|c, n| {
        let g = gs("main", Some('a'));
        policy::write_decision(c, &origin(Trust::Agent, "s1", &g), &dec("auth", "Use tokens"), &st(), n).unwrap();
    });
    assert_eq!(n(&c, "SELECT count(*) FROM handoff") + n(&c, "SELECT count(*) FROM handoff_item") + n(&c, "SELECT count(*) FROM handoff_rev"), 0);
    assert!(!hook_log(&home).contains("schema 13 seed"), "{}", hook_log(&home));
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("13"));
}

#[test]
fn an_old_touched_head_whose_ordinary_deadline_passed_still_seeds_while_its_task_is_open() {
    let mut id = 0;
    let (_d, _h, c, at_ms) = migrate_with(
        |c, n| id = ckpt(c, "codex", "S1", "w", "Held work", &[], &["Still open"], &[], &[], n),
        |c, n| {
            c.execute("UPDATE task SET head_expires_ms = ?1", [n - 5]).unwrap();
        },
    );
    let doc = at(&c, "w").expect("the held head is live");
    assert_eq!((doc.goal.as_str(), texts_of(&doc, Section::Open)), ("Held work", vec!["Still open".to_string()]));
    // P2 releases the sentinel in the transaction that drops task: max(the head's own deadline, :now + retention.checkpoint), so the row is judged by the ordinary rules from here
    let expires = n(&c, &format!("SELECT expires_ms FROM memory WHERE id={id}"));
    assert!(expires != policy::HELD_EXPIRES && expires >= at_ms + MONTH, "released to now + retention, not to the passed deadline: {expires}");
}

#[test]
fn a_newer_expired_row_above_a_live_head_never_hides_the_head() {
    let (_d, _h, c, _) = migrate(|c, n| {
        ckpt(c, "codex", "S1", "w", "Live older", &["live"], &[], &[], &[], n);
        let newer = ckpt(c, "codex", "S1", "w", "Expired newer", &["gone"], &[], &[], &[], n + 1000);
        c.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", params![newer, n - 1]).unwrap();
    });
    let doc = at(&c, "w").unwrap();
    assert_eq!((doc.goal.as_str(), texts_of(&doc, Section::Changed)), ("Live older", vec!["live".to_string()]));
}

#[test]
fn kept_apart_excluded_and_forgotten_ancestor_checkpoints_are_not_seeded() {
    let (_d, _h, c, _) = migrate(|c, n| {
        // the newest is kept apart: the older eligible one seeds
        ckpt(c, "codex", "S1", "w_seg", "Older eligible", &["older"], &[], &[], &[], n);
        let seg = ckpt(c, "codex", "S1", "w_seg", "Kept apart", &["apart"], &[], &[], &[], n + 1000);
        c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("seg_{seg}")]).unwrap();
        // written by an excluded session
        ckpt(c, "codex", "SX", "w_exc", "Excluded", &["x"], &[], &[], &[], n);
        c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("exclude_session_{}", exclusion::digest(Host::Codex, "SX"))]).unwrap();
        // a forgotten ancestor, the checkpoint itself still active
        let g = gs("main", Some('a'));
        let dec_id = written(policy::write_decision(c, &origin(Trust::Agent, "s1", &g), &dec("auth", "Use tokens"), &st(), n).unwrap()).0;
        ckpt(c, "codex", "S1", "w_forgot", "Descends from a forgotten row", &["f"], &[], &[], &[dec_id], n + 10);
        c.execute("UPDATE memory SET state = 'forgotten', forget_root_id = id WHERE id = ?1", [dec_id]).unwrap();
        ckpt(c, "codex", "S1", "w_ok", "Fine", &["ok"], &[], &[], &[], n);
    });
    assert_eq!(at(&c, "w_seg").unwrap().goal, "Older eligible");
    for none in ["w_exc", "w_forgot"] {
        assert!(at(&c, none).is_none(), "{none} is not seeded");
    }
    assert_eq!(at(&c, "w_ok").unwrap().goal, "Fine");
    assert_eq!(n(&c, "SELECT count(*) FROM handoff"), 2);
}

#[test]
fn the_seed_turns_lf_into_a_space_cuts_over_long_items_drops_the_overflow_and_skips_duplicates() {
    let mut d = db();
    let id = ckpt(&mut d.conn, "codex", "S1", "w", "Counts", &[], &[], &[], &[], T0);
    let body = json!({
        "changed": ["c1", "c2", "c3", "c4", "c5", "c6"],
        "why": "w",
        "verified": ["same", "same"],
        "open": ["o".repeat(300)],
        "next": ["line1\nline2"]
    });
    d.conn.execute("UPDATE memory SET body = ?2 WHERE id = ?1", params![id, body.to_string()]).unwrap();
    let s = seed_with_tasks(&d.conn, T0);
    assert_eq!(s, handoff::Seeded { worktrees: 1, documents: 1, from_heads: 0, dropped: 1, cut: 1, duplicates: 1, ..s }, "{}", s.line());
    assert_eq!((s.bodies, s.scanned), (1, 1));
    let doc = doc(&d.conn);
    assert_eq!(texts_of(&doc, Section::Changed), ["c1", "c2", "c3", "c4", "c5"], "the sixth does not fit its section's count");
    let open = texts_of(&doc, Section::Open).remove(0);
    assert_eq!((open.chars().count(), open.ends_with('…')), (240, true));
    assert_eq!(texts_of(&doc, Section::Next), ["line1 line2"]);
    assert_eq!(texts_of(&doc, Section::Tried), ["same"]);
}

#[test]
fn the_migration_takes_one_backup_releases_held_heads_changes_no_other_checkpoint_row_and_a_reopen_does_nothing_more() {
    let (mut before, mut deadline) = (String::new(), 0);
    let (_d, home, c, at_ms) = migrate_with(
        |c, n| {
            ckpt(c, "codex", "S1", "w", "A", &["a"], &["open a"], &[], &[], n);
            ckpt(c, "claude", "S2", "w2", "B", &["b"], &[], &[], &[], n + 10);
        },
        |c, _| {
            assert_eq!(n(c, "SELECT count(*) FROM task"), 1, "the unfinished checkpoint heads an open task");
            before = snapshot(c);
            deadline = n(c, "SELECT head_expires_ms FROM task");
        },
    );
    assert!(!before.is_empty());
    assert_eq!(snapshot(&c), before, "no checkpoint changed identity or state, no marker row changed");
    // spec 6 Removed: the task objects are dropped and the protected sentinel is released in that transaction, to max(the head's own deadline, :now + retention)
    assert_eq!(n(&c, "SELECT count(*) FROM sqlite_master WHERE name IN ('task', 'memory_range', 'memory_task')"), 0);
    assert_eq!(n(&c, &format!("SELECT count(*) FROM memory WHERE expires_ms = {}", policy::HELD_EXPIRES)), 0, "no row keeps the sentinel");
    let released = n(&c, "SELECT expires_ms FROM memory WHERE title = 'A'");
    assert!(released >= deadline && released >= at_ms + MONTH, "released to max(deadline {deadline}, now + retention): {released}");
    assert_eq!(n(&c, "SELECT expires_ms FROM memory WHERE title = 'B'"), at_ms + 10 + MONTH, "a finished checkpoint keeps its own expiry");
    let list = |home: &Path| -> Vec<String> { std::fs::read_dir(home).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".v12-") && n.ends_with(".bak")).collect() };
    assert_eq!(list(&home).len(), 1, "one backup of the schema 12 database");
    let old = Connection::open(home.join(&list(&home)[0])).unwrap();
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("12"));
    drop(old);
    let revs = n(&c, "SELECT count(*) FROM handoff_rev");
    drop(c);
    let c = db::open(&home.join("membaton.db")).unwrap();
    assert_eq!((list(&home).len(), n(&c, "SELECT count(*) FROM handoff_rev"), n(&c, "SELECT count(*) FROM handoff")), (1, revs, 2), "a reopen seeds and backs up nothing again");
    // the old checkpoint reads still answer as before
    assert!(policy::get(&c, "p", 1, policy::wall_ms()).unwrap().is_some());
}

#[test]
fn a_seeded_item_of_a_session_excluded_afterwards_is_deleted_at_the_switch() {
    let dir = TempDir::new("hmig-excl");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let path = home.join("membaton.db");
    {
        let mut c = db::open(&path).unwrap();
        let at = policy::wall_ms();
        policy::clock(&c, at).unwrap();
        ckpt(&mut c, "codex", "S1", "w", "Goal of S1", &["S1 changed"], &["S1 open"], &[], &[], at);
        add_task_objects(&c);
        hold_unfinished(&c);
        to_schema_12(&c);
    }
    let core = Core::open(&home, "t".repeat(64), st(), common::loaded_git(real_git()), dir.path().join("userhome")).unwrap();
    assert!(doc(&core.conn()).items.len() >= 3, "seeded on open");
    exclusion::turn_off(&core, "codex", "S1").unwrap();
    let after = doc(&core.conn());
    assert!(after.is_empty(), "{after:?}");
    assert_eq!(n(&core.conn(), "SELECT count(*) FROM handoff_rev WHERE actor='user'"), 1);
    drop(core);
}

#[test]
fn the_schema_13_objects_are_the_same_on_a_fresh_and_a_migrated_database() {
    let dir = TempDir::new("hshape");
    let fresh = db::open(&dir.path().join("fresh.db")).unwrap();
    let (_d, _h, migrated, _) = migrate(|_, _| {});
    let cols = |c: &Connection, t: &str| -> Vec<(String, String, i64, Option<String>)> {
        c.prepare(&format!("PRAGMA table_info({t})")).unwrap().query_map([], |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(Result::unwrap).collect()
    };
    let idx = |c: &Connection| -> Vec<String> {
        c.prepare("SELECT name FROM sqlite_master WHERE type='index' AND name LIKE 'handoff%' ORDER BY name").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    for t in ["handoff", "handoff_item", "handoff_rev", "handoff_event", "session", "delivery"] {
        assert_eq!(cols(&fresh, t), cols(&migrated, t), "{t}");
    }
    assert_eq!(idx(&fresh), idx(&migrated));
    assert_eq!(
        idx(&fresh).into_iter().filter(|i| !i.starts_with("sqlite_")).collect::<Vec<_>>(),
        ["handoff_event_at", "handoff_goal_author", "handoff_item_author", "handoff_item_source", "handoff_item_worktree", "handoff_project", "handoff_rev_at"]
    );
    let doc_cols: Vec<_> = cols(&fresh, "session").into_iter().rev().take(3).map(|c| (c.0, c.1, c.2, c.3)).collect();
    assert_eq!(doc_cols, [("doc_owed".to_string(), "INTEGER".to_string(), 1, Some("0".to_string())), ("doc_served".to_string(), "INTEGER".to_string(), 1, Some("0".to_string())), ("doc_seen".to_string(), "INTEGER".to_string(), 1, Some("0".to_string()))]);
    assert_eq!(cols(&fresh, "delivery").last().map(|c| (c.0.clone(), c.1.clone(), c.2)), Some(("doc_rev".to_string(), "INTEGER".to_string(), 0)));
}

// ---- the commands ----

struct Lines {
    said: Vec<String>,
    answers: Vec<String>,
    console: bool,
}

impl Default for Lines {
    fn default() -> Lines {
        Lines { said: Vec::new(), answers: Vec::new(), console: true }
    }
}

impl Ui for Lines {
    fn say(&mut self, line: &str) {
        self.said.push(line.to_string());
    }
    fn console(&self) -> bool {
        self.console
    }
    fn read(&mut self, _: &str) -> Option<String> {
        self.answers.pop()
    }
}

#[test]
fn a_purge_plan_prints_the_documents_sends_their_revisions_and_reports_what_it_cleared() {
    for console in [true, false] {
        let mut sent: Vec<Value> = Vec::new();
        let mut daemon = |op: &str, b: Value| -> Result<Value, String> {
            Ok(match op {
                "purge-plan" => json!({"rows": [{"id": 7, "kind": "decision", "state": "active", "title": "secret title"}], "tombstone_until": null,
                    "documents": [{"worktree": "wt1", "path": "D:/repo", "revision": 42}]}),
                "purge" => {
                    sent.push(b["planned_documents"].clone());
                    json!({"deleted": [7], "documents": 1, "turns": 3, "complete": true})
                }
                _ => panic!("{op}"),
            })
        };
        let mut ui = Lines { answers: vec!["y".to_string()], console, ..Lines::default() };
        assert_eq!(memcli::purge(&mut daemon, &mut ui, memcli::target("D:/p", Some(7), None), &[]), Ok(console), "console {console}");
        let text = ui.said.join("\n");
        assert!(text.contains("Handoff documents to clear") && text.contains("r42") && text.contains("Closed turns of this project"), "{text}");
        assert_eq!(text.contains("D:/repo"), console, "the path is a console's, {text}");
        if console {
            assert_eq!(sent, [json!([{"worktree": "wt1", "revision": 42}])]);
            assert!(text.contains("cleared 1 handoff documents; consumed 3 closed turns without a summary"), "{text}");
        } else {
            assert!(sent.is_empty(), "no console, nothing deleted");
        }
    }
}

#[test]
fn the_commands_show_the_document_or_why_there_is_none_and_clear_only_with_yes() {
    let mut called: Vec<String> = Vec::new();
    let mut answer = json!({"text": "THE DOCUMENT"});
    let mut daemon = |op: &str, b: Value| -> Result<Value, String> {
        called.push(op.to_string());
        assert_eq!(b["cwd"], "D:/p");
        match op {
            "handoff-show" => Ok(answer.clone()),
            "handoff-clear" => Ok(json!({"cleared": true, "turns": 2, "complete": true})),
            _ => panic!("{op}"),
        }
    };
    let mut ui = Lines::default();
    assert_eq!(memcli::handoff_show(&mut daemon, &mut ui, "D:/p"), Ok(true));
    assert_eq!(ui.said, ["THE DOCUMENT"]);
    // without --yes: what it would do, nothing called, exit 1
    let mut ui = Lines::default();
    assert_eq!(memcli::handoff_clear(&mut daemon, &mut ui, "D:/p", false), Ok(false));
    assert!(ui.said[0].contains("membaton handoff clear --yes") && ui.said[0].contains("closed turns"), "{:?}", ui.said);
    let mut ui = Lines::default();
    assert_eq!(memcli::handoff_clear(&mut daemon, &mut ui, "D:/p", true), Ok(true));
    assert!(ui.said[0].contains("handoff document cleared") && ui.said[0].contains("consumed 2 closed turns"), "{:?}", ui.said);
    assert_eq!(called, ["handoff-show", "handoff-clear"], "the command without --yes never reached the daemon");
    answer = json!({"text": null});
    let mut ui = Lines::default();
    let mut daemon2 = |_: &str, _: Value| -> Result<Value, String> { Ok(answer.clone()) };
    assert_eq!(memcli::handoff_show(&mut daemon2, &mut ui, "D:/p"), Ok(true));
    assert_eq!(ui.said, ["No handoff document for this worktree."]);
    // an unsure author state is the daemon's refusal: the command fails with it
    let mut refuse = |_: &str, _: Value| -> Result<Value, String> { Err(handoff::WITHHELD.to_string()) };
    assert_eq!(memcli::handoff_show(&mut refuse, &mut Lines::default(), "D:/p"), Err(handoff::WITHHELD.to_string()));
    // an incomplete file cleanup is the purge message
    let mut half = |_: &str, _: Value| -> Result<Value, String> { Ok(json!({"cleared": false, "turns": 0, "complete": false})) };
    assert_eq!(memcli::handoff_clear(&mut half, &mut Lines::default(), "D:/p", true), Err(policy::PURGE_INCOMPLETE.to_string()));
}

// ---- fix round 2: the seed's keyset cursors seek with the whole composite cursor ----

/// Counts the SQLite virtual-machine steps (in units of 100) of a connection while it lives.
struct Steps(Box<std::sync::atomic::AtomicU64>, *mut rusqlite::ffi::sqlite3);

impl Steps {
    fn on(c: &Connection) -> Steps {
        unsafe extern "C" fn tick(arg: *mut std::ffi::c_void) -> std::ffi::c_int {
            unsafe { &*(arg as *const std::sync::atomic::AtomicU64) }.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            0
        }
        let n = Box::new(std::sync::atomic::AtomicU64::new(0));
        let h = unsafe { c.handle() };
        unsafe { rusqlite::ffi::sqlite3_progress_handler(h, 100, Some(tick), &*n as *const std::sync::atomic::AtomicU64 as *mut _) };
        Steps(n, h)
    }

    fn read(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for Steps {
    fn drop(&mut self) {
        unsafe { rusqlite::ffi::sqlite3_progress_handler(self.1, 0, None, std::ptr::null_mut()) };
    }
}

/// Active checkpoints written straight into the table: (project, worktree, work time, expiry, session, title); the seq comes from the counter. Returns the ids.
fn raw_cps(c: &Connection, rows: impl Iterator<Item = (String, String, i64, i64, String, String)>) -> Vec<i64> {
    c.execute_batch("BEGIN").unwrap();
    let mut ins = c
        .prepare(
            "INSERT INTO memory(seq, project_id, worktree_id, kind, title, body, norm_text, fts_text, trust, revision, chain_created_ms, host, session_id,
               branch, head_sha, occurred_ms, verified_ms, created_ms, expires_ms)
             VALUES (?1, ?2, ?3, 'checkpoint', ?4, '{}', '', '', 'agent', 1, ?5, 'codex', ?6, 'main', ?7, ?5, ?5, ?5, ?8)",
        )
        .unwrap();
    let ids = rows
        .map(|(p, w, at, exp, s, title)| {
            ins.execute(params![policy::next_seq(c).unwrap(), p, w, title, at, s, sha('a'), exp]).unwrap();
            c.last_insert_rowid()
        })
        .collect();
    drop(ins);
    c.execute_batch("COMMIT").unwrap();
    ids
}

fn plan(c: &Connection, sql: &str, args: &[rusqlite::types::Value]) -> String {
    let mut s = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let rows: Vec<String> = s.query_map(rusqlite::params_from_iter(args.iter()), |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect();
    rows.join(" | ")
}

fn text(s: &str) -> rusqlite::types::Value {
    rusqlite::types::Value::Text(s.into())
}

fn int(i: i64) -> rusqlite::types::Value {
    rusqlite::types::Value::Integer(i)
}

const LIVE: i64 = T0 + 100 * D;
const HELD: i64 = 253_402_300_799_999;

#[test]
fn the_worktree_walk_seeks_with_the_whole_cursor_across_many_worktrees_and_project_boundaries() {
    let d = db();
    // project "pa" has a worktree named "z", project "pb" 300 worktrees with 40 checkpoints each (12,000 rows), "pc" two: a cursor that compared the worktree
    // alone, or that walked the project's earlier rows again, fails here
    let mut want: Vec<(String, String)> = vec![("pa".into(), "z".into()), ("pa".into(), "a".into())];
    want.extend((0..300).map(|i| ("pb".to_string(), format!("w{i:04}"))));
    want.extend([("pc".to_string(), "b".to_string()), ("pc".to_string(), "a".to_string())]);
    want.sort();
    raw_cps(&d.conn, want.iter().flat_map(|(p, w)| (0..40).map(move |i| (p.clone(), w.clone(), T0 + i, LIVE, "S1".to_string(), format!("{w} {i}")))));
    let args = [text(""), text("")];
    // the plan: the work-order index, a range on both cursor columns, no scan and no sort
    let pl = plan(&d.conn, handoff::NEXT_WORKTREE, &args);
    assert!(pl.contains("memory_ckpt_worktree") && !pl.contains("SCAN") && !pl.contains("TEMP B-TREE"), "{pl}");
    assert!(pl.contains("(project_id,worktree_id)>(?,?)"), "the whole cursor is in the seek: {pl}");
    // the walk: every worktree once, in key order, each step the same small cost whatever lies behind the cursor
    let mut stmt = d.conn.prepare(handoff::NEXT_WORKTREE).unwrap();
    let (mut got, mut steps, mut after) = (Vec::new(), Vec::new(), ("".to_string(), "".to_string()));
    loop {
        stmt.reset_status(rusqlite::StatementStatus::VmStep);
        let next: Option<(String, String)> = stmt.query_row([&after.0, &after.1], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        steps.push(stmt.get_status(rusqlite::StatementStatus::VmStep));
        let Some(n) = next else { break };
        got.push(n.clone());
        after = n;
    }
    assert_eq!(got, want, "order and boundaries");
    // a step reads the checkpoints of the worktree it passes (its own history) and nothing of the project behind it: every step of the 300 worktrees costs the
    // same, and the whole walk is linear in the rows (a cursor that went through the project's passed rows again costs thousands of steps at the last worktrees)
    let mut sorted = steps.clone();
    sorted.sort_unstable();
    let (median, max, total) = (sorted[sorted.len() / 2], *sorted.last().unwrap(), steps.iter().sum::<i32>());
    assert!(max <= median + 30, "every step costs the same: median {median}, max {max}");
    assert!(total < 15 * 40 * 306, "linear in the 12,240 rows: {total} steps");
}

#[test]
fn a_checkpoint_page_seeks_past_the_cursor_through_deep_pages_of_equal_work_time() {
    let d = db();
    // four work times of 1,000 checkpoints each (seq decides inside a time), 150 expired rows and 100 protected rows in the same worktree
    let at = |b: i64| T0 + b * 1000;
    let rows = (0..4).flat_map(|b| (0..1000).map(move |i| ("pp".to_string(), "ww".to_string(), at(b), LIVE, "S1".to_string(), format!("o {b} {i}"))));
    raw_cps(&d.conn, rows);
    raw_cps(&d.conn, (0..150).map(|i| ("pp".to_string(), "ww".to_string(), at(2), T0 + 5, "S1".to_string(), format!("expired {i}"))));
    // the page query reads the task table of schema 12 for its protected group
    add_task_objects(&d.conn);
    let held = raw_cps(&d.conn, (0..100).map(|i| ("pp".to_string(), "ww".to_string(), at(1), HELD, "S1".to_string(), format!("held {i}"))));
    let ordered: Vec<i64> = {
        let mut v: Vec<(i64, i64, i64)> = Vec::new();
        let mut s = d.conn.prepare("SELECT id, occurred_ms, seq FROM memory WHERE expires_ms = ?1 OR expires_ms > ?2 AND expires_ms < ?1").unwrap();
        for r in s.query_map(params![HELD - 1, T0 + 1000], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap() {
            v.push(r.unwrap());
        }
        v.retain(|x| !held.contains(&x.0));
        v.sort_by_key(|a| std::cmp::Reverse((a.1, a.2)));
        v.into_iter().map(|x| x.0).collect()
    };
    assert_eq!(ordered.len(), 4000);
    let sql = handoff::page_sql();
    let pl = plan(&d.conn, &sql, &[text("pp"), text("ww"), int(T0 + 1000), int(0), int(i64::MAX), int(i64::MAX)]);
    assert!(pl.contains("memory_ckpt_worktree") && !pl.contains("SCAN") && !pl.contains("TEMP B-TREE"), "{pl}");
    assert!(pl.contains("(occurred_ms,seq)<(?,?)"), "the whole cursor is in the seek: {pl}");
    let mut stmt = d.conn.prepare(&sql).unwrap();
    for (group, want) in [(0, ordered.clone()), (1, {
        let mut h = held.clone();
        h.reverse();
        h
    })] {
        let (mut got, mut steps, mut after) = (Vec::new(), Vec::new(), (i64::MAX, i64::MAX));
        loop {
            stmt.reset_status(rusqlite::StatementStatus::VmStep);
            let page: Vec<(i64, i64, i64)> = stmt
                .query_map(params!["pp", "ww", T0 + 1000, group, after.0, after.1], |r| Ok((r.get(0)?, r.get(3)?, r.get(4)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            steps.push(stmt.get_status(rusqlite::StatementStatus::VmStep));
            got.extend(page.iter().map(|x| x.0));
            match page.last() {
                Some(l) if page.len() == 64 => after = (l.1, l.2),
                _ => break,
            }
        }
        assert_eq!(got, want, "group {group}: the rows, once each, in work order");
        let (first, max) = (steps[0], *steps.iter().max().unwrap());
        // 64 rows at about 22 steps each, and the expired rows a page passes through (150 here); a cursor that walked the passed rows of its time again
        // adds about 6 steps for each of up to 1,000 of them to a deep page
        assert!(max < 3000, "group {group}: a deep page costs what the first one does: first {first}, max {max}, {steps:?}");
    }
}

#[test]
fn the_seed_skips_ineligible_rows_across_pages_of_equal_work_time_and_picks_the_right_one() {
    let d = db();
    // one work time: 100 eligible checkpoints written first (lower seq), then 200 of a kept-apart session (higher seq, so newer in work order)
    let rows = (0..300).map(|i| ("pp".to_string(), "ww".to_string(), T0, LIVE, "S1".to_string(), format!("cp {i}")));
    let ids = raw_cps(&d.conn, rows);
    for id in &ids[100..] {
        d.conn.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [format!("seg_{id}")]).unwrap();
    }
    let s = seed_with_tasks(&d.conn, T0 + 1000);
    let doc = handoff::get(&d.conn, "pp", "ww", T0 + 1000).unwrap().expect("a document");
    assert_eq!(doc.goal, "cp 99", "the newest eligible row of the time, after 200 skipped ones over three pages");
    assert_eq!((s.worktrees, s.documents, s.bodies, s.scanned), (1, 1, 1, 201));
}

#[test]
fn the_seed_walks_many_worktrees_in_linear_reads_and_in_key_order_across_projects() {
    let seeded = |n: usize| -> (u64, handoff::Seeded, usize) {
        let d = db();
        let mut want: Vec<(String, String)> = vec![("pa".into(), "z".into())];
        want.extend((0..n).map(|i| ("pb".to_string(), format!("w{i:04}"))));
        want.push(("pc".to_string(), "a".to_string()));
        raw_cps(&d.conn, want.iter().flat_map(|(p, w)| (0..30).map(move |i| (p.clone(), w.clone(), T0 + i, LIVE, "S1".to_string(), format!("{w} {i}")))));
        // the objects first: their making (an index over every row) is not the seed's cost
        add_task_objects(&d.conn);
        let k = Steps::on(&d.conn);
        let s = handoff::seed(&d.conn, T0 + 1000, MONTH).unwrap();
        let steps = k.read();
        drop(k);
        let docs: i64 = d.conn.query_row("SELECT count(*) FROM handoff WHERE goal LIKE '% 29'", [], |r| r.get(0)).unwrap();
        (steps, s, docs as usize)
    };
    let (small, s1, docs1) = seeded(150);
    let (large, s2, docs2) = seeded(300);
    assert_eq!((s1.worktrees, s1.documents, docs1), (152, 152, 152), "every worktree of every project got the document of its newest checkpoint");
    assert_eq!((s2.worktrees, s2.documents, docs2, s2.bodies, s2.scanned), (302, 302, 302, 302, 302));
    assert!(large < small * 3, "twice the worktrees costs about twice the reads, not four times: {small} -> {large} (units of 100 steps)");
}
