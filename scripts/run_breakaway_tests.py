"""Run the #[ignore]d tests that need a real CREATE_BREAKAWAY_FROM_JOB start, outside Cargo.

Cargo runs test processes in its own job; until that job allows breakaway (0001 evidence, "M2c hook and start"),
the tests that start a daemon through `ensure` are #[ignore]d. This script builds the test binaries with cargo
and runs each binary's ignored tests itself, except the M3 load tests (tests/concurrency.rs: cargo test --test concurrency -- --ignored) and the Korean
search measurement (tests/korean_eval.rs: cargo test --release --test korean_eval -- --ignored).
Run it from a shell whose job allows breakaway, not under jobrun:
    python -I scripts/run_breakaway_tests.py
Exit status 0 only when every binary passed.
"""
import ctypes, ctypes.wintypes as W, json, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def breakaway_allowed():
    """True when this process is in no job or its job sets JOB_OBJECT_LIMIT_BREAKAWAY_OK (as job_check.py reads it)."""
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.GetCurrentProcess.restype = W.HANDLE
    k32.IsProcessInJob.argtypes = [W.HANDLE, W.HANDLE, ctypes.POINTER(W.BOOL)]
    k32.QueryInformationJobObject.argtypes = [W.HANDLE, ctypes.c_int, ctypes.c_void_p, W.DWORD, ctypes.c_void_p]
    in_job = W.BOOL(0)
    if not k32.IsProcessInJob(k32.GetCurrentProcess(), None, ctypes.byref(in_job)):
        raise OSError(ctypes.get_last_error(), "IsProcessInJob failed")
    if not in_job.value:
        return True
    buf = ctypes.create_string_buffer(144)  # JOBOBJECT_EXTENDED_LIMIT_INFORMATION; LimitFlags at offset 16
    if not k32.QueryInformationJobObject(None, 9, buf, 144, None):
        raise OSError(ctypes.get_last_error(), "QueryInformationJobObject failed")
    return bool(ctypes.c_uint32.from_buffer(buf, 16).value & 0x800)


def main():
    if not breakaway_allowed():
        print("This shell's job refuses breakaway (for example under jobrun); run the script from a plain terminal.")
        return 2
    build = subprocess.run(["cargo", "test", "--no-run", "--message-format=json"], cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    if build.returncode:
        sys.stderr.write(build.stderr)
        return build.returncode
    exes = []
    for line in build.stdout.splitlines():
        m = json.loads(line) if line.startswith("{") else {}
        if m.get("reason") == "compiler-artifact" and m.get("profile", {}).get("test") and m.get("executable") and m["target"]["name"] not in ("concurrency", "korean_eval"):
            exes.append(m["executable"])
    failed = [exe for exe in exes if subprocess.run([exe, "--ignored", "--test-threads=1", "--nocapture"], cwd=ROOT, timeout=900).returncode]
    print(f"{len(exes)} test binaries, {len(failed)} failed" + "".join(f"\n  failed: {f}" for f in failed))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
