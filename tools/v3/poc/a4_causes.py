"""A4-A6. Data checks of review claims.
A4 (§2.3): SFW girl+boy trash 34% "because two separate bodies split the screen / duplicate": what the tagger sees.
A5 (§2.6-3): `standing` - which companions make it safe (framing, background, support).
A6 (§2.5): is Keep frequent enough for implicit Keep > Pass preference pairs?"""
import collections
import sys

import numpy as np
from common import eval_rows, label_rows

sys.stdout.reconfigure(encoding="utf-8")
rows = eval_rows()
VIEW = ["multiple_views", "comic", "split_screen", "4koma", "collage", "reference_sheet", "variations", "inset"]
MORE = ["2girls", "multiple_girls", "3girls", "2boys", "multiple_boys", "3boys"]
ON = 0.35

print("A4. girl+boy pictures by rating: what the tagger sees on trashed ones")
for nsfw in (False, True):
    R = [r for r in rows if r["cast"] == "pair" and r["nsfw"] == nsfw]
    T = [r for r in R if r["y"]]
    def share(rs, f):
        return np.mean([f(r) for r in rs]) if rs else float("nan")
    view = lambda r: max(r["seen"].get(t, 0) for t in VIEW) >= ON
    more = lambda r: max(r["seen"].get(t, 0) for t in MORE) >= ON
    noman = lambda r: max(r["seen"].get(t, 0) for t in ("1boy", "hetero", "2boys", "multiple_boys")) < ON
    print(f"  {'NSFW' if nsfw else 'SFW '} n {len(R)} trash {np.mean([r['y'] for r in R]):.3f} | among trashed: split views {share(T, view):.2f}, "
          f"extra person {share(T, more):.2f}, no man seen {share(T, noman):.2f} | among kept: views {share([r for r in R if not r['y']], view):.2f} "
          f"extra {share([r for r in R if not r['y']], more):.2f} no man {share([r for r in R if not r['y']], noman):.2f}")
    if not nsfw:
        c_t = collections.Counter(t for r in T for t in set(r["T"]))
        c_k = collections.Counter(t for r in R if not r["y"] for t in set(r["T"]))
        nt, nk = len(T), len(R) - len(T)
        en = sorted(((c_t[t] + .5) / (nt + 1) / ((c_k[t] + .5) / (nk + 1)), c_t[t], c_k[t], t) for t in set(c_t) | set(c_k) if c_t[t] + c_k[t] >= 8)
        print("   SFW pair prompt tags most enriched in trash:", "; ".join(f"{t} {a}/{b}" for _, a, b, t in en[::-1][:14]))
        print("   least (protective):", "; ".join(f"{t} {a}/{b}" for _, a, b, t in en[:10]))

print("\nA5. `standing` among all user-labelled pictures")
L = label_rows()
S = [r for r in L if "standing" in r["T"]]
N = [r for r in L if "standing" not in r["T"]]
print(f"  with standing n {len(S)} trash {np.mean([r['y'] for r in S]):.3f}; without n {len(N)} trash {np.mean([r['y'] for r in N]):.3f}")
for group, tags in (("framing", ["full body", "cowboy shot", "upper body", "feet out of frame", "portrait", "close-up"]),
                    ("background", ["simple background", "white background", "outdoors", "indoors", "classroom", "street", "bedroom"]),
                    ("support/pose", ["leaning forward", "against wall", "hand on own hip", "hands on own hips", "arms behind back", "holding", "walking", "contrapposto", "legs apart", "looking back"])):
    print(f"  {group}:")
    for t in tags:
        a = [r["y"] for r in S if t in r["T"]]
        b = [r["y"] for r in S if t not in r["T"]]
        if len(a) >= 15:
            print(f"     standing + {t:20s} n {len(a):4d} trash {np.mean(a):.3f}   (standing without it {np.mean(b):.3f})")

print("\nA6. user labels by kind")
from v3.store import connect
con = connect()
for src, val, n in con.execute("SELECT source, value, count(*) FROM label WHERE source LIKE 'user:%' GROUP BY 1, 2"):
    print(f"  {src:11s} {val:6s} {n}")
