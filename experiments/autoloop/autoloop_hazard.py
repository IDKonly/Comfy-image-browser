"""Hazard tests: is a prompt better off without one tag (or with a budget applied), judged by the tagger?

The site tests ask whether two tags fail *together* more than apart and adopt only what proves that
interaction. In 16.9k renders they adopted nothing, while single tags failed far beyond the rest
(`zoom layer` 83% against 12.8%). So, beside them (user, 2026-10-09), the plainer question the user's
own channel already asks:

- a block is one production prompt that has the tag (the tag forced in when the pool has none), drawn
  twice on one seed: as the program leaves it, and without the tag. For a budget (`body budget`: what
  the bodies of the cast can do at once, tools/multicast/body.py) the prompt is one over the budget,
  drawn as it is and cut to it.
- U = (tagger passes) x F, F charging what was dropped, as everywhere in the loop; the bet is on
  d = U(without) - U(with), an e-process at a level from the loop's e-LOND, so these tests share the
  loop's error budget.
- a test that proves itself puts the drop (or the budget) into the program at once. Its blocks go on,
  one in four, and a harm check on them can take it out again. A test with no gain after 60 blocks, or
  any after 300, closes.
- which tags: two named from the review (`zoom layer`; the body budget), then the ones the risk model
  (autoloop_risk.py, refitted every RISK_EVERY renders) blames most, never the user's to lose
  (`standing`, a character's own marks, names).
"""
import collections
import json
import math
import os
import sys

from autoloop_core import KEEP, EProcess, Site

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "multicast"))

MAX_RUNNING = 4
RISK_EVERY = 1500
FIRST = [("zoom layer", "tags", ["zoom layer"])]
# the body budget moved to the user's channel (2026-10-10): the tagger cannot see what it is about
MOVED = {"body budget": "moved to the user's channel"}
PROTECTED = {"standing"}
NO_GAIN_AT, GIVE_UP_AT = 60, 300
HARM_SHARE = 0.25
# Localising (user, 2026-10-10: "a tag that keeps turning up among the failures gets dropped — that is no
# way to find a cause"). Before a tag is tested, the loop's records say whether it fails on its own or
# only beside something: its failure rate is split by each tag family the prompt also has. When some
# families split it hard (z >= PARTNER_Z, PARTNER_MIN renders each side) and without them it fails no more
# than ALONE_RATIO times the overall rate, it is a conflict (`nude`: 4.5% with no garment, 39% with one,
# failing as split pictures, a clothed and a naked panel). A conflict is tested with three arms on one
# prompt and seed — as it is, without the tag, without its partners — and the tag is kept when dropping
# the partners does at least KEEP_CONTENT of what dropping the tag does.
# The repair rules, one test each (user, 2026-10-12: no coin flips, prove each). A block is a production
# prompt the rule would change, drawn as written and as the rule leaves it, on one seed (tools/multicast
# body.RULES). Where the rule seldom fires, a tag that makes it fire is forced in, as a hazard test does.
# They run beside the other tests, not in their MAX_RUNNING.
RULE_TESTS = [("look back", ["from behind"]), ("frame over parts", ["upper body"]), ("undress cue", ["sex"]),
              ("back over front", ["from behind"]), ("occlusion", []), ("floor position", ["missionary", "standing"]),
              ("sleeves", ["tank top", "long sleeves"]), ("comic", ["comic"]), ("low angle gaze", ["from below", "looking up"]),
              ("plausible (tag screening)", [])]
# Against an adopted answer: (rule, forced tags, the adopted test's name or the program site's two tags).
# A block draws the prompt with that answer held back, then compares the adopted answer with the rule.
CHALLENGE_TESTS = [("cropped legs: parts out", ["cropped legs"], "cropped legs"),
                   ("cropped legs: cowboy shot", ["cropped legs"], "cropped legs"),
                   ("cropped torso: reframe", ["cropped torso"], "cropped torso"),
                   ("mouth: first written", ["closed mouth", "parted lips"], ["closed mouth", "parted lips"])]


def all_rules():
    """body.RULES and the plausibility rule (up to two least fitting tags dropped, plausible.py)."""
    from body import CHALLENGERS, RULES
    from plausible import rule_length_cap, rule_plausible
    return dict(RULES, **{"plausible (tag screening)": rule_plausible, "length cap 28": rule_length_cap}, **CHALLENGERS)
RULE = "rule: "
# The plausibility floor in the pair generator (user, 2026-10-12: tags within a believable range of each
# other, TPO). A block is two prompts from the pair generator on one seed, the floor off and on (the floor
# vetoes a tag that fits the chosen ones worse than the library's lines fit their least fitting tag, and
# draws a prompt again until it is within the library's range, tools/multicast/plausible.py). Not paired by
# prompt, so slower to prove; adopted, the loop's pair prompts are made with the floor on.
GEN_TESTS = ["generator: plausible pair (tag screening)", "generator: length-weighted pair templates"]
# which switch of the pair generator each test turns on, and the world's flag that keeps it on once adopted
# The v2 generator (tools/multicast/treegen.py: SFW and NSFW trees, tags of many kinds, combinations the
# library never wrote judged by a learnt guess) against what the loop makes now: for the pair, the pair
# generator as the loop runs it; for one girl, the app's own settings (the production baseline). One seed.
GEN2_TESTS = [("generator v2.2: pair", "pair"), ("generator v2.2: solo vs app settings", "solo")]
GEN_SWITCH = {"generator: plausible pair (tag screening)": ("floor", "pair_floor"),
              "generator: length-weighted pair templates": ("length_weight", "pair_length_weight")}
# the reference changed (user, 2026-10-12: only the tag-screening prompts are trusted), so the tests begun on
# the whole library close and start again under new names
SUPERSEDED = {"rule: plausible": "superseded: reference now tag screening",
              "generator: plausible pair": "superseded: reference now tag screening",
              # cutting to a fixed 28 squeezes every prompt to one length (user, 2026-10-12); the length is
              # now the template's, drawn less often when long (GEN_TESTS)
              "rule: length cap 28": "superseded: length-weighted templates instead",
              # v2 drew cum before the climax and meta tags (`bad anatomy`, `speech bubble`); the user threw out
              # 27% of its sequence pictures against 19% (2026-10-12). v2.1 tests afresh
              "generator v2: pair": "superseded: v2.1", "generator v2: solo vs app settings": "superseded: v2.1",
              # v2.2 (2026-10-12 evening): drawing-error words gone from the library, displacement needs clothes,
              # two garments in a sex scene, the outfit moved by stage, one sleeve length
              "generator v2.1: pair": "superseded: v2.2", "generator v2.1: solo vs app settings": "superseded: v2.2"}
ALONE_RATIO = 1.6
PARTNER_Z = 3.0
PARTNER_MIN = 15
PARTNER_FAMILIES = 3
KEEP_CONTENT = 0.8


class HazardTrack:
    def __init__(self):
        self.tests = {}
        self.sites = {}
        self.fitted_at = -10 ** 9
        self.model = None

    # ------------------------------------------------------------------------------- choosing
    def skip(self, loop):
        from genders import danbooru_dict, dan_name
        from hierarchy import is_identity
        cat, _ = danbooru_dict()
        human = set()
        try:
            from autoloop_human import FAMILIES
            human = {t for _, ts in FAMILIES for t in ts}
        except ImportError:
            pass
        world = loop.world

        def no(t):
            n = dan_name(t)
            return (t in PROTECTED or is_identity(t) or t in human or t in self.tests or t not in world.ids
                    or (n is not None and cat.get(n) in (3, 4)))
        return no

    def localize(self, loop, tag):
        """{"conflict": bool, "alone": rate without the partners, "base": overall rate, "partners": [...]}"""
        run = loop.run_path
        fam = json.load(open(os.path.join(run, "families.json"), encoding="utf-8"))
        of, label = fam["of"], fam["names"]
        rows, base_n, base_f = [], 0, 0
        for line in open(os.path.join(run, "renders.jsonl"), encoding="utf-8"):
            r = json.loads(line)
            if not r.get("fresh") or r["task"] not in ("explore", "monitor"):
                continue
            base_n += 1
            base_f += 1 - r["v"]
            T = [t.strip() for t in r["text"].split(",")]
            if tag in T:
                rows.append(({of[t] for t in T if t in of and t != tag}, 1 - r["v"]))
        base = base_f / max(base_n, 1)
        if len(rows) < 2 * PARTNER_MIN:
            return {"conflict": False, "alone": None, "base": base, "partners": [], "n": len(rows)}
        total_f = sum(f for _, f in rows)
        per = collections.defaultdict(lambda: [0, 0])
        for F, f in rows:
            for x in F:
                per[x][0] += 1
                per[x][1] += f
        found = []
        for x, (n1, k1) in per.items():
            n0 = len(rows) - n1
            if n1 < PARTNER_MIN or n0 < PARTNER_MIN:
                continue
            f1, f0 = k1 / n1, (total_f - k1) / n0
            pool = total_f / len(rows)
            z = (f1 - f0) / math.sqrt(max(pool * (1 - pool) * (1 / n1 + 1 / n0), 1e-12))
            if z >= PARTNER_Z:
                found.append((round(z, 1), x, label.get(str(x), "")[:50], round(f1, 3), n1))
        found.sort(reverse=True)
        found = found[:PARTNER_FAMILIES]
        keys = {x for _, x, *_ in found}
        rest = [f for F, f in rows if not (F & keys)]
        alone = sum(rest) / len(rest) if rest else None
        conflict = bool(found) and alone is not None and len(rest) >= PARTNER_MIN and alone <= ALONE_RATIO * base
        return {"conflict": conflict, "alone": round(alone, 3) if alone is not None else None, "base": round(base, 3),
                "partners": found, "n": len(rows)}

    def partner_names(self, loop, loc, tag):
        from hierarchy import is_identity
        world = loop.world
        fam = json.load(open(os.path.join(loop.run_path, "families.json"), encoding="utf-8"))
        keys = {x for _, x, *_ in loc["partners"]}
        return sorted(t for t, f in fam["of"].items() if f in keys and t != tag and t in world.ids
                      and t not in PROTECTED and not is_identity(t) and t not in ("1girl", "1boy", "solo"))

    def start(self, loop, name, kind, tags, **extra):
        index, alpha = loop.elond.register()
        self.tests[name] = {"name": name, "kind": kind, "tags": tags, "alpha": alpha, "index": index,
                            "eproc": EProcess(0.0), "blocks": 0, "sum": 0.0, "status": "running",
                            "harm": None, "harm_blocks": 0, **extra}
        loop.log("hazard started", name=name, kind=kind, alpha=alpha,
                 **({"partners": len(extra["partner"])} if "partner" in extra else {}))
        return self.tests[name]

    def start_conflict(self, loop, tag, loc, challenges=None):
        partner = self.partner_names(loop, loc, tag)
        if not partner:
            return None
        name = f"{tag} × " + " / ".join(lab.split(",")[0] for _, _, lab, *_ in loc["partners"])
        return self.start(loop, name, "conflict", [tag], partner=partner, gains=[0.0, 0.0],
                          localized=loc, challenges=challenges)

    def review(self, loop):
        """Single-tag tests already running or adopted are localised once: a running one that turns out
        to be a conflict is closed and tested as one; an adopted one gets a conflict test that, if it
        keeps the tag, replaces it."""
        for x in list(self.tests.values()):
            if x["kind"] != "tags" or x.get("reviewed") or x["status"] not in ("running", "adopted"):
                continue
            x["reviewed"] = True
            loc = self.localize(loop, x["tags"][0])
            x["localized"] = loc
            if not loc["conflict"]:
                continue
            if x["status"] == "running":
                x["status"] = "localized: conflict"
                loop.log("hazard closed", name=x["name"], why="localized: a conflict", alone=loc["alone"],
                         base=loc["base"])
                self.start_conflict(loop, x["tags"][0], loc)
            else:
                self.start_conflict(loop, x["tags"][0], loc, challenges=x["name"])

    def refresh(self, loop):
        """Refit the risk model now and then; keep MAX_RUNNING tests going."""
        self.review(loop)
        for name, why in SUPERSEDED.items():
            x = self.tests.get(name)
            if x is not None and x["status"] == "running":
                x["status"] = why
                loop.log("hazard closed", name=name, why=why, blocks=x["blocks"])
        for name, why in MOVED.items():
            x = self.tests.get(name)
            if x is not None and x["status"] == "running":
                x["status"] = why
                loop.log("hazard closed", name=name, why=why, blocks=x["blocks"])
        if loop.renders - self.fitted_at >= RISK_EVERY or not hasattr(self, "human_model"):
            self.fitted_at = loop.renders
            try:
                import autoloop_risk
                self.model = autoloop_risk.fit(loop.run_path)
                loop.log("risk fitted", renders=self.model["renders"], auc=self.model["auc (cross-validated, by seed)"])
                # the user's eye beside the tagger's (what the user threw out of pictures the tagger passed)
                read = {b["k"] for b in getattr(getattr(loop, "human", None), "batches", []) if b.get("read")}
                self.human_model = autoloop_risk.fit_human(loop.run_path, read)
                if self.human_model:
                    loop.log("human risk fitted", judged=self.human_model["judged"],
                             thrown_out=self.human_model["thrown out"],
                             auc=self.human_model["auc (cross-validated, by seed)"])
            except Exception as e:   # a failed fit leaves the old model; the loop goes on
                loop.log("risk fit failed", error=f"{type(e).__name__}: {e}")
        for name, force in RULE_TESTS:
            if RULE + name not in self.tests and all(t in loop.world.ids for t in force):
                self.start(loop, RULE + name, "rule", [], force=force)
        for name, force, against in CHALLENGE_TESTS:
            if RULE + name not in self.tests and all(t in loop.world.ids for t in force):
                self.start(loop, RULE + name, "rule", [], force=force, against=against)
        for name in GEN_TESTS:
            if name not in self.tests:
                self.start(loop, name, "gen", [])
        for name, cast in GEN2_TESTS:
            if name not in self.tests:
                self.start(loop, name, "gen2", [], cast=cast)
        for name, (_, flag) in GEN_SWITCH.items():
            setattr(loop.world, flag, self.tests.get(name, {}).get("status") == "adopted")
        loop.world.pair_v2 = self.tests.get("generator v2.2: pair", {}).get("status") == "adopted"
        running = [x for x in self.tests.values() if x["status"] == "running" and x["kind"] not in ("rule", "gen")]
        queue = [q for q in FIRST if q[0] not in self.tests]
        if self.model is not None and len(running) + len(queue) < MAX_RUNNING:
            import autoloop_risk
            no = self.skip(loop)
            queue += [(t, "tags", [t]) for t, *_ in autoloop_risk.hazards(self.model, no)]
        for name, kind, tags in queue:
            if len(running) >= MAX_RUNNING:
                break
            if name in self.tests:
                continue              # named first and blamed by the model too (zoom layer, 2026-10-09)
            if kind == "tags" and not all(t in loop.world.ids for t in tags):
                continue
            if kind == "tags":
                loc = self.localize(loop, tags[0])
                if loc["conflict"]:
                    # the record of the tag, so it is not proposed again, and its conflict test
                    self.tests[name] = {"name": name, "kind": "tags", "tags": tags, "alpha": 1.0, "index": None,
                                        "eproc": EProcess(0.0), "blocks": 0, "sum": 0.0,
                                        "status": "localized: conflict", "harm": None, "harm_blocks": 0,
                                        "reviewed": True, "localized": loc}
                    x = self.start_conflict(loop, tags[0], loc)
                    if x is not None:
                        running.append(x)
                    continue
                running.append(self.start(loop, name, kind, tags, reviewed=True, localized=loc))
            else:
                running.append(self.start(loop, name, kind, tags))

    def has_work(self):
        return any(x["status"] in ("running", "adopted") for x in self.tests.values())

    def pick(self, loop):
        running = [x for x in self.tests.values() if x["status"] == "running"]
        adopted = [x for x in self.tests.values() if x["status"] == "adopted"]
        if adopted and (not running or loop.rng.random() < HARM_SHARE):
            return min(adopted, key=lambda x: x["harm_blocks"])
        if not running:
            return None
        bar = lambda x: math.log(1 / x["alpha"])
        near = [x for x in running if x["eproc"].log_k >= 0.4 * bar(x)]
        if near and loop.rng.random() < 0.7:
            return max(near, key=lambda x: x["eproc"].log_k / bar(x))
        return min(running, key=lambda x: x["blocks"])

    # --------------------------------------------------------------------------------- a block
    def block(self, loop):
        self.refresh(loop)
        x = self.pick(loop)
        if x is None:
            return
        world = loop.world
        if x["kind"] == "conflict":
            return self.conflict_block(loop, x)
        if x["kind"] == "gen":
            return self.gen_block(loop, x)
        if x["kind"] == "gen2":
            return self.gen2_block(loop, x)
        site = self.sites.get(x["name"])
        from autoloop_core import CUSTOM
        force = ()
        if x["kind"] == "custom":
            from body import over
            fires = lambda T: over([world.name(t) for t in world.real(T)])
            cut = CUSTOM[x["name"]]
        elif x["kind"] == "rule":
            rule = all_rules()[x["name"][len(RULE):]]
            names = lambda T: [world.name(t) for t in world.real(T)]
            fires = lambda T: rule(names(T)) != names(T)
            cut = CUSTOM[x["name"]]
            # natural prompts first; past a few misses, the rule's own tags forced in
            force = sorted(world.id(t) for t in x.get("force", ()))
        else:
            ids = {world.id(t) for t in x["tags"]}
            fires = lambda T: bool(ids & set(T))
            cut = lambda T: [t for t in T if t not in ids]
        held = self.held_site(loop, x) if x["kind"] == "rule" and x.get("against") else None
        if held is not None and x["status"] == "running":
            return self.challenge_block(loop, x, held, rule, cut, force)
        for k in range(200):
            if x["kind"] == "rule":
                intent = world.generate("production", force=force if k >= 20 else ())
            else:
                intent = world.generate("production", force=() if x["kind"] == "custom" else sorted(ids))
            keep, _ = loop.walk(intent, at=site, action=KEEP) if site is not None else loop.walk(intent)
            if fires(keep):
                break
        else:
            loop.log("hazard unreachable", name=x["name"])
            if x["status"] == "running":
                x["status"] = "unreachable"
            return
        without = cut(list(keep))
        seed = loop.rng.getrandbits(48)
        res = world.render_many([(keep, intent, seed), (without, intent, seed)], f"hazard:{x['name']}")
        loop.renders += 2
        loop.used["hazard"] += 2
        for final, (v, _) in zip((keep, without), res):
            loop.records.append((tuple(final), 1 - v, "hazard"))
        d = res[1][1] - res[0][1]
        self.update(loop, x, d)

    def held_site(self, loop, x):
        """The adopted answer a challenger is held against: a hazard test's site, or a program site."""
        a = x["against"]
        if isinstance(a, str):
            return self.sites.get(a)
        w = loop.world
        return next((s for s in loop.program if {w.name(s.a), w.name(s.b)} == set(a)), None)

    def challenge_block(self, loop, x, held, rule, cut, force):
        """One prompt with the adopted answer held back; d = U(the rule) - U(the adopted answer)."""
        world = loop.world
        names = lambda T: [world.name(t) for t in world.real(T)]
        for k in range(200):
            intent = world.generate("production", force=force if k >= 20 else ())
            bare, _ = loop.walk(intent, at=held, action=KEEP)
            # only where the rule and the adopted answer part ways
            if rule(names(bare)) != names(bare) and cut(list(bare)) != loop.walk(intent)[0]:
                break
        else:
            loop.log("hazard unreachable", name=x["name"])
            x["status"] = "unreachable"
            return
        adopted, _ = loop.walk(intent)
        challenger = cut(list(bare))
        seed = loop.rng.getrandbits(48)
        res = world.render_many([(adopted, intent, seed), (challenger, intent, seed)], f"hazard:{x['name']}")
        loop.renders += 2
        loop.used["hazard"] += 2
        for final, (v, _) in zip((adopted, challenger), res):
            loop.records.append((tuple(final), 1 - v, "hazard"))
        self.update(loop, x, res[1][1] - res[0][1])

    def gen2_block(self, loop, x):
        """Now against v2, one seed; d = U(v2) - U(now)."""
        from autoloop_real import MODE, PAIR_MODE, PROC_MODE, descriptive, tags_of
        world = loop.world
        tg = world.treegen(x["cast"])
        if x["cast"] == "pair":
            g = world.pairgen()
            g.floor = bool(getattr(world, "pair_floor", False))
            g.length_weight = bool(getattr(world, "pair_length_weight", False))
            for _ in range(20):
                _, ruled = g.make(1, 1.0)
                Ta = tags_of(ruled[0])
                if "1girl" in Ta and "1boy" in Ta and not descriptive(Ta):
                    break
            now = [world.id(t) for t in Ta] + [MODE + PAIR_MODE]
        else:
            now = world.draw("baseline")
        for _ in range(20):
            _, ruled = tg.make(1)
            Tb = tags_of(ruled[0])
            if not descriptive(Tb) and (x["cast"] != "pair" or ("1girl" in Tb and "1boy" in Tb)):
                break
        v2 = [world.id(t) for t in Tb] + [MODE + (PAIR_MODE if x["cast"] == "pair" else PROC_MODE)]
        arms = [loop.walk(now)[0], loop.walk(v2)[0]]
        seed = loop.rng.getrandbits(48)
        res = world.render_many([(arms[0], now, seed), (arms[1], v2, seed)], f"hazard:{x['name']}")
        loop.renders += 2
        loop.used["hazard"] += 2
        for final, (v, _) in zip(arms, res):
            loop.records.append((tuple(final), 1 - v, "hazard"))
        self.update(loop, x, res[1][1] - res[0][1])

    def gen_block(self, loop, x):
        """The pair generator with a switch off and on (GEN_SWITCH), one seed; d = U(on) - U(off). The other
        switches stay as the loop has them."""
        from autoloop_real import MODE, PAIR_MODE, descriptive, tags_of
        world = loop.world
        g = world.pairgen()
        switch, flag = GEN_SWITCH[x["name"]]
        arms = []
        for on in (False, True):
            setattr(g, switch, on)
            for _ in range(20):
                _, ruled = g.make(1, 1.0)
                T = tags_of(ruled[0])
                if "1girl" in T and "1boy" in T and not descriptive(T):
                    break
            intent = [world.id(t) for t in T] + [MODE + PAIR_MODE]
            keep, _ = loop.walk(intent)
            arms.append((keep, intent))
        setattr(g, switch, bool(getattr(world, flag, False)))
        seed = loop.rng.getrandbits(48)
        res = world.render_many([(arms[0][0], arms[0][1], seed), (arms[1][0], arms[1][1], seed)], f"hazard:{x['name']}")
        loop.renders += 2
        loop.used["hazard"] += 2
        for (final, _), (v, _) in zip(arms, res):
            loop.records.append((tuple(final), 1 - v, "hazard"))
        self.update(loop, x, res[1][1] - res[0][1])

    def conflict_block(self, loop, x):
        """keep / without the tag / without its partners, on one prompt and seed. Once adopted: keep
        against the adopted arm, for the harm check."""
        world = loop.world
        tag = world.id(x["tags"][0])
        partner = {world.id(t) for t in x["partner"]}
        at = self.sites.get(x["name"]) or self.sites.get(x.get("challenges") or "")
        for _ in range(200):
            force = [tag, world.representative(partner)]
            intent = world.generate("production", force=[f for f in force if f is not None])
            keep, _ = loop.walk(intent, at=at, action=KEEP) if at is not None else loop.walk(intent)
            if tag in keep and partner & set(keep):
                break
        else:
            loop.log("hazard unreachable", name=x["name"])
            if x["status"] == "running":
                x["status"] = "unreachable"
            return
        no_tag = [t for t in keep if t != tag]
        no_partner = [t for t in keep if t not in partner]
        seed = loop.rng.getrandbits(48)
        if x["status"] == "adopted":
            arm = no_partner if x["arm"] == 1 else no_tag
            res = world.render_many([(keep, intent, seed), (arm, intent, seed)], f"hazard:{x['name']}")
            loop.renders += 2
            loop.used["hazard"] += 2
            return self.update(loop, x, res[1][1] - res[0][1])
        res = world.render_many([(keep, intent, seed), (no_tag, intent, seed), (no_partner, intent, seed)],
                                f"hazard:{x['name']}")
        loop.renders += 3
        loop.used["hazard"] += 3
        for final, (v, _) in zip((keep, no_tag, no_partner), res):
            loop.records.append((tuple(final), 1 - v, "hazard"))
        gains = [res[1][1] - res[0][1], res[2][1] - res[0][1]]
        # the bet is on the arm that has done best so far, chosen before this block is seen
        best = 0 if x["gains"][0] >= x["gains"][1] else 1
        x["gains"] = [x["gains"][0] + gains[0], x["gains"][1] + gains[1]]
        self.update(loop, x, gains[best])

    def update(self, loop, x, d):
        if x["status"] == "running":
            x["eproc"].update(d)
            x["blocks"] += 1
            x["sum"] += d
            bar = math.log(1 / x["alpha"])
            if x["eproc"].log_k >= bar and x["sum"] > 0:
                return self.adopt(loop, x)
            mean = x["sum"] / x["blocks"]
            if (x["blocks"] >= NO_GAIN_AT and x["eproc"].log_k < 1.0 and mean < 0.02) or x["blocks"] >= GIVE_UP_AT:
                x["status"] = "no gain"
                loop.log("hazard closed", name=x["name"], blocks=x["blocks"], mean=round(mean, 4))
        elif x["status"] == "adopted":
            x["harm"].update(-d)         # H0: the drop is no worse than keeping the tag
            x["harm_blocks"] += 1
            if x["harm"].log_k >= math.log(1 / loop.alpha_harm):
                self.rollback(loop, x)

    def adopt(self, loop, x):
        world = loop.world
        if x["kind"] == "gen2":
            # proven better than what runs now: reported, and for the pair the loop's pair prompts switch to it
            x["status"], x["harm"] = "adopted", EProcess(0.0)
            if x["cast"] == "pair":
                world.pair_v2 = True
            loop.elond.rejections += 1
            loop.log("hazard adopted", name=x["name"], blocks=x["blocks"], mean=round(x["sum"] / x["blocks"], 4))
            return
        if x["kind"] == "gen":
            x["status"], x["harm"] = "adopted", EProcess(0.0)
            setattr(world, GEN_SWITCH[x["name"]][1], True)
            loop.elond.rejections += 1
            loop.log("hazard adopted", name=x["name"], blocks=x["blocks"], mean=round(x["sum"] / x["blocks"], 4))
            return
        if x["kind"] == "conflict":
            return self.adopt_conflict(loop, x)
        if x["kind"] in ("custom", "rule"):
            ids = [world.id("1girl")]
            action = ("custom", x["name"])
        else:
            ids = sorted(world.id(t) for t in x["tags"])
            action = None
        if x.get("against") and x["status"] == "running":
            # the challenger replaces the answer it beat
            held = self.held_site(loop, x)
            if isinstance(x["against"], str) and self.tests.get(x["against"], {}).get("status") == "adopted":
                self.rollback(loop, self.tests[x["against"]], why=f"replaced by {x['name']}")
            elif held is not None and held in loop.program:
                loop.program.remove(held)
                loop.log("site replaced", site=list(x["against"]), by=x["name"])
                loop.on_change(kind="site replaced", site=held, old=held.tree, new=("leaf", KEEP), loop=loop)
        site = Site(f"hazard:{x['name']}", ids[0], ids[0], [], ma=ids, mb=ids)
        site.history.append(("leaf", action or site.drop_a))
        site.status, site.adopted_at, site.pool = "adopted", loop.renders, None
        site.human = True            # kept out of the tagger's re-certification, as the user's rules are
        site.hazard = True
        site.epoch = loop.epoch
        loop.program.append(site)
        self.sites[x["name"]] = site
        loop.elond.rejections += 1
        x["status"], x["harm"] = "adopted", EProcess(0.0)
        loop.log("hazard adopted", name=x["name"], blocks=x["blocks"], mean=round(x["sum"] / x["blocks"], 4))
        loop.on_change(kind="hazard", site=site, old=site.history[0], new=site.tree, loop=loop)

    def adopt_conflict(self, loop, x):
        """The arm to keep: without the partners when that did at least KEEP_CONTENT of what dropping
        the tag did, so the tag the prompt is about stays; otherwise without the tag."""
        world = loop.world
        g_tag, g_partner = x["gains"]
        x["arm"] = 1 if g_partner >= KEEP_CONTENT * g_tag else 0
        tag = world.id(x["tags"][0])
        partner = sorted(world.id(t) for t in x["partner"])
        site = Site(f"hazard:{x['name']}", tag, partner[0], [], ma=[tag], mb=partner)
        site.history.append(("leaf", site.drop_b if x["arm"] == 1 else site.drop_a))
        site.status, site.adopted_at, site.pool = "adopted", loop.renders, None
        site.human = True
        site.hazard = True
        site.epoch = loop.epoch
        loop.program.append(site)
        self.sites[x["name"]] = site
        loop.elond.rejections += 1
        x["status"], x["harm"] = "adopted", EProcess(0.0)
        loop.log("hazard adopted", name=x["name"], blocks=x["blocks"], arm=("drop partners", "drop tag")[1 - x["arm"]],
                 gain_tag=round(g_tag / x["blocks"], 4), gain_partners=round(g_partner / x["blocks"], 4))
        loop.on_change(kind="hazard", site=site, old=site.history[0], new=site.tree, loop=loop)
        old = x.get("challenges")
        if old and x["arm"] == 1 and self.tests.get(old, {}).get("status") == "adopted":
            # the conflict rule keeps the tag the plain drop took out: it replaces it
            self.rollback(loop, self.tests[old], why=f"replaced by {x['name']}")

    def rollback(self, loop, x, why=None):
        if x["kind"] == "gen2":
            x["status"] = why or "rolled back"
            if x["cast"] == "pair":
                loop.world.pair_v2 = False
            loop.log("hazard rollback", name=x["name"], why=why or "harm")
            return
        if x["kind"] == "gen":
            x["status"] = why or "rolled back"
            setattr(loop.world, GEN_SWITCH[x["name"]][1], False)
            loop.log("hazard rollback", name=x["name"], why=why or "harm")
            return
        site = self.sites.pop(x["name"])
        if site in loop.program:
            loop.program.remove(site)
        x["status"] = why or "rolled back"
        loop.log("hazard rollback", name=x["name"], why=why or "harm")
        loop.on_change(kind="hazard rollback", site=site, old=site.tree, new=("leaf", KEEP), loop=loop)

    def summary(self):
        out = []
        for x in self.tests.values():
            n = max(x["blocks"], 1)
            row = {"name": x["name"], "status": x["status"], "blocks": x["blocks"],
                   "log_k": round(x["eproc"].log_k, 2), "bar": round(math.log(1 / x["alpha"]), 2),
                   "mean gain": round(x["sum"] / n, 3), "harm blocks": x["harm_blocks"]}
            if x["kind"] == "conflict":
                row["gain without tag / without partners"] = [round(g / n, 3) for g in x["gains"]]
                row["partners"] = len(x["partner"])
            if x.get("localized"):
                row["alone / overall"] = [x["localized"]["alone"], x["localized"]["base"]]
            out.append(row)
        m = self.model or {}
        h = getattr(self, "human_model", None) or {}
        return {"tests": out, "risk": {k: m.get(k) for k in ("at", "renders", "failure", "auc (cross-validated, by seed)")},
                "human risk": {k: h.get(k) for k in ("at", "judged", "thrown out", "auc (cross-validated, by seed)")}}
