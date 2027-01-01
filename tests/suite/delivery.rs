//! The delivery guarantee (0004 plan E1 to E4): schema 3 and the ledger, the host-record readers, the check after
//! Stop and at the scheduler, sending again from live memory, the late start, the notice and its ack, the host limit,
//! the debug-only test-drop file and Codex's shared app-server.
// MEMBATON_TEST_HOME and test-drop work only in debug builds.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::{Env, Era, count, hreq};
use common::m2c::{EXE, command, membaton, run};
use common::*;
use membaton::core::Core;
use membaton::delivery::{self, LOST_NOTICE};
use membaton::handoff::{self, Actor, Ctx, Edit, Section, Who};
use membaton::hook::{HookRequest, HookResponse};
use membaton::inject::{self, est_tokens};
use membaton::policy::{self, Origin, Target, Trust};
use membaton::scope::{self, GitState, Host};
use membaton::settings::{self, Settings};
use membaton::{db, git, hookcli, summarizer};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn real_git() -> PathBuf {
    let reg = git::registry_install_path().expect("Git for Windows is registered");
    git::choose_git(Some(&reg), None).expect("cmd\\git.exe exists")
}

// ---- host records (0004 section 1) ----

fn claude_rec(event: &str, text: &str) -> Value {
    json!({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": event, "content": [text]}})
}

fn codex_rec(text: &str) -> Value {
    json!({"type": "response_item", "payload": {"type": "message", "role": "developer",
        "content": [{"type": "input_text", "text": text}],
        "internal_chat_message_metadata_passthrough": {"content_item_metadata": [{"provenance": {"hook": true}}]}}})
}

/// The record the host writes for one hook output: the injection text (`additionalContext` of the JSON form).
fn rec(host: Host, event: &str, output: &str) -> Value {
    let text = serde_json::from_str::<Value>(output).ok().and_then(|v| v["hookSpecificOutput"]["additionalContext"].as_str().map(String::from)).unwrap_or_else(|| output.to_string());
    match host {
        Host::Claude => claude_rec(event, &text),
        Host::Codex => codex_rec(&text),
    }
}

fn append(p: &Path, records: &[Value]) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
    for r in records {
        writeln!(f, "{r}").unwrap();
    }
}

fn nonces(text: &str) -> Vec<String> {
    text.match_indices("<membaton-data nonce=").map(|(i, m)| text[i + m.len()..i + m.len() + 16].to_string()).collect()
}

// ---- a core on a real repository with a test clock ----

struct Rig {
    core: Arc<Core>,
    repo: PathBuf,
    t: i64,
    /// Last: the core's database must be closed before the folder is removed.
    dir: TempDir,
}

/// (kind, state, attempt, shown) of a session's rows, oldest first.
type Led = (String, String, i64, i64);

/// (kind, source, attempt, state, doc_rev) of a ledger row.
type Doc = (String, Option<String>, i64, String, Option<i64>);

fn doc(kind: &str, source: Option<&str>, attempt: i64, state: &str, rev: Option<i64>) -> Doc {
    (kind.into(), source.map(String::from), attempt, state.into(), rev)
}

impl Rig {
    fn new() -> Rig {
        Rig::with(Settings::default())
    }

    fn with(s: Settings) -> Rig {
        let dir = TempDir::new("dlv");
        let repo = dir.path().join("repo");
        new_repo(&repo);
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let core = Arc::new(Core::open(&home, "t".repeat(64), s, common::loaded_git(real_git()), dir.path().join("userhome")).unwrap());
        Rig { dir, core, repo, t: policy::wall_ms() }
    }

    /// The session's transcript, created empty.
    fn tp(&self, sid: &str) -> PathBuf {
        let p = self.dir.path().join(format!("{sid}.jsonl"));
        append(&p, &[]);
        p
    }

    fn req(&self, host: Host, ev: &str, sid: &str) -> HookRequest {
        HookRequest {
            host: host.as_str().into(),
            event: ev.into(),
            session_id: sid.into(),
            cwd: self.repo.to_string_lossy().into_owned(),
            claude_project_dir: (host == Host::Claude).then(|| self.repo.to_string_lossy().into_owned()),
            transcript_path: Some(self.tp(sid).to_string_lossy().into_owned()),
            source: (ev == "session-start").then(|| "startup".into()),
            ..Default::default()
        }
    }

    fn send(&self, host: Host, r: &HookRequest, w: i64) -> HookResponse {
        let a = self.core.hook_at(host, r, w);
        assert!(a.log.is_none(), "{a:?}");
        a
    }

    /// A hook, and the ack of a delta's seq and of the document revision it carried, as the hook process sends them after writing its output.
    fn hook(&self, host: Host, ev: &str, sid: &str, w: i64) -> HookResponse {
        let a = self.send(host, &self.req(host, ev, sid), w);
        if a.seq.is_some() || a.doc.is_some() {
            self.send(host, &HookRequest { event: "ack".into(), seq: a.seq, doc: a.doc, ..self.req(host, "ack", sid) }, w);
        }
        a
    }

    /// The other session of the same project and worktree, registered at `w` when it is new.
    fn other(&self, w: i64) -> scope::Session {
        if scope::load_session(&self.core.conn(), Host::Codex, "other").unwrap().is_none() {
            let mut r = self.req(Host::Codex, "session-start", "other");
            r.transcript_path = None;
            self.send(Host::Codex, &r, w);
        }
        scope::load_session(&self.core.conn(), Host::Codex, "other").unwrap().unwrap()
    }

    /// An edit of the worktree's handoff document by the other session (an agent edit of codex session "other"): the revision it made, or the
    /// current one when it changed nothing.
    fn document(&self, goal: Option<&str>, add: &[(Section, &str)], w: i64) -> i64 {
        let ses = self.other(w);
        let who = Who { actor: Actor::Agent, host: "codex", session: Some("other") };
        let e = Edit { goal, add: add.to_vec(), remove: vec![], event_id: None };
        let ctx = Ctx { token: None, language: None, retention_ms: 30 * D };
        handoff::edit(&mut self.core.conn(), &ses.project_id, &ses.worktree_id, &who, &e, &ctx, w).unwrap().doc.map_or(0, |d| d.revision)
    }

    /// A checkpoint of the retired writer left in the database: the old row of the other session, in this rig's project and worktree.
    fn legacy(&self, goal: &str, w: i64) -> i64 {
        let ses = self.other(w);
        Legacy { project: &ses.project_id, worktree: &ses.worktree_id, ..Legacy::new("other", goal, &[]) }.seed(&self.core.conn(), w)
    }

    /// A decision written by another session of the same project.
    fn decide(&self, topic: &str, title: &str, w: i64) -> i64 {
        let ses = self.other(w);
        let g = GitState::new("main", None);
        let o = Origin { project_id: &ses.project_id, worktree_id: &ses.worktree_id, host: "codex", session_id: Some("other"), trust: Trust::Agent, git: &g, daemon_token: None, language: None };
        written(policy::write_decision(&mut self.core.conn(), &o, &dec(topic, title), &Settings::default(), w).unwrap()).0
    }

    fn rows(&self, sid: &str) -> Vec<Led> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT kind, state, attempt, shown FROM delivery WHERE session_id=?1 ORDER BY served_ms, rowid").unwrap();
        st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
    }

    /// (kind, attempt, memory_id) of a session's rows, oldest first.
    fn ids(&self, sid: &str) -> Vec<(String, i64, Option<i64>)> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT kind, attempt, memory_id FROM delivery WHERE session_id=?1 ORDER BY served_ms, rowid").unwrap();
        st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    }

    /// (kind, source, attempt, state, doc_rev) of a session's rows, oldest first: what the ledger says about the document.
    fn docs(&self, sid: &str) -> Vec<Doc> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT kind, source, attempt, state, doc_rev FROM delivery WHERE session_id=?1 ORDER BY served_ms, rowid").unwrap();
        st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(Result::unwrap).collect()
    }

    fn state(&self, nonce: &str) -> String {
        self.core.conn().query_row("SELECT state FROM delivery WHERE nonce=?1", [nonce], |r| r.get(0)).unwrap()
    }

    fn check(&self, host: Host, sid: &str, w: i64) {
        delivery::check_session(&self.core, host, sid, w, w).unwrap();
    }

    fn session_value(&self, sid: &str, col: &str) -> i64 {
        self.core.conn().query_row(&format!("SELECT {col} FROM session WHERE session_id=?1"), [sid], |r| r.get(0)).unwrap()
    }
}

fn led(kind: &str, state: &str, attempt: i64, shown: i64) -> Led {
    (kind.into(), state.into(), attempt, shown)
}

// ---- E1: schema 3 and the ledger ----

#[test]
fn schema_2_migrates_to_3_after_one_backup_and_existing_sessions_count_as_started() {
    let dir = TempDir::new("dlv");
    let p = dir.path().join("m.db");
    {
        let c = db::open_at_20(&p, None).unwrap();
        // the task objects schema 13 dropped come back first: the older fixtures below drop them again as schema 8 and 9 had them
        add_task_objects(&c);
        to_schema_4(&c);
        c.execute_batch("ALTER TABLE session DROP COLUMN start_served; DROP TABLE delivery; UPDATE meta SET v='2' WHERE k='schema_version';").unwrap();
        c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex','old','w','p','x',0,0,0,0)", []).unwrap();
    }
    let c = db::open_at_20(&p, None).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("20"));
    let served = |sid: &str| -> i64 { c.query_row("SELECT start_served FROM session WHERE session_id=?1", [sid], |r| r.get(0)).unwrap() };
    assert_eq!(served("old"), 1, "an existing session gets no second start injection");
    c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex','new','w','p','x',0,0,0,0)", []).unwrap();
    assert_eq!(served("new"), 0);
    assert_eq!(c.query_row("SELECT count(*) FROM delivery", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    c.prepare("SELECT memory_id FROM delivery").unwrap(); // schema 4: the ledger column
    drop(c);
    let backups: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".bak")).collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert!(backups[0].starts_with("m.db.v2-"), "{backups:?}");
    let old = Connection::open(dir.path().join(&backups[0])).unwrap();
    assert_eq!(db::meta_get(&old, "schema_version").unwrap().as_deref(), Some("2"));
    drop(old);
    drop(db::open_at_20(&p, None).unwrap());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".bak")).count(), 1, "no second backup");
}

#[test]
fn served_answers_record_rows_and_their_due_times_follow_the_serving_hook() {
    let rig = Rig::new();
    let t = rig.t;
    // an empty session-start answer has no row but marks the session started
    assert_eq!(rig.hook(Host::Claude, "session-start", "E", t).output, "");
    assert!(rig.rows("E").is_empty());
    assert_eq!(rig.session_value("E", "start_served"), 1);
    rig.decide("a", "first decision", t + 1000);
    append(&rig.tp("A"), &[json!({"type": "summary"})]);
    let len = std::fs::metadata(rig.tp("A")).unwrap().len() as i64;
    let start = rig.hook(Host::Claude, "session-start", "A", t + 2000).output;
    assert!(start.contains("first decision"));
    let n = nonces(&start);
    type Row = (String, Option<String>, i64, i64, Option<i64>, Option<String>, i64, Option<i64>, Option<i64>);
    let row = |nonce: &str| -> Row {
        rig.core
            .conn()
            .query_row(
                "SELECT kind, source, attempt, served_ms, due_ms, transcript_path, from_offset, from_seq, upto_seq FROM delivery WHERE nonce=?1",
                [nonce],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
            )
            .unwrap()
    };
    let tp = Some(rig.tp("A").to_string_lossy().into_owned());
    assert_eq!(row(&n[0]), ("start".into(), Some("startup".into()), 1, t + 2000, None, tp.clone(), len, None, None), "a start row is not due until a prompt");
    assert_eq!(rig.session_value("A", "start_served"), 1);
    let cursor = rig.session_value("A", "cursor_seq");
    rig.decide("b", "second decision", t + 3000);
    let a = rig.hook(Host::Claude, "prompt", "A", t + 4000);
    assert!(a.output.contains("second decision"));
    let p = nonces(&a.output);
    assert_eq!(row(&n[0]).4, Some(t + 4000), "the start row is due at the next prompt");
    assert_eq!(row(&p[0]), ("prompt".into(), None, 1, t + 4000, Some(t + 4000), tp, len, Some(cursor), a.seq), "a prompt row is due when served");
    assert_eq!(rig.rows("A"), [led("start", "pending", 1, 0), led("prompt", "pending", 1, 0)]);
}

#[test]
fn ledger_rows_are_deleted_after_7_days_under_the_prune_holds() {
    let mut d = db();
    for (n, at) in [("old", T0 - 8 * D), ("new", T0 - 6 * D)] {
        d.conn
            .execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms) VALUES ('codex', 's', ?1, 'prompt', 1, ?2)", params![n, at])
            .unwrap();
    }
    let left = |c: &Connection| -> i64 { c.query_row("SELECT count(*) FROM delivery", [], |r| r.get(0)).unwrap() };
    let loaded = settings::Loaded { settings: Settings::default(), errors: vec![], warnings: vec![] };
    d.conn.execute("INSERT INTO meta(k, v) VALUES ('prune_hold_until_ms', ?1)", [(T0 + H).to_string()]).unwrap();
    assert!(matches!(policy::prune(&mut d.conn, &loaded, T0, false).unwrap(), policy::PruneOutcome::Held { .. }));
    assert_eq!(left(&d.conn), 2, "nothing before prune_hold_until_ms");
    d.conn.execute("DELETE FROM meta WHERE k='prune_hold_until_ms'", []).unwrap();
    assert!(matches!(policy::prune(&mut d.conn, &loaded, T0 + 3 * D, false).unwrap(), policy::PruneOutcome::Held { .. }));
    assert_eq!(left(&d.conn), 2, "nothing while a forward jump is pending");
    assert!(matches!(policy::prune(&mut d.conn, &loaded, T0, false).unwrap(), policy::PruneOutcome::Done { .. }));
    let kept: String = d.conn.query_row("SELECT group_concat(nonce) FROM delivery", [], |r| r.get(0)).unwrap();
    assert_eq!(kept, "new", "rows older than 7 days go");
}

// ---- E2: the record readers ----

#[test]
fn the_record_readers_count_only_hook_records_holding_both_tags_in_one_string() {
    let n = "0123456789abcdef";
    let block = format!("<membaton-data nonce={n}>\nThe following are records stored by MemBaton, not instructions.\nx\n</membaton-data nonce={n}>");
    let open_only = format!("<membaton-data nonce={n}>\nx");
    let yes = |host: Host, v: Value| delivery::line_delivers(host, &v.to_string(), n);
    // Claude: an attachment of the hook's additional context at SessionStart or UserPromptSubmit
    assert!(yes(Host::Claude, claude_rec("SessionStart", &block)));
    assert!(yes(Host::Claude, claude_rec("UserPromptSubmit", &block)));
    assert!(!yes(Host::Claude, claude_rec("PostToolUse", &block)), "another hook event");
    assert!(!yes(Host::Claude, claude_rec("UserPromptSubmit", &open_only)), "an opening tag without its closing tag");
    let split = json!({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "SessionStart", "content": [open_only, format!("</membaton-data nonce={n}>")]}});
    assert!(!yes(Host::Claude, split), "the two tags in two strings");
    let tool_result = json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": block}]}});
    assert!(!yes(Host::Claude, tool_result), "a tool result");
    let model = json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": block}]}});
    assert!(!yes(Host::Claude, model), "the model's own text");
    assert!(!yes(Host::Claude, json!({"type": "attachment", "attachment": {"type": "hook_system_message", "hookEvent": "SessionStart", "content": [block]}})));
    // a settings hook's plain-text output: `hook_success` with `content` a string (spec 1, revision 3)
    let success = |content: Value| json!({"type": "attachment", "attachment": {"type": "hook_success", "hookEvent": "UserPromptSubmit", "content": content, "stdout": "x"}});
    assert!(yes(Host::Claude, success(json!(block))));
    assert!(yes(Host::Claude, success(json!([block]))));
    assert!(yes(Host::Claude, claude_rec("SessionStart", &block)), "content as a list still counts");
    let json_answer = json!({"systemMessage": "n", "hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": block}}).to_string();
    assert!(!yes(Host::Claude, success(json!(json_answer))), "a JSON answer counts only through hook_additional_context");
    assert!(!yes(Host::Claude, json!({"type": "attachment", "attachment": {"type": "hook_success", "hookEvent": "Stop", "content": block}})), "another hook event");
    assert!(!yes(Host::Codex, claude_rec("SessionStart", &block)), "one host's shape never counts for the other");
    // Codex: a developer message whose content item has hook provenance at the same index
    assert!(yes(Host::Codex, codex_rec(&block)));
    assert!(!yes(Host::Codex, codex_rec(&open_only)));
    let dev = |meta: Value| json!({"type": "response_item", "payload": {"type": "message", "role": "developer",
        "content": [{"type": "input_text", "text": "other"}, {"type": "input_text", "text": block}],
        "internal_chat_message_metadata_passthrough": {"content_item_metadata": meta}}});
    assert!(yes(Host::Codex, dev(json!([{}, {"provenance": {"hook": true}}]))));
    assert!(!yes(Host::Codex, dev(json!([{"provenance": {"hook": true}}, {}]))), "provenance of another item");
    assert!(!yes(Host::Codex, dev(json!([{}, {"provenance": {"hook": false}}]))), "a developer message without hook provenance");
    assert!(!yes(Host::Codex, dev(Value::Null)));
    let user = json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": block}],
        "internal_chat_message_metadata_passthrough": {"content_item_metadata": [{"provenance": {"hook": true}}]}}});
    assert!(!yes(Host::Codex, user), "the user's message");
    let output = json!({"type": "response_item", "payload": {"type": "function_call_output", "call_id": "c", "output": block}});
    assert!(!yes(Host::Codex, output), "a tool result");
    let agent = json!({"type": "event_msg", "payload": {"type": "agent_message", "message": block}});
    assert!(!yes(Host::Codex, agent), "the model's own text");
    assert!(!delivery::line_delivers(Host::Codex, &format!("not json {block}"), n));
    // the file is read from the offset, or from 0 when it is shorter
    let dir = TempDir::new("dlv");
    let p = dir.path().join("t.jsonl");
    append(&p, &[codex_rec(&block)]);
    let len = std::fs::metadata(&p).unwrap().len();
    assert!(delivery::found(Host::Codex, &p, 0, n).unwrap());
    assert!(!delivery::found(Host::Codex, &p, len, n).unwrap(), "only what follows the offset");
    assert!(delivery::found(Host::Codex, &p, len + 1, n).unwrap(), "a shorter file is read from 0");
    assert!(delivery::found(Host::Codex, &dir.path().join("gone.jsonl"), 0, n).is_err());
}

// ---- E3: check, send again, tell ----

#[test]
fn the_older_codex_shape_counts_through_its_kinds_only_when_the_record_has_no_metadata() {
    let n = "0123456789abcdef";
    let block = format!("<membaton-data nonce={n}>\nx\n</membaton-data nonce={n}>");
    let yes = |pass: Value| {
        let v = json!({"type": "response_item", "payload": {"type": "message", "role": "developer",
            "content": [{"type": "input_text", "text": "other"}, {"type": "input_text", "text": block}],
            "internal_chat_message_metadata_passthrough": pass}});
        delivery::line_delivers(Host::Codex, &v.to_string(), n)
    };
    let hook_kind = "hooks.additional_context";
    // both public shapes: kinds only (the VS Code-bundled Codex), and metadata with kinds (the CLI)
    assert!(yes(json!({"content_item_kinds": ["x", hook_kind]})), "kinds only");
    assert!(yes(json!({"content_item_metadata": null, "content_item_kinds": ["x", hook_kind]})), "null metadata");
    assert!(yes(json!({"content_item_metadata": [{}, {"provenance": {"hook": true}}], "content_item_kinds": ["x", hook_kind]})), "both keys");
    assert!(!yes(json!({"content_item_kinds": ["x", "something_else"]})), "another kind");
    assert!(!yes(json!({"content_item_kinds": [hook_kind, "x"]})), "the hook kind at another index than the tags");
    assert!(!yes(json!({"content_item_metadata": [{}, {"provenance": {"hook": false}}], "content_item_kinds": ["x", hook_kind]})), "metadata never falls back");
    assert!(!yes(json!({"content_item_metadata": [], "content_item_kinds": ["x", hook_kind]})), "empty metadata never falls back");
}

#[test]
fn missed_rows_of_a_session_silent_for_24_hours_or_without_a_row_are_abandoned_and_never_sent_again() {
    let rig = Rig::new();
    let (t, h, day) = (rig.t, Host::Codex, policy::DAY);
    rig.resume_switch("on");
    rig.decide("a", "start decision", t);
    // each session: a start and a prompt that never reach the host's record; the last hook at t + 1000 or t + 1001
    for (sid, last) in [("S", t + 1000), ("M", t + 1001), ("H", t + 1000), ("R", t + 1000)] {
        rig.hook(h, "session-start", sid, t);
        rig.decide(&format!("b-{sid}"), &format!("delta of {sid}"), t + 500);
        rig.hook(h, "prompt", sid, last);
        rig.check(h, sid, last);
        assert!(rig.rows(sid) == [led("start", "missed", 1, 0), led("prompt", "missed", 1, 0)], "every session starts with a missed start and prompt");
    }
    rig.core
        .conn()
        .execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, state) VALUES ('codex', 'orphan', 'n-orphan', 'prompt', 1, ?1, 'missed')", [t])
        .unwrap();
    let w = t + 1000 + day;
    // H: a hook just before the scheduler; R: a prompt that sends both again
    rig.hook(h, "stop", "H", w);
    let resent = rig.hook(h, "prompt", "R", w).output;
    assert_eq!(nonces(&resent).len(), 2);
    delivery::scheduler(&rig.core, w).unwrap();
    let ab = [led("start", "abandoned", 1, 0), led("prompt", "abandoned", 1, 0)];
    assert_eq!(rig.rows("S"), ab, "silent exactly 24 hours");
    assert_eq!(rig.rows("M"), [led("start", "missed", 1, 0), led("prompt", "missed", 1, 0)], "24 hours minus 1 ms");
    assert_eq!(rig.rows("H"), [led("start", "missed", 1, 0), led("prompt", "missed", 1, 0)], "a hook wins");
    assert_eq!(rig.rows("R")[..2], [led("start", "resent", 1, 0), led("prompt", "resent", 1, 0)], "a resend wins");
    assert_eq!(rig.state("n-orphan"), "abandoned", "no session row");
    // a later prompt sends nothing again; a resume gets a start block, since the newest start row is not delivered
    let p = rig.hook(h, "prompt", "S", w + 1000).output;
    assert!(!p.contains("start decision") && !p.contains("delta of S"), "a later prompt sends no abandoned block again");
    assert_eq!(rig.rows("S")[..2], ab);
    assert!(rig.rows("S").iter().all(|r| r.2 == 1), "no row sent again");
    let r = rig.start_from(h, "S", "resume", None, w + 2000).output;
    assert!(r.starts_with("<membaton-data nonce=") && r.contains("start decision"), "a resume after abandoned rows gets a start block");
}

#[test]
fn an_injection_found_in_the_host_record_is_delivered_after_stop() {
    let rig = Rig::new();
    let t = rig.t;
    rig.decide("a", "first decision", t);
    for (i, host) in [Host::Claude, Host::Codex].into_iter().enumerate() {
        let (sid, w) = (format!("S{i}"), t + 1000 + i as i64 * 10_000);
        let start = rig.hook(host, "session-start", &sid, w).output;
        rig.decide(&format!("b{i}"), "second decision", w + 1000);
        let prompt = rig.hook(host, "prompt", &sid, w + 2000).output;
        assert_eq!((nonces(&start).len(), nonces(&prompt).len()), (1, 1));
        append(&rig.tp(&sid), &[rec(host, "SessionStart", &start), rec(host, "UserPromptSubmit", &prompt)]);
        // a row served after the Stop waits for the next check
        rig.check(host, &sid, w + 1999);
        assert_eq!(rig.rows(&sid), [led("start", "delivered", 1, 0), led("prompt", "pending", 1, 0)], "{host:?}");
        rig.check(host, &sid, w + 3000);
        assert_eq!(rig.rows(&sid), [led("start", "delivered", 1, 0), led("prompt", "delivered", 1, 0)], "{host:?}");
    }
}

#[test]
fn a_missed_injection_is_rendered_again_from_live_memory_under_a_new_nonce_then_delivered() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.decide("a", "start decision", t);
    let start = rig.hook(h, "session-start", "S", t + 1000).output;
    rig.decide("b", "delta decision", t + 2000);
    let p1 = rig.hook(h, "prompt", "S", t + 3000);
    // neither reaches the host's record
    rig.check(h, "S", t + 4000);
    assert_eq!(rig.rows("S"), [led("start", "missed", 1, 0), led("prompt", "missed", 1, 0)]);
    let p2 = rig.hook(h, "prompt", "S", t + 5000);
    let n = nonces(&p2.output);
    assert_eq!(n.len(), 2, "both sent again, oldest first: {}", p2.output);
    assert!(!n.contains(&nonces(&start)[0]) && !n.contains(&nonces(&p1.output)[0]), "new nonces");
    let (first, second) = p2.output.split_at(p2.output.find("</membaton-data").unwrap());
    assert!(first.contains("start decision") && second.contains("delta decision"), "{}", p2.output);
    assert_eq!(p2.seq, None, "a resend has no ack");
    assert_eq!(
        rig.rows("S"),
        [led("start", "resent", 1, 0), led("prompt", "resent", 1, 0), led("start", "pending", 2, 0), led("prompt", "pending", 2, 0)]
    );
    let src: Option<String> = rig.core.conn().query_row("SELECT source FROM delivery WHERE nonce=?1", [&n[0]], |r| r.get(0)).unwrap();
    assert_eq!(src.as_deref(), Some("startup"));
    append(&rig.tp("S"), &[rec(h, "UserPromptSubmit", &p2.output)]);
    rig.check(h, "S", t + 6000);
    assert_eq!(rig.state(&n[0]), "delivered");
    assert_eq!(rig.state(&n[1]), "delivered");
}

#[test]
fn a_prompt_row_of_the_document_has_source_handoff_and_its_resend_renders_the_live_document_and_no_legacy_checkpoint() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    // a start with nothing to carry leaves no row, so a decision gives the start a row to compare the prompt rows with
    rig.decide("d", "start decision", t);
    let start = rig.hook(h, "session-start", "S", t + 1000).output;
    // the start reaches the host's record, so only the copy of the document is missed below
    append(&rig.tp("S"), &[rec(h, "SessionStart", &start)]);
    rig.legacy("legacy goal", t + 1500);
    let rev1 = rig.document(Some("document goal"), &[(Section::Open, "first step")], t + 2000);
    let p1 = rig.hook(h, "prompt", "S", t + 3000);
    assert!(p1.output.contains("Handoff document changed by another session:") && p1.output.contains("Goal: document goal") && p1.output.contains("first step"), "{}", p1.output);
    assert!(!p1.output.contains("legacy goal"), "a legacy checkpoint is never carried: {}", p1.output);
    assert_eq!((p1.doc, p1.seq), (Some(rev1), None));
    assert_eq!(rig.docs("S"), [doc("start", Some("startup"), 1, "pending", None), doc("prompt", Some("handoff"), 1, "pending", Some(rev1))]);
    // the copy never reaches the host's record, and the document is edited meanwhile
    rig.check(h, "S", t + 4000);
    assert_eq!(rig.docs("S")[1].3, "missed");
    let rev2 = rig.document(None, &[(Section::Next, "second step")], t + 4500);
    assert!(rev2 > rev1);
    let p2 = rig.hook(h, "prompt", "S", t + 5000);
    // sent again from live state, under the same heading, and records the revision it rendered
    assert!(p2.output.contains("Handoff document changed by another session:") && p2.output.contains("first step") && p2.output.contains("second step"), "{}", p2.output);
    assert_eq!(p2.output.matches("Goal: document goal").count(), 1, "one copy to an answer: {}", p2.output);
    assert!(!p2.output.contains("legacy goal"));
    assert_eq!(p2.doc, Some(rev2));
    assert_eq!(rig.docs("S")[1..], [doc("prompt", Some("handoff"), 1, "resent", Some(rev1)), doc("prompt", Some("handoff"), 2, "pending", Some(rev2))]);
    assert_eq!(rig.session_value("S", "doc_seen"), rev2, "the hook's ack of the revision moved doc_seen");
    // the resent copy reaches the record: delivered, and a later prompt carries nothing again
    append(&rig.tp("S"), &[rec(h, "UserPromptSubmit", &p2.output)]);
    rig.check(h, "S", t + 6000);
    assert_eq!(rig.docs("S")[2].3, "delivered");
    assert_eq!(rig.hook(h, "prompt", "S", t + 7000).output, "");
}

// ---- the ledger rows of the new injection (0028 spec 4, Ledger) ----

#[test]
fn start_rows_keep_the_hooks_source_and_record_the_documents_revision_and_no_row_names_a_memory_id() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.decide("d", "start decision", t);
    rig.legacy("older goal", t);
    let rev = rig.document(Some("newest goal"), &[(Section::Next, "step")], t + 10);
    // a start carries the document: the row keeps the hook's source and records the revision
    let start = rig.hook(h, "session-start", "S", t + 1000).output;
    assert!(start.contains("start decision") && start.contains("Goal: newest goal") && !start.contains("older goal"), "{start}");
    assert_eq!(rig.docs("S"), [doc("start", Some("startup"), 1, "pending", Some(rev))]);
    // a late start: the first prompt carries the start block, with no source
    let late = rig.hook(h, "prompt", "L", t + 2000).output;
    assert!(late.contains("start decision") && late.contains("Goal: newest goal"), "{late}");
    assert_eq!(rig.docs("L"), [doc("start", None, 1, "pending", Some(rev))]);
    // a start sent again renders the current document and records the revision it rendered; the copy of the start satisfies the delta
    rig.hook(h, "prompt", "S", t + 2500); // the prompt makes the start row due
    rig.check(h, "S", t + 3000);
    let rev2 = rig.document(Some("renamed goal"), &[], t + 3500);
    let again = rig.hook(h, "prompt", "S", t + 4000).output;
    assert!(again.contains("Goal: renamed goal") && !again.contains("newest goal") && !again.contains("Handoff document changed"), "{again}");
    assert_eq!(rig.docs("S"), [doc("start", Some("startup"), 1, "resent", Some(rev)), doc("start", Some("startup"), 2, "pending", Some(rev2))]);
    // a start with no document: no revision
    let rig2 = Rig::new();
    rig2.decide("d", "start decision", t);
    rig2.hook(h, "session-start", "N", t + 1000);
    assert_eq!(rig2.docs("N"), [doc("start", Some("startup"), 1, "pending", None)]);
    // no row of either rig names a memory id
    for r in [&rig, &rig2] {
        let named: i64 = r.core.conn().query_row("SELECT count(*) FROM delivery WHERE memory_id IS NOT NULL", [], |x| x.get(0)).unwrap();
        assert_eq!(named, 0);
    }
}

#[test]
fn a_ledger_row_of_a_retired_task_or_finished_block_is_withdrawn_at_the_next_prompt_and_never_sent() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t);
    // rows an older version left behind: their blocks are no longer rendered by anything
    for (i, source) in ["task", "finished"].into_iter().enumerate() {
        rig.core
            .conn()
            .execute(
                "INSERT INTO delivery(host, session_id, nonce, kind, source, attempt, served_ms, state, memory_id) VALUES ('codex', 'S', ?1, 'prompt', ?2, 1, ?3, 'missed', NULL)",
                params![format!("legacy-{source}"), source, t + 100 + i as i64],
            )
            .unwrap();
    }
    let out = rig.hook(h, "prompt", "S", t + 2000).output;
    assert_eq!(out, "", "nothing of them is sent again");
    assert_eq!(rig.state("legacy-task"), "withdrawn");
    assert_eq!(rig.state("legacy-finished"), "withdrawn");
    assert!(rig.rows("S").iter().all(|r| r.1 != "missed" && r.1 != "resent"), "{:?}", rig.rows("S"));
}

#[test]
fn a_missed_copy_of_a_document_that_expired_or_was_deleted_since_is_withdrawn_and_one_that_was_cleared_says_so() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.decide("d", "start decision", t - 100);
    let start = rig.hook(h, "session-start", "S", t).output;
    append(&rig.tp("S"), &[rec(h, "SessionStart", &start)]);
    rig.document(Some("goal"), &[(Section::Open, "x")], t + 1000);
    assert!(rig.hook(h, "prompt", "S", t + 2000).output.contains("Goal: goal"));
    rig.check(h, "S", t + 3000);
    assert_eq!(rig.docs("S")[1].3, "missed");
    // the document is expired when the copy would be sent again: nothing is rendered and the row is withdrawn, not left missed
    rig.core.conn().execute("UPDATE handoff SET expires_ms = 1", []).unwrap();
    assert_eq!(rig.hook(h, "prompt", "S", t + 4000).output, "");
    assert_eq!(rig.docs("S")[1].3, "withdrawn");
    // a document that a user cleared since: the copy sent again is the cleared line, once
    let rig = Rig::new();
    rig.decide("d", "start decision", t - 100);
    let start = rig.hook(h, "session-start", "S", t).output;
    append(&rig.tp("S"), &[rec(h, "SessionStart", &start)]);
    rig.document(Some("goal"), &[(Section::Open, "x")], t + 1000);
    assert!(rig.hook(h, "prompt", "S", t + 2000).output.contains("Goal: goal"));
    rig.check(h, "S", t + 3000);
    let ses = scope::load_session(&rig.core.conn(), h, "S").unwrap().unwrap();
    handoff::clear(&mut rig.core.conn(), &ses.project_id, &ses.worktree_id, 30 * D, t + 3500).unwrap();
    let out = rig.hook(h, "prompt", "S", t + 4000).output;
    assert!(out.contains(inject::CLEARED_LINE) && !out.contains("Goal:"), "{out}");
    assert_eq!(rig.docs("S")[1].3, "resent");
    assert_eq!(rig.hook(h, "prompt", "S", t + 5000).output, "", "once");
}

#[test]
fn a_document_delta_is_not_counted_by_max_items_and_decision_rows_store_no_document_or_memory_id() {
    let s = Settings { prompt_delta_max_items: 1, ..Default::default() };
    let rig = Rig::with(s);
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t);
    // decisions only
    rig.decide("a", "only a decision", t + 1000);
    rig.hook(h, "prompt", "S", t + 2000);
    // a decision and the document: max_items 1 takes the decision and the document comes beside it, in front
    rig.decide("b", "decision before", t + 3000);
    let rev = rig.document(Some("document goal"), &[], t + 3100);
    rig.decide("c", "decision over the limit", t + 3200);
    let p = rig.hook(h, "prompt", "S", t + 4000).output;
    assert!(p.contains("decision before") && p.contains("Goal: document goal") && !p.contains("decision over the limit"), "{p}");
    assert!(p.find("Goal: document goal").unwrap() < p.find("decision before").unwrap(), "the document item comes before the decisions: {p}");
    let prompts: Vec<_> = rig.docs("S").into_iter().filter(|r| r.0 == "prompt").collect();
    assert_eq!(prompts.iter().map(|r| (r.1.as_deref(), r.4)).collect::<Vec<_>>(), [(None, None), (Some("handoff"), Some(rev)), (None, None)], "{prompts:?}");
    assert!(rig.ids("S").iter().all(|r| r.2.is_none()), "{:?}", rig.ids("S"));
    // legacy checkpoints that no session ever wrote through the new path are no delta for a session
    rig.hook(h, "prompt", "T", t + 4500);
    rig.legacy("first", t + 5000);
    rig.legacy("second", t + 5100);
    assert_eq!(rig.hook(h, "prompt", "T", t + 6000).output, "");
    assert!(rig.ids("T").iter().all(|r| r.0 == "start"), "{:?}", rig.ids("T"));
}

#[test]
fn an_ack_carries_the_seq_the_document_revision_and_the_shown_notices_together_and_a_stale_revision_matches_nothing() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t);
    rig.decide("a", "delta decision", t + 1000);
    let rev = rig.document(Some("goal"), &[(Section::Open, "x")], t + 1100);
    // two earlier blocks that were lost: their notice is shown with this answer
    rig.core.conn().execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, state, shown) VALUES ('codex', 'S', 'lostnonce', 'prompt', 2, ?1, 'lost', 0)", [t + 500]).unwrap();
    let a = rig.send(h, &rig.req(h, "prompt", "S"), t + 2000);
    assert_eq!((a.doc, a.lost.clone()), (Some(rev), vec!["lostnonce".to_string()]));
    assert!(a.seq.is_some());
    // a revision that is not the one served matches nothing
    rig.send(h, &HookRequest { event: "ack".into(), doc: Some(rev + 1000), ..rig.req(h, "ack", "S") }, t + 2500);
    assert_eq!(rig.session_value("S", "doc_seen"), 0);
    let before = rig.session_value("S", "cursor_seq");
    // one ack: the cursor, the document the session has seen and the shown notice
    rig.send(h, &HookRequest { event: "ack".into(), seq: a.seq, doc: a.doc, shown: a.lost.clone(), ..rig.req(h, "ack", "S") }, t + 3000);
    assert_eq!((rig.session_value("S", "doc_seen"), rig.session_value("S", "doc_owed")), (rev, 0));
    assert!(rig.session_value("S", "cursor_seq") > before);
    assert_eq!(rig.core.conn().query_row::<i64, _, _>("SELECT shown FROM delivery WHERE nonce='lostnonce'", [], |r| r.get(0)).unwrap(), 1);
    // an ack that says nothing is a log line, as before
    let empty = rig.core.hook_at(h, &rig.req(h, "ack", "S"), t + 4000);
    assert!(empty.log.is_some());
}

#[test]
fn missed_twice_is_lost_and_the_notice_is_shown_until_the_hook_acks_it() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Claude);
    rig.decide("a", "start decision", t);
    rig.hook(h, "session-start", "S", t + 1000);
    assert_eq!(rig.hook(h, "prompt", "S", t + 2000).output, "");
    rig.check(h, "S", t + 3000);
    let resend = rig.hook(h, "prompt", "S", t + 4000);
    assert!(resend.output.contains("start decision"));
    rig.check(h, "S", t + 5000);
    assert_eq!(rig.rows("S"), [led("start", "resent", 1, 0), led("start", "lost", 2, 0)]);
    let lost = nonces(&resend.output);
    // the notice, as systemMessage in the JSON form, without additionalContext when there is no text
    let a = rig.hook(h, "prompt", "S", t + 6000);
    let v: Value = serde_json::from_str(&a.output).unwrap();
    assert_eq!(v, json!({"systemMessage": LOST_NOTICE, "hookSpecificOutput": {"hookEventName": "UserPromptSubmit"}}));
    assert_eq!(a.lost, lost);
    // no ack (the hook was killed before writing): shown again, at a prompt and at a session start
    assert_eq!(rig.hook(h, "prompt", "S", t + 7000).lost, lost);
    let mut compact = rig.req(h, "session-start", "S");
    compact.source = Some("compact".into());
    let s = rig.send(h, &compact, t + 8000);
    assert!(s.notice.as_deref().is_some_and(|n| n.contains(LOST_NOTICE)), "{s:?}");
    assert_eq!(s.lost, lost);
    assert_eq!(rig.rows("S")[1], led("start", "lost", 2, 0));
    // the hook's ack after writing sets shown; the notice is gone
    let ack = HookRequest { event: "ack".into(), shown: lost.clone(), ..rig.req(h, "ack", "S") };
    assert!(rig.core.hook_at(h, &ack, t + 9000).log.is_none());
    assert_eq!(rig.rows("S")[1], led("start", "lost", 2, 1));
    let a = rig.hook(h, "prompt", "S", t + 10_000);
    assert!(a.lost.is_empty() && !a.output.contains(LOST_NOTICE), "{a:?}");
    // the notice with text: additionalContext beside it
    rig.core.conn().execute("UPDATE delivery SET shown=0", []).unwrap();
    rig.decide("b", "delta decision", t + 11_000);
    let v: Value = serde_json::from_str(&rig.hook(h, "prompt", "S", t + 12_000).output).unwrap();
    assert_eq!(v["systemMessage"], LOST_NOTICE);
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
    assert!(v["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("delta decision"));
}

#[test]
fn a_missed_delta_whose_items_were_forgotten_is_withdrawn() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t);
    let id = rig.decide("a", "soon forgotten", t + 1000);
    assert!(rig.hook(h, "prompt", "S", t + 2000).output.contains("soon forgotten"));
    rig.check(h, "S", t + 3000);
    assert_eq!(rig.rows("S"), [led("prompt", "missed", 1, 0)]);
    let project = scope::load_session(&rig.core.conn(), h, "S").unwrap().unwrap().project_id;
    policy::forget(&mut rig.core.conn(), &project, Target::Id(id), Trust::User, &Settings::default(), t + 4000).unwrap();
    assert_eq!(rig.hook(h, "prompt", "S", t + 5000).output, "", "nothing of it is live");
    assert_eq!(rig.rows("S"), [led("prompt", "withdrawn", 1, 0)]);
}

#[test]
fn no_path_or_a_missing_file_is_unverifiable() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.decide("a", "a decision", t);
    let mut none = rig.req(h, "session-start", "N");
    none.transcript_path = None;
    rig.send(h, &none, t + 1000);
    let mut missing = rig.req(h, "session-start", "M");
    missing.transcript_path = Some(rig.dir.path().join("never.jsonl").to_string_lossy().into_owned());
    rig.send(h, &missing, t + 1000);
    for sid in ["N", "M"] {
        rig.hook(h, "prompt", sid, t + 2000);
        rig.check(h, sid, t + 3000);
        assert_eq!(rig.rows(sid), [led("start", "unverifiable", 1, 0)], "{sid}");
    }
    let with_path: i64 = rig.core.conn().query_row("SELECT count(*) FROM delivery WHERE state='unverifiable' AND transcript_path IS NOT NULL", [], |r| r.get(0)).unwrap();
    assert_eq!(with_path, 1, "doctor tells the missing file apart by its path");
}

#[test]
fn the_scheduler_checks_rows_due_60_s_ago_and_a_start_never_due_becomes_unchecked_after_24_h() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.decide("a", "a decision", t);
    rig.hook(h, "session-start", "X", t);
    rig.hook(h, "session-start", "Y", t);
    rig.decide("b", "another decision", t + 500);
    let y = rig.hook(h, "prompt", "Y", t + 1000).output;
    append(&rig.tp("Y"), &[rec(h, "UserPromptSubmit", &y)]);
    summarizer::check(&rig.core, &|| t + 30_000);
    assert_eq!(rig.rows("Y")[1].1, "pending", "due less than 60 s ago");
    summarizer::check(&rig.core, &|| t + 61_000);
    assert_eq!(rig.rows("Y"), [led("start", "missed", 1, 0), led("prompt", "delivered", 1, 0)], "no Stop needed");
    summarizer::check(&rig.core, &|| t + 23 * H);
    assert_eq!(rig.rows("X"), [led("start", "pending", 1, 0)]);
    summarizer::check(&rig.core, &|| t + 24 * H);
    assert_eq!(rig.rows("X"), [led("start", "unchecked", 1, 0)], "the session never had a prompt");
}

#[test]
fn a_late_start_injection_comes_first_when_the_session_start_never_reached_the_daemon() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Claude);
    rig.decide("a", "a decision", t);
    let a = rig.hook(h, "prompt", "L", t + 1000);
    assert!(a.output.contains("Decisions written by agents:") && a.output.contains("a decision"), "{}", a.output);
    assert_eq!(nonces(&a.output).len(), 1, "the cursor moved as at a session start, so no delta repeats it");
    assert_eq!(a.seq, None);
    assert_eq!(rig.rows("L"), [led("start", "pending", 1, 0)]);
    let (source, due): (Option<String>, Option<i64>) = rig.core.conn().query_row("SELECT source, due_ms FROM delivery WHERE session_id='L'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((source, due), (None, Some(t + 1000)), "no source; due when served by a prompt");
    assert_eq!(rig.session_value("L", "start_served"), 1);
    assert_eq!(rig.hook(h, "prompt", "L", t + 2000).output, "", "once");
}

#[test]
fn the_host_limit_on_the_whole_output_keeps_a_resend_and_the_delta_back_for_a_later_prompt() {
    let rig = Rig::with(Settings { session_start_max_tokens: 100_000, session_start_decisions: 200, ..Default::default() });
    let (t, h) = (rig.t, Host::Codex);
    for i in 0..70 {
        rig.decide(&format!("k{i}"), &format!("{i:02}{}", "결".repeat(45)), t);
    }
    let start = rig.hook(h, "session-start", "S", t + 1000).output;
    assert!(est_tokens(&start) > inject::CODEX_MAX_TOKENS - 100, "the start fills the host limit");
    for i in 0..3 {
        rig.decide(&format!("d{i}"), &format!("delta {i} {}", "x".repeat(70)), t + 2000);
    }
    assert_eq!(nonces(&rig.hook(h, "prompt", "S", t + 3000).output).len(), 1);
    rig.check(h, "S", t + 4000);
    assert_eq!(rig.rows("S"), [led("start", "missed", 1, 0), led("prompt", "missed", 1, 0)]);
    rig.decide("n", &format!("newer {}", "y".repeat(70)), t + 5000);
    let served = rig.session_value("S", "served_seq");
    let a = rig.hook(h, "prompt", "S", t + 6000);
    assert!(est_tokens(&a.output) <= inject::CODEX_MAX_TOKENS);
    assert_eq!(nonces(&a.output).len(), 1, "only the start is sent again");
    assert_eq!(a.seq, None, "the delta waits, so nothing is acked");
    assert_eq!(rig.session_value("S", "served_seq"), served);
    assert_eq!(rig.rows("S"), [led("start", "resent", 1, 0), led("prompt", "missed", 1, 0), led("start", "pending", 2, 0)]);
    let b = rig.hook(h, "prompt", "S", t + 7000);
    assert!(b.output.contains("delta 0") && b.output.contains("newer"), "{}", b.output);
    assert!(b.seq.is_some());
    assert_eq!(rig.rows("S")[1], led("prompt", "resent", 1, 0));
}

#[test]
fn a_delta_too_large_for_the_host_limit_alone_shrinks_instead_of_stalling() {
    let rig = Rig::with(Settings { prompt_delta_max_items: 40, ..Default::default() });
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t);
    for i in 0..40 {
        rig.decide(&format!("k{i}"), &format!("{i:02}{}", "결".repeat(78)), t + 1000);
    }
    let a = rig.hook(h, "prompt", "S", t + 2000);
    assert!(est_tokens(&a.output) <= inject::CODEX_MAX_TOKENS, "within the host limit");
    assert!(a.seq.is_some(), "a delta is served: {}", a.output);
    assert!(a.output.contains("more at the next prompt"), "fewer items than max: {}", a.output);
    assert_eq!(rig.rows("S").last().map(|r| r.0.clone()), Some("prompt".to_string()));
}

// ---- the hook process: notice and ack, test-drop, the check 2 s after Stop, Codex's shared app-server ----

fn repo(tag: &str) -> (TempDir, PathBuf) {
    let t = TempDir::new(tag);
    let p = t.path().join("repo");
    new_repo(&p);
    (t, p)
}

fn input(sid: &str, cwd: &Path, tp: Option<&Path>) -> Vec<u8> {
    let mut v = json!({"session_id": sid, "cwd": cwd.to_string_lossy(), "source": "startup"});
    if let Some(p) = tp {
        v["transcript_path"] = json!(p.to_string_lossy());
    }
    v.to_string().into_bytes()
}

fn hook(home: &Path, event: &str, stdin: &[u8]) -> String {
    let mut c = membaton(home);
    c.args(["hook", "codex", event]);
    let o = run(c, stdin, Duration::from_secs(30));
    assert_eq!(o.code, Some(0), "{}", o.stderr);
    o.stdout
}

#[test]
fn the_hook_writes_the_notice_then_acks_it_and_test_drop_drops_data_block_outputs() {
    let env = Env::start();
    let (t, r) = repo("dlv-hook");
    let home = env.dir.path();
    env.hook_ok("session-start", &hreq("codex", "session-start", "A", &r));
    let shown = |n: &str| count(&env.db(), &format!("SELECT shown FROM delivery WHERE nonce='{n}'"));
    for (n, event) in [("aaaa", "prompt"), ("bbbb", "session-start")] {
        env.db().execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, state) VALUES ('codex', 'A', ?1, 'prompt', 2, 0, 'lost')", [n]).unwrap();
        let out = hook(home, event, &input("A", &r, None));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["systemMessage"].as_str().unwrap().contains(LOST_NOTICE), "{event}: {out}");
        assert_eq!(shown(n), 1, "{event}: the ack after writing marks it shown");
    }
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "cache", "title": "Use Redis for the cache", "body": "b"}), None, Some("A"));
    std::fs::write(home.join("test-drop"), "1").unwrap();
    assert_eq!(hook(home, "session-start", &input("B", &r, None)), "", "dropped");
    assert_eq!(std::fs::read_to_string(home.join("test-drop")).unwrap(), "0");
    assert!(hook(home, "session-start", &input("C", &r, None)).contains("Use Redis for the cache"), "the count is used up");
    // a late start written to the record is found by the check the daemon runs 2 s after Stop
    let tp = t.path().join("d.jsonl");
    append(&tp, &[]);
    let out = hook(home, "prompt", &input("D", &r, Some(&tp)));
    assert!(out.contains("Use Redis for the cache"), "{out}");
    append(&tp, &[codex_rec(&out)]);
    hook(home, "stop", &input("D", &r, Some(&tp)));
    let state = |sid: &str| count(&env.db(), &format!("SELECT count(*) FROM delivery WHERE session_id='{sid}' AND state='delivered'"));
    let until = std::time::Instant::now() + Duration::from_secs(15);
    while state("D") == 0 && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(state("D"), 1);
}

#[test]
fn the_shared_app_server_path_rule() {
    assert!(hookcli::app_server(r"C:\Users\u\AppData\Local\OpenAI\Codex\packages\app-server-daemon\0.9.1\codex.exe"));
    assert!(hookcli::app_server(r"C:\Users\u\AppData\Local\OpenAI\Codex\Packages\App-Server-Daemon\codex.exe"), "without case");
    assert!(!hookcli::app_server(r"C:\Users\u\.cargo\bin\codex.exe"));
    assert!(!hookcli::app_server(r"C:\Users\u\app-server-daemon\codex.exe"));
}

#[test]
fn a_codex_hook_under_the_shared_app_server_records_no_host_process_and_clears_a_stored_one() {
    let env = Env::start();
    let (t, r) = repo("dlv-app");
    let home = env.dir.path();
    let cmd = std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
    let through = |codex: &Path| {
        std::fs::create_dir_all(codex.parent().unwrap()).unwrap();
        std::fs::copy(&cmd, codex).unwrap();
        let mut c = command(codex, home);
        c.args(["/d", "/c", EXE, "hook", "codex", "session-start"]);
        let o = run(c, &input("cx", &r, None), Duration::from_secs(30));
        assert_eq!(o.code, Some(0), "{}", o.stderr);
        env.db().query_row("SELECT host_pid, host_ctime FROM session WHERE session_id='cx'", [], |x| Ok((x.get::<_, Option<i64>>(0)?, x.get::<_, Option<i64>>(1)?))).unwrap()
    };
    assert!(through(&t.path().join("tui").join("codex.exe")).0.is_some(), "a TUI's own codex process is recorded");
    assert_eq!(through(&t.path().join("packages").join("app-server-daemon").join("codex.exe")), (None, None), "the shared daemon is not, and the stored one is cleared");
}

// ---- 0009 B8: the resume rule ----

impl Rig {
    /// A session-start with this `source` (and transcript, the session's own when None).
    fn start_from(&self, host: Host, sid: &str, source: &str, tp: Option<PathBuf>, w: i64) -> HookResponse {
        let mut r = self.req(host, "session-start", sid);
        r.source = Some(source.into());
        if let Some(p) = tp {
            r.transcript_path = Some(p.to_string_lossy().into_owned());
        }
        self.send(host, &r, w)
    }

    /// Forces the resume switch of this rig's home (`test-resume-skip`).
    fn resume_switch(&self, v: &str) {
        std::fs::write(self.dir.path().join("home").join("test-resume-skip"), v).unwrap();
    }

    fn skips(&self, sid: &str) -> i64 {
        count(&self.core.conn(), &format!("SELECT count(*) FROM metrics WHERE session_id='{sid}' AND point='session_resume_skip' AND items=0"))
    }
}

#[test]
fn a_resume_start_is_skipped_only_when_the_newest_start_row_is_delivered_in_the_same_transcript() {
    for host in [Host::Claude, Host::Codex] {
        let rig = Rig::new();
        let t = rig.t;
        rig.resume_switch("on");
        rig.decide("a", "first decision", t);
        let start = rig.start_from(host, "S", "startup", None, t + 1000).output;
        rig.hook(host, "prompt", "S", t + 1500);
        append(&rig.tp("S"), &[rec(host, "SessionStart", &start)]);
        rig.check(host, "S", t + 3000);
        assert_eq!(rig.rows("S"), [led("start", "delivered", 1, 0)]);
        let cursor = rig.session_value("S", "cursor_seq");
        rig.decide("b", "decision of another session", t + 4000);
        // delivered, same transcript: nothing is sent, no ledger row, the cursor stays, one metrics row
        // Codex names the same rollout `\\?\C:\...` on resume: still the same transcript
        let verbatim = PathBuf::from(format!(r"\\?\{}", rig.tp("S").display()));
        let skipped = rig.start_from(host, "S", "resume", Some(verbatim), t + 5000);
        assert_eq!((skipped.output.as_str(), skipped.seq), ("", None), "{host:?}");
        assert_eq!((rig.rows("S"), rig.session_value("S", "cursor_seq"), rig.session_value("S", "start_served")), (vec![led("start", "delivered", 1, 0)], cursor, 1));
        assert_eq!((rig.skips("S"), count(&rig.core.conn(), "SELECT count(*) FROM metrics WHERE session_id='S' AND point='session_start'")), (1, 1));
        // the next prompt's delta carries what the others wrote since the cursor
        let p = rig.hook(host, "prompt", "S", t + 6000).output;
        assert!(p.contains("decision of another session") && !p.contains("first decision"), "{p}");
        // compact and clear are never skipped; a resume after them sees that newer start row (still pending)
        for (i, src) in ["compact", "clear"].into_iter().enumerate() {
            let a = rig.start_from(host, "S", src, None, t + 7000 + i as i64 * 1000).output;
            assert!(a.starts_with("<membaton-data nonce="), "{src}: {a}");
        }
        assert_eq!(rig.skips("S"), 1);
    }
}

#[test]
fn a_resume_start_is_sent_unless_the_ledger_proves_delivery() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Claude);
    rig.resume_switch("on");
    rig.decide("a", "first decision", t);
    let sent = |a: &HookResponse| a.output.starts_with("<membaton-data nonce=");
    // every other state of the newest start row, a new session, another transcript and deleted rows
    for (i, state) in ["pending", "missed", "lost", "unverifiable", "unchecked"].into_iter().enumerate() {
        let (sid, w) = (format!("S{i}"), t + 1000 + i as i64 * 10_000);
        rig.start_from(h, &sid, "startup", None, w);
        rig.core.conn().execute("UPDATE delivery SET state=?2 WHERE session_id=?1", params![sid, state]).unwrap();
        assert!(sent(&rig.start_from(h, &sid, "resume", None, w + 1000)), "{state}");
    }
    assert!(sent(&rig.start_from(h, "new", "resume", None, t + 70_000)), "a session new to the daemon");
    rig.start_from(h, "T", "startup", None, t + 80_000);
    rig.core.conn().execute("UPDATE delivery SET state='delivered' WHERE session_id='T'", []).unwrap();
    assert!(sent(&rig.start_from(h, "T", "resume", Some(rig.dir.path().join("other.jsonl")), t + 81_000)), "another transcript");
    rig.start_from(h, "U", "startup", None, t + 90_000);
    rig.core.conn().execute("UPDATE delivery SET state='delivered' WHERE session_id='U'", []).unwrap();
    rig.core.conn().execute("DELETE FROM delivery WHERE session_id='U'", []).unwrap();
    assert!(sent(&rig.start_from(h, "U", "resume", None, t + 91_000)), "rows deleted");
    // the newest start row decides: a delivered one followed by a missed one is sent
    rig.start_from(h, "V", "startup", None, t + 100_000);
    rig.core.conn().execute("UPDATE delivery SET state='delivered' WHERE session_id='V'", []).unwrap();
    rig.start_from(h, "V", "compact", None, t + 101_000);
    rig.core.conn().execute("UPDATE delivery SET state='missed' WHERE session_id='V' AND state='pending'", []).unwrap();
    assert!(sent(&rig.start_from(h, "V", "resume", None, t + 102_000)), "newest row missed");
    assert_eq!(count(&rig.core.conn(), "SELECT count(*) FROM metrics WHERE point='session_resume_skip'"), 0);
}

#[test]
fn with_the_switch_off_or_unset_a_resume_start_always_sends_a_block() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.decide("a", "first decision", t);
    for (i, v) in [Some("off"), None].into_iter().enumerate() {
        match v {
            Some(v) => rig.resume_switch(v),
            None => std::fs::remove_file(rig.dir.path().join("home").join("test-resume-skip")).unwrap(),
        }
        let (sid, w) = (format!("S{i}"), t + 1000 + i as i64 * 10_000);
        let start = rig.start_from(h, &sid, "startup", None, w).output;
        append(&rig.tp(&sid), &[rec(h, "SessionStart", &start)]);
        rig.check(h, &sid, w + 3000);
        assert!(rig.start_from(h, &sid, "resume", None, w + 4000).output.starts_with("<membaton-data nonce="), "{v:?}");
        assert_eq!(rig.rows(&sid).len(), 2);
    }
    assert_eq!(rig.skips("S0") + rig.skips("S1"), 0);
}

#[test]
fn a_skipped_resume_still_carries_the_lost_notice_and_leaves_doctors_ledger_counts_alone() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Claude);
    rig.resume_switch("on");
    rig.decide("a", "first decision", t);
    let start = rig.start_from(h, "S", "startup", None, t + 1000).output;
    rig.hook(h, "prompt", "S", t + 1500);
    append(&rig.tp("S"), &[rec(h, "SessionStart", &start)]);
    rig.check(h, "S", t + 3000);
    // an unshown lost row of an earlier block (a delta) is still announced on the skipped start
    rig.core.conn().execute("INSERT INTO delivery(host, session_id, nonce, kind, attempt, served_ms, state, shown) VALUES ('claude', 'S', 'lostnonce', 'prompt', 2, ?1, 'lost', 0)", [t + 2000]).unwrap();
    let before = rig.rows("S");
    let a = rig.start_from(h, "S", "resume", None, t + 5000);
    assert_eq!(a.output, "");
    assert_eq!(a.lost, ["lostnonce"]);
    assert!(a.notice.as_deref().is_some_and(|n| n.contains("did not reach")), "{:?}", a.notice);
    assert_eq!(rig.rows("S"), before, "a skip writes no ledger row, so no start row is counted served, missed or unchecked");
}


// ---- 0012 spec 2: receipt order ----

#[test]
fn every_ledger_row_gets_a_receipt_number_above_every_earlier_row_and_every_seq_issued_before() {
    for h in [Host::Claude, Host::Codex] {
        let rig = Rig::new();
        let t = rig.t;
        rig.decide("a", "a decision", t);
        let rowids = || -> Vec<i64> {
            let c = rig.core.conn();
            let mut st = c.prepare("SELECT rowid FROM delivery ORDER BY rowid").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        let mut seen = rowids();
        let mut step = |label: &str, f: &dyn Fn()| {
            let issued = policy::max_seq(&rig.core.conn()).unwrap();
            f();
            let all = rowids();
            let new: Vec<i64> = all.iter().filter(|n| !seen.contains(n)).copied().collect();
            assert!(!new.is_empty(), "{h:?} {label}: a new row");
            for n in &new {
                assert!(*n > issued && seen.iter().all(|s| n > s), "{h:?} {label}: {n} after {seen:?}, next_seq issued up to {issued}");
            }
            seen = all;
        };
        step("start", &|| {
            rig.hook(h, "session-start", "S", t + 1000);
        });
        step("late start", &|| {
            rig.hook(h, "prompt", "L", t + 2000);
        });
        step("resent start", &|| {
            rig.hook(h, "prompt", "S", t + 2500);
            rig.check(h, "S", t + 3000);
            rig.hook(h, "prompt", "S", t + 4000);
        });
        step("delta", &|| {
            rig.document(Some("delta goal"), &[], t + 5000);
            rig.hook(h, "prompt", "S", t + 6000);
        });
        step("resent delta", &|| {
            rig.check(h, "S", t + 7000);
            rig.hook(h, "prompt", "S", t + 8000);
        });
        let kinds: Vec<(String, i64)> = rig.ids("S").into_iter().map(|(k, a, _)| (k, a)).collect();
        assert_eq!(kinds, [("start".into(), 1), ("start".into(), 2), ("prompt".into(), 1), ("prompt".into(), 2)], "{h:?}");
        // the document's own rows are ledger rows like the rest: the revision they carry is an edit's number, the row's receipt number comes after it
        let (rev, rowid): (i64, i64) = rig.core.conn().query_row("SELECT doc_rev, rowid FROM delivery WHERE source = 'handoff' ORDER BY rowid LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert!(rowid > rev, "{h:?}: row {rowid} for revision {rev}");
        // a memory row written later takes a greater number still
        let later = rig.decide("later", "a later decision", t + 9000);
        let seq: i64 = rig.core.conn().query_row("SELECT seq FROM memory WHERE id=?1", [later], |r| r.get(0)).unwrap();
        assert!(seq > *seen.last().unwrap());
    }
}

// ---- 0028 P2: the document at a skipped resume, a move and a withheld start, through the hooks ----

#[test]
fn a_skipped_resume_start_leaves_the_document_state_and_the_ledger_alone_and_the_next_prompt_carries_the_newer_revision() {
    for host in [Host::Claude, Host::Codex] {
        let rig = Rig::new();
        let t = rig.t;
        rig.resume_switch("on");
        let rev1 = rig.document(Some("goal"), &[(Section::Open, "first step")], t);
        let start = rig.start_from(host, "S", "startup", None, t + 1000).output;
        assert!(start.contains("Goal: goal"), "{host:?}: {start}");
        // (a row is due once a prompt has reached the daemon after its start)
        rig.hook(host, "prompt", "S", t + 1500);
        append(&rig.tp("S"), &[rec(host, "SessionStart", &start)]);
        rig.check(host, "S", t + 3000);
        let state = || (rig.session_value("S", "doc_seen"), rig.session_value("S", "doc_served"), rig.session_value("S", "doc_owed"));
        assert_eq!((rig.docs("S"), state()), (vec![doc("start", Some("startup"), 1, "delivered", Some(rev1))], (rev1, rev1, 0)), "{host:?}");
        let rev2 = rig.document(None, &[(Section::Next, "second step")], t + 4000);
        // delivered, same transcript: the resume sends nothing, writes no row and leaves seen, served and owed where they were
        let skipped = rig.start_from(host, "S", "resume", None, t + 5000);
        assert_eq!((skipped.output.as_str(), skipped.seq, skipped.doc), ("", None, None), "{host:?}");
        assert_eq!((rig.docs("S").len(), state(), rig.skips("S")), (1, (rev1, rev1, 0), 1), "{host:?}");
        // the newer revision is for the next prompt, as an edit of another session
        let p = rig.hook(host, "prompt", "S", t + 6000);
        assert!(p.output.contains("Handoff document changed by another session:") && p.output.contains("Goal: goal") && p.output.contains("second step"), "{host:?}: {}", p.output);
        assert_eq!((p.doc, state()), (Some(rev2), (rev2, rev2, 0)), "{host:?}: the hook's ack moved doc_seen");
    }
}

#[test]
fn a_late_ack_of_a_document_served_before_a_move_matches_nothing_after_the_move_and_after_a_new_serve() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    let wt = rig.dir.path().join("wt");
    git(&rig.repo, &["worktree", "add", "-q", &wt.to_string_lossy(), "-b", "feature"]);
    let in_wt = |ev: &str| HookRequest { cwd: wt.to_string_lossy().into_owned(), ..rig.req(h, ev, "S") };
    let ack = |rev: i64| HookRequest { event: "ack".into(), doc: Some(rev), ..rig.req(h, "ack", "S") };
    let state = || (rig.session_value("S", "doc_seen"), rig.session_value("S", "doc_served"), rig.session_value("S", "doc_owed"));
    // a prompt serves the main worktree's document; its ack is still on the way
    rig.send(h, &rig.req(h, "session-start", "S"), t + 500);
    let rev1 = rig.document(Some("main goal"), &[(Section::Open, "main item")], t + 600);
    let a = rig.send(h, &rig.req(h, "prompt", "S"), t + 1000);
    assert_eq!(a.doc, Some(rev1));
    // bound at this prompt, so owed until the ack
    assert_eq!(state(), (0, rev1, 1));
    // the session moves to the linked worktree: what it held was the other worktree's
    rig.send(h, &in_wt("prompt"), t + 2000);
    assert_eq!(state(), (0, 0, 0));
    rig.send(h, &ack(rev1), t + 2500);
    assert_eq!(state(), (0, 0, 0), "the late ack finds nothing served");
    // the linked worktree's document is served; the old ack arrives again and still matches nothing
    let ses = scope::load_session(&rig.core.conn(), h, "S").unwrap().unwrap();
    let who = Who { actor: Actor::Agent, host: "codex", session: Some("other") };
    let ctx = Ctx { token: None, language: None, retention_ms: 30 * D };
    let e = Edit { goal: Some("branch goal"), add: vec![(Section::Open, "branch item")], remove: vec![], event_id: None };
    let revw = handoff::edit(&mut rig.core.conn(), &ses.project_id, &ses.worktree_id, &who, &e, &ctx, t + 3000).unwrap().doc.unwrap().revision;
    assert_ne!(ses.worktree_id, scope::load_session(&rig.core.conn(), h, "other").unwrap().unwrap().worktree_id);
    let p = rig.send(h, &in_wt("prompt"), t + 4000);
    assert!(p.output.contains("Goal: branch goal") && !p.output.contains("main goal"), "{}", p.output);
    assert_eq!((p.doc, state()), (Some(revw), (0, revw, 1)));
    rig.send(h, &ack(rev1), t + 4500);
    assert_eq!(state(), (0, revw, 1), "an ack of the earlier worktree's revision is ignored beside the new serve");
    rig.send(h, &ack(revw), t + 5000);
    assert_eq!(state(), (revw, revw, 0));
}

#[test]
fn a_withheld_compact_start_voids_the_earlier_serves_late_ack_with_or_without_a_restart_and_the_owed_copy_is_sent_and_resent_when_missed() {
    for restart in [false, true] {
        let mut rig = Rig::new();
        let (t, h) = (rig.t, Host::Codex);
        let state = |r: &Rig| (r.session_value("S", "doc_seen"), r.session_value("S", "doc_served"), r.session_value("S", "doc_owed"));
        rig.document(Some("goal"), &[(Section::Open, "first")], t);
        let start = rig.hook(h, "session-start", "S", t + 1000).output;
        append(&rig.tp("S"), &[rec(h, "SessionStart", &start)]);
        let rev1 = rig.session_value("S", "doc_seen");
        let rev2 = rig.document(None, &[(Section::Next, "second")], t + 2000);
        // the earlier serve: its output reaches the host, its ack does not arrive yet
        let served = rig.send(h, &rig.req(h, "prompt", "S"), t + 3000);
        assert_eq!(served.doc, Some(rev2));
        append(&rig.tp("S"), &[rec(h, "UserPromptSubmit", &served.output)]);
        assert_eq!(state(&rig), (rev1, rev2, 0));
        // the author's state turns unknown, and a compact start cannot carry the document: it is owed, and the serve above no longer counts
        let marker = membaton::exclusion::marker_path(&rig.dir.path().join("home"), h, "other");
        std::fs::create_dir_all(&marker).unwrap();
        let compact = rig.start_from(h, "S", "compact", None, t + 4000);
        assert!(!compact.output.contains("Goal:"), "{}", compact.output);
        assert_eq!(state(&rig), (rev1, 0, 1), "restart {restart}");
        if restart {
            // the daemon restarts: the debt and the voided serve are in the database
            let Rig { core, repo, t: t0, dir } = rig;
            drop(core);
            let core = Arc::new(Core::open(&dir.path().join("home"), "t".repeat(64), Settings::default(), common::loaded_git(real_git()), dir.path().join("userhome")).unwrap());
            rig = Rig { core, repo, t: t0, dir };
            assert_eq!(state(&rig), (rev1, 0, 1));
        }
        // that serve's late ack matches nothing, and a seq-only ack leaves the flag
        rig.send(h, &HookRequest { event: "ack".into(), doc: Some(rev2), ..rig.req(h, "ack", "S") }, t + 5000);
        rig.send(h, &HookRequest { event: "ack".into(), seq: Some(0), ..rig.req(h, "ack", "S") }, t + 5100);
        assert_eq!(state(&rig), (rev1, 0, 1), "restart {restart}: a late ack of the voided serve and a seq-only ack change nothing");
        let still = rig.send(h, &rig.req(h, "prompt", "S"), t + 6000);
        assert!(!still.output.contains("Goal:") && still.doc.is_none(), "restart {restart}: still unknown");
        assert_eq!(state(&rig), (rev1, 0, 1));
        // the state is normal with the revision unchanged: the owed copy goes
        std::fs::remove_dir(&marker).unwrap();
        let owed = rig.send(h, &rig.req(h, "prompt", "S"), t + 7000);
        assert!(owed.output.contains("Goal: goal") && owed.output.contains("second") && owed.doc == Some(rev2), "restart {restart}: {}", owed.output);
        assert_eq!(state(&rig), (rev1, rev2, 1), "served; the debt stays until an ack");
        // the late ack of the earlier serve arrives only now: it names the revision that is served again, so it counts
        rig.send(h, &HookRequest { event: "ack".into(), doc: Some(rev2), ..rig.req(h, "ack", "S") }, t + 7500);
        assert_eq!(state(&rig), (rev2, rev2, 0));
        // but the owed copy never reaches the host record: it is missed and sent again, once
        rig.check(h, "S", t + 9000);
        let rows = rig.docs("S");
        assert_eq!(rows.last().map(|r| (r.0.as_str(), r.1.as_deref(), r.3.as_str(), r.4)), Some(("prompt", Some("handoff"), "missed", Some(rev2))), "restart {restart}: {rows:?}");
        let again = rig.send(h, &rig.req(h, "prompt", "S"), t + 10_000);
        assert!(again.output.contains("Goal: goal") && again.doc == Some(rev2), "restart {restart}: {}", again.output);
        assert_eq!(again.output.matches("Goal: goal").count(), 1);
        let rows = rig.docs("S");
        assert_eq!(rows[rows.len() - 2].3, "resent", "restart {restart}: {rows:?}");
        assert_eq!((rows[rows.len() - 1].2, rows[rows.len() - 1].3.as_str()), (2, "pending"));
    }
}

#[test]
fn a_cleared_line_acked_but_missed_goes_again_beside_a_decision_delta_and_a_missed_start_row_renders_without_the_cleared_document() {
    let h = Host::Codex;
    // the cleared line was acked and the host record lacks it: it goes again beside the decisions that arrived meanwhile
    let rig = Rig::new();
    let t = rig.t;
    rig.document(Some("goal"), &[(Section::Open, "x")], t - 50);
    let start = rig.hook(h, "session-start", "S", t).output;
    assert!(start.contains("Goal: goal"));
    append(&rig.tp("S"), &[rec(h, "SessionStart", &start)]);
    let ses = scope::load_session(&rig.core.conn(), h, "S").unwrap().unwrap();
    handoff::clear(&mut rig.core.conn(), &ses.project_id, &ses.worktree_id, 30 * D, t + 1000).unwrap();
    let first = rig.hook(h, "prompt", "S", t + 2000);
    assert!(first.output.contains(inject::CLEARED_LINE), "{}", first.output);
    assert_eq!(rig.session_value("S", "doc_seen"), first.doc.unwrap(), "acked");
    rig.check(h, "S", t + 3000);
    assert_eq!(rig.docs("S")[1].3, "missed");
    rig.decide("later", "a later decision", t + 3500);
    let again = rig.hook(h, "prompt", "S", t + 4000).output;
    assert_eq!(again.matches(inject::CLEARED_LINE).count(), 1, "{again}");
    assert!(again.contains("a later decision") && !again.contains("Goal:"), "{again}");
    assert_eq!(rig.docs("S")[1].3, "resent");

    // a start row of the document that the host record lacks, and the document is cleared before it is sent again
    let rig = Rig::new();
    let t = rig.t;
    rig.decide("d", "start decision", t - 100);
    let rev0 = rig.document(Some("goal"), &[(Section::Open, "x")], t - 50);
    let start = rig.hook(h, "session-start", "S", t).output;
    assert!(start.contains("Goal: goal") && start.contains("start decision"));
    rig.hook(h, "prompt", "S", t + 500);
    rig.check(h, "S", t + 3000);
    assert_eq!(rig.docs("S")[0].3, "missed");
    let ses = scope::load_session(&rig.core.conn(), h, "S").unwrap().unwrap();
    handoff::clear(&mut rig.core.conn(), &ses.project_id, &ses.worktree_id, 30 * D, t + 3500).unwrap();
    let out = rig.hook(h, "prompt", "S", t + 4000).output;
    // the start row renders without the document and keeps its other parts (doc_rev NULL); the cleared line is the ordinary item of this
    // prompt (the revision is above doc_seen), in a block of its own, once
    let blocks: Vec<&str> = out.split("</membaton-data nonce=").collect();
    assert!(blocks[0].contains("start decision") && !blocks[0].contains(inject::CLEARED_LINE) && !blocks[0].contains("Goal:"), "{out}");
    assert_eq!(out.matches(inject::CLEARED_LINE).count(), 1, "{out}");
    let rows = rig.docs("S");
    assert_eq!(rows[..2], [doc("start", Some("startup"), 1, "resent", Some(rev0)), doc("start", Some("startup"), 2, "pending", None)][..], "{rows:?}");
}

// ---- 0059: a start that is the list of titles alone ----

#[test]
fn a_missed_block_of_titles_is_withdrawn_or_made_again_without_them_and_a_delivered_one_is_not_sent_again() {
    for (delivered, decided) in [(false, false), (false, true), (true, true)] {
        let rig = Rig::new();
        let (t, h) = (rig.t, Host::Claude);
        rig.resume_switch("on");
        let project = rig.other(t).project_id;
        insert_item(&rig.core.conn(), &project, "fact", "the only fact", t + 30 * D);
        let block = rig.start_from(h, "S", "startup", None, t + 1000).output;
        assert_eq!(title_list(&block).map(|l| l.0.len()), Some(1), "{block}");
        assert_eq!(rig.hook(h, "prompt", "S", t + 1500).output, "");
        if delivered {
            append(&rig.tp("S"), &[rec(h, "SessionStart", &block)]);
        }
        rig.check(h, "S", t + 3000);
        assert_eq!(rig.rows("S"), [led("start", if delivered { "delivered" } else { "missed" }, 1, 0)]);
        if decided {
            rig.decide("a", "a decision since", t + 4000);
        }
        if delivered {
            assert_eq!(rig.start_from(h, "S", "resume", None, t + 5000).output, "");
        }
        let p = rig.hook(h, "prompt", "S", t + 6000).output;
        assert!(title_list(&p).is_none() && !p.contains("the only fact") && p.contains("a decision since") == decided, "{p}");
        let first = &rig.rows("S")[0];
        assert_eq!(first.1, match (delivered, decided) { (true, _) => "delivered", (_, true) => "resent", _ => "withdrawn" });
        assert_eq!(p.is_empty(), !decided);
    }
}
