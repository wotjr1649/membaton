"""Plan check S1d: one Anthropic and one OpenAI summarizer request through curl.exe, as spec section 16 sends them.

Keys come from a test .env and reach curl only on its stdin as a curl config (`-q --config -`), never on a command
line or in a file. Requests: a wrong key on each API (expect 401, free), a missing model (expect 404, free), Anthropic
with effort low (anthropic-version 2026-10-21, then 2023-06-01 if that version is refused), Anthropic with effort none
(effort low plus thinking disabled), OpenAI with reasoning.effort none, minimal and low (the lowest one accepted is
reported). Each answered request costs well under a cent. Prints a JSON report (status, time, usage, whether the
answer fits the schema, error type and message) and saves it as report.json in --out. Never prints a key.
  python -I spikes/summarizer/api_check.py --env <test .env> --out <new empty folder>
      [--anthropic-model claude-haiku-5-5] [--openai-model gpt-6-luna] [--only anthropic|openai]
"""
import argparse, json, os, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from s1common import SCHEMA, INSTRUCTIONS, SAMPLE, read_env, redactor, schema_ok

CURL = os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32", "curl.exe")


def q(s):
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def call(url, headers, body):
    cfg = [f"url = {q(url)}", 'request = "POST"', 'header = "content-type: application/json"']
    cfg += [f"header = {q(h)}" for h in headers]
    cfg += [f"data-binary = {q(json.dumps(body, ensure_ascii=False))}", 'write-out = "\\n%{http_code}"']
    t0 = time.time()
    p = subprocess.run([CURL, "-q", "--silent", "--show-error", "--max-time", "120", "--config", "-"],
                       input=("\n".join(cfg) + "\n").encode("utf-8"), capture_output=True, timeout=150)
    ms = int((time.time() - t0) * 1000)
    out = p.stdout.decode("utf-8", "replace")
    body_text, _, status = out.rpartition("\n")
    return {"curl_exit": p.returncode, "status": status.strip(), "ms": ms, "stderr": p.stderr.decode("utf-8", "replace")[:300]}, body_text


def anthropic(key, model, effort, version):
    body = {"model": model, "max_tokens": 4000, "system": INSTRUCTIONS,
            "messages": [{"role": "user", "content": SAMPLE}],
            "output_config": {"format": {"type": "json_schema", "schema": SCHEMA}, "effort": "low"}}
    if effort == "none":
        body["thinking"] = {"type": "disabled"}
    r, text = call("https://api.anthropic.com/v1/messages", [f"x-api-key: {key}", f"anthropic-version: {version}"], body)
    r.update({"api": "anthropic", "model": model, "effort": effort, "anthropic_version": version})
    try:
        j = json.loads(text)
    except ValueError:
        r["body_head"] = text[:500]
        return r
    if "error" in j:
        r["error"] = j["error"]
    else:
        texts = [c.get("text", "") for c in j.get("content", []) if c.get("type") == "text"]
        try:
            ans = json.loads("".join(texts))
        except ValueError:
            ans = None
        r.update({"stop_reason": j.get("stop_reason"), "content_types": [c.get("type") for c in j.get("content", [])],
                  "usage": j.get("usage"), "schema_ok": schema_ok(ans), "answer": ans})
    return r


def openai(key, model, effort):
    body = {"model": model, "instructions": INSTRUCTIONS, "input": SAMPLE, "reasoning": {"effort": effort},
            "text": {"format": {"type": "json_schema", "name": "handoff_edit", "schema": SCHEMA, "strict": True}},
            "max_output_tokens": 4000, "store": False}
    r, text = call("https://api.openai.com/v1/responses", [f"Authorization: Bearer {key}"], body)
    r.update({"api": "openai", "model": model, "effort": effort})
    try:
        j = json.loads(text)
    except ValueError:
        r["body_head"] = text[:500]
        return r
    if j.get("error"):
        r["error"] = j["error"]
    else:
        texts = [c.get("text", "") for o in j.get("output", []) if o.get("type") == "message"
                 for c in o.get("content", []) if c.get("type") == "output_text"]
        try:
            ans = json.loads("".join(texts))
        except ValueError:
            ans = None
        r.update({"response_status": j.get("status"), "output_types": [o.get("type") for o in j.get("output", [])],
                  "usage": j.get("usage"), "schema_ok": schema_ok(ans), "answer": ans})
    return r


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--env", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--anthropic-model", default="claude-haiku-5-5")
    ap.add_argument("--openai-model", default="gpt-6-luna")
    ap.add_argument("--only", choices=["anthropic", "openai"])
    args = ap.parse_args()
    if os.path.exists(args.out) and os.listdir(args.out):
        sys.exit("--out must be a new or empty folder")
    os.makedirs(args.out, exist_ok=True)
    keys = read_env(args.env)
    red = redactor(keys)
    runs = []
    ak, ok = keys.get("ANTHROPIC_API_KEY"), keys.get("OPENAI_API_KEY")
    if args.only != "openai":
        if not ak:
            runs.append({"api": "anthropic", "skipped": "ANTHROPIC_API_KEY not set"})
        else:
            runs.append(anthropic("sk-ant-invalid-key-for-test", args.anthropic_model, "low", "2026-10-21") | {"case": "wrong key"})
            runs.append(anthropic(ak, "claude-no-such-model-0", "low", "2026-10-21") | {"case": "missing model"})
            low = anthropic(ak, args.anthropic_model, "low", "2026-10-21") | {"case": "effort low"}
            runs.append(low)
            version = "2026-10-21"
            if low["status"] == "400":
                version = "2023-06-01"
                runs.append(anthropic(ak, args.anthropic_model, "low", version) | {"case": "effort low, older version"})
            runs.append(anthropic(ak, args.anthropic_model, "none", version) | {"case": "effort none"})
    if args.only != "anthropic":
        if not ok:
            runs.append({"api": "openai", "skipped": "OPENAI_API_KEY not set"})
        else:
            runs.append(openai("sk-invalid-key-for-test", args.openai_model, "low") | {"case": "wrong key"})
            runs.append(openai(ok, "no-such-model-0", "low") | {"case": "missing model"})
            for e in ("none", "minimal", "low"):
                runs.append(openai(ok, args.openai_model, e) | {"case": f"effort {e}"})
    text = red(json.dumps({"curl": CURL, "runs": runs}, ensure_ascii=False, indent=1))
    with open(os.path.join(args.out, "report.json"), "w", encoding="utf-8") as f:
        f.write(text)
    sys.stdout.reconfigure(encoding="utf-8")
    print(text)


if __name__ == "__main__":
    main()
