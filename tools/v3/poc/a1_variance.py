"""A1. How much of a picture's fate is its prompt, its seed, its character? (review §2.1: GLMM)
  - two-seed data (r2 v3c): same prompt, two seeds -> prompt share of the variance (latent-scale ICC)
  - mixed logistic regression: trash ~ arm + nsfw + (1|slot) + (1|character) [+ (1|prompt)], variational Bayes
"""
import collections
import sys

import numpy as np
from common import eval_rows

rows = eval_rows()
sys.stdout.reconfigure(encoding="utf-8")
# 1. the same prompt on two seeds
two = collections.defaultdict(dict)
for r in rows:
    if r["round"] == "r2" and r["arm"] == "v3c":
        two[(r["cast"], r["slot"])][r["draw"]] = r["y"]
for cast in ("solo", "pair"):
    P = [(d[0], d[1]) for (c, s), d in two.items() if c == cast and len(d) == 2]
    a = np.array(P)
    p = a.mean()
    both, one = int((a.sum(1) == 2).sum()), int((a.sum(1) == 1).sum())
    exp_both = len(P) * p * p
    # tetrachoric-like: the concordance a binary random intercept explains; latent ICC by matching P(both)
    from scipy.stats import norm, multivariate_normal
    z = norm.ppf(p)
    best = min(np.linspace(0, .99, 100), key=lambda rho: abs(multivariate_normal([0, 0], [[1, rho], [rho, 1]]).cdf([z, z]) - both / len(P)))
    print(f"{cast}: {len(P)} prompts on two seeds, trash {p:.3f}; both trashed {both} (independent seeds would give {exp_both:.1f}), "
          f"one only {one}; latent correlation of the two draws (prompt share) ~{best:.2f}")

# 2. mixed model
from statsmodels.genmod.bayes_mixed_glm import BinomialBayesMixedGLM
import pandas as pd
from v3.characters import Cards
C = Cards()
df = pd.DataFrame([{"y": r["y"], "arm": f"{r['round']}:{r['arm']}", "cast": r["cast"], "nsfw": int(r["nsfw"]),
                    "slot": f"{r['round']}:{r['cast']}:{r['slot']}", "char": (C.match(r["T"]) or {}).get("label") or "none",
                    "prompt": r["text"]} for r in rows])
for cast in ("solo", "pair"):
    d = df[df.cast == cast].reset_index(drop=True)
    for vc in (["slot", "char"], ["slot", "char", "prompt"]):
        m = BinomialBayesMixedGLM.from_formula("y ~ C(arm) + nsfw", {k: f"0 + C({k})" for k in vc}, d).fit_vb()
        sd = dict(zip(vc, np.exp(m.vcp_mean)))
        fe = dict(zip(m.model.exog_names, m.fe_mean))
        print(f"\n{cast} GLMM {'+'.join(vc)}: random-effect SDs (logit) " + ", ".join(f"{k} {v:.2f}" for k, v in sd.items()))
        print("   fixed:", ", ".join(f"{k.replace('C(arm)[T.', '').rstrip(']')} {v:+.2f}" for k, v in fe.items()))
