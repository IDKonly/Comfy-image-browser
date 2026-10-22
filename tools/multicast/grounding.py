"""The judge grounding round for girl-and-boy prompts: pictures the user sorts, so the tagger's judge for
two people (how many girls and boys it reads against the one and one asked for, split views) can be
checked against what the user calls a failure.

600 prompts from PairGen: 450 with its defaults (prior f^1 + veto, the setting it is used with), 150
with the prior at f^0.75 (more unusual combinations, more failures to learn from). One seed each,
rendered a few at a time beside the week1 loop, every picture read by the tagger.

    python grounding.py run            # auto screening/multicast/grounding (+ results.jsonl)
    python grounding.py read           # after the user's sorting (_Trash): the judge against it

The user sorts as usual: what is drawn wrong goes to _Trash (wrong number of people, bodies melted
or merged, limbs wrong), not what they dislike.
"""
import argparse
import collections
import json
import os
import random
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
sys.path.insert(0, os.path.normpath(os.path.join(HERE, "..", "..", "src-tauri", "src")))
import auto_screen  # noqa: E402
from autoloop_real import COMFY, OUTPUT, RUNS, URL, WIDTH, HEIGHT, VIEWS  # noqa: E402

FOLDER = "auto screening/multicast/grounding"
SAVED = os.path.join(OUTPUT, *FOLDER.split("/"))
IN_FLIGHT = 6
PLAN = [("default", 450, 1.0), ("unusual", 150, 0.75)]       # (name, prompts, prior power)


def prompts():
    path = os.path.join(SAVED, "prompts.json")
    if os.path.exists(path):
        return json.load(open(path, encoding="utf-8"))
    import numpy as np
    from multicast import PairGen
    g = PairGen(random.Random(20261009))
    f = np.array([g.roles[t]["pair"] for t in g.vocab], float)
    out = []
    for name, n, power in PLAN:
        g.prior = f ** power
        _, ruled = g.make(n, 1.0)
        out += [{"setting": name, "text": t} for t in ruled]
    for k, p in enumerate(out):
        p["file"] = f"g{k:03d}"
        p["seed"] = random.Random(f"ground-{k}").getrandbits(48)
    os.makedirs(SAVED, exist_ok=True)
    json.dump(out, open(path, "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    return out


def run(args):
    run_dir = os.path.join(RUNS, "week1")
    template = json.load(open(os.path.join(run_dir, "template_api.json"), encoding="utf-8"))
    ui = json.load(open(os.path.join(run_dir, "template_ui.json"), encoding="utf-8"))
    jobs = prompts()
    results = os.path.join(SAVED, "results.jsonl")
    done = {json.loads(l)["file"] for l in open(results, encoding="utf-8")} if os.path.exists(results) else set()
    pending = [j for j in jobs if j["file"] not in done]
    judge, device = auto_screen.tagger(COMFY)
    print(f"{len(pending)} pictures into {SAVED} (tagger on {device})", flush=True)
    flying = {}
    with open(results, "a", encoding="utf-8") as out:
        while flying or pending:
            try:
                while pending and len(flying) < IN_FLIGHT:
                    j = pending.pop(0)
                    graph = auto_screen.build(template, ui, j["text"], WIDTH, HEIGHT, j["seed"], FOLDER, j["file"])
                    flying[auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "grounding"})["prompt_id"]] = j
                time.sleep(2)
                waiting = auto_screen.queued_ids(URL)
                for pid in list(flying):
                    state, files = auto_screen.state_of(URL, pid, waiting)
                    if state == "waiting":
                        continue
                    j = flying.pop(pid)
                    path = os.path.join(OUTPUT, files[0][0], files[0][1]) if files else ""
                    if state != "done" or not os.path.exists(path):
                        pending.append(j)
                        continue
                    out.write(json.dumps({**j, "path": path, "seen": judge(path)["seen"]}, ensure_ascii=False) + "\n")
                    out.flush()
                    left = len(pending) + len(flying)
                    if left % 50 == 0:
                        print(f"  {left} left", flush=True)
            except (OSError, ValueError) as e:
                print(f"  waiting for ComfyUI ({type(e).__name__})", flush=True)
                time.sleep(15)
    print("done", flush=True)


GIRLS = {"1girl": 1, "2girls": 2, "3girls": 3, "4girls": 4, "5girls": 5, "6+girls": 6}
BOYS = {"1boy": 1, "2boys": 2, "3boys": 3, "4boys": 4, "5boys": 5, "6+boys": 6}


def counts(seen, at):
    g = max([n for t, n in GIRLS.items() if seen.get(t, 0) >= at] or [0])
    b = max([n for t, n in BOYS.items() if seen.get(t, 0) >= at] or [0])
    if seen.get("multiple_girls", 0) >= at:
        g = max(g, 2)
    if seen.get("multiple_boys", 0) >= at:
        b = max(b, 2)
    return g, b


def read(args):
    recs = [json.loads(l) for l in open(os.path.join(SAVED, "results.jsonl"), encoding="utf-8")]
    trash_dir = os.path.join(SAVED, "_Trash")
    trashed = {os.path.splitext(f)[0] for f in os.listdir(trash_dir)} if os.path.isdir(trash_dir) else set()
    names = {os.path.splitext(os.path.basename(r["path"]))[0]: r for r in recs}
    bad = {n for n in names if n in trashed or any(n.startswith(t) for t in trashed)}
    print(f"{len(recs)} pictures, {len(bad)} trashed ({len(bad) / max(len(recs), 1):.1%})")
    for at in (0.25, 0.35, 0.5):
        tally = collections.Counter()
        for n, r in names.items():
            g, b = counts(r["seen"], at)
            view = max(r["seen"].get(v, 0) for v in VIEWS) >= at
            fail = (g, b) != (1, 1) or view
            tally[(fail, n in bad)] += 1
        tp, fp, fn, tn = tally[(True, True)], tally[(True, False)], tally[(False, True)], tally[(False, False)]
        print(f"  at {at}: judge fails {tp + fp} (of them trashed {tp}); trashed but passed {fn}; "
              f"precision {tp / max(tp + fp, 1):.2f} recall {tp / max(tp + fn, 1):.2f}")
    by = collections.Counter((counts(r["seen"], 0.35), n in bad) for n, r in names.items())
    print("  (girls, boys) read at 0.35 -> kept / trashed:")
    for gb in sorted({k[0] for k in by}):
        print(f"    {gb}: {by[(gb, False)]} / {by[(gb, True)]}")


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("run")
    sub.add_parser("read")
    args = ap.parse_args()
    {"run": run, "read": read}[args.cmd](args)


if __name__ == "__main__":
    main()
