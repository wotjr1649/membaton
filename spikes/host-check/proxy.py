"""Logging HTTP proxy for host checks. Logs method and target, and for forwarded requests only the kind of their
Authorization header (none, "Bearer invalid" or other); never a header value or a body."""
import json, socket, sys, threading, time, http.client
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
from urllib.parse import urlsplit
PORT, LOG = int(sys.argv[1]), sys.argv[2]
def log(rec):
    with open(LOG, "a", encoding="utf-8") as f:
        f.write(json.dumps(rec) + "\n")
def pipe(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d:
                break
            b.sendall(d)
    except OSError:
        pass
    finally:
        for s in (a, b):
            try: s.shutdown(socket.SHUT_RDWR)
            except OSError: pass
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_CONNECT(self):
        log({"t": time.time(), "method": "CONNECT", "target": self.path})
        host, port = self.path.rsplit(":", 1)
        try:
            up = socket.create_connection((host, int(port)), timeout=30)
        except OSError:
            self.send_error(502); return
        self.send_response(200, "Connection established"); self.end_headers()
        t = threading.Thread(target=pipe, args=(up, self.connection), daemon=True); t.start()
        pipe(self.connection, up); t.join(5)
    def fwd(self):
        u = urlsplit(self.path)
        a = self.headers.get("Authorization")
        kind = "none" if a is None else ("Bearer invalid" if a.strip() == "Bearer invalid" else "other")
        log({"t": time.time(), "method": self.command, "target": (u.hostname or "") + ":" + str(u.port or 80) + (u.path or "/"), "auth": kind})
        n = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(n) if n else None
        hdr = {k: v for k, v in self.headers.items() if k.lower() not in ("proxy-connection", "connection", "keep-alive")}
        c = http.client.HTTPConnection(u.hostname, u.port or 80, timeout=60)
        c.request(self.command, (u.path or "/") + ("?" + u.query if u.query else ""), body, hdr)
        r = c.getresponse(); data = r.read()
        self.send_response(r.status)
        for k, v in r.getheaders():
            if k.lower() not in ("transfer-encoding", "connection", "content-length"):
                self.send_header(k, v)
        self.send_header("Content-Length", str(len(data))); self.end_headers(); self.wfile.write(data)
    do_GET = do_POST = do_DELETE = fwd
ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
