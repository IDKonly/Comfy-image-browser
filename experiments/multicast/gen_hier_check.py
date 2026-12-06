"""PairGen with and without the coarse-to-fine order and the stage lean (hierarchy.py): fidelity and
novelty as in gen_tune.py, and how often a prompt mixes a scene's start with its end (an anchor of
stage 0 beside one of stage 4: `imminent penetration` with `after sex`)."""
import multiprocessing as mp
import os
import random
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import gen_tune as G  # noqa: E402


def run(v):
    from hierarchy import STAGE_ANCHORS
    g = G._G
    G.penalise(g, 0.0, 2.0)
    g.use_parents, g.use_stage = v
    g.rng = random.Random(f"{v}")
    made = [sorted({g.idx[t] for t in g.one(1.0) if t in g.idx}) for _ in range(3000)]
    fid, k, nov = G.score(g, made, g.C, np.diag(g.C).copy())
    a0 = {g.idx[t] for t in STAGE_ANCHORS[0] if t in g.idx}
    a4 = {g.idx[t] for t in STAGE_ANCHORS[4] if t in g.idx}
    mix = float(np.mean([bool(a0 & set(m)) and bool(a4 & set(m)) for m in made]))
    return v, fid, nov, mix


def main():
    from hierarchy import STAGE_ANCHORS
    with mp.Pool(4, initializer=G.init) as pool:
        for v, fid, nov, mix in pool.map(run, [(False, False), (True, False), (False, True), (True, True)]):
            print(f"parents {v[0]!s:5s} stage {v[1]!s:5s}: fidelity {fid:.4f} novelty {nov:.4f} start+end mixed {mix:.4f}")
    from multicast import library
    _, pair = library()
    a0, a4 = set(STAGE_ANCHORS[0]), set(STAGE_ANCHORS[4])
    print(f"library: start+end mixed {np.mean([bool(a0 & set(T)) and bool(a4 & set(T)) for T in pair]):.4f}")


if __name__ == "__main__":
    main()
