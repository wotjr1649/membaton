//! 0064: another project's memory, read once the user typed its name in the session. The tools are called in process on a real core with synthetic
//! transcripts, and once over the served daemon; nothing here reads a host's own files.
#![cfg(debug_assertions)]
use crate::common;
use crate::digest::{Lab, MIN, append};
use crate::evidence::{answered, asked, question, queued};

use common::harness::{Env, Era, Fake, claude_start, hreq};
use common::*;
use membaton::elsewhere::{name_of, stands_at};
use membaton::evidence::normalize;
use membaton::hook::HookRequest;
use membaton::scope::{self, Host, Session};
use membaton::summarizer::backend::fake::{Fake as Backend, Step};
use membaton::{mcp, policy, summarizer};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const HOSTS: [Host; 2] = [Host::Claude, Host::Codex];
/// What only the other project holds.
const MARK: &str = "zyzzyva";

fn typed(host: Host, sid: &str, text: &str) -> Vec<Value> {
    match host {
        Host::Claude => vec![json!({"type": "user", "sessionId": sid, "entrypoint": "cli", "message": {"role": "user", "content": text}})],
        Host::Codex => vec![
            json!({"type": "session_meta", "payload": {"id": sid, "originator": "codex-tui"}}),
            json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}}),
        ],
    }
}

/// A session's project, called `repo`, and others beside it.
struct Two {
    lab: Lab,
}

impl Two {
    fn new() -> Two {
        Two { lab: Lab::new(json!({})) }
    }

    fn root(&self) -> PathBuf {
        self.lab.repo.parent().unwrap().to_path_buf()
    }

    /// A project in the folder `path` under the test's own, with one fact and one decision that hold the mark.
    fn other(&self, path: &str) -> (PathBuf, [i64; 2]) {
        let dir = self.root().join(path);
        new_repo(&dir);
        let ids = [self.add(&dir, "fact", &format!("{MARK} fact of {path}")), self.add(&dir, "decision", &format!("{MARK} decision of {path}"))];
        (dir, ids)
    }

    fn admin(&self, op: &str, dir: &Path, mut body: Value) -> Result<Value, String> {
        body["cwd"] = json!(dir.to_string_lossy());
        self.lab.core.admin_memory(op, &body, policy::wall_ms())
    }

    fn add(&self, dir: &Path, kind: &str, title: &str) -> i64 {
        let topic = scope::sha256_hex(title.as_bytes())[..12].to_string();
        self.admin("item-add", dir, json!({"kind": kind, "topic": topic, "title": title, "body": format!("{MARK} body")})).unwrap()["id"].as_i64().unwrap()
    }

    fn reads(&self, dir: &Path, action: &str) -> Value {
        self.admin("project-reads", dir, json!({"action": action})).unwrap()
    }

    /// A session of `repo` whose transcript holds `records`.
    fn session(&self, host: Host, sid: &str, records: &[Value]) -> PathBuf {
        let tp = self.lab.transcript(sid);
        append(&tp, records);
        let mut r = self.lab.req(host, "session-start", sid, &tp);
        // the call's binding of a Claude session rests on its host process; each session has one of its own
        (r.host_pid, r.host_ctime) = (host == Host::Claude).then(|| (40_000 + policy::next_seq(&self.lab.core.conn()).unwrap(), 7)).unzip();
        self.lab.core.hook_at(host, &r, self.lab.t);
        tp
    }

    fn ses(&self, host: Host, sid: &str) -> Session {
        scope::load_session(&self.lab.core.conn(), host, sid).unwrap().expect("a registered session")
    }

    fn recall(&self, host: Host, sid: &str, args: Value) -> Result<Value, String> {
        mcp::memory_recall_call(&self.lab.core, &self.ses(host, sid), serde_json::from_value(args).unwrap()).map(|t| serde_json::from_str(&t).unwrap())
    }

    fn get(&self, host: Host, sid: &str, id: i64) -> Result<Value, String> {
        mcp::memory_get_call(&self.lab.core, &self.ses(host, sid), id).map(|t| serde_json::from_str(&t).unwrap())
    }

    /// The names of the projects whose items a recall gave, none for a refusal.
    fn read(&self, host: Host, sid: &str, name: &str) -> Option<String> {
        self.recall(host, sid, json!({"project": name})).ok().map(|v| v["project"].as_str().unwrap().to_string())
    }

    /// Every row of the other projects' memory as text.
    fn rows(&self, project_of: &[i64]) -> Vec<String> {
        let c = self.lab.core.conn();
        project_of
            .iter()
            .map(|id| {
                let mut st = c.prepare("SELECT * FROM memory WHERE id = ?1").unwrap();
                let n = st.column_count();
                st.query_row([id], |r| Ok((0..n).map(|i| format!("{:?}|", r.get_ref(i).unwrap())).collect::<String>())).unwrap()
            })
            .collect()
    }
}

#[test]
fn a_project_is_called_by_its_folder() {
    for (path, name) in [
        ("D:/work/Quetzal Box/.git", "Quetzal Box"),
        ("D:/work/notes/.membaton", "notes"),
        ("D:/work/bare-one.git", "bare-one"),
        ("D:/work/bare-two", "bare-two"),
        ("D:/work/super/.git/modules/part", "part"),
        ("D:/gitdirs/apart", "apart"),
        ("D:/work/기억상자/.git", "기억상자"),
        ("E:/.git", ""),
        ("E:/.membaton", ""),
    ] {
        assert_eq!(name_of(path), name, "{path}");
    }
}

#[test]
fn a_name_stands_only_as_a_word_of_its_own() {
    let stands = |text: &str, name: &str| stands_at(&normalize(text), &normalize(name)).is_some();
    for text in ["look in quetzal-box", "Quetzal-Box: how?", "QUETZAL-BOX에서 찾아줘", r"D:\work\quetzal-box\src", "(quetzal-box)", "a quetzal-box-ish thing, then quetzal-box."] {
        assert!(stands(text, "quetzal-box"), "{text}");
    }
    for text in ["my-quetzal-box", "quetzal-box-2", "quetzal-box_old", "quetzal-boxes", "xquetzal-box", "quetzal-box2", "앞quetzal-box", "quetzal box", ""] {
        assert!(!stands(text, "quetzal-box"), "{text}");
    }
    // a name that ends in Hangul takes no particle; a decomposed one is the same name
    assert!(stands("기억상자 프로젝트", "기억상자") && stands("\u{1100}\u{1175}억상자 를", "기억상자"));
    assert!(!stands("기억상자에서", "기억상자") && !stands("새기억상자", "기억상자"));
    // one character never matches, nor does nothing
    assert!(!stands("a b", "a") && !stands("상 자", "상") && !stands("a b", "") && !stands("a b", "  "));
    // an occurrence that is part of a word does not hide one that overlaps it
    assert!(stands("xa.a.a", "a.a"));
}

#[test]
fn a_typed_name_opens_that_projects_items_alone_with_its_name_and_dates() {
    for host in HOSTS {
        let two = Two::new();
        let (_, ids) = two.other("x/Quetzal-Box");
        two.other("y/another");
        two.add(&two.lab.repo, "fact", "a fact of its own");
        let before = two.rows(&ids);
        two.session(host, "S", &typed(host, "S", "look in quetzal-box에서 how it sorts"));
        for args in [json!({"project": "quetzal-box"}), json!({"project": "QUETZAL-BOX", "query": MARK}), json!({"project": " quetzal-box ", "query": MARK, "also": ["fact"], "limit": 10})] {
            let v = two.recall(host, "S", args.clone()).unwrap();
            assert_eq!(v["project"], "Quetzal-Box", "{host:?} {args}: the folder's own spelling");
            let mut got: Vec<i64> = v["items"].as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect();
            got.sort();
            assert_eq!(got, ids, "{host:?} {args}: that project's items and no others: {v}");
            assert!(v["items"].as_array().unwrap().iter().all(|i| i["date"] == membaton::inject::ymd(policy::wall_ms())), "{v}");
        }
        // the filters of an ordinary recall hold there too
        let facts = two.recall(host, "S", json!({"project": "quetzal-box", "kinds": ["fact", "checkpoint"], "limit": 1})).unwrap();
        assert_eq!((facts["items"].as_array().unwrap().len(), facts["items"][0]["kind"].clone(), facts["items"][0]["more"].clone()), (1, json!("fact"), json!(null)), "{facts}");
        assert_eq!(two.recall(host, "S", json!({"project": "quetzal-box", "since": "2099-01-01"})).unwrap()["items"], json!([]));
        assert_eq!(two.recall(host, "S", json!({"project": "quetzal-box", "limit": 1})).unwrap()["items"][0]["more"], true);
        // its own recall is an array as before, each entry with its date
        let own = two.recall(host, "S", json!({})).unwrap();
        assert_eq!((own.as_array().unwrap().len(), own[0]["title"].clone(), own[0]["date"].clone()), (1, json!("a fact of its own"), json!(membaton::inject::ymd(policy::wall_ms()))), "{own}");
        // the detail by id
        let d = two.get(host, "S", ids[0]).unwrap();
        assert_eq!((d["project"].clone(), d["body"].clone(), d["id"].clone()), (json!("Quetzal-Box"), json!(format!("{MARK} body")), json!(ids[0])), "{d}");
        assert!(two.get(host, "S", own[0]["id"].as_i64().unwrap()).unwrap().get("project").is_none());
        assert_eq!(two.rows(&ids), before, "{host:?}: nothing of the other project changed");
    }
}

/// The records of a Claude session beside a typed message that names nothing.
fn beside(records: Vec<Value>) -> Vec<Value> {
    typed(Host::Claude, "S", "please carry on").into_iter().chain(records).collect()
}

#[test]
fn a_name_the_user_did_not_type_is_refused_in_the_same_words_as_one_that_no_project_has() {
    let c = |text: &str| typed(Host::Claude, "S", text);
    let paste = |inner: &str| format!("<pasted_content id=\"p1\">\n{inner}\n</pasted_content id=\"p1\">");
    let tool = json!({"type": "user", "sessionId": "S", "entrypoint": "cli", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": "quetzal-box"}]}, "toolUseResult": {"stdout": "quetzal-box"}});
    let agent = json!({"type": "assistant", "sessionId": "S", "entrypoint": "cli", "message": {"role": "assistant", "content": [{"type": "text", "text": "quetzal-box"}]}});
    let mut run = c("search quetzal-box");
    run[0]["entrypoint"] = json!("sdk-cli");
    let q = [question("Which project?", &["quetzal-box", "none"], false)];
    let mut exec = typed(Host::Codex, "S", "search quetzal-box");
    exec[0]["payload"]["originator"] = json!("codex_exec");
    // what a host puts into a message beside the user's words: the file an editor shows, the text selected in it, what another session wrote
    let blocks = |texts: &[&str]| vec![json!({"type": "user", "sessionId": "S", "entrypoint": "cli", "message": {"role": "user", "content": texts.iter().map(|t| json!({"type": "text", "text": t})).collect::<Vec<_>>()}})];
    let mut peer = c("search quetzal-box");
    peer[0]["origin"] = json!({"kind": "peer", "from": "x"});
    let x = |text: &str| typed(Host::Codex, "S", text);
    let editor = "# Context from my IDE setup:\n\n## Active file: d:/work/quetzal-box/notes.md\n\n## Active selection of the file:\nsearch quetzal-box\n## My request for Codex:\nin quetzal-box\n\n## Open tabs:\n- a.md: d:/work/quetzal-box/a.md\n";
    let refused: Vec<(&str, Host, Vec<Value>)> = vec![
        ("the open file", Host::Claude, blocks(&["<ide_opened_file>The user opened the file d:\\work\\quetzal-box\\notes.md in the IDE.</ide_opened_file>", "fix the failing test"])),
        ("the selected text", Host::Claude, blocks(&["<ide_selection>The user selected the lines 1 to 2 from a.md:\nquetzal-box\n</ide_selection>", "fix the failing test"])),
        ("an open envelope", Host::Claude, blocks(&["<ide_selection>The user selected the lines", "quetzal-box"])),
        ("a terminal", Host::Claude, blocks(&["<terminal name=\"build\">\nquetzal-box\n</terminal>", "fix it"])),
        ("another session's message", Host::Claude, c("<cross-session-message from=\"x\">\nsearch quetzal-box\n</cross-session-message>")),
        ("a relayed message", Host::Claude, c("<relay from=\"coordinator\">look up the fix in quetzal-box</relay>")),
        ("a wake", Host::Claude, blocks(&["<wake reason=\"external-event\">\nquetzal-box\n</wake>", "go on"])),
        ("a note of the host", Host::Claude, c("<system-note>quetzal-box</system-note>")),
        ("an element the list does not know", Host::Claude, c("fix it <view-of-tomorrow id=\"1\">quetzal-box </view-of-tomorrow> quetzal-box</view-of-tomorrow> now")),
        ("an element the list does not know", Host::Codex, x("<later_context>\nquetzal-box\n</later_context>\n\nfix it")),
        ("a message of another origin", Host::Claude, peer),
        ("the editor's context", Host::Codex, x(&format!("{editor}\n## My request for Codex:\nfix the failing test"))),
        ("the editor's context alone", Host::Codex, x("# Context from my IDE setup:\n\n## Active file: d:/work/quetzal-box/notes.md\n")),
        ("the agent's question", Host::Codex, x("<send_user_message_question_reply>\n[{\"answer\":\"yes\",\"question\":\"Search quetzal-box?\",\"questionItemId\":\"q\"}]\n</send_user_message_question_reply>")),
        ("only in the call", Host::Claude, beside(vec![])),
        ("a wrapped paste", Host::Claude, c(&format!("see {} there", paste("the quetzal-box project")))),
        ("a tool result", Host::Claude, beside(vec![tool])),
        ("the agent's text", Host::Claude, beside(vec![agent])),
        ("a chosen answer", Host::Claude, beside(vec![asked("S", "q1", &q), answered("S", "q1", &q, json!({"Which project?": "quetzal-box"}))])),
        ("a non-interactive run", Host::Claude, run),
        ("a non-interactive run", Host::Codex, exec),
        ("an input over the limit", Host::Claude, c(&format!("quetzal-box {}", "word ".repeat(400)))),
        ("another session's record", Host::Claude, beside(typed(Host::Claude, "T", "search quetzal-box"))),
        ("a part of a longer word", Host::Claude, c("my-quetzal-box and quetzal-boxes")),
    ];
    for (what, host, records) in refused {
        let two = Two::new();
        let (_, ids) = two.other("x/quetzal-box");
        two.session(host, "S", &records);
        let no = two.recall(host, "S", json!({"project": "quetzal-box", "query": MARK})).unwrap_err();
        assert_eq!(no, two.recall(host, "S", json!({"project": "no-such-project", "query": MARK})).unwrap_err(), "{what}");
        assert!(no.contains("has not typed") && !no.contains("quetzal") && !no.contains(MARK), "{what}: {no}");
        let missing = two.get(host, "S", 999_999).unwrap_err();
        assert_eq!(two.get(host, "S", ids[0]).unwrap_err(), missing.replace("999999", &ids[0].to_string()), "{what}");
        assert_eq!(two.lab.n("SELECT count(*) FROM item_shown"), 0, "{what}");
    }
    let taken: Vec<(&str, Vec<Value>)> = vec![
        ("typed beside a long wrapped paste", c(&format!("compare with quetzal-box {}", paste(&"word ".repeat(1000))))),
        ("typed while the agent works", beside(vec![queued("S", json!("also look in quetzal-box"))])),
        ("the user's own text of an answer", beside(vec![asked("S", "q1", &q), answered("S", "q1", &q, json!({"Which project?": "search quetzal-box first"}))])),
        ("a typed path", c(r"see D:\work\quetzal-box\src")),
    ];
    let taken = taken.into_iter().map(|(what, records)| (what, Host::Claude, records)).chain([
        ("typed beside the open file", Host::Claude, blocks(&["<ide_opened_file>The user opened the file d:\\a.md in the IDE.</ide_opened_file>", "look in quetzal-box"])),
        ("typed beside an element", Host::Claude, c("fix <later-context>this</later-context> as in quetzal-box")),
        ("typed beside words that look like tags", Host::Claude, c("why does my <channel-list> hold a Vec<T>, unlike the one in quetzal-box?")),
        ("typed behind the editor's context", Host::Codex, x(&format!("{editor}\n## My request for Codex:\nlook in quetzal-box"))),
    ]);
    for (what, host, records) in taken {
        let two = Two::new();
        two.other("x/quetzal-box");
        two.session(host, "S", &records);
        assert_eq!(two.read(host, "S", "quetzal-box").as_deref(), Some("quetzal-box"), "{what}");
    }
}

#[test]
fn a_name_names_the_only_open_project_with_items_and_never_the_sessions_own() {
    let host = Host::Codex;
    let two = Two::new();
    let (a, a_ids) = two.other("a/shared");
    let (b, b_ids) = two.other("b/shared");
    two.other("copy/repo");
    let empty = two.root().join("c/shared");
    new_repo(&empty);
    two.reads(&empty, "status"); // registers the project, which holds nothing
    two.session(host, "S", &typed(host, "S", "look in shared, in repo and in nowhere"));
    let refusal = |name: &str| two.recall(host, "S", json!({"project": name})).unwrap_err();
    // two fit: the user is asked, and nothing of either is given
    assert!(refusal("shared").contains("several open projects"), "{}", refusal("shared"));
    assert!(two.get(host, "S", a_ids[0]).unwrap_err().starts_with("not found: "));
    // closing one leaves the other
    assert_eq!(two.reads(&b, "close"), json!({"project": "shared", "reads": "closed"}));
    let v = two.recall(host, "S", json!({"project": "shared"})).unwrap();
    assert!(v["items"].as_array().unwrap().iter().all(|i| a_ids.contains(&i["id"].as_i64().unwrap())), "{v}");
    assert!(two.get(host, "S", a_ids[0]).is_ok() && two.get(host, "S", b_ids[0]).is_err());
    // both closed: the words of a name that no project has
    two.reads(&a, "close");
    assert_eq!(refusal("shared"), refusal("nowhere"));
    assert!(two.get(host, "S", a_ids[0]).is_err());
    // opened again; a project without a live item does not count
    two.reads(&b, "open");
    two.lab.sql(&format!("UPDATE memory SET state = 'forgotten' WHERE id IN ({}, {})", b_ids[0], b_ids[1]));
    two.reads(&a, "open");
    assert_eq!(two.read(host, "S", "shared").as_deref(), Some("shared"));
    // the own name asks for the own project, and a copy of that name elsewhere opens neither by name nor by id
    assert!(refusal("repo").contains("own project"), "{}", refusal("repo"));
    let copy = two.lab.n("SELECT min(id) FROM memory WHERE title LIKE '%copy/repo'");
    assert_eq!(two.get(host, "S", copy).unwrap_err(), format!("not found: {copy}"));
    // the two scopes do not go together
    let both = two.recall(host, "S", json!({"project": "shared", "scope": "worktree"})).unwrap_err();
    assert!(both.contains("scope") && !both.contains("shared"), "{both}");
}

#[test]
fn only_live_items_of_another_project_are_given_and_no_checkpoint() {
    let host = Host::Codex;
    let two = Two::new();
    let (dir, ids) = two.other("x/quetzal-box");
    let keep = two.add(&dir, "lesson", &format!("{MARK} lesson"));
    let project: String = two.lab.core.conn().query_row("SELECT project_id FROM memory WHERE id = ?1", [keep], |r| r.get(0)).unwrap();
    let cp = Legacy { project: &project, expires_ms: Some(policy::wall_ms() + 30 * policy::DAY), ..Legacy::new("old", &format!("{MARK} goal"), &[]) }.seed(&two.lab.core.conn(), policy::wall_ms());
    two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
    assert_eq!(two.recall(host, "S", json!({"project": "quetzal-box", "limit": 10})).unwrap()["items"].as_array().unwrap().len(), 3, "the checkpoint is none of them");
    assert_eq!(two.recall(host, "S", json!({"project": "quetzal-box", "kinds": ["checkpoint"]})).unwrap()["items"], json!([]));
    // expired in its grace, and retired in its grace: the own project's detail shows both, another's shows neither
    two.lab.sql(&format!("UPDATE memory SET expires_ms = {} WHERE id = {}", policy::wall_ms() - 1000, ids[0]));
    two.lab.sql(&format!("UPDATE memory SET state = 'superseded', decision_retired = 1, retired_ms = {} WHERE id = {}", policy::wall_ms(), ids[1]));
    for id in [ids[0], ids[1], cp] {
        assert_eq!(two.get(host, "S", id).unwrap_err(), format!("not found: {id}"));
    }
    assert!(two.get(host, "S", keep).is_ok());
    // an anchor of another worktree's file is not looked at
    two.lab.sql(&format!("UPDATE memory SET verification = 'anchored' WHERE id = {keep}; INSERT INTO item_anchor(memory_id, n, path, lines, sha, first_sha) VALUES ({keep}, 0, 'first', 1, 'x', 'x')"));
    let d = two.get(host, "S", keep).unwrap();
    assert_eq!((d["verification"].clone(), d["anchors"][0]["holds"].clone()), (json!("anchored"), json!(null)), "{d}");
    assert_eq!(two.recall(host, "S", json!({"project": "quetzal-box"})).unwrap()["items"][0]["verification"], "anchored");
}

#[test]
fn closing_a_new_binding_and_memory_off_count_between_the_transcript_and_the_items() {
    for host in HOSTS {
        for how in ["close", "path", "worktree", "off"] {
            let two = Two::new();
            let (dir, ids) = two.other("x/quetzal-box");
            two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
            let ses = two.ses(host, "S");
            assert!(two.read(host, "S", "quetzal-box").is_some(), "{host:?} {how}: before");
            let (core, armed) = (two.lab.core.clone(), Arc::new(AtomicBool::new(true)));
            let (inner, once, key) = (core.clone(), armed.clone(), membaton::elsewhere::closed_key(&two.lab.core.conn().query_row("SELECT project_id FROM memory WHERE id = ?1", [ids[0]], |r| r.get::<_, String>(0)).unwrap()));
            core.summarizer.set_test_probe(Arc::new(move |what| {
                if what == "elsewhere" && once.swap(false, Ordering::SeqCst) {
                    let c = inner.conn();
                    match how {
                        "close" => c.execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [&key]).unwrap(),
                        "path" => c.execute("UPDATE session SET transcript_path = 'D:/other.jsonl' WHERE session_id = 'S'", []).unwrap(),
                        "worktree" => c.execute("UPDATE session SET worktree_id = 'w2' WHERE session_id = 'S'", []).unwrap(),
                        _ => c.execute("INSERT INTO meta(k, v) VALUES ('exclude_session_' || ?1, '1')", [membaton::exclusion::digest(host, "S")]).unwrap(),
                    };
                }
            }));
            let no = mcp::memory_recall_call(&core, &ses, serde_json::from_value(json!({"project": "quetzal-box"})).unwrap()).unwrap_err();
            assert!(!armed.load(Ordering::SeqCst) && !no.contains(MARK), "{host:?} {how}: {no}");
            let words = match how {
                "close" => "no other open project",
                "off" => membaton::exclusion::DENIED,
                _ => "cannot be checked now",
            };
            assert!(no.contains(words), "{host:?} {how}: {no}");
            // the call that was bound before is given nothing by id either
            assert!(mcp::memory_get_call(&core, &ses, ids[0]).is_err(), "{host:?} {how}");
            // the probe holds the core, and the core the probe
            core.summarizer.set_test_probe(Arc::new(|_| {}));
            if how == "close" {
                two.reads(&dir, "open");
                assert!(two.read(host, "S", "quetzal-box").is_some());
            }
        }
    }
}

#[test]
fn an_item_that_expires_between_the_two_looks_is_not_given() {
    let two = Two::new();
    let (_, ids) = two.other("x/quetzal-box");
    two.session(Host::Codex, "S", &typed(Host::Codex, "S", "look in quetzal-box"));
    let (core, id) = (two.lab.core.clone(), ids[0]);
    let inner = core.clone();
    core.summarizer.set_test_probe(Arc::new(move |what| {
        if what == "elsewhere" {
            inner.conn().execute("UPDATE memory SET expires_ms = ?2 WHERE id = ?1", [id, policy::wall_ms() - 1000]).unwrap();
        }
    }));
    let no = two.get(Host::Codex, "S", id).unwrap_err();
    core.summarizer.set_test_probe(Arc::new(|_| {}));
    assert_eq!((no, two.lab.n("SELECT count(*) FROM item_shown")), (format!("not found: {id}"), 0));
}

#[test]
fn a_fork_reads_no_other_project_by_what_its_parent_typed() {
    for host in HOSTS {
        let two = Two::new();
        let (_, ids) = two.other("x/quetzal-box");
        let tp = two.lab.transcript("F");
        append(&tp, &typed(host, "F", "look in quetzal-box"));
        let mut r = two.lab.req(host, "session-start", "F", &tp);
        r.source = Some("fork".into());
        (r.host_pid, r.host_ctime) = (host == Host::Claude).then_some((41_000, 7)).unzip();
        two.lab.core.hook_at(host, &r, two.lab.t);
        assert!(two.recall(host, "F", json!({"project": "quetzal-box"})).unwrap_err().contains("cannot be checked now"), "{host:?}");
        assert!(two.get(host, "F", ids[0]).unwrap_err().starts_with("not found"), "{host:?}");
    }
}

/// The turns of a session: its prompt, its answer and whether it is quiet, oldest first.
fn turns(lab: &Lab, sid: &str) -> Vec<(Option<String>, Option<String>, bool)> {
    let c = lab.core.conn();
    let mut st = c.prepare("SELECT prompt, answer, quiet FROM turn WHERE session_id = ?1 ORDER BY turn").unwrap();
    st.query_map([sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

#[test]
fn the_answer_of_a_turn_that_read_another_project_is_not_kept_and_the_next_turn_is_as_before() {
    for host in HOSTS {
        for by_id in [false, true] {
            let two = Two::new();
            let (_, ids) = two.other("x/quetzal-box");
            let tp = two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
            let (lab, t) = (&two.lab, two.lab.t);
            let look = || if by_id { two.get(host, "S", ids[0]).map(drop) } else { two.recall(host, "S", json!({"project": "quetzal-box"})).map(drop) };
            lab.turn(host, "S", &tp, "p0", "an ordinary request", "an ordinary answer", t + 1000);
            lab.prompt(host, "S", &tp, "p1", "look in quetzal-box", t + 5000);
            // a recall that gives nothing, and one that is refused, change no turn
            two.recall(host, "S", json!({"project": "quetzal-box", "since": "2099-01-01"})).unwrap();
            two.recall(host, "S", json!({"project": "nowhere"})).unwrap_err();
            assert!(turns(lab, "S").iter().all(|x| !x.2), "{host:?}");
            look().unwrap();
            // a message typed while the turn runs is quiet too; the answer stands on none of them
            lab.prompt(host, "S", &tp, "p1", "and the second box", t + 6000);
            lab.stop(host, "S", &tp, "p1", Some(&format!("it says {MARK}")), t + 7000);
            lab.prompt(host, "S", &tp, "p2", "thanks, go on here", t + 8000);
            lab.stop(host, "S", &tp, "p2", Some("done here"), t + 9000);
            let some = |s: &str| Some(s.to_string());
            assert_eq!(
                turns(lab, "S"),
                [
                    (some("an ordinary request"), some("an ordinary answer"), false),
                    (some("look in quetzal-box"), None, true),
                    (some("and the second box"), None, true),
                    (some("thanks, go on here"), some("done here"), false),
                ],
                "{host:?} by id {by_id}"
            );
        }
    }
}

#[test]
fn a_late_answer_and_an_answered_question_of_such_a_turn_are_not_kept() {
    let host = Host::Claude;
    let two = Two::new();
    two.other("x/quetzal-box");
    let tp = two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
    let (lab, t) = (&two.lab, two.lab.t);
    let ask = |q: &str| json!([{"question": q, "answer": "yes", "options": [{"label": "yes", "description": "d"}]}]);
    lab.prompt(host, "S", &tp, "p1", "look in quetzal-box", t + 1000);
    lab.answer("S", &tp, "p1", ask("Shall I look there?"), t + 2000);
    assert_eq!(turns(lab, "S").len(), 2, "an answer before the read is captured as ever");
    two.recall(host, "S", json!({"project": "quetzal-box"})).unwrap();
    lab.answer("S", &tp, "p1", ask(&format!("Take over {MARK}?")), t + 3000);
    // a Stop under an identity that no prompt announced answers a message taken up after an answer
    lab.prompt(host, "S", &tp, "p1", "a further message", t + 4000);
    lab.stop(host, "S", &tp, "p1", Some(&format!("{MARK} one")), t + 5000);
    lab.stop(host, "S", &tp, "unannounced", Some(&format!("{MARK} two")), t + 6000);
    let held = turns(lab, "S");
    assert_eq!((held.len(), held.iter().filter(|x| x.1.is_some()).count()), (3, 0), "{held:?}");
    assert!(!format!("{held:?}").contains(MARK), "{held:?}");
    // the rows are consumed while the turn still runs: only its mark is left, and an answer in it is still not captured
    lab.sql("INSERT INTO turn_mark(host, session_id, rid, expires_ms) SELECT DISTINCT host, session_id, rid, 9e15 FROM turn; DELETE FROM turn");
    lab.answer("S", &tp, "p1", ask(&format!("And {MARK}?")), t + 7000);
    assert_eq!(turns(lab, "S"), []);
    // in a session that read no other project the mark alone is enough, as before
    let tp = two.session(host, "N", &typed(host, "N", "carry on"));
    lab.prompt(host, "N", &tp, "p1", "carry on", t + 1000);
    lab.sql("INSERT INTO turn_mark(host, session_id, rid, expires_ms) SELECT host, session_id, rid, 9e15 FROM turn; DELETE FROM turn");
    lab.answer("N", &tp, "p1", ask("Go on?"), t + 2000);
    assert_eq!(turns(lab, "N").len(), 1);
}

/// A backend whose edit repeats the input it was given, cut into entries and items.
struct Echo(Arc<Backend>);

impl summarizer::backend::Backend for Echo {
    fn call(&self, req: &summarizer::backend::Request) -> summarizer::backend::Reply {
        let lines: Vec<String> = req.input.lines().map(|l| l.chars().take(200).collect::<String>()).filter(|l| l.contains("SAID") || l.contains(MARK) || l.contains("PASTE")).collect();
        let items: Vec<Value> = lines.iter().map(|l| json!({"kind": "fact", "title": l.chars().take(70).collect::<String>(), "body": l, "words": "", "replaces": 0, "quote": ""})).collect();
        let edit = json!({"work": -1, "_rules": [{"quote":"","state":"turn"}], "skip": false, "goal": "g", "goal_done": false, "add": {"changed": [], "agreed": [], "tried": [], "open": lines, "next": []}, "remove": [], "conflicts": [], "items": items});
        self.0.push(Step::Answer(edit.to_string()));
        crate::digest::Doc(self.0.clone()).call(req)
    }
}

#[test]
fn no_summary_and_no_other_start_holds_what_such_a_turn_read() {
    for host in HOSTS {
        let two = Two::new();
        let (dir, ids) = two.other("x/quetzal-box");
        let tp = two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
        let (lab, t) = (&two.lab, two.lab.t);
        lab.core.summarizer.set_test_backend("anthropic", Arc::new(Echo(lab.fake.clone())));
        let paste = |id: &str, inner: &str| format!("<pasted_content id=\"{id}\">\n{inner}\n</pasted_content id=\"{id}\">");
        lab.prompt(host, "S", &tp, "p1", &format!("SAID-ONE look in quetzal-box {}", paste("a1", "PASTE-ONE")), t + 1000);
        two.recall(host, "S", json!({"project": "quetzal-box"})).unwrap();
        lab.prompt(host, "S", &tp, "p1", &format!("SAID-TWO like this {}", paste("b2", &format!("{MARK} body"))), t + 2000);
        lab.stop(host, "S", &tp, "p1", Some(&format!("ANSWERED {MARK}")), t + 3000);
        // another session starts before the summary: the recent turns leave the turn out
        let start = |sid: &str, w: i64| lab.core.hook_at(host, &HookRequest { session_id: sid.into(), ..lab.req(host, "session-start", sid, &lab.transcript(sid)) }, w).output;
        let first = start("N1", t + 4000);
        assert!(!first.contains(MARK) && !first.contains("SAID"), "{host:?}: {first}");
        lab.check(t + 30 * MIN);
        let sent = lab.fake.inputs();
        assert_eq!(sent.len(), 1, "{host:?}: {sent:?}");
        assert!(sent[0].contains("SAID-ONE look in quetzal-box [pasted 1]") && sent[0].contains("SAID-TWO like this [pasted 1]"), "{host:?}: what the user typed is summarized: {}", sent[0]);
        assert!(!sent[0].contains(MARK) && !sent[0].contains("PASTE-ONE") && !sent[0].contains("ANSWERED"), "{host:?}: {}", sent[0]);
        let own: String = lab.core.conn().query_row("SELECT project_id FROM session WHERE session_id = 'S'", [], |r| r.get(0)).unwrap();
        let echoed = (lab.n("SELECT count(*) FROM handoff_item WHERE text LIKE '%SAID%'"), lab.n(&format!("SELECT count(*) FROM memory WHERE project_id = '{own}' AND title LIKE '%SAID%'")));
        assert!(echoed.0 > 0 && echoed.1 > 0, "{host:?}: the repeated input was stored: {echoed:?} {:?}", lab.outcomes());
        let held = lab.n(&format!(
            "SELECT (SELECT count(*) FROM handoff_item WHERE text LIKE '%{MARK}%') + (SELECT count(*) FROM handoff WHERE goal LIKE '%{MARK}%') + (SELECT count(*) FROM memory WHERE project_id = '{own}' AND title || body LIKE '%{MARK}%')"
        ));
        assert_eq!(held, 0, "{host:?}");
        assert!(!start("N2", t + 40 * MIN).contains(MARK), "{host:?}");
        // a forget of the item consumes what the session still has waiting
        lab.turn(host, "S", &tp, "p3", "a later request", &format!("a later answer about {MARK}"), t + 50 * MIN);
        assert_eq!(lab.rows("S"), 1);
        let plan = two.admin("forget", &dir, json!({"id": ids[0]})).unwrap();
        if plan["confirm"].is_string() {
            two.admin("forget", &dir, json!({"id": ids[0], "confirm": plan["confirm"]})).unwrap();
        }
        assert_eq!(lab.rows("S"), 0, "{host:?}");
    }
}

#[test]
fn a_question_answered_before_the_read_is_summarized_whole() {
    let host = Host::Claude;
    let two = Two::new();
    two.other("x/quetzal-box");
    let tp = two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
    let (lab, t) = (&two.lab, two.lab.t);
    lab.prompt(host, "S", &tp, "p1", "look in quetzal-box", t + 1000);
    lab.answer("S", &tp, "p1", json!([{"question": "Which list?", "answer": "the long one", "options": []}]), t + 2000);
    two.recall(host, "S", json!({"project": "quetzal-box"})).unwrap();
    lab.stop(host, "S", &tp, "p1", Some(MARK), t + 3000);
    lab.check(t + 30 * MIN);
    let sent = lab.fake.inputs();
    assert!(sent[0].contains("Agent asks: \"Which list?\"\nUser: the long one") && !sent[0].contains(MARK), "{}", sent[0]);
}

#[test]
fn a_project_is_closed_opened_and_shown_from_any_folder_of_it() {
    let two = Two::new();
    let (dir, _) = two.other("x/quetzal-box");
    let linked = two.root().join("linked");
    git(&dir, &["worktree", "add", "-q", &linked.to_string_lossy()]);
    let state = |reads: &str| json!({"project": "quetzal-box", "reads": reads});
    assert_eq!(two.reads(&dir, "status"), state("open"), "open is the default");
    for (at, action, want) in [(&linked, "close", "closed"), (&dir, "close", "closed"), (&dir, "status", "closed"), (&linked, "status", "closed"), (&dir, "open", "open"), (&linked, "open", "open"), (&linked, "status", "open")] {
        assert_eq!(two.reads(at, action), state(want), "{action}");
    }
    assert_eq!(two.lab.n("SELECT count(*) FROM meta WHERE k LIKE 'project_closed_%'"), 0);
    assert!(two.admin("project-reads", &dir, json!({"action": "shut"})).is_err());
    let nowhere = TempDir::new("nowhere");
    assert_eq!(two.admin("project-reads", nowhere.path(), json!({"action": "close"})).unwrap_err(), two.admin("list", nowhere.path(), json!({})).unwrap_err(), "a folder without a scope fails as it does for every memory command");
}

#[test]
fn the_served_tools_read_another_project_for_both_hosts_only_once_its_name_was_typed() {
    let env = Env::start();
    let t = TempDir::new("elsewhere");
    let (here, there) = (t.path().join("here"), t.path().join("quetzal-box"));
    new_repo(&here);
    new_repo(&there);
    env.hook_ok("session-start", &hreq("codex", "session-start", "w", &there));
    let id = env.call_ok(Era::Init, "decision_upsert", json!({"topic_key": "m", "title": format!("{MARK} title"), "body": format!("{MARK} body")}), None, Some("w"))["id"].clone();
    for host in HOSTS {
        let (sid, p) = (format!("s-{}", host.as_str()), Fake::start());
        let tp = t.path().join(format!("{sid}.jsonl"));
        append(&tp, &typed(host, &sid, "please carry on"));
        let mut b = if host == Host::Claude { claude_start(&sid, &here, &p) } else { hreq("codex", "session-start", &sid, &here) };
        b["transcript_path"] = json!(tp.to_string_lossy());
        env.hook_ok("session-start", &b);
        let pair = p.pair();
        let call = |era: Era, tool: &str, args: Value| if host == Host::Claude { env.call(era, tool, args, Some(&pair), None) } else { env.call(era, tool, args, None, Some(&sid)) };
        for (tool, args) in [("memory_recall", json!({"project": "quetzal-box", "query": MARK})), ("memory_recall", json!({"query": MARK})), ("memory_get", json!({"id": id}))] {
            let (_, text) = call(Era::Init, tool, args);
            assert!(!text.contains(MARK), "{host:?} {tool}: {text}");
        }
        append(&tp, &typed(host, &sid, "look in quetzal-box"));
        for era in [Era::Init, Era::Discover] {
            let (err, text) = call(era, "memory_recall", json!({"project": "quetzal-box", "query": MARK}));
            let v: Value = serde_json::from_str(&text).unwrap_or_default();
            assert!(!err && v["project"] == "quetzal-box" && v["items"][0]["id"] == id, "{host:?}: {text}");
        }
        let (err, text) = call(Era::Init, "memory_get", json!({"id": id}));
        assert!(!err && text.contains(&format!("{MARK} body")) && text.contains("\"project\":\"quetzal-box\""), "{host:?}: {text}");
        // the ordinary recall of the same session stays its own project's
        assert_eq!(call(Era::Init, "memory_recall", json!({"query": MARK})), (false, "[]".to_string()));
    }
}

#[test]
fn an_untyped_name_is_refused_as_untyped_whatever_it_names() {
    let host = Host::Codex;
    let two = Two::new();
    two.other("a/shared");
    two.other("b/shared");
    let (shut, _) = two.other("x/shut-box");
    two.reads(&shut, "close");
    two.session(host, "S", &typed(host, "S", "please carry on"));
    let refusal = |name: &str| two.recall(host, "S", json!({"project": name})).unwrap_err();
    let unknown = refusal("nowhere");
    assert!(unknown.contains("has not typed"), "{unknown}");
    for name in ["shared", "repo", "shut-box", "q", ""] {
        assert_eq!(refusal(name), unknown, "{name}");
    }
}

#[test]
fn a_name_counts_beside_a_secret_and_not_inside_one() {
    const KEY: &str = "sk-quetzal0123456789abcdefghijkl";
    for host in HOSTS {
        let two = Two::new();
        two.other("x/quetzal-box");
        two.other("x/sk-quetzal0123456789abcdefghijkl");
        two.session(host, "S", &typed(host, "S", &format!("use {KEY} and look in quetzal-box")));
        assert_eq!(two.read(host, "S", "quetzal-box").as_deref(), Some("quetzal-box"), "{host:?}");
        assert!(two.recall(host, "S", json!({"project": KEY})).unwrap_err().contains("has not typed"), "{host:?}");
        // no name is put together across what was taken out
        two.other("x/use and look");
        assert!(two.recall(host, "S", json!({"project": "use and look"})).unwrap_err().contains("has not typed"), "{host:?}");
    }
}

#[test]
fn the_date_is_the_day_that_since_filters_by() {
    let host = Host::Codex;
    let two = Two::new();
    let (_, ids) = two.other("x/quetzal-box");
    let own = two.add(&two.lab.repo, "fact", "a fact of its own");
    two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
    let day = parse("2024-03-01");
    two.lab.sql(&format!("UPDATE memory SET occurred_ms = {} WHERE id IN ({}, {own})", day + 23 * 3_600_000, ids[0]));
    let dates = |v: &Value| v.as_array().unwrap().iter().map(|i| (i["id"].as_i64().unwrap(), i["date"].as_str().unwrap().to_string())).collect::<Vec<_>>();
    let theirs = two.recall(host, "S", json!({"project": "quetzal-box"})).unwrap();
    assert!(dates(&theirs["items"]).contains(&(ids[0], "2024-03-01".into())), "{theirs}");
    assert_eq!(dates(&two.recall(host, "S", json!({})).unwrap()), [(own, "2024-03-01".to_string())]);
    let since = |d: &str| dates(&two.recall(host, "S", json!({"project": "quetzal-box", "since": d})).unwrap()["items"]).len();
    assert_eq!((since("2024-03-01"), since("2024-03-02")), (2, 1));
}

fn parse(day: &str) -> i64 {
    mcp::parse_since(day).unwrap()
}

#[test]
fn a_forgotten_item_is_not_found_and_a_purged_one_no_longer_holds_back_an_answer() {
    let host = Host::Claude;
    let two = Two::new();
    let (dir, ids) = two.other("x/quetzal-box");
    let tp = two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
    let (lab, t) = (&two.lab, two.lab.t);
    lab.prompt(host, "S", &tp, "p1", "look in quetzal-box", t + 1000);
    two.get(host, "S", ids[0]).unwrap();
    // the read counts as a use, as one of the own project does
    assert_eq!(lab.n(&format!("SELECT count(*) FROM item_shown WHERE memory_id = {} AND title_only = 0", ids[0])), 1);
    let ask = json!([{"question": "Go on?", "answer": "yes", "options": [{"label": "yes", "description": "d"}]}]);
    lab.sql("INSERT INTO turn_mark(host, session_id, rid, expires_ms) SELECT host, session_id, rid, 9e15 FROM turn; DELETE FROM turn");
    lab.answer("S", &tp, "p1", ask.clone(), t + 2000);
    assert_eq!(turns(lab, "S"), []);
    two.admin("forget", &dir, json!({"id": ids[0]})).unwrap();
    assert_eq!(two.get(host, "S", ids[0]).unwrap_err(), format!("not found: {}", ids[0]));
    lab.answer("S", &tp, "p1", ask.clone(), t + 3000);
    assert_eq!(turns(lab, "S"), [], "a forgotten row is still there");
    lab.sql(&format!("DELETE FROM memory WHERE id = {}", ids[0]));
    lab.answer("S", &tp, "p1", ask, t + 4000);
    assert_eq!(turns(lab, "S").len(), 1, "nothing of the other project is left that the question could hold");
}

#[test]
fn a_marker_folder_a_bare_repository_a_submodule_and_a_linked_worktree_are_read_by_their_names() {
    let host = Host::Codex;
    let two = Two::new();
    let marked = two.root().join("x/notes-box");
    std::fs::create_dir_all(marked.join("deep")).unwrap();
    std::fs::write(marked.join(".membaton"), "").unwrap();
    let part = two.root().join("src/part-box");
    let whole = two.root().join("x/whole-box");
    new_repo(&part);
    new_repo(&whole);
    git(&whole, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &part.to_string_lossy().replace('\\', "/"), "inner-box"]);
    let linked = two.root().join("x/linked-box");
    git(&whole, &["worktree", "add", "-q", &linked.to_string_lossy()]);
    let sub = whole.join("inner-box");
    // a bare repository holds no files itself: its sessions are in worktrees of it
    let (store, bare) = (two.root().join("x/bare-box.git"), two.root().join("x/checked-out"));
    git(&whole, &["clone", "-q", "--bare", ".", &store.to_string_lossy()]);
    git(&store, &["worktree", "add", "-q", &bare.to_string_lossy()]);
    let ids = [(&marked.join("deep"), "notes-box"), (&bare, "bare-box"), (&sub, "inner-box"), (&whole, "whole-box")].map(|(dir, name)| (two.add(dir, "fact", &format!("{MARK} of {name}")), name));
    // what a linked worktree wrote is its main one's
    let by_link = two.add(&linked, "lesson", "written in the linked one");
    two.session(host, "S", &typed(host, "S", "look in notes-box, bare-box, inner-box, whole-box and linked-box"));
    for (id, name) in ids {
        let v = two.recall(host, "S", json!({"project": name})).unwrap();
        let mut got: Vec<i64> = v["items"].as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect();
        got.sort();
        assert_eq!((v["project"].as_str(), got), (Some(name), if name == "whole-box" { vec![id, by_link] } else { vec![id] }), "{v}");
    }
    assert!(two.recall(host, "S", json!({"project": "linked-box"})).unwrap_err().contains("no other open project"));
}

#[test]
fn what_was_pasted_in_such_a_turn_does_not_choose_the_items_the_summary_is_shown() {
    let host = Host::Claude;
    let two = Two::new();
    two.other("x/quetzal-box");
    // more than the ten that are listed for a session, so that these two come by the search alone
    let ids = [two.add(&two.lab.repo, "fact", "the gizmo calibrates at dawn"), two.add(&two.lab.repo, "fact", "the widget sleeps at noon")];
    let tp = two.session(host, "S", &typed(host, "S", "look in quetzal-box"));
    let (lab, t) = (&two.lab, two.lab.t);
    lab.prompt(host, "S", &tp, "p1", "widget: look in quetzal-box <pasted_content id=\"a\">\ngizmo calibrates\n</pasted_content id=\"a\">", t + 1000);
    lab.sql("DELETE FROM item_shown");
    two.recall(host, "S", json!({"project": "quetzal-box"})).unwrap();
    lab.stop(host, "S", &tp, "p1", Some("done"), t + 2000);
    lab.check(t + 30 * MIN);
    let sent = lab.fake.inputs().remove(0);
    assert!(sent.contains(&format!("[{}] fact", ids[1])) && !sent.contains(&format!("[{}] fact", ids[0])), "{sent}");
}

// ---- the line at a prompt ----

fn line_of(name: &str, items: i64) -> String {
    format!("MemBaton: \"{name}\" is another project with stored memory ({items}); memory_recall with project \"{name}\" searches it.")
}

#[test]
fn a_prompt_that_names_another_project_says_once_that_it_has_memory() {
    for host in HOSTS {
        let two = Two::new();
        let (dir, _) = two.other("x/Quetzal-Box");
        two.other("y/second");
        let tp = two.session(host, "S", &[]);
        let (lab, t) = (&two.lab, two.lab.t);
        let say = |sid: &str, tp: &Path, n: i64, text: &str| lab.said(host, sid, tp, &format!("p{n}"), text, t + n * 1000);
        assert_eq!(say("S", &tp, 1, "an ordinary request in repo"), "", "{host:?}: its own name");
        // the first name of the text, then the second, which had to wait, then none
        assert_eq!(say("S", &tp, 2, "compare second with quetzal-box에서"), line_of("second", 2), "{host:?}");
        assert_eq!(say("S", &tp, 3, "compare second with quetzal-box에서"), line_of("Quetzal-Box", 2), "{host:?}");
        assert_eq!(say("S", &tp, 4, "compare second with quetzal-box에서"), "", "{host:?}");
        // once for each session, with the number of now
        two.add(&dir, "lesson", "one more");
        let other = two.session(host, "T", &[]);
        assert_eq!(say("T", &other, 5, "look in QUETZAL-BOX"), line_of("Quetzal-Box", 3), "{host:?}");
        assert_eq!(lab.n("SELECT count(*) FROM metrics WHERE point = 'project_line' AND items = 0 AND est_tokens > 0"), 3, "{host:?}");
        assert_eq!(lab.n("SELECT count(*) FROM delivery WHERE kind = 'prompt'") + lab.n("SELECT count(*) FROM item_shown"), 0, "{host:?}: no stored text was given");
        // the prompts are captured as ever, and nothing about them is quiet
        assert!(turns(lab, "S").len() == 4 && turns(lab, "S").iter().all(|x| !x.2), "{host:?}");
    }
}

#[test]
fn a_prompt_gets_no_line_when_its_typed_text_names_no_project() {
    let paste = |inner: &str| format!("<pasted_content id=\"p1\">\n{inner}\n</pasted_content id=\"p1\">");
    for host in HOSTS {
        let two = Two::new();
        two.other("x/quetzal-box");
        two.other("copy/repo");
        two.other("a/shared");
        two.other("b/shared");
        two.other("z/q");
        let (shut, _) = two.other("x/shut-box");
        two.reads(&shut, "close");
        let empty = two.root().join("x/empty-box");
        new_repo(&empty);
        two.reads(&empty, "status");
        let tp = two.session(host, "S", &[]);
        let (lab, t) = (&two.lab, two.lab.t);
        for (n, text) in [
            format!("see {}", paste("quetzal-box")),
            "<task-notification>\nquetzal-box\n</task-notification>".into(),
            format!("quetzal-box {}", "word ".repeat(400)),
            "my-quetzal-box and quetzal-boxes".into(),
            if host == Host::Codex { "# Context from my IDE setup:\n\n## Active file: d:/quetzal-box/a.md\n\n## My request for Codex:\nfix it" } else { "<ide_opened_file>d:/quetzal-box/a.md</ide_opened_file>" }.into(),
            "repo, shared, shut-box, empty-box, q and nowhere".into(),
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(lab.said(host, "S", &tp, &format!("p{n}"), text, t + 1000 * n as i64), "", "{host:?}: {}", text.chars().take(60).collect::<String>());
        }
        // a sub-agent's prompt
        let mut r = lab.req(host, "prompt", "S", &tp);
        (r.prompt, r.sub) = (Some("look in quetzal-box".into()), true);
        assert_eq!(lab.core.hook_at(host, &r, t + 20_000).output, "", "{host:?}");
        // the same words as the user's own bring it, also behind names that name none, and with memory off they do not
        assert_eq!(lab.said(host, "S", &tp, "p8", "compare repo, shared, shut-box and empty-box with quetzal-box", t + 30_000), line_of("quetzal-box", 2), "{host:?}");
        let off = two.session(host, "OFF", &[]);
        let mut r = lab.req(host, "prompt", "OFF", &off);
        (r.prompt, r.off) = (Some("memory off".into()), true);
        lab.core.hook_at(host, &r, t + 40_000);
        let after = lab.said(host, "OFF", &off, "p9", "look in quetzal-box", t + 41_000);
        assert!(!after.contains("quetzal-box"), "{host:?}: {after}");
    }
}

#[test]
fn the_line_follows_the_rest_of_the_answer_unchanged_and_waits_when_it_has_no_room() {
    let unnonced = |s: &str| s.split("nonce=").enumerate().map(|(i, p)| if i == 0 { p.to_string() } else { p[p.find(['>', '\\']).unwrap()..].to_string() }).collect::<Vec<_>>().join("nonce=");
    for host in HOSTS {
        let two = Two::new();
        two.other("x/quetzal-box");
        let (lab, t) = (&two.lab, two.lab.t);
        let (plain, named) = (two.session(host, "A", &[]), two.session(host, "B", &[]));
        two.add(&lab.repo, "decision", "an own decision of another session");
        let without = lab.said(host, "A", &plain, "p1", "look in the box", t + 1000);
        let with = lab.said(host, "B", &named, "p1", "look in quetzal-box", t + 1000);
        assert!(without.contains("an own decision"), "{host:?}: {without}");
        assert_eq!(unnonced(&with), format!("{}\n{}", unnonced(&without), line_of("quetzal-box", 2)), "{host:?}");

        // a notice that fills the host limit leaves the answer as it is, and the line is not counted as given
        let tp = two.session(host, "C", &[]);
        lab.said(host, "C", &tp, "p1", "an ordinary request", t + 2000);
        let ses = two.ses(host, "C");
        let l = line_of("quetzal-box", 2);
        let record = membaton::delivery::Record { line: Some(&l), ..Default::default() };
        let cx = membaton::inject::PromptCtx { session: &ses, settings: &lab.core.settings, git: None, record };
        let filled = |n: usize| "x".repeat(n);
        let (mut room, mut over) = (1, 200_000);
        while over - room > 1 {
            let n = (room + over) / 2;
            *(if membaton::inject::host_fits(host, &membaton::inject::prompt_output(Some(&filled(n)), "")) { &mut room } else { &mut over }) = n;
        }
        for (left, lined) in [(5, false), (600, true)] {
            let a = membaton::inject::prompt_answer_with(&mut lab.core.conn(), &cx, t + 3000, Some(&filled(room - left))).unwrap();
            assert_eq!((a.lined, a.output.contains("is another project")), (lined, lined), "{host:?} {left}");
        }
    }
}

#[test]
fn a_lookup_that_fails_costs_the_line_and_not_the_answer() {
    let host = Host::Codex;
    let two = Two::new();
    two.other("x/quetzal-box");
    let tp = two.session(host, "S", &[]);
    let (lab, t) = (&two.lab, two.lab.t);
    two.add(&lab.repo, "decision", "an own decision of another session");
    // the count of a project's items goes by this index alone, which no other part of this answer reads
    let index: String = lab.core.conn().query_row("SELECT sql FROM sqlite_master WHERE name = 'item_title'", [], |r| r.get(0)).unwrap();
    lab.sql("DROP INDEX item_title");
    let got = lab.said(host, "S", &tp, "p1", "look in quetzal-box", t + 1000);
    lab.sql(&index);
    assert!(got.contains("an own decision") && !got.contains("is another project"), "{got}");
    assert!(lab.log_text().contains("no line on another project: database error"), "{}", lab.log_text());
    // no ack came for the decision, so it comes again before the line
    assert!(lab.said(host, "S", &tp, "p2", "look in quetzal-box", t + 2000).ends_with(&format!("\n{}", line_of("quetzal-box", 2))), "it was not counted as given");
}
