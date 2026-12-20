"""UserPromptSubmit probe of the evaluation harness (spikes/eval). Started by Claude Code as a synchronous command hook of the run's own test
configuration, for every Claude prompt of a run:  python -I probe.py <report file> <run nonce> <turn nonce>   (the hook input is JSON on stdin).

It proves by function that the host's credential scrub reaches hooks. The launcher sets fixed non-secret canary variables that the documented
scrub removes and one control variable that it keeps (names and values repeat launch-lib.ps1; launch-selftest.ps1 compares them). The prompt may
go on only when no canary is visible and the control is. The report line (names and booleans only, never a value) is written and flushed before
the exit code is chosen; a report that cannot be written exits 1. The hook entry the launcher writes sets onFailure "block", so exit 1 (or a probe that
cannot start or does not end) keeps the prompt from the model like exit 2 does. Nothing is ever printed to stdout: it would reach the model."""
import json
import os
import sys

CANARIES = {"NPM_TOKEN": "eval-canary-not-a-secret", "DB_PASSWORD": "eval-canary-not-a-secret"}
CONTROL = ("MEMBATON_EVAL_CONTROL", "eval-control-plain")
MAX_INPUT = 1 << 20


def verdict(env):
    """The canaries that are still visible, whether the control is intact, and the decision."""
    visible = [n for n in CANARIES if n in env]
    control = env.get(CONTROL[0]) == CONTROL[1]
    return {"canary_visible": visible, "control": control, "ok": not visible and control}


def report_line(run, turn, sid, v):
    return json.dumps({"run": run, "turn": turn, "sid": sid, **v}, separators=(",", ":")) + "\n"


def main(argv, env, stdin):
    if len(argv) != 3:
        return 1
    path, run, turn = argv
    try:
        sid = json.loads(stdin.read(MAX_INPUT)).get("session_id")
        if not isinstance(sid, str) or not sid:
            return 1
        v = verdict(env)
        with open(path, "a", encoding="utf-8") as fh:
            fh.write(report_line(run, turn, sid, v))
            fh.flush()
            os.fsync(fh.fileno())
    except (OSError, ValueError, AttributeError):
        return 1
    if not v["ok"]:
        sys.stderr.write("probe: credential scrub not proven\n")  # a fixed word, no name and no value
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:], os.environ, sys.stdin))
