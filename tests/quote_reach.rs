//! The measurement of spec 0036 section 5: a release build answers a quote on a 256 MiB transcript within 5 s on an otherwise idle
//! machine. It is ignored and stands alone, since the other test binaries need a debug build. The transcript is synthetic. Run:
//! `cargo test --release --test quote_reach -- --ignored --nocapture`.
use membaton::evidence::{self, Bound, Proof};
use membaton::scope::Host;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const SIZE: usize = 256 * 1024 * 1024;

struct File(PathBuf);

impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn line(r: &Value) -> String {
    format!("{r}\n")
}

fn record(kind: &str, content: Value) -> Value {
    json!({"type": kind, "sessionId": "s1", "entrypoint": "cli", "message": {"role": kind, "content": content}})
}

#[test]
#[ignore = "a measurement: release build, idle machine"]
fn a_quote_on_a_256_mib_transcript_is_answered_within_5_s() {
    // the kinds a long session is mostly made of: tool calls and their results, the assistant's text, now and then a question
    // answered and the user's words
    let call = record("assistant", json!([{"type": "text", "text": "assistant words ".repeat(100)}, {"type": "tool_use", "id": "toolu_0", "name": "Read", "input": {"file_path": "x".repeat(200)}}]));
    let mut result = record("user", json!([{"type": "tool_result", "tool_use_id": "toolu_0", "content": "line of output\n".repeat(400)}]));
    result["toolUseResult"] = json!({"stdout": "line of output\n".repeat(400)});
    let questions = json!([{"question": "Which order?", "header": "Order", "multiSelect": false, "options": [{"label": "By name", "description": "d"}]}]);
    let asked = record("assistant", json!([{"type": "tool_use", "id": "toolu_1", "name": "AskUserQuestion", "input": {"questions": questions}}]));
    let mut answered = record("user", json!([{"type": "tool_result", "tool_use_id": "toolu_1", "content": "answered"}]));
    answered["toolUseResult"] = json!({"answers": {"Which order?": "By name"}});
    answered["permissionDecision"] = json!({"decision": "accept", "source": "user_temporary"});
    let block = [line(&call), line(&result)].concat().repeat(10) + &line(&record("user", json!("A later message of the user. ".repeat(20)))) + &line(&asked) + &line(&answered);

    let file = File(std::env::temp_dir().join(format!("membaton-quote-reach-{}.jsonl", std::process::id())));
    let mut f = std::io::BufWriter::new(std::fs::File::create(&file.0).unwrap());
    let first = line(&record("user", json!("Please keep the report order stable, always.")));
    f.write_all(first.as_bytes()).unwrap();
    let mut size = first.len();
    while size + block.len() <= SIZE {
        f.write_all(block.as_bytes()).unwrap();
        size += block.len();
    }
    f.into_inner().unwrap().sync_all().unwrap();

    for (quote, found) in [("keep the report order stable", true), ("words that were never typed", false)] {
        let bound = Bound { host: Host::Claude, session: "s1".into(), project: "p".into(), worktree: "w".into(), pid: None, ctime: None, path: file.0.to_string_lossy().into_owned(), cand: None };
        let start = Instant::now();
        let proof = evidence::verify(bound, quote, 2000, None);
        let took = start.elapsed();
        println!("found {found}: {} MiB in {took:?}", size >> 20);
        assert_eq!(matches!(proof, Proof::Verified(_)), found, "{proof:?}");
        assert!(took < Duration::from_secs(5), "found {found}: {took:?}");
    }
}
