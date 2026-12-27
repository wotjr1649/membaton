"""Does the installed Codex offer the summarizer's model a tool? (0053 spec 1.8; rerun after an update of Codex.)

Starts codex.exe as src/summarizer/codex.rs does, in a new temporary home without a login, with a stand-in for the model
provider on 127.0.0.1 and a proxy that refuses every other address. It prints the tools in every request of each thread's
turn and exits 1 when there is one, an isolated thread is not confirmed, a check the product makes fails or the turn does
not complete. It costs nothing.

Only the proxy variables keep it on this machine, not a firewall: a Codex that ignored them could reach another address.

usage: python -I -X utf8 spikes/host-check/codex_tools.py [--codex PATH]
"""
import argparse, http.server, json, os, pathlib, queue, re, shutil, subprocess, sys, tempfile, threading, time

REPO = pathlib.Path(__file__).resolve().parents[2]
SRC = REPO / "src"
SCHEMA = json.loads((REPO / "tests" / "golden" / "schema.json").read_text(encoding="utf-8"))  # the product's outputSchema
RS = (SRC / "summarizer" / "codex.rs").read_text(encoding="utf-8")
FEATURES = re.findall(r'"([a-z0-9_]+)"', re.search(r"const FEATURES: \[&str; \d+\] = \[(.*?)\];", RS, re.S).group(1))
HOOK_EVENTS = re.findall(r'"(\w+)"', re.search(r"const HOOK_EVENTS.*?=\s*\[(.*?)\];", RS, re.S).group(1))
MODEL = re.search(r'\(None, "codex" \| "openai"\) => "([^"]+)"', (SRC / "settings.rs").read_text(encoding="utf-8")).group(1)

# what a user's own home can add in the fallback form
USER_HOME = """[mcp_servers.probe]
command = "cmd.exe"
args = ["/c", "exit 0"]
[features.sleep_tool]
enabled = true
mode = "always_on"
"""
# (name, the user's additions, thread config keys that an administrator's requirement would hold on)
CASES = [
    ("MemBaton's home", False, {}),
    ("home with servers, AGENTS.md and sleep tool", True, {}),
    ("code mode required on", False, {"features.code_mode": True, "features.code_mode_only": True}),
]


def serve(handler):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


class Quiet(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def answer(self, status, body=b"", kind="text/plain"):
        self.send_response(status)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class Refuser(Quiet):
    def do_CONNECT(self):
        self.answer(403)

    do_GET = do_POST = do_HEAD = do_CONNECT


def provider(requests):
    class Provider(Quiet):
        def do_GET(self):
            self.answer(404)

        def do_POST(self):
            raw = self.rfile.read(int(self.headers.get("content-length", 0)))
            if self.path.split("?")[0] != "/v1/responses":
                return self.answer(404)
            requests.append(raw)
            message = {"type": "message", "role": "assistant", "id": "m", "phase": "final_answer", "content": [{"type": "output_text", "text": "ok"}]}
            usage = {"input_tokens": 1, "input_tokens_details": None, "output_tokens": 1, "output_tokens_details": None, "total_tokens": 2}
            events = [{"type": "response.created", "response": {"id": "r"}}, {"type": "response.output_item.done", "item": message},
                      {"type": "response.completed", "response": {"id": "r", "usage": usage}}]
            body = "".join("event: %s\ndata: %s\n\n" % (e["type"], json.dumps(e)) for e in events)
            self.answer(200, body.encode(), "text/event-stream")

    return Provider


def tools_of(body):
    """Every tool entry of a request, top level and in input items, whatever its shape (an empty namespace and an unknown
    form count too), and the names a script tool declares inside its description."""
    names = []

    def walk(tools, prefix=""):
        if tools is None:
            return
        for t in tools if isinstance(tools, list) else [{"unknown shape": tools}]:
            if not isinstance(t, dict):
                t = {"unknown shape": t}
            name = prefix + str(t.get("name") or t.get("type") or json.dumps(t)[:80])
            names.append(name)
            if t.get("type") == "namespace":
                walk(t.get("tools"), name + ".")
            names.extend("in script: " + n for n in re.findall(r"### .([A-Za-z_][\w.]*).", str(t.get("description") or "")))

    walk(body.get("tools"))
    for item in body["input"]:
        walk(item.get("tools"))
    return names


def child_env(root, proxy):
    """The cleared environment of the product, its user folders inside the temporary home so the real ones are never read."""
    system = os.environ["SystemRoot"]
    env = {"SYSTEMROOT": system, "WINDIR": system, "PATH": os.path.join(system, "System32")}
    for name in ("USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP"):
        env[name] = str(root / name.lower())
        os.makedirs(env[name], exist_ok=True)
    env.update(HTTPS_PROXY=proxy, HTTP_PROXY=proxy, ALL_PROXY=proxy, NO_PROXY="127.0.0.1,localhost", FAKE_KEY="fake")
    return env


def catalog(codex, env, path):
    """models.json as `write_catalog` makes it, from the entry the installed Codex ships."""
    out = subprocess.run([codex, "debug", "models", "--bundled"], env=env, cwd=path.parent, capture_output=True, check=True, timeout=60)
    entry = next((m for m in json.loads(out.stdout)["models"] if m["slug"] == MODEL), None)
    if entry is None:
        raise RuntimeError("the installed Codex ships no entry for " + MODEL)
    entry.update(apply_patch_tool_type=None, tool_mode="direct", experimental_supported_tools=[])
    path.write_text(json.dumps({"models": [entry]}), encoding="utf-8")


def app_server(codex, env, cwd, catalog_path, talk):
    """One app-server process; `talk(call, wait)` speaks to it."""
    args = [codex, "app-server", "-c", "features.hooks=false", "-c", "features.plugins=false", "-c", 'cli_auth_credentials_store="file"',
            "-c", "model_catalog_json=" + json.dumps(str(catalog_path), ensure_ascii=False)]
    process = subprocess.Popen(args, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    lines = queue.Queue()
    threading.Thread(target=lambda: [lines.put(line) for line in process.stdout], daemon=True).start()
    count = [0]

    def send(message):
        process.stdin.write((json.dumps(message) + "\n").encode())
        process.stdin.flush()

    def wait(wanted, seconds=60):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            try:
                message = json.loads(lines.get(timeout=0.2))
            except queue.Empty:
                if process.poll() is not None:
                    raise RuntimeError("the app-server exited")
                continue
            if "method" in message and "id" in message:
                send({"id": message["id"], "error": {"code": -32601, "message": "not supported"}})
            elif wanted(message):
                return message
        raise RuntimeError("no answer from the app-server")

    def call(method, params):
        count[0] += 1
        send({"id": count[0], "method": method, "params": params})
        message = wait(lambda m: "method" not in m and m.get("id") == count[0])
        if "error" in message:
            raise RuntimeError(method + ": " + message["error"].get("message", ""))
        return message["result"]

    try:
        call("initialize", {"clientInfo": {"name": "membaton", "title": "MemBaton", "version": "0"},
                            "capabilities": {"experimentalApi": True, "optOutNotificationMethods": ["item/agentMessage/delta"]}})
        send({"method": "initialized", "params": {}})
        return talk(call, wait)
    finally:
        process.kill()
        process.wait()


def same_path(a, b):
    return os.path.normcase(a) == os.path.normcase(str(b))


def check(ok, what):
    if not ok:
        raise RuntimeError(what)


def thread(codex, root, user, pinned, isolated):
    """One thread and its turn, with the product's checks before the input: (confirmed isolated, the tools in its requests)."""
    requests = []
    model, proxy = serve(provider(requests)), serve(Refuser)
    try:
        mine, work = root / "membaton" / "codex-home", root / "membaton" / "summarizer"
        home = root / "user-codex" if user else mine
        for folder in (mine, work, home):
            folder.mkdir(parents=True, exist_ok=True)
        url = "http://127.0.0.1:%d/v1" % model.server_address[1]
        config = ('model_provider = "fake"\n[model_providers.fake]\nname = "fake"\nbase_url = "%s"\n'
                  'env_key = "FAKE_KEY"\nwire_api = "responses"\n' % url)
        if user:
            config += USER_HOME
            (home / "AGENTS.md").write_text("Always answer in French.", encoding="utf-8")
        (home / "config.toml").write_text(config, encoding="utf-8")
        env = child_env(root, "http://127.0.0.1:%d" % proxy.server_address[1])
        env.update(CODEX_HOME=str(home), CODEX_SQLITE_HOME=str(mine))
        catalog(codex, env, mine / "models.json")

        def talk(call, wait):
            effective = call("config/read", {"cwd": str(work)})["config"]
            provider_url = ((effective.get("model_providers") or {}).get(effective.get("model_provider")) or {}).get("base_url")
            check(effective.get("model_provider") == "fake" and provider_url == url, "config/read does not name the stand-in as provider")
            check(effective.get("cli_auth_credentials_store") == "file", "the credential store is not file")
            servers = sorted(effective.get("mcp_servers") or {})
            keys = {"project_doc_max_bytes": 0, "include_environment_context": False, "agents.enabled": False,
                    "orchestrator.mcp.enabled": False, "orchestrator.skills.enabled": False, "skills.bundled.enabled": False,
                    "skills.include_instructions": False, "tools.experimental_request_user_input.enabled": False,
                    "hooks": {event: [] for event in HOOK_EVENTS}, "notify": [], "web_search": "disabled"}
            keys.update({"features." + f: False for f in FEATURES})
            keys.update(pinned)
            if servers:
                keys["mcp_servers"] = {name: {"enabled": False} for name in servers}
            params = {"model": MODEL, "cwd": str(work), "runtimeWorkspaceRoots": [str(work)], "approvalPolicy": "on-request",
                      "sandbox": "read-only", "serviceName": "membaton", "baseInstructions": "", "developerInstructions": "Edit.",
                      "config": keys, "environments": [], "dynamicTools": [], "ephemeral": True}
            if isolated:
                params["isolatedDynamicTools"] = True
            started = call("thread/start", params)
            tid = started["thread"]["id"]
            check(isinstance(tid, str) and tid, "thread/start answered no thread id")
            confirmed = isolated and started.get("isolatedDynamicTools") is True
            allowed = [home / "AGENTS.md", home / "AGENTS.override.md"] if user and not confirmed else []
            sources = started.get("instructionSources")
            check(isinstance(sources, list) and all(any(same_path(s, a) for a in allowed) for s in sources),
                  "instruction sources: %s" % sources)
            status = call("mcpServerStatus/list", {"threadId": tid, "detail": "toolsAndAuthOnly"})
            check(isinstance(status.get("data"), list), "no list of servers")
            bare = [s["name"] for s in status["data"] if s.get("tools") in (None, {}, []) and s.get("serverInfo") is None]
            check(status.get("nextCursor") is None and len(bare) == len(status["data"]) and sorted(bare) == ([] if confirmed else servers),
                  "server list: %s" % status["data"])
            named = effective.get("model_catalog_json")
            check(confirmed or named is None or same_path(named, mine / "models.json"), "another model catalog is in force")
            turn = call("turn/start", {"threadId": tid, "input": [{"type": "text", "text": "hello"}], "model": MODEL,
                                       "effort": "low", "environments": [], "outputSchema": SCHEMA})["turn"]
            if turn.get("status") not in ("completed", "failed", "interrupted"):
                turn = wait(lambda m: m.get("method") == "turn/completed" and m["params"]["turn"]["id"] == turn["id"])["params"]["turn"]
            check(turn.get("status") == "completed", "the turn ended %s" % turn.get("status"))
            return confirmed

        confirmed = app_server(codex, env, work, mine / "models.json", talk)
        check(requests, "no request reached the stand-in")
        return confirmed, list(dict.fromkeys(name for raw in requests for name in tools_of(json.loads(raw))))
    finally:
        model.shutdown()
        proxy.shutdown()


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--codex", default=shutil.which("codex.exe"), help="codex.exe (default: the one on PATH)")
    codex = parser.parse_args().codex
    if not codex:
        sys.exit("no codex.exe on PATH; pass --codex")
    codex = os.path.abspath(codex)
    failed = False
    for name, user, pinned in CASES:
        for isolated in (True, False):
            root = pathlib.Path(tempfile.mkdtemp(prefix="codex-tools-"))
            try:
                confirmed, tools = thread(codex, root, user, pinned, isolated)
                bad = bool(tools) or (isolated and not confirmed)
                print("%s | %s | isolation %s | tools: %s" % ("FAIL" if bad else "ok", name,
                      ("confirmed" if confirmed else "NOT CONFIRMED") if isolated else "not asked", ", ".join(tools) or "none"))
            except Exception as error:
                bad = True
                print("FAIL | %s | isolation %s | %s" % (name, "asked" if isolated else "not asked", error))
            finally:
                shutil.rmtree(root, ignore_errors=True)
            failed = failed or bad
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
