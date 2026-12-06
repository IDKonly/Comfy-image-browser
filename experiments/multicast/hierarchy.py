"""Two orders over tags, for growing prompts the way the old wildcards did (user, 2026-10-09: take the
idea, not the files — pick ever finer details, and give acts and feelings an order so a scene can be
drawn as a run of pictures):

- parents: a tag's coarser tags. `cowgirl position` is a kind of `girl on top`, which is a kind of
  `sex`. A finer tag is only taken once its coarser ones are in the prompt, so a prompt grows from the
  general to the particular, as the wildcard lines did (vaginal, boy on top, missionary, torso grab ...).
  From Danbooru's tag implications (implications.json, followed through), and from the library: a tag
  whose lines almost all write another (P(p | t) >= DATA_IMPLY) that is itself written far more widely.
- stage: where in a scene a tag belongs, 0 before (imminent penetration, undressing) to 4 after (after
  sex, afterglow, cumdrip). Anchor tags are given a stage by hand; every other act, depiction and
  emotion tag gets the mean stage of the library lines that write it, from the anchors they write.
"""
import collections
import json
import os
import re

HERE = os.path.dirname(os.path.abspath(__file__))
# A character's body that is hers for good (user, 2026-10-09: ears, tails, scars left out of the
# character tags leak onto other girls). Such a tag comes into a prompt only with the girl it was
# written for, as part of her block, never drawn on its own; states and acts on these parts (tail
# wagging, ear blush, holding another's tail) are not. multicast.py and the solo loop's procedural
# mode (autoloop_proc.py) both use it.
IDENTITY = re.compile(r"(\bears?$|\bears? fluff$|\bear fluff$|\btails?$|\bhorns?$|\bhorn$|\bhalo$|\bwings?$|"
                      r"^scars?\b|\bscar\b|\bscars\b|^mole\b|\bmole on\b|\bmole under\b|tattoo|freckles|\bfangs?$|"
                      r"facial mark|\bmarkings?$|birthmark|stitches|prosthe|mechanical (arms?|legs?|parts)|robot joints|"
                      r"heterochromia|\bpupils$|\bsclera$|pointy ears|third eye|extra (ears|arms|eyes)|antennae|"
                      r"^dark skin$|^dark-skinned female$|^tan$|^very dark skin$|^pale skin$|colored skin$|"
                      r"\b(cat|fox|dog|wolf|rabbit|bunny|cow|horse|mouse|tiger|lion|bear|sheep|goat|demon|dragon|"
                      r"snake|lamia|harpy|slime|monster|shark|fish|bird|bat|squirrel|raccoon|deer|elf|dark elf|"
                      r"angel|succubus|oni|kitsune|robot) girl$|^kemonomimi|bandaid on face|eyepatch$|^ahoge$)")
IDENTITY_NOT = re.compile(r"(wagging|grab|pull|holding|between|around|blush|biting|licking|another's|sex|job|"
                          r"\bon tail\b|insertion|through|hug|fake |covering|stroking|sucking|ribbon|bow$|ornament|"
                          r"\bplay$|^1girl$|^solo|shaped pupils|^anal tail$|length markings|^no )")


def is_identity(t):
    return bool(IDENTITY.search(t)) and not IDENTITY_NOT.search(t)
DATA_IMPLY = 0.9
DATA_MIN = 10
DATA_WIDER = 0.5          # P(t | p) at most this: p is the broader one

STAGE_ANCHORS = {
    0: ["imminent penetration", "imminent vaginal", "imminent anal", "imminent fellatio", "imminent rape",
        "imminent kiss", "undressing", "presenting", "about to be raped", "penis awe", "erection under clothes",
        "undressing another", "implied sex"],
    1: ["kiss", "french kiss", "groping", "fingering", "nipple stimulation", "breast grab", "cunnilingus",
        "handjob", "licking penis", "breast sucking", "foreplay", "caressing testicles"],
    2: ["sex", "vaginal", "anal", "fellatio", "paizuri", "deep penetration", "sex from behind", "missionary",
        "cowgirl position", "doggystyle", "irrumatio", "deepthroat", "thigh sex", "footjob"],
    3: ["ejaculation", "internal cumshot", "cum in pussy", "cum in mouth", "female orgasm", "orgasm",
        "ejaculating while penetrated", "mutual orgasm", "facial", "cum in ass", "creampie"],
    4: ["after sex", "after vaginal", "after anal", "after fellatio", "afterglow", "cumdrip", "cum pool",
        "used condom", "cum on body", "exhausted", "after paizuri", "cum overflow"],
}


# Proof and calibration (user, 2026-10-12; stage_proof.py on the pair library). The order is real: anchors
# written together sit 0.47 stages apart against 1.58 shuffled (p < 0.005), and each anchor's stage told
# by the others alone ranks them as given (Spearman 0.85). Six anchors the others place far from their
# given stage are left to the data instead: `implied sex` (0 given, 2.46 told), `presenting` (0, 1.61),
# `footjob` (2, 2.87), `exhausted` (4, 2.10), `cum overflow` (4, 2.27), `used condom` (4, 2.31).
DEMOTED = {"implied sex", "presenting", "footjob", "exhausted", "cum overflow", "used condom"}
STAGE_ANCHORS = {s: [t for t in ts if t not in DEMOTED] for s, ts in STAGE_ANCHORS.items()}
# How a tag leans to a stage is not its mean: most emotion tags sit at every stage as the library's lines
# do (median spread 0.76 against 0.75 overall: `blush`, `smile`, `open mouth`), and a curve around the
# mean pushed them out of the before and after frames. The lean is the ratio of how often the library
# writes the tag at a stage to how often it writes that stage, shrunk toward 1 by STAGE_PRIOR lines.
STAGE_PRIOR = 20


def stage_ratios(lines, min_lines=8):
    """({tag: [ratio at stage 0..4]}, library share of each stage)."""
    anchor = {t: s for s, ts in STAGE_ANCHORS.items() for t in ts}
    acc = collections.defaultdict(lambda: [0.0] * 5)
    base = [0.0] * 5
    for T in lines:
        got = [anchor[t] for t in T if t in anchor]
        if not got:
            continue
        s = min(4, max(0, int(round(sum(got) / len(got)))))
        base[s] += 1
        for t in set(T):
            acc[t][s] += 1
    tot = sum(base)
    base = [b / tot for b in base]
    out = {}
    for t, h in acc.items():
        n = sum(h)
        if n < min_lines:
            continue
        a = STAGE_PRIOR / (n + STAGE_PRIOR)
        out[t] = [((1 - a) * h[s] / n + a * base[s]) / base[s] for s in range(5)]
    for t, s in anchor.items():
        out[t] = [1.0 / base[k] if k == s else 0.05 for k in range(5)]
    return out, base


# The scene's states (user, 2026-10-12): a sex scene moves not only through acts and faces but through
# the body's reactions (sweat, steaming body, pussy juice), symbols drawn over it (heart-shaped pupils,
# spoken heart, motion lines), the penis (hidden, erect, precum, cum on it) and the cum (ejaculating, in,
# on, dripping, pooled). Many of these were roles the stage never touched (`sweat`, `pussy juice`,
# `internal cumshot` as scene; `erection`, `precum` as his; `heart-shaped pupils` as part of a girl's
# looks, so drawn with her at any stage). Each is a track: it is staged like the acts, from the library
# (stage_ratios), and in a sequence a track's tag carries into the next frame while the library still
# writes it at that stage (CARRY_AT), so cum once there stays, sweat once there stays, and the erection
# goes when the after frames no longer have it.
TRACKS = {
    "body reaction": {"sweat", "very sweaty", "sweaty breasts", "steaming body", "steam", "heavy breathing", "breath",
                      "wet", "pussy juice", "pussy juice trail", "pussy juice stain", "pussy juice puddle", "saliva",
                      "saliva trail", "saliva trail between teeth", "drooling", "mouth drool", "trembling", "twitching",
                      "female ejaculation", "tears", "streaming tears", "messy hair", "wet hair", "lactation",
                      "projectile lactation", "blush", "full-face blush", "nose blush", "ear blush"},
    "symbol": {"heart", "spoken heart", "heart-shaped pupils", "symbol-shaped pupils", "heart in eye", "motion lines",
               "spoken ellipsis", "spoken question mark", "spoken interrobang", "spoken anger vein", "spoken blush",
               "blush stickers", "ovum with heart", "heart of string", "trembling lines"},
    "penis": {"erection under clothes", "penis out", "erection", "twitching penis", "precum", "precum drip",
              "condom on penis", "cum on penis", "flaccid", "saliva on penis"},
}
CUM = re.compile(r"(^(cum|cumdrip)\b|(?<!female )ejaculation|internal cumshot|creampie|bukkake|^facial$|used condom|"
                 r"stained sheets|projectile cum|excessive cum)")
CARRY_AT = 0.5


def track_of(t):
    for k, ts in TRACKS.items():
        if t in ts:
            return k
    if t != "cum on penis" and CUM.search(t):
        return "cum"
    return None


def danbooru_implied():
    path = os.path.join(HERE, "implications.json")
    return json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {}


def closure(imp, t, seen=None):
    seen = set() if seen is None else seen
    for p in imp.get(t, []):
        if p not in seen:
            seen.add(p)
            closure(imp, p, seen)
    return seen


def parents_of(vocab, lines, skip=()):
    """{tag: set of its coarser tags in vocab}."""
    inv = set(vocab)
    imp = danbooru_implied()
    n = collections.Counter(t for T in lines for t in set(T))
    co = collections.defaultdict(collections.Counter)
    for T in lines:
        S = [t for t in set(T) if t in inv]
        for a in S:
            for b in S:
                if a != b:
                    co[a][b] += 1
    out = {}
    for t in vocab:
        # Danbooru's coarser tags, where the library's prompts write them too (half the time or more):
        # `cowgirl position` implies `girl on top`, but a prompt that never writes it should not need it
        ps = {p for p in closure(imp, t) if p in inv and p not in skip and n[t] >= 5 and co[t][p] / n[t] >= 0.5}
        if n[t] >= DATA_MIN:
            for p, c in co[t].items():
                if p in skip:
                    continue
                if c / n[t] >= DATA_IMPLY and c / max(n[p], 1) <= DATA_WIDER:
                    ps.add(p)
        if ps:
            out[t] = ps
    # no cycles: a pair implying each other in the data keeps neither direction
    for t in list(out):
        out[t] = {p for p in out[t] if t not in out.get(p, ())}
    return {t: ps for t, ps in out.items() if ps}


def line_stage(T):
    anchor = {t: s for s, ts in STAGE_ANCHORS.items() for t in ts}
    got = [anchor[t] for t in T if t in anchor]
    return sum(got) / len(got) if got else None


def stages(lines, min_lines=8):
    """{tag: (mean stage, lines with an anchor)} for every tag written beside the anchors."""
    anchor = {t: s for s, ts in STAGE_ANCHORS.items() for t in ts}
    acc = collections.defaultdict(list)
    for T in lines:
        got = [anchor[t] for t in T if t in anchor]
        if not got:
            continue
        s = sum(got) / len(got)
        for t in set(T):
            acc[t].append(s)
    out = {t: (sum(v) / len(v), len(v)) for t, v in acc.items() if len(v) >= min_lines}
    for t, s in anchor.items():
        out[t] = (float(s), out.get(t, (s, 0))[1])
    return out


if __name__ == "__main__":
    import sys
    sys.path.insert(0, HERE)
    from multicast import library
    _, pair = library()
    roles = json.load(open(os.path.join(HERE, "roles.json"), encoding="utf-8"))["roles"]
    vocab = list(roles)
    P = parents_of(vocab, pair, skip={"1girl", "1boy", "hetero", "solo"})
    print(len(P), "tags with a coarser tag")
    for t in ["cowgirl position", "reverse cowgirl position", "mating press", "missionary", "doggystyle",
              "spread pussy", "spreading own pussy", "cum in pussy", "torso grab", "deepthroat", "ahegao",
              "heart-shaped pupils", "after vaginal", "imminent penetration", "fox ears", "cat tail"]:
        print(f"  {t:26s} <- {sorted(P.get(t, []))}")
    S = stages(pair)
    lay = collections.defaultdict(list)
    for t, (s, n) in S.items():
        r = roles.get(t, {}).get("role")
        if r in ("act", "depiction", "emotion") and n >= 15:
            lay[r].append((round(s, 2), t, n))
    for r, v in lay.items():
        v.sort()
        print(f"\n{r}: {len(v)} staged")
        print("  earliest:", [f"{t} {s}" for s, t, _ in v[:12]])
        print("  latest:  ", [f"{t} {s}" for s, t, _ in v[-12:]])
