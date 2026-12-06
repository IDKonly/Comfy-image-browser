"""The production generator's command line. Since 2026-11-03 it writes with r9/r10's `lora_keep` arm
(lora_produce.py: r10 kept 33.8% against 23.8% for the class below, near-copies of the user's own lines not counted).
`--gen base` is the earlier one, below (chosen 2026-10-15 after rounds r1-r3): r3's `v3e` on the r6_argon content
model, extended with r8's Tri-Objective Selector (`algo="r8"`).

  each prompt   the v3 generator (plan -> content model inside the scene compiler -> finalize), N_CANDIDATES drafts
  the choice    the draft with the best log((1 - P(judge fails)) (1 - P(thrown out))), where a girl+boy draft's
                P(thrown out) is read from the scene's structure (risk.PairRisk), plus a price on drifting from the
                generator's own mix (hand load, garments, a place, and for one girl the rating):
                DUAL * log(p*/p^) per category, p* = the first drafts' shares, p^ = the chosen ones' so far.
                When `algo="r8"`, drafts are produced with Anchor-First Bidirectional Scene Planning + Semantic Pivot
                Sampling and scored by the Tri-Objective Selector (Safety + Learned Taste Log-Odds + Creative Novel
                Pair/Bridge Synergy + Dual Mix Price).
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
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3.store import DATA  # noqa: E402

N_CANDIDATES = 8
N_CANDIDATES_R8 = 12
DUAL = 0.5
RECENT = 30
BOOST = 2.0           # --boost: logit bias (x7.4 odds before top-p)
STATE = os.path.join(DATA, "produce_state.json")
CAST_BASE = {"1girl", "1boy", "solo", "hetero"}


class Producer:
    def __init__(self, rng=None, state=STATE, cards=False, model_dir=None, temp=None, algo="base", device="cpu"):
        from finalize import finalize
        from v3.evalround import her
        from v3.gen import Gen
        from v3.risk import PairRisk, Risk
        self.finalize, self.her = finalize, her
        self.rng = rng or random.Random()
        self.algo = algo
        self.gen = Gen(random.Random(self.rng.getrandbits(64)), device=device, model_dir=model_dir)
        self.gen.set_algo(algo)
        if temp:
            self.gen.temp = temp
        if not cards:
            self.gen.cards = None          # as measured in r3 (character cards: not yet tested on their own)
        self.risk, self.pair_risk = Risk(), PairRisk()
        self.path = state
        if state and os.path.exists(state):
            with open(state, encoding="utf-8") as f:
                s = json.load(f)
        else:
            s = {}
        self.natural = {c: collections.Counter(s.get("natural", {}).get(c, {})) for c in ("solo", "pair")}
        self.seen = {c: collections.Counter(s.get("seen", {}).get(c, {})) for c in ("solo", "pair")}
        self.n = collections.Counter(s.get("n", {}))
        self.recent = collections.deque(s.get("recent", []), maxlen=RECENT)
        if self.algo == "r8":
            self._init_r8_scorer()

    def _init_r8_scorer(self):
        """Precompute known folder tags, known folder pairs, and empirical Keep taste log-odds for Factor G3."""
        self.known_tags = set()
        self.known_pairs = set()
        kept_cnt = collections.Counter()
        base_cnt = collections.Counter()
        n_kept_lines = 0
        n_base_lines = 0
        for L in self.gen.lines:
            if L.get("pre"):
                continue
            S = sorted(set(L["tags"]) - CAST_BASE)
            self.known_tags.update(S)
            for a in range(len(S)):
                for b in range(a + 1, len(S)):
                    self.known_pairs.add((S[a], S[b]))
            if L.get("kept"):
                n_kept_lines += 1
                kept_cnt.update(S)
            else:
                n_base_lines += 1
                base_cnt.update(S)

        self.tag_taste = {}
        denom_k = max(n_kept_lines, 1) + 20.0
        denom_b = max(n_base_lines, 1) + 20.0
        for t in self.known_tags:
            pk = (kept_cnt[t] + 1.5) / denom_k
            pb = (base_cnt[t] + 1.5) / denom_b
            self.tag_taste[t] = max(-0.8, min(1.2, math.log(pk / pb)))

    def _synergy_and_taste(self, T, refused_cnt):
        """Factor G3: Tri-Objective terms (Learned Keep Taste + Sweet-Spot Novel Pair & Bridge Synergy)."""
        S = sorted(set(T) - CAST_BASE)
        if not S:
            return 0.0
        # 1. Empirical Keep taste alignment across scene tags
        taste_vals = [self.tag_taste.get(t, 0.05) for t in S]
        taste_score = sum(taste_vals) / len(taste_vals)

        # 2. Novel pair ratio among known tags + bridge tag bonus
        known_in_T = [t for t in S if t in self.known_tags]
        n_bridge = sum(t not in self.known_tags for t in S)
        n_pairs = 0
        n_novel_pairs = 0
        for a in range(len(known_in_T)):
            for b in range(a + 1, len(known_in_T)):
                n_pairs += 1
                if (known_in_T[a], known_in_T[b]) not in self.known_pairs:
                    n_novel_pairs += 1
        np_ratio = n_novel_pairs / max(n_pairs, 1)
        # Creative sweet spot: np_ratio around 0.12..0.35 (avoids both 0.0 cliché copies and >0.55 random salads)
        if 0.08 <= np_ratio <= 0.38:
            syn_score = 0.35 - 1.8 * abs(np_ratio - 0.22)
        else:
            syn_score = -0.15 * abs(np_ratio - 0.22)
        if 1 <= n_bridge <= 2:
            syn_score += 0.18
        elif n_bridge > 3:
            syn_score -= 0.20 * (n_bridge - 3)
        # Penalize drafts that fought the scene compiler heavily
        if refused_cnt > 6:
            syn_score -= 0.04 * (refused_cnt - 6)
        return 0.35 * taste_score + 0.45 * syn_score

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
        n_cand = N_CANDIDATES_R8 if self.algo == "r8" else N_CANDIDATES
        drafts = []
        for _ in range(n_cand):
            T = self.finalize(self.gen.one(cast, must=must, ban=ban, boost=boost))
            refused_cnt = len(self.gen.last.get("refused", ()))
            drafts.append((T, self.mix(T, self.gen.last["plan"]["rating"], cast), refused_cnt))
        if must or ban:
            def kept(T):
                S = set(T)
                return sum(t in S for t in must) - sum(t in S for t in ban)
            top = max(kept(T) for T, _, _ in drafts)
            short = [t for t in must if not any(t in T for T, _, _ in drafts if kept(T) == top)]
            drafts = [d for d in drafts if kept(d[0]) == top]
            self.short = short                 # required tags no draft could keep (the bodies or the rules refused)
        else:
            self.short = []
        self.natural[cast].update(drafts[0][1])
        i = self.n[cast]

        def score(d):
            T, m, refused_cnt = d
            r = self.risk.score(T)
            trash = self.pair_risk.score(T) if cast == "pair" else r["trash"]
            v = math.log(max((1 - r["fail"]) * (1 - trash), 1e-6))
            if self.her(T) in self.recent:
                v += math.log(0.5)
            for k in m:
                v += DUAL * math.log(((self.natural[cast][k] + 1) / (i + 2)) / ((self.seen[cast][k] + 1) / (i + 2)))
            if self.algo == "r8":
                v += self._synergy_and_taste(T, refused_cnt)
            return v
        T, m, _ = max(drafts, key=score)
        self.seen[cast].update(m)
        self.n[cast] += 1
        h = self.her(T)
        if h:
            self.recent.append(h)
        return T

    def save(self):
        if not self.path:
            return
        os.makedirs(os.path.dirname(os.path.abspath(self.path)), exist_ok=True)
        tmp = self.path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump({"natural": self.natural, "seen": self.seen, "n": self.n, "recent": list(self.recent)},
                      f, ensure_ascii=False)
        os.replace(tmp, self.path)

    def close(self):
        if getattr(self, "gen", None) is not None:
            if hasattr(self.gen, "close"):
                self.gen.close()
            self.gen = None


def main():
    import time
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=100)
    ap.add_argument("--pair", type=float, default=0.5, help="share of girl+boy prompts")
    ap.add_argument("--out", help="write here (default: stdout)")
    ap.add_argument("--seed", type=int)
    ap.add_argument("--cards", action="store_true", help="character cards (--gen base only)")
    ap.add_argument("--character", default="", help="fixed step-0 character/appearance tags, comma separated")
    ap.add_argument("--explore", type=float, default=0.15, help="exploration arm share in [0.0, 0.5] for lora_keep")
    ap.add_argument("--no-near-penalty", action="store_true", help="disable near-copy penalty in lora_keep")
    ap.add_argument("--no-qwen-reranker", action="store_true", help="disable Qwen3 2-stage GPU reranking")
    ap.add_argument("--no-ledger", action="store_true", help="do not record generated prompts to v3.sqlite")
    ap.add_argument("--must", default="", help="tags every prompt carries, comma separated")
    ap.add_argument("--ban", default="", help="tags no prompt carries, comma separated")
    ap.add_argument("--boost", default="", help="tags made likelier, comma separated (logit +BOOST each)")
    ap.add_argument("--temp", type=float, help="sampling temperature (default 1.0; 1.2-1.4 for more new pairings)")
    ap.add_argument("--algo", default="base", choices=["base", "r8"], help="--gen base: base or r8 (Factor G)")
    ap.add_argument("--gen", default="lora_keep", choices=["lora_keep", "base"],
                    help="lora_keep (production since 2026-11-03) or base (r6_argon, v3e; --cards / --temp / --algo)")
    ap.add_argument("--send", action="store_true", help="send generated prompts directly to ComfyUI queue")
    ap.add_argument("--comfy-url", default=(os.environ.get("COMFYVIEW_COMFY_URL") or "http://127.0.0.1:8188").rstrip("/"), help="ComfyUI server URL")
    ap.add_argument("--template", default="", help="workflow template PNG/JSON path (empty = saved default)")
    ap.add_argument("--subfolder", default="auto screening/v3auto/{date}", help="ComfyUI output subfolder")
    ap.add_argument("--width", type=int, default=None, help="override workflow image width")
    ap.add_argument("--height", type=int, default=None, help="override workflow image height")
    a = ap.parse_args()
    split = lambda x: [t.strip().lower().replace("_", " ") for t in x.split(",") if t.strip()]  # noqa: E731
    must, ban = split(a.must), split(a.ban)
    character = [t.strip() for t in a.character.split(",") if t.strip()]
    boost = {t: BOOST for t in split(a.boost)}
    explore = max(0.0, min(0.5, float(a.explore)))
    rng = random.Random(a.seed)
    if a.gen == "base":
        p = Producer(rng, cards=a.cards, temp=a.temp, algo=a.algo)
        if character:
            must = list(dict.fromkeys(character + must))
        print("DEVICE cpu", file=sys.stderr, flush=True)
    else:
        from v3.lora_produce import production
        if a.cards or a.temp or a.algo != "base":
            print("! --cards / --temp / --algo apply to --gen base only: ignored", file=sys.stderr, flush=True)
        p = production(
            random.Random(rng.getrandbits(64)),
            use_qwen_reranker="off" if a.no_qwen_reranker else "auto",
        )
        mode = f"{p.dev}+qwen3" if getattr(p, "qwen_reranker", None) is not None else str(getattr(p, "dev", "cpu"))
        print(f"DEVICE {mode}", file=sys.stderr, flush=True)
    lines = []
    ledger_entries = []
    now = time.time()
    try:
        if a.gen == "lora_keep":
            casts = ["pair" if rng.random() < a.pair else "solo" for _ in range(a.n)]
            batch_iter = p.produce_batch(
                casts,
                must=must,
                ban=ban,
                boost=boost,
                character=character,
                explore=explore,
                anti_near=not a.no_near_penalty,
            )
            for k, (T, meta, short) in enumerate(batch_iter):
                entry = dict(meta)
                entry["text"] = ", ".join(T)
                entry["cast"] = casts[k]
                entry["made"] = now + k * 1e-4
                ledger_entries.append(entry)
                lines.append(entry["text"])
                if short:
                    print(f"! prompt {k + 1}: could not keep {', '.join(short)}", file=sys.stderr, flush=True)
                if (k + 1) % 25 == 0:
                    p.save()
                print(f"{k + 1}/{a.n}", file=sys.stderr, flush=True)
        else:
            for k in range(a.n):
                cast = "pair" if rng.random() < a.pair else "solo"
                T = p.one(cast, must, ban, boost)
                lines.append(", ".join(T))
                if p.short:
                    print(f"! prompt {k + 1}: could not keep {', '.join(p.short)}", file=sys.stderr, flush=True)
                if (k + 1) % 25 == 0:
                    p.save()
                print(f"{k + 1}/{a.n}", file=sys.stderr, flush=True)
        p.save()
    finally:
        if hasattr(p, "close"):
            p.close()
    if ledger_entries and not a.no_ledger:
        try:
            from v3.store import connection, record_generated_prompts
            with connection() as con:
                record_generated_prompts(con, ledger_entries)
        except Exception as exc:
            print(f"! ledger write skipped: {exc}", file=sys.stderr, flush=True)
    if a.send and lines:
        from v3.comfy_send import send_prompts
        res = send_prompts(
            lines,
            url=a.comfy_url,
            template_path=a.template or None,
            subfolder=a.subfolder,
            width=a.width,
            height=a.height,
        )
        print(
            f"Queued {res['queued']}/{res['total']} prompts to ComfyUI -> {res['subfolder']}",
            file=sys.stderr,
            flush=True,
        )
    text = "\n".join(lines) + "\n"
    if a.out:
        with open(a.out, "w", encoding="utf-8") as f:
            f.write(text)
        print(f"{len(lines)} prompts -> {a.out}", file=sys.stderr)
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
