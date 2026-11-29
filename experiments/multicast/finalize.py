"""One scene, every time (user, 2026-10-12: the premise did not change, yet the stage round's prompts were
never checked for what makes a sheet of views). A generator's prompt is finished the way the loop finishes
its own: the rules the week1 loop adopted (auto_rules.json, in program order, `when` naming the tags that
fire each), then the body's rules (body.RULES, deterministic) and its budget. The stage round's pictures
were drawn straight from the generator, none of this applied.

  python finalize.py export        rebuild auto_rules.json beside this file from the loop's saved state
                                   (with `when`; the loop writes it so from 2026-10-12 on)
"""
import hashlib
import json
import os
import random
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
RULES_FILE = os.path.join(HERE, "auto_rules.json")
_PROGRAM = None


def program():
    global _PROGRAM
    if _PROGRAM is None:
        _PROGRAM = json.load(open(RULES_FILE, encoding="utf-8"))["program"]
    return _PROGRAM


def _custom(name, names):
    if name.startswith("rule: "):
        sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
        from autoloop_hazard import all_rules
        rule = all_rules().get(name[len("rule: "):])
        return rule(names) if rule else names
    if name == "body budget":
        from body import repair
        return repair(names)
    return names


def act(tree, names, rng):
    do = tree.get("do")
    if do == "drop":
        return [t for t in names if t not in set(tree["tags"])]
    if do == "drop with chance":
        drop = {t for t in tree["tags"] if rng.random() < tree["chance"]}
        return [t for t in names if t not in drop]
    if do == "insert":
        return names + [t for t in tree["tags"][:1] if t not in names]
    if do == "custom":
        return _custom(tree["name"], names)
    return names                     # keep, or a split this module does not read


def apply_program(names):
    """The loop's adopted rules, in order. A chance is drawn from the prompt itself, so a prompt always
    comes out the same."""
    rng = random.Random(hashlib.md5(", ".join(names).encode("utf-8")).hexdigest())
    names = list(names)
    for p in program():
        w = p.get("when") or {"a": [p["site"][0]], "b": [p["site"][1]]}
        S = set(names)
        if S & set(w["a"]) and S & set(w["b"]):
            names = act(p["tree"], names, rng)
    return names


def finalize(names):
    from body import repair
    from tag_policy import clean
    return clean(repair(apply_program(names)))     # no drawing-error word, whatever put it there


def export():
    """auto_rules.json with `when`, from a copy of the loop's state (the live run is not touched)."""
    import pickle
    import shutil
    import tempfile
    sys.path.insert(0, os.path.join(HERE, "..", "autoloop"))
    import autoloop_real as R
    run = R.run_dir("week1")
    tmp = tempfile.mkdtemp(prefix="finalize-")
    for f in os.listdir(run):
        if os.path.isfile(os.path.join(run, f)) and not f.endswith(".png"):
            shutil.copy2(os.path.join(run, f), tmp)
    meta = json.load(open(os.path.join(tmp, "meta.json"), encoding="utf-8"))
    world = R.RealWorld(tmp, random.Random(meta["seed"]))
    st = pickle.load(open(os.path.join(tmp, "state.pkl"), "rb"))
    world.vocab[:] = st["vocab"]
    world.ids = {t: i for i, t in enumerate(world.vocab)}
    R.export(tmp, st["loop"], world)
    shutil.copy2(os.path.join(tmp, "auto_rules.json"), RULES_FILE)
    shutil.rmtree(tmp, ignore_errors=True)
    print(len(program()), "rules ->", RULES_FILE)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    if sys.argv[1:] == ["export"]:
        export()
