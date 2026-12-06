"""Conflicts nobody designed for: a scan of every auto screening picture, every tag and tag pair.

Each screening round was built to ask about a few factors, and its reading asked only about them.
That assumes a failure in a round comes from what the round varied. It need not: every prompt
carries thirty-odd other tags, and two of them may fight in a way no round was looking at. The user
asked (2026-10-05) to stop assuming and scan the whole body of screening pictures.

Every picture from every round under `preference-lab/rounds` whose prompt asks for one girl and
nobody else (a prompt with company is expected to fail the solo judge) is one row: its prompt's
tags, its round, its block (the pictures of one block share a base prompt and a seed), and up to
three outcomes:

- `tagger`: the tagger did not see one girl (every round);
- `user`: the user sorted the picture out (the rounds the user sorted);
- `deformed`: sorted out by the user although the tagger saw one girl (the same rounds).

For each outcome a penalised logistic model takes the round and every frequent tag's own effect at
once, plus the prompt's length. A pair of tags is then tested for what neither explains alone: do
pictures with both fail more than the two tags' own effects predict? (A score test on the pair's
product term against that model, with the variance clustered by block, since the variants of one
prompt are not independent; Benjamini-Hochberg over every pair tested.) Single tags are reported by
their adjusted effect, with the agreement of two random halves of the blocks as a check.

    python conflict_scan.py [--rounds <dir>] [--rules <exported rules.txt>] [--out <dir>]
"""
import argparse
import collections
import itertools
import json
import math
import os
import random
import re
import sys

import numpy as np
from scipy import sparse
from sklearn.linear_model import LogisticRegression

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from library_conflicts import someone_else  # noqa: E402

ROUNDS = os.path.join(os.environ.get("APPDATA", ""), "com.kill9.comfyview", "preference-lab", "rounds")
OUTPUT = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\auto screening"
SOLO = 0.5
# The rounds the user sorted, and where their verdict lives.
SORTED = {
    "2026-10-02_010019_9a1deb390cae8440": ("list", "user_keep.txt"),
    "2026-10-03_024653_8cec3fcda8602205": ("folder", "_Trash"),
    "2026-10-04_202229_926cb78dae6f44a7": ("folder", "_Trash"),
}
# Pictures no experiment touched: the prompt as the generator wrote it, or a treatment that hit
# every tag alike (the random-mask round). What a round deliberately put side by side — the
# conflict screens' arms, the composition pairs, the factor variants — is left out, so a pair
# found here is not one a round planted.
NATURAL = {
    "2026-09-23_081132_73dfe91ee6b808da": {"neither"}, "2026-09-23_125745_07188b58b227bb27": {"neither"},
    "2026-09-23_141337_7dcb1d6249989548": {"neither"}, "2026-09-24_012140_6a44027986df324f": {"neither"},
    "2026-09-24_202019_6754674e118ffeb3": {"conflict"}, "2026-09-27_192249_31887ab0e46ab9fa": {"mask"},
    "2026-10-02_010019_9a1deb390cae8440": {"raw", "modified"}, "2026-10-02_201955_5a32b891467ba56f": {"with solo"},
    "2026-10-03_024653_8cec3fcda8602205": {"as is (repeat)"}, "2026-10-04_202229_926cb78dae6f44a7": {"as made"},
}
WEIGHT = re.compile(r":\s*-?\d+(?:\.\d+)?\s*$")


def norm(t):
    t = t.strip().lower().replace("_", " ")
    t = t.strip("()[]{} ")
    t = WEIGHT.sub("", t).strip("()[]{} ")
    return t


def load(rounds_dir, natural=False):
    pics = []
    for d in sorted(os.listdir(rounds_dir)):
        path = os.path.join(rounds_dir, d)
        if not os.path.exists(os.path.join(path, "auto.jsonl")) or not os.path.exists(os.path.join(path, "trial.json")):
            continue
        cells = {c["id"]: c for c in json.load(open(os.path.join(path, "trial.json"), encoding="utf-8"))["cells"]}
        sorted_out = None
        if d in SORTED:
            kind, where = SORTED[d]
            if kind == "list":
                sorted_out = set(open(os.path.join(path, where), encoding="utf-8").read().split())
            else:
                sorted_out = set(os.listdir(os.path.join(OUTPUT, d, where)))
        for line in open(os.path.join(path, "auto.jsonl"), encoding="utf-8"):
            try:
                r = json.loads(line)
            except ValueError:
                continue
            c = cells.get(r["id"])
            if c is None or r.get("solo") is None:
                continue
            if natural and not ({c.get("arm"), c.get("probe")} & NATURAL.get(d, set())):
                continue
            tags = []
            for t in c["text"].split(","):
                t = norm(t)
                if t and t not in tags:
                    tags.append(t)
            if "1girl" not in tags or someone_else({t.replace(" ", "_") for t in tags}):
                continue
            tagger = float(r["solo"]) < SOLO
            user = deformed = None
            if sorted_out is not None:
                user = os.path.basename(r["file"].replace("\\", "/")) in sorted_out
                deformed = user if not tagger else None
            pics.append({"round": d, "block": f"{d}|{c.get('block', r['id'])}", "tags": tags,
                         "tagger": tagger, "user": user, "deformed": deformed})
    return pics


def bh(ps):
    order = sorted(range(len(ps)), key=lambda i: ps[i])
    q = [0.0] * len(ps)
    running = 1.0
    for rank in range(len(ps), 0, -1):
        i = order[rank - 1]
        running = min(running, ps[i] * len(ps) / rank)
        q[i] = running
    return q


def scan(pics, outcome, min_prompts, min_pair, rules, out_lines, seed=7):
    rows = [p for p in pics if p[outcome] is not None]
    y = np.array([float(p[outcome]) for p in rows])
    say = lambda s="": (print(s), out_lines.append(s))
    say(f"\n================ {outcome.upper()}: {len(rows)} pictures, {int(y.sum())} failed ({y.mean():.1%}), "
        f"{len({p['block'] for p in rows})} blocks, {len({p['round'] for p in rows})} rounds")
    # vocabulary: tags in at least `min_prompts` distinct prompts
    prompts = {}
    for p in rows:
        prompts.setdefault(",".join(sorted(p["tags"])), p["tags"])
    df = collections.Counter(t for tags in prompts.values() for t in set(tags))
    vocab = sorted(t for t, n in df.items() if n >= min_prompts and t != "1girl")
    col = {t: i for i, t in enumerate(vocab)}
    rounds = sorted({p["round"] for p in rows})
    rcol = {r: len(vocab) + i for i, r in enumerate(rounds)}
    n_feat = len(vocab) + len(rounds) + 1
    data, ri, ci = [], [], []
    for i, p in enumerate(rows):
        for t in set(p["tags"]):
            if t in col:
                ri.append(i); ci.append(col[t]); data.append(1.0)
        ri.append(i); ci.append(rcol[p["round"]]); data.append(1.0)
        ri.append(i); ci.append(n_feat - 1); data.append(len(p["tags"]) / 10)
    X = sparse.csr_matrix((data, (ri, ci)), shape=(len(rows), n_feat))
    model = LogisticRegression(C=1.0, max_iter=3000, fit_intercept=False)
    model.fit(X, y)
    p_hat = model.predict_proba(X)[:, 1]
    resid = y - p_hat
    say(f"   vocabulary {len(vocab)} tags (each in >= {min_prompts} prompts); model fitted")

    # ---- single tags: adjusted effect, and whether two halves of the blocks agree
    blocks = sorted({p["block"] for p in rows})
    rng = random.Random(seed)
    half = set(rng.sample(blocks, len(blocks) // 2))
    mask = np.array([p["block"] in half for p in rows])
    coefs = []
    for m in (mask, ~mask):
        mm = LogisticRegression(C=1.0, max_iter=3000, fit_intercept=False).fit(X[m], y[m])
        coefs.append(mm.coef_[0])
    beta = model.coef_[0]
    present = np.asarray(X[:, :len(vocab)].sum(0)).ravel()
    fails_with = np.asarray(X[:, :len(vocab)].T @ y).ravel()
    single = []
    for t, j in col.items():
        agree = np.sign(coefs[0][j]) == np.sign(coefs[1][j])
        single.append((beta[j], t, int(present[j]), fails_with[j] / max(1, present[j]), agree, coefs[0][j], coefs[1][j]))
    say(f"   single tags, adjusted for every other tag and the round (OR; both halves of the blocks shown):")
    say(f"   {'tag':32s} {'pictures':>8s} {'fail':>6s}   OR    half A  half B")
    for b, t, n, rate, agree, a, c in sorted(single, reverse=True)[:25]:
        if agree:
            say(f"   {t:32s} {n:8d} {rate:6.0%}  {math.exp(b):5.2f}  {math.exp(a):5.2f}  {math.exp(c):5.2f}")
    say("   ... most protective:")
    for b, t, n, rate, agree, a, c in sorted(single)[:12]:
        if agree:
            say(f"   {t:32s} {n:8d} {rate:6.0%}  {math.exp(b):5.2f}  {math.exp(a):5.2f}  {math.exp(c):5.2f}")

    # ---- pairs: score test of the product term, variance clustered by block
    by_block = collections.defaultdict(list)
    for i, p in enumerate(rows):
        by_block[p["block"]].append(i)
    pair_prompts = collections.Counter()
    for tags in prompts.values():
        vt = sorted({t for t in tags if t in col})
        pair_prompts.update(itertools.combinations(vt, 2))
    cand = {k for k, n in pair_prompts.items() if n >= min_pair and df[k[0]] - n >= min_pair and df[k[1]] - n >= min_pair}
    U = collections.defaultdict(float)
    V = collections.defaultdict(float)
    I = collections.defaultdict(float)
    N = collections.Counter()
    F = collections.Counter()
    E = collections.defaultdict(float)
    for b, idx in by_block.items():
        part = collections.defaultdict(float)
        for i in idx:
            vt = sorted({t for t in rows[i]["tags"] if t in col})
            for k in itertools.combinations(vt, 2):
                if k in cand:
                    part[k] += resid[i]
                    I[k] += p_hat[i] * (1 - p_hat[i])
                    N[k] += 1
                    F[k] += y[i]
                    E[k] += p_hat[i]
        for k, s in part.items():
            U[k] += s
            V[k] += s * s
    keys = [k for k in cand if V[k] > 0]
    z = {k: U[k] / math.sqrt(V[k]) for k in keys}
    ps = [math.erfc(abs(z[k]) / math.sqrt(2)) for k in keys]
    q = dict(zip(keys, bh(ps)))
    say(f"   pairs tested: {len(keys)} (each in >= {min_pair} prompts, and each tag in >= {min_pair} without the other)")
    hits = sorted([k for k in keys if z[k] > 0], key=lambda k: -z[k])
    say(f"   pairs that fail MORE together than their own effects predict (q = BH false discovery rate):")
    say(f"   {'pair':58s} {'pics':>5s} {'fail':>5s} {'expected':>8s}   z     q      rule?")
    shown = 0
    for k in hits:
        if q[k] > 0.25 and shown >= 15:
            break
        ruled = any(re.search(rf"(^|[ |,:]){re.escape(k[0])}([ |,]|$)", l) and re.search(rf"(^|[ |,:]){re.escape(k[1])}([ |,]|$)", l)
                    for l in rules)
        say(f"   {k[0] + ' + ' + k[1]:58s} {N[k]:5d} {F[k] / N[k]:5.0%} {E[k] / N[k]:8.0%}  {z[k]:5.1f}  {q[k]:.3f}  {'yes' if ruled else ''}")
        shown += 1
        if shown >= 40:
            break
    n_sig = sum(1 for k in keys if q[k] < 0.05 and z[k] > 0)
    say(f"   pairs at q < 0.05 failing more together: {n_sig}; failing less together: {sum(1 for k in keys if q[k] < 0.05 and z[k] < 0)}")
    return {"pairs": [{"pair": list(k), "n": N[k], "fail": F[k] / N[k], "expected": E[k] / N[k], "z": z[k], "q": q[k]}
                      for k in hits[:200]],
            "single": [{"tag": t, "or": math.exp(b), "n": n, "fail": rate, "halves_agree": bool(agree)}
                       for b, t, n, rate, agree, a, c in sorted(single, reverse=True)]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rounds", default=ROUNDS)
    ap.add_argument("--rules", default="")
    ap.add_argument("--out", default="")
    ap.add_argument("--natural", action="store_true", help="only pictures no experiment touched (see NATURAL)")
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    pics = load(args.rounds, args.natural)
    print(f"pictures with one girl and nobody else: {len(pics)} from {len({p['round'] for p in pics})} rounds")
    rules = [l for l in open(args.rules, encoding="utf-8").read().splitlines() if l.startswith("if ")] if args.rules else []
    out_lines, res = [], {}
    lo = 15 if args.natural else 20
    res["tagger"] = scan(pics, "tagger", lo + 10, lo + 5, rules, out_lines)
    res["user"] = scan(pics, "user", lo, lo, rules, out_lines)
    res["deformed"] = scan(pics, "deformed", lo, lo, rules, out_lines)
    if args.out:
        os.makedirs(args.out, exist_ok=True)
        open(os.path.join(args.out, "conflict_scan.txt"), "w", encoding="utf-8").write("\n".join(out_lines))
        json.dump(res, open(os.path.join(args.out, "conflict_scan.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)


if __name__ == "__main__":
    main()
