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

    /// A hook, and the ack of a delta's seq as the hook process sends it after writing its output.
    fn hook(&self, host: Host, ev: &str, sid: &str, w: i64) -> HookResponse {
        let a = self.send(host, &self.req(host, ev, sid), w);
        if a.seq.is_some() {
            self.send(host, &HookRequest { event: "ack".into(), seq: a.seq, ..self.req(host, "ack", sid) }, w);
        }
        a
    }

    /// A prompt of session `sid` whose first line is the control `line`.
    fn hook_with(&self, host: Host, sid: &str, line: &str, w: i64) -> HookResponse {
        let ctl = membaton::control::parse(line);
        assert!(ctl.is_some(), "{line} is a control");
        let a = self.send(host, &HookRequest { ctl, ..self.req(host, "prompt", sid) }, w);
        if a.seq.is_some() {
            self.send(host, &HookRequest { event: "ack".into(), seq: a.seq, ..self.req(host, "ack", sid) }, w);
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

    /// A checkpoint written by the other session.
    fn checkpoint(&self, goal: &str, next: &[&str], w: i64) -> i64 {
        self.checkpoint_with(&policy::CheckpointInput { next, ..cp(goal, &[]) }, w)
    }

    fn checkpoint_with(&self, c: &policy::CheckpointInput, w: i64) -> i64 {
        let ses = self.other(w);
        let g = GitState::new("main", None);
        let o = Origin { project_id: &ses.project_id, worktree_id: &ses.worktree_id, host: "codex", session_id: Some("other"), trust: Trust::Agent, git: &g, daemon_token: None, language: None };
        written(policy::write_checkpoint(&mut self.core.conn(), &o, c, &Settings::default(), w).unwrap()).0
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

    fn state(&self, nonce: &str) -> String {
        self.core.conn().query_row("SELECT state FROM delivery WHERE nonce=?1", [nonce], |r| r.get(0)).unwrap()
    }

    fn check(&self, host: Host, sid: &str, w: i64) {
        delivery::check_session(&self.core, host, sid, w).unwrap();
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
        let c = db::open(&p).unwrap();
        to_schema_4(&c);
        c.execute_batch("ALTER TABLE session DROP COLUMN start_served; DROP TABLE delivery; UPDATE meta SET v='2' WHERE k='schema_version';").unwrap();
        c.execute("INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq) VALUES ('codex','old','w','p','x',0,0,0,0)", []).unwrap();
    }
    let c = db::open(&p).unwrap();
    assert_eq!(db::meta_get(&c, "schema_version").unwrap().as_deref(), Some("13"));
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
    drop(db::open(&p).unwrap());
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
fn a_resent_delta_renders_the_selected_head_the_same_and_no_other_checkpoint() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t + 1000);
    rig.checkpoint("older goal", &["first step", "second step"], t + 2000);
    let head = rig.checkpoint("newest goal", &["last step"], t + 2100);
    select_head(&rig.core.conn(), "codex", "S", head);
    let p1 = rig.hook(h, "prompt", "S", t + 3000);
    assert!(p1.output.contains("\nGoal: newest goal") && p1.output.contains("- last step"), "{}", p1.output);
    assert!(!p1.output.contains("older goal") && !p1.output.contains("[checkpoint ·"), "an unselected checkpoint is no delta row: {}", p1.output);
    rig.check(h, "S", t + 4000);
    let p2 = rig.hook(h, "prompt", "S", t + 5000);
    assert!(p2.output.contains("\nGoal: newest goal") && p2.output.contains("- last step") && !p2.output.contains("older goal"), "{}", p2.output);
}

// ---- 0011 H1: the id of the checkpoint a block carried whole ----

#[test]
fn a_start_stores_no_checkpoint_id_and_a_delta_or_its_resend_stores_the_selected_head() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.decide("d", "start decision", t);
    rig.checkpoint("older goal", &[], t);
    rig.checkpoint("newest goal", &["step"], t + 10);
    // no start carries a checkpoint, so none names one
    let start = rig.hook(h, "session-start", "S", t + 1000).output;
    assert!(start.contains("start decision") && !start.contains("Goal:"), "{start}");
    assert_eq!(rig.ids("S"), [("start".into(), 1, None)]);
    // a late start: the first prompt carries the start block
    let late = rig.hook(h, "prompt", "L", t + 2000).output;
    assert!(late.contains("start decision") && !late.contains("Goal:"), "{late}");
    assert_eq!(rig.ids("L"), [("start".into(), 1, None)]);
    // a start sent again
    rig.hook(h, "prompt", "S", t + 2500); // the prompt makes the start row due
    rig.check(h, "S", t + 3000);
    rig.hook(h, "prompt", "S", t + 4000);
    assert_eq!(rig.ids("S"), [("start".into(), 1, None), ("start".into(), 2, None)]);
    // a delta carrying the head of the selected task, then the delta sent again
    let delta_cp = rig.checkpoint("delta goal", &[], t + 5000);
    select_head(&rig.core.conn(), "codex", "S", delta_cp);
    let p = rig.hook(h, "prompt", "S", t + 6000).output;
    assert!(p.contains("Goal: delta goal"), "{p}");
    rig.check(h, "S", t + 7000);
    rig.hook(h, "prompt", "S", t + 8000);
    let ids = rig.ids("S");
    assert_eq!(ids[2..], [("prompt".into(), 1, Some(delta_cp)), ("prompt".into(), 2, Some(delta_cp))], "{ids:?}");
}

#[test]
fn a_start_with_a_long_selected_checkpoint_carries_none_of_it_and_a_requested_state_names_it_whole() {
    let long = |c: char, n: usize| c.to_string().repeat(n);
    let (why, verified, changed) = (long('w', 190), long('v', 190), long('c', 290));
    let (v, c) = ([verified.as_str()], [changed.as_str()]);
    let input = policy::CheckpointInput { why: &why, verified: &v, changed: &c, ..cp("goal", &[]) };
    // even a low start budget has nothing to cut: the start carries decisions and task labels only
    let rig = Rig::with(Settings { session_start_max_tokens: 100, ..Default::default() });
    let (t, h) = (rig.t, Host::Codex);
    rig.decide("d", "start decision", t);
    let id = rig.checkpoint_with(&input, t);
    let start = rig.hook(h, "session-start", "S", t + 1000).output;
    assert!(start.contains("start decision") && !start.contains("Goal:") && !start.contains('…'), "{start}");
    assert_eq!(rig.ids("S"), [("start".into(), 1, None)]);
    // the request of the session that selected it: the whole checkpoint, and its id is the delivery's identity
    select_head(&rig.core.conn(), "codex", "S", id);
    let a = rig.hook_with(h, "S", "continue", t + 2000);
    assert!(a.output.contains(&why) && a.output.contains(&verified) && a.output.contains(&changed), "{}", a.output);
    let named: Option<i64> = rig.core.conn().query_row("SELECT memory_id FROM delivery WHERE session_id = 'S' AND source = 'task'", [], |r| r.get(0)).unwrap();
    assert_eq!(named, Some(id));
}

#[test]
fn a_delta_without_the_selected_head_stores_null_and_an_unselected_checkpoint_is_no_delta() {
    let s = Settings { prompt_delta_max_items: 1, ..Default::default() };
    let rig = Rig::with(s);
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t);
    // decisions only
    rig.decide("a", "only a decision", t + 1000);
    rig.hook(h, "prompt", "S", t + 2000);
    // a decision, then the selected head past max_items: it waits
    rig.decide("b", "decision before", t + 3000);
    let late = rig.checkpoint("past the limit", &[], t + 3100);
    select_head(&rig.core.conn(), "codex", "S", late);
    let p = rig.hook(h, "prompt", "S", t + 4000).output;
    assert!(p.contains("decision before") && !p.contains("Goal:"), "{p}");
    // checkpoints nobody selected are no delta for a session
    rig.hook(h, "prompt", "T", t + 4500);
    rig.checkpoint("first", &["a"], t + 5000);
    rig.checkpoint("second", &["b"], t + 5100);
    assert_eq!(rig.hook(h, "prompt", "T", t + 6000).output, "");
    let prompts: Vec<_> = rig.ids("S").into_iter().filter(|r| r.0 == "prompt").collect();
    assert!(!prompts.is_empty() && prompts.iter().all(|r| r.2.is_none()), "{:?}", rig.ids("S"));
    assert!(rig.ids("T").iter().all(|r| r.0 == "start"), "{:?}", rig.ids("T"));
}

#[test]
fn turning_a_session_off_removes_exactly_its_request_digests() {
    let rig = Rig::new();
    let t = rig.t;
    let digests = |host: Host, sid: &str| -> i64 {
        let (lo, hi) = membaton::taskctl::rid_range(host.as_str(), sid);
        rig.core.conn().query_row("SELECT count(*) FROM meta WHERE k >= ?1 AND k < ?2", params![lo, hi], |r| r.get(0)).unwrap()
    };
    for (host, sid) in [(Host::Codex, "S"), (Host::Codex, "S2"), (Host::Claude, "S")] {
        rig.hook(host, "session-start", sid, t);
        let ctl = membaton::control::parse("list tasks");
        rig.send(host, &HookRequest { ctl, rid: Some(format!("{:032x}", 1)), ..rig.req(host, "prompt", sid) }, t + 1000);
        assert_eq!(digests(host, sid), 1, "{host:?} {sid}");
    }
    membaton::exclusion::turn_off(&rig.core, "codex", "S").unwrap();
    assert_eq!((digests(Host::Codex, "S"), digests(Host::Codex, "S2"), digests(Host::Claude, "S")), (0, 1, 1), "only the excluded session's digests went");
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
    forget_confirmed(&mut rig.core.conn(), &project, Target::Id(id), Trust::User, &Settings::default(), t + 4000).unwrap();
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
            let id = rig.checkpoint("delta goal", &[], t + 5000);
            select_head(&rig.core.conn(), h.as_str(), "S", id);
            rig.hook(h, "prompt", "S", t + 6000);
        });
        step("resent delta", &|| {
            rig.check(h, "S", t + 7000);
            rig.hook(h, "prompt", "S", t + 8000);
        });
        let kinds: Vec<(String, i64)> = rig.ids("S").into_iter().map(|(k, a, _)| (k, a)).collect();
        assert_eq!(kinds, [("start".into(), 1), ("start".into(), 2), ("prompt".into(), 1), ("prompt".into(), 2)], "{h:?}");
        // a memory row written later takes a greater number still
        let later = rig.checkpoint("later", &[], t + 9000);
        let seq: i64 = rig.core.conn().query_row("SELECT seq FROM memory WHERE id=?1", [later], |r| r.get(0)).unwrap();
        assert!(seq > *seen.last().unwrap());
    }
}
