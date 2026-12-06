"""Run a command once a log says something: queue one training behind another without holding a session open.

    python -m v3.after <log> "<text>" -- <command ...>

The command runs with no window (CREATE_NO_WINDOW), so a queued training does not open a terminal of its own.
"""
import os
import subprocess
import sys
import time

CREATE_NO_WINDOW = 0x08000000


def main():
    log, text = sys.argv[1], sys.argv[2]
    cmd = sys.argv[sys.argv.index("--") + 1:]
    while not (os.path.exists(log) and text in open(log, encoding="utf-8", errors="replace").read()):
        time.sleep(120)
    sys.exit(subprocess.call(cmd, creationflags=CREATE_NO_WINDOW))


if __name__ == "__main__":
    main()
