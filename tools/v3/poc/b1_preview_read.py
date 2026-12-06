"""B1 read: does an 8-step preview of the same prompt and seed tell the 30-step picture's fate?"""
import json
import os
import sys

import numpy as np
from common import eval_rows
from sklearn.metrics import roc_auc_score
from v3.picjudge import PicJudge
from v3.store import connect, tags_of

sys.stdout.reconfigure(encoding="utf-8")
STEPS = int(sys.argv[1]) if len(sys.argv) > 1 else 8
VIEWS = ["multiple_views", "comic", "split_screen", "4koma", "collage", "reference_sheet", "variations", "inset",
         "2girls", "3girls", "multiple_girls"]
con = connect()
final = {r["render"]: r for r in eval_rows(con)}
pj = PicJudge()
jobs = {}
for pl, in con.execute("SELECT payload FROM job WHERE kind = 'render'"):
    p = json.loads(pl)
    if p.get("round") == f"pv{STEPS}":
        jobs[p["name"] + ".png"] = p
P = []
for f, tg, made in con.execute("""SELECT r.file, t.tags, r.made FROM render r JOIN tagger t ON t.render_id = r.id
                                  WHERE r.source LIKE ?""", (f"eval:pv{STEPS}:%",)):
    p = jobs[os.path.basename(f)]
    o = final[p["of"]]
    seen = json.loads(tg)
    P.append({"cast": o["cast"], "y": o["y"], "pv_seen": seen, "fin_seen": o["seen"], "T": o["T"]})
print(len(P), "previews read")
judge = lambda s: int(max(s.get(t, 0) for t in VIEWS) >= 0.35)
for cast in ("solo", "pair", None):
    Q = [x for x in P if cast is None or x["cast"] == cast]
    y = np.array([x["y"] for x in Q], int)
    jp = np.array([judge(x["pv_seen"]) for x in Q], bool); jf = np.array([judge(x["fin_seen"]) for x in Q], bool)
    if not len(Q):
        continue
    sp = np.array([pj.score(x["pv_seen"], x["T"]) for x in Q]); sf = np.array([pj.score(x["fin_seen"], x["T"]) for x in Q])
    print(f"\n{cast or 'all'}: n {len(Q)}, trashed finals {y.sum()}")
    print(f"  tagger judge on preview vs on final: agree {np.mean(jp == jf):.3f}; final fails {jf.sum()}, preview catches {int((jp & jf).sum())}, preview false alarms {int((jp & ~jf).sum())}")
    print(f"  user trash AUC: picture judge on the final {roc_auc_score(y, sf):.3f}, on the preview {roc_auc_score(y, sp):.3f}")
    # early rejection by the preview's judge: trash removed vs good pictures lost
    print(f"  reject when the preview's tagger judge fails: trashed finals caught {int((jp & (y == 1)).sum())}/{y.sum()}, good finals lost {int((jp & (y == 0)).sum())}/{(1 - y).sum()}")
