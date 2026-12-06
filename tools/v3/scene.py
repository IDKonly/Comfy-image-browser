"""The scene compiler: what the bodies in a picture can do at once, read from kb/body.json (v3, 2026-10-13).

One code for one girl, a girl and a boy, or more: the cast tags make the bodies, each body class (girls,
boys, others) brings its parts and its states, and the scene has its own (one frame, one view, one place,
one surface, one posture). A tag takes parts and puts a body or the scene in a state; a tag that needs more
than the bodies have, or a second value of a one-valued state, does not fit. A tag the knowledge base marks
as his (a boy's) says nothing of her clothes, her wardrobe or her face.

    s = Scene.of(["1girl", "1boy", "hetero"])
    s.fits("vaginal"); s.add("vaginal")
    budget(names)      the tags kept: protected first, then the rest in the order written while they fit
"""
import json
import os
import re

HERE = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(HERE, "kb", "body.json"), encoding="utf-8") as _f:
    KB = json.load(_f)
TAGS = KB["tags"]
CAP = KB["capacity"]
PAT = {k: re.compile(v) for k, v in KB["patterns"].items() if isinstance(v, str)}
SLOT_PAT = {k: re.compile(v) for k, v in KB["patterns"]["slot_wear"].items()}
TOYS = re.compile(KB["cast"]["toys"])
PROTECTED = set(KB["protected"])
MOD = "#said"
HIS = lambda kind: kind in ("top", "bottom", "face") or kind.startswith("wear:")


def cast_of(names):
    S = set(names)
    pick = lambda table: max([n for t, n in table.items() if t in S] or [0])
    g, b, o = pick(KB["cast"]["girls"]), pick(KB["cast"]["boys"]), pick(KB["cast"]["others"])
    if g + b + o == 0:
        g = 1
    futa = int(any("futanari" in t for t in S))
    toy = int(any(TOYS.search(t) for t in S))
    return g, b, o, futa, toy


def guess(tag):
    """Parts and states of a tag the knowledge base does not list: its garment, if a pattern names one."""
    if PAT["not_worn"].search(tag) or "male" in tag.split():
        return {}
    sts = []
    if PAT["whole_wear"].search(tag):
        sts += [["top", "covered"], ["bottom", "covered"]]
    else:
        if PAT["top_wear"].search(tag):
            sts.append(["top", "covered"])
        if PAT["bottom_wear"].search(tag):
            sts.append(["bottom", "covered"])
    if not PAT["slot_not"].search(tag):
        for slot, rx in SLOT_PAT.items():
            m = rx.search(tag)
            if m:
                sts.append(["wear:" + slot, m.group(1)])
                if tag != m.group(1):
                    sts.append(["wear:" + slot + MOD, tag])
                break
    return {"states": sts} if sts else {}


def row(tag):
    r = TAGS.get(tag)
    return r if r is not None else guess(tag)


class Scene:
    def __init__(self, g, b, o, futa=0, toy=0):
        self.g, self.b, self.o = g, b, o
        people = g + b + o
        cap = {}
        for k, n in CAP["per_girl"].items():
            cap[k] = cap.get(k, 0) + n * g
        for k, n in CAP["per_boy"].items():
            cap[k] = cap.get(k, 0) + n * b
        for k, n in CAP["per_other"].items():
            cap[k] = cap.get(k, 0) + n * o
        for k, n in CAP["per_body"].items():
            cap[k] = cap.get(k, 0) + n * people
        for k, n in CAP["per_toy_or_futanari"].items():
            cap[k] = cap.get(k, 0) + n * (futa + toy)
        cap.update(CAP["scene"])
        cap["position"] = min(g + o, b + futa) or 1
        cap["penis"] = max(cap.get("penis", 0), 1)
        cap["wardrobe"] = CAP["wardrobe_slots_per_girl"] * max(g + o, 1)
        self.cap = cap
        self.used, self.states = {}, {}
        self.extra_penis = bool(futa or toy)     # counted already: a toy or futanari tag adds no second one

    @classmethod
    def of(cls, names):
        return cls(*cast_of(names))

    def _parts_states(self, tag):
        r = row(tag)
        sts = [tuple(x) for x in r.get("states", [])]
        if r.get("male"):
            sts = [x for x in sts if not HIS(x[0])]
        return r.get("parts", {}), sts

    def fits(self, tag):
        parts, sts = self._parts_states(tag)
        for k, n in parts.items():
            if self.used.get(k, 0) + n > self.cap.get(k, 0):
                return False
        for kind, x in sts:
            have = self.states.get(kind, set())
            if x not in have and len(have) + 1 > self.cap.get(kind, 1):
                return False
        new_slots = {k for k, _ in sts if k.startswith("wear:") and not k.endswith(MOD) and not self.states.get(k)}
        filled = len([k for k, v in self.states.items() if k.startswith("wear:") and not k.endswith(MOD) and v])
        if new_slots and filled + len(new_slots) > self.cap["wardrobe"]:
            return False
        kinds = {k for k, _ in sts}
        turned = "look back" in kinds or self.states.get("look back")
        if "view" in kinds and self.states.get("face") and not turned:
            return False
        if "face" in kinds and "back" in self.states.get("view", ()) and not turned:
            return False
        return True

    def add(self, tag):
        parts, sts = self._parts_states(tag)
        for k, n in parts.items():
            self.used[k] = self.used.get(k, 0) + n
        for kind, x in sts:
            self.states.setdefault(kind, set()).add(x)
        if (TOYS.search(tag) or "futanari" in tag) and not self.extra_penis:
            self.extra_penis = True
            for k, n in CAP["per_toy_or_futanari"].items():
                self.cap[k] = self.cap.get(k, 0) + n

    def take(self, tag):
        if self.fits(tag):
            self.add(tag)
            return True
        return False


def budget(names, wardrobe=None):
    s = Scene.of(names)
    if wardrobe is not None:
        s.cap["wardrobe"] = wardrobe * max(s.g + s.o, 1)
    keep = set()
    for t in [t for t in names if t in PROTECTED] + [t for t in names if t not in PROTECTED]:
        if t not in keep and s.take(t):
            keep.add(t)
    return [t for t in names if t in keep]
