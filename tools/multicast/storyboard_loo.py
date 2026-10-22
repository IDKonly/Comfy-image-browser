"""Which tag makes a storyboard frame a sheet of views? (2026-10-12: frames 2, 6 and 7 of the HK416
storyboard came out as two figures or an inset in both seeds.)

Renders are the same for the same prompt and seed, so each failing frame is drawn again once per tag, without
that tag, on both seeds; a tag whose removal turns the frame into one picture in both seeds is its cause. The
girl's own tags (her block) and the cast stay.

    python storyboard_loo.py render [--frames 2,6,7]
    python storyboard_loo.py read
"""
import argparse
import json
import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
from storyboard import folder  # noqa: E402

KEEP = {"1girl", "1boy", "hetero", "penis"}


def render(args):
    from autoloop_real import OUTPUT, RUNS, URL, WIDTH, HEIGHT
    import auto_screen
    run = os.path.join(RUNS, "week1")
    template = json.load(open(os.path.join(run, "template_api.json"), encoding="utf-8"))
    ui = json.load(open(os.path.join(run, "template_ui.json"), encoding="utf-8"))
    jobs = json.load(open(os.path.join(folder(), "jobs.json"), encoding="utf-8"))
    # her block: the tags every frame shares that the first frame's character step drew (name, looks)
    from functools import reduce
    common = reduce(lambda a, b: a & b, [set(j["text"].split(", ")) for j in jobs])
    import random
    from treegen import TreeGen
    g = TreeGen(random.Random(0), "pair")
    tr = g.trees["nsfw"]
    hers = {t for t in common if t in g.idx and tr["names"][int(tr["steps"][g.idx[t]])] == "her"}
    rel = "auto screening/multicast/storyboard/loo"
    todo = []
    frames = [int(x) for x in args.frames.split(",")]
    for j in jobs:
        k = int(j["file"].split("_")[1])
        if k not in frames:
            continue
        T = j["text"].split(", ")
        for t in T:
            if t in KEEP or t in hers:
                continue
            todo.append({**j, "file": f"{j['file']}__no_{t.replace(' ', '_').replace('/', '_')[:40]}", "dropped": t,
                         "text": ", ".join(x for x in T if x != t), "frame": j["file"]})
    json.dump(todo, open(os.path.join(folder(), "loo_jobs.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    print(len(todo), "pictures; her block kept:", sorted(hers), flush=True)
    flying = {}
    pending = list(todo)
    while pending or flying:
        while pending and len(flying) < 4:
            j = pending.pop(0)
            graph = auto_screen.build(template, ui, j["text"], WIDTH, HEIGHT, j["seed"], rel, j["file"])
            flying[auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "storyboard_loo"})["prompt_id"]] = j
        time.sleep(2)
        waiting = auto_screen.queued_ids(URL)
        for pid in list(flying):
            state, files = auto_screen.state_of(URL, pid, waiting)
            if state != "waiting":
                j = flying.pop(pid)
                print(f"{j['file']}: {state} ({len(pending) + len(flying)} left)", flush=True)


def read(args):
    import collections
    from autoloop_real import COMFY, JUDGE_AT, SECOND_GIRL, VIEWS
    import auto_screen
    judge, _ = auto_screen.tagger(COMFY)
    D = folder()
    bad = lambda path: max([judge(path)["seen"].get(t, 0) for t in SECOND_GIRL + VIEWS] + [0]) >= JUDGE_AT
    jobs = json.load(open(os.path.join(D, "loo_jobs.json"), encoding="utf-8"))
    base = {}
    for j in jobs:
        if j["frame"] not in base:
            base[j["frame"]] = bad(os.path.join(D, j["frame"] + ".png"))
    print("frames as made, judged a sheet of views:", base)
    cured = collections.defaultdict(list)
    for j in jobs:
        p = os.path.join(D, "loo", j["file"] + ".png")
        if os.path.exists(p):
            cured[(j["frame"].split("_")[1], j["dropped"])].append((j["frame"].split("_")[0], base[j["frame"]], bad(p)))
    print("\nby frame: tags whose removal makes a failing frame one picture (run: was -> now)")
    for (k, t), v in sorted(cured.items()):
        fixes = [r for r, was, now in v if was and not now]
        breaks = [r for r, was, now in v if not was and now]
        if fixes or breaks:
            print(f"   frame {k}  {t:28s} fixes {fixes}  breaks {breaks}")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["render", "read"])
    ap.add_argument("--frames", default="2,3,6,7,9")
    a = ap.parse_args()
    {"render": render, "read": read}[a.cmd](a)
