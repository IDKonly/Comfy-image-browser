"""Probability the content model puts on tags the folders never wrote, step by step along generated prompts, and
whether such a tag ever gets inside the top-p nucleus (what sampling can draw)."""
import os, random, sys
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
from v3.explore_round import folder_sets, models  # noqa: E402
from v3.gen import Gen  # noqa: E402
sys.stdout.reconfigure(encoding="utf-8")
M = models()
for name, d in (("m3", M["m3"]), ("replay", M["replay"])):
    g = Gen(random.Random(3), device="cpu", model_dir=d)
    mine, _ = folder_sets(g.lines)
    out = np.array([not v.startswith("<") and v not in mine for v in g.vocab])
    torch = g.torch
    mass, inside, rank = [], [], []
    for k in range(60):
        T = g.one("solo" if k % 2 == 0 else "pair")
        ids = [g.ix["<bos>"]]
        # re-read the prompt the model wrote, as the model sees it (plan tokens from the last plan)
        pl = g.last["plan"]
        from v3.lm import len_token
        head = [f"<cast={pl['cast']}>", f"<rating={pl['rating']}>",
                "<stage=none>" if pl["stage"] is None else f"<stage={pl['stage']}>", len_token(pl["length"])]
        ids += [g.ix[t] for t in head] + [g.ix[t] for t in T if t in g.ix]
        with torch.no_grad():
            lg = g.net(torch.tensor([ids[:112]]))[0].float().numpy()
        for row in lg[5:]:
            row = row.copy(); row[g.never] = -np.inf
            p = np.exp(row - row.max()); p /= p.sum()
            mass.append(p[out].sum())
            order = np.argsort(-p); cut = np.searchsorted(np.cumsum(p[order]), 0.95) + 1
            inside.append(out[order[:cut]].any())
            rank.append(int(np.argmax(out[order])))
    print(f"{name}: mass on outside tags per step mean {np.mean(mass):.4f}, median {np.median(mass):.5f}, "
          f"steps with an outside tag in the 0.95 nucleus {np.mean(inside):.1%}, best outside tag rank median {np.median(rank):.0f}")
