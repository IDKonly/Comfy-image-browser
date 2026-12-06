"""A world where the truth is known, to check that the loop in autoloop_core does what it claims
over a week of rendering.

The world draws prompts the way a library does (tag frequencies fall off as a power law, prompts
of 14-24 tags) and fails a picture with a probability set by each tag's own difficulty, the seed,
and planted conflicts of four shapes:

- flat      a and b together fail, whatever else is there (a one-level rule is right)
- gated     a and b fail together only beside c (the rule must look at c: a depth-1 tree)
- switched  a and b fail together. Away from c a cue cures it and dropping a tag only halves it;
            beside c the cue makes it worse and a drop cures it (like `solo`, which cures a girl
            alone and breaks a scene with someone else in it): depth 1, a different action on
            each side, and the difference is in pictures, not just in tags kept
- gated2    a and b fail together only beside both c and d (depth 2)

A render is a deterministic function of prompt and seed, like ComfyUI's: two prompts that differ
by a tag share the seed's draw most of the time (coupling 0.8), so paired renders differ only
where the prompts really do. The loop never sees any of this; it only renders.

    python autoloop_sim.py [--worlds 10] [--null-worlds 6] [--budget 28000]
"""
import argparse
import collections
import math
import sys
import time
import zlib

import numpy as np

from autoloop_core import KEEP, Loop, act, depth, features, perform

GH_X, GH_W = np.polynomial.hermite.hermgauss(16)
SHAPES = ["flat"] * 5 + ["gated"] * 4 + ["switched"] * 3 + ["gated2"] * 2


def expit(x):
    return 1 / (1 + np.exp(-x))


class SimWorld:
    def __init__(self, seed, planted=True, n_tags=400, base=0.07, sigma_u=0.8, p_lost=0.08, coupling=0.8):
        rng = np.random.default_rng(seed)
        self.T = n_tags
        self.cue = n_tags
        self.width = n_tags + 1
        ranks = np.arange(1, n_tags + 1)
        self.f = ranks ** -1.1 / (ranks ** -1.1).sum()
        self.ft = ranks ** -0.33 / (ranks ** -0.33).sum()     # the explorer's flattened draw
        self.beta = np.append(rng.normal(0, 0.3, n_tags), 0.0)
        self.b0 = math.log(base / (1 - base))
        self.sigma_u, self.p_lost, self.coupling = sigma_u, p_lost, coupling
        self.reliable = np.append(rng.random(n_tags) < 0.5, False)
        self.gen = np.random.default_rng(seed + 1)
        self.sites = []
        used = set()
        if planted:
            contexts = list(rng.permutation(np.arange(0, 12)))
            pool = [t for t in rng.permutation(np.arange(12, 90))]
            for shape in SHAPES:
                a, b = pool.pop(), pool.pop()
                c = int(contexts.pop()) if shape != "flat" else None
                d = int(contexts.pop()) if shape == "gated2" else None
                self.sites.append({"shape": shape, "a": int(a), "b": int(b), "c": c, "d": d,
                                   "gamma": float(rng.uniform(1.3, 2.6))})
                used |= {a, b, c, d}
        self.by_pair = {(min(s["a"], s["b"]), max(s["a"], s["b"])): s for s in self.sites}
        self.inert = [int(t) for t in rng.permutation(np.arange(12, 200)) if t not in used][:20]

    # ------------------------------------------------------------------------- what the loop sees

    def generate(self, kind, force=()):
        g = self.gen
        L = int(g.integers(14, 25))
        p = self.f if kind == "production" else self.ft
        tags = [int(t) for t in g.choice(self.T, size=L, replace=False, p=p)]
        for t in force:
            if t not in tags:
                free = [i for i, x in enumerate(tags) if x not in force]
                tags[free[int(g.integers(len(free)))]] = t
        return tags

    def conflict(self, s, asked):
        out = 0.0
        for c in self.sites:
            if c["shape"] == "switched":
                if c["a"] in asked and c["b"] in asked:
                    if self.cue in s:
                        out += c["gamma"] + 1.0 if c["c"] in s else 0.0
                    elif c["a"] in s and c["b"] in s:
                        out += c["gamma"]
                    elif c["c"] not in s:
                        out += c["gamma"] / 2
            elif c["a"] in s and c["b"] in s:
                shape = c["shape"]
                if (shape == "flat" or (shape == "gated" and c["c"] in s)
                        or (shape == "gated2" and c["c"] in s and c["d"] in s)):
                    out += c["gamma"]
        return out

    def eta(self, final, intent):
        s = set(final)
        return self.b0 + self.beta[list(s)].sum() + self.conflict(s, set(intent))

    def render(self, final, intent, seed):
        g = np.random.default_rng(seed)
        u, z = g.normal(0, self.sigma_u), g.random()
        h = np.random.default_rng([seed, zlib.crc32(np.array(sorted(final), np.int32).tobytes())])
        draw = z if h.random() < self.coupling else h.random()
        v = int(draw >= expit(self.eta(final, intent) + u))
        s = set(final)
        kept = [t for t in intent if t in s]
        lost = sum(1 for t in kept if self.reliable[t] and h.random() < self.p_lost)
        return v, v * (1 - (len(intent) - len(kept) + lost) / len(intent))

    def fingerprint(self):
        """What re-rendering a fixed prompt on a fixed seed shows: it changes only when the world does."""
        return tuple(round(c["gamma"], 6) for c in self.sites)

    # ------------------------------------------------------------------------ what only we know

    def expected(self, final, intent):
        pv = float((GH_W / math.sqrt(math.pi) * (1 - expit(self.eta(final, intent) + math.sqrt(2) * self.sigma_u * GH_X))).sum())
        s = set(final)
        kept = [t for t in intent if t in s]
        rel = sum(bool(self.reliable[t]) for t in kept)
        return pv, pv * (1 - (len(intent) - len(kept) + self.p_lost * rel) / len(intent))

    def oracle(self, intent):
        """Each planted conflict settled by whatever action is best for this very prompt."""
        tags = list(intent)
        for c in self.sites:
            if c["a"] in tags and c["b"] in tags:
                opts = [KEEP, ("drop", c["a"]), ("drop", c["b"]), ("insert", self.cue)]
                tags = max((perform(tags, a) for a in opts), key=lambda t: self.expected(t, intent)[1])
        return tags


def value(world, loop, intents, site=None, tree=None):
    """Expected success and utility of the loop's program on these prompts, optionally with one
    site's tree replaced (and the site put in the program if it is not)."""
    restore = None
    if site is not None:
        restore = (list(site.history), site in loop.program)
        site.history.append(tree)
        if site not in loop.program:
            loop.program.append(site)
    try:
        vs = [world.expected(loop.walk(i)[0], i) for i in intents]
    finally:
        if restore is not None:
            site.history[:] = restore[0]
            if not restore[1]:
                loop.program.remove(site)
    return float(np.mean([v for v, _ in vs])), float(np.mean([u for _, u in vs]))


def drift(world):
    """Halfway through, the model changes under the loop: the first flat conflict goes away (its
    rule now only costs a tag) and a new one appears between two tags that never conflicted."""
    gone = next(c for c in world.sites if c["shape"] == "flat")
    gone["gamma"] = 0.0
    taken = {t for c in world.sites for t in (c["a"], c["b"], c["c"], c["d"])} | set(world.inert)
    a, b = [t for t in range(12, 90) if t not in taken][:2]
    new = {"shape": "flat", "a": a, "b": b, "c": None, "d": None, "gamma": 2.2, "new": True}
    world.sites.append(new)
    world.by_pair[(min(a, b), max(a, b))] = new
    return gone, new


def run(seed, planted, budget, verbose=False, drifting=False):
    world = SimWorld(seed, planted)
    probe = np.random.default_rng(seed + 7)
    keep_gen = world.gen
    world.gen = probe
    evals = [world.generate("production") for _ in range(3000)]
    world.gen = keep_gen
    changes = []

    def on_change(kind, site, old, new, loop):
        g = world.gen
        world.gen = np.random.default_rng(seed * 1000 + len(changes))
        pop = [world.generate("production" if k % 2 else "tempered", force=(site.a, site.b)) for k in range(1500)]
        world.gen = g
        _, u_old = value(world, loop, pop, site, old)
        _, u_new = value(world, loop, pop, site, new)
        truth = world.by_pair.get((min(site.a, site.b), max(site.a, site.b)))
        changes.append({"kind": kind, "at": loop.renders, "gain": u_new - u_old, "site": site.sid,
                        "shape": truth["shape"] if truth else None, "depth": depth(new)})

    loop = Loop(world, cues=[world.cue], inert=world.inert, seed=seed, on_change=on_change)
    base_s, base_u = value(world, loop, evals)
    oracle = [world.expected(world.oracle(i), i) for i in evals]
    traj = [(0, base_s, base_u)]
    nxt = 4000
    t0 = time.time()
    moved = None
    while loop.renders < budget:
        loop.tick()
        if drifting and moved is None and loop.renders >= budget // 2:
            moved = drift(world)
            oracle = [world.expected(world.oracle(i), i) for i in evals]
        if loop.renders >= nxt:
            traj.append((loop.renders, *value(world, loop, evals)))
            nxt += 4000
    traj.append((loop.renders, *value(world, loop, evals)))
    # what the final trees learned, against the planted truth
    found = []
    for c in world.sites:
        site = loop.sites.get((min(c["a"], c["b"]), max(c["a"], c["b"])))
        on = site is not None and site in loop.program
        ctx = {c["c"], c["d"]} - {None}
        found.append({"shape": c["shape"], "adopted": on, "depth": depth(site.tree) if on else None,
                      "context": bool(on and ctx and ctx <= features(site.tree)),
                      "some context": bool(on and ctx & features(site.tree))})
    drift_out = None
    if moved:
        gone, new = moved
        gs = loop.sites.get((min(gone["a"], gone["b"]), max(gone["a"], gone["b"])))
        ns = loop.sites.get((min(new["a"], new["b"]), max(new["a"], new["b"])))
        drift_out = {"gone rule adopted": bool(gs and gs.adopted_at is not None),
                     "gone rule still in program": bool(gs and gs in loop.program),
                     "new found": bool(ns and ns in loop.program),
                     "new found at": next((c["at"] for c in changes if ns and c["site"] == ns.sid and c["kind"] == "site"), None)}
    placebo = [e for e in loop.ledger if e["event"] == "placebo adopted"]
    recertified = sum(e["event"] == "recertified" for e in loop.ledger)
    placebo_tests = [e for e in loop.ledger if e["event"] == "started" and e["placebo"]]
    return {"seed": seed, "planted": planted, "traj": traj, "oracle_s": float(np.mean([v for v, _ in oracle])),
            "oracle_u": float(np.mean([u for _, u in oracle])), "changes": changes, "found": found,
            "placebo_tests": len(placebo_tests), "placebo_adopted": len(placebo), "used": dict(loop.used),
            "hypotheses": loop.elond.t, "shares": dict(loop.shares), "secs": time.time() - t0,
            "trees": [(s.sid, depth(s.tree), s.tree) for s in loop.program], "drift": drift_out,
            "recertified": recertified}


def summarize(results):
    out = []
    for planted in (True, False, "drift"):
        rs = [r for r in results if r["planted"] == planted]
        if not rs:
            continue
        title = {True: "planted conflicts", False: "null worlds (no conflicts)", "drift": "drift halfway"}[planted]
        out.append(f"\n==== {title}: {len(rs)} worlds ====")
        days = [0, 4000, 8000, 12000, 16000, 20000, 24000, 28000]
        for name, k in (("success P(V=1)", 1), ("utility E[V*F]", 2)):
            rows = []
            for r in rs:
                m = {t[0]: t[k] for t in r["traj"]}
                rows.append([min(m.items(), key=lambda kv: abs(kv[0] - d))[1] for d in days])
            arr = np.array(rows)
            line = "  ".join(f"{d // 1000:>2d}k {arr[:, i].mean():.3f}" for i, d in enumerate(days))
            o = np.mean([r["oracle_s" if k == 1 else "oracle_u"] for r in rs])
            out.append(f"{name:16s} {line}   oracle {o:.3f}")
        adopted = [c for r in rs for c in r["changes"] if c["kind"] in ("site", "split")]
        false = [c for c in adopted if c["gain"] <= 0]
        fdp = [sum(c["gain"] <= 0 for c in r["changes"] if c["kind"] in ("site", "split")) /
               max(1, sum(c["kind"] in ("site", "split") for c in r["changes"])) for r in rs]
        out.append(f"adopted changes {len(adopted)} ({sum(c['kind'] == 'site' for c in adopted)} sites, "
                   f"{sum(c['kind'] == 'split' for c in adopted)} tree refinements); not helping (true gain <= 0) {len(false)}; "
                   f"false-discovery proportion per world mean {np.mean(fdp):.3f}, max {max(fdp):.3f}")
        for kind in ("rollback", "suspend"):
            undo = [c for r in rs for c in r["changes"] if c["kind"] == kind]
            out.append(f"{kind}s {len(undo)}: undoing something that had stopped helping (true gain of the undo >= 0) "
                       f"{sum(c['gain'] >= 0 for c in undo)}")
        recert = sum(r.get("recertified", 0) for r in rs)
        if recert:
            out.append(f"rules re-certified after the change {recert}")
        out.append(f"placebo tests {sum(r['placebo_tests'] for r in rs)}, placebo adopted {sum(r['placebo_adopted'] for r in rs)}")
        out.append(f"hypotheses per world {np.mean([r['hypotheses'] for r in rs]):.1f}; renders by task "
                   + ", ".join(f"{k} {np.mean([r['used'].get(k, 0) for r in rs]):.0f}" for k in Loop.SHARES))
        if planted is True:
            by = collections.defaultdict(list)
            for r in rs:
                for f in r["found"]:
                    by[f["shape"]].append(f)
            for shape, fs in by.items():
                ad = [f for f in fs if f["adopted"]]
                deps = collections.Counter(f["depth"] for f in ad)
                out.append(f"   {shape:9s} planted {len(fs):3d}, in the program at the end {len(ad):3d}"
                           + (f", tree uses the true context {sum(f['context'] for f in ad)} (some of it {sum(f['some context'] for f in ad)})"
                              if shape != "flat" else "")
                           + f", depths {dict(sorted(deps.items()))}")
    return "\n".join(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--worlds", type=int, default=10)
    ap.add_argument("--null-worlds", type=int, default=6)
    ap.add_argument("--budget", type=int, default=28000)
    ap.add_argument("--drift-worlds", type=int, default=0)
    ap.add_argument("--out", default="")
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    results = []
    for k in range(args.worlds):
        results.append(run(100 + k, True, args.budget))
        r = results[-1]
        print(f"world {r['seed']}: {r['traj'][0][1]:.3f} -> {r['traj'][-1][1]:.3f} success (oracle {r['oracle_s']:.3f}), "
              f"{sum(c['kind'] in ('site', 'split') for c in r['changes'])} changes, "
              f"{sum(c['kind'] in ('site', 'split') and c['gain'] <= 0 for c in r['changes'])} not helping, {r['secs']:.0f}s", flush=True)
    for k in range(args.null_worlds):
        results.append(run(500 + k, False, args.budget))
        r = results[-1]
        print(f"null world {r['seed']}: {r['traj'][0][1]:.3f} -> {r['traj'][-1][1]:.3f}, "
              f"{sum(c['kind'] in ('site', 'split') for c in r['changes'])} changes, {r['secs']:.0f}s", flush=True)
    for k in range(args.drift_worlds):
        r = run(700 + k, True, args.budget, drifting=True)
        print(f"drift world {r['seed']}: {r['traj'][0][1]:.3f} -> {r['traj'][-1][1]:.3f} (oracle after the change "
              f"{r['oracle_s']:.3f}); {r['drift']}", flush=True)
        r["planted"] = "drift"
        results.append(r)
    text = summarize(results)
    print(text)
    if args.out:
        import json
        json.dump(results, open(args.out, "w", encoding="utf-8"), default=str)


if __name__ == "__main__":
    main()
