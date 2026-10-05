"""Decision core of the self-improving prompt loop.

The loop keeps a rule program — an ordered list of sites, each a pair of tags that conflict and a
policy tree that decides, from the rest of the prompt, what to do about them — and improves it
for as long as it runs, without anyone sorting pictures. This module is everything that decides:
what to render next, when a change is proven, when one is undone. It renders nothing itself; a
world does that (ComfyUI and the tagger for real, or `autoloop_sim.SimWorld`, which knows the
truth and so can check the guarantees below).

What makes it safe to leave running:

- Fresh evidence only. A change is proposed from renders already seen and adopted only on
  renders made after it was proposed.
- Anytime-valid tests. Each change is tested by betting (an e-process): under "no improvement"
  the evidence is a nonnegative supermartingale, so it can be read after every block and the test
  stopped at will without inflating the error (Ville's inequality).
- An error budget over an open-ended stream. e-LOND (online FDR with e-values) sets each test's
  bar so that the expected share of adopted changes that do not help stays at most q, however
  many are tested and however they depend on each other.
- Undo. An adopted change keeps being compared with what it replaced, on maintenance renders; one
  that proves worse is rolled back.
- Placebos. Changes known to do nothing are tested beside the real ones at the bar a real one
  would face; a placebo adopted is an alarm, not a rule.

The utility of one picture is U = V * F. V is 1 when the judge sees one girl in one picture; F is
1 - (requested tags the program dropped + requested tags the tagger can see but did not) / requested
tags. A drop is paid for in F, so the loop resolves a conflict only where the picture gains more
than the tag was worth, and never deletes content for nothing.

A conflict is two tags that fail together more than each fails alone. A tag that is merely hard to
draw is not one (the user keeps `standing` though it fails often), so a site is adopted only when
its blocks also show the interaction: V(both) - V(without a) - V(without b) + V(without either) < 0,
with its own e-process. Only a site test can bring in a drop; a refinement may withdraw a drop,
swap which tag goes, or use a cue instead, but never turn "keep" into a drop.
"""
import collections
import math
import random

import numpy as np

KEEP = ("keep",)


def perform(tags, action):
    """One action on a tag list: keep it, drop a tag, or write a cue at the end."""
    if action[0] == "drop":
        gone = set(action[1:])
        return [t for t in tags if t not in gone]
    if action[0] == "insert" and action[1] not in tags:
        return tags + [action[1]]
    return tags


# --------------------------------------------------------------------------------------- evidence

class EProcess:
    """Test by betting of H0: E[d | past] <= delta, for d in [-1, 1] (Waudby-Smith & Ramdas 2023).

    Wealth K = prod(1 + lam_i (d_i - delta)). Each bet lam_i is set from earlier blocks only
    (aGRAPA) and kept under 0.9 / (1 + delta), so no factor reaches zero. Under H0 the wealth is a
    nonnegative supermartingale: P(K ever reaches 1/alpha) <= alpha."""

    def __init__(self, delta=0.0):
        self.delta = delta
        self.log_k = 0.0
        self.n = 0
        self.s = 0.0
        self.s2 = 0.0

    def bet(self):
        m = self.s / (self.n + 1)
        var = max((self.s2 + 0.25) / (self.n + 1) - m * m, 1e-4)
        return min(max(m / (var + m * m), 0.0), 0.9 / (1.0 + self.delta))

    def update(self, d):
        y = d - self.delta
        self.log_k += math.log1p(self.bet() * y)
        self.n += 1
        self.s += y
        self.s2 += y * y

    def upper(self, z=2.0):
        """A loose upper bound on the mean of d. Only ever used to give up, never to adopt."""
        if self.n < 2:
            return 1.0
        m = self.s / self.n
        sd = math.sqrt(max(self.s2 / self.n - m * m, 1e-6))
        return m + self.delta + z * sd / math.sqrt(self.n)


class ELond:
    """Online FDR with e-values (Xu & Ramdas 2024). Hypothesis t is rejected once its e-value
    reaches 1/alpha_t, alpha_t = q gamma_t (rejections so far + 1), the gammas summing to 1. Valid
    under any dependence. alpha_t is fixed when the test starts, counting only rejections already
    made, which can only lower it."""

    def __init__(self, q=0.10, horizon=100):
        self.q, self.horizon = q, horizon
        self.t = 0
        self.rejections = 0

    def gamma(self, t):
        if t <= self.horizon:
            return 0.9 / self.horizon
        k = t - self.horizon
        return 0.1 * 6 / (math.pi ** 2 * k * k)

    def peek(self):
        return self.q * self.gamma(self.t + 1) * (self.rejections + 1)

    def register(self):
        alpha = self.peek()
        self.t += 1
        return self.t, alpha


# ------------------------------------------------------------------------------------------ trees
# A policy tree is ("leaf", action) or ("split", feature, tree_if_absent, tree_if_present). A
# feature is a tag of the prompt as the site sees it.

def act(tree, feats):
    while tree[0] == "split":
        tree = tree[3] if tree[1] in feats else tree[2]
    return tree[1]


def depth(tree):
    return 0 if tree[0] == "leaf" else 1 + max(depth(tree[2]), depth(tree[3]))


def features(tree):
    return set() if tree[0] == "leaf" else {tree[1]} | features(tree[2]) | features(tree[3])


def leaves(tree, path=()):
    if tree[0] == "leaf":
        yield path, tree[1]
        return
    yield from leaves(tree[2], path + ((tree[1], False),))
    yield from leaves(tree[3], path + ((tree[1], True),))


def matches(feats, path):
    return all((f in feats) == present for f, present in path)


def graft(tree, path, sub):
    if not path:
        return sub
    (f, present), rest = path[0], path[1:]
    if present:
        return ("split", f, tree[2], graft(tree[3], rest, sub))
    return ("split", f, graft(tree[2], rest, sub), tree[3])


def show(tree, name=str, indent=""):
    if tree[0] == "leaf":
        a = tree[1]
        return indent + ("keep" if a == KEEP else f"{a[0]} {name(a[1])}")
    return (f"{indent}if {name(tree[1])}:\n{show(tree[3], name, indent + '  ')}\n"
            f"{indent}else:\n{show(tree[2], name, indent + '  ')}")


# ------------------------------------------------------------------------------ sites, hypotheses

class Site:
    """Two tags that conflict, what may be done about them, and the tree that decides."""

    def __init__(self, sid, a, b, cues, contexts=(), placebo=False):
        self.sid, self.a, self.b = sid, a, b
        self.actions = [KEEP, ("drop", a), ("drop", b)] + [("insert", c) for c in cues]
        # What the first test weighs against keeping both: each action everywhere, and each drop
        # only beside a context the scan pointed at (a depth-1 tree from the start).
        self.policies = [("leaf", x) for x in self.actions[1:]] + [
            ("split", c, ("leaf", KEEP), ("leaf", ("drop", x))) for c in contexts for x in (a, b)]
        self.history = [("leaf", KEEP)]
        self.status = "proposed"
        self.pool = []                # blocks with every action rendered: (feats, {action: U})
        self.harms = []               # [EProcess, alpha]: the latest few harm checks, see start_harm
        self.harm_count = 0
        self.harm_at = 0
        self.searched_at = 0
        self.adopted_at = None
        self.placebo = placebo
        self.epoch = 0

    @property
    def tree(self):
        return self.history[-1]

    @property
    def parent(self):
        return self.history[-2] if len(self.history) > 1 else None

    def fires(self, tags):
        return self.a in tags and self.b in tags


class Hypothesis:
    def __init__(self, kind, site, index, alpha, delta, born, challenger=None, placebo=False):
        self.kind, self.site, self.index, self.alpha = kind, site, index, alpha
        self.eproc = EProcess(delta)
        self.born = born
        self.challenger = challenger
        self.base = site.tree
        self.placebo = placebo
        self.blocks = 0
        self.renders = 0
        self.gain = collections.Counter()     # site tests: sum of U(a) - U(keep) per action
        self.gain2 = collections.Counter()
        self.inter = EProcess(0.0)            # site tests: is it a conflict, not just a hard tag?
        self.inter_shown = False
        self.inter_sum = 0.0
        self.status = "running"


# ------------------------------------------------------------------------------------------- loop

class Loop:
    """The loop. `tick()` spends a few renders on whatever is most behind its share."""

    SHARES = {"monitor": 0.15, "confirm": 0.35, "split": 0.15, "maintain": 0.15, "explore": 0.20}

    def __init__(self, world, cues=(), inert=(), q=0.10, horizon=100, alpha_harm=0.005, delta_split=0.01,
                 max_depth=4, min_leaf=16, scan_every=1000, max_running=4, seed=0, on_change=None):
        self.world = world
        self.cues = list(cues)
        self.inert = list(inert)
        self.rng = random.Random(seed)
        self.elond = ELond(q, horizon)
        self.alpha_harm = alpha_harm
        self.delta_split = delta_split
        self.max_depth = max_depth
        self.min_leaf = min_leaf
        self.scan_every = scan_every
        self.max_running = max_running
        self.on_change = on_change or (lambda **kw: None)
        self.shares = dict(self.SHARES)
        self.program = []
        self.sites = {}
        self.running = []
        self.queue = []
        self.records = collections.deque(maxlen=12000)
        self.renders = 0
        self.used = collections.Counter()
        self.spent = collections.Counter()     # renders by hypothesis kind, for the share tuning
        self.won = collections.Counter()
        self.closed = collections.Counter()
        self.last_scan = 0
        self.last_tune = 0
        self.proposals = 0
        self.ledger = []
        self.maint_turn = 0
        self.task = "monitor"
        self.candidates = []                   # suspect pairs the explorer goes back to
        self.targeted = collections.Counter()
        self.epoch = 0
        self.fingerprint = None
        self.last_canary = 0

    # ---------------------------------------------------------------------------- the program

    def walk(self, intent, at=None, action=None, extra=None):
        """Run the program over a prompt. At site `at`, take `action` instead of its tree and report
        the tags it saw (None if it did not fire). `extra` is a site on trial, run after the program."""
        tags = list(intent)
        seen = None
        for s in self.program + ([extra] if extra is not None else []):
            if s.fires(tags):
                feats = frozenset(tags)
                if s is at:
                    seen = feats
                    tags = perform(tags, action)
                else:
                    tags = perform(tags, act(s.tree, feats))
        return tags, seen

    def population(self, site):
        kind = "production" if self.rng.random() < 0.5 else "tempered"
        return self.world.generate(kind, force=(site.a, site.b))

    def render(self, final, intent, seed):
        self.renders += 1
        self.used[self.task] += 1
        return self.world.render(final, intent, seed)

    def block(self, site, actions_for, region=None, trial=False, tries=300):
        """One prompt at `site`, rendered under each action on the same seed."""
        extra = site if trial else None
        for _ in range(tries):
            intent = self.population(site)
            _, feats = self.walk(intent, at=site, action=KEEP, extra=extra)
            if feats is None or (region is not None and not region(feats)):
                continue
            seed = self.rng.getrandbits(48)
            out, valid = {}, {}
            for a in actions_for(feats):
                if a not in out:
                    final, _ = self.walk(intent, at=site, action=a, extra=extra)
                    valid[a], out[a] = self.render(final, intent, seed)
            return feats, out, valid
        return None

    def log(self, event, **kw):
        self.ledger.append({"at": self.renders, "event": event, **kw})

    # ---------------------------------------------------------------------------------- tasks

    def due(self, site):
        """A site wants maintenance until it has 60 blocks, then one block per 100 renders: enough
        to keep checking it and to grow its tree, without letting a quiet site eat the budget."""
        return site.pool is not None and len(site.pool) < 60 + (self.renders - site.adopted_at) / 100

    def tick(self):
        """Confirming, refining, maintaining and monitoring each take up to their share when they
        have work; whatever they leave goes to exploration, which always has some."""
        if self.renders - self.last_canary >= 500:
            self.last_canary = self.renders
            self.check_canary()
        avail = ["monitor"]
        if any(h.kind in ("site", "recert") for h in self.running):
            avail.append("confirm")
        if any(h.kind == "split" for h in self.running):
            avail.append("split")
        if any(self.due(s) for s in self.program):
            avail.append("maintain")
        total = self.renders + 1
        behind = [k for k in avail if self.shares[k] * total - self.used[k] > 0]
        self.task = max(behind, key=lambda k: self.shares[k] * total - self.used[k]) if behind else "explore"
        getattr(self, "do_" + self.task)()
        if self.renders - self.last_scan >= self.scan_every and len(self.records) >= 1000:
            self.last_scan = self.renders
            self.discover()
        if self.renders - self.last_tune >= 4000:
            self.last_tune = self.renders
            self.tune()

    def do_monitor(self, kind="production", force=(), source="free"):
        intent = self.world.generate(kind, force=force)
        final, _ = self.walk(intent)
        v, _ = self.render(final, intent, self.rng.getrandbits(48))
        self.records.append((tuple(final), 1 - v, source))

    def do_explore(self):
        """Half the exploration draws freely from the flattened library, where new combinations and
        new suspects come from; half goes back to the suspects, forcing a pair into a production
        prompt, so a real conflict gathers evidence in days instead of months."""
        if self.candidates and self.rng.random() < 0.5:
            # the strongest suspects first: the ten best of the last scan, the least visited of them
            pair = min(self.candidates[:10], key=lambda p: self.targeted[p])
            self.targeted[pair] += 1
            return self.do_monitor("production", force=pair, source="targeted")
        self.do_monitor("tempered")

    def pick(self, kind):
        return min((h for h in self.running if h.kind == kind), key=lambda h: h.blocks)

    def do_confirm(self):
        """One block for a site on trial (is any policy better than keeping both tags?) or for an
        adopted site being re-certified after the world changed (is its tree still better?)."""
        recert = [h for h in self.running if h.kind == "recert"]
        h = min(recert or [h for h in self.running if h.kind == "site"], key=lambda h: h.blocks)
        site = h.site
        trial = h.kind == "site"
        policies = site.policies if trial else [site.tree]
        both = ("drop", site.a, site.b)
        before = self.renders
        got = self.block(site, lambda f: site.actions + [both], trial=trial)
        h.renders += self.renders - before
        self.spent[h.kind] += self.renders - before
        if got is None:
            return self.close(h, "unreachable") if trial else self.suspend(site, h)
        feats, U, V = got
        # the pair's interaction on V, halved into [-1, 1]: positive when they fail together more
        # than apart (H0: no conflict, E <= 0)
        inter = -(V[KEEP] - V[("drop", site.a)] - V[("drop", site.b)] + V[both]) / 2
        h.inter.update(inter)
        h.inter_sum += inter
        if h.inter.log_k >= math.log(1 / h.alpha):
            h.inter_shown = True
        options = range(len(policies))
        gain = [U[act(policies[k], feats)] - U[KEEP] for k in options]
        # the bet goes on the policy that has done best so far: chosen before this block is seen
        best = max(options, key=lambda k: h.gain[k])
        h.eproc.update(gain[best])
        for k in options:
            h.gain[k] += gain[k]
            h.gain2[k] += gain[k] ** 2
        h.blocks += 1
        site.pool.append((feats, U))
        if h.eproc.log_k >= math.log(1 / h.alpha) and h.inter_shown:
            if trial:
                return self.adopt_site(h, policies[max(options, key=lambda k: h.gain[k])])
            self.elond.rejections += 1
            self.log("recertified", site=site.sid, blocks=h.blocks)
            return self.close(h, "adopted")
        # Give up when nothing is gaining: after 60 blocks with the wealth no higher than it started
        # and no policy ahead by 0.03, or at 400 blocks. Giving up never adopts anything, so it may
        # be as quick as it likes; it costs only power on small effects.
        means = [h.gain[k] / h.blocks for k in options]
        no_gain = h.blocks >= 60 and h.eproc.log_k < 1.0 and max(means) < 0.03
        no_conflict = h.blocks >= 100 and not h.inter_shown and h.inter.log_k < 1.0 and h.inter_sum / h.blocks < 0.02
        if no_gain or no_conflict or h.blocks >= 400:
            if trial:
                self.close(h, "no gain")
            else:
                self.suspend(site, h)

    def do_split(self):
        h = self.pick("split")
        site = h.site
        if site.tree != h.base or site not in self.program:
            return self.close(h, "stale")
        cur, new = site.tree, h.challenger
        before = self.renders
        got = self.block(site, lambda f: [act(cur, f), act(new, f)], region=lambda f: act(cur, f) != act(new, f))
        h.renders += self.renders - before
        self.spent["split"] += self.renders - before
        if got is None:
            return self.close(h, "unreachable")
        feats, U, _ = got
        h.eproc.update(U[act(new, feats)] - U[act(cur, feats)])
        h.blocks += 1
        if h.eproc.log_k >= math.log(1 / h.alpha):
            old = site.tree
            if h.placebo:
                self.alarm(h)
            else:
                site.history.append(new)
                self.start_harm(site, fresh=True)
                self.elond.rejections += 1
                self.on_change(kind="split", site=site, old=old, new=new, loop=self)
            return self.close(h, "adopted")
        if (h.blocks >= 30 and h.eproc.upper() < self.delta_split) or h.blocks >= 400:
            self.close(h, "no gain")

    def do_maintain(self):
        site = min((s for s in self.program if self.due(s)), key=lambda s: len(s.pool))
        got = self.block(site, lambda f: site.actions)
        if got is None:
            site.pool = None         # cannot be reached any more; maintenance gives up on it
            return
        feats, U, _ = got
        site.pool.append((feats, U))
        if site.parent is not None:
            # H0: the current tree is no worse than what it replaced
            d = U[act(site.parent, feats)] - U[act(site.tree, feats)]
            for e, _ in site.harms:
                e.update(d)
            if any(e.log_k >= math.log(1 / alpha) for e, alpha in site.harms):
                return self.rollback(site)
            if len(site.pool) - site.harm_at >= 40:
                self.start_harm(site)
        if (len(site.pool) - site.searched_at >= 40 and depth(site.tree) < self.max_depth
                and not any(h.site is site and h.kind == "split" for h in self.running)
                and not any(q["site"] is site and q["kind"] == "split" for q in self.queue)):
            site.searched_at = len(site.pool)
            self.search_split(site)

    # ------------------------------------------------------------------------- adopting, undoing

    def adopt_site(self, h, policy):
        site = h.site
        if h.placebo:
            self.alarm(h)
            return self.close(h, "adopted")
        site.history.append(policy)
        site.status = "adopted"
        site.adopted_at = self.renders
        self.start_harm(site, fresh=True)
        self.program.append(site)
        self.elond.rejections += 1
        self.close(h, "adopted")
        self.on_change(kind="site", site=site, old=site.parent, new=site.tree, loop=self)

    def start_harm(self, site, fresh=False):
        """A new check that the site's tree is no worse than its parent, on blocks from now on. A
        change can turn a good rule bad long after it was adopted, and a check that has been betting
        on "no harm" all along would be slow to notice; so a fresh one starts every 40 blocks, the
        k-th at alpha_harm * 6 / (pi^2 k^2). Those sum to alpha_harm, so the chance of ever rolling
        back a version that is not worse stays under alpha_harm."""
        if fresh:
            site.harms, site.harm_count = [], 0
        site.harm_count += 1
        alpha = self.alpha_harm * 6 / (math.pi ** 2 * site.harm_count ** 2)
        site.harms = (site.harms + [[EProcess(0.0), alpha]])[-3:]
        site.harm_at = len(site.pool) if site.pool is not None else 0

    def rollback(self, site):
        old = site.history.pop()
        self.log("rollback", site=site.sid, tree=old)
        if len(site.history) == 1:
            site.status = "rolled back"
            self.program.remove(site)
            site.harms = []
        else:
            self.start_harm(site, fresh=True)
        self.on_change(kind="rollback", site=site, old=old, new=site.tree, loop=self)

    def suspend(self, site, h=None):
        """An adopted site that could not prove itself again after the world changed leaves the
        program. Discovery may propose it afresh if it is still a conflict."""
        old = site.tree
        if site in self.program:
            self.program.remove(site)
        site.history.append(("leaf", KEEP))
        site.status = "suspended"
        site.harms = []
        self.log("suspended", site=site.sid, tree=old)
        if h is not None:
            self.close(h, "suspended")
        self.on_change(kind="suspend", site=site, old=old, new=site.tree, loop=self)

    def check_canary(self):
        """Re-render a fixed prompt on a fixed seed. Renders are deterministic, so any difference
        means the model, ComfyUI or the drivers changed under the loop."""
        self.renders += 1
        self.used["canary"] += 1
        fp = self.world.fingerprint()
        if self.fingerprint is not None and fp != self.fingerprint:
            self.new_epoch()
        self.fingerprint = fp

    def new_epoch(self):
        """The world changed. What was learned about the old one is set aside: discovery starts from
        empty records, open tests close, and every adopted rule must prove itself again on new
        renders (it stays in force meanwhile) or leave the program."""
        self.epoch += 1
        self.log("epoch", epoch=self.epoch)
        self.records.clear()
        self.candidates, self.queue = [], []
        self.targeted.clear()
        for h in list(self.running):
            self.close(h, "epoch")
        for site in list(self.program):
            site.pool = []
            site.searched_at = 0
            site.adopted_at = self.renders
            site.epoch = self.epoch
            self.start_harm(site, fresh=True)
            self.propose("recert", site, score=1e9)

    def alarm(self, h):
        """A placebo crossed its bar. The real loop pauses promotions and writes an audit; here it
        is counted."""
        self.log("placebo adopted", kind=h.kind, site=h.site.sid, blocks=h.blocks)

    # ---------------------------------------------------------------------------- hypotheses

    def close(self, h, why):
        h.status = why
        self.running.remove(h)
        if not h.placebo:
            self.closed[h.kind] += 1
            self.won[h.kind] += why == "adopted"
        if h.kind == "site" and why != "adopted":
            h.site.status = "rejected"
        self.log("closed", kind=h.kind, site=h.site.sid, why=why, blocks=h.blocks, placebo=h.placebo)
        self.fill()

    def fill(self):
        """Start queued proposals while there is room. The bar is set at the start, not in the queue."""
        self.queue.sort(key=lambda p: -p["score"])
        while self.queue:
            kinds = collections.Counter(h.kind for h in self.running)
            p = next((p for p in self.queue if kinds[p["kind"]] < self.max_running), None)
            if p is None:
                return
            self.queue.remove(p)
            site = p["site"]
            if p["kind"] == "split" and (site.tree != p["base"] or site not in self.program):
                continue
            if p["placebo"]:
                index, alpha = None, self.elond.peek()
            else:
                index, alpha = self.elond.register()
            delta = self.delta_split if p["kind"] == "split" else 0.0
            h = Hypothesis(p["kind"], site, index, alpha, delta, self.renders, p.get("challenger"), p["placebo"])
            self.running.append(h)
            self.log("started", kind=p["kind"], site=site.sid, alpha=alpha, placebo=p["placebo"])

    def propose(self, kind, site, score, challenger=None, placebo=False):
        self.queue.append({"kind": kind, "site": site, "score": score, "challenger": challenger,
                           "base": site.tree, "placebo": placebo})
        self.fill()

    def propose_site(self, a, b, score, contexts=(), placebo=False):
        key = ("placebo", a, b) if placebo else (min(a, b), max(a, b))
        if not placebo and not self.open_pair(*key):
            return
        if placebo and key in self.sites:
            return
        site = Site(len(self.sites), a, b, self.cues, contexts, placebo)
        site.epoch = self.epoch
        self.sites[key] = site
        self.propose("site", site, score, placebo=placebo)
        if not placebo:
            self.proposals += 1
            if self.proposals % 8 == 0 and len(self.inert) >= 2:
                x, y = self.rng.sample(self.inert, 2)
                self.propose_site(x, y, score, placebo=True)

    # ------------------------------------------------------------------------------- discovery

    def discover(self):
        """Pairs that fail more together than their own effects say.

        One logistic fit on every render kept: each tag's own effect, the pairs already known, and a
        term of its own for every current suspect, the pairs the explorer has been forcing in. With
        their own terms the forced pairs cannot inflate their tags' effects, and the tags' effects
        are learned from every render, so a hard but rare tag is not under-predicted and does not
        make every pair it is in look guilty. Then:

        - a suspect is judged by its own term (Wald, one-sided);
        - any other pair by its failures against what the fit expects (Poisson tail).

        Chosen one at a time, refitting after each, so a frequent tag that merely sits beside a real
        conflict is explained away instead of proposed with it. Only for ranking proposals: nothing
        is adopted on this data. Renders made under an older program that the current one would now
        change are left out, since they show conflicts already settled."""
        from scipy.stats import norm, poisson
        recs = [r for r in self.records if not any(s.fires(r[0]) for s in self.program)]
        width = self.world.width
        X = np.zeros((len(recs), width), np.float32)
        for i, (tags, _, _) in enumerate(recs):
            X[i, list(tags)] = 1
        y = np.array([f for _, f, _ in recs], float)
        if len(recs) < 500 or y.sum() < 20 or y.sum() > len(y) - 20:
            return
        known = [(s.a, s.b) for s in self.sites.values() if not s.placebo and s.epoch == self.epoch]
        suspects = [q for q in self.candidates if self.open_pair(*q) and q not in known]
        count = X.T @ X
        obs = (X * y[:, None]).T @ X
        iu = np.triu_indices(width, 1)
        o, c = obs[iu], count[iu]
        made = 0
        while True:
            p, z_sus, own = self.fit_expected(X, y, known, suspects)
            e = ((X * p[:, None]).T @ X)[iu]
            ok = (c >= 12) & (o - e >= 4)
            pval = np.where(ok, poisson.sf(o - 1, np.maximum(e, 1e-9)), 1.0)
            # one list: suspects by their own term, the rest by their residual failures
            ranked = [(float(norm.sf(z)), q, None) for q, z in zip(suspects, z_sus)]
            for k in np.argsort(pval)[:400]:
                if pval[k] > 0.05:
                    break
                q = (int(iu[0][k]), int(iu[1][k]))
                if q not in suspects:
                    ranked.append((float(pval[k]), q, float(o[k] - e[k])))
            ranked.sort(key=lambda r: r[0])
            pick, keep = None, []
            for pv, (qa, qb), excess in ranked:
                if pv > 0.05 or len(keep) >= 40:
                    break
                if qa in self.cues or qb in self.cues or not self.open_pair(qa, qb):
                    continue
                # the context scan needs the pair's own failures visible: take its own term out
                ctx, p_ctx = self.context_of(X, y, own(qa, qb) if (qa, qb) in suspects else p, qa, qb)
                if pick is None and made < 3 and (pv <= 1e-5 or p_ctx <= 1e-4):
                    pick = (qa, qb, excess if excess is not None else -math.log(max(pv, 1e-300)),
                            [ctx] if p_ctx <= 1e-3 else [])
                else:
                    keep.append((qa, qb))
            if pick is None:
                break
            qa, qb, score, contexts = pick
            self.propose_site(qa, qb, score=score, contexts=contexts)
            known.append((qa, qb))
            if (qa, qb) in suspects:
                suspects.remove((qa, qb))
            made += 1
        self.candidates = keep
        self.log("scan", records=len(recs), proposed=made, suspects=len(keep))

    def open_pair(self, a, b):
        """Whether a pair may be proposed: never tried, or tried and set aside in an earlier world."""
        old = self.sites.get((a, b))
        return old is None or (old.status in ("rejected", "suspended", "rolled back") and old.epoch < self.epoch)

    @staticmethod
    def fit_expected(X, y, known, suspects):
        """Each render's failure chance from its tags' own effects, the known pairs and the suspects'
        own terms; each suspect's term as a z (its variance from the curvature of the penalised
        fit); and, for the context scan, the chances with one suspect's own term taken out."""
        from sklearn.linear_model import LogisticRegression
        pairs = known + suspects
        Z = np.hstack([X] + [X[:, [a]] * X[:, [b]] for a, b in pairs]) if pairs else X
        C = 1.0
        m = LogisticRegression(C=C, max_iter=1000).fit(Z, y)
        coef = m.coef_[0]
        logit = Z @ coef + m.intercept_[0]
        p = 1 / (1 + np.exp(-logit))
        col = {q: X.shape[1] + len(known) + j for j, q in enumerate(suspects)}

        def own(a, b):
            k = col[(a, b)]
            return 1 / (1 + np.exp(-(logit - Z[:, k] * coef[k])))
        if not suspects:
            return p, [], own
        w = p * (1 - p)
        cov = np.linalg.inv((Z * w[:, None]).T @ Z + np.eye(Z.shape[1]) / C)
        z = [coef[col[q]] / math.sqrt(max(cov[col[q], col[q]], 1e-12)) for q in suspects]
        return p, z, own

    def context_of(self, X, y, p, a, b):
        """Where a suspect pair's excess failures concentrate: the tag beside which they fail most
        against expectation, with its Poisson tail multiplied by the number of tags tried."""
        from scipy.stats import poisson
        both = (X[:, a] > 0) & (X[:, b] > 0)
        n = int(both.sum())
        if n < 16:
            return None, 1.0
        Xb = X[both]
        o, e, c = Xb.T @ y[both], Xb.T @ p[both], Xb.sum(0)
        ok = (c >= 8) & (c <= n - 4) & (o - e >= 4)
        ok[[a, b] + [t for t in self.cues if t < len(ok)]] = False
        if not ok.any():
            return None, 1.0
        pv = np.where(ok, poisson.sf(o - 1, np.maximum(e, 1e-9)), 1.0)
        k = int(pv.argmin())
        return k, float(pv[k] * ok.sum())

    def refinement(self, site, blocks, placebo, min_leaf):
        """The best change to a site's tree on these blocks: a leaf's action, or a leaf split on a
        tag of the prompt, each child taking its best action."""
        acts = site.actions
        U = np.array([[u[a] for a in acts] for _, u in blocks])
        feats = [f for f, _ in blocks]
        counts = collections.Counter(t for f in feats for t in f)
        universe = [t for t, c in counts.items()
                    if min_leaf <= c <= len(blocks) - min_leaf and t not in (site.a, site.b)]
        if placebo:
            universe = [t for t in universe if t in self.inert]
            universe = [self.rng.choice(universe)] if universe else []
        best = None
        for path, action in leaves(site.tree):
            if len(path) >= self.max_depth:
                continue
            rows = [i for i, f in enumerate(feats) if matches(f, path)]
            if len(rows) < 2 * min_leaf:
                continue
            sub = U[rows]
            cur = acts.index(action)
            base = sub[:, cur].sum()
            # where the tree keeps both tags, a refinement may add a cue but not a drop: a drop needs
            # a conflict, and only a site test shows one
            allowed = np.array([not (action == KEEP and a[0] == "drop") for a in acts])
            sub = np.where(allowed, sub, -1e9)
            options = []
            tot = sub.sum(0)
            if int(tot.argmax()) != cur:
                options.append((tot.max() - base, None, int(tot.argmax()), int(tot.argmax())))
            if universe:
                M = np.array([[t in feats[i] for t in universe] for i in rows])
                for j, t in enumerate(universe):
                    has = M[:, j]
                    n1 = int(has.sum())
                    if n1 < min_leaf or len(rows) - n1 < min_leaf:
                        continue
                    s1, s0 = sub[has].sum(0), sub[~has].sum(0)
                    a1, a0 = int(s1.argmax()), int(s0.argmax())
                    if a1 != a0:
                        options.append((s1[a1] + s0[a0] - base, t, a0, a1))
            for o in options:
                if best is None or o[0] > best[0]:
                    best = (*o, path)
        if best is None:
            return None
        gain, t, a0, a1, path = best
        sub = ("leaf", acts[a0]) if t is None else ("split", t, ("leaf", acts[a0]), ("leaf", acts[a1]))
        return graft(site.tree, path, sub), gain

    def search_split(self, site, placebo=False):
        """Propose a refinement of a site's tree. Chosen on half of its maintenance blocks and checked
        on the other half, so most chance patterns die here, at no cost in renders; what survives is
        still only a proposal, tested on fresh blocks before it counts."""
        pool = site.pool
        if len(pool) < 4 * self.min_leaf:
            return
        order = list(range(len(pool)))
        self.rng.shuffle(order)
        half = len(order) // 2
        found = self.refinement(site, [pool[i] for i in order[:half]], placebo, max(8, self.min_leaf // 2))
        if found is None:
            return
        challenger, gain = found
        d = [u[act(challenger, f)] - u[act(site.tree, f)] for f, u in (pool[i] for i in order[half:])
             if act(challenger, f) != act(site.tree, f)]
        if not placebo:
            if len(d) < 8:
                return
            m = float(np.mean(d))
            se = float(np.std(d)) / math.sqrt(len(d)) + 1e-3
            if m - 1.5 * se < self.delta_split:
                return
        elif not d:
            return
        self.propose("split", site, score=float(gain), challenger=challenger, placebo=placebo)
        if not placebo:
            self.proposals += 1

    # ----------------------------------------------------------------------- the loop on itself

    def tune(self):
        """Move budget toward the kind of proposal that has been paying: adoptions per render spent,
        sampled from a Beta posterior, within fixed bounds. How the loop searches may change; what
        counts as proof never does."""
        draws = {}
        for kind in ("site", "split"):
            won, closed = self.won[kind], self.closed[kind]
            per = self.rng.betavariate(1 + won, 1 + closed - won)
            draws[kind] = per * (closed + 1) / (self.spent[kind] + 500)
        pool = self.shares["confirm"] + self.shares["split"]
        frac = draws["site"] / (draws["site"] + draws["split"])
        self.shares["confirm"] = min(max(pool * frac, 0.25), pool - 0.10)
        self.shares["split"] = pool - self.shares["confirm"]
        self.log("tune", shares=dict(self.shares))
