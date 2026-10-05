"""Stage 0 of the composition screen: which composition tags fight each other, and which tags
break the composition they are asked beside. Read from the library, nothing rendered.

Composition is three kinds of tag, and a picture can carry one of each and more: where the camera
stands (`from above`, `from side`, `from behind`, `dutch angle`), how much of the figure it takes
(`close-up`, `upper body`, `cowboy shot`, `full body`, `feet out of frame`) and what it is about
(`ass focus`, `foot focus`). `from above, from side, close-up` is one camera; `from above, from
below` is two. The vocabulary is the lexicon's `composition` component (less the garments it
misfiles as `cropped …`), plus composition tags the lexicon does not know yet, plus gaze
(`looking back`, `looking at viewer`), which a view can contradict.

Three measurements:

1. **Can they be in one picture?** Over every tagged picture, how often the tagger saw two
   composition tags together, against how often independence predicts (lift). A pair real
   pictures never show together (`from_above` and `from_below`) is a candidate conflict; a pair
   they show together freely (`from_above` and `from_side`) is not. Tagger-visible tags only.
2. **Does asking for B lose A?** Over prompts asking for one girl alone: a composition A is
   *lost* when the tagger does not see it — or, for a shot size, when the picture came out wider
   than asked (the tagger reads most portraits as `upper_body`, so a tight shot is held only to not
   being wide), or for `full body` narrower. For each B asked beside A (another composition tag or
   any other tag), the Mantel–Haenszel odds ratio of losing A with B against without, over strata
   of the same checkpoint and character preset; and the same for a failed cast (not one girl
   alone). Benjamini–Hochberg over everything tested.
3. Every tag's body region, from the lexicon (`preference-lab --lexicon`), so a part tag can be
   read as "in the part the frame leaves out".

Writes `framing.json`.
"""
import argparse
import collections
import json
import math
import os
import sqlite3
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from library_conflicts import someone_else  # noqa: E402

SEE = 0.35
GENERIC = {"1girl", "solo"}
MIN_WITH = 25

SHOTS = ["close-up", "portrait", "upper body", "cowboy shot", "full body", "lower body", "wide shot", "very wide shot",
         "head out of frame", "feet out of frame", "eyes out of frame", "out of frame", "cropped legs", "cropped torso",
         "cropped shoulders", "cropped arms", "cut-in"]
VIEWS = ["from above", "from below", "from behind", "from side", "from outside", "straight-on", "dutch angle", "profile",
         "facing away", "facing to the side", "upside-down", "sideways", "pov", "selfie", "mirror selfie",
         "foreshortening", "fisheye", "perspective", "vanishing point"]
FOCUS = ["ass focus", "foot focus", "crotch focus", "back focus", "pussy focus", "armpit focus", "hip focus", "breast focus",
         "navel focus", "mouth focus", "stomach focus", "thigh focus", "footwear focus", "neck focus", "eye focus",
         "hand focus", "leg focus"]
GAZE = ["looking at viewer", "looking back", "looking to the side", "looking down", "looking up", "looking away"]
KINDS = {**{t: "shot" for t in SHOTS}, **{t: "view" for t in VIEWS}, **{t: "focus" for t in FOCUS},
         **{t: "gaze" for t in GAZE}}
MISFILED = {"cropped shirt", "cropped jacket", "cropped hoodie", "cropped sweater", "cropped leotard", "cropped vest",
            "cropped top", "character profile", "sitting sideways", "reflection focus", "pov doorway", "pov across bed",
            "pov bullying"}

# Shot sizes are held to not coming out wider (or, for full body, narrower) than asked.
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


def mh(strata):
    """Mantel–Haenszel odds ratio and its test, strata of (a, b, c, d) =
    (event & with, no event & with, event & without, no event & without)."""
    num = den = var = a_sum = e_sum = 0.0
    for a, b, c, d in strata:
        n = a + b + c + d
        if n < 2 or (a + b) == 0 or (c + d) == 0:
            continue
        num += a * d / n
        den += b * c / n
        m1, m0, n1, n0 = a + c, b + d, a + b, c + d
        a_sum += a
        e_sum += n1 * m1 / n
        var += n1 * n0 * m1 * m0 / (n * n * (n - 1))
    orr = (float("inf") if num > 0 else 1.0) if den == 0 else num / den
    z = (a_sum - e_sum) / math.sqrt(var) if var > 0 else 0.0
    return orr, z, math.erfc(abs(z) / math.sqrt(2))


def bh(tests, keys):
    ps = sorted((t[f"{k}_p"], i, k) for i, t in enumerate(tests) for k in keys)
    m, prev = len(ps), 1.0
    qs = [0.0] * m
    for rank in range(m - 1, -1, -1):
        prev = min(prev, ps[rank][0] * m / (rank + 1))
        qs[rank] = prev
    for (p, i, k), q in zip(ps, qs):
        tests[i][f"{k}_q"] = q


def regions(lab, tags):
    with tempfile.TemporaryDirectory() as tmp:
        src, dst = os.path.join(tmp, "tags.txt"), os.path.join(tmp, "out.jsonl")
        open(src, "w", encoding="utf-8").write("\n".join(tags))
        subprocess.run([lab, "--lexicon", src, dst], check=True, stdout=subprocess.DEVNULL)
        return {r["tag"]: r for r in (json.loads(l) for l in open(dst, encoding="utf-8"))}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--requests", required=True)
    ap.add_argument("--tagged", required=True)
    ap.add_argument("--lab", required=True, help="preference-lab.exe, for --lexicon")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")

    db = sqlite3.connect(f"file:{args.tagged}?mode=ro", uri=True)
    vocab = [n for (n,) in db.execute("SELECT name FROM vocab ORDER BY idx")]
    ix = {n: str(i) for i, n in enumerate(vocab)}

    # ---- the prompts
    asked, counts = {}, collections.Counter()
    for line in open(args.requests, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        tags = set(o["tags"])
        if "1girl" not in tags or someone_else({t.replace(" ", "_") for t in tags}):
            continue
        character = frozenset(o["character"]) & tags
        asked[o["file"]] = (tags - GENERIC, f"{o['model']}|{','.join(sorted(character))}")
        counts.update(tags - GENERIC)

    lex = regions(args.lab, [t for t, n in counts.items() if n >= MIN_WITH])
    composition = [t for t in KINDS if t not in MISFILED]
    composition += sorted(t for t, r in lex.items() if r["component"] == "composition" and t not in KINDS
                          and t not in MISFILED)
    visible = [t for t in composition if t.replace(" ", "_") in ix]

    # ---- 1. co-detection over every tagged picture
    seen_sets, N = [], 0
    vis_ix = {t: ix[t.replace(" ", "_")] for t in visible}
    single = collections.Counter()
    joint = collections.Counter()
    per_file = {}
    for path, probs in db.execute("SELECT path, probs FROM tagged"):
        s = json.loads(probs)
        N += 1
        on = [t for t, i in vis_ix.items() if s.get(i, 0.0) >= SEE]
        single.update(on)
        for i in range(len(on)):
            for j in range(i + 1, len(on)):
                joint[tuple(sorted((on[i], on[j])))] += 1
        if path in asked:
            per_file[path] = s
    codetect = []
    for i, a in enumerate(visible):
        for b in visible[i + 1:]:
            na, nb = single[a], single[b]
            if na < 30 or nb < 30:
                continue
            nab = joint[tuple(sorted((a, b)))]
            expected = na * nb / N
            codetect.append({"a": a, "b": b, "seen_a": na, "seen_b": nb, "together": nab,
                             "expected": expected, "lift": nab / expected if expected else None})

    # ---- 2. does asking B lose A?
    def lost(a, s):
        see = lambda t: s.get(ix.get(t, "-"), 0.0) >= SEE
        if a in WIDER:
            return any(see(t) for t in WIDER[a])
        if a in NARROWER:
            return not see(a.replace(" ", "_")) and any(see(t) for t in NARROWER[a])
        return not see(a.replace(" ", "_"))

    measurable = [a for a in composition if a in WIDER or a in NARROWER or a in visible]
    tests, base = [], {}
    for a in measurable:
        ps = [(tags, stratum, lost(a, per_file[f]), per_file[f].get(ix["solo"], 0.0) < 0.5)
              for f, (tags, stratum) in asked.items() if a in tags and f in per_file]
        if len(ps) < 30:
            continue
        base[a] = {"kind": KINDS.get(a, "other"), "pictures": len(ps), "lost": sum(p[2] for p in ps) / len(ps),
                   "not_solo": sum(p[3] for p in ps) / len(ps)}
        by = collections.defaultdict(list)
        for p in ps:
            by[p[1]].append(p)
        beside = collections.Counter(t for p in ps for t in p[0] if t != a)
        for b, k in beside.items():
            if k < MIN_WITH or k > 0.6 * len(ps):
                continue
            sl, ss = [], []
            for group in by.values():
                w = [p for p in group if b in p[0]]
                wo = [p for p in group if b not in p[0]]
                if w and wo:
                    sl.append((sum(p[2] for p in w), sum(not p[2] for p in w), sum(p[2] for p in wo), sum(not p[2] for p in wo)))
                    ss.append((sum(p[3] for p in w), sum(not p[3] for p in w), sum(p[3] for p in wo), sum(not p[3] for p in wo)))
            if sum(x[0] + x[1] for x in sl) < MIN_WITH:
                continue
            w_all = [p for p in ps if b in p[0]]
            ol, zl, pl = mh(sl)
            os_, zs, ps_ = mh(ss)
            r = lex.get(b, {})
            tests.append({"a": a, "b": b, "b_kind": KINDS.get(b, "composition" if b in composition else "other"),
                          "b_region": r.get("region"), "b_component": r.get("component"), "with": len(w_all),
                          "lost_with": sum(p[2] for p in w_all) / len(w_all), "lost_or": ol, "lost_z": zl, "lost_p": pl,
                          "not_solo_with": sum(p[3] for p in w_all) / len(w_all), "not_solo_or": os_,
                          "not_solo_z": zs, "not_solo_p": ps_})
    bh(tests, ["lost", "not_solo"])

    out = {"composition": [{"tag": t, "kind": KINDS.get(t, "composition"), "library": counts.get(t, 0),
                            "tagger": t in visible} for t in composition],
           "base": base, "codetect": codetect, "tests": tests,
           "regions": {t: r["region"] for t, r in lex.items() if r["region"] not in ("none",)}}
    json.dump(out, open(args.out, "w", encoding="utf-8"), ensure_ascii=False, indent=1)

    print(f"{len(composition)} composition tags ({len(visible)} the tagger sees); {N} pictures; "
          f"{len(asked)} one-girl prompts")
    print("\n-- composition kept when asked (base rates)")
    for a, v in sorted(base.items(), key=lambda kv: -kv[1]["pictures"]):
        print(f"   {a:20s} {v['kind']:6s} n={v['pictures']:6d} lost {v['lost']:.0%} not solo {v['not_solo']:.0%}")
    print("\n-- pairs real pictures almost never show together (lift < 0.2, expected >= 10)")
    for c in sorted([c for c in codetect if c["expected"] >= 10 and c["lift"] < 0.2], key=lambda c: c["lift"])[:40]:
        print(f"   {c['a']} × {c['b']}: together {c['together']} vs {c['expected']:.0f} expected (lift {c['lift']:.2f})")
    print("\n-- pairs shown together freely (lift > 2, together >= 50)")
    for c in sorted([c for c in codetect if c["together"] >= 50 and c["lift"] > 2], key=lambda c: -c["lift"])[:25]:
        print(f"   {c['a']} × {c['b']}: together {c['together']} (lift {c['lift']:.1f})")
    lose = sorted([t for t in tests if t["lost_q"] < 0.05 and t["lost_z"] > 0], key=lambda t: -t["lost_z"])
    comp_pairs = [t for t in lose if t["b_kind"] != "other"]
    part_pairs = [t for t in lose if t["b_kind"] == "other"]
    print(f"\n-- asking B loses A (q<0.05): {len(comp_pairs)} composition × composition, {len(part_pairs)} composition × other")
    for t in comp_pairs[:40]:
        print(f"   {t['a']:18s} lost beside {t['b']:22s} n={t['with']:5d} lost {t['lost_with']:.0%} (base {base[t['a']]['lost']:.0%}) OR {t['lost_or']:.1f}")
    print("   ...")
    for t in part_pairs[:40]:
        print(f"   {t['a']:18s} lost beside {t['b'][:22]:22s} [{t['b_region']}] n={t['with']:5d} lost {t['lost_with']:.0%} (base {base[t['a']]['lost']:.0%}) OR {t['lost_or']:.1f}")


if __name__ == "__main__":
    main()
