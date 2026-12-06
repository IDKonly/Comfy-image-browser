"""People in the rendered pair pictures: person_yolov8m-seg's outlines, one per person (step 1 of the
tag-attribution study; step 2, attrib_tag.py, tags each person cut out alone).

Runs with ComfyUI's own python (it has ultralytics), on the CPU so the renders keep the GPU:

    E:\\ComfyUI_windows_portable_nvidia\\python_embeded\\python.exe attrib_detect.py <folder> [<folder> ...]

Writes people.json into each folder: {file: [{"box": [x0, y0, x1, y1], "conf": c, "poly": [[x, y] ...]}]}.
"""
import glob
import json
import os
import sys

from ultralytics import YOLO

MODEL = r"E:\ComfyUI_windows_portable_nvidia\ComfyUI\models\ultralytics\segm\person_yolov8m-seg.pt"
CONF = 0.3


def main():
    model = YOLO(MODEL)
    for folder in sys.argv[1:]:
        out_path = os.path.join(folder, "people.json")
        out = json.load(open(out_path, encoding="utf-8")) if os.path.exists(out_path) else {}
        files = sorted(f for f in glob.glob(os.path.join(folder, "*.png")) if os.path.basename(f) not in out)
        for k, f in enumerate(files, 1):
            r = model.predict(f, device="cpu", conf=CONF, retina_masks=True, verbose=False)[0]
            people = []
            if r.masks is not None:
                for box, conf, poly in zip(r.boxes.xyxy.tolist(), r.boxes.conf.tolist(), r.masks.xy):
                    people.append({"box": [round(v) for v in box], "conf": round(conf, 3),
                                   "poly": [[round(float(x)), round(float(y))] for x, y in poly]})
            out[os.path.basename(f)] = people
            if k % 20 == 0 or k == len(files):
                json.dump(out, open(out_path, "w", encoding="utf-8"))
                print(f"{folder}: {k}/{len(files)}", flush=True)


if __name__ == "__main__":
    main()
