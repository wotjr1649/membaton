"""0003 D0 H4: held connections and the SO_EXCLUSIVEADDRUSE bind on a loopback port (as src/port.rs binds).

  bind_probe.py hold <port> <seconds> <out.jsonl>  open a keep-alive connection, send GET /health and hold it; record whether
                                                   and when the server closes it (a server-side close leaves TIME_WAIT on <port>)
  bind_probe.py bind <port> <seconds> <out.jsonl>  try an exclusive bind of 127.0.0.1:<port> every 50 ms (each socket closed at
                                                   once) until one succeeds or <seconds> pass; record the first success and the
                                                   Winsock error codes seen (first and last time, count)
"""
import json, socket, sys, time


def rec(path, obj):
    with open(path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj) + "\n")


def hold(port, secs, out):
    s = socket.create_connection(("127.0.0.1", port), timeout=5)
    s.sendall(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n")
    first = s.recv(65536)
    rec(out, {"t": time.time(), "mode": "hold", "local_port": s.getsockname()[1], "status": first.split(b"\r\n", 1)[0].decode("latin-1")})
    s.settimeout(0.5)
    end, closed, err = time.time() + secs, None, None
    while time.time() < end and closed is None:
        try:
            if not s.recv(65536):
                closed = time.time()
        except socket.timeout:
            pass
        except OSError as e:
            closed, err = time.time(), getattr(e, "winerror", None) or e.errno
    rec(out, {"t": time.time(), "mode": "hold", "server_closed_at": closed, "error": err})
    s.close()


def bind(port, secs, out):
    t0, codes, ok, n = time.time(), {}, None, 0
    while ok is None and time.time() - t0 < secs:
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            s.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            s.bind(("127.0.0.1", port))
            s.listen()
            ok = time.time()
        except OSError as e:
            c = str(getattr(e, "winerror", None) or e.errno)
            now = time.time()
            first, _, cnt = codes.get(c, (now, now, 0))
            codes[c] = (first, now, cnt + 1)
        finally:
            s.close()
        n += 1
        if ok is None:
            time.sleep(0.05)
    rec(out, {"mode": "bind", "t0": t0, "ok_at": ok, "attempts": n, "codes": {k: {"first": v[0], "last": v[1], "count": v[2]} for k, v in codes.items()}})


if __name__ == "__main__":
    mode, port, secs, out = sys.argv[1], int(sys.argv[2]), float(sys.argv[3]), sys.argv[4]
    (hold if mode == "hold" else bind)(port, secs, out)
