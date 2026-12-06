"""Many causes and cures at once: a balanced factorial screen on the pool's own prompts and seeds.

The modifier round drew 2,000 recombined prompts; the user's keep folder and the tagger say which
failed, and the `solo` follow-up drew every prompt without `solo` again with it. What they point at
(see the session notes of 2026-10-03):

- a missing `solo` — written after `1girl` it cured 259 of 416 failures and broke 1 of 256 passes,
  but the rule node's `append` would put it at the END of the prompt, which was never drawn;
- `standing` (randomised odds ratio ~10), against which a place background was the one lever
  (0.13); round 5 only ever ADDED a background to prompts without one — swapping a plain one for a
  place, and taking a place away, were never drawn;
- preset P's character block (bags under eyes, black eyes, black hair, blunt bangs, empty eyes,
  ringed eyes; odds ratio ~3 even with `solo`) — which of its tags does it is unknown, and so is
  `jimiko`/`mojo`, which ride in with its lines;
- `from behind` beside what only a front view shows (the node's rule covers only `cleavage`);
- two or more outfits in one prompt;
- tags that only rode along with `standing` — `legs apart`, `full body` — and `glasses`, the
  preset's accessory, all acquitted by the randomised check but never removed on a fixed seed;
- the sheet negative in the encoder (cured 147/599 in round 5 but broke 8/60 passes — is it still
  worth anything once `solo` is written?);
- raised arms (6 of the 17 deformed pictures), the misspelt `vary long hair` (respelling cured
  91/102 in round 3, still not a rule), and the prompt's length (odds ratio 1.3 per 10 tags).

Each is a factor. A block is one pool prompt on the very seed it was drawn on; each of its variants
switches on a balanced random half of the factors that apply to it — every factor on in exactly half
the variants, drawn independently per factor — so every factor, and every pair of factors, is seen
both ways inside the block, on the same noise. The source round's picture (every factor off) and the
follow-up's (`solo` after `1girl`) are known and are not drawn again: renders are deterministic per
prompt and seed (273/273 and 24/24 redraws identical). A few are redrawn here to keep checking that.

`build` writes the round; `read` fits a conditional logistic model with one stratum per block (so
only differences inside a block count) over the new pictures and the known ones.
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

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from outfits import split as split_outfits  # noqa: E402
from solo_screen import PLACES, SHEET_NEGATIVE, backdrop_of  # noqa: E402

SOLO = 0.5
LAB = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "preference-lab", "target", "release", "preference-lab.exe")
CORE = {"bags under eyes", "black eyes", "black hair", "blunt bangs", "empty eyes", "ringed eyes"}   # preset P
# What only a front view shows: beside `from behind` these failed 41% against 6% for `from behind` alone.
FRONT = {"cleavage", "collarbone", "navel", "stomach", "midriff", "underboob", "nipples", "covered nipples", "abs",
         "linea alba", "pussy", "pubic hair", "groin"}
ARMS = {"arms up", "arm up", "arms behind head", "arm behind head", "stretching", "outstretched arms", "arms raised"}
# Tags to take out one by one: preset P's own, what rides in with its lines, and its accessory.
TAG_FACTORS = {"-empty eyes": ["empty eyes"], "-ringed eyes": ["ringed eyes"], "-bags under eyes": ["bags under eyes"],
               "-black eyes": ["black eyes"], "-blunt bangs": ["blunt bangs"], "-jimiko/mojo": ["jimiko", "mojo"],
               "-glasses": ["glasses"], "-standing": ["standing"], "-full body": ["full body"],
               "-legs apart": ["legs apart"]}
RARE = ("back-front", "-jimiko/mojo")
TRIM_COMPONENTS = {"accessory", "exposure", "expression"}
TRIM_SHARE = 0.4
MISSPELT = ("vary long hair", "very long hair")


def rows_of(d):
    rows = {}
    path = os.path.join(d, "auto.jsonl")
    if os.path.exists(path):
        for line in open(path, encoding="utf-8"):
            try:
                r = json.loads(line)
            except ValueError:
                continue
            rows[r["id"]] = r
    return rows


def seed_of(trial, block):
    return int(hashlib.sha256(f"{trial}|{block}".encode()).hexdigest()[:12], 16)


def tags_of(text):
    out = []
    for t in text.split(","):
        t = t.strip().lower()
        if t and t not in out:
            out.append(t)
    return out


def lexicon(lab, tags):
    with tempfile.TemporaryDirectory() as tmp:
        src, dst = os.path.join(tmp, "tags.txt"), os.path.join(tmp, "lex.jsonl")
        open(src, "w", encoding="utf-8").write("\n".join(sorted(tags)))
        subprocess.run([lab, "--lexicon", src, dst], check=True, stdout=subprocess.DEVNULL)
        return {o["tag"]: o["component"] for o in map(json.loads, open(dst, encoding="utf-8"))}


# ------------------------------------------------------------------------------------------ factors

def applicable(tags, comp):
    """{factor: [levels it can take besides 'off']} for a prompt, plus what the variants need."""
    T = set(tags)
    out, meta = {}, {}
    if "solo" not in T:
        out["solo"] = ["after", "end"]
    out["negative"] = [1]
    kind = backdrop_of(T)
    meta["backdrop"] = kind
    out["background"] = {"none": ["place", "white"], "plain": ["place"], "other": ["place"], "place": ["white"]}[kind]
    for name, ts in TAG_FACTORS.items():
        if T & set(ts):
            out[name] = [1]
    if T & ARMS:
        out["-arms up"] = [1]
    if "from behind" in T and T & FRONT:
        out["back-front"] = ["drop front", "drop behind"]
    outfits = split_outfits(tags)[0]
    if len(outfits) >= 2:
        out["one outfit"] = [1]
        meta["outfits"] = outfits
    if MISSPELT[0] in T:
        out["respell"] = [1]
    touched = set(FRONT) | ARMS | {t for ts in TAG_FACTORS.values() for t in ts} | {"1girl", "solo", "from behind",
                                                                                    MISSPELT[0]}
    touched |= {t for o in outfits for t in o["tags"]}
    # Eye states and gaze stay out of the trim: `closed eyes` is half of the strongest contradiction
    # the rounds found, and dropping it would be a cure, not a shorter prompt.
    pool = [t for t in tags if comp.get(t) in TRIM_COMPONENTS and t not in touched and t not in PLACES
            and not t.endswith("background") and "eye" not in t and not t.startswith("looking")
            and t != "facing away"]
    if len(pool) >= 3:
        out["trim"] = [1]
        meta["trim_pool"] = pool
    return out, meta


def assign(factors, k, rng):
    """k variants' levels: each factor 'on' (or at one of its levels) in exactly half of them, drawn
    independently per factor. A three-level factor (two levels besides off) spreads its on-half over
    both levels; `solo` has no 'off' half beyond one variant — the off picture is known already."""
    cols = {}
    half = k // 2
    for name, levels in factors.items():
        if name == "solo":
            # end is what the node would write; after is what the follow-up drew; none is the source
            slots = ["end"] * half + ["after"] * max(1, (k - half) // 2)
            slots += ["off"] * (k - len(slots))
        elif len(levels) == 1:
            slots = [levels[0]] * half + ["off"] * (k - half)
        else:
            on = [levels[i % len(levels)] for i in range(half)]
            rng.shuffle(on)
            slots = on + ["off"] * (k - half)
        rng.shuffle(slots)
        cols[name] = slots
    return [{name: cols[name][v] for name in factors} for v in range(k)]


def render(tags, levels, meta, place, rng):
    """The variant's tag list and what changed, for one assignment of levels."""
    drop, changes = set(), []
    T = set(tags)
    for name, ts in TAG_FACTORS.items():
        if levels.get(name, "off") != "off":
            gone = [t for t in ts if t in T]
            drop.update(gone)
            changes += [f"-{t}" for t in gone]
    if levels.get("-arms up", "off") != "off":
        gone = [t for t in tags if t in ARMS]
        drop.update(gone)
        changes += [f"-{t}" for t in gone]
    bf = levels.get("back-front", "off")
    if bf == "drop front":
        gone = [t for t in tags if t in FRONT]
        drop.update(gone)
        changes += [f"-{t}" for t in gone]
    elif bf == "drop behind":
        drop.add("from behind")
        changes.append("-from behind")
    if levels.get("one outfit", "off") != "off":
        outfits = meta["outfits"]
        kept = rng.randrange(len(outfits))
        # a top two sets of bottoms share stays with whichever is kept
        gone = [t for j, o in enumerate(outfits) if j != kept for t in o["tags"] if t not in outfits[kept]["tags"]]
        gone = list(dict.fromkeys(gone))
        drop.update(gone)
        changes.append(f"one outfit: {outfits[kept]['kind']}")
        changes += [f"-{t}" for t in gone]
    if levels.get("trim", "off") != "off":
        pool = [t for t in meta["trim_pool"] if t not in drop]
        gone = rng.sample(pool, max(2, round(TRIM_SHARE * len(pool)))) if len(pool) >= 2 else []
        drop.update(gone)
        changes += [f"-{t} (trim)" for t in gone]
    bg = levels.get("background", "off")
    add = []
    if bg != "off":
        if bg == "place":
            gone = [t for t in tags if t.endswith("background")]
            add.append(place)
        else:   # white: a place, or nothing, becomes a plain white one
            gone = [t for t in tags if t in PLACES or t.endswith("background")]
            add.append("white background")
        drop.update(gone)
        changes += [f"-{t}" for t in gone] + [f"+{a}" for a in add]
    out = []
    for t in tags:
        if t in drop:
            continue
        if t == MISSPELT[0] and levels.get("respell", "off") != "off":
            out.append(MISSPELT[1])
            changes.append(f"{MISSPELT[0]} -> {MISSPELT[1]}")
            continue
        out.append(t)
        if t == "1girl" and levels.get("solo") == "after":
            out.append("solo")
            changes.append("+solo (after 1girl)")
    out += [a for a in add if a not in out]
    if levels.get("solo") == "end":
        out.append("solo")
        changes.append("+solo (end)")
    if levels.get("negative", "off") != "off":
        changes.append("negative: sheet tags (encoder)")
    return out, changes


# -------------------------------------------------------------------------------------------- build

def build(args):
    rng = random.Random(args.seed)
    src = json.load(open(os.path.join(args.source, "design.json"), encoding="utf-8"))
    src_rows = rows_of(args.source)
    solo_design = json.load(open(os.path.join(args.solo, "design.json"), encoding="utf-8"))
    solo_rows = rows_of(args.solo)
    keep = set(os.listdir(args.keep)) if args.keep and os.path.isdir(args.keep) else set()
    with_solo = {p["i"]: solo_rows.get(f"addsolo|{p['i']:04d}|0#with") for p in solo_design["prompts"]}

    pool = []
    for i, p in enumerate(src["prompts"]):
        b = f"mod|{i:04d}|0"
        cell = f"{b}#modified" if p["dropped"] else f"{b}#raw"
        r = src_rows.get(cell)
        if r is None:
            continue
        tags = tags_of(p["modified"])
        f = os.path.basename(r["file"].replace("\\", "/"))
        fail = r["solo"] < SOLO or f in keep
        w = with_solo.get(i)
        if "solo" in tags:
            world_fail, cat = fail, ("fails with solo" if fail else "passes")
        elif w is None:
            continue
        else:
            world_fail = w["solo"] < SOLO
            cat = "fails with solo" if world_fail else ("cured by solo" if fail else "passes")
        pool.append({"i": i, "tags": tags, "cat": cat, "fail": fail, "source_cell": cell,
                     "solo_cell": f"addsolo|{i:04d}|0#with" if w is not None else None,
                     "seed": seed_of(src["trial"], b)})
    comp = lexicon(args.lab, {t for x in pool for t in x["tags"]})
    for x in pool:
        x["factors"], x["meta"] = applicable(x["tags"], comp)

    # ---- which prompts become blocks
    chosen = {x["i"]: x for x in pool if x["cat"] == "fails with solo"}
    cured = [x for x in pool if x["cat"] == "cured by solo"]
    for x in rng.sample(cured, min(args.cured, len(cured))):
        chosen[x["i"]] = x
    rest = [x for x in pool if x["i"] not in chosen]
    # every prompt a rare factor applies to, up to a cap among those that pass
    for name, cap in (("back-front", 10 ** 6), ("respell", 10 ** 6), ("one outfit", args.rare_passed)):
        have = [x for x in rest if name in x["factors"] and x["i"] not in chosen]
        for x in rng.sample(have, min(cap, len(have))):
            chosen[x["i"]] = x
    # passes, leaning towards the prompts the questions are about
    rest = [x for x in pool if x["i"] not in chosen and x["cat"] == "passes"]
    def weight(x):
        F = x["factors"]
        return 1 + 1.5 * ("-standing" in F) + 1.5 * ("-empty eyes" in F) + ("-arms up" in F) + \
            ("-jimiko/mojo" in F) + (x["meta"]["backdrop"] == "none")
    keyed = sorted(rest, key=lambda x: -rng.random() ** (1 / weight(x)))
    for x in keyed[: args.passed]:
        chosen[x["i"]] = x
    blocks = sorted(chosen.values(), key=lambda x: x["i"])

    # ---- variants
    cells, block_meta, levels_of = [], [], {}
    repeat = set()
    fails_b = [x["i"] for x in blocks if x["fail"]]
    passes_b = [x["i"] for x in blocks if not x["fail"]]
    repeat.update(rng.sample(fails_b, min(args.repeats // 2, len(fails_b))))
    repeat.update(rng.sample(passes_b, min(args.repeats - len(repeat), len(passes_b))))
    for x in blocks:
        blk = f"fac|{x['i']:04d}|0"
        place = rng.choice(("outdoors", "indoors"))
        base = {"unit": x["cat"], "block": blk, "arm": "resolved", "seed": x["seed"]}
        # a block with many factors changes many things per variant; more variants keep each factor's
        # contrast inside the block as sharp
        k = args.variants_many if len(x["factors"]) >= args.many else args.variants
        # the questions only a few prompts can ask get more pictures each (the reader, fed simulated
        # outcomes, could not tell an odds ratio of 0.4 from 1 on these with fewer)
        if any(f in x["factors"] for f in RARE):
            k = max(k, args.variants_rare)
        for v, lv in enumerate(assign(x["factors"], k, rng)):
            tags, changes = render(x["tags"], lv, x["meta"], place, rng)
            cid = f"{blk}#v{v}"
            c = {**base, "id": cid, "probe": "variant", "text": ", ".join(tags), "key": ",".join(sorted(set(tags))),
                 "factors": changes}
            if lv.get("negative", "off") != "off":
                c["negative"], c["negative_at"] = SHEET_NEGATIVE, "encoder"
            cells.append(c)
            levels_of[cid] = lv
        if x["i"] in repeat:
            cid = f"{blk}#asis"
            cells.append({**base, "id": cid, "probe": "as is (repeat)", "text": ", ".join(x["tags"]),
                          "key": ",".join(sorted(set(x["tags"]))), "factors": []})
        block_meta.append({"block": blk, "i": x["i"], "category": x["cat"], "seed": x["seed"], "variants": k, "place": place,
                           "base": ", ".join(x["tags"]), "factors": x["factors"], "backdrop": x["meta"]["backdrop"],
                           "preset_p": CORE <= set(x["tags"]), "source_cell": x["source_cell"],
                           "solo_cell": x["solo_cell"], "outfits": x["meta"].get("outfits")})

    # blocks in random order, each block's cells together: a round stopped early is a random sample
    by = collections.defaultdict(list)
    for c in cells:
        by[c["block"]].append(c)
    order = list(by)
    rng.shuffle(order)
    cells = [c for b in order for c in by[b]]

    if args.dry_run:
        report(blocks, cells)
        return
    trial_id = hashlib.sha256(("factors" + "".join(c["id"] + c["text"] for c in cells)).encode()).hexdigest()[:16]
    now = datetime.datetime.now()
    d = os.path.join(args.rounds, f"{now:%Y-%m-%d_%H%M%S}_{trial_id}")
    os.makedirs(d)
    rnd = json.load(open(os.path.join(args.source, "round.json"), encoding="utf-8"))
    json.dump({"id": trial_id, "createdAt": f"{now:%Y-%m-%d %H:%M}", "budget": len(cells), "folder": None,
               "mode": "ablation", "width": rnd["width"], "height": rnd["height"], "template": rnd["template"]},
              open(os.path.join(d, "round.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    json.dump({"id": trial_id, "cells": cells, "factors": [], "crosses": []},
              open(os.path.join(d, "trial.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    open(os.path.join(d, "trial.txt"), "w", encoding="utf-8").write("\n".join(c["text"] for c in cells) + "\n")
    json.dump({"screen": "factors", "trial": trial_id, "source": args.source, "solo": args.solo,
               "negative": SHEET_NEGATIVE, "blocks": block_meta, "levels": levels_of},
              open(os.path.join(d, "design.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    for name in ("template_api.json", "template_ui.json", "template_source.txt"):
        with open(os.path.join(args.source, name), "rb") as f_in, open(os.path.join(d, name), "wb") as f_out:
            f_out.write(f_in.read())
    report(blocks, cells)
    print(json.dumps({"dir": d, "blocks": len(blocks), "cells": len(cells)}, ensure_ascii=False))


def report(blocks, cells):
    cats = collections.Counter(x["cat"] for x in blocks)
    fac = collections.Counter(f for x in blocks for f in x["factors"])
    per_block = [len(x["factors"]) for x in blocks]
    print(f"blocks {len(blocks)} {dict(cats)}")
    print(f"cells {len(cells)} (variants {sum(c['probe'] == 'variant' for c in cells)}, "
          f"repeats {sum(c['probe'] != 'variant' for c in cells)}); ~{len(cells) * 14.2 / 3600:.1f} h at 14.2 s")
    print(f"factors per block: mean {sum(per_block) / len(per_block):.1f}, max {max(per_block)}")
    for f, n in fac.most_common():
        print(f"   {f:18s} {n:4d} blocks")


# --------------------------------------------------------------------------------------------- read

COLUMNS = [
    ("solo after 1girl", lambda L, B: L.get("solo") == "after"),
    ("solo at end", lambda L, B: L.get("solo") == "end"),
    ("negative (encoder)", lambda L, B: L.get("negative", "off") != "off"),
    ("bg none -> place", lambda L, B: B["backdrop"] == "none" and L.get("background") == "place"),
    ("bg none -> white", lambda L, B: B["backdrop"] == "none" and L.get("background") == "white"),
    ("bg plain/other -> place", lambda L, B: B["backdrop"] in ("plain", "other") and L.get("background") == "place"),
    ("bg place -> white", lambda L, B: B["backdrop"] == "place" and L.get("background") == "white"),
    ("back-front: drop front", lambda L, B: L.get("back-front") == "drop front"),
    ("back-front: drop behind", lambda L, B: L.get("back-front") == "drop behind"),
    ("one outfit", lambda L, B: L.get("one outfit", "off") != "off"),
    ("-arms up", lambda L, B: L.get("-arms up", "off") != "off"),
    ("respell vary long hair", lambda L, B: L.get("respell", "off") != "off"),
    ("trim minor tags", lambda L, B: L.get("trim", "off") != "off"),
] + [(name, (lambda name: lambda L, B: L.get(name, "off") != "off")(name)) for name in TAG_FACTORS]

INTERACTIONS = [
    ("solo x negative", "solo", "negative (encoder)"),
    ("solo x bg -> place", "solo", "bg -> place"),
    ("-standing x -full body", "-standing", "-full body"),
    ("-standing x bg -> place", "-standing", "bg -> place"),
    ("negative x bg -> place", "negative (encoder)", "bg -> place"),
]


def derived(L, B):
    # `solo` here is whether the prompt has it, native or added: the interaction then reads as how a
    # factor's effect changes once `solo` is written
    return {"solo": "solo" not in B["factors"] or L.get("solo") in ("after", "end"),
            "bg -> place": L.get("background") == "place"}


def clogit(strata, p, ridge=0.05, iters=100):
    """Conditional logistic regression, one stratum per block: only differences inside a block
    count, so the block's own prompt and seed cancel. Exact — every subset of the block's size."""
    prepared = []
    for X, y in strata:
        m = int(y.sum())
        if m == 0 or m == len(y):
            continue
        subs = np.array([X[list(s)].sum(0) for s in itertools.combinations(range(len(y)), m)])
        prepared.append((subs, X[y > 0].sum(0)))
    beta = np.zeros(p)
    H = np.eye(p)
    for _ in range(iters):
        g = -ridge * beta
        H = ridge * np.eye(p)
        for subs, obs in prepared:
            e = subs @ beta
            w = np.exp(e - e.max())
            w /= w.sum()
            mean = w @ subs
            g += obs - mean
            H += (subs * w[:, None]).T @ subs - np.outer(mean, mean)
        step = np.linalg.solve(H, g)
        beta += step
        if np.abs(step).max() < 1e-9:
            break
    return beta, np.sqrt(np.diag(np.linalg.inv(H))), len(prepared)


def read(args):
    global np
    import numpy as np
    d = args.round
    design = json.load(open(os.path.join(d, "design.json"), encoding="utf-8"))
    rows, src_rows, solo_rows = rows_of(d), rows_of(design["source"]), rows_of(design["solo"])
    keep = set(os.listdir(args.keep)) if args.keep and os.path.isdir(args.keep) else set()
    blocks = []
    repeats = []
    for B in design["blocks"]:
        cells = []
        off = {name: "off" for name in B["factors"]}
        for v in range(B["variants"]):
            r = rows.get(f"{B['block']}#v{v}")
            if r is not None:
                cells.append((design["levels"][f"{B['block']}#v{v}"], r, "variant"))
        if not cells:
            continue
        r = src_rows.get(B["source_cell"])
        if r is not None:
            cells.append(({**off, **({"solo": "off"} if "solo" in B["factors"] else {})}, r, "source"))
        if B["solo_cell"] and B["solo_cell"] in solo_rows and "solo" in B["factors"]:
            cells.append(({**off, "solo": "after"}, solo_rows[B["solo_cell"]], "follow-up"))
        again = rows.get(f"{B['block']}#asis")
        if again is not None:
            # the source picture drawn again: the same picture, so the tagger's fits leave it out, but
            # it is the one every-factor-off picture the user sorted alongside the variants
            cells.append((dict(off), again, "repeat"))
            if r is not None:
                repeats.append((r["solo"] < SOLO, again["solo"] < SOLO, abs(again["solo"] - r["solo"])))
        blocks.append((B, cells))
    # an old lab exe once put an `encoder` negative in the sampler's box; the rows say where it went
    misplaced = sum(1 for cid, r in rows.items() if "#v" in cid and design["levels"].get(cid, {}).get("negative", "off") != "off"
                    and r.get("negative_at") != "encoder")
    if misplaced:
        print(f"!! {misplaced} negative cells were not put in the encoder — the lab exe is older than its runner")
    if repeats:
        same = sum(a == b for a, b, _ in repeats)
        print(f"repeats: {same}/{len(repeats)} same verdict as the source picture "
              f"(largest change in the solo score {max(x for _, _, x in repeats):.3f})")
        if same < len(repeats):
            print("   !! the source pictures no longer reproduce — read the known cells with care")

    file_of = lambda r: os.path.basename(r["file"].replace("\\", "/"))

    def tagger(r, kind):
        # the tagger's verdict, one judge for every picture old and new; the redraw is the source
        # picture again and would count it twice
        return None if kind == "repeat" else r["solo"] < SOLO

    def user(r, kind):
        # the user's verdict, only on this round's pictures: those were sorted together, by one
        # standard, so a label never differs between the cells a block compares for another reason
        return file_of(r) in keep if kind in ("variant", "repeat") else None

    def deformed(r, kind):
        # one girl to the tagger and a failure to the user: what the tagger cannot see
        return user(r, kind) if r["solo"] >= SOLO else None

    def fit(title, label=tagger, select=lambda L, B, kind: True, columns=COLUMNS, inter=()):
        names = [n for n, _ in columns] + [n for n, _, _ in inter]
        strata, contrast = [], collections.defaultdict(lambda: [0, 0, 0, 0])
        for B, cells in blocks:
            X, y = [], []
            for L, r, kind in cells:
                fail = label(r, kind)
                if fail is None or not select(L, B, kind):
                    continue
                row = [float(f(L, B)) for _, f in columns]
                dv = {**derived(L, B), **dict(zip([n for n, _ in columns], row))}
                row += [float(dv[a] and dv[b]) for _, a, b in inter]
                X.append(row)
                y.append(float(fail))
            if len(y) < 2:
                continue
            X, y = np.array(X), np.array(y)
            strata.append((X, y))
            for j in range(X.shape[1]):
                if 0 < X[:, j].sum() < len(y):
                    on, offm = X[:, j] > 0, X[:, j] == 0
                    c = contrast[j]
                    c[0] += y[on].sum()
                    c[1] += on.sum()
                    c[2] += y[offm].sum()
                    c[3] += offm.sum()
        keepcols = [j for j in range(len(names)) if contrast[j][1] >= 8 and contrast[j][3] >= 8]
        strata = [(X[:, keepcols], y) for X, y in strata]
        beta, se, used = clogit(strata, len(keepcols))
        n_cells = sum(len(y) for _, y in strata)
        fails = sum(y.sum() for _, y in strata)
        print(f"\n{title}: {len(strata)} blocks ({used} with both outcomes), {n_cells} pictures, {int(fails)} failed")
        print(f"   {'factor':30s} {'pictures on':>11s} {'fail on':>8s} {'fail off':>9s}   OR [95% CI]          p")
        out = {}
        for k, j in enumerate(keepcols):
            c = contrast[j]
            o, lo, hi = (math.exp(beta[k] + z * se[k]) for z in (0, -1.96, 1.96))
            p = math.erfc(abs(beta[k] / se[k]) / math.sqrt(2))
            print(f"   {names[j]:30s} {c[1]:11d} {c[0] / c[1]:8.0%} {c[2] / c[3]:9.0%}   {o:5.2f} [{lo:5.2f}, {hi:6.2f}]  "
                  f"{p:.3g}{' *' if p < 0.05 else ''}")
            out[names[j]] = {"or": o, "ci": [lo, hi], "p": p, "on": [int(c[0]), int(c[1])], "off": [int(c[2]), int(c[3])]}
        return out

    with_solo = lambda L, B, kind: "solo" not in B["factors"] or L.get("solo") in ("after", "end")
    no_solo_columns = [c for c in COLUMNS if not c[0].startswith("solo")]
    p_only = lambda L, B, kind: B["preset_p"]
    res = {}
    print("\n======== THE TAGGER'S VERDICT (not solo = failed), every picture of every block")
    res["all"] = fit("ALL PICTURES — every factor's effect inside its blocks (OR < 1 cures)")
    res["solo_world"] = fit("WITH SOLO WRITTEN — pictures whose prompt has `solo` (native or added)",
                            select=with_solo, columns=no_solo_columns)
    res["interactions"] = fit("PRE-REGISTERED INTERACTIONS (on top of every main effect)", inter=INTERACTIONS)
    res["preset_p"] = fit("PRESET P BLOCKS ONLY", select=p_only)
    if keep:
        # The user may sort pictures while the round still renders, so the folder can cover only the
        # first stretch. Blocks render in a random order with their pictures together: a block wholly
        # inside the sorted stretch is a fair sample, and a picture after it is unsorted, not a pass.
        trial = json.load(open(os.path.join(d, "trial.json"), encoding="utf-8"))
        position = {c["id"]: i for i, c in enumerate(trial["cells"])}
        picture = lambda cid: cid.replace("|", "-").replace("#", "-") + ".png"
        sorted_upto = args.reviewed_upto if args.reviewed_upto is not None else \
            max((position[cid] for cid in rows if picture(cid) in keep), default=-1)
        block_end = collections.defaultdict(int)
        for c in trial["cells"]:
            block_end[c["block"]] = max(block_end[c["block"]], position[c["id"]])
        reviewed = {b for b, end in block_end.items() if end <= sorted_upto}
        both = [(picture(cid) in keep, r["solo"] < SOLO) for cid, r in rows.items()
                if cid.split("#")[0] in reviewed]
        print(f"\nTHE USER'S SORTING: pictures 0–{sorted_upto} in render order, {len(reviewed)} whole blocks, "
              f"{len(both)} pictures (pass --reviewed-upto to say where the sorting really stopped)")
        print(f"   both fail {sum(h and t for h, t in both)}, only the user {sum(h and not t for h, t in both)}, "
              f"only the tagger {sum(t and not h for h, t in both)}, both pass {sum(not h and not t for h, t in both)}")
        blocks = [(B, cells) for B, cells in blocks if B["block"] in reviewed]
        print("\n======== THE USER'S VERDICT (in the keep folder = failed), this round's pictures in sorted blocks")
        res["user_all"] = fit("ALL PICTURES", label=user)
        res["user_solo_world"] = fit("WITH SOLO WRITTEN", label=user, select=with_solo, columns=no_solo_columns)
        res["user_interactions"] = fit("PRE-REGISTERED INTERACTIONS", label=user, inter=INTERACTIONS)
        res["user_preset_p"] = fit("PRESET P BLOCKS ONLY", label=user, select=p_only)
        res["deformed"] = fit("DEFORMED — of the pictures the tagger calls one girl, what the user sorted out",
                              label=deformed)
    json.dump(res, open(os.path.join(d, "factor_screen.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--source", required=True, help="the modifier round (prompts, seeds, pictures)")
    b.add_argument("--solo", required=True, help="the `solo` follow-up round")
    b.add_argument("--keep", default="", help="the user's keep folder for the modifier round")
    b.add_argument("--rounds", required=True)
    b.add_argument("--lab", default=LAB, help="preference-lab.exe, for --lexicon")
    b.add_argument("--variants", type=int, default=4)
    b.add_argument("--variants-many", type=int, default=6, help="variants for a block with --many factors or more")
    b.add_argument("--many", type=int, default=10)
    b.add_argument("--variants-rare", type=int, default=8, help="variants for a block a rare factor applies to")
    b.add_argument("--cured", type=int, default=100, help="prompts `solo` cured, kept for its interactions")
    b.add_argument("--passed", type=int, default=140, help="passing prompts, for what the factors break")
    b.add_argument("--rare-passed", type=int, default=40, help="passing multi-outfit prompts")
    b.add_argument("--repeats", type=int, default=24, help="source pictures drawn again, to check determinism")
    b.add_argument("--seed", type=int, default=20261003)
    b.add_argument("--dry-run", action="store_true")
    r = sub.add_parser("read")
    r.add_argument("--round", required=True)
    r.add_argument("--keep", default="", help="the folder the user sorted this round's failures into, if any")
    r.add_argument("--reviewed-upto", type=int, default=None,
                   help="last picture (render order, from 0) the user had sorted; default: the last one moved")
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    {"build": build, "read": read}[args.cmd](args)


if __name__ == "__main__":
    main()
