//! 0017 P4 quote evidence (spec 5.1, plan table A) over synthetic transcripts of both hosts: typed text only, the strong and the weak
//! source, redaction, window edges and what a failed check may say. No real transcript, host or credential is read; the secrets are
//! made-up strings of the shape the redactor knows.
mod common;

use common::TempDir;
use membaton::evidence::{self, Bound, Head, Proof, normalize, pieces, scan};
use membaton::scope::Host;
use serde_json::{Value, json};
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
    Bound { host, session: sid.into(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: path.into() }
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

/// A rollout of more than the 8 MiB window: padding lines of a known type, with the typed input where the test puts it.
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
fn the_window_reads_the_tail_and_gives_copied_history_nothing_across_its_edge() {
    let d = TempDir::new("ev");
    let q = "keep the report order stable";
    let t = claude("s1", json!("Please keep the report order stable, always."));
    // Claude: the tail is read, the early input is out of the window
    let p = padded(d.path(), Host::Claude, std::slice::from_ref(&t), &[claude("s1", json!("a different later input"))], 9);
    assert_eq!(check(Host::Claude, "s1", &p, q), "not_found");
    let p = padded(d.path(), Host::Claude, &[], std::slice::from_ref(&t), 9);
    assert_eq!(check(Host::Claude, "s1", &p, q), "strong");
    // Codex: the first line decides the origin; a window that starts inside the file cannot tell whose history it begins in,
    // so inputs count only after the session's own record shows in the window
    let c = codex(&["Please keep the report order stable, always."]);
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], std::slice::from_ref(&c), 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "not_found", "no own record in the window: nothing counts");
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], &[meta("s1", "codex-tui"), c.clone()], 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "strong");
    // a record of the same session naming another originator inside the window is a conflict with the first line
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], &[meta("s1", "Codex Desktop"), c.clone()], 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "weak");
    // another session's record at the window edge starts copied history
    let p = padded(d.path(), Host::Codex, &[meta("s1", "codex-tui")], &[meta("other", "codex-tui"), c.clone()], 9);
    assert_eq!(check(Host::Codex, "s1", &p, q), "not_found");
    // the first line of a foreign file is unbound however far the tail is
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
    // the window starts inside the file and holds no record of the session: an explicit own item counts, an id-less one does not
    let p = padded(d.path(), Host::Codex, &head, std::slice::from_ref(&said), 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "strong");
    let p = padded(d.path(), Host::Codex, &head, &[codex(&[SAID])], 9);
    assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "not_found");
    // another conversation's item and a malformed id never count there
    for bad in [json!("other"), json!(null), json!(7)] {
        let p = padded(d.path(), Host::Codex, &head, &[codex_in(bad.clone(), &[SAID])], 9);
        assert_eq!(check(Host::Codex, "s1", &p, QUOTE), "not_found", "{bad}");
    }
    // copied history at the window edge: the foreign section is out, the explicit own item after it counts
    let tail = [meta("parent", "Codex Desktop"), codex_in(json!("parent"), &["copied: keep the gadgets red"]), codex(&["copied too: keep the gadgets red"]), codex_in(json!("s1"), &["own: keep the widgets blue"])];
    let p = padded(d.path(), Host::Codex, &head, &tail, 9);
    assert_eq!(check(Host::Codex, "s1", &p, "keep the widgets blue"), "strong");
    assert_eq!(check(Host::Codex, "s1", &p, "keep the gadgets red"), "not_found");
    // the first line is still checked on its own: a foreign one is unbound whatever the tail names, a weak origin stays weak,
    // and the same conversation naming another originator in the window is a conflict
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
