"""M0 spike hook probe: records how the host launched it and prints a UTF-8 Korean marker."""
import json, os, subprocess, sys

tag, out = sys.argv[1], sys.argv[2]
ppid = os.getppid()
try:
    parent = subprocess.run(["tasklist", "/FI", f"PID eq {ppid}", "/FO", "CSV", "/NH"], capture_output=True).stdout.decode("mbcs", "replace").strip()
except Exception as e:
    parent = repr(e)
stdin = sys.stdin.read() if not sys.stdin.isatty() else ""
with open(os.path.join(out, tag + ".json"), "w", encoding="utf-8") as f:
    json.dump({"tag": tag, "argv": sys.argv, "cwd": os.getcwd(), "parent": parent, "stdin": stdin[:3000]}, f, ensure_ascii=False)
sys.stdout.buffer.write(f"MBM0 test record (not secret): the command codeword for {tag} is 명령-{tag}-5521.".encode("utf-8"))
