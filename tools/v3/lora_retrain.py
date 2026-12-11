"""Unified Self-Improvement Engine for v3 Multi-LoRA & Failure/Preference Critic:
Gathers `output/tag screening`, `output/_Keep`, all v3 sorted rounds, and user-checked sorted folders
(`Keep / Pass / Trash`), retrains `LoRA_ts`, `LoRA_keep` (SFT + `Keep > Pass` DPO), `LoRA_fail`, and
`FailurePreferenceCritic`, runs an offline safety gate (holdout AUC/NLL + 100 simulated prompts), and
promotes atomically with backup snapshots and 1-click rollback.

Usage (`E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe -m v3.lora_retrain ...`):
  folders [--json]
  mark --folder <path> (--done | --undone) [--json]
  scan [--export] [--no-near-copies] [--json]
  train [--export] [--only ts|keep|fail] [--device auto|cpu|cuda] [--skip-dpo] [--force] [--json-progress]
  rollback --snapshot <name> [--json]
"""
import argparse
import collections
from contextlib import contextmanager
import datetime
import gc
import glob
import hashlib
import json
import os
import random
import shutil
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
EXP = os.path.normpath(os.path.join(TOOLS, "..", "experiments"))
sys.path[:0] = [TOOLS, os.path.join(EXP, "multicast"), os.path.join(EXP, "autoloop")]

from v3.evalround import LAB as LAB_RELEASE  # noqa: E402
from v3.lm import CAST_TAGS, GIVEN, SPECIAL, encode, refine_facets, save_atomic, under  # noqa: E402
from v3.lora_lm import LoRAAdapter, MultiLoRAGPT, SUITE_DIR, loss_of, make_batches, suite_line, train_lora, train_lora_dpo  # noqa: E402
from v3.loop import REQUESTS, sorted_renders, where  # noqa: E402
from v3.store import DATA, _active_data_dir, batch, clean_raw_prompt, connect, connection, is_isolated_data_env, sha1, tags_of, vocab_hash_of  # noqa: E402

OUTPUT = (
    os.environ.get("COMFYVIEW_COMFY_OUTPUT")
    or os.environ.get("COMFYVIEW_OUTPUT_DIR")
    or r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\output"
)
TAG_SCREENING = os.path.join(OUTPUT, "tag screening")
KEEP = os.path.join(OUTPUT, "_Keep")
NEXT = SUITE_DIR + "_next"
COMFY = (os.environ.get("COMFYVIEW_COMFY_URL") or "http://127.0.0.1:8188").rstrip("/")
NEAR = 0.6
APP_DATA_ROOT = os.path.dirname(os.path.dirname(DATA))


def _default_comfyview_db():
    env_db = os.environ.get("COMFYVIEW_DB")
    if env_db:
        return env_db
    v3_db = os.path.join(APP_DATA_ROOT, ".image_manager_v3.db")
    if os.path.exists(v3_db):
        return v3_db
    return os.path.join(APP_DATA_ROOT, ".image_manager_v2.db")


COMFYVIEW_DB = _default_comfyview_db()


def _is_isolated_data_env():
    return is_isolated_data_env()


def _default_kb_paths():
    from v3 import store as _store
    kb_override = os.environ.get("COMFYVIEW_V3_KB", "").strip()
    if kb_override:
        kb_dir = kb_override
    else:
        data_dir = (
            os.environ.get("COMFYVIEW_V3_DATA", "").strip()
            or (DATA if DATA != _store.DATA else _active_data_dir())
        )
        kb_dir = os.path.join(data_dir, "kb")
    critic_p = os.environ.get("COMFYVIEW_FAILURE_ML_PATH", "").strip() or os.path.join(kb_dir, "failure_ml.pt")
    reranker_p = os.environ.get("COMFYVIEW_RERANKER_PATH", "").strip() or os.path.join(kb_dir, "qwen_reranker.pt")
    return critic_p, reranker_p


def _make_unique_subdir(parent_dir, prefix):
    base = f"{prefix}_{datetime.datetime.now():%Y%m%d_%H%M%S_%f}"
    name = base
    path = os.path.join(parent_dir, name)
    suffix = 1
    while True:
        try:
            os.makedirs(path, exist_ok=False)
            return name, path
        except FileExistsError:
            name = f"{base}_{suffix}"
            path = os.path.join(parent_dir, name)
            suffix += 1
EXCLUDED_TOP = {"_keep", "_trash", "tag screening", "auto screening"}

LABS = [os.path.normpath(os.path.join(TOOLS, "..", "target_test", "release", "preference-lab.exe")), LAB_RELEASE]
TASKS = {
    "ts": ({"ts": 1.0, "keep": 0.0, "fail": 0.0}, 20, 1.5e-3, False),
    "keep": ({"ts": 0.0, "keep": 1.0, "fail": 0.0}, 20, 1.5e-3, False),
    "fail": ({"ts": 0.0, "keep": 0.0, "fail": -1.0}, 15, 1.5e-3, True),
}
SUITE_MANAGED = ("corpus.json", "best.pt", "lora_ts.pt", "lora_keep.pt", "lora_fail.pt", "policy.json")


def norm_path(p):
    return os.path.normpath(p).replace("\\", "/")


@contextmanager
def isolate_stdout_for_json(enabled=True):
    """Duplicate OS FD 1 for clean JSON output while redirecting FD 1 & sys.stdout to stderr."""
    if not enabled:
        yield sys.stdout
        return
    if sys.stdout is sys.stderr:
        yield sys.stdout
        return
    try:
        fd = sys.stdout.fileno()
    except Exception:
        old = sys.stdout
        sys.stdout = sys.stderr
        try:
            yield old
        finally:
            sys.stdout = old
        return
    if fd != 1:
        old = sys.stdout
        sys.stdout = sys.stderr
        try:
            yield old
        finally:
            sys.stdout = old
        return
    sys.stdout.flush()
    proto_fd = os.dup(1)
    os.set_inheritable(proto_fd, False)
    os.dup2(2, 1)
    old_stdout = sys.stdout
    sys.stdout = sys.stderr
    proto_out = os.fdopen(proto_fd, "w", encoding="utf-8", buffering=1)
    try:
        yield proto_out
    finally:
        try:
            proto_out.flush()
        finally:
            os.dup2(proto_fd, 1)
            sys.stdout = old_stdout
            proto_out.close()


def emit_progress(pct, stage, enabled=True, progress_cb=None):
    if progress_cb is not None:
        progress_cb(float(pct), str(stage))
    if enabled:
        print(f"PROGRESS {int(round(pct))} {stage}", file=sys.stderr, flush=True)


def latest_export():
    """The newest library export beside the one loop.py names (requests_<date>.jsonl)."""
    found = sorted(glob.glob(os.path.join(os.path.dirname(REQUESTS), "requests_*.jsonl")), key=os.path.getmtime)
    return found[-1] if found else REQUESTS


def lab():
    have = [p for p in LABS if os.path.exists(p)]
    if not have:
        raise FileNotFoundError(f"preference-lab executable not found in any configured path: {LABS}")
    newest = max(have, key=os.path.getmtime)
    if os.path.getmtime(newest) < datetime.datetime(2026, 10, 17).timestamp():
        sys.exit(f"{newest} predates the database's schema versioning: build preference-lab again "
                 "(experiments/preference-lab: cargo build --release --bin preference-lab)")
    return newest


def export_library():
    """preference-lab --index (new pictures into its database), then --export <requests_<today>.jsonl>."""
    out = os.path.join(os.path.dirname(REQUESTS), f"requests_{datetime.date.today():%Y-%m-%d}.jsonl")
    exe = lab()
    print(f"library: indexing new pictures ({exe}) ...", file=sys.stderr, flush=True)
    subprocess.run([exe, "--index"], stdout=sys.stderr, check=True)
    subprocess.run([exe, "--export", out + ".part"], stdout=sys.stderr, check=True)
    os.replace(out + ".part", out)
    return out


def comfy_status():
    """Return ('unreachable' | 'idle' | 'busy')."""
    try:
        with urllib.request.urlopen(COMFY + "/queue", timeout=3) as resp:
            q = json.loads(resp.read())
        if not q.get("queue_running") and not q.get("queue_pending"):
            return "idle"
        return "busy"
    except Exception as exc:
        if not isinstance(exc, (OSError, TimeoutError, urllib.error.URLError)):
            print(f"! comfy_status unexpected error: {exc}", file=sys.stderr, flush=True)
        return "unreachable"


def free_comfy():
    """Unload ComfyUI models so LoRA/critic training can use GPU memory when ComfyUI is idle."""
    try:
        req = urllib.request.Request(
            COMFY + "/free",
            json.dumps({"unload_models": True, "free_memory": True}).encode(),
            {"Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=10) as resp:
            resp.read()
        return True
    except Exception as exc:
        print(f"! free_comfy skipped ({exc})", file=sys.stderr, flush=True)
        return False


CUDA_FALLBACK_DEVICE_LABEL = "cpu (CUDA driver fallback)"


def _resolve_device_with_fallback(requested):
    import torch
    st = comfy_status()
    if requested == "cpu":
        return "cpu", st, None
    if requested == "cuda":
        if not torch.cuda.is_available():
            sys.exit("CUDA requested, but PyTorch CUDA is unavailable")
        if st == "busy":
            sys.exit("ComfyUI is actively rendering: wait until idle or pass --device auto/cpu")
        if st == "idle":
            free_comfy()
        return "cuda", st, None
    # auto
    try:
        has_cuda = bool(torch.cuda.is_available())
    except (RuntimeError, AssertionError) as exc:
        print(f"! CUDA availability check failed ({exc}); falling back to cpu", file=sys.stderr, flush=True)
        return "cpu", st, str(exc) or type(exc).__name__
    if not has_cuda or st == "busy":
        return "cpu", st, None
    if st == "idle":
        free_comfy()
    try:
        _probe = torch.zeros(1, device="cuda")
        del _probe
    except (RuntimeError, AssertionError) as exc:
        print(f"! CUDA initialization failed ({exc}); falling back to cpu", file=sys.stderr, flush=True)
        try:
            torch.cuda.empty_cache()
            torch.cuda.ipc_collect()
        except Exception:
            pass
        return "cpu", st, str(exc) or type(exc).__name__
    return "cuda", st, None


def resolve_device(requested):
    dev, st, _ = _resolve_device_with_fallback(requested)
    return dev, st


def v3_rounds(con):
    return sorted({r for r, in con.execute(
        "SELECT DISTINCT json_extract(payload, '$.round') FROM job WHERE kind = 'render'") if r})


def _count_pngs(folder):
    n = 0
    latest = 0.0
    if not os.path.isdir(folder):
        return 0, 0.0
    with os.scandir(folder) as it:
        for entry in it:
            if entry.is_file() and entry.name.lower().endswith(".png"):
                n += 1
                try:
                    mt = entry.stat().st_mtime
                    if mt > latest:
                        latest = mt
                except OSError:
                    pass
    return n, latest


def discover_folders(con, output_root=OUTPUT):
    """Discover candidate output folders and check `sorted_folder` table for user completion marks."""
    marked = {
        norm_path(p): {"marked_at": ma, "n_keep": nk, "n_pass": np_, "n_trash": nt}
        for p, ma, nk, np_, nt in con.execute(
            "SELECT path, marked_at, n_keep, n_pass, n_trash FROM sorted_folder"
        ).fetchall()
    }
    candidates = []
    if os.path.isdir(output_root):
        with os.scandir(output_root) as it:
            for e in it:
                if e.is_dir() and e.name.lower() not in EXCLUDED_TOP:
                    candidates.append((e.name, e.path))
        for sub in ("v3auto", "v3eval"):
            parent = os.path.join(output_root, "auto screening", sub)
            if os.path.isdir(parent):
                with os.scandir(parent) as it:
                    for e in it:
                        if e.is_dir() and e.name.lower() not in ("_keep", "_trash"):
                            candidates.append((f"{sub}/{e.name}", e.path))

    seen = set()
    rows = []
    for label, path in candidates:
        np_str = norm_path(path)
        if np_str in seen:
            continue
        seen.add(np_str)
        n_root, mt0 = _count_pngs(path)
        n_keep, mt1 = _count_pngs(os.path.join(path, "_Keep"))
        n_trash, mt2 = _count_pngs(os.path.join(path, "_Trash"))
        if n_root + n_keep + n_trash == 0:
            continue
        modified = max(mt0, mt1, mt2, os.path.getmtime(path))
        m = marked.get(np_str)
        rows.append({
            "path": np_str,
            "label": label,
            "n_root": n_root,
            "n_keep": n_keep,
            "n_trash": n_trash,
            "done": m is not None,
            "marked_at": m["marked_at"] if m else None,
            "modified": modified,
        })
    rows.sort(key=lambda r: r["modified"], reverse=True)
    return rows


def read_comfyview_prompts(comfy_db=None, requests=None):
    """Read image prompts strictly read-only from ComfyView's `.image_manager_v3.db` / `.image_manager_v2.db`,
    falling back to `requests_*.jsonl` for historical images not in the index."""
    if comfy_db is None:
        comfy_db = _default_comfyview_db()
    by_path = {}
    if comfy_db and os.path.exists(comfy_db):
        ro = None
        try:
            ro = sqlite3.connect(f"file:{comfy_db}?mode=ro", uri=True, timeout=10)
            for path, raw in ro.execute("SELECT path, prompt FROM images WHERE prompt IS NOT NULL AND prompt != ''"):
                if path and raw:
                    T = clean_raw_prompt(raw)
                    if len(T) >= 4:
                        by_path[norm_path(path).lower()] = T
        except sqlite3.Error as exc:
            print(f"! read_comfyview_prompts skipped ({exc})", file=sys.stderr, flush=True)
        finally:
            if ro is not None:
                ro.close()
    if requests and os.path.exists(requests):
        with open(requests, encoding="utf-8") as f:
            for line in f:
                if not line.strip():
                    continue
                try:
                    rec = json.loads(line)
                    fp = norm_path(rec.get("file", "")).lower()
                    if fp and fp not in by_path and rec.get("tags"):
                        T = clean_raw_prompt(", ".join(rec["tags"]))
                        if len(T) >= 4:
                            by_path[fp] = T
                except Exception as exc:
                    print(f"! read_comfyview_prompts bad line skipped: {exc}", file=sys.stderr, flush=True)
                    continue
    return by_path


def _scan_folder_verdicts(con, folders, prompt_map):
    """Extract categorized records from checked `sorted_folder` entries."""
    out = []
    marked_paths = {norm_path(p) for p, in con.execute("SELECT path FROM sorted_folder")}
    selected = [f for f in folders if f["path"] in marked_paths]
    for f in selected:
        fpath = f["path"]
        label = f["label"]
        for sub, verdict in (("_Keep", "keep"), ("_Trash", "trash"), ("", "pass")):
            sub_dir = os.path.join(fpath, sub) if sub else fpath
            if not os.path.isdir(sub_dir):
                continue
            with os.scandir(sub_dir) as it:
                for entry in it:
                    if not (entry.is_file() and entry.name.lower().endswith(".png")):
                        continue
                    key = norm_path(entry.path).lower()
                    T = prompt_map.get(key)
                    if not T:
                        # Handle moved files indexed under root folder prior to _Keep/_Trash move
                        alt = norm_path(os.path.join(fpath, entry.name)).lower()
                        T = prompt_map.get(alt)
                    if not T:
                        continue
                    if "1girl" not in T and "1boy" not in T:
                        continue
                    cast = "pair" if "1boy" in T else "solo"
                    out.append({
                        "round": f"folder:{label}",
                        "folder": label,
                        "file": entry.path,
                        "cast": cast,
                        "all": T,
                        "tags": [t for t in T if t not in CAST_TAGS],
                        "verdict": verdict,
                    })
    return out


def compute_ledger_policy(con, suite_dir, folder_records, vocab_set):
    """Match sorted outcomes against `generated_prompt` ledger + historical v3 arms to compute
    arm_stats and bounded recommended `(w_ts, w_keep)`."""
    from v3.lora_produce import load_policy
    pol = load_policy(suite_dir)

    ledger = {}
    for vh, arm in con.execute("SELECT vocab_hash, arm FROM generated_prompt"):
        ledger[vh] = arm

    stats = {"exploit": {"n": 0, "k": 0}, "explore_ts": {"n": 0, "k": 0}, "explore_novel": {"n": 0, "k": 0}}
    seen_ids = set()

    for rnd, arm, cast, text, v in sorted_renders(v3_rounds(con)):
        T = clean_raw_prompt(text)
        vh = vocab_hash_of(cast, T, vocab_set)
        mapped = None
        if vh in ledger:
            mapped = ledger[vh]
        elif arm == "lora_keep":
            mapped = "exploit"
        elif arm == "lora_ts":
            mapped = "explore_ts"
        if mapped in stats:
            uid = (mapped, vh, rnd)
            if uid not in seen_ids:
                seen_ids.add(uid)
                stats[mapped]["n"] += 1
                if v == "keep":
                    stats[mapped]["k"] += 1

    for r in folder_records:
        vh = vocab_hash_of(r["cast"], r["all"], vocab_set)
        mapped = ledger.get(vh)
        if mapped in stats:
            uid = (mapped, vh, os.path.normpath(r["file"]).lower())
            if uid not in seen_ids:
                seen_ids.add(uid)
                stats[mapped]["n"] += 1
                if r["verdict"] == "keep":
                    stats[mapped]["k"] += 1

    pol["arm_stats"] = stats
    ex_n, ts_n = stats["exploit"]["n"], stats["explore_ts"]["n"]
    ex_cfg = pol["exploit"]
    w_ts = float(ex_cfg.get("w_ts", 0.3))
    novel = float(ex_cfg.get("novel_bonus", 1.4))
    if ex_n >= 30 and ts_n >= 30:
        r_ex = stats["exploit"]["k"] / ex_n
        r_ts = stats["explore_ts"]["k"] / ts_n
        w_ts = max(0.25, min(0.70, round(0.30 + 1.5 * (r_ts - r_ex), 3)))
        novel = max(1.2, min(1.8, round(1.4 + 1.0 * (r_ts - r_ex), 3)))
    ex_cfg["w_ts"] = round(w_ts, 3)
    ex_cfg["w_keep"] = round(1.0 - w_ts, 3)
    ex_cfg["novel_bonus"] = round(novel, 3)
    return pol


def gather(requests, with_near=True, on_disk=True, con=None, folder_records=(), prompt_map=None):
    """Gather positive taste lines (`ts`, `keep`), trash failure lines (`fail`), and Keep>Pass DPO pairs."""
    from multicast import library
    from v3.r10_round import Near

    con = con or connect()

    def inside(folder):
        test = under([folder])
        return (lambda f: test(f) and os.path.exists(f)) if on_disk else test

    s_ts, p_ts = library(only=inside(TAG_SCREENING), requests=requests)
    s_kp, p_kp = library(only=inside(KEEP), requests=requests)
    ts = [("solo", T, None) for T in s_ts] + [("pair", T, None) for T in p_ts]
    keep = [("solo", T, "folder") for T in s_kp] + [("pair", T, "folder") for T in p_kp]
    seen_ts = {(c, tuple(T)) for c, T, _ in ts}
    seen_keep = {tuple(T) for _, T, _ in keep}

    if prompt_map:
        for base_dir, kind in ((TAG_SCREENING, "ts"), (KEEP, "keep")):
            prefix = norm_path(base_dir).lower().rstrip("/") + "/"
            for p_lower, T in prompt_map.items():
                if not p_lower.startswith(prefix):
                    continue
                if on_disk and not os.path.exists(p_lower):
                    continue
                if "1girl" not in T and "1boy" not in T:
                    continue
                cast = "pair" if "1boy" in T else "solo"
                if kind == "ts":
                    if (cast, tuple(T)) not in seen_ts:
                        seen_ts.add((cast, tuple(T)))
                        ts.append((cast, T, None))
                else:
                    if tuple(T) not in seen_keep:
                        seen_keep.add(tuple(T))
                        keep.append((cast, T, "folder"))

    near = None if with_near else Near([(c, T) for c, T, _ in ts + keep])
    n_near = collections.Counter()

    # Keep / Trash / Pass from v3 rounds
    by_slot = collections.defaultdict(list)
    fail_rows = []
    pass_rows = []
    rounds = v3_rounds(con)
    if rounds:
        for pl, in con.execute(
            "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') IN (%s)"
            % ",".join("?" * len(rounds)),
            rounds,
        ):
            p = json.loads(pl)
            if p.get("dup_of") or p.get("arm") == "dup":
                continue
            v = where(os.path.join(p["folder"], p["name"] + ".png"))
            if not v:
                continue
            T = [t.replace("_", " ").strip() for t in tags_of(p["text"]) if t.strip()]
            cast = p.get("cast", "pair" if "1boy" in T else "solo")
            if v == "keep":
                if tuple(T) not in seen_keep:
                    if near and near(cast, frozenset(T)) >= NEAR:
                        n_near[p["round"]] += 1
                    else:
                        seen_keep.add(tuple(T))
                        keep.append((cast, T, p["round"]))
            elif v == "trash":
                fail_rows.append((cast, T, None, f"v3_trash:{p['round']}"))
            elif v == "pass":
                pass_rows.append((cast, T, p["round"]))
            if "slot" in p:
                by_slot[(p["round"], p["slot"], cast)].append((v, T))

    for (_, _, cast), items in by_slot.items():
        keeps = [set(T) for v, T in items if v == "keep"]
        if not keeps:
            continue
        union_keep = set().union(*keeps)
        for v, T in items:
            if v in ("trash", "pass"):
                culprits = [t for t in T if t not in union_keep and t not in CAST_TAGS]
                if len(culprits) >= 2:
                    fail_rows.append((cast, T, culprits, f"slot_{v}"))

    # Add checked sorted folders
    for r in folder_records:
        cast, T, v, lbl = r["cast"], r["all"], r["verdict"], r["round"]
        if v == "keep":
            if tuple(T) not in seen_keep:
                seen_keep.add(tuple(T))
                keep.append((cast, T, lbl))
        elif v == "trash":
            fail_rows.append((cast, T, None, lbl))
        elif v == "pass":
            pass_rows.append((cast, T, lbl))

    return ts, keep, fail_rows, pass_rows, n_near


def build(data, requests, with_near, splits, on_disk=True, con=None, folder_records=(), prompt_map=None):
    """Build updated corpus lines for selected `splits` (ts, keep, fail), keeping Danbooru base lines intact."""
    from treegen import Facets
    fac = Facets(data["vocab"][len(SPECIAL) + len(GIVEN):])
    refine_facets(fac)
    ts, keep, fail_rows, pass_rows, n_near = gather(
        requests, with_near, on_disk, con=con, folder_records=folder_records, prompt_map=prompt_map
    )

    redo = set(splits) | ({"keep_hold_r78"} if "keep" in splits else set())
    if "fail" in splits:
        # Preserve week1 baseline fails from original suite, replace all v3/folder fail rows dynamically
        lines = [
            L for L in data["corpus"]
            if L["split"] not in redo or (L["split"] == "fail" and str(L.get("origin", "")).startswith("w1_"))
        ]
    else:
        lines = [L for L in data["corpus"] if L["split"] not in redo]

    lost = collections.Counter()
    seen_new_fail = {(L["cast"], tuple(L["tags"])) for L in lines if L["split"] == "fail"}

    for split, src in (("ts", ts), ("keep", keep)):
        if split not in splits:
            continue
        for cast, T, origin in src:
            L = suite_line(fac, cast, T, split, origin=origin)
            if L:
                lines.append(L)
            else:
                lost[split] += 1

    if "fail" in splits:
        for cast, T, culprits, origin in fail_rows:
            L = suite_line(fac, cast, T, "fail", origin=origin, culprits=culprits)
            if L:
                sig = (cast, tuple(L["tags"]))
                if sig not in seen_new_fail or L.get("culprits"):
                    seen_new_fail.add(sig)
                    lines.append(L)
            else:
                lost["fail"] += 1

    # Build DPO Keep > Pass pairs matched within same (cast, rating)
    pass_lines_by_bucket = collections.defaultdict(list)
    for cast, T, origin in pass_rows:
        L = suite_line(fac, cast, T, "pass", origin=origin)
        if L:
            pass_lines_by_bucket[(L["cast"], L["rating"])].append(L)

    keep_lines_by_bucket = collections.defaultdict(list)
    for L in lines:
        if L["split"] == "keep":
            keep_lines_by_bucket[(L["cast"], L["rating"])].append(L)

    rng_dpo = random.Random(20261129)
    dpo_pairs = []
    for key, klist in sorted(keep_lines_by_bucket.items()):
        plist = pass_lines_by_bucket.get(key)
        if not plist:
            continue
        kcopy = list(klist)
        pcopy = list(plist)
        rng_dpo.shuffle(kcopy)
        rng_dpo.shuffle(pcopy)
        cap = min(2000, max(len(kcopy), len(pcopy)))
        for idx in range(cap):
            kw = kcopy[idx % len(kcopy)]
            pl = pcopy[idx % len(pcopy)]
            if tuple(kw["tags"]) != tuple(pl["tags"]):
                dpo_pairs.append((kw, pl))
    if len(dpo_pairs) > 4000:
        rng_dpo.shuffle(dpo_pairs)
        dpo_pairs = dpo_pairs[:4000]

    return lines, lost, n_near, dpo_pairs


def report(old, new, lost, n_near, dpo_pairs=()):
    def count(corpus):
        return collections.Counter(L["split"] for L in corpus)
    o, n = count(old), count(new)
    summary = {"splits": {}, "new_lines": {}, "lost": dict(lost), "dpo_pairs": len(dpo_pairs)}
    print(f"{'split':14s} {'in use':>7s} {'now':>7s}")
    for sp in sorted(set(o) | set(n)):
        print(f"{sp:14s} {o[sp]:7d} {n[sp]:7d}")
        summary["splits"][sp] = {"in_use": o[sp], "now": n[sp]}
    had = {(L["split"], tuple(L["tags"])) for L in old}
    for sp in ("ts", "keep", "fail"):
        new_lines = sum((sp, tuple(L["tags"])) not in had for L in new if L["split"] == sp)
        summary["new_lines"][sp] = new_lines
        print(f"  {sp}: {new_lines} lines not in the suite in use; {lost[sp]} left out (fewer than 4 known tags)")
    print(f"  dpo Keep>Pass pairs: {len(dpo_pairs)}")
    if n_near:
        print(f"  kept near-copies left out: {sum(n_near.values())}", dict(n_near.most_common()))
    return summary


def signature(corpus):
    return hashlib.sha1(json.dumps([(L["split"], L["tags"]) for L in corpus], ensure_ascii=False).encode()).hexdigest()


def list_snapshots(suite_dir=SUITE_DIR):
    snaps = []
    if not os.path.isdir(suite_dir):
        return snaps
    with os.scandir(suite_dir) as it:
        for e in it:
            if not (e.is_dir() and e.name.startswith("prev_")):
                continue
            b = os.path.join(e.path, "best.pt")
            c = os.path.join(e.path, "corpus.json")
            if os.path.exists(b) and os.path.exists(c):
                snaps.append({
                    "name": e.name,
                    "created_at": os.path.getmtime(e.path),
                    "has_critic": os.path.exists(os.path.join(e.path, "failure_ml.pt")),
                    "has_reranker": os.path.exists(os.path.join(e.path, "qwen_reranker.pt")),
                })
    snaps.sort(key=lambda s: s["created_at"], reverse=True)
    return snaps


def _simulate_eval(suite_dir, critic_path, device="cpu", sim_n=100, seed=20261129, reranker_path=None):
    """Run deterministic `sim_n` prompt draws and measure diversity, near-copy rate, and mean predicted trash."""
    import torch
    from v3.lora_produce import MultiLoRAArmProducer, load_policy
    from v3.r10_round import CAST_TAGS
    pol = load_policy(suite_dir)
    ex = pol["exploit"]
    use_q = "on" if (reranker_path and os.path.exists(reranker_path) and device == "cuda") else "off"
    prod = MultiLoRAArmProducer(
        random.Random(seed),
        w_ts=ex["w_ts"],
        w_keep=ex["w_keep"],
        w_fail=ex["w_fail"],
        w_ml_step=ex["w_ml_step"],
        use_ml_selector=True,
        novel_bonus=ex["novel_bonus"],
        device=device,
        suite_dir=suite_dir,
        critic_path=critic_path,
        policy=pol,
        reranker_path=reranker_path,
        use_qwen_reranker=use_q,
    )
    rng = random.Random(seed)
    all_tags = []
    distinct = set()
    near_copies = 0
    pred_trash = []
    try:
        for k in range(sim_n):
            cast = "solo" if k < sim_n // 2 else "pair"
            prod.rng = random.Random(rng.getrandbits(64))
            T = prod.one(cast, n_cand=4, explore=0.15, anti_near=True)
            sc_tags = [t for t in T if t not in CAST_TAGS]
            all_tags.extend(sc_tags)
            distinct.update(sc_tags)
            if prod.near(cast, frozenset(sc_tags)) >= NEAR:
                near_copies += 1
            pred_trash.append(prod.critic.score(T)["trash"])
    finally:
        prod.close()
        del prod
        if torch.cuda.is_available():
            torch.cuda.empty_cache()
    return {
        "unique_tag_ratio": round(len(distinct) / max(len(all_tags), 1), 4),
        "near_copy_rate": round(near_copies / max(sim_n, 1), 4),
        "mean_pred_trash": round(sum(pred_trash) / max(len(pred_trash), 1), 4),
    }


def verify_staged(current_dir, staged_dir, current_critic_path, staged_critic_path, train_metrics,
                  device="cpu", sim_n=100, seed=20261129, current_reranker_path=None, staged_reranker_path=None):
    """Offline safety gate comparing currently active suite vs staged suite."""
    base_sim = _simulate_eval(
        current_dir, current_critic_path, device=device, sim_n=sim_n, seed=seed, reranker_path=current_reranker_path
    )
    new_sim = _simulate_eval(
        staged_dir, staged_critic_path, device=device, sim_n=sim_n, seed=seed, reranker_path=staged_reranker_path
    )

    reasons = []
    km = train_metrics.get("keep_nll") or {}
    if km.get("old") is not None and km.get("new") is not None:
        if km["new"] > km["old"] + 0.05:
            reasons.append(f"keep_val_nll degraded ({km['old']:.3f} -> {km['new']:.3f})")

    dpo = train_metrics.get("dpo") or {}
    if not dpo.get("skipped") and dpo.get("pref_acc") is not None:
        if dpo["pref_acc"] < 0.52:
            reasons.append(f"dpo_pref_acc below threshold ({dpo['pref_acc']:.3f} < 0.52)")

    cm = train_metrics.get("critic") or {}
    if cm.get("old_trash_auc") is not None and cm.get("new_trash_auc") is not None:
        if cm["new_trash_auc"] < cm["old_trash_auc"] - 0.015:
            reasons.append(f"critic_trash_auc dropped ({cm['old_trash_auc']:.3f} -> {cm['new_trash_auc']:.3f})")
    if cm.get("old_keep_auc") is not None and cm.get("new_keep_auc") is not None:
        if cm["new_keep_auc"] < cm["old_keep_auc"] - 0.015:
            reasons.append(f"critic_keep_auc dropped ({cm['old_keep_auc']:.3f} -> {cm['new_keep_auc']:.3f})")

    qm = train_metrics.get("qwen_reranker") or {}
    if qm.get("old_keep_auc") is not None and qm.get("new_keep_auc") is not None:
        if qm["new_keep_auc"] < qm["old_keep_auc"] - 0.015:
            reasons.append(f"qwen_keep_auc dropped ({qm['old_keep_auc']:.3f} -> {qm['new_keep_auc']:.3f})")

    if new_sim["unique_tag_ratio"] < 0.85 * base_sim["unique_tag_ratio"]:
        reasons.append(
            f"diversity dropped ({base_sim['unique_tag_ratio']:.3f} -> {new_sim['unique_tag_ratio']:.3f})"
        )
    if new_sim["near_copy_rate"] > max(0.15, base_sim["near_copy_rate"] + 0.03):
        reasons.append(
            f"near_copy_rate too high ({base_sim['near_copy_rate']:.3f} -> {new_sim['near_copy_rate']:.3f})"
        )
    if new_sim["mean_pred_trash"] > base_sim["mean_pred_trash"] + 0.015:
        reasons.append(
            f"mean_pred_trash rose ({base_sim['mean_pred_trash']:.4f} -> {new_sim['mean_pred_trash']:.4f})"
        )

    return len(reasons) == 0, reasons, {"base_sim": base_sim, "staged_sim": new_sim}


def rollback_snapshot(snapshot_name, suite_dir=SUITE_DIR, critic_path=None, reranker_path=None, con=None):
    """Restore a `prev_*` snapshot atomically into active production (`suite_dir`, `critic_path`, `reranker_path`)."""
    default_critic, default_reranker = _default_kb_paths()
    critic_path = critic_path or default_critic
    reranker_path = reranker_path or default_reranker
    if not snapshot_name or os.path.basename(snapshot_name) != snapshot_name or not snapshot_name.startswith("prev_"):
        raise ValueError(f"invalid snapshot name: {snapshot_name}")
    snap_dir = os.path.join(suite_dir, snapshot_name)
    if not (os.path.isdir(snap_dir) and os.path.exists(os.path.join(snap_dir, "best.pt"))
            and os.path.exists(os.path.join(snap_dir, "corpus.json"))):
        raise FileNotFoundError(f"snapshot incomplete or not found: {snap_dir}")

    backup_name, backup_dir = _make_unique_subdir(suite_dir, "prev_before_rollback")
    for fname in SUITE_MANAGED:
        src = os.path.join(suite_dir, fname)
        if os.path.exists(src):
            shutil.copy2(src, backup_dir)
    if os.path.exists(critic_path):
        shutil.copy2(critic_path, os.path.join(backup_dir, "failure_ml.pt"))
    if os.path.exists(reranker_path):
        shutil.copy2(reranker_path, os.path.join(backup_dir, "qwen_reranker.pt"))

    managed_targets = [(os.path.join(snap_dir, f), os.path.join(suite_dir, f), os.path.join(backup_dir, f))
                       for f in SUITE_MANAGED]
    managed_targets.extend([
        (os.path.join(snap_dir, "failure_ml.pt"), critic_path, os.path.join(backup_dir, "failure_ml.pt")),
        (os.path.join(snap_dir, "qwen_reranker.pt"), reranker_path, os.path.join(backup_dir, "qwen_reranker.pt")),
    ])

    tmp_files = []
    try:
        for snap_src, dst_path, _ in managed_targets:
            if os.path.exists(snap_src):
                os.makedirs(os.path.dirname(os.path.abspath(dst_path)), exist_ok=True)
                tmp_path = dst_path + ".tmp"
                tmp_files.append(tmp_path)
                shutil.copy2(snap_src, tmp_path)
                os.replace(tmp_path, dst_path)
            elif os.path.exists(dst_path):
                os.remove(dst_path)
    except Exception:
        for _, dst_path, bkp_src in managed_targets:
            try:
                if os.path.exists(bkp_src):
                    os.makedirs(os.path.dirname(os.path.abspath(dst_path)), exist_ok=True)
                    tmp_path = dst_path + ".tmp"
                    tmp_files.append(tmp_path)
                    shutil.copy2(bkp_src, tmp_path)
                    os.replace(tmp_path, dst_path)
                elif os.path.exists(dst_path):
                    os.remove(dst_path)
            except Exception as exc:
                print(f"! rollback restore error for {dst_path}: {exc}", file=sys.stderr, flush=True)
        raise
    finally:
        for tp in tmp_files:
            if os.path.exists(tp):
                try:
                    os.remove(tp)
                except OSError:
                    pass

    if con is not None:
        rid = sha1("rollback", snapshot_name, time.time())
        with batch(con):
            con.execute(
                "INSERT INTO retrain_history(id, created_at, status, metrics_json, snapshot_dir) VALUES (?, ?, ?, ?, ?)",
                (rid, time.time(), "rollback", json.dumps({"restored": snapshot_name, "backup": backup_name}), backup_name),
            )
    return {"status": "rolled_back", "restored": snapshot_name, "backup": backup_name}


def folders_data(con=None):
    from v3.lora_produce import load_policy
    close_con = con is None
    con = con or connect()
    try:
        folders = discover_folders(con)
        snaps = list_snapshots(SUITE_DIR)
        policy = load_policy(SUITE_DIR)
        active_meta = {}
        best_path = os.path.join(SUITE_DIR, "best.pt")
        if os.path.exists(best_path):
            import torch
            try:
                st = torch.load(best_path, map_location="cpu", weights_only=False)
                active_meta = st.get("retrained") or {
                    "at": datetime.datetime.fromtimestamp(os.path.getmtime(best_path)).strftime("%Y-%m-%d %H:%M")
                }
            except Exception as exc:
                print(f"! folders_data failed to read best.pt metadata: {exc}", file=sys.stderr, flush=True)
        history = []
        for rid, ts, status, mj, sdir in con.execute(
            "SELECT id, created_at, status, metrics_json, snapshot_dir FROM retrain_history ORDER BY created_at DESC LIMIT 8"
        ):
            try:
                m = json.loads(mj)
            except Exception as exc:
                print(f"! folders_data bad history json ({rid}): {exc}", file=sys.stderr, flush=True)
                m = {}
            history.append({"id": rid, "created_at": ts, "status": status, "metrics": m, "snapshot_dir": sdir})
        return {
            "active_model": active_meta,
            "snapshots": snaps,
            "policy": policy,
            "folders": folders,
            "history": history,
        }
    finally:
        if close_con:
            con.close()


def folders_cmd(args):
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        payload = folders_data()
        if use_json:
            proto_out.write(json.dumps(payload, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(f"Active suite: {payload['active_model']}")
            print(f"Folders ({len(payload['folders'])}):")
            for f in payload["folders"][:20]:
                mark = "[x]" if f["done"] else "[ ]"
                print(f"  {mark} {f['label']:24s}  keep={f['n_keep']:4d}  trash={f['n_trash']:4d}  root={f['n_root']:5d}")
            print(f"Snapshots: {[s['name'] for s in payload['snapshots']]}")


def mark_folder(folder, done, con=None):
    target = norm_path(folder)
    if not os.path.isdir(target):
        raise FileNotFoundError(f"folder does not exist: {target}")
    close_con = con is None
    con = con or connect()
    try:
        folders = discover_folders(con)
        match = next((f for f in folders if f["path"].lower() == target.lower()), None)
        canonical = match["path"] if match else target
        n_keep = match["n_keep"] if match else _count_pngs(os.path.join(target, "_Keep"))[0]
        n_trash = match["n_trash"] if match else _count_pngs(os.path.join(target, "_Trash"))[0]
        n_root = match["n_root"] if match else _count_pngs(target)[0]
        with batch(con):
            if done:
                con.execute(
                    "INSERT INTO sorted_folder(path, marked_at, n_keep, n_pass, n_trash) VALUES (?, ?, ?, ?, ?) "
                    "ON CONFLICT(path) DO UPDATE SET marked_at=excluded.marked_at, n_keep=excluded.n_keep, "
                    "n_pass=excluded.n_pass, n_trash=excluded.n_trash",
                    (canonical, time.time(), n_keep, n_root, n_trash),
                )
            else:
                con.execute("DELETE FROM sorted_folder WHERE lower(path) = lower(?)", (canonical,))
        return {"path": canonical, "done": bool(done), "n_keep": n_keep, "n_trash": n_trash, "n_root": n_root}
    finally:
        if close_con:
            con.close()


def mark_cmd(args):
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        try:
            res = mark_folder(args.folder, bool(args.done))
        except FileNotFoundError as exc:
            sys.exit(str(exc))
        if use_json:
            proto_out.write(json.dumps(res, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(f"{res['path']}: done={res['done']} (keep={res['n_keep']}, trash={res['n_trash']}, root={res['n_root']})")


def scan_data(export=False, no_near_copies=False, con=None):
    close_con = con is None
    con = con or connect()
    try:
        with open(os.path.join(SUITE_DIR, "corpus.json"), encoding="utf-8") as f:
            data = json.load(f)
        requests = export_library() if export else latest_export()
        folders = discover_folders(con)
        pmap = read_comfyview_prompts(requests=requests)
        folder_records = _scan_folder_verdicts(con, folders, pmap)
        lines, lost, n_near, dpo_pairs = build(
            data, requests, not no_near_copies, list(TASKS), con=con, folder_records=folder_records, prompt_map=pmap
        )
        pol = compute_ledger_policy(con, SUITE_DIR, folder_records, set(data["vocab"]))
        summary = report(data["corpus"], lines, lost, n_near, dpo_pairs=dpo_pairs)
        summary["checked_folders"] = sum(1 for f in folders if f["done"])
        summary["folder_records"] = len(folder_records)
        summary["policy"] = pol
        return summary
    finally:
        if close_con:
            con.close()


def scan(args):
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        summary = scan_data(export=bool(args.export), no_near_copies=bool(args.no_near_copies))
        if use_json:
            proto_out.write(json.dumps(summary, ensure_ascii=False) + "\n")
            proto_out.flush()


def train_run(device="auto", export=False, no_near_copies=False, fresh=False, only=None, skip_dpo=False,
              force=False, json_progress=False, progress_cb=None, con=None):
    import torch
    from v3.failure_ml import fit_critic_staged
    from v3.qwen_reranker import QWEN_TOKENIZER, QWEN_WEIGHTS, fit_qwen_reranker_staged
    CRITIC_PATH, RERANKER_PATH = _default_kb_paths()

    jp = bool(json_progress)
    dev, comfy_st, cuda_fallback_reason = _resolve_device_with_fallback(device)
    device_label = CUDA_FALLBACK_DEVICE_LABEL if cuda_fallback_reason else dev
    close_con = con is None
    con = con or connect()
    try:
        if cuda_fallback_reason:
            emit_progress(0, f"DEVICE {device_label}", jp, progress_cb)
        emit_progress(5, f"Scanning folders & building corpus (device={device_label})", jp, progress_cb)
        os.makedirs(NEXT, exist_ok=True)
        with open(os.path.join(SUITE_DIR, "corpus.json"), encoding="utf-8") as f:
            data = json.load(f)
        names = [only] if only else list(TASKS)

        requests = export_library() if export else latest_export()
        folders = discover_folders(con)
        pmap = read_comfyview_prompts(requests=requests)
        folder_records = _scan_folder_verdicts(con, folders, pmap)

        staged = os.path.join(NEXT, "corpus.json")
        if os.path.exists(staged) and not fresh:
            with open(staged, encoding="utf-8") as f:
                nxt = json.load(f)
        else:
            nxt = None
        if nxt and nxt.get("splits") == names and nxt.get("near_copies") == (not no_near_copies) and nxt.get("dpo_pairs") is not None:
            print(f"going on with the corpus in {NEXT} (built {nxt['built']})", flush=True)
            dpo_pairs = nxt["dpo_pairs"]
        else:
            lines, lost, n_near, dpo_pairs = build(
                data, requests, not no_near_copies, names, con=con, folder_records=folder_records, prompt_map=pmap
            )
            report(data["corpus"], lines, lost, n_near, dpo_pairs=dpo_pairs)
            nxt = dict(
                data,
                corpus=lines,
                split_counts=dict(collections.Counter(L["split"] for L in lines)),
                built=f"{datetime.datetime.now():%Y-%m-%d %H:%M}",
                requests=requests,
                sig=signature(lines),
                splits=names,
                near_copies=not no_near_copies,
                dpo_pairs=dpo_pairs,
            )
            for f in glob.glob(os.path.join(NEXT, "stage_lora_*.pt")) + glob.glob(os.path.join(NEXT, "lora_*.pt")):
                try:
                    os.remove(f)
                except FileNotFoundError:
                    pass
            tmp = staged + ".tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(nxt, f, ensure_ascii=False)
            os.replace(tmp, staged)

        corpus = nxt["corpus"]
        ix = {t: i for i, t in enumerate(nxt["vocab"])}
        pad = ix["<pad>"]
        net = MultiLoRAGPT(len(nxt["vocab"]), nxt["comp_meta"]).to(dev)
        net.load_state_dict(torch.load(os.path.join(SUITE_DIR, "best.pt"), map_location=dev, weights_only=False)["model"])

        by = collections.defaultdict(list)
        for i, L in enumerate(corpus):
            by[L["split"]].append(i)
        split = {}
        for name in TASKS:
            idx = by[name][:]
            random.Random(f"val-{name}").shuffle(idx)
            cut = int(0.05 * len(idx))
            split[name] = idx[cut:], idx[:cut]
        had = {(L["split"], tuple(L["tags"])) for L in data["corpus"]}

        def val_of(items):
            if not items:
                return None
            with torch.no_grad():
                return sum(float(loss_of(net, x, no, pad)) * len(x) for x, no in make_batches(items, pad, dev, 128)) / len(items)

        metrics = {"device": device_label, "comfy": comfy_st, "checked_folders": sum(1 for f in folders if f["done"])}
        pct_map = {"ts": 15, "keep": 35, "fail": 65}

        for name in names:
            emit_progress(pct_map[name], f"Training LoRA_{name}", jp, progress_cb)
            tr, va = split[name]
            out = os.path.join(NEXT, f"stage_lora_{name}.pt")
            w_cfg, max_ep, lr, is_fail = TASKS[name]
            fresh_enc = [encode(corpus[i], ix, random.Random(i), 0.0, "r8") for i in va
                         if (name, tuple(corpus[i]["tags"])) not in had]
            net.set_lora_weights(**w_cfg)
            net.eval()
            old_val = val_of(fresh_enc) if fresh_enc else None

            if os.path.exists(out):
                st = torch.load(out, map_location=dev, weights_only=False)
                if st.get("sig") == nxt["sig"]:
                    net.loras[name].load_state_dict(st["lora"])
                    if name == "keep":
                        metrics["keep_nll"] = {"old": st.get("old_val"), "new": st.get("new_val", st.get("val"))}
                    continue

            print(f"\n=== LoRA_{name}: {len(tr)} train, {len(va)} val ({len(fresh_enc)} new since suite in use) ===", flush=True)
            torch.manual_seed(901)
            net.loras[name] = LoRAAdapter(len(nxt["vocab"]), net.dim, net.n_layers).to(dev)
            sd, val = train_lora(net, name, corpus, tr, va, ix, pad, dev, random.Random(f"train-{name}"), w_cfg, is_fail,
                                 max_ep, lr)
            net.loras[name].load_state_dict(sd)
            net.eval()
            new_fresh = val_of(fresh_enc) if fresh_enc else val
            if name == "keep":
                metrics["keep_nll"] = {
                    "old": round(old_val, 4) if old_val is not None else None,
                    "new": round(new_fresh, 4) if new_fresh is not None else None,
                }
            note = f"val {val:.3f}"
            if fresh_enc and old_val is not None:
                note += f"; on the {len(fresh_enc)} new held-out lines {new_fresh:.3f}, the adapter in use {old_val:.3f}"
            save_atomic({"lora": sd, "val": val, "old_val": old_val, "new_val": new_fresh, "note": note, "sig": nxt["sig"]}, out)
            print(f"LoRA_{name}: {note}", flush=True)

        # DPO refinement on Keep > Pass pairs
        if "keep" in names and not skip_dpo:
            emit_progress(50, f"Refining LoRA_keep with Keep > Pass DPO ({len(dpo_pairs)} pairs)", jp, progress_cb)
            dpo_sd, dpo_m = train_lora_dpo(net, dpo_pairs, ix, pad, dev, random.Random("dpo-keep"))
            net.loras["keep"].load_state_dict(dpo_sd)
            metrics["dpo"] = dpo_m
        else:
            metrics["dpo"] = {"skipped": True}

        # Stage candidate suite + updated policy in NEXT before freeing LM from GPU
        pol = compute_ledger_policy(con, SUITE_DIR, folder_records, set(nxt["vocab"]))
        metrics["policy"] = pol["exploit"]
        with open(os.path.join(NEXT, "policy.json"), "w", encoding="utf-8") as f:
            json.dump(pol, f, ensure_ascii=False, indent=1)

        keep_keys = {k: v for k, v in nxt.items()
                     if k not in ("built", "requests", "sig", "splits", "near_copies", "dpo_pairs")}
        corpus_tmp = os.path.join(NEXT, "corpus_prod.json.tmp")
        with open(corpus_tmp, "w", encoding="utf-8") as f:
            json.dump(keep_keys, f, ensure_ascii=False)
        os.replace(corpus_tmp, os.path.join(NEXT, "corpus_prod.json"))

        st = torch.load(os.path.join(SUITE_DIR, "best.pt"), map_location="cpu", weights_only=False)
        st["model"] = {k: v.cpu() for k, v in net.state_dict().items()}
        st["retrained"] = {"at": f"{datetime.datetime.now():%Y-%m-%d %H:%M}", "loras": names, "corpus": nxt["built"]}
        save_atomic(st, os.path.join(NEXT, "best.pt"))
        for sp in ("ts", "keep", "fail"):
            torch.save(net.loras[sp].state_dict(), os.path.join(NEXT, f"lora_{sp}.pt"))
        del net
        gc.collect()
        if torch.cuda.is_available():
            torch.cuda.empty_cache()
            torch.cuda.ipc_collect()

        # FailurePreferenceCritic retrain
        emit_progress(75, "Training FailurePreferenceCritic", jp, progress_cb)
        extra_critic_rows = [
            {
                "round": r["round"],
                "slot": None,
                "file": r["file"],
                "cast": r["cast"],
                "tags": r["tags"],
                "all": r["all"],
                "fail": None,
                "trash": int(r["verdict"] == "trash"),
                "keep": int(r["verdict"] == "keep"),
            }
            for r in folder_records
        ]
        staged_critic = os.path.join(NEXT, "failure_ml.pt")
        critic_metrics = fit_critic_staged(staged_critic, extra_rows=extra_critic_rows, current_model_path=CRITIC_PATH, device=dev)
        metrics["critic"] = critic_metrics
        if torch.cuda.is_available():
            torch.cuda.empty_cache()

        # Qwen3 2-Stage Reranker retrain (only when Qwen3 encoder files exist locally)
        staged_reranker = os.path.join(NEXT, "qwen_reranker.pt")
        has_qwen_files = os.path.exists(QWEN_WEIGHTS) and os.path.isdir(QWEN_TOKENIZER)
        if dev == "cuda" and has_qwen_files:
            emit_progress(82, "Training Qwen3 2-stage reranker", jp, progress_cb)
            q_metrics = fit_qwen_reranker_staged(
                staged_reranker, extra_rows=extra_critic_rows, current_path=RERANKER_PATH, device=dev
            )
            metrics["qwen_reranker"] = q_metrics
            print(f"Qwen3 reranker: Keep AUC {q_metrics.get('old_keep_auc')} -> {q_metrics.get('new_keep_auc')} "
                  f"(new_encoded={q_metrics.get('new_encoded')})", flush=True)
        else:
            staged_reranker = None

        # Safety Gate: holdout + 100 simulated prompts
        emit_progress(88, "Running offline safety gate (100 simulated prompts)", jp, progress_cb)
        net_cpu_dev = "cuda" if dev == "cuda" else "cpu"
        passed, reasons, sim_metrics = verify_staged(
            SUITE_DIR,
            NEXT,
            CRITIC_PATH,
            staged_critic,
            metrics,
            device=net_cpu_dev,
            sim_n=100,
            current_reranker_path=RERANKER_PATH if os.path.exists(RERANKER_PATH) else None,
            staged_reranker_path=staged_reranker,
        )
        metrics["gate"] = sim_metrics

        if passed or force:
            snap_name, prev = _make_unique_subdir(SUITE_DIR, "prev")
            for f in SUITE_MANAGED:
                src = os.path.join(SUITE_DIR, f)
                if os.path.exists(src):
                    shutil.copy2(src, prev)
            if os.path.exists(CRITIC_PATH):
                shutil.copy2(CRITIC_PATH, os.path.join(prev, "failure_ml.pt"))
            if os.path.exists(RERANKER_PATH):
                shutil.copy2(RERANKER_PATH, os.path.join(prev, "qwen_reranker.pt"))

            for dst_name, src_name in (
                ("corpus.json", "corpus_prod.json"),
                ("best.pt", "best.pt"),
                ("lora_ts.pt", "lora_ts.pt"),
                ("lora_keep.pt", "lora_keep.pt"),
                ("lora_fail.pt", "lora_fail.pt"),
                ("policy.json", "policy.json"),
            ):
                src = os.path.join(NEXT, src_name)
                if os.path.exists(src):
                    tmp = os.path.join(SUITE_DIR, dst_name + ".tmp")
                    shutil.copy2(src, tmp)
                    os.replace(tmp, os.path.join(SUITE_DIR, dst_name))

            os.makedirs(os.path.dirname(os.path.abspath(CRITIC_PATH)), exist_ok=True)
            tmp_c = CRITIC_PATH + ".tmp"
            shutil.copy2(staged_critic, tmp_c)
            os.replace(tmp_c, CRITIC_PATH)

            if staged_reranker and os.path.exists(staged_reranker):
                os.makedirs(os.path.dirname(os.path.abspath(RERANKER_PATH)), exist_ok=True)
                tmp_q = RERANKER_PATH + ".tmp"
                shutil.copy2(staged_reranker, tmp_q)
                os.replace(tmp_q, RERANKER_PATH)

            shutil.rmtree(NEXT, ignore_errors=True)
            status = "promoted"
            snap_recorded = snap_name
        else:
            status = "rejected"
            snap_recorded = None

        with batch(con):
            con.execute(
                "INSERT INTO retrain_history(id, created_at, status, metrics_json, snapshot_dir) VALUES (?, ?, ?, ?, ?)",
                (sha1("retrain", time.time()), time.time(), status, json.dumps(metrics, ensure_ascii=False), snap_recorded),
            )

        emit_progress(100, f"Done ({status})", jp, progress_cb)
        res = {"status": status, "reasons": reasons, "snapshot_dir": snap_recorded, "metrics": metrics, "device": device_label}
        if cuda_fallback_reason:
            res["cuda_fallback_reason"] = cuda_fallback_reason
        return res
    finally:
        if close_con:
            con.close()


def train(args):
    jp = getattr(args, "json_progress", False)
    with isolate_stdout_for_json(jp) as proto_out:
        result = train_run(
            device=args.device,
            export=bool(args.export),
            no_near_copies=bool(args.no_near_copies),
            fresh=bool(args.fresh),
            only=args.only,
            skip_dpo=bool(getattr(args, "skip_dpo", False)),
            force=bool(getattr(args, "force", False)),
            json_progress=jp,
        )
        if jp:
            proto_out.write(json.dumps(result, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(f"\nRetrain {result['status']}: {result['reasons'] or 'all gates passed'} (backup={result['snapshot_dir']})", flush=True)


def rollback_cmd(args):
    CRITIC_PATH, RERANKER_PATH = _default_kb_paths()
    use_json = getattr(args, "json", False)
    with isolate_stdout_for_json(use_json) as proto_out:
        with connection() as con:
            res = rollback_snapshot(
                args.snapshot,
                suite_dir=SUITE_DIR,
                critic_path=CRITIC_PATH,
                reranker_path=RERANKER_PATH,
                con=con,
            )
        if use_json:
            proto_out.write(json.dumps(res, ensure_ascii=False) + "\n")
            proto_out.flush()
        else:
            print(res)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)

    pf = sub.add_parser("folders")
    pf.add_argument("--json", action="store_true")

    pm = sub.add_parser("mark")
    pm.add_argument("--folder", required=True)
    mg = pm.add_mutually_exclusive_group(required=True)
    mg.add_argument("--done", action="store_true")
    mg.add_argument("--undone", action="store_true")
    pm.add_argument("--json", action="store_true")

    pr = sub.add_parser("rollback")
    pr.add_argument("--snapshot", required=True)
    pr.add_argument("--json", action="store_true")

    for name in ("scan", "train"):
        p = sub.add_parser(name)
        p.add_argument("--export", action="store_true", help="bring the library export up to date first")
        p.add_argument("--no-near-copies", action="store_true", help="leave kept near-copies out")
        if name == "scan":
            p.add_argument("--json", action="store_true")
        else:
            p.add_argument("--fresh", action="store_true", help="build the corpus again")
            p.add_argument("--only", choices=list(TASKS))
            p.add_argument("--device", default="auto", choices=["auto", "cpu", "cuda"])
            p.add_argument("--skip-dpo", action="store_true")
            p.add_argument("--force", action="store_true", help="promote even if safety gate flags a warning")
            p.add_argument("--json-progress", action="store_true")

    a = ap.parse_args()
    {
        "folders": folders_cmd,
        "mark": mark_cmd,
        "rollback": rollback_cmd,
        "scan": scan,
        "train": train,
    }[a.cmd](a)


if __name__ == "__main__":
    main()
