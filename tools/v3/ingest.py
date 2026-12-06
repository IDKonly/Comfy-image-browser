"""Bring what already exists into the store: the week1 loop's 38k renders with its judge, the user's _Keep /
_Trash in the loop's folder (the mobile feed), the human batches, the stage round and the storyboard.
Running it again adds what is new and changes nothing else.

    python -m v3.ingest
"""
import glob
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from v3.store import add_render, batch, connect, set_label  # noqa: E402

APPDATA = os.environ.get("APPDATA") or os.path.expanduser("~")
WEEK1 = os.path.join(APPDATA, "com.kill9.comfyview", "preference-lab", "autoloop", "week1")
OUT = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output"
LOOP_DIR = os.path.join(OUT, "auto screening", "autoloop", "week1")
WORKFLOW = "week1"            # template_api.json of the week1 run, 1152x896: every picture here was drawn with it


def locate(path):
    """Where a picture is now: the user's feed moves them into _Keep / _Trash, the loop's judge into _auto_fail."""
    if path and os.path.exists(path):
        return path, None
    d, name = os.path.split(path or "")
    for sub in ("_Keep", "_Trash", "_auto_fail"):
        p = os.path.join(d, sub, name)
        if os.path.exists(p):
            return p, sub
    return path, None


def week1(con):
    n = 0
    lines = open(os.path.join(WEEK1, "renders.jsonl"), encoding="utf-8").read().splitlines()
    with batch(con):
        for line in lines:
            try:
                r = json.loads(line)
            except ValueError:
                continue             # a line cut short by a stop
            path, sub = locate(r["file"])
            rid = add_render(con, r["text"], r["seed"], WORKFLOW, "week1", r["task"], r.get("mode"), path)
            set_label(con, rid, "judge", "pass" if r["v"] else "fail")
            if sub in ("_Keep", "_Trash"):
                set_label(con, rid, "user:feed", "keep" if sub == "_Keep" else "trash")
            n += 1
    return n


def human_batches(con):
    """Pictures the user judged in the loop's human batches (only batches the user finished)."""
    n = 0
    with batch(con):
        for f in sorted(glob.glob(os.path.join(WEEK1, "human_batch_*.json"))):
            b = json.load(open(f, encoding="utf-8"))
            done = os.path.exists(os.path.join(b["dir"], "done.txt")) or os.path.exists(os.path.join(b["dir"], "완료.txt"))
            if not done:
                continue
            trashed = set(os.listdir(os.path.join(b["dir"], "_Trash"))) if os.path.isdir(os.path.join(b["dir"], "_Trash")) else set()
            for name, (bid, arm) in b["names"].items():
                a = b["blocks"][bid]["arms"][arm]
                rid = con.execute("SELECT id FROM render WHERE file LIKE ? LIMIT 1",
                                  ("%" + os.path.basename(a["file"]),)).fetchone()
                if rid:
                    set_label(con, rid[0], "user:batch", "trash" if name in trashed else "keep")
                    n += 1
    return n


def rounds(con):
    """The stage round and the storyboard (and its leave-one-out redraws)."""
    n = 0
    sr = os.path.join(OUT, "auto screening", "multicast", "stage_round")
    if os.path.exists(os.path.join(sr, "manifest.jsonl")):
        trashed = set(os.listdir(os.path.join(sr, "_Trash"))) if os.path.isdir(os.path.join(sr, "_Trash")) else set()
        with batch(con):
            for line in open(os.path.join(sr, "manifest.jsonl"), encoding="utf-8"):
                j = json.loads(line)
                name = j["file"] + ".png"
                path = os.path.join(sr, "_Trash", name) if name in trashed else os.path.join(sr, name)
                rid = add_render(con, j["text"], j["seed"], WORKFLOW, "stage_round:" + j["arm"], None, "pair", path)
                set_label(con, rid, "user:feed", "trash" if name in trashed else "keep")
                n += 1
    sb = os.path.join(OUT, "auto screening", "multicast", "storyboard")
    for fn, sub in (("jobs.json", ""), ("loo_jobs.json", "loo")):
        p = os.path.join(sb, fn)
        if os.path.exists(p):
            with batch(con):
                for j in json.load(open(p, encoding="utf-8")):
                    add_render(con, j["text"], j["seed"], WORKFLOW, "storyboard" + (":" + sub if sub else ""), None,
                               "pair", os.path.join(sb, sub, j["file"] + ".png"))
                    n += 1
    return n


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    con = connect()
    t = time.time()
    print("week1 renders", week1(con))
    print("human batch labels", human_batches(con))
    print("rounds", rounds(con))
    for row in con.execute("SELECT source, value, count(*) FROM label GROUP BY source, value ORDER BY source, value"):
        print("  label", row)
    print("renders", con.execute("SELECT count(*) FROM render").fetchone()[0],
          "prompts", con.execute("SELECT count(*) FROM prompt").fetchone()[0], f"({time.time() - t:.0f} s)")


if __name__ == "__main__":
    main()
