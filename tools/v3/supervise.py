"""Keeps the v3 workers going, and starts them again after the PC was off (run at logon by the scheduled task
that tools/v3/install_task.ps1 registers, or by hand).

Every SLEEP seconds: one worker holds the GPU at a time and keeps it until its jobs run out. Tags go first (the
groundwork: the tagger's reading of every picture, ComfyUI's Python); when none are left and ComfyUI answers,
pictures are drawn (system Python), and the tag jobs those pictures add are read after the last one.

    python tools\\v3\\supervise.py            (writes %APPDATA%\\com.kill9.comfyview\\preference-lab\\v3\\supervise.log)
"""
import datetime
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path.insert(0, TOOLS)
from v3.store import DATA, connection  # noqa: E402

SYS_PY = sys.executable
GPU_PY = os.environ.get("COMFYVIEW_GPU_PYTHON") or r"E:\ComfyUI_windows_portable_nvidia\python_embeded\python.exe"
URL = (os.environ.get("COMFYVIEW_COMFY_URL") or "http://127.0.0.1:8188").rstrip("/")
SLEEP = 60
LOG = os.path.join(DATA, "supervise.log")


def log(msg):
    with open(LOG, "a", encoding="utf-8") as f:
        f.write(f"{datetime.datetime.now():%Y-%m-%d %H:%M:%S} {msg}\n")


def comfy_up():
    try:
        with urllib.request.urlopen(URL + "/queue", timeout=5) as resp:
            resp.read()
        return True
    except Exception as exc:
        if not isinstance(exc, (OSError, TimeoutError, urllib.error.URLError)):
            log(f"comfy_up unexpected error: {exc}")
        return False


def free_comfy():
    """ComfyUI keeps its models in video memory while idle; let the tagger have it (they load again on the next picture)."""
    try:
        req = urllib.request.Request(URL + "/free", json.dumps({"unload_models": True, "free_memory": True}).encode(),
                                     {"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=10) as resp:
            resp.read()
        return True
    except Exception as exc:
        log(f"free_comfy error: {exc}")
        return False


def comfy_idle():
    try:
        with urllib.request.urlopen(URL + "/queue", timeout=5) as resp:
            q = json.loads(resp.read())
        return not q.get("queue_running") and not q.get("queue_pending")
    except Exception as exc:
        if not isinstance(exc, (OSError, TimeoutError, urllib.error.URLError)):
            log(f"comfy_idle unexpected error: {exc}")
        return True


def pending(con, kind):
    return con.execute("SELECT count(*) FROM job WHERE kind = ? AND status != 'done' AND attempts < 3", (kind,)).fetchone()[0]


def single():
    """One supervisor at a time (2026-10-14: one started at logon by hand and one by Claude both drew): an OS
    lock on a file in the data folder, held for the process's life and freed by Windows when it dies."""
    import msvcrt
    f = open(os.path.join(DATA, "supervise.lock"), "a+")
    try:
        msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
    except OSError:
        log(f"another supervisor holds the lock; this one (pid {os.getpid()}) leaves")
        sys.exit(0)
    return f


def main():
    lock = single()  # noqa: F841  (kept open: the lock lives as long as this file object)
    workers = {}
    freed = False
    log("supervisor started (tags first, then pictures)")
    with connection() as con:
        while True:
            # one GPU: the tagger (2-3 GB) beside ComfyUI's model pushes ComfyUI out of video memory, and a picture
            # took 10 minutes instead of 15 seconds (2026-10-13). So never both at once.
            for kind in ("tag", "render"):
                p = workers.get(kind)
                if p is not None and p.poll() is not None:
                    log(f"{kind} worker ended with {p.returncode}")
                    workers[kind] = None
            if not any(p is not None for p in workers.values()):
                kind = "tag" if pending(con, "tag") else "render" if pending(con, "render") else None
                if kind == "tag" and comfy_idle():
                    if not freed:
                        freed = free_comfy()
                        log(f"ComfyUI models unloaded for the tagger: {freed}")
                    start(workers, con, "tag", GPU_PY)
                elif kind == "render" and comfy_up():
                    freed = False
                    start(workers, con, "render", SYS_PY)
            time.sleep(SLEEP)


def start(workers, con, kind, py):
    with open(os.path.join(DATA, f"{kind}_worker.log"), "a", encoding="utf-8") as out:
        workers[kind] = subprocess.Popen([py, "-X", "utf8", "-u", "-W", "ignore", os.path.join(HERE, "jobs.py"), "work",
                                          "--kinds", kind], cwd=TOOLS, stdout=out, stderr=out,
                                         creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    log(f"{kind} worker started (pid {workers[kind].pid}, {pending(con, kind)} jobs)")

if __name__ == "__main__":
    main()
