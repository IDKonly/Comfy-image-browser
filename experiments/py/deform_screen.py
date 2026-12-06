"""What deforms a girl seen from behind: a balanced factorial screen on rear-view prompts.

The factor screen (2026-10-03) left 158 pictures that the user sorted out and the tagger called one
girl — twisted bodies, mostly. None of its factors moved them, and they gathered in prompts that
look at her from behind with something explicit in view: a block with `anus` had one in 11 of 19,
the other blocks 11%; `ass`, `from behind`, `looking back`, `all fours`, feet and pulled clothes
leaned the same way. The user asked (2026-10-04) for a round on those prompts alone.

Prompts are made the way the generator now makes them: the app's recombiner, the library's
one-girl lines with a few components swapped, every rule on (`solo` after `1girl`, a place where
there was none, the back view dropped beside what only the front shows), the recombiner's default
dislike filter, and half of them with the user's own character pinned. Those that look at her from
behind with several of the groups below in them become blocks. A block is one prompt on one seed.
Variant 0 is the prompt as made; each of the other seven takes out a balanced share of the groups,
so each group is out in exactly four of the block's eight pictures, drawn independently per group.

The tagger cannot see a deformity, so only the user's sorting reads this round: `read` takes the
folder the user sorted the failures into, and fits a conditional logit with one stratum per block —
for deformities (sorted out, one girl to the tagger), for every failure, and for the tagger's own.
"""
import argparse
import collections
import datetime
import hashlib
import json
import math
import os
import random
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from factor_screen import SOLO, clogit, lexicon, rows_of, tags_of  # noqa: E402
from library_conflicts import someone_else  # noqa: E402
from modifier_screen import EYE_COLOURS, ORPHANS  # noqa: E402

LAB = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "preference-lab", "target", "release", "preference-lab.exe")
COMPONENTS = ["clothing", "expression", "pose", "action", "accessory", "exposure", "composition", "concept"]
PRESET_P = ["1girl", "black hair", "black eyes", "empty eyes", "long hair", "blunt bangs", "glasses", "large breasts",
            "bags under eyes", "ringed eyes"]
# The recombiner panel's defaults (src/store/types.ts), so the prompts are what the panel would make.
DISLIKE_WORDS = ["inset", "program", "software", "text", "censor", "censored", "watermark", "speech bubble", "logo",
                 "web address", "username", "signature", "artist name", "character name", "copyright name",
                 "happy birthday", "greyscale", "multiple views", "reference sheet", "character sheet", "color guide",
                 "zoom layer", "pubic hair", "condom", "futa", "futanari", "fat", "makeup", "lipstick", "eyeshadow",
                 "eyeliner", "mascara", "lip gloss", "mandarin", "|", "<lora:"]
DISLIKE_TAGS = ["furry", "furry female", "furry male", "furry with furry", "furry with non-furry", "body fur", "yaoi",
                "alien", "creature", "mutation", "tentacles", "tentacle girl", "arthropod girl", "amputee",
                "quadruple amputee", "hole in chest", "hole on body", "horse penis", "dark anus", "dark labia",
                "long labia", "pee", "peeing", "peeing self", "meme", "qr code", "pixelated", "cover", "cover page",
                "doujin cover", "copyright notice", "gameplay mechanics", "twitter strip game",
                "milestone celebration", "thank you", "one-hour drawing challenge", "dated", "chibi", "chibi only",
                "alternate art style", "anime coloring", "artist self-insert", "red lips", "pink lips", "black lips",
                "aqua lips", "blue lips", "purple lips"]

# ------------------------------------------------------------------------------------- the groups

VIEW = {"from behind", "back", "back focus", "ass focus"}
GENITALS = {"anus", "spread anus", "pussy", "spread pussy", "gaping", "cervix", "anus peek", "pussy peek", "clitoris",
            "cameltoe", "pussy juice", "labia", "perineum", "anal hair"}
POSTURE = {"all fours", "bent over", "top-down bottom-up", "kneeling", "looking through own legs", "jack-o' challenge",
           "on stomach", "squatting", "leaning forward", "lying", "on side", "doggystyle"}
LEGS = {"spread legs", "legs apart", "leg up", "legs up", "knees up", "split", "standing split", "leg lift",
        "legs over head", "knees to chest", "wide spread legs"}
FEET = {"feet", "soles", "toes", "barefoot", "foot focus", "feet up", "toenails", "toe scrunch", "toenail polish"}
HANDS = re.compile(r"^(hands? on own |grabbing own |spreading own |hands? between own |fingers? in own |"
                   r"spread ass$|ass grab$|self fondle$|fingering$|masturbation$|hand on ass$|hands on ass$)")
PULLED = re.compile(r"( pull| lift| aside)$|^torn |^(panties|pants|shorts|skirt|bikini bottom|swimsuit|bra) (down|removed)$")

GROUPS = {
    "looking back": lambda t: t in ("looking back", "looking over shoulder"),
    "rear view": lambda t: t in VIEW,
    "genitals": lambda t: t in GENITALS,
    "hands on body": lambda t: bool(HANDS.match(t)),
    "posture": lambda t: t in POSTURE,
    "legs": lambda t: t in LEGS,
    "feet": lambda t: t in FEET,
    "clothes pulled": lambda t: bool(PULLED.search(t)) and t not in LEGS,
}
REAR = ("looking back", "rear view")
TRIM_COMPONENTS = {"accessory", "exposure", "expression"}
TRIM_SHARE = 0.4


def groups_in(tags):
    out = {}
    for name, hit in GROUPS.items():
        found = [t for t in tags if hit(t)]
        if found:
            out[name] = found
    return out


def trim_pool(tags, comp, grouped, pinned):
    touched = {t for ts in grouped.values() for t in ts} | set(pinned) | {"1girl", "solo"}
    return [t for t in tags if comp.get(t) in TRIM_COMPONENTS and t not in touched and "eye" not in t
            and not t.startswith("looking") and not t.endswith("background")]


def assign(factors, k, rng):
    """Variant 0 has every group in; in the other k-1 each group is out in exactly k/2 of them, drawn
    independently per group, so over the block it is out in half the pictures."""
    out = [{name: "off" for name in factors}]
    cols = {}
    for name in factors:
        slots = ["on"] * (k // 2) + ["off"] * (k - 1 - k // 2)
        rng.shuffle(slots)
        cols[name] = slots
    out += [{name: cols[name][v] for name in factors} for v in range(k - 1)]
    return out


def render(tags, levels, grouped, pool, rng):
    drop, changes = set(), []
    for name, ts in grouped.items():
        if levels.get(name) == "on":
            drop.update(ts)
            changes += [f"-{t}" for t in ts]
    if levels.get("trim") == "on":
        free = [t for t in pool if t not in drop]
        gone = rng.sample(free, max(2, round(TRIM_SHARE * len(free)))) if len(free) >= 2 else []
        drop.update(gone)
        changes += [f"-{t} (trim)" for t in gone]
    return [t for t in tags if t not in drop], changes


# -------------------------------------------------------------------------------------------- build

def corpus_file(requests, tmp):
    corpus = []
    for line in open(requests, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        tags = o["tags"]
        if "1girl" not in tags or someone_else({t.replace(" ", "_") for t in tags}):
            continue
        if not any(t.endswith(" eyes") and t.split()[-2] in EYE_COLOURS for t in tags):
            tags = [ORPHANS.get(t, t) for t in tags]
        corpus.append(", ".join(tags))
    corpus = sorted(set(corpus))
    path = os.path.join(tmp, "corpus.txt")
    open(path, "w", encoding="utf-8").write("\n".join(corpus))
    return path, len(corpus)


def pool(args, src, tmp, pinned, rng):
    prompts = []
    for g in range(args.groups):
        k = rng.choice([1, 1, 2, 2, 3])
        vary = rng.sample(COMPONENTS, k)
        if not pinned and rng.random() < args.character_share:
            vary = ["character"] + vary[: max(0, k - 1)]
        opts = {"count": args.per_group, "seed": args.seed * 1000 + g + (500 if pinned else 0), "vary": vary,
                "conflictsEnabled": True, "dedupeCorpus": True, "keepQuality": False,
                "excludeTags": DISLIKE_TAGS, "excludeContains": DISLIKE_WORDS, "excludeExceptions": [":|"]}
        if pinned:
            opts["pinnedCharacter"] = PRESET_P
        op, out = os.path.join(tmp, "opts.json"), os.path.join(tmp, "out.jsonl")
        json.dump(opts, open(op, "w", encoding="utf-8"))
        subprocess.run([args.lab, "--recombine", src, op, out], check=True, stdout=subprocess.DEVNULL)
        for line in open(out, encoding="utf-8"):
            prompts.append({"vary": vary, "pinned": pinned, "tags": tags_of(json.loads(line)["text"])})
    return prompts


def build(args):
    rng = random.Random(args.seed)
    tmp = tempfile.mkdtemp()
    src, n = corpus_file(args.requests, tmp)
    print(f"corpus {n} one-girl prompts", flush=True)
    chosen = []
    for pinned in (False, True):
        made = pool(args, src, tmp, pinned, rng)
        seen, eligible = set(), []
        for p in made:
            key = ",".join(sorted(p["tags"]))
            if key in seen or "solo" not in p["tags"]:
                continue
            seen.add(key)
            grouped = groups_in(p["tags"])
            if any(r in grouped for r in REAR) and len(grouped) >= args.min_groups:
                eligible.append({**p, "groups": grouped})
        # the richest first, at random among equals: a block is worth what its contrasts are
        rng.shuffle(eligible)
        eligible.sort(key=lambda p: -len(p["groups"]))
        take = eligible[: args.blocks // 2]
        print(f"{'preset P' if pinned else 'library characters'}: {len(made)} made, {len(eligible)} eligible, "
              f"{len(take)} taken (groups per block {sum(len(p['groups']) for p in take) / max(1, len(take)):.1f})",
              flush=True)
        chosen += take
    comp = lexicon(args.lab, {t for p in chosen for t in p["tags"]})

    cells, blocks, levels_of = [], [], {}
    for i, p in enumerate(chosen):
        blk = f"def|{i:04d}|0"
        pinned = PRESET_P if p["pinned"] else []
        pool_ = trim_pool(p["tags"], comp, p["groups"], pinned)
        factors = list(p["groups"]) + (["trim"] if len(pool_) >= 3 else [])
        seed = int(hashlib.sha256(f"deform|{blk}".encode()).hexdigest()[:12], 16)
        base = {"unit": "preset P" if p["pinned"] else "library", "block": blk, "arm": "resolved", "seed": seed}
        for v, lv in enumerate(assign(factors, args.variants, rng)):
            tags, changes = render(p["tags"], lv, p["groups"], pool_, rng)
            cid = f"{blk}#v{v}"
            cells.append({**base, "id": cid, "probe": "variant" if v else "as made", "text": ", ".join(tags),
                          "key": ",".join(sorted(set(tags))), "factors": changes})
            levels_of[cid] = lv
        blocks.append({"block": blk, "seed": seed, "pinned": p["pinned"], "vary": p["vary"], "base": ", ".join(p["tags"]),
                       "groups": p["groups"], "factors": factors, "trim_pool": pool_, "variants": args.variants})

    by = collections.defaultdict(list)
    for c in cells:
        by[c["block"]].append(c)
    order = list(by)
    rng.shuffle(order)
    cells = [c for b in order for c in by[b]]
    cover = collections.Counter(f for b in blocks for f in b["factors"])
    print(f"blocks {len(blocks)}, cells {len(cells)} (~{len(cells) * 14.2 / 3600:.1f} h at 14.2 s)")
    for f, k in cover.most_common():
        print(f"   {f:16s} in {k:3d} blocks")
    if args.dry_run:
        for b in blocks[:4]:
            print("  ", b["block"], b["base"][:240])
        return

    trial_id = hashlib.sha256(("deform" + "".join(c["id"] + c["text"] for c in cells)).encode()).hexdigest()[:16]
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
    json.dump({"screen": "deform", "trial": trial_id, "blocks": blocks, "levels": levels_of},
              open(os.path.join(d, "design.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    for name in ("template_api.json", "template_ui.json", "template_source.txt"):
        with open(os.path.join(args.template_round, name), "rb") as f_in, open(os.path.join(d, name), "wb") as f_out:
            f_out.write(f_in.read())
    print(json.dumps({"dir": d, "blocks": len(blocks), "cells": len(cells)}, ensure_ascii=False))


# --------------------------------------------------------------------------------------------- read

def read(args):
    global np
    import numpy as np
    import factor_screen
    factor_screen.np = np
    d = args.round
    design = json.load(open(os.path.join(d, "design.json"), encoding="utf-8"))
    rows = rows_of(d)
    keep = set(os.listdir(args.keep)) if args.keep and os.path.isdir(args.keep) else set()
    file_of = lambda r: os.path.basename(r["file"].replace("\\", "/"))
    names = list(GROUPS) + ["trim"]
    inter = [("-looking back x -rear view", "looking back", "rear view")]

    def fit(title, label):
        strata, contrast = [], collections.defaultdict(lambda: [0, 0, 0, 0])
        cols = names + [n for n, _, _ in inter]
        for B in design["blocks"]:
            X, y = [], []
            for v in range(B["variants"]):
                cid = f"{B['block']}#v{v}"
                r = rows.get(cid)
                if r is None:
                    continue
                out = label(r)
                if out is None:
                    continue
                L = design["levels"][cid]
                row = [float(L.get(n) == "on") for n in names]
                row += [float(L.get(a) == "on" and L.get(b) == "on") for _, a, b in inter]
                X.append(row)
                y.append(float(out))
            if len(y) < 2:
                continue
            X, y = np.array(X), np.array(y)
            strata.append((X, y))
            for j in range(X.shape[1]):
                if 0 < X[:, j].sum() < len(y):
                    on, off = X[:, j] > 0, X[:, j] == 0
                    c = contrast[j]
                    c[0] += y[on].sum()
                    c[1] += on.sum()
                    c[2] += y[off].sum()
                    c[3] += off.sum()
        kept = [j for j in range(len(cols)) if contrast[j][1] >= 8 and contrast[j][3] >= 8]
        strata = [(X[:, kept], y) for X, y in strata]
        beta, se, used = clogit(strata, len(kept))
        n_pics = sum(len(y) for _, y in strata)
        print(f"\n{title}: {len(strata)} blocks ({used} with both outcomes), {n_pics} pictures, "
              f"{int(sum(y.sum() for _, y in strata))} failed")
        print(f"   {'group taken out':30s} {'pictures':>8s} {'fail out':>9s} {'fail in':>8s}   OR [95% CI]          p")
        res = {}
        for k, j in enumerate(kept):
            c = contrast[j]
            o, lo, hi = (math.exp(beta[k] + z * se[k]) for z in (0, -1.96, 1.96))
            p = math.erfc(abs(beta[k] / se[k]) / math.sqrt(2))
            print(f"   {cols[j]:30s} {c[1]:8d} {c[0] / c[1]:9.0%} {c[2] / c[3]:8.0%}   {o:5.2f} [{lo:5.2f}, {hi:6.2f}]  "
                  f"{p:.3g}{' *' if p < 0.05 else ''}")
            res[cols[j]] = {"or": o, "ci": [lo, hi], "p": p, "out": [int(c[0]), int(c[1])], "in": [int(c[2]), int(c[3])]}
        return res

    done = [r for cid, r in rows.items()]
    user = sum(file_of(r) in keep for r in done)
    tagger = sum(r["solo"] < SOLO for r in done)
    deformed = sum(file_of(r) in keep and r["solo"] >= SOLO for r in done)
    print(f"pictures {len(done)}; sorted out {user} (deformed {deformed}), tagger not solo {tagger}")
    as_made = [r for cid, r in rows.items() if cid.endswith("#v0")]
    if as_made:
        print(f"as made (variant 0): {len(as_made)}, deformed {sum(file_of(r) in keep and r['solo'] >= SOLO for r in as_made)}, "
              f"sorted out {sum(file_of(r) in keep for r in as_made)}")
    res = {"deformed": fit("DEFORMED — sorted out by the user, one girl to the tagger (OR < 1: taking the group out cures)",
                           lambda r: (file_of(r) in keep) if r["solo"] >= SOLO else None),
           "user": fit("EVERY FAILURE THE USER SORTED OUT", lambda r: file_of(r) in keep),
           "tagger": fit("THE TAGGER — not one girl", lambda r: r["solo"] < SOLO)}
    json.dump(res, open(os.path.join(d, "deform_screen.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--requests", required=True, help="the library's prompts (preference-lab/solo/requests.jsonl)")
    b.add_argument("--rounds", required=True)
    b.add_argument("--template-round", required=True, help="a round whose workflow and size to reuse")
    b.add_argument("--lab", default=LAB)
    b.add_argument("--groups", type=int, default=40, help="recombiner runs per arm, each with its own components")
    b.add_argument("--per-group", type=int, default=150)
    b.add_argument("--character-share", type=float, default=1 / 3)
    b.add_argument("--blocks", type=int, default=120, help="half library characters, half the user's preset")
    b.add_argument("--min-groups", type=int, default=3)
    b.add_argument("--variants", type=int, default=8)
    b.add_argument("--seed", type=int, default=20261004)
    b.add_argument("--dry-run", action="store_true")
    r = sub.add_parser("read")
    r.add_argument("--round", required=True)
    r.add_argument("--keep", required=True, help="the folder the user sorted this round's failures into")
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    {"build": build, "read": read}[args.cmd](args)


if __name__ == "__main__":
    main()
