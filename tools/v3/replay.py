r"""A model that keeps what pretraining taught: the model in use (lm) fine-tuned again on the user's folder lines
with a share of pretraining lines (library prompts, Danbooru bridging posts) in every epoch, into lm_replay. Not
swapped in: the exploration arm of round r5 (explore_round.py).

    "E:\GEMINI workspace\eg2-venv\Scripts\python.exe" -m v3.replay [--replay 0.1] [--epochs 40] [--patience 5]
"""
import argparse
import os
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3 import lm  # noqa: E402


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--replay", type=float, default=0.1)
    ap.add_argument("--epochs", type=int, default=40)
    ap.add_argument("--patience", type=int, default=5)
    ap.add_argument("--lr", type=float, default=2e-4)
    ap.add_argument("--device", default="auto")
    ap.add_argument("--out", default=lm.OUT + "_replay")
    a = ap.parse_args()
    src = lm.OUT
    os.makedirs(a.out, exist_ok=True)
    if not os.path.exists(os.path.join(a.out, "corpus.json")):
        shutil.copyfile(os.path.join(src, "corpus.json"), os.path.join(a.out, "corpus.json"))
    lm.OUT = a.out
    a.init, a.given, a.pretrain_epochs = src, 0.3, 0          # as m3 was trained: <given> blocks 30%
    print(f"replay {a.replay:.0%} from {src} into {a.out}", flush=True)
    lm.train(a)
    print("done", flush=True)


if __name__ == "__main__":
    main()
