//! The `codex` summarizer backend (spec section 16): MemBaton's own Codex home with the login link and
//! the one-model catalog, and one `codex app-server` process per call, spoken to over stdio JSON-RPC
//! (one message per line) in the order plan check S1a ran.
// reading: MemBaton never opens the link target: the CLI tests it with GetFileAttributesW, and both sides
// read the link itself only with symlink_metadata and read_link, which do not follow it.

use super::backend::{self, Answer, Backend, Failure, Reply, Request, Usage};
use crate::core::Core;
use crate::settings::SummarizerSettings;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

// The setup-error causes of this backend (a fixed set of texts).
pub const LINK: &str = "the Codex login link is missing or changed";
pub const NO_EXE: &str = "the Codex executable is missing";
pub const STORE: &str = "Codex keeps its login outside auth.json (cli_auth_credentials_store is not file)";
pub const NO_MODEL: &str = "the model is missing from Codex's model cache";
pub const NO_EFFORT: &str = "the effort is not advertised for the model in Codex's model cache";
pub const PAIR: &str = "the call's model and effort differ from the pair the catalog was checked for";
pub const REFUSED: &str = "Codex refused the summarizer's settings or model catalog";
pub const TURN_REFUSED: &str = "Codex refused the turn's model, effort or output schema";
pub const INSTRUCTIONS: &str = "Codex loaded an instruction source MemBaton does not allow";
pub const MCP: &str = "Codex left an MCP server on";
pub const CATALOG: &str = "Codex uses another model catalog than MemBaton's";
pub const TOOL: &str = "Codex produced a tool item MemBaton does not allow";
pub const LOGIN: &str = "Codex rejected the login";
pub const SPEND: &str = "the Codex account reached its spend limit";

/// The reason inside Codex's refusal of an isolated `thread/start` where managed hooks exist (0053 spec 1.3).
const MANAGED_HOOKS: &str = "explicit isolation cannot disable managed hooks";

/// Ends `summary_catalog_src`; to be changed with what `write_catalog` sets, so that an earlier file is written anew.
const CATALOG_FORM: &str = "direct";

// The two causes that lead to `fallback`.
pub const NO_AUTH: &str = "there is no auth.json in the Codex home (a keyring login?)";
pub const NO_PRIVILEGE: &str = "this terminal may not create symbolic links";

const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// The `features.*` keys turned off: the list S1a ran (0001 evidence, S1a), and `sleep_tool`, which a fallback home can
/// turn on.
const FEATURES: [&str; 30] = [
    "apps", "artifact", "browser_use", "browser_use_external", "browser_use_full_cdp_access", "chronicle", "code_mode",
    "code_mode_only", "computer_use", "current_time_reminder", "default_mode_request_user_input", "deferred_executor", "goals",
    "hooks", "image_generation", "memories", "multi_agent", "multi_agent_v2", "plugins", "request_permissions_tool",
    "skill_search", "shell_tool", "sleep_tool", "standalone_web_search", "token_budget", "unified_exec", "view_image", "web_search_cached",
    "web_search_request", "workspace_dependencies",
];
const HOOK_EVENTS: [&str; 10] =
    ["PreToolUse", "PermissionRequest", "PostToolUse", "PreCompact", "PostCompact", "SessionStart", "UserPromptSubmit", "SubagentStart", "SubagentStop", "Stop"];

/// `~/.membaton/state/codex-home` (U30).
pub fn codex_home(home: &Path) -> PathBuf {
    home.join("state").join("codex-home")
}

/// The empty folder the app-server runs in.
pub fn work_dir(home: &Path) -> PathBuf {
    home.join("state").join("summarizer")
}

/// The user's Codex home: `CODEX_HOME` of the terminal that runs `summarizer test`, otherwise `<profile>\.codex`.
pub fn user_home(codex_home_var: Option<&OsStr>, profile: &Path) -> PathBuf {
    user_dir(codex_home_var, profile.join(".codex"))
}

/// What `meta.summary_codex_home` records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Login {
    /// `auth.json` in MemBaton's Codex home is a symbolic link to this target.
    Link(PathBuf),
    /// Codex runs in this (the user's) Codex home.
    Fallback(PathBuf),
}

fn absolute(s: &str) -> Option<PathBuf> {
    Some(PathBuf::from(s)).filter(|p| p.is_absolute())
}

impl Login {
    /// The `meta` value: the target, or `fallback <home>`.
    pub fn meta(&self) -> String {
        match self {
            Login::Link(t) => t.to_string_lossy().into_owned(),
            Login::Fallback(h) => format!("fallback {}", h.to_string_lossy()),
        }
    }
    pub fn parse(v: &str) -> Option<Login> {
        match v.strip_prefix("fallback ") {
            Some(h) => absolute(h).map(Login::Fallback),
            None => absolute(v).map(Login::Link),
        }
    }
    /// The form `/admin/summarizer/test` carries: `{"link": <target>}` or `{"fallback": <home>}`.
    pub fn to_json(&self) -> Value {
        match self {
            Login::Link(t) => json!({"link": t.to_string_lossy()}),
            Login::Fallback(h) => json!({"fallback": h.to_string_lossy()}),
        }
    }
    pub fn from_json(v: &Value) -> Option<Login> {
        match (v["link"].as_str(), v["fallback"].as_str()) {
            (Some(t), None) => absolute(t).map(Login::Link),
            (None, Some(h)) => absolute(h).map(Login::Fallback),
            _ => None,
        }
    }
}

fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain([0]).collect()
}

/// A file (or a link) exists at `p`, tested by name without opening it.
pub fn exists_unopened(p: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    // SAFETY: a NUL-terminated wide string that lives through the call.
    let a = unsafe { GetFileAttributesW(wide(p).as_ptr()) };
    a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_DIRECTORY == 0
}

fn same_path(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| dunce::simplified(p).to_string_lossy().to_lowercase();
    n(a) == n(b)
}

/// `link` is a symbolic link whose stored target is `target`; neither call opens the target.
pub fn is_link_to(link: &Path, target: &Path) -> bool {
    std::fs::symlink_metadata(link).is_ok_and(|m| m.file_type().is_symlink()) && std::fs::read_link(link).is_ok_and(|t| same_path(&t, target))
}

/// The CLI side of the login (U30): links `auth.json` in MemBaton's Codex home to the one in `user`
/// with `symlink_file`. A link already there to that target is kept; anything else at that path is deleted
/// unread first. The two named causes give `fallback` with the cause; any other failure is an error.
pub fn link_login(home: &Path, user: &Path) -> Result<(Login, Option<&'static str>), String> {
    link_with(home, user, &|t, l| std::os::windows::fs::symlink_file(t, l))
}

/// `link_login` with the link creation passed in (tests stand in a refused privilege).
pub fn link_with(home: &Path, user: &Path, create: &dyn Fn(&Path, &Path) -> io::Result<()>) -> Result<(Login, Option<&'static str>), String> {
    let target = user.join("auth.json");
    Ok(match link_file(&target, &codex_home(home).join("auth.json"), NO_AUTH, create)? {
        None => (Login::Link(target), None),
        Some(cause) => (Login::Fallback(user.to_path_buf()), Some(cause)),
    })
}

/// Makes `link` a symbolic link to `target` (the codex `auth.json` login), never
/// opening the target. A link already there to `target` is kept; anything else at `link` is deleted unread first.
/// Ok(None): linked; Ok(Some(cause)): not linked, for `missing` (no target) or `NO_PRIVILEGE`; any other
/// failure is an error.
pub fn link_file(target: &Path, link: &Path, missing: &'static str, create: &dyn Fn(&Path, &Path) -> io::Result<()>) -> Result<Option<&'static str>, String> {
    if !exists_unopened(target) {
        return Ok(Some(missing));
    }
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    match std::fs::symlink_metadata(link) {
        Ok(m) if m.file_type().is_symlink() && is_link_to(link, target) => return Ok(None),
        Ok(m) => {
            use std::os::windows::fs::FileTypeExt;
            let removed = if m.file_type().is_symlink_dir() {
                std::fs::remove_dir(link)
            } else if m.is_dir() {
                std::fs::remove_dir_all(link)
            } else {
                std::fs::remove_file(link)
            };
            removed.map_err(|e| format!("cannot replace {}: {e}", link.display()))?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot inspect {}: {e}", link.display())),
    }
    match create(target, link) {
        Ok(()) => Ok(None),
        Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => Ok(Some(NO_PRIVILEGE)),
        Err(e) => Err(format!("cannot create the login link {}: {e}", link.display())),
    }
}

/// The user's folder for a login: `var` (`CODEX_HOME` or `CLAUDE_CONFIG_DIR` of the terminal that runs
/// `summarizer test`) made absolute, otherwise `default`.
pub fn user_dir(var: Option<&OsStr>, default: PathBuf) -> PathBuf {
    match var.filter(|v| !v.is_empty()) {
        Some(v) => std::path::absolute(v).unwrap_or_else(|_| v.into()),
        None => default,
    }
}

/// The first `codex.exe` on `PATH`; for a `codex.cmd` npm shim, the package's bundled `codex.exe`
/// (0001 evidence, "Codex npm shim"). Within a folder `.exe` comes before `.cmd`, as in `PATHEXT`.
pub fn find_codex(path_var: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path_var?).filter(|d| d.is_absolute()).find_map(|d| {
        let exe = d.join("codex.exe");
        if exe.is_file() {
            return Some(exe);
        }
        if d.join("codex.cmd").is_file() { shim_exe(&d) } else { None }
    })
}

/// `<shim dir>\node_modules\@openai\codex`: the platform package's `vendor\<triple>\bin\codex.exe` in its own
/// `node_modules`, else the package's own `vendor` copy.
fn shim_exe(dir: &Path) -> Option<PathBuf> {
    let (pkg, triple) = match std::env::consts::ARCH {
        "aarch64" => ("codex-win32-arm64", "aarch64-pc-windows-msvc"),
        _ => ("codex-win32-x64", "x86_64-pc-windows-msvc"),
    };
    let codex = dir.join("node_modules").join("@openai").join("codex");
    let bin = |p: PathBuf| p.join("vendor").join(triple).join("bin").join("codex.exe");
    [bin(codex.join("node_modules").join("@openai").join(pkg)), bin(codex)].into_iter().find(|p| p.is_file())
}

/// A TOML basic string, with `\` and `"` escaped.
pub fn toml_basic(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The app-server arguments after the executable.
pub fn args(catalog: &Path) -> Vec<String> {
    let catalog = format!("model_catalog_json={}", toml_basic(&catalog.to_string_lossy()));
    ["app-server", "-c", "features.hooks=false", "-c", "features.plugins=false", "-c", "cli_auth_credentials_store=\"file\"", "-c", &catalog].map(String::from).to_vec()
}

/// Writes `{"models": [<entry>]}` from the `model` entry of `cache`, changed so that Codex registers no tool for it: no
/// patch tool, no experimental tool, and the direct tool mode, since an entry's mode overrules the `features.code_mode*`
/// keys and in code mode Codex adds tools of its own. A cache that cannot be read or lacks the model is a setup error, and so is an `effort` the entry does
/// not advertise in `supported_reasoning_levels` (an entry without that list, a legacy one, allows only `low`); nothing is written then.
pub fn write_catalog(cache: &Path, model: &str, effort: &str, out: &Path) -> Result<(), Failure> {
    let v: Value = std::fs::read(cache).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or(Failure::Setup(NO_MODEL))?;
    let mut entry = v["models"]
        .as_array()
        .and_then(|m| m.iter().find(|e| e.is_object() && e["slug"] == model))
        .cloned()
        .ok_or(Failure::Setup(NO_MODEL))?;
    let advertised = match entry["supported_reasoning_levels"].as_array() {
        Some(l) => l.iter().any(|x| x.as_str().or(x["effort"].as_str()) == Some(effort)),
        None => effort == "low",
    };
    if effort.is_empty() || !advertised {
        return Err(Failure::Setup(NO_EFFORT));
    }
    entry["apply_patch_tool_type"] = Value::Null;
    entry["tool_mode"] = json!("direct");
    entry["experimental_supported_tools"] = json!([]);
    let tmp = out.with_extension("json.tmp");
    std::fs::write(&tmp, json!({"models": [entry]}).to_string())
        .and_then(|()| std::fs::rename(&tmp, out))
        .map_err(|e| Failure::Transient(format!("cannot write models.json ({})", e.kind())))
}

/// The backend for one run, after the checks made before each run: the executable, the recorded
/// login (the link still pointing at the recorded target, read without opening it), and the catalog,
/// rewritten when its cache, the model, the effort, the executable or MemBaton's changes to the entry
/// (`CATALOG_FORM`) changed (`summary_catalog_src`). A failure here reaches no backend.
pub fn prepare(core: &Core, s: &SummarizerSettings) -> Arc<dyn Backend> {
    match prepared(core, s) {
        Ok(c) => Arc::new(c),
        Err(f) => backend::unreached(f),
    }
}

fn prepared(core: &Core, s: &SummarizerSettings) -> Result<Codex, Failure> {
    let db = |e: rusqlite::Error| Failure::Transient(format!("database error: {e}"));
    let exe = s.codex_path.as_deref().map(PathBuf::from).filter(|p| p.is_file()).ok_or(Failure::Setup(NO_EXE))?;
    let home = &core.summarizer.home;
    let mine = codex_home(home);
    let recorded = crate::db::meta_get(&core.conn(), "summary_codex_home").map_err(db)?;
    let (env_home, source, fallback) = match recorded.as_deref().and_then(Login::parse) {
        Some(Login::Link(t)) if is_link_to(&mine.join("auth.json"), &t) => (mine.clone(), t.parent().map(Path::to_path_buf), None),
        Some(Login::Fallback(h)) => (h.clone(), Some(h.clone()), Some(h)),
        _ => return Err(Failure::Setup(LINK)),
    };
    let source = source.ok_or(Failure::Setup(LINK))?;
    let io = |e: io::Error| Failure::Transient(format!("cannot prepare MemBaton's Codex home ({})", e.kind()));
    std::fs::create_dir_all(&mine).map_err(io)?;
    std::fs::create_dir_all(work_dir(home)).map_err(io)?;
    let cache = source.join("models_cache.json");
    let catalog = mine.join("models.json");
    let t = |p: &Path| super::mtime_ms(p).map_or("-".into(), |m| m.to_string());
    let (model, effort) = (s.model("codex"), s.effort("codex"));
    let src = format!("{}|{}|{}|{}|{}|{}|{CATALOG_FORM}", cache.display(), t(&cache), model, effort, exe.display(), t(&exe));
    if crate::db::meta_get(&core.conn(), "summary_catalog_src").map_err(db)?.as_deref() != Some(src.as_str()) || !catalog.is_file() {
        write_catalog(&cache, model, effort, &catalog)?;
        super::meta_put(&core.conn(), "summary_catalog_src", &src).map_err(db)?;
    }
    Ok(Codex { exe, env_home, sqlite_home: mine, catalog, work: work_dir(home), fallback, pair: (model.into(), effort.into()) })
}

/// One prepared call: the executable, the `CODEX_HOME` it runs with, and in fallback the user's home
/// whose user instruction file may load.
pub struct Codex {
    exe: PathBuf,
    env_home: PathBuf,
    /// MemBaton's own Codex home, in link mode and in fallback: Codex's state and log databases never land in the user's home (U230).
    sqlite_home: PathBuf,
    catalog: PathBuf,
    work: PathBuf,
    fallback: Option<PathBuf>,
    /// The model and effort the catalog was checked for: a call with another pair never starts.
    pair: (String, String),
}

impl Codex {
    /// The app-server child: the minimal environment plus `CODEX_HOME` and `CODEX_SQLITE_HOME`, nothing inherited.
    fn command(&self, env: impl IntoIterator<Item = (String, String)>) -> Command {
        let mut cmd = Command::new(&self.exe);
        cmd.args(args(&self.catalog))
            .env_clear()
            .envs(env)
            .env("CODEX_HOME", &self.env_home)
            .env("CODEX_SQLITE_HOME", &self.sqlite_home)
            .current_dir(&self.work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        cmd
    }
}

impl Backend for Codex {
    fn call(&self, req: &Request) -> Reply {
        if (req.model, req.effort) != (self.pair.0.as_str(), self.pair.1.as_str()) {
            return Reply { result: Err(Failure::Setup(PAIR)), reached: false };
        }
        // one deadline for the whole call, its end included (0016 spec 3)
        let until = Instant::now() + req.timeout;
        let Ok(env) = backend::child_env() else {
            return Reply { result: Err(Failure::Transient("cannot build the minimal environment".into())), reached: false };
        };
        let mut cmd = self.command(env);
        let mut sp = match crate::proc::spawn(&mut cmd) {
            Ok(sp) => sp,
            Err(e) => return Reply { result: Err(backend::not_started(e, NO_EXE)), reached: false },
        };
        let rx = match sp.child.stdout.take() {
            Some(out) => Lines::start(out, QUEUE_BYTES),
            None => Lines::start(io::empty(), QUEUE_BYTES),
        };
        // stdin is written from its own thread, so a child that stops reading cannot hold the call past its
        // time limit: ending the tree in `Session::end` breaks the pipe and ends that thread
        let (to_child, lines) = mpsc::channel::<String>();
        if let Some(mut stdin) = sp.child.stdin.take() {
            std::thread::spawn(move || {
                for l in lines {
                    if writeln!(stdin, "{l}").and_then(|()| stdin.flush()).is_err() {
                        break;
                    }
                }
            });
        }
        let mut s = Session { sp, exited: None, stdin: Some(to_child), rx, until, id: 0, answer: None, usage: None, turn: None, legacy: [None, None], legacy_ids: Vec::new(), by_id: Default::default() };
        let result = s.run(req, self);
        s.end();
        // a hold sent nothing of the input: the one call that reached nothing though its process started
        let reached = !matches!(result, Err(Failure::Reserve(_)));
        Reply { result, reached }
    }
}

/// The longest line read from Codex; a longer one fails the call as transient.
const MAX_LINE: u64 = 16 * 1024 * 1024;
const TOO_LONG: &str = "a line from Codex is too long";

/// The stdout bytes queued between the reader thread and the call (0017 R4: an unbounded queue passed this under a slowed
/// reader); the reader waits while one more line would pass it, so the app-server's writes wait in turn.
pub const QUEUE_BYTES: usize = 64 * 1024 * 1024;

/// The app-server's stdout lines, read by their own thread and bounded by bytes, not lines.
#[doc(hidden)]
pub struct Lines {
    rx: Receiver<Result<String, &'static str>>,
    room: Arc<Room>,
}

/// Queued bytes, their peak and whether the receiving side is gone, shared with the reader thread.
#[derive(Default)]
struct Room {
    q: Mutex<(usize, usize, bool)>,
    cv: Condvar,
}

impl Lines {
    /// Starts the reader thread over `out`, queueing at most `cap` bytes (one line may pass it in an empty queue).
    pub fn start(out: impl Read + Send + 'static, cap: usize) -> Lines {
        let (tx, rx) = mpsc::channel();
        let room = Arc::new(Room::default());
        let r = room.clone();
        std::thread::spawn(move || read_lines(out, &tx, &r, cap));
        Lines { rx, room }
    }

    pub fn recv_timeout(&self, d: Duration) -> Result<Result<String, &'static str>, RecvTimeoutError> {
        let m = self.rx.recv_timeout(d)?;
        if let Ok(l) = &m {
            self.room.q.lock().unwrap_or_else(|e| e.into_inner()).0 -= l.len();
            self.room.cv.notify_all();
        }
        Ok(m)
    }

    /// The bytes queued now.
    pub fn queued(&self) -> usize {
        self.room.q.lock().unwrap_or_else(|e| e.into_inner()).0
    }

    /// The most bytes queued at once.
    pub fn peak(&self) -> usize {
        self.room.q.lock().unwrap_or_else(|e| e.into_inner()).1
    }
}

impl Drop for Lines {
    /// A reader waiting for room ends.
    fn drop(&mut self) {
        self.room.q.lock().unwrap_or_else(|e| e.into_inner()).2 = true;
        self.room.cv.notify_all();
    }
}

/// Sends each stdout line to `tx`, waiting while the queue has no room, until the output ends, a read fails, a line passes
/// `MAX_LINE` or the receiver is gone.
fn read_lines(out: impl Read, tx: &Sender<Result<String, &'static str>>, room: &Room, cap: usize) {
    let mut r = BufReader::new(out);
    loop {
        let mut buf = Vec::new();
        let line = match (&mut r).take(MAX_LINE + 1).read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) if buf.len() as u64 > MAX_LINE => {
                let _ = tx.send(Err(TOO_LONG));
                return;
            }
            Ok(_) => String::from_utf8_lossy(&buf).into_owned(),
        };
        let mut q = room.q.lock().unwrap_or_else(|e| e.into_inner());
        while !q.2 && q.0 > 0 && q.0 + line.len() > cap {
            q = room.cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        if q.2 {
            return;
        }
        q.0 += line.len();
        q.1 = q.1.max(q.0);
        drop(q);
        if tx.send(Ok(line)).is_err() {
            return;
        }
    }
}

/// How often a wait for the app-server's output also checks whether it exited.
const EXIT_POLL: Duration = Duration::from_millis(50);
/// After the app-server exits, output still in the pipe gets at most this long (a descendant may hold the pipe).
const EOF_WAIT: Duration = Duration::from_millis(250);

fn gone() -> Failure {
    Failure::Transient("Codex exited before answering".into())
}

fn time_limit() -> Failure {
    Failure::Transient("time limit".into())
}

/// The answer to a server request: every approval declined, nothing else supported.
fn decline(method: &str, id: &Value) -> Value {
    match method {
        "item/permissions/requestApproval" => json!({"id": id, "result": {"permissions": {}, "scope": "turn"}}),
        m if m.contains("requestApproval") => json!({"id": id, "result": {"decision": "decline"}}),
        "mcpServer/elicitation/request" => json!({"id": id, "result": {"action": "decline", "content": null}}),
        _ => json!({"id": id, "error": {"code": -32601, "message": "not supported"}}),
    }
}

struct Session {
    /// The app-server in its job; dropping it ends the tree.
    sp: crate::proc::Spawned,
    /// When the app-server was seen to have exited.
    exited: Option<Instant>,
    /// Lines for the stdin writer thread.
    stdin: Option<Sender<String>>,
    rx: Lines,
    /// The time limit of the whole call, its end included.
    until: Instant,
    id: u64,
    /// The latest agent message, and whether it was the final answer.
    answer: Option<(bool, String)>,
    usage: Option<Value>,
    turn: Option<Value>,
    /// The legacy single-bucket view (`rateLimits`): its `primary` and `secondary` windows, each from the last update carrying
    /// it, and the limit ids that view named.
    legacy: [Option<Value>; 2],
    legacy_ids: Vec<String>,
    /// The windows of each bucket of `rateLimitsByLimitId`, kept independently per exact id.
    by_id: std::collections::HashMap<String, [Option<Value>; 2]>,
}

/// An `account/rateLimits/read`, before the input or after a usage limit without a usable reset, waits at most this long.
const READ_WAIT: Duration = Duration::from_secs(10);
/// Buckets and legacy identities kept per call.
const BUCKETS_MAX: usize = 64;

impl Session {
    fn send(&mut self, v: &Value) -> Result<(), Failure> {
        self.stdin.as_ref().ok_or_else(gone)?.send(v.to_string()).map_err(|_| gone())
    }

    /// Ends the call: stdin closed and a wait for the app-server to exit, within 1 s and the call's deadline; the drop
    /// then ends its job, so nothing it started outlives the call.
    fn end(mut self) {
        drop(self.stdin.take());
        // the daemon's shutdown does not wait for the app-server (0016 spec 4)
        let until = if crate::proc::stopping() { Instant::now() } else { self.until.min(Instant::now() + Duration::from_secs(1)) };
        while Instant::now() < until && self.sp.child.try_wait().ok().flatten().is_none() {
            std::thread::sleep(crate::ensure::pause(Duration::from_millis(20), until));
        }
    }

    /// The next JSON object from the app-server; other lines are skipped. Once the app-server has exited, what is left in
    /// the pipe gets at most `EOF_WAIT`, so a descendant holding the pipe does not turn its exit into a time limit.
    fn next(&mut self) -> Result<Value, Failure> {
        loop {
            let now = Instant::now();
            // the daemon's shutdown ends the call as its time limit would (0016 spec 4)
            if now >= self.until || crate::proc::stopping() {
                return Err(time_limit());
            }
            if self.exited.is_none() && self.sp.child.try_wait().ok().flatten().is_some() {
                self.exited = Some(now);
            }
            let wait_until = match self.exited {
                Some(t) if now >= t + EOF_WAIT => return Err(gone()),
                Some(t) => t + EOF_WAIT,
                None => now + EXIT_POLL,
            };
            match self.rx.recv_timeout(wait_until.min(self.until) - now) {
                Ok(Ok(line)) => match serde_json::from_str::<Value>(&line) {
                    Ok(v) if v.is_object() => return Ok(v),
                    _ => {}
                },
                Ok(Err(e)) => return Err(Failure::Transient(e.into())),
                Err(RecvTimeoutError::Disconnected) => return Err(gone()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Reads messages until one satisfies `done`, answering server requests and checking turn items on the way.
    fn pump(&mut self, done: &dyn Fn(&Value) -> bool) -> Result<Value, Failure> {
        loop {
            let m = self.next()?;
            if let Some(method) = m["method"].as_str() {
                match m.get("id") {
                    Some(id) => self.send(&decline(method, id))?,
                    None => self.note(method, &m["params"])?,
                }
            }
            if done(&m) {
                return Ok(m);
            }
        }
    }

    /// One request and the message that answers it, a result or an error.
    fn ask(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        self.id += 1;
        let id = self.id;
        self.send(&json!({"id": id, "method": method, "params": params}))?;
        self.pump(&|m| m.get("method").is_none() && m["id"] == id)
    }

    /// One request; an error answer is the setup error `refused`.
    fn request(&mut self, method: &str, params: Value, refused: &'static str) -> Result<Value, Failure> {
        let m = self.ask(method, params)?;
        if m.get("error").is_some() {
            return Err(Failure::Setup(refused));
        }
        Ok(m["result"].clone())
    }

    fn note(&mut self, method: &str, p: &Value) -> Result<(), Failure> {
        match method {
            "item/started" | "item/completed" => self.item(&p["item"], method == "item/completed"),
            "thread/tokenUsage/updated" => {
                self.usage = Some(p["tokenUsage"].clone());
                Ok(())
            }
            "turn/completed" => {
                self.turn = Some(p["turn"].clone());
                Ok(())
            }
            "account/rateLimits/updated" => {
                self.absorb(p);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// A turn item: messages and reasoning pass; a file change is an input fault (the patch tool exists only
    /// if the catalog did not take effect, and its approval is declined); every other type fails the call and is named, as far as it is
    /// a plain name (0042).
    fn item(&mut self, item: &Value, completed: bool) -> Result<(), Failure> {
        match item["type"].as_str() {
            Some("userMessage" | "reasoning") => Ok(()),
            Some("agentMessage") => {
                let last = item["phase"] == "final_answer";
                if let (true, Some(t)) = (completed, item["text"].as_str())
                    && (last || !self.answer.as_ref().is_some_and(|a| a.0))
                {
                    self.answer = Some((last, t.to_string()));
                }
                Ok(())
            }
            Some("fileChange") => Err(Failure::InputFault),
            kind => {
                let kind = kind.filter(|k| (1..=40).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_alphanumeric())).unwrap_or("unknown");
                Err(Failure::Item(format!("Codex produced an item MemBaton does not allow: {kind}")))
            }
        }
    }

    fn run(&mut self, req: &Request, c: &Codex) -> Result<Answer, Failure> {
        let work = c.work.to_string_lossy().into_owned();
        let client = json!({"name": "membaton", "title": "MemBaton", "version": crate::daemon::VERSION});
        let caps = json!({"experimentalApi": true, "optOutNotificationMethods": ["item/agentMessage/delta"]});
        // an app-server that ends before answering refused its startup config or catalog (a time limit stays transient)
        self.request("initialize", json!({"clientInfo": client, "capabilities": caps}), REFUSED)
            .map_err(|f| if f == gone() { Failure::Setup(REFUSED) } else { f })?;
        self.send(&json!({"method": "initialized", "params": {}}))?;
        // step 2: the effective configuration names the servers to turn off
        let cfg = self.request("config/read", json!({"cwd": work}), REFUSED)?;
        if cfg["config"]["cli_auth_credentials_store"] != "file" {
            return Err(Failure::Setup(STORE));
        }
        let mut servers: Vec<String> = cfg["config"]["mcp_servers"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
        servers.sort();
        if req.reserve
            && let Some(until) = self.held()
        {
            return Err(Failure::Reserve(until));
        }
        // step 3
        let mut params = thread_params(req, &work, &servers);
        let mut started = self.ask("thread/start", params.clone())?;
        // that refusal comes before a thread exists, and Codex permits the normal start there with hooks off
        if started["error"]["message"].as_str().is_some_and(|m| m.contains(MANAGED_HOOKS)) {
            if let Some(p) = params.as_object_mut() {
                p.remove("isolatedDynamicTools");
            }
            started = self.ask("thread/start", params.clone())?;
        }
        if started.get("error").is_some() {
            return Err(Failure::Setup(REFUSED));
        }
        let th = &started["result"];
        let tid = th["thread"]["id"].clone();
        if !tid.as_str().is_some_and(|t| !t.is_empty()) {
            return Err(Failure::Setup(REFUSED));
        }
        // only the answer to a request that asked counts; an older Codex ignores the field and does not say it back
        let isolated = params["isolatedDynamicTools"] == true && th["isolatedDynamicTools"] == true;
        // step 4: no instruction source; a thread that is not isolated may load, in fallback, that home's user instruction file
        let fallback = c.fallback.as_deref().filter(|_| !isolated);
        let user_file = |s: &Value| {
            let (Some(h), Some(s)) = (fallback, s.as_str()) else { return false };
            ["AGENTS.md", "AGENTS.override.md"].iter().any(|f| same_path(Path::new(s), &h.join(f)))
        };
        if !th["instructionSources"].as_array().is_some_and(|a| a.iter().all(user_file)) {
            return Err(Failure::Setup(INSTRUCTIONS));
        }
        // step 5: exactly the servers of step 2, each without tools or server info; an isolated thread does not load them
        if isolated {
            servers.clear();
        }
        let st = self.request("mcpServerStatus/list", json!({"threadId": tid, "detail": "toolsAndAuthOnly"}), REFUSED)?;
        // without a limit Codex returns the whole list, so a further page is a list that was not seen
        if !st["nextCursor"].is_null() {
            return Err(Failure::Setup(MCP));
        }
        let empty = |v: &Value| v.is_null() || v.as_object().is_some_and(|m| m.is_empty()) || v.as_array().is_some_and(|a| a.is_empty());
        let bare = |s: &Value| s["name"].as_str().filter(|_| empty(&s["tools"]) && s["serverInfo"].is_null()).map(String::from);
        let mut listed: Vec<String> = st["data"].as_array().and_then(|d| d.iter().map(bare).collect()).ok_or(Failure::Setup(MCP))?;
        listed.sort();
        if listed != servers {
            return Err(Failure::Setup(MCP));
        }
        // another catalog brings its own tool mode; an isolated thread has no tool whatever the catalog says
        let catalog = cfg["config"]["model_catalog_json"].as_str();
        if !isolated && catalog.is_some_and(|p| !same_path(Path::new(p), &c.catalog)) {
            return Err(Failure::Setup(CATALOG));
        }
        // step 6
        let input = json!([{"type": "text", "text": req.input}]);
        let params = json!({"threadId": tid, "input": input, "model": req.model, "effort": req.effort, "environments": [], "outputSchema": req.schema});
        let started = self.request("turn/start", params, TURN_REFUSED)?;
        let ended = |t: &Value| matches!(t["status"].as_str(), Some("completed" | "failed" | "interrupted"));
        if self.turn.is_none() && !ended(&started["turn"]) {
            self.pump(&|m| m["method"] == "turn/completed")?;
        }
        let turn = self.turn.take().unwrap_or_else(|| started["turn"].clone());
        for i in turn["items"].as_array().into_iter().flatten() {
            self.item(i, true)?;
        }
        match (turn["status"].as_str(), turn["error"]["codexErrorInfo"].as_str()) {
            (Some("completed"), _) => {}
            (Some("failed"), Some("unauthorized")) => return Err(Failure::Setup(LOGIN)),
            (Some("failed"), Some("apiKeySpendLimitExceeded" | "projectSpendLimitExceeded" | "organizationSpendLimitExceeded")) => return Err(Failure::Setup(SPEND)),
            (Some("failed"), Some("usageLimitExceeded")) => {
                // the failed turn's own limit id, when it names one; the read below is optional and never changes the outcome
                let want = turn["error"]["limitId"].as_str().map(String::from);
                let mut reset = self.reset(want.as_deref());
                if reset.is_none() {
                    reset = self.read_limits(want.as_deref());
                }
                return Err(Failure::Limit(reset));
            }
            // anything else, an object-valued codexErrorInfo included
            (s, _) => return Err(Failure::Transient(format!("the turn ended {}", s.unwrap_or("without a status")))),
        }
        let n = |k: &str| self.usage.as_ref().and_then(|u| u["total"][k].as_i64());
        let usage = Usage {
            input: n("inputTokens"),
            output: n("outputTokens"),
            reasoning: n("reasoningOutputTokens"),
            cached: n("cachedInputTokens"),
            written: n("cacheWriteInputTokens"),
        };
        let text = self.answer.take().map(|a| a.1).ok_or(Failure::Unusable(usage))?;
        Ok(Answer { text, usage })
    }
}

impl Session {
    /// Takes the windows of an `account/rateLimits/updated` notification or an `account/rateLimits/read` result. A sparse
    /// update changes only the windows it carries. A bucket whose map key and `limitId` differ is a conflicting identity
    /// and is ignored.
    fn absorb(&mut self, p: &Value) {
        let take = |slots: &mut [Option<Value>; 2], s: &Value| {
            for (slot, k) in slots.iter_mut().zip(["primary", "secondary"]) {
                if s[k].is_object() {
                    *slot = Some(s[k].clone());
                }
            }
        };
        if p["rateLimits"].is_object() {
            if let Some(id) = p["rateLimits"]["limitId"].as_str()
                && !self.legacy_ids.iter().any(|x| x == id)
                && self.legacy_ids.len() < BUCKETS_MAX
            {
                self.legacy_ids.push(id.to_string());
            }
            take(&mut self.legacy, &p["rateLimits"]);
        }
        for (id, s) in p["rateLimitsByLimitId"].as_object().into_iter().flatten() {
            if !s.is_object() || s["limitId"].as_str().is_some_and(|x| x != id) || (!self.by_id.contains_key(id) && self.by_id.len() >= BUCKETS_MAX) {
                continue;
            }
            take(self.by_id.entry(id.clone()).or_default(), s);
        }
    }

    /// The latest checked `resetsAt` (Unix seconds, as ms) among the exhausted windows (`usedPercent` 100 or more) of the
    /// limit that failed the turn. `want` is the failed turn's explicit limit id: its bucket by exact id, with the legacy view
    /// only when that view names the same id. Without one, only an unambiguous legacy view with no competing bucket counts.
    /// Matching `rateLimitsByLimitId` windows come before the legacy view's.
    fn reset(&self, want: Option<&str>) -> Option<i64> {
        let legacy_id = match self.legacy_ids.as_slice() {
            [] => None,
            [x] => Some(x.as_str()),
            _ => return want.and_then(|w| self.by_id.get(w)).and_then(|b| best_reset(b.iter().flatten())),
        };
        let (id, legacy_ok) = match want {
            Some(w) => (Some(w), legacy_id == Some(w)),
            None if self.by_id.keys().all(|k| Some(k.as_str()) == legacy_id) => (legacy_id, true),
            None => return None,
        };
        let bucket = id.and_then(|i| self.by_id.get(i));
        let w: Vec<&Value> = (0..2).filter_map(|k| bucket.and_then(|b| b[k].as_ref()).or(if legacy_ok { self.legacy[k].as_ref() } else { None })).collect();
        best_reset(w.into_iter())
    }

    /// The hold at the share of the quota, read before anything of the input is sent. A reading that fails or does not come within the short wait is
    /// no hold, and the call keeps the rest of its time.
    fn held(&mut self) -> Option<Option<i64>> {
        let whole = self.until;
        self.until = whole.min(Instant::now() + READ_WAIT);
        let r = self.request("account/rateLimits/read", json!({"excludeResetCreditDetails": true}), REFUSED);
        self.until = whole;
        reserve(&r.ok()?, crate::policy::wall_ms())
    }

    /// One optional `account/rateLimits/read` on this connection, within the call's deadline and a short wait. An error, an
    /// unsupported method, a malformed or late answer leaves the usage-limit outcome as it was.
    fn read_limits(&mut self, want: Option<&str>) -> Option<i64> {
        self.until = self.until.min(Instant::now() + READ_WAIT);
        let r = self.request("account/rateLimits/read", json!({}), REFUSED).ok()?;
        self.absorb(&r);
        self.reset(want)
    }
}

/// Summaries hold when this percentage of the plan's quota is used, so that the rest is left to the user's own work (U344).
const SHARE: f64 = 85.0;

/// The hold that an `account/rateLimits/read` result asks for, with its end (ms) when a window names one: the windows of the plan's own quota
/// (`rateLimits`, each from the entry of its id when that has it) that are used up to `SHARE` and have not turned. Other entries are quotas of
/// their own.
pub fn reserve(r: &Value, now: i64) -> Option<Option<i64>> {
    let view = &r["rateLimits"];
    let entry = view["limitId"].as_str().and_then(|id| r["rateLimitsByLimitId"].get(id).filter(|e| e["limitId"].as_str().is_none_or(|x| x == id)));
    ["primary", "secondary"]
        .iter()
        .map(|k| entry.map(|e| &e[k]).filter(|w| w.is_object()).unwrap_or(&view[k]))
        .filter(|w| w["usedPercent"].as_f64().is_some_and(|u| u >= SHARE))
        .map(|w| w["resetsAt"].as_i64().and_then(backend::deadline_at_secs))
        .filter(|at| at.is_none_or(|t| t > now))
        .max()
}

fn best_reset<'a>(w: impl Iterator<Item = &'a Value>) -> Option<i64> {
    let full = |w: &&Value| w["usedPercent"].as_f64().is_some_and(|u| u >= 100.0);
    w.filter(full).filter_map(|w| w["resetsAt"].as_i64()).filter_map(backend::deadline_at_secs).max()
}

/// `thread/start`: ephemeral, read-only, approvals on request (all declined), no base instructions, and a
/// config that turns off project instruction files, environment context, hooks, notifications, web search,
/// agents, skills, the servers of step 2 and the `FEATURES` keys.
fn thread_params(req: &Request, work: &str, servers: &[String]) -> Value {
    let hooks: serde_json::Map<String, Value> = HOOK_EVENTS.iter().map(|e| (e.to_string(), json!([]))).collect();
    let mut cfg = json!({
        "project_doc_max_bytes": 0, "include_environment_context": false, "agents.enabled": false,
        "orchestrator.mcp.enabled": false, "orchestrator.skills.enabled": false, "skills.bundled.enabled": false,
        "skills.include_instructions": false, "tools.experimental_request_user_input.enabled": false,
        "hooks": hooks, "notify": [], "web_search": "disabled"
    });
    for f in FEATURES {
        cfg[format!("features.{f}")] = json!(false);
    }
    if !servers.is_empty() {
        cfg["mcp_servers"] = servers.iter().map(|s| (s.clone(), json!({"enabled": false}))).collect::<serde_json::Map<_, _>>().into();
    }
    json!({
        "model": req.model, "cwd": work, "runtimeWorkspaceRoots": [work], "approvalPolicy": "on-request", "sandbox": "read-only",
        "serviceName": "membaton", "baseInstructions": "", "developerInstructions": req.instructions, "config": cfg,
        "environments": [], "dynamicTools": [], "ephemeral": true,
        // Codex then adds no tool, server, instruction file or permissions text of its own
        "isolatedDynamicTools": true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codex(env_home: &str, fallback: Option<&str>) -> Codex {
        Codex {
            exe: "codex.exe".into(), env_home: env_home.into(), sqlite_home: r"C:\mb\state\codex-home".into(), catalog: "models.json".into(),
            work: "work".into(), fallback: fallback.map(PathBuf::from), pair: ("m".into(), "low".into()),
        }
    }

    /// U230: the child's databases go to MemBaton's home in link mode and in fallback; `CODEX_HOME` and the cleared environment stay.
    #[test]
    fn child_env_carries_sqlite_home_in_both_modes() {
        for c in [codex(r"C:\mb\state\codex-home", None), codex(r"C:\user\.codex", Some(r"C:\user\.codex"))] {
            let cmd = c.command([("PATH".to_string(), "p".to_string())]);
            let env: Vec<(String, Option<String>)> =
                cmd.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
            let get = |k: &str| env.iter().find(|(n, _)| n == k).and_then(|(_, v)| v.clone());
            assert_eq!(get("CODEX_SQLITE_HOME").as_deref(), Some(r"C:\mb\state\codex-home"));
            assert_eq!(get("CODEX_HOME").as_deref(), Some(c.env_home.to_str().unwrap()));
            assert_eq!(get("PATH").as_deref(), Some("p"));
        }
    }
}
