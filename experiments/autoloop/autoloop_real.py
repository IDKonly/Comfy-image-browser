"""The self-improving rule loop on the real pipeline: the recombiner's prompts, ComfyUI, the tagger.

`autoloop_core.Loop` decides; this gives it a world to decide about and keeps it alive for a week.

- Prompts: the library's one-girl-and-nobody-else lines through the preference lab's recombiner with
  the app's saved Recombiner settings, made 3,000 at a time. "production" draws one at random;
  "tempered" leans toward prompts with rare tags (weight = mean of tag frequency ^ -0.3), where new
  combinations live; a forced pair takes a prompt with both tags, or one with either and adds the other.
- Renders: the screening workflow (`auto_screen.build`: rule node bypassed, so the loop's program is
  the only rule layer after the recombiner's own), one seed per block for every action of the block.
  Renders are deterministic, so a final prompt already rendered on a seed is not rendered again.
- Judge: V = 0 when the tagger sees a sheet of views or a second girl (>= 0.35), grounded on the
  rounds the user sorted (split views 109/113 trashed, second girl 5/5; other people only and
  solo < .5 alone were not failures). F = 1 - (requested tags the program dropped + reliable requested
  tags the tagger did not see) / requested tags; reliable = seen in >= 70% of the user's kept pictures.
- Canary: every 500 renders two fixed prompts on fixed seeds; a different picture means the model,
  ComfyUI or the drivers changed, and the loop starts a new epoch.
- State: pickled after every tick (written aside, then swapped in), so a run stopped any way at all
  resumes where it was. `stop` in the run folder ends it after the tick in flight.

Run with ComfyUI's own Python (onnxruntime, numpy, scipy, sklearn):

    python_embeded\\python.exe autoloop_real.py prepare [--name NAME]
    python_embeded\\python.exe autoloop_real.py run [--name NAME] [--days 7]
    python_embeded\\python.exe autoloop_real.py report [--name NAME]
    python_embeded\\python.exe autoloop_real.py stop [--name NAME]
"""
import argparse
import collections
import datetime
import hashlib
import html
import json
import math
import os
import pickle
import random
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
SRC = os.path.normpath(os.path.join(HERE, "..", "py"))
sys.path.insert(0, HERE)
sys.path.insert(0, SRC)
import auto_screen  # noqa: E402
from autoloop_core import KEEP, Loop, act, depth, leaves, show  # noqa: E402
from autoloop_human import HumanTrack  # noqa: E402
from autoloop_hazard import HazardTrack  # noqa: E402
from autoloop_proc import ProcGen  # noqa: E402
from library_conflicts import someone_else  # noqa: E402

APPDATA = os.path.join(os.environ.get("APPDATA", ""), "com.kill9.comfyview")
LAB_ROOT = os.path.join(APPDATA, "preference-lab")
REQUESTS = os.path.join(LAB_ROOT, "solo", "requests.jsonl")
RUNS = os.path.join(LAB_ROOT, "autoloop")
COMFY = r"E:\ComfyUI_windows_portable_nvidia"
OUTPUT = os.path.join(COMFY, "ComfyUI", "output")
URL = "http://127.0.0.1:8188"
def _resolve_lab_bin() -> str:
    exe_gpui = "comfyview-gpui.exe" if os.name == "nt" else "comfyview-gpui"
    repo_root = os.path.normpath(os.path.join(SRC, "..", ".."))
    cands = []
    for env_key in ("COMFYVIEW_LEXICON_BIN", "COMFYVIEW_LAB_BIN"):
        val = os.environ.get(env_key, "").strip()
        if val:
            cands.append(val)
    cands.extend([
        os.path.join(repo_root, exe_gpui),
        os.path.normpath(os.path.join(repo_root, "..", exe_gpui)),
    ])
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
        os.path.join(repo_root, "target", "release", exe_gpui),
        os.path.join(repo_root, "target", "debug", exe_gpui),
        os.path.normpath(os.path.join(SRC, "..", "preference-lab", "target", "release", "preference-lab.exe")),
    ])
    for cand in cands:
        if cand and os.path.isfile(cand):
            return cand
    return cands[-1]


LAB = _resolve_lab_bin()
TAGGER_CSV = os.path.join(COMFY, "ComfyUI", "custom_nodes", "comfyui-wd14-tagger", "models",
                          "wd-eva02-large-tagger-v3.csv")
# The template every screening round has rendered with since 2026-10-03.
TEMPLATE_ROUND = os.path.join(LAB_ROOT, "rounds", "2026-10-05_131849_e21344629dfdbb8f")
# Rounds the user sorted, for the reliable tags.
SORTED_ROUNDS = ["2026-10-03_024653_8cec3fcda8602205", "2026-10-04_202229_926cb78dae6f44a7",
                 "2026-10-05_022337_a4ae77d724aca3ba"]
WIDTH, HEIGHT = 1152, 896
SEEN = 0.5296
JUDGE_AT = 0.35
SECOND_GIRL = ["2girls", "3girls", "multiple_girls"]
# Danbooru `split` is the gymnastic pose, not a split picture, so it is not here.
VIEWS = ["multiple_views", "split_screen", "comic", "2koma", "4koma", "reference_sheet", "collage", "multiple_persona"]
CUES = ["solo", "indoors", "outdoors"]
# Placebo tags: small jewellery, `bracelet` measured inert in the candidate round.
INERT = ["bracelet", "earrings", "necklace", "ring", "anklet", "wristwatch"]
DISCOVER_WIDTH = 2000          # the most common tags; discovery looks at pairs among these
POOL = 3000
# Tag families (families.json, EmbeddingGemma 2 + k-means over the Danbooru general tags): ids from
# FAM up stand for a family, so they never meet a tag's id.
FAM = 1_000_000_000
# How a prompt was made: ids from MODE up, one per generation mode, carried in the prompt's tag list
# so discovery can adjust for it; never rendered, never a feature of a tree, never proposed.
MODE = 2_000_000_000
# The recombiner's options mixed (user, 2026-10-07): each refill makes this share of the pool per mode.
MODES = [
    ("app settings", 0.30, {}),
    ("character, expression and pose", 0.15, {"vary": ["character", "expression", "pose"]}),
    ("outfit by slot", 0.20, {"vary": ["character", "clothing"], "outfitPieces": True}),
    ("scene swap", 0.15, {"vary": ["composition", "concept"]}),
    ("wildcard-like", 0.20, {"vary": ["character", "expression", "pose", "action", "clothing", "accessory",
                                      "composition", "concept"], "independentDonors": True}),
    ("wildcard with exposure", 0.0, {"vary": ["character", "expression", "pose", "action", "clothing", "accessory",
                                              "exposure", "composition", "concept"], "independentDonors": True}),
    ("procedural", 0.0, {"procedural": True}),
    # One girl and one boy (tools/multicast PairGen), in the same loop (user, 2026-10-09): the same
    # discovery, tests and program, so what either kind of prompt teaches serves both. The judge is the
    # same: a second girl or a split picture fails (the grounding round: the view tags caught the user's
    # trash at precision 0.87, recall 0.82; a count of boys did not, so boys are not judged).
    ("pair: 1girl+1boy", 0.0, {"pair": True}),
]
PROC_MODE = [m[0] for m in MODES].index("procedural")
PAIR_MODE = [m[0] for m in MODES].index("pair: 1girl+1boy")
# A fixed share of the explore/test mix for pair prompts: they fail far more often (30% in the
# grounding round) and would otherwise take nearly all of it from the leaning toward TARGET_FAIL.
PAIR_SHARE = 0.35
# Pair pictures are kept apart from the solo ones (user, 2026-10-08: "다인원은 따로 폴더")
PAIR_FOLDER = "auto screening/multicast/week1"
# The procedural mode's temperature follows its own recent failure rate toward TARGET_FAIL.
PROC_T = (1.0, 0.25, 6.0)          # start, min, max
# Exploring and testing want failures to learn from (user, 2026-10-08): their prompts are drawn from the
# modes in the mix whose observed failure rate comes nearest TARGET_FAIL (every mode keeps MIN_SHARE).
# Monitoring keeps to the app's own settings (mode 0), so the success it tracks stays the real one.
TARGET_FAIL = 0.25
MIN_SHARE = 0.05
BASELINE_PER_REFILL = 600
# ComfyUI can slip into a state where a picture takes 68 s instead of 15 (2026-10-06 02:22, end of the
# view round, VRAM 5.6 of 12 GB free); unloading its models through /free brought 15 s back. So when
# the median of the last 8 pictures is over SLOW seconds, /free is called, at most once an hour.
SLOW = 40.0
# `speech bubble` left the list (user, 2026-10-12: a speech bubble or a sound effect is drawn in the scene, as a
# moan is; tools/multicast/tag_policy.py)
DISLIKE_WORDS = ["inset", "program", "software", "text", "censor", "censored", "watermark", "logo",
                 "signature", "artist name", "web address", "patreon", "twitter username", "copyright"]


def tags_of(text):
    out = []
    for t in text.split(","):
        t = t.strip().lower()
        if t and t not in out:
            out.append(t)
    return out


DANBOORU_CSV = os.path.join(APPDATA, "tags", "danbooru.csv")
# Prompts written in descriptive phrases ("soft glam makeup", "taupe silk wrap blouse") come from a
# separately kept prompt list, not the Danbooru-tag library; the user (2026-10-07) had them left out.
# Three or more tags that are neither a Danbooru tag nor an alias of one marks such a prompt.
DESCRIPTIVE_AT = 3
_DEFAULT_DANBOORU_CSV = DANBOORU_CSV
_DANBOORU = None
_DANBOORU_KEY = None


def _danbooru_csv_path():
    if DANBOORU_CSV != _DEFAULT_DANBOORU_CSV:
        return DANBOORU_CSV
    try:
        from v3.store import resolve_danbooru_csv_path
        resolved = resolve_danbooru_csv_path()
        if resolved:
            return resolved
    except Exception:
        pass
    app_data = os.environ.get("COMFYVIEW_APP_DATA_DIR", "").strip()
    appdata = os.environ.get("APPDATA", "").strip()
    if app_data:
        same_as_roaming = bool(
            appdata
            and os.path.normcase(os.path.abspath(app_data)) == os.path.normcase(os.path.abspath(appdata))
            and os.path.basename(os.path.normpath(app_data)).lower() != "com.kill9.comfyview"
        )
        eff_app = app_data if not same_as_roaming else os.path.join(appdata, "com.kill9.comfyview")
    elif appdata:
        eff_app = os.path.join(appdata, "com.kill9.comfyview")
    else:
        eff_app = ""
    cands = []
    if eff_app:
        cands.append(os.path.join(eff_app, "tags", "danbooru.csv"))
    env_csv = os.environ.get("COMFYVIEW_BUNDLED_DANBOORU_CSV", "").strip()
    if env_csv:
        cands.append(env_csv)
    lex_bin = os.environ.get("COMFYVIEW_LEXICON_BIN", "").strip()
    if lex_bin:
        exe_dir = os.path.dirname(lex_bin)
        cands.append(os.path.join(exe_dir, "ai-composer", "tags", "danbooru.csv"))
        cands.append(os.path.join(exe_dir, "tags", "danbooru.csv"))
    if eff_app:
        cands.append(os.path.join(eff_app, "ai-composer", "tags", "danbooru.csv"))
    tools_dir = os.environ.get("COMFYVIEW_TOOLS_DIR", "").strip() or os.path.normpath(os.path.join(HERE, "..", "..", "tools"))
    cands.append(os.path.join(tools_dir, "v3", "kb", "danbooru.csv"))
    for p in cands:
        if p and os.path.isfile(p):
            return p
    return cands[0] if cands else ""


def danbooru_names():
    global _DANBOORU, _DANBOORU_KEY
    csv_path = _danbooru_csv_path()
    if not csv_path or not os.path.isfile(csv_path):
        return set()
    try:
        mtime = os.path.getmtime(csv_path)
    except OSError:
        return set()
    key = (csv_path, mtime)
    if _DANBOORU is None or _DANBOORU_KEY != key:
        import csv
        names = set()
        with open(csv_path, encoding="utf-8", errors="replace") as f:
            for row in csv.reader(f):
                if row:
                    names.add(row[0].strip().lower().replace("_", " "))
                    if len(row) > 3:
                        names.update(a.strip().lower().replace("_", " ") for a in row[3].split(",") if a.strip())
        _DANBOORU = names
        _DANBOORU_KEY = key
    return _DANBOORU


def descriptive(tags):
    names = danbooru_names()
    return sum(1 for t in tags if t not in names) >= DESCRIPTIVE_AT


def alone(tags):
    return "1girl" in tags and not someone_else({t.replace(" ", "_") for t in tags})


_DEFECT = None


def is_defect(tag):
    global _DEFECT
    if _DEFECT is None:
        sys.path.insert(0, os.path.join(HERE, "..", "multicast"))
        from tag_policy import is_defect as defect
        _DEFECT = defect
    return _DEFECT(tag)


def library_lines(only=None):
    lines = set()
    for line in open(REQUESTS, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        if only is not None and not only(o["file"]):
            continue
        if alone(o["tags"]):
            # drawing-error words never enter (tools/multicast/tag_policy.py)
            lines.add(", ".join(t for t in o["tags"] if not is_defect(t)))
    return sorted(lines)


def atomic_json(path, data):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False, indent=1)
    os.replace(tmp, path)


# ------------------------------------------------------------------------------------- the world

class RealWorld:
    """What the loop sees: tag ids, prompts, renders judged by the tagger."""

    def __init__(self, run, rng):
        self.run = run
        self.rng = rng
        meta = json.load(open(os.path.join(run, "meta.json"), encoding="utf-8"))
        self.meta = meta
        self.vocab = list(meta["vocab"])            # id -> tag; grows when the recombiner writes a new tag
        self.ids = {t: i for i, t in enumerate(self.vocab)}
        self.width = min(DISCOVER_WIDTH, len(meta["vocab"]))
        self.freq = meta["freq"]
        self.reliable = set(meta["reliable"])
        self.cue = [self.id(t) for t in CUES]
        self.inert = [self.id(t) for t in INERT]
        self.settings = meta["settings"]
        self.template = json.load(open(os.path.join(run, "template_api.json"), encoding="utf-8"))
        self.ui = json.load(open(os.path.join(run, "template_ui.json"), encoding="utf-8"))
        self.folder = f"auto screening/autoloop/{os.path.basename(run)}"
        self.saved = os.path.join(OUTPUT, *self.folder.split("/"))
        self.base_width = self.width
        self.fam_of, self.fam_members, self.fam_label = {}, collections.defaultdict(set), {}
        fam_path = os.path.join(run, "families.json")
        if os.path.exists(fam_path):
            fam = json.load(open(fam_path, encoding="utf-8"))
            for t, f in fam["of"].items():
                i = self.id(t)
                self.fam_of[i] = f
                self.fam_members[f].add(i)
            self.fam_label = {int(k): v for k, v in fam["names"].items()}
            self.width = self.base_width + fam["k"]
        self.fam_k = self.width - self.base_width
        self.width += len(MODES)
        self.mode_w = None
        self.register_fixes()
        self.cache = {}
        self.judge = None
        self.n = 0
        self.pace = collections.deque(maxlen=8)
        self.freed_at = 0.0
        self.log = open(os.path.join(run, "renders.jsonl"), "a", encoding="utf-8")

    # ids ------------------------------------------------------------------------------------------
    def id(self, tag):
        i = self.ids.get(tag)
        if i is None:
            i = self.ids[tag] = len(self.vocab)
            self.vocab.append(tag)
        return i

    def name(self, i):
        if i >= MODE:
            return f"[mode: {MODES[i - MODE][0]}]"
        if i >= FAM:
            return f"[family {i - FAM}: {self.fam_label.get(i - FAM, '')}]"
        return self.vocab[i] if 0 <= i < len(self.vocab) else f"#{i}"

    # Fixes tried against `hands spread` (user, 2026-10-08): what goes wrong there is a spread drawn
    # without the hands doing it, and clothing that should cover drawn oddly.
    HAND_FORM = {"spread pussy": "spreading own pussy", "spread anus": "spreading own anus", "spread ass": "spreading own ass"}
    COVER = ("panties", "skirt", "shorts", "pants", "swimsuit", "leotard", "pantyhose", "bikini", "bodysuit", "dress",
             "underwear", "thong", "buruma")
    OPENED = ("aside", "pull", "pulled", "lift", "lifted", "no panties", "bottomless", "nude", "naked", "removed", "down")

    def register_fixes(self):
        """The world's custom actions. Every tag is looked up by name when the action runs, never held as
        a number: the world is built before the run's saved vocabulary replaces its own, so a number
        taken here can name another tag later (2026-10-09: `clothes aside`, missing from the first
        vocabulary, was given an id that the saved one gave to another tag, then to `1boy`; 9 of batch
        5's 13 clothes-aside pictures had the wrong tag)."""
        import autoloop_core

        def hand_form(tags):
            swap = {self.id(a): self.id(b) for a, b in self.HAND_FORM.items()}
            out = []
            for t in tags:
                t = swap.get(t, t)
                if t not in out:
                    out.append(t)
            return out

        def covered(tags):
            names = [self.name(t) for t in tags if t < FAM]
            words = lambda n: n.split(" ")
            cov = any(w in self.COVER for n in names for w in words(n))
            opened = any(o in n for n in names for o in self.OPENED)
            return cov and not opened

        def clothes_aside(tags):
            if not covered(tags):
                return tags
            aside_p, aside_c = self.id("panties aside"), self.id("clothes aside")
            names = {self.name(t) for t in tags if t < FAM}
            cue = aside_p if any("panties" in n or "thong" in n for n in names) else aside_c
            return tags if cue in tags else tags + [cue]
        # hand budget (user, 2026-10-09): hand tags past two hands' worth dropped, in the order written
        from hand_load import budget

        def hand_budget(tags):
            names = [self.name(t) if t < FAM else None for t in tags]
            keep = set(budget([n for n in names if n is not None]))
            return [t for t, n in zip(tags, names) if n is None or n in keep]
        autoloop_core.CUSTOM["hand budget"] = hand_budget
        # body budget (user, 2026-10-09): what the cast's bodies can do at once (tools/multicast/body.py)
        sys.path.insert(0, os.path.join(HERE, "..", "multicast"))
        from body import repair as body_cut

        def body_budget(tags):
            """Tags past what the bodies can do dropped; a turn of the head written in where a back view
            shows a face (body.repair). Marks (families, the mode) stay where they are, at the end."""
            names = [self.name(t) if t < FAM else None for t in tags]
            have = {n: t for t, n in zip(tags, names) if n is not None}
            kept = body_cut([n for n in names if n is not None])
            return [have[n] if n in have else self.id(n) for n in kept] + [t for t, n in zip(tags, names) if n is None]
        autoloop_core.CUSTOM["body budget"] = body_budget
        # each repair rule on its own, for its own test (autoloop_hazard.RULE_TESTS); no budget after it
        from body import RULES

        def by_names(rule):
            def act(tags):
                names = [self.name(t) if t < FAM else None for t in tags]
                have = {n: t for t, n in zip(tags, names) if n is not None}
                done = rule([n for n in names if n is not None])
                return [have[n] if n in have else self.id(n) for n in done] + [t for t, n in zip(tags, names) if n is None]
            return act
        from autoloop_hazard import RULE, all_rules
        for name, rule in all_rules().items():
            autoloop_core.CUSTOM[RULE + name] = by_names(rule)
        autoloop_core.CUSTOM["spread hand form"] = hand_form
        autoloop_core.CUSTOM["spread clothes aside"] = clothes_aside
        self.fix_applies = {"spread hand form": lambda tags: hand_form(tags) != tags,
                            "spread clothes aside": covered}

    def members_of(self, i):
        return self.fam_members.get(i - FAM, set()) if i >= FAM else {i}

    def representative(self, members):
        """A member to write in when a prompt has none: drawn by how often the library uses it."""
        ms = sorted(members)
        w = np.array([max(self.freq.get(self.vocab[m], 1), 1) for m in ms], float)
        return ms[int(np.searchsorted(np.cumsum(w), self.rng.random() * w.sum()))] if ms else None

    # prompts --------------------------------------------------------------------------------------
    def mode_rates(self):
        """Each mode's failure rate so far on monitor and explore renders, with a weak prior at 20%."""
        n, f = collections.Counter(), collections.Counter()
        path = os.path.join(self.run, "renders.jsonl")
        if os.path.exists(path):
            names = {m[0]: k for k, m in enumerate(MODES)}
            for line in open(path, encoding="utf-8"):
                if '"mode"' not in line:
                    continue
                r = json.loads(line)
                k = names.get(r.get("mode"))
                if k is not None and r["task"] in ("monitor", "explore"):
                    n[k] += 1
                    f[k] += 1 - r["v"]
        return [(f[k] + 2) / (n[k] + 10) for k in range(len(MODES))], n

    def mode_weights(self):
        """Shares of the explore/test mix: MIN_SHARE each, the rest leaning toward the modes that fail
        most, as hard as it takes for the mix to fail at TARGET_FAIL (or as near as it can)."""
        rates, n = self.mode_rates()
        solo = [k for k in range(len(MODES)) if k != PAIR_MODE]
        r = np.array([rates[k] for k in solo])
        K = len(r)
        free = 1 - MIN_SHARE * K

        def mix(lam):
            e = np.exp(lam * (r - r.max()))
            return MIN_SHARE + free * e / e.sum()
        lo, hi = 0.0, 200.0
        if float(mix(hi) @ r) <= TARGET_FAIL:
            w = mix(hi)
        elif float(mix(lo) @ r) >= TARGET_FAIL:
            w = mix(lo)
        else:
            for _ in range(60):
                mid = (lo + hi) / 2
                lo, hi = (mid, hi) if float(mix(mid) @ r) < TARGET_FAIL else (lo, mid)
            w = mix(hi)
        full = np.zeros(len(MODES))
        full[solo] = w * (1 - PAIR_SHARE)
        full[PAIR_MODE] = PAIR_SHARE
        w = full
        r = np.array(rates)
        K = len(MODES)
        self.mode_w = w
        self.mode_note = {MODES[k][0]: {"rate": round(float(r[k]), 3), "renders": n[k], "share": round(float(w[k]), 3)}
                          for k in range(K)}
        return w

    def refill(self):
        """Fresh prompts from the recombiner: a baseline batch in the app's settings for monitoring,
        and the explore/test mix by `mode_weights`. Prompts are used once."""
        if not hasattr(self, "by_mode"):
            self.by_mode = collections.defaultdict(list)
        w = self.mode_weights()
        lines = library_lines()
        self.rng.shuffle(lines)
        tmp = tempfile.mkdtemp(prefix="autoloop-")
        src = os.path.join(tmp, "src.txt")
        open(src, "w", encoding="utf-8").write("\n".join(lines))
        s = self.settings
        for k, (_, _, over) in enumerate(MODES):
            want = round(POOL * w[k]) + (BASELINE_PER_REFILL if k == 0 else 0)
            if len(self.by_mode[k]) >= want:
                continue
            if over.get("pair") and getattr(self, "pair_v2", False):
                _, ruled = self.treegen("pair").make(max(100, want))      # v2, once its test proved it
                made = [tags_of(t) for t in ruled]
                fresh = [[self.id(t) for t in T] + [MODE + k] for T in made
                         if "1girl" in T and "1boy" in T and not descriptive(T)]
                self.rng.shuffle(fresh)
                self.by_mode[k] += fresh
                continue
            if over.get("pair"):
                g = self.pairgen()
                g.floor = bool(getattr(self, "pair_floor", False))     # the plausibility floor, once adopted
                g.length_weight = bool(getattr(self, "pair_length_weight", False))
                _, ruled = g.make(max(100, want), 1.0)
                made = [tags_of(t) for t in ruled]
                fresh = [[self.id(t) for t in T] + [MODE + k] for T in made
                         if "1girl" in T and "1boy" in T and not descriptive(T)]
                self.rng.shuffle(fresh)
                self.by_mode[k] += fresh
                continue
            if over.get("procedural"):
                proc = self.procgen()
                made = proc.make(max(100, want), self.proc_temperature(), s, DISLIKE_WORDS)
                fresh = [[self.id(t) for t in T] + [MODE + k] for T in made if alone(T) and not descriptive(T)]
                self.rng.shuffle(fresh)
                self.by_mode[k] += fresh
                continue
            opts, out = os.path.join(tmp, f"opts{k}.json"), os.path.join(tmp, f"out{k}.jsonl")
            o = {"count": max(100, want), "seed": self.rng.randrange(1 << 30), "vary": s.get("vary", []),
                 "pinPolicy": s.get("pinPolicy", "occluderWins"), "independentDonors": s.get("independentDonors", False),
                 "conflictsEnabled": s.get("conflictsEnabled", True), "disabledRules": s.get("disabledRules", []),
                 "enabledExtraRules": s.get("enabledExtraRules", []), "dedupeCorpus": True,
                 "replaceUnclassified": s.get("replaceUnclassified", False), "keepQuality": False,
                 "excludeTags": [t.strip() for t in s.get("excludeTags", "").split(",") if t.strip()],
                 "excludeContains": DISLIKE_WORDS, "excludeExceptions": [":|"]}
            o.update(over)
            json.dump(o, open(opts, "w", encoding="utf-8"))
            subprocess.run([LAB, "--recombine", src, opts, out], check=True, stdout=subprocess.DEVNULL)
            made = [tags_of(json.loads(l)["text"]) for l in open(out, encoding="utf-8")]
            fresh = [[self.id(t) for t in T] + [MODE + k] for T in made if alone(T) and not descriptive(T)]
            self.rng.shuffle(fresh)
            self.by_mode[k] += fresh
        shutil.rmtree(tmp, ignore_errors=True)
        try:
            atomic_json(os.path.join(self.run, "modes.json"), {
                "updated": datetime.datetime.now().isoformat(timespec="seconds"), "target": TARGET_FAIL,
                "modes": self.mode_note, "in pool": {MODES[k][0]: len(v) for k, v in self.by_mode.items()}})
        except OSError:
            pass

    def treegen(self, cast):
        """The v2 generator (tools/multicast/treegen.py), one per cast."""
        if not hasattr(self, "tree_gens"):
            self.tree_gens = {}
        if cast not in self.tree_gens:
            sys.path.insert(0, os.path.join(HERE, "..", "multicast"))
            from treegen import TreeGen
            self.tree_gens[cast] = TreeGen(self.rng, cast)
        return self.tree_gens[cast]

    def pairgen(self):
        if getattr(self, "pair_gen", None) is None:
            sys.path.insert(0, os.path.join(HERE, "..", "multicast"))
            from multicast import PairGen
            self.pair_gen = PairGen(self.rng)
        return self.pair_gen

    def is_pair(self, tags):
        return self.ids.get("1boy") in tags

    def procgen(self):
        if getattr(self, "proc", None) is None:
            # learnt from the tag-screening prompts only (user, 2026-10-12), like the pair generator
            sys.path.insert(0, os.path.join(HERE, "..", "multicast"))
            from plausible import REFERENCE
            lines = [tags_of(l) for l in library_lines(only=REFERENCE)]
            lines = [T for T in lines if not descriptive(T)]
            import csv
            category = {}
            for row in csv.reader(open(DANBOORU_CSV, encoding="utf-8", errors="replace")):
                if len(row) > 1 and row[1].strip().isdigit():
                    category[row[0].strip().lower().replace("_", " ")] = int(row[1])
            self.proc = ProcGen(lines, LAB, self.run, self.rng, category)
        return self.proc

    def proc_temperature(self):
        """Nudge T toward the target: the procedural renders' last 200 failure rate, if 50 or more."""
        path = os.path.join(self.run, "proc.json")
        st = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {"T": PROC_T[0]}
        recent = []
        rp = os.path.join(self.run, "renders.jsonl")
        if os.path.exists(rp):
            for line in open(rp, encoding="utf-8"):
                if '"procedural"' in line:
                    r = json.loads(line)
                    if r["task"] in ("monitor", "explore"):
                        recent.append(1 - r["v"])
        recent = recent[-200:]
        if len(recent) >= 50:
            rate = sum(recent) / len(recent)
            st["T"] = float(min(max(st["T"] * math.exp(1.5 * (TARGET_FAIL - rate)), PROC_T[1]), PROC_T[2]))
            st["rate"] = round(rate, 3)
        st["n"] = len(recent)
        atomic_json(path, st)
        return st["T"]

    def procedural(self, force):
        """A prompt grown around the forced tags (a family: one member written in), or None."""
        try:
            proc = self.procgen()
        except (OSError, subprocess.CalledProcessError, ValueError):
            return None
        names, reqs = [], []
        for t in force:
            r = self.members_of(t)
            reqs.append(r)
            m = t if t < FAM else self.representative(r)
            if m is None:
                return None
            names.append(self.vocab[m])
        T = json.load(open(os.path.join(self.run, "proc.json"), encoding="utf-8"))["T"] \
            if os.path.exists(os.path.join(self.run, "proc.json")) else PROC_T[0]
        got = proc.make(1, T, self.settings, DISLIKE_WORDS, force=names)
        if not got or not alone(got[0]) or descriptive(got[0]):
            return None
        ids = [self.id(t) for t in got[0]]
        if not all(any(m in r for m in ids) for r in reqs):
            return None                 # the rules took a forced tag out
        return ids + [MODE + PROC_MODE]

    @property
    def pool(self):
        return [T for v in getattr(self, "by_mode", {}).values() for T in v]

    def take(self, k, tempered):
        lst = self.by_mode[k]
        if not tempered:
            return lst.pop(self.rng.randrange(len(lst)))
        cand = self.rng.sample(range(len(lst)), min(200, len(lst)))
        f = self.freq
        w = np.array([np.mean([max(f.get(self.vocab[i], 1), 1) ** -0.3 for i in lst[j] if i < FAM]) for j in cand])
        j = cand[int(np.searchsorted(np.cumsum(w), self.rng.random() * w.sum()))]
        return lst.pop(j)

    @staticmethod
    def real(tags):
        """The tags of a prompt that are rendered: without the mode mark."""
        return [t for t in tags if t < FAM]

    @staticmethod
    def mode_of(tags):
        return next((t - MODE for t in tags if t >= MODE), 0)

    def draw(self, kind):
        """"baseline": the app's own settings (monitoring); otherwise a mode from the mix, and in it a
        prompt at random ("production") or leaning to rare tags ("tempered")."""
        if not hasattr(self, "by_mode"):
            self.refill()
        if kind == "baseline":
            k = 0
        else:
            k = int(np.searchsorted(np.cumsum(self.mode_w), self.rng.random() * float(np.sum(self.mode_w))))
            k = min(k, len(MODES) - 1)
        if len(self.by_mode[k]) < 20:
            self.refill()
        return list(self.take(k, kind == "tempered"))

    def generate(self, kind, force=()):
        """A prompt; with `force`, one that has each forced tag (or a member of each forced family),
        writing in what the library prompt lacks."""
        if not force:
            return self.draw(kind)
        if not hasattr(self, "by_mode"):
            self.refill()
        # half the time, a prompt grown around the forced tags rather than one they are added to
        if self.rng.random() < 0.5:
            got = self.procedural(force)
            if got is not None:
                return got
        req = [self.members_of(t) for t in force]
        has = lambda T, r: any(m in r for m in T)
        T = None
        for _ in range(4):
            sample = self.rng.sample(self.pool, min(len(self.pool), 600))
            full = [T for T in sample if all(has(T, r) for r in req)]
            if full:
                return list(self.rng.choice(full))
            some = [T for T in sample if any(has(T, r) for r in req)]
            if some:
                T = list(self.rng.choice(some))
                break
        if T is None:
            T = self.draw(kind)
        for r in req:
            if not has(T, r):
                m = self.representative(r)
                if m is not None:
                    T.append(m)
        return T

    # renders --------------------------------------------------------------------------------------
    def load_tagger(self):
        if self.judge is None:
            self.judge, device = auto_screen.tagger(COMFY)
            self.device = device

    def score(self, seen, final, intent):
        """(V, U) of one picture."""
        p = lambda t: seen.get(t, 0.0)
        bad_girl = max(p(t) for t in SECOND_GIRL)
        bad_view = max(p(t) for t in VIEWS)
        v = int(bad_girl < JUDGE_AT and bad_view < JUDGE_AT)
        fin = set(final)
        dropped = sum(1 for t in intent if t not in fin)
        lost = sum(1 for t in intent if t in fin and self.vocab[t] in self.reliable
                   and p(self.vocab[t].replace(" ", "_")) < SEEN)
        f = 1.0 - (dropped + lost) / max(len(intent), 1)
        return v, v * f, {"girl": round(bad_girl, 3), "view": round(bad_view, 3), "dropped": dropped, "lost": lost}

    def render_many(self, jobs, task, stop=None):
        """[(final, intent, seed)] -> [(V, U)], rendering only what was not rendered before."""
        self.load_tagger()
        # a rule's cue never writes `solo` into a picture of two
        solo = self.ids.get("solo")
        jobs = [([t for t in final if t != solo] if self.is_pair(final) else final, intent, seed)
                for final, intent, seed in jobs]
        todo = {}
        for final, _, seed in jobs:
            key = (tuple(final), seed)
            if key not in self.cache and key not in todo:
                self.n += 1
                todo[key] = f"r{self.n:07d}"
        seen = self.comfy(todo, stop)
        # pictures the judge failed go to their own folder (user, 2026-10-08), the record pointing there
        for key, (tags_seen, path) in list(seen.items()):
            fail_dir = os.path.join(os.path.dirname(path), "_auto_fail")
            if not self.score(tags_seen, [], [0])[0] and os.path.exists(path):
                os.makedirs(fail_dir, exist_ok=True)
                moved = os.path.join(fail_dir, os.path.basename(path))
                try:
                    shutil.move(path, moved)
                    seen[key] = (tags_seen, moved)
                except OSError:
                    pass
        out = []
        for final, intent, seed in jobs:
            key = (tuple(final), seed)
            fresh = key in seen and key not in self.cache
            if fresh:
                self.cache[key] = seen[key]
            tags_seen, path = self.cache[key]
            v, u, why = self.score(tags_seen, self.real(final), self.real(intent))
            if fresh:
                self.kpi_note(task, intent, v)
            self.log.write(json.dumps({"n": todo.get(key), "task": task, "seed": seed, "fresh": fresh,
                                       "mode": MODES[self.mode_of(intent)][0],
                                       "text": ", ".join(self.name(t) for t in self.real(final)), "v": v, "u": round(u, 4),
                                       "file": path, **why}, ensure_ascii=False) + "\n")
            out.append((v, u))
        self.log.flush()
        if len(self.cache) > 20000:
            for k in list(self.cache)[:5000]:
                del self.cache[k]
        return out

    def comfy(self, todo, stop=None, canary=False):
        """Render and tag: {key: name} -> {key: (seen, path)}. Waits out a ComfyUI restart."""
        self.load_tagger()
        result, flying = {}, {}
        texts = {key: ", ".join(self.name(t) for t in self.real(key[0])) if not canary else key[0] for key in todo}
        pending = list(todo)
        last = time.time()
        while pending or flying:
            try:
                while pending:
                    key = pending[0]
                    graph = auto_screen.build(self.template, self.ui, texts[key], WIDTH, HEIGHT, key[1],
                                              self.folder_of(key), todo[key])
                    reply = auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "autoloop"})
                    flying[reply["prompt_id"]] = pending.pop(0)
                time.sleep(0.5)
                if time.time() - getattr(self, "beat_at", 0) > 60:
                    # a long task (a human batch is 300 renders) still shows the run alive
                    self.beat_at = time.time()
                    status_note(self.run, f"{len(result)}/{len(todo)} pictures of the current task")
                waiting = auto_screen.queued_ids(URL)
                for pid in list(flying):
                    state, files = auto_screen.state_of(URL, pid, waiting)
                    if state == "waiting":
                        continue
                    key = flying.pop(pid)
                    path = os.path.join(OUTPUT, files[0][0], files[0][1]) if state == "done" and files else \
                        os.path.join(OUTPUT, *self.folder_of(key).split("/"), todo[key] + ".png")
                    if state in ("done", "lost") and os.path.exists(path):
                        result[key] = (self.judge(path)["seen"], path)
                        now = time.time()
                        self.pace.append(now - last)
                        last = now
                    else:
                        pending.append(key)       # failed or lost before saving: render again
            except (urllib.error.URLError, OSError, TimeoutError) as e:
                if isinstance(e, urllib.error.HTTPError):
                    raise SystemExit(f"ComfyUI refused a job: {e.read().decode('utf-8', 'replace')[:300]}")
                status_note(self.run, "ComfyUI에 연결할 수 없어 기다리는 중입니다.")
                time.sleep(10)
        self.unstick()
        return result

    # The goal, in numbers (user, 2026-10-09): how often the app's own prompts fail with the program
    # applied (the monitor's renders), and how often the pair prompts do; the last 300 of each.
    KPI_N = 300

    def kpi_note(self, task, intent, v):
        if not hasattr(self, "kpi"):
            self.kpi = {"production": collections.deque(maxlen=self.KPI_N), "pair": collections.deque(maxlen=self.KPI_N)}
            try:
                for line in open(os.path.join(self.run, "renders.jsonl"), encoding="utf-8"):
                    r = json.loads(line)
                    if r.get("fresh") and r["task"] == "monitor":
                        self.kpi["production"].append(r["v"])
                    if r.get("fresh") and r.get("mode", "").startswith("pair") and r["task"] in ("explore", "monitor"):
                        self.kpi["pair"].append(r["v"])
            except OSError:
                pass
        if task == "monitor":
            self.kpi["production"].append(v)
        if self.mode_of(intent) == PAIR_MODE and task in ("explore", "monitor"):
            self.kpi["pair"].append(v)

    def goal(self):
        if not hasattr(self, "kpi"):
            return None
        out = {}
        for k, q in self.kpi.items():
            if q:
                out[f"{k} failure (last {len(q)})"] = round(1 - sum(q) / len(q), 3)
        return out

    def folder_of(self, key):
        return PAIR_FOLDER if self.is_pair(key[0]) else self.folder

    def unstick(self):
        if len(self.pace) < self.pace.maxlen or float(np.median(self.pace)) < SLOW or time.time() - self.freed_at < 3600:
            return
        self.freed_at = time.time()
        try:
            auto_screen.call(URL, "/free", {"unload_models": True, "free_memory": True})
        except (urllib.error.URLError, OSError, ValueError):
            pass
        with open(os.path.join(self.run, "events.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps({"at": datetime.datetime.now().isoformat(timespec="seconds"), "event": "comfy freed",
                                "median s per picture": round(float(np.median(self.pace)), 1)}) + "\n")
        self.pace.clear()

    def fingerprint(self):
        """The two canary pictures, pixel for pixel."""
        from PIL import Image
        stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
        todo = {(c["text"], c["seed"]): f"canary-{stamp}-{k}" for k, c in enumerate(self.meta["canary"])}
        got = self.comfy(todo, canary=True)
        digest = []
        for key in todo:
            img = Image.open(got[key][1]).convert("RGB")
            digest.append(hashlib.sha256(img.tobytes()).hexdigest()[:16])
        with open(os.path.join(self.run, "canary.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps({"at": datetime.datetime.now().isoformat(timespec="seconds"), "digest": digest}) + "\n")
        return tuple(digest)


# -------------------------------------------------------------------------------------- the loop

class RealLoop(Loop):
    def check_canary(self):
        """Off (user, 2026-10-08): the canary was identical on every check for two days. A changed model
        would now show only through the rolling harm checks on adopted rules, not as a new epoch."""
        return None

    def do_monitor(self, kind="production", force=(), source="free"):
        """Monitoring proper keeps to the app's own settings; exploring goes through the mix."""
        if self.task == "monitor" and kind == "production" and not force:
            kind = "baseline"
        # a render with suspect tags forced in is logged as such (2026-10-10): the modes' failure rates and
        # the goal numbers are of the prompts as made, not of the ones the tests loaded
        self.label = f"{self.task}:targeted" if force else None
        try:
            return super().do_monitor(kind, force, source)
        finally:
            self.label = None

    # discovery and trees see tag families beside tags (families.json)

    def feats_of(self, tags):
        fo = self.world.fam_of
        return frozenset(t for t in tags if t < FAM) | {FAM + fo[t] for t in tags if t in fo}

    def columns(self, tags, width):
        """Tags, their families, and the mode the prompt was made in (records from before the modes
        were mixed are the app-settings mode)."""
        w = self.world
        base, fo = w.base_width, w.fam_of
        return ([t for t in tags if t < base] + sorted({base + fo[t] for t in tags if t in fo})
                + [base + w.fam_k + w.mode_of(tags)])

    def blocked(self, i):
        return i >= MODE

    def priority_pair(self, a, b):
        """Two tags of one family that name different things: `blue eyes` and `red eyes`, not `dress`
        and `white dress` (one inside the other names the same thing twice). In the loop's records
        (2026-10-08) prompts with two or more eye tags failed 14.5% against 6.8% (OR 2.19), while
        `dress` + `white dress`-like pairs failed less, not more."""
        if a >= FAM or b >= FAM:
            return False
        fo = self.world.fam_of
        if fo.get(a) is None or fo.get(a) != fo.get(b):
            return False
        wa, wb = set(self.world.name(a).split()), set(self.world.name(b).split())
        return not (wa <= wb or wb <= wa)

    def members(self, i):
        return frozenset(self.world.fam_members.get(i - FAM, ())) if i >= FAM else None

    def col_of(self, i):
        base, k = self.world.base_width, self.world.fam_k
        if i >= MODE:
            return base + k + (i - MODE)
        return i if i < base else (base + i - FAM if i >= FAM else None)

    def id_of_col(self, c):
        base, k = self.world.base_width, self.world.fam_k
        if c >= base + k:
            return MODE + (c - base - k)
        return c if c < base else FAM + (c - base)

    """The core loop, rendering a block's actions as one batch, with the user as a second judge
    (`autoloop_human`) for what the tagger cannot see."""

    run_path = None
    fit_c = 0.3        # chosen on the real records, cross-fitted, against a permuted null (2026-10-07)
    require_interaction = False
    # Efficiency review (user, 2026-10-09): monitoring had 15% of the renders and the baseline was long
    # known; the hazard tests take that and more.
    SHARE_CHANGE = {"monitor": 0.05, "hazard": 0.15}
    # the last days of week1 (user, 2026-10-12: prove each repair rule): the hazard tests take more
    SHARE_NOW = {"hazard": 0.5}

    def tick(self):
        if not hasattr(self, "hazard"):
            self.hazard = HazardTrack()
        if "hazard" not in self.shares:
            # new shares count from now: the past use of a task is set to what its share would have spent
            for k, v in self.SHARE_CHANGE.items():
                self.shares[k] = v
                self.used[k] = int(v * self.renders)
            self.log("shares changed", shares=dict(self.shares))
        for k, v in self.SHARE_NOW.items():
            if self.shares.get(k) != v:
                self.shares[k] = v
                self.used[k] = int(v * self.renders)
                self.log("shares changed", shares=dict(self.shares))
        self.hazard.refresh(self)
        super().tick()
        if not hasattr(self, "human"):
            self.human = HumanTrack()
        self.human.step(self, self.run_path)

    def extra_avail(self):
        return ["hazard"] if self.hazard.has_work() else []

    def do_hazard(self):
        self.hazard.block(self)

    def new_epoch(self):
        """Rules the user's eye adopted are not the tagger's to re-certify: they sit out the epoch."""
        human = [s for s in self.program if getattr(s, "human", False)]
        for s in human:
            self.program.remove(s)
        try:
            super().new_epoch()
        finally:
            self.program.extend(human)

    def render(self, final, intent, seed):
        self.renders += 1
        self.used[self.task] += 1
        return self.world.render_many([(final, intent, seed)], getattr(self, "label", None) or self.task)[0]

    def block(self, site, actions_for, region=None, trial=False, tries=300):
        extra = site if trial else None
        for _ in range(tries):
            intent = self.population(site)
            _, feats = self.walk(intent, at=site, action=KEEP, extra=extra)
            if feats is None or (region is not None and not region(feats)):
                continue
            seed = self.rng.getrandbits(48)
            acts = []
            for a in actions_for(feats):
                if a not in acts:
                    acts.append(a)
            finals = [self.walk(intent, at=site, action=a, extra=extra)[0] for a in acts]
            self.renders += len(acts)
            self.used[self.task] += len(acts)
            res = self.world.render_many([(f, intent, seed) for f in finals], f"{self.task}:{site.sid}")
            out = {a: u for a, (_, u) in zip(acts, res)}
            valid = {a: v for a, (v, _) in zip(acts, res)}
            return feats, out, valid
        return None

    def discover(self):
        """Records of descriptive-phrase prompts drawn before they were left out do not count."""
        keep = self.records
        name = self.world.name
        self.records = collections.deque((r for r in keep if not descriptive([name(t) for t in r[0] if t < FAM])),
                                         maxlen=keep.maxlen)
        try:
            super().discover()
        finally:
            dropped = len(keep) - len(self.records)
            kept_ids = {id(r) for r in self.records}
            # what discovery kept stays the record; the descriptive ones go for good
            self.records = collections.deque((r for r in keep if id(r) in kept_ids), maxlen=keep.maxlen)
            if dropped:
                self.log("descriptive records dropped", n=dropped)

    def alarm(self, h):
        super().alarm(h)
        self.alerts = getattr(self, "alerts", []) + [{"at": self.renders, "kind": h.kind, "site": h.site.sid}]


# ------------------------------------------------------------------------------------ the program

def tree_json(tree, name):
    if tree[0] == "leaf":
        a = tree[1]
        if a == KEEP:
            return {"do": "keep"}
        if a[0] == "maybe-drop":
            return {"do": "drop with chance", "chance": a[1], "tags": [name(t) for t in a[2:]]}
        if a[0] == "custom":
            return {"do": "custom", "name": a[1]}
        return {"do": a[0], "tags": [name(t) for t in a[1:]]}
    return {"if": name(tree[1]), "then": tree_json(tree[3], name), "else": tree_json(tree[2], name)}


def node_lines(site, name, members=lambda i: {i}):
    """The node's rule lines for a tree: one per leaf that changes something, per way its sides can be
    present (a family side is any of its tags; the DSL has no brackets, so the sides are multiplied
    out). Too many ways and the site is left to the recombiner, with a comment saying so."""
    import itertools
    ma = sorted(getattr(site, "ma", {site.a}))
    mb = sorted(getattr(site, "mb", {site.b}))
    combos = [tuple(dict.fromkeys(c)) for c in itertools.product(ma, mb)] if ma != mb else [(m,) for m in ma]
    out = []
    for path, action in leaves(site.tree):
        if action == KEEP:
            continue
        if action[0] in ("maybe-drop", "custom"):
            what = (f"drop {', '.join(name(t) for t in action[2:])} with chance {action[1]:.0%}"
                    if action[0] == "maybe-drop" else f"custom action '{action[1]}'")
            return [f"# {name(site.a)}: {what} — the node has no such action; applied by the recombiner/loop"]
        ctx = []
        for f, present in path:
            fs = sorted(members(f))
            if len(fs) != 1:
                return [f"# {name(site.a)} + {name(site.b)}: depends on a tag family; applied by the recombiner, not the node"]
            ctx.append(name(fs[0]) if present else f"not {name(fs[0])}")
        if len(combos) > 40:
            return [f"# {name(site.a)} + {name(site.b)}: {len(combos)} combinations; applied by the recombiner, not the node"]
        for c in combos:
            head = "if " + " and ".join([name(t) for t in c] + ctx) + " in condition : "
            if action[0] == "drop":
                out += [head + f"delete {name(t)}" for t in action[1:] if t in c or len(action) <= 3]
            else:
                out.append(head + f"append random of {name(action[1])}")
    return list(dict.fromkeys(out))


def export(run, loop, world):
    name = world.name
    program = [{"site": [name(s.a), name(s.b)], "depth": depth(s.tree), "adopted_at": s.adopted_at,
                "epoch": s.epoch, "tree": tree_json(s.tree, name), "node": node_lines(s, name, world.members_of),
                # when it fires, by name (a tag of `a` and a tag of `b`), so the rules can run outside the loop
                # (tools/multicast/finalize.py) and be ported to the app
                "when": {"a": sorted({name(m) for i in s.ma for m in world.members_of(i)}),
                         "b": sorted({name(m) for i in s.mb for m in world.members_of(i)})}} for s in loop.program]
    atomic_json(os.path.join(run, "auto_rules.json"), {
        "updated": datetime.datetime.now().isoformat(timespec="seconds"), "renders": loop.renders,
        "epoch": loop.epoch, "program": program})
    lines = ["# Rules the autoloop adopted, in program order. Paste into the rule node's widget."]
    for p in program:
        lines.append(f"# {p['site'][0]} + {p['site'][1]} (depth {p['depth']})")
        lines += p["node"]
    with open(os.path.join(run, "auto_rules_node.txt"), "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


# ------------------------------------------------------------------------------------ state, status

def status_note(run, message):
    path = os.path.join(run, "status.json")
    try:
        data = json.load(open(path, encoding="utf-8"))
    except (OSError, ValueError):
        data = {}
    data.update(message=message, beat=time.time(), pid=os.getpid())
    atomic_json(path, data)


def save(run, loop, world):
    keep_world, keep_hook = loop.world, loop.on_change
    loop.world, loop.on_change = None, None
    try:
        blob = pickle.dumps({"loop": loop, "vocab": world.vocab, "n": world.n, "rng": world.rng.getstate()})
    finally:
        loop.world, loop.on_change = keep_world, keep_hook
    tmp = os.path.join(run, "state.pkl.tmp")
    with open(tmp, "wb") as f:
        f.write(blob)
    os.replace(tmp, os.path.join(run, "state.pkl"))
    if loop.ledger:
        with open(os.path.join(run, "ledger.jsonl"), "a", encoding="utf-8") as f:
            for e in loop.ledger:
                f.write(json.dumps(e, ensure_ascii=False, default=str) + "\n")
        loop.ledger.clear()


def pid_alive(pid):
    """Whether a process with this id is running (Windows, without psutil)."""
    if not pid:
        return False
    import ctypes
    k = ctypes.windll.kernel32
    h = k.OpenProcess(0x1000, False, int(pid))      # PROCESS_QUERY_LIMITED_INFORMATION
    if not h:
        return False
    code = ctypes.c_ulong()
    ok = k.GetExitCodeProcess(h, ctypes.byref(code))
    k.CloseHandle(h)
    return bool(ok) and code.value == 259           # STILL_ACTIVE


def run_dir(name):
    return os.path.join(RUNS, name)


# ------------------------------------------------------------------------------------- commands

def prepare(args):
    """Fix everything a run depends on before its first render."""
    run = run_dir(args.name)
    if os.path.exists(os.path.join(run, "meta.json")):
        sys.exit(f"already prepared: {run}")
    os.makedirs(run, exist_ok=True)
    lines = library_lines()
    freq = collections.Counter(t for l in lines for t in set(tags_of(l)))
    vocab = [t for t, _ in freq.most_common()]
    for t in CUES + INERT:
        if t not in freq:
            vocab.append(t)
    # Reliable tags: requested general tags the tagger saw in >= 70% of the pictures the user kept.
    import csv
    general = {r["name"] for r in csv.DictReader(open(TAGGER_CSV, encoding="utf-8")) if r["category"] == "0"}
    hits = collections.defaultdict(lambda: [0, 0])
    out_root = os.path.join(OUTPUT, "auto screening")
    for d in SORTED_ROUNDS:
        cells = {c["id"]: c for c in json.load(open(os.path.join(LAB_ROOT, "rounds", d, "trial.json"),
                                                    encoding="utf-8"))["cells"]}
        trash_dir = os.path.join(out_root, d, "_Trash")
        trash = set(os.listdir(trash_dir)) if os.path.isdir(trash_dir) else set()
        for line in open(os.path.join(LAB_ROOT, "rounds", d, "auto.jsonl"), encoding="utf-8"):
            r = json.loads(line)
            if r["id"] not in cells or os.path.basename(r["file"].replace("\\", "/")) in trash:
                continue
            for t in tags_of(cells[r["id"]]["text"]):
                u = t.replace(" ", "_")
                if u in general and t not in ("solo", "1girl"):
                    hits[t][0] += 1
                    hits[t][1] += r.get("seen", {}).get(u, 0.0) >= SEEN
    reliable = sorted(t for t, (n, h) in hits.items() if n >= 15 and h / n >= 0.7)
    settings = json.load(open(os.path.join(APPDATA, ".settings.json"), encoding="utf-8"))["recombiner_settings"]
    for f in ("template_api.json", "template_ui.json", "template_source.txt"):
        shutil.copy2(os.path.join(TEMPLATE_ROUND, f), os.path.join(run, f))
    rng = random.Random(args.seed)
    canary_lines = [l for l in lines if 20 <= len(tags_of(l)) <= 35]
    canary = [{"text": l, "seed": rng.getrandbits(48)} for l in rng.sample(canary_lines, 2)]
    atomic_json(os.path.join(run, "meta.json"), {
        "created": datetime.datetime.now().isoformat(timespec="seconds"), "seed": args.seed,
        "vocab": vocab, "freq": dict(freq), "reliable": reliable, "settings": settings, "canary": canary,
        "judge": {"fail if any >=": JUDGE_AT, "second girl": SECOND_GIRL, "views": VIEWS},
        "cues": CUES, "inert": INERT, "library lines": len(lines)})
    print(f"prepared {run}\n  library one-girl lines {len(lines)}, tags {len(vocab)}, discovery width "
          f"{min(DISCOVER_WIDTH, len(vocab))}\n  reliable tags {len(reliable)}\n  recombiner settings {settings.get('vary')}"
          f"\n  canary prompts 2, cues {CUES}, placebo tags {INERT}")


def run(args):
    run = run_dir(args.name)
    if not os.path.exists(os.path.join(run, "meta.json")):
        sys.exit("prepare first")
    stop = os.path.join(run, "stop")
    if os.path.exists(stop):
        os.remove(stop)
    try:
        st = json.load(open(os.path.join(run, "status.json"), encoding="utf-8"))
        if st.get("state") == "running" and st.get("pid") != os.getpid() and pid_alive(st.get("pid")):
            sys.exit("another run of this loop is alive")
    except (OSError, ValueError):
        pass
    restart = os.path.join(run, "restart")
    if os.path.exists(restart):
        os.remove(restart)
    meta = json.load(open(os.path.join(run, "meta.json"), encoding="utf-8"))
    state_path = os.path.join(run, "state.pkl")
    rng = random.Random(meta["seed"])
    world = RealWorld(run, rng)
    changes = open(os.path.join(run, "changes.jsonl"), "a", encoding="utf-8")

    def on_change(kind, site, old, new, loop):
        name = world.name
        changes.write(json.dumps({"at": loop.renders, "time": datetime.datetime.now().isoformat(timespec="seconds"),
                                  "kind": kind, "site": [name(site.a), name(site.b)],
                                  "old": tree_json(old, name) if old else None, "new": tree_json(new, name),
                                  "text": show(new, name)}, ensure_ascii=False) + "\n")
        changes.flush()
        export(run, loop, world)

    if os.path.exists(state_path):
        st = pickle.load(open(state_path, "rb"))
        loop = st["loop"]
        world.vocab[:] = st["vocab"]
        world.ids = {t: i for i, t in enumerate(world.vocab)}
        world.n = st["n"]
        rng.setstate(st["rng"])
        loop.world, loop.on_change = world, on_change
        print(f"resumed at {loop.renders} renders, program {len(loop.program)} sites, epoch {loop.epoch}")
    else:
        loop = RealLoop(world, cues=world.cue, inert=world.inert, seed=meta["seed"], on_change=on_change)
        print("new loop")
    loop.run_path = run
    if not hasattr(loop, "started_at"):
        # the week counts from the first start, not from each restart
        loop.started_at = datetime.datetime.strptime("2026-10-06 15:48", "%Y-%m-%d %H:%M").timestamp()             if args.name == "week1" else time.time()
    began, start_renders = time.time(), loop.renders
    deadline = loop.started_at + args.days * 86400
    world.load_tagger()
    last_report = time.time()
    while (time.time() < deadline and not os.path.exists(stop) and not os.path.exists(restart)
           and (not args.renders or loop.renders - start_renders < args.renders)):
        loop.tick()
        save(run, loop, world)
        rate = (loop.renders - start_renders) / max(time.time() - began, 1) * 3600
        atomic_json(os.path.join(run, "status.json"), {
            "state": "running", "pid": os.getpid(), "beat": time.time(), "renders": loop.renders,
            "fresh pictures": world.n, "per hour": round(rate, 1), "task": loop.task, "epoch": loop.epoch,
            "program": [[world.name(s.a), world.name(s.b), depth(s.tree)] for s in loop.program],
            "running": [[h.kind, world.name(h.site.a), world.name(h.site.b), h.blocks, round(h.eproc.log_k, 2)]
                        for h in loop.running],
            "queued": len(loop.queue), "suspects": len(loop.candidates), "alerts": getattr(loop, "alerts", []),
            "device": getattr(world, "device", ""), "message": "",
            "human": loop.human.summary() if hasattr(loop, "human") else None,
            "hazard": loop.hazard.summary() if hasattr(loop, "hazard") else None,
            "goal": dict(world.goal() or {}, **({"human thrown out (last read batch)": round(
                [b for b in loop.human.batches if b["read"]][-1].get("trashed", 0) /
                max([b for b in loop.human.batches if b["read"]][-1]["shown"], 1), 3)}
                if hasattr(loop, "human") and any(b["read"] for b in loop.human.batches) else {})),
            "ends": datetime.datetime.fromtimestamp(deadline).isoformat(timespec="minutes")})
        if time.time() - last_report > 3600:
            last_report = time.time()
            report_for(run)
    export(run, loop, world)
    report_for(run)
    st = json.load(open(os.path.join(run, "status.json"), encoding="utf-8"))
    restarting = os.path.exists(restart)
    finished = time.time() >= deadline
    st.update(state="finished" if finished else "restarting" if restarting else "stopped", beat=time.time(),
              message="일주일이 끝났습니다." if finished else "새 코드로 다시 시작합니다." if restarting
              else "멈췄습니다. 다시 실행하면 이어서 합니다.")
    atomic_json(os.path.join(run, "status.json"), st)
    print(f"{st['state']} at {loop.renders} renders")
    if restarting:
        sys.exit(3)


def report_for(run):
    """report.html: success over time on production renders, the program, what changed."""
    rows = [json.loads(l) for l in open(os.path.join(run, "renders.jsonl"), encoding="utf-8")] \
        if os.path.exists(os.path.join(run, "renders.jsonl")) else []
    mon = [r for r in rows if r["task"] == "monitor"]
    step = 200
    trend = [(k + len(mon[k:k + step]), float(np.mean([r["v"] for r in mon[k:k + step]])),
              float(np.mean([r["u"] for r in mon[k:k + step]]))) for k in range(0, len(mon), step) if mon[k:k + step]]
    changes = [json.loads(l) for l in open(os.path.join(run, "changes.jsonl"), encoding="utf-8")] \
        if os.path.exists(os.path.join(run, "changes.jsonl")) else []
    ledger = [json.loads(l) for l in open(os.path.join(run, "ledger.jsonl"), encoding="utf-8")] \
        if os.path.exists(os.path.join(run, "ledger.jsonl")) else []
    rules = json.load(open(os.path.join(run, "auto_rules.json"), encoding="utf-8")) \
        if os.path.exists(os.path.join(run, "auto_rules.json")) else {"program": []}
    st = json.load(open(os.path.join(run, "status.json"), encoding="utf-8")) \
        if os.path.exists(os.path.join(run, "status.json")) else {}
    tasks = collections.Counter(r["task"].split(":")[0] for r in rows)
    fresh = sum(r["fresh"] for r in rows)
    ev = collections.Counter(e["event"] for e in ledger)
    esc = html.escape
    out = [f"<!doctype html><meta charset='utf-8'><title>Autoloop report</title>",
           "<style>body{font:14px/1.5 system-ui;margin:24px;max-width:960px}table{border-collapse:collapse}"
           "td,th{border:1px solid #ccc;padding:3px 8px;text-align:left}pre{background:#f4f4f4;padding:8px}</style>",
           f"<h1>Autoloop — {esc(os.path.basename(run))}</h1>",
           f"<p>updated {datetime.datetime.now():%Y-%m-%d %H:%M}; loop renders {st.get('renders', '?')}, pictures drawn "
           f"{fresh}, {st.get('per hour', '?')} per hour, epoch {st.get('epoch', 0)}, state {esc(str(st.get('state', '')))}</p>",
           "<h2>Success on production prompts (monitor renders, 200 at a time)</h2><table><tr><th>up to</th><th>one girl, one picture</th><th>utility V×F</th></tr>"]
    out += [f"<tr><td>{n}</td><td>{v:.1%}</td><td>{u:.3f}</td></tr>" for n, v, u in trend]
    out.append("</table>")
    by_mode = collections.defaultdict(list)
    for r in rows:
        if r["task"] in ("monitor", "explore") and r.get("mode"):
            by_mode[r["mode"]].append(r["v"])
    if by_mode:
        out.append("<h2>Success by generation mode (monitor and explore renders)</h2><table><tr><th>mode</th><th>pictures</th><th>one girl, one picture</th></tr>")
        out += [f"<tr><td>{esc(m)}</td><td>{len(v)}</td><td>{sum(v) / len(v):.1%}</td></tr>" for m, v in sorted(by_mode.items())]
        out.append("</table>")
    out.append(f"<h2>Program ({len(rules['program'])} sites)</h2>")
    for p in rules["program"]:
        out.append(f"<h3>{esc(p['site'][0])} + {esc(p['site'][1])} (depth {p['depth']})</h3><pre>{esc(json.dumps(p['tree'], ensure_ascii=False, indent=1))}</pre>")
        out.append("<pre>" + esc("\n".join(p["node"])) + "</pre>")
    out.append("<h2>Changes</h2><table><tr><th>render</th><th>time</th><th>kind</th><th>site</th><th>new tree</th></tr>")
    out += [f"<tr><td>{c['at']}</td><td>{esc(c['time'])}</td><td>{esc(c['kind'])}</td><td>{esc(' + '.join(c['site']))}</td>"
            f"<td><pre>{esc(c['text'])}</pre></td></tr>" for c in changes]
    out.append("</table>")
    out.append("<h2>Bookkeeping</h2><p>renders by task: " + esc(", ".join(f"{k} {v}" for k, v in tasks.most_common())) +
               "</p><p>events: " + esc(", ".join(f"{k} {v}" for k, v in ev.most_common())) + "</p>")
    hum = st.get("human") or {}
    if hum:
        out.append("<h2>User-judged tests (arms)</h2><table><tr><th>tag</th><th>status</th><th>blocks</th><th>evidence log K</th><th>bar</th><th>mean gain</th></tr>")
        out += [f"<tr><td>{esc(t['tag'])}{' (placebo)' if t['placebo'] else ''}</td><td>{esc(t['status'])}</td><td>{t['blocks']}</td>"
                f"<td>{t['log_k']}</td><td>{t['bar']}</td><td>{t['mean gain']}</td></tr>" for t in hum.get("tests", [])]
        out.append("</table><table><tr><th>batch</th><th>folder</th><th>shown</th><th>read</th><th>trashed</th></tr>")
        out += [f"<tr><td>{b['k']}</td><td>{esc(b['folder'])}</td><td>{b['shown']}</td><td>{b['read']}</td><td>{b['trashed']}</td></tr>"
                for b in hum.get("batches", [])]
        out.append("</table>")
    alerts = st.get("alerts") or []
    if alerts or ev.get("placebo adopted"):
        out.append(f"<p><b>Placebo alarms: {len(alerts)}</b> — a change known to do nothing passed the bar.</p>")
    with open(os.path.join(run, "report.html"), "w", encoding="utf-8") as f:
        f.write("\n".join(out))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("prepare")
    p.add_argument("--name", default="week1")
    p.add_argument("--seed", type=int, default=20261006)
    r = sub.add_parser("run")
    r.add_argument("--name", default="week1")
    r.add_argument("--days", type=float, default=7.0)
    r.add_argument("--renders", type=int, default=0, help="stop after this many loop renders (0: no limit)")
    for c in ("report", "stop", "restart"):
        x = sub.add_parser(c)
        x.add_argument("--name", default="week1")
    args = ap.parse_args()
    if args.cmd == "prepare":
        prepare(args)
    elif args.cmd == "run":
        run(args)
    elif args.cmd == "report":
        report_for(run_dir(args.name))
        print(os.path.join(run_dir(args.name), "report.html"))
    elif args.cmd == "restart":
        open(os.path.join(run_dir(args.name), "restart"), "w").close()
        print("asked to restart with the current code after the tick in flight")
    elif args.cmd == "stop":
        open(os.path.join(run_dir(args.name), "stop"), "w").close()
        print("asked to stop after the tick in flight")


if __name__ == "__main__":
    # Run as the module, not as __main__, so the pickled loop names its class `autoloop_real.RealLoop`
    # and loads from anywhere.
    import autoloop_real
    autoloop_real.main()
