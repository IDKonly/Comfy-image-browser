"""How often the autogen batch's prompts carry a tag the user's own folders (_Keep + tag screening) never wrote:
from the library's other prompts (pretraining) or only from Danbooru bridging posts."""
import collections
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
from v3.lm import OUT  # noqa: E402
from v3.store import DATA, connect, tags_of  # noqa: E402

sys.stdout.reconfigure(encoding="utf-8")
C = json.load(open(os.path.join(OUT, "corpus.json"), encoding="utf-8"))["corpus"]
bridge = json.load(open(os.path.join(DATA, "danbooru_bridge.json"), encoding="utf-8"))
dan_lines = {frozenset(L["tags"]) - {"1girl", "1boy", "solo", "hetero"} for L in bridge["lines"]}
mine, lib, dan = set(), set(), set()
for L in C:
    S = mine if not L.get("pre") else dan if frozenset(L["tags"]) - {"1girl", "1boy", "solo", "hetero"} in dan_lines else lib
    S.update(L["tags"])
BASE = {"1girl", "1boy", "solo", "hetero"}
con = connect()
rows = [json.loads(p) for p, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = '20261017'")]
res = collections.Counter()
cnt = {"lib": collections.Counter(), "dan": collections.Counter(), "unk": collections.Counter()}
per = collections.Counter()
for p in rows:
    T = {t.replace("_", " ") for t in tags_of(p["text"])} - BASE
    out = T - mine
    kinds = set()
    for t in out:
        k = "lib" if t in lib else "dan" if t in dan else "unk"
        kinds.add(k)
        cnt[k][t] += 1
    per[len(out)] += 1
    for k in kinds:
        res[(p["cast"], k)] += 1
        res[("all", k)] += 1
    res[(p["cast"], "n")] += 1
    res[("all", "n")] += 1
    if out:
        res[(p["cast"], "any")] += 1
        res[("all", "any")] += 1
print(f"{res[('all', 'n')]} prompts; tags in the user's folders {len(mine)}, library-only {len(lib - mine)}, Danbooru-only {len(dan - mine - lib)}")
for cast in ("solo", "pair", "all"):
    n = res[(cast, "n")]
    print(f"  {cast:4s} n {n:5d}  any tag outside the folders {res[(cast, 'any')] / n:6.1%}   "
          f"library-only {res[(cast, 'lib')] / n:6.1%}   Danbooru-only {res[(cast, 'dan')] / n:6.1%}   "
          f"other (finishing rules, cards) {res[(cast, 'unk')] / n:6.1%}")
print("tags outside the folders per prompt:", dict(sorted(per.items())))
for k, name in (("dan", "Danbooru-only"), ("lib", "library-only"), ("unk", "other")):
    print(f"\n{name}: {len(cnt[k])} distinct, {sum(cnt[k].values())} uses; most used:")
    print("  " + ", ".join(f"{t} {c}" for t, c in cnt[k].most_common(25)))
V = set(json.load(open(os.path.join(OUT, "corpus.json"), encoding="utf-8"))["vocab"])
print(f"\nmodel vocabulary {len(V)}: in the folders {len(V & mine)}, library-only {len(V & lib - mine)}, "
      f"Danbooru-only {len(V & dan - mine - lib)}")
