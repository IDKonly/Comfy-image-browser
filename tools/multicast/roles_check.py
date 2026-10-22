"""Is a tag filed in the right role? Judged by what the role does in the generator (user, 2026-10-09:
the prompts centre on the girl, so whose body a tag lands on is not the question; whether filing it
so makes the right prompts is).

A role decides two things in PairGen: where in the growing order the tag is taken (an act first, the
rest grown around it; an emotion late, around what is there), and which slot it fills. So for each
tag of manual_roles.tsv and each role it could have:

- the tag is given that role (the shapes of the lines that write it change with it);
- prompts are grown on the shapes of real lines that write the tag, the tag taken when its slot
  comes up;
- the tags the generated prompts carry beside it are compared with the tags real lines carry beside
  it (cosine of the two mean indicator vectors).

The role whose prompts come nearest the real ones is the one the generator should use. Two halves of
the prompts give the noise; a role is only called better than another by more than NOISE_X times it.

    python roles_check.py [--per 80] [--jobs 6]     # roles_check.json + roles_check.txt
"""
import argparse
import collections
import json
import multiprocessing as mp
import os
import random
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
NOISE_X = 3.0
_G = None


def init():
    global _G
    from multicast import PairGen
    _G = PairGen(random.Random(0))
    _G.lines_of = collections.defaultdict(list)
    for T in _G.pair:
        ids = [_G.idx[t] for t in T if t in _G.idx]
        for i in ids:
            _G.lines_of[i].append(ids)


def vec(prompts, skip):
    v = np.zeros(len(_G.vocab), np.float32)
    for ids in prompts:
        for j in set(ids):
            if j != skip:
                v[j] += 1
    return v / max(len(prompts), 1)


def cos(a, b):
    return float(a @ b / (np.linalg.norm(a) * np.linalg.norm(b) + 1e-9))


def check(job):
    tag, per = job
    from multicast import ROLES
    g = _G
    g.rng = random.Random(f"check-{tag}")
    i = g.idx.get(tag)
    if i is None or not g.lines_of[i]:
        return {"tag": tag, "error": "not in the generator's vocabulary"}
    lines = g.lines_of[i]
    real = vec(lines, i)
    half = len(lines) // 2
    ceiling = cos(vec(lines[:half], i), vec(lines[half:], i)) if half >= 3 else None
    old = g.role[i]
    out = {"tag": tag, "lines": len(lines), "current": str(old), "ceiling": ceiling, "roles": {}}
    for r in ROLES:
        g.role[i] = r
        made = []
        for _ in range(per):
            L = lines[g.rng.randrange(len(lines))]
            prof = collections.Counter((g.role[j], g.comp[j]) for j in L)
            names = g.one(1.0, prof=prof, force=i)
            made.append([g.idx[t] for t in names if t in g.idx])
        a, b = vec(made[: per // 2], i), vec(made[per // 2:], i)
        out["roles"][r] = {"sim": round(cos(real, (a + b) / 2), 4), "noise": round(abs(cos(real, a) - cos(real, b)), 4)}
    g.role[i] = old
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--per", type=int, default=80)
    ap.add_argument("--jobs", type=int, default=6)
    ap.add_argument("--only", nargs="*")
    args = ap.parse_args()
    rows = [l.rstrip("\n").split("\t") for l in open(os.path.join(HERE, "manual_roles.tsv"), encoding="utf-8-sig")
            if not l.startswith("#")][1:]
    label = {r[0]: (r[1], r[2].split(" ")[0]) for r in rows}
    tags = args.only or [r[0] for r in rows]
    with mp.Pool(args.jobs, initializer=init) as pool:
        res = []
        for k, x in enumerate(pool.imap_unordered(check, [(t, args.per) for t in tags]), 1):
            res.append(x)
            if k % 20 == 0 or k == len(tags):
                print(f"  {k}/{len(tags)}", flush=True)
    from multicast import ROLES
    lines = []
    tally = collections.Counter()
    for x in sorted(res, key=lambda x: -x.get("lines", 0)):
        if "error" in x:
            lines.append(f"{x['tag']}: {x['error']}")
            continue
        user, guess = label.get(x["tag"], ("", ""))
        R = x["roles"]
        noise = max(np.mean([v["noise"] for v in R.values()]), 1e-3)
        best = max(R, key=lambda r: R[r]["sim"])
        mine = user if user in ROLES else guess
        gap = R[best]["sim"] - R[mine]["sim"]
        verdict = "same" if best == mine else ("better: " + best if gap > NOISE_X * noise else "no difference")
        x.update({"user": user, "guess": guess, "best": best, "gap": round(gap, 4), "noise": round(noise, 4),
                  "verdict": verdict})
        tally[verdict.split(":")[0]] += 1
        sims = "  ".join(f"{r} {R[r]['sim']:.3f}" for r in ROLES)
        lines.append(f"{x['tag']:32s} ({x['lines']:4d} lines) you {user or '-':9s} -> {verdict:22s} | {sims}"
                     f" | noise {noise:.3f} ceiling {x['ceiling'] if x['ceiling'] is None else round(x['ceiling'], 3)}")
    json.dump(res, open(os.path.join(HERE, "roles_check.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    open(os.path.join(HERE, "roles_check.txt"), "w", encoding="utf-8").write("\n".join(lines) + "\n")
    print("\n".join(lines[:40]))
    print(dict(tally))


if __name__ == "__main__":
    main()
