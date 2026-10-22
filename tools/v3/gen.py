"""The v3 generator: plan the scene, then let the content model write it, inside the scene compiler.

  plan      cast (one girl / a girl and a boy), rating (SFW / NSFW by the cast's own share), stage (NSFW, as the
            library's lines spread), length (a library line's), her (a real character, whole: the line's character
            step and every tag its character card owns, glasses and ribbons included: characters.py)
  write     the content model (lm.py) proposes the next tag; it is taken only if the scene compiler (scene.py)
            says the bodies can do it, it is no name outside her block, no drawing-error word, no tag the loop
            proved should go; policies from kb/body.json: two garments in a sex scene, no cum before stage 2
  one code  every branch (cast, rating, stage) is a plan token and a capacity, nothing else

    python -m v3.gen sample [--n 8] [--cast pair]
"""
import argparse
import collections
import json
import os
import random
import re
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.join(TOOLS, "multicast"), os.path.join(TOOLS, "autoloop")]
from v3 import scene  # noqa: E402
from v3.lm import CTX, OUT, len_token  # noqa: E402

STAGE = json.load(open(os.path.join(HERE, "kb", "stage.json"), encoding="utf-8"))
CUM = re.compile(STAGE["cum_pattern"])
BASE = {"solo": ["1girl", "solo"], "pair": ["1girl", "1boy", "hetero"]}
T = 1.0
TOP_P = 0.95
NSFW_WARDROBE = next(p["value"] for p in scene.KB["policy"] if p["id"] == "nsfw wardrobe slots")


class Gen:
    def __init__(self, rng, device=None, model_dir=None, temp=T, top_p=TOP_P):
        """model_dir: a content model's folder (default: the one in use, lm.OUT). temp / top_p: sampling (higher:
        more new pairings, poc/temperature.py 2026-10-20: T 1.4 triples the pairs no folder line writes)."""
        import torch
        self.rng = rng
        self.temp, self.top_p = temp, top_p
        self.novel = 0.0           # logit bonus for tags the user's own lines never write (set_novel)
        self.novel_max = 2         # at most this many of them a prompt: one pulls the next in (bonus 7: up to 16)
        self.torch = torch
        d = model_dir or OUT
        # the epoch that read held-out lines best (lm.py keeps it), else the last one
        best = os.path.join(d, "best.pt")
        st = torch.load(best if os.path.exists(best) else os.path.join(d, "ckpt.pt"), map_location="cpu",
                        weights_only=False)
        self.vocab = st["vocab"]
        self.ix = {t: i for i, t in enumerate(self.vocab)}
        from v3.lm import model
        self.dev = device or ("cuda" if torch.cuda.is_available() else "cpu")
        self.net = model(len(self.vocab)).to(self.dev)
        self.net.load_state_dict(st["model"])
        self.net.eval()
        data = json.load(open(os.path.join(d, "corpus.json"), encoding="utf-8"))
        self.lines = data["corpus"]
        # plans come from the user's own lines; the library's other prompts only when a required tag is written
        # nowhere else. Never a Danbooru post (`extra`): r4 (2026-10-17) took its character and scene with the
        # template (male characters as her, 17% non-sex girl+boy scenes) and keep fell from 12% to 3-4%
        self.by = collections.defaultdict(list)
        self.by_pre = collections.defaultdict(list)
        for k, L in enumerate(self.lines):
            if not L.get("extra"):
                (self.by_pre if L.get("pre") else self.by)[L["cast"]].append(k)
        V = len(self.vocab)
        special = np.array([t.startswith("<") for t in self.vocab])
        from genders import danbooru_dict
        from tag_policy import is_defect, is_disliked
        cat, _ = danbooru_dict()
        named = np.array([cat.get(t.replace(" ", "_"), cat.get(t)) in (3, 4) or "(cosplay)" in t for t in self.vocab])
        from finalize import program
        banned = set()
        for p in program():
            if p["tree"].get("do") == "drop" and p["site"][0] == p["site"][1]:
                banned |= set(p["tree"]["tags"])
        self.never = special | named | np.array([is_defect(t) or is_disliked(t) or t in banned for t in self.vocab])
        self.disliked = is_disliked
        from v3.characters import KB as CARDS, Cards
        self.cards = Cards() if os.path.exists(CARDS) else None
        self.never[self.ix["<eos>"]] = False
        self.cum = np.array([bool(CUM.search(t)) and t != "cum on penis" for t in self.vocab])
        # where each tag is written in a line (its tree step), by rating: a required tag goes in at its step
        steps = collections.defaultdict(collections.Counter)
        for L in self.lines:
            for t, st in zip(L["tags"], L["steps"]):
                steps[(L["rating"], t)][st] += 1
        self.step = {k: c.most_common(1)[0][0] for k, c in steps.items()}
        mine = {t for L in self.lines if not L.get("pre") for t in L["tags"]}
        self.outside = np.array([not t.startswith("<") and t not in mine for t in self.vocab])
        # a new tag that needs a second person: the scene compiler's tables do not know new tags, so one girl alone
        # does not get them (2026-10-20 dry run: `poking another's breast` in a solo prompt)
        self.outside_other = self.outside & np.array([bool(re.search(r"\banother|\bother's|\bpartner", t))
                                                      for t in self.vocab])

    def set_novel(self, bonus, most=2):
        """A logit bonus for every tag the user's own lines never write: how often a new tag is tried. Which one
        follows the model's own ranking among them, which reads the context only in a model fine-tuned with replay
        (poc/outside_mass.py 2026-10-20: the best outside tag's rank 3957 -> 1724; m3 gives them no mass at all)."""
        self.novel = float(bonus)
        self.novel_max = most

    def plan(self, cast=None, rating=None, must=()):
        cast = cast or self.rng.choice(["solo", "pair"])
        pool = [k for k in self.by[cast] if rating is None or self.lines[k]["rating"] == rating]
        if must:
            # the template from the lines that already write the most of the required tags, so the plan (rating,
            # stage, length) suits them: a classroom does not get a climax stage by chance
            for src in (pool, [k for k in self.by_pre[cast] if rating is None or self.lines[k]["rating"] == rating]):
                have = {k: len(set(must) & set(self.lines[k]["tags"])) for k in src}
                top = max(have.values(), default=0)
                if top:
                    pool = [k for k, n in have.items() if n == top]
                    break
        L = self.lines[self.rng.choice(pool)]          # the template: its rating, stage, length and her
        her = [t for t, s in zip(L["tags"], L["steps"]) if s == 0 and not self.disliked(t)]
        card = self.cards.match(L["tags"]) if self.cards else None
        if card:
            her += [t for t in self.cards.belongs(card, L["tags"]) if t not in her]
        return {"cast": cast, "rating": L["rating"], "stage": L["stage"], "length": len(L["tags"]), "her": her,
                "card": card["label"] if card else None}

    def write(self, plan, must=(), ban=(), boost=None):
        """must: tags every prompt carries, each put in at its own step (where the model would write it), so the
        tags after it are written knowing it; one the model never saw is kept in the prompt as written. ban: tags
        never chosen. boost: {tag: logit bias}, a softer push."""
        torch = self.torch
        head = ["<bos>", f"<cast={plan['cast']}>", f"<rating={plan['rating']}>",
                "<stage=none>" if plan["stage"] is None else f"<stage={plan['stage']}>", len_token(plan["length"])]
        base = BASE[plan["cast"]]
        sc = scene.Scene.of(base)
        if plan["rating"] == "nsfw":
            sc.cap["wardrobe"] = NSFW_WARDROBE * max(sc.g + sc.o, 1)
        chosen, unknown = [], []
        for t in plan["her"]:
            sc.add(t)
            (chosen if t in self.ix else unknown).append(t)      # a card's own word the model never saw: kept
        ids = [self.ix[t] for t in head + chosen]
        mask = self.never.copy()
        if plan["stage"] is not None and plan["stage"] < 2:
            mask |= self.cum
        for t in chosen:
            mask[self.ix[t]] = True
        if plan["cast"] == "solo":
            mask |= self.outside_other
        for t in ban:
            if t in self.ix:
                mask[self.ix[t]] = True
        bias = np.zeros(len(self.vocab), np.float32)
        for t, b in (boost or {}).items():
            if t in self.ix:
                bias[self.ix[t]] = b
        refused, missing = set(), []
        n_out = 0
        pending = [t for t in dict.fromkeys(must) if t not in chosen and t not in unknown]

        def step_of(t):
            return self.step.get((plan["rating"], t), 99)

        def put(upto):
            """the required tags whose step comes before `upto`, in step order"""
            for t in sorted([t for t in pending if step_of(t) < upto], key=step_of):
                pending.remove(t)
                if not sc.fits(t):
                    missing.append(t)          # the bodies cannot: reported, not forced
                    continue
                sc.add(t)
                if t in self.ix:
                    chosen.append(t)
                    mask[self.ix[t]] = True
                    ids.append(self.ix[t])
                else:
                    unknown.append(t)
        put(1)                                 # required character tags go with her
        if pending and "<given>" in self.ix:
            # a model trained with <given> blocks (lm.py --given) is handed the required tags it knows in one
            # block after her, as in training; the rest is written around them
            block = []
            for t in list(pending):
                pending.remove(t)
                if not sc.fits(t):
                    missing.append(t)
                    continue
                sc.add(t)
                if t in self.ix:
                    block.append(t)
                    mask[self.ix[t]] = True
                else:
                    unknown.append(t)
            if block:
                chosen += block
                ids += [self.ix["<given>"]] + [self.ix[t] for t in block] + [self.ix["</given>"]]
        while len(chosen) < plan["length"] and len(ids) < CTX:
            with torch.no_grad():
                logits = self.net(torch.tensor([ids], device=self.dev))[0, -1].float().cpu().numpy()
            logits += bias
            if self.novel:
                if n_out < self.novel_max:
                    logits[self.outside] += self.novel
                else:
                    logits[self.outside] = -np.inf
            logits[mask] = -np.inf
            for _ in range(64):
                p = np.exp((logits - logits.max()) / self.temp)
                p /= p.sum()
                order = np.argsort(-p)
                keep = order[: max(1, int(np.searchsorted(np.cumsum(p[order]), self.top_p)) + 1)]
                q = p[keep] / p[keep].sum()
                # clipped: the cumulative sum can end a hair below 1 (top-p 1.0 keeps the whole vocabulary)
                k = int(keep[min(int(np.searchsorted(np.cumsum(q), self.rng.random() * q.sum())), len(keep) - 1)])
                tag = self.vocab[k]
                if tag == "<eos>" or sc.fits(tag):
                    break
                logits[k] = -np.inf            # the bodies cannot: the next best
                refused.add(tag)
            else:
                break
            if tag == "<eos>":
                break
            if tag in pending:
                pending.remove(tag)            # the model wrote it itself
            if pending and step_of(tag) > min(step_of(t) for t in pending):
                put(step_of(tag))              # the model moved past a required tag's step: it goes in first
                if not sc.fits(tag):
                    continue
            sc.add(tag)
            chosen.append(tag)
            mask[k] = True
            ids.append(k)
            n_out += bool(self.outside[k])
        put(100)                               # whatever is still owed goes at the end
        self.last = {"plan": plan, "refused": sorted(refused), "missing": missing}
        return base + unknown + chosen

    def one(self, cast=None, rating=None, must=(), ban=(), boost=None):
        return self.write(self.plan(cast, rating, must), must, ban, boost)


def sample(args):
    g = Gen(random.Random(args.seed))
    for _ in range(args.n):
        T_ = g.one(args.cast)
        p = g.last["plan"]
        print(f"[{p['cast']} {p['rating']} stage {p['stage']} len {p['length']}] {', '.join(T_)}\n"
              f"   refused: {g.last['refused'][:8]}\n")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["sample"])
    ap.add_argument("--n", type=int, default=8)
    ap.add_argument("--cast", default=None)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    sample(a)
