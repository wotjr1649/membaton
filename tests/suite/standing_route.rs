//! 0017 P5: the standing group and the standing delta marker through the real hook routes (session start, late start, a resend of a missed
//! block, a delta and its resend, an ack that never arrived), with the ledger and the host-record check in play.
// MEMBATON_TEST_HOME and test-drop work only in debug builds.
#![cfg(debug_assertions)]
use crate::common;

use common::*;
use membaton::core::Core;
use membaton::delivery;
use membaton::hook::{HookRequest, HookResponse};
use membaton::policy::{self, DecisionInput, Origin, Outcome, Trust};
use membaton::scope::{self, GitState, Host};
use membaton::settings::Settings;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Rig {
    core: Arc<Core>,
    repo: PathBuf,
    t: i64,
    dir: TempDir,
}

fn nonces(text: &str) -> Vec<String> {
    text.match_indices("<membaton-data nonce=").map(|(i, m)| text[i + m.len()..i + m.len() + 16].to_string()).collect()
}

fn record(host: Host, text: &str) -> Value {
    match host {
        Host::Claude => json!({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "UserPromptSubmit", "content": [text]}}),
        Host::Codex => json!({"type": "response_item", "payload": {"type": "message", "role": "developer",
            "content": [{"type": "input_text", "text": text}],
            "internal_chat_message_metadata_passthrough": {"content_item_metadata": [{"provenance": {"hook": true}}]}}}),
    }
}

fn append(p: &Path, records: &[Value]) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
    for r in records {
        writeln!(f, "{r}").unwrap();
    }
}

/// How many lines of the text hold the title.
fn lines_with(text: &str, title: &str) -> usize {
    text.lines().filter(|l| l.contains(title)).count()
}

impl Rig {
    fn new() -> Rig {
        let dir = TempDir::new("route");
        let repo = dir.path().join("repo");
        new_repo(&repo);
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let git = membaton::git::choose_git(Some(&membaton::git::registry_install_path().unwrap()), None).unwrap();
        let core = Arc::new(Core::open(&home, "t".repeat(64), Settings::default(), loaded_git(git), dir.path().join("userhome")).unwrap());
        Rig { dir, core, repo, t: policy::wall_ms() }
    }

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

    /// A hook; \`ack\`: the hook process wrote its output and sends the ack of a delta's seq.
    fn hook(&self, host: Host, ev: &str, sid: &str, w: i64, ack: bool) -> HookResponse {
        let a = self.send(host, &self.req(host, ev, sid), w);
        if ack && a.seq.is_some() {
            self.send(host, &HookRequest { event: "ack".into(), seq: a.seq, ..self.req(host, "ack", sid) }, w);
        }
        a
    }

    /// A standing decision written by another session of the project (the delta of the first session carries it).
    fn standing_by_other(&self, topic: &str, title: &str, w: i64) -> i64 {
        if scope::load_session(&self.core.conn(), Host::Codex, "other").unwrap().is_none() {
            let mut r = self.req(Host::Codex, "session-start", "other");
            r.transcript_path = None;
            self.send(Host::Codex, &r, w);
        }
        let ses = scope::load_session(&self.core.conn(), Host::Codex, "other").unwrap().unwrap();
        let g = GitState::new("main", None);
        let o = Origin { project_id: &ses.project_id, worktree_id: &ses.worktree_id, host: "codex", session_id: Some("other"), trust: Trust::Agent, git: &g, daemon_token: None, language: None };
        let d = DecisionInput { topic_key: topic, title, body: "body of it", evidence: None, expected_revision: None, event_id: None };
        let id = match policy::write_decision(&mut self.core.conn(), &o, &d, &Settings::default(), w).unwrap() {
            Outcome::Written { id, .. } => id,
            other => panic!("{other:?}"),
        };
        self.core.conn().execute("UPDATE memory SET standing = 1, trust = 'user', expires_ms = 253402300799999 WHERE id = ?1", [id]).unwrap();
        id
    }

    fn rows(&self, sid: &str) -> Vec<(String, String, i64)> {
        let c = self.core.conn();
        let mut st = c.prepare("SELECT kind, state, attempt FROM delivery WHERE session_id = ?1 ORDER BY served_ms, rowid").unwrap();
        st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    }

    fn state(&self, nonce: &str) -> String {
        self.core.conn().query_row("SELECT state FROM delivery WHERE nonce = ?1", [nonce], |r| r.get(0)).unwrap()
    }
}

const HEADING: &str = "Standing decisions (quoted from the user):";

#[test]
fn a_late_start_carries_the_standing_group_once_and_the_cursor_keeps_the_delta_from_repeating_it() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Claude);
    rig.standing_by_other("a", "Late rule", t);
    let a = rig.hook(h, "prompt", "L", t + 1000, true);
    assert_eq!(a.output.matches(HEADING).count(), 1, "{}", a.output);
    assert_eq!(lines_with(&a.output, "Late rule"), 1, "{}", a.output);
    assert_eq!(rig.rows("L"), [("start".to_string(), "pending".to_string(), 1)]);
    assert_eq!(rig.hook(h, "prompt", "L", t + 2000, true).output, "", "the delta does not repeat what the late start carried");
}

#[test]
fn a_missed_start_is_sent_again_with_the_standing_group_once_under_a_new_nonce_then_delivered() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.standing_by_other("a", "Resent rule", t);
    let start = rig.hook(h, "session-start", "S", t + 1000, true).output;
    assert_eq!((start.matches(HEADING).count(), start.matches("Resent rule").count()), (1, 1), "{start}");
    // a first prompt makes the start due; the host's record never shows it
    assert_eq!(rig.hook(h, "prompt", "S", t + 2000, true).output, "");
    delivery::check_session(&rig.core, h, "S", t + 4000, t + 4000).unwrap();
    let again = rig.hook(h, "prompt", "S", t + 5000, true);
    assert_eq!((again.output.matches(HEADING).count(), lines_with(&again.output, "Resent rule")), (1, 1), "{}", again.output);
    assert_ne!(nonces(&again.output), nonces(&start), "a new nonce");
    assert_eq!(again.seq, None, "a resend has no ack");
    assert_eq!(rig.rows("S").iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), ["resent", "pending"]);
    append(&rig.tp("S"), &[record(h, &again.output)]);
    delivery::check_session(&rig.core, h, "S", t + 6000, t + 6000).unwrap();
    assert_eq!(rig.state(&nonces(&again.output)[0]), "delivered");
    assert_eq!(rig.hook(h, "prompt", "S", t + 7000, true).output, "", "once it is delivered nothing comes again");
}

#[test]
fn a_standing_delta_line_is_marked_once_resent_with_the_marker_and_never_repeated_after_delivery() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t + 1000, true);
    rig.standing_by_other("b", "Delta rule", t + 2000);
    let p1 = rig.hook(h, "prompt", "S", t + 3000, true);
    let marker = "- [standing decision · codex] Delta rule";
    assert_eq!((p1.output.matches(marker).count(), lines_with(&p1.output, "Delta rule")), (1, 1), "{}", p1.output);
    delivery::check_session(&rig.core, h, "S", t + 4000, t + 4000).unwrap();
    let p2 = rig.hook(h, "prompt", "S", t + 5000, true);
    assert_eq!((p2.output.matches(marker).count(), lines_with(&p2.output, "Delta rule")), (1, 1), "the resend keeps the marker: {}", p2.output);
    append(&rig.tp("S"), &[record(h, &p2.output)]);
    delivery::check_session(&rig.core, h, "S", t + 6000, t + 6000).unwrap();
    assert_eq!(rig.hook(h, "prompt", "S", t + 7000, true).output, "");
}

#[test]
fn an_ack_that_never_arrives_leaves_the_standing_delta_for_the_next_prompt_and_an_ack_then_ends_it() {
    let rig = Rig::new();
    let (t, h) = (rig.t, Host::Codex);
    rig.hook(h, "session-start", "S", t + 1000, true);
    rig.standing_by_other("b", "Unacked rule", t + 2000);
    let first = rig.hook(h, "prompt", "S", t + 3000, false);
    assert_eq!(lines_with(&first.output, "Unacked rule"), 1, "{}", first.output);
    // the hook process died before it acked: the next prompt serves the line again, once in that answer
    let second = rig.hook(h, "prompt", "S", t + 4000, true);
    assert_eq!(lines_with(&second.output, "Unacked rule"), 1, "{}", second.output);
    assert_eq!(rig.hook(h, "prompt", "S", t + 5000, true).output, "", "acked now");
}
