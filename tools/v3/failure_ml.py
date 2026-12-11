"""Machine Learning Failure & Preference Interaction Critic (v3 L3+):
Learns 1st-order, 2nd-order (Compositional Factorization Machine), and higher-order (Deep Interaction MLP)
failure (judge fail, user _Trash) and preference (user _Keep) patterns across all 61,309 renders (week1 + r1..r8).

Why ML over explicit pair lookup alone:
  - Explicit toxic pair lookup only catches tag pairs (t_a, t_b) that already failed >= 5 times in history.
  - By decomposing every tag into Compositional Factorized Embeddings (atomic tag + head noun + modifier + facet slot)
    inside a Deep Factorization Machine + Step-Pooled MLP, the critic predicts collision risk and keep probability
    even for UNSEEN combinations of garments, poses, camera angles, and casts.
  - Provides both:
      1) Fast O(|V|) token-level marginal collision penalty `step_risk_penalty(chosen, cast)` for `Gen.write`
      2) Full non-linear candidate prompt scoring `score(T, cast)` for `Producer`

Usage:
  "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" tools\\v3\\failure_ml.py eval     (offline hold-out test on r7 & r8)
  "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" tools\\v3\\failure_ml.py fit      (fit and save kb/failure_ml.pt)
"""
import argparse
import collections
import json
import math
import os
import random
import sys

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from v3 import scene  # noqa: E402
from v3.lm import CAST_TAGS, build_comp_tables, refine_facets  # noqa: E402
from v3.loop import sorted_renders  # noqa: E402
from v3.risk import PAIR_ACT, PAIR_NSFW, load_features  # noqa: E402
from v3.store import DATA, connect, default_kb_paths, resolve_kb_read_path, sha1, tags_of  # noqa: E402

_UNSET = object()
_KB_DIR = os.environ.get("COMFYVIEW_V3_KB") or os.path.join(HERE, "kb")
MODEL_PATH = os.environ.get("COMFYVIEW_FAILURE_ML_PATH") or os.path.join(_KB_DIR, "failure_ml.pt")


def scene_features(T):
    """8-dim structural scene vector combining load_features and cast/NSFW/act/POV/stage indicators."""
    S = set(T)
    lf = load_features(list(T))  # [len/30, hands/4, slots/4, is_pair]
    nsfw = float(any(t in S for t in PAIR_NSFW))
    act = float(any(t in S for t in PAIR_ACT))
    pov = float("pov" in S)
    from hierarchy import line_stage
    st = line_stage(list(T)) if nsfw else None
    st_val = 0.0 if st is None else float(st) / 4.0
    return lf + [nsfw, act, pov, st_val]


def load_all_datasets(extra_rows=None, db_path=None, user_only=False):
    """Load week1, all discovered v3 render rounds dynamically, and optional `extra_rows` from checked sorted folders.
    When `user_only=True`, excludes legacy author `week1` and `r1..r8` DB rows so the critic trains exclusively on the user's own curated outcomes."""
    rows = []
    seen_files = set()
    if not user_only:
        con = connect(db_path) if db_path else connect()
        # 1. week1 renders
        w1 = con.execute("""
            SELECT r.id, p.id, p.text,
              (SELECT value FROM label WHERE render_id = r.id AND source = 'judge'),
              (SELECT value FROM label WHERE render_id = r.id AND source = 'user:batch'),
              (SELECT value FROM label WHERE render_id = r.id AND source = 'user:feed')
            FROM render r JOIN prompt p ON p.id = r.prompt_id WHERE r.source = 'week1'
        """).fetchall()
        for rid, pid, text, judge, ub, uf in w1:
            if judge is None:
                continue
            user = ub or uf
            T = [t.replace("_", " ").strip() for t in tags_of(text) if t.strip()]
            cast = "pair" if "1boy" in T else "solo"
            rows.append({
                "round": "week1",
                "slot": None,
                "cast": cast,
                "tags": [t for t in T if t not in CAST_TAGS],
                "all": T,
                "fail": int(judge == "fail"),
                "trash": None if (user is None or judge == "fail") else int(user == "trash"),
                "keep": None if (user is None or judge == "fail") else int(user == "keep"),
            })

        # 2. All v3 rounds/batches in job ledger with exact slot IDs when present
        rounds = sorted({
            r for r, in con.execute("SELECT DISTINCT json_extract(payload, '$.round') FROM job WHERE kind = 'render'")
            if r
        })
        if rounds:
            from v3.loop import where
            for pl, in con.execute(
                "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') IN (%s)"
                % ",".join("?" * len(rounds)),
                rounds,
            ):
                p = json.loads(pl)
                if p.get("dup_of") or p.get("arm") == "dup":
                    continue
                fpath = os.path.join(p["folder"], p["name"] + ".png")
                v = where(fpath)
                if not v:
                    continue
                seen_files.add(os.path.normpath(fpath).lower())
                T = [t.replace("_", " ").strip() for t in tags_of(p["text"]) if t.strip()]
                cast = p.get("cast", "pair" if "1boy" in T else "solo")
                rows.append({
                    "round": p["round"],
                    "slot": p.get("slot"),
                    "arm": p.get("arm"),
                    "cast": cast,
                    "tags": [t for t in T if t not in CAST_TAGS],
                    "all": T,
                    "fail": None,
                    "trash": int(v == "trash"),
                    "keep": int(v == "keep"),
                })

    # 3. Extra rows from user-checked sorted folders (deduplicated by file path when supplied)
    for r in (extra_rows or ()):
        f = r.get("file")
        if f:
            nf = os.path.normpath(f).lower()
            if nf in seen_files:
                continue
            seen_files.add(nf)
        rows.append(r)
    return rows


class InteractionCriticNet(nn.Module):
    """Domain-calibrated, Cast-aware 1st-order base + Compositional 2nd-order Factorization Machine (FM)
    + 3rd-order Interaction MLP.
    Predicts 3 logits: [logit_fail, logit_trash, logit_keep]."""
    def __init__(self, V, comp_meta, dim=12, s_dim=8):
        super().__init__()
        self.V = V
        self.dim = dim
        # Cast-specific 1st-order weights per tag and compositional head/mod
        self.w_solo = nn.Embedding(V, 3, padding_idx=0)
        self.w_pair = nn.Embedding(V, 3, padding_idx=0)
        self.w_head = nn.Embedding(comp_meta["n_heads"], 3, padding_idx=0)
        self.w_mod = nn.Embedding(comp_meta["n_mods"], 3, padding_idx=0)
        nn.init.zeros_(self.w_solo.weight)
        nn.init.zeros_(self.w_pair.weight)
        nn.init.zeros_(self.w_head.weight)
        nn.init.zeros_(self.w_mod.weight)

        # Domain intercept: separates week1 base rates (~22% trash) from v3 rounds (~1.8% trash)
        # Prevents Simpson's paradox where v3 tags get false negative trash weights.
        self.bias_v3 = nn.Parameter(torch.zeros(2, 3))     # [solo/pair, 3]
        self.bias_week1 = nn.Parameter(torch.zeros(2, 3))  # [solo/pair, 3]

        # 2nd-order Compositional Interaction Factors (head/mod/facet + frequent tags)
        self.v_tag = nn.Embedding(V, dim, padding_idx=0)
        self.v_head = nn.Embedding(comp_meta["n_heads"], dim, padding_idx=0)
        self.v_mod = nn.Embedding(comp_meta["n_mods"], dim, padding_idx=0)
        self.v_facet = nn.Embedding(comp_meta["n_facets"], dim, padding_idx=0)
        nn.init.normal_(self.v_tag.weight, 0.0, 0.015)
        nn.init.normal_(self.v_head.weight, 0.0, 0.025)
        nn.init.normal_(self.v_mod.weight, 0.0, 0.02)
        nn.init.normal_(self.v_facet.weight, 0.0, 0.03)
        with torch.no_grad():
            self.v_tag.weight[0].zero_()
            self.v_head.weight[0].zero_()
            self.v_mod.weight[0].zero_()
            self.v_facet.weight[0].zero_()

        self.register_buffer("head_ids", torch.tensor(comp_meta["head_ids"], dtype=torch.long))
        self.register_buffer("mod1_ids", torch.tensor(comp_meta["mod1_ids"], dtype=torch.long))
        self.register_buffer("mod2_ids", torch.tensor(comp_meta["mod2_ids"], dtype=torch.long))
        self.register_buffer("facet_ids", torch.tensor(comp_meta["facet_ids"], dtype=torch.long))
        self.register_buffer("anchor_tag", torch.zeros(V, 3))

        self.w_scene_solo = nn.Linear(s_dim, 3)
        self.w_scene_pair = nn.Linear(s_dim, 3)
        self.register_buffer("anchor_scene_solo", torch.zeros(3, s_dim))
        self.register_buffer("anchor_scene_pair", torch.zeros(3, s_dim))
        self.fm_proj_solo = nn.Linear(dim, 3)
        self.fm_proj_pair = nn.Linear(dim, 3)
        # Higher-order non-linear MLP over [mean_v, max_v, h_fm, scene_feats]
        in_mlp = dim * 3 + s_dim
        self.mlp = nn.Sequential(
            nn.LayerNorm(in_mlp),
            nn.Linear(in_mlp, 32),
            nn.GELU(),
            nn.Dropout(0.25),
            nn.Linear(32, 3),
        )
        self.inter_scale = nn.Parameter(torch.tensor(0.25))

    def comp_w(self, is_pair=False):
        base = self.w_pair.weight if is_pair else self.w_solo.weight
        w = (
            base
            + 0.30 * self.w_head(self.head_ids)
            + 0.15 * (self.w_mod(self.mod1_ids) + self.w_mod(self.mod2_ids))
        )
        w[0] = 0.0
        return w

    def comp_v(self):
        v = (
            0.50 * self.v_tag.weight
            + 0.65 * self.v_head(self.head_ids)
            + 0.35 * (self.v_mod(self.mod1_ids) + self.v_mod(self.mod2_ids))
            + 0.55 * self.v_facet(self.facet_ids)
        )
        v[0] = 0.0
        return v

    def forward(self, x_ids, s_feats, is_w1=None):
        """x_ids: (B, L) padded with 0; s_feats: (B, 8); is_w1: (B, 1) domain indicator."""
        mask = (x_ids > 0).unsqueeze(-1).float()  # (B, L, 1)
        cnt = mask.sum(dim=1).clamp(min=1.0)      # (B, 1)
        is_pair = s_feats[:, 3:4]                 # (B, 1) in {0, 1}
        if is_w1 is None:
            is_w1 = torch.zeros_like(is_pair)

        w_s = self.comp_w(False)[x_ids] * mask    # (B, L, 3)
        w_p = self.comp_w(True)[x_ids] * mask     # (B, L, 3)
        v_all = self.comp_v()                     # (V, dim)
        v_x = v_all[x_ids] * mask                 # (B, L, dim)

        b_s = (1.0 - is_w1) * self.bias_v3[0] + is_w1 * self.bias_week1[0]
        b_p = (1.0 - is_w1) * self.bias_v3[1] + is_w1 * self.bias_week1[1]

        # 1. First-order linear term + cast-conditioned scene features
        z_s = w_s.sum(dim=1) / torch.sqrt(cnt) + self.w_scene_solo(s_feats) + b_s
        z_p_raw = w_p.sum(dim=1) / torch.sqrt(cnt) + self.w_scene_pair(s_feats) + b_p
        # For pair Trash (head 1), blend 70% calibrated PairRisk scene anchor + 30% tag/scene residual
        z_p_anchor_tr = F.linear(s_feats, self.anchor_scene_pair)[..., 1] + b_p[..., 1]
        z_p = torch.stack([
            z_p_raw[:, 0],
            0.70 * z_p_anchor_tr + 0.30 * z_p_raw[:, 1],
            z_p_raw[:, 2],
        ], dim=-1)
        z_lin = (1.0 - is_pair) * z_s + is_pair * z_p

        # 2. Second-order Factorization Machine term: 0.5 * ((sum v)^2 - sum(v^2)) / cnt
        sum_v = v_x.sum(dim=1)                    # (B, dim)
        sum_sq_v = (v_x ** 2).sum(dim=1)          # (B, dim)
        h_fm = 0.5 * (sum_v ** 2 - sum_sq_v) / cnt
        z_fm = (1.0 - is_pair) * self.fm_proj_solo(h_fm) + is_pair * self.fm_proj_pair(h_fm)

        # 3. Higher-order MLP term
        mean_v = sum_v / cnt
        max_v = (v_x + (1.0 - mask) * -1e4).max(dim=1)[0]
        max_v = torch.where(cnt > 0, max_v, torch.zeros_like(max_v))
        h_cat = torch.cat([mean_v, max_v, h_fm, s_feats], dim=-1)
        z_mlp = self.mlp(h_cat)

        scale = torch.tanh(self.inter_scale)
        z_inter = scale * (z_fm + 0.5 * z_mlp)
        # Dampen interaction residual on pair Trash (head 1) by 0.35 to preserve scene calibration
        damp = torch.where(is_pair > 0.5, torch.tensor([1.0, 0.35, 1.0], device=z_lin.device), torch.ones(3, device=z_lin.device))
        return z_lin + damp * z_inter


def mine_toxic_pairs(rows, min_trash=3):
    """Extract true synergistic toxic pairs: pairs (a, b) where both tags individually have normal/safe
    trash rates, yet when combined exhibit a severe positive lift in Trash probability."""
    v3_rows = [r for r in rows if r.get("round") != "week1" and r.get("trash") is not None]
    tag_n = collections.Counter()
    tag_tr = collections.Counter()
    pair_n = collections.Counter()
    pair_tr = collections.Counter()
    pair_kp = collections.Counter()

    for r in v3_rows:
        S = sorted(set(r["tags"]))
        tr = int(r["trash"] == 1)
        kp = int(r.get("keep") == 1)
        for t in S:
            tag_n[t] += 1
            tag_tr[t] += tr
        for i in range(len(S)):
            for j in range(i + 1, len(S)):
                pair = (S[i], S[j])
                pair_n[pair] += 1
                if tr:
                    pair_tr[pair] += 1
                if kp:
                    pair_kp[pair] += 1

    base_tr = max(sum(tag_tr.values()) / max(sum(tag_n.values()), 1), 0.02)
    toxic = {}
    for (a, b), ctr in pair_tr.items():
        if ctr < min_trash:
            continue
        n_ab = pair_n[(a, b)]
        ckp = pair_kp[(a, b)]
        p_a = (tag_tr[a] + 0.5) / (tag_n[a] + 25.0)
        p_b = (tag_tr[b] + 0.5) / (tag_n[b] + 25.0)
        p_ab = ctr / max(n_ab, 1)
        lift = p_ab / max(p_a + p_b, base_tr)
        if ckp == 0 and lift >= 2.5 and p_ab >= 0.15:
            toxic[(a, b)] = float(ctr * (lift / 2.5))
        elif ctr >= 4 and ckp <= 1 and lift >= 3.0 and p_ab >= 0.15:
            toxic[(a, b)] = float((ctr / (ckp + 1.0)) * (lift / 3.0))
    return toxic


def pack_tensors(rows, ix, max_len=56):
    N = len(rows)
    x_np = np.zeros((N, max_len), dtype=np.int64)
    s_np = np.zeros((N, 8), dtype=np.float32)
    y_np = np.full((N, 3), -1.0, dtype=np.float32)
    w1_np = np.zeros((N, 1), dtype=np.float32)
    for i, r in enumerate(rows):
        ids = [ix[t] for t in dict.fromkeys(r["tags"]) if t in ix and ix[t] > 0][:max_len]
        if ids:
            x_np[i, :len(ids)] = ids
        s_np[i] = scene_features(r["all"])
        w1_np[i, 0] = 1.0 if r.get("round") == "week1" else 0.0
        if r["fail"] is not None:
            y_np[i, 0] = float(r["fail"])
        if r["trash"] is not None:
            y_np[i, 1] = float(r["trash"])
        if r["keep"] is not None:
            y_np[i, 2] = float(r["keep"])
    return x_np, s_np, y_np, w1_np


def warmstart_linear_anchors(net, train_rows, vocab):
    """Initialize frozen anchor_tag and scene weights from exact L2-regularized GLM (Risk + PairRisk)
    so the network starts from a calibrated linear baseline before learning 2nd/3rd-order interactions."""
    from v3.risk import LOAD_NAMES, PairRisk, Risk
    leg_risk = Risk()
    leg_pair = PairRisk()
    with torch.no_grad():
        net.anchor_tag.zero_()
        for i, t in enumerate(vocab):
            if i == 0:
                continue
            wf = leg_risk.m["fail"]["weights"].get(t, 0.0)
            wt = leg_risk.m["trash"]["weights"].get(t, 0.0)
            net.w_solo.weight[i, 0] = wf
            net.w_solo.weight[i, 1] = wt
            net.w_pair.weight[i, 0] = wf
            net.w_pair.weight[i, 1] = 0.25 * wt
        # Scene weights: s_feats is [len/30, hands/4, slots/4, is_pair, nsfw, act, pov, st_val]
        net.w_scene_solo.weight.zero_()
        net.w_scene_solo.bias.zero_()
        net.w_scene_pair.weight.zero_()
        net.w_scene_pair.bias.zero_()
        net.anchor_scene_solo.zero_()
        net.anchor_scene_pair.zero_()
        for j, name in enumerate(LOAD_NAMES):
            net.w_scene_solo.weight[0, j] = leg_risk.m["fail"]["weights"].get(name, 0.0)
            net.w_scene_solo.weight[1, j] = leg_risk.m["trash"]["weights"].get(name, 0.0)
            net.w_scene_pair.weight[0, j] = leg_risk.m["fail"]["weights"].get(name, 0.0)
            net.anchor_scene_pair[1, j] = leg_pair.m["weights"].get(name, 0.0)
        # Pair-specific scene weights: nsfw (4), act (5), pov (6)
        w_nsfw = leg_pair.m["weights"].get("nsfw", 0.0) - leg_pair.m["weights"].get("sfw", 0.0)
        net.anchor_scene_pair[1, 4] = w_nsfw
        net.anchor_scene_pair[1, 5] = leg_pair.m["weights"].get("act", 0.0)
        net.anchor_scene_pair[1, 6] = leg_pair.m["weights"].get("pov", 0.0)
        net.bias_week1[:, 0] = leg_risk.m["fail"]["intercept"]
        net.bias_week1[0, 1] = leg_risk.m["trash"]["intercept"]
        net.bias_week1[1, 1] = leg_pair.m["intercept"] + leg_pair.m["weights"].get("sfw", 0.0)
        net.bias_v3[:, 0] = leg_risk.m["fail"]["intercept"]
        net.bias_v3[0, 1] = leg_risk.m["trash"]["intercept"] - 2.2
        net.bias_v3[1, 1] = leg_pair.m["intercept"] + leg_pair.m["weights"].get("sfw", 0.0) - 2.2


def train_critic(train_rows, vocab, epochs=14, lr=2e-3, device="cuda", use_legacy_anchors=True):
    ix = {t: i for i, t in enumerate(vocab)}
    comp_meta = build_comp_tables(vocab)
    dev = device if torch.cuda.is_available() else "cpu"
    net = InteractionCriticNet(len(vocab), comp_meta)
    if use_legacy_anchors:
        warmstart_linear_anchors(net, train_rows, vocab)
    net = net.to(dev)

    x_np, s_np, y_np, w1_np = pack_tensors(train_rows, ix)
    x_all = torch.from_numpy(x_np).to(dev)
    s_all = torch.from_numpy(s_np).to(dev)
    y_all = torch.from_numpy(y_np).to(dev)
    w1_all = torch.from_numpy(w1_np).to(dev)
    # Upweight v3 rounds (r1..r6) by 2.5x so the interaction heads focus on current prompt distribution
    row_w = torch.where(w1_all > 0.5, torch.ones_like(w1_all), torch.full_like(w1_all, 2.5))

    slot_groups = collections.defaultdict(list)
    for idx_r, r in enumerate(train_rows):
        if r.get("slot") is not None and r.get("round") not in ("week1", None):
            slot_groups[(r["round"], r["slot"], r["cast"])].append(idx_r)

    p_pos, p_neg, p_istr = [], [], []
    for _, idxs in slot_groups.items():
        keeps = [i for i in idxs if train_rows[i].get("keep") == 1]
        trashes = [i for i in idxs if train_rows[i].get("trash") == 1]
        passes = [i for i in idxs if train_rows[i].get("keep") == 0 and train_rows[i].get("trash") == 0]
        for ik in keeps:
            for it in trashes:
                p_pos.append(ik)
                p_neg.append(it)
                p_istr.append(1.0)
            for ip in passes[:3]:
                p_pos.append(ik)
                p_neg.append(ip)
                p_istr.append(0.0)

    has_pairs = len(p_pos) > 0
    if has_pairs:
        t_pos = torch.tensor(p_pos, dtype=torch.long, device=dev)
        t_neg = torch.tensor(p_neg, dtype=torch.long, device=dev)
        t_istr = torch.tensor(p_istr, dtype=torch.float32, device=dev)

    opt = torch.optim.AdamW(net.parameters(), lr=lr, weight_decay=8e-3)
    pos_weight = torch.tensor([3.0, 8.0, 4.0], device=dev)
    N = len(train_rows)

    net.train()
    for _ in range(epochs):
        perm = torch.randperm(N, device=dev)
        for k in range(0, N, 512):
            b_idx = perm[k:k + 512]
            logits = net(x_all[b_idx], s_all[b_idx], w1_all[b_idx])
            yb = y_all[b_idx]
            wb = row_w[b_idx]
            mask = (yb >= 0.0).float() * wb
            bce = F.binary_cross_entropy_with_logits(logits, yb.clamp(min=0.0), pos_weight=pos_weight, reduction="none")
            loss = (bce * mask).sum() / mask.sum().clamp(min=1.0)

            if has_pairs:
                r_idx = torch.randint(0, len(t_pos), (min(128, len(t_pos)),), device=dev)
                ip, ineg, is_tr = t_pos[r_idx], t_neg[r_idx], t_istr[r_idx]
                lp = net(x_all[ip], s_all[ip], w1_all[ip])
                ln = net(x_all[ineg], s_all[ineg], w1_all[ineg])
                # Decoupled ranking: Keep vs Pass updates Keep head (2); Keep vs Trash updates Trash head (1) & Keep head (2)
                keep_rank = -F.logsigmoid(lp[:, 2] - ln[:, 2] - 0.25).mean()
                loss = loss + 0.30 * keep_rank
                if is_tr.sum() > 0:
                    tr_rank = (-F.logsigmoid(ln[:, 1] - lp[:, 1] - 0.25) * is_tr).sum() / is_tr.sum()
                    loss = loss + 0.25 * tr_rank

            opt.zero_grad()
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            opt.step()
    net.eval()
    return net, comp_meta


def predict_rows(net, rows, vocab, toxic_pairs=None, device="cpu"):
    ix = {t: i for i, t in enumerate(vocab)}
    net = net.to(device)
    net.eval()
    x_np, s_np, _, w1_np = pack_tensors(rows, ix)
    with torch.no_grad():
        x_t = torch.from_numpy(x_np).to(device)
        s_t = torch.from_numpy(s_np).to(device)
        w1_t = torch.from_numpy(w1_np).to(device)
        logits = net(x_t, s_t, w1_t).cpu().numpy()
    if toxic_pairs:
        for i, r in enumerate(rows):
            S = sorted(set(r["tags"]))
            tox_pen = 0.0
            for a_i in range(len(S)):
                for b_i in range(a_i + 1, len(S)):
                    if (S[a_i], S[b_i]) in toxic_pairs:
                        tox_pen += 0.25
            logits[i, 1] += min(tox_pen, 1.2)
    return 1.0 / (1.0 + np.exp(-logits))


def evaluate_offline(_args=None):
    """Hold out r7 (1,950 renders) and r8 (1,920 renders) completely from training, train on week1 + r1..r6,
    and compare Legacy risk.py vs Explicit Toxic Lookup vs New FailurePreferenceML on:
      1) Out-of-sample Trash Prediction ROC-AUC (Solo & Pair)
      2) Identical-Seed Within-Slot Ranking Win Rate (Keep vs Trash, Keep vs Pass)"""
    from v3.risk import PairRisk, Risk

    rows = load_all_datasets()
    hold_rounds = {"r7", "r8"}
    tr_rows = [r for r in rows if r["round"] not in hold_rounds]
    te_rows = [r for r in rows if r["round"] in hold_rounds]

    tag_counts = collections.Counter(t for r in tr_rows for t in set(r["tags"]))
    vocab = ["<pad>"] + sorted(t for t, c in tag_counts.items() if c >= 3)

    print(f"Loaded {len(rows)} total renders: training on {len(tr_rows)} (week1 + r1..r6), "
          f"evaluating out-of-sample on {len(te_rows)} (r7 + r8)", flush=True)

    toxic = mine_toxic_pairs(tr_rows, min_trash=4)
    print(f"Mined {len(toxic)} explicit toxic tag pairs from training split (week1 + r1..r6)", flush=True)

    net, _ = train_critic(tr_rows, vocab, epochs=18, device="cuda")
    ml_probs = predict_rows(net, te_rows, vocab, toxic_pairs=toxic, device="cpu")

    # Compare against legacy Risk & PairRisk
    leg_risk = Risk()
    leg_pair = PairRisk()
    leg_trash = []
    tox_only = []
    for r in te_rows:
        sc = leg_risk.score(r["all"])
        tr_p = leg_pair.score(r["all"]) if r["cast"] == "pair" else sc["trash"]
        leg_trash.append(tr_p)
        S = sorted(set(r["tags"]))
        tox_cnt = sum((S[i], S[j]) in toxic for i in range(len(S)) for j in range(i + 1, len(S)))
        tox_only.append(tox_cnt)
    leg_trash = np.array(leg_trash)
    tox_only = np.array(tox_only)

    print("\n=== 1. Out-of-Sample Trash Prediction ROC-AUC on Unseen Rounds (r7 + r8) ===")
    for cast in ("solo", "pair", "all"):
        mask = np.array([r["trash"] is not None and (cast == "all" or r["cast"] == cast) for r in te_rows])
        y_tr = np.array([r["trash"] for r, m in zip(te_rows, mask) if m])
        if 0 < y_tr.sum() < len(y_tr):
            auc_leg = roc_auc_np(y_tr, leg_trash[mask])
            auc_tox = roc_auc_np(y_tr, tox_only[mask])
            auc_ml = roc_auc_np(y_tr, ml_probs[mask, 1])
            print(f"  {cast:5s} (N={len(y_tr):4d}, trash={int(y_tr.sum()):3d}): "
                  f"Legacy risk.py AUC={auc_leg:.3f} | Explicit Toxic Pairs AUC={auc_tox:.3f} | "
                  f"New FailurePreferenceML AUC={auc_ml:.3f}")

    # 2. Within-slot identical-seed ranking accuracy on r7 and r8
    print("\n=== 2. Identical-Seed Within-Slot Ranking Win Rate on Unseen Rounds (r7 + r8) ===")
    by_slot = collections.defaultdict(list)
    for idx, r in enumerate(te_rows):
        if r.get("slot") is not None:
            by_slot[(r["round"], r["slot"], r["cast"])].append(idx)

    for comparison, neg_cond in (("Keep vs Trash (same seed)", lambda r: r["trash"] == 1),
                                 ("Keep vs Pass  (same seed)", lambda r: r["keep"] == 0 and r["trash"] == 0)):
        for cast in ("solo", "pair", "all"):
            n_pairs = 0
            leg_wins = 0.0
            ml_wins = 0.0
            for (_, _, c), idxs in by_slot.items():
                if cast != "all" and c != cast:
                    continue
                keeps = [i for i in idxs if te_rows[i]["keep"] == 1]
                negs = [i for i in idxs if neg_cond(te_rows[i])]
                for ik in keeps:
                    for ineg in negs:
                        n_pairs += 1
                        # Legacy utility: -leg_trash
                        if -leg_trash[ik] > -leg_trash[ineg]:
                            leg_wins += 1.0
                        elif -leg_trash[ik] == -leg_trash[ineg]:
                            leg_wins += 0.5
                        # ML utility in standardized log-odds space: logit_keep - 1.2 * logit_trash - 0.3 * logit_fail
                        p_k = np.clip(ml_probs[ik], 1e-5, 1.0 - 1e-5)
                        p_n = np.clip(ml_probs[ineg], 1e-5, 1.0 - 1e-5)
                        zk = np.log(p_k / (1.0 - p_k))
                        zn = np.log(p_n / (1.0 - p_n))
                        u_k = zk[2] - 1.2 * zk[1] - 0.3 * zk[0]
                        u_n = zn[2] - 1.2 * zn[1] - 0.3 * zn[0]
                        if u_k > u_n:
                            ml_wins += 1.0
                        elif u_k == u_n:
                            ml_wins += 0.5
            if n_pairs:
                print(f"  {comparison:26s} | {cast:4s} (pairs={n_pairs:4d}): "
                      f"Legacy WinRate={100*leg_wins/n_pairs:5.1f}% -> New ML WinRate={100*ml_wins/n_pairs:5.1f}%")


LEGACY_CRITIC_ROUNDS = {"week1", "r1", "r2", "r3", "r4", "r5", "20261017", "r6_argon", "r7", "r8"}


def _save_critic_checkpoint(net, vocab, comp_meta, toxic, n_rows, out_path, trained_rounds=None, oos_metrics=None):
    net_cpu = net.cpu()
    with torch.no_grad():
        w_solo = (net_cpu.comp_w(False) / 5.0).detach().numpy()
        w_pair = (net_cpu.comp_w(True) / 5.0).detach().numpy()
        v_mat_tr = net_cpu.comp_v().detach().numpy()
        v_mat_kp = v_mat_tr.copy()
        fm_solo = (torch.tanh(net_cpu.inter_scale) * net_cpu.fm_proj_solo.weight).detach().numpy()
        fm_pair = (torch.tanh(net_cpu.inter_scale) * net_cpu.fm_proj_pair.weight).detach().numpy()
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    tmp = out_path + ".tmp"
    payload = {
        "vocab": vocab,
        "comp_meta": comp_meta,
        "state_dict": net_cpu.state_dict(),
        "toxic_pairs": list(toxic.items()),
        "w_solo": w_solo,
        "w_pair": w_pair,
        "v_mat_tr": v_mat_tr,
        "v_mat_kp": v_mat_kp,
        "fm_solo": fm_solo,
        "fm_pair": fm_pair,
        "n_rows": n_rows,
    }
    if trained_rounds is not None:
        payload["trained_rounds"] = sorted(trained_rounds)
    if oos_metrics is not None:
        payload["oos_metrics"] = oos_metrics
    torch.save(payload, tmp)
    os.replace(tmp, out_path)


def roc_auc_np(y_true, y_score):
    """Pure-NumPy tie-averaged Mann-Whitney U ROC-AUC for binary {0, 1} targets."""
    y_t = np.asarray(y_true, dtype=np.int64).ravel()
    y_s = np.asarray(y_score, dtype=np.float64).ravel()
    if y_t.shape[0] != y_s.shape[0]:
        raise ValueError("y_true and y_score must have the same length")
    n = y_t.shape[0]
    n_pos = int(np.sum(y_t == 1))
    n_neg = int(np.sum(y_t == 0))
    if n == 0 or n_pos == 0 or n_neg == 0 or (n_pos + n_neg) != n:
        raise ValueError("roc_auc_np requires binary {0, 1} labels with both classes present")
    if not np.all(np.isfinite(y_s)):
        raise ValueError("y_score must contain only finite values")

    order = np.argsort(y_s, kind="mergesort")
    sorted_scores = y_s[order]
    sorted_y = y_t[order]

    diff = np.empty(n + 1, dtype=bool)
    diff[0] = True
    diff[-1] = True
    diff[1:-1] = sorted_scores[1:] != sorted_scores[:-1]
    starts = np.flatnonzero(diff)
    counts = np.diff(starts)
    avg_ranks = 0.5 * (starts[:-1] + 1.0 + starts[1:])
    ranks = np.repeat(avg_ranks, counts)

    sum_pos_ranks = float(np.sum(ranks[sorted_y == 1]))
    u_stat = sum_pos_ranks - n_pos * (n_pos + 1) / 2.0
    return float(u_stat / (n_pos * n_neg))


def _auc(y_true, y_score):
    y_t = np.asarray(y_true, dtype=np.int64).ravel()
    if len(y_t) == 0 or y_t.sum() == 0 or y_t.sum() == len(y_t):
        return None
    return float(roc_auc_np(y_t, y_score))


def fit_all(_args=None, out_path=None):
    rows = load_all_datasets()
    tag_counts = collections.Counter(t for r in rows for t in set(r["tags"]))
    vocab = ["<pad>"] + sorted(t for t, c in tag_counts.items() if c >= 3)
    toxic = mine_toxic_pairs(rows, min_trash=3)
    net, comp_meta = train_critic(rows, vocab, epochs=14, device="cuda")
    rounds = {r["round"] for r in rows if r.get("round")}
    default_critic, _ = default_kb_paths()
    target = out_path or default_critic
    _save_critic_checkpoint(net, vocab, comp_meta, toxic, len(rows), target, trained_rounds=rounds)
    print(f"Saved {target} trained on {len(rows)} renders ({len(vocab)} tags, {len(toxic)} toxic pairs)", flush=True)


def _split_group_key(r):
    if r.get("slot") is not None:
        return ("slot", r["round"], r["slot"], r["cast"])
    return ("prompt", sha1(r["cast"], ",".join(sorted(r["tags"]))))


def fit_critic_staged(out_path=None, extra_rows=None, current_model_path=_UNSET, device="auto", epochs=14, db_path=None, user_only=False):
    """Compare old vs new critic strictly out-of-sample (never evaluating old on rounds it already trained on),
    then retrain on all rows and save atomically to `out_path`."""
    default_critic, _ = default_kb_paths()
    if out_path is None:
        out_path = default_critic
    if current_model_path is _UNSET:
        current_model_path = default_critic
    dev = device if device != "auto" else ("cuda" if torch.cuda.is_available() else "cpu")
    rows = load_all_datasets(extra_rows=extra_rows, db_path=db_path, user_only=user_only)

    old_st = None
    old_rounds = set()
    old_oos = {}
    if current_model_path and os.path.exists(current_model_path):
        old_st = torch.load(current_model_path, map_location="cpu", weights_only=False)
        old_rounds = set(old_st.get("trained_rounds") or ([] if user_only else LEGACY_CRITIC_ROUNDS))
        old_oos = old_st.get("oos_metrics") or {}

    unseen_rows = [
        r for r in rows
        if r.get("round") not in ("week1", None)
        and r.get("round") not in old_rounds
        and r.get("trash") is not None
        and r.get("keep") is not None
    ]
    can_compare_direct = (
        old_st is not None
        and len(unseen_rows) >= 200
        and sum(r["trash"] == 1 for r in unseen_rows) >= 5
        and sum(r["keep"] == 1 for r in unseen_rows) >= 5
    )

    unseen_groups = collections.defaultdict(list)
    all_groups = collections.defaultdict(list)
    base_rows = []
    for idx, r in enumerate(rows):
        if r.get("round") not in ("week1", None) and r.get("trash") is not None and r.get("keep") is not None:
            gk = _split_group_key(r)
            all_groups[gk].append(idx)
            if can_compare_direct and r.get("round") not in old_rounds:
                unseen_groups[gk].append(idx)
        else:
            base_rows.append(r)

    if can_compare_direct:
        gkeys = sorted(unseen_groups.keys(), key=lambda x: str(x))
        random.Random("critic-holdout-unseen").shuffle(gkeys)
        n_hold = max(1, int(0.25 * len(gkeys)))
        hold_set = set(gkeys[:n_hold])
        holdout_rows = [rows[i] for gk in gkeys[:n_hold] for i in unseen_groups[gk]]
        tr_rows = [r for i, r in enumerate(rows) if _split_group_key(r) not in hold_set or r.get("round") in ("week1", None)]
    else:
        gkeys = sorted(all_groups.keys(), key=lambda x: str(x))
        random.Random("critic-holdout").shuffle(gkeys)
        n_hold = max(1, int(0.10 * len(gkeys))) if len(gkeys) > 1 else 0
        hold_set = set(gkeys[:n_hold])
        holdout_rows = [rows[i] for gk in gkeys[:n_hold] for i in all_groups[gk]]
        tr_rows = base_rows + [rows[i] for gk in gkeys[n_hold:] for i in all_groups[gk] if gk not in hold_set]

    min_tag_freq = 1 if len(rows) < 60 else (2 if len(rows) < 150 else 3)
    use_legacy_anchors = not user_only
    eval_tc = collections.Counter(t for r in tr_rows for t in set(r["tags"]))
    eval_vocab = ["<pad>"] + sorted(t for t, c in eval_tc.items() if c >= min_tag_freq)
    eval_toxic = mine_toxic_pairs(tr_rows, min_trash=3)
    if tr_rows and holdout_rows:
        net_eval, _ = train_critic(tr_rows, eval_vocab, epochs=epochs, device=dev, use_legacy_anchors=use_legacy_anchors)
        new_probs = predict_rows(net_eval, holdout_rows, eval_vocab, toxic_pairs=eval_toxic, device="cpu")
    else:
        new_probs = np.zeros((0, 3))

    y_tr = [r["trash"] for r in holdout_rows]
    y_kp = [r["keep"] for r in holdout_rows]
    new_trash_auc = _auc(y_tr, new_probs[:, 1]) if holdout_rows and len(new_probs) == len(holdout_rows) else None
    new_keep_auc = _auc(y_kp, new_probs[:, 2]) if holdout_rows and len(new_probs) == len(holdout_rows) else None

    old_trash_auc, old_keep_auc = None, None
    if can_compare_direct and holdout_rows:
        old_c = FailurePreferenceCritic(current_model_path)
        old_scores = [old_c.score(r["all"]) for r in holdout_rows]
        old_trash_auc = _auc(y_tr, [s["trash"] for s in old_scores])
        old_keep_auc = _auc(y_kp, [s["keep"] for s in old_scores])
    elif old_oos:
        old_trash_auc = old_oos.get("trash_auc")
        old_keep_auc = old_oos.get("keep_auc")

    full_tc = collections.Counter(t for r in rows for t in set(r["tags"]))
    full_vocab = ["<pad>"] + sorted(t for t, c in full_tc.items() if c >= min_tag_freq)
    full_toxic = mine_toxic_pairs(rows, min_trash=3)
    net_full, comp_meta = train_critic(rows, full_vocab, epochs=epochs, device=dev, use_legacy_anchors=use_legacy_anchors)
    trained_rounds = {r["round"] for r in rows if r.get("round")}
    oos_metrics = {"trash_auc": new_trash_auc, "keep_auc": new_keep_auc}
    _save_critic_checkpoint(net_full, full_vocab, comp_meta, full_toxic, len(rows), out_path,
                            trained_rounds=trained_rounds, oos_metrics=oos_metrics)

    return {
        "n_rows": len(rows),
        "n_holdout": len(holdout_rows),
        "compare_mode": "unseen_direct" if can_compare_direct else ("stored_oos" if old_oos else "fresh_oos"),
        "user_only": bool(user_only),
        "n_vocab": len(full_vocab),
        "n_toxic": len(full_toxic),
        "old_trash_auc": round(old_trash_auc, 4) if old_trash_auc is not None else None,
        "new_trash_auc": round(new_trash_auc, 4) if new_trash_auc is not None else None,
        "old_keep_auc": round(old_keep_auc, 4) if old_keep_auc is not None else None,
        "new_keep_auc": round(new_keep_auc, 4) if new_keep_auc is not None else None,
    }


class FailurePreferenceCritic:
    """Runtime wrapper for both fast O(|V|) token-step marginal collision penalty in `Gen.write` and
    full non-linear candidate prompt scoring in `Producer`."""
    def __init__(self, path=None):
        if path is None:
            path = resolve_kb_read_path("failure_ml.pt", fallback_path=MODEL_PATH)
        st = torch.load(path, map_location="cpu", weights_only=False)
        self.vocab = st["vocab"]
        self.ix = {t: i for i, t in enumerate(self.vocab)}
        self.net = InteractionCriticNet(len(self.vocab), st["comp_meta"])
        self.net.load_state_dict(st["state_dict"])
        self.net.eval()
        with torch.no_grad():
            self._eval_w_solo = self.net.comp_w(False).detach()
            self._eval_w_pair = self.net.comp_w(True).detach()
            self._eval_v_all = self.net.comp_v().detach()
        self.w_solo = st["w_solo"]          # (V, 3)
        self.w_pair = st["w_pair"]          # (V, 3)
        self.v_mat_tr = st["v_mat_tr"]      # (V, dim)
        self.v_mat_kp = st["v_mat_kp"]      # (V, dim)
        self.fm_solo = st["fm_solo"]        # (3, dim)
        self.fm_pair = st["fm_pair"]        # (3, dim)
        self.v_tr_solo = self.v_mat_tr * self.fm_solo[1][None, :]
        self.v_kp_solo = self.v_mat_kp * self.fm_solo[2][None, :]
        self.v_tr_pair = self.v_mat_tr * self.fm_pair[1][None, :]
        self.v_kp_pair = self.v_mat_kp * self.fm_pair[2][None, :]
        self.toxic_adj = collections.defaultdict(list)
        for (a, b), val in st["toxic_pairs"]:
            if a in self.ix and b in self.ix:
                ia, ib = self.ix[a], self.ix[b]
                self.toxic_adj[ia].append((ib, val))
                self.toxic_adj[ib].append((ia, val))

    def map_to_target_vocab(self, target_vocab):
        """Return index mapping array from self.vocab to generator's target_vocab."""
        return np.array([self.ix.get(t, 0) for t in target_vocab], dtype=np.int32)

    def build_step_tables(self, target_vocab, device="cpu"):
        """Pre-project critic linear & interaction weights onto `target_vocab` and `device` for
        O(|V| * dim) incremental per-step updates without per-step full vocabulary recomputation."""
        tmap = self.map_to_target_vocab(target_vocab).astype(np.int64, copy=False)
        dev = torch.device(device)
        w_tr = torch.stack([
            torch.from_numpy(self.w_solo[tmap, 1]),
            torch.from_numpy(self.w_pair[tmap, 1]),
        ], dim=0).to(device=dev, dtype=torch.float32)
        w_kp = torch.stack([
            torch.from_numpy(self.w_solo[tmap, 2]),
            torch.from_numpy(self.w_pair[tmap, 2]),
        ], dim=0).to(device=dev, dtype=torch.float32)
        cid_to_tis = collections.defaultdict(list)
        for ti, cid in enumerate(tmap):
            if cid > 0:
                cid_to_tis[int(cid)].append(ti)
        toxic_adj_target = {}
        for ti, cid in enumerate(tmap):
            if cid <= 0:
                continue
            adj = []
            for sib_cid, val in self.toxic_adj.get(int(cid), ()):
                boost = 0.5 * min(val, 4.0)
                for sib_ti in cid_to_tis.get(int(sib_cid), ()):
                    adj.append((sib_ti, boost))
            if adj:
                toxic_adj_target[ti] = adj

        return {
            "w_tr": w_tr,
            "w_kp": w_kp,
            "v_mat_tr": torch.from_numpy(self.v_mat_tr[tmap]).to(device=dev, dtype=torch.float32),
            "v_mat_kp": torch.from_numpy(self.v_mat_kp[tmap]).to(device=dev, dtype=torch.float32),
            "v_tr_solo_T": torch.from_numpy(self.v_tr_solo[tmap].T.copy()).to(device=dev, dtype=torch.float32),
            "v_kp_solo_T": torch.from_numpy(self.v_kp_solo[tmap].T.copy()).to(device=dev, dtype=torch.float32),
            "v_tr_pair_T": torch.from_numpy(self.v_tr_pair[tmap].T.copy()).to(device=dev, dtype=torch.float32),
            "v_kp_pair_T": torch.from_numpy(self.v_kp_pair[tmap].T.copy()).to(device=dev, dtype=torch.float32),
            "has_cid": (tmap > 0),
            "dim": int(self.v_mat_tr.shape[1]),
            "toxic_adj_target": toxic_adj_target,
        }

    def marginal_step_delta(self, chosen_tags, target_map, is_pair=False):
        """Fast O(|V|) marginal interaction logit delta for every candidate token in target_vocab given chosen_tags.
        Returns (delta_trash_risk, delta_keep_affinity) of shape (len(target_vocab),)."""
        w_m = self.w_pair if is_pair else self.w_solo
        v_tr = self.v_tr_pair if is_pair else self.v_tr_solo
        v_kp = self.v_kp_pair if is_pair else self.v_kp_solo
        c_ids = [self.ix[t] for t in chosen_tags if t in self.ix and self.ix[t] > 0]
        if not c_ids:
            d_tr = w_m[target_map, 1].copy()
            d_kp = w_m[target_map, 2].copy()
            return d_tr, d_kp
        sum_v_tr = self.v_mat_tr[c_ids].sum(axis=0) / max(len(c_ids), 1)
        sum_v_kp = self.v_mat_kp[c_ids].sum(axis=0) / max(len(c_ids), 1)
        tr_all = w_m[:, 1] + (v_tr @ sum_v_tr)
        kp_all = w_m[:, 2] + (v_kp @ sum_v_kp)
        for cid in c_ids:
            for sib, val in self.toxic_adj.get(cid, ()):
                tr_all[sib] += 0.5 * min(val, 4.0)
        return tr_all[target_map], kp_all[target_map]

    def score_batch(self, prompts_T):
        """Vectorized batch scoring over a list of candidate tag lists, using cached compositional tables."""
        if not prompts_T:
            return []
        ids_list = []
        s_list = []
        max_len = 1
        for T in prompts_T:
            tags = [t.replace("_", " ").strip() for t in T if t not in CAST_TAGS]
            ids = [self.ix[t] for t in dict.fromkeys(tags) if t in self.ix and self.ix[t] > 0]
            ids_list.append(ids)
            if len(ids) > max_len:
                max_len = len(ids)
            s_list.append(scene_features(T))

        B = len(prompts_T)
        x_np = np.zeros((B, max_len), dtype=np.int64)
        for i, ids in enumerate(ids_list):
            if ids:
                x_np[i, :len(ids)] = ids
        s_t = torch.tensor(s_list, dtype=torch.float32)
        x_t = torch.from_numpy(x_np)

        with torch.no_grad():
            mask = (x_t > 0).unsqueeze(-1).float()
            cnt = mask.sum(dim=1).clamp(min=1.0)
            is_pair = s_t[:, 3:4]

            w_s = self._eval_w_solo[x_t] * mask
            w_p = self._eval_w_pair[x_t] * mask
            v_x = self._eval_v_all[x_t] * mask

            b_s = self.net.bias_v3[0]
            b_p = self.net.bias_v3[1]
            z_s = w_s.sum(dim=1) / torch.sqrt(cnt) + self.net.w_scene_solo(s_t) + b_s
            z_p_raw = w_p.sum(dim=1) / torch.sqrt(cnt) + self.net.w_scene_pair(s_t) + b_p
            z_p_anchor_tr = F.linear(s_t, self.net.anchor_scene_pair)[..., 1] + b_p[..., 1]
            z_p = torch.stack([
                z_p_raw[:, 0],
                0.70 * z_p_anchor_tr + 0.30 * z_p_raw[:, 1],
                z_p_raw[:, 2],
            ], dim=-1)
            z_lin = (1.0 - is_pair) * z_s + is_pair * z_p

            sum_v = v_x.sum(dim=1)
            sum_sq_v = (v_x ** 2).sum(dim=1)
            h_fm = 0.5 * (sum_v ** 2 - sum_sq_v) / cnt
            z_fm = (1.0 - is_pair) * self.net.fm_proj_solo(h_fm) + is_pair * self.net.fm_proj_pair(h_fm)

            mean_v = sum_v / cnt
            max_v = (v_x + (1.0 - mask) * -1e4).max(dim=1)[0]
            z_mlp = self.net.mlp(torch.cat([mean_v, max_v, h_fm, s_t], dim=-1))

            scale = torch.tanh(self.net.inter_scale)
            z_inter = scale * (z_fm + 0.5 * z_mlp)
            damp = torch.where(is_pair > 0.5, torch.tensor([1.0, 0.35, 1.0]), torch.ones(3))
            logits = (z_lin + damp * z_inter).numpy()

        out = []
        for i, ids in enumerate(ids_list):
            tox_cnt = 0
            c_set = set(ids)
            for cid in c_set:
                for sib, _ in self.toxic_adj.get(cid, ()):
                    if sib in c_set and cid < sib:
                        tox_cnt += 1
            lg = logits[i].copy()
            lg[1] += 0.25 * tox_cnt
            probs = 1.0 / (1.0 + np.exp(-lg))
            out.append({
                "fail": float(probs[0]),
                "trash": float(probs[1]),
                "keep": float(probs[2]),
                "logit_trash": float(lg[1]),
                "logit_keep": float(lg[2]),
                "toxic_pairs": tox_cnt,
            })
        return out

    def score(self, T):
        return self.score_batch([T])[0]


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["eval", "fit"], default="eval", nargs="?")
    a = ap.parse_args()
    if a.cmd == "eval":
        evaluate_offline(a)
    else:
        fit_all(a)
