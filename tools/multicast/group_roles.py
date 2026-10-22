"""Roles from Danbooru's tag groups (groups.json, danbooru_groups.py): which group, and which heading in
it, a tag is listed under says what kind of tag it is. GROUP_ROLE maps (group, heading) to a role;
heading "*" stands for the whole group. A tag under several mapped places takes the one most of them
give; a tie, or only unmapped places, gives nothing (the other rules decide).

    python group_roles.py        # agreement with the user's sheet and with the rules
"""
import collections
import json
import os

HERE = os.path.dirname(os.path.abspath(__file__))

# (group, heading) -> role. Groups whose tags are of more than one kind (posture, body parts, breasts
# tags, verbs and gerunds, eyes tags) are left to the other rules unless a heading settles it.
GROUP_ROLE = {
    ("sex acts", "*"): "act",
    ("sex acts", "cum play"): "depiction",
    ("sex acts", "bondage and discipline"): "depiction",
    ("sex acts", "facial expressions"): "emotion",
    ("sex acts", "views"): "scene",
    ("sex acts", "incest"): "scene",
    ("sex acts", "exhibitionism, publicity, stealth and voyeurism"): "scene",
    ("sex acts", "breasts"): "depiction",
    ("sex acts", "scat and urination"): "depiction",
    ("sex acts", "smother"): "depiction",
    ("sex acts", "body types"): None,
    ("sexual positions", "*"): "act",
    ("simulated sex acts", "*"): "act",
    ("sex objects", "*"): "act",
    ("hands", "hands on another person - shoulders and up"): "act",
    ("hands", "hands on another person - below shoulders"): "act",
    ("hands", "hands on members"): "act",
    ("hands", "hands on self - shoulders and up"): "girl",
    ("hands", "hands on self - upper body (except breasts)"): "girl",
    ("bdsm and torture", "bdsm plays"): "depiction",
    ("bdsm and torture", "bondage"): "depiction",
    ("bdsm and torture", "ties"): "depiction",
    ("bdsm and torture", "clothing"): "depiction",
    ("bdsm and torture", "marks"): "depiction",
    ("bdsm and torture", "clamps"): "act",
    ("bdsm and torture", "torture"): "act",
    ("bdsm and torture", "torture techniques"): "act",
    ("bdsm and torture", "psychological"): "scene",
    ("face tags", "*"): "emotion",          # only for expressions: the page also lists fang, nose ...
    ("nudity", "*"): "depiction",
    ("pussy", "*"): "depiction",
    ("ass", "*"): "depiction",
    ("covering", "*"): None,                 # covering own mouth / eyes: hands at work, left to the rules
    ("censorship", "*"): "scene",
    ("attire", "*"): "girl", ("accessories", "*"): "girl", ("headwear", "*"): "girl", ("legwear", "*"): "girl",
    ("handwear", "*"): "girl", ("sleeves", "*"): "girl", ("neck and neckwear", "*"): "girl", ("eyewear", "*"): "girl",
    ("makeup", "*"): "girl", ("hair", "*"): "girl", ("hair color", "*"): "girl", ("hair styles", "*"): "girl",
    ("ears tags", "*"): "girl", ("skin color", "*"): "girl", ("wings", "*"): "girl", ("fashion style", "*"): "girl",
    ("sexual attire", "*"): "girl", ("prints", "*"): "girl", ("patterns", "*"): "girl", ("shoulders", "*"): "girl",
    ("image composition", "*"): "scene", ("backgrounds", "*"): "scene", ("locations", "*"): "scene",
    ("real world locations", "*"): "scene", ("lighting", "*"): "scene", ("focus tags", "*"): "scene",
    ("text", "*"): "scene", ("symbols", "*"): None, ("family relationships", "*"): "scene",
    ("theme", "*"): "scene", ("visual aesthetic", "*"): "scene", ("water", "*"): "scene",
    ("water", "wet"): "depiction", ("water", "clothes"): "girl", ("water", "misc / actions, objects, containers, etc"): None,
    ("artistic license", "*"): "girl",     # alternate costume, cosplay, alternate breast size: her looks
    ("technology", "*"): "scene", ("holidays and celebrations", "*"): "scene",
    ("audio tags", "*"): "scene", ("subjective", "*"): None, ("metatags", "*"): "scene",
}
_G = None


def group_role(t, dan_name, comp=None):
    """(role, [places]) from the tag groups, or (None, places). `comp`, the lexicon's component: the
    face tags page says emotion only for an expression (or a tag the lexicon cannot place)."""
    global _G
    if _G is None:
        _G = json.load(open(os.path.join(HERE, "groups.json"), encoding="utf-8"))["tags"]
    n = dan_name(t) or t.replace("\\", "")
    places = [(p.replace("tag group:", ""), h) for p, h in _G.get(n, []) if p.startswith("tag group:")]
    votes = collections.Counter()
    for p, h in set(places):
        r = GROUP_ROLE[(p, h)] if (p, h) in GROUP_ROLE else GROUP_ROLE.get((p, "*"), "unmapped")
        if p == "face tags" and comp not in (None, "expression", "unclassified"):
            continue
        if r not in (None, "unmapped"):
            votes[r] += 1
    if not votes:
        return None, places
    top = votes.most_common(2)
    if len(top) > 1 and top[0][1] == top[1][1]:
        return None, places
    return top[0][0], places


def main():
    from genders import dan_name
    roles = json.load(open(os.path.join(HERE, "roles.json"), encoding="utf-8"))["roles"]
    rows = [l.rstrip("\n").split("\t") for l in open(os.path.join(HERE, "manual_roles.tsv"), encoding="utf-8-sig")
            if not l.startswith("#")][1:]
    user = {r[0]: r[1] for r in rows if r[1]}
    agree = collections.Counter()
    diff = []
    for t, lab in user.items():
        r, places = group_role(t, dan_name)
        if r is None:
            agree["no group role"] += 1
            continue
        agree["same" if r == lab else "different"] += 1
        if r != lab:
            diff.append((t, lab, r, sorted({f"{p}/{h}" if h else p for p, h in places})))
    print("user's sheet:", dict(agree))
    for t, lab, r, pl in diff:
        print(f"   {t:28s} you {lab:9s} groups {r:9s} {pl[:3]}")
    agree = collections.Counter()
    moved = collections.Counter()
    for t, x in roles.items():
        if x["why"] == "manual":
            continue
        r, _ = group_role(t, dan_name)
        if r is None:
            agree["no group role"] += 1
        else:
            agree["same" if r == x["role"] else "different"] += 1
            if r != x["role"]:
                moved[(x["role"], r)] += 1
    print("rules elsewhere:", dict(agree))
    print("   rule -> group:", moved.most_common(12))


if __name__ == "__main__":
    main()
