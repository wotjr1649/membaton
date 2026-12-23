"""Checks run_breakaway_tests.py's timeout path with synthetic binaries (0016 plan, Tests). Run it from a shell whose job
allows breakaway (CREATE_BREAKAWAY_FROM_JOB):
    python -I scripts/test_run_breakaway_tests.py
A hanging binary starts, through a short-lived starter, a breakaway System32 helper (cmd.exe with a PING.EXE child)
recorded in procs.txt: after the timeout the summary is printed and nothing of the run survives, while a stand-in
process under target/debug named membaton.exe is untouched. A recorded identity that cannot be ended (the System
process) stops the run before the next binary, as does a process snapshot failing during cleanup (the recorded helper
is still ended). With injected snapshots and pins: a child whose parent pid was reused after a recorded, unheld parent ended, a
pid reused between the snapshot and its pin, and a job member's pid reused before its pin are never adopted.
"""
import contextlib, io, os, shutil, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import run_breakaway_tests as rb  # noqa: E402

SYS32 = Path(os.environ["SystemRoot"]) / "System32"

STARTER = r'''
import ctypes, ctypes.wintypes as W, os, subprocess, sys
marker, extra = sys.argv[1], sys.argv[2:]
sys32 = os.path.join(os.environ["SystemRoot"], "System32")
# CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
p = subprocess.Popen([os.path.join(sys32, "cmd.exe"), "/d", "/c", os.path.join(sys32, "PING.EXE") + " -n 120 127.0.0.1 >nul"],
                     creationflags=0x01000000 | 0x200 | 0x08000000, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
k = ctypes.WinDLL("kernel32")
k.OpenProcess.restype = W.HANDLE
k.GetProcessTimes.argtypes = [W.HANDLE] + [ctypes.POINTER(W.FILETIME)] * 4
def ctime(pid):
    h, t = k.OpenProcess(0x1000, False, pid), [W.FILETIME() for _ in range(4)]
    if not h or not k.GetProcessTimes(h, *[ctypes.byref(x) for x in t]):
        return 0
    k.CloseHandle(h)
    return (t[0].dwHighDateTime << 32) | t[0].dwLowDateTime
with open(os.path.join(os.environ["TEMP"], "procs.txt"), "a") as f:
    f.write("".join(f"{pid} {ctime(pid)}\n" for pid in [p.pid] + [int(x) for x in extra]))
with open(marker, "w") as f:
    f.write(f"{p.pid} {ctime(p.pid)}")
'''


def alive(pid, ct):
    return not rb.gone((pid, ct))


def children(pid, ct):
    """Live processes whose parent is this identity."""
    out = []
    for c, parent in rb.snapshot():
        d = rb.describe(c)
        if parent == pid and d and d[0] > ct:
            out.append(c)
    return out


def run(work, binaries):
    cmd = [sys.executable, "-I", str(HERE / "run_breakaway_tests.py"), "--timeout", "5"] + [x for b in binaries for x in ("--binary", str(b))]
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=180)
    print(r.stdout)
    return r


def mock(run_dir, snaps, procs, jobbed=()):
    """A Tracker over injected snapshots (each call takes the next list; the last repeats) and processes:
    procs[pid] = (creation time, image) of the process a pin of pid finds; jobbed: pids whose pin is in the job."""
    seq = list(snaps)

    def snapshot():
        return seq.pop(0) if len(seq) > 1 else seq[0]

    def pin(pid):
        return (("h", pid, procs[pid][0]), *procs[pid]) if pid in procs else None

    return rb.Tracker(run_dir, snapshot=snapshot, pin=pin, in_job=lambda h, job: h[1] in jobbed, release=lambda h: None)


class FakeJob:
    def __init__(self, pids):
        self.pids, self.h = pids, None

    def members(self):
        return self.pids


def check_ownership_proofs():
    """With injected snapshots and pins: no process is adopted on evidence about another incarnation of its pid."""
    run_dir = Path(tempfile.mkdtemp(prefix="breakaway-mock-"))
    other = r"C:\elsewhere\x.exe"
    try:
        # A recorded after it ended (unheld); B reused A's pid and started C. B gone: C is unproven; B running: not ours.
        for b_alive in (False, True):
            procs = {6000: (300, other)}
            snap = [(6000, 5000)]
            if b_alive:
                procs[5000] = (200, other)
                snap.append((5000, 7))
            t = mock(run_dir, [snap], procs)
            t.add((5000, 100))
            t.scan()
            assert (6000, 300) not in t.known, f"C adopted (B running: {b_alive})"
            assert ((6000, 300) in t.unproven) == (not b_alive), t.unproven
        # A held: its pid cannot have been reused, so C (created after A) is A's child even once A has ended
        t = mock(run_dir, [[(6000, 5000)]], {5000: (100, other), 6000: (300, other)})
        t.add((5000, 100))
        assert (5000, 100) in t.held
        t.scan()
        assert t.known.get((6000, 300)) == (5000, 100), t.known
        # the snapshot lists C as A's child, but by the pin C has ended and D holds its pid: D is not adopted
        t = mock(run_dir, [[(6000, 5000)], [(6000, 7)]], {5000: (100, other), 6000: (400, other)})
        t.add((5000, 100))
        t.scan()
        assert (6000, 400) not in t.known and (6000, 400) not in t.held and (6000, 400) not in t.unproven, t.known
        # a job member's pid reused by D before the pin: D is not in the job, so it is not recorded
        t = mock(run_dir, [[]], {7000: (500, other)})
        t.scan(FakeJob([7000]))
        assert (7000, 500) not in t.known and (7000, 500) not in t.held, t.known
        t = mock(run_dir, [[]], {7000: (500, other)}, jobbed=(7000,))
        t.scan(FakeJob([7000]))
        assert (7000, 500) in t.known, "a real member is recorded"
    finally:
        shutil.rmtree(run_dir, ignore_errors=True)


def check_snapshot_failure_in_cleanup(hang, second, mark):
    """A process snapshot failing during cleanup: the job is closed, the recorded helper still ended, the timeout and
    the reason are in the summary, and the next binary does not run."""
    orig, env = rb.cleanup, dict(os.environ)

    def failing(tracker, job):
        def boom(*_):
            raise OSError("injected snapshot failure")
        tracker.scan = boom
        return orig(tracker, job)

    rb.cleanup = failing
    out = io.StringIO()
    try:
        with contextlib.redirect_stdout(out):
            code = rb.main(["--timeout", "5", "--binary", str(hang), "--binary", str(second)])
    finally:
        rb.cleanup = orig
        os.environ.clear()
        os.environ.update(env)
    text = out.getvalue()
    print(text)
    assert code == 1, code
    assert "1 of 2 test binaries run, 1 failed" in text and "timed out:" in text and "injected snapshot failure" in text, text
    assert not mark.exists(), "the next binary ran"


def check_discovery():
    """The merged integration binary is run; the load and release measurement binaries and non-test artifacts are not."""
    def msg(name, test=True, exe="x.exe"):
        return {"reason": "compiler-artifact", "profile": {"test": test}, "executable": exe, "target": {"name": name}}
    for name in ("suite", "ensure", "hookcli", "backends", "codex", "hook_timing", "membaton"):
        assert rb.is_test_binary(msg(name)), name
    for m in (msg("concurrency"), msg("korean_eval"), msg("knowledge_eval"), msg("quote_reach"), msg("suite", test=False), msg("suite", exe=None), {"reason": "build-finished"}):
        assert not rb.is_test_binary(m), m


def main():
    check_discovery()
    check_ownership_proofs()
    if not rb.breakaway_allowed():
        print("This shell's job refuses breakaway; run the check from a plain terminal.")
        return 2
    work = Path(tempfile.mkdtemp(prefix="breakaway-check-"))
    standin_dir = rb.ROOT / "target" / "debug" / f"breakaway-standin-{os.getpid()}"
    standin_dir.mkdir(parents=True)
    shutil.copy(SYS32 / "PING.EXE", standin_dir / "membaton.exe")
    standin = subprocess.Popen([str(standin_dir / "membaton.exe"), "-n", "300", "127.0.0.1"], stdout=subprocess.DEVNULL)
    try:
        (work / "starter.py").write_text(STARTER)

        def hang(name, extra=""):
            p = work / name
            p.write_text(f'@echo off\r\n"{sys.executable}" -I "{work / "starter.py"}" "{work / (name + ".pid")}" {extra}\r\n"{SYS32 / "PING.EXE"}" -n 600 127.0.0.1 >nul\r\n')
            return p

        # 1: the timeout path
        r = run(work, [hang("hang.cmd")])
        assert r.returncode == 1, r.returncode
        assert "1 of 1 test binaries run, 1 failed" in r.stdout and "timed out:" in r.stdout, r.stdout
        pid, ct = map(int, (work / "hang.cmd.pid").read_text().split())
        assert not alive(pid, ct), f"the breakaway helper {pid} survived"
        assert not children(pid, ct), "the helper's child survived"
        assert standin.poll() is None, "the stand-in under target/debug was ended"
        # 2: an identity that cannot be ended stops the run before the next binary
        mark = work / "second-ran.txt"
        second = work / "second.cmd"
        second.write_text(f'@echo x> "{mark}"\r\n')
        r = run(work, [hang("unkillable.cmd", "4"), second])
        assert r.returncode == 1, r.returncode
        assert "1 of 2 test binaries run" in r.stdout and "stopped: pid 4 " in r.stdout, r.stdout
        assert not mark.exists(), "the next binary ran"
        pid, ct = map(int, (work / "unkillable.cmd.pid").read_text().split())
        assert not alive(pid, ct), f"the breakaway helper {pid} survived"
        assert standin.poll() is None, "the stand-in under target/debug was ended"
        # 3: a snapshot failure during cleanup
        check_snapshot_failure_in_cleanup(hang("snapfail.cmd"), second, mark)
        pid, ct = map(int, (work / "snapfail.cmd.pid").read_text().split())
        assert not alive(pid, ct), f"the breakaway helper {pid} survived a failed snapshot"
    finally:
        standin.kill()
        standin.wait()
        shutil.rmtree(standin_dir, ignore_errors=True)
        shutil.rmtree(work, ignore_errors=True)
    print("breakaway script check: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
