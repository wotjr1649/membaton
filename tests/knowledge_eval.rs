//! E1 to E3 of the knowledge core (docs/specs/evaluation.md): the search fixture of `eval/knowledge/` and the 105 Korean records of
//! `eval/korean-records.json`, stored through the write path into one project and recalled through the function `memory_recall` calls, each
//! question with its rewrites. The marks fail the test; the question alone and the questions without an answer are only reported. Each is asked twice:
//! by a session of that project, and by one of another project whose user typed its name (0064).
mod common;

use common::*;
use membaton::core::Core;
use membaton::mcp::memory_recall_call;
use membaton::policy::{self, Intent, ItemInput, Origin, Outcome, Trust};
use membaton::scope::{Host, Session};
use membaton::settings::{Cap, Settings};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const SEED: u64 = 32;
/// recall@5 of the natural questions of both languages, of those in the other language, and of the identifiers.
const NATURAL: f64 = 0.90;
const CROSS: f64 = 0.85;
const IDENTIFIER: f64 = 0.98;
const P95_MS: f64 = 50.0;

struct Record {
    id: String,
    lang: String,
    kind: &'static str,
    title: String,
    body: String,
    words: String,
}

struct Question {
    id: String,
    class: String,
    text: String,
    rewrites: Vec<String>,
    gold: Vec<String>,
}

fn read(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("eval").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn lines(name: &str) -> Vec<Value> {
    read(&format!("knowledge/{name}")).lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_else(|| panic!("not a string: {v}")).to_string()
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().map(text).collect()).unwrap_or_default()
}

/// The 585 records with their search words. An ordinary agent write stores no `preference` and no `procedure`: they become `decision` and
/// `reference`, and a legacy checkpoint record a `fact`; the kind changes nothing in the index.
fn records() -> Vec<Record> {
    records_with(["a", "b", "c", "k"].iter().flat_map(|s| lines(&format!("keywords-{s}.jsonl"))).collect())
}

/// The records with these search words, one line to a record.
fn records_with(words: Vec<Value>) -> Vec<Record> {
    let words: HashMap<String, String> = words.iter().map(|v| (text(&v["id"]), text(&v["keywords"]))).collect();
    let record = |id: String, lang: String, kind: &str, title: String, body: String| {
        let kind = match kind {
            "preference" | "decision" => "decision",
            "procedure" | "reference" => "reference",
            "lesson" => "lesson",
            _ => "fact",
        };
        let words = words[&id].clone();
        Record { id, lang, kind, title, body, words }
    };
    let mut all: Vec<Record> = ["a", "b", "c"]
        .iter()
        .flat_map(|s| lines(&format!("records-{s}.jsonl")))
        .map(|v| record(text(&v["id"]), text(&v["lang"]), &text(&v["kind"]), text(&v["title"]), text(&v["body"])))
        .collect();
    let korean: Vec<Value> = serde_json::from_str(&read("korean-records.json")).unwrap();
    all.extend(korean.iter().map(|v| {
        let (kind, title, body) = if v["kind"] == "decision" {
            ("decision", text(&v["title"]), text(&v["body"]))
        } else {
            // the fields in this order, an empty list leaving an empty line
            let lines = |k: &str| texts(&v[k]).join("\n");
            let body = [lines("changed"), v["why"].as_str().unwrap_or("").to_string(), lines("verified"), lines("open"), lines("next")].join("\n");
            ("fact", text(&v["goal"]), body)
        };
        record(text(&v["id"]), "ko".into(), kind, title, body)
    }));
    assert_eq!(all.len(), 585);
    all
}

fn questions() -> Vec<Question> {
    let rewrites: HashMap<String, Vec<String>> = lines("rewrites.jsonl").iter().map(|v| (text(&v["qid"]), texts(&v["rewrites"]))).collect();
    let all: Vec<Question> = lines("queries.jsonl")
        .iter()
        .map(|v| {
            let id = text(&v["qid"]);
            Question { rewrites: rewrites[&id].clone(), id, class: text(&v["class"]), text: text(&v["text"]), gold: texts(&v["gold"]) }
        })
        .collect();
    assert_eq!(all.len(), 200);
    all
}

/// One project in an in-process core, and the session that asks. No daemon, no host and no Git are involved.
struct Bed {
    core: Core,
    ses: Session,
    /// memory id to record id, for the fixture's own records
    ids: HashMap<i64, String>,
    stored: usize,
    /// The session is one of another project, whose user typed the name of the one that holds the records.
    elsewhere: bool,
    dir: TempDir,
}

/// What the project of the records is called.
const NAME: &str = "fixture-box";

impl Bed {
    fn new(elsewhere: bool) -> Bed {
        let dir = TempDir::new("kEval");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let settings = Settings { decisions_per_project: Cap::Limit(1_000_000), ..Settings::default() };
        let core = Core::open(&home, "t".repeat(64), settings, loaded_git("git"), dir.path().join("user")).unwrap();
        let own = if elsewhere { "asks" } else { "p" };
        let tp = dir.path().join("eval.jsonl");
        if elsewhere {
            let said = json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": format!("look in {NAME}")}]}}});
            std::fs::write(&tp, format!("{}\n{said}\n", json!({"type": "session_meta", "payload": {"id": "eval", "originator": "codex-tui"}}))).unwrap();
            let c = core.conn();
            for (id, name) in [("p", NAME), ("asks", "asking")] {
                c.execute("INSERT INTO scope(id, kind, project_id, display_path, last_seen_ms) VALUES (?1, 'project', ?1, ?2, 0)", [id, &format!("D:/work/{name}/.git")]).unwrap();
            }
            c.execute(
                "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq, transcript_path) VALUES ('codex', 'eval', 'w', 'asks', '', 0, 0, 0, 0, ?1)",
                [tp.to_string_lossy()],
            )
            .unwrap();
        }
        let ses = Session {
            host: Host::Codex,
            session_id: "eval".into(),
            worktree_id: "w".into(),
            project_id: own.into(),
            cwd: String::new(),
            host_pid: None,
            host_ctime: None,
            started_ms: 0,
            last_seen_ms: 0,
            cursor_seq: 0,
            served_seq: 0,
            hook_seq: 0,
        };
        Bed { core, ses, ids: HashMap::new(), stored: 0, elsewhere, dir }
    }

    fn store(&mut self, r: &Record) {
        let git = gs("main", Some('a'));
        let o = Origin { project_id: "p", worktree_id: "w", host: "codex", session_id: Some("eval"), trust: Trust::Agent, git: &git, daemon_token: None, language: None };
        let d = ItemInput {
            kind: Some(r.kind),
            id: None,
            topic_key: None,
            title: &r.title,
            body: &r.body,
            words: Some(r.words.as_str()).filter(|w| !w.is_empty()),
            cites: &[],
            anchors: &[],
            evidence: None,
            expected_revision: None,
            event_id: None,
        };
        let intent = Intent { standing: None, expected_state: None, proof: None, observed: None };
        match policy::write_item(&mut self.core.conn(), &o, &d, &intent, &self.core.settings, policy::wall_ms()).unwrap() {
            Outcome::Written { id, .. } => {
                if !r.id.is_empty() {
                    self.ids.insert(id, r.id.clone());
                }
                self.stored += 1;
            }
            other => panic!("record {} not stored: {other:?}", r.id),
        }
    }

    /// Stores records without a sync per commit: only the seeding time depends on it.
    fn store_all(&mut self, records: &[Record]) {
        self.core.conn().pragma_update(None, "synchronous", "OFF").unwrap();
        records.iter().for_each(|r| self.store(r));
        self.core.conn().pragma_update(None, "synchronous", "NORMAL").unwrap();
    }

    /// The answer of `memory_recall` with the default limit of 5.
    fn recall(&self, q: &Question, rewrites: bool) -> Vec<Value> {
        let also: &[String] = if rewrites { &q.rewrites } else { &[] };
        let mut args = json!({"query": q.text, "also": also});
        if self.elsewhere {
            args["project"] = json!(NAME);
        }
        let answer = memory_recall_call(&self.core, &self.ses, serde_json::from_value(args).unwrap(), &policy::wall_ms).unwrap();
        let mut answer: Value = serde_json::from_str(&answer).unwrap();
        let entries = if self.elsewhere { answer["items"].take() } else { answer };
        serde_json::from_value(entries).unwrap()
    }

    /// Prints how long the check of the typed name takes on a transcript of about 50 MiB whose name stands in its first line. It has no mark.
    fn report_the_check(&self) {
        use std::io::Write;
        let tp = self.dir.path().join("eval.jsonl");
        let line = format!("{}\n", json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "AgentMessage", "content": [{"type": "text", "text": "words of the agent ".repeat(200)}]}}}));
        let mut f = std::io::BufWriter::new(std::fs::OpenOptions::new().append(true).open(&tp).unwrap());
        (0..50 * 1024 * 1024 / line.len()).for_each(|_| f.write_all(line.as_bytes()).unwrap());
        f.flush().unwrap();
        let mut ms: Vec<f64> = (0..10)
            .map(|_| {
                let t = Instant::now();
                assert!(matches!(membaton::elsewhere::reach(&self.core, &self.ses, NAME, &membaton::policy::wall_ms), Ok(Ok(_))));
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        println!("the check of the typed name on {} MiB: median {:.0} ms, max {:.0} ms", std::fs::metadata(&tp).unwrap().len() >> 20, ms[ms.len() / 2], ms[ms.len() - 1]);
    }

    /// Prints the measures and returns the marks missed.
    fn marks(&self, qs: &[Question]) -> Vec<String> {
        let mut missed = Vec::new();
        println!("{} items{}", self.stored, if self.elsewhere { " of another project" } else { "" });
        for (rewrites, arm) in [(true, "with rewrites"), (false, "question alone")] {
            // per question: the number of entries, and recall@5 as the share of its gold records among them
            let got: Vec<(&Question, usize, f64)> = qs
                .iter()
                .map(|q| {
                    let entries = self.recall(q, rewrites);
                    let ids: HashSet<&str> = entries.iter().filter_map(|e| self.ids.get(&e["id"].as_i64().unwrap()).map(String::as_str)).collect();
                    let share = q.gold.iter().filter(|g| ids.contains(g.as_str())).count() as f64 / q.gold.len().max(1) as f64;
                    (q, entries.len(), share)
                })
                .collect();
            for (name, classes, mark) in [
                ("natural, same language", &["natural_same"][..], None),
                ("natural, other language", &["natural_cross"][..], Some(CROSS)),
                ("natural, both", &["natural_same", "natural_cross"][..], Some(NATURAL)),
                ("identifier", &["identifier"][..], Some(IDENTIFIER)),
            ] {
                let of: Vec<_> = got.iter().filter(|g| classes.contains(&g.0.class.as_str())).collect();
                let mean = of.iter().map(|g| g.2).sum::<f64>() / of.len() as f64;
                let lost = of.iter().filter(|g| g.2 < 1.0).map(|g| g.0.id.as_str()).collect::<Vec<_>>().join(" ");
                println!("  {arm}: {name}: recall@5 {mean:.3} of {}; not whole: {lost}", of.len());
                if let Some(mark) = mark.filter(|m| rewrites && mean < *m) {
                    missed.push(format!("{name}: {mean:.3} below {mark} at {} items; {lost}", self.stored));
                }
            }
            let none: Vec<_> = got.iter().filter(|g| g.0.class == "none").collect();
            println!("  {arm}: no answer: {} of {} still get entries", none.iter().filter(|g| g.1 > 0).count(), none.len());
        }
        missed
    }
}

/// A fixed-seed generator (splitmix64), so every run makes the same further records.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

/// `n` further records from the fixture: the title of one record, one body sentence of each of two other records of its language, and the
/// words of the three, cut at a word end within the limit. No body holds the whole body of a record that answers a question; one may hold a part of
/// it, and is then counted as a miss when it takes the place of that record, so the marks are judged on the harder side.
fn further(records: &[Record], qs: &[Question], n: usize, rng: &mut Rng) -> Vec<Record> {
    let gold_ids: HashSet<&str> = qs.iter().flat_map(|q| q.gold.iter().map(String::as_str)).collect();
    let gold: Vec<&str> = records.iter().filter(|r| gold_ids.contains(r.id.as_str())).map(|r| r.body.trim()).collect();
    let sentences: Vec<Vec<&str>> = records
        .iter()
        .map(|r| r.body.split('\n').flat_map(|l| l.split_inclusive(". ")).map(str::trim).filter(|s| !s.is_empty() && !gold.contains(s)).collect())
        .collect();
    (0..n)
        .map(|_| {
            let t = rng.below(records.len());
            let mut taken = vec![t];
            while taken.len() < 3 {
                let k = rng.below(records.len());
                if !taken.contains(&k) && records[k].lang == records[t].lang && !sentences[k].is_empty() {
                    taken.push(k);
                }
            }
            let body = taken[1..].iter().map(|&k| sentences[k][rng.below(sentences[k].len())]).collect::<Vec<_>>().join(" ");
            assert!(gold.iter().all(|g| !body.contains(g)), "a further record holds a whole gold body: {body}");
            let mut words = taken.iter().map(|&k| records[k].words.as_str()).collect::<Vec<_>>().join(" ");
            if let Some((cut, c)) = words.char_indices().nth(160) {
                // a space just past the limit still ends a whole word
                let end = words[..cut + c.len_utf8()].rfind(' ').expect("more than one word");
                words.truncate(end);
            }
            Record { id: String::new(), lang: records[t].lang.clone(), kind: records[t].kind, title: records[t].title.clone(), body, words }
        })
        .collect()
}

/// E1 at T2 (0088 spec 5): the records with search words that the product's model wrote, asked by the fixture's questions and by those of
/// another vendor's model. `MEMBATON_E1` names the folder with `count-words.jsonl` and `count-questions.jsonl`.
#[test]
#[ignore = "judges a paid run: MEMBATON_E1=<folder> cargo test --test knowledge_eval -- --ignored --nocapture the_products_own_words"]
fn the_products_own_words_meet_the_marks_of_e1() {
    let dir = std::path::PathBuf::from(std::env::var_os("MEMBATON_E1").expect("MEMBATON_E1 names the folder of the run"));
    let run = |name: &str| -> Vec<Value> { std::fs::read_to_string(dir.join(name)).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect() };
    let new = || -> Vec<Question> {
        run("count-questions.jsonl")
            .iter()
            .map(|v| Question { id: text(&v["qid"]), class: text(&v["class"]), text: text(&v["text"]), rewrites: texts(&v["rewrites"]), gold: texts(&v["gold"]) })
            .collect()
    };
    let both = || questions().into_iter().chain(new()).collect::<Vec<_>>();
    let mut missed = Vec::new();
    for (whose, records, judged) in [("the fixture's words", records(), false), ("the product's words", records_with(run("count-words.jsonl")), true)] {
        let mut bed = Bed::new(false);
        bed.store_all(&records);
        for (name, qs, cross) in [("old and new questions", both(), true), ("new questions alone", new(), false)] {
            println!("== {whose}, {name}");
            // on the new ones alone only both languages together have a mark; the identifiers are reported
            let below = bed.marks(&qs);
            missed.extend(below.into_iter().filter(|m| judged && (m.starts_with("natural, both") || cross && m.starts_with("natural, other"))).map(|m| format!("{name}: {m}")));
        }
    }
    assert!(missed.is_empty(), "marks missed:\n{}", missed.join("\n"));
}

#[test]
fn the_fixture_meets_its_recall_marks_alone_and_among_4000_further_records() {
    meets_the_marks(false);
}

#[test]
fn the_fixture_in_another_project_meets_the_same_marks_once_its_name_was_typed() {
    meets_the_marks(true);
}

fn meets_the_marks(elsewhere: bool) {
    let (records, qs) = (records(), questions());
    let mut bed = Bed::new(elsewhere);
    bed.store_all(&records);
    let mut missed = bed.marks(&qs);
    bed.store_all(&further(&records, &qs, 4000, &mut Rng(SEED)));
    assert_eq!(bed.stored, 4585);
    missed.extend(bed.marks(&qs));
    assert!(missed.is_empty(), "marks missed:\n{}", missed.join("\n"));
}

/// One call per question with all its wordings and the labels of its entries. No item here has an anchor: anchor checks have their own budget of
/// 200 ms and lie outside the mark.
#[test]
#[ignore = "search latency, a release build on an idle machine: cargo test --release --test knowledge_eval -- --ignored"]
fn search_latency_with_10000_records_stays_within_its_mark() {
    if cfg!(debug_assertions) {
        panic!("the latency mark is judged in a release build");
    }
    // in another project the call reads the asking session's transcript too, here one of a few lines
    [false, true].into_iter().for_each(latency);
}

fn latency(elsewhere: bool) {
    let (records, qs) = (records(), questions());
    let mut bed = Bed::new(elsewhere);
    bed.store_all(&records);
    bed.store_all(&further(&records, &qs, 10_000 - records.len(), &mut Rng(SEED)));
    assert_eq!(bed.stored, 10_000);
    let mut ms: Vec<f64> = qs
        .iter()
        .map(|q| {
            let t = Instant::now();
            bed.recall(q, true);
            t.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    ms.sort_by(f64::total_cmp);
    let at = |p: usize| ms[(ms.len() * p).div_ceil(100) - 1];
    println!("elsewhere {elsewhere}: {} questions with their rewrites at {} items: p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms", ms.len(), bed.stored, at(50), at(95), at(100));
    assert!(at(95) <= P95_MS, "p95 {:.1} ms over {P95_MS} ms", at(95));
    if elsewhere {
        bed.report_the_check();
    }
}
