"""Send v3-generated prompts directly to ComfyUI's `/prompt` queue.

Reuses `auto_screen`'s proven workflow graph builder (`main prompt` injection, `TextQueueLine`
and `RuleBasedPromptModifier` bypass, `WidgetToString` resolution) and saves images under
ComfyUI's output directory (default `auto screening/v3auto/{date}`) so sorted folders appear
automatically in v3's Self-Improve checklist.
"""
import argparse
import copy
import datetime
import json
import os
import random
import re
import sys
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
EXP_PY = os.path.normpath(os.path.join(TOOLS, "..", "experiments", "py"))
for _p in (TOOLS, EXP_PY):
    if _p not in sys.path:
        sys.path.insert(0, _p)

import auto_screen  # noqa: E402

DEFAULT_URL = (os.environ.get("COMFYVIEW_COMFY_URL") or "http://127.0.0.1:8188").rstrip("/")
APPDATA = os.path.join(os.environ.get("APPDATA", ""), "com.kill9.comfyview")
DEFAULT_TEMPLATE_DIR = os.path.join(APPDATA, "preference-lab", "autoloop", "week1")
DEFAULT_SUBFOLDER = "auto screening/v3auto/{date}"
CLIENT_ID = "comfyview-v3"
BARE_PAREN = re.compile(r"(?<!\\)([()])")


def escape_prompt(text):
    """Escape bare parentheses so ComfyUI reads Danbooru qualifiers verbatim instead of weights."""
    return BARE_PAREN.sub(r"\\\1", text.strip())


def sanitize_subfolder(subfolder, now=None):
    """Expand date tokens and strip traversal segments so output stays inside ComfyUI/output."""
    dt = now or datetime.datetime.now()
    raw = (subfolder or "").strip()
    raw = (
        raw.replace("{datetime}", dt.strftime("%Y-%m-%d_%H%M%S"))
        .replace("{date}", dt.strftime("%Y-%m-%d"))
        .replace("{time}", dt.strftime("%H%M%S"))
    )
    parts = [seg for seg in raw.replace("\\", "/").split("/") if seg and seg not in (".", "..")]
    return "/".join(parts)


def load_template(template_path=None):
    """Load `(template_api, template_ui)` from a user-selected ComfyUI PNG/JSON or saved `week1` defaults."""
    chosen = (template_path or "").strip()
    if chosen:
        if not os.path.exists(chosen):
            raise FileNotFoundError(f"템플릿 파일을 찾을 수 없습니다: {chosen}")
        lower = chosen.lower()
        if lower.endswith(".png"):
            found = auto_screen.chunks(chosen)
            if "prompt" not in found or not isinstance(found["prompt"], dict):
                raise ValueError(f"선택한 PNG에 ComfyUI API 워크플로('prompt' 청크)가 없습니다: {chosen}")
            return found["prompt"], found.get("workflow")
        if lower.endswith(".json"):
            with open(chosen, encoding="utf-8") as f:
                data = json.load(f)
            if isinstance(data, dict) and data and all(
                isinstance(v, dict) and "class_type" in v for v in data.values()
            ):
                return data, None
            raise ValueError("선택한 JSON은 API 형식이 아닙니다. ComfyUI로 생성된 PNG 이미지를 템플릿으로 선택해 주세요.")
        raise ValueError(f"지원하지 않는 템플릿 형식입니다 (PNG 또는 API JSON 필요): {chosen}")

    api_path = os.path.join(DEFAULT_TEMPLATE_DIR, "template_api.json")
    ui_path = os.path.join(DEFAULT_TEMPLATE_DIR, "template_ui.json")
    if not os.path.exists(api_path):
        raise FileNotFoundError(
            f"기본 워크플로 템플릿이 없습니다 ({api_path}). ComfyUI로 생성한 PNG 파일을 템플릿으로 선택해 주세요."
        )
    with open(api_path, encoding="utf-8") as f:
        api = json.load(f)
    ui = None
    if os.path.exists(ui_path):
        with open(ui_path, encoding="utf-8") as f:
            ui = json.load(f)
    return api, ui


def _inject_prompt(graph, ui, escaped_text):
    """Inject `escaped_text` into 'main prompt' (UI restored if bypassed), ImpactWildcardProcessor,
    or positive CLIPTextEncode linked to a sampler."""
    if ui and any((n.get("title") or "").strip().lower() == auto_screen.MAIN for n in ui.get("nodes", [])):
        try:
            main_id = auto_screen.restore_main(graph, ui)
        except (SystemExit, KeyError, StopIteration) as exc:
            raise ValueError(str(exc)) from exc
        graph[main_id]["inputs"].update(
            wildcard_text=escaped_text,
            populated_text=escaped_text,
            mode="fixed",
        )
        return main_id

    for k, node in graph.items():
        if node.get("class_type") == "ImpactWildcardProcessor":
            node.setdefault("inputs", {}).update(
                wildcard_text=escaped_text,
                populated_text=escaped_text,
                mode="fixed",
            )
            return k

    pos_targets = [
        v[0]
        for node in graph.values()
        for key, v in node.get("inputs", {}).items()
        if key == "positive" and auto_screen.is_link(v)
    ]
    for k in pos_targets:
        ins = graph.get(k, {}).get("inputs", {})
        if isinstance(ins.get("text"), str):
            ins["text"] = escaped_text
            return k

    raise ValueError('워크플로에 "main prompt" 또는 positive CLIPTextEncode 노드가 없습니다.')


def build_prompt_graph(template_api, template_ui, prompt_text, seed, subfolder, filename, width=None, height=None):
    """Construct an executable ComfyUI API graph for `prompt_text` without modifying caller templates."""
    graph = copy.deepcopy(template_api)

    for k in [k for k, n in graph.items() if n.get("class_type", "").startswith("TextQueueLine")]:
        graph[k]["inputs"]["text"] = ""
        for node in graph.values():
            for key, v in list(node.get("inputs", {}).items()):
                if auto_screen.is_link(v) and v[0] == k:
                    del node["inputs"][key]
        del graph[k]

    for k in [k for k, n in graph.items() if n.get("class_type") == "RuleBasedPromptModifier"]:
        passed = graph[k].get("inputs", {}).get("original_prompt")
        if passed is None:
            raise ValueError("충돌 규칙 노드에 원래 프롬프트 입력이 없어 바이패스할 수 없습니다.")
        for node in graph.values():
            for key, v in list(node.get("inputs", {}).items()):
                if auto_screen.is_link(v) and v[0] == k:
                    node["inputs"][key] = passed
        del graph[k]

    _inject_prompt(graph, template_ui, escape_prompt(prompt_text))

    for k in [k for k, n in graph.items() if n.get("class_type") == "WidgetToString"]:
        ins = graph[k].get("inputs", {})
        value = graph.get(str(ins.get("id")), {}).get("inputs", {}).get(ins.get("widget_name"))
        if value is None or auto_screen.is_link(value):
            continue
        for node in graph.values():
            for key, v in list(node.get("inputs", {}).items()):
                if auto_screen.is_link(v) and v[0] == k:
                    node["inputs"][key] = str(value)
        del graph[k]

    set_size = bool(width and height and int(width) > 0 and int(height) > 0)
    clean_sub = sanitize_subfolder(subfolder)
    savers = 0
    for node in graph.values():
        kind = node.get("class_type", "")
        ins = node.setdefault("inputs", {})
        if set_size and kind in ("EmptyLatentImage", "EmptySD3LatentImage"):
            ins["width"] = int(width)
            ins["height"] = int(height)
        if set_size and kind == "Image Saver Metadata":
            if not auto_screen.is_link(ins.get("width")):
                ins["width"] = int(width)
            if not auto_screen.is_link(ins.get("height")):
                ins["height"] = int(height)
        if "seed" in ins and isinstance(ins["seed"], int) and kind != "ImpactWildcardProcessor":
            ins["seed"] = int(seed)
        if kind == "Image Saver Metadata" and "seed_value" in ins and isinstance(ins["seed_value"], int):
            ins["seed_value"] = int(seed)
        if kind in ("Image Saver Simple", "Image Saver"):
            ins["filename"] = filename
            ins["path"] = clean_sub
            ins["show_preview"] = True
            savers += 1
        elif kind == "SaveImage":
            ins["filename_prefix"] = f"{clean_sub}/{filename}" if clean_sub else filename
            savers += 1

    if not savers:
        raise ValueError("워크플로에 저장 노드(Image Saver / SaveImage)가 없습니다.")

    for k in [k for k, n in graph.items() if n.get("class_type") in ("PreviewImage", "PreviewAny")]:
        del graph[k]

    return graph


def check_status(url=DEFAULT_URL, timeout=1.5):
    """Query ComfyUI `/queue` and report reachability, queue depth, and default template readiness."""
    clean_url = (url or DEFAULT_URL).strip().rstrip("/")
    default_template_ready = os.path.exists(os.path.join(DEFAULT_TEMPLATE_DIR, "template_api.json"))
    try:
        req = urllib.request.Request(clean_url + "/queue")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            q = json.loads(resp.read().decode("utf-8"))
        return {
            "reachable": True,
            "url": clean_url,
            "running": len(q.get("queue_running", [])),
            "pending": len(q.get("queue_pending", [])),
            "default_template_ready": default_template_ready,
        }
    except Exception as exc:
        return {
            "reachable": False,
            "url": clean_url,
            "running": 0,
            "pending": 0,
            "error": str(exc),
            "default_template_ready": default_template_ready,
        }


def send_prompts(prompts, url=DEFAULT_URL, template_path=None, subfolder=DEFAULT_SUBFOLDER,
                 width=None, height=None, seed_base=None, progress_cb=None):
    """Queue each non-empty prompt into ComfyUI via `POST /prompt`."""
    clean_prompts = [p.strip() for p in prompts if p and p.strip()]
    if not clean_prompts:
        raise ValueError("전송할 프롬프트가 없습니다.")

    clean_url = (url or DEFAULT_URL).strip().rstrip("/")
    st = check_status(clean_url, timeout=2.0)
    if not st["reachable"]:
        raise RuntimeError(f"ComfyUI에 연결할 수 없습니다 ({clean_url}). ComfyUI가 실행 중인지 확인하세요.")

    template_api, template_ui = load_template(template_path)
    now = datetime.datetime.now()
    clean_sub = sanitize_subfolder(subfolder or DEFAULT_SUBFOLDER, now=now)
    stamp = f"v3_{now:%Y%m%d_%H%M%S}"
    rng = random.Random(seed_base) if seed_base is not None else random.SystemRandom()

    prompt_ids = []
    errors = []
    total = len(clean_prompts)
    for idx, text in enumerate(clean_prompts):
        seed = rng.randint(1, (1 << 48) - 1)
        fname = f"{stamp}_{idx + 1:05d}"
        graph = build_prompt_graph(
            template_api, template_ui, text, seed, clean_sub, fname, width=width, height=height
        )
        try:
            resp = auto_screen.call(clean_url, "/prompt", {"prompt": graph, "client_id": CLIENT_ID})
            node_errors = resp.get("node_errors")
            if node_errors:
                errors.append(f"#{idx + 1}: {json.dumps(node_errors, ensure_ascii=False)}")
            elif resp.get("prompt_id"):
                prompt_ids.append(resp["prompt_id"])
            else:
                errors.append(f"#{idx + 1}: prompt_id missing")
        except Exception as exc:
            errors.append(f"#{idx + 1}: {exc}")
        if progress_cb:
            progress_cb((idx + 1) * 100.0 / total, f"Queued {idx + 1}/{total}")

    return {
        "queued": len(prompt_ids),
        "failed": len(errors),
        "total": total,
        "subfolder": clean_sub,
        "url": clean_url,
        "prompt_ids": prompt_ids,
        "errors": errors[:10],
    }


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser(description="v3 ComfyUI direct queue sender")
    sub = ap.add_subparsers(dest="cmd", required=True)

    ap_st = sub.add_parser("status", help="check ComfyUI queue reachability")
    ap_st.add_argument("--url", default=DEFAULT_URL)
    ap_st.add_argument("--json", action="store_true")

    ap_sd = sub.add_parser("send", help="queue prompts from a file into ComfyUI")
    ap_sd.add_argument("--prompts-file", required=True)
    ap_sd.add_argument("--url", default=DEFAULT_URL)
    ap_sd.add_argument("--template", default="")
    ap_sd.add_argument("--subfolder", default=DEFAULT_SUBFOLDER)
    ap_sd.add_argument("--width", type=int, default=None)
    ap_sd.add_argument("--height", type=int, default=None)
    ap_sd.add_argument("--seed", type=int, default=None)
    ap_sd.add_argument("--json", action="store_true")
    ap_sd.add_argument("--json-progress", action="store_true")

    a = ap.parse_args()
    if a.cmd == "status":
        res = check_status(a.url)
        print(json.dumps(res, ensure_ascii=False))
        return

    with open(a.prompts_file, encoding="utf-8") as f:
        prompts = [line.strip() for line in f if line.strip()]

    def emit_progress(pct, stage):
        if a.json_progress:
            print(f"PROGRESS {pct:.1f} {stage}", file=sys.stderr, flush=True)

    res = send_prompts(
        prompts,
        url=a.url,
        template_path=a.template or None,
        subfolder=a.subfolder,
        width=a.width,
        height=a.height,
        seed_base=a.seed,
        progress_cb=emit_progress if a.json_progress else None,
    )
    print(json.dumps(res, ensure_ascii=False))


if __name__ == "__main__":
    main()
