//! The memory CLI's questions through setup's `Ui` test double, against a stand-in for the daemon's answers, and the
//! 404 mapping on the client function against a stand-in server (never through `ensure`, U24).
use membaton::memcli;
use membaton::setup::Ui;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{Read, Write};

#[derive(Default)]
struct Script {
    console: bool,
    answers: VecDeque<String>,
    asked: Vec<String>,
    lines: Vec<String>,
}

impl Ui for Script {
    fn say(&mut self, line: &str) {
        self.lines.push(line.to_string());
    }
    fn console(&self) -> bool {
        self.console
    }
    fn read(&mut self, prompt: &str) -> Option<String> {
        self.asked.push(prompt.to_string());
        self.answers.pop_front()
    }
}

fn console(a: &[&str]) -> Script {
    Script { console: true, answers: a.iter().map(|s| s.to_string()).collect(), ..Script::default() }
}

/// A stand-in daemon: canned answers per op, and the ops called.
fn daemon(called: &mut Vec<String>) -> impl FnMut(&str, Value) -> Result<Value, String> + '_ {
    move |op, body| {
        called.push(op.to_string());
        Ok(match op {
            "purge-plan" => json!({"rows": [{"id": 7, "kind": "decision", "state": "active", "title": "secret title"}], "tombstone_until": 1_800_000_000_000i64}),
            "purge" => {
                assert_eq!(body["planned"], json!([7]));
                json!({"deleted": [7], "complete": true})
            }
            "retention-plan" | "retention-apply" => json!({"decision": {"earlier": 1, "later": 0, "hidden": 2}, "checkpoint": {"earlier": 0, "later": 0, "hidden": 0}}),
            _ => panic!("{op}"),
        })
    }
}

fn purge(ui: &mut Script) -> (bool, Vec<String>) {
    let mut called = Vec::new();
    let ok = memcli::purge(&mut daemon(&mut called), ui, memcli::target("D:/p", Some(7), None), &["membaton.db.v2-1.bak".into()]).unwrap();
    (ok, called)
}

#[test]
fn purge_deletes_only_after_y_at_a_console() {
    let mut ui = console(&["y"]);
    assert_eq!(purge(&mut ui), (true, vec!["purge-plan".into(), "purge".into()]));
    assert_eq!(ui.asked, ["Delete these rows permanently? [y/N] "]);
    let text = ui.lines.join("\n");
    assert!(text.contains("7 decision active secret title") && text.contains("cannot be erased: membaton.db.v2-1.bak"), "{text}");
    assert!(text.contains("stay in tombstones until") && text.contains("deleted: 7"), "{text}");
    for answers in [&["n"][..], &[][..]] {
        let mut ui = console(answers);
        assert_eq!(purge(&mut ui), (false, vec!["purge-plan".into()]), "{answers:?}: nothing deleted");
    }
}

#[test]
fn purge_without_a_console_asks_nothing_deletes_nothing_and_hides_titles() {
    // --yes does not exist on forget, and MEMBATON_YES is never read: only a console answers (tests/daemon.rs runs both)
    let mut ui = Script { answers: ["y".to_string()].into(), ..Script::default() };
    assert_eq!(purge(&mut ui), (false, vec!["purge-plan".into()]));
    assert!(ui.asked.is_empty());
    let text = ui.lines.join("\n");
    assert!(text.contains("7 decision active") && !text.contains("secret title") && text.contains("No console"), "{text}");
}

#[test]
fn retention_apply_asks_its_own_question() {
    let run = |ui: &mut Script, dry: bool| {
        let mut called = Vec::new();
        let ok = memcli::retention_apply(&mut daemon(&mut called), ui, dry).unwrap();
        (ok, called)
    };
    let mut ui = console(&["Y"]);
    assert_eq!(run(&mut ui, false), (true, vec!["retention-plan".into(), "retention-apply".into()]));
    assert!(ui.lines.iter().any(|l| l == "decision: 1 earlier, 0 later, 2 hidden at once"), "{:?}", ui.lines);
    for mut ui in [console(&["n"]), console(&[]), Script { answers: ["y".to_string()].into(), ..Script::default() }] {
        assert_eq!(run(&mut ui, false), (false, vec!["retention-plan".into()]));
    }
    let mut ui = console(&["y"]);
    assert_eq!(run(&mut ui, true), (true, vec!["retention-plan".into()]), "--dry-run asks nothing");
    assert!(ui.asked.is_empty());
}

#[test]
fn show_prints_the_state_line_the_text_evidence_and_sources() {
    let mut call = |op: &str, body: Value| {
        assert_eq!((op, body["id"].as_i64()), ("show", Some(7)));
        Ok(json!({"id": 7, "kind": "decision", "state": "forgotten", "trust": "user", "revision": 2, "expires_ms": 0, "topic": null,
            "text": "title\nbody", "evidence": "{\"k\":1}", "sources": ["src one"]}))
    };
    let mut ui = Script::default();
    assert!(memcli::show(&mut call, &mut ui, "D:/p", 7).unwrap());
    assert_eq!(ui.lines, ["7 decision forgotten user r2 expires 1970-01-01 topic -", "title\nbody", "Evidence: {\"k\":1}", "Sources:", "- src one"]);
}

#[test]
fn a_404_names_the_daemon_without_memory_commands() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = s.read(&mut buf);
        s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").unwrap();
        // closing with unread request bytes would reset the connection on Windows, which can beat the 404 to the client
        let _ = s.shutdown(std::net::Shutdown::Write);
        let _ = std::io::copy(&mut s, &mut std::io::sink());
    });
    let e = memcli::admin(port, "tok", "0.2.1", "list", &json!({})).unwrap_err();
    server.join().unwrap();
    assert_eq!(e, "the running daemon 0.2.1 has no memory commands; run `membaton daemon stop`, then try again");
}
