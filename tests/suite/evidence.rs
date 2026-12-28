//! 0017 P4 quote evidence (spec 5.1, plan table A) over synthetic transcripts of both hosts: typed text only, the strong and the weak
//! source, redaction, window edges and what a failed check may say. No real transcript, host or credential is read; the secrets are
//! made-up strings of the shape the redactor knows.
use crate::common;

use common::TempDir;
use membaton::evidence::{self, Bound, Head, Proof, normalize, pieces, scan};
use membaton::exclusion::State;
use membaton::scope::Host;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::Path;

const MAX: usize = 2000;
/// A made-up key of the "sk-" shape (20+ URL-safe characters with a digit); not a credential of anyone.
const KEY: &str = "sk-proj0123456789abcdefghijkl";
const NONCE: &str = "0123456789abcdef";

fn lines(dir: &Path, name: &str, recs: &[Value]) -> String {
    let p = dir.join(name);
    let mut b = Vec::new();
    for r in recs {
        b.extend(r.to_string().as_bytes());
        b.push(b'\n');
    }
    std::fs::write(&p, b).unwrap();
    p.to_string_lossy().into_owned()
}

fn bound(host: Host, sid: &str, path: &str) -> Bound {
    Bound { host, session: sid.into(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: path.into(), cand: None }
}

fn claude(sid: &str, content: Value) -> Value {
    json!({"type": "user", "sessionId": sid, "entrypoint": "cli", "message": {"role": "user", "content": content}})
}

fn meta(id: &str, originator: &str) -> Value {
    json!({"type": "session_meta", "payload": {"id": id, "originator": originator}})
}

/// A completed user message that names its conversation: the explicit `thread_id` of the event (beside `item`).
fn codex_in(thread: Value, texts: &[&str]) -> Value {
    let mut r = codex(texts);
    r["payload"]["thread_id"] = thread;
    r
}

fn codex(texts: &[&str]) -> Value {
    let content: Vec<Value> = texts.iter().map(|t| json!({"type": "text", "text": t})).collect();
    json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": content}}})
}

// ---- 0036 (U247): synthetic records in the shapes the host writes; the other suite modules use them too ----

/// One question of the question tool, its options by label.
pub(crate) fn question(text: &str, labels: &[&str], multi: bool) -> Value {
    let options: Vec<Value> = labels.iter().map(|l| json!({"label": l, "description": format!("what {l} would mean")})).collect();
    json!({"question": text, "header": "Header marker words", "multiSelect": multi, "options": options})
}

/// An assistant record that calls the question tool.
pub(crate) fn asked(sid: &str, id: &str, questions: &[Value]) -> Value {
    json!({"type": "assistant", "sessionId": sid, "isSidechain": false, "entrypoint": "cli",
           "message": {"role": "assistant", "content": [{"type": "tool_use", "id": id, "name": "AskUserQuestion", "input": {"questions": questions}}]}})
}

/// The record of an answered call: `answers` is question text to answer string.
pub(crate) fn answered(sid: &str, id: &str, questions: &[Value], answers: Value) -> Value {
    json!({"type": "user", "sessionId": sid, "isSidechain": false, "entrypoint": "cli",
           "permissionDecision": {"decision": "accept", "source": "user_temporary", "grantScope": "g", "reasonCode": "r"},
           "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": "the result text of the tool call"}]},
           "toolUseResult": {"questions": questions, "answers": answers, "annotations": {}}})
}

/// The members a call made from inside another tool carries, on a call or an answer record.
pub(crate) fn virtually(mut r: Value) -> Value {
    for (k, v) in [("isVirtual", json!(true)), ("madeBy", json!("other")), ("turnCompanion", json!(true)), ("toolResultScreened", json!(true)), ("visibleToRemoteClients", json!(true))] {
        r[k] = v;
    }
    if r["type"] == "assistant" {
        r["message"]["content"][0]["caller"] = json!({"type": "direct"});
    }
    r
}

/// A message typed while the agent works.
pub(crate) fn queued(sid: &str, prompt: Value) -> Value {
    json!({"type": "attachment", "sessionId": sid, "isSidechain": false, "entrypoint": "cli",
           "attachment": {"type": "queued_command", "commandMode": "prompt", "origin": {"kind": "human"}, "humanTurn": true,
                          "prompt": prompt, "delivery_id": "d1", "source_uuid": "u1", "timestamp": "2000-01-01T00:00:00Z"}})
}

/// "strong", "weak" or the failure code.
fn verdict(p: &Proof) -> String {
    match p {
        Proof::Verified(v) if v.strong => "strong".into(),
        Proof::Verified(_) => "weak".into(),
        Proof::Failed(c) => (*c).into(),
    }
}

fn check(host: Host, sid: &str, path: &str, quote: &str) -> String {
    verdict(&evidence::verify(bound(host, sid, path), quote, MAX, None))
}

fn claude_check(recs: &[Value], quote: &str) -> String {
    let d = TempDir::new("ev");
    let p = lines(d.path(), "t.jsonl", recs);
    check(Host::Claude, "s1", &p, quote)
}

fn codex_check(recs: &[Value], quote: &str) -> String {
    let d = TempDir::new("ev");
    let p = lines(d.path(), "t.jsonl", recs);
    check(Host::Codex, "s1", &p, quote)
}

#[test]
fn claude_typed_text_is_strong_only_from_the_interactive_entrypoint() {
    let q = "keep the report order stable";
    assert_eq!(claude_check(&[claude("s1", json!("Please keep the report order stable, always."))], q), "strong");
    assert_eq!(claude_check(&[claude("s1", json!([{"type": "text", "text": "Please keep the report order stable, always."}]))], q), "strong");
    for ep in [json!("sdk-cli"), json!("sdk-ts"), json!(null), json!(7)] {
        let mut r = claude("s1", json!("Please keep the report order stable, always."));
        r["entrypoint"] = ep;
        assert_eq!(claude_check(&[r], q), "weak");
    }
    let mut r = claude("s1", json!("Please keep the report order stable, always."));
    r.as_object_mut().unwrap().remove("entrypoint");
    assert_eq!(claude_check(&[r], q), "weak");
}

#[test]
fn claude_records_that_are_not_typed_input_hold_no_evidence() {
    let q = "keep the report order stable";
    let text = json!("Please keep the report order stable, always.");
    let mut cases: Vec<(&str, Value)> = Vec::new();
    for flag in ["isSidechain", "isMeta", "isCompactSummary", "isApiErrorMessage"] {
        let mut r = claude("s1", text.clone());
        r[flag] = json!(true);
        cases.push((flag, r));
        // malformed values are no "false": the whole record is out, also beside the other flags set properly
        for bad in [json!("true"), json!(1), json!("false"), json!([]), json!({})] {
            let mut r = claude("s1", text.clone());
            r["isSidechain"] = json!(false);
            r["isMeta"] = json!(false);
            r[flag] = bad;
            cases.push((flag, r));
        }
    }
    let mut r = claude("s1", text.clone());
    r["toolUseResult"] = json!({"stdout": "x"});
    cases.push(("toolUseResult", r));
    let mut r = claude("s1", text.clone());
    r["message"]["role"] = json!("assistant");
    cases.push(("role", r));
    cases.push(("session", claude("other", text.clone())));
    for (what, r) in cases {
        assert_eq!(claude_check(&[r], q), "not_found", "{what}");
    }
    // explicit false and null flags are fine
    let mut r = claude("s1", text);
    r["isMeta"] = json!(false);
    r["isApiErrorMessage"] = json!(null);
    assert_eq!(claude_check(&[r], q), "strong");
}

#[test]
fn image_and_document_siblings_are_fine_unless_they_hold_text() {
    let q = "keep the report order stable";
    let t = json!({"type": "text", "text": "Please keep the report order stable, always."});
    assert_eq!(claude_check(&[claude("s1", json!([t.clone(), {"type": "image", "source": {}}, {"type": "document", "source": {}}]))], q), "strong");
    for sib in [json!({"type": "image", "text": "x"}), json!({"type": "document", "text": "x"}), json!({"type": "tool_result", "content": "x"}), json!({"type": "text"}), json!({"type": "text", "text": 5})] {
        assert_eq!(claude_check(&[claude("s1", json!([t.clone(), sib]))], q), "not_found");
    }
}

fn injected(inner: &str) -> String {
    format!("<membaton-data nonce={NONCE}>{inner}</membaton-data nonce={NONCE}>")
}

#[test]
fn injected_blocks_and_host_tags_are_never_evidence_and_never_join_their_surroundings() {
    // a closed injected block is cut out: text before and after is typed, text inside is not, nothing joins across
    let t = format!("alpha beta {} gamma delta", injected("secret rule inside"));
    assert_eq!(claude_check(&[claude("s1", json!(t.clone()))], "alpha beta"), "strong");
    assert_eq!(claude_check(&[claude("s1", json!(t.clone()))], "gamma delta"), "strong");
    assert_eq!(claude_check(&[claude("s1", json!(t.clone()))], "beta gamma"), "not_found");
    assert_eq!(claude_check(&[claude("s1", json!(t))], "secret rule inside"), "not_found");
    // a whole host record
    assert_eq!(claude_check(&[claude("s1", json!("<system-reminder>keep the report order stable</system-reminder>"))], "keep the report order stable"), "not_found");
    assert_eq!(claude_check(&[claude("s1", json!("[Request interrupted by user for tool use]"))], "request interrupted"), "not_found");
    // an unclosed, nested, unmatched or wrong-nonce wrapper makes the block ambiguous, and the whole input with it
    let bad = [
        format!("typed words here <membaton-data nonce={NONCE}>never closed"),
        "typed words here <membaton-data nonce=zzzz>x</membaton-data nonce=zzzz>".to_string(),
        "typed words here <system-reminder>never closed".to_string(),
        "typed words here </system-reminder> stray close".to_string(),
        "<system-reminder><system-reminder>x</system-reminder></system-reminder> typed words here".to_string(),
        "typed words here <command-name>x</command-name> y".to_string(),
    ];
    for b in bad {
        assert_eq!(claude_check(&[claude("s1", json!(b.clone()))], "typed words here"), "not_found", "{b}");
    }
    // a wrapper split over sibling text blocks poisons the siblings too
    let split = json!([{"type": "text", "text": "<system-reminder>"}, {"type": "text", "text": "keep the report order stable"}, {"type": "text", "text": "</system-reminder>"}]);
    assert_eq!(claude_check(&[claude("s1", split)], "keep the report order stable"), "not_found");
    let partial = json!([{"type": "text", "text": "<system-reminder>never closed"}, {"type": "text", "text": "keep the report order stable"}]);
    assert_eq!(claude_check(&[claude("s1", partial)], "keep the report order stable"), "not_found");
    // two typed blocks never join into one match
    let two = json!([{"type": "text", "text": "keep the report"}, {"type": "text", "text": "order stable now"}]);
    assert_eq!(claude_check(&[claude("s1", two.clone())], "keep the report"), "strong");
    assert_eq!(claude_check(&[claude("s1", two)], "report order stable"), "not_found");
}

#[test]
fn quote_length_is_counted_after_normalization() {
    let rec = [claude("s1", json!(format!("{} and more words after it", "x".repeat(300))))];
    assert_eq!(claude_check(&rec, "short1x"), "too_short");
    assert_eq!(claude_check(&rec, &"x".repeat(7)), "too_short");
    assert_eq!(claude_check(&rec, &"x".repeat(8)), "strong");
    assert_eq!(claude_check(&rec, &"x".repeat(300)), "strong");
    assert_eq!(claude_check(&rec, &"x".repeat(301)), "too_long");
    // whitespace runs collapse before counting: eight scalars once collapsed
    assert_eq!(claude_check(&rec, "xxxx      \n\t   xx"), "too_short", "seven scalars once collapsed");
    assert_eq!(claude_check(&rec, "xxxx      \n\t   xxx"), "not_found", "eight scalars pass the length check");
    assert_eq!(claude_check(&[claude("s1", json!("find the Order of the report"))], "  THE   order\nof the "), "strong");
    assert_eq!(claude_check(&[claude("s1", json!("find the Order of the report"))], "the   ORDER of the"), "strong");
    // NFC and case: a decomposed accent in the transcript matches a composed one in the quote
    assert_eq!(claude_check(&[claude("s1", json!("Gr\u{00fc}\u{00df}e an die CAFE\u{0301} Runde"))], "caf\u{00e9} runde"), "strong");
    assert_eq!(normalize("  A\u{0301}  B\n"), "\u{00e1} b");
}

#[test]
fn whole_input_length_counts_every_block_against_the_text_limit() {
    let block = |n: usize| json!({"type": "text", "text": "y".repeat(n)});
    let typed = json!({"type": "text", "text": "keep the report order stable"});
    let len = "keep the report order stable".chars().count();
    let rec = |n: usize| claude("s1", json!([typed.clone(), block(n)]));
    let q = "keep the report order stable";
    assert_eq!(claude_check(&[rec(MAX - len)], q), "strong", "exactly the limit");
    assert_eq!(claude_check(&[rec(MAX - len + 1)], q), "weak", "one scalar over");
    // scalars, not bytes: multi-byte text counts once per character
    let wide = claude("s1", json!([typed.clone(), {"type": "text", "text": "\u{3042}".repeat(MAX - len)}]));
    assert_eq!(claude_check(&[wide], q), "strong");
}

#[test]
fn secrets_are_cut_out_before_matching_and_never_become_evidence() {
    let text = format!("use {KEY} for access when you deploy");
    let rec = [claude("s1", json!(text))];
    // the quote itself holds a secret
    assert_eq!(claude_check(&rec, &format!("use {KEY} for access")), "redacted");
    // a piece of the secret is not evidence either, nor a case-folded one
    assert_eq!(claude_check(&rec, "proj0123456789abcdef"), "redacted");
    assert_eq!(claude_check(&rec, "PROJ0123456789ABCDEF"), "redacted");
    // text around the removed span matches, but never across it
    assert_eq!(claude_check(&rec, "for access when you deploy"), "strong");
    assert_eq!(claude_check(&rec, "use for access"), "not_found");
    // an upper-case secret's lower-cased text is no evidence
    let aws = [claude("s1", json!("Key: AKIAIOSFODNN7EXAMPLE end of the line here"))];
    assert_eq!(claude_check(&aws, "akiaiosfodnn7example"), "redacted");
    assert_eq!(claude_check(&aws, "end of the line here"), "strong");
    // the removed span leaves two pieces, never one joined text and never a marker
    assert_eq!(pieces(&format!("a {KEY} b"), None), vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn pieces_are_the_reusable_cut_of_one_span() {
    let p = pieces(&format!("first part here {KEY} second part there"), None);
    assert_eq!(p, vec!["first part here".to_string(), "second part there".to_string()]);
    assert_eq!(pieces("Plain   TEXT", None), vec!["plain text".to_string()]);
    assert!(pieces(KEY, None).is_empty());
}

#[test]
fn a_missing_unreadable_or_unrecognized_transcript_fails_with_a_fixed_code() {
    let d = TempDir::new("ev");
    let q = "keep the report order stable";
    assert_eq!(check(Host::Claude, "s1", &d.path().join("none.jsonl").to_string_lossy(), q), "no_transcript");
    assert_eq!(check(Host::Claude, "s1", &d.path().to_string_lossy(), q), "unreadable");
    let p = lines(d.path(), "f.jsonl", &[json!({"type": "nonsense"}), json!({"x": 1}), json!([1])]);
    assert_eq!(check(Host::Claude, "s1", &p, q), "format_unknown");
    // a file with known lines is read; a broken, partial or non-UTF-8 line beside them is just skipped
    let mut b = Vec::new();
    b.extend(b"{broken\n");
    b.extend(b"\xff\xfe\n");
    b.extend(claude("s1", json!("Please keep the report order stable, always.")).to_string().as_bytes());
    b.push(b'\n');
    let p = d.path().join("g.jsonl");
    std::fs::write(&p, &b).unwrap();
    assert_eq!(check(Host::Claude, "s1", &p.to_string_lossy(), q), "strong");
    // the last line without its LF is not read yet (the host may still be writing it)
    let mut b = Vec::new();
    b.extend(claude("s1", json!("an earlier input that is complete")).to_string().as_bytes());
    b.push(b'\n');
    b.extend(claude("s1", json!("Please keep the report order stable, always.")).to_string().as_bytes());
    std::fs::write(&p, &b).unwrap();
    assert_eq!(check(Host::Claude, "s1", &p.to_string_lossy(), q), "not_found");
    // a quote that fails before reading never needs the file
    assert_eq!(check(Host::Claude, "s1", &d.path().join("none.jsonl").to_string_lossy(), "short"), "too_short");
}

#[test]
fn codex_origin_decides_strong_and_a_foreign_first_line_is_unbound() {
    let q = "keep the report order stable";
    let t = codex(&["Please keep the report order stable, always."]);
    for (o, want) in [("codex-tui", "strong"), ("Codex Desktop", "strong"), ("codex_exec", "weak"), ("codex_cli_rs", "weak"), ("", "weak")] {
        assert_eq!(codex_check(&[meta("s1", o), t.clone()], q), want, "{o}");
    }
    // no session_meta first line: the origin is unknown, so weak; another session's first line: not this session's file
    assert_eq!(codex_check(std::slice::from_ref(&t), q), "weak");
    assert_eq!(codex_check(&[meta("other", "codex-tui"), t.clone()], q), "unbound");
    assert_eq!(codex_check(&[json!({"type": "session_meta", "payload": {"originator": "codex-tui"}}), t.clone()], q), "unbound");
    // an item that is not a completed user message holds no evidence
    let a = json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "AgentMessage", "content": [{"type": "text", "text": "Please keep the report order stable, always."}]}}});
    assert_eq!(codex_check(&[meta("s1", "codex-tui"), a], q), "not_found");
    // non-text elements beside text are fine; text-bearing unknown elements are not
    let img = json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": "Please keep the report order stable, always."}, {"type": "input_image"}]}}});
    assert_eq!(codex_check(&[meta("s1", "codex-tui"), img], q), "strong");
    let bad = json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": "Please keep the report order stable, always."}, {"type": "mystery", "text": "x"}]}}});
    assert_eq!(codex_check(&[meta("s1", "codex-tui"), bad], q), "not_found");
}

#[test]
fn conflicting_codex_origins_make_every_input_weak_even_between_two_allowed_ones() {
    let q = "keep the report order stable";
    let t = codex(&["Please keep the report order stable, always."]);
    // the later record of the same session names a different originator: two interactive ones, an exec one, none
    for later in ["Codex Desktop", "codex_exec", ""] {
        assert_eq!(codex_check(&[meta("s1", "codex-tui"), t.clone(), meta("s1", later)], q), "weak", "{later}");
        assert_eq!(codex_check(&[meta("s1", "codex-tui"), meta("s1", later), t.clone()], q), "weak", "{later}");
    }
    // the same originator repeated (a resume) stays strong
    assert_eq!(codex_check(&[meta("s1", "codex-tui"), t.clone(), meta("s1", "codex-tui")], q), "strong");
    // history copied from another session (its own meta in between) is no evidence; the session speaking again is
    let copied = codex(&["Another session said: keep the report order stable, always."]);
    assert_eq!(codex_check(&[meta("s1", "codex-tui"), meta("other", "Codex Desktop"), copied.clone(), meta("s1", "codex-tui")], q), "not_found");
    assert_eq!(codex_check(&[meta("s1", "codex-tui"), meta("other", "Codex Desktop"), copied, meta("s1", "codex-tui"), t], q), "strong");
}

/// A transcript with more than 8 MiB of padding lines of a known type between `head` and `tail`.
fn padded(dir: &Path, host: Host, head: &[Value], tail: &[Value], middle_mib: usize) -> String {
    let p = dir.join("big.jsonl");
    let mut b = Vec::new();
    for r in head {
        b.extend(r.to_string().as_bytes());
        b.push(b'\n');
    }
    let ty = if host == Host::Claude { "progress" } else { "turn_context" };
    let pad = json!({"type": ty, "payload": {"x": "p".repeat(100_000)}}).to_string();
    for _ in 0..middle_mib * 10 + 1 {
        b.extend(pad.as_bytes());
        b.push(b'\n');
    }
    for r in tail {
        b.extend(r.to_string().as_bytes());
        b.push(b'\n');
    }
    std::fs::write(&p, b).unwrap();
    p.to_string_lossy().into_owned()
}

#[test]
fn the_whole_transcript_is_read_and_copied_history_still_counts_for_nothing() {
    let d = TempDir::new("ev");
    let q = "keep the report order stable";
    let t = claude("s1", json!("Please keep the report order stable, always."));
    // Claude: the whole file is read, so an input far before the end is found
    let p = padded(d.path(), Host::Claude, std::slice::from_ref(&t), &[claude("s1", json!("a different later input"))], 9);
    assert_eq!(check(Host::Claude, "s1", &p, q), "strong");
    let p = padded(d.path(), Host::Claude, &[], std::slice::from_ref(&t), 9);
    assert_eq!(check(Host::Claude, "s1", &p, q), "strong");
    // Codex: the first line decides the origin, and everything after it is attributed from there
    let c = codex(&["Please keep the report order stable, always."]);
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], std::slice::from_ref(&c), 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "strong");
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], &[meta("s1", "codex-tui"), c.clone()], 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "strong");
    // a later record of the same session naming another originator is a conflict with the first line
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], &[meta("s1", "Codex Desktop"), c.clone()], 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "weak");
    // another session's record starts copied history
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], &[meta("other", "codex-tui"), c.clone()], 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "not_found");
    // the first line of a foreign file is unbound however long the file is
    let p = padded(d.path(), Host::Codex, &[meta("other", "codex-tui")], &[meta("s1", "codex-tui"), c], 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "unbound");
}

#[test]
fn the_newest_strong_match_is_preferred_and_digests_follow_only_typed_text() {
    let d = TempDir::new("ev");
    let strong = claude("s1", json!("Remember the widgets are blue always."));
    let mut weak = claude("s1", json!("And the widgets are blue always, truly."));
    weak["entrypoint"] = json!("sdk-cli");
    let p = lines(d.path(), "a.jsonl", &[strong.clone(), weak.clone()]);
    assert_eq!(check(Host::Claude, "s1", &p, "the widgets are blue always"), "strong", "an older strong match beats a newer weak one");
    let p = lines(d.path(), "b.jsonl", &[weak, strong]);
    assert_eq!(check(Host::Claude, "s1", &p, "the widgets are blue always"), "strong");
    // the digest: same typed text with another secret is the same attestation; other text, another session, another host differ
    let digest = |sid: &str, host: Host, rec: Value| {
        let p = lines(d.path(), &format!("{sid}-{}.jsonl", host.as_str()), &[rec]);
        match evidence::verify(bound(host, sid, &p), "widgets are blue", MAX, None) {
            Proof::Verified(v) => v.attest,
            Proof::Failed(c) => panic!("{c}"),
        }
    };
    let a = digest("s1", Host::Claude, claude("s1", json!(format!("widgets are blue {KEY} please"))));
    let b = digest("s1", Host::Claude, claude("s1", json!("widgets are blue sk-proj9999999999zzzzzzzzzz please")));
    assert_eq!(a, b, "a secret's value never reaches the digest");
    assert_ne!(a, digest("s1", Host::Claude, claude("s1", json!(format!("widgets are blue {KEY} PLEASE!")))));
    assert_ne!(a, digest("s2", Host::Claude, claude("s2", json!(format!("widgets are blue {KEY} please")))));
    assert_eq!(a.len(), 64);
}

#[test]
fn spans_come_in_source_order_with_disjoint_offsets_and_debug_never_prints_text() {
    let recs = [
        claude("s1", json!(format!("first typed words {} and more typed words", injected("inner")))),
        claude("s1", json!([{"type": "text", "text": "second typed one"}, {"type": "text", "text": "third typed two"}])),
        json!({"type": "assistant", "sessionId": "s1"}),
        claude("s1", json!("fourth input")),
    ];
    let mut text = Vec::new();
    let mut starts = Vec::new();
    for r in &recs {
        starts.push(text.len() as u64);
        text.extend(r.to_string().as_bytes());
        text.push(b'\n');
    }
    let typed = scan(Host::Claude, "s1", Head::Missing, &text, 0);
    assert_eq!((typed.known, typed.unknown), (4, 0));
    let offsets: Vec<u64> = typed.inputs.iter().map(|i| i.offset).collect();
    assert_eq!(offsets, vec![starts[0], starts[1], starts[3]]);
    let spans: Vec<(u64, usize)> = typed.inputs.iter().flat_map(|i| i.spans.iter().map(|s| (s.offset, s.block))).collect();
    assert_eq!(spans, vec![(starts[0], 0), (starts[0], 0), (starts[1], 0), (starts[1], 1), (starts[3], 0)]);
    for i in &typed.inputs {
        for s in &i.spans {
            assert!(s.start < s.end);
        }
    }
    let dbg = format!("{typed:?}");
    for leak in ["typed words", "second typed", "fourth input"] {
        assert!(!dbg.contains(leak), "{dbg}");
    }
    // a verified result prints neither digest nor quote
    let d = TempDir::new("ev");
    let p = lines(d.path(), "d.jsonl", &recs);
    let proof = evidence::verify(bound(Host::Claude, "s1", &p), "fourth input", MAX, None);
    let dbg = format!("{proof:?}");
    let Proof::Verified(v) = &proof else { panic!("{dbg}") };
    assert!(!dbg.contains(&v.attest) && !dbg.contains("fourth input"), "{dbg}");
    // a window starting inside a file reads from complete lines only
    let cut = &text[(starts[1] as usize) + 5..];
    let from = cut.iter().position(|&b| b == b'\n').unwrap() + 1;
    let t2 = scan(Host::Claude, "s1", Head::Missing, &cut[from..], starts[1] + 5 + from as u64);
    assert_eq!(t2.inputs.len(), 1);
}

const QUOTE: &str = "keep the report order stable";
const SAID: &str = "Please keep the report order stable, always.";

#[test]
fn an_explicit_thread_id_must_name_the_bound_conversation() {
    let h = meta("s1", "codex-tui");
    // a matching id counts, as before; a missing one counts while the attribution is unambiguous (the legacy shape)
    assert_eq!(codex_check(&[h.clone(), codex_in(json!("s1"), &[SAID])], QUOTE), "strong");
    assert_eq!(codex_check(&[h.clone(), codex(&[SAID])], QUOTE), "strong");
    // another conversation's id, and every malformed one, is no evidence, also inside the session's own section
    for bad in [json!("other"), json!(""), json!("S1"), json!(null), json!(1), json!(true), json!(["s1"]), json!({"id": "s1"}), json!("s1 ")] {
        assert_eq!(codex_check(&[h.clone(), codex_in(bad.clone(), &[SAID])], QUOTE), "not_found", "{bad}");
    }
    // only the item of the other conversation is out: its neighbour of this one still counts
    assert_eq!(codex_check(&[h.clone(), codex_in(json!("other"), &["keep the report order stable, said another"]), codex_in(json!("s1"), &["and also remember the widgets"])], "remember the widgets"), "strong");
    assert_eq!(codex_check(&[h, codex_in(json!("other"), &["keep the report order stable, said another"]), codex_in(json!("s1"), &["and also remember the widgets"])], QUOTE), "not_found");
}

#[test]
fn the_root_session_id_is_not_the_conversation_id() {
    // payload.id names the conversation; a session_id naming the root of a fork must not stand in for it
    let foreign = json!({"type": "session_meta", "payload": {"id": "other", "session_id": "s1", "originator": "codex-tui"}});
    assert_eq!(codex_check(&[foreign, codex_in(json!("s1"), &[SAID])], QUOTE), "unbound");
    let own = json!({"type": "session_meta", "payload": {"id": "s1", "session_id": "root", "originator": "codex-tui"}});
    assert_eq!(codex_check(&[own.clone(), codex_in(json!("s1"), &[SAID])], QUOTE), "strong");
    assert_eq!(codex_check(&[own, codex_in(json!("root"), &[SAID])], QUOTE), "not_found", "an item of the root conversation is not this one's");
}

#[test]
fn a_fork_gives_copied_history_nothing_and_its_own_explicit_items_count() {
    let parent_said = "the parent talked: keep the report order stable, always";
    let fork = [
        meta("s1", "codex-tui"),
        meta("parent", "Codex Desktop"),
        codex_in(json!("parent"), &[parent_said]),
        codex(&["the parent too, without a thread id: keep the report order stable"]),
    ];
    // nothing of the copied section counts, with or without an id
    assert_eq!(codex_check(&fork, QUOTE), "not_found");
    // the fork's own item names its conversation: it counts although no record of the session repeats after the copied section
    let mut own = fork.to_vec();
    own.push(codex_in(json!("s1"), &["now keep the widgets blue, always"]));
    assert_eq!(codex_check(&own, "keep the widgets blue"), "strong");
    assert_eq!(codex_check(&own, QUOTE), "not_found");
    // an item without an id after the copied section stays unattributed (fail closed) until the session's own record shows
    let mut legacy = fork.to_vec();
    legacy.push(codex(&["a later input without any id, keep the widgets blue"]));
    assert_eq!(codex_check(&legacy, "keep the widgets blue"), "not_found");
    legacy.push(meta("s1", "codex-tui"));
    legacy.push(codex(&["after its own record, keep the gadgets red"]));
    assert_eq!(codex_check(&legacy, "keep the gadgets red"), "strong");
    assert_eq!(codex_check(&legacy, "keep the widgets blue"), "not_found", "what came before the record stays unattributed");
    // the origin of an explicit item is still the first line's: a copied section's other originator is no vote
    let weak_head = [meta("s1", "codex_exec"), meta("parent", "codex-tui"), codex_in(json!("s1"), &[SAID])];
    assert_eq!(codex_check(&weak_head, QUOTE), "weak");
}

#[test]
fn explicit_threads_identify_own_inputs_in_a_long_rollout() {
    let d = TempDir::new("ev");
    let head = [meta("s1", "codex-tui")];
    let said = codex_in(json!("s1"), &[SAID]);
    // far from the session's own record, an explicit own item counts and so does an id-less one
    let p = padded(d.path(), Host::Codex, &head, std::slice::from_ref(&said), 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "strong");
    let p = padded(d.path(), Host::Codex, &head, &[codex(&[SAID])], 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "strong");
    // another conversation's item and a malformed id never count there
    for bad in [json!("other"), json!(null), json!(7)] {
        let p = padded(d.path(), Host::Codex, &head, &[codex_in(bad.clone(), &[SAID])], 9);
        assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "not_found", "{bad}");
    }
    // copied history: the foreign section is out, the explicit own item after it counts
    let tail = [meta("parent", "Codex Desktop"), codex_in(json!("parent"), &["copied: keep the gadgets red"]), codex(&["copied too: keep the gadgets red"]), codex_in(json!("s1"), &["own: keep the widgets blue"])];
    let p = padded(d.path(), Host::Codex, &head, &tail, 9);
    assert_eq!(check(Host::Codex, "s1", &p, "keep the widgets blue"), "strong");
    assert_eq!(check(Host::Codex, "s1", &p, "keep the gadgets red"), "not_found");
    // the first line is still checked on its own: a foreign one is unbound whatever follows names, a weak origin stays weak,
    // and the same conversation naming another originator later is a conflict
    let p = padded(d.path(), Host::Codex, &[meta("other", "codex-tui")], std::slice::from_ref(&said), 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "unbound");
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex_exec")], std::slice::from_ref(&said), 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "weak");
    let p = padded(d.path(), Host::Codex, &head, &[meta("s1", "Codex Desktop"), said.clone()], 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "weak");
    // a partial last line (not yet flushed) is never read
    let p = padded(d.path(), Host::Codex, &head, &[], 9);
    let mut b = std::fs::read(&p).unwrap();
    b.extend(said.to_string().as_bytes());
    std::fs::write(&p, b).unwrap();
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "not_found");
}

#[test]
fn scan_attributes_by_thread_for_reuse_by_the_summarizer() {
    // the shared scanner: an explicit own item counts without any record of the session in the window (base > 0), others do not
    let own = codex_in(json!("s1"), &["own input here"]);
    let foreign = codex_in(json!("other"), &["foreign input here"]);
    let legacy = codex(&["legacy input here"]);
    let mut text = Vec::new();
    for r in [&own, &foreign, &legacy] {
        text.extend(r.to_string().as_bytes());
        text.push(b'\n');
    }
    let head = Head::Meta { origin: Some("codex-tui") };
    let t = scan(Host::Codex, "s1", head, &text, 1000);
    assert_eq!(t.inputs.len(), 1);
    assert!(t.inputs[0].interactive && t.inputs[0].spans[0].text == "own input here");
    let t = scan(Host::Codex, "s1", head, &text, 0);
    assert_eq!(t.inputs.len(), 2, "from the start of the file an id-less input is the session's own");
}

fn split_blocks(parts: &[&str]) -> Vec<Value> {
    parts.iter().map(|t| json!({"type": "text", "text": t})).collect()
}

#[test]
fn a_wrapper_split_inside_its_tag_names_across_blocks_is_no_evidence() {
    let q = "keep the report order stable";
    let splits: Vec<Vec<String>> = vec![
        // the quote sits in a middle block holding only fragments of the tags
        vec!["<system-".into(), format!("reminder>{q}</system-"), "reminder>".into()],
        vec!["<".into(), format!("system-reminder>{q}</"), "system-reminder>".into()],
        vec!["<system-reminder".into(), format!(">{q}</system-reminder"), ">".into()],
        vec!["<membaton-".into(), format!("data nonce={NONCE}>{q}</membaton-"), format!("data nonce={NONCE}>")],
        vec!["<command-".into(), format!("name>{q}</command-"), "name>".into()],
        // only the opening is split, or only the closing
        vec!["<system-".into(), format!("reminder>{q}")],
        vec![format!("{q}</system-"), "reminder>".into()],
        // a typed block beside the split ones stays out with them
        vec!["typed words before".into(), "<system-".into(), format!("reminder>{q}</system-"), "reminder>".into()],
    ];
    for parts in &splits {
        let p: Vec<&str> = parts.iter().map(String::as_str).collect();
        let blocks = split_blocks(&p);
        assert_eq!(claude_check(&[claude("s1", json!(blocks))], q), "not_found", "claude {parts:?}");
        let content: Vec<Value> = p.iter().map(|t| json!({"type": "text", "text": t})).collect();
        let rec = json!({"type": "event_msg", "payload": {"type": "item_completed", "thread_id": "s1", "item": {"type": "UserMessage", "content": content}}});
        assert_eq!(codex_check(&[meta("s1", "codex-tui"), rec], q), "not_found", "codex {parts:?}");
    }
    // controls: separate typed blocks and a closed injected block between typed blocks keep working; no block joins another
    let ok = json!([{"type": "text", "text": "keep the report order"}, {"type": "text", "text": injected("secret")}, {"type": "text", "text": "stable always, thanks"}]);
    assert_eq!(claude_check(&[claude("s1", ok.clone())], "keep the report order"), "strong");
    assert_eq!(claude_check(&[claude("s1", ok)], q), "not_found", "no match across blocks");
    let angle = json!([{"type": "text", "text": "use a < b and c <"}, {"type": "text", "text": "keep the report order stable, a > b"}]);
    assert_eq!(claude_check(&[claude("s1", angle)], q), "strong", "plain angle brackets are text");
}

/// The verdict of one input made of these text blocks, as a Claude record and as a Codex item of the bound conversation.
fn both(parts: &[&str], quote: &str) -> (String, String) {
    let content: Vec<Value> = parts.iter().map(|t| json!({"type": "text", "text": t})).collect();
    let rec = json!({"type": "event_msg", "payload": {"type": "item_completed", "thread_id": "s1", "item": {"type": "UserMessage", "content": content.clone()}}});
    (claude_check(&[claude("s1", json!(content))], quote), codex_check(&[meta("s1", "codex-tui"), rec], quote))
}

#[test]
fn a_wrapper_that_nests_repeats_a_nonce_or_hides_behind_an_interruption_notice_is_ambiguous_on_both_hosts() {
    let q = "keep the report order stable";
    let (n1, n2) = (NONCE, "fedcba9876543210");
    let open = |n: &str| format!("<membaton-data nonce={n}>");
    let close = |n: &str| format!("</membaton-data nonce={n}>");
    let one_block = [
        // the same nonce opened twice, closed once: the outer wrapper is still open, so what follows may be inside it
        format!("{}outer {}inner{} {q}", open(n1), open(n1), close(n1)),
        format!("typed words first {}outer {}inner{} {q}", open(n1), open(n1), close(n1)),
        // different nonces, properly nested: the inner block is no sibling of the typed text
        format!("{}a {}b{} c{} {q}", open(n1), open(n2), close(n2), close(n1)),
        // a close of another nonce inside the block, or one of the same nonce twice
        format!("{}a {} b{} {q}", open(n1), close(n2), close(n1)),
        format!("{}a{} b {} {q}", open(n1), close(n1), close(n1)),
        format!("{}a{} {q} {}", open(n1), close(n1), open(n2)),
    ];
    for t in &one_block {
        assert_eq!(both(&[t.as_str()], q), ("not_found".into(), "not_found".into()), "{t}");
    }
    // the same text spread over sibling blocks: the unclosed outer wrapper may run on into them
    let siblings: [[String; 2]; 3] = [
        [format!("{}outer {}inner{}", open(n1), open(n1), close(n1)), q.to_string()],
        [format!("{}a {}b{} c{}", open(n1), open(n2), close(n2), close(n1)), q.to_string()],
        [q.to_string(), format!("{}a {} b{}", open(n1), close(n2), close(n1))],
    ];
    for parts in &siblings {
        let p: Vec<&str> = parts.iter().map(String::as_str).collect();
        assert_eq!(both(&p, q), ("not_found".into(), "not_found".into()), "{parts:?}");
    }
    // an interruption notice at the start does not hide an unclosed tag after it from its siblings
    let notice = [
        format!("[Request interrupted by user for tool use] {}never closed", open(n1)),
        "[Request interrupted by user] <system-reminder>never closed".to_string(),
        format!("[Request interrupted by user] {} stray", close(n1)),
    ];
    for n in &notice {
        assert_eq!(both(&[n.as_str(), q], q), ("not_found".into(), "not_found".into()), "{n}");
    }
    // controls: valid sequential injected blocks, even with one nonce, leave each flank typed; a lone notice leaves its siblings typed
    let seq = format!("alpha beta {} gamma delta {} omega sigma", injected("x one"), injected("y two"));
    for quote in ["alpha beta", "gamma delta", "omega sigma"] {
        assert_eq!(both(&[seq.as_str()], quote), ("strong".into(), "strong".into()), "{quote}");
    }
    assert_eq!(both(&[seq.as_str()], "beta gamma"), ("not_found".into(), "not_found".into()));
    assert_eq!(both(&["[Request interrupted by user for tool use]", q], q), ("strong".into(), "strong".into()));
    let flanks = [format!("{}one{}", open(n1), close(n1)), q.to_string(), format!("{}two{}", open(n2), close(n2))];
    let p: Vec<&str> = flanks.iter().map(String::as_str).collect();
    assert_eq!(both(&p, q), ("strong".into(), "strong".into()));
}

/// The wrapper Claude Code writes around a longer paste.
fn pasted(id: &str, inner: &str) -> String {
    format!("<pasted_content id=\"{id}\">\n{inner}\n</pasted_content id=\"{id}\">")
}

#[test]
fn pasted_text_is_no_evidence_and_a_malformed_wrapper_makes_the_input_ambiguous_on_both_hosts() {
    let q = "keep the report order stable";
    let none = || ("not_found".to_string(), "not_found".to_string());
    let strong = || ("strong".to_string(), "strong".to_string());
    // the paste is removed; what was typed before and after it stays, and nothing joins across
    let t = format!("alpha beta\n\n{}\ngamma delta", pasted("90ee", q));
    assert_eq!(both(&[&t], q), none());
    assert_eq!(both(&[&t], "alpha beta"), strong());
    assert_eq!(both(&[&t], "gamma delta"), strong());
    assert_eq!(both(&[&t], "beta gamma"), none());
    assert_eq!(both(&[&t], "beta <pasted_content"), none(), "across the edge");
    assert_eq!(claude_check(&[queued("s1", json!(t.clone()))], q), "not_found", "a queued message");
    assert_eq!(claude_check(&[queued("s1", json!(t))], "alpha beta"), "strong");
    // the paste ends at its own id alone; what stands inside it does not matter
    for inner in [format!("</pasted_content id=\"0000\">\n{q}\n<pasted_content id=\"0000\">"), format!("<system-reminder> {q} <membaton-data nonce={NONCE}>")] {
        let t = format!("alpha beta {}", pasted("90ee", &inner));
        assert_eq!(both(&[&t], q), none(), "{t}");
        assert_eq!(both(&[&t], "alpha beta"), strong(), "{t}");
    }
    // a paste that holds its own close and reopen: the id opens twice, so nothing of the input is evidence
    let t = pasted("90ee", &format!("a</pasted_content id=\"90ee\">{q}<pasted_content id=\"90ee\">b"));
    assert_eq!(both(&[&t], q), none(), "{t}");
    // so do two pastes of one id, in one block or two; two ids are two pastes
    let two = |a, b| format!("{} {q} {}", pasted(a, "x"), pasted(b, "y"));
    assert_eq!(both(&[&two("a", "a")], q), none());
    assert_eq!(both(&[&two("a", "b")], q), strong());
    assert_eq!(both(&[&pasted("a", "x"), q, &pasted("a", "y")], q), none());
    // a closed injected block that names the tag is cut as a whole
    assert_eq!(both(&[&format!("{q} {}", injected("<pasted_content id=\"a\">"))], q), strong());
    // unclosed, closed by another id, a stray close, another spelling, a repeated opening
    for bad in [
        "<pasted_content id=\"a\">\nx".to_string(),
        "<pasted_content id=\"a\">\nx\n</pasted_content id=\"b\">".to_string(),
        "x\n</pasted_content id=\"a\">".to_string(),
        "<pasted_content>\nx\n</pasted_content>".to_string(),
        "<pasted_content id=\"\">\nx\n</pasted_content id=\"\">".to_string(),
        pasted("a", "<pasted_content id=\"a\">"),
        format!("{}\n</pasted_content id=\"a\">", pasted("a", "x")),
    ] {
        assert_eq!(both(&[&format!("{q}\n{bad}")], q), none(), "{bad}");
        assert_eq!(both(&[q, &bad], q), none(), "a sibling block: {bad}");
    }
    // a wrapper over sibling blocks, one cut inside its tag name, and one behind an interruption notice
    for parts in [
        ["<pasted_content id=\"a\">", q, "</pasted_content id=\"a\">"],
        ["<pasted_", "content id=\"a\">", q],
        ["[Request interrupted by user] <pasted_content id=\"a\">", q, ""],
    ] {
        assert_eq!(both(&parts, q), none(), "{parts:?}");
    }
}

#[test]
fn many_removed_spans_of_one_kind_are_read_in_one_pass() {
    // a few MB of wrappers with no injected block, and the reverse: searching the rest of the block for the absent kind at every span takes minutes
    let pastes: String = (0..70_000).map(|i| pasted(&format!("{i:x}"), "x")).collect();
    for spans in [pastes, injected("x").repeat(50_000)] {
        let (data, head) = record_of(Host::Claude, &[&format!("{spans} typed words")]);
        let started = std::time::Instant::now();
        let typed = scan(Host::Claude, "A", head, data.as_bytes(), 0);
        assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
        assert_eq!(typed.inputs[0].spans.len(), 1);
    }
}

// ---- 0017 P7a: the two new summary exclusions and the typed-evidence safeguards ----
// evidence.rs counts a type name only as known or unknown: it never reads the new records for anything. "repl-mode" joins its Claude
// type list (a window of nothing else is then no format_unknown; a quote is simply not found), and the Codex extension is an event_msg,
// which is already known. A line the summarizer refuses as ambiguous (a repeated key beside a new record's discriminator) provides no
// typed input here either, because scan and codex_head use the same one-pass parse; the p7ar tests below pin what such a line that may
// be a Codex session boundary still does to ownership and origin.

fn p7a_raw(dir: &Path, name: &str, lines: &[String]) -> String {
    let p = dir.join(name);
    std::fs::write(&p, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    p.to_string_lossy().into_owned()
}

fn p7a_web(query: &str) -> Value {
    json!({"timestamp": "2000-01-01T00:00:00.000Z", "type": "event_msg", "payload": {"type": "item_completed", "thread_id": "s1", "turn_id": "tu-0", "started_at_ms": 1, "completed_at_ms": 2,
        "item": {"type": "Extension", "kind": "web.search", "id": "ws-0", "query": query, "action": {"type": "search", "query": query, "queries": [query]}, "results": [query, {"k": query}]}}})
}

#[test]
fn p7a_a_repl_mode_record_holds_no_evidence_is_known_and_leaves_the_typed_input_around_it_alone() {
    let (q, typed) = ("keep the report order stable", "Please keep the report order stable, always.");
    let mode = json!({"type": "repl-mode", "sessionId": "s1", "replMode": true});
    // a window of mode records only: known bookkeeping, nothing typed
    assert_eq!(claude_check(&[mode.clone(), mode.clone()], q), "not_found");
    // the quote text in the fields of a mode record (even one shaped like input) is no input
    let decoy = json!({"type": "repl-mode", "sessionId": "s1", "replMode": true, "entrypoint": "cli", "message": {"role": "user", "content": typed}});
    assert_eq!(claude_check(&[decoy], q), "not_found");
    assert_eq!(claude_check(&[mode.clone(), claude("s1", json!(typed)), mode.clone()], q), "strong");
    // the typed input keeps its own offset, and the mode records count as known, never as unknown
    let recs = [mode.clone(), claude("s1", json!(typed)), mode.clone()];
    let bytes: Vec<u8> = recs.iter().flat_map(|r| format!("{r}\n").into_bytes()).collect();
    let typed_scan = scan(Host::Claude, "s1", Head::Missing, &bytes, 0);
    assert_eq!((typed_scan.known, typed_scan.unknown, typed_scan.inputs.len()), (3, 0, 1));
    assert_eq!(typed_scan.inputs[0].offset, format!("{mode}\n").len() as u64);
    // a line that merely names the record elsewhere is what it was
    assert_eq!(claude_check(&[json!({"type": "system", "content": "repl-mode"}), claude("s1", json!(typed))], q), "strong");
}

#[test]
fn p7a_a_web_search_extension_holds_no_evidence_whatever_its_fields_say() {
    let (q, typed) = ("keep the report order stable", "Please keep the report order stable, always.");
    let web = p7a_web(typed);
    assert_eq!(codex_check(std::slice::from_ref(&web), q), "not_found");
    assert_eq!(codex_check(&[web.clone(), codex(&["something unrelated"])], q), "not_found");
    assert_eq!(codex_check(&[web.clone(), codex(&[typed]), web.clone()], q), "weak");
    let bytes: Vec<u8> = [web.clone(), codex(&[typed]), web.clone()].iter().flat_map(|r| format!("{r}\n").into_bytes()).collect();
    let s = scan(Host::Codex, "s1", Head::Missing, &bytes, 0);
    assert_eq!((s.known, s.unknown, s.inputs.len()), (3, 0, 1));
    assert_eq!(s.inputs[0].offset, format!("{web}\n").len() as u64);
    // an ordinary wrapper that names the words and has a scalar item changes nothing
    let plain = json!({"type": "response_item", "payload": {"item": "web.search", "text": typed}});
    assert_eq!(codex_check(&[plain, codex(&[typed])], q), "weak");
}

#[test]
fn p7a_reversed_discriminator_pairs_provide_no_evidence_in_either_order_or_spelling_and_hide_no_neighbor() {
    let (q, typed, other) = ("keep the report order stable", "Please keep the report order stable, always.", "Another typed line about something else entirely.");
    let d = TempDir::new("ev");
    // an ambiguous line (a repeated key beside a new record's discriminator) is the summarizer's unknown and here "malformed or ambiguous":
    // it provides no evidence, counts as unknown, and never hides its neighbors, whatever the host would make of it
    let claude_bad = [
        format!(r#"{{"type":"repl\u002dmode","type":"user","sessionId":"s1","entrypoint":"cli","message":{{"role":"user","content":"{typed}"}}}}"#),
        format!(r#"{{"type":"user","sessionId":"s1","entrypoint":"cli","message":{{"role":"user","content":"{typed}"}},"type":"repl-mode"}}"#),
        format!(r#"{{"\u0074ype":"\u0072\u0065\u0070\u006c\u002d\u006d\u006f\u0064\u0065","type":"user","sessionId":"s1","entrypoint":"cli","message":{{"role":"user","content":"{typed}"}}}}"#),
        format!(r#"{{"type":"repl-mode","type":"mode","sessionId":"s1","replMode":true,"entrypoint":"cli","message":{{"role":"user","content":"{typed}"}}}}"#),
    ];
    let neighbor = claude("s1", json!(other)).to_string();
    for (n, bad) in claude_bad.iter().enumerate() {
        let p = p7a_raw(d.path(), &format!("c{n}.jsonl"), &[neighbor.clone(), bad.clone(), neighbor.clone()]);
        assert_eq!(check(Host::Claude, "s1", &p, q), "not_found", "claude {n}: the quote of an ambiguous record is not found");
        assert_eq!(check(Host::Claude, "s1", &p, "Another typed line about something"), "strong", "claude {n}: its neighbors keep theirs");
        let bytes = std::fs::read(&p).unwrap();
        let s = scan(Host::Claude, "s1", Head::Missing, &bytes, 0);
        assert_eq!((s.known, s.unknown, s.inputs.len()), (2, 1, 2), "claude {n}");
        assert_eq!(s.inputs[1].offset, (neighbor.len() + 1 + bad.len() + 1) as u64, "claude {n}: the second neighbor keeps its own offset");
        // alone it is no known record at all
        let p = p7a_raw(d.path(), &format!("a{n}.jsonl"), std::slice::from_ref(bad));
        assert_eq!(check(Host::Claude, "s1", &p, q), "format_unknown", "claude {n}");
    }
    let text = json!([{"type": "text", "text": typed}]);
    let codex_bad = [
        format!(r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"\u0045xtension","type":"UserMessage","content":{text}}}}}}}"#),
        format!(r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"UserMessage","type":"\u0045xtension","content":{text}}}}}}}"#),
        format!(r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"Extension","type":"UserMessage","content":{text}}}}}}}"#),
        format!(r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"\u0074ype":"Extension","t\u0079pe":"UserMessage","content":{text}}}}}}}"#),
    ];
    let other_line = codex(&[other]).to_string();
    for (n, bad) in codex_bad.iter().enumerate() {
        let p = p7a_raw(d.path(), &format!("x{n}.jsonl"), &[other_line.clone(), bad.clone(), other_line.clone()]);
        assert_eq!(check(Host::Codex, "s1", &p, q), "not_found", "codex {n}");
        assert_eq!(check(Host::Codex, "s1", &p, "Another typed line about something"), "weak", "codex {n}");
        let bytes = std::fs::read(&p).unwrap();
        let s = scan(Host::Codex, "s1", Head::Missing, &bytes, 0);
        assert_eq!((s.known, s.unknown, s.inputs.len()), (2, 1, 2), "codex {n}");
        assert_eq!(s.inputs[1].offset, (other_line.len() + 1 + bad.len() + 1) as u64, "codex {n}");
        let p = p7a_raw(d.path(), &format!("y{n}.jsonl"), std::slice::from_ref(bad));
        assert_eq!(check(Host::Codex, "s1", &p, q), "format_unknown", "codex {n}");
    }
    // an ambiguous first line is no head: it names no session and no originator
    let meta_line = |originator: &str| format!(r#"{{"type":"session_meta","payload":{{"id":"s1","originator":"{originator}"}}}}"#);
    let good = meta_line("codex-tui");
    assert!(matches!(evidence::codex_head(Some(good.as_bytes()), "s1"), Head::Meta { origin: Some(_) }));
    let bad_head = r#"{"type":"repl-mode","type":"session_meta","payload":{"id":"s1","originator":"codex-tui"}}"#;
    // stricter than the first version of this test (Missing): a line that may be a session_meta is no own head and no verifiable one
    // either (Foreign, as the p7ar tests pin), so the original coverage, no positive attribution, holds a fortiori
    let head = evidence::codex_head(Some(bad_head.as_bytes()), "s1");
    assert!(!matches!(head, Head::Meta { .. }) && head == Head::Foreign);
    // ordinary user shapes and unrelated JSON are read exactly as before
    let ok = [claude("s1", json!(typed)).to_string(), r#"{"type":"user","type":"user","sessionId":"s1","entrypoint":"cli","message":{"role":"user","content":"Please keep the report order stable, always."}}"#.into()];
    for (n, line) in ok.iter().enumerate() {
        let p = p7a_raw(d.path(), &format!("o{n}.jsonl"), std::slice::from_ref(line));
        assert_eq!(check(Host::Claude, "s1", &p, q), "strong", "ordinary {n}");
    }
}


// ---- 0017 P7a follow-up (R1, R2): an ambiguous Codex line that may be a session boundary ----
// An ambiguous line gives no typed input, but it may be the head or a copied section's marker or a second origin record: the file's
// ownership, the copied-section cut and the origin doubt must not vanish with it, whichever order or spelling its discriminators have
// and whatever the last value of a repeated key says. Nothing a boundary candidate says is trusted to recover own or interactive rights.

fn p7ar_amb(id: &str, originator: &str, kind: usize) -> String {
    let p = format!(r#"{{"id":"{id}","originator":"{originator}"}}"#);
    match kind {
        0 => format!(r#"{{"type":"repl-mode","type":"session_meta","payload":{p}}}"#),
        1 => format!(r#"{{"type":"session_meta","type":"repl-mode","payload":{p}}}"#),
        2 => format!(r#"{{"\u0074ype":"repl\u002dmode","type":"\u0073ession_meta","payload":{p}}}"#),
        _ => format!(r#"{{"type":"repl-mode","payload":{{"id":"x"}},"type":"session_meta","payload":{p}}}"#),
    }
}

const P7AR_KINDS: std::ops::Range<usize> = 0..4;

fn p7ar_check(dir: &Path, name: &str, recs: &[String], quote: &str) -> String {
    check(Host::Codex, "s1", &p7a_raw(dir, name, recs), quote)
}

fn s(v: Value) -> String {
    v.to_string()
}

#[test]
fn p7ar_an_ambiguous_codex_first_line_that_may_be_a_session_meta_never_makes_the_file_verifiable() {
    let d = TempDir::new("ev");
    let (said, own) = (s(codex(&[SAID])), s(codex_in(json!("s1"), &[SAID])));
    for id in ["other", "s1"] {
        for kind in P7AR_KINDS {
            let head = p7ar_amb(id, "codex-tui", kind);
            let tag = format!("id {id} kind {kind}");
            assert_eq!(evidence::codex_head(Some(head.as_bytes()), "s1"), Head::Foreign, "{tag}: not an own head, whatever its last value says");
            for (n, input) in [&said, &own].into_iter().enumerate() {
                assert_eq!(p7ar_check(d.path(), "h.jsonl", &[head.clone(), input.clone()], QUOTE), "unbound", "{tag}: input {n}");
            }
            // the first line is read on its own: far before the input it still names the file
            let p = d.path().join("big.jsonl");
            let big = padded(d.path(), Host::Codex, &[], &[codex(&[SAID])], 9);
            let mut b = format!("{head}\n").into_bytes();
            b.extend(std::fs::read(&big).unwrap());
            std::fs::write(&p, b).unwrap();
            assert_eq!(check(Host::Codex, "s1", &p.to_string_lossy(), QUOTE), "unbound", "{tag}: first line far before the input");
        }
    }
    // a first line that is ambiguous but cannot be a session_meta stays what a missing head always was: weak, never strong
    let not_meta = r#"{"type":"repl-mode","type":"turn_context","payload":{}}"#.to_string();
    assert_eq!(evidence::codex_head(Some(not_meta.as_bytes()), "s1"), Head::Missing);
    assert_eq!(p7ar_check(d.path(), "m.jsonl", &[not_meta, said], QUOTE), "weak");
}

#[test]
fn p7ar_an_ambiguous_codex_boundary_cuts_copied_history_and_keeps_the_origin_in_doubt() {
    let d = TempDir::new("ev");
    let copied_text = "Another session said: keep the report order stable, always.";
    let (head, said, copied) = (s(meta("s1", "codex-tui")), s(codex(&[SAID])), s(codex(&[copied_text])));
    let own_item = s(codex_in(json!("s1"), &[SAID]));
    for id in ["other", "s1"] {
        for kind in P7AR_KINDS {
            let amb = p7ar_amb(id, "codex-tui", kind);
            let tag = format!("id {id} kind {kind}");
            // the section after it is possibly copied: an id-less input there is no evidence, before it the input is the session's
            assert_eq!(p7ar_check(d.path(), "a.jsonl", &[head.clone(), amb.clone(), copied.clone()], QUOTE), "not_found", "{tag}: copied after");
            // the boundary doubts the origin, so even an input before it is no strong one
            assert_eq!(p7ar_check(d.path(), "b.jsonl", &[head.clone(), said.clone(), amb.clone()], QUOTE), "weak", "{tag}: before the boundary");
            // the session's own clean record ends the doubt about whose input it is, never the doubt about the origin; what came
            // between stays unattributed
            let back = [head.clone(), amb.clone(), copied.clone(), s(meta("s1", "codex-tui")), said.clone()];
            assert_eq!(p7ar_check(d.path(), "c.jsonl", &back, "Another session said"), "not_found", "{tag}: the copied section stays out");
            assert_eq!(p7ar_check(d.path(), "c.jsonl", &back, QUOTE), "weak", "{tag}: after the session's own record");
            // an explicit own conversation id counts after it (the existing rule), a foreign or malformed one never
            assert_eq!(p7ar_check(d.path(), "e.jsonl", &[head.clone(), amb.clone(), own_item.clone()], QUOTE), "weak", "{tag}: explicit own id");
            for bad in [json!("other"), json!(null), json!(7)] {
                assert_eq!(p7ar_check(d.path(), "f.jsonl", &[head.clone(), amb.clone(), s(codex_in(bad.clone(), &[SAID]))], QUOTE), "not_found", "{tag}: {bad}");
            }
            // the same far into the file: the input before the boundary is the session's, its origin in doubt
            let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], &[codex(&[copied_text])], 9);
            let mut b = std::fs::read(&p).unwrap();
            b.extend(format!("{amb}\n{said}\n").into_bytes());
            std::fs::write(&p, b).unwrap();
            assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "weak", "{tag}: before a boundary far into the file");
            assert_eq!(check(Host::Codex, "s1", &p, "Please keep the report"), "not_found", "{tag}: after it nothing is attributed");
        }
    }
}

#[test]
fn p7ar_an_ambiguous_codex_record_of_the_own_session_never_keeps_a_strong_quote_in_either_order() {
    let d = TempDir::new("ev");
    let (head, said) = (s(meta("s1", "codex-tui")), s(codex(&[SAID])));
    // the same originator too: a record that cannot be read leaves no origin to vote for
    for originator in ["codex-tui", "Codex Desktop", "codex_exec", ""] {
        for kind in P7AR_KINDS {
            let amb = p7ar_amb("s1", originator, kind);
            let tag = format!("originator {originator:?} kind {kind}");
            assert_eq!(p7ar_check(d.path(), "p.jsonl", &[head.clone(), said.clone(), amb.clone()], QUOTE), "weak", "{tag}: after the input");
            assert_eq!(p7ar_check(d.path(), "q.jsonl", &[head.clone(), amb.clone(), s(codex_in(json!("s1"), &[SAID]))], QUOTE), "weak", "{tag}: before an explicit input");
        }
    }
    // the clean records of the same shape keep their rules
    assert_eq!(p7ar_check(d.path(), "r.jsonl", &[head.clone(), said.clone(), head.clone()], QUOTE), "strong");
    assert_eq!(p7ar_check(d.path(), "r.jsonl", &[head.clone(), said.clone(), s(meta("s1", "codex_exec"))], QUOTE), "weak");
}

#[test]
fn p7ar_a_simple_exclusion_or_an_ambiguous_record_that_is_no_boundary_consumes_no_valid_evidence() {
    let d = TempDir::new("ev");
    let head = s(meta("s1", "codex-tui"));
    let text = json!([{"type": "text", "text": "never type this ambiguous marker"}]);
    let amb_input = format!(r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"Extension","type":"UserMessage","content":{text}}}}}}}"#);
    for (n, recs) in [
        vec![head.clone(), s(p7a_web("lookup")), s(codex(&[SAID]))],
        vec![head.clone(), amb_input.clone(), s(codex(&[SAID]))],
        vec![head.clone(), s(codex(&[SAID])), amb_input.clone()],
        vec![head.clone(), s(codex_in(json!("s1"), &[SAID])), amb_input.clone(), s(p7a_web("lookup"))],
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(p7ar_check(d.path(), "n.jsonl", recs, QUOTE), "strong", "case {n}");
        assert_eq!(p7ar_check(d.path(), "n.jsonl", recs, "never type this ambiguous marker"), "not_found", "case {n}");
    }
    // the ambiguous boundary counts as one unknown line and moves no neighbor's offset
    let amb = p7ar_amb("other", "codex-tui", 0);
    let lines = [head.clone(), s(codex(&[SAID])), amb.clone(), s(codex(&[SAID]))];
    let bytes: Vec<u8> = lines.iter().flat_map(|l| format!("{l}\n").into_bytes()).collect();
    let t = scan(Host::Codex, "s1", Head::Meta { origin: Some("codex-tui") }, &bytes, 0);
    assert_eq!((t.known, t.unknown, t.inputs.len()), (3, 1, 1));
    assert_eq!(t.inputs[0].offset, (lines[0].len() + 1) as u64);
}

// ---- 0017 P8d4: the verification's time limit inside the work of one record with many blocks ----

/// A timer under the test's control: true for its first `limit` looks and false from then on; every look is counted.
struct Timer {
    looks: std::cell::Cell<usize>,
    limit: usize,
}

impl Timer {
    fn new(limit: usize) -> Timer {
        Timer { looks: std::cell::Cell::new(0), limit }
    }
    fn alive(&self) -> bool {
        let n = self.looks.get();
        self.looks.set(n + 1);
        n < self.limit
    }
}

/// One user record of `host` with the text blocks `texts` (a text block each), and the head its scan needs.
fn record_of(host: Host, texts: &[&str]) -> (String, Head) {
    let blocks: Vec<Value> = texts.iter().map(|t| json!({"type": "text", "text": t})).collect();
    match host {
        Host::Claude => (claude("A", Value::Array(blocks)).to_string() + "\n", Head::Missing),
        Host::Codex => (
            json!({"type": "event_msg", "payload": {"type": "item_completed", "thread_id": "A", "item": {"type": "UserMessage", "content": blocks}}}).to_string() + "\n",
            Head::Meta { origin: Some("codex-tui") },
        ),
    }
}

/// One user record with `blocks` blank text blocks, then `extra` (a block of its own, when given), then the typed sentence.
fn many_blocks(host: Host, blocks: usize, extra: Option<&str>) -> (String, Head) {
    let mut texts = vec![" "; blocks];
    texts.extend(extra);
    texts.push("MEASUREUSER review the renderer.");
    record_of(host, &texts)
}

/// The looks of a timer that never ends at the whole scan of `data`, and at reading the record alone.
fn looks_of_scan(host: Host, head: Head, data: &str) -> (usize, usize, evidence::Typed) {
    let all = Timer::new(usize::MAX);
    let typed = evidence::scan_within(host, "A", head, data.as_bytes(), 0, &|| all.alive()).expect("time never ends");
    let read = Timer::new(usize::MAX);
    membaton::summarizer::transcript::parse_line_within(data, &|| read.alive()).unwrap();
    (all.looks.get(), read.looks.get(), typed)
}

#[test]
fn the_time_limit_is_looked_at_throughout_the_evidence_of_a_record_with_many_blocks_on_both_hosts() {
    let n = 12_000;
    // a record whose pattern is absent from the joined text, and one whose joined text holds a pattern (a complete host record among the blocks)
    for (what, extra) in [("no tag", None), ("a tag", Some("<system-reminder>a</system-reminder>"))] {
        for host in [Host::Claude, Host::Codex] {
            let (data, head) = many_blocks(host, n, extra);
            let (total, read, typed) = looks_of_scan(host, head, &data);
            // a record that finishes in time is the record the plain scan gives
            let plain = scan(host, "A", head, data.as_bytes(), 0);
            let shape = |t: &evidence::Typed| t.inputs.iter().map(|i| (i.offset, i.len, i.interactive, i.blocks.clone(), i.spans.iter().map(|s| (s.block, s.start, s.end, s.text.clone())).collect::<Vec<_>>())).collect::<Vec<_>>();
            assert_eq!(shape(&typed), shape(&plain), "{host:?} {what}");
            assert_eq!((typed.inputs.len(), typed.inputs[0].blocks.len(), typed.inputs[0].spans.len()), (1, n + 1 + usize::from(extra.is_some()), 1), "{host:?} {what}");
            // the blocks are read and checked one by one (twice: the host's blocks, then the input's); what follows looks at the time as often as
            // it has blocks to go through: the join, the spans and, for each pattern the joined text holds, the count in the blocks
            let tail = total - read - 2 * n;
            if extra.is_none() {
                // one look for each pattern besides, an opening and a closing one of every tag and of the paste
                let patterns = 2 * (evidence::HOST_TAGS.len() + 1);
                assert!((n / 64..=n / 32 + patterns + 36).contains(&tail), "{host:?} {what}: {tail} looks in the tail work of {n} blocks");
            } else {
                assert!(tail >= n / 32 + 2 * (n / 64), "{host:?} {what}: {tail} looks in the tail work of {n} blocks");
            }
            // the time ending at any look gives no input at all, and the work stops there
            for limit in (0..total).step_by(total / 24 + 1).chain([total - 1]) {
                let t = Timer::new(limit);
                assert!(evidence::scan_within(host, "A", head, data.as_bytes(), 0, &|| t.alive()).is_none(), "{host:?} {what}: ended at look {limit}");
                // a few closing looks at the ended time (the record's, the scan's) are no more work: nothing walks the blocks again
                assert!(t.looks.get() <= limit + 3, "{host:?} {what}: {} looks after the time ended at look {limit}", t.looks.get() - limit);
            }
            let t = Timer::new(total);
            assert!(evidence::scan_within(host, "A", head, data.as_bytes(), 0, &|| t.alive()).is_some(), "{host:?} {what}: the last look is in time");
        }
    }
}

#[test]
fn the_classification_of_a_record_with_many_blocks_looks_at_the_time_and_gives_nothing_when_it_ends() {
    use membaton::summarizer::transcript::{self, Class};
    let n = 12_000;
    for host in [Host::Claude, Host::Codex] {
        let (data, _) = many_blocks(host, n, None);
        let line = transcript::parse_line_within(&data, &|| true).unwrap();
        let clean = |x: &str| x.to_owned();
        let all = Timer::new(usize::MAX);
        match transcript::classify_parsed(host, "A", &line, &clean, &|| all.alive()) {
            Class::Items(items) => assert!(items.len() == 1 && items[0].text.ends_with("MEASUREUSER review the renderer."), "{host:?}"),
            _ => panic!("{host:?}: in time, the record is its items"),
        }
        // message validation and joining (which also counts the entries) each look at the time as often as the message has elements
        let total = all.looks.get();
        assert!(total >= n / 32, "{host:?}: {total} looks for {n} blocks");
        for limit in (0..total).step_by(total / 24 + 1).chain([total - 1]) {
            let t = Timer::new(limit);
            assert!(matches!(transcript::classify_parsed(host, "A", &line, &clean, &|| t.alive()), Class::Unknown("time")), "{host:?}: ended at look {limit}");
        }
    }
}

/// The check for a tag or an interruption notice that appears only where blocks meet, as it was before U138 skipped its needless counts: each
/// pattern counted in the joined text and in every block.
fn counted_everywhere(blocks: &[&str]) -> bool {
    const TAGS: [&str; 31] = membaton::evidence::HOST_TAGS;
    const INTERRUPTED: &str = "[Request interrupted by user";
    let joined = blocks.concat();
    let in_blocks = |pat: &str| blocks.iter().map(|b| b.matches(pat).count()).sum::<usize>();
    let cut = TAGS.iter().any(|g| ["<", "</"].iter().any(|p| joined.matches(&format!("{p}{g}")).count() > in_blocks(&format!("{p}{g}"))));
    cut || (joined.trim_start().starts_with(INTERRUPTED) && !blocks.iter().any(|b| b.trim_start().starts_with(INTERRUPTED)))
}

#[test]
fn skipping_the_counts_of_zero_or_one_block_and_of_absent_patterns_changes_no_decision_on_either_host() {
    // (text, whether the block holds typed text of its own): whole tags and injected blocks, tags cut at every kind of place, opening and
    // closing prefixes, repeated patterns, an interruption notice whole and cut, blank and Korean text
    let fragments: [(&str, bool); 15] = [
        ("", false),
        (" ", false),
        ("typed words", true),
        ("한글 입력", true),
        ("<system-", true),
        ("reminder>", true),
        ("</", true),
        ("system-reminder>", true),
        ("<system-reminder>a</system-reminder>", false),
        ("<command-", true),
        ("name>", true),
        ("[Request interrupted by user]", false),
        ("[Request inter", true),
        ("rupted by user]", true),
        ("<membaton-data nonce=0123456789abcdef>x</membaton-data nonce=0123456789abcdef>", false),
    ];
    let k = fragments.len();
    let mut cases = vec![vec![]];
    for len in 1..=3 {
        let mut next = Vec::new();
        for prefix in cases.iter().filter(|c: &&Vec<usize>| c.len() == len - 1) {
            for f in 0..k {
                next.push([prefix.clone(), vec![f]].concat());
            }
        }
        cases.extend(next);
    }
    let mut cut = 0;
    for host in [Host::Claude, Host::Codex] {
        for case in &cases {
            let texts: Vec<&str> = case.iter().map(|&f| fragments[f].0).collect();
            let (data, head) = record_of(host, &texts);
            let typed = scan(host, "A", head, data.as_bytes(), 0);
            assert_eq!(typed.inputs.len(), 1, "{host:?} {texts:?}");
            let input = &typed.inputs[0];
            assert_eq!(input.blocks, texts, "{host:?}");
            // the typed text of the record is evidence unless a tag or the notice crosses a boundary (none of these blocks is a doubtful one)
            let across = counted_everywhere(&texts);
            let own: Vec<&str> = case.iter().filter(|&&f| fragments[f].1).map(|&f| fragments[f].0).collect();
            let spans: Vec<&str> = input.spans.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(spans, if across { vec![] } else { own }, "{host:?} {texts:?}");
            cut += usize::from(across);
        }
    }
    assert!(cut > 0 && cut < 2 * cases.len(), "both outcomes occur: {cut} of {}", 2 * cases.len());
}


// ---- 0019 P1 (U218): a lineage record in the window ----

fn verify_judged(b: Bound, q: &str, judge: &dyn Fn(&[String]) -> State) -> Proof {
    evidence::verify_judged(b, q, MAX, 0, None, judge)
}

fn derived(sid: &str, ids: &[&str]) -> Value {
    json!({"type": "derived-from", "sessionId": sid, "v": 1,
        "sessions": ids.iter().map(|i| json!({"type": "claude_code_session", "id": i, "via": "clear"})).collect::<Vec<_>>()})
}

/// The verdict of a Claude window with the given raw lines, and every list of ids the judgment was asked about.
fn judged(lines: &[String], state: State) -> (String, Vec<Vec<String>>) {
    let d = TempDir::new("ev");
    let p = d.path().join("t.jsonl");
    std::fs::write(&p, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    let calls = RefCell::new(Vec::new());
    let v = verify_judged(bound(Host::Claude, "s1", &p.to_string_lossy()), "keep the report order stable", &|ids| {
        calls.borrow_mut().push(ids.to_vec());
        state
    });
    (verdict(&v), calls.into_inner())
}

#[test]
fn a_lineage_record_of_the_session_is_judged_and_an_excluded_or_unreadable_one_gives_no_evidence() {
    let typed = claude("s1", json!("Please keep the report order stable, always.")).to_string();
    let rec = |ids: &[&str]| derived("s1", ids).to_string();
    let ids = vec![vec!["PAYLOAD-x1".to_string(), "PAYLOAD-x2".to_string()]];
    assert_eq!(judged(&[rec(&["PAYLOAD-x1", "PAYLOAD-x2"]), typed.clone()], State::Normal), ("strong".into(), ids.clone()));
    assert_eq!(judged(&[rec(&["PAYLOAD-x1", "PAYLOAD-x2"]), typed.clone()], State::Off), ("unbound".into(), ids.clone()));
    assert_eq!(judged(&[rec(&["PAYLOAD-x1", "PAYLOAD-x2"]), typed.clone()], State::Unsure), ("unreadable".into(), ids));
    // the record may come after the text, and every one in the window is judged in a single question, in file order
    let two = vec![vec!["PAYLOAD-a".to_string(), "PAYLOAD-b".to_string(), "PAYLOAD-c".to_string()]];
    assert_eq!(judged(&[rec(&["PAYLOAD-a"]), typed.clone(), rec(&["PAYLOAD-b", "PAYLOAD-c"])], State::Off), ("unbound".into(), two));
}

#[test]
fn a_window_without_a_lineage_record_asks_no_one() {
    let typed = claude("s1", json!("Please keep the report order stable, always.")).to_string();
    for state in [State::Normal, State::Off, State::Unsure] {
        assert_eq!(judged(std::slice::from_ref(&typed), state), ("strong".into(), vec![]));
    }
    // a Codex rollout has no such record: its text is read as it was
    let d = TempDir::new("ev");
    let p = lines(d.path(), "codex.jsonl", &[meta("s1", "codex-tui"), derived("s1", &["PAYLOAD-x1"]), codex(&["Please keep the report order stable, always."])]);
    let seen = RefCell::new(0);
    let v = verify_judged(bound(Host::Codex, "s1", &p), "keep the report order stable", &|_| {
        *seen.borrow_mut() += 1;
        State::Off
    });
    assert_eq!((verdict(&v), seen.into_inner()), ("strong".into(), 0));
}

#[test]
fn the_plain_check_without_a_judgment_gives_no_evidence_when_the_window_holds_a_lineage_record() {
    let d = TempDir::new("ev");
    let typed = claude("s1", json!("Please keep the report order stable, always."));
    let with = lines(d.path(), "with.jsonl", &[derived("s1", &["PAYLOAD-x1"]), typed.clone()]);
    assert_eq!(check(Host::Claude, "s1", &with, "keep the report order stable"), "unreadable", "never evidence on an unjudged lineage");
    let without = lines(d.path(), "without.jsonl", &[typed]);
    assert_eq!(check(Host::Claude, "s1", &without, "keep the report order stable"), "strong");
}


// ---- 0019 P2: words carried only by the new web search actions are no evidence ----

#[test]
fn words_carried_only_by_the_new_web_search_actions_are_no_quote_and_hide_no_typed_text() {
    let search = |action: Value, query: &str| {
        json!({"timestamp": "2000-01-01T00:00:00.000Z", "type": "event_msg", "payload": {"type": "item_completed", "thread_id": "th", "turn_id": "tu", "started_at_ms": 1, "completed_at_ms": 2,
            "item": {"type": "Extension", "kind": "web.search", "id": "ws", "query": query, "action": action, "results": [{"PAYLOAD": "the secret result words"}]}}})
    };
    let recs = [
        meta("s1", "codex-tui"),
        search(json!({"type": "other"}), ""),
        codex(&["Please keep the report order stable, always."]),
        search(json!({"type": "findInPage", "url": null, "pattern": "unique pattern words here"}), "unique query words here"),
    ];
    assert_eq!(codex_check(&recs, "keep the report order stable"), "strong");
    for words in ["unique pattern words here", "unique query words here", "the secret result words"] {
        assert_eq!(codex_check(&recs, words), "not_found", "{words}");
    }
}


// ---- 0021 P1: the Claude request blob (parser 8) ----
// evidence.rs counts the type name only: a blob of any content is known bookkeeping and holds no evidence; a line with a repeated key beside
// the blob's discriminator is ambiguous, so it provides no typed input and hides no neighbor.

#[test]
fn rb_a_request_blob_is_known_and_holds_no_evidence_and_an_ambiguous_one_gives_none_and_hides_no_neighbor() {
    let (q, typed, other) = ("keep the report order stable", "Please keep the report order stable, always.", "Another typed line about something else entirely.");
    let blob = |content: Value| json!({"type": "api-request-blob", "sessionId": "s1", "hash": "MARK-HASH", "message": {"role": "user", "content": content}});
    // string content and array content: known, no input, whatever the message says
    for content in [json!(typed), json!([{"type": "text", "text": typed}])] {
        assert_eq!(claude_check(&[blob(content.clone()), blob(content.clone())], q), "not_found");
        let recs = [blob(content.clone()), claude("s1", json!(other)), blob(content)];
        let bytes: Vec<u8> = recs.iter().flat_map(|r| format!("{r}\n").into_bytes()).collect();
        let s = scan(Host::Claude, "s1", Head::Missing, &bytes, 0);
        assert_eq!((s.known, s.unknown, s.inputs.len()), (3, 0, 1));
        assert_eq!(s.inputs[0].offset, format!("{}\n", recs[0]).len() as u64);
        assert_eq!(claude_check(&recs, "Another typed line about something"), "strong");
    }
    let d = TempDir::new("ev");
    let bad = [
        format!(r#"{{"type":"api-request-blob","type":"user","sessionId":"s1","entrypoint":"cli","hash":"MARK-HASH","message":{{"role":"user","content":"{typed}"}}}}"#),
        format!(r#"{{"type":"user","sessionId":"s1","entrypoint":"cli","hash":"MARK-HASH","message":{{"role":"user","content":"{typed}"}},"type":"api-request-blob"}}"#),
        format!(r#"{{"\u0074ype":"api\u002drequest-blob","type":"user","sessionId":"s1","entrypoint":"cli","hash":"MARK-HASH","message":{{"role":"user","content":"{typed}"}}}}"#),
        format!(r#"{{"type":"api-request-blob","sessionId":"s1","hash":"MARK-HASH","hash":"MARK-HASH","message":{{"role":"user","content":"{typed}"}}}}"#),
    ];
    let neighbor = claude("s1", json!(other)).to_string();
    for (n, bad) in bad.iter().enumerate() {
        let p = p7a_raw(d.path(), &format!("b{n}.jsonl"), &[neighbor.clone(), bad.clone(), neighbor.clone()]);
        assert_eq!(check(Host::Claude, "s1", &p, q), "not_found", "{n}: the quote of an ambiguous record is not found");
        assert_eq!(check(Host::Claude, "s1", &p, "Another typed line about something"), "strong", "{n}: its neighbors keep theirs");
        let bytes = std::fs::read(&p).unwrap();
        let s = scan(Host::Claude, "s1", Head::Missing, &bytes, 0);
        assert_eq!((s.known, s.unknown, s.inputs.len()), (2, 1, 2), "{n}");
        assert_eq!(s.inputs[1].offset, (neighbor.len() + 1 + bad.len() + 1) as u64, "{n}: the second neighbor keeps its own offset");
        let p = p7a_raw(d.path(), &format!("a{n}.jsonl"), std::slice::from_ref(bad));
        assert_eq!(check(Host::Claude, "s1", &p, q), "format_unknown", "{n}: alone it is no known record");
    }
}

// ---- 0036 P1: lineage by id in the quote reader, and the two new record kinds ----

/// Lineage records that are not a whole record of session s1, each holding `id`.
fn w36_lineage(id: &str) -> Vec<String> {
    let el = format!(r#"{{"type":"claude_code_session","id":"{id}","via":"clear"}}"#);
    let line = |rest: &str| format!(r#"{{"type":"derived-from","sessionId":"s1","v":1{rest}}}"#);
    let other = r#"{"type":"claude_code_session","id":"PAYLOAD-other","via":"clear"}"#;
    vec![
        line(&format!(r#","sessions":[{el}],"newmember":1"#)),
        line(&format!(r#","sessions":[{el}]"#)).replace(r#""v":1"#, r#""v":2"#),
        line(&format!(r#","sessions":[{el}]"#)).replace(r#""via":"clear""#, r#""via":7"#),
        line(&format!(r#","sources":{{"deep":[{{"x":"{id}"}}]}}"#)),
        line(&format!(r#","sessions":[{el}],"sessions":[{other}]"#)),
        line(&format!(r#","sessions":[{el}],"type":"user""#)),
        format!(r#"{{"type":"later",{}"#, &line(&format!(r#","sessions":[{el}]"#))[1..]),
        format!(r#"{{"type":"derived-from","sessionId":"PAYLOAD-other","v":1,"sessions":[{el}]}}"#),
        format!(r#"{{"type":"derived-from","sessionId":"{id}","v":1,"sessions":[{other}]}}"#),
    ]
}

#[test]
fn a_lineage_record_of_any_shape_gives_every_id_it_holds_to_the_judgment_before_any_evidence() {
    let typed = claude("s1", json!("Please keep the report order stable, always.")).to_string();
    for rec in w36_lineage("PAYLOAD-excluded") {
        for (state, want) in [(State::Normal, "strong"), (State::Off, "unbound"), (State::Unsure, "unreadable")] {
            let (v, asked) = judged(&[rec.clone(), typed.clone()], state);
            assert_eq!(v, want, "{rec}");
            assert_eq!(asked.len(), 1, "{rec}");
            let n = asked[0].iter().filter(|i| *i == "PAYLOAD-excluded").count();
            assert!(n == 1 && !asked[0].iter().any(|i| i == "s1"), "each id once, never the session's own: {:?}", asked[0]);
        }
    }
    // the session's own id alone changes nothing, and neither does an id in a record of another kind
    let own = derived("s1", &["s1"]).to_string().replace("\"v\":1", "\"v\":2");
    let (v, asked) = judged(&[own, typed.clone()], State::Normal);
    assert_eq!(v, "strong");
    assert!(!asked.iter().flatten().any(|i| i == "s1"), "{asked:?}");
    let other = json!({"type": "brand-new-kind", "sessionId": "PAYLOAD-excluded", "sessions": [{"id": "PAYLOAD-excluded"}]}).to_string();
    assert_eq!(judged(&[other, typed], State::Off), ("strong".into(), vec![]));
}

#[test]
fn the_two_new_claude_kinds_are_known_records_that_hold_no_text() {
    let text = [
        json!({"type": "session-owner", "sessionId": "s1", "accountUuid": "PAYLOAD-a", "organizationUuid": "PAYLOAD-o"}),
        json!({"type": "data-flow-incomplete", "sessionId": "s1", "v": 1, "codes": []}),
    ]
    .iter()
    .map(|r| format!("{r}\n"))
    .collect::<String>();
    let t = scan(Host::Claude, "s1", Head::Missing, text.as_bytes(), 0);
    assert_eq!((t.known, t.unknown, t.inputs.len()), (2, 0, 0));
}

// ---- 0036 (U247) words: the four places a quote may stand ----

const TIES: &str = "How should the report break ties?";
const LABEL: &str = "Break ties by the name column";
const OWN: &str = "Always break ties by the creation date";

fn ties() -> Vec<Value> {
    vec![question(TIES, &[LABEL, "Keep the input order"], false)]
}

/// The call and its answer `text`.
fn exchange(text: &str) -> [Value; 2] {
    [asked("s1", "toolu_1", &ties()), answered("s1", "toolu_1", &ties(), json!({TIES: text}))]
}

#[test]
fn w36_a_message_typed_while_the_agent_works_is_typed_text() {
    let q = "keep the report order stable";
    let text = "Please keep the report order stable, always.";
    assert_eq!(claude_check(&[queued("s1", json!(text))], q), "strong");
    let blocks = json!([{"type": "text", "text": text}, {"type": "image", "source": {}}]);
    let mut r = queued("s1", blocks);
    r["attachment"]["typed"] = json!("x");
    r["attachment"]["imagePasteIds"] = json!([1]);
    assert_eq!(claude_check(&[r], q), "strong");
    let mut r = queued("s1", json!(text));
    r["entrypoint"] = json!("sdk-cli");
    assert_eq!(claude_check(&[r], q), "weak");
    // nothing but a person's own queued prompt
    type Change = fn(&mut Value);
    let cases: [(&str, Change); 13] = [
        ("notification", |r| {
            r["attachment"]["commandMode"] = json!("task-notification");
            r["attachment"]["origin"] = json!({"kind": "task-notification", "producer": "x"});
        }),
        ("notification as a prompt", |r| r["attachment"]["origin"] = json!({"kind": "task-notification"})),
        ("peer", |r| r["attachment"]["origin"] = json!({"kind": "peer", "from": "x"})),
        ("no origin", |r| drop(r["attachment"].as_object_mut().unwrap().remove("origin"))),
        ("no humanTurn", |r| drop(r["attachment"].as_object_mut().unwrap().remove("humanTurn"))),
        ("humanTurn false", |r| r["attachment"]["humanTurn"] = json!(false)),
        ("humanTurn text", |r| r["attachment"]["humanTurn"] = json!("true")),
        ("isMeta", |r| r["attachment"]["isMeta"] = json!(true)),
        ("isMeta text", |r| r["attachment"]["isMeta"] = json!("false")),
        ("side chain", |r| r["isSidechain"] = json!(true)),
        ("another session", |r| r["sessionId"] = json!("other")),
        ("another attachment", |r| r["attachment"]["type"] = json!("hook_additional_context")),
        ("host tag", |r| r["attachment"]["prompt"] = json!("<task-notification>Please keep the report order stable, always.</task-notification>")),
    ];
    for (what, change) in cases {
        let mut r = queued("s1", json!(text));
        change(&mut r);
        assert_eq!(claude_check(&[r], q), "not_found", "{what}");
    }
    // the redaction rules hold for it
    let secret = queued("s1", json!(format!("the key is {KEY} for the report")));
    assert_eq!(claude_check(&[secret], &format!("the key is {KEY}")), "redacted");
}

#[test]
fn w36_the_users_own_words_and_a_chosen_option_in_an_answer_are_quotes() {
    assert_eq!(claude_check(&exchange(OWN), OWN), "strong");
    assert_eq!(claude_check(&exchange(LABEL), LABEL), "weak", "a chosen option is never strong");
    // calls made from inside another tool verify like plain ones
    for (text, expected) in [(OWN, "strong"), (LABEL, "weak")] {
        let recs: Vec<Value> = exchange(text).into_iter().map(virtually).collect();
        assert_eq!(claude_check(&recs, text), expected);
    }
    let mut recs = exchange(OWN);
    recs[1]["entrypoint"] = json!("sdk-cli");
    assert_eq!(claude_check(&recs, OWN), "weak");
    // a multiSelect answer joins labels and own text: a chosen answer
    let many = vec![question(TIES, &[LABEL], true)];
    let recs = [asked("s1", "toolu_1", &many), answered("s1", "toolu_1", &many, json!({TIES: OWN}))];
    assert_eq!(claude_check(&recs, OWN), "weak");
    // the labels and multiSelect are the call's, never the result's
    let claims_own = vec![question(TIES, &["something else"], false)];
    let recs = [asked("s1", "toolu_1", &ties()), answered("s1", "toolu_1", &claims_own, json!({TIES: LABEL}))];
    assert_eq!(claude_check(&recs, LABEL), "weak");
    let claims_label = vec![question(TIES, &[OWN], true)];
    let recs = [asked("s1", "toolu_1", &ties()), answered("s1", "toolu_1", &claims_label, json!({TIES: OWN}))];
    assert_eq!(claude_check(&recs, OWN), "strong");
    // where the call leaves it open whether the text was an offered option, it is a chosen answer
    type Change = fn(&mut Vec<Value>);
    let unclear: [(&str, Change); 3] = [
        ("the question twice", |q| q.push(question(TIES, &["something else"], false))),
        ("multiSelect no boolean", |q| q[0]["multiSelect"] = json!(null)),
        ("an option without a label", |q| q[0]["options"] = json!([{"description": "d"}])),
    ];
    for (what, change) in unclear {
        let mut q = ties();
        change(&mut q);
        let recs = [asked("s1", "toolu_1", &q), answered("s1", "toolu_1", &q, json!({TIES: OWN}))];
        assert_eq!(claude_check(&recs, OWN), "weak", "{what}");
    }
    // two answers of one record are two inputs, each with its own length
    let two = vec![question(TIES, &[LABEL], false), question("Which date counts?", &["Newest"], false)];
    let long = "Sort by the creation date and then by the name, in every report";
    let short = "count the first date";
    let recs = [asked("s1", "toolu_1", &two), answered("s1", "toolu_1", &two, json!({TIES: long, "Which date counts?": short}))];
    assert_eq!(claude_check(&recs, long), "strong");
    assert_eq!(claude_check(&recs, short), "strong");
    assert_eq!(claude_check(&recs, "in every report count the first"), "not_found", "nothing joins two answers");
    let d = TempDir::new("ev");
    let p = lines(d.path(), "t.jsonl", &recs);
    let limited = |q: &str| verdict(&evidence::verify(bound(Host::Claude, "s1", &p), q, 30, None));
    assert_eq!((limited(long), limited(short)), ("weak".to_string(), "strong".to_string()));
}

#[test]
fn w36_nothing_else_around_an_answer_is_evidence() {
    let base = exchange(OWN);
    assert_eq!(claude_check(&base, OWN), "strong", "the control");
    let none = |what: &str, recs: &[Value]| assert_eq!(claude_check(recs, OWN), "not_found", "{what}");
    type Change = fn(&mut Value, &mut Value);
    let cases: [(&str, Change); 16] = [
        ("another tool", |c, _| c["message"]["content"][0]["name"] = json!("OtherTool")),
        ("an MCP tool", |c, _| c["message"]["content"][0]["name"] = json!("mcp__x__AskUserQuestion")),
        ("another call id", |_, a| a["message"]["content"][0]["tool_use_id"] = json!("toolu_9")),
        ("a call of another session", |c, _| c["sessionId"] = json!("other")),
        ("a call in a side chain", |c, _| c["isSidechain"] = json!(true)),
        ("answers in the call input", |c, _| c["message"]["content"][0]["input"]["answers"] = json!({})),
        ("another source", |_, a| a["permissionDecision"]["source"] = json!("hook")),
        ("another decision", |_, a| a["permissionDecision"]["decision"] = json!("reject")),
        ("no decision", |_, a| drop(a.as_object_mut().unwrap().remove("permissionDecision"))),
        ("an error", |_, a| a["message"]["content"][0]["is_error"] = json!(true)),
        ("two results", |_, a| {
            let other = json!({"type": "tool_result", "tool_use_id": "toolu_2", "content": "x"});
            a["message"]["content"].as_array_mut().unwrap().push(other);
        }),
        ("another session's answer", |_, a| a["sessionId"] = json!("other")),
        ("a meta record", |_, a| a["isMeta"] = json!(true)),
        ("a key that is no question", |_, a| a["toolUseResult"]["answers"] = json!({"Another question?": OWN})),
        ("no string", |_, a| a["toolUseResult"]["answers"] = json!({TIES: [OWN]})),
        ("a host tag", |_, a| a["toolUseResult"]["answers"] = json!({TIES: format!("<system-reminder>{OWN}</system-reminder>")})),
    ];
    for (what, change) in cases {
        let [mut call, mut answer] = base.clone();
        change(&mut call, &mut answer);
        none(what, &[call, answer]);
    }
    // an id that a second call shares says nothing of which call a result answers
    let [call, answer] = base.clone();
    let mut other = call.clone();
    other["message"]["content"][0]["name"] = json!("mcp__x__tool");
    none("then another tool's call of the same id", &[call.clone(), other, answer.clone()]);
    none("then a second question call of the same id", &[call.clone(), call, answer]);
    none("no call", &base[1..]);
    none("the answer before its call", &[base[1].clone(), base[0].clone()]);
    // the question, its header, an option's description, a note and the result text are never the user's words
    let [call, mut answer] = base.clone();
    answer["toolUseResult"]["annotations"] = json!({TIES: {"notes": "a note marker of the result"}});
    answer["toolUseResult"]["answers"] = json!({TIES: "something unrelated entirely"});
    for quote in [TIES, "Header marker words", "would mean", "a note marker of the result", "the result text of the tool"] {
        assert_eq!(claude_check(&[call.clone(), answer.clone()], quote), "not_found", "{quote}");
    }
}

// ---- 0036 reach: the whole transcript, the last 256 MiB of a larger one ----

/// More than 9 MiB of lines of a known type.
fn bulk() -> String {
    format!("{}\n", json!({"type": "progress", "x": "p".repeat(100_000)})).repeat(95)
}

/// One line of more than 8 MiB.
fn huge() -> String {
    format!("{}\n", json!({"type": "assistant", "sessionId": "s1", "x": "p".repeat(9 * 1024 * 1024)}))
}

fn raw(dir: &Path, name: &str, parts: &[&str]) -> String {
    let p = dir.join(name);
    std::fs::write(&p, parts.concat()).unwrap();
    p.to_string_lossy().into_owned()
}

fn line(r: &Value) -> String {
    format!("{r}\n")
}

#[test]
fn w36_a_quote_is_looked_for_in_the_whole_transcript() {
    let d = TempDir::new("ev");
    let [call, answer] = exchange(OWN).map(|r| line(&r));
    let typed = line(&claude("s1", json!(SAID)));
    let sent = line(&queued("s1", json!("And keep the gadgets red, please.")));
    let p = raw(d.path(), "a.jsonl", &[&typed, &sent, &call, &bulk(), &answer]);
    assert_eq!(check(Host::Claude, "s1", &p, QUOTE), "strong");
    assert_eq!(check(Host::Claude, "s1", &p, "keep the gadgets red"), "strong");
    assert_eq!(check(Host::Claude, "s1", &p, OWN), "strong", "the call and its answer in different parts");
    let p = raw(d.path(), "b.jsonl", &[&typed, &call, &huge(), &answer]);
    assert_eq!(check(Host::Claude, "s1", &p, QUOTE), "strong");
    assert_eq!(check(Host::Claude, "s1", &p, OWN), "strong");
    // a line over 8 MiB gives nothing, whatever it holds
    let long = line(&claude("s1", json!(format!("{} keep the widgets blue", "p".repeat(9 * 1024 * 1024)))));
    let p = raw(d.path(), "c.jsonl", &[&long, &typed]);
    assert_eq!(check(Host::Claude, "s1", &p, "keep the widgets blue"), "not_found");
    assert_eq!(check(Host::Claude, "s1", &p, QUOTE), "strong");
    // Codex: the same reach, the same attribution
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui"), codex_in(json!("s1"), &[SAID])], &[], 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "strong");
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui"), codex_in(json!("other"), &[SAID])], &[], 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "not_found");
}

#[test]
fn w36_nothing_beyond_the_last_256_mib_is_read() {
    use std::io::Write;
    let d = TempDir::new("ev");
    let path = d.path().join("big.jsonl");
    let mut f = std::fs::File::create(&path).unwrap();
    // over-long lines, so that the reader skips them without parsing
    let mut filler = vec![b'p'; 9 * 1024 * 1024];
    filler.push(b'\n');
    let mut put = |r: &Value, after: usize| {
        f.write_all(line(r).as_bytes()).unwrap();
        for _ in 0..after {
            f.write_all(&filler).unwrap();
        }
    };
    put(&claude("s1", json!("Please keep the oldest words out.")), 2);
    put(&claude("s1", json!(SAID)), 27);
    drop(f);
    let p = path.to_string_lossy().into_owned();
    assert_eq!(check(Host::Claude, "s1", &p, QUOTE), "strong", "within the last 256 MiB");
    assert_eq!(check(Host::Claude, "s1", &p, "keep the oldest words out"), "not_found", "beyond them");
}

#[test]
fn w36_an_excluded_lineage_anywhere_in_what_is_read_refuses_the_quote() {
    let d = TempDir::new("ev");
    let typed = line(&claude("s1", json!(SAID)));
    let lineage = format!("{}\n", w36_lineage("excluded-parent")[0]);
    let judge = |ids: &[String]| if ids.iter().any(|i| i == "excluded-parent") { State::Off } else { State::Normal };
    for (name, parts) in [("before.jsonl", [&lineage, &bulk(), &typed]), ("after.jsonl", [&typed, &bulk(), &lineage])] {
        let p = raw(d.path(), name, &parts.map(String::as_str));
        assert_eq!(verdict(&evidence::verify_judged(bound(Host::Claude, "s1", &p), QUOTE, MAX, 0, None, &judge)), "unbound", "{name}");
    }
}

#[test]
fn a_word_that_only_begins_like_a_host_tag_is_typed_text() {
    let said = |t: &str| claude_check(&[claude("s1", json!(t))], "keep the report order stable");
    for typed in ["my <channel-list> and <browsers>: keep the report order stable", "keep the report order stable for </terminals>"] {
        assert_eq!(said(typed), said("keep the report order stable"), "{typed}");
    }
    for host in ["the <channel> says: keep the report order stable", "<relay from=\"x\">keep the report order stable</relay>", "<wake/> keep the report order stable", "keep the report order stable <system-note"] {
        assert_eq!(said(host), "not_found", "{host}");
    }
}
