"""Round r10: the r6-r9 models checked again at a size that can tell 5 points apart, and whether a thrown-out
picture is the prompt's fault or the seed's.

Part A (performance): 1,200 slots (600 solo / 600 pair), each drawn by three arms on one seed:
  base       r6_argon, the production generator (Producer, 8 drafts, risk + dual price)
  lora_keep  Danbooru base + LoRA (TS 0.3, Keep 0.7, Fail -0.6) + FailurePreferenceML selector   (as in r9)
  lora_ts    Danbooru base + LoRA (TS 0.7, Keep 0.3, Fail -0.6) + FailurePreferenceML + novel bonus (as in r9)
  Every prompt carries `near`: its Jaccard closeness to the nearest of the user's own lines in r6_argon's corpus
  (built before r7), so the read shows the arms with and without near-copies (J >= 0.6).
Part B (seed or prompt): every prompt thrown out in r7-r9 (one per text: r7 drew some texts twice), plus two
  controls each from the same round, arm and cast (one kept, one passed), drawn again on 3 new seeds, and the
  original picture copied in under a new name (0 GPU: the user's consistency on exactly those pictures).
Duplicates (2% of A, 45+ slots later, copied: 0 GPU) and 60 anchors from earlier rounds measure the rater.
All of it is mixed in one blind folder, output/auto screening/v3eval/r10 (names e<sha1>.png), slot by slot.

Stopping is safe at any point: every slot's jobs (A, its duplicates, the B and anchor jobs placed at it) go in one
transaction, each slot draws from its own seeds, and the base arm's dual-price state is saved after every slot,
so `plan` run again skips what is queued and goes on as if never stopped. Renders resume through the supervisor.

Usage (from tools/, eg2-venv python):
  python -m v3.r10_round plan [--slots 1200] [--repeats 0.02] [--anchors 60]
  python -m v3.r10_round plan --dry 3        draw 3 slots, print them, queue nothing
  python -m v3.r10_round resume             supervisor + plan in the background, no windows (after the PC was off)
  python -m v3.r10_round read
"""
import argparse
import collections
import json
import os
import random
import subprocess
import sys
import time
from math import comb

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3.evalround import folder  # noqa: E402
from v3.jobs import WEIGHTED, enqueue  # noqa: E402
from v3.store import DATA, batch, connect, sha1, tags_of  # noqa: E402

ROUND = "r10"
ARMS = ("base", "lora_keep", "lora_ts")
SOURCE_ROUNDS = ("r7", "r8", "r9")
REDRAWS = 3
MIN_DUP_GAP = 45          # 45 slots = 135 A pictures + the B jobs between an original and its duplicate
NEAR = 0.6                # Jaccard at which a prompt counts as a near-copy of one of the user's lines
CAST_TAGS = {"1girl", "1boy", "solo", "hetero"}
META = os.path.join(DATA, f"meta_{ROUND}.json")
REDRAW_FILE = os.path.join(DATA, f"redraw_{ROUND}.json")
ANCHOR_FILE = os.path.join(DATA, f"anchors_{ROUND}.json")
STATE = os.path.join(DATA, f"{ROUND}_state_base.json")
LOG = os.path.join(DATA, f"{ROUND}_plan.log")
EG2_PY = r"E:\GEMINI workspace\eg2-venv\Scripts\python.exe"                   # torch: the planner
SYS_PY = r"C:\Users\kill9\AppData\Local\Programs\Python\Python312\python.exe"  # the supervisor, as at logon


def scene_tags(text):
    return frozenset(t.replace("_", " ").strip() for t in tags_of(text)) - CAST_TAGS


class Near:
    """Closeness of a prompt to the user's own lines (r6_argon's corpus without its pretraining lines, or `lines`:
    (cast, tags) pairs). Uses SciPy sparse CSR matrix dot products for batched queries when available."""
    def __init__(self, lines=None):
        if lines is None:
            lines = [(L["cast"], L["tags"]) for L in json.load(open(os.path.join(DATA, "lm_r6_argon", "corpus.json"),
                                                                      encoding="utf-8"))["corpus"] if not L.get("pre")]
        ref = {(c, frozenset(set(T) - CAST_TAGS)) for c, T in lines}
        self.ref = list(ref)
        self._use_sparse = False
        try:
            import numpy as np
            from scipy import sparse

            self._np = np
            self._sparse = sparse
            tag_ix = {}
            by_cast = collections.defaultdict(list)
            for c, S in self.ref:
                by_cast[c].append(S)
                for t in S:
                    if t not in tag_ix:
                        tag_ix[t] = len(tag_ix)
            self._tag_ix = tag_ix
            self._mats_T = {}
            self._lens = {}
            n_tags = len(tag_ix)
            for c, sets in by_cast.items():
                rows_i, cols_i = [], []
                ls = np.empty(len(sets), dtype=np.float32)
                for i, S in enumerate(sets):
                    ls[i] = len(S)
                    for t in S:
                        rows_i.append(i)
                        cols_i.append(tag_ix[t])
                self._mats_T[c] = sparse.csr_matrix(
                    (np.ones(len(rows_i), dtype=np.float32), (cols_i, rows_i)),
                    shape=(n_tags, len(sets)),
                    dtype=np.float32,
                )
                self._lens[c] = ls
            self._use_sparse = True
        except Exception:
            self._build_fallback_inv()

    def _build_fallback_inv(self):
        self.inv = collections.defaultdict(list)
        for i, (_, S) in enumerate(self.ref):
            for t in S:
                self.inv[t].append(i)

    def _call_fallback(self, cast, S):
        if not hasattr(self, "inv"):
            self._build_fallback_inv()
        cnt = collections.Counter(i for t in S for i in self.inv.get(t, ()))
        best = 0.0
        for i, k in cnt.most_common(400):
            c, T = self.ref[i]
            if c == cast:
                best = max(best, k / len(S | T))
        return round(best, 3)

    def max_jaccard_batch(self, cast, tag_sets):
        if not tag_sets:
            return []
        if not self._use_sparse:
            return [self._call_fallback(cast, S) for S in tag_sets]
        if cast not in self._mats_T or self._mats_T[cast].shape[1] == 0:
            return [0.0] * len(tag_sets)

        np = self._np
        M = len(tag_sets)
        q_r, q_c = [], []
        ql = np.empty(M, dtype=np.float32)
        tag_ix = self._tag_ix
        for qi, S in enumerate(tag_sets):
            ql[qi] = len(S)
            for t in S:
                idx = tag_ix.get(t)
                if idx is not None:
                    q_r.append(qi)
                    q_c.append(idx)
        Q = self._sparse.csr_matrix(
            (np.ones(len(q_r), dtype=np.float32), (q_r, q_c)),
            shape=(M, len(tag_ix)),
            dtype=np.float32,
        )
        C = (Q @ self._mats_T[cast]).tocsr()
        indptr, indices, cdata = C.indptr, C.indices, C.data
        ls = self._lens[cast]
        out = [0.0] * M
        for qi in range(M):
            a, b = indptr[qi], indptr[qi + 1]
            if a < b:
                inter = cdata[a:b]
                denom = np.maximum(ql[qi] + ls[indices[a:b]] - inter, 1.0)
                out[qi] = round(float((inter / denom).max()), 3)
        return out

    def __call__(self, cast, S):
        if self._use_sparse:
            return self.max_jaccard_batch(cast, [S])[0]
        return self._call_fallback(cast, S)


def producers(state):
    from v3.produce import Producer
    from v3.lora_produce import MultiLoRAArmProducer
    # CPU: ComfyUI draws beside the planner, and a second model in video memory pushes it out (2026-10-13)
    base = Producer(random.Random(0), state=state, model_dir=os.path.join(DATA, "lm_r6_argon"), algo="base", device="cpu")
    keep = MultiLoRAArmProducer(random.Random(0), w_ts=0.3, w_keep=0.7, w_fail=0.6, w_ml_step=0.8,
                                use_ml_selector=True, novel_bonus=1.4, device="cpu")
    ts = MultiLoRAArmProducer(random.Random(0), w_ts=0.7, w_keep=0.3, w_fail=0.6, w_ml_step=0.8,
                              use_ml_selector=True, novel_bonus=1.8, device="cpu")
    return {"base": base, "lora_keep": keep, "lora_ts": ts}


def draw(P, arm, k, cast):
    """Slot k's prompt from one arm, from that slot's own seed: a restart draws the same prompts, never earlier
    slots' again (r7 2026-10-30: a skip that left the arms' RNG behind drew 263 texts twice)."""
    rng = random.Random(f"{ROUND}-{arm}-{k}")
    if arm == "base":
        P[arm].gen.rng = rng
    else:
        P[arm].rng = rng
    return P[arm].one(cast)


# ------------------------------------------------------------------------------------------- Part B / anchors
def source_pictures(con):
    """Every original picture of r7-r9 with the user's verdict, one per text (the earliest)."""
    from v3.loop import where
    rows = []
    for R in SOURCE_ROUNDS:
        for pl, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (R,)):
            p = json.loads(pl)
            if p.get("arm") in (None, "dup", "anchor") or p.get("dup_of"):
                continue
            v = where(os.path.join(p["folder"], p["name"] + ".png"))
            if v:
                rows.append({"round": R, "slot": p["slot"], "arm": p["arm"], "cast": p["cast"], "text": p["text"],
                             "seed": p["seed"], "name": p["name"], "folder": p["folder"], "verdict": v})
    rows.sort(key=lambda r: (SOURCE_ROUNDS.index(r["round"]), r["slot"]))
    first = {}
    for r in rows:
        first.setdefault(r["text"], r)
    return list(first.values())


def choose_redraws(con):
    """The thrown-out prompts and their controls, chosen once and kept in DATA (a later re-sort of r7-r9 must not
    change a round half planned)."""
    if os.path.exists(REDRAW_FILE):
        return json.load(open(REDRAW_FILE, encoding="utf-8"))
    U = source_pictures(con)
    trash = [r for r in U if r["verdict"] == "trash"]
    rng = random.Random(f"{ROUND}-controls")
    pools = collections.defaultdict(list)
    for r in U:
        if r["verdict"] != "trash":
            pools[(r["round"], r["arm"], r["cast"], r["verdict"])].append(r)
            pools[(r["round"], r["cast"], r["verdict"])].append(r)
            pools[(r["cast"], r["verdict"])].append(r)
    for v in pools.values():
        rng.shuffle(v)
    used, items = set(), []
    for t in trash:
        items.append(dict(t, role="trash"))
        for want in ("keep", "pass"):
            for key in ((t["round"], t["arm"], t["cast"], want), (t["round"], t["cast"], want), (t["cast"], want)):
                pick = next((c for c in pools[key] if c["name"] not in used), None)
                if pick:
                    used.add(pick["name"])
                    items.append(dict(pick, role=want, control_of=t["name"]))
                    break
    json.dump(items, open(REDRAW_FILE, "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    return items


def choose_anchors(con, n, skip_files):
    """As evalround.anchors (earlier rounds' pictures the picture judge found hardest, half thrown out then, half
    passed), but returned to be queued as copies spread over the round instead of copied in at once."""
    if os.path.exists(ANCHOR_FILE):
        return json.load(open(ANCHOR_FILE, encoding="utf-8"))
    from v3.jobs import moved
    from v3.picjudge import PicJudge
    pj = PicJudge()
    rows = con.execute("""SELECT r.id, r.file, r.seed, r.mode, p.text, t.tags, l.value FROM render r
                          JOIN prompt p ON p.id = r.prompt_id JOIN tagger t ON t.render_id = r.id
                          JOIN label l ON l.render_id = r.id AND l.source = 'user:eval'
                          WHERE r.source LIKE 'eval:%' AND r.source NOT LIKE ?""", (f"eval:{ROUND}:%",)).fetchall()
    rng = random.Random(f"anchors-{ROUND}")
    scored = []
    for rid, f, seed, mode, text, tg, lab in rows:
        f = moved(con, {"file": f, "render": rid})
        if os.path.exists(f) and os.path.normcase(f) not in skip_files:
            scored.append((abs(pj.score(json.loads(tg), tags_of(text)) - 0.5), rid, f, seed, mode, text, lab))
    out = {}
    for want in ("trash", "pass"):
        pool = sorted(x for x in scored if x[6] == want)[: n * 2]
        for _, rid, f, seed, mode, text, lab in rng.sample(pool, min(len(pool), n // 2)):
            name = "e" + sha1(ROUND, "anchor", rid)[:10]
            out[name + ".png"] = {"render": rid, "label": lab, "file": f, "seed": seed, "cast": mode, "text": text}
    json.dump(out, open(ANCHOR_FILE, "w", encoding="utf-8"), ensure_ascii=False, indent=0)
    return out


def copy_source(f):
    """(folder, name) of a picture for a copy job: the folder it was made in, as the user may move it on."""
    d, b = os.path.split(f)
    if os.path.basename(d) in ("_Trash", "_Keep"):
        d = os.path.dirname(d)
    return d, os.path.splitext(b)[0]


def side_jobs(con, slots, n_anchors, target):
    """Part B and anchor jobs, each placed at a slot of its own: {slot: [(key, payload)]}."""
    items = choose_redraws(con)
    skip = {os.path.normcase(os.path.join(it["folder"], it["name"] + ".png")) for it in items}
    anch = choose_anchors(con, n_anchors, skip) if n_anchors else {}
    at = collections.defaultdict(list)

    def place(key, payload):
        at[random.Random(f"{ROUND}-place-" + "-".join(map(str, key))).randrange(slots)].append((key, payload))

    for it in items:
        common = {"round": ROUND, "part": "B", "cast": it["cast"], "text": it["text"], "role": it["role"],
                  "orig_round": it["round"], "orig_arm": it["arm"], "orig_name": it["name"], "orig_verdict": it["verdict"],
                  "folder": target}
        name = "e" + sha1(ROUND, "B", it["name"], "copy")[:10]
        place((ROUND, "B", it["name"], "copy"),
              dict(common, arm="copy", j=0, seed=it["seed"], name=name, dup_of=it["name"], dup_folder=it["folder"]))
        for j in range(1, REDRAWS + 1):
            seed = random.Random(f"{ROUND}-redraw-{it['name']}-{j}").getrandbits(48)
            name = "e" + sha1(ROUND, "B", it["name"], j)[:10]
            place((ROUND, "B", it["name"], j), dict(common, arm="redraw", j=j, seed=seed, name=name))
    for fname, a in anch.items():
        d, orig = copy_source(a["file"])
        place((ROUND, "anchor", fname),
              {"round": ROUND, "part": "anchor", "arm": "anchor", "cast": a["cast"] or "solo", "text": a["text"],
               "seed": a["seed"], "name": fname[:-4], "folder": target, "dup_of": orig, "dup_folder": d,
               "label": a["label"]})
    return at, items, anch


# ------------------------------------------------------------------------------------------------------ plan
def plan_lock():
    """One planner at a time: two would draw the same slots and both write the base arm's state."""
    import msvcrt
    f = open(os.path.join(DATA, f"{ROUND}_plan.lock"), "a+")
    try:
        msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
    except OSError:
        sys.exit(f"another {ROUND} planner is running")
    return f


def plan(args):
    target = folder(ROUND)
    if args.dry:
        P, near = producers(None), Near()
        for k in range(args.dry):
            cast = "solo" if k % 2 == 0 else "pair"
            for a in ARMS:
                t0 = time.time()
                T = draw(P, a, k, cast)
                print(f"slot {k} {cast} {a:9s} {time.time() - t0:5.1f}s near {near(cast, scene_tags(', '.join(T))):.2f} | {', '.join(T)}")
        return

    lock = plan_lock()  # noqa: F841
    os.makedirs(target, exist_ok=True)
    meta = {"round": ROUND, "arms": ARMS, "slots": args.slots, "repeats": args.repeats, "anchors": args.anchors,
            "redraws": REDRAWS, "min_dup_gap": MIN_DUP_GAP, "near": NEAR, "source_rounds": SOURCE_ROUNDS}
    if os.path.exists(META):
        old = json.load(open(META, encoding="utf-8"))
        if (old["slots"], old["repeats"], old["anchors"]) != (args.slots, args.repeats, args.anchors):
            sys.exit(f"{ROUND} was planned with slots/repeats/anchors {old['slots']}/{old['repeats']}/{old['anchors']}: "
                     "run plan with the same values")
    else:
        json.dump(meta, open(META, "w", encoding="utf-8"), ensure_ascii=False, indent=2)

    con = connect()
    at, items, anch = side_jobs(con, args.slots, args.anchors, target)
    print(f"Part B: {len(items)} prompts ({sum(i['role'] == 'trash' for i in items)} thrown out) x "
          f"(copy + {REDRAWS} seeds); anchors {len(anch)}", flush=True)

    dup_prob = args.repeats * args.slots / max(args.slots - MIN_DUP_GAP, 1)
    dups = collections.defaultdict(list)
    for k in range(args.slots - MIN_DUP_GAP):
        for a in ARMS:
            if random.Random(f"dup-{ROUND}-{k}-{a}").random() < dup_prob:
                off = random.Random(f"dup-offset-{ROUND}-{k}-{a}").randint(MIN_DUP_GAP, min(MIN_DUP_GAP + 30, args.slots - 1 - k))
                dups[k + off].append((k, a))

    known, have = {}, collections.defaultdict(set)
    for pl, in con.execute("SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (ROUND,)):
        p = json.loads(pl)
        if p.get("part") == "A":
            known[(p["slot"], p["arm"])] = p
            have[p["slot"]].add(p["arm"])
    done = {k for k, s in have.items() if s >= set(ARMS)}
    print(f"{len(done)}/{args.slots} slots already queued", flush=True)
    if len(done) == args.slots:
        return

    P, near = producers(STATE), Near()
    t0, n_new = time.time(), 0
    for k in range(args.slots):
        if k in done:
            continue
        cast = "solo" if k % 2 == 0 else "pair"
        seed = random.Random(f"{ROUND}-seed-{k}").getrandbits(48)
        jobs = []
        for a in ARMS:
            T = draw(P, a, k, cast)
            text = ", ".join(T)
            p = {"round": ROUND, "part": "A", "slot": k, "cast": cast, "arm": a, "seed": seed, "draw": 0, "text": text,
                 "near": near(cast, scene_tags(text)), "name": "e" + sha1(ROUND, k, a)[:10], "folder": target}
            jobs.append(((ROUND, k, a), p))
            known[(k, a)] = p
        for ok, oa in dups[k]:
            o = known.get((ok, oa))
            if o:
                jobs.append(((ROUND, ok, oa, "dup"), dict(o, slot=k, orig_slot=ok, arm="dup", dup_of=o["name"],
                                                          name="e" + sha1(ROUND, ok, oa, "dup")[:10])))
        jobs += at.get(k, [])
        random.Random(f"order-{ROUND}-{k}").shuffle(jobs)
        with batch(con):
            for key, p in jobs:
                enqueue(con, "render", key, p)
        P["base"].save()
        n_new += 1
        if n_new % 25 == 0 or k == args.slots - 1:
            el = time.time() - t0
            print(f"slot {k + 1}/{args.slots} queued ({el / n_new:.1f} s/slot)", flush=True)
    print(f"Planning complete: {target}", flush=True)


def resume(_args):
    """After the PC was off: the supervisor (draws once ComfyUI answers) and the planner, both with no window and
    outside this terminal; each leaves at once if one is already running."""
    sys_pyw = os.path.join(os.path.dirname(SYS_PY), "pythonw.exe")
    eg2w = os.path.join(os.path.dirname(EG2_PY), "pythonw.exe")

    def start(cmdline, log):
        ps = ("Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{CommandLine='"
              + cmdline.replace("'", "''") + "'; CurrentDirectory='" + TOOLS.replace("'", "''") + "'} | Out-Null")
        subprocess.run(["powershell", "-NoProfile", "-Command", ps], check=True)
        print("started:", cmdline, "->", log)

    sup_log = os.path.join(DATA, "supervise_console.log")
    start(f'"{sys_pyw}" -m v3.bg "{sup_log}" -- "{SYS_PY}" -X utf8 -u "{os.path.join(HERE, "supervise.py")}"', sup_log)
    start(f'"{eg2w}" -m v3.bg "{LOG}" -- "{EG2_PY}" -X utf8 -u -W ignore -m v3.r10_round plan', LOG)
    print("ComfyUI must be running for pictures to be drawn (the supervisor waits for it).")


# ------------------------------------------------------------------------------------------------------ read
def mc(x, y):
    n, k = x + y, min(x, y)
    return min(1.0, 2 * sum(comb(n, i) for i in range(k + 1)) / 2 ** n) if n else 1.0


def holm(ps):
    order = sorted(range(len(ps)), key=lambda i: ps[i])
    out, run = [0.0] * len(ps), 0.0
    for r, i in enumerate(order):
        run = max(run, min(1.0, (len(ps) - r) * ps[i]))
        out[i] = run
    return out


def perm_test(a, b, n=20000, seed=0):
    """Two-sided permutation test on the difference of means of per-prompt values (the prompt is the unit)."""
    rng = random.Random(seed)
    obs = abs(sum(a) / len(a) - sum(b) / len(b))
    pool, na, hit = a + b, len(a), 0
    for _ in range(n):
        rng.shuffle(pool)
        x, y = pool[:na], pool[na:]
        hit += abs(sum(x) / na - sum(y) / len(y)) >= obs - 1e-12
    return (hit + 1) / (n + 1)


def read(_args):
    from v3.loop import where
    from v3.r9_round import agreement
    con = connect()
    target = folder(ROUND)
    trash, keep = (set(os.listdir(os.path.join(target, s))) if os.path.isdir(os.path.join(target, s)) else set()
                   for s in ("_Trash", "_Keep"))
    root = {f for f in os.listdir(target) if f.endswith(".png")} if os.path.isdir(target) else set()
    jobs = [json.loads(pl) for pl, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (ROUND,))]
    status = collections.Counter(s for s, in con.execute(
        "SELECT status FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') = ?", (ROUND,)))
    print(f"=== Round {ROUND}: {len(jobs)} jobs ({dict(status)}); in folder {len(trash) + len(keep) + len(root)} "
          f"({len(keep)} Keep, {len(trash)} Trash, {len(root)} not moved) ===")
    for p in jobs:
        p["v"] = where(os.path.join(p["folder"], p["name"] + ".png"))
    jobs = [p for p in jobs if p["v"]]
    if not jobs:
        return

    # rater
    A = [p for p in jobs if p.get("part") == "A" and p["arm"] in ARMS]
    by_name = {p["name"]: p["v"] for p in A}
    dp = [(by_name[p["dup_of"]], p["v"]) for p in jobs if p.get("part") == "A" and p["arm"] == "dup" and p["dup_of"] in by_name]
    if dp:
        agreement("Repeat consistency, duplicates of A", dp, ("orig", "dup"), ("trash", "keep"), 85)
    ap = [(p["label"], p["v"]) for p in jobs if p.get("part") == "anchor"]
    if ap:
        agreement("Historical anchors", ap, ("then", "now"), ("trash",), 80)

    # ---------------------------------------------------------------- Part A
    print(f"\n--- Part A: arms (near = Jaccard >= {NEAR} to one of the user's lines in r6_argon's corpus) ---")
    print(f"{'arm':10s} {'cast':4s} {'N':>5s} {'Keep%':>6s} {'Trash%':>6s} {'Pass%':>6s} {'near%':>6s} "
          f"{'Keep|near':>10s} {'Keep|far':>9s}")
    for a in ARMS:
        for c in ("all", "solo", "pair"):
            X = [p for p in A if p["arm"] == a and (c == "all" or p["cast"] == c)]
            if not X:
                continue
            nr = [p for p in X if p["near"] >= NEAR]
            fr = [p for p in X if p["near"] < NEAR]
            kr = lambda Y: f"{100 * sum(p['v'] == 'keep' for p in Y) / len(Y):5.1f}({len(Y)})" if Y else "-"  # noqa: E731
            print(f"{a:10s} {c:4s} {len(X):5d} {100 * sum(p['v'] == 'keep' for p in X) / len(X):6.1f} "
                  f"{100 * sum(p['v'] == 'trash' for p in X) / len(X):6.1f} {100 * sum(p['v'] == 'pass' for p in X) / len(X):6.1f} "
                  f"{100 * len(nr) / len(X):6.1f} {kr(nr):>10s} {kr(fr):>9s}")

    slots = collections.defaultdict(dict)
    for p in A:
        slots[(p["slot"], p["cast"])][p["arm"]] = p
    pairs = (("lora_keep", "base"), ("lora_ts", "base"), ("lora_ts", "lora_keep"))
    for what in ("keep", "trash"):
        print(f"\n--- Part A: paired by slot, {what} (wins = slots where only that arm's picture was {what}"
              f"{'' if what == 'keep' else ', i.e. the worse side'}); Holm over the two arms vs base on 'all' ---")
        for strat in ("every slot", "base far", "base near"):
            res = []
            for a1, a2 in pairs:
                for c in ("all", "solo", "pair"):
                    X = [m for (s, cc), m in slots.items() if a1 in m and a2 in m and (c == "all" or cc == c)
                         and (strat == "every slot" or (m.get("base", {}).get("near", 0) >= NEAR) == (strat == "base near"))]
                    w = sum(m[a1]["v"] == what and m[a2]["v"] != what for m in X)
                    l_ = sum(m[a1]["v"] != what and m[a2]["v"] == what for m in X)
                    d = (sum(m[a1]["v"] == what for m in X) - sum(m[a2]["v"] == what for m in X)) / max(len(X), 1)
                    res.append((a1, a2, c, len(X), w, l_, d, mc(w, l_)))
            adj = holm([r[7] for r in res if r[2] == "all" and r[1] == "base"]) if strat == "every slot" else []
            print(f"  [{strat}]")
            j = 0
            for a1, a2, c, n, w, l_, d, p in res:
                extra = ""
                if adj and c == "all" and a2 == "base":
                    extra = f"  Holm p={adj[j]:.4f}"
                    j += 1
                print(f"    {a1:9s} vs {a2:9s} {c:4s} n={n:4d}  {w:3d}/{l_:<3d} delta {100 * d:+5.1f}pt  p={p:.4f}{extra}")

    # ---------------------------------------------------------------- Part B
    B = [p for p in jobs if p.get("part") == "B"]
    if not B:
        return
    # a prompt whose original was drawn with a tag read as a weight (jobs.literal) failed in the pipeline, not
    # the model: its copy is stripes, and only redraws after the fix are the prompt's own
    broken = {p["orig_name"] for p in B if WEIGHTED.search(p["text"])}
    if broken:
        print(f"\n  left out of Part B, drawn with a tag read as a weight: {sorted(broken)}")
        B = [p for p in B if p["orig_name"] not in broken]
    print(f"\n--- Part B: thrown-out prompts and controls drawn again on {REDRAWS} new seeds ---")
    per = collections.defaultdict(lambda: {"copy": None, "re": []})
    for p in B:
        it = per[p["orig_name"]]
        it.update(cast=p["cast"], role=p["role"])
        if p["arm"] == "copy":
            it["copy"] = p["v"]
        else:
            it["re"].append(p["v"])
    full = {k: v for k, v in per.items() if len(v["re"]) == REDRAWS and v["copy"]}
    print(f"  prompts with the copy and all {REDRAWS} redraws drawn and present: {len(full)}/{len(per)}")
    print(f"  {'cast':4s} {'then':5s} {'n':>4s} | copy now: {'trash':>5s} {'keep':>5s} | redraws: {'trash':>5s} "
          f"{'keep':>5s} {'>=1 trash':>9s} | #trash of {REDRAWS}: dist")
    rate = {}
    for c in ("solo", "pair", "all"):
        for role in ("trash", "keep", "pass"):
            X = [v for v in full.values() if v["role"] == role and (c == "all" or v["cast"] == c)]
            if not X:
                continue
            re = [x for v in X for x in v["re"]]
            rate[(c, role)] = sum(x == "trash" for x in re) / len(re)
            dist = collections.Counter(sum(x == "trash" for x in v["re"]) for v in X)
            print(f"  {c:4s} {role:5s} {len(X):4d} | {'':10s}{sum(v['copy'] == 'trash' for v in X) / len(X):5.2f} "
                  f"{sum(v['copy'] == 'keep' for v in X) / len(X):5.2f} | {'':9s}{rate[(c, role)]:5.2f} "
                  f"{sum(x == 'keep' for x in re) / len(re):5.2f} {sum(any(x == 'trash' for x in v['re']) for v in X) / len(X):9.2f} | "
                  + " ".join(f"{i}:{dist[i]}" for i in range(REDRAWS + 1)))

    print("\n  Seed or prompt (per prompt: share of its redraws thrown out; permutation test, the prompt is the unit):")
    for c in ("solo", "pair", "all"):
        T = [v for v in full.values() if v["role"] == "trash" and (c == "all" or v["cast"] == c)]
        C = [v for v in full.values() if v["role"] != "trash" and (c == "all" or v["cast"] == c)]
        if not T or not C:
            continue
        f = lambda v: sum(x == "trash" for x in v["re"]) / REDRAWS  # noqa: E731
        rt, rc = sum(map(f, T)) / len(T), sum(map(f, C)) / len(C)
        p = perm_test([f(v) for v in T], [f(v) for v in C], seed=hash(c) & 0xffff)
        ceil = sum(v["copy"] == "trash" for v in T) / len(T)       # the same picture shown again
        conf = [v for v in T if v["copy"] == "trash"]
        rconf = sum(map(f, conf)) / len(conf) if conf else float("nan")
        share = (rt - rc) / (ceil - rc) if ceil > rc else float("nan")
        print(f"    {c:4s} thrown-out prompts {len(T):3d}: redraw trash {rt:.3f} vs controls {rc:.3f} "
              f"(x{rt / rc if rc else float('inf'):.1f}, p={p:.4f}); same picture again {ceil:.2f}; "
              f"redraw trash when the copy was thrown out again {rconf:.3f} (n={len(conf)}); "
              f"prompt's share of the failure vs the rater's ceiling {share:.2f}")
    print("\n  Keep follows the prompt too? (redraws kept: kept prompts vs passed prompts)")
    for c in ("solo", "pair", "all"):
        K = [v for v in full.values() if v["role"] == "keep" and (c == "all" or v["cast"] == c)]
        Q = [v for v in full.values() if v["role"] == "pass" and (c == "all" or v["cast"] == c)]
        if not K or not Q:
            continue
        f = lambda v: sum(x == "keep" for x in v["re"]) / REDRAWS  # noqa: E731
        p = perm_test([f(v) for v in K], [f(v) for v in Q], seed=1 + (hash(c) & 0xffff))
        print(f"    {c:4s} kept prompts {len(K):3d}: redraws kept {sum(map(f, K)) / len(K):.3f} vs passed prompts "
              f"{sum(map(f, Q)) / len(Q):.3f} (p={p:.4f}); same picture kept again "
              f"{sum(v['copy'] == 'keep' for v in K) / len(K):.2f}")


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("plan")
    p.add_argument("--slots", type=int, default=1200)
    p.add_argument("--repeats", type=float, default=0.02)
    p.add_argument("--anchors", type=int, default=60)
    p.add_argument("--dry", type=int, default=0)
    sub.add_parser("resume")
    sub.add_parser("read")
    a = ap.parse_args()
    {"plan": plan, "resume": resume, "read": read}[a.cmd](a)


if __name__ == "__main__":
    main()
