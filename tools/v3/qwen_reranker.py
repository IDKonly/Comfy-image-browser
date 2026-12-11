"""Qwen3-0.6B 2-Stage Contextual Reranker for v3 Prompt Generation.

Reads Anima's exact text encoder (`qwen_3_06b_base.safetensors`) to score candidate prompts
on the same contextual representation the image generator uses (measured r9+r10 Keep AUC 0.8884,
Pair Keep AUC 0.9694, Rare Subgroup Keep AUC 0.8664).

Safety: activates automatically on GPU ONLY when ComfyUI (`127.0.0.1:8188`) is unreachable or
idle; otherwise `lora_produce.py` stays on CPU-only `FailurePreferenceCritic`.
"""
import collections
import gc
import json
import os
import random
import sys
import threading
import types
import urllib.error
import urllib.request

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from v3.failure_ml import _auc, load_all_datasets, scene_features  # noqa: E402
from v3.store import DATA, default_kb_paths, resolve_kb_read_path, sha1  # noqa: E402

_UNSET = object()

QWEN_WEIGHTS = os.environ.get(
    "COMFYVIEW_QWEN3_WEIGHTS",
    r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\models\text_encoders\qwen_3_06b_base.safetensors",
)
QWEN_TOKENIZER = os.environ.get(
    "COMFYVIEW_QWEN3_TOKENIZER",
    r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\comfy\text_encoders\qwen25_tokenizer",
)
FAST_TOKENIZER_PATH = os.path.join(DATA, "qwen25_tokenizer.json")
_KB_DIR = os.environ.get("COMFYVIEW_V3_KB") or os.path.join(HERE, "kb")
RERANKER_PATH = os.environ.get("COMFYVIEW_RERANKER_PATH") or os.path.join(_KB_DIR, "qwen_reranker.pt")
EMB_CACHE_PATH = os.path.join(DATA, "qwen3_prompt_cache.npz")
BENCH_CACHE_PATH = os.path.join(DATA, "bench_stage2", "qwen3_prompt_emb.npz")
COMFY = (os.environ.get("COMFYVIEW_COMFY_URL") or "http://127.0.0.1:8188").rstrip("/")


def comfy_is_busy(timeout=0.3):
    """Return True only when ComfyUI answers and currently has running or pending queue items."""
    try:
        with urllib.request.urlopen(COMFY + "/queue", timeout=timeout) as resp:
            q = json.loads(resp.read())
        return bool(q.get("queue_running") or q.get("queue_pending"))
    except Exception as exc:
        if not isinstance(exc, (OSError, TimeoutError, urllib.error.URLError)):
            print(f"! comfy_is_busy unexpected error: {exc}", file=sys.stderr, flush=True)
        return False


def can_use_gpu_reranker(reranker_path=None):
    if reranker_path is None:
        reranker_path = resolve_kb_read_path("qwen_reranker.pt", fallback_path=RERANKER_PATH)
    return (
        torch.cuda.is_available()
        and os.path.exists(QWEN_WEIGHTS)
        and os.path.isdir(QWEN_TOKENIZER)
        and bool(reranker_path)
        and os.path.exists(reranker_path)
        and not comfy_is_busy()
    )


class _BatchEncoding(dict):
    def to(self, device):
        return _BatchEncoding({k: v.to(device) for k, v in self.items()})


class _FastTokenizerWrapper:
    """Zero-transformers wrapper over `tokenizers.Tokenizer` matching Qwen2.5 right-padded batching."""
    def __init__(self, tok, pad_id=151643):
        self._tok = tok
        self.pad_token_id = pad_id
        self.padding_side = "right"
        pad_token = tok.id_to_token(pad_id) or "<|endoftext|>"
        self._tok.enable_padding(pad_id=pad_id, pad_token=pad_token, direction="right")

    def __call__(self, texts, padding=True, truncation=True, max_length=96, return_tensors="pt"):
        if truncation:
            self._tok.enable_truncation(max_length=max_length)
        encs = self._tok.encode_batch(list(texts))
        ids = torch.tensor([e.ids for e in encs], dtype=torch.long)
        mask = torch.tensor([e.attention_mask for e in encs], dtype=torch.long)
        return _BatchEncoding({"input_ids": ids, "attention_mask": mask})


_QWEN2_PRETOKENIZER_RX = (
    r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}|"
    r" ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+"
)


def _build_qwen2_fast_tokenizer(tok_dir=QWEN_TOKENIZER):
    from tokenizers import AddedToken, Regex, Tokenizer, decoders, models, normalizers, pre_tokenizers

    prebuilt = os.path.join(tok_dir, "tokenizer.json")
    if os.path.exists(prebuilt):
        return Tokenizer.from_file(prebuilt)

    vocab_path = os.path.join(tok_dir, "vocab.json")
    merges_path = os.path.join(tok_dir, "merges.txt")
    cfg_path = os.path.join(tok_dir, "tokenizer_config.json")
    tok = Tokenizer(models.BPE.from_file(vocab_path, merges_path, continuing_subword_prefix="", end_of_word_suffix=""))
    tok.normalizer = normalizers.NFC()
    tok.pre_tokenizer = pre_tokenizers.Sequence([
        pre_tokenizers.Split(Regex(_QWEN2_PRETOKENIZER_RX), behavior="isolated", invert=False),
        pre_tokenizers.ByteLevel(add_prefix_space=False, trim_offsets=True, use_regex=False),
    ])
    tok.decoder = decoders.ByteLevel(add_prefix_space=True, trim_offsets=True, use_regex=True)

    if os.path.exists(cfg_path):
        with open(cfg_path, encoding="utf-8") as f:
            cfg = json.load(f)
        dec = cfg.get("added_tokens_decoder") or {}
        for tid, info in sorted(((int(k), v) for k, v in dec.items()), key=lambda kv: kv[0]):
            at = AddedToken(
                info["content"],
                single_word=bool(info.get("single_word", False)),
                lstrip=bool(info.get("lstrip", False)),
                rstrip=bool(info.get("rstrip", False)),
                normalized=bool(info.get("normalized", False)),
                special=bool(info.get("special", False)),
            )
            if info.get("special"):
                tok.add_special_tokens([at])
            else:
                tok.add_tokens([at])
            if tok.token_to_id(info["content"]) != tid:
                raise RuntimeError(f"Tokenizer ID mismatch for {info['content']!r}: expected {tid}")
    return tok


def _load_fast_tokenizer():
    from tokenizers import Tokenizer

    if not os.path.exists(FAST_TOKENIZER_PATH):
        tok = _build_qwen2_fast_tokenizer(QWEN_TOKENIZER)
        os.makedirs(os.path.dirname(os.path.abspath(FAST_TOKENIZER_PATH)), exist_ok=True)
        tmp = f"{FAST_TOKENIZER_PATH}.{os.getpid()}.{threading.get_ident()}.tmp"
        try:
            tok.save(tmp)
            os.replace(tmp, FAST_TOKENIZER_PATH)
        except Exception:
            if os.path.exists(tmp):
                try:
                    os.remove(tmp)
                except OSError:
                    pass
            raise
    return _FastTokenizerWrapper(Tokenizer.from_file(FAST_TOKENIZER_PATH), pad_id=151643)


class _RMSNorm(nn.Module):
    def __init__(self, dim, eps=1e-6):
        super().__init__()
        self.weight = nn.Parameter(torch.ones(dim))
        self.eps = eps

    def forward(self, x):
        in_dtype = x.dtype
        xf = x.float()
        out = xf * torch.rsqrt(xf.pow(2).mean(dim=-1, keepdim=True) + self.eps)
        return (out * self.weight.float()).to(in_dtype)


def _apply_rope(x, cos, sin):
    xf = x.float()
    half = xf.shape[-1] // 2
    rot = torch.cat([-xf[..., half:], xf[..., :half]], dim=-1)
    return (xf * cos + rot * sin).to(x.dtype)


class _FastQwen3Attn(nn.Module):
    def __init__(self):
        super().__init__()
        self.q_proj = nn.Linear(1024, 16 * 128, bias=False)
        self.k_proj = nn.Linear(1024, 8 * 128, bias=False)
        self.v_proj = nn.Linear(1024, 8 * 128, bias=False)
        self.o_proj = nn.Linear(16 * 128, 1024, bias=False)
        self.q_norm = _RMSNorm(128, eps=1e-6)
        self.k_norm = _RMSNorm(128, eps=1e-6)

    def forward(self, x, cos, sin, attn_mask):
        B, S, _ = x.shape
        q = self.q_norm(self.q_proj(x).view(B, S, 16, 128)).transpose(1, 2)
        k = self.k_norm(self.k_proj(x).view(B, S, 8, 128)).transpose(1, 2)
        v = self.v_proj(x).view(B, S, 8, 128).transpose(1, 2)
        q = _apply_rope(q, cos, sin)
        k = _apply_rope(k, cos, sin)
        k = k.repeat_interleave(2, dim=1)
        v = v.repeat_interleave(2, dim=1)
        attn = F.scaled_dot_product_attention(q, k, v, attn_mask=attn_mask)
        return self.o_proj(attn.transpose(1, 2).contiguous().view(B, S, 2048))


class _FastQwen3MLP(nn.Module):
    def __init__(self):
        super().__init__()
        self.gate_proj = nn.Linear(1024, 3072, bias=False)
        self.up_proj = nn.Linear(1024, 3072, bias=False)
        self.down_proj = nn.Linear(3072, 1024, bias=False)

    def forward(self, x):
        return self.down_proj(F.silu(self.gate_proj(x)) * self.up_proj(x))


class _FastQwen3Layer(nn.Module):
    def __init__(self):
        super().__init__()
        self.self_attn = _FastQwen3Attn()
        self.mlp = _FastQwen3MLP()
        self.input_layernorm = _RMSNorm(1024, eps=1e-6)
        self.post_attention_layernorm = _RMSNorm(1024, eps=1e-6)

    def forward(self, x, cos, sin, attn_mask):
        x = x + self.self_attn(self.input_layernorm(x), cos, sin, attn_mask)
        x = x + self.mlp(self.post_attention_layernorm(x))
        return x


class FastQwen3Encoder(nn.Module):
    """Pure-PyTorch Qwen3-0.6B encoder loading directly from Anima's safetensors in ~1.8s without importing transformers."""
    def __init__(self, num_layers=28):
        super().__init__()
        self.embed_tokens = nn.Embedding(151936, 1024)
        self.layers = nn.ModuleList([_FastQwen3Layer() for _ in range(num_layers)])
        self.norm = _RMSNorm(1024, eps=1e-6)
        self.register_buffer("_cos_buf", torch.empty(0), persistent=False)
        self.register_buffer("_sin_buf", torch.empty(0), persistent=False)

    def init_rope(self, device, max_pos=256, theta=1_000_000.0):
        inv_freq = 1.0 / (theta ** (torch.arange(0, 128, 2, dtype=torch.float32, device=device) / 128.0))
        pos = torch.arange(max_pos, dtype=torch.float32, device=device).unsqueeze(1)
        freqs = pos * inv_freq.unsqueeze(0)
        emb = torch.cat([freqs, freqs], dim=-1)
        self._cos_buf = emb.cos()[None, None, :, :]
        self._sin_buf = emb.sin()[None, None, :, :]

    def forward(self, input_ids, attention_mask=None):
        _, S = input_ids.shape
        x = self.embed_tokens(input_ids)
        if self._cos_buf.numel() == 0 or self._cos_buf.shape[2] < S:
            self.init_rope(x.device, max_pos=max(256, S))
        cos = self._cos_buf[:, :, :S, :]
        sin = self._sin_buf[:, :, :S, :]
        tril = torch.tril(torch.ones((S, S), device=x.device, dtype=torch.bool))
        if attention_mask is not None:
            key_ok = attention_mask[:, None, None, :S].bool()
            eye = torch.eye(S, device=x.device, dtype=torch.bool)[None, None, :, :]
            attn_mask = (tril[None, None, :, :] & key_ok) | eye
        else:
            attn_mask = tril[None, None, :, :]
        for layer in self.layers:
            x = layer(x, cos, sin, attn_mask)
        return types.SimpleNamespace(last_hidden_state=self.norm(x))


def load_qwen3_encoder(device="cuda"):
    from safetensors import safe_open

    dev_str = str(device)
    target_dtype = torch.bfloat16 if dev_str.startswith("cuda") else torch.float32
    with torch.device("meta"):
        model = FastQwen3Encoder()
    sd = {}
    with safe_open(QWEN_WEIGHTS, framework="pt", device=dev_str) as f:
        for k in f.keys():
            nk = k[6:] if k.startswith("model.") else k
            sd[nk] = f.get_tensor(k).to(dtype=target_dtype)
    inc = model.load_state_dict(sd, strict=False, assign=True)
    if inc.missing_keys:
        raise RuntimeError(f"Qwen3 missing keys: {inc.missing_keys[:5]}")
    model.init_rope(device)
    model.eval()
    return model, _load_fast_tokenizer()


def _encode_prompts(model, tok, texts, batch_size=128, max_length=96, device="cuda"):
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


class QwenRerankerNet(nn.Module):
    """Lightweight MLP head predicting [logit_fail, logit_trash, logit_keep] from Qwen3-0.6B
    mean-pooled contextual embedding (1024-d) + 8-d structural scene features."""
    def __init__(self, emb_dim=1024, s_dim=8):
        super().__init__()
        self.net = nn.Sequential(
            nn.Linear(emb_dim + s_dim, 128),
            nn.GELU(),
            nn.Dropout(0.2),
            nn.Linear(128, 3),
        )

    def forward(self, q_ctx, s):
        return self.net(torch.cat([q_ctx, s], dim=-1))


class QwenReranker:
    """Runtime GPU batch scorer wrapping Qwen3-0.6B encoder + trained `QwenRerankerNet` head."""
    def __init__(self, path=None, device="cuda"):
        if path is None:
            path = resolve_kb_read_path("qwen_reranker.pt", fallback_path=RERANKER_PATH)
        st = torch.load(path, map_location="cpu", weights_only=False)
        self.head = QwenRerankerNet()
        self.head.load_state_dict(st["state_dict"])
        self.head.eval()
        self.dev = device
        self.encoder, self.tok = load_qwen3_encoder(device=device)

    def score_batch(self, prompts_tags, batch_size=32):
        if not prompts_tags:
            return []
        texts = [", ".join(T) for T in prompts_tags]
        if len(texts) > batch_size:
            order = sorted(range(len(texts)), key=lambda i: len(texts[i]))
            sorted_texts = [texts[i] for i in order]
            emb_sorted = _encode_prompts(
                self.encoder, self.tok, sorted_texts, batch_size=batch_size, max_length=96, device=self.dev
            ).astype(np.float32)
            q_emb = np.empty_like(emb_sorted)
            for src_i, dst_i in enumerate(order):
                q_emb[dst_i] = emb_sorted[src_i]
        else:
            q_emb = _encode_prompts(
                self.encoder, self.tok, texts, batch_size=len(texts), max_length=96, device=self.dev
            ).astype(np.float32)
        s_feats = np.asarray([scene_features(T) for T in prompts_tags], dtype=np.float32)
        with torch.no_grad():
            logits = self.head(torch.from_numpy(q_emb), torch.from_numpy(s_feats)).numpy()
        probs = 1.0 / (1.0 + np.exp(-np.clip(logits, -30.0, 30.0)))
        return [
            {
                "fail": float(probs[i, 0]),
                "trash": float(probs[i, 1]),
                "keep": float(probs[i, 2]),
                "logit_trash": float(logits[i, 1]),
                "logit_keep": float(logits[i, 2]),
            }
            for i in range(len(prompts_tags))
        ]

    def close(self):
        if getattr(self, "encoder", None) is not None:
            del self.encoder
            self.encoder = None
        self.head = None
        self.tok = None
        gc.collect()
        if torch.cuda.is_available():
            torch.cuda.empty_cache()
            torch.cuda.ipc_collect()


def _load_or_seed_cache(cache_path=EMB_CACHE_PATH):
    src = cache_path if os.path.exists(cache_path) else (BENCH_CACHE_PATH if os.path.exists(BENCH_CACHE_PATH) else None)
    if not src:
        return {}
    z = np.load(src, allow_pickle=True)
    return {str(pid): vec for pid, vec in zip(z["pids"], z["emb"])}


def _save_cache_atomic(cache_map, cache_path):
    os.makedirs(os.path.dirname(os.path.abspath(cache_path)), exist_ok=True)
    pids = sorted(cache_map.keys())
    emb = np.stack([cache_map[k] for k in pids]).astype(np.float16) if pids else np.zeros((0, 1024), dtype=np.float16)
    tmp = cache_path + ".tmp.npz"
    with open(tmp, "wb") as f:
        np.savez_compressed(f, pids=np.array(pids, dtype=object), emb=emb)
    os.replace(tmp, cache_path)


def _update_embedding_cache(rows, cache_path=EMB_CACHE_PATH, device="cuda"):
    cache_map = _load_or_seed_cache(cache_path)
    missing = {}
    for r in rows:
        txt = ", ".join(r["all"])
        pid = sha1(txt)
        if pid not in cache_map and pid not in missing:
            missing[pid] = txt

    if missing:
        pids_new = sorted(missing.keys())
        texts_new = [missing[k] for k in pids_new]
        print(f"[qwen-reranker] encoding {len(texts_new)} new prompts on {device} ...", flush=True)
        model, tok = load_qwen3_encoder(device=device)
        emb_new = _encode_prompts(model, tok, texts_new, batch_size=128, max_length=96, device=device)
        del model
        if torch.cuda.is_available():
            torch.cuda.empty_cache()
        for pid, vec in zip(pids_new, emb_new):
            cache_map[pid] = vec
        _save_cache_atomic(cache_map, cache_path)
    elif not os.path.exists(cache_path) and cache_map:
        _save_cache_atomic(cache_map, cache_path)
    return cache_map, len(missing)


def _pack_reranker_tensors(rows, cache_map):
    N = len(rows)
    q_np = np.zeros((N, 1024), dtype=np.float32)
    s_np = np.zeros((N, 8), dtype=np.float32)
    y_np = np.full((N, 3), -1.0, dtype=np.float32)
    w1_np = np.zeros((N, 1), dtype=np.float32)
    for i, r in enumerate(rows):
        pid = sha1(", ".join(r["all"]))
        if pid in cache_map:
            q_np[i] = cache_map[pid].astype(np.float32)
        s_np[i] = scene_features(r["all"])
        w1_np[i, 0] = 1.0 if r.get("round") == "week1" else 0.0
        if r["fail"] is not None:
            y_np[i, 0] = float(r["fail"])
        if r["trash"] is not None:
            y_np[i, 1] = float(r["trash"])
        if r["keep"] is not None:
            y_np[i, 2] = float(r["keep"])
    return q_np, s_np, y_np, w1_np


def _train_head(rows, cache_map, epochs=16, lr=2e-3, dev="cuda"):
    torch.manual_seed(42)
    np.random.seed(42)
    head = QwenRerankerNet().to(dev)
    q_np, s_np, y_np, w1_np = _pack_reranker_tensors(rows, cache_map)
    q_all = torch.from_numpy(q_np).to(dev)
    s_all = torch.from_numpy(s_np).to(dev)
    y_all = torch.from_numpy(y_np).to(dev)
    w1_all = torch.from_numpy(w1_np).to(dev)
    row_w = torch.where(w1_all > 0.5, torch.ones_like(w1_all), torch.full_like(w1_all, 2.5))

    slot_groups = collections.defaultdict(list)
    for idx_r, r in enumerate(rows):
        if r.get("slot") is not None and r.get("round") not in ("week1", None):
            slot_groups[(r["round"], r["slot"], r["cast"])].append(idx_r)

    p_pos, p_neg, p_istr = [], [], []
    for _, idxs in slot_groups.items():
        keeps = [i for i in idxs if rows[i].get("keep") == 1]
        trashes = [i for i in idxs if rows[i].get("trash") == 1]
        passes = [i for i in idxs if rows[i].get("keep") == 0 and rows[i].get("trash") == 0]
        for ik in keeps:
            for it in trashes:
                p_pos.append(ik); p_neg.append(it); p_istr.append(1.0)
            for ip in passes[:3]:
                p_pos.append(ik); p_neg.append(ip); p_istr.append(0.0)
    t_pos = torch.tensor(p_pos, dtype=torch.long, device=dev)
    t_neg = torch.tensor(p_neg, dtype=torch.long, device=dev)
    t_istr = torch.tensor(p_istr, dtype=torch.float32, device=dev)

    opt = torch.optim.AdamW(head.parameters(), lr=lr, weight_decay=8e-3)
    pos_weight = torch.tensor([3.0, 8.0, 4.0], device=dev)
    N = len(rows)

    head.train()
    for _ in range(epochs):
        perm = torch.randperm(N, device=dev)
        for k in range(0, N, 512):
            b = perm[k:k + 512]
            logits = head(q_all[b], s_all[b])
            yb, wb = y_all[b], row_w[b]
            mask = (yb >= 0.0).float() * wb
            bce = F.binary_cross_entropy_with_logits(logits, yb.clamp(min=0.0), pos_weight=pos_weight, reduction="none")
            loss = (bce * mask).sum() / mask.sum().clamp(min=1.0)
            if p_pos:
                r_idx = torch.randint(0, len(t_pos), (min(128, len(t_pos)),), device=dev)
                ip, ineg, is_tr = t_pos[r_idx], t_neg[r_idx], t_istr[r_idx]
                lp, ln = head(q_all[ip], s_all[ip]), head(q_all[ineg], s_all[ineg])
                loss = loss + 0.30 * (-F.logsigmoid(lp[:, 2] - ln[:, 2] - 0.25).mean())
                if is_tr.sum() > 0:
                    loss = loss + 0.25 * ((-F.logsigmoid(ln[:, 1] - lp[:, 1] - 0.25) * is_tr).sum() / is_tr.sum())
            opt.zero_grad()
            loss.backward()
            torch.nn.utils.clip_grad_norm_(head.parameters(), 1.0)
            opt.step()
    return head.cpu().eval()


def _split_group_key(r):
    if r.get("slot") is not None:
        return ("slot", r["round"], r["slot"], r["cast"])
    return ("prompt", sha1(r["cast"], ",".join(sorted(r["tags"]))))


def fit_qwen_reranker_staged(out_path=None, extra_rows=None, current_path=_UNSET, device="auto",
                             epochs=16, db_path=None, cache_path=EMB_CACHE_PATH, user_only=False):
    """Incrementally encode new prompts, validate Qwen3 reranker head strictly out-of-sample, then fit on all rows."""
    _, default_reranker = default_kb_paths()
    if out_path is None:
        out_path = default_reranker
    if current_path is _UNSET:
        current_path = default_reranker
    dev = device if device != "auto" else ("cuda" if torch.cuda.is_available() else "cpu")
    rows = load_all_datasets(extra_rows=extra_rows, db_path=db_path, user_only=user_only)
    cache_map, n_new = _update_embedding_cache(rows, cache_path=cache_path, device=dev)

    old_st = None
    old_rounds = set()
    old_oos = {}
    if current_path and os.path.exists(current_path):
        old_st = torch.load(current_path, map_location="cpu", weights_only=False)
        old_rounds = set(old_st.get("trained_rounds") or [])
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
        and bool(old_rounds)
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
        random.Random("qwen-reranker-holdout-unseen").shuffle(gkeys)
        n_hold = max(1, int(0.25 * len(gkeys)))
        hold_set = set(gkeys[:n_hold])
        holdout_rows = [rows[i] for gk in gkeys[:n_hold] for i in unseen_groups[gk]]
        tr_rows = [r for r in rows if _split_group_key(r) not in hold_set or r.get("round") in ("week1", None)]
    else:
        gkeys = sorted(all_groups.keys(), key=lambda x: str(x))
        random.Random("qwen-reranker-holdout").shuffle(gkeys)
        n_hold = max(1, int(0.10 * len(gkeys))) if gkeys else 0
        holdout_rows = [rows[i] for gk in gkeys[:n_hold] for i in all_groups[gk]]
        tr_rows = base_rows + [rows[i] for gk in gkeys[n_hold:] for i in all_groups[gk]]

    new_keep_auc, new_trash_auc, old_keep_auc, old_trash_auc = None, None, None, None
    if holdout_rows:
        qh, sh, _, _ = _pack_reranker_tensors(holdout_rows, cache_map)
        qh_t, sh_t = torch.from_numpy(qh), torch.from_numpy(sh)
        y_kp = [r["keep"] for r in holdout_rows]
        y_tr = [r["trash"] for r in holdout_rows]

        head_eval = _train_head(tr_rows, cache_map, epochs=epochs, dev=dev)
        with torch.no_grad():
            n_probs = 1.0 / (1.0 + np.exp(-np.clip(head_eval(qh_t, sh_t).numpy(), -30.0, 30.0)))
        new_trash_auc = _auc(y_tr, n_probs[:, 1])
        new_keep_auc = _auc(y_kp, n_probs[:, 2])

        if can_compare_direct:
            old_head = QwenRerankerNet()
            old_head.load_state_dict(old_st["state_dict"])
            old_head.eval()
            with torch.no_grad():
                o_probs = 1.0 / (1.0 + np.exp(-np.clip(old_head(qh_t, sh_t).numpy(), -30.0, 30.0)))
            old_trash_auc = _auc(y_tr, o_probs[:, 1])
            old_keep_auc = _auc(y_kp, o_probs[:, 2])
        elif old_oos:
            old_trash_auc = old_oos.get("trash_auc")
            old_keep_auc = old_oos.get("keep_auc")

    head_full = _train_head(rows, cache_map, epochs=epochs, dev=dev)
    trained_rounds = sorted({r["round"] for r in rows if r.get("round")})
    oos_metrics = {"trash_auc": new_trash_auc, "keep_auc": new_keep_auc}
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    tmp = out_path + ".tmp"
    torch.save({
        "state_dict": head_full.state_dict(),
        "n_rows": len(rows),
        "trained_rounds": trained_rounds,
        "oos_metrics": oos_metrics,
    }, tmp)
    os.replace(tmp, out_path)
    if torch.cuda.is_available():
        torch.cuda.empty_cache()

    return {
        "n_rows": len(rows),
        "n_holdout": len(holdout_rows),
        "new_encoded": n_new,
        "old_keep_auc": round(old_keep_auc, 4) if old_keep_auc is not None else None,
        "new_keep_auc": round(new_keep_auc, 4) if new_keep_auc is not None else None,
        "old_trash_auc": round(old_trash_auc, 4) if old_trash_auc is not None else None,
        "new_trash_auc": round(new_trash_auc, 4) if new_trash_auc is not None else None,
    }
