"""The evaluation's memory-language verdicts on the product's shared fixture (tests/fixtures/language.json, read only).

  python -B -I spikes/eval/language_check.py [--exe <debug membaton.exe>]

The evaluation judges stored memory rows, so each case is judged on its stored form: decisions are stored through the
product's own `decision add` in a test home (sanitized and redacted by the product); summarizer answers, which only the summarizer
writes, are fitted to the document's limits (summarizer::fit) and joined as goal and items. Prints one verdict per case
and exits 1 when any differs from the product's (the fixture's expect, which the product's tests assert).
"""
import argparse, json, os, sys, tempfile, types
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I leaves the script's folder off sys.path
import eval as ev  # noqa: E402


def fit_text(s, mx):
    return s if len(s) <= mx else s[:mx - 1] + "…"


# the section limits of src/handoff.rs (an item's characters), as summarizer::fit cuts a summarizer answer
GOAL = 120
SECTIONS = {"changed": 400, "agreed": 600, "tried": 300, "open": 240, "next": 300}


def checkpoint_text(c):
    """The fixture keeps the fields of the retired checkpoint: why is one `agreed` item and verified are the `tried` items. The answer is
    fitted as summarizer::fit does (the goal to 120, each item to its section's characters, ending in an ellipsis), then goal and items joined."""
    items = {"changed": c.get("changed", []), "agreed": [c["why"]] if c.get("why") else [], "tried": c.get("verified", []),
             "open": c.get("open", []), "next": c.get("next", [])}
    parts = [fit_text(c.get("goal", ""), GOAL)]
    for sec, mx in SECTIONS.items():
        parts += [fit_text(s, mx) for s in items[sec]]
    return "\n".join(parts)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default=str(Path(os.environ.get("CARGO_TARGET_DIR") or ev.REPO / "target") / "debug" / "membaton.exe"))
    exe = Path(ap.parse_args().exe)
    fx = json.loads((ev.REPO / "tests" / "fixtures" / "language.json").read_text(encoding="utf-8"))
    assert fx["locale"][0].split("-")[0] == "ko", "the evaluation's allowed scripts are Korean's"
    run_dir = Path(tempfile.mkdtemp(prefix="langcheck-", dir=ev.LOCAL / "membaton-test"))
    rep = ev.Rep(types.SimpleNamespace(codex_home="", codex_model="none", codex_effort="none", claude_model="none", claude_effort="none"), run_dir, "claude", "codex", 0, "langcheck", 1)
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
        ev.sh([rep.mb, "daemon", "stop"], env=rep.cli_env(), timeout=60)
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
