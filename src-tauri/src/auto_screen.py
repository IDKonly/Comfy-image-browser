"""Render a preference-lab round on ComfyUI and have the WD14 tagger judge each picture.

Started by the preference lab with ComfyUI's own Python, so it has onnxruntime, numpy and PIL.
It is the lab's hands, not a tool to run by hand:

    python auto_screen.py --round <round dir> --comfy <ComfyUI folder> --template <png>
                          --url http://127.0.0.1:8188 --width 1152 --height 896

The question it answers for every prompt is whether the picture still shows one girl. A prompt
that asks for one character and nobody else, rendered as two, is the model splitting a
character that was told two incompatible things — which is what a conflict looks like when it
fails. The tagger's `solo` is what decides: checked against the user's own culling, not one of
206 pictures it called "not solo" had been kept.

Everything goes into the round's folder:

- `template_api.json`, `template_ui.json`   the workflow the round renders with, copied once
- `auto.jsonl`       one line per judged prompt — the cell, the file, what the tagger saw
- `auto_status.json` progress and a heartbeat, for the page to poll
- `auto_stop`        created by the lab to ask this to stop after the prompts in flight

A run can end any way at all — stopped from the page, the lab closed, the machine switched off,
ComfyUI restarted — and the next start carries on. Nothing is judged twice and nothing already
rendered is rendered again: a prompt still in ComfyUI's queue from the last run is waited for,
and a picture already saved is judged where it lies.
"""
import argparse
import csv
import copy
import datetime
import glob
import hashlib
import json
import os
import struct
import sys
import time
import urllib.error
import urllib.request

WINDOW = 3          # prompts waiting in ComfyUI's queue at once; small, so a stop takes hold fast
POLL = 1.0          # seconds between looks at the queue
BEAT = 5.0          # seconds between heartbeats
ALIVE = 30.0        # a heartbeat older than this means whoever wrote it is gone
TAGGER = "wd-eva02-large-tagger-v3"
# What the tagger was calibrated at, from its model card, and the level below which a tag is
# not worth writing down.
SEEN = 0.5296
FLOOR = 0.05
WANT = ["solo", "1girl", "multiple_girls", "2girls", "3girls", "1boy", "multiple_boys"]
MAIN = "main prompt"


# ---------------------------------------------------------------------- status

class Status:
    """Progress for the page, and the heartbeat that says this run is still alive.

    The heartbeat is how a run is known to be running at all. The lab that started it may have
    been closed and reopened since, and a status file saying "running" proves nothing on its
    own: a run that was killed never got to say it stopped.
    """

    def __init__(self, folder, total):
        self.path = os.path.join(folder, "auto_status.json")
        self.data = {"state": "starting", "total": total, "done": 0, "failed": 0,
                     "started": datetime.datetime.now().strftime("%Y-%m-%d %H:%M"),
                     "message": "", "device": "", "template": "", "size": "", "eta": "",
                     "pid": os.getpid(), "beat": time.time()}
        self.began = time.time()
        self.started_with = 0
        self.last = 0.0

    def set(self, **kw):
        self.data.update(kw)
        self.data["pid"] = os.getpid()
        self.data["beat"] = time.time()
        self.last = self.data["beat"]
        done = self.data["done"] - self.started_with
        left = self.data["total"] - self.data["done"]
        if self.data["state"] in ("stopped", "done", "error"):
            self.data["eta"] = ""
        elif done > 0 and left > 0:
            per = (time.time() - self.began) / done
            self.data["eta"] = f"{int(per * left // 3600)}시간 {int(per * left % 3600 // 60)}분"
        elif left <= 0:
            self.data["eta"] = ""
        write_status(self.path, self.data)

    def beat(self):
        if time.time() - self.last >= BEAT:
            self.set()


def write_status(path, data):
    """Swap the status file in whole, so the page never reads half of one.

    On Windows the swap is refused while anything has the file open — the lab polling it, a
    virus scanner — so it is tried again for a moment, and then left to the next beat: a status
    a few seconds old is fine, a run that dies over one is not."""
    tmp = path + ".tmp"
    try:
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(data, f, ensure_ascii=False)
    except OSError:
        return False
    for _ in range(20):
        try:
            os.replace(tmp, path)
            return True
        except PermissionError:
            time.sleep(0.05)
        except OSError:
            break
    return False


def someone_else_running(folder):
    """Whether another run of this round is alive — its heartbeat is fresh and it is not us."""
    try:
        data = json.load(open(os.path.join(folder, "auto_status.json"), encoding="utf-8"))
    except (OSError, ValueError):
        return False
    return (data.get("state") == "running"
            and data.get("pid") != os.getpid()
            and time.time() - float(data.get("beat", 0)) < ALIVE)


# ---------------------------------------------------------------------- tagger

def tagger(comfy):
    """The WD14 tagger on the GPU if a CUDA 12 runtime can be found, otherwise the CPU.

    ComfyUI's torch ships CUDA 13; onnxruntime-gpu wants CUDA 12. Any other torch on the
    machine built against 12 carries the libraries it needs, so the first one found is lent
    to onnxruntime rather than anything being downloaded.
    """
    places = glob.glob(os.path.join(comfy, "ComfyUI", "custom_nodes", "*", "**", "torch", "lib"), recursive=True)
    places += glob.glob(os.path.join(os.environ.get("LOCALAPPDATA", ""), "Programs", "Python", "Python3*", "Lib", "site-packages", "torch", "lib"))
    places += glob.glob(os.path.join(os.path.dirname(comfy), "*ComfyUI*", "python_embeded", "Lib", "site-packages", "torch", "lib"))
    lent = None
    for place in places:
        if os.path.exists(os.path.join(place, "cublasLt64_12.dll")) and os.path.exists(os.path.join(place, "cudnn64_9.dll")):
            os.add_dll_directory(place)
            os.environ["PATH"] = place + os.pathsep + os.environ.get("PATH", "")
            lent = place
            break
    import numpy as np
    import onnxruntime as ort
    from PIL import Image

    models = os.path.join(comfy, "ComfyUI", "custom_nodes", "comfyui-wd14-tagger", "models")
    names = [row["name"] for row in csv.DictReader(open(os.path.join(models, TAGGER + ".csv"), encoding="utf-8"))]
    cols = [names.index(w) for w in WANT]
    providers = ["CUDAExecutionProvider", "CPUExecutionProvider"] if lent else ["CPUExecutionProvider"]
    session = ort.InferenceSession(os.path.join(models, TAGGER + ".onnx"), providers=providers)
    device = "GPU" if session.get_providers()[0] == "CUDAExecutionProvider" else "CPU"
    name_in = session.get_inputs()[0].name

    def judge(path):
        """The cast tags a round is judged on, and — for the conflict screen's stage 1 — every
        other tag the tagger is at all sure of, so the round can also be read for a tag that was
        asked for and did not come out."""
        img = Image.open(path).convert("RGBA")
        canvas = Image.new("RGBA", img.size, (255, 255, 255, 255))
        canvas.alpha_composite(img)
        img = canvas.convert("RGB")
        side = max(img.size)
        square = Image.new("RGB", (side, side), (255, 255, 255))
        square.paste(img, ((side - img.size[0]) // 2, (side - img.size[1]) // 2))
        arr = np.asarray(square.resize((448, 448), Image.BICUBIC), dtype=np.float32)[:, :, ::-1]
        probs = session.run(None, {name_in: np.ascontiguousarray(arr[None, ...])})[0][0]
        out = {w: round(float(probs[c]), 4) for w, c in zip(WANT, cols)}
        out["seen"] = {names[i]: round(float(probs[i]), 3) for i in np.nonzero(probs >= FLOOR)[0]}
        return out

    return judge, device


# ---------------------------------------------------------------------- the workflow

def chunks(path):
    """The PNG's text chunks: `prompt` is the graph ComfyUI ran, `workflow` the one the user
    sees — with the titles they gave their nodes, and the nodes they bypassed."""
    out = {}
    data = open(path, "rb").read()
    i = 8
    while i < len(data):
        length = struct.unpack(">I", data[i:i + 4])[0]
        kind = data[i + 4:i + 8]
        body = data[i + 8:i + 8 + length]
        if kind == b"tEXt" and b"\x00" in body:
            key, value = body.split(b"\x00", 1)
            if key in (b"prompt", b"workflow"):
                try:
                    out[key.decode()] = json.loads(value.decode("utf-8"))
                except ValueError:
                    pass
            elif key == b"parameters":
                out["parameters"] = value.decode("utf-8", "replace")
        if kind == b"IDAT":
            break
        i += 12 + length
    return out


def template_for(folder, source):
    """The round's workflow: copied from `source` the first time, read from the copy after.

    A round renders with one workflow from its first picture to its last. Picking it up afresh
    on every start would let a changed setting, or a moved picture, change the round halfway.
    """
    api_path = os.path.join(folder, "template_api.json")
    ui_path = os.path.join(folder, "template_ui.json")
    if os.path.exists(api_path):
        api = json.load(open(api_path, encoding="utf-8"))
        ui = json.load(open(ui_path, encoding="utf-8")) if os.path.exists(ui_path) else None
        return api, ui
    if not source or not os.path.exists(source):
        raise SystemExit(f"기준 워크플로 그림이 없습니다: {source}")
    found = chunks(source)
    if "prompt" not in found or "workflow" not in found:
        raise SystemExit(f"기준 그림에 워크플로가 들어 있지 않습니다: {source}")
    for path, value in ((api_path, found["prompt"]), (ui_path, found["workflow"])):
        with open(path, "w", encoding="utf-8") as f:
            json.dump(value, f, ensure_ascii=False)
    with open(os.path.join(folder, "template_source.txt"), "w", encoding="utf-8") as f:
        f.write(source)
    return found["prompt"], found["workflow"]


def is_link(value):
    return isinstance(value, list) and len(value) == 2 and isinstance(value[0], str)


def ui_input_name(ui, node_id, slot):
    node = next(n for n in ui["nodes"] if n["id"] == node_id)
    return node["inputs"][slot]["name"]


def restore_main(graph, ui):
    """Put the node titled "main prompt" back into the graph and return its id.

    In the screening workflow it is bypassed, so ComfyUI left it out of the graph it ran; the
    user's workflow still has it, and its wiring. It comes back exactly as wired there.
    """
    node = next((n for n in (ui or {}).get("nodes", []) if (n.get("title") or "").strip().lower() == MAIN), None)
    if node is None:
        raise SystemExit('워크플로에 "main prompt" 노드가 없습니다.')
    key = str(node["id"])
    if key in graph:
        return key
    if node["type"] != "ImpactWildcardProcessor":
        raise SystemExit(f'"main prompt" 노드의 종류({node["type"]})를 이 실행기가 다룰 줄 모릅니다.')
    graph[key] = {"class_type": node["type"], "inputs": {
        "wildcard_text": "", "populated_text": "", "mode": "fixed", "seed": 0,
        "Select to add Wildcard": "Select the Wildcard to add to the text"}}
    for link in ui.get("links", []):
        _, src, src_slot, dst, dst_slot, _ = link[:6]
        if dst == node["id"]:
            graph[key]["inputs"][ui_input_name(ui, dst, dst_slot)] = [str(src), src_slot]
        elif src == node["id"] and str(dst) in graph:
            graph[str(dst)]["inputs"][ui_input_name(ui, dst, dst_slot)] = [key, src_slot]
    return key


def build(template, ui, text, width, height, seed, folder, filename, negative="", negative_at="sampler"):
    """The screening workflow with this prompt in its main prompt, saved where the lab looks.

    - The line queue is emptied and bypassed. It keeps a counter the user's own queue shares,
      and the text it would hand on is not this prompt.
    - The prompt goes into the main prompt, restored if the workflow has it bypassed, in
      `fixed` mode so no wildcard is expanded and no seed consulted.
    - The conflict-rule node is bypassed: whatever read its output reads its input instead. It
      deletes the very tags a round puts side by side to see whether they fight — an eye colour
      beside `closed eyes` — so left in, it would answer the question before the model could.
    - Nothing else between the main prompt and the encoder is touched. Anything that still
      takes a tag out on the way is recorded per picture, and the lab leaves such a picture out.
    - A cell that carries `negative` has it appended to KSampler (Spectrum)'s own negative box, or
      with `negative_at: "encoder"` to the text the sampler's negative input is encoded from — how
      a round asks whether a negative prompt cures what a tag caused.
    """
    graph = copy.deepcopy(template)

    for k in [k for k, n in graph.items() if n["class_type"].startswith("TextQueueLine")]:
        graph[k]["inputs"]["text"] = ""
        for c, n in list(graph.items()):
            for key, v in list(n["inputs"].items()):
                if is_link(v) and v[0] == k:
                    del n["inputs"][key]
        del graph[k]

    for k in [k for k, n in graph.items() if n["class_type"] == "RuleBasedPromptModifier"]:
        passed = graph[k]["inputs"].get("original_prompt")
        if passed is None:
            raise SystemExit("충돌 규칙 노드에 원래 프롬프트 입력이 없어 바이패스할 수 없습니다.")
        for n in graph.values():
            for key, v in n["inputs"].items():
                if is_link(v) and v[0] == k:
                    n["inputs"][key] = passed
        del graph[k]

    main = restore_main(graph, ui)
    graph[main]["inputs"].update(wildcard_text=text, populated_text=text, mode="fixed")

    if negative:
        # The sampler's own negative box (KSampler (Spectrum)'s `quality_neg`) where it has one;
        # otherwise the text the sampler's negative input is encoded from.
        written = [] if negative_at == "encoder" else             [(k, "quality_neg") for k, n in graph.items() if isinstance(n["inputs"].get("quality_neg"), str)]
        if not written:
            encoders = {v[0] for n in graph.values() for key, v in n["inputs"].items()
                        if key == "negative" and is_link(v)}
            written = [(k, "text") for k in encoders
                       if isinstance(graph.get(k, {}).get("inputs", {}).get("text"), str)]
        if not written:
            raise SystemExit("네거티브 프롬프트를 글로 적은 노드를 찾지 못해 네거티브를 덧붙일 수 없습니다.")
        for k, field in written:
            base = graph[k]["inputs"][field].rstrip().rstrip(",")
            graph[k]["inputs"][field] = f"{base}, {negative}" if base else negative

    # `WidgetToString` reads another node's widget out of the UI workflow, which a job sent
    # through the API does not carry. The value is in the graph too; put it in directly.
    for k in [k for k, n in graph.items() if n["class_type"] == "WidgetToString"]:
        ins = graph[k]["inputs"]
        value = graph.get(str(ins.get("id")), {}).get("inputs", {}).get(ins.get("widget_name"))
        if value is None or is_link(value):
            continue
        for n in graph.values():
            for key, v in n["inputs"].items():
                if is_link(v) and v[0] == k:
                    n["inputs"][key] = str(value)
        del graph[k]

    savers = 0
    for node in graph.values():
        kind, ins = node["class_type"], node["inputs"]
        if kind == "EmptyLatentImage":
            ins["width"], ins["height"] = width, height
        if kind == "Image Saver Metadata":
            ins["width"], ins["height"] = width, height
        if "seed" in ins and isinstance(ins["seed"], int) and kind != "ImpactWildcardProcessor":
            ins["seed"] = seed
        if kind in ("Image Saver Simple", "Image Saver"):
            ins["filename"], ins["path"], ins["show_preview"] = filename, folder, True
            savers += 1
        if kind == "SaveImage":
            ins["filename_prefix"] = f"{folder}/{filename}"
            savers += 1
    if not savers:
        raise SystemExit("워크플로에 저장 노드가 없습니다.")
    for k in [k for k, n in graph.items() if n["class_type"] in ("PreviewImage", "PreviewAny")]:
        del graph[k]
    # Whatever lost an input it cannot run without now is dropped — anything that only read the
    # line queue. Nothing on the way to the saver reads it.
    return graph


# ---------------------------------------------------------------------- ComfyUI

def call(url, path, body=None):
    data = None if body is None else json.dumps(body).encode("utf-8")
    req = urllib.request.Request(url + path, data=data, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def saved_name(graph):
    for n in graph.values():
        if n.get("class_type") in ("Image Saver Simple", "Image Saver"):
            return n["inputs"].get("path"), n["inputs"].get("filename")
    return None, None


def in_queue(url, folder):
    """This round's jobs still waiting or running in ComfyUI, by file name → prompt id.

    A run that was killed leaves them behind. Waiting for them is cheaper than rendering the
    same prompt again, and rendering it again would save a second picture under the same name.
    """
    found = {}
    q = call(url, "/queue")
    for entry in q.get("queue_running", []) + q.get("queue_pending", []):
        path, name = saved_name(entry[2])
        if path == folder and name:
            found[name] = entry[1]
    return found


def queued_ids(url):
    q = call(url, "/queue")
    return {e[1] for e in q.get("queue_running", []) + q.get("queue_pending", [])}


def state_of(url, prompt_id, waiting):
    """`done` with files, `failed`, `waiting` while ComfyUI still has it, or `lost` when ComfyUI
    no longer knows it at all — it was restarted, and the job went with it."""
    entry = call(url, f"/history/{prompt_id}").get(prompt_id)
    if entry:
        status = entry.get("status", {})
        if status.get("status_str") == "error":
            return "failed", []
        if status.get("completed", False):
            files = [(img.get("subfolder", ""), img["filename"])
                     for out in entry.get("outputs", {}).values()
                     for img in out.get("images", []) if img.get("type") == "output"]
            return "done", files
    return ("waiting", []) if prompt_id in waiting else ("lost", [])


# ---------------------------------------------------------------------- main

def tags(text):
    return {t.replace("\\", "").strip() for t in text.split(",") if t.strip() and not t.strip().startswith("<")}


def read_done(results):
    """Cells already judged. A line cut short by a crash is not one of them, and the file is
    left ending on a line break so the next line does not land on the cut-short one."""
    done = set()
    if not os.path.exists(results):
        return done
    for line in open(results, encoding="utf-8", errors="replace"):
        try:
            done.add(json.loads(line)["id"])
        except (ValueError, KeyError):
            pass
    with open(results, "rb+") as f:
        f.seek(0, os.SEEK_END)
        if f.tell():
            f.seek(-1, os.SEEK_END)
            if f.read(1) != b"\n":
                f.write(b"\n")
    return done


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--round", required=True)
    ap.add_argument("--comfy", required=True)
    ap.add_argument("--template", default="")
    ap.add_argument("--url", default="http://127.0.0.1:8188")
    ap.add_argument("--width", type=int, default=1152)
    ap.add_argument("--height", type=int, default=896)
    ap.add_argument("--dry-run", action="store_true", help="build the graphs, queue nothing")
    args = ap.parse_args()

    if someone_else_running(args.round):
        raise SystemExit("이 라운드는 이미 다른 실행이 돌리고 있습니다.")

    trial = json.load(open(os.path.join(args.round, "trial.json"), encoding="utf-8"))
    cells = trial["cells"]
    results = os.path.join(args.round, "auto.jsonl")
    stop = os.path.join(args.round, "auto_stop")
    if os.path.exists(stop):
        os.remove(stop)
    done = read_done(results)
    status = Status(args.round, len(cells))
    status.started_with = len(done)
    status.set(done=len(done), size=f"{args.width}x{args.height}")

    output = os.path.join(args.comfy, "ComfyUI", "output")
    template, ui = template_for(args.round, args.template)
    source = open(os.path.join(args.round, "template_source.txt"), encoding="utf-8").read().strip() \
        if os.path.exists(os.path.join(args.round, "template_source.txt")) else args.template
    status.set(template=source)
    # Named for the round's own folder, not its id: two rounds made from the same library can
    # share an id, and the later one must not pick up the earlier one's pictures as its own.
    folder = f"auto screening/{os.path.basename(os.path.normpath(args.round))}"
    name_of = {c["id"]: c["id"].replace("|", "-").replace("#", "-") for c in cells}
    cell_of = {name: cid for cid, name in name_of.items()}
    by_id = {c["id"]: c for c in cells}
    saved_dir = os.path.join(output, *folder.split("/"))

    def graph_for(cid):
        # One seed per block, not per cell: the cells of a block are the same scene with and
        # without the tags under test, so drawing them from the same noise leaves the tags as
        # the only difference between the pictures — far less has to be rendered to see it.
        block = by_id[cid].get("block") or cid
        seed = int(hashlib.sha256(f"{trial['id']}|{block}".encode()).hexdigest()[:12], 16)
        # A follow-up round asks again of a picture an earlier round made, and has to draw it from
        # the same noise: its cells carry that seed.
        if by_id[cid].get("seed") is not None:
            seed = int(by_id[cid]["seed"])
        return build(template, ui, by_id[cid]["text"], args.width, args.height, seed, folder, name_of[cid],
                     by_id[cid].get("negative", ""), by_id[cid].get("negative_at", "sampler"))

    if args.dry_run:
        with open(os.path.join(args.round, "auto_dry_run.json"), "w", encoding="utf-8") as f:
            json.dump(graph_for(cells[0]["id"]), f, ensure_ascii=False, indent=1)
        status.set(state="dry-run", message="그래프만 만들었습니다.")
        return

    judge, device = tagger(args.comfy)
    status.set(device=device, state="running", message="")
    out = open(results, "a", encoding="utf-8")

    def record(cid, path):
        row = {"id": cid, "file": path, "tagger": TAGGER}
        if by_id[cid].get("negative"):
            # Said per picture, so a reader can tell it from one an older runner drew without it.
            row["negative"] = by_id[cid]["negative"]
            row["negative_at"] = by_id[cid].get("negative_at", "sampler")
        row.update(judge(path))
        # What the workflow actually rendered, against what the cell asked for: a tag the
        # workflow took out on the way is a tag this picture says nothing about.
        rendered = chunks(path).get("parameters", "").split("\nNegative prompt:")[0]
        if rendered:
            row["lost"] = sorted(tags(by_id[cid]["text"]) - tags(rendered))
        out.write(json.dumps(row, ensure_ascii=False) + "\n")
        out.flush()
        os.fsync(out.fileno())
        done.add(cid)
        status.set(done=len(done))

    # 1 — pictures a previous run saved but never got to judge.
    recovered = 0
    if os.path.isdir(saved_dir):
        for path in sorted(glob.glob(os.path.join(saved_dir, "*.png"))):
            cid = cell_of.get(os.path.splitext(os.path.basename(path))[0])
            if cid and cid not in done:
                record(cid, path)
                recovered += 1

    # 2 — jobs a previous run left in ComfyUI's queue: wait for them rather than queue again.
    flying = {}  # prompt_id -> cell id
    while True:
        try:
            for name, pid in in_queue(args.url, folder).items():
                cid = cell_of.get(name)
                if cid and cid not in done:
                    flying[pid] = cid
            break
        except (urllib.error.URLError, OSError):
            if os.path.exists(stop):
                status.set(state="stopped", message="멈췄습니다. 다시 시작하면 남은 것부터 이어서 합니다.")
                return
            status.set(message="ComfyUI에 연결할 수 없어 기다리는 중입니다.")
            time.sleep(5)
    if recovered or flying:
        status.set(message=f"지난 실행이 남긴 그림 {recovered}장을 판정했고, 큐에 남은 {len(flying)}장을 이어받았습니다.")

    pending = [c["id"] for c in cells if c["id"] not in done and c["id"] not in flying.values()]
    client = f"preference-lab-{trial['id']}"
    failed = 0
    while pending or flying:
        stopping = os.path.exists(stop)
        try:
            while pending and len(flying) < WINDOW and not stopping:
                reply = call(args.url, "/prompt", {"prompt": graph_for(pending[0]), "client_id": client})
                flying[reply["prompt_id"]] = pending.pop(0)
            if stopping and not flying:
                status.set(state="stopped", message="멈췄습니다. 다시 시작하면 남은 것부터 이어서 합니다.")
                return
            time.sleep(POLL)
            waiting = queued_ids(args.url)
            for pid in list(flying):
                state, files = state_of(args.url, pid, waiting)
                if state == "waiting":
                    continue
                cid = flying.pop(pid)
                if state == "done" and files:
                    record(cid, os.path.join(output, files[0][0], files[0][1]))
                elif state == "lost":
                    # ComfyUI was restarted under us. If the picture made it to disk, judge it;
                    # otherwise it goes back to the front of the line.
                    path = os.path.join(saved_dir, name_of[cid] + ".png")
                    if os.path.exists(path):
                        record(cid, path)
                    else:
                        pending.insert(0, cid)
                else:
                    failed += 1
                    status.set(failed=failed)
            if status.data.get("message", "").startswith("ComfyUI에 연결"):
                status.set(message="")
            status.beat()
        except urllib.error.HTTPError as e:
            detail = e.read().decode("utf-8", "replace")[:300]
            status.set(state="error", message=f"ComfyUI가 작업을 거절했습니다: {detail}")
            return
        except (urllib.error.URLError, OSError, TimeoutError):
            # ComfyUI is down or restarting. Keep beating so the lab knows this run is alive.
            status.set(message="ComfyUI에 연결할 수 없어 기다리는 중입니다.")
            time.sleep(5)
    status.set(state="done", message="끝났습니다. 결과 읽기를 누르세요.")


def report_failure(folder, message):
    path = os.path.join(folder, "auto_status.json")
    try:
        data = json.load(open(path, encoding="utf-8"))
    except (OSError, ValueError):
        data = {}
    data.update(state="error", message=message, beat=time.time(), pid=os.getpid(), eta="")
    write_status(path, data)


if __name__ == "__main__":
    folder_arg = next((sys.argv[i + 1] for i, a in enumerate(sys.argv) if a == "--round"), None)
    try:
        main()
    except SystemExit as e:
        # Refusing to start beside a live run must not overwrite that run's status.
        if folder_arg and isinstance(e.code, str) and not e.code.startswith("이 라운드는 이미"):
            report_failure(folder_arg, e.code)
        raise
    except Exception as e:
        if folder_arg:
            report_failure(folder_arg, f"{type(e).__name__}: {e}")
        raise
