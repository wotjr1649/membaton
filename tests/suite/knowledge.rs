//! 0034 knowledge items over the MCP tools and the CLI routes of a real daemon (synthetic transcripts, a test home, a free port): items of
//! every kind, the write order, verification and lifetime, anchors and forget. The migration is in \`db.rs\`, the evaluations in \`eval.rs\`.
// MEMBATON_TEST_HOME and --home work only in debug builds; a release build would use the real home.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::*;
use common::*;
use membaton::anchor::{self, Cite};
use membaton::core::Core;
use membaton::hook::HookRequest;
use membaton::mcp::memory_recall_call;
use membaton::policy::{Intent, ItemInput, Origin, Trust};
use membaton::scope::Host;
use membaton::settings::Settings;
use membaton::{exclusion, handoff, policy, proc};
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const D: i64 = policy::DAY;
pub(crate) const SAID: &str = "From now on the report order is total descending.";
pub(crate) const QUOTE: &str = "the report order is total descending";

pub(crate) struct Who {
    header: Option<String>,
    session: Option<String>,
}

pub(crate) struct Bed {
    pub(crate) env: Env,
    _t: TempDir,
    pub(crate) repo: PathBuf,
    fakes: Vec<Fake>,
}

impl Bed {
    pub(crate) fn new(tag: &str) -> Bed {
        let t = TempDir::new(tag);
        let repo = t.path().join("repo");
        new_repo(&repo);
        Bed { env: Env::start(), _t: t, repo, fakes: Vec::new() }
    }

    pub(crate) fn cwd(&self) -> String {
        self.repo.to_string_lossy().into_owned()
    }

    /// A Codex session whose transcript holds the user's words \`SAID\`.
    pub(crate) fn codex(&self, sid: &str) -> Who {
        let tp = self.repo.parent().unwrap().join(format!("{sid}.jsonl"));
        let mut f = std::fs::File::create(&tp).unwrap();
        writeln!(f, "{}", json!({"type": "session_meta", "payload": {"id": sid, "originator": "codex-tui"}})).unwrap();
        let item = json!({"type": "UserMessage", "content": [{"type": "text", "text": SAID}]});
        writeln!(f, "{}", json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}})).unwrap();
        let mut b = hreq("codex", "session-start", sid, &self.repo);
        b["transcript_path"] = json!(tp.to_string_lossy());
        self.env.hook_ok("session-start", &b);
        // a later write is recorded strictly after this session began
        std::thread::sleep(Duration::from_millis(20));
        Who { header: None, session: Some(sid.into()) }
    }

    pub(crate) fn claude(&mut self, sid: &str) -> Who {
        let p = Fake::start();
        self.env.hook_ok("session-start", &claude_start(sid, &self.repo, &p));
        std::thread::sleep(Duration::from_millis(20));
        let header = Some(p.pair());
        self.fakes.push(p);
        Who { header, session: None }
    }

    pub(crate) fn raw(&self, w: &Who, tool: &str, args: Value) -> (bool, String) {
        self.env.call(Era::Init, tool, args, w.header.as_deref(), w.session.as_deref())
    }

    pub(crate) fn call(&self, w: &Who, tool: &str, args: Value) -> Value {
        // a session that started before the work began is on none yet (0051 spec 4): it reads first, which binds it
        if tool == "handoff_edit" {
            let (err, text) = self.raw(w, tool, args.clone());
            if !err {
                return serde_json::from_str(&text).unwrap();
            }
            assert!(text.starts_with("this session is on no work"), "{tool}: {text}");
            self.env.call_ok(Era::Init, tool, json!({}), w.header.as_deref(), w.session.as_deref());
        }
        self.env.call_ok(Era::Init, tool, args, w.header.as_deref(), w.session.as_deref())
    }

    pub(crate) fn write(&self, w: &Who, args: Value) -> Value {
        self.call(w, "decision_upsert", args)
    }

    pub(crate) fn refused(&self, w: &Who, args: Value) -> String {
        let (err, text) = self.raw(w, "decision_upsert", args);
        assert!(err, "expected a refusal: {text}");
        text
    }

    pub(crate) fn get(&self, w: &Who, id: i64) -> Value {
        self.call(w, "memory_get", json!({"id": id}))
    }

    pub(crate) fn admin(&self, op: &str, mut body: Value) -> (u16, Value) {
        body["cwd"] = json!(self.cwd());
        let auth = format!("Bearer {TOKEN}");
        let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
        let r = membaton::client::request(self.env.port, "POST", &format!("/admin/memory/{op}"), &headers, body.to_string().as_bytes(), Duration::from_secs(60)).unwrap();
        (r.status, r.json())
    }

    pub(crate) fn cli(&self, op: &str, body: Value) -> Value {
        let (s, v) = self.admin(op, body);
        assert_eq!(s, 200, "{op}: {v}");
        v
    }

    pub(crate) fn int(&self, sql: &str) -> i64 {
        count(&self.env.db(), sql)
    }

    pub(crate) fn row(&self, id: i64) -> (String, i64, i64, i64) {
        self.env.db().query_row("SELECT state, revision, verified_ms, expires_ms FROM memory WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap()
    }

    /// The stored file \`path\` of the repository, written and tracked.
    pub(crate) fn tracked(&self, path: &str, content: &[u8]) {
        let p = self.repo.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
        self.git(&["add", "--", path]);
    }

    pub(crate) fn git(&self, args: &[&str]) {
        let mut c = std::process::Command::new("git");
        c.arg("-C").arg(&self.repo).args(args);
        let o = proc::run(&mut c, proc::Opts::new(proc::Kind::Owned, Duration::from_secs(30))).unwrap();
        assert!(o.status.is_some_and(|s| s.success()), "git {args:?}");
    }
}

pub(crate) fn id(v: &Value) -> i64 {
    v["id"].as_i64().unwrap_or_else(|| panic!("no id: {v}"))
}

pub(crate) fn item(kind: &str, title: &str, body: &str) -> Value {
    json!({"kind": kind, "title": title, "body": body})
}

pub(crate) fn with(mut v: Value, extra: Value) -> Value {
    v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    v
}

/// The arguments of a write confirmed by the user's typed words.
pub(crate) fn quoted(v: Value) -> Value {
    with(v, json!({"user_quote": QUOTE}))
}

pub(crate) fn ids(v: &Value) -> Vec<i64> {
    v.as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect()
}

#[test]
fn an_item_without_a_topic_written_on_one_host_is_recalled_on_the_other() {
    let mut b = Bed::new("k-kinds");
    let cx = b.codex("cx");
    let cl = b.claude("cl");
    for (who, other, kind) in [(&cx, &cl, "fact"), (&cl, &cx, "lesson"), (&cx, &cl, "reference"), (&cl, &cx, "decision")] {
        let title = format!("zebra{kind} stripes");
        let a = b.write(who, item(kind, &title, "how the worker pool starts"));
        assert_eq!((a["revision"].as_i64(), a["standing"].as_bool()), (Some(1), Some(false)), "{a}");
        let found = b.call(other, "memory_recall", json!({"query": format!("zebra{kind}"), "kinds": [kind]}));
        assert_eq!(ids(&found), [id(&a)], "{kind}: {found}");
        assert_eq!(found[0]["kind"], json!(kind));
        let g = b.get(other, id(&a));
        assert_eq!((g["verification"].as_str(), g["topic_key"].is_null(), g["state"].as_str()), (Some("unverified"), true, Some("live")), "{g}");
        assert!(g["origin"]["host"].is_string() && g["origin"]["session"].is_string() && g["origin"]["recorded_ms"].is_i64(), "{g}");
        assert!(g.get("conflicts_with").is_none() && g.get("anchors").is_none(), "{g}");
    }
}

#[test]
fn a_write_by_id_replaces_the_item_and_a_wrong_id_or_topic_is_refused_with_the_current_one() {
    let mut b = Bed::new("k-id");
    let cx = b.codex("cx");
    let cl = b.claude("cl");
    let first = id(&b.write(&cx, item("fact", "port", "the port is 4100")));
    let second = b.write(&cl, json!({"id": first, "title": "port", "body": "the port is 4200"}));
    assert_eq!(second["revision"], json!(2), "{second}");
    assert_eq!(b.row(first).0, "superseded");
    assert_eq!(b.get(&cx, id(&second))["kind"], json!("fact"), "an omitted kind is that of the replaced item");
    let text = b.refused(&cx, json!({"id": first, "title": "port", "body": "the port is 4300"}));
    assert!(text.contains(&format!("\"current_id\":{}", id(&second))) && text.contains("\"current_revision\":2"), "{text}");
    let text = b.refused(&cx, json!({"id": id(&second), "expected_revision": 1, "title": "port", "body": "x"}));
    assert!(text.contains("\"current_revision\":2"), "{text}");
    // a topic given beside an id of a topicless item must be free, then it names the chain
    b.write(&cx, with(item("fact", "other", "y"), json!({"topic_key": "taken"})));
    let text = b.refused(&cx, json!({"id": id(&second), "topic_key": "taken", "title": "port", "body": "z"}));
    assert!(text.contains("topic"), "{text}");
    let third = b.write(&cx, json!({"id": id(&second), "topic_key": "port-fact", "title": "port", "body": "the port is 4300"}));
    assert_eq!(third["revision"], json!(3), "{third}");
    let text = b.refused(&cx, json!({"id": id(&third), "topic_key": "elsewhere", "title": "port", "body": "w"}));
    assert!(text.contains("topic"), "{text}");
    // the topic found through the chain continues its thread
    let fourth = b.write(&cl, json!({"topic_key": "port-fact", "title": "port", "body": "the port is 4400"}));
    assert_eq!((fourth["revision"].as_i64(), b.int("SELECT count(DISTINCT thread) FROM memory WHERE title='port'")), (Some(4), 1), "{fourth}");
}

#[test]
fn an_unchanged_unverified_write_stores_nothing_and_new_words_replace_the_old_in_place() {
    let b = Bed::new("k-same");
    let cx = b.codex("cx");
    let a = b.write(&cx, with(item("lesson", "retry", "back off after a failure"), json!({"words": "quokka"})));
    let again = b.write(&cx, with(item("lesson", "retry", "back off after a failure"), json!({"id": id(&a), "words": "narwhal"})));
    assert_eq!((again["unchanged"].as_bool(), id(&again), again["revision"].as_i64()), (Some(true), id(&a), Some(1)), "{again}");
    assert_eq!(b.int("SELECT count(*) FROM memory"), 1);
    assert_eq!(ids(&b.call(&cx, "memory_recall", json!({"query": "narwhal"}))), [id(&a)]);
    assert_eq!(ids(&b.call(&cx, "memory_recall", json!({"query": "quokka"}))), Vec::<i64>::new());
    let g = b.get(&cx, id(&a));
    assert!(!g.to_string().contains("narwhal"), "words are never shown: {g}");
    // without words the old ones stay
    b.write(&cx, with(item("lesson", "retry", "back off after a failure"), json!({"id": id(&a)})));
    assert_eq!(ids(&b.call(&cx, "memory_recall", json!({"query": "narwhal"}))), [id(&a)]);
    let text = b.refused(&cx, with(item("lesson", "w", "w"), json!({"words": "w".repeat(161)})));
    assert!(text.contains("words") && !text.contains(&"w".repeat(161)), "{text}");
}

#[test]
fn a_confirmed_item_keeps_its_place_and_the_conflict_ends_with_a_confirmed_write() {
    let mut b = Bed::new("k-conflict");
    let cx = b.codex("cx");
    let cl = b.claude("cl");
    let sure = b.write(&cx, quoted(with(item("fact", "order", "total descending"), json!({"topic_key": "order"}))));
    assert_eq!(b.get(&cx, id(&sure))["verification"], json!("confirmed"));
    // saying the same stores nothing
    let same = b.write(&cl, with(item("fact", "order", "total descending"), json!({"topic_key": "order"})));
    assert_eq!((same["unchanged"].as_bool(), id(&same)), (Some(true), id(&sure)), "{same}");
    let other = b.write(&cl, json!({"topic_key": "order", "title": "order", "body": "by name"}));
    assert_eq!(other["conflicts_with"], sure["id"], "{other}");
    assert_eq!(b.row(id(&sure)).0, "active");
    let g = b.get(&cx, id(&other));
    assert_eq!((g["verification"].as_str(), &g["conflicts_with"]), (Some("conflicted"), &sure["id"]), "{g}");
    let g = b.get(&cx, id(&sure));
    assert_eq!((g["verification"].as_str(), g.get("conflicts_with")), (Some("confirmed"), None), "the confirmed one stays as it is: {g}");
    let listed = b.cli("list", json!({"paged": true}));
    let marked: Vec<i64> = listed["rows"].as_array().unwrap().iter().filter(|r| r["conflicted"] == json!(true)).map(id).collect();
    assert_eq!(marked, [id(&other)], "{listed}");
    let text = b.refused(&cl, json!({"topic_key": "order", "title": "order", "body": "by date"}));
    assert!(text.contains(&sure["id"].to_string()) && text.contains(&other["id"].to_string()), "{text}");
    let text = b.refused(&cl, json!({"id": id(&other), "title": "order", "body": "by date"}));
    assert!(text.contains(&sure["id"].to_string()), "either side is current, and still refused while unverified: {text}");
    let settled = b.write(&cx, quoted(json!({"id": id(&other), "title": "order", "body": "by total, then name"})));
    assert_eq!((b.row(id(&sure)).0.as_str(), b.row(id(&other)).0.as_str()), ("superseded", "superseded"));
    assert_eq!(b.get(&cx, id(&settled))["verification"], json!("confirmed"));
}

/// A write on a topic by a session that began before its item was recorded and was never given it.
#[test]
fn an_unaware_session_leaves_both_in_conflict_and_an_aware_one_replaces() {
    let mut b = Bed::new("k-unaware");
    let early = b.claude("early");
    let cx = b.codex("cx");
    let a = b.write(&cx, with(item("fact", "cache", "cache is on"), json!({"topic_key": "cache"})));
    // its own writer replaces it
    let a2 = b.write(&cx, json!({"topic_key": "cache", "title": "cache", "body": "cache is warm"}));
    assert!(a2.get("conflicts_with").is_none() && b.row(id(&a)).0 == "superseded", "{a2}");
    // a session that began later knows it
    let late = b.codex("late");
    let a3 = b.write(&late, json!({"topic_key": "cache", "title": "cache", "body": "cache is cold"}));
    assert!(a3.get("conflicts_with").is_none(), "{a3}");
    // naming the revision shows knowledge
    let a4 = b.write(&early, json!({"topic_key": "cache", "expected_revision": 3, "title": "cache", "body": "cache is off"}));
    assert!(a4.get("conflicts_with").is_none(), "{a4}");
    let early2 = b.codex("early2");
    let early3 = b.codex("early3");
    let fresh = b.write(&early, json!({"topic_key": "cache", "title": "cache", "body": "cache is gone"}));
    // its title alone is no knowledge of what it says (0059)
    b.env.db().execute("INSERT INTO item_shown(host, session_id, memory_id, title_only) VALUES ('codex', 'early3', ?1, 1)", [id(&fresh)]).unwrap();
    let titled = b.write(&early3, json!({"topic_key": "cache", "title": "cache", "body": "cache is elsewhere"}));
    assert_eq!(titled["conflicts_with"], fresh["id"], "{titled}");
    b.env.db().execute("DELETE FROM memory WHERE id=?1", [id(&titled)]).unwrap();
    // shown to it: it replaces
    b.env.db().execute("INSERT INTO item_shown(host, session_id, memory_id) VALUES ('codex', 'early2', ?1)", [id(&fresh)]).unwrap();
    let shown = b.write(&early2, json!({"topic_key": "cache", "title": "cache", "body": "cache is back"}));
    assert!(shown.get("conflicts_with").is_none(), "{shown}");
    let both = b.write(&early, json!({"topic_key": "cache", "title": "cache", "body": "cache is remote"}));
    assert_eq!(both["conflicts_with"], shown["id"], "{both}");
    for (x, y) in [(id(&both), id(&shown)), (id(&shown), id(&both))] {
        let g = b.get(&cx, x);
        assert_eq!((g["verification"].as_str(), g["conflicts_with"].as_i64()), (Some("conflicted"), Some(y)), "{g}");
    }
    // the other row gone, the conflict is over
    b.env.db().execute("UPDATE memory SET expires_ms = 1 WHERE id=?1", [id(&shown)]).unwrap();
    assert_eq!(b.get(&cx, id(&both))["verification"], json!("unverified"));
}

/// The \`aside=0\` row of a chain leaves by expiry, by retirement by id or by prune: the row beside it is the active item, for a
/// session that knows it and for one that does not, whichever of them writes first.
#[test]
fn a_chain_without_its_first_row_goes_on_from_the_row_beside_it() {
    for (way, knows) in ["expired", "retired", "pruned"].into_iter().flat_map(|w| [(w, true), (w, false)]) {
        let mut b = Bed::new(&format!("k-settle-{way}-{knows}"));
        let unaware = b.claude("unaware");
        let cx = b.codex("cx");
        let sure = id(&b.write(&cx, quoted(with(item("fact", "path", "tools under bin"), json!({"topic_key": "tools"})))));
        let aside = id(&b.write(&cx, json!({"topic_key": "tools", "title": "path", "body": "tools under sbin"})));
        match way {
            "retired" => {
                let g = b.get(&cx, sure);
                let r = b.call(&cx, "memory_forget", json!({"id": sure, "retire": true, "user_quote": QUOTE, "expected_revision": g["current_revision"], "expected_state": g["current_state"]}));
                assert_eq!(r["retired"].as_i64(), Some(sure), "{r}");
            }
            _ => {
                b.env.db().execute("UPDATE memory SET expires_ms = 1 WHERE id=?1", [sure]).unwrap();
                if way == "pruned" {
                    b.cli("prune", json!({}));
                    assert_eq!(b.int(&format!("SELECT count(*) FROM memory WHERE id={sure}")), 0);
                    assert_eq!(b.int(&format!("SELECT aside FROM memory WHERE id={aside}")), 0, "prune settles the chain");
                }
            }
        }
        assert_eq!(b.get(&cx, aside)["verification"], json!("unverified"), "{way}");
        let w = json!({"topic_key": "tools", "title": "path", "body": "tools under opt"});
        if knows {
            // the writer of the remaining row replaces it
            let w = b.write(&cx, w);
            assert!(w.get("conflicts_with").is_none(), "{way}: {w}");
            assert_eq!(b.row(aside).0, "superseded", "{way}");
        } else {
            // the unaware session began before the remaining row was recorded
            let w = b.write(&unaware, w);
            assert_eq!(w["conflicts_with"].as_i64(), Some(aside), "{way}: {w}");
            assert_eq!(b.int(&format!("SELECT aside FROM memory WHERE id={aside}")), 0, "{way}");
        }
        // a confirmed write ends it, and a knowing session replaces what follows
        let settled = b.write(&cx, quoted(json!({"topic_key": "tools", "title": "path", "body": "tools under usr"})));
        let next = b.write(&cx, quoted(json!({"id": id(&settled), "title": "path", "body": "tools under lib"})));
        assert!(next.get("conflicts_with").is_none(), "{way}: {next}");
        assert_eq!(b.int("SELECT count(*) FROM memory WHERE state='active' AND kind<>'checkpoint'"), 1, "{way}");
        assert_eq!(b.int("SELECT count(DISTINCT thread) FROM memory WHERE topic_key='tools'"), 1, "{way}");
    }
}

#[test]
fn a_preference_is_standing_or_nothing_and_a_standing_topic_takes_only_rules() {
    let b = Bed::new("k-pref");
    let cx = b.codex("cx");
    let pref = |extra: Value| with(with(item("preference", "tone", "short answers"), json!({"topic_key": "tone"})), extra);
    let text = b.refused(&cx, pref(json!({})));
    assert!(text.contains("no_quote"), "{text}");
    let text = b.refused(&cx, pref(json!({"user_quote": "never typed by anyone at all", "expected_revision": 0, "expected_state": "none"})));
    assert!(text.contains("not_found") || text.contains("not verified"), "{text}");
    let text = b.refused(&cx, pref(json!({"user_quote": QUOTE, "expected_revision": 0, "expected_state": "none", "standing": false})));
    assert!(text.contains("preference"), "{text}");
    let text = b.refused(&cx, with(item("preference", "tone", "short answers"), json!({"user_quote": QUOTE, "expected_revision": 0, "expected_state": "none"})));
    assert!(text.contains("topic"), "{text}");
    let text = b.refused(&cx, with(item("fact", "tone", "short answers"), json!({"topic_key": "tone", "standing": true, "user_quote": QUOTE, "expected_revision": 0, "expected_state": "none"})));
    assert!(text.contains("standing"), "{text}");
    assert_eq!(b.int("SELECT count(*) FROM memory"), 0, "nothing was stored as an ordinary item");
    let a = b.write(&cx, pref(json!({"user_quote": QUOTE, "expected_revision": 0, "expected_state": "none"})));
    assert_eq!(a["standing"], json!(true), "{a}");
    let text = b.refused(&cx, with(item("fact", "tone", "long answers"), json!({"topic_key": "tone", "user_quote": QUOTE, "expected_revision": 1, "expected_state": "active"})));
    assert!(text.contains("standing"), "{text}");
    let next = b.write(&cx, json!({"topic_key": "tone", "title": "tone", "body": "very short answers", "user_quote": QUOTE, "expected_revision": 1, "expected_state": "active"}));
    assert_eq!((next["standing"].as_bool(), b.get(&cx, id(&next))["kind"].as_str()), (Some(true), Some("preference")), "{next}");
}

#[test]
fn only_a_quote_or_an_anchor_verifies_and_a_new_head_renews_nothing() {
    let b = Bed::new("k-life");
    let cx = b.codex("cx");
    let a = id(&b.write(&cx, with(item("decision", "db", "sqlite"), json!({"topic_key": "db"}))));
    let (_, _, verified, expires) = b.row(a);
    b.git(&["-c", "user.email=t@example.invalid", "-c", "user.name=t", "commit", "--allow-empty", "-m", "c"]);
    let next = id(&b.write(&cx, json!({"topic_key": "db", "title": "db", "body": "sqlite bundled"})));
    let (_, _, v2, e2) = b.row(next);
    assert_eq!((v2, e2), (verified, expires), "an unverified successor keeps its predecessor's time and expiry");
    let sure = id(&b.write(&cx, quoted(json!({"id": next, "title": "db", "body": "sqlite bundled, wal"}))));
    let (_, _, v3, e3) = b.row(sure);
    assert!(v3 > verified && e3 == v3 + 90 * D, "a quote verifies: {v3} {e3}");
    // stored aside: the active item's time and at most its expiry
    let aside = id(&b.write(&cx, json!({"topic_key": "db", "title": "db", "body": "postgres"})));
    let (_, _, v4, e4) = b.row(aside);
    assert!(v4 == v3 && e4 <= e3, "{v4} {e4}");
}

#[test]
fn the_cli_adds_replaces_and_shows_items_and_makes_no_preference() {
    let b = Bed::new("k-cli");
    let cx = b.codex("cx");
    let a = b.cli("item-add", json!({"kind": "fact", "title": "ci", "body": "runs on push", "topic": "ci", "words": "pipeline"}));
    assert_eq!(a["revision"], json!(1), "{a}");
    let g = b.get(&cx, id(&a));
    assert_eq!((g["verification"].as_str(), g["origin"]["host"].as_str()), (Some("confirmed"), Some("cli")), "{g}");
    assert_eq!(ids(&b.call(&cx, "memory_recall", json!({"query": "pipeline"}))), [id(&a)]);
    let r = b.cli("item-add", json!({"kind": "reference", "title": "ci", "body": "see the workflow file", "replace": id(&a)}));
    assert_eq!((r["revision"].as_i64(), r["topic"].as_str()), (Some(2), Some("ci")), "{r}");
    let s = b.cli("show", json!({"id": id(&r)}));
    // 0041 spec 2: an item's source time is that of its source turn where one is kept, else when it was recorded
    assert_eq!(s["since_ms"], s["origin"]["recorded_ms"], "{s}");
    b.env.db().execute("UPDATE memory SET source_ms=12345 WHERE id=?1", [id(&r)]).unwrap();
    assert_eq!(b.cli("show", json!({"id": id(&r)}))["since_ms"], json!(12345));
    assert_eq!((s["kind"].as_str(), s["verification"].as_str(), s["origin"]["host"].as_str()), (Some("reference"), Some("confirmed"), Some("cli")), "{s}");
    // 0088 spec 3: until when the one before held, and what took its place
    let before = b.cli("show", json!({"id": id(&a)}));
    assert_eq!((&before["replaced_by"], &before["until_ms"]), (&json!(id(&r)), &json!(12345)), "{before}");
    assert!(s["until_ms"].is_null() && s["replaced_by"].is_null(), "{s}");
    let (status, v) = b.admin("item-add", json!({"kind": "preference", "title": "t", "body": "b", "topic": "x"}));
    assert!(status >= 400 && v["error"].as_str().unwrap().contains("preference"), "{status} {v}");
    // an agent cannot change what the CLI entered
    let text = b.refused(&cx, json!({"id": id(&r), "title": "ci", "body": "other"}));
    assert!(text.contains("CLI"), "{text}");
}

fn anchored(path: &str, line: i64, lines: i64) -> Value {
    with(item("fact", "anchor", "what the lines show"), json!({"anchors": [{"path": path, "line": line, "lines": lines}]}))
}

#[test]
fn an_anchor_holds_wherever_its_lines_move_and_drifts_when_they_change_or_go() {
    let b = Bed::new("k-anchor");
    let cx = b.codex("cx");
    b.tracked("src/a.rs", b"fn one() {}\r\nfn two() {}\r\nfn three() {}\r\n");
    let a = id(&b.write(&cx, anchored("src/a.rs", 2, 2)));
    let state = |b: &Bed| {
        let g = b.get(&cx, a);
        (g["verification"].as_str().unwrap().to_string(), g["anchors"][0]["holds"].as_bool())
    };
    assert_eq!(state(&b), ("anchored".into(), Some(true)));
    let g = b.get(&cx, a);
    assert_eq!((g["anchors"][0]["path"].as_str(), g["anchors"][0]["lines"].as_i64()), (Some("src/a.rs"), Some(2)), "{g}");
    let stored: String = b.env.db().query_row("SELECT sha || first_sha || path FROM item_anchor", [], |r| r.get(0)).unwrap();
    assert!(!stored.contains("fn two"), "no text of the file is stored");
    let file = b.repo.join("src/a.rs");
    std::fs::write(&file, "new\nfn one() {}\nfn zero() {}\nfn two() {}\nfn three() {}").unwrap();
    assert_eq!(state(&b), ("anchored".into(), Some(true)), "moved, with other line ends");
    std::fs::write(&file, "fn two() {}\nfn four() {}\n").unwrap();
    assert_eq!(state(&b), ("drifted".into(), Some(false)));
    std::fs::remove_file(&file).unwrap();
    assert_eq!(state(&b), ("drifted".into(), Some(false)));
    std::fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
    assert_eq!(state(&b), ("anchored".into(), None), "an unreadable file is no evidence");
    let s = b.cli("show", json!({"id": a}));
    assert_eq!(s["anchors"][0]["path"], json!("src/a.rs"), "{s}");
    // a successor earns only what its own write has
    std::fs::write(&file, "fn two() {}\nfn three() {}\n").unwrap();
    let next = id(&b.write(&cx, json!({"id": a, "title": "anchor", "body": "other"})));
    assert_eq!(b.get(&cx, next)["verification"], json!("unverified"));
    // the same words with an anchor verify anew
    let again = id(&b.write(&cx, with(json!({"id": next, "title": "anchor", "body": "other"}), json!({"anchors": [{"path": "src/a.rs", "line": 1, "lines": 1}]}))));
    assert!(again != next && b.get(&cx, again)["verification"] == json!("anchored"));
}

#[test]
fn a_bad_anchor_refuses_the_write_and_names_it_by_number() {
    let b = Bed::new("k-anchor-bad");
    let cx = b.codex("cx");
    b.tracked("ok.txt", b"one\ntwo\n");
    b.tracked("bin.dat", &[0xff, 0xfe, 0x00, 0x41]);
    b.tracked("big.txt", &vec![b'a'; 1_048_577]);
    std::fs::write(b.repo.join("untracked.txt"), "one\n").unwrap();
    let outside = TempDir::new("k-outside");
    std::fs::write(outside.path().join("o.txt"), "one\n").unwrap();
    b.tracked("dir/o.txt", b"one\n");
    std::fs::remove_dir_all(b.repo.join("dir")).unwrap();
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(b.repo.join("dir")).arg(outside.path()).output().unwrap();
    assert!(made.status.success(), "a junction: {made:?}");
    // a name that redaction would change
    let secret = format!("ghp_{}.txt", "a1B2c3D4e5".repeat(4));
    b.tracked(&secret, b"one\n");
    let absolute = b.repo.join("ok.txt").to_string_lossy().into_owned();
    for (path, line, lines) in [
        (absolute.as_str(), 1, 1), ("C:ok.txt", 1, 1), ("/ok.txt", 1, 1), ("../repo/ok.txt", 1, 1), ("untracked.txt", 1, 1), ("bin.dat", 1, 1),
        ("big.txt", 1, 1), ("dir/o.txt", 1, 1), (secret.as_str(), 1, 1), ("ok.txt", 1, 201), ("ok.txt", 2, 2), ("ok.txt", 0, 1), ("ok.txt", 1, 0), ("gone.txt", 1, 1),
    ] {
        let good = json!({"path": "ok.txt", "line": 1, "lines": 1});
        let args = with(item("fact", "anchor", "b"), json!({"anchors": [good, {"path": path, "line": line, "lines": lines}]}));
        let text = b.refused(&cx, args);
        assert!(text.contains("anchor 2"), "{path} {line} {lines}: {text}");
        assert!(!text.contains(&secret), "{text}");
    }
    let one = json!({"path": "ok.txt", "line": 1, "lines": 1});
    let text = b.refused(&cx, with(item("fact", "anchor", "b"), json!({"anchors": vec![one; 6]})));
    assert!(text.contains("anchor"), "{text}");
    assert_eq!(b.int("SELECT count(*) FROM memory"), 0);
}

#[test]
fn a_forget_protects_every_text_of_a_chain_without_a_topic_and_a_restore_lifts_it() {
    let mut b = Bed::new("k-forget");
    let cx = b.codex("cx");
    let cl = b.claude("cl");
    let a = id(&b.write(&cx, item("fact", "Old  Title", "Old body")));
    let second = id(&b.write(&cx, json!({"id": a, "title": "new title", "body": "new body"})));
    let third = id(&b.write(&cx, json!({"id": second, "topic_key": "named", "title": "last title", "body": "last body"})));
    let forgot = b.call(&cx, "memory_forget", json!({"id": third}));
    assert_eq!(forgot["forgotten"].as_array().unwrap().len(), 3, "{forgot}");
    for (title, body) in [("old title", "old\n\nbody"), ("NEW TITLE", "new body")] {
        let text = b.refused(&cl, item("fact", title, body));
        assert!(text.contains("forgotten"), "{title}: {text}");
    }
    assert!(b.refused(&cl, json!({"topic_key": "named", "title": "x", "body": "y"})).contains("forgotten"));
    assert_eq!(b.int("SELECT count(*) FROM tombstone WHERE key_type='text'"), 2);
    let root: i64 = b.env.db().query_row("SELECT DISTINCT forget_root_id FROM memory", [], |r| r.get(0)).unwrap();
    b.cli("restore", json!({"root_id": root}));
    assert_eq!(b.int("SELECT count(*) FROM tombstone"), 0);
    let w = b.write(&cl, item("fact", "old title", "old body"));
    assert_eq!(w["revision"], json!(1), "a new item of its own: {w}");
}

/// A forget settles the chain first: a row that had expired is forgotten as superseded, so a newer item on the topic is not in its way.
#[test]
fn an_expired_row_is_settled_before_a_forget_and_comes_back_beside_a_newer_item() {
    let b = Bed::new("k-expired");
    let cx = b.codex("cx");
    let topic = |body: &str| json!({"kind": "fact", "title": "gate", "body": body, "topic": "gate"});
    let old = id(&b.cli("item-add", topic("the gate is shut")));
    b.env.db().execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", [old, policy::wall_ms() - 1000]).unwrap();
    let forgot = b.cli("forget", json!({"topic": "gate"}));
    let new = id(&b.cli("item-add", topic("the gate is open")));
    let back = b.cli("restore", json!({"root_id": forgot["root_id"]}));
    assert_eq!(back["restored"], json!([old]), "{back}");
    assert_eq!((b.row(old).0, b.row(new).0), ("superseded".to_string(), "active".to_string()));
    // a live row's place taken in the meantime is still refused, in words for an item of any kind
    let forgot = b.cli("forget", json!({"topic": "gate"}));
    b.cli("item-add", topic("the gate is ajar"));
    let (status, v) = b.admin("restore", json!({"root_id": forgot["root_id"]}));
    assert!(status >= 400 && v["error"].as_str().unwrap().starts_with("a newer item was written to topic gate "), "{status} {v}");
    drop(cx);
}

/// Every refusal of a wrong id, revision or state says which row is current, however the write or the retirement named the chain.
#[test]
fn a_wrong_revision_or_state_is_refused_with_the_current_id_by_topic_too() {
    let b = Bed::new("k-current");
    let cx = b.codex("cx");
    let rule = id(&b.write(&cx, quoted(with(item("preference", "tone", "short answers"), json!({"topic_key": "tone", "expected_revision": 0, "expected_state": "none"})))));
    let fact = id(&b.write(&cx, with(item("fact", "port", "4100"), json!({"topic_key": "port"}))));
    let tail = |current: i64| format!("{}", json!({"current_id": current, "current_revision": 1, "current_state": "active"}));
    let says = |text: &str, current: i64| assert_eq!(text, format!("conflict: the current revision is 1; read it and write again {}", tail(current)));
    says(&b.refused(&cx, json!({"topic_key": "port", "expected_revision": 7, "title": "port", "body": "4200"})), fact);
    for extra in [json!({"retire": true}), json!({})] {
        for (revision, state) in [(7, "active"), (1, "retired")] {
            let args = with(json!({"topic_key": "tone", "user_quote": QUOTE, "expected_revision": revision, "expected_state": state}), extra.clone());
            let (err, text) = b.raw(&cx, "memory_forget", args);
            assert!(err, "{text}");
            says(&text, rule);
        }
    }
    // a chain with no current row has no current id
    assert_eq!(b.refused(&cx, json!({"id": 999_999, "title": "t", "body": "b"})), "not found", "the id sent is not echoed");
    let text = b.refused(&cx, json!({"topic_key": "absent", "expected_revision": 3, "title": "t", "body": "b"}));
    assert!(text.ends_with(&json!({"current_id": null, "current_revision": 0, "current_state": "none"}).to_string()), "{text}");
    let next = id(&b.write(&cx, json!({"id": fact, "title": "port", "body": "4300"})));
    let (status, v) = b.admin("item-add", json!({"kind": "fact", "title": "port", "body": "4400", "replace": fact}));
    let error = v["error"].as_str().unwrap();
    assert!(status >= 400 && error.ends_with(&json!({"current_id": next, "current_revision": 2, "current_state": "active"}).to_string()), "{status} {v}");
}

#[test]
fn a_refused_recall_or_handoff_edit_echoes_nothing_it_was_sent() {
    let b = Bed::new("k-echo");
    let cx = b.codex("cx");
    let canary = "canaryWombat";
    for (tool, args) in [
        ("memory_recall", json!({"query": "q", "kinds": [canary]})),
        ("memory_recall", json!({"query": "q", canary: 1})),
        ("memory_recall", json!({"query": "q", "limit": canary})),
        ("memory_recall", json!({"query": "q", "also": canary})),
        ("memory_recall", json!({"query": "q", "also": [{canary: 1}]})),
        ("memory_recall", json!({"query": "q", "also": [canary, canary, canary, canary]})),
        ("handoff_edit", json!({canary: 1})),
        ("handoff_edit", json!({"goal": {canary: 1}})),
    ] {
        let (err, text) = b.raw(&cx, tool, args.clone());
        assert!(err && !text.contains(canary), "{tool} {args}: {text}");
    }
}

fn recall(b: &Bed, w: &Who, args: Value) -> Value {
    b.call(w, "memory_recall", args)
}

#[test]
fn several_wordings_are_joined_with_the_newer_first_on_a_tie_and_more_tells_what_is_left() {
    let b = Bed::new("k-also");
    let cx = b.codex("cx");
    let add = |title: &str| id(&b.write(&cx, item("fact", title, "x")));
    let (old, new) = (add("kestrel"), add("osprey"));
    // one first rank each: equal sums and equal best ranks, so the newer comes first
    let found = recall(&b, &cx, json!({"query": "kestrel", "also": ["osprey"]}));
    assert_eq!(ids(&found), [new, old], "{found}");
    assert!(found[1].get("more").is_none(), "{found}");
    // each wording adds its share: the older one, found by two of three, leads
    assert_eq!(ids(&recall(&b, &cx, json!({"query": "kestrel", "also": ["osprey", "kestrel"]}))), [old, new]);
    // the joined list is longer than the limit
    let found = recall(&b, &cx, json!({"query": "kestrel", "also": ["osprey"], "limit": 1}));
    assert_eq!((ids(&found), found[0]["more"].as_bool()), (vec![new], Some(true)), "{found}");
    // a wording's eleventh result, when the joined list is no longer than the limit
    let mut last = 0;
    for i in 0..10 {
        last = add(&format!("heron {i}"));
    }
    let args = json!({"query": "heron", "also": ["absentword"], "limit": 10});
    let found = recall(&b, &cx, args.clone());
    assert_eq!((ids(&found).len(), found[9].get("more")), (10, None), "{found}");
    last = add("heron 10").max(last);
    let found = recall(&b, &cx, args);
    assert_eq!((ids(&found).len(), found[9]["more"].as_bool()), (10, Some(true)), "{found}");
    // without a query the wordings are not searched: the newest are listed
    assert_eq!(ids(&recall(&b, &cx, json!({"also": ["kestrel"], "limit": 1}))), [last]);
    let (err, text) = b.raw(&cx, "memory_recall", json!({"query": "q", "also": ["a", "b", "c", "d"]}));
    assert!(err && text == "also takes at most 3 wordings", "{text}");
}

#[test]
fn a_single_identifier_ignores_the_other_wordings_and_search_words_are_never_shown() {
    let b = Bed::new("k-also-id");
    let cx = b.codex("cx");
    let exact = id(&b.write(&cx, item("fact", "getUserName", "reads the name")));
    let worded = id(&b.write(&cx, with(item("fact", "walrus", "x"), json!({"words": "quokkaword"}))));
    assert_eq!(ids(&recall(&b, &cx, json!({"query": "getUserName", "also": ["walrus"]}))), [exact]);
    assert_eq!(recall(&b, &cx, json!({"query": "getUserNames", "also": ["walrus"]})), json!([]), "a miss stays a miss");
    // an identifier among the other wordings brings no near match either
    assert_eq!(ids(&recall(&b, &cx, json!({"query": "walrus", "also": ["getUserNames"]}))), [worded]);
    let found = recall(&b, &cx, json!({"query": "absentword", "also": ["quokkaword"]}));
    assert_eq!(ids(&found), [worded], "{found}");
    for answer in [found, b.get(&cx, worded)] {
        assert!(!answer.to_string().contains("quokkaword"), "{answer}");
    }
}

#[test]
fn recall_labels_each_item_and_a_conflict_or_drift_shows() {
    let b = Bed::new("k-labels");
    let cx = b.codex("cx");
    b.tracked("src/a.rs", b"alpha\nbravo\n");
    let held = id(&b.write(&cx, anchored("src/a.rs", 1, 2)));
    let topic = |body: &str| with(item("fact", "gannet port", body), json!({"topic_key": "port"}));
    let rule = id(&b.write(&cx, quoted(topic("4100"))));
    let beside = id(&b.write(&cx, topic("4200")));
    let plain = id(&b.write(&cx, item("fact", "gannet plain", "y")));
    let label = |args: Value, of: i64| {
        let found = recall(&b, &cx, args);
        let e = found.as_array().unwrap().iter().find(|e| e["id"] == json!(of)).unwrap_or_else(|| panic!("{of} not in {found}")).clone();
        (e["verification"].as_str().unwrap_or("none").to_string(), e["conflicts_with"].as_i64())
    };
    let gannet = json!({"query": "gannet"});
    // a confirmed item stays as it is; only the one stored beside it is in conflict
    assert_eq!(label(gannet.clone(), rule), ("confirmed".into(), None));
    assert_eq!(label(gannet.clone(), beside), ("conflicted".into(), Some(rule)));
    assert_eq!(label(gannet, plain), ("unverified".into(), None));
    let merged = id(&b.write(&cx, quoted(topic("4300"))));
    assert_eq!(label(json!({"query": "gannet"}), merged), ("confirmed".into(), None));
    // the cited lines are looked for in the reading worktree at each read, with or without a query
    for args in [json!({"query": "anchor", "also": ["lines"]}), json!({})] {
        std::fs::write(b.repo.join("src/a.rs"), "alpha\nchanged\n").unwrap();
        assert_eq!(label(args.clone(), held), ("drifted".into(), None), "{args}");
        std::fs::write(b.repo.join("src/a.rs"), "new\nalpha\nbravo\n").unwrap();
        assert_eq!(label(args.clone(), held), ("anchored".into(), None), "{args}");
    }
}

#[test]
fn a_page_is_searched_once_and_read_again_by_id_after_its_anchors_are_checked() {
    let t = TempDir::new("k-reread");
    let repo = t.path().join("repo");
    new_repo(&repo);
    std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let core = Core::open(&home, "t".repeat(64), Settings::default(), loaded_git("git"), t.path().join("user")).unwrap();
    let start = HookRequest { host: "codex".into(), event: "session-start".into(), session_id: "S".into(), cwd: repo.to_string_lossy().into_owned(), source: Some("startup".into()), ..Default::default() };
    core.hook_at(Host::Codex, &start, policy::wall_ms());
    let ses = core.bind(None, Some("S")).unwrap();
    let cites = [Cite { path: "a.txt".into(), line: 1, lines: 1 }];
    let anchors = anchor::read(&loaded_git("git"), &repo, &cites, None).unwrap();
    let state = gs("main", Some('a'));
    let add = |title: &str| {
        let o = Origin { project_id: &ses.project_id, worktree_id: &ses.worktree_id, host: "codex", session_id: Some("S"), trust: Trust::Agent, git: &state, daemon_token: None, language: None };
        let d = ItemInput { kind: Some("fact"), id: None, topic_key: None, title, body: "b", words: None, cites: &cites, anchors: &anchors, evidence: None, expected_revision: None, event_id: None };
        let intent = Intent { standing: None, expected_state: None, proof: None, observed: None };
        written(policy::write_item(&mut core.conn(), &o, &d, &intent, &core.settings, policy::wall_ms()).unwrap()).0
    };
    let (kept, replaced, expired, late) = (add("tern kept"), add("tern replaced"), add("tern expired"), add("tern late"));
    core.conn().execute("UPDATE memory SET expires_ms = 1 WHERE id = ?1", [late]).unwrap();
    let recall = || {
        let args = serde_json::from_value(json!({"query": "tern"})).unwrap();
        serde_json::from_str::<Value>(&memory_recall_call(&core, &ses, args, &policy::wall_ms).unwrap()).unwrap()
    };
    assert_eq!(ids(&recall()), [expired, replaced, kept]);
    // between the search and the answer: one row is superseded, one expires and one that the search did not find comes to life
    let db = home.join("membaton.db");
    core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "recall-check" {
            let c = rusqlite::Connection::open(&db).unwrap();
            c.execute("UPDATE memory SET state = 'superseded' WHERE id = ?1", [replaced]).unwrap();
            c.execute("UPDATE memory SET expires_ms = 1 WHERE id = ?1", [expired]).unwrap();
            c.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", [late, policy::wall_ms() + D]).unwrap();
        }
    }));
    let found = recall();
    assert_eq!(ids(&found), [kept], "{found}");
    assert_eq!(found[0]["verification"], json!("anchored"), "{found}");
}

/// A forget that commits while the cited files are read for a handoff answer: the document is read again, so the entry it cut is not answered.
#[test]
fn a_handoff_answer_is_composed_from_the_document_as_it_stands_after_the_files_were_read() {
    let t = TempDir::new("k-again");
    let repo = t.path().join("repo");
    new_repo(&repo);
    std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    let home = t.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let core = Arc::new(Core::open(&home, "t".repeat(64), Settings::default(), loaded_git("git"), t.path().join("user")).unwrap());
    let transcript = t.path().join("S.jsonl");
    let header = format!("{}\n", json!({"type": "session_meta", "payload": {"id": "S", "originator": "codex-tui"}}));
    std::fs::write(&transcript, &header).unwrap();
    let start = HookRequest { host: "codex".into(), event: "session-start".into(), session_id: "S".into(), cwd: repo.to_string_lossy().into_owned(), source: Some("startup".into()), transcript_path: Some(transcript.to_string_lossy().into_owned()), ..Default::default() };
    core.hook_at(Host::Codex, &start, policy::wall_ms());
    let ses = core.bind(None, Some("S")).unwrap();
    let cites = [Cite { path: "a.txt".into(), line: 1, lines: 1 }];
    let anchors = anchor::read(&loaded_git("git"), &repo, &cites, None).unwrap();
    let state = gs("main", Some('a'));
    let add = |title: &str, anchored: bool| {
        let o = Origin { project_id: &ses.project_id, worktree_id: &ses.worktree_id, host: "codex", session_id: Some("S"), trust: Trust::Agent, git: &state, daemon_token: None, language: None };
        let (cites, anchors): (&[Cite], &[anchor::Anchor]) = if anchored { (&cites, &anchors) } else { (&[], &[]) };
        let d = ItemInput { kind: Some("fact"), id: None, topic_key: None, title, body: "b", words: None, cites, anchors, evidence: None, expected_revision: None, event_id: None };
        let intent = Intent { standing: None, expected_state: None, proof: None, observed: None };
        written(policy::write_item(&mut core.conn(), &o, &d, &intent, &core.settings, policy::wall_ms()).unwrap()).0
    };
    add("stays in the document", true);
    let gone = add("leaves the document", false);
    let edit = |args: Value| membaton::mcp::handoff_edit_call(&core, &ses, serde_json::from_value(args).unwrap(), &policy::wall_ms).unwrap();
    edit(json!({"add": {"open": ["stays in the document", "leaves the document"]}}));
    let (c, project, settings, path) = (core.clone(), ses.project_id.clone(), core.settings.clone(), transcript.clone());
    let forgot = Arc::new(AtomicBool::new(false));
    let flag = forgot.clone();
    core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        // the transcript is another file now, so the check after the files reads its header again: a probe inside that window
        if what == "handoff-read" {
            let next = path.with_extension("next");
            std::fs::write(&next, &header).unwrap();
            std::fs::rename(&next, &path).unwrap();
        } else if what == "header S" && !flag.swap(true, Ordering::SeqCst) {
            policy::forget(&mut c.conn(), &project, policy::Target::Id(gone), Trust::User, &settings, policy::wall_ms()).unwrap();
        }
    }));
    let answer = edit(json!({}));
    assert!(forgot.load(Ordering::SeqCst), "setup: the forget ran while the files were read");
    assert!(answer.contains("stays in the document") && !answer.contains("leaves the document"), "{answer}");

    // an author whose state cannot be read from the same window on: a read fails, a stored edit is answered without the document, and neither
    // counts as seen
    core.summarizer.set_test_probe(Arc::new(|_| {}));
    core.hook_at(Host::Codex, &HookRequest { host: "codex".into(), event: "session-start".into(), session_id: "Q".into(), cwd: repo.to_string_lossy().into_owned(), source: Some("startup".into()), ..Default::default() }, policy::wall_ms());
    let other = core.bind(None, Some("Q")).unwrap();
    membaton::mcp::handoff_edit_call(&core, &other, serde_json::from_value(json!({"add": {"next": ["by another session"]}})).unwrap(), &policy::wall_ms).unwrap();
    core.conn().execute("UPDATE session SET doc_owed = 1 WHERE session_id = 'S'", []).unwrap();
    let seen = || -> (i64, i64) { core.conn().query_row("SELECT doc_seen, doc_owed FROM session WHERE session_id = 'S'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap() };
    let before = seen();
    let marker = exclusion::marker_path(&home, Host::Codex, "Q");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    let (path, header, unreadable) = (transcript.clone(), format!("{}\n", json!({"type": "session_meta", "payload": {"id": "S", "originator": "codex-tui"}})), marker.clone());
    core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        if what == "handoff-read" {
            let next = path.with_extension("next");
            std::fs::write(&next, &header).unwrap();
            std::fs::rename(&next, &path).unwrap();
        } else if what == "header S" {
            // content makes it no marker: the state is not known
            std::fs::write(&unreadable, b"x").unwrap();
        }
    }));
    let call = |args: Value| membaton::mcp::handoff_edit_call(&core, &ses, serde_json::from_value(args).unwrap(), &policy::wall_ms);
    assert_eq!(call(json!({})), Err(handoff::WITHHELD.to_string()), "a call that only reads");
    assert_eq!(seen(), before);
    std::fs::remove_file(&marker).unwrap();
    let stored: Value = serde_json::from_str(&call(json!({"add": {"open": ["added in the window"]}})).unwrap()).unwrap();
    assert_eq!((stored["applied"].as_bool(), stored["document"].as_str()), (Some(true), Some(handoff::WITHHELD)), "{stored}");
    assert_eq!(seen(), before);
    core.summarizer.set_test_probe(Arc::new(|_| {}));
    std::fs::remove_file(&marker).unwrap();
    call(json!({})).unwrap();
    assert!(seen().0 > before.0 && seen().1 == 0, "an answered document counts: {:?} after {before:?}", seen());
}

/// A call refused for a reused `event_id` answers no document, so none of its items count as given to the session.
#[test]
fn a_handoff_edit_refused_for_a_reused_event_id_records_nothing_as_given() {
    let b = Bed::new("k-reused");
    let other = b.codex("other");
    let cx = b.codex("cx");
    let a = id(&b.write(&cx, item("fact", "port", "4100")));
    b.call(&cx, "handoff_edit", json!({"add": {"open": [format!("mem:{a} check the port")]}, "event_id": "ev-1"}));
    let (err, text) = b.raw(&other, "handoff_edit", json!({"add": {"open": ["something else"]}, "event_id": "ev-1"}));
    assert!(err && text.starts_with("event_id was used"), "{text}");
    assert_eq!(b.int("SELECT count(*) FROM item_shown WHERE session_id = 'other'"), 0);
}

/// An item a session was given only by a document entry is one it knows: its write on the topic replaces it.
#[test]
fn a_session_given_an_item_by_a_document_entry_replaces_it() {
    let b = Bed::new("k-by-entry");
    let late = b.codex("late");
    let cx = b.codex("cx");
    let a = id(&b.write(&cx, with(item("fact", "port", "4100"), json!({"topic_key": "port"}))));
    b.call(&cx, "handoff_edit", json!({"add": {"open": [format!("mem:{a} check the port")]}}));
    assert!(b.call(&late, "handoff_edit", json!({}))["document"].as_str().unwrap().contains("check the port"));
    let w = b.write(&late, json!({"topic_key": "port", "title": "port", "body": "4200"}));
    assert_eq!((w["revision"].as_i64(), b.row(a).0.as_str()), (Some(2), "superseded"), "{w}");
}

/// `handoff show` judges a conflict by the policy clock, as the other reads do.
#[test]
fn handoff_show_labels_a_conflict_by_the_policy_clock() {
    let b = Bed::new("k-show");
    let other = b.codex("other");
    let cx = b.codex("cx");
    let write = |w: &Who, body: &str| id(&b.write(w, with(item("fact", "port", body), json!({"topic_key": "port"}))));
    let (a, second) = (write(&cx, "4100"), write(&other, "4200"));
    b.call(&cx, "handoff_edit", json!({"add": {"open": [format!("mem:{a} check the port")]}}));
    let shown = || b.cli("handoff-show", json!({}))["text"].as_str().unwrap().to_string();
    assert!(shown().contains("(conflicted)"), "setup: {}", shown());
    // the clock has been further than the wall clock is now, and the other row expired between the two
    let (w, db) = (policy::wall_ms(), b.env.db());
    db.execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", [second, w + 30 * 60 * 1000]).unwrap();
    db.execute("UPDATE meta SET v = ?1 WHERE k = 'high_water_ms'", [w + 60 * 60 * 1000]).unwrap();
    assert!(!shown().contains("(conflicted)"), "{}", shown());
}
