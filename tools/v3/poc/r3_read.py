"""r3: paired tests by slot, the mix each arm drew, the standing pairs, the anchors' disagreements."""
import collections
import json
import os
import sys
from math import comb

import numpy as np
from common import eval_rows
from v3.risk import load_features
from v3.evalround import folder
from v3.store import DATA

sys.stdout.reconfigure(encoding="utf-8")
rows = [r for r in eval_rows() if r["round"] == "r3"]
by = {(r["cast"], r["slot"], r["arm"]): r for r in rows}


def mc(cast, a, b):
    x = y = 0
    for (c, s, arm), r in by.items():
        if c == cast and arm == a and (c, s, b) in by:
            u, v = r["y"], by[(c, s, b)]["y"]
            x += u > v; y += v > u
    n = x + y; k = min(x, y)
    return x, y, (min(1, 2 * sum(comb(n, i) for i in range(k + 1)) / 2 ** n) if n else 1)


for cast in ("solo", "pair"):
    for a, b in (("v3s", "v3d"), ("v3s", "v3e"), ("v3d", "v3e")):
        x, y, p = mc(cast, a, b)
        print(f"{cast} {a} worse-only {x} / {b} worse-only {y}  p={p:.3f}")
x, y, p = mc("solo", "stand0", "stand1")
print(f"standing: as written worse-only {x} / with cowboy shot worse-only {y}  p={p:.3f}")
print("\narm mix (draw 0): nsfw, hands, garments, tags, trash")
for cast in ("solo", "pair"):
    for a in ("v3s", "v3d", "v3e"):
        R = [r for r in rows if r["cast"] == cast and r["arm"] == a]
        L = np.array([load_features(r["T"]) for r in R])
        print(f"  {cast} {a}: nsfw {np.mean([r['nsfw'] for r in R]):.2f} hands {L[:, 1].mean() * 4:.2f} garments {L[:, 2].mean() * 4:.2f} "
              f"tags {L[:, 0].mean() * 30:.1f} trash {np.mean([r['y'] for r in R]):.3f}")
# standing: what the tagger saw on trashed ones
S = [r for r in rows if r["arm"] in ("stand0", "stand1")]
VIEW = ["multiple_views", "comic", "split_screen", "4koma", "collage", "reference_sheet", "variations", "inset", "2girls", "multiple_girls"]
t = [r for r in S if r["y"]]
print(f"\nstanding test: {len(t)} trashed of {len(S)}; split view / extra girl on trashed {np.mean([max(r['seen'].get(v, 0) for v in VIEW) >= .35 for r in t]):.2f}")
# anchors
anc = json.load(open(os.path.join(DATA, "anchors_r3.json")))
tr = set(os.listdir(os.path.join(folder("r3"), "_Trash")))
c = collections.Counter((a["label"], "trash" if n in tr else "pass") for n, a in anc.items())
print("\nanchors (then -> now):", dict(c))
