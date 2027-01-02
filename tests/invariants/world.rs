//! The driver: the repositories, one daemon core, the sessions of the hosts and their transcripts. It runs the product and reports
//! what it did and what came back as facts; it judges nothing. The product's threads are stepped: a call runs on a thread of its
//! own and stops at a probe point or at a call of the summarizer until the driver lets it go on, so that events can run inside it.
use crate::common;
use common::{TempDir, new_repo, git, loaded_git};
use membaton::core::Core;
use membaton::hook::{HookRequest, HookResponse};
use membaton::scope::{self, Host, Session};
use membaton::summarizer::backend::{Answer, Backend, Failure, Reply, Request, Usage};
use membaton::{git as mgit, hookcli, settings, summarizer};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;

const TOKEN: &str = "5f1c0e9a7b3d2c4e6f8a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";
/// The clock of every sequence starts here.
pub const EPOCH: i64 = 1_800_000_000_000;

/// The folders of the projects, made once for the program. 0 is "alpha", 1 "beta", 2 a second folder called "beta".
///
/// They come twice. In `git` they are repositories and the first project has two worktrees. In `plain` they are folders with a
/// `.membaton` mark and the daemon has no git, which spares the processes that git costs: there the second folder of the first
/// project is a folder inside the first, in the same worktree.
pub struct Repos {
    _dir: TempDir,
    git: [PathBuf; 4],
    plain: [PathBuf; 4],
    template: PathBuf,
}

/// cwd -> project
pub const PROJECT_OF: [usize; 5] = [0, 0, 1, 2, 3];
/// Projects 3 and 4 are one folder: the mark's before it gets `git init`, git's after.
pub const NAMES: [&str; 5] = ["alpha", "beta", "beta", "grows", "grows"];
/// The folder that gets a repository during a sequence.
pub const GROWS: usize = 4;

pub fn repos() -> &'static Repos {
    static R: OnceLock<Repos> = OnceLock::new();
    R.get_or_init(|| {
        let dir = TempDir::new("inv");
        let root = dir.path().to_path_buf();
        let cwd = [root.join("alpha"), root.join("alpha-wt"), root.join("beta"), root.join("x").join("beta")];
        new_repo(&cwd[0]);
        git(&cwd[0], &["worktree", "add", "-b", "side", cwd[1].to_str().unwrap()]);
        new_repo(&cwd[2]);
        new_repo(&cwd[3]);
        let p = root.join("plain");
        let plain = [p.join("alpha"), p.join("alpha").join("sub"), p.join("beta"), p.join("x").join("beta")];
        for d in &plain {
            std::fs::create_dir_all(d).unwrap();
        }
        for d in [&plain[0], &plain[2], &plain[3]] {
            std::fs::write(d.join(".membaton"), "").unwrap();
        }
        let template = root.join("template");
        std::fs::create_dir_all(&template).unwrap();
        drop(open_core(&template, false));
        Repos { _dir: dir, git: cwd, plain, template }
    })
}

fn real_git() -> scope::Git {
    static G: OnceLock<PathBuf> = OnceLock::new();
    loaded_git(G.get_or_init(|| mgit::choose_git(mgit::registry_install_path().as_deref(), None).expect("git.exe")).clone())
}

fn open_core(home: &Path, git: bool) -> Core {
    let core = open(home, git);
    // nothing here survives a power loss: sparing the flushes is most of the time of a sequence
    core.conn().execute_batch("PRAGMA synchronous=OFF").unwrap();
    core
}

fn open(home: &Path, git: bool) -> Core {
    let s = settings::load(home, &|_| None).settings;
    // an empty path reads as no git
    let g = if git { real_git() } else { loaded_git("") };
    Core::open(home, TOKEN.into(), s, g, home.join("userhome")).unwrap()
}

pub enum Msg {
    Probe(String),
    /// A call of the summarizer: its input, and whether it is the check call.
    Call(String, bool),
}

pub enum Rep {
    Go,
    Answer(Result<String, Failure>),
    /// The process dies here.
    Die,
}

/// The thread that is stepped, where it says what it is at, and where it is told to go on.
type Wire = (ThreadId, Sender<Option<Msg>>, Arc<Mutex<Receiver<Rep>>>);

#[derive(Default)]
pub struct Port {
    wire: Mutex<Option<Wire>>,
}

impl Port {
    /// Only the thread of the stepped call stops; the events that run inside it pass through.
    fn ask(&self, m: Msg) -> Rep {
        let wire = self.wire.lock().unwrap().clone();
        match wire {
            Some((t, tx, rx)) if t == std::thread::current().id() => {
                tx.send(Some(m)).unwrap();
                let r = rx.lock().unwrap().recv().unwrap();
                if matches!(r, Rep::Die) {
                    std::panic::resume_unwind(Box::new("killed"));
                }
                r
            }
            _ => Rep::Go,
        }
    }
}

struct Scripted(Arc<Port>);

/// Runs `call` on a thread of its own and answers each stop with `on`. None: the call died where it was told to.
pub fn stepped<T: Send>(core: Arc<Core>, port: Arc<Port>, call: impl FnOnce(&Core) -> T + Send, mut on: impl FnMut(Msg) -> Rep) -> Option<T> {
    let (tx, rx) = channel::<Option<Msg>>();
    let (rtx, rrx) = channel::<Rep>();
    std::thread::scope(|s| {
        let end = tx.clone();
        let (p, rrx) = (port.clone(), Arc::new(Mutex::new(rrx)));
        let t = s.spawn(move || {
            struct Done(Sender<Option<Msg>>, Arc<Port>);
            impl Drop for Done {
                fn drop(&mut self) {
                    *self.1.wire.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let _ = self.0.send(None);
                }
            }
            *p.wire.lock().unwrap() = Some((std::thread::current().id(), tx, rrx));
            let _done = Done(end, p);
            call(&core)
        });
        while let Ok(Some(m)) = rx.recv() {
            // an event inside the call may step a call of its own
            let held = port.wire.lock().unwrap().take();
            let rep = on(m);
            *port.wire.lock().unwrap() = held;
            rtx.send(rep).unwrap();
        }
        t.join().ok()
    })
}

impl Backend for Scripted {
    fn call(&self, req: &Request) -> Reply {
        let check = req.schema["properties"].get("changes").is_some();
        let result = match self.0.ask(Msg::Call(req.input.to_string(), check)) {
            Rep::Answer(r) => r.map(|text| Answer { text, usage: Usage::default() }),
            _ => Err(Failure::Transient("no script".into())),
        };
        Reply { result, reached: true, quota: None }
    }
}

pub struct Ses {
    pub host: Host,
    pub id: String,
    pub cwd: usize,
    pub transcript: PathBuf,
    /// The number and the word of the prompt whose turn is open at the host.
    pub turn: Option<u32>,
    pub prompts: u32,
    /// The last hook answers, for the delivery check and the ack.
    pub block: Option<String>,
    pub ack: Option<(Option<i64>, Option<i64>)>,
    /// The host process that its hooks tell, with its creation time, and whether one ended.
    pub proc: Option<(common::harness::Fake, i64)>,
    pub ended: bool,
    /// The time of its last hook or transcript record: its last activity.
    pub last: std::cell::Cell<i64>,
    /// The hooks that registered it: an ack and an answer register nothing.
    pub registered: std::cell::Cell<u64>,
}

pub struct World {
    pub home: PathBuf,
    pub core: Arc<Core>,
    port: Arc<Port>,
    pub ses: Vec<Ses>,
    /// The wall clock that every call is given.
    pub w: i64,
    pub git: bool,
    pub grown: bool,
    /// Edits of the settings so far.
    edits: u64,
    /// After the core, which holds files in it.
    _dir: TempDir,
}

fn wire(core: &Arc<Core>, port: &Arc<Port>) {
    for b in settings::BACKENDS {
        core.summarizer.set_test_backend(b, Arc::new(Scripted(port.clone())));
    }
    let p = port.clone();
    core.summarizer.set_test_probe(Arc::new(move |what: &str| {
        p.ask(Msg::Probe(what.to_string()));
    }));
    core.summarizer.set_catch_up_wait(std::time::Duration::from_secs(60));
    // the hosts of this test have written their records when they say so
    core.summarizer.set_after_stop_wait(std::time::Duration::ZERO);
}

impl World {
    pub fn cwd(&self, n: usize) -> PathBuf {
        let r = repos();
        match n {
            GROWS => self.grows(),
            n if self.git => r.git[n].clone(),
            n => r.plain[n].clone(),
        }
    }

    pub fn grows(&self) -> PathBuf {
        self._dir.path().join("grows")
    }

    pub fn project_of(&self, cwd: usize) -> usize {
        if cwd == GROWS && self.grown { 4 } else { PROJECT_OF[cwd] }
    }

    /// The worktree of a folder, as the folder that stands for it.
    pub fn worktree(&self, cwd: usize) -> usize {
        if !self.git && cwd == 1 { 0 } else { cwd }
    }

    pub fn new(git: bool) -> World {
        let r = repos();
        let dir = TempDir::new("seq");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        for f in std::fs::read_dir(&r.template).unwrap().flatten() {
            if f.file_type().unwrap().is_file() {
                std::fs::copy(f.path(), home.join(f.file_name())).unwrap();
            }
        }
        Self::in_dir(dir, home, git)
    }

    fn in_dir(dir: TempDir, home: PathBuf, git: bool) -> World {
        std::fs::write(home.join("settings.json"), json!({"summarizer": {"backends": ["anthropic"]}}).to_string()).unwrap();
        let core = open_core(&home, git).shared();
        let port = Arc::new(Port::default());
        wire(&core, &port);
        let ses = [(Host::Claude, 0), (Host::Codex, 1), (Host::Claude, 2), (Host::Codex, 3)]
            .iter()
            .enumerate()
            .map(|(i, &(host, cwd))| {
                let transcript = dir.path().join(format!("s{i}.jsonl"));
                Ses { host, id: format!("s{i}"), cwd, transcript, turn: None, prompts: 0, block: None, ack: None, proc: None, ended: false, last: std::cell::Cell::new(EPOCH), registered: Default::default() }
            })
            .collect();
        World { home, _dir: dir, core, port, ses, w: EPOCH, git, grown: false, edits: 0 }
    }

    /// The daemon stops and starts again.
    pub fn restart(&mut self) {
        let fresh = open_core(&self.home, self.git).shared();
        wire(&fresh, &self.port);
        self.core = fresh;
        summarizer::at_start(&self.core).unwrap();
        summarizer::restart_reads_at(&self.core, self.w).unwrap();
    }

    pub fn wires(&self) -> (Arc<Core>, Arc<Port>) {
        (self.core.clone(), self.port.clone())
    }

    pub fn req(&self, s: usize, event: &str) -> HookRequest {
        let x = &self.ses[s];
        let cwd = self.cwd(x.cwd).to_string_lossy().into_owned();
        let mut r = HookRequest {
            host: x.host.as_str().into(),
            event: event.into(),
            session_id: x.id.clone(),
            claude_project_dir: (x.host == Host::Claude).then(|| cwd.clone()),
            cwd,
            transcript_path: Some(x.transcript.to_string_lossy().into_owned()),
            source: (event == "session-start").then(|| "startup".into()),
            ..Default::default()
        };
        if let Some((p, ctime)) = &x.proc {
            (r.host_pid, r.host_ctime) = (Some(p.pid()), Some(*ctime));
        }
        r
    }

    pub fn hook(&self, s: usize, r: &HookRequest) -> HookResponse {
        // an ack is the hook's own receipt: it registers nothing and is no activity of the session
        if r.event != "ack" {
            self.touch(s);
            if r.event != "answer" {
                self.ses[s].registered.set(self.ses[s].registered.get() + 1);
            }
        }
        self.core.hook_at(self.ses[s].host, r, self.w)
    }

    pub fn touch(&self, s: usize) {
        self.ses[s].last.set(self.w);
    }

    /// A child process that stands for the session's host.
    pub fn start_host(&mut self, s: usize) {
        let p = common::harness::Fake::start();
        let ctime = p.ctime();
        self.ses[s].proc = Some((p, ctime));
    }

    pub fn db(&self) -> PathBuf {
        self.home.join("membaton.db")
    }

    /// The numbers of every work.
    pub fn works(&self) -> Vec<i64> {
        let conn = self.core.conn();
        let mut st = conn.prepare("SELECT id FROM handoff ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    pub fn work_of(&self, host: Host, sid: &str) -> Option<i64> {
        self.core.conn().query_row("SELECT work_id FROM session WHERE host=?1 AND session_id=?2", (host.as_str(), sid), |r| r.get(0)).ok().flatten()
    }

    pub fn rid(&self, s: usize, n: u32) -> Option<String> {
        let x = &self.ses[s];
        let id = format!("{}-{n}", x.id);
        let v = if x.host == Host::Claude { json!({"prompt_id": id}) } else { json!({"turn_id": id}) };
        hookcli::request_digest(x.host, &v)
    }

    pub fn session(&self, s: usize) -> Option<Session> {
        scope::load_session(&self.core.conn(), self.ses[s].host, &self.ses[s].id).unwrap()
    }

    /// Appends records to a transcript; its file time follows the driver's clock.
    pub fn record(&self, s: usize, records: &[Value]) {
        let x = &self.ses[s];
        let fresh = !x.transcript.exists();
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&x.transcript).unwrap();
        if fresh && x.host == Host::Codex {
            writeln!(f, "{}", json!({"type": "session_meta", "payload": {"id": x.id, "originator": "codex-tui"}})).unwrap();
        }
        for r in records {
            writeln!(f, "{r}").unwrap();
        }
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(self.w as u64)).unwrap();
        self.touch(s);
    }

    pub fn typed(&self, s: usize, text: &str) {
        let x = &self.ses[s];
        let r = match x.host {
            Host::Claude => json!({"type": "user", "sessionId": x.id, "entrypoint": "cli", "message": {"role": "user", "content": text}}),
            Host::Codex => json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}}),
        };
        self.record(s, &[r]);
    }

    pub fn said(&self, s: usize, text: &str) {
        let r = match self.ses[s].host {
            Host::Claude => vec![json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}), json!({"type": "system", "subtype": "turn_duration"})],
            Host::Codex => vec![json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "AgentMessage", "content": [{"type": "Text", "text": text}], "phase": "final"}}}), json!({"type": "event_msg", "payload": {"type": "task_complete"}})],
        };
        self.record(s, &r);
    }

    /// A record of a turn that goes on: nothing in it ends the turn.
    pub fn working(&self, s: usize) {
        let r = match self.ses[s].host {
            Host::Claude => json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "still at work"}]}}),
            Host::Codex => json!({"type": "event_msg", "payload": {"type": "item_completed", "item": {"type": "AgentMessage", "content": [{"type": "Text", "text": "still at work"}], "phase": "commentary"}}}),
        };
        self.record(s, &[r]);
    }

    /// The host records the injected block, as it does when the hook's output reached it.
    pub fn delivered(&self, s: usize, text: &str) {
        let r = match self.ses[s].host {
            Host::Claude => json!({"type": "attachment", "attachment": {"type": "hook_additional_context", "hookEvent": "SessionStart", "content": [text]}}),
            Host::Codex => json!({"type": "response_item", "payload": {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": text}], "internal_chat_message_metadata_passthrough": {"content_item_metadata": [{"provenance": {"hook": true}}]}}}),
        };
        self.record(s, &[r]);
    }

    pub fn write_settings(&mut self, backends: bool) {
        let p = self.home.join("settings.json");
        let list: &[&str] = if backends { &["anthropic"] } else { &[] };
        std::fs::write(&p, json!({"summarizer": {"backends": list}}).to_string()).unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        // the file is read again when its time is another, and the driver's clock can stand still between two edits
        self.edits += 1;
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(self.w as u64 + self.edits)).unwrap();
    }

    /// An operation of the command line in the folder of `cwd`.
    pub fn admin(&self, op: &str, cwd: usize, mut body: Value) -> Result<Value, String> {
        body["cwd"] = json!(self.cwd(cwd).to_string_lossy());
        self.core.admin_memory(op, &body, self.w)
    }
}
