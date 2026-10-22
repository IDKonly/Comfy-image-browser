"""r4 beyond evalround read: paired tests per condition, how many tags each model writes (spread, new ones on its own),
where m3's girl+boy pictures with a Danbooru-only tag went wrong."""
import collections
import json
import math
import os
import sys
from math import comb

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
from v3.evalround import folder  # noqa: E402
from v3.store import DATA, connect, tags_of  # noqa: E402

sys.stdout.reconfigure(encoding="utf-8")
R = "r4"
d = folder(R)
trash = set(os.listdir(os.path.join(d, "_Trash")))
keep = set(os.listdir(os.path.join(d, "_Keep"))) if os.path.isdir(os.path.join(d, "_Keep")) else set()
con = connect()
jobs = [json.loads(p) for p, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (R,))]
jobs = [p for p in jobs if p["arm"] != "dup"]
for p in jobs:
    p["T"] = [t.replace("_", " ") for t in tags_of(p["text"])]
    p["y"] = int(p["name"] + ".png" in trash)
    p["k"] = int(p["name"] + ".png" in keep)
by = {(p["slot"], p["arm"]): p for p in jobs}
ARMS = ["m0", "m1", "m2", "m3"]
models = json.load(open(os.path.join(DATA, f"models_{R}.json"), encoding="utf-8"))["models"]
vocab = {a: set(json.load(open(os.path.join(models[a], "corpus.json"), encoding="utf-8"))["vocab"]) for a in ARMS}


def mc(x, y):
    n, k = x + y, min(x, y)
    return min(1.0, 2 * sum(comb(n, i) for i in range(k + 1)) / 2 ** n) if n else 1.0


print("paired trash by condition (a worse-only / b worse-only, p)")
for cast in ("solo", "pair"):
    for cond in ("free", "known", "new"):
        out = []
        for a, b in (("m0", "m3"), ("m1", "m3"), ("m2", "m3"), ("m0", "m2")):
            sl = [s for (s, arm), p in by.items() if arm == a and p["cast"] == cast and p["cond"] == cond and (s, b) in by]
            x = sum(by[(s, a)]["y"] > by[(s, b)]["y"] for s in sl)
            y = sum(by[(s, b)]["y"] > by[(s, a)]["y"] for s in sl)
            out.append(f"{a}-{b} {x}/{y} ({mc(x, y):.3f})")
        print(f"  {cast} {cond:5s} " + "  ".join(out))

print("\nhow many tags (free slots): distinct tags, tags per prompt, prompts with a tag m1's lines never wrote, entropy")
for cast in ("solo", "pair"):
    for a in ARMS:
        P = [p for p in jobs if p["arm"] == a and p["cast"] == cast and p["cond"] == "free"]
        c = collections.Counter(t for p in P for t in p["T"])
        n = sum(c.values())
        H = -sum(v / n * math.log2(v / n) for v in c.values())
        out_m1 = sum(any(t not in vocab["m1"] and t not in ("1girl", "1boy", "solo", "hetero") for t in p["T"])
                     for p in P) / len(P)
        print(f"  {cast} {a}: distinct {len(c):5d}  per prompt {n / len(P):5.1f}  outside m1 {out_m1:.3f}  entropy {H:.2f} bits")
# distinct over all 4 arms equal-size samples, all conditions
print("\nm3 girl+boy with a Danbooru-only tag: thrown out")
for p in sorted([p for p in jobs if p["arm"] == "m3" and p["cast"] == "pair" and p["cond"] == "new" and p["y"]], key=lambda p: p["must"]):
    others = "".join(str(by[(p["slot"], a)]["y"]) for a in ("m0", "m1", "m2"))
    print(f"  {p['must'][0]:28s} m0m1m2 trash {others}  {', '.join(p['T'][:14])}")
SEX = {"sex", "vaginal", "anal", "fellatio", "oral", "paizuri", "handjob", "footjob", "penis", "cum", "groping",
       "kiss", "fingering", "cunnilingus", "irrumatio", "nipples", "nude", "pussy"}
print("\ngirl+boy, share with no sex/nudity word (the user throws out 34% of such scenes)")
for cond in ("free", "known", "new"):
    out = []
    for a in ARMS:
        P = [p for p in jobs if p["arm"] == a and p["cast"] == "pair" and p["cond"] == cond]
        sfw = [p for p in P if not SEX & set(p["T"])]
        out.append(f"{a} {len(sfw) / len(P):.2f} (trash {sum(p['y'] for p in sfw)}/{len(sfw)})")
    print(f"  {cond:5s} " + "  ".join(out))
m = collections.Counter(p["must"][0] for p in jobs if p["arm"] == "m3" and p["cond"] == "new" and p["cast"] == "pair")
print("pair new tags drawn:", len(m), "distinct of", sum(m.values()))
if "--debug" in sys.argv:
    P = [p for p in jobs if p["arm"] == "m1" and p["cond"] == "free"][:3]
    for p in P:
        print([t for t in p["T"] if t not in vocab["m1"]], p["text"][:120])

# ---- keep pass (2026-10-17)
print("\npaired KEEP by condition (a kept-only / b kept-only, p)")
for cast in ("solo", "pair", "both"):
    for cond in ("free", "known", "new"):
        out = []
        for a, b in (("m0", "m1"), ("m1", "m2"), ("m2", "m3"), ("m1", "m3"), ("m0", "m3")):
            sl = [s for (s, arm), p in by.items() if arm == a and cast in (p["cast"], "both") and p["cond"] == cond and (s, b) in by]
            x = sum(by[(s, a)]["k"] > by[(s, b)]["k"] for s in sl)
            y = sum(by[(s, b)]["k"] > by[(s, a)]["k"] for s in sl)
            out.append(f"{a}-{b} {x}/{y} ({mc(x, y):.3f})")
        print(f"  {cast} {cond:5s} " + "  ".join(out))
alljobs = [json.loads(p) for p, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (R,))]
dk = [(int(p["name"] + ".png" in keep), int(p["dup_of"] + ".png" in keep)) for p in alljobs if p.get("dup_of")]
from v3.evalround import ac1  # noqa: E402
k_, pa = ac1(dk)
print(f"\nduplicates, keep: n {len(dk)}, agreement {pa:.3f}, AC1 {k_:.3f}, kept {sum(a for a, _ in dk)}/{sum(b for _, b in dk)}")
# m3 with a Danbooru-only tag: is the character one the user's lines have?
from genders import danbooru_dict  # noqa: E402
cat, _ = danbooru_dict()
mine = collections.Counter()
for L in json.load(open(os.path.join(models["m1"], "corpus.json"), encoding="utf-8"))["corpus"]:
    for t in L["tags"]:
        if cat.get(t) == 4:
            mine[t] += 1
print("\ncharacter of the prompt (named): in the user's lines / from elsewhere / none -> keep rate")
for cond in ("free", "known", "new"):
    for a in ARMS:
        P = [p for p in jobs if p["arm"] == a and p["cond"] == cond]
        g = collections.defaultdict(list)
        for p in P:
            ch = [t for t in p["T"] if cat.get(t) == 4]
            g["user's" if ch and any(mine[t] for t in ch) else "elsewhere" if ch else "none"].append(p["k"])
        print(f"  {cond:5s} {a}: " + "  ".join(f"{k} {len(v)} keep {sum(v) / len(v):.3f}" for k, v in sorted(g.items())))
