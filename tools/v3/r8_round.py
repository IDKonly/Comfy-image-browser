"""Round r8: 2^3 Full Factorial Blind Paired Validation Round across Factors D, M, and G.

Factors:
  D (Active Dataset Expansion):
      D=0 -> r6_argon dataset (1,207 keeps, 393 bridge tags)
      D=1 -> r8 expanded dataset (kept_store_r8 with r4..r7 + visual grounding back-translation,
             danbooru_bridge_r8 with targeted deficit mining + counterfactual slot-swaps)
  M (Model Weights & Architecture):
      M=0 -> GPT r6 architecture (4 layers, 256 dim, 4 heads, wearing-only substeps)
      M=1 -> GPT_R8 architecture (6 layers, 384 dim, 6 heads, Compositional Factorized Tag Embeddings,
             All-Steps Canonical Sub-steps + Structural Facet Encoding, Dual-Head Preference Adapter + DPO Loss)
  G (Prompt Generation Methodology & Algorithms):
      G=0 -> Producer base algorithm (8 drafts, safety + dual price)
      G=1 -> Producer r8 algorithm (Anchor-First Bidirectional Scene Planning + Semantic Pivot Sampling
             + 12-Draft Tri-Objective Selector with Keep Taste & Sweet-Spot Novel Pair Synergy)

8 Arms (every slot draws all 8 arms on the identical seed):
  base (0,0,0) : lm_r6_argon, algo="base"
  D    (1,0,0) : lm_r8_D,     algo="base"
  M    (0,1,0) : lm_r8_M,     algo="base"
  G    (0,0,1) : lm_r6_argon, algo="r8"
  DM   (1,1,0) : lm_r8_DM,    algo="base"
  DG   (1,0,1) : lm_r8_D,     algo="r8"
  MG   (0,1,1) : lm_r8_M,     algo="r8"
  DMG  (1,1,1) : lm_r8_DM,    algo="r8"

Usage:
  python -m v3.r8_round plan [--slots 240] [--repeats 0.02] [--anchors 60]
  python -m v3.r8_round read
"""
import argparse
import collections
import json
import os
import random
import sys
from math import comb

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3.evalround import ac1, anchors, folder  # noqa: E402
from v3.jobs import enqueue  # noqa: E402
from v3.store import DATA, batch, connect, sha1, tags_of  # noqa: E402

ROUND = "r8"
ARMS = ("base", "D", "M", "G", "DM", "DG", "MG", "DMG")
FACTORS = {
    "base": (0, 0, 0),
    "D":    (1, 0, 0),
    "M":    (0, 1, 0),
    "G":    (0, 0, 1),
    "DM":   (1, 1, 0),
    "DG":   (1, 0, 1),
    "MG":   (0, 1, 1),
    "DMG":  (1, 1, 1),
}
BASE = {"1girl", "1boy", "solo", "hetero"}
RULE_TAGS = {"clothes aside", "lifted skirt"}
MIN_DUP_GAP = 45  # 45 slots * 8 arms = 360+ images separation between original and duplicate


def arm_specs():
    ckpts = {
        "(0, 0)": os.path.join(DATA, "lm_r6_argon"),
        "(1, 0)": os.path.join(DATA, "lm_r8_D"),
        "(0, 1)": os.path.join(DATA, "lm_r8_M"),
        "(1, 1)": os.path.join(DATA, "lm_r8_DM"),
    }
    for k, p in ckpts.items():
        if not os.path.exists(os.path.join(p, "best.pt")):
            sys.exit(f"missing model checkpoint for (D, M)={k}: {p}")
    specs = {}
    for a in ARMS:
        d, m, g = FACTORS[a]
        specs[a] = {
            "model_dir": ckpts[f"({d}, {m})"],
            "algo": "r8" if g else "base",
            "factors": {"D": d, "M": m, "G": g},
        }
    return specs


def folder_sets(corpus):
    """Tags the user's folders write, and the pairs they write together."""
    tags, pairs = set(), set()
    for L in corpus:
        if L.get("pre") or L.get("kept"):
            continue
        S = sorted(set(L["tags"]) - BASE)
        tags.update(S)
        for i in range(len(S)):
            for j in range(i + 1, len(S)):
                pairs.add((S[i], S[j]))
    return tags | RULE_TAGS, pairs


def plan(args):
    from v3.produce import Producer
    specs = arm_specs()
    for a in ARMS:
        s = specs[a]
        print(f"arm {a:4s} (D={s['factors']['D']}, M={s['factors']['M']}, G={s['factors']['G']}) -> "
              f"model={os.path.basename(s['model_dir']):10s} algo={s['algo']}", flush=True)

    rnd = lambda a: random.Random(f"{ROUND}-{a}")  # noqa: E731
    P = {
        a: Producer(rnd(a), state=None, model_dir=specs[a]["model_dir"], algo=specs[a]["algo"], device="cuda")
        for a in ARMS
    }

    meta_path = os.path.join(DATA, f"meta_{ROUND}.json")
    json.dump({
        "round": ROUND,
        "arms": ARMS,
        "specs": specs,
        "slots": args.slots,
        "repeats": args.repeats,
        "anchors": args.anchors,
        "min_dup_gap": MIN_DUP_GAP,
    }, open(meta_path, "w", encoding="utf-8"), ensure_ascii=False, indent=2)

    con = connect()
    target_dir = folder(ROUND)
    os.makedirs(target_dir, exist_ok=True)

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
        # Shuffle arm order within each slot so queue order is completely blind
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

        if (k + 1) % 20 == 0 or k == args.slots - 1:
            print(f"slot {k + 1}/{args.slots}: {n_jobs} total render/dup jobs queued", flush=True)

    if args.anchors and not os.path.exists(os.path.join(DATA, f"anchors_{ROUND}.json")):
        args.round = ROUND
        anchors(args, con)

    print(f"Planning complete. Jobs queued for {target_dir}", flush=True)


def mc(x, y):
    n, k = x + y, min(x, y)
    return min(1.0, 2 * sum(comb(n, i) for i in range(k + 1)) / 2 ** n) if n else 1.0


def read(_args):
    """Evaluate sorted pictures in r8: per-arm metrics, McNemar tests, and 2^3 Factorial Main & Interaction Effects."""
    import numpy as np
    from v3.gen import Gen

    specs = arm_specs()
    g = Gen(random.Random(0), device="cpu", model_dir=specs["base"]["model_dir"])
    mine, pairs = folder_sets(g.lines)
    d = folder(ROUND)
    trash, keep = (
        set(os.listdir(os.path.join(d, s))) if os.path.isdir(os.path.join(d, s)) else set()
        for s in ("_Trash", "_Keep")
    )
    all_files = set(os.listdir(d)) if os.path.isdir(d) else set()
    sorted_count = len(trash) + len(keep)
    total_in_dir = len([f for f in all_files if f.endswith(".png")]) + sorted_count
    print(f"Round {ROUND} progress: {sorted_count}/{total_in_dir} moved ({len(keep)} Keep, {len(trash)} Trash)\n")

    con = connect()
    jobs = [json.loads(p) for p, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (ROUND,))]
    if not jobs:
        sys.exit(f"No jobs found in SQLite for round {ROUND}")

    dups = [(int(p["name"] + ".png" in s), int(p["dup_of"] + ".png" in s)) for p in jobs if p.get("dup_of")
            for s in (trash, keep)]
    jobs = [p for p in jobs if p["arm"] != "dup"]

    for p in jobs:
        S = sorted({t.replace("_", " ") for t in tags_of(p["text"])} - BASE)
        p["new"] = [t for t in S if t not in mine]
        P_list = [(S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S)) if S[i] in mine and S[j] in mine]
        p["np"] = sum(x not in pairs for x in P_list) / max(len(P_list), 1)
        p["y"] = int(p["name"] + ".png" in trash)
        p["k"] = int(p["name"] + ".png" in keep)
        p["present"] = (p["name"] + ".png" in all_files) or bool(p["y"] or p["k"])

    if dups:
        k_, pa = ac1(dups)
        print(f"Duplicates (n={len(dups)}): agreement {pa:.3f}, Gwet AC1 {k_:.3f}")

    anchor_path = os.path.join(DATA, f"anchors_{ROUND}.json")
    if os.path.exists(anchor_path):
        anc = json.load(open(anchor_path, encoding="utf-8"))
        anc_pairs = []
        for name, meta in anc.items():
            if name in trash or name in keep or name in all_files:
                is_trash = 1 if name in trash else 0
                was_trash = 1 if meta["label"] == "trash" else 0
                anc_pairs.append((is_trash, was_trash))
        if anc_pairs:
            ak_, apa = ac1(anc_pairs)
            print(f"Anchors (n={len(anc_pairs)}/{len(anc)}): agreement {apa:.3f}, Gwet AC1 {ak_:.3f}")

    print(f"\n{'arm':5s} {'D M G':5s} {'cast':5s} {'n':>4s} {'trash':>6s} {'keep':>6s} {'newtag':>7s} {'newpair':>8s} "
          f"{'keep|new':>10s} {'newpair|kept':>13s}")
    arm_keep = {}
    for cast in ("solo", "pair", "all"):
        for a in ARMS:
            R = [p for p in jobs if p["arm"] == a and cast in (p["cast"], "all") and p["present"]]
            if not R:
                continue
            nt = [p for p in R if p["new"]]
            kp = [p for p in R if p["k"]]
            tr_rate = np.mean([p["y"] for p in R])
            kp_rate = np.mean([p["k"] for p in R])
            nt_rate = len(nt) / len(R)
            np_rate = np.mean([p["np"] for p in R])
            kp_nt = np.mean([p["k"] for p in nt]) if nt else float("nan")
            np_kp = np.mean([p["np"] for p in kp]) if kp else float("nan")
            if cast == "all":
                arm_keep[a] = kp_rate
            d_f, m_f, g_f = FACTORS[a]
            print(f"{a:5s} {d_f} {m_f} {g_f} {cast:5s} {len(R):4d} {tr_rate:6.3f} {kp_rate:6.3f} "
                  f"{nt_rate:7.3f} {np_rate:8.3f} {kp_nt:10.3f} {np_kp:13.3f}")

    # 2^3 Factorial Main Effects & Interaction Effects (Yates algorithm)
    if len(arm_keep) == 8:
        print("\n--- 2^3 Factorial Main & Interaction Effects on Keep Rate ---")
        effects = [
            ("Main Effect D (Dataset)",       lambda d, m, g: +1 if d else -1),
            ("Main Effect M (Architecture)",  lambda d, m, g: +1 if m else -1),
            ("Main Effect G (Generation)",    lambda d, m, g: +1 if g else -1),
            ("Interaction D x M",             lambda d, m, g: (+1 if d else -1) * (+1 if m else -1)),
            ("Interaction D x G",             lambda d, m, g: (+1 if d else -1) * (+1 if g else -1)),
            ("Interaction M x G",             lambda d, m, g: (+1 if m else -1) * (+1 if g else -1)),
            ("Interaction D x M x G",         lambda d, m, g: (+1 if d else -1) * (+1 if m else -1) * (+1 if g else -1)),
        ]
        for label, sign_fn in effects:
            pos = [arm_keep[a] for a, (d, m, g) in FACTORS.items() if sign_fn(d, m, g) > 0]
            neg = [arm_keep[a] for a, (d, m, g) in FACTORS.items() if sign_fn(d, m, g) < 0]
            diff = float(np.mean(pos) - np.mean(neg))
            print(f"  {label:30s}: {diff:+.4f} ({diff * 100:+.2f}%p)")

    by = {(p["slot"], p["arm"]): p for p in jobs if p["present"]}
    print("\n--- Paired McNemar Tests vs base (0,0,0) and DMG (1,1,1) ---")
    for ref in ("base", "DMG"):
        for other in ARMS:
            if other == ref:
                continue
            sl = [s for (s, a) in by if a == ref and (s, other) in by]
            if not sl:
                continue
            ref_better = sum(by[(s, ref)]["k"] > by[(s, other)]["k"] for s in sl)
            oth_better = sum(by[(s, other)]["k"] > by[(s, ref)]["k"] for s in sl)
            p_val = mc(ref_better, oth_better)
            print(f"  [{other:4s} vs {ref:4s}] (N={len(sl):3d}): {other} wins={oth_better:3d}, "
                  f"{ref} wins={ref_better:3d} -> McNemar p={p_val:.4f}")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser(description="Round r8 2^3 full factorial blind paired validation")
    ap.add_argument("cmd", choices=["plan", "read"])
    ap.add_argument("--slots", type=int, default=240, help="Number of slots (each slot has 8 arm prompts on 1 seed)")
    ap.add_argument("--repeats", type=float, default=0.02, help="Duplicate probability for consistency check")
    ap.add_argument("--anchors", type=int, default=60, help="Number of historical anchor pictures to copy in")
    a = ap.parse_args()
    {"plan": plan, "read": read}[a.cmd](a)
