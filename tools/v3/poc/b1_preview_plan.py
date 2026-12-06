"""B1. Low-step preview (review §2.3 B): draw sorted eval pictures again on the same prompt and seed with STEPS
sampling steps (the workflow's 30 otherwise), read them with the tagger, and ask whether the preview tells the
final picture's fate. Queues render jobs (round pv1); the supervisor draws them and the tagger reads them."""
import os
import random
import sys

from common import eval_rows
from v3.evalround import OUT
from v3.jobs import enqueue
from v3.store import batch, connect, sha1

STEPS = int(sys.argv[1]) if len(sys.argv) > 1 else 8
rows = eval_rows()
rng = random.Random(5)
pick = []
for cast in ("solo", "pair"):
    R = [r for r in rows if r["cast"] == cast]
    t = [r for r in R if r["y"]]
    k = [r for r in R if not r["y"]]
    pick += t + rng.sample(k, min(len(k), len(t) + 40))
folder = os.path.join(OUT, "auto screening", "v3poc", f"pv{STEPS}")
os.makedirs(folder, exist_ok=True)
con = connect()
with batch(con):
    for r in pick:
        name = "p" + sha1("pv", STEPS, r["render"])[:10]
        enqueue(con, "render", ("pv", STEPS, r["render"]),
                {"round": f"pv{STEPS}", "slot": r["slot"], "cast": r["cast"], "arm": "preview", "seed": r["seed"],
                 "text": r["text"], "name": name, "folder": folder, "steps": STEPS, "of": r["render"]})
print(len(pick), "preview jobs queued (", sum(r["y"] for r in pick), "of them trashed finals ) ->", folder)
