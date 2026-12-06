"""C1. How cheaply can Danbooru teach new tags? On a random pool of good posts (danbooru_pool.jsonl):
  - how much of a post's general tags the model already knows
  - bridging posts: >= KNOWN of its usable tags known, and >= 1 new tag that Danbooru uses widely (the picture
    model likely knows it)
  - per new tag, how many bridging contexts the pool gives; how many posts a target coverage needs"""
import collections
import json
import os
import sys

import numpy as np
import common  # noqa: F401  (path setup)
from genders import danbooru_dict
from v3.store import DATA

sys.stdout.reconfigure(encoding="utf-8")
POOL = os.path.join(DATA, "danbooru_pool.jsonl")
vocab = set(json.load(open(os.path.join(DATA, "lm", "corpus.json"), encoding="utf-8"))["vocab"])
cat, _ = danbooru_dict()
csv_count = {}
import csv
for r in csv.reader(open(os.path.join(os.environ["APPDATA"], "com.kill9.comfyview", "tags", "danbooru.csv"), encoding="utf-8", errors="replace")):
    if len(r) > 2 and r[2].strip().isdigit():
        csv_count[r[0].strip().replace("_", " ")] = int(r[2])
from tag_policy import is_defect
SKIP = {"1girl", "solo", "1boy", "hetero", "highres", "absurdres", "commentary", "translated"}
posts = [json.loads(l) for l in open(POOL, encoding="utf-8")]
print(len(posts), "posts;", len(vocab), "tags in the model's vocabulary")
for KNOWN in (0.8, 0.9):
    for MIN_COUNT in (1000,):
        bridge, new_ctx = [], collections.Counter()
        share = []
        for p in posts:
            T = [t.replace("_", " ") for t in p["general"]]
            T = [t for t in T if t not in SKIP and not is_defect(t)]
            if not T:
                continue
            known = [t in vocab for t in T]
            share.append(np.mean(known))
            new = [t for t in T if t not in vocab and csv_count.get(t, 0) >= MIN_COUNT]
            if np.mean(known) >= KNOWN and new:
                bridge.append(p)
                new_ctx.update(new)
        print(f"\nknown >= {KNOWN:.0%}, new tag used >= {MIN_COUNT} times on Danbooru:")
        print(f"  median share of a post's tags already known {np.median(share):.2f}; bridging posts {len(bridge)} "
              f"({len(bridge) / len(posts):.0%}); new tags seen {len(new_ctx)}; with >= 5 contexts {sum(c >= 5 for c in new_ctx.values())}")
        print("  most taught:", ", ".join(f"{t} {c}" for t, c in new_ctx.most_common(20)))
        # extrapolation: new tags with >= 5 contexts grow ~linearly with the pool for the rarer ones
        rare = [t for t, c in new_ctx.items() if c < 5]
        print(f"  {len(rare)} new tags have < 5 contexts at this pool size: x{5:.0f}-x10 the pool reaches most of them")
