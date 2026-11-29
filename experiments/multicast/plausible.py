"""Plausibility: do a prompt's tags belong in one picture the way people write them? (user, 2026-10-12:
keep tags within a believable range of each other — TPO, a time, place and occasion the clothes and the
act fit; unusual clothes have no TPO, but context that holds together should raise the keep rate.)

The measure is the library's own: for two scene-level tags (not the cast, not a character's looks), the
shrunk PMI log((together + 0.5) / (expected + 0.5)) over the library's prompts. A prompt's plausibility is
the mean over its pairs; a tag's fit is its mean with the rest. The range people write is the library's
lines themselves: FLOOR_MEAN and FLOOR_TAG are the 10th percentiles of their lines' mean and of their
least fitting tag.

Measured on week1 (2026-10-12, coherence_study.py): prompts below the library's 10th percentile failed
18.9% (n 6,390) against 9.0%; holding the mode and the length, mean PMI log-odds -1.29 (p 2e-21); in the
pair mode 25.4% against 8.8%. The user's trash (tagger-passed pictures): a tag below FLOOR_TAG 12.4%
against 4.2% raw, not significant holding the mode. The solo procedural mode, which runs hot on purpose
to find failures, is below the floor almost always.
"""
import collections
import json
import os

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
CACHE = os.path.join(HERE, "plausible_cache_tagscreen.npz")
# The reference (user, 2026-10-12): only the tag-screening pictures' prompts, the closest to Danbooru's own
# tagging of real pictures. The rest of the library is wildcard and recombiner output, and the user's
# thrown-out pictures; the first cache (plausible_cache.npz) was built on all of it.
REFERENCE = lambda path: "tag screening" in path.replace("\\", "/").lower()
MIN_TAG = 5
CAST = {"1girl", "1boy", "solo", "hetero", "2girls", "multiple girls", "1other", "multiple boys"}
LOOKS_END = ("hair", "eyes", "bangs", "breasts", "skin", "ahoge", "sidelocks", "pupils", "eyelashes")
DROPS = 2                  # at most this many tags dropped to bring a prompt into the range
CONTEXT = 3                # a candidate is judged once this many scene-level tags are chosen


def scene_level(t, roles):
    from hierarchy import is_identity
    r = roles.get(t)
    if t in CAST or is_identity(t):
        return False
    if r is not None:
        return r["component"] != "character"
    return not any(t.endswith(w) for w in LOOKS_END)


class Plausible:
    def __init__(self):
        roles = json.load(open(os.path.join(HERE, "roles.json"), encoding="utf-8"))["roles"]
        self.roles = roles
        if os.path.exists(CACHE):
            z = np.load(CACHE, allow_pickle=False)
            self.vocab = list(z["vocab"])
            self.f, self.N = z["f"], float(z["N"])
            from scipy.sparse import csr_matrix
            self.C = csr_matrix((z["data"], z["indices"], z["indptr"]), shape=(len(self.vocab),) * 2)
            self.floor_mean, self.floor_tag = float(z["floor_mean"]), float(z["floor_tag"])
        else:
            self._build(roles)
        self.ix = {t: i for i, t in enumerate(self.vocab)}

    def _build(self, roles):
        from scipy.sparse import csr_matrix
        from multicast import library
        solo, pair = library(only=REFERENCE)
        lines = [set(T) for T in solo + pair]
        self.lines = len(solo), len(pair)
        n = collections.Counter(t for T in lines for t in T)
        self.vocab = sorted(t for t in n if n[t] >= MIN_TAG and scene_level(t, roles))
        ix = {t: i for i, t in enumerate(self.vocab)}
        rows, cols = [], []
        for r, T in enumerate(lines):
            for t in T:
                if t in ix:
                    rows.append(r)
                    cols.append(ix[t])
        X = csr_matrix((np.ones(len(rows), np.float32), (rows, cols)), shape=(len(lines), len(self.vocab)))
        self.C = (X.T @ X).tocsr()
        self.f = np.array([n[t] for t in self.vocab], np.float64)
        self.N = float(len(lines))
        self.ix = ix
        fits = [self.fit(T) for T in lines[::3]]
        fits = [x for x in fits if x is not None]
        self.floor_mean = float(np.percentile([m for m, _, _ in fits], 10))
        self.floor_tag = float(np.percentile([w for _, w, _ in fits], 10))
        np.savez_compressed(CACHE, vocab=np.array(self.vocab), f=self.f, N=self.N, data=self.C.data,
                            indices=self.C.indices, indptr=self.C.indptr, floor_mean=self.floor_mean,
                            floor_tag=self.floor_tag)

    def pmi(self, I, J):
        """Shrunk PMI between the tags at indices I (rows) and J (columns)."""
        c = self.C[I][:, J].toarray()
        e = np.outer(self.f[I], self.f[J]) / self.N
        return np.log((c + 0.5) / (e + 0.5))

    def fit(self, names):
        """(mean PMI over the pairs, the least fitting tag's mean, that tag) or None (under 3 tags)."""
        I = sorted({self.ix[t] for t in names if t in self.ix})
        if len(I) < 3:
            return None
        P = self.pmi(I, I)
        np.fill_diagonal(P, 0.0)
        k = len(I)
        per = P.sum(1) / (k - 1)
        w = int(per.argmin())
        return float(P.sum() / (k * (k - 1))), float(per[w]), self.vocab[I[w]]

    def per_tag(self, names):
        """(mean PMI over the pairs, {tag: its mean with the rest}) or None (under 3 tags)."""
        I = sorted({self.ix[t] for t in names if t in self.ix})
        if len(I) < 3:
            return None
        P = self.pmi(I, I)
        np.fill_diagonal(P, 0.0)
        k = len(I)
        return float(P.sum() / (k * (k - 1))), {self.vocab[i]: float(v) for i, v in zip(I, P.sum(1) / (k - 1))}

    def plausible(self, names):
        x = self.fit(names)
        return x is None or (x[0] >= self.floor_mean and x[1] >= self.floor_tag)

    def candidate_fit(self, cands, chosen):
        """Each candidate's mean PMI with the chosen tags (names); NaN where it cannot be judged."""
        J = [self.ix[t] for t in chosen if t in self.ix]
        out = np.full(len(cands), np.nan)
        if len(J) < CONTEXT:
            return out
        known = [k for k, t in enumerate(cands) if t in self.ix]
        if known:
            P = self.pmi([self.ix[cands[k]] for k in known], J)
            out[known] = P.mean(1)
        return out


# A picture's time, place and occasion (TPO): Danbooru's locations and holidays, the time of day and the
# season, inside or outside. A generator takes its template line's one first, beside the frame, so the
# clothes and the rest are then drawn to fit it.
TIME = {"day", "night", "sunset", "sunrise", "evening", "twilight", "summer", "winter", "autumn", "spring",
        "snow", "snowing", "rain", "raining", "indoors", "outdoors"}
PLACE_GROUPS = {"tag group:locations", "tag group:holidays and celebrations"}
NOT_PLACE = {"touhou", "moon", "water", "heart-shaped box", "heart-shaped chocolate", "box of chocolates", "beer",
             "santa costume", "water gun", "paper lantern", "thank you", "masu", "mistletoe", "rope", "ribbon"}
_PLACES = None


def is_place(t):
    global _PLACES
    if _PLACES is None:
        g = json.load(open(os.path.join(HERE, "groups.json"), encoding="utf-8"))["tags"]
        _PLACES = {k.replace("_", " ") for k, v in g.items() if any(x[0] in PLACE_GROUPS for x in v)}
    return t in TIME or (t in _PLACES and t not in NOT_PLACE)


_P = None


def get():
    global _P
    if _P is None:
        _P = Plausible()
    return _P


def rule_plausible(names, protected=()):
    """Up to DROPS of the least fitting tags dropped while a tag fits below the library's range (the cast,
    a character's looks, the frame and `standing` are never the ones)."""
    from body import FRAME_OUT, PROTECTED, SEX_ACTS
    p = get()
    names = list(names)
    # the act is decided first in the tree: the place and the clothes are made to fit it, not it to them
    acts = {t for t in names if p.roles.get(t, {}).get("role") == "act"} | (set(names) & SEX_ACTS)
    keep = set(protected) | PROTECTED | set(FRAME_OUT) | acts
    for _ in range(DROPS):
        x = p.per_tag(names)
        if x is None:
            break
        free = {t: v for t, v in x[1].items() if t not in keep}
        if not free or min(free.values()) >= p.floor_tag:
            break
        worst = min(free, key=free.get)
        names = [t for t in names if t != worst]
    return names



# The load of a prompt (2026-10-12): in the loop's pair prompts failure climbs with the number of tags, 4%
# under 25, 9.5% at 25-31, 23% at 32-39, 33% at 40 and over (800 renders), while the tag-screening lines
# the generator learns from run to 34 on average. Whether the length itself is a cause is the loop's to
# test: the prompt cut to LENGTH_CAP tags, the least fitting scene-level tags going first (never the cast,
# a character's looks, the act, the frame or `standing`).
LENGTH_CAP = 28


def rule_length_cap(names, cap=LENGTH_CAP):
    from body import FRAME_OUT, PROTECTED, SEX_ACTS
    names = list(names)
    if len(names) <= cap:
        return names
    p = get()
    x = p.per_tag(names)
    if x is None:
        return names
    acts = {t for t in names if p.roles.get(t, {}).get("role") == "act"} | (set(names) & SEX_ACTS)
    keep = PROTECTED | set(FRAME_OUT) | acts
    free = sorted((v, t) for t, v in x[1].items() if t not in keep)
    drop = {t for _, t in free[:len(names) - cap]}
    return [t for t in names if t not in drop]

if __name__ == "__main__":
    import sys
    sys.stdout.reconfigure(encoding="utf-8")
    p = get()
    print(len(p.vocab), "scene-level tags; floors: mean", round(p.floor_mean, 3), "tag", round(p.floor_tag, 3))
    for s in ["1girl, solo, beach, bikini, ocean, smile, sun hat",
              "1girl, solo, beach, school uniform, snow, scarf, classroom",
              "1girl, 1boy, hetero, sex, missionary, bedroom, nude, on bed, sweat",
              "1girl, 1boy, hetero, sex, onsen, business suit, office", "1girl, solo, swimsuit, snow, winter coat, scarf, smile, standing"]:
        T = [t.strip() for t in s.split(",")]
        print(s, "->", p.fit(T), "->", rule_plausible(T))
