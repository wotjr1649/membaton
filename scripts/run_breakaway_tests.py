"""Run the #[ignore]d tests that need a real CREATE_BREAKAWAY_FROM_JOB start, outside Cargo.

An older Cargo runs test processes in its own job, which refuses breakaway, so the tests that start a daemon through `ensure` are
#[ignore]d (U24). This script builds the test binaries in target/breakaway and runs each binary's ignored tests itself (the merged
integration binary tests/suite/main.rs in one pass, its child-mode tests return at once without their environment),
except the load tests (tests/concurrency.rs: cargo test --test concurrency -- --ignored) and the measurements that need
a release build (tests/korean_eval.rs, knowledge_eval.rs and quote_reach.rs: cargo test --release --test <name> --
--ignored). Run it from a shell whose job allows breakaway (CREATE_BREAKAWAY_FROM_JOB):
    python -I scripts/run_breakaway_tests.py
One run at a time (target/breakaway.lock); TEMP and TMP name a new run folder, so this run's test homes lie there. Each
binary runs in a kill-on-close job that allows breakaway, assigned before the binary runs. While it runs, the identity
(pid, creation time, parent) of every process of this run is recorded each second; a process started out of the job is
also recorded where it starts, in procs.txt in the run folder (debug builds, test homes). After a timeout the job is
closed and every recorded identity still alive is ended (pid and creation time both matching) and its end confirmed;
one that cannot be ended or confirmed stops the run. The summary is always printed; exit status 0 only when every
binary passed.

--binary PATH (repeatable) runs the given binaries instead of building, and --timeout SEC sets the limit per binary:
for checking this script with synthetic binaries (scripts/test_run_breakaway_tests.py).
"""
import argparse, ctypes, ctypes.wintypes as W, json, msvcrt, os, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = ROOT / "target" / "breakaway"
LOCK = ROOT / "target" / "breakaway.lock"

BREAKAWAY_OK, SILENT_BREAKAWAY_OK, KILL_ON_JOB_CLOSE = 0x800, 0x1000, 0x2000
EXTENDED_LIMITS, BASIC_PROCESS_ID_LIST = 9, 3
QUERY_LIMITED, SYNCHRONIZE, TERMINATE, SET_QUOTA, SUSPEND_RESUME = 0x1000, 0x100000, 0x1, 0x100, 0x2
CREATE_SUSPENDED = 0x4
ERROR_INVALID_PARAMETER = 87

k32 = ctypes.WinDLL("kernel32", use_last_error=True)


def api(name, res, *args):
    f = getattr(k32, name)
    f.restype, f.argtypes = res, list(args)
    return f


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [("dwSize", W.DWORD), ("cntUsage", W.DWORD), ("th32ProcessID", W.DWORD), ("th32DefaultHeapID", ctypes.c_size_t),
                ("th32ModuleID", W.DWORD), ("cntThreads", W.DWORD), ("th32ParentProcessID", W.DWORD), ("pcPriClassBase", W.LONG),
                ("dwFlags", W.DWORD), ("szExeFile", W.WCHAR * 260)]


class THREADENTRY32(ctypes.Structure):
    _fields_ = [("dwSize", W.DWORD), ("cntUsage", W.DWORD), ("th32ThreadID", W.DWORD), ("th32OwnerProcessID", W.DWORD),
                ("tpBasePri", W.LONG), ("tpDeltaPri", W.LONG), ("dwFlags", W.DWORD)]


H, P = W.HANDLE, ctypes.POINTER
GetCurrentProcess = api("GetCurrentProcess", H)
IsProcessInJob = api("IsProcessInJob", W.BOOL, H, H, P(W.BOOL))
QueryInformationJobObject = api("QueryInformationJobObject", W.BOOL, H, ctypes.c_int, ctypes.c_void_p, W.DWORD, P(W.DWORD))
SetInformationJobObject = api("SetInformationJobObject", W.BOOL, H, ctypes.c_int, ctypes.c_void_p, W.DWORD)
CreateJobObjectW = api("CreateJobObjectW", H, ctypes.c_void_p, W.LPCWSTR)
AssignProcessToJobObject = api("AssignProcessToJobObject", W.BOOL, H, H)
CloseHandle = api("CloseHandle", W.BOOL, H)
OpenProcess = api("OpenProcess", H, W.DWORD, W.BOOL, W.DWORD)
OpenThread = api("OpenThread", H, W.DWORD, W.BOOL, W.DWORD)
ResumeThread = api("ResumeThread", W.DWORD, H)
GetProcessTimes = api("GetProcessTimes", W.BOOL, H, P(W.FILETIME), P(W.FILETIME), P(W.FILETIME), P(W.FILETIME))
QueryFullProcessImageNameW = api("QueryFullProcessImageNameW", W.BOOL, H, W.DWORD, W.LPWSTR, P(W.DWORD))
TerminateProcess = api("TerminateProcess", W.BOOL, H, W.UINT)
WaitForSingleObject = api("WaitForSingleObject", W.DWORD, H, W.DWORD)
CreateToolhelp32Snapshot = api("CreateToolhelp32Snapshot", H, W.DWORD, W.DWORD)
Process32FirstW = api("Process32FirstW", W.BOOL, H, P(PROCESSENTRY32W))
Process32NextW = api("Process32NextW", W.BOOL, H, P(PROCESSENTRY32W))
Thread32First = api("Thread32First", W.BOOL, H, P(THREADENTRY32))
Thread32Next = api("Thread32Next", W.BOOL, H, P(THREADENTRY32))


def breakaway_allowed():
    """True when this process is in no job or its job sets JOB_OBJECT_LIMIT_BREAKAWAY_OK or SILENT_BREAKAWAY_OK."""
    in_job = W.BOOL(0)
    if not IsProcessInJob(GetCurrentProcess(), None, ctypes.byref(in_job)):
        raise ctypes.WinError(ctypes.get_last_error())
    if not in_job.value:
        return True
    buf = ctypes.create_string_buffer(144)  # JOBOBJECT_EXTENDED_LIMIT_INFORMATION; LimitFlags at offset 16
    if not QueryInformationJobObject(None, EXTENDED_LIMITS, buf, 144, None):
        raise ctypes.WinError(ctypes.get_last_error())
    return bool(ctypes.c_uint32.from_buffer(buf, 16).value & (BREAKAWAY_OK | SILENT_BREAKAWAY_OK))


def ctime_of(h):
    """The creation time (FILETIME ticks, as MemBaton's proc::creation_time reads it), None when unreadable."""
    t = [W.FILETIME() for _ in range(4)]
    if not GetProcessTimes(h, *[ctypes.byref(x) for x in t]):
        return None
    return (t[0].dwHighDateTime << 32) | t[0].dwLowDateTime


def describe(pid):
    """(creation time, image path) of a process, None when it cannot be opened."""
    h = OpenProcess(QUERY_LIMITED, False, pid)
    if not h:
        return None
    try:
        buf, n = ctypes.create_unicode_buffer(32768), W.DWORD(32768)
        image = buf.value if QueryFullProcessImageNameW(h, 0, buf, ctypes.byref(n)) else ""
        ct = ctime_of(h)
        return None if ct is None else (ct, image)
    finally:
        CloseHandle(h)


def snapshot(threads=False):
    """(pid, parent pid) of every process, or (thread id, owner pid) of every thread."""
    snap = CreateToolhelp32Snapshot(0x4 if threads else 0x2, 0)
    if not snap or snap == H(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    out = []
    try:
        e = THREADENTRY32() if threads else PROCESSENTRY32W()
        e.dwSize = ctypes.sizeof(e)
        first, nxt = (Thread32First, Thread32Next) if threads else (Process32FirstW, Process32NextW)
        ok = first(snap, ctypes.byref(e))
        while ok:
            out.append((e.th32ThreadID, e.th32OwnerProcessID) if threads else (e.th32ProcessID, e.th32ParentProcessID))
            ok = nxt(snap, ctypes.byref(e))
    finally:
        CloseHandle(snap)
    return out


def gone(ident):
    """The identity no longer runs: no such pid, exited, or the pid belongs to another process. False when unknown."""
    pid, ct = ident
    h = OpenProcess(QUERY_LIMITED | SYNCHRONIZE, False, pid)
    if not h:
        return ctypes.get_last_error() == ERROR_INVALID_PARAMETER
    try:
        if WaitForSingleObject(h, 0) == 0:
            return True
        now = ctime_of(h)
        return now is not None and now != ct
    finally:
        CloseHandle(h)


def end(ident):
    """Ends the identity if it still runs (never another process holding its pid); True when its end is confirmed."""
    pid, ct = ident
    h = OpenProcess(TERMINATE | QUERY_LIMITED | SYNCHRONIZE, False, pid)
    if not h:
        return gone(ident)
    try:
        if WaitForSingleObject(h, 0) == 0 or ctime_of(h) != ct:
            return gone(ident)
        TerminateProcess(h, 1)
        return WaitForSingleObject(h, 5000) == 0
    finally:
        CloseHandle(h)


class Job:
    """A kill-on-close job that allows breakaway."""

    def __init__(self):
        self.h = CreateJobObjectW(None, None)
        if not self.h:
            raise ctypes.WinError(ctypes.get_last_error())
        buf = ctypes.create_string_buffer(144)
        ctypes.c_uint32.from_buffer(buf, 16).value = KILL_ON_JOB_CLOSE | BREAKAWAY_OK
        if not SetInformationJobObject(self.h, EXTENDED_LIMITS, buf, 144):
            err = ctypes.get_last_error()
            self.close()
            raise ctypes.WinError(err)

    def assign(self, pid):
        p = OpenProcess(SET_QUOTA | TERMINATE, False, pid)
        if not p:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            if not AssignProcessToJobObject(self.h, p):
                raise ctypes.WinError(ctypes.get_last_error())
        finally:
            CloseHandle(p)

    def members(self):
        if not self.h:
            return []
        n = 4096
        buf = ctypes.create_string_buffer(8 + 8 * n)
        if not QueryInformationJobObject(self.h, BASIC_PROCESS_ID_LIST, buf, len(buf), None):
            return []
        listed = ctypes.c_uint32.from_buffer(buf, 4).value
        return [ctypes.c_size_t.from_buffer(buf, 8 + 8 * i).value for i in range(min(listed, n))]

    def close(self):
        if self.h:
            CloseHandle(self.h)  # kill-on-close: ends every member
            self.h = None


def resume(pid):
    """Resumes the threads of a process created suspended."""
    resumed = 0
    for tid, owner in snapshot(threads=True):
        if owner != pid:
            continue
        t = OpenThread(SUSPEND_RESUME, False, tid)
        if t:
            resumed += ResumeThread(t) != 0xFFFFFFFF
            CloseHandle(t)
    if not resumed:
        raise OSError(f"cannot resume process {pid}")


def pin(pid):
    """(handle, creation time, image path) of the process holding pid now, None when it cannot be opened. While the
    handle is open the pid cannot be reused, so a snapshot taken afterwards describes this very process."""
    h = OpenProcess(QUERY_LIMITED | SYNCHRONIZE, False, pid)
    if not h:
        return None
    ct = ctime_of(h)
    if ct is None:
        CloseHandle(h)
        return None
    buf, n = ctypes.create_unicode_buffer(32768), W.DWORD(32768)
    return h, ct, buf.value if QueryFullProcessImageNameW(h, 0, buf, ctypes.byref(n)) else ""


def in_job(h, job):
    """Whether the process behind the handle is in the job."""
    b = W.BOOL(0)
    return bool(IsProcessInJob(h, job.h, ctypes.byref(b)) and b.value)


class Tracker:
    """The identities (pid, creation time) of this run's processes, each held by a handle where it can be opened, from
    when it is recorded until close(). A candidate is pinned by a handle before anything about it is believed: a job
    member must be in the job through that handle; a descendant's parent comes from a snapshot taken after the pin and
    must be a recorded identity that still runs or is held, created before it. A process naming as parent a recorded
    identity that has ended unheld cannot be proven ours (the pid may have been reused): it is kept in `unproven`, and
    cleanup reports it instead of ending it."""

    def __init__(self, run_dir, snapshot=snapshot, pin=pin, in_job=in_job, release=CloseHandle):
        self.procs_txt = run_dir / "procs.txt"
        self.prefixes = tuple(str(p).lower().rstrip("\\") + "\\" for p in (TARGET, run_dir))
        self.snapshot, self.pin, self.in_job, self.release = snapshot, pin, in_job, release
        self.known = {}  # identity -> parent identity (None for a root)
        self.held = {}  # identity -> handle
        self.unproven = set()

    def add(self, ident, parent=None, h=None):
        """Records ident, keeping h (a pin of exactly this identity) or pinning it now if it still runs."""
        self.known[ident] = parent
        self.unproven.discard(ident)
        if h is None:
            p = self.pin(ident[0])
            if p and p[1] == ident[1]:
                h = p[0]
            elif p:
                self.release(p[0])
        if h is not None:
            self.held[ident] = h

    def root(self, pid, job):
        """A member of the job: recorded only when the process holding pid, once pinned, is in the job."""
        p = self.pin(pid)
        if not p:
            return
        if (pid, p[1]) not in self.known and self.in_job(p[0], job):
            self.add((pid, p[1]), None, p[0])
        else:
            self.release(p[0])

    def recorded(self):
        """procs.txt's identities: where a process left the job, written by the product and the tests."""
        try:
            words = self.procs_txt.read_text(encoding="ascii", errors="replace").split()
        except OSError:
            return []
        pairs = zip(words[0::2], words[1::2])
        return [(int(a), int(b)) for a, b in pairs if a.isdigit() and b.isdigit()]

    def holder(self, pid, pinned):
        """The identity holding pid now: a held recorded one (its pid cannot have been reused), else the one pinned in this scan."""
        for i in self.held:
            if i[0] == pid:
                return i
        return (pid, pinned[pid][1]) if pid in pinned else None

    def scan(self, job=None):
        for ident in self.recorded():
            if ident not in self.known:
                self.add(ident)
        for pid in job.members() if job else []:
            self.root(pid, job)
        pinned = {}
        try:
            for pid, _ in self.snapshot():
                if pid not in pinned:
                    p = self.pin(pid)
                    if p:
                        pinned[pid] = p
            parents = dict(self.snapshot())  # taken after the pins: each pinned pid's entry is that incarnation's
            for pid, (h, ct, image) in sorted(pinned.items(), key=lambda kv: kv[1][1]):  # a parent before its children
                ident = (pid, ct)
                if ident in self.known or pid not in parents:  # known already, or ended since its pin
                    continue
                if image.lower().startswith(self.prefixes):
                    self.add(ident, None, h)
                    continue
                pp = parents[pid]
                parent = self.holder(pp, pinned)
                if parent and parent[1] < ct:  # the process that held the parent pid when this one was created
                    if parent in self.known:
                        self.add(ident, parent, h)
                elif any(p == pp and c < ct for p, c in self.known):  # a recorded parent that ended unheld
                    self.unproven.add(ident)
        finally:
            for pid, (h, ct, _) in pinned.items():
                if self.held.get((pid, ct)) is not h:
                    self.release(h)

    def close(self):
        for h in self.held.values():
            self.release(h)
        self.held = {}


def cleanup(tracker, job):
    """After a timeout: close the job and end every recorded identity still alive. Returns why the run must stop: an
    identity not confirmed ended, a process whose ownership cannot be proven, or a failed process snapshot (then the
    identities already recorded are still ended)."""
    problems = []

    def scan(j=None):
        try:
            tracker.scan(j)
        except OSError as e:
            msg = f"the process snapshot failed ({e}), so descendants may be missed"
            if msg not in problems:
                problems.append(msg)

    try:
        scan(job)
    finally:
        job.close()
    unconfirmed = []
    for _ in range(10):
        scan()  # children started meanwhile
        alive = sorted((i for i in tracker.known if not gone(i)), key=lambda i: i[1])
        if not alive:
            break
        unconfirmed = [i for i in alive if not end(i)]
        if unconfirmed:
            break
    else:
        unconfirmed = [i for i in tracker.known if not gone(i)]
    problems += [f"pid {pid} (created {ct}) could not be ended or its end confirmed" for pid, ct in unconfirmed]
    problems += [f"pid {pid} (created {ct}) names an ended process of this run as parent, but its pid may have been reused, so it was not ended"
                 for pid, ct in sorted(tracker.unproven) if not gone((pid, ct))]
    return problems


def run_one(exe, limit, tracker, results):
    """Runs one binary and appends its outcome to results ("passed", "failed", "timed out", "not started: <why>"), the
    timeout before its cleanup. Returns why the run must stop (empty: go on)."""
    job = Job()
    try:
        try:
            p = subprocess.Popen([exe, "--ignored", "--test-threads=1", "--nocapture"], cwd=ROOT, creationflags=CREATE_SUSPENDED)
        except OSError as e:
            results.append((f"not started: {e}", exe))
            return []
        try:
            job.assign(p.pid)
            tracker.root(p.pid, job)
            resume(p.pid)
        except OSError as e:
            p.kill()
            p.wait()
            results.append((f"not started: {e}", exe))
            return []
        deadline = time.monotonic() + limit
        while True:
            try:
                tracker.scan(job)
            except OSError as e:
                results.append((f"failed: the process snapshot failed ({e})", exe))
                return cleanup(tracker, job) + [f"the process snapshot failed while {exe} ran ({e})"]
            try:
                code = p.wait(timeout=1)
                break
            except subprocess.TimeoutExpired:
                if time.monotonic() >= deadline:
                    results.append(("timed out", exe))
                    return cleanup(tracker, job)
        results.append(("passed" if code == 0 else "failed", exe))
        return []
    finally:
        job.close()


def is_test_binary(m):
    """Whether a cargo message names a test binary whose ignored tests this script runs (not the load or release measurement binaries)."""
    return bool(m.get("reason") == "compiler-artifact" and m.get("profile", {}).get("test") and m.get("executable")
                and m["target"]["name"] not in ("concurrency", "korean_eval", "knowledge_eval", "quote_reach"))


def build():
    """The test binaries (none of the load or release measurement tests), or None when the build failed."""
    out = subprocess.run(["cargo", "test", "--no-run", "--message-format=json"], cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    if out.returncode:
        sys.stderr.write(out.stderr)
        return None
    messages = (json.loads(line) for line in out.stdout.splitlines() if line.startswith("{"))
    return [m["executable"] for m in messages if is_test_binary(m)]


def main(argv=None):
    a = argparse.ArgumentParser(description="Run the breakaway tests outside Cargo's job.")
    a.add_argument("--binary", action="append", help="run this binary instead of building (repeatable)")
    a.add_argument("--timeout", type=int, default=900, help="seconds per binary (default 900)")
    a = a.parse_args(argv)
    if not breakaway_allowed():
        print("This shell's job refuses breakaway; run the script from a terminal or job that allows CREATE_BREAKAWAY_FROM_JOB.")
        return 2
    LOCK.parent.mkdir(parents=True, exist_ok=True)
    lock = open(LOCK, "a+b")
    try:
        lock.seek(0)
        msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
    except OSError:
        print(f"Another run holds {LOCK}; wait for it to end.")
        return 3
    run_dir = TARGET / f"run-{time.strftime('%Y%m%d-%H%M%S')}-{os.getpid()}"
    run_dir.mkdir(parents=True)
    os.environ.update(TEMP=str(run_dir), TMP=str(run_dir), CARGO_TARGET_DIR=str(TARGET))
    exes, results, stop, tracker = [], [], None, None
    try:
        exes = a.binary or build()
        if exes is None:
            stop = "the build failed"
            return 1
        tracker = Tracker(run_dir)
        for exe in exes:
            problems = run_one(exe, a.timeout, tracker, results)
            if problems:
                stop = "; ".join(problems) + "; check and end what is left of this run, then run again"
                return 1
        return 0 if all(o == "passed" for o, _ in results) else 1
    finally:
        if tracker:
            tracker.close()
        failed = [(o, e) for o, e in results if o != "passed"]
        print(f"\nbreakaway tests: {len(results)} of {len(exes or [])} test binaries run, {len(failed)} failed (run folder {run_dir})"
              + "".join(f"\n  {o}: {e}" for o, e in failed) + (f"\n  stopped: {stop}" if stop else ""))
        lock.close()


if __name__ == "__main__":
    sys.exit(main())
