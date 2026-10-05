"""The tagger on each half of a picture: where on the figure the front and the back are seen.

A twisted body shows the front of the torso in one part of the picture and the back of the hips in
another. The tagger, reading the whole picture, sees both and cannot say they belong to one body
facing two ways. Read half by half — top and bottom, left and right — the two cues land in different
halves when the body twists, and in the same half (or only one of them at all) when it does not.

    <ComfyUI>/python_embeded/python.exe half_tags.py --list files.txt --out halves.jsonl
"""
import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import auto_screen  # noqa: E402

COMFY = r"E:\ComfyUI_windows_portable_nvidia"
CUES = ["cleavage", "collarbone", "navel", "stomach", "midriff", "breasts", "nipples", "looking_at_viewer",
        "ass", "anus", "from_behind", "butt_crack", "ass_focus", "back", "looking_back", "pussy", "thighs",
        "face", "smile", "open_mouth", "blush", "closed_eyes", "feet", "soles", "legs", "hands", "head_out_of_frame",
        "multiple_views", "solo", "1girl"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--list", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    import csv
    import numpy as np
    import onnxruntime as ort
    from PIL import Image
    auto_screen.tagger(COMFY)
    models = os.path.join(COMFY, "ComfyUI", "custom_nodes", "comfyui-wd14-tagger", "models")
    names = [row["name"] for row in csv.DictReader(open(os.path.join(models, auto_screen.TAGGER + ".csv"), encoding="utf-8"))]
    cols = {c: names.index(c) for c in CUES if c in names}
    session = ort.InferenceSession(os.path.join(models, auto_screen.TAGGER + ".onnx"),
                                   providers=["CUDAExecutionProvider", "CPUExecutionProvider"])
    name_in = session.get_inputs()[0].name

    def run(img):
        side = max(img.size)
        square = Image.new("RGB", (side, side), (255, 255, 255))
        square.paste(img, ((side - img.size[0]) // 2, (side - img.size[1]) // 2))
        arr = np.asarray(square.resize((448, 448), Image.BICUBIC), dtype=np.float32)[:, :, ::-1]
        p = session.run(None, {name_in: np.ascontiguousarray(arr[None, ...])})[0][0]
        return {c: round(float(p[i]), 4) for c, i in cols.items()}

    files = [l.strip() for l in open(args.list, encoding="utf-8") if l.strip()]
    with open(args.out, "w", encoding="utf-8") as f:
        for n, path in enumerate(files, 1):
            try:
                img = Image.open(path).convert("RGB")
            except OSError:
                continue
            w, h = img.size
            halves = {"top": img.crop((0, 0, w, h // 2)), "bottom": img.crop((0, h // 2, w, h)),
                      "left": img.crop((0, 0, w // 2, h)), "right": img.crop((w // 2, 0, w, h))}
            f.write(json.dumps({"file": path, **{k: run(v) for k, v in halves.items()}}) + "\n")
            if n % 100 == 0:
                print(f"{n}/{len(files)}", flush=True)


if __name__ == "__main__":
    main()
