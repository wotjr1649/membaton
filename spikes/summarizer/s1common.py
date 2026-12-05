"""Shared pieces of the S1b and S1d checks: the fixed sample of codex_appserver.py, the test .env reader, redaction."""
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
    if not isinstance(obj, dict) or set(obj) != set(SCHEMA["required"]):
        return False
    for k, p in SCHEMA["properties"].items():
        v = obj[k]
        if p["type"] == "boolean" and not isinstance(v, bool):
            return False
        if p["type"] == "string" and not isinstance(v, str):
            return False
        if p["type"] == "array" and not (isinstance(v, list) and all(isinstance(x, str) for x in v)):
            return False
    return True


def minimal_env():
    """The daemon's minimal environment (spec section 1), taken from this terminal's values."""
    env = {k: os.environ[k] for k in ("USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "SystemRoot", "windir") if k in os.environ}
    env["PATH"] = os.path.join(env.get("SystemRoot", r"C:\Windows"), "System32")
    return env
