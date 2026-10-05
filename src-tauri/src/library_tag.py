"""Stage 0 of the conflict screen: run the WD14 tagger over pictures already rendered.

Every picture in the library carries the prompt it was drawn from, so tagging what it actually
shows gives, for free, the three outcomes the screen measures: a second person where one was
asked for, a requested tag that did not come out, and a tag nobody asked for that did.

The result is a table beside the lab's other files. It keeps every tag the tagger gives at least
FLOOR, as indices into the tagger's own vocabulary; anything lower is read back as absent. A
run can be stopped at any point and started again: pictures already tagged at the same size and
modification time are skipped.

The preference lab runs it as part of stage 0 (`library_screen.py`). By hand, with ComfyUI's
own Python, which has onnxruntime-gpu:
    python_embeded\\python.exe library_tag.py --comfy <install> --list paths.txt --out tagged.db
"""
import argparse
import csv
import glob
import json
import os
import queue
import sqlite3
import sys
import threading
import time

# EVA02-Large v3 sees far more of what a prompt asks for than moat v2 did: at moat's usual
# threshold, 912 tags the library asks for were found in fewer than 3 of 10 pictures.
TAGGER = "wd-eva02-large-tagger-v3"
# The tagger's own threshold where precision equals recall, from its model card; stored with
# the table so whatever reads it judges "in the picture" the way this tagger was calibrated.
SEEN = 0.5296
FLOOR = 0.05
SIDE = 448
READERS = 6


def lend_cuda(comfy):
    """ComfyUI's torch ships CUDA 13; onnxruntime-gpu wants 12. Any torch on the machine built
    against 12 carries the libraries, so the first one found is lent rather than downloaded."""
    places = glob.glob(os.path.join(comfy, "ComfyUI", "custom_nodes", "*", "**", "torch", "lib"), recursive=True)
    places += glob.glob(os.path.join(os.environ.get("LOCALAPPDATA", ""), "Programs", "Python", "Python3*", "Lib", "site-packages", "torch", "lib"))
    places += glob.glob(os.path.join(os.path.dirname(comfy), "*ComfyUI*", "python_embeded", "Lib", "site-packages", "torch", "lib"))
    for place in places:
        if os.path.exists(os.path.join(place, "cublasLt64_12.dll")) and os.path.exists(os.path.join(place, "cudnn64_9.dll")):
            os.add_dll_directory(place)
            os.environ["PATH"] = place + os.pathsep + os.environ.get("PATH", "")
            return place
    return None


def tag_all(comfy, paths, out, progress=None, stop=None):
    """Tag every picture in `paths` into the table at `out`, skipping those already there.

    `progress(done, total, rate)` is called as it goes; `stop()` returning true ends it early,
    with everything tagged so far kept. Returns (tagged now, still to go)."""
    lent = lend_cuda(comfy)
    import numpy as np
    import onnxruntime as ort
    from PIL import Image

    models = os.path.join(comfy, "ComfyUI", "custom_nodes", "comfyui-wd14-tagger", "models")
    rows = list(csv.DictReader(open(os.path.join(models, TAGGER + ".csv"), encoding="utf-8")))
    providers = ["CUDAExecutionProvider", "CPUExecutionProvider"] if lent else ["CPUExecutionProvider"]
    session = ort.InferenceSession(os.path.join(models, TAGGER + ".onnx"), providers=providers)
    device = "GPU" if session.get_providers()[0] == "CUDAExecutionProvider" else "CPU"
    name_in = session.get_inputs()[0].name

    db = sqlite3.connect(out)
    db.execute("CREATE TABLE IF NOT EXISTS vocab (idx INTEGER PRIMARY KEY, name TEXT, category INTEGER)")
    db.execute("CREATE TABLE IF NOT EXISTS tagged (path TEXT PRIMARY KEY, mtime INTEGER, size INTEGER, width INTEGER, height INTEGER, probs TEXT)")
    db.execute("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)")
    # One table, one tagger: indices mean nothing across vocabularies.
    was = db.execute("SELECT value FROM meta WHERE key = 'tagger'").fetchone()
    if was and was[0] != TAGGER:
        raise SystemExit(f"{out} was written by {was[0]}; give this tagger a table of its own.")
    if not db.execute("SELECT 1 FROM vocab LIMIT 1").fetchone():
        db.executemany("INSERT INTO vocab VALUES (?,?,?)", [(i, r["name"], int(r["category"])) for i, r in enumerate(rows)])
    db.execute("INSERT OR REPLACE INTO meta VALUES ('tagger', ?)", (TAGGER,))
    db.execute("INSERT OR REPLACE INTO meta VALUES ('floor', ?)", (str(FLOOR),))
    db.execute("INSERT OR REPLACE INTO meta VALUES ('seen', ?)", (str(SEEN),))
    db.commit()
    done = {p: (m, s) for p, m, s in db.execute("SELECT path, mtime, size FROM tagged")}

    todo = []
    for path in paths:
        try:
            st = os.stat(path)
        except OSError:
            continue
        if done.get(path) == (int(st.st_mtime), st.st_size):
            continue
        todo.append((path, int(st.st_mtime), st.st_size))
    print(f"{device}; {len(done)} already tagged, {len(todo)} to go", flush=True)
    if progress:
        progress(0, len(todo), 0.0)

    # Decoding a PNG costs more than the network does, so a few threads read ahead.
    jobs = queue.Queue()
    ready = queue.Queue(maxsize=64)
    for item in todo:
        jobs.put(item)

    def reader():
        while True:
            try:
                path, mtime, size = jobs.get_nowait()
            except queue.Empty:
                ready.put(None)
                return
            try:
                img = Image.open(path)
                img.load()
                w, h = img.size
                img = img.convert("RGBA")
                canvas = Image.new("RGBA", img.size, (255, 255, 255, 255))
                canvas.alpha_composite(img)
                img = canvas.convert("RGB")
                side = max(img.size)
                square = Image.new("RGB", (side, side), (255, 255, 255))
                square.paste(img, ((side - w) // 2, (side - h) // 2))
                arr = np.asarray(square.resize((SIDE, SIDE), Image.BICUBIC), dtype=np.float32)[:, :, ::-1]
                ready.put((path, mtime, size, w, h, np.ascontiguousarray(arr[None, ...])))
            except Exception as e:  # a truncated or unreadable file is skipped, not fatal
                print(f"skip {path}: {e}", file=sys.stderr, flush=True)

    for _ in range(READERS):
        threading.Thread(target=reader, daemon=True).start()

    finished = 0
    count = 0
    batch = []
    started = time.time()
    while finished < READERS:
        if stop and stop():
            # The readers are daemons; what is queued is dropped, and tagged next time.
            break
        item = ready.get()
        if item is None:
            finished += 1
            continue
        path, mtime, size, w, h, arr = item
        probs = session.run(None, {name_in: arr})[0][0]
        keep = np.nonzero(probs >= FLOOR)[0]
        packed = json.dumps({int(i): round(float(probs[i]), 3) for i in keep}, separators=(",", ":"))
        batch.append((path, mtime, size, w, h, packed))
        count += 1
        if len(batch) >= 200:
            db.executemany("INSERT OR REPLACE INTO tagged VALUES (?,?,?,?,?,?)", batch)
            db.commit()
            batch.clear()
            rate = count / (time.time() - started)
            print(f"{count}/{len(todo)}  {rate:.1f}/s  eta {(len(todo) - count) / rate / 60:.0f} min", flush=True)
            if progress:
                progress(count, len(todo), rate)
    if batch:
        db.executemany("INSERT OR REPLACE INTO tagged VALUES (?,?,?,?,?,?)", batch)
        db.commit()
    print(f"done: {count} tagged in {(time.time() - started) / 60:.1f} min", flush=True)
    if progress:
        progress(count, len(todo), count / max(time.time() - started, 1e-9))
    db.close()
    return count, len(todo) - count


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--comfy", required=True)
    ap.add_argument("--list", required=True, help="one picture path per line")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    paths = [line.strip() for line in open(args.list, encoding="utf-8") if line.strip()]
    tag_all(args.comfy, paths, args.out)


if __name__ == "__main__":
    main()
