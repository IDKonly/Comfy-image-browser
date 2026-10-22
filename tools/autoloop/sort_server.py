"""Sorting the loop's human batches from a phone, over Tailscale (user, 2026-10-09: the wait for a sorted
batch held the tests up).

    python sort_server.py [--host 100.113.229.76] [--port 8767] [--run week1]

GET  /                 sort.html
GET  /batches          the batches not yet marked done: number, pictures, trashed
GET  /list?k=6         a batch's pictures and which are in its _Trash
GET  /img?k=6&n=..&w=  a picture, as a JPEG at width w (thumbnails cached in the run's thumbs/)
POST /trash            {"k", "n", "on"}: move a picture into the batch's _Trash (on) or back out
POST /done             {"k"}: write the batch's done.txt, which the loop reads as "sorted"

Pictures are only moved between a batch folder and its _Trash, never deleted. Bound to the Tailscale
address alone.
"""
import argparse
import http.server
import io
import json
import os
import re
import shutil
import threading
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
APPDATA = os.path.join(os.environ.get("APPDATA", ""), "com.kill9.comfyview")
NAME = re.compile(r"^h\d+-\d{4}\.png$")
LOCK = threading.Lock()


def batch_dir(run, k):
    path = os.path.join(run, f"human_batch_{int(k):03d}.json")
    if not os.path.exists(path):
        return None
    return json.load(open(path, encoding="utf-8"))["dir"]


class Handler(http.server.BaseHTTPRequestHandler):
    def send(self, code, body, kind):
        data = body if isinstance(body, bytes) else body.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store" if "json" in kind or "html" in kind else "max-age=3600")
        self.end_headers()
        self.wfile.write(data)

    def j(self, obj, code=200):
        self.send(code, json.dumps(obj, ensure_ascii=False), "application/json")

    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        q = {k: v[0] for k, v in urllib.parse.parse_qs(u.query).items()}
        run = self.server.run
        if u.path in ("/", "/index.html"):
            return self.send(200, open(os.path.join(HERE, "sort.html"), "rb").read(), "text/html; charset=utf-8")
        if u.path == "/batches":
            # the loop's own word on which batches it has read (status.json); batch files are not updated
            read = set()
            try:
                st = json.load(open(os.path.join(run, "status.json"), encoding="utf-8"))
                read = {b["k"] for b in (st.get("human") or {}).get("batches", []) if b.get("read")}
            except (OSError, ValueError):
                pass
            out = []
            for f in sorted(os.listdir(run)):
                m = re.match(r"human_batch_(\d+)\.json$", f)
                if not m:
                    continue
                d = batch_dir(run, m.group(1))
                if int(m.group(1)) in read or d is None or not os.path.isdir(d)                         or os.path.exists(os.path.join(d, "done.txt")):
                    continue
                trash = os.path.join(d, "_Trash")
                shown = [n for n in os.listdir(d) if NAME.match(n)]
                trashed = [n for n in os.listdir(trash) if NAME.match(n)] if os.path.isdir(trash) else []
                out.append({"k": int(m.group(1)), "pictures": len(shown) + len(trashed), "trashed": len(trashed)})
            return self.j(out)
        if u.path == "/list":
            d = batch_dir(run, q.get("k", 0))
            if d is None:
                return self.j({"error": "no such batch"}, 404)
            trash = os.path.join(d, "_Trash")
            items = [{"n": n, "trash": False} for n in os.listdir(d) if NAME.match(n)]
            if os.path.isdir(trash):
                items += [{"n": n, "trash": True} for n in os.listdir(trash) if NAME.match(n)]
            return self.j(sorted(items, key=lambda x: x["n"]))
        if u.path == "/img":
            d = batch_dir(run, q.get("k", 0))
            n = q.get("n", "")
            if d is None or not NAME.match(n):
                return self.send(404, "not found", "text/plain")
            src = os.path.join(d, n) if os.path.exists(os.path.join(d, n)) else os.path.join(d, "_Trash", n)
            if not os.path.exists(src):
                return self.send(404, "not found", "text/plain")
            w = int(q.get("w", "480"))
            cache = os.path.join(run, "thumbs", str(int(q["k"])), f"{w}-{n[:-4]}.jpg")
            if not os.path.exists(cache):
                from PIL import Image
                im = Image.open(src).convert("RGB")
                im.thumbnail((w, w * 2))
                os.makedirs(os.path.dirname(cache), exist_ok=True)
                buf = io.BytesIO()
                im.save(buf, "JPEG", quality=85)
                open(cache, "wb").write(buf.getvalue())
            return self.send(200, open(cache, "rb").read(), "image/jpeg")
        self.send(404, "not found", "text/plain")

    def do_POST(self):
        try:
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))).decode("utf-8"))
        except ValueError:
            return self.j({"error": "bad request"}, 400)
        run = self.server.run
        d = batch_dir(run, body.get("k", 0))
        if d is None:
            return self.j({"error": "no such batch"}, 404)
        if self.path == "/trash":
            n = body.get("n", "")
            if not NAME.match(n):
                return self.j({"error": "bad name"}, 400)
            trash = os.path.join(d, "_Trash")
            src, dst = (os.path.join(d, n), os.path.join(trash, n)) if body.get("on") else \
                (os.path.join(trash, n), os.path.join(d, n))
            with LOCK:
                if os.path.exists(src):
                    os.makedirs(trash, exist_ok=True)
                    shutil.move(src, dst)
            return self.j({"ok": True, "trash": bool(body.get("on"))})
        if self.path == "/done":
            open(os.path.join(d, "done.txt"), "w", encoding="utf-8").write("sorted on the phone page\n")
            return self.j({"ok": True})
        self.j({"error": "not found"}, 404)

    def log_message(self, fmt, *args):
        pass


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="100.113.229.76")
    ap.add_argument("--port", type=int, default=8767)
    ap.add_argument("--run", default="week1")
    args = ap.parse_args()
    srv = http.server.ThreadingHTTPServer((args.host, args.port), Handler)
    srv.run = os.path.join(APPDATA, "preference-lab", "autoloop", args.run)
    print(f"http://{args.host}:{args.port}/  ({srv.run})", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
