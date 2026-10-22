"""Does the landscape canvas split pair pictures? (user, 2026-10-09: a split or multi-view picture was
28% of the pair renders, against ~5% for one girl, all at 1152x896.)

120 PairGen prompts, each drawn on one seed twice: 1152x896 (the workflow's) and 896x1152. The tagger
reads both; a picture fails as in the loop (a second girl, or a view tag at 0.35). The two sizes are
compared on the same prompt and seed (McNemar's test on the discordant pairs).

    python aspect_test.py run      # auto screening/multicast/aspect
    python aspect_test.py read
"""
import json
import math
import os
import random
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
sys.path.insert(0, os.path.normpath(os.path.join(HERE, "..", "..", "src-tauri", "src")))
import auto_screen  # noqa: E402
from autoloop_real import COMFY, OUTPUT, RUNS, URL, VIEWS, SECOND_GIRL, JUDGE_AT  # noqa: E402

FOLDER = "auto screening/multicast/aspect"
SAVED = os.path.join(OUTPUT, *FOLDER.split("/"))
SIZES = {"land": (1152, 896), "port": (896, 1152)}
N = 120
IN_FLIGHT = 4


def jobs():
    path = os.path.join(SAVED, "prompts.json")
    if os.path.exists(path):
        return json.load(open(path, encoding="utf-8"))
    from multicast import PairGen
    g = PairGen(random.Random(20261010))
    _, ruled = g.make(N, 1.0)
    out = []
    for k, text in enumerate(ruled):
        seed = random.Random(f"aspect-{k}").getrandbits(48)
        for size in SIZES:
            out.append({"file": f"a{k:03d}_{size}", "k": k, "size": size, "seed": seed, "text": text})
    os.makedirs(SAVED, exist_ok=True)
    json.dump(out, open(path, "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    return out


def run(_):
    run_dir = os.path.join(RUNS, "week1")
    template = json.load(open(os.path.join(run_dir, "template_api.json"), encoding="utf-8"))
    ui = json.load(open(os.path.join(run_dir, "template_ui.json"), encoding="utf-8"))
    results = os.path.join(SAVED, "results.jsonl")
    all_jobs = jobs()
    done = {json.loads(l)["file"] for l in open(results, encoding="utf-8")} if os.path.exists(results) else set()
    pending = [j for j in all_jobs if j["file"] not in done]
    judge, device = auto_screen.tagger(COMFY)
    print(f"{len(pending)} pictures (tagger on {device})", flush=True)
    flying = {}
    with open(results, "a", encoding="utf-8") as out:
        while flying or pending:
            try:
                while pending and len(flying) < IN_FLIGHT:
                    j = pending.pop(0)
                    w, h = SIZES[j["size"]]
                    graph = auto_screen.build(template, ui, j["text"], w, h, j["seed"], FOLDER, j["file"])
                    flying[auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "aspect"})["prompt_id"]] = j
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
            except (OSError, ValueError) as e:
                print(f"  waiting for ComfyUI ({type(e).__name__})", flush=True)
                time.sleep(15)
    print("done", flush=True)


def fails(seen):
    p = lambda t: seen.get(t, 0.0)
    return max(p(t) for t in SECOND_GIRL) >= JUDGE_AT or max(p(t) for t in VIEWS) >= JUDGE_AT


def read(_):
    recs = [json.loads(l) for l in open(os.path.join(SAVED, "results.jsonl"), encoding="utf-8")]
    by = {}
    for r in recs:
        by.setdefault(r["k"], {})[r["size"]] = fails(r["seen"])
    pairs = [v for v in by.values() if len(v) == 2]
    land = sum(v["land"] for v in pairs) / len(pairs)
    port = sum(v["port"] for v in pairs) / len(pairs)
    b = sum(v["land"] and not v["port"] for v in pairs)   # only the landscape failed
    c = sum(v["port"] and not v["land"] for v in pairs)   # only the portrait failed
    # exact two-sided McNemar: binomial on the discordant pairs
    n = b + c
    pval = min(1.0, 2 * sum(math.comb(n, i) for i in range(0, min(b, c) + 1)) / 2 ** n) if n else 1.0
    print(f"{len(pairs)} prompts: landscape fails {land:.1%}, portrait {port:.1%}; "
          f"only landscape failed {b}, only portrait {c}, McNemar p {pval:.3g}")


if __name__ == "__main__":
    {"run": run, "read": read}[sys.argv[1]](None)
