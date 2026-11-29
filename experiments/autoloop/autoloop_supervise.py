"""Keep the loop running: restart it when it dies, and when asked to pick up new code.

    python_embeded\\python.exe autoloop_supervise.py [--name week1] [--days 7]

- `autoloop_real.py restart` asks the loop to finish its tick and exit with 3; it is started again at
  once, on whatever code is on disk now.
- Any other exit that is not the week's end or a `stop` (a crash, ComfyUI's Python killed) is
  restarted after a minute; ten crashes inside an hour and it gives up, so a broken change does not spin.
- `autoloop_real.py stop` ends both.

Started with WMI (Win32_Process Create), outside any Claude session, so closing one does not kill it.
"""
import argparse
import collections
import datetime
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from autoloop_real import pid_alive, run_dir  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--name", default="week1")
    ap.add_argument("--days", type=float, default=7.0)
    args = ap.parse_args()
    run = run_dir(args.name)
    lock = os.path.join(run, "supervisor.json")
    try:
        other = json.load(open(lock, encoding="utf-8")).get("pid")
        if other and other != os.getpid() and pid_alive(other):
            sys.exit(f"a supervisor is already running (pid {other})")
    except (OSError, ValueError):
        pass
    json.dump({"pid": os.getpid(), "since": datetime.datetime.now().isoformat(timespec="seconds")},
              open(lock, "w", encoding="utf-8"))
    log = open(os.path.join(run, "supervise.log"), "a", encoding="utf-8")
    note = lambda m: (log.write(f"{datetime.datetime.now():%Y-%m-%d %H:%M:%S} {m}\n"), log.flush())
    crashes = collections.deque()
    note("supervisor started")
    while True:
        with open(os.path.join(run, "stdout.log"), "a", encoding="utf-8") as out, \
                open(os.path.join(run, "stderr.log"), "a", encoding="utf-8") as err:
            child = subprocess.Popen([sys.executable, "-u", os.path.join(HERE, "autoloop_real.py"), "run",
                                      "--name", args.name, "--days", str(args.days)], cwd=HERE, stdout=out, stderr=err)
            note(f"loop started, pid {child.pid}")
            code = child.wait()
        note(f"loop exited with {code}")
        if os.path.exists(os.path.join(run, "stop")):
            note("stop asked: supervisor ends")
            break
        try:
            state = json.load(open(os.path.join(run, "status.json"), encoding="utf-8")).get("state")
        except (OSError, ValueError):
            state = None
        if code == 0 and state == "finished":
            note("the run is over: supervisor ends")
            break
        if code == 3:
            continue
        crashes.append(time.time())
        while crashes and time.time() - crashes[0] > 3600:
            crashes.popleft()
        if len(crashes) >= 10:
            note("ten exits inside an hour: giving up")
            break
        time.sleep(60)
    os.remove(lock)


if __name__ == "__main__":
    main()
