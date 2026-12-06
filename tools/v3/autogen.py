"""Automatic production in batches: the production generator (lora_produce.py's lora_keep since 2026-11-03; r3's
v3e before) writes the prompts, and the job queue draws them (supervise.py), one folder a batch.

  2026-10-17 user: 10,000 pictures a batch from m3 (the model in use since 10-16: library pretraining + Danbooru
  bridging posts). No required tags: r4 found m3 keeps the user's taste as well as m1 when nothing is required.

Prompts are written as the queue draws (about 1 s a prompt on the CPU against about 16 s a picture), so pictures
start at once; a restart goes on from the first slot not yet queued.

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.autogen --batch 20261017 [--n 10000] [--pair 0.5]
        -> output/auto screening/v3auto/<batch>/<batch>_00001.png ..., log DATA/<batch>_plan.log
"""
import argparse
import datetime
import json
import os
import random
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3.jobs import enqueue  # noqa: E402
from v3.store import DATA, batch, connect  # noqa: E402

OUT = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\auto screening\v3auto"


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--batch", default=f"{datetime.date.today():%Y%m%d}")
    ap.add_argument("--n", type=int, default=10000)
    ap.add_argument("--pair", type=float, default=0.5, help="share of girl+boy prompts")
    ap.add_argument("--explore", type=float, default=0.0,
                    help="share of prompts from an exploration arm (loop.py: hot / replay / must, by Thompson sampling)")
    ap.add_argument("--sorted", default="", help="sorted rounds/batches whose keep rates steer the exploration arms")
    a = ap.parse_args()
    from v3.lora_lm import SUITE_DIR as MODEL
    from v3.lora_produce import production
    from treegen import rating
    folder = os.path.join(OUT, a.batch)
    os.makedirs(folder, exist_ok=True)
    con = connect()
    done = {json.loads(pl)["slot"] for pl, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (a.batch,))}
    meta = os.path.join(DATA, f"autogen_{a.batch}.json")
    if not os.path.exists(meta):
        with open(meta, "w", encoding="utf-8") as f:
            json.dump({"batch": a.batch, "n": a.n, "pair": a.pair, "model": MODEL, "folder": folder,
                       "explore": a.explore, "sorted": a.sorted,
                       "started": f"{datetime.datetime.now():%Y-%m-%d %H:%M}"}, f, ensure_ascii=False, indent=1)
    print(f"batch {a.batch}: {a.n} prompts, girl+boy {a.pair:.0%}, model {MODEL}; {len(done)} queued before", flush=True)
    # the production generator (lora_keep since 2026-11-03), as the app's v3 tab uses it, and with --explore the
    # exploration arms beside it (loop.py)
    if a.explore:
        from v3.loop import arm_stats, producers, thompson
        P, pool = producers(random.Random(f"autogen-{a.batch}-{len(done)}"))
        n_arm, k_arm = arm_stats([r for r in a.sorted.split(",") if r])
        from v3.loop import EXPLORE_ARMS
        arms = [x for x in EXPLORE_ARMS if x in P]
        print("exploration arms", arms, "keep so far", {x: f"{k_arm[x]}/{n_arm[x]}" for x in arms}, flush=True)
        p = P["base"]
    else:
        p = production(random.Random(f"autogen-{a.batch}-{len(done)}"))
    rng = random.Random(f"autogen-{a.batch}")
    pick = random.Random(f"autogen-pick-{a.batch}-{len(done)}")
    n_new = 0
    for k in range(a.n):
        cast = "pair" if rng.random() < a.pair else "solo"
        seed = rng.getrandbits(48)
        explore = rng.random() < a.explore
        if k in done:
            continue                       # the draws above keep every later slot's cast and seed after a restart
        arm, must = "lora_keep", []
        if explore:
            arm = thompson(n_arm, k_arm, pick, arms)
            if arm == "must":
                must = [pick.choice(pool[cast])]
            T = P[arm].one(cast, must=must)
        else:
            T = p.one(cast)
            for _ in range(5):              # no SFW girl+boy (the user's rule): her and him drawn again
                if cast != "pair" or rating(T) == "nsfw":
                    break
                T = p.one(cast)
        name = f"{a.batch}_{k + 1:05d}"
        with batch(con):
            enqueue(con, "render", ("autogen", a.batch, k),
                    {"round": a.batch, "slot": k, "cast": cast, "arm": arm, "seed": seed, "draw": 0,
                     "text": ", ".join(T), "name": name, "folder": folder, "must": must,
                     "source": f"auto:{a.batch}:{arm}:{cast}"})
        n_new += 1
        if k % 50 == 0:
            p.save()
            print(f"slot {k}: {len(done) + n_new} queued", flush=True)
    p.save()
    print(f"{len(done) + n_new} render jobs queued for {folder}", flush=True)


if __name__ == "__main__":
    main()
