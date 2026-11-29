"""One terminal that shows how the v3 work is going, refreshed every REFRESH seconds:
the model trainings (their logs), the picture/tag job queue, the supervisor, ComfyUI and the GPU.

    python -X utf8 -m v3.status          (from tools/; Ctrl+C to close — closing it stops nothing)
"""
import ctypes
import datetime
import json
import os
import re
import subprocess
import sys
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from v3.store import DATA, connection  # noqa: E402

COMFY = (os.environ.get("COMFYVIEW_COMFY_URL") or "http://127.0.0.1:8188").rstrip("/")

REFRESH = 30
PATIENCE = 10
# the trainings in the order they run (2026-10-15 .. 2026-10-24)
TRAININGS = [
    ("retrain.log", "① 지금 모델 연장 학습", "_Keep + tag screening, 조기 종료"),
    ("retrain_next.log", "② 라이브러리 사전학습 + 조건부", "끝나면 ①이 멈춘 뒤 자동 교체"),
    ("retrain_danbooru.log", "③ ② + 단부루 1만 줄", "②가 교체되면 자동 시작, 끝나면 자동 교체"),
    ("retrain_r6_argon.log", "④ r6_argon (구조 보완 + 고밀도 브릿지 + 계층 리플레이)",
     "의상 슬롯 정렬 · 임베딩 감쇠 분리 · 단부루 고밀도 브릿지 · Keep 4x"),
]
EPOCH = re.compile(r"epoch (\d+)( \(pretraining\))?(?: on (\w+))?: train ([\d.]+)\s+held out ([\d.]+) "
                   r"\(perplexity (\d+)\)(\s+best)?")


def ago(ts):
    m = int((time.time() - ts) / 60)
    return "방금" if m < 1 else f"{m}분 전" if m < 60 else f"{m // 60}시간 {m % 60}분 전"


def processes():
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command",
                              "Get-CimInstance Win32_Process -Filter \"Name like 'python%'\" | "
                              "ForEach-Object { $_.CommandLine }"],
                             capture_output=True, text=True, timeout=20,
                             creationflags=0x08000000).stdout
    except Exception:
        return ""
    return out


def training(log, procs):
    path = os.path.join(DATA, log)
    if not os.path.exists(path):
        return "대기 (아직 시작 전)", []
    with open(path, encoding="utf-8", errors="replace") as f:
        text = f.read().replace("\x00", "")
    rows = [m for m in EPOCH.finditer(text)]
    lines = []
    if rows:
        last = rows[-1]
        fine = [m for m in rows if not m.group(2)]
        best = min(fine, key=lambda m: float(m.group(5))) if fine else None
        ep = int(last.group(1))
        dev = last.group(3) or "?"
        stage = "사전학습" if last.group(2) else "미세조정"
        lines.append(f"epoch {ep} ({stage}, {dev}) · 학습 손실 {last.group(4)} · 검증 {last.group(5)} "
                     f"(perplexity {last.group(6)}) · 갱신 {ago(os.path.getmtime(path))}")
        if best:
            since = ep - int(best.group(1))
            lines.append(f"최고: epoch {best.group(1)}, 검증 {best.group(5)} (perplexity {best.group(6)}) · "
                         f"이후 {since}/{PATIENCE} epoch 개선 없음")
    if "the new model is in use" in text:
        state = "완료 · 사용 중인 모델로 교체됨"
    elif "another training still writes" in text:
        state = "학습 끝 · ①이 멈추기를 기다려 교체 대기"
    elif "stopped; best epoch" in text or text.rstrip().endswith("done"):
        state = "완료"
    else:
        if log == "retrain_r6_argon.log":
            running = any(("v3.retrain" in p or "v3.loop" in p) and "r6_argon" in p for p in procs.splitlines())
        else:
            running = any(
                ("v3.retrain" in p and "r6_argon" not in p and (("--staging" in p) == (log != "retrain.log"))
                 and (("--extra" in p) == (log == "retrain_danbooru.log"))) for p in procs.splitlines())
        state = "학습 중" if running else "멈춤 (프로세스 없음)"
    return state, lines


def supervisor_alive():
    import msvcrt
    try:
        f = open(os.path.join(DATA, "supervise.lock"), "a+")
    except Exception:
        return None
    try:
        msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
        msvcrt.locking(f.fileno(), msvcrt.LK_UNLCK, 1)
        return False
    except OSError:
        return True
    finally:
        f.close()


def comfy():
    try:
        with urllib.request.urlopen(COMFY + "/queue", timeout=3) as resp:
            q = json.loads(resp.read())
        n = len(q.get("queue_running", [])) + len(q.get("queue_pending", []))
        return f"작업 {n}개 대기/실행" if n else "비어 있음"
    except Exception as exc:
        print(f"! status.comfy: {exc}", file=sys.stderr, flush=True)
        return "응답 없음"


def gpu():
    try:
        out = subprocess.run(["nvidia-smi", "--query-gpu=memory.used,memory.total,utilization.gpu",
                              "--format=csv,noheader,nounits"], capture_output=True, text=True, timeout=10,
                             creationflags=0x08000000).stdout.strip()
        used, total, util = [x.strip() for x in out.split(",")]
        return f"메모리 {int(used) / 1024:.1f}/{int(total) / 1024:.1f} GB · 사용률 {util}%"
    except Exception:
        return "?"


def ram():
    """Free RAM against ComfyUI's cache headroom (10% of RAM, 2-10 GB): below it ComfyUI drops its models after every
    picture and reloads them, ~80 s a picture instead of ~15 (2026-10-18: browser tabs took the RAM)."""
    try:
        import psutil
        vm = psutil.virtual_memory()
        avail, total = vm.available / 2 ** 30, vm.total / 2 ** 30
    except Exception:
        try:
            out = subprocess.run(["powershell", "-NoProfile", "-Command",
                                  "$o = Get-CimInstance Win32_OperatingSystem; \"$($o.FreePhysicalMemory) $($o.TotalVisibleMemorySize)\""],
                                 capture_output=True, text=True, timeout=20, creationflags=0x08000000).stdout.split()
            avail, total = int(out[0]) / 2 ** 20, int(out[1]) / 2 ** 20
        except Exception:
            return "?"
    head = min(10.0, max(2.0, total * 0.10))
    s = f"여유 {avail:.1f}/{total:.0f} GB"
    return s + (f"  ⚠ {head:.1f} GB 미만: ComfyUI가 그림마다 모델을 다시 불러와 5배 느려집니다 (브라우저 탭 등을 정리)"
                if avail < head else "")


def jobs():
    try:
        with connection() as con:
            rows = con.execute("SELECT kind, status, count(*) FROM job WHERE status != 'done' GROUP BY kind, status").fetchall()
        return ", ".join(f"{k} {s} {n}" for k, s, n in rows) or "남은 작업 없음"
    except Exception as e:
        return f"읽지 못함 ({type(e).__name__})"


def current():
    """What the queue draws now: the newest plan log (an autogen batch, round r5, or r4)."""
    import glob
    logs = sorted(glob.glob(os.path.join(DATA, "*_plan.log")), key=os.path.getmtime)
    name = os.path.basename(logs[-1])[:-len("_plan.log")] if logs else "r4"
    meta = os.path.join(DATA, f"autogen_{name}.json")
    if os.path.exists(meta):
        with open(meta, encoding="utf-8") as f:
            m = json.load(f)
        ex = f", 탐색 {m['explore']:.0%}" if m.get("explore") else ""
        return name, m["n"], f"자동 생성 {name} ({m['n']}장{ex})"
    if name == "r5":
        return "r5", 400, "검증 라운드 r5 (5개 방식 × 400 슬롯 ≈ 2100장)"
    return "r4", 1200, "비교 라운드 r4 (모델 4개 × 1200 슬롯 ≈ 5000장)"


def round_state(ROUND, ROUND_SLOTS):
    """Prompts written, pictures drawn."""
    path = os.path.join(DATA, f"{ROUND}_plan.log")
    if not os.path.exists(path):
        return "대기"
    with open(path, encoding="utf-8", errors="replace") as f:
        text = f.read()
    slots = re.findall(r"^slot (\d+):", text, re.M)
    try:
        with connection() as con:
            rows = dict(con.execute("SELECT status, count(*) FROM job WHERE kind = 'render' "
                                    "AND json_extract(payload, '$.round') = ? GROUP BY status", (ROUND,)).fetchall())
    except Exception as exc:
        print(f"! status.round_state db error: {exc}", file=sys.stderr, flush=True)
        rows = {}
    total = sum(rows.values())
    planned = "계획 완료" if "render jobs queued" in text else f"계획 중 slot {int(slots[-1]) if slots else 0}/{ROUND_SLOTS}"
    if "Traceback" in text:
        planned = "계획 오류 (로그 확인)"
    return f"{planned} · 그림 {rows.get('done', 0)}/{total} 완료"


def draw():
    procs = processes()
    out = [f"v3 학습 현황 — {datetime.datetime.now():%Y-%m-%d %H:%M:%S}  ({REFRESH}초마다 갱신, 이 창을 닫아도 학습은 계속됩니다)",
           ""]
    for log, name, note in TRAININGS:
        state, lines = training(log, procs)
        out.append(f"{name}  [{state}]")
        out.append(f"    {note}")
        out += [f"    {l}" for l in lines]
        out.append("")
    rnd, slots, label = current()
    out.append(f"⑤ {label}  [{round_state(rnd, slots)}]")
    out.append("")
    sv = supervisor_alive()
    out.append(f"감시 프로세스: {'실행 중' if sv else '꺼짐' if sv is False else '?'}  ·  그림/태깅 작업: {jobs()}")
    out.append(f"ComfyUI: {comfy()}  ·  GPU: {gpu()}  ·  RAM: {ram()}")
    out.append("")
    out.append("학습은 ComfyUI가 그리는 동안 CPU로, 비어 있을 때 GPU로 돕니다. 로그: " + DATA)
    os.system("cls")
    print("\n".join(out), flush=True)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    try:
        ctypes.windll.kernel32.SetConsoleOutputCP(65001)
        ctypes.windll.kernel32.SetConsoleTitleW("v3 학습 현황")
    except Exception:
        pass
    while True:
        try:
            draw()
        except Exception as e:
            print("갱신 실패:", e, flush=True)
        time.sleep(REFRESH)


if __name__ == "__main__":
    main()
