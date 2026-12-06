"""The screen that convicts `solo_failures.py`'s suspects: find the failure, then take it apart.

`solo_failures.py` found where one girl turns into a turnaround sheet or a pair — a few character
presets, whatever the scene, and a set of scene cases, whatever the girl — and narrowed each to
suspects by looking. This takes the suspects out of prompts that fail, one at a time; what brings
the girl back alone is the cause.

It runs in two rounds, because one prompt on one seed is one picture — the same noise and the same
words draw the same thing again:

1. `build` — find the failures. Each character variant is rendered whole on scenes it failed in,
   each scene case's scenes are rendered with the girl held to one quiet preset, each on a few
   seeds; nothing is taken out yet. A quiet scene with and without a case's suspects, on the same
   seeds, asks whether the suspects are enough by themselves.
2. `follow` — take them apart. Only the (prompt, seed) pairs that failed in round 1 come back,
   on the same seed, with each suspect taken out in turn. A picture that is one girl again without
   a tag, where the same seed split her with it, is that tag's doing — and every removal is tried
   against a failure that is certain, not against a rate, so no render goes to a prompt that
   would have been fine anyway. The whole prompt is drawn once more on one failed seed per scene,
   which measures how certain "certain" is: a failure that does not repeat on its own seed would
   pass for a cure. Round 1 is itself a screen — each scene drawn on a fixed character — and the
   tags it convicts across questions (`--extra`) are taken out too, wherever a failed prompt has
   them.

Character variants are screened as they were written: the family's most failing variant has every
feature taken out in turn; its other variants only what they add to it. Scene cases with the same
suspects are one question, asked on all their scenes. Tags are written in one fixed order per
prompt — preset, then scene — so the variants of a block differ by the removed tags and nothing
else.

`read` gives, per question, how often the girl came back alone without each tag, over the failed
blocks, and the round-1 rates that the questions came from. The seeds of one scene are not
independent evidence, so the sign-flip randomisation test flips scenes, each scored by the mean
over its seeds.
"""
import argparse
import collections
import datetime
import hashlib
import json
import os
import random
import sys

import numpy as np

SOLO = 0.5
HEAD = ["1girl", "solo"]


def escaped(tag):
    return tag.replace("(", "\\(").replace(")", "\\)") if ("(" in tag or ")" in tag) else tag


def text(tags):
    return ", ".join(escaped(t) for t in tags if t)


def seed_of(trial_id, block):
    """The seed `auto_screen.py` draws a block from when the cell names none."""
    return int(hashlib.sha256(f"{trial_id}|{block}".encode()).hexdigest()[:12], 16)


def write_round(rounds, cells, design, template, width, height, label):
    trial_id = hashlib.sha256((label + "".join(c["id"] for c in cells)).encode()).hexdigest()[:16]
    now = datetime.datetime.now()
    d = os.path.join(rounds, f"{now:%Y-%m-%d_%H%M%S}_{trial_id}")
    os.makedirs(d)
    json.dump({"id": trial_id, "createdAt": f"{now:%Y-%m-%d %H:%M}", "budget": len(cells), "folder": None,
               "mode": "ablation", "width": width, "height": height, "template": template},
              open(os.path.join(d, "round.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    json.dump({"id": trial_id, "cells": cells, "factors": [], "crosses": []},
              open(os.path.join(d, "trial.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    open(os.path.join(d, "trial.txt"), "w", encoding="utf-8").write("\n".join(c["text"] for c in cells) + "\n")
    design["trial"] = trial_id
    json.dump(design, open(os.path.join(d, "design.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    return d, trial_id


def interleave(cells, rng):
    """Every question's first seed, then every question's second, and so on — shuffled within a
    pass — so a round stopped early has asked everything a little rather than a little of it all
    the way."""
    by_block = collections.defaultdict(list)
    for i, c in enumerate(cells):
        by_block[c["block"]].append(i)
    passes = collections.defaultdict(list)
    for b in by_block:
        passes[int(b.rsplit("|", 1)[1])].append(b)
    out = []
    for k in sorted(passes):
        rng.shuffle(passes[k])
        out += passes[k]
    return [cells[i] for b in out for i in by_block[b]]


# ---------------------------------------------------------------------- round 1

def build(args):
    failures = json.load(open(args.failures, encoding="utf-8"))
    rng = random.Random(20260924)
    quiet = failures.get("quiet_preset") or []
    reproduced = failures.get("reproduced", [])
    cells = []
    questions = {}   # unit -> what round 2 needs: the prompt's parts and what to take out

    def whole(unit, block, tags, prompt):
        cells.append({"id": f"{block}#whole", "unit": unit, "block": block, "arm": "conflict",
                      "text": text(tags), "key": ",".join(sorted(set(tags))), "factors": []})
        questions[unit]["blocks"][block] = prompt

    # ------------------------------------------------------------ character variants
    for fi, fam in enumerate(failures["character_families"][: args.families]):
        variants = [v for v in fam["variants"] if v["failed"] >= args.min_failed][: args.variants] or fam["variants"][:1]
        main = set(variants[0]["preset"]) | set(variants[0].get("worn", []))
        for vi, v in enumerate(variants):
            features = list(v["preset"]) + [t for t in v.get("worn", []) if t not in v["preset"]]
            ablate = features if vi == 0 else [t for t in features if t not in main]
            if vi > 0 and not ablate:
                continue
            preset = set(features)
            scenes, seen = [], set()
            pool = [sorted(set(r["tags"]) - preset - set(HEAD)) for r in reproduced if set(fam["core"]) <= set(r["tags"])]
            rng.shuffle(pool)
            for sc in pool + v.get("failing_scenes", []):
                sc = [t for t in sc if t not in preset]
                if sc and tuple(sc) not in seen:
                    scenes.append(sc)
                    seen.add(tuple(sc))
            scenes = scenes[: args.scenes]
            unit = f"character {fi}.{vi}"
            questions[unit] = {"kind": "character", "family": fi, "core": fam["core"], "features": features,
                               "remove": [[t] for t in ablate] + [features], "remove_names": ablate + ["preset"],
                               "library_rate": v["rate"], "library_pictures": v["pictures"], "blocks": {}}
            for si, sc in enumerate(scenes):
                for k in range(args.seeds):
                    whole(unit, f"char{fi}.{vi}|{si:02d}|{k}", HEAD + features + sc, {"head": HEAD + features, "scene": sc})

    # ------------------------------------------------------------ scene cases, merged by suspects
    merged = collections.OrderedDict()
    for case in failures["scene_cases"]:
        groups = [g for g in case["groups"] if g]
        if not groups:
            continue
        key = tuple(sorted({t for g in groups for t in g}))
        m = merged.setdefault(key, {"groups": groups, "cases": [], "members": [], "failed": 0, "pictures": 0,
                                    "modes": collections.Counter()})
        m["cases"].append(case["id"])
        m["members"] += [x for x in case["members"] if set(key) & set(x)]
        m["failed"] += case["failed"]
        m["pictures"] += case["pictures"]
        m["modes"].update(dict(case["modes"]))
    clean = failures.get("clean_scenes", [])
    for ci, (suspects, m) in enumerate(list(merged.items())[: args.cases]):
        unit = f"scene {ci}"
        head = HEAD + quiet
        groups = m["groups"]
        remove = [list(g) for g in groups] + ([list(suspects)] if len(groups) > 1 else [])
        names = ["+".join(g) for g in groups] + (["all suspects"] if len(groups) > 1 else [])
        questions[unit] = {"kind": "scene", "cases": m["cases"], "suspects": list(suspects), "groups": groups,
                           "remove": remove, "remove_names": names, "library_failed": m["failed"],
                           "library_pictures": m["pictures"], "modes": m["modes"].most_common(3), "blocks": {}}
        members, seen = [], set()
        for x in m["members"]:
            x = [t for t in x if t not in quiet]
            if tuple(x) not in seen:
                members.append(x)
                seen.add(tuple(x))
        rng.shuffle(members)
        for si, sc in enumerate(members[: args.scenes]):
            for k in range(args.seeds):
                whole(unit, f"scene{ci}|{si:02d}|{k}", head + sc, {"head": head, "scene": sc})
        # Enough by themselves: a quiet scene, and the same scene with the suspects put in.
        for si, sc in enumerate(rng.sample(clean, min(len(clean), args.clean))):
            sc = [t for t in sc if t not in suspects and t not in quiet]
            for k in range(args.seeds):
                block = f"scene{ci}|q{si:02d}|{k}"
                cells.append({"id": f"{block}#quiet", "unit": unit, "block": block, "arm": "neither",
                              "text": text(head + sc), "key": ",".join(sorted(set(head + sc))), "factors": []})
                cells.append({"id": f"{block}#+suspects", "unit": unit, "block": block, "arm": "both",
                              "text": text(head + sc + list(suspects)),
                              "key": ",".join(sorted(set(head + sc + list(suspects)))),
                              "factors": [f"+{t}" for t in suspects]})

    cells = interleave(cells, rng)
    d, trial_id = write_round(args.rounds, cells, {"round": 1, "quiet": quiet, "questions": questions},
                              args.template, args.width, args.height, "solo-1")
    units = collections.Counter(c["unit"] for c in cells)
    print(json.dumps({"dir": d, "cells": len(cells), "characters": sum(1 for u in units if u.startswith("character")),
                      "scenes": sum(1 for u in units if u.startswith("scene"))}, ensure_ascii=False))


# ---------------------------------------------------------------------- round 2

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


def follow(args):
    first = args.first
    design = json.load(open(os.path.join(first, "design.json"), encoding="utf-8"))
    rows = rows_of(first)
    rng = random.Random(20260925)
    cells = []
    failed_blocks = collections.Counter()
    repeated = set()
    for unit, q in design["questions"].items():
        for block, prompt in q["blocks"].items():
            r = rows.get(f"{block}#whole")
            if r is None or r["solo"] >= SOLO:
                continue
            failed_blocks[unit] += 1
            scene = block.rsplit("|", 1)[0]
            seed = seed_of(design["trial"], block)
            full = prompt["head"] + prompt["scene"]

            def add(name, tags, factors, arm):
                cells.append({"id": f"{block}#{name}", "unit": unit, "block": block, "arm": arm, "seed": seed,
                              "text": text(tags), "key": ",".join(sorted(set(tags))), "factors": factors})
            if scene not in repeated:
                repeated.add(scene)
                add("whole", full, [], "conflict")
            for name, gone in zip(q["remove_names"], q["remove"]):
                add(f"-{name}", [t for t in full if t not in set(gone)], [f"-{t}" for t in gone], "resolved")
            asked = {g[0] for g in q["remove"] if len(g) == 1}
            for t in args.extra:
                if t in prompt["scene"] and t not in asked:
                    add(f"-{t}", [x for x in full if x != t], [f"-{t}"], "resolved")
    cells = interleave(cells, rng)
    design2 = {"round": 2, "first": os.path.basename(first), "extra": args.extra, "questions": {
        u: {k: v for k, v in q.items() if k != "blocks"} for u, q in design["questions"].items()}}
    rnd = json.load(open(os.path.join(first, "round.json"), encoding="utf-8"))
    d, _ = write_round(args.rounds, cells, design2, rnd["template"], rnd["width"], rnd["height"], "solo-2")
    print(json.dumps({"dir": d, "cells": len(cells), "failed_blocks": sum(failed_blocks.values()),
                      "by_unit": dict(failed_blocks)}, ensure_ascii=False))


# ---------------------------------------------------------------------- round 3

SHEET_NEGATIVE = "multiple views, reference sheet, character sheet"


# What one picture cannot show at once. The library says these are what turn one girl into a
# sheet of views: 4.5% of prompts with none failed, 14% with one, 24% with two; and round 2 cured
# a failure by taking out `closed eyes` in 86 of 189 prompts where it contradicted something and
# 0 of 21 where it did not. Each is (anchor, the other side): the anchor is what the prompt is
# about — a back view, shut eyes — and the other side is what it cannot then show.
NOT_EYE_DETAILS = {"closed eyes", "half-closed eyes", "half closed eyes", "one eye closed", "hair between eyes",
                   "hair over eyes", "covered eyes", "jewel under eye", "hair over one eye"}
OPEN_EYED = {"looking at viewer", "looking up", "looking down", "looking to the side", "looking back",
             "wide-eyed", "staring", "eye contact"}
FRONT_ONLY = {"cleavage", "collarbone", "navel", "stomach", "nipples", "pussy", "underboob", "abs", "linea alba",
              "median furrow", "looking at viewer", "smile", "open mouth", "grin", "blush"}
MOUTH_OPEN = {"open mouth", "parted lips", "teeth", "tongue out", "tongue", "grin", ":d", ":o", "sharp teeth",
              "fang", "fangs", "open smile"}


def eye_details(tags):
    return {t for t in tags if (t.endswith(" eyes") or t.endswith(" pupils") or t in (
        "heterochromia", "tareme", "tsurime", "jitome", "eyelashes", "long eyelashes")) and t not in NOT_EYE_DETAILS}


def contradictions(tags):
    """[(name, anchor, other side, what resolving drops)] for the prompt's tags."""
    tags = set(tags)
    out = []
    if "closed eyes" in tags:
        other = sorted(eye_details(tags) | (OPEN_EYED & tags))
        if other:
            out.append(("eyes", "closed eyes", other, other))
    if "from behind" in tags:
        other = sorted(FRONT_ONLY & tags)
        if other:
            out.append(("back", "from behind", other, other))
    if "closed mouth" in tags and MOUTH_OPEN & tags:
        out.append(("mouth", "closed mouth", sorted(MOUTH_OPEN & tags), ["closed mouth"]))
    return out


def cluster_of(q):
    """Character variants of one family are one cluster; each scene question is its own."""
    return f"family {q['family']}" if q["kind"] == "character" else None


def factors_of(q, prompt):
    """What a mask keeps or drops, in prompt order: the question's always-together groups as one,
    the other side of each contradiction as one (any one of them keeps the contradiction alive,
    so they are a cause only together), every other tag by itself. `1girl, solo` are never
    dropped."""
    groups = [g for g in q.get("groups", []) if len(g) > 1]
    groups += [other for _, _, other, _ in contradictions(prompt["head"] + prompt["scene"]) if len(other) > 1]
    tags = [t for t in prompt["head"] + prompt["scene"] if t not in HEAD]
    out, taken = [], set()
    for t in tags:
        if t in taken:
            continue
        g = next((g for g in groups if t in g), None)
        members = [x for x in tags if g and x in g] or [t]
        out.append(members)
        taken.update(members)
    return out


def balanced_masks(n_factors, m, keep, rng):
    """m masks over n factors, each factor kept in exactly round(keep·m) of them, the kept slots
    drawn independently per factor — so every factor, and every pair, is seen both ways."""
    k = max(1, min(m - 1, round(keep * m)))
    cols = []
    for _ in range(n_factors):
        slots = [1] * k + [0] * (m - k)
        rng.shuffle(slots)
        cols.append(slots)
    return [[cols[f][i] for f in range(n_factors)] for i in range(m)]


def interact(args):
    """Round 3: causes that take more than one tag.

    Round 2 took suspects out one at a time. A failure that needs two tags together is cured by
    taking out either, and looks like two single causes; a failure either of two tags brings on
    is cured by neither alone, and looks like none. Only prompts with many tags taken out at once,
    in many combinations, tell these apart. Each failed prompt of a cluster is redrawn on its own
    seed — the same picture again, round 2 showed, every time — with a balanced random part of
    its tags left out; the cluster's pictures together say which tags fail only together.

    Beside the masks, four direct questions:
    - each contradiction in a failed prompt resolved — its anchor kept, the other side dropped
      whole — and all of them at once where there are several;
    - the whole failed prompt with the sheet tags in the negative prompt (a cure that keeps
      what was asked for — taking out `standing` "cured" by drawing her sitting);
    - the same negative on prompts that passed, for what it costs them;
    - `vary long hair` (a misspelling family 1 carries) written as `very long hair`.
    """
    first = args.first
    design = json.load(open(os.path.join(first, "design.json"), encoding="utf-8"))
    rows = rows_of(first)
    rng = random.Random(20260927)
    cells = []

    def add(block, name, tags, seed, unit, probe, factors, negative=""):
        # The lab reads `arm` as one of its own kinds and skips a round with any other; what this
        # cell really is goes in `probe`, which only this script reads.
        c = {"id": f"{block}#{name}", "unit": unit, "block": block, "arm": "resolved", "probe": probe, "seed": seed,
             "text": text(tags), "key": ",".join(sorted(set(tags))), "factors": factors}
        if negative:
            c["negative"] = negative
        cells.append(c)

    clusters = collections.defaultdict(list)   # cluster -> [(unit, block, prompt)]
    passed = []
    for unit, q in design["questions"].items():
        for block, prompt in q["blocks"].items():
            r = rows.get(f"{block}#whole")
            if r is None:
                continue
            if r["solo"] >= SOLO:
                passed.append((unit, block, prompt))
            else:
                clusters[cluster_of(q) or unit].append((unit, block, prompt))

    plan = {}
    for name, members in clusters.items():
        # One block per scene first, so a cluster's masks spread over as many prompts as it has.
        by_scene = collections.defaultdict(list)
        for m in members:
            by_scene[(m[0], m[1].rsplit("|", 1)[0])].append(m)
        order = []
        while any(by_scene.values()):
            for key in list(by_scene):
                if by_scene[key]:
                    order.append(by_scene[key].pop(0))
        chosen = order[: args.blocks]
        target = args.big if len(members) >= args.big_from else args.target
        m = max(args.min_masks, min(args.max_masks, -(-target // max(1, len(chosen)))))
        if len(members) < args.min_failed:
            chosen, m = [], 0
        plan[name] = {"failed": len(members), "blocks": len(chosen), "masks": m}
        for unit, block, prompt in chosen:
            q = design["questions"][unit]
            seed = seed_of(design["trial"], block)
            facs = factors_of(q, prompt)
            full = prompt["head"] + prompt["scene"]
            for i, mask in enumerate(balanced_masks(len(facs), m, args.keep, rng)):
                gone = {t for f, keep in zip(facs, mask) if not keep for t in f}
                add(block, f"mask{i:02d}", [t for t in full if t not in gone], seed, unit, "mask",
                    [f"-{t}" for t in full if t in gone])

    # The cure, on every failed prompt; its cost, on a sample of those that passed.
    for name, members in clusters.items():
        for unit, block, prompt in members:
            add(block, "negative", prompt["head"] + prompt["scene"], seed_of(design["trial"], block),
                unit, "negative", [], SHEET_NEGATIVE)
            full = prompt["head"] + prompt["scene"]
            found = contradictions(full)
            for cname, _, _, drop in found:
                add(block, f"resolve {cname}", [t for t in full if t not in set(drop)],
                    seed_of(design["trial"], block), unit, "resolve", [f"-{t}" for t in drop])
            if len(found) > 1:
                drop = {t for _, _, _, d in found for t in d}
                add(block, "resolve all", [t for t in full if t not in drop],
                    seed_of(design["trial"], block), unit, "resolve", [f"-{t}" for t in sorted(drop)])
            if "vary long hair" in full:
                add(block, "very long hair", [("very long hair" if t == "vary long hair" else t) for t in full],
                    seed_of(design["trial"], block), unit, "respelled", ["-vary long hair", "+very long hair"])
    for unit, block, prompt in rng.sample(passed, min(len(passed), args.passed)):
        add(block, "negative", prompt["head"] + prompt["scene"], seed_of(design["trial"], block),
            unit, "negative-passed", [], SHEET_NEGATIVE)

    cells = interleave(cells, rng)
    design3 = {"round": 3, "first": os.path.basename(first), "trial1": design["trial"], "negative": SHEET_NEGATIVE,
               "keep": args.keep, "plan": plan, "questions": design["questions"]}
    rnd = json.load(open(os.path.join(first, "round.json"), encoding="utf-8"))
    d, _ = write_round(args.rounds, cells, design3, rnd["template"], rnd["width"], rnd["height"], "solo-3")
    arms = collections.Counter(c["probe"] for c in cells)
    print(json.dumps({"dir": d, "cells": len(cells), "arms": arms, "plan": plan}, ensure_ascii=False))


# ---------------------------------------------------------------------- round 4

EYE_SHAPE = {"long eyelashes", "eyelashes", "big eyes", "tareme", "tsurime", "jitome"}
EYE_RULES = "occlusion.eyes,occlusion.eyes.details,occlusion.pupils"


def resolved_by(lab, prompts, rules=None):
    """{block: tags the conflict rules drop}, from the rule engine itself (`preference-lab
    --resolve`), so a round renders exactly what the rules would have made of a prompt."""
    import subprocess
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        src, dst = os.path.join(tmp, "in.jsonl"), os.path.join(tmp, "out.jsonl")
        with open(src, "w", encoding="utf-8") as f:
            for b, tags in prompts.items():
                f.write(json.dumps({"id": b, "text": text(tags)}, ensure_ascii=False) + "\n")
        cmd = [lab, "--resolve", src, dst] + (["--rules", rules] if rules else [])
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)
        return {json.loads(l)["id"]: set(json.loads(l)["dropped"]) for l in open(dst, encoding="utf-8")}


def remedy(args):
    """Round 4: what the rules already do, and cures for the standing figure's sheet.

    Round 3 cured the closed-eye contradiction by dropping every eye tag, wider than the rules
    drop. Here the rules' own drop (`occlusion.eyes`, `.details`, `.pupils`, from the rule engine)
    and that drop plus the eye colours the engine does not read as colours (`deep red eyes`) are
    rendered on the same failed prompts; round 3's wider drop adds the eye-shape tags
    (`long eyelashes`, `big eyes`, `tareme`) on top, so the three together say which part cures.
    Every rule that ships is also run on every failed prompt — what the generator would really
    have produced.

    `standing` with `full body` is a cause no rule can take out, since it is what was asked for.
    The negative in the sampler's box did nothing in round 3, so it is tried in the negative
    encoder instead, beside a background (`gradient background`, `outdoors`) and the pose moved to
    the front of the prompt; the cures that keep the request are also tried on prompts that passed,
    for what they cost.
    """
    first = args.first
    design = json.load(open(os.path.join(first, "design.json"), encoding="utf-8"))
    rows = rows_of(first)
    rng = random.Random(20260929)
    cells = []
    seen_text = collections.defaultdict(set)

    def add(block, name, tags, unit, probe, factors, **extra):
        t = text(tags)
        if t in seen_text[block] and not extra:
            return
        seen_text[block].add(t)
        c = {"id": f"{block}#{name}", "unit": unit, "block": block, "arm": "resolved", "probe": probe,
             "seed": seed_of(design["trial"], block), "text": t, "key": ",".join(sorted(set(tags))), "factors": factors}
        c.update(extra)
        cells.append(c)

    failed, passed = {}, {}
    for unit, q in design["questions"].items():
        for block, prompt in q["blocks"].items():
            r = rows.get(f"{block}#whole")
            if r is None:
                continue
            (passed if r["solo"] >= SOLO else failed)[block] = (unit, prompt["head"] + prompt["scene"])
    for block, (_, full) in failed.items():
        seen_text[block].add(text(full))          # the whole prompt is round 1's picture

    # ---- the rules as they stand
    eyes = {b: full for b, (_, full) in failed.items() if any(n == "eyes" for n, *_ in contradictions(full))}
    eye_drop = resolved_by(args.lab, eyes, EYE_RULES)
    all_drop = resolved_by(args.lab, {b: full for b, (_, full) in failed.items()})
    for block, full in eyes.items():
        unit = failed[block][0]
        rule = eye_drop.get(block, set())
        add(block, "eye rules", [t for t in full if t not in rule], unit, "eye rules", [f"-{t}" for t in sorted(rule)])
        mine = set(next(d for n, _, _, d in contradictions(full) if n == "eyes"))
        gaps = mine - rule - EYE_SHAPE
        if gaps:
            drop = rule | gaps
            add(block, "eye rules + colours", [t for t in full if t not in drop], unit, "eye rules + colours",
                [f"-{t}" for t in sorted(drop)])
    for block, (unit, full) in failed.items():
        drop = all_drop.get(block, set())
        if drop:
            add(block, "all rules", [t for t in full if t not in drop], unit, "all rules", [f"-{t}" for t in sorted(drop)])

    # ---- standing: cures that keep the request
    def cures(block, unit, full, probe_suffix=""):
        add(block, "negative encoder", full, unit, "negative encoder" + probe_suffix, [],
            negative=SHEET_NEGATIVE, negative_at="encoder")
        add(block, "gradient background", full + ["gradient background"], unit, "gradient background" + probe_suffix,
            ["+gradient background"])
    for block, (unit, full) in failed.items():
        if "standing" not in full:
            continue
        cures(block, unit, full)
        add(block, "outdoors", full + ["outdoors"], unit, "outdoors", ["+outdoors"])
        pose = [t for t in ("standing", "full body") if t in full]
        rest = [t for t in full if t not in pose and t not in HEAD]
        add(block, "pose first", HEAD + pose + rest, unit, "pose first", [])
    standing_passed = [(b, u, full) for b, (u, full) in passed.items() if "standing" in full]
    for block, unit, full in rng.sample(standing_passed, min(len(standing_passed), args.passed)):
        cures(block, unit, full, " (passed)")

    cells = interleave(cells, rng)
    design4 = {"round": 4, "first": os.path.basename(first), "trial1": design["trial"], "negative": SHEET_NEGATIVE,
               "questions": design["questions"]}
    rnd = json.load(open(os.path.join(first, "round.json"), encoding="utf-8"))
    d, _ = write_round(args.rounds, cells, design4, rnd["template"], rnd["width"], rnd["height"], "solo-4")
    print(json.dumps({"dir": d, "cells": len(cells), "probes": collections.Counter(c["probe"] for c in cells)},
                     ensure_ascii=False))


# ---------------------------------------------------------------------- round 5

PLACES = {"outdoors", "indoors", "sky", "city", "street", "beach", "bedroom", "classroom", "room", "forest",
          "night sky", "cityscape", "scenery", "water", "ocean", "window", "bed", "park", "cafe", "office",
          "bathroom", "kitchen", "school", "train", "car interior", "pool", "rooftop", "alley", "shrine", "field",
          "grass", "snow", "rain", "stage", "library", "hallway", "onsen", "gym", "locker room", "living room",
          "day", "night", "sunset", "cloud", "tree", "building"}
BACKDROPS = ["simple background", "white background", "grey background", "gradient background", "indoors", "outdoors"]


def backdrop_of(tags):
    """What background a prompt asks for: a place, a plain one, some other, or none at all."""
    if any(t in PLACES for t in tags):
        return "place"
    bgs = [t for t in tags if t.endswith("background")]
    if any(t in ("simple background", "white background", "grey background", "transparent background") for t in bgs):
        return "plain"
    return "other" if bgs else "none"


def backdrop(args):
    """Round 5: what to put where a prompt names no background.

    Round 4 cured 139 of 153 failed standing prompts that named no background by adding
    `outdoors`, and 66 by `gradient background`; the library agrees (a standing full-body prompt
    fails 18.9% with no background tag, 4.3% with a plain one). Here every failed prompt that names
    no background gets each candidate in turn — plain ones that keep an empty backdrop and two
    places — so a generator rule can pick the filler that cures most and changes least. Arms
    round 4 already drew are not drawn again. The fillers that keep the picture plain are also
    tried on passed prompts that named no background, for what they cost.

    Round 4's `negative encoder` cells were drawn by an older runner, which put the negative in
    the sampler's box instead: here it is asked again, on every failed prompt and on passed ones,
    and each row records where the runner put it.
    """
    first = args.first
    design = json.load(open(os.path.join(first, "design.json"), encoding="utf-8"))
    rows = rows_of(first)
    # Round 4's background arms are reused; its `negative encoder` is not (drawn by the old runner).
    drawn = {cid for cid in (rows_of(args.fourth) if args.fourth else {}) if cid.rsplit("#", 1)[1] in BACKDROPS}
    rng = random.Random(20260930)
    cells = []

    def add(block, name, tags, unit, probe, factors, **extra):
        if f"{block}#{name}" in drawn:
            return
        c = {"id": f"{block}#{name}", "unit": unit, "block": block, "arm": "resolved", "probe": probe,
             "seed": seed_of(design["trial"], block), "text": text(tags), "key": ",".join(sorted(set(tags))),
             "factors": factors}
        c.update(extra)
        cells.append(c)

    failed, passed = [], []
    for unit, q in design["questions"].items():
        for block, prompt in q["blocks"].items():
            r = rows.get(f"{block}#whole")
            if r is None:
                continue
            full = prompt["head"] + prompt["scene"]
            (passed if r["solo"] >= SOLO else failed).append((block, unit, full))
    for block, unit, full in failed:
        if backdrop_of(full) == "none":
            for bg in BACKDROPS:
                add(block, bg, full + [bg], unit, bg, [f"+{bg}"])
        add(block, "negative encoder", full, unit, "negative encoder", [], negative=SHEET_NEGATIVE, negative_at="encoder")
    plain_passed = [p for p in passed if backdrop_of(p[2]) == "none"]
    for block, unit, full in rng.sample(plain_passed, min(len(plain_passed), args.passed)):
        for bg in ("simple background", "gradient background", "indoors"):
            add(block, bg, full + [bg], unit, f"{bg} (passed)", [f"+{bg}"])
    for block, unit, full in rng.sample(passed, min(len(passed), args.passed)):
        add(block, "negative encoder", full, unit, "negative encoder (passed)", [], negative=SHEET_NEGATIVE,
            negative_at="encoder")

    cells = interleave(cells, rng)
    design5 = {"round": 5, "first": os.path.basename(first), "trial1": design["trial"], "negative": SHEET_NEGATIVE,
               "backdrops": BACKDROPS, "questions": design["questions"]}
    rnd = json.load(open(os.path.join(first, "round.json"), encoding="utf-8"))
    d, _ = write_round(args.rounds, cells, design5, rnd["template"], rnd["width"], rnd["height"], "solo-5")
    print(json.dumps({"dir": d, "cells": len(cells), "probes": collections.Counter(c["probe"] for c in cells)},
                     ensure_ascii=False))


# ---------------------------------------------------------------------- reading

def randomisation_p(diffs):
    d = np.asarray(diffs, dtype=float)
    if len(d) == 0 or not np.any(d):
        return 1.0
    rng = np.random.default_rng(0)
    n = len(d)
    signs = ((np.arange(2 ** n)[:, None] >> np.arange(n)) & 1) * 2 - 1 if n <= 16 else rng.choice([-1, 1], size=(40000, n))
    return float(np.mean(np.abs((signs * d).mean(axis=1)) >= abs(d.mean()) - 1e-12))


def clustered(pairs):
    """(scene, whole alone, alone without) → a p over scenes, each the mean of its seeds."""
    by = collections.defaultdict(list)
    for scene, a, b in pairs:
        by[scene].append(int(b) - int(a))
    return randomisation_p([float(np.mean(v)) for v in by.values()])


def read(args):
    first, second = args.first, args.second
    d1 = json.load(open(os.path.join(first, "design.json"), encoding="utf-8"))
    r1 = rows_of(first)
    r2 = rows_of(second) if second else {}
    extra = json.load(open(os.path.join(second, "design.json"), encoding="utf-8")).get("extra", []) if second else []
    out = {}
    for unit, q in d1["questions"].items():
        done = [b for b in q["blocks"] if f"{b}#whole" in r1]
        fails = [b for b in done if r1[f"{b}#whole"]["solo"] < SOLO]
        rec = {"kind": q["kind"], "round1": {"rendered": len(done), "failed": len(fails)}, "removals": {}}
        if q["kind"] == "scene":
            prefix = unit.replace(" ", "") + "|q"
            quiet_blocks = sorted({cid.rsplit("#", 1)[0] for cid in r1 if cid.startswith(prefix)})
            pairs = [(r1.get(f"{b}#quiet"), r1.get(f"{b}#+suspects")) for b in quiet_blocks]
            pairs = [(a["solo"] < SOLO, b_["solo"] < SOLO) for a, b_ in pairs if a and b_]
            rec["sufficiency"] = {"blocks": len(pairs), "quiet_failed": sum(a for a, _ in pairs),
                                  "with_suspects_failed": sum(b_ for _, b_ in pairs),
                                  "p": randomisation_p([int(b_) - int(a) for a, b_ in pairs])}
        again = [r2[f"{b}#whole"]["solo"] >= SOLO for b in fails if f"{b}#whole" in r2]
        if again:
            rec["repeat"] = {"blocks": len(again), "alone_again": sum(again)}
        for name in q["remove_names"] + [t for t in extra if t not in q["remove_names"]]:
            pairs = []
            for b in fails:
                v = r2.get(f"{b}#-{name}")
                if v:
                    # The whole prompt failed on this seed in round 1; where it was drawn again,
                    # that drawing is the baseline.
                    w = r2.get(f"{b}#whole")
                    pairs.append((b.rsplit("|", 1)[0], bool(w and w["solo"] >= SOLO), v["solo"] >= SOLO))
            if pairs:
                rec["removals"][name] = {"blocks": len(pairs), "scenes": len({p[0] for p in pairs}),
                                         "whole_alone": sum(p[1] for p in pairs),
                                         "alone_without": sum(p[2] for p in pairs), "p": clustered(pairs)}
        out[unit] = rec
    target = os.path.join(second or first, "solo_screen.json")
    json.dump(out, open(target, "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    print(target)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--failures", required=True)
    b.add_argument("--rounds", required=True)
    b.add_argument("--template", required=True)
    b.add_argument("--width", type=int, default=1152)
    b.add_argument("--height", type=int, default=896)
    b.add_argument("--families", type=int, default=12)
    b.add_argument("--variants", type=int, default=4, help="variants per character family")
    b.add_argument("--min-failed", type=int, default=8, help="failing pictures before a variant is screened")
    b.add_argument("--cases", type=int, default=60)
    b.add_argument("--scenes", type=int, default=10, help="scenes per question")
    b.add_argument("--seeds", type=int, default=3, help="seeds per scene")
    b.add_argument("--clean", type=int, default=4, help="quiet scenes per scene question")
    f = sub.add_parser("follow")
    f.add_argument("--first", required=True, help="the round `build` made, rendered")
    f.add_argument("--rounds", required=True)
    f.add_argument("--extra", nargs="*", default=[], help="tags round 1 convicted across questions")
    i = sub.add_parser("interact")
    i.add_argument("--first", required=True, help="round 1, rendered")
    i.add_argument("--rounds", required=True)
    i.add_argument("--keep", type=float, default=0.7, help="share of a prompt's tags each mask keeps")
    i.add_argument("--target", type=int, default=96, help="masks per cluster")
    i.add_argument("--big", type=int, default=192, help="masks per cluster with --big-from failures or more")
    i.add_argument("--big-from", type=int, default=60)
    i.add_argument("--blocks", type=int, default=24, help="failed prompts per cluster")
    i.add_argument("--min-masks", type=int, default=6)
    i.add_argument("--max-masks", type=int, default=20)
    i.add_argument("--min-failed", type=int, default=4, help="failed prompts before a cluster is masked")
    i.add_argument("--passed", type=int, default=150, help="passed prompts the negative is tried on")
    m = sub.add_parser("remedy")
    m.add_argument("--first", required=True, help="round 1, rendered")
    m.add_argument("--rounds", required=True)
    m.add_argument("--lab", required=True, help="preference-lab.exe, for its --resolve")
    m.add_argument("--passed", type=int, default=80, help="passed standing prompts the cures are tried on")
    k = sub.add_parser("backdrop")
    k.add_argument("--first", required=True, help="round 1, rendered")
    k.add_argument("--fourth", default="", help="round 4, rendered: its background arms are not drawn again")
    k.add_argument("--rounds", required=True)
    k.add_argument("--passed", type=int, default=60, help="passed prompts each cure is tried on")
    r = sub.add_parser("read")
    r.add_argument("--first", required=True)
    r.add_argument("--second", default="")
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    {"build": build, "follow": follow, "interact": interact, "remedy": remedy, "backdrop": backdrop, "read": read}[args.cmd](args)


if __name__ == "__main__":
    main()
