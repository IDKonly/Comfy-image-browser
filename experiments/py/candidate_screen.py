"""Confirming the conflict scan's new suspects with a design that settles them by arithmetic alone.

The conflict scan (2026-10-05, `conflict_scan.py`) read every screening picture without assuming the
rounds' own factors were to blame, and found single tags that raise failures on their own. Checked
for bias before this round was designed (scratch `bias_check.py`):

- `tareme`, `big eyes` worked only beside `closed eyes` (an eye shape under shut eyes — the known
  occlusion conflict), `cropped torso` only beside a second shot size (the known shot conflict),
  `hands on own hips` mostly beside `closed eyes`. These are not new and are not tested here.
- Standing alone: `pendulum` (x32 without closed eyes), `cropped legs` without another shot size
  (x73), three or more expressions (x3.6), `nude` (x34 — but `state.nude` already says nude and a
  garment cannot both hold), `ass` beside front-only exposure (x2.5 with one outfit, x78 with two).
- Looked at: `ass` with front exposure did not twist the body; the model split the picture into a
  front panel and a back panel (one per contradictory demand, one per outfit when there were two),
  and the passes resolved it with a side-on pose (bent over, running).
- Every picture of the random-mask round stood on a plain backdrop, so nothing yet says whether these
  effects hold in a place.

The round asks nothing of the judges' reasons. Each block is one natural prompt on one seed; inside it
the suspect tags are switched in a full 2^k factorial (each of k = 2 or 3 factors on in exactly half
the cells, every pair crossed both ways), plus two cells with a placebo tag the random-mask round
measured as inert (`bracelet`). The backdrop is assigned at random per block. Because assignment is
random and inside a block nothing else differs, a conditional logit with one stratum per block
estimates each factor's causal effect on the odds of a failed picture, and each pre-registered
interaction, whatever made the judge say "failed": the reason is not part of the arithmetic. The
placebo's estimate is the round's own false-positive check, and `simulate` shows before rendering
what effect sizes the round can detect.

Modules (each its own blocks, its own fit):

- A `ass` x front exposure x view (`from behind`/`facing away`); the pipeline's `framing.back-front`
  is off for these prompts so the view can be varied at all. Hypothesis: ass x front > 0.
- B the hypnosis scene: `pendulum`, the coin, `motion lines`. Hypothesis: pendulum > 0 alone.
- C framing and arms: `cropped legs` (no other shot size), an arm pose (`hands on own hips`,
  `hands in pockets`, `arms behind back`), `standing`. Hypotheses: cropped legs > 0, arms > 0.
- D expressions and nudity: every expression tag, `nude`, the garments; `state.nude` is off for
  these prompts. Hypotheses: expressions > 0; nude x garments > 0 (the state conflict) with nude alone
  at most small.

    python candidate_screen.py build --rounds <dir> --template-round <dir> --lab <exe> [--dry-run]
    python candidate_screen.py simulate --design <round>/design.json
    python candidate_screen.py read --round <dir> [--keep <the round's _Trash>]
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
from factor_screen import SOLO, clogit, lexicon, rows_of, tags_of  # noqa: E402
from library_conflicts import someone_else  # noqa: E402

factor_screen.np = np
LAB = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "preference-lab", "target", "release", "preference-lab.exe")
REQUESTS = os.path.join(os.environ.get("APPDATA", ""), "com.kill9.comfyview", "preference-lab", "solo", "requests.jsonl")

FRONT = ("cleavage", "collarbone", "navel", "stomach", "midriff")
VIEW = {"from behind", "facing away"}
EXPR = {"smile", "blush", "open mouth", "grin", "smirk", ":d", ":o", ";d", "teeth", "light smile", "laughing", "smug"}
NUDE = {"nude", "completely nude"}
ARMS = {"hands on own hips", "hand on own hip", "hands in pockets", "hand in pocket", "arms behind back"}
SHOTS = {"close-up", "portrait", "upper body", "cowboy shot", "lower body", "full body", "wide shot", "cropped torso",
         "feet out of frame", "cropped legs"}
PLAIN = {"simple background", "white background", "grey background", "gray background", "gradient background",
         "black background", "two-tone background", "pink background", "blue background"}
SETTINGS = {"outdoors", "indoors", "scenery", "sky", "night sky", "cloud", "day", "night", "sunset", "city", "cityscape",
            "street", "alley", "building", "rooftop", "beach", "ocean", "water", "pool", "onsen", "forest", "tree", "park",
            "field", "grass", "snow", "rain", "mountain", "school", "classroom", "hallway", "library", "gym", "office",
            "cafe", "stage", "room", "bedroom", "living room", "kitchen", "bathroom", "bed", "window", "train interior"}
PLACEBOS = ("bracelet", "belt")
DISLIKE_WORDS = ["inset", "program", "software", "text", "censor", "censored", "watermark", "speech bubble", "logo",
                 "web address", "username", "signature", "artist name", "character name", "copyright name",
                 "greyscale", "multiple views", "reference sheet", "character sheet", "color guide", "zoom layer",
                 "pubic hair", "condom", "futa", "futanari", "fat", "makeup", "lipstick", "eyeshadow", "eyeliner",
                 "mascara", "lip gloss", "|", "<lora:"]


def kind_of(tag, keys):
    return any(tag == k or (tag.endswith(" " + k) and not tag.startswith(("no ", "without "))) for k in keys)


# (factor name, which tags of the prompt it switches)
MODULES = {
    "A": {"title": "ass x front exposure x view",
          "carrier": lambda S: "ass" in S and any(kind_of(t, FRONT) for t in S) and bool(S & VIEW),
          "factors": [("ass", lambda t, comp: t == "ass"),
                      ("front", lambda t, comp: kind_of(t, FRONT)),
                      ("view", lambda t, comp: t in VIEW)],
          "inter": [("ass", "front"), ("ass", "view"), ("front", "view")],
          "disable": ["framing.back-front"]},
    "B": {"title": "the hypnosis scene",
          "carrier": lambda S: "pendulum" in S,
          "factors": [("pendulum", lambda t, comp: t == "pendulum"),
                      ("coin", lambda t, comp: t in ("coin on string", "coin")),
                      ("motion lines", lambda t, comp: t == "motion lines"),
                      ("hypnosis", lambda t, comp: t in ("hypnosis", "mind control"))],
          "inter": [], "disable": []},
    "C": {"title": "cropped legs, arm poses, standing",
          "carrier": lambda S: ("cropped legs" in S and not (S & SHOTS - {"cropped legs"})) or bool(S & ARMS),
          "factors": [("cropped legs", lambda t, comp: t == "cropped legs"),
                      ("arm pose", lambda t, comp: t in ARMS),
                      ("standing", lambda t, comp: t == "standing")],
          "inter": [("cropped legs", "standing"), ("arm pose", "standing")], "disable": []},
    "D": {"title": "expressions and nudity",
          "carrier": lambda S: bool(S & NUDE) or len(S & EXPR) >= 3,
          "factors": [("expressions", lambda t, comp: t in EXPR),
                      ("nude", lambda t, comp: t in NUDE),
                      ("garments", lambda t, comp: comp.get(t) == "clothing")],
          "inter": [("nude", "garments")], "disable": ["state.nude"]},
}
# What each module asks, fixed before any picture exists. (term, the direction the scan pointed to)
# What the bias check measured for each, in the random-mask round (odds ratios).
MEASURED = {"ass x front": 4.0, "pendulum": 32.0, "cropped legs": 16.0, "arm pose": 2.2, "expressions": 3.6,
            "nude x garments": 5.0}
HYPOTHESES = {"A": [("ass x front", +1)], "B": [("pendulum", +1)], "C": [("cropped legs", +1)],
              "D": [("expressions", +1), ("nude x garments", +1)]}


# -------------------------------------------------------------------------------------------- build

def carriers(lab, module, rng, want, tmp):
    lines = set()
    for line in open(REQUESTS, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        T = o["tags"]
        if "1girl" not in T or someone_else({t.replace(" ", "_") for t in T}) or not MODULES[module]["carrier"](set(T)):
            continue
        lines.add(", ".join(T))
    lines = sorted(lines)
    rng.shuffle(lines)
    src, opts, out = (os.path.join(tmp, f"{module}{x}") for x in (".txt", ".json", ".jsonl"))
    open(src, "w", encoding="utf-8").write("\n".join(lines))
    # the generator's own pipeline, nothing swapped, with only the rule that would settle the
    # module's question switched off
    json.dump({"count": len(lines), "seed": rng.randrange(1 << 30), "vary": [], "conflictsEnabled": True,
               "disabledRules": MODULES[module]["disable"], "dedupeCorpus": True, "keepQuality": False,
               "excludeContains": DISLIKE_WORDS, "excludeExceptions": [":|"]}, open(opts, "w", encoding="utf-8"))
    subprocess.run([lab, "--recombine", src, opts, out], check=True, stdout=subprocess.DEVNULL)
    made = [tags_of(json.loads(l)["text"]) for l in open(out, encoding="utf-8")]
    return [T for T in made if MODULES[module]["carrier"](set(T))], len(lines)


def backdrop(tags, kind, rng):
    """The block's backdrop, assigned at random: a plain white one, or a place."""
    if kind == "plain":
        out = [t for t in tags if t not in SETTINGS and not t.endswith("background")]
        return out + ["white background"]
    out = [t for t in tags if t not in PLAIN]
    if not (set(out) & SETTINGS):
        out.append(rng.choice(["indoors", "outdoors"]))
    return out


def build(args):
    rng = random.Random(args.seed)
    tmp = tempfile.mkdtemp()
    want = {"A": args.blocks_a, "B": args.blocks_b, "C": args.blocks_c, "D": args.blocks_d}
    picked = []
    for m in MODULES:
        made, n_lines = carriers(args.lab, m, rng, want[m], tmp)
        comp = lexicon(args.lab, {t for T in made for t in T})
        usable = []
        for T in made:
            switched = {}
            for name, hit in MODULES[m]["factors"]:
                ts = [t for t in T if hit(t, comp)]
                if ts:
                    switched[name] = ts
            if m == "D" and "nude" not in switched:
                switched.pop("garments", None)     # garments are a factor only beside nude
            names = list(switched)[:3]
            if len(names) >= 2:
                usable.append((T, {n: switched[n] for n in names}))
        rng.shuffle(usable)
        # the rarer question first, so it is not drowned by the common one: `cropped legs` beside
        # the arm poses, nudity beside garments over nudity alone
        rare = {"C": "cropped legs", "D": "garments"}.get(m)
        if rare:
            first = [u for u in usable if rare in u[1]][: (want[m] * 3) // 5]
            usable = first + [u for u in usable if rare not in u[1]]
        take = usable[: want[m]]
        print(f"module {m} ({MODULES[m]['title']}): {n_lines} library lines carry it, {len(made)} made it through the "
              f"pipeline, {len(usable)} usable, {len(take)} blocks", flush=True)
        picked += [(m, T, sw) for T, sw in take]

    cells, blocks, levels_of = [], [], {}
    kinds = ["plain", "place"] * (len(picked) // 2 + 1)
    rng.shuffle(kinds)
    for i, (m, T, sw) in enumerate(picked):
        blk = f"cand|{m}|{i:03d}"
        bg = kinds[i]
        base = backdrop(T, bg, rng)
        seed = int(hashlib.sha256(f"candidates|{blk}".encode()).hexdigest()[:12], 16)
        names = list(sw)
        placebo = next(p for p in PLACEBOS if p not in base)
        combos = list(itertools.product([1, 0], repeat=len(names)))
        combos += [(1,) * len(names) + ("placebo",), (0,) * len(names) + ("placebo",)]
        for v, combo in enumerate(combos):
            lv = {n: combo[j] for j, n in enumerate(names)}
            lv["placebo"] = int(len(combo) > len(names))
            drop = {t for n in names if not lv[n] for t in sw[n]}
            tags = [t for t in base if t not in drop] + ([placebo] if lv["placebo"] else [])
            cid = f"{blk}#v{v}"
            cells.append({"unit": f"module {m}", "block": blk, "arm": "resolved", "seed": seed, "id": cid,
                          "probe": "variant", "text": ", ".join(tags), "key": ",".join(sorted(set(tags))),
                          "factors": [f"-{n}" for n in names if not lv[n]] + ([f"+{placebo}"] if lv["placebo"] else [])})
            levels_of[cid] = lv
        blocks.append({"block": blk, "module": m, "seed": seed, "backdrop": bg, "base": ", ".join(base),
                       "switched": sw, "factors": names, "placebo": placebo, "variants": len(combos)})
    # a few cells drawn twice, to keep checking that a prompt and a seed make one picture
    for b in rng.sample(blocks, min(args.repeats, len(blocks))):
        src = next(c for c in cells if c["id"] == f"{b['block']}#v0")
        cells.append({**src, "id": f"{b['block']}#again", "probe": "repeat"})
    by = collections.defaultdict(list)
    for c in cells:
        by[c["block"]].append(c)
    order = list(by)
    rng.shuffle(order)
    cells = [c for b in order for c in by[b]]
    print(f"blocks {len(blocks)}, cells {len(cells)} (~{len(cells) * 14.2 / 3600:.1f} h at 14.2 s)")
    design = {"screen": "candidates", "blocks": blocks, "levels": levels_of, "hypotheses": HYPOTHESES}
    if args.dry_run:
        for b in blocks[:3]:
            print("  ", b["block"], b["backdrop"], b["factors"], "|", b["base"][:200])
        json.dump(design, open(os.path.join(tmp, "design.json"), "w", encoding="utf-8"), ensure_ascii=False)
        print(json.dumps({"dry_design": os.path.join(tmp, "design.json")}))
        return
    trial_id = hashlib.sha256(("candidates" + "".join(c["id"] + c["text"] for c in cells)).encode()).hexdigest()[:16]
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


# ------------------------------------------------------------------------------------- the model

def columns(m):
    """The fitted terms of module m: each factor, the placebo, the pre-registered interactions, and
    each factor's change with the backdrop (a block-level assignment, so only its interactions with
    the factors are identified inside blocks)."""
    names = [n for n, _ in MODULES[m]["factors"]]
    out = []
    for n in names:
        out.append((n, (lambda n: lambda L, B: float(L[n]) if n in L else None)(n)))
    out.append(("placebo", lambda L, B: float(L["placebo"])))
    for a, b in MODULES[m]["inter"]:
        out.append((f"{a} x {b}", (lambda a, b: lambda L, B: float(L[a] * L[b]) if a in L and b in L else None)(a, b)))
    for n in names:
        out.append((f"{n} x place", (lambda n: lambda L, B: float(L[n] * (B["backdrop"] == "place")) if n in L else None)(n)))
    return out


def design_matrices(design, m):
    """Per block, the 0/1 matrix of the module's terms over its cells (a term the block cannot
    express — a factor it does not carry — is 0 throughout, and drops out of its stratum)."""
    cols = columns(m)
    out = []
    for B in design["blocks"]:
        if B["module"] != m:
            continue
        rows = []
        for v in range(B["variants"]):
            L = design["levels"][f"{B['block']}#v{v}"]
            rows.append([(f(L, B) or 0.0) for _, f in cols])
        out.append((B, np.array(rows)))
    return [n for n, _ in cols], out


def fit(names, strata):
    keep = [j for j in range(len(names)) if any(0 < X[:, j].sum() < len(X) for X, y in strata)]
    beta, se, used = clogit([(X[:, keep], y) for X, y in strata], len(keep))
    res = {}
    for k, j in enumerate(keep):
        z = beta[k] / se[k]
        res[names[j]] = (math.exp(beta[k]), math.exp(beta[k] - 1.96 * se[k]), math.exp(beta[k] + 1.96 * se[k]), z,
                         math.erfc(abs(z) / math.sqrt(2)))
    return res, used


# ----------------------------------------------------------------------------------------- simulate

def simulate(args):
    design = json.load(open(args.design, encoding="utf-8"))
    rng = np.random.default_rng(1)
    for m in MODULES:
        names, mats = design_matrices(design, m)
        if not mats:
            continue
        # planted truth: each hypothesis at the size the bias check measured, halved on the log scale
        # (or `--effect` for all), everything else — the placebo included — at odds ratio 1
        truth = np.zeros(len(names))
        for term, sign in HYPOTHESES[m]:
            truth[names.index(term)] = sign * math.log(args.effect or MEASURED[term] ** args.shrink)
        hits = collections.Counter()
        fp = collections.Counter()
        for _ in range(args.reps):
            strata = []
            for B, X in mats:
                a = rng.normal(math.log(args.base / (1 - args.base)), args.spread)
                p = 1 / (1 + np.exp(-(a + X @ truth)))
                strata.append((X, (rng.random(len(p)) < p).astype(float)))
            res, used = fit(names, strata)
            for term, sign in HYPOTHESES[m]:
                if term in res and res[term][4] < 0.05 and np.sign(math.log(res[term][0])) == sign:
                    hits[term] += 1
            for term in names:
                if truth[names.index(term)] == 0 and term in res and res[term][4] < 0.05:
                    fp[term] += 1
        planted = {h: round(math.exp(truth[names.index(h)]), 2) for h, _ in HYPOTHESES[m]}
        print(f"module {m}: {len(mats)} blocks, planted OR {planted}, "
              f"base rate {args.base:.0%}, block spread {args.spread}")
        for term, _ in HYPOTHESES[m]:
            print(f"   power   {term:22s} {hits[term] / args.reps:5.0%}")
        null = [t for t in names if truth[names.index(t)] == 0]
        print(f"   false positives on null terms at p<0.05: mean {sum(fp[t] for t in null) / args.reps / max(1, len(null)):.1%}"
              f" (placebo {fp['placebo'] / args.reps:.1%})")


# --------------------------------------------------------------------------------------------- read

def read(args):
    d = args.round
    design = json.load(open(os.path.join(d, "design.json"), encoding="utf-8"))
    rows = rows_of(d)
    keep = set(os.listdir(args.keep)) if args.keep and os.path.isdir(args.keep) else None
    file_of = lambda r: os.path.basename(r["file"].replace("\\", "/"))
    again = [(rows[k]["solo"], rows[k.replace("#again", "#v0")]["solo"]) for k in rows if k.endswith("#again")
             and k.replace("#again", "#v0") in rows]
    if again:
        print(f"repeats: {sum(abs(a - b) < 1e-6 for a, b in again)}/{len(again)} identical")
    outcomes = {"tagger (not one girl)": lambda r: r["solo"] < SOLO}
    if keep is not None:
        outcomes["user (sorted out)"] = lambda r: file_of(r) in keep
        outcomes["deformed (sorted out, one girl to the tagger)"] = lambda r: (file_of(r) in keep) if r["solo"] >= SOLO else None
    result = {}
    for m in MODULES:
        names, mats = design_matrices(design, m)
        if not mats:
            continue
        for oname, label in outcomes.items():
            strata = []
            for B, X in mats:
                ys, xs = [], []
                for v in range(B["variants"]):
                    r = rows.get(f"{B['block']}#v{v}")
                    y = label(r) if r is not None else None
                    if y is None:
                        continue
                    ys.append(float(y))
                    xs.append(X[v])
                if len(ys) >= 2:
                    strata.append((np.array(xs), np.array(ys)))
            res, used = fit(names, strata)
            n = sum(len(y) for _, y in strata)
            f = int(sum(y.sum() for _, y in strata))
            print(f"\nmodule {m} ({MODULES[m]['title']}), {oname}: {len(strata)} blocks ({used} with both outcomes), "
                  f"{n} pictures, {f} failed")
            hyp = {t for t, _ in HYPOTHESES[m]}
            for term in names:
                if term in res:
                    o, lo, hi, z, p = res[term]
                    mark = " <- pre-registered" if term in hyp else (" <- placebo" if term == "placebo" else "")
                    print(f"   {term:24s} OR {o:6.2f} [{lo:5.2f}, {hi:7.2f}]  p {p:.3g}{mark}")
            result[f"{m}|{oname}"] = res
    json.dump(result, open(os.path.join(d, "candidate_screen.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--rounds", required=True)
    b.add_argument("--template-round", required=True)
    b.add_argument("--lab", default=LAB)
    b.add_argument("--blocks-a", type=int, default=60)
    b.add_argument("--blocks-b", type=int, default=30)
    b.add_argument("--blocks-c", type=int, default=40)
    b.add_argument("--blocks-d", type=int, default=40)
    b.add_argument("--repeats", type=int, default=12)
    b.add_argument("--seed", type=int, default=20261005)
    b.add_argument("--dry-run", action="store_true")
    s = sub.add_parser("simulate")
    s.add_argument("--design", required=True)
    s.add_argument("--effect", type=float, default=0.0, help="one odds ratio for every hypothesis; 0 = the measured ones, halved on the log scale")
    s.add_argument("--base", type=float, default=0.3)
    s.add_argument("--shrink", type=float, default=0.5, help="the measured log odds ratio is multiplied by this")
    s.add_argument("--spread", type=float, default=1.5)
    s.add_argument("--reps", type=int, default=200)
    r = sub.add_parser("read")
    r.add_argument("--round", required=True)
    r.add_argument("--keep", default="")
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    {"build": build, "simulate": simulate, "read": read}[args.cmd](args)


if __name__ == "__main__":
    main()
