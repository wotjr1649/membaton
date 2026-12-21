//! 0005 plan step L6, spec section 7 "Korean search": the committed fixtures (`eval/korean-*.json`, not edited after
//! the first measurement) stored through policy's write path (decisions) or seeded as the retired checkpoint rows that stay in the
//! database (0028; nothing writes a checkpoint any more, but old rows stay searchable); bigram search (what `memory_recall` runs) against an
//! instr baseline. The search measurement is #[ignore]d and runs with `--release`; it reports, it does not judge.
mod common;

use common::*;
use membaton::policy::{self, DecisionInput, Outcome, Trust};
use membaton::search::{self, Params};
use membaton::settings::{Cap, Settings};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Instant;

fn fixture(name: &str) -> Vec<Value> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("eval").join(name);
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// No limit evicts or refuses the synthetic copies.
fn settings() -> Settings {
    Settings { decisions_per_project: Cap::Limit(1_000_000), checkpoints_per_worktree: Cap::Limit(1_000_000), ..Settings::default() }
}

fn strs(v: &Value) -> Vec<&str> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

/// Stores one record (`suffix` varies a copy); None when the write path refuses it.
fn store(c: &mut Connection, r: &Value, suffix: &str) -> Option<i64> {
    let g = gs("main", Some('a'));
    let o = origin(Trust::Agent, "s1", &g);
    let s = |k: &str| r[k].as_str().unwrap_or("");
    let out = if s("kind") == "decision" {
        let topic = format!("{}{}", s("topic_key"), suffix.replace(' ', "-"));
        let body = format!("{}{suffix}", s("body"));
        let d = DecisionInput { topic_key: &topic, title: s("title"), body: &body, evidence: None, expected_revision: None, event_id: None };
        policy::write_decision(c, &o, &d, &settings(), T0).unwrap()
    } else {
        let goal = format!("{}{suffix}", s("goal"));
        // The seeded row has no verified list: its lines join the changed ones, so the indexed text keeps every word of the record.
        let ch: Vec<&str> = strs(&r["changed"]).into_iter().chain(strs(&r["verified"])).collect();
        let (op, ne) = (strs(&r["open"]), strs(&r["next"]));
        let l = Legacy { changed: &ch, why: s("why"), open: &op, next: &ne, ..Legacy::new("s1", &goal, &[]) };
        // Seeding cannot be refused (no write path, no cap), so a copy is always stored.
        return Some(l.seed(c, T0));
    };
    match out {
        Outcome::Written { id, .. } => Some(id),
        _ => None,
    }
}

/// Every record through the write path: record id to memory id.
fn store_all(c: &mut Connection) -> HashMap<String, i64> {
    fixture("korean-records.json")
        .iter()
        .map(|r| {
            let id = store(c, r, "").unwrap_or_else(|| panic!("record {} refused", r["id"]));
            (r["id"].as_str().unwrap().to_string(), id)
        })
        .collect()
}

#[test]
fn korean_records_store_without_redaction() {
    let mut d = db();
    assert_eq!(store_all(&mut d.conn).len(), 105);
    let n: i64 = d.conn.query_row("SELECT count(*) FROM memory WHERE instr(title || body || norm_text, '[REDACTED]') > 0", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "no Korean record is redacted");
}

fn bigram(c: &Connection, q: &str) -> Vec<i64> {
    search::search(c, q, &Params { project_id: "p", now_ms: T0, limit: 5 }).unwrap().iter().map(|h| h.id).collect()
}

/// reading: the instr baseline requires each normalized query word in `norm_text` (instr), newest seq first, limit 5.
fn instr(c: &Connection, q: &str) -> Vec<i64> {
    use rusqlite::types::Value as V;
    let words: Vec<String> = search::bigram::normalize(q).split_whitespace().map(String::from).collect();
    let cond: Vec<String> = (0..words.len()).map(|i| format!("instr(norm_text, ?{}) > 0", i + 2)).collect();
    let sql = format!(
        "SELECT id FROM memory WHERE project_id='p' AND state='active' AND expires_ms > ?1 AND {} ORDER BY seq DESC LIMIT 5",
        if cond.is_empty() { "0".into() } else { cond.join(" AND ") }
    );
    let mut args = vec![V::Integer(T0)];
    args.extend(words.into_iter().map(V::Text));
    let mut st = c.prepare(&sql).unwrap();
    st.query_map(rusqlite::params_from_iter(args), |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
#[ignore = "the Korean search measurement; run with --release"]
fn korean_search_evaluation() {
    let mut d = db();
    let ids = store_all(&mut d.conn);
    let back: HashMap<i64, &str> = ids.iter().map(|(k, v)| (*v, k.as_str())).collect();
    let queries = fixture("korean-queries.json");
    let rank = |hits: &[i64], want: i64| hits.iter().position(|&h| h == want).map(|i| i + 1);
    let (mut b_hit, mut i_hit, mut v_n, mut v_hit, mut b_shown, mut b_false, mut i_shown, mut i_false) = (0, 0, 0, 0, 0, 0, 0, 0);
    let mut report = Vec::new();
    for q in &queries {
        let text = q["q"].as_str().unwrap();
        let want = ids[q["topic"].as_str().unwrap()];
        let (b, i) = (bigram(&d.conn, text), instr(&d.conn, text));
        let (br, ir) = (rank(&b, want), rank(&i, want));
        b_hit += usize::from(br.is_some());
        i_hit += usize::from(ir.is_some());
        b_shown += b.len();
        b_false += b.len() - usize::from(br.is_some());
        i_shown += i.len();
        i_false += i.len() - usize::from(ir.is_some());
        if q["verb"] == true {
            v_n += 1;
            v_hit += usize::from(br.is_some());
        }
        report.push(json!({"query": text, "topic": q["topic"], "verb": q["verb"], "particle": q["particle"],
            "bigram_rank": br, "bigram_top5": b.iter().map(|h| back.get(h).copied().unwrap_or("?")).collect::<Vec<_>>(), "instr_rank": ir}));
    }
    let n = queries.len();
    let ratio = |a: usize, b: usize| if b == 0 { 0.0 } else { a as f64 / b as f64 };
    // latency: the set grown to 10,000 rows with varied copies of the records
    let records = fixture("korean-records.json");
    let mut total: i64 = d.conn.query_row("SELECT count(*) FROM memory", [], |r| r.get(0)).unwrap();
    let mut k = 0;
    let started = Instant::now();
    while total < 10_000 {
        k += 1;
        let before = total;
        for r in &records {
            if total >= 10_000 {
                break;
            }
            if store(&mut d.conn, r, &format!(" 사본 {k}")).is_some() {
                total += 1;
            }
        }
        assert!(total > before, "no copy was stored in pass {k}");
        eprintln!("pass {k}: {total} rows after {:?}", started.elapsed());
    }
    let mut ms: Vec<f64> = Vec::new();
    for q in &queries {
        let t = Instant::now();
        bigram(&d.conn, q["q"].as_str().unwrap());
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
        eprintln!("{:>9.1} ms  {}", ms[ms.len() - 1], q["q"]);
    }
    ms.sort_by(f64::total_cmp);
    let p95 = ms[(ms.len() * 95).div_ceil(100) - 1];
    let summary = json!({
        "queries": n, "verb_queries": v_n,
        "bigram_recall_at_5": ratio(b_hit, n), "bigram_verb_recall_at_5": ratio(v_hit, v_n),
        "bigram_false_match_rate": ratio(b_false, b_shown), "instr_recall_at_5": ratio(i_hit, n),
        "instr_false_match_rate": ratio(i_false, i_shown), "rows_for_latency": total, "bigram_p95_ms": p95,
        "release_build": !cfg!(debug_assertions),
    });
    println!("{summary:#}");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("eval");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("korean-search.json"), serde_json::to_string_pretty(&json!({"summary": summary, "queries": report})).unwrap()).unwrap();
}
