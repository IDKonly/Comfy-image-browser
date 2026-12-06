"""A3. Picture-judge features the review proposes (§2.4-2): recall deficit (asked but not seen) and pose confusion
entropy (exclusive pose tags at uncertain confidence), against the current judge (seen + seen-not-asked).
Trained on week1 + r1, tested on r2 (new prompts, new sorting): the out-of-sample test the CV hid."""
import collections
import math
import sys

import numpy as np
from common import label_rows
from scipy.sparse import csr_matrix, hstack
from sklearn.linear_model import LogisticRegression
from sklearn.ensemble import HistGradientBoostingClassifier
from sklearn.metrics import roc_auc_score
from v3.picjudge import features

sys.stdout.reconfigure(encoding="utf-8")
rows = label_rows()
POSES = ["standing", "sitting", "lying", "kneeling", "squatting", "on_back", "on_stomach", "on_side", "all_fours",
         "from_behind", "from_side", "from_above", "from_below", "facing_viewer", "looking_back", "straddling", "bent_over"]
VIEW = ["multiple_views", "comic", "split_screen", "4koma", "collage", "reference_sheet", "variations", "inset",
        "2girls", "multiple_girls", "3girls", "2boys", "multiple_boys"]


def extra(r):
    seen, asked = r["seen"], [t.replace(" ", "_") for t in r["T"]]
    known = [t for t in asked if t in reliable]
    deficit = [1 - min(seen.get(t, 0) / 0.35, 1) for t in known]
    p = np.array([seen.get(t, 0) for t in POSES])
    mid = p[(p > 0.1) & (p < 0.6)]
    q = p / p.sum() if p.sum() > 0 else p
    ent = -sum(x * math.log(x) for x in q if x > 0)
    return [np.mean(deficit) if deficit else 0, max(deficit) if deficit else 0, sum(d > 0.9 for d in deficit),
            len(mid), ent, max([seen.get(t, 0) for t in VIEW] + [0]), sum(1 for v in seen.values() if 0.1 <= v < 0.35)]


# tags the tagger reliably sees when they are asked (on judged pictures of the training sets)
asked_seen = collections.Counter(); asked_n = collections.Counter()
for r in rows:
    if r["set"] == "r2":
        continue
    for t in r["T"]:
        u = t.replace(" ", "_")
        asked_n[u] += 1
        asked_seen[u] += r["seen"].get(u, 0) >= 0.35
reliable = {t for t, n in asked_n.items() if n >= 20 and asked_seen[t] / n >= 0.7}
print(len(reliable), "reliable tags")

tr = [r for r in rows if r["set"] != "r2"]
te = [r for r in rows if r["set"] == "r2"]


def design(R, vocab=None):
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


Xb, voc = design(tr)
Xb_te, _ = design(te, voc)
E_tr = np.array([extra(r) for r in tr]); E_te = np.array([extra(r) for r in te])
mu, sd = E_tr.mean(0), E_tr.std(0) + 1e-6
y_tr = np.array([r["y"] for r in tr]); y_te = np.array([r["y"] for r in te])
pair_te = np.array([r["pair"] for r in te])


def report(name, p):
    print(f"  {name:34s} r2 all {roc_auc_score(y_te, p):.3f}  solo {roc_auc_score(y_te[~pair_te], p[~pair_te]):.3f}  pair {roc_auc_score(y_te[pair_te], p[pair_te]):.3f}")


print(f"test r2: {len(te)} pictures, {y_te.sum()} trashed")
m = LogisticRegression(C=0.1, max_iter=3000).fit(Xb, y_tr); report("current judge (seen + seen-not-asked)", m.predict_proba(Xb_te)[:, 1])
m2 = LogisticRegression(C=0.1, max_iter=3000).fit(hstack([Xb, csr_matrix((E_tr - mu) / sd)]).tocsr(), y_tr)
report("+ deficit + pose entropy", m2.predict_proba(hstack([Xb_te, csr_matrix((E_te - mu) / sd)]).tocsr())[:, 1])
m3 = LogisticRegression(max_iter=3000).fit((E_tr - mu) / sd, y_tr); report("deficit + entropy alone (7 numbers)", m3.predict_proba((E_te - mu) / sd)[:, 1])
for j, nm in enumerate(["mean deficit", "max deficit", "missing reliable", "pose tags 0.1-0.6", "pose entropy", "max view/extra person", "uncertain tags"]):
    print(f"     single feature {nm:22s} AUC {roc_auc_score(y_te, E_te[:, j]):.3f}")
# a gradient-boosted model on the dense top features (review: GBDT)
from sklearn.feature_selection import chi2
keep = np.argsort(-np.nan_to_num(chi2(Xb, y_tr)[0]))[:400]
D_tr = np.hstack([Xb[:, keep].toarray(), E_tr]); D_te = np.hstack([Xb_te[:, keep].toarray(), E_te])
gb = HistGradientBoostingClassifier(max_iter=300, learning_rate=0.05, max_leaf_nodes=15, l2_regularization=1.0, random_state=0).fit(D_tr, y_tr)
report("GBDT (400 tag features + 7)", gb.predict_proba(D_te)[:, 1])
