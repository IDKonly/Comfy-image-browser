"""The comparison round (v3 vs what runs now), planned once, rendered by the job queue, read from the store.

Arms, every slot drawn on one seed in all of them (a slot is one girl, or a girl and a boy):
  app      the app's recombiner with the user's settings (one-girl slots only: the app makes no pair prompts)
  v22      the v2.2 generator (multicast/treegen.py), one prompt
  v22s     v2.2, the best of N candidates by the risk model (selection only)
  v3       the v3 generator (plan + content model + scene compiler), one prompt
  v3s      v3, the best of N candidates
Round 2 (2026-10-14) adds
  v3c      v3 with character cards (characters.py: glasses, ribbons, a custom character's whole block) and the
           best of N among candidates of the same rating (r1's selection drifted to SFW: 12% -> 7% NSFW solo)
and `--seeds v3c:2` draws an arm's prompt on more seeds, so a picture judge can be tried afterwards (keep the
better of two by its score, and see what the user's sorting says of that choice).
Round 4 (2026-10-16) compares content models, each inside the production generator (produce.py, r3's v3e):
  m0       the model r1-r3 measured (tag screening only, lm_20261015_1422)
  m1       retrained on the user's folders (_Keep + tag screening), continued until held-out loss stopped falling
  m2       m1's lines after pretraining on the rest of the library, with <given> blocks for required tags
  m3       m2 plus Danbooru bridging posts as pretraining lines (tags the library never wrote)
and every slot (cast, seed, condition) is drawn by all four: `free` (no required tag), `known` (one required tag
the user's folders write), `new` (one required tag only the Danbooru posts write): plan_models().
Every prompt is finished the same way (finalize.py: the loop's adopted rules, the body's rules, the tag
policy), so the arms differ only in what made the prompt and whether it was chosen among others.

Pictures go to `auto screening/v3eval/<round>` under names that do not say the arm, mixed, so the user's
sorting in the feed is blind; the store keeps which is which.

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.evalround plan --round r1 --slots 400
    ... -m v3.evalround plan --round r2 --slots 300 --arms v3s,v3c --seeds v3c:2
    python -m v3.jobs work --kinds render         (system Python; resumable)
    python v3\\jobs.py work --kinds tag           (ComfyUI's Python, GPU)
    python -m v3.evalround read --round r1 [--upto e0123456789.png]
"""
import argparse
import collections
import json
import math
import os
import random
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
EXP = os.path.normpath(os.path.join(TOOLS, "..", "experiments"))
sys.path[:0] = [TOOLS, os.path.join(EXP, "multicast"), os.path.join(EXP, "autoloop")]
from v3.store import DATA, batch, connect, sha1, tags_of  # noqa: E402
from v3.jobs import enqueue  # noqa: E402

OUT = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output"
N_CANDIDATES = 8
DUAL = 0.5           # v3d's price weight (a2_select: 0.5 kept TV 0.010-0.015 at fail .026-.030)
RECENT = 30          # a character used within this many slots of an arm counts against a candidate
_LAB_NEW = os.path.normpath(os.path.join(EXP, "preference-lab", "target", "release", "preference-lab.exe"))
_LAB_TEST = os.path.normpath(os.path.join(TOOLS, "..", "target_test", "release", "preference-lab.exe"))
LAB = _LAB_NEW if os.path.exists(_LAB_NEW) else (_LAB_TEST if os.path.exists(_LAB_TEST) else _LAB_NEW)


def folder(rnd):
    return os.path.join(OUT, "auto screening", "v3eval", rnd)


def app_prompts(n, seed):
    """n prompts from the app's recombiner with the week1 run's settings (its `app settings` mode)."""
    week1 = os.path.join(os.environ.get("APPDATA") or os.path.expanduser("~"), "com.kill9.comfyview", "preference-lab", "autoloop", "week1")
    meta = json.load(open(os.path.join(week1, "meta.json"), encoding="utf-8"))
    s = meta["settings"]
    import autoloop_real as R
    lines = R.library_lines()
    with tempfile.TemporaryDirectory() as tmp:
        src, opts, out = (os.path.join(tmp, x) for x in ("src.txt", "o.json", "out.jsonl"))
        open(src, "w", encoding="utf-8").write("\n".join(lines))
        o = {"count": n * 2, "seed": seed, "vary": s.get("vary", []), "pinPolicy": s.get("pinPolicy", "occluderWins"),
             "independentDonors": s.get("independentDonors", False), "conflictsEnabled": s.get("conflictsEnabled", True),
             "disabledRules": s.get("disabledRules", []), "enabledExtraRules": s.get("enabledExtraRules", []),
             "dedupeCorpus": True, "replaceUnclassified": s.get("replaceUnclassified", False), "keepQuality": False,
             "excludeTags": [t.strip() for t in s.get("excludeTags", "").split(",") if t.strip()],
             "excludeContains": R.DISLIKE_WORDS, "excludeExceptions": [":|"]}
        json.dump(o, open(opts, "w", encoding="utf-8"))
        subprocess.run([R.LAB, "--recombine", src, opts, out], check=True, stdout=subprocess.DEVNULL)
        made = [R.tags_of(json.loads(l)["text"]) for l in open(out, encoding="utf-8")]
    made = [T for T in made if R.alone(T) and not R.descriptive(T)]
    return made[:n]


FRAMING = {"full body", "cowboy shot", "upper body", "lower body", "portrait", "close-up", "feet out of frame",
           "head out of frame", "lower body focus", "wide shot", "very wide shot"}
FEET = re.compile(r"\b(feet|foot|toes|toenails|soles|shoes?|boots?|sandals|heels|socks|barefoot|kneehighs|"
                  r"thighhighs|legwear|pantyhose|ankle)\b")


def cue(T):
    """`cowboy shot` after `standing` when the prompt frames nothing and shows no feet (a frame cut above the knee
    would hide them: multicast/body.py FRAME_OUT)."""
    if "standing" not in T or FRAMING & set(T) or any(FEET.search(t) for t in T):
        return T
    i = T.index("standing")
    return T[:i + 1] + ["cowboy shot"] + T[i + 1:]


def her(T):
    """A prompt's character, for the diversity check: its named character tag, if any."""
    from genders import danbooru_dict
    cat, _ = danbooru_dict()
    return next((t for t in T if cat.get(t) == 4), None)


def plan(args):
    from finalize import finalize
    from treegen import TreeGen
    from v3.gen import Gen
    from v3.risk import Risk
    rng = random.Random(f"eval-{args.round}")
    risk = Risk()
    want = args.arms.split(",")
    seeds = {a: int(n) for a, n in (x.split(":") for x in args.seeds.split(",") if x)}
    tg = {c: TreeGen(random.Random(f"eval-tg-{c}-{args.round}"), c) for c in ("solo", "pair")}         if {"v22", "v22s"} & set(want) else None
    # on the CPU: the planner must not hold video memory while ComfyUI draws (2026-10-13)
    g3 = Gen(random.Random(f"eval-v3-{args.round}"), device="cpu")
    g3.cards = None                     # r1's v3: no character cards
    g3c = Gen(random.Random(f"eval-v3c-{args.round}"), device="cpu") if "v3c" in want else None
    g3e = None
    if "v3e" in want:
        g3e = Gen(random.Random(f"eval-v3e-{args.round}"), device="cpu")
        g3e.cards = None
    apps = app_prompts(args.slots // 2 + 10, rng.randrange(1 << 30)) if "app" in want else []
    recent = collections.defaultdict(collections.deque)

    def best(arm, make):
        cands = [finalize(make()) for _ in range(N_CANDIDATES)]

        def score(T):
            r = risk.score(T)
            u = (1 - r["fail"]) * (1 - r["trash"])
            return u * (0.5 if her(T) in recent[arm] else 1.0)
        return max(cands, key=score)

    # v3d (review 2026-10-14, POC a2_select): the best of N with an online price on what the choice drifts from
    # (rating, hand load, garments, a place): lambda * log(p*/p^) towards the generator's own mix (each slot's
    # first candidate). Offline it kept 84% of best8's risk cut at a sixth of its drift.
    # The girl+boy rating is left free (user, 2026-10-14: no more SFW girl+boy scenes than the choice leaves).
    # v3e: v3d with the girl+boy picture risk read from the scene's structure (risk.PairRisk) instead of tags.
    seen_c = collections.defaultdict(collections.Counter)
    natural = collections.defaultdict(collections.Counter)
    n_slot = collections.Counter()
    pair_risk = None
    if "v3e" in want:
        from v3.risk import PairRisk
        pair_risk = PairRisk()

    def mix(T, rating, cast):
        from plausible import is_place
        from v3.risk import load_features
        L = load_features(T)
        m = {("hands", min(int(round(L[1] * 4)), 2)), ("garments", min(int(round(L[2] * 4)), 3)),
             ("place", any(is_place(t) for t in T))}
        return m if cast == "pair" else m | {("rating", rating)}

    def best_dual(arm, cast, structural=False):
        g = g3e if arm == "v3e" else g3
        cands = []
        for _ in range(N_CANDIDATES):
            T = finalize(g.one(cast))
            cands.append((T, mix(T, g.last["plan"]["rating"], cast)))
        key = (arm, cast)
        natural[key].update(cands[0][1])
        i = n_slot[key]

        def score(c):
            T, m = c
            r = risk.score(T)
            trash = pair_risk.score(T) if structural and cast == "pair" else r["trash"]
            v = math.log(max((1 - r["fail"]) * (1 - trash), 1e-6)) + (math.log(0.5) if her(T) in recent[arm] else 0)
            for kv in m:
                v += DUAL * math.log(((natural[key][kv] + 1) / (i + 2)) / ((seen_c[key][kv] + 1) / (i + 2)))
            return v
        T, m = max(cands, key=score)
        seen_c[key].update(m)
        n_slot[key] += 1
        return T

    def note(arm, T):
        h = her(T)
        if h:
            recent[arm].append(h)
            if len(recent[arm]) > RECENT:
                recent[arm].popleft()

    con = connect()
    os.makedirs(folder(args.round), exist_ok=True)
    n_jobs = 0
    for k in range(args.slots):
        cast = "solo" if k % 2 == 0 else "pair"
        seed = rng.getrandbits(48)
        arms = {
            "v22": lambda: finalize(tg[cast].plausible_one()),
            "v22s": lambda: best("v22s", tg[cast].plausible_one),
            "v3": lambda: finalize(g3.one(cast)),
            "v3s": lambda: best("v3s", lambda: g3.one(cast)),
            "v3c": lambda: (lambda r: best("v3c", lambda: g3c.one(cast, r)))(g3c.plan(cast)["rating"]),
            "v3d": lambda: best_dual("v3d", cast),
            "v3e": lambda: best_dual("v3e", cast, structural=True),
        }
        prompts = {a: f() for a, f in arms.items() if a in want}
        if "v3k" in want and "v3s" in prompts:
            # the `standing` cue (review 2026-10-14, poc/a4: standing + cowboy shot 6.5% thrown out against 16.1%):
            # v3s's prompt with `cowboy shot` after `standing`, drawn only where that changes the prompt
            T = cue(prompts["v3s"])
            if T != prompts["v3s"]:
                prompts["v3k"] = T
        if cast == "solo" and apps:
            prompts["app"] = finalize(apps.pop())
        with batch(con):
            for arm, T in prompts.items():
                note(arm, T)
                text = ", ".join(T)
                for j in range(seeds.get(arm, 1)):
                    # the first seed is the slot's (shared by every arm); more seeds follow from it
                    sd = seed if j == 0 else (seed + j * 7919) % (1 << 48)
                    name = "e" + sha1(args.round, k, arm, *([j] if j else []))[:10]
                    payload = {"round": args.round, "slot": k, "cast": cast, "arm": arm, "seed": sd, "draw": j,
                               "text": text, "name": name, "folder": folder(args.round)}
                    enqueue(con, "render", (args.round, k, arm, *([j] if j else [])), payload)
                    n_jobs += 1
                    if rng.random() < args.repeats:
                        # the same picture again under another name (a seed draws the same pixels): the user's
                        # consistency within the round (review 2026-10-14: duplicates + Gwet's AC1)
                        dup = dict(payload, arm="dup", dup_of=name, name="e" + sha1(args.round, k, arm, j, "dup")[:10])
                        enqueue(con, "render", (args.round, k, arm, j, "dup"), dup)
                        n_jobs += 1
        if k % 20 == 0:
            print(f"slot {k}: {n_jobs} jobs", flush=True)
    if args.standing:
        n_jobs += standing(args, con, rng, finalize)
    if args.anchors:
        anchors(args, con)
    print(n_jobs, "render jobs queued for", folder(args.round))


MODEL_ARMS = ("m0", "m1", "m2", "m3")
CONDS = ("free", "free", "known", "new")          # per cast: half free, a quarter each with a required tag
KNOWN = (30, 1500)                                # a known required tag: written in this many of the cast's lines
NEW_MIN = 5                                       # a new one: in at least this many of the cast's bridging posts


def model_dirs():
    """r4's content models by what they were built from (their folders move as each is swapped in); the latest
    folder of each kind, sandboxes aside."""
    import glob
    found = {}
    for d in glob.glob(os.path.join(DATA, "lm*")):
        ck, cp = os.path.join(d, "ckpt.pt"), os.path.join(d, "corpus.json")
        if "sandbox" in d or not (os.path.exists(ck) and os.path.exists(cp)):
            continue
        with open(cp, encoding="utf-8") as f:
            src = json.load(f).get("source")
        arm = "m0" if src is None else "m3" if src.get("extra") else "m2" if src.get("pretrain_requests") else "m1"
        if arm not in found or os.path.getmtime(ck) > found[arm][1]:
            found[arm] = (d, os.path.getmtime(ck))
    return {a: d for a, (d, _) in found.items()}


def must_pools(P):
    """The required tags a slot may draw, by cast. known: written by the user's folders (m1's own lines) in KNOWN
    lines of the cast, in every model's vocabulary; new: a Danbooru bridging tag no model but m3 has, in NEW_MIN
    posts of the cast. Neither a character's own step (her: hair, eyes, the name), nor what a model never writes."""
    g1, g3 = P["m1"].gen, P["m3"].gen

    def counts(g, pre):
        n, step = collections.defaultdict(collections.Counter), collections.defaultdict(collections.Counter)
        for L in g.lines:
            if bool(L.get("pre")) != pre:
                continue
            for t, st in zip(L["tags"], L["steps"]):
                n[L["cast"]][t] += 1
                step[t][st] += 1
        return n, {t: c.most_common(1)[0][0] for t, c in step.items()}

    def ok(g, t):
        return t in g.ix and not g.never[g.ix[t]] and t not in ("1girl", "1boy", "solo", "hetero")
    n1, s1 = counts(g1, False)
    n3, s3 = counts(g3, True)
    bridge = json.load(open(os.path.join(DATA, "danbooru_bridge.json"), encoding="utf-8"))
    new = set(bridge["new_tags"])
    pools = {}
    for cast in ("solo", "pair"):
        pools[("known", cast)] = sorted(t for t, c in n1[cast].items() if KNOWN[0] <= c <= KNOWN[1] and s1[t] != 0
                                        and all(ok(p.gen, t) for p in P.values()))
        pools[("new", cast)] = sorted(t for t, c in n3[cast].items() if t in new and c >= NEW_MIN and s3[t] != 0
                                      and ok(g3, t) and not any(t in P[a].gen.ix for a in ("m0", "m1", "m2")))
    return pools


def plan_models(args):
    """Round 4: the four content models (MODEL_ARMS) inside the production generator, every slot drawn by all four
    on one seed with one condition (CONDS) and the same required tag."""
    from v3.produce import Producer
    dirs = model_dirs()
    want = [a for a in args.arms.split(",") if a in MODEL_ARMS]
    lost = [a for a in want if a not in dirs]
    if lost:
        sys.exit(f"no model folder for {', '.join(lost)}: {dirs}")
    for a in want:
        print(a, dirs[a], flush=True)
    # no persisted mix: each arm's price starts from nothing, as for all of them
    P = {a: Producer(random.Random(f"eval-{a}-{args.round}"), state=None, model_dir=dirs[a]) for a in want}
    pools = must_pools(P)
    for (cond, cast), pool in sorted(pools.items()):
        print(f"required tags {cond} {cast}: {len(pool)}", flush=True)
    json.dump({"models": dirs, "pools": {f"{c} {k}": v for (c, k), v in pools.items()}},
              open(os.path.join(DATA, f"models_{args.round}.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    rng = random.Random(f"eval-{args.round}")
    con = connect()
    os.makedirs(folder(args.round), exist_ok=True)
    done = {json.loads(pl)["slot"] for pl, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (args.round,))}
    n_jobs = 0
    for k in range(args.slots):
        cast = "solo" if k % 2 == 0 else "pair"
        cond = CONDS[(k // 2) % len(CONDS)]
        seed = rng.getrandbits(48)
        must = [rng.choice(pools[(cond, cast)])] if cond != "free" else []
        if k in done:
            continue                       # planned before a restart (the draws above keep later slots the same)
        rows = []
        for a in want:
            T = P[a].one(cast, must=must)
            rows.append((a, T, list(P[a].short)))
        with batch(con):
            for a, T, short in rows:
                name = "e" + sha1(args.round, k, a)[:10]
                payload = {"round": args.round, "slot": k, "cast": cast, "arm": a, "seed": seed, "draw": 0,
                           "text": ", ".join(T), "name": name, "folder": folder(args.round), "cond": cond,
                           "must": must, "short": short}
                enqueue(con, "render", (args.round, k, a), payload)
                n_jobs += 1
                if random.Random(f"dup-{args.round}-{k}-{a}").random() < args.repeats:
                    dup = dict(payload, arm="dup", dup_of=name, name="e" + sha1(args.round, k, a, "dup")[:10])
                    enqueue(con, "render", (args.round, k, a, "dup"), dup)
                    n_jobs += 1
        if k % 20 == 0:
            print(f"slot {k}: {n_jobs} jobs", flush=True)
    if args.anchors and not os.path.exists(os.path.join(DATA, f"anchors_{args.round}.json")):
        anchors(args, con)
    print(n_jobs, "render jobs queued for", folder(args.round), flush=True)


def standing(args, con, rng, finalize):
    """The `standing` cue as a paired test: library one-girl prompts with `standing` that the cue changes, each
    drawn as written (stand0) and with the cue (stand1) on one seed. v3's own prompts seldom stand (3%), so the
    library supplies them."""
    import autoloop_real as R
    lines = [R.tags_of(l) for l in R.library_lines()]
    pool = []
    for T in lines:
        if "standing" not in T or R.descriptive(T):
            continue
        F = finalize(T)
        if "standing" in F and cue(F) != F:
            pool.append(F)
    pick = random.Random(f"standing-{args.round}").sample(pool, min(args.standing, len(pool)))
    n = 0
    with batch(con):
        for i, T in enumerate(pick):
            seed = rng.getrandbits(48)
            for arm, U in (("stand0", T), ("stand1", cue(T))):
                name = "e" + sha1(args.round, "standing", i, arm)[:10]
                enqueue(con, "render", (args.round, "standing", i, arm),
                        {"round": args.round, "slot": 1000 + i, "cast": "solo", "arm": arm, "seed": seed, "draw": 0,
                         "text": ", ".join(U), "name": name, "folder": folder(args.round)})
                n += 1
    print(f"standing test: {len(pick)} prompts of {len(pool)} eligible, {n} jobs")
    return n


def anchors(args, con):
    """Pictures the user sorted in earlier rounds, copied into this round under new names (half of them thrown
    out then, half kept, the ones the picture judge found hardest): the user's consistency across rounds."""
    import shutil
    from v3.picjudge import PicJudge
    pj = PicJudge()
    rows = con.execute("""SELECT r.id, r.file, p.text, t.tags, l.value FROM render r JOIN prompt p ON p.id = r.prompt_id
                          JOIN tagger t ON t.render_id = r.id JOIN label l ON l.render_id = r.id AND l.source = 'user:eval'
                          WHERE r.source LIKE 'eval:%' AND r.source NOT LIKE ?""", (f"eval:{args.round}:%",)).fetchall()
    from v3.jobs import moved
    rng = random.Random(f"anchors-{args.round}")
    scored = [(abs(pj.score(json.loads(tg), tags_of(text)) - 0.5), rid, moved(con, {"file": f, "render": rid}), lab)
              for rid, f, text, tg, lab in rows]
    out = {}
    for want in ("trash", "pass"):
        pool = sorted(x for x in scored if x[3] == want and os.path.exists(x[2]))[: args.anchors * 2]
        for _, rid, f, lab in rng.sample(pool, min(len(pool), args.anchors // 2)):
            name = "e" + sha1(args.round, "anchor", rid)[:10] + ".png"
            shutil.copyfile(f, os.path.join(folder(args.round), name))
            out[name] = {"render": rid, "label": lab}
    json.dump(out, open(os.path.join(DATA, f"anchors_{args.round}.json"), "w"), indent=0)
    print(len(out), "anchor pictures copied in")


def read(args):
    """Per arm and cast. judge: the tagger sees split views or a second girl. partner: a pair picture with no man
    seen (the user cannot know the prompt wanted one). text: a watermark, signature or address (speech bubbles and
    sound effects are allowed). trash / keep: the user's blind sorting (_Trash = drawn wrong or not worth keeping,
    _Keep = wanted). acc: of the character's accessories the prompt writes (its card: glasses, ribbons), the share
    the tagger sees. An arm drawn on more seeds shows each draw (`v3c#2`) and `v3c:best`, the draw the picture
    judge (picjudge.py) scores lower. --upto FILE counts only the pictures made up to that one, when the sorting
    stopped there."""
    import numpy as np
    from v3.store import tags_of
    con = connect()
    VIEWS = ["multiple_views", "comic", "split_screen", "4koma", "collage", "reference_sheet", "variations",
             "multiple_drawings", "2koma", "3koma", "inset"]
    GIRLS2 = ["2girls", "3girls", "multiple_girls"]
    MAN = ["1boy", "2boys", "multiple_boys", "hetero"]
    TEXT = ["watermark", "signature", "artist_name", "web_address", "patreon_username", "twitter_username", "logo"]
    ON = 0.35
    d = folder(args.round)
    trashed, kept = (set(os.listdir(x)) if os.path.isdir(x) else set() for x in (os.path.join(d, "_Trash"), os.path.join(d, "_Keep")))
    rows = con.execute("SELECT r.id, r.source, r.file, r.made, p.text, t.tags FROM render r JOIN prompt p ON p.id = r.prompt_id "
                       "LEFT JOIN tagger t ON t.render_id = r.id WHERE r.source LIKE ?", (f"eval:{args.round}:%",)).fetchall()
    if args.upto:
        stop = next((m for _, _, f, m, _, _ in rows if os.path.basename(f) == os.path.basename(args.upto)), None)
        if stop is None:
            sys.exit(f"{args.upto} is not a picture of round {args.round}")
        rows = [r for r in rows if r[3] <= stop]
    jobs = {}
    for pl, in con.execute("SELECT payload FROM job WHERE kind = 'render'"):
        p = json.loads(pl)
        if p["round"] == args.round:
            jobs[p["name"] + ".png"] = p
    from v3.characters import KB as CARDS, Cards
    cards = Cards() if os.path.exists(CARDS) else None
    judge = None
    if any(p.get("draw") for p in jobs.values()):
        from v3.picjudge import PicJudge
        judge = PicJudge()
    tagger_names = set()
    if any(p.get("must") for p in jobs.values()):
        import csv
        from v3.tagger import MODELS, NAME
        tagger_names = {row["name"] for row in csv.DictReader(open(os.path.join(MODELS, NAME + ".csv"), encoding="utf-8"))}
    by = collections.defaultdict(list)
    drawn = collections.defaultdict(list)          # (arm, cast, slot) -> its draws
    for rid, src, f, made, text, tags in rows:
        _, _, arm, cast = src.split(":")
        seen = json.loads(tags) if tags else None
        T = tags_of(text)

        def any_of(names):
            return None if seen is None else int(max([seen.get(t, 0) for t in names] + [0]) >= ON)
        name = os.path.basename(f)
        p = jobs.get(name, {})
        # the character's accessories (its card's, written in this prompt): drawn or not
        acc = None
        c = cards.match(T) if cards else None
        if c is not None and seen is not None:
            mark = set(c["items"]) | set((c.get("danbooru") or {}).get("signature", {}))
            items = [t for t in cards.belongs(c, T) if t in mark]
            if items:
                acc = float(np.mean([seen.get(t.replace(" ", "_"), 0) >= ON for t in items]))
        r = {"judge": any_of(VIEWS + GIRLS2), "partner": None if cast != "pair" or seen is None else 1 - any_of(MAN),
             "text": any_of(TEXT), "trash": int(name in trashed), "keep": int(name in kept), "n": len(T),
             "acc": acc, "pj": judge.score(seen, T) if judge and seen is not None else None}
        if p.get("must"):
            # r4: the required tag kept in the prompt, and drawn (the tagger reads it; tags it cannot read: none)
            r["kept"] = int(all(t in T for t in p["must"]))
            readable = [t for t in p["must"] if t.replace(" ", "_") in tagger_names]
            r["shown"] = (None if seen is None or not readable or not r["kept"] else
                          float(np.mean([seen.get(t.replace(" ", "_"), 0) >= ON for t in readable])))
        r["cond"], r["slot"] = p.get("cond"), p.get("slot")
        drawn[(arm, cast, p.get("slot"))].append((p.get("draw", 0), r))
        by[(arm if not p.get("draw") else f"{arm}#{p['draw'] + 1}", cast)].append(r)
    if judge:
        # the better of an arm's draws by the picture judge: what keeping one of two would give
        for (arm, cast, slot), D in drawn.items():
            if len(D) > 1 and all(r["pj"] is not None for _, r in D):
                by[(f"{arm}:best", cast)].append(min(D, key=lambda x: x[1]["pj"])[1])

    def mean(R, k):
        v = [r[k] for r in R if r[k] is not None]
        return f"{np.mean(v):.3f}" if v else "  -  "
    agreement(args, jobs, trashed, rows)
    by = {k: v for k, v in by.items() if k[0] != "dup"}
    cols = ["judge", "partner", "text", "trash", "keep", "acc"]
    print(f"{'arm':6s} {'cast':5s} {'n':>5s} " + " ".join(f"{c:>7s}" for c in cols) + f" {'tags':>5s}")
    for (arm, cast), R in sorted(by.items(), key=lambda x: (x[0][1], x[0][0])):
        print(f"{arm:6s} {cast:5s} {len(R):5d} " + " ".join(f"{mean(R, c):>7s}" for c in cols) +
              f" {np.mean([r['n'] for r in R]):5.1f}")
    if any(r.get("cond") for R in by.values() for r in R):
        models_read(by, mean)


def models_read(by, mean):
    """r4: each model by condition (kept / shown: the required tag in the prompt / in the picture), then every two
    models against each other on the slots both drew (exact McNemar on thrown out, and on kept, per cast)."""
    from math import comb
    arms = sorted({a for a, _ in by if a in MODEL_ARMS})
    print(f"\n{'arm':6s} {'cast':5s} {'cond':6s} {'n':>5s} " + " ".join(f"{c:>7s}" for c in ("trash", "keep", "kept", "shown")))
    for cast in ("solo", "pair"):
        for cond in ("free", "known", "new"):
            for a in arms:
                R = [r for r in by.get((a, cast), []) if r["cond"] == cond]
                if R:
                    print(f"{a:6s} {cast:5s} {cond:6s} {len(R):5d} " + " ".join(
                        f"{mean([r for r in R if k in r], k) if any(k in r for r in R) else '  -  ':>7s}"
                        for k in ("trash", "keep", "kept", "shown")))

    def mc(x, y):
        n, k = x + y, min(x, y)
        return min(1.0, 2 * sum(comb(n, i) for i in range(k + 1)) / 2 ** n) if n else 1.0
    print("\npaired by slot: a worse-only / b worse-only (p)")
    for what in ("trash", "keep"):
        for cast in ("solo", "pair", "both"):
            out = []
            for i, a in enumerate(arms):
                for b in arms[i + 1:]:
                    A = {(c, r["slot"]): r[what] for (arm, c), R in by.items() if arm == a and cast in (c, "both") for r in R}
                    B = {(c, r["slot"]): r[what] for (arm, c), R in by.items() if arm == b and cast in (c, "both") for r in R}
                    sl = A.keys() & B.keys()
                    sign = 1 if what == "trash" else -1     # worse: thrown out, or not kept
                    x = sum(sign * (A[s] - B[s]) > 0 for s in sl)
                    y = sum(sign * (B[s] - A[s]) > 0 for s in sl)
                    out.append(f"{a}-{b} {x}/{y} ({mc(x, y):.3f})")
            print(f"  {what:5s} {cast:5s} " + "  ".join(out))

def ac1(pairs):
    """Gwet's AC1 for two binary ratings: sound when one answer is rare, where Cohen's kappa collapses."""
    if not pairs:
        return float("nan"), 0.0
    pa = sum(a == b for a, b in pairs) / len(pairs)
    pi = sum(a + b for a, b in pairs) / (2 * len(pairs))
    pe = 2 * pi * (1 - pi)
    return (pa - pe) / (1 - pe), pa


def agreement(args, jobs, trashed, rows):
    """The user against themself: duplicates within the round, anchors from earlier rounds."""
    import numpy as np
    names = set(os.listdir(folder(args.round))) | trashed
    dups = [(int(n in trashed), int(p["dup_of"] + ".png" in trashed)) for n, p in jobs.items()
            if p.get("dup_of") and n in names]
    path = os.path.join(DATA, f"anchors_{args.round}.json")
    anc = json.load(open(path)) if os.path.exists(path) else {}
    sorted_now = set(os.listdir(folder(args.round))) | trashed
    ap = [(int(n in trashed), int(a["label"] == "trash")) for n, a in anc.items() if n in sorted_now]
    for what, P in (("duplicates (same round)", dups), ("anchors (earlier rounds)", ap)):
        if P:
            k, pa = ac1(P)
            now, then = np.mean([a for a, _ in P]), np.mean([b for _, b in P])
            print(f"{what}: n {len(P)}, agreement {pa:.3f}, Gwet AC1 {k:.3f}, thrown out now {now:.3f} / then {then:.3f}")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["plan", "read"])
    ap.add_argument("--round", default="r1")
    ap.add_argument("--slots", type=int, default=400)
    ap.add_argument("--upto", help="read: the last picture the user sorted")
    ap.add_argument("--arms", default="app,v22,v22s,v3,v3s", help="plan: arms to draw")
    ap.add_argument("--seeds", default="", help="plan: more seeds for an arm, e.g. v3c:2")
    ap.add_argument("--repeats", type=float, default=0.0, help="plan: share of pictures drawn twice under two names")
    ap.add_argument("--anchors", type=int, default=0, help="plan: sorted pictures of earlier rounds to copy in")
    ap.add_argument("--standing", type=int, default=0, help="plan: library prompts for the paired `standing` cue test")
    a = ap.parse_args()
    if a.cmd == "plan" and set(a.arms.split(",")) & set(MODEL_ARMS):
        plan_models(a)
    else:
        {"plan": plan, "read": read}[a.cmd](a)
