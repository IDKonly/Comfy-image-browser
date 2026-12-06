"""Before any picture: the arms' prompts side by side (300 each, by cast).

  risk        the risk model's mean P(judge fails) and P(user throws out | passed)
  fixed       the share of prompts the finishing step (finalize) changes: what the generator got wrong
  plausible   the share within the tag-screening range (plausible.py)
  novel       the share of tag pairs the tag-screening lines never wrote together
  chars       distinct named characters in 300
  length      median tags

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.offline [--n 300]
"""
import argparse
import os
import random
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=300)
    a = ap.parse_args()
    from finalize import finalize
    from plausible import get as plaus
    from treegen import TreeGen, tag_screening_lines
    from v3.evalround import her
    from v3.gen import Gen
    from v3.risk import Risk
    risk, P = Risk(), plaus()
    solo, pair = tag_screening_lines()
    seen = {}
    for cast, L in (("solo", solo), ("pair", pair)):
        s = set()
        for T in L:
            S = sorted(set(T))
            s.update((S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S)))
        seen[cast] = s
    g3 = Gen(random.Random(7))
    for cast in ("solo", "pair"):
        tg = TreeGen(random.Random(7), cast)
        for arm, make in (("v22", tg.plausible_one), ("v3", lambda: g3.one(cast))):
            raw = [make() for _ in range(a.n)]
            fin = [finalize(T) for T in raw]
            r = [risk.score(T) for T in fin]
            nov = []
            for T in fin:
                S = sorted(set(T))
                pairs = [(S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S))]
                nov.append(np.mean([p not in seen[cast] for p in pairs]) if pairs else 0)
            print(f"{cast:5s} {arm:4s} fail {np.mean([x['fail'] for x in r]):.3f}  trash {np.mean([x['trash'] for x in r]):.3f}  "
                  f"fixed {np.mean([a_ != b for a_, b in zip(raw, fin)]):.2f}  plausible {np.mean([P.plausible(T) for T in fin]):.2f}  "
                  f"novel {np.mean(nov):.3f}  chars {len({her(T) for T in fin} - {None})}  length {np.median([len(T) for T in fin]):.0f}",
                  flush=True)
            print("     e.g.", ", ".join(fin[0])[:300])


if __name__ == "__main__":
    main()
