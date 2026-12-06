"""A9. Girl+boy fate is the prompt's (A1), yet the prompt model reads it at AUC ~0.6. Better readers of the prompt,
trained on week1 + r1, tested on r2 pair prompts: tag LR (now), + SFW/act features, GBDT, nearest trashed prompts."""
import collections
import sys

import numpy as np
from common import label_rows, NSFW
from scipy.sparse import csr_matrix, hstack
from sklearn.ensemble import HistGradientBoostingClassifier
from sklearn.linear_model import LogisticRegression
from sklearn.metrics import roc_auc_score
from v3.risk import CAST, load_features

sys.stdout.reconfigure(encoding="utf-8")
rows = [r for r in label_rows() if r["pair"]]
tr = [r for r in rows if r["set"] != "r2"]; te = [r for r in rows if r["set"] == "r2"]
print(len(tr), "train pair pictures,", len(te), "test (r2)")
ACT = ("sex", "vaginal", "fellatio", "paizuri", "handjob", "anal", "cowgirl position", "missionary", "doggystyle", "irrumatio")


def dense(r):
    T = set(r["T"])
    return load_features(r["T"]) + [float(any(t in T for t in NSFW)), float(any(t in T for t in ACT)),
                                    float("pov" in T), float(not any(t in T for t in NSFW))]


def sparse(R, vocab=None):
    if vocab is None:
        n = collections.Counter(t for r in R for t in set(r["T"]) if t not in CAST)
        vocab = sorted(t for t, c in n.items() if c >= 5)
    ix = {t: i for i, t in enumerate(vocab)}
    r_, c_ = [], []
    for i, r in enumerate(R):
        for t in set(r["T"]):
            if t in ix:
                r_.append(i); c_.append(ix[t])
    return csr_matrix((np.ones(len(r_)), (r_, c_)), shape=(len(R), len(vocab))), vocab


S_tr, voc = sparse(tr); S_te, _ = sparse(te, voc)
D_tr = np.array([dense(r) for r in tr]); D_te = np.array([dense(r) for r in te])
y_tr = np.array([r["y"] for r in tr]); y_te = np.array([r["y"] for r in te])
print("test trash", y_te.mean().round(3))
for C in (0.03, 0.1, 0.3):
    print(f"  tag LR C={C}: {roc_auc_score(y_te, LogisticRegression(C=C, max_iter=3000).fit(S_tr, y_tr).predict_proba(S_te)[:, 1]):.3f}")
print(f"  SFW/act/load numbers alone: {roc_auc_score(y_te, LogisticRegression(max_iter=3000).fit(D_tr, y_tr).predict_proba(D_te)[:, 1]):.3f}")
print(f"  tags + numbers LR: {roc_auc_score(y_te, LogisticRegression(C=0.1, max_iter=3000).fit(hstack([S_tr, csr_matrix(D_tr)]).tocsr(), y_tr).predict_proba(hstack([S_te, csr_matrix(D_te)]).tocsr())[:, 1]):.3f}")
gb = HistGradientBoostingClassifier(max_iter=300, learning_rate=0.05, max_leaf_nodes=15, l2_regularization=1.0, random_state=0)
print(f"  GBDT tags + numbers: {roc_auc_score(y_te, gb.fit(np.hstack([S_tr.toarray(), D_tr]), y_tr).predict_proba(np.hstack([S_te.toarray(), D_te]))[:, 1]):.3f}")
# nearest prompts: Jaccard to the k most similar training prompts, their trash share
TR = [set(r["T"]) - CAST for r in tr]
def knn(r, k=15):
    s = set(r["T"]) - CAST
    sims = sorted(((len(s & t) / len(s | t), y) for t, y in zip(TR, y_tr)), reverse=True)[:k]
    return np.mean([y for _, y in sims])
print(f"  nearest 15 prompts' trash share: {roc_auc_score(y_te, [knn(r) for r in te]):.3f}")
# which week1/r1-learnt tags carry the weight
m = LogisticRegression(C=0.1, max_iter=3000).fit(S_tr, y_tr)
w = sorted(zip(m.coef_[0], voc))
print("  riskiest tags:", ", ".join(f"{t} {c:+.2f}" for c, t in w[::-1][:15]))
print("  safest tags:", ", ".join(f"{t} {c:+.2f}" for c, t in w[:12]))
