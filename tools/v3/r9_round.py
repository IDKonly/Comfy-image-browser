"""Round r9: Real-World Blind Paired Validation Round across Multi-LoRA and Machine Learning Failure Avoidance.

Compares 4 Arms on identical seeds (paired per slot) to test the offline benchmark predictions:
  1. `base`:      r6_argon baseline (Producer base algorithm, 8 drafts, legacy Risk)
  2. `lora_raw`:  Pure Danbooru Base + Multi-LoRA (TS 0.3, Keep 0.7) without ML Failure Avoidance (8 drafts, legacy Risk)
  3. `lora_keep`: Pure Danbooru Base + Multi-LoRA (TS 0.3, Keep 0.7 - Fail 0.6) + FailurePreferenceML (8 drafts, Keep-heavy)
  4. `lora_ts`:   Pure Danbooru Base + Multi-LoRA (TS 0.7, Keep 0.3 - Fail 0.6) + FailurePreferenceML (8 drafts, TS/explore-heavy)

Synthetic arm:
  `adaptive`:   Solo from `lora_keep` (optimal taste focus) + Pair from `lora_ts` (optimal plausibility/structure focus)

Usage:
  python -m v3.r9_round plan [--slots 300] [--repeats 0.02] [--anchors 60]
  python -m v3.r9_round read
"""
import argparse
import collections
import json
import os
import random
import sys
from math import comb

import numpy as np
import torch

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from plausible import get as plaus  # noqa: E402
from v3.evalround import ac1, anchors, folder  # noqa: E402
from v3.failure_ml import MODEL_PATH as CRITIC_PATH, FailurePreferenceCritic  # noqa: E402
from v3.jobs import enqueue  # noqa: E402
from v3.lora_lm import SUITE_DIR  # noqa: E402
from v3.lora_produce import MultiLoRAArmProducer  # noqa: E402  (moved out 2026-11-03: production uses it now)
from v3.produce import Producer  # noqa: E402
from v3.store import DATA, batch, connect, sha1, tags_of  # noqa: E402

ROUND = "r9"
ARMS = ("base", "lora_raw", "lora_keep", "lora_ts")
BASE_TAGS = {"1girl", "1boy", "solo", "hetero"}
RULE_TAGS = {"clothes aside", "lifted skirt"}
MIN_DUP_GAP = 45  # 45 slots * 4 arms = 180+ images separation between original and duplicate


def build_producers(dev="cuda"):
    """Instantiate the 4 evaluated producers for round r9."""
    rnd = lambda a: random.Random(f"{ROUND}-{a}")  # noqa: E731
    p_base = Producer(rnd("base"), state=None, model_dir=os.path.join(DATA, "lm_r6_argon"), algo="base", device=dev)
    p_lora_raw = MultiLoRAArmProducer(rnd("lora_raw"), w_ts=0.3, w_keep=0.7, w_fail=0.0, w_ml_step=0.0,
                                      use_ml_selector=False, novel_bonus=1.4, device=dev)
    p_lora_keep = MultiLoRAArmProducer(rnd("lora_keep"), w_ts=0.3, w_keep=0.7, w_fail=0.6, w_ml_step=0.8,
                                       use_ml_selector=True, novel_bonus=1.4, device=dev)
    p_lora_ts = MultiLoRAArmProducer(rnd("lora_ts"), w_ts=0.7, w_keep=0.3, w_fail=0.6, w_ml_step=0.8,
                                     use_ml_selector=True, novel_bonus=1.8, device=dev)
    return {
        "base": p_base,
        "lora_raw": p_lora_raw,
        "lora_keep": p_lora_keep,
        "lora_ts": p_lora_ts,
    }


def plan(args):
    dev = "cuda" if torch.cuda.is_available() else "cpu"
    print(f"=== Planning Round {ROUND} (slots={args.slots}, dev={dev}) ===", flush=True)
    P = build_producers(dev=dev)

    target_dir = folder(ROUND)
    os.makedirs(target_dir, exist_ok=True)
    con = connect()

    meta_path = os.path.join(DATA, f"meta_{ROUND}.json")
    specs = {
        "base":      {"model": "lm_r6_argon", "ts": 0.0, "keep": 0.0, "fail": 0.0, "ml_step": 0.0, "selector": "legacy_risk"},
        "lora_raw":  {"model": "lm_lora_suite", "ts": 0.3, "keep": 0.7, "fail": 0.0, "ml_step": 0.0, "selector": "legacy_risk"},
        "lora_keep": {"model": "lm_lora_suite", "ts": 0.3, "keep": 0.7, "fail": 0.6, "ml_step": 0.8, "selector": "failure_ml"},
        "lora_ts":   {"model": "lm_lora_suite", "ts": 0.7, "keep": 0.3, "fail": 0.6, "ml_step": 0.8, "selector": "failure_ml+novel"},
    }
    json.dump({
        "round": ROUND,
        "arms": ARMS,
        "specs": specs,
        "slots": args.slots,
        "repeats": args.repeats,
        "anchors": args.anchors,
        "min_dup_gap": MIN_DUP_GAP,
    }, open(meta_path, "w", encoding="utf-8"), ensure_ascii=False, indent=2)

    dup_prob = args.repeats * (args.slots / max(args.slots - MIN_DUP_GAP, 1))
    scheduled_dups = collections.defaultdict(list)
    total_planned_dups = 0
    for k in range(args.slots - MIN_DUP_GAP):
        for a in ARMS:
            if random.Random(f"dup-{ROUND}-{k}-{a}").random() < dup_prob:
                offset = random.Random(f"dup-offset-{ROUND}-{k}-{a}").randint(
                    MIN_DUP_GAP, min(MIN_DUP_GAP + 30, args.slots - 1 - k)
                )
                target_slot = k + offset
                scheduled_dups[target_slot].append((k, a))
                total_planned_dups += 1

    print(f"Duplicates planned: {total_planned_dups} (min separation {MIN_DUP_GAP} slots = ~{MIN_DUP_GAP * len(ARMS)} images)",
          flush=True)

    known_payloads = {}
    existing_dups = set()
    done_slots = set()
    for pl, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (ROUND,)
    ):
        p = json.loads(pl)
        if p["arm"] != "dup":
            known_payloads[(p["slot"], p["arm"])] = p
            done_slots.add(p["slot"])
        else:
            existing_dups.add((p.get("orig_slot", p.get("slot")), p.get("dup_of")))

    print(f"{len(done_slots)}/{args.slots} base slots already planned in SQLite", flush=True)

    rng = random.Random(f"eval-{ROUND}")
    n_jobs = 0

    for k in range(args.slots):
        cast = "solo" if k % 2 == 0 else "pair"
        seed = rng.getrandbits(48)
        if k in done_slots:
            continue

        rows = {a: P[a].one(cast) for a in ARMS}
        slot_order = list(ARMS)
        random.Random(f"order-{ROUND}-{k}").shuffle(slot_order)

        with batch(con):
            for a in slot_order:
                T = rows[a]
                name = "e" + sha1(ROUND, k, a)[:10]
                payload = {
                    "round": ROUND,
                    "slot": k,
                    "cast": cast,
                    "arm": a,
                    "seed": seed,
                    "draw": 0,
                    "text": ", ".join(T),
                    "name": name,
                    "folder": target_dir,
                }
                enqueue(con, "render", (ROUND, k, a), payload)
                known_payloads[(k, a)] = payload
                n_jobs += 1

            if k in scheduled_dups:
                for orig_k, orig_a in scheduled_dups[k]:
                    orig_p = known_payloads.get((orig_k, orig_a))
                    if orig_p and (orig_k, orig_p["name"]) not in existing_dups:
                        dup_name = "e" + sha1(ROUND, orig_k, orig_a, "dup")[:10]
                        dup_payload = dict(
                            orig_p,
                            slot=k,
                            orig_slot=orig_k,
                            arm="dup",
                            dup_of=orig_p["name"],
                            name=dup_name,
                        )
                        enqueue(con, "render", (ROUND, orig_k, orig_a, "dup"), dup_payload)
                        existing_dups.add((orig_k, orig_p["name"]))
                        n_jobs += 1

        if (k + 1) % 25 == 0 or k == args.slots - 1:
            print(f"slot {k + 1}/{args.slots}: {n_jobs} total render/dup jobs queued", flush=True)

    if args.anchors and not os.path.exists(os.path.join(DATA, f"anchors_{ROUND}.json")):
        args.round = ROUND
        anchors(args, con)

    print(f"Planning complete. Jobs queued for {target_dir}", flush=True)


def mc(x, y):
    n, k = x + y, min(x, y)
    return min(1.0, 2 * sum(comb(n, i) for i in range(k + 1)) / 2 ** n) if n else 1.0


def agreement(title, pairs, names, axes, target):
    """Rater consistency on (first, second) verdict pairs. The target is judged on the exact verdict when `axes`
    holds both trash and keep (duplicates), else on the first axis: anchors were picked as trash vs pass in earlier
    rounds, so a pass anchor kept now still agrees."""
    n = len(pairs)
    print(f"\n--- {title} (n={n}) ---")
    exact = sum(a == b for a, b in pairs)
    print(f"  Exact verdict: {exact}/{n} ({100 * exact / n:.1f}%)")
    rate = {}
    for v in axes:
        k_, pa = ac1([(int(a == v), int(b == v)) for a, b in pairs])
        rate[v] = pa
        print(f"  {v.capitalize()} axis: agreement {100 * pa:.1f}%, Gwet's AC1 {k_:.3f}")
    V = ("keep", "pass", "trash")
    print(f"  {'':12s}" + "".join(f"{names[1] + ':' + v:>12s}" for v in V))
    for a in V:
        if any(x == a for x, _ in pairs):
            print(f"  {names[0] + ':' + a:12s}" + "".join(f"{sum(x == a and y == b for x, y in pairs):12d}" for b in V))
    hit, what = (exact / n, "exact") if len(axes) > 1 else (rate[axes[0]], axes[0] + " axis")
    print(f"  Target {what} >= {target}%: {'met' if 100 * hit >= target else 'NOT met'} ({100 * hit:.1f}%)")


def read(_args=None):
    from v3.loop import where
    con = connect()
    target_dir = folder(ROUND)
    if not os.path.exists(target_dir):
        sys.exit(f"folder {target_dir} does not exist")

    trash, keep = (
        set(os.listdir(os.path.join(target_dir, s))) if os.path.isdir(os.path.join(target_dir, s)) else set()
        for s in ("_Trash", "_Keep")
    )
    root_files = set(os.listdir(target_dir)) if os.path.isdir(target_dir) else set()
    root_pngs = {f for f in root_files if f.endswith(".png")}
    moved_cnt = len(trash) + len(keep)
    total_in_dir = moved_cnt + len(root_pngs)

    jobs = {}
    for pl, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (ROUND,)):
        p = json.loads(pl)
        jobs[p["name"] + ".png"] = p

    critic = FailurePreferenceCritic(CRITIC_PATH)
    records = []
    dup_records = collections.defaultdict(dict)

    for fname, p in jobs.items():
        full_p = os.path.join(p["folder"], fname)
        v = where(full_p)
        if not v:
            continue
        T = [t.replace("_", " ").strip() for t in tags_of(p["text"]) if t.strip()]
        rec = {
            "name": fname,
            "slot": p.get("slot"),
            "orig_slot": p.get("orig_slot", p.get("slot")),
            "arm": p["arm"],
            "cast": p["cast"],
            "seed": p["seed"],
            "text": p["text"],
            "tags": T,
            "verdict": v,
            "dup_of": p.get("dup_of"),
            "tox": critic.score(T)["toxic_pairs"],
        }
        records.append(rec)
        if p["arm"] == "dup":
            dup_records[p["dup_of"]]["dup"] = v
        else:
            dup_records[p["name"]]["orig"] = v

    print(f"=== Round {ROUND} Sorting Progress: {moved_cnt}/{total_in_dir} moved ({len(keep)} Keep, {len(trash)} Trash, {len(root_pngs)} Remaining in root) ===")
    if not records:
        return

    # Check Consistency on Duplicates
    dup_pairs = [(d["orig"], d["dup"]) for d in dup_records.values() if "orig" in d and "dup" in d]
    if dup_pairs:
        agreement("Repeat Consistency, Zero-GPU Duplicates", dup_pairs, ("orig", "dup"), ("trash", "keep"), 85)

    # Check Consistency on Historical Anchors
    anchor_file = os.path.join(DATA, f"anchors_{ROUND}.json")
    if os.path.exists(anchor_file):
        anch_data = json.load(open(anchor_file, encoding="utf-8"))
        anch_pairs = []
        for aname, info in anch_data.items():
            vp = where(os.path.join(target_dir, aname))
            if vp:
                anch_pairs.append((info["label"], vp))
        if anch_pairs:
            agreement("Historical Anchor Consistency", anch_pairs, ("then", "now"), ("trash",), 80)

    base_records = [r for r in records if r["arm"] in ARMS]
    P_plaus = plaus()
    corpus = json.load(open(os.path.join(SUITE_DIR, "corpus.json"), encoding="utf-8"))["corpus"]
    mine_tags = {t for L in corpus if L["split"] in ("ts", "keep") for t in L["tags"]}
    mine_pairs = set()
    for L in corpus:
        if L["split"] in ("ts", "keep"):
            S = sorted(set(L["tags"]))
            for i in range(len(S)):
                for j in range(i + 1, len(S)):
                    mine_pairs.add((S[i], S[j]))

    # Main Performance Table (Tox: toxic tag pairs summed over the subset's prompts, as in lora_lm.py eval's
    # ToxicPairs column, which drew 60 prompts per cast)
    print(f"\n{'Arm':12s} | {'Subset':4s} | {'N':4s} | {'Keep%':>6s} | {'Trash%':>6s} | {'Pass%':>6s} | "
          f"{'NewTag%':>7s} | {'NewPair%':>8s} | {'Plaus%':>6s} | {'Tox':>4s}")
    stats_by_arm = {}
    for arm in list(ARMS) + ["adaptive"]:
        for subset in ("all", "solo", "pair"):
            if arm == "adaptive":
                arm_recs = [r for r in base_records if (r["arm"] == "lora_keep" and r["cast"] == "solo")
                            or (r["arm"] == "lora_ts" and r["cast"] == "pair")]
            else:
                arm_recs = [r for r in base_records if r["arm"] == arm]
            if subset != "all":
                arm_recs = [r for r in arm_recs if r["cast"] == subset]
            N = len(arm_recs)
            if not N:
                continue
            kp = sum(r["verdict"] == "keep" for r in arm_recs)
            tr = sum(r["verdict"] == "trash" for r in arm_recs)
            ps = sum(r["verdict"] == "pass" for r in arm_recs)
            nt = sum(any(t not in mine_tags for t in set(r["tags"]) - BASE_TAGS) for r in arm_recs)
            plaus_c = sum(P_plaus.plausible(r["tags"]) for r in arm_recs)
            tox = sum(r["tox"] for r in arm_recs)

            np_ratios = []
            for r in arm_recs:
                S = sorted(set(r["tags"]) - BASE_TAGS)
                P_l = [(S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S)) if S[i] in mine_tags and S[j] in mine_tags]
                if P_l:
                    np_ratios.append(sum(x not in mine_pairs for x in P_l) / len(P_l))
                else:
                    np_ratios.append(0.0)

            stats_by_arm[(arm, subset)] = (kp, tr, ps, N)
            print(f"{arm:12s} | {subset:4s} | {N:4d} | {100*kp/N:5.1f}% | {100*tr/N:5.1f}% | {100*ps/N:5.1f}% | "
                  f"{100*nt/N:6.1f}% | {100*np.mean(np_ratios):7.1f}% | {100*plaus_c/N:5.1f}% | {tox:4d}")

    # Pairwise Slot-Matched Comparisons
    slots = collections.defaultdict(dict)
    for r in base_records:
        slots[(r["slot"], r["cast"])][r["arm"]] = r["verdict"]

    print("\n--- Pairwise Paired Comparisons & Isolated Effect Measurements ---")
    for a1, a2, label in (
        ("lora_raw",  "base",     "H1 Isolated Pure Danbooru Multi-LoRA Effect (lora_raw - base)"),
        ("lora_keep", "lora_raw", "H2 Isolated Machine Learning Failure Avoidance Effect (lora_keep - lora_raw)"),
        ("lora_keep", "lora_ts",  "H3 Keep-Heavy vs TS-Heavy LoRA Weighting (lora_keep - lora_ts)"),
        ("adaptive",  "base",     "H4 Adaptive Full System vs Baseline (adaptive - base)"),
        ("lora_keep", "base",     "Keep-Heavy Full System vs Baseline (lora_keep - base)"),
        ("lora_ts",   "base",     "TS/Exploration Full System vs Baseline (lora_ts - base)"),
    ):
        print(f"\n[{label}]")
        for cast in ("all", "solo", "pair"):
            w1, w2, n_pairs = 0, 0, 0
            t_drop1, t_drop2 = 0, 0
            for (_, c), arm_map in slots.items():
                if cast != "all" and c != cast:
                    continue
                v1 = (arm_map.get("lora_keep") if c == "solo" else arm_map.get("lora_ts")) if a1 == "adaptive" else arm_map.get(a1)
                v2 = arm_map.get(a2)
                if not v1 or not v2:
                    continue
                n_pairs += 1
                if v1 == "keep" and v2 != "keep":
                    w1 += 1
                elif v2 == "keep" and v1 != "keep":
                    w2 += 1
                if v1 == "trash" and v2 != "trash":
                    t_drop2 += 1
                elif v2 == "trash" and v1 != "trash":
                    t_drop1 += 1

            if n_pairs:
                p_val = mc(w1, w2)
                delta_kp = 100 * (w1 - w2) / n_pairs
                print(f"  {cast:4s} (n={n_pairs:3d}): Keep Wins {a1}={w1} vs {a2}={w2} (Delta {delta_kp:+.1f}%p, McNemar p={p_val:.4f}) | "
                      f"Trash Eliminated {a1}={t_drop1} vs {a2}={t_drop2}")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["plan", "read"], default="read", nargs="?")
    ap.add_argument("--slots", type=int, default=300)
    ap.add_argument("--repeats", type=float, default=0.02)
    ap.add_argument("--anchors", type=int, default=60)
    a = ap.parse_args()
    if a.cmd == "plan":
        plan(a)
    else:
        read(a)
