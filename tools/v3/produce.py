"""The production generator (chosen 2026-10-15 after rounds r1-r3): r3's `v3e`.

  each prompt   the v3 generator (plan -> content model inside the scene compiler -> finalize), N_CANDIDATES drafts
  the choice    the draft with the best log((1 - P(judge fails)) (1 - P(thrown out))), where a girl+boy draft's
                P(thrown out) is read from the scene's structure (risk.PairRisk), plus a price on drifting from the
                generator's own mix (hand load, garments, a place, and for one girl the rating):
                DUAL * log(p*/p^) per category, p* = the first drafts' shares, p^ = the chosen ones' so far
  repeats       a character used within RECENT prompts counts half
Measured (user's blind sorting, r3): one girl 2.7-4.0% thrown out with the mix kept (NSFW 10-14%, hand load as
written), girl+boy 4.7% (against 10.7% for the plain best of 8).

The price needs the long run, so its counts persist (produce_state.json beside the store) and a later call goes on
from them. Planning runs on the CPU: it must not hold video memory while ComfyUI draws.

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.produce --n 200 [--pair 0.5] [--out prompts.txt]
        one prompt a line (no quality block: the workflow adds it), for the workflow's TextQueueLine
        [--must "classroom, school uniform"] [--ban "glasses"] [--boost "smile"]
"""
import argparse
import collections
import json
import math
import os
import random
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.join(TOOLS, "multicast"), os.path.join(TOOLS, "autoloop")]
from v3.store import DATA  # noqa: E402

N_CANDIDATES = 8
DUAL = 0.5
RECENT = 30
BOOST = 2.0           # --boost: logit bias (x7.4 odds before top-p)
STATE = os.path.join(DATA, "produce_state.json")


class Producer:
    def __init__(self, rng=None, state=STATE, cards=False, model_dir=None, temp=None):
        from finalize import finalize
        from v3.evalround import her
        from v3.gen import Gen
        from v3.risk import PairRisk, Risk
        self.finalize, self.her = finalize, her
        self.rng = rng or random.Random()
        self.gen = Gen(random.Random(self.rng.getrandbits(64)), device="cpu", model_dir=model_dir)
        if temp:
            self.gen.temp = temp
        if not cards:
            self.gen.cards = None          # as measured in r3 (character cards: not yet tested on their own)
        self.risk, self.pair_risk = Risk(), PairRisk()
        self.path = state
        s = json.load(open(state, encoding="utf-8")) if state and os.path.exists(state) else {}
        self.natural = {c: collections.Counter(s.get("natural", {}).get(c, {})) for c in ("solo", "pair")}
        self.seen = {c: collections.Counter(s.get("seen", {}).get(c, {})) for c in ("solo", "pair")}
        self.n = collections.Counter(s.get("n", {}))
        self.recent = collections.deque(s.get("recent", []), maxlen=RECENT)

    def mix(self, T, rating, cast):
        from plausible import is_place
        from v3.risk import load_features
        L = load_features(T)
        m = {f"hands={min(int(round(L[1] * 4)), 2)}", f"garments={min(int(round(L[2] * 4)), 3)}",
             f"place={any(is_place(t) for t in T)}"}
        # the girl+boy rating is left free (user, 2026-10-14: no more non-sex girl+boy scenes than the choice leaves)
        return m if cast == "pair" else m | {f"rating={rating}"}

    def one(self, cast, must=(), ban=(), boost=None):
        """must / ban / boost: see Gen.write. A draft the finishing rules took a required tag out of, or put a banned
        one into, loses to any draft that keeps them, whatever its risk."""
        drafts = []
        for _ in range(N_CANDIDATES):
            T = self.finalize(self.gen.one(cast, must=must, ban=ban, boost=boost))
            drafts.append((T, self.mix(T, self.gen.last["plan"]["rating"], cast)))
        if must or ban:
            def kept(T):
                S = set(T)
                return sum(t in S for t in must) - sum(t in S for t in ban)
            top = max(kept(T) for T, _ in drafts)
            short = [t for t in must if not any(t in T for T, _ in drafts if kept(T) == top)]
            drafts = [d for d in drafts if kept(d[0]) == top]
            self.short = short                 # required tags no draft could keep (the bodies or the rules refused)
        else:
            self.short = []
        self.natural[cast].update(drafts[0][1])
        i = self.n[cast]

        def score(d):
            T, m = d
            r = self.risk.score(T)
            trash = self.pair_risk.score(T) if cast == "pair" else r["trash"]
            v = math.log(max((1 - r["fail"]) * (1 - trash), 1e-6))
            if self.her(T) in self.recent:
                v += math.log(0.5)
            for k in m:
                v += DUAL * math.log(((self.natural[cast][k] + 1) / (i + 2)) / ((self.seen[cast][k] + 1) / (i + 2)))
            return v
        T, m = max(drafts, key=score)
        self.seen[cast].update(m)
        self.n[cast] += 1
        h = self.her(T)
        if h:
            self.recent.append(h)
        return T

    def save(self):
        if not self.path:
            return
        tmp = self.path + ".tmp"
        json.dump({"natural": self.natural, "seen": self.seen, "n": self.n, "recent": list(self.recent)},
                  open(tmp, "w", encoding="utf-8"), ensure_ascii=False)
        os.replace(tmp, self.path)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=100)
    ap.add_argument("--pair", type=float, default=0.5, help="share of girl+boy prompts")
    ap.add_argument("--out", help="write here (default: stdout)")
    ap.add_argument("--seed", type=int)
    ap.add_argument("--cards", action="store_true", help="character cards (untested on their own)")
    ap.add_argument("--must", default="", help="tags every prompt carries, comma separated")
    ap.add_argument("--ban", default="", help="tags no prompt carries, comma separated")
    ap.add_argument("--boost", default="", help="tags made likelier, comma separated (logit +BOOST each)")
    ap.add_argument("--temp", type=float, help="sampling temperature (default 1.0; 1.2-1.4 for more new pairings)")
    a = ap.parse_args()
    split = lambda x: [t.strip().lower().replace("_", " ") for t in x.split(",") if t.strip()]  # noqa: E731
    must, ban = split(a.must), split(a.ban)
    boost = {t: BOOST for t in split(a.boost)}
    rng = random.Random(a.seed)
    p = Producer(rng, cards=a.cards, temp=a.temp)
    lines = []
    for k in range(a.n):
        cast = "pair" if rng.random() < a.pair else "solo"
        lines.append(", ".join(p.one(cast, must, ban, boost)))
        if p.short:
            print(f"! prompt {k + 1}: could not keep {', '.join(p.short)}", file=sys.stderr, flush=True)
        if (k + 1) % 25 == 0:
            p.save()
            print(f"{k + 1}/{a.n}", file=sys.stderr, flush=True)
    p.save()
    text = "\n".join(lines) + "\n"
    if a.out:
        open(a.out, "w", encoding="utf-8").write(text)
        print(f"{len(lines)} prompts -> {a.out}", file=sys.stderr)
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
