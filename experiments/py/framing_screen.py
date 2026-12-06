"""The composition screen: which composition tags exclude each other, and which tags break the
composition they are asked beside. Rendered; `framing_conflicts.py` is its library stage 0.

Composition is where the camera stands (`from above`, `from side`, `from behind`), how much of the
figure it takes (`close-up`, `upper body`, `cowboy shot`), what it is about (`ass focus`) and where
the figure looks (`looking back`). A picture can carry several — `from above, from side, close-up`
is one camera — so the screen asks every pair, not only the ones a rule already calls rivals:

- **composition × composition**: every pair of the vocabulary below (shot, view, focus, gaze);
- **composition × part**: each composition with tags of the body regions it leaves out of frame
  or turns away (`upper body` with the legs and feet, `from behind` with the face and chest,
  `head out of frame` with the face and head), and `full body` / `wide shot` with the chest tags
  that pull a frame in. The regions are the lexicon's; the tags are each region's most used.

**Design.** A block is one base scene on one seed (`auto_screen.py` draws every cell of a block
from the same noise). Every block carries the base alone, the base with each composition tag and
each part tag alone, and the base with each pair — so a pair is read against both its halves on
the same picture. Bases are scenes that came out as one girl alone in the library, on one quiet
unnamed preset, with every composition, pose and part word taken out first.

**Reading** (`read`). A pair picture answers for both its tags. For a composition tag A beside B:

- a shot size with a width is *broken* when the picture is wider than asked (narrower for
  `full body` / `wide shot`), against A alone on the same block;
- any composition tag the tagger knows: the drop in the tagger's probability for A, against A
  alone on the same block. The tagger names views conservatively and by one-tag convention, so
  the difference on shared noise is read, never the level;
- a part B: whether it was drawn;
- one girl alone or not.

Sign-flip tests over blocks, Benjamini–Hochberg per outcome.
"""
import argparse
import collections
import datetime
import hashlib
import itertools
import json
import os
import random
import sys

import numpy as np

SOLO = 0.5
SEE = 0.35
HEAD = ["1girl", "solo"]

SHOTS = ["close-up", "portrait", "upper body", "cowboy shot", "full body", "lower body", "wide shot", "very wide shot",
         "head out of frame", "feet out of frame", "cropped legs", "cropped torso"]
VIEWS = ["from above", "from below", "from behind", "from side", "straight-on", "dutch angle", "profile", "facing away",
         "upside-down", "sideways", "pov", "selfie", "foreshortening", "fisheye"]
FOCUS = ["ass focus", "foot focus", "back focus", "breast focus", "hip focus", "crotch focus", "armpit focus",
         "navel focus", "thigh focus", "eye focus"]
GAZE = ["looking at viewer", "looking back", "looking to the side", "looking down", "looking up"]
COMPOSITION = SHOTS + VIEWS + FOCUS + GAZE
KIND = {**{t: "shot" for t in SHOTS}, **{t: "view" for t in VIEWS}, **{t: "focus" for t in FOCUS},
        **{t: "gaze" for t in GAZE}}

PARTS = {   # the lexicon's regions, each region's most used tags in the library
    "eyes": ["glasses", "one eye closed", "tareme", "empty eyes", "bags under eyes"],
    "mouth": ["open mouth", "tongue out", "teeth", "parted lips", ":d"],
    "face": ["smile", "blush", "grin", "mole", "expressionless"],
    "head": ["hat", "earrings", "animal ears", "twintails", "halo"],
    "chest": ["cleavage", "collarbone", "nipples", "bra", "bare shoulders"],
    "torso": ["navel", "stomach", "midriff", "crop top", "open jacket"],
    "groin": ["panties", "groin", "highleg"],
    "legs": ["thighhighs", "skirt", "shorts", "pants", "pantyhose", "legs apart"],
    "feet": ["shoes", "barefoot", "high heels", "socks", "boots", "toes"],
    "back": ["ass", "back", "bare back", "tail", "wings"],
    "pose": ["standing", "sitting", "kneeling", "lying", "squatting", "walking"],
}
OUT_OF_FRAME = {   # which regions a composition leaves out, turns away, or (full body) pulls against
    "close-up": ["torso", "groin", "legs", "feet", "back", "pose"],
    "portrait": ["torso", "groin", "legs", "feet", "back", "pose"],
    "upper body": ["groin", "legs", "feet", "pose"],
    "cowboy shot": ["feet"],
    "feet out of frame": ["feet"],
    "cropped legs": ["feet"],
    "head out of frame": ["eyes", "mouth", "face", "head"],
    "lower body": ["eyes", "mouth", "face", "head", "chest"],
    "cropped torso": ["eyes", "mouth", "face", "head", "legs", "feet"],
    "from behind": ["eyes", "mouth", "face", "chest", "torso"],
    "facing away": ["eyes", "mouth", "face", "chest", "torso"],
    "back focus": ["eyes", "mouth", "face", "chest", "torso"],
    "full body": ["chest"],
    "wide shot": ["chest"],
}
WIDER = {
    "close-up": ["cowboy_shot", "full_body", "lower_body", "feet", "wide_shot"],
    "portrait": ["cowboy_shot", "full_body", "lower_body", "feet", "wide_shot"],
    "upper body": ["cowboy_shot", "full_body", "lower_body", "feet", "wide_shot"],
    "cowboy shot": ["full_body", "wide_shot"],
    "feet out of frame": ["full_body"],
    "cropped legs": ["full_body"],
}
NARROWER = {"full body": ["cowboy_shot", "upper_body", "portrait", "close-up", "feet_out_of_frame"],
            "wide shot": ["cowboy_shot", "upper_body", "portrait", "close-up"],
            "very wide shot": ["cowboy_shot", "upper_body", "portrait", "close-up"]}

UNSETTLING = {"lying", "on back", "on stomach", "on side", "all fours", "leaning forward", "bent over", "feet", "legs",
              "out of frame", "dutch angle", "from outside", "multiple views"}
AVOID = {"closed eyes", "nude", "completely nude", "pendulum", "color guide", "zoom layer", "multiple views", "chibi",
         "sketch", "reference sheet", "character sheet", "split screen", "inset", "comic",
         "pussy", "anus", "bottomless", "groin", "spread legs", "cameltoe", "hip bones", "crotch"}
# A base tag with one of these words is about something the screen puts in or leaves out — a part,
# a view, a shot, a gaze — whatever its colour or wording (`white shoes`, `looking to the side`).
PART_WORDS = {"ankle", "ankles", "leg", "legs", "legwear", "thigh", "thighs", "knee", "knees", "kneehighs", "foot",
              "feet", "footwear", "toe", "toes", "toenails", "sole", "soles", "heel", "heels", "hip", "hips", "waist",
              "navel", "midriff", "stomach", "ass", "butt", "crotch", "groin", "shoe", "shoes", "boot", "boots",
              "sneakers", "sandals", "loafers", "sock", "socks", "thighhighs", "pantyhose", "skirt", "pants", "jeans",
              "shorts", "panties", "belt", "garter", "back", "backless", "thighhigh", "slippers", "highleg",
              "bottoms", "denim", "skindentation", "janes", "cutoffs", "fly", "kneepits", "split", "focus", "looking",
              "from", "shot", "frame", "view", "profile", "cleavage", "collarbone", "nipples", "bra", "tail", "wings",
              "hat", "halo", "twintails", "glasses", "earrings", "smile", "blush", "grin", "mouth", "teeth", "tongue",
              "miniskirt", "microskirt", "dimples", "blades", "nape", "sideboob", "underboob", "armpits", "armpit",
              "underwear", "lingerie", "lifting", "sitting", "kneeling", "standing", "squatting", "walking", "floor",
              "ryouiki", "klein", "pov", "downblouse", "incoming", "eyewear", "upskirt", "peeking"}


def escaped(tag):
    return tag.replace("(", "\\(").replace(")", "\\)") if ("(" in tag or ")" in tag) else tag


def text(tags):
    return ", ".join(escaped(t) for t in tags if t)


def pairs():
    """(A, B, family) for every pair the screen asks."""
    out = [(a, b, "composition") for a, b in itertools.combinations(COMPOSITION, 2)]
    for a, regions in OUT_OF_FRAME.items():
        for r in regions:
            for b in PARTS[r]:
                out.append((a, b, f"part:{r}"))
    return out


def build(args):
    failures = json.load(open(args.failures, encoding="utf-8"))
    quiet = failures["quiet_preset"]
    rng = random.Random(20260930)
    part_tags = sorted({t for ts in PARTS.values() for t in ts})
    tested = set(COMPOSITION) | set(part_tags)
    bases = []
    for sc in failures["clean_scenes"]:
        if set(sc) & AVOID or any(w in t for t in sc for w in ("pussy", "anus", "vagina", "penis")):
            continue
        # A name in brackets is a character or a costume, which brings its own framing and body.
        kept = [t for t in sc if t not in tested and t not in UNSETTLING and t not in quiet and t not in HEAD
                and "(" not in t and not set(t.replace("-", " ").split()) & PART_WORDS]
        if len(kept) >= args.min_tags:
            bases.append(kept)
    rng.shuffle(bases)
    bases = bases[: args.bases]

    cells = []
    head = HEAD + quiet

    def add(block, name, tags, probe, a, b):
        cells.append({"id": f"{block}#{name}", "unit": f"{a or '-'} × {b or '-'}", "block": block, "arm": "resolved",
                      "probe": probe, "a": a, "b": b, "text": text(tags), "key": ",".join(sorted(set(tags))),
                      "factors": [t for t in (a, b) if t]})
    todo = pairs()
    for bi, base in enumerate(bases):
        block = f"comp|{bi:02d}|0"
        add(block, "base", head + base, "base", None, None)
        for t in COMPOSITION:
            add(block, t, head + [t] + base, "single", t, None)
        for t in part_tags:
            add(block, t, head + base + [t], "single", t, None)
        for a, b, fam in todo:
            # composition first, as a prompt is usually written; a part after the scene
            tags = head + [a, b] + base if fam == "composition" else head + [a] + base + [b]
            add(block, f"{a} + {b}", tags, fam, a, b)
    # whole blocks in a row, blocks shuffled: a round stopped early has complete blocks
    order = list(range(len(bases)))
    rng.shuffle(order)
    by = collections.defaultdict(list)
    for c in cells:
        by[c["block"]].append(c)
    cells = [c for i in order for c in by[f"comp|{i:02d}|0"]]

    trial_id = hashlib.sha256(("composition" + "".join(c["id"] for c in cells)).encode()).hexdigest()[:16]
    now = datetime.datetime.now()
    d = os.path.join(args.rounds, f"{now:%Y-%m-%d_%H%M%S}_{trial_id}")
    os.makedirs(d)
    json.dump({"id": trial_id, "createdAt": f"{now:%Y-%m-%d %H:%M}", "budget": len(cells), "folder": None,
               "mode": "ablation", "width": args.width, "height": args.height, "template": args.template},
              open(os.path.join(d, "round.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    json.dump({"id": trial_id, "cells": cells, "factors": [], "crosses": []},
              open(os.path.join(d, "trial.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    open(os.path.join(d, "trial.txt"), "w", encoding="utf-8").write("\n".join(c["text"] for c in cells) + "\n")
    json.dump({"screen": "composition", "trial": trial_id, "quiet": quiet, "bases": bases, "composition": KIND,
               "parts": PARTS, "out_of_frame": OUT_OF_FRAME, "pairs": todo, "wider": WIDER, "narrower": NARROWER},
              open(os.path.join(d, "design.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    fams = collections.Counter(f.split(":")[0] for _, _, f in todo)
    print(json.dumps({"dir": d, "cells": len(cells), "bases": len(bases), "composition_tags": len(COMPOSITION),
                      "part_tags": len(part_tags), "pairs": dict(fams)}, ensure_ascii=False))


# ---------------------------------------------------------------------- reading

def rows_of(d):
    out = {}
    for line in open(os.path.join(d, "auto.jsonl"), encoding="utf-8"):
        try:
            r = json.loads(line)
        except ValueError:
            continue
        out[r["id"]] = r
    return out


def broken(a, seen):
    s = lambda t: seen.get(t, 0.0) >= SEE
    if a in WIDER:
        return any(s(t) for t in WIDER[a])
    if a in NARROWER:
        return not s(a.replace(" ", "_")) and any(s(t) for t in NARROWER[a])
    return None


def signflip(d):
    d = np.asarray(d, float)
    if len(d) == 0 or not d.any():
        return 1.0
    n = len(d)
    signs = (((np.arange(2 ** n)[:, None] >> np.arange(n)) & 1) * 2 - 1 if n <= 16
             else np.random.default_rng(0).choice([-1, 1], size=(40000, n)))
    return float(np.mean(np.abs((signs * d).mean(1)) >= abs(d.mean()) - 1e-12))


def bh(items, key):
    idx = [i for i, x in enumerate(items) if x.get(f"{key}_p") is not None]
    ps = sorted((items[i][f"{key}_p"], i) for i in idx)
    m, prev = len(ps), 1.0
    for rank in range(m - 1, -1, -1):
        p, i = ps[rank]
        prev = min(prev, p * m / (rank + 1))
        items[i][f"{key}_q"] = prev


def read(args):
    d = args.round
    design = json.load(open(os.path.join(d, "design.json"), encoding="utf-8"))
    rows = rows_of(d)
    blocks = sorted({cid.split("#")[0] for cid in rows})
    prob = lambda r, t: r["seen"].get(t.replace(" ", "_"), 0.0)
    out = {"singles": {}, "directed": []}
    for t in list(design["composition"]) + sorted({x for v in design["parts"].values() for x in v}):
        v = [rows[f"{b}#{t}"] for b in blocks if f"{b}#{t}" in rows]
        if v:
            out["singles"][t] = {"blocks": len(v), "prob": float(np.mean([prob(r, t) for r in v])),
                                 "broken": sum(bool(broken(t, r["seen"])) for r in v) if t in WIDER or t in NARROWER else None,
                                 "not_solo": sum(r["solo"] < SOLO for r in v)}
    for a, b, fam in design["pairs"]:
        for x, y in ((a, b), (b, a)) if fam == "composition" else ((a, b),):
            got = [(rows[f"{blk}#{x}"], rows[f"{blk}#{a} + {b}"]) for blk in blocks
                   if f"{blk}#{x}" in rows and f"{blk}#{a} + {b}" in rows]
            if not got:
                continue
            rec = {"a": x, "beside": y, "family": fam, "blocks": len(got),
                   "prob_alone": float(np.mean([prob(s, x) for s, _ in got])),
                   "prob_with": float(np.mean([prob(p, x) for _, p in got]))}
            rec["prob_p"] = signflip([prob(p, x) - prob(s, x) for s, p in got])
            if x in WIDER or x in NARROWER:
                bb = [(bool(broken(x, s["seen"])), bool(broken(x, p["seen"]))) for s, p in got]
                rec["broken_alone"], rec["broken_with"] = sum(u for u, _ in bb), sum(v for _, v in bb)
                rec["broken_p"] = signflip([int(v) - int(u) for u, v in bb])
            ss = [(s["solo"] < SOLO, p["solo"] < SOLO) for s, p in got]
            rec["not_solo_alone"], rec["not_solo_with"] = sum(u for u, _ in ss), sum(v for _, v in ss)
            rec["not_solo_p"] = signflip([int(v) - int(u) for u, v in ss])
            if fam != "composition":
                rec["part_drawn"] = sum(prob(p, y) >= SEE for _, p in got)
            out["directed"].append(rec)
    for k in ("prob", "broken", "not_solo"):
        bh(out["directed"], k)
    target = os.path.join(d, "composition_screen.json")
    json.dump(out, open(target, "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    print(target)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--failures", required=True, help="solo/failures.json, for its quiet preset and clean scenes")
    b.add_argument("--rounds", required=True)
    b.add_argument("--template", required=True)
    b.add_argument("--bases", type=int, default=4)
    b.add_argument("--min-tags", type=int, default=6)
    b.add_argument("--width", type=int, default=1152)
    b.add_argument("--height", type=int, default=896)
    r = sub.add_parser("read")
    r.add_argument("--round", required=True)
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    {"build": build, "read": read}[args.cmd](args)


if __name__ == "__main__":
    main()
