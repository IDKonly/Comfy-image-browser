"""Do the scene stages show in the pictures? (user, 2026-10-12: the act's stages and the climax / emotion
stages were defined but never proven or calibrated.)

  build   SEQS sequences (before, foreplay, sex, climax, after) from the pair generator, twice: the stage
          lean as it was (a curve around each tag's mean stage) and calibrated (hierarchy.stage_ratios);
          one seed a sequence, the same in both arms, so a frame differs only by its prompt
  render  into `auto screening/multicast/stage_round`, manifest.jsonl beside the pictures
  read    the tagger reads each picture; its stage is told from what it sees, by the hand anchors only
          (not the calibrated table, which one arm was made with): Spearman of the told stage on the
          intended one, per arm, each sequence's order (Kendall), the climax faces by stage, and how
          many pictures failed the judge by stage
"""
import argparse
import collections
import json
import os
import random
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
NAME = "stage_round"
SEQS = 30
SEEN_AT = 0.35
CLIMAX_FACES = {"orgasm", "female orgasm", "ahegao", "rolling eyes", "fucked silly", "tongue out", "torogao",
                "heavy breathing", "tears", "crying", "trembling", "drooling"}


def folder():
    from autoloop_real import OUTPUT
    return os.path.join(OUTPUT, "auto screening", "multicast", NAME)


def build(args):
    from multicast import PairGen
    jobs = []
    for arm in args.arms.split(","):
        if arm in ("v2", "v21"):
            # the v2 generator's NSFW tree, each frame finished as the loop finishes a prompt (finalize.py)
            from finalize import finalize
            from treegen import TreeGen
            g = TreeGen(random.Random(f"stage-{arm}"), "pair")
            seq = lambda: [finalize(T) for T in g.sequence()]
        else:
            g = PairGen(random.Random(f"stage-{arm}"))
            g.stage_mode = "gaussian" if arm == "gaussian" else "ratio"
            seq = g.sequence
        for k in range(args.seqs):
            seed = random.Random(f"stage-seed-{k}").getrandbits(48)
            for st, T in enumerate(seq()):
                jobs.append({"file": f"{arm}_{k:02d}_{st}", "arm": arm, "seq": k, "stage": st, "seed": seed,
                             "text": ", ".join(T)})
    os.makedirs(folder(), exist_ok=True)
    with open(os.path.join(folder(), "jobs.jsonl"), "a" if args.append else "w", encoding="utf-8") as f:
        for j in jobs:
            f.write(json.dumps(j, ensure_ascii=False) + "\n")
    print(len(jobs), "pictures planned in", folder())


def render(args):
    import time
    from autoloop_real import OUTPUT, RUNS, URL, WIDTH, HEIGHT
    import auto_screen
    run = os.path.join(RUNS, "week1")
    template = json.load(open(os.path.join(run, "template_api.json"), encoding="utf-8"))
    ui = json.load(open(os.path.join(run, "template_ui.json"), encoding="utf-8"))
    rel = f"auto screening/multicast/{NAME}"
    jobs = [json.loads(l) for l in open(os.path.join(folder(), "jobs.jsonl"), encoding="utf-8")]
    manifest = os.path.join(folder(), "manifest.jsonl")
    done = set()
    if os.path.exists(manifest):
        done = {json.loads(l)["file"] for l in open(manifest, encoding="utf-8") if l.strip()}
    todo = [j for j in jobs if j["file"] not in done]
    flying = {}
    with open(manifest, "a", encoding="utf-8") as out:
        while todo or flying:
            # a few at a time, so the loop's own pictures go on between them
            while todo and len(flying) < 4:
                j = todo.pop(0)
                graph = auto_screen.build(template, ui, j["text"], WIDTH, HEIGHT, j["seed"], rel, j["file"])
                flying[auto_screen.call(URL, "/prompt", {"prompt": graph, "client_id": "stage_round"})["prompt_id"]] = j
            time.sleep(2)
            waiting = auto_screen.queued_ids(URL)
            for pid in list(flying):
                state, files = auto_screen.state_of(URL, pid, waiting)
                if state == "waiting":
                    continue
                j = flying.pop(pid)
                path = os.path.join(OUTPUT, files[0][0], files[0][1]) if files else ""
                out.write(json.dumps({**j, "state": state, "path": path}, ensure_ascii=False) + "\n")
                out.flush()
                print(f"{j['file']}: {state} ({len(todo) + len(flying)} left)", flush=True)


def read(args):
    import numpy as np
    from scipy.stats import kendalltau, spearmanr
    from autoloop_real import COMFY, JUDGE_AT, SECOND_GIRL, VIEWS
    import auto_screen
    from hierarchy import STAGE_ANCHORS, track_of
    anchor = {t.replace(" ", "_"): s for s, ts in STAGE_ANCHORS.items() for t in ts}
    judge, _ = auto_screen.tagger(COMFY)
    rows = []
    for l in open(os.path.join(folder(), "manifest.jsonl"), encoding="utf-8"):
        j = json.loads(l)
        if not j.get("path"):
            continue
        # the user's sorting: a picture moved to _Trash is read there and counted as thrown out
        trashed = os.path.join(folder(), "_Trash", os.path.basename(j["path"]))
        j["trash"] = not os.path.exists(j["path"]) and os.path.exists(trashed)
        if j["trash"]:
            j["path"] = trashed
        if not os.path.exists(j["path"]):
            continue
        seen = judge(j["path"])["seen"]
        got = [anchor[t] for t, p in seen.items() if t in anchor and p >= SEEN_AT]
        fail = max(seen.get(t, 0) for t in SECOND_GIRL + VIEWS) >= JUDGE_AT
        names = {t.replace("_", " ") for t, p in seen.items() if p >= SEEN_AT}
        faces = names & CLIMAX_FACES
        tracks = sorted({track_of(t) for t in names} - {None})
        rows.append({**j, "told": sum(got) / len(got) if got else None, "fail": fail, "faces": sorted(faces),
                     "tracks": tracks, "seen_states": sorted(t for t in names if track_of(t))})
    json.dump(rows, open(os.path.join(folder(), "read.json"), "w", encoding="utf-8"), ensure_ascii=False)
    for arm in sorted({r["arm"] for r in rows}):
        R = [r for r in rows if r["arm"] == arm]
        told = [r for r in R if r["told"] is not None]
        if len(told) < 5:
            continue
        rho, p = spearmanr([r["stage"] for r in told], [r["told"] for r in told])
        print(f"\n{arm}: {len(R)} pictures, {len(told)} with an anchor seen; told on intended: Spearman {rho:.2f} (p {p:.1g}); "
              f"thrown out by the user {np.mean([r.get('trash', False) for r in R]):.2f}")
        for st in range(5):
            S = [r for r in R if r["stage"] == st]
            t = [r["told"] for r in S if r["told"] is not None]
            print(f"   stage {st}: told {np.mean(t) if t else float('nan'):.2f} (seen {len(t)}/{len(S)}), "
                  f"climax faces {np.mean([bool(r['faces']) for r in S]):.2f}, failed {np.mean([r['fail'] for r in S]):.2f}")
        for k in ("body reaction", "symbol", "penis", "cum"):
            print(f"   {k:14s} seen by stage: " + "  ".join(
                f"{st}:{np.mean([k in r['tracks'] for r in R if r['stage'] == st]):.2f}" for st in range(5)))
        taus = []
        for k in sorted({r["seq"] for r in R}):
            S = sorted([r for r in told if r["seq"] == k], key=lambda r: r["stage"])
            if len(S) >= 3:
                taus.append(kendalltau([r["stage"] for r in S], [r["told"] for r in S])[0])
        taus = [t for t in taus if t == t]
        print(f"   sequences in order (Kendall per sequence): mean {np.mean(taus):.2f} over {len(taus)}, "
              f"{np.mean([t > 0 for t in taus]):.2f} rising")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["build", "render", "read"])
    ap.add_argument("--seqs", type=int, default=SEQS)
    ap.add_argument("--arms", default="gaussian,ratio")
    ap.add_argument("--append", action="store_true")
    args = ap.parse_args()
    {"build": build, "render": render, "read": read}[args.cmd](args)


if __name__ == "__main__":
    main()
