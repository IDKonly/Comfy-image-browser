"""Hand load: how many hands a prompt asks for, against what the user trashed (user, 2026-10-09: "the
hands are asked to do so much that two hands cannot show it, and then the anatomy breaks").

Each tag that takes a hand counts one, or two when it takes both (hands on hips, arms up, double v,
spreading own pussy ...). A prompt's load is the sum. The human batches of week1 (every picture the
user saw, trashed or kept) are read against it.

    python hand_load.py            # table by load, and the tags that load the most
"""
import collections
import glob
import json
import os
import re

W = os.path.join(os.environ.get("APPDATA") or os.path.expanduser("~"), "com.kill9.comfyview", "preference-lab", "autoloop", "week1")

TWO = re.compile(r"^(hands\b|arms (up|behind|crossed|raised|around|over)|both hands|double v|double peace|heart hands|"
                 r"own hands together|spreading own|spread (pussy|ass|anus)|arms? hug|w arms|hands on|carrying|"
                 r"breast squeeze|paizuri|clothes lift|shirt lift|skirt lift|dress lift|lifted by self|holding own legs?|"
                 r"leg hold|knees to chest|pulling own|cupping hands|hand(s)? in (own )?hair)")
ONE = re.compile(r"(^hand\b|^arm (up|behind|raised)|\bholding\b|\bgrabbing\b|\bgrab\b|\bpull\b|\bpulling\b|\btug\b|"
                 r"\blift\b|\blifting\b|^v$|^v over|peace sign|waving|pointing|thumbs up|salute|ok sign|\bfist\b|"
                 r"fingering|masturbation|covering|touching|adjusting|reaching|outstretched arm|selfie|finger to|"
                 r"fingers? (in|on)|playing with|hair tucking|tucking|\bpinching\b|\bspreading\b|beckoning|"
                 r"cigarette|smoking|drinking|eating|\bclaw pose\b|paw pose|shushing|hand to own mouth|"
                 r"shoulder bag|tote bag|handbag|school bag|briefcase|backpack)")


HANDS = 2                 # per body
PEOPLE = {"1girl": 1, "2girls": 2, "3girls": 3, "1boy": 1, "2boys": 2, "3boys": 3, "1other": 1, "2others": 2,
          "multiple girls": 2, "multiple boys": 2}


def people(names):
    """Bodies in the prompt by its cast tags (one when it has none): girls + boys + others."""
    S = set(names)
    n = 0
    for group in (("1girl", "2girls", "3girls", "multiple girls"), ("1boy", "2boys", "3boys", "multiple boys"),
                  ("1other", "2others")):
        n += max([PEOPLE[t] for t in group if t in S] or [0])
    return max(n, 1)


def budget(names):
    """The tags kept when a prompt asks for more hands than its bodies have (two each): hand tags in
    the order written, each while it still fits; the others dropped. Tags that take no hand are all
    kept. (A pair prompt has four hands: since 2026-10-09, when pair prompts joined the loop.)"""
    out, used, cap = [], 0, HANDS * people(names)
    for t in names:
        n = load_of(t)
        if n and used + n > cap:
            continue
        used += n
        out.append(t)
    return out


def load_of(tag):
    if "pull tab" in tag or "pull-tab" in tag:      # zipper pull tab: a thing, not a hand at work
        return 0
    if TWO.search(tag):
        return 2
    if ONE.search(tag):
        return 1
    return 0


def main():
    text = {}
    for line in open(os.path.join(W, "renders.jsonl"), encoding="utf-8"):
        r = json.loads(line)
        text[os.path.basename(r["file"])] = r["text"]
    seen = []
    for path in sorted(glob.glob(os.path.join(W, "human_batch_*.json"))):
        b = json.load(open(path, encoding="utf-8"))
        trash_dir = os.path.join(b["dir"], "_Trash")
        if not b.get("read"):
            # a batch the user has sorted but the loop has not read yet still has its trash
            if not os.path.exists(os.path.join(b["dir"], "done.txt")):
                continue
        trashed = set(os.listdir(trash_dir)) if os.path.isdir(trash_dir) else set()
        for B in b["blocks"].values():
            for arm, a in B["arms"].items():
                if a.get("name") is None:
                    continue
                t = text.get(os.path.basename(a["file"]))
                if t is None:
                    continue
                tags = [x.strip() for x in t.split(",") if x.strip()]
                seen.append({"k": b["k"], "family": B["tag"], "arm": arm, "tags": tags,
                             "load": sum(load_of(x) for x in tags), "trash": a["name"] in trashed})
    print(len(seen), "pictures the user saw;", sum(s["trash"] for s in seen), "trashed")
    by = collections.defaultdict(list)
    for s in seen:
        by[min(s["load"], 6)].append(s["trash"])
    print("\nhand load -> trashed")
    for k in sorted(by):
        v = by[k]
        print(f"  {k}{'+' if k == 6 else ' '}  {sum(v):3d}/{len(v):4d} = {sum(v) / len(v):.1%}")
    # two hands or fewer vs more
    lo = [s["trash"] for s in seen if s["load"] <= 2]
    hi = [s["trash"] for s in seen if s["load"] > 2]
    print(f"\n<= 2 hands: {sum(lo)}/{len(lo)} = {sum(lo) / max(len(lo), 1):.1%}   > 2 hands: {sum(hi)}/{len(hi)} = "
          f"{sum(hi) / max(len(hi), 1):.1%}")
    # within a block: the same prompt with and without a family, so only the load differs
    pairs = collections.defaultdict(dict)
    for s in seen:
        pairs[(s["k"], " ".join(s["tags"][:3]), s["family"])][s["arm"]] = s
    tags = collections.Counter(x for s in seen for x in s["tags"] if load_of(x))
    print("\ncommonest hand tags:", ", ".join(f"{t} ({load_of(t)})" for t, _ in tags.most_common(40)))
    json.dump([{k: v for k, v in s.items() if k != "tags"} | {"text": ", ".join(s["tags"])} for s in seen],
              open(os.path.join(W, "hand_load.json"), "w", encoding="utf-8"), ensure_ascii=False)


if __name__ == "__main__":
    main()
