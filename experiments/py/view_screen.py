"""Does a back view fail more in a place than on a plain backdrop? Judged without anyone sorting.

The candidate round (2026-10-05) turned up, unasked, that `from behind` / `facing away` raised the
user's failures in a place (21% with the view against 5% without) but not on a plain backdrop (26%
against 24%); the tagger's share moved the same way (6% against 2%, 21% against 17%). Looked at, the
user's extra failures were bodies twisted between a front-facing torso and back-facing hips.

Nothing installed can see the twist: the tagger's tags, a judge fitted on its full output, OpenPose,
DensePose and the tagger run on each half of the picture all reached AUC 0.49-0.69 against the user's
deformity verdicts (2026-10-05). And the tagger's own verdict barely moves with it: re-measured on the
candidate round's back views, the tagger failed 5.9% / 5.7% in a place without / with the view and
19.3% / 21.5% on plain, while the user (with the tagger's failures) failed 7.4% / 17.1% and 22.2% /
26.3% — view x place OR ~2.1 for the user, ~0.9 for the tagger. So the tagger outcome is read on every
block but is not where the effect is; the user sorts a pre-registered random share of the blocks.

Design: blocks are library one-girl prompts that look from behind and show nothing a back view hides
(the pipeline drops `from behind` beside front-only exposure, so these are the back views it makes),
through the new pipeline. Inside a block the view (`from behind`/`facing away` kept or dropped) and the
backdrop (plain white or a place) are crossed, plus one placebo cell (`bracelet`, measured inert in the
candidate round); `looking back` stays as the prompt has it. One stratum per block: a conditional logit
gives the causal effect of each switch and of view x backdrop, the hypothesis.

Sorting: `plan` cuts the 560 blocks, in a random order fixed before rendering, into 4 batches of 140.
`stage` copies a batch's tagger-passed pictures, renamed in random order, into `_sortK`; the user trashes
failures there; the outcome is that or the tagger's failure. After each batch the pre-registered test
(view x place raising failures) is read against O'Brien-Fleming bounds z 4.05 / 2.86 / 2.34 / 2.02 and
stops at the first crossing, or at a middle batch whose estimate points the other way. Simulated at the
measured sizes: 90% found at OR 2.07, ~430 blocks sorted on average; 4% false finds at OR 1.

    python view_screen.py build --rounds <dir> --template-round <dir> --lab <exe> [--blocks N] [--dry-run]
    python view_screen.py simulate --design <design.json> [--looks 4] [--subset N]
    python view_screen.py plan --round <dir>
    python view_screen.py stage --round <dir> --batch K
    python view_screen.py read --round <dir> [--sorted K]
"""
import argparse
import collections
import datetime
import hashlib
import itertools
import json
import math
import os
import random
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import factor_screen  # noqa: E402
from candidate_screen import DISLIKE_WORDS, FRONT, PLAIN, REQUESTS, SETTINGS, fit, kind_of  # noqa: E402
from factor_screen import SOLO, rows_of, tags_of  # noqa: E402
from library_conflicts import someone_else  # noqa: E402

factor_screen.np = np
LAB = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "preference-lab", "target", "release", "preference-lab.exe")
VIEW = {"from behind", "facing away"}
TERMS = ["view", "place", "looking back", "placebo", "view x place", "looking back x place", "view x looking back"]


def carriers(lab, rng, tmp):
    lines = set()
    for line in open(REQUESTS, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        T = o["tags"]
        S = set(T)
        if "1girl" not in T or someone_else({t.replace(" ", "_") for t in T}) or not (S & VIEW):
            continue
        if any(kind_of(t, FRONT) for t in S):
            continue
        lines.add(", ".join(T))
    lines = sorted(lines)
    rng.shuffle(lines)
    src, opts, out = (os.path.join(tmp, x) for x in ("v.txt", "v.json", "v.jsonl"))
    open(src, "w", encoding="utf-8").write("\n".join(lines))
    json.dump({"count": len(lines), "seed": rng.randrange(1 << 30), "vary": [], "conflictsEnabled": True,
               "dedupeCorpus": True, "keepQuality": False, "excludeContains": DISLIKE_WORDS, "excludeExceptions": [":|"]},
              open(opts, "w", encoding="utf-8"))
    subprocess.run([lab, "--recombine", src, opts, out], check=True, stdout=subprocess.DEVNULL)
    made = [tags_of(json.loads(l)["text"]) for l in open(out, encoding="utf-8")]
    return [T for T in made if set(T) & VIEW], len(lines)


def with_backdrop(tags, place, where):
    if not place:
        return [t for t in tags if t not in SETTINGS and not t.endswith("background")] + ["white background"]
    out = [t for t in tags if t not in PLAIN and not t.endswith("background")]
    if not (set(out) & SETTINGS):
        out.append(where)
    return out


def build(args):
    rng = random.Random(args.seed)
    tmp = tempfile.mkdtemp()
    made, n_lines = carriers(args.lab, rng, tmp)
    rng.shuffle(made)
    take = made[: args.blocks]
    print(f"{n_lines} library back views without front-only exposure, {len(made)} through the pipeline, {len(take)} blocks")
    cells, blocks, levels_of = [], [], {}
    for i, T in enumerate(take):
        blk = f"view|{i:03d}"
        seed = int(hashlib.sha256(f"view|{blk}".encode()).hexdigest()[:12], 16)
        where = next((t for t in T if t in SETTINGS), rng.choice(["indoors", "outdoors"]))
        has_lb = "looking back" in T
        names = ["view", "place"] + (["looking back"] if has_lb and args.vary_looking_back else [])
        placebo = "bracelet" if "bracelet" not in T else "belt"
        combos = list(itertools.product([1, 0], repeat=len(names)))
        combos += [(1,) * len(names) + ("p",), (0,) * len(names) + ("p",)][: args.placebo_cells]
        for v, combo in enumerate(combos):
            lv = {n: combo[j] for j, n in enumerate(names)}
            lv["placebo"] = int(len(combo) > len(names))
            tags = [t for t in T if not (t in VIEW and not lv["view"]) and not (t == "looking back" and not lv.get("looking back", 1))]
            tags = with_backdrop(tags, lv["place"], where) + ([placebo] if lv["placebo"] else [])
            cid = f"{blk}#v{v}"
            cells.append({"unit": "view", "block": blk, "arm": "resolved", "seed": seed, "id": cid, "probe": "variant",
                          "text": ", ".join(tags), "key": ",".join(sorted(set(tags))),
                          "factors": [f"{n}={lv[n]}" for n in names] + ([f"+{placebo}"] if lv["placebo"] else [])})
            levels_of[cid] = lv
        blocks.append({"block": blk, "seed": seed, "base": ", ".join(T), "factors": names, "place": where,
                       "variants": len(combos)})
    for b in rng.sample(blocks, min(args.repeats, len(blocks))):
        src = next(c for c in cells if c["id"] == f"{b['block']}#v0")
        cells.append({**src, "id": f"{b['block']}#again", "probe": "repeat"})
    by = collections.defaultdict(list)
    for c in cells:
        by[c["block"]].append(c)
    order = list(by)
    rng.shuffle(order)
    cells = [c for b in order for c in by[b]]
    print(f"blocks {len(blocks)}, cells {len(cells)} (~{len(cells) * 14.2 / 3600:.1f} h at 14.2 s); "
          f"with looking back {sum('looking back' in b['factors'] for b in blocks)}")
    design = {"screen": "view", "blocks": blocks, "levels": levels_of,
              "hypotheses": [["view x place", 1]], "outcome": "tagger: not one girl (solo < 0.5)"}
    if args.dry_run:
        p = os.path.join(tmp, "design.json")
        json.dump(design, open(p, "w", encoding="utf-8"), ensure_ascii=False)
        print(json.dumps({"dry_design": p}))
        return
    trial_id = hashlib.sha256(("view" + "".join(c["id"] + c["text"] for c in cells)).encode()).hexdigest()[:16]
    now = datetime.datetime.now()
    d = os.path.join(args.rounds, f"{now:%Y-%m-%d_%H%M%S}_{trial_id}")
    os.makedirs(d)
    rnd = json.load(open(os.path.join(args.template_round, "round.json"), encoding="utf-8"))
    json.dump({"id": trial_id, "createdAt": f"{now:%Y-%m-%d %H:%M}", "budget": len(cells), "folder": None,
               "mode": "ablation", "width": rnd["width"], "height": rnd["height"], "template": rnd["template"]},
              open(os.path.join(d, "round.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    json.dump({"id": trial_id, "cells": cells, "factors": [], "crosses": []},
              open(os.path.join(d, "trial.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    open(os.path.join(d, "trial.txt"), "w", encoding="utf-8").write("\n".join(c["text"] for c in cells) + "\n")
    json.dump({**design, "trial": trial_id}, open(os.path.join(d, "design.json"), "w", encoding="utf-8"),
              ensure_ascii=False, indent=1)
    for name in ("template_api.json", "template_ui.json", "template_source.txt"):
        with open(os.path.join(args.template_round, name), "rb") as f_in, open(os.path.join(d, name), "wb") as f_out:
            f_out.write(f_in.read())
    print(json.dumps({"dir": d, "blocks": len(blocks), "cells": len(cells)}, ensure_ascii=False))


def matrices(design):
    out = []
    for B in design["blocks"]:
        X = []
        for v in range(B["variants"]):
            L = design["levels"][f"{B['block']}#v{v}"]
            lb = L.get("looking back", 0)
            X.append([L["view"], L["place"], lb, L["placebo"], L["view"] * L["place"], lb * L["place"], L["view"] * lb])
        out.append((B, np.array(X, dtype=float)))
    return out


def simulate(args):
    design = json.load(open(args.design, encoding="utf-8"))
    mats = matrices(design)
    rng = np.random.default_rng(2)
    if args.subset:
        mats = [mats[i] for i in rng.choice(len(mats), args.subset, replace=False)]
    # What the candidate round measured on the tagger, as log odds: plain without the view 17%, with 21%;
    # a place without 2%, with 6% — so view OR 1.3 on plain, place OR 0.10, view x place OR 2.4.
    truth = np.zeros(len(TERMS))
    truth[TERMS.index("view")] = math.log(args.view)
    truth[TERMS.index("place")] = math.log(args.place)
    truth[TERMS.index("view x place")] = math.log(args.inter)
    base = math.log(args.base / (1 - args.base))
    hit = fp = 0
    sorted_blocks = []
    looks = [round(len(mats) * (k + 1) / args.looks) for k in range(args.looks)]
    for _ in range(args.reps):
        strata = []
        for B, X in mats:
            a = rng.normal(base, args.spread)
            p = 1 / (1 + np.exp(-(a + X @ truth)))
            strata.append((X, (rng.random(len(p)) < p).astype(float)))
        if args.looks == 1:
            res, _ = fit(TERMS, strata)
            r = res.get("view x place")
            hit += bool(r and r[4] < 0.05 and r[0] > 1)
            q = res.get("placebo")
            fp += bool(q and q[4] < 0.05)
            continue
        for k, n in enumerate(looks):
            verdict = sequential_verdict(fit(TERMS, strata[:n])[0], k, args.looks)
            if verdict or k == args.looks - 1:
                hit += verdict == "effect"
                sorted_blocks.append(n)
                break
    if args.looks == 1:
        print(f"{len(mats)} blocks: power for view x place (OR {args.inter}) {hit / args.reps:.0%}; placebo false positives {fp / args.reps:.1%}")
    else:
        print(f"{len(mats)} blocks in {args.looks} batches: view x place (OR {args.inter}) found {hit / args.reps:.0%}; "
              f"blocks sorted on average {np.mean(sorted_blocks):.0f} (stopped early {np.mean(np.array(sorted_blocks) < len(mats)):.0%})")


# O'Brien-Fleming bounds for two-sided 5% (Lan-DeMets spending gives nearly the same), by number of looks;
# only the pre-registered direction (view x place raising failures) counts as found.
OBF = {2: [2.80, 1.98], 3: [3.47, 2.45, 2.00], 4: [4.05, 2.86, 2.34, 2.02]}


def sequential_verdict(res, k, looks):
    """After batch k: 'effect' past the efficacy bound, 'none' when the estimate points the wrong way
    at a middle look (non-binding futility), else None — sort the next batch."""
    r = res.get("view x place")
    if r is None:
        return None
    z = r[3]
    if z >= OBF[looks][k]:
        return "effect"
    if 0 < k < looks - 1 and z <= 0:
        return "none"
    return "none" if k == looks - 1 else None


def plan(args):
    """Pre-register the order the user sorts blocks in, before anything is rendered: random, by a
    seed fixed in the code, cut into batches with O'Brien-Fleming bounds (see `sequential_verdict`)."""
    path = os.path.join(args.round, "design.json")
    design = json.load(open(path, encoding="utf-8"))
    if "sort" in design:
        print("already planned:", design["sort"]["batches"], "batches")
        return
    order = [B["block"] for B in design["blocks"]]
    random.Random(f"{design['trial']}|sort").shuffle(order)
    n = args.batches
    design["sort"] = {"batches": n, "bounds": OBF[n], "planned": f"{datetime.datetime.now():%Y-%m-%d %H:%M}",
                      "order": [order[round(len(order) * k / n): round(len(order) * (k + 1) / n)] for k in range(n)],
                      "outcome": "user: sorted into _sortK/_Trash, or the tagger's not one girl"}
    json.dump(design, open(path, "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    print(f"{len(order)} blocks in {n} batches of ~{len(order) // n}; bounds z {OBF[n]}")


def sort_dir(rows, k):
    some = next(iter(rows.values()))["file"].replace("\\", "/")
    return os.path.join(os.path.dirname(some), f"_sort{k}")


def stage(args):
    """Copy batch K's pictures the tagger passed into `_sortK` beside the round's pictures, renamed in
    a random order so neither the block nor the cell shows; the user moves the failures to its _Trash.
    What the tagger failed is a failure already and is not shown."""
    import shutil
    d = args.round
    design = json.load(open(os.path.join(d, "design.json"), encoding="utf-8"))
    rows = rows_of(d)
    k = args.batch
    blocks = set(design["sort"]["order"][k - 1])
    ids = [f"{B['block']}#v{v}" for B in design["blocks"] if B["block"] in blocks for v in range(B["variants"])]
    missing = [i for i in ids if i not in rows]
    if missing:
        sys.exit(f"batch {k}: {len(missing)} pictures not rendered or not tagged yet")
    show = [i for i in ids if rows[i]["solo"] >= SOLO]
    random.Random(f"{design['trial']}|stage|{k}").shuffle(show)
    out = sort_dir(rows, k)
    os.makedirs(out, exist_ok=False)
    names = {}
    for n, i in enumerate(show):
        names[f"s{k}-{n:04d}.png"] = i
        shutil.copy2(rows[i]["file"], os.path.join(out, f"s{k}-{n:04d}.png"))
    json.dump(names, open(os.path.join(d, f"sort{k}.json"), "w", encoding="utf-8"), indent=1)
    print(f"batch {k}: {len(blocks)} blocks, {len(ids)} pictures, {len(ids) - len(show)} failed by the tagger, "
          f"{len(show)} copied to {out}")


def user_labels(d, rows, design, upto):
    """The user's verdict on batches 1..upto: failed if the tagger failed it or the user trashed it."""
    fail, blocks = {}, set()
    for k in range(1, upto + 1):
        names = json.load(open(os.path.join(d, f"sort{k}.json"), encoding="utf-8"))
        trashed = set(os.listdir(os.path.join(sort_dir(rows, k), "_Trash"))) if os.path.isdir(
            os.path.join(sort_dir(rows, k), "_Trash")) else set()
        blocks |= set(design["sort"]["order"][k - 1])
        for name, i in names.items():
            fail[i] = name in trashed
    return {i: (rows[i]["solo"] < SOLO or fail.get(i, False)) for i in rows
            if i.split("#")[0] in blocks and not i.endswith("#again")}, blocks


def analyse(name, design, label, blocks=None, look=None):
    strata = []
    for B, X in matrices(design):
        if blocks is not None and B["block"] not in blocks:
            continue
        xs, ys = [], []
        for v in range(B["variants"]):
            y = label(f"{B['block']}#v{v}")
            if y is None:
                continue
            xs.append(X[v])
            ys.append(float(y))
        if len(ys) >= 2:
            strata.append((np.array(xs), np.array(ys)))
    res, used = fit(TERMS, strata)
    print(f"\n{name}: {len(strata)} blocks ({used} with both outcomes), {sum(len(y) for _, y in strata)} pictures, "
          f"{int(sum(y.sum() for _, y in strata))} failed")
    for t in TERMS:
        if t in res:
            o, lo, hi, z, p = res[t]
            tag = " <- pre-registered" if t == "view x place" else (" <- placebo" if t == "placebo" else "")
            print(f"   {t:22s} OR {o:6.2f} [{lo:5.2f}, {hi:7.2f}]  z {z:5.2f}  p {p:.3g}{tag}")
    if look is not None:
        n = design["sort"]["batches"]
        v = sequential_verdict(res, look - 1, n)
        bound = design["sort"]["bounds"][look - 1]
        print(f"   batch {look}/{n}, efficacy bound z >= {bound}: " +
              {"effect": "STOP - view x place raises failures", "none": "STOP - no effect in the expected direction",
               None: "continue - sort the next batch"}[v])


def rates(design, label, title):
    cells = collections.defaultdict(lambda: [0, 0])
    for B in design["blocks"]:
        for v in range(B["variants"]):
            cid = f"{B['block']}#v{v}"
            L = design["levels"][cid]
            y = label(cid)
            if y is not None and not L["placebo"]:
                k = ("view" if L["view"] else "no view", "place" if L["place"] else "plain")
                cells[k][0] += 1
                cells[k][1] += y
    print(f"{title} by cell: " + ", ".join(f"{k[0]}/{k[1]} {f}/{n} = {f / n:.1%}" for k, (n, f) in sorted(cells.items())))


def read(args):
    d = args.round
    design = json.load(open(os.path.join(d, "design.json"), encoding="utf-8"))
    rows = rows_of(d)
    again = [(rows[k]["solo"], rows[k.replace("#again", "#v0")]["solo"]) for k in rows
             if k.endswith("#again") and k.replace("#again", "#v0") in rows]
    if again:
        print(f"repeats: {sum(abs(a - b) < 1e-6 for a, b in again)}/{len(again)} identical")
    tagger = lambda cid: (rows[cid]["solo"] < SOLO) if cid in rows else None
    rates(design, tagger, "tagger failures")
    analyse("tagger: not one girl (every block)", design, tagger)
    if args.sorted:
        user, blocks = user_labels(d, rows, design, args.sorted)
        label = lambda cid: user.get(cid)
        print()
        rates(design, label, f"user failures, batches 1-{args.sorted}")
        analyse(f"user: sorted out or tagger failed (batches 1-{args.sorted}, pre-registered)", design, label,
                blocks, args.sorted)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--rounds", required=True)
    b.add_argument("--template-round", required=True)
    b.add_argument("--lab", default=LAB)
    b.add_argument("--blocks", type=int, default=200)
    b.add_argument("--repeats", type=int, default=12)
    b.add_argument("--vary-looking-back", action="store_true", help="switch `looking back` too (not the hypothesis)")
    b.add_argument("--placebo-cells", type=int, default=1, choices=(0, 1, 2))
    b.add_argument("--seed", type=int, default=20261006)
    b.add_argument("--dry-run", action="store_true")
    s = sub.add_parser("simulate")
    s.add_argument("--design", required=True)
    s.add_argument("--base", type=float, default=0.17)
    s.add_argument("--view", type=float, default=1.3)
    s.add_argument("--place", type=float, default=0.10)
    s.add_argument("--inter", type=float, default=2.4)
    s.add_argument("--spread", type=float, default=1.5)
    s.add_argument("--reps", type=int, default=300)
    s.add_argument("--looks", type=int, default=1, choices=(1, 2, 3, 4), help="sorted in this many batches, stopping early")
    s.add_argument("--subset", type=int, default=0, help="only this many blocks, drawn at random (the sorted share)")
    r = sub.add_parser("read")
    r.add_argument("--round", required=True)
    r.add_argument("--sorted", type=int, default=0, help="batches the user has finished sorting")
    pl = sub.add_parser("plan")
    pl.add_argument("--round", required=True)
    pl.add_argument("--batches", type=int, default=4, choices=(2, 3, 4))
    st = sub.add_parser("stage")
    st.add_argument("--round", required=True)
    st.add_argument("--batch", type=int, required=True)
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    {"build": build, "simulate": simulate, "read": read, "plan": plan, "stage": stage}[args.cmd](args)


if __name__ == "__main__":
    main()
