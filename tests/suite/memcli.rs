//! The memory CLI's questions through setup's `Ui` test double, against a stand-in for the daemon's answers, and the
//! 404 mapping on the client function against a stand-in server (never through `ensure`, U24).
use crate::common;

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
            "retention-plan" | "retention-apply" => json!({"decision": {"earlier": 1, "later": 0, "hidden": 2}, "handoff": {"earlier": 0, "later": 3, "hidden": 0}}),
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
    // --yes does not exist on forget, and MEMBATON_YES is never read: only a console answers (tests/suite/daemon.rs runs both)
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
    assert!(ui.lines.iter().any(|l| l == "handoff: 0 earlier, 3 later, 0 hidden at once"), "{:?}", ui.lines);
    assert!(!ui.lines.iter().any(|l| l.starts_with("checkpoint:")), "no checkpoint line: {:?}", ui.lines);
    for mut ui in [console(&["n"]), console(&[]), Script { answers: ["y".to_string()].into(), ..Script::default() }] {
        assert_eq!(run(&mut ui, false), (false, vec!["retention-plan".into()]));
    }
    let mut ui = console(&["y"]);
    assert_eq!(run(&mut ui, true), (true, vec!["retention-plan".into()]), "--dry-run asks nothing");
    assert!(ui.asked.is_empty());
}

#[test]
fn show_prints_the_state_line_the_text_evidence_and_sources() {
    let _zone = common::utc_labels();
    let mut call = |op: &str, body: Value| {
        assert_eq!((op, body["id"].as_i64()), ("show", Some(7)));
        Ok(json!({"id": 7, "kind": "decision", "state": "forgotten", "trust": "user", "revision": 2, "expires_ms": 0, "topic": null,
            "text": "title\nbody", "evidence": "{\"k\":1}", "sources": ["src one"]}))
    };
    let mut ui = Script::default();
    assert!(memcli::show(&mut call, &mut ui, "D:/p", 7).unwrap());
    assert_eq!(ui.lines, ["7 decision forgotten user r2 expires 1970-01-01 UTC topic -", "title\nbody", "Evidence: {\"k\":1}", "Sources:", "- src one"]);
}

#[test]
fn show_prints_since_when_an_items_claim_holds() {
    let _zone = common::utc_labels();
    let mut call = |_: &str, _: Value| {
        Ok(json!({"id": 7, "kind": "fact", "state": "active", "trust": "agent", "revision": 1, "expires_ms": 0, "topic": null,
            "text": "t", "verification": "unverified", "origin": {"host": "codex", "session": "s", "recorded_ms": 60_000}, "since_ms": 0}))
    };
    let mut ui = Script::default();
    assert!(memcli::show(&mut call, &mut ui, "D:/p", 7).unwrap());
    assert_eq!(&ui.lines[2..], ["Verification: unverified; recorded by codex session s at 1970-01-01 00:01 UTC", "since 1970-01-01 00:00 UTC"]);
    // 0088 spec 3: a superseded one also says until when, and what took its place
    let mut call = |_: &str, _: Value| {
        Ok(json!({"id": 7, "kind": "fact", "state": "superseded", "trust": "agent", "revision": 1, "expires_ms": 0, "topic": null, "text": "t", "verification": "unverified",
            "origin": {"host": "codex", "session": "s", "recorded_ms": 60_000}, "since_ms": 0, "until_ms": 120_000, "replaced_by": 9}))
    };
    let mut ui = Script::default();
    assert!(memcli::show(&mut call, &mut ui, "D:/p", 7).unwrap());
    assert_eq!(ui.lines[3], "since 1970-01-01 00:00 UTC until 1970-01-01 00:02 UTC, replaced by 9");
}

#[test]
fn show_prints_how_many_more_source_titles_exist() {
    let mut call = |_: &str, _: Value| {
        Ok(json!({"id": 7, "kind": "checkpoint", "state": "active", "trust": "agent", "revision": 1, "expires_ms": 0, "topic": null,
            "text": "t", "evidence": null, "sources": ["a", "b"], "sources_more": 2}))
    };
    let mut ui = Script::default();
    assert!(memcli::show(&mut call, &mut ui, "D:/p", 7).unwrap());
    assert_eq!(&ui.lines[2..], ["Sources:", "- a", "- b", "+2 more"]);
}

#[test]
fn forget_prints_the_superseded_ids_and_one_guidance_line_only_after_a_cascade() {
    let run = |answer: Value| {
        let mut call = |_: &str, _: Value| Ok(answer.clone());
        let mut ui = Script::default();
        assert!(memcli::forget(&mut call, &mut ui, json!({"cwd": "D:/p"})).unwrap());
        ui.lines
    };
    let guidance = "These later checkpoints may also hold later work. `membaton restore 5` undoes the whole forget, the forgotten text included; to keep only the later work, ask an agent in that session for a new handoff; for a secret, use `forget --purge`.";
    let lines = run(json!({"root_id": 5, "forgotten": [5], "cascade": [{"id": 8, "title": "later"}], "superseded": [6, 7], "restore_until": 1_800_000_000_000i64}));
    assert_eq!(lines[0], "forgot: 5 (root 5)");
    assert!(lines.contains(&"cascade: 8 later".to_string()) && lines.contains(&"cascade (superseded): 6, 7".to_string()), "{lines:?}");
    assert_eq!(lines.iter().filter(|l| *l == guidance).count(), 1, "{lines:?}");
    // only superseded dependents also count as a cascade
    assert!(run(json!({"root_id": 5, "forgotten": [5], "cascade": [], "superseded": [6]})).contains(&guidance.to_string()));
    // no cascade: no line
    let lines = run(json!({"root_id": 5, "forgotten": [5], "cascade": [], "superseded": [], "restore_until": null}));
    assert_eq!(lines, ["forgot: 5 (root 5)"]);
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

// ---- 0012 P4 and P5: restore <id>, list --all, the two-step forget ----

#[test]
fn restore_and_list_print_their_lines() {
    let _zone = common::utc_labels();
    let mut call = |op: &str, _body: Value| {
        Ok(match op {
            "restore" => json!({"restored": [7]}),
            "list" => json!({"rows": [
                {"id": 7, "kind": "checkpoint", "state": "superseded", "trust": "agent", "revision": 1, "expires_ms": 0, "title": "old", "retired": true, "restorable_until": 1_800_000_000_000i64},
                {"id": 6, "kind": "checkpoint", "state": "superseded", "trust": "agent", "revision": 1, "expires_ms": 0, "title": "older", "retired": true, "restorable_until": null},
                {"id": 5, "kind": "checkpoint", "state": "superseded", "trust": "agent", "revision": 1, "expires_ms": 0, "title": "replaced"}]}),
            _ => panic!("{op}"),
        })
    };
    let mut ui = Script::default();
    assert!(memcli::restore(&mut call, &mut ui, "D:/p", 7).unwrap());
    assert!(memcli::list(&mut call, &mut ui, "D:/p", true).unwrap());
    assert_eq!(ui.lines, [
        "restored: 7",
        "7 checkpoint superseded agent r1 expires 1970-01-01 UTC retired, restorable until 2027-01-15 08:00 UTC old",
        "6 checkpoint superseded agent r1 expires 1970-01-01 UTC retired, not restorable older",
        "5 checkpoint superseded agent r1 expires 1970-01-01 UTC replaced",
    ]);
}

fn forget_with(answer: Value) -> (bool, Vec<String>, Value) {
    let mut sent = Value::Null;
    let mut call = |op: &str, body: Value| {
        assert_eq!(op, "forget");
        sent = body;
        Ok(answer.clone())
    };
    let mut ui = Script::default();
    let ok = memcli::forget(&mut call, &mut ui, json!({"cwd": "D:/p", "id": 5, "confirm": "abc"})).unwrap();
    (ok, ui.lines, sent)
}

#[test]
fn a_forget_plan_prints_the_others_and_the_token_and_exits_1() {
    // the hint to retire an outdated checkpoint is gone with the retirement (0028): the plan ends with the token line
    let tail = ["To forget, run the same command with --confirm 0123456789abcdef"];
    let ids: Vec<i64> = (10..30).collect();
    let (ok, lines, sent) = forget_with(json!({"would_hide": 23, "ids": ids, "more": 3, "confirm": "0123456789abcdef", "changed": false}));
    assert!(!ok, "a plan exits 1");
    assert_eq!(sent["confirm"], "abc", "the token goes to the daemon");
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
    assert_eq!(lines, [format!("This forget would also hide 23 other checkpoint(s): {list} +3 more"), tail[0].into()]);
    // a stale token: the changed line, then the new plan; nothing forgotten
    let (ok, lines, _) = forget_with(json!({"would_hide": 1, "ids": [8], "more": 0, "confirm": "0123456789abcdef", "changed": true}));
    assert!(!ok);
    assert_eq!(lines, ["The checkpoints changed since the plan; nothing was forgotten.", "This forget would also hide 1 other checkpoint(s): 8", tail[0]]);
    // n 0
    let (ok, lines, _) = forget_with(json!({"would_hide": 0, "ids": [], "more": 0, "confirm": "0123456789abcdef", "changed": true}));
    assert!(!ok);
    assert_eq!(lines[1], "This forget now hides no other checkpoint.");
    assert!(!lines.iter().any(|l| l.contains("retire")), "{lines:?}");
    // a forget that marks prints today's output, exit 0
    let (ok, lines, _) = forget_with(json!({"root_id": 5, "forgotten": [5], "cascade": [], "superseded": [], "restore_until": null}));
    assert!(ok);
    assert_eq!(lines, ["forgot: 5 (root 5)"]);
}

#[test]
fn confirm_does_not_apply_to_purge() {
    let mut called = Vec::new();
    let mut ui = console(&["y"]);
    let mut body = memcli::target("D:/p", Some(7), None);
    body["confirm"] = json!("0123456789abcdef");
    let e = memcli::purge(&mut daemon(&mut called), &mut ui, body, &[]).unwrap_err();
    assert_eq!(e, "--confirm does not apply to --purge");
    assert!(called.is_empty() && ui.asked.is_empty());
}

// ---- 0018 P5: the list walks pages and never ends in a silent short success ----

fn item(seq: i64) -> Value {
    json!({"id": seq, "seq": seq, "kind": "checkpoint", "state": "active", "trust": "agent", "revision": 1, "expires_ms": 0, "title": format!("t{seq}")})
}

fn page(seqs: &[i64], next: Option<(&str, bool, i64)>) -> Value {
    json!({"rows": seqs.iter().map(|s| item(*s)).collect::<Vec<_>>(), "next": next.map(|(p, a, b)| json!({"project": p, "all": a, "before": b}))})
}

/// The list walk against canned answers in order; the requests it sent, the output and the result.
fn walk(answers: Vec<Result<Value, String>>, all: bool) -> (Vec<Value>, Vec<String>, Result<bool, String>) {
    let mut left: VecDeque<_> = answers.into();
    let mut asked = Vec::new();
    let mut call = |op: &str, body: Value| {
        assert_eq!(op, "list");
        asked.push(body);
        left.pop_front().expect("one more request than answers")
    };
    let mut ui = Script::default();
    let r = memcli::list(&mut call, &mut ui, "D:/p", all);
    (asked, ui.lines, r)
}

#[test]
fn the_list_walks_pages_in_order_and_sends_the_cursor_back() {
    let (asked, lines, r) = walk(vec![Ok(page(&[9, 8], Some(("p", false, 8)))), Ok(page(&[7, 3], Some(("p", false, 3)))), Ok(page(&[2], None))], false);
    assert!(r.unwrap());
    assert_eq!(lines.iter().map(|l| l.split(' ').next().unwrap()).collect::<Vec<_>>(), ["9", "8", "7", "3", "2"]);
    assert_eq!(asked[0], json!({"cwd": "D:/p", "all": false, "paged": true}));
    assert_eq!(asked[1]["cursor"], json!({"project": "p", "all": false, "before": 8}));
    assert_eq!(asked[2]["cursor"], json!({"project": "p", "all": false, "before": 3}));
    // an empty first page is the only "(none)"
    let (_, lines, r) = walk(vec![Ok(page(&[], None))], true);
    assert!(r.unwrap());
    assert_eq!(lines, ["(none)"]);
}

#[test]
fn an_older_daemons_whole_answer_is_accepted_as_the_first_answer_only() {
    let whole = json!({"rows": [{"id": 4, "kind": "checkpoint", "state": "active", "trust": "agent", "revision": 1, "expires_ms": 0, "title": "old"}]});
    let (_, lines, r) = walk(vec![Ok(whole.clone())], false);
    assert!(r.unwrap());
    assert_eq!(lines.len(), 1);
    // a later answer without a cursor is a broken walk
    let (_, lines, r) = walk(vec![Ok(page(&[5], Some(("p", false, 5)))), Ok(whole)], false);
    let e = r.unwrap_err();
    assert!(e.starts_with("the list is incomplete after 1 rows: "), "{e}");
    assert_eq!(lines.len(), 1, "what was printed stays printed");
}

#[test]
fn a_malformed_answer_is_an_error_never_an_empty_list_or_an_early_end() {
    for (what, bad) in [
        ("null", Value::Null),
        ("no rows", json!({"next": null})),
        ("rows not an array", json!({"rows": 5, "next": null})),
        ("a row that is not an object", json!({"rows": [3], "next": null})),
        ("a row without seq", json!({"rows": [{"id": 1}], "next": null})),
        ("rows out of order", page(&[3, 4], None)),
        ("a cursor that does not stop at the last row", page(&[9, 8], Some(("p", false, 9)))),
        ("a cursor of another filter", page(&[9], Some(("p", true, 9)))),
        ("a cursor without a project", json!({"rows": [item(9)], "next": {"all": false, "before": 9}})),
        ("a cursor that is not an object", json!({"rows": [item(9)], "next": 9})),
        ("an empty page with a cursor", page(&[], Some(("p", false, 1)))),
    ] {
        let (_, lines, r) = walk(vec![Ok(bad.clone())], false);
        assert!(r.is_err(), "{what}: {lines:?}");
        assert!(lines.is_empty(), "{what}: nothing is printed from an answer that is not whole: {lines:?}");
    }
    // the same after a good page: incomplete, with the rows already printed kept
    let first = page(&[9], Some(("p", false, 9)));
    for (what, bad) in [
        ("a page that moves up", page(&[9], Some(("p", false, 9)))),
        ("another project", page(&[5], Some(("q", false, 5)))),
        ("a cursor that does not move", page(&[6], Some(("p", false, 9)))),
        ("null", Value::Null),
    ] {
        let (_, lines, r) = walk(vec![Ok(first.clone()), Ok(bad)], false);
        let e = r.unwrap_err();
        assert!(e.starts_with("the list is incomplete after 1 rows: "), "{what}: {e}");
        assert_eq!(lines.len(), 1, "{what}");
    }
}

#[test]
fn a_first_error_is_plain_and_a_later_one_says_the_list_is_incomplete() {
    let (_, lines, r) = walk(vec![Err("the list is too long for this version of membaton to read whole; update membaton, then list again".into())], false);
    assert!(r.unwrap_err().starts_with("the list is too long"));
    assert!(lines.is_empty());
    let (_, lines, r) = walk(vec![Ok(page(&[9], Some(("p", false, 9)))), Err("daemon: transport".into())], false);
    assert_eq!(r.unwrap_err(), "the list is incomplete after 1 rows: daemon: transport");
    assert_eq!(lines.len(), 1);
}

#[test]
fn a_standing_row_prints_standing_never_its_sentinel_date_in_list_and_show() {
    let _zone = common::utc_labels();
    let rows = json!({"rows": [
        {"id": 9, "kind": "decision", "state": "active", "trust": "agent", "revision": 2, "expires_ms": 253_402_300_799_999i64, "title": "rule", "standing": true, "flagged": true},
        {"id": 8, "kind": "decision", "state": "superseded", "trust": "agent", "revision": 1, "expires_ms": 253_402_300_799_999i64, "title": "gone", "standing": true, "flagged": false, "retired": true, "restorable_until": 1_800_000_000_000i64},
        {"id": 7, "kind": "decision", "state": "active", "trust": "agent", "revision": 1, "expires_ms": 1_800_000_000_000i64, "title": "plain"}]});
    let mut ui = Script::default();
    let mut call = |_: &str, _: Value| Ok(rows.clone());
    assert!(memcli::list(&mut call, &mut ui, "D:/p", true).unwrap());
    assert_eq!(
        ui.lines,
        [
            "9 decision active agent r2 standing flagged to re-verify rule",
            "8 decision superseded agent r1 standing retired, restorable until 2027-01-15 08:00 UTC gone",
            "7 decision active agent r1 expires 2027-01-15 UTC plain"
        ]
    );
    assert!(!ui.lines.iter().any(|l| l.contains("9999")));
    let mut ui = Script::default();
    let mut call = |_: &str, _: Value| {
        Ok(json!({"id": 9, "kind": "decision", "state": "active", "trust": "agent", "revision": 2, "expires_ms": 253_402_300_799_999i64, "topic": "t", "standing": true, "text": "T\nB", "evidence": null,
                  "flags": [{"kind": "drift", "at_ms": 1_800_000_000_000i64, "count": 7, "paths": ["src/a.rs", "src/b.rs"], "paths_omitted": 5, "detail": "DIGEST-SECRET"},
                            {"kind": "conflict", "at_ms": 1_800_000_000_000i64, "count": 1, "detail": "DIGEST-SECRET-0123", "paths": ["DIGEST-SECRET-PATH"]}], "sources": [], "sources_more": 0}))
    };
    memcli::show(&mut call, &mut ui, "D:/p", 9).unwrap();
    assert_eq!(ui.lines, ["9 decision active agent r2 standing topic t", "T\nB", "Flags: drift x7 since 2027-01-15 UTC (src/a.rs, src/b.rs; +5 more paths), conflict since 2027-01-15 UTC"]);
    assert!(!ui.lines.join("\n").contains("SECRET"));
}

#[test]
fn a_forgotten_standing_root_and_a_retired_standing_head_never_promise_the_cli_restore() {
    let _zone = common::utc_labels();
    let rows = json!({"rows": [
        {"id": 9, "kind": "decision", "state": "forgotten", "trust": "agent", "revision": 2, "expires_ms": 253_402_300_799_999i64, "title": "std", "standing": true, "flagged": false, "forget_root_id": 9, "restorable_until": 1_800_000_000_000i64, "cli_restore": false},
        {"id": 8, "kind": "checkpoint", "state": "forgotten", "trust": "agent", "revision": 1, "expires_ms": 1_800_000_000_000i64, "title": "child", "forget_root_id": 9, "restorable_until": 1_800_000_000_000i64, "cli_restore": false},
        {"id": 7, "kind": "decision", "state": "superseded", "trust": "agent", "revision": 3, "expires_ms": 253_402_300_799_999i64, "title": "head", "standing": true, "flagged": false, "retired": true, "restorable_until": 1_800_000_000_000i64, "cli_restore": false, "agent_restore": true},
        {"id": 6, "kind": "decision", "state": "forgotten", "trust": "agent", "revision": 1, "expires_ms": 1_800_000_000_000i64, "title": "plain", "forget_root_id": 6, "restorable_until": 1_800_000_000_000i64},
        {"id": 5, "kind": "decision", "state": "forgotten", "trust": "agent", "revision": 1, "expires_ms": 1_800_000_000_000i64, "title": "late", "standing": true, "flagged": false, "forget_root_id": 5, "restorable_until": null, "cli_restore": false}]});
    let mut ui = Script::default();
    let mut call = |_: &str, _: Value| Ok(rows.clone());
    assert!(memcli::list(&mut call, &mut ui, "D:/p", true).unwrap());
    assert_eq!(
        ui.lines,
        [
            "9 decision forgotten agent r2 standing root 9 deleted from 2027-01-15 08:00 UTC; the restore command refuses a root with a standing decision std".to_string(),
            "8 checkpoint forgotten agent r1 expires 2027-01-15 UTC root 9 deleted from 2027-01-15 08:00 UTC; the restore command refuses a root with a standing decision child".to_string(),
            "7 decision superseded agent r3 standing retired, deleted from 2027-01-15 08:00 UTC; the restore command refuses it, an agent restores it only with a verified rewrite head".to_string(),
            "6 decision forgotten agent r1 expires 2027-01-15 UTC root 6 restorable until 2027-01-15 08:00 UTC plain".to_string(),
            "5 decision forgotten agent r1 standing root 5 not restorable late".to_string(),
        ]
    );
}

#[test]
fn an_old_checkpoint_row_prints_its_real_date_and_a_retired_one_says_so_and_none_says_it_is_kept_while_open() {
    // 0028: no checkpoint holds a protected position any more (the migration gave every old one a real date), so the list and show have no "kept while its
    // work is open" wording; an old row prints its stored date, and a row retired in the past keeps its retired and restorable labels
    let _zone = common::utc_labels();
    let rows = json!({"rows": [
        {"id": 8, "kind": "checkpoint", "state": "active", "trust": "agent", "revision": 1, "expires_ms": 1_800_000_000_000i64, "title": "finished or closed"},
        {"id": 7, "kind": "checkpoint", "state": "superseded", "trust": "agent", "revision": 1, "expires_ms": 1_800_000_000_000i64, "title": "taken over", "retired": true, "restorable_until": 1_800_000_000_000i64}]});
    let mut ui = Script::default();
    let mut call = |_: &str, _: Value| Ok(rows.clone());
    assert!(memcli::list(&mut call, &mut ui, "D:/p", true).unwrap());
    assert_eq!(
        ui.lines,
        [
            "8 checkpoint active agent r1 expires 2027-01-15 UTC finished or closed",
            "7 checkpoint superseded agent r1 expires 2027-01-15 UTC retired, restorable until 2027-01-15 08:00 UTC taken over"
        ]
    );
    let mut ui = Script::default();
    let mut call = |_: &str, _: Value| Ok(json!({"id": 8, "kind": "checkpoint", "state": "active", "trust": "agent", "revision": 1, "expires_ms": 1_800_000_000_000i64, "topic": null, "text": "T\nB", "evidence": null, "sources": [], "sources_more": 0}));
    memcli::show(&mut call, &mut ui, "D:/p", 8).unwrap();
    assert!(ui.lines[0].starts_with("8 checkpoint active agent r1 expires 2027-01-15 UTC"), "{:?}", ui.lines);
    assert!(!ui.lines.join("\n").contains("kept while"));
}

#[test]
fn a_project_says_whether_other_projects_can_read_it() {
    for (action, reads, words) in [("close", "closed", "is closed: no session of another project can read"), ("open", "open", "once its user has typed the name \"box\" there"), ("status", "closed", "is closed")] {
        let mut ui = Script::default();
        let mut sent = Vec::new();
        let mut call = |op: &str, body: Value| {
            sent.push((op.to_string(), body));
            Ok(json!({"project": "box", "reads": reads}))
        };
        assert_eq!(memcli::project_reads(&mut call, &mut ui, "D:/p", action), Ok(true));
        assert_eq!(sent, [("project-reads".to_string(), json!({"cwd": "D:/p", "action": action}))]);
        assert!(ui.lines.len() == 1 && ui.lines[0].starts_with("Project \"box\" ") && ui.lines[0].contains(words), "{:?}", ui.lines);
    }
}
