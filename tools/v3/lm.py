"""The content model (v3 L2): a small transformer that writes a prompt tag by tag, conditioned on the scene's
plan, learnt from the tag-screening prompts. One model for one girl and for a girl and a boy, for SFW and
NSFW: the plan's first tokens say which.

  sequence   <bos> <cast=…> <rating=…> <stage=…> <len=…>  her tags  the rest in the tree's order  <eos>
             (the tree's order: the facet steps of treegen.TREES for the line's rating; inside step 4 (wearing),
             garments follow coarse-to-fine wardrobe slot sub-steps so substitutes compete at the same position)
  model      decoder-only, 4 layers, 256 wide, 4 heads, context 112
  training   resumable: a checkpoint (model, optimiser, epoch, RNG) after every epoch, written aside and swapped

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.lm build     corpus + vocabulary -> lm/corpus.json
    ... -m v3.lm train [--epochs 200] [--patience 10]    lm/ckpt.pt (continues if present), lm/best.pt (the generator's)
"""
import argparse
import collections
import json
import math
import os
import random
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
OUT = os.environ.get("COMFYVIEW_V3_LM_DIR") or os.path.join(
    os.environ.get("COMFYVIEW_V3_DATA") or os.path.join(os.environ.get("APPDATA", HERE), "com.kill9.comfyview", "preference-lab", "v3"),
    "lm",
)
COMFY = (os.environ.get("COMFYVIEW_COMFY_URL") or "http://127.0.0.1:8188").rstrip("/")
CTX = 112
MIN_TAG = 2
SPECIAL = ["<pad>", "<bos>", "<eos>", "<cast=solo>", "<cast=pair>", "<rating=sfw>", "<rating=nsfw>",
           "<stage=none>", "<stage=0>", "<stage=1>", "<stage=2>", "<stage=3>", "<stage=4>"] + \
          [f"<len={k}>" for k in range(0, 80, 5)]
CAST_TAGS = {"1girl", "1boy", "hetero", "solo"}
GIVEN = ["<given>", "</given>"]   # a block of tags handed to the model (conditional training)

_WEAR_SLOTS = ("wear:whole", "wear:top", "wear:bottom", "wear:outer",
               "wear:under top", "wear:under bottom", "wear:legwear", "wear:footwear")
_WEAR_SUB = {}
_HAIR_ACC = re.compile(r"\b(hairband|hairpin|hairpins|hairclip|hairclips|hair ornament|hair bow|hair bows|"
                       r"hair ribbon|hair flower|hair bell|hair bobbles|hair rings|hair tubes|hair stick|"
                       r"hair sticks|hair brush|hair dryer)\b")
_ACT_VERB = re.compile(r"\b(adjusting|brushing|drying|playing with|tucking|twirling|tying|ruffling|covering|"
                       r"holding|grabbing|kissing|biting|licking|poking|touching|lifting|spreading|floating|"
                       r"flowing)\b")
_NON_CHAR = {"hands", "comp:action", "comp:pose", "state:posture", "state:lean", "state:surface", "state:position",
             "state:eyes", "state:mouth", "comp:expression", "role:emotion", "comp:accessory", "undress", "camera",
             "tpo", "comp:clothing", "state:wear", "state:top", "state:bottom"}


def len_token(n):
    return f"<len={min(n // 5 * 5, 75)}>"


def under(folders):
    """A test on a picture's path: inside one of these folders (or their subfolders)."""
    roots = [f.replace("\\", "/").rstrip("/").lower() + "/" for f in folders]
    return lambda path: any(path.replace("\\", "/").lower().startswith(r) for r in roots)


def refine_facets(fac):
    """r6_argon facet refinement: remove substring-misclassified action/furniture/accessory tags from step 0 (her)
    and connect groups.json / scene.row facets to canonical tree steps so Danbooru/library tags do not fall into rest."""
    from genders import danbooru_dict
    from v3 import scene
    cat, _ = danbooru_dict()
    for t, f0 in list(fac.of.items()):
        f = set(f0)
        is_named = cat.get(t.replace(" ", "_"), cat.get(t)) in (3, 4)
        if not is_named:
            if "chair" in t:
                f.discard("comp:character")
                f.add("comp:pose" if "position" in t else "state:surface")
            if _HAIR_ACC.search(t):
                f.discard("comp:character")
                f.add("comp:accessory")
            if _ACT_VERB.search(t):
                f.add("comp:action")
        r = scene.row(t)
        if r.get("male") or t.endswith(" boy") or t.endswith(" male") or "male" in t.split() \
                or t in ("bare pectorals", "chest hair"):
            f.add("role:male")
        for kind, _ in r.get("states", []):
            if kind.startswith("wear:"):
                f.add("state:wear")
            elif not kind.startswith("vis:"):
                f.add("state:" + kind)
        if f & {"group:image composition", "group:lighting"}:
            f.add("comp:composition")
        if f & {"group:backgrounds", "group:locations", "group:real world locations"}:
            f.add("tpo")
        if f & {"group:posture", "group:gestures", "group:verbs and gerunds"}:
            f.add("comp:action")
        if f & {"group:attire", "group:fashion style", "group:list of armor", "group:sleeves"}:
            f.add("comp:clothing")
        if f & {"group:face tags", "group:eyes tags"}:
            f.add("comp:expression")
        if f & {"group:accessories", "group:headwear", "group:neck and neckwear"}:
            f.add("comp:accessory")
        if f & {"group:sex acts", "group:bdsm and torture"}:
            f.add("role:act")
        if not is_named and (f & _NON_CHAR):
            f.discard("comp:character")
            f.discard("identity")
        fac.of[t] = frozenset(f)


_CAM_FRAME = re.compile(r"\b(full body|upper body|cowboy shot|lower body|portrait|close-up|wide shot|medium shot|"
                        r"cropped|feet out of frame|head out of frame)\b")
_CAM_ANGLE = re.compile(r"\b(from above|from below|from behind|from side|dutch angle|pov|worm's-eye|bird's-eye|"
                        r"fisheye|straight-on|foreshortening|perspective)\b")
_TPO_MACRO = {"indoors", "outdoors", "day", "night", "sunset", "twilight", "morning", "evening", "rain", "snow",
              "wind", "underwater", "sky", "starry sky", "cloud", "sunlight", "moonlight"}
_TPO_PROP = re.compile(r"\b(bed|chair|armchair|desk|table|couch|sofa|bench|stool|floor|wall|window|door|curtains|"
                       r"sheet|pillow|blanket|futon|carpet|rug|mirror|bookshelf|stairs|railing|tree|flower|water)\b")
_POSE_POSTURE = {"standing", "sitting", "kneeling", "lying", "on back", "on stomach", "on side", "all fours",
                 "squatting", " crouching", "straddling", "upright straddle", "leaning", "floating", "jumping",
                 "walking", "running"}
_POSE_GAZE = re.compile(r"\b(looking|eye contact|staring|glancing|facing|head tilt|head back|head down|turned head)\b")
_POSE_HAND = re.compile(r"\b(hand|hands|arm|arms|finger|fingers|holding|grabbing|reaching|touching|adjusting|"
                        r"covering|pointing|waving|peace sign|v sign|clenched|wrist|wrists)\b")
_FACE_EYE = re.compile(r"\b(eyes|eye|pupils|eyelashes|eyebrows|tears|crying|wink|one eye closed|blinking)\b")
_FACE_MOUTH = re.compile(r"\b(mouth|lips|teeth|tongue|saliva|drooling|grin|smirk|pout|frown|sigh|panting|heavy breathing)\b")
_ACT_MAIN = {"sex", "vaginal", "anal", "fellatio", "cunnilingus", "paizuri", "handjob", "footjob", "masturbation",
             "fingering", "irrumatio", "deepthroat", "penetration", "imminent penetration", "insertion"}
_ACT_POS = re.compile(r"\b(missionary|cowgirl|doggystyle|spooning|standing sex|sitting sex|mating press|suspended congress|"
                      r"legs up|folded|straddling|on back|on side|from behind)\b")
_SCENE_SUB = {}


def wear_substep(t):
    """Coarse-to-fine wardrobe slot ordering inside step 4 (wearing):
    whole (0) -> top (1) -> bottom (2) -> outer (3) -> under top (4) -> under bottom (5) -> legwear (6) -> footwear (7) -> other (8).
    Within each slot: base garment noun (0) -> #said modifier (1) -> general slot detail (2)."""
    sub = _WEAR_SUB.get(t)
    if sub is not None:
        return sub
    from v3 import scene
    sts = scene.row(t).get("states", [])
    kinds = {k for k, _ in sts}
    slot = next((i for i, k in enumerate(_WEAR_SLOTS) if k in kinds), None)
    if slot is not None:
        mod = 1 if any(k.endswith(scene.MOD) for k in kinds) else 0
        sub = (slot, mod)
    elif "top" in kinds and "bottom" in kinds:
        sub = (0, 2)
    elif "top" in kinds or "sleeves" in kinds:
        sub = (1, 2)
    elif "bottom" in kinds:
        sub = (2, 2)
    else:
        sub = (8, 0)
    _WEAR_SUB[t] = sub
    return sub


def scene_substep(t, step, rating="sfw"):
    """All-steps canonical coarse-to-fine sub-step ordering (r8 Factor M):
    extends wear_substep philosophy across camera, tpo, doing/pose, wearing, face, and NSFW act."""
    key = (rating, step, t)
    sub = _SCENE_SUB.get(key)
    if sub is not None:
        return sub
    if step == 4:
        sub = wear_substep(t)
    elif (rating == "sfw" and step == 1) or (rating == "nsfw" and step == 6):
        # camera: framing (0) -> angle/perspective (1) -> lighting/depth/lens (2)
        if _CAM_FRAME.search(t):
            sub = (0, 0)
        elif _CAM_ANGLE.search(t):
            sub = (1, 0)
        else:
            sub = (2, 0)
    elif (rating == "sfw" and step == 2) or (rating == "nsfw" and step == 1):
        # tpo: macro environment/time (0) -> specific venue (1) -> furniture/surface/props (2)
        if t in _TPO_MACRO:
            sub = (0, 0)
        elif _TPO_PROP.search(t):
            sub = (2, 0)
        else:
            sub = (1, 0)
    elif (rating == "sfw" and step == 3) or (rating == "nsfw" and step == 10):
        # doing / pose: posture (0) -> body orientation/legs (1) -> arm/hand gesture (2) -> gaze/head (3)
        if t in _POSE_POSTURE:
            sub = (0, 0)
        elif _POSE_GAZE.search(t):
            sub = (3, 0)
        elif _POSE_HAND.search(t):
            sub = (2, 0)
        else:
            sub = (1, 0)
    elif (rating == "sfw" and step == 5) or (rating == "nsfw" and step == 9):
        # face: macro emotion/blush (0) -> eye state (1) -> mouth/breath state (2)
        if _FACE_MOUTH.search(t):
            sub = (2, 0)
        elif _FACE_EYE.search(t):
            sub = (1, 0)
        else:
            sub = (0, 0)
    elif rating == "nsfw" and step == 2:
        # act: primary penetration/oral act (0) -> position (1) -> secondary touch/kiss (2)
        if t in _ACT_MAIN:
            sub = (0, 0)
        elif _ACT_POS.search(t):
            sub = (1, 0)
        else:
            sub = (2, 0)
    else:
        sub = (0, 0)
    _SCENE_SUB[key] = sub
    return sub


def build_comp_tables(vocab, corpus=None):
    """Decompose each vocabulary tag into (head_id, mod1_id, mod2_id, facet_id) for Compositional Tag Embeddings (r8 Factor M)."""
    from v3 import scene
    step_mode = {}
    if corpus:
        counts = collections.defaultdict(collections.Counter)
        for L in corpus:
            rt = L["rating"]
            for t, s in zip(L["tags"], L["steps"]):
                counts[t][(rt, s)] += 1
        for t, c in counts.items():
            step_mode[t] = c.most_common(1)[0][0]

    heads = {"<pad>": 0}
    mods = {"<pad>": 0}
    facets = {"<pad>": 0}
    head_ids, mod1_ids, mod2_ids, facet_ids = [], [], [], []

    for t in vocab:
        if t.startswith("<"):
            h_tok = t
            m1_tok, m2_tok = "<pad>", "<pad>"
            f_tok = "special"
        else:
            r = scene.row(t)
            sts = r.get("states", [])
            words = [w for w in re.split(r"[\s_\-()/]+", t) if w]
            # Head noun: prefer canonical base garment/state value from scene.row if present, else final word
            slot_head = next((val for k, val in sts if k.startswith("wear:") and not k.endswith(scene.MOD)), None)
            h_tok = slot_head if slot_head else (words[-1] if words else t)
            rem = [w for w in words if w != h_tok]
            m1_tok = rem[0] if len(rem) >= 1 else "<pad>"
            m2_tok = rem[1] if len(rem) >= 2 else "<pad>"
            rt, st = step_mode.get(t, ("sfw", 7))
            sub_maj = scene_substep(t, st, rt)[0]
            f_tok = f"{rt}:{st}:{sub_maj}"

        if h_tok not in heads:
            heads[h_tok] = len(heads)
        for m_tok in (m1_tok, m2_tok):
            if m_tok not in mods:
                mods[m_tok] = len(mods)
        if f_tok not in facets:
            facets[f_tok] = len(facets)

        head_ids.append(heads[h_tok])
        mod1_ids.append(mods[m1_tok])
        mod2_ids.append(mods[m2_tok])
        facet_ids.append(facets[f_tok])

    return {
        "n_heads": len(heads),
        "n_mods": len(mods),
        "n_facets": len(facets),
        "head_ids": head_ids,
        "mod1_ids": mod1_ids,
        "mod2_ids": mod2_ids,
        "facet_ids": facet_ids,
    }


def build(args):
    """corpus.json: the lines to learn from. `--source` folders are the lines the generator should write like
    (its held-out check and its fine-tuning); `--pretrain-requests` adds every other library prompt of that
    export as pretraining lines (`pre`), so a tag written anywhere in the library is in the vocabulary."""
    from hierarchy import line_stage
    from multicast import library
    from treegen import Facets, TREES, rating, step_of, tag_screening_lines
    out_dir = getattr(args, "out", None) or OUT
    if args.source:
        # the user's own picture folders (2026-10-15: output/_Keep and output/tag screening), read from a
        # library export (preference-lab --index, then --export <file>)
        solo, pair = library(only=under(args.source), requests=args.requests)
    else:
        solo, pair = tag_screening_lines()
    lines = [("solo", T, False) for T in solo] + [("pair", T, False) for T in pair]
    n_keeps = 0
    if getattr(args, "keeps", None):
        # prompts of v3 pictures the user kept (loop.py retrain: read from the store), as the user's own lines
        have = {tuple(T) for _, T, _ in lines}
        with open(args.keeps, encoding="utf-8") as f:
            kept_data = json.load(f)
        kept = [(L["cast"], L["tags"], "kept") for L in kept_data["lines"]
                if tuple(L["tags"]) not in have]
        n_keeps = len(kept)
        lines += kept
        solo = solo + [T for c, T, _ in kept if c == "solo"]
        pair = pair + [T for c, T, _ in kept if c == "pair"]
    n_pre = 0
    if getattr(args, "pretrain_requests", None):
        mine = {tuple(T) for _, T, _ in lines}
        ps, pp = library(requests=args.pretrain_requests)
        pre = [("solo", T, True) for T in ps if tuple(T) not in mine]
        pre += [("pair", T, True) for T in pp if tuple(T) not in mine]
        n_pre = len(pre)
        lines += pre
    if getattr(args, "extra", None):
        # bridging lines from elsewhere (danbooru_pool.py select): pretraining only, never the held-out check
        with open(args.extra, encoding="utf-8") as f:
            extra = json.load(f)["lines"]
        lines += [(L["cast"], L["tags"], "extra") for L in extra]
        n_pre += len(extra)
    n = collections.Counter(t for _, T, _ in lines for t in set(T) if t not in CAST_TAGS)
    vocab = sorted(t for t, c in n.items() if c >= MIN_TAG)
    fac = Facets(vocab)
    refine_facets(fac)
    corpus = []
    for cast, T, kind in lines:
        rt = rating(T)
        tags = [t for t in dict.fromkeys(T) if t in fac.of and t not in CAST_TAGS]
        st = line_stage(T) if rt == "nsfw" else None
        steps = [step_of(rt, fac(t)) for t in tags]
        line = {"cast": cast, "rating": rt, "stage": None if st is None else int(round(st)), "tags": tags,
                "steps": steps}
        if kind == "kept":
            line["kept"] = True
        elif kind:
            line["pre"] = True
            if kind == "extra":
                line["extra"] = True      # from outside the library: never a plan's template (gen.py)
        corpus.append(line)
    os.makedirs(out_dir, exist_ok=True)
    with open(os.path.join(out_dir, "corpus.json"), "w", encoding="utf-8") as f:
        json.dump({"vocab": SPECIAL + GIVEN + vocab, "corpus": corpus,
                   "step_names": {k: [s for s, _ in v] for k, v in TREES.items()},
                   "source": {"folders": args.source or ["(tag screening, default)"], "requests": args.requests,
                              "solo": len(solo), "pair": len(pair),
                              "pretrain_requests": getattr(args, "pretrain_requests", None), "pretrain_lines": n_pre,
                              "extra": getattr(args, "extra", None), "keeps": getattr(args, "keeps", None),
                              "keeps_lines": n_keeps}},
                  f, ensure_ascii=False)
    print(len(corpus), "lines,", len(vocab), "tags",
          f"({len(solo)} one girl, {len(pair)} girl and boy, {n_pre} pretraining)")


def encode(line, ix, rng, given_p=0.0, arch="r6"):
    """The token ids of a line, its steps shuffled inside (with step 4 ordered by wardrobe slot sub-steps in r6,
    or all steps ordered by coarse-to-fine scene_substep in r8), and the positions whose prediction is not learnt.

    With probability `given_p` (and when the vocabulary has the markers) a few of the line's tags are shown first
    as `<given> ... </given>` after her block and left out of the rest: the model learns to write a scene around
    tags it is handed, wherever they belong (a required tag at generation goes there)."""
    her, by = [], collections.defaultdict(list)
    rt = line["rating"]
    for t, s in zip(line["tags"], line["steps"]):
        if s == 0:
            her.append(t)
        else:
            sub = scene_substep(t, s, rt) if arch == "r8" else (wear_substep(t) if s == 4 else (0, 0))
            by[(s, sub)].append(t)
    rest = [t for k in sorted(by) for t in by[k]]
    given = []
    if given_p and "<given>" in ix and len(rest) >= 3 and rng.random() < given_p:
        given = rng.sample(rest, rng.randint(1, min(4, len(rest) - 2)))
    given_set = set(given)
    order = []
    for k in sorted(by):
        g = [t for t in by[k] if t not in given_set]
        if len(g) > 1:
            rng.shuffle(g)
        order += g
    rng.shuffle(her)
    head = ["<bos>", f"<cast={line['cast']}>", f"<rating={line['rating']}>",
            "<stage=none>" if line["stage"] is None else f"<stage={line['stage']}>",
            len_token(len(her) + len(given) + len(order))]
    toks = head + her
    skip = set()
    if given:
        skip = set(range(len(toks), len(toks) + len(given) + 2))     # the block is handed in, not written
        toks += ["<given>"] + given + ["</given>"]
    toks += order
    ids = [ix[t] for t in toks if t in ix] + [ix["<eos>"]]
    return ids[:CTX + 1], skip


def model(V, dim=256, layers=4, heads=4, dropout=0.1, arch="r6", arch_meta=None):
    import torch
    import torch.nn as nn

    if arch == "r8":
        dim, layers, heads = 384, 6, 6
        meta = arch_meta or {"n_heads": 64, "n_mods": 64, "n_facets": 32,
                             "head_ids": [0] * V, "mod1_ids": [0] * V, "mod2_ids": [0] * V, "facet_ids": [0] * V}

        class GPT_R8(nn.Module):
            """Factor M=1 (r8):
            1. Compositional Factorized Tag Embeddings: e(t) = e_id(t) + gate * Proj(e_head || e_mod || e_facet)
            2. Hierarchical Structural Positional Encoding: pos_emb(i) + struct_emb(facet_id[x_i])
            3. Scaled Backbone (6 layers, 384 dim, 6 heads) + Dual-Head Preference Residual Adapter."""
            def __init__(self):
                super().__init__()
                self.tok = nn.Embedding(V, dim)
                self.pos = nn.Embedding(CTX, dim)
                sub_dim = dim // 3
                self.head_emb = nn.Embedding(meta["n_heads"], sub_dim)
                self.mod_emb = nn.Embedding(meta["n_mods"], sub_dim, padding_idx=0)
                self.facet_emb = nn.Embedding(meta["n_facets"], sub_dim)
                self.comp_proj = nn.Linear(3 * sub_dim, dim, bias=False)
                self.comp_gate = nn.Parameter(torch.tensor(0.25))
                self.struct_emb = nn.Embedding(meta["n_facets"], dim)

                self.register_buffer("head_ids", torch.tensor(meta["head_ids"], dtype=torch.long))
                self.register_buffer("mod1_ids", torch.tensor(meta["mod1_ids"], dtype=torch.long))
                self.register_buffer("mod2_ids", torch.tensor(meta["mod2_ids"], dtype=torch.long))
                self.register_buffer("facet_ids", torch.tensor(meta["facet_ids"], dtype=torch.long))

                layer = nn.TransformerEncoderLayer(dim, heads, 4 * dim, dropout, batch_first=True, norm_first=True)
                self.body = nn.TransformerEncoder(layer, layers)
                self.norm = nn.LayerNorm(dim)
                # Dual-Head Preference Residual Adapter (low-rank bottleneck)
                self.pref_down = nn.Linear(dim, 64, bias=False)
                self.pref_up = nn.Linear(64, V, bias=False)
                nn.init.zeros_(self.pref_up.weight)
                self.pref_scale = nn.Parameter(torch.tensor(0.25))
                self.use_pref = True
                self.register_buffer("mask", torch.triu(torch.full((CTX, CTX), float("-inf")), 1))

            def _comp_weight(self):
                c = torch.cat([
                    self.head_emb(self.head_ids),
                    self.mod_emb(self.mod1_ids) + self.mod_emb(self.mod2_ids),
                    self.facet_emb(self.facet_ids),
                ], dim=-1)
                return self.tok.weight + torch.tanh(self.comp_gate) * self.comp_proj(c)

            def tag_embeddings(self):
                with torch.no_grad():
                    return self._comp_weight().detach()

            def forward(self, x):
                n = x.shape[1]
                w_comp = self._comp_weight()
                h = (
                    w_comp[x]
                    + self.pos(torch.arange(n, device=x.device))
                    + self.struct_emb(self.facet_ids[x])
                )
                h = self.norm(self.body(h, mask=self.mask[:n, :n], is_causal=True))
                logits = torch.matmul(h, w_comp.t())
                if self.use_pref:
                    delta = self.pref_up(torch.nn.functional.gelu(self.pref_down(h)))
                    logits = logits + torch.tanh(self.pref_scale) * delta
                return logits

        return GPT_R8()

    class GPT(nn.Module):
        def __init__(self):
            super().__init__()
            self.tok = nn.Embedding(V, dim)
            self.pos = nn.Embedding(CTX, dim)
            layer = nn.TransformerEncoderLayer(dim, heads, 4 * dim, dropout, batch_first=True, norm_first=True)
            self.body = nn.TransformerEncoder(layer, layers)
            self.norm = nn.LayerNorm(dim)
            self.out = nn.Linear(dim, V, bias=False)
            self.out.weight = self.tok.weight
            self.register_buffer("mask", torch.triu(torch.full((CTX, CTX), float("-inf")), 1))

        def tag_embeddings(self):
            return self.tok.weight.detach()

        def forward(self, x):
            n = x.shape[1]
            h = self.tok(x) + self.pos(torch.arange(n, device=x.device))
            h = self.body(h, mask=self.mask[:n, :n], is_causal=True)
            return self.out(self.norm(h))
    return GPT()


def save_atomic(obj, path):
    import torch
    tmp = path + ".tmp"
    torch.save(obj, tmp)
    os.replace(tmp, path)


def train(args):
    """Two stages when the corpus has pretraining lines: `--pretrain-epochs` over every line, then the source
    lines alone, stopping after `--patience` epochs without a better held-out loss (held-out: 5% of the source
    lines, never trained on). `--device auto` takes the GPU for an epoch only while ComfyUI is idle and has room."""
    import torch
    from hierarchy import line_stage
    from treegen import Facets, rating, step_of
    out_dir = getattr(args, "out", None) or OUT
    arch = getattr(args, "arch", "r6") or "r6"
    with open(os.path.join(out_dir, "corpus.json"), encoding="utf-8") as f:
        data = json.load(f)
    vocab = data["vocab"]
    ix = {t: i for i, t in enumerate(vocab)}
    corpus = data["corpus"]
    rng = random.Random(0)
    mine = [i for i, L in enumerate(corpus) if not L.get("pre")]
    pre = [i for i, L in enumerate(corpus) if L.get("pre")]
    pre_lib = [i for i, L in enumerate(corpus) if L.get("pre") and not L.get("extra")]
    pre_extra = [i for i, L in enumerate(corpus) if L.get("extra")]
    rng.shuffle(mine)
    hold = set(mine[: len(mine) // 20])               # 5% of the source lines held out, never trained on
    given_p = getattr(args, "given", 0.0) or 0.0
    pre_epochs = (getattr(args, "pretrain_epochs", 0) or 0) if pre else 0
    keeps_weight = max(1, int(getattr(args, "keeps_weight", 4) or 4))

    arch_meta = build_comp_tables(vocab, corpus) if arch == "r8" else None

    # Load contrastive preference pairs for DPO margin loss when arch == "r8"
    pref_pairs = []
    pairs_path = getattr(args, "pairs", None)
    if arch == "r8" and pairs_path and os.path.exists(pairs_path):
        with open(pairs_path, encoding="utf-8") as f:
            raw_pairs = json.load(f).get("pairs", [])
        fac = Facets([t for t in vocab if not t.startswith("<")])
        refine_facets(fac)
        for P in raw_pairs:
            rt = P.get("rating", "sfw")
            pos_tags = [t for t in P["pos"] if t in ix and t not in CAST_TAGS]
            neg_tags = [t for t in P["neg"] if t in ix and t not in CAST_TAGS]
            if len(pos_tags) < 4 or len(neg_tags) < 4:
                continue
            st_pos = line_stage(pos_tags) if rt == "nsfw" else None
            st_neg = line_stage(neg_tags) if rt == "nsfw" else None
            pos_line = {
                "cast": P["cast"], "rating": rt,
                "stage": None if st_pos is None else int(round(st_pos)),
                "tags": pos_tags, "steps": [step_of(rt, fac(t)) for t in pos_tags],
            }
            neg_line = {
                "cast": P["cast"], "rating": rt,
                "stage": None if st_neg is None else int(round(st_neg)),
                "tags": neg_tags, "steps": [step_of(rt, fac(t)) for t in neg_tags],
            }
            pref_pairs.append((pos_line, neg_line))
        print(f"[r8 DPO] Loaded {len(pref_pairs)} valid preference pairs from {pairs_path}", flush=True)

    def device():
        if args.device in ("cuda", "cpu"):
            return args.device
        if not torch.cuda.is_available():
            return "cpu"
        try:
            import urllib.error
            import urllib.request
            with urllib.request.urlopen(COMFY + "/queue", timeout=3) as resp:
                q = json.loads(resp.read())
            busy = bool(q.get("queue_running") or q.get("queue_pending"))
        except Exception as exc:
            if not isinstance(exc, (OSError, TimeoutError, urllib.error.URLError)):
                print(f"! lm.device ComfyUI check error: {exc}", file=sys.stderr, flush=True)
            busy = False
        free = torch.cuda.mem_get_info()[0] / 2 ** 30
        return "cuda" if not busy and free > 4 else "cpu"

    dev = device()
    net = model(len(vocab), arch=arch, arch_meta=arch_meta).to(dev)
    # Decoupled weight decay: all embedding tables and 1D norms/gates have weight_decay=0.0
    no_decay_ids = {id(net.tok.weight), id(net.pos.weight)}
    if arch == "r8":
        no_decay_ids |= {
            id(net.head_emb.weight), id(net.mod_emb.weight),
            id(net.facet_emb.weight), id(net.struct_emb.weight),
        }
    decay_params = [p for p in net.parameters() if id(p) not in no_decay_ids and p.ndim >= 2]
    no_decay_params = [p for p in net.parameters() if id(p) in no_decay_ids or p.ndim < 2]
    opt = torch.optim.AdamW([
        {"params": decay_params, "weight_decay": 0.05},
        {"params": no_decay_params, "weight_decay": 0.0},
    ], lr=args.lr)
    ckpt = os.path.join(out_dir, "ckpt.pt")
    best_path = os.path.join(out_dir, "best.pt")
    start, best, best_epoch = 0, None, 0
    init = getattr(args, "init", None)
    if init and not os.path.exists(ckpt):
        # fine-tuning goes on from another model's weights (same corpus and vocabulary: replay.py)
        st = torch.load(os.path.join(init, "best.pt"), map_location=dev, weights_only=False)
        assert st["vocab"] == vocab, "--init needs the same vocabulary"
        net.load_state_dict(st["model"])
        print("starting from", init, "epoch", st["epoch"], flush=True)
    if os.path.exists(ckpt):
        st = torch.load(ckpt, map_location=dev, weights_only=False)
        net.load_state_dict(st["model"])
        if len(st["opt"].get("param_groups", ())) == len(opt.param_groups):
            opt.load_state_dict(st["opt"])
        start = st["epoch"]
        rng.setstate(st["rng"])
        best, best_epoch = st.get("best", st["held_out"]), st.get("best_epoch", st["epoch"])
        if not os.path.exists(best_path):
            save_atomic({"model": st["model"], "epoch": start, "vocab": vocab, "held_out": st["held_out"],
                         "arch": arch, "arch_meta": arch_meta}, best_path)
        print("continuing after epoch", start, flush=True)
        if start >= pre_epochs and args.patience and start - best_epoch >= args.patience:
            # a run that had already stopped: restarting it (to swap it in) trains nothing more
            print(f"already stopped; best epoch {best_epoch} (held out {best:.3f}, perplexity {math.exp(best):.0f})",
                  flush=True)
            return
    pad = ix["<pad>"]

    def move(to):
        nonlocal dev
        if to == dev:
            return
        net.to(to)
        for state in opt.state.values():
            for k, v in state.items():
                if torch.is_tensor(v):
                    state[k] = v.to(to)
        dev = to
        if to == "cpu":
            torch.cuda.empty_cache()

    def batches(items, size):
        for k in range(0, len(items), size):
            chunk = items[k:k + size]
            L = max(len(s) for s, _ in chunk)
            x = torch.full((len(chunk), L), pad, dtype=torch.long)
            no = torch.zeros((len(chunk), L), dtype=torch.bool)
            for i, (s, skip) in enumerate(chunk):
                x[i, :len(s)] = torch.tensor(s)
                for j in skip:
                    if 0 < j < len(s):
                        no[i, j - 1] = True           # token j is predicted at position j-1
            yield x.to(dev), no.to(dev)

    def loss_of(x, no):
        logits = net(x[:, :-1])
        y = x[:, 1:].clone()
        y[y == pad] = -100
        y[:, :4] = -100                               # the plan is given, not predicted
        y[no[:, :-1]] = -100                          # nor is a <given> block
        return torch.nn.functional.cross_entropy(logits.reshape(-1, logits.shape[-1]), y.reshape(-1),
                                                 ignore_index=-100)

    def seq_logprob(x):
        logits = net(x[:, :-1])
        logp = torch.nn.functional.log_softmax(logits, dim=-1)
        y = x[:, 1:]
        valid = (y != pad).float()
        valid[:, :4] = 0.0
        tok_lp = logp.gather(-1, y.unsqueeze(-1)).squeeze(-1) * valid
        return tok_lp.sum(dim=-1) / valid.sum(dim=-1).clamp(min=1.0)

    def dpo_batch_loss(pair_chunk):
        pos_seqs = [encode(p, ix, rng, 0.0, arch)[0] for p, _ in pair_chunk]
        neg_seqs = [encode(n, ix, rng, 0.0, arch)[0] for _, n in pair_chunk]
        Lp = max(len(s) for s in pos_seqs)
        Ln = max(len(s) for s in neg_seqs)
        xp = torch.full((len(pair_chunk), Lp), pad, dtype=torch.long, device=dev)
        xn = torch.full((len(pair_chunk), Ln), pad, dtype=torch.long, device=dev)
        for i, s in enumerate(pos_seqs):
            xp[i, :len(s)] = torch.tensor(s, device=dev)
        for i, s in enumerate(neg_seqs):
            xn[i, :len(s)] = torch.tensor(s, device=dev)
        lp_pos = seq_logprob(xp)
        lp_neg = seq_logprob(xn)
        # Contrastive preference margin loss (beta=2.0, margin=0.15)
        return -torch.nn.functional.logsigmoid(2.0 * (lp_pos - lp_neg - 0.15)).mean()

    base_mine = [i for i in mine if i not in hold]
    kept_mine = [i for i in base_mine if corpus[i].get("kept")]
    for ep in range(start, args.epochs):
        move(device())
        pretraining = ep < pre_epochs
        if arch == "r8":
            net.use_pref = not pretraining
        use = list(base_mine)
        if not pretraining and kept_mine and keeps_weight > 1:
            use += kept_mine * (keeps_weight - 1)
        if pretraining:
            use += pre
        else:
            replay = getattr(args, "replay", 0.0) or 0.0
            if replay and pre:
                # Stratified replay (r6_argon): draw equal shares from Danbooru bridging lines (`pre_extra`) and
                # library pretraining lines (`pre_lib`) so bridge vocabulary is never starved during fine-tuning.
                n_rep = int(replay * len(base_mine))
                if pre_extra and pre_lib:
                    n_ext = min(len(pre_extra), n_rep // 2)
                    n_lib = min(len(pre_lib), n_rep - n_ext)
                    use += rng.sample(pre_extra, n_ext) + rng.sample(pre_lib, n_lib)
                else:
                    use += rng.sample(pre, min(len(pre), n_rep))
        net.train()
        items = [encode(corpus[i], ix, rng, given_p, arch) for i in use]
        rng.shuffle(items)
        tot, n = 0.0, 0
        for b_idx, (x, no) in enumerate(batches(items, 64)):
            loss = loss_of(x, no)
            if not pretraining and arch == "r8" and pref_pairs and b_idx % 4 == 0:
                p_chunk = rng.sample(pref_pairs, min(32, len(pref_pairs)))
                loss = loss + 0.20 * dpo_batch_loss(p_chunk)
            opt.zero_grad()
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            opt.step()
            tot += float(loss.detach()) * len(x)
            n += len(x)
        net.eval()
        with torch.no_grad():
            hold_items = [encode(corpus[i], ix, random.Random(i), 0.0, arch) for i in sorted(hold)]
            hl = [float(loss_of(x, no)) * len(x) for x, no in batches(hold_items, 128)]
        hloss = sum(hl) / len(hold_items)
        if dev == "cuda":
            # give back what the epoch's batches cached: else the next epoch's room check (and ComfyUI) sees this
            # training's own leftovers as taken (2026-10-16: the Danbooru run fell to the CPU after one GPU epoch)
            del x, no
            torch.cuda.empty_cache()
        if pretraining:
            best_epoch = ep + 1                       # the stopping clock starts with fine-tuning
        else:
            best = min(best, hloss) if best is not None else hloss
            if hloss <= best:
                best_epoch = ep + 1
                # the model as it reads lines it never saw best: what the generator loads (best.pt)
                save_atomic({"model": net.state_dict(), "epoch": ep + 1, "vocab": vocab, "held_out": hloss,
                             "arch": arch, "arch_meta": arch_meta},
                            best_path)
        mark = "  best" if best_epoch == ep + 1 and not pretraining else ""
        print(f"epoch {ep + 1}{' (pretraining)' if pretraining else ''} on {dev}: train {tot / n:.3f}  "
              f"held out {hloss:.3f} (perplexity {math.exp(hloss):.0f}){mark}", flush=True)
        save_atomic({"model": net.state_dict(), "opt": opt.state_dict(), "epoch": ep + 1, "rng": rng.getstate(),
                     "vocab": vocab, "held_out": hloss, "best": best, "best_epoch": best_epoch,
                     "arch": arch, "arch_meta": arch_meta}, ckpt)
        if not pretraining and args.patience and ep + 1 - best_epoch >= args.patience:
            print(f"no better held-out loss for {args.patience} epochs: stopped; best epoch {best_epoch} "
                  f"(held out {best:.3f}, perplexity {math.exp(best):.0f})", flush=True)
            break


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["build", "train"])
    ap.add_argument("--epochs", type=int, default=20)
    ap.add_argument("--lr", type=float, default=5e-4)
    ap.add_argument("--source", action="append", help="build: a picture folder to learn from (repeatable)")
    ap.add_argument("--requests", help="build: the library export to read (default: preference-lab/solo/requests.jsonl)")
    ap.add_argument("--device", choices=["cuda", "cpu", "auto"], help="train: auto = the GPU while ComfyUI is idle")
    ap.add_argument("--pretrain-requests", help="build: a library export whose other prompts pretrain the model")
    ap.add_argument("--pretrain-epochs", type=int, default=0, help="train: epochs over every line before fine-tuning")
    ap.add_argument("--extra", help="build: more pretraining lines (danbooru_bridge.json)")
    ap.add_argument("--keeps", help="build: kept v3 prompts as the user's own lines (loop.py retrain)")
    ap.add_argument("--keeps-weight", type=int, default=4,
                    help="train: oversampling weight for kept v3 prompts during fine-tuning")
    ap.add_argument("--given", type=float, default=0.0, help="train: share of lines shown with a <given> block")
    ap.add_argument("--replay", type=float, default=0.0, help="train: pretraining lines mixed into fine-tuning, as a "
                                                              "share of the fine-tuning lines")
    ap.add_argument("--arch", choices=["r6", "r8"], default="r6", help="train: architecture (r6=base, r8=Factor M)")
    ap.add_argument("--pairs", help="train: preference_pairs.json for r8 DPO margin loss during fine-tuning")
    ap.add_argument("--init", help="train: start from this model folder's best.pt (same vocabulary)")
    ap.add_argument("--out", help="build/train: target model directory (default: DATA/lm)")
    ap.add_argument("--patience", type=int, default=10, help="train: stop after this many epochs without a better "
                                                               "held-out loss (0: run all --epochs)")
    a = ap.parse_args()
    {"build": build, "train": train}[a.cmd](a)
