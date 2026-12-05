"""Plan check S1e-1: does Claude Code keep a symbolic link when it rewrites a file in its config folder, and does a
run in MemBaton-style own config folder work through a link to the user's .credentials.json (U34, option B)?

Phase 1, from an elevated terminal or with Developer Mode on (creating links needs it); runs nothing else:
  python -I spikes/summarizer/claude_link.py make-links --out <new empty folder>
    cfg-json/.claude.json   -> <out>/target-claude.json (a test file holding {})
    cfg-cred/.credentials.json -> %USERPROFILE%\\.claude\\.credentials.json (never opened by this script)
Phase 2, from a normal terminal where Claude Code is logged in (`claude auth status` shows loggedIn true):
  python -I spikes/summarizer/claude_link.py run --claude <claude.exe> --out <same folder>
    test 1: a run with CLAUDE_CONFIG_DIR=cfg-json (login not needed): is .claude.json still a link afterwards, and
            did the write land in the target?
    test 2: the fixed sample with CLAUDE_CONFIG_DIR=cfg-cred and no token: does it log in through the link, is the
            link intact afterwards, and did the user's ~/.claude.json and .credentials.json stay unmodified (times only)?
Prints a JSON report and saves report.json in --out. Reads no credential; prints no account data.
Run phase 2 soon after a fresh login, so the access token is far from expiry and test 2 causes no refresh. If test 2
reports the credentials link replaced, the login has split: delete --out and log in to Claude Code again.
Delete --out after the test in any case.
"""
import argparse, json, os, re, shutil, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from s1common import SCHEMA, INSTRUCTIONS, SAMPLE, schema_ok, minimal_env

HOME = os.path.expanduser("~")
USER_CRED = os.path.join(HOME, ".claude", ".credentials.json")
USER_JSON = os.path.join(HOME, ".claude.json")


def link_state(p, target):
    if not os.path.lexists(p):
        return "missing"
    if not os.path.islink(p):
        return "regular file (link replaced)"
    return "link intact" if os.path.normcase(os.readlink(p)).endswith(os.path.normcase(target)[-60:]) else "link retargeted"


def mtime(p):
    try:
        return os.stat(p).st_mtime_ns
    except OSError:
        return None


def debug_lines(path):
    """Write, lock and refresh lines of a run's debug log, cut short; the log itself stays in --out."""
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            hits = [l.strip()[:200] for l in f if re.search(r"atomic|renam|lock|symlink|refresh|credential", l, re.I)]
    except OSError:
        return None
    return hits[:30]


def claude(args, cfg, stdin, extra):
    env = minimal_env()
    env["CLAUDE_CONFIG_DIR"] = cfg
    work = os.path.join(args.out, "work")
    os.makedirs(work, exist_ok=True)
    argv = [args.claude, "-p", "--model", "haiku", "--effort", "low", "--tools", "", "--setting-sources", "",
            "--strict-mcp-config", "--mcp-config", '{"mcpServers":{}}', "--no-session-persistence",
            "--output-format", "json", "--debug-file", os.path.join(args.out, os.path.basename(cfg) + ".debug.log")] + extra
    t0 = time.time()
    p = subprocess.run(argv, input=stdin.encode("utf-8"), capture_output=True, env=env, cwd=work, timeout=300)
    return p, round(time.time() - t0, 1)


def auth_status(args):
    p = subprocess.run([args.claude, "auth", "status", "--json"], capture_output=True, timeout=60)
    try:
        j = json.loads(p.stdout.decode("utf-8", "replace"))
        return {k: j.get(k) for k in ("loggedIn", "authMethod", "loginExpiresAt", "configDirectory")}
    except ValueError:
        return {"exit": p.returncode}


def make_links(args):
    os.makedirs(args.out, exist_ok=False)
    target = os.path.join(args.out, "target-claude.json")
    with open(target, "w", encoding="utf-8") as f:
        f.write("{}")
    try:
        for d, name, t in (("cfg-json", ".claude.json", target), ("cfg-cred", ".credentials.json", USER_CRED)):
            os.makedirs(os.path.join(args.out, d))
            os.symlink(t, os.path.join(args.out, d, name))
            print(f"created {d}\\{name} -> {t}")
    except OSError as e:
        shutil.rmtree(args.out, ignore_errors=True)
        sys.exit(f"could not create links ({e}); run phase 1 from pwsh opened with 'Run as administrator', "
                 "or turn on Developer Mode. The partial folder was removed.")


def run(args):
    rep = {"auth_status_user_home": auth_status(args)}
    target = os.path.join(args.out, "target-claude.json")
    link1 = os.path.join(args.out, "cfg-json", ".claude.json")
    size0 = os.path.getsize(target)
    p, s = claude(args, os.path.join(args.out, "cfg-json"), "Reply OK.", [])
    rep["test1"] = {"exit": p.returncode, "seconds": s, "link": link_state(link1, target),
                    "target_bytes_before": size0, "target_bytes_after": os.path.getsize(target),
                    "debug": debug_lines(os.path.join(args.out, "cfg-json.debug.log"))}
    link2 = os.path.join(args.out, "cfg-cred", ".credentials.json")
    before = {"user_claude_json": mtime(USER_JSON), "user_credentials": mtime(USER_CRED)}
    p, s = claude(args, os.path.join(args.out, "cfg-cred"), SAMPLE,
                  ["--json-schema", json.dumps(SCHEMA), "--system-prompt", INSTRUCTIONS])
    t2 = {"exit": p.returncode, "seconds": s, "link": link_state(link2, USER_CRED),
          "user_claude_json_modified": mtime(USER_JSON) != before["user_claude_json"],
          "user_credentials_modified": mtime(USER_CRED) != before["user_credentials"],
          "cfg_files": sorted(os.path.relpath(os.path.join(d, n), os.path.join(args.out, "cfg-cred"))
                              for d, _, ns in os.walk(os.path.join(args.out, "cfg-cred")) for n in ns)[:40]}
    try:
        j = json.loads(p.stdout.decode("utf-8", "replace"))
        t2.update({"is_error": j.get("is_error"), "terminal_reason": j.get("terminal_reason"),
                   "result_head": str(j.get("result", ""))[:200] if j.get("is_error") else None,
                   "schema_ok": schema_ok(j.get("structured_output")), "usage": j.get("usage"),
                   "total_cost_usd": j.get("total_cost_usd")})
    except ValueError:
        t2["stdout_head"] = p.stdout.decode("utf-8", "replace")[:500]
    t2["debug"] = debug_lines(os.path.join(args.out, "cfg-cred.debug.log"))
    t2["note"] = "user ~/.claude.json may change from the user's own open sessions; compare with test 2's cfg_files"
    rep["test2"] = t2
    text = json.dumps(rep, ensure_ascii=False, indent=1)
    with open(os.path.join(args.out, "report.json"), "w", encoding="utf-8") as f:
        f.write(text)
    sys.stdout.reconfigure(encoding="utf-8")
    print(text)
    print("Delete the --out folder now; it may hold a copy of the login if the link was replaced.", file=sys.stderr)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("phase", choices=["make-links", "run"])
    ap.add_argument("--out", required=True)
    ap.add_argument("--claude")
    args = ap.parse_args()
    if args.phase == "make-links":
        make_links(args)
    else:
        if not args.claude:
            sys.exit("run needs --claude")
        run(args)


if __name__ == "__main__":
    main()
