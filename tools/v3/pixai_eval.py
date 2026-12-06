"""Offline Head-to-Head Evaluation of Vision Taggers as Rendering Failure & Preference Judges:
`wd-eva02-large-v3` (448x448, 10,861 tags) vs `pixai-labs/pixai-tagger-v1.0` (1008x1008 ViTDet, 30,877 tags).

Zero new image rendering is performed. Uses existing user-classified PNGs on disk across rounds r1..r8,
caches `pixai-tagger-v1.0` readings (prob >= 0.05) into `v3.sqlite` (`tagger = 'pixai-tagger-v1.0'`),
and evaluates:
  1. 5-Fold Prompt-Grouped Cross-Validated Trash ROC-AUC (Seen-only vs Unasked-Gap `+t` vs Full PicJudge)
  2. Identical-Seed Within-Slot Ranking Win-Rate:
     - `Trash vs Keep` (same seed, different prompt)
     - `Trash vs Pass` (same seed, different prompt)
     - `Keep vs Pass`  (same seed, different prompt)
  3. Synergy with Pre-Render `FailurePreferenceML` Critic
  4. Top discriminative failure features (`seen` and `+unasked`) captured by `pixai-tagger-v1.0` vs `wd-eva02`

Usage:
  "E:\\ComfyUI_windows_portable_nvidia\\python_embeded\\python.exe" tools\\v3\\pixai_eval.py tag
  "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" tools\\v3\\pixai_eval.py eval
"""
import argparse
import collections
from concurrent.futures import ThreadPoolExecutor
import gc
import json
import math
import os
import random
import sys
import time

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from v3.loop import where  # noqa: E402
from v3.store import batch as db_batch, connection, set_tagger, tags_of  # noqa: E402

EVA_NAME = "wd-eva02-large-v3"
PIXAI_NAME = "pixai-tagger-v1.0"
PIXAI_REPO = "pixai-labs/pixai-tagger-v1.0"
FLOOR = 0.05
ROUNDS = ("r1", "r2", "r3", "r4", "r5", "r7", "r8")


def resolve_png(path):
    """Locate a render's current PNG path on disk (root, _Keep, or _Trash)."""
    if not path:
        return None
    if os.path.exists(path):
        return path
    d, b = os.path.dirname(path), os.path.basename(path)
    if os.path.basename(d) in ("_Keep", "_Trash"):
        d = os.path.dirname(d)
    for sub in ("_Keep", "_Trash", ""):
        cand = os.path.join(d, sub, b) if sub else os.path.join(d, b)
        if os.path.exists(cand):
            return cand
    return None


def build_eval_cohort(con):
    """Selects a complete case-slot + recent-round cohort from r1..r8 where wd-eva02 readings and PNGs exist:
      - 100% of all Trash renders across r1..r8 (all 715 Trash renders)
      - 100% of all Keep and Pass renders sharing the same (round, slot, cast) as any Trash render in r1..r8
      - 100% of all Keep renders in r7 and r8 + same-slot Pass renders (up to 2 per slot)
    Returns list of dicts with render metadata."""
    eva_map = dict(con.execute("SELECT render_id, tags FROM tagger WHERE tagger = ?", (EVA_NAME,)).fetchall())
    pix_map = dict(con.execute("SELECT render_id, tags FROM tagger WHERE tagger = ?", (PIXAI_NAME,)).fetchall())

    # Map (folder, name) -> slot from job table
    slot_by_file = {}
    for pl, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') IN (%s)"
        % ",".join("?" * len(ROUNDS)),
        ROUNDS,
    ):
        p = json.loads(pl)
        if p.get("dup_of") or p.get("arm") == "dup":
            continue
        slot_by_file[(p["round"], p["name"] + ".png")] = (p.get("slot"), p.get("arm"), p.get("cast"))

    all_items = []
    q = """SELECT r.id, r.source, r.seed, r.file, p.text
           FROM render r JOIN prompt p ON p.id = r.prompt_id
           WHERE r.source LIKE 'eval:r%' AND r.file IS NOT NULL"""
    for rid, src, seed, fpath, text in con.execute(q):
        parts = src.split(":")
        if len(parts) < 3 or parts[1] not in ROUNDS or parts[2] == "dup":
            continue
        rnd = parts[1]
        if rid not in eva_map:
            continue
        real_path = resolve_png(fpath)
        if not real_path:
            continue
        verdict = where(fpath)
        if not verdict:
            continue
        bname = os.path.basename(fpath)
        slot, arm, cast = slot_by_file.get((rnd, bname), (None, parts[2], parts[3] if len(parts) > 3 else "solo"))
        T = [t.replace("_", " ").strip() for t in tags_of(text) if t.strip()]
        if not cast:
            cast = "pair" if "1boy" in T else "solo"
        all_items.append({
            "render_id": rid,
            "round": rnd,
            "slot": slot,
            "arm": arm,
            "cast": cast,
            "seed": seed,
            "file": real_path,
            "text": text,
            "written": T,
            "verdict": verdict,
            "trash": int(verdict == "trash"),
            "keep": int(verdict == "keep"),
            "has_pixai": rid in pix_map,
        })

    # In all v3 rounds (r1..r8), arms in the same paired slot share the exact same (round, cast, seed)
    by_slot = collections.defaultdict(list)
    for it in all_items:
        slot_key = it["slot"] if it["slot"] is not None else it["seed"]
        it["slot_key"] = slot_key
        by_slot[(it["round"], slot_key, it["cast"])].append(it)

    selected_ids = set()
    rng = random.Random(20261101)
    for (rnd, _, _), group in by_slot.items():
        has_trash = any(x["trash"] == 1 for x in group)
        has_keep = any(x["keep"] == 1 for x in group)
        if has_trash:
            # Include all Trash and Keep renders in this seed slot, plus up to 2 Pass renders
            trashes = [x for x in group if x["trash"] == 1]
            keeps = [x for x in group if x["keep"] == 1]
            passes = [x for x in group if x["verdict"] == "pass"]
            rng.shuffle(passes)
            for x in trashes + keeps + passes[:2]:
                selected_ids.add(x["render_id"])
        elif rnd in ("r7", "r8") and has_keep:
            # Include up to 1 Keep and 1 Pass render per Keep slot in r7/r8 for balanced modern round evaluation
            keeps = [x for x in group if x["keep"] == 1]
            passes = [x for x in group if x["verdict"] == "pass"]
            rng.shuffle(keeps)
            rng.shuffle(passes)
            for x in keeps[:1] + passes[:1]:
                selected_ids.add(x["render_id"])

    cohort = [it for it in all_items if it["render_id"] in selected_ids]
    return cohort


def run_pixai_tagging(_args=None):
    """Load `pixai-labs/pixai-tagger-v1.0` in bfloat16 on CUDA, run batched inference with multi-threaded
    image preprocessing on all untagged cohort images, and persist results into `v3.sqlite`."""
    import PIL.Image as Image
    import torch
    from transformers import AutoImageProcessor, AutoModel

    with connection() as con:
        cohort = build_eval_cohort(con)
        todo = [it for it in cohort if not it["has_pixai"]]
        print(f"Cohort size: {len(cohort)} images across r1..r8 "
              f"(Trash={sum(x['trash'] for x in cohort)}, Keep={sum(x['keep'] for x in cohort)}, "
              f"Pass={sum(x['verdict']=='pass' for x in cohort)})", flush=True)
        print(f"Already tagged with {PIXAI_NAME}: {len(cohort) - len(todo)} | Remaining to tag: {len(todo)}", flush=True)
        if not todo:
            return

        dev = "cuda" if torch.cuda.is_available() else "cpu"
        print(f"Loading {PIXAI_REPO} on {dev} (bfloat16)...", flush=True)
        t0 = time.time()
        processor = None
        model = None
        t_in = None
        try:
            processor = AutoImageProcessor.from_pretrained(PIXAI_REPO, trust_remote_code=True)
            model = AutoModel.from_pretrained(PIXAI_REPO, trust_remote_code=True, torch_dtype=torch.bfloat16).to(dev)
            model.eval()
            tags_list = list(model.config.tags)
            size = getattr(processor, "size", 1008)
            print(f"Loaded {PIXAI_REPO} in {time.time() - t0:.1f}s ({len(tags_list)} tags, input size {size}x{size})", flush=True)

            def load_and_pad(item):
                try:
                    with Image.open(item["file"]) as im:
                        if im.mode != "RGB":
                            rgba = im.convert("RGBA")
                            canvas = Image.new("RGBA", rgba.size, (255, 255, 255))
                            canvas.alpha_composite(rgba)
                            img = canvas.convert("RGB")
                        else:
                            img = im.copy()
                    w, h = img.size
                    if h != size or w != size:
                        r = min(size / h, size / w)
                        nh, nw = int(h * r), int(w * r)
                        img = img.resize((nw, nh), Image.BILINEAR)
                        pad_img = Image.new("RGB", (size, size), (0, 0, 0))
                        pad_img.paste(img, ((size - nw) // 2, (size - nh) // 2))
                        img = pad_img
                    arr = np.asarray(img, dtype=np.uint8)
                    return item["render_id"], arr
                except Exception as exc:
                    print(f"! pixai_eval unreadable image {item['file']}: {exc}", file=sys.stderr, flush=True)
                    return item["render_id"], None

            batch_size = 16
            done = 0
            t_start = time.time()
            with ThreadPoolExecutor(max_workers=8) as pool:
                for k in range(0, len(todo), batch_size):
                    chunk = todo[k:k + batch_size]
                    loaded = list(pool.map(load_and_pad, chunk))
                    valid_rids = [rid for rid, arr in loaded if arr is not None]
                    valid_arrs = [arr for _, arr in loaded if arr is not None]
                    if not valid_arrs:
                        continue
                    with torch.no_grad():
                        # (B, H, W, 3) uint8 -> (B, 3, H, W) bfloat16 normalized to [-1, 1]
                        t_in = torch.from_numpy(np.stack(valid_arrs)).to(dev, non_blocking=True)
                        t_in = t_in.permute(0, 3, 1, 2).to(torch.bfloat16).div_(127.5).sub_(1.0)
                        probs = model(t_in).sigmoid().float().cpu().numpy()

                    with db_batch(con):
                        for rid, row in zip(valid_rids, probs):
                            nz = np.nonzero(row >= FLOOR)[0]
                            seen = {tags_list[j]: round(float(row[j]), 3) for j in nz}
                            set_tagger(con, rid, PIXAI_NAME, seen)

                    done += len(valid_rids)
                    if done % 160 < batch_size or done == len(todo):
                        elapsed = max(time.time() - t_start, 1e-3)
                        rate = done / elapsed
                        eta = (len(todo) - done) / max(rate, 1e-3)
                        print(f"  [{done:4d}/{len(todo):4d}] {rate:.1f} img/s | ETA {eta:.0f}s", flush=True)
        finally:
            t_in = None
            model = None
            processor = None
            gc.collect()
            if torch.cuda.is_available():
                torch.cuda.empty_cache()
                torch.cuda.ipc_collect()


def extract_features(seen, written, mode="full"):
    """Build feature dict from a tagger's `seen` dict ({tag: prob}) and `written` prompt tags:
      - mode == 'seen':    only raw seen tag confidences `t`
      - mode == 'unasked': only `+t` (tags seen by tagger that the prompt did NOT ask for)
      - mode == 'full':    both `t` and `+t`, plus summary discrepancy metrics"""
    asked = {t.replace(" ", "_") for t in written} | {t.replace("_", " ") for t in written}
    out = {}
    n_seen = 0
    n_unasked = 0
    sum_unasked = 0.0
    for t, v in seen.items():
        if v < 0.10:
            continue
        t_norm = t.replace(" ", "_")
        n_seen += 1
        if mode in ("seen", "full"):
            out[t_norm] = float(v)
        if t not in asked and t_norm not in asked:
            n_unasked += 1
            sum_unasked += float(v)
            if mode in ("unasked", "full"):
                out["+" + t_norm] = float(v)
    if mode == "full":
        out["__n_seen_div50__"] = n_seen / 50.0
        out["__n_unasked_div30__"] = n_unasked / 30.0
        out["__sum_unasked_div10__"] = sum_unasked / 10.0
        out["__written_len_div30__"] = len(written) / 30.0
    return out


def build_csr(rows, field, mode="full", vocab=None, min_df=8):
    from scipy.sparse import csr_matrix
    feats = [extract_features(r[field], r["written"], mode=mode) for r in rows]
    if vocab is None:
        cnt = collections.Counter(k for f in feats for k in f)
        vocab = sorted(k for k, c in cnt.items() if c >= min_df)
    ix = {k: i for i, k in enumerate(vocab)}
    r_idx, c_idx, val = [], [], []
    for i, f in enumerate(feats):
        for k, v in f.items():
            if k in ix:
                r_idx.append(i)
                c_idx.append(ix[k])
                val.append(v)
    return csr_matrix((val, (r_idx, c_idx)), shape=(len(rows), len(vocab)), dtype=np.float32), vocab


def cross_val_preds(rows, field, target="trash", mode="full", C=0.1, n_folds=5):
    from sklearn.linear_model import LogisticRegression
    keys = sorted({r["text"] for r in rows})
    rng = random.Random(42)
    rng.shuffle(keys)
    fold_of = {k: i % n_folds for i, k in enumerate(keys)}
    preds = np.zeros(len(rows), dtype=np.float64)
    y_all = np.array([r[target] for r in rows], dtype=np.int32)

    for k in range(n_folds):
        tr_idx = [i for i, r in enumerate(rows) if fold_of[r["text"]] != k]
        te_idx = [i for i, r in enumerate(rows) if fold_of[r["text"]] == k]
        X_tr, voc = build_csr([rows[i] for i in tr_idx], field, mode=mode)
        X_te, _ = build_csr([rows[i] for i in te_idx], field, mode=mode, vocab=voc)
        clf = LogisticRegression(C=C, max_iter=2000, class_weight="balanced").fit(X_tr, y_all[tr_idx])
        preds[te_idx] = clf.predict_proba(X_te)[:, 1]
    return preds


def evaluate_comparison(_args=None):
    from sklearn.linear_model import LogisticRegression
    from sklearn.metrics import average_precision_score, roc_auc_score

    with connection() as con:
        cohort = build_eval_cohort(con)
        eva_map = dict(con.execute("SELECT render_id, tags FROM tagger WHERE tagger = ?", (EVA_NAME,)).fetchall())
        pix_map = dict(con.execute("SELECT render_id, tags FROM tagger WHERE tagger = ?", (PIXAI_NAME,)).fetchall())

    rows = []
    for it in cohort:
        rid = it["render_id"]
        if rid in eva_map and rid in pix_map:
            it = dict(it)
            it["eva"] = json.loads(eva_map[rid])
            it["pix"] = json.loads(pix_map[rid])
            rows.append(it)

    print(f"Loaded {len(rows)} paired images with BOTH {EVA_NAME} and {PIXAI_NAME} readings:")
    print(f"  Total Trash={sum(r['trash'] for r in rows)}, Keep={sum(r['keep'] for r in rows)}, "
          f"Pass={sum(r['verdict']=='pass' for r in rows)}")
    avg_eva = np.mean([len(r["eva"]) for r in rows])
    avg_pix = np.mean([len(r["pix"]) for r in rows])
    print(f"  Avg tags detected per image (prob >= 0.05): {EVA_NAME} = {avg_eva:.1f} tags | {PIXAI_NAME} = {avg_pix:.1f} tags")

    # 1. 5-Fold Prompt-Grouped Cross-Validated Trash ROC-AUC & PR-AUC across Feature Modes
    print("\n==========================================================================================")
    print("1. 5-Fold Cross-Validated Trash Detection ROC-AUC (Grouped by Prompt, Zero Leakage)")
    print("==========================================================================================")
    preds_trash = {}
    for mode in ("seen", "unasked", "full"):
        p_eva = cross_val_preds(rows, "eva", target="trash", mode=mode, C=0.08)
        p_pix = cross_val_preds(rows, "pix", target="trash", mode=mode, C=0.08)
        preds_trash[(EVA_NAME, mode)] = p_eva
        preds_trash[(PIXAI_NAME, mode)] = p_pix
        p_ens = 0.4 * p_eva + 0.6 * p_pix
        print(f"\n--- Feature Set: {mode.upper()} ---")
        for subset_label, sub_fn in (("All Rounds (r1..r8)", lambda r: True),
                                     ("Modern Blind Rounds (r7+r8)", lambda r: r["round"] in ("r7", "r8"))):
            for cast in ("solo", "pair", "all"):
                mask = np.array([sub_fn(r) and (cast == "all" or r["cast"] == cast) for r in rows])
                y = np.array([r["trash"] for r, m in zip(rows, mask) if m])
                if 0 < y.sum() < len(y):
                    auc_e = roc_auc_score(y, p_eva[mask])
                    auc_p = roc_auc_score(y, p_pix[mask])
                    auc_b = roc_auc_score(y, p_ens[mask])
                    delta = auc_p - auc_e
                    print(f"  {subset_label:28s} | {cast:4s} (N={len(y):4d}, Tr={int(y.sum()):3d}): "
                          f"wd-eva02={auc_e:.3f} | pixai-v1.0={auc_p:.3f} ({delta:+.3f}) | Ensemble={auc_b:.3f}")

    # Also compute CV predictions for Keep probability (`keep` target) on r4..r8 where keep labels exist
    p_eva_keep = cross_val_preds(rows, "eva", target="keep", mode="full", C=0.08)
    p_pix_keep = cross_val_preds(rows, "pix", target="keep", mode="full", C=0.08)

    # Also score every row with an out-of-sample FailurePreferenceCritic (trained strictly on week1 + r1..r6)
    from v3.failure_ml import load_all_datasets, mine_toxic_pairs, predict_rows, train_critic
    all_ml_rows = load_all_datasets()
    tr_ml = [r for r in all_ml_rows if r["round"] not in ("r7", "r8")]
    c_counts = collections.Counter(t for r in tr_ml for t in set(r["tags"]))
    c_vocab = ["<pad>"] + sorted(t for t, c in c_counts.items() if c >= 3)
    c_tox = mine_toxic_pairs(tr_ml, min_trash=3)
    c_net, _ = train_critic(tr_ml, c_vocab, epochs=14, device="cuda")
    ml_eval_rows = [{"round": r["round"], "cast": r["cast"], "tags": [t for t in r["written"] if t not in ("1girl", "1boy", "solo", "hetero")],
                     "all": r["written"], "fail": None, "trash": r["trash"], "keep": r["keep"]} for r in rows]
    ml_probs = predict_rows(c_net, ml_eval_rows, c_vocab, toxic_pairs=c_tox, device="cpu")
    pre_tr = ml_probs[:, 1]
    pre_kp = ml_probs[:, 2]

    # 2. Identical-Seed Within-Slot Paired Discrimination Win-Rate (All Rounds CV & Unseen r7+r8 Out-of-Sample)
    print("\n==========================================================================================")
    print("2A. Identical-Seed Within-Slot Win-Rate across All Rounds r1..r8 (5-Fold Out-of-Fold CV)")
    print("==========================================================================================")
    by_slot_all = collections.defaultdict(list)
    by_slot_r78 = collections.defaultdict(list)
    for idx, r in enumerate(rows):
        if r.get("slot_key") is not None:
            by_slot_all[(r["round"], r["slot_key"], r["cast"])].append(idx)
            if r["round"] in ("r7", "r8"):
                by_slot_r78[(r["round"], r["slot_key"], r["cast"])].append(idx)

    p_eva_tr = preds_trash[(EVA_NAME, "full")]
    p_pix_tr = preds_trash[(PIXAI_NAME, "full")]
    p_ens_tr = 0.5 * p_eva_tr + 0.5 * p_pix_tr

    def z_norm(arr):
        return (arr - np.mean(arr)) / max(np.std(arr), 1e-6)

    comb_tr = 0.45 * z_norm(pre_tr) + 0.55 * z_norm(p_pix_tr)
    eva_util = z_norm(p_eva_keep) - 1.2 * z_norm(p_eva_tr)
    pix_util = z_norm(p_pix_keep) - 1.2 * z_norm(p_pix_tr)
    pre_util = z_norm(pre_kp) - 1.2 * z_norm(pre_tr)
    comb_util = 0.50 * pre_util + 0.50 * pix_util

    def print_slot_table(slot_dict, include_pre=False):
        for task_title, good_fn, bad_fn, s_list in [
            ("Trash Avoidance: Keep vs Trash (same seed)", lambda r: r["keep"] == 1, lambda r: r["trash"] == 1,
             ([("Pre-Render FailurePreferenceML (Prompt only)", -pre_tr)] if include_pre else []) + [
              ("Post-Render wd-eva02 PicJudge",               -p_eva_tr),
              ("Post-Render pixai-tagger-v1.0 PicJudge",      -p_pix_tr),
              ("Post-Render Ensemble (wd-eva02 + pixai)",     -p_ens_tr),
             ] + ([("Hybrid Pre-Render ML + Post-Render pixai", -comb_tr)] if include_pre else [])),
            ("Trash Avoidance: Pass vs Trash (same seed)", lambda r: r["verdict"] == "pass", lambda r: r["trash"] == 1,
             ([("Pre-Render FailurePreferenceML (Prompt only)", -pre_tr)] if include_pre else []) + [
              ("Post-Render wd-eva02 PicJudge",               -p_eva_tr),
              ("Post-Render pixai-tagger-v1.0 PicJudge",      -p_pix_tr),
              ("Post-Render Ensemble (wd-eva02 + pixai)",     -p_ens_tr),
             ] + ([("Hybrid Pre-Render ML + Post-Render pixai", -comb_tr)] if include_pre else [])),
            ("Preference Selection: Keep vs Pass (same seed)", lambda r: r["keep"] == 1, lambda r: r["verdict"] == "pass",
             ([("Pre-Render FailurePreferenceML (Prompt only)", pre_util)] if include_pre else []) + [
              ("Post-Render wd-eva02 Utility",                eva_util),
              ("Post-Render pixai-tagger-v1.0 Utility",       pix_util),
             ] + ([("Hybrid Pre-Render ML + Post-Render pixai", comb_util)] if include_pre else [])),
        ]:
            print(f"\n--- {task_title} ---")
            for sc_name, sc_vec in s_list:
                parts = []
                for cast in ("solo", "pair", "all"):
                    wins, tot = 0.0, 0
                    for (_, _, c), idxs in slot_dict.items():
                        if cast != "all" and c != cast:
                            continue
                        goods = [i for i in idxs if good_fn(rows[i])]
                        bads = [i for i in idxs if bad_fn(rows[i])]
                        for ig in goods:
                            for ib in bads:
                                tot += 1
                                if sc_vec[ig] > sc_vec[ib]:
                                    wins += 1.0
                                elif sc_vec[ig] == sc_vec[ib]:
                                    wins += 0.5
                    parts.append(f"{cast}: {100*wins/max(tot,1):5.1f}% (n={tot})")
                print(f"  {sc_name:44s} | " + " | ".join(parts))

    print_slot_table(by_slot_all, include_pre=False)
    print("\n==========================================================================================")
    print("2B. Identical-Seed Within-Slot Win-Rate on Unseen Rounds r7 + r8 (Strict Out-of-Sample)")
    print("==========================================================================================")
    print_slot_table(by_slot_r78, include_pre=True)

    # 3. Top Discriminative Structural / Composition Trash Features in pixai-tagger-v1.0 vs wd-eva02
    print("\n==========================================================================================")
    print("3. Top Failure (Trash) Features Learned by pixai-tagger-v1.0 vs wd-eva02-large-v3")
    print("==========================================================================================")
    from v3.risk import PAIR_ACT, PAIR_NSFW
    nsfw_words = set(PAIR_NSFW) | set(PAIR_ACT) | {"censored", "uncensored", "mosaic_censoring", "bar_censoring", "nipples", "pussy", "penis", "anus", "testicles", "cum", "breasts"}

    def is_safe_feature(k):
        raw = k.lstrip("+").replace("_", " ")
        return not any(w in raw or w in k for w in nsfw_words)

    y_all = np.array([r["trash"] for r in rows], dtype=np.int32)
    for tagger_label, field in ((EVA_NAME, "eva"), (PIXAI_NAME, "pix")):
        X_full, voc_full = build_csr(rows, field, mode="full", min_df=10)
        clf = LogisticRegression(C=0.08, max_iter=2000, class_weight="balanced").fit(X_full, y_all)
        coefs = list(zip(voc_full, clf.coef_[0]))
        top_unasked = sorted([x for x in coefs if x[0].startswith("+") and is_safe_feature(x[0])], key=lambda x: -x[1])[:12]
        top_seen = sorted([x for x in coefs if not x[0].startswith("+") and not x[0].startswith("__") and is_safe_feature(x[0])], key=lambda x: -x[1])[:10]
        print(f"\n[{tagger_label}] (active features={len(voc_full)}):")
        print("  Top +unasked gap features predicting Trash:",
              ", ".join(f"{k}({w:+.2f})" for k, w in top_unasked))
        print("  Top seen features predicting Trash:        ",
              ", ".join(f"{k}({w:+.2f})" for k, w in top_seen))


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["tag", "eval"], default="eval", nargs="?")
    a = ap.parse_args()
    if a.cmd == "tag":
        run_pixai_tagging(a)
    else:
        evaluate_comparison(a)
