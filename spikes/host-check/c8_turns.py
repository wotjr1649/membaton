"""C8 only. Verify the host's codeword in its own closed turn, then exercise synthetic closing events."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import time


def require(condition, message):
    if not condition:
        raise SystemExit(f"c8: {message}")


def check(host, read_prompt):
    home = Path(os.environ["MEMBATON_TEST_HOME"]).resolve(strict=True)
    run = home.parent
    require(host in ("claude", "codex") and home.name == "mbhome" and run.name.startswith(host + "-")
            and run.parent.name == "membaton-test", "expected an isolated host run")
    code = (run / "c8-codeword.txt").read_text(encoding="utf-8").strip()
    require(code and code not in read_prompt, "the read prompt must not supply the answer")
    path = home / "membaton.db"
    require(path.resolve().parent == home, "database outside the test home")
    db = sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)
    db.execute("PRAGMA query_only=ON")

    def count(sql, *args):
        return db.execute("SELECT count(*) FROM " + sql, args).fetchone()[0]

    # A hook's watchdog can end the client before the daemon commits.
    def wait_for(test, cause):
        end = time.monotonic() + 10
        while not test():
            require(time.monotonic() < end, cause)
            time.sleep(0.1)

    wait_for(lambda: count("turn WHERE host=? AND closed_ms IS NOT NULL AND rid IS NOT NULL", host) == 3,
             "expected three closed main turns")
    require(count("turn WHERE host=?", host) == 3 and
            db.execute("SELECT count(DISTINCT session_id) FROM turn WHERE host=?", (host,)).fetchone()[0] == 3,
            "expected one main turn per host session")
    require(count("metrics JOIN turn USING(host,session_id) WHERE host=? AND point='mcp:decision_upsert' AND items>0"
                  " AND instr(prompt,?)>0", host, code) == 1, "decision tool call")
    require(count("memory WHERE kind='decision' AND state='active' AND topic_key='c8-codeword' AND host=? AND instr(body,?)>0",
                  host, code) == 1, "decision write")
    require(count("turn JOIN session USING(host,session_id) WHERE host=? AND prompt=? AND instr(answer,?)>0"
                  " AND rid IS NOT NULL AND closed_ms IS NOT NULL AND handoff=1",
                  host, read_prompt, code) == 1, "prompt and final answer pairing after handoff")
    require(count("metrics JOIN turn USING(host,session_id) WHERE host=? AND point='mcp:memory_recall' AND items>0"
                  " AND instr(prompt, '1) Quote the line')>0 AND instr(answer,?)>0", host, code) == 1,
            "proxy recall and answer")
    # anthropic is listed and the test home holds no key: the scheduler may look and write local setup errors, but no provider is reached
    require(count("summary_log WHERE latency_ms IS NOT NULL") == 0, "a provider call was reached")
    print(f"c8 {host}: host write, read, proxy and final answer after handoff passed")

    # Exercise cases that a successful interactive answer cannot produce, using the same isolated daemon.
    work = run / "work"
    exe = Path(__file__).resolve().parents[2] / "target" / "debug" / "membaton.exe"
    sid = "c8-null"
    fields = {"cwd": str(work), "session_id": sid, ("prompt_id" if host == "claude" else "turn_id"): "c8-null-turn"}

    def hook(route, event, **extra):
        data = json.dumps(dict(fields, hook_event_name=event, **extra)).encode()
        subprocess.run([exe, "hook", host, route], input=data, cwd=work, env=dict(os.environ, CLAUDE_PROJECT_DIR=str(work)),
                       stdout=subprocess.DEVNULL, check=True, timeout=15)

    def matches(state):
        return count("turn WHERE host=? AND session_id=? AND prompt='c8 prompt only' AND rid IS NOT NULL"
                     " AND answer IS NULL AND closed_ms IS " + state, host, sid) == 1

    hook("prompt", "UserPromptSubmit", prompt="c8 prompt only")
    wait_for(lambda: matches("NULL"), "synthetic main prompt")
    if host == "claude":
        hook("stop", "Stop", agent_id="c8-child", last_assistant_message="c8 child answer")
        require(matches("NULL"), "subagent Stop affected the main turn")
    hook("stop", "Stop", last_assistant_message=None)
    wait_for(lambda: matches("NOT NULL"), "null answer must keep the main prompt alone")
    require(count("turn WHERE host=? AND session_id=?", host, sid) == 1, "extra synthetic row")
    db.close()
    print(f"c8 {host}: synthetic null answer passed" + (", subagent Stop ignored" if host == "claude" else ""))


if __name__ == "__main__":
    check(*sys.argv[1:])
