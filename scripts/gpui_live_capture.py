"""Single-command Win32 Direct3D 11.1 live capture & click driver for comfyview-gpui.exe.

Launches `comfyview-gpui.exe` against an isolated `COMFYVIEW_APP_DATA_DIR`, executes
an ordered list of `--step` actions (`capture:<file.png>`, `click:<x>,<y>`, `sleep:<sec>`),
captures clean Direct3D frames via `PrintWindow(PW_RENDERFULLCONTENT)` cropped with
`DWMWA_EXTENDED_FRAME_BOUNDS`, delivers clicks directly via `ScreenToClient` + `PostMessageW`,
and guarantees process teardown in a `try/finally` block within one invocation.
"""

from __future__ import annotations

import argparse
import ctypes
import os
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

PW_RENDERFULLCONTENT = 2
DIB_RGB_COLORS = 0
STILL_ACTIVE = 259
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
PROCESS_TERMINATE = 0x0001
SYNCHRONIZE = 0x00100000
SW_RESTORE = 9
SWP_SHOWWINDOW = 0x0040
DWMWA_EXTENDED_FRAME_BOUNDS = 9
WM_MOUSEMOVE = 0x0200
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
MK_LBUTTON = 0x0001


def _default_exe() -> Path | None:
    candidates = (
        REPO_ROOT / "target" / "release" / "comfyview-gpui.exe",
        REPO_ROOT / "target_verify" / "release" / "comfyview-gpui.exe",
        REPO_ROOT / "target_test_e2e" / "release" / "comfyview-gpui.exe",
        REPO_ROOT / "target" / "debug" / "comfyview-gpui.exe",
        REPO_ROOT / "target_verify" / "debug" / "comfyview-gpui.exe",
    )
    for cand in candidates:
        if cand.is_file():
            return cand
    return None


def _parse_steps(raw_steps: list[str]) -> list[tuple[str, object]]:
    parsed: list[tuple[str, object]] = []
    for raw in raw_steps:
        if ":" not in raw:
            raise ValueError(
                f"Invalid --step {raw!r}: expected capture:<name.png>, click:<x>,<y>, or sleep:<sec>"
            )
        kind, payload = raw.split(":", 1)
        kind = kind.strip().lower()
        payload = payload.strip()
        if kind == "capture":
            if not payload:
                raise ValueError(f"Invalid capture step {raw!r}: filename cannot be empty")
            parsed.append(("capture", payload))
        elif kind == "click":
            parts = [p.strip() for p in payload.split(",")]
            if len(parts) != 2:
                raise ValueError(f"Invalid click step {raw!r}: expected click:<x>,<y>")
            parsed.append(("click", (int(parts[0]), int(parts[1]))))
        elif kind == "sleep":
            secs = float(payload)
            if secs < 0:
                raise ValueError(f"Invalid sleep step {raw!r}: duration must be >= 0")
            parsed.append(("sleep", secs))
        else:
            raise ValueError(
                f"Unknown --step action {kind!r} in {raw!r}: expected capture, click, or sleep"
            )
    return parsed


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Launch comfyview-gpui.exe in an isolated app-data directory, drive Win32 UI clicks, "
            "capture Direct3D 11.1 screenshots via PrintWindow(PW_RENDERFULLCONTENT), and stop cleanly."
        )
    )
    parser.add_argument(
        "--folder",
        type=Path,
        required=True,
        help="Image folder passed as the startup argument to comfyview-gpui.exe.",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        required=True,
        help="Output directory where captured PNG screenshots are saved.",
    )
    parser.add_argument(
        "--app-data",
        type=Path,
        default=None,
        help="Optional isolated COMFYVIEW_APP_DATA_DIR (defaults to an auto-cleaned temporary directory).",
    )
    parser.add_argument(
        "--exe",
        type=Path,
        default=None,
        help="Path to comfyview-gpui.exe (defaults to repo target/release or target_verify/release).",
    )
    parser.add_argument(
        "--step",
        action="append",
        default=[],
        metavar="ACTION",
        help=(
            "Repeatable step in execution order: "
            "capture:<filename.png>, click:<x>,<y>, or sleep:<seconds>."
        ),
    )
    parser.add_argument(
        "--grid",
        action="store_true",
        help="Also save 50px/100px coordinate-ruler overlays under <out-dir>/grids/.",
    )
    parser.add_argument("--pos-x", type=int, default=80, help="Window X position (default: 80).")
    parser.add_argument("--pos-y", type=int, default=60, help="Window Y position (default: 60).")
    parser.add_argument("--width", type=int, default=1600, help="Window width (default: 1600).")
    parser.add_argument("--height", type=int, default=1000, help="Window height (default: 1000).")
    parser.add_argument(
        "--wait-indexed",
        type=int,
        default=1,
        help="Wait until at least N images appear in .image_manager_v3.db before running steps (0 disables).",
    )
    parser.add_argument(
        "--startup-timeout",
        type=float,
        default=20.0,
        help="Maximum seconds to wait for window creation and initial indexing (default: 20.0).",
    )
    return parser


def _run_windows_session(args: argparse.Namespace, steps: list[tuple[str, object]]) -> int:
    if os.name != "nt":
        raise SystemExit("scripts/gpui_live_capture.py requires Windows (Win32 PrintWindow + DWM).")

    try:
        from PIL import Image, ImageDraw
    except ImportError as exc:
        raise SystemExit(
            "Pillow (PIL) is required to save PNG captures. Install pillow in this Python environment."
        ) from exc

    import ctypes.wintypes as wt

    user32 = ctypes.windll.user32
    gdi32 = ctypes.windll.gdi32
    kernel32 = ctypes.windll.kernel32
    dwmapi = ctypes.windll.dwmapi

    # Match physical desktop pixel coordinates (Per-Monitor V2 DPI aware)
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))

    class BITMAPINFOHEADER(ctypes.Structure):
        _fields_ = [
            ("biSize", wt.DWORD),
            ("biWidth", wt.LONG),
            ("biHeight", wt.LONG),
            ("biPlanes", wt.WORD),
            ("biBitCount", wt.WORD),
            ("biCompression", wt.DWORD),
            ("biSizeImage", wt.DWORD),
            ("biXPelsPerMeter", wt.LONG),
            ("biYPelsPerMeter", wt.LONG),
            ("biClrUsed", wt.DWORD),
            ("biClrImportant", wt.DWORD),
        ]

    class BITMAPINFO(ctypes.Structure):
        _fields_ = [
            ("bmiHeader", BITMAPINFOHEADER),
            ("bmiColors", wt.DWORD * 3),
        ]

    def is_pid_alive(pid: int) -> tuple[bool, int | None]:
        handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            return False, None
        try:
            code = wt.DWORD()
            if not kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                return False, None
            return code.value == STILL_ACTIVE, int(code.value)
        finally:
            kernel32.CloseHandle(handle)

    def terminate_pid(pid: int) -> None:
        handle = kernel32.OpenProcess(
            PROCESS_TERMINATE | SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            False,
            pid,
        )
        if not handle:
            return
        try:
            kernel32.TerminateProcess(handle, 0)
            kernel32.WaitForSingleObject(handle, 5000)
        finally:
            kernel32.CloseHandle(handle)

    def find_hwnd_for_pid(pid: int) -> int | None:
        found: list[int] = []
        enum_proc = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)

        def cb(hwnd: int, _lparam: int) -> bool:
            if not user32.IsWindowVisible(hwnd):
                return True
            win_pid = wt.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(win_pid))
            if win_pid.value == pid:
                rect = wt.RECT()
                user32.GetWindowRect(hwnd, ctypes.byref(rect))
                if (rect.right - rect.left) >= 400 and (rect.bottom - rect.top) >= 300:
                    found.append(int(hwnd))
                    return False
            return True

        user32.EnumWindows(enum_proc(cb), 0)
        return found[0] if found else None

    def get_frame_rect(hwnd: int) -> tuple[int, int, int, int]:
        rect = wt.RECT()
        hr = dwmapi.DwmGetWindowAttribute(
            wt.HWND(hwnd),
            wt.DWORD(DWMWA_EXTENDED_FRAME_BOUNDS),
            ctypes.byref(rect),
            ctypes.sizeof(rect),
        )
        if hr != 0:
            user32.GetWindowRect(wt.HWND(hwnd), ctypes.byref(rect))
        return int(rect.left), int(rect.top), int(rect.right), int(rect.bottom)

    def focus_window(hwnd: int) -> None:
        user32.ShowWindow(wt.HWND(hwnd), SW_RESTORE)
        user32.SetWindowPos(
            wt.HWND(hwnd),
            ctypes.c_void_p(-1),  # HWND_TOPMOST
            int(args.pos_x),
            int(args.pos_y),
            int(args.width),
            int(args.height),
            SWP_SHOWWINDOW,
        )
        user32.SetForegroundWindow(wt.HWND(hwnd))

    def capture_hwnd(hwnd: int) -> tuple[object, tuple[int, int, int, int]]:
        wrect = wt.RECT()
        user32.GetWindowRect(wt.HWND(hwnd), ctypes.byref(wrect))
        w = int(wrect.right - wrect.left)
        h = int(wrect.bottom - wrect.top)
        if w <= 0 or h <= 0:
            raise RuntimeError(
                f"Invalid window rect: {(wrect.left, wrect.top, wrect.right, wrect.bottom)}"
            )

        hdc_win = user32.GetWindowDC(wt.HWND(hwnd))
        hdc_mem = gdi32.CreateCompatibleDC(hdc_win)
        bmi = BITMAPINFO()
        bmi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
        bmi.bmiHeader.biWidth = w
        bmi.bmiHeader.biHeight = -h  # top-down DIB
        bmi.bmiHeader.biPlanes = 1
        bmi.bmiHeader.biBitCount = 32
        bmi.bmiHeader.biCompression = 0  # BI_RGB

        bits = ctypes.c_void_p()
        hbmp = gdi32.CreateDIBSection(
            hdc_mem, ctypes.byref(bmi), DIB_RGB_COLORS, ctypes.byref(bits), None, 0
        )
        if not hbmp:
            gdi32.DeleteDC(hdc_mem)
            user32.ReleaseDC(wt.HWND(hwnd), hdc_win)
            raise RuntimeError("CreateDIBSection failed")

        old_obj = gdi32.SelectObject(hdc_mem, hbmp)
        try:
            ok = user32.PrintWindow(wt.HWND(hwnd), hdc_mem, PW_RENDERFULLCONTENT)
            if not ok:
                raise RuntimeError("PrintWindow(PW_RENDERFULLCONTENT) returned 0")
            raw = ctypes.string_at(bits.value, w * h * 4)
            img = Image.frombuffer("RGBA", (w, h), raw, "raw", "BGRA", 0, 1).convert("RGB")
        finally:
            gdi32.SelectObject(hdc_mem, old_obj)
            gdi32.DeleteObject(hbmp)
            gdi32.DeleteDC(hdc_mem)
            user32.ReleaseDC(wt.HWND(hwnd), hdc_win)

        fl, ft, fr, fb = get_frame_rect(hwnd)
        dx1 = max(0, fl - int(wrect.left))
        dy1 = max(0, ft - int(wrect.top))
        dx2 = min(w, fr - int(wrect.left))
        dy2 = min(h, fb - int(wrect.top))
        if dx2 - dx1 >= 400 and dy2 - dy1 >= 300:
            img = img.crop((dx1, dy1, dx2, dy2))
            return img, (fl, ft, fr, fb)
        return img, (int(wrect.left), int(wrect.top), int(wrect.right), int(wrect.bottom))

    exe_path = args.exe.resolve() if args.exe is not None else _default_exe()
    if exe_path is None or not exe_path.is_file():
        raise SystemExit(
            "Could not locate comfyview-gpui.exe. Build it (`cargo build --release -p comfyview-gpui`) "
            "or pass --exe <path>."
        )

    folder_path = args.folder.resolve()
    if not folder_path.is_dir():
        raise SystemExit(f"--folder does not exist or is not a directory: {folder_path}")

    out_dir = args.out_dir.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    grid_dir = out_dir / "grids"
    if args.grid:
        grid_dir.mkdir(parents=True, exist_ok=True)

    temp_app_data: tempfile.TemporaryDirectory[str] | None = None
    if args.app_data is not None:
        app_data_dir = args.app_data.resolve()
        app_data_dir.mkdir(parents=True, exist_ok=True)
    else:
        temp_app_data = tempfile.TemporaryDirectory(prefix="comfyview_live_capture_")
        app_data_dir = Path(temp_app_data.name)

    proc: subprocess.Popen[bytes] | None = None
    try:
        env = os.environ.copy()
        env["COMFYVIEW_APP_DATA_DIR"] = str(app_data_dir)
        out_log = app_data_dir / "live_capture_stdout.log"
        err_log = app_data_dir / "live_capture_stderr.log"
        with out_log.open("wb") as out_f, err_log.open("wb") as err_f:
            proc = subprocess.Popen(
                [str(exe_path), str(folder_path)],
                cwd=str(REPO_ROOT),
                env=env,
                stdout=out_f,
                stderr=err_f,
                creationflags=subprocess.CREATE_NEW_PROCESS_GROUP,
            )

        db_path = app_data_dir / ".image_manager_v3.db"
        hwnd: int | None = None
        indexed = 0
        deadline = time.monotonic() + float(args.startup_timeout)
        while time.monotonic() < deadline:
            alive, code = is_pid_alive(proc.pid)
            if not alive:
                stderr_text = err_log.read_text(encoding="utf-8", errors="replace")
                raise RuntimeError(
                    f"comfyview-gpui exited early (code={code}): {stderr_text.strip()}"
                )
            if hwnd is None:
                hwnd = find_hwnd_for_pid(proc.pid)
            if args.wait_indexed > 0 and db_path.is_file():
                try:
                    con = sqlite3.connect(str(db_path), timeout=1.0)
                    try:
                        indexed = int(con.execute("SELECT COUNT(*) FROM images").fetchone()[0])
                    finally:
                        con.close()
                except sqlite3.Error:
                    pass
            if hwnd is not None and (args.wait_indexed <= 0 or indexed >= args.wait_indexed):
                break
            time.sleep(0.15)

        if hwnd is None:
            raise RuntimeError("Timed out finding visible comfyview-gpui HWND.")

        focus_window(hwnd)
        time.sleep(1.0)
        rect = get_frame_rect(hwnd)
        print(
            f"[live-capture] LAUNCHED pid={proc.pid} hwnd={hex(hwnd)} indexed={indexed} rect={rect}"
        )

        for kind, payload in steps:
            if kind == "sleep":
                time.sleep(float(payload))
                continue

            if kind == "click":
                rel_x, rel_y = payload  # type: ignore[misc]
                focus_window(hwnd)
                time.sleep(0.15)
                left, top, _right, _bottom = get_frame_rect(hwnd)
                pt = wt.POINT(left + int(rel_x), top + int(rel_y))
                user32.ScreenToClient(wt.HWND(hwnd), ctypes.byref(pt))
                cx, cy = int(pt.x), int(pt.y)
                lparam = ((cy & 0xFFFF) << 16) | (cx & 0xFFFF)
                user32.PostMessageW(wt.HWND(hwnd), WM_MOUSEMOVE, 0, lparam)
                time.sleep(0.06)
                user32.PostMessageW(wt.HWND(hwnd), WM_LBUTTONDOWN, MK_LBUTTON, lparam)
                time.sleep(0.06)
                user32.PostMessageW(wt.HWND(hwnd), WM_LBUTTONUP, 0, lparam)
                time.sleep(0.65)
                alive, code = is_pid_alive(proc.pid)
                if not alive:
                    raise RuntimeError(
                        f"comfyview-gpui crashed after click ({rel_x}, {rel_y}) "
                        f"(exit_code={hex(code) if code is not None else None})"
                    )
                print(
                    f"[live-capture] CLICKED rel=({rel_x}, {rel_y}) client=({cx}, {cy}) alive=True"
                )
                continue

            if kind == "capture":
                filename = str(payload)
                focus_window(hwnd)
                time.sleep(0.55)
                img, cap_rect = capture_hwnd(hwnd)
                out_path = out_dir / filename
                out_path.parent.mkdir(parents=True, exist_ok=True)
                img.save(out_path, format="PNG")
                grid_info = ""
                if args.grid:
                    grid = img.copy()
                    draw = ImageDraw.Draw(grid, "RGBA")
                    w, h = grid.size
                    for x in range(0, w, 50):
                        col = (255, 80, 80, 140) if x % 100 == 0 else (255, 255, 255, 55)
                        draw.line([(x, 0), (x, h)], fill=col, width=1)
                        if x % 100 == 0:
                            draw.rectangle([x + 2, 2, x + 36, 16], fill=(0, 0, 0, 190))
                            draw.text((x + 4, 3), str(x), fill=(255, 220, 80, 255))
                    for y in range(0, h, 50):
                        col = (255, 80, 80, 140) if y % 100 == 0 else (255, 255, 255, 55)
                        draw.line([(0, y), (w, y)], fill=col, width=1)
                        if y % 100 == 0:
                            draw.rectangle([2, y + 2, 36, y + 16], fill=(0, 0, 0, 190))
                            draw.text((4, y + 3), str(y), fill=(255, 220, 80, 255))
                    grid_path = grid_dir / f"grid_{Path(filename).name}"
                    grid.save(grid_path, format="PNG")
                    grid_info = f" grid={grid_path}"
                print(
                    f"[live-capture] CAPTURED {out_path} size={img.size} rect={cap_rect}{grid_info}"
                )

        return 0
    finally:
        if proc is not None:
            terminate_pid(proc.pid)
            alive, _ = is_pid_alive(proc.pid)
            print(f"[live-capture] STOPPED pid={proc.pid} still_alive={alive}")
        if temp_app_data is not None:
            temp_app_data.cleanup()


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    try:
        steps = _parse_steps(args.step)
    except ValueError as exc:
        parser.error(str(exc))
    if not steps:
        steps = [("capture", "capture.png")]
    return _run_windows_session(args, steps)


if __name__ == "__main__":
    raise SystemExit(main())
