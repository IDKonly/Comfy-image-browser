"""A8. If a girl+boy prompt's fate is mostly the prompt's (A1: latent correlation ~0.9 across seeds), a picture
judges its prompt: does draw 1's judge score tell draw 2's fate (another seed)?"""
import collections
import sys

import numpy as np
from common import eval_rows
from sklearn.metrics import roc_auc_score
from v3.picjudge import PicJudge

sys.stdout.reconfigure(encoding="utf-8")
pj = PicJudge()
two = collections.defaultdict(dict)
for r in eval_rows():
    if r["round"] == "r2" and r["arm"] == "v3c":
        two[(r["cast"], r["slot"])][r["draw"]] = (pj.score(r["seen"], r["T"]), r["y"])
for cast in ("solo", "pair"):
    P = [d for (c, s), d in two.items() if c == cast and len(d) == 2]
    x = [d[0][0] for d in P] + [d[1][0] for d in P]
    y_other = [d[1][1] for d in P] + [d[0][1] for d in P]
    y_self = [d[0][1] for d in P] + [d[1][1] for d in P]
    lab_other = [d[0][1] for d in P] + [d[1][1] for d in P]
    print(f"{cast}: judge score of one draw -> fate of the OTHER draw AUC {roc_auc_score(y_other, x):.3f}; of itself {roc_auc_score(y_self, x):.3f}")
    # policy: draw once; if the user would trash it (oracle) or the judge scores it in the top q, write a new prompt
    base = np.mean([d[0][1] for d in P])
    other_given_trash = np.mean([d[1][1] for d in P if d[0][1]]) if any(d[0][1] for d in P) else float('nan')
    print(f"   P(trash) {base:.3f}; P(second seed trashed | first trashed) {other_given_trash:.2f} -> re-seeding a failed prompt mostly fails again")
