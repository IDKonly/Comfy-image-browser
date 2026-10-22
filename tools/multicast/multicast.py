"""Prompts for two or more characters, built procedurally (first: one girl and one boy).

The solo loop's procedural mode grows a prompt component by component. A scene with two people needs
one more thing: whose tag is it. This splits the library's girl-and-boy prompts into roles —

- act:       what the two do together (sex from behind, missionary, cowgirl position, fellatio …),
             chosen first, because it decides the rest (pov goes with missionary, `girl on top` with
             cowgirl);
- depiction: what the act shows (exposure, fluids, stomach bulge, impregnation …);
- emotion:   how it feels (expressions, moaning, ahegao, afterglow …);
- male:      tags only the boy carries (faceless male, dark-skinned male, penis, testicles …);
- girl:      her looks, as in a solo prompt (character, clothing, accessories, her own pose);
- scene:     composition and concept, shared.

Act, depiction and emotion are layers that belong to no one in particular (user, 2026-10-08): a tag is
put in the first that fits, in that order, so whose it is never has to be decided. What is left is
looks; the looks written mostly beside a boy are borderline and go to manual_roles.tsv for the user,
whose answers there come before every rule.

A tag's role comes from the recombiner's lexicon (component) and from how much more often it is
written beside `1boy` than in one-girl prompts; the borderline ones are listed for the user.
Three more sources settle what those rules leave open (user, 2026-10-08):

- a tag done to "another's" body or clothes is an act;
- a character's sex comes from Danbooru: of its posts, the share tagged 1girl and the share tagged
  1boy (genders.json, written by genders.py);
- Danbooru's tag groups (groups.json; group_roles.py maps group and heading to a role): what kind of
  tag Danbooru files it as, before the lexicon's guesses;
- EmbeddingGemma 2, trained on the tags the lexicon places, gives a layer to the tags the lexicon
  cannot place when it is at least EMB_SURE sure (roles_emb.json, written by embed_roles.py). It
  never decides a sex: it reads a girl's body in a sex scene (stomach bulge, uterus) as a man's.

    python multicast.py analyse          # roles.json + manual_roles.tsv
    python multicast.py sample [--n 50]  # samples.txt, procedural prompts for review
    python multicast.py render           # samples.txt rendered into auto screening/multicast/samples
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

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
sys.path.insert(0, os.path.normpath(os.path.join(HERE, "..", "..", "src-tauri", "src")))
from autoloop_real import VIEWS, LAB, REQUESTS, DISLIKE_WORDS, DANBOORU_CSV, descriptive, tags_of  # noqa: E402
from library_conflicts import someone_else  # noqa: E402
from genders import danbooru_dict, dan_name  # noqa: E402
from group_roles import group_role  # noqa: E402
from hierarchy import IDENTITY, IDENTITY_NOT  # noqa: E402

COMPONENTS = ["character", "expression", "pose", "action", "clothing", "accessory", "exposure", "composition",
              "concept"]
CAST_TAGS = {"1girl", "1boy", "hetero", "solo", "solo focus", "multiple girls", "2girls", "2boys", "multiple boys"}
MALE_WORDS = re.compile(r"\b(male|man|men|boy|boys|penis|penises|testicles|scrotum|foreskin|erection|"
                        r"bara|husband|ojisan|old man|fat man|ugly man|sweaty man)\b")
POSITION = re.compile(r"(missionary|doggystyle|cowgirl position|prone bone|mating press|full nelson|spooning|"
                      r"suspended congress|upright straddle|standing sex|sex from behind|piledriver|amazon position|"
                      r"lotus position|reverse cowgirl)")
# His body, when the word does not say "male": a pair prompt's bald/fat/muscular is the man's.
MALE_BODY = re.compile(r"(\bbald\b|^fat$|\bfat man\b|\bpectorals\b|\bveiny arms\b|\bmuscular\b|\bchest hair\b|"
                       r"\bbeard\b|\bmustache\b|\bfacial hair\b|\bhairy\b|\bold man\b|^abs$|\bstubble\b)")
PROPS = re.compile(r"(condom|dildo|anal beads|vibrator|sex toy|lube|egg vibrator|butt plug)")
# Male characters that turn up as the boy of a pair prompt (the rest of the names are taken as the girl).
MALE_NAMES = {"doctor (arknights)", "caelus (honkai: star rail)", "producer (idolmaster)", "sensei (blue archive)",
              "trailblazer (honkai: star rail)", "fujimaru ritsuka (male)", "commander (azur lane)", "kiryuu coco",
              # boys Danbooru cannot tell (1girl ~ 1boy, little male_focus)
              "gojou wakana"}
# A character's sex from its Danbooru posts. A girl's posts are often without 1girl (twins, groups:
# fuwawa abyssgard 26%) but have far fewer 1boy; a boy's turn up in sex scenes with 1girl almost as
# often as 1boy (sensei (blue archive) 72% / 76%), so 1boy at least matching 1girl marks him.
# A boy can still trail on both (himmel 71% / 66%); `male_focus` on 5% or more of his posts marks him
# then (girls ~0-1%; the girl rule goes first, for the odd joke tag: shimakaze (kancolle) 5%).
GIRL_OVER_BOY = 2.0     # girl: 1girl share at least this many times the 1boy share (and >= 20%)
BOY_SHARE = 0.3         # boy: 1boy share at least this, and at least the 1girl share ...
MALE_FOCUS = 0.05       # ... or male_focus on this share of the posts
# A tag the lexicon cannot place takes the embedding's layer from EMB_SURE; the borderline ones (written
# mostly beside a boy) already from EMB_GUESS, as the guess the user sees in manual_roles.tsv.
EMB_SURE = 0.6
EMB_GUESS = 0.4
# One scene per picture, as in the solo loop (whose judge fails a picture on these): a pair line that
# asks for panels, views or a before-and-after is left out, so its tags are never learned or grown.
MULTI_PANEL = {t.replace("_", " ") for t in VIEWS} | {"3koma", "multiple drawings", "variations", "before and after",
                                                      "instant loss", "performance juxtaposition", "split screen",
                                                      "multiple views", "inset", "lineup", "progression"}
# Rules of the solo loop carried over (user, 2026-10-09: only the safe ones). Safe = about one face or
# body contradicting itself, so it holds whoever the tags are on and whatever the two are doing:
# - closed eyes + one eye closed: the solo loop's site 4, `drop closed eyes` the best of its arms
#   (log K 11.1 over the bar at 93 blocks; waiting on its interaction proof, not yet adopted).
# Not carried: the hands-spread chance drop. In a pair prompt the spreading is often the man's, and
# what went wrong in the solo pictures (no hand doing it) need not happen there.
PORTED = [({"closed eyes", "one eye closed"}, ["closed eyes"])]
# A character's body that is hers for good (hierarchy.IDENTITY: ears, tails, scars ...) is her look and
# part of her block, whatever the lexicon or Danbooru's groups say of it (`tail` is in the sex acts
# group for tail play, `scar on face` the lexicon read as an expression).
# Library lines where a comma went missing after `sweater`: "sweater blush" is sweater, blush.
GLUED = ("sweater ",)
ORAL_ETC = re.compile(r"(fellatio|irrumatio|paizuri|handjob|footjob|cunnilingus|thigh sex|grinding|deepthroat|"
                      r"titfuck|69|kiss)")


def unglue(T):
    """`sweater blush` -> `sweater`, `blush`, when the whole is no Danbooru tag and the rest is one."""
    out = []
    for t in T:
        g = next((g for g in GLUED if t.startswith(g)), None)
        if g and dan_name(t) is None and dan_name(t[len(g):]) is not None:
            out += [g.strip(), t[len(g):]]
        else:
            out.append(t)
    return list(dict.fromkeys(out))


def library(only=None, requests=None):
    """(one-girl prompts, girl-and-boy prompts) from the library, descriptive ones left out; `only` a test
    on a picture's path (plausible.py keeps the tag-screening pictures); `requests` another export of the
    library (preference-lab --export) than the default one."""
    solo, pair = set(), set()
    for line in open(requests or REQUESTS, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        if only is not None and not only(o["file"]):
            continue
        from tag_policy import clean        # drawing-error words never enter (tag_policy.py)
        T = tuple(clean(unglue(o["tags"])))
        if descriptive(T):
            continue
        S = set(T)
        if "1girl" in S and "1boy" in S and not S & {"2girls", "2boys", "multiple girls", "multiple boys", "3boys",
                                                       "1other", "2others"} and not S & MULTI_PANEL:
            pair.add(T)
        elif "1girl" in S and not someone_else({t.replace(" ", "_") for t in S}):
            solo.add(T)
    return [list(T) for T in solo], [list(T) for T in pair]


def lexicon(tags, cache):
    known = json.load(open(cache, encoding="utf-8")) if os.path.exists(cache) else {}
    todo = [t for t in tags if t not in known]
    if todo:
        with tempfile.TemporaryDirectory() as tmp:
            src, dst = os.path.join(tmp, "t.txt"), os.path.join(tmp, "l.jsonl")
            open(src, "w", encoding="utf-8").write("\n".join(todo))
            subprocess.run([LAB, "--lexicon", src, dst], check=True, stdout=subprocess.DEVNULL)
            for o in map(json.loads, open(dst, encoding="utf-8")):
                known[o["tag"]] = o["component"]
        json.dump(known, open(cache, "w", encoding="utf-8"), ensure_ascii=False)
    return known


ROLES = ("girl", "male", "act", "depiction", "emotion", "scene")
MANUAL = os.path.join(HERE, "manual_roles.tsv")
MANUAL_MIN = 10         # rarer borderline tags keep the guess; not worth the user's time


def read_manual(keep_unsure=False):
    """{tag: role} the user wrote in manual_roles.tsv's role column ("?" = not sure, kept only to
    write the sheet back)."""
    out = {}
    if os.path.exists(MANUAL):
        for line in open(MANUAL, encoding="utf-8-sig"):
            f = line.rstrip("\n").split("\t")
            if line.startswith("#") or len(f) < 2 or f[0] == "tag":
                continue
            r = f[1].strip().lower()
            if r in ROLES or (keep_unsure and r == "?"):
                out[f[0]] = r
    return out


def write_manual(ambiguous, roles, manual):
    """The borderline looks, and every answer already given, with the rule's guess beside each. The
    sheet is read again first: the review page may have saved answers while `analyse` ran."""
    manual = {**manual, **read_manual(keep_unsure=True)}
    ambiguous = sorted(ambiguous, key=lambda a: -a[3])          # the most written first
    guess = lambda t: roles[t]["role"] + (f" ({roles[t]['why']})" if roles[t]["why"].startswith("embedding") else "")
    rows = [(t, manual.get(t, ""), guess(t), c, n, s, round(lift, 1)) for lift, t, c, n, s in ambiguous]
    rows += [(t, r, roles[t]["role"] if t in roles else "", roles.get(t, {}).get("component", ""),
              roles.get(t, {}).get("pair", ""), roles.get(t, {}).get("solo", ""), roles.get(t, {}).get("lift", ""))
             for t, r in manual.items() if t not in {a[1] for a in ambiguous}]
    with open(MANUAL, "w", encoding="utf-8-sig") as f:
        f.write("# Looks written mostly beside 1boy: whose are they? In the `role` column write one of\n"
                "# girl, male, act, depiction, emotion, scene (empty = keep the guess). `analyse` reads it back.\n")
        f.write("tag\trole\tguess\tcomponent\tpair prompts\tsolo prompts\tlift\n")
        for t, r, g, c, n, s, lift in rows:
            f.write(f"{t}\t{r}\t{g}\t{c}\t{n}\t{s}\t{lift}\n")


def analyse(args):
    solo, pair = library()
    fs = collections.Counter(t for T in solo for t in set(T))
    fp = collections.Counter(t for T in pair for t in set(T))
    comp = lexicon(sorted(set(fp)), os.path.join(HERE, "lexicon.json"))
    ns, np_ = len(solo), len(pair)
    roles, ambiguous = {}, []
    cat, _ = danbooru_dict()
    gp = os.path.join(HERE, "genders.json")
    genders = json.load(open(gp, encoding="utf-8")) if os.path.exists(gp) else {}
    ep = os.path.join(HERE, "roles_emb.json")
    emb = json.load(open(ep, encoding="utf-8"))["predicted"] if os.path.exists(ep) else {}
    sex = collections.Counter()
    manual = read_manual()
    for t, n in fp.items():
        if n < 5 or t in CAST_TAGS:
            continue
        c = comp.get(t, "unclassified")
        if c in ("quality", "cast"):
            continue
        # how much more a pair prompt writes it than a solo one (add-one smoothed)
        lift = ((n + 1) / (np_ + 2)) / ((fs[t] + 1) / (ns + 2))
        g = genders.get(t, {})
        boy = g.get("1boy", 0) / max(g.get("posts", 0), 1)
        girl = g.get("1girl", 0) / max(g.get("posts", 0), 1)
        why = "rules"
        focus = g.get("male focus", 0) / max(g.get("posts", 0), 1)
        e = emb.get(t, {})
        if t in manual:
            role, why = manual[t], "manual"
        elif g.get("posts") and girl >= 0.2 and girl >= GIRL_OVER_BOY * boy:
            role, why = "girl", "danbooru"
        elif g.get("posts") and ((boy >= BOY_SHARE and boy >= girl) or focus >= MALE_FOCUS):
            role, why = "male", "danbooru"
        elif (MALE_WORDS.search(t) or t in MALE_NAMES or (MALE_BODY.search(t) and c in ("character", "exposure")))                 and "female" not in t:
            role = "male"
        elif "another's" in t:
            role, why = "act", "another's"
        elif group_role(t, dan_name, c)[0]:
            # Danbooru's tag groups (group_roles.py): before the lexicon's guesses, which they beat
            # where the two differ (cum play is no scene, bondage no girl's look)
            role, why = group_role(t, dan_name, c)[0], "danbooru group"
        elif POSITION.search(t) or ORAL_ETC.search(t) or PROPS.search(t) or (c in ("action", "pose") and lift >= 8):
            role = "act"
        elif c == "exposure":
            role = "depiction"
        elif c == "expression":
            role = "emotion"
        elif c in ("composition", "concept"):
            role = "scene"
        elif c == "unclassified" and e.get("p", 0) >= (EMB_GUESS if lift >= 8 else EMB_SURE):
            role, why = {"looks": "girl"}.get(e["layer"], e["layer"]), f"embedding {e['p']:.2f}"
        else:
            role = "girl"
        # looks written mostly beside a boy: hers or his? The user's to say.
        if why not in ("manual", "danbooru") and role != "male" and IDENTITY.search(t) and not IDENTITY_NOT.search(t):
            role, why, c = "girl", "identity", "character"
        # clothes and accessories stay her looks, however much they are written beside a boy (user,
        # 2026-10-09: "의상을 묘사로 보는 케이스는 의상으로" — the earlier clothes-as-depiction rule is gone)
        if (why.startswith("embedding") or (role == "girl" and why == "rules")) and lift >= 8 and n >= MANUAL_MIN                 and c in ("character", "unclassified"):
            ambiguous.append((lift, t, c, n, fs[t]))
        if cat.get(dan_name(t) or "") == 4:
            sex[(role, why)] += 1
        roles[t] = {"role": role, "component": c, "pair": n, "solo": fs[t], "lift": round(lift, 1),
                    "position": bool(POSITION.search(t)), "why": why}
    json.dump({"pair prompts": np_, "solo prompts": ns, "roles": roles},
              open(os.path.join(HERE, "roles.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    ambiguous.sort(reverse=True)
    write_manual(ambiguous, roles, manual)
    count = collections.Counter(r["role"] for r in roles.values())
    print("character names:", dict(sex))
    print("decided by:", dict(collections.Counter(r["why"].split(" ")[0] for r in roles.values())))
    print(f"girl+boy prompts {np_}, one-girl prompts {ns}; roles {dict(count)}; ambiguous {len(ambiguous)}")
    for role in ("act", "depiction", "emotion", "male"):
        top = sorted(((r["pair"], t) for t, r in roles.items() if r["role"] == role), reverse=True)[:18]
        print(f"  {role}: " + ", ".join(t for _, t in top))


# growing order: the act, what it shows, how it feels, then the two people and the scene
ROLES_ORDER = ["act", "depiction", "emotion", "girl", "male", "scene"]


UNSEEN_AT = 2.0
STAGE_SPREAD = 0.7      # how far from a prompt's stage a tag may sit (a normal curve's sigma, in stages)
SEQ_SPREAD = 0.45       # tighter in a sequence, where each frame has to read as its own moment
# "ratio" (2026-10-12): the calibrated lean, hierarchy.stage_ratios; "gaussian": a curve around the tag's
# mean stage, as before. In a sequence the ratio is raised to STAGE_SHARP.
STAGE_MODE = "ratio"
STAGE_SHARP = 1.5
# gen_tune.py, 2026-10-09 (3,000 prompts a setting; the library against itself: fidelity 0.98, 6% of
# tag pairs unseen): prior f^0.5 + mean fit 0.73 / 39% unseen; f^0.75 + veto 0.88 / 23%; f^1 + veto
# 0.90 / 12%. f^0.5 drew rare tags far more often than people write them; the temperature did little.
PRIOR_POWER = 1.0
FIT_MODE = "veto"
# The template's length (user, 2026-10-12: a prompt takes a random tag-screening line's count and make-up,
# so lengths stay the library's, not one fixed number). With `length_weight` on, the line is drawn with a
# weight for how often prompts of its length passed in the loop (pair prompts, 800 renders: under 25 tags
# 96%, 25-31 90.5%, 32-39 77%, 40 and over 67%): every length still comes, the long ones less often.
LENGTH_PASS = ((25, 0.96), (32, 0.905), (40, 0.77), (10 ** 6, 0.67))


def length_pass(n):
    return next(p for top, p in LENGTH_PASS if n < top)


class PairGen:
    """Grows a girl-and-boy prompt: an act first, then everything else around it."""

    def __init__(self, rng):
        self.rng = rng
        data = json.load(open(os.path.join(HERE, "roles.json"), encoding="utf-8"))
        self.roles = {t: dict(r) for t, r in data["roles"].items() if r["role"] != "male?" or True}
        # the scene's states (hierarchy.TRACKS) grow with the act: a body's reaction, the penis and the cum as
        # its depiction, a symbol drawn over it as its emotion, whatever role they were filed under (a girl's
        # looks for `heart-shaped pupils`, his for `erection`, the scene for `sweat`)
        from hierarchy import track_of
        for t, r in self.roles.items():
            k = track_of(t)
            if k is not None and r["role"] not in ("act", "depiction", "emotion"):
                r.update(role="emotion", component="expression") if k == "symbol" else                     r.update(role="depiction", component="concept")
        # learnt from the tag-screening prompts only (user, 2026-10-12: the closest to Danbooru's own
        # tagging; the rest of the library is wildcard output and thrown-out pictures)
        from plausible import REFERENCE
        _, pair = library(only=REFERENCE)
        self.pair = pair
        cat = {}
        import csv
        for row in csv.reader(open(DANBOORU_CSV, encoding="utf-8", errors="replace")):
            if len(row) > 1 and row[1].strip().isdigit():
                cat[row[0].strip().lower().replace("_", " ")] = int(row[1])
        self.vocab = [t for t, r in self.roles.items() if cat.get(t) != 3]
        self.idx = {t: i for i, t in enumerate(self.vocab)}
        V = len(self.vocab)
        role_of = lambda t: self.roles[t]["role"]
        self.role = np.array([role_of(t) for t in self.vocab])
        self.comp = np.array([self.roles[t]["component"] for t in self.vocab])
        self.is_name = np.array([cat.get(t) == 4 for t in self.vocab])
        self.is_position = np.array([self.roles[t]["position"] for t in self.vocab])
        self.is_oral = np.array([bool(re.search(r"(fellatio|irrumatio|paizuri|cunnilingus|deepthroat|titfuck|69)", t))
                                 for t in self.vocab])
        # the girls of the library, whole: each line's girl-character tags (a name, if any, and her looks)
        seen = set()
        self.girl_chars = []
        for T in pair:
            block = tuple(self.idx[t] for t in T if t in self.idx and self.roles[t]["role"] == "girl"
                          and self.roles[t]["component"] == "character")
            if block and block not in seen and sum(1 for i in block if cat.get(self.vocab[i]) == 4) <= 1:
                seen.add(block)
                self.girl_chars.append(block)
        count_of = collections.Counter(t for T in pair for t in set(T))
        f = np.array([count_of[t] for t in self.vocab], float)        # counted on these lines, not the whole library
        self.prior = f ** PRIOR_POWER
        from scipy.sparse import csr_matrix
        rows, cols = [], []
        for r, T in enumerate(pair):
            for t in set(T):
                i = self.idx.get(t)
                if i is not None:
                    rows.append(r)
                    cols.append(i)
        X = csr_matrix((np.ones(len(rows), np.float32), (rows, cols)), shape=(len(pair), V))
        C = (X.T @ X).toarray().astype(np.float32)
        with np.errstate(divide="ignore", invalid="ignore"):
            P = np.log(C * len(pair) / np.outer(f, f))
        P[(C < 2) | ~np.isfinite(P)] = 0.0
        self.C = C
        # pairs no line writes together though, independent, they would meet UNSEEN_AT times or more:
        # with `veto` on, a candidate that makes one with what is chosen is not taken (gen_tune.py)
        self.unseen = (C == 0) & (np.outer(f, f) / len(pair) >= UNSEEN_AT)
        np.fill_diagonal(P, 0.0)
        self.pmi = P
        # each pair prompt's shape: how many tags of each (role, component)
        self.slots = sorted({(role_of(t), self.roles[t]["component"]) for t in self.vocab})
        self.profiles = []
        for T in pair:
            c = collections.Counter((role_of(t), self.roles[t]["component"]) for t in T if t in self.idx)
            self.profiles.append(c)
        # Coarse to fine (hierarchy.py): a tag is taken only once its coarser tags are in, those of
        # its own layer or an earlier one (a later layer's parent would never come in time).
        from hierarchy import parents_of, stages, line_stage
        rank = {r: k for k, r in enumerate(ROLES_ORDER)}
        self.children = collections.defaultdict(list)
        self.n_parents = np.zeros(V, np.int32)
        for t, ps in parents_of(self.vocab, pair, skip=CAST_TAGS).items():
            i = self.idx[t]
            for q in ps:
                if q in self.idx and rank.get(self.roles[q]["role"], 9) <= rank.get(self.roles[t]["role"], 9):
                    self.children[self.idx[q]].append(i)
                    self.n_parents[i] += 1
        # Where in a scene each act, depiction and emotion tag belongs, 0 before to 4 after; a prompt
        # takes a stage the way the library's lines spread over them, and leans to the tags near it.
        self.stage = np.full(V, np.nan, np.float32)
        for t, (st, _) in stages(pair).items():
            if t in self.idx and self.roles[t]["role"] in ("act", "depiction", "emotion"):
                self.stage[self.idx[t]] = st
        self.line_stages = [x for x in (line_stage(T) for T in pair) if x is not None]
        # the calibrated lean (hierarchy.stage_ratios): how much more often the library writes a tag at a
        # stage than it writes that stage; 1 where it does not lean
        from hierarchy import stage_ratios
        ratios, _ = stage_ratios(pair)
        self.stage_lr = np.ones((V, 5), np.float32)
        for t, r in ratios.items():
            if t in self.idx and self.roles[t]["role"] in ("act", "depiction", "emotion"):
                self.stage_lr[self.idx[t]] = r
        self.stage_mode = STAGE_MODE
        # what the two bodies can do at once (body.py): a tag that would need a second penis, a third
        # hand or another mouth is not taken
        from body import line_states, parts_of
        self.body_parts = [parts_of(t) for t in self.vocab]
        # clothes are the girl's to decide: a male tag's garment says nothing of hers
        # his clothes and his face are not hers: a male tag's garment says nothing of her dress or her
        # wardrobe, his face nothing of whether hers can be seen from behind
        his = lambda k: k in ("top", "bottom", "face") or k.startswith("wear:")
        self.body_states = [[x for x in st if not (his(x[0]) and self.roles[t]["role"] == "male")]
                            for t, (_, st) in zip(self.vocab, self.body_parts)]
        self.consumer = np.array([bool(p) or bool(st) for (p, _), st in zip(self.body_parts, self.body_states)])
        # Dressed or undressed is decided first (user, 2026-10-10): each prompt keeps to the clothes of
        # the library line whose shape it follows (her top and bottom, bare or covered), and a tag that
        # says otherwise is not taken (no `shirt` beside `nude`, no `nude` beside a skirt).
        her = lambda T: [t for t in T if t in self.idx and self.roles[t]["role"] != "male"]
        self.line_dress = [line_states(her(T)) for T in pair]
        # and the frame second, after her (user, 2026-10-10): the line's own framing tag, taken before
        # anything is drawn on a part it may leave out of the picture
        from body import BARE_BOTH, BARE_BOTTOM, BARE_TOP, FRAME_OUT
        self.line_frame = [next((self.idx[t] for t in T if t in FRAME_OUT and t in self.idx), None) for T in pair]
        # a bare decision is written out: the line's `nude` (or `topless`, `bottomless`) is taken with
        # the frame, not left to a draw that seldom picks it (generated pairs had 24% nude against 44%)
        bare = BARE_BOTH | BARE_TOP | BARE_BOTTOM
        self.line_bare = [next((self.idx[t] for t in her(T) if t in bare), None) for T in pair]
        # the view: the line's back view, and its turn of the head (written in for an emotion to show)
        from body import BACK_VIEW
        self.line_view = [next((self.idx[t] for t in T if t in BACK_VIEW and t in self.idx), None) for T in pair]
        self.line_look = ["looking back" in T for T in pair]
        self.look_back = self.idx.get("looking back")
        # the time, place and occasion second, with the frame (user, 2026-10-12: TPO): the line's place
        from plausible import is_place
        self.line_place = [next((self.idx[t] for t in her(T) if is_place(t)), None) for T in pair]
        # and, with `floor` on, nothing drawn that fits what is chosen worse than the library's lines
        # fit their own least fitting tag (plausible.py)
        self.floor = False
        self.staged_share = len(self.line_stages) / max(len(pair), 1)

    def one(self, T=1.0, prof=None, force=None, stage="draw", keep=(), only=None, spread=None):
        """A prompt; `prof` a shape to follow instead of a random line's, `force` a tag index taken first
        when its own (role, component) slot comes up (roles_check.py: where a role puts a tag).
        `stage` 0-4 leans the act, depiction and emotion to that point of a scene ("draw": as the
        library spreads; None: no lean); `keep` tag indices taken first; `only` the roles to grow
        (a frame of a sequence keeps the people and the scene and regrows the rest)."""
        rng = self.rng
        frame = bare = view = place = None
        look = False
        if prof is None:
            if getattr(self, "length_weight", False):
                if getattr(self, "_len_cum", None) is None:
                    w = np.array([length_pass(sum(p.values()) + 3) for p in self.profiles])
                    self._len_cum = np.cumsum(w)
                r = int(np.searchsorted(self._len_cum, rng.random() * self._len_cum[-1]))
            else:
                r = rng.randrange(len(self.profiles))
            prof, dress, frame, bare = self.profiles[r], self.line_dress[r], self.line_frame[r], self.line_bare[r]
            view, place = self.line_view[r], self.line_place[r]
            look = self.line_look[r] or (view is not None and any(prof[s] for s in prof if s[0] == "emotion"))
        else:
            dress = getattr(self, "next_dress", None) or {}
        slot_taken = collections.Counter()
        self.last_prof = prof
        self.last_dress = dress
        use_parents = getattr(self, "use_parents", True)
        if not getattr(self, "use_stage", True):
            stage = None
        elif stage == "draw":
            stage = self.line_stages[rng.randrange(len(self.line_stages))] \
                if rng.random() < self.staged_share else None
        self.last_stage = stage
        missing = self.n_parents.copy()
        from body import TOYS, add, capacity, fits
        base = ["1girl", "1boy", "hetero"]
        cap = capacity(base)
        from body import SLOT_WEAR, WARDROBE_SLOTS
        hers = dict(top=1, bottom=1, wardrobe=WARDROBE_SLOTS, **{"wear:" + k: 1 for k in SLOT_WEAR})
        cap.update(hers)                         # hers: the boy's clothes are not counted
        used, states = {}, {k: set(v) for k, v in dress.items()}
        chosen, total = [], np.zeros(len(self.vocab), np.float32)
        named = False
        positioned = False

        mouthed = False

        fit_mode = getattr(self, "fit_mode", FIT_MODE)    # "mean" | "sum" | "veto" | "sum+veto"
        clash = np.zeros(len(self.vocab), np.int32)

        def take(i):
            nonlocal total, named, positioned, mouthed, clash, cap
            chosen.append(i)
            for c in self.children.get(i, ()):
                missing[c] -= 1
            add(used, states, self.vocab[i], st=self.body_states[i])
            if TOYS.search(self.vocab[i]):
                cap = dict(capacity(base + [self.vocab[j] for j in chosen]), **hers)
            total = total + self.pmi[:, i]
            if "veto" in fit_mode:
                clash = clash + self.unseen[:, i]
            named = named or bool(self.is_name[i])
            positioned = positioned or bool(self.is_position[i])
            mouthed = mouthed or bool(self.is_oral[i])

        def pick(mask, k):
            for _ in range(k):
                cand = np.nonzero(mask)[0]
                if not len(cand):
                    return
                fit = total[cand] if "sum" in fit_mode else total[cand] / max(len(chosen), 1)
                w = self.prior[cand] * np.exp(np.clip(fit / T, -30, 30))
                w[np.isin(cand, chosen)] = 0
                if use_parents:
                    w[missing[cand] > 0] = 0
                for j in np.nonzero(self.consumer[cand] & (w > 0))[0]:
                    if not fits(used, states, self.vocab[cand[j]], cap, st=self.body_states[cand[j]]):
                        w[j] = 0
                if stage is not None and self.stage_mode == "ratio":
                    lo = int(np.floor(stage))
                    hi, f = min(lo + 1, 4), stage - lo
                    lr = self.stage_lr[cand]
                    w = w * ((1 - f) * lr[:, lo] + f * lr[:, hi]) ** (STAGE_SHARP if spread else 1.0)
                elif stage is not None:
                    st = self.stage[cand]
                    sd = spread or STAGE_SPREAD
                    w = w * np.where(np.isnan(st), 1.0, np.exp(-((st - stage) ** 2) / (2 * sd ** 2)))
                if "veto" in fit_mode and (w * (clash[cand] == 0)).sum() > 0:
                    w = w * (clash[cand] == 0)
                if self.floor and (w > 0).sum() > 1:
                    from plausible import get as plaus
                    live = np.nonzero(w > 0)[0]
                    fitc = plaus().candidate_fit([self.vocab[cand[j]] for j in live], [self.vocab[i] for i in chosen])
                    bad = live[fitc < plaus().floor_tag]
                    if len(bad) < len(live):
                        w[bad] = 0
                if named:
                    w[self.is_name[cand]] = 0
                # one position, one oral act: a body does one of each at a time
                if positioned:
                    w[self.is_position[cand]] = 0
                if mouthed:
                    w[self.is_oral[cand]] = 0
                if w.sum() <= 0:
                    return
                take(int(cand[np.searchsorted(np.cumsum(w), rng.random() * w.sum())]))
        # The girl's character is a real one, whole (the user's rule: keep a character's design): the
        # character tags of one library line, her name and her looks together. Then the act, its
        # depiction, the emotion, the rest of the girl, the boy, the scene, each grown around what is there.
        # char_mode "first" (the default): the girl first, everything grown around her. "after act":
        # the act first, then the girl whose looks fit it best (gen_tune.py compares the two).
        mode = getattr(self, "char_mode", "first")

        def dress():
            if mode == "first" or not chosen:
                block = self.girl_chars[rng.randrange(len(self.girl_chars))]
            else:
                if getattr(self, "_blocks", None) is None:
                    from scipy.sparse import csr_matrix
                    r, c = zip(*[(b, i) for b, blk in enumerate(self.girl_chars) for i in blk])
                    w = np.array([1.0 / len(self.girl_chars[b]) for b in r], np.float32)
                    self._blocks = csr_matrix((w, (r, c)), shape=(len(self.girl_chars), len(self.vocab)))
                fit = self._blocks @ (total / max(len(chosen), 1))
                w = np.exp(np.clip(fit / T, -30, 30))
                block = self.girl_chars[int(np.searchsorted(np.cumsum(w), rng.random() * w.sum()))]
            for i in block:
                if i not in chosen:
                    take(i)
            # the frame, decided now: kept only if her looks can be in it (no `cropped torso` for a girl
            # whose hair and eyes are her design)
            for i in (frame, view, self.look_back if look else None, bare, place):
                if i is not None and i not in chosen and fits(used, states, self.vocab[i], cap, st=self.body_states[i]):
                    take(i)
                    slot_taken[(self.role[i], self.comp[i])] += 1

        for i in keep:
            if i not in chosen:
                take(i)
                slot_taken[(self.role[i], self.comp[i])] += 1     # a carried state fills its own slot
        if mode == "first" and not keep:
            dress()
        dressed = mode == "first" or bool(keep)
        order = sorted(prof, key=lambda s: ROLES_ORDER.index(s[0]) if s[0] in ROLES_ORDER else 9)
        for role, comp in order:
            if not dressed and role != "act":
                dress()
                dressed = True
            k = max(prof[(role, comp)] - slot_taken[(role, comp)], 0)
            if only is not None and role not in only:
                continue
            if force is not None and force not in chosen and (role, comp) == (self.role[force], self.comp[force]):
                take(force)
                k -= 1
            if (role, comp) == ("girl", "character"):
                continue
            mask = (self.role == role) & (self.comp == comp)
            pick(mask, k)
        if not dressed:
            dress()
        if force is not None and force not in chosen:
            take(force)
        return ["1girl", "1boy", "hetero"] + [self.vocab[i] for i in chosen]

    def sequence(self, frames=(0, 1, 2, 3, 4), T=1.0):
        """One scene drawn as a run of pictures: the girl, the boy and the scene fixed, the act, its
        depiction and the emotion regrown at each stage in turn (before, foreplay, sex, climax,
        after), on the same shape of prompt."""
        from hierarchy import STAGE_ANCHORS

        def anchor(st):
            # each frame carries one of its stage's own tags (imminent penetration, fingering, sex,
            # ejaculation, after sex ...), as common as the library writes them
            c = [self.idx[t] for t in STAGE_ANCHORS[st] if t in self.idx and self.role[self.idx[t]] in ("act", "depiction")]
            w = np.array([self.prior[i] for i in c])
            return c[int(np.searchsorted(np.cumsum(w), self.rng.random() * w.sum()))] if c else None

        first = self.one(T, stage=frames[0], force=anchor(frames[0]), spread=SEQ_SPREAD)
        prof = self.last_prof
        self.next_dress = self.last_dress      # one scene, one decision about her clothes
        from hierarchy import CARRY_AT, track_of
        kept = [self.idx[t] for t in first if t in self.idx and self.role[self.idx[t]] in ("girl", "male", "scene")]
        out = [first]
        prev = first
        for st in frames[1:]:
            # a state's tag carries on while the library still writes it at this stage (hierarchy.TRACKS):
            # cum once there stays, sweat stays, the erection goes when the after frames no longer have it
            carry = [self.idx[t] for t in prev if t in self.idx and track_of(t) is not None
                     and self.stage_lr[self.idx[t], st] >= CARRY_AT]
            prev = self.one(T, prof=prof, stage=st, keep=kept + carry, only={"act", "depiction", "emotion"},
                            force=anchor(st), spread=SEQ_SPREAD)
            out.append(prev)
        self.next_dress = None
        return out

    def one_plausible(self, T=1.0, tries=6):
        """With the floor on: drawn again (up to `tries` times) until the whole prompt is within the range the
        library's lines are written in, its mean and its least fitting tag (plausible.py)."""
        from plausible import get as plaus
        best, best_fit = None, None
        for _ in range(tries):
            out = self.one(T)
            x = plaus().fit(out)
            if x is None or (x[0] >= plaus().floor_mean and x[1] >= plaus().floor_tag):
                return out
            if best is None or x[1] > best_fit:
                best, best_fit = out, x[1]
        return best

    def make(self, n, T=1.0):
        lines = [", ".join(self.one_plausible(T) if self.floor else self.one(T)) for _ in range(n)]
        with tempfile.TemporaryDirectory() as tmp:
            src, opts, out = (os.path.join(tmp, x) for x in ("p.txt", "o.json", "p.jsonl"))
            open(src, "w", encoding="utf-8").write("\n".join(lines))
            json.dump({"count": n, "seed": self.rng.randrange(1 << 30), "vary": [], "conflictsEnabled": True,
                       "dedupeCorpus": False, "keepQuality": False, "excludeContains": DISLIKE_WORDS,
                       "excludeExceptions": [":|"]}, open(opts, "w", encoding="utf-8"))
            subprocess.run([LAB, "--recombine", src, opts, out], check=True, stdout=subprocess.DEVNULL)
            ruled = [json.loads(l)["text"] for l in open(out, encoding="utf-8")]
        return lines, [", ".join(ported(l.split(", "))) for l in ruled]


def ported(T):
    for when, drop in PORTED:
        if when <= set(T):
            T = [t for t in T if t not in drop]
    return T


def sample(args):
    g = PairGen(random.Random(args.seed))
    with open(os.path.join(HERE, args.out), "w", encoding="utf-8") as f:
        for T in (0.7, 1.5):
            raw, ruled = g.make(args.n // 2, T)
            f.write(f"# temperature {T}: {len(ruled)} prompts after the recombiner's rules\n\n")
            for line in ruled:
                f.write(line + "\n\n")
    print(open(os.path.join(HERE, args.out), encoding="utf-8").read()[:3000])


def render(args):
    """samples.txt rendered with the week1 loop's workflow, `--seeds` pictures a prompt, into
    `auto screening/multicast/<name>`; manifest.jsonl there names each picture's prompt."""
    import time
    import auto_screen
    from autoloop_real import COMFY, OUTPUT, RUNS, URL, WIDTH, HEIGHT
    run = os.path.join(RUNS, "week1")
    template = json.load(open(os.path.join(run, "template_api.json"), encoding="utf-8"))
    ui = json.load(open(os.path.join(run, "template_ui.json"), encoding="utf-8"))
    folder = f"auto screening/multicast/{args.name}"
    saved = os.path.join(OUTPUT, *folder.split("/"))
    os.makedirs(saved, exist_ok=True)
    jobs, T, k = [], None, 0
    for line in open(os.path.join(HERE, args.src), encoding="utf-8"):
        line = line.strip()
        if line.startswith("# temperature"):
            T, k = line.split()[2].rstrip(":"), 0
        elif line and not line.startswith("#"):
            k += 1
            for s in range(args.seeds):
                jobs.append({"file": f"T{T.replace('.', '')}_{k:02d}_{s}", "temperature": float(T), "index": k,
                             "seed": random.Random(f"{T}-{k}-{s}").getrandbits(48), "text": line})
    manifest = os.path.join(saved, "manifest.jsonl")
    done = set()
    if os.path.exists(manifest):
        done = {json.loads(l)["file"] for l in open(manifest, encoding="utf-8") if l.strip()}
    flying = {}
    for j in jobs:
        if j["file"] in done or os.path.exists(os.path.join(saved, j["file"] + ".png")):
            continue
        graph = auto_screen.build(template, ui, j["text"], WIDTH, HEIGHT, j["seed"], folder, j["file"])
        flying[auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "multicast"})["prompt_id"]] = j
    print(f"{len(flying)} pictures queued into {saved}", flush=True)
    with open(manifest, "a", encoding="utf-8") as out:
        while flying:
            time.sleep(2)
            waiting = auto_screen.queued_ids(URL)
            for pid in list(flying):
                state, files = auto_screen.state_of(URL, pid, waiting)
                if state == "waiting":
                    continue
                j = flying.pop(pid)
                path = os.path.join(OUTPUT, files[0][0], files[0][1]) if files else ""
                out.write(json.dumps({**j, "state": state, "path": path}, ensure_ascii=False) + "\n")
                out.flush()
                print(f"{j['file']}: {state} ({len(flying)} left)", flush=True)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("analyse")
    s = sub.add_parser("sample")
    s.add_argument("--n", type=int, default=50)
    s.add_argument("--seed", type=int, default=20261008)
    s.add_argument("--out", default="samples.txt")
    r = sub.add_parser("render")
    r.add_argument("--seeds", type=int, default=2)
    r.add_argument("--name", default="samples")
    r.add_argument("--src", default="samples.txt")
    args = ap.parse_args()
    {"analyse": analyse, "sample": sample, "render": render}[args.cmd](args)


if __name__ == "__main__":
    main()
