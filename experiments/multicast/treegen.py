"""Two decision trees, SFW and NSFW, over tags that belong to many kinds at once (user, 2026-10-12).

What changed from PairGen / ProcGen:

- A tag has facets, not one role (facets()): `cum on breasts` is the cum's state, the chest, a depiction and
  explicit; `heart-shaped pupils` is the eyes, a symbol and the scene's arousal. A tag fills one place in the
  prompt, the first step of the tree it fits, and every one of its facets constrains the rest.
- A prompt is SFW or NSFW, and each has its own tree and learns from its own tag-screening lines:
    SFW    her -> camera (frame, view) -> TPO (time, place, occasion) -> what she does -> what she wears ->
           her face -> accessories -> the rest
    NSFW   her -> the act (and him) -> what is worn or bared -> camera -> the scene's states (body reaction,
           symbols, the penis, the cum, the climax's spasms) -> what is shown -> her face -> TPO -> pose ->
           accessories -> the rest
  The template line (a random tag-screening line of the same cast and rating) gives the count of each step,
  so the make-up and the length stay the library's. Its own frame, view, bare tag and place are taken as
  the decisions of their steps; the rest is drawn to fit them.
- Each draw weighs a tag by how often the tree's lines write it, times how well it fits what is chosen:
  compat.py, the library's evidence where it has some and a learnt guess where two tags never met (a guess
  from tags like them, so a pair the library never wrote is judged, not ignored). A pair with strong
  evidence against it (VETO) is not taken while anything else fits.
- Hazards: only causes the loop proved (auto_rules.json): a tag its tests drop is not drawn, a pair it
  separates is not drawn together.
- NSFW only: the stage (0 before .. 4 after) leans the acts and the states as the library's lines do
  (hierarchy.stage_ratios), the climax's spasms lean on the climax by the user's prior (CLIMAX_PRIOR), and a
  sequence carries a state while the library still writes it.
- The body's rules (body.py) refuse what the bodies cannot do; finalize.py finishes the prompt as the loop
  does.

    python treegen.py sample [--cast pair|solo] [--n 12]
    python treegen.py check  [--cast pair|solo]     contradictions, fidelity, novelty, length, rating share
"""
import argparse
import collections
import json
import math
import os
import random
import re
import subprocess
import sys
import tempfile

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
COMPONENTS_CACHE = os.path.join(HERE, "components.json")
EXPLICIT_RX = re.compile(r"\b(pussy|penis|penises|anus|clitoris|testicles|erection|sex|vaginal|anal|fellatio|cunnilingus|"
                         r"paizuri|masturbation|handjob|footjob|irrumatio|deepthroat|nipples?|areolae?|nude|naked|topless|"
                         r"bottomless|cum|ejaculation|orgasm|rape|penetration|insertion|dildo|vibrator|fingering|groping|"
                         r"labia|pubic hair|cameltoe)\b")
NOT_EXPLICIT = {"covered nipples", "nipples through clothes"}
GENITAL = {"penis end", "penis shaft", "vagina", "anus"}
VETO = -2.0
T = 0.7
# a tag drawn must fit what is chosen at least as well as the library's lines fit their least fitting tag
# (plausible.py, tag screening: -0.358), once CONTEXT tags are chosen; a prompt is drawn again (up to TRIES)
# until it is within the library's range as a whole
CONTEXT, TRIES = 3, 6
# In a sex scene the outfit is two garments at most (2026-10-12, the stage round, clothed sex pictures thrown
# out by garment slots: none 10%, one 18%, two 21%, three 38%, four 31%; the loop's renders overall 6.3% /
# 8.3% / 11.5% / 18.0% / 22.5%)
NSFW_WARDROBE = 2
# a frame of a sequence is one moment: SEQ_ACTS acts at most (the storyboard's foreplay frame had kiss, groping,
# fingering, handjob, pussyjob and angry sex at once)
SEQ_ACTS = 3
# a tag that belongs to some stages and not others (its stage ratio reaches STAGED somewhere: `penis awe`, 18
# before and 0.05 after) is never fixed for the whole sequence, whatever step it fills
STAGED = 3.0
CLIMAX = {"twitching", "trembling", "arched back", "head back", "spasm", "sheet grab", "female ejaculation",
          "trembling legs", "curling toes", "toe-point"}
CLIMAX_PRIOR = [0.3, 0.6, 1.0, 3.0, 0.8]
PAIR_BASE, SOLO_BASE = ["1girl", "1boy", "hetero"], ["1girl", "solo"]
CAST = {"1girl", "1boy", "hetero", "solo", "2girls", "multiple girls", "1other", "multiple boys", "2boys"}


# ---------------------------------------------------------------------------------------------- facets
def explicit(t):
    from body import EXACT
    from hierarchy import track_of
    if t in NOT_EXPLICIT:
        return False
    return bool(set(EXACT.get(t, {})) & GENITAL) or track_of(t) in ("cum", "penis") or bool(EXPLICIT_RX.search(t))


def rating(T):
    return "nsfw" if any(explicit(t) for t in T) else "sfw"


def _active_v3_data_dir():
    """Pure-stdlib active mutable v3 data directory (matches v3.store._active_data_dir)."""
    v3_data = os.environ.get("COMFYVIEW_V3_DATA", "").strip()
    if v3_data:
        return v3_data
    app_data = os.environ.get("COMFYVIEW_APP_DATA_DIR", "").strip()
    appdata = os.environ.get("APPDATA", "").strip()
    if app_data:
        same_as_roaming = bool(
            appdata
            and os.path.normcase(os.path.abspath(app_data)) == os.path.normcase(os.path.abspath(appdata))
            and os.path.basename(os.path.normpath(app_data)).lower() != "com.kill9.comfyview"
        )
        if not same_as_roaming:
            return os.path.join(app_data, "preference-lab", "v3")
    if appdata:
        return os.path.join(appdata, "com.kill9.comfyview", "preference-lab", "v3")
    return os.path.join(tempfile.gettempdir(), "com.kill9.comfyview", "preference-lab", "v3")


def _lexicon_overlay_path():
    return os.path.join(_active_v3_data_dir(), "lexicon_components.json")


def _resolve_lexicon_bin():
    """Pure-stdlib resolver for `comfyview-gpui` `--lexicon` binary without importing autoloop_real/scipy."""
    exe_gpui = "comfyview-gpui.exe" if os.name == "nt" else "comfyview-gpui"
    cands = []
    for env_key in ("COMFYVIEW_LEXICON_BIN", "COMFYVIEW_LAB_BIN"):
        val = os.environ.get(env_key, "").strip()
        if val:
            cands.append(val)

    # Beside-pack / beside-exe layouts relative to `experiments/multicast` (`HERE`)
    pack_root = os.path.normpath(os.path.join(HERE, "..", ".."))
    cands.append(os.path.join(pack_root, exe_gpui))
    cands.append(os.path.normpath(os.path.join(HERE, "..", "..", "..", exe_gpui)))

    # Beside portable Python runtime (`<exe_dir>/ai-composer/runtime/python.exe` -> `<exe_dir>/comfyview-gpui.exe`)
    py_dir = os.path.dirname(os.path.abspath(sys.executable)) if sys.executable else ""
    if py_dir:
        cands.extend([
            os.path.join(py_dir, exe_gpui),
            os.path.normpath(os.path.join(py_dir, "..", exe_gpui)),
            os.path.normpath(os.path.join(py_dir, "..", "..", exe_gpui)),
            os.path.normpath(os.path.join(py_dir, "..", "..", "..", exe_gpui)),
        ])

    td = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if td:
        cands.extend([
            os.path.join(td, "release", exe_gpui),
            os.path.join(td, "debug", exe_gpui),
        ])

    cands.extend([
        os.path.join(pack_root, "target", "release", exe_gpui),
        os.path.join(pack_root, "target", "debug", exe_gpui),
    ])

    for cand in cands:
        if cand and os.path.isfile(cand):
            return cand
    return ""


def components(tags):
    """The app lexicon's component for each tag: reads bundled `components.json` read-only as seed
    and persists newly classified entries strictly to `<active_data_dir>/lexicon_components.json`."""
    known = {}
    if os.path.isfile(COMPONENTS_CACHE):
        with open(COMPONENTS_CACHE, encoding="utf-8") as fh:
            known.update(json.load(fh))

    overlay_path = _lexicon_overlay_path()
    overlay_known = {}
    if os.path.isfile(overlay_path):
        try:
            with open(overlay_path, encoding="utf-8") as fh:
                loaded_ov = json.load(fh)
            if isinstance(loaded_ov, dict):
                overlay_known.update(loaded_ov)
                known.update(overlay_known)
        except (OSError, ValueError):
            pass

    if not known:
        week1_lex = os.path.normpath(os.path.join(_active_v3_data_dir(), "..", "autoloop", "week1", "lexicon.json"))
        if os.path.isfile(week1_lex):
            with open(week1_lex, encoding="utf-8") as fh:
                known.update(json.load(fh))

    todo = [t for t in tags if t not in known]
    if todo:
        lab_bin = _resolve_lexicon_bin()
        if lab_bin and os.path.isfile(lab_bin):
            with tempfile.TemporaryDirectory() as tmp:
                src, dst = os.path.join(tmp, "t.txt"), os.path.join(tmp, "l.jsonl")
                with open(src, "w", encoding="utf-8") as fh:
                    fh.write("\n".join(todo))
                subprocess.run([lab_bin, "--lexicon", src, dst], check=True, stdout=subprocess.DEVNULL)
                with open(dst, encoding="utf-8") as fh:
                    rows = [json.loads(line) for line in fh if line.strip()]
                new_entries = {}
                for o in rows:
                    new_entries[o["tag"]] = o["component"]
                if len(rows) == len(todo):
                    for raw_t, o in zip(todo, rows):
                        new_entries.setdefault(raw_t, o["component"])
                known.update(new_entries)
                overlay_known.update(new_entries)
            if new_entries and os.environ.get("COMFYVIEW_READONLY_CACHE", "").strip() != "1":
                overlay_dir = os.path.dirname(os.path.abspath(overlay_path))
                try:
                    os.makedirs(overlay_dir, exist_ok=True)
                    fd, tmp_cache = tempfile.mkstemp(prefix=".lexicon_components_", suffix=".json.tmp", dir=overlay_dir)
                    try:
                        with os.fdopen(fd, "w", encoding="utf-8") as fh:
                            json.dump(overlay_known, fh, ensure_ascii=False)
                        os.replace(tmp_cache, overlay_path)
                    except OSError:
                        try:
                            os.unlink(tmp_cache)
                        except OSError:
                            pass
                except OSError:
                    pass
        else:
            for t in todo:
                known.setdefault(t, "unclassified")
    return known


class Facets:
    def __init__(self, vocab):
        from body import BACK_VIEW, DISPLACED, FRAME_OUT, LOOK_BACK, UNWORN_ASIDE, region_of, states_of
        from hand_load import load_of
        from hierarchy import is_identity, track_of
        from plausible import is_place
        roles = json.load(open(os.path.join(HERE, "roles.json"), encoding="utf-8"))["roles"]
        comp = components(vocab)
        groups = json.load(open(os.path.join(HERE, "groups.json"), encoding="utf-8"))["tags"]
        self.of = {}
        for t in vocab:
            f = set()
            r = roles.get(t)
            if r:
                f.add("role:" + r["role"])
                f.add("comp:" + r["component"])
            c = comp.get(t)
            if c:
                f.add("comp:" + c)
            k = track_of(t)
            if k:
                f.add("track:" + k)
            if t in CLIMAX:
                f.add("track:climax")
            if explicit(t):
                f.add("explicit")
            reg = region_of(t)
            if reg:
                f.add("region:" + reg)
            for kind, _ in states_of(t):
                f.add("state:" + kind.split(":")[0] if kind.startswith("wear:") else "state:" + kind)
            if t in FRAME_OUT or t in BACK_VIEW or t in LOOK_BACK:
                f.add("camera")
            if is_place(t):
                f.add("tpo")
            if load_of(t):
                f.add("hands")
            if is_identity(t):
                f.add("identity")
            if t in DISPLACED or t in UNWORN_ASIDE:
                f.add("undress")
            for g, _ in groups.get(t.replace(" ", "_"), []) + groups.get(t, []):
                f.add("group:" + g.replace("tag group:", ""))
            self.of[t] = frozenset(f)

    def __call__(self, t):
        return self.of.get(t, frozenset())


# A tree: its steps in order, each a test on a tag's facets. A tag's step is the first it passes.
def _is(*keys):
    return lambda f: any(k in f for k in keys)


def _char(f):
    return ("comp:character" in f or "identity" in f) and not any(k.startswith("track:") for k in f) \
        and "role:male" not in f


TREES = {
    "sfw": [("her", _char),
            ("camera", _is("camera", "comp:composition")),
            ("tpo", _is("tpo", "state:surface")),
            ("doing", _is("state:posture", "state:lean", "comp:pose", "comp:action", "hands", "role:act")),
            ("wearing", _is("comp:clothing", "state:wear", "state:top", "state:bottom", "comp:exposure")),
            ("face", _is("comp:expression", "role:emotion", "state:eyes", "state:mouth")),
            ("accessory", _is("comp:accessory")),
            ("rest", lambda f: True)],
    "nsfw": [("her", _char),
             # the place first, so the act happens somewhere (and stays there through a sequence)
             ("tpo", _is("tpo", "state:surface")),
             ("act", lambda f: "role:act" in f or ("explicit" in f and ("comp:action" in f or "state:position" in f
                                                                         or "group:sex acts" in f))),
             ("him", _is("role:male")),
             ("wearing", lambda f: "undress" not in f and _is("comp:clothing", "state:wear", "state:top", "state:bottom")(f)),
             # how far the outfit is moved or off: regrown with the stage, the outfit itself stays
             ("undress", _is("undress")),
             ("camera", _is("camera", "comp:composition")),
             ("states", lambda f: any(k.startswith("track:") for k in f)),
             ("shown", _is("role:depiction", "comp:exposure", "explicit")),
             ("face", _is("comp:expression", "role:emotion", "state:eyes", "state:mouth")),
             ("pose", _is("state:posture", "state:lean", "comp:pose", "comp:action", "hands")),
             ("accessory", _is("comp:accessory")),
             ("rest", lambda f: True)],
}


def step_of(tree, f):
    for k, (name, test) in enumerate(TREES[tree]):
        if test(f):
            return k
    return len(TREES[tree]) - 1


# ------------------------------------------------------------------------------------------ generator
def tag_screening_lines():
    from multicast import library
    from plausible import REFERENCE
    return library(only=REFERENCE)


class TreeGen:
    def __init__(self, rng, cast="pair"):
        from compat import Compat
        from hierarchy import parents_of, stage_ratios
        self.rng, self.cast = rng, cast
        solo, pair = tag_screening_lines()
        lines = pair if cast == "pair" else solo
        self.base = PAIR_BASE if cast == "pair" else SOLO_BASE
        by = {"sfw": [], "nsfw": []}
        for T in lines:
            by[rating(T)].append([t for t in T if t not in CAST])
        # a tree with few lines of its own cast borrows the other cast's of the same rating for what it may
        # draw (a girl-and-boy SFW scene has 2% of the pair lines); the template is always its own cast's
        other = solo if cast == "pair" else pair
        borrow = {"sfw": [], "nsfw": []}
        for T in other:
            borrow[rating(T)].append([t for t in T if t not in CAST and not (cast == "solo" and "1boy" in T)])
        self.share = {k: len(v) / max(len(lines), 1) for k, v in by.items()}
        n_all = collections.Counter(t for v in list(by.values()) + list(borrow.values()) for T in v for t in set(T))
        vocab = sorted(t for t, c in n_all.items() if c >= 3)
        self.vocab, self.idx = vocab, {t: i for i, t in enumerate(vocab)}
        self.fac = Facets(vocab)
        self.compat = Compat()
        V = len(vocab)
        cmap = np.array([self.compat.ix.get(t, -1) for t in vocab])
        U = np.zeros((V, self.compat.U.shape[1]), np.float32)
        b = np.zeros(V, np.float32)
        U[cmap >= 0], b[cmap >= 0] = self.compat.U[cmap[cmap >= 0]], self.compat.b[cmap[cmap >= 0]]
        self.U, self.b = U, b
        self.trees = {}
        for rt in ("sfw", "nsfw"):
            own = by[rt]
            draw = own + (borrow[rt] if len(own) < 2000 else [])
            if not own:
                continue
            self.trees[rt] = self._tree(rt, own, draw, parents_of, stage_ratios)
        # the loop's proven causes
        from finalize import program
        self.banned, self.apart = set(), []
        for p in program():
            w, tree = p.get("when") or {"a": [p["site"][0]], "b": [p["site"][1]]}, p["tree"]
            if tree.get("do") == "drop" and p["site"][0] == p["site"][1]:
                self.banned |= set(tree["tags"])
            elif tree.get("do") == "drop":
                self.apart.append((set(w["a"]), set(w["b"])))
        self.male = np.array(["role:male" in self.fac(t) for t in vocab])
        from body import parts_of
        parts = [parts_of(t) for t in vocab]
        his = lambda k: k in ("top", "bottom", "face") or k.startswith("wear:")
        self.body_states = [[x for x in st if not (his(x[0]) and self.male[i])] for i, (_, st) in enumerate(parts)]
        self.consumer = np.array([bool(p) or bool(st) for (p, _), st in zip(parts, self.body_states)])
        self.climax = np.array([t in CLIMAX for t in vocab])
        # the act a sex scene is about: a penetration or an oral act (its genitals, body.EXACT) or a position
        from body import EXACT, STATES
        pos = lambda t: (STATES.get(t) or ("",))[0] == "position"
        self.main_act = np.array([bool(set(EXACT.get(t, {})) & GENITAL) or pos(t) for t in vocab])
        from hierarchy import track_of
        self.cum = np.array([track_of(t) == "cum" for t in vocab])
        from plausible import get as plaus
        self.floor = plaus().floor_tag
        # names and works (Danbooru's characters and copyrights, and a cosplay of one) come only with her block
        from genders import danbooru_dict
        cat, _ = danbooru_dict()
        self.named = np.array([cat.get(t.replace(" ", "_"), cat.get(t)) in (3, 4) or "(cosplay)" in t for t in vocab])
        # (drawing-error words never reach the vocabulary: multicast.library strips them, tag_policy.py)
        self.banned_mask = np.array([t in self.banned for t in vocab]) | self.named

    def _tree(self, rt, own, draw, parents_of, stage_ratios):
        from body import BACK_VIEW, BARE_BOTH, BARE_BOTTOM, BARE_TOP, FRAME_OUT, line_states
        from plausible import is_place
        from scipy.sparse import csr_matrix
        V = len(self.vocab)
        ix = self.idx
        r, c = [], []
        for k, T in enumerate(draw):
            for t in set(T):
                if t in ix:
                    r.append(k)
                    c.append(ix[t])
        X = csr_matrix((np.ones(len(r), np.float32), (r, c)), shape=(len(draw), V))
        C = (X.T @ X).tocsr()
        f = np.asarray(X.sum(0)).ravel().astype(np.float64)
        steps = np.array([step_of(rt, self.fac(t)) for t in self.vocab])
        tr = {"C": C, "f": f, "N": float(len(draw)), "steps": steps, "names": [s for s, _ in TREES[rt]]}
        # templates: each own line's count per step, and its decisions
        tr["profiles"] = [collections.Counter(int(steps[ix[t]]) for t in T if t in ix) for T in own]
        tr["lines"] = own
        tr["dress"] = [line_states(T) for T in own]
        bare = BARE_BOTH | BARE_TOP | BARE_BOTTOM
        first = lambda T, test: next((ix[t] for t in T if t in ix and test(t)), None)
        tr["decided"] = [[first(T, lambda t: t in FRAME_OUT), first(T, lambda t: t in BACK_VIEW),
                          first(T, lambda t: t in bare), first(T, is_place)] for T in own]
        tr["look"] = ["looking back" in T for T in own]
        # her: the character tags of a line, whole
        char = int([k for k, (s, _) in enumerate(TREES[rt]) if s == "her"][0])
        seen, blocks = set(), []
        for T in own:
            blk = tuple(sorted({ix[t] for t in T if t in ix and steps[ix[t]] == char}))
            if blk and blk not in seen:
                seen.add(blk)
                blocks.append(blk)
        tr["blocks"], tr["char_step"] = blocks, char
        # coarse to fine, within the tree's order
        tr["children"] = collections.defaultdict(list)
        tr["n_parents"] = np.zeros(V, np.int32)
        for t, ps in parents_of(self.vocab, draw, skip=CAST).items():
            for q in ps:
                if q in ix and steps[ix[q]] <= steps[ix[t]]:
                    tr["children"][ix[q]].append(ix[t])
                    tr["n_parents"][ix[t]] += 1
        if rt == "nsfw":
            from hierarchy import line_stage
            ratios, _ = stage_ratios(own)
            lr = np.ones((V, 5), np.float32)
            for t, rr in ratios.items():
                if t in ix:
                    lr[ix[t]] = rr
            for t in CLIMAX:
                if t in ix:
                    lr[ix[t]] = lr[ix[t]] * np.array(CLIMAX_PRIOR, np.float32)
            tr["stage_lr"] = lr
            tr["line_stages"] = [x for x in (line_stage(T) for T in own) if x is not None]
            tr["staged_share"] = len(tr["line_stages"]) / max(len(own), 1)
        return tr

    # one column of compatibility: every tag against tag i, in tree `tr`
    def column(self, tr, i):
        c = tr["C"][i].toarray().ravel()          # symmetric: the row is the column
        e = tr["f"] * tr["f"][i] / tr["N"]
        ev = np.log((c + 0.5) / (e + 0.5))
        w = (c + e) / (c + e + 3.0)
        guess = self.U @ self.U[i] + self.b + self.b[i] + self.compat.g0
        known = np.abs(self.U[i]).sum() > 0
        return w * ev + (1 - w) * (guess if known else 0.0)

    def one(self, rt=None, stage="draw", keep=(), only=None, force=None, template=None, dress=None, seq=False):
        rng = self.rng
        from body import TOYS, add, capacity, fits, SLOT_WEAR, WARDROBE_SLOTS
        if rt is None:
            rt = "nsfw" if rng.random() < self.share.get("nsfw", 0) else "sfw"
            if rt not in self.trees:
                rt = next(iter(self.trees))
        tr = self.trees[rt]
        r = template if template is not None else rng.randrange(len(tr["profiles"]))
        prof = tr["profiles"][r]
        self.last = {"rt": rt, "template": r}
        if rt != "nsfw":
            stage = None
        elif stage == "draw":
            stage = tr["line_stages"][rng.randrange(len(tr["line_stages"]))] if rng.random() < tr["staged_share"] else None
        V = len(self.vocab)
        cap = capacity(self.base)
        if self.cast == "pair":
            cap.update(dict(top=1, bottom=1, wardrobe=WARDROBE_SLOTS, **{"wear:" + k: 1 for k in SLOT_WEAR}))
        if rt == "nsfw":
            cap["wardrobe"] = NSFW_WARDROBE
        used, states = {}, {k: set(v) for k, v in (dress if dress is not None else tr["dress"][r]).items()}
        chosen, total, clash = [], np.zeros(V), np.zeros(V, bool)
        missing = tr["n_parents"].copy()
        taken = collections.Counter()

        def take(i):
            nonlocal total, cap, clash
            chosen.append(i)
            for ch in tr["children"].get(i, ()):
                missing[ch] -= 1
            add(used, states, self.vocab[i], st=self.body_states[i])
            if TOYS.search(self.vocab[i]):
                cap = capacity(self.base + [self.vocab[j] for j in chosen])
            col = self.column(tr, i)
            total = total + col
            clash |= col < VETO
            for a, b in self.apart:
                if self.vocab[i] in a:
                    for t in b:
                        if t in self.idx:
                            clash[self.idx[t]] = True
                if self.vocab[i] in b:
                    for t in a:
                        if t in self.idx:
                            clash[self.idx[t]] = True
            taken[int(tr["steps"][i])] += 1

        def ok(i):
            return not self.consumer[i] or fits(used, states, self.vocab[i], cap, st=self.body_states[i])

        def pick(step, k):
            cand = np.nonzero(tr["steps"] == step)[0]
            for _ in range(k):
                if not len(cand):
                    return
                w = tr["f"][cand].copy()
                if chosen:
                    w = w * np.exp(np.clip(total[cand] / len(chosen) / T, -30, 30))
                w[np.isin(cand, chosen)] = 0
                w[missing[cand] > 0] = 0
                w[self.banned_mask[cand]] = 0
                if stage is not None and stage < (3 if seq else 2):
                    # no cum before the climax (2026-10-12: the v2 round drew `cum` in 33% of its sex frames
                    # and rare cum tags, whose stage the library hardly tells, before and during foreplay); a
                    # single prompt may show sex after a first climax, a sequence's sex frame comes before it
                    w[self.cum[cand]] = 0
                if stage is not None:
                    lo = int(np.floor(stage))
                    hi, fr = min(lo + 1, 4), stage - lo
                    lr = tr["stage_lr"][cand]
                    w = w * ((1 - fr) * lr[:, lo] + fr * lr[:, hi])
                if (w * ~clash[cand]).sum() > 0:
                    w = w * ~clash[cand]
                if len(chosen) >= CONTEXT:
                    low = (total[cand] / len(chosen) < self.floor) & (w > 0)
                    if (w * ~low).sum() > 0:
                        w = w * ~low
                for j in np.nonzero((w > 0) & self.consumer[cand])[0]:
                    if not ok(cand[j]):
                        w[j] = 0
                if w.sum() <= 0:
                    return
                take(int(cand[np.searchsorted(np.cumsum(w), rng.random() * w.sum())]))

        for i in keep:
            if i not in chosen:
                take(i)
        order = range(len(tr["names"]))
        for step in order:
            if only is not None and tr["names"][step] not in only:
                continue
            if step == tr["char_step"]:
                if not any(int(tr["steps"][i]) == step for i in chosen):
                    for i in tr["blocks"][rng.randrange(len(tr["blocks"]))]:
                        if i not in chosen:
                            take(i)
                continue
            # the template's own decision for this step comes first: its frame, view, bare tag, place
            if template is None or only is None:
                for i in tr["decided"][r]:
                    if i is not None and int(tr["steps"][i]) == step and i not in chosen and ok(i) \
                            and self.vocab[i] not in self.banned:
                        take(i)
            if force is not None and int(tr["steps"][force]) == step and force not in chosen:
                take(force)
            k = max(prof.get(step, 0) - taken[step], 0)
            if seq and tr["names"][step] == "act":
                k = min(k, SEQ_ACTS)    # one moment a frame: the act and at most two beside it
            if seq and stage is not None and stage >= 1 and tr["names"][step] == "undress" and k == 0 \
                    and "covered" in states.get("top", set()) | states.get("bottom", set()):
                k = 1                  # a sequence in clothes moves them once the touching starts
            pick(step, k)
        return self.base + [self.vocab[i] for i in chosen]

    def plausible_one(self, **kw):
        """Drawn again until the whole prompt is within the library's range (the best of TRIES otherwise)."""
        from plausible import get as plaus
        P = plaus()
        best, best_fit = None, None
        for _ in range(TRIES):
            out = self.one(**kw)
            x = P.fit(out)
            if x is None or (x[0] >= P.floor_mean and x[1] >= P.floor_tag):
                return out
            if best is None or x[0] + x[1] > best_fit:
                best, best_fit, keep = out, x[0] + x[1], dict(self.last)
        self.last = keep
        return best

    def make(self, n):
        """n prompts through the recombiner's rules, nothing swapped (as PairGen.make and ProcGen.make)."""
        from autoloop_real import DISLIKE_WORDS, LAB
        lines = [", ".join(self.plausible_one()) for _ in range(n)]
        with tempfile.TemporaryDirectory() as tmp:
            src, opts, out = (os.path.join(tmp, x) for x in ("p.txt", "o.json", "p.jsonl"))
            open(src, "w", encoding="utf-8").write("\n".join(lines))
            json.dump({"count": n, "seed": self.rng.randrange(1 << 30), "vary": [], "conflictsEnabled": True,
                       "dedupeCorpus": False, "keepQuality": False, "excludeContains": DISLIKE_WORDS,
                       "excludeExceptions": [":|"]}, open(opts, "w", encoding="utf-8"))
            subprocess.run([LAB, "--recombine", src, opts, out], check=True, stdout=subprocess.DEVNULL)
            ruled = [json.loads(l)["text"] for l in open(out, encoding="utf-8")]
        if self.cast == "pair":
            from multicast import ported
            ruled = [", ".join(ported(l.split(", "))) for l in ruled]
        return lines, ruled

    def sequence(self, frames=(0, 1, 2, 3, 4), template=None):
        """One NSFW scene as a run of pictures: her, him, the place, the camera and the clothes decided once;
        the act, the states, what is shown and her face regrown at each stage; a state carried on while the
        tree's lines still write it at the next stage."""
        from hierarchy import STAGE_ANCHORS, CARRY_AT
        tr = self.trees["nsfw"]

        def anchor(st, where=None):
            if st != int(st):
                return None              # between two stages: the lean alone, no stage's own tag forced
            c = [self.idx[t] for t in STAGE_ANCHORS[int(st)] if t in self.idx]
            # the climax where the act is (`cum in pussy` for vaginal sex, not `cum in ass`)
            if where and [i for i in c if where in self.vocab[i]]:
                c = [i for i in c if where in self.vocab[i]]
            w = np.array([tr["f"][i] for i in c])
            return c[int(np.searchsorted(np.cumsum(w), self.rng.random() * w.sum()))] if c and w.sum() else None
        first = self.one("nsfw", stage=frames[0], force=anchor(frames[0]), seq=True, template=template)
        r = self.last["template"]
        # the pose goes with the act (a position is a posture), so it is regrown with it
        regrow = {"act", "undress", "states", "shown", "face", "pose"}
        names = tr["names"]
        staged = lambda i: tr["stage_lr"][i].max() >= STAGED
        kept = [self.idx[t] for t in first if t in self.idx and names[int(tr["steps"][self.idx[t]])] not in regrow
                and not staged(self.idx[t])]
        out, prev = [first], first
        main = []          # the sex act and its position, chosen once at the first sex frame, held to the climax
        where = None
        from body import EXACT
        for st in frames[1:]:
            # a state carries on, and so does a stage-bound tag of a step that is not regrown (`erection`, his),
            # while the tree's lines still write it at this stage
            carry = [self.idx[t] for t in prev if t in self.idx
                     and (names[int(tr["steps"][self.idx[t]])] == "states"
                          or (staged(self.idx[t]) and names[int(tr["steps"][self.idx[t]])] not in regrow))
                     and tr["stage_lr"][self.idx[t], int(round(st))] >= CARRY_AT]
            hold = main if 2 <= st < 4 else []
            prev = self.one("nsfw", stage=st, keep=kept + carry + hold, only=regrow,
                            force=anchor(st, where) if (not hold or st >= 3) else None, template=r, seq=True)
            if st >= 2 and not main:
                # the act step's tags of the first sex frame (`sex`, `vaginal`, a position), held as they were
                main = [self.idx[t] for t in prev if t in self.idx and (self.main_act[self.idx[t]]
                        or names[int(tr["steps"][self.idx[t]])] == "act")]
                parts = {p for i in main for p in EXACT.get(self.vocab[i], {})}
                where = "pussy" if "vagina" in parts else "ass" if "anus" in parts else "mouth" if "girl mouth" in parts \
                    else None
            out.append(prev)
        return out


# --------------------------------------------------------------------------------------------- tools
def sample(args):
    g = TreeGen(random.Random(args.seed), args.cast)
    for _ in range(args.n):
        T = g.one()
        print(f"[{g.last['rt']}] {', '.join(T)}\n")


def check(args):
    import body
    from finalize import finalize
    from plausible import get as plaus
    g = TreeGen(random.Random(args.seed), args.cast)
    P = plaus()
    out = [g.plausible_one() for _ in range(args.n)]
    rts = collections.Counter()
    L, over, fin, below = [], 0, 0, 0
    for T in out:
        L.append(len(T))
        over += body.over(T)
        fin += finalize(T) != T
        below += not P.plausible(T)
    print(f"{args.cast}: {args.n} prompts; length p10/p50/p90 {np.percentile(L, 10):.0f}/{np.percentile(L, 50):.0f}/"
          f"{np.percentile(L, 90):.0f}; over the body budget {over}; changed by finalize {fin}; below the plausibility "
          f"floor {below / args.n:.2f}")
    # novelty: pairs the tag-screening lines never wrote
    solo, pair = tag_screening_lines()
    seen = set()
    for T in (pair if args.cast == "pair" else solo):
        S = sorted(set(T) - CAST)
        for a in range(len(S)):
            for b in range(a + 1, len(S)):
                seen.add((S[a], S[b]))
    pairs = new = 0
    for T in out:
        S = sorted(set(T) - CAST)
        for a in range(len(S)):
            for b in range(a + 1, len(S)):
                pairs += 1
                new += (S[a], S[b]) not in seen
    print(f"   pairs never written together in tag screening: {new / pairs:.3f}")
    for k in range(4):
        print("  ", ", ".join(out[k]))


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["sample", "check"])
    ap.add_argument("--cast", default="pair")
    ap.add_argument("--n", type=int, default=12)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    {"sample": sample, "check": check}[a.cmd](a)
