//! 0034 P3 over the tools, hooks and CLI routes of a real daemon (a test home, a free port): what a session is given and recorded as
//! shown, the expiry of each goal and entry of a handoff document, the entries that restate items, and how far a forget reaches.
#![cfg(debug_assertions)]
use crate::common;
use crate::knowledge::{self as k, Bed, Who};

use common::harness::*;
use membaton::{hookcli, policy, scope::Host};
use serde_json::{Value, json};

const D: i64 = policy::DAY;

/// A new Codex session's start block.
pub(crate) fn start(b: &Bed, sid: &str) -> String {
    let v = b.env.hook_ok("session-start", &hreq("codex", "session-start", sid, &b.repo));
    v["output"].as_str().unwrap_or("").to_string()
}

fn prompt(b: &Bed, sid: &str, turn: &str) -> String {
    let mut body = hreq("codex", "prompt", sid, &b.repo);
    body["rid"] = json!(hookcli::request_digest(Host::Codex, &json!({"turn_id": turn})));
    body["prompt"] = json!("a synthetic prompt");
    b.env.hook_ok("prompt", &body)["output"].as_str().unwrap_or("").to_string()
}

/// A prompt whose answer the host took: the delta's cursor moves.
pub(crate) fn prompt_acked(b: &Bed, sid: &str, turn: &str) -> String {
    let mut body = hreq("codex", "prompt", sid, &b.repo);
    body["rid"] = json!(hookcli::request_digest(Host::Codex, &json!({"turn_id": turn})));
    body["prompt"] = json!("a synthetic prompt");
    let v = b.env.hook_ok("prompt", &body);
    if let Some(seq) = v["seq"].as_i64() {
        let mut ack = hreq("codex", "ack", sid, &b.repo);
        ack["seq"] = json!(seq);
        b.env.hook_ok("ack", &ack);
    }
    v["output"].as_str().unwrap_or("").to_string()
}

/// A closed turn that waits for the summarizer, as the capture stores it (the daemon under test captures nothing: no backend is set).
pub(crate) fn closed_turn(b: &Bed, sid: &str) {
    b.env
        .db()
        .execute(
            "INSERT INTO turn(host, session_id, turn, rid, prompt, prompt_spans, answer, answer_spans, quiet, captured_ms, closed_ms, version, worktree_id, close_gen, close_end, stop_worktree, malformed)
             SELECT host, session_id, 1000000, session_id, 'p', '[[0,1]]', 'a', '[[0,1]]', 0, started_ms, started_ms, 1, worktree_id, 1, 500, worktree_id, 0 FROM session WHERE session_id = ?1",
            [sid],
        )
        .unwrap();
    assert_eq!(waiting(b, sid), 1, "{sid}: the turn waits");
}

pub(crate) fn waiting(b: &Bed, sid: &str) -> i64 {
    b.int(&format!("SELECT count(*) FROM turn WHERE session_id='{sid}' AND closed_ms IS NOT NULL"))
}

fn shown(b: &Bed, sid: &str) -> Vec<i64> {
    let db = b.env.db();
    let mut st = db.prepare("SELECT memory_id FROM item_shown WHERE session_id=?1 AND title_only=0 ORDER BY memory_id").unwrap();
    st.query_map([sid], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

pub(crate) fn edit(b: &Bed, w: &Who, args: Value) -> Value {
    b.call(w, "handoff_edit", args)
}

pub(crate) fn add(b: &Bed, w: &Who, section: &str, text: &str) -> Value {
    edit(b, w, json!({"add": {section: [text]}}))
}

pub(crate) fn doc(b: &Bed, w: &Who) -> String {
    edit(b, w, json!({}))["document"].as_str().unwrap().to_string()
}

/// The id of the live entry holding this text.
fn entry(b: &Bed, text: &str) -> i64 {
    b.int(&format!("SELECT id FROM handoff_item WHERE text='{text}'"))
}

pub(crate) fn entries(b: &Bed) -> Vec<(String, Option<i64>)> {
    let db = b.env.db();
    let mut st = db.prepare("SELECT text, source_memory_id FROM handoff_item ORDER BY id").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

/// Restarts the daemon with its clock this many days ahead.
fn day(b: &mut Bed, days: i64) {
    b.env.set_vars(&[("MEMBATON_TEST_CLOCK_OFFSET_MS", &(days * D).to_string())]);
    b.env.restart().unwrap();
}

pub(crate) fn forget(b: &Bed, w: &Who, id: i64) -> Value {
    b.call(w, "memory_forget", json!({"id": id}))
}

fn decision(topic: &str, title: &str, body: &str) -> Value {
    json!({"topic_key": topic, "title": title, "body": body})
}

// ---- what a session is given ----

#[test]
fn what_a_session_is_given_is_recorded_as_shown_and_what_the_command_line_reads_is_not() {
    let b = Bed::new("r-shown");
    let cx = b.codex("cx");
    let ruled = k::id(&b.write(&cx, decision("ruled", "walrus ruled", "body one")));
    let fact = k::id(&b.write(&cx, k::item("fact", "narwhal fact", "body two")));
    let copied = k::id(&b.write(&cx, k::item("lesson", "puffin lesson", "body three")));
    add(&b, &cx, "agreed", "puffin lesson");
    // the start block: its decisions, and the items its document entries record
    let block = start(&b, "starts");
    assert!(block.contains("walrus ruled") && block.contains("puffin lesson"), "{block}");
    assert_eq!(shown(&b, "starts"), [ruled, copied]);
    // the delta
    let other = b.codex("other");
    let before = shown(&b, "cx");
    let later = k::id(&b.write(&other, decision("later", "osprey later", "body four")));
    let delta = prompt(&b, "cx", "t1");
    assert!(delta.contains("osprey later"), "{delta}");
    assert!(shown(&b, "cx").contains(&later) && !before.contains(&later), "{:?}", shown(&b, "cx"));
    // recall and detail
    for sid in ["reads", "gets", "edits"] {
        b.env.db().execute("DELETE FROM item_shown WHERE session_id=?1", [sid]).unwrap();
    }
    let reads = b.codex("reads");
    let start_of_reads = shown(&b, "reads");
    assert!(!start_of_reads.contains(&fact));
    b.call(&reads, "memory_recall", json!({"query": "narwhal"}));
    assert!(shown(&b, "reads").contains(&fact));
    let gets = b.codex("gets");
    b.get(&gets, fact);
    assert!(shown(&b, "gets").contains(&fact));
    // the handoff document answered to an agent
    let edits = b.codex("edits");
    b.env.db().execute("DELETE FROM item_shown WHERE session_id='edits'", []).unwrap();
    doc(&b, &edits);
    assert_eq!(shown(&b, "edits"), [copied]);
    // the command line reads for no session
    let all = b.int("SELECT count(*) FROM item_shown");
    b.cli("show", json!({"id": fact}));
    b.cli("list", json!({"paged": true}));
    b.cli("handoff-show", json!({}));
    assert_eq!(b.int("SELECT count(*) FROM item_shown"), all);
}

#[test]
fn a_failed_item_shown_write_fails_the_tool_and_leaves_the_hook_without_the_block() {
    let b = Bed::new("r-fail");
    let cx = b.codex("cx");
    let ruled = k::id(&b.write(&cx, decision("ruled", "walrus ruled", "body one")));
    add(&b, &cx, "agreed", "walrus ruled");
    b.env.db().execute_batch("CREATE TRIGGER shown_fails BEFORE INSERT ON item_shown BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
    for (tool, args) in [("memory_recall", json!({"query": "walrus"})), ("memory_get", json!({"id": ruled})), ("handoff_edit", json!({}))] {
        let (err, text) = b.raw(&cx, tool, args);
        assert!(err && !text.contains("walrus"), "{tool}: {text}");
    }
    let block = start(&b, "starts");
    assert!(!block.contains("walrus"), "{block}");
    b.env.db().execute_batch("DROP TRIGGER shown_fails").unwrap();
    assert!(start(&b, "again").contains("walrus"));
}

#[test]
fn a_start_block_and_a_delta_carry_preferences_and_leave_out_conflicted_and_drifted_decisions() {
    let b = Bed::new("r-blocks");
    let cx = b.codex("cx");
    b.tracked("a.txt", b"alpha\nbeta\ngamma\n");
    let early = b.codex("early");
    b.write(&cx, k::quoted(json!({"kind": "preference", "topic_key": "tabs", "title": "gannet preference", "body": "spaces", "standing": true, "expected_revision": 0, "expected_state": "none"})));
    // a fact is listed by its title, and so is one whose lines are gone, for no file is read for the list (0059)
    let listed = k::id(&b.write(&cx, k::item("fact", "narwhal fact", "its body is not carried")));
    let drifted = k::id(&b.write(&cx, k::with(k::item("fact", "petrel fact", "beta"), json!({"anchors": [{"path": "a.txt", "line": 2, "lines": 1}]}))));
    // two sessions that did not know each other's: both conflicted
    b.write(&cx, decision("port", "walrus one", "4100"));
    let two = b.write(&early, decision("port", "walrus two", "4200"));
    assert!(two["conflicts_with"].is_i64(), "{two}");
    b.write(&cx, k::with(decision("lines", "puffin lines", "beta"), json!({"anchors": [{"path": "a.txt", "line": 2, "lines": 1}]})));
    b.write(&cx, decision("kept", "osprey kept", "stays"));
    std::fs::write(b.repo.join("a.txt"), "alpha\nBETA\ngamma\n").unwrap();
    let block = start(&b, "starts");
    assert!(block.contains("gannet preference") && block.contains("osprey kept"), "{block}");
    for gone in ["not carried", "walrus one", "walrus two", "puffin"] {
        assert!(!block.contains(gone), "{gone}: {block}");
    }
    assert_eq!(crate::common::title_list(&block), Some((vec![format!("- [{drifted}] petrel fact"), format!("- [{listed}] narwhal fact")], 0)), "{block}");
    let opened = b.get(&cx, drifted).to_string();
    assert!(opened.contains("drifted"), "{opened}");
    assert!(block.contains("3 more decisions"), "{block}");
    // the delta of a session already started: the same, and its cursor passes what is left out
    b.codex("watch");
    let writer = b.codex("writer");
    let anchored = |topic: &str, title: &str, line: i64| k::with(decision(topic, title, "as the line says"), json!({"anchors": [{"path": "a.txt", "line": line, "lines": 1}]}));
    std::fs::write(b.repo.join("a.txt"), "alpha\nbeta\ngamma\n").unwrap();
    b.write(&writer, anchored("lines2", "heron lines", 2));
    b.write(&writer, anchored("lines3", "stork lines", 3));
    std::fs::write(b.repo.join("a.txt"), "alpha\nbeta\nGAMMA\n").unwrap();
    let delta = prompt_acked(&b, "watch", "t1");
    assert!(delta.contains("heron lines") && !delta.contains("stork"), "{delta}");
    std::fs::write(b.repo.join("a.txt"), "alpha\nbeta\ngamma\n").unwrap();
    let again = prompt_acked(&b, "watch", "t2");
    assert!(!again.contains("stork") && !again.contains("heron"), "{again}");
}

// ---- the lifetime of each goal and entry ----

#[test]
fn each_goal_and_entry_expires_on_its_own_day_and_text_equal_to_an_expired_one_takes_its_place() {
    let mut b = Bed::new("r-days");
    let cx = b.codex("cx");
    edit(&b, &cx, json!({"goal": "ibis goal", "add": {"open": ["tern open"], "changed": ["coot changed"]}}));
    day(&mut b, 20);
    add(&b, &cx, "changed", "rail changed");
    // the text and the goal a live document holds are no edit
    let same = edit(&b, &cx, json!({"goal": "ibis goal", "add": {"open": ["tern open"]}}));
    assert_eq!(same["applied"], json!(false), "{same}");
    let old = entry(&b, "tern open");
    day(&mut b, 31);
    let text = doc(&b, &cx);
    assert!(text.contains("rail changed"), "{text}");
    for gone in ["ibis goal", "tern open", "coot changed", "No open or next items."] {
        assert!(!text.contains(gone), "{gone}: {text}");
    }
    let block = start(&b, "starts");
    assert!(block.contains("rail changed") && !block.contains("tern open") && !block.contains("ibis goal"), "{block}");
    let show = b.cli("handoff-show", json!({}));
    assert!(!show.to_string().contains("coot changed"), "{show}");
    // equal text takes the expired entry's place, under a new id
    add(&b, &cx, "open", "tern open");
    assert_eq!(b.int("SELECT count(*) FROM handoff_item WHERE text='tern open'"), 1);
    assert_ne!(entry(&b, "tern open"), old);
    // an expired entry is still removed by its id
    let coot = entry(&b, "coot changed");
    let removed = edit(&b, &cx, json!({"remove": [coot]}));
    assert_eq!(removed["applied"], json!(true), "{removed}");
    assert_eq!(b.int("SELECT count(*) FROM handoff_item WHERE text='coot changed'"), 0);
}

#[test]
fn a_removal_renews_nothing_and_a_document_lasts_as_long_as_what_it_holds() {
    let mut b = Bed::new("r-cut");
    let cx = b.codex("cx");
    add(&b, &cx, "changed", "coot changed");
    day(&mut b, 10);
    let item = k::id(&b.write(&cx, k::item("fact", "rail fact", "body")));
    add(&b, &cx, "changed", "rail fact");
    let held = |b: &Bed| b.int("SELECT expires_ms FROM handoff");
    let both = held(&b);
    assert_eq!(both, b.int("SELECT max(expires_ms) FROM handoff_item"));
    day(&mut b, 20);
    let coot = entry(&b, "coot changed");
    forget(&b, &cx, item);
    assert_eq!((held(&b), entries(&b).len()), (b.int("SELECT expires_ms FROM handoff_item"), 1), "a cut renews nothing");
    assert!(held(&b) < both);
    // nothing left: the last edit keeps the document
    edit(&b, &cx, json!({"remove": [coot]}));
    let (updated, expires): (i64, i64) = b.env.db().query_row("SELECT updated_ms, expires_ms FROM handoff", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(expires - updated, 30 * D);
}

#[test]
fn retention_apply_works_out_each_expiry_again_at_a_shorter_retention() {
    let mut b = Bed::new("r-apply");
    let cx = b.codex("cx");
    edit(&b, &cx, json!({"goal": "ibis goal", "add": {"open": ["tern open"]}}));
    add(&b, &cx, "changed", "rail changed");
    // the goal and the open entry were last edited ten days ago
    let ten = 10 * D;
    b.env.db().execute("UPDATE handoff SET goal_ms = goal_ms - ?1, goal_expires_ms = goal_expires_ms - ?1", [ten]).unwrap();
    b.env.db().execute("UPDATE handoff_item SET written_ms = written_ms - ?1, expires_ms = expires_ms - ?1 WHERE section = 'open'", [ten]).unwrap();
    b.env.stop();
    let path = b.env.dir.path().join("settings.json");
    let mut s: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    s["retention"] = json!({"checkpoint": "20d"});
    std::fs::write(&path, s.to_string()).unwrap();
    b.env.restart().unwrap();
    let plan = b.cli("retention-plan", json!({}));
    b.cli("retention-apply", json!({"plan": plan}));
    let each: Vec<i64> = {
        let db = b.env.db();
        let mut st = db
            .prepare("SELECT (expires_ms - written_ms) / 86400000 FROM handoff_item ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(each, [20, 20], "each counts from its own last edit: {plan}");
    assert_eq!(b.int("SELECT (goal_expires_ms - goal_ms) / 86400000 FROM handoff"), 20);
    assert_eq!(b.int("SELECT expires_ms - (SELECT max(expires_ms) FROM handoff_item) FROM handoff"), 0);
}

// ---- entries that restate items ----

#[test]
fn an_entry_records_the_item_its_writer_names_or_whose_text_it_equals() {
    let mut b = Bed::new("r-copies");
    let cx = b.codex("cx");
    let cl = b.claude("cl");
    let first = k::id(&b.write(&cx, k::item("fact", "heron title", "heron body")));
    let gone = k::id(&b.write(&cx, k::item("fact", "gone", "gone body")));
    forget(&b, &cx, gone);
    // named: the mark is not stored
    add(&b, &cx, "agreed", &format!("mem:{first} said in other words"));
    // equal to the title or the body, in either order of writing
    add(&b, &cl, "changed", "heron body");
    add(&b, &cl, "open", "stork title");
    add(&b, &cl, "next", "stork body");
    let second = k::id(&b.write(&cx, k::item("lesson", "stork title", "stork body")));
    edit(&b, &cx, json!({"goal": "heron title"}));
    assert_eq!(
        entries(&b),
        [("said in other words".into(), Some(first)), ("heron body".into(), Some(first)), ("stork title".into(), Some(second)), ("stork body".into(), Some(second))]
    );
    // a mark that names no live item of the project refuses the edit
    for bad in [gone.to_string(), "999999".into(), "99999999999999999999".into()] {
        let (err, text) = b.raw(&cx, "handoff_edit", json!({"add": {"agreed": [format!("mem:{bad} a copy"), "kept out"]}}));
        assert!(err && !text.contains("a copy") && !text.contains(&format!("mem:{bad}")) && !text.contains("999999"), "{bad}: {text}");
    }
    assert_eq!(entries(&b).len(), 4);
}

#[test]
fn a_new_text_a_retirement_or_a_forget_removes_the_entries_and_the_same_text_takes_them_over() {
    let b = Bed::new("r-remove");
    let cx = b.codex("cx");
    let made = |t: &str| k::id(&b.write(&cx, decision(t, &format!("{t} title"), &format!("{t} body"))));
    let (same, changed, retired, forgotten) = (made("same"), made("changed"), made("retired"), made("forgotten"));
    for (id, text) in [(same, "kept entry"), (changed, "changed entry"), (retired, "retired entry"), (forgotten, "forgotten entry")] {
        add(&b, &cx, "agreed", &format!("mem:{id} {text}"));
    }
    let revision = |b: &Bed| b.int("SELECT count(*) FROM handoff_rev");
    // the same words with other evidence: a new row that takes the entry over
    let next = k::id(&b.write(&cx, k::quoted(json!({"id": same, "title": "same title", "body": "same body"}))));
    assert_ne!(next, same);
    assert_eq!(entries(&b)[0], ("kept entry".into(), Some(next)));
    let before = revision(&b);
    b.write(&cx, json!({"id": changed, "title": "changed title", "body": "another body"}));
    assert_eq!(revision(&b), before + 1);
    let g = b.get(&cx, retired);
    b.call(&cx, "memory_forget", k::quoted(json!({"id": retired, "retire": true, "expected_revision": g["current_revision"], "expected_state": g["current_state"]})));
    let by: (String, Option<String>) = b.env.db().query_row("SELECT actor, session_id FROM handoff_rev ORDER BY revision DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(by, ("agent".into(), Some("cx".into())), "the retiring session's own edit, as a forget's is");
    let out = forget(&b, &cx, forgotten);
    assert_eq!(entries(&b), [("kept entry".to_string(), Some(next))], "{out}");
    let root = out["forgotten"][0].clone();
    b.cli("restore", json!({"root_id": root}));
    assert_eq!(entries(&b).len(), 1, "a restore brings no entry back");
}

#[test]
fn an_entry_of_a_conflicted_or_drifted_item_is_labelled_and_left_out_of_injected_documents() {
    let b = Bed::new("r-label");
    let cx = b.codex("cx");
    b.tracked("a.txt", b"alpha\nbeta\n");
    let early = b.codex("early");
    let one = k::id(&b.write(&cx, decision("port", "walrus one", "4100")));
    b.write(&early, decision("port", "walrus two", "4200"));
    let lines = k::id(&b.write(&cx, k::with(k::item("fact", "puffin", "beta"), json!({"anchors": [{"path": "a.txt", "line": 2, "lines": 1}]}))));
    add(&b, &cx, "open", &format!("mem:{one} coot copy"));
    add(&b, &cx, "changed", &format!("mem:{lines} rail copy"));
    add(&b, &cx, "changed", "tern plain");
    std::fs::write(b.repo.join("a.txt"), "alpha\nBETA\n").unwrap();
    let text = doc(&b, &cx);
    let (coot, rail) = (entry(&b, "coot copy"), entry(&b, "rail copy"));
    assert!(text.contains(&format!("[{coot}] (agent) (conflicted) coot copy")) && text.contains(&format!("[{rail}] (agent) (drifted) rail copy")), "{text}");
    assert!(!text.contains("No open or next items."), "a left-out open entry is still open: {text}");
    let show = b.cli("handoff-show", json!({})).to_string();
    assert!(show.contains("(conflicted)") && show.contains("(drifted)"), "{show}");
    let block = start(&b, "starts");
    assert!(block.contains("tern plain"), "{block}");
    for gone in ["coot copy", "rail copy", "No open or next items."] {
        assert!(!block.contains(gone), "{gone}: {block}");
    }
}

// ---- how far a forget reaches ----

#[test]
fn a_forget_removes_entries_and_drops_the_waiting_turns_of_the_sessions_that_wrote_or_saw_the_item() {
    let b = Bed::new("r-reach");
    let writer = b.codex("writer");
    let apart = b.codex("apart");
    closed_turn(&b, "apart");
    let secret = k::id(&b.write(&writer, k::item("fact", "avocet fact", "body")));
    let reader = b.codex("reader");
    b.get(&reader, secret);
    // an answer to handoff_edit gives the session the document and what its entries record, so `apart` never calls it before the forget
    add(&b, &writer, "agreed", "avocet fact");
    add(&b, &writer, "changed", "tern plain");
    closed_turn(&b, "writer");
    closed_turn(&b, "reader");
    let generation = || b.int("SELECT forget_gen FROM scope WHERE id = (SELECT project_id FROM session WHERE session_id='writer')");
    let before = generation();
    let out = forget(&b, &writer, secret);
    assert_eq!((out["entries_removed"].as_i64(), out["turns_consumed"].as_i64()), (Some(1), Some(2)), "{out}");
    assert_eq!((waiting(&b, "writer"), waiting(&b, "reader"), waiting(&b, "apart")), (0, 0, 1));
    assert!(generation() > before);
    // only an entry that records no item can still hold a copy
    assert_eq!(out["documents_may_hold_copies"], json!(true), "{out}");
    let plain = entry(&b, "tern plain");
    edit(&b, &apart, json!({"remove": [plain]}));
    let kept = k::id(&b.write(&writer, k::item("fact", "dunlin fact", "body")));
    add(&b, &apart, "agreed", "dunlin fact");
    let gone = k::id(&b.write(&writer, k::item("fact", "curlew fact", "body")));
    let out = forget(&b, &writer, gone);
    assert_ne!(out["documents_may_hold_copies"], json!(true), "every entry left records item {kept}: {out}");
    let other = k::id(&b.write(&writer, k::item("fact", "godwit fact", "body")));
    let cli = b.cli("forget", json!({"id": other}));
    assert!(cli["entries_removed"].is_i64() && cli["turns_consumed"].is_i64(), "{cli}");
}

#[test]
fn after_memory_off_no_tool_block_or_document_serves_the_session_or_what_it_wrote_into_a_document() {
    let b = Bed::new("r-off");
    let cx = b.codex("cx");
    let off = b.codex("off");
    add(&b, &off, "agreed", "avocet entry");
    edit(&b, &off, json!({"goal": "avocet goal"}));
    add(&b, &cx, "changed", "tern plain");
    let mut body = hreq("codex", "prompt", "off", &b.repo);
    body["off"] = json!(true);
    body["prompt"] = json!("memory off");
    b.env.hook_ok("prompt", &body);
    let (err, text) = b.raw(&off, "handoff_edit", json!({}));
    assert!(err && !text.contains("avocet"), "{text}");
    assert!(!doc(&b, &cx).contains("avocet"));
    assert!(!b.cli("handoff-show", json!({})).to_string().contains("avocet"));
    let block = start(&b, "starts");
    assert!(block.contains("tern plain") && !block.contains("avocet"), "{block}");
}

#[test]
fn removing_the_last_live_entry_beside_an_expired_one_leaves_the_document_live() {
    let mut b = Bed::new("r-held");
    let cx = b.codex("cx");
    add(&b, &cx, "tried", "old attempt");
    day(&mut b, 20);
    add(&b, &cx, "agreed", "newer rule");
    day(&mut b, 31);
    let newer = entry(&b, "newer rule");
    let out = edit(&b, &cx, json!({"remove": [newer]}));
    let revision = b.int("SELECT revision FROM handoff");
    assert_eq!((out["applied"].as_bool(), out["revision"].as_i64()), (Some(true), Some(revision)), "{out}");
    // it holds nothing, so it lasts the retention from this edit
    assert_eq!(b.int(&format!("SELECT (expires_ms - updated_ms) / {D} FROM handoff")), 30);
}

// ---- 0059: an item listed by its title at a start ----

#[test]
fn a_forget_reaches_the_sessions_an_item_was_listed_to_and_opening_it_gives_it() {
    let b = Bed::new("r-titles");
    let cx = b.codex("cx");
    let fact = k::id(&b.write(&cx, k::item("fact", "narwhal fact", "body")));
    let (starts, _) = (b.codex("starts"), b.codex("other"));
    let title_only = |sid: &str| b.int(&format!("SELECT title_only FROM item_shown WHERE session_id='{sid}' AND memory_id={fact}"));
    assert_eq!((title_only("starts"), title_only("other")), (1, 1));
    b.get(&starts, fact);
    assert_eq!((title_only("starts"), title_only("other")), (0, 1));
    closed_turn(&b, "other");
    let gone = forget(&b, &cx, fact);
    assert_eq!((gone["turns_consumed"].as_i64(), waiting(&b, "other")), (Some(1), 0), "{gone}");
}
