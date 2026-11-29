"""Character cards: which tags belong to a character, decided per character, not per tag.

`glasses` is a prop in general and the face of a glasses character; a tag-by-tag test (a hair or eye colour, a
body trait: multicast/hierarchy.py IDENTITY) loses the second kind when a character moves to another scene, and
leaves it behind as residue when a character is taken out of one. A card says it for one character:

  core      the tags written with the character every time (the block the user pastes, or a wildcard puts in)
  look      core tags of the body: hair, eyes, ears, build      (lexicon component `character`)
  items     core accessories: glasses, ribbons, a choker         (`accessory`)
  outfit    core clothes, when the block pastes an outfit with the character (`clothing`)
  often     tags written beside the core in most of its lines though outside the block (P >= OFTEN, lift >= 3)
  danbooru  for a named character, its solo posts on Danbooru: `core` (P >= 0.5, lift >= 2) and `signature`
            (P >= 0.25, lift >= 5: what marks it, e.g. a uniform) (char_fetch.py)

Where cards come from
  blocks    the user's prompts: a run of tags written in the same order in many prompts, with three or more
            look tags, is a character pasted whole (a wildcard such as premadeCharicter.txt, or copy and paste).
            Named or not: a custom character is found the same way as a known one.
  premade   premadeCharicter.txt, each line a card (matched to its block when the prompts use it)
  danbooru  named characters the prompts write without a steady block

    python -m v3.characters build          -> kb/characters.json
    python -m v3.characters show [name]    a card, or the biggest ones
    python -m v3.characters measure        what the current character step loses, and residue in prompts
"""
import argparse
import collections
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
EXP_MULTICAST = os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast"))
sys.path[:0] = [TOOLS, EXP_MULTICAST]
from v3.char_fetch import OUT as DANBOORU_JSON, PREMADE, REQUESTS  # noqa: E402

KB = os.path.join(HERE, "kb", "characters.json")
LEXICON = os.path.join(EXP_MULTICAST, "lexicon.json")
K = 4               # a block is grown from 4-tag runs seen in at least MIN_LINES prompts
MIN_LINES = 5
MIN_LOOK = 3
MIN_CORE = 5         # tags in a block, after trimming
MAX_BLOCK = 30
EXTEND = 0.8        # a tag next to a block belongs to it when at least this share of its lines write it there
OFTEN = 0.5
CAST = {"1girl", "solo", "1boy", "2girls", "1other", "multiple girls"}
WEIGHT = re.compile(r"^\((.*?)(:[\d.]+)?\)$")
QUALIFIED = re.compile(r"^.+ \(.+\)$")
COLOUR = r"(black|white|blonde|blond|yellow|blue|pink|red|grey|gray|silver|purple|violet|green|brown|orange|aqua|"          r"light \w+|dark \w+|deep \w+|big \w+|multicolored|two-tone|gradient|streaked|split-color)"
HAIR_COLOUR = re.compile(COLOUR + r" hair$")
EYE_COLOUR = re.compile(COLOUR + r" eyes$|^heterochromia$")


def anchored(core, W):
    """A character, not a run of body words: a name, or a hair colour and an eye colour (prompts written in
    the tagger's alphabetical order recur as runs like `breasts, cat ears, cat girl, cat tail`)."""
    return any(W.kind(t) == "name" for t in core) or (any(HAIR_COLOUR.search(t) for t in core) and
                                                       any(EYE_COLOUR.search(t) for t in core))


def norm(t):
    t = t.strip().lower()
    m = WEIGHT.match(t)
    if m:
        t = m.group(1)
    return t.replace("_", " ").replace("\\(", "(").replace("\\)", ")").strip()


class Words:
    """What a tag is: a name, a body look, an item, or something else."""

    def __init__(self):
        from genders import dan_name, danbooru_dict
        from hierarchy import is_identity
        self.cat, _ = danbooru_dict()
        self.dan_name, self.is_identity = dan_name, is_identity
        self.lex = json.load(open(LEXICON, encoding="utf-8"))

    def named(self, t):
        d = self.dan_name(t)
        if d is not None:
            return self.cat.get(d) == 4
        return bool(QUALIFIED.match(t)) or "(cosplay)" in t       # costume tags the dictionary lacks

    def kind(self, t):
        if self.named(t):
            return "name"
        c = self.lex.get(t)
        if c == "character" or self.is_identity(t) or re.search(r"\b(hair|eyes|bangs|sidelocks|ahoge|braids?|"
                                                                r"drills?|ponytail|twintails|breasts|skin)$", t):
            return "look"
        if c in ("accessory", "clothing"):
            return "item"
        return "other"


def library():
    """The user's distinct prompts in written order (not the auto screening rounds)."""
    seen, lines = set(), []
    for line in open(REQUESTS, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        T = tuple(x for x in (norm(t) for t in o.get("written") or o["tags"]) if x)
        if T and T not in seen:
            seen.add(T)
            lines.append(T)
    return lines


def premade():
    out = []
    for line in open(PREMADE, encoding="utf-8"):
        T = [x for x in (norm(t) for t in line.split(",")) if x]
        if T:
            out.append(T)
    return out


# ------------------------------------------------------------------------------------------- blocks
def _grow_index(count):
    nxt = collections.defaultdict(list)
    for x, cx in count.items():
        nxt[x[1:]].append((x, cx))
        nxt[x[:-1]].append((x, cx))
    return nxt


def find_blocks(lines, W):
    """Runs of tags pasted whole: grown from frequent K-runs (cast words left out); a block is a run no
    neighbouring tag travels with (extending it keeps under EXTEND of its prompts), with MIN_LOOK or more look
    tags, its ends trimmed of scene words (`simple background` written before the character in most prompts)."""
    lines = [tuple(t for t in T if t not in CAST) for T in lines]
    kgrams = collections.Counter()
    for T in lines:
        kgrams.update({T[i:i + K] for i in range(len(T) - K + 1)})
    freq = {g for g, c in kgrams.items() if c >= MIN_LINES}
    count = collections.Counter()
    for T in lines:
        cov = [False] * len(T)
        for i in range(len(T) - K + 1):
            if T[i:i + K] in freq:
                cov[i:i + K] = [True] * K
        got, i = set(), 0
        while i < len(T):
            if not cov[i]:
                i += 1
                continue
            j = i
            while j < len(T) and cov[j]:
                j += 1
            seg = T[i:j]
            for a in range(len(seg)):
                for b in range(a + K, min(len(seg), a + MAX_BLOCK) + 1):
                    got.add(seg[a:b])
            i = j
        count.update(got)
    count = {s: c for s, c in count.items() if c >= MIN_LINES}
    nxt = _grow_index(count)
    kind = {}

    def looks(s):
        for t in s:
            if t not in kind:
                kind[t] = W.kind(t)
        return sum(kind[t] in ("look", "name") for t in s)
    found = []
    for s, c in count.items():
        if looks(s) < MIN_LOOK:
            continue
        if any(cx >= EXTEND * c for _, cx in nxt.get(s, [])):
            continue
        found.append((s, c))
    out = {}
    for s, c in found:
        a, b = 0, len(s)
        while a < b and kind[s[a]] == "other":
            a += 1
        while b > a and kind[s[b - 1]] == "other":
            b -= 1
        s = s[a:b]
        if len(s) >= MIN_CORE:
            out[s] = max(out.get(s, 0), c)
    return [{"run": list(s), "lines": c} for s, c in out.items()]


# --------------------------------------------------------------------------------------------- cards
def card_of(run, W, kind, name=None):
    core = [t for t in run if t not in CAST]
    k = {t: W.kind(t) for t in core}
    if len(core) >= MIN_CORE and core == sorted(core):
        # the tagger's alphabetical order: everything it saw is interleaved, so only the character's kinds stay
        core = [t for t in core if k[t] in ("name", "look") or W.lex.get(t) == "accessory"]
    names = [t for t in core if k[t] == "name"]
    return {"kind": kind, "name": name or (names[0] if names else None), "core": core,
            "look": [t for t in core if k[t] == "look"],
            "items": [t for t in core if k[t] == "item" and W.lex.get(t) == "accessory"],
            "outfit": [t for t in core if k[t] == "item" and W.lex.get(t) != "accessory"],
            "other": [t for t in core if k[t] == "other"]}


def label(c):
    if c["name"]:
        return c["name"]
    hair = [t for t in c["look"] if HAIR_COLOUR.search(t)][:2]
    eyes = [t for t in c["look"] if EYE_COLOUR.search(t)][:1]
    return "custom: " + " ".join(hair + eyes + c["items"][:1])


def contained(a, b):
    """The share of the smaller look set inside the other."""
    a, b = set(a), set(b)
    return len(a & b) / max(min(len(a), len(b)), 1)


def jaccard(a, b):
    a, b = set(a), set(b)
    return len(a & b) / max(len(a | b), 1)


def danbooru_cards(W):
    """{name: {"n", "core", "signature"}} from the fetched solo posts; lift against the mean of all characters."""
    if not os.path.exists(DANBOORU_JSON):
        return {}
    with open(DANBOORU_JSON, encoding="utf-8") as f:
        D = {c: d for c, d in json.load(f).items() if d.get("n", 0) >= 20}
    tot = sum(d["n"] for d in D.values())
    base = collections.Counter()
    for d in D.values():
        base.update(d["general"])
    out = {}
    for c, d in D.items():
        core, sig = {}, {}
        for t, k in d["general"].items():
            p = k / d["n"]
            lift = p / max(base[t] / tot, 1e-6)
            if t in CAST or W.kind(t) == "other":
                continue
            # Danbooru splits a colour between near names (aqua 0.46 / blue 0.35 hair for Miku): colours count lower
            if (p >= 0.5 and lift >= 2) or ((HAIR_COLOUR.search(t) or EYE_COLOUR.search(t)) and p >= 0.3 and lift >= 3):
                core[t] = round(p, 2)
            elif p >= 0.25 and lift >= 5 and W.kind(t) == "item":
                sig[t] = round(p, 2)
        out[c] = {"n": d["n"], "core": dict(sorted(core.items(), key=lambda x: -x[1])),
                  "signature": dict(sorted(sig.items(), key=lambda x: -x[1])), "copyright": list(d.get("copyright", {}))}
    return out


def build(args):
    W = Words()
    lines = library()
    print(len(lines), "distinct prompts", flush=True)
    B = find_blocks(lines, W)
    print(len(B), "blocks with", MIN_LOOK, "or more look tags", flush=True)
    cards = []
    for b in sorted(B, key=lambda b: -b["lines"]):
        c = card_of(b["run"], W, "block")
        if not anchored(c["core"], W):
            continue
        # variants of one character (a tag more or less, another order, an outfit pasted with it, the tagger's
        # alphabetical order): fold into the card with more prompts
        twin = next((o for o in cards if (c["name"] and o["name"] == c["name"]) or
                     (not c["name"] and not o["name"] and contained(c["look"], o["look"]) >= 0.8)), None)
        if twin:
            # a variant adds looks and accessories; its clothes are an outfit pasted beside it, not the character
            twin["variants"].append([t for t in c["core"] if t in c["look"] or t in c["items"] or W.kind(t) == "name"])
            twin["lines"] = max(twin["lines"], b["lines"])
            continue
        c.update({"lines": b["lines"], "variants": []})
        cards.append(c)
    for i, T in enumerate(premade()):
        c = card_of(T, W, "premade")
        # the prompts write the premade line, or most of its looks, as a block
        def held(o):
            return len(set(o["core"]) & set(c["look"])) / max(len(c["look"]), 1)
        twin = max(cards, key=held, default=None)
        if twin is not None and held(twin) >= 0.7:
            twin["premade"] = i + 1
            continue
        c.update({"lines": 0, "variants": [], "premade": i + 1})
        cards.append(c)
    dan = danbooru_cards(W)
    named = {c["name"] for c in cards if c["name"]}
    for c in cards:
        if c["name"] in dan:
            c["danbooru"] = dan[c["name"]]
    # named characters the prompts write without a steady block: Danbooru's card
    used = collections.Counter(t for T in lines for t in set(T) if t in dan)
    for name, d in dan.items():
        if name in named or not used[name]:
            continue
        core = [t for t in d["core"]]
        c = card_of([name] + core, W, "danbooru", name)
        c.update({"lines": used[name], "variants": [], "danbooru": d})
        cards.append(c)
    # often: tags beside the card's core in most of its lines (outside the block)
    present = collections.Counter(t for T in lines for t in set(T))
    for c in cards:
        need = set(c["look"][:6]) | ({c["name"]} if c["name"] else set())
        mine = [set(T) for T in lines if need <= set(T)] if need else []
        n = len(mine)
        if n < MIN_LINES:
            c["often"] = {}
            continue
        here = collections.Counter(t for S in mine for t in S)
        c["often"] = {t: round(k / n, 2) for t, k in here.most_common(80)
                      if k / n >= OFTEN and t not in c["core"] and t not in CAST and
                      (k / n) / max(present[t] / len(lines), 1e-6) >= 3 and W.kind(t) in ("item", "look")}
        c["matched_lines"] = n
    for c in cards:
        c["label"] = label(c)
    os.makedirs(os.path.dirname(KB), exist_ok=True)
    json.dump({"cards": cards, "params": {"K": K, "MIN_LINES": MIN_LINES, "MIN_LOOK": MIN_LOOK, "EXTEND": EXTEND}},
              open(KB, "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    kinds = collections.Counter(c["kind"] for c in cards)
    print(len(cards), "cards:", dict(kinds), "| named", sum(1 for c in cards if c["name"]),
          "| custom", sum(1 for c in cards if not c["name"]), "| premade matched",
          sum(1 for c in cards if c.get("premade")))


# ------------------------------------------------------------------------------------------- reading
class Cards:
    def __init__(self):
        self.cards = json.load(open(KB, encoding="utf-8"))["cards"]
        self.by_name = {c["name"]: c for c in self.cards if c["name"]}

    def match(self, T):
        """The card of a prompt's character: by its name, else the custom card whose look it writes most of."""
        S = set(T)
        for t in T:
            if t in self.by_name:
                return self.by_name[t]
        best, score = None, 0.0
        for c in self.cards:
            if c["name"] or len(c["look"]) < MIN_LOOK:
                continue
            s = len(S & set(c["look"])) / len(c["look"])
            if s > score:
                best, score = c, s
        return best if score >= 0.8 else None

    def belongs(self, c, T):
        """The tags of prompt T that are its character's: the card's core, variants, Danbooru core and often."""
        own = set(c["core"]) | {t for v in c.get("variants", []) for t in v} | set(c.get("often", {}))
        own -= CAST
        d = c.get("danbooru") or {}
        own |= set(d.get("core", {})) | set(d.get("signature", {}))
        return [t for t in T if t in own]


def show(args):
    C = Cards()
    if args.name:
        for c in C.cards:
            if args.name in (c["label"] or "") or args.name in " ".join(c["core"]):
                print(json.dumps(c, ensure_ascii=False, indent=1)[:3000])
                print()
        return
    for c in sorted(C.cards, key=lambda c: -c["lines"])[:args.top]:
        print(f"{c['lines']:5d} {c['kind']:8s} {c['label'][:40]:40s} items {', '.join(c['items'])[:40]:40s}"
              f" outfit {', '.join(c['outfit'])[:40]}"
              f"{'  premade #' + str(c['premade']) if c.get('premade') else ''}")


def measure(args):
    """What the generators' character step (treegen facet her: names, look tags, identity) keeps of each card,
    over the library prompts whose character has a card."""
    from treegen import _char  # noqa: F401  (the step's test, on facets; restated on words here)
    W = Words()
    C = Cards()
    lines = library()
    lost, n, had, named, named_had = collections.Counter(), 0, 0, 0, 0
    for T in lines:
        c = C.match(T)
        if c is None:
            continue
        n += 1
        named += bool(c["name"])
        mine = C.belongs(c, T)
        gone = [t for t in mine if W.kind(t) not in ("look", "name")]
        if gone:
            had += 1
            named_had += bool(c["name"])
            lost.update(gone)
    print(f"{n} prompts with a carded character ({named} named, {n - named} custom); {had} ({had / max(n, 1):.0%}) "
          f"write tags of it the current character step does not keep (named {named_had / max(named, 1):.0%}, "
          f"custom {(had - named_had) / max(n - named, 1):.0%})")
    print("most often lost:", ", ".join(f"{t} {k}" for t, k in lost.most_common(30)))
    # residue: two or more tags that mostly come with one character, in a prompt of another (or none)
    own_lines = collections.defaultdict(collections.Counter)
    total = collections.Counter()
    for T in lines:
        c = C.match(T)
        for t in set(T):
            total[t] += 1
            if c is not None:
                own_lines[t][c["label"]] += 1
    # a tag marks a character when its prompts write it far more than the rest do (the library is skewed:
    # one character holds a third of it, so a share alone would mark `large breasts`)
    size = collections.Counter()
    for T in lines:
        c = C.match(T)
        size[c["label"] if c else None] += 1
    mark = {}
    for t, by in own_lines.items():
        lab, k = by.most_common(1)[0]
        inside = k / size[lab]
        outside = (total[t] - k) / max(len(lines) - size[lab], 1)
        if total[t] >= MIN_LINES and inside >= 0.3 and inside >= 5 * outside and W.kind(t) in ("look", "item"):
            mark[t] = lab
    from v3.store import connect, tags_of
    con = connect()
    rows = con.execute("SELECT r.source, p.text FROM render r JOIN prompt p ON p.id = r.prompt_id WHERE r.source LIKE 'eval:%'").fetchall()
    by = collections.defaultdict(lambda: [0, 0])
    shown = 0
    for src, text in rows:
        T = tags_of(text)
        c = C.match(T)
        mine = c["label"] if c else None
        legit = set(C.belongs(c, T)) if c else set()
        hit = [t for t in T if t in mark and mark[t] != mine and t not in legit]
        # `choker` beside `black choker` says one thing once
        hit = [t for t in hit if not any(t != u and u.endswith(" " + t) for u in hit)]
        left = collections.Counter(mark[t] for t in hit)
        bad = [lab for lab, k in left.items() if k >= 2]
        arm = src.split(":")[2] + ":" + src.split(":")[3]
        by[arm][0] += 1
        by[arm][1] += bool(bad)
        if bad and shown < 5:
            shown += 1
            print(f"  e.g. {arm} (own {mine}) carries {bad[0]}: {[t for t in T if mark.get(t) == bad[0]]}")
    print("residue of another character in the eval prompts:",
          ", ".join(f"{a} {b / max(n, 1):.1%} of {n}" for a, (n, b) in sorted(by.items())))


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["build", "show", "measure"])
    ap.add_argument("name", nargs="?")
    ap.add_argument("--top", type=int, default=40)
    a = ap.parse_args()
    {"build": build, "show": show, "measure": measure}[a.cmd](a)


if __name__ == "__main__":
    main()
