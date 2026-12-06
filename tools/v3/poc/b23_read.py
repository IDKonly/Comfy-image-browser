"""B2 + B3 read: the tagger's pooled feature and the pose numbers as picture-judge inputs. Train week1 + r1, test r2."""
import collections
import json
import os
import sys

import numpy as np
from common import label_rows
from scipy.sparse import csr_matrix, hstack
from sklearn.decomposition import PCA
from sklearn.ensemble import HistGradientBoostingClassifier
from sklearn.linear_model import LogisticRegression
from sklearn.metrics import roc_auc_score
from v3.picjudge import features
from v3.store import DATA

sys.stdout.reconfigure(encoding="utf-8")
rows = label_rows()
E = np.load(os.path.join(DATA, "embed_labelled.npz"), allow_pickle=True)
emb = dict(zip(E["ids"], E["vecs"].astype(np.float32)))
pose = json.load(open(os.path.join(DATA, "pose_labelled.json"))) if os.path.exists(os.path.join(DATA, "pose_labelled.json")) else {}
rows = [r for r in rows if r["render"] in emb]
tr = [r for r in rows if r["set"] != "r2"]; te = [r for r in rows if r["set"] == "r2"]
print(len(tr), "train,", len(te), "test (r2)")


def sparse(R, vocab=None):
    F = [features(r["seen"], r["T"]) for r in R]
    if vocab is None:
        n = collections.Counter(k for f in F for k in f)
        vocab = sorted(k for k, c in n.items() if c >= 10)
    ix = {k: i for i, k in enumerate(vocab)}
    r_, c_, v_ = [], [], []
    for i, f in enumerate(F):
        for k, v in f.items():
            if k in ix:
                r_.append(i); c_.append(ix[k]); v_.append(v)
    return csr_matrix((v_, (r_, c_)), shape=(len(R), len(vocab))), vocab


def posef(r):
    p = pose.get(r["render"], {})
    want = 2 if r["pair"] else 1
    b = p.get("bodies", 0)
    return [b, abs(b - want), p.get("parts", 0), p.get("conf", 0), p.get("weak", 0), p.get("min_parts", 0)]


S_tr, voc = sparse(tr); S_te, _ = sparse(te, voc)
X_tr = np.stack([emb[r["render"]] for r in tr]); X_te = np.stack([emb[r["render"]] for r in te])
mu, sd = X_tr.mean(0), X_tr.std(0) + 1e-6
Z_tr, Z_te = (X_tr - mu) / sd, (X_te - mu) / sd
P_tr = np.array([posef(r) for r in tr], float); P_te = np.array([posef(r) for r in te], float)
pm, ps = P_tr.mean(0), P_tr.std(0) + 1e-6
y_tr = np.array([r["y"] for r in tr]); y_te = np.array([r["y"] for r in te]); pair = np.array([r["pair"] for r in te])


def rep(name, p):
    print(f"  {name:40s} all {roc_auc_score(y_te, p):.3f}  solo {roc_auc_score(y_te[~pair], p[~pair]):.3f}  pair {roc_auc_score(y_te[pair], p[pair]):.3f}")


rep("current judge (tag readings)", LogisticRegression(C=0.1, max_iter=3000).fit(S_tr, y_tr).predict_proba(S_te)[:, 1])
for C in (0.001, 0.01):
    rep(f"embedding LR C={C}", LogisticRegression(C=C, max_iter=5000).fit(Z_tr, y_tr).predict_proba(Z_te)[:, 1])
pca = PCA(64, random_state=0).fit(Z_tr)
Q_tr, Q_te = pca.transform(Z_tr), pca.transform(Z_te)
rep("embedding PCA64 LR", LogisticRegression(C=0.1, max_iter=5000).fit(Q_tr, y_tr).predict_proba(Q_te)[:, 1])
rep("tags + embedding PCA64 LR", LogisticRegression(C=0.1, max_iter=5000).fit(hstack([S_tr, csr_matrix(Q_tr / 10)]).tocsr(), y_tr).predict_proba(hstack([S_te, csr_matrix(Q_te / 10)]).tocsr())[:, 1])
gb = HistGradientBoostingClassifier(max_iter=400, learning_rate=0.04, max_leaf_nodes=15, l2_regularization=1.0, random_state=0)
rep("GBDT on embedding PCA64", gb.fit(Q_tr, y_tr).predict_proba(Q_te)[:, 1])
# ensembles: average ranks of the embedding model and the tag-reading model (and pose when present)
from scipy.stats import rankdata
pe = LogisticRegression(C=0.001, max_iter=5000).fit(Z_tr, y_tr).predict_proba(Z_te)[:, 1]
pt = LogisticRegression(C=0.1, max_iter=3000).fit(S_tr, y_tr).predict_proba(S_te)[:, 1]
rep("rank mean: embedding + tags", rankdata(pe) + rankdata(pt))
rep("rank mean: 2x embedding + tags", 2 * rankdata(pe) + rankdata(pt))
if pose:
    # pose on girl+boy pictures only: compare on those
    have = np.array([r["render"] in pose for r in te])
    trp = np.array([r["render"] in pose for r in tr])
    from sklearn.metrics import roc_auc_score as auc
    m0 = LogisticRegression(C=0.001, max_iter=5000).fit(Z_tr[trp], y_tr[trp])
    m1 = LogisticRegression(C=0.001, max_iter=5000).fit(np.hstack([Z_tr[trp], (P_tr[trp] - pm) / ps * 3]), y_tr[trp])
    print(f"  girl+boy only (pair-trained): embedding {auc(y_te[have], m0.predict_proba(Z_te[have])[:, 1]):.3f}, "
          f"embedding + pose {auc(y_te[have], m1.predict_proba(np.hstack([Z_te[have], (P_te[have] - pm) / ps * 3]))[:, 1]):.3f}")
    for j, nm in enumerate(["bodies", "|bodies - 2|", "parts", "confidence", "weak bodies", "min parts"]):
        print(f"     pose {nm:14s} AUC on girl+boy r2 {auc(y_te[have], P_te[have, j]):.3f}")
