"""The picture judge: P(the user throws a drawn picture out), from the tagger's full reading of it.

The prompt alone hardly tells a girl-and-boy picture the user throws out (risk.py, AUC ~0.6 on round r1's new
prompts): what goes wrong there is drawn, not written. The tagger's reading of the picture does better: logistic
regression on every tag it sees (its confidence) and, again, on each tag it sees that the prompt did not ask for
(the gap: an extra arm, a second view, a stray boy), cross-validated by prompt over week1's and r1's user labels:
r1 pair 0.79, r1 solo 0.92 (2026-10-14).

Used after drawing: draw a prompt on two seeds, keep the better (round r2 checks that choice against the user).

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.picjudge check     cross-validated AUC by set
    ... -m v3.picjudge fit       -> kb/picjudge.json
"""
import argparse
import collections
import json
import math
import os
import random
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from v3.store import connect, tags_of  # noqa: E402

KB = os.path.join(HERE, "kb", "picjudge.json")
SEEN = 0.1           # a tag counts as seen from this confidence
MIN_TAG = 10
C = 0.1
SOURCES = ("user:eval", "user:batch", "user:feed")


def data(con):
    rows = []
    q = f"""SELECT r.source, p.text, l.value, t.tags FROM render r JOIN prompt p ON p.id = r.prompt_id
            JOIN label l ON l.render_id = r.id JOIN tagger t ON t.render_id = r.id
            WHERE l.source IN ({','.join('?' * len(SOURCES))})"""
    for src, text, lab, tg in con.execute(q, SOURCES):
        T = tags_of(text)
        rows.append({"set": src.split(":")[1] if src.startswith("eval") else "week1", "pair": "1boy" in T,
                     "seen": json.loads(tg), "written": T, "y": int(lab == "trash"), "key": text})
    return rows


def features(seen, written):
    """{feature: value}: `t` its confidence, `+t` the same when the prompt did not write t."""
    asked = {t.replace(" ", "_") for t in written}
    out = {}
    for t, v in seen.items():
        if v < SEEN:
            continue
        out[t] = v
        if t not in asked:
            out["+" + t] = v
    return out


def design(rows, vocab=None):
    from scipy.sparse import csr_matrix
    F = [features(r["seen"], r["written"]) for r in rows]
    if vocab is None:
        n = collections.Counter(k for f in F for k in f)
        vocab = sorted(k for k, c in n.items() if c >= MIN_TAG)
    ix = {k: i for i, k in enumerate(vocab)}
    r_, c_, v_ = [], [], []
    for i, f in enumerate(F):
        for k, v in f.items():
            if k in ix:
                r_.append(i)
                c_.append(ix[k])
                v_.append(v)
    return csr_matrix((v_, (r_, c_)), shape=(len(rows), len(vocab))), vocab


def check(args):
    from sklearn.linear_model import LogisticRegression
    from sklearn.metrics import roc_auc_score
    rows = data(connect())
    keys = sorted({r["key"] for r in rows})
    random.Random(0).shuffle(keys)
    g = {k: i % 5 for i, k in enumerate(keys)}
    p = np.zeros(len(rows))
    for k in range(5):
        tr = [r for r in rows if g[r["key"]] != k]
        te = [i for i, r in enumerate(rows) if g[r["key"]] == k]
        X, voc = design(tr)
        m = LogisticRegression(C=C, max_iter=3000).fit(X, [r["y"] for r in tr])
        p[te] = m.predict_proba(design([rows[i] for i in te], voc)[0])[:, 1]
    for s in sorted({r["set"] for r in rows}):
        for pair in (False, True):
            idx = [i for i, r in enumerate(rows) if r["set"] == s and r["pair"] == pair]
            y = [rows[i]["y"] for i in idx]
            if 0 < sum(y) < len(y):
                print(f"{s:6s} {'pair' if pair else 'solo'}  n {len(idx):5d}  trash {np.mean(y):.3f}  AUC {roc_auc_score(y, p[idx]):.3f}")


def fit(args):
    from sklearn.linear_model import LogisticRegression
    rows = data(connect())
    X, voc = design(rows)
    m = LogisticRegression(C=C, max_iter=3000).fit(X, [r["y"] for r in rows])
    json.dump({"intercept": float(m.intercept_[0]), "weights": {k: float(w) for k, w in zip(voc, m.coef_[0]) if w},
               "seen": SEEN, "labels": len(rows), "trash": int(sum(r["y"] for r in rows))},
              open(KB, "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    print(f"saved {KB}: {len(rows)} labelled pictures")


class PicJudge:
    def __init__(self):
        self.m = json.load(open(KB, encoding="utf-8"))

    def score(self, seen, written):
        w = self.m["weights"]
        z = self.m["intercept"] + sum(w.get(k, 0.0) * v for k, v in features(seen, written).items())
        return 1 / (1 + math.exp(-z))


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["check", "fit"])
    a = ap.parse_args()
    {"check": check, "fit": fit}[a.cmd](a)
