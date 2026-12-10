"""The evaluation's memory-language verdicts on the product's shared fixture (tests/fixtures/language.json, read only).

  python -B -I spikes/eval/language_check.py [--exe <debug membaton.exe>]

The evaluation judges stored memory rows, so each case is judged on its stored form: decisions are stored through the
product's own `decision add` in a test home (sanitized and redacted by the product); checkpoints, which only the summarizer
stores, are fitted to the product's limits (summarizer::fit) and joined as goal and JSON body. Prints one verdict per case
and exits 1 when any differs from the product's (the fixture's expect, which the product's tests assert).
"""
import argparse, json, os, sys, tempfile, types
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I leaves the script's folder off sys.path
import eval as ev  # noqa: E402


def fit_text(s, mx):
    return s if len(s) <= mx else s[:mx - 1] + "…"


def fit_list(v, items, mx):
    out, left = [], mx
    for s in v[:items]:
        if len(s) <= left:
            left -= len(s)
            out.append(s)
            continue
        if left >= 2:
            out.append(s[:left - 1] + "…")
        break
    return out


def checkpoint_text(c):
    """summarizer::fit's limits (goal 120, changed 5x300, why 200, verified 3x200, open 3x150, next 3x200), then goal and body."""
    body = {"changed": fit_list(c.get("changed", []), 5, 300), "why": fit_text(c.get("why", ""), 200),
            "verified": fit_list(c.get("verified", []), 3, 200), "open": fit_list(c.get("open", []), 3, 150),
            "next": fit_list(c.get("next", []), 3, 200)}
    return fit_text(c.get("goal", ""), 120) + "\n" + json.dumps(body, ensure_ascii=False)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default=str(Path(os.environ.get("CARGO_TARGET_DIR") or ev.REPO / "target") / "debug" / "membaton.exe"))
    exe = Path(ap.parse_args().exe)
    fx = json.loads((ev.REPO / "tests" / "fixtures" / "language.json").read_text(encoding="utf-8"))
    assert fx["locale"][0].split("-")[0] == "ko", "the evaluation's allowed scripts are Korean's"
    run_dir = Path(tempfile.mkdtemp(prefix="langcheck-", dir=ev.LOCAL / "membaton-test"))
    rep = ev.Rep(types.SimpleNamespace(codex_home=""), run_dir, "claude", "codex", 0, "langcheck", 1)
    texts = {}
    try:
        rep.setup(exe)
        assert rep.cli(rep.work, "ensure")["exit"] == 0, "the test daemon did not start"
        for i, c in enumerate(fx["cases"]):
            if "decision" in c:
                r = rep.cli(rep.work, "decision", "add", f"case-{i}", *c["decision"])
                assert r["exit"] == 0, f"decision add failed: {c['name']}"
            else:
                texts[i] = checkpoint_text(c["checkpoint"])
        for m in ev.dbq(rep.mbhome / "membaton.db", {"-"})["memory"]:
            if m["topic_key"].startswith("case-"):
                texts[int(m["topic_key"][5:])] = f"{m['title']}\n{m['body']}"
        ev.sh([rep.mb, "daemon", "stop"], env=rep.env(True), timeout=60)
    finally:
        rep.cleanup()
        ev.rmtree(run_dir)
    bad = 0
    for i, c in enumerate(fx["cases"]):
        got = (ev.violating(texts[i]) or [None])[0]
        bad += got != c["expect"]
        print(f"{'ok  ' if got == c['expect'] else 'DIFF'} {c['name']}: evaluation {got}, product {c['expect']}")
    print(f"{len(fx['cases']) - bad} of {len(fx['cases'])} equal")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
