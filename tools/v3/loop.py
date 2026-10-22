"""The production loop (2026-10-20): exploit + explore, the user's keep as the reward, kept prompts back into training.

  1 a batch     autogen.py: most prompts from the model in use as it is (`base`); a share (--explore) from an
                exploration arm (`hot` temperature, the `replay` model, `must` a tag the folders never wrote), the arm
                drawn by Thompson sampling on each arm's keep rate in the sorted rounds and batches (arm_stats)
  2 the user    sorts the batch's folder (_Trash, then _Keep)
  3 retrain     `python -m v3.loop retrain --sorted <batch,...>`: the kept prompts of every sorted v3 round and batch
                (the store knows each picture's prompt: no library export needed) join the user's folders as
                fine-tuning lines; staged (lm_next) and swapped in when done; the replay model is made again from it
  4 next batch  autogen.py --explore ... --sorted <the same list>

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.loop stats --sorted r5,20261017
    ... -m v3.loop retrain --sorted r5,20261017
"""
import argparse
import collections
import json
import os
import random
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.join(TOOLS, "multicast"), os.path.join(TOOLS, "autoloop")]
from v3.store import DATA, connect, tags_of  # noqa: E402

EXPLORE_ARMS = ("hot", "replay", "novel", "must")
KEEPS = os.path.join(DATA, "kept_store.json")
FOLDERS = [r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\_Keep",
           r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\tag screening"]
REQUESTS = os.path.join(os.environ["APPDATA"], "com.kill9.comfyview", "preference-lab", "solo", "requests_2026-10-15.jsonl")


def where(f):
    """A picture's place after the user's sorting: keep, trash, or still unsorted (None if gone)."""
    d, b = os.path.dirname(f), os.path.basename(f)
    if os.path.basename(d) in ("_Keep", "_Trash"):
        d = os.path.dirname(d)
    for sub, v in (("_Keep", "keep"), ("_Trash", "trash"), ("", "pass")):
        if os.path.exists(os.path.join(d, sub, b)):
            return v
    return None


def sorted_renders(rounds):
    """(round, arm, cast, text, place) for every v3 picture of the sorted rounds/batches (anchors and duplicates aside)."""
    con = connect()
    out = []
    for pl, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') IN (%s)"
                           % ",".join("?" * len(rounds)), rounds):
        p = json.loads(pl)
        if p.get("dup_of"):
            continue
        v = where(os.path.join(p["folder"], p["name"] + ".png"))
        if v:
            out.append((p["round"], p["arm"], p["cast"], p["text"], v))
    return out


def arm_stats(rounds):
    """Keep counts by arm (`m3` in a plain batch counts as base)."""
    n, k = collections.Counter(), collections.Counter()
    for _, arm, _, _, v in sorted_renders(rounds):
        arm = "base" if arm == "m3" else arm
        n[arm] += 1
        k[arm] += v == "keep"
    return n, k


def thompson(n, k, rng, arms=EXPLORE_ARMS):
    """The exploration arm for one prompt: a draw from each arm's Beta(keeps + 1, others + 1), the highest wins."""
    return max(arms, key=lambda a: rng.betavariate(k[a] + 1, n[a] - k[a] + 1))


def producers(rng, model_in_use=None):
    """The base producer and the exploration arms' (temperature, model, required-tag pool)."""
    from v3.explore_round import HOT, NOVEL, folder_sets, models, must_pool
    from v3.produce import Producer
    M = models()
    P = {"base": Producer(random.Random(rng.getrandbits(64)))}       # production's own long-run mix
    P["hot"] = Producer(random.Random(rng.getrandbits(64)), state=None, temp=HOT)
    if os.path.exists(os.path.join(M["replay"], "best.pt")):
        P["replay"] = Producer(random.Random(rng.getrandbits(64)), state=None, model_dir=M["replay"])
        P["novel"] = Producer(random.Random(rng.getrandbits(64)), state=None, model_dir=M["replay"])
        P["novel"].gen.set_novel(NOVEL)
    P["must"] = Producer(random.Random(rng.getrandbits(64)), state=None)
    mine, _ = folder_sets(P["base"].gen.lines)
    pool, _ = must_pool(P["must"].gen, mine)
    return P, pool


def stats(args):
    rounds = [r for r in args.sorted.split(",") if r]
    n, k = arm_stats(rounds)
    for a in sorted(n):
        print(f"{a:7s} n {n[a]:6d}  keep {k[a]:5d}  rate {k[a] / max(n[a], 1):.3f}")
    rng = random.Random(0)
    draws = collections.Counter(thompson(n, k, rng) for _ in range(10000))
    print("exploration share by arm (Thompson):", {a: f"{draws[a] / 10000:.2f}" for a in EXPLORE_ARMS})


def retrain(args):
    """The kept prompts of the sorted rounds/batches as fine-tuning lines beside the user's folders, then the staged
    retrain (library pretraining + Danbooru bridge + <given> + replay, as m3 and lm_replay) and the swap."""
    rounds = [r for r in args.sorted.split(",") if r]
    seen, lines = set(), []
    for _, _, cast, text, v in sorted_renders(rounds):
        T = [t.replace("_", " ") for t in tags_of(text)]
        if v == "keep" and tuple(T) not in seen:
            seen.add(tuple(T))
            lines.append({"cast": cast, "tags": T})
    json.dump({"rounds": rounds, "lines": lines}, open(KEEPS, "w", encoding="utf-8"), ensure_ascii=False)
    print(f"{len(lines)} kept prompts from {', '.join(rounds)} -> {KEEPS}", flush=True)
    py = sys.executable
    cmd = [py, "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.retrain", "--staging", "--requests", REQUESTS,
           "--pretrain-requests", REQUESTS, "--extra", os.path.join(DATA, "danbooru_bridge.json"), "--keeps", KEEPS,
           "--pretrain-epochs", "15", "--given", "0.3", "--replay", str(args.replay), "--epochs", "300",
           "--patience", "10", "--device", "auto"]
    for f in FOLDERS:
        cmd += ["--source", f]
    print(" ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=TOOLS, check=True)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["stats", "retrain"])
    ap.add_argument("--sorted", default="", help="rounds/batches the user has sorted (trash and keep), comma separated")
    ap.add_argument("--replay", type=float, default=0.1)
    a = ap.parse_args()
    {"stats": stats, "retrain": retrain}[a.cmd](a)
