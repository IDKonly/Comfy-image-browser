"""A prompt's risk of failing, before it is rendered: a logistic model on its tags, fitted to the loop's
own renders (the tagger's judge), refitted as they come in.

The efficiency review (2026-10-09, 14,439 renders) found the failures came from single tags and from
load, not from pairs: `zoom layer` failed 83% of the time against 12.8%, `cropped torso` 50%,
`hands in pockets` 50%. A model on the tags predicted the failures at AUC 0.88 with renders of one seed
kept on one side of the split (0.87 on exploring and monitoring alone); leaving out the riskiest 20% of
prompts would have cut the failures from 15.7% to 6.5%.

The loop uses it two ways:
- hazards(): the tags the model blames most, with enough renders to stand on, that are not the user's
  to lose (`standing`, a character's own marks, cast tags, names): each becomes a hazard test
  (autoloop_hazard.py) that renders prompts with and without it;
- risk.json, written at each fit, for the app to score its own prompts with (weights per tag and an
  intercept: risk = 1 / (1 + exp(-(intercept + sum of the weights of the prompt's tags)))).
"""
import collections
import datetime
import json
import math
import os

import numpy as np

MIN_TAG = 15          # renders a tag needs to get its own weight
MAX_VOCAB = 4000
C = 0.1               # inverse regularisation, as in the review
HAZARD_MIN = 30       # renders a hazard needs
HAZARD_LIFT = 1.5     # its failure rate at least this many times the overall one
HAZARD_COEF = 0.4
CAST = {"1girl", "1boy", "solo", "hetero", "2girls", "2boys", "multiple girls", "multiple boys", "1other",
        "solo focus"}


def records(run):
    """(tags, failed, seed) of every fresh render of the loop but the user's own channel."""
    out = []
    for line in open(os.path.join(run, "renders.jsonl"), encoding="utf-8"):
        r = json.loads(line)
        if not r.get("fresh") or r["task"].startswith("human"):
            continue
        out.append(([t.strip() for t in r["text"].split(",") if t.strip()], 1 - r["v"], r["seed"]))
    return out


def fit(run):
    from scipy.sparse import csr_matrix
    from sklearn.linear_model import LogisticRegression
    from sklearn.metrics import roc_auc_score
    from sklearn.model_selection import GroupKFold
    recs = records(run)
    n = collections.Counter(t for T, _, _ in recs for t in set(T))
    vocab = [t for t, k in n.most_common(MAX_VOCAB) if k >= MIN_TAG]
    vi = {t: i for i, t in enumerate(vocab)}
    rows, cols = [], []
    for r, (T, _, _) in enumerate(recs):
        for t in set(T):
            if t in vi:
                rows.append(r)
                cols.append(vi[t])
    X = csr_matrix((np.ones(len(rows)), (rows, cols)), shape=(len(recs), len(vocab)))
    y = np.array([f for _, f, _ in recs])
    seeds = np.array([s for _, _, s in recs])
    p = np.zeros(len(y))
    for tr, te in GroupKFold(5).split(X, y, seeds):
        p[te] = LogisticRegression(C=C, max_iter=4000).fit(X[tr], y[tr]).predict_proba(X[te])[:, 1]
    m = LogisticRegression(C=C, max_iter=4000).fit(X, y)
    fails = collections.Counter(t for T, f, _ in recs if f for t in set(T))
    model = {"at": datetime.datetime.now().isoformat(timespec="seconds"), "renders": len(recs),
             "failure": round(float(y.mean()), 4), "auc (cross-validated, by seed)": round(float(roc_auc_score(y, p)), 4),
             "intercept": round(float(m.intercept_[0]), 4),
             "weights": {t: round(float(c), 4) for t, c in zip(vocab, m.coef_[0])},
             "support": {t: [n[t], fails[t]] for t in vocab}}
    tmp = os.path.join(run, "risk.json.tmp")
    json.dump(model, open(tmp, "w", encoding="utf-8"), ensure_ascii=False)
    os.replace(tmp, os.path.join(run, "risk.json"))
    return model


def score(model, names):
    z = model["intercept"] + sum(model["weights"].get(t, 0.0) for t in set(names))
    return 1 / (1 + math.exp(-z))


def hazards(model, skip):
    """[(tag, weight, renders, failure rate)], most blamed first, for tags `skip` does not refuse."""
    base = model["failure"]
    out = []
    for t, c in model["weights"].items():
        k, f = model["support"][t]
        if c < HAZARD_COEF or k < HAZARD_MIN or f / k < HAZARD_LIFT * base or t in CAST or skip(t):
            continue
        out.append((t, c, k, round(f / k, 3)))
    return sorted(out, key=lambda x: -x[1])


# ------------------------------------------------------------------------------- the user's eye
# The tagger sees a second girl or a split picture; the user also sees arms that are missing or one
# too many, bodies that melt. What the user threw out (user, 2026-10-09: "해주세요") is a second model,
# fitted on every picture the user looked at:
# - the human batches the loop has read: every picture shown, trashed or kept;
# - the 2-person grounding round (600 pictures, all looked at);
# - the user's own browsing of the loop's folders: what went to _Trash failed, what went to _Keep
#   passed (pictures merely left where they are say nothing: they may not have been looked at).
# Only pictures the tagger passed count: the user also throws out what the tagger catches (a split
# picture), and that is the tagger model's to predict. So the human model is the chance of being
# thrown out *given the tagger passed*, and a prompt's chance of failing either judge is
# 1 - (1 - tagger risk) * (1 - human risk).
HUMAN_MIN_TAG = 8
HUMAN_C = 0.1


def _index(run):
    """basename of a render -> (tags, seed, tagger passed), the last record of each name."""
    out = {}
    for line in open(os.path.join(run, "renders.jsonl"), encoding="utf-8"):
        r = json.loads(line)
        out[os.path.basename(r["file"])] = ([t.strip() for t in r["text"].split(",") if t.strip()], r["seed"], r["v"])
    return out


def human_records(run, read_batches):
    """(tags, trashed, group, source) for every picture the user judged that the tagger passed."""
    from autoloop_real import OUTPUT, SECOND_GIRL, VIEWS, JUDGE_AT
    idx = _index(run)
    out = []
    for f in sorted(os.listdir(run)):
        if not (f.startswith("human_batch_") and f.endswith(".json")):
            continue
        b = json.load(open(os.path.join(run, f), encoding="utf-8"))
        if b["k"] not in read_batches:
            continue
        trash_dir = os.path.join(b["dir"], "_Trash")
        trashed = set(os.listdir(trash_dir)) if os.path.isdir(trash_dir) else set()
        for name, (bid, arm) in b["names"].items():
            rec = idx.get(os.path.basename(b["blocks"][bid]["arms"][arm]["file"]))
            if rec and rec[2]:
                out.append((rec[0], int(name in trashed), f"seed{rec[1]}", "batch"))
    g = os.path.join(OUTPUT, "auto screening", "multicast", "grounding")
    if os.path.exists(os.path.join(g, "results.jsonl")):
        trash_dir = os.path.join(g, "_Trash")
        trashed = {os.path.splitext(n)[0] for n in os.listdir(trash_dir)} if os.path.isdir(trash_dir) else set()
        for line in open(os.path.join(g, "results.jsonl"), encoding="utf-8"):
            r = json.loads(line)
            seen = r["seen"]
            if max(seen.get(t, 0) for t in SECOND_GIRL + VIEWS) >= JUDGE_AT:
                continue
            out.append(([t.strip() for t in r["text"].split(",") if t.strip()], int(r["file"] in trashed),
                        f"seed{r['seed']}", "grounding"))
    for folder in (os.path.join(OUTPUT, "auto screening", "autoloop", os.path.basename(run)),
                   os.path.join(OUTPUT, "auto screening", "multicast", os.path.basename(run))):
        for sub, label in (("_Trash", 1), ("_Keep", 0)):
            d = os.path.join(folder, sub)
            if not os.path.isdir(d):
                continue
            for n in os.listdir(d):
                rec = idx.get(n)
                if rec and rec[2]:
                    out.append((rec[0], label, f"seed{rec[1]}", "browsing"))
    return out


def _load_feats(T):
    import sys as _sys
    _sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "multicast"))
    from hand_load import load_of
    from body import over
    return [len(T), sum(load_of(t) for t in T), int(over(T)), int("1boy" in T)]


LOAD_NAMES = ["tags", "hand load", "over the body budget", "pair"]


def fit_human(run, read_batches):
    from scipy.sparse import csr_matrix, hstack
    from sklearn.linear_model import LogisticRegression
    from sklearn.metrics import roc_auc_score
    from sklearn.model_selection import GroupKFold
    recs = human_records(run, read_batches)
    y = np.array([f for _, f, _, _ in recs])
    if len(recs) < 200 or y.sum() < 20:
        return None
    n = collections.Counter(t for T, _, _, _ in recs for t in set(T))
    vocab = [t for t, k in n.most_common(MAX_VOCAB) if k >= HUMAN_MIN_TAG]
    vi = {t: i for i, t in enumerate(vocab)}
    rows, cols = [], []
    for r, (T, _, _, _) in enumerate(recs):
        for t in set(T):
            if t in vi:
                rows.append(r)
                cols.append(vi[t])
    Xt = csr_matrix((np.ones(len(rows)), (rows, cols)), shape=(len(recs), len(vocab)))
    L = np.array([_load_feats(T) for T, _, _, _ in recs], float)
    mu, sd = L.mean(0), L.std(0) + 1e-9
    X = hstack([Xt, csr_matrix((L - mu) / sd)]).tocsr()
    groups = np.array([g for _, _, g, _ in recs])
    p = np.zeros(len(y))
    for tr, te in GroupKFold(5).split(X, y, groups):
        p[te] = LogisticRegression(C=HUMAN_C, max_iter=4000).fit(X[tr], y[tr]).predict_proba(X[te])[:, 1]
    m = LogisticRegression(C=HUMAN_C, max_iter=4000).fit(X, y)
    coef = m.coef_[0]
    fails = collections.Counter(t for T, f, _, _ in recs if f for t in set(T))
    model = {"at": datetime.datetime.now().isoformat(timespec="seconds"), "judged": len(recs),
             "thrown out": int(y.sum()), "sources": dict(collections.Counter(s for *_, s in recs)),
             "auc (cross-validated, by seed)": round(float(roc_auc_score(y, p)), 4),
             "intercept": round(float(m.intercept_[0]), 4),
             "weights": {t: round(float(c), 4) for t, c in zip(vocab, coef[:len(vocab)])},
             "support": {t: [n[t], fails[t]] for t in vocab},
             "load": {k: {"mean": round(float(a), 4), "sd": round(float(b), 4), "weight": round(float(c), 4)}
                      for k, a, b, c in zip(LOAD_NAMES, mu, sd, coef[len(vocab):])}}
    path = os.path.join(run, "risk.json")
    full = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {}
    full["human"] = model
    full["combined"] = "1 - (1 - tagger risk) * (1 - human risk); human risk adds the load terms: " \
                       "weight * (value - mean) / sd for each of " + ", ".join(LOAD_NAMES)
    tmp = path + ".tmp"
    json.dump(full, open(tmp, "w", encoding="utf-8"), ensure_ascii=False)
    os.replace(tmp, path)
    return model


def score_human(model, names):
    z = model["intercept"] + sum(model["weights"].get(t, 0.0) for t in set(names))
    for k, v in zip(LOAD_NAMES, _load_feats(list(names))):
        q = model["load"][k]
        z += q["weight"] * (v - q["mean"]) / q["sd"]
    return 1 / (1 + math.exp(-z))
