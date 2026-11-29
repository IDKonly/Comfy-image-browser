"""The work queue: every long piece of work is a job with an id fixed by what it is, so asking twice does it
once, and a job a stopped PC left half-done is taken up again (its heartbeat goes stale after STALE seconds).

    python -m v3.jobs enqueue-tag            every picture in the store without a full tagger reading
    python -m v3.jobs work --kinds tag       take jobs until none are left (run with ComfyUI's Python: GPU)
    python -m v3.jobs status

Kinds
  tag      the tagger's full reading (every tag at 0.05 and over) of one picture -> table `tagger`
  render   one picture through ComfyUI (render.py)
"""
import argparse
import json
import os
import re
import shutil
import sys
import threading
import time
import traceback
import urllib.error

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from v3.store import batch, connect, connection, set_tagger, sha1  # noqa: E402

STALE = 300          # a running job with no heartbeat for this long was cut off: it is taken again
MAX_ATTEMPTS = 3
TAGGER = "wd-eva02-large-v3"
# a tag ComfyUI would read as a weight: `marsha (reverse:1999)` drew "reverse" at weight 1999, a picture of
# stripes and nothing else (r8, r10 2026-11-02)
WEIGHTED = re.compile(r"(?<!\\)\(([^()]*:\s*[0-9.]+)\)")
BARE_PAREN = re.compile(r"(?<!\\)([()])")


def literal(text, p=None):
    """The prompt as ComfyUI should read it: every parenthesis escaped, as the app sends tags, so
    `yuuka (blue archive)` is the tag and not "blue archive" weighted 1.1 (from r10, 2026-11-02). A redraw of an
    earlier round's picture (payload `orig_round`) is drawn as that picture was, with only weight-shaped tags escaped:
    only its seed may change."""
    if p and p.get("orig_round"):
        return WEIGHTED.sub(r"\\(\1\\)", text)
    return BARE_PAREN.sub(r"\\\1", text)


def enqueue(con, kind, key, payload):
    jid = sha1(kind, key)
    con.execute("INSERT OR IGNORE INTO job(id, kind, payload, made) VALUES (?, ?, ?, ?)",
                (jid, kind, json.dumps(payload, ensure_ascii=False), time.time()))
    return jid


def claim(con, kind, n):
    """Up to n jobs of a kind, marked running: pending ones, and running ones whose worker went silent."""
    now = time.time()
    with batch(con):
        con.execute(
            "UPDATE job SET status = 'failed', beat = ? "
            "WHERE kind = ? AND status = 'running' AND beat < ? AND attempts >= ?",
            (now, kind, now - STALE, MAX_ATTEMPTS),
        )
        rows = con.execute("SELECT id, payload FROM job WHERE kind = ? AND (status = 'pending' OR "
                           "(status = 'running' AND beat < ?)) AND attempts < ? LIMIT ?",
                           (kind, now - STALE, MAX_ATTEMPTS, n)).fetchall()
        for jid, _ in rows:
            con.execute("UPDATE job SET status = 'running', beat = ?, attempts = attempts + 1 WHERE id = ?", (now, jid))
    return [(jid, json.loads(p)) for jid, p in rows]


def beat(con, ids):
    if not ids:
        return
    con.execute(f"UPDATE job SET beat = ? WHERE id IN ({','.join('?' * len(ids))})", (time.time(), *ids))


def finish(con, jid, result=None, ok=True):
    res_json = json.dumps(result, ensure_ascii=False) if result is not None else None
    now = time.time()
    if ok:
        con.execute("UPDATE job SET status = 'done', result = ?, beat = ? WHERE id = ?", (res_json, now, jid))
    else:
        con.execute(
            "UPDATE job SET status = CASE WHEN attempts >= ? THEN 'failed' ELSE 'pending' END, "
            "result = ?, beat = ? WHERE id = ?",
            (MAX_ATTEMPTS, res_json, now, jid),
        )


# ---------------------------------------------------------------------------------------------- tag
def enqueue_tag(con):
    rows = con.execute("SELECT r.id, r.file FROM render r LEFT JOIN tagger t ON t.render_id = r.id AND t.tagger = ? "
                       "WHERE t.render_id IS NULL AND r.file IS NOT NULL", (TAGGER,)).fetchall()
    with batch(con):
        n = sum(1 for rid, f in rows if os.path.exists(f) and enqueue(con, "tag", rid, {"render": rid, "file": f}))
    print(n, "tag jobs queued")


def moved(con, p):
    """A picture the user sorted after it was drawn is in _Trash or _Keep beside where it was made: read it there,
    and the store follows it (2026-10-14: 168 trashed eval pictures were read as unreadable)."""
    f = p["file"]
    if os.path.exists(f):
        return f
    for sub in ("_Trash", "_Keep"):
        g = os.path.join(os.path.dirname(f), sub, os.path.basename(f))
        if os.path.exists(g):
            con.execute("UPDATE render SET file = ? WHERE id = ?", (g, p["render"]))
            return g
    return f


def work_tag(con, size=16, heartbeat_secs=None):
    from v3.tagger import Tagger
    tg = Tagger()
    print("tagger on", tg.device, flush=True)
    db_row = con.execute("PRAGMA database_list").fetchone()
    db_path = db_row[2] if db_row and len(db_row) > 2 and db_row[2] else None
    hb_interval = float(heartbeat_secs) if heartbeat_secs is not None else min(60.0, max(0.5, STALE / 3.0))
    done = 0
    while True:
        jobs = claim(con, "tag", size)
        if not jobs:
            break
        with batch(con):
            paths = [moved(con, p) for _, p in jobs]
        jids = [jid for jid, _ in jobs]
        stop_hb = threading.Event()
        hb_thread = None
        if db_path:
            def _hb_loop():
                hb_con = connect(db_path)
                try:
                    while not stop_hb.wait(hb_interval):
                        try:
                            with batch(hb_con):
                                beat(hb_con, jids)
                        except Exception as exc:
                            print(f"! work_tag heartbeat error: {exc}", file=sys.stderr, flush=True)
                finally:
                    hb_con.close()

            hb_thread = threading.Thread(target=_hb_loop, name="work-tag-heartbeat", daemon=True)
            hb_thread.start()
        try:
            readings = tg.read(paths)
        except Exception as exc:
            traceback.print_exc()
            with batch(con):
                for jid, _ in jobs:
                    finish(con, jid, {"error": str(exc)}, ok=False)
            continue
        finally:
            stop_hb.set()
            if hb_thread is not None:
                hb_thread.join(timeout=5.0)
        with batch(con):
            for (jid, p), path, seen in zip(jobs, paths, readings):
                if seen is None:
                    finish(con, jid, {"error": "unreadable", "file": path}, ok=False)
                    continue
                set_tagger(con, p["render"], TAGGER, seen)
                finish(con, jid)
        done += len(jobs)
        if done % 1024 < size:
            print(f"{done} read", flush=True)
    print(done, "read; none left")


# ------------------------------------------------------------------------------------------- render
def work_render(con, flying_max=4):
    """Pictures through ComfyUI. A job whose picture is already on disk is recorded and done without a draw,
    so a stop at any point loses nothing but the pictures in flight, which are drawn again."""
    from v3.store import add_render
    tools = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    exp = os.path.normpath(os.path.join(tools, "..", "experiments"))
    sys.path[:0] = [os.path.join(exp, "autoloop"), os.path.join(exp, "py")]
    import autoloop_real
    import auto_screen
    OUTPUT = os.environ.get("COMFYVIEW_COMFY_OUTPUT") or os.environ.get("COMFYVIEW_OUTPUT_DIR") or autoloop_real.OUTPUT
    RUNS = autoloop_real.RUNS
    URL = (os.environ.get("COMFYVIEW_COMFY_URL") or autoloop_real.URL).rstrip("/")
    WIDTH, HEIGHT = autoloop_real.WIDTH, autoloop_real.HEIGHT
    run = os.path.join(RUNS, "week1")
    with open(os.path.join(run, "template_api.json"), encoding="utf-8") as f:
        template = json.load(f)
    with open(os.path.join(run, "template_ui.json"), encoding="utf-8") as f:
        ui = json.load(f)

    def record(jid, p, path):
        with batch(con):
            # a preview is another picture of the same prompt and seed: its own workflow name keeps its own row
            # (2026-10-14: previews took over the 30-step pictures' rows and paths)
            wf = "week1" if not p.get("steps") else f"week1:steps{p['steps']}"
            if p.get("dup_of"):
                # a duplicate is the same draw; its own row keeps the original's file and label. A copy of another
                # round's picture (r10: thrown-out prompts' originals, anchors) gets a name of its own, so a
                # duplicate of that picture made in its own round keeps its row
                wf += ":copy" if p.get("dup_folder") else ":dup"
            # an evaluation round's picture, or production's (autogen.py: its own source)
            rid = add_render(con, p["text"], p["seed"], wf, p.get("source") or f"eval:{p['round']}:{p['arm']}:{p['cast']}",
                             None, p["cast"], path)
            enqueue(con, "tag", rid, {"render": rid, "file": path})
            finish(con, jid, {"file": path})

    flying, done = {}, 0
    last = time.time()
    while True:
        got = []
        if len(flying) < flying_max:
            got = claim(con, "render", flying_max - len(flying))
            for idx, (jid, p) in enumerate(got):
                path = os.path.join(p["folder"], p["name"] + ".png")
                trash = os.path.join(p["folder"], "_Trash", p["name"] + ".png")
                keep = os.path.join(p["folder"], "_Keep", p["name"] + ".png")
                have = next((x for x in (path, trash, keep) if os.path.exists(x) and os.path.getsize(x) > 0), None)
                if have:
                    record(jid, p, have)
                    continue
                if p.get("dup_of"):
                    src = p.get("dup_folder") or p["folder"]
                    orig_path = os.path.join(src, p["dup_of"] + ".png")
                    orig_trash = os.path.join(src, "_Trash", p["dup_of"] + ".png")
                    orig_keep = os.path.join(src, "_Keep", p["dup_of"] + ".png")
                    orig_have = next(
                        (x for x in (orig_path, orig_trash, orig_keep) if os.path.exists(x) and os.path.getsize(x) > 0),
                        None,
                    )
                    if orig_have:
                        os.makedirs(p["folder"], exist_ok=True)
                        shutil.copyfile(orig_have, path)
                        record(jid, p, path)
                        continue
                try:
                    rel = os.path.relpath(p["folder"], OUTPUT).replace("\\", "/")
                    graph = auto_screen.build(template, ui, literal(p["text"], p), WIDTH, HEIGHT, p["seed"], rel, p["name"])
                except (Exception, SystemExit) as exc:
                    print(f"! work_render build failed ({jid}): {exc}", file=sys.stderr, flush=True)
                    finish(con, jid, {"error": str(exc)}, ok=False)
                    continue
                if p.get("steps"):          # a preview: the same picture with fewer sampling steps
                    for node in graph.values():
                        if isinstance(node.get("inputs", {}).get("steps"), int):
                            node["inputs"]["steps"] = p["steps"]
                try:
                    pid = auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "v3"})["prompt_id"]
                except Exception as exc:
                    print("ComfyUI not answering:", exc, flush=True)
                    finish(con, jid, {"error": str(exc)}, ok=False)
                    rem_ids = [rem_jid for rem_jid, _ in got[idx + 1:]]
                    if rem_ids:
                        with batch(con):
                            con.execute(
                                f"UPDATE job SET status = 'pending', attempts = MAX(0, attempts - 1) "
                                f"WHERE id IN ({','.join('?' * len(rem_ids))})",
                                rem_ids,
                            )
                    time.sleep(30)
                    break
                flying[pid] = (jid, p)
        if not flying:
            if got:
                continue        # every claimed job was on disk already: claim more before deciding none are left
            break
        time.sleep(2)
        try:
            waiting = auto_screen.queued_ids(URL)
        except (urllib.error.URLError, OSError, TimeoutError, ValueError) as exc:
            print(f"! work_render /queue poll error: {exc}", file=sys.stderr, flush=True)
            if time.time() - last > 60:
                beat(con, [j for j, _ in flying.values()])
                last = time.time()
            continue
        for pid in list(flying):
            try:
                state, files = auto_screen.state_of(URL, pid, waiting)
            except (urllib.error.URLError, OSError, TimeoutError, ValueError) as exc:
                print(f"! work_render /history poll error ({pid}): {exc}", file=sys.stderr, flush=True)
                continue
            if state == "waiting":
                continue
            jid, p = flying.pop(pid)
            path = os.path.join(OUTPUT, files[0][0], files[0][1]) if files else ""
            if state == "done" and path and os.path.exists(path) and os.path.getsize(path) > 0:
                record(jid, p, path)
                done += 1
            elif state == "done":
                finish(con, jid, {"error": "missing_output", "file": path}, ok=False)
            else:
                finish(con, jid, {"error": f"render_{state}", "prompt_id": pid}, ok=False)
        if time.time() - last > 60:
            beat(con, [j for j, _ in flying.values()])
            last = time.time()
            print(f"{done} drawn, {len(flying)} in flight", flush=True)
    print(done, "drawn; none left")


def status(con):
    for row in con.execute("SELECT kind, status, count(*) FROM job GROUP BY kind, status ORDER BY kind, status"):
        print(row)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["enqueue-tag", "work", "status"])
    ap.add_argument("--kinds", default="tag")
    a = ap.parse_args()
    with connection() as con:
        if a.cmd == "enqueue-tag":
            enqueue_tag(con)
        elif a.cmd == "status":
            status(con)
        else:
            for k in a.kinds.split(","):
                {"tag": work_tag, "render": work_render}[k](con)


if __name__ == "__main__":
    main()
