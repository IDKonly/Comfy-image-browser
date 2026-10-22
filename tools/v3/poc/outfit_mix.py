"""Does v3 mix outfits? For the autogen batch's prompts: the garments (tags whose tree step is `wearing`), and whether
that set is one training line's outfit (exactly, or a part of one), or put together from several lines."""
import collections
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
from v3.lm import OUT  # noqa: E402
from v3.store import connect, tags_of  # noqa: E402

sys.stdout.reconfigure(encoding="utf-8")
WEAR = 4
C = json.load(open(os.path.join(OUT, "corpus.json"), encoding="utf-8"))["corpus"]
step = collections.defaultdict(collections.Counter)
for L in C:
    for t, s in zip(L["tags"], L["steps"]):
        step[t][s] += 1
dom = {t: c.most_common(1)[0][0] for t, c in step.items()}
mine = [L for L in C if not L.get("pre")]
outfits = [frozenset(t for t, s in zip(L["tags"], L["steps"]) if s == WEAR) for L in mine]
outfits = [o for o in outfits if o]
exact = set(outfits)
by_tag = collections.defaultdict(list)
for i, o in enumerate(outfits):
    for t in o:
        by_tag[t].append(i)
con = connect()
rows = [json.loads(p) for p, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = '20261017'")]
res = collections.Counter()
sizes = collections.Counter()
examples = []
for p in rows:
    T = [t.replace("_", " ") for t in tags_of(p["text"])]
    G = frozenset(t for t in T if dom.get(t) == WEAR)
    if len(G) < 2:
        res["0-1 garments"] += 1
        continue
    sizes[len(G)] += 1
    if G in exact:
        res["one line's whole outfit"] += 1
        continue
    # a part of one line's outfit?
    cand = set.intersection(*[set(by_tag[t]) for t in G]) if all(t in by_tag for t in G) else set()
    if cand:
        res["part of one line's outfit"] += 1
        continue
    res["pieces from several lines"] += 1
    if len(examples) < 12:
        examples.append((p["cast"], sorted(G)))
n = sum(res.values())
print(f"{n} prompts (batch 20261017, model {OUT})")
for k, v in res.most_common():
    print(f"  {k:28s} {v:5d}  {v / n:.1%}")
print("garments per prompt (2+):", dict(sorted(sizes.items())))
print("\nput together from several lines, e.g.:")
for c, G in examples:
    print(f"  [{c}] {', '.join(G)}")
