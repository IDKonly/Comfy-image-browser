"""One girl, one outfit, one scene from before to after, in order (user, 2026-10-12).

The v2 generator's NSFW tree (treegen.py) on one template line whose girl is a named character and whose
outfit covers her: FRAMES stages from 0 (before) to 4 (after) in half steps, her, him, the place, the camera
and the outfit fixed, the act, how far the outfit is moved, the scene's states and her face regrown at each
stage; each frame finished as the loop finishes a prompt (finalize.py). Rendered with SEEDS seeds, one seed
for all the frames of a run, so a run reads as one scene.

    python storyboard.py build [--pick N]     prompts.txt in the folder
    python storyboard.py render
"""
import argparse
import json
import os
import random
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
NAME = "storyboard"
FRAMES = (0, 0.5, 1, 1.5, 2, 2.5, 3, 3.5, 4)
SEEDS = 2


def folder():
    from autoloop_real import OUTPUT
    return os.path.join(OUTPUT, "auto screening", "multicast", NAME)


def build(args):
    from finalize import finalize
    from genders import danbooru_dict
    from treegen import TreeGen
    cat, _ = danbooru_dict()
    g = TreeGen(random.Random(f"storyboard-{args.pick}"), "pair")
    tr = g.trees["nsfw"]
    named = lambda T: any(cat.get(t.replace(" ", "_")) == 4 and t in g.idx for t in T)
    # a named girl in clothes, on a line of ordinary length (long prompts fail more: tag-screening lines run
    # 34 on average; the loop's pair prompts fail 23% at 32-39 tags, 33% from 40)
    clothed = [r for r, d in enumerate(tr["dress"])
               if "covered" in d.get("top", set()) and "covered" in d.get("bottom", set()) and named(tr["lines"][r])
               and len(tr["lines"][r]) <= 30]
    r = clothed[random.Random(args.pick).randrange(len(clothed))]
    frames = [finalize(T) for T in g.sequence(frames=FRAMES, template=r)]
    os.makedirs(folder(), exist_ok=True)
    jobs = []
    for s in range(SEEDS):
        seed = random.Random(f"storyboard-seed-{args.pick}-{s}").getrandbits(48)
        for k, (st, T) in enumerate(zip(FRAMES, frames)):
            jobs.append({"file": f"run{s + 1}_{k + 1:02d}_stage{st}", "stage": st, "seed": seed, "text": ", ".join(T)})
    json.dump(jobs, open(os.path.join(folder(), "jobs.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    with open(os.path.join(folder(), "prompts.txt"), "w", encoding="utf-8") as f:
        for k, (st, T) in enumerate(zip(FRAMES, frames)):
            f.write(f"{k + 1:02d}  stage {st}\n{', '.join(T)}\n\n")
    print(open(os.path.join(folder(), "prompts.txt"), encoding="utf-8").read())


def render(args):
    import time
    from autoloop_real import OUTPUT, RUNS, URL, WIDTH, HEIGHT
    import auto_screen
    run = os.path.join(RUNS, "week1")
    template = json.load(open(os.path.join(run, "template_api.json"), encoding="utf-8"))
    ui = json.load(open(os.path.join(run, "template_ui.json"), encoding="utf-8"))
    rel = f"auto screening/multicast/{NAME}"
    jobs = json.load(open(os.path.join(folder(), "jobs.json"), encoding="utf-8"))
    flying = {}
    for j in jobs:
        graph = auto_screen.build(template, ui, j["text"], WIDTH, HEIGHT, j["seed"], rel, j["file"])
        flying[auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "storyboard"})["prompt_id"]] = j
    while flying:
        time.sleep(2)
        waiting = auto_screen.queued_ids(URL)
        for pid in list(flying):
            state, files = auto_screen.state_of(URL, pid, waiting)
            if state != "waiting":
                j = flying.pop(pid)
                print(f"{j['file']}: {state} ({len(flying)} left)", flush=True)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["build", "render"])
    ap.add_argument("--pick", type=int, default=1)
    a = ap.parse_args()
    {"build": build, "render": render}[a.cmd](a)
