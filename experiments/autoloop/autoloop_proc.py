"""Procedural prompts: built tag by tag from the library's statistics, not copied from its lines.

A prompt is grown component by component (character, expression, pose, action, clothing, accessory,
exposure, composition, concept — the recombiner's lexicon):

- how many tags each component gets is the profile of a random library line, so the shapes stay the
  library's own (a nude prompt has no clothing, a portrait few pose tags);
- each tag is drawn from its component by frequency ^ 0.5 (rare tags come up more than in the
  library) times exp(mean PMI with the tags already chosen / T). T is the one knob: low, prompts read
  like the library; high, they are new combinations the library never wrote;
- the result goes through the recombiner with nothing swapped, so its conflict rules (one hair colour,
  one outfit…), `solo` and a place are applied exactly as for every other prompt.

Forced tags (a suspect pair) are placed first and the rest is grown around them, so a pair is tested
in a prompt that fits it instead of being appended to one that does not.

Since 2026-10-09 (user: a character's ears, tails and scars leaked onto other characters; take the old
wildcards' idea of picking ever finer details):

- the character is a real one, whole: the character tags of one library line (her name, if any, and
  her looks), with every mark of her body that is hers for good (hierarchy.IDENTITY: ears, tails,
  horns, scars, tattoos ...). Those marks are never drawn on their own, so none lands on a girl who
  does not have it;
- coarse to fine: a tag is taken only once its coarser tags (hierarchy.parents_of: Danbooru's
  implications the library writes, and the library's own) are in the prompt, those of its own
  component or an earlier one.
"""
import collections
import json
import os
import subprocess
import tempfile

import sys

import numpy as np

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "multicast"))
from hierarchy import is_identity, parents_of  # noqa: E402
from body import TOYS, add, capacity, fits, line_states, parts_of  # noqa: E402

COMPONENTS = ["character", "expression", "pose", "action", "clothing", "accessory", "exposure", "composition",
              "concept"]
MIN_FREQ = 5
MAX_VOCAB = 6000


class ProcGen:
    def __init__(self, lines, lab, cache_dir, rng, category=None):
        """`lines`: the library's prompts as tag lists. `category`: Danbooru category per tag (3
        copyright, 4 character). A prompt names at most one character, and no copyright on its own:
        three names in a `1girl` prompt is three girls, a failure that says nothing about tags."""
        self.lab, self.rng = lab, rng
        category = category or {}
        freq = collections.Counter(t for T in lines for t in set(T))
        vocab = [t for t, n in freq.most_common(MAX_VOCAB) if n >= MIN_FREQ and t not in ("1girl", "solo")
                 and category.get(t) != 3]
        comp = self.lexicon(vocab, cache_dir)
        for t in vocab:
            if is_identity(t):
                comp[t] = "character"
        self.vocab = [t for t in vocab if comp.get(t) in COMPONENTS]
        self.idx = {t: i for i, t in enumerate(self.vocab)}
        V = len(self.vocab)
        self.comp_of = np.array([COMPONENTS.index(comp[t]) for t in self.vocab])
        self.by_comp = [np.nonzero(self.comp_of == c)[0] for c in range(len(COMPONENTS))]
        self.f = np.array([freq[t] for t in self.vocab], float)
        self.is_name = np.array([category.get(t) == 4 for t in self.vocab])
        self.prior = self.f ** 0.5
        # co-occurrence over the library, as PMI (pairs seen fewer than 2 times count 0)
        from scipy.sparse import csr_matrix
        rows, cols = [], []
        for r, T in enumerate(lines):
            for t in set(T):
                i = self.idx.get(t)
                if i is not None:
                    rows.append(r)
                    cols.append(i)
        X = csr_matrix((np.ones(len(rows), np.float32), (rows, cols)), shape=(len(lines), V))
        C = (X.T @ X).toarray().astype(np.float32)
        n = float(len(lines))
        with np.errstate(divide="ignore", invalid="ignore"):
            P = np.log(C * n / np.outer(self.f, self.f))
        P[(C < 2) | ~np.isfinite(P)] = 0.0
        np.fill_diagonal(P, 0.0)
        self.pmi = P.astype(np.float32)
        # component-count profiles of the library's lines
        self.profiles = []
        for T in lines:
            c = collections.Counter(comp.get(t) for t in T)
            self.profiles.append([c.get(k, 0) for k in COMPONENTS])
        # the library's characters, whole: each line's character tags (at most one name)
        ch = COMPONENTS.index("character")
        seen, self.blocks = set(), []
        for T in lines:
            b = tuple(sorted({self.idx[t] for t in T if t in self.idx and self.comp_of[self.idx[t]] == ch}))
            if b and b not in seen and sum(bool(self.is_name[i]) for i in b) <= 1:
                seen.add(b)
                self.blocks.append(b)
        self.identity = np.array([is_identity(t) for t in self.vocab])
        # what one body can do at once (body.py): no penis without a partner or a toy, two hands, one
        # posture, eyes closed or open
        parts = [parts_of(t) for t in self.vocab]
        self.consumer = np.array([bool(p) or bool(s) for p, s in parts])
        # dressed or undressed is decided first (user, 2026-10-10): each prompt keeps to the clothes of
        # the library line whose shape it follows
        self.line_dress = [line_states(T) for T in lines]
        # and the frame second, after the character (user, 2026-10-10): the line's framing tag, taken
        # before anything is drawn on a part it may leave out
        from body import BARE_BOTH, BARE_BOTTOM, BARE_TOP, FRAME_OUT
        self.line_frame = [next((self.idx[t] for t in T if t in FRAME_OUT and t in self.idx), None) for T in lines]
        # a bare decision is written out: the line's `nude` (or `topless`, `bottomless`) is taken with
        # the frame (left to a draw, generated prompts had 0.5% nude against the library's 6%)
        bare = BARE_BOTH | BARE_TOP | BARE_BOTTOM
        self.line_bare = [next((self.idx[t] for t in T if t in bare and t in self.idx), None) for T in lines]
        # the view: the line's back view, and its turn of the head (written in for an expression to show)
        from body import BACK_VIEW
        self.line_view = [next((self.idx[t] for t in T if t in BACK_VIEW and t in self.idx), None) for T in lines]
        self.line_look = ["looking back" in T for T in lines]
        self.look_back = self.idx.get("looking back")
        # the time, place and occasion with the frame (user, 2026-10-12: TPO), and the plausibility floor
        # when `floor` is on (tools/multicast/plausible.py)
        from plausible import is_place
        self.line_place = [next((self.idx[t] for t in T if is_place(t) and t in self.idx), None) for T in lines]
        self.floor = False
        # coarse to fine
        self.children = collections.defaultdict(list)
        self.n_parents = np.zeros(V, np.int32)
        for t, ps in parents_of(self.vocab, lines, skip={"1girl", "solo"}).items():
            i = self.idx[t]
            for q in ps:
                j = self.idx.get(q)
                if j is not None and self.comp_of[j] <= self.comp_of[i]:
                    self.children[j].append(i)
                    self.n_parents[i] += 1

    def lexicon(self, tags, cache_dir):
        path = os.path.join(cache_dir, "lexicon.json")
        known = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {}
        todo = [t for t in tags if t not in known]
        if todo:
            with tempfile.TemporaryDirectory() as tmp:
                src, dst = os.path.join(tmp, "t.txt"), os.path.join(tmp, "l.jsonl")
                open(src, "w", encoding="utf-8").write("\n".join(todo))
                subprocess.run([self.lab, "--lexicon", src, dst], check=True, stdout=subprocess.DEVNULL)
                for o in map(json.loads, open(dst, encoding="utf-8")):
                    known[o["tag"]] = o["component"]
            json.dump(known, open(path, "w", encoding="utf-8"), ensure_ascii=False)
        return known

    def one(self, T, force=()):
        """One prompt's tags (before the recombiner's rules)."""
        rng = self.rng
        r = rng.randrange(len(self.profiles))
        prof = list(self.profiles[r])
        chosen, out = [], []
        named = [False]
        total = np.zeros(len(self.vocab), np.float32)
        missing = self.n_parents.copy()
        ch = COMPONENTS.index("character")
        cap = capacity(["1girl", "solo"])
        used, states = {}, {k: set(v) for k, v in self.line_dress[r].items()}

        def take(i):
            if self.is_name[i]:
                named[0] = True
            chosen.append(i)
            nonlocal total
            total = total + self.pmi[:, i]
            out.append(self.vocab[i])
            for c in self.children.get(i, ()):
                missing[c] -= 1
            nonlocal cap
            add(used, states, self.vocab[i])
            if TOYS.search(self.vocab[i]):
                cap = capacity(["1girl", "solo"] + out)
        forced = []
        for t in force:
            i = self.idx.get(t)
            if i is None:
                out.append(t)             # a tag outside the model still goes in
                continue
            take(i)
            forced.append(i)
            c = self.comp_of[i]
            prof[c] = max(prof[c] - 1, 0)
        # her: a real character's block, one that has every forced character tag if any is forced
        need = {i for i in forced if self.comp_of[i] == ch}
        pool = [b for b in self.blocks if need <= set(b)] if need else self.blocks
        if pool and not (named[0] and not need):
            for i in pool[rng.randrange(len(pool))]:
                if i not in chosen and not (self.is_name[i] and named[0]):
                    take(i)
            prof[ch] = 0
        view = self.line_view[r]
        look = self.line_look[r] or (view is not None and prof[COMPONENTS.index("expression")] > 0)
        for i in (self.line_frame[r], view, self.look_back if look else None, self.line_bare[r], self.line_place[r]):
            if i is not None and i not in chosen and fits(used, states, self.vocab[i], cap):
                take(i)
                prof[self.comp_of[i]] = max(prof[self.comp_of[i]] - 1, 0)
        for c, k in enumerate(prof):
            cand = self.by_comp[c]
            if not len(cand):
                continue
            for _ in range(k):
                fit = total[cand] / max(len(chosen), 1)
                w = self.prior[cand] * np.exp(np.clip(fit / T, -30, 30))
                w[np.isin(cand, chosen)] = 0.0
                w[self.identity[cand]] = 0.0          # her marks come with her, never alone
                w[missing[cand] > 0] = 0.0            # coarse before fine
                for j in np.nonzero(self.consumer[cand] & (w > 0))[0]:
                    if not fits(used, states, self.vocab[cand[j]], cap):
                        w[j] = 0.0                   # more than one body can do
                if named[0]:
                    w[self.is_name[cand]] = 0.0
                if self.floor and (w > 0).sum() > 1:
                    from plausible import get as plaus
                    live = np.nonzero(w > 0)[0]
                    fitc = plaus().candidate_fit([self.vocab[cand[j]] for j in live], out)
                    bad = live[fitc < plaus().floor_tag]
                    if len(bad) < len(live):
                        w[bad] = 0.0
                s = w.sum()
                if s <= 0:
                    break
                take(int(cand[np.searchsorted(np.cumsum(w), rng.random() * s)]))
        return ["1girl", "solo"] + out

    def make(self, n, T, settings, dislike, force=()):
        """n prompts through the recombiner's rules (nothing swapped). Returns tag lists."""
        lines = [", ".join(self.one(T, force)) for _ in range(n)]
        with tempfile.TemporaryDirectory() as tmp:
            src, opts, out = (os.path.join(tmp, x) for x in ("p.txt", "o.json", "p.jsonl"))
            open(src, "w", encoding="utf-8").write("\n".join(lines))
            json.dump({"count": n, "seed": self.rng.randrange(1 << 30), "vary": [], "conflictsEnabled": True,
                       "disabledRules": settings.get("disabledRules", []),
                       "enabledExtraRules": settings.get("enabledExtraRules", []), "dedupeCorpus": False,
                       "keepQuality": False, "excludeContains": dislike, "excludeExceptions": [":|"]},
                      open(opts, "w", encoding="utf-8"))
            subprocess.run([self.lab, "--recombine", src, opts, out], check=True, stdout=subprocess.DEVNULL)
            return [[t.strip().lower() for t in json.loads(l)["text"].split(",") if t.strip()]
                    for l in open(out, encoding="utf-8")]
