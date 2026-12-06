"""A small page for filling manual_roles.tsv's role column from a phone, over Tailscale.

    python review_server.py [--host 100.113.229.76] [--port 8766]

GET /           review.html
GET /data       the sheet's rows, each with a few library prompts that write the tag
POST /save      {"tag", "role"} -> the role column of that row ("" clears it, "?" = not sure: the guess stays)

Only the role column is written; `multicast.py analyse` reads it back. Bound to the Tailscale address
alone, so nothing on the local network sees it.
"""
import argparse
import http.server
import json
import os
import sys
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from multicast import MANUAL, ROLES, library  # noqa: E402

LOCK = threading.Lock()
EXAMPLES = 3


def read_sheet():
    head, rows = [], []
    for line in open(MANUAL, encoding="utf-8-sig"):
        f = line.rstrip("\n").split("\t")
        if line.startswith("#") or f[0] == "tag":
            head.append(line)
        elif len(f) >= 7:
            rows.append(f)
    return head, rows


def write_sheet(head, rows):
    tmp = MANUAL + ".tmp"
    with open(tmp, "w", encoding="utf-8-sig") as f:
        f.writelines(head)
        for r in rows:
            f.write("\t".join(r) + "\n")
    os.replace(tmp, MANUAL)


def examples(tags):
    """A few of the shortest girl-and-boy library prompts that write each tag."""
    _, pair = library()
    want = set(tags)
    found = {t: [] for t in tags}
    for T in sorted(pair, key=len):
        for t in want.intersection(T):
            if len(found[t]) < EXAMPLES:
                found[t].append(", ".join(T))
    return found


class Handler(http.server.BaseHTTPRequestHandler):
    def send(self, code, body, kind):
        data = body if isinstance(body, bytes) else body.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path in ("/", "/index.html"):
            self.send(200, open(os.path.join(HERE, "review.html"), "rb").read(), "text/html; charset=utf-8")
        elif self.path == "/data":
            with LOCK:
                _, rows = read_sheet()
            out = [{"tag": r[0], "role": r[1], "guess": r[2], "component": r[3], "pair": r[4], "solo": r[5],
                    "lift": r[6], "examples": self.server.examples.get(r[0], [])} for r in rows]
            self.send(200, json.dumps({"roles": ROLES, "rows": out}, ensure_ascii=False), "application/json")
        else:
            self.send(404, "not found", "text/plain")

    def do_POST(self):
        if self.path != "/save":
            return self.send(404, "not found", "text/plain")
        try:
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))).decode("utf-8"))
            tag, role = body["tag"], body["role"]
        except (ValueError, KeyError):
            return self.send(400, "bad request", "text/plain")
        if role not in ROLES and role not in ("", "?"):
            return self.send(400, "unknown role", "text/plain")
        with LOCK:
            head, rows = read_sheet()
            hit = [r for r in rows if r[0] == tag]
            if not hit:
                return self.send(404, "no such tag", "text/plain")
            hit[0][1] = role
            write_sheet(head, rows)
        self.send(200, json.dumps({"ok": True}), "application/json")

    def log_message(self, fmt, *args):
        pass


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="100.113.229.76")
    ap.add_argument("--port", type=int, default=8766)
    args = ap.parse_args()
    _, rows = read_sheet()
    srv = http.server.ThreadingHTTPServer((args.host, args.port), Handler)
    srv.examples = examples([r[0] for r in rows])
    print(f"http://{args.host}:{args.port}/  ({len(rows)} rows)", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
