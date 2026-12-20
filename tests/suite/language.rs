//! The memory language rule (0014 spec 7): the Script table, the allowed scripts per language, the shared fixture
//! checked against the stored form of a memory, and the MCP rejections of a test daemon set to Korean.
// MEMBATON_TEST_HOME and MEMBATON_TEST_LOCALE work only in debug builds.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::*;
use common::*;
use membaton::language::{self, Language};
use membaton::{policy, summarizer};
use serde_json::{Value, json};

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

fn lang(locale: &str, name: &str) -> Language {
    Language::of(Some((locale, name)))
}

#[test]
fn the_table_names_its_unicode_version_and_maps_scripts() {
    assert!(language::unicode_version().starts_with("# Unicode 18.0.0 "), "the first line names the version");
    for (c, s) in [('A', Some("Latin")), ('\u{D55C}', Some("Hangul")), ('\u{3072}', Some("Hiragana")), ('\u{30C6}', Some("Katakana")), ('\u{6F22}', Some("Han")), ('\u{0418}', Some("Cyrillic")), ('\u{1DF00}', Some("Latin")), ('\u{FF21}', Some("Latin"))] {
        assert_eq!(language::script_of(c), s, "U+{:04X}", c as u32);
    }
    // Common, Inherited and Unknown are not counted
    for c in ['1', ' ', '\u{00B5}', '\u{30FC}', '\u{0301}', '\u{E000}', '\u{10FFFF}'] {
        assert_eq!(language::script_of(c), None, "U+{:04X}", c as u32);
    }
}

#[test]
fn the_allowed_scripts_follow_the_language_subtag() {
    let cases: [(&str, &str, &[&str]); 7] = [
        ("ko-KR", "Korean", &["Latin", "Hangul"]),
        ("ja-JP", "Japanese", &["Latin", "Hiragana", "Katakana", "Han"]),
        ("zh-Hans-CN", "Chinese", &["Latin", "Han"]),
        ("sr-Latn-RS", "Serbian", &["Latin"]),
        ("sr-Cyrl-RS", "Serbian", &["Latin", "Cyrillic"]),
        ("fr-FR", "French", &["Latin"]),
        ("hi-IN", "Hindi", &["Latin", "Devanagari"]),
    ];
    for (locale, name, allowed) in cases {
        let l = lang(locale, name);
        assert_eq!((l.name.as_deref(), l.allowed.as_slice()), (Some(name), allowed), "{locale}");
    }
    assert_eq!(lang("en-US", "English"), Language::english(), "English is English only");
    assert_eq!(lang("fr-FR", "French").either(), "English or French");
    assert_eq!(Language::english().rejection("Hangul"), "write in English; found Hangul letters");
    assert_eq!(lang("ko-KR", "Korean").rejection("Katakana"), "write in English or Korean; found Katakana letters");
    assert_eq!(lang("ko-KR", "Korean").note("Katakana"), "Your answer used Katakana letters; answer again in English or Korean.");
}

#[test]
fn a_failed_locale_read_is_english_only_and_a_release_build_ignores_the_test_locale() {
    assert_eq!(Language::of(None), Language::english());
    assert_eq!(Language::of(Some(("ko-KR", ""))), Language::english(), "no English name");
    assert_eq!(language::locale_source(true, None, || None), None);
    assert_eq!(language::locale_source(true, Some("ja-JP".into()), || Some("ko-KR".into())).as_deref(), Some("ja-JP"));
    assert_eq!(language::locale_source(false, Some("ja-JP".into()), || Some("ko-KR".into())).as_deref(), Some("ko-KR"), "release");
    assert_eq!(language::locale_source(true, Some(String::new()), || Some("ko-KR".into())).as_deref(), Some("ko-KR"), "empty is unset");
}

#[test]
fn the_shared_fixture_is_judged_on_the_stored_form() {
    let f: Value = serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/language.json")).unwrap()).unwrap();
    let l = lang(f["locale"][0].as_str().unwrap(), f["locale"][1].as_str().unwrap());
    let cases = f["cases"].as_array().unwrap();
    assert!(cases.len() >= 18);
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let text = if let Some(d) = c.get("decision") {
            policy::decision_stored_text(d[0].as_str().unwrap(), d[1].as_str().unwrap(), None)
        } else {
            // a summarizer answer: fitted, then stored
            let mut a = json!({"skip": false, "decisions": [], "conflicts": [], "goal": "", "changed": [], "why": "", "verified": [], "open": [], "next": []});
            for (k, v) in c["checkpoint"].as_object().unwrap() {
                a[k] = v.clone();
            }
            let (a, _) = summarizer::fit(&summarizer::parse_answer(&a.to_string()).unwrap());
            let (ch, ve, op, ne) = (refs(&a.changed), refs(&a.verified), refs(&a.open), refs(&a.next));
            let cp = policy::CheckpointInput { goal: &a.goal, changed: &ch, why: &a.why, verified: &ve, open: &op, next: &ne, source_ids: &[], event_id: None, work_ms: None };
            policy::checkpoint_stored_text(&cp, None).unwrap()
        };
        assert_eq!(l.violating(&text).first().copied(), c["expect"].as_str(), "{name}");
    }
}

#[test]
fn a_test_daemon_set_to_korean_rejects_japanese_agent_writes_without_echoing_them() {
    let env = Env::start();
    let t = TempDir::new("lang");
    let r = t.path().join("repo");
    new_repo(&r);
    env.hook_ok("session-start", &hreq("codex", "session-start", "A", &r));
    let jp = "\u{30C6}\u{30B9}\u{30C8}\u{306E}\u{8A08}\u{753B}";
    let want = "write in English or Korean; found Katakana letters";
    let (err, text) = env.call(Era::Init, "decision_upsert", json!({"topic_key": "plan", "title": jp, "body": "b"}), None, Some("A"));
    assert!(err && text.contains(want) && !text.contains(jp), "decision_upsert rejected without its text");
    let (err, text) = env.call(Era::Init, "work_checkpoint", json!({"goal": "g", "next": [jp]}), None, Some("A"));
    assert!(err && text.contains(want) && !text.contains(jp), "work_checkpoint rejected without its text");
    assert_eq!(count(&env.db(), "SELECT count(*) FROM memory"), 0, "nothing stored");
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "plan", "title": "\u{ACC4}\u{D68D} plan", "body": "English body"}), None, Some("A"));
    env.call_ok(Era::Init, "work_checkpoint", json!({"goal": "\u{D55C}\u{AE00} goal", "next": ["next step"]}), None, Some("A"));
    assert_eq!(count(&env.db(), "SELECT count(*) FROM memory"), 2, "Korean and English stored");
}
