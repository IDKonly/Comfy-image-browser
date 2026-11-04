"""Danbooru-Only Base Model + Modular Multi-LoRA (`LoRA_ts`, `LoRA_keep`, `LoRA_fail`) + ML Failure Avoidance.

Architecture & Philosophy:
  1. Pure Danbooru Base (`base.pt`):
     - Trained EXCLUSIVELY on 39,630 clean Danbooru posts (`danbooru_pool.jsonl`) using Compositional Factorized Tag
       Embeddings (`head + mod + facet`) and all-steps canonical sub-step ordering (`scene_substep`).
     - Frozen after base training so general tag correlations and rare vocabulary are never forgotten.
  2. Modular Task/Taste LoRAs (`rank = 24`) trained on top of Frozen Base:
     - `lora_ts.pt`: trained on `tag screening` (13,076 lines — manually curated Danbooru prompts empirically validated
       by the user, carrying both renderer grammar and user taste).
     - `lora_keep.pt`: trained on pure `_Keep` (folder `_Keep` + v3 sorted Keep, with visual back-translation deleted!).
     - `lora_fail.pt`: trained on failure cases (`_Trash`, `judge=fail`, and same-seed negative slot prompts with
       innocent shared tags masked out so the adapter specifically targets culprit failure tokens in context).
  3. Inference-Time Continuous Weight Control & Failure Repulsion:
     - Any combination `(w_ts, w_keep, w_fail)` can be dialed dynamically without retraining:
       `logits = base_logits(w_ts, w_keep) - w_fail * ReLU(delta_fail - 0.5 * delta_keep) - w_ml * ReLU(delta_ml_trash)`

Usage:
  "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" tools\\v3\\lora_lm.py build
  "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" tools\\v3\\lora_lm.py train-all
  "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" tools\\v3\\lora_lm.py eval
"""
import argparse
import collections
import json
import math
import os
import random
import sys
import time

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.join(TOOLS, "multicast"), os.path.join(TOOLS, "autoloop")]

from v3 import scene  # noqa: E402
from v3.danbooru_pool import (  # noqa: E402
    CROWD,
    FURRY_WORDS,
    MINORS,
    POOL,
    VIEWS,
)
from v3.dataset_r8 import make_usable_fn  # noqa: E402
from v3.lm import (  # noqa: E402
    CAST_TAGS,
    CTX,
    GIVEN,
    MIN_TAG,
    SPECIAL,
    build_comp_tables,
    encode,
    len_token,
    refine_facets,
    save_atomic,
    scene_substep,
    under,
)
from v3.loop import REQUESTS, sorted_renders, where  # noqa: E402
from v3.store import DATA, connect, tags_of  # noqa: E402

SUITE_DIR = os.path.join(DATA, "lm_lora_suite")
HOLD_ROUNDS = {"r7", "r8"}


def suite_line(fac, cast, T, split, origin=None, culprits=None):
    """One corpus line of the suite: the tags the vocabulary (`fac`) knows, in order, with their steps; None if
    fewer than 4 are left."""
    from hierarchy import line_stage
    from treegen import rating, step_of
    rt = rating(T)
    tags = [t for t in dict.fromkeys(T) if t in fac.of and t not in CAST_TAGS]
    if len(tags) < 4:
        return None
    st = line_stage(T) if rt == "nsfw" else None
    steps = [step_of(rt, fac(t)) for t in tags]
    d = {
        "cast": cast,
        "rating": rt,
        "stage": None if st is None else int(round(st)),
        "tags": tags,
        "steps": steps,
        "split": split,
    }
    if origin:
        d["origin"] = origin
    if culprits:
        c_clean = [t for t in culprits if t in fac.of]
        if c_clean:
            d["culprits"] = c_clean
    return d


def build_suite(_args=None):
    """Build clean 4-split corpus (danbooru, ts, keep, fail) with visual back-translation deleted
    and r7/r8 held out for zero-leakage offline validation."""
    from multicast import library
    from treegen import Facets, TREES

    usable, count, is_anomaly = make_usable_fn()

    # 1. Pure Danbooru Base lines from danbooru_pool.jsonl
    posts = [json.loads(l) for l in open(POOL, encoding="utf-8")]
    posts.sort(key=lambda p: -(p.get("score") or 0))
    danbooru_raw = []
    for p in posts:
        G = [t.replace("_", " ") for t in p["general"]]
        S = set(G)
        if ("1girl" not in S or S & VIEWS or S & CROWD or S & MINORS
                or any(w in t for t in S for w in FURRY_WORDS)
                or any(is_anomaly(t) for t in S)):
            continue
        cast = "pair" if "1boy" in S else "solo"
        if cast == "solo" and "solo" not in S:
            continue
        body = [t for t in G if usable(t) and t not in CAST_TAGS and count.get(t, 0) >= 200]
        if len(body) >= 6:
            names = [t.replace("_", " ") for t in p.get("character", [])]
            danbooru_raw.append((cast, names[:1] + body))

    # 2. Tag Screening lines (empirically validated manual Danbooru prompts with user taste)
    s_ts, p_ts = library(
        only=under([r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\tag screening"]),
        requests=REQUESTS,
    )
    ts_raw = [("solo", T) for T in s_ts] + [("pair", T) for T in p_ts]

    # 3. Pure _Keep lines (visual back-translation completely removed!)
    s_kp, p_kp = library(
        only=under([r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\_Keep"]),
        requests=REQUESTS,
    )
    keep_raw = [("solo", T, "folder") for T in s_kp] + [("pair", T, "folder") for T in p_kp]
    seen_keep = {tuple(T) for _, T, _ in keep_raw}

    rounds_all = ["r1", "r2", "r3", "r4", "r5", "20261017", "r6_argon", "r7", "r8"]
    for rnd, _, cast, text, v in sorted_renders(rounds_all):
        if v == "keep":
            T = [t.replace("_", " ").strip() for t in tags_of(text) if t.strip()]
            if tuple(T) not in seen_keep:
                seen_keep.add(tuple(T))
                keep_raw.append((cast, T, rnd))

    # 4. Failure lines (_Trash + same-seed negative slot diffs + judge=fail)
    con = connect()
    fail_raw = []
    # 4a. Same-seed slot pairs in r1..r6 (training rounds)
    by_slot = collections.defaultdict(list)
    for pl, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') IN ('r1','r2','r3','r4','r5','r6_argon','20261017')"
    ):
        p = json.loads(pl)
        if p.get("dup_of") or p.get("arm") == "dup":
            continue
        v = where(os.path.join(p["folder"], p["name"] + ".png"))
        if not v:
            continue
        T = [t.replace("_", " ").strip() for t in tags_of(p["text"]) if t.strip()]
        cast = p.get("cast", "pair" if "1boy" in T else "solo")
        if v == "trash":
            fail_raw.append((cast, T, None, "v3_trash"))
        if "slot" in p:
            by_slot[(p["round"], p["slot"], cast)].append((v, T))

    for (_, _, cast), items in by_slot.items():
        keeps = [set(T) for v, T in items if v == "keep"]
        if not keeps:
            continue
        union_keep = set().union(*keeps)
        for v, T in items:
            if v in ("trash", "pass"):
                culprits = [t for t in T if t not in union_keep and t not in CAST_TAGS]
                if len(culprits) >= 2:
                    fail_raw.append((cast, T, culprits, f"slot_{v}"))

    # 4b. week1 user trash & high-confidence judge fails
    w1_rows = con.execute("""
        SELECT p.text,
          (SELECT value FROM label WHERE render_id = r.id AND source = 'judge'),
          (SELECT value FROM label WHERE render_id = r.id AND source = 'user:batch'),
          (SELECT value FROM label WHERE render_id = r.id AND source = 'user:feed')
        FROM render r JOIN prompt p ON p.id = r.prompt_id WHERE r.source = 'week1'
    """).fetchall()
    w1_fails = []
    for text, judge, ub, uf in w1_rows:
        user = ub or uf
        T = [t.replace("_", " ").strip() for t in tags_of(text) if t.strip()]
        cast = "pair" if "1boy" in T else "solo"
        if user == "trash":
            fail_raw.append((cast, T, None, "w1_trash"))
        elif judge == "fail":
            w1_fails.append((cast, T, None, "w1_fail"))
    rng = random.Random(901)
    rng.shuffle(w1_fails)
    fail_raw.extend(w1_fails[:2500])

    # Build unified vocabulary across Danbooru + TS + Keep
    tag_counter = collections.Counter()
    for _, T in danbooru_raw:
        tag_counter.update(t for t in set(T) if t not in CAST_TAGS)
    for _, T in ts_raw:
        tag_counter.update(t for t in set(T) if t not in CAST_TAGS)
    for _, T, _ in keep_raw:
        tag_counter.update(t for t in set(T) if t not in CAST_TAGS)

    vocab = sorted(t for t, c in tag_counter.items() if c >= MIN_TAG)
    fac = Facets(vocab)
    refine_facets(fac)

    corpus = []
    for cast, T in danbooru_raw:
        L = suite_line(fac, cast, T, "danbooru")
        if L:
            corpus.append(L)
    for cast, T in ts_raw:
        L = suite_line(fac, cast, T, "ts")
        if L:
            corpus.append(L)
    for cast, T, orig in keep_raw:
        sp = "keep_hold_r78" if orig in HOLD_ROUNDS else "keep"
        L = suite_line(fac, cast, T, sp, origin=orig)
        if L:
            corpus.append(L)
    for cast, T, culprits, orig in fail_raw:
        L = suite_line(fac, cast, T, "fail", origin=orig, culprits=culprits)
        if L:
            corpus.append(L)

    os.makedirs(SUITE_DIR, exist_ok=True)
    full_vocab = SPECIAL + GIVEN + vocab
    comp_meta = build_comp_tables(full_vocab, [L for L in corpus if L["split"] in ("danbooru", "ts", "keep")])

    split_counts = collections.Counter(L["split"] for L in corpus)
    json.dump({
        "vocab": full_vocab,
        "comp_meta": comp_meta,
        "step_names": {k: [s for s, _ in v] for k, v in TREES.items()},
        "split_counts": dict(split_counts),
        "corpus": corpus,
    }, open(os.path.join(SUITE_DIR, "corpus.json"), "w", encoding="utf-8"), ensure_ascii=False)
    print(f"Built Multi-LoRA suite corpus in {SUITE_DIR}: vocab={len(full_vocab)}, splits={dict(split_counts)}",
          flush=True)


class LoRAAdapter(nn.Module):
    """Low-rank adapter (r=24) attached to Transformer layers, Compositional Embeddings, and Output projection."""
    def __init__(self, V, dim=384, layers=6, r=24):
        super().__init__()
        self.r = r
        self.scale = 1.0 / math.sqrt(r)
        self.layer_A = nn.ParameterList([nn.Parameter(torch.randn(dim, r) * 0.02) for _ in range(layers)])
        self.layer_B = nn.ParameterList([nn.Parameter(torch.zeros(r, dim)) for _ in range(layers)])
        self.emb_A = nn.Parameter(torch.randn(dim, r) * 0.02)
        self.emb_B = nn.Parameter(torch.zeros(r, dim))
        self.out_A = nn.Parameter(torch.randn(dim, r) * 0.02)
        self.out_B = nn.Parameter(torch.zeros(r, V))

    def emb_delta(self, w_comp):
        return ((w_comp @ self.emb_A) @ self.emb_B) * self.scale

    def layer_delta(self, l_idx, h):
        return ((h @ self.layer_A[l_idx]) @ self.layer_B[l_idx]) * self.scale

    def out_delta(self, h):
        return ((h @ self.out_A) @ self.out_B) * self.scale


class MultiLoRAGPT(nn.Module):
    """Pure Danbooru Base Transformer (6L, 384d, 6H, Compositional Tag Embeddings) + Modular LoRAs."""
    def __init__(self, V, comp_meta, dim=384, layers=6, heads=6, dropout=0.1, r=24):
        super().__init__()
        self.V = V
        self.dim = dim
        self.n_layers = layers
        self.tok = nn.Embedding(V, dim)
        self.pos = nn.Embedding(CTX, dim)
        sub_dim = dim // 3
        self.head_emb = nn.Embedding(comp_meta["n_heads"], sub_dim)
        self.mod_emb = nn.Embedding(comp_meta["n_mods"], sub_dim, padding_idx=0)
        self.facet_emb = nn.Embedding(comp_meta["n_facets"], sub_dim)
        self.comp_proj = nn.Linear(3 * sub_dim, dim, bias=False)
        self.comp_gate = nn.Parameter(torch.tensor(0.25))
        self.struct_emb = nn.Embedding(comp_meta["n_facets"], dim)

        self.register_buffer("head_ids", torch.tensor(comp_meta["head_ids"], dtype=torch.long))
        self.register_buffer("mod1_ids", torch.tensor(comp_meta["mod1_ids"], dtype=torch.long))
        self.register_buffer("mod2_ids", torch.tensor(comp_meta["mod2_ids"], dtype=torch.long))
        self.register_buffer("facet_ids", torch.tensor(comp_meta["facet_ids"], dtype=torch.long))

        self.blocks = nn.ModuleList([
            nn.TransformerEncoderLayer(dim, heads, 4 * dim, dropout, batch_first=True, norm_first=True)
            for _ in range(layers)
        ])
        self.norm = nn.LayerNorm(dim)
        self.register_buffer("mask", torch.triu(torch.full((CTX, CTX), float("-inf")), 1))

        self.loras = nn.ModuleDict({
            "ts": LoRAAdapter(V, dim, layers, r),
            "keep": LoRAAdapter(V, dim, layers, r),
            "fail": LoRAAdapter(V, dim, layers, r),
        })
        self.weights = {"ts": 0.0, "keep": 0.0, "fail": 0.0}
        self.frozen = None

    def set_lora_weights(self, ts=0.0, keep=0.0, fail=0.0):
        self.weights = {"ts": float(ts), "keep": float(keep), "fail": float(fail)}
        self.frozen = None

    def freeze_for_generation(self):
        """Generation only (no training, LoRA weights fixed): the tag embedding matrix and its LoRA deltas, which
        forward() otherwise rebuilds at every step, are built once. The same logits; a lora_keep prompt on the CPU
        10.0 -> 1.6 s (2026-11-03). set_lora_weights() lets them go."""
        with torch.no_grad():
            w_base = self._base_comp_weight()
            w_eff = w_base
            for k in ("ts", "keep"):
                if self.weights[k] != 0.0:
                    w_eff = w_eff + self.weights[k] * self.loras[k].emb_delta(w_base)
        self.frozen = (w_base, w_eff)

    def freeze_base_only_lora(self, active_lora):
        for name, p in self.named_parameters():
            p.requires_grad = name.startswith(f"loras.{active_lora}.")

    def freeze_loras_only_base(self):
        for name, p in self.named_parameters():
            p.requires_grad = not name.startswith("loras.")

    def _base_comp_weight(self):
        c = torch.cat([
            self.head_emb(self.head_ids),
            self.mod_emb(self.mod1_ids) + self.mod_emb(self.mod2_ids),
            self.facet_emb(self.facet_ids),
        ], dim=-1)
        return self.tok.weight + torch.tanh(self.comp_gate) * self.comp_proj(c)

    def tag_embeddings(self):
        with torch.no_grad():
            w = self._base_comp_weight()
            for k in ("ts", "keep"):
                wk = self.weights.get(k, 0.0)
                if wk != 0.0:
                    w = w + wk * self.loras[k].emb_delta(w)
            return w.detach()

    def _run_stream(self, x, w_base, adapter_weights, w_eff=None):
        n = x.shape[1]
        if w_eff is None:
            w_eff = w_base
            for k, wk in adapter_weights.items():
                if wk != 0.0:
                    w_eff = w_eff + wk * self.loras[k].emb_delta(w_base)
        h = (
            w_eff[x]
            + self.pos(torch.arange(n, device=x.device))
            + self.struct_emb(self.facet_ids[x])
        )
        m = self.mask[:n, :n]
        for l_idx, blk in enumerate(self.blocks):
            h_blk = blk(h, src_mask=m, is_causal=True)
            for k, wk in adapter_weights.items():
                if wk != 0.0:
                    h_blk = h_blk + wk * self.loras[k].layer_delta(l_idx, h)
            h = h_blk
        h = self.norm(h)
        logits = torch.matmul(h, w_eff.t())
        for k, wk in adapter_weights.items():
            if wk != 0.0:
                logits = logits + wk * self.loras[k].out_delta(h)
        return logits, h

    def forward(self, x):
        w_base, w_eff = self.frozen or (self._base_comp_weight(), None)
        w_ts = self.weights.get("ts", 0.0)
        w_keep = self.weights.get("keep", 0.0)
        w_fail = self.weights.get("fail", 0.0)

        pos_weights = {}
        if w_ts != 0.0:
            pos_weights["ts"] = w_ts
        if w_keep != 0.0:
            pos_weights["keep"] = w_keep

        logits_pos, h_pos = self._run_stream(x, w_base, pos_weights, w_eff)
        if w_fail > 0.0:
            # Evaluate the failure adapter delta on the current hidden state & embedding
            delta_fail = self.loras["fail"].out_delta(h_pos)
            delta_keep = self.loras["keep"].out_delta(h_pos) if w_keep > 0.0 else 0.0
            # Suppress tokens that LoRA_fail boosts higher than LoRA_keep in this context
            logits_pos = logits_pos - w_fail * F.relu(delta_fail - 0.5 * delta_keep)
        elif w_fail < 0.0:
            # Used when training LoRA_fail directly (w_fail = -1.0 means forward only LoRA_fail)
            logits_fail, _ = self._run_stream(x, w_base, {"fail": 1.0})
            return logits_fail
        return logits_pos


def encode_fail_line(line, ix, rng):
    """Encode a failure line for LoRA_fail training: if `culprits` (tags in y_neg but not in same-seed y_keep)
    are known, mask out all innocent shared tags (`skip`) so LoRA_fail learns ONLY the culprit failure tokens
    conditioned on the full scene context!"""
    ids, skip = encode(line, ix, rng, given_p=0.0, arch="r8")
    culprits = line.get("culprits")
    if culprits:
        culprit_ids = {ix[t] for t in culprits if t in ix}
        eos_id = ix["<eos>"]
        for pos_j, tok_id in enumerate(ids):
            if pos_j >= 5 and tok_id != eos_id and tok_id not in culprit_ids:
                skip.add(pos_j)
    return ids, skip


def make_batches(items, pad, dev, size=64):
    for k in range(0, len(items), size):
        chunk = items[k:k + size]
        L = max(len(s) for s, _ in chunk)
        x = torch.full((len(chunk), L), pad, dtype=torch.long)
        no = torch.zeros((len(chunk), L), dtype=torch.bool)
        for i, (s, skip) in enumerate(chunk):
            x[i, :len(s)] = torch.tensor(s)
            for j in skip:
                if 0 < j < len(s):
                    no[i, j - 1] = True
        yield x.to(dev), no.to(dev)


def loss_of(net, x, no, pad):
    logits = net(x[:, :-1])
    y = x[:, 1:].clone()
    y[y == pad] = -100
    y[:, :4] = -100
    y[no[:, :-1]] = -100
    return F.cross_entropy(logits.reshape(-1, logits.shape[-1]), y.reshape(-1), ignore_index=-100)


def train_lora(net, name, corpus, tr_idx, va_idx, ix, pad, dev, rng, w_cfg, is_fail, max_ep, lr):
    """One LoRA on the frozen base (train_all stage 2; lora_retrain.py): AdamW, early stop after 5 epochs without a
    better held-out loss. The best epoch's adapter weights and its held-out loss."""
    net.set_lora_weights(**w_cfg)
    net.freeze_base_only_lora(name)
    params = [p for p in net.parameters() if p.requires_grad]
    opt = torch.optim.AdamW(params, lr=lr, weight_decay=1e-2)
    enc_fn = encode_fail_line if is_fail else (lambda L, ix_, r_: encode(L, ix_, r_, 0.25, "r8"))
    va_fn = encode_fail_line if is_fail else (lambda L, ix_, r_: encode(L, ix_, r_, 0.0, "r8"))
    va_items = [va_fn(corpus[i], ix, random.Random(i)) for i in va_idx]
    best_val = None
    best_ep = 0
    best_lora_sd = None
    for ep in range(max_ep):
        net.train()
        tr_items = [enc_fn(corpus[i], ix, rng) for i in tr_idx]
        rng.shuffle(tr_items)
        tot, n = 0.0, 0
        for x, no in make_batches(tr_items, pad, dev, 64):
            loss = loss_of(net, x, no, pad)
            opt.zero_grad()
            loss.backward()
            torch.nn.utils.clip_grad_norm_(params, 1.0)
            opt.step()
            tot += float(loss.detach()) * len(x)
            n += len(x)
        net.eval()
        with torch.no_grad():
            vl = sum(float(loss_of(net, x, no, pad)) * len(x) for x, no in make_batches(va_items, pad, dev, 128))
            vloss = vl / len(va_items)
        mark = ""
        if best_val is None or vloss < best_val:
            best_val = vloss
            best_ep = ep + 1
            mark = "  best"
            best_lora_sd = {k: v.detach().cpu().clone() for k, v in net.loras[name].state_dict().items()}
        print(f"[LoRA_{name}] ep {ep + 1:2d}: train {tot / n:.3f}  val {vloss:.3f} (ppl {math.exp(vloss):.1f}){mark}",
              flush=True)
        if ep + 1 - best_ep >= 5:
            break
    return best_lora_sd, best_val


def train_all(_args=None):
    """1) Train Base on pure Danbooru (danbooru split)
       2) Freeze Base and train LoRA_ts on tag screening (ts split)
       3) Freeze Base and train LoRA_keep on pure _Keep (keep split, visual back-translation deleted)
       4) Freeze Base and train LoRA_fail on failure cases (fail split with culprit-token masking)"""
    data_path = os.path.join(SUITE_DIR, "corpus.json")
    if not os.path.exists(data_path):
        build_suite()
    data = json.load(open(data_path, encoding="utf-8"))
    vocab = data["vocab"]
    comp_meta = data["comp_meta"]
    corpus = data["corpus"]
    ix = {t: i for i, t in enumerate(vocab)}
    pad = ix["<pad>"]
    dev = "cuda" if torch.cuda.is_available() else "cpu"

    rng = random.Random(42)
    by_split = collections.defaultdict(list)
    for i, L in enumerate(corpus):
        by_split[L["split"]].append(i)
    for sp in by_split:
        rng.shuffle(by_split[sp])

    dan_tr = by_split["danbooru"][int(0.05 * len(by_split["danbooru"])):]
    dan_va = by_split["danbooru"][:int(0.05 * len(by_split["danbooru"]))]

    ts_tr = by_split["ts"][int(0.05 * len(by_split["ts"])):]
    ts_va = by_split["ts"][:int(0.05 * len(by_split["ts"]))]

    kp_tr = by_split["keep"][int(0.05 * len(by_split["keep"])):]
    kp_va = by_split["keep"][:int(0.05 * len(by_split["keep"]))]

    fl_tr = by_split["fail"][int(0.05 * len(by_split["fail"])):]
    fl_va = by_split["fail"][:int(0.05 * len(by_split["fail"]))]

    net = MultiLoRAGPT(len(vocab), comp_meta).to(dev)
    suite_ckpt = os.path.join(SUITE_DIR, "best.pt")

    # Stage 1: Train Pure Danbooru Base Model (22 epochs with patience 5)
    base_ckpt = os.path.join(SUITE_DIR, "base_only.pt")
    if os.path.exists(base_ckpt):
        st = torch.load(base_ckpt, map_location=dev, weights_only=False)
        net.load_state_dict(st["model"], strict=False)
        print(f"Loaded pre-trained Danbooru Base from {base_ckpt} (val NLL {st['held_out']:.3f})", flush=True)
    else:
        print(f"=== Stage 1: Training Pure Danbooru Base ({len(dan_tr)} train, {len(dan_va)} val) ===", flush=True)
        net.set_lora_weights(0.0, 0.0, 0.0)
        net.freeze_loras_only_base()
        no_decay_ids = {
            id(net.tok.weight), id(net.pos.weight),
            id(net.head_emb.weight), id(net.mod_emb.weight),
            id(net.facet_emb.weight), id(net.struct_emb.weight),
        }
        decay_p = [p for p in net.parameters() if p.requires_grad and id(p) not in no_decay_ids and p.ndim >= 2]
        nodec_p = [p for p in net.parameters() if p.requires_grad and (id(p) in no_decay_ids or p.ndim < 2)]
        opt = torch.optim.AdamW([
            {"params": decay_p, "weight_decay": 0.05},
            {"params": nodec_p, "weight_decay": 0.0},
        ], lr=6e-4)
        best_val = None
        best_ep = 0
        va_items = [encode(corpus[i], ix, random.Random(i), 0.0, "r8") for i in dan_va]
        for ep in range(22):
            net.train()
            tr_items = [encode(corpus[i], ix, rng, 0.3, "r8") for i in dan_tr]
            rng.shuffle(tr_items)
            tot, n = 0.0, 0
            for x, no in make_batches(tr_items, pad, dev, 64):
                loss = loss_of(net, x, no, pad)
                opt.zero_grad()
                loss.backward()
                torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
                opt.step()
                tot += float(loss.detach()) * len(x)
                n += len(x)
            net.eval()
            with torch.no_grad():
                vl = sum(float(loss_of(net, x, no, pad)) * len(x) for x, no in make_batches(va_items, pad, dev, 128))
                vloss = vl / len(va_items)
            mark = ""
            if best_val is None or vloss < best_val:
                best_val = vloss
                best_ep = ep + 1
                mark = "  best"
                save_atomic({"model": net.state_dict(), "vocab": vocab, "held_out": vloss, "epoch": ep + 1}, base_ckpt)
            print(f"[Danbooru Base] ep {ep + 1:2d}: train {tot / n:.3f}  val {vloss:.3f} (ppl {math.exp(vloss):.1f}){mark}",
                  flush=True)
            if ep + 1 - best_ep >= 5:
                break
        st = torch.load(base_ckpt, map_location=dev, weights_only=False)
        net.load_state_dict(st["model"])

    # Stage 2: Train Modular LoRAs (ts, keep, fail) on top of Frozen Danbooru Base
    lora_tasks = [
        ("ts",   ts_tr, ts_va, {"ts": 1.0, "keep": 0.0, "fail": 0.0}, False, 20, 1.5e-3),
        ("keep", kp_tr, kp_va, {"ts": 0.0, "keep": 1.0, "fail": 0.0}, False, 20, 1.5e-3),
        ("fail", fl_tr, fl_va, {"ts": 0.0, "keep": 0.0, "fail": -1.0}, True, 15, 1.5e-3),
    ]

    for name, tr_idx, va_idx, w_cfg, is_fail, max_ep, lr in lora_tasks:
        print(f"\n=== Stage 2.{name}: Training LoRA_{name} ({len(tr_idx)} train, {len(va_idx)} val) on Frozen Base ===",
              flush=True)
        best_lora_sd, best_val = train_lora(net, name, corpus, tr_idx, va_idx, ix, pad, dev, rng, w_cfg, is_fail,
                                            max_ep, lr)
        if best_lora_sd is not None:
            net.loras[name].load_state_dict(best_lora_sd)
            torch.save(best_lora_sd, os.path.join(SUITE_DIR, f"lora_{name}.pt"))

    # Save unified Multi-LoRA checkpoint compatible with evaluation & generation
    net.set_lora_weights(ts=0.6, keep=0.8, fail=0.6)
    save_atomic({
        "model": net.state_dict(),
        "vocab": vocab,
        "arch": "r8_lora",
        "arch_meta": comp_meta,
        "held_out": best_val,
        "epoch": 1,
    }, suite_ckpt)
    print(f"\nSaved complete Multi-LoRA suite to {suite_ckpt}", flush=True)


def evaluate_suite(_args=None):
    """Comprehensive Offline Feasibility Evaluation (Zero GPU Rendering):
      1. Held-out Perplexity Grid across (w_ts, w_keep) on tag screening, folder _Keep, and unseen r7+r8 Keeps
      2. Unseen r7 & r8 Same-Seed Paired Slot Discrimination (Keep vs Trash & Keep vs Pass)
      3. Offline Prompt Generation Benchmark (300 Solo + 300 Pair prompts per configuration)"""
    from finalize import finalize
    from plausible import get as plaus
    from v3.evalround import her
    from v3.failure_ml import MODEL_PATH as CRITIC_PATH, FailurePreferenceCritic, fit_all as fit_critic

    if not os.path.exists(CRITIC_PATH):
        fit_critic()
    critic = FailurePreferenceCritic(CRITIC_PATH)

    data = json.load(open(os.path.join(SUITE_DIR, "corpus.json"), encoding="utf-8"))
    vocab = data["vocab"]
    comp_meta = data["comp_meta"]
    corpus = data["corpus"]
    ix = {t: i for i, t in enumerate(vocab)}
    pad = ix["<pad>"]
    dev = "cuda" if torch.cuda.is_available() else "cpu"

    st = torch.load(os.path.join(SUITE_DIR, "best.pt"), map_location=dev, weights_only=False)
    net = MultiLoRAGPT(len(vocab), comp_meta).to(dev)
    net.load_state_dict(st["model"])
    net.eval()

    rng = random.Random(42)
    by_split = collections.defaultdict(list)
    for i, L in enumerate(corpus):
        by_split[L["split"]].append(i)
    for sp in by_split:
        rng.shuffle(by_split[sp])

    ts_va = by_split["ts"][:int(0.05 * len(by_split["ts"]))]
    kp_va = by_split["keep"][:int(0.05 * len(by_split["keep"]))]
    r78_kp = by_split["keep_hold_r78"]

    ts_items = [encode(corpus[i], ix, random.Random(i), 0.0, "r8") for i in ts_va]
    kp_items = [encode(corpus[i], ix, random.Random(i), 0.0, "r8") for i in kp_va]
    r78_items = [encode(corpus[i], ix, random.Random(i), 0.0, "r8") for i in r78_kp]

    print("\n====================================================================================")
    print("1. Held-Out NLL & Perplexity across (w_ts, w_keep) Weight Combinations")
    print("====================================================================================")
    print(f"{'Configuration':32s} | {'w_ts':>4s} {'w_kp':>4s} | {'TS Hold NLL':>12s} | {'Keep Hold NLL':>13s} | {'Unseen r7+r8 Keep NLL':>21s}")
    configs = [
        ("Danbooru Base Only",           0.0, 0.0),
        ("Base + LoRA_ts Only",          1.0, 0.0),
        ("Base + LoRA_keep Only",        0.0, 1.0),
        ("Base + 0.7 TS + 0.3 Keep",     0.7, 0.3),
        ("Base + 0.5 TS + 0.5 Keep",     0.5, 0.5),
        ("Base + 0.3 TS + 0.7 Keep",     0.3, 0.7),
        ("Base + 0.2 TS + 0.8 Keep",     0.2, 0.8),
        ("Base + 0.4 TS + 0.8 Keep",     0.4, 0.8),
    ]
    with torch.no_grad():
        for label, w_ts, w_kp in configs:
            net.set_lora_weights(ts=w_ts, keep=w_kp, fail=0.0)
            l_ts = sum(float(loss_of(net, x, no, pad)) * len(x) for x, no in make_batches(ts_items, pad, dev, 128)) / len(ts_items)
            l_kp = sum(float(loss_of(net, x, no, pad)) * len(x) for x, no in make_batches(kp_items, pad, dev, 128)) / len(kp_items)
            l_78 = sum(float(loss_of(net, x, no, pad)) * len(x) for x, no in make_batches(r78_items, pad, dev, 128)) / max(len(r78_items), 1)
            print(f"{label:32s} | {w_ts:4.1f} {w_kp:4.1f} | {l_ts:6.3f} ({math.exp(l_ts):4.1f}) | "
                  f"{l_kp:6.3f} ({math.exp(l_kp):4.1f})  | {l_78:6.3f} (ppl {math.exp(l_78):4.1f})")

    # 2. Real Ground-Truth Unseen r7 + r8 Identical-Seed Paired Slot Discrimination
    print("\n====================================================================================")
    print("2. Unseen r7 + r8 Same-Seed Paired Slot Win-Rate (Real User Labels, Zero Rendering)")
    print("====================================================================================")
    from hierarchy import line_stage
    from treegen import rating as rate_fn
    from v3.failure_ml import load_all_datasets, mine_toxic_pairs, predict_rows, train_critic as train_eval_critic
    from v3.risk import PairRisk, Risk
    all_rows = load_all_datasets()
    tr_r = [r for r in all_rows if r["round"] not in ("r7", "r8")]
    te_r = [r for r in all_rows if r["round"] in ("r7", "r8")]
    c_counts = collections.Counter(t for r in tr_r for t in set(r["tags"]))
    c_vocab = ["<pad>"] + sorted(t for t, c in c_counts.items() if c >= 3)
    c_tox = mine_toxic_pairs(tr_r, min_trash=3)
    c_net, _ = train_eval_critic(tr_r, c_vocab, epochs=14, device=dev)
    c_probs = predict_rows(c_net, te_r, c_vocab, toxic_pairs=c_tox, device="cpu")

    # Compute per-prompt token NLL under Base, Base+TS+Keep, and Base+TS+Keep-Fail
    step_lookup = collections.defaultdict(collections.Counter)
    for L in corpus:
        if L["split"] in ("danbooru", "ts", "keep"):
            for t, s in zip(L["tags"], L["steps"]):
                step_lookup[(L["rating"], t)][s] += 1
    step_of_tag = {k: c.most_common(1)[0][0] for k, c in step_lookup.items()}

    te_items = []
    for idx_r, r in enumerate(te_r):
        rt = rate_fn(r["all"])
        st_g = line_stage(r["all"]) if rt == "nsfw" else None
        tags_k = [t for t in r["tags"] if t in ix][:45]
        if not tags_k:
            tags_k = [vocab[8]]
        steps_k = [step_of_tag.get((rt, t), 2) for t in tags_k]
        line_r = {"cast": r["cast"], "rating": rt, "stage": st_g, "tags": tags_k, "steps": steps_k}
        te_items.append(encode(line_r, ix, random.Random(idx_r), 0.0, "r8"))

    def per_item_nll(w_ts, w_kp, w_fl):
        net.set_lora_weights(ts=w_ts, keep=w_kp, fail=w_fl)
        nlls = []
        with torch.no_grad():
            for x, no in make_batches(te_items, pad, dev, 128):
                logits = net(x[:, :-1])
                y = x[:, 1:].clone()
                y[y == pad] = -100
                y[:, :4] = -100
                y[no[:, :-1]] = -100
                ce = F.cross_entropy(logits.reshape(-1, logits.shape[-1]), y.reshape(-1), ignore_index=-100, reduction="none")
                ce = ce.reshape(x.shape[0], -1)
                valid = (y != -100).float()
                row_nll = (ce * valid).sum(dim=1) / valid.sum(dim=1).clamp(min=1.0)
                nlls.extend(row_nll.cpu().tolist())
        return np.array(nlls)

    nll_base = per_item_nll(0.0, 0.0, 0.0)
    nll_pos = per_item_nll(0.3, 0.7, 0.0)
    nll_contrast = per_item_nll(0.3, 0.7, 0.6)
    # LoRA log-likelihood gain over Pure Danbooru Base (removes length bias!)
    ll_gain_pos = nll_base - nll_pos
    ll_gain_contrast = nll_base - nll_contrast

    rk_leg, prk_leg = Risk(), PairRisk()
    leg_tr = np.array([prk_leg.score(r["all"]) if r["cast"] == "pair" else rk_leg.score(r["all"])["trash"] for r in te_r])

    p_clip = np.clip(c_probs, 1e-5, 1.0 - 1e-5)
    z_c = np.log(p_clip / (1.0 - p_clip))
    ml_util = z_c[:, 2] - 1.2 * z_c[:, 1] - 0.3 * z_c[:, 0]
    full_util = ml_util + 1.5 * ll_gain_contrast

    by_slot = collections.defaultdict(list)
    for idx_r, r in enumerate(te_r):
        if r.get("slot") is not None:
            by_slot[(r["round"], r["slot"], r["cast"])].append(idx_r)

    scorers = [
        ("Legacy risk.py",                        -leg_tr),
        ("Multi-LoRA (TS+Keep) LL Gain",          ll_gain_pos),
        ("Multi-LoRA (TS+Keep - Fail) LL Gain",   ll_gain_contrast),
        ("FailurePreferenceML Critic",            ml_util),
        ("Full System (Multi-LoRA + ML Critic)",  full_util),
    ]
    for comp_label, neg_fn in (("Keep vs Trash (same seed)", lambda r: r["trash"] == 1),
                               ("Keep vs Pass  (same seed)", lambda r: r["keep"] == 0 and r["trash"] == 0)):
        print(f"\n--- {comp_label} ---")
        for sc_name, sc_vec in scorers:
            res_str = []
            for cast in ("solo", "pair", "all"):
                wins, tot_p = 0.0, 0
                for (_, _, c), idxs in by_slot.items():
                    if cast != "all" and c != cast:
                        continue
                    kps = [i for i in idxs if te_r[i]["keep"] == 1]
                    ngs = [i for i in idxs if neg_fn(te_r[i])]
                    for ik in kps:
                        for ineg in ngs:
                            tot_p += 1
                            if sc_vec[ik] > sc_vec[ineg]:
                                wins += 1.0
                            elif sc_vec[ik] == sc_vec[ineg]:
                                wins += 0.5
                res_str.append(f"{cast}: {100*wins/max(tot_p,1):5.1f}% (n={tot_p})")
            print(f"  {sc_name:38s} | " + " | ".join(res_str))

    # 3. Offline Prompt Generation Simulation (Zero GPU Rendering)
    print("\n====================================================================================")
    print("3. Offline Generation Benchmark (80 Solo + 80 Pair Prompts per Arm, Zero Rendering)")
    print("====================================================================================")
    from v3.produce import Producer
    P_plaus = plaus()

    critic_map = critic.map_to_target_vocab(vocab)
    r6_prod = Producer(random.Random(77), state=None, model_dir=os.path.join(DATA, "lm_r6_argon"), algo="base", device=dev)
    gen_lora = Producer(random.Random(77), state=None, model_dir=os.path.join(DATA, "lm_r8_DM"), algo="base", device=dev).gen
    by_cast = {"solo": [], "pair": []}
    for k, L in enumerate(corpus):
        if L["split"] in ("ts", "keep"):
            by_cast[L["cast"]].append(L)

    mine_tags = {t for L in corpus if L["split"] in ("ts", "keep") for t in L["tags"]}
    mine_pairs = set()
    for L in corpus:
        if L["split"] in ("ts", "keep"):
            S = sorted(set(L["tags"]))
            for i in range(len(S)):
                for j in range(i + 1, len(S)):
                    mine_pairs.add((S[i], S[j]))

    from genders import danbooru_dict
    from tag_policy import is_defect, is_disliked
    from finalize import program
    cat, _ = danbooru_dict()
    banned = set()
    for p in program():
        if p["tree"].get("do") == "drop" and p["site"][0] == p["site"][1]:
            banned |= set(p["tree"]["tags"])
    never_mask = np.array([
        t.startswith("<") or cat.get(t.replace(" ", "_"), cat.get(t)) in (3, 4)
        or "(cosplay)" in t or is_defect(t) or is_disliked(t) or t in banned
        for t in vocab
    ])
    never_mask[ix["<eos>"]] = False
    outside_mask = np.array([not t.startswith("<") and t not in mine_tags for t in vocab])
    outside_other = outside_mask & np.array([bool("another" in t or "other's" in t or "partner" in t) for t in vocab])
    from v3.gen import BASE as GEN_BASE, CUM, NSFW_WARDROBE
    cum_mask = np.array([bool(CUM.search(t)) and t != "cum on penis" for t in vocab])

    def sample_one_lora(cast, rng_s, w_ts, w_keep, w_fail, w_ml_step, use_ml_selector, n_cand=5, novel_bonus=0.0):
        net.set_lora_weights(ts=w_ts, keep=w_keep, fail=w_fail)
        drafts = []
        for _ in range(n_cand):
            L = rng_s.choice(by_cast[cast])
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
                (chosen if t in ix else unknown).append(t)
            ids = [ix[t] for t in head + chosen]
            mask = never_mask.copy()
            if L["stage"] is not None and L["stage"] < 2:
                mask |= cum_mask
            for t in chosen:
                mask[ix[t]] = True
            if cast == "solo":
                mask |= outside_other
            n_out = 0
            while len(chosen) < len(L["tags"]) and len(ids) < CTX:
                with torch.no_grad():
                    logits = net(torch.tensor([ids], device=dev))[0, -1].float().cpu().numpy()
                if w_ml_step > 0.0:
                    d_tr, d_kp = critic.marginal_step_delta(chosen, critic_map, is_pair=(cast == "pair"))
                    logits = logits - w_ml_step * np.maximum(d_tr, 0.0) + 0.15 * w_ml_step * np.maximum(d_kp, 0.0)
                if n_out < 2 and novel_bonus > 0.0:
                    logits[outside_mask] += novel_bonus
                elif n_out >= 2:
                    logits[outside_mask] = -np.inf
                logits[mask] = -np.inf
                for _ in range(48):
                    p = np.exp(logits - logits.max())
                    p /= p.sum()
                    order = np.argsort(-p)
                    keep_k = order[: max(1, int(np.searchsorted(np.cumsum(p[order]), 0.95)) + 1)]
                    q = p[keep_k] / p[keep_k].sum()
                    k = int(keep_k[min(int(np.searchsorted(np.cumsum(q), rng_s.random() * q.sum())), len(keep_k) - 1)])
                    tag = vocab[k]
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
                n_out += bool(outside_mask[k])
            raw_T = base + unknown + chosen
            fin_T = finalize(raw_T)
            drafts.append((raw_T, fin_T))

        if use_ml_selector:
            def sel_score(d):
                _, fin_T = d
                cs = critic.score(fin_T)
                return cs["logit_keep"] - 1.4 * cs["logit_trash"] - 0.6 * math.log(max(cs["fail"], 1e-4))
            return max(drafts, key=sel_score)
        else:
            from v3.risk import PairRisk, Risk
            rk, prk = Risk(), PairRisk()
            def leg_score(d):
                _, fin_T = d
                r = rk.score(fin_T)
                tr = prk.score(fin_T) if cast == "pair" else r["trash"]
                return math.log(max((1 - r["fail"]) * (1 - tr), 1e-6))
            return max(drafts, key=leg_score)

    def sample_r6_baseline(cast, _r):
        from v3.risk import PairRisk, Risk
        rk, prk = Risk(), PairRisk()
        drafts = []
        for _ in range(5):
            raw_T = r6_prod.gen.one(cast)
            fin_T = finalize(raw_T)
            r = rk.score(fin_T)
            tr = prk.score(fin_T) if cast == "pair" else r["trash"]
            sc = math.log(max((1 - r["fail"]) * (1 - tr), 1e-6))
            drafts.append((sc, raw_T, fin_T))
        _, raw_w, fin_w = max(drafts, key=lambda x: x[0])
        return raw_w, fin_w

    sim_arms = [
        ("r6_argon (Baseline)",             sample_r6_baseline),
        ("Base + TS(0.3) + Keep(0.7)",      lambda c, r_: sample_one_lora(c, r_, 0.3, 0.7, 0.0, 0.0, False, 5, 1.4)),
        ("Base+TS(0.3)+Keep(0.7)-Fail+ML",  lambda c, r_: sample_one_lora(c, r_, 0.3, 0.7, 0.6, 0.8, True, 5, 1.4)),
        ("Base+TS(0.7)+Keep(0.3)-Fail+ML",  lambda c, r_: sample_one_lora(c, r_, 0.7, 0.3, 0.6, 0.8, True, 5, 1.8)),
    ]

    print(f"{'Arm':32s} | {'Cast':4s} | {'ML_Keep%':>8s} | {'ML_Trash%':>9s} | {'ToxicPairs':>10s} | "
          f"{'Fixed%':>6s} | {'Plaus%':>6s} | {'NewTag%':>7s} | {'NewPair%':>8s}")
    for arm_name, fn in sim_arms:
        for cast in ("solo", "pair"):
            rng_sim = random.Random(2026)
            ml_keeps, ml_trashes, tox_counts, fixed_rates, plaus_rates, nt_rates, np_rates = [], [], [], [], [], [], []
            for _ in range(60):
                raw_T, fin_T = fn(cast, rng_sim)
                cs = critic.score(fin_T)
                ml_keeps.append(cs["keep"])
                ml_trashes.append(cs["trash"])
                tox_counts.append(cs["toxic_pairs"])
                fixed_rates.append(float(raw_T != fin_T))
                plaus_rates.append(float(P_plaus.plausible(fin_T)))
                S = sorted({t.replace("_", " ") for t in fin_T} - CAST_TAGS)
                nt_rates.append(float(any(t not in mine_tags for t in S)))
                P_l = [(S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S))
                       if S[i] in mine_tags and S[j] in mine_tags]
                np_rates.append(sum(x not in mine_pairs for x in P_l) / max(len(P_l), 1))
            print(f"{arm_name:32s} | {cast:4s} | {100*np.mean(ml_keeps):7.1f}% | {100*np.mean(ml_trashes):8.2f}% | "
                  f"{sum(tox_counts):10d} | {100*np.mean(fixed_rates):5.1f}% | {100*np.mean(plaus_rates):5.1f}% | "
                  f"{100*np.mean(nt_rates):6.1f}% | {100*np.mean(np_rates):7.1f}%", flush=True)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["build", "train-all", "eval"], default="eval", nargs="?")
    a = ap.parse_args()
    if a.cmd == "build":
        build_suite(a)
    elif a.cmd == "train-all":
        train_all(a)
    elif a.cmd == "eval":
        evaluate_suite(a)
