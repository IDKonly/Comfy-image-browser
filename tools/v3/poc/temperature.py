"""Sampling temperature / top-p against novelty and risk: does a hotter generator find new tags and new pairings,
and what does it cost? Production generator (Producer: 8 drafts, risk + dual price), its state not saved; CPU."""
import json
import os
import random
import sys
import time

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
import v3.gen as G  # noqa: E402
from v3.lm import OUT  # noqa: E402
from v3.produce import Producer  # noqa: E402

sys.stdout.reconfigure(encoding="utf-8")
BASE = {"1girl", "1boy", "solo", "hetero"}
C = json.load(open(os.path.join(OUT, "corpus.json"), encoding="utf-8"))["corpus"]
mine = set()
pairs = set()
for L in C:
    if L.get("pre"):
        continue
    S = sorted(set(L["tags"]) - BASE)
    mine.update(S)
    for i in range(len(S)):
        for j in range(i + 1, len(S)):
            pairs.add((S[i], S[j]))
N = int(sys.argv[1]) if len(sys.argv) > 1 else 120
SETTINGS = [(1.0, 1.0), (1.4, 0.95), (1.4, 1.0), (1.8, 1.0)]
p = Producer(random.Random(0), state=None)
for temp, top in SETTINGS:
    G.T, G.TOP_P = temp, top
    p.gen.rng = random.Random(1)
    rows, t0 = [], time.time()
    for k in range(N):
        cast = "solo" if k % 2 == 0 else "pair"
        T = p.one(cast)
        S = sorted(set(T) - BASE)
        out = [t for t in S if t not in mine]
        P = [(S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S)) if S[i] in mine and S[j] in mine]
        r = p.risk.score(T)
        rows.append({"cast": cast, "out": out, "newpair": sum(x not in pairs for x in P) / max(len(P), 1),
                     "fail": r["fail"], "trash": p.pair_risk.score(T) if cast == "pair" else r["trash"], "n": len(T)})
    print(f"T {temp} top-p {top}: prompts with a tag outside the folders {np.mean([bool(x['out']) for x in rows]):.1%}, "
          f"new pairs {np.mean([x['newpair'] for x in rows]):.1%}, risk fail {np.mean([x['fail'] for x in rows]):.3f}, "
          f"risk thrown out {np.mean([x['trash'] for x in rows]):.3f}, tags {np.mean([x['n'] for x in rows]):.1f} "
          f"({time.time() - t0:.0f} s)", flush=True)
    seen = sorted({t for x in rows for t in x["out"]})
    print(f"   outside tags ({len(seen)}): {', '.join(seen[:30])}", flush=True)
