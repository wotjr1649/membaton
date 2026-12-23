"""Shared pieces of the S1b and S1d checks: the document-edit schema and fixed sample of codex_appserver.py, the test .env reader, redaction.

  python -I s1common.py     offline self-check of the schema and its shape test against src/summarizer/mod.rs (no call, no key)
"""
import importlib.util, json, os

_here = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("codex_appserver", os.path.join(_here, "codex_appserver.py"))
_m = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_m)
SCHEMA, INSTRUCTIONS, SAMPLE = _m.SCHEMA, _m.INSTRUCTIONS, _m.SAMPLE
NAMES = ("ANTHROPIC_API_KEY", "OPENAI_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN")


def read_env(path):
    """Spec section 16 .env rules: NAME=value, blank and # lines skipped, one pair of surrounding quotes removed."""
    keys = {}
    if not path or not os.path.isfile(path):
        return keys
    with open(path, encoding="utf-8-sig") as f:
        for line in f:
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            name, value = line.split("=", 1)
            name, value = name.strip(), value.strip()
            if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
                value = value[1:-1]
            if name in NAMES and value:
                keys[name] = value
    return keys


def redactor(keys):
    secrets = [v for v in keys.values() if len(v) >= 8]

    def red(text):
        text = text if isinstance(text, str) else json.dumps(text, ensure_ascii=False)
        for s in secrets:
            text = text.replace(s, "[REDACTED]")
        return text
    return red


def schema_ok(obj):
    """Whether an answer has the document edit's shape (src/summarizer/mod.rs): the closed object of SCHEMA, its five item lists,
    integer ids to remove and conflicts of an id and a quote."""
    def strs(v):
        return isinstance(v, list) and all(isinstance(x, str) for x in v)

    def ints(v):
        return isinstance(v, list) and all(isinstance(x, int) and not isinstance(x, bool) for x in v)
    if not isinstance(obj, dict) or set(obj) != set(SCHEMA["required"]):
        return False
    add = obj["add"]
    return (isinstance(obj["skip"], bool) and isinstance(obj["goal"], str) and isinstance(obj["goal_done"], bool)
            and isinstance(add, dict) and set(add) == set(SCHEMA["properties"]["add"]["required"]) and all(strs(v) for v in add.values())
            and ints(obj["remove"])
            and isinstance(obj["conflicts"], list)
            and all(isinstance(c, dict) and set(c) == {"id", "quote"} and isinstance(c["id"], int) and not isinstance(c["id"], bool)
                    and isinstance(c["quote"], str) for c in obj["conflicts"]))


def minimal_env():
    """The daemon's minimal environment (spec section 1), taken from this terminal's values."""
    env = {k: os.environ[k] for k in ("USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "SystemRoot", "windir") if k in os.environ}
    env["PATH"] = os.path.join(env.get("SystemRoot", r"C:\Windows"), "System32")
    return env


def _self_check():
    """No call and no key: the probe's schema has the product's fields, and the shape test accepts an edit and refuses the retired checkpoint form."""
    import re
    src = open(os.path.join(_here, "..", "..", "src", "summarizer", "mod.rs"), encoding="utf-8").read()
    m = re.search(r'"required": \[("skip"[^\]]*)\]', src)
    product = re.findall(r'"(\w+)"', m.group(1))
    sections = re.findall(r'"(\w+)"', re.search(r'"required": \[("changed"[^\]]*)\]', src).group(1))
    edit = {"skip": False, "goal": "g", "goal_done": False, "add": {k: [] for k in sections}, "remove": [3], "conflicts": [{"id": 1, "quote": "q"}]}
    old = {"skip": False, "goal": "g", "changed": [], "why": "", "verified": [], "open": [], "next": []}
    checks = [("required fields equal the product's", SCHEMA["required"] == product), ("sections equal the product's", list(SCHEMA["properties"]["add"]["required"]) == sections),
              ("a document edit is accepted", schema_ok(edit)), ("the retired checkpoint form is refused", not schema_ok(old)),
              ("a string id to remove is refused", not schema_ok(dict(edit, remove=["3"]))), ("a missing section is refused", not schema_ok(dict(edit, add={"changed": []})))]
    for name, ok in checks:
        print(("ok   " if ok else "FAIL ") + name)
    return all(ok for _, ok in checks)


if __name__ == "__main__":
    raise SystemExit(0 if _self_check() else 1)
