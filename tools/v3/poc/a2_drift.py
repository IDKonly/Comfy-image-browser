"""A2. Does choosing the safest of 8 drift to plain prompts? (review §2.2: "always few tags, 0-1 garments, no hands")
Chosen arms against their unchosen twin (same generator, one draw), r1 and r2."""
import collections
import sys

import numpy as np
from common import eval_rows
from v3.risk import load_features
from v3 import scene

sys.stdout.reconfigure(encoding="utf-8")
rows = eval_rows()
STAGE = scene.KB  # noqa


def stage_of(T):
    from hierarchy import stage_ratios  # noqa
    return None


def place(T):
    from plausible import is_place
    return any(is_place(t) for t in T)


print(f"{'set':10s} {'n':>4s} {'tags':>5s} {'hands':>5s} {'slots':>5s} {'nsfw':>5s} {'place':>5s} {'chars':>5s} {'trash':>6s}")
for rnd, cast, arms in (("r1", "solo", ("v22", "v22s", "v3", "v3s", "app")), ("r1", "pair", ("v22", "v22s", "v3", "v3s")),
                        ("r2", "solo", ("v3s", "v3c")), ("r2", "pair", ("v3s", "v3c"))):
    for a in arms:
        R = [r for r in rows if r["round"] == rnd and r["cast"] == cast and r["arm"] == a and r["draw"] == 0]
        L = np.array([load_features(r["T"]) for r in R])
        print(f"{rnd} {cast} {a:5s} {len(R):4d} {L[:, 0].mean() * 30:5.1f} {L[:, 1].mean() * 4:5.2f} {L[:, 2].mean() * 4:5.2f} "
              f"{np.mean([r['nsfw'] for r in R]):5.2f} {np.mean([place(r['T']) for r in R]):5.2f} "
              f"{len({t for r in R for t in r['T']}):5d} {np.mean([r['y'] for r in R]):6.3f}")
