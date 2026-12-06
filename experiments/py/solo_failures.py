"""Why a prompt for one girl alone comes out as something else: the cases, and their suspects.

Stage 1 settled a thing about the cast failures: they belong to the scene, not to the tags put
into it. Of 754 blocks rendered four ways, 528 kept one girl in all four pictures and 140 lost
her in all four, whatever was added. So the place to look is the prompts themselves.

A prompt here is two things: a character — a preset's hair, eyes, build, name, and whatever it
always wears — and the scene around it. They are read apart, because they fail apart: one preset
can split in any scene, and one scene can split any girl. The character is the lexicon's
character block, widened by what the preset carries into nearly every prompt: `glasses` is an
accessory to the lexicon but part of the face for a preset that never goes without it, and left
in the scene it would pull every scene of that girl into one cluster.

1. Collect every picture whose prompt asks for one girl and nobody else, with the tagger's
   verdict and, where it failed, how — a turnaround sheet, a second girl, a man nobody asked
   for, comic panels — read off the tagger's other tags.
2. Character cases: presets whose pictures fail far more often than the library's rate.
3. Scene cases: the failing prompts' scenes, clustered on what they ask for (tf-idf over tags,
   reduced, HDBSCAN).
4. Narrowing, per scene case: the tags most of its members share (its intersection), kept only
   where they raise the failure rate within the same character — a Mantel–Haenszel odds ratio
   over presets, so a scene tag is not blamed for the girl it is usually drawn with. Tags that
   always travel together cannot be told apart by looking, and are reported as one group for
   the screen to split.
5. The blocks stage 1 rendered with every arm failing are attached to the cases they fall in:
   those are the failures already reproduced with the screen's own workflow.

Observational, like stage 0: this picks suspects; the screen (`solo_screen.py`) convicts them.
"""
import argparse
import collections
import glob
import json
import math
import os
import sqlite3
import sys

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from library_conflicts import someone_else  # noqa: E402

SOLO = 0.5
MODES = [
    ("multiple views", ["multiple_views", "reference_sheet", "character_sheet", "turnaround", "expressions",
                        "variations", "character_profile", "multiple_persona"]),
    ("panels", ["comic", "multiple_panels", "4koma", "split_screen", "collage", "inset"]),
    ("another girl", ["2girls", "3girls", "4girls", "multiple_girls", "5girls", "6+girls", "yuri"]),
    ("a man", ["1boy", "multiple_boys", "2boys", "hetero", "penis", "faceless_male", "male_focus"]),
    ("chibi", ["chibi", "chibi_inset"]),
]
GENERIC = {"1girl", "solo"}
MIN_CLUSTER = 10
MIN_PRESET = 30         # pictures behind a preset before its rate is read
SUSPECT_OR = 1.5        # a scene tag must raise the odds of failing this much, within presets
ALIAS = 0.9             # two tags present together in this share of the rarer's prompts are one group
WORN = 0.8              # a tag in this share of a preset's prompts belongs to the preset, not the scene
FAMILY = 0.6            # presets sharing this much (Jaccard) are variants of one character
TEMPLATE = "anima_aestheticV10b"   # the checkpoint the lab's screen renders with


def failure_mode(seen, index):
    for mode, tags in MODES:
        if any(seen.get(index.get(t, "-"), 0.0) >= 0.35 for t in tags):
            return mode
    return "unclear"


def binom_upper_p(k, n, p):
    """P(X >= k) for X ~ Binomial(n, p), by the normal approximation with continuity."""
    if n == 0:
        return 1.0
    mu, sd = n * p, math.sqrt(n * p * (1 - p))
    if sd == 0:
        return 0.0 if k > mu else 1.0
    z = (k - 0.5 - mu) / sd
    return 0.5 * math.erfc(z / math.sqrt(2))


def mh_odds(pictures, tag):
    """Mantel–Haenszel odds ratio of failing with `tag` in the scene against without, pooled over
    character presets. Returns (odds ratio, failing pictures with the tag)."""
    strata = collections.defaultdict(lambda: [0, 0, 0, 0])   # a fail&t, b ok&t, c fail&~t, d ok&~t
    for p in pictures:
        s = strata[p["preset"]]
        has = tag in p["scene"]
        s[(0 if p["failed"] else 1) + (0 if has else 2)] += 1
    num = den = 0.0
    with_tag = 0
    for a, b, c, d in strata.values():
        n = a + b + c + d
        if (a + b) == 0 or (c + d) == 0:
            continue
        num += a * d / n
        den += b * c / n
        with_tag += a
    if den == 0:
        return (float("inf") if num > 0 else 1.0), with_tag
    return num / den, with_tag


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--requests", required=True)
    ap.add_argument("--tagged", required=True)
    ap.add_argument("--rounds", default="", help="stage 1 rounds, for the failures already reproduced")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")

    db = sqlite3.connect(f"file:{args.tagged}?mode=ro", uri=True)
    vocab = [n for (n,) in db.execute("SELECT name FROM vocab ORDER BY idx")]
    index = {n: str(i) for i, n in enumerate(vocab)}

    asked = {}
    for line in open(args.requests, encoding="utf-8"):
        o = json.loads(line)
        # The screen's own renders had tags put in and taken out on purpose; they would read as
        # presets nobody wrote. They come back below, as the failures they reproduced.
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        tags = set(o["tags"])
        if "1girl" not in tags or someone_else({t.replace(" ", "_") for t in tags}):
            continue
        character = frozenset(o["character"]) & tags
        asked[o["file"]] = {
            "preset": ",".join(sorted(character)),
            "scene": frozenset(tags - character - GENERIC),
            "setup": f"{o['model']} | {','.join(sorted(o['loras']))}",
        }

    # What each preset wears everywhere: taken out of its scenes and counted as the character.
    per_preset = collections.defaultdict(list)
    for a in asked.values():
        per_preset[a["preset"]].append(a["scene"])
    worn = {}
    for key, scenes in per_preset.items():
        distinct = set(scenes)
        if not key or len(distinct) < 20:
            continue
        count = collections.Counter(t for sc in distinct for t in sc)
        worn[key] = {t for t, k in count.items() if k >= WORN * len(distinct)}
    for a in asked.values():
        extra = worn.get(a["preset"], set())
        if extra:
            a["scene"] = frozenset(a["scene"] - extra)
            a["worn"] = sorted(extra)

    # ------------------------------------------------------------ 1. collect
    pictures = []
    for path, probs in db.execute("SELECT path, probs FROM tagged"):
        a = asked.get(path)
        if a is None:
            continue
        seen = json.loads(probs)
        failed = seen.get(index["solo"], 0.0) < SOLO
        pictures.append({**a, "file": path, "failed": failed, "worn": a.get("worn", []),
                         "mode": failure_mode(seen, index) if failed else ""})
    n_pics = len(pictures)
    n_fail = sum(p["failed"] for p in pictures)
    base = n_fail / n_pics
    modes = collections.Counter(p["mode"] for p in pictures if p["failed"])
    print(f"{n_pics} pictures asking for one girl alone; {n_fail} failed ({base:.1%}); modes {modes.most_common()}", flush=True)

    # ------------------------------------------------------------ 2. character cases
    by_preset = collections.defaultdict(list)
    for p in pictures:
        by_preset[p["preset"]].append(p)
    presets = []
    for key, ps in by_preset.items():
        n, f = len(ps), sum(p["failed"] for p in ps)
        if n < MIN_PRESET:
            continue
        pv = binom_upper_p(f, n, base)
        presets.append({"preset": key.split(",") if key else [], "pictures": n, "failed": f,
                        "rate": round(f / n, 3), "p": pv,
                        "modes": collections.Counter(p["mode"] for p in ps if p["failed"]).most_common(3),
                        "setups": collections.Counter(p["setup"] for p in ps).most_common(2)})
    m = len(presets)
    presets.sort(key=lambda x: x["p"])
    for i, x in enumerate(presets):
        x["q"] = min(1.0, x["p"] * m / (i + 1))
    for i in range(len(presets) - 2, -1, -1):
        presets[i]["q"] = min(presets[i]["q"], presets[i + 1]["q"])
    character_cases = [x for x in presets if x["q"] < 0.01 and x["rate"] >= 2 * base]
    character_cases.sort(key=lambda x: -x["failed"])
    # Variants of one preset — the same girl with `red eyes` or a `mole` added — are one case.
    families = []
    for x in character_cases:
        tags = set(x["preset"])
        for fam in families:
            core = fam["core"]
            if len(tags & core) >= FAMILY * len(tags | core):
                fam["variants"].append(x)
                fam["core"] = core & tags
                break
        else:
            families.append({"core": set(tags), "variants": [x]})
    # A family whose core sits inside another's is the same girl read from a smaller variant.
    merged = True
    while merged:
        merged = False
        for i in range(len(families)):
            for j in range(len(families)):
                if i != j and families[i]["core"] <= families[j]["core"] | families[i]["core"] and (
                        families[i]["core"] <= families[j]["core"] or families[j]["core"] <= families[i]["core"]):
                    small, big = (i, j) if len(families[i]["core"]) <= len(families[j]["core"]) else (j, i)
                    families[small]["variants"] += families[big]["variants"]
                    families.pop(big)
                    merged = True
                    break
            if merged:
                break
    for fam in families:
        fam["pictures"] = sum(v["pictures"] for v in fam["variants"])
        fam["failed"] = sum(v["failed"] for v in fam["variants"])
        # What the variants add to the shared core, with each variant's own rate: the first
        # narrowing of a character case.
        fam["extras"] = [{"adds": sorted(set(v["preset"]) - fam["core"]), "rate": v["rate"],
                          "pictures": v["pictures"]} for v in fam["variants"]]
        fam["core"] = sorted(fam["core"])
        fam["worn"] = sorted(set().union(*(worn.get(",".join(v["preset"]), set()) for v in fam["variants"])))
        # The same core anywhere in the library, including presets too small to read alone.
        core = set(fam["core"])
        inside = [p for p in pictures if core <= set(p["preset"].split(","))]
        fam["core_pictures"] = len(inside)
        fam["core_rate"] = round(sum(p["failed"] for p in inside) / max(len(inside), 1), 3)
    families.sort(key=lambda f: -f["failed"])
    # The scenes each family failed in, the screen's workflow first: a failure from another
    # checkpoint may not come back on this one.
    for fam in families:
        # Each variant as it was written — its own tags and what it always wears — with the
        # scenes it failed in. A family's variants are not merged into one preset: nobody wrote
        # `black eyes` and `red eyes` and `heart-shaped pupils` into one girl.
        for v in fam["variants"]:
            key = ",".join(v["preset"])
            v["worn"] = sorted(worn.get(key, set()))
            failed_scenes = collections.Counter()
            for p in pictures:
                if p["failed"] and p["preset"] == key and p["scene"]:
                    failed_scenes[(TEMPLATE in p["setup"], p["scene"])] += 1
            ranked = sorted(failed_scenes.items(), key=lambda kv: (not kv[0][0], -kv[1]))
            v["failing_scenes"] = [sorted(sc) for (_, sc), _ in ranked[:40]]
        fam["variants"].sort(key=lambda v: -v["failed"])
    print(f"{len(character_cases)} failing presets in {len(families)} character families", flush=True)

    # A quiet girl for the scene screen: a preset drawn often and seldom split.
    # Unnamed: a name carries its own look past the prompt, and would hold a scene's effect down.
    quiet = [x for x in presets if x["pictures"] >= 200 and x["rate"] <= 0.5 * base and x["preset"]
             and not any("(" in t for t in x["preset"])]
    quiet.sort(key=lambda x: (x["rate"], -x["pictures"]))
    quiet_preset = None
    if quiet:
        key = ",".join(quiet[0]["preset"])
        quiet_preset = quiet[0]["preset"] + sorted(worn.get(key, set()))
        print(f"quiet preset: {quiet_preset} ({quiet[0]['rate']:.1%} of {quiet[0]['pictures']})", flush=True)
    print(f"{len(presets)} presets with {MIN_PRESET}+ pictures; {len(character_cases)} fail at 2x the base rate or more", flush=True)

    # ------------------------------------------------------------ 3. scene cases
    scene_rec = {}
    for p in pictures:
        r = scene_rec.setdefault(p["scene"], {"pictures": 0, "failed": 0, "modes": collections.Counter(),
                                              "presets": collections.Counter(), "example": None})
        r["pictures"] += 1
        r["presets"][p["preset"]] += 1
        if p["failed"]:
            r["failed"] += 1
            r["modes"][p["mode"]] += 1
            r["example"] = r["example"] or p["file"]
    failing = [s for s, r in scene_rec.items() if r["failed"] and s]
    all_scenes = list(scene_rec)
    vocab_tags = sorted({t for s in all_scenes for t in s})
    col = {t: i for i, t in enumerate(vocab_tags)}
    df = collections.Counter(t for s in all_scenes for t in s)
    idf = np.array([math.log(len(all_scenes) / (1 + df[t])) for t in vocab_tags])
    import scipy.sparse as sp
    from sklearn.cluster import HDBSCAN
    from sklearn.decomposition import TruncatedSVD
    from sklearn.preprocessing import normalize
    rows, cols = [], []
    for r, s in enumerate(failing):
        for t in s:
            rows.append(r)
            cols.append(col[t])
    X = sp.csr_matrix((idf[cols], (rows, cols)), shape=(len(failing), len(vocab_tags)))
    Z = normalize(TruncatedSVD(n_components=40, random_state=0).fit_transform(normalize(X)))
    labels = HDBSCAN(min_cluster_size=MIN_CLUSTER, min_samples=3).fit_predict(Z)
    n_clusters = int(labels.max() + 1)
    print(f"{len(failing)} failing scenes -> {n_clusters} scene cases, {int((labels < 0).sum())} left over", flush=True)

    # ------------------------------------------------------------ 4. narrow each scene case
    tag_prompts = collections.defaultdict(int)
    pair_prompts = collections.Counter()
    for s in all_scenes:
        for t in s:
            tag_prompts[t] += 1
    odds_cache = {}

    def odds(tag):
        if tag not in odds_cache:
            odds_cache[tag] = mh_odds(pictures, tag)
        return odds_cache[tag]

    scene_cases = []
    for c in range(n_clusters):
        members = [failing[i] for i in np.where(labels == c)[0]]
        count = collections.Counter(t for s in members for t in s)
        core = [t for t, k in count.most_common() if k >= 0.5 * len(members)]
        scored = []
        for t in core:
            orr, with_tag = odds(t)
            scored.append({"tag": t, "share": round(count[t] / len(members), 2),
                           "odds": round(orr, 2) if orr != float("inf") else 99.0, "failed_with": with_tag})
        suspects = [x for x in scored if x["odds"] >= SUSPECT_OR and x["failed_with"] >= 5]
        # Tags that always travel together are one suspect as far as looking can tell.
        groups = []
        for x in suspects:
            t = x["tag"]
            placed = False
            for g in groups:
                u = g[0]
                both = sum(1 for s in all_scenes if t in s and u in s)
                if both >= ALIAS * min(tag_prompts[t], tag_prompts[u]):
                    g.append(t)
                    placed = True
                    break
            if not placed:
                groups.append([t])
        ms = collections.Counter()
        presets_here = collections.Counter()
        for s in members:
            ms.update(scene_rec[s]["modes"])
            presets_here.update(scene_rec[s]["presets"])
        pics = sum(scene_rec[s]["pictures"] for s in members)
        fails = sum(scene_rec[s]["failed"] for s in members)
        scene_cases.append({
            "id": c, "prompts": len(members), "pictures": pics, "failed": fails,
            "modes": ms.most_common(3),
            "presets": [(k.split(",")[:4] if k else [], v) for k, v in presets_here.most_common(3)],
            "core": scored, "suspects": suspects, "groups": groups,
            "members": [sorted(s) for s in sorted(members, key=lambda s: -scene_rec[s]["failed"])],
            "examples": [scene_rec[s]["example"] for s in sorted(members, key=lambda s: -scene_rec[s]["failed"])[:6]],
        })
    scene_cases.sort(key=lambda x: -x["failed"])

    # ------------------------------------------------------------ 5. what stage 1 reproduced
    reproduced = []
    if args.rounds:
        for d in sorted(glob.glob(os.path.join(args.rounds, "*"))):
            if not os.path.exists(os.path.join(d, "candidates.json")) or not os.path.exists(os.path.join(d, "auto.jsonl")):
                continue
            trial = json.load(open(os.path.join(d, "trial.json"), encoding="utf-8"))
            rows_ = {json.loads(l)["id"]: json.loads(l) for l in open(os.path.join(d, "auto.jsonl"), encoding="utf-8")}
            blocks = collections.defaultdict(dict)
            for cell in trial["cells"]:
                r = rows_.get(cell["id"])
                if r:
                    blocks[cell["block"]][cell["arm"]] = (r["solo"], cell)
            for b, arms in blocks.items():
                if len(arms) == 4 and all(s < SOLO for s, _ in arms.values()):
                    base_cell = arms["neither"][1]
                    reproduced.append({"round": os.path.basename(d), "block": b, "text": base_cell["text"],
                                       "tags": sorted(set(base_cell["key"].split(",")))})
    for case in scene_cases:
        sus = {t for g in case["groups"] for t in g}
        case["reproduced"] = [r["block"] for r in reproduced if sus and sus <= set(r["tags"])]
    for fam in families:
        tags = set(fam["core"])
        fam["reproduced"] = [r["block"] for r in reproduced if tags and tags <= set(r["tags"])]

    out = {
        "pictures": n_pics, "failed": n_fail, "base_rate": round(base, 4), "modes": modes.most_common(),
        "character_families": families, "presets_read": len(presets), "worn": {k: sorted(v) for k, v in worn.items()},
        "scene_cases": scene_cases,
        "quiet_preset": quiet_preset,
        # Scenes that never split in two or more renders on the screen's workflow.
        "clean_scenes": [sorted(sc) for sc, r in scene_rec.items()
                         if sc and r["failed"] == 0 and r["pictures"] >= 2][:3000],
        "left_over": [sorted(failing[i]) for i in np.where(labels < 0)[0]],
        "reproduced": reproduced,
    }
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(out, f, ensure_ascii=False, indent=1)
    print(f"character families {len(families)}, scene cases {n_clusters}, reproduced blocks {len(reproduced)}")


if __name__ == "__main__":
    main()
