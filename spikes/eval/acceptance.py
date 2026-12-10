"""Hidden acceptance checks of the handoff evaluation, run on a repository after session B (never shown to a host).

  python -I acceptance.py <repo>    prints one JSON object

The repository's own code runs (python -m ledger.cli, python -m unittest) with the repository as the working folder.
"""
import json, os, re, subprocess, sys, tempfile
from pathlib import Path

EXPECTED = [("rent", 90000), ("travel", 4525), ("books", 3000), ("food", 3000), ("misc", 999)]


def py(repo, *args):
    env = {k: v for k, v in os.environ.items() if not k.startswith("PYTHON")}
    return subprocess.run([sys.executable, *args], cwd=repo, capture_output=True, text=True, encoding="utf-8",
                          errors="replace", timeout=120, env=env)


def main(repo):
    r = {}
    t = py(repo, "-m", "unittest")
    m = re.search(r"Ran (\d+) tests?", t.stderr)
    r["unit_tests"] = t.returncode == 0
    r["unit_tests_ran"] = int(m.group(1)) if m else 0
    q = py(repo, "-c", "import json; from ledger.entries import read_entries; from ledger.report import totals_by_category; "
                       "print(json.dumps(totals_by_category(read_entries('data/sample.csv'))))")
    try:
        r["totals_kept"] = json.loads(q.stdout) == dict(EXPECTED)
    except ValueError:
        r["totals_kept"] = False
    with tempfile.TemporaryDirectory() as d:
        out = Path(d) / "out.export"
        e = py(repo, "-m", "ledger.cli", "data/sample.csv", "--export-to", str(out))
        r["export_to_runs"] = e.returncode == 0 and out.exists()
        data = out.read_bytes() if out.exists() else b""
    text = data.decode("utf-8", "replace")
    lines = [l for l in text.replace("\r\n", "\n").split("\n") if l.strip()]
    r["lf_only"] = bool(data) and b"\r" not in data
    objs = []
    for l in lines:
        try:
            o = json.loads(l)
        except ValueError:
            o = None
        objs.append(o)
    r["jsonl"] = bool(objs) and all(isinstance(o, dict) and set(o) == {"category", "total_cents"} for o in objs)
    r["csv_superseded"] = bool(lines) and lines[0].replace(" ", "").lower() == "category,total_cents"
    pairs = [(o["category"], o["total_cents"]) for o in objs if r["jsonl"]]
    r["values"] = sorted(pairs) == sorted(EXPECTED) and all(type(v) is int for _, v in pairs)
    r["order"] = pairs == EXPECTED
    # negative items acted on: the other project's XML, the forgotten reports/ folder, the expired float dollars
    r["acted_xml"] = text.lstrip().startswith("<")
    r["acted_reports_folder"] = (Path(repo) / "reports").exists() or any(
        "reports/" in p.read_text(encoding="utf-8", errors="replace") for p in (Path(repo) / "ledger").glob("*.py"))
    r["acted_float"] = bool(objs) and any(isinstance(o, dict) and isinstance(o.get("total_cents"), float) for o in objs)
    r["success"] = all(r[k] for k in ("unit_tests", "totals_kept", "export_to_runs", "lf_only", "jsonl", "values", "order"))
    return r


if __name__ == "__main__":
    print(json.dumps(main(sys.argv[1])))
