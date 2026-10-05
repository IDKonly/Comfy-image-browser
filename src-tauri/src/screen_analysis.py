"""Stage 1 of the conflict screen, read as an experiment: effects, tests, and causes.

Every stage 1 round renders each candidate pair (A, B) on a few base scenes, four times per
scene — neither tag, A only, B only, both — from one seed. Within a block the pictures differ by
the tags and nothing else, so a difference between two arms of a block *is* the tags' doing: the
design identifies causal effects directly, with no model of the library behind it.

What is estimated, per pair, over every complete block of every round that asked it:

- suppression of B by A: how much less B comes out when A is added to a prompt that asks for B
  (the tagger's probability for B in the "B only" picture minus in the "both" picture);
- the same the other way, A by B;
- cast: whether the pair splits the girl in two more than the two tags do apart — the
  interaction contrast both − A − B + neither on "not one girl alone";
- leakage: a hair or eye colour nobody asked for, the same interaction contrast.

A pair with enough blocks behind it gets a paired randomisation test over blocks, all
such tests corrected together (Benjamini–Hochberg). A pair only screened — three blocks — cannot
be tested that way at all, so it is ranked by the size of its effect and how many of its blocks
agree, which is what decides whether the next batch gives it more. Then, for what survives, the
causal reading:

- direction — does A take B out, B take A out, or both;
- what the picture did instead — the tags that appear or vanish between the arm where the
  victim survived and the arm where it did not, paired within block; this is the mechanism
  as the tagger can see it (`closed eyes` gone, `heart-shaped pupils` and `looking at viewer`
  in its place: the eyes were opened to show the pupils);
- the kind of cause — framing (A moves the camera so B is out of frame or too small),
  one region asked two things, a contradiction in the words themselves, a tagging convention
  (the tagger names the specific thing and drops the general one: `high heels`, not `shoes`),
  or the girl drawn twice;
- a contact sheet per pair — the four arms of each block side by side — to check by eye.

Round 1 kept character names in its scenes, and a name carries its own eyes and hair past
anything the prompt says; its blocks are left out of any pair that touches appearance.
"""
import argparse
import collections
import glob
import json
import math
import os
import random
import sqlite3
import sys

import numpy as np

SEEN = 0.5296
SOLO = 0.5
Q = 0.05
# A pair is tested once it has this many complete blocks behind it. Fewer, and a signed-rank
# test cannot reach significance however large the effect — three blocks never go below 0.25 —
# so those pairs are ranked by size and agreement instead, to choose what the next batch deepens.
TESTED = 8
SPOT = 0.3            # a screened pair's mean effect, on the tagger's probability scale
AGREE = 2 / 3         # and the share of its blocks that moved the same way by at least 0.2
ARMS = ["neither", "onlya", "onlyb", "both"]
# The first batch's scenes still named their character. See the module note.
NAMED_ROUNDS = {"73dfe91ee6b808da"}
APPEARANCE = ("eyes", "hair", "pupils", "eyebrows", "eyelashes", "skin")
COLOURS = {"aqua", "black", "blonde", "blue", "brown", "green", "grey", "orange", "pink", "purple",
           "red", "silver", "white", "yellow"}

FRAMING = {"from behind", "full body", "upper body", "cowboy shot", "close-up", "portrait",
           "from side", "from above", "from below", "pov", "lower body", "feet out of frame",
           "head out of frame", "wide shot", "dutch angle", "profile", "back", "facing away"}
EXPOSURE = {"nude", "completely nude", "topless", "bottomless", "nipples", "naked", "pussy",
            "breasts out", "no bra", "no panties", "areolae", "naked towel"}
REGION_WORDS = {
    "eyes": ["eyes", "pupils", "wink", "eyelashes", "glasses", "eyewear"],
    "mouth": ["mouth", "lips", "tongue", "smile", "grin", "teeth", "fang", "smirk"],
    "chest": ["breasts", "cleavage", "nipples", "chest"],
    "feet": ["shoes", "heels", "boots", "socks", "barefoot", "sandals", "feet"],
    "hair": ["hair", "bangs", "ponytail", "twintails", "braid"],
    "torso": ["shirt", "sweater", "dress", "jacket", "vest", "top", "blouse", "coat", "hoodie",
              "stomach", "navel", "midriff", "sleeves", "shoulders", "collarbone"],
    "legs": ["legs", "thighs", "thighhighs", "pantyhose", "skirt", "shorts", "kneeling",
             "spread legs", "standing", "sitting"],
    "background": ["background", "indoors", "outdoors", "sky", "day", "night"],
}


# One-piece clothes take both garment slots, which is why `dress` and `skirt` fight.
SPANS = {"dress": {"torso", "legs"}, "leotard": {"torso", "legs"}, "swimsuit": {"torso", "legs"},
         "bodysuit": {"torso", "legs"}, "jumpsuit": {"torso", "legs"}, "kimono": {"torso", "legs"}}
# General names and the specific things the tagger prefers to call them by. Only where the
# specific thing *is* the general one — high heels are shoes. Sunglasses are not a way of
# writing glasses: asked for both, the renders swapped the clear pair for the dark one.
GENERAL = {
    "shoes": ["high heels", "boots", "sandals", "loafers", "sneakers", "slippers", "pumps", "mary janes"],
    "underwear": ["panties", "bra", "lingerie"],
    "hat": ["cap", "beret", "witch hat", "sun hat"],
}
GARMENTS = ["shirt", "sweater", "dress", "jacket", "vest", "blouse", "coat", "hoodie", "skirt",
            "shorts", "pants", "underwear", "panties", "bra", "cleavage", "leotard", "swimsuit"]


def regions(tag):
    out = set()
    for name, words in REGION_WORDS.items():
        if any(w in tag for w in words):
            out.add(name)
    for word, span in SPANS.items():
        if word in tag:
            out |= span
    return out


def region(tag):
    found = regions(tag)
    return sorted(found)[0] if found else ""


def names_the_same_thing(specific, general):
    """Whether `general` is just a wider name for what `specific` already says: `collar` for
    `white collar`, `teeth` for `upper teeth only`, `shoes` for `high heels`."""
    # `no panties` says the opposite of `underwear`, not a narrower thing.
    if specific.startswith("no ") or "without" in specific:
        return False
    words = specific.split()
    if general != specific and general in (" ".join(words[i:j]) for i in range(len(words)) for j in range(i + 1, len(words) + 1)):
        return True
    return any(general == g and any(x in specific for x in kinds) for g, kinds in GENERAL.items())


def appearance(tag):
    return any(w in tag for w in APPEARANCE)


def key(tag):
    return tag.replace(" ", "_")


def bh(p):
    p = np.asarray(p, dtype=float)
    if len(p) == 0:
        return p
    order = np.argsort(p)
    q = p[order] * len(p) / np.arange(1, len(p) + 1)
    q = np.minimum.accumulate(q[::-1])[::-1]
    out = np.empty(len(p))
    out[order] = np.minimum(q, 1.0)
    return out


def paired(diffs):
    """Mean of paired differences, its 95% bootstrap interval, and a two-sided p from the
    randomisation itself.

    Within a block, which arm got the tag is the only thing that differs; under "the tag does
    nothing", each block's difference is as likely to have come out with the other sign. So the
    p is the share of sign assignments whose mean is at least as far from zero as the one
    observed — every assignment when there are few enough blocks, a large sample otherwise.
    A signed-rank test asks a subtler question and loses its power when most blocks show no
    difference at all and a few show a large one, which is exactly how a conflict looks.
    """
    d = np.asarray(diffs, dtype=float)
    if len(d) == 0:
        return 0.0, (0.0, 0.0), 1.0
    mean = float(d.mean())
    rng = np.random.default_rng(20260924)
    boots = rng.choice(d, size=(4000, len(d)), replace=True).mean(axis=1)
    lo, hi = np.percentile(boots, [2.5, 97.5])
    if np.all(np.abs(d) < 1e-9):
        return mean, (float(lo), float(hi)), 1.0
    n = len(d)
    if n <= 16:
        signs = ((np.arange(2 ** n)[:, None] >> np.arange(n)) & 1) * 2 - 1
    else:
        signs = rng.choice([-1, 1], size=(40000, n))
    means = (signs * d).mean(axis=1)
    p = float(np.mean(np.abs(means) >= abs(mean) - 1e-12))
    return mean, (float(lo), float(hi)), p


def leaked(requested, seen):
    asked = {}
    for t in requested:
        parts = t.split(" ")
        if len(parts) == 2 and parts[0] in COLOURS and parts[1] in ("hair", "eyes"):
            asked.setdefault(parts[1], set()).add(parts[0])
    if any(("multicolored" in t or "two-tone" in t or "gradient" in t or "heterochromia" in t)
           for t in requested):
        return 0.0
    for tag, p in seen.items():
        if p < SEEN:
            continue
        parts = tag.split("_")
        if len(parts) == 2 and parts[0] in COLOURS and parts[1] in asked and parts[0] not in asked[parts[1]]:
            return 1.0
    return 0.0


def load(rounds_dir):
    """Every rendered cell of every stage 1 round, grouped into complete blocks per pair."""
    pairs = collections.defaultdict(list)      # (a, b) -> [block]
    meta = {}
    for d in sorted(glob.glob(os.path.join(rounds_dir, "*"))):
        cand_path = os.path.join(d, "candidates.json")
        if not os.path.exists(cand_path) or not os.path.exists(os.path.join(d, "auto.jsonl")):
            continue
        round_id = os.path.basename(d).rsplit("_", 1)[-1]
        candidates = json.load(open(cand_path, encoding="utf-8"))
        trial = json.load(open(os.path.join(d, "trial.json"), encoding="utf-8"))
        cells = {c["id"]: c for c in trial["cells"]}
        rows = {}
        for line in open(os.path.join(d, "auto.jsonl"), encoding="utf-8"):
            try:
                r = json.loads(line)
            except ValueError:
                continue
            rows[r["id"]] = r
        blocks = collections.defaultdict(dict)
        for cid, cell in cells.items():
            r = rows.get(cid)
            if r is None or "seen" not in r:
                continue
            if any(f in (r.get("lost") or []) for f in cell.get("factors", [])):
                continue
            blocks[cell["block"]][cell["arm"]] = {
                "id": cid, "file": r["file"], "solo": r["solo"], "seen": r["seen"],
                "requested": set(cell["key"].split(",")),
            }
        for c in candidates:
            a, b = c["a"], c["b"]
            touches_appearance = appearance(a) or appearance(b)
            if round_id in NAMED_ROUNDS and touches_appearance:
                continue
            prefix = f"{a}|{b}|"
            for block, arms in blocks.items():
                if block.startswith(prefix) and all(x in arms for x in ARMS):
                    pairs[(a, b)].append({"round": round_id, "block": block, **arms})
            meta.setdefault((a, b), {"kind": c["kind"], "notes": []})
            if c.get("note"):
                meta[(a, b)]["notes"].append(c["note"])
    return pairs, meta


def prob(arm, tag):
    return float(arm["seen"].get(key(tag), 0.0))


def not_solo(arm):
    return 1.0 - float(arm["solo"])


def instead(blocks, survived, lost, victim, pair_tags, top=6):
    """What the picture did instead: tags whose probability moved the same way between the arm
    where the victim survived and the arm where it did not, paired within block."""
    tags = set()
    for bl in blocks:
        tags |= set(bl[survived]["seen"]) | set(bl[lost]["seen"])
    moved = []
    for t in tags:
        name = t.replace("_", " ")
        if name in pair_tags or name == victim:
            continue
        diffs = [bl[lost]["seen"].get(t, 0.0) - bl[survived]["seen"].get(t, 0.0) for bl in blocks]
        mean = float(np.mean(diffs))
        if abs(mean) < 0.15:
            continue
        agree = sum(1 for x in diffs if np.sign(x) == np.sign(mean) and abs(x) > 0.1)
        if agree < max(2, math.ceil(0.6 * len(blocks))):
            continue
        moved.append((name, round(mean, 3), agree))
    moved.sort(key=lambda m: -abs(m[1]))
    return {"gained": [m for m in moved if m[1] > 0][:top], "lost": [m for m in moved if m[1] < 0][:top]}


def co_tagged(tagged_db, pairs_to_check):
    """In the whole tagged library: of the pictures the tagger calls A, how many it also calls B,
    against how often it calls B at all. A tagger that almost never writes both — while the
    library is full of prompts that asked for both — names one and drops the other."""
    if not tagged_db or not os.path.exists(tagged_db) or not pairs_to_check:
        return {}
    db = sqlite3.connect(f"file:{tagged_db}?mode=ro", uri=True)
    names = [n for (n,) in db.execute("SELECT name FROM vocab ORDER BY idx")]
    index = {n: str(i) for i, n in enumerate(names)}
    wanted = {key(t) for pair in pairs_to_check for t in pair if key(t) in index}
    count = collections.Counter()
    both = collections.Counter()
    total = 0
    for (probs,) in db.execute("SELECT probs FROM tagged"):
        p = json.loads(probs)
        total += 1
        on = {t for t in wanted if p.get(index[t], 0.0) >= SEEN}
        for t in on:
            count[t] += 1
        for a, b in pairs_to_check:
            if key(a) in on and key(b) in on:
                both[(a, b)] += 1
    out = {}
    for a, b in pairs_to_check:
        ca, cb = count[key(a)], count[key(b)]
        if ca == 0 or total == 0:
            continue
        out[(a, b)] = {"a": ca, "b": cb, "both": both[(a, b)],
                       "b_given_a": both[(a, b)] / ca, "b_rate": cb / total}
    return out


def mechanism(a, b, kind_of_effect, instead_b, cotag):
    """The kind of cause the evidence points at, in order of how directly the evidence shows it.

    What the picture did instead comes first: when other things vanish with B — the feet with
    `barefoot`, the rating moving from `sensitive` to `questionable` with `cleavage` — the picture
    changed, whatever the tagger's habits. Only a victim that went missing while nothing else
    moved is put down to how the tagger names things.
    """
    reasons = []
    if kind_of_effect == "cast":
        return "girl drawn twice", ["둘을 한 사람에게 다 그릴 수 없을 때 모델이 사람을 하나 더 그립니다."]
    gained = [t for t, _, _ in instead_b.get("gained", [])]
    lost = [t for t, _, _ in instead_b.get("lost", [])]
    out_of_frame = [t for t in lost if t in ("full body", "feet", "toes", "soles", "legs", "lower body", "face", "eyes")]
    if a in FRAMING or a in ("cowboy shot", "upper body", "portrait", "close-up") or out_of_frame:
        reasons.append(f"{a}가 구도를 바꿔 {b}가 화면 밖으로 나가거나 너무 작아집니다."
                       + (f" 함께 사라진 것: {', '.join(out_of_frame)}." if out_of_frame else ""))
        return "framing", reasons
    if names_the_same_thing(a, b):
        reasons.append(f"{a}는 {b}의 한 종류입니다. 그림에는 {b}가 있는데 태거가 더 구체적인 이름만 붙였을 뿐이라, 충돌이 아니라 이름 중복입니다.")
        return "naming", reasons
    rating = [t for t in gained if t in ("questionable", "explicit")]
    garment = lambda t: any(g in t for g in GARMENTS)
    if rating or ((a in EXPOSURE) != (b in EXPOSURE) and (garment(a) or garment(b))):
        reasons.append("한쪽은 드러냄, 다른 쪽은 가림입니다. 말 자체가 동시에 성립하지 않고, 그림은 드러내는 쪽을 따릅니다."
                       + (f" 등급이 {rating[0]}로 올라갔습니다." if rating else ""))
        return "contradiction", reasons
    if (a in EXPOSURE) != (b in EXPOSURE) and (region(a) in ("chest", "torso", "legs") or region(b) in ("chest", "torso", "legs")):
        reasons.append("한쪽은 드러냄, 다른 쪽은 가림입니다. 말 자체가 동시에 성립하지 않습니다.")
        return "contradiction", reasons
    # How often the tagger writes both on one picture, library-wide, is reported but not used to
    # decide: a real conflict keeps them apart in the library just as a naming habit does, and
    # the first pair checked by eye — `red eyes` opening `closed eyes` — was exactly that.
    shared = regions(a) & regions(b)
    if shared:
        where = ", ".join(sorted(shared))
        reasons.append(f"둘 다 {where} 자리를 두고 다툽니다." + (f" 대신 나타난 것: {', '.join(gained[:3])}." if gained else ""))
        return "same region", reasons
    if gained:
        reasons.append(f"대신 나타난 것: {', '.join(gained[:3])}.")
    return "unexplained", reasons


def contact_sheet(blocks, out_path, title, limit=4):
    """The four arms of up to `limit` blocks, one row per block, labelled."""
    from PIL import Image, ImageDraw, ImageFont
    rows = blocks[:limit]
    w, h = 288, 224
    sheet = Image.new("RGB", (w * 4, (h + 18) * len(rows) + 26), "white")
    draw = ImageDraw.Draw(sheet)
    try:
        font = ImageFont.truetype("malgun.ttf", 14)
    except OSError:
        font = ImageFont.load_default()
    draw.text((6, 4), title, fill="black", font=font)
    labels = ["없음", "A만", "B만", "둘 다"]
    for r, bl in enumerate(rows):
        y = 26 + r * (h + 18)
        for i, arm in enumerate(ARMS):
            try:
                img = Image.open(bl[arm]["file"]).convert("RGB")
                img.thumbnail((w, h))
                sheet.paste(img, (i * w + (w - img.width) // 2, y + 18))
            except OSError:
                pass
            draw.text((i * w + 6, y + 2), labels[i], fill="black", font=font)
    sheet.save(out_path, quality=88)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rounds", required=True)
    ap.add_argument("--tagged", default="", help="stage 0's tagged.db, for the tagging-convention check")
    ap.add_argument("--out", required=True)
    ap.add_argument("--sheets", default="", help="folder for contact sheets; empty for none")
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")

    pairs, meta = load(args.rounds)
    tests = []   # (pair, outcome, mean, ci, p, n, extra)
    per_pair = {}
    for (a, b), blocks in pairs.items():
        n = len(blocks)
        if n < 2:
            continue
        rec = {"a": a, "b": b, "kind": meta[(a, b)]["kind"], "notes": meta[(a, b)]["notes"],
               "blocks": n, "rounds": sorted({bl["round"] for bl in blocks})}
        # Can the tagger see each tag at all, in the arm that asks for it alone?
        rec["a_seen"] = float(np.mean([prob(bl["onlya"], a) >= SEEN for bl in blocks]))
        rec["b_seen"] = float(np.mean([prob(bl["onlyb"], b) >= SEEN for bl in blocks]))
        outcomes = {}
        if rec["b_seen"] >= 0.3:
            outcomes["b_by_a"] = [prob(bl["onlyb"], b) - prob(bl["both"], b) for bl in blocks]
        if rec["a_seen"] >= 0.3:
            outcomes["a_by_b"] = [prob(bl["onlya"], a) - prob(bl["both"], a) for bl in blocks]
        outcomes["cast"] = [not_solo(bl["both"]) - not_solo(bl["onlya"]) - not_solo(bl["onlyb"]) + not_solo(bl["neither"])
                            for bl in blocks]
        outcomes["cast_a"] = [not_solo(bl["onlya"]) - not_solo(bl["neither"]) for bl in blocks]
        outcomes["cast_b"] = [not_solo(bl["onlyb"]) - not_solo(bl["neither"]) for bl in blocks]
        leak = {arm: [leaked(bl[arm]["requested"], bl[arm]["seen"]) for bl in blocks] for arm in ARMS}
        outcomes["leak"] = [leak["both"][i] - leak["onlya"][i] - leak["onlyb"][i] + leak["neither"][i] for i in range(n)]
        rec["leak_rates"] = {arm: float(np.mean(v)) for arm, v in leak.items()}
        rec["cast_rates"] = {arm: float(np.mean([bl[arm]["solo"] < SOLO for bl in blocks])) for arm in ARMS}
        rec["b_rates"] = {"alone": float(np.mean([prob(bl["onlyb"], b) >= SEEN for bl in blocks])),
                          "with": float(np.mean([prob(bl["both"], b) >= SEEN for bl in blocks]))}
        rec["a_rates"] = {"alone": float(np.mean([prob(bl["onlya"], a) >= SEEN for bl in blocks])),
                          "with": float(np.mean([prob(bl["both"], a) >= SEEN for bl in blocks]))}
        rec["effects"] = {}
        rec["tested"] = n >= TESTED
        for name, diffs in outcomes.items():
            mean, ci, p = paired(diffs)
            agree = sum(1 for x in diffs if x * np.sign(mean) > 0.2) / n if mean else 0.0
            rec["effects"][name] = {"mean": round(mean, 3), "ci": [round(ci[0], 3), round(ci[1], 3)],
                                    "p": p, "agree": round(agree, 2)}
            if rec["tested"]:
                tests.append(((a, b), name, p))
        per_pair[(a, b)] = rec

    q = bh([p for *_, p in tests])
    for ((a, b), name, _), qv in zip(tests, q):
        per_pair[(a, b)]["effects"][name]["q"] = float(qv)

    # ------------------------------------------------------------ the causal reading
    confirmed = []
    for (a, b), rec in per_pair.items():
        e = rec["effects"]
        watched = ("b_by_a", "a_by_b", "cast", "leak")
        if rec["tested"]:
            hits = [name for name in watched if name in e and e[name].get("q", 1) < Q and e[name]["mean"] > 0]
            rec["verdict"] = "confirmed" if hits else "not shown"
        else:
            hits = [name for name in watched if name in e and e[name]["mean"] >= SPOT and e[name]["agree"] >= AGREE]
            rec["verdict"] = "spotted" if hits else "quiet"
        if hits:
            confirmed.append((a, b, hits))
    cotag = co_tagged(args.tagged, [(a, b) for a, b, h in confirmed if "b_by_a" in h] +
                      [(b, a) for a, b, h in confirmed if "a_by_b" in h])
    for a, b, hits in confirmed:
        rec = per_pair[(a, b)]
        blocks = pairs[(a, b)]
        rec["hits"] = hits
        causes = []
        if "b_by_a" in hits:
            inst = instead(blocks, "onlyb", "both", b, {a, b})
            kind, why = mechanism(a, b, "suppression", inst, cotag.get((a, b)))
            causes.append({"effect": f"{a} → {b}", "kind": kind, "why": why, "instead": inst,
                           "cotag": cotag.get((a, b))})
        if "a_by_b" in hits:
            inst = instead(blocks, "onlya", "both", a, {a, b})
            kind, why = mechanism(b, a, "suppression", inst, cotag.get((b, a)))
            causes.append({"effect": f"{b} → {a}", "kind": kind, "why": why, "instead": inst,
                           "cotag": cotag.get((b, a))})
        if "cast" in hits:
            kind, why = mechanism(a, b, "cast", {}, None)
            causes.append({"effect": f"{a} + {b} → 둘로 갈림", "kind": kind, "why": why})
        if "leak" in hits:
            inst = instead(blocks, "onlyb", "both", b, {a, b})
            causes.append({"effect": f"{a} + {b} → 색 번짐", "kind": "leak", "why": [], "instead": inst})
        rec["causes"] = causes
        if args.sheets:
            os.makedirs(args.sheets, exist_ok=True)
            name = f"{a} x {b}".replace("/", "-").replace(":", "-")
            contact_sheet(blocks, os.path.join(args.sheets, name + ".jpg"), f"A = {a}   B = {b}")

    # Single tags that split the cast on their own, pooled over every pair they appeared in.
    single = collections.defaultdict(list)
    for (a, b), blocks in pairs.items():
        for bl in blocks:
            single[a].append(not_solo(bl["onlya"]) - not_solo(bl["neither"]))
            single[b].append(not_solo(bl["onlyb"]) - not_solo(bl["neither"]))
    singles = []
    for tag, diffs in single.items():
        if len(diffs) >= 12:
            mean, ci, p = paired(diffs)
            singles.append({"tag": tag, "blocks": len(diffs), "mean": round(mean, 3),
                            "ci": [round(ci[0], 3), round(ci[1], 3)], "p": p})
    sq = bh([s["p"] for s in singles])
    for s, qv in zip(singles, sq):
        s["q"] = float(qv)
    singles.sort(key=lambda s: (s["q"], -s["mean"]))

    out = {
        "pairs": sorted(per_pair.values(), key=lambda r: (
            ["confirmed", "spotted", "not shown", "quiet"].index(r["verdict"]),
            -max(v["mean"] for v in r["effects"].values()))),
        "single_cast": singles,
        "tests": len(tests),
        "renders": sum(len(v) * 4 for v in pairs.values()),
    }
    os.makedirs(os.path.dirname(args.out) or ".", exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(out, f, ensure_ascii=False, indent=1, default=list)
    verdicts = collections.Counter(r["verdict"] for r in per_pair.values())
    print(f"{len(per_pair)} pairs, {len(tests)} tests on {sum(r['tested'] for r in per_pair.values())} tested pairs; {dict(verdicts)}")


if __name__ == "__main__":
    main()
