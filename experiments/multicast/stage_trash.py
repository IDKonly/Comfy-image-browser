"""The user's sorting of the stage round against the tagger's judge: which thrown-out pictures did the judge
pass, how close its view score came, and which prompt tags they carry."""
import collections, json, math, os, sys
sys.stdout.reconfigure(encoding="utf-8")
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
from autoloop_real import COMFY, JUDGE_AT, SECOND_GIRL, VIEWS
import auto_screen
from stage_round import folder
D = folder()
trash = set(os.listdir(os.path.join(D, "_Trash")))
judge, _ = auto_screen.tagger(COMFY)
rows = []
for l in open(os.path.join(D, "manifest.jsonl"), encoding="utf-8"):
    j = json.loads(l)
    name = j["file"] + ".png"
    path = os.path.join(D, "_Trash", name) if name in trash else os.path.join(D, name)
    if not os.path.exists(path):
        continue
    seen = judge(path)["seen"]
    view = max(seen.get(t, 0) for t in VIEWS)
    girl = max(seen.get(t, 0) for t in SECOND_GIRL)
    top_view = max(VIEWS, key=lambda t: seen.get(t, 0))
    rows.append({**j, "trash": name in trash, "view": view, "girl": girl, "top_view": top_view,
                 "seen": {t: p for t, p in seen.items() if p >= 0.2}})
json.dump(rows, open(os.path.join(D, "trash_read.json"), "w", encoding="utf-8"), ensure_ascii=False)
fail = lambda r: max(r["view"], r["girl"]) >= JUDGE_AT
n = len(rows)
print(f"{n} pictures, user trashed {sum(r['trash'] for r in rows)}, judge failed {sum(fail(r) for r in rows)}")
print(f"   trashed & failed {sum(r['trash'] and fail(r) for r in rows)}, trashed & passed {sum(r['trash'] and not fail(r) for r in rows)}, "
      f"kept & failed {sum(not r['trash'] and fail(r) for r in rows)}")
for arm in sorted({r["arm"] for r in rows}):
    R = [r for r in rows if r["arm"] == arm]
    print(f"   {arm:9s} trashed {sum(r['trash'] for r in R)/len(R):.2f}  judge {sum(fail(r) for r in R)/len(R):.2f}  "
          f"by stage " + " ".join(f"{s}:{sum(r['trash'] for r in R if r['stage']==s)/max(1,sum(1 for r in R if r['stage']==s)):.2f}" for s in range(5)))
missed = [r for r in rows if r["trash"] and not fail(r)]
import numpy as np
print("\nview score of trashed pictures the judge passed:", np.round(np.percentile([r["view"] for r in missed], [10, 25, 50, 75, 90]), 3))
print("view score of kept pictures:", np.round(np.percentile([r["view"] for r in rows if not r["trash"]], [50, 75, 90, 95]), 3))
for at in (0.35, 0.25, 0.2, 0.15, 0.1, 0.05):
    f = lambda r: max(r["view"], r["girl"]) >= at
    print(f"   judge at {at}: catches {sum(r['trash'] and f(r) for r in rows)}/{sum(r['trash'] for r in rows)} trashed, "
          f"flags {sum(not r['trash'] and f(r) for r in rows)}/{sum(not r['trash'] for r in rows)} kept")
print("   which view tag scores highest on missed ones:", collections.Counter(r["top_view"] for r in missed).most_common(6))
# prompt tags that go with trash among judge-passed pictures
passed = [r for r in rows if not fail(r)]
tags = collections.Counter(t for r in passed for t in set(r["text"].split(", ")))
out = []
for t, c in tags.items():
    if c < 8:
        continue
    a = [r["trash"] for r in passed if t in r["text"].split(", ")]
    b = [r["trash"] for r in passed if t not in r["text"].split(", ")]
    pa, pb = sum(a) / len(a), sum(b) / len(b)
    p = (sum(a) + sum(b)) / len(passed)
    z = (pa - pb) / math.sqrt(p * (1 - p) * (1 / len(a) + 1 / len(b)))
    out.append((z, t, round(pa, 2), len(a)))
out.sort(reverse=True)
print("\nprompt tags with the user's trash, judge-passed pictures (z, tag, trash rate, n):")
for x in out[:20]:
    print("  ", round(x[0], 1), x[1:])
seen_c = collections.Counter(t for r in missed for t in r["seen"])
seen_k = collections.Counter(t for r in passed if not r["trash"] for t in r["seen"])
nk = sum(1 for r in passed if not r["trash"])
print("\ntagger tags seen (>=0.2) far more on missed trash than on kept:")
lift = sorted(((seen_c[t] / len(missed)) / max(seen_k[t] / nk, 0.01), t, seen_c[t]) for t in seen_c if seen_c[t] >= 5)
for x in lift[-20:][::-1]:
    print("  ", round(x[0], 1), x[1], x[2])
