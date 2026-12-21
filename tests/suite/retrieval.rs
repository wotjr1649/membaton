//! 0017 P8f (U124): retrieval through the served MCP path, both protocol eras and both synthetic hosts: ranking before the page is cut, the one result
//! look-ahead (`more`), scope, corrections and deletion between calls. Checkpoints in these tests are old rows seeded into the database (0028: no tool writes one;
//! the selected-task rank went with the tasks).
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::*;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const ERAS: [Era; 2] = [Era::Init, Era::Discover];

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

/// A registered session of each host in `r`: how a call names it (the Claude header, the Codex `_meta` session id).
struct Who {
    header: Option<String>,
    session: Option<String>,
    id: String,
}

fn hosts(env: &Env, r: &Path, fake: &Fake) -> Vec<Who> {
    env.hook_ok("session-start", &hreq("codex", "session-start", "cx", r));
    env.hook_ok("session-start", &claude_start("cl", r, fake));
    vec![
        Who { header: None, session: Some("cx".into()), id: "cx".into() },
        Who { header: Some(fake.pair()), session: None, id: "cl".into() },
    ]
}

fn call(env: &Env, era: Era, w: &Who, tool: &str, args: Value) -> Value {
    env.call_ok(era, tool, args, w.header.as_deref(), w.session.as_deref())
}

fn ids(v: &Value) -> Vec<i64> {
    v.as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect()
}

fn decision(env: &Env, era: Era, w: &Who, topic: &str, title: &str) -> i64 {
    decision_with(env, era, w, topic, title, "")
}

fn decision_with(env: &Env, era: Era, w: &Who, topic: &str, title: &str, body: &str) -> i64 {
    call(env, era, w, "decision_upsert", json!({"topic_key": topic, "title": title, "body": body}))["id"].as_i64().unwrap()
}

/// A checkpoint row of the retired writer in the worktree of the registered session `sid`, written straight into the database at the real clock (0028 left
/// the old rows in place and no tool writes one any more; recall, get and search still read them). Returns its id.
fn legacy(env: &Env, sid: &str, host: &str, goal: &str, open: &[&str], why: &str) -> i64 {
    let c = env.db();
    let (project, worktree): (String, String) = c.query_row("SELECT project_id, worktree_id FROM session WHERE session_id = ?1", [sid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let w = membaton::auth::now_ms();
    Legacy { project: &project, worktree: &worktree, host, open, why, expires_ms: Some(w + 30 * D), ..Legacy::new(sid, goal, &[]) }.seed(&c, w)
}

fn host_of(w: &Who) -> &'static str {
    if w.header.is_some() { "claude" } else { "codex" }
}

const LONG: &str = "a long note about the worker pool and its startup where the cache layer is used in many places and more words follow";

#[test]
fn recall_says_more_only_when_another_eligible_result_exists_and_never_displaces_a_result() {
    let env = Env::start();
    let (_t, r) = repo("p8f-more");
    let fake = Fake::start();
    let who = hosts(&env, &r, &fake);
    for (era, w) in ERAS.into_iter().flat_map(|e| who.iter().map(move |w| (e, w))) {
        let tag = format!("{era:?}{}", w.id);
        let ids3: Vec<i64> = (0..3).map(|i| decision(&env, era, w, &format!("{tag}-t{i}"), &format!("{tag} needle {i}"))).collect();
        let q = |extra: Value| {
            let mut a = json!({"query": format!("{tag} needle")});
            a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            call(&env, era, w, "memory_recall", a)
        };
        let two = q(json!({"limit": 2}));
        assert_eq!(two.as_array().unwrap().len(), 2, "the marker is no extra result: {two}");
        assert!(two[0].get("more").is_none() && two[1]["more"] == json!(true), "{two}");
        assert!(ids(&two).iter().all(|i| ids3.contains(i)));
        for limit in [3, 10] {
            let all = q(json!({"limit": limit}));
            assert_eq!(all.as_array().unwrap().len(), 3);
            assert!(all.as_array().unwrap().iter().all(|i| i.get("more").is_none()), "nothing is left: {all}");
        }
        // an extra row that is not eligible is neither shown nor counted: another project, a forgotten row, a kind that is filtered out
        let db = env.db();
        insert_decision(&db, "another-project", 9_000_000 + ids3[0], &format!("o{tag}"), &format!("{tag} needle other project"), "", i64::MAX);
        legacy(&env, &w.id, host_of(w), &format!("{tag} needle checkpoint"), &[], "");
        let dec = q(json!({"limit": 3, "kinds": ["decision"]}));
        assert!(dec.as_array().unwrap().iter().all(|i| i.get("more").is_none()), "{dec}");
        let plan = call(&env, era, w, "memory_forget", json!({"topic_key": format!("{tag}-t0")}));
        if let Some(token) = plan.get("confirm") {
            call(&env, era, w, "memory_forget", json!({"topic_key": format!("{tag}-t0"), "confirm": token}));
        }
        let rest = q(json!({"limit": 2, "kinds": ["decision"]}));
        assert_eq!(rest.as_array().unwrap().len(), 2);
        assert!(rest.as_array().unwrap().iter().all(|i| i.get("more").is_none()), "the forgotten row is no extra result: {rest}");
        // a query-free listing looks one ahead too
        let listed = call(&env, era, w, "memory_recall", json!({"limit": 1}));
        assert_eq!(listed[0]["more"], json!(true), "{listed}");
    }
}

#[test]
fn an_exact_identifier_is_ranked_before_the_page_is_cut_and_scope_never_widens() {
    let env = Env::start();
    let (t, r) = repo("p8f-rank");
    let fake = Fake::start();
    let who = hosts(&env, &r, &fake);
    let linked = t.path().join("linked");
    git(&r, &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "wt2"]);
    env.hook_ok("session-start", &hreq("codex", "session-start", "other", &linked));
    for (n, (era, w)) in ERAS.into_iter().flat_map(|e| who.iter().map(move |w| (e, w))).enumerate() {
        let tag = format!("k{n}");
        for i in 0..6 {
            decision(&env, era, w, &format!("{tag}-d{i}"), &format!("get user {tag} {i}"));
        }
        let longer = decision_with(&env, era, w, &format!("{tag}-l"), &format!("getUserName {tag}"), LONG);
        let target = decision_with(&env, era, w, &format!("{tag}-x"), &format!("getUser {tag}"), LONG);
        for q in ["getUser".to_string(), format!("getUser를 {tag}")] {
            let hits = call(&env, era, w, "memory_recall", json!({"query": q, "limit": 2}));
            assert_eq!(ids(&hits)[0], target, "{q}: {hits}");
            assert_ne!(ids(&hits).get(1), Some(&longer), "{q}: a longer identifier is no exact match");
        }
        // the only exact match is in another worktree: a worktree-scoped call neither returns it nor broadens
        let other = legacy(&env, "other", "codex", &format!("exactonly{tag} getExactOnly{tag}"), &[], "");
        let scoped = call(&env, era, w, "memory_recall", json!({"query": format!("getExactOnly{tag}"), "scope": "worktree"}));
        assert!(!ids(&scoped).contains(&other) && ids(&scoped).is_empty(), "{scoped}");
        let wide = call(&env, era, w, "memory_recall", json!({"query": format!("getExactOnly{tag}")}));
        assert_eq!(ids(&wide), [other]);
        // the target is corrected, then forgotten between two calls: the old text and the forgotten row never come back
        call(&env, era, w, "decision_upsert", json!({"topic_key": format!("{tag}-x"), "title": format!("renamedThing {tag}"), "body": LONG, "expected_revision": 1}));
        let after = call(&env, era, w, "memory_recall", json!({"query": "getUser", "limit": 10}));
        assert!(!ids(&after).contains(&target), "a corrected decision's old revision is not returned: {after}");
        let renamed = call(&env, era, w, "memory_recall", json!({"query": format!("renamedThing {tag}")}));
        assert_eq!(renamed.as_array().unwrap().len(), 1, "{renamed}");
        let mut plan = call(&env, era, w, "memory_forget", json!({"topic_key": format!("{tag}-x")}));
        if let Some(token) = plan.get("confirm") {
            plan = call(&env, era, w, "memory_forget", json!({"topic_key": format!("{tag}-x"), "confirm": token}));
        }
        assert!(plan["forgotten"].as_array().is_some_and(|f| !f.is_empty()), "{plan}");
        let gone = call(&env, era, w, "memory_recall", json!({"query": format!("renamedThing {tag}")}));
        // the words still reach the decoys through the OR retry, as before, but never the forgotten rows
        let forgotten: Vec<i64> = serde_json::from_value(plan["forgotten"].clone()).unwrap_or_default();
        assert!(ids(&gone).iter().all(|i| !forgotten.contains(i) && *i != target), "{gone}");
    }
}

fn sorted(v: &Value) -> Vec<i64> {
    let mut i = ids(v);
    i.sort();
    i
}

fn set<const N: usize>(mut v: [i64; N]) -> Vec<i64> {
    v.sort();
    v.to_vec()
}

/// 0017 P8n (U185): a query that is one clear code name or path returns only rows holding it as a whole token (title, body or a checkpoint's plain
/// fields), `[]` on a miss, `more` only for a further exact row, never a near match; the spaced query and every other form stay ordinary.
#[test]
fn a_single_identifier_recalls_only_exact_rows_and_every_other_query_stays_ordinary() {
    let env = Env::start();
    let (t, r) = repo("p8n-exact");
    let fake = Fake::start();
    let who = hosts(&env, &r, &fake);
    let linked = t.path().join("linked");
    git(&r, &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "wt2"]);
    env.hook_ok("session-start", &hreq("codex", "session-start", "other", &linked));
    let other = Who { header: None, session: Some("other".into()), id: "other".into() };
    for (n, (era, w)) in ERAS.into_iter().flat_map(|e| who.iter().map(move |w| (e, w))).enumerate() {
        let recall = |q: &str, extra: Value| -> Value {
            let mut a = json!({"query": q, "limit": 10});
            a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            call(&env, era, w, "memory_recall", a)
        };
        let dec = |topic: &str, title: &str, body: &str| decision_with(&env, era, w, &format!("n{n}-{topic}"), title, body);
        // a letter tag, not a digit: a digit stays inside the word (`item0Name`), a letter does not (`item`, `name`)
        let tag = ["Alpha", "Beta", "Gamma", "Delta"][n];
        let (id, miss, path, only) = (format!("load{tag}Item"), format!("save{tag}Thing"), format!("src/lib{}/mod.rs", tag.to_lowercase()), format!("scoped{tag}Only"));
        let lower = tag.to_lowercase();
        // exact: a title, a body next to a Korean particle, a checkpoint's plain field
        let a = dec("a", &format!("{id} first"), "");
        let b = dec("b", &format!("note {n}"), &format!("see {id}를 and more"));
        let c = legacy(&env, &w.id, host_of(w), &format!("handoff n{n}"), &[&format!("finish {id}")], "");
        // near: a longer name, a prefixed name, a member access, the spaced words
        let near = [dec("l", &format!("{id}Name longer"), ""), dec("p", &format!("my_{id} prefix"), ""), dec("m", "call", &format!("api.{id}() later")), dec("s", &format!("load {lower} item spaced"), "")];
        let exact = set([a, b, c]);
        let got = recall(&id, json!({}));
        assert_eq!(sorted(&got), exact, "{got}");
        assert!(got.as_array().unwrap().iter().all(|i| i.get("more").is_none()), "decoys past the exact rows are no `more`: {got}");
        for q in [format!("{id}를"), format!(" {id}에서는 ")] {
            assert_eq!(sorted(&recall(&q, json!({}))), exact, "{q}");
        }
        assert_eq!(sorted(&recall(&id, json!({"kinds": ["decision"]}))), set([a, b]));
        assert_eq!(sorted(&recall(&id, json!({"kinds": ["checkpoint"]}))), [c]);
        let two = recall(&id, json!({"limit": 2}));
        assert_eq!(two.as_array().unwrap().len(), 2, "{two}");
        assert!(two[0].get("more").is_none() && two[1]["more"] == json!(true), "a further exact row sets `more`: {two}");
        assert!(ids(&two).iter().all(|i| exact.contains(i)));
        assert!(recall(&id, json!({"limit": 3})).as_array().unwrap().iter().all(|i| i.get("more").is_none()));
        // a miss: only near rows exist, so nothing at all (no retry with the spaced words), while the spaced query is ordinary and finds them
        let (l, s) = (dec("tl", &format!("{miss}Name longer"), ""), dec("ts", &format!("save {lower} thing spaced"), ""));
        assert_eq!(recall(&miss, json!({})), json!([]));
        assert_eq!(recall(&format!("{miss}를"), json!({})), json!([]));
        let spaced = ids(&recall(&format!("save {lower} thing"), json!({})));
        assert!(spaced.contains(&s) && spaced.contains(&l), "{spaced:?}");
        let spaced = ids(&recall(&format!("load {lower} item"), json!({})));
        assert!(near.iter().all(|i| spaced.contains(i)) && spaced.contains(&a), "{spaced:?}");
        // several identifiers are ordinary: AND, then the OR retry reaches the near rows
        assert!(ids(&recall(&format!("{id} {miss}"), json!({}))).contains(&s));
        // scope: the exact row is in another worktree, a near row is visible; a worktree-scoped call returns nothing and never broadens
        let oc = legacy(&env, &other.id, "codex", &format!("handoff other{n}"), &[&format!("see {only}")], "");
        dec("os", &format!("scoped {lower} only spaced"), "");
        assert_eq!(recall(&only, json!({"scope": "worktree"})), json!([]));
        assert_eq!(ids(&recall(&only, json!({}))), [oc]);
        // a path matches whole (the basename alone or a longer path does not), also with a particle
        let p = dec("path", "edit", &format!("see {path} today"));
        dec("bak", "backup", &format!("{path}.bak and src lib{lower} mod rs"));
        assert_eq!(ids(&recall(&path, json!({}))), [p]);
        assert_eq!(ids(&recall(&format!("{path}에서"), json!({}))), [p]);
        assert_eq!(recall("mod.rs", json!({})), json!([]));
        // ordinary forms: a bare letter-digit label, a U143 technology name (also with a particle) and its Korean spelling
        let v2 = dec("v2", &format!("call api.v2 n{n}"), "");
        assert!(ids(&recall("v2", json!({}))).contains(&v2));
        let (gh, js) = (dec("gh", &format!("깃허브 설정 {n}"), ""), dec("js", &format!("자바스크립트 설정 {n}"), ""));
        for (q, want) in [("GitHub", gh), ("GitHub를", gh), ("깃허브", gh), ("JavaScript", js), ("JavaScript에서는", js)] {
            assert!(ids(&recall(q, json!({}))).contains(&want), "{q}");
        }
        // a correction replaces the old revision, a correction without the name retires it, a deleted row is gone, between calls
        let a2 = call(&env, era, w, "decision_upsert", json!({"topic_key": format!("n{n}-a"), "title": format!("{id} corrected"), "body": "", "expected_revision": 1}))["id"].as_i64().unwrap();
        assert_eq!(sorted(&recall(&id, json!({}))), set([a2, b, c]));
        let mut plan = call(&env, era, w, "memory_forget", json!({"topic_key": format!("n{n}-b")}));
        if let Some(token) = plan.get("confirm") {
            plan = call(&env, era, w, "memory_forget", json!({"topic_key": format!("n{n}-b"), "confirm": token}));
        }
        assert!(plan["forgotten"].as_array().is_some_and(|f| !f.is_empty()), "{plan}");
        assert_eq!(sorted(&recall(&id, json!({}))), set([a2, c]));
        call(&env, era, w, "decision_upsert", json!({"topic_key": format!("n{n}-a"), "title": format!("renamed{n}"), "body": "", "expected_revision": 2}));
        assert_eq!(ids(&recall(&id, json!({}))), [c]);
    }
}

/// 0017 P8o (U186): for a single identifier query, a preview whose title and first 199 scalars do not show the whole token shows the 200 scalars around
/// its first whole match in the body (original spelling, `…` at each cut end), for both kinds; every other preview stays the first 199 scalars and `…`.
#[test]
fn a_single_identifier_preview_shows_the_first_whole_match_the_prefix_hides() {
    fn flat(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    fn prefix(s: &str) -> String {
        flat(s).chars().take(199).chain(['…']).collect()
    }
    /// The 200 scalars centred on chars `from..to` of the flattened text: a leading mark always, a trailing one when text follows.
    fn excerpt(s: &str, from: usize, to: usize) -> String {
        let c: Vec<char> = flat(s).chars().collect();
        let a = from - 198usize.saturating_sub(to - from) / 2;
        let tail = a + 199 < c.len();
        format!("…{}{}", c[a..if tail { a + 198 } else { c.len() }].iter().collect::<String>(), if tail { "…" } else { "" })
    }
    let ab = |k: usize| "ab ".repeat(k);
    let env = Env::start();
    let (_t, r) = repo("p8o-preview");
    let fake = Fake::start();
    let who = hosts(&env, &r, &fake);
    for (n, (era, w)) in ERAS.into_iter().flat_map(|e| who.iter().map(move |w| (e, w))).enumerate() {
        let preview = |q: &str, id: i64| -> String {
            let got = call(&env, era, w, "memory_recall", json!({"query": q, "limit": 10}));
            got.as_array().unwrap().iter().find(|i| i["id"] == id).unwrap_or_else(|| panic!("{q}: {got}"))["preview"].as_str().unwrap().to_string()
        };
        let dec = |topic: &str, title: &str, body: &str| decision_with(&env, era, w, &format!("n{n}-{topic}"), title, body);
        // a late match in the middle: the spelling of the text, not the query's, a trailing mark, and the same with a particle on the query
        let id = format!("late_one_{n}");
        let spelled = id.to_uppercase();
        let body = format!("{}{spelled} {}", ab(100), "cd ".repeat(100));
        let d = dec("one", "note one", &body);
        let want = excerpt(&body, 300, 300 + id.len());
        assert_eq!(preview(&id, d), want);
        assert!(want.starts_with('…') && want.ends_with('…') && want.contains(&spelled) && want.chars().count() == 200, "{want}");
        assert_eq!(preview(&format!("{id}를"), d), want);
        // the spaced words are an ordinary query: the plain prefix
        assert_eq!(preview("late one", d), prefix(&body));
        // a name of 199 scalars at the very end fits with the leading mark only; of 198 with both; with text after it, 199 does not fit
        for (k, tailed) in [(199, false), (198, true), (199, true)] {
            let id = format!("l{}_{n}", "a".repeat(k - 3));
            let body = format!("{}{id}{}", ab(100), if tailed { " x" } else { "" });
            let d = dec(&format!("long{k}{tailed}"), "note long", &body);
            assert_eq!(id.len(), k);
            let want = if k == 199 && tailed { prefix(&body) } else { excerpt(&body, 300, 300 + k) };
            assert_eq!(preview(&id, d), want, "{k} {tailed}");
            assert!(want.chars().count() == 200 || !tailed, "{want}");
        }
        // a match at the very end of the body: only the leading mark
        let id = format!("late_end_{n}");
        let body = format!("{}{id}", ab(100));
        let d = dec("end", "note end", &body);
        let want = excerpt(&body, 300, 300 + id.len());
        assert_eq!(preview(&id, d), want);
        assert!(want.starts_with('…') && want.ends_with(&id) && want.chars().count() < 200, "{want}");
        // a name in the title, or whole inside the first 199 scalars, or ending exactly at the 199th: the plain prefix
        let id = format!("title_hit_{n}");
        let body = format!("{}{id}", ab(100));
        let d = dec("title", &format!("see {id}"), &body);
        assert_eq!(preview(&id, d), prefix(&body));
        let id = format!("early_{n}");
        let body = format!("see {id} {}", ab(100));
        let d = dec("early", "note early", &body);
        assert_eq!(preview(&id, d), prefix(&body));
        let id = format!("endcut_ab{n}");
        let body = format!("{}{id} {}", ab(63), ab(40));
        let d = dec("cut", "note cut", &body);
        assert_eq!(preview(&id, d), prefix(&body));
        assert!(prefix(&body).ends_with(&format!("{id}…")));
        // a whole token that crosses the cut is shown whole
        let id = format!("straddle_{n}");
        let body = format!("{}{id} {}", ab(64), ab(60));
        let d = dec("straddle", "note straddle", &body);
        assert_eq!(preview(&id, d), excerpt(&body, 192, 192 + id.len()));
        // a longer name that only looks whole at the cut (the 199th scalar) is not a match: the later whole one is shown
        let id = format!("endcut_cd{n}");
        let body = format!("{}{id}X later {}{id}", ab(63), ab(40));
        let d = dec("partial", "note partial", &body);
        let want = excerpt(&body, 327, 337);
        assert_eq!(preview(&id, d), want);
        assert_ne!(want, prefix(&body));
        // Korean: the particle after the name stays in the excerpt
        let id = format!("ko_case_{n}");
        let body = format!("{}{id}를 이후 {}", "한글 ".repeat(100), "한글 ".repeat(50));
        let d = dec("ko", "한국어 노트", &body);
        let want = excerpt(&body, 300, 300 + id.len());
        assert_eq!(preview(&id, d), want);
        assert!(want.contains(&format!("{id}를 이후")) && want.chars().count() == 200, "{want}");
        // a decomposed accent sent in is stored composed (NFC, `café` is 4 scalars), so the stored text carries back one to one: the excerpt of the stored text
        let id = format!("late_nfc_{n}");
        let sent = format!("{}cafe\u{301} {id}", ab(100));
        let d = dec("nfc", "note nfc", &sent);
        let stored = format!("{}caf\u{e9} {id}", ab(100));
        let want = excerpt(&stored, 305, 305 + id.len());
        assert_eq!(preview(&id, d), want);
        assert!(want.contains(&format!("caf\u{e9} {id}")) && !want.contains('\u{301}'), "{want}");
        // a char whose lowercase is longer (`İ` lowercases to two scalars, and NFC keeps it) breaks the carry back before the match: the plain prefix stays
        let id = format!("late_dot_{n}");
        let body = format!("{}İ {id}", ab(100));
        let d = dec("dot", "note dot", &body);
        assert_eq!(preview(&id, d), prefix(&body));
        assert!(!prefix(&body).contains(&id));
        // a checkpoint: the plain fields, the goal is its title
        let id = format!("late_cp_{n}");
        let why = format!("{}{id} done", ab(80));
        let c = legacy(&env, &w.id, host_of(w), &format!("handoff p8o{n}"), &[], &why);
        let want = excerpt(&why, 240, 240 + id.len());
        assert_eq!(preview(&id, c), want);
        assert!(want.ends_with(" done") && want.starts_with('…'));
    }
}
