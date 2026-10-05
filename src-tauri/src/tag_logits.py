"""Every one of the tagger's ~10,000 outputs for a picture, as logits, for a learned judge.

The screening runner keeps only what the tagger is at least 5% sure of. The full output is a linear
image of the tagger's 1,024-number feature vector (one sigmoid per tag over it), so its logits carry
everything the tagger saw — a judge fitted on them is a fitted judge on the image's features, with no
second model and nothing downloaded. Run with ComfyUI's own Python:

    <ComfyUI>/python_embeded/python.exe tag_logits.py --list files.txt --out logits.npz
"""
import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import auto_screen  # noqa: E402

COMFY = r"E:\ComfyUI_windows_portable_nvidia"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--list", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    import numpy as np
    from PIL import Image
    auto_screen.tagger(COMFY)  # lends a CUDA 12 runtime to onnxruntime, as the runner does
    import onnxruntime as ort
    models = os.path.join(COMFY, "ComfyUI", "custom_nodes", "comfyui-wd14-tagger", "models")
    providers = ["CUDAExecutionProvider", "CPUExecutionProvider"]
    session = ort.InferenceSession(os.path.join(models, auto_screen.TAGGER + ".onnx"), providers=providers)
    name_in = session.get_inputs()[0].name
    files = [l.strip() for l in open(args.list, encoding="utf-8") if l.strip()]
    out = np.zeros((len(files), session.get_outputs()[0].shape[-1]), dtype=np.float16)
    ok = np.zeros(len(files), dtype=bool)
    for n, path in enumerate(files):
        try:
            img = Image.open(path).convert("RGBA")
        except OSError:
            continue
        canvas = Image.new("RGBA", img.size, (255, 255, 255, 255))
        canvas.alpha_composite(img)
        img = canvas.convert("RGB")
        side = max(img.size)
        square = Image.new("RGB", (side, side), (255, 255, 255))
        square.paste(img, ((side - img.size[0]) // 2, (side - img.size[1]) // 2))
        arr = np.asarray(square.resize((448, 448), Image.BICUBIC), dtype=np.float32)[:, :, ::-1]
        p = session.run(None, {name_in: np.ascontiguousarray(arr[None, ...])})[0][0].astype(np.float64)
        p = np.clip(p, 1e-6, 1 - 1e-6)
        out[n] = np.log(p / (1 - p)).astype(np.float16)
        ok[n] = True
        if (n + 1) % 200 == 0:
            print(f"{n + 1}/{len(files)}", flush=True)
    np.savez_compressed(args.out, logits=out, ok=ok, files=np.array(files))
    print(f"done {ok.sum()}/{len(files)} on {session.get_providers()[0]}")


if __name__ == "__main__":
    main()
