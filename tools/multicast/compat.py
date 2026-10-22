"""Tag compatibility that reaches past what the library wrote (user, 2026-10-12: the logic has to weigh
combinations the tag-screening prompts never show).

A pair's compatibility is the library's own evidence where it has some and a learnt guess where it has
none. Evidence: the shrunk PMI log((together + 0.5) / (expected + 0.5)); its weight E / (E + KAPPA), E
the times the pair would meet by chance (a pair two rare tags never wrote together says nothing; a pair two
common ones never wrote says a lot). The guess: tag vectors u_t = W e_t + d_t, e_t EmbeddingGemma 2's
embedding of the tag's name, fit so u_a . u_b + b_a + b_b follows the evidence (weighted least squares
over the pairs the library has evidence on). A tag the library hardly writes leans on its name, so two
tags never seen together are judged by what tags like them do.

  train   fit on the tag-screening prompts (a tenth held out), save compat_model.npz
  check   on the held-out prompts: pairs they write that the training prompts never did, against pairs
          neither wrote, matched on how often they would meet by chance (AUC); then the loop's renders:
          does a prompt's mean compatibility tell its failure better than the counts alone?

Run with the eg2 venv (torch): "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" compat.py train
"""
import collections
import csv
import json
import math
import os
import random
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
MODEL = os.path.join(HERE, "compat_model.npz")
EMB = os.path.join(HERE, "eg2_danbooru.npz")
KAPPA = 3.0
DIM = 64
MIN_TAG = 3
CAST = {"1girl", "1boy", "solo", "hetero", "2girls", "multiple girls", "1other", "multiple boys", "2boys"}
HOLD = 0.1


def lines_split(seed=0):
    from multicast import library
    from plausible import REFERENCE
    solo, pair = library(only=REFERENCE)
    lines = [sorted(set(T) - CAST) for T in solo + pair]
    rng = random.Random(seed)
    rng.shuffle(lines)
    k = int(len(lines) * HOLD)
    return lines[k:], lines[:k]


def embeddings(vocab):
    from genders import DANBOORU_CSV
    order = {}
    for k, row in enumerate(csv.reader(open(DANBOORU_CSV, encoding="utf-8", errors="replace"))):
        if row:
            order.setdefault(row[0].strip().lower().replace("_", " "), k)
    E = np.load(EMB)["E"]
    out = np.zeros((len(vocab), E.shape[1]), np.float32)
    have = np.zeros(len(vocab), bool)
    for i, t in enumerate(vocab):
        k = order.get(t)
        if k is not None and k < len(E):
            out[i] = E[k]
            have[i] = True
    n = np.linalg.norm(out, axis=1, keepdims=True)
    return out / np.maximum(n, 1e-6), have


def counts(lines, vocab):
    from scipy.sparse import csr_matrix
    ix = {t: i for i, t in enumerate(vocab)}
    r, c = [], []
    for k, T in enumerate(lines):
        for t in T:
            if t in ix:
                r.append(k)
                c.append(ix[t])
    X = csr_matrix((np.ones(len(r), np.float32), (r, c)), shape=(len(lines), len(vocab)))
    C = (X.T @ X).tocsr()
    f = np.asarray(X.sum(0)).ravel().astype(np.float64)
    return C, f, float(len(lines))


def training_pairs(C, f, N, rng, unseen_per_seen=1.0):
    """(a, b, target, weight): every pair written together, and as many pairs never written together, drawn
    by how often they would meet (where absence is evidence)."""
    Cu = C.tocoo()
    m = Cu.row < Cu.col
    a, b, o = Cu.row[m], Cu.col[m], Cu.data[m].astype(np.float64)
    e = f[a] * f[b] / N
    # unseen pairs: drawn in proportion to the tags' frequencies, kept if never together
    p = f / f.sum()
    k = int(len(a) * unseen_per_seen)
    ua = rng.choice(len(f), size=k * 2, p=p)
    ub = rng.choice(len(f), size=k * 2, p=p)
    keep = ua != ub
    ua, ub = np.minimum(ua, ub)[keep], np.maximum(ua, ub)[keep]
    seen = set(zip(a.tolist(), b.tolist()))
    pick = np.array([(x, y) not in seen for x, y in zip(ua.tolist(), ub.tolist())])
    ua, ub = ua[pick][:k], ub[pick][:k]
    ue = f[ua] * f[ub] / N
    A = np.concatenate([a, ua])
    B = np.concatenate([b, ub])
    O = np.concatenate([o, np.zeros(len(ua))])
    E_ = np.concatenate([e, ue])
    y = np.log((O + 0.5) / (E_ + 0.5))
    w = np.minimum(1.0, (O + E_) / 5.0) ** 0.75
    return A, B, y.astype(np.float32), w.astype(np.float32)


def fit(vocab, C, f, N, epochs=12, seed=0, lam=1e-3):
    import torch
    rng = np.random.default_rng(seed)
    emb, have = embeddings(vocab)
    dev = "cuda" if torch.cuda.is_available() else "cpu"
    Et = torch.tensor(emb, device=dev)
    V = len(vocab)
    torch.manual_seed(seed)
    W = torch.nn.Parameter(torch.randn(emb.shape[1], DIM, device=dev) * 0.05)
    D = torch.nn.Parameter(torch.zeros(V, DIM, device=dev))
    bias = torch.nn.Parameter(torch.zeros(V, device=dev))
    g0 = torch.nn.Parameter(torch.zeros(1, device=dev))
    opt = torch.optim.Adam([W, D, bias, g0], lr=0.01)
    # a tag's own vector is allowed in proportion to how much the library says about it
    shrink = torch.tensor(lam * 50.0 / (np.asarray(f) + 50.0), device=dev, dtype=torch.float32)
    for ep in range(epochs):
        A, B, y, w = training_pairs(C, f, N, rng)
        A, B = torch.tensor(A, device=dev), torch.tensor(B, device=dev)
        y, w = torch.tensor(y, device=dev), torch.tensor(w, device=dev)
        perm = torch.randperm(len(A), device=dev)
        tot = 0.0
        for s in range(0, len(A), 65536):
            j = perm[s:s + 65536]
            U = Et @ W + D
            pred = (U[A[j]] * U[B[j]]).sum(1) + bias[A[j]] + bias[B[j]] + g0
            loss = (w[j] * (pred - y[j]) ** 2).mean() + (shrink[:, None] * D ** 2).sum() / V + 1e-4 * (W ** 2).sum()
            opt.zero_grad()
            loss.backward()
            opt.step()
            tot += float(loss) * len(j)
        print(f"   epoch {ep + 1}: loss {tot / len(A):.4f}", flush=True)
    with torch.no_grad():
        U = (Et @ W + D).cpu().numpy()
    return U, bias.detach().cpu().numpy(), float(g0.detach().cpu())


class Compat:
    def __init__(self, path=MODEL):
        z = np.load(path, allow_pickle=False)
        self.vocab = list(z["vocab"])
        self.ix = {t: i for i, t in enumerate(self.vocab)}
        self.U, self.b, self.g0 = z["U"], z["b"], float(z["g0"])
        self.f, self.N = z["f"], float(z["N"])
        from scipy.sparse import csr_matrix
        self.C = csr_matrix((z["data"], z["indices"], z["indptr"]), shape=(len(self.vocab),) * 2)

    def guess(self, I, J):
        return self.U[I] @ self.U[J].T + self.b[I][:, None] + self.b[J][None, :] + self.g0

    def score(self, I, J):
        """The evidence where there is some, the guess where there is none."""
        c = self.C[I][:, J].toarray()
        e = np.outer(self.f[I], self.f[J]) / self.N
        obs = np.log((c + 0.5) / (e + 0.5))
        w = (c + e) / (c + e + KAPPA)
        return w * obs + (1 - w) * self.guess(I, J)

    def prompt(self, names):
        I = sorted({self.ix[t] for t in names if t in self.ix})
        if len(I) < 3:
            return None
        S = self.score(I, I)
        np.fill_diagonal(S, 0.0)
        k = len(I)
        per = S.sum(1) / (k - 1)
        return float(S.sum() / (k * (k - 1))), float(per.min())


def train():
    tr, te = lines_split()
    n = collections.Counter(t for T in tr for t in T)
    vocab = sorted(t for t in n if n[t] >= MIN_TAG)
    print(f"{len(tr)} training prompts, {len(te)} held out; {len(vocab)} tags")
    C, f, N = counts(tr, vocab)
    U, b, g0 = fit(vocab, C, f, N)
    np.savez_compressed(MODEL, vocab=np.array(vocab), U=U, b=b, g0=g0, f=f, N=N, data=C.data, indices=C.indices,
                        indptr=C.indptr)
    print("saved", MODEL)


def check():
    from sklearn.metrics import roc_auc_score
    m = Compat()
    tr, te = lines_split()
    ix = m.ix
    # pairs the held-out prompts write that training never did
    novel = set()
    for T in te:
        I = sorted({ix[t] for t in T if t in ix})
        for x in range(len(I)):
            for y in range(x + 1, len(I)):
                a, b = I[x], I[y]
                if m.C[a, b] == 0:
                    novel.add((a, b))
    novel = list(novel)
    rng = np.random.default_rng(1)
    p = m.f / m.f.sum()
    neg = []
    test_pairs = set(novel)
    while len(neg) < len(novel):
        a, b = sorted(rng.choice(len(m.f), size=2, p=p))
        if a != b and m.C[a, b] == 0 and (a, b) not in test_pairs:
            neg.append((a, b))
    def sc(pairs, how):
        out = []
        for a, b in pairs:
            e = m.f[a] * m.f[b] / m.N
            if how == "counts":
                out.append(math.log(0.5 / (e + 0.5)))
            else:
                out.append(float(m.score([a], [b])[0, 0]))
        return np.array(out)
    y = np.r_[np.ones(len(novel)), np.zeros(len(neg))]
    for how in ("counts", "model"):
        s = np.r_[sc(novel, how), sc(neg, how)]
        print(f"held-out new pairs vs pairs never written ({len(novel)} each): AUC {how} {roc_auc_score(y, s):.3f}")
    # matched on chance: within bins of expected count
    e_all = np.array([m.f[a] * m.f[b] / m.N for a, b in novel + neg])
    s_m = np.r_[sc(novel, "model"), sc(neg, "model")]
    for lo, hi in ((0, 0.05), (0.05, 0.3), (0.3, 1.5), (1.5, 99)):
        k = (e_all >= lo) & (e_all < hi)
        if k.sum() > 50 and 0 < y[k].mean() < 1:
            print(f"   expected {lo}-{hi}: AUC model {roc_auc_score(y[k], s_m[k]):.3f} (n {k.sum()})")
    # the loop's renders
    W = os.path.join(os.environ["APPDATA"], "com.kill9.comfyview", "preference-lab", "autoloop", "week1")
    from plausible import get as plaus
    P = plaus()
    rows = []
    for line in open(os.path.join(W, "renders.jsonl"), encoding="utf-8"):
        r = json.loads(line)
        if r.get("fresh") and r["task"] in ("explore", "monitor"):
            T = [t.strip() for t in r["text"].split(",")]
            a, c = m.prompt(T), P.fit(T)
            if a and c:
                rows.append((a[0], a[1], c[0], c[1], len(T), 1 - r["v"], r.get("mode")))
    R = np.array([x[:6] for x in rows])
    yy = R[:, 5]
    for k, lab in ((0, "model mean"), (1, "model least-fitting tag"), (2, "counts mean"), (3, "counts least-fitting tag"),
                   (4, "length")):
        sgn = 1 if k == 4 else -1
        print(f"renders ({len(R)}): failure AUC by {lab:24s} {roc_auc_score(yy, sgn * R[:, k]):.3f}")
    for mode in ("pair: 1girl+1boy", "procedural", "app settings"):
        k = np.array([x[6] == mode for x in rows])
        if k.sum() > 100:
            print(f"   {mode:20s} model mean {roc_auc_score(yy[k], -R[k, 0]):.3f}  counts mean {roc_auc_score(yy[k], -R[k, 2]):.3f}"
                  f"  length {roc_auc_score(yy[k], R[k, 4]):.3f}  (n {k.sum()})")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    {"train": train, "check": check}[sys.argv[1]]()
