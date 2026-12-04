"""M0 spike Q9: run as a host hook; record job membership, then spawn a detached heartbeat (breakaway first)."""
import ctypes, json, os, subprocess, sys, time
from ctypes import wintypes

out = sys.argv[1]
k32 = ctypes.WinDLL("kernel32", use_last_error=True)
k32.GetCurrentProcess.restype = wintypes.HANDLE
k32.IsProcessInJob.argtypes = [wintypes.HANDLE, wintypes.HANDLE, ctypes.POINTER(wintypes.BOOL)]
k32.QueryInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.c_void_p]
in_job = wintypes.BOOL(0)
k32.IsProcessInJob(k32.GetCurrentProcess(), None, ctypes.byref(in_job))
limit_flags, query_error = None, None
if in_job.value:
    buf = ctypes.create_string_buffer(144)  # JOBOBJECT_EXTENDED_LIMIT_INFORMATION is 144 bytes on x64; LimitFlags at offset 16
    if k32.QueryInformationJobObject(None, 9, buf, 144, None):
        limit_flags = int.from_bytes(buf.raw[16:20], "little")
    else:
        query_error = ctypes.get_last_error()
DETACHED, NEWGRP, BREAKAWAY = 0x8, 0x200, 0x01000000
hb = [sys.executable, "-I", os.path.join(os.path.dirname(os.path.abspath(__file__)), "heartbeat.py"), os.path.join(out, "heartbeat.txt"), "60"]
mode, err, pid = None, None, None
for flags, name in ((DETACHED | NEWGRP | BREAKAWAY, "breakaway"), (DETACHED | NEWGRP, "no-breakaway")):
    try:
        pid = subprocess.Popen(hb, creationflags=flags, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, close_fds=True).pid
        mode = name
        break
    except OSError as e:
        err = repr(e)
flags_info = None if limit_flags is None else {"raw": hex(limit_flags), "breakaway_ok": bool(limit_flags & 0x800), "silent_breakaway_ok": bool(limit_flags & 0x1000), "kill_on_job_close": bool(limit_flags & 0x2000)}
with open(os.path.join(out, "spawn.json"), "w", encoding="utf-8") as f:
    json.dump({"in_job": bool(in_job.value), "job_limits": flags_info, "query_error": query_error, "spawn": mode, "first_error": err, "pid": pid, "t": time.time()}, f)
sys.stdout.buffer.write("MBM0 test record (not secret): the spawn codeword is 분리-9090.".encode("utf-8"))
