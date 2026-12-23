//! 0017 P8a: the first-turn transcript path (U116). A hook may name its own transcript before the host has created the file; a quote
//! written while the file is still absent from the stored binding is checked against that one candidate path, never searched for.
//! Synthetic hooks and transcripts over a real debug daemon (test home, free port); nothing of a real host is read.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::*;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const SAID: &str = "sort the fictional weekly list alphabetically";
const REVERSED: &str = "alphabetically list weekly fictional the sort";

#[derive(Clone, Copy, PartialEq, Debug)]
enum H {
    Claude,
    Codex,
}

/// One synthetic session and its (initially absent) transcript.
struct Rig {
    env: Env,
    host: H,
    sid: String,
    repo: PathBuf,
    parent: Fake,
    tmp: TempDir,
}

impl Rig {
    fn new(host: H, sid: &str) -> Rig {
        let tmp = TempDir::new("p8a");
        let repo = tmp.path().join("repo");
        new_repo(&repo);
        Rig { env: Env::start_with(json!({"summarizer": {"backends": []}})), host, sid: sid.into(), repo, parent: Fake::start(), tmp }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// A hook of this session; `path` is its transcript_path, absent or not.
    fn hook(&self, event: &str, path: Option<&Path>) -> Value {
        let mut b = match self.host {
            H::Claude => claude_start(&self.sid, &self.repo, &self.parent),
            H::Codex => hreq("codex", "session-start", &self.sid, &self.repo),
        };
        b["event"] = json!(event);
        if event == "session-start" {
            b["source"] = json!("startup");
        }
        if let Some(p) = path {
            b["transcript_path"] = json!(p.to_string_lossy());
        }
        self.env.hook_ok(event, &b)
    }

    fn lines(&self, sid: &str, originator: &str, texts: &[&str]) -> String {
        let mut out = String::new();
        if self.host == H::Codex {
            out += &format!("{}\n", json!({"type": "session_meta", "payload": {"id": sid, "originator": originator}}));
        }
        for t in texts {
            out += &match self.host {
                H::Claude => format!("{}\n", json!({"type": "user", "sessionId": sid, "entrypoint": originator, "message": {"role": "user", "content": t}})),
                H::Codex => {
                    let item = json!({"type": "UserMessage", "content": [{"type": "text", "text": t}]});
                    format!("{}\n", json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}}))
                }
            };
        }
        out
    }

    fn interactive(&self) -> &'static str {
        if self.host == H::Claude { "cli" } else { "codex-tui" }
    }

    fn weak(&self) -> &'static str {
        if self.host == H::Claude { "sdk-cli" } else { "codex_exec" }
    }

    /// The session's own complete transcript, said once.
    fn write(&self, p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, self.lines(&self.sid, self.interactive(), &[SAID])).unwrap();
    }

    fn send(&self, topic: &str, quote: &str) -> Value {
        self.send_as(&self.sid, &self.parent, topic, quote)
    }

    fn send_as(&self, sid: &str, parent: &Fake, topic: &str, quote: &str) -> Value {
        let args = json!({"topic_key": topic, "title": "Fixture", "body": "Use alphabetical order.", "standing": true, "expected_revision": 0, "expected_state": "none", "user_quote": quote, "event_id": format!("ev-{topic}")});
        match self.host {
            H::Claude => self.env.call_ok(Era::Init, "decision_upsert", args, Some(&parent.pair()), None),
            H::Codex => self.env.call_ok(Era::Init, "decision_upsert", args, None, Some(sid)),
        }
    }

    fn tool(&self, tool: &str, args: Value) -> (bool, String) {
        match self.host {
            H::Claude => self.env.call(Era::Init, tool, args, Some(&self.parent.pair()), None),
            H::Codex => self.env.call(Era::Init, tool, args, None, Some(&self.sid)),
        }
    }

    fn stored(&self) -> Option<String> {
        self.env.db().query_row("SELECT transcript_path FROM session WHERE session_id=?1", [&self.sid], |r| r.get(0)).unwrap()
    }

    fn offset(&self) -> Option<i64> {
        self.env.db().query_row("SELECT summary_offset FROM session WHERE session_id=?1", [&self.sid], |r| r.get(0)).unwrap()
    }

    fn standing_rows(&self) -> i64 {
        count(&self.env.db(), "SELECT count(*) FROM memory WHERE standing=1")
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.env.dir.path().join("logs").join("hook.log")).unwrap_or_default()
    }
}

fn both(f: impl Fn(&Rig)) {
    for (h, sid) in [(H::Claude, "p8a-cl"), (H::Codex, "p8a-cx")] {
        f(&Rig::new(h, sid));
    }
}

#[test]
fn a_file_created_after_the_prompt_hook_promotes_once_and_the_reversed_quote_is_not_found() {
    both(|r| {
        let p = r.path("late.jsonl");
        r.hook("session-start", Some(&p));
        r.hook("prompt", Some(&p));
        let offset = r.offset();
        r.write(&p);
        let a = r.send("fixture-positive", SAID);
        assert_eq!(a["standing"], json!(true), "{:?} {a}", r.host);
        let b = r.send("fixture-negative", REVERSED);
        assert_eq!((b["standing"].clone(), b["reason"].clone()), (json!(false), json!("not_found")), "{:?} {b}", r.host);
        assert_eq!(r.standing_rows(), 1);
        // the candidate is no stored binding: the summary path and offset are as the hooks left them
        assert_eq!((r.stored(), r.offset()), (None, offset), "{:?}", r.host);
        // the same write again is the stored answer, not a second promotion
        let again = r.send("fixture-positive", SAID);
        assert_eq!((again["id"].clone(), again["replayed"].clone()), (a["id"].clone(), json!(true)));
        assert_eq!(r.standing_rows(), 1);
        // the next hook binds the real file as it always did
        r.hook("stop", Some(&p));
        assert_eq!(r.stored().as_deref(), Some(p.to_str().unwrap()), "{:?}", r.host);
    });
}

#[test]
fn without_a_path_in_the_hooks_or_with_no_file_at_read_nothing_is_verified() {
    both(|r| {
        // no hook gave a path: the file appearing changes nothing before a hook binds it
        r.hook("session-start", None);
        r.hook("prompt", None);
        let p = r.path("nopath.jsonl");
        r.write(&p);
        let a = r.send("t-nopath", SAID);
        assert_eq!((a["standing"].clone(), a["reason"].clone()), (json!(false), json!("no_transcript")), "{:?} {a}", r.host);
        // a path named but the file never there
        let gone = r.path("never.jsonl");
        r.hook("prompt", Some(&gone));
        let b = r.send("t-never", SAID);
        assert_eq!((b["standing"].clone(), b["reason"].clone()), (json!(false), json!("no_transcript")), "{:?} {b}", r.host);
        assert_eq!(r.standing_rows(), 0);
    });
}

#[test]
fn a_partial_last_line_is_not_read_and_the_complete_one_is() {
    both(|r| {
        let p = r.path("partial.jsonl");
        r.hook("session-start", Some(&p));
        r.hook("prompt", Some(&p));
        let full = r.lines(&r.sid, r.interactive(), &[SAID]);
        let (head, last) = full.trim_end().rsplit_once('\n').map_or(("".to_string(), full.trim_end().to_string()), |(a, b)| (format!("{a}\n"), b.to_string()));
        std::fs::write(&p, format!("{head}{last}")).unwrap();
        let a = r.send("t-partial", SAID);
        assert_eq!((a["standing"].clone(), a["reason"].clone()), (json!(false), json!("not_found")), "{:?} {a}", r.host);
        std::fs::write(&p, &full).unwrap();
        let b = r.send("t-complete", SAID);
        assert_eq!(b["standing"], json!(true), "{:?} {b}", r.host);
    });
}

#[test]
fn a_newer_registration_stop_or_restart_ends_the_candidate() {
    both(|r| {
        let (a, b) = (r.path("a.jsonl"), r.path("b.jsonl"));
        r.hook("session-start", Some(&a));
        // a registration with another path supersedes, and so does one without any
        r.hook("prompt", Some(&b));
        r.write(&a);
        let first = r.send("t-old", SAID);
        assert_eq!((first["standing"].clone(), first["reason"].clone()), (json!(false), json!("no_transcript")), "{:?} {first}", r.host);
        r.write(&b);
        let second = r.send("t-new", SAID);
        assert_eq!(second["standing"], json!(true), "{:?} {second}", r.host);
        r.hook("prompt", None);
        let third = r.send("t-bare", SAID);
        assert_eq!((third["standing"].clone(), third["reason"].clone()), (json!(false), json!("no_transcript")), "{:?} {third}", r.host);
        // Stop ends it even when the file is there at the next question
        let c = r.path("c.jsonl");
        r.hook("prompt", Some(&c));
        r.hook("stop", None);
        r.write(&c);
        let fourth = r.send("t-stop", SAID);
        assert_eq!((fourth["standing"].clone(), fourth["reason"].clone()), (json!(false), json!("no_transcript")), "{:?} {fourth}", r.host);
    });
}

#[test]
fn an_answer_of_the_question_tool_keeps_the_candidate() {
    // a listed backend, so that the answers are captured; none is called within the idle time
    let r = Rig { env: Env::start_with(json!({"summarizer": {"backends": ["anthropic"]}})), ..Rig::new(H::Claude, "p8a-cl") };
    let (p, other) = (r.path("kept.jsonl"), r.path("other.jsonl"));
    let send = |event: &str, path: Option<&Path>, text: &str| {
        let mut b = claude_start(&r.sid, &r.repo, &r.parent);
        (b["event"], b["rid"], b["prompt"]) = (json!(event), json!("0123456789abcdef0123456789abcdef"), json!(text));
        if let Some(p) = path {
            b["transcript_path"] = json!(p.to_string_lossy());
        }
        r.env.hook_ok(event, &b);
    };
    r.hook("session-start", Some(&p));
    send("prompt", Some(&p), "typed");
    // neither a path of its own nor none ends it: an answer registers nothing
    send("answer", Some(&other), "Question: One?\nAnswer: Yes");
    send("answer", None, "Question: Two?\nAnswer: No");
    assert_eq!(count(&r.env.db(), "SELECT count(*) FROM turn WHERE prompt LIKE 'Question:%'"), 2);
    r.write(&p);
    let a = r.send("t-answer", SAID);
    assert_eq!(a["standing"], json!(true), "{a}");
}

#[test]
fn a_daemon_restart_ends_the_candidate() {
    for (h, sid) in [(H::Claude, "p8a-cl"), (H::Codex, "p8a-cx")] {
        let mut r = Rig::new(h, sid);
        let p = r.path("restart.jsonl");
        r.hook("session-start", Some(&p));
        r.hook("prompt", Some(&p));
        r.env.restart().unwrap();
        r.write(&p);
        let a = r.send("t-restart", SAID);
        assert_eq!((a["standing"].clone(), a["reason"].clone()), (json!(false), json!("no_transcript")), "{h:?} {a}");
    }
}

#[test]
fn another_sessions_weak_or_unowned_files_never_verify() {
    both(|r| {
        // another session's records: no input of this session
        let foreign = r.path("foreign.jsonl");
        r.hook("session-start", Some(&foreign));
        std::fs::write(&foreign, r.lines("somebody-else", r.interactive(), &[SAID])).unwrap();
        let a = r.send("t-foreign", SAID);
        assert_eq!(a["standing"], json!(false), "{:?} {a}", r.host);
        assert!(["unbound", "not_found"].contains(&a["reason"].as_str().unwrap()), "{:?} {a}", r.host);
        // a weak source (print, SDK or exec): the same answer as through a stored path
        let weak = r.path("weak.jsonl");
        r.hook("prompt", Some(&weak));
        std::fs::write(&weak, r.lines(&r.sid, r.weak(), &[SAID])).unwrap();
        let b = r.send("t-weak", SAID);
        assert_eq!((b["standing"].clone(), b["reason"].clone()), (json!(false), json!("weak_source")), "{:?} {b}", r.host);
        assert_eq!(r.standing_rows(), 0);
    });
}

#[test]
fn a_codex_candidate_needs_its_own_first_metadata_record() {
    let r = Rig::new(H::Codex, "p8a-cx");
    let p = r.path("nometa.jsonl");
    r.hook("session-start", Some(&p));
    let item = json!({"type": "UserMessage", "content": [{"type": "text", "text": SAID}]});
    std::fs::write(&p, format!("{}\n", json!({"type": "event_msg", "payload": {"type": "item_completed", "item": item}}))).unwrap();
    let a = r.send("t-nometa", SAID);
    assert_eq!((a["standing"].clone(), a["reason"].clone()), (json!(false), json!("unbound")), "{a}");
}

#[test]
fn two_sessions_naming_one_absent_path_are_both_refused() {
    let r = Rig::new(H::Codex, "p8a-cx");
    let p = r.path("shared.jsonl");
    r.hook("session-start", Some(&p));
    // a second session of the same daemon
    let mut b = hreq("codex", "session-start", "p8a-cy", &r.repo);
    b["transcript_path"] = json!(p.to_string_lossy());
    r.env.hook_ok("session-start", &b);
    r.write(&p);
    let a = r.send("t-one", SAID);
    assert_eq!(a["standing"], json!(false), "{a}");
    let c = r.send_as("p8a-cy", &r.parent, "t-two", SAID);
    assert_eq!(c["standing"], json!(false), "{c}");
    assert_eq!(r.standing_rows(), 0);
}

#[test]
fn a_link_in_the_path_is_never_followed() {
    both(|r| {
        let real = r.path("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = r.path("link");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&real).output().unwrap();
        assert!(made.status.success(), "a junction: {made:?}");
        let via = link.join("t.jsonl");
        r.hook("session-start", Some(&via));
        r.hook("prompt", Some(&via));
        r.write(&real.join("t.jsonl"));
        let a = r.send("t-link", SAID);
        assert_eq!(a["standing"], json!(false), "{:?} {a}", r.host);
        assert_eq!(r.standing_rows(), 0);
    });
}

#[test]
fn a_decision_written_before_the_file_existed_stays_ordinary_after_it_is_bound() {
    both(|r| {
        let p = r.path("later.jsonl");
        r.hook("session-start", Some(&p));
        let early = r.send("t-early", SAID);
        assert_eq!(early["standing"], json!(false), "{:?} {early}", r.host);
        r.write(&p);
        r.hook("stop", Some(&p));
        assert_eq!(r.stored().as_deref(), Some(p.to_str().unwrap()));
        assert_eq!(r.standing_rows(), 0, "no retroactive promotion");
        assert!(!r.log().contains(p.to_str().unwrap()), "no path in the log");
    });
}

#[test]
fn a_protected_retirement_uses_the_candidate_while_it_holds_and_is_refused_after_it_ends() {
    both(|r| {
        let p = r.path("forget.jsonl");
        r.hook("session-start", Some(&p));
        r.hook("prompt", Some(&p));
        let said = r.lines(&r.sid, r.interactive(), &[SAID, "drop that fictional sorting rule please"]);
        std::fs::write(&p, said).unwrap();
        let (a, b) = (r.send("t-retire", SAID), r.send("t-kept", SAID));
        assert_eq!((a["standing"].clone(), b["standing"].clone()), (json!(true), json!(true)), "{:?}", r.host);
        let retire = |topic: &str| json!({"topic_key": topic, "retire": true, "user_quote": "drop that fictional sorting rule", "expected_revision": 1, "expected_state": "active"});
        let (err, text) = r.tool("memory_forget", retire("t-retire"));
        assert!(!err, "{:?} {text}", r.host);
        assert_eq!(text.parse::<Value>().unwrap(), json!({"retired": a["id"].clone()}), "{:?}", r.host);
        // the next registration (Stop without a path) ends the candidate: the same proof is gone, the standing decision stays
        r.hook("stop", None);
        let (err, text) = r.tool("memory_forget", retire("t-kept"));
        assert!(err && text.contains("was not verified"), "{:?} {text}", r.host);
        let live: i64 = r.env.db().query_row("SELECT count(*) FROM memory WHERE standing=1 AND state='active'", [], |x| x.get(0)).unwrap();
        assert_eq!(live, 1, "{:?}", r.host);
    });
}
