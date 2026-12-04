"""Print whether this process is in a job object and the job's limit flags (plan M0c C6).
Run it from the terminal to check, e.g. Windows Terminal:  python -I spikes/host-check/job_check.py"""
import ctypes, ctypes.wintypes as W

k32 = ctypes.WinDLL("kernel32", use_last_error=True)
k32.GetCurrentProcess.restype = W.HANDLE
k32.IsProcessInJob.argtypes = [W.HANDLE, W.HANDLE, ctypes.POINTER(W.BOOL)]
k32.QueryInformationJobObject.argtypes = [W.HANDLE, ctypes.c_int, ctypes.c_void_p, W.DWORD, ctypes.c_void_p]
in_job = W.BOOL(0)
k32.IsProcessInJob(k32.GetCurrentProcess(), None, ctypes.byref(in_job))
flags = None
if in_job.value:  # query only inside a job: outside one the call can still succeed with meaningless data
    buf = ctypes.create_string_buffer(144)  # JOBOBJECT_EXTENDED_LIMIT_INFORMATION; LimitFlags at offset 16
    if k32.QueryInformationJobObject(None, 9, buf, 144, None):
        flags = ctypes.c_uint32.from_buffer(buf, 16).value
print("in_job:", bool(in_job.value), "limit_flags:", None if flags is None else hex(flags))
