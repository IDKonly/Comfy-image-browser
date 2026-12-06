"""The WD EVA02-Large v3 tagger, read in batches on the GPU (ComfyUI's Python has onnxruntime with CUDA), the
same preparation as the loop's judge (auto_screen.tagger): white behind transparency, padded square, 448,
BGR. Returns every tag at FLOOR and over."""
import csv
import os
import sys

import numpy as np

COMFY_DIR = os.environ.get("COMFYVIEW_COMFY_DIR") or r"E:\ComfyUI_windows_portable_nvidia"
MODELS = (
    os.environ.get("COMFYVIEW_TAGGER_MODELS")
    or os.path.join(COMFY_DIR, "ComfyUI", "custom_nodes", "comfyui-wd14-tagger", "models")
)
NAME = "wd-eva02-large-tagger-v3"
FLOOR = 0.05
SIDE = 448


def lend_cuda12():
    """onnxruntime-gpu wants CUDA 12 and cuDNN 9; ComfyUI's torch ships CUDA 13. A torch on this machine built
    against 12 carries the libraries, and is lent to onnxruntime (as auto_screen.tagger does)."""
    import glob
    comfy = COMFY_DIR
    places = glob.glob(os.path.join(comfy, "ComfyUI", "custom_nodes", "*", "**", "torch", "lib"), recursive=True)
    places += glob.glob(os.path.join(os.environ.get("LOCALAPPDATA", ""), "Programs", "Python", "Python3*", "Lib",
                                     "site-packages", "torch", "lib"))
    for place in places:
        if os.path.exists(os.path.join(place, "cublasLt64_12.dll")) and os.path.exists(os.path.join(place, "cudnn64_9.dll")):
            os.add_dll_directory(place)
            os.environ["PATH"] = place + os.pathsep + os.environ.get("PATH", "")
            return place
    return None


class Tagger:
    def __init__(self):
        lend_cuda12()
        import onnxruntime as ort
        with open(os.path.join(MODELS, NAME + ".csv"), encoding="utf-8") as f:
            self.names = [row["name"] for row in csv.DictReader(f)]
        providers = [p for p in ("CUDAExecutionProvider", "CPUExecutionProvider") if p in ort.get_available_providers()]
        self.session = ort.InferenceSession(os.path.join(MODELS, NAME + ".onnx"), providers=providers)
        self.device = "GPU" if self.session.get_providers()[0] == "CUDAExecutionProvider" else "CPU"
        self.input = self.session.get_inputs()[0].name

    @staticmethod
    def prepare(path):
        from PIL import Image
        with Image.open(path) as im:
            img = im.convert("RGBA")
        canvas = Image.new("RGBA", img.size, (255, 255, 255, 255))
        canvas.alpha_composite(img)
        img = canvas.convert("RGB")
        side = max(img.size)
        square = Image.new("RGB", (side, side), (255, 255, 255))
        square.paste(img, ((side - img.size[0]) // 2, (side - img.size[1]) // 2))
        return np.asarray(square.resize((SIDE, SIDE), Image.BICUBIC), dtype=np.float32)[:, :, ::-1]

    def read(self, paths):
        arrs, ok = [], []
        for p in paths:
            try:
                arrs.append(self.prepare(p))
                ok.append(True)
            except Exception as exc:
                print(f"! tagger.read unreadable image {p}: {exc}", file=sys.stderr, flush=True)
                ok.append(False)
        out = [None] * len(paths)
        if arrs:
            probs = self.session.run(None, {self.input: np.ascontiguousarray(np.stack(arrs))})[0]
            k = 0
            for i, good in enumerate(ok):
                if good:
                    row = probs[k]
                    k += 1
                    out[i] = {self.names[j]: round(float(row[j]), 3) for j in np.nonzero(row >= FLOOR)[0]}
        return out
