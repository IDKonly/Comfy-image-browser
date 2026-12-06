"""How close PairGen's prompts come to the library's, by setting (user, 2026-10-09: roles_check showed the
generator, not the roles, is what keeps generated prompts from the real ones).

For each setting, N prompts are grown as in use (no forced tag). Two numbers:

- fidelity: for every tag the generated prompts write often enough, the cosine between the tags real
  lines write beside it and the tags generated prompts write beside it; the mean, weighted by how often
  real lines write the tag. 1 = every tag keeps the company it keeps in the library.
- novelty: of the tag pairs in generated prompts, the share no real line writes together. A setting
  that only copies the library scores fidelity high and novelty 0; the point of a generator is both.

    python gen_tune.py [--n 3000] [--jobs 10]
"""
import argparse
import collections
import json
import multiprocessing as mp
import os
import random
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
MIN_GEN, MIN_REAL = 40, 20
_G = None


def init():
    global _G
    from multicast import PairGen
    from scipy.sparse import csr_matrix
    _G = PairGen(random.Random(0))
    rows, cols = [], []
    for r, T in enumerate(_G.pair):
        for t in set(T):
            i = _G.idx.get(t)
            if i is not None:
                rows.append(r)
                cols.append(i)
    X = csr_matrix((np.ones(len(rows), np.float32), (rows, cols)), shape=(len(_G.pair), len(_G.vocab)))
    _G.C = (X.T @ X).toarray()
    _G.base_pmi = _G.pmi.copy()
    _G.X = X


def penalise(g, pen, at):
    """PMI with the pairs no line writes together, though they would meet `at` times or more if
    independent, set to `pen` (instead of 0: unknown)."""
    f = np.diag(g.C).astype(np.float32)
    expected = np.outer(f, f) / len(g.pair)
    P = g.base_pmi.copy()
    if pen:
        P[(g.C == 0) & (expected >= at)] = pen
    np.fill_diagonal(P, 0.0)
    g.pmi = P


def score(g, made, C, real_occ):
    V = len(g.vocab)
    gen = np.zeros((V, V), np.float32)
    for ids in made:
        a = np.array(ids)
        gen[np.ix_(a, a)] += 1
    occ = np.diag(gen).copy()
    sims, weights = [], []
    for i in np.nonzero((occ >= MIN_GEN) & (real_occ >= MIN_REAL))[0]:
        rv, gv = C[i].copy(), gen[i].copy()
        rv[i] = gv[i] = 0
        sims.append(float(rv @ gv / (np.linalg.norm(rv) * np.linalg.norm(gv) + 1e-9)))
        weights.append(real_occ[i])
    pairs = unseen = 0
    for ids in made:
        for x in range(len(ids)):
            for y in range(x + 1, len(ids)):
                pairs += 1
                unseen += C[ids[x], ids[y]] == 0
    return round(float(np.average(sims, weights=weights)), 4), len(sims), round(unseen / max(pairs, 1), 4)


def ceiling(_):
    """The library against itself: half its lines judged against the other half's counts."""
    g = _G
    rng = random.Random(1)
    rows = list(range(len(g.pair)))
    rng.shuffle(rows)
    a, b = rows[: len(rows) // 2], rows[len(rows) // 2:]
    Xa = g.X[a]
    Ca = (Xa.T @ Xa).toarray()
    made = [sorted(g.X[r].indices.tolist()) for r in b[:3000]]
    fid, k, nov = score(g, made, Ca, np.diag(Ca).copy())
    return {"mode": "library half vs half", "T": None, "fidelity": fid, "tags judged": k, "novelty": nov}


def run(setting):
    g = _G
    mode, T, n, pen, a = setting
    penalise(g, 0.0, 2.0)
    g.fit_mode = pen
    g.prior = np.array([g.roles[t]["pair"] for t in g.vocab], float) ** a
    g.char_mode = mode
    g.rng = random.Random(f"{mode}-{T}")
    made = [sorted({g.idx[t] for t in g.one(T) if t in g.idx}) for _ in range(n)]
    fid, k, nov = score(g, made, g.C, np.diag(g.C).copy())
    return {"mode": mode, "T": T, "fit": pen, "prior power": a, "fidelity": fid, "tags judged": k, "novelty": nov,
            "mean tags": round(float(np.mean([len(m) for m in made])), 1)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=3000)
    ap.add_argument("--jobs", type=int, default=10)
    ap.add_argument("--T", type=float, nargs="*", default=[0.5, 0.7, 1.0, 1.5, 2.0])
    ap.add_argument("--modes", nargs="*", default=["first", "after act"])
    ap.add_argument("--fit", nargs="*", default=["mean"])
    ap.add_argument("--power", type=float, nargs="*", default=[0.5])
    args = ap.parse_args()
    settings = [(m, T, args.n, p, a) for m in args.modes for T in args.T for p in args.fit for a in args.power]
    with mp.Pool(min(args.jobs, len(settings) + 1), initializer=init) as pool:
        top = pool.apply_async(ceiling, (0,))
        res = pool.map(run, settings)
        res.append(top.get())
    # the library against itself: half its lines as the "generated" side, for the ceiling
    for r in sorted(res, key=lambda r: (r["mode"], r["T"] or 0, r.get("fit") or "", r.get("prior power") or 0)):
        print(r)
    json.dump(res, open(os.path.join(HERE, "gen_tune.json"), "w", encoding="utf-8"), indent=0)


if __name__ == "__main__":
    main()
