"""Stage 2 Offline Backbone & Embedding Benchmark (Zero Rendering, Zero Leakage).

Compares against unseen blind `r9 + r10` user verdicts and 100-prompt simulated batches:
  1) Anima Qwen3-0.6B renderer-aligned embeddings fused into `FailurePreferenceCritic` (`eval-critic`)
  2) Locally cached `KBlueLeaf/TIPO-500M` (Zero-Shot and Pure-PyTorch LoRA SFT + DPO) vs `MultiLoRAGPT` (`eval-tipo`)

Usage (use ComfyUI python_embeded which has torch+cu130, transformers, sentencepiece):
  "E:\\ComfyUI_windows_portable_nvidia\\python_embeded\\python.exe" -W ignore -m v3.backbone_bench all
"""
import argparse
import collections
import glob
import json
import math
import os
import random
import re
import sys
import time

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from v3.failure_ml import (  # noqa: E402
    MODEL_PATH as LIVE_CRITIC_PATH,
    FailurePreferenceCritic,
    InteractionCriticNet,
    _auc,
    load_all_datasets,
    mine_toxic_pairs,
    pack_tensors,
    scene_features,
    warmstart_linear_anchors,
)
from v3.lm import CAST_TAGS, GIVEN, SPECIAL, build_comp_tables, encode, refine_facets  # noqa: E402
from v3.lora_lm import MultiLoRAGPT, SUITE_DIR, seq_avg_logp, suite_line  # noqa: E402
from v3.lora_produce import MultiLoRAArmProducer  # noqa: E402
from v3.r10_round import Near  # noqa: E402
from v3.store import DATA, clean_raw_prompt, sha1  # noqa: E402

BENCH_DIR = os.path.join(DATA, "bench_stage2")
QWEN_WEIGHTS = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\models\text_encoders\qwen_3_06b_base.safetensors"
QWEN_TOKENIZER = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\comfy\text_encoders\qwen25_tokenizer"
PREV_SUITE = os.path.join(SUITE_DIR, "prev_20261104_0958")
TEST_ROUNDS = {"r9", "r10"}
EXCLUDED_FUTURE = {"20261104"}


def _save_json(path, obj):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(obj, f, ensure_ascii=False, indent=2)
    os.replace(tmp, path)


def _tipo_snapshot():
    snaps = glob.glob(
        os.path.join(os.environ["USERPROFILE"], ".cache", "huggingface", "hub", "models--KBlueLeaf--TIPO-500M", "snapshots", "*")
    )
    if not snaps:
        raise FileNotFoundError("TIPO-500M snapshot not found in local HuggingFace cache")
    return snaps[0]


# --------------------------------------------------------------------------------------
# 1. Qwen3-0.6B Embedding Extraction
# --------------------------------------------------------------------------------------
def load_qwen3_encoder(device="cuda"):
    from safetensors import safe_open
    from transformers import AutoTokenizer, Qwen3Config, Qwen3Model

    cfg = Qwen3Config(
        vocab_size=151936,
        hidden_size=1024,
        intermediate_size=3072,
        num_hidden_layers=28,
        num_attention_heads=16,
        num_key_value_heads=8,
        head_dim=128,
        rms_norm_eps=1e-6,
        rope_theta=1000000.0,
    )
    model = Qwen3Model(cfg)
    sd = {}
    with safe_open(QWEN_WEIGHTS, framework="pt") as f:
        for k in f.keys():
            nk = k[6:] if k.startswith("model.") else k
            sd[nk] = f.get_tensor(k)
    inc = model.load_state_dict(sd, strict=False)
    if inc.missing_keys:
        raise RuntimeError(f"Qwen3 missing keys: {inc.missing_keys[:5]}")
    model = model.to(dtype=torch.bfloat16, device=device).eval()
    tok = AutoTokenizer.from_pretrained(QWEN_TOKENIZER, local_files_only=True)
    if tok.pad_token_id is None:
        tok.pad_token_id = 151643
    tok.padding_side = "right"
    return model, tok


def _encode_texts(model, tok, texts, batch_size=256, max_length=64, device="cuda"):
    out = np.zeros((len(texts), 1024), dtype=np.float16)
    with torch.no_grad():
        for i in range(0, len(texts), batch_size):
            chunk = texts[i:i + batch_size]
            enc = tok(chunk, padding=True, truncation=True, max_length=max_length, return_tensors="pt").to(device)
            hs = model(**enc).last_hidden_state.float()
            mask = enc["attention_mask"].unsqueeze(-1).float()
            pooled = (hs * mask).sum(dim=1) / mask.sum(dim=1).clamp(min=1.0)
            pooled = F.normalize(pooled, p=2, dim=-1)
            out[i:i + len(chunk)] = pooled.cpu().numpy().astype(np.float16)
    return out


def run_qwen_embed(force=False):
    os.makedirs(BENCH_DIR, exist_ok=True)
    tag_npz = os.path.join(BENCH_DIR, "qwen3_tag_emb.npz")
    prompt_npz = os.path.join(BENCH_DIR, "qwen3_prompt_emb.npz")
    if os.path.exists(tag_npz) and os.path.exists(prompt_npz) and not force:
        print(f"[qwen-embed] using cached {tag_npz} and {prompt_npz}", flush=True)
        return tag_npz, prompt_npz

    rows = load_all_datasets()
    suite_corpus = json.load(open(os.path.join(SUITE_DIR, "corpus.json"), encoding="utf-8"))
    all_tags = sorted(
        {t for t in suite_corpus["vocab"] if not t.startswith("<")}
        | {t for r in rows for t in r["tags"]}
    )
    prompt_map = {}
    for r in rows:
        ptxt = ", ".join(r["all"])
        pid = sha1(ptxt)
        if pid not in prompt_map:
            prompt_map[pid] = ptxt
    pids = sorted(prompt_map.keys())
    ptexts = [prompt_map[k] for k in pids]

    print(f"[qwen-embed] encoding {len(all_tags)} unique tags and {len(ptexts)} unique prompts on CUDA ...", flush=True)
    t0 = time.time()
    model, tok = load_qwen3_encoder("cuda")
    if force or not os.path.exists(tag_npz):
        tag_emb = _encode_texts(model, tok, all_tags, batch_size=256, max_length=24, device="cuda")
        np.savez_compressed(tag_npz, tags=np.array(all_tags, dtype=object), emb=tag_emb)
    if force or not os.path.exists(prompt_npz):
        prompt_emb = _encode_texts(model, tok, ptexts, batch_size=128, max_length=96, device="cuda")
        np.savez_compressed(prompt_npz, pids=np.array(pids, dtype=object), emb=prompt_emb)
    del model
    torch.cuda.empty_cache()
    print(f"[qwen-embed] finished in {time.time() - t0:.1f}s", flush=True)
    return tag_npz, prompt_npz


# --------------------------------------------------------------------------------------
# 2. Experiment 1: Qwen3 Fusion inside FailurePreferenceCritic on Unseen r9 + r10
# --------------------------------------------------------------------------------------
class QwenTagFusionCritic(nn.Module):
    """C1: InteractionCriticNet + zero-runtime-overhead Qwen3 tag-mean & coherence residual."""
    def __init__(self, base_net, all_tag_qwen):
        super().__init__()
        self.base = base_net
        self.register_buffer("tag_qwen", torch.from_numpy(all_tag_qwen).float())  # (V_all, 1024)
        self.mlp = nn.Sequential(
            nn.Linear(1026, 64),
            nn.GELU(),
            nn.Dropout(0.2),
            nn.Linear(64, 3),
        )
        self.res_scale = nn.Parameter(torch.tensor(0.20))

    def forward(self, x_base, s, w1_flag=None, x_qwen=None):
        base_logits = self.base(x_base, s, w1_flag)
        qx = x_qwen if x_qwen is not None else x_base
        m = (qx > 0).unsqueeze(-1).float()
        e = self.tag_qwen[qx] * m
        cnt = m.sum(dim=1).clamp(min=1.0)
        mean_e = F.normalize(e.sum(dim=1) / cnt, p=2, dim=-1, eps=1e-6)
        # Pairwise semantic coherence: ||sum e||^2 - sum ||e||^2 normalized by k(k-1)
        sum_e = e.sum(dim=1)
        sq_norm = (sum_e * sum_e).sum(dim=-1, keepdim=True)
        diag_norm = (e * e).sum(dim=(1, 2)).unsqueeze(-1)
        k_val = m.sum(dim=1)
        denom = (k_val * (k_val - 1.0)).clamp(min=1.0)
        coh = torch.where(k_val >= 2.0, (sq_norm - diag_norm) / denom, torch.zeros_like(sq_norm))
        feat = torch.cat([mean_e, coh, k_val / 40.0], dim=-1)
        return base_logits + self.res_scale * self.mlp(feat)


class QwenContextFusionCritic(nn.Module):
    """C2: InteractionCriticNet + full-prompt contextual Qwen3 embedding residual."""
    def __init__(self, base_net):
        super().__init__()
        self.base = base_net
        self.mlp = nn.Sequential(
            nn.Linear(1024, 64),
            nn.GELU(),
            nn.Dropout(0.2),
            nn.Linear(64, 3),
        )
        self.res_scale = nn.Parameter(torch.tensor(0.20))

    def forward(self, x_base, s, w1_flag=None, q_ctx=None):
        return self.base(x_base, s, w1_flag) + self.res_scale * self.mlp(q_ctx)


class QwenOnlyCritic(nn.Module):
    """C3: Pure Qwen3 contextual embedding + 8-dim structural scene vector (no tag IDs)."""
    def __init__(self, s_dim=8):
        super().__init__()
        self.net = nn.Sequential(
            nn.Linear(1024 + s_dim, 128),
            nn.GELU(),
            nn.Dropout(0.2),
            nn.Linear(128, 3),
        )

    def forward(self, _x_base, s, _w1_flag=None, q_ctx=None):
        return self.net(torch.cat([q_ctx, s], dim=-1))


def _train_critic_arm(arm_name, net, tr_rows, te_rows, train_ix, q_ix, prompt_emb_map,
                      epochs=14, lr=2e-3, dev="cuda"):
    torch.manual_seed(42)
    np.random.seed(42)
    net = net.to(dev)
    x_np, s_np, y_np, w1_np = pack_tensors(tr_rows, train_ix)
    x_all = torch.from_numpy(x_np).to(dev)
    s_all = torch.from_numpy(s_np).to(dev)
    y_all = torch.from_numpy(y_np).to(dev)
    w1_all = torch.from_numpy(w1_np).to(dev)
    row_w = torch.where(w1_all > 0.5, torch.ones_like(w1_all), torch.full_like(w1_all, 2.5))

    xq_np = np.zeros_like(x_np)
    qc_np = np.zeros((len(tr_rows), 1024), dtype=np.float32)
    for i, r in enumerate(tr_rows):
        ids_q = [q_ix[t] for t in dict.fromkeys(r["tags"]) if t in q_ix and q_ix[t] > 0][:56]
        if ids_q:
            xq_np[i, :len(ids_q)] = ids_q
        pid = sha1(", ".join(r["all"]))
        if pid in prompt_emb_map:
            qc_np[i] = prompt_emb_map[pid]
    xq_all = torch.from_numpy(xq_np).to(dev)
    qc_all = torch.from_numpy(qc_np).to(dev)

    slot_groups = collections.defaultdict(list)
    for idx_r, r in enumerate(tr_rows):
        if r.get("slot") is not None and r.get("round") not in ("week1", None):
            slot_groups[(r["round"], r["slot"], r["cast"])].append(idx_r)

    p_pos, p_neg, p_istr = [], [], []
    for _, idxs in slot_groups.items():
        keeps = [i for i in idxs if tr_rows[i].get("keep") == 1]
        trashes = [i for i in idxs if tr_rows[i].get("trash") == 1]
        passes = [i for i in idxs if tr_rows[i].get("keep") == 0 and tr_rows[i].get("trash") == 0]
        for ik in keeps:
            for it in trashes:
                p_pos.append(ik); p_neg.append(it); p_istr.append(1.0)
            for ip in passes[:3]:
                p_pos.append(ik); p_neg.append(ip); p_istr.append(0.0)
    t_pos = torch.tensor(p_pos, dtype=torch.long, device=dev)
    t_neg = torch.tensor(p_neg, dtype=torch.long, device=dev)
    t_istr = torch.tensor(p_istr, dtype=torch.float32, device=dev)

    opt = torch.optim.AdamW(net.parameters(), lr=lr, weight_decay=8e-3)
    pos_weight = torch.tensor([3.0, 8.0, 4.0], device=dev)
    N = len(tr_rows)

    def call_net(idx_t):
        if arm_name == "C0":
            return net(x_all[idx_t], s_all[idx_t], w1_all[idx_t])
        if arm_name == "C1":
            return net(x_all[idx_t], s_all[idx_t], w1_all[idx_t], x_qwen=xq_all[idx_t])
        return net(x_all[idx_t], s_all[idx_t], w1_all[idx_t], q_ctx=qc_all[idx_t])

    net.train()
    for _ in range(epochs):
        perm = torch.randperm(N, device=dev)
        for k in range(0, N, 512):
            b = perm[k:k + 512]
            logits = call_net(b)
            yb, wb = y_all[b], row_w[b]
            mask = (yb >= 0.0).float() * wb
            bce = F.binary_cross_entropy_with_logits(logits, yb.clamp(min=0.0), pos_weight=pos_weight, reduction="none")
            loss = (bce * mask).sum() / mask.sum().clamp(min=1.0)
            if len(p_pos) > 0:
                r_idx = torch.randint(0, len(t_pos), (min(128, len(t_pos)),), device=dev)
                ip, ineg, is_tr = t_pos[r_idx], t_neg[r_idx], t_istr[r_idx]
                lp, ln = call_net(ip), call_net(ineg)
                loss = loss + 0.30 * (-F.logsigmoid(lp[:, 2] - ln[:, 2] - 0.25).mean())
                if is_tr.sum() > 0:
                    loss = loss + 0.25 * ((-F.logsigmoid(ln[:, 1] - lp[:, 1] - 0.25) * is_tr).sum() / is_tr.sum())
            opt.zero_grad()
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            opt.step()

    net_cpu = net.cpu().eval()
    tx, ts, _, tw1 = pack_tensors(te_rows, train_ix)
    txq = np.zeros_like(tx)
    tqc = np.zeros((len(te_rows), 1024), dtype=np.float32)
    for i, r in enumerate(te_rows):
        ids_q = [q_ix[t] for t in dict.fromkeys(r["tags"]) if t in q_ix and q_ix[t] > 0][:56]
        if ids_q:
            txq[i, :len(ids_q)] = ids_q
        pid = sha1(", ".join(r["all"]))
        if pid in prompt_emb_map:
            tqc[i] = prompt_emb_map[pid]

    tx_t, ts_t, tw1_t = torch.from_numpy(tx), torch.from_numpy(ts), torch.from_numpy(tw1)
    txq_t, tqc_t = torch.from_numpy(txq), torch.from_numpy(tqc)
    with torch.no_grad():
        if arm_name == "C0":
            te_logits = net_cpu(tx_t, ts_t, tw1_t).numpy()
        elif arm_name == "C1":
            te_logits = net_cpu(tx_t, ts_t, tw1_t, x_qwen=txq_t).numpy()
        else:
            te_logits = net_cpu(tx_t, ts_t, tw1_t, q_ctx=tqc_t).numpy()

    # Measure CPU per-prompt scoring latency (averaged over 200 single-prompt calls)
    lat_n = min(200, len(te_rows))
    t0 = time.perf_counter()
    with torch.no_grad():
        for i in range(lat_n):
            if arm_name == "C0":
                net_cpu(tx_t[i:i + 1], ts_t[i:i + 1], tw1_t[i:i + 1])
            elif arm_name == "C1":
                net_cpu(tx_t[i:i + 1], ts_t[i:i + 1], tw1_t[i:i + 1], x_qwen=txq_t[i:i + 1])
            else:
                net_cpu(tx_t[i:i + 1], ts_t[i:i + 1], tw1_t[i:i + 1], q_ctx=tqc_t[i:i + 1])
    cpu_ms = (time.perf_counter() - t0) * 1000.0 / max(lat_n, 1)
    return te_logits, cpu_ms


def _score_critic_metrics(te_rows, logits, rare_mask):
    probs = 1.0 / (1.0 + np.exp(-np.clip(logits, -30, 30)))
    res = {"auc": {}, "rare_auc": {}, "slot_win": {}}

    for prefix, sub_mask in (("auc", np.ones(len(te_rows), dtype=bool)), ("rare_auc", rare_mask)):
        for cast in ("all", "solo", "pair"):
            m = sub_mask & np.array([cast == "all" or r["cast"] == cast for r in te_rows])
            y_tr = [te_rows[i]["trash"] for i, ok in enumerate(m) if ok]
            y_kp = [te_rows[i]["keep"] for i, ok in enumerate(m) if ok]
            res[prefix][cast] = {
                "n": int(m.sum()),
                "n_trash": int(sum(y_tr)),
                "n_keep": int(sum(y_kp)),
                "trash_auc": _auc(y_tr, probs[m, 1]) if m.any() else None,
                "keep_auc": _auc(y_kp, probs[m, 2]) if m.any() else None,
            }

    by_slot = collections.defaultdict(list)
    for i, r in enumerate(te_rows):
        if r.get("slot") is not None:
            by_slot[(r["round"], r["slot"], r["cast"])].append(i)

    u = logits[:, 2] - 1.2 * logits[:, 1] - 0.3 * logits[:, 0]
    for cname, cond in (("keep_vs_trash", lambda r: r["trash"] == 1),
                        ("keep_vs_pass", lambda r: r["keep"] == 0 and r["trash"] == 0)):
        res["slot_win"][cname] = {}
        for cast in ("all", "solo", "pair"):
            wins, total = 0.0, 0
            for (_, _, c), idxs in by_slot.items():
                if cast != "all" and c != cast:
                    continue
                ks = [i for i in idxs if te_rows[i]["keep"] == 1]
                ns = [i for i in idxs if cond(te_rows[i])]
                for ik in ks:
                    for ineg in ns:
                        total += 1
                        if u[ik] > u[ineg]:
                            wins += 1.0
                        elif u[ik] == u[ineg]:
                            wins += 0.5
            res["slot_win"][cname][cast] = {
                "pairs": total,
                "win_rate": round(wins / total, 4) if total else None,
            }
    return res


def eval_critic_bench():
    tag_npz, prompt_npz = run_qwen_embed(force=False)
    tz = np.load(tag_npz, allow_pickle=True)
    all_q_tags = ["<pad>"] + list(tz["tags"])
    q_ix = {t: i for i, t in enumerate(all_q_tags)}
    q_tag_mat = np.zeros((len(all_q_tags), 1024), dtype=np.float32)
    q_tag_mat[1:] = tz["emb"].astype(np.float32)

    pz = np.load(prompt_npz, allow_pickle=True)
    prompt_emb_map = {str(pid): vec for pid, vec in zip(pz["pids"], pz["emb"].astype(np.float32))}

    rows = load_all_datasets()
    tr_rows = [r for r in rows if r["round"] not in TEST_ROUNDS and r["round"] not in EXCLUDED_FUTURE]
    te_rows = [r for r in rows if r["round"] in TEST_ROUNDS and r["trash"] is not None]
    assert len(te_rows) > 1000, f"expected >1000 r9+r10 rows, got {len(te_rows)}"

    tr_counts = collections.Counter(t for r in tr_rows for t in set(r["tags"]))
    train_vocab = ["<pad>"] + sorted(t for t, c in tr_counts.items() if c >= 3)
    train_ix = {t: i for i, t in enumerate(train_vocab)}
    comp_meta = build_comp_tables(train_vocab)
    rare_mask = np.array([any(tr_counts.get(t, 0) < 10 for t in r["tags"]) for r in te_rows], dtype=bool)

    print(f"[eval-critic] train={len(tr_rows)} rows (pre-r9), test={len(te_rows)} rows (r9+r10), "
          f"rare_subgroup={int(rare_mask.sum())} rows", flush=True)

    def make_base():
        net = InteractionCriticNet(len(train_vocab), comp_meta)
        warmstart_linear_anchors(net, tr_rows, train_vocab)
        return net

    arms = {
        "C0_baseline": ("C0", make_base()),
        "C1_qwen_tag_mean": ("C1", QwenTagFusionCritic(make_base(), q_tag_mat)),
        "C2_qwen_context": ("C2", QwenContextFusionCritic(make_base())),
        "C3_qwen_only": ("C3", QwenOnlyCritic()),
    }

    # Measure online Qwen3 single-prompt CUDA encode latency once for C2/C3 overhead reference
    q_model, q_tok = load_qwen3_encoder("cuda")
    sample_texts = [", ".join(r["all"]) for r in te_rows[:32]]
    _ = _encode_texts(q_model, q_tok, sample_texts[:4], batch_size=4, max_length=96, device="cuda")
    t0 = time.perf_counter()
    for txt in sample_texts:
        _encode_texts(q_model, q_tok, [txt], batch_size=1, max_length=96, device="cuda")
    qwen_online_gpu_ms = (time.perf_counter() - t0) * 1000.0 / len(sample_texts)
    del q_model
    torch.cuda.empty_cache()

    results = {
        "train_n": len(tr_rows),
        "test_n": len(te_rows),
        "rare_test_n": int(rare_mask.sum()),
        "qwen_online_gpu_ms": round(qwen_online_gpu_ms, 2),
        "arms": {},
    }
    for label, (kind, model) in arms.items():
        te_logits, cpu_ms = _train_critic_arm(kind, model, tr_rows, te_rows, train_ix, q_ix, prompt_emb_map)
        m = _score_critic_metrics(te_rows, te_logits, rare_mask)
        m["cpu_ms_per_prompt"] = round(cpu_ms, 3)
        m["effective_ms_note"] = (
            "0ms Qwen overhead (lookup buffer)" if kind in ("C0", "C1")
            else f"+{qwen_online_gpu_ms:.1f}ms/prompt Qwen3 CUDA forward"
        )
        results["arms"][label] = m
        a = m["auc"]["all"]
        p = m["auc"]["pair"]
        ra = m["rare_auc"]["all"]
        kp_w = m["slot_win"]["keep_vs_pass"]["all"]["win_rate"]
        print(f"  {label:18s} | All Trash={a['trash_auc']:.4f} Keep={a['keep_auc']:.4f} | "
              f"Pair Trash={p['trash_auc']:.4f} | Rare Trash={ra['trash_auc']:.4f} Keep={ra['keep_auc']:.4f} | "
              f"Slot K>P={kp_w:.4f} | {cpu_ms:.2f}ms CPU", flush=True)

    out_path = os.path.join(BENCH_DIR, "critic_results.json")
    _save_json(out_path, results)
    return results


# --------------------------------------------------------------------------------------
# 3. Experiment 2: TIPO-500M (Zero-Shot & Pure-PyTorch LoRA SFT+DPO) vs 20M MultiLoRAGPT
# --------------------------------------------------------------------------------------
class LinearLoRA(nn.Module):
    """Lightweight Pure-PyTorch LoRA wrapper over a frozen nn.Linear (no peft dependency)."""
    def __init__(self, base_linear: nn.Linear, r=16, alpha=16.0):
        super().__init__()
        self.base = base_linear
        self.base.weight.requires_grad_(False)
        if self.base.bias is not None:
            self.base.bias.requires_grad_(False)
        self.r = r
        self.scaling = alpha / float(r)
        self.enabled = True
        in_f, out_f = base_linear.in_features, base_linear.out_features
        dev, dt = base_linear.weight.device, base_linear.weight.dtype
        self.A = nn.Parameter(torch.randn(in_f, r, device=dev, dtype=torch.float32) * (1.0 / math.sqrt(r)))
        self.B = nn.Parameter(torch.zeros(r, out_f, device=dev, dtype=torch.float32))

    def forward(self, x):
        out = self.base(x)
        if not self.enabled:
            return out
        delta = (x.float() @ self.A) @ self.B
        return out + (delta * self.scaling).to(out.dtype)


def attach_tipo_lora(model, r=16):
    modules = []
    for layer in model.model.layers:
        attn = layer.self_attn
        for attr in ("q_proj", "k_proj", "v_proj", "o_proj"):
            wrapped = LinearLoRA(getattr(attn, attr), r=r, alpha=float(r))
            setattr(attn, attr, wrapped)
            modules.append(wrapped)
    return modules


def set_tipo_lora_enabled(modules, flag: bool):
    for m in modules:
        m.enabled = flag


def format_tipo_prompt(cast, rating, her_tags, rest_tags=None):
    prefix_tags = ["1girl", "solo"] if cast == "solo" else ["1girl", "1boy", "hetero"]
    for t in her_tags:
        if t not in prefix_tags:
            prefix_tags.append(t)
    r_word = "explicit" if rating == "nsfw" else "general"
    header = f"quality: masterpiece\nrating: {r_word}\ntarget: <|long|>\ntags: {', '.join(prefix_tags)}\nextended:"
    if rest_tags is None:
        return header
    return header, f" {', '.join(rest_tags)}"


def _tipo_cond_logp(model, tok, headers, targets, dev="cuda"):
    """Compute length-normalized mean conditional log-prob of `targets` given `headers`."""
    input_ids_list = []
    prompt_lens = []
    for h, tgt in zip(headers, targets):
        h_ids = tok.encode(h, add_special_tokens=True)
        t_ids = tok.encode(tgt, add_special_tokens=False) + [tok.eos_token_id]
        prompt_lens.append(len(h_ids))
        input_ids_list.append((h_ids + t_ids)[:160])

    pad_id = tok.eos_token_id
    B = len(input_ids_list)
    L = max(len(x) for x in input_ids_list)
    x = torch.full((B, L), pad_id, dtype=torch.long, device=dev)
    attn = torch.zeros((B, L), dtype=torch.long, device=dev)
    valid = torch.zeros((B, L - 1), dtype=torch.bool, device=dev)
    for i, seq in enumerate(input_ids_list):
        x[i, :len(seq)] = torch.tensor(seq, dtype=torch.long, device=dev)
        attn[i, :len(seq)] = 1
        start = max(prompt_lens[i] - 1, 0)
        end = len(seq) - 1
        if end > start:
            valid[i, start:end] = True

    logits = model(input_ids=x, attention_mask=attn).logits[:, :-1, :].float()
    logp = F.log_softmax(logits, dim=-1)
    y = x[:, 1:]
    tok_lp = logp.gather(-1, y.unsqueeze(-1)).squeeze(-1) * valid.float()
    return tok_lp.sum(dim=1) / valid.float().sum(dim=1).clamp(min=1.0)


def train_tipo_lora(model, tok, lora_modules, prev_corpus, all_rows):
    """Train TIPO-500M LoRA strictly on pre-r9 data (SFT on ts+keep, then Keep > Pass/Trash DPO)."""
    ckpt_path = os.path.join(BENCH_DIR, "tipo_lora.pt")
    for p in model.parameters():
        p.requires_grad_(False)
    lora_params = [p for m in lora_modules for p in (m.A, m.B)]
    for p in lora_params:
        p.requires_grad_(True)

    # 1. Pre-r9 SFT corpus
    sft_pool = [L for L in prev_corpus if L["split"] in ("ts", "keep") and len(L["tags"]) >= 6]
    rng = random.Random(42)
    solo_sft = [L for L in sft_pool if L["cast"] == "solo"]
    pair_sft = [L for L in sft_pool if L["cast"] == "pair"]
    rng.shuffle(solo_sft); rng.shuffle(pair_sft)
    sft_lines = solo_sft[:4000] + pair_sft[:4000]
    rng.shuffle(sft_lines)

    print(f"[eval-tipo] Training Pure-PyTorch LoRA SFT on {len(sft_lines)} pre-r9 lines ...", flush=True)
    set_tipo_lora_enabled(lora_modules, True)
    model.train()
    opt = torch.optim.AdamW(lora_params, lr=2e-4, weight_decay=0.01)
    for ep in range(2):
        rng.shuffle(sft_lines)
        tot_l, steps = 0.0, 0
        opt.zero_grad()
        for k in range(0, len(sft_lines), 8):
            chunk = sft_lines[k:k + 8]
            headers, targets = [], []
            for L in chunk:
                her_t = [t for t, s in zip(L["tags"], L["steps"]) if s == 0]
                rest_t = [t for t, s in zip(L["tags"], L["steps"]) if s != 0]
                if not rest_t:
                    rest_t = L["tags"][max(1, len(L["tags"]) // 4):]
                    her_t = L["tags"][:max(1, len(L["tags"]) // 4)]
                h, tg = format_tipo_prompt(L["cast"], L["rating"], her_t, rest_t)
                headers.append(h); targets.append(tg)
            lp = _tipo_cond_logp(model, tok, headers, targets, "cuda")
            loss = (-lp.mean()) / 2.0
            loss.backward()
            tot_l += float(loss.detach()) * 2.0
            steps += 1
            if steps % 2 == 0 or k + 8 >= len(sft_lines):
                torch.nn.utils.clip_grad_norm_(lora_params, 1.0)
                opt.step()
                opt.zero_grad()
        print(f"  [TIPO SFT] ep {ep + 1}: mean NLL {tot_l / max(steps, 1):.4f}", flush=True)

    # 2. Pre-r9 Keep > Pass/Trash same-slot DPO
    from treegen import rating as rate_fn
    slot_g = collections.defaultdict(list)
    for r in all_rows:
        if r.get("slot") is not None and r["round"] not in TEST_ROUNDS and r["round"] not in EXCLUDED_FUTURE and r["round"] != "week1":
            slot_g[(r["round"], r["slot"], r["cast"])].append(r)

    dpo_pairs = []
    for (_, _, cast), items in slot_g.items():
        ks = [r for r in items if r.get("keep") == 1]
        ns = [r for r in items if r.get("keep") == 0]
        for rk in ks:
            for rn in ns[:2]:
                dpo_pairs.append((cast, rk["tags"], rn["tags"]))
    rng.shuffle(dpo_pairs)
    dpo_pairs = dpo_pairs[:2000]

    print(f"[eval-tipo] Training TIPO LoRA DPO on {len(dpo_pairs)} pre-r9 slot pairs ...", flush=True)
    opt_dpo = torch.optim.AdamW(lora_params, lr=5e-5, weight_decay=0.01)
    opt_dpo.zero_grad()
    dpo_tot, dpo_n = 0.0, 0
    for k in range(0, len(dpo_pairs), 4):
        chunk = dpo_pairs[k:k + 4]
        hw, tw, hl, tl = [], [], [], []
        for cast, kt, nt in chunk:
            rt = rate_fn(kt)
            wh, wt = format_tipo_prompt(cast, rt, [], kt)
            lh, lt = format_tipo_prompt(cast, rt, [], nt)
            hw.append(wh); tw.append(wt); hl.append(lh); tl.append(lt)
        with torch.no_grad():
            set_tipo_lora_enabled(lora_modules, False)
            rw = _tipo_cond_logp(model, tok, hw, tw, "cuda")
            rl = _tipo_cond_logp(model, tok, hl, tl, "cuda")
        set_tipo_lora_enabled(lora_modules, True)
        pw = _tipo_cond_logp(model, tok, hw, tw, "cuda")
        pl = _tipo_cond_logp(model, tok, hl, tl, "cuda")
        margin = (pw - rw) - (pl - rl)
        loss = (F.softplus(-0.15 * margin).mean() + 0.25 * (-pw.mean())) / 2.0
        loss.backward()
        dpo_tot += float(loss.detach()) * 2.0
        dpo_n += 1
        if dpo_n % 2 == 0 or k + 4 >= len(dpo_pairs):
            torch.nn.utils.clip_grad_norm_(lora_params, 1.0)
            opt_dpo.step()
            opt_dpo.zero_grad()
    print(f"  [TIPO DPO] mean loss {dpo_tot / max(dpo_n, 1):.4f}", flush=True)

    torch.save([{"A": m.A.detach().cpu(), "B": m.B.detach().cpu()} for m in lora_modules], ckpt_path)
    model.eval()
    return ckpt_path


def _extract_tipo_tags(text):
    first_line = text.split("\n", 1)[0]
    first_line = re.split(r"<\|.*?\|>|</s>", first_line)[0]
    return clean_raw_prompt(first_line)


def _generate_tipo_batch(model, tok, critic, cast, rating, her_tags, ban_set, n_cand=8, device="cuda"):
    from finalize import finalize
    header = format_tipo_prompt(cast, rating, her_tags, None)
    enc = tok([header], return_tensors="pt").to(device)
    prompt_len = enc["input_ids"].shape[1]
    base_prefix = ["1girl", "solo"] if cast == "solo" else ["1girl", "1boy", "hetero"]

    with torch.no_grad():
        outs = model.generate(
            enc["input_ids"],
            attention_mask=enc["attention_mask"],
            do_sample=True,
            temperature=0.85,
            top_p=0.95,
            num_return_sequences=n_cand,
            max_new_tokens=72,
            pad_token_id=tok.eos_token_id,
            eos_token_id=tok.eos_token_id,
        )

    best_fin, best_raw, best_u = None, None, -1e9
    for seq in outs:
        gen_str = tok.decode(seq[prompt_len:], skip_special_tokens=False)
        gen_tags = [t for t in _extract_tipo_tags(gen_str) if t not in CAST_TAGS and t not in ban_set]
        raw_T = base_prefix + list(dict.fromkeys(her_tags + gen_tags))
        fin_T = finalize(raw_T)
        cs = critic.score(fin_T)
        u = cs["logit_keep"] - 1.4 * cs["logit_trash"] - 0.6 * math.log(max(cs["fail"], 1e-4))
        if u > best_u:
            best_u = u
            best_raw, best_fin = raw_T, fin_T
    return best_raw, best_fin


def eval_tipo_bench():
    from finalize import finalize
    from genders import danbooru_dict
    from treegen import Facets, rating as rate_fn

    prev_corpus_data = json.load(open(os.path.join(PREV_SUITE, "corpus.json"), encoding="utf-8"))
    prev_vocab = prev_corpus_data["vocab"]
    prev_ix = {t: i for i, t in enumerate(prev_vocab)}
    prev_pad = prev_ix["<pad>"]
    prev_corpus = prev_corpus_data["corpus"]
    prev_fac = Facets(prev_vocab[len(SPECIAL) + len(GIVEN):])
    refine_facets(prev_fac)

    all_rows = load_all_datasets()
    te_rows = [r for r in all_rows if r["round"] in TEST_ROUNDS and r["trash"] is not None]

    # Load 20M MultiLoRAGPT strictly from pre-r9 prev_20261104_0958 checkpoint
    prev_ckpt = torch.load(os.path.join(PREV_SUITE, "best.pt"), map_location="cuda", weights_only=False)
    m20 = MultiLoRAGPT(len(prev_vocab), prev_corpus_data["comp_meta"]).cuda().eval()
    m20.load_state_dict(prev_ckpt["model"])
    m20.set_lora_weights(ts=0.3, keep=0.7, fail=0.6)

    # Load TIPO-500M + attach Pure-PyTorch LoRA and train strictly on pre-r9 data
    snap = _tipo_snapshot()
    ttok = AutoTokenizer_load(snap)
    from transformers import AutoModelForCausalLM
    tipo = AutoModelForCausalLM.from_pretrained(snap, local_files_only=True, dtype=torch.bfloat16).cuda().eval()
    lora_mods = attach_tipo_lora(tipo, r=16)
    train_tipo_lora(tipo, ttok, lora_mods, prev_corpus, all_rows)
    tipo.eval()

    # ---------------- Part A: Unseen r9 + r10 Same-Seed Preference Discrimination ----------------
    by_slot = collections.defaultdict(list)
    for r in te_rows:
        if r.get("slot") is not None:
            by_slot[(r["round"], r["slot"], r["cast"])].append(r)

    eval_pairs = []
    for (_, _, cast), items in by_slot.items():
        ks = [r for r in items if r["keep"] == 1]
        ts = [r for r in items if r["trash"] == 1]
        ps = [r for r in items if r["keep"] == 0 and r["trash"] == 0]
        for rk in ks:
            for rt in ts:
                eval_pairs.append(("keep_vs_trash", cast, rk, rt))
            for rp in ps[:2]:
                eval_pairs.append(("keep_vs_pass", cast, rk, rp))
    random.Random(99).shuffle(eval_pairs)
    eval_pairs = eval_pairs[:800]  # Fast balanced slice across r9+r10

    def score_20m_logp(cast, tags):
        line = suite_line(prev_fac, cast, tags, "eval")
        if line is None:
            return 0.0
        ids, skip = encode(line, prev_ix, random.Random(0), 0.0, "r8")
        x = torch.tensor([ids], dtype=torch.long, device="cuda")
        no = torch.zeros_like(x, dtype=torch.bool)
        for j in skip:
            if 0 < j < len(ids):
                no[0, j - 1] = True
        with torch.no_grad():
            return float(seq_avg_logp(m20, x, no, prev_pad)[0])

    def score_tipo_pairs(enabled: bool):
        set_tipo_lora_enabled(lora_mods, enabled)
        outs_w, outs_l = [], []
        with torch.no_grad():
            for k in range(0, len(eval_pairs), 16):
                chunk = eval_pairs[k:k + 16]
                hw, tw, hl, tl = [], [], [], []
                for _, cast, rk, rn in chunk:
                    rt_k = rate_fn(rk["tags"])
                    wh, wt = format_tipo_prompt(cast, rt_k, [], rk["tags"])
                    lh, lt = format_tipo_prompt(cast, rt_k, [], rn["tags"])
                    hw.append(wh); tw.append(wt); hl.append(lh); tl.append(lt)
                outs_w.extend(_tipo_cond_logp(tipo, ttok, hw, tw, "cuda").tolist())
                outs_l.extend(_tipo_cond_logp(tipo, ttok, hl, tl, "cuda").tolist())
        return outs_w, outs_l

    m20_w = [score_20m_logp(c, rk["tags"]) for _, c, rk, _ in eval_pairs]
    m20_l = [score_20m_logp(c, rn["tags"]) for _, c, _, rn in eval_pairs]
    t0_w, t0_l = score_tipo_pairs(False)
    t1_w, t1_l = score_tipo_pairs(True)

    part_a = {}
    for m_name, ws, ls in (("MultiLoRAGPT_20M", m20_w, m20_l),
                           ("TIPO_500M_ZeroShot", t0_w, t0_l),
                           ("TIPO_500M_LoRA_DPO", t1_w, t1_l)):
        part_a[m_name] = {}
        for kind in ("keep_vs_trash", "keep_vs_pass"):
            for cast in ("all", "solo", "pair"):
                idxs = [i for i, (kd, c, _, _) in enumerate(eval_pairs)
                        if kd == kind and (cast == "all" or c == cast)]
                if not idxs:
                    continue
                win = sum(1.0 if ws[i] > ls[i] else (0.5 if ws[i] == ls[i] else 0.0) for i in idxs)
                part_a[m_name].setdefault(kind, {})[cast] = {
                    "pairs": len(idxs),
                    "win_rate": round(win / len(idxs), 4),
                }

    # ---------------- Part B: 100-Prompt Generation Benchmark (50 solo + 50 pair) ----------------
    solo_pool = [L for L in prev_corpus if L["split"] in ("ts", "keep") and L["cast"] == "solo"]
    pair_pool = [L for L in prev_corpus if L["split"] in ("ts", "keep") and L["cast"] == "pair"]
    rng_t = random.Random(2026)
    templates = [("solo", rng_t.choice(solo_pool)) for _ in range(50)] + [("pair", rng_t.choice(pair_pool)) for _ in range(50)]

    critic = FailurePreferenceCritic(LIVE_CRITIC_PATH)
    near_idx = Near([(L["cast"], L["tags"]) for L in prev_corpus if L["split"] in ("ts", "keep")])
    known_vocab = {t for t in prev_vocab if not t.startswith("<")}
    known_pairs = set()
    for L in prev_corpus:
        if L["split"] in ("ts", "keep"):
            S = sorted(set(L["tags"]) - CAST_TAGS)
            for i in range(len(S)):
                for j in range(i + 1, len(S)):
                    known_pairs.add((S[i], S[j]))
    cat, _ = danbooru_dict()

    # Release GPU memory of standalone m20 before creating MultiLoRAArmProducer
    del m20
    torch.cuda.empty_cache()

    prod_20m = MultiLoRAArmProducer(
        random.Random(1), w_ts=0.3, w_keep=0.7, w_fail=0.6, w_ml_step=0.8,
        use_ml_selector=True, novel_bonus=1.4, device="cuda", suite_dir=PREV_SUITE, critic_path=LIVE_CRITIC_PATH
    )

    def bench_metrics(items, lat_gpu_ms, lat_cpu_ms):
        keeps, trashes, drop_rates, near_hits = [], [], [], []
        all_scene_tags = []
        distinct_tags = set()
        novel_ratios, new_valid_rates = [], []
        for cast, raw_T, fin_T, her_t in items:
            sc = critic.score(fin_T)
            keeps.append(sc["logit_keep"])
            trashes.append(sc["trash"])
            drop_rates.append(max(0, len(raw_T) - len(fin_T)) / max(len(raw_T), 1))
            scene_only = [t for t in fin_T if t not in CAST_TAGS and t not in set(her_t)]
            all_scene_tags.extend(scene_only)
            distinct_tags.update(scene_only)
            if len(scene_only) >= 4:
                near_hits.append(int(near_idx(cast, frozenset(scene_only)) >= 0.6))
            kn = sorted(t for t in scene_only if t in known_vocab)
            np_tot, np_new = 0, 0
            for a in range(len(kn)):
                for b in range(a + 1, len(kn)):
                    np_tot += 1
                    if (kn[a], kn[b]) not in known_pairs:
                        np_new += 1
            if np_tot:
                novel_ratios.append(np_new / np_tot)
            # Valid Danbooru general tag outside our 15.9k suite vocab
            new_valid = sum(
                (t not in known_vocab) and cat.get(t.replace(" ", "_"), cat.get(t)) == 0
                for t in scene_only
            )
            new_valid_rates.append(new_valid / max(len(scene_only), 1))
        return {
            "mean_logit_keep": round(sum(keeps) / len(keeps), 4),
            "mean_pred_trash": round(sum(trashes) / len(trashes), 4),
            "finalize_drop_rate": round(sum(drop_rates) / len(drop_rates), 4),
            "unique_tag_ratio": round(len(distinct_tags) / max(len(all_scene_tags), 1), 4),
            "novel_pair_ratio": round(sum(novel_ratios) / max(len(novel_ratios), 1), 4),
            "near_copy_rate": round(sum(near_hits) / max(len(near_hits), 1), 4),
            "new_danbooru_tag_rate": round(sum(new_valid_rates) / max(len(new_valid_rates), 1), 4),
            "gpu_ms_per_prompt": round(lat_gpu_ms, 1),
            "cpu_ms_per_prompt": round(lat_cpu_ms, 1) if lat_cpu_ms is not None else None,
        }

    # G0: MultiLoRAGPT (20M) GPU & CPU timing
    g0_items = []
    t0 = time.perf_counter()
    for idx, (cast, L) in enumerate(templates):
        her_t = [t for t, s in zip(L["tags"], L["steps"]) if s == 0][:6]
        prod_20m.rng = random.Random(1000 + idx)
        fin_T = prod_20m.one(cast, character=her_t, n_cand=8, explore=0.0, anti_near=True)
        g0_items.append((cast, fin_T, fin_T, her_t))
    g0_gpu_ms = (time.perf_counter() - t0) * 1000.0 / len(templates)

    prod_20m_cpu = MultiLoRAArmProducer(
        random.Random(1), w_ts=0.3, w_keep=0.7, w_fail=0.6, w_ml_step=0.8,
        use_ml_selector=True, novel_bonus=1.4, device="cpu", suite_dir=PREV_SUITE, critic_path=LIVE_CRITIC_PATH
    )
    t0 = time.perf_counter()
    for idx in range(4):
        prod_20m_cpu.rng = random.Random(2000 + idx)
        prod_20m_cpu.one("solo", n_cand=8, explore=0.0, anti_near=True)
    g0_cpu_ms = (time.perf_counter() - t0) * 1000.0 / 4.0
    del prod_20m, prod_20m_cpu
    torch.cuda.empty_cache()

    # G1: TIPO Zero-Shot (GPU) & G2: TIPO LoRA+DPO (GPU + CPU latency probe)
    ban_set = set()
    g1_items, g2_items = [], []
    set_tipo_lora_enabled(lora_mods, False)
    torch.manual_seed(2026)
    t0 = time.perf_counter()
    for cast, L in templates:
        her_t = [t for t, s in zip(L["tags"], L["steps"]) if s == 0][:6]
        raw_T, fin_T = _generate_tipo_batch(tipo, ttok, critic, cast, L["rating"], her_t, ban_set, n_cand=8, device="cuda")
        g1_items.append((cast, raw_T, fin_T, her_t))
    g1_gpu_ms = (time.perf_counter() - t0) * 1000.0 / len(templates)

    set_tipo_lora_enabled(lora_mods, True)
    torch.manual_seed(2026)
    t0 = time.perf_counter()
    for cast, L in templates:
        her_t = [t for t, s in zip(L["tags"], L["steps"]) if s == 0][:6]
        raw_T, fin_T = _generate_tipo_batch(tipo, ttok, critic, cast, L["rating"], her_t, ban_set, n_cand=8, device="cuda")
        g2_items.append((cast, raw_T, fin_T, her_t))
    g2_gpu_ms = (time.perf_counter() - t0) * 1000.0 / len(templates)

    # CPU latency probe for TIPO-500M (2 prompts, n_cand=8)
    tipo_cpu = tipo.to(dtype=torch.float32, device="cpu").eval()
    torch.cuda.empty_cache()
    t0 = time.perf_counter()
    for idx in range(2):
        cast, L = templates[idx]
        her_t = [t for t, s in zip(L["tags"], L["steps"]) if s == 0][:6]
        _generate_tipo_batch(tipo_cpu, ttok, critic, cast, L["rating"], her_t, ban_set, n_cand=8, device="cpu")
    g2_cpu_ms = (time.perf_counter() - t0) * 1000.0 / 2.0

    part_b = {
        "G0_MultiLoRAGPT_20M": bench_metrics(g0_items, g0_gpu_ms, g0_cpu_ms),
        "G1_TIPO_500M_ZeroShot": bench_metrics(g1_items, g1_gpu_ms, g2_cpu_ms),
        "G2_TIPO_500M_LoRA_DPO": bench_metrics(g2_items, g2_gpu_ms, g2_cpu_ms),
    }

    results = {"part_a_discrimination_r9_r10": part_a, "part_b_generation_100": part_b}
    out_path = os.path.join(BENCH_DIR, "tipo_results.json")
    _save_json(out_path, results)
    print("\n=== Part A: Unseen r9+r10 Same-Seed Win Rate ===", flush=True)
    for k, v in part_a.items():
        print(" ", k, v, flush=True)
    print("\n=== Part B: 100-Prompt Generation Benchmark ===", flush=True)
    for k, v in part_b.items():
        print(" ", k, v, flush=True)
    return results


def AutoTokenizer_load(snap):
    from transformers import AutoTokenizer
    tok = AutoTokenizer.from_pretrained(snap, local_files_only=True)
    if tok.pad_token_id is None:
        tok.pad_token_id = tok.eos_token_id
    return tok


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["qwen-embed", "eval-critic", "eval-tipo", "all"])
    ap.add_argument("--force", action="store_true")
    a = ap.parse_args()

    if a.cmd == "qwen-embed":
        run_qwen_embed(force=a.force)
    elif a.cmd == "eval-critic":
        eval_critic_bench()
    elif a.cmd == "eval-tipo":
        eval_tipo_bench()
    elif a.cmd == "all":
        c_res = eval_critic_bench()
        t_res = eval_tipo_bench()
        _save_json(os.path.join(BENCH_DIR, "results.json"), {"critic": c_res, "generator": t_res})


if __name__ == "__main__":
    main()
