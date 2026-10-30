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
sys.path[:0] = [TOOLS, os.path.join(TOOLS, "multicast"), os.path.join(TOOLS, "autoloop")]
OUT = os.path.join(os.environ["APPDATA"], "com.kill9.comfyview", "preference-lab", "v3", "lm")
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
        kept = [(L["cast"], L["tags"], "kept") for L in json.load(open(args.keeps, encoding="utf-8"))["lines"]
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
        extra = json.load(open(args.extra, encoding="utf-8"))["lines"]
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
    json.dump({"vocab": SPECIAL + GIVEN + vocab, "corpus": corpus,
               "step_names": {k: [s for s, _ in v] for k, v in TREES.items()},
               "source": {"folders": args.source or ["(tag screening, default)"], "requests": args.requests,
                          "solo": len(solo), "pair": len(pair),
                          "pretrain_requests": getattr(args, "pretrain_requests", None), "pretrain_lines": n_pre,
                          "extra": getattr(args, "extra", None), "keeps": getattr(args, "keeps", None),
                          "keeps_lines": n_keeps}},
              open(os.path.join(out_dir, "corpus.json"), "w", encoding="utf-8"), ensure_ascii=False)
    print(len(corpus), "lines,", len(vocab), "tags",
          f"({len(solo)} one girl, {len(pair)} girl and boy, {n_pre} pretraining)")


def encode(line, ix, rng, given_p=0.0):
    """The token ids of a line, its steps shuffled inside (with step 4 ordered by wardrobe slot sub-steps so
    paradigmatic substitutes share the same slot while cross-slot outfits stay sequential), and the positions
    whose prediction is not learnt.

    With probability `given_p` (and when the vocabulary has the markers) a few of the line's tags are shown first
    as `<given> ... </given>` after her block and left out of the rest: the model learns to write a scene around
    tags it is handed, wherever they belong (a required tag at generation goes there)."""
    her, by = [], collections.defaultdict(list)
    for t, s in zip(line["tags"], line["steps"]):
        if s == 0:
            her.append(t)
        else:
            sub = wear_substep(t) if s == 4 else (0, 0)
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


def model(V, dim=256, layers=4, heads=4, dropout=0.1):
    import torch
    import torch.nn as nn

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
    out_dir = getattr(args, "out", None) or OUT
    data = json.load(open(os.path.join(out_dir, "corpus.json"), encoding="utf-8"))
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

    def device():
        if args.device in ("cuda", "cpu"):
            return args.device
        if not torch.cuda.is_available():
            return "cpu"
        try:
            import urllib.request
            q = json.loads(urllib.request.urlopen("http://127.0.0.1:8188/queue", timeout=3).read())
            busy = bool(q.get("queue_running") or q.get("queue_pending"))
        except Exception:
            busy = False
        free = torch.cuda.mem_get_info()[0] / 2 ** 30
        return "cuda" if not busy and free > 4 else "cpu"

    dev = device()
    net = model(len(vocab)).to(dev)
    # Decoupled weight decay (r6_argon): embeddings (tok, pos) and norms have weight_decay=0.0 so rare/bridge
    # token embeddings do not decay toward zero on the 99% of batches where they do not appear.
    no_decay_ids = {id(net.tok.weight), id(net.pos.weight)}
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
            save_atomic({"model": st["model"], "epoch": start, "vocab": vocab, "held_out": st["held_out"]}, best_path)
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

    base_mine = [i for i in mine if i not in hold]
    kept_mine = [i for i in base_mine if corpus[i].get("kept")]
    for ep in range(start, args.epochs):
        move(device())
        pretraining = ep < pre_epochs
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
        items = [encode(corpus[i], ix, rng, given_p) for i in use]
        rng.shuffle(items)
        tot, n = 0.0, 0
        for x, no in batches(items, 64):
            loss = loss_of(x, no)
            opt.zero_grad()
            loss.backward()
            torch.nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            opt.step()
            tot += float(loss.detach()) * len(x)
            n += len(x)
        net.eval()
        with torch.no_grad():
            hold_items = [encode(corpus[i], ix, random.Random(i)) for i in sorted(hold)]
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
                save_atomic({"model": net.state_dict(), "epoch": ep + 1, "vocab": vocab, "held_out": hloss},
                            best_path)
        mark = "  best" if best_epoch == ep + 1 and not pretraining else ""
        print(f"epoch {ep + 1}{' (pretraining)' if pretraining else ''} on {dev}: train {tot / n:.3f}  "
              f"held out {hloss:.3f} (perplexity {math.exp(hloss):.0f}){mark}", flush=True)
        save_atomic({"model": net.state_dict(), "opt": opt.state_dict(), "epoch": ep + 1, "rng": rng.getstate(),
                     "vocab": vocab, "held_out": hloss, "best": best, "best_epoch": best_epoch}, ckpt)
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
    ap.add_argument("--init", help="train: start from this model folder's best.pt (same vocabulary)")
    ap.add_argument("--out", help="build/train: target model directory (default: DATA/lm)")
    ap.add_argument("--patience", type=int, default=10, help="train: stop after this many epochs without a better "
                                                               "held-out loss (0: run all --epochs)")
    a = ap.parse_args()
    {"build": build, "train": train}[a.cmd](a)
