//! 0020 P6: the prompt's golden files, its digest and the one limit table.

use crate::common::{T0, db, part as common_part};
use membaton::handoff::{self, Actor, Ctx, Edit, Outcome, Section, Who};
use membaton::language::Language;
use membaton::summarizer::{self, Add, Answer, input};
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

/// The fixed part of a call: at most 4,000 estimated tokens, whatever the user's language is called (0065 spec 3.1).
#[test]
fn the_instruction_and_the_schema_stay_within_their_limit_in_every_language_form() {
    let schema = summarizer::schema().to_string();
    for l in [Language::english(), korean(), Language::of(Some(("tzm-Tfng-MA", "Central Atlas Tamazight")))] {
        let n = input::tokens(&(summarizer::instructions(&l) + &schema));
        assert!(n <= input::FIXED_MAX, "{:?}: {n}", l.name);
    }
}

/// Every rule group and part the contract's table names, in its order; no placeholder is left.
#[test]
fn both_instructions_hold_their_parts_in_order() {
    let all = summarizer::instructions(&korean());
    for (text, names) in [(all.as_str(), &["role", "input_format", "rules", "examples", "output"][..]), (summarizer::CHECK_INSTRUCTIONS, &["role", "input_format", "rules", "output"])] {
        let tags: Vec<&str> = text.lines().filter(|l| l.starts_with('<')).collect();
        let want: Vec<String> = names.iter().flat_map(|n| [format!("<{n}>"), format!("</{n}>")]).collect();
        assert_eq!(tags, want);
    }
    let groups: Vec<&str> = common_part(&all, "rules").lines().filter(|l| !l.is_empty() && !l.starts_with("- ")).collect();
    assert_eq!(groups, ["document", "agreed", "work", "items"]);
    assert!(!all.contains(['{', '}']), "{all}");
}

#[test]
fn the_schema_the_sample_and_every_form_of_the_corrective_note_equal_their_golden_files() {
    assert_eq!(serde_json::to_string_pretty(&summarizer::schema()).unwrap(), golden("schema.json"));
    assert_eq!(summarizer::SAMPLE, golden("sample.txt"));
    assert_eq!(Language::english().note("Katakana"), golden("note-en.txt"));
    assert_eq!(korean().note("Katakana"), golden("note-ko.txt"));
}

#[test]
fn the_check_calls_instruction_and_schema_equal_their_golden_files_and_have_their_own_digest() {
    assert_eq!(summarizer::CHECK_INSTRUCTIONS, golden("check-instruction.txt"));
    assert_eq!(serde_json::to_string_pretty(&summarizer::check_schema()).unwrap(), golden("check-schema.json"));
    let sha = summarizer::prompt_sha(summarizer::CHECK_INSTRUCTIONS, &summarizer::check_schema());
    assert_eq!(sha, expected_sha(&golden("check-instruction.txt"), &summarizer::check_schema()));
    assert_ne!(sha, summarizer::prompt_sha(&summarizer::instructions(&Language::english()), &summarizer::schema()));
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
    for changed in [format!("{head}x{tail}"), i.replacen("You", "you", 1), i.trim_end_matches('>').to_string()] {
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

/// The document's limits ([injection](docs/specs/injection.md), the handoff document): one table, in the code and in the instruction.
#[test]
fn the_limit_table_holds_the_contract_values_and_tells_them_in_the_instruction() {
    let table: Vec<(&str, usize, usize)> = Section::ALL.iter().map(|s| (s.name(), s.limit().0, s.limit().1)).collect();
    assert_eq!(table, [("changed", 5, 400), ("agreed", 6, 600), ("tried", 4, 300), ("open", 4, 240), ("next", 4, 300)]);
    assert_eq!(handoff::GOAL_CHARS, 120);
    let told = "Keep within the room shown with each section: goal 120 characters; changed 5 entries, 400 characters in all; agreed 6, 600; tried 4, 300; open 4, 240; next 4, 300.";
    for l in [Language::english(), korean()] {
        assert!(summarizer::instructions(&l).contains(told), "{}", summarizer::instructions(&l));
    }
}

/// An answer whose goal or one section's single item has `chars` characters of `ch`.
fn answer(ch: &str, over: Option<Section>, chars: usize) -> Answer {
    let mut add = Add::default();
    if let Some(s) = over {
        add.of_mut(s).push(ch.repeat(chars));
    }
    Answer { rules: vec![], work: -1, skip: false, goal: if over.is_none() { ch.repeat(chars) } else { String::new() }, goal_done: false, add, remove: vec![], conflicts: vec![], items: vec![] }
}

/// The agent's edit (`handoff::edit`) and the summarizer's fitting (`fit`) read one table: at every boundary of every field they agree.
#[test]
fn the_agent_edit_and_fitting_agree_on_every_limit_boundary() {
    // characters of one, two and four bytes, so a byte count cannot stand in for a character count
    for ch in ["a", "\u{D55C}", "\u{1F600}"] {
        for field in std::iter::once(None).chain(Section::ALL.map(Some)) {
            let limit = field.map_or(handoff::GOAL_CHARS, |s| s.limit().1);
            let tag = |n: usize| format!("{} of {n} {ch:?}", field.map_or("goal", Section::name));
            // at the limit and one character over
            for chars in [limit, limit + 1] {
                let over = chars > limit;
                let a = answer(ch, field, chars);
                let (fitted, loss) = summarizer::fit(&a);
                assert_eq!(loss != summarizer::Loss::default(), over, "{}: fitting changes it", tag(chars));
                let mut d = db();
                let text = ch.repeat(chars);
                let e = Edit { goal: field.is_none().then_some(text.as_str()), add: field.map(|s| (s, text.as_str())).into_iter().collect(), remove: vec![], event_id: None };
                let who = Who { actor: Actor::Agent, host: "codex", session: Some("s1") };
                let c = Ctx { token: None, language: None, retention_ms: 30 * 86_400_000 };
                let out = handoff::edit(&mut d.conn, "p", "w", &who, &e, &c, T0).unwrap().outcome;
                assert_eq!(matches!(out, Outcome::TooLong(_)), over, "{}: the edit is refused over the limit: {out:?}", tag(chars));
                // what fitting returns is accepted as it is
                let e = Edit { goal: field.is_none().then_some(fitted.goal.as_str()), add: Section::ALL.iter().flat_map(|s| fitted.add.of(*s).iter().map(move |t| (*s, t.as_str()))).collect(), remove: vec![], event_id: None };
                let out = handoff::edit(&mut d.conn, "p", "w", &who, &e, &c, T0 + 1).unwrap().outcome;
                assert!(!matches!(out, Outcome::TooLong(_)), "{}: what fitting returns is within the limits: {out:?}", tag(chars));
            }
        }
    }
}

/// The same fields with line feeds inside (never first or last, never twice in a row): the store turns each into a space before it counts, so the
/// summary's fitting must too, or the same text is cut at another place and stored as other words.
fn with_line_feeds(ch: &str, chars: usize) -> String {
    (0..chars).map(|i| if i % 7 == 3 && i != 0 && i != chars - 1 { "\n".to_string() } else { ch.to_string() }).collect()
}

#[test]
fn a_text_with_line_feeds_has_the_same_words_and_the_same_boundary_on_the_store_path_and_in_fitting() {
    for ch in ["a", "\u{D55C}", "\u{1F600}"] {
        for field in std::iter::once(None).chain(Section::ALL.map(Some)) {
            let limit = field.map_or(handoff::GOAL_CHARS, |s| s.limit().1);
            let name = field.map_or("goal", Section::name);
            for chars in [limit, limit + 1] {
                let tag = format!("{name} of {chars} {ch:?} with line feeds");
                let raw = with_line_feeds(ch, chars);
                assert!(raw.contains('\n') && raw.chars().count() == chars, "{tag}");
                let spaced = raw.replace('\n', " ");
                // the store path
                let mut d = db();
                let e = Edit { goal: field.is_none().then_some(raw.as_str()), add: field.map(|s| (s, raw.as_str())).into_iter().collect(), remove: vec![], event_id: None };
                let who = Who { actor: Actor::Agent, host: "codex", session: Some("s1") };
                let c = Ctx { token: None, language: None, retention_ms: 30 * 86_400_000 };
                let out = handoff::edit(&mut d.conn, "p", "w", &who, &e, &c, T0).unwrap();
                // the summary's fitting
                let mut a = answer(ch, None, 0);
                match field {
                    None => a.goal = raw.clone(),
                    Some(s) => a.add.of_mut(s).push(raw.clone()),
                }
                let (fitted, loss) = summarizer::fit(&a);
                let fitted_text = match field {
                    None => fitted.goal.clone(),
                    Some(s) => fitted.add.of(s).first().cloned().unwrap_or_default(),
                };
                if chars == limit {
                    // at the limit: both accept it, and keep the same words
                    let Outcome::Applied { .. } = out.outcome else { panic!("{tag}: the store refuses it: {:?}", out.outcome) };
                    let doc = out.doc.unwrap();
                    let stored = match field {
                        None => doc.goal.clone(),
                        Some(s) => doc.section(s).next().unwrap().text.clone(),
                    };
                    assert_eq!(stored, spaced, "{tag}: the store turns each line feed into a space");
                    assert_eq!(loss, summarizer::Loss::default(), "{tag}: fitting cuts nothing");
                    assert_eq!(fitted_text, stored, "{tag}: fitting keeps the words the store keeps");
                } else {
                    // one character over: the store refuses it and fitting cuts it to the limit, ending in an ellipsis, from the same words
                    assert!(matches!(out.outcome, Outcome::TooLong(_)), "{tag}: the store refuses it: {:?}", out.outcome);
                    assert_eq!(loss.cut.0, 1, "{tag}: fitting cuts it ({loss:?})");
                    assert_eq!(fitted_text.chars().count(), limit, "{tag}");
                    let head: String = spaced.chars().take(limit - 1).collect();
                    assert_eq!(fitted_text, format!("{head}\u{2026}"), "{tag}: the cut text is the spaced words");
                }
            }
        }
    }
}
