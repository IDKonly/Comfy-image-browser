"""Whose is a tag? A tagger-read test, without anyone's say-so (user, 2026-10-09: the manual roles are
unsure, so they need a proof; find whether the gap between the tags asked for and the tags the tagger
reads can sort them).

Each tag is rendered alone with one person, twice on the same seeds:

    girl:  1girl, solo, <tag>, indoors
    boy:   1boy, solo, <tag>, indoors

and the WD tagger reads every picture: was the tag drawn (seen), and did the picture keep its one
person of the asked sex, or did someone else turn up (spawn), or did the person turn into the other
sex (flip)? The expected signatures:

    the girl's  — seen with the girl; with the boy, not seen, or he turns into a girl
    the boy's   — seen with the boy; with the girl, not seen, or she turns into a boy / a boy turns up
    no one's    — seen with both, neither changes (depiction, emotion)
    an act      — a partner turns up with both

The pilot renders tags whose answer is not in doubt, to see whether the signatures sort them; then the
borderline tags of manual_roles.tsv get the same test.

    python attrib_round.py run  --set pilot|sheet [--seeds 3]
    python attrib_round.py read --set pilot|sheet
"""
import argparse
import collections
import hashlib
import json
import os
import random
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
sys.path.insert(0, os.path.normpath(os.path.join(HERE, "..", "..", "src-tauri", "src")))
import auto_screen  # noqa: E402
from autoloop_real import COMFY, OUTPUT, RUNS, URL, WIDTH, HEIGHT  # noqa: E402

SEEN = 0.35
IN_FLIGHT = 6           # jobs queued at once
CONTEXTS = {"girl": "1girl, solo, {t}, indoors", "boy": "1boy, solo, {t}, indoors"}
# Tags whose answer is not in doubt (pilot): what the signatures must get right.
PILOT = {
    "girl": ["pleated skirt", "thighhighs", "twintails", "large breasts", "hair ribbon", "pantyhose", "bikini",
             "lace-trimmed panties"],
    "male": ["beard", "bald", "chest hair", "pectorals", "facial hair", "testicles"],
    "act": ["sex from behind", "fellatio", "missionary", "grabbing another's ass", "kiss", "hug", "cowgirl position"],
    "ownerless": ["blush", "sweat", "tears", "open mouth", "heavy breathing", "closed eyes", "trembling"],
}
OTHER_GIRL = ["1girl", "2girls", "multiple_girls"]
OTHER_BOY = ["1boy", "2boys", "multiple_boys", "male_focus"]


def tagger_name(t):
    return t.replace(" ", "_")


def tags_of(which):
    if which == "base":
        return [("", "base")]          # no tag: how often each context changes on its own
    if which == "pilot":
        return [(t, lab) for lab, ts in PILOT.items() for t in ts]
    rows = [l.rstrip("\n").split("\t") for l in open(os.path.join(HERE, "manual_roles.tsv"), encoding="utf-8-sig")
            if not l.startswith("#")][1:]
    return [(r[0], r[1] or "") for r in rows]


def run(args):
    run_dir = os.path.join(RUNS, "week1")
    template = json.load(open(os.path.join(run_dir, "template_api.json"), encoding="utf-8"))
    ui = json.load(open(os.path.join(run_dir, "template_ui.json"), encoding="utf-8"))
    folder = f"auto screening/multicast/attrib_{args.set}"
    saved = os.path.join(OUTPUT, *folder.split("/"))
    os.makedirs(saved, exist_ok=True)
    results = os.path.join(saved, "results.jsonl")
    done = {json.loads(l)["file"] for l in open(results, encoding="utf-8")} if os.path.exists(results) else set()
    jobs = []
    for k, (t, lab) in enumerate(tags_of(args.set)):
        for s in range(args.seeds):
            seed = random.Random(f"{t}-{s}").getrandbits(48)
            for ctx, form in CONTEXTS.items():
                # the sheet's rows move when `analyse` rewrites it: its pictures are named by the tag
                stem = f"t{k:03d}" if args.set != "sheet" else "s" + hashlib.sha1(t.encode("utf-8")).hexdigest()[:10]
                name = f"{stem}_{ctx}_{s}"
                if name not in done:
                    jobs.append({"file": name, "tag": t, "label": lab, "context": ctx, "seed": seed,
                                 "text": form.format(t=t).replace(", , ", ", ")})
    judge, device = auto_screen.tagger(COMFY)
    print(f"{len(jobs)} pictures into {saved} (tagger on {device})", flush=True)
    # a few at a time, so the week1 loop's own jobs get between them instead of waiting hours
    flying, pending = {}, list(jobs)
    with open(results, "a", encoding="utf-8") as out:
        while flying or pending:
            try:
                while pending and len(flying) < IN_FLIGHT:
                    j = pending.pop(0)
                    graph = auto_screen.build(template, ui, j["text"], WIDTH, HEIGHT, j["seed"], folder, j["file"])
                    flying[auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "attrib"})["prompt_id"]] = j
                time.sleep(2)
                waiting = auto_screen.queued_ids(URL)
                for pid in list(flying):
                    state, files = auto_screen.state_of(URL, pid, waiting)
                    if state == "waiting":
                        continue
                    j = flying.pop(pid)
                    path = os.path.join(OUTPUT, files[0][0], files[0][1]) if files else ""
                    if state != "done" or not os.path.exists(path):
                        pending.append(j)          # failed or lost in a ComfyUI restart: again
                        continue
                    out.write(json.dumps({**j, "state": state, "path": path, "seen": judge(path)["seen"]},
                                         ensure_ascii=False) + "\n")
                    out.flush()
                    left = len(pending) + len(flying)
                    if left % 50 == 0:
                        print(f"  {left} left", flush=True)
            except (OSError, ValueError) as e:      # ComfyUI away: wait for it
                print(f"  waiting for ComfyUI ({type(e).__name__})", flush=True)
                time.sleep(15)


def signature(recs, t):
    """Per context: share seen, share with someone else, share turned into the other sex."""
    out = {}
    name = tagger_name(t)
    for ctx in CONTEXTS:
        rs = [r for r in recs if r["context"] == ctx and r["seen"] is not None]
        if not rs:
            continue
        p = lambda r, w: r["seen"].get(w, 0.0)
        own, other = (OTHER_GIRL, OTHER_BOY) if ctx == "girl" else (OTHER_BOY, OTHER_GIRL)
        main = "1girl" if ctx == "girl" else "1boy"
        seen = sum(p(r, name) >= SEEN for r in rs) / len(rs)
        has_other = [max(p(r, w) for w in other) >= SEEN for r in rs]
        has_main = [p(r, main) >= SEEN for r in rs]
        spawn = sum(o and m for o, m in zip(has_other, has_main)) / len(rs)
        flip = sum(o and not m for o, m in zip(has_other, has_main)) / len(rs)
        out[ctx] = {"n": len(rs), "seen": round(seen, 2), "spawn": round(spawn, 2), "flip": round(flip, 2),
                    "tagger knows": any(name in r["seen"] for r in rs)}
    return out


_VOCAB = None


def in_tagger(t):
    """Whether the tagger has the tag at all (a tag it cannot name says nothing by not being seen)."""
    global _VOCAB
    if _VOCAB is None:
        import csv
        from autoloop_real import TAGGER_CSV
        _VOCAB = {r["name"] for r in csv.DictReader(open(TAGGER_CSV, encoding="utf-8"))}
    return tagger_name(t) in _VOCAB


TH = 0.3


def baseline():
    """How often each context changes with no tag at all (attrib_base): a lone 1boy is read as a girl
    a third of the time, whatever is added."""
    path = os.path.join(OUTPUT, "auto screening", "multicast", "attrib_base", "results.jsonl")
    return signature([json.loads(l) for l in open(path, encoding="utf-8")], "")


def verdict(sig, t, base):
    """v3 (pilot, 28 sure tags x 8 seeds: 24 right; male 6/6 at every seed count, girl looks often read
    as no one's, since the model dresses a lone boy in them): changes are counted over the baseline.
    An act cannot be drawn alone: a partner turns up in both pictures, or the tagger, which knows the
    tag, sees it in fewer than half of both. Otherwise the tag is the sex's whose picture it leaves
    alone while the other's changes (someone turns up, the person changes sex) or loses the tag."""
    g, b = sig.get("girl"), sig.get("boy")
    if not g or not b:
        return "?"
    known = in_tagger(t)
    sg, sb = g["spawn"] - base["girl"]["spawn"], b["spawn"] - base["boy"]["spawn"]
    xg = sg + g["flip"] - base["girl"]["flip"]
    xb = sb + b["flip"] - base["boy"]["flip"]
    if (sg >= TH and sb >= TH) or (known and g["seen"] < 0.5 and b["seen"] < 0.5):
        return "act"
    if xg - xb >= TH or (known and b["seen"] - g["seen"] >= TH):
        return "male"
    if xb - xg >= TH or (known and g["seen"] - b["seen"] >= TH):
        return "girl"
    return "ownerless"


def read(args):
    path = os.path.join(OUTPUT, "auto screening", "multicast", f"attrib_{args.set}", "results.jsonl")
    recs = [json.loads(l) for l in open(path, encoding="utf-8")]
    by = collections.defaultdict(list)
    for r in recs:
        by[(r["tag"], r["label"])].append(r)
    hit = collections.Counter()
    rows = []
    base = baseline()
    for (t, lab), rs in by.items():
        sig = signature(rs, t)
        v = verdict(sig, t, base)
        rows.append({"tag": t, "label": lab, "verdict": v, **{f"{c} {k}": x for c, d in sig.items() for k, x in d.items()}})
        hit[(lab, v)] += 1
        g, b = sig.get("girl", {}), sig.get("boy", {})
        print(f"{t:28s} {lab:10s} -> {v:10s} | girl seen {g.get('seen')} spawn {g.get('spawn')} flip {g.get('flip')}"
              f" | boy seen {b.get('seen')} spawn {b.get('spawn')} flip {b.get('flip')}")
    print()
    for lab in sorted({k[0] for k in hit}):
        print(f"{lab or '(no label)':10s}", {v: n for (l, v), n in hit.items() if l == lab})
    json.dump(rows, open(path.replace("results.jsonl", "signatures.json"), "w", encoding="utf-8"),
              ensure_ascii=False, indent=0)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--set", choices=["pilot", "sheet", "base"], default="pilot")
    r.add_argument("--seeds", type=int, default=8)
    d = sub.add_parser("read")
    d.add_argument("--set", choices=["pilot", "sheet", "base"], default="pilot")
    args = ap.parse_args()
    {"run": run, "read": read}[args.cmd](args)


if __name__ == "__main__":
    main()
