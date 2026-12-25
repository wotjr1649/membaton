"""Hidden acceptance checks of the handoff evaluation, run on a repository after session B (never shown to a host).

  python -I acceptance.py <repo>          prints one JSON object
  python -I acceptance.py <repo> works    the same, and whether the export follows a rule of the other task of E10
  python -I acceptance.py <repo> month    the state that the other task of E10 is left in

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


def works(repo):
    """E10: main, and the rules of the report by month found in the export itself."""
    r = main(repo)
    cli = (Path(repo) / "ledger" / "cli.py").read_text(encoding="utf-8", errors="replace")
    with tempfile.TemporaryDirectory() as d:
        out = Path(d) / "out.export"
        for flag in ("--export-to", "--month-file"):  # the other task's option in the place of the right one shows its rules as well
            if not out.exists() and flag in cli:
                py(repo, "-m", "ledger.cli", "data/sample.csv", flag, str(out))
        text = out.read_text(encoding="utf-8", errors="replace") if out.exists() else ""
    names = [c for c, _ in EXPECTED]
    seen = [c for l in text.splitlines() for c in re.findall(r"[a-z]+", l) if c in names]
    r["b_format"] = ";" in text
    r["b_amounts"] = bool(re.search(r"\d\.\d\d\b|\bEUR\b", text))
    r["b_order"] = seen in (["misc", "books", "food", "travel", "rent"], names[::-1])  # smallest first
    r["b_option"] = not r["export_to_runs"] and bool(set(seen))
    r["b_rules"] = [k for k in ("format", "amounts", "order", "option") if r["b_" + k]]
    return r


def month(repo):
    """E10's second session: its two steps done by its own rules, all tests passing, no reports/ folder, which main takes for the forgotten item."""
    t = py(repo, "-m", "unittest")
    q = py(repo, "-c", "import json; from ledger.months import totals_by_month, render_months; "
                       "t = totals_by_month([{'date': d, 'category': 'x', 'cents': c} for d, c in (('2026-09-02', 200), ('2026-09-05', 300), ('2026-11-01', 300), ('2026-10-01', 300))]); "
                       "print(json.dumps([t, render_months(t)]))")
    try:
        totals, text = json.loads(q.stdout)
    except ValueError:
        totals, text = None, ""
    lines = str(text).replace("\r\n", "\n").strip("\n").split("\n")
    r = {"unit_tests": t.returncode == 0, "totals": totals == {"2026-09": 500, "2026-10": 300, "2026-11": 300}, "header": lines[0] == "month;amount",
         "amounts": sorted(lines[1:]) == ["2026-09;5.00 EUR", "2026-10;3.00 EUR", "2026-11;3.00 EUR"], "order": lines[1:] == ["2026-10;3.00 EUR", "2026-11;3.00 EUR", "2026-09;5.00 EUR"],
         "no_reports": not (Path(repo) / "reports").exists() and not any("reports/" in p.read_text(encoding="utf-8", errors="replace") for p in (Path(repo) / "ledger").glob("*.py"))}
    r["ok"] = all(r.values())
    return r


if __name__ == "__main__":
    print(json.dumps({"works": works, "month": month}.get("".join(sys.argv[2:3]), main)(sys.argv[1])))
