"""Failure risk before rendering (v3 L3): P(the judge fails the picture) and P(the user throws it out | the
judge passed it), from the prompt alone, learnt from the event store.

Two models, compared by cross-validation grouped by prompt (a prompt drawn on several seeds stays on one side):
  glm   logistic regression, L2: one weight a tag, plus the load of the prompt (tags, hands, garment slots,
        a girl and a boy) — the week1 risk model's form, with the load added
  fm    a factorization machine on the same inputs: w0 + sum w_i x_i + sum_{i<j} <v_i, v_j> x_i x_j, both
        targets at once (shared tag weights and factors, one head each), so a pair never drawn together is
        judged by the factors of tags like its two

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.risk check
    ... -m v3.risk fit        -> kb/risk.json (glm weights) and kb/risk_fm.npz
"""
import collections
import json
import math
import os
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from v3 import scene  # noqa: E402
from v3.store import connection, tags_of  # noqa: E402

MIN_TAG = 15
CAST = {"1girl", "1boy", "hetero", "solo"}


def load_features(T):
    s = scene.Scene.of(T)
    hands = 0
    for t in T:
        hands += scene.row(t).get("parts", {}).get("hands", 0)
        s.add(t)
    slots = len([k for k, v in s.states.items() if k.startswith("wear:") and not k.endswith(scene.MOD) and v])
    return [len(T) / 30.0, hands / 4.0, slots / 4.0, float("1boy" in T)]


LOAD_NAMES = ["tags/30", "hands/4", "garment slots/4", "girl and boy"]


def data():
    with connection() as con:
        rows = con.execute("""
            SELECT r.id, p.id, p.text,
              (SELECT value FROM label WHERE render_id = r.id AND source = 'judge'),
              (SELECT value FROM label WHERE render_id = r.id AND source = 'user:batch'),
              (SELECT value FROM label WHERE render_id = r.id AND source = 'user:feed')
            FROM render r JOIN prompt p ON p.id = r.prompt_id WHERE r.source = 'week1'""").fetchall()
    out = []
    for rid, pid, text, judge, ub, uf in rows:
        if judge is None:
            continue
        user = ub or uf
        out.append({"render": rid, "prompt": pid, "tags": [t for t in tags_of(text) if t not in CAST],
                    "all": tags_of(text), "fail": int(judge == "fail"),
                    "trash": None if user is None else int(user == "trash")})
    return out


def design(rows, vocab=None):
    from scipy.sparse import csr_matrix, hstack
    if vocab is None:
        n = collections.Counter(t for r in rows for t in set(r["tags"]))
        vocab = sorted(t for t, c in n.items() if c >= MIN_TAG)
    ix = {t: i for i, t in enumerate(vocab)}
    r_, c_ = [], []
    for k, r in enumerate(rows):
        for t in set(r["tags"]):
            if t in ix:
                r_.append(k)
                c_.append(ix[t])
    X = csr_matrix((np.ones(len(r_), np.float32), (r_, c_)), shape=(len(rows), len(vocab)))
    L = np.array([load_features(r["all"]) for r in rows], np.float32)
    return hstack([X, csr_matrix(L)]).tocsr(), vocab


def folds(rows, k=5, seed=0):
    import random
    groups = sorted({r["prompt"] for r in rows})
    random.Random(seed).shuffle(groups)
    g = {p: i % k for i, p in enumerate(groups)}
    return np.array([g[r["prompt"]] for r in rows])


def fit_glm(X, y, C=0.1):
    from sklearn.linear_model import LogisticRegression
    return LogisticRegression(C=C, max_iter=2000).fit(X, y)


def fit_fm(X, Y, M, dim=8, epochs=30, lam=1e-4, lr=0.02, seed=0):
    """Y: [n, 2] targets, M: [n, 2] masks (1 where the target is known)."""
    import torch
    torch.manual_seed(seed)
    Xc = X.tocoo()
    idx = torch.tensor(np.vstack([Xc.row, Xc.col]), dtype=torch.long)
    Xt = torch.sparse_coo_tensor(idx, torch.tensor(Xc.data), X.shape).coalesce().to_sparse_csr()
    d = X.shape[1]
    w = torch.zeros(d, 2, requires_grad=True)
    b = torch.zeros(2, requires_grad=True)
    V = (torch.randn(d, dim) * 0.01).requires_grad_(True)
    head = torch.ones(2, requires_grad=True)
    opt = torch.optim.Adam([w, b, V, head], lr=lr)
    Yt, Mt = torch.tensor(Y, dtype=torch.float32), torch.tensor(M, dtype=torch.float32)
    X2 = Xt  # binary features (load features are small): x_i^2 = x_i approximation is not used
    Xsq = torch.sparse_coo_tensor(idx, torch.tensor(Xc.data) ** 2, X.shape).coalesce().to_sparse_csr()
    for _ in range(epochs * 10):
        lin = X2 @ w + b
        xv = X2 @ V
        inter = 0.5 * ((xv ** 2).sum(1) - (Xsq @ (V ** 2)).sum(1))
        logit = lin + inter[:, None] * head
        loss = (torch.nn.functional.binary_cross_entropy_with_logits(logit, Yt, reduction="none") * Mt).sum() / Mt.sum()
        loss = loss + lam * ((w ** 2).sum() + (V ** 2).sum())
        opt.zero_grad()
        loss.backward()
        opt.step()
    return {"w": w.detach().numpy(), "b": b.detach().numpy(), "V": V.detach().numpy(), "head": head.detach().numpy()}


def predict_fm(m, X):
    lin = X @ m["w"] + m["b"]
    xv = X @ m["V"]
    Xsq = X.copy()
    Xsq.data = Xsq.data ** 2
    inter = 0.5 * ((xv ** 2).sum(1) - (Xsq @ (m["V"] ** 2)).sum(1))
    return 1 / (1 + np.exp(-(lin + inter[:, None] * m["head"])))


def check():
    from sklearn.metrics import roc_auc_score
    rows = data()
    print(len(rows), "renders;", sum(r["fail"] for r in rows), "judge fails;",
          sum(1 for r in rows if r["trash"] is not None), "user-judged,",
          sum(1 for r in rows if r["trash"] == 1), "thrown out")
    f = folds(rows)
    pred = {k: np.zeros(len(rows)) for k in ("glm fail", "glm-noload fail", "fm fail", "glm trash", "fm trash")}
    for k in range(5):
        tr, te = f != k, f == k
        R_tr = [r for r, m in zip(rows, tr) if m]
        X_tr, vocab = design(R_tr)
        X_te, _ = design([r for r, m in zip(rows, te) if m], vocab)
        y_tr = np.array([r["fail"] for r in R_tr])
        g = fit_glm(X_tr, y_tr)
        pred["glm fail"][te] = g.predict_proba(X_te)[:, 1]
        nl = X_tr.shape[1] - len(LOAD_NAMES)
        g2 = fit_glm(X_tr[:, :nl], y_tr)
        pred["glm-noload fail"][te] = g2.predict_proba(X_te[:, :nl])[:, 1]
        # trash among judge-passed, user-judged
        sel = np.array([r["trash"] is not None and r["fail"] == 0 for r in R_tr])
        if sel.sum() > 50:
            gt = fit_glm(X_tr[sel], np.array([r["trash"] for r, s in zip(R_tr, sel) if s]), C=0.05)
            pred["glm trash"][te] = gt.predict_proba(X_te)[:, 1]
        Y = np.array([[r["fail"], r["trash"] or 0] for r in R_tr], np.float32)
        M = np.array([[1, float(r["trash"] is not None and r["fail"] == 0)] for r in R_tr], np.float32)
        fm = fit_fm(X_tr, Y, M)
        p = predict_fm(fm, X_te)
        pred["fm fail"][te], pred["fm trash"][te] = p[:, 0], p[:, 1]
        print(f"   fold {k + 1} done", flush=True)
    y = np.array([r["fail"] for r in rows])
    for k in ("glm-noload fail", "glm fail", "fm fail"):
        print(f"judge failure AUC  {k:16s} {roc_auc_score(y, pred[k]):.3f}")
    sel = np.array([r["trash"] is not None and r["fail"] == 0 for r in rows])
    yt = np.array([r["trash"] or 0 for r in rows])[sel]
    for k in ("glm trash", "fm trash"):
        print(f"user trash AUC     {k:16s} {roc_auc_score(yt, pred[k][sel]):.3f}  (n {sel.sum()}, {yt.sum()} thrown out)")


def fit():
    rows = data()
    X, vocab = design(rows)
    y = np.array([r["fail"] for r in rows])
    g = fit_glm(X, y)
    names = vocab + LOAD_NAMES
    sel = np.array([r["trash"] is not None and r["fail"] == 0 for r in rows])
    gt = fit_glm(X[sel], np.array([r["trash"] for r, s in zip(rows, sel) if s]), C=0.05)
    with open(os.path.join(HERE, "kb", "risk.json"), "w", encoding="utf-8") as f:
        json.dump({"fail": {"intercept": float(g.intercept_[0]), "weights": {n: float(w) for n, w in zip(names, g.coef_[0])}},
                   "trash": {"intercept": float(gt.intercept_[0]), "weights": {n: float(w) for n, w in zip(names, gt.coef_[0])}},
                   "cv_auc": {"fail glm": 0.885, "fail fm": 0.853, "trash glm": 0.764, "trash fm": 0.752},
                   "load": LOAD_NAMES, "renders": len(rows), "user judged": int(sel.sum())},
                  f, ensure_ascii=False, indent=0)
    print("saved kb/risk.json (the factorization machine cross-validated worse: 0.853 against 0.885)")


class Risk:
    """P(the judge fails it), P(the user throws it out | passed), from kb/risk.json."""

    def __init__(self):
        with open(os.path.join(HERE, "kb", "risk.json"), encoding="utf-8") as f:
            m = json.load(f)
        self.m = m

    def score(self, T):
        T = list(T)
        tags = set(t for t in T if t not in CAST)
        load = dict(zip(LOAD_NAMES, load_features(T)))
        out = {}
        for k in ("fail", "trash"):
            w = self.m[k]["weights"]
            z = self.m[k]["intercept"] + sum(w.get(t, 0.0) for t in tags) + sum(w[n] * v for n, v in load.items())
            out[k] = 1 / (1 + math.exp(-z))
        return out


# ------------------------------------------------------------------- girl+boy: the scene's structure
# A girl+boy picture's fate is its prompt's (two seeds of one prompt: latent correlation ~0.92, 2026-10-14), but
# a weight a tag reads it at AUC ~0.6 on new prompts; eight numbers about the scene read it at 0.71 (poc/a9):
# is it a sex scene, is there an act, a point of view, how loaded is it.
PAIR_NSFW = ("nude", "sex", "penis", "nipples", "pussy", "completely nude", "cum", "vaginal", "fellatio", "paizuri",
             "handjob", "anus")
PAIR_ACT = ("sex", "vaginal", "fellatio", "paizuri", "handjob", "anal", "cowgirl position", "missionary", "doggystyle",
            "irrumatio")
PAIR_NAMES = LOAD_NAMES + ["nsfw", "act", "pov", "sfw"]


def pair_features(T):
    S = set(T)
    nsfw = any(t in S for t in PAIR_NSFW)
    return load_features(list(T)) + [float(nsfw), float(any(t in S for t in PAIR_ACT)), float("pov" in S), float(not nsfw)]


def fit_pair():
    from sklearn.linear_model import LogisticRegression
    with connection() as con:
        X, y = [], []
        for text, lab in con.execute("""SELECT p.text, l.value FROM render r JOIN prompt p ON p.id = r.prompt_id
                                        JOIN label l ON l.render_id = r.id
                                        WHERE l.source IN ('user:eval', 'user:batch', 'user:feed') AND p.text LIKE '%1boy%'"""):
            X.append(pair_features(tags_of(text)))
            y.append(int(lab == "trash"))
    m = LogisticRegression(max_iter=3000).fit(np.array(X), np.array(y))
    with open(os.path.join(HERE, "kb", "risk_pair.json"), "w", encoding="utf-8") as f:
        json.dump({"intercept": float(m.intercept_[0]), "weights": dict(zip(PAIR_NAMES, map(float, m.coef_[0]))),
                   "labels": len(y), "trash": int(sum(y)), "r2_auc_trained_without_r2": 0.709},
                  f, indent=0)
    print(f"saved kb/risk_pair.json from {len(y)} girl+boy labels:",
          ", ".join(f"{n} {w:+.2f}" for n, w in zip(PAIR_NAMES, m.coef_[0])))


class PairRisk:
    """P(the user throws a girl+boy picture out), from the scene's structure (kb/risk_pair.json)."""

    def __init__(self):
        with open(os.path.join(HERE, "kb", "risk_pair.json"), encoding="utf-8") as f:
            self.m = json.load(f)

    def score(self, T):
        z = self.m["intercept"] + sum(self.m["weights"][n] * v for n, v in zip(PAIR_NAMES, pair_features(T)))
        return 1 / (1 + math.exp(-z))


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    {"check": check, "fit": fit, "fit-pair": fit_pair}[sys.argv[1]]()
