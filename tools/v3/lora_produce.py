"""The production generator since 2026-11-03: r9's `lora_keep` arm. A Danbooru base model with three LoRA heads
mixed (TS 0.3, Keep 0.7, Fail -0.6), the failure/preference critic pushing each step (0.8) and choosing among 8
drafts. r10 (user's sorting 2026-11-03, near-copies of the user's own lines not counted as wanted): kept 33.8% of its
pictures against r6_argon's 23.8% on the same slots (+10.0 pt, p<.0001), trash 2.8% against 1.7% (n.s.).

`produce.py` is the command line (the app's v3 tab runs it); `--gen base` there is the r6_argon producer.
"""
import json
import math
import os
import random
import sys

import numpy as np
import torch

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.join(TOOLS, "multicast"), os.path.join(TOOLS, "autoloop")]

from finalize import finalize  # noqa: E402
from tag_policy import is_defect, is_disliked  # noqa: E402
from v3 import scene  # noqa: E402
from v3.failure_ml import MODEL_PATH as CRITIC_PATH, FailurePreferenceCritic  # noqa: E402
from v3.gen import BASE as GEN_BASE, CUM, NSFW_WARDROBE  # noqa: E402
from v3.lora_lm import CTX, SUITE_DIR, MultiLoRAGPT, len_token  # noqa: E402
from v3.risk import PairRisk, Risk  # noqa: E402


class MultiLoRAArmProducer:
    """Production candidate generator for Multi-LoRA arms with real-time marginal collision penalty
    and ML candidate selection."""
    def __init__(self, rng, w_ts, w_keep, w_fail, w_ml_step, use_ml_selector, novel_bonus=0.0, device="cuda"):
        self.rng = rng
        self.dev = device
        self.w_ts = w_ts
        self.w_keep = w_keep
        self.w_fail = w_fail
        self.w_ml_step = w_ml_step
        self.use_ml_selector = use_ml_selector
        self.novel_bonus = novel_bonus

        data = json.load(open(os.path.join(SUITE_DIR, "corpus.json"), encoding="utf-8"))
        self.vocab = data["vocab"]
        self.comp_meta = data["comp_meta"]
        self.corpus = data["corpus"]
        self.ix = {t: i for i, t in enumerate(self.vocab)}

        st = torch.load(os.path.join(SUITE_DIR, "best.pt"), map_location=self.dev, weights_only=False)
        self.net = MultiLoRAGPT(len(self.vocab), self.comp_meta).to(self.dev)
        self.net.load_state_dict(st["model"])
        self.net.eval()
        self.net.set_lora_weights(ts=self.w_ts, keep=self.w_keep, fail=self.w_fail)
        self.net.freeze_for_generation()        # it never trains: the embedding matrix built once

        self.critic = FailurePreferenceCritic(CRITIC_PATH)
        self.critic_map = self.critic.map_to_target_vocab(self.vocab)

        self.by_cast = {"solo": [], "pair": []}
        for L in self.corpus:
            if L["split"] in ("ts", "keep"):
                self.by_cast[L["cast"]].append(L)

        self.mine_tags = {t for L in self.corpus if L["split"] in ("ts", "keep") for t in L["tags"]}

        from finalize import program
        from genders import danbooru_dict
        cat, _ = danbooru_dict()
        banned = set()
        for p in program():
            if p["tree"].get("do") == "drop" and p["site"][0] == p["site"][1]:
                banned |= set(p["tree"]["tags"])

        self.never_mask = np.array([
            t.startswith("<") or cat.get(t.replace(" ", "_"), cat.get(t)) in (3, 4)
            or "(cosplay)" in t or is_defect(t) or is_disliked(t) or t in banned
            for t in self.vocab
        ])
        self.never_mask[self.ix["<eos>"]] = False
        self.outside_mask = np.array([not t.startswith("<") and t not in self.mine_tags for t in self.vocab])
        self.outside_other = self.outside_mask & np.array([bool("another" in t or "other's" in t or "partner" in t) for t in self.vocab])
        self.cum_mask = np.array([bool(CUM.search(t)) and t != "cum on penis" for t in self.vocab])

        self.leg_risk = Risk()
        self.leg_pair_risk = PairRisk()
        self.short = []

    def one(self, cast, must=(), ban=(), boost=None, n_cand=8):
        """must / ban / boost as in Producer.one (the app's v3 tab): required tags go in with her, before the model
        writes; banned ones are never chosen; boost is {tag: logit bias}. A draft the finishing rules took a required
        tag out of, or put a banned one into, loses to any draft that keeps them. Without them the draws are r9/r10's."""
        pool = self.by_cast[cast]
        if must:
            # the template from the lines that already write the most of the required tags, as Gen.plan
            have = [len(set(must) & set(L["tags"])) for L in pool]
            if max(have):
                pool = [L for L, n in zip(pool, have) if n == max(have)]
        bias = np.zeros(len(self.vocab), np.float32)
        for t, b in (boost or {}).items():
            if t in self.ix:
                bias[self.ix[t]] = b
        drafts = []
        for _ in range(n_cand):
            L = self.rng.choice(pool)
            her_tags = [t for t, s in zip(L["tags"], L["steps"]) if s == 0 and not is_disliked(t)]
            head = ["<bos>", f"<cast={cast}>", f"<rating={L['rating']}>",
                    "<stage=none>" if L["stage"] is None else f"<stage={L['stage']}>", len_token(len(L["tags"]))]
            base = GEN_BASE[cast]
            sc = scene.Scene.of(base)
            if L["rating"] == "nsfw":
                sc.cap["wardrobe"] = NSFW_WARDROBE * max(sc.g + sc.o, 1)

            chosen, unknown = [], []
            for t in her_tags:
                sc.add(t)
                (chosen if t in self.ix else unknown).append(t)
            for t in dict.fromkeys(must):
                if t not in chosen and t not in unknown and sc.fits(t):     # the bodies cannot: reported in short
                    sc.add(t)
                    (chosen if t in self.ix else unknown).append(t)

            ids = [self.ix[t] for t in head + chosen]
            mask = self.never_mask.copy()
            if L["stage"] is not None and L["stage"] < 2:
                mask |= self.cum_mask
            for t in chosen:
                mask[self.ix[t]] = True
            if cast == "solo":
                mask |= self.outside_other
            for t in ban:
                if t in self.ix:
                    mask[self.ix[t]] = True

            n_out = 0
            while len(chosen) < len(L["tags"]) and len(ids) < CTX:
                with torch.no_grad():
                    logits = self.net(torch.tensor([ids], device=self.dev))[0, -1].float().cpu().numpy()

                if self.w_ml_step > 0.0:
                    d_tr, d_kp = self.critic.marginal_step_delta(chosen, self.critic_map, is_pair=(cast == "pair"))
                    logits = logits - self.w_ml_step * np.maximum(d_tr, 0.0) + 0.15 * self.w_ml_step * np.maximum(d_kp, 0.0)

                if n_out < 2 and self.novel_bonus > 0.0:
                    logits[self.outside_mask] += self.novel_bonus
                elif n_out >= 2:
                    logits[self.outside_mask] = -np.inf
                if boost:
                    logits = logits + bias

                logits[mask] = -np.inf
                for _ in range(48):
                    p = np.exp(logits - logits.max())
                    p /= p.sum()
                    order = np.argsort(-p)
                    keep_k = order[: max(1, int(np.searchsorted(np.cumsum(p[order]), 0.95)) + 1)]
                    q = p[keep_k] / p[keep_k].sum()
                    k = int(keep_k[min(int(np.searchsorted(np.cumsum(q), self.rng.random() * q.sum())), len(keep_k) - 1)])
                    tag = self.vocab[k]
                    if tag == "<eos>" or sc.fits(tag):
                        break
                    logits[k] = -np.inf
                else:
                    break

                if tag == "<eos>":
                    break
                sc.add(tag)
                chosen.append(tag)
                mask[k] = True
                ids.append(k)
                n_out += bool(self.outside_mask[k])

            raw_T = base + unknown + chosen
            fin_T = finalize(raw_T)
            drafts.append((raw_T, fin_T))

        if must or ban:
            def kept(T):
                S = set(T)
                return sum(t in S for t in must) - sum(t in S for t in ban)
            top = max(kept(T) for _, T in drafts)
            self.short = [t for t in must if not any(t in T for _, T in drafts if kept(T) == top)]
            drafts = [d for d in drafts if kept(d[1]) == top]
        else:
            self.short = []
        if self.use_ml_selector:
            def sel_score(d):
                _, fin_T = d
                cs = self.critic.score(fin_T)
                return cs["logit_keep"] - 1.4 * cs["logit_trash"] - 0.6 * math.log(max(cs["fail"], 1e-4))
            return max(drafts, key=sel_score)[1]
        else:
            def leg_score(d):
                _, fin_T = d
                r = self.leg_risk.score(fin_T)
                tr = self.leg_pair_risk.score(fin_T) if cast == "pair" else r["trash"]
                return math.log(max((1 - r["fail"]) * (1 - tr), 1e-6))
            return max(drafts, key=leg_score)[1]

    def save(self):
        """Nothing to keep between runs: unlike Producer it prices no long-run mix (as r9/r10 measured it)."""


def production(rng=None, device="cpu"):
    """The production generator: r9/r10's `lora_keep` arm, on the CPU (planning must not hold video memory while
    ComfyUI draws)."""
    return MultiLoRAArmProducer(rng or random.Random(), w_ts=0.3, w_keep=0.7, w_fail=0.6, w_ml_step=0.8,
                                use_ml_selector=True, novel_bonus=1.4, device=device)
