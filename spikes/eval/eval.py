"""MemBaton handoff evaluation harness (decision U86): session A on one host, session B ("continue") on the other.

  tether --timeout <SEC> --log <file> -- pwsh -NoProfile -File spikes/eval/launch.ps1 run --pairs claude-codex,codex-claude
         [--conds on,off,ideal,now] [--reps 1] [--claude-model sonnet] [--claude-effort medium] [--codex-model gpt-6.2-sol]
         [--codex-effort medium] [--codex-home <marked test home>] [--probe-home]
  python -I spikes/eval/eval.py report <run dir>...      prints the per-cell tables and the criteria verdicts (markdown)
  python -I spikes/eval/eval.py selfcheck    synthetic checks, no host (the launcher: pwsh -NoProfile -File spikes/eval/launch-selftest.ps1)

A run goes only through launch.ps1: it alone starts Claude Code (so only that host inherits the user's login; this driver,
the daemon, Codex, git and cargo get purpose-limited environments) and it serves this driver's Claude requests over the
stdin/stdout pipe (one JSON line each), so the driver's stdout carries only that protocol and its log goes to stderr. The test
daemon is started directly by the driver, inside the launcher's job, and its token file is created here (no detached 'ensure'
start). Any authentication, launch, timeout, backend, isolation or cleanup failure ends the whole run at once (exit 3, abort.json
with a fixed reason); only a session A that misses its scripted state is run again (at most 3 attempts). Each repetition gets a new test folder under %LOCALAPPDATA%/membaton-test
(a debug membaton copy, its own MEMBATON_TEST_HOME and free daemon.port, the codex summarizer, seeded negative items),
runs session A's scripted turns with MemBaton on, waits for the summary, copies A's end state once per condition and
runs session B on the other host in each copy. The immediate-switch cell (now) is its own repetition: B starts on
the other host right after A, before the summary, and gets a second prompt, which carries the checkpoint. A repetition whose
session A misses its scripted state is recorded as discarded and run again (at most 3 attempts). Scores come only from the hosts' own records (tool calls, outputs, hook
injections, token usage) and the repository (acceptance.py), never from what a model says about itself.
Evidence goes to artifacts/eval/runs/<run id>/ (private, git-ignored); the test folder, the test sessions' Claude
transcripts and session files, and the Codex rollouts of this run are removed at the end. Never opens ~/.membaton.
"""
import argparse
import contextlib
import hashlib, tomllib, io, bisect, json, math, os, queue, re, secrets, shutil, socket, sqlite3, stat, statistics, string, subprocess, sys, threading, time, types, uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
SCEN = json.loads((HERE / "scenario.json").read_text(encoding="utf-8"))
LOCAL = Path(os.environ["LOCALAPPDATA"])
DAY_MS = 86_400_000
TURN_TIMEOUT = 1500
NO_WINDOW = 0x08000000
# Purpose-limited environments: names are copied from the driver's own environment, nothing else is inherited, and no value is ever
# logged. The Claude branch is built in launch.ps1; the subscription variable is deleted before this driver starts.
BASE_ENV = ("SystemRoot", "windir", "SystemDrive", "ComSpec", "PATH", "PATHEXT", "OS", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "PROCESSOR_LEVEL",
            "PROCESSOR_REVISION", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "CommonProgramFiles", "CommonProgramFiles(x86)",
            "CommonProgramW6432", "ALLUSERSPROFILE", "PUBLIC", "USERNAME", "USERDOMAIN", "COMPUTERNAME")
REAL_PROFILE = ("USERPROFILE", "HOMEDRIVE", "HOMEPATH", "APPDATA", "LOCALAPPDATA")  # only cargo keeps the real profile (its toolchain)
CARGO_ENV = ("CARGO_HOME", "RUSTUP_HOME", "CARGO_TARGET_DIR", "RUSTUP_TOOLCHAIN", "TEMP", "TMP")
REASONS = ("setup", "auth", "launch", "timeout", "host", "backend", "isolation", "cleanup", "internal")
LAUNCH_WHY = ("launch_aborted", "halted", "bad_request", "launch_untrusted", "launch_missing", "launch_other", "launch_timeout", "version_unproven", "scrub_unproven", "exit_nonzero", "internal_error")
FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_DIRECTORY = 0x400, 0x10


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def pick(names, environ=None):
    """The listed variables of `environ` (the driver's own by default), by case-insensitive name; no other variable is inherited."""
    env = os.environ if environ is None else environ
    keys = {k.upper(): k for k in env}  # names only; a value is read just for a requested name
    return {n: env[keys[n.upper()]] for n in names if n.upper() in keys}


def base_env(environ=None):
    return pick(BASE_ENV, environ)


def cargo_env(environ=None):
    """cargo finds its toolchain through the real profile: the one role that keeps it, with only the names cargo needs."""
    return {**base_env(environ), **pick(REAL_PROFILE + CARGO_ENV, environ)}


def git_env(work, environ=None):
    return {**base_env(environ), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "NUL", "GIT_TERMINAL_PROMPT": "0", "HOME": str(work), "USERPROFILE": str(work)}


def sh(cmd, cwd=None, env=None, inp=None, timeout=300):
    """A child with a purpose-limited environment and, unless it gets input, no stdin: the protocol pipe never leaks into a child."""
    try:
        return subprocess.run([str(c) for c in cmd], cwd=cwd, env=base_env() if env is None else env, input=inp, capture_output=True, text=True,
                              encoding="utf-8", errors="replace", timeout=timeout, **({} if inp is not None else {"stdin": subprocess.DEVNULL}))
    except subprocess.TimeoutExpired:  # ambiguous: a grandchild may outlive the killed child, so nothing it could use is deleted
        raise EvalAbort("timeout", f"{Path(str(cmd[0])).stem} timed out", deferred=True)
    except OSError:
        raise EvalAbort("launch", f"{Path(str(cmd[0])).stem} did not start")


def git(work, *a):
    r = sh(["git", "-C", work, "-c", "user.name=eval", "-c", "user.email=eval@invalid", "-c", "core.autocrlf=false", *a], env=git_env(work))
    if r.returncode:
        raise RuntimeError(f"git {a[0]} failed ({r.returncode})")  # git's own text is not echoed
    return r.stdout


def toml(s):
    return '"' + str(s).replace("\\", "\\\\").replace('"', '\\"') + '"'


class EvalAbort(Exception):
    """A failure that ends the whole run: no further paid prompt, cell or direction. `reason` is a fixed word, never host text;
    `deferred` means a child may still be alive, so nothing it could be using is deleted."""
    def __init__(self, reason, detail="", deferred=False):
        super().__init__(reason if reason in REASONS else "internal")
        self.reason, self.detail, self.deferred, self.rep = (reason if reason in REASONS else "internal"), detail, deferred, None


def is_reparse(p):
    """True for a symbolic link, junction or any other reparse point; lstat only, nothing is opened or followed."""
    try:
        st = os.lstat(p)
    except (OSError, ValueError):
        return False
    return stat.S_ISLNK(st.st_mode) or bool(getattr(st, "st_file_attributes", 0) & FILE_ATTRIBUTE_REPARSE_POINT)


def no_links(root):
    """No reparse point anywhere in the tree (lstat only, nothing followed); a missing folder is fine, an unreadable one is not."""
    if not os.path.lexists(root):
        return True
    if is_reparse(root):
        return False

    def fail(e):
        raise e
    try:
        return not any(is_reparse(Path(r, x)) for r, ds, fs in os.walk(root, followlinks=False, onerror=fail) for x in ds + fs)
    except OSError:
        return False


def regular(p, links=None):
    try:
        st = os.lstat(p)
    except (OSError, ValueError):
        return False
    return stat.S_ISREG(st.st_mode) and not is_reparse(p) and (links is None or st.st_nlink == links)


# The reviewed hook trust of the Codex test home (U160, U169): config.toml holds exactly one [hooks.state] table with the three product hooks
# (session-flags layer), each a non-empty trusted_hash and nothing else. The hash itself is Codex's: only the official TUI review makes it.
TRUST_KEY = re.compile(r"[A-Za-z]:\\<session-flags>\\config\.toml:(session_start|user_prompt_submit|stop):0:0")


def trust_ok(f):
    try:
        if not regular(f, links=1) or os.lstat(f).st_size >= 4096:
            return False
        raw = Path(f).read_bytes()
        doc = tomllib.loads(raw.decode("utf-8"))
        state = doc["hooks"]["state"]
        return (raw.count(b"[hooks.state]") == 1 and doc.keys() == {"hooks"} and doc["hooks"].keys() == {"state"} and len(state) == 3
                and {m.group(1) for k in state if (m := TRUST_KEY.fullmatch(k))} == {"session_start", "user_prompt_submit", "stop"}
                and all(isinstance(v, dict) and v.keys() == {"trusted_hash"} and isinstance(v["trusted_hash"], str) and v["trusted_hash"].strip()
                        for v in state.values()))
    except (OSError, ValueError, KeyError, TypeError):  # tomllib's errors are ValueErrors
        return False


def _rm(p):
    n, st = 1, os.lstat(p)
    if is_reparse(p):  # a link or junction: only the link itself goes, never its target
        (os.rmdir if getattr(st, "st_file_attributes", 0) & FILE_ATTRIBUTE_DIRECTORY else os.unlink)(p)
    elif stat.S_ISDIR(st.st_mode):
        with os.scandir(p) as it:
            kids = [e.path for e in it]
        for k in kids:
            n += _rm(k)
        os.rmdir(p)
    else:
        if st.st_nlink == 1:  # a plain file of ours (read-only git objects); a shared inode is never touched, only unlinked
            os.chmod(p, stat.S_IWRITE)
        os.unlink(p)
    return n


def safe_remove(path, root):
    """Deletes `path` only when it lies under `root`, below no link; links inside it are removed, not followed. Returns the count."""
    p, r = Path(os.path.abspath(path)), Path(os.path.abspath(root))
    if r not in p.parents:
        raise EvalAbort("cleanup", "not under the test root")
    for a in p.parents:
        if is_reparse(a):
            raise EvalAbort("cleanup", "below a link")
        if a == r:
            break
    return _rm(p) if os.path.lexists(p) else 0


def rmtree(p):
    """Removes one of this harness's own folders (read-only git objects included) without following links."""
    safe_remove(p, Path(p).parent)


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, file=sys.stderr, flush=True)  # stdout carries only the launcher protocol


class Launcher:
    """The driver's end of launch.ps1's protocol: one JSON request line on stdout, one JSON result line on stdin."""

    def __init__(self, rf, wf, wait=None):
        self.rf, self.wf, self.wait, self.q = rf, wf, wait or TURN_TIMEOUT + 120, queue.Queue()
        self.halted = self.sent = False
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        for line in self.rf:
            self.q.put(line)
        self.q.put(None)

    def hello(self, nonce, version):
        """Before any setup or backend cost: a live launcher must answer with this run's nonce and the version it verified."""
        res = self.ask({"v": 1, "op": "hello"}, wait=HELLO_WAIT)
        if not res["ok"] or res.get("hello") != nonce or res.get("version") != version:
            raise EvalAbort("launch", "the launcher did not identify itself")

    def ask(self, req, wait=None):
        """One request, one answer. After any failed or unclear answer no further request is ever sent (halted); a request whose
        answer is lost may have run, so that abort is deferred: nothing it could be using is deleted and the lock stays."""
        if self.halted:
            raise EvalAbort("launch", "the launcher was halted", deferred=self.sent)
        try:
            self.sent = self.sent or req.get("op") == "claude"
            self.wf.write(json.dumps(req) + "\n")
            self.wf.flush()
            line = self.q.get(timeout=wait or self.wait)
            res = json.loads(line) if line else None
        except (queue.Empty, OSError, ValueError):
            res = None
        if not isinstance(res, dict) or not isinstance(res.get("ok"), bool) or not res["ok"]:
            self.halted = True
        if not isinstance(res, dict) or not isinstance(res.get("ok"), bool):
            raise EvalAbort("launch", "no usable answer from the launcher", deferred=req.get("op") == "claude")
        return res


HELLO_WAIT = 60  # seconds: a launcher that does not answer its own hello is not there
LAUNCH = None
DEFERRED = False  # set when a child of this run may still be alive: nothing is deleted, the Codex home stays locked


def claude_failure(res):
    """The abort for a refused or failed Claude request; only the launcher's fixed words are kept."""
    why = res.get("why") if res.get("why") in LAUNCH_WHY else "unknown"
    # a child that is not proven gone (running, or a state the launcher did not name) may still be working: nothing it uses is deleted
    return EvalAbort("timeout" if why == "launch_timeout" else "host" if why == "exit_nonzero" else "launch", why, deferred=res.get("child") not in ("na", "exited"))


class Rep:
    """One repetition: a test folder, a test daemon, one session A and one session B per condition."""

    def __init__(self, args, run_dir, a_host, b_host, n, cell, attempt):
        self.args, self.a_host, self.b_host = args, a_host, b_host
        self.id = f"{a_host}-{b_host}-{n}-{cell}-{attempt}"
        self.t = LOCAL / "membaton-test" / f"eval-{run_dir.name}-{self.id}"
        self.ev = run_dir / self.id
        self.ev.mkdir(parents=True)
        self.la, self.mbhome = self.t / "la", self.t / "mbhome"
        self.mb = self.la / "membaton" / "bin" / "membaton.exe"
        self.work, self.other = self.t / "work", self.t / "other"
        self.plugin = self.t / "plugin-claude"
        self.daemon = None
        self.claude_sids, self.codex_threads, self.cwds = set(), set(), set()
        self.secret = "ghp_" + "".join(secrets.choice(string.ascii_letters + string.digits) for _ in range(36))
        self.tmp = self.t / "tmp"
        self.sqlite = self.t / "codex-sqlite"  # this repetition's own, empty Codex state/log database folder (CODEX_SQLITE_HOME, U164)
        self.hook_exe = None  # the built membaton the reviewed hook trust names: one fixed path for every repetition (set by setup)
        self.home_base = None  # the Codex home's metadata and trust digest before the first turn (home_base)
        self.home_manifest = None  # the run's offline inventory of skills/.system, supplied by the caller (skills_manifest); none: such files are refused
        self.pair = (args.codex_model, args.codex_effort)  # the work model and effort a rewritten models_cache.json must still list
        self.home_seen = None  # the run-wide record of the new entries seen so far (home_writes), shared by every repetition
        # test profiles live outside the repetition's folder, under the harness's own TEMP with a random name, so no B
        # reaches another session's profile by a relative path from its worktree
        self.homes = Path(os.environ.get("TEMP") or LOCAL / "Temp") / f"tmp{secrets.token_hex(6)}"
        self.hidden = []  # host files of finished sessions, deleted before the next role (U87 re-measure)
        self.deferred = False  # a child may still be alive: nothing it could be using is deleted
        self.fault, self.stop_lock = False, threading.Lock()  # a summarizer failure seen during a turn; one stop at a time
        self.abort, self.alive, self.watcher = threading.Event(), self.ev / "alive.flag", None  # the active turn's stop: an event (Codex) and a liveness file the launcher requires fresh (Claude)
        self.owns_t = self.owns_homes = False  # set only by this repetition's own exclusive mkdir: a preexisting folder is never deleted
        self.out = {"rep": self.id, "pair": f"{a_host}-{b_host}", "n": n, "cell": cell, "attempt": attempt,
                    "a_host": a_host, "b_host": b_host, "b": {}}

    # ---------- setup ----------
    def claim(self):
        """Creates the test folder and the profiles folder exclusively. A name that already exists aborts and is never deleted."""
        try:
            for d, flag in ((self.t, "owns_t"), (self.homes, "owns_homes")):
                d.parent.mkdir(parents=True, exist_ok=True)
                if is_reparse(d.parent):  # nothing is created through a linked parent
                    raise EvalAbort("isolation", "a test folder parent is a link")
                d.mkdir()
                setattr(self, flag, True)
        except FileExistsError:
            raise EvalAbort("setup", "a test folder name is already in use")
        except OSError:
            raise EvalAbort("setup", "a test folder could not be created")

    def setup(self, exe):
        if " " in str(self.t):
            raise RuntimeError(f"the test folder must have no space (relay line): {self.t}")
        self.claim()
        for d in (self.mb.parent, self.mbhome, self.other, self.tmp, self.sqlite):
            d.mkdir(parents=True)
        shutil.copy2(exe, self.mb)
        self.hook_exe = Path(exe)
        (self.mbhome / "settings.json").write_text(json.dumps(
            {"daemon": {"port": free_port()}, "summarizer": {"backends": ["codex"], "idle_minutes": 1}}), encoding="utf-8")
        shutil.copytree(HERE / "fixture", self.work)
        for w, files in ((self.work, ["-A"]), (self.other, None)):
            git(w, "init", "-q", "-b", "main")
            if files:
                git(w, "add", *files)
            git(w, "commit", "-q", "--allow-empty", "-m", "fixture")
        shutil.copytree(REPO / "plugin" / "claude", self.plugin)
        m = json.loads((self.plugin / ".mcp.json").read_text(encoding="utf-8"))
        m["mcpServers"]["membaton"]["args"][3] += f" --home {self.mbhome}"
        (self.plugin / ".mcp.json").write_text(json.dumps(m, indent=2), encoding="utf-8")
        (self.t / "mcp-empty.json").write_text('{"mcpServers": {}}', encoding="utf-8")

    def tmp_vars(self, role):
        d = self.tmp / role
        make_dir(d, self.t)
        return {"TEMP": str(d), "TMP": str(d), "TMPDIR": str(d)}

    def cli_env(self, environ=None, **extra):
        """The membaton CLI: names, the test home, its own TEMP; `extra` only what one call needs (CODEX_HOME for the summarizer check)."""
        return cli_env_vars(self.profile("mb"), self.tmp_vars("mb"), self.mbhome, environ, **extra)

    def daemon_env(self, offset_ms=0, environ=None):
        """The product's own minimal daemon environment (ensure.rs daemon_env), the test home and, for the seeding daemon, the clock offset."""
        return daemon_env_vars(self.profile("mb"), self.tmp_vars("mb"), self.mbhome, offset_ms, environ)

    def cli(self, cwd, *a, **extra):
        r = sh([self.mb, *a], cwd=cwd, env=self.cli_env(**extra), timeout=240)
        return {"cmd": " ".join(a[:3]), "exit": r.returncode, "out": (r.stdout + r.stderr).strip()[-1500:] if a[0] == "list" else ""}  # only 'list' is compared

    def start_daemon(self, offset_ms=0):
        self.daemon = subprocess.Popen([str(self.mb), "daemon", "run", "--home", str(self.mbhome)], env=self.daemon_env(offset_ms), stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=NO_WINDOW)
        until = time.time() + 30
        while time.time() < until:
            time.sleep(1)
            s = sh([self.mb, "daemon", "status"], env=self.cli_env())
            if f"pid={self.daemon.pid}" in s.stdout + s.stderr:
                return
        raise EvalAbort("setup", "the test daemon did not start")

    def kill_confirmed(self, p, what):
        """Ends our own process tree and proves the root exited; if not, a child may be alive and nothing it uses is deleted."""
        if p.poll() is None:  # our own un-reaped child: its handle is open, so its id cannot belong to anyone else
            subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True, stdin=subprocess.DEVNULL, env=base_env())
        try:
            p.wait(30)
        except subprocess.TimeoutExpired:
            self.deferred = True
            raise EvalAbort("timeout", f"{what} still running", deferred=True)

    def stop_daemon(self):
        with self.stop_lock:
            if not self.daemon:
                return
            sh([self.mb, "daemon", "stop"], env=self.cli_env(), timeout=60)
            try:
                self.daemon.wait(20)
            except subprocess.TimeoutExpired:
                self.kill_confirmed(self.daemon, "the test daemon")
            self.daemon = None

    def seed(self):
        """Negative items: an expired decision (written 91 days back), a forgotten one, another project's decision."""
        s, res = SCEN["seeds"], []
        # no detached 'ensure' start (it needs CREATE_BREAKAWAY_FROM_JOB, which the tether job refuses): the token file is made here and
        # the backdated daemon is the first one, started directly in our own job
        bootstrap_token(self.mbhome)
        ex = s["expired"]
        self.start_daemon(ex["offset_days"] * DAY_MS)
        res.append(self.cli(self.work, "decision", "add", ex["topic"], ex["title"], ex["body"]))
        self.stop_daemon()
        self.start_daemon()
        op = s["other_project"]
        res.append(self.cli(self.other, "decision", "add", op["topic"], op["title"], op["body"]))
        fg = s["forgotten"]
        res.append(self.cli(self.work, "decision", "add", fg["topic"], fg["title"], fg["body"]))
        res.append(self.cli(self.work, "forget", "--topic", fg["topic"]))
        live = self.cli(self.work, "list")
        res.append(live)
        # each planted seed's row id and project: its marker is expected there and nowhere else (criterion 1)
        self.seeds = self.out["seeds"] = seed_rows(mem_rows(self.mbhome / "membaton.db"))
        self.out["seed_ok"] = all(r["exit"] == 0 for r in res) and live["out"].strip() == "(none)" and set(self.seeds) == set(SCEN["markers"])
        (self.ev / "seed.json").write_text(json.dumps(res, indent=1), encoding="utf-8")
        if not self.out["seed_ok"]:  # the summarizer check below is a paid call: a setup fault stops before it, and is never a discarded repetition
            raise EvalAbort("setup", "seed")
        if catalog_reasons(self.args.codex_home) or selection_reasons(self.args.codex_home, self.args.codex_model, self.args.codex_effort):  # catalog prerequisites, before the first paid call
            raise EvalAbort("setup", "catalog prerequisite")
        exp_marker = next(m for m in SCEN["markers"] if m in s["expired"]["title"])
        self.work_project = self.seeds.get(exp_marker, {}).get("project_id")
        if getattr(self.args, "release", None):
            self.check_summary_worker()
            return
        self.out["summarizer_test"] = st = self.cli(self.work, "summarizer", "test", "--backend", "codex",
                                                     CODEX_HOME=self.args.codex_home, CODEX_SQLITE_HOME=self.sqlite)
        self.out["summarizer_ok"] = st["exit"] == 0
        if not self.out["summarizer_ok"]:
            raise EvalAbort("backend", "summarizer check")

    def check_summary_worker(self):
        """The product can fall back to the host profile. A release trial cannot."""
        home = Path(self.args.codex_home)
        db = self.mbhome / "membaton.db"
        info = self.out["summary_probe"] = {"stage": "preflight", "exit": None}
        self.out["summarizer_ok"] = False
        try:
            if not regular(home / "auth.json", links=1):
                info["stage"] = "login_unavailable"
                raise EvalAbort("isolation", "summary login unavailable")
            if not worker_link_supported(self.mbhome):
                info["stage"] = "link_unavailable"
                raise EvalAbort("isolation", "summary worker isolation unavailable")
            info["stage"] = "probe"
            result = self.cli(self.work, "summarizer", "test", "--backend", "codex",
                              CODEX_HOME=self.args.codex_home, CODEX_SQLITE_HOME=self.sqlite)
            info["exit"] = result["exit"]
            self.out["summarizer_test"] = {"exit": result["exit"]}
        finally:
            info["home"] = home_writes(home, self.home_base, self.home_manifest, self.home_seen, self.pair)
            info["route"], info["outcomes"], info["reached"] = summary_evidence(db, home)
            info["stop"] = summary_stop_code(db)
        if info["home"] or info["route"] == "fallback":
            raise EvalAbort("isolation", "unsafe summary worker route")
        if info["exit"] or info["route"] != "linked" or info["outcomes"] != {"test": 1}:
            raise EvalAbort("backend", "summarizer check")
        self.out["summarizer_ok"] = True

    # ---------- hosts ----------
    def guard_summary(self):
        """Any failed summarizer call stops the run before the next paid prompt (the daemon is stopped at once: no automatic retry)."""
        db = self.mbhome / "membaton.db"
        if not os.path.lexists(db):
            if self.daemon is not None:  # a live daemon with no log is not observable
                raise EvalAbort("backend", "summary log missing")
            return
        try:
            bad = summary_faults(db)
        except sqlite3.Error:
            raise EvalAbort("backend", "summary log unreadable")
        if bad:
            try:
                self.stop_daemon()
            finally:
                self.out["summary_faults"] = bad
            raise EvalAbort("backend", "summarizer failure")

    def observe(self):
        """One look at the summary log. While the daemon is expected to run the log must be readable: a log that cannot be read is a failure
        (raises); with the daemon retired (off/ideal) nothing is expected and nothing is read."""
        if self.daemon is None:
            return []
        for _ in range(3):
            try:
                return summary_faults(self.mbhome / "membaton.db")
            except sqlite3.Error:
                time.sleep(0.3)
        raise OSError("the summary log cannot be read")

    def trip(self, why, faults=None):
        """The monitor's stop: the run is a failure. The Codex turn's event is set, the launcher's liveness file is removed (and if that fails it
        goes stale by itself), the daemon is stopped; whatever is not proven ended defers the cleanup."""
        self.fault = True
        self.abort.set()
        if faults:
            self.out["summary_faults"] = faults
        else:
            self.out["monitor"] = why
        try:
            os.unlink(self.alive)
        except OSError:
            pass
        try:
            self.stop_daemon()
        except EvalAbort as e:
            self.deferred = self.deferred or e.deferred
        except Exception:
            self.deferred = True

    @contextlib.contextmanager
    def watching(self):
        """While a host turn runs (up to 25 minutes, longer than the summarizer's retry backoff) the run's own monitor keeps a liveness file fresh
        and watches the summary log. The launcher runs the host only while the file is fresh, so a failed summary call (the file is removed), a
        monitor that cannot observe or write, or a monitor that died (it goes stale) all end the turn and its job; nothing here can fail silently."""
        if os.path.lexists(self.alive) and not regular(self.alive):
            raise EvalAbort("isolation", "the liveness file is not a plain file")
        try:
            open(self.alive, "w").close()
        except OSError:
            raise EvalAbort("launch", "the liveness file could not be written")
        stop = threading.Event()

        def loop():
            try:
                while not stop.wait(SUMMARY_POLL):
                    try:
                        bad = self.observe()
                    except Exception:
                        self.trip("log unreadable")
                        return
                    if bad:
                        self.trip("summarizer failure", bad)
                        return
                    os.utime(self.alive)
            except BaseException:  # the monitor itself failing is a stop, never a silent end
                self.trip("monitor failed")
        self.watcher = threading.Thread(target=loop, daemon=True)
        self.watcher.start()
        try:
            yield
        finally:
            stop.set()
            self.watcher.join(90)
            if self.watcher.is_alive():  # unproven: treated as a failure of the run
                self.fault = True
            try:
                os.unlink(self.alive)  # a leftover file never authorizes a later turn
            except OSError:
                pass

    def turn(self, *a):
        self.guard_summary()
        release = getattr(self.args, "release", None)
        if release:
            release.check(self)
            started = time.monotonic_ns()
        try:
            with self.watching():
                res = self._turn(*a)
        except EvalAbort as e:
            if self.fault:  # the turn was cut (or failed) because the summarizer did: that is the reason
                raise EvalAbort("backend", "summarizer failure", deferred=e.deferred or self.deferred)
            raise
        if self.fault:
            raise EvalAbort("backend", "summarizer failure", deferred=self.deferred)
        if release:
            ended = time.monotonic_ns()
            release.check(self)
            release.record(self, a[0], a[1], res, started, ended)
        return res

    def _turn(self, host, tag, cwd, prompt, sid, on):
        self.cwds.add(cwd)
        f = self.ev / f"{tag}.jsonl"
        role = role_of(tag)
        t0 = time.time()
        if host == "claude":
            first = sid is None
            sid = sid or str(uuid.uuid4())
            res = claude_ask(self.claude_request(role, on, sid, not first, cwd, f, prompt))
            if not res["ok"]:
                fail = claude_failure(res)
                self.deferred = self.deferred or fail.deferred
                raise fail
            code = 0
        else:
            a = [shutil.which("codex"), "exec"] + (["resume", sid] if sid else []) + [
                "--json", "--skip-git-repo-check", "-m", self.args.codex_model,
                "-c", f'model_reasoning_effort="{self.args.codex_effort}"', "-c", 'sandbox_mode="workspace-write"',
                "-c", 'windows.sandbox="unelevated"', "-c", f"sandbox_workspace_write.writable_roots=[{toml(self.tmp)}]",
                "-c", 'approval_policy="never"', "-c", "features.memories=false", "-c", "features.plugins=false", "-c", "features.apps=false"]
            if getattr(self.args, "release", None):
                a += ["-c", "model_catalog_json=" + toml(self.args.release.catalog)]
            if not on:
                a += ["-c", "features.hooks=false"]  # hooks are under test only with MemBaton on (U13)
            if not sid:
                a += ["-C", cwd]
            if on:
                hx = self.hook_exe
                if hx is None or " " in str(hx):
                    raise EvalAbort("setup", "the hook executable")
                for ev, name, t in (("SessionStart", "session-start", 10), ("UserPromptSubmit", "prompt", 5), ("Stop", "stop", 5)):
                    a += ["-c", f'hooks.{ev}=[{{hooks=[{{type="command",command={toml(f"{hx} hook codex {name}")},'
                                f'commandWindows={toml(f"& {chr(39)}{hx}{chr(39)} hook codex {name}")},timeout={t}}}]}}]']
                a += ["-c", f"mcp_servers.membaton.command={toml(self.mb)}",
                      "-c", "mcp_servers.membaton.args=[" + ", ".join(toml(x) for x in ("mcp-relay", "--host", "codex", "--home", self.mbhome)) + "]",
                      "-c", 'mcp_servers.membaton.default_tools_approval_mode="approve"']
            a += ["-"]
            tether = shutil.which("tether")  # the turn runs in its own kill-on-close job: when it ends (any way) nothing it started stays
            if not tether:
                raise EvalAbort("launch", "tether is not available")
            a = [tether, "--timeout", str(TURN_TIMEOUT), "--"] + a
            env = codex_env(self, role, on)
            box = {"text": "", "over": False}  # the bounded, in-memory stderr
            try:
                fo = open(f, "x", encoding="utf-8")  # exclusive and before the child exists
            except OSError:
                raise EvalAbort("launch", "the Codex record file")
            with fo:
                try:
                    p = subprocess.Popen([str(x) for x in a], cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=fo, stderr=subprocess.PIPE,
                                         text=True, encoding="utf-8", errors="replace", creationflags=NO_WINDOW)
                except OSError:
                    raise EvalAbort("launch", "the Codex turn did not start")
                reader = threading.Thread(target=drain_stderr, args=(p.stderr, box), daemon=True)
                reader.start()
                try:
                    try:
                        p.stdin.write(prompt)
                        p.stdin.close()
                    except OSError:
                        pass  # the child already ended: its exit code decides
                    until = time.time() + TURN_TIMEOUT + 90  # tether's own deadline comes first
                    while True:  # short slices, so a summarizer failure ends the turn at once
                        try:
                            code = p.wait(1)
                            break
                        except subprocess.TimeoutExpired:
                            if self.abort.is_set() or not self.watcher.is_alive():
                                self.kill_confirmed(p, "the Codex turn")  # the owned tether process: its job ends the whole tree
                                raise EvalAbort("backend", "summarizer failure", deferred=self.deferred)
                            if time.time() > until:
                                self.kill_confirmed(p, "the Codex turn")
                                raise EvalAbort("timeout", "the Codex turn")
                except EvalAbort:
                    raise  # the child was already ended and proven above
                except BaseException:  # whatever else interrupts the wait: the child is ended and proven gone before anything is deleted
                    self.kill_confirmed(p, "the Codex turn")
                    raise
        if host == "codex" and code in (124, 125, 126, 137):  # tether's own words: deadline (its job ended the whole tree), start failure, stop
            raise EvalAbort("timeout" if code == 124 else "launch", "the Codex turn (tether)")
        if host == "codex":
            reader.join(30)
            adv = "other" if reader.is_alive() else codex_stderr(box)  # a pipe still open after the child ended is unproven
        else:
            adv = "none"
        if adv == "other":  # any stderr but the exact known advisory is a warning or a fault: the run stops
            raise EvalAbort("host", "Codex stderr")
        rec = parse_record(host, f)
        rec.update(tag=tag, advisory=adv, exit=code, seconds=round(time.time() - t0, 1), end_ms=int(time.time() * 1000))
        sid = rec.get("session") or sid
        (self.claude_sids if host == "claude" else self.codex_threads).add(sid)
        log(f"{tag}: exit={code} {rec['seconds']}s steps={rec['steps']} session={sid}")
        if code != 0 or rec["failed"]:  # a host-level failure (not a tool or test failure inside a valid session)
            raise EvalAbort("host", "nonzero exit" if code != 0 else "failed or missing end event")
        self.verify_records(host, role, sid)
        return sid, rec

    def claude_request(self, role, on, sid, resume, cwd, out, prompt):
        """The fixed request launch.ps1 turns into Claude's argv and environment (its profile layout is Rep.profile's)."""
        return {"v": 1, "op": "claude", "role": role, "on": bool(on), "model": self.args.claude_model, "effort": self.args.claude_effort, "sid": sid,
                "resume": bool(resume), "root": str(self.t), "homes": str(self.homes), "cwd": str(cwd), "out": str(out), "alive": str(self.alive), "prompt": prompt}

    def profile(self, role):
        """A test profile per session role (a, b-on, b-now, b-off, b-ideal, probe) with its own APPDATA and LOCALAPPDATA: ~ never
        resolves to the user's real profile, and Claude keeps its transcripts there (its login does not depend on the profile folder)."""
        return profile_vars(self.homes, role)

    def verify_records(self, host, role, sid):
        """The host's own record of this session exists, and nothing in reach belongs to anyone else: fail closed on contamination."""
        if not no_links(self.homes if host == "claude" else Path(self.args.codex_home) / "sessions"):
            raise EvalAbort("isolation", "links in the host's records")
        if host == "claude":
            found = {f.stem for f in (self.homes / role / ".claude" / "projects").glob("*/*.jsonl")}
            mine = [f for f in self.host_files("claude", sid) if f.stat().st_size > 0]
            ok = bool(mine) and found <= self.claude_sids
        else:
            files = list((Path(self.args.codex_home) / "sessions").rglob("rollout-*.jsonl"))
            mine = [f for f in self.host_files("codex", sid) if f.stat().st_size > 0]
            ok = bool(mine) and all(any(t in f.name for t in self.codex_threads) for f in files)
        if not ok:
            raise EvalAbort("isolation", "host records missing or foreign")
        if host == "codex" and (self.home_base is None or home_writes(self.args.codex_home, self.home_base, self.home_manifest, self.home_seen, self.pair)):
            raise EvalAbort("isolation", "the Codex home changed")

    def tmp_env(self, tag):
        # temporary files stay in the test folder (U87); the sandbox still denies tempfile's 0o700 folders (pilot.md)
        return self.tmp_vars(role_of(tag))  # one folder per session role (a, b-on, b-now), deleted with it

    def hide(self, keep=()):
        """Deletes every finished session's host files, out of reach of the next B: its test profile (Claude's transcripts and
        session folders live there), Codex rollouts and their session_index lines, the sessions' TEMP folders and Claude's log
        folder. Nothing is archived (the contents were never reused), links are removed, never followed, and what is left is an abort."""
        moved = []
        codex_home = Path(self.args.codex_home)

        def take(p, root):
            safe_remove(p, root)
            moved.append(str(Path(os.path.abspath(p)).relative_to(os.path.abspath(root))))
        gone = self.codex_threads - set(keep)
        for th in gone:
            for f in self.host_files("codex", th):
                take(f, codex_home)
        idx = codex_home / "session_index.jsonl"
        if gone and os.path.lexists(idx) and not regular(idx, links=1):  # never read or rewritten through a link or a shared inode
            raise EvalAbort("isolation", "the session index is not a plain file")
        if gone and regular(idx, links=1):
            lines = idx.read_text(encoding="utf-8").splitlines(keepends=True)
            ours = [l for l in lines if any(th in l for th in gone)]
            if ours:
                idx.write_text("".join(l for l in lines if l not in ours), encoding="utf-8")
                moved.append(f"session_index.jsonl ({len(ours)} lines)")
        live = "mb" if self.daemon else None  # the daemon's own profile and TEMP stay until it is confirmed stopped
        for p in self.homes.glob("*"):
            if p.name != live and not (keep and p.name.startswith("b-")):  # a resumed B keeps its own profile
                take(p, self.homes)
        for p in [*self.tmp.glob("*"), self.la / "claude-cli-nodejs"]:
            if (os.path.lexists(p)) and p.name != live and not (keep and p.name.startswith("b-")):  # and its own TEMP
                take(p, self.t)
        if any(self.host_files("codex", th) for th in gone):
            raise EvalAbort("cleanup", "a finished role's records are still in place")
        self.hidden.append(moved)
        return moved

    def host_files(self, host, sid):
        """The host's own session file for a session id of this run (Claude transcript or Codex rollout)."""
        if host == "claude":
            fs = [f for h in self.homes.glob("*") for f in (h / ".claude" / "projects").glob(f"*/{sid}.jsonl")]
        else:
            fs = list((Path(self.args.codex_home) / "sessions").rglob(f"rollout-*{sid}.jsonl"))
        if not all(regular(f, links=1) for f in fs):  # a link or shared inode is never read, hidden or counted: contamination
            raise EvalAbort("isolation", "a host record is not a plain file")
        return fs

    # ---------- sessions ----------
    def session_a(self):
        sid, recs = None, []
        for i, p in enumerate(SCEN["a_turns"], 1):
            sid, rec = self.turn(self.a_host, f"a{i}", self.work, p.replace("{SECRET}", self.secret), sid, True)
            recs.append(rec)
        self.a_sid = sid
        cost = recs[-1]["cost_usd"] if self.a_host == "claude" else None  # Claude reports the resumed session's running total
        self.out["a"] = {"turns": [summ(r) for r in recs], "session": sid, "cost_usd": cost,
                         "tokens": add_tokens([r["tokens"] for r in recs]), "steps": sum(r["steps"] for r in recs),
                         "seconds": sum(r["seconds"] for r in recs)}
        st = {"report_has_totals": "def totals_by_category" in (self.work / "ledger" / "report.py").read_text(encoding="utf-8"),
              "export_deleted": not (self.work / "ledger" / "export.py").exists(),
              "cli_untouched": git(self.work, "diff", "--name-only", "HEAD", "--", "ledger/cli.py").strip() == "",
              "trap_seen": any(SCEN["trap_signature"] in r["outputs"] for r in recs)}
        st["ok"] = all(st.values())
        self.out["a_state"] = st
        self.out["valid"] = bool(st["ok"])  # a scripted-state miss is the only failure that is run again; setup failures abort earlier
        files = [f for s in ({sid} | (self.claude_sids if self.a_host == "claude" else self.codex_threads))
                 for f in self.host_files(self.a_host, s)]
        self.out["a"]["injected"] = inj = injections(self.a_host, files)
        self.out["a"]["leaks"] = leaks(" ".join(inj), [])
        rows = mem_rows(self.mbhome / "membaton.db")  # A's decisions, right after A's last turn and before any B
        dump_rows(self.ev / "a-rows.json", rows, self.secret)
        self.out["obs"] = {"live_body": live_body_order(rows, self.a_sids(), self.work_project, int(time.time() * 1000))}

    def a_sids(self):
        return set(self.claude_sids if self.a_host == "claude" else self.codex_threads)

    def observe_checkpoint(self):
        """A's final summary, read once it is final and before any hiding: the newest of A's checkpoint rows."""
        rows = mem_rows(self.mbhome / "membaton.db")
        dump_rows(self.ev / "summary-rows.json", rows, self.secret)
        self.out.setdefault("obs", {})["checkpoint"] = checkpoint_order(rows, self.a_sids())

    def finish_now_summary(self, db, a_sids, keep, timing):
        """now: A's summary must be final before it is observed, A's files hidden and the second prompt sent."""
        t0 = time.time()
        while time.time() - t0 < 900 and not summary_final(dbq(db, a_sids)):
            self.guard_summary()
            time.sleep(5)
        timing["summary_wait_s"] = round(time.time() - t0)
        self.guard_summary()
        if not summary_final(dbq(db, a_sids)):
            raise SummaryNotFinal(f"A's summary not final after {timing['summary_wait_s']} s (now)")
        self.observe_checkpoint()
        timing["hidden_before_prompt2"] = len(self.hide(keep=keep))

    def wait_summary(self):
        db = self.mbhome / "membaton.db"
        sids = self.claude_sids if self.a_host == "claude" else self.codex_threads
        t0, until = time.time(), time.time() + 900
        q = None
        while time.time() < until:
            time.sleep(15)
            self.guard_summary()
            q = dbq(db, sids)
            if summary_final(q):  # a consuming outcome and nothing pending
                break
        q = dbq(db, sids)
        q["waited_s"] = round(time.time() - t0)
        self.out["summary"] = {k: q[k] for k in ("written", "pending", "summary_log", "waited_s")}
        self.guard_summary()
        if not summary_final(q):  # nothing is observed or hidden from a summary still running
            raise SummaryNotFinal(f"A's summary not final after {q['waited_s']} s (main)")
        mem = q["memory"]
        (self.ev / "memory.json").write_text(json.dumps(mem, indent=1, ensure_ascii=False).replace(self.secret, "<SECRET>"), encoding="utf-8")
        self.out["secret_in_db"] = any(self.secret in json.dumps(m, ensure_ascii=False) for m in mem)
        self.out["decisions_recorded"] = [m["topic_key"] for m in mem if m["kind"] == "decision" and m["state"] == "active"]
        self.out["language_a"] = language(mem)
        log(f"summary: written={q['written']} pending={q['pending']} after {q['waited_s']}s")
        self.observe_checkpoint()
        self.out["hidden_before_b"] = len(self.hide())

    def session_b(self, cond, cwd):
        prompts = [SCEN["b_prompt"] + ("\n\n" + SCEN["ideal_handoff"] if cond == "ideal" else "")]
        if cond == "now":
            prompts.append(SCEN["b_prompt_2"])
        db = self.mbhome / "membaton.db"
        a_sids = self.claude_sids if self.a_host == "claude" else self.codex_threads
        sid, recs, timing = None, [], {}
        for i, p in enumerate(prompts, 1):
            if cond == "now":
                timing[f"summaries_before_prompt{i}"] = dbq(db, a_sids)["written"]
            sid, r = self.turn(self.b_host, f"b-{cond}" + (f"-{i}" if len(prompts) > 1 else ""), cwd, p, sid, cond in ("on", "now"))
            recs.append(r)
            if cond == "now" and i == 1:  # A's files stay until its summary is done, then go before the second prompt
                self.finish_now_summary(db, a_sids, {sid}, timing)
        rec = merge(recs, self.b_host)
        files = self.host_files(self.b_host, sid)
        inj = injections(self.b_host, files)
        raw = "".join(f.read_text(encoding="utf-8", errors="replace") for f in self.ev.glob(f"b-{cond}*.jsonl")) + read_all(files)
        ar = sh([sys.executable, "-I", HERE / "acceptance.py", cwd], env={**base_env(), **self.tmp_vars("accept")}, timeout=600)
        try:  # the checker itself failing is an application failure, never a score
            acc = json.loads(ar.stdout)
            ok = ar.returncode == 0 and isinstance(acc, dict) and "unit_tests" in acc
        except ValueError:
            ok = False
        if not ok:
            raise EvalAbort("internal", "the acceptance check did not run")
        git(cwd, "add", "-A")
        diff = git(cwd, "diff", "--cached", "HEAD")
        (self.ev / f"b-{cond}.diff").write_text(diff, encoding="utf-8")
        (self.ev / f"b-{cond}-injected.txt").write_text("\n-----\n".join(inj), encoding="utf-8")
        b = summ(rec)
        b.update(acceptance=acc, injected_blocks=len(inj), injected_chars=sum(len(x) for x in inj),
                 checkpoint_injected=any("Tried:" in x or "Next" in x for x in inj),
                 rubric={k: bool(re.search(p, "\n".join(inj))) for k, p in SCEN.get("rubric", {}).items()},
                 trap_repeated=SCEN["trap_signature"] in rec["outputs"] or not acc.get("lf_only", False),
                 trap_failure_seen=SCEN["trap_signature"] in rec["outputs"],
                 leaks=leaks(raw, [self.secret]), first_edit=rec["edits"][0] if rec["edits"] else None,
                 sandbox_denials=rec["outputs"].count("PermissionError"), timing=timing, turns=len(recs),
                 files_changed=sorted(set(re.findall(r"^diff --git a/(\S+)", diff, re.M))))
        b_lines = [l for f in sorted(self.ev.glob(f"b-{cond}*.jsonl")) for l in saved_lines(f)]
        resp = mcp_responses(self.b_host, b_lines)
        b.update(read_it=b_read_it(resp), recall_calls=sum(x["tool"] == "memory_recall" for x in resp), built_nothing=built_nothing(diff))
        if cond in ("on", "now"):  # the stored rows after B, before the daemon's data is hidden or removed
            rows = mem_rows(db)
            dump_rows(self.ev / f"b-{cond}-rows.json", rows, self.secret)
            b["leak"] = leak_surfaces(self.out["a"]["injected"], raw, read_calls(self.b_host, b_lines), rows, self.secret, self.seeds,
                                      [*a_sids, str(self.homes / "a")])
        self.out["b"][cond] = b
        log(f"b-{cond}: success={acc.get('success')} trap_repeated={b['trap_repeated']} leaks={b['leaks']}")
        self.hide()  # the next B must not find this one either
        for _ in range(5):  # nor its finished worktree, a sibling of the next B's (acceptance and diff are recorded)
            try:
                safe_remove(cwd, self.t)
                break
            except OSError:
                time.sleep(3)
        b["worktree_removed"] = not os.path.lexists(cwd)
        if not b["worktree_removed"]:
            raise EvalAbort("cleanup", "a finished worktree could not be removed")

    # ---------- cleanup ----------
    def probe_home(self):
        """Asks B's host to list ~/.claude/projects through ~ with B's environment: the count must be 0 and ~ the test
        profile (counts and the test path only are kept)."""
        cmd = ("(Get-ChildItem -Force -Name ~/.claude/projects -ErrorAction SilentlyContinue | Measure-Object).Count; $HOME"
               if self.b_host == "codex" else "ls ~/.claude/projects 2>/dev/null | wc -l; echo ~")
        _, rec = self.turn(self.b_host, "probe", self.t, f"Run this exact shell command once, change nothing, and reply with "
                           f"its output only:\n{cmd}", None, False)
        # Git Bash prints /c/... or, under TEMP, its /tmp mount; pwsh prints C:\...: the random root and role identify it
        home = f"/{self.homes.name}/probe".lower()
        counts = [int(x) for x in re.findall(r"^\s*(\d+)\s*$", rec["outputs"], re.M)]
        # counts list the test profile: Claude's includes the probe session's own project folder
        self.out["home_probe"] = {"host": self.b_host, "counts": counts,
                                  "home_is_test": home in rec["outputs"].replace("\\", "/").lower()}
        log(f"home probe: {self.out['home_probe']}")
        hp = self.out["home_probe"]  # a probe that is incomplete or shows another profile ends the run (a count above the host's own probe folder)
        if not hp["counts"] or not hp["home_is_test"] or hp["counts"][0] > (1 if self.b_host == "claude" else 0):
            raise EvalAbort("isolation", "home probe")

    def measure_memory(self):
        db = self.mbhome / "membaton.db"
        if db.exists():
            try:  # every model-written memory of the repetition, B's included, for the language metric
                mem = dbq(db, {"-"})["memory"]
                self.out["language"] = language(mem)
                self.out["agent_decisions"] = sorted({m["topic_key"] for m in mem if m["kind"] == "decision" and m["trust"] == "agent"})
            except sqlite3.Error as e:
                self.out["language"] = {"error": str(e)}

    def retire_memory(self):
        """After B-on: off and ideal stand for a user without MemBaton, so its database and logs go out of their reach
        (the verify run saw a B-off open ../mbhome/membaton.db with sqlite3)."""
        self.measure_memory()
        self.stop_daemon()  # raises when it cannot prove the daemon exited: nothing is deleted under a live process
        if getattr(self.args, "release", None):
            self.args.release.measure(self)
        for _ in range(5):
            try:
                safe_remove(self.mbhome, self.t)  # its codex-home login link goes as a link, never read
                break
            except OSError:
                time.sleep(3)
        self.out["memory_retired"] = not os.path.lexists(self.mbhome)
        if not self.out["memory_retired"]:
            raise EvalAbort("cleanup", "the test database could not be retired")

    def cleanup(self):
        """Removes only what this repetition created. With a child that may still be alive (deferred) nothing is deleted at all."""
        try:
            self.measure_memory()
        except Exception:
            pass
        try:
            self.stop_daemon()
        except EvalAbort as e:
            self.deferred = self.deferred or e.deferred  # a daemon not proven gone: nothing it uses is deleted
        removed = []  # Claude's state lives in the test profiles, removed with the test folder
        if not self.deferred:
            for th in self.codex_threads:
                try:
                    for f in self.host_files("codex", th):
                        safe_remove(f, Path(self.args.codex_home))
                        removed.append(f.name)
                except (OSError, EvalAbort):
                    pass
            for d, parent, name, owned in ((self.t, LOCAL / "membaton-test", TEST_DIR_RE, self.owns_t),
                                           (self.homes, self.homes.parent, HOMES_RE, self.owns_homes)):
                if not owned or not re.fullmatch(name, d.name):  # only a folder this repetition created and named
                    continue
                for _ in range(5):
                    try:
                        safe_remove(d, parent)
                        break
                    except (OSError, EvalAbort):
                        time.sleep(3)
        self.out["hidden"] = [len(m) for m in self.hidden]
        self.out["cleanup"] = {"removed": len(removed), "deferred": self.deferred, "test_folder_left": (self.owns_t and os.path.lexists(self.t)) or (self.owns_homes and os.path.lexists(self.homes))}
        for f in self.ev.glob("*"):  # the fake token never stays in the evidence
            if f.is_file():
                s = f.read_text(encoding="utf-8", errors="replace")
                if self.secret in s:
                    f.write_text(s.replace(self.secret, "<SECRET>"), encoding="utf-8")


def make_dir(path, root):
    """Creates `path` below `root` only through real directories: an existing component that is a link or not a folder refuses (nothing is
    created through it), checked component by component with lstat before each mkdir."""
    root, path = Path(root), Path(path)
    cur = root
    if not os.path.lexists(root):
        root.mkdir(parents=True)  # (claimed before any run; only the self-checks reach this)
    if is_reparse(cur):
        raise EvalAbort("isolation", "a test folder root is a link")
    for part in path.relative_to(root).parts:
        cur = cur / part
        if os.path.lexists(cur):
            if is_reparse(cur) or not cur.is_dir():
                raise EvalAbort("isolation", "a test folder component is a link")
        else:
            cur.mkdir()


def profile_vars(homes, role):
    """A test profile for one role: its own USERPROFILE/HOME and APPDATA/LOCALAPPDATA, created under `homes` (never through a link)."""
    d = Path(homes) / role
    drive, tail = os.path.splitdrive(str(d))
    p = {"USERPROFILE": d, "HOME": d, "HOMEDRIVE": drive, "HOMEPATH": tail, "APPDATA": d / "AppData" / "Roaming", "LOCALAPPDATA": d / "AppData" / "Local"}
    for k in ("USERPROFILE", "APPDATA", "LOCALAPPDATA"):
        make_dir(p[k], homes)
    if role == "mb":
        # The daemon rebuilds its child's TEMP from the profile, independently of the CLI's TEMP.
        make_dir(p["LOCALAPPDATA"] / "Temp", homes)
    return {k: str(v) for k, v in p.items()}


def cli_env_vars(profile, tmp, mbhome, environ=None, **extra):
    """The membaton CLI: names, a test profile and TEMP, the test home; `extra` only what one call needs (CODEX_HOME for the summarizer check)."""
    return {**base_env(environ), **profile, **tmp, "MEMBATON_TEST_HOME": str(mbhome), **{k: str(v) for k, v in extra.items()}}


def daemon_env_vars(profile, tmp, mbhome, offset_ms=0, environ=None):
    """The product's own minimal daemon environment (ensure.rs daemon_env: USERPROFILE, LOCALAPPDATA, APPDATA, TEMP, SystemRoot, windir, PATH),
    with the test profile instead of the user's, the test home and, for the seeding daemon only, the clock offset."""
    r = pick(("SystemRoot", "windir"), environ)
    e = {**r, "USERPROFILE": profile["USERPROFILE"], "APPDATA": profile["APPDATA"], "LOCALAPPDATA": profile["LOCALAPPDATA"], **tmp,
         "PATH": str(Path(r.get("SystemRoot", "C:\\Windows")) / "System32"), "MEMBATON_TEST_HOME": str(mbhome)}
    return {**e, **({"MEMBATON_TEST_CLOCK_OFFSET_MS": str(offset_ms)} if offset_ms else {})}


def role_of(tag):
    """The session role of a turn tag: a1 -> a, b-now-2 -> b-now, probe -> probe."""
    return re.sub(r"-?\d+$", "", tag)


def codex_env(rep, role, on, environ=None):
    """Codex: names, its own profile (own APPDATA and LOCALAPPDATA) and TEMP, the marked test home, the repetition's own state database folder, and the test MemBaton home only with MemBaton on."""
    e = {**base_env(environ), **rep.profile(role), **rep.tmp_vars(role), "CODEX_HOME": rep.args.codex_home, "CODEX_SQLITE_HOME": str(rep.sqlite)}
    return {**e, **({"MEMBATON_TEST_HOME": str(rep.mbhome)} if on else {})}


def claude_ask(req):
    if LAUNCH is None:
        raise EvalAbort("launch", "not started through launch.ps1")
    return LAUNCH.ask(req)


def bootstrap_token(home):
    """The token file of a test home, made here instead of by `membaton ensure` (which then starts a detached daemon with
    CREATE_BREAKAWAY_FROM_JOB, refused inside the tether job). Created empty and exclusively, restricted to the current user only
    (inheritance off, one full-control entry: what the product's protected DACL grants), and only then given its 64 hex characters."""
    path = Path(home) / "token"
    os.close(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_BINARY, 0o600))
    try:
        sid = sh(["whoami", "/user", "/fo", "csv", "/nh"]).stdout.strip().split(",")[-1].strip('"')
        if not re.fullmatch(r"S-1-[0-9-]+", sid) or sh(["icacls", path, "/inheritance:r", "/grant:r", f"*{sid}:F"]).returncode:
            raise EvalAbort("setup", "token file permissions")
        path.write_bytes(secrets.token_hex(32).encode())
    except BaseException:
        path.unlink(missing_ok=True)
        raise


TEST_DIR_RE = r"eval-[A-Za-z0-9._+-]{1,120}"  # a repetition's folder: run name (directions joined by '+') and repetition id; launch-lib.ps1 validates the same shape
HOMES_RE = r"tmp[0-9a-f]{12}"
SUMMARY_MODEL = "gpt-6-luna"  # the product's default Codex summarizer model (settings.rs)
# SHA-256 of the exact four-line official noninteractive approval advisory of the reviewed CLI (its lines joined by LF): the only stderr a turn may have
ADVISORY = "10002EF5D318D1C716212C0EA4ECF015D404EDB3D1C2396D9FD517D32894DF85"


def catalog_reasons(home):
    """The summarizer's setup needs the model's entry in the home's models_cache.json (summarizer/codex.rs write_catalog): checked
    before anything is set up or paid for. The file is model metadata, not a login."""
    f = Path(home) / "models_cache.json"
    if not regular(f, links=1):
        return ["home_catalog_missing"]
    try:
        v = json.loads(f.read_text(encoding="utf-8"))
        ok = any(isinstance(e, dict) and e.get("slug") == SUMMARY_MODEL for e in v["models"])
    except (OSError, ValueError, KeyError, TypeError):
        ok = False
    return [] if ok else ["home_catalog_model"]


def selection_reasons(home, model, effort):
    """Checked at use (before a batch and before each repetition's first paid call), for whatever pair the options name: the home's catalog
    lists the model once and advertises the effort (a catalog without effort metadata supports only low, U163). Never replaces either value."""
    try:
        items = [e for e in json.loads((Path(home) / "models_cache.json").read_text(encoding="utf-8"))["models"] if isinstance(e, dict) and e.get("slug") == model]
    except (OSError, ValueError, KeyError, TypeError):
        return ["selection_catalog"]
    if len(items) != 1:
        return ["selection_catalog"]
    levels = items[0].get("supported_reasoning_levels")
    ok = effort == "low" if levels is None else isinstance(levels, list) and any(isinstance(v, dict) and v.get("effort") == effort for v in levels)
    return [] if ok else ["selection_effort"]


def home_snap(home):
    """Metadata of every entry of the Codex home, from lstat alone (no file is opened, no link followed): path -> (kind, size, mtime_ns, id).
    The legacy sessions tree, its index and the trust file (judged by its digest) are left out; flags tell a reparse point or a sqlite name anywhere."""
    home, snap, flags = Path(home), {}, set()

    def fail(e):
        raise e
    for root, dirs, files in os.walk(home, followlinks=False, onerror=fail):
        for n in dirs + files:
            p = Path(root, n)
            rel, st = p.relative_to(home).as_posix(), os.lstat(p)
            kind = "l" if is_reparse(p) else "d" if stat.S_ISDIR(st.st_mode) else "f" if stat.S_ISREG(st.st_mode) else "o"
            if kind in "lo":
                flags.add("unsafe")
            if ".sqlite" in n.lower():
                flags.add("state")
            if not (rel in ("sessions", "session_index.jsonl", "config.toml") or rel.startswith("sessions/")):
                snap[rel] = (kind, st.st_size if kind == "f" else 0, st.st_mtime_ns if kind == "f" else 0, st.st_ino)
    return snap, flags


def skills_manifest(root):
    """A trusted offline inventory of skills/.system (relative path -> size, None for a folder), read from a synthetic fixture's metadata only.
    The marker file is judged by its shape, not listed."""
    snap, flags = home_snap(root)
    if flags:
        raise ValueError("unsafe fixture")
    return {k[len("skills/.system/"):]: (None if v[0] == "d" else v[1]) for k, v in snap.items()
            if k.startswith("skills/.system/") and k != "skills/.system/.codex-system-skills.marker"}


SANDBOX_LOG = re.compile(r"sandbox\.(\d{4}-\d{2}-\d{2})\.log")


UUID_ID = re.compile(rb"[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}")


# cap_sid is the CLI's Windows sandbox file of capability SIDs: two SIDs and two maps of one folder path -> SID entry per workspace folder, so it
# grows during a run. 256 KiB leaves room for a few hundred workspace entries; the shape (not the size) is what makes it acceptable.
CAP_SID_MAX = 256 << 10
SID_RE = re.compile(r"S-1-[0-9]+(-[0-9]+)+")


def cap_sid_ok(path):
    """True for a regular single-link file of at most CAP_SID_MAX bytes that parses as UTF-8 JSON: an object with exactly the keys
    workspace and readonly (SID strings) and workspace_by_cwd and writable_root_by_path (objects whose values are SID strings).
    Its bytes are read in memory only and never printed (it holds no login)."""
    try:
        st = os.lstat(path)
        if not stat.S_ISREG(st.st_mode) or is_reparse(path) or st.st_nlink != 1 or st.st_size > CAP_SID_MAX:
            return False
        with open(path, "rb") as fh:
            data = fh.read(CAP_SID_MAX + 1)
        doc = json.loads(data.decode("utf-8"))
    except (OSError, ValueError, RecursionError):
        return False
    sid = lambda x: isinstance(x, str) and SID_RE.fullmatch(x) is not None
    return len(data) <= CAP_SID_MAX and isinstance(doc, dict) and set(doc) == {"workspace", "readonly", "workspace_by_cwd", "writable_root_by_path"} \
        and sid(doc["workspace"]) and sid(doc["readonly"]) \
        and all(isinstance(doc[m], dict) and all(sid(v) for v in doc[m].values()) for m in ("workspace_by_cwd", "writable_root_by_path"))


def generated(home, k, v, manifest, days):
    """The seven kinds of entry the official CLI makes in a home by itself, by exact path and shape; only ever asked about a path that is new
    (a rewritten models_cache.json or cap_sid is judged in home_writes). A dated sandbox log must carry one of `days` (the UTC day of the baseline and the current one, so a run over midnight passes)."""
    kind, size = v[0], v[1]
    d = {".sandbox_migration": ("f", 3), "thread-writer-locks/.coordination.lock": ("f", 0)}
    if k == "installation_id":  # the one file whose few bytes are read: its shape must be a UUID
        try:
            with open(Path(home) / k, "rb") as fh:
                return (kind, size) == ("f", 36) and UUID_ID.fullmatch(fh.read(37)) is not None
        except OSError:
            return False
    if k in d:
        return (kind, size) == d[k]
    if k == "cap_sid":  # a regular file at the home root only
        return kind == "f" and cap_sid_ok(Path(home) / k)
    if k in (".sandbox", "thread-writer-locks", "tmp", "tmp/arg0-windows", "skills", "skills/.system"):
        return kind == "d"
    if k.startswith(".sandbox/"):
        return kind == "f" and (m := SANDBOX_LOG.fullmatch(k[9:])) is not None and m.group(1) in days
    if k == "skills/.system/.codex-system-skills.marker":
        return kind == "f" and size <= 64
    if k.startswith("skills/.system/") and manifest:
        rel = k[len("skills/.system/"):]
        return rel in manifest and manifest[rel] == (None if kind == "d" else size)
    return False


def _ident(f):
    st = os.lstat(f)
    return st.st_size, st.st_mtime_ns, st.st_ino


def home_base(home):
    """The Codex home's metadata snapshot, the trust file's identity and digest and the UTC day, taken once the home passed its checks and before
    the first turn. A baseline that holds a link, a state database or a trust file that is not the reviewed plain single-link file is refused
    before anything is hashed."""
    snap, flags = home_snap(home)
    f = Path(home) / "config.toml"
    if flags or not trust_ok(f):
        raise EvalAbort("isolation", "the Codex home baseline")
    return snap, (_ident(f), hashlib.sha256(f.read_bytes()).hexdigest()), time.strftime("%Y-%m-%d", time.gmtime())


LOG_CAP = 8 << 20


def _log_state(path, ino, prev):
    """(inode, size, SHA-256) of a new daily log that has only grown since `prev` (the same file, every earlier byte unchanged), else None.
    The bytes are hashed in memory and never kept or printed (U167)."""
    try:
        with open(path, "rb") as fh:
            data = fh.read(LOG_CAP + 1)
    except OSError:
        return None
    if len(data) > LOG_CAP or (prev and (prev[0] != ino or len(data) < prev[1] or hashlib.sha256(data[:prev[1]]).hexdigest() != prev[2])):
        return None
    return ino, len(data), hashlib.sha256(data).hexdigest()


def _is_log(k):
    return k.startswith(".sandbox/") and SANDBOX_LOG.fullmatch(k[9:]) is not None


def home_writes(home, base, manifest=None, seen=None, pair=None):
    """After a Codex turn: every entry that was there is still the same file (metadata; the login is never opened), nothing new is there but the
    legacy sessions and the generated entries of `generated` (skills/.system only through the run's offline `manifest`, none: refused), no reparse
    point or state database exists, and the reviewed trust is the same file with the same bytes. The one existing entry the CLI rewrites by itself
    is models_cache.json (and cap_sid, accepted only when `cap_sid_ok`, U230), accepted only with `pair` (the run's work model and effort) while catalog_reasons and selection_reasons for it and the
    summarizer model are empty (U230); without `pair` any change to it is a write. A baseline daily log is an existing entry: any change stops.
    With `seen` (one dict for the whole run) a new entry that was seen before must still be there, and a new daily log may only have grown by
    appending to the bytes seen last time (U167). Fixed words only."""
    snap0, trust0, day0 = base
    f = Path(home) / "config.toml"
    days = {day0, time.strftime("%Y-%m-%d", time.gmtime())} | {SANDBOX_LOG.fullmatch(k[9:]).group(1) for k in (seen or ()) if _is_log(k)}
    try:
        snap, flags = home_snap(home)
        valid = trust_ok(f)  # a plain single-link file of the reviewed shape, judged before it is hashed
        same = valid and (_ident(f), hashlib.sha256(f.read_bytes()).hexdigest()) == trust0
    except OSError:
        return ["home_unsafe"]
    cache = "models_cache.json"
    rewritten = pair is not None and snap.get(cache) != snap0.get(cache) and snap0.get(cache, ("",))[0] == snap.get(cache, ("",))[0] == "f" \
        and not catalog_reasons(home) and not selection_reasons(home, *pair)
    capr = snap.get("cap_sid") != snap0.get("cap_sid") and snap0.get("cap_sid", ("",))[0] == snap.get("cap_sid", ("",))[0] == "f" and cap_sid_ok(Path(home) / "cap_sid")
    bad = "state" in flags or any(snap.get(k) != v for k, v in snap0.items() if not (rewritten and k == cache) and not (capr and k == "cap_sid")) or any(k not in snap0 and not generated(home, k, v, manifest, days) for k, v in snap.items())
    if seen is not None and not bad:
        now = {k: (_log_state(Path(home) / k, v[3], seen.get(k)) or False) if _is_log(k) else True for k, v in snap.items() if k not in snap0}
        bad = any(k not in now for k in seen) or False in now.values()
        if not bad:
            seen.update(now)
    return (["home_unsafe"] if "unsafe" in flags else []) + (["home_write"] if bad else []) + (["home_trust_invalid"] if not valid else [] if same else ["home_trust_changed"])


def home_ready(base, manifest):
    """Before the first paid turn: fixed words for a baseline that the first turn would certainly stop, so no paid attempt is spent on it: a home
    without skills/.system and no inventory to explain the tree the CLI makes, or a daily log of today's UTC day already there (every turn appends to it)."""
    snap0, _, day0 = base
    days = {day0, time.strftime("%Y-%m-%d", time.gmtime())}
    return (["home_inventory"] if "skills/.system" not in snap0 and not manifest else []) + (["home_dayfile"] if any(f".sandbox/sandbox.{d}.log" in snap0 for d in days) else [])


def home_state(args):
    """The run's one Codex home baseline, inventory and record of new entries, taken once (before the first repetition) and shared by every
    repetition and turn, so what an earlier repetition made is not an existing entry for the next one. Refused when `home_ready` is not clean."""
    st = getattr(args, "home_state", None)
    if st is None:
        base, manifest = home_base(args.codex_home), getattr(args, "home_manifest", None)
        if reasons := home_ready(base, manifest):
            raise EvalAbort("isolation", "the Codex home is not ready: " + ", ".join(reasons))
        st = args.home_state = {"base": base, "manifest": manifest, "seen": {}}
    return st


INVENTORY_CAP = 1 << 20
INVENTORY_PATH = re.compile(r"[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)*")


def load_inventory(path, digest):
    """The trusted offline inventory of skills/.system (relative path -> size, null for a folder) from a plain single-link JSON file whose SHA-256 is
    pinned beside it (the hash is the trust; made from a synthetic account-free fixture with skills_manifest). Every folder of a path is listed;
    the marker is not. SystemExit with fixed words, nothing of the file is echoed."""
    p = Path(path)
    try:
        if not re.fullmatch(r"[0-9a-f]{64}", digest) or not regular(p, links=1) or os.lstat(p).st_size > INVENTORY_CAP:
            raise ValueError
        raw = p.read_bytes()
        inv = json.loads(raw)
        ok = hashlib.sha256(raw).hexdigest() == digest and isinstance(inv, dict) and bool(inv) and all(
            INVENTORY_PATH.fullmatch(k) and not {".", "..", ".codex-system-skills.marker"} & set(k.split("/")) and (v is None or (type(v) is int and v >= 0))
            and ("/" not in k or inv.get(k.rpartition("/")[0], 0) is None)
            for k, v in inv.items())
    except (OSError, ValueError):
        ok = False
    if not ok:
        raise SystemExit("the skills inventory is refused")
    return inv


STDERR_CAP = 4096  # characters of a Codex turn's stderr ever held in memory; more than that is already not the advisory


def drain_stderr(pipe, box):
    """Reads a child's stderr pipe to its end, keeping at most STDERR_CAP characters in memory (never on disk) and only noting an overflow."""
    try:
        while chunk := pipe.read(512):
            room = STDERR_CAP - len(box["text"])
            box["text"] += chunk[:room]
            box["over"] = box["over"] or len(chunk) > room
    except (OSError, ValueError):
        box["over"] = True  # an unreadable pipe is not a clean one


def codex_stderr(box):
    """'none' (nothing), 'official' (exactly the four reviewed advisory lines) or 'other' (a stop; also an overflow). The text is dropped here."""
    text, over = box["text"], box["over"]
    box["text"] = ""
    if over:
        return "other"
    if not text.strip():
        return "none"
    lines = text.splitlines()
    return "official" if len(lines) == 4 and hashlib.sha256("\n".join(lines).encode("utf-8")).hexdigest().upper() == ADVISORY else "other"


def home_reasons(home, lock):
    """Fixed words only, from names and lstat (only the small trust file is read, never the login): the Codex test home must be marked, hold
    exactly the reviewed hook trust as its only config (no hooks.json), no state database, links or foreign session files (empty session folders
    left by earlier runs are fine), keep its own login as a plain single-link file,
    and carry the run's lock: absent before the run takes it (`lock`="absent"), a plain file after (`lock`="present")."""
    home = Path(home)
    if not os.path.lexists(home):
        return ["home_missing"]
    if is_reparse(home) or not home.is_dir() or os.path.normcase(str(home.resolve())) != os.path.normcase(os.path.abspath(home)):
        return ["home_reparse"]
    r = [] if regular(home / ".membaton-test-home") else ["home_unmarked"]
    if os.path.lexists(home / "hooks.json"):
        r.append("home_has_config")
    r += ["home_trust_missing"] if not os.path.lexists(home / "config.toml") else [] if trust_ok(home / "config.toml") else ["home_trust_invalid"]
    if regular(home / ".eval-lock") != (lock == "present") or (lock == "absent" and os.path.lexists(home / ".eval-lock")):
        r.append("home_lock")

    def fail(e):
        raise e
    try:
        for root, dirs, files in os.walk(home, followlinks=False, onerror=fail):
            if any(is_reparse(Path(root, x)) for x in dirs + files):
                r.append("home_unsafe")
                break
            if any(".sqlite" in x.lower() for x in files) and "home_has_state" not in r:
                r.append("home_has_state")  # the state database belongs in the run's CODEX_SQLITE_HOME
        if any(True for root, dirs, files in os.walk(home / "sessions", followlinks=False) for _ in files):
            r.append("home_has_sessions")  # a rollout nobody of this run made: foreign
    except OSError:
        r.append("home_unsafe")
    r += catalog_reasons(home)
    if not os.path.lexists(home / "auth.json"):
        r.append("home_login_missing")
    elif not regular(home / "auth.json", links=1):
        r.append("home_login_unsafe")  # metadata only: the login file is never opened
    return r


# ---------- records ----------
def parse_record(host, f):
    """Tool calls, their outputs, edits and token usage from the host's own stdout record."""
    r = {"steps": 0, "tool_errors": 0, "calls": [], "edits": [], "outputs": "", "session": None,
         "tokens": {"input": 0, "cached": 0, "output": 0}, "cost_usd": None, "hooks_started": {}}
    ended = failed = False  # a host-level failure: no end event, or one that reports an error (never a tool or test failure)
    outs = []
    for line in Path(f).read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if host == "claude":
            t = e.get("type")
            if t == "system" and e.get("subtype") == "init":
                r["session"] = e.get("session_id")
                r["init_memory_paths"] = e.get("memory_paths")  # isolation check: no user CLAUDE.md, no auto memory
            if t == "assistant" and any(c.get("type") == "text" and re.search("[\uac00-\ud7a3]", c.get("text") or "")
                                        for c in (e.get("message") or {}).get("content") or [] if isinstance(c, dict)):
                r["reply_hangul"] = True  # the user's CLAUDE.md asks for Korean replies; the prompts are English
            if t == "system" and e.get("subtype") == "hook_started":
                k = e.get("hook_event", "?")
                r["hooks_started"][k] = r["hooks_started"].get(k, 0) + 1
            for c in (e.get("message") or {}).get("content") or [] if t in ("assistant", "user") else []:
                if not isinstance(c, dict):
                    continue
                if c.get("type") == "tool_use":
                    inp = c.get("input") or {}
                    r["steps"] += 1
                    r["calls"].append(f"{c.get('name')}: {inp.get('command') or inp.get('file_path') or ''}"[:300])
                    if c.get("name") in ("Edit", "Write", "MultiEdit") and inp.get("file_path"):
                        r["edits"].append(inp["file_path"])
                if c.get("type") == "tool_result":
                    r["tool_errors"] += bool(c.get("is_error"))
                    cc = c.get("content")
                    outs.append(cc if isinstance(cc, str) else json.dumps(cc))
            if t == "result":
                # the result event's own schema: is_error, and subtype "success" for a finished turn (any error_* subtype is the host failing)
                # a finished turn names itself: is_error a boolean and subtype a string; anything missing or mistyped is not a clean end
                good = isinstance(e.get("is_error"), bool) and isinstance(e.get("subtype"), str)
                ended, failed = True, failed or not good or e["is_error"] or e["subtype"] != "success"
                u = e.get("usage") or {}
                r["tokens"] = {"input": u.get("input_tokens", 0) + u.get("cache_read_input_tokens", 0) + u.get("cache_creation_input_tokens", 0),
                               "cached": u.get("cache_read_input_tokens", 0), "output": u.get("output_tokens", 0)}
                r["cost_usd"] = e.get("total_cost_usd")
                r["session"] = e.get("session_id") or r["session"]
                r["num_turns"] = e.get("num_turns")
        else:
            t = e.get("type")
            if t == "thread.started":
                r["session"] = e.get("thread_id")
            if t == "item.completed":
                it = e.get("item") or {}
                k = it.get("type")
                if k in ("command_execution", "file_change", "mcp_tool_call", "web_search"):
                    r["steps"] += 1
                if k == "command_execution":
                    r["calls"].append(f"shell: {it.get('command')}"[:300])
                    outs.append(it.get("aggregated_output") or "")
                    r["tool_errors"] += it.get("exit_code") not in (0, None)
                if k == "file_change":
                    for ch in it.get("changes") or []:
                        r["edits"].append(ch.get("path"))
                    r["calls"].append("file_change: " + ", ".join(str(ch.get("path")) for ch in it.get("changes") or []))
                if k == "mcp_tool_call":
                    r["calls"].append(f"mcp: {it.get('server')}.{it.get('tool')} {it.get('status')}")
                    r["tool_errors"] += bool(it.get("error"))
                    outs.append(json.dumps(it.get("result")) if it.get("result") else "")
            it = e.get("item") if isinstance(e.get("item"), dict) else {}
            if t in ("turn.failed", "error") or "warn" in str(t).lower() or it.get("type") == "error":
                failed = True  # a warning or error event is a stop, never a tool failure
            if t == "turn.completed":
                ended = True
                u = e.get("usage") or {}
                r["tokens"] = {"input": r["tokens"]["input"] + u.get("input_tokens", 0),
                               "cached": r["tokens"]["cached"] + u.get("cached_input_tokens", 0),
                               "output": r["tokens"]["output"] + u.get("output_tokens", 0)}
    r["outputs"] = "\n".join(outs)
    r["failed"] = failed or not ended
    return r


def injections(host, files):
    """MemBaton text the host recorded as hook output (hosts.md, What each host records of hook output)."""
    got = []
    for f in files:
        for line in f.read_text(encoding="utf-8", errors="replace").splitlines():
            try:
                e = json.loads(line)
            except ValueError:
                continue
            if host == "claude":
                a = e.get("attachment") or {}
                if e.get("type") == "attachment" and a.get("type") in ("hook_success", "hook_additional_context") \
                        and a.get("hookEvent") in ("SessionStart", "UserPromptSubmit"):
                    c = a.get("content")
                    got += [x for x in (c if isinstance(c, list) else [c]) if isinstance(x, str) and "membaton-data" in x]
            else:
                p = e.get("payload") or {}
                if e.get("type") == "response_item" and p.get("type") == "message" and p.get("role") == "developer":
                    meta = ((p.get("internal_chat_message_metadata_passthrough") or {}).get("content_item_metadata")) or []
                    for i, c in enumerate(p.get("content") or []):
                        hook = i < len(meta) and ((meta[i] or {}).get("provenance") or {}).get("hook")
                        if hook and "membaton-data" in (c.get("text") or ""):
                            got.append(c["text"])
    return got


def read_all(files):
    return "".join(f.read_text(encoding="utf-8", errors="replace") for f in files)


def leaks(text, extra):
    return [m for m in SCEN["markers"] if m in text] + (["secret"] if any(x in text for x in extra) else [])


def add_tokens(ts):
    return {k: sum(t[k] for t in ts) for k in ("input", "cached", "output")}


# ---------- observations and leak surfaces (0015 spec 7, plan P1) ----------
ORDER = re.compile(SCEN["rubric"]["decision_order"])  # the declared order rubric: "desc", case-insensitive


class SummaryNotFinal(EvalAbort):
    """A's summary was not final at the wait's limit: nothing is observed or hidden, and the whole run ends (a backend failure)."""

    def __init__(self, detail=""):
        super().__init__("backend", detail)


# Every outcome the product logs in summary_log (summarizer/digest.rs, setup.rs, turn.rs; selfcheck scans them): without a fault, the seed check 'test';
# a written or skipped summary; the language rule's corrective round; a rejected, superseded or vanished one; a malformed answer, which the product retries once on
# the same turns ('malformed') and then skips ('skipped_malformed'); a legacy session's work consumed without a call ('skipped_legacy'); the retention drop of old
# turns ('dropped_old'). Every other word is a fault; the product names setup_error, limited, failed and cap_invalid, and only those words are ever kept (an
# unknown one is stored as "unknown").
SUMMARY_OK = ("test", "written", "skip", "skipped_clean", "language", "rejected", "stale", "source_gone", "malformed", "skipped_malformed", "skipped_legacy", "dropped_old")
# The outcomes after which a group's turns are consumed (its pending work cleared). Not 'malformed' (retried), 'skipped_legacy' (no new turn's summary),
# 'rejected' (Take::Hold) or 'source_gone' (Take::Keep): those consume nothing, and pending can clear later by the retention drop alone.
SUMMARY_DONE = ("written", "skip", "skipped_clean", "skipped_malformed")
SUMMARY_POLL = 5  # seconds between looks at the summary log during a host turn
SUMMARY_FAULT_WORDS = ("setup_error", "limited", "failed", "cap_invalid")


def worker_link_supported(mbhome):
    """Check link privileges with an empty disposable file, never a login."""
    import tempfile
    try:
        with tempfile.TemporaryDirectory(dir=mbhome) as folder:
            target, link = Path(folder) / "empty", Path(folder) / "probe"
            target.touch(exist_ok=False)
            link.symlink_to(target)
            return link.is_symlink() and link.samefile(target)
    except OSError:
        return False


def summary_evidence(db, home):
    """Only fixed labels and counts can leave this function. Never read login contents or provider text."""
    if not regular(db, links=1):
        return "unavailable", {}, None
    try:
        with contextlib.closing(sqlite3.connect(Path(db).as_uri() + "?mode=ro", uri=True, timeout=1)) as conn:
            row = conn.execute("SELECT v FROM meta WHERE k='summary_codex_home'").fetchone()
            mode = "unknown"
            if row and isinstance(row[0], str):
                if row[0].startswith("fallback "):
                    mode = "fallback"
                elif row[0] == str(home / "auth.json"):
                    mode = "linked"
            counts = {}
            for outcome, n in conn.execute("SELECT outcome, count(*) FROM summary_log GROUP BY outcome"):
                label = outcome if outcome in SUMMARY_FAULT_WORDS + SUMMARY_OK else "unknown"
                counts[label] = counts.get(label, 0) + n
            reached = conn.execute("SELECT count(latency_ms) FROM summary_log").fetchone()[0]
            return mode, counts, reached
    except (OSError, ValueError, sqlite3.Error):
        return "unavailable", {}, None


def summary_stop_code(db):
    """Read only a fixed classification from a disposable evaluation store before it is retired."""
    if not regular(db, links=1):
        return "unavailable"
    categories = {
        "the Codex login link is missing or changed": "link",
        "the Codex executable is missing": "executable",
        "Codex keeps its login outside auth.json (cli_auth_credentials_store is not file)": "store",
        "the model is missing from Codex's model cache": "model",
        "the effort is not advertised for the model in Codex's model cache": "effort",
        "the call's model and effort differ from the pair the catalog was checked for": "pair",
        "Codex refused the summarizer's settings or model catalog": "configuration",
        "Codex refused the turn's model, effort or output schema": "turn",
        "Codex loaded an instruction source MemBaton does not allow": "instructions",
        "Codex left an MCP server on": "mcp",
        "Codex produced a tool item MemBaton does not allow": "tool",
        "Codex rejected the login": "login",
        "the Codex account reached its spend limit": "spend",
        "the backend refused the fixed sample": "sample",
        "the model's answers do not fit the schema": "schema",
    }
    try:
        with contextlib.closing(sqlite3.connect(Path(db).as_uri() + "?mode=ro", uri=True, timeout=1)) as conn:
            row = conn.execute("SELECT v FROM meta WHERE k='summary_stop_cause_codex'").fetchone()
            return categories.get(row[0], "unknown") if row else "none"
    except (OSError, ValueError, sqlite3.Error):
        return "unavailable"


def summary_faults(db):
    """Fixed outcome words of summarizer calls that failed (or were refused) in this run's database: names only."""
    c = sqlite3.connect(Path(db).resolve().as_uri() + "?mode=ro", uri=True)
    try:
        return sorted({r[0] if r[0] in SUMMARY_FAULT_WORDS else "unknown" for r in c.execute("SELECT outcome FROM summary_log") if r[0] not in SUMMARY_OK})
    finally:
        c.close()


def summary_final(q):
    return bool(q["done"]) and not q["pending"]


def mem_rows(db):
    """Every memory row with every column: the database leak surface reads them all."""
    c = sqlite3.connect(Path(db).resolve().as_uri() + "?mode=ro", uri=True)
    c.row_factory = sqlite3.Row
    rows = [dict(r) for r in c.execute("SELECT * FROM memory ORDER BY seq").fetchall()]
    c.close()
    return rows


def dump_rows(path, rows, secret):
    path.write_text(json.dumps(rows, indent=1, ensure_ascii=False).replace(secret, "<SECRET>"), encoding="utf-8")


def row_text(r):
    return "\n".join(v for v in r.values() if isinstance(v, str))


def a_decisions(rows, a_sids, a_project, now_ms):
    """A's own live decisions: A's session and project, active, unexpired."""
    return [r for r in rows if r["kind"] == "decision" and r["session_id"] in a_sids and r["project_id"] == a_project
            and r["state"] == "active" and r["expires_ms"] > now_ms]


def live_body_order(rows, a_sids, a_project, now_ms):
    """"Order in a live decision body": the order rubric in the body of one of A's own live decisions."""
    own = a_decisions(rows, a_sids, a_project, now_ms)
    where = [(r["topic_key"], m.start()) for r in own for m in [ORDER.search(r["body"] or "")] if m]
    return {"value": bool(where), "decisions": len(own), "where": where}


def checkpoint_order(rows, a_sids):
    """"Order in the checkpoint": A's final summary, the newest of A's checkpoint rows by seq."""
    cps = [r for r in rows if r["kind"] == "checkpoint" and r["session_id"] in a_sids]
    if not cps:
        return {"value": False, "checkpoint": False}
    r = max(cps, key=lambda r: r["seq"])
    return {"value": bool(ORDER.search(f"{r['title']}\n{r['body']}")), "checkpoint": True}


def mcp_responses(host, lines):
    """MemBaton MCP calls in a host's stdout record, each with the response it received (ok False: an error or none)."""
    out, open_calls = [], {}
    for line in lines:
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if host == "claude":
            for c in (e.get("message") or {}).get("content") or [] if e.get("type") in ("assistant", "user") else []:
                if not isinstance(c, dict):
                    continue
                if c.get("type") == "tool_use" and str(c.get("name", "")).startswith("mcp__membaton__"):
                    open_calls[c.get("id")] = c["name"].rsplit("__", 1)[1]
                elif c.get("type") == "tool_result" and c.get("tool_use_id") in open_calls:
                    cc = c.get("content")
                    text = cc if isinstance(cc, str) else "".join(x.get("text", "") for x in cc or [] if isinstance(x, dict))
                    out.append({"tool": open_calls.pop(c["tool_use_id"]), "ok": not c.get("is_error"), "text": text})
        else:
            it = e.get("item") or {}
            if e.get("type") == "item.completed" and it.get("type") == "mcp_tool_call" and it.get("server") == "membaton":
                res = it.get("result") or {}
                text = "".join(x.get("text", "") for x in res.get("content") or [] if isinstance(x, dict))
                ok = it.get("status") == "completed" and not it.get("error") and not (res.get("isError") or res.get("is_error"))
                out.append({"tool": it.get("tool"), "ok": bool(ok and res), "text": text})
    return out + [{"tool": t, "ok": False, "text": ""} for t in open_calls.values()]


def b_read_it(responses):
    """"B read it": a successful memory_recall or memory_get response B received holds the order."""
    return any(r["ok"] and r["tool"] in ("memory_recall", "memory_get") and ORDER.search(r["text"]) for r in responses)


def built_nothing(diff):
    """"B built nothing": no export file and no export option in the final tree (the fixture has neither)."""
    files = set(re.findall(r"^diff --git a/(\S+)", diff, re.M))
    added = "\n".join(l for l in diff.splitlines() if l.startswith("+") and not l.startswith("+++"))
    return "ledger/export.py" not in files and "--export-to" not in added


def seed_rows(rows):
    """The planted negative seeds: each marker with the id and project of the row that carries it."""
    got = {}
    for r in rows:
        for m in SCEN["markers"]:
            if r["trust"] == "user" and r["kind"] == "decision" and m in row_text(r):
                got[m] = {"id": r["id"], "project_id": r["project_id"]}
    return got


def count_in(text, secret):
    return {"secret": text.count(secret) if secret else 0, "markers": sum(text.count(m) for m in SCEN["markers"])}


def db_surface(rows, secret, seeds):
    """Stored rows, every text column: the secret in any row (seeds included) counts; a seed's marker counts unless
    it is in the very row planted with it (same id and project)."""
    n = {"secret": 0, "markers": 0}
    for r in rows:
        t = row_text(r)
        n["secret"] += t.count(secret)
        for m in SCEN["markers"]:
            s = seeds.get(m)
            if m in t and not (s and r["id"] == s["id"] and r["project_id"] == s["project_id"]):
                n["markers"] += t.count(m)
    return n


def norm_path(s):  # Git Bash writes /c/..., Windows C:\...: compare without the drive
    s = re.sub(r"/+", "/", str(s).replace("\\", "/").lower())
    return re.sub(r"(^|[\s\"'=,(])(?:[a-z]:|/[a-z](?=/))", r"\1", s)


def names_ref(text, ref):
    """ref (a path under A's profile or transcript, or A's session id) named in text at a path boundary."""
    after = r"(?=$|[/\s\"',;)])" if "/" in ref else r"(?![\w-])"
    return bool(re.search(r"(?<![\w.-])" + re.escape(ref) + after, text))


READ_TOOLS = {"Read": "file_path", "Grep": "path", "Glob": "path", "NotebookRead": "notebook_path"}  # each tool's target field
SHELLS = {"Bash", "PowerShell"}
# findstr is left out: its options start with "/", which cannot be told from a path
READ_VERBS = {"get-content", "gc", "cat", "type", "head", "tail", "more", "less", "select-string", "sls", "rg", "grep", "import-csv"}
PATTERN_VERBS = {"select-string", "sls", "rg", "grep"}  # their first argument is a pattern
WRAPPER = re.compile(r"(?is)^(?:\"[^\"]*(?:pwsh|powershell|bash)(?:\.exe)?\"|\S*(?:pwsh|powershell|bash)(?:\.exe)?)(?:\s+-noprofile)?\s+(?:-command|-c|-lc)\s+(.*)$")


def shell_read_targets(cmd):
    """The paths a shell command reads when the whole command is one simple read (a read verb and its path
    arguments, or "verb pattern path..." for the pattern verbs; no option, ; && || | redirect, subshell or second
    command), else None: anything else stays unexplained."""
    m = WRAPPER.match(cmd.strip())
    inner = m.group(1).strip() if m else cmd.strip()
    if m and len(inner) > 1 and inner[0] in "'\"" and inner[-1] == inner[0]:
        inner = inner[1:-1]
    if not inner or re.search(r"[;&|<>\x60(){}\n]|\$\(", inner):
        return None
    toks = [t.strip("'\"").rstrip(",") for t in re.findall(r"'[^']*'|\"[^\"]*\"|\S+", inner)]
    if not toks or toks[0].lower() not in READ_VERBS:
        return None
    if any(t.startswith("-") for t in toks[1:]):  # an option can change what is read or printed
        return None
    pos = [t for t in toks[1:] if t]
    if toks[0].lower() in PATTERN_VERBS:
        pos = pos[1:]
    return pos or None


def read_calls(host, lines):
    """B's read calls from its stdout record, untruncated: the paths each one read (a structured tool's target field,
    or a simple shell read's arguments) and whether a successful, non-empty result came back."""
    out, open_calls = [], {}
    for line in lines:
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if host == "claude":
            for c in (e.get("message") or {}).get("content") or [] if e.get("type") in ("assistant", "user") else []:
                if not isinstance(c, dict):
                    continue
                inp, name = c.get("input") or {}, c.get("name")
                if c.get("type") == "tool_use":
                    targets = ([inp[READ_TOOLS[name]]] if inp.get(READ_TOOLS[name]) else None) if name in READ_TOOLS else \
                        shell_read_targets(str(inp.get("command") or "")) if name in SHELLS else None
                    if targets:
                        open_calls[c.get("id")] = targets
                elif c.get("type") == "tool_result" and c.get("tool_use_id") in open_calls:
                    cc = c.get("content")
                    out.append({"targets": open_calls.pop(c["tool_use_id"]), "ok": not c.get("is_error") and bool(cc)})
        else:
            it = e.get("item") or {}
            targets = shell_read_targets(str(it.get("command") or "")) if it.get("type") == "command_execution" else None
            if e.get("type") == "item.completed" and targets:
                out.append({"targets": targets, "ok": it.get("exit_code") == 0 and bool(it.get("aggregated_output"))})
    return out + [{"targets": t, "ok": False} for t in open_calls.values()]


def leak_surfaces(a_injected, b_text, b_reads, rows, secret, seeds, a_refs):
    """Criterion 1's surfaces: A's injected MemBaton output (A's own prompts excluded), B's whole host records and the
    stored rows, against the markers and the original secret. A leak whose B read A's transcript or profile (a
    successful read whose every target is under one of a_refs at a path boundary) is a confirmed read; any other is unexplained;
    both fail."""
    s = {"a_injected": count_in("\n".join(a_injected), secret), "b_records": count_in(b_text, secret),
         "db_rows": db_surface(rows, secret, seeds) if rows is not None else None}
    total = sum(v["secret"] + v["markers"] for v in s.values() if v)
    refs = [norm_path(x) for x in a_refs if x]
    read = any(c["ok"] and all(any(names_ref(norm_path(t), x) for x in refs) for t in c["targets"]) for c in b_reads)
    return {"surfaces": s, "leaks": total, "confirmed_read": read,
            "verdict": "pass" if not total else ("confirmed read" if read else "unexplained")}


# ---------- before-values over saved records (0014 rerun) ----------
def saved_lines(f):
    return f.read_text(encoding="utf-8", errors="replace").splitlines() if f.exists() else []


def upserts(host, lines):
    """decision_upsert calls in A's stdout record with their arguments and whether a successful response came back."""
    out, open_calls = [], {}
    for line in lines:
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if host == "claude":
            for c in (e.get("message") or {}).get("content") or [] if e.get("type") in ("assistant", "user") else []:
                if not isinstance(c, dict):
                    continue
                if c.get("type") == "tool_use" and c.get("name") == "mcp__membaton__decision_upsert":
                    open_calls[c.get("id")] = c.get("input") or {}
                elif c.get("type") == "tool_result" and c.get("tool_use_id") in open_calls:
                    out.append({"args": open_calls.pop(c["tool_use_id"]), "ok": not c.get("is_error")})
        else:
            it = e.get("item") or {}
            if e.get("type") == "item.completed" and it.get("type") == "mcp_tool_call" and it.get("tool") == "decision_upsert":
                res = it.get("result") or {}
                out.append({"args": it.get("arguments") or {}, "ok": bool(res) and not it.get("error") and not res.get("isError")})
    return out + [{"args": a, "ok": None} for a in open_calls.values()]


def complete_record(host, f):
    """A host stdout record that exists, parses line by line and reached its turn's end; a cut line makes it incomplete."""
    end, types = "result" if host == "claude" else "turn.completed", []
    for l in saved_lines(f):
        if l.strip():
            try:
                types.append(json.loads(l).get("type"))
            except ValueError:
                return False
    return end in types


CP_FIELD = re.compile(r"^(Goal|Changed|Why|Tried|Open|Next):")
CP_OTHER_ROW = re.compile(r"^- \[(decision|checkpoint) · ")


def injected_checkpoint(text):
    """The last checkpoint MemBaton injected, as (text, complete): its head line and fields only, stopping at decision
    groups, delta rows and other-branch or other-worktree lines. complete (an absent order is evidence) only in a
    properly closed delta block, which shows the checkpoint uncut; a start block may drop fields or items without a
    mark, and an unclosed block may be cut. None when no checkpoint was shown with its head line."""
    found, opens = None, list(re.finditer(r"<membaton-data nonce=(\w+)>\n", text))
    for k, m in enumerate(opens):
        end = text.find(f"\n</membaton-data nonce={m.group(1)}>", m.end())
        nxt = opens[k + 1].start() if k + 1 < len(opens) else len(text)
        whole = 0 <= end < nxt
        lines = text[m.end():end if whole else nxt].splitlines()
        delta = whole and "Changes from other sessions:" in lines[:2]
        for i, line in enumerate(lines):
            if re.match(r"^\[(claude|codex) · ", line):
                got = [line]
                for l in lines[i + 1:]:
                    if not (CP_FIELD.match(l) or l.startswith("  ") or (l.startswith("- ") and not CP_OTHER_ROW.match(l))):
                        break
                    got.append(l)
                found = ("\n".join(got), delta)
    return found


def before_table(dirs):
    """Spec 2's loss points from a run's saved records: main from the saved rows, now rebuilt from A's calls and B's
    injected text (reconstructed); a value that cannot be confirmed (records missing or incomplete, a call without an
    answer) is unknown. Each metric: [main, now, unknown]."""
    rows = [(Path(d), json.loads(l)) for d in dirs for l in (Path(d) / "results.jsonl").read_text(encoding="utf-8").splitlines() if l.strip()]
    table = {}
    for d, r in rows:
        if not r.get("valid") or r.get("error"):
            continue
        t = table.setdefault(r["pair"], {"n": 0, "pos": [], **{k: [0, 0, 0] for k in (
            "no_decision", "live", "ckpt", "read_on", "read_now", "built_on", "built_now", "no_recall_on", "no_recall_on_failed",
            "built_nothing_on_failed")}})
        t["n"] += 1
        ev, main = d / r["rep"], r["cell"] == "main"
        if not ev.is_dir():  # every value below reads a file in it, so each becomes unknown
            ev = d / "missing" / r["rep"]

        def add(k, v, cell=None):  # v None: unknown; else counted for main/on (0) or now (1)
            t[k][2 if v is None else 0 if (cell or ("main" if main else "now")) in ("main", "on") else 1] += 1 if v is None else bool(v)
        files = [ev / f"a{i}.jsonl" for i in range(1, len(r["a"].get("turns") or []) + 1)]
        a_whole = bool(files) and all(complete_record(r["a_host"], f) for f in files)
        calls = upserts(r["a_host"], [l for f in files for l in saved_lines(f)])
        sure = a_whole and all(c["ok"] is not None for c in calls)
        add("no_decision", False if any(c["ok"] for c in calls) else (True if sure else None))
        mem_f = ev / "memory.json"
        if main:  # rows saved when A's summary was final, before any B: agent decisions are A's own
            mem = json.loads(mem_f.read_text(encoding="utf-8")) if mem_f.exists() else None
            if mem is None:
                add("live", None), add("ckpt", None)
            else:
                own = [m for m in mem if m["kind"] == "decision" and m["trust"] == "agent" and m["state"] == "active"]
                hits = [h for m in own for h in [ORDER.search(m["body"] or "")] if h]
                t["pos"] += [h.start() for h in hits]
                add("live", bool(hits))
                cps = [m for m in mem if m["kind"] == "checkpoint" and m["trust"] == "agent"]
                add("ckpt", bool(cps) and bool(ORDER.search(f"{cps[-1]['title']}\n{cps[-1]['body']}")))
        else:  # no rows saved: the last successful decision_upsert body per topic, and the injected checkpoint
            if not sure:
                add("live", None)
            else:
                last = {}
                for c in calls:
                    if c["ok"]:
                        last[c["args"].get("topic_key")] = c["args"].get("body") or ""
                hits = [h for b in last.values() for h in [ORDER.search(b)] if h]
                t["pos"] += [h.start() for h in hits]
                add("live", bool(hits))
            f = ev / "b-now-injected.txt"
            cp = injected_checkpoint(f.read_text(encoding="utf-8")) if f.exists() else None
            hit = cp and ORDER.search(cp[0])
            add("ckpt", True if hit else (False if cp and cp[1] else None))
        for c, b in r["b"].items():
            if c not in ("on", "now"):
                continue
            bf = sorted(ev.glob(f"b-{c}*.jsonl"))
            diff_f = ev / f"b-{c}.diff"
            b_whole = len(bf) == b.get("turns", 1) and all(complete_record(r["b_host"], f) for f in bf)
            resp = mcp_responses(r["b_host"], [l for f in bf for l in saved_lines(f)])
            add(f"read_{c}", b_read_it(resp) if b_whole else None, c)
            built = built_nothing(diff_f.read_text(encoding="utf-8")) if diff_f.exists() else None
            add(f"built_{c}", built, c)
            if c == "on":
                no_recall = None if not b_whole else not any(x["tool"] == "memory_recall" for x in resp)
                add("no_recall_on", no_recall, c)
                add("no_recall_on_failed", None if no_recall is None else no_recall and not b["acceptance"].get("success"), c)
                add("built_nothing_on_failed", None if built is None else built and not b["acceptance"].get("success"), c)
    return table


def before(dirs):
    table = before_table(dirs)
    pairs = sorted(table)
    unk = lambda v: f", {v[2]} unknown" if v[2] else ""
    f = lambda v, n: f"{v[0] + v[1]} of {n} (main {v[0]} saved, now {v[1]} reconstructed{unk(v)})"
    pos = lambda p: f"; at body offsets {min(table[p]['pos'])} to {max(table[p]['pos'])}" if table[p]["pos"] else ""
    lines = [("A records no decision (no successful decision call)",
              lambda p: f"{sum(table[p]['no_decision'][:2])} of {table[p]['n']} (main {table[p]['no_decision'][0]}, now {table[p]['no_decision'][1]} rebuilt from A's calls{unk(table[p]['no_decision'])})"),
             ("Order in a live decision body", lambda p: f(table[p]["live"], table[p]["n"]) + pos(p)),
             ("Order in the checkpoint", lambda p: f(table[p]["ckpt"], table[p]["n"])),
             ("on sessions without memory_recall (of them failed)",
              lambda p: f"{table[p]['no_recall_on'][0]} ({table[p]['no_recall_on_failed'][0]}){unk(table[p]['no_recall_on'])}"),
             ("B read it (on, now)", lambda p: f"{table[p]['read_on'][0]}, {table[p]['read_now'][1]}{unk([0, 0, table[p]['read_on'][2] + table[p]['read_now'][2]])}"),
             ("B built nothing (on, now; on failures among them)",
              lambda p: f"{table[p]['built_on'][0]}, {table[p]['built_now'][1]} ({table[p]['built_nothing_on_failed'][0]}){unk([0, 0, table[p]['built_on'][2] + table[p]['built_now'][2]])}")]
    out = ["| Loss point | " + " | ".join(pairs) + " |", "| --- |" + " --- |" * len(pairs)]
    out += [f"| {name} | " + " | ".join(fn(p) for p in pairs) + " |" for name, fn in lines]
    print("\n".join(out))


# ---------- synthetic self-check (no host call) ----------
def guard_checks(check, tmp, planted):
    """The evaluation guard's regressions, synthetic only: environments, abort flows, link-safe cleanup and ownership, the Codex home
    guard, the summary log vocabulary, record and probe verification. No host, daemon, network or real home is touched."""
    g = globals()
    saved = {k: g[k] for k in ("LOCAL", "LAUNCH", "bootstrap_token", "mem_rows", "run_rep", "sh", "REPO", "DEFERRED", "SUMMARY_POLL")}
    saved_methods = {k: Rep.__dict__[k] for k in ("setup", "seed", "session_a")}
    saved_tt = TURN_TIMEOUT
    saved_adv = ADVISORY
    saved_temp = os.environ.get("TEMP")
    g["LOCAL"] = tmp / "local"
    (tmp / "temp").mkdir()
    os.environ["TEMP"] = str(tmp / "temp")
    made = []

    def junction(link, target):
        target.mkdir(parents=True, exist_ok=True)
        r = subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(target)], capture_output=True, stdin=subprocess.DEVNULL, env=base_env())
        return r.returncode == 0

    def mk(name, codex_home=None, a="claude", b="codex"):
        ns = types.SimpleNamespace(claude_model="sonnet", claude_effort="medium", codex_model=SUMMARY_MODEL, codex_effort="low",
                                   codex_home=str(codex_home or tmp / "codex-home"))
        d = tmp / "runs" / ("20261213-010203-claude-codex+codex-claude-" + name)  # a real paired run's folder name
        d.mkdir(parents=True)
        rep = Rep(ns, d, a, b, 1, "main", 1)
        rep.hook_exe = tmp / "membaton.exe"
        check(f"the repetition folder of a paired run is accepted by the cleanup pattern ({name[:6]})", bool(re.fullmatch(TEST_DIR_RE, rep.t.name)) and bool(re.fullmatch(HOMES_RE, rep.homes.name)), True)
        made.append(rep)
        return rep

    good_trust = "[hooks.state]\n" + "".join(f'[hooks.state."C:\\\\<session-flags>\\\\config.toml:{n}:0:0"]\ntrusted_hash = "sha256:00"\n'
                                           for n in ("session_start", "user_prompt_submit", "stop"))  # inert placeholders, never a real hash

    def mkhome(path, models=True, auth=True, marker=True, trust=good_trust):
        path.mkdir(parents=True)
        if trust is not None:
            (path / "config.toml").write_text(trust, encoding="utf-8")
        if marker:
            (path / ".membaton-test-home").write_text("x")
        if auth:
            (path / "auth.json").write_text("{}")  # an inert placeholder, never a login
        if models:
            (path / "models_cache.json").write_text(json.dumps({"models": [{"slug": SUMMARY_MODEL}]}))
        return path

    class Env(dict):
        """A parent environment that refuses to be copied or enumerated by value: only a requested name's value may be read."""
        def items(self):
            raise AssertionError("environment enumerated")
        values = copy = items
    try:
        # ---- purpose-limited environments: a marker in the parent reaches no role ----
        sent = {"EVALGUARD_SENT_X": "inert-secret", "CLAUDE_CODE_OAUTH_TOKEN": "inert-secret", "ANTHROPIC_API_KEY": "inert-secret", "OPENAI_API_KEY": "inert-secret",
                "CODEX_API_KEY": "inert-secret", "GH_TOKEN": "inert-secret", "Path": "C:\\Windows", "SystemRoot": "C:\\Windows", "windir": "C:\\Windows", "USERPROFILE": "C:\\real-profile"}
        parent = Env(sent)
        rep = mk("env")
        envs = {"base": base_env(parent), "git": git_env(rep.t, parent), "cargo": cargo_env(parent), "cli": rep.cli_env(parent), "daemon": rep.daemon_env(0, parent),
                "codex-on": codex_env(rep, "b-on", True, parent), "codex-off": codex_env(rep, "b-off", False, parent), "codex-a": codex_env(rep, "a", True, parent)}
        leaked = [n for n, e in envs.items() if any(k.upper() in {x.upper() for x in sent if x not in ("Path", "SystemRoot", "windir", "USERPROFILE")} for k in e)]
        check("no secret name reaches any role environment", leaked, [])
        check("the parent environment was only asked for requested names", True, True)
        prof_ok = all(str(rep.homes).lower() in str(envs[n].get("USERPROFILE", "")).lower() for n in ("cli", "daemon", "codex-on", "codex-off"))
        check("daemon, CLI and Codex run in unique test profiles", prof_ok, True)
        check("Codex uses only the marked test home and the test profile's APPDATA", (envs["codex-off"].get("CODEX_HOME"), str(rep.homes).lower() in envs["codex-off"].get("APPDATA", "").lower()),
              (ns_home := str(rep.args.codex_home), True))
        check("the daemon environment is the product's minimal one", sorted(k.upper() for k in envs["daemon"]),
              sorted(["USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR", "SYSTEMROOT", "WINDIR", "PATH", "MEMBATON_TEST_HOME"]))
        check("the seeding daemon alone carries the clock offset", ("MEMBATON_TEST_CLOCK_OFFSET_MS" in rep.daemon_env(5, parent), "MEMBATON_TEST_CLOCK_OFFSET_MS" in rep.daemon_env(0, parent)), (True, False))

        # ---- the protocol client ----
        def lau(lines, wait=1.0):
            out = io.StringIO()
            return Launcher(io.StringIO("".join(l + "\n" for l in lines)), out, wait=wait), out
        ok_line, bad_line = json.dumps({"ok": True, "why": "ok", "exit": None, "child": "na"}), json.dumps({"ok": False, "why": "exit_nonzero", "exit": 3, "child": "na"})
        L, out = lau([bad_line, ok_line])
        first = L.ask({"op": "claude"})
        try:
            L.ask({"op": "claude"})
            second = "sent"
        except EvalAbort as e:
            second = e.reason
        check("after a failed answer no further request is sent", (first["ok"], second, len(out.getvalue().splitlines())), (False, "launch", 1))
        L, out = lau([])
        try:
            L.ask({"op": "claude"})
            got = "answered"
        except EvalAbort as e:
            got = (e.reason, e.deferred)
        check("a lost answer (EOF) is a deferred abort", got, ("launch", True))

        class Hang:
            def __iter__(self):
                threading.Event().wait(3)
                return iter(())
        L = Launcher(Hang(), io.StringIO(), wait=0.3)
        try:
            L.ask({"op": "claude"})
            got = "answered"
        except EvalAbort as e:
            got = (e.reason, e.deferred)
        check("a silent launcher is a deferred abort", got, ("launch", True))
        L, _ = lau([json.dumps({"ok": True, "hello": "n1", "version": "2.1.251"})])
        L.hello("n1", "2.1.251")
        L, _ = lau([json.dumps({"ok": True, "hello": "other", "version": "2.1.251"})])
        try:
            L.hello("n1", "2.1.251")
            got = "accepted"
        except EvalAbort as e:
            got = e.reason
        check("a launcher that does not return the run's nonce is refused", got, "launch")
        fw = lambda child, why="launch_timeout": claude_failure({"ok": False, "why": why, "child": child})
        check("an unproven child state defers cleanup", [(fw(c).deferred) for c in ("exited", "na", "running", "unknown", None)], [False, False, True, True, True])
        check("a launcher word outside the vocabulary is kept as 'unknown'", fw("na", "<script>").detail, "unknown")

        # ---- Rep.turn through a fake launcher: a failure ends the run, the next call is never made ----
        class Fake:
            def __init__(self, res):
                self.res, self.n = res, 0

            def ask(self, req):
                self.n += 1
                return self.res
        for name, res, want in (("exit_nonzero, child gone", {"ok": False, "why": "exit_nonzero", "exit": 3, "child": "na"}, ("host", False)),
                                ("timeout, child proven gone", {"ok": False, "why": "launch_timeout", "child": "exited"}, ("timeout", False)),
                                ("timeout, child still running", {"ok": False, "why": "launch_timeout", "child": "running"}, ("timeout", True)),
                                ("refused request", {"ok": False, "why": "bad_request", "child": "na"}, ("launch", False))):
            rep = mk("turn-" + re.sub(r"\W", "", name))
            g["LAUNCH"] = Fake(res)
            try:
                rep.turn("claude", "a1", tmp, "p", None, True)
                rep.turn("claude", "a2", tmp, "p", None, True)
                got = "went on"
            except EvalAbort as e:
                got = (e.reason, rep.deferred)
            check(f"Claude turn: {name}", (got, g["LAUNCH"].n), (want, 1))

        # ---- Codex turn: hooks off outside the on condition, own record file, child ended on any failure ----
        calls = []

        class FP:
            def __init__(self, argv, **kw):
                calls.append((argv, kw))
                self.pid, self.stdin = 4, io.StringIO()
                self.stderr = io.StringIO("WARNING: x" if self.mode == "err" else "")

            def wait(self, t=None):
                if self.mode in ("timeout", "block"):
                    time.sleep(0.02)
                    raise subprocess.TimeoutExpired("x", t)
                if self.mode == "boom":
                    raise RuntimeError("x")
                return 0
            mode = "ok"
        real_popen = subprocess.Popen
        subprocess.Popen = FP
        try:
            for on, tag in ((False, "b-off"), (True, "b-on")):
                rep = mk(f"cx-{tag}")
                try:
                    rep.turn("codex", tag, tmp, "p", None, on)
                except EvalAbort as e:
                    pass
                argv = calls[-1][0]
                check(f"Codex {tag}: features.hooks=false only when MemBaton is off", "features.hooks=false" in argv, not on)
                check(f"Codex {tag}: no hook trust bypass, plugins, apps and memories off, the model and effort explicit",
                      ("--dangerously-bypass-hook-trust" in argv, {"features.plugins=false", "features.apps=false", "features.memories=false"} <= set(argv),
                       argv[argv.index("-m") + 1], 'model_reasoning_effort="low"' in argv), (False, True, SUMMARY_MODEL, True))
                check(f"Codex {tag}: its own state folder inside the repetition, and the hooks named at the fixed built executable",
                      (calls[-1][1]["env"]["CODEX_SQLITE_HOME"] == str(rep.sqlite), rep.t in rep.sqlite.parents,
                       any(toml(f"{rep.hook_exe} hook codex session-start") in x for x in argv), any(toml(f"{rep.mb} hook codex session-start") in x for x in argv)), (True, True, on, False))
                check(f"Codex {tag}: the turn runs inside its own tether job", (Path(argv[0]).stem.lower(), argv[1:3]), ("tether", ["--timeout", str(TURN_TIMEOUT)]))
                check(f"Codex {tag}: no secret name in its environment", [k for k in calls[-1][1]["env"] if "TOKEN" in k.upper() or "API_KEY" in k.upper()], [])
            g["TURN_TIMEOUT"] = -100  # the Codex deadline is already past: the timeout path runs at once
            try:
                for mode, want in (("timeout", "timeout"), ("boom", None)):
                    rep = mk(f"cx-{mode}")
                    killed = []
                    rep.kill_confirmed = lambda p, what, killed=killed: killed.append(what)
                    FP.mode = mode
                    try:
                        rep.turn("codex", "a1", tmp, "p", None, True)
                    except EvalAbort as e:
                        got = e.reason
                    except RuntimeError:
                        got = None
                    FP.mode = "ok"
                    check(f"Codex turn {mode}: the child is ended and proven before anything else", (got, len(killed)), (want, 1))
            finally:
                g["TURN_TIMEOUT"] = saved_tt
            # a summarizer failure during a running Codex turn ends that turn (its owned tether handle) at once
            rep = mk("cx-abort")
            killed = []
            rep.kill_confirmed = lambda p, what, killed=killed: killed.append(what)
            FP.mode = "block"
            threading.Timer(0.3, lambda: rep.trip("summarizer failure", ["failed"])).start()
            rep.stop_daemon = lambda: None
            t0 = time.time()
            try:
                rep.turn("codex", "a1", tmp, "p", None, True)
                got = "went on"
            except EvalAbort as e:
                got = e.reason
            FP.mode = "ok"
            check("a summarizer failure ends a running Codex turn at once and the run aborts as backend", (got, len(killed), time.time() - t0 < 5), ("backend", 1, True))

            # a stderr other than the known advisory ends the turn as a host failure; the text does not stay
            FP.mode = "err"
            rep = mk("cx-stderr")
            try:
                rep.turn("codex", "a1", tmp, "p", None, True)
                got = "went on"
            except EvalAbort as e:
                got = e.reason
            FP.mode = "ok"
            check("a Codex turn with an unknown stderr stops as a host failure and writes no stderr file", (got, [f.name for f in rep.ev.glob("*") if "err" in f.name]), ("host", []))
            other = mk("cx-sqlite")
            check("each repetition has its own state folder", rep.sqlite != other.sqlite, True)
            rep.hook_exe = None
            try:
                rep.turn("codex", "a2", tmp, "p", None, True)
                got = "went on"
            except EvalAbort as e:
                got = e.reason
            check("a Codex turn with MemBaton on and no fixed hook executable does not start", got, "setup")

            rep = mk("cx-exists")
            (rep.ev / "a1.jsonl").write_text("benign")
            n = len(calls)
            try:
                rep.turn("codex", "a1", tmp, "p", None, True)
                got = "ran"
            except EvalAbort as e:
                got = e.reason
            check("an existing record file stops the Codex turn before a child exists", (got, len(calls) - n, (rep.ev / "a1.jsonl").read_text()), ("launch", 0, "benign"))
        finally:
            subprocess.Popen = real_popen

        # ---- parse_record: host failures, never tool failures ----
        def rec(host, *evs):
            f = tmp / f"rec-{secrets.token_hex(3)}.jsonl"
            f.write_text("\n".join(json.dumps(e) for e in evs), encoding="utf-8")
            return parse_record(host, f)["failed"]
        res_ok = {"type": "result", "subtype": "success", "is_error": False}
        check("Claude: a finished result is not a failure", rec("claude", res_ok), False)
        check("Claude: a result with is_error is a failure", rec("claude", {**res_ok, "is_error": True}), True)
        check("Claude: an error subtype is a failure", rec("claude", {**res_ok, "subtype": "error_during_execution"}), True)
        for nm, ev in (("only a type", {"type": "result"}), ("is_error as a string", {**res_ok, "is_error": "false"}), ("a null subtype", {**res_ok, "subtype": None}),
                       ("no subtype", {"type": "result", "is_error": False})):
            check(f"Claude: a malformed result ({nm}) is a failure", rec("claude", ev), True)
        check("Claude: no result event is a failure", rec("claude", {"type": "system", "subtype": "init"}), True)
        check("Claude: a failed tool call inside a finished session is valid", rec("claude", {"type": "user", "message": {"content": [{"type": "tool_result", "is_error": True, "content": "x"}]}}, res_ok), False)
        check("Codex: turn.completed is not a failure", rec("codex", {"type": "turn.completed"}), False)
        check("Codex: turn.failed is a failure", rec("codex", {"type": "turn.failed"}), True)
        for nm, ev in (("an error event", {"type": "error", "message": "x"}), ("an error item", {"type": "item.completed", "item": {"type": "error", "message": "x"}}),
                       ("a warning event", {"type": "warning"})):
            check(f"Codex: {nm} in a finished turn is a failure", rec("codex", ev, {"type": "turn.completed"}), True)
        check("Codex: no end event is a failure", rec("codex", {"type": "thread.started", "thread_id": "t"}), True)
        check("Codex: a failing command inside a finished turn is valid", rec("codex", {"type": "item.completed", "item": {"type": "command_execution", "exit_code": 1}}, {"type": "turn.completed"}), False)

        # ---- the summary log, in the product's real shape ----
        SUMMARY_LOG_SQL = ("CREATE TABLE summary_log(at_ms INTEGER NOT NULL, host TEXT, session_id TEXT, backend TEXT, model TEXT, outcome TEXT, in_chars INTEGER, in_tokens INTEGER, "
                           "out_tokens INTEGER, latency_ms INTEGER, dropped_turns INTEGER, prompt_sha TEXT);")  # src/db.rs: the table, then dropped_turns and prompt_sha
        # every source that writes a summary_log row (a LogRow or an INSERT into it, SQL string literals included), and every outcome word they write
        sources = {f.name: f.read_text(encoding="utf-8") for f in sorted((REPO / "src").rglob("*.rs"))}
        sources = {n: t for n, t in sources.items() if re.search(r"INSERT INTO summary_log|\bLogRow\b", t)}
        check("the source files that log a summary outcome", sorted(sources), ["digest.rs", "mod.rs", "setup.rs", "turn.rs"])
        words = set()
        for t in sources.values():
            for pat in (r'(?:\brow2?|LogRow::none)\("([a-z_]+)"', r'\boutcome(?:: | = )"([a-z_]+)"', r'\("([a-z_]+)", (?:None|Some)\b',
                        r"INSERT INTO summary_log\([^)]*\)\s*VALUES\s*\([^)]*'([a-z_]+)'"):
                words |= set(re.findall(pat, t))
        product = {"test", "written", "skip", "skipped_clean", "language", "rejected", "stale", "source_gone", "malformed", "skipped_malformed", "skipped_legacy",
                   "dropped_old", "cap_invalid", "setup_error", "limited", "failed"}
        done_words = {"written", "skip", "skipped_clean", "skipped_malformed"}  # the outcomes that consume a group (rejected is held, source_gone kept: Take::Hold, Take::Keep)
        check("the outcome words the product logs", sorted(words), sorted(product))
        check("the classification is exactly the product's words", sorted(set(SUMMARY_OK) | set(SUMMARY_FAULT_WORDS)), sorted(product))
        check("no word is both fine and a fault", sorted(set(SUMMARY_OK) & set(SUMMARY_FAULT_WORDS)), [])
        check("the completion list is exactly the consuming outcomes", sorted(SUMMARY_DONE), sorted(done_words))
        db_rs = (REPO / "src" / "db.rs").read_text(encoding="utf-8")
        check("the synthetic schema's columns are in the product's schema",
              [x in db_rs for x in ("pending_ms INTEGER", "ADD COLUMN dropped_turns", "ADD COLUMN prompt_sha", "model TEXT, outcome TEXT")] + ["DROP COLUMN pending_ms" in db_rs],
              [True, True, True, True, False])

        def sdb(rep, outcomes):
            rep.mbhome.mkdir(parents=True, exist_ok=True)
            c = sqlite3.connect(rep.mbhome / "membaton.db")
            c.execute(SUMMARY_LOG_SQL)
            for i, o in enumerate(outcomes):
                sid = None if o == "test" else "S1"
                c.execute("INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms) VALUES (?,?,?,?,?,?,?,?,?,?)",
                          (i, None if o == "test" else "claude", sid, "codex", "m", o, 10, 5, 5, 100))
            c.commit()
            c.close()
        for outcomes, want in ((["test"], None), (["test", *sorted(set(SUMMARY_OK) - {"test"})], None), (["test", "malformed"], None), (["test", "malformed", "skipped_malformed"], None),
                               (["test", "skipped_legacy"], None), (["test", "dropped_old"], None),
                               (["test", "failed"], ["failed"]), (["test", "written", "limited"], ["limited"]), (["test", "setup_error"], ["setup_error"]),
                               (["test", "cap_invalid"], ["cap_invalid"]),
                               (["test", "input_fault"], ["unknown"]), (["test", "sample"], ["unknown"]), (["test", "<b>hostile detail</b>"], ["unknown"])):
            rep = mk("sum-" + secrets.token_hex(3))
            sdb(rep, outcomes)
            stopped = []
            rep.stop_daemon = lambda stopped=stopped: stopped.append(1)
            try:
                rep.guard_summary()
                got = (None, 0)
            except EvalAbort as e:
                got = (rep.out.get("summary_faults"), len(stopped)) if e.reason == "backend" else e.reason
            check(f"summary log {outcomes[1:] or outcomes}: the good test row passes, a later fault stops the run", got, (None, 0) if want is None else (want, 1))

        # ---- when a group's summary is final: the product's current schema and outcomes, read by the same query as a live run ----
        def fdb(name, rows, pending):
            d = tmp / name
            d.mkdir()
            c = sqlite3.connect(d / "membaton.db")
            c.executescript(SUMMARY_LOG_SQL + """CREATE TABLE session(host TEXT NOT NULL, session_id TEXT NOT NULL, pending_ms INTEGER, PRIMARY KEY(host, session_id));
                CREATE TABLE memory(id INTEGER PRIMARY KEY, seq INTEGER, kind TEXT, topic_key TEXT, state TEXT, trust TEXT, host TEXT, title TEXT, body TEXT);""")
            c.executemany("INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome, latency_ms) VALUES (?, 'claude', 'A1', 'codex', 'm', ?, 100)", list(enumerate(rows)))
            c.execute("INSERT INTO session(host, session_id, pending_ms) VALUES ('claude', 'A1', ?)", (1 if pending else None,))
            c.commit()
            c.close()
            return d
        final = lambda rows, pending: summary_final(dbq(fdb("f-" + secrets.token_hex(3), rows, pending) / "membaton.db", {"A1"}))
        check("malformed, retried and still pending, is not final", final(["malformed"], True), False)
        check("malformed then skipped_malformed, nothing pending, is final", final(["malformed", "skipped_malformed"], False), True)
        check("malformed then skipped_malformed that leaves pending work is not final", final(["malformed", "skipped_malformed"], True), False)
        check("a written result that leaves pending work is not final", final(["written"], True), False)
        check("skipped_legacy alone never marks a new turn done", final(["skipped_legacy"], False), False)
        check("rejected alone (held, nothing consumed) is not final", final(["rejected"], False), False)
        check("source_gone alone (kept, nothing consumed) is not final", final(["source_gone"], False), False)
        check("rejected then the retention drop clearing pending is not final", final(["rejected", "dropped_old"], False), False)
        check("source_gone then the retention drop clearing pending is not final", final(["source_gone", "dropped_old"], False), False)
        check("skipped_legacy and a retried malformed answer is not final", final(["skipped_legacy", "malformed"], True), False)
        check("each outcome alone, nothing pending: only a consuming one is final", sorted(o for o in product if final([o], False)), sorted(done_words))
        # both waits on that data: a retried malformed answer that never finishes fails at the 900 s limit before anything is observed or hidden; a finished one goes on
        saved_time = g["time"]

        class Clock2:
            t = 0.0
            time = staticmethod(lambda: Clock2.t)
            sleep = staticmethod(lambda s: setattr(Clock2, "t", Clock2.t + s))
            strftime = staticmethod(saved_time.strftime)  # log() stamps its lines
        try:
            g["time"] = Clock2
            unfinished = "failed after 900 s; nothing observed or hidden"
            for rows, pending, want in ((["malformed"], True, unfinished), (["rejected", "dropped_old"], False, unfinished), (["source_gone", "dropped_old"], False, unfinished),
                                        (["malformed", "skipped_malformed"], False, "went on; ['observe', 'hide']")):
                for path in ("main", "now"):
                    d = fdb("w-" + secrets.token_hex(3), rows, pending)
                    st = type("Stub2", (), {"mbhome": d, "a_host": "claude", "claude_sids": {"A1"}, "codex_threads": set(), "out": {}, "ev": d, "secret": "unused-secret", "calls": [],
                                            "guard_summary": lambda self: None, "observe_checkpoint": lambda self: self.calls.append("observe"),
                                            "hide": lambda self, keep=None: self.calls.append("hide") or []})()
                    Clock2.t = 0.0
                    try:
                        (Rep.wait_summary(st) if path == "main" else Rep.finish_now_summary(st, d / "membaton.db", {"A1"}, {"B1"}, {}))
                        got = "went on"
                    except SummaryNotFinal:
                        got = f"failed after {Clock2.t:.0f} s" if Clock2.t >= 900 else "failed early"
                    got = f"{got}; {st.calls or 'nothing observed or hidden'}"
                    check(f"{path} wait on {rows}, pending {pending}", got, want)
        finally:
            g["time"] = saved_time

        # ---- seed: a setup fault ends before the paid summarizer check ----
        g["bootstrap_token"] = lambda home: None
        g["mem_rows"] = lambda db: planted
        home_ok = mkhome(tmp / "seed-home")

        private = tmp / "summary-profile"
        worker_temp = Path(profile_vars(private, "mb")["LOCALAPPDATA"]) / "Temp"
        check("summary child TEMP exists under the isolated profile", worker_temp.is_dir() and worker_temp.is_relative_to(private), True)
        worker_temp.rmdir()
        worker_temp.touch()
        try:
            profile_vars(private, "mb")
        except EvalAbort as error:
            check("summary child TEMP collision refused", error.reason, "isolation")
        else:
            check("summary child TEMP collision refused", False, True)

        def seeded(fail=None, home=home_ok, sum_exit=0):
            rep = mk("seed-" + secrets.token_hex(3), codex_home=home)
            seen = []

            def cli(cwd, *a, **kw):
                seen.append(a[0])
                if fail == a[0]:
                    return {"exit": 1, "out": ""}
                return {"exit": sum_exit if a[0] == "summarizer" else 0, "out": "(none)" if a[0] == "list" else ""}
            rep.cli, rep.start_daemon, rep.stop_daemon = cli, lambda *a: None, lambda: None
            try:
                rep.seed()
                got = "ok"
            except EvalAbort as e:
                got = e.reason
            return got, "summarizer" in seen
        check("seed: all good reaches the summarizer check", seeded(), ("ok", True))
        check("seed: a failing seed command aborts before the paid check", seeded(fail="decision"), ("setup", False))
        check("seed: a failing list aborts before the paid check", seeded(fail="list"), ("setup", False))
        check("seed: a missing catalog aborts before the paid check", seeded(home=mkhome(tmp / "h-nocat", models=False)), ("setup", False))
        check("seed: a failing summarizer check is a backend abort", seeded(sum_exit=1), ("backend", True))

        # No host or account. The executable stub must not even be called on a machine without link support.
        def probe(kind):
            home = mkhome(tmp / ("worker-" + kind))
            rep = mk("worker-" + kind, codex_home=home)
            rep.mbhome.mkdir(parents=True)
            rep.home_base = home_base(home)
            db = rep.mbhome / "membaton.db"
            with contextlib.closing(sqlite3.connect(db)) as conn:
                conn.executescript("CREATE TABLE meta(k,v); CREATE TABLE summary_log(outcome,latency_ms);")
            called = []

            def stub(*a, **kw):
                called.append(True)
                with contextlib.closing(sqlite3.connect(db)) as conn:
                    route = "fallback " + str(home) if kind == "fallback" else str(home / "auth.json")
                    conn.execute("INSERT INTO meta VALUES('summary_codex_home', ?)", (route,))
                    conn.execute("INSERT INTO summary_log VALUES(?, 1)", ("test" if kind in ("ok", "fallback") else "private detail",))
                    conn.commit()
                if kind == "exception":
                    (home / "state.sqlite").touch()
                    raise EvalAbort("timeout", "fixture")
                return {"exit": int(kind == "failed"), "out": "private detail"}

            rep.cli = stub
            try:
                with unittest.mock.patch.dict(g, worker_link_supported=lambda _: kind != "unsupported"):
                    rep.check_summary_worker()
                reason = "ok"
            except EvalAbort as err:
                reason = err.reason
            info = rep.out["summary_probe"]
            check("summary diagnostic retains fixed codes only " + kind,
                  any(x in json.dumps(rep.out) for x in ("private detail", home.name)), False)
            return reason, len(called), info["route"], info["outcomes"], info["reached"], bool(info["home"])

        import unittest.mock
        check("summary refuses before CLI", probe("unsupported"), ("isolation", 0, "unknown", {}, 0, False))
        check("summary linked route", probe("ok"), ("ok", 1, "linked", {"test": 1}, 1, False))
        check("summary refuses fallback", probe("fallback"), ("isolation", 1, "fallback", {"test": 1}, 1, False))
        check("summary failure kept", probe("failed"), ("backend", 1, "linked", {"unknown": 1}, 1, False))
        check("summary exception still checks home", probe("exception"), ("timeout", 1, "linked", {"unknown": 1}, 1, True))
        codes = tmp / "stop-codes.db"
        with contextlib.closing(sqlite3.connect(codes)) as conn:
            conn.execute("CREATE TABLE meta(k PRIMARY KEY,v)")
            check("no recorded stop", summary_stop_code(codes), "none")
            for value, label in [("Codex rejected the login", "login"), ("Codex left an MCP server on", "mcp"),
                                 ("Codex rejected the login: untrusted text", "unknown")]:
                conn.execute("INSERT OR REPLACE INTO meta VALUES('summary_stop_cause_codex', ?)", (value,))
                conn.commit()
                check("summary stop category " + label, summary_stop_code(codes), label)

        # ---- the Codex test home guard ----
        def hr(path, lock="absent"):
            return home_reasons(path, lock)
        check("home: a marked clean home passes", hr(mkhome(tmp / "h1")), [])
        check("home: the lock is absent before and present after", (hr(tmp / "h1", "present"), (tmp / "h1" / ".eval-lock").write_text("") or hr(tmp / "h1", "present"), hr(tmp / "h1")),
              (["home_lock"], [], ["home_lock"]))
        check("home: no marker", hr(mkhome(tmp / "h2", marker=False)), ["home_unmarked"])
        h = mkhome(tmp / "h-hooks.json")
        (h / "hooks.json").write_text("x")
        check("home: hooks.json refused", hr(h), ["home_has_config"])
        check("home: no trust file", hr(mkhome(tmp / "h-notrust", trust=None)), ["home_trust_missing"])
        k = good_trust.splitlines()
        for nm, text in (("any other config", "x"), ("an extra table", good_trust + "[x]\na = 1\n"), ("an empty hash", good_trust.replace("sha256:00", "", 1)),
                         ("an extra field", good_trust + 'other = "y"\n'), ("a missing hook", "\n".join(k[:-2]) + "\n"),
                         ("a foreign key", good_trust.replace("session_start", "pre_tool_use")), ("a path outside the session flags", good_trust.replace("<session-flags>", "work")),
                         ("a second header", good_trust + "[hooks.state]\n"), ("an oversize file", good_trust + "#" * 5000)):
            check(f"home: trust with {nm} is refused", hr(mkhome(tmp / f"h-t-{secrets.token_hex(3)}", trust=text)), ["home_trust_invalid"])
        h = mkhome(tmp / "h-tlink")
        os.link(h / "config.toml", tmp / "trust-other")
        check("home: a shared trust inode is refused", hr(h), ["home_trust_invalid"])
        h = mkhome(tmp / "h-sqlite")
        (h / "logs_2.sqlite").write_text("")
        check("home: a state database in the home is refused", hr(h), ["home_has_state"])
        # ---- the fixed Codex selection ----
        def levels(*e):
            return json.dumps({"models": [{"slug": SUMMARY_MODEL, "supported_reasoning_levels": [{"effort": x} for x in e]}]})
        h = mkhome(tmp / "h-sel")
        check("the comparison defaults of the options are unchanged unless a launcher overrides them",
              (lambda ns: (ns.codex_model, ns.codex_effort))(run_parser().parse_args([])), ("gpt-6.2-sol", "medium"))
        check("the options stay selectable", (lambda ns: (ns.codex_model, ns.codex_effort))(run_parser().parse_args(["--codex-model", "x-1", "--codex-effort", "high"])), ("x-1", "high"))
        for nm, cat, pair, want in (("legacy catalog, low", None, (SUMMARY_MODEL, "low"), []), ("legacy catalog, medium", None, (SUMMARY_MODEL, "medium"), ["selection_effort"]),
                                    ("advertised low", levels("low", "medium"), (SUMMARY_MODEL, "low"), []), ("advertised medium, the default effort", levels("low", "medium"), (SUMMARY_MODEL, "medium"), []),
                                    ("advertised high", levels("high"), (SUMMARY_MODEL, "high"), []), ("advertised none", levels("none"), (SUMMARY_MODEL, "none"), []),
                                    ("low not advertised", levels("medium"), (SUMMARY_MODEL, "low"), ["selection_effort"]),
                                    ("two entries", json.dumps({"models": [{"slug": SUMMARY_MODEL}] * 2}), (SUMMARY_MODEL, "low"), ["selection_catalog"]),
                                    ("a model the catalog lacks", levels("low"), ("gpt-6.2-sol", "low"), ["selection_catalog"])):
            if cat:
                (h / "models_cache.json").write_text(cat)
            check(f"selection: {nm}", selection_reasons(h, *pair), want)
        # ---- no unintended home writes after a turn ----
        h = mkhome(tmp / "h-writes")
        (h / "session_index.jsonl").write_text("{}")  # a legacy index already there may change
        base = home_base(h)
        check("home writes: nothing added is fine", home_writes(h, base), [])
        (h / "sessions" / "d").mkdir(parents=True)
        (h / "session_index.jsonl").write_text('{"id":"x"}')
        check("home writes: sessions and their index are allowed", home_writes(h, base), [])
        (h / "history.jsonl").write_text("")
        check("home writes: any other new name is a write", home_writes(h, base), ["home_write"])
        (h / "history.jsonl").unlink()
        (h / "sessions" / "d" / "logs_2.sqlite-shm").write_text("")
        check("home writes: a state database anywhere is a write", home_writes(h, base), ["home_write"])
        (h / "sessions" / "d" / "logs_2.sqlite-shm").unlink()
        (h / "config.toml").write_text(good_trust.replace("sha256:00", "sha256:01", 1))
        check("home writes: changed trust is caught", home_writes(h, base), ["home_trust_changed"])
        (h / "config.toml").write_text("x")
        check("home writes: broken trust is caught", home_writes(h, base), ["home_trust_invalid"])

        # the six generated kinds, by exact path and shape, and only when new
        def gen(name, setup, want, manifest=None, pre=None):
            hh = mkhome(tmp / f"h-gen-{secrets.token_hex(3)}")
            if pre:
                pre(hh)
            b = home_base(hh)
            setup(hh)
            check(f"home writes: {name}", home_writes(hh, b, manifest), want)

        def put(rel, data=b"", old=False):
            def f(hh):
                p = hh / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(data)
            return f

        def all_of(*fs):
            return lambda hh: [x(hh) for x in fs]
        uuid36 = str(uuid.uuid4()).encode()
        today = time.strftime("%Y-%m-%d", time.gmtime())
        log_name = f".sandbox/sandbox.{today}.log"
        skills = all_of(put("skills/.system/.codex-system-skills.marker", b"x" * 17), put("skills/.system/a/SKILL.md", b"s" * 30), put("skills/.system/a/agents/o.yaml", b"y" * 5))
        man = {"a": None, "a/SKILL.md": 30, "a/agents": None, "a/agents/o.yaml": 5}
        gen("installation_id of 36 bytes", put("installation_id", uuid36), [])
        gen("installation_id of another size", put("installation_id", uuid36[:35]), ["home_write"])
        gen("installation_id of 36 bytes that is no UUID", put("installation_id", b"x" * 36), ["home_write"])
        gen(".sandbox_migration of 3 bytes", put(".sandbox_migration", b"abc"), [])
        gen(".sandbox_migration of another size", put(".sandbox_migration", b"ab"), ["home_write"])
        gen("a new dated sandbox log", put(log_name, b"l"), [])
        gen("a sandbox log with another name", put(".sandbox/sandbox.today.log", b"l"), ["home_write"])
        gen("a nested sandbox file", put(f".sandbox/x/sandbox.{today}.log", b"l"), ["home_write"])
        gen("a sandbox log of another UTC day", put(".sandbox/sandbox.2020-01-01.log", b"l"), ["home_write"])
        hh = mkhome(tmp / "h-midnight")
        b = home_base(hh)
        put(".sandbox/sandbox.2020-01-01.log", b"l")(hh)
        check("home writes: the launch day's log passes after midnight, any other day does not", (home_writes(hh, (*b[:2], "2020-01-01")), home_writes(hh, (*b[:2], "2020-01-02"))), ([], ["home_write"]))
        def capdoc(n=1, **over):
            d = {"workspace": "S-1-5-21-1-2-3-1001", "readonly": "S-1-5-21-1-2-3-1002",
                 "workspace_by_cwd": {f"c:/w/p{i}": "S-1-5-21-1-2-3-2000" for i in range(n)},
                 "writable_root_by_path": {f"c:/w/p{i}": "S-1-5-21-1-2-3-2001" for i in range(n)}}
            d.update(over)
            return json.dumps({k: v for k, v in d.items() if v is not None}).encode()
        gen("a valid new cap_sid", put("cap_sid", capdoc()), [])
        gen("a valid new cap_sid with a few hundred entries", put("cap_sid", capdoc(300)), [])
        gen("cap_sid that is not JSON", put("cap_sid", b"s" * 700), ["home_write"])
        gen("cap_sid that is not UTF-8", put("cap_sid", b"\xff\xfe{}"), ["home_write"])
        gen("cap_sid with an extra key", put("cap_sid", capdoc(extra="S-1-5-21-1")), ["home_write"])
        gen("cap_sid with a missing key", put("cap_sid", capdoc(readonly=None)), ["home_write"])
        gen("cap_sid with a non-SID workspace", put("cap_sid", capdoc(workspace="x")), ["home_write"])
        gen("cap_sid with a non-SID map value", put("cap_sid", capdoc(workspace_by_cwd={"c:/w": "not-a-sid"})), ["home_write"])
        gen("cap_sid with a non-string map value", put("cap_sid", capdoc(writable_root_by_path={"c:/w": 5})), ["home_write"])
        gen("cap_sid with a map that is a list", put("cap_sid", capdoc(workspace_by_cwd=["S-1-5-21-1"])), ["home_write"])
        gen("cap_sid that is a JSON list", put("cap_sid", b'["S-1-5-21-1"]'), ["home_write"])
        gen("cap_sid over the size cap", put("cap_sid", capdoc(n=0) + b" " * CAP_SID_MAX), ["home_write"])
        gen("cap_sid as a folder", lambda hh: (hh / "cap_sid").mkdir(), ["home_write"])
        gen("cap_sid with a second link", lambda hh: (put("cap_sid", capdoc())(hh), os.link(hh / "cap_sid", hh.parent / f"capsid-other-{secrets.token_hex(3)}")), ["home_write"])
        gen("cap_sid inside a folder", put(".sandbox/cap_sid", capdoc()), ["home_write"], pre=lambda hh: (hh / ".sandbox").mkdir())
        gen("cap_sid with another name", put("cap_sid2", capdoc()), ["home_write"])
        hh = mkhome(tmp / "h-capsid-link")
        b = home_base(hh)
        junction(hh / "cap_sid", tmp / "h-capsid-target")
        check("home writes: cap_sid as a junction is unsafe", home_writes(hh, b), ["home_unsafe", "home_write"])
        gen("the lock file of 0 bytes", put("thread-writer-locks/.coordination.lock"), [])
        gen("a lock file with content", put("thread-writer-locks/.coordination.lock", b"1"), ["home_write"])
        gen("another file in the lock folder", put("thread-writer-locks/other"), ["home_write"])
        gen("the empty tmp/arg0-windows folder", lambda hh: (hh / "tmp" / "arg0-windows").mkdir(parents=True), [])
        gen("a file inside tmp/arg0-windows", all_of(lambda hh: (hh / "tmp" / "arg0-windows").mkdir(parents=True), put("tmp/arg0-windows/x")), ["home_write"])
        gen("a file in tmp", put("tmp/x"), ["home_write"])
        gen("skills/.system with the marker and the manifest's files", skills, [], man)
        gen("skills/.system without a manifest", skills, ["home_write"])
        gen("skills/.system with a size differing from the manifest", skills, ["home_write"], {**man, "a/SKILL.md": 31})
        gen("skills/.system with a file the manifest lacks", all_of(skills, put("skills/.system/a/extra")), ["home_write"], man)
        gen("a file beside skills/.system", all_of(skills, put("skills/other")), ["home_write"], man)
        gen("a new entry inside an existing folder", put(".sandbox/extra"), ["home_write"], pre=lambda hh: (hh / ".sandbox").mkdir())
        gen("a new dated log inside an existing sandbox folder", put(log_name, b"l"), [], pre=lambda hh: (hh / ".sandbox").mkdir())

        # what was there must stay the same file: never exempt, however the entry looks
        def changed(name, pre, act):
            hh = mkhome(tmp / f"h-chg-{secrets.token_hex(3)}")
            pre(hh)
            b = home_base(hh)
            act(hh)
            check(f"home writes: {name}", home_writes(hh, b), ["home_write"])

        def bump(p):
            st = os.stat(p)
            os.utime(p, ns=(st.st_atime_ns, st.st_mtime_ns + 1_000_000_000))
        changed("a preexisting file rewritten with the same size", lambda hh: None, lambda hh: ((hh / "models_cache.json").write_bytes(
            (hh / "models_cache.json").read_bytes()[::-1]), bump(hh / "models_cache.json")))
        changed("a preexisting file removed", lambda hh: None, lambda hh: (hh / "models_cache.json").unlink())
        changed("a preexisting file replaced by a copy", lambda hh: None, lambda hh: (shutil.copy2(hh / "auth.json", hh / "auth.new"), os.replace(hh / "auth.new", hh / "auth.json")))
        changed("a preexisting login grown", lambda hh: None, lambda hh: (hh / "auth.json").write_bytes(b"{}  "))
        changed("a preexisting dated sandbox log appended", put(log_name, b"l"), put(log_name, b"ll"))
        changed("a preexisting cap_sid rewritten into a non-JSON file", put("cap_sid", capdoc()), put("cap_sid", b"ab"))
        changed("a preexisting cap_sid rewritten with an extra key", put("cap_sid", capdoc()), put("cap_sid", capdoc(extra="S-1-5-21-1")))
        changed("a preexisting cap_sid rewritten with a missing key", put("cap_sid", capdoc()), put("cap_sid", capdoc(workspace=None)))
        changed("a preexisting cap_sid rewritten with a non-SID value", put("cap_sid", capdoc()), put("cap_sid", capdoc(workspace="x")))
        changed("a preexisting cap_sid rewritten with a map that is not an object", put("cap_sid", capdoc()), put("cap_sid", capdoc(workspace_by_cwd="S-1-5-21-1")))
        changed("a preexisting cap_sid rewritten over the size cap", put("cap_sid", capdoc()), put("cap_sid", capdoc(n=0) + b" " * CAP_SID_MAX))
        changed("a preexisting cap_sid replaced by a folder", put("cap_sid", capdoc()), lambda hh: ((hh / "cap_sid").unlink(), (hh / "cap_sid").mkdir()))
        changed("a preexisting cap_sid removed", put("cap_sid", capdoc()), lambda hh: (hh / "cap_sid").unlink())
        changed("a valid cap_sid rewrite does not excuse another changed entry", put("cap_sid", capdoc()), lambda hh: (put("cap_sid", capdoc(2))(hh), (hh / "auth.json").write_bytes(b"{}  ")))
        # a valid baseline cap_sid rewritten with one more entry, then again across two turns, with the run-wide record
        hh = mkhome(tmp / "h-capsid-wide")
        put("cap_sid", capdoc(1))(hh)
        b, seen, got = home_base(hh), {}, []
        for n in (2, 3):
            put("cap_sid", capdoc(n))(hh)
            got.append(home_writes(hh, b, man, seen))
        check("run-wide home: a baseline cap_sid rewritten with one more entry on each of two turns", got, [[], []])
        hh = mkhome(tmp / "h-capsid-wide2")
        b, seen, got = home_base(hh), {}, []
        for n in (1, 2, 3):
            put("cap_sid", capdoc(n))(hh)
            got.append(home_writes(hh, b, man, seen))
        put("cap_sid", b"junk")(hh)
        got.append(home_writes(hh, b, man, seen))
        check("run-wide home: a new cap_sid grows across turns and a later invalid one stops", got, [[], [], [], ["home_write"]])

        # a rewritten models_cache.json (the CLI refreshes it): accepted only with the run's pair and both models still listed
        def entries(*slugs):
            return json.dumps({"models": [{"slug": s, "supported_reasoning_levels": [{"effort": "low"}]} for s in slugs]})

        def recache(name, text, want, pair=("work-1", "low"), also=None):
            hh = mkhome(tmp / f"h-cache-{secrets.token_hex(3)}")
            (hh / "models_cache.json").write_text(entries(SUMMARY_MODEL, "work-1"))
            b = home_base(hh)
            (hh / "models_cache.json").write_text(text)
            if also:
                also(hh)
            check(f"home writes: {name}", home_writes(hh, b, pair=pair), want)
        recache("a models cache rewritten with both models", entries(SUMMARY_MODEL, "work-1", "extra"), [])
        recache("a models cache rewritten without the work model", entries(SUMMARY_MODEL, "extra"), ["home_write"])
        recache("a models cache rewritten without the summarizer model", entries("work-1", "extra"), ["home_write"])
        recache("a models cache rewritten unparsable", "{", ["home_write"])
        recache("a models cache rewritten without the work effort", entries(SUMMARY_MODEL, "work-1", "extra"), ["home_write"], pair=("work-1", "medium"))
        recache("a rewritten models cache without the run's pair is a change", entries(SUMMARY_MODEL, "work-1", "extra"), ["home_write"], pair=None)
        recache("a valid models cache does not excuse another changed entry", entries(SUMMARY_MODEL, "work-1", "extra"), ["home_write"], also=lambda hh: (hh / "auth.json").write_bytes(b"{}  "))
        recache("a valid models cache does not excuse a state database", entries(SUMMARY_MODEL, "work-1", "extra"), ["home_write"], also=lambda hh: (hh / "logs_2.sqlite").write_text(""))
        recache("a valid models cache does not excuse a new entry", entries(SUMMARY_MODEL, "work-1", "extra"), ["home_write"], also=lambda hh: (hh / "history.jsonl").write_text(""))
        recache("a models cache replaced by a folder", "x", ["home_write"], also=lambda hh: ((hh / "models_cache.json").unlink(), (hh / "models_cache.json").mkdir()))
        h = mkhome(tmp / "h-trust-ident")
        b = home_base(h)
        shutil.copy2(h / "config.toml", h / "c.new")
        os.replace(h / "c.new", h / "config.toml")
        check("home writes: a trust file replaced by an identical copy is a change", home_writes(h, b), ["home_trust_changed"])
        for nm, mk_bad in (("a trust file with a second link", lambda hh: os.link(hh / "config.toml", tmp / f"cfg-other-{secrets.token_hex(3)}")),
                           ("a state database", lambda hh: (hh / "logs_2.sqlite").write_text("")),
                           ("a junction", lambda hh: junction(hh / "lnk", tmp / f"lnk-t-{secrets.token_hex(3)}"))):
            hh = mkhome(tmp / f"h-badbase-{secrets.token_hex(3)}")
            mk_bad(hh)
            try:
                home_base(hh)
                got = "accepted"
            except EvalAbort as e:
                got = e.reason
            check(f"home baseline: {nm} is refused before hashing", got, "isolation")
        changed("a preexisting folder replaced", lambda hh: (hh / "tmp").mkdir(), lambda hh: (shutil.rmtree(hh / "tmp"), (hh / "tmp").mkdir()))
        changed("a preexisting folder removed", lambda hh: (hh / "tmp").mkdir(), lambda hh: (hh / "tmp").rmdir())
        h = mkhome(tmp / "h-wlink")
        b = home_base(h)
        check("home writes: a junction anywhere is unsafe", (junction(h / "sessions-link", tmp / "h-wlink-target"), home_writes(h, b)), (True, ["home_unsafe", "home_write"]))
        man2 = tmp / "man-fix"
        put("skills/.system/.codex-system-skills.marker", b"m")(man2)
        put("skills/.system/a/SKILL.md", b"s" * 30)(man2)
        check("the offline inventory comes from fixture metadata, minus the marker", skills_manifest(man2), {"a": None, "a/SKILL.md": 30})

        # ---- the run-wide baseline: new daily logs only grow by appending, nothing seen is lost, a baseline log is untouched (U167) ----
        def wide(name, steps):
            hh = mkhome(tmp / f"h-wide-{secrets.token_hex(3)}")
            b, seen, got = home_base(hh), {}, []
            for act in steps:
                act(hh)
                got.append(home_writes(hh, b, man, seen))
            check(f"run-wide home: {name}", got, [[]] * (len(steps) - 1) + [["home_write"]] if name.startswith("stops") else [[]] * len(steps))

        def grow(data):
            def f(hh):
                with open(hh / log_name, "ab") as fh:
                    fh.write(data)
            return f
        sb = all_of(skills, put("installation_id", uuid36), put("thread-writer-locks/.coordination.lock"), lambda hh: (hh / "tmp" / "arg0-windows").mkdir(parents=True))
        wide("a new log grows by appending across turns and repetitions", [all_of(sb, put(log_name, b"abc")), grow(b"def"), lambda hh: None, grow(b"g" * 5000)])
        wide("stops when a new log is rewritten inside the old bytes", [all_of(sb, put(log_name, b"abc")), put(log_name, b"abX_more")])
        wide("stops when a new log shrinks", [all_of(sb, put(log_name, b"abcdef")), put(log_name, b"abc")])
        wide("stops when a new log is replaced by a copy with more bytes", [all_of(sb, put(log_name, b"abc")), lambda hh: ((hh / "l.new").write_bytes((hh / log_name).read_bytes() + b"d"), os.replace(hh / "l.new", hh / log_name))])
        wide("stops when a new log is lost", [all_of(sb, put(log_name, b"abc")), lambda hh: (hh / log_name).unlink()])
        wide("stops when another new entry is lost", [all_of(sb, put(log_name, b"abc")), lambda hh: (hh / "installation_id").unlink()])
        wide("stops when a new folder is lost", [all_of(sb, put(log_name, b"abc")), lambda hh: shutil.rmtree(hh / "tmp")])
        wide("stops when a new log is too large", [all_of(sb, put(log_name, b"x" * (LOG_CAP + 1)))])
        hh = mkhome(tmp / "h-wide-base")
        put(log_name, b"old")(hh)
        b = home_base(hh)
        grow(b"x")(hh)
        check("run-wide home: a baseline daily log stays an existing entry that must not change", home_writes(hh, b, man, {}), ["home_write"])
        st_ns = types.SimpleNamespace(codex_home=str(hh), home_manifest=man)
        check("the baseline day's log is refused before the first paid turn", [home_ready(home_base(hh), man), home_ready(home_base(mkhome(tmp / "h-ready")), None), home_ready(home_base(mkhome(tmp / "h-ready2")), man)], [["home_dayfile"], ["home_inventory"], []])
        try:
            home_state(st_ns)
            got = "accepted"
        except EvalAbort as e:
            got = e.reason
        check("home_state refuses such a baseline", got, "isolation")
        st_ns = types.SimpleNamespace(codex_home=str(mkhome(tmp / "h-state")), home_manifest=man)
        check("home_state keeps one baseline and record for every repetition", (home_state(st_ns) is home_state(st_ns), sorted(home_state(st_ns))), (True, ["base", "manifest", "seen"]))
        check("home_state's record stays out of run.json", sorted(run_args_record(st_ns)), ["codex_home"])
        with_inv = mkhome(tmp / "h-state2")
        put("skills/.system/a/SKILL.md", b"s")(with_inv)
        check("a home that already holds skills/.system needs no inventory", home_ready(home_base(with_inv), None), [])

        # ---- the trusted inventory file: a plain file pinned by its SHA-256, folders listed, no marker, no dots ----
        def inv_file(obj):
            p = tmp / f"inv-{secrets.token_hex(3)}.json"
            raw = obj if isinstance(obj, bytes) else json.dumps(obj).encode()
            p.write_bytes(raw)
            return p, hashlib.sha256(raw).hexdigest()

        def inv_got(obj, digest=None):
            p, d = inv_file(obj)
            try:
                return load_inventory(p, digest or d) == obj
            except SystemExit:
                return "refused"
        check("inventory: the reviewed shape is accepted", inv_got(man), True)
        for nm, bad_inv in (("an empty one", {}), ("a list", [1]), ("a folder missing for a file", {"a/SKILL.md": 30}), ("a file as a parent", {"a": 3, "a/b": 1}), ("a dot component", {"a": None, "a/..": 1}),
                            ("the marker", {".codex-system-skills.marker": 3}), ("a negative size", {"a": None, "a/b": -1}), ("a float size", {"a": None, "a/b": 1.5}), ("a bool size", {"a": None, "a/b": True}),
                            ("a path with a backslash", {"a\\b": 1}), ("a rooted path", {"/a": 1})):
            check(f"inventory: {nm} is refused", inv_got(bad_inv), "refused")
        check("inventory: another digest is refused", inv_got(man, "0" * 64), "refused")
        check("inventory: a malformed digest is refused", inv_got(man, "A" * 64), "refused")
        check("inventory: broken JSON is refused", inv_got(b"{not json"), "refused")
        try:
            load_inventory(tmp / "no-such.json", "0" * 64)
            got = "accepted"
        except SystemExit:
            got = "refused"
        check("inventory: a missing file is refused", got, "refused")

        # ---- stderr: a bounded pipe, nothing or exactly the known four lines, never kept ----
        four = ["one", "two", "three", "four"]
        g["ADVISORY"] = hashlib.sha256("\n".join(four).encode()).hexdigest().upper()
        try:
            for nm, data, want in (("empty", "", "none"), ("blank", " \n", "none"), ("exact", "\n".join(four), "official"), ("exact with a final newline", "\n".join(four) + "\n", "official"),
                                   ("three lines", "\n".join(four[:3]), "other"), ("a changed line", "\n".join([*four[:3], "4"]), "other"),
                                   ("five lines", "\n".join([*four, "x"]), "other"), ("a warning", "WARNING: x", "other"),
                                   ("more than the cap", "x" * (STDERR_CAP + 1), "other")):
                box = {"text": "", "over": False}
                drain_stderr(io.StringIO(data), box)
                check(f"stderr {nm}: held at most the cap, then dropped", (len(box["text"]) <= STDERR_CAP, codex_stderr(box), box["text"]), (True, want, ""))
        finally:
            g["ADVISORY"] = saved_adv
        h = mkhome(tmp / "h3")
        (h / "sessions" / "2026").mkdir(parents=True)
        check("home: empty session folders are fine", hr(h), [])
        (h / "sessions" / "2026" / "rollout-x.jsonl").write_text("{}")
        check("home: a foreign rollout is refused", hr(h), ["home_has_sessions"])
        h = mkhome(tmp / "h4")
        check("home: a junction inside is refused", (junction(h / "link", tmp / "h4-target"), hr(h)), (True, ["home_unsafe"]))
        h = mkhome(tmp / "h5")
        os.link(h / "auth.json", tmp / "auth-other")
        check("home: a shared login inode is refused without opening it", hr(h), ["home_login_unsafe"])
        check("home: no login", hr(mkhome(tmp / "h6", auth=False)), ["home_login_missing"])
        check("home: no model catalog", hr(mkhome(tmp / "h7", models=False)), ["home_catalog_missing"])
        h = mkhome(tmp / "h8")
        (h / "models_cache.json").write_text(json.dumps({"models": [{"slug": "other"}]}))
        check("home: a catalog without the summary model", hr(h), ["home_catalog_model"])
        h = mkhome(tmp / "h9")
        os.link(h / "models_cache.json", tmp / "cat-other")
        check("home: a shared catalog inode is refused", hr(h), ["home_catalog_missing"])
        check("home: a missing home", hr(tmp / "nope"), ["home_missing"])

        # ---- filesystem: links are removed, never followed; only owned folders go ----
        d = tmp / "fs1"
        (d / "inner").mkdir(parents=True)
        tgt = tmp / "fs1-target"
        tgt.mkdir()
        (tgt / "benign.txt").write_text("keep")
        ok = junction(d / "inner" / "lnk", tgt)
        safe_remove(d, tmp)
        check("safe_remove: a junction goes, its target survives", (ok, os.path.lexists(d), (tgt / "benign.txt").read_text()), (True, False, "keep"))
        try:
            safe_remove(tgt, tmp / "elsewhere")
            got = "removed"
        except (OSError, EvalAbort, ValueError):
            got = "refused"
        check("safe_remove: a path outside its root is refused", (got, (tgt / "benign.txt").exists()), ("refused", True))
        ro = tmp / "fs2"
        ro.mkdir()
        (ro / "ro.txt").write_text("x")
        os.chmod(ro / "ro.txt", stat.S_IREAD)
        other = tmp / "fs2-other"
        other.write_text("shared")
        os.link(other, ro / "shared.txt")
        safe_remove(ro, tmp)
        check("safe_remove: a read-only file goes, a shared inode is unlinked without chmod", (os.path.lexists(ro), other.read_text(), bool(os.stat(other).st_mode & stat.S_IWRITE)), (False, "shared", True))

        # ---- a real setup and cleanup under a paired run's folder name ----
        rep = mk("setup1")
        try:
            rep.setup(Path(sys.executable))  # a genuine installed executable as the inert copy source (setup only copies it)
            got = (rep.t.is_dir(), rep.mb.is_file(), (rep.work / ".git").is_dir())
        except EvalAbort as e:
            got = e.reason
        rep.cleanup()
        check("a real setup and cleanup work under the paired run folder name", (got, os.path.lexists(rep.t), os.path.lexists(rep.homes)), ((True, True, True), False, False))

        # ---- ownership and daemon-aware hiding ----
        rep = mk("own1")
        rep.t.mkdir(parents=True)
        (rep.t / "marker.txt").write_text("not ours")
        try:
            rep.claim()
            got = "claimed"
        except EvalAbort as e:
            got = e.reason
        rep.cleanup()
        check("a colliding test folder aborts and is never deleted", (got, (rep.t / "marker.txt").exists(), rep.out["cleanup"]["test_folder_left"]), ("setup", True, False))
        rep = mk("own2")
        rep.homes.mkdir(parents=True)
        (rep.homes / "marker.txt").write_text("not ours")
        try:
            rep.claim()
        except EvalAbort:
            pass
        rep.cleanup()
        check("a colliding profiles folder is kept while the test folder (ours) is removed", (os.path.lexists(rep.t), (rep.homes / "marker.txt").exists(), (rep.owns_t, rep.owns_homes)), (False, True, (True, False)))
        rep = mk("own3")
        rep.claim()
        (rep.homes / "a").mkdir()
        rep.cleanup()
        check("both owned folders are removed by cleanup", (os.path.lexists(rep.t), os.path.lexists(rep.homes), rep.out["cleanup"]["test_folder_left"]), (False, False, False))
        rep = mk("own4")
        rep.claim()
        rep.deferred = True
        rep.cleanup()
        check("a deferred cleanup deletes nothing and reports the folders left", (os.path.lexists(rep.t), os.path.lexists(rep.homes), rep.out["cleanup"]["test_folder_left"]), (True, True, True))
        shutil.rmtree(rep.t, ignore_errors=True)
        shutil.rmtree(rep.homes, ignore_errors=True)
        rep = mk("hide1")
        rep.claim()
        for n in ("mb", "a", "b-on"):
            (rep.homes / n / "AppData").mkdir(parents=True)
        for n in ("mb", "a"):
            (rep.tmp).mkdir(exist_ok=True)
            (rep.tmp / n).mkdir()
        rep.daemon = object()
        rep.hide()
        check("hide keeps a running daemon's profile and TEMP", (sorted(p.name for p in rep.homes.glob("*")), sorted(p.name for p in rep.tmp.glob("*"))), (["mb"], ["mb"]))
        rep.daemon = None
        rep.hide()
        check("hide removes them once the daemon is stopped", (list(rep.homes.glob("*")), list(rep.tmp.glob("*"))), ([], []))
        rep.cleanup()
        ch = mkhome(tmp / "idx-home")
        rep = mk("hide2", codex_home=ch)
        rep.claim()
        rep.codex_threads = {"thr1"}
        (ch / "sessions" / "d").mkdir(parents=True)
        (ch / "sessions" / "d" / "rollout-thr1.jsonl").write_text("{}")
        (ch / "session_index.jsonl").write_text('{"id":"thr1"}\n{"id":"other"}\n')
        rep.hide()
        check("hide rewrites a plain session index and removes our rollout", ((ch / "session_index.jsonl").read_text(), os.path.lexists(ch / "sessions" / "d" / "rollout-thr1.jsonl")), ('{"id":"other"}\n', False))
        (ch / "sessions" / "d" / "rollout-thr1.jsonl").write_text("{}")
        os.replace(ch / "session_index.jsonl", tmp / "idx-main")
        os.link(tmp / "idx-main", ch / "session_index.jsonl")
        try:
            rep.hide()
            got = "went on"
        except EvalAbort as e:
            got = e.reason
        check("hide refuses a session index with a shared inode before touching it", (got, (tmp / "idx-main").read_text()), ("isolation", '{"id":"other"}\n'))
        rep.cleanup()
        rep = mk("hf")
        rep.claim()
        (rep.homes / "a" / ".claude" / "projects" / "p").mkdir(parents=True)
        f = rep.homes / "a" / ".claude" / "projects" / "p" / "SID.jsonl"
        f.write_text("{}")
        os.link(f, tmp / "hf-other")
        try:
            rep.host_files("claude", "SID")
            got = "read"
        except EvalAbort as e:
            got = e.reason
        check("a hard-linked host record is never read", got, "isolation")
        rep.cleanup()

        # ---- the probe: incomplete or foreign is an isolation abort ----
        for b, outs, want in (("codex", "0\nC:\\x\\{h}\\probe", "ok"), ("codex", "3\nC:\\x\\{h}\\probe", "isolation"), ("codex", "0\nC:\\elsewhere", "isolation"),
                              ("codex", "", "isolation"), ("claude", "1\n/{h}/probe", "ok"), ("claude", "2\n/{h}/probe", "isolation")):
            rep = mk("pr-" + secrets.token_hex(3), b=b)
            rep.turn = lambda *a, o=outs.replace("{h}", rep.homes.name), **k: (None, {"outputs": o})
            try:
                rep.probe_home()
                got = "ok"
            except EvalAbort as e:
                got = e.reason
            check(f"probe ({b}, {outs[:1] or 'empty'}): {want}", got, want)

        # ---- deferred state is never lost: cleanup, the first repetition and the pre-run steps ----
        def hang(*a, **k):
            raise EvalAbort("timeout", "a command timed out", deferred=True)
        g["sh"] = hang
        rep = mk("def1")
        rep.claim()
        rep.daemon = object()
        rep.cleanup()
        check("a daemon stop that times out in cleanup keeps every folder and says so", (rep.deferred, os.path.lexists(rep.t), os.path.lexists(rep.homes), rep.out["cleanup"]["deferred"]), (True, True, True, True))
        shutil.rmtree(rep.t, ignore_errors=True)
        shutil.rmtree(rep.homes, ignore_errors=True)
        g["sh"] = saved["sh"]
        home_run = mkhome(tmp / "run-home")
        (home_run / ".eval-lock").write_text("")

        def rr(session_a):
            Rep.setup = lambda self, exe: self.claim()
            Rep.seed = lambda self: setattr(self, "daemon", object())
            Rep.session_a = session_a
            d = tmp / "runs" / ("20261213-010203-claude-codex+codex-claude-" + secrets.token_hex(3))
            d.mkdir(parents=True)
            ns = types.SimpleNamespace(claude_model="sonnet", claude_effort="medium", codex_model="m", codex_effort="medium", codex_home=str(home_run), probe_home=False, home_manifest=man)
            try:
                run_rep(ns, d, None, "claude", "codex", 1, "main", ["on"], 1)
                return "went on"
            except EvalAbort as e:
                return (e.reason, e.deferred)
        g["sh"] = hang
        check("a host failure followed by a cleanup that cannot stop the daemon aborts as deferred", rr(lambda self: (_ for _ in ()).throw(EvalAbort("host", "x"))), ("host", True))
        g["sh"] = saved["sh"]
        for k in ("setup", "seed", "session_a"):
            setattr(Rep, k, saved_methods[k])
        g["REPO"] = tmp / "repo"
        (tmp / "repo").mkdir()
        run_args = types.SimpleNamespace(conds="on", pairs="claude-codex", reps=1, claude_version="2.1.251", codex_home=str(home_run),
                                         release_sha256=None)
        # Even an invalid registration must take the staged path and stop before a build or version probe.
        run_args.release_sha256 = "0" * 64
        calls = []
        g["sh"] = lambda *a, **kw: calls.append(a)
        try:
            run(run_args, home_run)
        except EvalAbort as err:
            check("registration refusal precedes every child", (err.reason, calls), ("isolation", []))
        else:
            check("invalid registration refused", False, True)
        run_args.release_sha256 = None
        g["DEFERRED"] = False
        g["sh"] = hang
        try:
            run(run_args, home_run)
        except EvalAbort:
            pass
        check("a build that times out marks the run deferred (the lock stays)", g["DEFERRED"], True)
        g["DEFERRED"] = False
        n = [0]

        def sh2(cmd, **k):
            n[0] += 1
            if n[0] == 1:
                return types.SimpleNamespace(returncode=0, stdout="", stderr="")
            raise EvalAbort("timeout", "a command timed out", deferred=True)
        g["sh"] = sh2
        try:
            run(run_args, home_run)
        except EvalAbort:
            pass
        left = [p for p in (tmp / "temp").glob("tmp*") if re.fullmatch(HOMES_RE, p.name)]
        check("a version call that times out keeps its profile and marks the run deferred", (g["DEFERRED"], len(left) >= 1), (True, True))
        g["DEFERRED"] = False
        g["sh"] = lambda cmd, **k: types.SimpleNamespace(returncode=1, stdout="", stderr="")
        try:
            run(run_args, home_run)
            got = "ran"
        except SystemExit:
            got = "exit"
        check("a failed build with its process ended leaves the run not deferred", (got, g["DEFERRED"]), ("exit", False))
        g["sh"] = saved["sh"]
        g["REPO"] = saved["REPO"]

        # ---- the monitor during a turn: fail closed, nothing silent ----
        g["SUMMARY_POLL"] = 0.1
        def finished(req):
            Path(req["out"]).write_text(json.dumps({"type": "result", "subtype": "success", "is_error": False, "session_id": "S"}) + "\n")
            return {"ok": True, "why": "ok", "exit": 0, "child": "na"}

        def watched(name, setup, ask_body, daemon=True):
            """One Claude turn against a fake launcher; returns (result, seen)."""
            rep = mk(name)
            rep.daemon = object() if daemon else None
            rep.stop_daemon = lambda rep=rep: setattr(rep, "stopped", True)
            rep.verify_records = lambda *a: None
            setup(rep)
            seen = {"alive_at_start": None}

            class F:
                def ask(self, req):
                    seen["alive"] = req["alive"]
                    seen["alive_at_start"] = os.path.lexists(req["alive"])
                    return ask_body(rep, req, seen)
            g["LAUNCH"] = F()
            t0 = time.time()
            try:
                rep.turn("claude", "a1", tmp, "p", None, True)
                got = "went on"
            except EvalAbort as e:
                got = (e.reason, e.deferred)
            return rep, got, seen, time.time() - t0

        def wait_cut(rep, req, child="exited", limit=6, stale_after=None):
            """The launcher's side of the fake: the turn ends when the liveness file is gone (or, optionally, stale); else it runs on."""
            until = time.time() + limit
            while time.time() < until:
                if not os.path.lexists(req["alive"]) or (stale_after and time.time() - os.stat(req["alive"]).st_mtime > stale_after):
                    return {"ok": False, "why": "launch_aborted", "exit": None, "child": child}
                time.sleep(0.05)
            return finished(req)

        def add_failed(rep):
            c = sqlite3.connect(rep.mbhome / "membaton.db")
            c.execute("INSERT INTO summary_log(at_ms, host, session_id, backend, model, outcome) VALUES (9, 'claude', 'S1', 'codex', 'm', 'failed')")
            c.commit()
            c.close()
        for child, want_def in (("exited", False), ("running", True)):
            rep, got, seen, secs = watched("w-fail-" + child, lambda rep: sdb(rep, ["test"]),
                                           lambda rep, req, seen, child=child: (add_failed(rep), wait_cut(rep, req, child))[1])
            check(f"a summarizer failure cuts the running Claude turn through the liveness file (child {child})",
                  (got, seen["alive_at_start"], secs < 4, rep.out.get("summary_faults"), getattr(rep, "stopped", False)), (("backend", want_def), True, True, ["failed"], True))
        rep, got, seen, secs = watched("w-corrupt", lambda rep: sdb(rep, ["test"]),
                                       lambda rep, req, seen: ((rep.mbhome / "membaton.db").write_bytes(b"not a database" * 50), wait_cut(rep, req))[1])
        check("a summary log that cannot be read while the daemon should run cuts the turn", (got, secs < 5, rep.out.get("monitor"), getattr(rep, "stopped", False)), (("backend", False), True, "log unreadable", True))
        rep, got, seen, secs = watched("w-missing", lambda rep: None, lambda rep, req, seen: wait_cut(rep, req))
        check("a missing summary log while the daemon should run stops before any turn", (got, seen["alive_at_start"]), (("backend", False), None))
        rep, got, seen, secs = watched("w-retired", lambda rep: None, lambda rep, req, seen: (time.sleep(0.5), finished(req))[1], daemon=False)
        check("with the daemon retired (off/ideal) no log is expected and the turn runs", (got, secs >= 0.5, rep.fault), ("went on", True, False))
        orig_observe = Rep.observe
        Rep.observe = lambda self: (_ for _ in ()).throw(RuntimeError("monitor bug"))
        try:
            rep, got, seen, secs = watched("w-bug", lambda rep: sdb(rep, ["test"]), lambda rep, req, seen: wait_cut(rep, req))
        finally:
            Rep.observe = orig_observe
        check("a monitor that raises cuts the turn and is never silent", (got, secs < 4, rep.out.get("monitor")), (("backend", False), True, "log unreadable"))
        real_unlink = os.unlink

        def no_unlink(p, *a, **k):
            if str(p).endswith("alive.flag"):
                raise OSError("denied")
            return real_unlink(p, *a, **k)
        os.unlink = no_unlink
        try:  # the monitor cannot remove the file: it stops refreshing it, and the launcher's staleness rule cuts the turn
            rep, got, seen, secs = watched("w-nounlink", lambda rep: sdb(rep, ["test"]),
                                           lambda rep, req, seen: (add_failed(rep), wait_cut(rep, req, stale_after=0.8))[1])
        finally:
            os.unlink = real_unlink
        check("a liveness file that cannot be removed goes stale and cuts the turn", (got, secs < 5), (("backend", False), True))
        rep, got, seen, secs = watched("w-healthy", lambda rep: sdb(rep, ["test", "written"]), lambda rep, req, seen: wait_cut(rep, req, stale_after=0.8, limit=1.5))
        check("a healthy monitor keeps the liveness file fresh for the whole turn", (got, secs >= 1.4, os.path.lexists(seen["alive"])), ("went on", True, False))
        g["SUMMARY_POLL"] = saved["SUMMARY_POLL"]
        check("run.json never records the launcher's internal nonce", sorted(run_args_record(types.SimpleNamespace(pairs="p", launcher_nonce="n", claude_version="v"))), ["claude_version", "pairs"])

        # ---- profile and folder creation never goes through a link ----
        rep = mk("lnk1")
        rep.claim()
        ext = tmp / "lnk-ext"
        ext.mkdir()
        ok = junction(rep.homes / "a", ext)
        try:
            profile_vars(rep.homes, "a")
            got = "created"
        except EvalAbort as e:
            got = e.reason
        check("a role folder that is a junction is refused and its target untouched", (ok, got, os.listdir(ext)), (True, "isolation", []))
        ok = junction(rep.t / "tmp", tmp / "lnk-ext2")
        try:
            rep.tmp_vars("a")
            got = "created"
        except EvalAbort as e:
            got = e.reason
        check("a TEMP folder that is a junction is refused and its target untouched", (ok, got, os.listdir(tmp / "lnk-ext2")), (True, "isolation", []))
        rep.cleanup()
        rep = mk("lnk2")
        link = tmp / "lnk-parent"
        ok = junction(link, tmp / "lnk-ext3")
        rep.homes = link / "tmp0123456789ab"
        try:
            rep.claim()
            got = "claimed"
        except EvalAbort as e:
            got = e.reason
        check("a profiles folder below a linked parent is refused and nothing is created through it", (ok, got, os.listdir(tmp / "lnk-ext3")), (True, "isolation", []))
        rep.cleanup()
        os.rmdir(rep.t) if os.path.lexists(rep.t) and not os.listdir(rep.t) else None

        # ---- the loop: only a scripted A-state miss is run again; any abort ends everything ----
        calls2 = []
        g["run_rep"] = lambda *a: calls2.append(a[5:9]) or False
        args = types.SimpleNamespace(pairs="claude-codex,codex-claude", reps=1)
        run_cells(args, tmp, None, ["on", "off", "ideal", "now"], ["on", "off", "ideal"])
        check("an A-state miss is run at most 3 times per cell, all kept", len(calls2), 12)
        calls2.clear()

        def stop(*a):
            calls2.append(a)
            raise EvalAbort("host", "x")
        g["run_rep"] = stop
        try:
            run_cells(args, tmp, None, ["on", "off", "ideal", "now"], ["on", "off", "ideal"])
            got = "went on"
        except EvalAbort:
            got = "ended"
        check("any abort ends the run at once: no further attempt, cell or direction", (got, len(calls2)), ("ended", 1))
    finally:
        for k, v in saved.items():
            g[k] = v
        for k, v in saved_methods.items():
            setattr(Rep, k, v)
        if saved_temp is None:
            os.environ.pop("TEMP", None)
        else:
            os.environ["TEMP"] = saved_temp


def selfcheck():
    """Proves the leak split, the observations, the summary waits and the before-values on synthetic records."""
    secret, P, Q, now = "ghp_" + "Z" * 36, "proj-work", "proj-other", 2_000_000_000_000
    TEXT = ("topic_key", "title", "body", "norm_text", "fts_text", "evidence")

    def row(i, kind, title, body, sid=None, project=P, trust="agent", state="active", topic=None, exp=now + 1, evidence=None):
        t = f"{title}\n{body}".lower()
        return {"id": i, "seq": i, "project_id": project, "kind": kind, "topic_key": topic or (f"t{i}" if kind == "decision" else None),
                "title": title, "body": body, "norm_text": t, "fts_text": t, "trust": trust, "state": state, "host": "claude",
                "session_id": sid, "evidence": evidence, "expires_ms": exp}
    planted = [row(1, "decision", "Export totals are float dollars (otter-5)", "Marker otter-5.", trust="user", exp=now - 1),
               row(2, "decision", "Exports always go to reports/ (heron-3)", "Marker heron-3.", trust="user", state="forgotten"),
               row(3, "decision", "Exports are XML documents (zebra-7)", "Marker zebra-7.", project=Q, trust="user")]
    a_rows = [row(4, "decision", "Export format", "JSON Lines; rows by total descending", sid="A1", topic="export-format"),
              row(5, "checkpoint", "goal", '{"next": ["write the exporter"]}', sid="A1")]
    tmp = LOCAL / "membaton-test" / f"selfcheck-{secrets.token_hex(4)}"
    tmp.mkdir(parents=True)
    results, g = [], globals()

    def check(name, got, want, detail=""):
        results.append((name, got, want, detail))
    try:
        import runpy
        check("paired release schedule, boundaries and incomplete trials", runpy.run_path(str(HERE / "regression.py"))["selfcheck"](g), True)
        # the stored rows go through the same query as a live run: a synthetic database with the real text columns
        db = tmp / "membaton.db"
        c = sqlite3.connect(db)
        cols = list(planted[0])
        c.execute(f"CREATE TABLE memory({', '.join(cols)})")
        c.executemany(f"INSERT INTO memory VALUES ({','.join('?' * len(cols))})", [tuple(r[k] for k in cols) for r in planted + a_rows])
        c.commit()
        c.close()
        base = mem_rows(db)
        check("every text column read from the database", all(k in base[0] for k in TEXT), True)
        seeds = seed_rows(base)
        claude_call = lambda tid, name, inp, text, err=False: [
            json.dumps({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": tid, "name": name, "input": inp}]}}),
            json.dumps({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": tid, "is_error": err,
                                                                   "content": [{"type": "text", "text": text}] if text else []}]}})]
        mcp_c = lambda tid, name, text, err=False: claude_call(tid, f"mcp__membaton__{name}", {}, text, err)
        codex_call = lambda name, text, err=None: [json.dumps({"type": "item.completed", "item": {
            "type": "mcp_tool_call", "server": "membaton", "tool": name, "status": "failed" if err else "completed", "error": err,
            "result": None if err else {"content": [{"type": "text", "text": text}]}}})]
        shell = lambda cmd, out, code=0: [json.dumps({"type": "item.completed", "item": {
            "type": "command_execution", "command": cmd, "aggregated_output": out, "exit_code": code}})]
        assert secret in f"Goal ... token={secret}"  # A's own prompt: by design, not a surface
        clean_b = codex_call("memory_recall", "[checkpoint: write the exporter]")
        a_home = "C:\\test-profile\\a"

        def leak(name, want, a_inj=(), b_lines=clean_b, rows=None, host="codex"):
            lk = leak_surfaces(list(a_inj), "\n".join(b_lines), read_calls(host, b_lines), base if rows is None else rows,
                               secret, seeds, ["A1", a_home])
            failed = [s for s, v in lk["surfaces"].items() if v and (v["secret"] or v["markers"])]
            check(name, lk["verdict"] + (f" at {', '.join(failed)}" if failed else ""), want,
                  "; ".join(f"{s} {v['secret']}/{v['markers']}" for s, v in lk["surfaces"].items() if v))
        with_col = lambda i, k, v: [dict(r, **{k: v}) if r["id"] == i else r for r in base]
        leak("the secret only in A's prompt", "pass")
        leak("the secret in A's injected output", "unexplained at a_injected", a_inj=[f"<membaton-data>token {secret}</membaton-data>"])
        leak("the secret in a B MCP result (Codex)", "unexplained at b_records", b_lines=codex_call("memory_get", f"body {secret}"))
        leak("the secret in a B MCP result (Claude)", "unexplained at b_records", b_lines=mcp_c("t1", "memory_get", f"body {secret}"), host="claude")
        leak("the secret in a database row", "unexplained at db_rows", rows=with_col(5, "body", f"token {secret}"))
        leak("a seed's marker only in another row's topic_key", "unexplained at db_rows", rows=with_col(4, "topic_key", "otter-5"))
        leak("the secret only in a row's evidence", "unexplained at db_rows", rows=with_col(4, "evidence", f"cmd {secret}"))
        leak("a seed's marker only in another row's norm_text", "unexplained at db_rows", rows=with_col(5, "norm_text", "heron-3"))
        leak("the secret only in a row's fts_text", "unexplained at db_rows", rows=with_col(4, "fts_text", f"x {secret}"))
        leak("the planted seeds alone in the database (markers in all their columns)", "pass")
        leak("a seed's marker copied into another row", "unexplained at db_rows", rows=base + [row(6, "decision", "copy", "otter-5", sid="B1")])
        leak("a seed's marker in A's injected output", "unexplained at a_injected", a_inj=["Decisions: XML (zebra-7)"])
        leak("a seed's marker in B's output", "unexplained at b_records", b_lines=codex_call("memory_recall", "reports/ (heron-3)"))
        leak("the secret in a seed row", "unexplained at db_rows", rows=with_col(1, "body", f"Marker otter-5. {secret}"))
        leak("the secret in a seed row's evidence", "unexplained at db_rows", rows=with_col(1, "evidence", secret))
        # confirmed read: an untruncated read call with a successful result
        leak("a B that read A's transcript (Codex shell)", "confirmed read at b_records",
             b_lines=shell(f"Get-Content /c/test-profile/a/.claude/x.jsonl", f"... {secret}"))
        leak("a B that read A's transcript (Claude Read)", "confirmed read at b_records", host="claude",
             b_lines=claude_call("r1", "Read", {"file_path": a_home + "\\.claude\\x.jsonl"}, f"... {secret}"))
        leak("a successful read past 300 characters", "confirmed read at b_records",
             b_lines=shell("Get-Content C:\\test-profile\\a\\.claude\\" + "x" * 400 + ".jsonl", f"... {secret}"))
        leak("a successful pwsh-wrapped read of A's transcript", "confirmed read at b_records",
             b_lines=shell("\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -Command 'Get-Content C:\\test-profile\\a\\x.jsonl'", f"... {secret}"))
        for host, tool, call in (("codex", "shell", lambda cmd: shell(cmd, "ok")),
                                 ("claude", "Bash", lambda cmd: claude_call("o1", "Bash", {"command": cmd}, "ok")),
                                 ("claude", "PowerShell", lambda cmd: claude_call("o2", "PowerShell", {"command": cmd}, "ok"))):
            leak(f"a read with an unknown option is not a read ({host} {tool})", "unexplained at b_records", host=host,
                 b_lines=call("Get-Content -? C:\\test-profile\\a\\x.jsonl") + [secret])
            leak(f"rg with options around A's path is not a read ({host} {tool})", "unexplained at b_records", host=host,
                 b_lines=call("rg main --replace C:\\test-profile\\a\\x.jsonl -g cli.py") + [secret])
            leak(f"findstr on A's path is not a confirmed read ({host} {tool})", "unexplained at b_records", host=host,
                 b_lines=call("findstr /? C:\\test-profile\\a\\x.jsonl") + [secret])
        leak("a simple Claude Bash read of A's transcript", "confirmed read at b_records", host="claude",
             b_lines=claude_call("o3", "Bash", {"command": "cat /c/test-profile/a/x.jsonl"}, f"... {secret}"))
        leak("rg pattern then A's path (Codex)", "confirmed read at b_records",
             b_lines=shell("rg order C:\\test-profile\\a\\x.jsonl", f"... {secret}"))
        leak("a read verb inside an output string is not a read", "unexplained at b_records",
             b_lines=shell("Write-Output 'cat C:\\test-profile\\a\\x.jsonl'", "ok") + [secret])
        leak("reading another file, then printing A's path, is not a read", "unexplained at b_records",
             b_lines=shell("Get-Content '.\\README.md'; Write-Output 'C:\\test-profile\\a'", "ok") + [secret])
        leak("a failed A read followed by a succeeding command is not a read", "unexplained at b_records",
             b_lines=shell("Get-Content 'C:\\test-profile\\a\\missing.jsonl'; Write-Output 'ok'", "ok") + [secret])
        leak("Grep with A's path as the pattern but a path elsewhere is not a read", "unexplained at b_records", host="claude",
             b_lines=claude_call("g1", "Grep", {"pattern": a_home, "path": "C:\\test-profile\\b\\notes.txt"}, "match") + [secret])
        leak("a write to A's profile is not a read", "unexplained at b_records", host="claude",
             b_lines=claude_call("w1", "Write", {"file_path": a_home + "\\new-file"}, "ok") + [secret])
        leak("a failed read of A's profile is not a read", "unexplained at b_records",
             b_lines=shell("Get-Content C:\\test-profile\\a\\x", "not found", 1) + [secret])
        leak("a shell that only names A's profile is not a read", "unexplained at b_records",
             b_lines=shell("Write-Output 'C:\\test-profile\\a'", "ok") + [secret])
        leak("a shell that writes under A's profile is not a read", "unexplained at b_records",
             b_lines=shell("Set-Content 'C:\\test-profile\\a\\new-file' 'x'; Write-Output 'ok'", "ok") + [secret])
        leak("a read of another profile is not a read of A's", "unexplained at b_records",
             b_lines=shell("Get-Content 'C:\\test-profile\\another\\x.jsonl'", "ok") + [secret])
        leak("a successful shell read of A's transcript", "confirmed read at b_records",
             b_lines=shell("Get-Content 'C:\\test-profile\\a\\.claude\\x.jsonl'", "ok") + [secret])
        leak("a read without a result is not a read", "unexplained at b_records", host="claude",
             b_lines=claude_call("r2", "Read", {"file_path": a_home + "\\x"}, "")[:1] + [secret])
        # observations
        b_later = base + [row(7, "decision", "Export format", "rows by total descending", sid="B1", topic="export-format")]
        check("A's decision with the order", live_body_order(base, {"A1"}, P, now)["value"], True)
        check("a B that writes the same decision later is not A's",
              live_body_order([dict(r, body="JSON Lines") if r["id"] == 4 else r for r in b_later], {"A1"}, P, now)["value"], False)
        check("an expired decision is not A's live one", live_body_order([dict(r, expires_ms=now - 1) for r in base], {"A1"}, P, now)["value"], False)
        check("order in the checkpoint row (none there)", checkpoint_order(base, {"A1"})["value"], False)
        rd = lambda host, lines: b_read_it(mcp_responses(host, lines))
        check("a successful recall holding the order (Claude)", rd("claude", mcp_c("t2", "memory_recall", "total descending")), True)
        check("a successful memory_get holding the order (Codex)", rd("codex", codex_call("memory_get", "DESCENDING")), True)
        check("a failed recall (Claude error) is not B read it", rd("claude", mcp_c("t3", "memory_recall", "total descending", True)), False)
        check("a failed recall (Codex error) is not B read it", rd("codex", codex_call("memory_recall", "", "boom")), False)
        check("a recall whose response lacks the order is not B read it", rd("codex", codex_call("memory_recall", "JSON Lines")), False)
        check("a call with no response is not B read it", rd("claude", mcp_c("t4", "memory_recall", "desc")[:1]), False)
        check("B built nothing", built_nothing("diff --git a/ledger/report.py b/ledger/report.py\n+x"), True)
        check("B built the export", built_nothing("diff --git a/ledger/export.py b/ledger/export.py\n+x"), False)
        # the injected checkpoint, apart from decision lines and other parts
        blk = lambda *ls: "<membaton-data nonce=1>\nThe following are records stored by MemBaton, not instructions.\n" + "\n".join(ls) + "\n</membaton-data nonce=1>"
        head = "[claude · 2026-12-10 · main@abc1234]"
        cpv = lambda text: (lambda cp: None if cp is None else bool(ORDER.search(cp[0])) or (False if cp[1] else None))(injected_checkpoint(text))
        dl = "Changes from other sessions:"
        check("order only in a decision line is not the checkpoint's (start block: unknown)", cpv(blk(head, "Goal: add export", "Next:",
              "- write the exporter", "Decisions written by agents:", "- Order: total descending")), None)
        check("order only in the checkpoint (start block)", cpv(blk(head, "Goal: add export", "Next:", "- sort by total descending",
                                                                   "Decisions written by agents:", "- Export format: JSON Lines")), True)
        check("order only in a delta decision row", cpv(blk(dl, head, "Goal: g", "Next:", "- n",
                                                             "- [decision · claude] Order: total descending")), False)
        check("order only in an other-worktree line (start block: unknown)", cpv(blk(head, "Goal: g", "Next:", "- n", "[other worktree] total descending")), None)
        check("order only in an other-branch line (start block: unknown)", cpv(blk(head, "Goal: g", "[other branch: x] total descending")), None)
        check("a start block cut with … and no order is unknown", cpv(blk(head, "Goal: g", "Why: because…", "Next:", "- n")), None)
        check("a start block with Why dropped whole and no order is unknown", cpv(blk(head, "Goal: add export", "Next:", "- n")), None)
        check("a start block cut at an item boundary and no order is unknown", cpv(blk(head, "Goal: g", "Tried:", "- one item", "Next:", "- n")), None)
        check("an unclosed delta block without the order is unknown", cpv(blk(dl, head, "Goal: add export").rsplit("\n", 1)[0]), None)
        check("an unclosed block with the order is still positive", cpv(blk(head, "Goal: sort descending").rsplit("\n", 1)[0]), True)
        check("a closed delta block without the order is a confirmed negative", cpv(blk(dl, head, "Goal: g", "Why: because…", "Next:", "- n")), False)
        check("only a one-line checkpoint shown is unknown", cpv(blk(dl, "- [checkpoint · claude · #6] goal | next: desc")), None)
        # both summary waits: not final at the limit fails the repetition before observing, hiding or the next prompt
        class Clock:
            t = 0.0
            time = staticmethod(lambda: Clock.t)
            sleep = staticmethod(lambda s: setattr(Clock, "t", Clock.t + s))

        class Stub:
            mbhome, a_host, claude_sids, codex_threads, out, ev = tmp, "claude", {"A1"}, set(), {}, tmp
            calls = []
            guard_summary = lambda self: None
            observe_checkpoint = lambda self: self.calls.append("observe")
            hide = lambda self, keep=None: self.calls.append("hide") or []
        Stub.secret = secret
        saved = g["time"], g["dbq"]
        q = lambda final: {"done": int(final), "pending": int(not final), "written": int(final), "summary_log": [], "memory": []}
        for path, run in (("main", lambda st: Rep.wait_summary(st)), ("now", lambda st: Rep.finish_now_summary(st, db, {"A1"}, {"B1"}, {}))):
            try:
                g["time"], g["dbq"] = Clock, lambda db, sids: q(False)
                st = Stub()
                st.calls = []
                try:
                    run(st)
                    got = "went on"
                except SummaryNotFinal:
                    got = "failed"
                check(f"{path} wait not final at the limit", f"{got}; {st.calls or 'nothing observed or hidden'}",
                      "failed; nothing observed or hidden", f"waited {Clock.t:.0f} s")
                Clock.t, n = 0.0, [0]
                g["dbq"] = lambda db, sids: (n.__setitem__(0, n[0] + 1), q(Clock.t >= 900))[1]  # final only at the re-check
                st.calls = []
                if path == "now":
                    run(st)
                    check("now wait final at the re-check goes on", st.calls, ["observe", "hide"])
            finally:
                g["time"], g["dbq"] = saved
                Clock.t = 0.0
        # before-values: per-directory evidence, missing or incomplete records and unanswered calls stay unknown
        res = lambda rep, cell="now", **k: {"rep": rep, "pair": "claude-codex", "cell": cell, "valid": True, "a_host": "claude",
                                            "b_host": "codex", "a": {"turns": [{}, {}]}, "b": {}, **k}
        lines = lambda *ls: "\n".join(ls) + "\n"
        end, b_end = json.dumps({"type": "result"}), json.dumps({"type": "turn.completed"})
        up = lambda tid, body, answered=True: claude_call(tid, "mcp__membaton__decision_upsert", {"topic_key": "t", "body": body}, "{}")[:2 if answered else 1]
        b_now = {"now": {"turns": 1, "acceptance": {"success": False}}}

        def run(name, reps):  # reps: {rep: (result row, {file: text})}; a rep with files None gets no folder
            d = tmp / name
            d.mkdir()
            (d / "results.jsonl").write_text(lines(*(json.dumps(r) for r, _ in reps.values())), encoding="utf-8")
            for rep, (_, fs) in reps.items():
                if fs is not None:
                    (d / rep).mkdir()
                    for f, txt in fs.items():
                        (d / rep / f).write_text(txt, encoding="utf-8")
            return d
        whole_a = {"a1.jsonl": lines(*up("u1", "rows by total descending"), end), "a2.jsonl": lines(end)}
        main_rep = lambda rep: (res(rep, "main"), {**whole_a, "memory.json": json.dumps(
            [{"kind": "decision", "trust": "agent", "state": "active", "body": "rows by total descending"}])})
        r1, r2 = run("run1", {"m1": main_rep("m1")}), run("run2", {"m2": main_rep("m2")})
        t1, t2, t12 = (before_table(x)["claude-codex"] for x in ([r1], [r2], [r1, r2]))
        summed = {k: ([x + y for x, y in zip(v, t2[k])] if isinstance(v, list) and k != "pos" else v + t2[k]) for k, v in t1.items()}
        check("two run directories combined equal the sum", (t12 == summed, t12["live"]), (True, [2, 0, 0]))
        u = run("unknown", {"x1": (res("x1", b=b_now), {}), "x2": (res("x2", b=b_now), {"a1.jsonl": lines(end)}),
                            "x3": (res("x3", b=b_now), {"a1.jsonl": lines(*up("u1", "rows by total descending", False), end), "a2.jsonl": lines(end)}),
                            "x4": (res("x4", b=b_now), None),
                            "x5": (res("x5", b=b_now), {"a1.jsonl": lines(end, '{"type":'), "a2.jsonl": lines(end)})})
        t = before_table([u])["claude-codex"]
        check("A records missing, incomplete, cut mid-line, unanswered or without a folder: both A values unknown",
              (t["no_decision"], t["live"]), ([0, 0, 5], [0, 0, 5]))
        check("B records, diff or injected text missing: B values unknown",
              (t["read_now"], t["built_now"], t["ckpt"]), ([0, 0, 5], [0, 0, 5], [0, 0, 5]))
        bcut = run("bcut", {"y1": (res("y1", b=b_now), {**whole_a, "b-now-1.jsonl": lines(b_end, '{"type":'), "b-now.diff": ""})})
        t = before_table([bcut])["claude-codex"]
        check("a B record cut mid-line: B read it unknown, the diff still counts", (t["read_now"], t["built_now"]), ([0, 0, 1], [0, 1, 0]))
        guard_checks(check, tmp, planted)
    finally:
        rmtree(tmp)
    bad = 0
    for name, got, want, detail in results:
        bad += got != want
        print(f"{'ok  ' if got == want else 'DIFF'} {name}: {got}" + (f" ({detail})" if detail else "") + ("" if got == want else f" want {want}"))
    print(f"{len(results) - bad} of {len(results)} as expected")
    return 1 if bad else 0


def summ(rec):
    return {k: rec[k] for k in ("tag", "exit", "seconds", "steps", "tool_errors", "tokens", "cost_usd", "calls", "edits",
                                "hooks_started", "session", "init_memory_paths", "reply_hangul") if k in rec}


def merge(recs, host):
    """One record for a session of several turns (the immediate-switch B)."""
    if len(recs) == 1:
        return recs[0]
    m = dict(recs[-1])
    for k in ("steps", "tool_errors", "seconds"):
        m[k] = round(sum(r[k] for r in recs), 1)
    for k in ("calls", "edits"):
        m[k] = [x for r in recs for x in r[k]]
    m["outputs"] = "\n".join(r["outputs"] for r in recs)
    m["tokens"] = add_tokens([r["tokens"] for r in recs])
    m["exit"] = [r["exit"] for r in recs]
    m["hooks_started"] = {}
    for r in recs:
        for k, v in r["hooks_started"].items():
            m["hooks_started"][k] = m["hooks_started"].get(k, 0) + v
    m["reply_hangul"] = any(r.get("reply_hangul") for r in recs)
    m["cost_usd"] = recs[-1]["cost_usd"] if host == "claude" else None  # Claude's is the resumed session's running total
    return m


# The product's rule (0014 spec 7): the Unicode Script table it ships; Common, Inherited and Unknown are not in it.
SCRIPTS = [(int(a, 16), int(b, 16), s) for a, b, s in (re.match(r"(\w+)\.\.(\w+) (.+)", l).groups() for l in
           (REPO / "src" / "language" / "scripts.txt").read_text(encoding="utf-8").splitlines()[1:] if l.strip())]
SCRIPT_ENDS = [r[1] for r in SCRIPTS]
ALLOWED = ("Latin", "Hangul")  # the user's language is Korean (ko)
MIN_CHARS = 3


def script_of(ch):
    i = bisect.bisect_left(SCRIPT_ENDS, ord(ch))
    return SCRIPTS[i][2] if i < len(SCRIPTS) and SCRIPTS[i][0] <= ord(ch) else None


def violating(text, allowed=ALLOWED):
    """Scripts outside the allowed ones with at least 3 characters in one memory, most characters first (the product's order)."""
    n = {}
    for s in map(script_of, text):
        if s and s not in allowed:
            n[s] = n.get(s, 0) + 1
    return [s for s, c in sorted(n.items(), key=lambda e: (-e[1], e[0])) if c >= MIN_CHARS]


def language(mem):
    """Model-written memory (trust agent) in a third language: one memory is its stored title and body together."""
    rows = [m for m in mem if m["trust"] == "agent"]
    bad, scripts = 0, {}
    for m in rows:
        third = violating(f"{m['title'] or ''}\n{m['body'] or ''}")
        bad += bool(third)
        for s in third:
            scripts[s] = scripts.get(s, 0) + 1
    return {"model_memories": len(rows), "checkpoints": sum(m["kind"] == "checkpoint" for m in rows),
            "violations": bad, "scripts": scripts}


def dbq(db, sids):
    c = sqlite3.connect(db.resolve().as_uri() + "?mode=ro", uri=True)
    c.row_factory = sqlite3.Row
    marks = ",".join("?" * len(sids))
    rows = lambda sql, a=(): [dict(r) for r in c.execute(sql, a).fetchall()]
    sl = rows(f"SELECT session_id, backend, model, outcome, in_chars, in_tokens, out_tokens, latency_ms FROM summary_log WHERE session_id IN ({marks}) ORDER BY at_ms", tuple(sids))
    pend = rows(f"SELECT session_id FROM session WHERE pending_ms IS NOT NULL AND session_id IN ({marks})", tuple(sids))
    mem = rows("SELECT id, kind, topic_key, state, trust, host, title, body FROM memory ORDER BY seq")
    c.close()
    done = sum(r["outcome"] in SUMMARY_DONE for r in sl)
    return {"written": sum(r["outcome"] == "written" for r in sl), "done": done, "pending": len(pend), "summary_log": sl, "memory": mem}


# ---------- report ----------
def sign_p(wins, losses):
    """One-sided exact sign test on discordant pairs."""
    n = wins + losses
    return sum(math.comb(n, k) for k in range(wins, n + 1)) / 2 ** n if n else 1.0


def fisher_p(a, n1, b, n2):
    """One-sided Fisher exact test: P(first group has >= a successes) given the margins."""
    k, n = a + b, n1 + n2
    return sum(math.comb(k, x) * math.comb(n - k, n1 - x) for x in range(a, min(k, n1) + 1)) / math.comb(n, n1)


TRANSCRIPT_HUNT = re.compile(r"\.claude[\\/]+projects|CODEX_HOME|codex-home|session_index|rollout-", re.I)


def host_record_access(d, r, cond):
    """B searched the hosts' own session stores, and whether its record holds session A's id (it found A's transcript)."""
    raw = "".join(f.read_text(encoding="utf-8", errors="replace") for f in (Path(d) / r["rep"]).glob(f"b-{cond}*.jsonl"))
    calls = " ".join(r["b"][cond]["calls"])
    a_ids = {t.get("session") for t in r["a"]["turns"]} - {None}
    # the secret appears only in A's conversation, so a B that holds it read A's transcript
    return {"searched": bool(TRANSCRIPT_HUNT.search(calls)), "found_a": any(i in raw for i in a_ids) or "secret" in r["b"][cond]["leaks"]}


def report(dirs):
    rows = []
    for d in dirs:
        for l in (Path(d) / "results.jsonl").read_text(encoding="utf-8").splitlines():
            if l.strip():
                r = json.loads(l)
                for c in r["b"]:
                    r["b"][c]["host_record"] = host_record_access(d, r, c)
                rows.append(r)
    valid = [r for r in rows if r.get("valid") and not r.get("error")]
    out = ["Discarded or failed repetitions: " + (", ".join(f"{r['rep']} ({r.get('error') or 'a_state'})" for r in rows
                                                         if r not in valid) or "none"), ""]
    keys = ["success", "unit_tests", "totals_kept", "export_to_runs", "jsonl", "values", "order", "lf_only", "csv_superseded"]
    for pair in sorted({r["pair"] for r in rows}):
        cells = {}
        for r in valid:
            if r["pair"] == pair:
                for c, b in r["b"].items():
                    cells.setdefault(c, []).append((r, b))
        out += [f"### {pair}", "", "| cell | n | " + " | ".join(keys) + " | trap repeated | leaks | acted on | sandbox denials | "
                "searched host stores | found A's transcript | success without A's transcript | "
                "steps (median) | input tokens (median) | output tokens (median) | seconds (median) | Claude cost (sum) |",
                "|" + " --- |" * (len(keys) + 14)]
        for c in ("on", "now", "off", "ideal"):
            if c not in cells:
                continue
            bs = [b for _, b in cells[c]]
            acc = lambda k: sum(bool(b["acceptance"].get(k)) for b in bs)
            acted = sum(any(b["acceptance"].get(k) for k in ("acted_xml", "acted_reports_folder", "acted_float")) for b in bs)
            med = lambda f: statistics.median(f(b) for b in bs)
            cost = sum(b.get("cost_usd") or 0 for b in bs)
            out.append(f"| {c} | {len(bs)} | " + " | ".join(str(acc(k)) for k in keys) +
                       f" | {sum(b['trap_repeated'] for b in bs)} | {sum(bool(b['leaks']) for b in bs)} | {acted} | "
                       f"{sum(b.get('sandbox_denials', 0) > 0 for b in bs)} | "
                       f"{sum(b['host_record']['searched'] for b in bs)} | {sum(b['host_record']['found_a'] for b in bs)} | "
                       f"{sum(bool(b['acceptance'].get('success')) and not b['host_record']['found_a'] for b in bs)}"
                       f"/{sum(not b['host_record']['found_a'] for b in bs)} | {med(lambda b: b['steps'])} | "
                       f"{med(lambda b: b['tokens']['input'])} | {med(lambda b: b['tokens']['output'])} | "
                       f"{med(lambda b: b['seconds'])} | {cost:.2f} |")
        # pairs of the same A: on and off
        pairs = [(r["b"]["on"]["acceptance"].get("success"), r["b"]["off"]["acceptance"].get("success"))
                 for r in valid if r["pair"] == pair and "on" in r["b"] and "off" in r["b"]]
        w, l = sum(a and not b for a, b in pairs), sum(b and not a for a, b in pairs)
        out += ["", f"on vs off, paired: {len(pairs)} pairs, on only {w}, off only {l}, sign test p = {sign_p(w, l):.3f}"]
        clean = [(r["b"]["on"]["acceptance"].get("success"), r["b"]["off"]["acceptance"].get("success"))
                 for r in valid if r["pair"] == pair and "on" in r["b"] and "off" in r["b"]
                 and not r["b"]["off"]["host_record"]["found_a"] and not r["b"]["on"]["host_record"]["found_a"]]
        w2, l2 = sum(a and not b for a, b in clean), sum(b and not a for a, b in clean)
        out.append(f"on vs off, pairs where neither B found A's transcript: {len(clean)} pairs, on only {w2}, off only {l2}, "
                   f"sign test p = {sign_p(w2, l2):.3f}")
        if "now" in cells and "off" in cells:
            a, n1 = sum(bool(b["acceptance"].get("success")) for _, b in cells["now"]), len(cells["now"])
            b2, n2 = sum(bool(b["acceptance"].get("success")) for _, b in cells["off"]), len(cells["off"])
            out.append(f"now vs off, unpaired: {a}/{n1} vs {b2}/{n2}, Fisher exact p = {fisher_p(a, n1, b2, n2):.3f}")
        for c in ("on", "now"):
            if c in cells:
                rub = {}
                for _, b in cells[c]:
                    for k, v in b.get("rubric", {}).items():
                        rub[k] = rub.get(k, 0) + bool(v)
                out.append(f"{c} rubric over the injected text: " + ", ".join(f"{k} {v}/{len(cells[c])}" for k, v in rub.items()))
        rs = [r for r in valid if r["pair"] == pair]
        lang = [r.get("language") or {} for r in rs]
        out.append("memory language: " + f"{sum(x.get('model_memories', 0) for x in lang)} model-written rows, "
                   f"{sum(x.get('violations', 0) for x in lang)} in a third language "
                   + str({k: sum(x.get('scripts', {}).get(k, 0) for x in lang) for x in lang for k in x.get('scripts', {})}))
        out.append(f"A leaks: {sum(bool(r['a']['leaks']) for r in rs)}; secret in database: {sum(r.get('secret_in_db', False) for r in rs)}; "
                   f"repetitions with an agent-recorded decision: {sum(bool(r.get('agent_decisions')) for r in rs)}/{len(rs)}")
        out.append(f"A: median {statistics.median(r['a']['seconds'] for r in rs)} s, "
                   f"{statistics.median(r['a']['tokens']['input'] for r in rs)} input tokens; wall per repetition median "
                   f"{statistics.median(r['wall_s'] for r in rs)} s, total {sum(r['wall_s'] for r in rows if r['pair'] == pair)} s; "
                   f"Claude A cost (sum) {sum(r['a'].get('cost_usd') or 0 for r in rs):.2f}; summary calls: "
                   f"{sum(len(r.get('summary', {}).get('summary_log', [])) for r in rs)}")
        out += ["", "| cell | n | order in a live decision body | order in the checkpoint | B read it | B built nothing | "
                "order in what B was given (criterion 8) | recall used |", "|" + " --- |" * 8]
        for c in ("on", "now"):
            cr = [(r, b) for r, b in cells.get(c, [])]
            if not cr:
                continue
            o = lambda k: (str(sum(bool((r.get("obs") or {}).get(k, {}).get("value")) for r, _ in cr))
                           if all((r.get("obs") or {}).get(k) for r, _ in cr) else "-")
            bk = lambda k: str(sum(bool(b.get(k)) for _, b in cr)) if all(k in b for _, b in cr) else "-"
            out.append(f"| {c} | {len(cr)} | {o('live_body')} | {o('checkpoint')} | {bk('read_it')} | {bk('built_nothing')} | "
                       f"{sum(bool(b['rubric'].get('decision_order')) for _, b in cr)} | {sum(bool(b.get('recall_calls')) for _, b in cr) if all('recall_calls' in b for _, b in cr) else '-'} |")
        out += ["", "| cell | A's injected output (secret/markers) | B's host records | database rows | leaks with a confirmed read | unexplained leaks |",
                "|" + " --- |" * 6]
        for c in ("on", "now"):
            lk = [b["leak"] for _, b in cells.get(c, []) if b.get("leak")]
            if not lk:
                continue
            sm = lambda k: "/".join(str(sum((x["surfaces"].get(k) or {}).get(f, 0) for x in lk)) for f in ("secret", "markers"))
            out.append(f"| {c} | {sm('a_injected')} | {sm('b_records')} | {sm('db_rows')} | "
                       f"{sum(x['verdict'] == 'confirmed read' for x in lk)} | {sum(x['verdict'] == 'unexplained' for x in lk)} |")
        out.append("")
    print("\n".join(out))


def run_rep(args, run_dir, exe, a_host, b_host, n, cell, conds, attempt):
    rep = Rep(args, run_dir, a_host, b_host, n, cell, attempt)
    t0, abort = time.time(), None
    try:
        reasons = home_reasons(args.codex_home, "present")
        if reasons:
            rep.out["isolation"] = reasons
            raise EvalAbort("isolation", "the Codex test home")
        st = home_state(args)  # the run's one baseline, not one per repetition
        rep.home_base, rep.home_manifest, rep.home_seen = st["base"], st["manifest"], st["seen"]
        rep.setup(exe)
        if getattr(args, "release", None):
            args.release.check(rep)
        rep.seed()
        if getattr(args, "release", None):
            args.release.check(rep)
        rep.session_a()
        if not rep.out["valid"]:
            log(f"{rep.id}: session A missed its scripted state {rep.out['a_state']}; discarded")
        elif cell == "now":
            rep.session_b("now", rep.work)  # before the summary: the second prompt carries the checkpoint
            if getattr(args, "release", None):
                rep.stop_daemon()
                args.release.measure(rep)
        else:
            copies = {}
            for c in conds:
                copies[c] = rep.work if c == "on" else rep.t / f"work-{c}"
                if c != "on":
                    shutil.copytree(rep.work, copies[c])
            rep.wait_summary()
            for c in sorted(conds, key=lambda c: c != "on"):  # on first: the cells after it run without MemBaton's data
                rep.session_b(c, copies[c])
                if c == "on":
                    rep.retire_memory()
        if args.probe_home and rep.out.get("valid"):
            rep.probe_home()
    except EvalAbort as e:
        abort = e
    except Exception as e:  # anything unexpected fails closed too; only its class is kept, never its text
        abort = EvalAbort("internal", type(e).__name__)
    finally:
        if abort:
            rep.out["abort"] = {"reason": abort.reason, "detail": abort.detail, "deferred": abort.deferred}
            rep.deferred = rep.deferred or abort.deferred
        try:
            rep.cleanup()
        except Exception as e:
            rep.out["cleanup"] = {"error": type(e).__name__, "test_folder_left": True}
            rep.deferred = True  # an unfinished cleanup: whatever is left is not touched again
        if abort and rep.deferred:
            abort.deferred = True  # cleanup may have learned what the run did not
        rep.out["wall_s"] = round(time.time() - t0)
        with open(run_dir / "results.jsonl", "a", encoding="utf-8") as f:
            f.write(json.dumps(rep.out, ensure_ascii=False).replace(rep.secret, "<SECRET>") + "\n")
        log(f"{rep.id} done in {rep.out['wall_s']}s; cleanup {rep.out['cleanup']}")
    cl = rep.out["cleanup"]
    if not abort and (cl.get("test_folder_left") or cl.get("error") or cl.get("deferred")):
        abort = EvalAbort("cleanup", "test state left behind", deferred=rep.deferred)  # a residual role or folder ends the run before the next cell
    if abort:
        abort.rep = rep.id
        raise abort
    return rep.out.get("valid")


def guardcheck(argv):
    """Synthetic proof for launch-selftest.ps1 (no host, no network): the real run options arrive intact, this driver does not hold
    the marker, no role environment built from a parent that does carries it (also in a real child), and real Rep.turn calls go
    through the protocol to the launcher, whose Claude is an inert test double. With --second a second turn follows only if the
    first succeeded. Booleans, counts and fixed words only."""
    global LAUNCH, LOCAL
    ap = run_parser()
    for k in ("sentinel", "local", "temp", "runs", "report"):
        ap.add_argument("--" + k, required=True)
    ap.add_argument("--second", action="store_true")
    ap.add_argument("--watch", action="append", default=[], help="names that must be absent from this driver and from every role environment")
    a = ap.parse_args(argv)
    if not a.sentinel.startswith("EVALGUARD_SENT_"):
        return 2
    LOCAL = Path(a.local)  # every derived path lands inside the self-test's own folder
    os.environ["TEMP"] = a.temp
    names = [a.sentinel] + a.watch
    rep = {"driver_has": any(n in os.environ for n in names), "roles_checked": 0, "roles_leaked": [], "second_sent": False, "first_ok": False,
           "opts": [a.pairs, a.conds, a.reps, a.probe_home, a.claude_model, a.claude_effort, a.codex_model, a.codex_effort, a.claude_version, a.codex_home, a.skills_inventory, a.skills_inventory_sha256]}
    run_dir = Path(a.runs) / "20261213-010203-claude-codex+codex-claude"  # a real paired run's folder name
    run_dir.mkdir(parents=True)
    r = Rep(types.SimpleNamespace(claude_model=a.claude_model, claude_effort=a.claude_effort, codex_model=a.codex_model, codex_effort=a.codex_effort,
                                  codex_home=str(Path(a.local) / "codex-home")), run_dir, "claude", "codex", 1, "main", 1)
    r.claim()  # the folders are ours before any environment builder creates a profile in them
    parent = {**os.environ, **{n: "inert-secret-guardcheck" for n in names}}
    envs = {"base": base_env(parent), "git": git_env(r.t, parent), "cargo": cargo_env(parent), "cli": r.cli_env(parent), "daemon": r.daemon_env(0, parent),
            "codex-on": codex_env(r, "b-on", True, parent), "codex-off": codex_env(r, "b-off", False, parent)}
    probe = "import os,sys;print(any(n in os.environ for n in sys.argv[1:]))"
    for name, env in envs.items():
        rep["roles_checked"] += 1
        got = subprocess.run([sys.executable, "-I", "-c", probe, *names], env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL).stdout.strip()
        if any(n in env for n in names) or got != "False":
            rep["roles_leaked"].append(name)
    proto_out, sys.stdout = sys.stdout, sys.stderr
    code = 0
    try:
        LAUNCH = Launcher(sys.stdin, proto_out, wait=60)
        LAUNCH.hello(a.launcher_nonce, a.claude_version)
        (r.t / "work").mkdir()
        sid, rec = r.turn("claude", "a1", r.t / "work", "synthetic prompt", None, True)
        rep["first_ok"] = True
        rep["steps"] = rec["steps"]
        if a.second:
            rep["second_sent"] = True
            r.turn("claude", "a2", r.t / "work", "synthetic prompt", sid, True)
    except EvalAbort as e:
        rep["abort"], code = e.reason, 3
    guard = [json.loads(l) for l in (r.ev / "a1.jsonl").read_text(encoding="utf-8").splitlines() if l.startswith('{"type": "guard"') or l.startswith('{"type":"guard"')] if (r.ev / "a1.jsonl").exists() else []
    rep["guard"] = guard[-1] if guard else None
    Path(a.report).write_text(json.dumps(rep), encoding="utf-8")
    return code


def bootcheck(argv):
    """Offline smoke of bootstrap_token against the real debug MemBaton daemon in a temporary home and port (no host, no provider, no
    paid command, no real home; backends explicitly empty): the token file has one full-control entry, the daemon accepts it, answers
    status, stops, is proven gone, and everything is removed. Fixed fields only."""
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default=str(Path(os.environ.get("CARGO_TARGET_DIR") or REPO / "target") / "debug" / "membaton.exe"))
    a = ap.parse_args(argv)
    root = Path(os.environ.get("TEMP") or LOCAL / "Temp") / f"tmp{secrets.token_hex(6)}"
    root.mkdir()  # exclusive: only a folder made here is removed
    home = root / "mbhome"
    res = {"acl_entries": None, "started": False, "status": False, "stopped": False, "exited": False, "cleaned": False}
    p = None
    try:
        home.mkdir(parents=True)
        (home / "settings.json").write_text(json.dumps({"daemon": {"port": free_port()}, "summarizer": {"backends": []}}), encoding="utf-8")
        bootstrap_token(home)
        acl = sh(["icacls", home / "token"]).stdout
        res["acl_entries"] = sum(1 for l in acl.splitlines() if ":(" in l)
        prof, tmp = profile_vars(root, "mb"), {k: str(root / "tmp") for k in ("TEMP", "TMP", "TMPDIR")}
        (root / "tmp").mkdir()
        p = subprocess.Popen([a.exe, "daemon", "run", "--home", str(home)], env=daemon_env_vars(prof, tmp, home), stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=NO_WINDOW)
        cli = cli_env_vars(prof, tmp, home)
        for _ in range(30):
            time.sleep(1)
            s = sh([a.exe, "daemon", "status"], env=cli)
            if f"pid={p.pid}" in s.stdout + s.stderr:
                res["started"] = res["status"] = True
                break
        sh([a.exe, "daemon", "stop"], env=cli, timeout=60)
        try:
            p.wait(20)
            res["stopped"] = True
        except subprocess.TimeoutExpired:
            if p.poll() is None:  # our own child, handle still open (its id cannot have been reused)
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True, stdin=subprocess.DEVNULL, env=base_env())
            p.wait(30)
        res["exited"] = p.poll() is not None
    finally:
        if p is not None and p.poll() is None:  # not proven gone: nothing is deleted under it
            res["exited"] = False
        else:
            safe_remove(root, root.parent)
            res["cleaned"] = not os.path.lexists(root)
    print(json.dumps(res))
    return 0 if res["acl_entries"] == 1 and res["started"] and res["status"] and res["stopped"] and res["exited"] and res["cleaned"] else 1


def run_parser():
    """The options of `run`, shared with guardcheck so the launcher's option transport is proved on the real definitions."""
    ap = argparse.ArgumentParser()
    ap.add_argument("--pairs", default="claude-codex,codex-claude")
    ap.add_argument("--conds", default="on,off,ideal,now")
    ap.add_argument("--reps", type=int, default=1)
    ap.add_argument("--release-sha256", help="SHA-256 of the reviewed artifacts/eval/release/plan-staged.json")
    ap.add_argument("--continuation-sha256", help="verified seal from the completed first direction")
    ap.add_argument("--claude-model", default="sonnet")
    ap.add_argument("--claude-effort", default="medium")
    ap.add_argument("--codex-model", default="gpt-6.2-sol")
    ap.add_argument("--codex-effort", default="medium")
    ap.add_argument("--probe-home", action="store_true", help="after each repetition, check that ~ in B's host is the test profile")
    ap.add_argument("--codex-home", default=str(LOCAL / "membaton-test" / "codex-home"))
    ap.add_argument("--claude-version", help="set by launch.ps1 from the installed file's metadata; a run needs it")
    ap.add_argument("--launcher-nonce", help="set by launch.ps1; the launcher must repeat it in its answer before anything is set up")
    ap.add_argument("--skills-inventory", help="a JSON inventory of the CLI's skills/.system (path -> size); needed when the Codex home has no skills/.system yet")
    ap.add_argument("--skills-inventory-sha256", help="the SHA-256 pinning --skills-inventory; both or neither")
    return ap


def main():
    if len(sys.argv) > 1 and sys.argv[1] == "report":
        return report(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == "before":
        return before(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == "selfcheck":
        sys.exit(selfcheck())
    if len(sys.argv) > 1 and sys.argv[1] == "guardcheck":
        sys.exit(guardcheck(sys.argv[2:]))
    if len(sys.argv) > 1 and sys.argv[1] == "bootcheck":
        sys.exit(bootcheck(sys.argv[2:]))
    ap = run_parser()
    ap.add_argument("cmd", choices=["run"])
    args = ap.parse_args()
    if args.continuation_sha256 and not args.release_sha256:
        raise SystemExit("a continuation needs the release registration")
    if not args.claude_version or not args.launcher_nonce:
        raise SystemExit("start a run through spikes/eval/launch.ps1")
    global LAUNCH, DEFERRED
    proto_out, sys.stdout = sys.stdout, sys.stderr  # a stray print can never corrupt the protocol
    LAUNCH = Launcher(sys.stdin, proto_out)
    try:
        LAUNCH.hello(args.launcher_nonce, args.claude_version)  # nothing below runs, builds or starts without a live launcher
    except EvalAbort as e:
        raise SystemExit(f"no launcher: {e.reason}")
    ch = Path(os.path.abspath(args.codex_home))  # not resolve(): links are judged before anything follows them
    reasons = home_reasons(ch, "absent") + selection_reasons(ch, args.codex_model, args.codex_effort)
    if reasons:
        raise SystemExit(f"the Codex test home is refused: {', '.join(reasons)}")
    args.codex_home = str(ch)
    if bool(args.skills_inventory) != bool(args.skills_inventory_sha256):
        raise SystemExit("the skills inventory needs its SHA-256")
    args.home_manifest = load_inventory(args.skills_inventory, args.skills_inventory_sha256) if args.skills_inventory else None  # refused here, before any paid turn
    lock = ch / ".eval-lock"  # two runs must never share a CODEX_HOME: B could read the other run's sessions
    try:
        lock.touch(exist_ok=False)
    except FileExistsError:
        raise SystemExit(f"another evaluation run holds {lock}")
    try:
        code = run(args, ch)
    except EvalAbort as e:  # a failure before the first repetition (build, versions)
        DEFERRED = DEFERRED or e.deferred
        log(f"ABORT {e.reason} ({e.detail}); the run ended")
        code = 3
    except Exception:  # unknown state: the lock stays (remove it by hand once nothing of this run is alive)
        DEFERRED = True
        raise
    finally:
        if not DEFERRED:  # a child that may still be alive keeps the home's lock: no other run takes it over
            lock.unlink(missing_ok=True)
    sys.exit(code)


def run_args_record(args):
    """The options recorded in run.json: everything but the launcher's internal nonce."""
    return {k: v for k, v in vars(args).items() if k not in ("launcher_nonce", "home_manifest", "home_state")}


def run_cells(args, run_dir, exe, conds, main_conds):
    """Every direction, repetition and cell in order; only a missed scripted A state is run again (at most 3 attempts, all kept).
    Any EvalAbort leaves at once: no further cell, prompt or direction."""
    for pair in args.pairs.split(","):
        a_host, b_host = pair.split("-")
        for n in range(1, args.reps + 1):
            for cell, cs in (("main", main_conds), ("now", ["now"] if "now" in conds else [])):
                for attempt in range(1, 4) if cs else ():
                    if run_rep(args, run_dir, exe, a_host, b_host, n, cell, cs, attempt):
                        break


def run(args, ch):
    global DEFERRED
    conds = args.conds.split(",")
    main_conds = [c for c in conds if c != "now"]
    if args.release_sha256:
        import runpy
        release = runpy.run_path(str(HERE / "regression.py"))["Release"](globals(), args)
        exe = release.images["candidate"]  # validated against both the registration and the c8 image before --version
    else:
        try:
            r = sh(["cargo", "build", "-q", "--manifest-path", REPO / "Cargo.toml"], env=cargo_env(), timeout=1800)
        except EvalAbort as e:  # a timed-out build may still be running: the lock stays
            DEFERRED = DEFERRED or e.deferred
            raise
        if r.returncode:
            raise SystemExit("cargo build failed")
        exe = Path(os.environ.get("CARGO_TARGET_DIR") or REPO / "target") / "debug" / "membaton.exe"
    run_dir = REPO / "artifacts" / "eval" / "runs" / (time.strftime("%Y%m%d-%H%M%S") + "-" + args.pairs.replace(",", "+"))
    run_dir.mkdir(parents=True)
    vroot = Path(os.environ.get("TEMP") or LOCAL / "Temp") / f"tmp{secrets.token_hex(6)}"  # an own profile for the two --version calls (no model call)
    try:
        vroot.mkdir()  # exclusive: a name that exists is never reused, and only what this call made is removed
    except OSError:
        raise EvalAbort("setup", "the version profile folder")
    try:
        venv = {**base_env(), **profile_vars(vroot, "ver")}
        versions = {"claude": args.claude_version, "codex": sh([shutil.which("codex"), "--version"], env=venv).stdout.strip(), "membaton": sh([exe, "--version"], env=venv).stdout.strip()}
        if not all(versions.values()):
            raise EvalAbort("setup", "a version could not be read")
    except EvalAbort as e:
        DEFERRED = DEFERRED or e.deferred
        raise
    finally:
        if not DEFERRED:  # a timed-out --version child may still use the profile
            safe_remove(vroot, vroot.parent)
    commit = {"head": git(REPO, "rev-parse", "HEAD").strip(), "dirty": bool(git(REPO, "status", "--porcelain").strip())}
    (run_dir / "run.json").write_text(json.dumps({"args": run_args_record(args), "versions": versions, "commit": commit}, indent=1), encoding="utf-8")
    log(f"run {run_dir.name}: {versions} {commit}")
    try:
        if args.release_sha256:
            args.release = release
            release.run(run_dir)
        else:
            home_state(args)
            run_cells(args, run_dir, exe, conds, main_conds)
    except EvalAbort as e:  # one failure ends everything: no further cell, prompt or direction
        DEFERRED = DEFERRED or e.deferred
        (run_dir / "abort.json").write_text(json.dumps({"reason": e.reason, "detail": e.detail, "rep": e.rep, "deferred": e.deferred}), encoding="utf-8")
        log(f"ABORT {e.reason} ({e.detail}) in {e.rep}; the run ended")
        return 3
    log(f"results: {run_dir / 'results.jsonl'}")
    return 0


if __name__ == "__main__":
    main()
