"""Geometry of the figures in a picture, measured — no judge, no reasons, only numbers.

The tagger can say whether there is one girl; it cannot say whether her body holds together (its
whole vocabulary, fitted to the user's sorting, reached AUC 0.60–0.66 on deformities). This reads the
body itself with the two estimators ComfyUI's controlnet_aux ships:

- OpenPose: 18 body keypoints per detected person. From them: how many people, how complete the
  main skeleton is, whether the shoulders and the hips face opposite ways (the left-right order of
  the two shoulders against that of the two hips — opposite orders mean a torso turned more than a
  half turn against the pelvis), and limb-length ratios against the torso.
- DensePose: for every pixel of every detected person, which of 24 body-surface charts it shows
  (torso front and back, each limb's front and back, the head's sides). From them: how many people,
  and how much of the main figure's torso is shown from the front and how much of her legs from the
  back — a figure seen from one side shows one or the other, not both.

Run with ComfyUI's own Python (it has torch and the estimators):

    <ComfyUI>/python_embeded/python.exe body_probe.py --list files.txt --out probe.jsonl
"""
import argparse
import json
import math
import os
import sys

AUX = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\custom_nodes\comfyui_controlnet_aux"
sys.path.insert(0, os.path.join(AUX, "src"))

import numpy as np  # noqa: E402
import torch  # noqa: E402
from PIL import Image  # noqa: E402

# DensePose fine labels (1-24): torso back/front, hands, feet, then each limb's back and front.
TORSO_BACK, TORSO_FRONT = 1, 2
LEG_BACK = {7, 8, 11, 12}
LEG_FRONT = {9, 10, 13, 14}
# OpenPose COCO-18 order
NOSE, NECK, RSH, REL, RWR, LSH, LEL, LWR, RHIP, RKNEE, RANK, LHIP, LKNEE, LANK = range(14)


def openpose_features(det, img):
    poses = det.detect_poses(np.asarray(img.convert("RGB")))
    people = [p for p in poses if p.body.total_parts >= 4]
    out = {"op_people": len(people)}
    if not people:
        return out
    main = max(people, key=lambda p: p.body.total_parts)
    k = main.body.keypoints
    pt = lambda i: (k[i].x, k[i].y) if k[i] is not None else None
    out["op_parts"] = main.body.total_parts
    rs, ls, rh, lh = pt(RSH), pt(LSH), pt(RHIP), pt(LHIP)
    if rs and ls and rh and lh:
        sh, hp = rs[0] - ls[0], rh[0] - lh[0]
        out["op_twist"] = int(sh * hp < 0)
        out["op_shoulder_hip_ratio"] = abs(sh) / max(abs(hp), 1e-3)
    neck, hip_mid = pt(NECK), ((rh[0] + lh[0]) / 2, (rh[1] + lh[1]) / 2) if rh and lh else None
    if neck and hip_mid:
        torso = math.dist(neck, hip_mid)
        out["op_torso"] = torso
        lengths = []
        for a, b in ((RSH, REL), (REL, RWR), (LSH, LEL), (LEL, LWR), (RHIP, RKNEE), (RKNEE, RANK), (LHIP, LKNEE), (LKNEE, LANK)):
            if pt(a) and pt(b):
                lengths.append(math.dist(pt(a), pt(b)) / max(torso, 1e-3))
        if lengths:
            out["op_limb_max"] = max(lengths)
            out["op_limb_min"] = min(lengths)
            # left against right of the same limb: a long arm or leg on one side only
            pairs = [((RSH, REL), (LSH, LEL)), ((REL, RWR), (LEL, LWR)), ((RHIP, RKNEE), (LHIP, LKNEE)), ((RKNEE, RANK), (LKNEE, LANK))]
            asym = [abs(math.log(math.dist(pt(a), pt(b)) / math.dist(pt(c), pt(d))))
                    for (a, b), (c, d) in pairs if all(pt(i) for i in (a, b, c, d)) and math.dist(pt(c), pt(d)) > 1e-3
                    and math.dist(pt(a), pt(b)) > 1e-3]
            if asym:
                out["op_limb_asym"] = max(asym)
    return out


def densepose_features(model, img, size=512):
    from custom_controlnet_aux.densepose.densepose import densepose_chart_predictor_output_to_result_with_confidences as extract
    from custom_controlnet_aux.util import resize_image_with_pad
    from einops import rearrange
    arr, _ = resize_image_with_pad(np.asarray(img.convert("RGB")), size, "INTER_CUBIC")
    x = rearrange(torch.from_numpy(arr).to("cuda"), "h w c -> c h w")
    with torch.no_grad():
        boxes, coarse, fine, u, v = model(x)
    people = []
    for i in range(len(boxes)):
        box, labels, _ = extract(boxes[i:i + 1], coarse[i:i + 1], fine[i:i + 1], u[i:i + 1], v[i:i + 1])
        lab = labels.cpu().numpy()
        counts = np.bincount(lab.ravel(), minlength=25)
        if counts[1:].sum() > 500:
            people.append(counts)
    out = {"dp_people": len(people)}
    if people:
        c = max(people, key=lambda c: c[1:].sum())
        body = c[1:].sum()
        tb, tf = c[TORSO_BACK], c[TORSO_FRONT]
        lb, lf = sum(c[i] for i in LEG_BACK), sum(c[i] for i in LEG_FRONT)
        out["dp_area"] = int(body)
        out["dp_torso_front_share"] = float(tf / max(tb + tf, 1))
        out["dp_leg_back_share"] = float(lb / max(lb + lf, 1))
        # torso shown from the front while the legs are shown from behind (or the reverse)
        out["dp_front_back_clash"] = float(min(tf / max(tb + tf, 1), lb / max(lb + lf, 1)) + 0.0) if (tb + tf) and (lb + lf) else 0.0
        out["dp_back_front_clash"] = float(min(tb / max(tb + tf, 1), lf / max(lb + lf, 1))) if (tb + tf) and (lb + lf) else 0.0
        out["dp_parts"] = int((c[1:] > 50).sum())
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--list", required=True, help="one picture path per line")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    from custom_controlnet_aux.open_pose import OpenposeDetector
    from custom_controlnet_aux.densepose import DenseposeDetector
    op = OpenposeDetector.from_pretrained().to("cuda")
    dp = DenseposeDetector.from_pretrained().to("cuda").dense_pose_estimation
    done = set()
    if os.path.exists(args.out):
        done = {json.loads(l)["file"] for l in open(args.out, encoding="utf-8") if l.strip()}
    files = [l.strip() for l in open(args.list, encoding="utf-8") if l.strip() and l.strip() not in done]
    with open(args.out, "a", encoding="utf-8") as f:
        for n, path in enumerate(files, 1):
            try:
                img = Image.open(path)
                row = {"file": path, **openpose_features(op, img), **densepose_features(dp, img)}
            except Exception as e:  # a picture that fails is recorded, never retried in a loop
                row = {"file": path, "error": f"{type(e).__name__}: {e}"}
            f.write(json.dumps(row) + "\n")
            f.flush()
            if n % 50 == 0:
                print(f"{n}/{len(files)}", flush=True)


if __name__ == "__main__":
    main()
