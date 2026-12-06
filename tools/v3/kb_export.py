"""Write the knowledge base (v3/kb/*.json) from what the week1 code knows, so the v3 code, and later the app,
read the body's rules as data and never as code (2026-10-13: one source for every generator and the app).

kb/body.json
  capacity     how many of each part and state a body brings, by class (girl / boy / other), and what is the
               whole scene's (one frame, one place, one posture: user 2026-10-10)
  tags         every known tag -> its parts (penis end, vagina, girl mouth, hands ...), its states
               ([kind, value]), its owner hint (male), and the regions it needs in the frame
  frame        a framing tag -> the regions it leaves out
  policy       the rules that are a decision, not physics, each with its evidence and who decided it
  patterns     the regular expressions that place a tag no table lists (a new garment, a new colour)
kb/tags.json   facets: role, component, tracks, explicit, place, identity, Danbooru groups

    python -m v3.kb_export
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
EXP = os.path.normpath(os.path.join(TOOLS, "..", "experiments"))
sys.path[:0] = [TOOLS, os.path.join(EXP, "multicast"), os.path.join(EXP, "autoloop")]
KB = os.path.join(HERE, "kb")


def vocabulary():
    from multicast import library
    from v3.store import connect
    solo, pair = library()
    V = {t for T in solo + pair for t in T}
    for (text,) in connect().execute("SELECT text FROM prompt"):
        V.update(t.strip() for t in text.split(",") if t.strip())
    return sorted(V)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    import body
    import hierarchy
    import tag_policy
    from hand_load import load_of
    from plausible import is_place
    V = vocabulary()
    roles = json.load(open(os.path.join(EXP, "multicast", "roles.json"), encoding="utf-8"))["roles"]
    tags = {}
    for t in V:
        parts = dict(body.EXACT.get(t, {}))
        h = load_of(t)
        if h:
            parts["hands"] = h
        sts = body.states_of(t)
        male = roles.get(t, {}).get("role") == "male" or "male" in t.split() or t.endswith(" boy")
        row = {}
        if parts:
            row["parts"] = parts
        if sts:
            row["states"] = sorted({(k, v) for k, v in sts})
        if male:
            row["male"] = True
        if row:
            tags[t] = row
    body_kb = {
        "version": "2026-10-13",
        "cast": {"girls": body.GIRLS, "boys": body.BOYS, "others": body.OTHERS, "toys": body.TOYS.pattern},
        "capacity": {
            "per_girl": {"vagina": 1, "anus": 1, "girl mouth": 1, "eyes": 1, "legs": 1, "mouth": 1, "top": 1, "bottom": 1,
                         "hair_length": 1, "lean": 1, "sleeves": 1, **{"wear:" + k: 1 for k in body.SLOT_WEAR}},
            "per_boy": {"penis end": 1, "penis shaft": 1, "boy mouth": 1, "penis": 1, "legs": 1, "mouth": 1, "lean": 1},
            "per_other": {"girl mouth": 1, "boy mouth": 1, "eyes": 1, "legs": 1, "mouth": 1},
            "per_body": {"hands": 2},
            "per_toy_or_futanari": {"penis end": 1, "penis shaft": 1},
            "scene": {"posture": 1, "environment": 1, "surface": 1, "frame": 1, "view": 1, "position": 1},
            "wardrobe_slots_per_girl": body.WARDROBE_SLOTS,
        },
        "frame": {k: sorted(v) for k, v in body.FRAME_OUT.items()},
        "protected": sorted(body.PROTECTED),
        "policy": [
            {"id": "one posture a scene", "kind": "policy", "decided": "user 2026-10-10",
             "evidence": "sitting+standing 40.9% failure (n 22) against 18.2%"},
            {"id": "wardrobe slots", "kind": "policy", "value": body.WARDROBE_SLOTS, "decided": "2026-10-10",
             "evidence": "slots 0..5: 6.3 / 8.3 / 11.5 / 18.0 / 22.5 / 32.7% failure (13,121 renders)"},
            {"id": "nsfw wardrobe slots", "kind": "policy", "value": 2, "decided": "2026-10-12",
             "evidence": "clothed sex pictures thrown out by slots 0..4: 10 / 18 / 21 / 38 / 31%"},
            {"id": "back view needs the head turned for a face", "kind": "policy", "decided": "2026-10-10",
             "evidence": "back view + face tag without looking back 27.3% (z 9.6), with 12.3%"},
            {"id": "displacement needs clothes", "kind": "hard", "decided": "2026-10-12",
             "evidence": "nude + clothes lift at foreplay thrown out 56% (16) against 22%"},
            {"id": "no cum before the climax in a sequence", "kind": "policy", "decided": "2026-10-12",
             "evidence": "v2 round cum in 13/10/33% of stage 0-2 prompts; v2.1 0/0/0 -> trash 27% -> 13%"},
            {"id": "x-ray / cross-section / uterus allowed", "kind": "policy", "decided": "user 2026-10-13",
             "evidence": "uterus alone makes the inset (leave-one-out, both seeds); kept by choice"},
            {"id": "standing is never the tag dropped", "kind": "policy", "decided": "user 2026-10-02"},
        ],
        "patterns": {
            "top_wear": body.TOP_WEAR.pattern, "bottom_wear": body.BOTTOM_WEAR.pattern,
            "whole_wear": body.WHOLE_WEAR.pattern, "not_worn": body.NOT_WORN.pattern,
            "slot_wear": {k: v.pattern for k, v in body.SLOT_WEAR.items()}, "slot_not": body.SLOT_NOT.pattern,
            "defect": tag_policy.DEFECT.pattern,
        },
        "sets": {"bare_both": sorted(body.BARE_BOTH), "bare_top": sorted(body.BARE_TOP),
                 "bare_bottom": sorted(body.BARE_BOTTOM), "back_view": sorted(body.BACK_VIEW),
                 "look_back": sorted(body.LOOK_BACK), "displaced": {k: list(v) for k, v in body.DISPLACED.items()},
                 "clothed_her": sorted(body.CLOTHED_HER), "bare_her": sorted(body.BARE_HER),
                 "sex_acts": sorted(body.SEX_ACTS), "unworn_aside": sorted(body.UNWORN_ASIDE)},
        "tags": tags,
    }
    facets = {}
    groups = json.load(open(os.path.join(EXP, "multicast", "groups.json"), encoding="utf-8"))["tags"]
    for t in V:
        f = {}
        r = roles.get(t)
        if r:
            f["role"], f["component"] = r["role"], r["component"]
        k = hierarchy.track_of(t)
        if k:
            f["track"] = k
        if is_place(t):
            f["place"] = True
        if hierarchy.is_identity(t):
            f["identity"] = True
        if tag_policy.is_defect(t):
            f["defect"] = True
        g = sorted({x[0].replace("tag group:", "") for x in groups.get(t.replace(" ", "_"), []) + groups.get(t, [])})
        if g:
            f["groups"] = g
        if f:
            facets[t] = f
    stage = {"anchors": {str(k): v for k, v in hierarchy.STAGE_ANCHORS.items()}, "demoted": sorted(hierarchy.DEMOTED),
             "tracks": {k: sorted(v) for k, v in hierarchy.TRACKS.items()}, "cum_pattern": hierarchy.CUM.pattern,
             "carry_at": hierarchy.CARRY_AT, "stage_prior": hierarchy.STAGE_PRIOR}
    os.makedirs(KB, exist_ok=True)
    for name, obj in (("body.json", body_kb), ("tags.json", facets), ("stage.json", stage)):
        tmp = os.path.join(KB, name + ".tmp")
        json.dump(obj, open(tmp, "w", encoding="utf-8"), ensure_ascii=False, indent=1, sort_keys=True)
        os.replace(tmp, os.path.join(KB, name))
    print(f"{len(V)} tags; body rows {len(tags)}, facet rows {len(facets)} -> {KB}")


if __name__ == "__main__":
    main()
