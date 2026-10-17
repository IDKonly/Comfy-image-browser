"""A2b. Selection strategies offline on one candidate pool per slot (review §2.2).
  natural     the first candidate (what the generator writes)
  best8       r1's v3s: the safest of the first 8
  rating      r2's v3c: the safest of the first 8 sharing the first's rating
  stratum     review proposal 1: the safest of the first 8 sharing the first's stratum (rating, stage, hand bucket,
              garment bucket), drawn until 8 share it (pool of 32)
  dual        review proposal 2: best8 with an online price lambda*log(p*/p^) on each category (rating, hand bucket,
              garment bucket, place) towards the natural shares
Scored by the risk model (the proxy that cut solo trash 15% -> 2% in r1) and by distance to the natural mix."""
import collections
import math
import random
import sys

import numpy as np
from common import eval_rows  # noqa: F401  (path setup)
from finalize import finalize
from plausible import is_place
from v3.gen import Gen
from v3.risk import Risk, load_features

sys.stdout.reconfigure(encoding="utf-8")
SLOTS, POOL, N = int(sys.argv[1]) if len(sys.argv) > 1 else 120, 32, 8
risk = Risk()
g = Gen(random.Random(11), device="cpu")


def cats(T, rating):
    L = load_features(T)
    return {"rating": rating, "hands": min(int(round(L[1] * 4)), 2), "slots": min(int(round(L[2] * 4)), 3),
            "place": any(is_place(t) for t in T)}


def util(T):
    r = risk.score(T)
    return (1 - r["fail"]) * (1 - r["trash"]), r["fail"]


for cast in ("solo", "pair"):
    pools = []
    for k in range(SLOTS):
        P = []
        for _ in range(POOL):
            T = finalize(g.one(cast))
            p = g.last["plan"]
            u, f = util(T)
            P.append({"T": T, "u": u, "f": f, "c": cats(T, p["rating"]), "stage": p["stage"]})
        pools.append(P)
    nat = [P[0] for P in pools]
    target = collections.Counter((k, v) for c in nat for k, v in c["c"].items())

    def pick_best8(P):
        return max(P[:N], key=lambda x: x["u"])

    def pick_rating(P):
        Q = [x for x in P if x["c"]["rating"] == P[0]["c"]["rating"]][:N]
        return max(Q, key=lambda x: x["u"])

    def pick_stratum(P):
        key = lambda x: (x["c"]["rating"], x["stage"], x["c"]["hands"], x["c"]["slots"])
        Q = [x for x in P if key(x) == key(P[0])][:N]
        return max(Q, key=lambda x: x["u"])
    out = {"natural": nat, "best8": [pick_best8(P) for P in pools], "rating": [pick_rating(P) for P in pools],
           "stratum": [pick_stratum(P) for P in pools]}
    for lam in (0.5, 2.0):
        seen, chosen = collections.Counter(), []
        for i, P in enumerate(pools):
            def score(x):
                s = math.log(max(x["u"], 1e-6))
                for kv in x["c"].items():
                    ps = target[kv] / SLOTS
                    ph = (seen[kv] + 1) / (i + 2)
                    s += lam * math.log(ps / ph) if ps > 0 else 0
                return s
            x = max(P[:N], key=score)
            chosen.append(x)
            seen.update(x["c"].items())
        out[f"dual{lam}"] = chosen

    def tv(sel):
        got = collections.Counter((k, v) for c in sel for k, v in c["c"].items())
        keys = {kv[0] for kv in target}
        return np.mean([0.5 * sum(abs(got[(k, v)] - target[(k, v)]) for v in {kv[1] for kv in target if kv[0] == k} | {kv[1] for kv in got if kv[0] == k}) / SLOTS for k in keys])
    print(f"\n{cast} ({SLOTS} slots, pool {POOL}): mean P(fail), mean utility, distance to the natural mix (mean total variation over rating/hands/garments/place)")
    for name, sel in out.items():
        sh = collections.Counter(x["c"]["rating"] for x in sel)
        print(f"  {name:8s} fail {np.mean([x['f'] for x in sel]):.3f}  util {np.mean([x['u'] for x in sel]):.3f}  TV {tv(sel):.3f}  "
              f"nsfw {sh['nsfw'] / SLOTS:.2f}  hands {np.mean([x['c']['hands'] for x in sel]):.2f}  garments {np.mean([x['c']['slots'] for x in sel]):.2f}  "
              f"place {np.mean([x['c']['place'] for x in sel]):.2f}")
