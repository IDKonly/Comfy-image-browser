"""Retrain the v3 content model on chosen picture folders, and pick up where it stopped if the PC was off.

  1. the current model is kept aside (lm -> lm_<date>) unless the model in place was already built from these
     folders (then this is a resumed run: training continues from its last epoch)
  2. corpus + vocabulary from the folders' prompts (lm.py build --source ...), with --pretrain-requests the rest
     of the library as pretraining lines
  3. training (lm.py train, a checkpoint every epoch; --pretrain-epochs over everything, then the folders alone
     until --patience epochs bring no better held-out loss; --given trains <given> blocks for required tags;
     the GPU only while ComfyUI is idle)
  4. the production generator's long-run mix (produce_state.json) is set aside: it described the old model

    "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.retrain --requests <export.jsonl>
        --source "E:\\ComfyUI_windows_portable_nvidia\\ComfyUI\\output\\_Keep"
        --source "E:\\ComfyUI_windows_portable_nvidia\\ComfyUI\\output\\tag screening" [--epochs 200] [--patience 10]
"""
import argparse
import datetime
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3 import lm  # noqa: E402
from v3.produce import STATE  # noqa: E402


def built_from(folders, pretrain, extra=None, keeps=None):
    path = os.path.join(lm.OUT, "corpus.json")
    if not os.path.exists(path):
        return False
    with open(path, encoding="utf-8") as f:
        src = json.load(f).get("source", {})
    n_keeps = len(json.load(open(keeps, encoding="utf-8"))["lines"]) if keeps else 0
    return (sorted(src.get("folders") or []) == sorted(folders) and src.get("pretrain_requests") == pretrain
            and src.get("extra") == extra and src.get("keeps") == keeps
            and (not keeps or src.get("keeps_lines", 0) <= n_keeps and src.get("keeps_total") == n_keeps))


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--source", action="append", required=True)
    ap.add_argument("--requests", required=True)
    ap.add_argument("--epochs", type=int, default=200)
    ap.add_argument("--lr", type=float, default=5e-4)
    ap.add_argument("--device", choices=["cuda", "cpu", "auto"], default="auto")
    ap.add_argument("--pretrain-requests", help="pretrain on every other prompt of this library export first")
    ap.add_argument("--pretrain-epochs", type=int, default=0)
    ap.add_argument("--given", type=float, default=0.0, help="share of lines trained with a <given> block")
    ap.add_argument("--extra", help="more pretraining lines (danbooru_pool.py select -> danbooru_bridge.json)")
    ap.add_argument("--keeps", help="kept v3 prompts as more of the user's own lines (loop.py retrain)")
    ap.add_argument("--keeps-weight", type=int, default=4,
                    help="oversampling weight for kept v3 prompts during fine-tuning")
    ap.add_argument("--replay", type=float, default=0.0, help="pretraining lines mixed into fine-tuning (share)")
    ap.add_argument("--arch", choices=["r6", "r8"], default="r6", help="architecture: r6 (base) or r8 (Factor M)")
    ap.add_argument("--pairs", help="contrastive preference pairs JSON for r8 DPO margin loss")
    ap.add_argument("--patience", type=int, default=10)
    ap.add_argument("--out", help="target model directory name or path (e.g. lm_r6_argon)")
    ap.add_argument("--staging", action="store_true",
                    help="train beside the model in use (lm_next) and swap it in when training ends")
    a = ap.parse_args()
    live = lm.OUT
    if a.out:
        lm.OUT = a.out if os.path.isabs(a.out) else os.path.join(os.path.dirname(live), a.out)
    elif a.staging:
        lm.OUT = live + "_next"         # the generator keeps the model in use until this one is done
    a.out = lm.OUT
    stamp = f"{datetime.datetime.now():%Y-%m-%d %H:%M}"
    if built_from(a.source, a.pretrain_requests, a.extra, a.keeps):
        print(stamp, "the model in place comes from these folders: training goes on from its checkpoint", flush=True)
    else:
        if os.path.exists(lm.OUT):
            aside = f"{lm.OUT}_{datetime.datetime.now():%Y%m%d_%H%M}"
            os.replace(lm.OUT, aside)
            print(stamp, "previous model kept at", aside, flush=True)
        lm.build(a)
        if a.keeps:
            # which keep list this corpus was built from, so a resumed run is told from a new one
            path = os.path.join(lm.OUT, "corpus.json")
            data = json.load(open(path, encoding="utf-8"))
            data["source"]["keeps_total"] = len(json.load(open(a.keeps, encoding="utf-8"))["lines"])
            json.dump(data, open(path + ".tmp", "w", encoding="utf-8"), ensure_ascii=False)
            os.replace(path + ".tmp", path)
        if lm.OUT == live and not a.staging:
            reset_mix()
    lm.train(a)
    if a.staging and lm.OUT != live:
        swap(live)
    print(f"{datetime.datetime.now():%Y-%m-%d %H:%M} done", flush=True)


def reset_mix():
    if os.path.exists(STATE):
        os.replace(STATE, STATE + f".{datetime.datetime.now():%Y%m%d_%H%M}")
        print("the production generator's mix starts afresh (old counts kept aside)", flush=True)


def others():
    """Other trainings writing into the model in use (a retrain without --staging)."""
    import subprocess
    out = subprocess.run(["powershell", "-NoProfile", "-Command",
                          "Get-CimInstance Win32_Process -Filter \"Name like 'python%'\" | "
                          "ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }"],
                         capture_output=True, text=True).stdout
    me = os.getpid()
    return [l for l in out.splitlines() if "\t" in l and int(l.split("\t")[0]) != me
            and ("v3.retrain" in l or "v3.lm train" in l) and "--staging" not in l and "--out" not in l]


def swap(live):
    """The trained model takes the place of the one in use, once nothing else trains into that one."""
    import time
    while others():
        print(f"{datetime.datetime.now():%H:%M} another training still writes the model in use: waiting", flush=True)
        time.sleep(600)
    if os.path.exists(live):
        aside = f"{live}_{datetime.datetime.now():%Y%m%d_%H%M}"
        os.replace(live, aside)
        print("model in use kept at", aside, flush=True)
    os.replace(lm.OUT, live)
    reset_mix()
    print("the new model is in use", flush=True)


if __name__ == "__main__":
    main()
