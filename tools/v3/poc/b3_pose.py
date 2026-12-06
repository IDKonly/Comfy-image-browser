r"""B3 (review §2.4-3): a pose detector's numbers as picture-judge features. DWPose is not on this machine
(downloading it was not asked for); the OpenPose body model of comfyui_controlnet_aux is, and is used instead.
Per picture: bodies found, parts per body, mean part confidence, bodies with <8 parts, and the girl+boy count
mismatch. Run with ComfyUI's Python, nothing else on the GPU:
    E:\ComfyUI_windows_portable_nvidia\python_embeded\python.exe tools\v3\poc\b3_pose.py
-> %APPDATA%\...\v3\pose_labelled.json"""
import json
import os
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(os.path.dirname(HERE)))
AUX = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\custom_nodes\comfyui_controlnet_aux\src"
sys.path.insert(0, AUX)
from v3.store import DATA, connect  # noqa: E402
from v3.jobs import moved  # noqa: E402

OUT = os.path.join(DATA, "pose_labelled.json")
MODEL = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\custom_nodes\comfyui_controlnet_aux\ckpts\lllyasviel\Annotators\body_pose_model.pth"


def main():
    import torch
    from PIL import Image
    from custom_controlnet_aux.open_pose.body import Body
    body = Body(MODEL)
    if torch.cuda.is_available():
        body.to("cuda")
    con = connect()
    # girl+boy pictures only (the review's case; OpenPose takes ~1 s a picture here)
    rows = con.execute("""SELECT DISTINCT r.id, r.file FROM render r JOIN label l ON l.render_id = r.id
                          JOIN prompt p ON p.id = r.prompt_id
                          WHERE l.source IN ('user:eval', 'user:batch', 'user:feed') AND p.text LIKE '%1boy%'""").fetchall()
    done = json.load(open(OUT)) if os.path.exists(OUT) else {}
    todo = [(rid, moved(con, {"file": f, "render": rid})) for rid, f in rows if rid not in done]
    print(len(todo), "to read", flush=True)
    for i, (rid, f) in enumerate(todo):
        try:
            img = np.asarray(Image.open(f).convert("RGB"))[:, :, ::-1].copy()
            h, w = img.shape[:2]
            s = 768 / max(h, w)
            import cv2
            img = cv2.resize(img, (int(w * s), int(h * s)))
            with torch.no_grad():
                cand, subset = body(img)
        except Exception as e:
            done[rid] = {"error": type(e).__name__}
            continue
        bodies = [row for row in subset if row[-1] >= 4]
        parts = [row[-1] for row in bodies]
        conf = [row[-2] / max(row[-1], 1) for row in bodies]
        done[rid] = {"bodies": len(bodies), "parts": float(np.mean(parts)) if parts else 0.0,
                     "conf": float(np.mean(conf)) if conf else 0.0, "weak": int(sum(p < 8 for p in parts)),
                     "max_parts": float(max(parts)) if parts else 0.0, "min_parts": float(min(parts)) if parts else 0.0}
        if i % 250 == 0:
            json.dump(done, open(OUT, "w"))
            print(f"{i} read", flush=True)
    json.dump(done, open(OUT, "w"))
    print(len(done), "->", OUT)


if __name__ == "__main__":
    main()
