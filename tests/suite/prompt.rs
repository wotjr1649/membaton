//! 0020 P6: the prompt's golden files, its digest and the one limit table.

use membaton::language::Language;
use membaton::sanitize::{self, CheckpointFields};
use membaton::summarizer::{self, Answer};
use serde_json::{Value, json};

fn golden(name: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)).unwrap_or_else(|e| panic!("tests/golden/{name}: {e}"))
}

fn korean() -> Language {
    Language::of(Some(("ko-KR", "Korean")))
}

/// What the digest is, computed apart from the code under test.
fn expected_sha(instructions: &str, schema: &Value) -> String {
    membaton::scope::sha256_hex(format!("{instructions}\0{schema}").as_bytes())[..16].to_string()
}

#[test]
fn the_instruction_equals_the_golden_files_byte_for_byte_in_each_language_form() {
    assert_eq!(summarizer::instructions(&Language::english()), golden("instruction-en.txt"));
    assert_eq!(summarizer::instructions(&korean()), golden("instruction-ko.txt"));
}

#[test]
fn the_schema_the_sample_and_every_form_of_the_corrective_note_equal_their_golden_files() {
    assert_eq!(serde_json::to_string_pretty(&summarizer::schema()).unwrap(), golden("schema.json"));
    assert_eq!(summarizer::SAMPLE, golden("sample.txt"));
    assert_eq!(Language::english().note("Katakana"), golden("note-en.txt"));
    assert_eq!(korean().note("Katakana"), golden("note-ko.txt"));
}

#[test]
fn the_digest_is_sixteen_hex_characters_of_the_instruction_a_nul_and_the_compact_schema() {
    let schema = summarizer::schema();
    for l in [Language::english(), korean()] {
        let i = summarizer::instructions(&l);
        let sha = summarizer::prompt_sha(&i, &schema);
        assert_eq!(sha.len(), 16);
        assert!(sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{sha}");
        assert_eq!(sha, expected_sha(&i, &schema));
    }
    assert_ne!(summarizer::prompt_sha(&summarizer::instructions(&Language::english()), &schema), summarizer::prompt_sha(&summarizer::instructions(&korean()), &schema));
}

#[test]
fn one_character_of_the_instruction_or_of_the_schema_changes_the_digest() {
    let (i, schema) = (summarizer::instructions(&Language::english()), summarizer::schema());
    let base = summarizer::prompt_sha(&i, &schema);
    let (head, tail) = i.split_at(i.len() / 2);
    for changed in [format!("{head}x{tail}"), i.replacen("You", "you", 1), i.trim_end_matches('.').to_string()] {
        assert_ne!(summarizer::prompt_sha(&changed, &schema), base, "{changed}");
    }
    let mut s = schema.clone();
    s["properties"]["goal"]["description"] = json!("x");
    assert_ne!(summarizer::prompt_sha(&i, &s), base);
    let mut s = schema.clone();
    s["required"].as_array_mut().unwrap().pop();
    assert_ne!(summarizer::prompt_sha(&i, &s), base);
    // the NUL keeps the two parts apart: the same characters split elsewhere give another digest
    assert_ne!(summarizer::prompt_sha("ab", &json!("c")), summarizer::prompt_sha("a", &json!("bc")));
}

/// The injection contract's values ([injection](docs/specs/injection.md#checkpoint-contract)).
#[test]
fn the_limit_table_holds_the_contract_values_and_tells_them_in_the_instruction() {
    let table: Vec<(&str, Option<usize>, usize)> = sanitize::CHECKPOINT_LIMITS.iter().map(|l| (l.field, l.items, l.chars)).collect();
    assert_eq!(
        table,
        [("goal", None, 120), ("changed", Some(5), 300), ("why", None, 400), ("verified", Some(3), 200), ("open", Some(3), 150), ("next", Some(3), 200)]
    );
    let told = "Fill the fields within their limits: goal 120 characters; changed up to 5 items, 300 characters in all; why 400 characters; verified up to 3 items, 200 characters in all; open up to 3 items, 150 characters in all; next up to 3 items, 200 characters in all. Answer with skip: true";
    for l in [Language::english(), korean()] {
        assert!(summarizer::instructions(&l).contains(told), "{}", summarizer::instructions(&l));
    }
}

/// An answer whose `over` field has `extra_chars` characters and `extra_items` items more than its limit; every other field sits exactly at its own.
fn answer(ch: &str, over: &str, extra_chars: usize, extra_items: usize) -> Answer {
    let list = |n: usize, chars: usize| -> Vec<String> {
        // n items of one character, the last one takes the rest of the total
        let mut v = vec![ch.to_string(); n];
        v[n - 1] = ch.repeat(chars - (n - 1));
        v
    };
    let by = |name: &str| {
        let l = sanitize::CHECKPOINT_LIMITS.iter().find(|l| l.field == name).unwrap();
        let (c, i) = if name == over { (extra_chars, extra_items) } else { (0, 0) };
        match l.items {
            None => vec![ch.repeat(l.chars + c)],
            Some(n) => list(n + i, l.chars + c),
        }
    };
    Answer {
        skip: false,
        goal: by("goal").concat(),
        changed: by("changed"),
        why: by("why").concat(),
        verified: by("verified"),
        open: by("open"),
        next: by("next"),
        decisions: vec![],
        conflicts: vec![],
    }
}

fn excesses(a: &Answer) -> usize {
    fn r(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }
    let (c, v, o, n) = (r(&a.changed), r(&a.verified), r(&a.open), r(&a.next));
    sanitize::check_checkpoint(&CheckpointFields { goal: &a.goal, changed: &c, why: &a.why, verified: &v, open: &o, next: &n }).len()
}

/// MCP rejection (`check_checkpoint`) and the summarizer's fitting (`fit`) read one table: at every boundary of every field they agree.
#[test]
fn mcp_rejection_and_fitting_agree_on_every_limit_boundary() {
    // characters of one, two and four bytes, so a byte count cannot stand in for a character count
    for ch in ["a", "\u{D55C}", "\u{1F600}"] {
        for l in sanitize::CHECKPOINT_LIMITS.iter() {
            // at the limit, one character over, and (lists) one item over
            for (extra_chars, extra_items) in [(0, 0), (1, 0), (0, 1)].into_iter().filter(|&(_, i)| i == 0 || l.items.is_some()) {
                let a = answer(ch, l.field, extra_chars, extra_items);
                let (fitted, loss) = summarizer::fit(&a);
                let over = extra_chars + extra_items > 0;
                let tag = format!("{} +{extra_chars} characters +{extra_items} items of {ch:?}", l.field);
                assert_eq!(excesses(&a) > 0, over, "{tag}: MCP rejection");
                assert_eq!(loss != summarizer::Loss::default(), over, "{tag}: fitting changes it");
                assert_eq!(excesses(&fitted), 0, "{tag}: what fitting returns is within the limits");
            }
        }
    }
}
