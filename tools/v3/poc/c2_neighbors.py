"""C2. The 'embed every tag, nudge one with noise, take a neighbour' idea: what a tag's neighbours are in the
content model's own embedding (learnt from co-occurrence), against neighbours that share its slot."""
import os
import sys

import numpy as np
import torch
import common  # noqa: F401
from v3.store import DATA

sys.stdout.reconfigure(encoding="utf-8")
st = torch.load(os.path.join(DATA, "lm", "best.pt"), map_location="cpu", weights_only=False)
V = st["vocab"]
E = st["model"]["tok.weight"].numpy()
E = E / np.linalg.norm(E, axis=1, keepdims=True)
ix = {t: i for i, t in enumerate(V)}
for t in ["classroom", "pleated skirt", "smile", "beach", "glasses", "cowgirl position", "ponytail"]:
    if t not in ix:
        continue
    sims = E @ E[ix[t]]
    nn = [V[j] for j in np.argsort(-sims)[1:9]]
    print(f"{t:18s} -> {', '.join(nn)}")
