//! What the program mends in an answer of the summarizer, and when it asks the model once more (0086 spec 8): from the answer itself, the
//! document that its call showed, what the user typed, and the uncommitted files. Nothing here reads the database or calls anybody.
// reading: every name and note here is fixed; no word of an answer reaches a log line.

use super::{Answer, overlaps};
use crate::evidence;
use crate::handoff::Section;
use std::collections::HashSet;

/// The document of a call, as the input showed it.
#[derive(Debug, Clone, Default)]
pub(super) struct Doc {
    pub work: i64,
    /// Empty: none.
    pub goal: String,
    pub entries: Vec<(i64, Section, String)>,
}

/// What one call showed beside the document.
pub(super) struct Seen<'a> {
    /// None: no document, or an empty one.
    pub doc: Option<&'a Doc>,
    /// The ids of the listed works.
    pub listed: &'a [i64],
    /// The `User:` entries of the input, normalized as a quote is.
    pub users: &'a [String],
    /// The uncommitted files, when the input names all there are.
    pub uncommitted: Option<&'a [String]>,
    /// The input names an uncommitted file.
    pub dirty: bool,
    pub korean: bool,
    /// The answer is that of a language correction.
    pub corrected: bool,
    /// The characters of a text as it is stored.
    pub chars: &'a dyn Fn(&str) -> usize,
}

/// Why the model is asked once more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    NoRules,
    EndsAndNames,
    OtherGoal,
    StepLimit,
    EndsEmpty,
}

impl Reason {
    /// Its name in the log.
    pub fn name(self) -> &'static str {
        match self {
            Reason::NoRules => "no rules listed",
            Reason::EndsAndNames => "ends a goal and names another task",
            Reason::OtherGoal => "a goal of another task with the shown id",
            Reason::StepLimit => "a limit of a step without an entry",
            Reason::EndsEmpty => "ends with nothing though files are uncommitted",
        }
    }

    /// Its paragraph in the note of the second question, in the words that were measured.
    fn note(self) -> &'static str {
        match self {
            Reason::NoRules => "Your last answer listed nothing in _rules although the turns hold words that the user typed. Read every User: entry once more, from the first to the last, and list each thing that the user laid down there for how the work or its result must be, also one inside a request, with its state. Every one that holds gets its entry in agreed, with its conditions. When there is truly none, give the same answer again.",
            Reason::EndsAndNames => "Your last answer set goal_done to true and work to 0, which do not go together. When the turns at their end are on another task than the shown work, goal names that task, goal_done is false and work is 0. When they are on the shown work and it is finished, work is its id, goal_done is true and goal is empty.",
            Reason::OtherGoal => "Your last answer gave the shown work a goal that names something else. When the turns at their end are on another task, goal names it and work is 0, and no entry of the shown work is removed for that. When they carry the shown work on, work is its id, and goal is empty unless that work's goal itself was narrowed or reworded.",
            Reason::StepLimit => "Your last answer listed in _rules something that the user forbade while one step is being done, and has no entry for it. When that step is still to be done or going on, it needs its entry in agreed, with the step named in step. When the step is over, its state is turn and it needs none. When it is a thing to do and no limit on how the work is done, it is no rule and needs none either: then give the same answer again.",
            Reason::EndsEmpty => "Your last answer set goal_done to true and recorded nothing, although the git facts name files that are not committed. When something of the work is still to be done or said to come later, goal names the work, goal_done is false, and what was changed, what the user laid down and what is left get their entries. When the work is truly finished or given up, give the same answer again.",
        }
    }
}

/// The note of the second question.
pub(super) fn note(reasons: &[Reason]) -> String {
    reasons.iter().map(|r| r.note()).collect::<Vec<_>>().join("\n")
}

/// An answer after the checks.
pub(super) struct Settled {
    pub answer: Answer,
    /// The names of what was mended, one for each place.
    pub mended: Vec<&'static str>,
    pub ask: Vec<Reason>,
}

/// The letters, digits and "_" of a text, without case: what equal words and overlapping quotes are judged by.
fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric() || *c == '_').flat_map(char::to_lowercase).collect()
}

fn overlap(a: &str, b: &str) -> bool {
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && !b.is_empty() && overlaps(&a, &b)
}

/// Whether one of these words, or of these runs of words, stands in `text` (small letters) between two word borders.
fn has_word(text: &str, words: &[&str]) -> bool {
    let inside = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    words.iter().any(|w| text.match_indices(w).any(|(i, _)| !inside(text[..i].chars().next_back()) && !inside(text[i + w.len()..].chars().next())))
}

/// Whether `syllable` stands in `text` at the beginning of a Korean word, with what `after` says of the rest.
fn has_syllable(text: &str, syllable: &str, after: impl Fn(&str) -> bool) -> bool {
    text.match_indices(syllable).any(|(i, _)| !text[..i].chars().next_back().is_some_and(|c| ('가'..='힣').contains(&c)) && after(&text[i + syllable.len()..]))
}

/// "안" as a word of its own, or "못" at a word's beginning.
fn denies_ko(text: &str) -> bool {
    has_syllable(text, "안", |rest| rest.starts_with(char::is_whitespace)) || has_syllable(text, "못", |_| true)
}

/// Whether a text holds an exclusion or a negation (0086 spec 8.3.4).
fn excludes(s: &str) -> bool {
    const EN: [&str; 26] = [
        "not", "never", "no", "nobody", "nothing", "none", "without", "except", "unless", "instead", "rather than", "excluding", "exclude", "excludes", "skip", "leave out", "don't", "doesn't", "isn't", "aren't", "won't", "can't",
        "cannot", "mustn't", "nor", "neither",
    ];
    const KO: [&str; 15] = ["말고", "빼", "제외", "않", "안되", "없", "금지", "대신", "외에", "아닌", "아니", "마라", "마세요", "말아", "말 것"];
    let s = s.to_lowercase();
    has_word(&s, &EN) || KO.iter().any(|w| s.contains(w)) || s.contains("하지 마") || denies_ko(&s)
}

/// Whether a text forbids something.
fn forbids(s: &str) -> bool {
    const KO: [&str; 8] = ["말고", "금지", "마라", "마세요", "말아", "말 것", "지 마", "지 말"];
    let s = s.to_lowercase();
    has_word(&s, &["not", "never", "nobody", "don't", "mustn't", "can't", "cannot", "without"]) || KO.iter().any(|w| s.contains(w)) || denies_ko(&s)
}

/// The values that a quote gives as the pattern of others: "3-07처럼", "like 27:40". A value is numbers with a mark between them.
fn patterns(quote: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = quote[at..].find(|c: char| c.is_ascii_digit()).map(|i| at + i) {
        let digits = |from: usize| quote[from..].bytes().take_while(u8::is_ascii_digit).count();
        let (mut end, mut parts) = (i + digits(i), 1);
        while quote[end..].starts_with([':', '.', '/', '-']) && digits(end + 1) > 0 {
            (end, parts) = (end + 1 + digits(end + 1), parts + 1);
        }
        let (before, after) = (quote[..i].to_lowercase(), &quote[end..]);
        let led = before.ends_with(char::is_whitespace)
            && ["like", "such as", "e.g."].iter().any(|w| before.trim_end().strip_suffix(w).is_some_and(|b| !b.ends_with(|c: char| c.is_alphanumeric() || c == '_')));
        if parts > 1 && (led || after.starts_with("처럼") || after.strip_prefix(' ').unwrap_or(after).starts_with("같은 ")) {
            out.push(&quote[i..end]);
        }
        at = end;
    }
    out
}

/// The words of a goal: two characters or more, without the ones that say nothing.
fn words(s: &str) -> HashSet<String> {
    s.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.chars().count() > 1 && !["the", "for", "and", "step", "of", "to"].contains(w))
        .map(String::from)
        .collect()
}

/// An added entry with the user's words it was given; empty: none, as in every section but `agreed`.
type Entry = (String, String);

fn entries(a: &Answer, s: Section) -> Vec<Entry> {
    let mut quotes: Vec<Option<&(String, String)>> = if s == Section::Agreed { a.add.quotes.iter().map(Some).collect() } else { vec![] };
    let quote = |t: &String| quotes.iter_mut().find(|q| q.is_some_and(|q| q.1 == *t)).and_then(Option::take).map_or_else(String::new, |q| q.0.clone());
    let mut quote = quote;
    a.add.of(s).iter().map(|t| (quote(t), t.clone())).collect()
}

fn put(a: &mut Answer, s: Section, list: Vec<Entry>) {
    if s == Section::Agreed {
        a.add.quotes = list.iter().filter(|e| !e.0.is_empty()).cloned().collect();
    }
    *a.add.of_mut(s) = list.into_iter().map(|e| e.1).collect();
}

/// Mends `last`, an answer that does not skip. `before`: the answer before it in this run.
pub(super) fn settle(seen: &Seen, before: Option<&Answer>, last: &Answer) -> Settled {
    let (mut a, mut mended) = (last.clone(), Vec::new());
    let doc = seen.doc;
    let shown_goal = doc.map_or_else(String::new, |d| norm(&d.goal));
    // the section where the answer goes: the shown work's with its room, else an empty one
    let here = doc.filter(|d| a.work == d.work || !seen.listed.contains(&a.work) && (norm(&a.goal).is_empty() || norm(&a.goal) == shown_goal));
    // what the program adds must fit there: else an older entry would leave for it
    let fits = |a: &Answer, s: Section, extra: usize, items: usize| {
        let (max_items, max_chars) = s.limit();
        let held = here.iter().flat_map(|d| &d.entries).filter(|e| e.1 == s).map(|e| e.2.as_str());
        let (n, chars) = held.chain(a.add.of(s).iter().map(String::as_str)).fold((0, 0), |x, t| (x.0 + 1, x.1 + (seen.chars)(t)));
        n + items <= max_items && chars + extra <= max_chars
    };
    let stays = |a: &Answer, id: i64| !a.remove.contains(&id);
    // something that stays among the agreed entries, or in the shown document, holds the rule already
    let held = |a: &Answer, quote: &str| {
        entries(a, Section::Agreed).iter().any(|e| overlap(quote, &e.0) || overlap(quote, &e.1)) || doc.iter().flat_map(|d| &d.entries).any(|e| stays(a, e.0) && overlap(quote, &e.2))
    };
    let holds = |state: &str| state == "holds" || state.starts_with("step");

    // 1. what the answer before had for the same work and this one left out
    if let Some(before) = before.filter(|b| b.work == a.work) {
        let known: Vec<String> = doc.iter().flat_map(|d| &d.entries).map(|e| norm(&e.2)).collect();
        for (s, name) in [
            (Section::Open, "first answer: open"),
            (Section::Next, "first answer: next"),
            (Section::Changed, "first answer: changed"),
            (Section::Agreed, "first answer: agreed"),
            (Section::Tried, "first answer: tried"),
        ] {
            let old: Vec<Entry> = entries(before, s).into_iter().filter(|e| !known.contains(&norm(&e.1))).collect();
            if !old.is_empty() && a.add.of(s).is_empty() && fits(&a, s, old.iter().map(|e| (seen.chars)(&e.1)).sum(), old.len()) {
                put(&mut a, s, old);
                mended.push(name);
            }
        }
        for r in a.rules.clone().iter().filter(|r| !seen.corrected && holds(&r.state)) {
            if held(&a, &r.quote) {
                continue;
            }
            if let Some(e) = entries(before, Section::Agreed).into_iter().find(|e| !e.0.is_empty() && overlap(&r.quote, &e.0) && fits(&a, Section::Agreed, (seen.chars)(&e.1), 1)) {
                let mut all = entries(&a, Section::Agreed);
                all.push(e);
                put(&mut a, Section::Agreed, all);
                mended.push("first answer: a rule");
            }
        }
    }
    // 2. an entry whose own quote the answer lists as over
    let quotes = |of: &dyn Fn(&str) -> bool| a.rules.iter().filter(|r| of(&r.state)).map(|r| norm(&r.quote)).collect::<HashSet<_>>();
    let (over, going) = (quotes(&|s| s == "turn" || s == "replaced"), quotes(&|s| holds(s) || s == "listed"));
    let all = entries(&a, Section::Agreed);
    let kept: Vec<Entry> = all.iter().filter(|e| e.0.is_empty() || !over.contains(&norm(&e.0)) || going.contains(&norm(&e.0))).cloned().collect();
    if kept.len() < all.len() {
        put(&mut a, Section::Agreed, kept);
        mended.push("over but written");
    }
    // 3. an entry that lost the exclusion or the pattern of its quote: the user's words stand behind it, and nothing of it is taken away
    for i in 0..a.add.agreed.len() {
        let mut all = entries(&a, Section::Agreed);
        let (quote, text) = all[i].clone();
        let pattern = patterns(&quote).iter().any(|p| !text.contains(p));
        let words = evidence::normalize(&quote);
        // words that no entry of the user holds are the model's own, and are not put behind anything
        if !words.is_empty() && seen.users.iter().any(|u| u.contains(&words)) && (pattern || excludes(&quote) && !excludes(&text)) {
            let more = format!(" ({})", quote.split_whitespace().collect::<Vec<_>>().join(" "));
            // what the entry grows by as it is stored
            let grows = (seen.chars)(&format!("{text}{more}")).saturating_sub((seen.chars)(&text));
            if fits(&a, Section::Agreed, grows, 0) {
                all[i].1 += &more;
                put(&mut a, Section::Agreed, all);
                mended.push(if pattern { "pattern lost" } else { "exclusion lost" });
            }
        }
    }
    // 4. what git holds uncommitted and nothing names: at most five files, since more are hardly the work of these turns
    let files = seen.uncommitted.unwrap_or_default();
    let named = |f: &str| {
        let base = f.rsplit('/').next().unwrap_or(f);
        let entries = doc.iter().flat_map(|d| d.entries.iter().filter(|e| stays(&a, e.0) || a.work != d.work)).map(|e| e.2.as_str());
        a.add.changed.iter().map(String::as_str).chain(entries).any(|t| t.contains(f) || t.contains(base))
    };
    let free: Vec<&str> = files.iter().map(String::as_str).filter(|f| !named(f)).collect();
    let line = format!("{}: {}", if seen.korean { "커밋하지 않은 변경" } else { "Uncommitted changes" }, free.join(", "));
    if (1..=5).contains(&free.len()) && !a.goal_done && fits(&a, Section::Changed, (seen.chars)(&line), 1) {
        a.add.changed.push(line);
        mended.push("uncommitted");
    }

    // what only the model can say
    let mut ask = Vec::new();
    // a goal that is reached or given up may leave no rule
    if a.rules.is_empty() && !seen.users.is_empty() && !a.goal_done {
        ask.push(Reason::NoRules);
    }
    if a.goal_done && a.work == 0 && doc.is_some() {
        ask.push(Reason::EndsAndNames);
    }
    if let Some(d) = doc.filter(|d| a.work == d.work && !a.goal.is_empty()) {
        let (new, old) = (words(&a.goal), words(&d.goal));
        if 2 * new.intersection(&old).count() < new.len().min(old.len()) {
            ask.push(Reason::OtherGoal);
        }
    }
    if !a.goal_done && a.rules.iter().any(|r| r.state.starts_with("step") && forbids(&r.quote) && !held(&a, &r.quote)) {
        ask.push(Reason::StepLimit);
    }
    if doc.is_none() && a.goal_done && Section::ALL.iter().all(|s| a.add.of(*s).is_empty()) && seen.dirty {
        ask.push(Reason::EndsEmpty);
    }
    Settled { answer: a, mended, ask }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPLIT: &str = "split the bill by size, except that anyone over 70 pays half";

    fn doc() -> Doc {
        Doc { work: 2, goal: "List the plots".into(), entries: vec![(4, Section::Agreed, "Plot numbers follow the signs".into())] }
    }

    fn chars(t: &str) -> usize {
        t.chars().count()
    }

    fn users() -> Vec<String> {
        [SPLIT, "keep it dry, do not send texts yet", "방 번호는 3-07처럼 써"].map(evidence::normalize).to_vec()
    }

    fn files() -> Vec<String> {
        ["src/a.js", "src/b.js"].map(String::from).to_vec()
    }

    fn rules(a: &mut Answer, list: &[(&str, &str)]) {
        a.rules = list.iter().map(|(quote, state)| super::super::Rule { quote: quote.to_string(), state: state.to_string() }).collect();
    }

    fn agreed(a: &mut Answer, list: &[(&str, &str)]) {
        put(a, Section::Agreed, list.iter().map(|(q, t)| (q.to_string(), t.to_string())).collect());
    }

    fn answer(work: i64, goal: &str) -> Answer {
        let a = serde_json::json!({"_rules": [], "skip": false, "goal": goal, "goal_done": false, "work": work, "remove": [], "items": [], "conflicts": [],
            "add": {"changed": [], "agreed": [], "tried": [], "open": [], "next": []}});
        super::super::parse_answer(&a.to_string()).unwrap()
    }

    /// The checks of `last`, with the plot document shown, two uncommitted files and something typed.
    fn run(doc: Option<&Doc>, before: Option<&Answer>, last: &Answer) -> Settled {
        let files = files();
        settle(&Seen { doc, listed: &[8], users: &users(), uncommitted: Some(&files), dirty: true, korean: false, corrected: false, chars: &chars }, before, last)
    }

    #[test]
    fn an_entry_whose_quote_is_listed_as_over_goes_and_uncommitted_files_get_one() {
        let mut a = answer(0, "Split the bill");
        rules(&mut a, &[(SPLIT, "holds"), ("do not send texts yet", "turn")]);
        agreed(&mut a, &[("do not send texts yet", "Send no texts"), (SPLIT, "By size, but half over 70, not more")]);
        let s = run(Some(&doc()), None, &a);
        assert_eq!((s.answer.add.agreed.len(), s.answer.add.quotes.len(), s.mended), (1, 1, vec!["over but written", "uncommitted"]));
        assert_eq!((s.answer.add.changed, s.ask), (vec!["Uncommitted changes: src/a.js, src/b.js".to_string()], vec![]));
        // one that the answer lists as holding too stays
        rules(&mut a, &[("do not send texts yet", "turn"), ("do not send texts yet", "step: the tests")]);
        assert_eq!(run(Some(&doc()), None, &a).answer.add.agreed.len(), 2);
    }

    #[test]
    fn files_that_an_entry_names_or_that_are_too_many_or_not_all_known_get_none() {
        let mut a = answer(0, "Split the bill");
        rules(&mut a, &[("keep it dry", "holds")]);
        agreed(&mut a, &[("keep it dry", "Keep it dry")]);
        a.add.changed = vec!["a.js and src/b.js hold the split".into()];
        assert!(run(Some(&doc()), None, &a).mended.is_empty());
        a.add.changed.clear();
        let mut held = doc();
        held.entries.push((5, Section::Changed, "src/a.js and src/b.js list the plots".into()));
        assert!(run(Some(&held), None, &a).mended.is_empty(), "the document names them");
        a.goal_done = true;
        assert!(!run(None, None, &a).mended.contains(&"uncommitted"), "the goal ends");
        a.goal_done = false;
        let many: Vec<String> = (0..6).map(|i| format!("old/{i}.js")).collect();
        let typed = users();
        let seen = |u, korean| Seen { doc: None, listed: &[], users: &typed, uncommitted: u, dirty: true, korean, corrected: false, chars: &chars };
        assert!(settle(&seen(Some(&many), false), None, &a).mended.is_empty() && settle(&seen(None, false), None, &a).mended.is_empty());
        assert_eq!(settle(&seen(Some(&many[..5]), true), None, &a).answer.add.changed, ["커밋하지 않은 변경: old/0.js, old/1.js, old/2.js, old/3.js, old/4.js"]);
    }

    #[test]
    fn a_text_that_lost_the_exclusion_or_the_pattern_of_its_quote_gets_the_quote_while_there_is_room() {
        let mut a = answer(2, "");
        rules(&mut a, &[(SPLIT, "holds")]);
        agreed(&mut a, &[(SPLIT, "The bill is split by size")]);
        let s = run(Some(&doc()), None, &a);
        let whole = format!("The bill is split by size ({SPLIT})");
        assert_eq!((s.answer.add.agreed, s.answer.add.quotes), (vec![whole.clone()], vec![(SPLIT.to_string(), whole)]));
        let mut full = doc();
        full.entries.push((5, Section::Agreed, "x".repeat(520)));
        assert_eq!(run(Some(&full), None, &a).answer.add.agreed, ["The bill is split by size"], "no room in the shown work");
        a.work = 0;
        assert_eq!(run(Some(&full), None, &a).answer.add.agreed, ["The bill is split by size"], "0 without a goal is the shown work");
        agreed(&mut a, &[("nobody over 70 pays", "The bill is split by size")]);
        assert_eq!(run(Some(&doc()), None, &a).answer.add.agreed, ["The bill is split by size"], "words that the user never typed");
        agreed(&mut a, &[(SPLIT, "The bill is split by size")]);
        a.goal = "Split the bill".into();
        assert!(run(Some(&full), None, &a).mended.contains(&"exclusion lost"), "a new work has its own room");
        let quote = "방 번호는 3-07처럼 써";
        rules(&mut a, &[(quote, "holds")]);
        agreed(&mut a, &[(quote, "방 번호는 층-호로 쓴다")]);
        assert_eq!(run(None, None, &a).answer.add.agreed, ["방 번호는 층-호로 쓴다 (방 번호는 3-07처럼 써)"]);
        // room is that of the stored form, where a quote can be longer than it was typed
        let (typed, longer) = (users(), |t: &str| t.chars().count() + if t.contains("3-07") { 600 } else { 0 });
        let seen = Seen { doc: None, listed: &[], users: &typed, uncommitted: None, dirty: false, korean: true, corrected: false, chars: &longer };
        assert_eq!(settle(&seen, None, &a).answer.add.agreed, ["방 번호는 층-호로 쓴다"]);
        agreed(&mut a, &[(quote, "방 번호는 3-07 형식")]);
        assert!(!run(None, None, &a).mended.contains(&"pattern lost"), "the text has the value");
    }

    #[test]
    fn what_the_answer_before_had_for_the_same_work_comes_back() {
        let (mut one, mut two) = (answer(2, ""), answer(2, ""));
        rules(&mut two, &[(SPLIT, "holds")]);
        one.add.open = vec!["Plot numbers follow the signs".into()];
        one.add.tried = vec!["the small one".into()];
        agreed(&mut one, &[(SPLIT, "By size, half over 70, not more")]);
        agreed(&mut two, &[("keep it dry", "Keep it dry")]);
        let s = run(Some(&doc()), Some(&one), &two);
        assert_eq!(s.answer.add.tried, ["the small one"]);
        assert!(s.answer.add.open.is_empty(), "the document has it");
        assert_eq!((s.answer.add.agreed.len(), s.answer.add.agreed[1].as_str()), (2, "By size, half over 70, not more"));
        // not one that the second lists as over, of another work, or after a correction of the language
        let given = |one: &Answer, two: &Answer, corrected| {
            let doc = doc();
            settle(&Seen { doc: Some(&doc), listed: &[], users: &users(), uncommitted: None, dirty: false, korean: false, corrected, chars: &chars }, Some(one), two).mended.contains(&"first answer: a rule")
        };
        assert!(given(&one, &two, false) && !given(&one, &two, true));
        one.work = 0;
        assert!(!given(&one, &two, false), "0 as written is not the shown id");
        one.work = 2;
        rules(&mut two, &[(SPLIT, "turn")]);
        assert!(!given(&one, &two, false));
    }

    #[test]
    fn the_model_is_asked_for_what_only_it_can_say() {
        let doc = doc();
        let ask = |d: Option<&Doc>, a: &Answer| run(d, None, a).ask;
        let mut a = answer(0, "Split the bill");
        assert_eq!(ask(Some(&doc), &a), [Reason::NoRules]);
        a.goal_done = true;
        assert_eq!(ask(Some(&doc), &a), [Reason::EndsAndNames], "as written, not as the contract reads 0");
        let mut a = answer(2, "Split the bill");
        rules(&mut a, &[("keep it dry", "listed")]);
        assert_eq!(ask(Some(&doc), &a), [Reason::OtherGoal]);
        a.goal = "List all plots of the garden".into();
        assert_eq!(ask(Some(&doc), &a), [Reason::OtherGoal][..0]);
        assert_eq!(ask(Some(&Doc { goal: String::new(), ..doc.clone() }), &a), [], "a work without a goal takes any");
        rules(&mut a, &[("do not send texts yet", "step: the first tests")]);
        assert_eq!(ask(Some(&doc), &a), [Reason::StepLimit]);
        agreed(&mut a, &[("do not send texts yet", "the first tests: No texts")]);
        assert_eq!(ask(Some(&doc), &a), []);
        agreed(&mut a, &[]);
        rules(&mut a, &[("we'll type the totals in by hand from my notebook instead, another evening", "step")]);
        assert_eq!(ask(Some(&doc), &a), [], "a thing to do");
        let mut a = answer(0, "");
        rules(&mut a, &[(SPLIT, "holds")]);
        a.goal_done = true;
        assert_eq!(ask(None, &a), [Reason::EndsEmpty]);
        a.add.changed = vec!["The split".into()];
        assert_eq!(ask(None, &a), []);
        let quiet = answer(0, "Split the bill");
        assert_eq!(settle(&Seen { doc: None, listed: &[], users: &[], uncommitted: None, dirty: false, korean: false, corrected: false, chars: &chars }, None, &quiet).ask, []);
    }

    #[test]
    fn the_word_lists_tell_an_exclusion_an_order_not_to_and_a_pattern() {
        for s in [SPLIT, "Do NOT", "rather than red", "빨간색 말고", "아직 안 보낸다", "못 쓴다", "없이", "leave out names"] {
            assert!(excludes(s), "{s}");
        }
        for s in ["notable", "제안 내용", "잘못된 값", "a knot", "nothingness"] {
            assert!(!excludes(s), "{s}");
        }
        assert!(forbids("don't send") && forbids("보내지 마") && !forbids("by hand instead") && !forbids("except on Mondays"));
        let found: [(&str, &[&str]); 9] = [
            ("방 번호는 3-07처럼 층-호로", &["3-07"]),
            ("방번호3-07처럼", &["3-07"]),
            ("minutes and seconds, like 27:40, never", &["27:40"]),
            ("e.g. 1.2.3 and such as  4/5", &["1.2.3", "4/5"]),
            ("3-07 같은 꼴", &["3-07"]),
            ("two at number 12, node 16", &[]),
            ("I like 2 of them", &[]),
            ("방 번호 3-07", &[]),
            ("unlike 3-07", &[]),
        ];
        for (s, want) in found {
            assert_eq!(patterns(s), want, "{s}");
        }
    }
}
