"""How new is a generated prompt? Its nearest line in the user's folders (Jaccard over tags, base tags aside), against
the folders' own lines (each against the rest: what 'a different picture' looks like in the user's own data), and
which tag pairs it writes that no folder line has together."""
import json
import os
import random
import sys

import numpy as np
from scipy import sparse

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
from v3.lm import OUT  # noqa: E402
from v3.store import connect, tags_of  # noqa: E402

sys.stdout.reconfigure(encoding="utf-8")
BASE = {"1girl", "1boy", "solo", "hetero"}
C = json.load(open(os.path.join(OUT, "corpus.json"), encoding="utf-8"))["corpus"]
mine = [(L["cast"], set(L["tags"]) - BASE) for L in C if not L.get("pre")]
ix = {}
for _, S in mine:
    for t in S:
        ix.setdefault(t, len(ix))


def mat(sets):
    r, c = [], []
    for i, S in enumerate(sets):
        for t in S:
            if t in ix:
                r.append(i); c.append(ix[t])
    return sparse.csr_matrix((np.ones(len(r), np.float32), (r, c)), shape=(len(sets), len(ix)))


M = mat([S for _, S in mine])
size = np.asarray(M.sum(1)).ravel()


def nearest(sets, self_rows=None):
    Q = mat(sets)
    inter = (Q @ M.T).toarray()
    qs = np.asarray(Q.sum(1)).ravel()[:, None]
    J = inter / np.maximum(qs + size[None, :] - inter, 1)
    if self_rows is not None:
        J[np.arange(len(sets)), self_rows] = -1
    return J.max(1)


rng = random.Random(0)
con = connect()
gen = [json.loads(p) for p, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = '20261017'")]
gen = rng.sample(gen, 1500)
G = [(p["cast"], {t.replace("_", " ") for t in tags_of(p["text"])} - BASE) for p in gen]
own = rng.sample(range(len(mine)), 1500)
# pairs written together somewhere in the folders
pairs = set()
for _, S in mine:
    L = sorted(S)
    for i in range(len(L)):
        for j in range(i + 1, len(L)):
            pairs.add((L[i], L[j]))


def new_pairs(S):
    L = sorted(t for t in S if t in ix)
    P = [(L[i], L[j]) for i in range(len(L)) for j in range(i + 1, len(L))]
    return sum(p not in pairs for p in P) / max(len(P), 1)


for cast in ("solo", "pair"):
    gi = [i for i, (c, _) in enumerate(G) if c == cast]
    oi = [k for k in own if mine[k][0] == cast]
    jg = nearest([G[i][1] for i in gi])
    jo = nearest([mine[k][1] for k in oi], self_rows=np.array(oi))
    q = lambda a: " / ".join(f"{np.quantile(a, x):.2f}" for x in (0.1, 0.5, 0.9))  # noqa: E731
    print(f"{cast}: nearest folder line, Jaccard 10%/50%/90%   generated {q(jg)}   folder lines vs the rest {q(jo)}")
    print(f"      share with a near-copy (J >= .8): generated {np.mean(jg >= .8):.1%}   folder lines {np.mean(jo >= .8):.1%}")
    print(f"      tag pairs no folder line writes together: generated {np.mean([new_pairs(G[i][1]) for i in gi]):.1%}")
