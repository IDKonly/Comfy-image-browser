"""Calibrate the new-tag bonus on the replay model: share of prompts with a new tag, which tags, risk."""
import os, random, sys
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
from v3.explore_round import BASE, folder_sets, models  # noqa: E402
from v3.produce import Producer  # noqa: E402
sys.stdout.reconfigure(encoding="utf-8")
M = models()
p = Producer(random.Random(7), state=None, model_dir=M[sys.argv[1] if len(sys.argv) > 1 else "replay"])
mine, _ = folder_sets(p.gen.lines)
for bonus in [float(x) for x in (sys.argv[2] if len(sys.argv) > 2 else "3,5,7").split(",")]:
    p.gen.set_novel(bonus)
    rows, ex = [], []
    for k in range(120):
        T = p.one("solo" if k % 2 == 0 else "pair")
        new = [t for t in sorted(set(T) - BASE) if t not in mine and t not in ("clothes aside", "lifted skirt")]
        rows.append((len(new), p.risk.score(T)["fail"]))
        if new and len(ex) < 6:
            ex.append(f"[{', '.join(new)}] in: {', '.join(T[:22])}")
    print(f"bonus {bonus}: prompts with a new tag {np.mean([n > 0 for n, _ in rows]):.1%}, new tags per prompt "
          f"{np.mean([n for n, _ in rows]):.2f}, risk fail {np.mean([f for _, f in rows]):.3f}", flush=True)
    for e in ex:
        print("   ", e[:300])
