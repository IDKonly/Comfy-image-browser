"""Reproducible Taste-Free Danbooru Base Suite builder and sanitizer (`tools/v3/base_suite.py`).

Builds an immutable `base_suite` (`best.pt`, `corpus.json`, `policy.json`, `active_meta.json`)
trained exclusively on objectively filtered Danbooru post tag lists with:
  - ZERO personal user splits (`ts`, `keep`, `fail`, `pass`, `keep_hold_r78`),
  - ZERO author subjective dislike filters (`is_disliked` is never applied),
  - ZERO named character / copyright tags (`category in (3, 4)` stripped from `danbooru_plan`),
  - EXACT-ZERO LoRA adapter tensors across `loras.ts.*`, `loras.keep.*`, and `loras.fail.*`,
  - Neutral `policy.json` (`0.0` weights, empty `explore_arms` and `arm_stats`),
  - `active_meta.json` with `{"mode": "base", "schema_version": 1, "label": "Danbooru Base (Taste-Free)"}`.

Usage:
  python -X utf8 -m v3.base_suite build --out <dir> [--pool <path>] [--danbooru-csv <path>]
                                        [--device auto|cpu|cuda] [--epochs N] [--max-posts N]
                                        [--dim D] [--layers L] [--heads H] [--rank R]
  python -X utf8 -m v3.base_suite verify --suite <dir> [--danbooru-csv <path>]
"""
from __future__ import annotations

import argparse
import collections
import csv
import gzip
import json
import math
import os
import random
import sys

import torch

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
EXP = os.path.normpath(os.path.join(TOOLS, "..", "experiments"))
for _p in (TOOLS, os.path.join(EXP, "multicast"), os.path.join(EXP, "autoloop"), os.path.join(EXP, "py")):
    if os.path.isdir(_p) and _p not in sys.path:
        sys.path.append(_p)

from tag_policy import is_anomaly, is_defect  # noqa: E402
from v3.danbooru_pool import (  # noqa: E402
    BOOKKEEPING,
    BOOKKEEPING_WORDS,
    CROWD,
    FURRY_WORDS,
    HARM_WORDS,
    MINORS,
    STYLE,
    STYLE_WORDS,
    VIEWS,
)
from v3.lm import (  # noqa: E402
    CAST_TAGS,
    GIVEN,
    MIN_TAG,
    SPECIAL,
    build_comp_tables,
    encode,
    refine_facets,
    save_atomic,
)
from v3.lora_lm import (  # noqa: E402
    MultiLoRAGPT,
    loss_of,
    make_batches,
    suite_line,
)
from v3.store import resolve_danbooru_csv_path  # noqa: E402

DEFAULT_SEED_POOL = os.path.join(HERE, "kb", "danbooru_base_seed.jsonl.gz")
BASE_ACTIVE_META = {
    "mode": "base",
    "schema_version": 1,
    "label": "Danbooru Base (Taste-Free)",
}
BASE_POLICY = {
    "exploit": {
        "w_ts": 0.0,
        "w_keep": 0.0,
        "w_fail": 0.0,
        "w_ml_step": 0.0,
        "novel_bonus": 0.0,
    },
    "explore_arms": {},
    "arm_stats": {},
}
REQUIRED_SUITE_FILES = ("best.pt", "corpus.json", "policy.json", "active_meta.json")
FORBIDDEN_SPLITS = frozenset({"ts", "keep", "fail", "pass", "keep_hold_r78"})


def _load_danbooru_csv_tables(danbooru_csv: str | None = None) -> tuple[dict[str, int], dict[str, int]]:
    """Return `(category_by_tag, post_count_by_tag)` with lowercase space-separated keys."""
    csv_path = danbooru_csv or resolve_danbooru_csv_path()
    cat: dict[str, int] = {}
    count: dict[str, int] = {}
    if not csv_path or not os.path.isfile(csv_path):
        return cat, count
    with open(csv_path, encoding="utf-8", errors="replace") as fh:
        for row in csv.reader(fh):
            if len(row) < 2 or not row[1].strip().isdigit():
                continue
            name = row[0].strip().lower().replace("_", " ")
            if not name:
                continue
            cat[name] = int(row[1].strip())
            if len(row) > 2 and row[2].strip().isdigit():
                count[name] = int(row[2].strip())
    return cat, count


def _iter_pool_records(pool_path: str):
    if not os.path.isfile(pool_path):
        raise FileNotFoundError(f"Danbooru pool file does not exist: {pool_path}")
    opener = gzip.open if pool_path.lower().endswith(".gz") else open
    with opener(pool_path, "rt", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            yield json.loads(line)


def _is_objective_danbooru_tag(tag: str, cat: dict[str, int]) -> bool:
    """Objective-only tag filter (drawing defects, anomalies, style/bookkeeping/harm,
    character/copyright/cosplay). NEVER applies subjective `is_disliked` rules."""
    if not tag or tag in CAST_TAGS:
        return False
    if is_defect(tag) or is_anomaly(tag):
        return False
    if cat.get(tag) in (3, 4) or cat.get(tag.replace(" ", "_")) in (3, 4):
        return False
    if "(cosplay)" in tag:
        return False
    if tag in STYLE or tag in BOOKKEEPING:
        return False
    if any(w in tag for w in STYLE_WORDS):
        return False
    if any(w in tag for w in FURRY_WORDS):
        return False
    if any(w in tag for w in BOOKKEEPING_WORDS):
        return False
    if any(w in tag for w in HARM_WORDS):
        return False
    return True


def _resolve_train_device(device: str) -> str:
    dev = (device or "auto").strip().lower()
    if dev not in ("auto", "cpu", "cuda"):
        raise ValueError(f"invalid device: {device!r} (expected auto, cpu, or cuda)")
    if dev == "cpu":
        return "cpu"
    if dev == "cuda":
        if not torch.cuda.is_available():
            raise RuntimeError("CUDA requested, but PyTorch CUDA is unavailable")
        return "cuda"
    if torch.cuda.is_available():
        try:
            _ = torch.zeros(1, device="cuda")
            return "cuda"
        except (RuntimeError, AssertionError) as exc:
            print(f"! CUDA probe failed ({exc}); falling back to cpu", file=sys.stderr, flush=True)
            return "cpu"
    return "cpu"


def _write_json_atomic(path: str, payload: dict) -> None:
    parent = os.path.dirname(os.path.abspath(path))
    if parent:
        os.makedirs(parent, exist_ok=True)
    tmp = f"{path}.{os.getpid()}.tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(payload, fh, ensure_ascii=False, indent=2)
    os.replace(tmp, path)


def _zero_all_loras(net: MultiLoRAGPT) -> None:
    with torch.no_grad():
        for adapter_name in ("ts", "keep", "fail"):
            for param in net.loras[adapter_name].parameters():
                param.zero_()


def _select_balanced_plan_rows(
    lines: list[dict],
    plan_per_bucket: int = 500,
    seed: int = 42,
) -> list[dict]:
    """Select balanced neutral `danbooru_plan` scene skeletons across `(cast, rating)`."""
    buckets: dict[tuple[str, str], list[dict]] = collections.defaultdict(list)
    for row in lines:
        buckets[(row["cast"], row["rating"])].append(row)

    rng = random.Random(seed)
    out: list[dict] = []
    for key in (("solo", "sfw"), ("solo", "nsfw"), ("pair", "sfw"), ("pair", "nsfw")):
        items = list(buckets.get(key, ()))
        rng.shuffle(items)
        for row in items[:plan_per_bucket]:
            plan_row = dict(row)
            plan_row["split"] = "danbooru_plan"
            plan_row.pop("origin", None)
            plan_row.pop("culprits", None)
            out.append(plan_row)
    return out


def build_base_suite(
    out_dir: str,
    pool_path: str | None = None,
    danbooru_csv: str | None = None,
    device: str = "auto",
    epochs: int = 12,
    max_posts: int | None = None,
    dim: int = 384,
    layers: int = 6,
    heads: int = 6,
    rank: int = 24,
    seed: int = 42,
    min_tag: int = MIN_TAG,
    min_danbooru: int = 200,
    plan_per_bucket: int = 500,
    batch_size: int = 64,
) -> dict:
    """Build and verify an immutable, taste-free Danbooru Base Suite in `out_dir`."""
    from treegen import Facets, TREES

    eff_pool = pool_path or DEFAULT_SEED_POOL
    cat, count = _load_danbooru_csv_tables(danbooru_csv)

    posts = list(_iter_pool_records(eff_pool))
    posts.sort(key=lambda p: (-(int(p.get("score") or 0)), int(p.get("id") or 0)))
    if max_posts is not None and max_posts > 0:
        posts = posts[: int(max_posts)]

    danbooru_raw: list[tuple[str, list[str]]] = []
    for p in posts:
        raw_gen = p.get("general") or []
        G = [str(t).replace("_", " ").strip().lower() for t in raw_gen if str(t).strip()]
        S = set(G)
        if (
            "1girl" not in S
            or (S & VIEWS)
            or (S & CROWD)
            or (S & MINORS)
            or any(w in t for t in S for w in FURRY_WORDS)
            or any(is_anomaly(t) for t in S)
        ):
            continue
        cast = "pair" if "1boy" in S else "solo"
        if cast == "solo" and "solo" not in S:
            continue
        body = [
            t
            for t in dict.fromkeys(G)
            if _is_objective_danbooru_tag(t, cat)
            and (not count or min_danbooru <= 0 or count.get(t, 0) >= min_danbooru)
        ]
        if len(body) >= 6:
            danbooru_raw.append((cast, body))

    if not danbooru_raw:
        raise ValueError(f"No usable Danbooru posts remained after objective filtering ({eff_pool})")

    tag_counter: collections.Counter[str] = collections.Counter()
    for _, body in danbooru_raw:
        tag_counter.update(set(body))

    eff_min_tag = max(1, int(min_tag))
    vocab = sorted(t for t, c in tag_counter.items() if c >= eff_min_tag)
    if not vocab:
        raise ValueError(f"Empty vocabulary after min_tag={eff_min_tag} filtering")

    fac = Facets(vocab)
    refine_facets(fac)

    train_lines: list[dict] = []
    for cast, body in danbooru_raw:
        row = suite_line(fac, cast, body, "danbooru")
        if row is not None:
            train_lines.append(row)

    casts_present = {r["cast"] for r in train_lines}
    if not {"solo", "pair"}.issubset(casts_present):
        raise ValueError(
            f"Base Suite requires both 'solo' and 'pair' Danbooru posts; found casts={sorted(casts_present)}"
        )

    full_vocab = SPECIAL + GIVEN + vocab
    comp_meta = build_comp_tables(full_vocab, train_lines)
    plan_corpus = _select_balanced_plan_rows(train_lines, plan_per_bucket=plan_per_bucket, seed=seed)

    ix = {t: i for i, t in enumerate(full_vocab)}
    pad = ix["<pad>"]
    dev = _resolve_train_device(device)

    rng = random.Random(seed)
    torch.manual_seed(seed)
    idxs = list(range(len(train_lines)))
    rng.shuffle(idxs)
    n_val = max(1, int(0.05 * len(idxs)))
    if len(idxs) > 1:
        n_val = min(n_val, len(idxs) - 1)
        va_idx = idxs[:n_val]
        tr_idx = idxs[n_val:]
    else:
        va_idx = idxs
        tr_idx = idxs

    net = MultiLoRAGPT(
        len(full_vocab),
        comp_meta,
        dim=int(dim),
        layers=int(layers),
        heads=int(heads),
        r=int(rank),
    ).to(dev)
    _zero_all_loras(net)
    net.set_lora_weights(0.0, 0.0, 0.0)
    net.freeze_loras_only_base()

    no_decay_ids = {
        id(net.tok.weight),
        id(net.pos.weight),
        id(net.head_emb.weight),
        id(net.mod_emb.weight),
        id(net.facet_emb.weight),
        id(net.struct_emb.weight),
    }
    decay_p = [p for p in net.parameters() if p.requires_grad and id(p) not in no_decay_ids and p.ndim >= 2]
    nodec_p = [p for p in net.parameters() if p.requires_grad and (id(p) in no_decay_ids or p.ndim < 2)]
    opt = torch.optim.AdamW(
        [
            {"params": decay_p, "weight_decay": 0.05},
            {"params": nodec_p, "weight_decay": 0.0},
        ],
        lr=6e-4,
    )

    va_items = [encode(train_lines[i], ix, random.Random(i), 0.0, "r8") for i in va_idx]
    best_val: float | None = None
    best_ep = 0
    best_state: dict[str, torch.Tensor] | None = None

    n_epochs = max(1, int(epochs))
    for ep in range(n_epochs):
        net.train()
        tr_items = [encode(train_lines[i], ix, rng, 0.3, "r8") for i in tr_idx]
        rng.shuffle(tr_items)
        tot_loss, n_seen = 0.0, 0
        for x, no in make_batches(tr_items, pad, dev, size=max(1, int(batch_size))):
            loss = loss_of(net, x, no, pad)
            opt.zero_grad()
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            opt.step()
            tot_loss += float(loss.detach()) * len(x)
            n_seen += len(x)

        net.eval()
        with torch.no_grad():
            vl = sum(
                float(loss_of(net, x, no, pad)) * len(x)
                for x, no in make_batches(va_items, pad, dev, size=max(1, int(batch_size) * 2))
            )
            vloss = vl / max(len(va_items), 1)

        mark = ""
        if best_val is None or vloss < best_val:
            best_val = vloss
            best_ep = ep + 1
            mark = "  best"
            _zero_all_loras(net)
            best_state = {k: v.detach().cpu().clone() for k, v in net.state_dict().items()}
        print(
            f"[Danbooru Base] ep {ep + 1:2d}/{n_epochs}: "
            f"train {tot_loss / max(n_seen, 1):.3f}  val {vloss:.3f} (ppl {math.exp(min(vloss, 20.0)):.1f}){mark}",
            flush=True,
        )
        if ep + 1 - best_ep >= 5:
            break

    if best_state is not None:
        net.load_state_dict(best_state)
    _zero_all_loras(net)
    net.set_lora_weights(0.0, 0.0, 0.0)
    net.eval()

    os.makedirs(out_dir, exist_ok=True)
    model_cfg = {"dim": int(dim), "layers": int(layers), "heads": int(heads), "r": int(rank)}
    ckpt_path = os.path.join(out_dir, "best.pt")
    save_atomic(
        {
            "model": {k: v.detach().cpu() for k, v in net.state_dict().items()},
            "vocab": full_vocab,
            "arch": "r8_lora",
            "arch_meta": comp_meta,
            "model_cfg": model_cfg,
            "mode": "base",
            "schema_version": 1,
            "held_out": float(best_val if best_val is not None else 0.0),
            "epoch": int(best_ep),
        },
        ckpt_path,
    )

    split_counts = collections.Counter(r["split"] for r in plan_corpus)
    _write_json_atomic(
        os.path.join(out_dir, "corpus.json"),
        {
            "vocab": full_vocab,
            "comp_meta": comp_meta,
            "step_names": {k: [s for s, _ in v] for k, v in TREES.items()},
            "split_counts": dict(split_counts),
            "corpus": plan_corpus,
        },
    )
    _write_json_atomic(os.path.join(out_dir, "policy.json"), BASE_POLICY)
    _write_json_atomic(os.path.join(out_dir, "active_meta.json"), BASE_ACTIVE_META)

    report = verify_base_suite(out_dir, danbooru_csv=danbooru_csv)
    return {
        "out_dir": os.path.abspath(out_dir),
        "mode": "base",
        "device": dev,
        "vocab_size": len(full_vocab),
        "train_lines": len(train_lines),
        "plan_lines": len(plan_corpus),
        "held_out": float(best_val if best_val is not None else 0.0),
        "epoch": int(best_ep),
        "model_cfg": model_cfg,
        "verified": report,
    }


def verify_base_suite(suite_dir: str, danbooru_csv: str | None = None) -> dict:
    """Verify all Taste-Free Base Suite sanitizer invariants. Raises `ValueError` on any violation."""
    if not suite_dir or not os.path.isdir(suite_dir):
        raise ValueError(f"Base Suite directory does not exist: {suite_dir}")

    for fname in REQUIRED_SUITE_FILES:
        fpath = os.path.join(suite_dir, fname)
        if not os.path.isfile(fpath):
            raise ValueError(f"Missing required Base Suite artifact: {fname}")

    # 1. Verify active_meta.json
    with open(os.path.join(suite_dir, "active_meta.json"), encoding="utf-8") as fh:
        meta = json.load(fh)
    if not isinstance(meta, dict) or meta.get("mode") != "base":
        raise ValueError(f"active_meta.json must have mode == 'base', got: {meta!r}")
    if meta.get("schema_version") != 1:
        raise ValueError(f"active_meta.json must have schema_version == 1, got: {meta!r}")
    if not str(meta.get("label") or "").strip():
        raise ValueError(f"active_meta.json must have a non-empty label, got: {meta!r}")

    # 2. Verify policy.json
    with open(os.path.join(suite_dir, "policy.json"), encoding="utf-8") as fh:
        policy = json.load(fh)
    exploit = policy.get("exploit") if isinstance(policy, dict) else None
    if not isinstance(exploit, dict):
        raise ValueError(f"policy.json missing 'exploit' object: {policy!r}")
    for key in ("w_ts", "w_keep", "w_fail", "w_ml_step", "novel_bonus"):
        val = exploit.get(key)
        if val is None or float(val) != 0.0:
            raise ValueError(f"policy.json exploit.{key} must be 0.0 in Base Mode, got {val!r}")
    if policy.get("explore_arms"):
        raise ValueError(f"policy.json explore_arms must be empty in Base Mode, got {policy.get('explore_arms')!r}")
    if policy.get("arm_stats"):
        raise ValueError(f"policy.json arm_stats must be empty in Base Mode, got {policy.get('arm_stats')!r}")

    # 3. Verify corpus.json
    with open(os.path.join(suite_dir, "corpus.json"), encoding="utf-8") as fh:
        cdata = json.load(fh)
    vocab = cdata.get("vocab")
    corpus = cdata.get("corpus")
    if not isinstance(vocab, list) or not vocab:
        raise ValueError("corpus.json must contain a non-empty vocab list")
    if not isinstance(corpus, list) or not corpus:
        raise ValueError("corpus.json must contain non-empty danbooru_plan rows")

    cat, _ = _load_danbooru_csv_tables(danbooru_csv)
    plan_casts: set[str] = set()
    leaked_char_tags: list[str] = []
    for idx, row in enumerate(corpus):
        split = row.get("split")
        if split in FORBIDDEN_SPLITS or split != "danbooru_plan":
            raise ValueError(f"corpus.json row {idx} has forbidden/non-base split {split!r}")
        cast = row.get("cast")
        if cast in ("solo", "pair"):
            plan_casts.add(cast)
        for tag in row.get("tags") or ():
            norm = str(tag).strip().lower().replace("_", " ")
            if cat.get(norm) in (3, 4) or cat.get(norm.replace(" ", "_")) in (3, 4):
                leaked_char_tags.append(norm)
    if not {"solo", "pair"}.issubset(plan_casts):
        raise ValueError(f"danbooru_plan must contain both 'solo' and 'pair' rows; found {sorted(plan_casts)}")
    if leaked_char_tags:
        raise ValueError(
            f"danbooru_plan leaked character/copyright tags (category 3/4): {sorted(set(leaked_char_tags))[:10]}"
        )

    # 4. Verify best.pt weights
    ckpt = torch.load(os.path.join(suite_dir, "best.pt"), map_location="cpu", weights_only=False)
    state_dict = ckpt.get("model") if isinstance(ckpt, dict) else None
    if not isinstance(state_dict, dict) or not state_dict:
        raise ValueError("best.pt missing non-empty 'model' state_dict")

    lora_tensor_counts = {"ts": 0, "keep": 0, "fail": 0}
    nonzero_base_tensors = 0
    for key, tensor in state_dict.items():
        if not isinstance(tensor, torch.Tensor):
            continue
        if key.startswith("loras."):
            parts = key.split(".")
            adapter = parts[1] if len(parts) > 1 else ""
            if adapter in lora_tensor_counts:
                lora_tensor_counts[adapter] += 1
            nz = int(torch.count_nonzero(tensor).item())
            if nz != 0:
                raise ValueError(f"LoRA tensor {key!r} must be exact zeros in Base Suite (found {nz} non-zero entries)")
        else:
            if not bool(torch.isfinite(tensor).all().item()):
                # Causal mask buffer contains -inf above the diagonal by design; skip `mask` buffer.
                if key != "mask":
                    raise ValueError(f"Base tensor {key!r} contains NaN or Inf values")
            if int(torch.count_nonzero(tensor).item()) > 0:
                nonzero_base_tensors += 1

    for adapter, cnt in lora_tensor_counts.items():
        if cnt == 0:
            raise ValueError(f"best.pt missing expected loras.{adapter}.* tensors")
    if nonzero_base_tensors == 0:
        raise ValueError("best.pt base tensors are unexpectedly all zero")

    return {
        "ok": True,
        "mode": "base",
        "vocab_size": len(vocab),
        "plan_rows": len(corpus),
        "plan_casts": sorted(plan_casts),
        "lora_zero_tensors": sum(lora_tensor_counts.values()),
        "nonzero_base_tensors": nonzero_base_tensors,
    }


def _build_arg_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(description="Build or verify a Taste-Free Danbooru Base Suite.")
    sub = ap.add_subparsers(dest="cmd", required=True)

    b = sub.add_parser("build", help="Build and sanitize a Taste-Free Danbooru Base Suite")
    b.add_argument("--out", required=True, help="Output directory for base_suite")
    b.add_argument("--pool", default=None, help="Danbooru pool .jsonl or .jsonl.gz (default: bundled seed)")
    b.add_argument("--danbooru-csv", default=None, help="Path to danbooru.csv for category/count filtering")
    b.add_argument("--device", default="auto", choices=("auto", "cpu", "cuda"))
    b.add_argument("--epochs", type=int, default=12)
    b.add_argument("--max-posts", type=int, default=None)
    b.add_argument("--dim", type=int, default=384)
    b.add_argument("--layers", type=int, default=6)
    b.add_argument("--heads", type=int, default=6)
    b.add_argument("--rank", type=int, default=24)
    b.add_argument("--seed", type=int, default=42)
    b.add_argument("--min-tag", type=int, default=MIN_TAG)
    b.add_argument("--min-danbooru", type=int, default=200)
    b.add_argument("--plan-per-bucket", type=int, default=500)
    b.add_argument("--batch-size", type=int, default=64)

    v = sub.add_parser("verify", help="Verify Taste-Free Base Suite invariants")
    v.add_argument("--suite", required=True, help="Path to base_suite directory")
    v.add_argument("--danbooru-csv", default=None, help="Path to danbooru.csv for category verification")
    return ap


def main(argv: list[str] | None = None) -> int:
    ap = _build_arg_parser()
    args = ap.parse_args(argv)
    if args.cmd == "build":
        res = build_base_suite(
            out_dir=args.out,
            pool_path=args.pool,
            danbooru_csv=args.danbooru_csv,
            device=args.device,
            epochs=args.epochs,
            max_posts=args.max_posts,
            dim=args.dim,
            layers=args.layers,
            heads=args.heads,
            rank=args.rank,
            seed=args.seed,
            min_tag=args.min_tag,
            min_danbooru=args.min_danbooru,
            plan_per_bucket=args.plan_per_bucket,
            batch_size=args.batch_size,
        )
        print(json.dumps(res, ensure_ascii=False, indent=2), flush=True)
        return 0
    if args.cmd == "verify":
        try:
            res = verify_base_suite(args.suite, danbooru_csv=args.danbooru_csv)
        except ValueError as exc:
            print(f"BASE SUITE VERIFY FAILED: {exc}", file=sys.stderr, flush=True)
            return 1
        print(json.dumps(res, ensure_ascii=False, indent=2), flush=True)
        return 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
