"""What the bodies in a picture can do at once (user, 2026-10-09: "rules from the body's structure, like
the hand budget: genitals are as many as the people, so with 1girl and 1boy anal and vaginal and oral
cannot all be there").

The cast tags say how many bodies there are; each body brings parts, and each tag that puts a part
to use takes some of them. A prompt asking for more than the bodies have describes no picture the
model can draw: it adds a person, merges two, or grows a limb.

Parts, per body:
  penis: one per boy (and per futanari); a dildo or another sex toy stands in for one more.
    A penis has an end (it is in a mouth, a vagina or an anus) and a shaft (a hand, breasts, feet,
    thighs around it): `paizuri` with `fellatio` is one penis, `vaginal` with `fellatio` is two.
  vagina: one per girl (penis, tongue, fingers or a toy in it).
  anus: one per girl for what is done to hers (anal, plug, anal fingering, anilingus).
  mouth: one per girl and one per boy (fellatio uses hers, cunnilingus his, a kiss one of each, a gag
    hers).
  hands: two per body (hand_load.load_of counts what each tag takes).
  states one body is in, one at a time: posture (standing / sitting / lying / kneeling / squatting /
  all fours), eyes (closed, or open in some way), legs (apart or together), mouth (open or closed),
  and for a couple, one sex position (girl on top / boy on top / from behind / side by side).
  `standing` is never the one dropped (user's rule: standing stays).

budget(names) keeps the tags in the order written while they fit and drops the rest, as the hand
budget does; usage(names) and capacity(names) let a generator refuse a tag before it is taken.
"""
import collections
import json
import os
import re
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "autoloop"))
from hand_load import load_of  # noqa: E402

GIRLS = {"1girl": 1, "2girls": 2, "3girls": 3, "4girls": 4, "5girls": 5, "6+girls": 6, "multiple girls": 2}
BOYS = {"1boy": 1, "2boys": 2, "3boys": 3, "4boys": 4, "5boys": 5, "6+boys": 6, "multiple boys": 2}
OTHERS = {"1other": 1, "2others": 2, "multiple others": 2}
TOYS = re.compile(r"(dildo|sex toy|vibrator|strap-on|anal beads|butt plug|hitachi magic wand|egg vibrator)")
PROTECTED = {"standing"}

# tag -> parts it takes {part: amount}; matched exactly first, then by the patterns below
EXACT = {
    "vaginal": {"penis end": 1, "penis shaft": 1, "vagina": 1},
    "anal": {"penis end": 1, "penis shaft": 1, "anus": 1},
    "fellatio": {"penis end": 1, "girl mouth": 1},
    "irrumatio": {"penis end": 1, "girl mouth": 1},
    "deepthroat": {"penis end": 1, "girl mouth": 1},
    "oral": {"penis end": 1, "girl mouth": 1},      # with one girl and one boy, oral is mostly hers on him
    "licking penis": {"girl mouth": 1},
    "paizuri": {"penis shaft": 1},
    "handjob": {"penis shaft": 1},
    "two-handed handjob": {"penis shaft": 1},
    "footjob": {"penis shaft": 1},
    "thigh sex": {"penis shaft": 1},
    "buttjob": {"penis shaft": 1},
    "hairjob": {"penis shaft": 1},
    "armpit sex": {"penis shaft": 1},
    "double penetration": {"penis end": 2, "penis shaft": 2, "vagina": 1, "anus": 1},
    "triple penetration": {"penis end": 3, "penis shaft": 3, "vagina": 1, "anus": 1, "girl mouth": 1},
    "cunnilingus": {"boy mouth": 1, "vagina": 1},
    "anilingus": {"boy mouth": 1, "anus": 1},
    "breast sucking": {"boy mouth": 1},
    "nipple sucking": {"boy mouth": 1},
    "kiss": {"girl mouth": 1, "boy mouth": 1},
    "french kiss": {"girl mouth": 1, "boy mouth": 1},
    "fingering": {"vagina": 1},
    "anal fingering": {"anus": 1},
    "vaginal object insertion": {"vagina": 1},
    "anal object insertion": {"anus": 1},
    "butt plug": {"anus": 1},
    "anal beads": {"anus": 1},
    "ball gag": {"girl mouth": 1},
    "bit gag": {"girl mouth": 1},
    "gag": {"girl mouth": 1},
    "gagged": {"girl mouth": 1},
    "tape gag": {"girl mouth": 1},
    "cleave gag": {"girl mouth": 1},
    "mouth hold": {"girl mouth": 1},
    "eating": {"girl mouth": 1},
    "drinking": {"girl mouth": 1},
    "smoking": {"girl mouth": 1},
}
# states: tag -> (kind, state); a body is in one state of each kind at a time
STATES = {}
for t in ("standing", "standing on one leg", "standing split", "contrapposto"):
    STATES[t] = ("posture", "standing")
for t in ("sitting", "seiza", "wariza", "yokozuwari", "indian style", "butterfly sitting", "sitting on lap",
          "sitting on person", "sitting on face", "sitting on bed", "sitting on chair", "sitting on floor"):
    STATES[t] = ("posture", "sitting")
for t in ("lying", "on back", "on stomach", "on side", "lying on bed", "lying on person"):
    STATES[t] = ("posture", "lying")
for t in ("kneeling", "on one knee", "on knees"):
    STATES[t] = ("posture", "kneeling")
for t in ("squatting", "spread legs squatting"):
    STATES[t] = ("posture", "squatting")
for t in ("all fours", "top-down bottom-up"):
    STATES[t] = ("posture", "all fours")
for t in ("running", "walking", "jumping"):
    STATES[t] = ("posture", "dynamic")
# bending and leaning say how a body holds its posture, not another posture: `bent over` and `leaning
# forward` go with `standing` (the pair library writes them together 166 and 70 times)
for t in ("bent over",):
    STATES[t] = ("lean", "bent over")
for t in ("leaning back", "leaning forward"):
    STATES[t] = ("lean", "leaning")
STATES["closed eyes"] = ("eyes", "closed")
STATES["eyes closed"] = ("eyes", "closed")
STATES["sleeping"] = [("posture", "lying"), ("eyes", "closed")]
for t in ("one eye closed", "wink", "wide-eyed", "rolling eyes", "half-closed eyes", "crossed eyes",
          "heart-shaped pupils", "symbol-shaped pupils", "star-shaped pupils", "constricted pupils",
          "dilated pupils", "looking at viewer"):
    STATES[t] = ("eyes", "open")
for t in ("spread legs", "legs apart", "wide spread legs", "m legs", "v legs"):
    STATES[t] = ("legs", "apart")
for t in ("legs together", "knees together", "crossed legs", "closed legs", "knees together feet apart"):
    STATES[t] = ("legs", "together")
for t in ("open mouth", ":o", ":d", "tongue out", "screaming", "shouting", "parted lips",
          "teeth", "clenched teeth", "grin", "sharp teeth", "upper teeth only", "lower teeth only",
          "licking", "licking lips", "licking own lips"):
    STATES[t] = ("mouth", "open")
for t in ("closed mouth", ":3", "pout", "pursed lips"):
    STATES[t] = ("mouth", "closed")
STATES["mouth hold"] = ("mouth", "held")
# one surface under the bodies (2026-10-12: the storyboard put her `on bed` and `on couch` at once)
for t in ("on bed", "lying on bed", "sitting on bed", "on couch", "on floor", "sitting on floor", "on chair",
          "sitting on chair", "on desk", "sitting on desk", "on table", "on stomach on bed", "in bed"):
    STATES.setdefault(t, ("surface", t.split(" on ")[-1].replace("on ", "").replace("in ", "")))
# one sleeve length a garment (2026-10-12: `long sleeves` beside `short sleeves` in a v2 outfit)
for t in ("long sleeves", "sleeves past wrists", "sleeves past fingers", "wide sleeves", "oversized sleeves"):
    STATES[t] = ("sleeves", "long")
for t in ("short sleeves", "puffy short sleeves"):
    STATES[t] = ("sleeves", "short")
for t in ("sleeveless", "sleeveless shirt", "sleeveless dress"):
    STATES[t] = ("sleeves", "none")
# the penis is erect or not (user, 2026-10-12: the penis's state is kept)
for t in ("erection", "erection under clothes", "twitching penis", "precum", "precum drip"):
    STATES[t] = ("penis", "erect")
for t in ("flaccid", "softening"):
    STATES[t] = ("penis", "flaccid")
for t in ("cowgirl position", "reverse cowgirl position", "girl on top", "upright straddle",
          "reverse upright straddle", "amazon position"):
    STATES[t] = ("position", "girl on top")
for t in ("missionary", "mating press", "piledriver (sex)", "boy on top"):
    STATES[t] = ("position", "boy on top")
for t in ("doggystyle", "sex from behind", "prone bone", "full nelson", "reverse suspended congress"):
    STATES[t] = ("position", "behind")
STATES["spooning"] = ("position", "side")

for t in ("indoors", "bedroom", "living room", "classroom", "bathroom", "kitchen"):
    STATES[t] = ("environment", "indoor")
for t in ("outdoors", "sky", "cloudy sky", "beach", "ocean"):
    STATES[t] = ("environment", "outdoor")

for t in ("pixie cut", "buzz cut", "very short hair"):
    STATES[t] = ("hair_length", "short")
for t in ("very long hair", "absurdly long hair", "ponytail", "twintails", "twin braids", "side ponytail", "high ponytail"):
    STATES[t] = ("hair_length", "long")

# What a body wears, by region (user, 2026-10-10: "decide dressed or undressed first, then write the
# tags"): the top and the bottom are each bare or covered. `nude` bares both, `topless` the top,
# `bottomless` the bottom; a garment covers its region (a dress, a swimsuit, a uniform both). A garment
# pulled aside, lifted or open is still worn, so it covers. Legwear, footwear, gloves, hats, jewellery
# and `naked <x>` (only that one thing) say nothing about it, and go with a bare body as well.
BARE_BOTH = {"nude", "completely nude", "naked"}
BARE_TOP = {"topless", "topless female"}
BARE_BOTTOM = {"bottomless"}
TOP_WEAR = re.compile(r"\b(shirt|blouse|t-shirt|sweater|hoodie|jacket|coat|cardigan|vest|crop top|tank top|tube top|"
                      r"camisole|bra|bikini top|serafuku|sailor collar|turtleneck|sweatshirt|tunic|corset|blazer|"
                      r"parka|capelet|halterneck|sports bra|undershirt)\b")
BOTTOM_WEAR = re.compile(r"\b(skirt|miniskirt|shorts|pants|jeans|trousers|panties|thong|bikini bottom|buruma|"
                         r"bloomers|hakama|g-string|briefs|boxers|loincloth)\b")
WHOLE_WEAR = re.compile(r"\b(dress|swimsuit|leotard|bodysuit|kimono|yukata|robe|gown|uniform|plugsuit|jumpsuit|"
                        r"overalls|qipao|china dress|sundress|nightgown|negligee|babydoll|wetsuit|catsuit|unitard|"
                        r"bikini|playboy bunny|maid|habit|cheongsam|armor|suit)$")
NOT_WORN = re.compile(r"(^naked |unworn|removed|headdress|\bhat\b|headband|headwear|holding|print$|pattern|"
                      r"^no |\btan\b|tanlines|\bon head\b|\bon hip\b|\baround waist\b|\bon shoulders\b)")


# Clothes moved, not off (2026-10-12): `clothes lift` beside `nude` asks for clothes the prompt has taken
# away. The stage round's foreplay pictures with both were thrown out 56% (16), against 22% nude alone. A
# displacement needs the region it moves covered, so a bare region refuses it and a covered one keeps it.
DISPLACED = {"clothes lift": ("top",), "lifting own clothes": ("top",), "clothes pull": ("top",),
             "pulling own clothes": ("top",), "open clothes": ("top",), "undressing": ("top",),
             "partially undressed": ("top",), "partially unbuttoned": ("top",), "unbuttoned": ("top",),
             "lifted by self": ("top",), "clothing aside": ("bottom",), "clothes aside": ("bottom",),
             "clothes down": ("top",), "undressing another": ("top",)}


# who is dressed, said of the pair (2026-10-12: `clothed female nude male` beside `completely nude`)
CLOTHED_HER = {"clothed female nude male", "clothed sex"}
BARE_HER = {"clothed male nude female"}


def clothing_states(tag):
    if tag in CLOTHED_HER:
        return [("top", "covered"), ("bottom", "covered")]
    if tag in BARE_HER:
        return [("top", "bare"), ("bottom", "bare")]
    if tag == "underwear":
        return [("top", "covered"), ("bottom", "covered")]
    d = DISPLACED.get(tag)
    if d:
        return [(region, "covered") for region in d]
    if tag in BARE_BOTH:
        return [("top", "bare"), ("bottom", "bare")]
    if tag in BARE_TOP:
        return [("top", "bare")]
    if tag in BARE_BOTTOM:
        return [("bottom", "bare")]
    if NOT_WORN.search(tag) or "male" in tag.split():
        return []
    if WHOLE_WEAR.search(tag):
        return [("top", "covered"), ("bottom", "covered")]
    out = []
    if TOP_WEAR.search(tag):
        out.append(("top", "covered"))
    if BOTTOM_WEAR.search(tag):
        out.append(("bottom", "covered"))
    return out


# What the frame shows (user, 2026-10-10: "a frame that leaves a part out conflicts with what is worn or
# done there"). A framing tag puts the regions it leaves out of the picture; a tag the app's lexicon
# places in such a region (shoes on the feet, a blush on the face) needs it in. One frame per picture.
# Measured on the loop's renders (12,921, failure 13.5%): `upper body` with a feet tag 33% against 6%
# (z 9.8), groin 32% against 9%, legs 19% against 5%; `cowboy shot` with feet 34% against 11% (z 8.1);
# `close-up` with legs 32% against 5%; `cropped torso` with feet 85% against 36%, with hair 58% against
# 20%; `head out of frame` with a mouth tag 15% against 0%; `full body` with nothing.
FRAME_OUT = {
    "portrait": {"feet", "legs", "groin"},
    "close-up": {"feet", "legs", "groin"},
    "upper body": {"feet", "legs", "groin"},
    "cowboy shot": {"feet"},
    "cropped legs": {"feet"},
    "feet out of frame": {"feet"},
    "lower body": {"head", "face", "eyes", "mouth", "hair"},
    "head out of frame": {"head", "face", "eyes", "feet", "legs"},
    "eyes out of frame": {"eyes", "feet"},
    "cropped torso": {"head", "face", "eyes", "mouth", "hair", "legs", "feet"},
    "covering face": {"face", "mouth"},
    "covering own face": {"face", "mouth"},
    "facepalm": {"face", "mouth"},
    "full body": set(),
    "wide shot": set(),
}
VISIBLE = {"feet", "legs", "groin", "head", "face", "eyes", "mouth", "hair"}
_REGIONS = None


def region_of(tag):
    """The app lexicon's region for the tag (lexicon_regions.json, written from `preference-lab --lexicon`)."""
    global _REGIONS
    if _REGIONS is None:
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "lexicon_regions.json")
        _REGIONS = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {}
    return _REGIONS.get(tag)


def frame_states(tag):
    if tag in FRAME_OUT:
        return [("frame", tag)] + [("vis:" + r, "out") for r in sorted(FRAME_OUT[tag])]
    if STATES.get(tag, ("",))[0] == "posture":
        return []                 # a posture is the whole body's: the frame may show only part of it
    if tag in GIRLS or tag in BOYS or tag in OTHERS or tag in ("hetero", "yuri", "yaoi", "solo", "solo focus"):
        return []                 # the cast is no part of a body (the lexicon puts `hetero` in the groin)
    r = region_of(tag)
    return [("vis:" + r, "in")] if r in VISIBLE else []


# The wardrobe, one garment a slot (user, 2026-10-10: improve the tree). Measured on the loop's renders
# (13,121, failure 13.5%): two different tops 20.1% (z 8.0), legwear 24.9% (z 5.3), underwear 20.3%
# (z 4.9), outerwear 22.3% (z 3.8); and the more slots an outfit fills, the more it fails: 0 slots 6.3%,
# 1 8.3%, 2 11.5%, 3 18.0%, 4 22.5%, 5 32.7% — so at most WARDROBE_SLOTS. `white shirt` beside `shirt`
# is one shirt (the slot holds the garment's noun). A whole outfit (a dress, a swimsuit) is left to the
# dress decision above; it is not a slot here, since `school uniform` is worn with its shirt and skirt.
SLOT_WEAR = {
    "top": re.compile(r"\b(shirt|blouse|t-shirt|sweater|hoodie|crop top|tank top|tube top|camisole|turtleneck|"
                      r"sweatshirt|tunic)$"),
    "outer": re.compile(r"\b(jacket|coat|cardigan|vest|blazer|parka|cape|capelet|cloak)$"),
    "bottom": re.compile(r"\b(skirt|miniskirt|shorts|pants|jeans|trousers|hakama|buruma)$"),
    "under top": re.compile(r"\b(bra|bikini top|sports bra)$"),
    "under bottom": re.compile(r"\b(panties|thong|g-string|bikini bottom)$"),
    "legwear": re.compile(r"\b(thighhighs|pantyhose|socks|kneehighs|leggings|stockings|over-kneehighs|leg warmers)$"),
    "footwear": re.compile(r"\b(shoes|boots|high heels|sandals|sneakers|loafers|slippers|mary janes|pumps|geta)$"),
    # one whole outfit (a dress, a swimsuit, a uniform): 2+ outfits failed 3.5x (failure-causes, 2026-10-03), and
    # the v2 storyboard put a swimsuit and a police uniform on one girl (2026-10-12)
    "whole": re.compile(r"\b(dress|sundress|swimsuit|one-piece swimsuit|leotard|bodysuit|kimono|yukata|robe|gown|"
                        r"uniform|serafuku|plugsuit|jumpsuit|overalls|qipao|china dress|nightgown|negligee|babydoll|"
                        r"wetsuit|catsuit|unitard|playboy bunny|armor|suit|bikini)$"),
}
WARDROBE_SLOTS = 4
MOD = "#said"
SLOT_NOT = re.compile(r"(aside|lift|pull|open|unbuttoned|removed|unworn|around|torn|partially|down|naked|holding|"
                      r"print|pattern|^no |adjusting|on head|on hip|removing|grab|tug)")


def wardrobe_states(tag):
    if SLOT_NOT.search(tag) or "male" in tag.split():
        return []
    for slot, rx in SLOT_WEAR.items():
        m = rx.search(tag)
        if m:
            # the slot holds one garment, and one way of saying it: `blue skirt` and `green skirt` are two skirts,
            # `skirt` beside either is the same one said plainly (2026-10-12: a storyboard outfit had blue, green
            # and purple skirts)
            out = [("wear:" + slot, m.group(1))]
            if tag != m.group(1):
                out.append(("wear:" + slot + MOD, tag))
            return out
    return []


# A back view (user, 2026-10-10): a face shown from behind needs the head turned. Measured: a back view
# with a face or mouth tag and no `looking back` failed 27.3% (z 9.6); with `looking back` 12.3%, as
# anything else. So a back view refuses face tags until the head turns, and repair() writes the turn in.
BACK_VIEW = {"from behind", "facing away", "back focus", "back"}
LOOK_BACK = {"looking back"}
FACE_REGIONS = {"face", "mouth"}
FRONT_EXPOSURE = {
    "cleavage", "underboob", "sideboob", "areola", "areola slip", "nipples",
    "stomach", "navel", "midriff", "cleft of venus", "bare stomach"
}
FEET_TAGS = {"feet", "bare feet", "barefoot", "shoes", "boots", "high heels", "sandals", "sneakers", "toes", "anklet"}
LOWER_DETAIL_TAGS = {"micro shorts", "string panties", "panty straps", "crotch seam", "white panties", "black panties"}
LOWER_BODY_TAGS = {"thighhighs", "black thighhighs", "skirt", "pleated skirt", "miniskirt", "pants", "shorts", "panties", "legs", "feet", "barefoot", "shoes", "boots"}
UPPER_FRAMING = {"upper body", "portrait", "close-up", "cowboy shot"}
LOWER_FRAMING = {"lower body"}


def view_states(tag):
    if tag in BACK_VIEW:
        return [("view", "back")]
    if tag in LOOK_BACK:
        return [("look back", "yes")]
    if region_of(tag) in FACE_REGIONS and STATES.get(tag, ("",))[0] != "posture":
        return [("face", "shown")]
    return []


def states_of(tag):
    """[(kind, state)] a tag puts a body (or the picture's frame) in."""
    s = STATES.get(tag)
    res = (s if isinstance(s, list) else [s]) if s else []
    return res + clothing_states(tag) + frame_states(tag) + wardrobe_states(tag) + view_states(tag)


def cast(names):
    """(girls, boys, others, penises) of a prompt; a prompt with no cast tag is one girl."""
    S = set(names)
    g = max([n for t, n in GIRLS.items() if t in S] or [0])
    b = max([n for t, n in BOYS.items() if t in S] or [0])
    o = max([n for t, n in OTHERS.items() if t in S] or [0])
    if g + b + o == 0:
        g = 1
    futa = 1 if any("futanari" in t for t in S) else 0
    toy = 1 if any(TOYS.search(t) for t in S) else 0
    return g, b, o, b + futa + toy


def capacity(names):
    g, b, o, p = cast(names)
    people = g + b + o
    return {"penis end": p, "penis shaft": p, "vagina": g, "anus": g, "girl mouth": g + o, "boy mouth": b + o,
            "hands": 2 * people, "posture": 1, "eyes": g + o or people, "legs": people, "mouth": people,
            # dressed or bare is said of her: the garments a girl-and-boy prompt names are hers (his carry `male`)
            "top": g + o or people, "bottom": g + o or people, "wardrobe": WARDROBE_SLOTS * people,
            "environment": 1, "hair_length": people, "lean": people, "penis": max(p, 1), "surface": 1,
            **{"wear:" + k: people for k in SLOT_WEAR},
            "position": min(g + o, b + (1 if any("futanari" in t for t in names) else 0)) or 1}


def parts_of(tag):
    """{part: amount} a tag takes (hands from hand_load), and the [(kind, state)] it puts a body in."""
    out = dict(EXACT.get(tag, {}))
    h = load_of(tag)
    if h:
        out["hands"] = out.get("hands", 0) + h
    return out, states_of(tag)


def fits(used, states, tag, cap, st=None):
    """Would the tag fit beside what is already used / in force? `st` overrides its states (a pair
    generator counts only the girl's clothes)."""
    parts, sts = parts_of(tag)
    if st is not None:
        sts = st
    for k, n in parts.items():
        if used.get(k, 0) + n > cap.get(k, 0):
            return False
    for kind, x in sts:
        have = states.get(kind, set())
        if x not in have and len(have) + 1 > cap.get(kind, 1):
            return False
    new_slots = {k for k, _ in sts if k.startswith("wear:") and not k.endswith(MOD) and not states.get(k)}
    if new_slots and len([k for k, v in states.items() if k.startswith("wear:") and not k.endswith(MOD) and v]) +             len(new_slots) >             cap.get("wardrobe", WARDROBE_SLOTS):
        return False
    kinds = {k for k, _ in sts}
    turned = "look back" in kinds or states.get("look back")
    if "view" in kinds and states.get("face") and not turned:
        return False              # a back view after a face: not without the head turned
    if "face" in kinds and "back" in states.get("view", ()) and not turned:
        return False              # a face in a back view: not without the head turned
    return True


def add(used, states, tag, st=None):
    parts, sts = parts_of(tag)
    if st is not None:
        sts = st
    for k, n in parts.items():
        used[k] = used.get(k, 0) + n
    for kind, x in sts:
        states.setdefault(kind, set()).add(x)


def line_states(names):
    """{kind: {state}} a library line puts its body in, for the clothes (the decision a generated
    prompt then keeps to). Where the line contradicts itself, bare wins: `nude` is said on purpose,
    while the garments beside it are mostly the outfit the character is drawn in elsewhere (18% of the
    library's girl-and-boy lines write both)."""
    out = {}
    for t in names:
        for kind, x in clothing_states(t):
            if out.get(kind) != "bare":
                out[kind] = x
    return {k: {v} for k, v in out.items()}


EXPOSED_TAGS = {
    "navel": "torso", "stomach": "torso", "midriff": "torso", "bare stomach": "torso", "abs": "torso",
    "nipples": "chest", "areola": "chest", "underboob": "chest", "sideboob": "chest",
    "bra": "chest", "sports bra": "chest", "bikini top": "chest",
    "pussy": "groin", "cameltoe": "groin", "anus": "groin",
    "panties": "groin", "thong": "groin", "g-string": "groin", "bikini bottom": "groin",
    "barefoot": "bare_feet", "bare feet": "bare_feet", "bare toes": "bare_feet",
    "bare legs": "bare_legs", "bare thighs": "bare_legs",
}

OPEN_TOP_EXCEPTIONS = re.compile(
    r"\b(crop top|crop jacket|tube top|halterneck|cleavage|plunging|low-cut|open clothes|open shirt|"
    r"unbuttoned|partially unbuttoned|clothes lift|shirt lift|see-through|translucent|sheer|topless|nude|"
    r"cutout|front cutout|stomach cutout|navel cutout|heart cutout|midriff|revealing|torn clothes|unworn clothes)\b"
)

OPEN_BOTTOM_EXCEPTIONS = re.compile(
    r"\b(clothes aside|panties aside|lifted skirt|skirt lift|pants down|unbuttoned|bottomless|nude|"
    r"see-through|translucent|sheer|torn clothes|undressing|pulling own clothes|unworn clothes|open clothes)\b"
)

UNWORN_FOOTWEAR_EXCEPTIONS = re.compile(
    r"\b(unworn|removed|toeless|sandals|geta|zouri)\b"
)


def clothing_occlusions(names):
    """Regions occluded by clothing, taking opening/cutout exceptions into account."""
    s = " ".join(names).lower()
    occluded = set()
    has_top = any(t in names for t in ["sweater", "turtleneck", "hoodie", "shirt", "blouse", "jacket", "coat",
                                        "cardigan", "vest", "sweatshirt", "serafuku", "tunic", "suit", "armor"])
    if has_top:
        if not OPEN_TOP_EXCEPTIONS.search(s):
            occluded.add("chest")
            occluded.add("torso")
        elif "cleavage" in s:
            if not any(k in s for k in ["crop", "midriff", "navel", "stomach", "cutout"]):
                occluded.add("torso")

    has_pants = any(t in names for t in ["pants", "jeans", "trousers", "hakama", "overalls", "jumpsuit"])
    has_shorts = any("shorts" in t or "hotpants" in t or "bloomers" in t or "buruma" in t for t in names)
    has_skirt = any("skirt" in t for t in names) and not any("miniskirt" in t or "microskirt" in t for t in names)
    if has_pants:
        if not OPEN_BOTTOM_EXCEPTIONS.search(s):
            occluded.add("groin")
            occluded.add("bare_legs")
    elif has_shorts:
        if not OPEN_BOTTOM_EXCEPTIONS.search(s):
            occluded.add("groin")
    elif has_skirt:
        if not OPEN_BOTTOM_EXCEPTIONS.search(s):
            occluded.add("groin")

    has_whole = any(t in names for t in ["dress", "kimono", "yukata", "robe", "gown", "uniform", "nightgown"])
    if has_whole:
        if not OPEN_TOP_EXCEPTIONS.search(s):
            occluded.add("chest")
            occluded.add("torso")
        if not OPEN_BOTTOM_EXCEPTIONS.search(s):
            occluded.add("groin")

    has_footwear = any(t in names for t in ["shoes", "boots", "sneakers", "loafers", "high heels", "pumps", "slippers", "uwabaki"])
    has_socks = any(t in names for t in ["socks", "kneehighs", "thighhighs", "pantyhose", "tights", "stockings"])
    if (has_footwear or has_socks) and not UNWORN_FOOTWEAR_EXCEPTIONS.search(s):
        occluded.add("bare_feet")

    if any(t in names for t in ["pantyhose", "tights"]):
        occluded.add("bare_legs")

    return occluded


SEX_ACTS = {
    "sex", "vaginal", "anal", "paizuri", "oral", "cunnilingus", "fellatio",
    "deep penetration", "mating press", "missionary", "doggystyle", "cowgirl position",
    "clothed sex", "sex from behind", "double penetration", "spitroast", "tribadism"
}
UNWORN_ASIDE = {
    "unworn", "unworn clothes", "clothes aside", "clothing aside", "panties aside", "lifted skirt",
    "skirt lift", "open clothes", "unbuttoned", "partially unbuttoned", "clothes lift",
    "undressing", "jacket removed", "shirt lift", "panties removed"
}
NON_STANDING_POSITIONS = {
    "missionary", "mating press", "doggystyle", "sex from behind",
    "cowgirl position", "reverse cowgirl position", "girl on top",
    "spooning", "piledriver (sex)", "prone bone"
}


# The repair rules (user, 2026-10-12: fix the coin flips). Each is a named, deterministic edit of a written
# prompt, so the loop can test each on its own (same prompt, same seed, as written against as edited) and
# one that changes nothing leaves the prompt as it was. Where two decisions clash, the one the generation
# tree takes first wins: the frame and the view before the parts in them, the garment before its details,
# the act before the clothes it needs moved. Rules the loop already tests or has adopted on its own are not
# here (`closed mouth` / `parted lips`, `cropped legs`, `cropped torso`: the program drops those).
UPPER_FACE = {"blush", "wink", "closed eyes", "one eye closed", "eyebrows", "forehead"}
MOUTH_TAGS = {"open mouth", "closed mouth", "parted lips", "grin", "pout", "teeth", ":3", ":d", ":o"}
SLEEVELESS = {"tank top", "tube top", "strapless"}
LONG_SLEEVES = {"long sleeves", "wide sleeves", "oversized sleeves"}
SLEEVE_COVER = {"cardigan", "shrug", "bolero", "detached sleeves", "arm warmers", "gloves", "elbow gloves"}
COVERING_FACE = {"covering face", "covering own face", "facepalm", "hiding face"}


def _without(names, drop):
    return [t for t in names if t not in drop]


def rule_look_back(names):
    """A back view with a face in it: the head turned (`looking back` written in). Measured: 27.3%
    without against 12.3% with (z 9.6)."""
    if not set(names) & BACK_VIEW or set(names) & LOOK_BACK:
        return names
    faces = [i for i, t in enumerate(names) if region_of(t) in FACE_REGIONS]
    if not faces:
        return names
    back = next(i for i, t in enumerate(names) if t in BACK_VIEW)
    return names[:min(back, faces[0])] + ["looking back"] + names[min(back, faces[0]):]


def rule_back_over_front(names):
    """A back view and front exposure (nipples, navel ...): the view was decided first, the front goes."""
    if set(names) & BACK_VIEW and set(names) & FRONT_EXPOSURE:
        return _without(names, FRONT_EXPOSURE)
    return names


def rule_comic(names):
    """`comic` asks for panels (68% split-view failure)."""
    return _without(names, {"comic"})


def rule_frame_over_parts(names):
    """A part the frame leaves out goes, the frame stays: feet under an upper frame or `feet out of
    frame` (upper body + feet 33% against 6%, cowboy shot + feet 34% against 11%), the face under
    `lower body`, the upper face under `head out of frame` (the mouth may stay, the user's call)."""
    S = set(names)
    drop = set()
    if S & (UPPER_FRAMING | {"feet out of frame"}):
        drop |= S & FEET_TAGS
    if S & LOWER_FRAMING:
        drop |= {t for t in names if t in ("smile", "blush", "grin", "pout") or region_of(t) in FACE_REGIONS}
    if "head out of frame" in S:
        drop |= {t for t in names if t not in MOUTH_TAGS and region_of(t) != "mouth"
                 and (region_of(t) in ("head", "eyes", "face") or t in UPPER_FACE)}
    return _without(names, drop) if drop else names


def rule_low_angle_gaze(names):
    """From below, looking up: the camera angle stays, the upward gaze goes."""
    if "from below" in names and "looking up" in names:
        return _without(names, {"looking up"})
    return names


def rule_sleeves(names):
    """A sleeveless top with long sleeves and nothing to wear them on: the garment stays, the sleeves go."""
    S = set(names)
    if not (S & SLEEVELESS and S & LONG_SLEEVES):
        return names
    outer = any(SLOT_WEAR["outer"].search(t) for t in names if not SLOT_NOT.search(t)) or S & SLEEVE_COVER
    return names if outer else _without(names, LONG_SLEEVES)


def rule_floor_position(names):
    """A floor or bed position beside `standing` (not standing sex): the position stays, `standing`
    goes (user, 2026-10-10)."""
    S = set(names)
    if S & NON_STANDING_POSITIONS and "standing" in S and "standing sex" not in S:
        return _without(names, {"standing"})
    return names


def rule_undress_cue(names):
    """A sex act with clothes on: a cue that they are off or moved aside, written after the first act,
    so the picture is one scene and not a clothed and an unclothed panel (sex + jacket/coat 46.3%
    against 19.7%)."""
    S = set(names)
    if not S & SEX_ACTS or S & UNWORN_ASIDE:
        return names
    worn = lambda rx: any(rx.search(t) for t in names if not NOT_WORN.search(t))
    has_outer = any(SLOT_WEAR["outer"].search(t) for t in names if not SLOT_NOT.search(t))
    has_top, has_bottom, has_whole = worn(TOP_WEAR), worn(BOTTOM_WEAR), worn(WHOLE_WEAR)
    if S & BARE_BOTH:
        cue = "unworn clothes" if has_outer or has_top or has_bottom or has_whole else None
    elif has_outer:
        cue = "unworn clothes"
    elif has_bottom or has_whole:
        cue = ("lifted skirt" if any("skirt" in t for t in names)
               else "panties aside" if any("panties" in t for t in names) else "clothes aside")
    elif "paizuri" in S and has_top:
        cue = "open clothes"
    else:
        cue = None
    if cue is None:
        return names
    i = min(names.index(t) for t in names if t in SEX_ACTS) + 1
    return names[:i] + [cue] + names[i:]


def rule_occlusion(names):
    """What the clothes cover is not shown: navel or nipples under an opaque top, panties or pussy under
    pants or a skirt, bare feet in shoes (shoes + barefoot 49.0% against 18.9%), unless the prompt opens
    them (crop top, cleavage, lifted skirt ...); and the face under a hand covering it."""
    occ = clothing_occlusions(names)
    cover = bool(set(names) & COVERING_FACE)
    out = [t for t in names if not (t in EXPOSED_TAGS and EXPOSED_TAGS[t] in occ)
           and not (cover and t not in COVERING_FACE and region_of(t) in FACE_REGIONS)]
    return out if len(out) < len(names) else names


# in the generation tree's order: the frame and the view, then the clothes and the act's needs
RULES = {
    "comic": rule_comic,
    "look back": rule_look_back,
    "back over front": rule_back_over_front,
    "frame over parts": rule_frame_over_parts,
    "low angle gaze": rule_low_angle_gaze,
    "sleeves": rule_sleeves,
    "floor position": rule_floor_position,
    "undress cue": rule_undress_cue,
    "occlusion": rule_occlusion,         # after the cues: a lifted skirt shows what is under it
}


# Challengers to answers the loop adopted (user, 2026-10-12: the rules written on 10-10/11 were not
# duplicates of the loop's; they meant something else). The loop's answers delete the tag: `cropped legs`
# and `cropped torso` go (their tagger tests, 10-09/10), `closed mouth` goes beside `parted lips` (its site
# test, 10-11). The rules written with the user keep what the prompt asked for and remove what clashes with
# it: a cropped frame keeps a frame and loses the parts it cannot show (the user's point of 10-10: leg and
# foot wear clash with a frame that leaves the legs out), and a mouth clash keeps one of the two mouths,
# not always the same one, so neither expression is lost from what the generator makes. They were written
# as coin flips between two answers; here each answer is its own rule, and the loop tests it against the
# adopted one on the same prompt and seed (autoloop_hazard.CHALLENGE_TESTS).
LEG_PARTS = FEET_TAGS | LOWER_DETAIL_TAGS


def rule_cropped_legs_parts(names):
    """`cropped legs` stays; the feet and the lower details it leaves out go."""
    return _without(names, LEG_PARTS) if "cropped legs" in names and set(names) & LEG_PARTS else names


def rule_cropped_legs_cowboy(names):
    """`cropped legs` becomes `cowboy shot` (the frame it nearly is); the feet and lower details go."""
    if "cropped legs" not in names:
        return names
    return ["cowboy shot" if t == "cropped legs" else t for t in names if t not in LEG_PARTS]


def rule_cropped_torso_reframe(names):
    """`cropped torso` becomes the frame the prompt is about: `close-up` when it shows a face (the lower
    body going), `lower body` when it does not."""
    if "cropped torso" not in names:
        return names
    face = any(region_of(t) in FACE_REGIONS or t in ("face", "smile", "blush") for t in names)
    if face:
        return ["close-up" if t == "cropped torso" else t for t in names if t not in LOWER_BODY_TAGS]
    return ["lower body" if t == "cropped torso" else t for t in names]


def rule_mouth_first(names):
    """`closed mouth` and `parted lips`: the one written first stays (the loop's answer always keeps
    `parted lips`)."""
    if "closed mouth" in names and "parted lips" in names:
        later = max(("closed mouth", "parted lips"), key=names.index)
        return _without(names, {later})
    return names


CHALLENGERS = {
    "cropped legs: parts out": rule_cropped_legs_parts,
    "cropped legs: cowboy shot": rule_cropped_legs_cowboy,
    "cropped torso: reframe": rule_cropped_torso_reframe,
    "mouth: first written": rule_mouth_first,
}


def repair(names, rules=None):
    """The rules in order (all of them, or those named), then the budget."""
    names = list(names)
    for name, rule in RULES.items():
        if rules is None or name in rules:
            names = rule(names)
    return budget(names)


def budget(names):
    """The tags kept: protected ones first, then the rest in the order written, each while it fits."""
    cap = capacity(names)
    used, states, keep = {}, {}, set()
    for t in [t for t in names if t in PROTECTED] + [t for t in names if t not in PROTECTED]:
        if t in keep:
            continue
        if fits(used, states, t, cap):
            add(used, states, t)
            keep.add(t)
    return [t for t in names if t in keep]


def over(names):
    return len(budget(names)) < len(names)


if __name__ == "__main__":
    for prompt in ["1girl, 1boy, hetero, sex, vaginal, anal, fellatio, blush",
                   "1girl, 1boy, hetero, paizuri, fellatio, cum",
                   "1girl, 1boy, hetero, vaginal, dildo, anal object insertion",
                   "1girl, 1boy, hetero, vaginal, handjob, kiss, fellatio",
                   "1girl, solo, fellatio, blush",
                   "1girl, solo, dildo, fellatio",
                   "1girl, solo, sitting, standing, lying, closed eyes, one eye closed, spread legs, legs together",
                   "1girl, 2boys, vaginal, fellatio, spitroast",
                   "1girl, 1boy, cowgirl position, missionary, girl on top, doggystyle",
                   "1girl, solo, holding phone, v, hands on hips, arms up"]:
        names = [t.strip() for t in prompt.split(",")]
        b = budget(names)
        print(f"{prompt}\n   -> dropped {[t for t in names if t not in b]}")
