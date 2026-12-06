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
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3.store import DATA, connection, tags_of  # noqa: E402

# r5 (2026-10-22): `hot` lost keep and found nothing new, `replay` keeps the taste but writes nothing new (it becomes
# the base model): exploration is a new tag, by the replay model's own choice (`novel`) or required (`must`)
EXPLORE_ARMS = ("novel", "must")
KEEPS = os.path.join(DATA, "kept_store.json")
OUTPUT = (
    os.environ.get("COMFYVIEW_COMFY_OUTPUT")
    or os.environ.get("COMFYVIEW_OUTPUT_DIR")
    or r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output"
)
FOLDERS = [
    os.path.join(OUTPUT, "_Keep"),
    os.path.join(OUTPUT, "tag screening"),
]
SHARED = [
    (os.path.join(OUTPUT, "auto screening", "_Keep"), "keep"),
    (os.path.join(OUTPUT, "auto screening", "_Trash"), "trash"),
    (os.path.join(OUTPUT, "auto screening", "v3eval", "_Keep"), "keep"),
    (os.path.join(OUTPUT, "auto screening", "v3eval", "_Trash"), "trash"),
]
REQUESTS = os.environ.get("COMFYVIEW_REQUESTS") or os.path.join(
    os.environ.get("APPDATA") or HERE, "com.kill9.comfyview", "preference-lab", "solo", "requests_2026-10-15.jsonl"
)


def where(f):
    """A picture's place after the user's sorting: keep, trash, or still unsorted (None if gone)."""
    d, b = os.path.dirname(f), os.path.basename(f)
    if os.path.basename(d) in ("_Keep", "_Trash"):
        d = os.path.dirname(d)
    for sub, v in (("_Keep", "keep"), ("_Trash", "trash"), ("", "pass")):
        if os.path.exists(os.path.join(d, sub, b)):
            return v
    # the user may gather a batch's keepers in a shared folder (2026-10-22: batch 20261017 -> auto screening/_Keep);
    # batch file names are unique, so the name finds them there
    for shared, v in SHARED:
        if os.path.exists(os.path.join(shared, b)):
            return v
    return None


def sorted_renders(rounds, con=None):
    """(round, arm, cast, text, place) for every v3 picture of the sorted rounds/batches (anchors and duplicates aside)."""
    if not rounds:
        return []
    out = []
    q = "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') IN (%s)" % ",".join("?" * len(rounds))
    if con is not None:
        rows = con.execute(q, rounds).fetchall()
    else:
        with connection() as c:
            rows = c.execute(q, rounds).fetchall()
    for pl, in rows:
        p = json.loads(pl)
        if p.get("dup_of"):
            continue
        v = where(os.path.join(p["folder"], p["name"] + ".png"))
        if v:
            out.append((p["round"], p["arm"], p["cast"], p["text"], v))
    return out


def arm_stats(rounds, reward="found"):
    """Pictures and rewards by arm (`m3` in a plain batch counts as base). reward `found`: kept among prompts that
    carried a tag the user's folders never wrote (`keep | newtag`, so `novel` and `must` are compared fairly on their
    new-tag trials); `keep`: kept at all."""
    n, k = collections.Counter(), collections.Counter()
    mine = None
    if reward == "found":
        from v3.explore_round import BASE, folder_sets
        from v3.lm import OUT
        with open(os.path.join(OUT, "corpus.json"), encoding="utf-8") as f:
            mine, _ = folder_sets(json.load(f)["corpus"])
    for _, arm, _, text, v in sorted_renders(rounds):
        arm = "base" if arm == "m3" else arm
        if mine is None:
            n[arm] += 1
            if v == "keep":
                k[arm] += 1
        else:
            has_new = any(t.replace("_", " ") not in mine and t not in BASE for t in tags_of(text))
            if has_new or arm not in EXPLORE_ARMS:
                n[arm] += 1
                if v == "keep" and has_new:
                    k[arm] += 1
    return n, k


def thompson(n, k, rng, arms=EXPLORE_ARMS):
    """The exploration arm for one prompt: a draw from each arm's Beta(keeps + 1, others + 1), the highest wins."""
    return max(arms, key=lambda a: rng.betavariate(k[a] + 1, n[a] - k[a] + 1))


def producers(rng, model_in_use=None):
    """The base producer and the exploration arms' (temperature, model, required-tag pool)."""
    from v3.explore_round import HOT, NOVEL, folder_sets, models, must_pool
    from v3.lora_produce import production
    from v3.produce import Producer
    M = models()
    P = {"base": production(random.Random(rng.getrandbits(64)))}     # the production generator (lora_keep, 2026-11-03)
    P["hot"] = Producer(random.Random(rng.getrandbits(64)), state=None, temp=HOT)
    if os.path.exists(os.path.join(M["replay"], "best.pt")):
        P["replay"] = Producer(random.Random(rng.getrandbits(64)), state=None, model_dir=M["replay"])
        P["novel"] = Producer(random.Random(rng.getrandbits(64)), state=None, model_dir=M["replay"])
        P["novel"].gen.set_novel(NOVEL)
    P["must"] = Producer(random.Random(rng.getrandbits(64)), state=None)
    mine, _ = folder_sets(P["must"].gen.lines)
    pool, _ = must_pool(P["must"].gen, mine)
    return P, pool


def stats(args):
    rounds = [r for r in args.sorted.split(",") if r]
    n_all, kk = arm_stats(rounds, reward="keep")
    n_new, k = arm_stats(rounds, reward="found")
    for a in sorted(n_all):
        print(f"{a:7s} n {n_all[a]:6d}  keep {kk[a]:5d} ({kk[a] / max(n_all[a], 1):.3f})  "
              f"kept with a new tag {k[a]:4d}/{n_new[a]:4d} (keep|newtag {k[a] / max(n_new[a], 1):.3f}, "
              f"found {k[a] / max(n_all[a], 1):.3f})")
    rng = random.Random(0)
    draws = collections.Counter(thompson(n_new, k, rng) for _ in range(10000))
    print("exploration share by arm (Thompson on keep|newtag):", {a: f"{draws[a] / 10000:.2f}" for a in EXPLORE_ARMS})


def retrain(args):
    """The kept prompts of the sorted rounds/batches as fine-tuning lines beside the user's folders, then the staged
    retrain (library pretraining + high-density Danbooru bridge + <given> + stratified replay, r6_argon)."""
    rounds = [r for r in args.sorted.split(",") if r]
    seen, lines = set(), []
    for _, _, cast, text, v in sorted_renders(rounds):
        T = [t.replace("_", " ") for t in tags_of(text)]
        if v == "keep" and tuple(T) not in seen:
            seen.add(tuple(T))
            lines.append({"cast": cast, "tags": T})
    with open(KEEPS, "w", encoding="utf-8") as f:
        json.dump({"rounds": rounds, "lines": lines}, f, ensure_ascii=False)
    print(f"{len(lines)} kept prompts from {', '.join(rounds)} -> {KEEPS}", flush=True)
    r6_bridge = os.path.join(DATA, "danbooru_bridge_r6_argon.json")
    bridge = r6_bridge if os.path.exists(r6_bridge) else os.path.join(DATA, "danbooru_bridge.json")
    py = sys.executable
    cmd = [py, "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.retrain", "--requests", REQUESTS,
           "--pretrain-requests", REQUESTS, "--extra", bridge, "--keeps", KEEPS, "--keeps-weight", "4",
           "--pretrain-epochs", "15", "--given", "0.3", "--replay", str(args.replay), "--epochs", "300",
           "--patience", "10", "--device", "auto"]
    if getattr(args, "out", None):
        cmd += ["--out", args.out]
    if not getattr(args, "no_staging", False):
        cmd += ["--staging"]
    for f in FOLDERS:
        cmd += ["--source", f]
    print(" ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=TOOLS, check=True)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["stats", "retrain"])
    ap.add_argument("--sorted", default="", help="rounds/batches the user has sorted (trash and keep), comma separated")
    ap.add_argument("--replay", type=float, default=0.2)
    ap.add_argument("--out", default=None, help="retrain: target model directory (e.g. lm_r6_argon)")
    ap.add_argument("--no-staging", action="store_true", help="retrain: write only to --out without swapping into lm")
    a = ap.parse_args()
    {"stats": stats, "retrain": retrain}[a.cmd](a)
