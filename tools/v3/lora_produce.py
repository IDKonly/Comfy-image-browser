"""The production generator since 2026-11-03: r9's `lora_keep` arm. A Danbooru base model with three LoRA heads
mixed (TS 0.3, Keep 0.7, Fail -0.6), the failure/preference critic pushing each step (0.8) and choosing among 8
drafts. r10 (user's sorting 2026-11-03, near-copies of the user's own lines not counted as wanted): kept 33.8% of its
pictures against r6_argon's 23.8% on the same slots (+10.0 pt, p<.0001), trash 2.8% against 1.7% (n.s.).

`produce.py` is the command line (the app's v3 tab runs it); `--gen base` there is the r6_argon producer.
"""
import collections
import gc
import json
import math
import os
import random
import re
import sys

import numpy as np
import torch

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from body import repair as body_repair  # noqa: E402
from finalize import finalize  # noqa: E402
from tag_policy import clean as clean_defects, is_defect  # noqa: E402
from v3 import scene  # noqa: E402
from v3.evalround import her  # noqa: E402
from v3.failure_ml import MODEL_PATH as CRITIC_PATH, FailurePreferenceCritic  # noqa: E402
from v3.gen import BASE as GEN_BASE, CUM, NSFW_WARDROBE  # noqa: E402
from v3.lm import GIVEN, SPECIAL, refine_facets  # noqa: E402
from v3.lora_lm import CTX, SUITE_DIR, MultiLoRAGPT, len_token  # noqa: E402
from v3.r10_round import CAST_TAGS, Near  # noqa: E402
from v3.risk import PairRisk, Risk  # noqa: E402
from v3.store import (  # noqa: E402
    DATA,
    _active_data_dir,
    resolve_active_suite_dir,
    resolve_kb_read_path,
    vocab_hash_of,
)

POLICY_PATH = os.path.join(SUITE_DIR, "policy.json")
STATE_PATH = os.path.join(DATA, "lora_produce_state.json")
CUDA_FALLBACK_DEVICE_LABEL = "cpu (CUDA driver fallback)"


def default_policy():
    return {
        "exploit": {"w_ts": 0.3, "w_keep": 0.7, "w_fail": 0.6, "w_ml_step": 0.8, "novel_bonus": 1.4},
        "explore_arms": {
            "explore_ts": {"w_ts": 0.7, "w_keep": 0.3, "w_fail": 0.6, "w_ml_step": 0.8, "novel_bonus": 1.8},
            "explore_novel": {"w_ts": 0.4, "w_keep": 0.6, "w_fail": 0.6, "w_ml_step": 0.8, "novel_bonus": 2.4},
        },
        "arm_stats": {
            "exploit": {"n": 0, "k": 0},
            "explore_ts": {"n": 0, "k": 0},
            "explore_novel": {"n": 0, "k": 0},
        },
    }


def suite_mode(suite_dir):
    """Return `active_meta.json`'s `mode` (`'base'`, `'personalized'`, or `None` for legacy suites)."""
    if not suite_dir:
        return None
    meta_path = os.path.join(suite_dir, "active_meta.json")
    if not os.path.isfile(meta_path):
        return None
    try:
        with open(meta_path, encoding="utf-8") as fh:
            meta = json.load(fh)
        mode = meta.get("mode") if isinstance(meta, dict) else None
        return mode if isinstance(mode, str) and mode.strip() else None
    except Exception:
        return None


def is_base_suite(suite_dir):
    """Return True when `suite_dir/active_meta.json` declares Taste-Free Base Mode (`mode == 'base'`)."""
    return suite_mode(suite_dir) == "base"


def load_policy(suite_dir=SUITE_DIR):
    """Load explore/exploit weights and arm stats from `policy.json`, falling back to measured defaults.
    Explicit `explore_arms` / `arm_stats` objects (including `{}` in Base Mode) replace defaults."""
    base = default_policy()
    p = os.path.join(suite_dir, "policy.json")
    if not os.path.exists(p):
        return base
    try:
        with open(p, encoding="utf-8") as f:
            raw = json.load(f)
        if isinstance(raw.get("exploit"), dict):
            base["exploit"].update(raw["exploit"])
        if isinstance(raw.get("explore_arms"), dict):
            base["explore_arms"] = {
                k: {**base["exploit"], **v}
                for k, v in raw["explore_arms"].items()
                if isinstance(v, dict)
            }
        if isinstance(raw.get("arm_stats"), dict):
            base["arm_stats"] = {
                k: dict(v)
                for k, v in raw["arm_stats"].items()
                if isinstance(v, dict)
            }
    except Exception as exc:
        print(f"! load_policy failed ({p}), using defaults: {exc}", file=sys.stderr, flush=True)
    return base


def _resolve_device_and_qwen(device, use_qwen_reranker, use_ml_selector, reranker_path):
    """Resolve `device="auto"` and `use_qwen_reranker="auto"` with a single ComfyUI busy check."""
    if device == "auto":
        cuda_ok = torch.cuda.is_available()
        busy = False
        if cuda_ok:
            try:
                from v3.qwen_reranker import comfy_is_busy
                busy = comfy_is_busy()
            except Exception as exc:
                print(f"! comfy_is_busy check failed: {exc}", file=sys.stderr, flush=True)
                busy = False
        if cuda_ok and not busy:
            device = "cuda"
        else:
            device = "cpu"
            if use_qwen_reranker == "auto":
                use_qwen_reranker = "off"
    elif device == "cpu" and use_qwen_reranker == "auto":
        use_qwen_reranker = "off"

    qwen_reranker = None
    if use_ml_selector and use_qwen_reranker in ("auto", "on"):
        try:
            from v3.qwen_reranker import (
                QWEN_TOKENIZER,
                QWEN_WEIGHTS,
                RERANKER_PATH,
                QwenReranker,
                comfy_is_busy,
            )
            rp = reranker_path or resolve_kb_read_path("qwen_reranker.pt", fallback_path=RERANKER_PATH)
            ready = (
                torch.cuda.is_available()
                and os.path.exists(QWEN_WEIGHTS)
                and os.path.isdir(QWEN_TOKENIZER)
                and bool(rp)
                and os.path.exists(rp)
            )
            should = ready if use_qwen_reranker == "on" else (ready and not comfy_is_busy())
            if should:
                qwen_reranker = QwenReranker(path=rp, device="cuda")
        except Exception as exc:
            print(f"! Qwen3 reranker disabled (fallback to CPU critic): {exc}", file=sys.stderr, flush=True)
            qwen_reranker = None
    return device, qwen_reranker


class MultiLoRAArmProducer:
    """Production candidate generator for Multi-LoRA arms with real-time marginal collision penalty,
    character locking, near-copy / batch diversity control, Explore-Exploit arms, and ML candidate selection."""
    def __init__(self, rng, w_ts, w_keep, w_fail, w_ml_step, use_ml_selector, novel_bonus=0.0, device="cuda",
                 suite_dir=SUITE_DIR, critic_path=CRITIC_PATH, state_path=None, policy=None,
                 reranker_path=None, use_qwen_reranker="off"):
        self.rng = rng
        self.suite_mode = suite_mode(suite_dir)
        self.is_base_mode = self.suite_mode == "base"
        self.use_legacy_auto_rules = self.suite_mode not in ("base", "personalized")
        requested_device = device
        eff_qwen_req = "off" if self.is_base_mode else use_qwen_reranker
        self.cuda_fallback_reason = None
        try:
            resolved_dev, resolved_qwen = _resolve_device_and_qwen(
                device, eff_qwen_req, use_ml_selector, None if self.is_base_mode else reranker_path
            )
        except (RuntimeError, AssertionError) as exc:
            if requested_device != "auto":
                raise
            print(f"! CUDA device probe failed ({exc}); falling back to cpu", file=sys.stderr, flush=True)
            resolved_dev, resolved_qwen = "cpu", None
            self.cuda_fallback_reason = str(exc) or type(exc).__name__
        self.dev = resolved_dev
        self.device_label = CUDA_FALLBACK_DEVICE_LABEL if self.cuda_fallback_reason else str(self.dev)
        self.w_ts = w_ts
        self.w_keep = w_keep
        self.w_fail = w_fail
        self.w_ml_step = 0.0 if self.is_base_mode else w_ml_step
        self.use_ml_selector = use_ml_selector
        self.novel_bonus = novel_bonus
        self.suite_dir = suite_dir
        self.state_path = state_path
        self.policy = policy or default_policy()
        self.policy["exploit"] = {
            "w_ts": self.w_ts,
            "w_keep": self.w_keep,
            "w_fail": self.w_fail,
            "w_ml_step": self.w_ml_step,
            "novel_bonus": self.novel_bonus,
        }
        self.qwen_reranker = None if self.is_base_mode else resolved_qwen

        with open(os.path.join(suite_dir, "corpus.json"), encoding="utf-8") as f:
            data = json.load(f)
        self.vocab = data["vocab"]
        self.vocab_set = set(self.vocab)
        self.comp_meta = data["comp_meta"]
        self.corpus = data["corpus"]
        self.ix = {t: i for i, t in enumerate(self.vocab)}
        self._eos_id = self.ix["<eos>"]
        self._pad_id = self.ix["<pad>"]

        should_load_critic = (
            not self.is_base_mode
            and bool(critic_path)
            and (os.path.exists(critic_path) or float(self.w_ml_step) > 0.0)
        )
        if should_load_critic:
            self.critic = FailurePreferenceCritic(critic_path)
            self.critic_map = self.critic.map_to_target_vocab(self.vocab)
        else:
            self.critic = None
            self.critic_map = None
            self.w_ml_step = 0.0
            self.policy["exploit"]["w_ml_step"] = 0.0
        self._frozen_cache = {}
        try:
            self._load_net_and_step_tables(suite_dir, self.dev)
        except (RuntimeError, AssertionError) as exc:
            if requested_device != "auto" or self.dev == "cpu":
                raise
            print(f"! CUDA model init failed ({exc}); clearing CUDA state and retrying on cpu", file=sys.stderr, flush=True)
            if self.qwen_reranker is not None:
                try:
                    self.qwen_reranker.close()
                except Exception:
                    pass
                self.qwen_reranker = None
            self.net = None
            gc.collect()
            try:
                if torch.cuda.is_available():
                    torch.cuda.empty_cache()
                    torch.cuda.ipc_collect()
            except Exception:
                pass
            self.dev = "cpu"
            self.cuda_fallback_reason = str(exc) or type(exc).__name__
            self.device_label = CUDA_FALLBACK_DEVICE_LABEL
            self._load_net_and_step_tables(suite_dir, "cpu")

        user_by_cast = {"solo": [], "pair": []}
        base_plan_by_cast = {"solo": [], "pair": []}
        for L in self.corpus:
            cast_key = L.get("cast")
            if cast_key not in user_by_cast:
                continue
            sp = L.get("split")
            if sp in ("ts", "keep"):
                user_by_cast[cast_key].append(L)
            elif sp in ("danbooru_plan", "danbooru"):
                base_plan_by_cast[cast_key].append(L)

        self.by_cast = {}
        for cast_key in ("solo", "pair"):
            if len(user_by_cast[cast_key]) >= 8:
                self.by_cast[cast_key] = user_by_cast[cast_key]
            elif user_by_cast[cast_key] and base_plan_by_cast[cast_key]:
                self.by_cast[cast_key] = user_by_cast[cast_key] + base_plan_by_cast[cast_key]
            else:
                self.by_cast[cast_key] = user_by_cast[cast_key] or base_plan_by_cast[cast_key]

        self.mine_tags = {t for L in self.corpus if L["split"] in ("ts", "keep") for t in L["tags"]}
        self.near = Near([(L["cast"], L["tags"]) for L in self.corpus if L["split"] in ("ts", "keep")])

        from genders import danbooru_dict
        from treegen import Facets, step_of
        cat, _ = danbooru_dict()
        self._tag_cat = cat
        banned = set()
        if self.use_legacy_auto_rules:
            from finalize import program
            for p in program():
                if p["tree"].get("do") == "drop" and p["site"][0] == p["site"][1]:
                    banned |= set(p["tree"]["tags"])

        fac = Facets(self.vocab[len(SPECIAL) + len(GIVEN):])
        refine_facets(fac)
        eye_color_rx = re.compile(
            r"\b(?:aqua|amber|black|blue|brown|crimson|gold|golden|green|grey|gray|hazel|"
            r"orange|pink|purple|red|silver|turquoise|violet|white|yellow|multicolored|gradient)\s+eyes\b"
            r"|\bheterochromia\b|\bmismatched\s+eyes\b"
        )
        self.her_mask = np.array([
            (not t.startswith("<")) and (
                cat.get(t.replace(" ", "_"), cat.get(t)) in (3, 4)
                or step_of("sfw", fac(t)) == 0
                or step_of("nsfw", fac(t)) == 0
                or bool(eye_color_rx.search(t))
            )
            for t in self.vocab
        ], dtype=bool)
        self.her_mask[self._eos_id] = False

        self.never_mask = np.array([
            t.startswith("<") or cat.get(t.replace(" ", "_"), cat.get(t)) in (3, 4)
            or "(cosplay)" in t or is_defect(t) or t in banned
            for t in self.vocab
        ], dtype=bool)
        self.never_mask[self._eos_id] = False
        if len(self.mine_tags) >= 100:
            self.outside_mask = np.array([not t.startswith("<") and t not in self.mine_tags for t in self.vocab], dtype=bool)
            self.outside_other = self.outside_mask & np.array([bool("another" in t or "other's" in t or "partner" in t) for t in self.vocab], dtype=bool)
        else:
            self.outside_mask = np.zeros(len(self.vocab), dtype=bool)
            self.outside_other = np.array([
                not t.startswith("<") and ("another" in t or "other's" in t or "partner" in t)
                for t in self.vocab
            ], dtype=bool)
        self.cum_mask = np.array([bool(CUM.search(t)) and t != "cum on penis" for t in self.vocab], dtype=bool)

        self._never_t = torch.from_numpy(self.never_mask).to(self.dev)
        self._her_t = torch.from_numpy(self.her_mask).to(self.dev)
        self._outside_t = torch.from_numpy(self.outside_mask).to(self.dev)
        self._outside_f = self._outside_t.float()
        self._outside_other_t = torch.from_numpy(self.outside_other).to(self.dev)
        self._cum_t = torch.from_numpy(self.cum_mask).to(self.dev)
        self._pool_cache = {}

        self.leg_risk = None if self.is_base_mode else Risk()
        self.leg_pair_risk = None if self.is_base_mode else PairRisk()
        self.short = []
        self.last_meta = {}

        saved = {}
        if state_path and os.path.exists(state_path):
            try:
                with open(state_path, encoding="utf-8") as f:
                    saved = json.load(f)
            except Exception as exc:
                print(f"! failed to load producer state ({state_path}): {exc}", file=sys.stderr, flush=True)
                saved = {}
        self.recent_her = collections.deque(saved.get("recent_her", []), maxlen=25)
        self.recent_scenes = collections.deque(
            [frozenset(s) for s in saved.get("recent_scenes", [])], maxlen=40
        )

    def _load_net_and_step_tables(self, suite_dir, target_dev):
        self._net_dtype = (
            torch.bfloat16
            if (str(target_dev).startswith("cuda") and torch.cuda.is_bf16_supported())
            else torch.float32
        )
        # Load checkpoint on CPU first to halve peak VRAM on GPU and keep device transfer
        # errors consolidated at `MultiLoRAGPT.to(device=target_dev)` (including CPU-only torch).
        st = torch.load(os.path.join(suite_dir, "best.pt"), map_location="cpu", weights_only=False)
        model_cfg = st.get("model_cfg") if isinstance(st, dict) else None
        net_kwargs = {}
        if isinstance(model_cfg, dict):
            for k in ("dim", "layers", "heads", "r"):
                if k in model_cfg and model_cfg[k] is not None:
                    net_kwargs[k] = int(model_cfg[k])
        self.net = MultiLoRAGPT(len(self.vocab), self.comp_meta, **net_kwargs).to(device=target_dev, dtype=self._net_dtype)
        self.net.load_state_dict(st["model"])
        self.net.eval()
        self._frozen_cache = {}
        self._apply_weights(self.w_ts, self.w_keep, self.w_fail, self.w_ml_step, self.novel_bonus)
        self.step_tables = (
            self.critic.build_step_tables(self.vocab, device=target_dev)
            if self.critic is not None
            else None
        )

    def _apply_weights(self, w_ts, w_keep, w_fail, w_ml_step, novel_bonus):
        self.w_ts = float(w_ts)
        self.w_keep = float(w_keep)
        self.w_fail = float(w_fail)
        self.w_ml_step = float(w_ml_step)
        self.novel_bonus = float(novel_bonus)
        key = (round(self.w_ts, 4), round(self.w_keep, 4), round(self.w_fail, 4))
        self.net.set_lora_weights(ts=self.w_ts, keep=self.w_keep, fail=self.w_fail)
        if key in self._frozen_cache:
            self.net.frozen, self.net._gen_cache = self._frozen_cache[key]
        else:
            self.net.freeze_for_generation()
            self._frozen_cache[key] = (self.net.frozen, self.net._gen_cache)

    def pick_arm(self, explore_rate):
        explore_arms = self.policy.get("explore_arms") or {}
        if explore_rate <= 0.0 or not explore_arms or self.rng.random() >= explore_rate:
            return "exploit"
        stats = self.policy.get("arm_stats") or {}
        best_arm = None
        best_draw = -1.0
        for arm_name in explore_arms:
            st = stats.get(arm_name, {})
            n = max(int(st.get("n", 0)), 0)
            k = min(max(int(st.get("k", 0)), 0), n)
            draw = self.rng.betavariate(k + 1, (n - k) + 1)
            if draw > best_draw:
                best_draw = draw
                best_arm = arm_name
        return best_arm or "exploit"

    def _apply_arm(self, arm_name):
        if arm_name == "exploit":
            cfg = self.policy["exploit"]
        else:
            cfg = self.policy.get("explore_arms", {}).get(arm_name, self.policy["exploit"])
        self._apply_weights(
            cfg.get("w_ts", self.w_ts),
            cfg.get("w_keep", self.w_keep),
            cfg.get("w_fail", self.w_fail),
            cfg.get("w_ml_step", self.w_ml_step),
            cfg.get("novel_bonus", self.novel_bonus),
        )

    def _pool_for(self, cast, must):
        key = (cast, tuple(must))
        cached = self._pool_cache.get(key)
        if cached is not None:
            return cached
        pool = self.by_cast[cast]
        if must:
            must_set = set(must)
            have = [len(must_set & set(L["tags"])) for L in pool]
            mx = max(have)
            if mx:
                pool = [L for L, n in zip(pool, have) if n == mx]
        self._pool_cache[key] = pool
        return pool

    def _sample_row_fast(self, probs_row, idx_row, sc, chosen_set, logits_tensor_row=None):
        """Sample a scene-compatible tag from top-K probs (or full-vocab fallback when tail > 5%)."""
        rejected = []
        tot = float(probs_row.sum())
        if tot >= 0.95:
            top_k = len(probs_row)
            chosen_k = None
            for _ in range(48):
                if tot <= 0.0 or not math.isfinite(tot):
                    break
                cs = np.cumsum(probs_row)
                keep_n = min(int(np.searchsorted(cs, 0.95 * tot)) + 1, top_k)
                q_tot = float(cs[keep_n - 1])
                if q_tot <= 0.0:
                    break
                pos = min(int(np.searchsorted(cs[:keep_n], self.rng.random() * q_tot)), keep_n - 1)
                k = int(idx_row[pos])
                tag = self.vocab[k]
                if tag == "<eos>" or (k not in chosen_set and sc.fits(tag)):
                    chosen_k = k
                    break
                rejected.append(k)
                tot -= float(probs_row[pos])
                probs_row[pos] = 0.0
            return chosen_k, rejected

        if logits_tensor_row is None:
            return None, rejected
        logits_np = logits_tensor_row.detach().cpu().numpy()
        chosen_k = None
        for _ in range(48):
            mx = logits_np.max()
            if not math.isfinite(mx):
                break
            p = np.exp(logits_np - mx)
            s = p.sum()
            if s <= 0.0 or not math.isfinite(s):
                break
            p /= s
            order = np.argsort(-p)
            keep_k = order[: max(1, int(np.searchsorted(np.cumsum(p[order]), 0.95)) + 1)]
            q = p[keep_k]
            q_sum = q.sum()
            if q_sum <= 0.0:
                break
            q /= q_sum
            k = int(keep_k[min(int(np.searchsorted(np.cumsum(q), self.rng.random() * q.sum())), len(keep_k) - 1)])
            tag = self.vocab[k]
            if tag == "<eos>" or sc.fits(tag):
                chosen_k = k
                break
            rejected.append(k)
            logits_np[k] = -np.inf
        return chosen_k, rejected

    def _can_inject_must(self, t, cast, early_stage, ban_set):
        if not t or t in ban_set or t.startswith("<"):
            return False
        if t in self.ix:
            k = self.ix[t]
            if k == self._eos_id or self.never_mask[k]:
                return False
            if cast == "solo" and self.outside_other[k]:
                return False
            if early_stage and self.cum_mask[k]:
                return False
            return True
        if is_defect(t):
            return False
        if cast == "solo" and ("another" in t or "other's" in t or "partner" in t):
            return False
        if early_stage and bool(CUM.search(t)) and t != "cum on penis":
            return False
        return True

    def _generate_drafts_batch(self, specs, bias_t=None, n_cand=8):
        """Generate `n_cand` drafts per spec in parallel using fused KV-cache and incremental critic steps.
        `specs`: list of `(cast, must, ban_set, ban_ids, must_ids, char_tags)` sharing current arm weights."""
        M = len(specs)
        B = M * n_cand
        if B == 0:
            return []

        V = len(self.vocab)
        dev = self.dev
        tbl = self.step_tables
        has_cid = tbl["has_cid"] if tbl is not None else None
        tox_adj = tbl["toxic_adj_target"] if tbl is not None else {}
        outside_np = self.outside_mask
        tag_cat = getattr(self, "_tag_cat", {})

        sc_list = []
        chosen_list = []
        chosen_sets = []
        unknown_list = []
        base_list = []
        her_list = []
        ids_list = []
        target_lens = []
        cast_idx_list = []
        n_out = [0] * B
        cur_len = [0] * B
        done = [False] * B

        mask_t = self._never_t.unsqueeze(0).expand(B, -1).clone()
        has_char = any(bool(sp[5]) for sp in specs)
        if has_char:
            char_rows = [si * n_cand + ci for si, sp in enumerate(specs) if sp[5] for ci in range(n_cand)]
            if char_rows:
                mask_t[char_rows] |= self._her_t

        solo_rows = [si * n_cand + ci for si, sp in enumerate(specs) if sp[0] == "solo" for ci in range(n_cand)]
        if solo_rows:
            mask_t[solo_rows] |= self._outside_other_t

        cum_rows = []
        mask_true_r, mask_true_c = [], []
        unmask_r, unmask_c = [], []
        init_r, init_tok = [], []

        for si, (cast, must, ban_set, ban_ids, must_ids, char_tags) in enumerate(specs):
            pool = self._pool_for(cast, [t for t in must if t not in ban_set])
            cast_flag = 1 if cast == "pair" else 0
            for ci in range(n_cand):
                b = si * n_cand + ci
                L = self.rng.choice(pool)
                if char_tags:
                    her_tags = [t for t in char_tags if t not in ban_set]
                else:
                    her_tags = [
                        t
                        for t, s in zip(L["tags"], L["steps"])
                        if s == 0
                        and not is_defect(t)
                        and t not in ban_set
                        and tag_cat.get(t, tag_cat.get(t.replace(" ", "_"))) not in (3, 4)
                    ]
                head = [
                    "<bos>", f"<cast={cast}>", f"<rating={L['rating']}>",
                    "<stage=none>" if L["stage"] is None else f"<stage={L['stage']}>",
                    len_token(len(L["tags"])),
                ]
                base = GEN_BASE[cast]
                sc = scene.Scene.of(base)
                if L["rating"] == "nsfw":
                    sc.cap["wardrobe"] = NSFW_WARDROBE * max(sc.g + sc.o, 1)

                chosen, unknown = [], []
                for t in her_tags:
                    sc.add(t)
                    (chosen if t in self.ix else unknown).append(t)
                early_stage = L["stage"] is not None and L["stage"] < 2
                for t in dict.fromkeys(must):
                    if t not in chosen and t not in unknown and self._can_inject_must(t, cast, early_stage, ban_set) and sc.fits(t):
                        sc.add(t)
                        (chosen if t in self.ix else unknown).append(t)

                chosen_ids = set()
                for t in chosen:
                    k = self.ix[t]
                    chosen_ids.add(k)
                    mask_true_r.append(b)
                    mask_true_c.append(k)
                    if has_cid is not None and has_cid[k]:
                        init_r.append(b)
                        init_tok.append(k)

                for bk in ban_ids:
                    mask_true_r.append(b)
                    mask_true_c.append(bk)

                if char_tags and must_ids:
                    for mk in must_ids:
                        if mk not in chosen_ids:
                            unmask_r.append(b)
                            unmask_c.append(mk)

                if early_stage:
                    cum_rows.append(b)

                ids = [self.ix[t] for t in head + chosen]
                tlen = max(len(L["tags"]), len(chosen) + 6)
                sc_list.append(sc)
                chosen_list.append(chosen)
                chosen_sets.append(chosen_ids)
                unknown_list.append(unknown)
                base_list.append(base)
                her_list.append(her_tags)
                ids_list.append(ids)
                target_lens.append(tlen)
                cast_idx_list.append(cast_flag)
                cur_len[b] = len(ids)
                done[b] = not (len(chosen) < tlen and len(ids) < CTX)

        if unmask_r:
            mask_t[
                torch.tensor(unmask_r, dtype=torch.long, device=dev),
                torch.tensor(unmask_c, dtype=torch.long, device=dev),
            ] = False
            mask_t |= self._never_t.unsqueeze(0)
            if solo_rows:
                mask_t[solo_rows] |= self._outside_other_t
        if cum_rows:
            mask_t[cum_rows] |= self._cum_t
        if mask_true_r:
            mask_t[
                torch.tensor(mask_true_r, dtype=torch.long, device=dev),
                torch.tensor(mask_true_c, dtype=torch.long, device=dev),
            ] = True

        sum_v_tr = None
        sum_v_kp = None
        c_cnt = None
        tox_bias = None
        if tbl is not None:
            dim = tbl["dim"]
            sum_v_tr = torch.zeros((B, dim), device=dev, dtype=torch.float32)
            sum_v_kp = torch.zeros((B, dim), device=dev, dtype=torch.float32)
            c_cnt = torch.zeros((B, 1), device=dev, dtype=torch.float32)
            if init_r:
                rt = torch.tensor(init_r, dtype=torch.long, device=dev)
                kt = torch.tensor(init_tok, dtype=torch.long, device=dev)
                sum_v_tr.index_add_(0, rt, tbl["v_mat_tr"][kt])
                sum_v_kp.index_add_(0, rt, tbl["v_mat_kp"][kt])
                c_cnt.index_add_(0, rt, torch.ones((len(init_r), 1), device=dev, dtype=torch.float32))
                tx_r, tx_c, tx_v = [], [], []
                for rb, kb in zip(init_r, init_tok):
                    for sib_ti, val in tox_adj.get(kb, ()):
                        tx_r.append(rb); tx_c.append(sib_ti); tx_v.append(val)
                if tx_r:
                    tox_bias = torch.zeros((B, V), device=dev, dtype=torch.float32)
                    tox_bias.index_put_(
                        (torch.tensor(tx_r, dtype=torch.long, device=dev),
                         torch.tensor(tx_c, dtype=torch.long, device=dev)),
                        torch.tensor(tx_v, dtype=torch.float32, device=dev),
                        accumulate=True,
                    )

        cast_idx_t = torch.tensor(cast_idx_list, dtype=torch.long, device=dev)

        if not all(done):
            P = min(CTX, max(len(seq) for seq in ids_list))
            x0 = torch.full((B, P), self._pad_id, dtype=torch.long, device=dev)
            pos0 = torch.zeros((B, P), dtype=torch.long, device=dev)
            valid_mask = torch.zeros((B, CTX), dtype=torch.bool, device=dev)
            for b, seq in enumerate(ids_list):
                seq_p = seq[:P]
                L_seq = len(seq_p)
                pad_n = P - L_seq
                x0[b, pad_n:] = torch.tensor(seq_p, dtype=torch.long, device=dev)
                pos0[b, pad_n:] = torch.arange(L_seq, dtype=torch.long, device=dev)
                valid_mask[b, pad_n:P] = True

            with torch.no_grad():
                logits, kv_state = self.net.prefill_kv(x0, pos0, valid_mask)
                top_k = min(256, V)
                outside_t = self._outside_t
                outside_f = self._outside_f
                active_orig = list(range(B))
                has_solo = any(c == 0 for c in cast_idx_list)
                has_pair = any(c == 1 for c in cast_idx_list)
                is_pair_row = (cast_idx_t == 1).unsqueeze(1)
                while True:
                    B_cur = len(active_orig)
                    if self.w_ml_step > 0.0 and tbl is not None:
                        d_tr = tbl["w_tr"][cast_idx_t]
                        if tox_bias is not None:
                            d_tr = d_tr + tox_bias
                        d_kp = tbl["w_kp"][cast_idx_t]
                        inv_c = 1.0 / c_cnt.clamp(min=1.0)
                        active_c = (c_cnt > 0.0).float()
                        mv_tr = (sum_v_tr * inv_c) * active_c
                        mv_kp = (sum_v_kp * inv_c) * active_c
                        if has_solo and has_pair:
                            d_tr_inter = torch.where(
                                is_pair_row, mv_tr @ tbl["v_tr_pair_T"], mv_tr @ tbl["v_tr_solo_T"]
                            )
                            d_kp_inter = torch.where(
                                is_pair_row, mv_kp @ tbl["v_kp_pair_T"], mv_kp @ tbl["v_kp_solo_T"]
                            )
                        elif has_pair:
                            d_tr_inter = mv_tr @ tbl["v_tr_pair_T"]
                            d_kp_inter = mv_kp @ tbl["v_kp_pair_T"]
                        else:
                            d_tr_inter = mv_tr @ tbl["v_tr_solo_T"]
                            d_kp_inter = mv_kp @ tbl["v_kp_solo_T"]
                        logits = (
                            logits
                            - self.w_ml_step * torch.clamp(d_tr + d_tr_inter, min=0.0)
                            + 0.15 * self.w_ml_step * torch.clamp(d_kp + d_kp_inter, min=0.0)
                        )

                    n_out_t = torch.tensor(n_out, dtype=torch.long, device=dev)
                    if self.novel_bonus > 0.0:
                        logits = logits + ((n_out_t < 2).float().unsqueeze(1) * self.novel_bonus) * outside_f
                    step_mask = mask_t | ((n_out_t >= 2).unsqueeze(1) & outside_t.unsqueeze(0))
                    if bias_t is not None:
                        logits = logits + bias_t
                    logits = logits.masked_fill(step_mask, float("-inf"))

                    lse = torch.logsumexp(logits, dim=-1, keepdim=True)
                    top_logits_t, top_idx_t = torch.topk(logits, k=top_k, dim=-1)
                    top_p_t = torch.exp(top_logits_t - lse)
                    top_p_np = top_p_t.cpu().numpy()
                    top_idx_np = top_idx_t.cpu().numpy()

                    next_tok = [self._pad_id] * B_cur
                    step_pos = [0] * B_cur
                    acc_r, acc_k = [], []
                    rej_r, rej_k = [], []

                    for b in range(B_cur):
                        if done[b]:
                            continue
                        ob = active_orig[b]
                        k, rejected = self._sample_row_fast(
                            top_p_np[b], top_idx_np[b], sc_list[ob], chosen_sets[ob],
                            logits_tensor_row=logits[b] if float(top_p_np[b].sum()) < 0.95 else None,
                        )
                        if rejected:
                            for rk in rejected:
                                rej_r.append(b)
                                rej_k.append(rk)
                        if k is None or k == self._eos_id:
                            done[b] = True
                            continue
                        tag = self.vocab[k]
                        sc_list[ob].add(tag)
                        chosen_list[ob].append(tag)
                        chosen_sets[ob].add(k)
                        n_out[b] += int(outside_np[k])
                        acc_r.append(b)
                        acc_k.append(k)
                        next_tok[b] = k
                        step_pos[b] = min(cur_len[b], CTX - 1)
                        cur_len[b] += 1
                        if len(chosen_list[ob]) >= target_lens[ob] or cur_len[b] >= CTX:
                            done[b] = True

                    alive = [b for b, d in enumerate(done) if not d]
                    if not alive or kv_state[2] >= CTX:
                        break

                    if rej_r:
                        mask_t[
                            torch.tensor(rej_r, dtype=torch.long, device=dev),
                            torch.tensor(rej_k, dtype=torch.long, device=dev),
                        ] = True
                    if acc_r:
                        rt = torch.tensor(acc_r, dtype=torch.long, device=dev)
                        kt = torch.tensor(acc_k, dtype=torch.long, device=dev)
                        mask_t[rt, kt] = True
                        cid_pairs = [(rb, kb) for rb, kb in zip(acc_r, acc_k) if has_cid is not None and has_cid[kb]]
                        if cid_pairs and tbl is not None:
                            crt = torch.tensor([x[0] for x in cid_pairs], dtype=torch.long, device=dev)
                            ckt = torch.tensor([x[1] for x in cid_pairs], dtype=torch.long, device=dev)
                            sum_v_tr.index_add_(0, crt, tbl["v_mat_tr"][ckt])
                            sum_v_kp.index_add_(0, crt, tbl["v_mat_kp"][ckt])
                            c_cnt.index_add_(0, crt, torch.ones((len(cid_pairs), 1), device=dev, dtype=torch.float32))
                            tx_r, tx_c, tx_v = [], [], []
                            for rb, kb in cid_pairs:
                                for sib_ti, val in tox_adj.get(kb, ()):
                                    tx_r.append(rb); tx_c.append(sib_ti); tx_v.append(val)
                            if tx_r:
                                if tox_bias is None:
                                    tox_bias = torch.zeros((B_cur, V), device=dev, dtype=torch.float32)
                                tox_bias.index_put_(
                                    (torch.tensor(tx_r, dtype=torch.long, device=dev),
                                     torch.tensor(tx_c, dtype=torch.long, device=dev)),
                                    torch.tensor(tx_v, dtype=torch.float32, device=dev),
                                    accumulate=True,
                                )

                    valid_mask[:, kv_state[2]] = True
                    if len(alive) <= B_cur // 2 and B_cur > 16:
                        keep_t = torch.tensor(alive, dtype=torch.long, device=dev)
                        k_cache, v_cache, cur_col = kv_state
                        kv_state = ([kc[keep_t] for kc in k_cache], [vc[keep_t] for vc in v_cache], cur_col)
                        valid_mask = valid_mask[keep_t]
                        mask_t = mask_t[keep_t]
                        if sum_v_tr is not None:
                            sum_v_tr = sum_v_tr[keep_t]
                            sum_v_kp = sum_v_kp[keep_t]
                            c_cnt = c_cnt[keep_t]
                        cast_idx_t = cast_idx_t[keep_t]
                        is_pair_row = is_pair_row[keep_t]
                        if tox_bias is not None:
                            tox_bias = tox_bias[keep_t]
                        active_orig = [active_orig[b] for b in alive]
                        n_out = [n_out[b] for b in alive]
                        cur_len = [cur_len[b] for b in alive]
                        cast_idx_list = [cast_idx_list[b] for b in alive]
                        next_tok = [next_tok[b] for b in alive]
                        step_pos = [step_pos[b] for b in alive]
                        done = [False] * len(alive)
                        has_solo = any(c == 0 for c in cast_idx_list)
                        has_pair = any(c == 1 for c in cast_idx_list)

                    next_tok_t = torch.tensor(next_tok, dtype=torch.long, device=dev).unsqueeze(1)
                    cur_pos_t = torch.tensor(step_pos, dtype=torch.long, device=dev).unsqueeze(1)
                    logits, kv_state = self.net.step_kv(next_tok_t, cur_pos_t, valid_mask, kv_state)

        drafts_by_prompt = [[] for _ in range(M)]
        for si, (_, _, _, _, _, char_tags) in enumerate(specs):
            for ci in range(n_cand):
                b = si * n_cand + ci
                raw_T = base_list[b] + unknown_list[b] + chosen_list[b]
                if getattr(self, "use_legacy_auto_rules", True):
                    fin_T = finalize(raw_T)
                else:
                    fin_T = clean_defects(body_repair(raw_T))
                if char_tags:
                    fin_set = set(fin_T)
                    missing_char = [t for t in her_list[b] if t not in fin_set]
                    if missing_char:
                        cast_pos = 0
                        while cast_pos < len(fin_T) and fin_T[cast_pos] in CAST_TAGS:
                            cast_pos += 1
                        fin_T = fin_T[:cast_pos] + missing_char + fin_T[cast_pos:]
                drafts_by_prompt[si].append((raw_T, fin_T))
        return drafts_by_prompt

    def _diversity_penalty(self, cast, fin_T, char_tags, char_set, anti_near, pre_near_j=None):
        scene_tags = frozenset(fin_T) - CAST_TAGS - char_set
        pen = 0.0
        if anti_near and len(scene_tags) >= 4:
            near_j = pre_near_j if pre_near_j is not None else self.near(cast, scene_tags)
            if near_j > 0.55:
                pen += 2.5 * (near_j - 0.55)
        if not char_tags:
            h = her(fin_T)
            if h and h in self.recent_her:
                pen += 0.9
        if self.recent_scenes and scene_tags:
            max_rec = max(
                len(scene_tags & s) / max(len(scene_tags | s), 1)
                for s in self.recent_scenes
            )
            if max_rec > 0.45:
                pen += 1.8 * (max_rec - 0.45)
        return pen

    def produce_batch(self, casts, must=(), ban=(), boost=None, character=(), n_cand=8,
                      explore=0.0, anti_near=True, chunk_size=None):
        """Yield `(chosen_T, meta, short)` for a sequence of `casts`, batching GPT decode, Critic scoring,
        Qwen3 reranking, and Near checks across `chunk_size` prompts while updating diversity windows sequentially."""
        if not casts:
            return
        normed_chars = []
        for raw_c in character:
            rc = raw_c.strip() if raw_c else ""
            if not rc:
                continue
            cn = rc.lower().replace("_", " ")
            normed_chars.append(cn if cn in self.ix else rc)
        char_tags = list(dict.fromkeys(normed_chars))
        char_set = set(char_tags)

        ban_set = set(ban)
        ban_ids = [self.ix[t] for t in ban if t in self.ix]
        must_ids = [self.ix[t] for t in must if t in self.ix and t not in ban_set]
        bias_t = None
        if boost:
            bias_np = np.zeros(len(self.vocab), np.float32)
            any_b = False
            for t, bval in boost.items():
                if t in self.ix:
                    bias_np[self.ix[t]] = bval
                    any_b = True
            if any_b:
                bias_t = torch.from_numpy(bias_np).to(self.dev)

        if chunk_size is None:
            chunk_size = 64 if str(self.dev).startswith("cuda") else 8
        chunk_size = max(1, int(chunk_size))

        for off in range(0, len(casts), chunk_size):
            ch_casts = casts[off:off + chunk_size]
            C = len(ch_casts)
            arms = [self.pick_arm(float(explore)) for _ in ch_casts]

            by_arm = collections.defaultdict(list)
            for ci, arm_name in enumerate(arms):
                by_arm[arm_name].append(ci)

            drafts_by_p = [None] * C
            arm_params = [None] * C
            for arm_name, idxs in by_arm.items():
                self._apply_arm(arm_name)
                params = (arm_name, self.w_ts, self.w_keep, self.w_fail, self.novel_bonus)
                specs = [(ch_casts[ci], must, ban_set, ban_ids, must_ids, char_tags) for ci in idxs]
                arm_drafts = self._generate_drafts_batch(specs, bias_t=bias_t, n_cand=n_cand)
                for ci, dr in zip(idxs, arm_drafts):
                    drafts_by_p[ci] = dr
                    arm_params[ci] = params

            surviving = []
            shorts = []
            ranges = []
            flat_fin = []
            flat_casts = []
            for ci in range(C):
                drafts = drafts_by_p[ci]
                if must or ban:
                    def kept(T):
                        S = set(T)
                        return sum(t in S for t in must) - sum(t in S for t in ban)
                    top = max(kept(T) for _, T in drafts)
                    short = [t for t in must if not any(t in T for _, T in drafts if kept(T) == top)]
                    drafts = [d for d in drafts if kept(d[1]) == top]
                else:
                    short = []
                start = len(flat_fin)
                for _, fin_T in drafts:
                    flat_fin.append(fin_T)
                    flat_casts.append(ch_casts[ci])
                surviving.append(drafts)
                shorts.append(short)
                ranges.append((start, len(flat_fin)))

            critic = getattr(self, "critic", None)
            c_scores = critic.score_batch(flat_fin) if (self.use_ml_selector and critic is not None) else None
            q_scores = (
                self.qwen_reranker.score_batch(flat_fin, batch_size=32)
                if (self.use_ml_selector and critic is not None and self.qwen_reranker is not None)
                else None
            )

            near_vals = [0.0] * len(flat_fin)
            if anti_near:
                by_cast_near = {"solo": ([], []), "pair": ([], [])}
                for fi, (fin_T, cast) in enumerate(zip(flat_fin, flat_casts)):
                    sc_tags = frozenset(fin_T) - CAST_TAGS - char_set
                    if len(sc_tags) >= 4:
                        by_cast_near[cast][0].append(fi)
                        by_cast_near[cast][1].append(sc_tags)
                for cast, (fidxs, sc_sets) in by_cast_near.items():
                    if sc_sets:
                        vals = self.near.max_jaccard_batch(cast, sc_sets)
                        for fi, jv in zip(fidxs, vals):
                            near_vals[fi] = jv

            for ci, cast in enumerate(ch_casts):
                drafts = surviving[ci]
                s0, s1 = ranges[ci]
                if self.use_ml_selector and c_scores is not None:
                    best_idx = 0
                    best_u = -1e18
                    for idx, (_, fin_T) in enumerate(drafts):
                        fi = s0 + idx
                        cs = c_scores[fi]
                        if q_scores is not None:
                            qs = q_scores[fi]
                            base_u = (
                                0.65 * qs["logit_keep"]
                                + 0.35 * cs["logit_keep"]
                                - 1.4 * cs["logit_trash"]
                                - 0.35 * qs["logit_trash"]
                                - 0.6 * math.log(max(cs["fail"], 1e-4))
                            )
                        else:
                            base_u = cs["logit_keep"] - 1.4 * cs["logit_trash"] - 0.6 * math.log(max(cs["fail"], 1e-4))
                        u = base_u - self._diversity_penalty(
                            cast, fin_T, char_tags, char_set, anti_near, pre_near_j=near_vals[fi]
                        )
                        if u > best_u:
                            best_u = u
                            best_idx = idx
                    chosen_T = drafts[best_idx][1]
                elif self.use_ml_selector or getattr(self, "is_base_mode", False) or getattr(self, "leg_risk", None) is None:
                    best_idx = 0
                    best_u = -1e18
                    for idx, (_, fin_T) in enumerate(drafts):
                        fi = s0 + idx
                        u = -self._diversity_penalty(
                            cast, fin_T, char_tags, char_set, anti_near, pre_near_j=near_vals[fi]
                        )
                        if u > best_u:
                            best_u = u
                            best_idx = idx
                    chosen_T = drafts[best_idx][1]
                else:
                    best_idx = 0
                    best_u = -1e18
                    for idx, (_, fin_T) in enumerate(drafts):
                        fi = s0 + idx
                        r = self.leg_risk.score(fin_T)
                        tr = self.leg_pair_risk.score(fin_T) if cast == "pair" else r["trash"]
                        u = math.log(max((1 - r["fail"]) * (1 - tr), 1e-6)) - self._diversity_penalty(
                            cast, fin_T, char_tags, char_set, anti_near, pre_near_j=near_vals[fi]
                        )
                        if u > best_u:
                            best_u = u
                            best_idx = idx
                    chosen_T = drafts[best_idx][1]

                scene_tags = frozenset(chosen_T) - CAST_TAGS - char_set
                if not char_tags:
                    h = her(chosen_T)
                    if h:
                        self.recent_her.append(h)
                if scene_tags:
                    self.recent_scenes.append(scene_tags)

                arm_name, w_ts, w_keep, w_fail, nov = arm_params[ci]
                meta = {
                    "arm": arm_name,
                    "w_ts": w_ts,
                    "w_keep": w_keep,
                    "w_fail": w_fail,
                    "novel_bonus": nov,
                    "character_lock": ", ".join(char_tags) if char_tags else None,
                    "qwen_reranker": self.qwen_reranker is not None,
                    "vocab_hash": vocab_hash_of(cast, chosen_T, self.vocab_set),
                }
                self.short = shorts[ci]
                self.last_meta = meta
                yield chosen_T, meta, shorts[ci]

    def one(self, cast, must=(), ban=(), boost=None, character=(), n_cand=8, explore=0.0, anti_near=True):
        """must / ban / boost / character as in Producer.one (the app's v3 tab):
        - `character`: fixed step-0 appearance/character prompt; prevents random her injection and masks step-0 tags.
        - `explore`: probability in [0, 1] of sampling an exploration arm via Thompson Sampling.
        - `anti_near`: penalize candidates too close (Jaccard >= 0.55) to existing corpus lines."""
        chosen_T, _, _ = next(
            self.produce_batch(
                [cast], must=must, ban=ban, boost=boost, character=character,
                n_cand=n_cand, explore=explore, anti_near=anti_near, chunk_size=1,
            )
        )
        return chosen_T

    def close(self):
        if getattr(self, "qwen_reranker", None) is not None:
            self.qwen_reranker.close()
            self.qwen_reranker = None
        if getattr(self, "_frozen_cache", None) is not None:
            self._frozen_cache.clear()
        self.step_tables = {}
        self.critic = None
        self.net = None
        self._never_t = None
        self._her_t = None
        self._outside_t = None
        self._outside_f = None
        self._outside_other_t = None
        self._cum_t = None
        gc.collect()
        if torch.cuda.is_available():
            torch.cuda.empty_cache()
            torch.cuda.ipc_collect()

    def save(self):
        """Persist short-term diversity windows (`recent_her`, `recent_scenes`) if `state_path` is set."""
        if not self.state_path:
            return
        os.makedirs(os.path.dirname(self.state_path), exist_ok=True)
        tmp = self.state_path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(
                {
                    "recent_her": list(self.recent_her),
                    "recent_scenes": [sorted(s) for s in self.recent_scenes],
                },
                f,
                ensure_ascii=False,
            )
        os.replace(tmp, self.state_path)


def production(rng=None, device="auto", state_path=None, suite_dir=None, critic_path=None,
               reranker_path=None, use_qwen_reranker="auto"):
    """The production generator: Multi-LoRA (`policy.json` defaults) with automatic GPU acceleration + Qwen3
    2-stage reranking when ComfyUI is idle/unreachable, falling back to 0-VRAM CPU when ComfyUI is active,
    and falling back read-only to Taste-Free Danbooru `base_suite` when user suite is absent."""
    if suite_dir is None or not os.path.isfile(os.path.join(suite_dir, "best.pt")):
        suite_dir, _ = resolve_active_suite_dir(user_suite_dir=suite_dir)
    if state_path is None:
        state_path = os.path.join(_active_data_dir(), "lora_produce_state.json")
    base_mode = is_base_suite(suite_dir)
    if base_mode:
        critic_path = None
        reranker_path = None
        use_qwen_reranker = "off"
    elif critic_path is None:
        critic_path = resolve_kb_read_path("failure_ml.pt", fallback_path=CRITIC_PATH)
    pol = load_policy(suite_dir)
    ex = pol["exploit"]
    return MultiLoRAArmProducer(
        rng or random.Random(),
        w_ts=ex["w_ts"],
        w_keep=ex["w_keep"],
        w_fail=ex["w_fail"],
        w_ml_step=0.0 if base_mode else ex["w_ml_step"],
        use_ml_selector=True,
        novel_bonus=ex["novel_bonus"],
        device=device,
        suite_dir=suite_dir,
        critic_path=critic_path,
        state_path=state_path,
        policy=pol,
        reranker_path=reranker_path,
        use_qwen_reranker=use_qwen_reranker,
    )
