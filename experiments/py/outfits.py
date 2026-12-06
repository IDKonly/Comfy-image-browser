"""A prompt's clothing, split into the outfits it describes.

One prompt can dress the girl twice — `bikini, swimsuit, dress, white dress, shirt, grey skirt` is
a swimsuit, a dress and a shirt-and-skirt — and the model answers with one figure per outfit.
An outfit is one whole-garment family (a swimsuit, a dress, a uniform…) or a set of separates
(tops with bottoms):

- `dress` and `white dress` are one dress; `white dress` and `blue dress` are two.
- A uniform, a maid outfit, pajamas, a kimono take the pieces they are made of (`serafuku` and
  its skirt are one outfit), as long as no piece comes twice in different colours.
- Tops go with the bottoms when there are bottoms (with every set of them, when the bottoms are
  two outfits), otherwise they layer over the whole garment. A tag can therefore sit in two outfits.
- Legwear and footwear are not outfits; they come back apart.

Measured on the modifier round (2026-10-02): with `solo` written, a prompt of two or more outfits
failed 25.7% against 11.6% for one (Mantel–Haenszel OR 2.8 holding `solo`, standing, hair and glasses).
"""
import collections
import re

COLOURS = {"red", "blue", "green", "yellow", "purple", "pink", "orange", "black", "grey", "gray", "aqua", "brown",
           "white", "silver", "gold", "golden", "beige", "navy", "light blue", "dark blue", "khaki", "cream", "teal",
           "maroon", "lavender"}
# Outfits made of pieces: a uniform's shirt and skirt, a maid's dress, pajama pants, a kimono's hakama
# are the outfit itself, not a second one.
COMPOSITE = {"school uniform", "uniform", "maid", "sleepwear", "suit", "tracksuit", "kimono"}
ABSORBS = {"maid": {"dress"}, "school uniform": {"dress"}}
FAMILY = {  # head -> whole-outfit family
    "bikini": "swimwear", "swimsuit": "swimwear", "wetsuit": "swimwear", "swimwear": "swimwear",
    "dress": "dress", "gown": "dress", "sundress": "dress", "qipao": "dress", "cheongsam": "dress",
    "nightgown": "sleepwear", "pajamas": "sleepwear", "negligee": "sleepwear", "babydoll": "sleepwear",
    "kimono": "kimono", "yukata": "kimono", "furisode": "kimono", "hanfu": "hanfu",
    "serafuku": "school uniform", "school uniform": "school uniform", "uniform": "uniform",
    "maid": "maid", "maid apron": "maid",
    "leotard": "leotard", "bodysuit": "bodysuit", "plugsuit": "bodysuit", "bodystocking": "bodystocking",
    "playboy bunny": "leotard", "armor": "armor", "robe": "robe", "jumpsuit": "jumpsuit", "overalls": "overalls",
    "tracksuit": "tracksuit", "track suit": "tracksuit", "suit": "suit", "habit": "nun",
}
TOPS = ["shirt", "blouse", "sweater", "hoodie", "jacket", "coat", "blazer", "cardigan", "tank top", "crop top",
        "camisole", "t-shirt", "tube top", "vest", "bustier", "corset", "parka", "windbreaker", "top"]
BOTTOMS = ["skirt", "miniskirt", "pants", "shorts", "jeans", "trousers", "hakama"]
LEGWEAR = ["thighhighs", "pantyhose", "stockings", "kneehighs", "socks", "leggings", "tights"]
FEET = ["boots", "shoes", "sneakers", "sandals", "heels", "loafers", "slippers", "geta", "pumps"]
# Tags that name a garment but describe something done to it, or a part of it, are not a garment worn.
SKIP = re.compile(r"\b(under|unworn|removed|adjusting|lift|lifted|pull|pulled|aside|grab|tug|in mouth|on head|around|"
                  r"holding|no|without|tied|print|trim|trimmed|cutout|strap|straps|bow|frills?|collar|sleeves?|"
                  r"pocket|buttons?|zipper|hem|belt|ribbon|flower|tie|removing|open|unbuttoned|undone)\b")
NOT_A_GARMENT = {"bikini top only", "dress shirt", "shirt dress", "sweater dress", "suit jacket", "bikini armor"}
ALIAS = {"bikini top": "bikini", "bikini bottom": "bikini", "bikini top only": "bikini", "dress shirt": "shirt",
         "shirt dress": "dress", "sweater dress": "dress", "suit jacket": "jacket", "bikini armor": "armor",
         "high heels": "heels", "miniskirt": "skirt", "jeans": "pants", "torn jeans": "pants",
         "sailor dress": "dress", "china dress": "dress", "wedding dress": "dress", "one-piece swimsuit": "swimsuit",
         "school swimsuit": "swimsuit", "competition swimsuit": "swimsuit", "highleg swimsuit": "swimsuit",
         "highleg leotard": "leotard"}


def head_of(tag, heads):
    for h in sorted(heads, key=len, reverse=True):
        if tag == h or tag.endswith(" " + h):
            return h
    return None


def colour_of(tag):
    words = tag.split()
    for n in (2, 1):
        if " ".join(words[:n]) in COLOURS:
            return " ".join(words[:n])
    return None


def split(tags):
    """([{"kind", "tags"}], legwear tags, footwear tags) for a prompt's tags, in their order."""
    wholes = collections.defaultdict(list)    # family -> tags
    tops, bottoms, legs, feet = [], [], [], []
    for t in tags:
        if SKIP.search(t) and t not in ALIAS:
            continue
        a = ALIAS.get(t, t)
        h = head_of(a, FAMILY)
        if h and (a == h or a not in NOT_A_GARMENT):
            wholes[FAMILY[h]].append(t)
            continue
        if head_of(a, BOTTOMS):
            bottoms.append(t)
        elif head_of(a, TOPS):
            tops.append(t)
        elif head_of(a, LEGWEAR):
            legs.append(t)
        elif head_of(a, FEET):
            feet.append(t)
    # a composite outfit takes the dress it is made of
    for fam, takes in ABSORBS.items():
        if fam in wholes:
            for other in takes:
                if other in wholes and len({colour_of(t) for t in wholes[other] if colour_of(t)}) <= 1:
                    wholes[fam] += wholes.pop(other)
    composite = next((f for f in wholes if f in COMPOSITE), None)
    outfits = []
    for fam, ts in wholes.items():
        # one garment per colour; uncoloured mentions join the first
        by_colour = collections.OrderedDict()
        for t in ts:
            c = colour_of(t)
            if c:
                by_colour.setdefault(c, []).append(t)
        plain = [t for t in ts if not colour_of(t)]
        if len(by_colour) <= 1:
            outfits.append({"kind": fam, "tags": ts})
        else:
            groups = list(by_colour.values())
            groups[0] = plain + groups[0]
            outfits += [{"kind": fam, "tags": g} for g in groups]
    if bottoms:
        # two skirts of different colours are two outfits
        bc = collections.OrderedDict()
        for t in bottoms:
            bc.setdefault((head_of(ALIAS.get(t, t), BOTTOMS), colour_of(t)), []).append(t)
        kinds = collections.defaultdict(list)
        for (h, c), ts in bc.items():
            kinds[h].append((c, ts))
        sets = []
        for h, cs in kinds.items():
            coloured = [ts for c, ts in cs if c]
            plain = [t for c, ts in cs if not c for t in ts]
            if len(coloured) <= 1:
                sets.append(plain + (coloured[0] if coloured else []))
            else:
                coloured[0] = plain + coloured[0]
                sets += coloured
        # Tops go with the bottoms. With two sets of bottoms (a grey skirt and a pink one) nothing says
        # which the shirt belongs to, so both sets have it.
        sets = [tops + s for s in sets]
        if composite and len(sets) == 1:
            next(o for o in outfits if o["kind"] == composite)["tags"] += sets[0]
        else:
            outfits += [{"kind": "separates", "tags": s} for s in sets]
    elif tops:
        if outfits:
            o = next((o for o in outfits if o["kind"] == composite), outfits[0])
            o["tags"] = o["tags"] + tops   # layered over the whole garment, or part of the uniform
        else:
            outfits.append({"kind": "separates", "tags": tops})
    return outfits, legs, feet
