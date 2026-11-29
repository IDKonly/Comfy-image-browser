"""Round r5 (2026-10-20): can the generator find what the user has not made yet and still be kept?

Arms, each the production generator (produce.py: 8 drafts, risk + dual price), every slot (cast, seed) drawn by all:
  base     the model in use (m3), temperature 1.0: what production makes now (the control)
  hot      m3 at temperature HOT: more pairings no folder line writes (poc/temperature.py: 6.6% -> ~18%)
  replay   lm_replay (replay.py): m3 fine-tuned again with 10% pretraining lines mixed in (held-out 3.552 against
           m3's 3.644); on its own it still writes no new tag (their mass ~1e-4 a step): does it keep the taste?
  novel    lm_replay with a logit bonus NOVEL on every tag the folders never wrote, at most 2 a prompt
           (poc/novel_bias.py: 34% of prompts carry one; which one follows the replay model's context)
  must     m3 with one required tag the user's folders never wrote (library-only or Danbooru-only), the plan from the
           user's own lines (gen.py no longer takes a Danbooru post as template)
The question is the user's keep (r4: the keep pass is the measure), against novelty: tags the folders never wrote,
pairs no folder line writes together. Blind names in auto screening/v3eval/r5, as evalround.

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.explore_round plan [--slots 500]
    ... -m v3.explore_round read
"""
import argparse
import collections
import json
import os
import random
import sys
from math import comb

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3.evalround import ac1, anchors, folder  # noqa: E402
from v3.jobs import enqueue  # noqa: E402
from v3.store import DATA, batch, connect, sha1, tags_of  # noqa: E402

ROUND = "r5"
ARMS = ("base", "replay", "novel", "hot", "must")
HOT = 1.3
NOVEL = 8.0
BASE = {"1girl", "1boy", "solo", "hetero"}
RULE_TAGS = {"clothes aside", "lifted skirt"}      # put in by the finishing rules (finalize.py), not new to the user


def models():
    from v3.lm import OUT
    # once the replay model is the one in use (lm), it is its own replay model
    rep = OUT + "_replay"
    return {"m3": OUT, "replay": rep if os.path.exists(os.path.join(rep, "best.pt")) else OUT}


def folder_sets(corpus):
    """Tags the user's folders write, and the pairs they write together."""
    tags, pairs = set(), set()
    for L in corpus:
        if L.get("pre"):
            continue
        S = sorted(set(L["tags"]) - BASE)
        tags.update(S)
        for i in range(len(S)):
            for j in range(i + 1, len(S)):
                pairs.add((S[i], S[j]))
    return tags | RULE_TAGS, pairs


def must_pool(gen, mine):
    """Required tags for the `must` arm, by cast: in the model's vocabulary, never in the user's folders, written by
    at least 5 pretraining lines of the cast, not a character's own step (hair, eyes, name), nothing it never writes.
    For `pair` (r6_argon), exclude hand-consuming and whole-posture-overriding tags that inflate 2-person trash."""
    from hand_load import load_of
    from v3 import scene
    n = collections.defaultdict(collections.Counter)
    step = collections.defaultdict(collections.Counter)
    origin = {}
    for L in gen.lines:
        if not L.get("pre"):
            continue
        for t, s in zip(L["tags"], L["steps"]):
            n[L["cast"]][t] += 1
            step[t][s] += 1
            origin.setdefault(t, "danbooru" if L.get("extra") else "library")
            if not L.get("extra"):
                origin[t] = "library"

    def pair_safe(t):
        return not load_of(t) and "posture" not in {k for k, _ in scene.row(t).get("states", [])}

    pool = {}
    for cast in ("solo", "pair"):
        pool[cast] = sorted(t for t, c in n[cast].items() if c >= 5 and t not in mine and t in gen.ix
                            and not gen.never[gen.ix[t]] and step[t].most_common(1)[0][0] != 0
                            and (cast != "pair" or pair_safe(t)))
    return pool, origin


def plan(args):
    from v3.produce import Producer
    M = models()
    if not os.path.exists(os.path.join(M["replay"], "best.pt")):
        sys.exit(f"no replay model yet ({M['replay']}): run v3.replay first")
    rnd = lambda a: random.Random(f"{ROUND}-{a}")  # noqa: E731
    P = {"base": Producer(rnd("base"), state=None, model_dir=M["m3"]),
        "hot": Producer(rnd("hot"), state=None, model_dir=M["m3"], temp=HOT),
        "replay": Producer(rnd("replay"), state=None, model_dir=M["replay"]),
        "novel": Producer(rnd("novel"), state=None, model_dir=M["replay"]),
        "must": Producer(rnd("must"), state=None, model_dir=M["m3"])}
    P["novel"].gen.set_novel(NOVEL)
    mine, _ = folder_sets(P["base"].gen.lines)
    pool, origin = must_pool(P["must"].gen, mine)
    for cast, v in pool.items():
        print(f"required-tag pool {cast}: {len(v)} ({sum(origin[t] == 'danbooru' for t in v)} Danbooru-only)", flush=True)
    json.dump({"models": M, "hot": HOT, "novel": NOVEL, "pool": pool, "origin": {t: origin[t] for v in pool.values() for t in v}},
              open(os.path.join(DATA, f"explore_{ROUND}.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    con = connect()
    os.makedirs(folder(ROUND), exist_ok=True)
    done = {json.loads(pl)["slot"] for pl, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (ROUND,))}
    rng = random.Random(f"eval-{ROUND}")
    n_jobs = 0
    for k in range(args.slots):
        cast = "solo" if k % 2 == 0 else "pair"
        seed = rng.getrandbits(48)
        must = [rng.choice(pool[cast])]
        if k in done:
            continue
        rows = [(a, P[a].one(cast, must=must if a == "must" else ())) for a in ARMS]
        with batch(con):
            for a, T in rows:
                name = "e" + sha1(ROUND, k, a)[:10]
                payload = {"round": ROUND, "slot": k, "cast": cast, "arm": a, "seed": seed, "draw": 0,
                           "text": ", ".join(T), "name": name, "folder": folder(ROUND),
                           "must": must if a == "must" else [], "short": list(P[a].short) if a == "must" else []}
                enqueue(con, "render", (ROUND, k, a), payload)
                n_jobs += 1
                if random.Random(f"dup-{ROUND}-{k}-{a}").random() < args.repeats:
                    dup = dict(payload, arm="dup", dup_of=name, name="e" + sha1(ROUND, k, a, "dup")[:10])
                    enqueue(con, "render", (ROUND, k, a, "dup"), dup)
                    n_jobs += 1
        if k % 20 == 0:
            print(f"slot {k}: {n_jobs} jobs", flush=True)
    if args.anchors and not os.path.exists(os.path.join(DATA, f"anchors_{ROUND}.json")):
        args.round = ROUND
        anchors(args, con)
    print(n_jobs, "render jobs queued for", folder(ROUND), flush=True)


def mc(x, y):
    n, k = x + y, min(x, y)
    return min(1.0, 2 * sum(comb(n, i) for i in range(k + 1)) / 2 ** n) if n else 1.0


def read(args):
    """Per arm and cast: thrown out, kept, and the novelty of what was drawn and of what was kept (a tag the folders
    never wrote; the share of a prompt's pairs no folder line writes together); `found` = kept pictures with a new
    tag, per 100 drawn. Then every arm against base on the same slots (exact McNemar)."""
    import numpy as np
    from v3.gen import Gen
    meta = json.load(open(os.path.join(DATA, f"explore_{ROUND}.json"), encoding="utf-8"))
    g = Gen(random.Random(0), device="cpu", model_dir=meta["models"]["m3"])
    mine, pairs = folder_sets(g.lines)
    d = folder(ROUND)
    trash, keep = (set(os.listdir(os.path.join(d, s))) if os.path.isdir(os.path.join(d, s)) else set()
                   for s in ("_Trash", "_Keep"))
    con = connect()
    jobs = [json.loads(p) for p, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (ROUND,))]
    dups = [(int(p["name"] + ".png" in s), int(p["dup_of"] + ".png" in s)) for p in jobs if p.get("dup_of")
            for s in (trash, keep)]
    jobs = [p for p in jobs if p["arm"] != "dup"]
    for p in jobs:
        S = sorted({t.replace("_", " ") for t in tags_of(p["text"])} - BASE)
        p["new"] = [t for t in S if t not in mine]
        P = [(S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S)) if S[i] in mine and S[j] in mine]
        p["np"] = sum(x not in pairs for x in P) / max(len(P), 1)
        p["y"], p["k"] = int(p["name"] + ".png" in trash), int(p["name"] + ".png" in keep)
    if dups:
        k_, pa = ac1(dups)
        print(f"duplicates (thrown out and kept): n {len(dups)}, agreement {pa:.3f}, AC1 {k_:.3f}")
    print(f"{'arm':7s} {'cast':5s} {'n':>4s} {'trash':>6s} {'keep':>6s} {'newtag':>7s} {'newpair':>8s} "
          f"{'keep|newtag':>12s} {'newpair|kept':>13s} {'found':>6s}")
    for cast in ("solo", "pair", "all"):
        for a in ARMS:
            R = [p for p in jobs if p["arm"] == a and cast in (p["cast"], "all")]
            if not R:
                continue
            nt = [p for p in R if p["new"]]
            kp = [p for p in R if p["k"]]
            print(f"{a:7s} {cast:5s} {len(R):4d} {np.mean([p['y'] for p in R]):6.3f} {np.mean([p['k'] for p in R]):6.3f} "
                  f"{len(nt) / len(R):7.3f} {np.mean([p['np'] for p in R]):8.3f} "
                  f"{(np.mean([p['k'] for p in nt]) if nt else float('nan')):12.3f} "
                  f"{(np.mean([p['np'] for p in kp]) if kp else float('nan')):13.3f} "
                  f"{100 * sum(p['k'] for p in nt) / len(R):6.2f}")
    by = {(p["slot"], p["arm"]): p for p in jobs}
    print("\nagainst base on the same slots: base worse-only / arm worse-only (p)")
    for what, key, sign in (("trash", "y", 1), ("keep", "k", -1)):
        for cast in ("solo", "pair", "all"):
            out = []
            for a in ARMS[1:]:
                sl = [s for (s, arm), p in by.items() if arm == "base" and cast in (p["cast"], "all") and (s, a) in by]
                x = sum(sign * (by[(s, "base")][key] - by[(s, a)][key]) > 0 for s in sl)
                y = sum(sign * (by[(s, a)][key] - by[(s, "base")][key]) > 0 for s in sl)
                out.append(f"{a} {x}/{y} ({mc(x, y):.3f})")
            print(f"  {what:5s} {cast:4s} " + "  ".join(out))
    M = [p for p in jobs if p["arm"] == "must"]
    if M:
        origin = meta["origin"]
        print("\nmust arm by the required tag's origin:")
        for o in ("library", "danbooru"):
            R = [p for p in M if origin.get(p["must"][0]) == o]
            if R:
                print(f"  {o:8s} n {len(R):4d}  kept in prompt {np.mean([p['must'][0] in tags_of(p['text']) or p['must'][0].replace(' ', '_') in tags_of(p['text']) for p in R]):.3f}"
                      f"  trash {np.mean([p['y'] for p in R]):.3f}  keep {np.mean([p['k'] for p in R]):.3f}")
    kept_new = collections.Counter(t for p in jobs if p["k"] for t in p["new"])
    print("\nnew tags in kept pictures:", ", ".join(f"{t} {c}" for t, c in kept_new.most_common(40)) or "-")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["plan", "read"])
    ap.add_argument("--slots", type=int, default=400)
    ap.add_argument("--repeats", type=float, default=0.02)
    ap.add_argument("--anchors", type=int, default=60)
    a = ap.parse_args()
    {"plan": plan, "read": read}[a.cmd](a)
