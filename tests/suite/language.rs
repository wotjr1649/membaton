//! The memory language rule (0014 spec 7): the Script table, the allowed scripts per language, the shared fixture
//! checked against the stored form of a memory, and the MCP rejections of a test daemon set to Korean.
// MEMBATON_TEST_HOME and MEMBATON_TEST_LOCALE work only in debug builds.
#![cfg(debug_assertions)]
use crate::common;

use common::harness::*;
use common::*;
use membaton::language::{self, Language};
use membaton::handoff::{self, Section};
use membaton::{policy, summarizer};
use serde_json::{Value, json};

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
    assert_eq!(lang("ko-KR", "Korean").note("Katakana"), "Your answer used Katakana letters; answer again in English or Korean, keeping work and goal as they are, translated where needed.");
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
            // a summarizer answer: the fixture keeps the fields of the retired checkpoint (why is one agreed item, verified are the tried items); the
            // answer is fitted, then judged on the stored form of its goal and added items together (storage: memory language, Check)
            let f = &c["checkpoint"];
            let list = |k: &str| f.get(k).cloned().unwrap_or(json!([]));
            let why = f.get("why").and_then(Value::as_str).filter(|w| !w.is_empty()).map_or(json!([]), |w| json!([{"quote": "", "step": "", "text": w}]));
            let a = json!({
                "work": -1, "_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": f.get("goal").cloned().unwrap_or(json!("")), "goal_done": false,
                "add": {"changed": list("changed"), "agreed": why, "tried": list("verified"), "open": list("open"), "next": list("next")},
                "remove": [], "items": [], "conflicts": []
            });
            let (a, _) = summarizer::fit(&summarizer::parse_answer(&a.to_string()).unwrap());
            let parts = std::iter::once(a.goal.as_str()).chain(Section::ALL.iter().flat_map(|s| a.add.of(*s).iter().map(String::as_str)));
            parts.map(|t| handoff::stored(t, None)).collect::<Vec<_>>().join("\n")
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
    let (err, text) = env.call(Era::Init, "handoff_edit", json!({"goal": "g", "add": {"next": [jp]}}), None, Some("A"));
    assert!(err && text.contains(want) && !text.contains(jp), "handoff_edit rejected without its text");
    let (err, text) = env.call(Era::Init, "handoff_edit", json!({"goal": jp}), None, Some("A"));
    assert!(err && text.contains(want) && !text.contains(jp), "a goal is judged on its own as well");
    assert_eq!((count(&env.db(), "SELECT count(*) FROM memory"), count(&env.db(), "SELECT count(*) FROM handoff_rev")), (0, 0), "nothing stored");
    env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "plan", "title": "\u{ACC4}\u{D68D} plan", "body": "English body"}), None, Some("A"));
    env.call_ok(Era::Init, "handoff_edit", json!({"goal": "\u{D55C}\u{AE00} goal", "add": {"next": ["next step"]}}), None, Some("A"));
    assert_eq!(count(&env.db(), "SELECT count(*) FROM memory"), 1, "the Korean and English decision is stored");
    assert_eq!(count(&env.db(), "SELECT count(*) FROM handoff_item"), 1, "the Korean goal and the English item are stored in the document");
}

/// 0044 spec 5: the words of the user's own scripts among all the words.
#[test]
fn a_word_is_a_run_of_letters_of_the_users_scripts_or_of_others() {
    let ko = lang("ko-KR", "Korean");
    for (text, want) in [
        ("README의 install 섹션을 update해줘", (3, 6)),
        ("src/summarizer/digest.rs와 src/recent.rs를 고쳐줘", (3, 5)),
        ("snake_case-name e.g. a.b 42 v2", (0, 4)),
        ("한글. 영어 and/or 예/아니오", (3, 4)),
        ("... 123", (0, 0)),
        (r"D:\work\app\src\summarizer\digest.rs 고쳐줘", (1, 3)),
    ] {
        assert_eq!(ko.words(text), want, "{text}");
    }
    assert_eq!(lang("de-DE", "German").words("die Änderung 한글"), (0, 3));
    // a letter without a script of its own goes with the word it stands in
    let ja = lang("ja-JP", "Japanese");
    assert_eq!(ja.words("サーバー"), (1, 1));
    assert_eq!(ja.words("エラー fix please"), (1, 3));
}
