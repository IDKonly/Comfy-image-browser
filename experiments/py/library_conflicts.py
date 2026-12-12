"""Stage 0 of the conflict screen: read the tagged library for pairs of tags that fight.

Input is each picture's prompt as the lab decomposes it (`preference-lab --export`: what it was
asked for) and the table `library_tag.py` wrote (what the tagger sees in it). Three outcomes,
each read against what the same picture's render session would have given anyway:

- cast: a prompt for one girl and nobody else, and the tagger does not see a solo girl;
- suppression: a tag that was asked for and did not come out — read per tag and directed:
  `A` suppresses `B` when `B` comes out less often in prompts that also ask for `A`;
- leakage: a hair or eye colour the prompt did not ask for, in a prompt that asked for another
  one — the colour went somewhere it was not sent.

The library is observational: pictures come from sessions with their own checkpoint, LoRAs,
size and habits, and the same prompt is often rendered many times. So every expectation is
taken within the session's stratum (checkpoint, LoRAs, character block, size) and prompt length, and every score
is summed over distinct prompts, with a variance taken from those prompts' own spread when that
is the larger — a prompt rendered fifty times is one piece of evidence, not fifty. What comes
out is a list of candidates for the rendered screen, not conclusions.
"""
import argparse
import collections
import json
import math
import os
import re
import sqlite3

import numpy as np
try:
    import scipy.sparse as sp
    from scipy.special import erfc, expit, logit
except ModuleNotFoundError:  # Optional: only conflict-matrix CLI analysis needs scipy; `someone_else()` is pure Python.
    sp = None
    erfc = expit = logit = None

SEEN = 0.35          # "in the picture", unless the table names its tagger's own threshold
SOLO = 0.5           # below this the picture is not one girl alone
MIN_PROMPTS = 8      # distinct prompts behind a pair before it is scored at all
RENDERABLE = 0.3     # a tag that comes out less often than this is not measured for suppression
MIN_TAG = 30         # distinct prompts behind a tag before it is measured on its own
SHRINK = 5.0         # pseudo-pictures pulling a small stratum's rate toward the tag's own
SESSION = 50         # pictures behind a character or LoRA stack before it is held fixed
BINS = 7             # prompt length, in eights of tags
Q = 0.05

# Kept in step with `solo.rs`: tags that put somebody else in the picture.
OTHERS = {
    "1boy", "2boys", "3boys", "4boys", "5boys", "6+boys", "multiple_boys",
    "2girls", "3girls", "4girls", "5girls", "6+girls", "multiple_girls",
    "hetero", "yuri", "yaoi", "couple", "group", "solo_focus",
    "faceless_male", "male_focus", "penis", "multiple_penises",
    "walk-in", "groping", "pov_hands", "holding_hands", "interlocked_fingers", "headpat",
    "princess_carry", "piggyback",
    "1other", "2others", "3others", "multiple_others",
    # Screening only, not the app's solo rule: the model draws the hypnotist's hand holding it, and
    # the tagger counts that hand as a second person — 94 of 94 such pictures failed the tagger and
    # passed the user (candidate round, 2026-10-05).
    "pendulum",
}
PARTS = ["disembodied", "another's", "other's", "others'", "paizuri", "fellatio", "handjob",
         "footjob", "cunnilingus", "irrumatio", "kissing", "imminent_penetration", "cum_on", "cum_in"]
WORDS = {"sex", "kiss"}

COLOURS = ["aqua", "black", "blonde", "blue", "brown", "green", "grey", "orange", "pink",
           "purple", "red", "silver", "white", "yellow"]
# A prompt that asks for more than one colour in a region has no wrong colour to catch.
MIXED = {
    "hair": {"multicolored_hair", "two-tone_hair", "gradient_hair", "streaked_hair",
             "colored_inner_hair", "split-color_hair", "rainbow_hair"},
    "eyes": {"heterochromia", "multicolored_eyes", "gradient_eyes"},
}

def someone_else(tags):
    return any(t in OTHERS or any(p in t for p in PARTS)
               or any(w in WORDS for w in re.split(r"[^a-z0-9]+", t)) for t in tags)


def bh(p):
    p = np.asarray(p, dtype=float)
    if len(p) == 0:
        return p
    order = np.argsort(p)
    q = p[order] * len(p) / np.arange(1, len(p) + 1)
    q = np.minimum.accumulate(q[::-1])[::-1]
    out = np.empty(len(p))
    out[order] = np.minimum(q, 1.0)
    return out


def at(M, r, c):
    """Values of a sparse matrix at the given coordinates."""
    return np.asarray(M.tocsr()[r, c]).ravel()


def pair_scores(XP, res, var):
    """Over distinct prompts (rows of XP, 0/1 per tag), each pair's summed residual and the
    larger of its two variances: the prompts' own spread, and what the model expects."""
    XPT = XP.T.tocsr()
    count = (XPT @ XP).tocoo()
    keep = (count.row != count.col) & (count.data >= MIN_PROMPTS)
    r, c, n = count.row[keep], count.col[keep], count.data[keep]
    num = at(XPT @ sp.diags(res) @ XP, r, c)
    rob = at(XPT @ sp.diags(res * res) @ XP, r, c)
    mod = at(XPT @ sp.diags(var) @ XP, r, c)
    v = np.maximum(rob, mod)
    z = np.divide(num, np.sqrt(v), out=np.zeros_like(num), where=v > 0)
    return r, c, n, num, z


def analyse(requests, tagged_db, out_dir):
    """Read `requests` (each picture's decomposed prompt, one JSON line each — the lab's
    `--export`) against the tagger's table and write `stage0.json` into `out_dir`."""
    tagged = sqlite3.connect(f"file:{tagged_db}?mode=ro", uri=True)
    vocab = list(tagged.execute("SELECT name, category FROM vocab ORDER BY idx"))
    names = [n for n, _ in vocab]
    general = {n: i for i, (n, c) in enumerate(vocab) if c == 0}
    V = len(names)
    solo_i = names.index("solo")
    row = tagged.execute("SELECT value FROM meta WHERE key = 'seen'").fetchone()
    seen_at = float(row[0]) if row else SEEN
    row = tagged.execute("SELECT value FROM meta WHERE key = 'tagger'").fetchone()
    tagger = row[0] if row else ""

    # The lab's own reading of each prompt: the workflow's block and artist tags set aside,
    # the character block marked. The character is held fixed with the session, not tested —
    # otherwise one girl's whole appearance reads as a dozen tags that each do the same thing.
    # A character is held fixed where the library has enough of it: by name, or by a block that
    # recurs. A block drawn at random from appearance wildcards is not one girl, and its tags are
    # tested like any others. LoRA stacks likewise, where one was used enough to be a session.
    lines = [json.loads(line) for line in open(requests, encoding="utf-8")]

    def who(o):
        name = [t for t in o["character"] if "(" in t]
        return name[0] if name else ",".join(sorted(o["character"]))

    per_who = collections.Counter(who(o) for o in lines)
    per_lora = collections.Counter(",".join(sorted(o["loras"])) for o in lines)
    prompts = {}
    for o in lines:
        w_, l_ = who(o), ",".join(sorted(o["loras"]))
        fixed = w_ if per_who[w_] >= SESSION else ""
        # A fixed character's own tags stay in: they cannot be blamed for anything within the
        # stratum that holds them, but something else can still keep them from coming out.
        req = {t.replace(" ", "_") for t in o["tags"]} & set(general)
        prompts[o["file"]] = (req, (o["model"], l_ if per_lora[l_] >= SESSION else "", fixed))

    # ------------------------------------------------------------ one row per picture
    cluster_of, stratum_of = {}, {}
    cl, st, lens, req_sets, seen_all = [], [], [], [], []
    ri, rj, yv = [], [], []
    for path, w, h, probs in tagged.execute("SELECT path, width, height, probs FROM tagged"):
        if path not in prompts:
            continue
        req, session = prompts[path]
        if len(req) < 3:
            continue
        seen = {int(k): v for k, v in json.loads(probs).items()}
        i = len(cl)
        cl.append(cluster_of.setdefault(",".join(sorted(req)), len(cluster_of)))
        st.append(stratum_of.setdefault(session + (w, h), len(stratum_of)))
        lens.append(len(req))
        req_sets.append(req)
        seen_all.append(seen)
        for t in req:
            j = general[t]
            ri.append(i)
            rj.append(j)
            yv.append(1.0 if seen.get(j, 0.0) >= seen_at else 0.0)
    N, C, S = len(cl), len(cluster_of), len(stratum_of)
    cl, st = np.array(cl), np.array(st)
    ri, rj, yv = np.array(ri), np.array(rj), np.array(yv)
    lbin = np.minimum(np.array(lens) // 8, BINS - 1)
    print(f"{N} pictures, {C} distinct prompts, {S} strata", flush=True)

    X = sp.csr_matrix((np.ones(len(ri)), (ri, rj)), shape=(N, V))
    G = sp.csr_matrix((np.ones(N), (cl, np.arange(N))), shape=(C, N))       # prompt <- picture
    XP = (G @ X).tocsr()
    XP.data[:] = 1.0                                                          # prompt asks for tag
    per_tag = np.asarray(XP.sum(0)).ravel()                                   # distinct prompts
    summary = {"pictures": N, "prompts": C, "strata": S, "tagger": tagger, "seen": seen_at}

    # ------------------------------------------------------------ suppression
    asked = np.bincount(rj, minlength=V).astype(float)
    came = np.bincount(rj, weights=yv, minlength=V)
    rate = np.divide(came, asked, out=np.zeros(V), where=asked > 0)
    measured = (per_tag >= MIN_TAG) & (rate >= RENDERABLE)
    unrenderable = sorted(
        [{"tag": names[j], "prompts": int(per_tag[j]), "rate": round(float(rate[j]), 3)}
         for j in np.where((per_tag >= MIN_TAG) & (rate < RENDERABLE))[0]], key=lambda x: x["rate"])

    # Within the stratum, shrunk toward the tag's own rate; then one shift per prompt length.
    key = st[ri] * V + rj
    uk, inv = np.unique(key, return_inverse=True)
    k_asked = np.bincount(inv).astype(float)
    k_came = np.bincount(inv, weights=yv)
    e = (k_came[inv] + SHRINK * rate[rj]) / (k_asked[inv] + SHRINK)
    lg = logit(np.clip(e, 1e-4, 1 - 1e-4))
    lb = lbin[ri]
    for b in range(BINS):
        m = lb == b
        if m.sum() < 100:
            continue
        lo, hi = -3.0, 3.0
        for _ in range(40):
            mid = (lo + hi) / 2
            lo, hi = (lo, mid) if expit(lg[m] + mid).sum() > yv[m].sum() else (mid, hi)
        lg[m] += (lo + hi) / 2
    e = expit(lg)

    resid = sp.csr_matrix((yv - e, (ri, rj)), shape=(N, V))
    evar = sp.csr_matrix((e * (1 - e), (ri, rj)), shape=(N, V))
    R = (G @ resid).tocsr()                       # prompt x tag: observed minus expected
    Vm = (G @ evar).tocsr()
    R2 = R.multiply(R).tocsr()
    XPT = XP.T.tocsr()
    count = (XPT @ XP).tocoo()
    keep = (count.row != count.col) & (count.data >= MIN_PROMPTS) & measured[count.col]
    a_, b_, n_ = count.row[keep], count.col[keep], count.data[keep]
    num = at(XPT @ R, a_, b_)                     # A's prompts, B's shortfall
    v = np.maximum(at(XPT @ R2, a_, b_), at(XPT @ Vm, a_, b_))
    z = np.divide(num, np.sqrt(v), out=np.zeros_like(num), where=v > 0)
    # Some tags make everything harder to see — a man in the frame, a crowded bed — and every
    # tag beside them falls short. What is specific to the pair is the shortfall beyond A's own
    # broad one: A's shift on the logit scale over every tag asked for beside it (one Newton
    # step from zero), carried to B through B's own variance, so a tag that always comes out
    # is not charged for a shift it cannot show.
    mcol = measured[rj]
    res_pic = np.bincount(ri[mcol], weights=(yv - e)[mcol], minlength=N)
    var_pic = np.bincount(ri[mcol], weights=(e * (1 - e))[mcol], minlength=N)
    XT = X.T.tocsr()
    info = XT @ var_pic
    shift_a = np.divide(XT @ res_pic, info, out=np.zeros(V), where=info > 0)
    vmod = at(XPT @ Vm, a_, b_)
    specific = num - shift_a[a_] * vmod
    zs = np.divide(specific, np.sqrt(v), out=np.zeros_like(num), where=v > 0)
    p = erfc(-zs / math.sqrt(2)) / 2              # one-sided: only a shortfall is a conflict
    q = bh(p)
    print(f"suppression: {len(z)} directed pairs scored", flush=True)
    Xc = X.tocsc()
    Yc = sp.csr_matrix((yv, (ri, rj)), shape=(N, V)).tocsc()
    Ec = sp.csr_matrix((e, (ri, rj)), shape=(N, V)).tocsc()

    def rates(ai, bi):
        rows_b = Xc[:, bi].indices
        pick = np.intersect1d(Xc[:, ai].indices, rows_b, assume_unique=True)
        col_y, col_e = Yc[:, bi], Ec[:, bi]
        pos = np.searchsorted(col_e.indices, pick)
        seen_b = np.isin(pick, col_y.indices[col_y.data > 0]).mean()
        return len(pick), float(seen_b), float(col_e.data[pos].mean())

    supp = []
    for k in np.where(q < Q)[0]:
        pics, seen_b, exp_b = rates(a_[k], b_[k])
        supp.append({"a": names[a_[k]], "b": names[b_[k]], "prompts": int(n_[k]), "pictures": pics,
                     "seen": round(seen_b, 3), "expected": round(exp_b, 3),
                     "z": round(float(z[k]), 2), "z_specific": round(float(zs[k]), 2),
                     "a_broad": round(float(shift_a[a_[k]]), 3), "q": float(q[k])})
    supp.sort(key=lambda s: (s["q"], s["z_specific"]))

    # How broadly a tag suppresses: its shortfall over everything asked beside it.
    tot = np.asarray((XPT @ R).sum(1)).ravel()
    vt = np.maximum(np.asarray((XPT @ R2).sum(1)).ravel(), np.asarray((XPT @ Vm).sum(1)).ravel())
    zt = np.divide(tot, np.sqrt(vt), out=np.zeros(V), where=vt > 0)
    broad = [{"tag": names[j], "shortfall": round(float(-tot[j]), 1), "z": round(float(zt[j]), 2)}
             for j in np.argsort(zt) if per_tag[j] >= MIN_TAG and zt[j] < -4][:150]

    # ------------------------------------------------------------ cast
    from sklearn.linear_model import LogisticRegression
    alone = np.array([("1girl" in r) and not someone_else(r) for r in req_sets])
    y_cast = np.array([s.get(solo_i, 0.0) < SOLO for s in seen_all], dtype=float)
    idx = np.where(alone)[0]
    n_a = len(idx)
    St = sp.csr_matrix((np.ones(n_a), (np.arange(n_a), st[idx])), shape=(n_a, S))
    Lb = sp.csr_matrix((np.ones(n_a), (np.arange(n_a), lbin[idx])), shape=(n_a, BINS))
    Xa = X[idx]
    cols = np.where(per_tag >= MIN_PROMPTS)[0]
    ctx = sp.hstack([St, Lb]).tocsr()
    # Single tags against the session alone: what a tag does, anywhere.
    p0 = LogisticRegression(C=1.0, max_iter=500).fit(ctx, y_cast[idx]).predict_proba(ctx)[:, 1]
    # Pairs against the session and every tag's own effect: what two do together beyond that.
    D = sp.hstack([Xa[:, cols], ctx]).tocsr()
    p1 = LogisticRegression(C=0.5, max_iter=800).fit(D, y_cast[idx]).predict_proba(D)[:, 1]
    Ga = G[:, idx]
    live = np.asarray(Ga.sum(1)).ravel() > 0
    XPa = XP[np.where(live)[0]]

    def per_prompt(x):
        return np.asarray(Ga @ x).ravel()[live]

    res0, var0 = per_prompt(y_cast[idx] - p0), per_prompt(p0 * (1 - p0))
    t_num = XPa.T @ res0
    t_var = np.maximum(XPa.T @ (res0 * res0), XPa.T @ var0)
    t_n = np.asarray(XPa.sum(0)).ravel()
    tz = np.divide(t_num, np.sqrt(t_var), out=np.zeros(V), where=t_var > 0)
    cast_tags = [{"tag": names[j], "prompts": int(t_n[j]), "excess": round(float(t_num[j]), 1), "z": round(float(tz[j]), 2)}
                 for j in np.argsort(-tz) if t_n[j] >= MIN_TAG and tz[j] > 3][:150]
    r_, c_, n2, num2, z2 = pair_scores(XPa, per_prompt(y_cast[idx] - p1), per_prompt(p1 * (1 - p1)))
    upper = (r_ < c_) & (num2 > 0)
    r_, c_, n2, num2, z2 = r_[upper], c_[upper], n2[upper], num2[upper], z2[upper]
    q2 = bh(erfc(z2 / math.sqrt(2)) / 2)
    cast = [{"a": names[r_[k]], "b": names[c_[k]], "prompts": int(n2[k]), "excess": round(float(num2[k]), 1),
             "z": round(float(z2[k]), 2), "q": float(q2[k])} for k in np.where(q2 < Q)[0]]
    cast.sort(key=lambda s: (s["q"], -s["z"]))
    summary["cast"] = {"pictures": int(n_a), "not_solo": round(float(y_cast[idx].mean()), 4)}

    # ------------------------------------------------------------ leakage
    leak = []
    for region in ("hair", "eyes"):
        pal = {f"{c}_{region}" for c in COLOURS} & set(general)
        pal_j = {general[t]: t for t in pal}
        ii, yy, went = [], [], []
        for i, r in enumerate(req_sets):
            want = r & pal
            if not want or r & MIXED[region]:
                continue
            leaked = [t for j, t in pal_j.items() if t not in want and seen_all[i].get(j, 0.0) >= seen_at]
            ii.append(i)
            yy.append(1.0 if leaked else 0.0)
            went.append(leaked)
        ii, yy = np.array(ii), np.array(yy)
        g = yy.mean()
        k_s = np.bincount(st[ii], minlength=S).astype(float)
        y_s = np.bincount(st[ii], weights=yy, minlength=S)
        ee = (y_s[st[ii]] + SHRINK * g) / (k_s[st[ii]] + SHRINK)
        Gi = G[:, ii]
        li = np.asarray(Gi.sum(1)).ravel() > 0
        XPi = XP[np.where(li)[0]]
        rs = np.asarray(Gi @ (yy - ee)).ravel()[li]
        vs = np.asarray(Gi @ (ee * (1 - ee))).ravel()[li]
        num3 = XPi.T @ rs
        v3 = np.maximum(XPi.T @ (rs * rs), XPi.T @ vs)
        n3 = np.asarray(XPi.sum(0)).ravel()
        z3 = np.divide(num3, np.sqrt(v3), out=np.zeros(V), where=v3 > 0)
        ok = np.where((n3 >= MIN_PROMPTS) & (num3 > 0))[0]
        ok = np.array([j for j in ok if names[j] not in pal], dtype=int)
        q3 = bh(erfc(z3[ok] / math.sqrt(2)) / 2)
        into = collections.defaultdict(collections.Counter)
        for i, l in zip(ii, went):
            for t in l:
                for s_ in req_sets[i]:
                    into[s_][t] += 1
        for j, qv in zip(ok, q3):
            if qv < Q:
                leak.append({"region": region, "tag": names[j], "prompts": int(n3[j]),
                             "excess": round(float(num3[j]), 1), "z": round(float(z3[j]), 2), "q": float(qv),
                             "into": [t for t, _ in into[names[j]].most_common(3)]})
        summary[f"leak_{region}"] = {"pictures": int(len(ii)), "leaked": round(float(g), 4)}
    leak.sort(key=lambda s: (s["q"], -s["z"]))

    # ------------------------------------------------------------ write
    os.makedirs(out_dir, exist_ok=True)
    out = {"summary": summary, "unrenderable": unrenderable, "suppression": supp, "broad_suppressors": broad,
           "cast_pairs": cast, "cast_tags": cast_tags, "leakage": leak}
    # Written whole and then moved into place, so a reader never sees half a file.
    target = os.path.join(out_dir, "stage0.json")
    with open(target + ".part", "w", encoding="utf-8") as f:
        json.dump(out, f, ensure_ascii=False, indent=1)
    os.replace(target + ".part", target)
    print(json.dumps(summary), flush=True)
    print(f"suppression pairs: {len(supp)}; cast pairs: {len(cast)}; leakage tags: {len(leak)}; "
          f"unrenderable: {len(unrenderable)}", flush=True)
    return summary


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--requests", required=True, help="each picture's decomposed prompt: `preference-lab --export`")
    ap.add_argument("--tagged", required=True)
    ap.add_argument("--out", required=True, help="folder for the candidates")
    args = ap.parse_args()
    analyse(args.requests, args.tagged, args.out)


if __name__ == "__main__":
    main()
