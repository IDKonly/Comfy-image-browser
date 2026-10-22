"""Before r5: does the replay model write tags the folders never wrote (at T 1.0), against m3?"""
import os, random, sys
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
from v3.explore_round import BASE, folder_sets, models  # noqa: E402
from v3.produce import Producer  # noqa: E402
sys.stdout.reconfigure(encoding="utf-8")
M = models()
for name, d in (("m3", M["m3"]), ("replay", M["replay"])):
    p = Producer(random.Random(5), state=None, model_dir=d)
    mine, pairs = folder_sets(p.gen.lines)
    rows = []
    for k in range(200):
        T = p.one("solo" if k % 2 == 0 else "pair")
        S = sorted(set(T) - BASE)
        new = [t for t in S if t not in mine and t not in ("clothes aside", "lifted skirt")]
        P = [(S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S)) if S[i] in mine and S[j] in mine]
        r = p.risk.score(T)
        rows.append((new, sum(x not in pairs for x in P) / max(len(P), 1), r["fail"]))
    allnew = sorted({t for n, _, _ in rows for t in n})
    print(f"{name}: prompts with a new tag {np.mean([bool(n) for n, _, _ in rows]):.1%}, new pairs {np.mean([x for _, x, _ in rows]):.1%}, "
          f"risk fail {np.mean([f for _, _, f in rows]):.3f}; new tags ({len(allnew)}): {', '.join(allnew[:40])}", flush=True)
