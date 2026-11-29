"""Start a long job with no window, its output appended to a log, outside whatever started it.

    pythonw -m v3.bg <log> -- <program> <args ...>

Started by pythonw (no console) through Win32_Process Create, it launches the job with CREATE_NO_WINDOW and
leaves: the job keeps running when this process, the Claude session or the terminal goes away, and shows no
console window (2026-10-15: four training/queue windows had piled up in Windows Terminal).
"""
import subprocess
import sys

CREATE_NO_WINDOW = 0x08000000
CREATE_NEW_PROCESS_GROUP = 0x00000200


def main():
    log = sys.argv[1]
    cmd = sys.argv[sys.argv.index("--") + 1:]
    with open(log, "a", encoding="utf-8") as out:
        subprocess.Popen(cmd, stdout=out, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                         creationflags=CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP, close_fds=True)


if __name__ == "__main__":
    main()
