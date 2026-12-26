"""0011 H11: a local stand-in for the Anthropic Messages API (MEMBATON_TEST_SUMMARIZER_URL, debug builds only).
Every POST gets an end_turn answer whose text is a fixed synthetic summary; the goal carries a call counter so each
answer differs. Logs only the call count and the request path (no request body)."""
import json, re, sys
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler

PORT, LOG = int(sys.argv[1]), sys.argv[2]
calls = [0]

class H(BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
        calls[0] += 1
        # the turns stay on the work that the input shows; a number on no line beside another goal would begin one
        shown = re.search(r"Handoff document of work (\d+):", json.dumps(request.get("messages")))
        answer = {"work": int(shown[1]) if shown else -1, "_rules": [], "skip": False, "goal": f"H11 synthetic handoff {calls[0]}", "goal_done": False,
                  "add": {"changed": ["synthetic change"], "agreed": [], "tried": [], "open": [], "next": ["synthetic next step"]},
                  "remove": [], "items": [], "conflicts": []}
        # the check call asks for `changes` by its schema
        if "changes" in request["output_config"]["format"]["schema"]["properties"]:
            answer = {"changes": []}
        body = json.dumps({"type": "message", "content": [{"type": "text", "text": json.dumps(answer)}], "stop_reason": "end_turn",
                           "usage": {"input_tokens": 100, "output_tokens": 50}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        with open(LOG, "a", encoding="utf-8") as f:
            f.write(json.dumps({"call": calls[0], "path": self.path}) + "\n")

    def log_message(self, *a):
        pass

ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
