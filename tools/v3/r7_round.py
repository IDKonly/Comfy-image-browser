"""Round r7: Blind paired validation round comparing r6_argon, lm_replay, and m3.

Every slot (cast, seed) is drawn by all three content models inside the production generator (produce.py:
8 drafts, risk + dual price):
  r6       r6_argon (DATA/lm_r6_argon): canonical wardrobe sub-steps, no embedding decay, cleaned Danbooru pool
  replay   lm_replay (DATA/lm_replay_20261024_r5): 10% Danbooru pretraining replay
  m3       m3 (DATA/lm_20261024_2111): base model before replay fine-tuning

All arms draw on the identical seed per slot. Picture names (e<sha1>.png) are completely blind and mixed
in output/auto screening/v3eval/r7/.
Duplicates (consistency check) are deferred by 120-180 slots (~360-540 images) to eliminate short-term
memory recency bias, and copied from the completed original (0 GPU time).

Usage:
  python -m v3.r7_round plan [--slots 650] [--repeats 0.025] [--anchors 60]
  python -m v3.r7_round read
"""
import argparse
import collections
import json
import math
import os
import random
import sys
from math import comb

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.join(TOOLS, "multicast"), os.path.join(TOOLS, "autoloop")]
from v3.evalround import ac1, anchors, folder  # noqa: E402
from v3.jobs import enqueue  # noqa: E402
from v3.store import DATA, batch, connect, sha1, tags_of  # noqa: E402

ROUND = "r7"
ARMS = ("r6", "replay", "m3")
BASE = {"1girl", "1boy", "solo", "hetero"}
RULE_TAGS = {"clothes aside", "lifted skirt"}
MIN_DUP_GAP = 120  # Minimum slot gap between original and duplicate (~360 images apart)


def models():
    m = {
        "r6": os.path.join(DATA, "lm_r6_argon"),
        "replay": os.path.join(DATA, "lm_replay_20261024_r5"),
        "m3": os.path.join(DATA, "lm_20261024_2111"),
    }
    for k, p in m.items():
        if not os.path.exists(os.path.join(p, "best.pt")):
            sys.exit(f"missing model checkpoint for arm '{k}': {p}")
    return m


def folder_sets(corpus):
    """Tags the user's folders write, and the pairs they write together."""
    tags, pairs = set(), set()
    for L in corpus:
        if L.get("pre"):
            continue
        S = sorted(set(L["tags"]) - BASE)
        tags.update(S)
        for i in range(len(S)):
            for j in range(i + 1, len(S)):
                pairs.add((S[i], S[j]))
    return tags | RULE_TAGS, pairs


def plan(args):
    from v3.produce import Producer
    M = models()
    for a in ARMS:
        print(f"arm {a:7s} -> {M[a]}", flush=True)

    rnd = lambda a: random.Random(f"{ROUND}-{a}")  # noqa: E731
    P = {a: Producer(rnd(a), state=None, model_dir=M[a]) for a in ARMS}

    mine, _ = folder_sets(P["m3"].gen.lines)

    meta_path = os.path.join(DATA, f"meta_{ROUND}.json")
    json.dump({
        "round": ROUND,
        "arms": ARMS,
        "models": M,
        "slots": args.slots,
        "repeats": args.repeats,
        "anchors": args.anchors,
        "min_dup_gap": MIN_DUP_GAP,
    }, open(meta_path, "w", encoding="utf-8"), ensure_ascii=False, indent=2)

    con = connect()
    target_dir = folder(ROUND)
    os.makedirs(target_dir, exist_ok=True)

    # Pre-determine duplicate scheduling with large slot separation
    dup_prob = args.repeats * (args.slots / max(args.slots - MIN_DUP_GAP, 1))
    scheduled_dups = collections.defaultdict(list)
    total_planned_dups = 0
    for k in range(args.slots - MIN_DUP_GAP):
        for a in ARMS:
            if random.Random(f"dup-{ROUND}-{k}-{a}").random() < dup_prob:
                offset = random.Random(f"dup-offset-{ROUND}-{k}-{a}").randint(
                    MIN_DUP_GAP, min(MIN_DUP_GAP + 60, args.slots - 1 - k)
                )
                target_slot = k + offset
                scheduled_dups[target_slot].append((k, a))
                total_planned_dups += 1

    print(f"Duplicates planned: {total_planned_dups} (min separation {MIN_DUP_GAP} slots = ~{MIN_DUP_GAP * 3} images)", flush=True)

    # Read existing jobs from SQLite to allow resumability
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

    # Catch-up: enqueue deferred duplicates whose target_slot is within already-planned slots
    with batch(con):
        for target_slot, dup_list in sorted(scheduled_dups.items()):
            if target_slot < len(done_slots):
                for orig_k, orig_a in dup_list:
                    orig_p = known_payloads.get((orig_k, orig_a))
                    if orig_p and (orig_k, orig_p["name"]) not in existing_dups:
                        dup_name = "e" + sha1(ROUND, orig_k, orig_a, "dup")[:10]
                        dup_payload = dict(
                            orig_p,
                            slot=target_slot,
                            orig_slot=orig_k,
                            arm="dup",
                            dup_of=orig_p["name"],
                            name=dup_name,
                        )
                        enqueue(con, "render", (ROUND, orig_k, orig_a, "dup"), dup_payload)
                        existing_dups.add((orig_k, orig_p["name"]))
                        n_jobs += 1

    if n_jobs:
        print(f"Queued {n_jobs} catch-up duplicate jobs for already-planned slots", flush=True)

    for k in range(args.slots):
        cast = "solo" if k % 2 == 0 else "pair"
        seed = rng.getrandbits(48)
        if k in done_slots:
            # Advance arm RNGs in sync if skipped
            for a in ARMS:
                _ = P[a].one(cast)
            continue

        rows = [(a, P[a].one(cast)) for a in ARMS]
        with batch(con):
            for a, T in rows:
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

            # Enqueue any deferred duplicates scheduled for this slot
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


def read(args):
    """Evaluate sorted pictures in r7 across arms, casts, novelty, and exact paired McNemar tests."""
    import numpy as np
    from v3.gen import Gen

    M = models()
    g = Gen(random.Random(0), device="cpu", model_dir=M["m3"])
    mine, pairs = folder_sets(g.lines)
    d = folder(ROUND)
    trash, keep = (
        set(os.listdir(os.path.join(d, s))) if os.path.isdir(os.path.join(d, s)) else set()
        for s in ("_Trash", "_Keep")
    )
    all_files = set(os.listdir(d)) if os.path.isdir(d) else set()
    sorted_count = len(trash) + len(keep)
    total_in_dir = len([f for f in all_files if f.endswith(".png")]) + sorted_count
    print(f"Round {ROUND} progress: {sorted_count}/{total_in_dir} sorted ({len(keep)} Keep, {len(trash)} Trash)\n")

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
        P = [(S[i], S[j]) for i in range(len(S)) for j in range(i + 1, len(S)) if S[i] in mine and S[j] in mine]
        p["np"] = sum(x not in pairs for x in P) / max(len(P), 1)
        p["y"] = int(p["name"] + ".png" in trash)
        p["k"] = int(p["name"] + ".png" in keep)
        p["sorted"] = p["y"] or p["k"]

    if dups:
        k_, pa = ac1(dups)
        print(f"Duplicates (n={len(dups)}): agreement {pa:.3f}, Gwet AC1 {k_:.3f}")

    anchor_path = os.path.join(DATA, f"anchors_{ROUND}.json")
    if os.path.exists(anchor_path):
        anc = json.load(open(anchor_path, encoding="utf-8"))
        anc_pairs = []
        for name, meta in anc.items():
            if name in trash or name in keep:
                is_trash = 1 if name in trash else 0
                was_trash = 1 if meta["label"] == "trash" else 0
                anc_pairs.append((is_trash, was_trash))
        if anc_pairs:
            ak_, apa = ac1(anc_pairs)
            print(f"Anchors (n={len(anc_pairs)}/{len(anc)}): agreement {apa:.3f}, Gwet AC1 {ak_:.3f}")

    print(f"\n{'arm':7s} {'cast':5s} {'n':>4s} {'sorted':>6s} {'trash':>6s} {'keep':>6s} {'newtag':>7s} {'newpair':>8s} "
          f"{'keep|new':>10s} {'newpair|kept':>13s}")
    for cast in ("solo", "pair", "all"):
        for a in ARMS:
            R = [p for p in jobs if p["arm"] == a and cast in (p["cast"], "all")]
            if not R:
                continue
            Rs = [p for p in R if p["sorted"]]
            nt = [p for p in Rs if p["new"]]
            kp = [p for p in Rs if p["k"]]
            tr_rate = np.mean([p['y'] for p in Rs]) if Rs else float('nan')
            kp_rate = np.mean([p['k'] for p in Rs]) if Rs else float('nan')
            nt_rate = len([p for p in R if p["new"]]) / len(R)
            np_rate = np.mean([p['np'] for p in R])
            kp_nt = np.mean([p['k'] for p in nt]) if nt else float('nan')
            np_kp = np.mean([p['np'] for p in kp]) if kp else float('nan')

            print(f"{a:7s} {cast:5s} {len(R):4d} {len(Rs):6d} {tr_rate:6.3f} {kp_rate:6.3f} "
                  f"{nt_rate:7.3f} {np_rate:8.3f} {kp_nt:10.3f} {np_kp:13.3f}")

    by = {(p["slot"], p["arm"]): p for p in jobs}
    print("\n--- Paired McNemar Test (identical seed per slot) ---")
    comparisons = [("r6", "replay"), ("r6", "m3"), ("replay", "m3")]
    for arm1, arm2 in comparisons:
        print(f"\n[{arm1} vs {arm2}]")
        for metric, key, better_sign in (("Keep Rate", "k", 1), ("Trash Rate", "y", -1)):
            for cast in ("solo", "pair", "all"):
                sl = [s for (s, a), p in by.items() if a == arm1 and cast in (p["cast"], "all") and (s, arm2) in by
                      and (by[(s, arm1)]["sorted"] and by[(s, arm2)]["sorted"])]
                if not sl:
                    continue
                # arm1 better
                arm1_better = sum(better_sign * (by[(s, arm1)][key] - by[(s, arm2)][key]) > 0 for s in sl)
                arm2_better = sum(better_sign * (by[(s, arm2)][key] - by[(s, arm1)][key]) > 0 for s in sl)
                p_val = mc(arm1_better, arm2_better)
                print(f"  {metric:10s} ({cast:4s}, N={len(sl):3d}): {arm1} better={arm1_better:2d}, "
                      f"{arm2} better={arm2_better:2d} -> McNemar p={p_val:.4f}")

    kept_new = collections.Counter(t for p in jobs if p["k"] for t in p["new"])
    print("\nNew tags in kept pictures (top 20):",
          ", ".join(f"{t} ({c})" for t, c in kept_new.most_common(20)) or "-")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser(description="Round r7 blind paired validation")
    ap.add_argument("cmd", choices=["plan", "read"])
    ap.add_argument("--slots", type=int, default=650, help="Number of slots (each slot has 3 arm prompts on 1 seed)")
    ap.add_argument("--repeats", type=float, default=0.025, help="Duplicate probability for consistency check")
    ap.add_argument("--anchors", type=int, default=60, help="Number of historical anchor pictures to copy in")
    a = ap.parse_args()
    {"plan": plan, "read": read}[a.cmd](a)
