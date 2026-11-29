"""Is the picture judge any use on production pictures? (user, 2026-11-04: 2,000 pictures from autogen, sorted by
PicJudge alone; the user then looks over its sorting for how often it is wrong and what that costs.)

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.picjudge_check predict --batch 20261104
        every drawn and tagged picture of the batch scored: DATA/picjudge_<batch>.json, and how many each threshold
        would throw out (moves nothing)
    ... sort --batch 20261104      PicJudge sorts: a picture at P(trash) >= CUT[cast] goes to _Trash; each decision
                                   is kept in DATA/picjudge_<batch>_sort.json (a picture is decided once)
    ... watch --batch 20261104     sort once the batch is drawn and tagged (run in the background), then leave
    ... read --batch 20261104
        AUC, and at each threshold the user's trash it catches and the keepers it takes; after `sort`, the user's
        review against PicJudge's decisions: moved out of _Trash = wrongly thrown out, into _Trash = missed

Pilot on r10 (2026-11-04, 400 sorted pictures): trash AUC 0.955 (solo 0.988, pair 0.846); keep vs pass ~0.56.
CUT from r10's 3,970 labelled pictures: solo 0.3 catches 86% of the trash at 90% precision, pair 0.5 53% at 86%;
none of r10's 878 keepers reached either (only 10 of them pairs).
"""
import argparse
import collections
import json
import os
import shutil
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3.store import DATA, connect, tags_of  # noqa: E402

CUTS = (0.3, 0.5, 0.7, 0.9)
CUT = {"solo": 0.3, "pair": 0.5}


def decisions_file(batch_name):
    return os.path.join(DATA, f"picjudge_{batch_name}_sort.json")


def scored(batch_name):
    """[(name, cast, P(trash), file)] for every picture of the batch the tagger has read."""
    from v3.jobs import moved
    from v3.picjudge import PicJudge
    pj, con = PicJudge(), connect()
    rows = con.execute("SELECT r.id, r.file, r.mode, p.text, t.tags FROM render r JOIN prompt p ON p.id = r.prompt_id "
                       "JOIN tagger t ON t.render_id = r.id WHERE r.source LIKE ?", (f"auto:{batch_name}:%",)).fetchall()
    out = []
    for rid, f, cast, text, tags in rows:
        f = moved(con, {"file": f, "render": rid})
        out.append((os.path.splitext(os.path.basename(f))[0], cast, pj.score(json.loads(tags), tags_of(text)), f))
    return sorted(out)


def predict(a):
    S = scored(a.batch)
    json.dump({n: {"cast": c, "p_trash": round(s, 4)} for n, c, s, _ in S},
              open(os.path.join(DATA, f"picjudge_{a.batch}.json"), "w", encoding="utf-8"), indent=0)
    con = connect()
    queued = con.execute("SELECT count(*) FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?",
                         (a.batch,)).fetchone()[0]
    print(f"batch {a.batch}: {len(S)} pictures scored of {queued} queued")
    for c in ("all", "solo", "pair"):
        X = [s for _, cc, s, _ in S if c == "all" or cc == c]
        if X:
            print(f"  {c:4s} n={len(X):5d}  " + "  ".join(f"P>={t}: {sum(s >= t for s in X):4d} ({100 * sum(s >= t for s in X) / len(X):4.1f}%)"
                                                     for t in CUTS))


def sort(a):
    """PicJudge's sorting: a picture still where it was drawn goes to _Trash at P(trash) >= CUT; every decision,
    either way, is written down before anything else touches the picture, and is never made again."""
    path = decisions_file(a.batch)
    dec = json.load(open(path, encoding="utf-8")) if os.path.exists(path) else {}
    con = connect()
    n_trash = n_new = 0
    for name, cast, s, f in scored(a.batch):
        if name in dec:
            continue
        d, b = os.path.split(f)
        trash = s >= CUT[cast]
        if os.path.basename(d) in ("_Trash", "_Keep"):
            # already moved by someone else: recorded as found, not moved
            dec[name] = {"cast": cast, "p": round(s, 4), "cut": CUT[cast], "trash": trash, "moved": False,
                         "found": os.path.basename(d)}
            continue
        dec[name] = {"cast": cast, "p": round(s, 4), "cut": CUT[cast], "trash": trash, "moved": trash}
        if trash:
            os.makedirs(os.path.join(d, "_Trash"), exist_ok=True)
            g = os.path.join(d, "_Trash", b)
            shutil.move(f, g)
            con.execute("UPDATE render SET file = ? WHERE file = ?", (g, f))
            n_trash += 1
        n_new += 1
    json.dump(dec, open(path, "w", encoding="utf-8"), indent=0)
    print(f"batch {a.batch}: {n_new} pictures decided now ({n_trash} to _Trash), {len(dec)} in all, "
          f"{sum(x['trash'] for x in dec.values())} thrown out in all; cuts {CUT}", flush=True)
    return dec


def watch(a):
    """Wait until every picture the batch planned is queued, drawn and tagged (or given up on after MAX_ATTEMPTS),
    sorting as tagged pictures come in."""
    from v3.jobs import MAX_ATTEMPTS
    con = connect()
    meta = json.load(open(os.path.join(DATA, f"autogen_{a.batch}.json"), encoding="utf-8"))
    while True:
        sort(a)
        queued = con.execute("SELECT count(*) FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?",
                             (a.batch,)).fetchone()[0]
        left = con.execute("SELECT count(*) FROM job WHERE kind IN ('render', 'tag') AND status != 'done' AND attempts < ? "
                           "AND (json_extract(payload, '$.round') = ? OR (kind = 'tag' AND json_extract(payload, '$.file') LIKE ?))",
                           (MAX_ATTEMPTS, a.batch, f"%{a.batch}%")).fetchone()[0]
        if queued >= meta["n"] and not left:
            print("batch sorted", flush=True)
            return
        time.sleep(300)


def read(a):
    from sklearn.metrics import roc_auc_score
    from v3.loop import where
    if os.path.exists(decisions_file(a.batch)):
        review(a, where)
    S = [(n, c, s, where(f)) for n, c, s, f in scored(a.batch)]
    S = [x for x in S if x[3]]
    lab = collections.Counter(v for *_, v in S)
    print(f"batch {a.batch}: {len(S)} pictures with a place ({dict(lab)})")
    if not lab["trash"]:
        print("no trash: the user has not done the trash pass on this batch")
    for c in ("all", "solo", "pair"):
        X = [x for x in S if c == "all" or x[1] == c]
        if not X:
            continue
        y = [v == "trash" for *_, v in X]
        nk = sum(v == "keep" for *_, v in X)
        npass = sum(v == "pass" for *_, v in X)
        print(f"\n--- {c}: {len(X)} pictures, {sum(y)} trash ({100 * sum(y) / len(X):.1f}%)"
              + (f", AUC trash vs rest {roc_auc_score(y, [s for _, _, s, _ in X]):.3f}" if 0 < sum(y) < len(X) else "")
              + " ---")
        print(f"  {'P >=':>5s} {'flagged':>8s} {'trash caught':>14s} {'precision':>10s} {'keep flagged':>13s} {'pass flagged':>13s}")
        for t in CUTS:
            F = [v for _, _, s, v in X if s >= t]
            tr = sum(v == "trash" for v in F)
            print(f"  {t:5.1f} {len(F):8d} {tr:6d}/{sum(y):<4d}({100 * tr / max(sum(y), 1):3.0f}%) "
                  f"{100 * tr / max(len(F), 1):9.1f}% {sum(v == 'keep' for v in F):6d}/{nk:<5d} "
                  f"{sum(v == 'pass' for v in F):6d}/{npass}")
        if nk and npass:
            kp = [(v == "keep", -s) for _, _, s, v in X if v != "trash"]
            print(f"  keep vs pass AUC (low P(trash) = keep): {roc_auc_score([k for k, _ in kp], [s for _, s in kp]):.3f}")


def review(a, where):
    """PicJudge's decisions against where the user left each picture after looking them over."""
    dec = json.load(open(decisions_file(a.batch), encoding="utf-8"))
    files = {n: f for n, _, _, f in scored(a.batch)}
    for c in ("all", "solo", "pair"):
        cnt = collections.Counter()
        for n, d in dec.items():
            if (c != "all" and d["cast"] != c) or n not in files or d.get("found"):
                continue            # found already sorted: PicJudge did not decide where it went
            cnt[("trash" if d["trash"] else "kept in", where(files[n]))] += 1
        tt, tp, tk = cnt[("trash", "trash")], cnt[("trash", "pass")], cnt[("trash", "keep")]
        mt = cnt[("kept in", "trash")]
        out = tt + tp + tk
        print(f"\n=== review, {c}: PicJudge threw out {out} of {sum(cnt.values())} ===")
        print(f"  still in _Trash {tt}; taken back out {tp + tk} (to _Keep {tk}): precision {100 * tt / max(out, 1):.1f}%")
        print(f"  left in, moved to _Trash by the user {mt}: trash caught {100 * tt / max(tt + mt, 1):.1f}% "
              f"of {tt + mt}")
        if cnt[("trash", None)] + cnt[("kept in", None)]:
            print(f"  gone from the folders: {cnt[('trash', None)]} of its trash, {cnt[('kept in', None)]} of the rest")
    print("\n(the user's review: a picture wrongly thrown out goes back to the batch folder or _Keep, a missed one "
          "to _Trash)")


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["predict", "sort", "watch", "read"])
    ap.add_argument("--batch", required=True)
    a = ap.parse_args()
    {"predict": predict, "sort": sort, "watch": watch, "read": read}[a.cmd](a)


if __name__ == "__main__":
    main()
