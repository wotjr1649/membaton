//! 0017 P4: quotes, standing decisions, repeat evidence, limits and retirement, over the exposed MCP tools of a real
//! daemon (synthetic transcripts, a test home, a free port). Policy-level units are in `tests/suite/policy_standing.rs`.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::*;
use common::*;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

const END_OF_YEAR_9999: i64 = 253_402_300_799_999;

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

/// A synthetic Codex rollout: the first line names the session and its originator, then one completed user message per text.
fn rollout(dir: &Path, sid: &str, originator: &str, texts: &[&str]) -> PathBuf {
    let tp = dir.join(format!("{sid}.jsonl"));
    let mut f = std::fs::File::create(&tp).unwrap();
    writeln!(f, "{}", json!({"type": "session_meta", "payload": {"id": sid, "originator": originator}})).unwrap();
    for t in texts {
        let item = json!({"type": "UserMessage", "content": [{"type": "text", "text": t}]});
        writeln!(f, "{}", json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}})).unwrap();
    }
    tp
}

/// A Codex session that knows its transcript.
fn session(env: &Env, sid: &str, repo: &Path, transcript: &Path) {
    let mut b = hreq("codex", "session-start", sid, repo);
    b["transcript_path"] = json!(transcript.to_string_lossy());
    env.hook_ok("session-start", &b);
}

fn upsert(topic: &str, body: &str) -> Value {
    json!({"topic_key": topic, "title": format!("Rule {topic}"), "body": body})
}

#[test]
fn a_strong_verified_quote_makes_an_explicit_standing_decision() {
    let env = Env::start();
    let (t, r) = repo("p4a");
    let tp = rollout(t.path(), "cx", "codex-tui", &["From now on the report order is total descending."]);
    session(&env, "cx", &r, &tp);
    let mut args = upsert("report-order", "Total descending, ties by name.");
    args["standing"] = json!(true);
    args["user_quote"] = json!("the report order is total descending");
    args["expected_revision"] = json!(0);
    args["expected_state"] = json!("none");
    let a = env.call_ok(Era::Init, "decision_upsert", args, None, Some("cx"));
    assert_eq!(a["standing"], json!(true), "the answer says it is standing: {a}");
    let (standing, expires): (i64, i64) =
        env.db().query_row("SELECT standing, expires_ms FROM memory WHERE id=?1", [a["id"].as_i64().unwrap()], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((standing, expires), (1, END_OF_YEAR_9999));
}

const SAID: &str = "From now on the report order is total descending.";
const QUOTE: &str = "the report order is total descending";

fn promote_args(topic: &str, quote: &str) -> Value {
    let mut a = upsert(topic, "Total descending, ties by name.");
    a["standing"] = json!(true);
    a["user_quote"] = json!(quote);
    a["expected_revision"] = json!(0);
    a["expected_state"] = json!("none");
    a
}

#[test]
fn a_quote_from_pasted_text_makes_no_standing_decision() {
    let env = Env::start();
    let (t, r) = repo("p4paste");
    let said = format!("see this\n\n<pasted_content id=\"90ee\">\n{SAID}\n</pasted_content id=\"90ee\">\n");
    let tp = rollout(t.path(), "cx", "codex-tui", &[&said]);
    session(&env, "cx", &r, &tp);
    let a = env.call_ok(Era::Init, "decision_upsert", promote_args("order", QUOTE), None, Some("cx"));
    assert_eq!((&a["standing"], &a["reason"]), (&json!(false), &json!("not_found")), "{a}");
}

fn call(env: &Env, tool: &str, args: Value, sid: &str) -> (bool, String) {
    env.call(Era::Init, tool, args, None, Some(sid))
}

/// The pair a conflict text carries after its words.
fn pair_of(text: &str) -> Value {
    serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap()
}

fn hook_log(env: &Env) -> String {
    std::fs::read_to_string(env.dir.path().join("logs").join("hook.log")).unwrap_or_default()
}

#[test]
fn answers_carry_the_pair_on_success_fallback_conflict_and_replay() {
    let env = Env::start();
    let (t, r) = repo("p4b");
    let tp = rollout(t.path(), "cx", "codex-tui", &[SAID]);
    session(&env, "cx", &r, &tp);
    // success
    let mut args = promote_args("order", QUOTE);
    args["event_id"] = json!("ev-order");
    let a = env.call_ok(Era::Init, "decision_upsert", args.clone(), None, Some("cx"));
    let id = a["id"].as_i64().unwrap();
    assert_eq!((&a["standing"], &a["revision"], &a["replayed"], &a["current_revision"], &a["current_state"], &a["expires_ms"]), (&json!(true), &json!(1), &json!(false), &json!(1), &json!("active"), &json!(END_OF_YEAR_9999)));
    assert!(a.get("reason").is_none());
    // fallback: no quote keeps an ordinary decision with the reason, the real expiry and the pair
    let mut b = upsert("plain", "Just a note.");
    b["standing"] = json!(true);
    b["expected_revision"] = json!(0);
    b["expected_state"] = json!("none");
    let b = env.call_ok(Era::Init, "decision_upsert", b, None, Some("cx"));
    assert_eq!((&b["standing"], &b["reason"], &b["current_revision"], &b["current_state"]), (&json!(false), &json!("no_quote"), &json!(1), &json!("active")));
    assert!(b["expires_ms"].as_i64().unwrap() < END_OF_YEAR_9999);
    // a stale pair: the error flag, the old words and the pair as fields
    let mut edit = upsert("order", "Total ascending now.");
    edit["user_quote"] = json!(QUOTE);
    edit["expected_revision"] = json!(7);
    edit["expected_state"] = json!("active");
    let (err, text) = call(&env, "decision_upsert", edit.clone(), "cx");
    assert!(err && text.starts_with("conflict: the current revision is 1"), "{text}");
    assert_eq!(pair_of(&text), json!({"current_id": id, "current_revision": 1, "current_state": "active"}));
    // the legacy conflict (no standing involved) carries the pair too
    let mut ord = upsert("plain", "Another note.");
    ord["expected_revision"] = json!(5);
    let (err, text) = call(&env, "decision_upsert", ord, "cx");
    assert!(err && text.starts_with("conflict: the current revision is 1"), "{text}");
    assert_eq!(pair_of(&text), json!({"current_id": b["id"], "current_revision": 1, "current_state": "active"}));
    // a newer edit, then the first call again: the first answer, the topic's pair as it is now
    edit["expected_revision"] = json!(1);
    let e = env.call_ok(Era::Init, "decision_upsert", edit, None, Some("cx"));
    assert_eq!((&e["revision"], &e["standing"], &e["current_revision"]), (&json!(2), &json!(true), &json!(2)));
    let again = env.call_ok(Era::Init, "decision_upsert", args, None, Some("cx"));
    assert_eq!((&again["id"], &again["revision"], &again["replayed"], &again["current_revision"], &again["current_state"]), (&json!(id), &json!(1), &json!(true), &json!(2), &json!("active")));
    // memory_get: the row of the revision, its state and the topic's pair
    let g = env.call_ok(Era::Init, "memory_get", json!({"id": e["id"]}), None, Some("cx"));
    assert_eq!((&g["state"], &g["standing"], &g["current_revision"], &g["current_state"]), (&json!("live"), &json!(true), &json!(2), &json!("active")));
    // a quote the check refuses is an error that names only its fixed code
    let mut bad = upsert("order", "x");
    bad["user_quote"] = json!("this was never typed anywhere");
    bad["expected_revision"] = json!(2);
    bad["expected_state"] = json!("active");
    let (err, text) = call(&env, "decision_upsert", bad, "cx");
    assert!(err && text.contains("not_found") && !text.contains("never typed"), "{text}");
}

#[test]
fn retire_restore_and_the_views_over_mcp() {
    let env = Env::start();
    let (t, r) = repo("p4c");
    let tp = rollout(t.path(), "cx", "codex-tui", &[SAID, "Actually drop that rule, the report order no longer matters."]);
    session(&env, "cx", &r, &tp);
    let a = env.call_ok(Era::Init, "decision_upsert", promote_args("order", QUOTE), None, Some("cx"));
    let id = a["id"].as_i64().unwrap();
    // retire needs the words and the pair; the pair is stale or missing: refused, still live
    let (err, text) = call(&env, "memory_forget", json!({"topic_key": "order", "retire": true}), "cx");
    assert!(err && text.contains("user_quote"), "{text}");
    let g = json!({"topic_key": "order", "retire": true, "user_quote": "drop that rule", "expected_revision": 3, "expected_state": "active"});
    let (err, text) = call(&env, "memory_forget", g, "cx");
    assert!(err && text.starts_with("conflict: the current revision is 1"), "{text}");
    assert_eq!(pair_of(&text)["current_state"], json!("active"));
    let ok = env.call_ok(Era::Init, "memory_forget", json!({"topic_key": "order", "retire": true, "user_quote": "drop that rule", "expected_revision": 1, "expected_state": "active"}), None, Some("cx"));
    assert_eq!(ok, json!({"retired": id}));
    let v = env.call_ok(Era::Init, "memory_get", json!({"id": id}), None, Some("cx"));
    assert_eq!((&v["state"], &v["standing"], &v["current_revision"], &v["current_state"]), (&json!("retired"), &json!(true), &json!(1), &json!("retired")));
    assert!(v["until"].as_i64().unwrap() > 0);
    // restoring: the pair says retired, the words are the user's own
    let mut back = upsert("order", "Total descending, ties by name.");
    back["user_quote"] = json!(QUOTE);
    back["expected_revision"] = json!(1);
    back["expected_state"] = json!("retired");
    back["standing"] = json!(false);
    let (err, text) = call(&env, "decision_upsert", back.clone(), "cx");
    assert!(err && text.contains("restoration"), "standing: false is no way back: {text}");
    back.as_object_mut().unwrap().remove("standing");
    let r2 = env.call_ok(Era::Init, "decision_upsert", back, None, Some("cx"));
    assert_eq!((&r2["revision"], &r2["standing"], &r2["current_state"]), (&json!(2), &json!(true), &json!("active")));
    assert_eq!(env.db().query_row("SELECT group_concat(kind) FROM (SELECT kind FROM standing_event ORDER BY seq)", [], |r| r.get::<_, String>(0)).unwrap(), "added,retired,restored");
}

#[test]
fn quote_failures_answer_and_log_fixed_codes_only() {
    let env = Env::start();
    let (t, r) = repo("p4d");
    // an exec-originated rollout is a weak source; a rollout of another session is not this one's; a session without a transcript
    let weak = rollout(t.path(), "weak", "codex_exec", &[SAID]);
    let foreign = rollout(t.path(), "other", "codex-tui", &[SAID]);
    session(&env, "weak", &r, &weak);
    session(&env, "frg", &r, &foreign);
    env.hook_ok("session-start", &hreq("codex", "session-start", "none", &r));
    let cases = [("weak", "weak_source", QUOTE), ("frg", "unbound", QUOTE), ("none", "no_transcript", QUOTE), ("weak", "too_short", "tiny"), ("weak", "not_found", "a sentence typed nowhere at all")];
    for (sid, code, quote) in cases {
        let (err, text) = call(&env, "decision_upsert", promote_args(&format!("t-{sid}-{code}"), quote), sid);
        assert!(!err, "a fallback is an answer: {text}");
        let a: Value = serde_json::from_str(&text).unwrap();
        // a weak source is not a quote failure: it says weak_source, the others their own code
        assert_eq!((&a["standing"], &a["reason"]), (&json!(false), &json!(code)), "{sid}");
        assert!(!text.contains(quote), "the answer never echoes the quote: {text}");
    }
    let log = hook_log(&env);
    for code in ["weak_source", "unbound", "no_transcript", "too_short", "not_found"] {
        assert!(log.lines().any(|l| l.ends_with(&format!(" codex quote {code}"))), "{code} in {log}");
    }
    for leak in [QUOTE, "typed nowhere", "report order"] {
        assert!(!log.contains(leak), "the log carries no quote text");
    }
}

#[test]
fn arguments_are_strict_and_refusals_never_echo_what_was_sent() {
    let env = Env::start();
    let (t, r) = repo("p4e");
    let tp = rollout(t.path(), "cx", "codex-tui", &[SAID]);
    session(&env, "cx", &r, &tp);
    let canary = "CANARY-VALUE-7731";
    for extra in ["trust", "approved", "force", "user_approval"] {
        let mut a = upsert("order", "b");
        a[extra] = json!(canary);
        let (err, text) = call(&env, "decision_upsert", a, "cx");
        assert!(err && text.contains("unknown argument") && !text.contains(canary) && !text.contains(extra), "{extra}: {text}");
        let (err, text) = call(&env, "memory_forget", json!({"topic_key": "order", extra: canary}), "cx");
        assert!(err && !text.contains(canary) && !text.contains(extra), "{extra}: {text}");
    }
    // a wrong type or a wrong value of a known field never echoes it either
    for (k, v) in [("standing", json!(canary)), ("user_quote", json!(5)), ("expected_state", json!(canary)), ("expected_revision", json!(canary))] {
        let mut a = upsert("order", "b");
        a[k] = v;
        let (err, text) = call(&env, "decision_upsert", a, "cx");
        assert!(err && !text.contains(canary), "{k}: {text}");
    }
    assert_eq!(env.db().query_row("SELECT count(*) FROM memory", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

/// The admin routes of the CLI over HTTP, as `membaton` calls them.
fn admin(env: &Env, op: &str, body: Value) -> (u16, Value) {
    let auth = format!("Bearer {TOKEN}");
    let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
    let r = membaton::client::request(env.port, "POST", &format!("/admin/memory/{op}"), &headers, body.to_string().as_bytes(), std::time::Duration::from_secs(60)).unwrap();
    (r.status, r.json())
}

#[test]
fn the_cli_cannot_change_or_forget_a_standing_topic_but_lists_it() {
    let env = Env::start();
    let (t, r) = repo("p4f");
    let tp = rollout(t.path(), "cx", "codex-tui", &[SAID]);
    session(&env, "cx", &r, &tp);
    let a = env.call_ok(Era::Init, "decision_upsert", promote_args("order", QUOTE), None, Some("cx"));
    let id = a["id"].as_i64().unwrap();
    let cwd = r.to_string_lossy().into_owned();
    let (s, v) = admin(&env, "decision-add", json!({"cwd": cwd, "topic": "order", "title": "t", "body": "b"}));
    assert!(s >= 400 && v["error"].as_str().unwrap().contains("standing decision"), "{s} {v}");
    let (s, v) = admin(&env, "forget", json!({"cwd": cwd, "id": id}));
    assert!(s >= 400 && v["error"].as_str().unwrap().contains("--purge"), "{s} {v}");
    let (s, v) = admin(&env, "list", json!({"cwd": cwd}));
    assert_eq!((s, v["rows"][0]["id"].as_i64()), (200, Some(id)));
    // nothing changed
    assert_eq!(env.db().query_row("SELECT count(*), max(standing) FROM memory", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).unwrap(), (1, 1));
}

#[test]
fn the_text_limit_of_a_real_typed_source_decides_strong_over_the_wire() {
    // limits.standing_quote_text_max is a file setting: 100 scalars for the whole input
    let env = Env::start_with(json!({"limits": {"standing_quote_text_max": 100}}));
    let (t, r) = repo("p4g");
    let phrase = "the report order is total descending";
    let pad = |n: usize| format!("{phrase}{}", "x".repeat(n - phrase.chars().count()));
    let (at, over) = (pad(100), pad(101));
    let tp = rollout(t.path(), "cx", "codex-tui", &[&at, &over]);
    session(&env, "cx", &r, &tp);
    // both inputs hold the phrase; the newest strong match wins, and with the strong one older than the weak one it still wins
    let a = env.call_ok(Era::Init, "decision_upsert", promote_args("a", phrase), None, Some("cx"));
    assert_eq!(a["standing"], json!(true), "{a}");
    // only the 101-scalar input holds this text: verified but weak
    let tp2 = rollout(t.path(), "cy", "codex-tui", &[&over]);
    session(&env, "cy", &r, &tp2);
    let b = env.call_ok(Era::Init, "decision_upsert", promote_args("b", phrase), None, Some("cy"));
    assert_eq!((&b["standing"], &b["reason"]), (&json!(false), &json!("weak_source")), "{b}");
    // a weak but verified quote still supports changing and retiring a standing topic it did not create
    let mut change = upsert("a", "Total ascending now.");
    change["user_quote"] = json!(phrase);
    change["expected_revision"] = json!(1);
    change["expected_state"] = json!("active");
    let c = env.call_ok(Era::Init, "decision_upsert", change, None, Some("cy"));
    assert_eq!((&c["revision"], &c["standing"]), (&json!(2), &json!(true)), "{c}");
}

/// Table F (plan: "decision write answers including conflicts"): the other conflict, the same event_id with different content, names
/// the topic's current pair as fields after its old words, exactly; and the guarded-write conflict is exactly the old words plus the pair.
#[test]
fn an_event_id_conflict_and_a_revision_conflict_say_their_old_words_exactly_and_the_pair() {
    let env = Env::start();
    let (t, r) = repo("p4e");
    let tp = rollout(t.path(), "cx", "codex-tui", &["unused"]);
    session(&env, "cx", &r, &tp);
    let mut first = upsert("ev-a", "First body.");
    first["event_id"] = json!("ev-1");
    let a = env.call_ok(Era::Init, "decision_upsert", first.clone(), None, Some("cx"));
    assert_eq!((&a["revision"], &a["replayed"]), (&json!(1), &json!(false)));
    const WORDS: &str = "conflict: this event_id was already used with different content";
    // the same topic, other content: the topic's own pair
    let mut other = upsert("ev-a", "Another body.");
    other["event_id"] = json!("ev-1");
    let (err, text) = call(&env, "decision_upsert", other, "cx");
    assert!(err);
    assert_eq!(text, format!(r#"{WORDS} {{"current_revision":1,"current_state":"active"}}"#));
    // another topic that does not exist: revision 0 and none, and no row is made
    let mut elsewhere = upsert("ev-absent", "Whatever.");
    elsewhere["event_id"] = json!("ev-1");
    let (err, text) = call(&env, "decision_upsert", elsewhere, "cx");
    assert!(err);
    assert_eq!(text, format!(r#"{WORDS} {{"current_revision":0,"current_state":"none"}}"#));
    let n: i64 = env.db().query_row("SELECT count(*) FROM memory WHERE topic_key IN ('ev-a', 'ev-absent')", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1, "no row was made by a conflict");
    // the retransmission still gets the first answer
    let again = env.call_ok(Era::Init, "decision_upsert", first, None, Some("cx"));
    assert_eq!((&again["id"], &again["replayed"]), (&a["id"], &json!(true)));
    // a stale expected_revision: the old words exactly, then the pair
    let mut stale = upsert("ev-a", "Third body.");
    stale["expected_revision"] = json!(5);
    let (err, text) = call(&env, "decision_upsert", stale, "cx");
    assert!(err);
    assert_eq!(text, format!(r#"conflict: the current revision is 1; read it and write again {{"current_id":{},"current_revision":1,"current_state":"active"}}"#, a["id"]));
}

fn memory_state(env: &Env) -> String {
    env.db()
        .query_row("SELECT coalesce(group_concat(json_array(id, topic_key, state, revision, standing, expires_ms, decision_retired), ';'), '') FROM (SELECT * FROM memory ORDER BY id)", [], |r| r.get(0))
        .unwrap()
}

fn votes(env: &Env) -> i64 {
    env.db().query_row("SELECT count(*) FROM decision_attest", [], |r| r.get(0)).unwrap()
}

/// 0017 spec 4/A5-01 over the real path (synthetic transcripts bound to sessions, the daemon's own quote check, the writer): a verified
/// source that is not strong - an input one scalar over limits.standing_quote_text_max, or a non-interactive origin - still changes,
/// retires, restores, demotes and forgets a standing topic with the current pair, and neither promotes nor counts as a repeat; the
/// same operations with an unverified quote are refused with a fixed code and change nothing.
#[test]
fn a_verified_weak_source_changes_retires_restores_demotes_and_forgets_but_never_promotes_or_counts() {
    let env = Env::start_with(json!({"limits": {"standing_quote_text_max": 100}}));
    let (t, r) = repo("p4w");
    let phrase = "the report order is total descending";
    let over = format!("{phrase}{}", "x".repeat(101 - phrase.chars().count()));
    session(&env, "cx", &r, &rollout(t.path(), "cx", "codex-tui", &[SAID]));
    session(&env, "cw", &r, &rollout(t.path(), "cw", "codex-tui", &[&over]));
    session(&env, "cn", &r, &rollout(t.path(), "cn", "codex_exec", &[SAID]));
    let ok_state = |text: &str| -> Value { serde_json::from_str(text).unwrap_or_else(|_| panic!("an answer, not an error")) };
    let with = |mut a: Value, rev: i64, state: &str| {
        a["user_quote"] = json!(phrase);
        a["expected_revision"] = json!(rev);
        a["expected_state"] = json!(state);
        a
    };
    for weak in ["cw", "cn"] {
        // a standing topic made by the strong source; a second one to be forgotten
        let (a, b) = (format!("{weak}-a"), format!("{weak}-b"));
        for topic in [&a, &b] {
            let made = env.call_ok(Era::Init, "decision_upsert", promote_args(topic, phrase), None, Some("cx"));
            assert_eq!(made["standing"], json!(true), "{topic}: {made}");
        }
        // the weak source itself neither promotes nor counts: an ordinary note with its reason, and no vote
        let before_votes = votes(&env);
        let plain = env.call_ok(Era::Init, "decision_upsert", promote_args(&format!("{weak}-plain"), phrase), None, Some(weak));
        assert_eq!((&plain["standing"], &plain["reason"]), (&json!(false), &json!("weak_source")), "{plain}");
        let mut again = upsert(&format!("{weak}-plain"), "Total descending, ties by name.");
        again["user_quote"] = json!(phrase);
        env.call_ok(Era::Init, "decision_upsert", again, None, Some(weak));
        assert_eq!(votes(&env), before_votes, "a weak source adds no repeat evidence");
        // unverified words: every protected operation is refused with the fixed code, nothing changes
        let state_before = memory_state(&env);
        let bad = |mut a: Value| {
            a["user_quote"] = json!("this was never typed anywhere at all");
            a
        };
        let edit = |topic: &str| upsert(topic, "Another body.");
        let mut demote = edit(&a);
        demote["standing"] = json!(false);
        let attempts: [(&str, Value); 4] = [
            ("decision_upsert", bad(with(edit(&a), 1, "active"))),
            ("decision_upsert", bad(with(demote, 1, "active"))),
            ("memory_forget", bad(with(json!({"topic_key": a, "retire": true}), 1, "active"))),
            ("memory_forget", bad(with(json!({"topic_key": b}), 1, "active"))),
        ];
        for (tool, args) in attempts {
            let (err, text) = call(&env, tool, args, weak);
            assert!(err && text.contains("not_found") && !text.contains("never typed"), "{tool}: {text}");
            assert_eq!(memory_state(&env), state_before, "{tool}: unchanged");
        }
        // change, retire, restore, demote: the weak words and the right pair each time
        let c = env.call_ok(Era::Init, "decision_upsert", with(edit(&a), 1, "active"), None, Some(weak));
        assert_eq!((&c["revision"], &c["standing"], &c["current_state"], &c["expires_ms"]), (&json!(2), &json!(true), &json!("active"), &json!(END_OF_YEAR_9999)), "{weak} change: {c}");
        let (err, text) = call(&env, "memory_forget", with(json!({"topic_key": a, "retire": true}), 2, "active"), weak);
        assert!(!err, "{weak} retire: {text}");
        let id2 = ok_state(&text)["retired"].as_i64().unwrap();
        assert_eq!(env.db().query_row("SELECT state || decision_retired FROM memory WHERE id=?1", [id2], |r| r.get::<_, String>(0)).unwrap(), "superseded1");
        // a restoration with unverified words is refused as well, and the topic stays retired
        let state_retired = memory_state(&env);
        let mut nope = with(edit(&a), 2, "retired");
        nope["user_quote"] = json!("this was never typed anywhere at all");
        let (err, text) = call(&env, "decision_upsert", nope, weak);
        assert!(err && text.contains("not_found") && !text.contains("never typed"), "{weak} restore with unverified words: {text}");
        assert_eq!(memory_state(&env), state_retired);
        let back = env.call_ok(Era::Init, "decision_upsert", with(edit(&a), 2, "retired"), None, Some(weak));
        assert_eq!((&back["revision"], &back["standing"], &back["current_state"]), (&json!(3), &json!(true), &json!("active")), "{weak} restore: {back}");
        let mut demote = edit(&a);
        demote["standing"] = json!(false);
        let low = env.call_ok(Era::Init, "decision_upsert", with(demote, 3, "active"), None, Some(weak));
        assert_eq!((&low["revision"], &low["standing"]), (&json!(4), &json!(false)), "{weak} demote: {low}");
        // forget of a standing chain with the words and the pair
        let (err, text) = call(&env, "memory_forget", with(json!({"topic_key": b}), 1, "active"), weak);
        assert!(!err, "{weak} forget: {text}");
        assert_eq!(env.db().query_row("SELECT group_concat(state) FROM memory WHERE topic_key=?1", [&b], |r| r.get::<_, String>(0)).unwrap(), "forgotten");
    }
}

// ---- 0036 (U247): a chosen answer of the question tool, over the daemon ----

#[test]
fn w36_a_chosen_answer_verifies_but_never_makes_or_restores_a_standing_decision() {
    use crate::evidence::{answered, asked, question, queued};
    let env = Env::start();
    let (t, r) = repo("w36a");
    const SIZE: &str = "Sort the archive by the file size";
    const TIES: &str = "Break ties by the name column";
    const OWN: &str = "Always sort by the creation date first";
    let first = vec![question("How should ties break?", &[TIES, "Keep the input order"], false), question("Which date counts?", &["The newest one"], false)];
    let second = vec![question("How is the archive sorted?", &[SIZE, "By name"], false)];
    // the same words as the option chosen later, typed first from a source that is weak
    let mut typed = queued("cl", json!(SIZE));
    typed["entrypoint"] = json!("sdk-cli");
    let records = [
        typed,
        asked("cl", "toolu_1", &first),
        answered("cl", "toolu_1", &first, json!({"How should ties break?": TIES, "Which date counts?": OWN})),
        asked("cl", "toolu_2", &second),
        answered("cl", "toolu_2", &second, json!({"How is the archive sorted?": SIZE})),
    ];
    let tp = t.path().join("cl.jsonl");
    std::fs::write(&tp, records.map(|r| format!("{r}\n")).concat()).unwrap();
    let p = Fake::start();
    let mut b = claude_start("cl", &r, &p);
    b["transcript_path"] = json!(tp.to_string_lossy());
    env.hook_ok("session-start", &b);
    let pair = p.pair();
    let raw = |tool: &str, args: Value| env.call(Era::Init, tool, args, Some(&pair), None);
    let ok = |tool: &str, args: Value| env.call_ok(Era::Init, tool, args, Some(&pair), None);
    let with_pair = |topic: &str, quote: &str, rev: i64, state: &str| {
        let mut a = upsert(topic, "Total descending, ties by name.");
        a["user_quote"] = json!(quote);
        a["expected_revision"] = json!(rev);
        a["expected_state"] = json!(state);
        a
    };
    let events = || env.db().query_row("SELECT coalesce(group_concat(kind), '') FROM (SELECT kind FROM standing_event ORDER BY seq)", [], |r| r.get::<_, String>(0)).unwrap();

    // it makes nothing standing
    let a = ok("decision_upsert", promote_args("ties", TIES));
    assert_eq!((&a["standing"], &a["reason"]), (&json!(false), &json!("weak_source")), "{a}");
    let mut pref = upsert("pref", "Ties by name.");
    pref["kind"] = json!("preference");
    pref["user_quote"] = json!(TIES);
    let (err, text) = raw("decision_upsert", pref);
    assert!(err && text.contains("weak_source"), "{text}");
    // it verifies an ordinary item
    let note = upsert("note", "A note about ties.");
    let n = ok("decision_upsert", note.clone());
    let mut confirmed = note;
    confirmed["user_quote"] = json!(TIES);
    let c = ok("decision_upsert", confirmed);
    let g = ok("memory_get", json!({"id": c["id"]}));
    assert_eq!(g["verification"], json!("confirmed"), "{n} {c} {g}");

    // the user's own text in an answer makes one standing
    let a = ok("decision_upsert", promote_args("order", OWN));
    assert_eq!(a["standing"], json!(true), "{a}");
    let id = a["id"].as_i64().unwrap();
    // and a chosen answer changes, demotes and retires it, with the pair
    let mut change = with_pair("order", TIES, 1, "active");
    change["body"] = json!("Total ascending now.");
    let c = ok("decision_upsert", change);
    assert_eq!((&c["revision"], &c["standing"]), (&json!(2), &json!(true)), "{c}");
    let demoted = ok("decision_upsert", promote_args("demote", OWN));
    assert_eq!(demoted["standing"], json!(true), "{demoted}");
    let mut plain = with_pair("demote", TIES, 1, "active");
    plain["standing"] = json!(false);
    let d = ok("decision_upsert", plain);
    assert_eq!(d["standing"], json!(false), "{d}");
    let gone = ok("memory_forget", json!({"topic_key": "order", "retire": true, "user_quote": TIES, "expected_revision": 2, "expected_state": "active"}));
    assert!(gone["retired"].as_i64().is_some(), "{gone}");

    // but it restores nothing, as a decision or as a preference
    let before = events();
    for kind in ["decision", "preference"] {
        let mut back = with_pair("order", TIES, 2, "retired");
        back["kind"] = json!(kind);
        let (err, text) = raw("decision_upsert", back);
        assert!(err && text.contains("weak_source") && text.contains("chosen option") && text.contains("typed"), "{kind}: {text}");
        assert!(!text.contains("was not verified"), "{kind}: the quote is verified: {text}");
    }
    let v = ok("memory_get", json!({"id": gone["retired"]}));
    assert_eq!((&v["state"], &v["current_state"], events()), (&json!("retired"), &json!("retired"), before.clone()), "{v} {id}");
    // words the user typed restore, and so do words that also stand in an older weak typed message
    let back = ok("decision_upsert", with_pair("order", SIZE, 2, "retired"));
    assert_eq!((&back["standing"], &back["revision"]), (&json!(true), &json!(3)), "{back}");
    ok("memory_forget", json!({"topic_key": "order", "retire": true, "user_quote": TIES, "expected_revision": 3, "expected_state": "active"}));
    let back = ok("decision_upsert", with_pair("order", OWN, 3, "retired"));
    assert_eq!(back["standing"], json!(true), "{back}");
    assert_eq!(events(), format!("{before},restored,retired,restored"));
}
