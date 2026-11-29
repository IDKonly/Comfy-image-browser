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
import gc
import json
import os
import random
import re
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3 import scene  # noqa: E402
from v3.lm import CTX, OUT, len_token, model, scene_substep  # noqa: E402

with open(os.path.join(HERE, "kb", "stage.json"), encoding="utf-8") as _f:
    STAGE = json.load(_f)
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
        self.algo = "base"
        self.recent_tags = collections.deque(maxlen=24)
        self.torch = torch
        d = model_dir or OUT
        # the epoch that read held-out lines best (lm.py keeps it), else the last one
        best = os.path.join(d, "best.pt")
        st = torch.load(best if os.path.exists(best) else os.path.join(d, "ckpt.pt"), map_location="cpu",
                        weights_only=False)
        self.vocab = st["vocab"]
        self.ix = {t: i for i, t in enumerate(self.vocab)}
        self.arch = st.get("arch", "r6")
        self.arch_meta = st.get("arch_meta")
        self.dev = device or ("cuda" if torch.cuda.is_available() else "cpu")
        self.net = model(len(self.vocab), arch=self.arch, arch_meta=self.arch_meta).to(self.dev)
        self.net.load_state_dict(st["model"])
        self.net.eval()
        with open(os.path.join(d, "corpus.json"), encoding="utf-8") as f:
            data = json.load(f)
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
        self.named = named
        from finalize import program
        banned = set()
        for p in program():
            if p["tree"].get("do") == "drop" and p["site"][0] == p["site"][1]:
                banned |= set(p["tree"]["tags"])
        self.never = special | named | np.array([is_defect(t) or is_disliked(t) or t in banned for t in self.vocab])
        self.disliked = is_disliked
        self._is_defect = is_defect
        from v3.characters import KB as CARDS, Cards
        self.cards = Cards() if os.path.exists(CARDS) else None
        self.never[self.ix["<eos>"]] = False
        self.cum = np.array([bool(CUM.search(t)) and t != "cum on penis" for t in self.vocab])
        # where each tag is written in a line (its tree step), by rating: a required tag goes in at its step
        steps = collections.defaultdict(collections.Counter)
        for L in self.lines:
            for t, st_i in zip(L["tags"], L["steps"]):
                steps[(L["rating"], t)][st_i] += 1
        self.step = {k: c.most_common(1)[0][0] for k, c in steps.items()}
        mine = {t for L in self.lines if not L.get("pre") for t in L["tags"]}
        self.outside = np.array([not t.startswith("<") and t not in mine for t in self.vocab])
        # a new tag that needs a second person: the scene compiler's tables do not know new tags, so one girl alone
        # does not get them (2026-10-20 dry run: `poking another's breast` in a solo prompt)
        self.outside_other = self.outside & np.array([bool(re.search(r"\banother|\bother's|\bpartner", t))
                                                      for t in self.vocab])
        self._init_r8_tables()

    def _init_r8_tables(self):
        """Precompute normalized composite tag embeddings, sub-step slot groups, and high-synergy anchor pairs
        for Factor G=1 (Semantic Pivot Sampling + Anchor-First Bidirectional Scene Planning)."""
        emb = self.net.tag_embeddings().float().cpu().numpy()
        norms = np.linalg.norm(emb, axis=1, keepdims=True)
        self.emb_norm = emb / np.maximum(norms, 1e-8)

        self.slot_of = {}
        self.slot_members = collections.defaultdict(list)
        for idx, t in enumerate(self.vocab):
            if self.never[idx] or t.startswith("<"):
                continue
            for rt in ("sfw", "nsfw"):
                st = self.step.get((rt, t), 99)
                if st in (0, 99):
                    continue
                sub = scene_substep(t, st, rt)[0]
                key = (rt, st, sub)
                self.slot_of[(rt, idx)] = key
                self.slot_members[key].append(idx)
        self.slot_members = {k: np.array(v, dtype=np.int32) for k, v in self.slot_members.items()}

        # Build high-synergy (garment, pose/tpo) anchor pairs from user's own lines (3x weight for kept lines)
        self.anchor_pairs = collections.defaultdict(list)
        pair_counts = collections.defaultdict(collections.Counter)
        tag_counts = collections.defaultdict(collections.Counter)
        for L in self.lines:
            if L.get("pre"):
                continue
            w = 3 if L.get("kept") else 1
            key = (L["cast"], L["rating"])
            wear_tags = [
                t for t, s in zip(L["tags"], L["steps"])
                if s == 4 and t in self.ix and not self.never[self.ix[t]]
                and scene_substep(t, 4, L["rating"])[0] in (0, 1, 2, 3)
            ]
            scene_tags = [
                t for t, s in zip(L["tags"], L["steps"])
                if ((L["rating"] == "sfw" and s in (2, 3)) or (L["rating"] == "nsfw" and s in (1, 2, 10)))
                and t in self.ix and not self.never[self.ix[t]]
            ]
            for wt in set(wear_tags):
                tag_counts[key][wt] += w
            for st_t in set(scene_tags):
                tag_counts[key][st_t] += w
            for wt in set(wear_tags):
                for st_t in set(scene_tags):
                    if wt != st_t:
                        pair_counts[key][(wt, st_t)] += w

        for key, p_cnt in pair_counts.items():
            t_cnt = tag_counts[key]
            total = max(sum(t_cnt.values()), 1)
            scored = []
            for (wt, st_t), c in p_cnt.items():
                if c < 4:
                    continue
                pmi = np.log((c * total) / max(t_cnt[wt] * t_cnt[st_t], 1))
                if pmi > 0.15:
                    scored.append((float(pmi) * np.sqrt(c), wt, st_t))
            scored.sort(reverse=True)
            self.anchor_pairs[key] = [(wt, st_t) for _, wt, st_t in scored[:250]]

        # Keep-enriched tag bonus vector for semantic pivot weighting
        kept_cnt = collections.Counter()
        base_cnt = collections.Counter()
        for L in self.lines:
            if L.get("pre"):
                continue
            c_target = kept_cnt if L.get("kept") else base_cnt
            for t in set(L["tags"]):
                if t in self.ix:
                    c_target[self.ix[t]] += 1
        n_k = max(sum(kept_cnt.values()), 1)
        n_b = max(sum(base_cnt.values()), 1)
        self.taste_weight = np.ones(len(self.vocab), dtype=np.float32)
        for idx in range(len(self.vocab)):
            pk = (kept_cnt[idx] + 1.0) / (n_k + len(self.vocab))
            pb = (base_cnt[idx] + 1.0) / (n_b + len(self.vocab))
            self.taste_weight[idx] = float(np.clip((pk / pb) ** 0.35, 0.6, 2.2))
        self.taste_weight[self.outside] *= 1.25

    def set_algo(self, algo="base"):
        self.algo = algo

    def sample_anchors(self, plan):
        """Factor G1: Anchor-First Bidirectional Scene Planning.
        Selects a high-synergy (garment, pose/setting) anchor pair to place in <given> ... </given> after her block."""
        pool = self.anchor_pairs.get((plan["cast"], plan["rating"]))
        if not pool or self.rng.random() > 0.65:
            return []
        rec = collections.Counter(t for P in self.recent_tags for t in P)
        sub = self.rng.sample(pool, min(24, len(pool)))
        weights = [1.0 / (1.0 + rec[w] + rec[s]) for w, s in sub]
        tot = sum(weights)
        r = self.rng.random() * tot
        acc = 0.0
        for (w, s), wt in zip(sub, weights):
            acc += wt
            if acc >= r:
                return [w, s]
        return list(sub[0])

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

    def _can_inject_must(self, t, plan, mask, ban_set):
        if not t or t in ban_set or t.startswith("<"):
            return False
        if t in self.ix:
            k = self.ix[t]
            if k == self.ix["<eos>"] or self._is_defect(t) or self.disliked(t):
                return False
            if self.never[k] and not self.named[k]:
                return False
            if plan["cast"] == "solo" and self.outside_other[k]:
                return False
            if plan["stage"] is not None and plan["stage"] < 2 and self.cum[k]:
                return False
            return True
        if self._is_defect(t) or self.disliked(t):
            return False
        if plan["cast"] == "solo" and ("another" in t or "other's" in t or "partner" in t):
            return False
        if plan["stage"] is not None and plan["stage"] < 2 and bool(CUM.search(t)) and t != "cum on penis":
            return False
        return True

    def write(self, plan, must=(), ban=(), boost=None):
        """must: tags every prompt carries, each put in at its own step (where the model would write it), so the
        tags after it are written knowing it; one the model never saw is kept in the prompt as written. ban: tags
        never chosen. boost: {tag: logit bias}, a softer push."""
        torch = self.torch
        ban_set = set(ban)
        head = ["<bos>", f"<cast={plan['cast']}>", f"<rating={plan['rating']}>",
                "<stage=none>" if plan["stage"] is None else f"<stage={plan['stage']}>", len_token(plan["length"])]
        base = BASE[plan["cast"]]
        sc = scene.Scene.of(base)
        if plan["rating"] == "nsfw":
            sc.cap["wardrobe"] = NSFW_WARDROBE * max(sc.g + sc.o, 1)
        chosen, unknown = [], []
        for t in plan["her"]:
            if t in ban_set or self._is_defect(t) or self.disliked(t):
                continue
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
        rec_counts = collections.Counter()
        if self.algo == "r8" and self.recent_tags:
            for P in self.recent_tags:
                rec_counts.update(P)
            for t_rec, c_rec in rec_counts.items():
                if t_rec in self.ix:
                    bias[self.ix[t_rec]] -= min(1.2, 0.30 * c_rec)
        refused, missing = set(), []
        n_out = 0
        n_pivots = 0
        pending = []
        for t in dict.fromkeys(must):
            if t in chosen or t in unknown:
                continue
            if self._can_inject_must(t, plan, mask, ban_set):
                pending.append(t)
            else:
                missing.append(t)
        soft_anchors = []
        if self.algo == "r8" and not pending and "<given>" in self.ix:
            soft_anchors = [t for t in self.sample_anchors(plan) if t not in chosen and t not in ban_set]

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
        if (pending or soft_anchors) and "<given>" in self.ix:
            # a model trained with <given> blocks (lm.py --given) is handed the required/anchor tags it knows in one
            # block after her, as in training; the rest is written around them
            block = []
            if pending:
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
            else:
                for t in soft_anchors:
                    if t in self.ix and not mask[self.ix[t]] and sc.fits(t):
                        sc.add(t)
                        block.append(t)
                        mask[self.ix[t]] = True
                        n_out += bool(self.outside[self.ix[t]])
            if block:
                chosen += block
                ids += [self.ix["<given>"]] + [self.ix[t] for t in block] + [self.ix["</given>"]]
        while len(chosen) < plan["length"] and len(ids) < CTX:
            with torch.no_grad():
                logits = self.net(torch.tensor([ids], device=self.dev))[0, -1].float().cpu().numpy()
            logits += bias
            if self.algo == "r8" and not self.novel:
                if n_out < 2:
                    logits[self.outside] += 1.35
                else:
                    logits[self.outside] = -np.inf
            elif self.novel:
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
                # Factor G2: Semantic Pivot Sampling within the same (rating, step, substep) slot
                if (
                    self.algo == "r8"
                    and tag != "<eos>"
                    and n_pivots < 2
                    and (plan["rating"], k) in self.slot_of
                    and self.rng.random() < 0.28
                ):
                    slot_key = self.slot_of[(plan["rating"], k)]
                    sibs = self.slot_members.get(slot_key)
                    if sibs is not None and len(sibs) > 2:
                        top_floor = logits[order[min(96, len(order) - 1)]]
                        valid_sibs = sibs[(~mask[sibs]) & (logits[sibs] >= top_floor)]
                        if len(valid_sibs) > 1:
                            sims = self.emb_norm[valid_sibs] @ self.emb_norm[k]
                            piv_mask = (sims >= 0.25) & (sims <= 0.72)
                            piv_cands = valid_sibs[piv_mask]
                            if len(piv_cands) > 0:
                                w_piv = (p[piv_cands] ** 0.65) * self.taste_weight[piv_cands]
                                w_sum = w_piv.sum()
                                if w_sum > 0:
                                    k_piv = int(piv_cands[min(
                                        int(np.searchsorted(np.cumsum(w_piv / w_sum), self.rng.random())),
                                        len(piv_cands) - 1,
                                    )])
                                    t_piv = self.vocab[k_piv]
                                    if sc.fits(t_piv):
                                        k, tag = k_piv, t_piv
                                        n_pivots += 1
                                        break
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
        if self.algo == "r8":
            her_set = set(plan["her"])
            self.recent_tags.append([t for t in chosen if t not in her_set])
        self.last = {"plan": plan, "refused": sorted(refused), "missing": missing, "pivots": n_pivots,
                     "anchors": soft_anchors}
        return base + unknown + chosen

    def one(self, cast=None, rating=None, must=(), ban=(), boost=None):
        return self.write(self.plan(cast, rating, must), must, ban, boost)

    def close(self):
        self.net = None
        self.emb_norm = None
        self.slot_members = {}
        gc.collect()
        if getattr(self, "torch", None) is not None and self.torch.cuda.is_available():
            self.torch.cuda.empty_cache()
            self.torch.cuda.ipc_collect()


def sample(args):
    g = Gen(random.Random(args.seed))
    try:
        if getattr(args, "algo", None):
            g.set_algo(args.algo)
        for _ in range(args.n):
            T_ = g.one(args.cast)
            p = g.last["plan"]
            print(f"[{p['cast']} {p['rating']} stage {p['stage']} len {p['length']}] {', '.join(T_)}\n"
                  f"   refused: {g.last['refused'][:8]}\n")
    finally:
        g.close()


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["sample"])
    ap.add_argument("--n", type=int, default=8)
    ap.add_argument("--cast", default=None)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--algo", default="base", choices=["base", "r8"])
    a = ap.parse_args()
    sample(a)
