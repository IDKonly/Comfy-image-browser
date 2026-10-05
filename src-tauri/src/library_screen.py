"""Stage 0 of the conflict screen, start to finish, as the preference lab runs it.

1. Bring the library database up to date with what is on disk (`preference-lab --index`).
2. Write every picture's prompt as the lab decomposes it (`preference-lab --export`).
3. Tag every picture with the WD14 tagger (`library_tag.py`) — the long step, about 80 minutes
   for 90,000 pictures; pictures already tagged are skipped, so a stopped run carries on.
4. Read what was asked for against what came out (`library_conflicts.py`) into `stage0.json`.
5. Optionally, copy a sample of the "not solo" pictures behind the strongest single-tag cast
   signals into a review folder, one folder per tag, for checking by eye.

Its own process, started detached by the lab: closing the lab does not end it. It reports
through `status.json` beside it, with a heartbeat, and stops when a file named `stop` appears.
"""
import argparse
import json
import os
import random
import shutil
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import library_conflicts  # noqa: E402
import library_tag  # noqa: E402

BEAT = 5.0
STEPS = ["index", "export", "tag", "analyse", "samples"]
SAMPLE_TAGS = 5       # the strongest single-tag cast signals sampled
SAMPLE_SIZE = 40      # pictures per tag, one per distinct prompt


class Status:
    def __init__(self, path):
        self.path = path
        self.lock = threading.Lock()
        try:
            self.data = json.load(open(path, encoding="utf-8"))
        except (OSError, ValueError):
            self.data = {}
        self.data.update({"state": "running", "pid": os.getpid(), "message": "",
                          "started": time.strftime("%Y-%m-%d %H:%M"), "steps": STEPS})
        self.write()
        threading.Thread(target=self.beat, daemon=True).start()

    def write(self, **changes):
        with self.lock:
            self.data.update(changes)
            self.data["beat"] = time.time()
            tmp = self.path + ".part"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(self.data, f, ensure_ascii=False)
            # Windows refuses the swap while the lab has the file open to poll it; try again for
            # a moment, then leave it to the next beat rather than lose the run over a status.
            for _ in range(20):
                try:
                    os.replace(tmp, self.path)
                    return
                except PermissionError:
                    time.sleep(0.05)

    def beat(self):
        while True:
            time.sleep(BEAT)
            if self.data.get("state") not in ("running",):
                return
            self.write()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", required=True, help="stage 0's folder in the lab's workspace")
    ap.add_argument("--comfy", required=True)
    ap.add_argument("--lab", required=True, help="the preference-lab executable")
    ap.add_argument("--review", default="", help="where sample folders go; empty for none")
    args = ap.parse_args()
    # The lab points stdout at a log file, which Windows would otherwise write in its code page.
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")

    stop_file = os.path.join(args.dir, "stop")
    if os.path.exists(stop_file):
        os.remove(stop_file)
    status = Status(os.path.join(args.dir, "status.json"))

    def stopped():
        return os.path.exists(stop_file)

    def step(name, message, done=0, total=0, eta="", quiet=0):
        status.write(step=name, message=message, done=done, total=total, eta=eta, quiet=quiet)
        print(f"[{time.strftime('%H:%M:%S')}] {name}: {message}", flush=True)

    try:
        # ------------------------------------------------------------ 1. the database
        step("index", "DB를 디스크와 맞추는 중")
        if not run_lab(args.lab, ["--index"], stopped, lambda d, t: step("index", "DB를 디스크와 맞추는 중", d, t)):
            return halt(status)

        # ------------------------------------------------------------ 2. what was asked
        step("export", "프롬프트를 분해하는 중")
        requests = os.path.join(args.dir, "requests.jsonl")
        if not run_lab(args.lab, ["--export", requests + ".part"], stopped, None):
            return halt(status)
        os.replace(requests + ".part", requests)
        paths = [json.loads(line)["file"] for line in open(requests, encoding="utf-8")]

        # ------------------------------------------------------------ 3. what came out
        tagged = os.path.join(args.dir, "tagged.db")

        def progress(done, total, rate):
            eta = f"{(total - done) / rate / 60:.0f}분" if rate > 0 and total > done else ""
            step("tag", f"태깅하는 중 ({library_tag.TAGGER})", done, total, eta)

        # Loading the tagger onto the GPU holds the interpreter for a minute or so, and the
        # heartbeat with it; the lab is told to allow for that rather than call the run dead.
        step("tag", "태깅할 그림을 찾고 태거를 올리는 중", quiet=300)
        _, left = library_tag.tag_all(args.comfy, paths, tagged, progress, stopped)
        if stopped() or left > 0:
            return halt(status)

        # ------------------------------------------------------------ 4. the reading
        step("analyse", "읽는 중", quiet=600)
        summary = library_conflicts.analyse(requests, tagged, args.dir)
        if stopped():
            return halt(status)

        # ------------------------------------------------------------ 5. for the eye
        made = ""
        if args.review:
            step("samples", "표본을 복사하는 중")
            made = samples(requests, tagged, os.path.join(args.dir, "stage0.json"), args.review)

        status.write(state="done", step="", done=0, total=0, eta="",
                     message="끝났습니다." + (f" 표본: {made}" if made else ""),
                     finished=time.strftime("%Y-%m-%d %H:%M"), pictures=summary.get("pictures"))
    except BaseException as e:  # noqa: BLE001 — whatever it was, the page must hear of it
        status.write(state="error", message=f"{type(e).__name__}: {e}")
        raise


def halt(status):
    status.write(state="stopped", message="멈췄습니다. 다시 시작하면 이어서 합니다.", eta="")


def run_lab(lab, args, stopped, progress):
    """Run one of the lab's own commands, passing on its `done/total` lines, and end it if a
    stop is asked for. Returns whether it finished."""
    flags = 0x0800_0000 if os.name == "nt" else 0          # CREATE_NO_WINDOW
    child = subprocess.Popen([lab] + args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                             text=True, encoding="utf-8", errors="replace", creationflags=flags)
    watcher = threading.Thread(target=lambda: _kill_on_stop(child, stopped), daemon=True)
    watcher.start()
    for line in child.stdout:
        line = line.strip()
        print(line, flush=True)
        if progress and "/" in line:
            a, _, b = line.partition("/")
            if a.isdigit() and b.isdigit():
                progress(int(a), int(b))
    code = child.wait()
    if stopped():
        return False
    if code != 0:
        raise RuntimeError(f"preference-lab {' '.join(args)} failed ({code})")
    return True


def _kill_on_stop(child, stopped):
    while child.poll() is None:
        if stopped():
            child.kill()
            return
        time.sleep(1)


def samples(requests, tagged, result, review):
    """Copy up to SAMPLE_SIZE "not solo" pictures for each of the strongest single-tag cast
    signals, one per distinct prompt, into `review/<date>/<tag>/`, with a list of where each came
    from and what the tagger said. Returns the folder, or "" when there was nothing to copy."""
    import sqlite3
    cast = json.load(open(result, encoding="utf-8")).get("cast_tags", [])[:SAMPLE_TAGS]
    if not cast:
        return ""
    db = sqlite3.connect(f"file:{tagged}?mode=ro", uri=True)
    names = [n for (n,) in db.execute("SELECT name FROM vocab ORDER BY idx")]
    watch = {n: str(names.index(n)) for n in ("solo", "1girl", "multiple_girls", "2girls", "multiple_views") if n in names}
    wanted = {c["tag"] for c in cast}
    alone = {}
    for line in open(requests, encoding="utf-8"):
        o = json.loads(line)
        req = {t.replace(" ", "_") for t in o["tags"]}
        if "1girl" in req and not library_conflicts.someone_else(req) and req & wanted:
            alone[o["file"]] = req
    probs = {}
    for path, p in db.execute("SELECT path, probs FROM tagged"):
        if path in alone:
            probs[path] = json.loads(p)
    root = os.path.join(review, time.strftime("%Y-%m-%d %H%M"))
    rng = random.Random(20260922)
    for c in cast:
        tag = c["tag"]
        hits = [p for p, req in alone.items() if tag in req and p in probs
                and probs[p].get(watch["solo"], 0.0) < library_conflicts.SOLO]
        rng.shuffle(hits)
        seen, pick = set(), []
        for p in hits:
            key = ",".join(sorted(alone[p]))
            if key not in seen:
                seen.add(key)
                pick.append(p)
            if len(pick) == SAMPLE_SIZE:
                break
        folder = os.path.join(root, tag.replace("_", " "))
        os.makedirs(folder, exist_ok=True)
        with open(os.path.join(folder, "목록.tsv"), "w", encoding="utf-8") as f:
            f.write("복사본\t원본\t" + "\t".join(watch) + "\n")
            for i, p in enumerate(pick):
                name = f"{i + 1:02d}_{os.path.basename(p)}"
                shutil.copy2(p, os.path.join(folder, name))
                f.write(f"{name}\t{p}\t" + "\t".join(f"{probs[p].get(k, 0.0):.3f}" for k in watch.values()) + "\n")
    return root


if __name__ == "__main__":
    main()
