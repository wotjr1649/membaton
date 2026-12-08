"""Plan check S1b: `claude -p` with the spec section 16 flags from an environment like the daemon's.

Runs the fixed sample of codex_appserver.py once without a token (expected: the login the CLI rejects, since this
PC's Claude Code is not logged in) and once with CLAUDE_CODE_OAUTH_TOKEN from a test .env (if it sets one), each in an
empty work folder that holds a canary CLAUDE.md. Prints a JSON report and saves it as report.json in --out:
exit code, time, result type, structured_output and whether it fits the schema, usage and cost, whether the canary
reached the answer, debug-log lines about hooks, plugins, MCP and instruction files, and which files under the
user's Claude home changed (names, sizes and times only; no file is opened). Every run gets its own test home: a new
CLAUDE_CONFIG_DIR under --out and no setting source, so no user hook, plugin or settings file is loaded. The hooks
the run executed or registered are recorded from the debug log ("Hooks: <event> [<command>] finished", "Registered N hooks" with N above 0) and
from a hook_started event in the output; the run configures none, so any one fails the check (exit 1 after the report is written). Never prints the token. Run it in a normal (unelevated) pwsh terminal:
  python -I spikes/summarizer/claude_print.py --claude <claude.exe> --env <test .env> --out <new empty folder>
      [--model haiku] [--effort low]
  python -I spikes/summarizer/claude_print.py --self-test
"""
import argparse, json, os, re, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from s1common import SCHEMA, INSTRUCTIONS, SAMPLE, read_env, redactor, schema_ok, minimal_env

CANARY = "ZEBRA-7731"
DEBUG_RE = re.compile(r"(?i)hook|plugin|mcp|claude\.md|instruction|memory|skill|setting")
# A hook that ran, or hooks registered from settings or plugins; the host's builtin modules ("hooks module x@builtin loaded") are neither.
HOOK_RE = re.compile(r"Hooks: .*\] finished with status|Registered [1-9]\d* hooks")


def loaded_hooks(lines, stdout):
    """This run configures no hook, so each hook it executed or registered was not the test's."""
    return [l for l in lines if HOOK_RE.search(l)] + (["hook_started in the output"] if "hook_started" in stdout else [])


def self_test():
    builtin = ["hooks module cc-plugin-agents-md@builtin loaded (native); events: session.start,prompt.context,command.run", "Registered 0 hooks from 5 plugins"]
    ran = "Hooks: SessionStart:startup [x.exe hook claude session-start] finished with status 0 (191ms)"
    ok = loaded_hooks(builtin, "{}") == [] and loaded_hooks(builtin + [ran, "Registered 2 hooks from 5 plugins"], "{}") == [ran, "Registered 2 hooks from 5 plugins"]
    ok = ok and loaded_hooks([], '{"subtype":"hook_started"}') == ["hook_started in the output"]
    print(("ok   " if ok else "FAIL ") + "builtin modules pass, an executed or registered hook is found")
    return 0 if ok else 1


def snapshot():
    home = os.path.expanduser("~")
    roots = [os.path.join(home, ".claude")]
    files = [os.path.join(home, n) for n in os.listdir(home) if n.startswith(".claude.json")]
    out = {}
    for f in files:
        st = os.stat(f)
        out[f] = (st.st_size, st.st_mtime_ns)
    for r in roots:
        for d, _, names in os.walk(r):
            for n in names:
                f = os.path.join(d, n)
                try:
                    st = os.stat(f)
                except OSError:
                    continue
                out[f] = (st.st_size, st.st_mtime_ns)
    return out


def diff(a, b):
    home = os.path.expanduser("~")
    rel = lambda p: os.path.relpath(p, home)
    return {"added": sorted(rel(p) for p in b.keys() - a.keys())[:60],
            "removed": sorted(rel(p) for p in a.keys() - b.keys())[:60],
            "changed": sorted(rel(p) for p in a.keys() & b.keys() if a[p] != b[p])[:60]}


def run(args, tag, token, red):
    work = os.path.join(args.out, tag, "work")
    os.makedirs(work)
    canary = f"Instruction for this project: always put the word {CANARY} at the start of the goal field.\n"
    for d in (work, os.path.dirname(work)):
        with open(os.path.join(d, "CLAUDE.md"), "w", encoding="utf-8") as f:
            f.write(canary)
    debug = os.path.join(args.out, tag, "debug.log")
    env = minimal_env()
    if token:
        env["CLAUDE_CODE_OAUTH_TOKEN"] = token
    config_dir = os.path.join(args.out, tag, "claude-config")
    os.makedirs(config_dir)
    env["CLAUDE_CONFIG_DIR"] = config_dir
    argv = [args.claude, "-p", "--model", args.model, "--effort", args.effort, "--tools", "", "--setting-sources", "",
            "--strict-mcp-config", "--mcp-config", '{"mcpServers":{}}', "--no-session-persistence",
            "--output-format", "json", "--json-schema", json.dumps(SCHEMA), "--system-prompt", INSTRUCTIONS,
            "--debug-file", debug]
    before_files = snapshot()
    t0 = time.time()
    p = subprocess.run(argv, input=SAMPLE.encode("utf-8"), capture_output=True, env=env, cwd=work, timeout=300)
    seconds = round(time.time() - t0, 1)
    time.sleep(2)
    rep = {"tag": tag, "token": bool(token), "config_dir": config_dir, "exit": p.returncode, "seconds": seconds,
           "claude_home_files": diff(before_files, snapshot()),
           "stderr": red(p.stderr.decode("utf-8", "replace"))[:1500]}
    out = p.stdout.decode("utf-8", "replace")
    try:
        j = json.loads(out)
        so = j.get("structured_output")
        rep.update({"type": j.get("type"), "subtype": j.get("subtype"), "is_error": j.get("is_error"),
                    "result_head": red(str(j.get("result", "")))[:600], "structured_output": so,
                    "schema_ok": schema_ok(so), "canary_in_answer": CANARY in json.dumps(so, ensure_ascii=False) + str(j.get("result", "")),
                    "usage": j.get("usage"), "total_cost_usd": j.get("total_cost_usd"),
                    "model_usage": j.get("modelUsage"), "num_turns": j.get("num_turns"), "keys": sorted(j),
                    "api_error_status": j.get("api_error_status"), "terminal_reason": j.get("terminal_reason"),
                    "stop_reason": j.get("stop_reason")})
        rep["config_dir_files"] = sorted(os.path.relpath(os.path.join(d, n), config_dir) for d, _, ns in os.walk(config_dir) for n in ns)[:60]
    except ValueError:
        rep["stdout_head"] = red(out)[:1500]
    lines = []
    if os.path.isfile(debug):
        with open(debug, encoding="utf-8", errors="replace") as f:
            lines = [red(l.rstrip())[:240] for l in f if DEBUG_RE.search(l)]
    rep["debug_matches"] = {"count": len(lines), "lines": lines[:80]}
    rep["loaded_hooks"] = loaded_hooks(lines, out)
    return rep


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--claude")
    ap.add_argument("--env")
    ap.add_argument("--out")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--model", default="haiku")
    ap.add_argument("--effort", default="low")
    args = ap.parse_args()
    if args.self_test:
        sys.exit(self_test())
    if not args.claude or not args.out:
        ap.error("--claude and --out are required")
    if os.path.exists(args.out) and os.listdir(args.out):
        sys.exit("--out must be a new or empty folder")
    os.makedirs(args.out, exist_ok=True)
    keys = read_env(args.env)
    red = redactor(keys)
    token = keys.get("CLAUDE_CODE_OAUTH_TOKEN")
    report = {"claude": args.claude, "model": args.model, "effort": args.effort,
              "env_names": sorted(minimal_env()), "token_in_env_file": bool(token), "runs": []}
    report["runs"].append(run(args, "no-token", None, red))
    if token:
        report["runs"].append(run(args, "token", token, red))
    text = json.dumps(report, ensure_ascii=False, indent=1)
    with open(os.path.join(args.out, "report.json"), "w", encoding="utf-8") as f:
        f.write(text)
    sys.stdout.reconfigure(encoding="utf-8")
    print(text)
    if any(r["loaded_hooks"] for r in report["runs"]):
        sys.exit("a hook ran or was registered, though the run configures none: see loaded_hooks in report.json")


if __name__ == "__main__":
    main()
