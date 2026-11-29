"""How much the prompt modifier helps, and what fails that no rule covers.

Prompts are made the way the generator makes them — the app's recombiner, from the library's
one-girl prompts, a few components swapped in from other lines, the library's own characters —
with the app's conflict resolution off, so each comes out raw. Each is then passed through the
ComfyUI rule node (`RuleBasedPromptModifier`, loaded from the node's own source) with the rules
the app exports. Both are drawn on the same seed; a prompt the rules leave unchanged is drawn
once, since its two pictures would be the same picture.

`build` writes the round. `read` compares the two arms on the prompts the rules changed —
one girl alone or not, and how many of the asked-for tags the tagger can see came out — and then
collects the failures in the modified arm (and in the prompts no rule touched): pictures that
failed with every rule applied, the cases the rules do not reach.
"""
import argparse
import collections
import datetime
import hashlib
import importlib.util
import json
import os
import random
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from library_conflicts import someone_else  # noqa: E402

# Words an older rule node left behind: it deleted a pattern wherever it occurred inside a tag, so
# `deep red eyes` and `big blue eyes` lost their colour and kept the word in front. The library
# stores the prompt after the node, so these orphans are in it (185 and 149 pictures, both in
# one preset each). Eye colour defines the character and has to travel with her, so the orphan is
# put back whole — where nothing else in the prompt gives the eyes a colour.
ORPHANS = {"deep": "deep red eyes", "big": "big blue eyes"}
EYE_COLOURS = ("red", "blue", "green", "yellow", "purple", "pink", "orange", "black", "grey", "gray", "aqua", "brown",
               "white", "silver", "gold", "golden")

COMPONENTS = ["clothing", "expression", "pose", "action", "accessory", "exposure", "composition", "concept"]
NODE = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\custom_nodes\comfyUI-conditional-prompt-modifier\rule_based_prompt_modifier.py"
SOLO = 0.5
SEE = 0.35


def load_node(path):
    spec = importlib.util.spec_from_file_location("rule_based_prompt_modifier", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod.RuleBasedPromptModifier()


def tagset(text):
    return {t.strip().lower() for t in text.split(",") if t.strip()}


def build(args):
    rng = random.Random(args.seed)
    tmp = tempfile.mkdtemp()
    # ---- the corpus: one girl, nobody else, as the library wrote it
    corpus = []
    for line in open(args.requests, encoding="utf-8"):
        o = json.loads(line)
        if "/auto screening/" in o["file"].replace("\\", "/"):
            continue
        tags = o["tags"]
        if "1girl" not in tags or someone_else({t.replace(" ", "_") for t in tags}):
            continue
        if not any(t.endswith(" eyes") and t.split()[-2] in EYE_COLOURS for t in tags):
            tags = [ORPHANS.get(t, t) for t in tags]
        corpus.append(", ".join(tags))
    corpus = sorted(set(corpus))
    src = os.path.join(tmp, "corpus.txt")
    open(src, "w", encoding="utf-8").write("\n".join(corpus))
    print(f"corpus {len(corpus)} distinct one-girl prompts", flush=True)

    # ---- the rules, as the app exports them for the node
    rules_path = os.path.join(tmp, "rules.txt")
    subprocess.run([args.lab, "--export-rules", rules_path, "--compact"], check=True, stdout=subprocess.DEVNULL)
    rules = open(rules_path, encoding="utf-8").read()
    node = load_node(args.node)

    # ---- recombine, a few components at a time
    prompts = []
    groups = -(-args.count // args.per_group)
    for g in range(groups):
        k = rng.choice([1, 1, 2, 2, 3])
        vary = rng.sample(COMPONENTS, k)
        if rng.random() < args.character_share:
            vary = ["character"] + vary[: max(0, k - 1)]
        opts = {"count": args.per_group, "seed": args.seed * 1000 + g, "vary": vary, "conflictsEnabled": False,
                "dedupeCorpus": True, "keepQuality": False}
        op = os.path.join(tmp, f"opts{g}.json")
        out = os.path.join(tmp, f"out{g}.jsonl")
        json.dump(opts, open(op, "w", encoding="utf-8"))
        subprocess.run([args.lab, "--recombine", src, op, out], check=True, stdout=subprocess.DEVNULL)
        for line in open(out, encoding="utf-8"):
            p = json.loads(line)
            prompts.append({"group": g, "vary": vary, "raw": p["text"]})
        print(f"group {g + 1}/{groups} vary {vary}: {len(prompts)} prompts", flush=True)
    prompts = prompts[: args.count]

    cells = []
    changed = 0
    for i, p in enumerate(prompts):
        modified, = node.apply_rules(p["raw"], p["raw"], rules)
        p["modified"] = modified
        p["dropped"] = sorted(tagset(p["raw"]) - tagset(modified))
        block = f"mod|{i:04d}|0"
        base = {"unit": "+".join(p["vary"]), "block": block, "arm": "resolved", "factors": [],
                "group": p["group"]}
        cells.append({**base, "id": f"{block}#raw", "probe": "raw", "text": p["raw"],
                      "key": ",".join(sorted(tagset(p["raw"])))})
        if p["dropped"]:
            changed += 1
            cells.append({**base, "id": f"{block}#modified", "probe": "modified", "text": modified,
                          "key": ",".join(sorted(tagset(modified))), "factors": [f"-{t}" for t in p["dropped"]]})
    # every prompt's cells in a row, prompts shuffled: a round stopped early is a random sample
    order = list(range(len(prompts)))
    rng.shuffle(order)
    by = collections.defaultdict(list)
    for c in cells:
        by[c["block"]].append(c)
    cells = [c for i in order for c in by[f"mod|{i:04d}|0"]]

    trial_id = hashlib.sha256(("modifier" + "".join(c["id"] + c["text"] for c in cells)).encode()).hexdigest()[:16]
    now = datetime.datetime.now()
    d = os.path.join(args.rounds, f"{now:%Y-%m-%d_%H%M%S}_{trial_id}")
    os.makedirs(d)
    rnd1 = json.load(open(os.path.join(args.template_round, "round.json"), encoding="utf-8"))
    json.dump({"id": trial_id, "createdAt": f"{now:%Y-%m-%d %H:%M}", "budget": len(cells), "folder": None,
               "mode": "ablation", "width": args.width, "height": args.height, "template": rnd1["template"]},
              open(os.path.join(d, "round.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    json.dump({"id": trial_id, "cells": cells, "factors": [], "crosses": []},
              open(os.path.join(d, "trial.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    open(os.path.join(d, "trial.txt"), "w", encoding="utf-8").write("\n".join(c["text"] for c in cells) + "\n")
    open(os.path.join(d, "rules.txt"), "w", encoding="utf-8").write(rules)
    json.dump({"screen": "modifier", "trial": trial_id, "prompts": prompts},
              open(os.path.join(d, "design.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    for name in ("template_api.json", "template_ui.json", "template_source.txt"):
        with open(os.path.join(args.template_round, name), "rb") as f_in, open(os.path.join(d, name), "wb") as f_out:
            f_out.write(f_in.read())
    print(json.dumps({"dir": d, "prompts": len(prompts), "changed_by_rules": changed, "cells": len(cells)}))


def read(args):
    import math
    import numpy as np
    d = args.round
    design = json.load(open(os.path.join(d, "design.json"), encoding="utf-8"))
    rows = {}
    for line in open(os.path.join(d, "auto.jsonl"), encoding="utf-8"):
        try:
            r = json.loads(line)
        except ValueError:
            continue
        rows[r["id"]] = r
    P = design["prompts"]
    see = lambda r, t: r["seen"].get(t.replace(" ", "_"), 0.0) >= SEE
    vocab = set()
    for r in rows.values():
        vocab.update(r["seen"])

    def adherence(r, tags):
        vis = [t for t in tags if t.replace(" ", "_") in vocab and t not in ("1girl", "solo")]
        return (sum(see(r, t) for t in vis) / len(vis)) if vis else None, len(vis)

    pool = {"raw": [], "modified": []}
    paired = []
    for i, p in enumerate(P):
        b = f"mod|{i:04d}|0"
        raw = rows.get(f"{b}#raw")
        if raw is None:
            continue
        mod = rows.get(f"{b}#modified") if p["dropped"] else raw
        if mod is None:
            continue
        pool["raw"].append(raw["solo"] < SOLO)
        pool["modified"].append(mod["solo"] < SOLO)
        if p["dropped"]:
            kept = sorted(tagset(p["modified"]))
            a0, n0 = adherence(raw, kept)
            a1, _ = adherence(mod, kept)
            paired.append({"i": i, "dropped": p["dropped"], "raw_fail": raw["solo"] < SOLO, "mod_fail": mod["solo"] < SOLO,
                           "kept_adherence_raw": a0, "kept_adherence_mod": a1, "kept_visible": n0,
                           "dropped_drawn_raw": [t for t in p["dropped"] if see(raw, t)],
                           "dropped_visible": [t for t in p["dropped"] if t.replace(" ", "_") in vocab]})
    n = len(pool["raw"])
    out = {"prompts_read": n, "changed_read": len(paired)}
    out["pool"] = {"raw_not_solo": sum(pool["raw"]), "modified_not_solo": sum(pool["modified"])}
    both = [(x["raw_fail"], x["mod_fail"]) for x in paired]
    out["changed"] = {"raw_not_solo": sum(a for a, _ in both), "modified_not_solo": sum(b for _, b in both),
                      "fixed": sum(a and not b for a, b in both), "broken": sum(b and not a for a, b in both)}
    adh = [(x["kept_adherence_raw"], x["kept_adherence_mod"]) for x in paired if x["kept_adherence_raw"] is not None]
    if adh:
        diffs = np.array([b - a for a, b in adh])
        boots = [np.mean(np.random.default_rng(k).choice(diffs, len(diffs))) for k in range(2000)]
        out["changed"]["kept_tags_drawn"] = {"raw": float(np.mean([a for a, _ in adh])), "modified": float(np.mean([b for _, b in adh])),
                                             "diff_ci": [float(np.percentile(boots, 2.5)), float(np.percentile(boots, 97.5))]}
    vis = sum(len(x["dropped_visible"]) for x in paired)
    out["changed"]["dropped_tags_drawn_in_raw"] = [sum(len(x["dropped_drawn_raw"]) for x in paired), vis]

    # ---- failures the rules do not reach: the modified arm's failures, over the whole pool
    fails, oks = collections.Counter(), collections.Counter()
    nf = no = 0
    cases = []
    for i, p in enumerate(P):
        b = f"mod|{i:04d}|0"
        r = rows.get(f"{b}#modified") if p["dropped"] else rows.get(f"{b}#raw")
        if r is None:
            continue
        tags = tagset(p["modified"]) - {"1girl", "solo"}
        if r["solo"] < SOLO:
            nf += 1
            fails.update(tags)
            mode = next((m for m, ts in (("multiple views", ["multiple_views", "reference_sheet", "character_sheet"]),
                                         ("another girl", ["2girls", "multiple_girls"]), ("a man", ["1boy", "multiple_boys"]))
                         if any(r["seen"].get(t, 0) >= SEE for t in ts)), "unclear")
            cases.append({"i": i, "mode": mode, "file": r["file"], "prompt": p["modified"], "rules_touched": bool(p["dropped"])})
        else:
            no += 1
            oks.update(tags)
    cand = []
    for t in set(fails) | set(oks):
        a, c = fails[t], oks[t]
        if a < 4:
            continue
        orr = ((a + 0.5) * (no - c + 0.5)) / ((c + 0.5) * (nf - a + 0.5))
        se = math.sqrt(1 / (a + 0.5) + 1 / (c + 0.5) + 1 / (nf - a + 0.5) + 1 / (no - c + 0.5))
        cand.append({"tag": t, "in_failures": a, "in_successes": c, "fail_rate": a / (a + c), "odds": orr,
                     "z": math.log(orr) / se})
    cand.sort(key=lambda x: -x["z"])
    out["outside"] = {"failures": nf, "of": nf + no, "modes": collections.Counter(c["mode"] for c in cases),
                      "candidates": cand[:60], "cases": cases}
    target = os.path.join(d, "modifier_screen.json")
    json.dump(out, open(target, "w", encoding="utf-8"), ensure_ascii=False, indent=1, default=list)
    print(json.dumps({k: v for k, v in out.items() if k != "outside"}, ensure_ascii=False, indent=1))
    print("outside the rules:", nf, "failures of", nf + no, dict(out["outside"]["modes"]))
    for c in cand[:30]:
        print(f"   {c['tag']:30s} {c['in_failures']:3d} fail / {c['in_successes']:4d} ok  rate {c['fail_rate']:.0%}  odds {c['odds']:.1f}  z {c['z']:.1f}")


def solo_tag(tags):
    """The prompt with `solo` put right after `1girl`, as the library's own lines write it."""
    out = []
    for t in tags:
        out.append(t)
        if t.lower() == "1girl":
            out.append("solo")
    return out


def addsolo(args):
    """A follow-up to a modifier round: does writing `solo` cure the failures no rule reached?

    Every pool prompt the node left without `solo` is drawn again with `solo` added after
    `1girl`, on the seed its picture had in the source round, so the only change is the tag.
    Renders are deterministic per prompt and seed, so the source round's picture is the
    `without` arm; a few prompts are drawn again as they were to check that still holds.
    """
    rng = random.Random(args.seed)
    src = args.source
    design = json.load(open(os.path.join(src, "design.json"), encoding="utf-8"))
    rows = {}
    for line in open(os.path.join(src, "auto.jsonl"), encoding="utf-8"):
        try:
            r = json.loads(line)
        except ValueError:
            continue
        rows[r["id"]] = r
    src_trial = design["trial"]
    picked = []
    for i, p in enumerate(design["prompts"]):
        tags = [t.strip() for t in p["modified"].split(",") if t.strip()]
        low = [t.lower() for t in tags]
        if "1girl" not in low or "solo" in low:
            continue
        b = f"mod|{i:04d}|0"
        r = rows.get(f"{b}#modified") if p["dropped"] else rows.get(f"{b}#raw")
        if r is None:
            continue
        seed = int(hashlib.sha256(f"{src_trial}|{b}".encode()).hexdigest()[:12], 16)
        picked.append({"i": i, "seed": seed, "without": p["modified"], "with": ", ".join(solo_tag(tags)),
                       "source_cell": r["id"], "source_file": r["file"], "source_solo": r["solo"],
                       "source_fail": r["solo"] < SOLO})
    rng.shuffle(picked)
    fails = [p for p in picked if p["source_fail"]]
    passes = [p for p in picked if not p["source_fail"]]
    check = {p["i"] for p in fails[: args.check // 2] + passes[: args.check - args.check // 2]}

    cells = []
    for p in picked:
        block = f"addsolo|{p['i']:04d}|0"
        base = {"unit": "fail" if p["source_fail"] else "pass", "block": block, "arm": "resolved",
                "factors": [], "seed": p["seed"]}
        cells.append({**base, "id": f"{block}#with", "probe": "with solo", "text": p["with"], "factors": ["+solo"],
                      "key": ",".join(sorted(tagset(p["with"])))})
        if p["i"] in check:
            p["check"] = True
            cells.append({**base, "id": f"{block}#without", "probe": "without solo (repeat)", "text": p["without"],
                          "key": ",".join(sorted(tagset(p["without"])))})

    trial_id = hashlib.sha256(("addsolo" + "".join(c["id"] + c["text"] for c in cells)).encode()).hexdigest()[:16]
    now = datetime.datetime.now()
    d = os.path.join(args.rounds, f"{now:%Y-%m-%d_%H%M%S}_{trial_id}")
    os.makedirs(d)
    rnd = json.load(open(os.path.join(src, "round.json"), encoding="utf-8"))
    json.dump({"id": trial_id, "createdAt": f"{now:%Y-%m-%d %H:%M}", "budget": len(cells), "folder": None,
               "mode": "ablation", "width": rnd["width"], "height": rnd["height"], "template": rnd["template"]},
              open(os.path.join(d, "round.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    json.dump({"id": trial_id, "cells": cells, "factors": [], "crosses": []},
              open(os.path.join(d, "trial.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    open(os.path.join(d, "trial.txt"), "w", encoding="utf-8").write("\n".join(c["text"] for c in cells) + "\n")
    json.dump({"screen": "addsolo", "trial": trial_id, "source": src, "prompts": picked},
              open(os.path.join(d, "design.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    for name in ("template_api.json", "template_ui.json", "template_source.txt"):
        with open(os.path.join(src, name), "rb") as f_in, open(os.path.join(d, name), "wb") as f_out:
            f_out.write(f_in.read())
    print(json.dumps({"dir": d, "prompts": len(picked), "source_failures": len(fails), "source_passes": len(passes),
                      "repeats": len(check), "cells": len(cells)}))


def addsolo_read(args):
    d = args.round
    design = json.load(open(os.path.join(d, "design.json"), encoding="utf-8"))
    rows = {}
    for line in open(os.path.join(d, "auto.jsonl"), encoding="utf-8"):
        try:
            r = json.loads(line)
        except ValueError:
            continue
        rows[r["id"]] = r
    out = {"fail": collections.Counter(), "pass": collections.Counter()}
    repeat = []
    by_tag = collections.defaultdict(lambda: [0, 0, 0])   # tag -> [source failures read, fixed, still failing]
    for p in design["prompts"]:
        b = f"addsolo|{p['i']:04d}|0"
        w = rows.get(f"{b}#with")
        if w is None:
            continue
        now_fail = w["solo"] < SOLO
        side = "fail" if p["source_fail"] else "pass"
        out[side]["read"] += 1
        out[side]["fail_with_solo"] += now_fail
        if p["source_fail"]:
            for t in tagset(p["without"]) - {"1girl"}:
                by_tag[t][0] += 1
                by_tag[t][2 if now_fail else 1] += 1
        again = rows.get(f"{b}#without")
        if again is not None:
            repeat.append((p["source_fail"], again["solo"] < SOLO, abs(again["solo"] - p["source_solo"])))
    f, ps = out["fail"], out["pass"]
    print(f"source failures read {f['read']}: fixed by solo {f['read'] - f['fail_with_solo']}, still failing {f['fail_with_solo']}")
    print(f"source passes read {ps['read']}: broken by solo {ps['fail_with_solo']}")
    n = f["read"] + ps["read"]
    if n:
        after = f["fail_with_solo"] + ps["fail_with_solo"]
        print(f"pool without solo: {f['read']}/{n} fail ({f['read'] / n:.0%}) -> with solo {after}/{n} ({after / n:.0%})")
    if repeat:
        same = sum(a == b for a, b, _ in repeat)
        print(f"repeats: {same}/{len(repeat)} same verdict, max solo-score change {max(x for _, _, x in repeat):.3f}")
    rows_t = sorted(((t, *v) for t, v in by_tag.items() if v[0] >= 8), key=lambda x: -(x[3] / x[1]))
    print("tags in the failures solo does not fix (>= 8 failures):")
    for t, k, fixed, still in rows_t[:25]:
        print(f"   {t:30s} {still:3d}/{k:3d} still failing ({still / k:.0%})")
    json.dump({"counts": out, "repeats": repeat, "by_tag": by_tag},
              open(os.path.join(d, "addsolo.json"), "w", encoding="utf-8"), ensure_ascii=False, indent=1)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--requests", required=True, help="the library export (solo/requests.jsonl)")
    b.add_argument("--lab", required=True, help="preference-lab.exe, for --recombine and --export-rules")
    b.add_argument("--node", default=NODE)
    b.add_argument("--rounds", required=True)
    b.add_argument("--template-round", required=True, help="a round whose workflow copy to reuse")
    b.add_argument("--count", type=int, default=2000)
    b.add_argument("--per-group", type=int, default=50)
    b.add_argument("--character-share", type=float, default=0.33)
    b.add_argument("--seed", type=int, default=20261002)
    b.add_argument("--width", type=int, default=1152)
    b.add_argument("--height", type=int, default=896)
    r = sub.add_parser("read")
    r.add_argument("--round", required=True)
    a = sub.add_parser("addsolo", help="redraw the pool's prompts without `solo` with it, on the same seeds")
    a.add_argument("--source", required=True, help="the modifier round")
    a.add_argument("--rounds", required=True)
    a.add_argument("--check", type=int, default=24, help="prompts drawn again unchanged, to confirm determinism")
    a.add_argument("--seed", type=int, default=20261002)
    ar = sub.add_parser("addsolo-read")
    ar.add_argument("--round", required=True)
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")
    {"build": build, "read": read, "addsolo": addsolo, "addsolo-read": addsolo_read}[args.cmd](args)


if __name__ == "__main__":
    main()
