"""A second judge for the loop: the user, for what the tagger cannot see.

The view round's sorting (2026-10-06) showed the user's own failures are mostly arms — missing or
one too many — and that they gather in prompts where the hands are busy: `clothes pull` 12 of 70
trashed against 3.7% overall, prompts with an arm or hand tag 5.7% against 2.6%. The tagger cannot see
them: on the same 1,288 pictures its limb tags separate the trashed from the kept at AUC 0.51-0.64.

So these are tested on the user's eye, in the loop's own terms:

- One test per hand tag H: "dropping H, where the prompt has it, gains more than the tag is worth".
  A block is one production prompt with H, drawn twice on one seed: as the program leaves it, and
  without H. U = (tagger passes) x (user kept) x F, F charging the dropped tag as the loop always does.
  The bet is on d = U(without H) - U(with H), an e-process at a level from the loop's own e-LOND, so
  these tests share the loop's error budget.
- Twelve hours apart (at most two batches waiting), 150 blocks are drawn and the pictures the tagger
  passed are copied, renamed in a random order, into a batch folder. The user moves the failures to
  its `_Trash`. A batch counts as sorted when a `done.txt` (or `완료.txt`) is put in it, or when its
  `_Trash` has not changed for 12 hours; an unsorted batch costs nothing but the renders.
- A test that proves itself puts "drop H" into the program at once. It is not maintained or
  re-certified by the tagger, which would see only the price of the dropped tag; its blocks go on
  (one in three) and a harm check on them can take it out again.
- `bracelet`, measured inert, is tested the same way as a placebo: adopted, it is an alarm.
"""
import datetime
import json
import math
import os
import random
import shutil

from autoloop_core import KEEP, EProcess, Site

# Families of tags, tested as one: a block draws the prompt with and without every member it has.
# From the three-material analysis (2026-10-07, person-only failures, round-adjusted): clothes pulled
# or tugged OR 5.49, hands spreading 2.87-4.57, bent over / hands on own ass 2.18, viewing angles 1.99;
# arms behind the back from the view round's sort (`arm behind back` AUC 0.71). In that order; the
# next starts when a test closes. The first two single-tag tests (`clothes pull`, `pulling own
# clothes`) are retired into the first family: they draw no new blocks but still read batch 1.
FAMILIES = [
    ("hands pull clothes", ["clothes pull", "pulling own clothes", "pants pull", "shirt tug", "dress pull", "sweater tug",
                            "skirt pull", "shorts pull", "panty pull", "bra pull", "shirt pull", "kimono pull",
                            "leotard pull", "swimsuit pull", "bikini pull", "pantyhose pull", "clothes tug", "sweater pull",
                            "clothes lift", "shirt lift", "skirt lift", "dress lift", "lifting own clothes", "undressing"]),
    ("hands spread", ["spread pussy", "spreading own pussy", "spread pussy under clothes", "spread anus",
                      "spreading own anus", "spread ass", "spreading own ass"]),
    ("bent over, hands on ass", ["bent over", "hand on own ass", "hands on own ass", "grabbing own ass", "hand on ass"]),
    ("arms behind back", ["arm behind back", "arms behind back"]),
    ("unusual angle", ["from below", "from above", "dutch angle"]),
]
RETIRED = {"clothes pull", "pulling own clothes", "hand budget"}
# Once a family is adopted as "drop", the user asked (2026-10-08) for it to be dropped only half the
# time, and for fixes to be tried that keep the concept: each fix is its own test against keeping the
# tags as they are, on the same blocks; a fix that wins replaces the chance drop.
CHANCE_DROP = {"hands spread": 0.5}
FIXES = {"hands spread": ["spread hand form", "spread clothes aside"]}
PLACEBO = "bracelet"
# Hand budget (user, 2026-10-09: "hands asked to do more than two hands can show break the anatomy";
# batches 1-5: over two hands 6.2% trashed against 3.2%, OR 2.33 adjusted for family). A block is a
# prompt over budget, drawn as it is and with the hand tags past two hands dropped ("without"). Started
# at once, beside the families; adopted, it goes into the program as the custom action "hand budget".
HAND_BUDGET = "hand budget"
# Body budget (user, 2026-10-09: rules from the body's structure; tools/multicast/body.py): what the
# cast's bodies can do at once — hands, mouths, genitals, one posture, eyes closed or open. The tagger
# cannot see what it is about (it judged the cut prompts no better, the dropped tags costing their
# fidelity), so it is the user's to judge (2026-10-10). It holds the hand budget, whose test is retired
# into it: batch 6's hand-budget blocks are still read, new blocks are drawn for the body budget.
BODY_BUDGET = "body budget"
# Smaller batches, twice as often (user, 2026-10-09: the wait for a sorted batch held the tests up)
EVERY_HOURS = 6.0
BLOCKS = 75
MAX_WAITING = 2
MAX_RUNNING = 3
QUIET_HOURS = 12.0


class HumanTrack:
    def __init__(self):
        self.tests = {}           # tag -> test dict
        self.batches = []
        self.made_at = 0.0        # wall time of the last batch
        self.sites = {}           # tag -> Site in the program

    # ------------------------------------------------------------------------------------- tests
    def ensure_tests(self, loop):
        world = loop.world
        for t in RETIRED:
            if t in self.tests:
                self.tests[t]["retired"] = True
        running = [t for t, x in self.tests.items()
                   if x["status"] == "running" and not x["placebo"] and not x.get("retired")]
        for name, tags in FAMILIES:
            if len(running) >= MAX_RUNNING:
                break
            members = [t for t in tags if t in world.ids]
            if name in self.tests or not members:
                continue
            index, alpha = loop.elond.register()
            self.tests[name] = self.new_test(name, alpha, index, placebo=False, tags=members)
            running.append(name)
            loop.log("human started", tag=name, members=members, alpha=alpha)
        if HAND_BUDGET not in self.tests:
            from hand_load import load_of
            members = [t for t in world.ids if load_of(t)]
            index, alpha = loop.elond.register()
            self.tests[HAND_BUDGET] = self.new_test(HAND_BUDGET, alpha, index, placebo=False, tags=members)
            loop.log("human started", tag=HAND_BUDGET, members=len(members), alpha=alpha)
        if BODY_BUDGET not in self.tests:
            from body import parts_of
            members = [t for t in world.ids if any(parts_of(t))]
            index, alpha = loop.elond.register()
            self.tests[BODY_BUDGET] = self.new_test(BODY_BUDGET, alpha, index, placebo=False, tags=members)
            loop.log("human started", tag=BODY_BUDGET, members=len(members), alpha=alpha)
        if PLACEBO not in self.tests:
            self.tests[PLACEBO] = self.new_test(PLACEBO, loop.elond.peek(), None, placebo=True)

    @staticmethod
    def new_test(tag, alpha, index, placebo, tags=None):
        return {"tag": tag, "tags": tags or [tag], "alpha": alpha, "index": index, "placebo": placebo,
                "eproc": EProcess(0.0), "blocks": 0, "sum": 0.0, "status": "running", "harm": None, "harm_blocks": 0}

    def migrate(self, loop):
        """Adopted drops the user wants as chance drops become them; fix tests start for them."""
        world = loop.world
        # 2026-10-09: the clothes-aside fix wrote a wrong tag into 9 of its 13 pictures in batch 5 (an id
        # held from before the saved vocabulary was loaded). Its test starts again, and batches up to 5
        # are not read for it.
        if not getattr(self, "aside_reset", False):
            a = self.tests.get("hands spread", {}).get("fixes", {}).get("spread clothes aside")
            if a is not None:
                a.update({"eproc": EProcess(0.0), "blocks": 0, "sum": 0.0, "status": "running"})
                loop.log("human fix reset", tag="hands spread", fix="spread clothes aside", why="wrong tag in batch 5")
            self.aside_reset = True
        for tag, p in CHANCE_DROP.items():
            site = self.sites.get(tag)
            if site is not None and site.tree[1][0] == "drop":
                old = site.tree
                site.history.append(("leaf", ("maybe-drop", p, *site.tree[1][1:])))
                loop.log("human chance drop", tag=tag, chance=p)
                loop.on_change(kind="human chance drop", site=site, old=old, new=site.tree, loop=loop)
        for tag, fixes in FIXES.items():
            x = self.tests.get(tag)
            if x is None or x["status"] != "adopted":
                continue
            alts = x.setdefault("fixes", {})
            for f in fixes:
                if f not in alts:
                    index, alpha = loop.elond.register()
                    alts[f] = {"alpha": alpha, "index": index, "eproc": EProcess(0.0), "blocks": 0, "sum": 0.0,
                               "status": "running"}
                    loop.log("human fix started", tag=tag, fix=f, alpha=alpha)

    def drawing(self):
        """Which test each new block serves: running tests, the placebo one block in six, adopted
        sites one in three of what a running test gets. Retired tests draw none."""
        out = []
        for tag, x in self.tests.items():
            if x.get("retired"):
                continue
            if x["status"] == "running":
                out += [tag] * (1 if x["placebo"] else 6)
            elif x["status"] == "adopted":
                # an adopted family with fixes on trial gets as many blocks as a running test
                trying = any(a["status"] == "running" for a in x.get("fixes", {}).values())
                out += [tag] * (6 if trying else 2)
        return out

    # ----------------------------------------------------------------------------------- batches
    def due(self, now):
        waiting = [b for b in self.batches if not b["read"]]
        return len(waiting) < MAX_WAITING and now - self.made_at >= EVERY_HOURS * 3600

    # A batch is drawn a block per tick, between the loop's other tasks (2026-10-09: drawn in one go,
    # a batch of 75 blocks held the loop, its pair prompts and its hazard tests, for an hour and more).
    BLOCKS_PER_TICK = 1

    def start_batch(self, loop):
        world = loop.world
        self.ensure_tests(loop)
        self.migrate(loop)
        pick = self.drawing()
        if not pick:
            return
        k = len(self.batches) + 1
        self.pending = {"k": k, "pick": pick, "rng": random.Random(f"human|{k}"), "b": 0, "items": [], "blocks": {},
                        "rel": f"{world.folder}/_human/batch_{k:03d}",
                        "folder": os.path.join(world.saved, "_human", f"batch_{k:03d}")}
        loop.log("human batch started", k=k, blocks=BLOCKS)

    def draw_block(self, loop):
        """One block of the batch being drawn."""
        P = self.pending
        world = loop.world
        b = P["b"]
        P["b"] += 1
        tag = P["rng"].choice(P["pick"])
        x = self.tests[tag]
        ids = {world.id(t) for t in x.get("tags", [tag])}
        site = self.sites.get(tag)
        from autoloop_core import CUSTOM
        over = None
        if tag == BODY_BUDGET:
            from body import repair
            # a prompt the body budget changes: something cut, or a turn of the head written in
            names_of = lambda T: [world.name(t) for t in T if t < 1_000_000_000]
            over = lambda T: repair(names_of(T)) != names_of(T)
        elif tag == HAND_BUDGET:
            from hand_load import load_of
            over = lambda T: sum(load_of(world.name(t)) for t in T if t < 1_000_000_000) > 2
        for _ in range(50 if over is None else 400):
            intent = world.generate("production")
            if world.is_pair(intent):
                continue              # the user's channel stays on one girl: its tests are read so
            if over is None and not ids & set(intent):
                intent = intent + [world.representative(ids)]
            if site is not None:
                keep, _ = loop.walk(intent, at=site, action=KEEP)
            else:
                keep, _ = loop.walk(intent)
            if (over is None and ids & set(keep)) or (over is not None and over(keep)):
                break
        else:
            return
        drop = [t for t in keep if t not in ids] if over is None else CUSTOM[tag](list(keep))
        arms = [("with", keep), ("without", drop)]
        for f, a in x.get("fixes", {}).items():
            if a["status"] == "running" and world.fix_applies[f](keep):
                arms.append((f, CUSTOM[f](list(keep))))
        seed = loop.rng.getrandbits(48)
        res = world.render_many([(final, intent, seed) for _, final in arms], f"human:{tag}")
        loop.renders += len(arms)
        loop.used["human"] += len(arms)
        bid = f"{P['k']}-{b}"
        P["blocks"][bid] = {"tag": tag, "arms": {}}
        for (arm, final), (v, u) in zip(arms, res):
            path = world.cache[(tuple(final), seed)][1]
            P["blocks"][bid]["arms"][arm] = {"v": v, "u": u, "file": path}
            if v:
                P["items"].append((bid, arm, path))

    def finish_batch(self, loop, run):
        P = self.pending
        k, folder, blocks, items = P["k"], P["folder"], P["blocks"], P["items"]
        os.makedirs(folder, exist_ok=True)
        P["rng"].shuffle(items)
        names = {}
        n = 0
        for bid, arm, path in items:
            if not os.path.exists(path):
                # the user may have moved it while browsing the loop's folder (2026-10-09: three of
                # batch 6's pictures had gone to week1/_Keep, and the copy stopped the loop)
                d, f = os.path.split(path)
                path = next((os.path.join(d, sub, f) for sub in ("_Keep", "_Trash", "_auto_fail")
                             if os.path.exists(os.path.join(d, sub, f))), None)
                if path is None:
                    continue
            name = f"h{k}-{n:04d}.png"
            n += 1
            shutil.copy2(path, os.path.join(folder, name))
            names[name] = [bid, arm]
            blocks[bid]["arms"][arm]["name"] = name
        open(os.path.join(folder, "읽어주세요.txt"), "w", encoding="utf-8").write(
            "팔이 없거나 많은 그림 등 실패작을 _Trash 폴더로 옮겨 주세요.\n"
            "다 보셨으면 이 폴더에 done.txt (또는 완료.txt) 파일을 만들어 주세요.\n"
            "만들지 않아도 _Trash가 12시간 동안 바뀌지 않으면 끝난 것으로 봅니다.\n")
        batch = {"k": k, "dir": folder, "rel": P["rel"], "made": datetime.datetime.now().isoformat(timespec="seconds"),
                 "names": names, "blocks": blocks, "read": False, "shown": len(names)}
        self.batches.append(batch)
        self.made_at = datetime.datetime.now().timestamp()
        self.pending = None
        json.dump(batch, open(os.path.join(run, f"human_batch_{k:03d}.json"), "w", encoding="utf-8"),
                  ensure_ascii=False, indent=1)
        loop.log("human batch", k=k, blocks=len(blocks), shown=len(names))

    def sorted_yet(self, batch, now):
        d = batch["dir"]
        if os.path.exists(os.path.join(d, "done.txt")) or os.path.exists(os.path.join(d, "완료.txt")):
            return True
        trash = os.path.join(d, "_Trash")
        return os.path.isdir(trash) and os.listdir(trash) and now - os.path.getmtime(trash) >= QUIET_HOURS * 3600

    # ------------------------------------------------------------------------------------ reading
    def read(self, loop, now):
        for batch in self.batches:
            if batch["read"] or not self.sorted_yet(batch, now):
                continue
            trash_dir = os.path.join(batch["dir"], "_Trash")
            trashed = set(os.listdir(trash_dir)) if os.path.isdir(trash_dir) else set()
            for bid, B in batch["blocks"].items():
                U = {}
                for arm, a in B["arms"].items():
                    kept = a.get("name") is not None and a["name"] not in trashed
                    U[arm] = a["u"] if (a["v"] and kept) else 0.0
                self.update(loop, B["tag"], U["without"] - U["with"])
                for f, a in self.tests[B["tag"]].get("fixes", {}).items():
                    if f == "spread clothes aside" and batch["k"] <= 5:
                        continue
                    if f in U:
                        self.update_fix(loop, B["tag"], f, U[f] - U["with"])
            batch["read"] = True
            batch["trashed"] = len(trashed)
            loop.log("human read", k=batch["k"], trashed=len(trashed), shown=batch["shown"])

    def update(self, loop, tag, d):
        x = self.tests[tag]
        if x["status"] == "running":
            x["eproc"].update(d)
            x["blocks"] += 1
            x["sum"] += d
            if x["eproc"].log_k >= math.log(1 / x["alpha"]) and x["sum"] > 0:
                return self.adopt(loop, tag)
            # no gain: at 150 blocks as before, or at 100 when dropping has done no good at all (mean <= 0;
            # closing without adopting never adds a false rule, and the user's blocks are the scarcest)
            mean = x["sum"] / x["blocks"]
            if (x["blocks"] >= 150 and x["eproc"].log_k < 1.0 and mean < 0.02) or                     (x["blocks"] >= 100 and x["eproc"].log_k < 0.5 and mean <= 0.0):
                x["status"] = "no gain"
                loop.log("human closed", tag=tag, why="no gain", blocks=x["blocks"])
                self.ensure_tests(loop)
        elif x["status"] == "adopted":
            # H0: dropping the tag is no worse than keeping it
            x["harm"].update(-d)
            x["harm_blocks"] += 1
            if x["harm"].log_k >= math.log(1 / loop.alpha_harm):
                self.rollback(loop, tag)

    def update_fix(self, loop, tag, f, d):
        a = self.tests[tag]["fixes"][f]
        if a["status"] != "running":
            return
        a["eproc"].update(d)
        a["blocks"] += 1
        a["sum"] += d
        if a["eproc"].log_k >= math.log(1 / a["alpha"]) and a["sum"] > 0:
            # the fix keeps the concept: it replaces the chance drop
            a["status"] = "adopted"
            site = self.sites.get(tag)
            loop.elond.rejections += 1
            loop.log("human fix adopted", tag=tag, fix=f, blocks=a["blocks"])
            if site is not None:
                old = site.tree
                site.history.append(("leaf", ("custom", f)))
                loop.on_change(kind="human fix", site=site, old=old, new=site.tree, loop=loop)
            for other in self.tests[tag]["fixes"].values():
                if other["status"] == "running":
                    other["status"] = "superseded"
        elif a["blocks"] >= 150 and a["eproc"].log_k < 1.0 and a["sum"] / a["blocks"] < 0.02:
            a["status"] = "no gain"
            loop.log("human fix closed", tag=tag, fix=f, blocks=a["blocks"])

    def adopt(self, loop, tag):
        x = self.tests[tag]
        if x["placebo"]:
            x["status"] = "placebo adopted"
            loop.alerts = getattr(loop, "alerts", []) + [{"at": loop.renders, "kind": "human", "site": tag}]
            loop.log("placebo adopted", kind="human", tag=tag, blocks=x["blocks"])
            return
        ids = sorted(loop.world.id(t) for t in x.get("tags", [tag]))
        site = Site(f"human:{tag}", ids[0], ids[0], [], ma=ids, mb=ids)
        site.history.append(("leaf", ("custom", tag) if tag in (HAND_BUDGET, BODY_BUDGET) else site.drop_a))
        site.status, site.adopted_at, site.pool, site.human = "adopted", loop.renders, None, True
        site.epoch = loop.epoch
        loop.program.append(site)
        self.sites[tag] = site
        loop.elond.rejections += 1
        x["status"], x["harm"] = "adopted", EProcess(0.0)
        loop.log("human adopted", tag=tag, blocks=x["blocks"])
        loop.on_change(kind="human", site=site, old=site.history[0], new=site.tree, loop=loop)
        self.ensure_tests(loop)

    def rollback(self, loop, tag):
        site = self.sites.pop(tag)
        if site in loop.program:
            loop.program.remove(site)
        self.tests[tag]["status"] = "rolled back"
        loop.log("human rollback", tag=tag)
        loop.on_change(kind="human rollback", site=site, old=site.tree, new=("leaf", KEEP), loop=loop)

    # --------------------------------------------------------------------------------- the step
    def step(self, loop, run):
        now = datetime.datetime.now().timestamp()
        self.migrate(loop)
        self.read(loop, now)
        if getattr(self, "pending", None) is None and self.due(now):
            self.start_batch(loop)
        if getattr(self, "pending", None) is not None:
            for _ in range(self.BLOCKS_PER_TICK):
                if self.pending["b"] >= BLOCKS:
                    break
                self.draw_block(loop)
            if self.pending["b"] >= BLOCKS:
                self.finish_batch(loop, run)

    def summary(self):
        return {"fixes": [{"tag": t, "fix": f, "status": a["status"], "blocks": a["blocks"],
                           "log_k": round(a["eproc"].log_k, 2), "bar": round(math.log(1 / a["alpha"]), 2),
                           "mean gain": round(a["sum"] / max(a["blocks"], 1), 3)}
                          for t, x in self.tests.items() for f, a in x.get("fixes", {}).items()],
                "tests": [{"tag": t, "status": x["status"] + (" (retired)" if x.get("retired") else ""),
                           "members": len(x.get("tags", [t])), "blocks": x["blocks"], "log_k": round(x["eproc"].log_k, 2),
                           "bar": round(math.log(1 / x["alpha"]), 2), "mean gain": round(x["sum"] / max(x["blocks"], 1), 3),
                           "placebo": x["placebo"]} for t, x in self.tests.items()],
                "batches": [{"k": b["k"], "folder": b["dir"], "shown": b["shown"], "read": b["read"],
                             "trashed": b.get("trashed")} for b in self.batches]}
