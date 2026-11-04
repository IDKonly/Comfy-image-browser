"""Retrain the production generator's two taste adapters from the folders as they are now (2026-11-03):
LoRA_ts on `output/tag screening`, LoRA_keep on `output/_Keep` plus every v3 picture the user kept. The Danbooru
base, its vocabulary and LoRA_fail stay as they are; a tag the vocabulary does not know is left out of its line.

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.lora_retrain scan  [--export]
        what would be trained: lines per split, against the suite in use
    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.lora_retrain train [--export] [--only ts|keep]
                                                                          [--device auto|cpu|cuda]
        --export   bring the library export up to date first (preference-lab --index, then --export): the folders
                   are read from that export, and pictures added since it was written are not in it
        --device   auto = the GPU only while ComfyUI does not answer (no GPU job beside ComfyUI); the CPU takes
                   ~6-8 min an epoch per adapter, up to 20 epochs each (stops after 5 without a better held-out loss)

The new corpus and each finished adapter wait in lm_lora_suite_next/, so a stopped `train` goes on from the adapter
it was on (without exporting again; `--fresh` starts over); the suite in use changes only at the end, the old files
kept in lm_lora_suite/prev_<time>/.
Kept v3 pictures that are near-copies of the user's own lines (Jaccard >= 0.6, r10's rule) are trained on like any
other keep: the user's choice of them is taste too (user, 2026-11-04, though near-copies do not count as wanted
output when arms are compared). `--no-near-copies` leaves them out.
"""
import argparse
import collections
import datetime
import glob
import hashlib
import json
import os
import random
import shutil
import subprocess
import sys
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.join(TOOLS, "multicast"), os.path.join(TOOLS, "autoloop")]

from v3.evalround import LAB as LAB_RELEASE  # noqa: E402
from v3.lm import GIVEN, SPECIAL, refine_facets, save_atomic, under  # noqa: E402
from v3.lora_lm import SUITE_DIR, suite_line  # noqa: E402
from v3.loop import REQUESTS, sorted_renders  # noqa: E402
from v3.store import connect, tags_of  # noqa: E402

OUTPUT = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output"
TAG_SCREENING = os.path.join(OUTPUT, "tag screening")
KEEP = os.path.join(OUTPUT, "_Keep")
NEXT = SUITE_DIR + "_next"
COMFY = "http://127.0.0.1:8188"
NEAR = 0.6
# the newest build of the app's lab: the release one (2026-10-09) predates the database's schema versioning
# (2026-10-17), so it must not write to the database (--index); target_test is where this session builds
LABS = [os.path.join(os.path.dirname(os.path.dirname(LAB_RELEASE)), "..", "..", "target_test", "release",
                     "preference-lab.exe"), LAB_RELEASE]
# as train_all trained them (lora_lm.py): weights while training, epochs at most, learning rate
TASKS = {"ts": ({"ts": 1.0, "keep": 0.0, "fail": 0.0}, 20, 1.5e-3),
         "keep": ({"ts": 0.0, "keep": 1.0, "fail": 0.0}, 20, 1.5e-3)}


def latest_export():
    """The newest library export beside the one loop.py names (requests_<date>.jsonl)."""
    found = sorted(glob.glob(os.path.join(os.path.dirname(REQUESTS), "requests_*.jsonl")), key=os.path.getmtime)
    return found[-1] if found else REQUESTS


def lab():
    have = [p for p in LABS if os.path.exists(p)]
    newest = max(have, key=os.path.getmtime)
    if os.path.getmtime(newest) < datetime.datetime(2026, 10, 17).timestamp():
        sys.exit(f"{newest} predates the database's schema versioning: build preference-lab again "
                 "(src-tauri: set CARGO_TARGET_DIR=..\target_test & cargo build --release --bin preference-lab)")
    return newest


def export_library():
    """preference-lab --index (new pictures into its database), then --export <requests_<today>.jsonl>."""
    out = os.path.join(os.path.dirname(REQUESTS), f"requests_{datetime.date.today():%Y-%m-%d}.jsonl")
    exe = lab()
    print(f"library: indexing new pictures ({exe}) ...", flush=True)
    subprocess.run([exe, "--index"], check=True)
    subprocess.run([exe, "--export", out + ".part"], check=True)
    os.replace(out + ".part", out)
    return out


def comfy_up():
    try:
        urllib.request.urlopen(COMFY + "/queue", timeout=3)
        return True
    except OSError:
        return False


def v3_rounds(con):
    return sorted({r for r, in con.execute(
        "SELECT DISTINCT json_extract(payload, '$.round') FROM job WHERE kind = 'render'") if r})


def gather(requests, with_near=True, on_disk=True):
    """The taste lines as they are now: (cast, tags, origin) for tag screening and for keep. on_disk: only pictures
    still there (2026-11-03: the export still listed ~1,700 _Keep pictures no longer on disk)."""
    from multicast import library
    from v3.r10_round import Near

    def inside(folder):
        test = under([folder])
        return (lambda f: test(f) and os.path.exists(f)) if on_disk else test
    s_ts, p_ts = library(only=inside(TAG_SCREENING), requests=requests)
    s_kp, p_kp = library(only=inside(KEEP), requests=requests)
    ts = [("solo", T, None) for T in s_ts] + [("pair", T, None) for T in p_ts]
    keep = [("solo", T, "folder") for T in s_kp] + [("pair", T, "folder") for T in p_kp]
    near = None if with_near else Near([(c, T) for c, T, _ in ts + keep])
    seen = {tuple(T) for _, T, _ in keep}
    n_near = collections.Counter()
    for rnd, _, cast, text, v in sorted_renders(v3_rounds(connect())):
        if v != "keep":
            continue
        T = [t.replace("_", " ").strip() for t in tags_of(text) if t.strip()]
        if tuple(T) in seen:
            continue
        seen.add(tuple(T))
        if near and near(cast, frozenset(T)) >= NEAR:
            n_near[rnd] += 1
            continue
        keep.append((cast, T, rnd))
    return ts, keep, n_near


def build(data, requests, with_near, splits, on_disk=True):
    """The suite's corpus with the lines of `splits` (ts, keep) made again; every other line as it was."""
    from treegen import Facets
    fac = Facets(data["vocab"][len(SPECIAL) + len(GIVEN):])
    refine_facets(fac)
    ts, keep, n_near = gather(requests, with_near, on_disk)
    redo = set(splits) | ({"keep_hold_r78"} if "keep" in splits else set())   # r9's held-out keeps: trained on now
    lines = [L for L in data["corpus"] if L["split"] not in redo]
    lost = collections.Counter()
    for split, src in (("ts", ts), ("keep", keep)):
        if split not in splits:
            continue
        for cast, T, origin in src:
            L = suite_line(fac, cast, T, split, origin=origin)
            if L:
                lines.append(L)
            else:
                lost[split] += 1
    return lines, lost, n_near


def report(old, new, lost, n_near):
    def count(corpus):
        return collections.Counter(L["split"] for L in corpus)
    o, n = count(old), count(new)
    print(f"{'split':14s} {'in use':>7s} {'now':>7s}")
    for sp in sorted(set(o) | set(n)):
        print(f"{sp:14s} {o[sp]:7d} {n[sp]:7d}")
    had = {(L["split"], tuple(L["tags"])) for L in old}
    for sp in ("ts", "keep"):
        new_lines = sum((sp, tuple(L["tags"])) not in had for L in new if L["split"] == sp)
        print(f"  {sp}: {new_lines} lines not in the suite in use; {lost[sp]} left out (fewer than 4 known tags)")
    by = collections.Counter(L.get("origin") for L in new if L["split"] == "keep")
    print("  keep by origin:", dict(by.most_common()))
    if n_near:
        print(f"  kept near-copies left out: {sum(n_near.values())}", dict(n_near.most_common()))


def signature(corpus):
    return hashlib.sha1(json.dumps([(L["split"], L["tags"]) for L in corpus], ensure_ascii=False).encode()).hexdigest()


def scan(args):
    data = json.load(open(os.path.join(SUITE_DIR, "corpus.json"), encoding="utf-8"))
    requests = export_library() if args.export else latest_export()
    print("library export:", requests, flush=True)
    lines, lost, n_near = build(data, requests, not args.no_near_copies, list(TASKS))
    report(data["corpus"], lines, lost, n_near)


def train(args):
    import torch
    from v3.lora_lm import LoRAAdapter, MultiLoRAGPT, loss_of, make_batches, train_lora
    from v3.lm import encode

    if args.device == "cuda" and comfy_up():
        sys.exit("ComfyUI is running: no GPU job beside it (use --device cpu, or stop ComfyUI first)")
    dev = args.device if args.device != "auto" else ("cuda" if torch.cuda.is_available() and not comfy_up() else "cpu")
    os.makedirs(NEXT, exist_ok=True)
    data = json.load(open(os.path.join(SUITE_DIR, "corpus.json"), encoding="utf-8"))
    names = [args.only] if args.only else list(TASKS)
    staged = os.path.join(NEXT, "corpus.json")
    nxt = json.load(open(staged, encoding="utf-8")) if os.path.exists(staged) and not args.fresh else None
    if nxt and nxt["splits"] == names and nxt["near_copies"] == (not args.no_near_copies):
        print(f"going on with the corpus in {NEXT} (built {nxt['built']})", flush=True)
    else:
        requests = export_library() if args.export else latest_export()
        print("library export:", requests, flush=True)
        lines, lost, n_near = build(data, requests, not args.no_near_copies, names)
        report(data["corpus"], lines, lost, n_near)
        nxt = dict(data, corpus=lines, split_counts=dict(collections.Counter(L["split"] for L in lines)),
                   built=f"{datetime.datetime.now():%Y-%m-%d %H:%M}", requests=requests, sig=signature(lines),
                   splits=names, near_copies=not args.no_near_copies)
        for f in glob.glob(os.path.join(NEXT, "lora_*.pt")):
            os.remove(f)                                  # adapters of an earlier corpus
        tmp = staged + ".tmp"
        json.dump(nxt, open(tmp, "w", encoding="utf-8"), ensure_ascii=False)
        os.replace(tmp, staged)

    corpus = nxt["corpus"]
    ix = {t: i for i, t in enumerate(nxt["vocab"])}
    pad = ix["<pad>"]
    net = MultiLoRAGPT(len(nxt["vocab"]), nxt["comp_meta"]).to(dev)
    net.load_state_dict(torch.load(os.path.join(SUITE_DIR, "best.pt"), map_location=dev, weights_only=False)["model"])
    by = collections.defaultdict(list)
    for i, L in enumerate(corpus):
        by[L["split"]].append(i)
    split = {}                                  # held-out lines fixed by the corpus alone: a rerun keeps them
    for name in TASKS:
        idx = by[name][:]
        random.Random(f"val-{name}").shuffle(idx)
        cut = int(0.05 * len(idx))
        split[name] = idx[cut:], idx[:cut]
    had = {(L["split"], tuple(L["tags"])) for L in data["corpus"]}

    def val_of(items):
        with torch.no_grad():
            return sum(float(loss_of(net, x, no, pad)) * len(x) for x, no in make_batches(items, pad, dev, 128)) / len(items)
    print(f"device {dev}; training {names}", flush=True)
    for name in names:
        tr, va = split[name]
        out = os.path.join(NEXT, f"lora_{name}.pt")
        if os.path.exists(out):
            st = torch.load(out, map_location=dev, weights_only=False)
            if st.get("sig") == nxt["sig"]:
                net.loras[name].load_state_dict(st["lora"])
                print(f"LoRA_{name}: done before ({st['note']})", flush=True)
                continue
        # held-out lines the adapter in use never saw: the fair comparison (it trained on the rest)
        fresh = [encode(corpus[i], ix, random.Random(i), 0.0, "r8") for i in va
                 if (name, tuple(corpus[i]["tags"])) not in had]
        w_cfg, max_ep, lr = TASKS[name]
        net.set_lora_weights(**w_cfg)
        net.eval()
        old = val_of(fresh) if fresh else None
        print(f"\n=== LoRA_{name}: {len(tr)} train, {len(va)} val ({len(fresh)} new since the suite in use) ===",
              flush=True)
        torch.manual_seed(901)
        net.loras[name] = LoRAAdapter(len(nxt["vocab"]), net.dim, net.n_layers).to(dev)   # trained afresh
        sd, val = train_lora(net, name, corpus, tr, va, ix, pad, dev, random.Random(f"train-{name}"), w_cfg, False,
                             max_ep, lr)
        net.loras[name].load_state_dict(sd)
        net.eval()
        note = f"val {val:.3f}"
        if fresh:
            note += f"; on the {len(fresh)} new held-out lines {val_of(fresh):.3f}, the adapter in use {old:.3f}"
        save_atomic({"lora": sd, "val": val, "note": note, "sig": nxt["sig"]}, out)
        print(f"LoRA_{name}: {note}", flush=True)

    # into use: the old files aside, then the new corpus, adapters and full checkpoint
    prev = os.path.join(SUITE_DIR, f"prev_{datetime.datetime.now():%Y%m%d_%H%M}")
    os.makedirs(prev)
    for f in ("corpus.json", "best.pt", "lora_ts.pt", "lora_keep.pt"):
        if os.path.exists(os.path.join(SUITE_DIR, f)):
            shutil.copy2(os.path.join(SUITE_DIR, f), prev)
    for name in names:
        torch.save(net.loras[name].state_dict(), os.path.join(SUITE_DIR, f"lora_{name}.pt"))
    st = torch.load(os.path.join(SUITE_DIR, "best.pt"), map_location="cpu", weights_only=False)
    st["model"] = {k: v.cpu() for k, v in net.state_dict().items()}
    st["retrained"] = {"at": f"{datetime.datetime.now():%Y-%m-%d %H:%M}", "loras": names, "corpus": nxt["built"]}
    save_atomic(st, os.path.join(SUITE_DIR, "best.pt"))
    keep_keys = {k: v for k, v in nxt.items() if k not in ("built", "requests", "sig", "splits", "near_copies")}
    tmp = os.path.join(SUITE_DIR, "corpus.json.tmp")
    json.dump(keep_keys, open(tmp, "w", encoding="utf-8"), ensure_ascii=False)
    os.replace(tmp, os.path.join(SUITE_DIR, "corpus.json"))
    shutil.rmtree(NEXT)
    print(f"\nin use now: {SUITE_DIR} (the earlier files in {prev})", flush=True)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("scan", "train"):
        p = sub.add_parser(name)
        p.add_argument("--export", action="store_true", help="bring the library export up to date first")
        p.add_argument("--no-near-copies", action="store_true", help="leave kept near-copies out")
        if name == "train":
            p.add_argument("--fresh", action="store_true", help="build the corpus again, not go on with a stopped run")
            p.add_argument("--only", choices=list(TASKS))
            p.add_argument("--device", default="auto", choices=["auto", "cpu", "cuda"])
    a = ap.parse_args()
    {"scan": scan, "train": train}[a.cmd](a)


if __name__ == "__main__":
    main()
